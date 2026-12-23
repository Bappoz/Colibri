//! Colibri in the browser: an orbiting viewer that can stop at each stage of
//! the frame.
//!
//! [`Viewer`] is plain Rust and holds everything worth testing. The functions
//! at the end of the file are the whole boundary with JavaScript: numbers in,
//! numbers out, and two buffers in the module's memory that the page fills or
//! reads. That needs no binding generator.

use std::cell::RefCell;

use colibri::Result;
use colibri::assets::{Assets, Mesh, Texture, TextureHandle, Vertex, spawn_gltf_bytes};
use colibri::ecs::Entity;
use colibri::math::Vec3d;
use colibri::render::{RenderOptions, RenderStats, Renderer};
use colibri::scene::{Camera, DirectionalLight, MeshRenderer, Scene, Transform};

/// Side of the shadow map. Small enough for one thread to redraw every frame.
const SHADOW_MAP_SIZE: usize = 768;
/// Side of the picture of what the light sees.
const LIGHT_VIEW_SIDE: usize = 192;
/// What a surface in shadow still receives.
const AMBIENT: f64 = 0.45;
/// Half the side of the floor, in multiples of the radius of the model.
const FLOOR_HALF: f64 = 1.15;
/// Tiles along each side of the floor.
const FLOOR_TILES: u32 = 10;
/// The two colors of the tiles, bright because the light only darkens them.
const TILE_COLORS: [u32; 2] = [0x00FF_FBEF, 0x00EB_E1CB];
/// How far from the center of the model the scene reaches, corners of the
/// floor included, in multiples of its radius.
const REACH: f64 = 1.9;
/// Radius that the camera fits at zoom 1, in the same unit.
const FRAMED: f64 = 1.22;
/// Color around the scene, the same as the page's background.
const BACKGROUND: u32 = 0x00E6_EBE3;
/// Lines of the wireframe stage.
const INK: u32 = 0x0012_2A22;
/// Largest side of the picture, a guard against absurd requests.
const MAX_SIDE: usize = 4096;

/// How far down the pipeline the picture goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    /// Edges only: what the geometry stage produces.
    Wireframe,
    /// One flat color per triangle: what the rasterizer has to fill.
    Triangles,
    /// The depth buffer as shades of gray.
    Depth,
    /// Light on white surfaces, without texture or shadows.
    Light,
    /// Everything: texture, light and shadows.
    Full,
}

impl Stage {
    /// Stage number `index`, in the order of the pipeline.
    fn from_index(index: u32) -> Self {
        match index {
            0 => Self::Wireframe,
            1 => Self::Triangles,
            2 => Self::Depth,
            3 => Self::Light,
            _ => Self::Full,
        }
    }
}

/// A scene, a camera that orbits it, and the picture it produces.
pub struct Viewer {
    /// The model with its own materials, on the floor.
    scene: Scene,
    /// The original look of every drawable, restored for [`Stage::Full`].
    materials: Vec<(Entity, MeshRenderer)>,
    /// Plain white, worn by everything in the stages without texture.
    white: TextureHandle,
    assets: Assets,
    renderer: Renderer,
    width: usize,
    height: usize,
    /// `0x00RRGGBB`, what the engine writes.
    frame: Vec<u32>,
    /// `R, G, B, A` bytes, what a canvas reads.
    rgba: Vec<u8>,
    /// The scene as seen by the light, `R, G, B, A`.
    light_view: Vec<u8>,
    /// Center and radius of the model, without the floor.
    focus: (Vec3d, f64),
    yaw: f64,
    pitch: f64,
    /// Camera distance, in multiples of the one that fits the model.
    zoom: f64,
    light: DirectionalLight,
}

