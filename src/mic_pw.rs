//! Micro du téléphone, présenté au PC comme un micro « Mirette ».
//! Le téléphone n'ouvre le sien que lorsqu'une application écoute.
use crate::hub::Hub;
use gstreamer::{self as gst, prelude::*};
use gstreamer_app::{AppSink, AppSinkCallbacks, AppSrc};
use pipewire as pw;
use pw::spa::{self, pod::{Object, Pod, Value, serialize::PodSerializer}, utils::Direction};
use std::{collections::VecDeque, sync::Arc, time::Duration};

const RATE: usize = 48000;
/// Réserve gardée contre les à-coups du Wi-Fi, et au-delà de laquelle on rattrape le retard.
const RESERVE: usize = RATE / 25;
const MAX: usize = RATE * 15 / 100;

/// Son décodé en attente de lecture.
#[derive(Default)]
pub struct Sound { q: VecDeque<f32>, ready: bool }
impl Sound {
    fn put(&mut self, s: impl Iterator<Item = f32>) {
        self.q.extend(s);
        if self.q.len() > MAX { self.q.drain(..self.q.len() - RESERVE); }
    }
    fn take(&mut self, out: &mut [u8]) {
        if self.q.len() >= RESERVE { self.ready = true }
        for o in out.chunks_exact_mut(4) {
            let v = if self.ready { self.q.pop_front() } else { None };
            if v.is_none() { self.ready = false }
            o.copy_from_slice(&v.unwrap_or(0.0).to_le_bytes());
        }
    }
    pub fn clear(&mut self) { *self = Self::default() }
}

