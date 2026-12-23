//! Shadow mapping: the scene seen from the light.
//!
//! # Method
//!
//! Before the visible frame, every drawable is rasterized once more from the
//! light's point of view, keeping only depth. A point of the visible frame is
//! then lit when nothing in that map sits between it and the light: its own
//! depth, measured from the light, is not greater than the stored one.
//!
//! The light is directional, so its "camera" is orthographic, and the box it
//! covers is fitted to the bounding sphere of the scene. Nothing outside the
//! sphere can cast or receive a shadow.
//!
//! # The two classic artifacts
//!
//! * **Acne** — a surface shadowing itself in stripes, because one texel of
//!   the map covers a slanted piece of it. The stored depth is pushed away
//!   from the light by an amount proportional to the slope of each triangle
//!   (`SLOPE_BIAS`) plus a constant (`CONSTANT_BIAS`).
//! * **Stair steps** — the edge of the shadow following the texels of the map.
//!   The lookup compares the four nearest texels and blends the
//!   *results* by distance. Blending the depths instead would invent a surface
//!   halfway between the object and the floor behind it.

use crate::assets::Assets;
use crate::math::{Mat4x4, Vec3d};
use crate::render::raster::fill_depth;
use crate::scene::{MeshRenderer, Scene, Transform, world_matrix};

/// Depth added per texel of slope, in multiples of the depth change across
/// one texel. Covers the texel's half-width plus the reach of the filter.
const SLOPE_BIAS: f64 = 1.5;

/// Depth added everywhere, as a fraction of the `[-1, 1]` depth range. Absorbs
/// the rounding to `f32` on surfaces that face the light head on.
const CONSTANT_BIAS: f64 = 1e-4;

/// Extra room around the scene, so its silhouette never touches the border of
/// the map, where the filter would read outside of it.
const PADDING: f64 = 1.02;

/// Depth of the scene as seen by its directional light.
///
/// Reused between frames: [`ShadowMap::render`] only allocates when the
/// resolution or the scene grows.
#[derive(Default)]
pub struct ShadowMap {
    /// Row-major depth, `size * size` entries; infinity where nothing was hit.
    depth: Vec<f32>,
    /// Triangles of the current pass, in map coordinates.
    triangles: Vec<[[f64; 3]; 3]>,
    /// Vertices of the mesh being projected, so that shared ones are
    /// transformed once.
    vertices: Vec<[f64; 3]>,
    /// Width and height in texels.
    size: usize,
    /// World space to texel coordinates and depth: `(x, y, z)` with `x`, `y`
    /// in `[0, size]` and `z` in `[-1, 1]`.
    world_to_map: Mat4x4,
    /// Copied from the light: what a fully shadowed surface still receives.
    ambient: f64,
}

impl ShadowMap {
    /// Rasterizes the scene from its light into a `size * size` map, with up to
    /// `threads` workers.
    ///
    /// Returns `false`, leaving nothing to sample, for an empty scene or a
    /// light without a direction.
    pub fn render(&mut self, scene: &Scene, assets: &Assets, size: usize, threads: usize) -> bool {
        let Some((center, radius)) = scene.bounding_sphere(assets) else {
            return false;
        };
        let direction = scene.light.direction;
        if size == 0 || radius <= 0.0 || (direction.length() - 1.0).abs() > 1e-6 {
            return false;
        }

        self.size = size;
        self.ambient = scene.light.ambient;
        self.world_to_map = light_matrix(center, radius * PADDING, direction, size);
        self.depth.resize(size * size, f32::INFINITY);

        self.triangles.clear();
        for (entity, renderer, _) in scene.world.query2::<MeshRenderer, Transform>() {
            let model_to_map = self.world_to_map * world_matrix(&scene.world, entity);
            let mesh = assets.mesh(renderer.mesh);
            self.vertices.clear();
            self.vertices.extend(mesh.vertices.iter().map(|vertex| {
                let [x, y, z] = vertex.position.map(f64::from);
                let p = model_to_map.transform_point(Vec3d::new(x, y, z));
                [p.x(), p.y(), p.z()]
            }));
            // Both faces are drawn. Skipping the ones that face the light is a
            // common trick against acne, but it needs closed meshes, and a
            // terrain or a quad would stop casting shadows.
            let corners = mesh.indices.as_chunks::<3>().0;
            self.triangles.extend(
                corners
                    .iter()
                    .map(|face| face.map(|index| self.vertices[index as usize])),
            );
        }

        // Same division of labour as the visible frame: each worker owns a
        // strip of rows, so nothing is shared and the result does not depend
        // on how many there are.
        let triangles = &self.triangles;
        let rows = size.div_ceil(threads.max(1));
        if rows == size {
            fill_strip(&mut self.depth, 0, size, triangles);
        } else {
            let strips = self.depth.chunks_mut(rows * size).enumerate();
            std::thread::scope(|scope| {
                for (index, strip) in strips {
                    scope.spawn(move || fill_strip(strip, index * rows, size, triangles));
                }
            });
        }
        true
    }

