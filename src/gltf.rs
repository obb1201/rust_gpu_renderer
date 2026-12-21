//! A small, hand-written reader for glTF 2.0 files (`.gltf` with external `.bin` buffers).
//!
//! A `.gltf` file is JSON. It does not hold the vertex data itself: that sits in
//! binary files (`.bin`), and the JSON says how to read it, in three steps:
//!
//! ```text
//! buffer      a whole binary file, as bytes                  "Sponza.bin, 9528220 bytes"
//! bufferView  a slice of a buffer                            "bytes 1000 to 5000 of buffer 0"
//! accessor    how to read a buffer view as a typed array     "300 items, each 3 floats (VEC3)"
//! ```
//!
//! A mesh "primitive" (one draw: a set of triangles with one material) names an
//! accessor for each vertex attribute (POSITION, NORMAL, ...) and one for the indices.
//! Nodes place meshes in the world. They form a tree, and each node's matrix is
//! applied on top of its parent's.
//!
//! Materials name their textures in three steps too:
//!
//! ```text
//! material.baseColorTexture.index -> textures[i]   a texture: an image plus a sampler
//! textures[i].source              -> images[j]     the picture file, "1234.jpg"
//! ```
//!
//! We read only what the renderer uses: POSITION and NORMAL (floats), TEXCOORD_0 (the
//! texture coordinates), TANGENT, indices (u8, u16 or u32), triangle lists, the node
//! tree, and each material's metallic-roughness factors and textures (base colour,
//! metallic-roughness, normal, occlusion, emissive) and alpha mode. Anything else that
//! would change the result (sparse accessors, other primitive modes, GLB files,
//! embedded `data:` buffers or images, a second set of texture coordinates) gives a
//! clear error instead of a wrong picture. Every read from a buffer is checked first,
//! so a broken file gives an error, not a panic.
//!
//! The JSON is read with `serde`: we write Rust structs with the same shape as the
//! JSON, and `#[derive(Deserialize)]` writes the code that fills them in. Fields that
//! the file has but our structs don't are skipped.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

use serde::Deserialize;

use crate::math::{Mat4, Vec3};
use crate::mips::mip_sizes;
use crate::parallel;
use crate::scene::{
    AlphaMode, Encoding, Image, ImageId, Instance, Material, MaterialId, Mesh, MeshId,
    NormalTexture, OcclusionTexture, Scene,
};
use crate::vertex::Vertex;

// glTF names each number type with a code taken from OpenGL.
const UNSIGNED_BYTE: u32 = 5121;
const UNSIGNED_SHORT: u32 = 5123;
const UNSIGNED_INT: u32 = 5125;
const FLOAT: u32 = 5126;

/// Primitive mode 4: every 3 indices make one triangle. The default in glTF.
const TRIANGLES: u32 = 4;

// Sampler settings, also OpenGL codes. LINEAR blends the 4 nearest texture pixels.
// LINEAR_MIPMAP_LINEAR does that in the two nearest mip levels and blends those too
// ("trilinear"). REPEAT tiles the texture when a UV goes past 0 or 1.
const LINEAR: u32 = 9729;
const LINEAR_MIPMAP_LINEAR: u32 = 9987;
const REPEAT: u32 = 10497;

/// The colour of a material that gives none, and of primitives with no material.
const WHITE: [f32; 4] = [1.0, 1.0, 1.0, 1.0];

// The structs below mirror the parts of the glTF JSON that we read.
// `rename_all = "camelCase"` maps a Rust field like `buffer_view` to the JSON key
// `bufferView`. `#[serde(default)]` means "if the key is missing, use the default":
// an empty list, `None` or 0. glTF leaves out many keys when they have their usual value.

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Document {
    asset: Asset,
    /// The scene to show, when the file has several.
    scene: Option<usize>,
    #[serde(default)]
    scenes: Vec<SceneDef>,
    #[serde(default)]
    nodes: Vec<Node>,
    #[serde(default)]
    meshes: Vec<MeshDef>,
    #[serde(default)]
    accessors: Vec<Accessor>,
    #[serde(default)]
    buffer_views: Vec<BufferView>,
    #[serde(default)]
    buffers: Vec<Buffer>,
    #[serde(default)]
    materials: Vec<MaterialDef>,
    #[serde(default)]
    textures: Vec<TextureDef>,
    #[serde(default)]
    images: Vec<ImageDef>,
    #[serde(default)]
    samplers: Vec<SamplerDef>,
}

#[derive(Deserialize)]
struct Asset {
    version: String,
}

#[derive(Deserialize)]
struct SceneDef {
    /// The root nodes of this scene.
    #[serde(default)]
    nodes: Vec<usize>,
}

#[derive(Deserialize)]
struct Node {
    #[serde(default)]
    children: Vec<usize>,
    mesh: Option<usize>,
    /// A whole 4x4 matrix, column by column. A node has either this or the three below.
    matrix: Option<[f32; 16]>,
    translation: Option<[f32; 3]>,
    /// A quaternion: x, y, z, w.
    rotation: Option<[f32; 4]>,
    scale: Option<[f32; 3]>,
}

#[derive(Deserialize)]
struct MeshDef {
    primitives: Vec<Primitive>,
}

#[derive(Deserialize)]
struct Primitive {
    /// Attribute name (like "POSITION") to accessor index.
    attributes: HashMap<String, usize>,
    indices: Option<usize>,
    material: Option<usize>,
    // `default = "..."` names a function that gives the value when the key is missing.
    #[serde(default = "triangles")]
    mode: u32,
}

