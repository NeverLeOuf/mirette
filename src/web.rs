//! Petit serveur HTTPS qui donne la page au téléphone et reçoit son offre WebRTC.
use crate::{hub::{self, Hub}, net};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use std::{io::{Read, Write}, net::{TcpListener, TcpStream}, sync::{Arc, atomic::{AtomicUsize, Ordering}}, time::{Duration, Instant}};

const PAGE: &str = include_str!("../web/index.html");
const FONT: &[u8] = include_bytes!("../assets/inter-page.woff2");
const ICON: &[u8] = include_bytes!("../assets/icone-180.png");
const MANIFEST: &str = r##"{"name":"Mirette","short_name":"Mirette","start_url":"/","display":"standalone","background_color":"#0e1416","theme_color":"#0e1416","icons":[{"src":"/icon.png","sizes":"180x180","type":"image/png"}]}"##;

fn tls() -> Result<Arc<rustls::ServerConfig>, String> {
    let (cp, kp) = (hub::dir().join("cert.pem"), hub::dir().join("key.pem"));
    let mut names: Vec<String> = net::addresses().iter().map(|a| a.1.to_string()).collect();
    names.push("localhost".into());
    let list = names.join(",");
    let np = hub::dir().join("cert.noms");
    // Le certificat reste le même tant que l'adresse ne change pas : le téléphone n'avertit qu'une fois.
    let known = std::fs::read_to_string(&np).unwrap_or_default();
    let fresh = std::fs::metadata(&cp).and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|e| e < Duration::from_secs(360 * 86400)));
    if !fresh || !kp.exists() || !names.iter().all(|n| known.split(',').any(|k| k == n)) {
        let e = |e: rcgen::Error| e.to_string();
        let key = std::fs::read_to_string(&kp).ok().and_then(|k| rcgen::KeyPair::from_pem(&k).ok()).map_or_else(|| rcgen::KeyPair::generate().map_err(e), Ok)?;
        let mut p = rcgen::CertificateParams::new(names).map_err(e)?;
        p.distinguished_name.push(rcgen::DnType::CommonName, "Mirette");
        p.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
        // Safari refuse les certificats valables plus de 825 jours.
        let now = std::time::SystemTime::now();
        p.not_before = (now - Duration::from_secs(86400)).into();
        p.not_after = (now + Duration::from_secs(390 * 86400)).into();
        let c = p.self_signed(&key).map_err(e)?;
        let io = |e: std::io::Error| e.to_string();
        hub::write_private(&kp, key.serialize_pem().as_bytes()).map_err(io)?;
        hub::write_private(&cp, c.pem().as_bytes()).map_err(io)?;
        hub::write_private(&np, list.as_bytes()).map_err(io)?;
    }
    let cert = CertificateDer::from_pem_file(&cp).map_err(|e| e.to_string())?;
    let key = PrivateKeyDer::from_pem_file(&kp).map_err(|e| e.to_string())?;
    let mut c = rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider())).with_safe_default_protocol_versions().map_err(|e| e.to_string())?.with_no_client_auth().with_single_cert(vec![cert], key).map_err(|e| e.to_string())?;
    c.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(c))
}

pub fn start(hub: Arc<Hub>) -> Result<(), String> {
    let port = hub.get().cfg.port;
    let l = TcpListener::bind(("0.0.0.0", port)).map_err(|e| format!("Le port {port} est pris : {e}"))?;
    let mut cfg = (tls()?, net::addresses());
    std::thread::Builder::new().name("https".into()).spawn(move || {
        static OPEN: AtomicUsize = AtomicUsize::new(0);
        for s in l.incoming().flatten() {
            let now = net::addresses();
            if now != cfg.1 { if let Ok(t) = tls() { cfg = (t, now) } }
            if OPEN.load(Ordering::Relaxed) >= 32 { continue }
            OPEN.fetch_add(1, Ordering::Relaxed);
            let (hub, tls) = (hub.clone(), cfg.0.clone());
            std::thread::spawn(move || { let _ = serve(&hub, tls, s); OPEN.fetch_sub(1, Ordering::Relaxed); });
        }
    }).unwrap();
    Ok(())
}

struct Req { method: String, path: String, body: Vec<u8> }

