//! Priorité des fils qui portent l'image : sans elle, un jeu ou une compilation sur le PC la fait saccader.
use std::sync::{Mutex, mpsc::{Sender, channel}};

const NICE: i32 = -11;

/// Fait passer le fil courant devant les programmes ordinaires. Les fils qu'il lancera en hériteront.
pub fn monter() {
    let tid = unsafe { libc::gettid() };
    if unsafe { libc::setpriority(libc::PRIO_PROCESS, tid as _, NICE) } == 0 { return }
    // Le système réserve ce droit ; rtkit, le service dont se sert déjà PipeWire, l'accorde aux applications du bureau.
    // Il répond parfois lentement : la demande part d'un autre fil.
    static ASK: Mutex<Option<Sender<i32>>> = Mutex::new(None);
    let mut ask = ASK.lock().unwrap();
    if ask.as_ref().is_some_and(|a| a.send(tid).is_ok()) { return }
    let (tx, rx) = channel();
    let _ = tx.send(tid);
    *ask = Some(tx);
    std::thread::spawn(move || {
        let bus = zbus::blocking::Connection::system();
        for tid in rx {
            let r = bus.as_ref().map_err(|e| e.to_string()).and_then(|b| {
                b.call_method(Some("org.freedesktop.RealtimeKit1"), "/org/freedesktop/RealtimeKit1", Some("org.freedesktop.RealtimeKit1"), "MakeThreadHighPriority", &(tid as u64, NICE)).map_err(|e| e.to_string())
            });
            static ONCE: std::sync::Once = std::sync::Once::new();
            if let Err(e) = r { ONCE.call_once(|| eprintln!("priorité refusée, l'image peut saccader si le PC est chargé : {e}")) }
        }
    });
}
