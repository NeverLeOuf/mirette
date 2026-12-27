//! Mise en forme de l'image par la carte graphique : recadrage, rotation, arrière-plan, lampe et rendus.
//! Ce module ne connaît ni la liaison, ni les réglages de l'application : on lui donne une image, une prise de vue
//! et les tailles voulues. Vulkan sous Linux, Direct3D 12 sous Windows.
//! À la moindre erreur il s'efface et l'appelant se rabat sur le processeur.
use crate::{fond::Back, hub::Look, silhouette::Net, yuy2::{Crop, Turn}};
use std::{sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}}, time::{Duration, Instant}};
use wgpu::{BindingResource, BufferUsages, TextureFormat};

/// Plan de couleur : ses octets et la longueur de ses lignes.
#[derive(Clone, Copy)]
pub struct Plane<'a>(pub &'a [u8], pub usize);
/// L'image telle que le décodeur la donne : luminance, puis U et V ensemble (NV12) ou séparés (I420).
pub struct Input<'a> {
    pub w: u32,
    pub h: u32,
    pub luma: Plane<'a>,
    pub chroma: Plane<'a>,
    pub chroma2: Option<Plane<'a>>,
    /// Occupe 0 à 255 au lieu de l'échelle vidéo.
    pub full: bool,
}
/// La prise de vue. `crop` est dans l'image du capteur, avant rotation.
pub struct Shot {
    pub size: (u32, u32),
    pub crop: Crop,
    pub turn: Turn,
    pub mirror: bool,
    pub back: Back,
    pub glow: f32,
    pub picture: Option<Arc<image::RgbImage>>,
}
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Format {
    Yuy2,
    /// Attendu par les caméras virtuelles de Windows.
    #[allow(dead_code)]
    Nv12,
}
/// Une image à produire, avec son propre rendu.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Wish {
    pub w: u32,
    pub h: u32,
    pub format: Format,
    pub look: Look,
}

/// Les octets d'une image, chez nous ou restés dans la mémoire partagée avec la carte graphique.
pub enum Pixels {
    Own(Vec<u8>),
    Shared { view: Option<wgpu::BufferView>, buf: wgpu::Buffer, home: Pool },
}
type Pool = Arc<Mutex<Vec<wgpu::Buffer>>>;
impl std::ops::Deref for Pixels {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        match self { Pixels::Own(v) => v, Pixels::Shared { view, .. } => view.as_deref().unwrap_or(&[]) }
    }
}
impl Drop for Pixels {
    fn drop(&mut self) {
        if let Pixels::Shared { view, buf, home } = self {
            *view = None;
            buf.unmap();
            let mut p = home.lock().unwrap();
            if p.len() < 8 { p.push(buf.clone()) }
        }
    }
}

/// Temps passé sur la dernière image, en millisecondes. Les deux derniers sont mesurés par la carte graphique elle-même.
#[derive(Clone, Copy, Default, Debug)]
pub struct Times { pub total: f32, pub shaders: f32, pub net: f32 }

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Job { rect: [f32; 4], crop: [f32; 4], size: [f32; 2], turn: u32, mirror: u32, full: u32, split: u32, back: u32, known: u32, glow: f32, sigma: f32, pad: [f32; 2] }

pub fn pipeline(dev: &wgpu::Device, module: &wgpu::ShaderModule, entry: &str) -> wgpu::ComputePipeline {
    dev.create_compute_pipeline(&wgpu::ComputePipelineDescriptor { label: Some(entry), layout: None, module, entry_point: Some(entry), compilation_options: Default::default(), cache: None })
}
pub fn bind(dev: &wgpu::Device, p: &wgpu::ComputePipeline, e: &[(u32, BindingResource)]) -> wgpu::BindGroup {
    let entries: Vec<_> = e.iter().map(|(binding, resource)| wgpu::BindGroupEntry { binding: *binding, resource: resource.clone() }).collect();
    dev.create_bind_group(&wgpu::BindGroupDescriptor { label: None, layout: &p.get_bind_group_layout(0), entries: &entries })
}
pub fn texture(dev: &wgpu::Device, w: u32, h: u32, format: TextureFormat, written: bool) -> wgpu::TextureView {
    let usage = wgpu::TextureUsages::TEXTURE_BINDING | if written { wgpu::TextureUsages::STORAGE_BINDING } else { wgpu::TextureUsages::COPY_DST };
    dev.create_texture(&wgpu::TextureDescriptor { label: None, size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 }, mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2, format, usage, view_formats: &[] }).create_view(&Default::default())
}

