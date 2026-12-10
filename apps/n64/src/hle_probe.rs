//! Checks the high-level Fast3D triangles against the triangles the RDP really
//! receives. Needs a user-supplied ROM, so it is ignored by default:
//!
//! N64_ROM="/path/game.z64" cargo test --release --lib hle_probe -- --ignored --nocapture
use std::collections::HashMap;
use std::io;

use crate::edge_geometry::edge_points;
use n64_headless_core::f3d::Config;
use n64_headless_core::{ControllerState, EepromStorage, Machine, RdpCommand};

struct Memory;

impl EepromStorage for Memory {
    fn load(&mut self) -> io::Result<Option<Vec<u8>>> {
        Ok(None)
    }

    fn save(&mut self, _: &[u8]) -> io::Result<()> {
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct Shape {
    centroid: [f32; 2],
    area: f32,
    /// Whether any part of the triangle lies inside the 320x240 screen.
    visible: bool,
}

fn shape(points: [[f32; 2]; 3]) -> Shape {
    let [a, b, c] = points;
    let (min_x, max_x) = (a[0].min(b[0]).min(c[0]), a[0].max(b[0]).max(c[0]));
    let (min_y, max_y) = (a[1].min(b[1]).min(c[1]), a[1].max(b[1]).max(c[1]));
    Shape {
        visible: max_x > 0.0 && min_x < 320.0 && max_y > 0.0 && min_y < 240.0,
        centroid: [(a[0] + b[0] + c[0]) / 3.0, (a[1] + b[1] + c[1]) / 3.0],
        area: ((b[0] - a[0]) * (c[1] - a[1]) - (c[0] - a[0]) * (b[1] - a[1])).abs() / 2.0,
    }
}

fn cell(centroid: [f32; 2]) -> (i32, i32) {
    (
        centroid[0].floor() as i32 / 16,
        centroid[1].floor() as i32 / 16,
    )
}

fn close(r: &Shape, h: &Shape) -> bool {
    let tolerance = 1.0;
    (r.centroid[0] - h.centroid[0]).abs() < tolerance
        && (r.centroid[1] - h.centroid[1]).abs() < tolerance
        && (r.area - h.area).abs() <= tolerance + 0.1 * tolerance * r.area.max(h.area)
}

/// Triangles are compared per graphics task: the RDP triangles that arrive
/// between this task's start and the next one's.
fn run(clip_ratio: f32, frames: u32) -> (usize, usize, usize, usize, usize) {
    let path = std::env::var("N64_ROM").expect("set N64_ROM to a .z64 file");
    let rom = std::fs::read(path).unwrap();
    let mut machine = Machine::with_eeprom_storage(&rom, Box::new(Memory)).unwrap();
    machine.boot_to_entry(50_000_000).unwrap();
    machine.observe_f3d(true);
    machine.set_f3d_config(Config {
        front_positive: Some(false),
        clip_to_scissor: false,
        clip_ratio,
    });
    let mut commands = Vec::new();
    let mut window: Option<(Vec<Shape>, Vec<Shape>)> = None;
    let (mut hle_total, mut rdp_total, mut matched, mut culled, mut rejected) = (0, 0, 0, 0, 0);
    let mut finish = |window: Option<(Vec<Shape>, Vec<Shape>)>| {
        let Some((hle, rdp)) = window else { return };
        let mut grid: HashMap<(i32, i32), Vec<Shape>> = HashMap::new();
        let rdp: Vec<Shape> = rdp.into_iter().filter(|r| r.visible).collect();
        for r in &rdp {
            grid.entry(cell(r.centroid)).or_default().push(*r);
        }
        for h in &hle {
            let (cx, cy) = cell(h.centroid);
            'search: for dx in -1..=1 {
                for dy in -1..=1 {
                    if let Some(list) = grid.get_mut(&(cx + dx, cy + dy)) {
                        if let Some(i) = list.iter().position(|r| close(r, h)) {
                            list.swap_remove(i);
                            matched += 1;
                            break 'search;
                        }
                    }
                }
            }
        }
        hle_total += hle.len();
        rdp_total += rdp.len();
    };
    for frame in 0..frames {
        let buttons = match frame % 80 {
            _ if frame < 300 => 0,
            0..5 => ControllerState::START,
            40..45 => ControllerState::A,
            _ => 0,
        };
        machine.set_player_one(ControllerState {
            buttons,
            ..Default::default()
        });
        machine.run_frame(10_000_000, &mut commands).unwrap();
        let f3d = machine.take_f3d_frame();
        if f3d.tasks > 0 {
            finish(window.take());
            culled += f3d.culled as usize;
            rejected += f3d.rejected as usize;
            let hle = f3d
                .mesh
                .iter()
                .map(|t| shape(t.map(|v| [v.position[0], v.position[1]])))
                .collect();
            window = Some((hle, Vec::new()));
        }
        if let Some((_, rdp)) = window.as_mut() {
            for command in &commands {
                if let RdpCommand::Triangle { words, .. } = command {
                    let p = edge_points(words);
                    rdp.push(shape([p[0], p[3], p[5]]));
                }
            }
        }
    }
    finish(window.take());
    (hle_total, rdp_total, matched, culled, rejected)
}

#[test]
#[ignore]
fn hle_triangles_against_the_rdp() {
    let frames: u32 = std::env::var("N64_FRAMES")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(3000);
    for front_positive in [1.0f32, 1.5, 2.0, f32::INFINITY] {
        let (hle, rdp, matched, culled, rejected) = run(front_positive, frames);
        println!(
            "front_positive={front_positive:?}: hle={hle} rdp={rdp} matched={matched} ({}% of hle, {}% of rdp) culled={culled} rejected={rejected}",
            matched * 100 / hle.max(1),
            matched * 100 / rdp.max(1),
        );
    }
}

fn draw_line(
    image: &mut [[u8; 3]],
    width: usize,
    a: [f32; 2],
    b: [f32; 2],
    color: [u8; 3],
    scale: f32,
) {
    let (ax, ay, bx, by) = (a[0] * scale, a[1] * scale, b[0] * scale, b[1] * scale);
    let steps = ((bx - ax).abs().max((by - ay).abs()) as usize)
        .min(4000)
        .max(1);
    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        let (x, y) = (ax + (bx - ax) * t, ay + (by - ay) * t);
        if x >= 0.0
            && y >= 0.0
            && (x as usize) < width
            && ((y as usize) * width + x as usize) < image.len()
        {
            let p = &mut image[y as usize * width + x as usize];
            for c in 0..3 {
                p[c] = p[c].max(color[c]);
            }
        }
    }
}