impl Viewer {
    /// Loads a model and stands it on a floor.
    ///
    /// Files that start with the `glTF` signature or with a brace are read as
    /// glTF; anything else is read as `.obj`.
    pub fn new(name: &str, bytes: &[u8]) -> Result<Self> {
        let mut assets = Assets::new();
        let white = assets.add_texture(Texture::white());
        let mut scene = Scene::new();
        if bytes.starts_with(b"glTF") || bytes.trim_ascii_start().starts_with(b"{") {
            spawn_gltf_bytes(&mut scene, &mut assets, name, bytes, white)?;
        } else {
            let mesh = assets.add_mesh(Mesh::from_obj_bytes(name, bytes)?);
            let clay = MeshRenderer::new(mesh, white).with_tint(0x00D9_7B5B);
            scene.spawn_object(Transform::IDENTITY, clay);
        }

        let (low, high) = scene
            .bounding_box(&assets)
            .filter(|(low, high)| (*high - *low).length() > 0.0)
            .ok_or_else(|| colibri::Error::EmptyMesh {
                path: name.to_string(),
            })?;
        let (center, radius) = ((low + high) * 0.5, (high - low).length() * 0.5);
        let floor = spawn_floor(&mut assets, center, low.y(), radius * FLOOR_HALF);

        // The engine draws in insertion order. Putting the floor first makes
        // the model appear on top of it when the frame is built slowly.
        let model: Vec<_> = scene
            .world
            .iter::<MeshRenderer>()
            .map(|(entity, renderer)| (entity, *renderer))
            .collect();
        for (entity, _) in &model {
            scene.world.remove::<MeshRenderer>(*entity);
        }
        scene.spawn_object(floor.0, floor.1);
        for (entity, renderer) in model {
            scene.world.insert(entity, renderer);
        }
        let materials = scene
            .world
            .iter::<MeshRenderer>()
            .map(|(entity, renderer)| (entity, *renderer))
            .collect();

        let mut viewer = Self {
            scene,
            materials,
            white,
            assets,
            renderer: Renderer::new(RenderOptions {
                threads: 1,
                clear_color: BACKGROUND,
                wireframe_color: INK,
                ..RenderOptions::default()
            }),
            width: 0,
            height: 0,
            frame: Vec::new(),
            rgba: Vec::new(),
            light_view: vec![255; LIGHT_VIEW_SIDE * LIGHT_VIEW_SIDE * 4],
            focus: (center, radius),
            yaw: 0.6,
            pitch: -0.35,
            zoom: 1.0,
            light: DirectionalLight::default(),
        };
        viewer.light_from(-0.9, 0.8);
        viewer.resize(1, 1);
        Ok(viewer)
    }

    /// Changes the size of the picture, in pixels.
    pub fn resize(&mut self, width: usize, height: usize) {
        self.width = width.clamp(1, MAX_SIDE);
        self.height = height.clamp(1, MAX_SIDE);
        self.renderer.resize(self.width, self.height);
        self.frame.resize(self.width * self.height, 0);
        self.rgba.resize(self.width * self.height * 4, 0);
    }

    /// Points the camera: angles in radians, `zoom` in multiples of the
    /// distance that fits the model.
    pub fn look(&mut self, yaw: f64, pitch: f64, zoom: f64) {
        self.yaw = yaw;
        // Never below the floor, never straight down.
        self.pitch = pitch.clamp(-1.5, -0.02);
        self.zoom = zoom.clamp(0.3, 3.0);
    }

    /// Moves the light: `turn` around the model, `height` above the horizon,
    /// both in radians.
    pub fn light_from(&mut self, turn: f64, height: f64) {
        let height = height.clamp(0.15, 1.55);
        let source = Vec3d::new(
            turn.sin() * height.cos(),
            height.sin(),
            turn.cos() * height.cos(),
        );
        self.light = DirectionalLight::new(-source, AMBIENT);
    }

    /// Draws one frame, up to `stage` and stopping after `limit` triangles.
    pub fn draw(&mut self, stage: Stage, limit: Option<usize>) -> RenderStats {
        self.dress(stage);
        self.scene.light = self.light;
        if matches!(stage, Stage::Wireframe | Stage::Triangles) {
            // Light would hide what these two are about.
            self.scene.light.ambient = 1.0;
        }
        let camera = self.camera();
        *self.scene.camera_mut() = camera;

        self.renderer.options = RenderOptions {
            wireframe: stage == Stage::Wireframe,
            debug_triangle_tint: stage == Stage::Triangles,
            shadow_map_size: if stage == Stage::Full {
                SHADOW_MAP_SIZE
            } else {
                0
            },
            triangle_limit: limit,
            ..self.renderer.options
        };
        let stats = self
            .renderer
            .render(&mut self.frame, &self.scene, &self.assets);

        if stage == Stage::Depth {
            self.paint_depth(&camera);
        }
        for (bytes, pixel) in self.rgba.as_chunks_mut::<4>().0.iter_mut().zip(&self.frame) {
            let [_, r, g, b] = pixel.to_be_bytes();
            *bytes = [r, g, b, 255];
        }
        stats
    }

