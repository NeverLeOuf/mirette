//! Caméra virtuelle PipeWire : aucun module noyau, visible dès le lancement.
//! Chaque image reçue déclenche le graphe : pas d'horloge, donc pas d'attente.
use crate::hub::Hub;
use pipewire as pw;
use pw::spa::{self, pod::{ChoiceValue, Object, Pod, Property, PropertyFlags, Value, serialize::PodSerializer}, utils::{Choice, ChoiceEnum, ChoiceFlags, Direction, Fraction, Id, Rectangle}};
use std::{cell::RefCell, collections::HashMap, rc::Rc, sync::Arc, time::{Duration, Instant}};

const SIZES: [(u32, u32); 3] = [(1920, 1080), (1280, 720), (640, 360)];

fn prop(key: u32, value: Value) -> Property {
    Property { key, flags: PropertyFlags::empty(), value }
}
fn pod(type_: u32, id: u32, properties: Vec<Property>) -> Vec<u8> {
    PodSerializer::serialize(std::io::Cursor::new(vec![]), &Value::Object(Object { type_, id, properties })).unwrap().0.into_inner()
}
fn format((width, height): (u32, u32), fps: u32) -> Vec<u8> {
    use spa::sys::*;
    let id = |v: u32| Value::Id(Id(v));
    pod(SPA_TYPE_OBJECT_Format, SPA_PARAM_EnumFormat, vec![
        prop(SPA_FORMAT_mediaType, id(SPA_MEDIA_TYPE_video)),
        prop(SPA_FORMAT_mediaSubtype, id(SPA_MEDIA_SUBTYPE_raw)),
        prop(SPA_FORMAT_VIDEO_format, id(SPA_VIDEO_FORMAT_YUY2)),
        prop(SPA_FORMAT_VIDEO_size, Value::Rectangle(Rectangle { width, height })),
        prop(SPA_FORMAT_VIDEO_framerate, Value::Fraction(Fraction { num: fps, denom: 1 })),
        prop(SPA_FORMAT_VIDEO_colorRange, id(SPA_VIDEO_COLOR_RANGE_16_235)),
        prop(SPA_FORMAT_VIDEO_colorMatrix, id(SPA_VIDEO_COLOR_MATRIX_BT709)),
    ])
}

pub fn start(hub: Arc<Hub>) {
    std::thread::Builder::new().name("pipewire".into()).spawn(move || loop {
        if let Err(e) = run(&hub) { eprintln!("pipewire : {e}") }
        *hub.pw_tx.lock().unwrap() = None;
        hub.update(|s| { s.pw_live = false; s.pw_size = None; s.apps.clear() });
        std::thread::sleep(Duration::from_secs(2));
    }).unwrap();
}

