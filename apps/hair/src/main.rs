use anyhow::{Context, Result, bail, ensure};
use glam::Mat4;
use std::{fs::File, path::PathBuf};

use hair_rope::HairMotion;

#[cfg(target_os = "linux")]
mod curl_motion;
mod geometry;
mod hair_rod;
mod hair_roots;
mod hair_rope;
mod hair_spring;
#[cfg(target_os = "linux")]
mod head_skin;
#[cfg(target_os = "linux")]
mod host;
mod obstacle;
#[path = "../shaders/outline.rs"]
mod outline;
#[path = "../shaders/raster.rs"]
mod raster;
mod scene;
#[cfg(target_os = "linux")]
mod shoot_clip;
#[cfg(target_os = "linux")]
#[path = "../../emomodel/src/greeting/sky_light.rs"]
#[allow(dead_code)]
mod sky_light;
mod solver;
#[cfg(target_os = "linux")]
mod spin_clip;
#[cfg(target_os = "trueos")]
mod ui4;
mod water;
mod water_iso;

const WIDTH: u32 = 960;
const HEIGHT: u32 = 720;
const WATER_PREVIEW: bool = false;
const DRAW_ROD_GUIDES: bool = false;
const TILT_LIMIT: f32 = std::f32::consts::FRAC_PI_2;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Layers {
    pub(crate) avatar: bool,
    pub(crate) jacket: bool,
    pub(crate) hair: bool,
    pub(crate) sphere: bool,
    pub(crate) guides: bool,
    pub(crate) field: bool,
    pub(crate) reach: bool,
    pub(crate) body_obstacles: bool,
}

