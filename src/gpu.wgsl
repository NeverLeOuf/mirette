// Mise en forme de l'image par la carte graphique. Toutes les couleurs restent en Y, U, V (échelle vidéo, BT.709), de 0 à 1.

struct Job {
  rect: vec4f,    // zone occupée dans le cadre : x, y, largeur, hauteur
  crop: vec4f,    // zone à garder dans l'image du capteur
  size: vec2f,    // cadre
  turn: u32,      // 0 droite, 1 quart à droite, 2 demi-tour, 3 quart à gauche
  mirror: u32,
  full: u32,      // l'image reçue occupe 0 à 255
  split: u32,     // U et V dans deux textures
  back: u32,      // 0 rien, 1 flou, 2 image
  known: u32,     // la silhouette est connue
  glow: f32,
  sigma: f32,
  pad: vec2f,
}
@group(0) @binding(0) var<uniform> job: Job;
@group(0) @binding(1) var smooth_: sampler;
@group(0) @binding(2) var luma: texture_2d<f32>;
@group(0) @binding(3) var chroma: texture_2d<f32>;
@group(0) @binding(4) var chroma2: texture_2d<f32>;
@group(0) @binding(5) var image_out: texture_storage_2d<rgba8unorm, write>;

const BLACK = vec3f(16.0, 128.0, 128.0) / 255.0;

fn source(at: vec2f) -> vec3f {
  let size = vec2f(textureDimensions(luma));
  let p = clamp(at, job.crop.xy + 0.5, job.crop.xy + job.crop.zw - 0.5);
  let y = textureSampleLevel(luma, smooth_, p / size, 0.0).r;
  // En H.264, la couleur est prise au droit des colonnes paires, entre deux lignes.
  let c = vec2f(p.x * 0.5 + 0.25, p.y * 0.5) / vec2f(textureDimensions(chroma));
  var uv = textureSampleLevel(chroma, smooth_, c, 0.0).rg;
  if job.split == 1u { uv.y = textureSampleLevel(chroma2, smooth_, c, 0.0).r; }
  return vec3f(y, uv);
}

/// Recadre, redresse, retourne et met à l'échelle, en une fois.
@compute @workgroup_size(8, 8)
fn straighten(@builtin(global_invocation_id) id: vec3u) {
  if any(id.xy >= vec2u(job.size)) { return; }
  let p = vec2f(id.xy) + 0.5 - job.rect.xy;
  if any(p < vec2f(0.0)) || any(p > job.rect.zw) { textureStore(image_out, id.xy, vec4f(BLACK, 1.0)); return; }
  let side = job.turn == 1u || job.turn == 3u;
  let ratio = select(job.crop.zw, job.crop.wz, side) / job.rect.zw;
  let n = vec2u(clamp(ceil(ratio - 0.01), vec2f(1.0), vec2f(4.0)));
  var sum = vec3f(0.0);
  for (var j = 0u; j < n.y; j++) { for (var i = 0u; i < n.x; i++) {
    var q = (p - 0.5 + (vec2f(vec2u(i, j)) + 0.5) / vec2f(n)) / job.rect.zw;
    if job.mirror == 1u { q.x = 1.0 - q.x; }
    switch job.turn {
      case 1u: { q = vec2f(q.y, 1.0 - q.x); }
      case 2u: { q = 1.0 - q; }
      case 3u: { q = vec2f(1.0 - q.y, q.x); }
      default: {}
    }
    sum += source(job.crop.xy + q * job.crop.zw);
  } }
  var c = sum / f32(n.x * n.y);
  if job.full == 1u { c = vec3f((16.0 + 219.0 * c.x) / 255.0, (128.0 + (c.yz * 255.0 - 128.0) * 224.0 / 255.0) / 255.0); }
  textureStore(image_out, id.xy, vec4f(c, 1.0));
}

// Fond réduit au huitième. La personne n'y compte pas, sinon elle ferait un halo : chaque point porte son poids.
@group(0) @binding(6) var image: texture_2d<f32>;
@group(0) @binding(7) var mask: texture_2d<f32>;
@group(0) @binding(8) var small_out: texture_storage_2d<rgba16float, write>;
@group(0) @binding(9) var small: texture_2d<f32>;

fn person(uv: vec2f) -> f32 {
  if job.known == 0u { return select(0.0, 1.0, job.back == 0u); }
  return textureSampleLevel(mask, smooth_, uv, 0.0).r;
}

@compute @workgroup_size(8, 8)
fn reduce(@builtin(global_invocation_id) id: vec3u) {
  let size = textureDimensions(small_out);
  if any(id.xy >= size) { return; }
  var c = vec3f(0.0);
  for (var i = 0u; i < 16u; i++) {
    let q = (vec2f(id.xy) + (vec2f(vec2u(i & 3u, i >> 2u)) + 0.5) / 4.0) / vec2f(size);
    c += textureSampleLevel(image, smooth_, q, 0.0).rgb / 16.0;
  }
  let k = 1.002 - person((vec2f(id.xy) + 0.5) / vec2f(size));
  textureStore(small_out, id.xy, vec4f(c * k, k));
}