/// Suppression du bruit par RNNoise, par tranches de 10 ms.
#[derive(Default)]
struct Voice { net: Option<Box<nnnoiseless::DenoiseState<'static>>>, wait: Vec<f32> }
impl Voice {
    fn clean(&mut self, s: impl Iterator<Item = f32>) -> Vec<f32> {
        const N: usize = nnnoiseless::DenoiseState::FRAME_SIZE;
        let net = self.net.get_or_insert_with(nnnoiseless::DenoiseState::new);
        // RNNoise attend l'échelle des échantillons 16 bits.
        self.wait.extend(s.map(|v| v * 32768.0));
        let mut out = vec![];
        while self.wait.len() >= N {
            let mut o = [0f32; N];
            net.process_frame(&mut o, &self.wait[..N]);
            self.wait.drain(..N);
            out.extend(o.map(|v| (v / 32768.0).clamp(-1.0, 1.0)));
        }
        out
    }
}

pub struct Decoder { pipe: gst::Pipeline, src: AppSrc }
impl Decoder {
    pub fn new(hub: &Arc<Hub>) -> Result<Decoder, String> {
        let pipe = gst::parse::launch("appsrc name=in is-live=true format=time do-timestamp=true caps=audio/x-opus,channel-mapping-family=0,channels=1,rate=48000 ! opusdec ! audioconvert ! audioresample ! audio/x-raw,format=F32LE,rate=48000,channels=1,layout=interleaved ! appsink name=out sync=false").map_err(|e| e.to_string())?.downcast::<gst::Pipeline>().unwrap();
        let src = pipe.by_name("in").unwrap().downcast::<AppSrc>().unwrap();
        let h = hub.clone();
        let mut voice = Voice::default();
        pipe.by_name("out").unwrap().downcast::<AppSink>().unwrap().set_callbacks(AppSinkCallbacks::builder().new_sample(move |s| {
            let s = s.pull_sample().map_err(|_| gst::FlowError::Eos)?;
            if let Some(m) = s.buffer().and_then(|b| b.map_readable().ok()) {
                let raw = m.chunks_exact(4).map(|b| f32::from_le_bytes(b.try_into().unwrap()));
                let quiet = h.get().cfg.quiet;
                if quiet { h.sound.lock().unwrap().put(voice.clean(raw).into_iter()) } else { voice = Voice::default(); h.sound.lock().unwrap().put(raw) }
            }
            Ok(gst::FlowSuccess::Ok)
        }).build());
        pipe.set_state(gst::State::Playing).map_err(|_| "le décodeur du son refuse de démarrer".to_string())?;
        Ok(Decoder { pipe, src })
    }
    pub fn push(&self, data: Vec<u8>) { let _ = self.src.push_buffer(gst::Buffer::from_mut_slice(data)); }
}
impl Drop for Decoder {
    fn drop(&mut self) { let _ = self.pipe.set_state(gst::State::Null); }
}

pub fn start(hub: Arc<Hub>) {
    std::thread::Builder::new().name("micro".into()).spawn(move || loop {
        if hub.get().cfg.mic {
            if let Err(e) = run(&hub) { eprintln!("micro : {e}") }
            hub.update(|s| s.mic_live = false);
        }
        std::thread::sleep(Duration::from_millis(500));
    }).unwrap();
}

fn run(hub: &Arc<Hub>) -> Result<(), pw::Error> {
    pw::init();
    let ml = pw::main_loop::MainLoopRc::new(None)?;
    let ctx = pw::context::ContextRc::new(&ml, None)?;
    let core = ctx.connect_rc(None)?;
    let quit = ml.clone();
    let _core = core.add_listener_local().error(move |id, _, _, m| { if id == 0 { eprintln!("micro : {m}"); quit.quit() } }).register();
    let stream = pw::stream::StreamRc::new(core.clone(), "mirette-micro", pw::properties::properties! {
        *pw::keys::NODE_NAME => "mirette-micro",
        *pw::keys::NODE_DESCRIPTION => "Mirette",
        *pw::keys::NODE_NICK => "Mirette",
        *pw::keys::NODE_LATENCY => "480/48000",
        *pw::keys::MEDIA_CLASS => "Audio/Source",
        *pw::keys::MEDIA_TYPE => "Audio",
        *pw::keys::MEDIA_CATEGORY => "Capture",
        *pw::keys::MEDIA_ROLE => "Communication",
        // Jamais choisi d'office à la place du micro habituel.
        "priority.session" => "100",
    })?;
    let h = hub.clone();
    let _stream = stream.add_local_listener::<()>()
        .state_changed({ let h = hub.clone(); move |_, _, _, new| {
            let on = matches!(new, pw::stream::StreamState::Streaming);
            if on { h.sound.lock().unwrap().clear() }
            h.update(|s| s.mic_live = on);
        } })
        .process(move |s, ()| {
            let Some(mut b) = s.dequeue_buffer() else { return };
            let want = b.requested() as usize;
            let Some(d) = b.datas_mut().first_mut() else { return };
            let mut n = 0;
            if let Some(m) = d.data() {
                n = m.len() / 4;
                if want > 0 { n = n.min(want) }
                h.sound.lock().unwrap().take(&mut m[..n * 4]);
            }
            let c = d.chunk_mut();
            *c.offset_mut() = 0;
            *c.stride_mut() = 4;
            *c.size_mut() = n as u32 * 4;
        })
        .register()?;
    let mut i = spa::param::audio::AudioInfoRaw::new();
    i.set_format(spa::param::audio::AudioFormat::F32LE);
    i.set_rate(RATE as u32);
    i.set_channels(1);
    let mut pos = [0; spa::param::audio::MAX_CHANNELS];
    pos[0] = spa::sys::SPA_AUDIO_CHANNEL_MONO;
    i.set_position(pos);
    let pod = PodSerializer::serialize(std::io::Cursor::new(vec![]), &Value::Object(Object { type_: spa::sys::SPA_TYPE_OBJECT_Format, id: spa::sys::SPA_PARAM_EnumFormat, properties: i.into() })).unwrap().0.into_inner();
    stream.connect(Direction::Output, None, pw::stream::StreamFlags::MAP_BUFFERS, &mut [Pod::from_bytes(&pod).unwrap()])?;
    let (q, h) = (ml.clone(), hub.clone());
    let timer = ml.loop_().add_timer(move |_| if !h.get().cfg.mic { q.quit() });
    timer.update_timer(Some(Duration::from_millis(300)), Some(Duration::from_millis(300)));
    ml.run();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn souffle_retire() {
        // Un ventilateur, par paquets qui ne tombent pas juste sur 10 ms.
        let (mut seed, mut low) = (88172645463325252u64, 0f32);
        let noise: Vec<f32> = (0..RATE * 3).map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            low = low * 0.95 + ((seed >> 40) as f32 / (1u64 << 24) as f32 - 0.5) * 0.03;
            low
        }).collect();
        let mut v = Voice::default();
        let out: Vec<f32> = noise.chunks(700).flat_map(|c| v.clean(c.iter().copied())).collect();
        assert!(noise.len() - out.len() < 480);
        let force = |s: &[f32]| (s.iter().map(|v| v * v).sum::<f32>() / s.len() as f32).sqrt();
        assert!(force(&out[RATE * 2..]) < force(&noise) / 20.0, "{} {}", force(&out[RATE * 2..]), force(&noise));
    }
    #[test]
    fn son_en_reserve_puis_borne() {
        let mut s = Sound::default();
        let mut b = [1u8; 40];
        s.put((0..100).map(|_| 0.5));
        s.take(&mut b);
        assert!(b.iter().all(|x| *x == 0), "on attend la réserve avant de jouer");
        s.put((0..RESERVE).map(|_| 0.5));
        s.take(&mut b);
        assert_eq!(b[..4], 0.5f32.to_le_bytes());
        s.put((0..MAX * 2).map(|_| 0.5));
        assert_eq!(s.q.len(), RESERVE, "le retard ne s'accumule pas");
    }
}
