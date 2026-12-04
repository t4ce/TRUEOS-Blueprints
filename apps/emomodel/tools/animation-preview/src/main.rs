#![allow(dead_code)]

use std::{collections::BTreeSet, fs, io::Write, path::PathBuf};

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use flate2::{Compression, write::ZlibEncoder};
use glam::{Mat4, Vec3};
use serde_json::json;

#[path = "../../../src/animation.rs"]
mod animation;
#[path = "../../../src/autobs.rs"]
mod autobs;
mod dance;
mod greeting;
#[path = "../../../src/hair_body.rs"]
mod hair_body;
mod hammer_curl;
#[path = "../../../src/mesh.rs"]
mod mesh;

use animation::{Animation, Palette, SAMPLE_HZ};

const HUMANOID_GLB: &[u8] = include_bytes!("../../../assets/AvatarSample_B.glb");
const MATERIALS: [&str; 4] = [
    mesh::FACE_MATERIAL,
    mesh::BODY_MATERIAL,
    mesh::HAIR_MATERIAL,
    "N00_000_00_FaceMouth_00_FACE (Instance)",
];

struct IndexedMesh {
    originals: Vec<usize>,
    indices: Vec<u16>,
    ends: [usize; MATERIALS.len()],
    body_start: usize,
    body_end: usize,
}

impl IndexedMesh {
    fn load() -> Result<Self> {
        let glb = gltf::Gltf::from_slice(HUMANOID_GLB)?;
        let bytes = glb.blob.as_deref().context("avatar has no BIN chunk")?;
        let embedded = |buffer: gltf::Buffer<'_>| {
            matches!(buffer.source(), gltf::buffer::Source::Bin).then_some(bytes)
        };
        let mut mesh = Self {
            originals: Vec::new(),
            indices: Vec::new(),
            ends: [0; MATERIALS.len()],
            body_start: 0,
            body_end: 0,
        };
        let mut base = 0;
        for (material, end) in MATERIALS.into_iter().zip(&mut mesh.ends) {
            let primitive = glb
                .meshes()
                .flat_map(|part| part.primitives())
                .find(|part| part.material().name() == Some(material))
                .with_context(|| format!("missing {material} primitive"))?;
            let reader = primitive.reader(embedded);
            let count = reader
                .read_positions()
                .context("missing bind positions")?
                .len();
            let mut remap = vec![None; count];
            for source in reader
                .read_indices()
                .context("missing mesh indices")?
                .into_u32()
            {
                let slot = remap
                    .get_mut(source as usize)
                    .context("mesh index out of range")?;
                let index = match *slot {
                    Some(index) => index,
                    None => {
                        let index = u16::try_from(mesh.originals.len())?;
                        mesh.originals.push(base + source as usize);
                        *slot = Some(index);
                        index
                    }
                };
                mesh.indices.push(index);
            }
            *end = mesh.originals.len();
            if material == mesh::BODY_MATERIAL {
                mesh.body_start = base;
                mesh.body_end = base + count;
            }
            base += count;
        }
        Ok(mesh)
    }

    fn body_edges(&self) -> impl Iterator<Item = u16> {
        let body = self.ends[0]..self.ends[1];
        let edges: BTreeSet<_> = self
            .indices
            .as_chunks::<3>()
            .0
            .iter()
            .filter(|triangle| body.contains(&usize::from(triangle[0])))
            .flat_map(|&[a, b, c]| [[a, b], [b, c], [c, a]])
            .map(|mut edge| {
                edge.sort_unstable();
                edge
            })
            .collect();
        edges.into_iter().flatten()
    }
}

struct Bake<'a> {
    skin: Palette,
    mesh: &'a IndexedMesh,
    matrices: Vec<Mat4>,
    rows: Vec<f32>,
    max_position_error: f32,
    max_normal_error: f32,
}

impl Bake<'_> {
    fn frames(&self) -> usize {
        self.rows.len() / (self.skin.joint_count() * 12)
    }

    fn push(
        &mut self,
        world: &[Mat4],
        offset: Vec3,
        correct_knees: bool,
        positions: &[[f32; 3]],
        normals: &[[f32; 3]],
        expected_translation: Vec3,
    ) -> Result<()> {
        let frame = self.frames();
        self.skin
            .sample(world, offset, correct_knees, &mut self.matrices);
        for matrix in &self.matrices {
            for row in 0..3 {
                self.rows.extend(matrix.row(row).to_array());
            }
        }
        for &index in &self.mesh.originals {
            let bind_position = Vec3::from_array(self.skin.positions[index]);
            let bind_normal = Vec3::from_array(self.skin.normals[index]);
            let mut position = Vec3::ZERO;
            let mut normal = Vec3::ZERO;
            for (joint, weight) in self.skin.joints[index]
                .into_iter()
                .zip(self.skin.weights[index])
            {
                if weight > 0.0 {
                    let matrix = self.matrices[usize::from(joint)];
                    position += matrix.transform_point3(bind_position) * weight;
                    normal += matrix.transform_vector3(bind_normal) * weight;
                }
            }
            let expected_position = Vec3::from_array(positions[index]) + expected_translation;
            let expected_normal = Vec3::from_array(normals[index]);
            let normal = normal
                .try_normalize()
                .unwrap_or_else(|| bind_normal.normalize());
            let position_error = position.distance(expected_position);
            let normal_error = normal.distance(expected_normal);
            ensure!(
                position_error < 0.000_010 && normal_error < 0.000_10,
                "palette differs from CPU pose at frame {frame}, vertex {index}: {position_error} m, normal {normal_error}"
            );
            self.max_position_error = self.max_position_error.max(position_error);
            self.max_normal_error = self.max_normal_error.max(normal_error);
        }
        Ok(())
    }
}

