//! Adresses locales du PC et pare-feu.
use std::net::Ipv4Addr;

/// Ponts de conteneurs, machines virtuelles et VPN : le téléphone n'y est jamais.
const VIRTUAL: [&str; 24] = ["docker", "br-", "veth", "virbr", "vnet", "tun", "tap", "wg", "tailscale", "podman", "lxc", "lxd", "incus", "waydroid", "vbox", "vmnet", "zt", "nordlynx", "proton", "mullvad", "cni", "flannel", "CloudflareWARP", "ham"];

/// Carte par laquelle passe internet : presque toujours celle du réseau du téléphone.
fn gateway() -> Option<String> {
    let t = std::fs::read_to_string("/proc/net/route").ok()?;
    t.lines().skip(1).map(|l| l.split_whitespace().collect::<Vec<_>>()).filter(|c| c.len() > 7 && c[1] == "00000000" && !VIRTUAL.iter().any(|p| c[0].starts_with(p)))
        .min_by_key(|c| c[6].parse::<u32>().unwrap_or(u32::MAX)).map(|c| c[0].to_string())
}

/// Interfaces actives, celle du réseau local d'abord.
pub fn addresses() -> Vec<(String, Ipv4Addr)> {
    let mut v = vec![];
    unsafe {
        let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
        if libc::getifaddrs(&mut head) != 0 { return v }
        let mut p = head;
        while let Some(i) = p.as_ref() {
            p = i.ifa_next;
            let up = (libc::IFF_UP | libc::IFF_RUNNING) as u32;
            if i.ifa_addr.is_null() || (*i.ifa_addr).sa_family as i32 != libc::AF_INET || i.ifa_flags & up != up || i.ifa_flags & libc::IFF_LOOPBACK as u32 != 0 { continue }
            let a = &*(i.ifa_addr as *const libc::sockaddr_in);
            v.push((std::ffi::CStr::from_ptr(i.ifa_name).to_string_lossy().into_owned(), Ipv4Addr::from(u32::from_be(a.sin_addr.s_addr))));
        }
        libc::freeifaddrs(head);
    }
    v.retain(|(n, ip)| !ip.is_link_local() && !VIRTUAL.iter().any(|p| n.starts_with(p)));
    let main = gateway();
    v.sort_by_key(|(n, ip)| (Some(n) != main.as_ref(), !ip.is_private(), !n.starts_with('e') && !n.starts_with('w'), n.starts_with("enx") || n.starts_with("usb")));
    v
}

/// Un pare-feu qui bloque le téléphone, ou pourrait le bloquer.
#[derive(Clone)]
pub struct Wall {
    pub name: &'static str,
    /// Commandes qui l'ouvrent, pour le réseau local seulement.
    pub open: Vec<String>,
    /// Il l'a dit lui-même. ufw cache ses règles : avec lui, on ne peut que supposer.
    pub sure: bool,
}

pub fn firewall(port: u16) -> Option<Wall> {
    let run = |c: &str, a: &[&str]| std::process::Command::new(c).args(a).stderr(std::process::Stdio::null()).output().ok();
    let active = |s: &str| run("systemctl", &["is-active", "--quiet", s]).is_some_and(|o| o.status.success());
    if std::fs::read_to_string("/etc/ufw/ufw.conf").is_ok_and(|s| s.lines().any(|l| l.trim().eq_ignore_ascii_case("ENABLED=yes"))) && active("ufw") {
        let open = ["10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16"].iter().flat_map(|n| ["tcp", "udp"].map(|p| format!("ufw allow proto {p} from {n} to any port {port} comment Mirette"))).collect();
        return Some(Wall { name: "ufw", open, sure: false });
    }
    if active("firewalld") {
        let ask = |a: &[&str]| run("firewall-cmd", a).filter(|o| o.status.success()).map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).filter(|z| !z.is_empty() && z.chars().all(|c| c.is_ascii_alphanumeric() || "-_".contains(c)));
        let zone = addresses().first().and_then(|a| ask(&[&format!("--get-zone-of-interface={}", a.0)])).or_else(|| ask(&["--get-default-zone"]))?;
        if zone == "trusted" { return None }
        let z = format!("--zone={zone}");
        // 0 : ouvert, 1 : fermé, autre : il refuse de répondre.
        let query = |q: &str| run("firewall-cmd", &[&z, q]).and_then(|o| o.status.code());
        let ports = [query(&format!("--query-port={port}/tcp")), query(&format!("--query-port={port}/udp"))];
        if ports == [Some(0); 2] && query("--query-service=mdns") == Some(0) { return None }
        // firewall-cmd refuse d'ouvrir un port et un service dans la même commande.
        let open = ["", "--permanent "].iter().flat_map(|k| [format!("--add-port={port}/tcp --add-port={port}/udp"), "--add-service=mdns".into()].map(|r| format!("firewall-cmd {k}{z} {r}"))).collect();
        return Some(Wall { name: "firewalld", open, sure: ports.contains(&Some(1)) });
    }
    None
}

/// Lance des commandes avec la demande de mot de passe du bureau.
pub fn as_root(script: &str) -> Result<(), String> {
    let o = std::process::Command::new("pkexec").args(["sh", "-c", script]).output().map_err(|e| format!("pkexec : {e}"))?;
    if o.status.success() { return Ok(()) }
    match o.status.code() {
        Some(126 | 127) => Err("Autorisation refusée.".into()),
        _ => Err(String::from_utf8_lossy(&o.stderr).trim().lines().last().unwrap_or("La commande a échoué.").to_string()),
    }
}
