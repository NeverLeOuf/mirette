//! Cadrage automatique : trouve les visages quelques fois par seconde et y mène le cadre en douceur.
//! Tout se passe sur le PC, sur une image réduite.
use crate::{hub::{Framing, Hub}, yuy2::Crop};
use std::{sync::Arc, time::{Duration, Instant}};

/// Cadre voulu : zoom et centre, le centre en fraction de l'image du téléphone.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct View {
    pub zoom: f32,
    pub x: f32,
    pub y: f32,
}

/// Part de l'image gardée à ce zoom, en largeur et en hauteur.
fn part(w: u32, h: u32, out: (u32, u32), fill: bool, zoom: f32) -> [f32; 2] {
    let c = Crop::new(w, h, out, fill, zoom, [0.0; 2]);
    [c.w as f32 / w as f32, c.h as f32 / h as f32]
}

impl View {
    pub fn from_pan(size: (u32, u32), out: (u32, u32), fill: bool, zoom: f32, pan: [f32; 2]) -> View {
        let p = part(size.0, size.1, out, fill, zoom);
        let at = |i: usize| p[i] / 2.0 + (1.0 - p[i]) * (pan[i] + 1.0) / 2.0;
        View { zoom, x: at(0), y: at(1) }
    }
    pub fn pan(&self, size: (u32, u32), out: (u32, u32), fill: bool) -> [f32; 2] {
        let p = part(size.0, size.1, out, fill, self.zoom);
        let at = |i: usize, c: f32| if p[i] > 0.999 { 0.0 } else { ((c - p[i] / 2.0) / (1.0 - p[i]) * 2.0 - 1.0).clamp(-1.0, 1.0) };
        [at(0, self.x), at(1, self.y)]
    }
}

#[derive(Default)]
pub struct Follow {
    goal: Option<View>,
    now: Option<(View, Instant)>,
    hits: u32,
    seen: Option<Instant>,
}

impl Follow {
    /// Avance d'une image vers le but, ou vers le cadre manuel si personne n'est en vue.
    pub fn step(&mut self, manual: View, t: Instant) -> View {
        let to = self.goal.unwrap_or(manual);
        let (v, last) = self.now.unwrap_or((manual, t));
        let k = 1.0 - (-t.saturating_duration_since(last).as_secs_f32().min(0.1) / 0.45).exp();
        let v = View { zoom: v.zoom * (to.zoom / v.zoom).powf(k), x: v.x + (to.x - v.x) * k, y: v.y + (to.y - v.y) * k };
        self.now = Some((v, t));
        v
    }

    /// Visages trouvés, en fraction de l'image du téléphone : x, y, largeur, hauteur.
    pub fn faces(&mut self, f: &[[f32; 4]], size: (u32, u32), out: (u32, u32), fill: bool, t: Instant) {
        if f.is_empty() {
            self.hits = 0;
            if self.seen.is_none_or(|s| t.saturating_duration_since(s) > Duration::from_millis(2500)) { self.goal = None }
            return;
        }
        // Une fausse détection isolée ne doit pas faire bouger le cadre.
        self.hits += 1;
        if self.hits < 2 { return }
        self.seen = Some(t);
        let lo = |i: usize| f.iter().map(|r| r[i]).fold(f32::MAX, f32::min);
        let hi = |i: usize| f.iter().map(|r| r[i] + r[i + 2]).fold(f32::MIN, f32::max);
        let (x0, y0, x1, y1) = (lo(0), lo(1), hi(0), hi(1));
        let tall = f.iter().map(|r| r[3]).fold(0.0, f32::max);
        let base = part(size.0, size.1, out, fill, 1.0);
        // Un visage occupe environ 30 % de la hauteur ; à plusieurs, tout le monde tient dans le cadre.
        let zoom = (base[1] * 0.30 / tall).min(base[1] / (1.7 * (y1 - y0))).min(base[0] / (1.5 * (x1 - x0))).clamp(1.0, 2.5);
        let p = part(size.0, size.1, out, fill, zoom);
        // Le regard se place un peu au-dessus du milieu.
        let v = View { zoom, x: (x0 + x1) / 2.0, y: (y0 + y1) / 2.0 + p[1] * 0.08 };
        // Un petit mouvement ne déplace rien : le cadre reste posé.
        let still = self.goal.is_some_and(|g| (g.x - v.x).abs() < p[0] * 0.07 && (g.y - v.y).abs() < p[1] * 0.07 && (g.zoom / v.zoom).ln().abs() < 0.18);
        if !still { self.goal = Some(v) }
    }
}

