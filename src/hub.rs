//! État partagé entre le téléphone, les sorties caméra et la fenêtre.
use crate::fond::Back;
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, VecDeque},
    path::PathBuf,
    sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, mpsc::Sender},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
pub enum Framing {
    Fill,
    Fit,
}

/// Rendu de l'image, chaque réglage de -1 à 1, zéro pour l'image telle quelle.
#[derive(Clone, Copy, PartialEq, Default, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Look {
    pub light: f32,
    pub contrast: f32,
    pub sat: f32,
    pub warm: f32,
}

/// Tout ce qui fait une prise de vue, à rappeler d'un geste.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Scene {
    pub cam: String,
    pub framing: Framing,
    pub zoom: f32,
    pub pan: [f32; 2],
    pub mirror: bool,
    pub auto: bool,
    pub look: Look,
    // Absents des scènes enregistrées par les versions précédentes.
    #[serde(default)]
    pub back: Back,
    #[serde(default)]
    pub glow: f32,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub token: String,
    pub port: u16,
    pub height: u32,
    pub fps: u32,
    pub mirror: bool,
    pub framing: Framing,
    /// Zoom et position du recadrage fait sur le PC.
    pub zoom: f32,
    pub pan: [f32; 2],
    pub cam: String,
    /// Le cadre suit les visages.
    pub auto: bool,
    pub look: Look,
    /// Arrière-plan, et lumière ajoutée sur la personne (0 à 1).
    pub back: Back,
    pub glow: f32,
    pub scenes: [Option<Scene>; 3],
    pub mic: bool,
    /// Retire les bruits de fond du micro.
    pub quiet: bool,
    /// Un téléphone s'est déjà connecté : le pare-feu et le certificat sont réglés.
    pub paired: bool,
    pub firewall_done: bool,
}
impl Default for Config {
    fn default() -> Self {
        Config { token: String::new(), port: 7443, height: 1080, fps: 30, mirror: false, framing: Framing::Fill, zoom: 1.0, pan: [0.0; 2], cam: String::new(), auto: false, look: Look::default(), back: Back::None, glow: 0.0, scenes: [None, None, None], mic: false, quiet: false, paired: false, firewall_done: false }
    }
}
impl Config {
    pub fn scene(&self) -> Scene {
        Scene { cam: self.cam.clone(), framing: self.framing, zoom: self.zoom, pan: self.pan, mirror: self.mirror, auto: self.auto, look: self.look, back: self.back, glow: self.glow }
    }
    /// Taille envoyée aux applications. Filmer en 4K sert au recadrage : aucune application d'appel n'en veut.
    pub fn size(&self) -> (u32, u32) {
        let h = self.height.min(1080);
        (h * 16 / 9, h)
    }
    /// Taille et cadence demandées au téléphone. Aucun ne tient la 4K à 60 images par seconde à travers le réseau.
    pub fn film(&self) -> (u32, u32, u32) {
        (self.height * 16 / 9, self.height, if self.height > 1080 { 30 } else { self.fps })
    }
    /// Débit visé. Large, car tout reste sur le réseau local ; le téléphone descend de lui-même si le Wi-Fi ne suit pas.
    /// Pas plus de 11 Mbit/s en 1080p30 : à 14, chaque image met 7 ms de plus à arriver et la cadence se dérègle.
    pub fn kbps(&self) -> u32 {
        let (w, h, fps) = self.film();
        (11000.0 * (w as f32 * h as f32 / 2_073_600.0).powf(0.75) * (fps as f32 / 30.0).powf(0.6)).min(35000.0) as u32
    }
}

#[derive(Clone, Default, Deserialize, Debug)]
#[serde(default)]
pub struct Cam {
    pub id: String,
    pub label: String,
}

/// Ce que le téléphone dit de lui-même.
#[derive(Clone, Default, Deserialize, Debug)]
#[serde(default)]
pub struct Info {
    pub name: String,
    pub cams: Vec<Cam>,
    pub cam: String,
    pub torch: bool,
    /// Sait figer la netteté, la lumière ou les couleurs.
    pub lock: bool,
    /// Raison pour laquelle le micro ne s'ouvre pas.
    pub mic_error: String,
    /// min, max, pas
    pub zoom: Option<[f32; 3]>,
    pub ev: Option<[f32; 3]>,
    pub battery: Option<f32>,
    pub charging: bool,
    /// Safari ne mesure pas ce temps.
    pub encode_ms: Option<f64>,
    pub hidden: bool,
    /// Rien n'empêche l'écran du téléphone de s'éteindre.
    pub doze: bool,
    /// Ce qui bride l'image selon le téléphone : « bandwidth », « cpu » ou rien.
    pub limit: String,
    pub error: String,
}

