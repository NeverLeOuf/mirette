//! La fenêtre : l'image d'abord, les commandes dessous.
use crate::{cam_v4l, fond::{self, Back}, hub::{Framing, Hub, Look, Scene, State, Step, V4l}, net, screen::Screen};
use egui::{Align2, Color32, CursorIcon, FontData, FontDefinitions, FontFamily, FontId, Key, Pos2, Rect, Response, Sense, Shape, Stroke, StrokeKind, Ui, pos2, vec2};
use std::{sync::{Arc, Mutex}, time::{Duration, Instant}};

const FOND: Color32 = Color32::from_rgb(0x0e, 0x14, 0x16);
const PLAN: Color32 = Color32::from_rgb(0x1a, 0x23, 0x26);
const LEVE: Color32 = Color32::from_rgb(0x26, 0x32, 0x36);
const HAUT: Color32 = Color32::from_rgb(0x34, 0x43, 0x48);
const TEXTE: Color32 = Color32::from_rgb(0xea, 0xf0, 0xef);
const DOUX: Color32 = Color32::from_rgb(0xa3, 0xb1, 0xb1);
const VISEUR: Color32 = Color32::from_rgb(0xf5, 0xc5, 0x31);
const ENCRE: Color32 = Color32::from_rgb(0x1b, 0x16, 0x00);
const DIRECT: Color32 = Color32::from_rgb(0xff, 0x4a, 0x3d);

mod ic {
    pub const EYE: &str = "\u{e220}";
    pub const PALETTE: &str = "\u{e6c8}";
    pub const FRAME: &str = "\u{e626}";
    pub const GAUGE: &str = "\u{e628}";
    pub const GEAR: &str = "\u{e272}";
    pub const INFO: &str = "\u{e2ce}";
    pub const FLASH: &str = "\u{e246}";
    pub const FOLLOW: &str = "\u{e6fc}";
    pub const FLIP: &str = "\u{ed6a}";
    pub const PAUSE: &str = "\u{e39e}";
    pub const PLAY: &str = "\u{e3d0}";
    pub const SLIDERS: &str = "\u{e434}";
    pub const CHECK: &str = "\u{e182}";
    pub const COPY: &str = "\u{e1ca}";
    pub const BATTERY: &str = "\u{e0c0}";
    pub const CHARGING: &str = "\u{e0ba}";
}

fn body(s: f32) -> FontId { FontId::proportional(s) }
fn semi(s: f32) -> FontId { FontId::new(s, FontFamily::Name("semi".into())) }
fn display(s: f32) -> FontId { FontId::new(s, FontFamily::Name("display".into())) }
fn icon(s: f32) -> FontId { FontId::new(s, FontFamily::Name("icon".into())) }

fn fonts(ctx: &egui::Context) {
    static INTER: &[u8] = include_bytes!("../assets/InterVariable.ttf");
    static PH: &[u8] = include_bytes!("../assets/Phosphor.ttf");
    let mut d = FontDefinitions::empty();
    for (n, wght, opsz) in [("inter", 440.0, 14.0), ("inter-semi", 600.0, 16.0), ("inter-display", 660.0, 32.0)] {
        let mut f = FontData::from_static(INTER);
        f.tweak.coords = egui::epaint::text::VariationCoords::new([(b"wght", wght), (b"opsz", opsz)]);
        d.font_data.insert(n.into(), Arc::new(f));
    }
    d.font_data.insert("ph".into(), Arc::new(FontData::from_static(PH)));
    for (fam, first) in [(FontFamily::Proportional, "inter"), (FontFamily::Monospace, "inter"), (FontFamily::Name("semi".into()), "inter-semi"), (FontFamily::Name("display".into()), "inter-display"), (FontFamily::Name("icon".into()), "ph")] {
        d.families.insert(fam, vec![first.into(), "ph".into()]);
    }
    ctx.set_fonts(d);
}

#[derive(Clone, Copy, PartialEq)]
enum Tab { Image, Cadre, Qualite, Reglages }
const TABS: [(Tab, &str, &str); 4] = [(Tab::Image, ic::PALETTE, "Image"), (Tab::Cadre, ic::FRAME, "Cadre"), (Tab::Qualite, ic::GAUGE, "Qualité"), (Tab::Reglages, ic::GEAR, "Réglages")];

struct App {
    hub: Arc<Hub>,
    screen: Screen,
    /// Matrice du code et adresse qu'elle représente.
    qr: Option<(String, usize, Vec<bool>)>,
    net: (Instant, Vec<(String, std::net::Ipv4Addr)>),
    ip: usize,
    /// Pare-feu, revérifié en arrière-plan tant qu'aucun téléphone n'est là.
    fw: Arc<Mutex<Option<net::Wall>>>,
    fw_at: Option<Instant>,
    panel: bool,
    tab: Tab,
    /// Un curseur a bougé : à enregistrer quand on le lâche.
    dirty: bool,
    /// Tâche avec mot de passe en cours, et son dernier message.
    job: Arc<Mutex<(bool, String)>>,
    /// Choix d'une image d'arrière-plan en cours, et son dernier message.
    photo: Arc<Mutex<(bool, String)>>,
    copied: Option<Instant>,
    #[cfg(feature = "essai")]
    born: Instant,
}

pub fn run(hub: Arc<Hub>) -> Result<(), String> {
    let icon = egui::IconData { width: 64, height: 64, rgba: include_bytes!("../assets/icone-64.rgba").to_vec() };
    let opt = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_title("Mirette").with_app_id("mirette").with_icon(icon).with_inner_size([1240.0, 800.0]).with_min_inner_size([800.0, 600.0]),
        run_and_return: true,
        ..Default::default()
    };
    let h = hub.clone();
    let r = eframe::run_native("Mirette", opt, Box::new(move |cc| {
        fonts(&cc.egui_ctx);
        cc.egui_ctx.global_style_mut(|s| {
            s.visuals = egui::Visuals::dark();
            s.visuals.override_text_color = Some(TEXTE);
            s.interaction.selectable_labels = false;
        });
        *h.egui.lock().unwrap() = Some(cc.egui_ctx.clone());
        Ok(Box::new(App {
            hub: h, screen: Screen::default(), qr: None, net: (Instant::now(), net::addresses()), ip: 0, fw: Default::default(), fw_at: None, panel: true, tab: Tab::Image, dirty: false, job: Default::default(), photo: Default::default(), copied: None,
            #[cfg(feature = "essai")]
            born: Instant::now(),
        }))
    }));
    *hub.egui.lock().unwrap() = None;
    hub.update(|s| s.seen = None);
    r.map_err(|e| e.to_string())
}

/* Pièces communes --------------------------------------------------------- */

fn focus_ring(ui: &Ui, r: &Response, rect: Rect, radius: u8) {
    if r.has_focus() { ui.painter().rect_stroke(rect.expand(3.0), radius + 3, Stroke::new(2.0, VISEUR), StrokeKind::Outside); }
}

/// Bouton icône + mot, posé sur une barre. Jaune quand il est actif.
fn tool(ui: &mut Ui, rect: Rect, glyph: &str, label: &str, on: bool) -> bool {
    let r = ui.interact(rect, ui.scope_id().with(label), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
    r.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, on, label));
    let hov = ui.ctx().animate_bool_with_time(r.id, r.hovered(), 0.12);
    let lit = ui.ctx().animate_bool_with_time(r.id.with("on"), on, 0.16);
    ui.painter().rect_filled(rect, 14, PLAN.lerp_to_gamma(LEVE, hov).lerp_to_gamma(VISEUR, lit * 0.16));
    let fg = TEXTE.lerp_to_gamma(VISEUR, lit);
    ui.painter().text(rect.center_top() + vec2(0.0, rect.height() * 0.38), Align2::CENTER_CENTER, glyph, icon(24.0), fg);
    ui.painter().text(rect.center_bottom() - vec2(0.0, rect.height() * 0.23), Align2::CENTER_CENTER, label, body(13.0), fg);
    focus_ring(ui, &r, rect, 14);
    r.clicked()
}