pub fn start(hub: Arc<Hub>) {
    std::thread::Builder::new().name("visages".into()).spawn(move || {
        let mut det = None;
        let mut last = None;
        loop {
            std::thread::sleep(Duration::from_millis(250));
            if !{ let s = hub.get(); s.cfg.auto && s.live_wanted() } { continue }
            let Some(f) = hub.latest().filter(|f| last != Some(f.at)) else { continue };
            last = Some(f.at);
            let det = det.get_or_insert_with(detector);
            let (small, sw, sh) = reduce(&f.data, f.w as usize, f.h as usize);
            let found = det.detect(&rustface::ImageData::new(&small, sw as u32, sh as u32));
            let mut s = hub.get();
            let Some((c, size)) = s.cropped else { continue };
            // De l'image reçue par les applications vers celle du téléphone.
            let (dw, dh) = (f.w as f32, f.h as f32);
            let k = (dw / c.w as f32).min(dh / c.h as f32);
            let (ox, oy) = ((dw - c.w as f32 * k) / 2.0, (dh - c.h as f32 * k) / 2.0);
            let up = dw / sw as f32;
            let boxes: Vec<[f32; 4]> = found.iter().map(|r| {
                let b = r.bbox();
                let (x, y, w, h) = (b.x() as f32 * up, b.y() as f32 * up, b.width() as f32 * up, b.height() as f32 * up);
                let x = if s.cfg.mirror { dw - x - w } else { x };
                [((x - ox) / k + c.x as f32) / size.0 as f32, ((y - oy) / k + c.y as f32) / size.1 as f32, w / k / size.0 as f32, h / k / size.1 as f32]
            }).collect();
            let (out, fill) = ((f.w, f.h), s.cfg.framing == Framing::Fill);
            s.follow.faces(&boxes, size, out, fill, Instant::now());
        }
    }).unwrap();
}

pub fn detector() -> Box<dyn rustface::Detector> {
    let m = rustface::read_model(&include_bytes!("../assets/visages.bin")[..]).expect("modèle des visages");
    let mut d = rustface::create_detector_with_model(m);
    d.set_min_face_size(40);
    d.set_score_thresh(2.0);
    d.set_pyramid_scale_factor(0.8);
    d.set_slide_window_step(4, 4);
    d
}

/// Luminance réduite à 480 points de large environ.
pub fn reduce(data: &[u8], w: usize, h: usize) -> (Vec<u8>, usize, usize) {
    let n = (w / 480).max(1);
    let (sw, sh) = (w / n, h / n);
    let mut out = Vec::with_capacity(sw * sh);
    for y in 0..sh {
        for x in 0..sw {
            let s: u32 = (0..n).flat_map(|j| (0..n).map(move |i| (i, j))).map(|(i, j)| data[((y * n + j) * w + x * n + i) * 2] as u32).sum();
            out.push((s / (n * n) as u32) as u8);
        }
    }
    (out, sw, sh)
}

#[cfg(test)]
mod tests {
    use super::*;
    const S: (u32, u32) = (1920, 1080);

    #[test]
    fn cadre_et_position_se_correspondent() {
        for (size, fill) in [(S, true), ((1080, 1920), true), ((1080, 1920), false)] {
            for pan in [[0.0, 0.0], [-1.0, 0.5], [0.7, -0.3]] {
                let v = View::from_pan(size, S, fill, 2.0, pan);
                let p = v.pan(size, S, fill);
                assert!((p[0] - pan[0]).abs() < 0.01 && (p[1] - pan[1]).abs() < 0.01, "{size:?} {pan:?} {p:?}");
            }
        }
    }
    #[test]
    fn suit_sans_trembler() {
        let mut f = Follow::default();
        let manual = View { zoom: 1.0, x: 0.5, y: 0.5 };
        let mut t = Instant::now();
        let face = |x: f32| [[x, 0.3, 0.09, 0.16]];
        f.faces(&face(0.7), S, S, true, t);
        assert!(f.goal.is_none(), "une détection isolée ne suffit pas");
        f.faces(&face(0.7), S, S, true, t);
        let g = f.goal.unwrap();
        assert!(g.zoom > 1.7 && (g.x - 0.745).abs() < 0.01, "{g:?}");
        f.faces(&face(0.71), S, S, true, t);
        assert_eq!(f.goal, Some(g), "un petit mouvement ne déplace rien");
        let mut old = f.step(manual, t);
        for _ in 0..120 {
            t += Duration::from_millis(33);
            let v = f.step(manual, t);
            assert!((v.x - old.x).abs() < 0.03, "pas de saut");
            old = v;
        }
        assert!((old.x - g.x).abs() < 0.01 && (old.zoom - g.zoom).abs() < 0.02);
        t += Duration::from_secs(3);
        f.faces(&[], S, S, true, t);
        assert!(f.goal.is_none(), "plus personne : retour au cadre manuel");
    }
    #[test]
    fn garde_tout_le_monde() {
        let mut f = Follow::default();
        let two = [[0.1, 0.3, 0.09, 0.16], [0.8, 0.3, 0.09, 0.16]];
        for _ in 0..2 { f.faces(&two, S, S, true, Instant::now()) }
        assert_eq!(f.goal.unwrap().zoom, 1.0);
    }
}
