//! Liaison WebRTC avec le téléphone : une seule à la fois, la dernière gagne.
use crate::{hub::{GRACE, Hub, Info, Link}, net, pace::Pace, video::Decoder, yuy2::Turn};
use std::{
    collections::VecDeque,
    net::{IpAddr, SocketAddr, UdpSocket},
    sync::{Arc, Mutex, atomic::{AtomicBool, AtomicU64, Ordering}, mpsc::{self, Receiver, RecvTimeoutError, Sender}},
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

/// Numéro de la liaison en cours, zéro s'il n'y en a pas. Le téléphone le compare au sien pour savoir,
/// quand plus rien ne répond, si c'est le Wi-Fi qui a calé ou le PC qui l'a oublié.
static SERIAL: AtomicU64 = AtomicU64::new(0);
pub fn serial() -> u64 { SERIAL.load(Ordering::Relaxed) }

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

/// Formats H.264 acceptés, au niveau 5.2. Au niveau 3.1, celui que tout le monde annonce par défaut, un iPhone
/// se limite à 1280×720 ou à 13 images par seconde en 1080p. Le profil « High » est nettement plus fin à débit égal.
const H264: [(u8, u8, bool, u32); 8] = [
    (114, 115, true, 0x640c34), (116, 117, true, 0x640034), (123, 119, true, 0x4d0034), (108, 109, true, 0x42e034),
    (127, 121, true, 0x420034), (124, 120, false, 0x42e034), (125, 107, false, 0x420034), (35, 36, false, 0x4d0034),
];

/// Met le meilleur format en tête de la réponse (c'est lui que le téléphone emploie) et le fait partir à plein débit :
/// sans cela, l'image reste floue plusieurs secondes.
fn tune(sdp: &str, kbps: u32, high: bool) -> String {
    let grade = |pt: &str| {
        let has = |k: &str| sdp.lines().find_map(|l| l.strip_prefix(&format!("a={k}:{pt} "))).unwrap_or_default().to_lowercase();
        let (map, fmt) = (has("rtpmap"), has("fmtp"));
        if map.starts_with("h264") {
            let p = ["profile-level-id=640c", "profile-level-id=6400", "profile-level-id=4d", "profile-level-id=42e0"].iter().position(|p| fmt.contains(p)).unwrap_or(4);
            (if high { p } else { 4 - p }) + if fmt.contains("packetization-mode=1") { 0 } else { 5 }
        } else if map.starts_with("vp8") { 20 } else if map.starts_with("rtx") { 40 } else { 30 }
    };
    sdp.lines().map(|l| {
        if l.starts_with("m=video ") {
            let mut w: Vec<&str> = l.split(' ').collect();
            if w.len() > 3 { w[3..].sort_by_key(|pt| grade(pt)) }
            return w.join(" ") + "\r\n";
        }
        let video = l.strip_prefix("a=fmtp:").and_then(|r| r.split(' ').next()).is_some_and(|pt| grade(pt) < 20);
        if video { format!("{l};x-google-start-bitrate={};x-google-min-bitrate=1500\r\n", kbps * 6 / 10) } else { format!("{l}\r\n") }
    }).collect()
}

pub fn accept(hub: &Arc<Hub>, sdp: &str, name: String) -> Result<String, String> {
    // Les adresses annoncées par le téléphone sont masquées (.local) : c'est lui qui nous joint.
    let sdp: String = sdp.lines().filter(|l| !l.starts_with("a=candidate")).map(|l| format!("{l}\r\n")).collect();
    let offer = SdpOffer::from_sdp_string(&sdp).map_err(|e| e.to_string())?;
    let mut rtc = RtcConfig::new().clear_codecs().enable_opus(true, false).enable_vp9(true).enable_vp8(true)
        .set_reordering_size_video(256).set_stats_interval(Some(Duration::from_secs(1)));
    for (pt, rtx, mode, profile) in H264 { rtc.codec_config().add_h264(pt.into(), Some(rtx.into()), mode, profile) }
    let mut rtc = rtc.build(Instant::now());

    // L'offre est validée avant de couper la liaison existante.
    let mut cur = CURRENT.lock().unwrap();
    let (port, kbps) = { let s = hub.get(); (s.cfg.port, s.cfg.kbps()) };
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
    let (mut socks, mut readers) = (vec![], vec![]);
    for (_, ip) in net::addresses() {
        let Ok(s) = UdpSocket::bind((ip, port)) else { continue };
        tune_socket(&s);
        s.set_read_timeout(Some(Duration::from_millis(100))).ok();
        let (r, tx, alive, local) = (s.try_clone().map_err(|e| e.to_string())?, tx.clone(), alive.clone(), s.local_addr().unwrap());
        readers.push(std::thread::spawn(move || {
            crate::rang::monter();
            let mut b = [0u8; 2048];
            while alive.load(Ordering::Relaxed) {
                if let Ok((n, from)) = r.recv_from(&mut b) {
                    if tx.send(Ev::Packet(from, local, b[..n].to_vec())).is_err() { break }
                }
            }
        }));
        socks.push((local, s));
    }
    if socks.is_empty() { return Err(format!("le port {port} est déjà pris")) }

    *hub.phone_tx.lock().unwrap() = Some(tx.clone());
    let h = hub.clone();
    let j = std::thread::Builder::new().name("rtc".into()).spawn(move || {
        crate::rang::monter();
        // L'heure ne se répète pas, même si Mirette redémarre.
        let id = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.as_millis() as u64);
        SERIAL.store(id, Ordering::Relaxed);
        let silence = run(&h, rtc, &rx, &socks, name, id).unwrap_or_else(|e| { eprintln!("liaison : {e}"); Duration::ZERO });
        SERIAL.store(0, Ordering::Relaxed);
        alive.store(false, Ordering::Relaxed);
        // Un paquet vide réveille chaque lecteur : le port est libre tout de suite pour la liaison suivante.
        for (local, s) in &socks { let _ = s.send_to(&[], local); }
        drop(socks);
        for r in readers { let _ = r.join(); }
        *h.phone_tx.lock().unwrap() = None;
        h.lost(silence);
    }).unwrap();
    *cur = Some((tx, j));
    Ok(tune(&answer, kbps, crate::video::high_ready()))
}

