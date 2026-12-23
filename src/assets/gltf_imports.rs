//! Imports a glTF scene's node tree into a [`Scene`].

use crate::assets::{Assets, Mesh, MeshHandle, Texture, TextureHandle};
use crate::ecs::Entity;
use crate::error::{Error, Result};
use crate::math::Vec3d;
use crate::scene::{MeshRenderer, Parent, Scene, Transform};

/// Loads `path` and spawns one entity per node of its default scene,
/// preserving the `Parent` relationships from the file.
///
/// Every spawned node gets a [`Transform`]. Mesh primitives keep separate
/// [`MeshRenderer`] entities so the importer can apply each primitive's
/// base-color factor and texture. Primitives without an explicit material use
/// `fallback_texture`.
///
/// The renderer is opaque: base-color alpha, metallic/roughness, and sampler
/// settings are not applied. Only UV set 0 is supported. Non-uniform node
/// scales are preserved and shaded with an inverse-transpose normal matrix.
///
/// # Errors
///
/// Fails on a malformed file, an empty default scene, an invalid rotation,
/// or a material that references a UV set other than 0.
pub fn spawn_gltf_scene(
    scene: &mut Scene,
    assets: &mut Assets,
    path: &str,
    fallback_texture: TextureHandle,
) -> Result<Vec<Entity>> {
    let base = std::path::Path::new(path).parent();
    let imported = gltf::Gltf::open(path).and_then(|file| read_contents(file, base));
    spawn_imported(scene, assets, path, imported, fallback_texture)
}

/// Like [`spawn_gltf_scene`], for a file already in memory.
///
/// `name` only appears in error messages. There is no directory to look in, so
/// buffers and images must be embedded: a `.glb`, or a `.gltf` with data URIs.
pub fn spawn_gltf_bytes(
    scene: &mut Scene,
    assets: &mut Assets,
    name: &str,
    bytes: &[u8],
    fallback_texture: TextureHandle,
) -> Result<Vec<Entity>> {
    let imported = gltf::Gltf::from_slice(bytes).and_then(|file| read_contents(file, None));
    spawn_imported(scene, assets, name, imported, fallback_texture)
}

/// What the `gltf` crate hands back: the document, its buffers and its images.
type Imported = (
    gltf::Document,
    Vec<gltf::buffer::Data>,
    Vec<gltf::image::Data>,
);

/// Reads the buffers and images a document refers to, relative to `base`.
///
/// Same steps as [`gltf::import`], plus one check in the middle: the crate
/// slices the buffers by the sizes the file declares, and a file that lies
/// about them would bring the program down.
fn read_contents(file: gltf::Gltf, base: Option<&std::path::Path>) -> gltf::Result<Imported> {
    let gltf::Gltf { document, blob } = file;
    let buffers = gltf::import_buffers(&document, base, blob)?;
    let truthful = document.views().all(|view| {
        let end = view.offset().checked_add(view.length());
        end.is_some_and(|end| end <= buffers[view.buffer().index()].len())
    });
    if !truthful {
        return Err(gltf::Error::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "a buffer view reaches past the end of its buffer",
        )));
    }
    // Without a base directory the crate refuses every image URI, including
    // the ones that carry the image itself. Those need no directory.
    let embedded = document.images().all(|image| match image.source() {
        gltf::image::Source::Uri { uri, .. } => uri.starts_with("data:"),
        gltf::image::Source::View { .. } => true,
    });
    let base = base.or(embedded.then_some(std::path::Path::new("")));
    let images = gltf::import_images(&document, base, &buffers)?;
    Ok((document, buffers, images))
}

