use anyhow::{Context, Result, ensure};
use glam::Vec3;

use super::{
    hair_stars::SILVER,
    metal_wire::{self, Mount, decode_vector},
    skirt_heart::GOLD,
    sky_light::linear_rgb,
};

const CROSS_COUNT: usize = 3;
const SAMPLE_COUNT: usize = 7;
const STATIONS: usize = SAMPLE_COUNT + 2;
const STRIPS: usize = 2;
const STRIP_VERTICES: usize = STATIONS * 2;
const CURVES: &[u8; CROSS_COUNT * STRIPS * SAMPLE_COUNT * 12] =
    include_bytes!("../../assets/hair-cross-curves.bin");
const MOUNTS: [([usize; 3], Vec3); CROSS_COUNT] = [
    ([1962, 1985, 1976], Vec3::new(0.687697, 0.143328, 0.168975)),
    ([1667, 1668, 1669], Vec3::new(0.094738, 0.712464, 0.192798)),
    ([1694, 1701, 1691], Vec3::new(0.240308, 0.129770, 0.629922)),
];
const MOUNT_VERTEX_COUNT: usize = 1986;
const WIDTHS: [f32; CROSS_COUNT] = [0.0032, 0.0025, 0.0024];
pub(super) const COLORS: [[u8; 3]; STRIPS] = [GOLD, SILVER];
const PROFILE: [f32; 16] = [
    0.58, 0.88, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.06, 1.18, 1.14, 0.58,
];
pub(super) const PALETTE_ROWS: usize = PROFILE.len() * STRIPS;

#[derive(Clone, Copy)]
struct Station {
    edges: [Vec3; 2],
    normal: Vec3,
    strip: usize,
    end_gain: f32,
}

struct Cross {
    mount: Mount,
    stations: Vec<Station>,
}

impl Cross {
    fn stations<'a>(
        &'a self,
        position_at: &dyn Fn(usize) -> Vec3,
    ) -> Result<impl Iterator<Item = Station> + use<'a>> {
        let (origin, basis) = self.mount.frame(position_at)?;
        Ok(self.stations.iter().map(move |station| Station {
            edges: station.edges.map(|point| origin + basis * point),
            normal: basis * station.normal,
            ..*station
        }))
    }
}

pub(super) struct HairCrosses {
    crosses: [Cross; CROSS_COUNT],
    indices: Vec<u32>,
    palette: [[[u8; 4]; metal_wire::RAMP_WIDTH]; PALETTE_ROWS],
}

impl HairCrosses {
    pub(super) fn new(
        bind: impl ExactSizeIterator<Item = Vec3>,
        first_hair_vertex: usize,
    ) -> Result<Self> {
        ensure!(
            bind.len() >= MOUNT_VERTEX_COUNT,
            "missing cross pin mount vertices"
        );
        let positions: Vec<_> = bind.take(MOUNT_VERTEX_COUNT).collect();
        let curves = CURVES.as_chunks::<{ SAMPLE_COUNT * 12 }>().0;
        let make = |cross: usize| {
            let (triangle, weights) = MOUNTS[cross];
            let mount = Mount::new(triangle.map(|index| first_hair_vertex + index), weights);
            let (origin, basis) = mount.frame(|index| positions[index - first_hair_vertex])?;
            let inverse = basis.transpose();
            let front = if basis.z_axis.z > 0.0 {
                -basis.z_axis
            } else {
                basis.z_axis
            };
            let width = WIDTHS[cross];
            let mut stations = Vec::with_capacity(STRIPS * STATIONS);
            for strip in 0..STRIPS {
                let samples = curves[cross * STRIPS + strip].as_chunks::<12>().0;
                let centers: [Vec3; SAMPLE_COUNT] =
                    std::array::from_fn(|sample| decode_vector(&samples[sample]));
                ensure!(
                    centers.iter().all(|center| center.is_finite()),
                    "invalid cross curve"
                );
                for station in 0..STATIONS {
                    let sample = station.saturating_sub(1).min(SAMPLE_COUNT - 1);
                    let tangent = (centers[(sample + 1).min(SAMPLE_COUNT - 1)]
                        - centers[sample.saturating_sub(1)])
                    .try_normalize()
                    .context("collapsed cross curve tangent")?;
                    let across = tangent
                        .cross(front)
                        .try_normalize()
                        .context("invalid cross strip plane")?;
                    let mut center = centers[sample];
                    // Give the forehead gold strip the same visible overlap
                    // as the painted pin at their crossing.
                    if cross == 0 && strip == 0 {
                        center += front * 0.001_2;
                    }
                    let cap = if station == 0 {
                        -1.0
                    } else if station + 1 == STATIONS {
                        1.0
                    } else {
                        0.0
                    };
                    center += tangent * (cap * width * 0.10);
                    stations.push(Station {
                        edges: [-0.5, 0.5]
                            .map(|side| inverse * (center + side * width * across - origin)),
                        normal: inverse * across.cross(tangent),
                        strip,
                        end_gain: if cap == 0.0 { 1.0 } else { 0.58 },
                    });
                }
            }
            Ok::<_, anyhow::Error>(Cross { mount, stations })
        };
        let crosses = [make(0)?, make(1)?, make(2)?];
        let indices = (0..CROSS_COUNT * STRIPS)
            .flat_map(|strip| {
                (0..STATIONS - 1).flat_map(move |station| {
                    let a = (strip * STRIP_VERTICES + station * 2) as u32;
                    [a, a + 1, a + 2, a + 2, a + 1, a + 3]
                })
            })
            .collect();
        let colors = COLORS.map(linear_rgb);
        let palette = std::array::from_fn(|row| {
            metal_wire::linear_ramp(colors[row / PROFILE.len()] * PROFILE[row % PROFILE.len()])
        });
        Ok(Self {
            crosses,
            indices,
            palette,
        })
    }

