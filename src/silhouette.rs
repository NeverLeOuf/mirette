//! Le modèle de silhouette (`assets/silhouette.onnx`) sur la carte graphique.
//! Le fichier est lu une fois et traduit en une suite de calculs ; seules les opérations dont il se sert existent.
use std::collections::HashMap;
use tract_onnx::{pb::{ModelProto, NodeProto, TensorProto}, prelude::Framework};
use crate::gpu::filled;

pub const MW: u32 = 256;
pub const MH: u32 = 144;

#[repr(C)]
#[derive(Clone, Copy, Default, bytemuck::Pod, bytemuck::Zeroable)]
struct Op { from: [u32; 4], to: [u32; 4], k: u32, stride: u32, pad: [u32; 2], act: u32, mode: u32, bias: u32, rest: u32 }

/// Un résultat intermédiaire : largeur, hauteur, groupes de quatre canaux.
#[derive(Clone)]
struct Map { at: [u32; 4], buf: wgpu::Buffer }

struct Step { pipe: usize, bind: wgpu::BindGroup, size: [u32; 3] }

pub struct Net {
    pipes: Vec<wgpu::ComputePipeline>,
    steps: Vec<Step>,
    input: (Op, wgpu::Buffer, wgpu::Buffer),
    restart: wgpu::Buffer,
    pub mask: wgpu::TextureView,
    #[cfg(test)]
    pub memory: wgpu::Buffer,
}

const ENTRIES: [&str; 7] = ["conv", "depth", "mean", "join", "stretch", "finish", "look"];

fn floats(t: &TensorProto) -> Vec<f32> {
    if t.float_data.is_empty() { t.raw_data.chunks_exact(4).map(|b| f32::from_le_bytes(b.try_into().unwrap())).collect() } else { t.float_data.clone() }
}
fn ints(t: &TensorProto) -> Vec<i64> {
    if t.int64_data.is_empty() { t.raw_data.chunks_exact(8).map(|b| i64::from_le_bytes(b.try_into().unwrap())).collect() } else { t.int64_data.clone() }
}
fn attr<'a>(n: &'a NodeProto, name: &str) -> &'a [i64] {
    n.attribute.iter().find(|a| a.name == name).map_or(&[], |a| &a.ints)
}

