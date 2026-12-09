use std::io;

#[path = "edge_geometry.rs"]
mod edge_geometry;
use edge_geometry::{LINE_INDICES, edge_points};

const EDGE_BYTES: usize = 32;
const POINTS_PER_EDGE: u32 = 7;
pub const MAX_EDGES: usize = 65_536;
// The kernel's indexed V2 submission uses the resident renderer's 340 draw slots.
pub const MAX_BATCH_DRAWS: usize = 340;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ColorRange {
    pub first_index: u32,
    pub index_count: u32,
    pub color: u32,
}

pub fn color_ranges(colors: &[u32], ranges: &mut Vec<ColorRange>) -> io::Result<()> {
    if colors.len() > MAX_EDGES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "too many outline colors",
        ));
    }
    ranges.clear();
    ranges
        .try_reserve(colors.len())
        .map_err(|error| io::Error::other(format!("outline color allocation: {error}")))?;
    for (index, &color) in colors.iter().enumerate() {
        if let Some(last) = ranges.last_mut().filter(|last| last.color == color) {
            last.index_count += LINE_INDICES.len() as u32;
        } else {
            ranges.push(ColorRange {
                first_index: 3 + (index * LINE_INDICES.len()) as u32,
                index_count: LINE_INDICES.len() as u32,
                color,
            });
        }
    }
    Ok(())
}

pub fn batch_end(start: usize, total: usize) -> usize {
    let capacity = MAX_BATCH_DRAWS - usize::from(start == 0);
    start.saturating_add(capacity).min(total)
}

/// Build one background triangle and eight line segments per edge setup.
/// The GPU rasterizes the lines; conversion only derives their endpoints.
pub fn build(words: &[u8], vertices: &mut Vec<u8>, indices: &mut Vec<u8>) -> io::Result<u32> {
    if !words.len().is_multiple_of(EDGE_BYTES) || words.len() / EDGE_BYTES > MAX_EDGES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid edge buffer length",
        ));
    }
    let count = words.len() / EDGE_BYTES;
    vertices.clear();
    indices.clear();
    vertices
        .try_reserve((3 + count * POINTS_PER_EDGE as usize) * 12)
        .map_err(|error| io::Error::other(format!("edge vertex allocation: {error}")))?;
    indices
        .try_reserve((3 + count * LINE_INDICES.len()) * 4)
        .map_err(|error| io::Error::other(format!("edge index allocation: {error}")))?;
    for point in [[-1.0f32, -1.0, 0.99], [3.0, -1.0, 0.99], [-1.0, 3.0, 0.99]] {
        for component in point {
            vertices.extend_from_slice(&component.to_le_bytes());
        }
    }
    for index in 0u32..3 {
        indices.extend_from_slice(&index.to_le_bytes());
    }
    for (instance, edge) in words.chunks_exact(EDGE_BYTES).enumerate() {
        let mut decoded = [0; 8];
        for (word, bytes) in decoded.iter_mut().zip(edge.chunks_exact(4)) {
            *word = u32::from_ne_bytes(bytes.try_into().unwrap());
        }
        for [x, y] in edge_points(&decoded) {
            for component in [x / 640.0 * 2.0 - 1.0, 1.0 - y / 480.0 * 2.0, 0.5] {
                vertices.extend_from_slice(&component.to_le_bytes());
            }
        }
        let base = 3 + instance as u32 * POINTS_PER_EDGE;
        for index in LINE_INDICES {
            indices.extend_from_slice(&(base + index as u32).to_le_bytes());
        }
    }
    Ok((count * LINE_INDICES.len()) as u32)
}

#[cfg(test)]
mod tests {
    use super::super::{append_words, embedded_trace, next_looping_frame, synthetic};
    use super::*;

    fn float(bytes: &[u8], point: usize, component: usize) -> f32 {
        let start = point * 12 + component * 4;
        f32::from_le_bytes(bytes[start..start + 4].try_into().unwrap())
    }