    /// The orbiting camera for the current angles, zoom and picture size.
    fn camera(&self) -> Camera {
        let (center, radius) = self.focus;
        let mut camera = Camera {
            yaw: self.yaw,
            pitch: self.pitch,
            ..Camera::default()
        };
        camera.frame_sphere(
            center,
            radius * FRAMED,
            self.width as f64 / self.height as f64,
        );
        let distance = (camera.position - center).length() * self.zoom;
        camera.position = center - camera.forward() * distance;
        // The floor reaches further than the model on both sides.
        let reach = radius * REACH * 1.1;
        camera.near = (distance - reach).max(distance * 0.02);
        camera.far = distance + reach;
        camera
    }

    /// Gives every drawable the material that `stage` calls for.
    fn dress(&mut self, stage: Stage) {
        for (entity, original) in &self.materials {
            let renderer = match stage {
                Stage::Full => *original,
                // Faces in the background color hide the lines behind them.
                Stage::Wireframe => {
                    MeshRenderer::new(original.mesh, self.white).with_tint(BACKGROUND)
                }
                _ => MeshRenderer::new(original.mesh, self.white),
            };
            self.scene.world.insert(*entity, renderer);
        }
    }

    /// Replaces the picture with the depth buffer: near is dark, far fades
    /// into the background.
    fn paint_depth(&mut self, camera: &Camera) {
        let (center, radius) = self.focus;
        let distance = (camera.position - center).length();
        let nearest = distance - radius * REACH;
        let range = 2.0 * radius * REACH;
        let (near, far) = (camera.near, camera.far);
        for (pixel, &z) in self.frame.iter_mut().zip(self.renderer.depth()) {
            if z.is_finite() {
                // Undoes the projection: the buffer holds `z / w`, which
                // crowds nearly every value against the far plane.
                let view = 2.0 * far * near / (far + near - f64::from(z) * (far - near));
                *pixel = blend(INK, BACKGROUND, (view - nearest) / range);
            }
        }
    }

    /// The scene as the light saw it in the last full frame, as a square of
    /// `LIGHT_VIEW_SIDE` pixels, `R, G, B, A`.
    pub fn light_view(&mut self) -> &[u8] {
        let depth = self.renderer.shadow_map().depth();
        if depth.len() == SHADOW_MAP_SIZE * SHADOW_MAP_SIZE {
            let step = SHADOW_MAP_SIZE / LIGHT_VIEW_SIDE;
            for (i, bytes) in self
                .light_view
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .enumerate()
            {
                let (x, y) = (i % LIGHT_VIEW_SIDE, i / LIGHT_VIEW_SIDE);
                let z = f64::from(depth[y * step * SHADOW_MAP_SIZE + x * step]);
                let [_, r, g, b] = blend(INK, BACKGROUND, z * 0.5 + 0.5).to_be_bytes();
                *bytes = [r, g, b, 255];
            }
        }
        &self.light_view
    }

    /// The last frame, `R, G, B, A`, row by row from the top.
    pub fn picture(&self) -> &[u8] {
        &self.rgba
    }
}

/// A square of tiles, two triangles, under the model.
fn spawn_floor(
    assets: &mut Assets,
    center: Vec3d,
    height: f64,
    half: f64,
) -> (Transform, MeshRenderer) {
    // Counter-clockwise seen from above, which is what faces up.
    let corners = [(-1.0, 1.0), (1.0, 1.0), (1.0, -1.0), (-1.0, -1.0)];
    let mesh = Mesh {
        vertices: corners
            .map(|(x, z)| Vertex {
                position: [x, 0.0, z],
                normal: [0.0, 1.0, 0.0],
                uv: [(x + 1.0) * 0.5, (z + 1.0) * 0.5],
            })
            .to_vec(),
        indices: vec![0, 1, 2, 0, 2, 3],
    };
    let tiles = (0..FLOOR_TILES * FLOOR_TILES)
        .map(|i| TILE_COLORS[((i / FLOOR_TILES + i % FLOOR_TILES) % 2) as usize])
        .collect();
    let texture = assets.add_texture(Texture::from_pixels(FLOOR_TILES, FLOOR_TILES, tiles));
    let transform = Transform::from_translation(Vec3d::new(center.x(), height, center.z()))
        .with_scale(Vec3d::new(half, half, half));
    (transform, MeshRenderer::new(assets.add_mesh(mesh), texture))
}

