//! Adresses locales du PC et pare-feu.
use std::net::Ipv4Addr;

/// Interfaces actives, réseau local d'abord. Les ponts de conteneurs et VPN sont ignorés.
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
    v.retain(|(n, ip)| !ip.is_link_local() && !["docker", "br-", "veth", "virbr", "vnet", "tun", "wg", "tailscale", "podman", "lxc"].iter().any(|p| n.starts_with(p)));
    v.sort_by_key(|(n, ip)| (!ip.is_private(), !n.starts_with('e') && !n.starts_with('w'), n.starts_with("enx") || n.starts_with("usb")));
    v
}

/// Un pare-feu actif qui bloquerait le téléphone, et la commande qui l'ouvre pour le réseau local seulement.
pub fn firewall(port: u16) -> Option<(&'static str, Vec<String>)> {
    let active = |s: &str| std::process::Command::new("systemctl").args(["is-active", "--quiet", s]).status().is_ok_and(|s| s.success());
    if std::fs::read_to_string("/etc/ufw/ufw.conf").is_ok_and(|s| s.lines().any(|l| l.trim().eq_ignore_ascii_case("ENABLED=yes"))) && active("ufw") {
        let c = ["10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16"].iter().flat_map(|n| ["tcp", "udp"].map(|p| format!("ufw allow proto {p} from {n} to any port {port} comment Mirette"))).collect::<Vec<_>>();
        return Some(("ufw", c));
    }
    if active("firewalld") {
        return Some(("firewalld", vec![format!("firewall-cmd --permanent --add-port={port}/tcp --add-port={port}/udp"), "firewall-cmd --reload".into()]));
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
