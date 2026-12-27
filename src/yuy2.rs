//! Recadrage et mise à l'échelle YUY2 par le processeur, quand la carte graphique ne s'en charge pas.

use crate::hub::Look;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Crop {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}
impl Crop {
    pub fn full(w: u32, h: u32) -> Crop {
        Crop { x: 0, y: 0, w, h }
    }
    /// Zone de l'image `w`×`h` à garder. `fill` coupe ce qui dépasse du format `out`.
    pub fn new(w: u32, h: u32, out: (u32, u32), fill: bool, zoom: f32, pan: [f32; 2]) -> Crop {
        let (mut cw, mut ch) = (w as f32, h as f32);
        if fill {
            let ar = out.0 as f32 / out.1 as f32;
            if cw / ch > ar { cw = ch * ar } else { ch = cw / ar }
        }
        let z = zoom.max(1.0);
        let even = |v: f32, max: u32| ((v.round() as u32).clamp(2, max.max(2))) & !1;
        let (cw, ch) = (even(cw / z, w), even(ch / z, h));
        let at = |room: u32, p: f32| ((room as f32 * (p.clamp(-1.0, 1.0) + 1.0) / 2.0).round() as u32).min(room) & !1;
        Crop { x: at(w.saturating_sub(cw), pan[0]), y: at(h.saturating_sub(ch), pan[1]), w: cw, h: ch }
    }
}

