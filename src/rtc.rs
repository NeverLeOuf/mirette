//! Liaison WebRTC avec le téléphone : une seule à la fois, la dernière gagne.
use crate::{hub::{Hub, Info}, net, video::Decoder};
use std::{
    net::{IpAddr, SocketAddr, UdpSocket},
    sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}, mpsc::{self, Receiver, RecvTimeoutError, Sender}},
    thread::JoinHandle,
    time::{Duration, Instant},
};
use str0m::{Candidate, Event, IceConnectionState, Input, Output, Rtc, RtcConfig, change::SdpOffer, channel::ChannelId, media::{KeyframeRequestKind, MediaKind, Mid}, net::{Protocol, Receive}};

pub enum Ev {
    Packet(SocketAddr, SocketAddr, Vec<u8>),
    Say(String),
    Stop,
}

static CURRENT: Mutex<Option<(Sender<Ev>, JoinHandle<()>)>> = Mutex::new(None);

/// Coupe la liaison en cours et attend que ses ports soient libres.
pub fn stop() {
    halt(&mut CURRENT.lock().unwrap());
}
fn halt(cur: &mut Option<(Sender<Ev>, JoinHandle<()>)>) {
    if let Some((tx, j)) = cur.take() {
        let _ = tx.send(Ev::Stop);
        let _ = j.join();
    }
}

pub fn accept(hub: &Arc<Hub>, sdp: &str, name: String) -> Result<String, String> {
    // Les adresses annoncées par le téléphone sont masquées (.local) : c'est lui qui nous joint.
    let sdp: String = sdp.lines().filter(|l| !l.starts_with("a=candidate")).map(|l| format!("{l}\r\n")).collect();
    let offer = SdpOffer::from_sdp_string(&sdp).map_err(|e| e.to_string())?;
    let mut rtc = RtcConfig::new().clear_codecs().enable_opus(true, false).enable_h264(true).enable_vp9(true).enable_vp8(true)
        .set_reordering_size_video(256).set_stats_interval(Some(Duration::from_secs(1))).build(Instant::now());

    // L'offre est validée avant de couper la liaison existante.
    let mut cur = CURRENT.lock().unwrap();
    let port = hub.get().cfg.port;
    let answer = {
        let ips = net::addresses();
        for (_, ip) in &ips {
            let c = Candidate::host(SocketAddr::new(IpAddr::V4(*ip), port), "udp").map_err(|e| e.to_string())?;
            rtc.add_local_candidate(c);
        }
        if ips.is_empty() { return Err("le PC n'est relié à aucun réseau".into()) }
        rtc.sdp_api().accept_offer(offer).map_err(|e| e.to_string())?.to_sdp_string()
    };
    halt(&mut cur);

    let (tx, rx) = mpsc::channel();
    let alive = Arc::new(AtomicBool::new(true));
    let mut socks = vec![];
    for (_, ip) in net::addresses() {
        let Ok(s) = UdpSocket::bind((ip, port)) else { continue };
        grow_buffer(&s);
        s.set_read_timeout(Some(Duration::from_millis(100))).ok();
        let (r, tx, alive, local) = (s.try_clone().map_err(|e| e.to_string())?, tx.clone(), alive.clone(), s.local_addr().unwrap());
        std::thread::spawn(move || {
            let mut b = [0u8; 2048];
            while alive.load(Ordering::Relaxed) {
                if let Ok((n, from)) = r.recv_from(&mut b) {
                    if tx.send(Ev::Packet(from, local, b[..n].to_vec())).is_err() { break }
                }
            }
        });
        socks.push((local, s));
    }
    if socks.is_empty() { return Err(format!("le port {port} est déjà pris")) }

    *hub.phone_tx.lock().unwrap() = Some(tx.clone());
    let h = hub.clone();
    let j = std::thread::Builder::new().name("rtc".into()).spawn(move || {
        if let Err(e) = run(&h, rtc, &rx, &socks, name) { eprintln!("liaison : {e}") }
        alive.store(false, Ordering::Relaxed);
        drop(socks);
        // Les lecteurs rendent le port au plus tard après leur délai de lecture.
        std::thread::sleep(Duration::from_millis(120));
        *h.phone_tx.lock().unwrap() = None;
        h.update(|s| { s.phone = None; s.stats = Default::default() });
        h.clear();
    }).unwrap();
    *cur = Some((tx, j));
    Ok(answer)
}