    /// The depths themselves, row-major, `size * size` of them: `[-1, 1]` from
    /// nearest to farthest from the light, infinity where nothing was hit.
    pub fn depth(&self) -> &[f32] {
        &self.depth
    }

    /// Converts a world-space point to map coordinates, ready to be
    /// interpolated and handed to [`ShadowMap::visibility`].
    #[inline]
    pub(crate) fn project(&self, world: Vec3d) -> [f64; 3] {
        let p = self.world_to_map.transform_point(world);
        [p.x(), p.y(), p.z()]
    }

    /// Fraction of the light, in `[0, 1]`, that reaches a point given in map
    /// coordinates. Points outside the map are lit.
    #[inline]
    pub(crate) fn visibility(&self, [x, y, z]: [f64; 3]) -> f64 {
        // Texel centers sit at half coordinates.
        let (x, y) = (x - 0.5, y - 0.5);
        let last = self.size as f64 - 1.0;
        // Written so that `NaN` also counts as outside.
        let inside = x >= 0.0 && y >= 0.0 && x < last && y < last;
        if !inside {
            return 1.0;
        }
        let (column, row) = (x as usize, y as usize);
        let (fx, fy) = (x - column as f64, y - row as f64);
        let z = z as f32;
        let lit = |offset: usize| f64::from(z <= self.depth[row * self.size + column + offset]);
        let top = lit(0) * (1.0 - fx) + lit(1) * fx;
        let bottom = lit(self.size) * (1.0 - fx) + lit(self.size + 1) * fx;
        top * (1.0 - fy) + bottom * fy
    }

    /// What a surface receives with no direct light.
    #[inline]
    pub(crate) const fn ambient(&self) -> f64 {
        self.ambient
    }
}

/// Clears a strip of rows starting at `first_row` and draws every triangle that
/// reaches it.
fn fill_strip(strip: &mut [f32], first_row: usize, size: usize, triangles: &[[[f64; 3]; 3]]) {
    strip.fill(f32::INFINITY);
    let offset = first_row as f64;
    for triangle in triangles {
        // Shifting the triangle rather than the strip keeps `fill_depth`
        // unaware of strips; it rejects the ones that fall outside.
        let shifted = triangle.map(|[x, y, z]| [x, y - offset, z]);
        fill_depth(strip, size, shifted, SLOPE_BIAS, CONSTANT_BIAS);
    }
}