    #[test]
    fn expands_edge_setup_to_connected_segments() {
        let mut words = Vec::new();
        append_words(
            &mut words,
            &[
                200,
                120 << 16 | 40,
                30 << 16,
                1 << 16,
                10 << 16,
                0,
                10 << 16,
                1 << 16,
            ],
        );
        let mut vertices = Vec::new();
        let mut indices = Vec::new();
        assert_eq!(build(&words, &mut vertices, &mut indices).unwrap(), 16);
        assert_eq!(vertices.len(), (3 + 7) * 12);
        assert_eq!(indices.len(), (3 + 16) * 4);
        assert_eq!(float(&vertices, 3, 0), 10.0 / 640.0 * 2.0 - 1.0);
        assert_eq!(float(&vertices, 6, 0), 30.0 / 640.0 * 2.0 - 1.0);
        assert_eq!(float(&vertices, 9, 0), 50.0 / 640.0 * 2.0 - 1.0);
        let lines: Vec<u32> = indices[12..]
            .chunks_exact(4)
            .map(|bytes| u32::from_le_bytes(bytes.try_into().unwrap()))
            .collect();
        assert_eq!(lines, LINE_INDICES.map(|index| index as u32 + 3));
        words.extend_from_within(..32);
        assert_eq!(build(&words, &mut vertices, &mut indices).unwrap(), 32);
        assert_eq!(
            u32::from_le_bytes(indices[19 * 4..20 * 4].try_into().unwrap()),
            10
        );
    }

    #[test]
    fn empty_frame_and_invalid_lengths() {
        let mut vertices = Vec::new();
        let mut indices = Vec::new();
        assert_eq!(build(&[], &mut vertices, &mut indices).unwrap(), 0);
        assert_eq!(vertices.len(), 36);
        assert_eq!(indices.len(), 12);
        assert!(build(&[0; 31], &mut vertices, &mut indices).is_err());
        assert!(
            build(
                &vec![0; (MAX_EDGES + 1) * EDGE_BYTES],
                &mut vertices,
                &mut indices
            )
            .is_err()
        );
    }

    #[test]
    fn color_ranges_preserve_order_and_cover_every_line() {
        let mut ranges = Vec::new();
        color_ranges(&[1, 1, 2, 1], &mut ranges).unwrap();
        assert_eq!(
            ranges,
            [
                ColorRange {
                    first_index: 3,
                    index_count: 32,
                    color: 1
                },
                ColorRange {
                    first_index: 35,
                    index_count: 16,
                    color: 2
                },
                ColorRange {
                    first_index: 51,
                    index_count: 16,
                    color: 1
                },
            ]
        );
        color_ranges(&[], &mut ranges).unwrap();
        assert!(ranges.is_empty());
        assert!(color_ranges(&vec![1; MAX_EDGES + 1], &mut ranges).is_err());
    }

    #[test]
    fn batches_leave_space_for_background_and_cover_all_ranges() {
        assert_eq!(batch_end(0, 0), 0);
        assert_eq!(batch_end(0, 800), 339);
        assert_eq!(batch_end(339, 800), 679);
        assert_eq!(batch_end(679, 800), 800);
    }

    #[test]
    fn trace_and_maximum_synthetic_stage_fit_the_line_contract() {
        let mut words = Vec::new();
        let mut vertices = Vec::new();
        let mut indices = Vec::new();
        let mut trace = embedded_trace().unwrap();
        let mut nonempty = 0;
        for _ in 0..120 {
            next_looping_frame(&mut trace, &mut words).unwrap();
            let count = build(&words, &mut vertices, &mut indices).unwrap();
            assert_eq!(
                count as usize,
                words.len() / EDGE_BYTES * LINE_INDICES.len()
            );
            nonempty += usize::from(count != 0);
        }
        assert!(nonempty > 0);
        synthetic::generate(&mut words, MAX_EDGES, 1.0);
        let count = build(&words, &mut vertices, &mut indices).unwrap();
        assert_eq!(count as usize, MAX_EDGES * 16);
        assert_eq!(vertices.len(), (3 + MAX_EDGES * 7) * 12);
        assert_eq!(indices.len(), (3 + MAX_EDGES * 16) * 4);
        let last = u32::from_le_bytes(indices[indices.len() - 4..].try_into().unwrap());
        assert_eq!(last as usize, 3 + MAX_EDGES * 7 - 1);
    }
}
