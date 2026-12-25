//! L'aperçu, dessiné par la carte graphique à partir de l'image YUY2 reçue par les applications.
//! Pleine définition, coins arrondis, aucune conversion par le processeur.
use crate::hub::Frame;
use eframe::{egui_glow, glow::{self, HasContext}};
use std::{sync::{Arc, Mutex}, time::Instant};

const VERTEX: &str = "
const vec2 P[4] = vec2[4](vec2(0.0, 0.0), vec2(1.0, 0.0), vec2(0.0, 1.0), vec2(1.0, 1.0));
out vec2 at;
void main() { at = P[gl_VertexID]; gl_Position = vec4(at.x * 2.0 - 1.0, 1.0 - at.y * 2.0, 0.0, 1.0); }";

// Une même image vue par deux textures : luminance pixel par pixel, couleur une fois sur deux. BT.709, échelle vidéo.
const FRAGMENT: &str = "
precision highp float;
uniform sampler2D luma, chroma;
uniform vec2 size;
uniform float radius;
in vec2 at;
out vec4 color;
void main() {
  vec2 q = 0.25 / size;
  float y = 0.25 * (texture(luma, at + q).r + texture(luma, at - q).r + texture(luma, at + vec2(q.x, -q.y)).r + texture(luma, at - vec2(q.x, -q.y)).r);
  vec2 c = texture(chroma, at).ga - 0.50196;
  y = (y - 0.062745) * 1.16438;
  vec3 rgb = clamp(vec3(y + 1.79274 * c.y, y - 0.21325 * c.x - 0.53291 * c.y, y + 2.11240 * c.x), 0.0, 1.0);
  vec2 d = abs(at - 0.5) * size - 0.5 * size + radius;
  float a = clamp(0.5 - (length(max(d, 0.0)) + min(max(d.x, d.y), 0.0) - radius), 0.0, 1.0);
  color = vec4(rgb * a, a);
}";

struct Gl { program: glow::Program, vao: glow::VertexArray, luma: glow::Texture, chroma: glow::Texture, shown: Option<Instant> }

impl Gl {
    fn new(gl: &glow::Context) -> Result<Gl, String> {
        let head = egui_glow::ShaderVersion::get(gl).version_declaration();
        unsafe {
            let program = gl.create_program()?;
            for (kind, src) in [(glow::VERTEX_SHADER, VERTEX), (glow::FRAGMENT_SHADER, FRAGMENT)] {
                let s = gl.create_shader(kind)?;
                gl.shader_source(s, &format!("{head}\n{src}"));
                gl.compile_shader(s);
                if !gl.get_shader_compile_status(s) { return Err(gl.get_shader_info_log(s)) }
                gl.attach_shader(program, s);
                gl.delete_shader(s);
            }
            gl.link_program(program);
            if !gl.get_program_link_status(program) { return Err(gl.get_program_info_log(program)) }
            let tex = || -> Result<glow::Texture, String> {
                let t = gl.create_texture()?;
                gl.bind_texture(glow::TEXTURE_2D, Some(t));
                for (k, v) in [(glow::TEXTURE_MIN_FILTER, glow::LINEAR), (glow::TEXTURE_MAG_FILTER, glow::LINEAR), (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE), (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE)] {
                    gl.tex_parameter_i32(glow::TEXTURE_2D, k, v as i32);
                }
                Ok(t)
            };
            Ok(Gl { program, vao: gl.create_vertex_array()?, luma: tex()?, chroma: tex()?, shown: None })
        }
    }
    fn draw(&mut self, gl: &glow::Context, f: &Frame, size: [f32; 2], radius: f32) {
        let fresh = self.shown.replace(f.at) != Some(f.at);
        unsafe {
            gl.use_program(Some(self.program));
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
            for (unit, name, tex, inner, w, format) in [(0, "luma", self.luma, glow::RG8, f.w, glow::RG), (1, "chroma", self.chroma, glow::RGBA8, f.w / 2, glow::RGBA)] {
                gl.active_texture(glow::TEXTURE0 + unit);
                gl.bind_texture(glow::TEXTURE_2D, Some(tex));
                if fresh { gl.tex_image_2d(glow::TEXTURE_2D, 0, inner as i32, w as i32, f.h as i32, 0, format, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(Some(&f.data))); }
                gl.uniform_1_i32(gl.get_uniform_location(self.program, name).as_ref(), unit as i32);
            }
            gl.uniform_2_f32(gl.get_uniform_location(self.program, "size").as_ref(), size[0], size[1]);
            gl.uniform_1_f32(gl.get_uniform_location(self.program, "radius").as_ref(), radius);
            gl.bind_vertex_array(Some(self.vao));
            gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
            gl.bind_vertex_array(None);
            gl.active_texture(glow::TEXTURE0);
        }
    }
}

/// `None` tant que rien n'a été dessiné, puis l'état graphique, ou l'erreur qui l'a empêché d'exister.
#[derive(Clone, Default)]
pub struct Screen(Arc<Mutex<Option<Result<Gl, ()>>>>);

impl Screen {
    pub fn paint(&self, p: &egui::Painter, rect: egui::Rect, frame: Arc<Frame>, radius: f32) {
        let me = self.0.clone();
        p.add(egui::PaintCallback { rect, callback: Arc::new(egui_glow::CallbackFn::new(move |info, painter| {
            let (gl, v) = (painter.gl(), info.viewport_in_pixels());
            let mut me = me.lock().unwrap();
            let state = me.get_or_insert_with(|| Gl::new(gl).map_err(|e| eprintln!("aperçu : {e}")));
            if let Ok(s) = state { s.draw(gl, &frame, [v.width_px as f32, v.height_px as f32], radius * info.pixels_per_point) }
        })) });
    }
    /// La fenêtre se ferme : la mémoire graphique est rendue.
    pub fn free(&self, gl: &glow::Context) {
        if let Some(Ok(s)) = self.0.lock().unwrap().take() {
            unsafe {
                gl.delete_program(s.program);
                gl.delete_vertex_array(s.vao);
                gl.delete_texture(s.luma);
                gl.delete_texture(s.chroma);
            }
        }
    }
}