impl Net {
    pub fn new(dev: &wgpu::Device, queue: &wgpu::Queue) -> Result<Net, String> {
        let model: ModelProto = tract_onnx::onnx().proto_model_for_read(&mut &include_bytes!("../assets/silhouette.onnx")[..]).map_err(|e| e.to_string())?;
        let g = model.graph.ok_or("modèle vide")?;
        let mut consts: HashMap<&str, &TensorProto> = g.initializer.iter().map(|t| (t.name.as_str(), t)).collect();
        for n in &g.node {
            if n.op_type == "Constant" { if let (Some(o), Some(t)) = (n.output.first(), n.attribute.first().and_then(|a| a.t.as_ref())) { consts.insert(o, t); } }
        }
        let module = dev.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("silhouette"), source: wgpu::ShaderSource::Wgsl(include_str!("silhouette.wgsl").into()) });
        let pipes: Vec<_> = ENTRIES.iter().map(|e| crate::gpu::pipeline(dev, &module, e)).collect();
        let store = |n: u32| dev.create_buffer(&wgpu::BufferDescriptor { label: None, size: n as u64 * 16, usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC, mapped_at_creation: false });
        let uniform = |op: &Op| filled(dev, queue, bytemuck::bytes_of(op), wgpu::BufferUsages::UNIFORM);
        let weights = |v: &[f32]| filled(dev, queue, bytemuck::cast_slice(v), wgpu::BufferUsages::STORAGE);
        let map = |w: u32, h: u32, c: u32| Map { at: [w, h, c, 0], buf: store(w * h * c) };

        let first = map(MW, MH, 1);
        let input = (Op { to: first.at, ..Default::default() }, uniform(&Op { to: first.at, ..Default::default() }), first.buf.clone());
        let mut maps: HashMap<&str, Map> = HashMap::from([(g.input.first().ok_or("modèle sans entrée")?.name.as_str(), first)]);
        let restart = dev.create_buffer(&wgpu::BufferDescriptor { label: None, size: 16, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        let memory = dev.create_buffer(&wgpu::BufferDescriptor { label: None, size: (MW * MH * 4) as u64, usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC, mapped_at_creation: false });
        let mask = crate::gpu::texture(dev, MW, MH, wgpu::TextureFormat::Rgba8Unorm, true);
        let mut steps = vec![];
        let mut done = false;

        for (i, n) in g.node.iter().enumerate() {
            let get = |k: usize| n.input.get(k).and_then(|x| maps.get(x.as_str())).cloned().ok_or_else(|| format!("{} : entrée {k} inconnue", n.name));
            let fixed = |k: usize| n.input.get(k).and_then(|x| consts.get(x.as_str())).copied().ok_or_else(|| format!("{} : constante {k} inconnue", n.name));
            let mut out = n.output.first().ok_or("opération sans sortie")?.as_str();
            // Une activation qui suit une convolution se fait dans le même passage.
            let mut act = 0;
            if n.op_type == "Conv" || n.op_type == "ConvTranspose" {
                let mut users = g.node[i + 1..].iter().filter(|m| m.input.iter().any(|x| x == out));
                if let (Some(m), None) = (users.next(), users.next()) {
                    act = match m.op_type.as_str() { "Relu" => 1, "HardSwish" => 2, "Sigmoid" => 3, _ => 0 };
                    if act > 0 { out = &m.output[0] }
                }
            }
            let mut push = |entry: &str, op: Op, a: &Map, b: Option<&wgpu::Buffer>, o: &wgpu::Buffer, size: [u32; 3]| {
                let pipe = ENTRIES.iter().position(|e| *e == entry).unwrap();
                let u = uniform(&op);
                let mut e = vec![(0, u.as_entire_binding()), (1, a.buf.as_entire_binding())];
                if let Some(b) = b { e.push((2, b.as_entire_binding())) }
                if entry == "finish" { e.extend([(6, memory.as_entire_binding()), (7, wgpu::BindingResource::TextureView(&mask)), (8, restart.as_entire_binding())]) } else { e.push((3, o.as_entire_binding())) }
                steps.push(Step { pipe, bind: crate::gpu::bind(dev, &pipes[pipe], &e), size });
            };
            let tiles = |m: &Map| [m.at[0].div_ceil(8), m.at[1].div_ceil(8), m.at[2]];
            match n.op_type.as_str() {
                "Conv" => {
                    let a = get(0)?;
                    let (w, bias) = (fixed(1)?, floats(fixed(2)?));
                    let d: Vec<usize> = w.dims.iter().map(|d| *d as usize).collect();
                    let [oc, ic, k, k2] = d[..] else { return Err(format!("{} : noyau inattendu", n.name)) };
                    let group = n.attribute.iter().find(|a| a.name == "group").map_or(1, |a| a.i as usize);
                    let (pads, strides) = (attr(n, "pads"), attr(n, "strides"));
                    if k != k2 || oc % 4 != 0 || pads.len() != 4 || strides.len() != 2 || strides[0] != strides[1] || attr(n, "dilations").iter().any(|d| *d != 1) || !(group == 1 || group == oc && ic == 1) { return Err(format!("{} : convolution non prévue", n.name)) }
                    let s = strides[0] as u32;
                    let size = |n: u32, p: i64| (n + p as u32 - k as u32) / s + 1;
                    let o = map(size(a.at[0], pads[1] + pads[3]), size(a.at[1], pads[0] + pads[2]), oc as u32 / 4);
                    let src = floats(w);
                    let mut v = if group == 1 {
                        let i4 = ic.div_ceil(4);
                        if i4 != a.at[2] as usize { return Err(format!("{} : canaux inattendus", n.name)) }
                        let mut v = vec![0f32; oc * i4 * 4 * k * k];
                        for (j, x) in src.iter().enumerate() {
                            let (q, i, o) = (j % (k * k), j / (k * k) % ic, j / (k * k) / ic);
                            v[(((o / 4 * i4 + i / 4) * k * k + q) * 4 + i % 4) * 4 + o % 4] = *x;
                        }
                        v
                    } else {
                        let mut v = vec![0f32; oc * k * k];
                        for (j, x) in src.iter().enumerate() { let (q, o) = (j % (k * k), j / (k * k)); v[(o / 4 * k * k + q) * 4 + o % 4] = *x }
                        v
                    };
                    let op = Op { from: a.at, to: o.at, k: k as u32, stride: s, pad: [pads[1] as u32, pads[0] as u32], act, bias: v.len() as u32 / 4, ..Default::default() };
                    v.extend(bias);
                    push(if group == 1 { "conv" } else { "depth" }, op, &a, Some(&weights(&v)), &o.buf, tiles(&o));
                    maps.insert(out, o);
                }
                "ReduceMean" => {
                    let a = get(0)?;
                    let o = map(1, 1, a.at[2]);
                    push("mean", Op { from: a.at, to: o.at, ..Default::default() }, &a, None, &o.buf, [a.at[2], 1, 1]);
                    maps.insert(out, o);
                }
                "Add" | "Mul" => {
                    let (a, b) = (get(0)?, get(1)?);
                    let one = b.at[..2] == [1, 1];
                    if a.at[2] != b.at[2] || !one && a.at != b.at { return Err(format!("{} : tailles inattendues", n.name)) }
                    let o = map(a.at[0], a.at[1], a.at[2]);
                    push("join", Op { from: a.at, to: o.at, mode: (n.op_type == "Mul") as u32, rest: one as u32, ..Default::default() }, &a, Some(&b.buf), &o.buf, tiles(&o));
                    maps.insert(out, o);
                }
                "Resize" => {
                    let a = get(0)?;
                    // La taille voulue est la constante ajoutée derrière le nombre de canaux.
                    let to = g.node.iter().find(|m| m.output.first() == n.input.get(3)).and_then(|m| m.input.get(1)).and_then(|c| consts.get(c.as_str())).map(|t| ints(t)).filter(|t| t.len() == 2).ok_or("taille d'étirement inconnue")?;
                    let o = map(to[1] as u32, to[0] as u32, a.at[2]);
                    push("stretch", Op { from: a.at, to: o.at, ..Default::default() }, &a, None, &o.buf, tiles(&o));
                    maps.insert(out, o);
                }
                "ConvTranspose" => {
                    let a = get(0)?;
                    if act != 3 || fixed(1)?.dims != [a.at[2] as i64 * 4, 1, 2, 2] || attr(n, "strides") != [2, 2] || [a.at[0] * 2, a.at[1] * 2] != [MW, MH] { return Err("sortie du modèle inattendue".into()) }
                    let src = floats(fixed(1)?);
                    let mut v = vec![0f32; src.len()];
                    for (j, x) in src.iter().enumerate() { let (q, c) = (j % 4, j / 4); v[(c / 4 * 4 + q) * 4 + c % 4] = *x }
                    let op = Op { from: a.at, to: [MW, MH, 1, 0], bias: v.len() as u32 / 4, ..Default::default() };
                    v.extend([floats(fixed(2)?)[0], 0.0, 0.0, 0.0]);
                    push("finish", op, &a, Some(&weights(&v)), &a.buf, [MW / 8, MH / 8, 1]);
                    done = true;
                }
                "Relu" | "HardSwish" | "Sigmoid" if maps.contains_key(out) || done => {}
                "Constant" | "Shape" | "Slice" | "Concat" => {}
                t => return Err(format!("opération non prévue : {t}")),
            }
        }
        if !done { return Err("le modèle n'a pas de silhouette en sortie".into()) }
        Ok(Net { pipes, steps, input, restart, mask, #[cfg(test)] memory })
    }

    #[cfg(test)]
    pub fn input(&self) -> &wgpu::Buffer { &self.input.2 }

    /// Cherche la personne dans l'image droite. `restart` oublie l'image précédente.
    pub fn run(&self, dev: &wgpu::Device, queue: &wgpu::Queue, pass: &mut wgpu::ComputePass, image: &wgpu::TextureView, sampler: &wgpu::Sampler, restart: bool) {
        queue.write_buffer(&self.restart, 0, bytemuck::bytes_of(&[restart as u32, 0, 0, 0]));
        let look = self.pipes.last().unwrap();
        let (op, uniform, out) = &self.input;
        pass.set_pipeline(look);
        pass.set_bind_group(0, &crate::gpu::bind(dev, look, &[(0, uniform.as_entire_binding()), (3, out.as_entire_binding()), (4, wgpu::BindingResource::TextureView(image)), (5, wgpu::BindingResource::Sampler(sampler))]), &[]);
        pass.dispatch_workgroups(op.to[0].div_ceil(8), op.to[1].div_ceil(8), 1);
        for s in &self.steps {
            pass.set_pipeline(&self.pipes[s.pipe]);
            pass.set_bind_group(0, &s.bind, &[]);
            pass.dispatch_workgroups(s.size[0], s.size[1], s.size[2]);
        }
    }
}
