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
    /// Nom du PC sur le réseau local, sans « .local ». Choisi une fois pour toutes par `mdns`.
    pub host: String,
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
        Config { token: String::new(), port: 7443, host: String::new(), height: 1080, fps: 30, mirror: false, framing: Framing::Fill, zoom: 1.0, pan: [0.0; 2], cam: String::new(), auto: false, look: Look::default(), back: Back::None, glow: 0.0, scenes: [None, None, None], mic: false, quiet: false, paired: false, firewall_done: false }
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
    pub encode_ms: f32,
    pub hidden: bool,
    /// Rien n'empêche l'écran du téléphone de s'éteindre.
    pub doze: bool,
    /// Ce qui bride l'image selon le téléphone : « bandwidth », « cpu » ou rien.
    pub limit: String,
    pub error: String,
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

/// Où en est le téléphone avant que la liaison soit faite.
#[derive(Clone, Copy, PartialEq, PartialOrd, Debug)]
pub enum Step {
    /// Il a joint le PC : même réseau, pare-feu ouvert.
    Found,
    /// L'avertissement est passé, la page est affichée.
    Page,
    /// Il a envoyé son offre, la vidéo s'établit.
    Link,
}

pub struct State {
    pub cfg: Config,
    /// Port réellement ouvert, voisin de celui des réglages si un autre programme l'occupe.
    pub port: u16,
    pub step: Option<(Step, Instant)>,
    /// Première offre d'une série restée sans liaison.
    pub tried: Option<Instant>,
    /// Le téléphone a joint la page mais la vidéo n'a pas pu passer.
    pub blocked: bool,
    pub phone: Option<Info>,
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
            st: Mutex::new(State { port: cfg.port, step: None, tried: None, blocked: false, cfg, phone: None, lens: LENS, stats: Stats::default(), paused: false, seen: None, linked: None, pw_live: false, pw_size: None, apps: vec![], v4l: V4l::Missing, v4l_users: 0, mic_live: false, follow: Default::default(), view: (1.0, [0.0; 2]), cropped: None, pulse: VecDeque::new(), error: String::new() }),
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
    /// Attend une image, au plus `d`.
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
    /// Étape du téléphone. Oubliée au bout de deux minutes, s'il est reparti.
    pub fn step(&self) -> Option<Step> {
        self.step.filter(|(_, t)| t.elapsed() < Duration::from_secs(120)).map(|s| s.0)
    }
    pub fn reach(&mut self, n: Step) {
        // Le téléphone recommence toutes les dix secondes environ : une offre de plus veut dire que la vidéo ne passe pas.
        if n == Step::Link {
            let again = self.step.is_some_and(|(s, t)| s == Step::Link && t.elapsed() < Duration::from_secs(15));
            let first = self.tried.filter(|_| again).unwrap_or_else(Instant::now);
            self.tried = Some(first);
            self.blocked |= first.elapsed() > Duration::from_secs(8);
        }
        // La page se recharge parfois pendant la connexion : on n'affiche pas de recul immédiat.
        if self.step.is_none_or(|(s, t)| n >= s || t.elapsed() > Duration::from_secs(3)) { self.step = Some((n, Instant::now())) }
    }
    /// Retard total estimé, du capteur à l'application, hors capteur lui-même.
    pub fn delay(&self) -> f32 {
        self.stats.pc_ms + self.stats.rtt_ms / 2.0 + self.phone.as_ref().map_or(0.0, |p| p.encode_ms)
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
mod etapes {
    use super::*;
    #[test]
    fn video_bloquee() {
        let hub = Hub::for_test();
        let ago = |s| Instant::now() - Duration::from_secs(s);
        let offer = |tried, last| { let mut s = hub.get(); (s.blocked, s.tried, s.step) = (false, Some(ago(tried)), Some((Step::Link, ago(last)))); s.reach(Step::Link); s.blocked };
        assert!(!offer(1, 1), "deux offres rapprochées : rien d'anormal");
        assert!(offer(10, 9), "toujours rien après dix secondes");
        assert!(!offer(3600, 3600), "un essai abandonné il y a longtemps ne compte pas");
        // La page rechargée ne fait pas reculer l'affichage tout de suite.
        let mut s = hub.get();
        s.reach(Step::Page);
        assert_eq!(s.step(), Some(Step::Link));
    }
}
