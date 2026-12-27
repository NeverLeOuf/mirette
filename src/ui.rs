//! La fenêtre : l'image d'abord, les commandes dessous.
use crate::{cam_v4l, fond::{self, Back}, hub::{self, Framing, Hub, Info, LOOKS, Look, State, V4l}, net, screen::Screen, theme, yuy2};
use egui::{Align2, Color32, CursorIcon, FontData, FontDefinitions, FontFamily, FontId, Key, Pos2, Rect, Response, Sense, Shape, Stroke, StrokeKind, Ui, pos2, vec2};
use std::{sync::{Arc, Mutex}, time::{Duration, Instant}};


const fn c([r, g, b]: theme::Rgb) -> Color32 { Color32::from_rgb(r, g, b) }
const FOND: Color32 = c(theme::FOND);
const PLAN: Color32 = c(theme::PLAN);
const LEVE: Color32 = c(theme::LEVE);
const HAUT: Color32 = c(theme::HAUT);
const TEXTE: Color32 = c(theme::TEXTE);
const DOUX: Color32 = c(theme::DOUX);
const VISEUR: Color32 = c(theme::VISEUR);
const ENCRE: Color32 = c(theme::ENCRE);
const DIRECT: Color32 = c(theme::DIRECT);

mod ic {
    pub const TRASH: &str = "\u{e4a6}";
    pub const EYE: &str = "\u{e220}";
    pub const INFO: &str = "\u{e2ce}";
    pub const FLASH: &str = "\u{e246}";
    pub const FOLLOW: &str = "\u{e6fc}";
    pub const FLIP: &str = "\u{ed6a}";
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
enum Tab { Image, Liaison, Reglages }
const TABS: [(Tab, &str); 3] = [(Tab::Image, "Image"), (Tab::Liaison, "Liaison"), (Tab::Reglages, "Réglages")];

struct App {
    hub: Arc<Hub>,
    screen: Screen,
    /// Matrice du code et adresse qu'elle représente.
    qr: Option<(String, usize, Vec<bool>)>,
    net: (Instant, Vec<(String, std::net::Ipv4Addr)>),
    ip: usize,
    fw: Option<(&'static str, Vec<String>)>,
    panel: bool,
    tab: Tab,
    /// Dernière scène choisie ou gardée : c'est elle que l'on renomme ou remplace.
    scene: Option<usize>,
    /// Un curseur a bougé : à enregistrer quand on le lâche.
    dirty: bool,
    /// Tâche avec mot de passe en cours, et son dernier message.
    job: Arc<Mutex<(bool, String)>>,
    /// Choix d'une image d'arrière-plan en cours, et son dernier message.
    photo: Arc<Mutex<(bool, String)>>,
    copied: Option<Instant>,
    /// L'image du moment dans chaque rendu.
    looks: (Option<Instant>, Vec<egui::TextureHandle>),
    #[cfg(feature = "essai")]
    born: Instant,
}

pub fn run(hub: Arc<Hub>) -> Result<(), String> {
    let icon = egui::IconData { width: 64, height: 64, rgba: include_bytes!("../assets/icone-64.rgba").to_vec() };
    let (size, max) = { let s = hub.get(); (s.cfg.window, s.cfg.maximized) };
    let opt = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_title("Mirette").with_app_id("mirette").with_icon(icon).with_inner_size(size).with_maximized(max).with_min_inner_size([800.0, 600.0]),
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
        let fw = { let s = h.get(); (!s.cfg.paired && !s.cfg.firewall_done).then_some(s.cfg.port) }.and_then(net::firewall);
        let (panel, tab) = { let s = h.get(); (s.cfg.panel, TABS.get(s.cfg.tab as usize).map_or(Tab::Image, |t| t.0)) };
        Ok(Box::new(App {
            hub: h, screen: Screen::default(), qr: None, net: (Instant::now(), net::addresses()), ip: 0, fw, panel, tab, scene: None, dirty: false, job: Default::default(), photo: Default::default(), copied: None, looks: Default::default(),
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

/// Pastille ronde et son nom dessous. Pleine et jaune quand elle est active.
fn tool(ui: &mut Ui, rect: Rect, glyph: &str, label: &str, on: bool) -> bool {
    let r = ui.interact(rect, ui.scope_id().with(label), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
    r.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, on, label));
    let hov = ui.ctx().animate_bool_with_time(r.id, r.hovered(), 0.12);
    let lit = ui.ctx().animate_bool_with_time(r.id.with("on"), on, 0.16);
    let c = rect.center_top() + vec2(0.0, 25.0);
    ui.painter().circle_filled(c, 24.0, PLAN.lerp_to_gamma(LEVE, hov).lerp_to_gamma(VISEUR, lit));
    ui.painter().text(c, Align2::CENTER_CENTER, glyph, icon(23.0), TEXTE.lerp_to_gamma(ENCRE, lit));
    ui.painter().text(rect.center_bottom(), Align2::CENTER_BOTTOM, label, body(13.0), DOUX.lerp_to_gamma(TEXTE, hov.max(lit)));
    if r.has_focus() { ui.painter().circle_stroke(c, 28.0, Stroke::new(2.0, VISEUR)); }
    r.clicked()
}

/// Le grand bouton est aussi le voyant : jaune en aperçu, rouge quand on te voit, creux en pause.
fn shutter(ui: &mut Ui, c: Pos2, paused: bool, used: bool) -> bool {
    let r = ui.interact(Rect::from_center_size(c, vec2(76.0, 76.0)), ui.scope_id().with("pause"), Sense::click()).on_hover_cursor(CursorIcon::PointingHand).on_hover_text(if paused { "Reprendre (Espace)" } else { "Pause (Espace)" });
    r.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, paused, if paused { "Reprendre" } else { "Pause" }));
    let red = ui.ctx().animate_bool_with_time(r.id.with("vu"), used, 0.25);
    let off = ui.ctx().animate_bool_with_time(r.id.with("off"), paused, 0.2);
    let press = ui.ctx().animate_bool_with_time(r.id, r.is_pointer_button_down_on(), 0.08);
    let hov = ui.ctx().animate_bool_with_time(r.id.with("sur"), r.hovered(), 0.12);
    ui.painter().circle_stroke(c, 35.0, Stroke::new(3.5, if r.has_focus() { VISEUR } else { TEXTE }));
    let fill = VISEUR.lerp_to_gamma(DIRECT, red).lerp_to_gamma(LEVE, off).lerp_to_gamma(Color32::WHITE, hov * 0.12);
    ui.painter().circle_filled(c, 29.0 - press * 2.5, fill);
    let ink = ENCRE.lerp_to_gamma(TEXTE, off);
    if paused { ui.painter().add(Shape::convex_polygon(vec![c + vec2(-7.0, -11.0), c + vec2(12.0, 0.0), c + vec2(-7.0, 11.0)], ink, Stroke::new(2.0, ink))); }
    else { for x in [-7.0, 7.0] { ui.painter().rect_filled(Rect::from_center_size(c + vec2(x, 0.0), vec2(6.0, 23.0)), 3, ink); } }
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

/// Case d'une scène : son nom si elle est enregistrée, cerclée si c'est la vue actuelle.
fn slot(ui: &mut Ui, rect: Rect, n: usize, name: Option<&str>, on: bool) -> Response {
    let r = ui.interact(rect, ui.scope_id().with(("scene", n)), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
    let label = name.map_or(format!("Enregistrer la scène {}", n + 1), String::from);
    r.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, on, &label));
    ui.painter().rect_filled(rect, 12, if name.is_some() || r.hovered() { LEVE } else { FOND });
    if on { ui.painter().rect_stroke(rect, 12, Stroke::new(2.0, VISEUR), StrokeKind::Inside); }
    let mut job = egui::text::LayoutJob::simple_singleline(name.unwrap_or("+").into(), semi(if name.is_some() { 14.0 } else { 16.0 }), if name.is_some() { TEXTE } else { DOUX });
    job.wrap = egui::text::TextWrapping::truncate_at_width(rect.width() - 16.0);
    let g = ui.painter().layout_job(job);
    ui.painter().galley(rect.center() - g.size() / 2.0, g, TEXTE);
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

/// Une ligne et son interrupteur.
fn toggle(ui: &mut Ui, rect: Rect, label: &str, on: bool) -> bool {
    let r = ui.interact(rect, ui.scope_id().with((label, "t")), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
    r.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, true, on, label));
    let k = ui.ctx().animate_bool_with_time(r.id, on, 0.14);
    let hov = ui.ctx().animate_bool_with_time(r.id.with("sur"), r.hovered(), 0.12);
    let p = ui.painter();
    p.text(rect.left_center(), Align2::LEFT_CENTER, label, semi(15.0), TEXTE);
    let s = Rect::from_min_size(pos2(rect.right() - 46.0, rect.center().y - 13.0), vec2(46.0, 26.0));
    p.rect_filled(s, 13, HAUT.lerp_to_gamma(DOUX, hov * 0.25).lerp_to_gamma(VISEUR, k));
    p.circle_filled(pos2(egui::lerp(s.left() + 13.0..=s.right() - 13.0, k), s.center().y), 10.0, TEXTE.lerp_to_gamma(ENCRE, k));
    focus_ring(ui, &r, s, 13);
    r.clicked()
}

/// Réglage continu : le nom et la valeur sont dans la barre, le repère jaune dit où l'on est. Double-clic : retour au repos.
fn bar(ui: &mut Ui, rect: Rect, name: &str, value: &str, v: f32, [lo, hi]: [f32; 2], rest: f32) -> Option<f32> {
    let r = ui.interact(rect, ui.scope_id().with((name, "s")), Sense::click_and_drag()).on_hover_cursor(CursorIcon::ResizeHorizontal);
    r.widget_info(|| egui::WidgetInfo::slider(true, v as f64, name));
    let line = rect.shrink2(vec2(5.0, 0.0));
    let mut out = r.interact_pointer_pos().filter(|_| r.dragged() || r.clicked()).map(|p| egui::remap_clamp(p.x, line.x_range(), lo..=hi));
    // Un cran au repos, pour le retrouver sans viser.
    if let Some(n) = out.filter(|n| (n - rest).abs() < (hi - lo) * 0.025) { let _ = n; out = Some(rest) }
    if r.double_clicked() { out = Some(rest) }
    if r.has_focus() {
        let d = ui.input(|i| i.num_presses(Key::ArrowRight) as f32 - i.num_presses(Key::ArrowLeft) as f32);
        if d != 0.0 { out = Some((v + d * (hi - lo) / 20.0).clamp(lo, hi)) }
    }
    let hov = ui.ctx().animate_bool_with_time(r.id, r.hovered() || r.dragged(), 0.12);
    let at = |v: f32| egui::remap_clamp(v, lo..=hi, line.x_range());
    let (x, zero, moved) = (at(out.unwrap_or(v)), at(rest), (out.unwrap_or(v) - rest).abs() > (hi - lo) * 0.004);
    let p = ui.painter();
    p.rect_filled(rect, 10, FOND);
    if moved { p.rect_filled(Rect::from_x_y_ranges(x.min(zero)..=x.max(zero), rect.y_range()), if rest <= lo { 10 } else { 2 }, LEVE); }
    if rest > lo { p.vline(zero, rect.bottom() - 6.0..=rect.bottom(), Stroke::new(1.5, HAUT)); }
    p.text(rect.left_center() + vec2(13.0, 0.0), Align2::LEFT_CENTER, name, body(14.5), TEXTE);
    p.text(rect.right_center() - vec2(13.0, 0.0), Align2::RIGHT_CENTER, value, semi(14.0), if moved { VISEUR } else { DOUX });
    p.rect_filled(Rect::from_center_size(pos2(x, rect.center().y), vec2(3.0, rect.height() - 12.0 + hov * 6.0)), 2, if moved || hov > 0.5 { VISEUR } else { DOUX });
    focus_ring(ui, &r, rect, 10);
    out
}

/// Petite pastille de texte ; rend sa largeur et le clic.
fn chip(ui: &mut Ui, at: Pos2, label: &str, key: &str, on: bool) -> (f32, bool) {
    let g = ui.painter().layout_no_wrap(label.into(), semi(14.0), Color32::PLACEHOLDER);
    let rect = Rect::from_min_size(at, vec2((g.size().x + 24.0).max(36.0), 34.0));
    let r = ui.interact(rect, ui.scope_id().with((key, "chip")), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
    r.widget_info(|| egui::WidgetInfo::selected(egui::Role::RadioButton, true, on, label));
    ui.painter().rect_filled(rect, 17, if on { HAUT } else if r.hovered() { LEVE } else { FOND });
    ui.painter().galley(rect.center() - g.size() / 2.0, g, if on { VISEUR } else { TEXTE });
    focus_ring(ui, &r, rect, 17);
    (rect.width(), r.clicked())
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

/// Courbe des soixante dernières secondes, de 0 à `top`.
fn curve(p: &egui::Painter, r: Rect, v: impl Iterator<Item = f32>, top: f32, c: Color32) {
    let pts: Vec<Pos2> = v.enumerate().map(|(i, y)| pos2(r.left() + i as f32 * r.width() / 59.0, r.bottom() - (y / top).clamp(0.0, 1.0) * r.height())).collect();
    if pts.len() > 1 { p.add(Shape::line(pts, Stroke::new(2.0, c))); }
}
/// La définition telle qu'on en parle : la plus petite dimension, « 4K » au-delà de 1080p.
fn grade((w, h): (u32, u32)) -> String { match w.min(h) { 0 => "…".into(), n if n > 2000 => "4K".into(), n => format!("{n}p") } }
fn french(v: f32) -> String { format!("{v:.1}").replace('.', ",") }

fn signed(v: f32) -> String { match (v * 100.0).round() as i32 { 0 => "0".into(), n if n > 0 => format!("+{n}"), n => format!("−{}", -n) } }
/// Une vignette YUY2 en couleurs affichables, BT.709, échelle vidéo.
fn picture(d: &[u8], (w, h): (usize, usize)) -> egui::ColorImage {
    let px = d.chunks_exact(4).flat_map(|p| [p[0], p[2]].map(|y| {
        let (y, u, v) = ((y as f32 - 16.0) * 1.16438, p[1] as f32 - 128.0, p[3] as f32 - 128.0);
        Color32::from_rgb((y + 1.79274 * v) as u8, (y - 0.21325 * u - 0.53291 * v) as u8, (y + 2.1124 * u) as u8)
    })).collect();
    egui::ColorImage::new([w, h], px)
}
fn follow(hub: &Hub) { hub.update(|s| if s.cfg.auto { s.by_hand() } else { s.cfg.auto = true }); hub.save() }
impl eframe::App for App {
    fn clear_color(&self, _: &egui::Visuals) -> [f32; 4] { FOND.to_normalized_gamma_f32() }
    fn on_exit(&mut self, gl: Option<&eframe::glow::Context>) {
        self.hub.save(); if let Some(gl) = gl { self.screen.free(gl) } }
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
        // Retenu en mémoire seulement ; l'enregistrement se fait à la fermeture.
        let (rect, max) = ui.input(|i| (i.viewport().inner_rect, i.viewport().maximized.unwrap_or(false) || i.viewport().fullscreen.unwrap_or(false)));
        let size = rect.map_or(area.size(), |r| r.size());
        { let mut s = self.hub.get(); s.cfg.maximized = max; if !max && size.x >= 400.0 { s.cfg.window = size.into() } s.cfg.panel = self.panel; s.cfg.tab = TABS.iter().position(|t| t.0 == self.tab).unwrap_or(0) as u8 }
        #[cfg(feature = "essai")]
        self.capture(ui.ctx());
    }
}

impl App {
    #[cfg(feature = "essai")]
    fn capture(&mut self, ctx: &egui::Context) {
        let Ok(path) = std::env::var("MIRETTE_CAPTURE") else { return };
        if let Ok(n) = std::env::var("MIRETTE_REGLAGES") { match n.parse::<usize>().ok().and_then(|n| TABS.get(n)) { Some(t) => (self.panel, self.tab) = (true, t.0), None => self.panel = false } }
        // Fait comme si une application regardait.
        if let Ok(app) = std::env::var("MIRETTE_DIRECT") { let mut s = self.hub.get(); s.pw_live = true; s.apps = vec![app] }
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
        if hit(Key::Num0) { hub.update(State::reset); hub.save() }
        if hit(Key::B) { hub.update(|s| s.cfg.back = if s.cfg.back == Back::None { Back::Strong } else { Back::None }); hub.save() }
        if hit(Key::S) { follow(&hub) }
        for (i, k) in [Key::Num1, Key::Num2, Key::Num3].into_iter().enumerate() { if hit(k) { hub.recall(i); self.scene = Some(i) } }
        let z = ui.input(|i| (i.key_pressed(Key::Plus) || i.key_pressed(Key::Equals)) as i32 - i.key_pressed(Key::Minus) as i32);
        if z != 0 { hub.update(|s| { let v = s.scale() * 1.12f32.powi(z); s.set_scale(v) }); hub.save() }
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
        let (port, token, err, paired) = { let s = self.hub.get(); (s.cfg.port, s.cfg.token.clone(), s.error.clone(), s.cfg.paired) };
        if self.hub.get().cfg.firewall_done { self.fw = None }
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
        let host = format!("https://{ip}:{port}");
        let url = format!("{host}/#k={token}");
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
        let title = para(if paired { "Rouvre Mirette sur ton téléphone" } else { "Scanne avec ton téléphone" }, display(34.0), TEXTE);
        let steps: [(&str, &str); 3] = if paired {
            [("L'onglet est encore ouvert", "Il se reconnecte tout seul."), ("Il est fermé", "Scanne à nouveau : le code n'a pas changé."), ("Rien ne se passe", "Vérifie que le téléphone est sur le même Wi-Fi que ce PC.")]
        } else {
            [("Vise le code", "Avec l'appareil photo, sur le même Wi-Fi que ce PC."), ("Passe l'avertissement", "Il est normal : la page vient de ton PC, pas d'internet. « Paramètres avancés », puis continuer."), ("Ouvre la caméra", "« Mirette » apparaît alors dans tes applications.")]
        };
        let rows: Vec<_> = steps.iter().map(|(a, b)| (para(a, semi(16.5), TEXTE), p.layout(b.to_string(), body(15.0), DOUX, col - 40.0))).collect();
        let job = self.job.lock().unwrap().clone();
        let extra = if self.fw.is_some() { 118.0 } else { 0.0 } + if err.is_empty() { 0.0 } else { 40.0 };
        let h = title.size().y + 26.0 + rows.iter().map(|r| r.0.size().y + r.1.size().y + 20.0).sum::<f32>() + 44.0 + extra;
        let mut y = area.center().y - h / 2.0;
        let th = title.size().y;
        p.galley(pos2(x, y), title, TEXTE);
        y += th + 26.0;
        for (i, (a, b)) in rows.into_iter().enumerate() {
            let at = pos2(x + 9.0, y + a.size().y / 2.0);
            if paired { p.circle_filled(at, 4.0, VISEUR); } else { p.text(at, Align2::CENTER_CENTER, (i + 1).to_string(), display(20.0), VISEUR); }
            let (ha, hb) = (a.size().y, b.size().y);
            p.galley(pos2(x + 38.0, y), a, TEXTE);
            p.galley(pos2(x + 38.0, y + ha + 3.0), b, DOUX);
            y += ha + hb + 20.0;
        }
        if let Some((name, cmds)) = self.fw.clone() {
            let r = Rect::from_min_size(pos2(x, y), vec2(col, 106.0));
            p.rect_filled(r, 16, PLAN);
            let msg = if job.1.is_empty() { format!("Le pare-feu ({name}) bloque sans doute le téléphone.") } else { job.1.clone() };
            let g = p.layout(msg, body(14.5), TEXTE, col - 32.0);
            p.galley(r.min + vec2(16.0, 14.0), g, TEXTE);
            if button(ui, Rect::from_min_size(r.left_bottom() + vec2(16.0, -50.0), vec2(col - 32.0, 36.0)), if job.0 { "En attente du mot de passe…" } else { "Autoriser sur le réseau local" }, true) {
                self.root(cmds.join(" && "), |h| { h.update(|s| s.cfg.firewall_done = true); h.save() });
            }
            y += 118.0;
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
            let w = 312.0;
            self.settings(ui, Rect::from_min_max(pos2(area.right() - w, area.top()), area.max));
            main.max.x -= w + 18.0;
        }
        // À l'étroit, la bague de zoom passe au-dessus des boutons.
        let wide = main.width() > 660.0;
        let (top, dock, gap) = (54.0, if wide { 82.0 } else { 162.0 }, 16.0);
        let room = Rect::from_min_max(main.min + vec2(0.0, top), main.max);
        let k = (room.width() / 16.0).min((room.height() - dock - gap) / 9.0);
        let size = vec2(16.0, 9.0) * k;
        // L'image et ses commandes forment un bloc : la place qui reste va autour, jamais entre les deux.
        let v = Rect::from_min_size(pos2(room.center().x - size.x / 2.0, room.top() + (room.height() - size.y - gap - dock) / 2.0), size);

        let p = ui.painter().clone();
        let frame = hub.latest();
        let (paused, info, apps, used, cfg, lens, view, mic, cropped, advice, now) = { let s = hub.get(); (s.paused, s.phone.clone().unwrap_or_default(), s.apps.clone(), s.in_use(), s.cfg.clone(), s.lens, if s.cfg.auto { s.view } else { (s.cfg.zoom, s.cfg.pan) }, s.mic_wanted(), s.cropped, s.advice(), s.current()) };

        // Rouge seulement quand quelqu'un voit vraiment l'image.
        let who = match apps.as_slice() { [] => "une application".to_string(), [a] => a.clone(), [a, ..] => format!("{a} et {} de plus", apps.len() - 1) };
        let (dot, text) = if paused { (DOUX, "En pause".into()) } else if used { (DIRECT, format!("En direct dans {who}{}", if mic { ", micro ouvert" } else { "" })) } else if mic { (DIRECT, "Une application écoute le micro".into()) } else { (VISEUR, "Aperçu, personne ne te voit".into()) };
        self.header(ui, Rect::from_min_size(main.min, vec2(main.width(), 38.0)), v, &info, dot, &text);

        // Image telle que les applications la reçoivent. Trop ancienne, elle se voile : ce n'est plus du direct.
        let stale = frame.as_ref().is_some_and(|f| f.at.elapsed() > Duration::from_millis(1500));
        let shown = frame.is_some() && !paused;
        if let Some(f) = frame.filter(|_| shown) { self.screen.paint(&p, v, f, 18.0) }
        if !shown || stale {
            p.rect_filled(v, 18, if shown { FOND.gamma_multiply(0.8) } else { PLAN });
            let (a, b) = if paused { ("En pause", "Les applications voient une image fixe. Le téléphone se repose.") } else if !info.error.is_empty() { (info.error.as_str(), "Regarde l'écran du téléphone.") } else if info.hidden { ("La page est en arrière-plan", "Rallume le téléphone et remets Mirette au premier plan : l'image revient seule.") } else if stale { ("L'image n'arrive plus", "Le téléphone est peut-être en veille ou trop loin du Wi-Fi.") } else { ("La caméra s'ouvre…", "") };
            let line = |t: &str, f: FontId, c: Color32| { let mut j = egui::text::LayoutJob::simple(t.into(), f, c, v.width() - 48.0); j.halign = egui::Align::Center; p.layout_job(j) };
            let (a, b) = (line(a, display(26.0), TEXTE), line(b, body(15.5), DOUX));
            let y = v.center().y - (a.size().y + 8.0 + b.size().y) / 2.0;
            let ha = a.size().y;
            p.galley(pos2(v.center().x, y), a, TEXTE);
            p.galley(pos2(v.center().x, y + ha + 8.0), b, DOUX);
        }
        // Le voyant de tournage : un liseré rouge tant que quelqu'un voit l'image.
        let red = ui.ctx().animate_bool_with_time(ui.scope_id().with("direct"), used && !paused, 0.25);
        if red > 0.0 { p.rect_stroke(v, 18, Stroke::new(3.0, DIRECT.gamma_multiply(red)), StrokeKind::Outside); }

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
        if r.double_clicked() { hub.update(State::reset); hub.save() }
        if r.hovered() {
            let w = ui.input(|i| i.smooth_scroll_delta().y);
            if w != 0.0 { hub.update(|s| { let z = s.scale() * (w * 0.004).exp(); s.set_scale(z) }) }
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

        // Panneau fermé, les scènes enregistrées restent sous la main, dans l'image.
        let mut sx = v.left() + 14.0;
        for i in (0..3).filter(|i| !self.panel && cfg.scenes[*i].is_some()) {
            let name = cfg.scenes[i].as_ref().unwrap().title(i);
            let w = (p.layout_no_wrap(name.clone(), semi(14.0), TEXTE).size().x + 28.0).clamp(44.0, 130.0);
            if slot(ui, Rect::from_min_size(pos2(sx, v.bottom() - 52.0), vec2(w, 38.0)), i, Some(&name), now == Some(i)).clicked() { hub.recall(i); self.scene = Some(i) }
            sx += w + 6.0;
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
            let g = p.layout(t.into(), semi(14.0), TEXTE, (free - sx - 60.0).max(120.0));
            let size = g.size() + vec2(58.0, 20.0);
            let r = Rect::from_min_size(pos2(((sx + free) / 2.0 - size.x / 2.0).max(sx), v.bottom() - 14.0 - size.y), size);
            p.rect_filled(r, 14, FOND.gamma_multiply(0.9));
            p.text(r.left_center() + vec2(14.0, 0.0), Align2::LEFT_CENTER, ic::INFO, icon(21.0), VISEUR);
            p.galley(pos2(r.left() + 44.0, r.center().y - g.size().y / 2.0), g, TEXTE);
        }

        // Les commandes : le zoom à gauche, le grand bouton au milieu de l'image, les gestes à droite.
        let row = Rect::from_min_max(pos2(v.left().min(main.left() + 4.0).max(main.left()), v.bottom() + gap), pos2(main.right(), v.bottom() + gap + dock));
        let mid = pos2(v.center().x, row.bottom() - 41.0);
        if shutter(ui, mid, paused, used) { hub.update(|s| s.paused = !s.paused) }
        let mut tools: Vec<(&str, &str, bool, u8)> = vec![(ic::FLIP, "Miroir", cfg.mirror, 1), (ic::FOLLOW, "Suivre", cfg.auto, 4)];
        if info.torch { tools.push((ic::FLASH, "Lampe", lens.torch, 2)) }
        tools.push((ic::SLIDERS, "Panneau", self.panel, 3));
        let n = tools.len();
        for (i, (g, l, on, id)) in tools.into_iter().enumerate() {
            let bw = 68.0;
            let x = if wide { v.right().max(mid.x + 60.0 + n as f32 * bw) - (n - i) as f32 * bw } else if i < 2 { mid.x - 52.0 - (2 - i) as f32 * bw } else { mid.x + 52.0 + (i - 2) as f32 * bw };
            if tool(ui, Rect::from_min_size(pos2(x, row.bottom() - 76.0), vec2(bw, 71.0)), g, l, on) {
                match id {
                    1 => { hub.update(|s| s.cfg.mirror = !s.cfg.mirror); hub.save() }
                    4 => follow(&hub),
                    2 => hub.update(|s| s.lens.torch = !s.lens.torch),
                    _ => self.panel = !self.panel,
                }
            }
        }
        let ring = if wide { Rect::from_min_max(pos2(v.left(), row.top()), pos2(mid.x - 56.0, row.bottom())) } else { Rect::from_min_size(row.min, vec2(row.width(), 78.0)) };
        self.ruler(ui, ring.with_max_x(ring.right().min(ring.left() + 460.0)));
    }

    /// Le téléphone à gauche, qui nous voit au milieu, la santé de la liaison à droite.
    fn header(&mut self, ui: &mut Ui, rect: Rect, image: Rect, info: &Info, dot: Color32, state: &str) {
        let p = ui.painter().clone();
        let (stats, delay, fps, live) = { let s = self.hub.get(); (s.stats, s.delay(), s.cfg.film().2 as f32, s.live_wanted()) };
        let mid = rect.center().y;
        p.text(pos2(rect.left(), mid), Align2::LEFT_CENTER, ic::EYE, icon(28.0), VISEUR);
        let low = info.battery.is_some_and(|b| b <= 0.15 && !info.charging);
        let mut x = p.text(pos2(rect.left() + 38.0, mid), Align2::LEFT_CENTER, &info.name, semi(16.0), TEXTE).right() + 12.0;
        if let Some(b) = info.battery {
            let c = if low { VISEUR } else { DOUX };
            x = p.text(pos2(x, mid), Align2::LEFT_CENTER, if info.charging { ic::CHARGING } else { ic::BATTERY }, icon(21.0), c).right() + 5.0;
            x = p.text(pos2(x, mid), Align2::LEFT_CENTER, format!("{:.0} %{}", b * 100.0, if low { ", branche-le" } else { "" }), body(14.5), c).right();
        }
        let mut right = rect.right();
        if stats.size.0 > 0 && live {
            let steady = stats.fps > fps * 0.85;
            let g = p.layout_no_wrap(format!("{}    {:.0} i/s    {delay:.0} ms", grade(stats.size), stats.fps), semi(14.0), Color32::PLACEHOLDER);
            let r = Rect::from_min_max(pos2(right - g.size().x - 32.0, rect.top()), rect.max);
            let resp = ui.interact(r, ui.scope_id().with("sante"), Sense::click()).on_hover_cursor(CursorIcon::PointingHand).on_hover_text("Voir la qualité de la liaison");
            resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "Voir la qualité de la liaison"));
            p.rect_filled(r, 19, if resp.hovered() { LEVE } else { PLAN });
            p.galley(r.center() - g.size() / 2.0, g, if steady { TEXTE } else { VISEUR });
            focus_ring(ui, &resp, r, 19);
            if resp.clicked() { (self.panel, self.tab) = (true, Tab::Liaison) }
            right = r.left();
        }
        // Le voyant se tient au-dessus de l'image ; s'il n'y a pas la place, il se pose dedans.
        let live = dot == DIRECT;
        let g = p.layout_no_wrap(state.into(), semi(14.5), if live { ENCRE } else { TEXTE });
        let w = g.size().x + 50.0;
        let c = image.center().x;
        let above = c - w / 2.0 > x + 16.0 && c + w / 2.0 < right - 16.0;
        let r = if above { Rect::from_center_size(pos2(c, mid), vec2(w, 38.0)) } else { Rect::from_min_size(image.min + vec2(14.0, 14.0), vec2(w, 38.0)) };
        // Dessiné après l'image quand il est dedans.
        let top = if above { p } else { ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Middle, egui::Id::unique("voyant"))) };
        top.rect_filled(r, 19, if live { DIRECT } else if above { PLAN } else { FOND.gamma_multiply(0.88) });
        top.circle_filled(r.left_center() + vec2(20.0, 0.0), 5.0, if live { ENCRE } else { dot });
        top.galley(pos2(r.left() + 34.0, r.center().y - g.size().y / 2.0), g, TEXTE);
    }