/// Un petit tampon déjà rempli. `create_buffer_init` ferait la même chose, mais arrête l'application si la carte vient de lâcher.
pub fn filled(dev: &wgpu::Device, queue: &wgpu::Queue, data: &[u8], usage: BufferUsages) -> wgpu::Buffer {
    let b = dev.create_buffer(&wgpu::BufferDescriptor { label: None, size: data.len() as u64, usage: usage | BufferUsages::COPY_DST, mapped_at_creation: false });
    queue.write_buffer(&b, 0, data);
    b
}

/// Les textures d'une taille d'image donnée.
struct Planes { key: (u32, u32, bool), luma: wgpu::TextureView, chroma: wgpu::TextureView, chroma2: wgpu::TextureView }
struct Canvas { size: (u32, u32), image: wgpu::TextureView, small: [wgpu::TextureView; 2] }
struct Exit { size: u64, out: wgpu::Buffer, pool: Pool }
struct Clock { set: wgpu::QuerySet, raw: wgpu::Buffer, read: wgpu::Buffer }

pub struct Gpu {
    dev: wgpu::Device,
    queue: wgpu::Queue,
    pub name: String,
    lost: Arc<AtomicBool>,
    sampler: wgpu::Sampler,
    straighten: wgpu::ComputePipeline,
    reduce: wgpu::ComputePipeline,
    blur: [wgpu::ComputePipeline; 2],
    outs: [wgpu::ComputePipeline; 2],
    net: Option<Net>,
    planes: Option<Planes>,
    canvas: Option<Canvas>,
    exits: Vec<Exit>,
    /// Image d'arrière-plan prête à l'emploi, et ce dont elle vient.
    picture: Option<(Arc<image::RgbImage>, (u32, u32), wgpu::TextureView)>,
    /// La silhouette précédente est encore bonne à lisser.
    warm: bool,
    clock: Option<Clock>,
    pub times: Times,
}

