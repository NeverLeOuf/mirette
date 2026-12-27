//! Arrière-plan : le flouter ou le remplacer, et éclairer la personne. Tout est calculé sur le PC.
//! Une silhouette de 256×144 est cherchée sur chaque image, puis étirée à la taille de la vidéo.
//! Ce fichier est le repli par le processeur ; la carte graphique fait la même chose dans `gpu.rs`.
use crate::hub::Hub;
use serde::{Deserialize, Serialize};
use std::sync::{Arc, OnceLock};
use tract_onnx::prelude::*;

#[derive(Clone, Copy, PartialEq, Default, Debug, Serialize, Deserialize)]
pub enum Back {
    #[default]
    None,
    Soft,
    Strong,
    Picture,
}

const MW: usize = 256;
const MH: usize = 144;

type Model = Arc<TypedRunnableModel>;
/// Chargé une fois, hors du chemin de l'image. `None` : le chargement a échoué.
static MODEL: OnceLock<Option<Model>> = OnceLock::new();

fn load() -> TractResult<Model> {
    let mut data = &include_bytes!("../assets/silhouette.onnx")[..];
    // Le fichier annonce des tailles variables que tract ne sait pas concilier avec une seule image.
    tract_onnx::onnx().with_ignore_output_shapes(true).with_ignore_value_info(true).model_for_read(&mut data)?
        .with_input_fact(0, f32::fact([1usize, 3, MH, MW]).into())?.into_optimized()?.into_runnable()
}
pub fn prepare() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| { std::thread::spawn(|| MODEL.set(load().map_err(|e| eprintln!("arrière-plan : {e}")).ok())); });
}
/// Le modèle n'a pas pu être chargé : tout reste flou, il faut le dire.
pub fn broken() -> bool { MODEL.get().is_some_and(|m| m.is_none()) }

/// Une grille de valeurs sur 0..=255, à étirer à la taille de l'image.
struct Plane { w: usize, h: usize, v: Vec<u8> }

/// Positions d'étirement de `from` points vers `to` : point de départ et poids sur 256.
fn steps(from: usize, to: usize) -> Vec<(usize, u32)> {
    (0..to).map(|i| {
        let f = ((i as f32 + 0.5) * from as f32 / to as f32 - 0.5).clamp(0.0, (from - 1) as f32);
        let k = (f as usize).min(from.saturating_sub(2));
        (k, ((f - k as f32) * 256.0) as u32)
    }).collect()
}
impl Plane {
    /// Une ligne étirée. `mid` sert de brouillon.
    fn row(&self, (y, wy): (usize, u32), xs: &[(usize, u32)], mid: &mut Vec<u32>, out: &mut [u8]) {
        let (a, b) = (&self.v[y * self.w..][..self.w], &self.v[(y + 1) * self.w..][..self.w]);
        mid.clear();
        mid.extend(a.iter().zip(b).map(|(a, b)| *a as u32 * (256 - wy) + *b as u32 * wy));
        for (o, &(x, w)) in out.iter_mut().zip(xs) { *o = ((mid[x] * (256 - w) + mid[x + 1] * w) >> 16) as u8 }
    }
}

#[derive(Default)]
pub struct Fond {
    /// Silhouette lissée de l'image précédente, entre 0 et 1.
    mask: Vec<f32>,
    /// Image de remplacement à la taille de la vidéo, et celle dont elle vient.
    picture: Option<(Arc<image::RgbImage>, usize, usize, Vec<u8>)>,
}