fn button(ui: &mut Ui, rect: Rect, label: &str, main: bool) -> bool {
    let r = ui.interact(rect, ui.scope_id().with((label, "b")), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));
    let hov = ui.ctx().animate_bool_with_time(r.id, r.hovered(), 0.1);
    let bg = if main { VISEUR.lerp_to_gamma(Color32::WHITE, hov * 0.25) } else { LEVE.lerp_to_gamma(HAUT, hov) };
    ui.painter().rect_filled(rect, 12, bg);
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, label, semi(15.0), if main { ENCRE } else { TEXTE });
    focus_ring(ui, &r, rect, 12);
    r.clicked()
}

/// Case d'une scène : pleine si elle est enregistrée, cerclée si c'est la vue actuelle.
fn slot(ui: &mut Ui, rect: Rect, n: usize, full: bool, on: bool) -> Response {
    let r = ui.interact(rect, ui.scope_id().with(("scene", n)), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
    let label = if full { format!("Scène {n}") } else { format!("Enregistrer la scène {n}") };
    r.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, on, &label));
    let bg = if full || r.hovered() { LEVE } else { FOND };
    ui.painter().rect_filled(rect, 12, bg);
    if on { ui.painter().rect_stroke(rect, 12, Stroke::new(2.0, VISEUR), StrokeKind::Inside); }
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, if full { n.to_string() } else { "+".into() }, semi(16.0), if full { TEXTE } else { DOUX });
    focus_ring(ui, &r, rect, 12);
    r
}

/// Choix exclusif sur une ligne.
fn choice<T: PartialEq + Copy>(ui: &mut Ui, rect: Rect, val: T, opts: &[(T, &str)]) -> Option<T> {
    ui.painter().rect_filled(rect, 12, FOND);
    let w = (rect.width() - 6.0) / opts.len() as f32;
    let mut out = None;
    for (i, (v, label)) in opts.iter().enumerate() {
        let r = Rect::from_min_size(rect.min + vec2(3.0 + w * i as f32, 3.0), vec2(w, rect.height() - 6.0));
        let resp = ui.interact(r, ui.scope_id().with((label, "c", rect.min.y as i32)), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
        resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::RadioButton, true, *v == val, *label));
        if *v == val { ui.painter().rect_filled(r, 10, HAUT); } else if resp.hovered() { ui.painter().rect_filled(r, 10, PLAN); }
        ui.painter().text(r.center(), Align2::CENTER_CENTER, label, if *v == val { semi(14.5) } else { body(14.5) }, if *v == val { TEXTE } else { DOUX });
        focus_ring(ui, &resp, r, 10);
        if resp.clicked() && *v != val { out = Some(*v) }
    }
    out
}

fn slider(ui: &mut Ui, rect: Rect, name: &str, v: f32, [lo, hi]: [f32; 2]) -> Option<f32> {
    let r = ui.interact(rect, ui.scope_id().with((name, "s")), Sense::click_and_drag()).on_hover_cursor(CursorIcon::ResizeHorizontal);
    r.widget_info(|| egui::WidgetInfo::slider(true, v as f64, name));
    let line = Rect::from_center_size(rect.center(), vec2(rect.width() - 20.0, 5.0));
    let mut out = r.interact_pointer_pos().filter(|_| r.dragged() || r.clicked()).map(|p| egui::remap_clamp(p.x, line.x_range(), lo..=hi));
    if r.has_focus() {
        let d = ui.input(|i| i.num_presses(Key::ArrowRight) as f32 - i.num_presses(Key::ArrowLeft) as f32);
        if d != 0.0 { out = Some((v + d * (hi - lo) / 20.0).clamp(lo, hi)) }
    }
    let x = egui::remap_clamp(out.unwrap_or(v), lo..=hi, line.x_range());
    ui.painter().rect_filled(line, 3, HAUT);
    let zero = egui::remap_clamp(0.0f32.max(lo), lo..=hi, line.x_range());
    ui.painter().rect_filled(Rect::from_x_y_ranges(x.min(zero)..=x.max(zero), line.y_range()), 3, VISEUR);
    ui.painter().circle_filled(pos2(x, line.center().y), 9.0, TEXTE);
    focus_ring(ui, &r, rect, 10);
    out
}

/// Coins de viseur autour d'un rectangle.
fn corners(p: &egui::Painter, r: Rect, len: f32, s: Stroke) {
    for (c, dx, dy) in [(r.left_top(), 1.0, 1.0), (r.right_top(), -1.0, 1.0), (r.left_bottom(), 1.0, -1.0), (r.right_bottom(), -1.0, -1.0)] {
        let k = len * 0.35;
        let mut pts = vec![c + vec2(dx * len, 0.0)];
        pts.extend((0..=8).map(|i| { let a = i as f32 / 8.0 * std::f32::consts::FRAC_PI_2; c + vec2(dx * k * (1.0 - a.sin()), dy * k * (1.0 - a.cos())) }));
        pts.push(c + vec2(0.0, dy * len));
        p.add(Shape::line(pts, s));
    }
}

fn pill(p: &egui::Painter, at: Pos2, right: bool, dot: Option<Color32>, glyph: &str, text: &str) -> f32 {
    let g = p.layout_no_wrap(text.into(), semi(14.0), TEXTE);
    let pad = if dot.is_some() { 32.0 } else if !glyph.is_empty() { 38.0 } else { 14.0 };
    let w = g.size().x + pad + 14.0;
    let r = Rect::from_min_size(if right { at - vec2(w, 0.0) } else { at }, vec2(w, 34.0));
    p.rect_filled(r, 17, FOND.gamma_multiply(0.86));
    if let Some(c) = dot { p.circle_filled(r.left_center() + vec2(18.0, 0.0), 5.0, c); }
    p.text(r.left_center() + vec2(12.0, 0.0), Align2::LEFT_CENTER, glyph, icon(20.0), TEXTE);
    p.galley(pos2(r.left() + pad, r.center().y - g.size().y / 2.0), g, TEXTE);
    w
}

/// Courbe des soixante dernières secondes, de 0 à `top`.
fn curve(p: &egui::Painter, r: Rect, v: impl Iterator<Item = f32>, top: f32, c: Color32) {
    let pts: Vec<Pos2> = v.enumerate().map(|(i, y)| pos2(r.left() + i as f32 * r.width() / 59.0, r.bottom() - (y / top).clamp(0.0, 1.0) * r.height())).collect();
    if pts.len() > 1 { p.add(Shape::line(pts, Stroke::new(2.0, c))); }
}
/// La définition telle qu'on en parle : la plus petite dimension, « 4K » au-delà de 1080p.
fn grade((w, h): (u32, u32)) -> String { match w.min(h) { 0 => "…".into(), n if n > 2000 => "4K".into(), n => format!("{n}p") } }
fn french(v: f32) -> String { format!("{v:.1}").replace('.', ",") }