/// Spawns the default scene of a file the `gltf` crate has read.
fn spawn_imported(
    scene: &mut Scene,
    assets: &mut Assets,
    path: &str,
    imported: gltf::Result<Imported>,
    fallback_texture: TextureHandle,
) -> Result<Vec<Entity>> {
    let (document, buffers, images) = imported.map_err(|e| Error::GltfLoad {
        path: path.to_string(),
        reason: e.to_string(),
    })?;

    let root_nodes: Vec<_> = document
        .default_scene()
        .or_else(|| document.scenes().next())
        .ok_or_else(|| Error::EmptyGltfScene {
            path: path.to_string(),
        })?
        .nodes()
        .collect();

    if root_nodes.is_empty() {
        return Err(Error::EmptyGltfScene {
            path: path.to_string(),
        });
    }

    let mut spawned = Vec::new();
    let mut image_textures = vec![None; images.len()];
    let white_texture = assets.add_texture(Texture::white());
    for node in root_nodes {
        spawn_node(
            scene,
            assets,
            path,
            &buffers,
            &images,
            &mut image_textures,
            fallback_texture,
            white_texture,
            &node,
            None,
            &mut spawned,
        )?;
    }
    Ok(spawned)
}

/// Spawns one node and recurses into its children, wiring each child's
/// [`Parent`] to the entity just spawned for `node`.
#[allow(clippy::too_many_arguments)] // one caller, each argument threads a
// distinct piece of state through the recursion; a struct would just be
// destructured back into these same names at every call site.
fn spawn_node(
    scene: &mut Scene,
    assets: &mut Assets,
    path: &str,
    buffers: &[gltf::buffer::Data],
    images: &[gltf::image::Data],
    image_textures: &mut [Option<TextureHandle>],
    fallback_texture: TextureHandle,
    white_texture: TextureHandle,
    node: &gltf::Node,
    parent: Option<Entity>,
    spawned: &mut Vec<Entity>,
) -> Result<()> {
    let transform = local_transform(path, node)?;
    let entity = scene.world.spawn();
    scene.world.insert(entity, transform);
    if let Some(parent) = parent {
        scene.world.insert(entity, Parent(parent));
    }

    spawn_mesh_primitives(
        scene,
        assets,
        path,
        buffers,
        images,
        image_textures,
        node,
        entity,
        fallback_texture,
        white_texture,
    )?;

    spawned.push(entity);

    for child in node.children() {
        spawn_node(
            scene,
            assets,
            path,
            buffers,
            images,
            image_textures,
            fallback_texture,
            white_texture,
            &child,
            Some(entity),
            spawned,
        )?;
    }
    Ok(())
}

