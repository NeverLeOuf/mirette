//! Mirette : le téléphone devient la caméra du PC.
mod cam_pw;
mod cam_v4l;
mod follow;
mod fond;
mod hub;
mod mic_pw;
mod net;
mod pace;
mod rtc;
mod screen;
mod motion;
mod theme;
mod ui;
mod video;
mod web;
mod yuy2;

use hub::Hub;
use std::{io::{Read, Write}, os::unix::net::{UnixListener, UnixStream}, path::{Path, PathBuf}, sync::{Arc, mpsc::{Sender, channel}}, time::Duration};

#[derive(PartialEq)]
enum Order { Open, Quit }

fn socket() -> PathBuf {
    std::env::var_os("MIRETTE_SOCKET").map(PathBuf::from).unwrap_or_else(|| dirs::runtime_dir().unwrap_or_else(hub::dir).join("mirette.sock"))
}
/// Le fichier AppImage lui-même quand on en vient : le programme, lui, n'est que dans un dossier temporaire.
fn appimage() -> Option<PathBuf> {
    let dir = std::env::var_os("APPDIR")?;
    std::env::current_exe().ok()?.starts_with(dir).then(|| std::env::var_os("APPIMAGE").map(PathBuf::from))?
}
fn put(p: PathBuf, text: &str) -> std::io::Result<()> {
    if std::fs::read_to_string(&p).is_ok_and(|t| t == text) { return Ok(()) }
    std::fs::create_dir_all(p.parent().unwrap())?;
    std::fs::write(p, text)
}
/// Marque les entrées de menu que Mirette a écrites : celles d'un gestionnaire d'applications ne sont pas à elle.
const OURS: &str = "X-Mirette-Auto=true";
/// Une AppImage n'a pas d'installateur : elle se range elle-même dans le menu, et s'y corrige si on la déplace.
/// Si un gestionnaire comme Shelly l'a déjà rangée, elle lui laisse la place.
/// Grâce à TryExec, l'entrée disparaît du menu quand le fichier est supprimé.
fn install(exe: &Path, data: &Path) -> std::io::Result<()> {
    let menu = data.join("applications");
    let own = menu.join("mirette.desktop");
    let path = exe.display().to_string();
    let read = |p: &Path| std::fs::read_to_string(p).unwrap_or_default();
    let managed = std::fs::read_dir(&menu).into_iter().flatten().flatten().map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "desktop"))
        .any(|p| { let t = read(&p); !t.contains(OURS) && t.lines().any(|l| l.starts_with("Exec=") && l.contains(&path)) });
    if managed {
        if read(&own).contains(OURS) { std::fs::remove_file(&own)? }
        return Ok(())
    }
    put(data.join("icons/hicolor/scalable/apps/mirette.svg"), include_str!("../assets/mirette.svg"))?;
    put(own, &format!("[Desktop Entry]\nType=Application\nName=Mirette\nComment=Le téléphone devient la caméra du PC\nIcon=mirette\nTryExec={path}\nExec=\"{path}\"\nCategories=AudioVideo;Video;\nStartupWMClass=mirette\n{OURS}\n"))
}
pub fn autostart() -> PathBuf {
    dirs::config_dir().unwrap_or_default().join("autostart/mirette.desktop")
}
/// Le démarrage passe par un petit script : une mise à jour peut changer le nom du fichier (Mirette-…-v0.1.5.AppImage).
fn starter(exe: &Path) -> String {
    let q = |p: &Path| format!("'{}'", p.display().to_string().replace('\'', r"'\''"));
    format!("#!/bin/sh\nf={}\n[ -x \"$f\" ] || f=$(ls -t {}/[Mm]irette*.AppImage 2>/dev/null | head -n 1)\n[ -x \"$f\" ] && exec \"$f\" --fond\n", q(exe), q(exe.parent().unwrap_or(Path::new("/"))))
}
pub fn set_autostart(on: bool) {
    let p = autostart();
    let r = if on {
        let exe = appimage().or_else(|| std::env::current_exe().ok()).unwrap_or_default();
        let script = hub::dir().join("demarrage.sh");
        put(script.clone(), &starter(&exe)).and_then(|_| put(p.clone(), &format!("[Desktop Entry]\nType=Application\nName=Mirette\nIcon=mirette\nExec=sh \"{}\"\n", script.display())))
    } else { std::fs::remove_file(&p) };
    if let Err(e) = r { eprintln!("{} : {e}", p.display()) }
}

struct Tray(Sender<Order>, Arc<Hub>);
impl ksni::Tray for Tray {
    fn id(&self) -> String { "mirette".into() }
    fn title(&self) -> String { "Mirette".into() }
    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        let data = include_bytes!("../assets/icone-64.rgba").chunks_exact(4).flat_map(|p| [p[3], p[0], p[1], p[2]]).collect();
        vec![ksni::Icon { width: 64, height: 64, data }]
    }
    fn activate(&mut self, _: i32, _: i32) { let _ = self.0.send(Order::Open); }
    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::*;
        vec![
            StandardItem { label: "Ouvrir Mirette".into(), activate: Box::new(|t: &mut Self| { let _ = t.0.send(Order::Open); }), ..Default::default() }.into(),
            CheckmarkItem { label: "Pause".into(), checked: self.1.get().paused, activate: Box::new(|t: &mut Self| t.1.update(|s| s.paused = !s.paused)), ..Default::default() }.into(),
            MenuItem::Separator,
            StandardItem { label: "Quitter".into(), activate: Box::new(|t: &mut Self| { let _ = t.0.send(Order::Quit); }), ..Default::default() }.into(),
        ]
    }
}