fn triangles() -> u32 {
    TRIANGLES
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Accessor {
    /// With no buffer view, all values are zero. We don't support that.
    buffer_view: Option<usize>,
    /// Where the first item starts, counted from the start of the buffer view.
    #[serde(default)]
    byte_offset: usize,
    /// The number type of each part (see the codes at the top of this file).
    component_type: u32,
    /// The number of items (for example, vertices).
    count: usize,
    /// How many parts each item has: "SCALAR" (1), "VEC2", "VEC3" or "VEC4".
    /// `type` is a Rust keyword, so the field has another name.
    #[serde(rename = "type")]
    kind: String,
    /// Sparse accessors store only the items that differ from a base. Not supported.
    /// We only check whether the key is there, so any JSON value is accepted.
    sparse: Option<serde_json::Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BufferView {
    buffer: usize,
    #[serde(default)]
    byte_offset: usize,
    byte_length: usize,
    /// Bytes from the start of one item to the start of the next. Missing means the
    /// items are packed with no gap. A stride larger than an item lets several
    /// attributes share one buffer view, item by item ("interleaved").
    byte_stride: Option<usize>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Buffer {
    /// The file that holds the bytes, relative to the `.gltf` file.
    uri: Option<String>,
    byte_length: usize,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MaterialDef {
    pbr_metallic_roughness: Option<PbrMetallicRoughness>,
    /// "OPAQUE", "MASK" or "BLEND".
    #[serde(default = "opaque")]
    alpha_mode: String,
    /// Used only with "MASK": pixels with less alpha than this are not drawn.
    #[serde(default = "half")]
    alpha_cutoff: f32,
    normal_texture: Option<TextureInfo>,
    occlusion_texture: Option<TextureInfo>,
    emissive_texture: Option<TextureInfo>,
    #[serde(default)]
    emissive_factor: [f32; 3],
}

fn opaque() -> String {
    "OPAQUE".to_string()
}

fn half() -> f32 {
    0.5
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PbrMetallicRoughness {
    #[serde(default = "white")]
    base_color_factor: [f32; 4],
    base_color_texture: Option<TextureInfo>,
    #[serde(default = "one")]
    metallic_factor: f32,
    #[serde(default = "one")]
    roughness_factor: f32,
    metallic_roughness_texture: Option<TextureInfo>,
}

fn white() -> [f32; 4] {
    WHITE
}

fn one() -> f32 {
    1.0
}

/// A material's link to a texture.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TextureInfo {
    /// The texture's position in `textures`.
    index: usize,
    /// Which set of texture coordinates to use: 0 means TEXCOORD_0.
    #[serde(default)]
    tex_coord: u32,
    /// Only in a `normalTexture`: scales X and Y of the sampled normal.
    #[serde(default = "one")]
    scale: f32,
    /// Only in an `occlusionTexture`: how much of the occlusion to apply.
    #[serde(default = "one")]
    strength: f32,
}

#[derive(Deserialize)]
struct TextureDef {
    /// The image's position in `images`. Missing when only an extension gives the
    /// image (for example a compressed GPU format), which we don't support.
    source: Option<usize>,
}

#[derive(Deserialize)]
struct ImageDef {
    /// The picture file, relative to the `.gltf` file. Missing when the picture sits
    /// inside a buffer view instead, which we don't support.
    uri: Option<String>,
}

/// How to read a texture: filters and wrapping. Filters may be left out, which lets
/// the renderer choose. Wrapping defaults to REPEAT.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SamplerDef {
    mag_filter: Option<u32>,
    min_filter: Option<u32>,
    #[serde(default = "repeat")]
    wrap_s: u32,
    #[serde(default = "repeat")]
    wrap_t: u32,
}

fn repeat() -> u32 {
    REPEAT
}

/// Reads a `.gltf` file and the `.bin` files it names.
pub fn load(path: &Path) -> Result<Scene, String> {
    let json =
        std::fs::read_to_string(path).map_err(|e| format!("can't read {}: {e}", path.display()))?;
    // Buffer file names are relative to the folder of the `.gltf` file.
    let folder = path.parent().unwrap_or(Path::new("."));
    parse(&json, folder).map_err(|e| format!("{}: {e}", path.display()))
}

/// Turns the JSON of a `.gltf` file into a `Scene`. `folder` is where its buffer files are.
fn parse(json: &str, folder: &Path) -> Result<Scene, String> {
    let doc: Document = serde_json::from_str(json).map_err(|e| format!("bad glTF JSON: {e}"))?;
    if !doc.asset.version.starts_with("2.") {
        return Err(format!(
            "glTF version {} is not supported, only 2.x",
            doc.asset.version
        ));
    }

    let buffers = doc
        .buffers
        .iter()
        .enumerate()
        .map(|(i, buffer)| load_buffer(buffer, i, folder))
        .collect::<Result<Vec<_>, _>>()?;

    warn_about_samplers(&doc.samplers);

    // Materials keep their glTF numbers: glTF material i becomes MaterialId(i).
    // Reading them only gives each texture they use an `ImageId`; the files are
    // decoded afterwards, all together, which is nearly all of the time spent here.
    let decode_start = Instant::now();
    let mut requests = ImageRequests::default();
    let mut materials = doc
        .materials
        .iter()
        .enumerate()
        .map(|(i, m)| read_material(&doc, m, i, &mut requests))
        .collect::<Result<Vec<_>, _>>()?;
    let images = decode_images(&doc, folder, &requests.list)?;
    if !images.is_empty() {
        // The GPU keeps every mip level: 4 bytes per pixel. MB here is 1,000,000 bytes.
        let bytes: u64 = images
            .iter()
            .flat_map(|image| mip_sizes(image.width, image.height))
            .map(|(w, h)| w as u64 * h as u64 * 4)
            .sum();
        println!(
            "Images: {} decoded in {:.0} ms, {:.1} MB with mips",
            images.len(),
            decode_start.elapsed().as_secs_f64() * 1000.0,
            bytes as f64 / 1e6
        );
    }
    // Added the first time a primitive has no material, then shared by all such primitives.
    let mut default_material: Option<MaterialId> = None;
    // How many primitives took their tangents from the file, and for how many we made them.
    let (mut tangents_from_file, mut tangents_generated) = (0, 0);

    // Each glTF primitive becomes one of our meshes. `mesh_ids[m]` lists the meshes
    // made from glTF mesh `m`, so a node that uses mesh `m` can draw all of them.
    let mut meshes: Vec<Mesh> = Vec::new();
    let mut mesh_ids: Vec<Vec<MeshId>> = Vec::with_capacity(doc.meshes.len());
    for (m, mesh_def) in doc.meshes.iter().enumerate() {
        let mut ids = Vec::with_capacity(mesh_def.primitives.len());
        for (p, primitive) in mesh_def.primitives.iter().enumerate() {
            let material = match primitive.material {
                // Compare with the file's own materials: `materials` may also hold the default.
                Some(i) if i < doc.materials.len() => MaterialId(i as u32),
                Some(i) => return Err(format!("mesh {m} primitive {p}: no material {i}")),
                // `get_or_insert_with` runs the closure only when there is no default yet.
                None => *default_material.get_or_insert_with(|| {
                    materials.push(Material::plain(WHITE));
                    MaterialId(materials.len() as u32 - 1)
                }),
            };
            let has_normal_map = materials[material.0 as usize].normal_texture.is_some();
            let (mesh, tangents) =
                read_primitive(&doc, &buffers, primitive, material, has_normal_map)
                    .map_err(|e| format!("mesh {m} primitive {p}: {e}"))?;
            match tangents {
                Tangents::FromFile => tangents_from_file += 1,
                Tangents::Generated => tangents_generated += 1,
                Tangents::None => {}
            }
            ids.push(MeshId(meshes.len() as u32));
            meshes.push(mesh);
        }
        mesh_ids.push(ids);
    }
    let count = |has: fn(&Material) -> bool| materials.iter().filter(|m| has(m)).count();
    println!(
        "Materials: {} ({} with normal maps, {} with metallic-roughness, {} with occlusion, \
         {} emissive), tangents: {tangents_from_file} from file, {tangents_generated} generated",
        materials.len(),
        count(|m| m.normal_texture.is_some()),
        count(|m| m.metallic_roughness_texture.is_some()),
        count(|m| m.occlusion_texture.is_some()),
        count(Material::is_emissive),
    );

    let instances = place_nodes(&doc, &mesh_ids)?;
    if instances.is_empty() {
        return Err("the scene has no nodes with meshes".to_string());
    }
    Ok(Scene {
        meshes,
        materials,
        instances,
        images,
    })
}

/// Prints a warning for each sampler the renderer does not follow exactly.
///
/// The renderer has one sampler for every texture: repeat wrapping and trilinear
/// filtering, which is what Sponza's only sampler asks for. A file that wants
/// something else (clamping, or blocky "nearest" filtering) still draws, just
/// filtered or wrapped differently from what its author meant.
fn warn_about_samplers(samplers: &[SamplerDef]) {
    for (i, s) in samplers.iter().enumerate() {
        let mag_ok = s.mag_filter.is_none_or(|f| f == LINEAR);
        let min_ok = s
            .min_filter
            .is_none_or(|f| f == LINEAR || f == LINEAR_MIPMAP_LINEAR);
        let wrap_ok = s.wrap_s == REPEAT && s.wrap_t == REPEAT;
        if !(mag_ok && min_ok && wrap_ok) {
            eprintln!(
                "warning: sampler {i} (magFilter {:?}, minFilter {:?}, wrapS {}, wrapT {}) \
                 is drawn with repeat wrapping and trilinear filtering instead",
                s.mag_filter, s.min_filter, s.wrap_s, s.wrap_t
            );
        }
    }
}

/// The images the materials use, each one an `ImageId`. A glTF image used in both
/// encodings (an sRGB colour and linear data) becomes two of our images.
#[derive(Default)]
struct ImageRequests {
    ids: HashMap<(usize, Encoding), ImageId>,
    /// (glTF image, encoding) for each `ImageId`, in the order materials first used them.
    list: Vec<(usize, Encoding)>,
}

/// Turns one glTF material into ours, and gives each texture it uses an `ImageId`.
fn read_material(
    doc: &Document,
    def: &MaterialDef,
    index: usize,
    requests: &mut ImageRequests,
) -> Result<Material, String> {
    let err = |message: String| format!("material {index}: {message}");
    let pbr = def.pbr_metallic_roughness.as_ref();
    let mut image =
        |info: &TextureInfo, encoding| texture_image(doc, info, encoding, requests).map_err(err);
    // glTF says which textures hold colours (sRGB) and which hold data (linear).
    // `transpose` turns `Option<Result<..>>` into `Result<Option<..>>`, so `?` can
    // return an error while "no texture" stays `None`.
    let base_color_texture = pbr
        .and_then(|pbr| pbr.base_color_texture.as_ref())
        .map(|info| image(info, Encoding::Srgb))
        .transpose()?;
    let metallic_roughness_texture = pbr
        .and_then(|pbr| pbr.metallic_roughness_texture.as_ref())
        .map(|info| image(info, Encoding::Linear))
        .transpose()?;
    let normal_texture = match &def.normal_texture {
        Some(info) => Some(NormalTexture {
            image: image(info, Encoding::Linear)?,
            scale: info.scale,
        }),
        None => None,
    };
    let occlusion_texture = match &def.occlusion_texture {
        Some(info) => Some(OcclusionTexture {
            image: image(info, Encoding::Linear)?,
            strength: info.strength,
        }),
        None => None,
    };
    let emissive_texture = def
        .emissive_texture
        .as_ref()
        .map(|info| image(info, Encoding::Srgb))
        .transpose()?;
    let alpha = match def.alpha_mode.as_str() {
        "OPAQUE" => AlphaMode::Opaque,
        "MASK" => AlphaMode::Mask {
            cutoff: def.alpha_cutoff,
        },
        // Half-transparent surfaces (glass, smoke) must be drawn after everything
        // else and sorted back to front. That is not built yet, so draw them solid.
        "BLEND" => {
            eprintln!("warning: material {index} has alphaMode BLEND, drawn as OPAQUE");
            AlphaMode::Opaque
        }
        other => return Err(err(format!("unknown alphaMode {other}"))),
    };
    Ok(Material {
        base_color: pbr.map_or(WHITE, |pbr| pbr.base_color_factor),
        base_color_texture,
        metallic_factor: pbr.map_or(1.0, |pbr| pbr.metallic_factor),
        roughness_factor: pbr.map_or(1.0, |pbr| pbr.roughness_factor),
        metallic_roughness_texture,
        normal_texture,
        occlusion_texture,
        emissive_texture,
        emissive_factor: def.emissive_factor,
        alpha,
    })
}

/// Follows a material's texture link to its image (`textures[i].source`), checks that
/// the image is a file we can read, and returns its id in `encoding`.
fn texture_image(
    doc: &Document,
    info: &TextureInfo,
    encoding: Encoding,
    requests: &mut ImageRequests,
) -> Result<ImageId, String> {
    if info.tex_coord != 0 {
        return Err(format!(
            "texture {} uses TEXCOORD_{}; only TEXCOORD_0 is supported",
            info.index, info.tex_coord
        ));
    }
    let texture = doc
        .textures
        .get(info.index)
        .ok_or(format!("no texture {}", info.index))?;
    let source = texture.source.ok_or(format!(
        "texture {} has no source image; textures that only an extension gives are not supported",
        info.index
    ))?;
    let image = doc
        .images
        .get(source)
        .ok_or(format!("texture {}: no image {source}", info.index))?;
    let uri = image.uri.as_deref().ok_or(format!(
        "image {source} has no uri; images inside a buffer view are not supported"
    ))?;
    if uri.starts_with("data:") {
        return Err(format!(
            "image {source}: embedded data: URIs are not supported, only image files"
        ));
    }
    let next = ImageId(requests.list.len() as u32);
    let id = *requests.ids.entry((source, encoding)).or_insert(next);
    if id == next {
        requests.list.push((source, encoding));
    }
    Ok(id)
}

/// Decodes the image files that `list` names, each file once, on all CPU cores, and
/// returns one `Image` per item of `list`.
fn decode_images(
    doc: &Document,
    folder: &Path,
    list: &[(usize, Encoding)],
) -> Result<Vec<Image>, String> {
    // Each glTF image once, in the order of first use. `texture_image` checked the uris.
    let mut sources: Vec<usize> = Vec::new();
    for &(source, _) in list {
        if !sources.contains(&source) {
            sources.push(source);
        }
    }
    let paths: Vec<PathBuf> = sources
        .iter()
        .map(|&s| folder.join(doc.images[s].uri.as_deref().unwrap_or_default()))
        .collect();

    // Decoding is nearly all of the load time, and each file is independent.
    let decoded = parallel::map(&paths, |path| decode_image(path));
    // The first file that failed, in file order, so the error is the same every run.
    let mut decoded = decoded
        .into_iter()
        .map(|result| result.map(Some))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(list
        .iter()
        .enumerate()
        .map(|(k, &(source, encoding))| {
            let i = sources.iter().position(|&s| s == source).unwrap();
            // A file used in both encodings is copied for its first use, moved for its last.
            let used_again = list[k + 1..].iter().any(|&(s, _)| s == source);
            let rgba = if used_again {
                decoded[i].clone()
            } else {
                decoded[i].take()
            }
            .unwrap();
            Image {
                width: rgba.width(),
                height: rgba.height(),
                rgba8: rgba.into_raw(),
                encoding,
            }
        })
        .collect())
}

/// Reads a PNG or JPEG file and turns it into 4 bytes per pixel (RGBA), whatever the
/// file stores (grey, RGB without alpha, 16 bits per channel, ...). The `image`
/// crate does the decoding. The bytes stay as they are in the file.
fn decode_image(path: &Path) -> Result<image::RgbaImage, String> {
    let fail = |e: String| format!("can't decode image {}: {e}", path.display());
    // `with_guessed_format` looks at the file's first bytes, so a JPEG named `.png`
    // still decodes.
    let decoded = image::ImageReader::open(path)
        .and_then(|reader| reader.with_guessed_format())
        .map_err(|e| fail(e.to_string()))?
        .decode()
        .map_err(|e| fail(e.to_string()))?;
    Ok(decoded.into_rgba8())
}

/// Reads one buffer's file. Only plain relative file names are supported.
fn load_buffer(buffer: &Buffer, index: usize, folder: &Path) -> Result<Vec<u8>, String> {
    let uri = buffer.uri.as_deref().ok_or(format!(
        "buffer {index} has no uri; binary .glb files are not supported"
    ))?;
    if uri.starts_with("data:") {
        return Err(format!(
            "buffer {index}: embedded data: URIs are not supported, only .bin files"
        ));
    }
    let path = folder.join(uri);
    let mut bytes =
        std::fs::read(&path).map_err(|e| format!("can't read {}: {e}", path.display()))?;
    if bytes.len() < buffer.byte_length {
        return Err(format!(
            "{} has {} bytes, but the glTF says {}",
            path.display(),
            bytes.len(),
            buffer.byte_length
        ));
    }
    // A file can be a little longer (padding). Only `byte_length` bytes belong to the buffer.
    bytes.truncate(buffer.byte_length);
    Ok(bytes)
}

/// Where a mesh's tangents came from.
enum Tangents {
    FromFile,
    /// Made with MikkTSpace, because the material has a normal map and the file has no tangents.
    Generated,
    /// Neither: every vertex has `Vertex::NO_TANGENT`.
    None,
}

/// Turns one glTF primitive into a mesh: reads its positions, normals, texture
/// coordinates, tangents and indices. `has_normal_map` says whether its material has
/// one, which needs tangents: without TANGENT in the file they are generated.
fn read_primitive(
    doc: &Document,
    buffers: &[Vec<u8>],
    primitive: &Primitive,
    material: MaterialId,
    has_normal_map: bool,
) -> Result<(Mesh, Tangents), String> {
    if primitive.mode != TRIANGLES {
        return Err(format!(
            "mode {} is not supported, only 4 (triangles)",
            primitive.mode
        ));
    }
    let attribute = |name: &str| {
        primitive
            .attributes
            .get(name)
            .copied()
            .ok_or(format!("has no {name} attribute"))
    };
    let positions = read_floats::<3>(doc, buffers, attribute("POSITION")?)?;
    // We could work out normals ourselves, as `obj.rs` does, but glTF exporters
    // nearly always write them. Asking for them keeps this reader small.
    let normals = read_floats::<3>(doc, buffers, attribute("NORMAL")?)?;
    if normals.len() != positions.len() {
        return Err(format!(
            "has {} positions but {} normals",
            positions.len(),
            normals.len()
        ));
    }
    // Without texture coordinates every corner reads the texture's top-left pixel,
    // which is fine for a material with no texture.
    let uvs = match primitive.attributes.get("TEXCOORD_0") {
        Some(&accessor) => read_uvs(doc, buffers, accessor)?,
        None => vec![[0.0, 0.0]; positions.len()],
    };
    if uvs.len() != positions.len() {
        return Err(format!(
            "has {} positions but {} texture coordinates",
            positions.len(),
            uvs.len()
        ));
    }
    let file_tangents = match primitive.attributes.get("TANGENT") {
        Some(&accessor) => Some(read_floats::<4>(doc, buffers, accessor)?),
        None => None,
    };
    if let Some(tangents) = &file_tangents
        && tangents.len() != positions.len()
    {
        return Err(format!(
            "has {} positions but {} tangents",
            positions.len(),
            tangents.len()
        ));
    }

    let indices = match primitive.indices {
        Some(accessor) => read_indices(doc, buffers, accessor)?,
        // Without indices, the vertices are used in order: 0, 1, 2, ...
        None => (0..positions.len() as u32).collect(),
    };
    if indices.len() % 3 != 0 {
        return Err(format!(
            "has {} indices, which is not a whole number of triangles",
            indices.len()
        ));
    }
    // The GPU would read outside the mesh with a bad index, so check them all here.
    if let Some(bad) = indices.iter().find(|&&i| i as usize >= positions.len()) {
        return Err(format!(
            "index {bad} is past the last vertex ({} vertices)",
            positions.len()
        ));
    }

    let vertices: Vec<Vertex> = (0..positions.len())
        .map(|i| Vertex {
            position: positions[i],
            normal: normals[i],
            uv: uvs[i],
            tangent: file_tangents.as_ref().map_or(Vertex::NO_TANGENT, |t| t[i]),
        })
        .collect();
    let (vertices, indices, tangents) = if file_tangents.is_some() {
        (vertices, indices, Tangents::FromFile)
    } else if !has_normal_map {
        (vertices, indices, Tangents::None)
    } else if let Some((vertices, indices)) = generate_tangents(&vertices, &indices) {
        (vertices, indices, Tangents::Generated)
    } else {
        eprintln!("warning: MikkTSpace could not make tangents; the normal map will be wrong");
        (vertices, indices, Tangents::None)
    };
    let mesh = Mesh {
        vertices,
        indices,
        material,
    };
    Ok((mesh, tangents))
}

/// Makes MikkTSpace tangents, the ones glTF asks for when a file has none, so a
/// normal map baked against them looks right.
///
/// MikkTSpace gives every triangle corner its own tangent, and corners that share a
/// vertex can need different ones (at a UV seam or where a texture is mirrored). So
/// the mesh is first split into one vertex per corner, and corners that came out
/// exactly the same are merged again afterwards. Returns `None` if MikkTSpace fails.
fn generate_tangents(vertices: &[Vertex], indices: &[u32]) -> Option<(Vec<Vertex>, Vec<u32>)> {
    struct Corners(Vec<Vertex>);
    impl mikktspace::Geometry for Corners {
        fn num_faces(&self) -> usize {
            self.0.len() / 3
        }
        fn num_vertices_of_face(&self, _face: usize) -> usize {
            3
        }
        fn position(&self, face: usize, vert: usize) -> [f32; 3] {
            self.0[face * 3 + vert].position
        }
        fn normal(&self, face: usize, vert: usize) -> [f32; 3] {
            self.0[face * 3 + vert].normal
        }
        // MikkTSpace puts the UV origin at the bottom-left, glTF at the top-left. With
        // v as it is, every w would come out with the wrong sign.
        fn tex_coord(&self, face: usize, vert: usize) -> [f32; 2] {
            let [u, v] = self.0[face * 3 + vert].uv;
            [u, 1.0 - v]
        }
        fn set_tangent_encoded(&mut self, tangent: [f32; 4], face: usize, vert: usize) {
            self.0[face * 3 + vert].tangent = tangent;
        }
    }

    let mut corners = Corners(indices.iter().map(|&i| vertices[i as usize]).collect());
    if !mikktspace::generate_tangents(&mut corners) {
        return None;
    }
    // Merge corners whose bytes are identical. The triangles keep their corner order.
    let mut merged: Vec<Vertex> = Vec::new();
    let mut ids: HashMap<[u32; 12], u32> = HashMap::new();
    let indices = corners
        .0
        .iter()
        .map(|corner| {
            *ids.entry(bytemuck::cast(*corner)).or_insert_with(|| {
                merged.push(*corner);
                merged.len() as u32 - 1
            })
        })
        .collect();
    Some((merged, indices))
}

/// Where an accessor's items sit, after `accessor_data` checked that all of them are
/// inside the buffer. Item `i` is the `item_size` bytes starting at `start + i * stride`.
struct AccessorData<'a> {
    // `'a` is a lifetime: it says `bytes` borrows from the loaded buffers, so this
    // struct can't outlive them. Borrowing avoids copying the whole buffer.
    bytes: &'a [u8],
    start: usize,
    stride: usize,
    item_size: usize,
    count: usize,
    component_type: u32,
}

impl<'a> AccessorData<'a> {
    /// The bytes of item `i`. `i` must be less than `count`.
    fn item(&self, i: usize) -> &'a [u8] {
        let at = self.start + i * self.stride;
        &self.bytes[at..at + self.item_size]
    }
}

/// Finds accessor `index`, checks that it has the `kind` we expect ("SCALAR", "VEC2",
/// "VEC3" or "VEC4"), and checks that every item it describes lies inside its buffer view,
/// and the view inside its buffer.
fn accessor_data<'a>(
    doc: &Document,
    buffers: &'a [Vec<u8>],
    index: usize,
    kind: &str,
) -> Result<AccessorData<'a>, String> {
    let accessor = doc
        .accessors
        .get(index)
        .ok_or(format!("no accessor {index}"))?;
    let err = |message: String| format!("accessor {index}: {message}");
    if accessor.sparse.is_some() {
        return Err(err("sparse accessors are not supported".to_string()));
    }
    if accessor.kind != kind {
        return Err(err(format!("type is {}, expected {kind}", accessor.kind)));
    }
    let parts = match accessor.kind.as_str() {
        "SCALAR" => 1,
        "VEC2" => 2,
        "VEC3" => 3,
        "VEC4" => 4,
        _ => return Err(err(format!("type {} is not supported", accessor.kind))),
    };
    let component_size = match accessor.component_type {
        // 5120 and 5121 are signed and unsigned bytes, 5122 and 5123 shorts.
        5120 | 5121 => 1,
        5122 | 5123 => 2,
        5125 | 5126 => 4,
        other => return Err(err(format!("unknown componentType {other}"))),
    };
    let item_size = parts * component_size;

    let view_index = accessor.buffer_view.ok_or(err(
        "accessors without a bufferView are not supported".to_string(),
    ))?;
    let view = doc
        .buffer_views
        .get(view_index)
        .ok_or(err(format!("no bufferView {view_index}")))?;
    let buffer = buffers
        .get(view.buffer)
        .ok_or(err(format!("no buffer {}", view.buffer)))?;
    let stride = view.byte_stride.unwrap_or(item_size);
    if stride < item_size {
        return Err(err(format!(
            "byteStride {stride} is smaller than one item ({item_size} bytes)"
        )));
    }

    // The view must fit in its buffer. `checked_add` and `checked_mul` give `None`
    // instead of wrapping around when a broken file has huge numbers.
    let view_end = view
        .byte_offset
        .checked_add(view.byte_length)
        .filter(|&end| end <= buffer.len())
        .ok_or(err(format!(
            "bufferView {view_index} is outside buffer {}",
            view.buffer
        )))?;
    // The last item ends at offset + (count - 1) * stride + item size, inside the view.
    if accessor.count > 0 {
        let used = (accessor.count - 1)
            .checked_mul(stride)
            .and_then(|n| n.checked_add(accessor.byte_offset))
            .and_then(|n| n.checked_add(item_size));
        if used.is_none_or(|used| used > view.byte_length) {
            return Err(err(format!(
                "{} items of {item_size} bytes (stride {stride}) reach outside bufferView {view_index}",
                accessor.count
            )));
        }
    }

    Ok(AccessorData {
        // Only the view's bytes, so `item` can never reach past the view.
        bytes: &buffer[view.byte_offset..view_end],
        start: accessor.byte_offset,
        stride,
        item_size,
        count: accessor.count,
        component_type: accessor.component_type,
    })
}