impl Layers {
    fn set_visible(&mut self, name: &str, visible: bool) -> Result<()> {
        match name {
            "avatar" => self.avatar = visible,
            "jacket" => self.jacket = visible,
            "hair" => self.hair = visible,
            "sphere" => self.sphere = visible,
            "guides" => self.guides = visible,
            "field" => self.field = visible,
            "flow" => {
                self.guides = visible;
                self.field = visible;
            }
            "reach" => self.reach = visible,
            "body-obstacles" => self.body_obstacles = visible,
            _ => bail!("unknown layer {name}; use --help"),
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Controls {
    pub(crate) layers: Layers,
    pub(crate) yaw: f32,
    pub(crate) view_orbit: f32,
    pub(crate) body_yaw: f32,
    #[cfg(target_os = "linux")]
    pub(crate) zoom: f32,
    pub(crate) roll: f32,
    pub(crate) tilt: f32,
    pub(crate) head_motion: Option<[Mat4; 2]>,
    pub(crate) stabilize_head_motion: bool,
    pub(crate) curl_demo: bool,
    #[cfg(target_os = "linux")]
    pub(crate) flex_curls: bool,
    pub(crate) hair_motion: Option<HairMotion>,
    pub(crate) outline: outline::OutlineMode,
    pub(crate) contour_level: u8,
    pub(crate) contour_smoothing: outline::ContourSmoothing,
    pub(crate) rod_tuning: hair_rope::RodTuning,
    #[cfg(target_os = "linux")]
    pub(crate) light_levels: sky_light::Levels,
    #[cfg(target_os = "linux")]
    pub(crate) light_kelvin: u16,
    pub(crate) sun_angle: hair::SunAngle,
    #[cfg(target_os = "trueos")]
    pub(crate) paused: bool,
    pub(crate) speed_color: bool,
    pub(crate) tip_spread: bool,
    pub(crate) water: bool,
    pub(crate) water_volume: f32,
    pub(crate) flow: solver::FlowSettings,
}

impl Default for Controls {
    fn default() -> Self {
        let field_debug = cfg!(target_os = "trueos");
        let hair_motion = cfg!(target_os = "linux").then_some(HairMotion::Rod);
        Self {
            layers: Layers {
                avatar: true,
                jacket: true,
                hair: true,
                sphere: field_debug,
                guides: default_guides(hair_motion),
                field: field_debug,
                reach: field_debug,
                body_obstacles: true,
            },
            yaw: if field_debug {
                132.0_f32.to_radians()
            } else {
                0.0
            },
            view_orbit: 0.0,
            body_yaw: 0.0,
            #[cfg(target_os = "linux")]
            zoom: 1.0,
            roll: 0.0,
            tilt: 0.0,
            head_motion: None,
            stabilize_head_motion: true,
            curl_demo: false,
            #[cfg(target_os = "linux")]
            flex_curls: true,
            hair_motion,
            outline: outline::OutlineMode::SelectiveContour,
            contour_level: outline::DEFAULT_CONTOUR_LEVEL,
            contour_smoothing: outline::ContourSmoothing::AngleFade,
            rod_tuning: hair_rope::RodTuning::default(),
            #[cfg(target_os = "linux")]
            light_levels: sky_light::Levels::default(),
            #[cfg(target_os = "linux")]
            light_kelvin: sky_light::DEFAULT_KELVIN,
            sun_angle: hair::SunAngle::Preset(0),
            #[cfg(target_os = "trueos")]
            paused: false,
            speed_color: false,
            tip_spread: true,
            water: cfg!(target_os = "linux") && WATER_PREVIEW,
            water_volume: 1.0,
            flow: solver::FlowSettings::DEFAULT,
        }
    }
}

fn default_guides(hair_motion: Option<HairMotion>) -> bool {
    DRAW_ROD_GUIDES || hair_motion != Some(HairMotion::Rod)
}

impl Controls {
    fn contour_controls_active(&self) -> bool {
        self.outline == outline::OutlineMode::SelectiveContour && !self.water
    }

    fn cycle_contour_level(&mut self) -> bool {
        if !self.contour_controls_active() {
            return false;
        }
        self.contour_level = outline::next_contour_level(self.contour_level);
        true
    }

    fn cycle_contour_smoothing(&mut self) -> bool {
        if !self.contour_controls_active() {
            return false;
        }
        self.contour_smoothing = self.contour_smoothing.next();
        true
    }

    fn outline_title(&self) -> String {
        let mode = self.outline.label();
        if self.contour_controls_active() {
            format!(
                "Outline {mode} (H) · Level {}/{} (O) · {} (I)",
                self.contour_level,
                outline::MAX_CONTOUR_LEVEL,
                self.contour_smoothing.label(),
            )
        } else {
            format!("Outline {mode} (H)")
        }
    }
}

#[cfg(target_os = "trueos")]
impl Controls {
    fn roll_by(&mut self, direction: f32, elapsed: f32) {
        const ROLL_SPEED: f32 = 0.6;
        if !self.paused {
            self.roll =
                (self.roll + direction * ROLL_SPEED * elapsed).rem_euclid(std::f32::consts::TAU);
        }
    }
}

fn main() -> Result<()> {
    let mut controls = Controls::default();
    let mut snapshot = None;
    let mut frames = None;
    let mut spin_clip_path = None;
    let mut shoot_clip_path = None;
    let mut guides_overridden = false;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--snapshot" => {
                snapshot = Some(PathBuf::from(args.next().context("missing PNG path")?))
            }
            "--curls" => controls.curl_demo = true,
            "--spin-clip" => {
                spin_clip_path = Some(PathBuf::from(
                    args.next().context("missing Spin clip path")?,
                ))
            }
            "--shoot-clip" => {
                shoot_clip_path = Some(PathBuf::from(
                    args.next().context("missing Shoot clip path")?,
                ))
            }
            "--frames" => {
                let count = args
                    .next()
                    .context("missing frame count")?
                    .parse::<usize>()?;
                ensure!(count > 0, "frame count must be positive");
                frames = Some(count);
            }
            "--yaw" => {
                let degrees = args.next().context("missing yaw angle")?.parse::<f32>()?;
                ensure!(degrees.is_finite(), "yaw angle must be finite");
                controls.yaw = degrees.rem_euclid(360.0).to_radians();
            }
            "--roll" => {
                let degrees = args.next().context("missing roll angle")?.parse::<f32>()?;
                ensure!(degrees.is_finite(), "roll angle must be finite");
                controls.roll = degrees.rem_euclid(360.0).to_radians();
            }
            "--tilt" => {
                let degrees = args.next().context("missing tilt angle")?.parse::<f32>()?;
                ensure!(degrees.is_finite(), "tilt angle must be finite");
                controls.tilt = degrees.to_radians().clamp(-TILT_LIMIT, TILT_LIMIT);
            }
            "--motion" => {
                controls.hair_motion = match args.next().as_deref() {
                    Some("1") => Some(HairMotion::Rope),
                    Some("2") => Some(HairMotion::Spring),
                    Some("3") => Some(HairMotion::Rod),
                    Some("flow") => None,
                    _ => bail!("expected 1, 2, 3, or flow after --motion"),
                };
                if !guides_overridden {
                    controls.layers.guides = default_guides(controls.hair_motion);
                }
            }
            "--outline" => {
                controls.outline = match args.next().as_deref() {
                    Some("none") => outline::OutlineMode::None,
                    Some("hull") => outline::OutlineMode::InvertedHull,
                    Some("contour") => outline::OutlineMode::SelectiveContour,
                    Some("silhouette") => outline::OutlineMode::SoftSilhouette,
                    _ => bail!("expected none, hull, contour, or silhouette after --outline"),
                };
            }
            "--hull" => {
                ensure!(
                    args.next().as_deref() == Some("locks"),
                    "available hull is locks"
                );
            }
            "--hull-sampling" => {
                ensure!(
                    matches!(args.next().as_deref(), Some("100" | "minimum")),
                    "hull sampling is fixed at 100"
                );
            }
            "--speed" => controls.speed_color = true,
            "--no-tip-spread" => controls.tip_spread = false,
            "--hide" | "--show" => {
                let name = args.next().context("missing layer name")?;
                controls.layers.set_visible(&name, arg == "--show")?;
                guides_overridden |= matches!(name.as_str(), "guides" | "flow");
            }
            "--help" | "-h" => {
                println!(
                    "hair [--snapshot PATH] [--frames COUNT] [--yaw DEGREES] [--roll DEGREES] [--tilt DEGREES] [--motion 1|2|3|flow] [--outline none|hull|contour|silhouette] [--shoot-clip PATH | --spin-clip PATH] [--curls] [--speed] [--no-tip-spread] [--hide LAYER] [--show LAYER]\n\nLayers: avatar, jacket, hair, sphere, guides, field, flow (both line layers), reach, body-obstacles\n\nHair starts with Selective contour at level 3. Press H to cycle Selective contour, Soft silhouette, and no outline. While Selective contour is active, press O to cycle levels 2 through 5 and I to cycle Angle fade, Soft stroke, and Combined smoothing. The window title shows the outline mode, contour level, and smoothing. Use --outline to choose a starting mode or select a mode for snapshots.\n\nUbuntu preview: Hold J or K to spin the avatar around the vertical axis, ramping up to 112.5 degrees per second. Hold A or D to orbit the camera. Left-drag to roll or tilt the avatar. Scroll down to pull back and up to return to the starting close-up. In bending-rod mode, 1 and 2 cycle wind strength and direction. Top-row 4 adjusts sheen and 6 adjusts Kelvin. The Sun orbits automatically. Angular damping and quiet settling are automatic. Rod strands start at 3 pixels wide, taper from halfway down, and finish at one pixel. Two-tone grouping is always active. The tip fade spans the last five links. Follower starts are fixed near the headband. Hold Shift to cycle settings backward. Close the window to exit.\n\nUse --shoot-clip PATH to play the Shoot gesture's neck and head motion from a local GLB or VRMA. Space replays it. Press 8 to compare stabilized and original hair interpolation.\n\nUse --curls for a close-up of the hair curls and ribbons. Press 9 to compare flex with the original mesh.\n\nUse --spin-clip PATH to play the authored hip turn from a local GLB or VRMA once in the rod preview. Space replays the turn."
                );
                if controls.water {
                    println!("Water preview keys: I/K volume, J/L flow speed, U/O viscosity.");
                }
                return Ok(());
            }
            _ => bail!("unknown option {arg}; use --help"),
        }
    }