/// Lit une requête, bornée en taille et en durée.
fn read(s: &mut impl Read) -> Option<Req> {
    let end = Instant::now() + Duration::from_secs(10);
    let (mut b, mut t) = (vec![], [0u8; 4096]);
    let head = loop {
        if let Some(i) = b.windows(4).position(|w| w == b"\r\n\r\n") { break i }
        let n = s.read(&mut t).ok()?;
        if n == 0 || b.len() > 16 << 10 || Instant::now() > end { return None }
        b.extend_from_slice(&t[..n]);
    };
    let text = std::str::from_utf8(&b[..head]).ok()?.to_string();
    let mut first = text.lines().next()?.split(' ');
    let (method, path) = (first.next()?.to_string(), first.next()?.split('?').next()?.to_string());
    let len: usize = text.lines().filter_map(|l| l.split_once(':')).find(|(k, _)| k.eq_ignore_ascii_case("content-length")).and_then(|(_, v)| v.trim().parse().ok()).unwrap_or(0);
    if len > 64 << 10 { return None }
    let mut body = b.split_off(head + 4);
    while body.len() < len {
        let n = s.read(&mut t).ok()?;
        if n == 0 || Instant::now() > end { return None }
        body.extend_from_slice(&t[..n]);
    }
    body.truncate(len);
    Some(Req { method, path, body })
}

#[derive(serde::Deserialize)]
struct Offer { key: String, sdp: String, #[serde(default)] name: String }

fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0, |x, (a, b)| x | (a ^ b)) == 0
}

fn answer(hub: &Arc<Hub>, r: &Req) -> (&'static str, &'static str, Vec<u8>) {
    match (r.method.as_str(), r.path.as_str()) {
        ("GET", "/") => ("200 OK", "text/html; charset=utf-8", crate::theme::page(PAGE).into()),
        ("GET", "/inter.woff2") => ("200 OK", "font/woff2", FONT.into()),
        ("GET", "/icon.png") => ("200 OK", "image/png", ICON.into()),
        ("GET", "/manifest.json") => ("200 OK", "application/manifest+json", MANIFEST.into()),
        ("POST", "/offer") => {
            let Ok(o) = serde_json::from_slice::<Offer>(&r.body) else { return ("400 Bad Request", "text/plain; charset=utf-8", "Demande illisible.".into()) };
            if !same(&o.key, &hub.get().cfg.token) {
                return ("403 Forbidden", "text/plain; charset=utf-8", "Ce lien n'est plus valable. Scanne le code affiché sur le PC.".into());
            }
            let name: String = o.name.chars().filter(|c| !c.is_control()).take(40).collect();
            match crate::rtc::accept(hub, &o.sdp, if name.is_empty() { "Téléphone".into() } else { name }) {
                Ok(sdp) => ("200 OK", "application/sdp", sdp.into_bytes()),
                Err(e) => { eprintln!("offre refusée : {e}"); ("500 Internal Server Error", "text/plain; charset=utf-8", format!("Le PC a refusé la connexion : {e}").into_bytes()) }
            }
        }
        _ => ("404 Not Found", "text/plain; charset=utf-8", "Introuvable.".into()),
    }
}

fn serve(hub: &Arc<Hub>, cfg: Arc<rustls::ServerConfig>, mut tcp: TcpStream) -> std::io::Result<()> {
    tcp.set_read_timeout(Some(Duration::from_secs(8)))?;
    tcp.set_write_timeout(Some(Duration::from_secs(8)))?;
    tcp.set_nodelay(true)?;
    // Une adresse tapée sans « https » : on renvoie vers la bonne.
    let mut b = [0u8; 1];
    if tcp.peek(&mut b)? == 1 && b[0] != 0x16 {
        let host = tcp.local_addr()?;
        read(&mut tcp);
        return write!(tcp, "HTTP/1.1 301 Moved Permanently\r\nLocation: https://{host}/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    }
    let mut conn = rustls::ServerConnection::new(cfg).map_err(std::io::Error::other)?;
    let mut s = rustls::Stream::new(&mut conn, &mut tcp);
    let Some(r) = read(&mut s) else { return Ok(()) };
    let (code, kind, body) = answer(hub, &r);
    write!(s, "HTTP/1.1 {code}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nCache-Control: {}\r\nX-Content-Type-Options: nosniff\r\nX-Frame-Options: DENY\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n\r\n", body.len(), if kind == "font/woff2" { "max-age=604800" } else { "no-store" })?;
    s.write_all(&body)?;
    s.conn.send_close_notify();
    s.flush()
}