fn blur(id: vec2u, dir: vec2i) -> vec4f {
  let top = vec2i(textureDimensions(small)) - 1;
  let r = i32(ceil(job.sigma * 2.6));
  var sum = vec4f(0.0);
  var all = 0.0;
  for (var i = -r; i <= r; i++) {
    let w = exp(-f32(i * i) / (2.0 * job.sigma * job.sigma));
    sum += w * textureLoad(small, clamp(vec2i(id) + dir * i, vec2i(0), top), 0);
    all += w;
  }
  return sum / all;
}
@compute @workgroup_size(8, 8)
fn blur_x(@builtin(global_invocation_id) id: vec3u) {
  if any(id.xy >= textureDimensions(small_out)) { return; }
  textureStore(small_out, id.xy, blur(id.xy, vec2i(1, 0)));
}
@compute @workgroup_size(8, 8)
fn blur_y(@builtin(global_invocation_id) id: vec3u) {
  if any(id.xy >= textureDimensions(small_out)) { return; }
  let c = blur(id.xy, vec2i(0, 1));
  textureStore(small_out, id.xy, vec4f(c.rgb / c.a, 1.0));
}

// Une image par taille demandée, avec son propre rendu.
struct Wish {
  size: vec2u,
  plain: u32,     // aucun rendu
  gamma: f32,
  slope: f32,
  sat: f32,
  warm: f32,
  pad: f32,
}
@group(0) @binding(10) var<uniform> wish: Wish;
@group(0) @binding(11) var behind: texture_2d<f32>;
@group(0) @binding(12) var<storage, read_write> out: array<u32>;

/// Une couleur de l'image finale, sur 0..=255.
fn shade(at: vec2f) -> vec3f {
  let size = vec2f(wish.size);
  let n = vec2u(clamp(ceil(job.size / size - 0.01), vec2f(1.0), vec2f(4.0)));
  var c = vec3f(0.0);
  for (var j = 0u; j < n.y; j++) { for (var i = 0u; i < n.x; i++) {
    let uv = (at - 0.5 + (vec2f(vec2u(i, j)) + 0.5) / vec2f(n)) / size;
    var p = textureSampleLevel(image, smooth_, uv, 0.0).rgb;
    if job.back != 0u || (job.glow > 0.0 && job.known == 1u) {
      let m = person(uv);
      if job.glow > 0.0 {
        // Relève surtout les tons moyens, comme une lampe devant soi.
        let v = clamp((p.x * 255.0 - 16.0) / 219.0, 0.0, 1.0);
        p.x = mix(p.x, (16.0 + 219.0 * pow(v, 1.0 - 0.45 * job.glow)) / 255.0, m);
      }
      if job.back != 0u { p = mix(textureSampleLevel(behind, smooth_, uv, 0.0).rgb, p, m); }
    }
    c += p;
  } }
  c = c / f32(n.x * n.y) * 255.0;
  if wish.plain == 1u { return c; }
  let v = pow(clamp((c.x - 16.0) / 219.0, 0.0, 1.0), wish.gamma);
  let y = 16.0 + 219.0 * clamp((v - 0.5) * wish.slope + 0.5, 0.0, 1.0);
  let uv = clamp(128.0 + (c.yz - 128.0) * wish.sat + vec2f(-14.0, 11.0) * wish.warm, vec2f(16.0), vec2f(240.0));
  return vec3f(y, uv);
}
fn byte(v: f32) -> u32 { return u32(clamp(v + 0.5, 0.0, 255.0)); }

@compute @workgroup_size(8, 8)
fn yuy2(@builtin(global_invocation_id) id: vec3u) {
  let line = wish.size.x / 2u;
  if id.x >= line || id.y >= wish.size.y { return; }
  let p = vec2f(f32(id.x * 2u), f32(id.y)) + 0.5;
  let a = shade(p);
  let b = shade(p + vec2f(1.0, 0.0));
  out[id.y * line + id.x] = byte(a.x) | byte(a.y) << 8u | byte(b.x) << 16u | byte(a.z) << 24u;
}

@compute @workgroup_size(8, 8)
fn nv12(@builtin(global_invocation_id) id: vec3u) {
  let line = wish.size.x / 4u;
  let h = wish.size.y;
  if id.x >= line || id.y >= h + h / 2u { return; }
  let x = f32(id.x * 4u) + 0.5;
  var w = 0u;
  if id.y < h {
    for (var i = 0u; i < 4u; i++) { w |= byte(shade(vec2f(x + f32(i), f32(id.y) + 0.5)).x) << (8u * i); }
  } else {
    let y = f32((id.y - h) * 2u) + 1.0;
    let a = shade(vec2f(x, y));
    let b = shade(vec2f(x + 2.0, y));
    w = byte(a.y) | byte(a.z) << 8u | byte(b.y) << 16u | byte(b.z) << 24u;
  }
  out[id.y * line + id.x] = w;
}