impl Fond {
    /// Modifie l'image YUY2 (échelle vidéo) sur place.
    pub fn apply(&mut self, hub: &Hub, data: &mut [u8], w: usize, h: usize) {
        let (back, glow) = { let s = hub.get(); (s.cfg.back, s.cfg.glow.clamp(0.0, 1.0)) };
        if back == Back::None && glow == 0.0 { self.mask.clear(); return }
        if !hub.gpu.hoped() { prepare() }
        let known = self.silhouette(data, w, h);
        // Sans silhouette, on ne laisse pas voir la pièce : toute l'image est floutée.
        let mask = if known { Plane { w: MW, h: MH, v: self.mask.iter().map(|m| (smooth(*m) * 255.0) as u8).collect() } } else { Plane { w: 2, h: 2, v: vec![if back == Back::None { 255 } else { 0 }; 4] } };
        if !known && back == Back::None { return }
        let picture = hub.picture.lock().unwrap().clone().filter(|_| back == Back::Picture && known);
        if let Some(p) = &picture {
            if self.picture.as_ref().is_none_or(|(q, a, b, _)| !Arc::ptr_eq(p, q) || (*a, *b) != (w, h)) { self.picture = Some((p.clone(), w, h, cover(p, w, h))) }
        } else { self.picture = None }
        let blur = (back != Back::None && picture.is_none()).then(|| blurred(data, w, h, &mask, if back == Back::Soft { 2 } else { 5 }));
        let lit: [u8; 256] = std::array::from_fn(|i| {
            let v = ((i as f32 - 16.0) / 219.0).clamp(0.0, 1.0);
            // Relève surtout les tons moyens, comme une lampe devant soi.
            (16.5 + 219.0 * v.powf(1.0 - 0.45 * glow)) as u8
        });
        let still = self.picture.as_ref().map(|p| &p.3[..]);
        let (mx, my) = (steps(mask.w, w), steps(mask.h, h));
        let grid = blur.as_ref().map(|b| (steps(b[0].w, w), steps(b[0].w, w / 2), steps(b[0].h, h)));
        let line = w * 2;
        let band = h.div_ceil(std::thread::available_parallelism().map_or(3, |n| n.get().clamp(2, 6)));
        rayon::scope(|s| for (n, part) in data.chunks_mut(line * band).enumerate() {
            let (mask, mx, my, blur, grid, lit) = (&mask, &mx, &my, &blur, &grid, &lit);
            s.spawn(move |_| {
                let (mut mid, mut m) = (vec![], vec![0u8; w]);
                let mut bg = [vec![0u8; w], vec![0u8; w / 2], vec![0u8; w / 2]];
                for (i, row) in part.chunks_exact_mut(line).enumerate() {
                    let y = n * band + i;
                    mask.row(my[y], mx, &mut mid, &mut m);
                    if glow > 0.0 {
                        for (p, m) in row.chunks_exact_mut(2).zip(&m) { p[0] = mix(lit[p[0] as usize], p[0], *m) }
                    }
                    if let (Some(b), Some((lx, cx, ys))) = (blur, grid) {
                        for (k, xs) in [lx, cx, cx].into_iter().enumerate() { b[k].row(ys[y], xs, &mut mid, &mut bg[k]) }
                        for (x, p) in row.chunks_exact_mut(4).enumerate() {
                            let (a, b) = (m[x * 2], m[x * 2 + 1]);
                            p.copy_from_slice(&[mix(p[0], bg[0][x * 2], a), mix(p[1], bg[1][x], a), mix(p[2], bg[0][x * 2 + 1], b), mix(p[3], bg[2][x], a)]);
                        }
                    } else if let Some(s) = still {
                        for ((p, q), m) in row.chunks_exact_mut(4).zip(s[y * line..].chunks_exact(4)).zip(m.chunks_exact(2)) {
                            p.copy_from_slice(&[mix(p[0], q[0], m[0]), mix(p[1], q[1], m[0]), mix(p[2], q[2], m[1]), mix(p[3], q[3], m[0])]);
                        }
                    }
                }
            });
        });
    }

    /// Cherche la personne. Faux si le modèle n'est pas prêt.
    fn silhouette(&mut self, data: &[u8], w: usize, h: usize) -> bool {
        let Some(Some(model)) = MODEL.get() else { return false };
        let mut t = vec![0f32; 3 * MW * MH];
        for y in 0..MH {
            // Trois lignes par point suffisent à éviter le scintillement.
            let rows: [&[u8]; 3] = std::array::from_fn(|k| &data[((y * 3 + k) * h / (MH * 3)) * w * 2..][..w * 2]);
            for x in 0..MW {
                let (a, b) = (x * w / MW / 2, ((x + 1) * w / MW / 2).max(x * w / MW / 2 + 1));
                let (mut l, mut u, mut v) = (0u32, 0u32, 0u32);
                for r in rows { for p in r[a * 4..b * 4].chunks_exact(4) { l += p[0] as u32 + p[2] as u32; u += p[1] as u32; v += p[3] as u32 } }
                let n = (3 * (b - a)) as f32;
                let (l, u, v) = ((l as f32 / n / 2.0 - 16.0) / 219.0, (u as f32 / n - 128.0) / 224.0, (v as f32 / n - 128.0) / 224.0);
                for (c, k) in [l + 1.5748 * v, l - 0.1873 * u - 0.4681 * v, l + 1.8556 * u].into_iter().enumerate() { t[(c * MH + y) * MW + x] = k.clamp(0.0, 1.0) }
            }
        }
        let run = || -> TractResult<Vec<f32>> {
            let r = model.run(tvec!(Tensor::from_shape(&[1, 3, MH, MW], &t)?.into()))?;
            Ok(r[0].to_plain_array_view::<f32>()?.iter().copied().collect())
        };
        let Some(new) = run().ok().filter(|m| m.len() == MW * MH) else { return false };
        if self.mask.len() != new.len() { self.mask = new; return true }
        // Un bord hésitant bouge doucement, un vrai mouvement passe tout de suite.
        for (m, n) in self.mask.iter_mut().zip(new) {
            let d = n - *m;
            *m += d * (0.35 + d.abs()).min(1.0);
        }
        true
    }
}

