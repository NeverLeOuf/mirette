//! Le mouvement de la fenêtre : des ressorts que l'on peut interrompre à tout moment. Ils repartent de leur position et de leur vitesse, jamais de zéro.
use egui::{Context, Id};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

/// Durée d'un aller-retour sans frottement, en secondes, et amortissement (1 : aucun dépassement).
#[derive(Clone, Copy)]
pub struct Spring(pub f32, pub f32);
/// Grand mouvement : le panneau, le viseur qui se referme. Posé en 380 ms environ.
pub const LARGE: Spring = Spring(0.36, 1.0);
/// Sélecteur, page, repère. Posé en 260 ms environ.
pub const SLIDE: Spring = Spring(0.30, 0.86);
/// Survol et appui.
pub const TOUCH: f32 = 0.12;
/// Couleur, texte qui remplace un texte.
pub const FADE: f32 = 0.2;

static CALM: AtomicBool = AtomicBool::new(false);

/// Lit le choix du bureau, « réduire les animations ». Appelé à l'ouverture de la fenêtre, hors du fil d'affichage.
pub fn read_preference() {
    let kde = std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|d| d.contains("KDE"));
    CALM.store(if kde {
        let dir = std::env::var_os("XDG_CONFIG_HOME").map(Into::into).or_else(|| Some(std::path::PathBuf::from(std::env::var_os("HOME")?).join(".config")));
        dir.and_then(|d| std::fs::read_to_string(d.join("kdeglobals")).ok()).is_some_and(|t| kde_calm(&t))
    } else {
        std::process::Command::new("gsettings").args(["get", "org.gnome.desktop.interface", "enable-animations"]).output().is_ok_and(|o| o.stdout.starts_with(b"false"))
    }, Relaxed);
}
fn kde_calm(globals: &str) -> bool {
    globals.lines().skip_while(|l| l.trim() != "[KDE]").skip(1).take_while(|l| !l.starts_with('['))
        .any(|l| l.split_once('=').is_some_and(|(k, v)| k.trim() == "AnimationDurationFactor" && v.trim().parse() == Ok(0.0f32)))
}

/// Temps écoulé depuis l'image précédente. Borné : après un repos, le mouvement commence au début.
fn dt(ctx: &Context) -> f32 {
    #[cfg(feature = "essai")]
    if let Some(d) = *FIXED.lock().unwrap() { return d }
    ctx.input(|i| i.stable_dt).min(1.0 / 30.0)
}
/// Pas de temps imposé, pour photographier un mouvement figé.
#[cfg(feature = "essai")]
pub static FIXED: std::sync::Mutex<Option<f32>> = std::sync::Mutex::new(None);

/// Solution exacte du ressort : le résultat ne dépend pas de la cadence de l'écran.
fn step(x: f32, v: f32, to: f32, Spring(period, damp): Spring, t: f32) -> (f32, f32) {
    let (w, d) = (std::f32::consts::TAU / period, x - to);
    if damp >= 1.0 {
        let (b, e) = (v + w * d, (-w * t).exp());
        (to + (d + b * t) * e, (b - w * (d + b * t)) * e)
    } else {
        let (a, wd) = (damp * w, w * (1.0 - damp * damp).sqrt());
        let (b, e, (s, c)) = ((v + a * d) / wd, (-a * t).exp(), (wd * t).sin_cos());
        (to + (d * c + b * s) * e, ((b * wd - a * d) * c - (d * wd + a * b) * s) * e)
    }
}

/// La valeur du moment, en route vers `to`. La première fois, elle y est déjà.
pub fn spring(ctx: &Context, id: Id, to: f32, kind: Spring) -> f32 {
    let (x, v) = ctx.data(|d| d.get_temp(id)).unwrap_or((to, 0.0f32));
    if (x, v) == (to, 0.0) { return place(ctx, id, to) }
    if CALM.load(Relaxed) { return place(ctx, id, to) }
    let (x, v) = step(x, v, to, kind, dt(ctx));
    if (x - to).abs() < 0.001 && v.abs() < 0.02 { return place(ctx, id, to) }
    ctx.data_mut(|d| { d.insert_temp(id, (x, v)); });
    ctx.request_repaint();
    x
}
/// Pose la valeur sans mouvement : le doigt la tient.
pub fn place(ctx: &Context, id: Id, to: f32) -> f32 { ctx.data_mut(|d| { d.insert_temp(id, (to, 0.0f32)); }); to }

/// Fondu de 0 à 1. Gardé quand les animations sont réduites : rien ne s'y déplace.
pub fn fade(ctx: &Context, id: Id, on: bool, secs: f32) -> f32 {
    let to = on as u8 as f32;
    let k: f32 = ctx.data(|d| d.get_temp(id)).unwrap_or(to);
    let k = if k == to { k } else { ctx.request_repaint(); let s = dt(ctx) / secs; k + (to - k).clamp(-s, s) };
    ctx.data_mut(|d| { d.insert_temp(id, k); });
    k
}
/// Garde ce qui vient de disparaître le temps de l'effacer.
pub fn linger<T: Clone + Send + Sync + 'static>(ctx: &Context, id: Id, now: Option<T>) -> Option<(T, f32)> {
    let seen = ctx.data(|d| d.get_temp::<f32>(id)).is_some();
    if !seen { ctx.data_mut(|d| { d.insert_temp(id, 0.0f32); }) }
    let k = fade(ctx, id, now.is_some(), FADE);
    let last = id.with("dernier");
    if let Some(v) = now { ctx.data_mut(|d| { d.insert_temp(last, v.clone()); }); return Some((v, k)) }
    if k > 0.0 { ctx.data(|d| d.get_temp(last)).map(|v| (v, k)) } else { ctx.data_mut(|d| { d.remove::<T>(last); }); None }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn settle(s: Spring) -> f32 { (1..2000).rev().map(|i| i as f32 / 1000.0).find(|t| (step(0.0, 0.0, 1.0, s, *t).0 - 1.0).abs() > 0.01).unwrap() }
    #[test]
    fn ressorts() {
        let (large, slide) = (settle(LARGE), settle(SLIDE));
        assert!((0.35..0.48).contains(&large), "{large}");
        assert!((0.20..0.32).contains(&slide), "{slide}");
        for s in [LARGE, SLIDE] {
            // Même trajet à 60 ou à 240 images par seconde, et pas de dépassement visible.
            let run = |n: i32| (0..n).fold((0.0, 0.0), |(x, v), _| step(x, v, 1.0, s, 0.1 / n as f32));
            let (a, b) = (run(6), run(24));
            assert!((a.0 - b.0).abs() < 1e-3 && (a.1 - b.1).abs() < 0.02, "{a:?} {b:?}");
            assert!((1..500).all(|i| step(0.0, 0.0, 1.0, s, i as f32 / 1000.0).0 < 1.01));
            // Interrompu, il ralentit d'abord : ni saut de position, ni saut de vitesse.
            let (x, v) = step(a.0, a.1, 0.0, s, 0.001);
            assert!((x - a.0).abs() < 0.02 && v > a.1 * 0.8, "{x} {v}");
        }
    }
    #[test]
    fn animations_reduites() {
        assert!(kde_calm("[General]\nx=1\n[KDE]\nAnimationDurationFactor=0\n"));
        assert!(!kde_calm("[KDE]\nAnimationDurationFactor=1\n[Autre]\nAnimationDurationFactor=0\n") && !kde_calm(""));
    }
}