impl Info {
    /// Un navigateur envoie `null` pour ce qu'il ne sait pas mesurer. Un seul champ vide ne doit pas faire perdre le message.
    pub fn read(data: &[u8]) -> Result<Info, serde_json::Error> {
        let mut v: serde_json::Value = serde_json::from_slice(data)?;
        if let Some(o) = v.as_object_mut() { o.retain(|_, v| !v.is_null()) }
        serde_json::from_value(v)
    }
}

/// Durée pendant laquelle on attend le téléphone, image figée, avant de montrer l'écran d'attente puis le code.
pub const GRACE: Duration = Duration::from_secs(10);

/// Où en est la liaison avec le téléphone.
#[derive(Clone, Copy, PartialEq, Default, Debug)]
pub enum Link {
    #[default]
    None,
    Live,
    /// Plus rien n'arrive, mais la liaison existe : elle reprendra sans rien renégocier.
    Quiet(Instant),
    /// La liaison est tombée : le téléphone en ouvre une autre.
    Back(Instant),
}

/// Réglages propres à l'optique du téléphone, remis à zéro quand on en change.
#[derive(Clone, Copy, PartialEq)]
pub struct Lens {
    pub zoom: Option<f32>,
    pub ev: f32,
    pub torch: bool,
    pub lock: bool,
}
const LENS: Lens = Lens { zoom: None, ev: 0.0, torch: false, lock: false };

#[derive(Clone, Copy, Default)]
pub struct Stats {
    pub fps: f32,
    pub kbps: f32,
    pub size: (u32, u32),
    pub pc_ms: f32,
    pub rtt_ms: f32,
    pub hw: bool,
    pub codec: &'static str,
}

#[derive(Clone, PartialEq, Default)]
pub enum V4l {
    #[default]
    Missing,
    Ready(String),
}

pub struct State {
    pub cfg: Config,
    pub phone: Option<Info>,
    pub link: Link,
    pub lens: Lens,
    pub stats: Stats,
    pub paused: bool,
    /// Dernier passage à l'écran de la fenêtre. Réduite ou cachée, elle ne compte plus.
    pub seen: Option<Instant>,
    /// Début de la liaison. Le téléphone émet quelques secondes pour en mesurer le débit : sans cela,
    /// la première image d'un appel prend jusqu'à 800 ms de retard.
    pub linked: Option<Instant>,
    pub pw_live: bool,
    pub pw_size: Option<(u32, u32)>,
    pub apps: Vec<String>,
    pub v4l: V4l,
    pub v4l_users: u32,
    /// Une application écoute le micro.
    pub mic_live: bool,
    pub follow: crate::follow::Follow,
    /// Cadre réellement appliqué, qui diffère des réglages quand il suit un visage.
    pub view: (f32, [f32; 2]),
    /// Dernier recadrage et taille de l'image du téléphone.
    pub cropped: Option<(crate::yuy2::Crop, (u32, u32))>,
    /// Images par seconde et retard des soixante dernières secondes.
    pub pulse: VecDeque<(f32, f32)>,
    pub error: String,
}

/// Image YUY2, lignes serrées.
pub struct Frame {
    pub w: u32,
    pub h: u32,
    pub data: Vec<u8>,
    pub at: Instant,
}

pub struct Hub {
    st: Mutex<State>,
    latest: Mutex<Option<Arc<Frame>>>,
    fresh: Condvar,
    pub phone_tx: Mutex<Option<Sender<crate::rtc::Ev>>>,
    pub pw_tx: Mutex<Option<pipewire::channel::Sender<()>>>,
    pub egui: Mutex<Option<egui::Context>>,
    sent: Mutex<String>,
    pub sound: Mutex<crate::mic_pw::Sound>,
    /// Image d'arrière-plan choisie.
    pub picture: Mutex<Option<Arc<image::RgbImage>>>,
}

pub fn dir() -> PathBuf {
    let d = dirs::config_dir().unwrap_or_default().join("mirette");
    let _ = std::fs::create_dir_all(&d);
    d
}

