//! Indexed triangle meshes and `.obj` loading.

use std::collections::HashMap;

use crate::error::{Error, Result};
use crate::math::Vec3d;
use gltf::accessor::Dimensions;
use gltf::{Accessor, Buffer, Primitive, Semantic};

/// Cosine of the widest angle (60°) between two copies of a vertex that still
/// counts as one smooth surface; see [`Mesh::compute_vertex_normals`].
const SEAM_ANGLE_COS: f64 = 0.5;

/// How `.obj` files are read: one index per vertex, because the rasterizer
/// wants a single stream and not the three parallel ones the format allows.
const OBJ_OPTIONS: tobj::LoadOptions = tobj::LoadOptions {
    single_index: true,
    triangulate: true,
    ignore_points: false,
    ignore_lines: false,
};

/// A single mesh vertex.
///
/// Stored as `f32` arrays rather than [`Vec3d`]: meshes are the bulkiest
/// thing the engine keeps in RAM and vertex data is only ever read, widened to
/// `f64` once per frame at transform time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Vertex {
    /// Position in model space.
    pub position: [f32; 3],
    /// Unit normal in model space, used for the diffuse lighting term.
    pub normal: [f32; 3],
    /// Texture coordinates, `(0, 0)` at the top-left texel.
    pub uv: [f32; 2],
}

/// An indexed triangle mesh in model space.
///
/// `indices` is always a multiple of three; every consecutive triple is one
/// triangle wound **counter-clockwise** when seen from the front, which is the
/// winding [`crate::render::raster`] relies on to cull back faces.
#[derive(Debug, Clone, Default)]
pub struct Mesh {
    /// Unique vertices, addressed by `indices`.
    pub vertices: Vec<Vertex>,
    /// Triangle list: three indices into `vertices` per triangle.
    pub indices: Vec<u32>,
}

impl Mesh {
    /// Loads a Wavefront `.obj` file, merging every model it contains into a
    /// single mesh.
    ///
    /// Faces are triangulated and the vertex streams are de-interleaved into a
    /// single index buffer. Missing attributes are filled in:
    ///
    /// * no `vn` — normals are derived from the faces
    ///   ([`Mesh::compute_vertex_normals`]);
    /// * no `vt` — UVs default to `(0, 0)`, which samples one flat texel.
    pub fn load_from_obj(path: &str) -> Result<Self> {
        let models = tobj::load_obj(path, &OBJ_OPTIONS).map(|(models, _materials)| models);
        Self::from_obj_models(path, models)
    }

    /// Like [`Mesh::load_from_obj`], for a file already in memory. `name` only
    /// appears in error messages.
    pub fn from_obj_bytes(name: &str, mut bytes: &[u8]) -> Result<Self> {
        // Materials live in a separate file and are not used, so any request
        // for one is answered with an empty list.
        let no_materials = |_: &std::path::Path| Ok(Default::default());
        let models = tobj::load_obj_buf(&mut bytes, &OBJ_OPTIONS, no_materials)
            .map(|(models, _materials)| models);
        Self::from_obj_models(name, models)
    }

