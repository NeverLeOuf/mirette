//! Petit serveur qui donne la page au téléphone et reçoit son offre WebRTC.
//! Le même port parle HTTP et HTTPS : en HTTP, seulement une page d'accueil qui prépare à l'avertissement du certificat.
use crate::{hub::{self, Hub, Step}};
use rustls::{pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject}, server::{ClientHello, ResolvesServerCert}, sign::CertifiedKey};
use std::{collections::HashMap, io::{Read, Write}, net::{IpAddr, TcpListener, TcpStream, UdpSocket}, sync::{Arc, Mutex, atomic::{AtomicUsize, Ordering}}, time::{Duration, Instant}};

const PAGE: &str = include_str!("../web/index.html");
const WELCOME: &str = include_str!("../web/bienvenue.html");
const ICON: &[u8] = include_bytes!("../assets/icone-180.png");
// Sans « start_url » : l'icône posée sur l'écran d'accueil garde l'adresse complète, clé comprise.
const MANIFEST: &str = r##"{"name":"Mirette","short_name":"Mirette","display":"standalone","background_color":"#0e1416","theme_color":"#0e1416","icons":[{"src":"/icon.png","sizes":"180x180","type":"image/png"}]}"##;

const DAY: Duration = Duration::from_secs(86400);
/// Safari refuse les certificats valables plus de 825 jours.
const VALID: u32 = 820;

/// Certificat d'un seul nom ou d'une seule adresse, gardé tel quel : le téléphone n'avertit qu'une fois pour chacun,
/// même quand le PC passe d'un réseau à l'autre.
fn cert(name: &str) -> Result<Arc<CertifiedKey>, String> {
    static LOCK: Mutex<()> = Mutex::new(());
    let _one = LOCK.lock().unwrap();
    let dir = hub::dir().join("certificats");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let (cp, kp) = (dir.join(format!("{name}.pem")), hub::dir().join("key.pem"));
    let load = || {
        let chain = vec![CertificateDer::from_pem_file(&cp).map_err(|e| e.to_string())?];
        let key = PrivateKeyDer::from_pem_file(&kp).map_err(|e| e.to_string())?;
        CertifiedKey::from_der(chain, key, &rustls::crypto::aws_lc_rs::default_provider()).map(Arc::new).map_err(|e| e.to_string())
    };
    let fresh = std::fs::metadata(&cp).and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|e| e < DAY * (VALID - 30)));
    if fresh { if let Ok(c) = load() { return Ok(c) } }
    let e = |e: rcgen::Error| e.to_string();
    let io = |e: std::io::Error| e.to_string();
    let key = match std::fs::read_to_string(&kp).ok().and_then(|k| rcgen::KeyPair::from_pem(&k).ok()) {
        Some(k) => k,
        None => { let k = rcgen::KeyPair::generate().map_err(e)?; hub::write_private(&kp, k.serialize_pem().as_bytes()).map_err(io)?; k }
    };
    let mut p = rcgen::CertificateParams::new(vec![name.to_string()]).map_err(e)?;
    p.distinguished_name.push(rcgen::DnType::CommonName, format!("Mirette ({name})"));
    p.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
    // Firefox refuse deux certificats du même auteur avec le même numéro, or rcgen le tire de la clé.
    p.serial_number = Some(rcgen::SerialNumber::from(u64::from_str_radix(&hub::random_token()[..15], 16).unwrap()));
    let now = std::time::SystemTime::now();
    p.not_before = (now - DAY).into();
    p.not_after = (now + DAY * (VALID - 1)).into();
    hub::write_private(&cp, p.self_signed(&key).map_err(e)?.pem().as_bytes()).map_err(io)?;
    load()
}

/// Le navigateur dit le nom qu'il demande, jamais l'adresse : sans nom, c'est l'adresse qu'il a jointe.
#[derive(Debug)]
struct Pick { ip: Arc<CertifiedKey>, host: Option<(String, Arc<CertifiedKey>)> }
impl ResolvesServerCert for Pick {
    fn resolve(&self, h: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        Some(self.host.as_ref().filter(|(n, _)| h.server_name().is_some_and(|s| s.eq_ignore_ascii_case(n))).map_or(&self.ip, |h| &h.1).clone())
    }
}