fn reset(s: &mut State) { (s.cfg.auto, s.cfg.zoom, s.cfg.pan) = (false, 1.0, [0.0; 2]) }
fn follow(hub: &Hub) { hub.update(|s| if s.cfg.auto { s.by_hand() } else { s.cfg.auto = true }); hub.save() }
/// La vue actuelle est-elle cette scène ? Une scène qui suit les visages n'a pas de cadre fixe à comparer.
fn same(s: &Scene, now: &Scene, cam: &str) -> bool {
    let n = Scene { cam: s.cam.clone(), ..now.clone() };
    (s.cam == now.cam || s.cam == cam) && if s.auto { n.auto && (s.look, s.mirror, s.framing, s.back, s.glow) == (n.look, n.mirror, n.framing, n.back, n.glow) } else { *s == n }
}

impl eframe::App for App {
    fn clear_color(&self, _: &egui::Visuals) -> [f32; 4] { FOND.to_normalized_gamma_f32() }
    fn on_exit(&mut self, gl: Option<&eframe::glow::Context>) { if let Some(gl) = gl { self.screen.free(gl) } }
    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        let first = self.hub.get().seen.replace(Instant::now()).is_none_or(|t| t.elapsed() > Duration::from_secs(2));
        if first { self.hub.sync(false) }
        ui.ctx().request_repaint_after(Duration::from_millis(900));
        if self.net.0.elapsed() > Duration::from_secs(3) { self.net = (Instant::now(), net::addresses()) }
        let area = ui.max_rect();
        ui.painter().rect_filled(area, 0, FOND);
        let on = self.hub.get().phone.is_some();
        if on { self.live(ui, area.shrink(18.0)) } else { self.pair(ui, area.shrink(18.0)) }
        self.keys(ui, on);
        #[cfg(feature = "essai")]
        self.capture(ui.ctx());
    }
}

impl App {
    #[cfg(feature = "essai")]
    fn capture(&mut self, ctx: &egui::Context) {
        let Ok(path) = std::env::var("MIRETTE_CAPTURE") else { return };
        if let Ok(n) = std::env::var("MIRETTE_REGLAGES") { match n.parse::<usize>().ok().and_then(|n| TABS.get(n)) { Some(t) => (self.panel, self.tab) = (true, t.0), None => self.panel = false } }
        ctx.request_repaint();
        let after = std::env::var("MIRETTE_APRES").ok().and_then(|s| s.parse().ok()).unwrap_or(2.0);
        if self.born.elapsed().as_secs_f32() > after {
            self.born += Duration::from_secs(9999);
            ctx.request_screenshot(move |image| {
                let raw: Vec<u8> = image.pixels().iter().flat_map(|p| [p.r(), p.g(), p.b()]).collect();
                std::fs::write(format!("{path}.{}x{}.rgb", image.resolution()[0], image.resolution()[1]), raw).unwrap();
                std::process::exit(0);
            });
        }
    }

    fn keys(&mut self, ui: &mut Ui, on: bool) {
        if !on || ui.ctx().memory(|m| m.focused().is_some()) { return }
        let hub = self.hub.clone();
        let hit = |k| ui.input(|i| i.modifiers.is_none() && i.key_pressed(k));
        if hit(Key::Space) { hub.update(|s| s.paused = !s.paused) }
        if hit(Key::M) { hub.update(|s| s.cfg.mirror = !s.cfg.mirror); hub.save() }
        if hit(Key::L) { hub.update(|s| s.lens.torch = !s.lens.torch) }
        if hit(Key::O) { self.next_cam() }
        if hit(Key::R) { self.panel = !self.panel }
        if hit(Key::Num0) { hub.update(reset); hub.save() }
        if hit(Key::B) { hub.update(|s| s.cfg.back = if s.cfg.back == Back::None { Back::Strong } else { Back::None }); hub.save() }
        if hit(Key::S) { follow(&hub) }
        for (i, k) in [Key::Num1, Key::Num2, Key::Num3].into_iter().enumerate() { if hit(k) { hub.recall(i) } }
        let z = ui.input(|i| (i.key_pressed(Key::Plus) || i.key_pressed(Key::Equals)) as i32 - i.key_pressed(Key::Minus) as i32);
        if z != 0 { hub.update(|s| { s.by_hand(); s.cfg.zoom = (s.cfg.zoom * 1.12f32.powi(z)).clamp(1.0, 5.0) }); hub.save() }
        let d = [(Key::ArrowLeft, -1.0, 0.0), (Key::ArrowRight, 1.0, 0.0), (Key::ArrowUp, 0.0, -1.0), (Key::ArrowDown, 0.0, 1.0)].iter().filter(|k| hit(k.0)).fold([0.0; 2], |a, k| [a[0] + k.1, a[1] + k.2]);
        if d != [0.0; 2] { hub.update(|s| { s.by_hand(); for i in 0..2 { s.cfg.pan[i] = (s.cfg.pan[i] + d[i] * 0.08).clamp(-1.0, 1.0) } }); hub.save() }
    }
    fn next_cam(&self) {
        let id = { let s = self.hub.get(); s.phone.as_ref().filter(|p| p.cams.len() > 1).map(|p| p.cams[(p.cams.iter().position(|c| c.id == p.cam).unwrap_or(0) + 1) % p.cams.len()].id.clone()) };
        if let Some(id) = id { self.hub.set_lens(&id) }
    }
    /// Ouvre le sélecteur d'images du bureau, sans bloquer la fenêtre.
    fn picture(&self) {
        if std::mem::replace(&mut *self.photo.lock().unwrap(), (true, String::new())).0 { return }
        let (job, hub) = (self.photo.clone(), self.hub.clone());
        std::thread::spawn(move || {
            let r = fond::choose(&hub);
            if let Some(Ok(())) = r { hub.update(|s| s.cfg.back = Back::Picture); hub.save() }
            *job.lock().unwrap() = (false, r.and_then(Result::err).unwrap_or_default());
            hub.repaint();
        });
    }
    fn root(&self, script: String, done: impl FnOnce(&Hub) + Send + 'static) {
        if std::mem::replace(&mut self.job.lock().unwrap().0, true) { return }
        let (job, hub) = (self.job.clone(), self.hub.clone());
        std::thread::spawn(move || {
            let r = net::as_root(&script);
            if r.is_ok() { done(&hub) }
            *job.lock().unwrap() = (false, r.err().unwrap_or_default());
            hub.repaint();
        });
    }