/// Écrit un fichier lisible par l'utilisateur seul (clé, jeton).
pub fn write_private(p: &std::path::Path, data: &[u8]) -> std::io::Result<()> {
    use std::{io::Write, os::unix::fs::OpenOptionsExt};
    let tmp = p.with_extension("tmp");
    let _ = std::fs::remove_file(&tmp);
    std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?.write_all(data)?;
    std::fs::rename(tmp, p)
}

pub fn random_token() -> String {
    use std::io::Read;
    let mut b = [0u8; 16];
    std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b)).expect("/dev/urandom illisible");
    b.iter().map(|b| format!("{b:02x}")).collect()
}

impl Hub {
    pub fn new() -> Arc<Hub> {
        let mut cfg: Config = std::fs::read(dir().join("config.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        if cfg.token.len() < 32 {
            cfg.token = random_token();
        }
        if ![720, 1080, 2160].contains(&cfg.height) { cfg.height = 1080 }
        if ![30, 60].contains(&cfg.fps) { cfg.fps = 30 }
        cfg.zoom = if cfg.zoom.is_finite() { cfg.zoom.clamp(1.0, 5.0) } else { 1.0 };
        let hub = Self::with(cfg);
        hub.save();
        hub
    }
    #[cfg(test)]
    pub fn for_test() -> Arc<Hub> {
        Self::with(Config::default())
    }
    fn with(cfg: Config) -> Arc<Hub> {
        Arc::new(Hub {
            st: Mutex::new(State { cfg, phone: None, link: Link::None, lens: LENS, stats: Stats::default(), paused: false, seen: None, linked: None, pw_live: false, pw_size: None, apps: vec![], v4l: V4l::Missing, v4l_users: 0, mic_live: false, follow: Default::default(), view: (1.0, [0.0; 2]), cropped: None, pulse: VecDeque::new(), error: String::new() }),
            latest: Mutex::new(None),
            fresh: Condvar::new(),
            phone_tx: Mutex::new(None),
            pw_tx: Mutex::new(None),
            egui: Mutex::new(None),
            sent: Mutex::new(String::new()),
            sound: Default::default(),
            picture: Default::default(),
        })
    }
    pub fn get(&self) -> MutexGuard<'_, State> {
        self.st.lock().unwrap()
    }
    pub fn save(&self) {
        let b = serde_json::to_vec_pretty(&self.get().cfg).unwrap();
        if let Err(e) = write_private(&dir().join("config.json"), &b) {
            eprintln!("réglages non enregistrés : {e}");
        }
    }
    /// Modifie l'état, puis prévient le téléphone et la fenêtre si besoin.
    pub fn update<R>(&self, f: impl FnOnce(&mut State) -> R) -> R {
        let r = f(&mut self.get());
        self.sync(false);
        self.repaint();
        r
    }
    pub fn set_lens(&self, id: &str) {
        self.update(|s| { s.cfg.cam = id.into(); s.lens = LENS });
        self.save();
    }

    pub fn recall(&self, i: usize) {
        let Some(n) = self.get().cfg.scenes[i].clone() else { return };
        self.update(|s| {
            // Un objectif d'un autre téléphone est ignoré.
            if n.cam != s.cfg.cam && s.phone.as_ref().is_some_and(|p| p.cams.iter().any(|c| c.id == n.cam)) { s.cfg.cam = n.cam; s.lens = LENS }
            (s.cfg.framing, s.cfg.zoom, s.cfg.pan, s.cfg.mirror, s.cfg.auto, s.cfg.look, s.cfg.back, s.cfg.glow) = (n.framing, n.zoom.clamp(1.0, 5.0), n.pan, n.mirror, n.auto, n.look, n.back, n.glow);
        });
        self.save();
    }
    pub fn keep(&self, i: usize) {
        self.update(|s| {
            let mut n = s.cfg.scene();
            if n.cam.is_empty() { if let Some(p) = &s.phone { n.cam = p.cam.clone() } }
            s.cfg.scenes[i] = Some(n);
        });
        self.save();
    }

    /// Envoie au téléphone l'état complet voulu ; il s'y conforme.
    pub fn sync(&self, force: bool) {
        let msg = {
            let s = self.get();
            let (w, h, fps) = s.cfg.film();
            let live = s.live_wanted();
            serde_json::json!({"t": "set", "live": live, "used": s.in_use(), "cam": s.cfg.cam, "w": w, "h": h, "fps": fps, "kbps": s.cfg.kbps(), "paused": s.paused, "auto": s.cfg.auto,
                "zoom": s.lens.zoom, "ev": s.lens.ev, "torch": s.lens.torch, "lock": s.lens.lock,
                "mic": s.cfg.mic, "listen": s.mic_wanted()})
            .to_string()
        };
        let mut sent = self.sent.lock().unwrap();
        if force || *sent != msg {
            if let Some(tx) = &*self.phone_tx.lock().unwrap() {
                let _ = tx.send(crate::rtc::Ev::Say(msg.clone()));
            }
            *sent = msg;
        }
    }
    pub fn repaint(&self) {
        if let Some(c) = &*self.egui.lock().unwrap() {
            c.request_repaint();
        }
    }