fn run(hub: &Arc<Hub>) -> Result<(), pw::Error> {
    crate::rang::monter();
    pw::init();
    let ml = pw::main_loop::MainLoopRc::new(None)?;
    let ctx = pw::context::ContextRc::new(&ml, None)?;
    let core = ctx.connect_rc(None)?;
    let quit = ml.clone();
    let _core = core.add_listener_local().error(move |id, _, _, m| { if id == 0 { eprintln!("pipewire : {m}"); quit.quit() } }).register();
    let stream = pw::stream::StreamRc::new(core.clone(), "mirette", pw::properties::properties! {
        *pw::keys::NODE_NAME => "mirette",
        *pw::keys::NODE_DESCRIPTION => "Mirette",
        *pw::keys::NODE_NICK => "Mirette",
        *pw::keys::MEDIA_CLASS => "Video/Source",
        *pw::keys::MEDIA_TYPE => "Video",
        *pw::keys::MEDIA_CATEGORY => "Capture",
        *pw::keys::MEDIA_ROLE => "Camera",
    })?;

    let last = Rc::new(RefCell::new(Instant::now()));
    let (h, l) = (hub.clone(), last.clone());
    let _stream = stream.add_local_listener_with_user_data(SIZES[0])
        .state_changed({ let h = hub.clone(); move |_, _, _, new| { let on = matches!(new, pw::stream::StreamState::Streaming); h.update(|s| s.pw_live = on) } })
        .param_changed({ let h = hub.clone(); move |s, size, id, param| {
            let (Some(p), true) = (param, id == spa::sys::SPA_PARAM_Format) else { return };
            let mut i = spa::param::video::VideoInfoRaw::default();
            if i.parse(p).is_err() { return }
            *size = (i.size().width, i.size().height);
            h.update(|s| s.pw_size = Some(*size));
            let stride = size.0 as i32 * 2;
            let b = pod(spa::sys::SPA_TYPE_OBJECT_ParamBuffers, spa::sys::SPA_PARAM_Buffers, vec![
                prop(spa::sys::SPA_PARAM_BUFFERS_buffers, Value::Choice(ChoiceValue::Int(Choice(ChoiceFlags::empty(), ChoiceEnum::Range { default: 4, min: 2, max: 8 })))),
                prop(spa::sys::SPA_PARAM_BUFFERS_blocks, Value::Int(1)),
                prop(spa::sys::SPA_PARAM_BUFFERS_size, Value::Int(stride * size.1 as i32)),
                prop(spa::sys::SPA_PARAM_BUFFERS_stride, Value::Int(stride)),
            ]);
            let _ = s.update_params(&mut [Pod::from_bytes(&b).unwrap()]);
        } })
        .process(move |s, &mut (w, hh)| {
            let Some(mut b) = s.dequeue_buffer() else { return };
            let Some(d) = b.datas_mut().first_mut() else { return };
            let n = (w * hh * 2) as usize;
            let ok = d.data().is_some_and(|m| m.len() >= n && { h.render(&mut m[..n], w, hh); true });
            let c = d.chunk_mut();
            *c.offset_mut() = 0;
            *c.stride_mut() = w as i32 * 2;
            *c.size_mut() = if ok { n as u32 } else { 0 };
            *l.borrow_mut() = Instant::now();
        })
        .register()?;

    let blobs: Vec<Vec<u8>> = SIZES.iter().flat_map(|s| [30, 60].map(|f| format(*s, f))).collect();
    let mut params: Vec<&Pod> = blobs.iter().map(|b| Pod::from_bytes(b).unwrap()).collect();
    stream.connect(Direction::Output, None, pw::stream::StreamFlags::MAP_BUFFERS | pw::stream::StreamFlags::DRIVER, &mut params)?;

    let (tx, rx) = pw::channel::channel();
    let (s, h) = (stream.clone(), hub.clone());
    let _rx = rx.attach(ml.loop_(), move |()| if h.get().pw_live { let _ = s.trigger_process(); });
    *hub.pw_tx.lock().unwrap() = Some(tx);

    // Sans nouvelle image (attente, pause), on répète la dernière pour que l'appel ne coupe pas.
    let (s, h) = (stream.clone(), hub.clone());
    let timer = ml.loop_().add_timer(move |_| if h.get().pw_live && last.borrow().elapsed() > Duration::from_millis(150) { let _ = s.trigger_process(); });
    timer.update_timer(Some(Duration::from_millis(100)), Some(Duration::from_millis(100)));

    // Qui regarde ? Les liens du graphe donnent le nom de l'application.
    #[derive(Default)]
    struct Graph { clients: HashMap<u32, String>, nodes: HashMap<u32, (Option<u32>, String)>, links: HashMap<u32, (u32, u32)> }
    let g = Rc::new(RefCell::new(Graph::default()));
    let show: Rc<dyn Fn()> = { let (g, s, h) = (g.clone(), stream.clone(), hub.clone()); Rc::new(move || {
        let g = g.borrow();
        let me = s.node_id();
        let mut v: Vec<String> = g.links.values().filter(|l| l.0 == me).filter_map(|l| g.nodes.get(&l.1)).map(|(c, n)| c.and_then(|c| g.clients.get(&c)).unwrap_or(n).clone()).collect();
        v.sort();
        v.dedup();
        if h.get().apps != v { h.update(|s| s.apps = v) }
    }) };
    let reg = core.get_registry_rc()?;
    let _reg = reg.add_listener_local().global({ let (g, show) = (g.clone(), show.clone()); move |o| {
        let Some(p) = o.props else { return };
        let num = |k: &str| p.get(k).and_then(|v| v.parse::<u32>().ok());
        match o.type_ {
            pw::types::ObjectType::Client => { if let Some(n) = p.get("application.name") { g.borrow_mut().clients.insert(o.id, n.into()); } }
            pw::types::ObjectType::Node => { g.borrow_mut().nodes.insert(o.id, (num("client.id"), p.get("node.description").or(p.get("node.name")).unwrap_or("une application").into())); }
            pw::types::ObjectType::Link => { if let (Some(a), Some(b)) = (num("link.output.node"), num("link.input.node")) { g.borrow_mut().links.insert(o.id, (a, b)); show() } }
            _ => {}
        }
    } }).global_remove(move |id| {
        let gone = { let mut g = g.borrow_mut(); g.clients.remove(&id); g.nodes.remove(&id); g.links.remove(&id).is_some() };
        if gone { show() }
    }).register();
    ml.run();
    Ok(())
}