fn smooth(m: f32) -> f32 {
    let t = ((m - 0.3) / 0.5).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}
#[inline(always)]
fn mix(front: u8, back: u8, m: u8) -> u8 {
    let m = m as u32 + (m >> 7) as u32;
    ((front as u32 * m + back as u32 * (256 - m) + 128) >> 8) as u8
}

/// Fond réduit au huitième et flouté, en Y, U et V. La personne n'y compte pas, sinon elle ferait un halo.
fn blurred(data: &[u8], w: usize, h: usize, mask: &Plane, radius: usize) -> [Plane; 3] {
    let (sw, sh) = ((w / 8).max(2), (h / 8).max(2));
    // Y, U, V pondérés, puis le poids lui-même.
    let mut p: [Vec<f32>; 4] = std::array::from_fn(|_| vec![0.0; sw * sh]);
    for y in 0..sh {
        for x in 0..sw {
            let m = mask.v[(y * mask.h / sh) * mask.w + x * mask.w / sw] as f32 / 255.0;
            let k = (1.0 - m) + 0.002;
            let mut s = [0u32; 3];
            for j in [1, 3, 5, 7] {
                let r = &data[((y * 8 + j).min(h - 1) * w + x * 8) * 2..];
                for q in r[..16.min(r.len())].chunks_exact(4) { s[0] += q[0] as u32 + q[2] as u32; s[1] += q[1] as u32 * 2; s[2] += q[3] as u32 * 2 }
            }
            let i = y * sw + x;
            for c in 0..3 { p[c][i] = s[c] as f32 / 32.0 * k }
            p[3][i] = k;
        }
    }
    rayon::scope(|s| for c in &mut p { s.spawn(move |_| for _ in 0..3 { slide(c, sw, sh, radius) }); });
    std::array::from_fn(|c| Plane { w: sw, h: sh, v: p[c].iter().zip(&p[3]).map(|(v, k)| (v / k + 0.5) as u8).collect() })
}

/// Moyenne glissante dans les deux sens.
fn slide(v: &mut [f32], w: usize, h: usize, r: usize) {
    let n = (2 * r + 1) as f32;
    let old = v.to_vec();
    for y in 0..h {
        let row = &old[y * w..][..w];
        let at = |x: isize| row[x.clamp(0, w as isize - 1) as usize];
        let mut s: f32 = (-(r as isize)..=r as isize).map(at).sum();
        for x in 0..w { v[y * w + x] = s / n; s += at((x + r + 1) as isize) - at(x as isize - r as isize) }
    }
    let old = v.to_vec();
    let line = |y: isize| &old[y.clamp(0, h as isize - 1) as usize * w..][..w];
    let mut s = vec![0f32; w];
    for y in -(r as isize)..=r as isize { for (s, a) in s.iter_mut().zip(line(y)) { *s += a } }
    for y in 0..h {
        for (o, s) in v[y * w..][..w].iter_mut().zip(&s) { *o = s / n }
        for ((s, a), b) in s.iter_mut().zip(line((y + r + 1) as isize)).zip(line(y as isize - r as isize)) { *s += a - b }
    }
}

/// L'image choisie, recadrée pour remplir la vidéo, en YUY2.
pub fn cover(p: &image::RgbImage, w: usize, h: usize) -> Vec<u8> {
    let k = (w as f32 / p.width() as f32).max(h as f32 / p.height() as f32);
    let (cw, ch) = (((w as f32 / k) as u32).clamp(1, p.width()), ((h as f32 / k) as u32).clamp(1, p.height()));
    let part = image::imageops::crop_imm(p, (p.width() - cw) / 2, (p.height() - ch) / 2, cw, ch).to_image();
    let r = image::imageops::resize(&part, w as u32, h as u32, image::imageops::FilterType::Triangle);
    r.as_raw().chunks_exact(6).flat_map(|p| {
        let f = |i: usize| p[i] as f32 / 255.0;
        let l = |i: usize| 0.2126 * f(i) + 0.7152 * f(i + 1) + 0.0722 * f(i + 2);
        let (a, b, m) = (l(0), l(3), (l(0) + l(3)) / 2.0);
        let (red, blue) = ((f(0) + f(3)) / 2.0, (f(2) + f(5)) / 2.0);
        [16.5 + 219.0 * a, 128.5 + 224.0 * (blue - m) / 1.8556, 16.5 + 219.0 * b, 128.5 + 224.0 * (red - m) / 1.5748].map(|v| v as u8)
    }).collect()
}

