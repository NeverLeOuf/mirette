//! Décodage : la carte graphique si possible, le processeur sinon. Rien n'est mis en attente.
use crate::{follow::View, fond::{Back, Fond}, gpu::{Format, Input, Pixels, Plane, Shot, Wish}, hub::{Frame, Framing, Hub}, yuy2::{self, Crop, Turn}};
use gstreamer::{self as gst, prelude::*};
use gstreamer_app::{AppSink, AppSinkCallbacks, AppSrc};
use gstreamer_video::{VideoCropMeta, VideoFormat, prelude::*};
use std::{collections::VecDeque, sync::{Arc, Mutex}, time::Instant};

/// Images confiées au décodeur : horodatage, heure d'arrivée, sens.
type Pending = Arc<Mutex<VecDeque<(u64, Instant, Turn)>>>;
fn way(p: &Mutex<VecDeque<(u64, Instant, Turn)>>, pts: Option<gst::ClockTime>) -> Turn {
    let p = p.lock().unwrap();
    p.iter().find(|x| pts.is_some_and(|t| x.0 >= t.nseconds())).or(p.back()).map_or(Turn::None, |x| x.2)
}

pub struct Decoder {
    pipe: gst::Pipeline,
    src: AppSrc,
    post: Option<(gst::Element, gst::Element)>, // vapostproc, capsfilter
    /// Repli : format de sortie, et s'il est destiné à la carte graphique.
    soft: Option<(gst::Element, bool)>,
    shape: (((u32, u32), Framing, bool), Turn),
    pending: Pending,
    start: Instant,
    pub hw: bool,
}

/// Décode-t-on le profil High sans retenir d'image ? Le décodeur OpenH264, seul présent dans l'AppImage pour les PC
/// sans carte graphique compatible, en garde toujours une d'avance dans ce profil.
pub fn high_ready() -> bool {
    let has = |n: &str| gst::ElementFactory::find(n).is_some();
    has("avdec_h264") || has("vah264dec") && has("vapostproc")
}

/// Taille du réglage. Une application qui en veut une autre reçoit sa propre image (`Frame::more`), sans toucher à celle-ci.
fn target(hub: &Hub) -> ((u32, u32), Framing, bool) {
    let s = hub.get();
    (s.cfg.size(), s.cfg.framing, s.cfg.mirror)
}