fn fail(m: String) -> ! {
    eprintln!("{m}");
    std::process::exit(1)
}

fn main() {
    let arg = std::env::args().nth(1).unwrap_or_default();
    if !["", "--fond", "quit"].contains(&arg.as_str()) { fail("usage : mirette [--fond | quit]".into()) }
    // Déjà lancée : on lui parle, puis on s'efface.
    if let Ok(mut s) = UnixStream::connect(socket()) {
        let _ = s.write_all(match arg.as_str() { "quit" => b"q", "--fond" => b"-", _ => b"o" });
        return;
    }
    if arg == "quit" { return }
    let _ = std::fs::remove_file(socket());
    let l = UnixListener::bind(socket()).unwrap_or_else(|e| fail(format!("{} : {e}", socket().display())));

    if let (Some(exe), Some(data)) = (appimage(), dirs::data_dir()) {
        if let Err(e) = install(&exe, &data) { eprintln!("entrée de menu : {e}") }
        if autostart().is_file() { set_autostart(true) }
    }

    gstreamer::init().unwrap_or_else(|e| fail(format!("GStreamer : {e}")));
    str0m::crypto::from_feature_flags().install_process_default();
    let hub = Hub::new();
    web::start(hub.clone()).unwrap_or_else(|e| fail(e));
    cam_pw::start(hub.clone());
    cam_v4l::start(hub.clone());
    mic_pw::start(hub.clone());
    follow::start(hub.clone());
    { let h = hub.clone(); std::thread::spawn(move || { let s = h.get(); let on = s.cfg.back != fond::Back::None || s.cfg.glow > 0.0; drop(s); if on { fond::prepare() } fond::restore(&h) }); }

    let (tx, rx) = channel();
    let t = tx.clone();
    let h = hub.clone();
    let quit = move || {
        rtc::stop();
        h.save();
        let _ = std::fs::remove_file(socket());
        // Sortie directe : `exit` démonterait le pilote graphique pendant que la fenêtre dessine encore, d'où un plantage de temps en temps.
        // Tout ce qui compte est déjà enregistré.
        unsafe { libc::_exit(0) }
    };
    // Les ordres arrivent de l'icône ou d'un second lancement, fenêtre ouverte ou non.
    let (otx, orx) = channel::<Order>();
    let h = hub.clone();
    std::thread::spawn(move || for o in orx {
        if o == Order::Quit { quit() }
        match &*h.egui.lock().unwrap() {
            Some(c) => { c.send_viewport_cmd(egui::ViewportCommand::Minimized(false)); c.send_viewport_cmd(egui::ViewportCommand::Focus); c.request_repaint() }
            None => { let _ = t.send(()); }
        }
    });
    let o = otx.clone();
    std::thread::spawn(move || for mut s in l.incoming().flatten() {
        let mut b = [0u8; 1];
        let _ = s.set_read_timeout(Some(Duration::from_secs(1)));
        if s.read_exact(&mut b).is_ok() { let _ = o.send(match b[0] { b'q' => Order::Quit, b'o' => Order::Open, _ => continue }); }
    });
    // Une fenêtre réduite cesse de compter comme spectatrice : on le vérifie chaque seconde.
    let h = hub.clone();
    std::thread::spawn(move || loop { std::thread::sleep(Duration::from_secs(1)); h.sync(false) });

    use ksni::blocking::TrayMethods;
    let tray = Tray(otx.clone(), hub.clone()).spawn().map_err(|e| eprintln!("icône de la barre : {e}")).ok();
    if arg != "--fond" { let _ = tx.send(()); }
    for () in rx {
        if let Err(e) = ui::run(hub.clone()) { eprintln!("fenêtre : {e}") }
        // Sans icône pour la rouvrir, fermer la fenêtre quitte.
        if tray.is_none() { let _ = otx.send(Order::Quit); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn menu_et_demarrage() {
        let d = std::env::temp_dir().join(format!("mirette essai's {}", std::process::id()));
        let menu = d.join("applications");
        let own = menu.join("mirette.desktop");
        let exe = d.join("Mirette-x86_64.AppImage");
        install(&exe, &d).unwrap();
        assert!(std::fs::read_to_string(&own).unwrap().contains(OURS));
        // Un gestionnaire range la même AppImage sous un autre nom : une seule entrée doit rester.
        put(menu.join("autre.desktop"), &format!("[Desktop Entry]\nExec=\"{}\"\n", exe.display())).unwrap();
        install(&exe, &d).unwrap();
        assert!(!own.exists());
        // Il la range sous notre nom : on n'y touche pas.
        let his = format!("[Desktop Entry]\nExec={} %U\n", exe.display());
        std::fs::remove_file(menu.join("autre.desktop")).unwrap();
        put(own.clone(), &his).unwrap();
        install(&exe, &d).unwrap();
        assert_eq!(std::fs::read_to_string(&own).unwrap(), his);
        // La mise à jour a renommé le fichier : le démarrage trouve le nouveau.
        use std::os::unix::fs::PermissionsExt;
        let new = d.join("Mirette-x86_64-v0.1.9.AppImage");
        put(new.clone(), "#!/bin/sh\necho \"$1\"\n").unwrap();
        std::fs::set_permissions(&new, std::fs::Permissions::from_mode(0o755)).unwrap();
        let o = std::process::Command::new("sh").args(["-c", &starter(&exe)]).output().unwrap();
        assert_eq!(o.stdout, b"--fond\n");
        std::fs::remove_dir_all(&d).unwrap();
    }
}