fn file() -> std::path::PathBuf { crate::hub::dir().join("fond.jpg") }

/// Relit l'image choisie lors d'un lancement précédent.
pub fn restore(hub: &Hub) {
    if let Ok(i) = image::open(file()) { *hub.picture.lock().unwrap() = Some(Arc::new(i.to_rgb8())) }
}

/// Fait choisir une image et la garde, à une taille raisonnable. `None` si la personne a renoncé.
pub fn choose(hub: &Hub) -> Option<Result<(), String>> {
    let path = rfd::FileDialog::new().set_title("Image d'arrière-plan").add_filter("Images", &["jpg", "jpeg", "png", "webp"]).pick_file()?;
    let read = || -> Result<(), String> {
        use image::ImageDecoder;
        let mut d = image::ImageReader::open(&path).and_then(|r| r.with_guessed_format()).map_err(|e| e.to_string())?.into_decoder().map_err(|e| e.to_string())?;
        let turn = d.orientation().unwrap_or(image::metadata::Orientation::NoTransforms);
        let mut i = image::DynamicImage::from_decoder(d).map_err(|e| e.to_string())?;
        i.apply_orientation(turn);
        if i.width() > 2560 || i.height() > 2560 { i = i.resize(2560, 2560, image::imageops::FilterType::Triangle) }
        let i = i.to_rgb8();
        i.save(file()).map_err(|e| e.to_string())?;
        *hub.picture.lock().unwrap() = Some(Arc::new(i));
        Ok(())
    };
    Some(read().map_err(|e| { eprintln!("{} : {e}", path.display()); "Cette image n'a pas pu être lue.".into() }))
}

#[cfg(test)]
pub fn load_now() { MODEL.get_or_init(|| load().ok()); }
#[cfg(test)]
pub fn infer(t: &[f32]) -> TractResult<Vec<f32>> {
    load_now();
    let r = MODEL.get().unwrap().as_ref().unwrap().run(tvec!(Tensor::from_shape(&[1, 3, MH, MW], t)?.into()))?;
    Ok(r[0].to_plain_array_view::<f32>()?.iter().copied().collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    const W: usize = 640;
    const H: usize = 360;
    /// Damier : le moindre flou se voit.
    fn damier() -> Vec<u8> {
        (0..W * H).flat_map(|i| [if (i % W / 4 + i / W / 4) % 2 == 0 { 40 } else { 200 }, 128]).collect()
    }
    fn relief(d: &[u8], x: usize) -> i32 {
        let r = &d[(H / 2 * W + x) * 2..][..64];
        r.iter().step_by(2).map(|v| *v as i32).max().unwrap() - r.iter().step_by(2).map(|v| *v as i32).min().unwrap()
    }
    #[test]
    fn modele_absent_tout_est_flou() {
        // Le cas du premier instant : pas de silhouette, mais jamais la pièce nette.
        let mask = Plane { w: 2, h: 2, v: vec![0; 4] };
        let b = blurred(&damier(), W, H, &mask, 5);
        let (lo, hi) = (b[0].v.iter().min().unwrap(), b[0].v.iter().max().unwrap());
        assert!(hi - lo < 8 && (110..130).contains(lo), "{lo} {hi}");
    }
    #[test]
    fn piece_vide_floutee() {
        let hub = Hub::for_test();
        hub.get().cfg.back = Back::Strong;
        let mut f = Fond::default();
        for wait in [false, true] {
            if wait { MODEL.get_or_init(|| load().ok()); assert!(!broken(), "le modèle se charge") }
            let mut d = damier();
            f.apply(&hub, &mut d, W, H);
            assert!(relief(&d, 20) < 30 && relief(&d, W - 60) < 30, "le décor est flou (modèle attendu : {wait})");
        }
    }
    #[test]
    fn silhouette_nette_et_fond_remplace() {
        let mut d = vec![100u8; 16];
        for (p, m) in d.chunks_exact_mut(2).zip([255u8, 255, 255, 128, 128, 0, 0, 0]) { p[0] = mix(p[0], 20, m) }
        assert_eq!((d[0], d[6], d[14]), (100, 60, 20));
        let red = image::RgbImage::from_pixel(50, 80, image::Rgb([255, 0, 0]));
        let c = cover(&red, 64, 36);
        assert_eq!(c.len(), 64 * 36 * 2);
        assert_eq!(c[..4], [63, 102, 63, 240]);
    }
}
