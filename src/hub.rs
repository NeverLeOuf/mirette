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
    #[serde(default)]
    pub name: String,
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
    /// Zoom de l'objectif du téléphone.
    #[serde(default = "one")]
    pub optic: f32,
}
fn one() -> f32 { 1.0 }
impl Scene {
    pub fn title(&self, i: usize) -> String { if self.name.trim().is_empty() { format!("Scène {}", i + 1) } else { self.name.trim().into() } }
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
    /// La fenêtre se rouvre comme on l'a laissée : taille, plein écran, panneau et onglet.
    pub window: [f32; 2],
    pub maximized: bool,
    pub panel: bool,
    pub tab: u8,
    pub mic: bool,
    /// Retire les bruits de fond du micro.
    pub quiet: bool,
    /// Un téléphone s'est déjà connecté : le pare-feu et le certificat sont réglés.
    pub paired: bool,
    pub firewall_done: bool,
}
impl Default for Config {
    fn default() -> Self {
        Config { token: String::new(), port: 7443, height: 1080, fps: 30, mirror: false, framing: Framing::Fill, zoom: 1.0, pan: [0.0; 2], cam: String::new(), auto: false, look: Look::default(), back: Back::None, glow: 0.0, scenes: [None, None, None], window: [1280.0, 780.0], maximized: false, panel: true, tab: 0, mic: false, quiet: false, paired: false, firewall_done: false }
    }
}
impl Config {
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
    /// Ce que le téléphone sait figer : « focus », « light », « white ». Safari n'offre que « white ».
    pub locks: Vec<String>,
    /// Raison pour laquelle le micro ne s'ouvre pas.
    pub mic_error: String,
    /// min, max, pas
    pub zoom: Option<[f32; 3]>,
    pub ev: Option<[f32; 3]>,
    /// Distance de netteté et température des blancs, réglables à la main sur certains Android.
    pub focus: Option<[f32; 3]>,
    pub white: Option<[f32; 3]>,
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
    /// Rien tant que le téléphone règle seul.
    pub focus: Option<f32>,
    pub white: Option<f32>,
}
const LENS: Lens = Lens { zoom: None, ev: 0.0, torch: false, lock: false, focus: None, white: None };

/// Rendus prêts à l'emploi, dans l'ordre affiché sur le PC et sur le téléphone.
const fn look(light: f32, contrast: f32, sat: f32, warm: f32) -> Look { Look { light, contrast, sat, warm } }
pub const LOOKS: [(&str, Look); 6] = [
    ("Naturel", look(0.0, 0.0, 0.0, 0.0)), ("Chaud", look(0.1, 0.05, 0.1, 0.55)), ("Frais", look(0.08, 0.1, 0.0, -0.5)),
    ("Vif", look(0.05, 0.3, 0.4, 0.0)), ("Film", look(0.12, -0.28, -0.3, 0.3)), ("N & B", look(0.0, 0.2, -1.0, 0.0)),
];