    /// Le zoom : les grossissements francs de l'objectif, puis une bague graduée qui glisse sous un repère fixe.
    fn ruler(&mut self, ui: &mut Ui, r: Rect) {
        let hub = self.hub.clone();
        let (zoom, [lo, hi], optics) = { let s = hub.get(); (s.scale(), s.range(), s.optics()) };
        let marks: Vec<f32> = optics.map(|[a, b]| (a < 0.95).then_some(a).into_iter().chain([1.0, 2.0, 3.0]).filter(|m| *m <= b).collect()).unwrap_or_default();
        let c = r.center();
        if !marks.is_empty() {
            let here = marks.iter().rposition(|m| *m <= zoom + 0.005).unwrap_or(0);
            let text = |i: usize| if i == here { format!("{}×", french(zoom)) } else { french(marks[i]).trim_end_matches(",0").to_string() };
            let mut x = c.x - marks.len() as f32 * 26.0;
            for (i, m) in marks.iter().enumerate() {
                let q = Rect::from_min_size(pos2(x, r.top()), vec2(52.0, 34.0));
                let resp = ui.interact(q, ui.scope_id().with(("optique", i)), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
                resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::RadioButton, true, i == here, format!("Objectif {}×", french(*m))));
                ui.painter().rect_filled(q.shrink2(vec2(3.0, 1.0)), 16, if i == here { LEVE } else if resp.hovered() { PLAN } else { FOND });
                ui.painter().text(q.center(), Align2::CENTER_CENTER, text(i), semi(14.5), if i == here { VISEUR } else { TEXTE });
                focus_ring(ui, &resp, q, 16);
                if resp.clicked() { hub.update(|s| s.set_optic(*m)); hub.save() }
                x += 52.0;
            }
        } else { ui.painter().text(pos2(c.x, r.top() + 17.0), Align2::CENTER_CENTER, format!("{}×", french(zoom)), semi(18.0), if zoom != 1.0 { VISEUR } else { TEXTE }); }