/// Réglages TLS de l'adresse jointe, gardés pour que le téléphone reprenne sa session sans refaire tous les échanges.
fn tls(ip: IpAddr, host: &str) -> Result<Arc<rustls::ServerConfig>, String> {
    type Cache = Mutex<HashMap<(IpAddr, String), (Instant, Arc<rustls::ServerConfig>)>>;
    static CACHE: std::sync::OnceLock<Cache> = std::sync::OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    let id = (ip, host.to_string());
    if let Some((t, c)) = cache.lock().unwrap().get(&id) { if t.elapsed() < DAY { return Ok(c.clone()) } }
    let host = if host.is_empty() { None } else { let n = format!("{host}.local"); let c = cert(&n)?; Some((n, c)) };
    let pick = Pick { ip: cert(&ip.to_string())?, host };
    let mut c = rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider())).with_safe_default_protocol_versions().map_err(|e| e.to_string())?.with_no_client_auth().with_cert_resolver(Arc::new(pick));
    c.alpn_protocols = vec![b"http/1.1".to_vec()];
    let c = Arc::new(c);
    cache.lock().unwrap().insert(id, (Instant::now(), c.clone()));
    Ok(c)
}

pub fn start(hub: Arc<Hub>) -> Result<(), String> {
    let want = hub.get().cfg.port;
    // Un autre programme peut tenir le port, en TCP ou en UDP : on prend le suivant plutôt que de ne pas démarrer.
    let l = (want..want.saturating_add(10)).find_map(|p| { UdpSocket::bind(("0.0.0.0", p)).ok()?; TcpListener::bind(("0.0.0.0", p)).ok() }).ok_or(format!("Les ports {want} et suivants sont pris."))?;
    hub.get().port = l.local_addr().map_err(|e| e.to_string())?.port();
    std::thread::Builder::new().name("https".into()).spawn(move || {
        static OPEN: AtomicUsize = AtomicUsize::new(0);
        for s in l.incoming().flatten() {
            if OPEN.load(Ordering::Relaxed) >= 32 { continue }
            OPEN.fetch_add(1, Ordering::Relaxed);
            let hub = hub.clone();
            std::thread::spawn(move || { if let Err(e) = serve(&hub, s) { if e.kind() == std::io::ErrorKind::Other { eprintln!("https : {e}") } } OPEN.fetch_sub(1, Ordering::Relaxed); });
        }
    }).unwrap();
    Ok(())
}

struct Req { method: String, path: String, body: Vec<u8> }

/// Lit une requête, bornée en taille et en durée. `b` garde ce qui a été reçu en trop.
fn read(s: &mut impl Read, b: &mut Vec<u8>) -> Option<Req> {
    let end = Instant::now() + Duration::from_secs(10);
    let mut t = [0u8; 4096];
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
    b.drain(..head + 4);
    while b.len() < len {
        let n = s.read(&mut t).ok()?;
        if n == 0 || Instant::now() > end { return None }
        b.extend_from_slice(&t[..n]);
    }
    let rest = b.split_off(len);
    let body = std::mem::replace(b, rest);
    Some(Req { method, path, body })
}

#[derive(serde::Deserialize)]
struct Offer { key: String, sdp: String, #[serde(default)] name: String }

fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0, |x, (a, b)| x | (a ^ b)) == 0
}