    pub fn publish(&self, f: Frame) {
        *self.latest.lock().unwrap() = Some(Arc::new(f));
        self.fresh.notify_all();
        if let Some(tx) = &*self.pw_tx.lock().unwrap() {
            let _ = tx.send(());
        }
        self.repaint();
    }
    pub fn clear(&self) {
        *self.latest.lock().unwrap() = None;
        self.fresh.notify_all();
        self.repaint();
    }
    pub fn latest(&self) -> Option<Arc<Frame>> {
        self.latest.lock().unwrap().clone()
    }
    /// La liaison est tombée. Le téléphone revient presque toujours en moins d'une seconde : l'image reste figée et la
    /// fenêtre garde ses réglages jusqu'à la fin du sursis. Un silence déjà long l'entame d'autant.
    pub fn lost(self: &Arc<Self>, silence: Duration) {
        let at = Instant::now();
        let left = GRACE.saturating_sub(silence);
        let was = self.update(|s| if s.link == Link::None { false } else { s.link = Link::Back(at); true });
        if !was { return }
        let h = self.clone();
        std::thread::spawn(move || {
            std::thread::sleep(left);
            h.update(|s| if s.link == Link::Back(at) { s.forget() });
            if h.get().link == Link::None { h.clear() }
        });
    }
    /// Le téléphone a fermé la page : pas de retour à attendre.
    pub fn left(&self) {
        self.update(State::forget);
        self.clear();
    }
    /// Attend une image plus récente que `old`, au plus `d`.
    pub fn wait_new(&self, old: Option<Instant>, d: Duration) -> Option<Instant> {
        let g = self.fresh.wait_timeout_while(self.latest.lock().unwrap(), d, |f| f.as_ref().map(|f| f.at) == old).unwrap().0;
        g.as_ref().map(|f| f.at)
    }
    /// Attend une image, au plus `d`.
    #[cfg(test)]
    pub fn wait(&self, d: Duration) {
        drop(self.fresh.wait_timeout(self.latest.lock().unwrap(), d).unwrap());
    }

    /// Remplit `dst` avec ce que les applications doivent voir, à la taille voulue.
    pub fn render(&self, dst: &mut [u8], w: u32, h: u32) {
        let paused = self.get().paused;
        match self.latest().filter(|_| !paused) {
            Some(f) if (f.w, f.h) == (w, h) && f.data.len() == dst.len() => dst.copy_from_slice(&f.data),
            Some(f) => crate::yuy2::scale(&f.data, f.w, f.h, crate::yuy2::Crop::full(f.w, f.h), false, dst, w, h),
            None => dst.copy_from_slice(&idle(w, h)),
        }
    }
}