    /* Premier contact ------------------------------------------------------ */
    fn pair(&mut self, ui: &mut Ui, area: Rect) {
        let (port, token, err, paired, step, blocked, opened, name) = { let s = self.hub.get(); (s.port, s.cfg.token.clone(), s.error.clone(), s.cfg.paired, s.step(), s.blocked, s.cfg.firewall_done, s.cfg.host.clone()) };
        if self.fw_at.is_none_or(|t| t.elapsed() > Duration::from_secs(5)) {
            self.fw_at = Some(Instant::now());
            let (fw, hub) = (self.fw.clone(), self.hub.clone());
            std::thread::spawn(move || { let w = net::firewall(port); *fw.lock().unwrap() = w; hub.repaint() });
        }
        // Un téléphone qui a joint le PC prouve que le pare-feu est ouvert.
        let wall = self.fw.lock().unwrap().clone().filter(|w| blocked || (step.is_none() && (w.sure || !paired && !opened)));
        let nets = self.net.1.clone();
        self.ip = self.ip.min(nets.len().saturating_sub(1));
        let p = ui.painter().clone();
        let side = (area.width() * 0.42).min(area.height() - 60.0).min(400.0);
        let gap = (area.width() * 0.07).min(72.0);
        let col = (area.width() - side - gap - 40.0).min(430.0);
        let left = area.center().x - (side + gap + col) / 2.0;
        let q = Rect::from_min_size(pos2(left, area.center().y - side / 2.0), vec2(side, side));

        let Some((_, ip)) = nets.get(self.ip) else {
            p.text(area.center() - vec2(0.0, 16.0), Align2::CENTER_CENTER, "Ce PC n'est relié à aucun réseau", display(28.0), TEXTE);
            p.text(area.center() + vec2(0.0, 22.0), Align2::CENTER_CENTER, "Branche-le au même réseau que ton téléphone.", body(16.0), DOUX);
            return;
        };
        // Le code mène à l'adresse, toujours joignable ; la page d'accueil passe ensuite au nom, qui ne change pas.
        let url = format!("http://{ip}:{port}/#k={token}");
        let host = if name.is_empty() { format!("{ip}:{port}") } else { format!("{name}.local:{port}") };
        if self.qr.as_ref().is_none_or(|q| q.0 != url) {
            if let Ok(c) = qrcode::QrCode::with_error_correction_level(&url, qrcode::EcLevel::M) {
                self.qr = Some((url.clone(), c.width(), c.to_colors().iter().map(|c| *c == qrcode::Color::Dark).collect()));
            }
        }
        // Le code, encre sur papier : c'est lui que le téléphone doit voir en premier.
        let breathe = (ui.input(|i| i.time) * 1.6).sin() as f32 * 0.5 + 0.5;
        corners(&p, q.expand(6.0 + breathe * 5.0), 40.0, Stroke::new(4.0, VISEUR));
        ui.ctx().request_repaint_after(Duration::from_millis(33));
        p.rect_filled(q.shrink(10.0), 18, TEXTE);
        if let Some((_, n, m)) = &self.qr {
            let px = ui.ctx().pixels_per_point();
            let cell = ((q.width() - 20.0) * px / (*n as f32 + 6.0)).floor() / px;
            let o = q.center() - vec2(cell, cell) * *n as f32 / 2.0;
            let o = pos2((o.x * px).round() / px, (o.y * px).round() / px);
            for y in 0..*n { for x in 0..*n { if m[y * n + x] {
                p.rect_filled(Rect::from_min_size(o + vec2(x as f32, y as f32) * cell, vec2(cell, cell)), 0, FOND);
            } } }
        }

        let x = q.right() + gap;
        let para = |t: &str, f: FontId, c: Color32| p.layout(t.into(), f, c, col);
        let title = para(match step {
            Some(Step::Found) => "Téléphone trouvé",
            Some(Step::Page) => "Plus qu'un geste",
            Some(Step::Link) => "Connexion…",
            None if blocked => "La vidéo n'arrive pas",
            None if paired => "Rouvre Mirette sur ton téléphone",
            None => "Scanne avec ton téléphone",
        }, display(34.0), TEXTE);
        // Dès que le téléphone répond, on le suit étape par étape.
        let list = paired && step.is_none();
        let steps: [(&str, &str); 3] = if list {
            [("L'onglet est encore ouvert", "Il se reconnecte tout seul."), ("Il est fermé", "Scanne à nouveau : la caméra repart aussitôt."), ("Rien ne se passe", "Vérifie que le téléphone est sur le même Wi-Fi que ce PC.")]
        } else {
            [("Vise le code", "Avec l'appareil photo, sur le même Wi-Fi que ce PC."), ("Passe l'avertissement", "Il est normal, et le téléphone te montre où toucher. Une seule fois."), ("Ouvre la caméra", "« Mirette » apparaît ensuite dans tes applications.")]
        };
        let rows: Vec<_> = steps.iter().map(|(a, b)| (para(a, semi(16.5), TEXTE), p.layout(b.to_string(), body(15.0), DOUX, col - 40.0))).collect();
        let job = self.job.lock().unwrap().clone();
        let extra = if wall.is_some() { 118.0 } else { 0.0 } + if err.is_empty() { 0.0 } else { 40.0 } + if blocked && wall.is_none() { 62.0 } else { 0.0 };
        let at_step = match step { None => None, Some(Step::Found) => Some(1), Some(Step::Page) => Some(2), Some(Step::Link) => Some(3) };
        let h = title.size().y + 26.0 + rows.iter().map(|r| r.0.size().y + r.1.size().y + 20.0).sum::<f32>() + 44.0 + extra;
        let mut y = area.center().y - h / 2.0;
        let th = title.size().y;
        p.galley(pos2(x, y), title, TEXTE);
        y += th + 26.0;
        for (i, (a, b)) in rows.into_iter().enumerate() {
            let at = pos2(x + 9.0, y + a.size().y / 2.0);
            if list { p.circle_filled(at, 4.0, VISEUR); } else if at_step.is_some_and(|n| i < n) { p.text(at, Align2::CENTER_CENTER, ic::CHECK, icon(20.0), VISEUR); } else { p.text(at, Align2::CENTER_CENTER, (i + 1).to_string(), display(20.0), VISEUR); }
            let (ha, hb) = (a.size().y, b.size().y);
            let dim = if at_step.is_some_and(|n| i != n) { 0.45 } else { 1.0 };
            p.galley_with_override_text_color(pos2(x + 38.0, y), a, TEXTE.gamma_multiply(dim));
            p.galley_with_override_text_color(pos2(x + 38.0, y + ha + 3.0), b, DOUX.gamma_multiply(dim));
            y += ha + hb + 20.0;
        }
        if let Some(w) = wall {
            let r = Rect::from_min_size(pos2(x, y), vec2(col, 106.0));
            p.rect_filled(r, 16, PLAN);
            let msg = if job.1.is_empty() { format!("Le pare-feu ({}) {} le téléphone.", w.name, if w.sure { "bloque" } else { "bloque sans doute" }) } else { job.1.clone() };
            let g = p.layout(msg, body(14.5), TEXTE, col - 32.0);
            p.galley(r.min + vec2(16.0, 14.0), g, TEXTE);
            if button(ui, Rect::from_min_size(r.left_bottom() + vec2(16.0, -50.0), vec2(col - 32.0, 36.0)), if job.0 { "En attente du mot de passe…" } else { "Autoriser sur le réseau local" }, true) {
                self.root(w.open.join(" && "), |h| { h.update(|s| { s.cfg.firewall_done = true; s.blocked = false }); h.save() });
                self.fw_at = None;
            }
            y += 118.0;
        } else if blocked {
            p.galley(pos2(x, y), para("Le téléphone voit le PC, mais le réseau bloque l'image. Un Wi-Fi invité ou un VPN fait souvent cela.", body(14.5), TEXTE), TEXTE);
            y += 62.0;
        }
        if !err.is_empty() { p.text(pos2(x, y + 8.0), Align2::LEFT_TOP, &err, body(14.5), DIRECT); y += 40.0 }
        // Adresse à recopier, et choix du réseau s'il y en a plusieurs.
        let done = self.copied.is_some_and(|t| t.elapsed() < Duration::from_secs(2));
        let g = p.layout_no_wrap(if done { "Lien copié".into() } else { host }, body(15.0), DOUX);
        let r = Rect::from_min_size(pos2(x, y), vec2(g.size().x + 44.0, 36.0));
        let resp = ui.interact(r, ui.scope_id().with("copie"), Sense::click()).on_hover_cursor(CursorIcon::PointingHand).on_hover_text("Copier le lien complet");
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "Copier le lien"));
        if resp.hovered() { p.rect_filled(r, 10, PLAN); }
        p.text(r.left_center() + vec2(10.0, 0.0), Align2::LEFT_CENTER, if done { ic::CHECK } else { ic::COPY }, icon(18.0), DOUX);
        p.galley(pos2(r.left() + 36.0, r.center().y - g.size().y / 2.0), g, DOUX);
        focus_ring(ui, &resp, r, 10);
        if resp.clicked() { ui.ctx().copy_text(url); self.copied = Some(Instant::now()) }
        if nets.len() > 1 && button(ui, Rect::from_min_size(r.right_top() + vec2(8.0, 0.0), vec2(150.0, 36.0)), "Autre réseau", false) { self.ip = (self.ip + 1) % nets.len() }
    }

    /* En service ------------------------------------------------------------ */
    fn live(&mut self, ui: &mut Ui, area: Rect) {
        let hub = self.hub.clone();
        let mut main = area;
        if self.panel {
            let w = 324.0;
            self.settings(ui, Rect::from_min_max(pos2(area.right() - w, area.top()), area.max));
            main.max.x -= w + 16.0;
        }
        let (top, dock) = (46.0, 84.0);
        // Assez large, la bague de zoom tient dans la barre ; sinon elle passe au-dessus.
        let wide = main.width() > 1040.0;
        let ring = if wide { 0.0 } else { 66.0 };
        let room = Rect::from_min_max(main.min + vec2(0.0, top), main.max - vec2(0.0, dock + ring + 14.0));
        let k = (room.width() / 16.0).min(room.height() / 9.0);
        let v = Rect::from_center_size(room.center(), vec2(16.0, 9.0) * k);

        let p = ui.painter().clone();
        let frame = hub.latest();
        let (paused, info, apps, used, cfg, lens, view, mic, cropped, advice) = { let s = hub.get(); (s.paused, s.phone.clone().unwrap_or_default(), s.apps.clone(), s.in_use(), s.cfg.clone(), s.lens, if s.cfg.auto { s.view } else { (s.cfg.zoom, s.cfg.pan) }, s.mic_wanted(), s.cropped, s.advice()) };
        self.header(ui, Rect::from_min_size(main.min, vec2(main.width(), top - 12.0)), &info);

        // Image telle que les applications la reçoivent. Trop ancienne, elle se voile : ce n'est plus du direct.
        let stale = frame.as_ref().is_some_and(|f| f.at.elapsed() > Duration::from_millis(1500));
        let shown = frame.is_some() && !paused;
        if let Some(f) = frame.filter(|_| shown) { self.screen.paint(&p, v, f, 20.0) }
        if !shown || stale {
            p.rect_filled(v, 20, if shown { FOND.gamma_multiply(0.8) } else { PLAN });
            let (a, b) = if paused { ("En pause", "Les applications voient une image fixe. Le téléphone se repose.") } else if !info.error.is_empty() { (info.error.as_str(), "Regarde l'écran du téléphone.") } else if info.hidden { ("La page est en arrière-plan", "Rallume le téléphone et remets Mirette au premier plan : l'image revient seule.") } else if stale { ("L'image n'arrive plus", "Le téléphone est peut-être en veille ou trop loin du Wi-Fi.") } else { ("La caméra s'ouvre…", "") };
            if paused { p.text(v.center() - vec2(0.0, 62.0), Align2::CENTER_CENTER, ic::PAUSE, icon(44.0), VISEUR); }
            p.text(v.center() - vec2(0.0, 12.0), Align2::CENTER_CENTER, a, display(26.0), TEXTE);
            p.text(v.center() + vec2(0.0, 22.0), Align2::CENTER_CENTER, b, body(15.5), DOUX);
        }
        // Le voyant de tournage : un liseré rouge tant que quelqu'un voit l'image.
        let red = ui.ctx().animate_bool_with_time(ui.scope_id().with("direct"), used && !paused, 0.25);
        if red > 0.0 { p.rect_stroke(v, 20, Stroke::new(3.0, DIRECT.gamma_multiply(red)), StrokeKind::Outside); }

        // Glisser déplace le cadre, la molette zoome, double-clic remet à zéro.
        let r = ui.interact(v, ui.scope_id().with("vue"), Sense::click_and_drag());
        if view.0 > 1.0 || cfg.framing == Framing::Fill {
            if r.dragged() {
                let d = r.drag_delta() / v.size() * 2.0 / (view.0 - 1.0).max(0.6);
                let m = if cfg.mirror { -1.0 } else { 1.0 };
                hub.update(|s| { s.by_hand(); s.cfg.pan = [(s.cfg.pan[0] - d.x * m).clamp(-1.0, 1.0), (s.cfg.pan[1] - d.y).clamp(-1.0, 1.0)] });
            }
            if r.drag_stopped() { hub.save() }
        }
        if r.double_clicked() { hub.update(reset); hub.save() }
        if r.hovered() {
            let w = ui.input(|i| i.smooth_scroll_delta().y);
            if w != 0.0 { hub.update(|s| { s.by_hand(); s.cfg.zoom = (s.cfg.zoom * (w * 0.004).exp()).clamp(1.0, 5.0) }) }
        }
        // La règle des tiers, le temps de cadrer.
        let thirds = ui.ctx().animate_bool_with_time(ui.scope_id().with("tiers"), r.dragged() && shown, 0.15);
        if thirds > 0.0 {
            let s = Stroke::new(1.0, Color32::WHITE.gamma_multiply(0.4 * thirds));
            for t in [1.0 / 3.0, 2.0 / 3.0] {
                p.vline(v.left() + v.width() * t, v.y_range(), s);
                p.hline(v.x_range(), v.top() + v.height() * t, s);
            }
        }

        // Rouge seulement quand quelqu'un voit vraiment l'image.
        let who = match apps.as_slice() { [] => "une application".to_string(), [a] => a.clone(), [a, ..] => format!("{a} et {} de plus", apps.len() - 1) };
        let (dot, text) = if paused { (DOUX, "En pause".into()) } else if used { (DIRECT, format!("En direct dans {who}{}", if mic { ", micro ouvert" } else { "" })) } else if mic { (DIRECT, "Une application écoute le micro".into()) } else { (VISEUR, "Aperçu, personne ne te voit".into()) };
        pill(&p, v.min + vec2(14.0, 14.0), false, Some(dot), "", &text);

        // Les scènes enregistrées restent sous la main, dans l'image.
        let now = cfg.scene();
        let mut sx = v.left() + 14.0;
        for (i, s) in cfg.scenes.iter().enumerate() {
            let Some(s) = s else { continue };
            let r = Rect::from_min_size(pos2(sx, v.bottom() - 52.0), vec2(38.0, 38.0));
            if slot(ui, r, i + 1, true, same(s, &now, &info.cam)).on_hover_text(format!("Scène {}", i + 1)).clicked() { hub.recall(i) }
            sx += 44.0;
        }
        // Où se trouve le cadre dans ce que filme le téléphone.
        let mut free = v.right() - 14.0;
        if let Some((c, (w, h))) = cropped.filter(|(c, (w, h))| shown && !stale && (c.w * 100 < w * 97 || c.h * 100 < h * 97)) {
            let k = (112.0 / w as f32).min(84.0 / h as f32);
            let m = Rect::from_min_size(v.max - vec2(14.0, 14.0) - vec2(w as f32, h as f32) * k, vec2(w as f32, h as f32) * k);
            p.rect_filled(m, 6, FOND.gamma_multiply(0.7));
            p.rect_stroke(m, 6, Stroke::new(1.0, DOUX.gamma_multiply(0.7)), StrokeKind::Inside);
            let x = if cfg.mirror { w - c.x - c.w } else { c.x };
            p.rect_stroke(Rect::from_min_size(m.min + vec2(x as f32, c.y as f32) * k, vec2(c.w as f32, c.h as f32) * k), 4, Stroke::new(2.0, VISEUR), StrokeKind::Inside);
            free = m.left() - 12.0;
        }
        if let Some(t) = advice.filter(|_| shown && !stale) {
            let wrap = (free - sx - 60.0).max(120.0);
            let g = p.layout(t.into(), semi(14.0), TEXTE, wrap);
            let size = g.size() + vec2(58.0, 20.0);
            let r = Rect::from_min_size(pos2(((sx + free) / 2.0 - size.x / 2.0).max(sx), v.bottom() - 14.0 - size.y), size);
            p.rect_filled(r, 14, FOND.gamma_multiply(0.9));
            p.text(r.left_center() + vec2(14.0, 0.0), Align2::LEFT_CENTER, ic::INFO, icon(21.0), VISEUR);
            p.galley(pos2(r.left() + 44.0, r.center().y - g.size().y / 2.0), g, TEXTE);
        }

        // La barre : les objectifs à gauche, le zoom au milieu, les gestes à droite.
        let row = Rect::from_min_max(pos2(main.left(), main.bottom() - dock), main.max);
        p.rect_filled(row, 20, PLAN);
        let mut tools: Vec<(&str, &str, bool, u8)> = vec![(if paused { ic::PLAY } else { ic::PAUSE }, if paused { "Reprendre" } else { "Pause" }, paused, 0), (ic::FLIP, "Miroir", cfg.mirror, 1), (ic::FOLLOW, "Suivre", cfg.auto, 4)];
        if info.torch { tools.push((ic::FLASH, "Lampe", lens.torch, 2)) }
        tools.push((ic::SLIDERS, "Panneau", self.panel, 3));
        let bw = 78.0;
        let mut bx = row.right() - tools.len() as f32 * (bw + 4.0) - 4.0;
        let edge = bx - 12.0;
        for (g, l, on, id) in tools {
            if tool(ui, Rect::from_min_size(pos2(bx, row.top() + 8.0), vec2(bw, dock - 16.0)), g, l, on) {
                match id {
                    0 => hub.update(|s| s.paused = !s.paused),
                    1 => { hub.update(|s| s.cfg.mirror = !s.cfg.mirror); hub.save() }
                    4 => follow(&hub),
                    2 => hub.update(|s| s.lens.torch = !s.lens.torch),
                    _ => self.panel = !self.panel,
                }
            }
            bx += bw + 4.0;
        }
        let limit = if wide { row.left() + (edge - row.left()) * 0.55 } else { edge };
        let n = info.cams.len();
        let mut cx = row.left() + 14.0;
        let widths: Vec<_> = info.cams.iter().map(|c| p.layout_no_wrap(c.label.clone(), semi(14.5), TEXTE)).collect();
        // Tous les objectifs s'ils tiennent, sinon celui en cours et un bouton pour passer au suivant.
        let fits = cx + widths.iter().map(|g| g.size().x + 36.0).sum::<f32>() <= limit;
        for (c, g) in info.cams.iter().zip(widths) {
            let on = c.id == info.cam;
            if !fits && !on { continue }
            let room = (limit - cx - if fits { 0.0 } else { 108.0 }).max(60.0);
            let w = (g.size().x + 30.0).min(room);
            let r = Rect::from_min_size(pos2(cx, row.center().y - 20.0), vec2(w, 40.0));
            let resp = ui.interact(r, ui.scope_id().with(("cam", &c.id)), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
            resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::RadioButton, true, on, &c.label));
            p.rect_filled(r, 20, if on { PLAN.lerp_to_gamma(VISEUR, 0.16) } else if resp.hovered() { HAUT } else { LEVE });
            p.with_clip_rect(r.shrink2(vec2(10.0, 0.0))).galley(pos2(r.left() + 15.0, r.center().y - g.size().y / 2.0), g, if on { VISEUR } else { TEXTE });
            if on { p.rect_stroke(r, 20, Stroke::new(1.5, VISEUR), StrokeKind::Inside); }
            focus_ring(ui, &resp, r, 20);
            if resp.clicked() && !on { hub.set_lens(&c.id) }
            cx += w + 6.0;
        }
        if !fits && n > 1 && button(ui, Rect::from_min_size(pos2(cx + 2.0, row.center().y - 20.0), vec2(96.0, 40.0)), "Suivant", false) { self.next_cam() }
        if n == 0 { p.text(row.left_center() + vec2(18.0, 0.0), Align2::LEFT_CENTER, &info.name, semi(15.0), TEXTE); }

        let ring = if wide { Rect::from_min_max(pos2(limit + 8.0, row.top() + 8.0), pos2(edge - 4.0, row.bottom() - 6.0)) } else { Rect::from_min_max(pos2(main.left(), row.top() - 68.0), pos2(main.right(), row.top() - 6.0)) };
        self.ruler(ui, ring, view.0);
    }

    /// Le téléphone à gauche, la santé de la liaison à droite.
    fn header(&mut self, ui: &mut Ui, rect: Rect, info: &crate::hub::Info) {
        let p = ui.painter().clone();
        let (stats, delay, pulse, fps) = { let s = self.hub.get(); (s.stats, s.delay(), s.pulse.clone(), s.cfg.film().2 as f32) };
        let mid = rect.center().y;
        p.text(pos2(rect.left(), mid), Align2::LEFT_CENTER, ic::EYE, icon(28.0), VISEUR);
        let mut x = p.text(pos2(rect.left() + 38.0, mid), Align2::LEFT_CENTER, "Mirette", display(20.0), TEXTE).right() + 16.0;
        let low = info.battery.is_some_and(|b| b <= 0.15 && !info.charging);
        x = p.text(pos2(x, mid + 1.0), Align2::LEFT_CENTER, &info.name, body(15.0), DOUX).right() + 14.0;
        if let Some(b) = info.battery {
            let c = if low { VISEUR } else { DOUX };
            x = p.text(pos2(x, mid), Align2::LEFT_CENTER, if info.charging { ic::CHARGING } else { ic::BATTERY }, icon(21.0), c).right() + 5.0;
            p.text(pos2(x, mid + 1.0), Align2::LEFT_CENTER, format!("{:.0} %{}", b * 100.0, if low { ", branche-le" } else { "" }), body(15.0), c);
        }
        if stats.size.0 == 0 { return }
        let g = p.layout_no_wrap(format!("{}   {:.0} i/s   {delay:.0} ms", grade(stats.size), stats.fps), semi(14.0), TEXTE);
        let r = Rect::from_min_max(pos2(rect.right() - g.size().x - 112.0, rect.top()), rect.max);
        let resp = ui.interact(r, ui.scope_id().with("sante"), Sense::click()).on_hover_cursor(CursorIcon::PointingHand).on_hover_text("Voir la qualité de la liaison");
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "Voir la qualité de la liaison"));
        p.rect_filled(r, 17, if resp.hovered() { LEVE } else { PLAN });
        let steady = stats.fps > fps * 0.85;
        curve(&p, Rect::from_min_size(r.min + vec2(14.0, 9.0), vec2(70.0, rect.height() - 18.0)), pulse.iter().map(|v| v.0), fps * 1.15, if steady { DOUX } else { VISEUR });
        p.galley(pos2(r.left() + 96.0, r.center().y - g.size().y / 2.0), g, TEXTE);
        focus_ring(ui, &resp, r, 17);
        if resp.clicked() { (self.panel, self.tab) = (true, Tab::Qualite) }
    }

    /// La bague de zoom : une règle graduée qui glisse sous un repère fixe.
    fn ruler(&mut self, ui: &mut Ui, rect: Rect, zoom: f32) {
        let hub = self.hub.clone();
        let w = rect.width().min(460.0);
        let r = Rect::from_center_size(rect.center(), vec2(w, rect.height()));
        let resp = ui.interact(r, ui.scope_id().with("zoom"), Sense::click_and_drag()).on_hover_cursor(CursorIcon::ResizeHorizontal);
        resp.widget_info(|| egui::WidgetInfo::slider(true, zoom as f64, "Zoom"));
        const OCT: f32 = 190.0; // points par doublement
        let mut z = zoom;
        if resp.dragged() { z *= (-resp.drag_delta().x / OCT).exp2() }
        if resp.hovered() { z *= (ui.input(|i| i.smooth_scroll_delta().y) * 0.004).exp() }
        if resp.has_focus() { z *= 1.06f32.powi(ui.input(|i| i.num_presses(Key::ArrowRight) as i32 - i.num_presses(Key::ArrowLeft) as i32)) }
        z = z.clamp(1.0, 5.0);
        if z != zoom { hub.update(|s| { s.by_hand(); s.cfg.zoom = z }); }
        if resp.drag_stopped() || resp.lost_focus() { hub.save() }
        let shown = ui.ctx().animate_value_with_time(resp.id, z, if resp.dragged() { 0.0 } else { 0.09 });
        let p = ui.painter().with_clip_rect(r);
        let c = r.center();
        let base = r.bottom() - 10.0;
        for i in 0..=40 {
            let v = 1.0 + i as f32 * 0.1;
            let dx = (v / shown).log2() * OCT;
            if dx.abs() > w / 2.0 { continue }
            let fade = (1.0 - (dx.abs() / (w / 2.0)).powi(2)).max(0.0);
            let big = i % 10 == 0;
            p.line_segment([pos2(c.x + dx, base), pos2(c.x + dx, base - if big { 16.0 } else if i % 5 == 0 { 11.0 } else { 7.0 })], Stroke::new(if big { 2.0 } else { 1.3 }, DOUX.gamma_multiply(fade * if big { 1.0 } else { 0.6 })));
        }
        p.line_segment([pos2(c.x, base + 3.0), pos2(c.x, base - 21.0)], Stroke::new(3.0, VISEUR));
        p.text(pos2(c.x, r.top() + 1.0), Align2::CENTER_TOP, format!("{shown:.1}×").replace('.', ","), semi(16.0), if resp.hovered() || resp.dragged() { VISEUR } else { TEXTE });
        focus_ring(ui, &resp, r, 10);
    }

    fn settings(&mut self, ui: &mut Ui, rect: Rect) {
        let hub = self.hub.clone();
        let p = ui.painter().clone();
        p.rect_filled(rect, 20, PLAN);
        let (cfg, lens, info, v4l) = { let s = hub.get(); (s.cfg.clone(), s.lens, s.phone.clone().unwrap_or_default(), s.v4l.clone()) };
        let tw = (rect.width() - 16.0) / 4.0;
        for (i, (t, g, l)) in TABS.into_iter().enumerate() {
            if tool(ui, Rect::from_min_size(rect.min + vec2(8.0 + tw * i as f32, 8.0), vec2(tw, 62.0)), g, l, self.tab == t) { self.tab = t }
        }
        p.hline(rect.x_range(), rect.top() + 78.0, Stroke::new(1.0, LEVE));
        let inner = Rect::from_min_max(rect.min + vec2(18.0, 84.0), rect.max - vec2(18.0, 14.0));
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(inner));
        egui::ScrollArea::vertical().id_salt(self.tab as u8).auto_shrink(false).show(&mut child, |ui| {
            let w = ui.available_width();
            let title = |ui: &mut Ui, t: &str| { ui.add_space(12.0); ui.label(egui::RichText::new(t).font(semi(15.0))); ui.add_space(5.0); };
            let line = |ui: &mut Ui, h: f32| ui.allocate_exact_size(vec2(w, h), Sense::hover()).0;
            let note = |ui: &mut Ui, t: &str| { ui.add_space(5.0); ui.label(egui::RichText::new(t).font(body(14.0)).color(DOUX)); };
            match self.tab {
                Tab::Image => {
                    title(ui, "Arrière-plan");
                    let r = line(ui, 40.0);
                    let has = hub.picture.lock().unwrap().is_some();
                    let mut pick = false;
                    if let Some(v) = choice(ui, r, cfg.back, &[(Back::None, "Réel"), (Back::Soft, "Doux"), (Back::Strong, "Flou"), (Back::Picture, "Image")]) {
                        if v == Back::Picture && !has { pick = true } else { hub.update(|s| s.cfg.back = v); hub.save() }
                    }
                    let job = self.photo.lock().unwrap().clone();
                    if cfg.back == Back::Picture {
                        ui.add_space(6.0);
                        let r = line(ui, 40.0);
                        pick |= button(ui, r, "Changer d'image", false);
                    }
                    if pick { self.picture() }
                    if !job.1.is_empty() { note(ui, &job.1) }
                    if cfg.back != Back::None && fond::broken() { note(ui, "La silhouette n'a pas pu être calculée : toute l'image reste floue.") }
                    ui.add_space(6.0);
                    let r = line(ui, 30.0);
                    p.with_clip_rect(ui.clip_rect()).text(r.left_center(), Align2::LEFT_CENTER, "Lampe douce", body(14.0), DOUX);
                    if let Some(v) = slider(ui, r.with_min_x(r.left() + 96.0), "Lampe douce", cfg.glow, [0.0, 1.0]) {
                        hub.update(|s| s.cfg.glow = if v < 0.04 { 0.0 } else { v });
                        self.dirty = true;
                    }
                    note(ui, "Éclaire ton visage sans toucher au décor.");
                    title(ui, "Rendu");
                    const LOOKS: [(Look, &str); 4] = [(Look { light: 0.0, contrast: 0.0, sat: 0.0, warm: 0.0 }, "Naturel"), (Look { light: 0.1, contrast: 0.05, sat: 0.1, warm: 0.55 }, "Chaud"), (Look { light: 0.05, contrast: 0.3, sat: 0.4, warm: 0.0 }, "Vif"), (Look { light: 0.0, contrast: 0.2, sat: -1.0, warm: 0.0 }, "N & B")];
                    let r = line(ui, 40.0);
                    if let Some(v) = choice(ui, r, cfg.look, &LOOKS) { hub.update(|s| s.cfg.look = v); hub.save() }
                    ui.add_space(6.0);
                    for (name, get) in [("Éclairage", (|l| &mut l.light) as fn(&mut Look) -> &mut f32), ("Contraste", |l| &mut l.contrast), ("Couleurs", |l| &mut l.sat), ("Chaleur", |l| &mut l.warm)] {
                        let r = line(ui, 30.0);
                        p.with_clip_rect(ui.clip_rect()).text(r.left_center(), Align2::LEFT_CENTER, name, body(14.0), DOUX);
                        let mut l = cfg.look;
                        if let Some(v) = slider(ui, r.with_min_x(r.left() + 82.0), name, *get(&mut l), [-1.0, 1.0]) {
                            // Un cran au milieu, pour retrouver le neutre sans viser.
                            *get(&mut l) = if v.abs() < 0.06 { 0.0 } else { (v * 50.0).round() / 50.0 };
                            hub.update(|s| s.cfg.look = l);
                            self.dirty = true;
                        }
                    }
                    if self.dirty && !ui.input(|i| i.pointer.any_down()) { self.dirty = false; hub.save() }
                    if let Some([lo, hi, _]) = info.ev {
                        title(ui, "Luminosité");
                        let r = line(ui, 30.0);
                        if let Some(v) = slider(ui, r, "Luminosité", lens.ev, [lo, hi]) { hub.update(|s| s.lens.ev = (v * 10.0).round() / 10.0) }
                    }
                    if info.lock {
                        title(ui, "Netteté et lumière");
                        let r = line(ui, 40.0);
                        if let Some(v) = choice(ui, r, lens.lock, &[(false, "Automatiques"), (true, "Figées")]) { hub.update(|s| s.lens.lock = v) }
                    }
                }
                Tab::Cadre => {
                    title(ui, "Cadrage");
                    let r = line(ui, 40.0);
                    if let Some(v) = choice(ui, r, cfg.framing, &[(Framing::Fill, "Remplir"), (Framing::Fit, "Tout montrer")]) { hub.update(|s| s.cfg.framing = v); hub.save() }
                    title(ui, "Scènes");
                    let r = line(ui, 42.0);
                    let (sw, now) = ((w - 16.0) / 3.0, cfg.scene());
                    for (i, s) in cfg.scenes.iter().enumerate() {
                        let r = Rect::from_min_size(r.min + vec2((sw + 8.0) * i as f32, 0.0), vec2(sw, 42.0));
                        let resp = slot(ui, r, i + 1, s.is_some(), s.as_ref().is_some_and(|s| same(s, &now, &info.cam)));
                        if resp.clicked() { if s.is_some() { hub.recall(i) } else { hub.keep(i) } }
                        if resp.secondary_clicked() { hub.keep(i) }
                    }
                    note(ui, "« + » garde l'objectif, le cadre, le fond et le rendu. Clic droit pour remplacer une scène. Touches 1, 2 et 3.");
                    if let Some([lo, hi, _]) = info.zoom {
                        title(ui, "Zoom de l'objectif");
                        let r = line(ui, 30.0);
                        if let Some(v) = slider(ui, r, "Zoom de l'objectif", lens.zoom.unwrap_or(lo.max(1.0)), [lo, hi]) { hub.update(|s| s.lens.zoom = Some((v * 10.0).round() / 10.0)) }
                    }
                }
                Tab::Qualite => {
                    let (st, pulse, delay) = { let s = hub.get(); (s.stats, s.pulse.clone(), s.delay()) };
                    ui.add_space(12.0);
                    let cells = [(format!("{:.0}", st.fps), "images / seconde"), (format!("{delay:.0} ms"), "de retard"), (if st.size.0 > 0 { format!("{}×{}", st.size.0, st.size.1) } else { "…".into() }, "reçus"), (french(st.kbps / 1000.0), "Mbit/s")];
                    for pair in cells.chunks(2) {
                        let r = line(ui, 66.0);
                        for (i, (v, l)) in pair.iter().enumerate() {
                            let c = Rect::from_min_size(r.min + vec2((w / 2.0 + 4.0) * i as f32, 0.0), vec2(w / 2.0 - 4.0, 66.0));
                            let p = ui.painter();
                            p.rect_filled(c, 12, FOND);
                            p.text(c.min + vec2(14.0, 10.0), Align2::LEFT_TOP, v, display(20.0), TEXTE);
                            p.text(c.left_bottom() + vec2(14.0, -10.0), Align2::LEFT_BOTTOM, l, body(13.0), DOUX);
                        }
                        ui.add_space(2.0);
                    }
                    let r = line(ui, 74.0);
                    ui.painter().rect_filled(r, 12, FOND);
                    let (g, fps) = (r.shrink2(vec2(14.0, 14.0)), cfg.film().2 as f32);
                    curve(ui.painter(), g, pulse.iter().map(|v| v.0), fps * 1.15, VISEUR);
                    curve(ui.painter(), g, pulse.iter().map(|v| v.1), 150.0, DOUX);
                    note(ui, "La dernière minute. En jaune la fluidité, en gris le retard : deux lignes plates, tout va bien.");
                    if st.fps > 0.0 && !st.hw { note(ui, "L'image est décodée par le processeur, faute de carte graphique compatible.") }
                    title(ui, "Définition");
                    let r = line(ui, 40.0);
                    if let Some(v) = choice(ui, r, cfg.height, &[(720, "720p"), (1080, "1080p"), (2160, "4K")]) { hub.update(|s| s.cfg.height = v); hub.save() }
                    if cfg.height == 2160 { note(ui, "Filmé en 4K, envoyé en 1080p aux applications : le zoom et le suivi restent nets. Demande un bon Wi-Fi, et le téléphone chauffe davantage.") }
                    else {
                        title(ui, "Images par seconde");
                        let r = line(ui, 40.0);
                        if let Some(v) = choice(ui, r, cfg.fps, &[(30, "30"), (60, "60")]) { hub.update(|s| s.cfg.fps = v); hub.save() }
                        if cfg.fps == 60 { note(ui, "Plus fluide, mais le téléphone chauffe davantage.") }
                    }
                }
                Tab::Reglages => {
                    title(ui, "Micro du téléphone");
                    let r = line(ui, 40.0);
                    if let Some(v) = choice(ui, r, cfg.mic, &[(false, "Coupé"), (true, "Disponible")]) { hub.update(|s| s.cfg.mic = v); hub.save() }
                    if cfg.mic { note(ui, if info.mic_error.is_empty() { "Choisis le micro « Mirette » dans ton application. Il ne s'ouvre que si elle écoute." } else { &info.mic_error }) }
                    if cfg.mic {
                        ui.add_space(8.0);
                        let r = line(ui, 40.0);
                        if let Some(v) = choice(ui, r, cfg.quiet, &[(false, "Son naturel"), (true, "Sans bruit")]) { hub.update(|s| s.cfg.quiet = v); hub.save() }
                        if cfg.quiet { note(ui, "Retire clavier, ventilateur et souffle. À éviter pour la musique.") }
                    }
                    title(ui, "Discord, Zoom et Brave");
                    match v4l {
                        V4l::Ready(dev) => note(ui, &format!("Prêts : ils voient « Mirette » ({dev}).")),
                        V4l::Missing => {
                            note(ui, "Ils ne voient que les caméras classiques. Il leur faut le module v4l2loopback, installé une fois.");
                            ui.add_space(8.0);
                            let job = self.job.lock().unwrap().clone();
                            let r = line(ui, 40.0);
                            if button(ui, r, if job.0 { "Installation…" } else { "Installer" }, false) { self.root(cam_v4l::INSTALL.into(), |_| ()) }
                            if !job.1.is_empty() { note(ui, &job.1) }
                        }
                    }
                    title(ui, "Lancer à l'ouverture de session");
                    let auto = crate::autostart().is_file();
                    let r = line(ui, 40.0);
                    if let Some(v) = choice(ui, r, auto, &[(false, "Non"), (true, "Oui, en fond")]) { crate::set_autostart(v) }
                    title(ui, "Téléphone");
                    let r = line(ui, 40.0);
                    if button(ui, r, "Oublier ce téléphone", false) {
                        hub.update(|s| { s.cfg.token = crate::hub::random_token(); s.cfg.cam.clear(); s.cfg.paired = false });
                        hub.save();
                        std::thread::spawn(crate::rtc::stop);
                    }
                    note(ui, "Le code change : l'ancien lien ne marche plus.");
                }
            }
        });
    }
}