        let r = Rect::from_min_max(pos2(r.left(), r.top() + 38.0), r.max);
        let resp = ui.interact(r, ui.scope_id().with("zoom"), Sense::click_and_drag()).on_hover_cursor(CursorIcon::ResizeHorizontal);
        resp.widget_info(|| egui::WidgetInfo::slider(true, zoom as f64, "Zoom"));
        const OCT: f32 = 150.0; // points par doublement
        let mut z = zoom;
        // La valeur affichée est arrondie : le geste part de la sienne, sinon les petits pas se perdent.
        let raw = resp.id.with("brut");
        if resp.dragged() { z = ui.data(|d| d.get_temp(raw)).unwrap_or(z) * (-resp.drag_delta().x / OCT).exp2() }
        if resp.hovered() { z *= (ui.input(|i| i.smooth_scroll_delta().y) * 0.004).exp() }
        if resp.has_focus() { z *= 1.06f32.powi(ui.input(|i| i.num_presses(Key::ArrowRight) as i32 - i.num_presses(Key::ArrowLeft) as i32)) }
        if resp.double_clicked() { z = 1.0 }
        z = z.clamp(lo, hi);
        if resp.dragged() { ui.data_mut(|d| { d.insert_temp(raw, z); }) } else { ui.data_mut(|d| { d.remove::<f32>(raw); }) }
        if z != zoom { hub.update(|s| s.set_scale(z)) }
        if resp.drag_stopped() || resp.lost_focus() { hub.save() }
        let shown = ui.ctx().animate_value_with_time(resp.id, z, if resp.dragged() { 0.0 } else { 0.09 });
        let p = ui.painter().with_clip_rect(r);
        let (base, half) = (r.bottom() - 6.0, r.width() / 2.0);
        for i in (lo * 10.0).ceil() as i32..=(hi * 10.0) as i32 {
            let dx = (i as f32 / 10.0 / shown).log2() * OCT;
            if dx.abs() > half || (i > 50 && i % 5 != 0) { continue }
            let fade = 1.0 - (dx.abs() / half).powi(2);
            let big = i % 10 == 0;
            p.line_segment([pos2(c.x + dx, base), pos2(c.x + dx, base - if big { 18.0 } else if i % 5 == 0 { 13.0 } else { 9.0 })], Stroke::new(if big { 2.0 } else { 1.3 }, DOUX.gamma_multiply(fade * if big { 1.0 } else { 0.55 })));
        }
        p.line_segment([pos2(c.x, base + 2.0), pos2(c.x, base - 28.0)], Stroke::new(3.0, if resp.hovered() || resp.dragged() { Color32::WHITE.lerp_to_gamma(VISEUR, 0.7) } else { VISEUR }));
        focus_ring(ui, &resp, r.shrink(3.0), 10);
    }