fn warn(text: String) {
    std::thread::spawn(move || std::process::Command::new("notify-send").args(["-a", "Mirette", "-i", "mirette", "Mirette", &text]).status());
}

/// Safari ne donne pas le niveau de batterie : faute de mieux, un seul rappel après vingt minutes d'appel. Compté sur
/// toutes les liaisons, car le téléphone peut se reconnecter en route. Appelée chaque seconde.
fn plug(hub: &Hub, name: &str) -> bool {
    static TIME: Mutex<(String, u32)> = Mutex::new((String::new(), 0));
    if hub.get().phone.as_ref().is_none_or(|p| p.cams.is_empty() || p.battery.is_some()) { return false }
    let mut t = TIME.lock().unwrap();
    if t.0 != name { *t = (name.into(), 0) }
    t.1 = t.1.saturating_add(1);
    t.1 == 20 * 60
}

/// Une image clé arrive en rafale : le tampon par défaut peut déborder. Et nos demandes de renvoi, minuscules,
/// passent devant le reste sur un Wi-Fi chargé (marque EF, rangée dans la file « vidéo » du Wi-Fi).
fn tune_socket(s: &UdpSocket) {
    use std::os::fd::AsRawFd;
    let set = |level, name, n: libc::c_int| unsafe { libc::setsockopt(s.as_raw_fd(), level, name, &n as *const _ as _, 4) };
    set(libc::SOL_SOCKET, libc::SO_RCVBUF, 4 << 20);
    set(libc::IPPROTO_IP, libc::IP_TOS, 0xb8);
}

/// Silence au-delà duquel trop d'images manquent pour espérer les rattraper une à une.
const HOLE: Duration = Duration::from_millis(200);