/// World space to map coordinates for a light travelling along `direction`,
/// covering the sphere of the given center and radius.
fn light_matrix(center: Vec3d, radius: f64, direction: Vec3d, size: usize) -> Mat4x4 {
    // `point_at` needs an up vector that is not parallel to the view; for a
    // light coming straight down, the world's own up axis is.
    let up = if direction.dot(&Vec3d::UP).abs() > 0.99 {
        Vec3d::new(0.0, 0.0, 1.0)
    } else {
        Vec3d::UP
    };
    let view = Mat4x4::point_at(center, center + direction, up).quick_inverse();
    let half = size as f64 * 0.5;
    // The view looks down `-Z`, so depth grows with `-z`. The sphere spans
    // `[-radius, radius]` on every axis.
    Mat4x4::translation(Vec3d::new(half, half, 0.0))
        * Mat4x4::scale(Vec3d::new(half / radius, half / radius, -1.0 / radius))
        * view
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assets::{Mesh, Texture};
    use crate::scene::DirectionalLight;

    /// Um quad horizontal de lado `2 * half`, na altura `y`.
    fn floor(half: f32, y: f32) -> Mesh {
        let mut mesh = Mesh::textured_quad();
        let corners = [[-half, half], [half, half], [half, -half], [-half, -half]];
        for (vertex, [x, z]) in mesh.vertices.iter_mut().zip(corners) {
            vertex.position = [x, y, z];
            vertex.normal = [0.0, 1.0, 0.0];
        }
        mesh.indices = vec![0, 1, 2, 0, 2, 3];
        mesh
    }

    /// Chão de lado 10 em `y = 0` e um quadrado de lado 2 flutuando em `y = 2`.
    fn floor_and_blocker(direction: Vec3d) -> (Scene, Assets) {
        let mut assets = Assets::new();
        let texture = assets.add_texture(Texture::white());
        let mut scene = Scene::new();
        scene.light = DirectionalLight::new(direction, 0.2);
        for mesh in [floor(5.0, 0.0), floor(1.0, 2.0)] {
            let mesh = assets.add_mesh(mesh);
            scene.spawn_object(Transform::IDENTITY, MeshRenderer::new(mesh, texture));
        }
        (scene, assets)
    }

    fn visibility_at(map: &ShadowMap, x: f64, y: f64, z: f64) -> f64 {
        map.visibility(map.project(Vec3d::new(x, y, z)))
    }

    /// Luz a pino: a sombra é o próprio quadrado, projetado no chão.
    #[test]
    fn a_light_from_above_projects_the_blocker_straight_down() {
        let (scene, assets) = floor_and_blocker(Vec3d::new(0.0, -1.0, 0.0));
        let mut map = ShadowMap::default();
        assert!(map.render(&scene, &assets, 256, 1));

        assert_eq!(
            visibility_at(&map, 0.0, 0.0, 0.0),
            0.0,
            "embaixo do quadrado"
        );
        assert_eq!(visibility_at(&map, 0.8, 0.0, -0.8), 0.0, "ainda embaixo");
        assert_eq!(visibility_at(&map, 1.4, 0.0, 0.0), 1.0, "ao lado");
        assert_eq!(visibility_at(&map, -4.0, 0.0, 3.0), 1.0, "longe");
        assert_eq!(
            visibility_at(&map, 0.0, 2.0, 0.0),
            1.0,
            "o topo do quadrado"
        );
    }

    /// Luz inclinada a 45°: a sombra anda a mesma distância da altura.
    #[test]
    fn a_slanted_light_moves_the_shadow_by_the_height() {
        let (scene, assets) = floor_and_blocker(Vec3d::new(1.0, -1.0, 0.0));
        let mut map = ShadowMap::default();
        assert!(map.render(&scene, &assets, 256, 1));

        assert_eq!(visibility_at(&map, 2.0, 0.0, 0.0), 0.0, "centro da sombra");
        assert_eq!(
            visibility_at(&map, 0.0, 0.0, 0.0),
            1.0,
            "embaixo do quadrado"
        );
        assert_eq!(visibility_at(&map, 3.4, 0.0, 0.0), 1.0, "depois da sombra");
    }

    /// Nenhuma superfície plana faz sombra em si mesma, em nenhum ângulo útil.
    #[test]
    fn a_plane_never_shadows_itself() {
        let mut assets = Assets::new();
        let texture = assets.add_texture(Texture::white());
        let mesh = assets.add_mesh(floor(5.0, 0.0));
        for degrees in [1.0_f64, 20.0, 45.0, 70.0, 80.0] {
            let angle = degrees.to_radians();
            let mut scene = Scene::new();
            scene.light = DirectionalLight::new(
                Vec3d::new(angle.sin(), -angle.cos(), 0.3 * angle.sin()),
                0.2,
            );
            scene.spawn_object(Transform::IDENTITY, MeshRenderer::new(mesh, texture));
            let mut map = ShadowMap::default();
            assert!(map.render(&scene, &assets, 128, 1));
            for i in 0..90 {
                for j in 0..90 {
                    let (x, z) = (-4.45 + 0.1 * i as f64, -4.45 + 0.1 * j as f64);
                    let lit = visibility_at(&map, x, 0.0, z);
                    assert_eq!(lit, 1.0, "{degrees}° em ({x}, {z})");
                }
            }
        }
    }

    /// O mapa é o mesmo, a menos de arredondamento, com qualquer número de threads.
    #[test]
    fn thread_count_does_not_change_the_map() {
        let (scene, assets) = floor_and_blocker(Vec3d::new(1.0, -1.0, 0.4));
        let mut serial = ShadowMap::default();
        serial.render(&scene, &assets, 128, 1);
        for threads in [2, 3, 7, 200] {
            let mut parallel = ShadowMap::default();
            parallel.render(&scene, &assets, 128, threads);
            let different = std::iter::zip(&serial.depth, &parallel.depth)
                .filter(|(a, b)| a.is_infinite() != b.is_infinite() || (*a - *b).abs() > 1e-6)
                .count();
            assert_eq!(different, 0, "{threads} threads");
        }
    }

    /// Cena vazia, mapa sem tamanho e luz sem direção não geram mapa.
    #[test]
    fn degenerate_inputs_are_refused() {
        let mut map = ShadowMap::default();
        assert!(!map.render(&Scene::new(), &Assets::new(), 64, 1));
        let (mut scene, assets) = floor_and_blocker(Vec3d::new(0.0, -1.0, 0.0));
        assert!(!map.render(&scene, &assets, 0, 1));
        scene.light.direction = Vec3d::ZERO;
        assert!(!map.render(&scene, &assets, 64, 1));
    }

    /// Pontos fora do mapa e coordenadas inválidas contam como iluminados.
    #[test]
    fn outside_of_the_map_is_lit() {
        let (scene, assets) = floor_and_blocker(Vec3d::new(0.0, -1.0, 0.0));
        let mut map = ShadowMap::default();
        map.render(&scene, &assets, 64, 1);
        assert_eq!(map.visibility([-5.0, 3.0, 9.0]), 1.0);
        assert_eq!(map.visibility([3.0, 1e9, 9.0]), 1.0);
        assert_eq!(map.visibility([f64::NAN, 3.0, 9.0]), 1.0);
    }
}