fn answer(hub: &Arc<Hub>, r: &Req) -> Reply {
    match (r.method.as_str(), r.path.as_str()) {
        ("GET", "/") => { hub.update(|s| { s.error.clear(); s.reach(Step::Page) }); ("200 OK", "text/html; charset=utf-8", PAGE.into()) }
        ("GET", "/ping") => ("200 OK", "text/plain", vec![]),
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

fn serve(hub: &Arc<Hub>, mut tcp: TcpStream) -> std::io::Result<()> {
    tcp.set_read_timeout(Some(Duration::from_secs(8)))?;
    tcp.set_write_timeout(Some(Duration::from_secs(8)))?;
    tcp.set_nodelay(true)?;
    let (ip, host) = (tcp.local_addr()?.ip(), hub.get().cfg.host.clone());
    let mut b = [0u8; 1];
    if tcp.peek(&mut b)? == 0 { return Ok(()) }
    if b[0] != 0x16 { return talk(&mut tcp, |r| plain(hub, r, &host)) }
    let mut conn = rustls::ServerConnection::new(tls(ip, &host).map_err(std::io::Error::other)?).map_err(std::io::Error::other)?;
    let mut s = rustls::Stream::new(&mut conn, &mut tcp);
    talk(&mut s, |r| answer(hub, r))?;
    s.conn.send_close_notify();
    s.flush()
}

type Reply = (&'static str, &'static str, Vec<u8>);

/// Répond aux demandes d'une même connexion : la page, puis l'offre, sans tout renégocier.
fn talk(s: &mut (impl Read + Write), mut f: impl FnMut(&Req) -> Reply) -> std::io::Result<()> {
    let mut rest = vec![];
    while let Some(r) = read(s, &mut rest) {
        // Après l'offre, on raccroche : au prochain changement d'adresse, le téléphone n'essaiera pas de réemployer une connexion morte.
        let last = r.path == "/offer";
        let (code, kind, body) = f(&r);
        // La sonde est la seule réponse qu'une autre origine peut lire ; elle ne dit rien.
        let open = if r.path == "/ping" { "Access-Control-Allow-Origin: *\r\n" } else { "" };
        let mut out = format!("HTTP/1.1 {code}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nCache-Control: no-store\r\n{open}X-Content-Type-Options: nosniff\r\nX-Frame-Options: DENY\r\nReferrer-Policy: no-referrer\r\nConnection: {}\r\n\r\n", body.len(), if last { "close" } else { "keep-alive" }).into_bytes();
        if r.method != "HEAD" { out.extend(body) }
        s.write_all(&out)?;
        s.flush()?;
        if last { break }
    }
    Ok(())
}

/// En clair, rien de secret : le jeton est dans le fragment de l'adresse, que le navigateur n'envoie pas.
fn plain(hub: &Hub, r: &Req, host: &str) -> Reply {
    match r.path.as_str() {
        "/ping" => ("200 OK", "text/plain", vec![]),
        "/icon.png" => ("200 OK", "image/png", ICON.into()),
        "/" => {
            hub.update(|s| { s.error.clear(); s.blocked = false; s.reach(Step::Found) });
            ("200 OK", "text/html; charset=utf-8", WELCOME.replace("{{NOM}}", &if host.is_empty() { String::new() } else { format!("{host}.local") }).into())
        }
        _ => ("404 Not Found", "text/plain; charset=utf-8", "Introuvable.".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Fake(std::io::Cursor<Vec<u8>>, Vec<u8>);
    impl Read for Fake { fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> { let n = b.len().min(7); self.0.read(&mut b[..n]) } }
    impl Write for Fake { fn write(&mut self, b: &[u8]) -> std::io::Result<usize> { self.1.write(b) } fn flush(&mut self) -> std::io::Result<()> { Ok(()) } }

    #[test]
    fn plusieurs_demandes_par_connexion() {
        let mut f = Fake(std::io::Cursor::new(b"POST /a HTTP/1.1\r\nContent-Length: 5\r\n\r\nhelloGET /ping?1 HTTP/1.1\r\n\r\n".to_vec()), vec![]);
        let mut seen = vec![];
        talk(&mut f, |r| { seen.push((r.path.clone(), r.body.clone())); ("200 OK", "text/plain", r.body.clone()) }).unwrap();
        assert_eq!(seen, [("/a".to_string(), b"hello".to_vec()), ("/ping".to_string(), vec![])]);
        let out = String::from_utf8(f.1).unwrap();
        assert_eq!(out.matches("HTTP/1.1 200 OK").count(), 2);
        assert_eq!(out.matches("Allow-Origin").count(), 1, "seule la sonde est lisible d'ailleurs");
    }
}