impl Decoder {
    pub fn new(hub: &Arc<Hub>, codec: &str, force_sw: bool) -> Result<Decoder, String> {
        let has = |n: &str| gst::ElementFactory::find(n).is_some();
        let (caps, parse, va, sw) = match codec {
            "H264" => ("video/x-h264,stream-format=byte-stream,alignment=au", "h264parse", "vah264dec", if has("avdec_h264") { "avdec_h264 max-threads=1 output-corrupt=false" } else { "openh264dec" }),
            "VP9" => ("video/x-vp9", "vp9parse", "vavp9dec", if has("avdec_vp9") { "avdec_vp9" } else { "vp9dec" }),
            "VP8" => ("video/x-vp8", "identity", "vavp8dec", if has("avdec_vp8") { "avdec_vp8" } else { "vp8dec" }),
            c => return Err(format!("format vidéo inconnu : {c}")),
        };
        let hw = !force_sw && has(va) && has("vapostproc");
        // La mise en forme a son propre fil : si elle est trop lente, une image saute au lieu de retarder les suivantes.
        let tail = "queue leaky=downstream max-size-buffers=1 max-size-bytes=0 max-size-time=0 ! appsink name=out sync=false max-buffers=1 drop=true";
        let head = format!("appsrc name=in is-live=true format=time caps={caps} ! {parse}");
        let desc = if hw {
            format!("{head} ! {va} name=dec ! vapostproc name=post ! capsfilter name=size ! {tail}")
        } else {
            format!("{head} ! {sw} ! videoconvertscale n-threads=2 ! capsfilter name=soft ! {tail}")
        };
        let pipe = gst::parse::launch(&desc).map_err(|e| e.to_string())?.downcast::<gst::Pipeline>().unwrap();
        let src = pipe.by_name("in").unwrap().downcast::<AppSrc>().unwrap();
        let sink = pipe.by_name("out").unwrap().downcast::<AppSink>().unwrap();
        let pending: Pending = Default::default();

        if let Some(dec) = pipe.by_name("dec") {
            // WebRTC n'envoie jamais d'images dans le désordre : inutile d'en garder en réserve pour les trier.
            if codec == "H264" && dec.find_property("compliance").is_some() { dec.set_property_from_str("compliance", "flexible") }
            let (h, p) = (hub.clone(), pending.clone());
            dec.static_pad("src").unwrap().add_probe(gst::PadProbeType::BUFFER, move |pad, info| {
                let dims = pad.current_caps().and_then(|c| { let s = c.structure(0)?; Some((s.get::<i32>("width").ok()? as u32, s.get::<i32>("height").ok()? as u32)) });
                if let (Some((w, hh)), Some(gst::PadProbeData::Buffer(b))) = (dims, &mut info.data) {
                    // Le cadre se choisit sur l'image droite, puis se découpe dans celle du capteur.
                    let t = way(&p, b.pts());
                    let up = t.size((w, hh));
                    let c = t.back(crop(&h, up.0, up.1), (w, hh));
                    h.get().stats.size = up;
                    let b = b.make_mut();
                    // Le décodeur pose parfois son propre recadrage : on le remplace.
                    if let Some(mut m) = b.meta_mut::<VideoCropMeta>() { m.set_rect((c.x, c.y, c.w, c.h)) } else { VideoCropMeta::add(b, (c.x, c.y, c.w, c.h)); }
                }
                gst::PadProbeReturn::Ok
            });
        }
        let (h, p, mut fond) = (hub.clone(), pending.clone(), Fond::default());
        sink.set_callbacks(AppSinkCallbacks::builder().new_sample(move |s| {
            let sample = s.pull_sample().map_err(|_| gst::FlowError::Eos)?;
            deliver(&h, &p, &sample, hw, &mut fond).ok_or(gst::FlowError::Error)?;
            Ok(gst::FlowSuccess::Ok)
        }).build());

        let post = hw.then(|| (pipe.by_name("post").unwrap(), pipe.by_name("size").unwrap()));
        let soft = pipe.by_name("soft").map(|e| (e, hub.gpu.ready()));
        if let Some((e, gpu)) = &soft { soft_caps(e, *gpu) }
        let d = Decoder { pipe, src, post, soft, shape: (target(hub), Turn::None), pending, start: Instant::now(), hw };
        d.apply();
        d.pipe.set_state(gst::State::Playing).map_err(|_| "le décodeur refuse de démarrer".to_string())?;
        Ok(d)
    }

    fn apply(&self) {
        let Some((post, size)) = &self.post else { return };
        let ((full, framing, mirror), turn) = self.shape;
        // La carte graphique découpe et met à l'échelle ; une image à redresser l'est ensuite, miroir compris.
        let (w, h) = turn.size(full);
        post.set_property("add-borders", framing == Framing::Fit);
        post.set_property_from_str("video-direction", if mirror && turn == Turn::None { "horiz" } else { "identity" });
        size.set_property("caps", gst::Caps::builder("video/x-raw").field("format", "NV12").field("width", w as i32).field("height", h as i32).field("pixel-aspect-ratio", gst::Fraction::new(1, 1)).build());
    }

    pub fn push(&mut self, hub: &Hub, data: Vec<u8>, at: Instant, turn: Turn) {
        let t = (target(hub), turn);
        if t != self.shape {
            self.shape = t;
            self.apply();
        }
        if let Some((e, gpu)) = &mut self.soft {
            let now = hub.gpu.ready();
            if now != *gpu { *gpu = now; soft_caps(e, now) }
        }
        let pts = self.start.elapsed().as_nanos() as u64;
        {
            let mut p = self.pending.lock().unwrap();
            p.push_back((pts, at, turn));
            if p.len() > 120 { p.pop_front(); }
        }
        let mut b = gst::Buffer::from_mut_slice(data);
        b.get_mut().unwrap().set_pts(gst::ClockTime::from_nseconds(pts));
        let _ = self.src.push_buffer(b);
    }