    /// Merges what the `.obj` parser returned into one mesh.
    fn from_obj_models(
        path: &str,
        models: std::result::Result<Vec<tobj::Model>, tobj::LoadError>,
    ) -> Result<Self> {
        let models = models.map_err(|e| Error::MeshLoad {
            path: path.to_string(),
            reason: e.to_string(),
        })?;

        let mut mesh = Mesh::default();
        let mut has_normals = true;

        for model in &models {
            let source = &model.mesh;
            let vertex_count = source.positions.len() / 3;
            // Indices are local to each model, so they shift by however many
            // vertices were already merged in.
            let base = mesh.vertices.len() as u32;

            has_normals &= !source.normals.is_empty();
            mesh.vertices.reserve(vertex_count);

            for i in 0..vertex_count {
                let position = [
                    source.positions[i * 3],
                    source.positions[i * 3 + 1],
                    source.positions[i * 3 + 2],
                ];

                let normal = if source.normals.is_empty() {
                    [0.0, 0.0, 0.0] // filled in below, from the faces
                } else {
                    [
                        source.normals[i * 3],
                        source.normals[i * 3 + 1],
                        source.normals[i * 3 + 2],
                    ]
                };

                let uv = if source.texcoords.is_empty() {
                    [0.0, 0.0]
                } else {
                    // `.obj` puts the UV origin at the bottom-left, images put
                    // it at the top-left — hence the flipped V.
                    [source.texcoords[i * 2], 1.0 - source.texcoords[i * 2 + 1]]
                };

                mesh.vertices.push(Vertex {
                    position,
                    normal,
                    uv,
                });
            }

            mesh.indices.extend(source.indices.iter().map(|i| i + base));
        }

        if mesh.indices.is_empty() {
            return Err(Error::EmptyMesh {
                path: path.to_string(),
            });
        }

        if !has_normals {
            mesh.compute_vertex_normals();
        }

        Ok(mesh)
    }

    /// Number of triangles in the mesh.
    pub fn triangle_count(&self) -> usize {
        self.indices.len() / 3
    }

    /// Distance from the model-space origin to the farthest vertex.
    ///
    /// Bundled models range from a half-unit cube to a teapot several units
    /// across, so anything that wants to frame a mesh — a camera, a default
    /// scale — has to ask how big it is rather than assume. Measured from the
    /// origin, not from the centroid, because that is the point the model
    /// matrix rotates around.
    ///
    /// Returns `0.0` for an empty mesh.
    pub fn bounding_radius(&self) -> f64 {
        self.vertices
            .iter()
            .map(|v| {
                let p = v.position;
                ((p[0] as f64).powi(2) + (p[1] as f64).powi(2) + (p[2] as f64).powi(2)).sqrt()
            })
            .fold(0.0, f64::max)
    }

    /// Whether the mesh carries usable texture coordinates.
    ///
    /// A mesh whose `.obj` had no `vt` lines ends up with every UV at the
    /// origin, which samples one flat texel — the texture is loaded and
    /// applied, it just cannot vary. Most of the bundled models are in that
    /// state, so the engine warns instead of leaving it looking like a bug.
    pub fn has_texture_coords(&self) -> bool {
        self.vertices.iter().any(|v| v.uv != [0.0, 0.0])
    }

    /// Derives smooth vertex normals from the faces.
    ///
    /// Each face normal is accumulated onto its three vertices and the sum is
    /// normalized at the end. The cross product is left unnormalized on
    /// purpose: its magnitude is twice the triangle area, so large faces
    /// weigh more than slivers — the usual area-weighted average.
    ///
    /// Vertices repeated at the same position are smoothed together when their
    /// normals are within 60° of each other. Files repeat them
    /// along the border between two patches, and averaging each copy over its
    /// own side alone draws a lighting seam there. A wider angle is taken as a
    /// real crease and left sharp.
    pub fn compute_vertex_normals(&mut self) {
        let mut accumulated = vec![Vec3d::ZERO; self.vertices.len()];

        for &[i0, i1, i2] in self.indices.as_chunks::<3>().0 {
            let (i0, i1, i2) = (i0 as usize, i1 as usize, i2 as usize);
            let (p0, p1, p2) = (
                self.position_of(i0),
                self.position_of(i1),
                self.position_of(i2),
            );

            let face_normal = (p1 - p0).cross(&(p2 - p0));
            accumulated[i0] += face_normal;
            accumulated[i1] += face_normal;
            accumulated[i2] += face_normal;
        }

        let mut copies: HashMap<[u32; 3], Vec<usize>> = HashMap::new();
        for (index, vertex) in self.vertices.iter().enumerate() {
            // Adding zero turns `-0.0` into `0.0`, which have different bits.
            let key = vertex.position.map(|c| (c + 0.0).to_bits());
            copies.entry(key).or_default().push(index);
        }
        let mut smoothed = accumulated.clone();
        for group in copies.values().filter(|group| group.len() > 1) {
            for &i in group {
                let own = accumulated[i].normalize();
                for &j in group.iter().filter(|&&j| j != i) {
                    if own.dot(&accumulated[j].normalize()) > SEAM_ANGLE_COS {
                        smoothed[i] += accumulated[j];
                    }
                }
            }
        }

        for (vertex, normal) in self.vertices.iter_mut().zip(smoothed) {
            let n = normal.normalize();
            vertex.normal = [n.x() as f32, n.y() as f32, n.z() as f32];
        }
    }