impl Gpu {
    /// `soft` accepte une carte graphique imitée par le processeur : pour les essais seulement, elle est plus lente que notre repli.
    /// `timed` ajoute la mesure de chaque étape.
    pub fn new(soft: bool, timed: bool) -> Result<Gpu, String> {
        let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
        desc.backends = wgpu::Backends::VULKAN | wgpu::Backends::DX12;
        let instance = wgpu::Instance::new(desc);
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions { power_preference: wgpu::PowerPreference::HighPerformance, ..Default::default() })).map_err(|e| e.to_string())?;
        let info = adapter.get_info();
        if info.device_type == wgpu::DeviceType::Cpu && !soft { return Err("aucune carte graphique utilisable".into()) }
        let timed = timed && adapter.features().contains(wgpu::Features::TIMESTAMP_QUERY);
        let (dev, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("mirette"),
            required_features: if timed { wgpu::Features::TIMESTAMP_QUERY } else { wgpu::Features::empty() },
            ..Default::default()
        })).map_err(|e| e.to_string())?;
        // Sans ces deux rappels, wgpu arrêterait toute l'application à la première erreur.
        let lost = Arc::new(AtomicBool::new(false));
        let l = lost.clone();
        dev.on_uncaptured_error(Arc::new(move |e| { if !l.swap(true, Ordering::Relaxed) { eprintln!("carte graphique : {e}") } }));
        let l = lost.clone();
        dev.set_device_lost_callback(move |_, _| l.store(true, Ordering::Relaxed));

        let module = dev.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("image"), source: wgpu::ShaderSource::Wgsl(include_str!("gpu.wgsl").into()) });
        let p = |e: &str| pipeline(&dev, &module, e);
        let net = Net::new(&dev, &queue).map_err(|e| eprintln!("silhouette : {e}")).ok();
        let clock = timed.then(|| {
            let b = |usage| dev.create_buffer(&wgpu::BufferDescriptor { label: None, size: 48, usage, mapped_at_creation: false });
            Clock { set: dev.create_query_set(&wgpu::QuerySetDescriptor { label: None, ty: wgpu::QueryType::Timestamp, count: 6 }), raw: b(BufferUsages::QUERY_RESOLVE | BufferUsages::COPY_SRC), read: b(BufferUsages::MAP_READ | BufferUsages::COPY_DST) }
        });
        let g = Gpu {
            sampler: dev.create_sampler(&wgpu::SamplerDescriptor { mag_filter: wgpu::FilterMode::Linear, min_filter: wgpu::FilterMode::Linear, ..Default::default() }),
            straighten: p("straighten"), reduce: p("reduce"), blur: [p("blur_x"), p("blur_y")], outs: [p("yuy2"), p("nv12")],
            net, planes: None, canvas: None, exits: vec![], picture: None, warm: false, clock, times: Times::default(), name: info.name, lost, dev, queue,
        };
        if g.lost.load(Ordering::Relaxed) { return Err(REFUSED.into()) }
        Ok(g)
    }
    /// La silhouette n'est pas disponible : l'arrière-plan reste entièrement flou.
    pub fn blind(&self) -> bool { self.net.is_none() }

    fn upload(&self, t: &wgpu::TextureView, p: Plane, w: u32, h: u32, unit: u32) -> Result<(), String> {
        let need = p.1 * (h as usize - 1) + (w * unit) as usize;
        if p.1 < (w * unit) as usize || p.0.len() < need { return Err("image incomplète".into()) }
        let at = wgpu::TexelCopyTextureInfo { texture: t.texture(), mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All };
        self.queue.write_texture(at, &p.0[..need], wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(p.1 as u32), rows_per_image: None }, wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 });
        Ok(())
    }

    /// Une image par souhait, dans le même ordre.
    pub fn render(&mut self, src: &Input, shot: &Shot, wishes: &[Wish]) -> Result<Vec<Pixels>, String> {
        let start = Instant::now();
        let (w, h) = shot.size;
        let c = shot.crop;
        if src.w < 2 || src.h < 2 || c.w < 2 || c.h < 2 || c.x + c.w > src.w || c.y + c.h > src.h || w < 16 || h < 16 { return Err("tailles impossibles".into()) }
        if wishes.iter().any(|o| o.w < 4 || o.h < 2 || o.w % 4 != 0 || o.h % 2 != 0) { return Err("taille demandée impossible".into()) }

        let key = (src.w, src.h, src.chroma2.is_some());
        let half = (src.w.div_ceil(2), src.h.div_ceil(2));
        if self.planes.as_ref().is_none_or(|p| p.key != key) {
            let t = |w, h, f| texture(&self.dev, w, h, f, false);
            self.planes = Some(Planes { key, luma: t(src.w, src.h, TextureFormat::R8Unorm), chroma: t(half.0, half.1, if key.2 { TextureFormat::R8Unorm } else { TextureFormat::Rg8Unorm }), chroma2: if key.2 { t(half.0, half.1, TextureFormat::R8Unorm) } else { t(1, 1, TextureFormat::R8Unorm) } });
        }
        if self.canvas.as_ref().is_none_or(|c| c.size != (w, h)) {
            let small = || texture(&self.dev, w / 8, h / 8, TextureFormat::Rgba16Float, true);
            self.canvas = Some(Canvas { size: (w, h), image: texture(&self.dev, w, h, TextureFormat::Rgba8Unorm, true), small: [small(), small()] });
        }
        let effect = shot.back != Back::None || shot.glow > 0.0;
        let known = effect && self.net.is_some();
        // Sans silhouette, une image de remplacement cacherait la personne : on floute tout.
        let picture = shot.picture.clone().filter(|_| shot.back == Back::Picture && known);
        match &picture {
            Some(p) => if self.picture.as_ref().is_none_or(|(q, s, _)| !Arc::ptr_eq(p, q) || *s != (w, h)) {
                let t = texture(&self.dev, w, h, TextureFormat::Rgba8Unorm, false);
                let data: Vec<u8> = crate::fond::cover(p, w as usize, h as usize).chunks_exact(4).flat_map(|q| [q[0], q[1], q[3], 255, q[2], q[1], q[3], 255]).collect();
                self.upload(&t, Plane(&data, w as usize * 4), w, h, 4)?;
                self.picture = Some((p.clone(), (w, h), t));
            },
            None => self.picture = None,
        }
        let (planes, canvas) = (self.planes.as_ref().unwrap(), self.canvas.as_ref().unwrap());
        self.upload(&planes.luma, src.luma, src.w, src.h, 1)?;
        self.upload(&planes.chroma, src.chroma, half.0, half.1, if key.2 { 1 } else { 2 })?;
        if let Some(p) = src.chroma2 { self.upload(&planes.chroma2, p, half.0, half.1, 1)? }

        let up = shot.turn.size((c.w, c.h));
        let (ox, oy, tw, th) = crate::yuy2::fit(up, (w, h));
        let blurred = shot.back != Back::None && picture.is_none();
        let job = Job {
            rect: [ox, oy, tw, th].map(|v| v as f32), crop: [c.x, c.y, c.w, c.h].map(|v| v as f32), size: [w as f32, h as f32],
            turn: match shot.turn { Turn::None => 0, Turn::Right => 1, Turn::Half => 2, Turn::Left => 3 },
            mirror: shot.mirror as u32, full: src.full as u32, split: key.2 as u32,
            back: if blurred { 1 } else { picture.is_some() as u32 * 2 }, known: known as u32, glow: shot.glow,
            // Mêmes largeurs que les trois passages du repli.
            sigma: if shot.back == Back::Soft { 2.45 } else { 5.48 }, pad: [0.0; 2],
        };
        let uniform = |b: &[u8]| filled(&self.dev, &self.queue, b, BufferUsages::UNIFORM);
        let job = uniform(bytemuck::bytes_of(&job));
        let view = BindingResource::TextureView;
        let (job, sampler) = (job.as_entire_binding(), BindingResource::Sampler(&self.sampler));
        let nobody = &canvas.small[1];
        let mask = self.net.as_ref().map_or(nobody, |n| &n.mask);
        let mut enc = self.dev.create_command_encoder(&Default::default());
        let timed = |i: u32| self.clock.as_ref().map(|c| wgpu::ComputePassTimestampWrites { query_set: &c.set, beginning_of_pass_write_index: Some(i), end_of_pass_write_index: Some(i + 1) });
        let run = |pass: &mut wgpu::ComputePass, p: &wgpu::ComputePipeline, e: &[(u32, BindingResource)], w: u32, h: u32| {
            pass.set_pipeline(p);
            pass.set_bind_group(0, &bind(&self.dev, p, e), &[]);
            pass.dispatch_workgroups(w.div_ceil(8), h.div_ceil(8), 1);
        };
        {
            let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor { label: None, timestamp_writes: timed(0) });
            run(&mut pass, &self.straighten, &[(0, job.clone()), (1, sampler.clone()), (2, view(&planes.luma)), (3, view(&planes.chroma)), (4, view(&planes.chroma2)), (5, view(&canvas.image))], w, h);
        }
        {
            let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor { label: None, timestamp_writes: timed(2) });
            if let Some(n) = self.net.as_ref().filter(|_| known) { n.run(&self.dev, &self.queue, &mut pass, &canvas.image, &self.sampler, !self.warm) }
        }
        let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor { label: None, timestamp_writes: timed(4) });
        if blurred {
            let [a, b] = &canvas.small;
            run(&mut pass, &self.reduce, &[(0, job.clone()), (1, sampler.clone()), (6, view(&canvas.image)), (7, view(mask)), (8, view(a))], w / 8, h / 8);
            run(&mut pass, &self.blur[0], &[(0, job.clone()), (8, view(b)), (9, view(a))], w / 8, h / 8);
            run(&mut pass, &self.blur[1], &[(0, job.clone()), (8, view(a)), (9, view(b))], w / 8, h / 8);
        }
        let behind = self.picture.as_ref().map_or(&canvas.small[0], |p| &p.2);
        self.exits.truncate(wishes.len());
        for (i, o) in wishes.iter().enumerate() {
            let (rows, pipe) = match o.format { Format::Yuy2 => (o.h, 0), Format::Nv12 => (o.h * 3 / 2, 1) };
            let size = match o.format { Format::Yuy2 => o.w as u64 * 2, Format::Nv12 => o.w as u64 } * rows as u64;
            if self.exits.get(i).is_none_or(|e| e.size != size) {
                let e = Exit { size, out: self.dev.create_buffer(&wgpu::BufferDescriptor { label: None, size, usage: BufferUsages::STORAGE | BufferUsages::COPY_SRC, mapped_at_creation: false }), pool: Pool::default() };
                if i < self.exits.len() { self.exits[i] = e } else { self.exits.push(e) }
            }
            let k = o.look;
            let one = |v: f32| v.clamp(-1.0, 1.0);
            let look = [(-one(k.light) * 0.9).exp2(), 1.0 + one(k.contrast) * 0.6, 1.0 + one(k.sat) * if k.sat > 0.0 { 0.8 } else { 1.0 }, one(k.warm), 0.0].map(f32::to_bits);
            let wish = uniform(bytemuck::bytes_of(&[o.w, o.h, (k == Look::default()) as u32, look[0], look[1], look[2], look[3], look[4]]));
            run(&mut pass, &self.outs[pipe], &[(0, job.clone()), (1, sampler.clone()), (6, view(&canvas.image)), (7, view(mask)), (10, wish.as_entire_binding()), (11, view(behind)), (12, self.exits[i].out.as_entire_binding())], if pipe == 0 { o.w / 2 } else { o.w / 4 }, rows);
        }
        drop(pass);

        let reads: Vec<wgpu::Buffer> = self.exits.iter().map(|e| {
            let b = e.pool.lock().unwrap().pop().unwrap_or_else(|| self.dev.create_buffer(&wgpu::BufferDescriptor { label: None, size: e.size, usage: BufferUsages::MAP_READ | BufferUsages::COPY_DST, mapped_at_creation: false }));
            enc.copy_buffer_to_buffer(&e.out, 0, &b, 0, e.size);
            b
        }).collect();
        if let Some(c) = &self.clock {
            enc.resolve_query_set(&c.set, 0..6, &c.raw, 0);
            enc.copy_buffer_to_buffer(&c.raw, 0, &c.read, 0, 48);
        }
        let done = self.queue.submit([enc.finish()]);
        for b in reads.iter().chain(self.clock.as_ref().map(|c| &c.read)) { b.slice(..).map_async(wgpu::MapMode::Read, |_| ()) }
        self.dev.poll(wgpu::PollType::Wait { submission_index: Some(done), timeout: Some(Duration::from_secs(2)) }).map_err(|e| e.to_string())?;
        if self.lost.load(Ordering::Relaxed) { return Err("périphérique perdu".into()) }
        let out = reads.into_iter().zip(&self.exits).map(|(buf, e)| {
            let view = buf.slice(..).get_mapped_range().map_err(|e| e.to_string())?;
            Ok(Pixels::Shared { view: Some(view), buf, home: e.pool.clone() })
        }).collect::<Result<Vec<_>, String>>()?;
        self.warm = known;
        self.times.total = start.elapsed().as_secs_f32() * 1000.0;
        if let Some(c) = &self.clock {
            if let Ok(v) = c.read.slice(..).get_mapped_range() {
                let t: Vec<u64> = v.chunks_exact(8).map(|b| u64::from_le_bytes(b.try_into().unwrap())).collect();
                let ms = |a: usize| t[a + 1].saturating_sub(t[a]) as f32 * self.queue.get_timestamp_period() / 1e6;
                (self.times.shaders, self.times.net) = (ms(0) + ms(4), if known { ms(2) } else { 0.0 });
            }
            c.read.unmap();
        }
        Ok(out)
    }
}

