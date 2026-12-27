//! Nom fixe du PC sur le réseau local, « mirette.local », annoncé par mDNS (Bonjour).
//! L'adresse du PC peut changer : sous ce nom, le téléphone garde le certificat accepté et la permission de la caméra.
//! Répondeur minimal, qui cohabite avec Avahi : le port 5353 se partage.
use crate::{hub::Hub, net};
use std::{
    net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket},
    os::fd::{AsRawFd, FromRawFd},
    sync::Arc,
    time::{Duration, Instant},
};

const GROUP: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 251);
const PORT: u16 = 5353;
const A: u16 = 1;
const NSEC: u16 = 47;

#[derive(Default, Debug)]
struct Message {
    id: u16,
    answer: bool,
    /// Nom, type, réponse directe souhaitée.
    questions: Vec<(String, u16, bool)>,
    records: Vec<(String, u16, Vec<u8>)>,
}

fn u16_at(b: &[u8], i: usize) -> Option<u16> { Some(u16::from_be_bytes([*b.get(i)?, *b.get(i + 1)?])) }

/// Lit un nom, compressé ou non, et rend la position qui le suit.
fn name(b: &[u8], mut i: usize) -> Option<(String, usize)> {
    let (mut out, mut after) = (String::new(), None);
    for _ in 0..64 {
        let n = *b.get(i)? as usize;
        match n {
            0 => return Some((out, after.unwrap_or(i + 1))),
            1..64 => {
                if !out.is_empty() { out.push('.') }
                out.push_str(&String::from_utf8_lossy(b.get(i + 1..i + 1 + n)?).to_ascii_lowercase());
                i += 1 + n;
            }
            192.. => { after.get_or_insert(i + 2); i = u16_at(b, i)? as usize & 0x3fff }
            _ => return None,
        }
    }
    None
}

fn parse(b: &[u8]) -> Option<Message> {
    let mut m = Message { id: u16_at(b, 0)?, answer: u16_at(b, 2)? & 0x8000 != 0, ..Default::default() };
    let mut i = 12;
    for _ in 0..u16_at(b, 4)? {
        let (n, j) = name(b, i)?;
        m.questions.push((n, u16_at(b, j)?, u16_at(b, j + 2)? & 0x8000 != 0));
        i = j + 4;
    }
    for _ in 0..u16_at(b, 6)?.saturating_add(u16_at(b, 8)?).saturating_add(u16_at(b, 10)?) {
        let (n, j) = name(b, i)?;
        let len = u16_at(b, j + 8)? as usize;
        m.records.push((n, u16_at(b, j)?, b.get(j + 10..j + 10 + len)?.to_vec()));
        i = j + 10 + len;
    }
    Some(m)
}

fn put_name(b: &mut Vec<u8>, n: &str) {
    for l in n.split('.') { b.push(l.len() as u8); b.extend(l.as_bytes()) }
    b.push(0);
}

fn question(full: &str) -> Vec<u8> {
    let mut b = vec![0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0];
    put_name(&mut b, full);
    b.extend([0, A as u8, 0x80, 1]);
    b
}

/// Adresse du PC, et la preuve qu'il n'a rien d'autre : sans elle, l'iPhone attend une adresse IPv6 qui ne viendra pas.
/// `old` : demande d'un résolveur ordinaire (identifiant et type), qui veut retrouver sa question.
fn reply(full: &str, ip: Ipv4Addr, kind: u16, old: Option<u16>) -> Vec<u8> {
    let (class, ttl): (u16, u32) = if old.is_some() { (1, 10) } else { (0x8001, 120) };
    let mut b = vec![];
    for v in [old.unwrap_or(0), 0x8400, old.is_some() as u16, 1, 0, 1] { b.extend(v.to_be_bytes()) }
    if old.is_some() { put_name(&mut b, full); b.extend(kind.to_be_bytes()); b.extend([0, 1]) }
    let mut none = vec![];
    put_name(&mut none, full);
    none.extend([0, 1, 0x40]);
    let mut both = [(A, ip.octets().to_vec()), (NSEC, none)];
    if kind != A && kind != 255 { both.reverse() }
    for (t, data) in both {
        put_name(&mut b, full);
        b.extend(t.to_be_bytes());
        b.extend(class.to_be_bytes());
        b.extend(ttl.to_be_bytes());
        b.extend((data.len() as u16).to_be_bytes());
        b.extend(data);
    }
    b
}

/// Une prise par carte réseau : elle n'entend et ne parle que sur ce réseau-là.
fn open(ip: Ipv4Addr) -> std::io::Result<UdpSocket> {
    unsafe {
        let fd = libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0);
        if fd < 0 { return Err(std::io::Error::last_os_error()) }
        let s = UdpSocket::from_raw_fd(fd);
        let set = |level, opt, v: &[u8]| if libc::setsockopt(fd, level, opt, v.as_ptr() as _, v.len() as _) == 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) };
        let int = |v: i32| v.to_ne_bytes();
        set(libc::SOL_SOCKET, libc::SO_REUSEADDR, &int(1))?;
        set(libc::IPPROTO_IP, libc::IP_MULTICAST_ALL, &int(0))?;
        set(libc::IPPROTO_IP, libc::IP_MULTICAST_IF, &ip.octets())?;
        set(libc::IPPROTO_IP, libc::IP_MULTICAST_TTL, &int(255))?;
        let a = libc::sockaddr_in { sin_family: libc::AF_INET as _, sin_port: PORT.to_be(), sin_addr: libc::in_addr { s_addr: 0 }, sin_zero: [0; 8] };
        if libc::bind(fd, &a as *const _ as _, size_of_val(&a) as _) != 0 { return Err(std::io::Error::last_os_error()) }
        s.join_multicast_v4(&GROUP, &ip)?;
        s.set_nonblocking(true)?;
        Ok(s)
    }
}