    /// Widens vertex `i`'s position to the engine's `f64` math type.
    fn position_of(&self, i: usize) -> Vec3d {
        let p = self.vertices[i].position;
        Vec3d::new(p[0] as f64, p[1] as f64, p[2] as f64)
    }

    /// A unit quad on the XY plane facing `+Z`, wound like the front face of
    /// `assets/cube.obj`.
    ///
    /// None of the bundled `.obj` files carry `vt` data, so this is the only
    /// geometry with UVs that actually vary across the surface — which makes
    /// it the test case for perspective-correct texturing.
    pub fn textured_quad() -> Self {
        Self {
            vertices: vec![
                Vertex {
                    position: [-1.0, -1.0, 0.0],
                    normal: [0.0, 0.0, 1.0],
                    uv: [0.0, 1.0],
                },
                Vertex {
                    position: [1.0, -1.0, 0.0],
                    normal: [0.0, 0.0, 1.0],
                    uv: [1.0, 1.0],
                },
                Vertex {
                    position: [1.0, 1.0, 0.0],
                    normal: [0.0, 0.0, 1.0],
                    uv: [1.0, 0.0],
                },
                Vertex {
                    position: [-1.0, 1.0, 0.0],
                    normal: [0.0, 0.0, 1.0],
                    uv: [0.0, 0.0],
                },
            ],
            indices: vec![0, 1, 2, 0, 2, 3],
        }
    }