/// Pour les essais sur une machine sans carte graphique.
fn imitated() -> bool { std::env::var_os("MIRETTE_LOGICIEL").is_some() }
const REFUSED: &str = "la carte graphique refuse les calculs";

enum Slot { Off, Loading, Ready(Box<Gpu>), Broken(Instant) }
/// La carte graphique partagée par les décodeurs successifs. Se prépare en arrière-plan et renaît après une panne.
pub struct Shared(Mutex<Slot>);
impl Default for Shared { fn default() -> Self { Shared(Mutex::new(Slot::Off)) } }
impl Shared {
    pub fn prepare(self: &Arc<Self>) {
        *self.0.lock().unwrap() = Slot::Loading;
        let me = self.clone();
        std::thread::spawn(move || {
            let g = Gpu::new(imitated(), false).map_err(|e| eprintln!("image calculée par le processeur : {e}"));
            *me.0.lock().unwrap() = match g { Ok(g) => Slot::Ready(Box::new(g)), Err(()) => Slot::Off };
        });
    }
    #[cfg(test)]
    pub fn put(&self, g: Gpu) { *self.0.lock().unwrap() = Slot::Ready(Box::new(g)) }
    /// Ne fait jamais attendre : occupée à une image, elle est prête.
    pub fn ready(&self) -> bool { self.0.try_lock().map_or(true, |s| matches!(*s, Slot::Ready(_))) }
    /// Se prépare encore : inutile de charger le modèle du repli.
    pub fn hoped(&self) -> bool { self.0.try_lock().map_or(true, |s| !matches!(*s, Slot::Off)) }
    pub fn blind(&self) -> bool { self.0.try_lock().is_ok_and(|s| matches!(&*s, Slot::Ready(g) if g.blind())) }
    /// `None` : au processeur de faire l'image.
    pub fn render(self: &Arc<Self>, src: &Input, shot: &Shot, wishes: &[Wish]) -> Option<Vec<Pixels>> {
        let mut s = self.0.lock().unwrap();
        match &mut *s {
            Slot::Ready(g) => match g.render(src, shot, wishes) {
                Ok(v) => return Some(v),
                // Mise en veille du PC, pilote relancé : on repart de zéro un peu plus tard.
                Err(e) => { eprintln!("carte graphique abandonnée : {e}"); *s = Slot::Broken(Instant::now()) }
            },
            Slot::Broken(t) if t.elapsed() > Duration::from_secs(3) => { drop(s); self.prepare() }
            _ => {}
        }
        None
    }
}