/// Mixes two `0x00RRGGBB` colors; `t` outside `[0, 1]` is clamped.
fn blend(from: u32, to: u32, t: f64) -> u32 {
    let t = t.clamp(0.0, 1.0);
    let channel = |shift: u32| {
        let (a, b) = ((from >> shift) & 0xFF, (to >> shift) & 0xFF);
        ((f64::from(a) + (f64::from(b) - f64::from(a)) * t) as u32) << shift
    };
    channel(16) | channel(8) | channel(0)
}

// --- the boundary with JavaScript ------------------------------------------

/// What lives between two calls from the page.
#[derive(Default)]
struct Session {
    /// Bytes the page writes before calling [`load`].
    input: Vec<u8>,
    viewer: Option<Viewer>,
    /// Why the last [`load`] failed.
    error: String,
    stats: RenderStats,
}

thread_local! {
    static SESSION: RefCell<Session> = RefCell::default();
}

/// Runs `action` on the session. Calls never nest: JavaScript only gets
/// control back after each one returns.
fn with<T>(action: impl FnOnce(&mut Session) -> T) -> T {
    SESSION.with_borrow_mut(action)
}

/// Reserves `length` bytes for a file and returns where to write them.
#[unsafe(no_mangle)]
pub extern "C" fn input(length: usize) -> *mut u8 {
    with(|session| {
        session.input.clear();
        session.input.resize(length, 0);
        session.input.as_mut_ptr()
    })
}

/// Reads the file written to [`input`]. Returns `1` if it became a scene;
/// otherwise the previous scene stays and [`error_pointer`] says why.
#[unsafe(no_mangle)]
pub extern "C" fn load() -> u32 {
    with(|session| {
        let bytes = std::mem::take(&mut session.input);
        match Viewer::new("model", &bytes) {
            Ok(viewer) => {
                session.viewer = Some(viewer);
                1
            }
            Err(error) => {
                session.error = error.to_string();
                0
            }
        }
    })
}

/// Start of the UTF-8 message left by a failed [`load`].
#[unsafe(no_mangle)]
pub extern "C" fn error_pointer() -> *const u8 {
    with(|session| session.error.as_ptr())
}

/// Length of that message, in bytes.
#[unsafe(no_mangle)]
pub extern "C" fn error_length() -> usize {
    with(|session| session.error.len())
}

/// Draws one frame and returns where its `R, G, B, A` bytes start, or null
/// when nothing is loaded. A negative `limit` draws every triangle.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)] // plain numbers are what crosses.
pub extern "C" fn draw(
    width: usize,
    height: usize,
    yaw: f64,
    pitch: f64,
    zoom: f64,
    light_turn: f64,
    light_height: f64,
    stage: u32,
    limit: i32,
) -> *const u8 {
    with(|session| {
        let Some(viewer) = &mut session.viewer else {
            return std::ptr::null();
        };
        if (viewer.width, viewer.height) != (width, height) {
            viewer.resize(width, height);
        }
        viewer.look(yaw, pitch, zoom);
        viewer.light_from(light_turn, light_height);
        session.stats = viewer.draw(Stage::from_index(stage), usize::try_from(limit).ok());
        viewer.picture().as_ptr()
    })
}

/// One counter of the last frame: triangles submitted (0), rejected (1),
/// facing away (2) and drawn (3), and pixels shaded (4).
#[unsafe(no_mangle)]
pub extern "C" fn stat(index: u32) -> f64 {
    with(|session| {
        let stats = &session.stats;
        let value = match index {
            0 => stats.triangles_submitted,
            1 => stats.triangles_rejected,
            2 => stats.triangles_culled,
            3 => stats.triangles_drawn,
            _ => stats.pixels_shaded,
        };
        value as f64
    })
}

/// Where the picture of [`Viewer::light_view`] starts, or null when nothing is
/// loaded.
#[unsafe(no_mangle)]
pub extern "C" fn light_view() -> *const u8 {
    with(|session| match &mut session.viewer {
        Some(viewer) => viewer.light_view().as_ptr(),
        None => std::ptr::null(),
    })
}

/// Side of that picture, in pixels.
#[unsafe(no_mangle)]
pub extern "C" fn light_view_side() -> usize {
    LIGHT_VIEW_SIDE
}

#[cfg(test)]
mod tests {
    use super::*;