    /// Builds a mesh from one glTF primitive.
    ///
    /// `get_buffer_data` resolves a glTF buffer to its bytes — the caller owns
    /// that data (from [`gltf::import`]), so this stays a pure conversion with
    /// no I/O of its own.
    ///
    /// Indices are widened to `u32` regardless of their source width (glTF
    /// allows `u8`/`u16`/`u32`). An unindexed primitive receives sequential
    /// indices. UVs are read as-is, with **no V-flip** —
    /// unlike `.obj`, glTF already puts the UV origin at the top-left, which
    /// matches how [`crate::assets::Texture`] samples.
    pub fn from_gltf_primitive<'a, 's>(
        primitive: &'a Primitive<'a>,
        get_buffer_data: impl Clone + Fn(Buffer<'a>) -> Option<&'s [u8]>,
    ) -> std::result::Result<Self, String> {
        if primitive.mode() != gltf::mesh::Mode::Triangles {
            return Err(format!(
                "primitive mode {:?} is unsupported; only TRIANGLES is supported",
                primitive.mode()
            ));
        }

        for (semantic, accessor) in primitive.attributes() {
            let expected = match semantic {
                Semantic::Positions | Semantic::Normals => Dimensions::Vec3,
                Semantic::TexCoords(0) => Dimensions::Vec2,
                _ => continue, // never read
            };
            let float_only = expected == Dimensions::Vec3;
            check_accessor(&accessor, expected, float_only)
                .map_err(|reason| format!("{semantic:?} {reason}"))?;
        }
        if let Some(accessor) = primitive.indices() {
            check_accessor(&accessor, Dimensions::Scalar, false)
                .map_err(|reason| format!("index list {reason}"))?;
        }

        let reader = primitive.reader(get_buffer_data);
        let positions: Vec<[f32; 3]> = reader
            .read_positions()
            .ok_or_else(|| "POSITION data or its backing buffer is missing".to_string())?
            .collect();
        if positions.is_empty() {
            return Err("primitive has no vertex positions".to_string());
        }

        let indices: Vec<u32> = reader
            .read_indices()
            .map(|indices| indices.into_u32().collect())
            .unwrap_or_else(|| (0..positions.len() as u32).collect());
        if indices.is_empty() {
            return Err("primitive has no triangle indices".to_string());
        }
        if !indices.len().is_multiple_of(3) {
            return Err(format!(
                "triangle index count {} is not divisible by three",
                indices.len()
            ));
        }
        if let Some(index) = indices
            .iter()
            .find(|&&index| index as usize >= positions.len())
        {
            return Err(format!(
                "index {index} refers past the {} available vertices",
                positions.len()
            ));
        }

        // Normals and UVs are optional in glTF; fall back the same way the
        // `.obj` loader does — zeroed normals get fixed up below, missing UVs
        // sample one flat texel.
        let source_normals = reader.read_normals();
        let has_normals = source_normals.is_some();
        let normals: Vec<[f32; 3]> =
            source_normals.map_or_else(|| vec![[0.0, 0.0, 0.0]; positions.len()], |n| n.collect());
        let uvs: Vec<[f32; 2]> = reader.read_tex_coords(0).map_or_else(
            || vec![[0.0, 0.0]; positions.len()],
            |uv| uv.into_f32().collect(),
        );

        if normals.len() != positions.len() {
            return Err(format!(
                "normal count {} does not match position count {}",
                normals.len(),
                positions.len()
            ));
        }
        if uvs.len() != positions.len() {
            return Err(format!(
                "UV set 0 count {} does not match position count {}",
                uvs.len(),
                positions.len()
            ));
        }

        let vertices = positions
            .into_iter()
            .zip(normals)
            .zip(uvs)
            .map(|((position, normal), uv)| Vertex {
                position,
                normal,
                uv,
            })
            .collect();

        let mut mesh = Self { vertices, indices };
        if !has_normals || !mesh.vertices.iter().any(|v| v.normal != [0.0, 0.0, 0.0]) {
            mesh.compute_vertex_normals();
        }
        Ok(mesh)
    }
}

/// Checks that an accessor describes what the reader is about to assume.
///
/// The `gltf` crate only asserts these in debug builds: a file with the wrong
/// type would bring a debug build down, and be read as garbage by a release
/// one.
fn check_accessor(
    accessor: &Accessor<'_>,
    dimensions: Dimensions,
    float_only: bool,
) -> std::result::Result<(), String> {
    use gltf::accessor::DataType;

    let data_type = accessor.data_type();
    let scalar = dimensions == Dimensions::Scalar;
    let type_is_valid = match data_type {
        DataType::F32 => !scalar,
        DataType::U8 | DataType::U16 => !float_only,
        DataType::U32 => scalar,
        DataType::I8 | DataType::I16 => false,
    };
    if accessor.dimensions() != dimensions || !type_is_valid {
        return Err(format!(
            "has the unsupported type {:?} of {data_type:?}",
            accessor.dimensions()
        ));
    }
    if accessor.count() == 0 || accessor.sparse().is_some_and(|sparse| sparse.count() == 0) {
        return Err("is empty".to_string());
    }
    if let Some(view) = accessor.view() {
        let stride = view.stride().unwrap_or(accessor.size());
        let end = stride
            .checked_mul(accessor.count() - 1)
            .and_then(|bytes| bytes.checked_add(accessor.offset()))
            .and_then(|bytes| bytes.checked_add(accessor.size()));
        if stride < accessor.size() || end.is_none_or(|end| end > view.length()) {
            return Err("reaches past the end of its buffer view".to_string());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// O quad de teste são dois triângulos que compartilham a diagonal.
    #[test]
    fn quad_is_two_triangles() {
        let quad = Mesh::textured_quad();
        assert_eq!(quad.triangle_count(), 2);
        assert_eq!(quad.vertices.len(), 4);
    }

    /// Normais derivadas das faces apontam para fora e têm comprimento 1.
    #[test]
    fn computed_normals_face_outwards() {
        let mut quad = Mesh::textured_quad();
        for v in &mut quad.vertices {
            v.normal = [0.0, 0.0, 0.0];
        }
        quad.compute_vertex_normals();

        for v in &quad.vertices {
            assert!((v.normal[2] - 1.0).abs() < 1e-6, "normal: {:?}", v.normal);
        }
    }

    /// Dois quads dobrados pelo ângulo dado, com os vértices da dobra repetidos.
    fn folded(degrees: f32) -> Mesh {
        let (sin, cos) = degrees.to_radians().sin_cos();
        let vertex = |position| Vertex {
            position,
            normal: [0.0; 3],
            uv: [0.0; 2],
        };
        let mut mesh = Mesh {
            vertices: vec![
                vertex([-1.0, 0.0, 0.0]),
                vertex([0.0, 0.0, 0.0]),
                vertex([0.0, 1.0, 0.0]),
                vertex([-1.0, 1.0, 0.0]),
                vertex([0.0, 0.0, 0.0]),
                vertex([cos, 0.0, -sin]),
                vertex([cos, 1.0, -sin]),
                vertex([-0.0, 1.0, 0.0]),
            ],
            indices: vec![0, 1, 2, 0, 2, 3, 4, 5, 6, 4, 6, 7],
        };
        mesh.compute_vertex_normals();
        mesh
    }

    /// Uma curva suave não ganha emenda por ter vértices repetidos.
    #[test]
    fn repeated_vertices_on_a_smooth_surface_share_their_normal() {
        let mesh = folded(30.0);
        for (left, right) in [(1, 4), (2, 7)] {
            let (a, b) = (mesh.vertices[left].normal, mesh.vertices[right].normal);
            for axis in 0..3 {
                assert!((a[axis] - b[axis]).abs() < 1e-6, "{a:?} x {b:?}");
            }
            assert!(a[0] > 0.1, "a média fica entre as duas faces: {a:?}");
        }
    }

    /// Uma quina de verdade continua viva.
    #[test]
    fn repeated_vertices_on_a_sharp_edge_stay_apart() {
        let mesh = folded(90.0);
        assert!((mesh.vertices[1].normal[2] - 1.0).abs() < 1e-6);
        assert!((mesh.vertices[4].normal[0] - 1.0).abs() < 1e-6);
    }

    /// O mesmo arquivo, lido do disco ou da memória, gera a mesma malha.
    #[test]
    fn a_mesh_in_memory_matches_the_one_on_disk() {
        const PATH: &str = "assets/teapot.obj";
        let from_disk = Mesh::load_from_obj(PATH).unwrap();
        let from_memory = Mesh::from_obj_bytes("bule", &std::fs::read(PATH).unwrap()).unwrap();
        assert_eq!(from_disk.vertices, from_memory.vertices);
        assert_eq!(from_disk.indices, from_memory.indices);
    }

    /// Arquivo inexistente vira erro com o caminho, não panic.
    #[test]
    fn missing_file_reports_the_path() {
        let err = Mesh::load_from_obj("assets/does-not-exist.obj").unwrap_err();
        assert!(err.to_string().contains("does-not-exist.obj"));
    }

    /// O `.obj` do repositório carrega e vem triangulado.
    #[test]
    fn bundled_cube_loads() {
        let cube = Mesh::load_from_obj("assets/cube.obj").expect("assets/cube.obj deve carregar");
        assert!(cube.triangle_count() >= 12);
        assert_eq!(cube.indices.len() % 3, 0);
        assert!(cube.has_texture_coords());
    }

    /// O raio mede o vértice mais distante da origem, não a caixa alinhada.
    #[test]
    fn bounding_radius_reaches_the_farthest_vertex() {
        let quad = Mesh::textured_quad();
        assert!((quad.bounding_radius() - 2.0_f64.sqrt()).abs() < 1e-9);
        assert_eq!(Mesh::default().bounding_radius(), 0.0);
    }
}
