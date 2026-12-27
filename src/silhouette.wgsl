// Les quelques calculs dont le modèle de silhouette a besoin. Quatre canaux par case, rangés plan après plan.

struct Op {
  src: vec4u,    // largeur, hauteur, groupes de quatre canaux
  to: vec4u,
  k: u32,         // côté du noyau
  stride: u32,
  pad: vec2u,
  act: u32,       // 0 rien, 1 relu, 2 hardswish, 3 sigmoïde
  mode: u32,      // réunion : 0 somme, 1 produit
  bias: u32,      // place des décalages dans les poids
  rest: u32,
}
@group(0) @binding(0) var<uniform> op: Op;
@group(0) @binding(1) var<storage, read> a: array<vec4f>;
@group(0) @binding(2) var<storage, read> b: array<vec4f>;
@group(0) @binding(3) var<storage, read_write> o: array<vec4f>;

fn act(v: vec4f) -> vec4f {
  switch op.act {
    case 1u: { return max(v, vec4f(0.0)); }
    case 2u: { return v * clamp(v / 6.0 + 0.5, vec4f(0.0), vec4f(1.0)); }
    case 3u: { return 1.0 / (1.0 + exp(-v)); }
    default: { return v; }
  }
}
fn place(id: vec3u) -> u32 { return (id.z * op.to.y + id.y) * op.to.x + id.x; }

/// Convolution ordinaire : chaque sortie voit tous les canaux.
@compute @workgroup_size(8, 8)
fn conv(@builtin(global_invocation_id) id: vec3u) {
  if any(id >= op.to.xyz) { return; }
  var s = b[op.bias + id.z];
  var w = id.z * op.src.z * op.k * op.k * 4u;
  let corner = vec2i(id.xy * op.stride) - vec2i(op.pad);
  for (var c = 0u; c < op.src.z; c++) {
    for (var y = 0u; y < op.k; y++) { for (var x = 0u; x < op.k; x++) {
      let p = corner + vec2i(vec2u(x, y));
      if all(p >= vec2i(0)) && all(p < vec2i(op.src.xy)) {
        let v = a[(c * op.src.y + u32(p.y)) * op.src.x + u32(p.x)];
        s += b[w] * v.x + b[w + 1u] * v.y + b[w + 2u] * v.z + b[w + 3u] * v.w;
      }
      w += 4u;
    } }
  }
  o[place(id)] = act(s);
}

/// Convolution canal par canal.
@compute @workgroup_size(8, 8)
fn depth(@builtin(global_invocation_id) id: vec3u) {
  if any(id >= op.to.xyz) { return; }
  var s = b[op.bias + id.z];
  var w = id.z * op.k * op.k;
  let corner = vec2i(id.xy * op.stride) - vec2i(op.pad);
  for (var y = 0u; y < op.k; y++) { for (var x = 0u; x < op.k; x++) {
    let p = corner + vec2i(vec2u(x, y));
    if all(p >= vec2i(0)) && all(p < vec2i(op.src.xy)) { s += b[w] * a[(id.z * op.src.y + u32(p.y)) * op.src.x + u32(p.x)]; }
    w++;
  } }
  o[place(id)] = act(s);
}

/// Moyenne de chaque canal. Les 64 fils d'un groupe se partagent l'image.
var<workgroup> part: array<vec4f, 64>;
@compute @workgroup_size(64)
fn mean(@builtin(workgroup_id) g: vec3u, @builtin(local_invocation_index) me: u32) {
  let n = op.src.x * op.src.y;
  var s = vec4f(0.0);
  for (var i = me; i < n; i += 64u) { s += a[g.x * n + i]; }
  part[me] = s;
  workgroupBarrier();
  if me == 0u {
    for (var i = 1u; i < 64u; i++) { s += part[i]; }
    o[g.x] = s / f32(n);
  }
}

/// Somme ou produit ; `b` peut n'avoir qu'une valeur par canal.
@compute @workgroup_size(8, 8)
fn join(@builtin(global_invocation_id) id: vec3u) {
  if any(id >= op.to.xyz) { return; }
  let i = place(id);
  let v = b[select(i, id.z, op.rest == 1u)];
  o[i] = select(a[i] + v, a[i] * v, op.mode == 1u);
}

/// Étirement.
@compute @workgroup_size(8, 8)
fn stretch(@builtin(global_invocation_id) id: vec3u) {
  if any(id >= op.to.xyz) { return; }
  let top = vec2f(op.src.xy - 1u);
  let p = clamp((vec2f(id.xy) + 0.5) * vec2f(op.src.xy) / vec2f(op.to.xy) - 0.5, vec2f(0.0), top);
  let i = vec2u(p);
  let j = min(i + 1u, op.src.xy - 1u);
  let f = fract(p);
  let z = id.z * op.src.y;
  let up = mix(a[(z + i.y) * op.src.x + i.x], a[(z + i.y) * op.src.x + j.x], f.x);
  let down = mix(a[(z + j.y) * op.src.x + i.x], a[(z + j.y) * op.src.x + j.x], f.x);
  o[place(id)] = mix(up, down, f.y);
}

// Entrée : l'image réduite, en rouge, vert et bleu.
@group(0) @binding(4) var image: texture_2d<f32>;
@group(0) @binding(5) var smooth_: sampler;
@compute @workgroup_size(8, 8)
fn look(@builtin(global_invocation_id) id: vec3u) {
  if any(id >= op.to.xyz) { return; }
  var c = vec3f(0.0);
  for (var i = 0u; i < 16u; i++) {
    let q = (vec2f(id.xy) + (vec2f(vec2u(i & 3u, i >> 2u)) + 0.5) / 4.0) / vec2f(op.to.xy);
    c += textureSampleLevel(image, smooth_, q, 0.0).rgb / 16.0;
  }
  let y = (c.x * 255.0 - 16.0) / 219.0;
  let u = (c.y * 255.0 - 128.0) / 224.0;
  let v = (c.z * 255.0 - 128.0) / 224.0;
  o[place(id)] = vec4f(clamp(vec3f(y + 1.5748 * v, y - 0.1873 * u - 0.4681 * v, y + 1.8556 * u), vec3f(0.0), vec3f(1.0)), 0.0);
}

// Sortie : la silhouette, lissée d'une image à l'autre.
@group(0) @binding(6) var<storage, read_write> memory: array<f32>;
@group(0) @binding(7) var mask: texture_storage_2d<rgba8unorm, write>;
@group(0) @binding(8) var<uniform> restart: vec4u;
@compute @workgroup_size(8, 8)
fn finish(@builtin(global_invocation_id) id: vec3u) {
  if any(id.xy >= op.to.xy) { return; }
  let p = id.xy / 2u;
  let corner = (id.y & 1u) * 2u + (id.x & 1u);
  var s = b[op.bias].x;
  for (var c = 0u; c < op.src.z; c++) { s += dot(b[c * 4u + corner], a[(c * op.src.y + p.y) * op.src.x + p.x]); }
  let now = 1.0 / (1.0 + exp(-s));
  let i = id.y * op.to.x + id.x;
  var m = memory[i];
  // Un bord hésitant bouge doucement, un vrai mouvement passe tout de suite.
  let d = now - m;
  if restart.x == 1u { m = now; } else { m += d * min(0.35 + abs(d), 1.0); }
  memory[i] = m;
  textureStore(mask, id.xy, vec4f(smoothstep(0.3, 0.8, m), 0.0, 0.0, 1.0));
}
