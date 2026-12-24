//! État partagé entre le téléphone, les sorties caméra et la fenêtre.
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, mpsc::Sender},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
pub enum Framing {
    Fill,
    Fit,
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
    /// Un téléphone s'est déjà connecté : le pare-feu et le certificat sont réglés.
    pub paired: bool,
    pub firewall_done: bool,
}
impl Default for Config {
    fn default() -> Self {
        Config { token: String::new(), port: 7443, height: 1080, fps: 30, mirror: false, framing: Framing::Fill, zoom: 1.0, pan: [0.0; 2], cam: String::new(), paired: false, firewall_done: false }
    }
}
impl Config {
    pub fn size(&self) -> (u32, u32) {
        (self.height * 16 / 9, self.height)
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
    /// min, max, pas
    pub zoom: Option<[f32; 3]>,
    pub ev: Option<[f32; 3]>,
    pub battery: Option<f32>,
    pub charging: bool,
    pub encode_ms: f32,
    pub hidden: bool,
    pub error: String,
}

/// Réglages propres à l'optique du téléphone, remis à zéro quand on en change.
#[derive(Clone, Copy, PartialEq)]
pub struct Lens {
    pub zoom: Option<f32>,
    pub ev: f32,
    pub torch: bool,
}
const LENS: Lens = Lens { zoom: None, ev: 0.0, torch: false };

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
        if ![720, 1080].contains(&cfg.height) { cfg.height = 1080 }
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
            st: Mutex::new(State { cfg, phone: None, lens: LENS, stats: Stats::default(), paused: false, seen: None, linked: None, pw_live: false, pw_size: None, apps: vec![], v4l: V4l::Missing, v4l_users: 0, error: String::new() }),
            latest: Mutex::new(None),
            fresh: Condvar::new(),
            phone_tx: Mutex::new(None),
            pw_tx: Mutex::new(None),
            egui: Mutex::new(None),
            sent: Mutex::new(String::new()),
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

    /// Envoie au téléphone l'état complet voulu ; il s'y conforme.
    pub fn sync(&self, force: bool) {
        let msg = {
            let s = self.get();
            let (w, h) = s.cfg.size();
            let live = s.live_wanted();
            serde_json::json!({"t": "set", "live": live, "used": s.in_use(), "cam": s.cfg.cam, "w": w, "h": h, "fps": s.cfg.fps,
                "zoom": s.lens.zoom, "ev": s.lens.ev, "torch": s.lens.torch})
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
    /// Quelqu'un regarde-t-il ? Sinon la caméra du téléphone s'éteint.
    pub fn live_wanted(&self) -> bool {
        !self.paused && (self.seen.is_some_and(|t| t.elapsed() < Duration::from_millis(2500)) || self.linked.is_some_and(|t| t.elapsed() < Duration::from_secs(6)) || self.in_use())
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
