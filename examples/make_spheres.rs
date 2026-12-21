//! Writes `tests/data/spheres.gltf` and `spheres.bin`: the 6 x 2 sphere grid of the
//! white furnace test (`verify.ps1 furnace`). Every sphere is white (base colour 1).
//! The top row is metal, the bottom row dielectric, and roughness goes 0, 0.2, 0.4,
//! 0.6, 0.8, 1 from left to right.
//!
//! Run it with `cargo run --example make_spheres`. The layout (radius 1, centres 2.5
//! apart) must match `imgcheck furnace`, which finds the spheres in a capture from
//! the camera that `verify.ps1 furnace` uses.

use std::fmt::Write as _;

const COLUMNS: usize = 6;
const ROWS: usize = 2;
const SPACING: f32 = 2.5;
// The UV sphere's resolution: segments around, rings from pole to pole.
const SEGMENTS: u32 = 64;
const RINGS: u32 = 32;

fn main() {
    // One unit sphere around the origin. On a unit sphere the normal is the position.
    // Angle `theta` runs from the top (+y) down, `phi` around from +z toward +x.
    let mut positions: Vec<[f32; 3]> = Vec::new();
    for ring in 0..=RINGS {
        let theta = std::f32::consts::PI * ring as f32 / RINGS as f32;
        for segment in 0..=SEGMENTS {
            let phi = std::f32::consts::TAU * segment as f32 / SEGMENTS as f32;
            positions.push([
                theta.sin() * phi.sin(),
                theta.cos(),
                theta.sin() * phi.cos(),
            ]);
        }
    }
    // Two triangles per quad, counter-clockwise seen from outside (back faces are
    // culled): top-left, bottom-left, bottom-right, then top-left, bottom-right,
    // top-right.
    let mut indices: Vec<u32> = Vec::new();
    let row = SEGMENTS + 1;
    for ring in 0..RINGS {
        for segment in 0..SEGMENTS {
            let a = ring * row + segment;
            let (b, c, d) = (a + 1, a + row, a + row + 1);
            indices.extend([a, c, d, a, d, b]);
        }
    }

    let mut bin: Vec<u8> = Vec::new();
    for p in &positions {
        bin.extend(p.iter().flat_map(|c| c.to_le_bytes()));
    }
    let normals_offset = bin.len();
    for p in &positions {
        bin.extend(p.iter().flat_map(|c| c.to_le_bytes()));
    }
    let indices_offset = bin.len();
    bin.extend(indices.iter().flat_map(|i| i.to_le_bytes()));

    let vertex_bytes = normals_offset;
    let count = positions.len();
    let mut materials = Vec::new();
    let mut meshes = Vec::new();
    let mut nodes = Vec::new();
    for r in 0..ROWS {
        for c in 0..COLUMNS {
            let i = r * COLUMNS + c;
            let metallic = if r == 0 { 1 } else { 0 };
            let roughness = c as f32 / (COLUMNS - 1) as f32;
            let kind = if r == 0 { "metal" } else { "dielectric" };
            materials.push(format!(
                r#"{{"name": "{kind} {roughness:.1}", "pbrMetallicRoughness": {{"baseColorFactor": [1, 1, 1, 1], "metallicFactor": {metallic}, "roughnessFactor": {roughness:.1}}}}}"#
            ));
            meshes.push(format!(
                r#"{{"primitives": [{{"attributes": {{"POSITION": 0, "NORMAL": 1}}, "indices": 2, "material": {i}}}]}}"#
            ));
            let x = (c as f32 - (COLUMNS - 1) as f32 / 2.0) * SPACING;
            let y = ((ROWS - 1) as f32 / 2.0 - r as f32) * SPACING;
            nodes.push(format!(r#"{{"mesh": {i}, "translation": [{x}, {y}, 0]}}"#));
        }
    }
    let node_list: Vec<String> = (0..nodes.len()).map(|i| i.to_string()).collect();

    let mut json = String::new();
    writeln!(json, "{{").unwrap();
    writeln!(
        json,
        r#"  "asset": {{"version": "2.0", "generator": "rust_gpu_renderer examples/make_spheres.rs"}},"#
    )
    .unwrap();
    writeln!(json, r#"  "scene": 0,"#).unwrap();
    writeln!(
        json,
        r#"  "scenes": [{{"nodes": [{}]}}],"#,
        node_list.join(", ")
    )
    .unwrap();
    writeln!(json, r#"  "nodes": [{}],"#, nodes.join(",\n    ")).unwrap();
    writeln!(json, r#"  "meshes": [{}],"#, meshes.join(",\n    ")).unwrap();
    writeln!(json, r#"  "materials": [{}],"#, materials.join(",\n    ")).unwrap();
    writeln!(
        json,
        r#"  "buffers": [{{"uri": "spheres.bin", "byteLength": {}}}],"#,
        bin.len()
    )
    .unwrap();
    writeln!(
        json,
        r#"  "bufferViews": [{{"buffer": 0, "byteOffset": 0, "byteLength": {vertex_bytes}}}, {{"buffer": 0, "byteOffset": {normals_offset}, "byteLength": {vertex_bytes}}}, {{"buffer": 0, "byteOffset": {indices_offset}, "byteLength": {}}}],"#,
        indices.len() * 4
    )
    .unwrap();
    writeln!(
        json,
        r#"  "accessors": [{{"bufferView": 0, "componentType": 5126, "count": {count}, "type": "VEC3", "min": [-1, -1, -1], "max": [1, 1, 1]}}, {{"bufferView": 1, "componentType": 5126, "count": {count}, "type": "VEC3"}}, {{"bufferView": 2, "componentType": 5125, "count": {}, "type": "SCALAR"}}]"#,
        indices.len()
    )
    .unwrap();
    writeln!(json, "}}").unwrap();

    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data");
    std::fs::write(dir.join("spheres.gltf"), json).expect("write spheres.gltf");
    std::fs::write(dir.join("spheres.bin"), bin).expect("write spheres.bin");
    println!(
        "Wrote {}: {} spheres, {count} vertices and {} triangles each",
        dir.join("spheres.gltf").display(),
        COLUMNS * ROWS,
        indices.len() / 3
    );
}