/// Reads an accessor of float vectors with `N` parts: VEC3 for POSITION and NORMAL,
/// VEC4 for TANGENT.
fn read_floats<const N: usize>(
    doc: &Document,
    buffers: &[Vec<u8>],
    index: usize,
) -> Result<Vec<[f32; N]>, String> {
    let kind = ["SCALAR", "VEC2", "VEC3", "VEC4"][N - 1];
    let data = accessor_data(doc, buffers, index, kind)?;
    if data.component_type != FLOAT {
        return Err(format!(
            "accessor {index}: componentType {} is not supported, only floats ({FLOAT})",
            data.component_type
        ));
    }
    Ok((0..data.count)
        .map(|i| {
            let item = data.item(i);
            std::array::from_fn(|c| f32_at(item, 4 * c))
        })
        .collect())
}

/// Reads an accessor of texture coordinates (VEC2), like TEXCOORD_0.
///
/// glTF's texture coordinates have their origin at the top-left of the image, with v
/// going down, the same as wgpu, Vulkan and DX12. So they are used as they are, with
/// no flip (OpenGL, with its origin at the bottom-left, would need `1 - v`).
///
/// They are usually floats. glTF also allows bytes and shorts, "normalized": the
/// largest value (255 or 65535) means 1.0, so a value is divided by that largest value.
fn read_uvs(doc: &Document, buffers: &[Vec<u8>], index: usize) -> Result<Vec<[f32; 2]>, String> {
    let data = accessor_data(doc, buffers, index, "VEC2")?;
    let read: fn(&[u8]) -> [f32; 2] = match data.component_type {
        FLOAT => |b| [f32_at(b, 0), f32_at(b, 4)],
        UNSIGNED_BYTE => |b| [b[0] as f32 / 255.0, b[1] as f32 / 255.0],
        UNSIGNED_SHORT => |b| {
            let u = u16::from_le_bytes([b[0], b[1]]);
            let v = u16::from_le_bytes([b[2], b[3]]);
            [u as f32 / 65535.0, v as f32 / 65535.0]
        },
        other => {
            return Err(format!(
                "accessor {index}: componentType {other} can't be used for texture coordinates"
            ));
        }
    };
    Ok((0..data.count).map(|i| read(data.item(i))).collect())
}