/// Registers each supported primitive as a separate drawable entity.
///
/// The first drawable shares the node entity and its transform. Additional
/// drawables are identity-transform children, so they inherit the node's
/// world transform while remaining separate for per-primitive materials.
#[allow(clippy::too_many_arguments)]
fn spawn_mesh_primitives(
    scene: &mut Scene,
    assets: &mut Assets,
    path: &str,
    buffers: &[gltf::buffer::Data],
    images: &[gltf::image::Data],
    image_textures: &mut [Option<TextureHandle>],
    node: &gltf::Node,
    node_entity: Entity,
    fallback_texture: TextureHandle,
    white_texture: TextureHandle,
) -> Result<()> {
    let Some(mesh) = node.mesh() else {
        return Ok(());
    };

    let mut node_has_drawable = false;
    let get_buffer_data =
        |buffer: gltf::Buffer| buffers.get(buffer.index()).map(|d| d.0.as_slice());

    let mesh_index = mesh.index();
    for primitive in mesh.primitives() {
        let primitive_index = primitive.index();
        let imported_mesh =
            Mesh::from_gltf_primitive(&primitive, get_buffer_data).map_err(|reason| {
                Error::GltfPrimitive {
                    path: path.to_string(),
                    node: node.name().unwrap_or("<unnamed>").to_string(),
                    mesh_index,
                    primitive_index,
                    reason,
                }
            })?;
        let mesh_handle: MeshHandle = assets.add_mesh(imported_mesh);
        let renderer = renderer_for_primitive(
            assets,
            path,
            node,
            images,
            image_textures,
            &primitive,
            mesh_handle,
            fallback_texture,
            white_texture,
        )?;

        if !node_has_drawable {
            scene.world.insert(node_entity, renderer);
            node_has_drawable = true;
            continue;
        }

        let primitive_entity = scene.world.spawn();
        scene.world.insert(primitive_entity, Transform::IDENTITY);
        scene.world.insert(primitive_entity, Parent(node_entity));
        scene.world.insert(primitive_entity, renderer);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn renderer_for_primitive(
    assets: &mut Assets,
    path: &str,
    node: &gltf::Node,
    images: &[gltf::image::Data],
    image_textures: &mut [Option<TextureHandle>],
    primitive: &gltf::Primitive,
    mesh: MeshHandle,
    fallback_texture: TextureHandle,
    white_texture: TextureHandle,
) -> Result<MeshRenderer> {
    let material = primitive.material();
    let Some(_material_index) = material.index() else {
        return Ok(MeshRenderer::new(mesh, fallback_texture));
    };

    let pbr = material.pbr_metallic_roughness();
    let factor = pbr.base_color_factor();
    let tint = color_factor_to_tint(factor);
    let texture = if let Some(info) = pbr.base_color_texture() {
        if info.tex_coord() != 0 {
            return Err(Error::UnsupportedGltfTexCoord {
                path: path.to_string(),
                node: node.name().unwrap_or("<unnamed>").to_string(),
                tex_coord: info.tex_coord(),
            });
        }

        let image_index = info.texture().source().index();
        let cached_texture =
            image_textures
                .get_mut(image_index)
                .ok_or_else(|| Error::GltfLoad {
                    path: path.to_string(),
                    reason: format!("material references missing image {image_index}"),
                })?;
        if let Some(texture) = *cached_texture {
            texture
        } else {
            let image = images.get(image_index).ok_or_else(|| Error::GltfLoad {
                path: path.to_string(),
                reason: format!("material references missing image data {image_index}"),
            })?;
            let texture = assets.add_texture(Texture::from_gltf_image(path, image)?);
            *cached_texture = Some(texture);
            texture
        }
    } else {
        white_texture
    };

    Ok(MeshRenderer::new(mesh, texture).with_tint(tint))
}

/// Packs the RGB components of a glTF base color factor into `0x00RRGGBB`.
fn color_factor_to_tint(factor: [f32; 4]) -> u32 {
    let channel = |value: f32| (value.clamp(0.0, 1.0) * 255.0).round() as u32;
    (channel(factor[0]) << 16) | (channel(factor[1]) << 8) | channel(factor[2])
}

/// Converts one node's glTF transform into a [`Transform`].
fn local_transform(path: &str, node: &gltf::Node) -> Result<Transform> {
    let (translation, rotation, scale) = node.transform().decomposed();

    let rotation = quaternion_to_euler(rotation).ok_or_else(|| Error::InvalidNodeRotation {
        path: path.to_string(),
        node: node.name().unwrap_or("<unnamed>").to_string(),
    })?;

    Ok(Transform::from_translation(Vec3d::new(
        translation[0] as f64,
        translation[1] as f64,
        translation[2] as f64,
    ))
    .with_rotation(rotation)
    .with_scale(Vec3d::new(
        scale[0] as f64,
        scale[1] as f64,
        scale[2] as f64,
    )))
}

/// Converts a glTF quaternion to the engine's yaw (`Y`), pitch (`X`), roll
/// (`Z`) Euler convention, matching `Ry * Rx * Rz` in [`Transform::matrix`].
fn quaternion_to_euler(rotation: [f32; 4]) -> Option<Vec3d> {
    let [x, y, z, w] = rotation.map(f64::from);
    let length = (x * x + y * y + z * z + w * w).sqrt();
    if !length.is_finite() || length <= f64::EPSILON {
        return None;
    }

    let (x, y, z, w) = (x / length, y / length, z / length, w / length);
    let r11 = 1.0 - 2.0 * (y * y + z * z);
    let r12 = 2.0 * (x * y - z * w);
    let r13 = 2.0 * (x * z + y * w);
    let r21 = 2.0 * (x * y + z * w);
    let r22 = 1.0 - 2.0 * (x * x + z * z);
    let r23 = 2.0 * (y * z - x * w);
    let r33 = 1.0 - 2.0 * (x * x + y * y);

    let pitch = (-r23).clamp(-1.0, 1.0).asin();
    let (yaw, roll) = if pitch.cos().abs() > 1e-8 {
        (r13.atan2(r33), r21.atan2(r22))
    } else {
        // At gimbal lock yaw and roll are not unique. Fix roll to zero and
        // preserve the same combined orientation in yaw.
        ((pitch.sin() * r12).atan2(r11), 0.0)
    };

    Some(Vec3d::new(pitch, yaw, roll))
}

/// Gira `v` pelo quaternion `[x, y, z, w]` direto pela definição
/// (`v + 2w(q × v) + 2q × (q × v)`), sem passar por matriz nem por Euler.
#[cfg(test)]
fn rotate_by_quaternion([x, y, z, w]: [f64; 4], v: Vec3d) -> Vec3d {
    let q = Vec3d::new(x, y, z);
    let t = q.cross(&v) * 2.0;
    v + t * w + q.cross(&t)
}

/// Eixos isolados, combinações, trava de cardã (pitch de ±90°) e quaternions
/// sem normalizar: a matriz do `Transform` gira os três eixos como o arquivo.
#[test]
fn quaternion_rotations_survive_the_conversion() {
    let axes = [
        Vec3d::new(1.0, 0.0, 0.0),
        Vec3d::new(0.0, 1.0, 0.0),
        Vec3d::new(0.0, 0.0, 1.0),
    ];
    let directions = [
        axes[0],
        axes[1],
        axes[2],
        Vec3d::new(1.0, 1.0, 0.0),
        Vec3d::new(-1.0, 2.0, 0.5),
        Vec3d::new(0.3, -0.2, -1.0),
    ];
    for axis in directions.map(|direction| direction.normalize()) {
        for degrees in [-180.0_f64, -90.0, -37.0, 0.0, 12.5, 90.0, 135.0, 180.0] {
            for length in [1.0, 2.5] {
                let (sin, cos) = (degrees.to_radians() / 2.0).sin_cos();
                let quaternion = [axis.x() * sin, axis.y() * sin, axis.z() * sin, cos];

                let euler = quaternion_to_euler(quaternion.map(|c| (c * length) as f32))
                    .expect("quaternion válido");
                let matrix = Transform::IDENTITY.with_rotation(euler).matrix();

                for v in axes {
                    let expected = rotate_by_quaternion(quaternion, v);
                    let error = (matrix.transform_direction(v) - expected).length();
                    // Perto de ±90° de pitch o arco-seno amplia o
                    // arredondamento do `f32` do arquivo para ~3e-4.
                    assert!(error < 1e-3, "{degrees}° em {axis:?}: erro {error}");
                }
            }
        }
    }
}

/// Sem rotação, os ângulos saem exatamente zero.
#[test]
fn identity_quaternion_becomes_no_rotation() {
    assert_eq!(quaternion_to_euler([0.0, 0.0, 0.0, 1.0]), Some(Vec3d::ZERO));
}

/// Quaternion nulo ou com `NaN` não representa rotação nenhuma.
#[test]
fn invalid_quaternions_are_refused() {
    assert_eq!(quaternion_to_euler([0.0; 4]), None);
    assert_eq!(quaternion_to_euler([f32::NAN, 0.0, 0.0, 1.0]), None);
}

/// O mesmo arquivo, lido do disco ou da memória, gera a mesma cena.
#[test]
fn a_scene_in_memory_matches_the_one_on_disk() {
    const PATH: &str = "src/assets/tests/two_node_triangle.gltf";
    let spawn = |from_disk: bool| {
        let (mut scene, mut assets) = (Scene::new(), Assets::new());
        let texture = assets.add_texture(Texture::white());
        let spawned = if from_disk {
            spawn_gltf_scene(&mut scene, &mut assets, PATH, texture)
        } else {
            let bytes = std::fs::read(PATH).unwrap();
            spawn_gltf_bytes(&mut scene, &mut assets, "memória", &bytes, texture)
        }
        .unwrap();
        (spawned, scene.bounding_box(&assets))
    };
    assert_eq!(spawn(true), spawn(false));
}

/// Bytes que não são glTF viram erro com o nome dado, não panic.
#[test]
fn garbage_in_memory_is_an_error() {
    for bytes in [&b""[..], b"glTF", b"{}", &[0xFF; 64]] {
        let (mut scene, mut assets) = (Scene::new(), Assets::new());
        let texture = assets.add_texture(Texture::white());
        let error = spawn_gltf_bytes(&mut scene, &mut assets, "lixo.glb", bytes, texture);
        assert!(error.unwrap_err().to_string().contains("lixo.glb"));
    }
}

/// Números trocados ao acaso na descrição da cena: erro ou cena, nunca panic.
#[test]
fn files_that_lie_about_their_sizes_never_panic() {
    let original = std::fs::read("web/site/models/avocado.glb").unwrap();
    let mut seed = 0x2545_F491_4F6C_DD1D_u64;
    let mut next = |bound: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % bound as u64) as usize
    };
    let json = u32::from_le_bytes(original[12..16].try_into().unwrap()) as usize;
    // Só dígitos: o JSON continua válido, mas índices, tamanhos e posições
    // passam a mentir.
    let digits: Vec<_> = (20..20 + json)
        .filter(|&i| original[i].is_ascii_digit())
        .collect();

    let (mut loaded, mut refused) = (0, 0);
    for _ in 0..150 {
        let mut bytes = original.clone();
        for _ in 0..=next(2) {
            bytes[digits[next(digits.len())]] = b'0' + next(10) as u8;
        }
        // O validador da própria `gltf` 1.4.1 entra em panic com alguns índices
        // fora da lista. Isso acontece antes do código daqui.
        if std::panic::catch_unwind(|| gltf::Gltf::from_slice(&bytes).is_ok()).is_err() {
            continue;
        }
        let (mut scene, mut assets) = (Scene::new(), Assets::new());
        let texture = assets.add_texture(Texture::white());
        match spawn_gltf_bytes(&mut scene, &mut assets, "trocado", &bytes, texture) {
            Ok(_) => loaded += 1,
            Err(_) => refused += 1,
        }
    }
    assert!(
        loaded > 20 && refused > 20,
        "{loaded} abertos, {refused} recusados"
    );
}

#[test]
fn spawn_gltf_scene_wires_parent_and_mesh() {
    let mut assets = Assets::new();
    let mut scene = Scene::new();
    let texture = assets.add_texture(crate::assets::Texture::white());

    let spawned = spawn_gltf_scene(
        &mut scene,
        &mut assets,
        "src/assets/tests/two_node_triangle.gltf",
        texture,
    )
    .unwrap();

    assert_eq!(spawned.len(), 2);
    assert_eq!(assets.mesh_count(), 1);
    let (root, child) = (spawned[0], spawned[1]);

    assert!(scene.world.contains::<MeshRenderer>(root));
    assert!(!scene.world.contains::<MeshRenderer>(child));
    assert_eq!(scene.world.get::<Parent>(child), Some(&Parent(root)));

    let child_pos = crate::scene::world_matrix(&scene.world, child).transform_point(Vec3d::ZERO);
    assert!((child_pos.x() - 2.0).abs() < 1e-6);
}