#[test]
#[ignore]
fn hle_overlay() {
    let path = std::env::var("N64_ROM").expect("set N64_ROM to a .z64 file");
    let from: u32 = std::env::var("N64_FROM")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(3500);
    let rom = std::fs::read(path).unwrap();
    let mut machine = Machine::with_eeprom_storage(&rom, Box::new(Memory)).unwrap();
    machine.boot_to_entry(50_000_000).unwrap();
    machine.observe_f3d(true);
    machine.set_f3d_config(Config {
        front_positive: Some(false),
        clip_to_scissor: false,
        clip_ratio: 1.0,
    });
    let mut commands = Vec::new();
    let mut hle = Vec::new();
    let mut rdp: Vec<[[f32; 2]; 3]> = Vec::new();
    let mut collecting = false;
    for frame in 0..from + 400 {
        let buttons = match frame % 80 {
            _ if frame < 300 => 0,
            0..5 => ControllerState::START,
            40..45 => ControllerState::A,
            _ => 0,
        };
        machine.set_player_one(ControllerState {
            buttons,
            ..Default::default()
        });
        machine.run_frame(10_000_000, &mut commands).unwrap();
        let f3d = machine.take_f3d_frame();
        if f3d.tasks > 0 && frame > from {
            if collecting {
                break;
            }
            collecting = true;
            hle = f3d
                .mesh
                .iter()
                .map(|t| t.map(|v| [v.position[0], v.position[1]]))
                .collect();
        }
        if collecting {
            for c in &commands {
                if let RdpCommand::Triangle { words, .. } = c {
                    let p = edge_points(words);
                    rdp.push([p[0], p[3], p[5]]);
                }
            }
        }
    }
    let scale = 3.0;
    let (w, h) = (960usize, 720usize);
    let mut image = vec![[0u8; 3]; w * h];
    for t in &rdp {
        for i in 0..3 {
            draw_line(&mut image, w, t[i], t[(i + 1) % 3], [255, 0, 0], scale);
        }
    }
    for t in &hle {
        for i in 0..3 {
            draw_line(&mut image, w, t[i], t[(i + 1) % 3], [0, 255, 0], scale);
        }
    }
    let mut out = format!("P6\n{w} {h}\n255\n").into_bytes();
    for p in image {
        out.extend_from_slice(&p);
    }
    std::fs::write("/tmp/hle_overlay.ppm", out).unwrap();
    println!("hle={} rdp={}", hle.len(), rdp.len());
}