    pub fn error(&self) -> Option<String> {
        let m = self.pipe.bus()?.pop_filtered(&[gst::MessageType::Error])?;
        match m.view() {
            gst::MessageView::Error(e) => Some(e.error().to_string()),
            _ => None,
        }
    }
}
impl Drop for Decoder {
    fn drop(&mut self) {
        let _ = self.pipe.set_state(gst::State::Null);
    }
}

/// La carte graphique prend l'image du décodeur telle quelle ; le processeur travaille en YUY2.
fn soft_caps(e: &gst::Element, gpu: bool) {
    let b = gst::Caps::builder("video/x-raw");
    e.set_property("caps", if gpu { b.field("format", gst::List::new(["I420", "NV12"])).build() } else { b.field("format", "YUY2").build() });
}

fn crop(hub: &Hub, w: u32, h: u32) -> Crop {
    let (out, framing, _) = target(hub);
    let fill = framing == Framing::Fill;
    let mut s = hub.get();
    let (mut zoom, mut pan) = (s.cfg.zoom, s.cfg.pan);
    if s.cfg.auto {
        let v = s.follow.step(View::from_pan((w, h), out, fill, zoom, pan), Instant::now());
        (zoom, pan) = (v.zoom, v.pan((w, h), out, fill));
    } else { s.follow = Default::default() }
    let c = Crop::new(w, h, out, fill, zoom, pan);
    s.view = (zoom, pan);
    s.cropped = Some((c, (w, h)));
    c
}

fn deliver(hub: &Hub, pending: &Mutex<VecDeque<(u64, Instant, Turn)>>, sample: &gst::Sample, hw: bool, fond: &mut Fond) -> Option<()> {
    let buf = sample.buffer()?;
    let info = gstreamer_video::VideoInfo::from_caps(sample.caps()?).ok()?;
    let frame = gstreamer_video::VideoFrameRef::from_buffer_ref_readable(buf, &info).ok()?;
    let turn = way(pending, buf.pts());
    // Certains téléphones filment en « pleine échelle » ; les applications attendent l'échelle vidéo.
    let full = info.colorimetry().range() == gstreamer_video::VideoColorRange::Range0_255;
    let up = turn.size((info.width(), info.height()));
    // Avec le décodeur matériel, le cadre est déjà découpé, et le miroir déjà fait si l'image était droite.
    let (size, mirror) = if hw { ((up.0 & !1, up.1 & !1), target(hub).2 && turn != Turn::None) } else { let t = target(hub); (t.0, t.2) };
    let cut = if hw { Crop::full(up.0 & !1, up.1 & !1) } else { hub.get().stats.size = up; crop(hub, up.0, up.1) };
    let (data, more) = by_gpu(hub, &frame, turn, full, size, mirror, cut).or_else(|| Some((by_cpu(hub, &frame, turn, full, size, mirror, cut, fond)?, vec![])))?;
    let (w, h) = size;
    let pts = buf.pts().map(|p| p.nseconds());
    let mut p = pending.lock().unwrap();
    while let Some((t, at, _)) = p.pop_front() {
        if Some(t) >= pts {
            let ms = at.elapsed().as_secs_f32() * 1000.0;
            let mut s = hub.get();
            s.stats.pc_ms = if s.stats.pc_ms == 0.0 { ms } else { s.stats.pc_ms * 0.9 + ms * 0.1 };
            break;
        }
    }
    drop(p);
    hub.publish(Frame { w, h, data, more, at: Instant::now() });
    Some(())
}

type Raw<'a> = gstreamer_video::VideoFrameRef<&'a gst::BufferRef>;
type Made = (Pixels, Vec<(u32, u32, Pixels)>);