/// `mirette --mesure` : ce que coûte chaque effet sur cette carte graphique, en 1080p.
pub fn measure() -> Result<(), String> {
    let mut g = Gpu::new(imitated(), true)?;
    println!("{}\nEn 1080p, par image, en ms.          médiane  pire sur 100  shaders  silhouette", g.name);
    let (w, h) = (1920u32, 1080u32);
    let luma: Vec<u8> = (0..w * h).map(|i| (16 + (i % w * 7 / 60 + i / w / 9) % 219) as u8).collect();
    let chroma = vec![120u8; (w * h / 2) as usize];
    let src = Input { w, h, luma: Plane(&luma, w as usize), chroma: Plane(&chroma, w as usize), chroma2: None, full: false };
    let sky = Arc::new(image::RgbImage::from_pixel(1920, 1080, image::Rgb([90, 140, 200])));
    let look = Look { light: 0.3, contrast: 0.2, sat: 0.2, warm: 0.1 };
    let small = [(w, h), (640, 360)];
    for (name, back, glow, look, sizes) in [
        ("image seule", Back::None, 0.0, Look::default(), &small[..1]),
        ("rendu", Back::None, 0.0, look, &small[..1]),
        ("rendu, et une application en 360p", Back::None, 0.0, look, &small[..]),
        ("arrière-plan flou", Back::Strong, 0.0, Look::default(), &small[..1]),
        ("arrière-plan remplacé", Back::Picture, 0.0, Look::default(), &small[..1]),
        ("tout : flou, lampe, rendu, 360p", Back::Strong, 0.5, look, &small[..]),
    ] {
        let shot = Shot { size: (w, h), crop: Crop::full(w, h), turn: Turn::None, mirror: false, back, glow, picture: Some(sky.clone()) };
        let wishes: Vec<_> = sizes.iter().map(|s| Wish { w: s.0, h: s.1, format: Format::Yuy2, look }).collect();
        let mut t = vec![];
        for i in 0..110 {
            g.render(&src, &shot, &wishes)?;
            if i >= 10 { t.push(g.times) }
            // À la cadence d'une vraie vidéo : une carte au repos baisse sa fréquence, et cela compte.
            std::thread::sleep(Duration::from_millis(16));
        }
        let sorted = |f: fn(&Times) -> f32| { let mut v: Vec<f32> = t.iter().map(f).collect(); v.sort_by(f32::total_cmp); v };
        let (all, s, n) = (sorted(|t| t.total), sorted(|t| t.shaders), sorted(|t| t.net));
        println!("{name:<36} {:>8.2} {:>13.2} {:>8.2} {:>11.2}", all[50], all[99], s[50], n[50]);
    }
    println!("Compris : envoi à la carte graphique, calcul et retour en mémoire. Non compris : décodage de la vidéo.");
    Ok(())
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::yuy2;
    const W: usize = 640;
    const H: usize = 360;
    /// Dégradés doux, un peu de détail, et une couleur différente dans chaque coin.
    fn nv12() -> (Vec<u8>, Vec<u8>) {
        let l = (0..H).flat_map(|y| (0..W).map(move |x| (40 + x * 120 / W + y * 50 / H + (x / 16 + y / 16) % 2 * 12) as u8)).collect();
        let c = (0..H / 2).flat_map(|y| (0..W / 2).flat_map(move |x| [(90 + x * 70 / (W / 2)) as u8, (100 + y * 60 / (H / 2)) as u8])).collect();
        (l, c)
    }
    fn shot() -> Shot { Shot { size: (W as u32, H as u32), crop: Crop::full(W as u32, H as u32), turn: Turn::None, mirror: false, back: Back::None, glow: 0.0, picture: None } }
    fn wish(w: usize, h: usize) -> Wish { Wish { w: w as u32, h: h as u32, format: Format::Yuy2, look: Look::default() } }
/// Sans aucun Vulkan, l'essai est passé. Mais des shaders refusés sont une vraie faute.
    pub fn soft() -> Option<Gpu> {
        Gpu::new(true, false).map_err(|e| { assert_ne!(e, REFUSED); eprintln!("pas de Vulkan ici, rien n'est vérifié : {e}") }).ok()
    }
    /// Écart moyen et plus grand écart.
    fn gap(a: &[u8], b: &[u8]) -> (f32, u8) {
        assert_eq!(a.len(), b.len());
        let d = a.iter().zip(b).map(|(a, b)| a.abs_diff(*b));
        (d.clone().map(|d| d as f32).sum::<f32>() / a.len() as f32, d.max().unwrap())
    }
    struct Banc { g: Gpu, l: Vec<u8>, c: Vec<u8>, yuy2: Vec<u8> }
    impl Banc {
        fn new() -> Option<Banc> {
            let (l, c) = nv12();
            let mut yuy2 = vec![];
            yuy2::from_nv12(&l, W, &c, W, W, H, &mut yuy2);
            Some(Banc { g: soft()?, l, c, yuy2 })
        }
        fn run(&mut self, s: &Shot, full: bool, w: &[Wish]) -> Vec<Pixels> {
            let src = Input { w: W as u32, h: H as u32, luma: Plane(&self.l, W), chroma: Plane(&self.c, W), chroma2: None, full };
            self.g.render(&src, s, w).unwrap()
        }
    }
    #[test]
    fn comme_le_processeur() {
        let Some(mut b) = Banc::new() else { return };
        // La couleur est lue entre deux lignes, là où le repli la répète : un cran d'écart sur un dégradé.
        let o = b.run(&shot(), false, &[wish(W, H)]);
        assert!(o[0].iter().zip(&b.yuy2).step_by(2).all(|(a, b)| a == b), "luminance intacte");
        assert!(gap(&o[0], &b.yuy2).1 <= 1);
        // Lignes plus longues que l'image, et U et V séparés.
        let wide: Vec<u8> = b.l.chunks(W).flat_map(|r| [r, &[7; 64]].concat()).collect();
        let (u, v): (Vec<u8>, Vec<u8>) = b.c.chunks(2).map(|c| (c[0], c[1])).unzip();
        let src = Input { w: W as u32, h: H as u32, luma: Plane(&wide, W + 64), chroma: Plane(&u, W / 2), chroma2: Some(Plane(&v, W / 2)), full: false };
        assert_eq!(b.g.render(&src, &shot(), &[wish(W, H)]).unwrap()[0][..], o[0][..], "I420 comme NV12");
        for look in [Look { light: 0.5, ..Default::default() }, Look { contrast: -0.4, sat: 0.7, ..Default::default() }, Look { warm: 1.0, sat: -1.0, light: -0.6, contrast: 0.8 }] {
            for full in [false, true] {
                let mut r = b.yuy2.clone();
                if full { yuy2::adjust(&mut r, Look::default(), true) }
                yuy2::adjust(&mut r, look, false);
                let o = b.run(&shot(), full, &[Wish { look, ..wish(W, H) }]);
                assert!(gap(&o[0], &r).1 <= 3, "{look:?} {full} {:?}", gap(&o[0], &r));
            }
        }
    }
    #[test]
    fn cadre_rotation_miroir() {
        let Some(mut b) = Banc::new() else { return };
        for turn in [Turn::None, Turn::Right, Turn::Half, Turn::Left] {
            let up = turn.size((W as u32, H as u32));
            for mirror in [false, true] {
                let (r, w, h) = yuy2::turn(&b.yuy2, W as u32, H as u32, turn, false);
                for (fill, zoom, pan) in [(true, 1.0, [0.0; 2]), (false, 1.0, [0.0; 2]), (true, 1.7, [0.6, -0.4])] {
                    let crop = Crop::new(up.0, up.1, (W as u32, H as u32), fill, zoom, pan);
                    let mut want = vec![0; W * H * 2];
                    yuy2::scale(&r, w, h, crop, mirror, &mut want, W as u32, H as u32);
                    let s = Shot { crop: turn.back(crop, (W as u32, H as u32)), turn, mirror, ..shot() };
                    let o = b.run(&s, false, &[wish(W, H)]);
                    let g = gap(&o[0], &want);
                    // Seuls les bords du damier et la couleur, lue plus finement, peuvent différer.
                    assert!(g.0 < 1.0, "{turn:?} miroir {mirror} remplir {fill} zoom {zoom} : {g:?}");
                }
            }
        }
    }
    #[test]
    fn plusieurs_tailles() {
        let Some(mut b) = Banc::new() else { return };
        let o = b.run(&shot(), false, &[wish(W, H), wish(320, 180), wish(1280, 720), Wish { format: Format::Nv12, ..wish(W, H) }]);
        assert_eq!(o.iter().map(|p| p.len()).collect::<Vec<_>>(), [W * H * 2, 320 * 180 * 2, 1280 * 720 * 2, W * H * 3 / 2]);
        let (half, ..) = yuy2::halve(&b.yuy2, W as u32, H as u32);
        assert!(gap(&o[1], &half).0 < 1.0, "{:?}", gap(&o[1], &half));
        assert_eq!(o[3][..W * H], b.l[..]);
        assert!(gap(&o[3][W * H..], &b.c).1 <= 1);
        // Une image gardée longtemps par une application ne doit pas être réécrite par les suivantes.
        let kept = o[0].to_vec();
        for _ in 0..12 { b.run(&Shot { mirror: true, ..shot() }, false, &[wish(W, H)]); }
        assert_eq!(o[0][..], kept[..]);
    }
    fn read(g: &Gpu, b: &wgpu::Buffer) -> Vec<f32> {
        let r = g.dev.create_buffer(&wgpu::BufferDescriptor { label: None, size: b.size(), usage: BufferUsages::MAP_READ | BufferUsages::COPY_DST, mapped_at_creation: false });
        let mut e = g.dev.create_command_encoder(&Default::default());
        e.copy_buffer_to_buffer(b, 0, &r, 0, b.size());
        g.queue.submit([e.finish()]);
        r.slice(..).map_async(wgpu::MapMode::Read, |_| ());
        g.dev.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        r.slice(..).get_mapped_range().unwrap().chunks_exact(4).map(|c| f32::from_le_bytes(c.try_into().unwrap())).collect()
    }
    /// Un buste grossier : assez pour que le modèle y voie quelqu'un.
    fn buste() -> (Vec<u8>, Vec<u8>) {
        let (mut l, mut c) = (vec![90u8; W * H], vec![128u8; W * H / 2]);
        for y in 0..H { for x in 0..W {
            let (dx, dy) = (x as f32 - 320.0, y as f32);
            let head = (dx / 55.0).powi(2) + ((dy - 130.0) / 72.0).powi(2) < 1.0;
            let body = dy > 205.0 && (dx / 150.0).powi(2) + ((dy - 360.0) / 160.0).powi(2) < 1.0;
            let v = if head { Some((165, 112, 152)) } else if body { Some((60, 150, 118)) } else { None };
            l[y * W + x] = v.map_or(90 + (x / 20 % 2 * 25) as u8, |v| v.0);
            if let Some(v) = v { let i = y / 2 * W + x / 2 * 2; (c[i], c[i + 1]) = (v.1, v.2) }
        } }
        for (x, y) in [(300usize, 118usize), (340, 118)] { for j in 0..8 { for i in 0..12 { l[(y + j) * W + x + i] = 35 } } }
        (l, c)
    }
    #[test]
    fn silhouette_comme_le_modele() {
        let Some(mut b) = Banc::new() else { return };
        (b.l, b.c) = buste();
        b.run(&Shot { back: Back::Strong, ..shot() }, false, &[wish(W, H)]);
        let n = b.g.net.as_ref().expect("le modèle se traduit");
        // Exactement la même entrée pour les deux.
        let (seen, got) = (read(&b.g, n.input()), read(&b.g, &n.memory));
        let t: Vec<f32> = (0..3).flat_map(|c| seen.chunks_exact(4).map(move |p| p[c])).collect();
        let want = crate::fond::infer(&t).unwrap();
        let worst = got.iter().zip(&want).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
        assert!(worst < 0.005, "écart {worst}");
        let part = want.iter().filter(|m| **m > 0.5).count() as f32 / want.len() as f32;
        println!("part de l'image prise par la personne : {part}, écart maximal {worst}");
        assert!((0.02..0.9).contains(&part), "l'essai doit contenir une silhouette : {part}");
    }
    #[test]
    fn arriere_plan_comme_le_processeur() {
        let Some(mut b) = Banc::new() else { return };
        (b.l, b.c) = buste();
        let mut yuy2 = vec![];
        yuy2::from_nv12(&b.l, W, &b.c, W, W, H, &mut yuy2);
        crate::fond::load_now();
        let sky = Arc::new(image::RgbImage::from_fn(300, 200, |x, y| image::Rgb([x as u8 / 2, y as u8, 180])));
        for (back, glow) in [(Back::Soft, 0.0), (Back::Strong, 0.0), (Back::Picture, 0.0), (Back::None, 0.7), (Back::Strong, 0.7)] {
            let hub = crate::hub::Hub::for_test();
            { let mut s = hub.get(); (s.cfg.back, s.cfg.glow) = (back, glow) }
            *hub.picture.lock().unwrap() = Some(sky.clone());
            let mut want = yuy2.clone();
            crate::fond::Fond::default().apply(&hub, &mut want, W, H);
            b.g.warm = false;
            let o = b.run(&Shot { back, glow, picture: Some(sky.clone()), ..shot() }, false, &[wish(W, H)]);
            let g = gap(&o[0], &want);
            println!("{back:?} {glow} : {g:?}");
            assert!(g.0 < 1.5, "{back:?} {glow} : {g:?}");
        }
    }
    #[test]
    fn sans_modele_tout_est_flou() {
        let Some(mut b) = Banc::new() else { return };
        b.g.net = None;
        b.l = (0..W * H).map(|i| if (i % W / 4 + i / W / 4) % 2 == 0 { 40 } else { 200 }).collect();
        for back in [Back::Strong, Back::Picture] {
            let o = b.run(&Shot { back, picture: Some(Arc::new(image::RgbImage::new(64, 64))), ..shot() }, false, &[wish(W, H)]);
            let row: Vec<u8> = o[0][H / 2 * W * 2 + 200..][..400].iter().step_by(2).copied().collect();
            assert!(row.iter().max().unwrap() - row.iter().min().unwrap() < 12 && row[0] > 100, "{back:?} {row:?}");
        }
    }
    #[test]
    fn une_panne_rend_la_main() {
        let Some(mut b) = Banc::new() else { return };
        let old = b.run(&shot(), false, &[wish(W, H)]);
        b.g.dev.destroy();
        let src = Input { w: W as u32, h: H as u32, luma: Plane(&b.l, W), chroma: Plane(&b.c, W), chroma2: None, full: false };
        assert!(b.g.render(&src, &shot(), &[wish(W, H)]).is_err());
        drop(old);
        assert!(b.g.render(&src, &Shot { back: Back::Strong, ..shot() }, &[wish(W, H), wish(320, 180)]).is_err());
    }
}