fn pack(bytes: impl IntoIterator<Item = u8>) -> Result<String> {
    let mut zlib = ZlibEncoder::new(Vec::new(), Compression::default());
    let data: Vec<_> = bytes.into_iter().collect();
    zlib.write_all(&data)?;
    Ok(STANDARD.encode(zlib.finish()?))
}

fn pack_f32(values: impl IntoIterator<Item = f32>) -> Result<String> {
    pack(values.into_iter().flat_map(f32::to_le_bytes))
}

fn pack_u16(values: impl IntoIterator<Item = u16>) -> Result<String> {
    pack(values.into_iter().flat_map(u16::to_le_bytes))
}

fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let missing = "usage: emomodel-animation-preview <motion-directory> <output.html>\n       emomodel-animation-preview --opening-hips <motion-directory> <output.html> [--native-hips <output.bin>]\n       emomodel-animation-preview --hammer-curl <output.html>\n       emomodel-animation-preview --dance <tracks.json> <output.html>";
    let first = args.next().context(missing)?;
    let opening_hips = first == "--opening-hips";
    let dance = first == "--dance";
    let root = PathBuf::from(if opening_hips || dance {
        args.next().context(missing)?
    } else {
        first
    });
    let output = PathBuf::from(args.next().context(missing)?);
    let native_hips = if let Some(flag) = args.next() {
        ensure!(opening_hips && flag == "--native-hips", "{missing}");
        let path = PathBuf::from(args.next().context(missing)?);
        ensure!(
            path != output,
            "HTML and native hip outputs require separate paths"
        );
        Some(path)
    } else {
        None
    };
    ensure!(args.next().is_none(), "{missing}");
    if !opening_hips && !dance && root.as_os_str() == "--hammer-curl" {
        return hammer_curl::write(&output);
    }
    let mesh = IndexedMesh::load()?;
    let bind = Animation::procedural(HUMANOID_GLB, &MATERIALS)?;
    let skin = Palette::new(&bind, HUMANOID_GLB, 1)?;
    let mut bake = Bake {
        skin,
        mesh: &mesh,
        matrices: Vec::new(),
        rows: Vec::new(),
        max_position_error: 0.0,
        max_normal_error: 0.0,
    };
    let mut dance_rig = None;
    let (clips, hip_corrections) = if dance {
        let (clips, rig) = dance::load(&root)?;
        dance_rig = Some(rig);
        (clips, None)
    } else if opening_hips {
        let (clip, corrections) = greeting::bake_opening(&root, &mut bake, native_hips.as_deref())?;
        (json!([clip]), corrections)
    } else {
        (json!(greeting::bake_clips(&root, &mut bake)?), None)
    };
    let skin = &bake.skin;
    let mut buffers = json!({
        "positions": pack_f32(mesh.originals.iter().flat_map(|&i| skin.positions[i]))?,
        "normals": pack_f32(mesh.originals.iter().flat_map(|&i| skin.normals[i]))?,
        "joints": pack_u16(mesh.originals.iter().flat_map(|&i| skin.joints[i]))?,
        "weights": pack_f32(mesh.originals.iter().flat_map(|&i| skin.weights[i]))?,
        "indices": pack_u16(mesh.indices.iter().copied())?,
    });
    if !dance {
        buffers["palette"] = json!(pack_f32(bake.rows.iter().copied())?);
    }
    if opening_hips || dance {
        buffers["bodyEdges"] = json!(pack_u16(mesh.body_edges())?);
    }
    if let Some(corrections) = hip_corrections {
        buffers["hipCorrections"] = corrections;
    }
    let mut payload = json!({
        "fps": SAMPLE_HZ, "joints": skin.joint_count(), "frames": if dance { 1 } else { bake.frames() },
        "materialEnds": mesh.ends, "clips": clips, "buffers": buffers,
    });
    if let Some(rig) = dance_rig {
        payload["danceRig"] = rig;
    }
    let template = include_str!("preview.html");
    let (prefix, suffix) = template
        .split_once("<!-- EMOMODEL_PALETTE -->")
        .context("missing payload marker")?;
    let mut file =
        fs::File::create(&output).with_context(|| format!("write {}", output.display()))?;
    file.write_all(prefix.as_bytes())?;
    serde_json::to_writer(&mut file, &payload)?;
    let script = if dance { include_str!("dance.js") } else { "" };
    file.write_all(suffix.replace("// EMOMODEL_DANCE", script).as_bytes())?;
    if dance {
        let clips = payload["clips"].as_array().context("missing dance clips")?;
        println!(
            "{} dance clips, {} shared vertices.",
            clips.len(),
            mesh.originals.len()
        );
        return Ok(());
    }
    println!(
        "{} poses, {} joints, {} shared vertices, {} palette bytes. CPU parity max position {:.6} mm, normal {:.8}.",
        bake.frames(),
        skin.joint_count(),
        mesh.originals.len(),
        bake.rows.len() * size_of::<f32>(),
        bake.max_position_error * 1000.0,
        bake.max_normal_error,
    );
    Ok(())
}