fn by_gpu(hub: &Hub, f: &Raw, turn: Turn, full: bool, size: (u32, u32), mirror: bool, crop: Crop) -> Option<Made> {
    let plane = |i: u32| Some(Plane(f.plane_data(i).ok()?, f.plane_stride()[i as usize] as usize));
    let chroma2 = match f.format() { VideoFormat::Nv12 => None, VideoFormat::I420 => Some(plane(2)?), _ => return None };
    let src = Input { w: f.width(), h: f.height(), luma: plane(0)?, chroma: plane(1)?, chroma2, full };
    let picture = hub.picture.lock().unwrap().clone();
    let (shot, wishes) = {
        let s = hub.get();
        let c = &s.cfg;
        let shot = Shot { size, crop: turn.back(crop, (src.w, src.h)), turn, mirror, back: c.back, glow: c.glow.clamp(0.0, 1.0), picture: picture.filter(|_| c.back == Back::Picture) };
        let wish = |(w, h)| Wish { w, h, format: Format::Yuy2, look: c.look };
        let other = s.pw_size.filter(|o| s.pw_live && *o != size);
        (shot, std::iter::once(size).chain(other).map(wish).collect::<Vec<_>>())
    };
    let mut out = hub.gpu.render(&src, &shot, &wishes)?.into_iter();
    let first = out.next()?;
    Some((first, wishes[1..].iter().zip(out).map(|(w, p)| (w.w, w.h, p)).collect()))
}

