//! Décodage : la carte graphique si possible, le processeur sinon. Rien n'est mis en attente.
use crate::{follow::View, hub::{self, Frame, Framing, Hub}, yuy2::{self, Crop, Turn}};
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

/// Taille de sortie : celle demandée par l'application, sinon le réglage.
fn target(hub: &Hub) -> ((u32, u32), Framing, bool) {
    let s = hub.get();
    (s.pw_size.filter(|_| s.pw_live).unwrap_or(s.cfg.size()), s.cfg.framing, s.cfg.mirror)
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
            format!("{head} ! {sw} ! videoconvertscale n-threads=2 ! video/x-raw,format={{I420,NV12,YUY2}} ! {tail}")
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
        let (h, p, mut fond) = (hub.clone(), pending.clone(), crate::fond::Fond::default());
        sink.set_callbacks(AppSinkCallbacks::builder().new_sample(move |s| {
            let sample = s.pull_sample().map_err(|_| gst::FlowError::Eos)?;
            deliver(&h, &p, &sample, hw, &mut fond).ok_or(gst::FlowError::Error)?;
            Ok(gst::FlowSuccess::Ok)
        }).build());

        let post = hw.then(|| (pipe.by_name("post").unwrap(), pipe.by_name("size").unwrap()));
        let d = Decoder { pipe, src, post, shape: (target(hub), Turn::None), pending, start: Instant::now(), hw };
        d.apply();
        // Les fils de GStreamer passent devant le reste du PC, eux aussi.
        if let Some(b) = d.pipe.bus() {
            b.set_sync_handler(|_, m| {
                if let gst::MessageView::StreamStatus(s) = m.view() { if s.get().0 == gst::StreamStatusType::Enter { crate::rang::monter() } }
                gst::BusSyncReply::Pass
            });
        }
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

fn deliver(hub: &Hub, pending: &Mutex<VecDeque<(u64, Instant, Turn)>>, sample: &gst::Sample, hw: bool, fond: &mut crate::fond::Fond) -> Option<()> {
    let buf = sample.buffer()?;
    let info = gstreamer_video::VideoInfo::from_caps(sample.caps()?).ok()?;
    let frame = gstreamer_video::VideoFrameRef::from_buffer_ref_readable(buf, &info).ok()?;
    let (w, h) = (info.width(), info.height());
    let line = w as usize * 2;
    let stride = |p: usize| frame.plane_stride()[p] as usize;
    let plane = |p: u32| frame.plane_data(p).ok();
    let mut data = hub::buffer(line * h as usize);
    match info.format() {
        VideoFormat::Nv12 => yuy2::from_nv12(plane(0)?, stride(0), plane(1)?, stride(1), w as usize, &mut data),
        VideoFormat::I420 => yuy2::from_i420(plane(0)?, stride(0), (plane(1)?, stride(1)), (plane(2)?, stride(2)), w as usize, &mut data),
        _ => for (o, r) in data.chunks_exact_mut(line).zip(plane(0)?.chunks(stride(0))) { o.copy_from_slice(r.get(..line)?) }
    }
    let (mut w, mut h) = (w, h);
    let t = way(pending, buf.pts());
    if t != Turn::None {
        let (o, ow, oh) = yuy2::turn(&data, w, h, t, hw && target(hub).2);
        hub::give_back(std::mem::replace(&mut data, o));
        (w, h) = (ow, oh);
    }
    if !hw {
        hub.get().stats.size = (w, h);
        let ((ow, oh), _, mirror) = target(hub);
        let c = crop(hub, w, h);
        // Rien à découper : l'image est déjà la bonne.
        if mirror || (w, h) != (ow, oh) || c != Crop::full(w, h) {
            let mut out = hub::buffer((ow * oh * 2) as usize);
            yuy2::scale(&data, w, h, c, mirror, &mut out, ow, oh);
            hub::give_back(std::mem::replace(&mut data, out));
            (w, h) = (ow, oh);
        }
    }
    // Certains téléphones filment en « pleine échelle » ; les applications attendent l'échelle vidéo.
    let full = info.colorimetry().range() == gstreamer_video::VideoColorRange::Range0_255;
    if full { yuy2::adjust(&mut data, Default::default(), true) }
    fond.apply(hub, &mut data, w as usize, h as usize);
    let look = hub.get().cfg.look;
    yuy2::adjust(&mut data, look, false);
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
    hub.publish(Frame { w, h, data, at: Instant::now() });
    Some(())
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
    fn passe(w: i32, h: i32, sw: bool, set: impl FnOnce(&mut crate::hub::State)) -> Vec<Arc<Frame>> {
        gst::init().unwrap();
        let hub = Hub::for_test();
        set(&mut hub.get());
        let mut dec = Decoder::new(&hub, "H264", sw).unwrap();
        let mut out = vec![];
        for d in encode(w, h) {
            dec.push(&hub, d, Instant::now(), Turn::None);
            hub.wait(Duration::from_millis(300));
            if let Some(e) = dec.error() { panic!("{e}") }
            out.extend(hub.latest());
        }
        out
    }
    fn luma(f: &Frame, x: f32, y: f32) -> u8 {
        f.data[((y * f.h as f32) as usize * f.w as usize + (x * f.w as f32) as usize) * 2]
    }
    fn verifie(sw: bool) {
        for (w, h) in [(1920, 1080), (1280, 720), (1080, 1920)] {
            let f = passe(w, h, sw, |_| ());
            let f = f.last().unwrap_or_else(|| panic!("aucune image en {w}x{h}"));
            assert_eq!((f.w, f.h), (1920, 1080));
            assert!(luma(f, 0.2, 0.5) < 40 && luma(f, 0.8, 0.5) > 200, "{w}x{h}");
        }
        let f = passe(1920, 1080, sw, |s| s.cfg.mirror = true);
        assert!(luma(f.last().unwrap(), 0.2, 0.5) > 200, "miroir");
        let f = passe(1920, 1080, sw, |s| (s.cfg.zoom, s.cfg.pan) = (2.0, [1.0, 0.0]));
        assert!(luma(f.last().unwrap(), 0.1, 0.5) > 200, "zoom à droite");
        let f = passe(1080, 1920, sw, |s| s.cfg.framing = Framing::Fit);
        assert!(luma(f.last().unwrap(), 0.95, 0.5) < 40 && luma(f.last().unwrap(), 0.6, 0.5) > 200, "bandes noires");
    }
    /// On tourne le téléphone en pleine liaison : l'image change de sens sans que le décodeur redémarre.
    fn tourne(sw: bool) {
        gst::init().unwrap();
        let hub = Hub::for_test();
        let mut dec = Decoder::new(&hub, "H264", sw).unwrap();
        for (w, h) in [(1920, 1080), (1080, 1920), (1920, 1080)] {
            for d in encode(w, h) {
                dec.push(&hub, d, Instant::now(), Turn::None);
                hub.wait(Duration::from_millis(300));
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
                hub.wait(Duration::from_millis(300));
                if let Some(e) = dec.error() { panic!("{t:?} : {e}") }
            }
            let f = hub.latest().unwrap();
            assert_eq!((hub.get().stats.size, (f.w, f.h)), (size, (1920, 1080)), "{t:?}");
            assert!(luma(&f, dark.0, dark.1) < 40 && luma(&f, light.0, light.1) > 200, "{t:?} miroir {mirror}");
        }
    }
    #[test]
    fn processeur_tourne() { tourne(true) }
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
    fn processeur() { verifie(true) }
    #[test]
    fn carte_graphique() {
        gst::init().unwrap();
        if gst::ElementFactory::find("vah264dec").is_none() { return eprintln!("pas de décodeur matériel ici") }
        verifie(false);
        aussitot(false);
        tourne(false);
    }
}