fn run(hub: &Arc<Hub>, mut rtc: Rtc, rx: &Receiver<Ev>, socks: &[(SocketAddr, UdpSocket)], name: String, id: u64) -> Result<Duration, String> {
    let (mut chan, mut mid): (Option<ChannelId>, Option<Mid>) = (None, None);
    let mut dec: Option<(Decoder, &'static str)> = None;
    let mut audio: Option<crate::mic_pw::Decoder> = None;
    let (mut sw, mut need_key, mut asked) = (false, true, Instant::now() - Duration::from_secs(9));
    let (mut frames, mut bytes, mut since) = (0u32, 0usize, Instant::now());
    let mut low = false;
    // Dernier paquet reçu. `hurry` : une image clé ferait gagner du temps, mais on montre ce qui vient.
    let (mut heard, mut hurry) = (Instant::now(), false);
    let (mut old_quiet, mut cut) = (false, false);
    // Images reçues qui attendent leur tour.
    let mut pace = Pace::default();
    let mut queue: VecDeque<(Instant, Vec<u8>, Instant, Turn)> = VecDeque::new();
    // Le téléphone envoie l'image telle que son capteur la voit, avec l'angle qui la remet droite.
    let mut turn = Turn::None;
    let born = Instant::now();
    let mut connected = false;
    let err = |e: str0m::RtcError| e.to_string();
    loop {
        if !connected && born.elapsed() > Duration::from_secs(20) { return Err("le téléphone n'a pas pu joindre le PC en UDP (pare-feu ?)".into()) }
        while queue.front().is_some_and(|q| q.0 <= Instant::now()) {
            let (_, data, at, turn) = queue.pop_front().unwrap();
            if let Some((v, _)) = &mut dec { v.push(hub, data, at, turn) }
        }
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
                        hub.update(|s| { 
                            // Le même téléphone qui revient garde ses objectifs à l'écran en attendant qu'il les redise.
                            if s.phone.as_ref().is_none_or(|p| p.name != name) { s.phone = Some(Info { name: name.clone(), ..Default::default() }) }
                            s.link = Link::Live;
                            s.cfg.paired = true; s.linked = Some(Instant::now()); s.error.clear() });
                        hub.save();
                    }
                    // Cet état peut se rétablir seul : la liaison garde son sursis.
                    Event::IceConnectionStateChange(st) => cut = st == IceConnectionState::Disconnected,
                    Event::Closed => return Ok(heard.elapsed()),
                    Event::MediaAdded(m) => if m.kind == MediaKind::Video { mid = Some(m.mid) },
                    Event::ChannelOpen(c, _) => {
                        chan = Some(c);
                        if let Some(mut c) = rtc.channel(c) { let _ = c.write(false, format!(r#"{{"t":"link","n":{id}}}"#).as_bytes()); }
                        hub.sync(true)
                    }
                    Event::ChannelClose(_) => return Ok(heard.elapsed()),
                    Event::ChannelData(d) => {
                        #[derive(serde::Deserialize)]
                        struct Wish { ask: Ask }
                        #[derive(serde::Deserialize)]
                        struct Ask { cam: Option<String>, torch: Option<bool>, paused: Option<bool>, auto: Option<bool> }
                        #[derive(serde::Deserialize)]
                        struct Ping { ping: u64 }
                        #[derive(serde::Deserialize)]
                        struct Bye { #[allow(dead_code)] bye: bool }
                        // Le téléphone vérifie que nous sommes toujours là, surtout après une mise en veille.
                        if let Ok(Ping { ping }) = serde_json::from_slice(&d.data) {
                            if let Some(mut c) = rtc.channel(d.id) { let _ = c.write(false, format!(r#"{{"t":"pong","n":{ping}}}"#).as_bytes()); }
                        } else if let Ok(Wish { ask }) = serde_json::from_slice(&d.data) {
                            if let Some(c) = ask.cam { hub.set_lens(&c) }
                            if let Some(t) = ask.torch { hub.update(|s| s.lens.torch = t) }
                            if let Some(p) = ask.paused { hub.update(|s| s.paused = p) }
                            if let Some(a) = ask.auto { hub.update(|s| if a { s.cfg.auto = true } else { s.by_hand() }); hub.save() }
                        } else if serde_json::from_slice::<Bye>(&d.data).is_ok() {
                            hub.left();
                            return Ok(Duration::ZERO);
                        } else {
                            let i = match Info::read(&d.data) { Ok(i) => i, Err(e) => { eprintln!("message du téléphone illisible : {e}"); continue } };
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
                        use str0m::rtp::VideoOrientation::*;
                        // Sans indication, le sens n'a pas changé. str0m donne l'angle de l'image reçue, pas celui qui la redresse.
                        if let Some(o) = d.ext_vals.video_orientation { turn = match o { Deg0 => Turn::None, Deg270 => Turn::Right, Deg180 => Turn::Half, Deg90 => Turn::Left } }
                        frames += 1;
                        hurry = false;
                        bytes += d.data.len();
                        if !d.contiguous { need_key = true }
                        if d.is_keyframe() { need_key = false }
                        if dec.as_ref().is_none_or(|(_, c)| *c != codec) {
                            drop(dec.take());
                            queue.clear();
                            let v = Decoder::new(hub, codec, sw).or_else(|e| { eprintln!("décodeur matériel : {e}"); Decoder::new(hub, codec, true) })?;
                            { let mut s = hub.get(); s.stats.hw = v.hw; s.stats.codec = codec }
                            dec = Some((v, codec));
                            need_key = !d.is_keyframe();
                        }
                        // Une image abîmée vaut moins que la précédente gardée un instant.
                        if !need_key { queue.push_back((pace.due(d.time.as_seconds(), Instant::now()), d.data.to_vec(), d.network_time, turn)) }
                    }
                    _ => {}
                },
            }
        };
        if (need_key || hurry) && connected && hub.get().live_wanted() && asked.elapsed() > Duration::from_millis(300) {
            if let Some(mut w) = mid.and_then(|m| rtc.writer(m)) {
                asked = Instant::now();
                let _ = w.request_keyframe(None, KeyframeRequestKind::Pli);
                continue;
            }
        }
        if since.elapsed() >= Duration::from_secs(1) {
            let t = since.elapsed().as_secs_f32();
            { let mut s = hub.get(); s.stats.fps = frames as f32 / t; s.stats.kbps = bytes as f32 * 8.0 / 1000.0 / t; s.beat() }
            #[cfg(feature = "essai")]
            if std::env::var_os("MIRETTE_MESURE").is_some() { let s = hub.get(); eprintln!("mesure {:.1} ms sur le PC, {:.0} i/s, {:.0} kbit/s", s.stats.pc_ms, s.stats.fps, s.stats.kbps) }
            if hub.get().in_use() && plug(hub, &name) { warn(format!("{name} filme depuis vingt minutes et ne dit pas où en est sa batterie. Pense à le brancher.")) }
            (frames, bytes, since) = (0, 0, Instant::now());
            hub.repaint();
            if let Some(e) = dec.as_ref().and_then(|(d, _)| d.error()) {
                eprintln!("décodeur : {e}");
                if dec.as_ref().is_some_and(|(d, _)| !d.hw) { hub.update(|s| s.error = format!("Décodage impossible : {e}")) }
                (sw, dec, need_key) = (true, None, true);
                queue.clear();
            }
        }
        // Tant qu'il filme, le téléphone ne se tait jamais ; sinon il donne signe de vie toutes les trois secondes.
        let quiet = connected && heard.elapsed() > Duration::from_millis(if frames > 0 || hub.get().live_wanted() { 1000 } else { 5000 });
        if quiet != old_quiet {
            old_quiet = quiet;
            let at = Instant::now().checked_sub(heard.elapsed()).unwrap_or(born);
            hub.update(|s| s.link = if quiet { Link::Quiet(at) } else { Link::Live });
        }
        if cut && heard.elapsed() > GRACE { return Ok(heard.elapsed()) }
        // Figée trop longtemps, l'image ferait croire que tout va bien.
        if quiet && heard.elapsed() > GRACE && hub.latest().is_some() { hub.clear() }
        let wait = deadline.saturating_duration_since(Instant::now()).min(Duration::from_millis(250));
        let wait = queue.front().map_or(wait, |q| wait.min(q.0.saturating_duration_since(Instant::now())));
        let ev = if wait.is_zero() { rx.try_recv().map_err(|_| RecvTimeoutError::Timeout) } else { rx.recv_timeout(wait) };
        match ev {
            Ok(Ev::Packet(source, destination, b)) => {
                if let Ok(contents) = b.as_slice().try_into() {
                    let i = Input::Receive(Instant::now(), Receive { proto: Protocol::Udp, source, destination, contents });
                    // Retour après une coupure : trop de paquets perdus pour les redemander.
                    if heard.elapsed() > HOLE && dec.is_some() { hurry = true }
                    heard = Instant::now();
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
                return Ok(heard.elapsed());
            }
            Err(_) => rtc.handle_input(Input::Timeout(Instant::now())).map_err(err)?,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    /// Offre d'un iPhone : tout y est annoncé au niveau 3.1.
    const IPHONE: &str = "v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\na=group:BUNDLE 0\r\na=msid-semantic: WMS\r\nm=video 9 UDP/TLS/RTP/SAVPF 96 97 98 99 100 101\r\nc=IN IP4 0.0.0.0\r\na=rtcp:9 IN IP4 0.0.0.0\r\na=ice-ufrag:abcd\r\na=ice-pwd:abcdefghijklmnopqrstuvwx\r\na=ice-options:trickle\r\na=fingerprint:sha-256 00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF\r\na=setup:actpass\r\na=mid:0\r\na=sendonly\r\na=msid:- x\r\na=rtcp-mux\r\na=rtpmap:96 H264/90000\r\na=rtcp-fb:96 nack pli\r\na=rtcp-fb:96 transport-cc\r\na=fmtp:96 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f\r\na=rtpmap:97 rtx/90000\r\na=fmtp:97 apt=96\r\na=rtpmap:98 H264/90000\r\na=rtcp-fb:98 nack pli\r\na=fmtp:98 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=640c1f\r\na=rtpmap:99 rtx/90000\r\na=fmtp:99 apt=98\r\na=rtpmap:100 VP8/90000\r\na=rtcp-fb:100 nack pli\r\na=rtpmap:101 rtx/90000\r\na=fmtp:101 apt=100\r\na=ssrc:1 cname:x\r\n";

    #[test]
    fn iphone_en_haute_qualite() {
        str0m::crypto::from_feature_flags().install_process_default();
        let mut rtc = RtcConfig::new().clear_codecs().enable_vp8(true);
        for (pt, rtx, mode, profile) in H264 { rtc.codec_config().add_h264(pt.into(), Some(rtx.into()), mode, profile) }
        let mut rtc = rtc.build(Instant::now());
        let a = rtc.sdp_api().accept_offer(SdpOffer::from_sdp_string(IPHONE).unwrap()).unwrap().to_sdp_string();
        let first = |high| tune(&a, 14000, high).lines().find_map(|l| Some(l.strip_prefix("m=video ")?.split(' ').nth(2)?.to_string())).unwrap();
        assert_eq!(first(false), "96", "sans décodeur capable, le profil simple d'abord");
        let a = tune(&a, 14000, true);
        let m = a.lines().find(|l| l.starts_with("m=video")).unwrap();
        assert_eq!(m.split(' ').nth(3), Some("98"), "le profil High passe en tête : {m}");
        assert_eq!(m.split(' ').count(), 9, "aucun format perdu : {m}");
        let f = a.lines().find(|l| l.starts_with("a=fmtp:98 ")).unwrap();
        assert!(f.contains("profile-level-id=640c34") && f.contains("level-asymmetry-allowed=1") && f.contains("start-bitrate=8400"), "{f}");
        assert!(!a.lines().any(|l| l.contains("apt=") && l.contains("google")), "{a}");
        SdpOffer::from_sdp_string(&a).unwrap();
    }
}