/// Ce que le téléphone demande de changer. Tout est borné ici : la page n'est pas crue sur parole.
#[derive(Deserialize, Default)]
#[serde(default)]
pub struct Ask {
    cam: Option<String>,
    torch: Option<bool>,
    paused: Option<bool>,
    auto: Option<bool>,
    /// Grossissement total, objectif et recadrage réunis.
    scale: Option<f32>,
    /// Grossissement pris entièrement par l'objectif.
    optic: Option<f32>,
    pan: Option<[f32; 2]>,
    reset: Option<bool>,
    look: Option<Look>,
    back: Option<Back>,
    scene: Option<usize>,
    ev: Option<f32>,
    lock: Option<bool>,
    /// Zéro ou moins : le téléphone reprend la main.
    focus: Option<f32>,
    white: Option<f32>,
}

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
    /// Dernier cadre annoncé au téléphone depuis une image, et quand.
    told: Mutex<(Instant, Option<[u32; 4]>)>,
    pub sound: Mutex<crate::mic_pw::Sound>,
    /// Image d'arrière-plan choisie.
    pub picture: Mutex<Option<Arc<image::RgbImage>>>,
    /// Vignette YUY2 de l'image avant tout rendu, pour montrer les rendus sur la vraie scène.
    pub thumb: Mutex<Option<(Instant, Vec<u8>)>>,
}
pub const THUMB: (usize, usize) = (176, 98);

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
        let ok = |v: f32, lo: f32| if v.is_finite() { v.clamp(lo, 8000.0) } else { lo };
        cfg.window = [ok(cfg.window[0], 800.0), ok(cfg.window[1], 600.0)];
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
            st: Mutex::new(State { cfg, phone: None, lens: LENS, stats: Stats::default(), paused: false, seen: None, linked: None, pw_live: false, pw_size: None, apps: vec![], v4l: V4l::Missing, v4l_users: 0, mic_live: false, follow: Default::default(), view: (1.0, [0.0; 2]), cropped: None, pulse: VecDeque::new(), error: String::new() }),
            latest: Mutex::new(None),
            fresh: Condvar::new(),
            phone_tx: Mutex::new(None),
            pw_tx: Mutex::new(None),
            egui: Mutex::new(None),
            sent: Mutex::new(String::new()),
            told: Mutex::new((Instant::now(), None)),
            sound: Default::default(),
            picture: Default::default(),
            thumb: Default::default(),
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
            if s.lens.zoom.unwrap_or(1.0) != n.optic { s.lens.zoom = Some(n.optic) }
            (s.cfg.framing, s.cfg.zoom, s.cfg.pan, s.cfg.mirror, s.cfg.auto, s.cfg.look, s.cfg.back, s.cfg.glow) = (n.framing, n.zoom.clamp(1.0, 5.0), n.pan, n.mirror, n.auto, n.look, n.back, n.glow);
        });
        self.save();
    }
    pub fn keep(&self, i: usize) {
        self.update(|s| {
            let mut n = s.scene();
            n.name = s.cfg.scenes[i].as_ref().map(|o| o.name.clone()).unwrap_or_default();
            if n.cam.is_empty() { if let Some(p) = &s.phone { n.cam = p.cam.clone() } }
            s.cfg.scenes[i] = Some(n);
        });
        self.save();
    }

    /// Applique une demande faite depuis le téléphone.
    pub fn obey(&self, a: Ask) {
        if let Some(c) = a.cam { self.set_lens(&c) }
        if let Some(i) = a.scene.filter(|i| *i < 3) { self.recall(i) }
        let keep = a.auto.is_some() || a.scale.is_some() || a.optic.is_some() || a.pan.is_some() || a.reset.is_some() || a.look.is_some() || a.back.is_some();
        let picture = self.picture.lock().unwrap().is_some();
        self.update(|s| {
            let ok = |v: &f32| v.is_finite();
            if let Some(t) = a.torch { s.lens.torch = t }
            if let Some(p) = a.paused { s.paused = p }
            if let Some(on) = a.auto { if on { s.cfg.auto = true } else { s.by_hand() } }
            if a.reset == Some(true) { s.reset() }
            if let Some(z) = a.optic.filter(ok) { s.set_optic(z) }
            if let Some(z) = a.scale.filter(ok) { s.set_scale(z) }
            if let Some(p) = a.pan.filter(|p| p.iter().all(ok)) { s.by_hand(); s.cfg.pan = p.map(|v| v.clamp(-1.0, 1.0)) }
            if let Some(l) = a.look { let c = |v: f32| if v.is_finite() { v.clamp(-1.0, 1.0) } else { 0.0 }; s.cfg.look = Look { light: c(l.light), contrast: c(l.contrast), sat: c(l.sat), warm: c(l.warm) } }
            // Sans image choisie sur le PC, il n'y a rien à mettre derrière.
            if let Some(b) = a.back.filter(|b| *b != Back::Picture || picture) { s.cfg.back = b }
            if let Some(v) = a.ev.filter(ok) { s.lens.ev = v }
            if let Some(l) = a.lock { s.lens.lock = l }
            if let Some(v) = a.focus.filter(ok) { s.lens.focus = (v > 0.0).then_some(v) }
            if let Some(v) = a.white.filter(ok) { s.lens.white = (v > 0.0).then_some(v) }
        });
        if keep { self.save() }
    }

    /// Garde de temps en temps une petite copie de l'image sans rendu, si la fenêtre est ouverte.
    pub fn tease(&self, data: &[u8], w: usize, h: usize) {
        let (tw, th) = THUMB;
        let mut t = self.thumb.lock().unwrap();
        if w < tw || h < th || t.as_ref().is_some_and(|t| t.0.elapsed() < Duration::from_millis(200)) || !self.get().seen.is_some_and(|t| t.elapsed() < Duration::from_secs(2)) { return }
        let mut out = Vec::with_capacity(tw * th * 2);
        for y in 0..th {
            let row = &data[y * h / th * w * 2..][..w * 2];
            for x in 0..tw / 2 { let a = x * 2 * w / tw / 2 * 4; let b = (x * 2 + 1) * w / tw / 2 * 4; out.extend([row[a], row[a + 1], row[b], row[a + 3]]) }
        }
        *t = Some((Instant::now(), out));
    }

    /// Envoie au téléphone l'état complet voulu ; il s'y conforme.
    pub fn sync(&self, force: bool) {
        let picture = self.picture.lock().unwrap().is_some();
        let msg = {
            let s = self.get();
            let (w, h, fps) = s.cfg.film();
            let live = s.live_wanted();
            let scenes = [0, 1, 2].map(|i| s.cfg.scenes[i].as_ref().map(|n| n.title(i)));
            let crop = s.part().filter(|_| live);
            serde_json::json!({"t": "set", "live": live, "used": s.in_use(), "cam": s.cfg.cam, "w": w, "h": h, "fps": fps, "kbps": s.cfg.kbps(), "paused": s.paused, "auto": s.cfg.auto,
                "zoom": s.lens.zoom, "ev": s.lens.ev, "torch": s.lens.torch, "lock": s.lens.lock, "focus": s.lens.focus, "white": s.lens.white,
                "scale": s.scale(), "range": s.range(), "crop": crop, "mirror": s.cfg.mirror, "look": s.cfg.look, "back": s.cfg.back, "picture": picture,
                "scenes": scenes, "scene": s.current(),
                "mic": s.cfg.mic, "listen": s.mic_wanted()})
            .to_string()
        };
        let mut sent = self.sent.lock().unwrap();
        if force || *sent != msg {
            if let Some(tx) = &*self.phone_tx.lock().unwrap() {
                if force { let _ = tx.send(crate::rtc::Ev::Say(serde_json::json!({"t": "looks", "looks": LOOKS}).to_string())); }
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
        // Le viseur du téléphone suit le cadre, sans lui écrire à chaque image.
        let part = self.get().part();
        let late = { let mut t = self.told.lock().unwrap(); let late = t.1 != part && t.0.elapsed() >= Duration::from_millis(100); if late { *t = (Instant::now(), part) } late };
        if late { self.sync(false) }
        self.repaint();
    }
    pub fn clear(&self) {
        *self.latest.lock().unwrap() = None;
        *self.thumb.lock().unwrap() = None;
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
    /// Bornes du zoom de l'objectif. Certains appareils comptent en unités à eux (100 à 500) : on les ignore.
    pub fn optics(&self) -> Option<[f32; 2]> {
        self.phone.as_ref()?.zoom.map(|z| [z[0], z[1]]).filter(|z| z[0] <= 1.0 && z[0] > 0.0 && z[1] > 1.0)
    }
    fn optic(&self) -> f32 { self.optics().map_or(1.0, |[lo, hi]| self.lens.zoom.unwrap_or(1.0).clamp(lo, hi)) }
    /// Grossissement que l'on voit : l'objectif, puis le recadrage fait ici.
    pub fn scale(&self) -> f32 {
        let z = if self.cfg.auto { self.view.0 } else { self.cfg.zoom };
        (self.optic() * z * 100.0).round() / 100.0
    }
    pub fn range(&self) -> [f32; 2] { [self.optics().map_or(1.0, |z| z[0]), self.optic() * 5.0] }
    /// Le recadrage d'abord, qui laisse déplacer le cadre ; sous sa limite, c'est l'objectif qui recule.
    pub fn set_scale(&mut self, z: f32) {
        self.by_hand();
        let o = self.optic();
        match self.optics() {
            Some([lo, _]) if z < o => { self.lens.zoom = Some(z.max(lo)); self.cfg.zoom = 1.0 }
            _ => self.cfg.zoom = (z / o).clamp(1.0, 5.0),
        }
    }
    pub fn set_optic(&mut self, z: f32) {
        let Some([lo, hi]) = self.optics() else { return };
        self.lens.zoom = Some(z.clamp(lo, hi));
        if !self.cfg.auto { (self.cfg.zoom, self.cfg.pan) = (1.0, [0.0; 2]) }
    }
    pub fn reset(&mut self) {
        (self.cfg.auto, self.cfg.zoom, self.cfg.pan) = (false, 1.0, [0.0; 2]);
        if self.lens.zoom.is_some() { self.lens.zoom = Some(1.0) }
    }
    /// Zone de l'image du téléphone que voient les applications, en millièmes : il la montre dans son viseur.
    fn part(&self) -> Option<[u32; 4]> {
        let part = |v: u32, n: u32| (v as f32 / n.max(1) as f32 * 1000.0).round() as u32;
        self.cropped.map(|(c, (w, h))| [part(c.x, w), part(c.y, h), part(c.w, w), part(c.h, h)])
    }
    pub fn scene(&self) -> Scene {
        let c = &self.cfg;
        Scene { name: String::new(), cam: c.cam.clone(), framing: c.framing, zoom: c.zoom, pan: c.pan, mirror: c.mirror, auto: c.auto, look: c.look, back: c.back, glow: c.glow, optic: self.optic() }
    }
    /// La scène qui correspond à la vue actuelle. Une scène qui suit les visages n'a pas de cadre fixe à comparer.
    pub fn current(&self) -> Option<usize> {
        let cam = self.phone.as_ref().map_or("", |p| &p.cam);
        let now = self.scene();
        self.cfg.scenes.iter().position(|s| s.as_ref().is_some_and(|s| {
            let mut n = Scene { name: s.name.clone(), cam: s.cam.clone(), ..now.clone() };
            if s.auto { (n.zoom, n.pan) = (s.zoom, s.pan) }
            (s.cam == now.cam || s.cam == cam) && *s == n
        }))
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
mod tests {
    use super::*;
    fn phone(zoom: Option<[f32; 3]>) -> Arc<Hub> {
        let h = Hub::for_test();
        h.get().phone = Some(Info { zoom, ..Default::default() });
        h
    }
    #[test]
    fn un_seul_zoom() {
        let h = phone(Some([0.5, 10.0, 0.1]));
        let mut s = h.get();
        assert_eq!((s.scale(), s.range()), (1.0, [0.5, 5.0]));
        s.set_scale(0.7);
        assert_eq!((s.lens.zoom, s.cfg.zoom), (Some(0.7), 1.0), "sous 1×, c'est l'objectif qui recule");
        s.set_optic(2.0);
        s.set_scale(3.0);
        assert_eq!((s.lens.zoom, s.cfg.zoom, s.scale()), (Some(2.0), 1.5, 3.0), "au-delà, on recadre");
        s.reset();
        assert_eq!(s.scale(), 1.0);
        drop(s);
        for z in [None, Some([100.0, 500.0, 1.0])] {
            let h = phone(z);
            let mut s = h.get();
            s.set_optic(2.0);
            s.set_scale(0.2);
            assert_eq!((s.lens.zoom, s.scale()), (None, 1.0), "sans zoom d'objectif, on ne descend pas sous 1×");
        }
    }
    #[test]
    fn demandes_du_telephone() {
        // Une demande hors bornes, ou qui n'a pas de sens, ne doit rien casser.
        let h = phone(None);
        let a = |t: &str| serde_json::from_str::<Ask>(t).unwrap();
        { let mut s = h.get(); let v = s.scene(); s.cfg.scenes[1] = Some(v); }
        assert_eq!(h.get().current(), Some(1));
        let s = |h: &Hub, x: Ask| { // sans toucher aux réglages enregistrés
            let (l, p, z) = (x.look, x.pan, x.scale);
            let mut s = h.get();
            if let Some(z) = z { s.set_scale(z) }
            (l, p, s.cfg.zoom)
        };
        assert_eq!(s(&h, a(r#"{"scale":900}"#)).2, 5.0);
        assert_eq!(h.get().current(), None, "le cadre a bougé");
        assert!(a(r#"{"look":{"warm":1}}"#).look.is_some_and(|l| l.warm == 1.0 && l.light == 0.0));
        assert!(serde_json::from_str::<Ask>(r#"{"back":"Lune"}"#).is_err());
        let mut n = h.get().scene();
        assert_eq!(n.title(1), "Scène 2");
        n.name = "  Bureau ".into();
        assert_eq!(n.title(1), "Bureau");
        let old = r#"{"cam":"","framing":"Fill","zoom":1.0,"pan":[0,0],"mirror":false,"auto":false,"look":{}}"#;
        assert_eq!(serde_json::from_str::<Scene>(old).unwrap().optic, 1.0, "scène d'une version précédente");
    }
}