type Socks = Vec<(Ipv4Addr, UdpSocket)>;

fn say(socks: &Socks, msg: impl Fn(Ipv4Addr) -> Vec<u8>) {
    for (ip, s) in socks { let _ = s.send_to(&msg(*ip), (GROUP, PORT)); }
}

/// Attend des messages pendant `d` et les donne un par un.
fn listen(socks: &Socks, d: Duration, mut f: impl FnMut(Ipv4Addr, &UdpSocket, SocketAddrV4, Message)) {
    let end = Instant::now() + d;
    let mut p: Vec<_> = socks.iter().map(|(_, s)| libc::pollfd { fd: s.as_raw_fd(), events: libc::POLLIN, revents: 0 }).collect();
    loop {
        let left = end.saturating_duration_since(Instant::now()).as_millis() as i32;
        if left == 0 || unsafe { libc::poll(p.as_mut_ptr(), p.len() as _, left) } < 0 { return }
        for (ip, s) in socks {
            let mut b = [0u8; 9000];
            while let Ok((n, SocketAddr::V4(from))) = s.recv_from(&mut b) {
                if let Some(m) = parse(&b[..n]) { f(*ip, s, from, m) }
            }
        }
    }
}

/// Premier nom libre. Deux PC avec Mirette sur le même réseau ne doivent pas se confondre.
fn choose(socks: &Socks) -> String {
    let mine = net::addresses();
    (1..10).map(|i| if i == 1 { "mirette".to_string() } else { format!("mirette-{i}") }).find(|h| {
        let full = format!("{h}.local");
        let mut taken = false;
        for _ in 0..3 {
            say(socks, |_| question(&full));
            listen(socks, Duration::from_millis(250), |_, _, _, m| {
                taken |= m.answer && m.records.iter().any(|(n, t, d)| *n == full && *t == A && !mine.iter().any(|(_, ip)| ip.octets()[..] == d[..]));
            });
        }
        !taken
    }).unwrap_or_else(|| format!("mirette-{}", &crate::hub::random_token()[..6]))
}

pub fn start(hub: Arc<Hub>) {
    std::thread::Builder::new().name("mdns".into()).spawn(move || {
        let (mut socks, mut ips): (Socks, Vec<Ipv4Addr>) = (vec![], vec![]);
        loop {
            let now: Vec<_> = net::addresses().into_iter().map(|a| a.1).collect();
            if now != ips || (socks.is_empty() && !now.is_empty()) {
                socks = now.iter().filter_map(|ip| open(*ip).map_err(|e| eprintln!("mdns, {ip} : {e}")).ok().map(|s| (*ip, s))).collect();
                ips = now;
                if !socks.is_empty() {
                    if hub.get().cfg.host.is_empty() {
                        let h = choose(&socks);
                        hub.update(|s| s.cfg.host = h);
                        hub.save();
                    }
                    // Le téléphone apprend tout de suite la nouvelle adresse.
                    let full = format!("{}.local", hub.get().cfg.host);
                    for _ in 0..2 { say(&socks, |ip| reply(&full, ip, A, None)); std::thread::sleep(Duration::from_millis(200)) }
                }
            }
            if socks.is_empty() { std::thread::sleep(Duration::from_secs(2)); continue }
            let full = format!("{}.local", hub.get().cfg.host);
            listen(&socks, Duration::from_secs(2), |ip, s, from, m| {
                if m.answer || !(from.ip().is_private() || from.ip().is_link_local()) { return }
                let Some((_, kind, direct)) = m.questions.iter().find(|q| q.0 == full) else { return };
                let old = (from.port() != PORT).then_some(m.id);
                if old.is_some() || *direct { let _ = s.send_to(&reply(&full, ip, *kind, old), from); }
                if old.is_none() { let _ = s.send_to(&reply(&full, ip, *kind, None), (GROUP, PORT)); }
            });
        }
    }).unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nom_annonce() {
        let ip = Ipv4Addr::new(192, 168, 1, 20);
        let q = parse(&question("mirette.local")).unwrap();
        assert_eq!(q.questions, [("mirette.local".to_string(), A, true)]);
        let r = parse(&reply("mirette.local", ip, A, None)).unwrap();
        assert!(r.answer && r.questions.is_empty());
        assert_eq!(r.records[0], ("mirette.local".into(), A, ip.octets().to_vec()));
        // Demande IPv6 d'un résolveur ordinaire : sa question revient, et la réponse dit qu'il n'y en a pas.
        let r = parse(&reply("mirette.local", ip, 28, Some(77))).unwrap();
        assert_eq!((r.id, r.questions[0].1, r.records[0].1, r.records[1].1), (77, 28, NSEC, A));
        // Nom compressé, majuscules, puis messages abîmés : ni boucle ni panique.
        let mut b = question("Mirette.LOCAL");
        b[5] = 2;
        b.extend([0xc0, 12, 0, 1, 0, 1]);
        assert_eq!(parse(&b).unwrap().questions[1].0, "mirette.local");
        for n in 0..b.len() { let _ = parse(&b[..n]); }
        b[12] = 0xc0; b[13] = 12;
        assert!(parse(&b).is_none());
    }
}