    const LANTERN: &[u8] = include_bytes!("../site/models/lantern.glb");
    const AVOCADO: &[u8] = include_bytes!("../site/models/avocado.glb");
    const TEAPOT: &[u8] = include_bytes!("../../assets/teapot.obj");
    const MOUNTAINS: &[u8] = include_bytes!("../../assets/mountains.obj");
    const STAGES: [Stage; 5] = [
        Stage::Wireframe,
        Stage::Triangles,
        Stage::Depth,
        Stage::Light,
        Stage::Full,
    ];

    fn viewer(bytes: &[u8]) -> Viewer {
        let mut viewer = Viewer::new("teste", bytes).unwrap();
        viewer.resize(160, 120);
        viewer
    }

    /// Quantos pixels não são o fundo.
    fn covered(viewer: &Viewer) -> usize {
        viewer.frame.iter().filter(|&&p| p != BACKGROUND).count()
    }

    /// Todo modelo da página abre e aparece inteiro em todas as etapas.
    #[test]
    fn every_bundled_model_shows_in_every_stage() {
        for (name, bytes) in [
            ("lanterna", LANTERN),
            ("abacate", AVOCADO),
            ("bule", TEAPOT),
            ("montanhas", MOUNTAINS),
        ] {
            let mut viewer = viewer(bytes);
            for stage in STAGES {
                let stats = viewer.draw(stage, None);
                assert!(stats.triangles_drawn > 50, "{name} {stage:?}");
                assert!(covered(&viewer) > 500, "{name} {stage:?}");
                let opaque = viewer
                    .picture()
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .all(|p| p[3] == 255);
                assert!(opaque && viewer.picture().len() == 160 * 120 * 4);
            }
        }
    }

    /// As etapas são imagens diferentes, e voltar à última a restaura igual.
    #[test]
    fn stages_differ_and_do_not_leak_into_each_other() {
        let mut viewer = viewer(LANTERN);
        viewer.draw(Stage::Full, None);
        let full = viewer.frame.clone();
        let mut seen = vec![full.clone()];
        for stage in &STAGES[..4] {
            viewer.draw(*stage, None);
            assert!(!seen.contains(&viewer.frame), "{stage:?} repetida");
            seen.push(viewer.frame.clone());
        }
        viewer.draw(Stage::Full, None);
        assert_eq!(viewer.frame, full);
    }

    /// O chão entra primeiro: com o limite no tamanho dele, só ele aparece.
    #[test]
    fn the_floor_is_drawn_before_the_model() {
        let mut viewer = viewer(TEAPOT);
        viewer.draw(Stage::Full, Some(0));
        assert_eq!(covered(&viewer), 0);
        let stats = viewer.draw(Stage::Full, Some(2));
        assert_eq!(stats.triangles_drawn, 2);
        let flat: std::collections::HashSet<_> = viewer.frame.iter().collect();
        assert!(flat.len() < 200, "só o chão, com sombra: {}", flat.len());
    }

    /// Mover a luz move a sombra; em `Light`, sem sombra, muda só o brilho.
    #[test]
    fn the_light_moves_the_shadow() {
        let mut viewer = viewer(TEAPOT);
        viewer.light_from(0.0, 0.8);
        viewer.draw(Stage::Full, None);
        let before = viewer.frame.clone();
        let map = viewer.light_view().to_vec();
        viewer.light_from(2.0, 0.8);
        viewer.draw(Stage::Full, None);
        assert_ne!(before, viewer.frame);
        assert_ne!(map, viewer.light_view());
    }

    /// Ângulos, zoom e tamanhos absurdos não derrubam a engine.
    #[test]
    fn extreme_controls_are_clamped() {
        let mut viewer = viewer(AVOCADO);
        for value in [-1e9, -2.0, 0.0, 2.0, 1e9] {
            viewer.look(value, value, value);
            viewer.light_from(value, value);
            for (width, height) in [(1, 1), (7, 300), (300, 7)] {
                viewer.resize(width, height);
                viewer.draw(Stage::Full, None);
            }
        }
        viewer.resize(usize::MAX, 0);
        assert_eq!((viewer.width, viewer.height), (MAX_SIDE, 1));
    }

    /// Arquivo ruim é erro com mensagem; cortado em qualquer ponto, também.
    #[test]
    fn broken_files_are_errors_and_never_panics() {
        for bytes in [&b""[..], b"glTF", b"{}", b"v 0 0", b"f 1 2 3", &[0; 40]] {
            assert!(Viewer::new("ruim", bytes).is_err());
        }
        for length in (0..AVOCADO.len()).step_by(997) {
            assert!(Viewer::new("cortado", &AVOCADO[..length]).is_err());
        }
    }
}