fn coverage(triangles: &[[[f32; 2]; 3]]) -> Vec<bool> {
    let mut mask = vec![false; 320 * 240];
    for t in triangles {
        let min_x = t
            .iter()
            .map(|p| p[0])
            .fold(f32::MAX, f32::min)
            .floor()
            .max(0.0) as usize;
        let max_x = t
            .iter()
            .map(|p| p[0])
            .fold(f32::MIN, f32::max)
            .ceil()
            .min(319.0) as usize;
        let min_y = t
            .iter()
            .map(|p| p[1])
            .fold(f32::MAX, f32::min)
            .floor()
            .max(0.0) as usize;
        let max_y = t
            .iter()
            .map(|p| p[1])
            .fold(f32::MIN, f32::max)
            .ceil()
            .min(239.0) as usize;
        if min_x > max_x || min_y > max_y {
            continue;
        }
        let edge = |a: [f32; 2], b: [f32; 2], x: f32, y: f32| {
            (b[0] - a[0]) * (y - a[1]) - (b[1] - a[1]) * (x - a[0])
        };
        for y in min_y..=max_y {
            for x in min_x..=max_x {
                let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                let e = [
                    edge(t[0], t[1], px, py),
                    edge(t[1], t[2], px, py),
                    edge(t[2], t[0], px, py),
                ];
                if e.iter().all(|v| *v >= 0.0) || e.iter().all(|v| *v <= 0.0) {
                    mask[y * 320 + x] = true;
                }
            }
        }
    }
    mask
}

#[test]
#[ignore]
fn hle_coverage() {
    let path = std::env::var("N64_ROM").expect("set N64_ROM to a .z64 file");
    let frames: u32 = std::env::var("N64_FRAMES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(4000);
    let rom = std::fs::read(path).unwrap();
    let mut machine = Machine::with_eeprom_storage(&rom, Box::new(Memory)).unwrap();
    machine.boot_to_entry(50_000_000).unwrap();
    machine.observe_f3d(true);
    machine.set_f3d_config(Config {
        front_positive: Some(false),
        clip_to_scissor: true,
        clip_ratio: 1.0,
    });
    let mut commands = Vec::new();
    let mut window: Option<(Vec<[[f32; 2]; 3]>, Vec<[[f32; 2]; 3]>)> = None;
    let mut scores: Vec<f32> = Vec::new();
    for frame in 0..frames {
        let buttons = match frame % 80 {
            _ if frame < 300 => 0,
            0..5 => ControllerState::START,
            40..45 => ControllerState::A,
            _ => 0,
        };
        machine.set_player_one(ControllerState {
            buttons,
            ..Default::default()
        });
        machine.run_frame(10_000_000, &mut commands).unwrap();
        let f3d = machine.take_f3d_frame();
        if f3d.tasks > 0 {
            if let Some((hle, rdp)) = window.take() {
                let (a, b) = (coverage(&hle), coverage(&rdp));
                let inter = a.iter().zip(&b).filter(|(x, y)| **x && **y).count();
                let union = a.iter().zip(&b).filter(|(x, y)| **x || **y).count();
                if union > 500 {
                    scores.push(inter as f32 / union as f32);
                }
            }
            let hle = f3d
                .mesh
                .iter()
                .map(|t| t.map(|v| [v.position[0], v.position[1]]))
                .collect();
            window = Some((hle, Vec::new()));
        }
        if let Some((_, rdp)) = window.as_mut() {
            for c in &commands {
                if let RdpCommand::Triangle { words, .. } = c {
                    let p = edge_points(words);
                    rdp.push([p[0], p[3], p[5]]);
                }
            }
        }
    }
    scores.sort_by(|a, b| a.total_cmp(b));
    let n = scores.len();
    println!(
        "coverage IoU over {n} windows: mean={:.3} p10={:.3} median={:.3} p90={:.3}",
        scores.iter().sum::<f32>() / n.max(1) as f32,
        scores[n / 10],
        scores[n / 2],
        scores[n * 9 / 10]
    );
}

#[test]
#[ignore]
fn hle_cost() {
    let path = std::env::var("N64_ROM").expect("set N64_ROM to a .z64 file");
    let rom = std::fs::read(path).unwrap();
    for observe in [false, true, false, true] {
        let mut machine = Machine::with_eeprom_storage(&rom, Box::new(Memory)).unwrap();
        machine.boot_to_entry(50_000_000).unwrap();
        machine.observe_f3d(observe);
        let mut commands = Vec::new();
        let started = std::time::Instant::now();
        let mut triangles = 0;
        for frame in 0..3000u32 {
            let buttons = match frame % 80 {
                _ if frame < 300 => 0,
                0..5 => ControllerState::START,
                40..45 => ControllerState::A,
                _ => 0,
            };
            machine.set_player_one(ControllerState {
                buttons,
                ..Default::default()
            });
            machine.run_frame(10_000_000, &mut commands).unwrap();
            triangles += machine.take_f3d_frame().mesh.len();
        }
        println!(
            "observe={observe}: {:?} for 3000 frames, {triangles} triangles",
            started.elapsed()
        );
    }
}