/// Reads an accessor of indices (u8, u16 or u32) and widens them all to u32.
fn read_indices(doc: &Document, buffers: &[Vec<u8>], index: usize) -> Result<Vec<u32>, String> {
    let data = accessor_data(doc, buffers, index, "SCALAR")?;
    // Pick how to read one index. Closures that capture nothing can be stored as plain
    // function pointers (`fn(&[u8]) -> u32`), so all three arms have the same type.
    // glTF data is little-endian: the lowest byte comes first.
    let read: fn(&[u8]) -> u32 = match data.component_type {
        UNSIGNED_BYTE => |b| b[0] as u32,
        UNSIGNED_SHORT => |b| u16::from_le_bytes([b[0], b[1]]) as u32,
        UNSIGNED_INT => |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
        other => {
            return Err(format!(
                "accessor {index}: componentType {other} can't be used for indices"
            ));
        }
    };
    Ok((0..data.count).map(|i| read(data.item(i))).collect())
}

/// The little-endian float at `offset` in `bytes`.
fn f32_at(bytes: &[u8], offset: usize) -> f32 {
    f32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

/// Walks the node tree and returns one instance for every primitive of every node
/// that has a mesh, placed by the node's world matrix (its parents' matrices times its own).
fn place_nodes(doc: &Document, mesh_ids: &[Vec<MeshId>]) -> Result<Vec<Instance>, String> {
    let roots: Vec<usize> = match (doc.scene, doc.scenes.first()) {
        (Some(s), _) => doc
            .scenes
            .get(s)
            .ok_or(format!("no scene {s}"))?
            .nodes
            .clone(),
        (None, Some(first)) => first.nodes.clone(),
        // No scenes at all: draw every node that is not some other node's child.
        (None, None) => {
            let mut is_child = vec![false; doc.nodes.len()];
            for child in doc.nodes.iter().flat_map(|n| &n.children) {
                if let Some(flag) = is_child.get_mut(*child) {
                    *flag = true;
                }
            }
            (0..doc.nodes.len()).filter(|&n| !is_child[n]).collect()
        }
    };

    let mut instances = Vec::new();
    // A list of nodes still to visit, each with its parent's world matrix. Using our
    // own list instead of a recursive function means a very deep tree can't overflow
    // the call stack.
    let mut to_visit: Vec<(usize, Mat4)> = roots.iter().map(|&n| (n, Mat4::IDENTITY)).collect();
    // glTF nodes form a tree: no node has two parents. A broken file could make a loop,
    // which would visit nodes forever, so seeing a node twice is an error.
    let mut seen = vec![false; doc.nodes.len()];
    while let Some((n, parent)) = to_visit.pop() {
        let node = doc.nodes.get(n).ok_or(format!("no node {n}"))?;
        if std::mem::replace(&mut seen[n], true) {
            return Err(format!("node {n} appears twice in the node tree"));
        }
        let world = parent * local_matrix(node);
        if let Some(m) = node.mesh {
            let ids = mesh_ids.get(m).ok_or(format!("node {n}: no mesh {m}"))?;
            for &mesh in ids {
                instances.push(Instance {
                    mesh,
                    transform: world,
                });
            }
        }
        to_visit.extend(node.children.iter().map(|&child| (child, world)));
    }
    Ok(instances)
}

/// A node's matrix relative to its parent: `matrix` if it has one, otherwise
/// translation * rotation * scale (scale first, then turn, then move).
fn local_matrix(node: &Node) -> Mat4 {
    if let Some(m) = node.matrix {
        // glTF stores the matrix column by column, the same order as `Mat4::cols`.
        // `from_fn` builds an array by calling the closure with each position.
        return Mat4 {
            cols: std::array::from_fn(|col| std::array::from_fn(|row| m[col * 4 + row])),
        };
    }
    let [tx, ty, tz] = node.translation.unwrap_or([0.0; 3]);
    let [sx, sy, sz] = node.scale.unwrap_or([1.0; 3]);
    let rotation = node.rotation.map_or(Mat4::IDENTITY, Mat4::from_quaternion);
    Mat4::translation(Vec3::new(tx, ty, tz)) * rotation * Mat4::scale_xyz(Vec3::new(sx, sy, sz))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::path::PathBuf;

    // The fixture `tests/data/two_triangles.gltf` uses `two_triangles.bin` (300 bytes,
    // little-endian), written with a few lines of PowerShell (`BinaryWriter`), and views
    // 6 and 7 appended later with Perl (`pack`).
    // Its buffer views:
    //   0: bytes   0..48   4 positions, VEC3 float: (0,0,0) (1,0,0) (1,1,0) (0,1,0)
    //   1: bytes  48..96   4 normals, all (0,0,1)
    //   2: bytes  96..108  6 u16 indices: 0 1 2 0 2 3
    //   3: bytes 108..132  6 u32 indices: 0 1 2 0 2 3
    //   4: bytes 132..228  4 interleaved vertices, byteStride 24: a position
    //                      (0,0,0) (2,0,0) (2,2,0) (0,2,0), then the normal (0,0,1)
    //   5: bytes 228..234  6 u8 indices: 0 1 2 0 2 3
    //      bytes 234..236  padding, so the floats below start at a multiple of 4
    //   6: bytes 236..268  4 UVs, VEC2 float: (0,1) (1,1) (1,0) (0,0), the usual mapping:
    //                      u grows along +x, and the image's top row is at y = 1
    //   7: bytes 268..300  4 UVs: (0,0) (1,0) (1,1) (0,1), the image upside down
    // Accessors: 0 positions, 1 normals, 2 u16 indices, 3 u32 indices,
    // 4 interleaved positions, 5 interleaved normals, 6 u8 indices,
    // 7 a broken one: 5 positions in view 0, which only holds 4,
    // 8 and 9: the first 3 positions and the first 3 normals (one triangle, no indices).
    // 10 and 11: the UVs of views 6 and 7.
    // The two triangles make a unit square facing +z, counter-clockwise seen from +z.

    fn data_folder() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data")
    }

    fn fixture() -> Value {
        let text = std::fs::read_to_string(data_folder().join("two_triangles.gltf")).unwrap();
        serde_json::from_str(&text).unwrap()
    }

    /// Parses the fixture with its meshes and nodes replaced. The scene's root is node 0.
    fn parse_with(meshes: Value, nodes: Value) -> Result<Scene, String> {
        let mut doc = fixture();
        doc["meshes"] = meshes;
        doc["nodes"] = nodes;
        doc["scenes"] = json!([{ "nodes": [0] }]);
        parse(&doc.to_string(), &data_folder())
    }

    /// One mesh with one primitive with these attributes and indices, drawn by node 0.
    fn parse_primitive(primitive: Value) -> Result<Scene, String> {
        parse_with(
            json!([{ "primitives": [primitive] }]),
            json!([{ "mesh": 0 }]),
        )
    }

    fn positions(mesh: &Mesh) -> Vec<[f32; 3]> {
        mesh.vertices.iter().map(|v| v.position).collect()
    }

    fn assert_near(a: Vec3, b: Vec3) {
        assert!((a - b).length() < 1e-6, "{a:?} != {b:?}");
    }

    #[test]
    fn loads_the_two_triangle_file() {
        let scene = load(&data_folder().join("two_triangles.gltf")).unwrap();
        assert_eq!(scene.meshes.len(), 1);
        let mesh = &scene.meshes[0];
        assert_eq!(
            positions(mesh),
            vec![
                [0.0, 0.0, 0.0],
                [1.0, 0.0, 0.0],
                [1.0, 1.0, 0.0],
                [0.0, 1.0, 0.0]
            ]
        );
        assert!(mesh.vertices.iter().all(|v| v.normal == [0.0, 0.0, 1.0]));
        assert_eq!(mesh.indices, vec![0, 1, 2, 0, 2, 3]);
        assert_eq!(mesh.material, MaterialId(0));
        assert_eq!(
            scene.materials,
            vec![Material {
                metallic_factor: 0.0,
                ..Material::plain([0.5, 0.25, 1.0, 1.0])
            }]
        );
        // The node's translation (1, 2, 3) is the instance's transform.
        assert_eq!(
            scene.instances,
            vec![Instance {
                mesh: MeshId(0),
                transform: Mat4::translation(Vec3::new(1.0, 2.0, 3.0)),
            }]
        );
    }

    #[test]
    fn u8_u16_and_u32_indices_read_the_same() {
        for accessor in [6, 2, 3] {
            let scene = parse_primitive(
                json!({ "attributes": { "POSITION": 0, "NORMAL": 1 }, "indices": accessor }),
            )
            .unwrap();
            assert_eq!(scene.meshes[0].indices, vec![0, 1, 2, 0, 2, 3]);
        }
    }

    #[test]
    fn no_indices_means_vertices_in_order() {
        let scene =
            parse_primitive(json!({ "attributes": { "POSITION": 8, "NORMAL": 9 } })).unwrap();
        assert_eq!(scene.meshes[0].indices, vec![0, 1, 2]);
        // 4 vertices without indices are not a whole number of triangles.
        let err =
            parse_primitive(json!({ "attributes": { "POSITION": 0, "NORMAL": 1 } })).unwrap_err();
        assert!(err.contains("not a whole number of triangles"), "{err}");
    }

    #[test]
    fn reads_an_interleaved_buffer_view() {
        let scene =
            parse_primitive(json!({ "attributes": { "POSITION": 4, "NORMAL": 5 }, "indices": 2 }))
                .unwrap();
        let mesh = &scene.meshes[0];
        assert_eq!(
            positions(mesh),
            vec![
                [0.0, 0.0, 0.0],
                [2.0, 0.0, 0.0],
                [2.0, 2.0, 0.0],
                [0.0, 2.0, 0.0]
            ]
        );
        assert!(mesh.vertices.iter().all(|v| v.normal == [0.0, 0.0, 1.0]));
    }

    #[test]
    fn a_child_is_placed_by_its_turned_parent() {
        // Node 0 turns 90 degrees about y and has no mesh. Its child, node 1, sits
        // 1 along x from it. A quarter turn about y moves +x to -z, so the child's
        // origin ends up at (0, 0, -1).
        let half = std::f32::consts::FRAC_1_SQRT_2;
        let scene = parse_with(
            json!([{ "primitives": [{ "attributes": { "POSITION": 0, "NORMAL": 1 }, "indices": 2 }] }]),
            json!([
                { "rotation": [0.0, half, 0.0, half], "children": [1] },
                { "translation": [1.0, 0.0, 0.0], "mesh": 0 }
            ]),
        )
        .unwrap();
        assert_eq!(scene.instances.len(), 1);
        let transform = scene.instances[0].transform;
        assert_near(
            transform.transform_point(Vec3::new(0.0, 0.0, 0.0)),
            Vec3::new(0.0, 0.0, -1.0),
        );
        // The child's own +x corner (1, 0, 0) goes 1 further toward -z.
        assert_near(
            transform.transform_point(Vec3::new(1.0, 0.0, 0.0)),
            Vec3::new(0.0, 0.0, -2.0),
        );
    }

    #[test]
    fn a_node_matrix_is_read_column_by_column() {
        // The last column holds the translation (4, 5, 6), and the scale is 2.
        let scene = parse_with(
            json!([{ "primitives": [{ "attributes": { "POSITION": 0, "NORMAL": 1 }, "indices": 2 }] }]),
            json!([{
                "mesh": 0,
                "matrix": [2, 0, 0, 0,  0, 2, 0, 0,  0, 0, 2, 0,  4, 5, 6, 1]
            }]),
        )
        .unwrap();
        assert_eq!(
            scene.instances[0].transform,
            Mat4::translation(Vec3::new(4.0, 5.0, 6.0)) * Mat4::scale(2.0)
        );
    }

    #[test]
    fn primitives_without_material_share_one_white_material() {
        let primitive = json!({ "attributes": { "POSITION": 0, "NORMAL": 1 }, "indices": 2 });
        let scene = parse_with(
            json!([{ "primitives": [primitive.clone(), primitive] }]),
            json!([{ "mesh": 0 }]),
        )
        .unwrap();
        // One mesh and one instance per primitive.
        assert_eq!(scene.meshes.len(), 2);
        assert_eq!(scene.instances.len(), 2);
        // The fixture's own material is 0; the default is added once, as 1.
        assert_eq!(scene.materials.len(), 2);
        assert_eq!(scene.materials[1].base_color, WHITE);
        assert!(scene.meshes.iter().all(|m| m.material == MaterialId(1)));
    }

    #[test]
    fn a_missing_normal_is_an_error() {
        let err =
            parse_primitive(json!({ "attributes": { "POSITION": 0 }, "indices": 2 })).unwrap_err();
        assert!(err.contains("NORMAL"), "{err}");
    }

    #[test]
    fn an_accessor_past_the_end_of_its_view_is_an_error() {
        let err =
            parse_primitive(json!({ "attributes": { "POSITION": 7, "NORMAL": 1 }, "indices": 2 }))
                .unwrap_err();
        assert!(err.contains("accessor 7"), "{err}");
        assert!(err.contains("outside"), "{err}");
    }

    #[test]
    fn a_buffer_view_past_the_end_of_its_buffer_is_an_error() {
        let mut doc = fixture();
        doc["bufferViews"][0]["byteOffset"] = json!(1_000_000);
        let err = parse(&doc.to_string(), &data_folder()).unwrap_err();
        assert!(err.contains("outside buffer 0"), "{err}");
    }

    #[test]
    fn unsupported_features_are_errors() {
        let lines =
            json!({ "attributes": { "POSITION": 0, "NORMAL": 1 }, "indices": 2, "mode": 1 });
        assert!(parse_primitive(lines).unwrap_err().contains("mode 1"));

        let mut doc = fixture();
        doc["accessors"][0]["sparse"] = json!({ "count": 1 });
        assert!(
            parse(&doc.to_string(), &data_folder())
                .unwrap_err()
                .contains("sparse")
        );

        let mut doc = fixture();
        doc["buffers"][0]["uri"] = json!("data:application/octet-stream;base64,AAAA");
        assert!(
            parse(&doc.to_string(), &data_folder())
                .unwrap_err()
                .contains("data: URIs")
        );

        let mut doc = fixture();
        doc["buffers"][0].as_object_mut().unwrap().remove("uri");
        assert!(
            parse(&doc.to_string(), &data_folder())
                .unwrap_err()
                .contains(".glb")
        );
    }

    #[test]
    fn an_index_past_the_last_vertex_is_an_error() {
        // Accessors 8 and 9 have 3 vertices, but the indices use vertex 3 as well.
        let err =
            parse_primitive(json!({ "attributes": { "POSITION": 8, "NORMAL": 9 }, "indices": 2 }))
                .unwrap_err();
        assert!(err.contains("index 3 is past the last vertex"), "{err}");
    }

    // `checker.png` in `tests/data` is 2x2 pixels, written once with PowerShell
    // (`System.Drawing`): red, green on the top row, blue, and white with alpha 128
    // on the bottom row. `broken.png` is a text file, not a picture.

    /// The fixture with two materials that both use texture 0, which shows `image`.
    /// Material 1 is masked with a cutoff of 0.3.
    fn textured_fixture(image: &str) -> Value {
        let mut doc = fixture();
        doc["images"] = json!([{ "uri": "broken.png" }, { "uri": image }]);
        doc["textures"] = json!([{ "source": 1, "sampler": 0 }]);
        doc["samplers"] = json!([{ "magFilter": 9729, "minFilter": 9987 }]);
        doc["materials"][0]["pbrMetallicRoughness"]["baseColorTexture"] = json!({ "index": 0 });
        doc["materials"].as_array_mut().unwrap().push(json!({
            "pbrMetallicRoughness": { "baseColorTexture": { "index": 0 } },
            "alphaMode": "MASK",
            "alphaCutoff": 0.3
        }));
        doc
    }

    #[test]
    fn a_texture_shared_by_two_materials_is_decoded_once() {
        let scene = parse(&textured_fixture("checker.png").to_string(), &data_folder()).unwrap();
        // Image 0 (`broken.png`) is used by no material, so it is never decoded.
        assert_eq!(scene.images.len(), 1);
        let image = &scene.images[0];
        assert_eq!((image.width, image.height), (2, 2));
        assert_eq!(image.encoding, Encoding::Srgb);
        #[rustfmt::skip]
        assert_eq!(image.rgba8, vec![
            255, 0, 0, 255,    0, 255, 0, 255,
            0, 0, 255, 255,    255, 255, 255, 128,
        ]);
        assert_eq!(
            scene.materials,
            vec![
                Material {
                    base_color_texture: Some(ImageId(0)),
                    metallic_factor: 0.0,
                    ..Material::plain([0.5, 0.25, 1.0, 1.0])
                },
                Material {
                    base_color_texture: Some(ImageId(0)),
                    alpha: AlphaMode::Mask { cutoff: 0.3 },
                    ..Material::plain(WHITE)
                },
            ]
        );
    }

    #[test]
    fn alpha_modes_are_read() {
        let alpha = |material: Value| {
            let mut doc = fixture();
            doc["materials"][0] = material;
            parse(&doc.to_string(), &data_folder()).map(|scene| scene.materials[0].alpha)
        };
        assert_eq!(alpha(json!({})), Ok(AlphaMode::Opaque));
        assert_eq!(
            alpha(json!({ "alphaMode": "OPAQUE" })),
            Ok(AlphaMode::Opaque)
        );
        // MASK without a cutoff uses glTF's default, 0.5.
        assert_eq!(
            alpha(json!({ "alphaMode": "MASK" })),
            Ok(AlphaMode::Mask { cutoff: 0.5 })
        );
        // BLEND is not supported yet: it loads as opaque, with a warning.
        assert_eq!(
            alpha(json!({ "alphaMode": "BLEND" })),
            Ok(AlphaMode::Opaque)
        );
        let err = alpha(json!({ "alphaMode": "GLASS" })).unwrap_err();
        assert!(err.contains("material 0: unknown alphaMode GLASS"), "{err}");
    }

    #[test]
    fn an_image_that_does_not_decode_is_an_error_naming_the_file() {
        let err = parse(&textured_fixture("broken.png").to_string(), &data_folder()).unwrap_err();
        assert!(err.contains("can't decode image"), "{err}");
        assert!(err.contains("broken.png"), "{err}");
    }

    #[test]
    fn a_second_set_of_texture_coordinates_is_an_error() {
        let mut doc = textured_fixture("checker.png");
        doc["materials"][0]["pbrMetallicRoughness"]["baseColorTexture"]["texCoord"] = json!(1);
        let err = parse(&doc.to_string(), &data_folder()).unwrap_err();
        assert!(err.contains("TEXCOORD_1"), "{err}");
    }

    #[test]
    fn texture_coordinates_are_read_as_floats_bytes_or_shorts() {
        // Three vertices (accessors 8 and 9), with TEXCOORD_0 read from data that is
        // already in the fixture's buffer, by adding accessors that view it as VEC2.
        let uvs = |accessor: Value| {
            let mut doc = fixture();
            let accessors = doc["accessors"].as_array_mut().unwrap();
            accessors.push(accessor);
            let uv_accessor = accessors.len() - 1;
            doc["meshes"] = json!([{ "primitives": [{
                "attributes": { "POSITION": 8, "NORMAL": 9, "TEXCOORD_0": uv_accessor }
            }] }]);
            let scene = parse(&doc.to_string(), &data_folder()).unwrap();
            scene.meshes[0]
                .vertices
                .iter()
                .map(|v| v.uv)
                .collect::<Vec<_>>()
        };
        // View 0 holds the floats 0 0 0, 1 0 0, 1 1 0: as pairs (0,0) (0,1) (0,0).
        assert_eq!(
            uvs(json!({ "bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC2" })),
            vec![[0.0, 0.0], [0.0, 1.0], [0.0, 0.0]]
        );
        // View 5 holds the bytes 0 1 2 0 2 3. Bytes are divided by 255.
        assert_eq!(
            uvs(
                json!({ "bufferView": 5, "componentType": 5121, "normalized": true, "count": 3, "type": "VEC2" })
            ),
            vec![
                [0.0, 1.0 / 255.0],
                [2.0 / 255.0, 0.0],
                [2.0 / 255.0, 3.0 / 255.0]
            ]
        );
        // View 2 holds the shorts 0 1 2 0 2 3. Shorts are divided by 65535.
        assert_eq!(
            uvs(
                json!({ "bufferView": 2, "componentType": 5123, "normalized": true, "count": 3, "type": "VEC2" })
            ),
            vec![
                [0.0, 1.0 / 65535.0],
                [2.0 / 65535.0, 0.0],
                [2.0 / 65535.0, 3.0 / 65535.0]
            ]
        );
    }

    #[test]
    fn no_texture_coordinates_means_zeros() {
        let scene = load(&data_folder().join("two_triangles.gltf")).unwrap();
        assert!(scene.meshes[0].vertices.iter().all(|v| v.uv == [0.0, 0.0]));
        assert!(scene.images.is_empty());
    }

    #[test]
    fn a_loop_in_the_node_tree_is_an_error() {
        // Node 0 is its own child. Without the check, the walk would never end.
        let err = parse_with(
            json!([{ "primitives": [{ "attributes": { "POSITION": 0, "NORMAL": 1 }, "indices": 2 }] }]),
            json!([{ "mesh": 0, "children": [0] }]),
        )
        .unwrap_err();
        assert!(err.contains("appears twice"), "{err}");
    }

    // `metal_rough.png` in `tests/data` is 2x2 pixels, written once with PowerShell
    // (`System.Drawing`). Red is 0 everywhere. Green (roughness) is 64, 128 on the top
    // row and 192, 255 on the bottom row; blue (metalness) is 0, 255, then 0, 255.

    #[test]
    fn green_is_roughness_and_blue_is_metalness() {
        let mut doc = fixture();
        doc["images"] = json!([{ "uri": "metal_rough.png" }]);
        doc["textures"] = json!([{ "source": 0 }]);
        doc["materials"][0]["pbrMetallicRoughness"]["metallicRoughnessTexture"] =
            json!({ "index": 0 });
        doc["materials"][0]["pbrMetallicRoughness"]["roughnessFactor"] = json!(0.5);
        let scene = parse(&doc.to_string(), &data_folder()).unwrap();
        let material = &scene.materials[0];
        assert_eq!(material.metallic_roughness_texture, Some(ImageId(0)));
        // The fixture sets metallicFactor to 0; roughnessFactor is the 0.5 set above.
        assert_eq!(
            (material.metallic_factor, material.roughness_factor),
            (0.0, 0.5)
        );
        // Data, not colour: the bytes are the values, read without the sRGB curve.
        let image = &scene.images[0];
        assert_eq!(image.encoding, Encoding::Linear);
        let channel = |c: usize| image.rgba8.chunks(4).map(|p| p[c]).collect::<Vec<_>>();
        assert_eq!(channel(1), vec![64, 128, 192, 255], "roughness");
        assert_eq!(channel(2), vec![0, 255, 0, 255], "metalness");
    }

    #[test]
    fn every_material_texture_is_read_with_its_encoding() {
        // One file for all five textures: as colour (base colour, emissive) it is sRGB,
        // as data (metallic-roughness, normal, occlusion) linear, so it becomes two images.
        let mut doc = textured_fixture("checker.png");
        let material = &mut doc["materials"][0];
        material["pbrMetallicRoughness"]["metallicRoughnessTexture"] = json!({ "index": 0 });
        material["normalTexture"] = json!({ "index": 0, "scale": 0.8 });
        material["occlusionTexture"] = json!({ "index": 0, "strength": 0.6 });
        material["emissiveTexture"] = json!({ "index": 0 });
        material["emissiveFactor"] = json!([1.0, 0.5, 0.0]);
        let scene = parse(&doc.to_string(), &data_folder()).unwrap();
        assert_eq!(
            scene.materials[0],
            Material {
                base_color: [0.5, 0.25, 1.0, 1.0],
                base_color_texture: Some(ImageId(0)),
                metallic_factor: 0.0,
                roughness_factor: 1.0,
                metallic_roughness_texture: Some(ImageId(1)),
                normal_texture: Some(NormalTexture {
                    image: ImageId(1),
                    scale: 0.8
                }),
                occlusion_texture: Some(OcclusionTexture {
                    image: ImageId(1),
                    strength: 0.6
                }),
                emissive_texture: Some(ImageId(0)),
                emissive_factor: [1.0, 0.5, 0.0],
                alpha: AlphaMode::Opaque,
            }
        );
        assert!(scene.materials[0].is_emissive());
        assert_eq!(scene.images.len(), 2);
        assert_eq!(scene.images[0].encoding, Encoding::Srgb);
        assert_eq!(scene.images[1].encoding, Encoding::Linear);
        assert_eq!(scene.images[0].rgba8, scene.images[1].rgba8);
    }

    #[test]
    fn missing_factors_take_gltf_defaults() {
        let mut doc = fixture();
        doc["materials"][0] = json!({});
        let material = parse(&doc.to_string(), &data_folder()).unwrap().materials[0];
        assert_eq!(material, Material::plain(WHITE));
        assert_eq!(
            (material.metallic_factor, material.roughness_factor),
            (1.0, 1.0)
        );
        assert!(!material.is_emissive());
    }

    /// The fixture's square, textured with TEXCOORD_0 from `uv_accessor`, with a
    /// material that has a normal map, and no tangents in the file.
    fn square_with_normal_map(uv_accessor: usize) -> Mesh {
        let mut doc = textured_fixture("checker.png");
        doc["materials"][0]["normalTexture"] = json!({ "index": 0 });
        doc["meshes"] = json!([{ "primitives": [{
            "attributes": { "POSITION": 0, "NORMAL": 1, "TEXCOORD_0": uv_accessor },
            "indices": 2,
            "material": 0
        }] }]);
        let mut scene = parse(&doc.to_string(), &data_folder()).unwrap();
        scene.meshes.remove(0)
    }

    /// The position of every triangle corner, in order.
    fn corner_positions(mesh: &Mesh) -> Vec<[f32; 3]> {
        let positions = positions(mesh);
        mesh.indices
            .iter()
            .map(|&i| positions[i as usize])
            .collect()
    }

    fn assert_tangents(mesh: &Mesh, expected: [f32; 4]) {
        for v in &mesh.vertices {
            let off = (0..4)
                .map(|c| (v.tangent[c] - expected[c]).abs())
                .fold(0.0, f32::max);
            assert!(off < 1e-5, "tangent {:?}, expected {expected:?}", v.tangent);
        }
    }

    #[test]
    fn generated_tangents_point_along_u_with_w_1() {
        let mesh = square_with_normal_map(10);
        // u grows along +x. The image's up (decreasing v) is +y, which is
        // cross(normal, tangent) = cross(+z, +x), so w is 1.
        assert_tangents(&mesh, [1.0, 0.0, 0.0, 1.0]);
        // Splitting into corners and merging again gives back the same square.
        assert_eq!(mesh.vertices.len(), 4);
        assert_eq!(
            corner_positions(&mesh),
            corner_positions(
                &parse_primitive(json!({
                    "attributes": { "POSITION": 0, "NORMAL": 1 }, "indices": 2
                }))
                .unwrap()
                .meshes[0]
            )
        );
    }

    #[test]
    fn generated_tangents_of_a_flipped_v_axis_have_w_minus_1() {
        // The image is upside down on the square: its up is -y, so w is -1.
        assert_tangents(&square_with_normal_map(11), [1.0, 0.0, 0.0, -1.0]);
    }

    #[test]
    fn tangents_in_the_file_are_used_as_they_are() {
        // Three vertices (accessors 8 and 9) and, as tangents, view 1's 12 floats read
        // as 3 VEC4s: (0,0,1,0) (0,1,0,0) (1,0,0,1). Odd tangents, but they are the
        // file's, so they are kept even though the material has a normal map.
        let mut doc = textured_fixture("checker.png");
        doc["materials"][0]["normalTexture"] = json!({ "index": 0 });
        let accessors = doc["accessors"].as_array_mut().unwrap();
        accessors
            .push(json!({ "bufferView": 1, "componentType": 5126, "count": 3, "type": "VEC4" }));
        let tangent_accessor = accessors.len() - 1;
        doc["meshes"] = json!([{ "primitives": [{
            "attributes": { "POSITION": 8, "NORMAL": 9, "TANGENT": tangent_accessor },
            "material": 0
        }] }]);
        let scene = parse(&doc.to_string(), &data_folder()).unwrap();
        let tangents: Vec<[f32; 4]> = scene.meshes[0].vertices.iter().map(|v| v.tangent).collect();
        assert_eq!(
            tangents,
            vec![
                [0.0, 0.0, 1.0, 0.0],
                [0.0, 1.0, 0.0, 0.0],
                [1.0, 0.0, 0.0, 1.0]
            ]
        );
    }

    #[test]
    fn without_a_normal_map_no_tangents_are_made() {
        let scene = load(&data_folder().join("two_triangles.gltf")).unwrap();
        assert!(
            scene.meshes[0]
                .vertices
                .iter()
                .all(|v| v.tangent == Vertex::NO_TANGENT)
        );
    }
}