/// Repli sans carte graphique utilisable.
fn by_cpu(hub: &Hub, f: &Raw, turn: Turn, full: bool, size: (u32, u32), mirror: bool, crop: Crop, fond: &mut Fond) -> Option<Pixels> {
    let (w, h) = (f.width(), f.height());
    let line = w as usize * 2;
    let stride = |p: usize| f.plane_stride()[p] as usize;
    let plane = |p: u32| f.plane_data(p).ok();
    let mut data = Vec::with_capacity(line * h as usize);
    match f.format() {
        VideoFormat::Nv12 => yuy2::from_nv12(plane(0)?, stride(0), plane(1)?, stride(1), w as usize, h as usize, &mut data),
        VideoFormat::I420 => yuy2::from_i420(plane(0)?, stride(0), plane(1)?, plane(2)?, stride(1), w as usize, h as usize, &mut data),
        _ => for r in plane(0)?.chunks(stride(0)).take(h as usize) { data.extend_from_slice(r.get(..line)?) }
    }
    if data.len() != line * h as usize { return None }
    let (mut w, mut h) = (w, h);
    // Le miroir se fait en redressant, sinon en recadrant : jamais deux fois.
    let straight = turn == Turn::None;
    if !straight { (data, w, h) = yuy2::turn(&data, w, h, turn, mirror) }
    let mirror = mirror && straight;
    // Un miroir en redressant retourne aussi la zone à garder.
    let crop = if straight || !target(hub).2 { crop } else { Crop { x: w.saturating_sub(crop.x + crop.w), ..crop } };
    if (w, h) != size || crop != Crop::full(w, h) || mirror {
        let mut out = vec![0; (size.0 * size.1 * 2) as usize];
        yuy2::scale(&data, w, h, crop, mirror, &mut out, size.0, size.1);
        data = out;
    }
    if full { yuy2::adjust(&mut data, Default::default(), true) }
    fond.apply(hub, &mut data, size.0 as usize, size.1 as usize);
    yuy2::adjust(&mut data, hub.get().cfg.look, false);
    Some(Pixels::Own(data))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    /// Encode une vraie vidéo, moitié gauche noire et moitié droite blanche.
    fn encode(w: i32, h: i32) -> Vec<Vec<u8>> {
        let enc = gst::parse::launch(&format!("appsrc name=i format=time caps=video/x-raw,format=I420,width={w},height={h},framerate=30/1 ! openh264enc ! h264parse ! video/x-h264,stream-format=byte-stream,alignment=au ! appsink name=o sync=false")).unwrap().downcast::<gst::Pipeline>().unwrap();
        let (i, o) = (enc.by_name("i").unwrap().downcast::<AppSrc>().unwrap(), enc.by_name("o").unwrap().downcast::<AppSink>().unwrap());
        enc.set_state(gst::State::Playing).unwrap();
        for n in 0..12u64 {
            let mut d = vec![128u8; (w * h * 3 / 2) as usize];
            for (k, p) in d[..(w * h) as usize].iter_mut().enumerate() { *p = if (k as i32 % w) < w / 2 { 16 } else { 235 } }
            let mut b = gst::Buffer::from_mut_slice(d);
            b.get_mut().unwrap().set_pts(gst::ClockTime::from_mseconds(n * 33));
            i.push_buffer(b).unwrap();
        }
        i.end_of_stream().unwrap();
        let mut out = vec![];
        while let Ok(s) = o.pull_sample() { out.push(s.buffer().unwrap().map_readable().unwrap().to_vec()) }
        enc.set_state(gst::State::Null).unwrap();
        out
    }
    /// La fait passer par le décodeur.
    fn passe(hub: &Arc<Hub>, w: i32, h: i32, sw: bool, set: impl FnOnce(&mut crate::hub::State)) -> Vec<Arc<Frame>> {
        set(&mut hub.get());
        let mut dec = Decoder::new(hub, "H264", sw).unwrap();
        let mut out = vec![];
        for d in encode(w, h) {
            dec.push(hub, d, Instant::now(), Turn::None);
            hub.wait(Duration::from_millis(1500));
            if let Some(e) = dec.error() { panic!("{e}") }
            out.extend(hub.latest());
        }
        out
    }
    fn luma(f: &Frame, x: f32, y: f32) -> u8 {
        f.data[((y * f.h as f32) as usize * f.w as usize + (x * f.w as f32) as usize) * 2]
    }
    /// Avec les shaders (`gpu`) ou sans.
    fn hub(gpu: bool) -> Option<Arc<Hub>> {
        gst::init().unwrap();
        let hub = Hub::for_test();
        if gpu { hub.gpu.put(crate::gpu::tests::soft()?) }
        Some(hub)
    }
    fn verifie(sw: bool, gpu: bool) {
        let new = || hub(gpu);
        if new().is_none() { return }
        for (w, h) in [(1920, 1080), (1280, 720), (1080, 1920)] {
            let f = passe(&new().unwrap(), w, h, sw, |_| ());
            let f = f.last().unwrap_or_else(|| panic!("aucune image en {w}x{h}"));
            assert_eq!((f.w, f.h), (1920, 1080));
            assert!(luma(f, 0.2, 0.5) < 40 && luma(f, 0.8, 0.5) > 200, "{w}x{h}");
        }
        let f = passe(&new().unwrap(), 1920, 1080, sw, |s| s.cfg.mirror = true);
        assert!(luma(f.last().unwrap(), 0.2, 0.5) > 200, "miroir");
        let f = passe(&new().unwrap(), 1920, 1080, sw, |s| (s.cfg.zoom, s.cfg.pan) = (2.0, [1.0, 0.0]));
        assert!(luma(f.last().unwrap(), 0.1, 0.5) > 200, "zoom à droite");
        let f = passe(&new().unwrap(), 1080, 1920, sw, |s| s.cfg.framing = Framing::Fit);
        assert!(luma(f.last().unwrap(), 0.95, 0.5) < 40 && luma(f.last().unwrap(), 0.6, 0.5) > 200, "bandes noires");
    }
    /// Une application en 360p ne change rien pour les autres.
    fn tailles(gpu: bool) {
        let Some(hub) = hub(gpu) else { return };
        let f = passe(&hub, 1920, 1080, true, |s| (s.pw_live, s.pw_size) = (true, Some((640, 360))));
        let f = f.last().unwrap();
        assert_eq!((f.w, f.h, f.more.len()), (1920, 1080, gpu as usize));
        for (w, h) in [(640, 360), (1280, 720), (1920, 1080)] {
            let mut d = vec![0; (w * h * 2) as usize];
            hub.render(&mut d, w, h);
            let l = |x: u32| d[((h / 2 * w + x) * 2) as usize];
            assert!(l(w / 5) < 40 && l(w * 4 / 5) > 200, "{w}x{h}");
        }
    }
    #[test]
    fn tailles_processeur() { tailles(false) }
    #[test]
    fn tailles_shaders() { tailles(true) }
    /// On tourne le téléphone en pleine liaison : l'image change de sens sans que le décodeur redémarre.
    fn tourne(sw: bool, gpu: bool) {
        let Some(hub) = hub(gpu) else { return };
        let mut dec = Decoder::new(&hub, "H264", sw).unwrap();
        for (w, h) in [(1920, 1080), (1080, 1920), (1920, 1080)] {
            for d in encode(w, h) {
                dec.push(&hub, d, Instant::now(), Turn::None);
                hub.wait(Duration::from_millis(1500));
                if let Some(e) = dec.error() { panic!("{w}x{h} : {e}") }
            }
            let f = hub.latest().unwrap();
            assert_eq!(hub.get().stats.size, (w as u32, h as u32));
            assert_eq!((f.w, f.h), (1920, 1080));
            assert!(luma(&f, 0.2, 0.5) < 40 && luma(&f, 0.8, 0.5) > 200, "{w}x{h}");
        }
        // Le capteur, lui, ne tourne pas : noir à gauche et blanc à droite, avec l'angle pour redresser.
        for (t, mirror, size, dark, light) in [
            (Turn::Right, false, (1080, 1920), (0.5, 0.1), (0.5, 0.9)),
            (Turn::Left, false, (1080, 1920), (0.5, 0.9), (0.5, 0.1)),
            (Turn::Half, false, (1920, 1080), (0.8, 0.5), (0.2, 0.5)),
            (Turn::Half, true, (1920, 1080), (0.2, 0.5), (0.8, 0.5)),
        ] {
            hub.get().cfg.mirror = mirror;
            for d in encode(1920, 1080) {
                dec.push(&hub, d, Instant::now(), t);
                hub.wait(Duration::from_millis(1500));
                if let Some(e) = dec.error() { panic!("{t:?} : {e}") }
            }
            let f = hub.latest().unwrap();
            assert_eq!((hub.get().stats.size, (f.w, f.h)), (size, (1920, 1080)), "{t:?}");
            assert!(luma(&f, dark.0, dark.1) < 40 && luma(&f, light.0, light.1) > 200, "{t:?} miroir {mirror}");
        }
    }
    #[test]
    fn processeur_tourne() { tourne(true, false) }
    #[test]
    fn shaders_tournent() { tourne(true, true) }
    /// Le profil High pourrait garder des images en réserve : chacune doit sortir sans attendre la suivante.
    fn aussitot(sw: bool) {
        gst::init().unwrap();
        let hub = Hub::for_test();
        let raw = include_bytes!("../essais/high.h264");
        // Chaque image commence par un délimiteur (NAL de type 9).
        let mut cuts: Vec<usize> = raw.windows(5).enumerate().filter(|(_, w)| w[..4] == [0, 0, 0, 1] && w[4] & 31 == 9).map(|(i, _)| i).collect();
        cuts.push(raw.len());
        assert_eq!(cuts.len(), 13);
        let mut dec = Decoder::new(&hub, "H264", sw).unwrap();
        for (n, c) in cuts.windows(2).enumerate() {
            let before = hub.latest().map(|f| f.at);
            dec.push(&hub, raw[c[0]..c[1]].to_vec(), Instant::now(), Turn::None);
            let end = Instant::now() + Duration::from_secs(2);
            while hub.latest().map(|f| f.at) == before && Instant::now() < end { hub.wait(Duration::from_millis(20)) }
            assert!(hub.latest().map(|f| f.at) != before, "l'image {n} est retenue par le décodeur");
        }
    }
    #[test]
    fn processeur_sans_retard() {
        gst::init().unwrap();
        if gst::ElementFactory::find("avdec_h264").is_none() { return eprintln!("OpenH264 seul : le téléphone n'enverra pas ce profil") }
        aussitot(true)
    }
    #[test]
    fn processeur() { verifie(true, false) }
    #[test]
    fn shaders() { verifie(true, true) }
    #[test]
    fn carte_graphique() {
        gst::init().unwrap();
        if gst::ElementFactory::find("vah264dec").is_none() { return eprintln!("pas de décodeur matériel ici") }
        for gpu in [false, true] {
            verifie(false, gpu);
            tourne(false, gpu);
        }
        aussitot(false);
    }
}
