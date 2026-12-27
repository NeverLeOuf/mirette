//! Seconde sortie, pour les applications qui ne lisent que /dev/video* (Discord, Zoom, Brave) :
//! un périphérique v4l2loopback nommé « Mirette », s'il existe.
use crate::hub::{Hub, V4l};
use std::{fs::File, io::Write, os::{fd::AsRawFd, unix::fs::OpenOptionsExt}, sync::Arc, time::Duration};

/// Installe et charge le module (lancé avec la demande de mot de passe du bureau).
pub const INSTALL: &str = r#"set -e
if ! modinfo v4l2loopback >/dev/null 2>&1; then
  if command -v pacman >/dev/null; then
    base=$(cat "/usr/lib/modules/$(uname -r)/pkgbase" 2>/dev/null || echo linux)
    pacman -S --needed --noconfirm "$base-headers" v4l2loopback-dkms
  elif command -v apt-get >/dev/null; then apt-get install -y v4l2loopback-dkms
  elif command -v dnf >/dev/null; then dnf install -y v4l2loopback
  else echo "Installe v4l2loopback avec ton gestionnaire de paquets." >&2; exit 1; fi
fi
echo 'options v4l2loopback devices=1 card_label=Mirette exclusive_caps=1' > /etc/modprobe.d/mirette.conf
echo v4l2loopback > /etc/modules-load.d/mirette.conf
modprobe -r v4l2loopback 2>/dev/null || true
modprobe v4l2loopback"#;

const VIDIOC_S_FMT: libc::c_ulong = 0xC0D0_5605;
const VIDIOC_SUBSCRIBE_EVENT: libc::c_ulong = 0x4020_565A;
const VIDIOC_DQEVENT: libc::c_ulong = 0x8088_5659;
const CLIENT_USAGE: u32 = 0x0800_0000 + 0x08E0_0000 + 1; // V4L2_EVENT_PRIVATE_START + décalage de v4l2loopback

pub fn find() -> Option<String> {
    let mut v: Vec<_> = std::fs::read_dir("/sys/class/video4linux").ok()?.flatten().filter(|e| std::fs::read_to_string(e.path().join("name")).is_ok_and(|n| n.trim() == "Mirette")).map(|e| format!("/dev/{}", e.file_name().to_string_lossy())).collect();
    v.sort();
    v.into_iter().next()
}

pub fn start(hub: Arc<Hub>) {
    std::thread::Builder::new().name("v4l2".into()).spawn(move || loop {
        if let Some(p) = find() {
            if let Err(e) = run(&hub, &p) { eprintln!("{p} : {e}") }
            hub.update(|s| { s.v4l = V4l::Missing; s.v4l_users = 0 });
        }
        std::thread::sleep(Duration::from_secs(3));
    }).unwrap();
}

fn ioctl(f: &File, req: libc::c_ulong, arg: &mut [u32]) -> std::io::Result<()> {
    if unsafe { libc::ioctl(f.as_raw_fd(), req as _, arg.as_mut_ptr()) } < 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) }
}

fn run(hub: &Arc<Hub>, path: &str) -> std::io::Result<()> {
    let mut f = std::fs::OpenOptions::new().read(true).write(true).custom_flags(libc::O_NONBLOCK).open(path)?;
    let (w, h) = hub.get().cfg.size();
    // struct v4l2_format : type, (alignement), puis v4l2_pix_format.
    let mut a = [0u32; 52];
    a[0] = 2; // V4L2_BUF_TYPE_VIDEO_OUTPUT
    a[2..11].copy_from_slice(&[w, h, u32::from_le_bytes(*b"YUYV"), 1, w * 2, w * h * 2, 3, 0, 0]);
    ioctl(&f, VIDIOC_S_FMT, &mut a)?;
    // v4l2loopback ≥ 0.13 compte ses lecteurs : la caméra dort tant qu'il n'y en a pas.
    let mut sub = [0u32; 8];
    (sub[0], sub[2]) = (CLIENT_USAGE, 1);
    let counts = ioctl(&f, VIDIOC_SUBSCRIBE_EVENT, &mut sub).is_ok();
    hub.update(|s| { s.v4l = V4l::Ready(path.into()); s.v4l_users = !counts as u32 });
    let mut old = None;
    let mut buf = vec![0u8; (w * h * 2) as usize];
    loop {
        if counts {
            let mut e = [0u32; 34];
            while ioctl(&f, VIDIOC_DQEVENT, &mut e).is_ok() {
                if e[0] == CLIENT_USAGE { let n = e[2]; hub.update(|s| s.v4l_users = n) }
            }
        }
        old = hub.wait_new(old, Duration::from_millis(if hub.get().v4l_users > 0 { 100 } else { 500 }));
        if hub.get().cfg.size() != (w, h) || !std::path::Path::new(path).exists() { return Ok(()) }
        hub.render(&mut buf, w, h);
        match f.write(&buf) {
            Err(e) if e.kind() != std::io::ErrorKind::WouldBlock => return Err(e),
            _ => {}
        }
    }
}