impl State {
    fn forget(&mut self) {
        (self.link, self.phone, self.stats) = (Link::None, None, Stats::default());
        self.pulse.clear();
    }
    /// L'image est figée, mais elle va revenir.
    pub fn waiting(&self) -> bool {
        !self.phone.as_ref().is_some_and(|p| p.hidden) && matches!(self.link, Link::Quiet(t) | Link::Back(t) if t.elapsed() < GRACE)
    }
    /// Retard total estimé, du capteur à l'application, hors capteur lui-même.
    pub fn delay(&self) -> f32 {
        self.stats.pc_ms + self.stats.rtt_ms / 2.0 + self.phone.as_ref().map_or(0.0, |p| p.encode_ms.unwrap_or(0.0) as f32)
    }
    pub fn beat(&mut self) {
        let v = (self.stats.fps, self.delay());
        self.pulse.push_back(v);
        if self.pulse.len() > 60 { self.pulse.pop_front(); }
    }
    /// Le conseil le plus utile du moment, s'il y en a un.
    pub fn advice(&self) -> Option<&'static str> {
        let p = self.phone.as_ref()?;
        let (w, h) = self.stats.size;
        if !self.live_wanted() { None }
        else if p.doze { Some("L'écran du téléphone risque de s'éteindre : touche-le une fois.") }
        else if h > w { Some("Le téléphone est debout : couche-le pour une image bien plus nette.") }
        else if p.limit == "bandwidth" { Some("Le Wi-Fi limite la qualité : rapproche le téléphone de la box, ou passe en 5 GHz.") }
        else if p.limit == "cpu" { Some("Le téléphone peine à suivre : baisse la définition ou reste à 30 images par seconde.") }
        else { None }
    }
    /// Quelqu'un regarde-t-il ? Sinon la caméra du téléphone s'éteint.
    pub fn live_wanted(&self) -> bool {
        !self.paused && (self.seen.is_some_and(|t| t.elapsed() < Duration::from_millis(2500)) || self.linked.is_some_and(|t| t.elapsed() < Duration::from_secs(6)) || self.in_use())
    }
    pub fn mic_wanted(&self) -> bool {
        self.cfg.mic && self.mic_live && !self.paused
    }
    /// Un geste sur le cadre reprend la main, sans saut, à partir de ce qui est à l'écran.
    pub fn by_hand(&mut self) {
        if std::mem::take(&mut self.cfg.auto) { (self.cfg.zoom, self.cfg.pan) = self.view }
    }
    pub fn in_use(&self) -> bool {
        self.pw_live || self.v4l_users > 0
    }
}

/// Image d'attente, montrée quand aucun téléphone n'envoie.
fn idle(w: u32, h: u32) -> Arc<Vec<u8>> {
    static CACHE: OnceLock<Mutex<HashMap<(u32, u32), Arc<Vec<u8>>>>> = OnceLock::new();
    CACHE.get_or_init(Default::default).lock().unwrap().entry((w, h)).or_insert_with(|| {
        const RAW: &[u8] = include_bytes!("../assets/attente.gray");
        let mut src = vec![128u8; 1280 * 720 * 2];
        for (i, l) in RAW.iter().enumerate() { src[i * 2] = 16 + (*l as u32 * 219 / 255) as u8 }
        let mut dst = vec![0; (w * h * 2) as usize];
        crate::yuy2::scale(&src, 1280, 720, crate::yuy2::Crop::full(1280, 720), false, &mut dst, w, h);
        Arc::new(dst)
    }).clone()
}

#[cfg(test)]
mod tests {
    use super::*;
    /// Safari ne mesure ni l'encodage ni la batterie : le reste du message doit passer quand même.
    #[test]
    fn message_de_safari() {
        let i = Info::read(br#"{"cams":[{"id":"a","label":"Avant"}],"cam":"a","torch":false,"lock":false,"mic_error":"","zoom":[1,5,0.1],"ev":null,"battery":null,"charging":false,"encode_ms":null,"hidden":true,"doze":null,"limit":"","error":""}"#).unwrap();
        assert_eq!((i.cams.len(), i.cam.as_str(), i.hidden, i.encode_ms, i.battery), (1, "a", true, None, None));
        assert_eq!(Info::read(br#"{"encode_ms":4.5}"#).unwrap().encode_ms, Some(4.5));
        assert!(Info::read(b"[1]").is_err());
    }
    #[test]
    fn sursis() {
        let hub = Hub::for_test();
        let show = |h: &Hub| h.publish(Frame { w: 2, h: 1, data: vec![16, 128, 16, 128], at: Instant::now() });
        let on = |h: &Hub| h.update(|s| { s.phone = Some(Info::default()); s.link = Link::Live });
        // Une liaison jamais établie ne laisse rien derrière elle.
        hub.lost(Duration::ZERO);
        assert!(hub.get().link == Link::None);
        // Il revient pendant le sursis : ni l'image ni le téléphone n'ont disparu.
        on(&hub); show(&hub);
        hub.lost(GRACE - Duration::from_millis(100));
        assert!(hub.get().waiting() && hub.get().phone.is_some() && hub.latest().is_some());
        hub.update(|s| s.link = Link::Live);
        std::thread::sleep(Duration::from_millis(250));
        assert!(hub.get().phone.is_some() && hub.latest().is_some());
        // Il ne revient pas.
        hub.lost(GRACE - Duration::from_millis(100));
        std::thread::sleep(Duration::from_millis(250));
        assert!(hub.get().phone.is_none() && hub.latest().is_none());
        // Il a fermé la page.
        on(&hub); show(&hub);
        hub.left();
        assert!(hub.get().phone.is_none() && hub.latest().is_none());
    }
}