    pub(super) fn vertex_count(&self) -> usize {
        CROSS_COUNT * STRIPS * STRIP_VERTICES
    }

    pub(super) fn indices(&self) -> &[u32] {
        &self.indices
    }

    pub(super) fn palette(&self) -> &[[[u8; 4]; metal_wire::RAMP_WIDTH]; PALETTE_ROWS] {
        &self.palette
    }

    fn posed_stations(
        &self,
        position_at: impl Fn(usize) -> Vec3,
    ) -> Result<impl Iterator<Item = Station> + '_> {
        let [first, second, third] = &self.crosses;
        Ok(first
            .stations(&position_at)?
            .chain(second.stations(&position_at)?)
            .chain(third.stations(&position_at)?))
    }

    pub(super) fn lit_vertices(
        &self,
        position_at: impl Fn(usize) -> Vec3,
    ) -> Result<impl Iterator<Item = (Vec3, Vec3, usize)> + '_> {
        Ok(self.posed_stations(position_at)?.flat_map(|station| {
            let across = (station.edges[1] - station.edges[0]).normalize_or_zero();
            station
                .edges
                .into_iter()
                .zip([-0.15, 0.15])
                .map(move |(position, bevel)| {
                    let normal = (station.normal + across * bevel).normalize_or_zero();
                    (position, normal, station.strip)
                })
        }))
    }

    pub(super) fn vertices(
        &self,
        position_at: impl Fn(usize) -> Vec3,
        key: Vec3,
        half: Vec3,
        view: Vec3,
    ) -> Result<impl Iterator<Item = (Vec3, Vec3, [f32; 2])> + '_> {
        Ok(self.posed_stations(position_at)?.flat_map(move |station| {
            let column = metal_wire::column(station.normal, key, half, view);
            let column = 0.5 + (column - 0.5) * station.end_gain;
            let row = (station.strip * PROFILE.len()) as f32 + 0.5;
            [
                (station.edges[0], station.normal, [column, row]),
                (
                    station.edges[1],
                    station.normal,
                    [column, row + (PROFILE.len() - 1) as f32],
                ),
            ]
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        HUMANOID_GLB, animation::Animation, mesh::PREVIEW_MATERIALS, short_hair::ShortHair,
    };

    #[test]
    fn authored_crosses_follow_their_curls_as_rigid_strips() {
        let mut avatar = Animation::nod(HUMANOID_GLB, &PREVIEW_MATERIALS, None).unwrap();
        let first_hair = avatar.bind_positions(0).len() + avatar.bind_positions(1).len();
        let bind = avatar.bind_positions(2);
        let mut hair = ShortHair::new(HUMANOID_GLB, first_hair..first_hair + bind.len()).unwrap();
        let pins = HairCrosses::new(bind, first_hair).unwrap();
        assert_eq!(pins.vertex_count(), 108);
        assert_eq!(pins.indices().len(), 96 * 3);
        assert!(
            pins.indices()
                .iter()
                .all(|&index| (index as usize) < pins.vertex_count())
        );

        avatar.apply(0.6);
        let head = avatar.head_from_bind().unwrap();
        let pose = avatar.skin();
        let positions = |hair: &ShortHair| {
            pins.lit_vertices(|index| Vec3::from_array(hair.position_at(index, pose.positions)))
                .unwrap()
                .map(|(position, normal, strip)| {
                    assert!(normal.is_normalized());
                    assert!(strip < COLORS.len());
                    position
                })
                .collect::<Vec<_>>()
        };
        hair.update(pose.positions, pose.normals, head, 0, Vec3::ZERO);
        let calm = positions(&hair);
        hair.update(
            pose.positions,
            pose.normals,
            head,
            90_000_000,
            Vec3::new(12.0, 24.0, -12.0),
        );
        let flexed = positions(&hair);
        for (cross, (calm, flexed)) in calm
            .chunks_exact(STRIPS * STRIP_VERTICES)
            .zip(flexed.chunks_exact(STRIPS * STRIP_VERTICES))
            .enumerate()
        {
            assert!(calm[0].distance(flexed[0]) > 1e-6);
            assert!((calm[0].distance(calm[1]) - WIDTHS[cross]).abs() < 1e-6);
            for (before, after) in calm.iter().zip(flexed) {
                assert!((before.distance(calm[0]) - after.distance(flexed[0])).abs() < 1e-5);
            }
        }
    }

    #[test]
    fn the_palette_outlines_and_lights_the_upper_edge_in_both_colors() {
        let avatar = Animation::nod(HUMANOID_GLB, &PREVIEW_MATERIALS, None).unwrap();
        let pins = HairCrosses::new(avatar.bind_positions(2), 0).unwrap();
        let column = metal_wire::RAMP_WIDTH / 2;
        for strip in pins.palette().chunks_exact(PROFILE.len()) {
            let green = |row: usize| strip[row][column][1];
            assert!(green(0) < green(7));
            assert!(green(7) < green(13));
            assert!(green(15) < green(7));
        }
    }
}