fn warn(text: String) {
    std::thread::spawn(move || std::process::Command::new("notify-send").args(["-a", "Mirette", "-i", "mirette", "Mirette", &text]).status());
}

/// Une image clé arrive en rafale : le tampon par défaut peut déborder.
fn grow_buffer(s: &UdpSocket) {
    use std::os::fd::AsRawFd;
    let n: libc::c_int = 4 << 20;
    unsafe { libc::setsockopt(s.as_raw_fd(), libc::SOL_SOCKET, libc::SO_RCVBUF, &n as *const _ as _, 4) };
}

fn run(hub: &Arc<Hub>, mut rtc: Rtc, rx: &Receiver<Ev>, socks: &[(SocketAddr, UdpSocket)], name: String) -> Result<(), String> {
    let (mut chan, mut mid): (Option<ChannelId>, Option<Mid>) = (None, None);
    let mut dec: Option<(Decoder, &'static str)> = None;
    let mut audio: Option<crate::mic_pw::Decoder> = None;
    let (mut sw, mut need_key, mut asked) = (false, true, Instant::now() - Duration::from_secs(9));
    let (mut frames, mut bytes, mut since) = (0u32, 0usize, Instant::now());
    let mut low = false;
    let born = Instant::now();
    let mut connected = false;
    let err = |e: str0m::RtcError| e.to_string();
    loop {
        if !connected && born.elapsed() > Duration::from_secs(20) { return Err("le téléphone n'a pas pu joindre le PC en UDP (pare-feu ?)".into()) }
        // Tout ce que la liaison veut émettre, puis l'heure du prochain réveil.
        let deadline = loop {
            match rtc.poll_output().map_err(err)? {
                Output::Timeout(t) => break t,
                Output::Transmit(t) => {
                    if let Some((_, s)) = socks.iter().find(|(a, _)| *a == t.source) { let _ = s.send_to(&t.contents, t.destination); }
                }
                Output::Event(e) => match e {
                    Event::Connected => {
                        connected = true;
                        hub.update(|s| { s.phone = Some(Info { name: name.clone(), ..Default::default() }); s.cfg.paired = true; s.linked = Some(Instant::now()); s.error.clear() });
                        hub.save();
                    }
                    Event::IceConnectionStateChange(IceConnectionState::Disconnected) | Event::Closed => return Ok(()),
                    Event::MediaAdded(m) => if m.kind == MediaKind::Video { mid = Some(m.mid) },
                    Event::ChannelOpen(id, _) => { chan = Some(id); hub.sync(true) }
                    Event::ChannelClose(_) => return Ok(()),
                    Event::ChannelData(d) => {
                        #[derive(serde::Deserialize)]
                        struct Wish { ask: Ask }
                        #[derive(serde::Deserialize)]
                        struct Ask { cam: Option<String>, torch: Option<bool> }
                        if let Ok(Wish { ask }) = serde_json::from_slice(&d.data) {
                            if let Some(c) = ask.cam { hub.set_lens(&c) }
                            if let Some(t) = ask.torch { hub.update(|s| s.lens.torch = t) }
                        } else if let Ok(i) = serde_json::from_slice::<Info>(&d.data) {
                            let name = name.clone();
                            // Une seule alerte par décharge : la fenêtre est souvent cachée pendant un appel.
                            match i.battery {
                                Some(b) if b <= 0.15 && !i.charging => if !std::mem::replace(&mut low, true) { warn(format!("{name} n'a plus que {:.0} % de batterie. Branche-le.", b * 100.0)) },
                                Some(b) if b > 0.2 || i.charging => low = false,
                                _ => {}
                            }
                            hub.update(|s| s.phone = Some(Info { name, ..i }));
                        }
                    }
                    Event::PeerStats(p) => if let Some(r) = p.rtt { hub.get().stats.rtt_ms = r.as_secs_f32() * 1000.0 },
                    Event::MediaData(d) => {
                        if d.params.spec().codec == str0m::format::Codec::Opus {
                            if audio.is_none() { audio = crate::mic_pw::Decoder::new(hub).map_err(|e| eprintln!("micro : {e}")).ok() }
                            if let Some(a) = &audio { a.push(d.data.to_vec()) }
                            continue;
                        }
                        let codec = match d.params.spec().codec { str0m::format::Codec::H264 => "H264", str0m::format::Codec::Vp9 => "VP9", str0m::format::Codec::Vp8 => "VP8", _ => continue };
                        frames += 1;
                        bytes += d.data.len();
                        if !d.contiguous { need_key = true }
                        if d.is_keyframe() { need_key = false }
                        if dec.as_ref().is_none_or(|(_, c)| *c != codec) {
                            drop(dec.take());
                            let v = Decoder::new(hub, codec, sw).or_else(|e| { eprintln!("décodeur matériel : {e}"); Decoder::new(hub, codec, true) })?;
                            { let mut s = hub.get(); s.stats.hw = v.hw; s.stats.codec = codec }
                            dec = Some((v, codec));
                            need_key = !d.is_keyframe();
                        }
                        // Une image abîmée vaut moins que la précédente gardée un instant.
                        if !need_key { if let Some((v, _)) = &mut dec { v.push(hub, d.data.to_vec(), d.network_time) } }
                    }
                    _ => {}
                },
            }
        };
        if need_key && connected && hub.get().live_wanted() && asked.elapsed() > Duration::from_millis(300) {
            if let Some(mut w) = mid.and_then(|m| rtc.writer(m)) {
                asked = Instant::now();
                let _ = w.request_keyframe(None, KeyframeRequestKind::Pli);
                continue;
            }
        }
        if since.elapsed() >= Duration::from_secs(1) {
            let t = since.elapsed().as_secs_f32();
            { let mut s = hub.get(); s.stats.fps = frames as f32 / t; s.stats.kbps = bytes as f32 * 8.0 / 1000.0 / t }
            (frames, bytes, since) = (0, 0, Instant::now());
            hub.repaint();
            if let Some(e) = dec.as_ref().and_then(|(d, _)| d.error()) {
                eprintln!("décodeur : {e}");
                if dec.as_ref().is_some_and(|(d, _)| !d.hw) { hub.update(|s| s.error = format!("Décodage impossible : {e}")) }
                (sw, dec, need_key) = (true, None, true);
            }
        }
        let wait = deadline.saturating_duration_since(Instant::now()).min(Duration::from_millis(250));
        let ev = if wait.is_zero() { rx.try_recv().map_err(|_| RecvTimeoutError::Timeout) } else { rx.recv_timeout(wait) };
        match ev {
            Ok(Ev::Packet(source, destination, b)) => {
                if let Ok(contents) = b.as_slice().try_into() {
                    let i = Input::Receive(Instant::now(), Receive { proto: Protocol::Udp, source, destination, contents });
                    if rtc.accepts(&i) { rtc.handle_input(i).map_err(err)? }
                }
            }
            Ok(Ev::Say(m)) => if let Some(mut c) = chan.and_then(|c| rtc.channel(c)) { let _ = c.write(false, m.as_bytes()); },
            Ok(Ev::Stop) => {
                // Prévenir le téléphone : sinon il mettrait une quinzaine de secondes à s'en rendre compte.
                if let Some(mut c) = chan.and_then(|c| rtc.channel(c)) { let _ = c.write(false, br#"{"t":"bye"}"#); }
                for _ in 0..50 {
                    match rtc.poll_output().map_err(err)? {
                        Output::Transmit(t) => if let Some((_, s)) = socks.iter().find(|(a, _)| *a == t.source) { let _ = s.send_to(&t.contents, t.destination); },
                        Output::Event(_) => {}
                        Output::Timeout(_) => break,
                    }
                }
                return Ok(());
            }
            Err(_) => rtc.handle_input(Input::Timeout(Instant::now())).map_err(err)?,
        }
    }
}