    /// Les six rendus, montrés sur l'image du moment.
    fn gallery(&mut self, ui: &mut Ui, look: Look) {
        if let Some((at, d)) = &*self.hub.thumb.lock().unwrap() {
            if self.looks.0 != Some(*at) {
                self.looks.0 = Some(*at);
                for (i, (name, l)) in LOOKS.iter().enumerate() {
                    let mut d = d.clone();
                    yuy2::adjust(&mut d, *l, false);
                    let image = picture(&d, hub::THUMB);
                    match self.looks.1.get_mut(i) { Some(t) => t.set(image, egui::TextureOptions::LINEAR), None => self.looks.1.push(ui.ctx().load_texture(*name, image, egui::TextureOptions::LINEAR)) }
                }
            }
        }
        let w = (ui.available_width() - 16.0) / 3.0;
        let h = (w * 9.0 / 16.0).round();
        let all = ui.allocate_exact_size(vec2(ui.available_width(), (h + 28.0) * 2.0 - 4.0), Sense::hover()).0;
        for (i, (name, l)) in LOOKS.iter().enumerate() {
            let q = Rect::from_min_size(all.min + vec2((i % 3) as f32 * (w + 8.0), (i / 3) as f32 * (h + 28.0)), vec2(w, h));
            let r = ui.interact(q.with_max_y(q.bottom() + 22.0), ui.scope_id().with(("rendu", i)), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
            let on = *l == look;
            r.widget_info(|| egui::WidgetInfo::selected(egui::Role::RadioButton, true, on, format!("Rendu {name}")));
            let shape = match self.looks.1.get(i) {
                Some(t) => egui::epaint::RectShape::filled(q, 9, Color32::WHITE).with_texture(t.id(), Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0))),
                None => egui::epaint::RectShape::filled(q, 9, LEVE),
            };
            ui.painter().add(shape);
            if on || r.hovered() || r.has_focus() { ui.painter().rect_stroke(q.expand(1.0), 10, Stroke::new(if on { 2.5 } else { 1.5 }, if on { VISEUR } else { DOUX }), StrokeKind::Outside); }
            ui.painter().text(q.center_bottom() + vec2(0.0, 13.0), Align2::CENTER_CENTER, *name, body(13.0), if on { VISEUR } else { DOUX });
            if r.clicked() { self.hub.update(|s| s.cfg.look = *l); self.hub.save() }
        }
    }

    fn settings(&mut self, ui: &mut Ui, rect: Rect) {
        let p = ui.painter().clone();
        p.rect_filled(rect, 18, PLAN);
        if let Some(t) = choice(ui, Rect::from_min_size(rect.min + vec2(10.0, 10.0), vec2(rect.width() - 20.0, 40.0)), self.tab, &TABS) { self.tab = t }
        let inner = Rect::from_min_max(rect.min + vec2(16.0, 54.0), rect.max - vec2(16.0, 8.0));
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(inner));
        egui::ScrollArea::vertical().id_salt(self.tab as u8).auto_shrink(false).show(&mut child, |ui| {
            // Marges pour que les contours ne soient pas rognés par le défilement.
            ui.spacing_mut().item_spacing.y = 0.0;
            egui::Frame::new().inner_margin(egui::Margin { left: 3, right: 3, top: 0, bottom: 12 }).show(ui, |ui| match self.tab { Tab::Image => self.image(ui), Tab::Liaison => self.link(ui), Tab::Reglages => self.options(ui) });
        });
    }

    fn image(&mut self, ui: &mut Ui) {
        let hub = self.hub.clone();
        let (cfg, lens, info, now) = { let s = hub.get(); (s.cfg.clone(), s.lens, s.phone.clone().unwrap_or_default(), s.current()) };
        title(ui, "Scènes");
        let r = line(ui, 42.0);
        let sw = (r.width() - 16.0) / 3.0;
        for (i, s) in cfg.scenes.iter().enumerate() {
            let q = Rect::from_min_size(r.min + vec2((sw + 8.0) * i as f32, 0.0), vec2(sw, 42.0));
            let name = s.as_ref().map(|s| s.title(i));
            let resp = slot(ui, q, i, name.as_deref(), now == Some(i)).on_hover_text(name.clone().unwrap_or("Garder la vue actuelle : objectif, cadre, fond et rendu".into()));
            if resp.clicked() { if s.is_some() { hub.recall(i) } else { hub.keep(i) } self.scene = Some(i) }
        }
        // La scène choisie : son nom, et de quoi la refaire quand la vue a changé.
        if let Some((i, s)) = self.scene.or(now).and_then(|i| Some((i, cfg.scenes[i].as_ref()?))) {
            ui.add_space(8.0);
            let r = line(ui, 38.0);
            let redo = now != Some(i);
            let field = r.with_max_x(r.right() - if redo { 136.0 } else { 44.0 });
            ui.painter().rect_filled(field, 10, FOND);
            let mut name = s.name.clone();
            let edit = ui.put(field, egui::TextEdit::singleline(&mut name).id_salt(("nom", i)).font(body(14.5)).hint_text(egui::RichText::new(format!("Nom de la scène {}", i + 1)).color(DOUX)).char_limit(24).frame(egui::Frame::NONE.inner_margin(egui::Margin::symmetric(12, 8))).align(egui::Align2::LEFT_CENTER));
            if edit.changed() { hub.update(|s| if let Some(n) = &mut s.cfg.scenes[i] { n.name = name }) }
            if edit.lost_focus() { hub.save() }
            focus_ring(ui, &edit, field, 10);
            if redo && button(ui, Rect::from_min_size(pos2(field.right() + 6.0, r.top()), vec2(86.0, 38.0)), "Refaire", false) { hub.keep(i) }
            let q = Rect::from_min_max(pos2(r.right() - 38.0, r.top()), r.max);
            let bin = ui.interact(q, ui.scope_id().with("effacer"), Sense::click()).on_hover_cursor(CursorIcon::PointingHand).on_hover_text("Effacer cette scène");
            bin.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "Effacer cette scène"));
            ui.painter().rect_filled(q, 10, if bin.hovered() { HAUT } else { LEVE });
            ui.painter().text(q.center(), Align2::CENTER_CENTER, ic::TRASH, icon(19.0), TEXTE);
            focus_ring(ui, &bin, q, 10);
            if bin.clicked() { hub.update(|s| s.cfg.scenes[i] = None); hub.save(); self.scene = None }
        }
        title(ui, "Rendu");
        self.gallery(ui, cfg.look);
        ui.add_space(10.0);
        for (name, get) in [("Lumière", (|l| &mut l.light) as fn(&mut Look) -> &mut f32), ("Contraste", |l| &mut l.contrast), ("Couleurs", |l| &mut l.sat), ("Chaleur", |l| &mut l.warm)] {
            let r = line(ui, 34.0);
            let mut l = cfg.look;
            let v = *get(&mut l);
            if let Some(v) = bar(ui, r, name, &signed(v), v, [-1.0, 1.0], 0.0) {
                *get(&mut l) = (v * 50.0).round() / 50.0;
                hub.update(|s| s.cfg.look = l);
                self.dirty = true;
            }
            ui.add_space(5.0);
        }

        title(ui, "Arrière-plan");
        let r = line(ui, 40.0);
        let has = hub.picture.lock().unwrap().is_some();
        let mut pick = false;
        if let Some(v) = choice(ui, r, cfg.back, &[(Back::None, "Réel"), (Back::Soft, "Doux"), (Back::Strong, "Flou"), (Back::Picture, "Image")]) {
            if v == Back::Picture && !has { pick = true } else { hub.update(|s| s.cfg.back = v); hub.save() }
        }
        let job = self.photo.lock().unwrap().clone();
        ui.add_space(6.0);
        if cfg.back == Back::Picture {
            let r = line(ui, 38.0);
            pick |= button(ui, r, "Changer d'image", false);
            ui.add_space(6.0);
        }
        if pick { self.picture() }
        if !job.1.is_empty() { note(ui, &job.1) }
        if cfg.back != Back::None && fond::broken() { note(ui, "La silhouette n'a pas pu être calculée : toute l'image reste floue.") }
        let r = line(ui, 34.0);
        if let Some(v) = bar(ui, r, "Lampe douce", &format!("{:.0}", cfg.glow * 100.0), cfg.glow, [0.0, 1.0], 0.0) {
            hub.update(|s| s.cfg.glow = v);
            self.dirty = true;
        }
        if self.dirty && !ui.input(|i| i.pointer.any_down()) { self.dirty = false; hub.save() }

        // Seulement ce que ce téléphone laisse vraiment régler : sur iPhone, les blancs et le zoom.
        let many = info.cams.len() > 1;
        if many || info.ev.is_some() || info.focus.is_some() || info.white.is_some() || !info.locks.is_empty() {
            title(ui, "Objectif");
            if many {
                let (w, o) = (ui.available_width(), ui.cursor().min);
                let (mut x, mut y) = (0.0, 0.0);
                for c in &info.cams {
                    let need = ui.painter().layout_no_wrap(c.label.clone(), semi(14.0), TEXTE).size().x + 24.0;
                    if x > 0.0 && x + need > w { (x, y) = (0.0, y + 40.0) }
                    let on = c.id == info.cam;
                    let (cw, hit) = chip(ui, o + vec2(x, y), &c.label, &c.id, on);
                    if hit && !on { hub.set_lens(&c.id) }
                    x += cw + 6.0;
                }
                line(ui, y + 40.0);
            }
            if let Some([lo, hi, _]) = info.ev {
                let r = line(ui, 34.0);
                if let Some(v) = bar(ui, r, "Exposition", &french(lens.ev), lens.ev, [lo, hi], 0.0f32.clamp(lo, hi)) { hub.update(|s| s.lens.ev = (v * 10.0).round() / 10.0) }
                ui.add_space(5.0);
            }
            // Tant que le téléphone règle seul, le repère attend au bord ; y revenir lui rend la main.
            if let Some([lo, hi, _]) = info.focus {
                let (r, lo, hi) = (line(ui, 34.0), lo.max(0.05), hi.min(10.0));
                if let Some(v) = bar(ui, r, "Netteté", &lens.focus.map_or("Auto".into(), |v| format!("{v:.2} m").replace('.', ",")), lens.focus.map_or(0.0, |v| (v / lo).log2()), [0.0, (hi / lo).log2()], 0.0) { hub.update(|s| s.lens.focus = (v > 0.0).then_some(lo * v.exp2())) }
                ui.add_space(5.0);
            }
            if let Some([lo, hi, _]) = info.white {
                let r = line(ui, 34.0);
                if let Some(v) = bar(ui, r, "Blancs", &lens.white.map_or("Auto".into(), |v| format!("{v:.0} K")), lens.white.unwrap_or(lo), [lo, hi], lo) { hub.update(|s| s.lens.white = (v > lo).then_some((v / 100.0).round() * 100.0)) }
                ui.add_space(5.0);
            }
            if !info.locks.is_empty() {
                let what: Vec<&str> = [("focus", "la netteté"), ("light", "la lumière"), ("white", "les blancs")].iter().filter(|k| info.locks.iter().any(|l| l == k.0)).map(|k| k.1).collect();
                let label = match what.as_slice() { [a] => format!("Figer {a}"), [a, b] => format!("Figer {a} et {b}"), _ => "Figer netteté, lumière et blancs".into() };
                let r = line(ui, 36.0);
                if toggle(ui, r, &label, lens.lock) { hub.update(|s| s.lens.lock = !s.lens.lock) }
            }
        }

        title(ui, "Cadre");
        let r = line(ui, 40.0);
        if let Some(v) = choice(ui, r, cfg.framing, &[(Framing::Fill, "Remplir"), (Framing::Fit, "Tout montrer")]) { hub.update(|s| s.cfg.framing = v); hub.save() }
    }

    fn link(&mut self, ui: &mut Ui) {
        let hub = self.hub.clone();
        let (st, pulse, delay, cfg, live, limit) = { let s = hub.get(); (s.stats, s.pulse.clone(), s.delay(), s.cfg.clone(), s.live_wanted(), s.phone.as_ref().map(|p| p.limit.clone()).unwrap_or_default()) };
        let fps = cfg.film().2 as f32;
        // Le verdict d'abord, les chiffres ensuite.
        let (head, why) = if !live || st.fps == 0.0 { ("Caméra au repos", "Rien ne circule tant que personne ne regarde.") }
            else if limit == "bandwidth" { ("Le Wi-Fi freine l'image", "Rapproche le téléphone de la box, ou passe en 5 GHz.") }
            else if limit == "cpu" { ("Le téléphone peine", "Baisse la définition ou reste à 30 images par seconde.") }
            else if st.fps < fps * 0.85 { ("L'image saccade", "Le téléphone envoie moins d'images que demandé, souvent faute de lumière.") }
            else if delay > 100.0 { ("L'image a du retard", "Le réseau est chargé, ou un effet demande trop au PC.") }
            else { ("Tout va bien", "L'image est fluide et arrive à temps.") };
        ui.add_space(16.0);
        ui.label(egui::RichText::new(head).font(display(24.0)));
        note(ui, why);
        ui.add_space(12.0);
        for (name, value, max, get) in [("Fluidité", format!("{:.0} i/s", st.fps), fps * 1.15, (|v| v.0) as fn(&(f32, f32)) -> f32), ("Retard", format!("{delay:.0} ms"), 150.0, |v| v.1)] {
            let r = line(ui, 84.0);
            let p = ui.painter();
            p.rect_filled(r, 12, FOND);
            p.text(r.min + vec2(14.0, 11.0), Align2::LEFT_TOP, name, body(14.0), DOUX);
            p.text(r.right_top() + vec2(-14.0, 9.0), Align2::RIGHT_TOP, value, semi(17.0), TEXTE);
            curve(p, Rect::from_min_max(r.min + vec2(14.0, 40.0), r.max - vec2(14.0, 12.0)), pulse.iter().map(get), max, VISEUR);
            ui.add_space(8.0);
        }
        if st.fps > 0.0 { note(ui, &format!("Dernière minute. {}×{} à {} Mbit/s, décodé par {}.", st.size.0, st.size.1, french(st.kbps / 1000.0), if st.hw { "la carte graphique" } else { "le processeur, faute de carte graphique compatible" })) }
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

    fn options(&mut self, ui: &mut Ui) {
        let hub = self.hub.clone();
        let (cfg, error, v4l) = { let s = hub.get(); (s.cfg.clone(), s.phone.as_ref().map(|p| p.mic_error.clone()).unwrap_or_default(), s.v4l.clone()) };
        ui.add_space(12.0);
        let r = line(ui, 40.0);
        if toggle(ui, r, "Micro du téléphone", cfg.mic) { hub.update(|s| s.cfg.mic = !s.cfg.mic); hub.save() }
        if cfg.mic {
            note(ui, if error.is_empty() { "Choisis le micro « Mirette » dans ton application. Il ne s'ouvre que si elle écoute." } else { &error });
            ui.add_space(6.0);
            let r = line(ui, 40.0);
            if toggle(ui, r, "Sans bruit", cfg.quiet) { hub.update(|s| s.cfg.quiet = !s.cfg.quiet); hub.save() }
            if cfg.quiet { note(ui, "Retire clavier, ventilateur et souffle. À éviter pour la musique.") }
        }
        ui.add_space(6.0);
        let auto = crate::autostart().is_file();
        let r = line(ui, 40.0);
        if toggle(ui, r, "Ouvrir avec la session", auto) { crate::set_autostart(!auto) }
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
        title(ui, "Raccourcis");
        for (k, l) in [("Espace", "Pause"), ("S", "Suivre le visage"), ("M", "Miroir"), ("B", "Fond flou"), ("O", "Objectif suivant"), ("L", "Lampe"), ("1  2  3", "Scènes"), ("+  −", "Zoom"), ("0", "Cadre de départ"), ("R", "Panneau")] {
            let r = line(ui, 27.0);
            ui.painter().text(r.left_center(), Align2::LEFT_CENTER, l, body(14.5), DOUX);
            ui.painter().text(r.right_center(), Align2::RIGHT_CENTER, k, semi(14.0), TEXTE);
        }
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

fn title(ui: &mut Ui, t: &str) { ui.add_space(17.0); ui.label(egui::RichText::new(t).font(semi(15.0))); ui.add_space(8.0); }
fn line(ui: &mut Ui, h: f32) -> Rect { let w = ui.available_width(); ui.allocate_exact_size(vec2(w, h), Sense::hover()).0 }
fn note(ui: &mut Ui, t: &str) { ui.add_space(5.0); ui.label(egui::RichText::new(t).font(body(14.0)).color(DOUX)); }