/// Sens dans lequel tourner l'image du capteur pour la remettre droite.
#[derive(Clone, Copy, PartialEq, Default, Debug)]
pub enum Turn { #[default] None, Right, Half, Left }
impl Turn {
    /// L'image change-t-elle de format, de couchée à debout ?
    pub fn side(self) -> bool { matches!(self, Turn::Right | Turn::Left) }
    /// Taille une fois l'image droite.
    pub fn size(self, (w, h): (u32, u32)) -> (u32, u32) { if self.side() { (h, w) } else { (w, h) } }
    /// Ramène une zone de l'image droite dans l'image du capteur, de taille `w`×`h`.
    pub fn back(self, c: Crop, (w, h): (u32, u32)) -> Crop {
        let c = match self {
            Turn::None => c,
            Turn::Right => Crop { x: c.y, y: h - c.x - c.w, w: c.h, h: c.w },
            Turn::Half => Crop { x: w - c.x - c.w, y: h - c.y - c.h, ..c },
            Turn::Left => Crop { x: w - c.y - c.h, y: c.x, w: c.h, h: c.w },
        };
        Crop { x: c.x & !1, y: c.y & !1, ..c }
    }
}

/// Redresse une image, puis la retourne en miroir si besoin.
pub fn turn(src: &[u8], w: u32, h: u32, t: Turn, mirror: bool) -> (Vec<u8>, u32, u32) {
    let (dw, dh) = t.size((w, h));
    let dw = dw & !1;
    let (stride, line) = (w as usize * 2, dw as usize * 2);
    let mut out = vec![0u8; line * dh as usize];
    // Position dans le capteur du point (0, 0) de l'image droite, et pas pour avancer d'une colonne ou d'une ligne.
    let (w, h) = (w as isize, h as isize);
    let (mut x0, mut y0, mut dx, dy) = match t {
        Turn::None => (0, 0, (1, 0), (0, 1)),
        Turn::Right => (0, h - 1, (0, -1), (1, 0)),
        Turn::Half => (w - 1, h - 1, (-1, 0), (0, -1)),
        Turn::Left => (w - 1, 0, (0, 1), (-1, 0)),
    };
    if mirror { (x0, y0) = (x0 + dx.0 * (dw as isize - 1), y0 + dx.1 * (dw as isize - 1)); dx = (-dx.0, -dx.1) }
    // Par bandes de colonnes : une image tournée d'un quart se lit en travers de la mémoire.
    const BAND: usize = 32;
    for band in (0..dw as usize).step_by(BAND) {
        for (y, row) in out.chunks_exact_mut(line).enumerate() {
            let (mut x, mut yy) = (x0 + dx.0 * band as isize + dy.0 * y as isize, y0 + dx.1 * band as isize + dy.1 * y as isize);
            let end = (band + BAND).min(dw as usize) * 2;
            for q in row[band * 2..end].chunks_exact_mut(4) {
                let a = yy as usize * stride + x as usize * 2;
                let b = (yy + dx.1) as usize * stride + (x + dx.0) as usize * 2;
                let c = yy as usize * stride + (x as usize & !1) * 2;
                q.copy_from_slice(&[src[a], src[c + 1], src[b], src[c + 3]]);
                x += dx.0 * 2;
                yy += dx.1 * 2;
            }
        }
    }
    (out, dw, dh)
}

/// Place d'une image `w`×`h` au centre d'un cadre, proportions gardées : x, y, largeur, hauteur.
pub fn fit((w, h): (u32, u32), (dw, dh): (u32, u32)) -> (u32, u32, u32, u32) {
    let k = (dw as f32 / w as f32).min(dh as f32 / h as f32);
    let (tw, th) = ((((w as f32 * k).round() as u32).min(dw) & !1).max(2), ((h as f32 * k).round() as u32).clamp(1, dh));
    ((dw - tw) / 2 & !1, (dh - th) / 2, tw, th)
}

/// Réduit de moitié en moyennant : sans cela, une forte réduction fait scintiller les détails.
pub fn halve(src: &[u8], w: u32, h: u32) -> (Vec<u8>, u32, u32) {
    let (nw, nh, line) = ((w / 2) & !1, h / 2, w as usize * 2);
    let mut out = Vec::with_capacity((nw * nh * 2) as usize);
    for rows in src.chunks_exact(line * 2).take(nh as usize) {
        let (a, b) = rows.split_at(line);
        for (a, b) in a.chunks_exact(8).zip(b.chunks_exact(8)) {
            let m = |i: usize, j: usize| ((a[i] as u32 + a[j] as u32 + b[i] as u32 + b[j] as u32 + 2) / 4) as u8;
            out.extend([m(0, 2), m(1, 5), m(4, 6), m(3, 7)]);
        }
    }
    (out, nw, nh)
}

/// Bilinéaire sur la luminance, au plus proche sur la couleur. Garde les proportions, bandes noires autour.
pub fn scale(src: &[u8], sw: u32, sh: u32, c: Crop, mirror: bool, dst: &mut [u8], dw: u32, dh: u32) {
    for p in dst.chunks_exact_mut(4) { p.copy_from_slice(&[16, 128, 16, 128]) }
    let stride = sw as usize * 2;
    if c.w < 2 || c.h < 2 || c.x + c.w > sw || c.y + c.h > sh || src.len() < stride * sh as usize || dst.len() < (dw * dh * 2) as usize { return }
    let (ox, oy, tw, th) = fit((c.w, c.h), (dw, dh));
    let (ox, oy) = (ox as usize, oy as usize);
    // Même taille : rien à calculer.
    if !mirror && (tw, th) == (c.w, c.h) && c.x % 2 == 0 {
        for y in 0..th as usize {
            let from = &src[(c.y as usize + y) * stride + c.x as usize * 2..][..tw as usize * 2];
            dst[((y + oy) * dw as usize + ox) * 2..][..tw as usize * 2].copy_from_slice(from);
        }
        return
    }
    // Positions horizontales calculées une fois : (colonne, poids sur 256).
    let xs: Vec<(usize, u32)> = (0..tw).map(|x| {
        let x = if mirror { tw - 1 - x } else { x };
        let f = ((x as f32 + 0.5) * c.w as f32 / tw as f32 - 0.5).clamp(0.0, (c.w - 1) as f32);
        ((c.x + f as u32) as usize, (f.fract() * 256.0) as u32)
    }).collect();
    let last = (c.x + c.w - 1) as usize;
    for y in 0..th as usize {
        let f = ((y as f32 + 0.5) * c.h as f32 / th as f32 - 0.5).clamp(0.0, (c.h - 1) as f32);
        let (y0, wy) = (c.y as usize + f as usize, (f.fract() * 256.0) as u32);
        let y1 = (y0 + 1).min((c.y + c.h - 1) as usize);
        let (a, b) = (&src[y0 * stride..][..stride], &src[y1 * stride..][..stride]);
        let row = &mut dst[((y + oy) * dw as usize + ox) * 2..][..tw as usize * 2];
        let luma = |(x, wx): (usize, u32)| {
            let n = (x + 1).min(last);
            let l = |r: &[u8]| r[x * 2] as u32 * (256 - wx) + r[n * 2] as u32 * wx;
            ((l(a) * (256 - wy) + l(b) * wy) >> 16) as u8
        };
        for (q, x) in row.chunks_exact_mut(4).zip(xs.chunks_exact(2)) {
            let u = (x[0].0 & !1) * 2;
            q.copy_from_slice(&[luma(x[0]), a[u + 1], luma(x[1]), a[u + 3]]);
        }
    }
}

/// Lumière, contraste, couleurs et chaleur : une table par composante, rien si tout est à zéro.
/// `full` : l'image occupe 0 à 255 et doit être ramenée à l'échelle vidéo, sinon les noirs se bouchent et les blancs brûlent.
pub fn adjust(data: &mut [u8], k: Look, full: bool) {
    if k == Look::default() && !full { return }
    let (bottom, height, chroma) = if full { (0.0, 255.0, 224.0 / 255.0) } else { (16.0, 219.0, 1.0) };
    let one = |v: f32| v.clamp(-1.0, 1.0);
    let (gamma, slope) = ((-one(k.light) * 0.9).exp2(), 1.0 + one(k.contrast) * 0.6);
    let sat = 1.0 + one(k.sat) * if k.sat > 0.0 { 0.8 } else { 1.0 };
    let y: [u8; 256] = std::array::from_fn(|i| {
        let v = ((i as f32 - bottom) / height).clamp(0.0, 1.0).powf(gamma);
        (16.5 + 219.0 * ((v - 0.5) * slope + 0.5).clamp(0.0, 1.0)) as u8
    });
    let tint = |shift: f32| -> [u8; 256] { std::array::from_fn(|i| (128.5 + (i as f32 - 128.0) * chroma * sat + shift).clamp(16.0, 240.0) as u8) };
    let (u, v) = (tint(-14.0 * one(k.warm)), tint(11.0 * one(k.warm)));
    for p in data.chunks_exact_mut(4) {
        p.copy_from_slice(&[y[p[0] as usize], u[p[1] as usize], y[p[2] as usize], v[p[3] as usize]]);
    }
}

/// La carte graphique sort du NV12 (le pilote AMD refuse YUY2) ; les applications préfèrent YUY2.
pub fn from_nv12(luma: &[u8], ls: usize, chroma: &[u8], cs: usize, w: usize, h: usize, out: &mut Vec<u8>) {
    out.resize(w * h * 2, 0);
    for ((row, l), y) in out.chunks_exact_mut(w * 2).zip(luma.chunks(ls)).zip(0..) {
        let Some(c) = chroma.get(y / 2 * cs..) else { return };
        for ((o, l), c) in row.chunks_exact_mut(4).zip(l.chunks_exact(2)).zip(c.chunks_exact(2)) {
            o.copy_from_slice(&[l[0], c[0], l[1], c[1]]);
        }
    }
}

/// Même chose quand le décodeur sépare U et V. Ne sert que si la carte graphique lâche en route.
pub fn from_i420(luma: &[u8], ls: usize, u: &[u8], v: &[u8], cs: usize, w: usize, h: usize, out: &mut Vec<u8>) {
    out.resize(w * h * 2, 0);
    for ((row, l), y) in out.chunks_exact_mut(w * 2).zip(luma.chunks(ls)).zip(0..) {
        let (Some(u), Some(v)) = (u.get(y / 2 * cs..), v.get(y / 2 * cs..)) else { return };
        for (((o, l), u), v) in row.chunks_exact_mut(4).zip(l.chunks_exact(2)).zip(u).zip(v) { o.copy_from_slice(&[l[0], *u, l[1], *v]) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn portrait_rempli_au_centre() {
        let c = Crop::new(1080, 1920, (1920, 1080), true, 1.0, [0.0; 2]);
        assert_eq!((c.x, c.w), (0, 1080));
        assert_eq!(c.h, 608);
        assert_eq!(c.y, 656);
    }
    #[test]
    fn toujours_dans_limage() {
        for (w, h) in [(1920, 1080), (1080, 1920), (640, 480), (2, 2), (1279, 719)] {
            for z in [0.0, 1.0, 1.37, 5.0] {
                for p in [-9.0, -1.0, 0.3, 1.0] {
                    for fill in [true, false] {
                        let c = Crop::new(w, h, (1280, 720), fill, z, [p, p]);
                        assert!(c.x + c.w <= w && c.y + c.h <= h && c.w >= 2 && c.h >= 2, "{w}x{h} {c:?}");
                        assert_eq!((c.x | c.y | c.w | c.h) & 1, 0);
                    }
                }
            }
        }
    }
    #[test]
    fn echelle_identite_et_miroir() {
        let src: Vec<u8> = (0..8 * 2 * 2).map(|i| if i % 2 == 0 { 16 + i as u8 } else { 128 }).collect();
        let mut dst = vec![0; src.len()];
        scale(&src, 8, 2, Crop::full(8, 2), false, &mut dst, 8, 2);
        assert_eq!(src, dst);
        scale(&src, 8, 2, Crop::full(8, 2), true, &mut dst, 8, 2);
        assert_eq!((dst[0], dst[14]), (src[14], src[0]));
    }
    #[test]
    fn rendu() {
        let src = [16u8, 90, 126, 200, 235, 128, 60, 128];
        let run = |k: Look| { let mut d = src; adjust(&mut d, k, false); d };
        let mut f = [0u8, 0, 255, 255];
        adjust(&mut f, Look::default(), true);
        assert_eq!(f, [16, 16, 235, 240], "pleine échelle ramenée à l'échelle vidéo");
        assert_eq!(run(Look::default()), src);
        let g = run(Look { sat: -1.0, ..Default::default() });
        assert_eq!((g[1], g[3], g[0], g[4]), (128, 128, 16, 235), "noir et blanc");
        let l = run(Look { light: 0.5, ..Default::default() });
        assert!(l[2] > src[2] && l[0] == 16 && l[4] == 235, "éclaircit sans brûler");
        let w = run(Look { warm: 1.0, ..Default::default() });
        assert!(w[5] < 128 && w[7] > 128, "plus chaud : moins de bleu, plus de rouge");
    }
    #[test]
    fn redresse() {
        // Quatre coins reconnaissables, dans une image de 4×2 : a b / c d.
        let (a, b, c, d) = (10u8, 20, 30, 40);
        let src: Vec<u8> = [a, a, b, b, c, c, d, d].iter().flat_map(|l| [*l, 128]).collect();
        let coins = |t, m| { let (o, w, h) = turn(&src, 4, 2, t, m); let at = |x: u32, y: u32| o[((y * w + x) * 2) as usize]; ((w, h), [at(0, 0), at(w - 1, 0), at(0, h - 1), at(w - 1, h - 1)]) };
        assert_eq!(coins(Turn::None, false), ((4, 2), [a, b, c, d]));
        assert_eq!(coins(Turn::Right, false), ((2, 4), [c, a, d, b]));
        assert_eq!(coins(Turn::Half, false), ((4, 2), [d, c, b, a]));
        assert_eq!(coins(Turn::Left, false), ((2, 4), [b, d, a, c]));
        assert_eq!(coins(Turn::Right, true), ((2, 4), [a, c, b, d]));
        assert_eq!(coins(Turn::Half, true), ((4, 2), [c, d, a, b]));
    }
    #[test]
    fn zone_du_capteur() {
        let s = (1920, 1080);
        for t in [Turn::None, Turn::Right, Turn::Half, Turn::Left] {
            let (w, h) = t.size(s);
            // Le coin en haut à gauche de l'image droite.
            let c = t.back(Crop { x: 0, y: 0, w: w / 2, h: h / 4 }, s);
            let want = match t { Turn::None => (0, 0), Turn::Right => (0, 540), Turn::Half => (960, 810), Turn::Left => (1440, 0) };
            assert_eq!((c.x, c.y), want, "{t:?}");
            assert!(c.x + c.w <= s.0 && c.y + c.h <= s.1);
        }
    }
    #[test]
    fn bandes_noires() {
        let src = [235u8, 128].repeat(4 * 8);
        let mut dst = vec![0; 16 * 8 * 2];
        scale(&src, 4, 8, Crop::full(4, 8), false, &mut dst, 16, 8);
        assert_eq!((dst[0], dst[16], dst[30]), (16, 235, 16));
    }
}