    if controls.curl_demo {
        ensure!(
            cfg!(target_os = "linux")
                && controls.hair_motion == Some(HairMotion::Rod)
                && !controls.water,
            "--curls requires the Ubuntu bending-rod preview"
        );
    }
    if spin_clip_path.is_some() || shoot_clip_path.is_some() {
        ensure!(
            spin_clip_path.is_none() || shoot_clip_path.is_none(),
            "select one motion clip"
        );
        ensure!(
            cfg!(target_os = "linux")
                && controls.hair_motion == Some(HairMotion::Rod)
                && !controls.water
                && snapshot.is_none(),
            "motion clips require the interactive Ubuntu bending-rod preview"
        );
    }

    if let Some(path) = snapshot {
        let mut scene = scene::Scene::new(WIDTH, HEIGHT, controls)?;
        let started = std::time::Instant::now();
        let count = frames.unwrap_or(1);
        for _ in 0..count {
            scene.advance(controls);
        }
        let mut pixels = vec![0; WIDTH as usize * HEIGHT as usize * 4];
        let drawn = scene.draw(controls, &mut pixels);
        let mut encoder = png::Encoder::new(File::create(&path)?, WIDTH, HEIGHT);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.write_header()?.write_image_data(&pixels)?;
        println!(
            "hair: advanced {count} preview frame(s) and saved {} in {:.3}s",
            path.display(),
            started.elapsed().as_secs_f64()
        );
        if controls.water {
            println!("hair: medium water surface, {} triangles", drawn.triangles);
        } else if let Some(motion) = controls.hair_motion {
            println!(
                "hair: {}, {} guides, {} guide line segments, {} follower line segments, {} debug line segments",
                motion.label(),
                scene.guide_count(),
                drawn.hair_segments,
                drawn.follower_segments,
                drawn.segments,
            );
        } else if controls.layers.field || controls.layers.guides {
            println!(
                "hair: {} field seeds, {} hair-root seeds, {} traced segments",
                if controls.layers.field {
                    solver::FIELD_STREAMLINE_SEEDS
                } else {
                    0
                },
                if controls.layers.guides {
                    scene.guide_count()
                } else {
                    0
                },
                drawn.segments,
            );
        }
        return Ok(());
    }

    #[cfg(target_os = "linux")]
    {
        let clip = if let Some(path) = shoot_clip_path {
            Some(host::MotionClip::Shoot(shoot_clip::ShootClip::load(&path)?))
        } else {
            spin_clip_path
                .as_deref()
                .map(spin_clip::SpinClip::load)
                .transpose()?
                .map(host::MotionClip::Spin)
        };
        if let Some(clip) = &clip {
            controls = clip.pose_at(0.0, controls);
        }
        let scene = scene::Scene::new(WIDTH, HEIGHT, controls)?;
        host::run(WIDTH, HEIGHT, controls, frames, scene, clip)
    }
    #[cfg(target_os = "trueos")]
    {
        ui4::run(WIDTH, HEIGHT, controls, frames)
    }
    #[cfg(not(any(target_os = "linux", target_os = "trueos")))]
    bail!("use --snapshot on this platform");
}
