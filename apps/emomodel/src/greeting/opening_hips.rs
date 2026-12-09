use anyhow::{Result, ensure};
use glam::{Mat4, Quat, Vec3};

const HEADER_BYTES: usize = 24;
const ROW_BYTES: usize = 2;
const SAMPLE_BYTES: usize = 12;
const POSITION_SCALE: f32 = 250_000.0;
const ROTATION_SCALE: f32 = 8192.0;
const ORIGINAL_GREETING: u64 = 0xdaf0_6bc6_5390_f788;
const RETARGETED_GREETING: u64 = 0x6707_ca1a_775b_8688;

// HIP1 stores the motion and model signatures, sorted body rows, and
// frame-major samples of position offsets and scaled-axis normal rotations.
pub(super) struct OpeningHips {
    rows: Vec<usize>,
    position_rows: Vec<usize>,
    frames: usize,
    samples: &'static [u8],
}

impl OpeningHips {
    pub(super) fn load(
        bytes: &'static [u8],
        body: std::ops::Range<usize>,
        motion_signature: u64,
        mesh_signature: u64,
    ) -> Result<Option<Self>> {
        ensure!(
            bytes.len() >= HEADER_BYTES && &bytes[..4] == b"HIP1",
            "invalid opening hip correction header"
        );
        let u16_at = |offset| u16::from_le_bytes(bytes[offset..offset + 2].try_into().unwrap());
        let u64_at = |offset| u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap());
        let authored_motion = u64_at(8);
        // The recovered converter produces a different motion fingerprint, but
        // rebaking its correction yields exactly the same rows and samples.
        let motion_matches = authored_motion == motion_signature
            || (authored_motion == ORIGINAL_GREETING && motion_signature == RETARGETED_GREETING);
        if !motion_matches || u64_at(16) != mesh_signature {
            return Ok(None);
        }
        let frames = usize::from(u16_at(4));
        let count = usize::from(u16_at(6));
        let start = HEADER_BYTES + count * ROW_BYTES;
        let frame_bytes = count * SAMPLE_BYTES;
        ensure!(
            count > 0
                && frames > 0
                && frames
                    .checked_mul(frame_bytes)
                    .and_then(|size| size.checked_add(start))
                    == Some(bytes.len()),
            "invalid opening hip correction size"
        );
        let rows: Vec<_> = (0..count)
            .map(|row| body.start + usize::from(u16_at(HEADER_BYTES + row * ROW_BYTES)))
            .collect();
        ensure!(
            rows.last().is_some_and(|&row| body.contains(&row))
                && rows.windows(2).all(|pair| pair[0] < pair[1]),
            "opening hip correction rows do not match the body mesh"
        );
        let samples = &bytes[start..];
        let position_rows = rows
            .iter()
            .enumerate()
            .filter_map(|(column, &row)| {
                let offset = column * SAMPLE_BYTES;
                samples
                    .chunks_exact(frame_bytes)
                    .any(|frame| frame[offset..offset + 6] != [0; 6])
                    .then_some(row)
            })
            .collect();
        Ok(Some(Self {
            rows,
            position_rows,
            frames,
            samples,
        }))
    }

    pub(super) fn moves_position(&self, source: usize) -> bool {
        self.position_rows.binary_search(&source).is_ok()
    }

    pub(super) fn has_frame(&self, frame: usize) -> bool {
        frame < self.frames
    }

    pub(super) fn apply(
        &self,
        frame: usize,
        weight: f32,
        hips: Mat4,
        positions: &mut [[f32; 3]],
        normals: &mut [[f32; 3]],
    ) {
        let frame_bytes = self.rows.len() * SAMPLE_BYTES;
        let offset = frame * frame_bytes;
        let samples = self.samples[offset..offset + frame_bytes].chunks_exact(SAMPLE_BYTES);
        for (&row, sample) in self.rows.iter().zip(samples) {
            // Both the offset and its companion normal rotation are authored
            // in pelvis space, including on the bridge into the opening.
            let delta = vector(&sample[..6]) * (weight / POSITION_SCALE);
            if delta != Vec3::ZERO {
                positions[row] =
                    (Vec3::from_array(positions[row]) + hips.transform_vector3(delta)).to_array();
            }
            let axis = vector(&sample[6..]) * (weight / ROTATION_SCALE);
            if axis != Vec3::ZERO {
                let rotation = Quat::from_scaled_axis(hips.transform_vector3(axis));
                normals[row] = (rotation * Vec3::from_array(normals[row])).to_array();
            }
        }
    }
}

fn vector(bytes: &[u8]) -> Vec3 {
    let read = |offset| {
        f32::from(i16::from_le_bytes(
            bytes[offset..offset + 2].try_into().unwrap(),
        ))
    };
    Vec3::new(read(0), read(2), read(4))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equivalent_greeting_signatures_require_the_authored_mesh_and_track() {
        let mut bytes = vec![0; HEADER_BYTES + ROW_BYTES + SAMPLE_BYTES];
        bytes[..4].copy_from_slice(b"HIP1");
        bytes[4..6].copy_from_slice(&1u16.to_le_bytes());
        bytes[6..8].copy_from_slice(&1u16.to_le_bytes());
        bytes[8..16].copy_from_slice(&ORIGINAL_GREETING.to_le_bytes());
        bytes[16..24].copy_from_slice(&42u64.to_le_bytes());
        let bytes = Box::leak(bytes.into_boxed_slice());

        assert!(
            OpeningHips::load(bytes, 0..1, ORIGINAL_GREETING, 42)
                .unwrap()
                .is_some()
        );
        assert!(
            OpeningHips::load(bytes, 0..1, RETARGETED_GREETING, 42)
                .unwrap()
                .is_some()
        );
        assert!(
            OpeningHips::load(bytes, 0..1, RETARGETED_GREETING, 43)
                .unwrap()
                .is_none()
        );
        assert!(OpeningHips::load(bytes, 0..1, 0, 42).unwrap().is_none());
    }
}
