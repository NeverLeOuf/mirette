//! Cadence : le Wi-Fi livre les images par à-coups, le téléphone les a prises à intervalles réguliers.
//! Chaque image est retenue juste assez pour retrouver ce rythme, et pas du tout si le réseau est régulier.
use std::{collections::VecDeque, time::{Duration, Instant}};

/// Attente accordée à une image ordinaire. Au-delà, mieux vaut une petite saccade qu'un retard permanent.
const MAX: f64 = 0.008;
const WINDOW: Duration = Duration::from_secs(3);

#[derive(Default)]
pub struct Pace {
    /// Origine commune : heure d'arrivée et heure de prise de vue de la première image.
    base: Option<(Instant, f64)>,
    /// Retards récents par rapport à cette origine, en secondes.
    lags: VecDeque<(Instant, f64)>,
    last: Option<Instant>,
}

impl Pace {
    /// Quand montrer une image prise à `shot` (secondes, horloge du téléphone) et reçue à `now`.
    pub fn due(&mut self, shot: f64, now: Instant) -> Instant {
        let (t0, s0) = *self.base.get_or_insert((now, shot));
        let lag = now.saturating_duration_since(t0).as_secs_f64() - (shot - s0);
        // La caméra a été rouverte ou la liaison a calé : l'ancien rythme ne vaut plus rien.
        if self.lags.back().is_some_and(|(_, l)| (l - lag).abs() > 0.4) {
            *self = Self { last: self.last, ..Self::default() };
            return self.due(shot, now);
        }
        self.lags.push_back((now, lag));
        while self.lags.front().is_some_and(|(t, _)| now.saturating_duration_since(*t) > WINDOW) { self.lags.pop_front(); }
        let mut v: Vec<f64> = self.lags.iter().map(|l| l.1).collect();
        v.sort_by(f64::total_cmp);
        // Le retard que 95 images sur 100 ne dépassent pas, sans trop s'écarter du retard habituel.
        let at = |k: usize| v[(v.len() - 1) * k / 100];
        let goal = at(95).min(at(50) + MAX);
        let wait = Duration::from_secs_f64((goal - lag).clamp(0.0, MAX * 3.0));
        let at = (now + wait).max(self.last.unwrap_or(now).min(now + Duration::from_secs_f64(MAX)));
        self.last = Some(at);
        at
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    /// Écarts entre images montrées (le plus grand défaut, en ms) et attente moyenne ajoutée.
    fn essai(jitter: impl Fn(u32) -> f64, step: f64) -> (f64, f64) {
        let (mut p, t0) = (Pace::default(), Instant::now());
        let (mut old, mut worst, mut sum, mut free) = (None, 0f64, 0.0, t0);
        for i in 0..300u32 {
            let shot = i as f64 / 30.0;
            // Une image ne double jamais la précédente.
            let now = (t0 + Duration::from_secs_f64(shot * step + jitter(i))).max(free);
            free = now;
            let at = p.due(shot, now);
            assert!(at >= now);
            if i > 100 {
                sum += (at - now).as_secs_f64() * 1000.0;
                if let Some(o) = old { worst = worst.max(((at - o as Instant).as_secs_f64() * 1000.0 - 33.3).abs()) }
            }
            old = Some(at);
        }
        (worst, sum / 199.0)
    }
    #[test]
    fn reseau_regulier_sans_attente() {
        let (worst, wait) = essai(|_| 0.004, 1.0);
        assert!(worst < 0.5 && wait < 0.5, "{worst} {wait}");
    }
    #[test]
    fn a_coups_lisses() {
        // De 0 à 20 ms de retard d'une image à l'autre, comme un Wi-Fi ordinaire.
        let j = |i: u32| (i * 7919 % 21) as f64 / 1000.0;
        let (worst, wait) = essai(j, 1.0);
        assert!(worst < 4.0, "{worst}");
        assert!(wait < 9.0, "{wait}");
    }
    #[test]
    fn attente_bornee_et_horloges_differentes() {
        let (_, wait) = essai(|i| if i % 40 == 0 { 0.2 } else { 0.0 }, 1.0);
        assert!(wait < 9.0, "{wait}");
        // Les deux horloges ne battent pas exactement au même rythme.
        let (worst, wait) = essai(|_| 0.0, 1.0002);
        assert!(worst < 2.0 && wait < 2.0, "{worst} {wait}");
    }
}
