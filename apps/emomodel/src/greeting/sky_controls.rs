use std::{
    fmt::Display,
    io,
    ops::Range,
    pin::Pin,
    task::{Context, Poll, Waker},
};

use crossterm::{
    cursor::{Hide, MoveTo, Show},
    event::{Event, EventStream, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind},
    queue,
    style::{Attribute, Color, Print, SetAttribute, SetForegroundColor},
    terminal::{self, Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen},
};
use futures_core::Stream;
use trueos::vshell::{self, TerminalLease};

use crate::{autobs::CameraLens, light::SkinTone};

use super::{
    FrameBudget,
    outline_level::{MAX_LEVEL, MIN_LEVEL, OFF_LEVEL},
    sky_light::{DEFAULT_KELVIN, Key, Levels, MAX_KELVIN, MIN_KELVIN},
};

const LABELS: [&str; 2] = ["sky   ", "sheen "];
const FIRST_COLUMN: u16 = LABELS[0].len() as u16;
const LEVEL_COUNT: u16 = 10;
const LIVE_COLUMN: u16 = FIRST_COLUMN + 2 * LEVEL_COUNT;
const KEY_LABEL: &str = "key  ";
const KEY_ROW: u16 = LABELS.len() as u16;
const SKIN_LABEL: &str = "skin ";
const SKIN_ROW: u16 = KEY_ROW + 1;
const KELVIN_ROW: u16 = SKIN_ROW + 1;
const FIREFLY_LABEL: &str = "firefly ";
const FIREFLY_CHOICES: &[(u16, &str, bool)] = &[
    (FIREFLY_LABEL.len() as u16, "off", false),
    (FIREFLY_LABEL.len() as u16 + 4, "on", true),
];
const INLINE_FIREFLY_COLUMN: u16 = 26;
const INLINE_FIREFLY_LABEL: &str = "fly";
const DRESS_LABEL: &str = "Dress ";
const DRESS_CHOICES: &[(u16, &str, bool)] = &[
    (DRESS_LABEL.len() as u16, "off", false),
    (DRESS_LABEL.len() as u16 + 4, "on", true),
];
const INLINE_DRESS_LABEL: &str = "Dress";
const INLINE_DRESS_COLUMN: u16 = FIRST_COLUMN + 2 * LEVEL_COUNT;
const HAIR_LABEL: &str = "Hair ";
const HAIR_CHOICES: &[(u16, &str, bool)] = &[
    (HAIR_LABEL.len() as u16, "off", false),
    (HAIR_LABEL.len() as u16 + 4, "on", true),
];
const INLINE_HAIR_LABEL: &str = "Hair";
const MSAA_LABEL: &str = "MSAA ";
const MSAA_CHOICES: &[(u8, &str)] = &[(1, "off"), (4, "4x")];
const OUTLINE_LABEL: &str = "Outline ";
const OUTLINE_WIDTH: u16 = OUTLINE_LABEL.len() as u16 + 2 * (MAX_LEVEL - MIN_LEVEL) as u16 + 1;
const OUTLINE_OFF_LABEL: &str = "Off";
const CAMERA_LABEL: &str = "Camera [c] ";
const LIGHTING_LABELS: [&str; 5] = [
    "Face light [l]",
    "Hair shadow [b]",
    "Shadow drift [v]",
    "Window light [w]",
    "Face texture [x]",
];
const KELVIN_VALUE_WIDTH: u16 = 5;
const MAX_TRACK_WIDTH: u16 = 16;
const EVENTS_PER_FRAME: usize = 8;
const FPS_WIDTH: u16 = 9;
const FPS_MSAA_WIDTH: u16 = " | MSAA Off".len() as u16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct LightingExperiments {
    pub(super) face_light: bool,
    pub(super) hair_shadow: bool,
    pub(super) moved_hair_shadow: bool,
    pub(super) window_light: bool,
    pub(super) face_texture: bool,
}

impl Default for LightingExperiments {
    fn default() -> Self {
        Self {
            face_light: true,
            hair_shadow: true,
            moved_hair_shadow: false,
            window_light: false,
            face_texture: false,
        }
    }
}

pub(super) struct SkyControls {
    events: EventStream,
    lease: Option<TerminalLease>,
    levels: Levels,
    kelvin: u16,
    presented_fps_tenths: Option<u16>,
    presented_samples: Option<u8>,
    frame_budget: Option<FrameBudget>,
    skinning_status: (&'static str, bool),
    dress: Option<bool>,
    hair: bool,
    msaa: Option<Msaa>,
    outline_level: Option<u8>,
    outline_choice: Option<u8>,
    camera_lens: Option<CameraLens>,
    lighting_experiments: Option<LightingExperiments>,
}

impl SkyControls {
    pub(super) fn open() -> io::Result<Self> {
        let lease = vshell::terminal_initial_lease()
            .map_err(|error| io::Error::other(error.to_string()))?;
        if let Err(error) = terminal::enable_raw_mode() {
            let _ = lease.release_to_shell();
            return Err(error);
        }
        let controls = Self {
            events: EventStream::new(),
            lease: Some(lease),
            levels: Levels::emomodel_defaults(0),
            kelvin: DEFAULT_KELVIN,
            presented_fps_tenths: None,
            presented_samples: None,
            frame_budget: None,
            skinning_status: ("", false),
            dress: None,
            hair: true,
            msaa: None,
            outline_level: None,
            outline_choice: None,
            camera_lens: None,
            lighting_experiments: None,
        };
        controls.draw(true)?;
        Ok(controls)
    }

    pub(super) fn start_lighting(&mut self, now_ns: u64) -> Levels {
        self.levels.live_started_ns = self.levels.live_started_ns.map(|_| now_ns);
        self.levels
    }

    pub(super) fn enable_dress(&mut self) -> io::Result<()> {
        if self.dress.is_none() {
            self.dress = Some(false);
            self.draw(false)?;
        }
        Ok(())
    }

    pub(super) fn dress(&self) -> bool {
        self.dress.unwrap_or(false)
    }

    pub(super) fn set_presented_fps(
        &mut self,
        fps: Option<f64>,
        samples: Option<u8>,
    ) -> io::Result<()> {
        let fps_tenths = fps.map(|fps| (fps * 10.0).round().clamp(0.0, 9_999.0) as u16);
        if self.presented_fps_tenths == fps_tenths && self.presented_samples == samples {
            return Ok(());
        }
        self.presented_fps_tenths = fps_tenths;
        self.presented_samples = samples;
        let (columns, rows) = match terminal::size() {
            Ok(size) => size,
            Err(error) if error.kind() == io::ErrorKind::NotConnected => return Ok(()),
            Err(error) => return Err(error),
        };
        let mut output = Vec::new();
        self.draw_fps(&mut output, columns, rows.saturating_sub(1))?;
        if !output.is_empty() {
            write_terminal(&output)?;
        }
        Ok(())
    }

    pub(super) fn set_frame_budget(&mut self, budget: Option<FrameBudget>) -> io::Result<()> {
        if self.frame_budget.is_none() && budget.is_none() {
            return Ok(());
        }
        self.frame_budget = budget;
        let (columns, rows) = match terminal::size() {
            Ok(size) => size,
            Err(error) if error.kind() == io::ErrorKind::NotConnected => return Ok(()),
            Err(error) => return Err(error),
        };
        let mut output = Vec::new();
        self.draw_frame_budget(&mut output, columns, rows.saturating_sub(1))?;
        if !output.is_empty() {
            write_terminal(&output)?;
        }
        Ok(())
    }

    pub(super) fn set_skinning_status(
        &mut self,
        label: &'static str,
        fallback: bool,
    ) -> io::Result<()> {
        if self.skinning_status == (label, fallback) {
            return Ok(());
        }
        self.skinning_status = (label, fallback);
        let (columns, rows) = match terminal::size() {
            Ok(size) => size,
            Err(error) if error.kind() == io::ErrorKind::NotConnected => return Ok(()),
            Err(error) => return Err(error),
        };
        let mut output = Vec::new();
        self.draw_skinning_status(&mut output, columns, rows)?;
        if !output.is_empty() {
            write_terminal(&output)?;
        }
        Ok(())
    }

    pub(super) fn hair(&self) -> bool {
        self.hair
    }

    pub(super) fn enable_msaa(
        &mut self,
        msaa2: bool,
        msaa4: bool,
        requested: u8,
    ) -> io::Result<()> {
        if msaa2 || msaa4 {
            let mut msaa = Msaa {
                requested: 1,
                msaa2,
                msaa4,
                extent_supported: true,
            };
            if msaa.supports(requested) {
                msaa.requested = requested;
            }
            self.msaa = Some(msaa);
            self.draw(false)?;
        }
        Ok(())
    }

    pub(super) fn msaa_samples(&self) -> Option<u8> {
        self.msaa.map(|msaa| msaa.requested)
    }

    pub(super) fn set_msaa_samples(&mut self, samples: u8) -> io::Result<()> {
        if let Some(msaa) = &mut self.msaa
            && msaa.supports(samples)
            && samples != msaa.requested
        {
            msaa.requested = samples;
            self.draw(false)?;
        }
        Ok(())
    }

    pub(super) fn set_msaa_extent_supported(&mut self, supported: bool) -> io::Result<()> {
        if let Some(msaa) = &mut self.msaa
            && supported != msaa.extent_supported
        {
            msaa.extent_supported = supported;
            self.draw(false)?;
        }
        Ok(())
    }

    pub(super) fn set_outline_level(&mut self, level: Option<u8>) -> io::Result<()> {
        if self.outline_level != level {
            self.outline_level = level;
            self.draw(false)?;
        }
        Ok(())
    }

    pub(super) fn take_outline_choice(&mut self) -> Option<u8> {
        self.outline_choice.take()
    }

    pub(super) fn camera_lens(&self) -> CameraLens {
        self.camera_lens.unwrap_or_default()
    }

    pub(super) fn enable_camera_lenses(&mut self, lens: CameraLens) -> io::Result<()> {
        self.camera_lens = Some(lens);
        self.draw(false)
    }

    pub(super) fn enable_lighting_experiments(&mut self) -> io::Result<()> {
        self.lighting_experiments = Some(LightingExperiments::default());
        self.draw(false)
    }

    pub(super) fn lighting_experiments(&self) -> LightingExperiments {
        self.lighting_experiments.unwrap_or_default()
    }

    pub(super) fn set_lighting_experiments(
        &mut self,
        experiments: LightingExperiments,
    ) -> io::Result<()> {
        if self
            .lighting_experiments
            .is_some_and(|selected| selected != experiments)
        {
            self.lighting_experiments = Some(experiments);
            self.draw(false)?;
        }
        Ok(())
    }

    pub(super) fn poll(&mut self) -> io::Result<Option<Levels>> {
        let before = self.levels;
        let before_dress = self.dress;
        let before_hair = self.hair;
        let before_msaa = self.msaa_samples();
        let before_camera = self.camera_lens;
        let before_experiments = self.lighting_experiments;
        let mut redraw = false;
        let mut reentered = false;
        let mut context = Context::from_waker(Waker::noop());
        for _ in 0..EVENTS_PER_FRAME {
            let Poll::Ready(Some(event)) = Pin::new(&mut self.events).poll_next(&mut context)
            else {
                break;
            };
            match event? {
                Event::Mouse(mouse) if mouse.kind == MouseEventKind::Down(MouseButton::Left) => {
                    self.select(mouse.row, mouse.column);
                }
                Event::Key(key)
                    if key.kind == KeyEventKind::Press && key.modifiers == KeyModifiers::NONE =>
                {
                    match key.code {
                        KeyCode::Char('c') => {
                            self.camera_lens = self.camera_lens.map(CameraLens::next);
                        }
                        KeyCode::Char('g') => self.toggle_live(),
                        KeyCode::Char('h') => self.hair = !self.hair,
                        KeyCode::Char('m') => {
                            if let Some(msaa) = &mut self.msaa {
                                msaa.toggle();
                            }
                        }
                        KeyCode::Char('l') => {
                            if let Some(experiments) = &mut self.lighting_experiments {
                                experiments.face_light = !experiments.face_light;
                            }
                        }
                        KeyCode::Char('b') => {
                            if let Some(experiments) = &mut self.lighting_experiments {
                                experiments.hair_shadow = !experiments.hair_shadow;
                            }
                        }
                        KeyCode::Char('v') => {
                            if let Some(experiments) = &mut self.lighting_experiments {
                                experiments.moved_hair_shadow = !experiments.moved_hair_shadow;
                            }
                        }
                        KeyCode::Char('w') => {
                            if let Some(experiments) = &mut self.lighting_experiments {
                                experiments.window_light = !experiments.window_light;
                            }
                        }
                        KeyCode::Char('x') => {
                            if let Some(experiments) = &mut self.lighting_experiments {
                                experiments.face_texture = !experiments.face_texture;
                            }
                        }
                        _ => (),
                    }
                }
                Event::Resize(_, _) => {
                    // Shell3 resets the screen when the app takes back its lease.
                    if let Ok(lease) = vshell::terminal_initial_lease()
                        && self.lease.as_ref() != Some(&lease)
                    {
                        self.lease = Some(lease);
                        reentered = true;
                    }
                    redraw = true;
                }
                _ => {}
            }
        }
        let changed = self.levels != before;
        if changed
            || self.dress != before_dress
            || self.hair != before_hair
            || self.msaa_samples() != before_msaa
            || self.camera_lens != before_camera
            || self.lighting_experiments != before_experiments
            || redraw
        {
            self.draw(reentered)?;
        }
        Ok(changed.then_some(self.levels))
    }

    fn toggle_live(&mut self) {
        self.levels.live_started_ns = self
            .levels
            .live_started_ns
            .is_none()
            .then(trueos::clock::monotonic_nanos);
    }

    fn select(&mut self, row: u16, column: u16) {
        let Ok((columns, rows)) = terminal::size() else {
            return;
        };
        let rows = rows.saturating_sub(1);
        if row >= rows {
            return;
        }
        if row < KEY_ROW && column < INLINE_DRESS_COLUMN {
            if row == 0 && column >= sky_columns(columns) {
                return;
            }
            if let Some(level) = level_at(column) {
                match row {
                    0 => self.levels.sky = level,
                    1 => self.levels.sheen = level,
                    _ => {}
                }
            }
            return;
        }
        if row == SKIN_ROW {
            if let Some((_, _, tone)) = skin_choices()
                .find(|(cells, _, _)| cells.end <= columns && cells.contains(&column))
            {
                self.levels.skin_tone = tone;
            }
            return;
        }
        if live_control(columns, rows).is_some_and(|control| {
            control
                .selection(row, column, self.levels.live_started_ns.is_some(), &[])
                .is_some()
        }) {
            self.toggle_live();
            return;
        }
        let controls = self.lighting_controls(columns, rows);
        if let Some(experiments) = &mut self.lighting_experiments {
            let settings = [
                &mut experiments.face_light,
                &mut experiments.hair_shadow,
                &mut experiments.moved_hair_shadow,
                &mut experiments.window_light,
                &mut experiments.face_texture,
            ];
            for (control, enabled) in controls.into_iter().zip(settings) {
                if let Some(selected) =
                    control.and_then(|control| control.selection(row, column, *enabled, &[]))
                {
                    *enabled = selected;
                    return;
                }
            }
        }
        if self.outline_row(columns, rows) == Some(row)
            && let Some((_, level)) =
                outline_choices().find(|(cells, _)| cells.end <= columns && cells.contains(&column))
        {
            self.outline_choice = Some(level);
            return;
        }
        if self.camera_row(columns, rows) == Some(row) {
            if camera_choices_fit(columns) {
                if let Some((_, lens)) = camera_choices().find(|(cells, _)| cells.contains(&column))
                {
                    self.camera_lens = Some(lens);
                }
            } else if column < CAMERA_LABEL.len() as u16 + self.camera_lens().label().len() as u16 {
                self.camera_lens = self.camera_lens.map(CameraLens::next);
            }
            return;
        }
        let firefly = firefly_control(self.levels.key, columns, rows);
        let dress = self
            .dress
            .and_then(|_| dress_control(self.levels.key, columns, rows, firefly));
        let hair = hair_control(self.levels.key, columns, rows, firefly, dress);
        if let Some(msaa) = &mut self.msaa
            && msaa.row(self.levels.key, columns, rows, &[firefly, dress, hair]) == Some(row)
            && let Some((_, _, samples)) =
                msaa.choices().find(|(cells, _, _)| cells.contains(&column))
        {
            msaa.requested = samples;
            return;
        }
        if let Some(control) = hair
            && let Some(enabled) = control.selection(row, column, self.hair, HAIR_CHOICES)
        {
            self.hair = enabled;
            return;
        }
        if let Some(enabled) = self.dress
            && let Some(control) = dress
            && let Some(enabled) = control.selection(row, column, enabled, DRESS_CHOICES)
        {
            self.dress = Some(enabled);
            return;
        }
        if let Some(control) = firefly
            && let Some(enabled) =
                control.selection(row, column, self.levels.firefly, FIREFLY_CHOICES)
        {
            self.levels.firefly = enabled;
            return;
        }
        if row == KEY_ROW {
            let choice = self
                .key_choices()
                .find(|(cells, _, _)| cells.end <= columns && cells.contains(&column));
            if let Some((_, _, key)) = choice {
                self.levels.key = key;
            }
        } else if row == KELVIN_ROW
            && rows > KELVIN_ROW
            && matches!(self.levels.key, Key::Kelvin(_))
            && let Some(kelvin) = kelvin_at(column, kelvin_track(columns))
        {
            self.kelvin = kelvin;
            self.levels.key = Key::Kelvin(kelvin);
        }
    }

    fn key_choices(&self) -> impl Iterator<Item = (Range<u16>, &'static str, Key)> {
        let mut start = KEY_LABEL.len() as u16;
        [
            ("white", Key::Neutral),
            ("sunrise", Key::Sunrise),
            ("kelvin", Key::Kelvin(self.kelvin)),
        ]
        .into_iter()
        .map(move |(label, key)| {
            let cells = start..start + label.len() as u16;
            start = cells.end + 1;
            (cells, label, key)
        })
    }

    fn draw(&self, setup: bool) -> io::Result<()> {
        let mut output = Vec::new();
        if setup {
            // Request button reports using SGR coordinates so motion does not fill the input queue.
            queue!(
                output,
                EnterAlternateScreen,
                Hide,
                Print("\x1b[?1006h\x1b[?1000h")
            )?;
        }
        let (columns, terminal_rows) = match terminal::size() {
            Ok(size) => size,
            Err(error) if !setup && error.kind() == io::ErrorKind::NotConnected => return Ok(()),
            Err(error) => return Err(error),
        };
        let rows = terminal_rows.saturating_sub(1);
        let firefly = firefly_control(self.levels.key, columns, rows);
        let dress = self.dress.and_then(|enabled| {
            dress_control(self.levels.key, columns, rows, firefly).map(|control| (control, enabled))
        });
        let hair = hair_control(
            self.levels.key,
            columns,
            rows,
            firefly,
            dress.map(|(control, _)| control),
        );
        let msaa = self.msaa.and_then(|msaa| {
            let preceding = [firefly, dress.map(|(control, _)| control), hair];
            msaa.row(self.levels.key, columns, rows, &preceding)
                .map(|row| (row, msaa))
        });
        for (row, (label, selected)) in LABELS
            .into_iter()
            .zip([self.levels.sky, self.levels.sheen])
            .take(usize::from(rows))
            .enumerate()
        {
            let slider_columns = if row == 0 {
                sky_columns(columns)
            } else {
                columns
            };
            let digits = slider_columns
                .saturating_sub(FIRST_COLUMN)
                .div_ceil(2)
                .min(LEVEL_COUNT);
            draw_label(&mut output, row as u16, slider_columns, label)?;
            for digit in 0..digits as u8 {
                if digit != 0 {
                    queue!(output, Print(' '))?;
                }
                draw_choice(&mut output, char::from(b'0' + digit), digit == selected)?;
            }
        }
        if let Some(control) = live_control(columns, rows) {
            control.draw_inline(&mut output, self.levels.live_started_ns.is_some())?;
        }
        if rows > KEY_ROW {
            draw_label(&mut output, KEY_ROW, columns, KEY_LABEL)?;
            for (cells, label, key) in self.key_choices() {
                if cells.end <= columns {
                    queue!(output, MoveTo(cells.start, KEY_ROW))?;
                    draw_choice(&mut output, label, self.levels.key == key)?;
                }
            }
        }
        if rows > SKIN_ROW {
            draw_label(&mut output, SKIN_ROW, columns, SKIN_LABEL)?;
            for (cells, label, tone) in skin_choices().filter(|(cells, _, _)| cells.end <= columns) {
                queue!(output, MoveTo(cells.start, SKIN_ROW))?;
                draw_choice(&mut output, label, self.levels.skin_tone == tone)?;
            }
        }
        let outline_row = self.outline_row(columns, rows);
        for row in KELVIN_ROW..self.controls_before_outline().min(rows) {
            if matches!(firefly, Some(ToggleControl::Row(at)) if at == row) {
                draw_toggle_row(
                    &mut output,
                    row,
                    columns,
                    FIREFLY_LABEL,
                    FIREFLY_CHOICES,
                    self.levels.firefly,
                )?;
            } else if let Some((ToggleControl::Row(at), enabled)) = dress
                && at == row
            {
                draw_toggle_row(
                    &mut output,
                    row,
                    columns,
                    DRESS_LABEL,
                    DRESS_CHOICES,
                    enabled,
                )?;
            } else if matches!(hair, Some(ToggleControl::Row(at)) if at == row) {
                draw_toggle_row(
                    &mut output,
                    row,
                    columns,
                    HAIR_LABEL,
                    HAIR_CHOICES,
                    self.hair,
                )?;
            } else if let Some((at, msaa)) = msaa
                && at == row
            {
                msaa.draw(&mut output, row, columns)?;
            } else {
                draw_label(&mut output, row, columns, "")?;
                if row == KELVIN_ROW
                    && let Key::Kelvin(kelvin) = self.levels.key
                {
                    draw_kelvin_track(&mut output, columns, kelvin)?;
                }
            }
        }
        if let Some(control) = firefly {
            control.draw_inline(&mut output, self.levels.firefly)?;
        }
        if let Some((control, enabled)) = dress {
            control.draw_inline(&mut output, enabled)?;
        }
        if let Some(control) = hair {
            control.draw_inline(&mut output, self.hair)?;
        }
        if let Some(row) = outline_row {
            draw_label(&mut output, row, columns, OUTLINE_LABEL)?;
            for (cells, level) in outline_choices().filter(|(cells, _)| cells.end <= columns) {
                queue!(output, MoveTo(cells.start, row))?;
                let selected = self.outline_level == Some(level);
                if level == OFF_LEVEL {
                    draw_choice(&mut output, OUTLINE_OFF_LABEL, selected)?;
                } else {
                    draw_choice(&mut output, level, selected)?;
                }
            }
        }
        if let Some(row) = self.camera_row(columns, rows) {
            draw_label(&mut output, row, columns, CAMERA_LABEL)?;
            if camera_choices_fit(columns) {
                for (cells, lens) in camera_choices() {
                    queue!(output, MoveTo(cells.start, row))?;
                    draw_choice(&mut output, lens.label(), self.camera_lens() == lens)?;
                }
            } else {
                draw_choice(&mut output, self.camera_lens().label(), true)?;
            }
        }
        if let Some(experiments) = self.lighting_experiments {
            for row in self.after_camera(columns, rows)..self.frame_budget_row(columns, rows) {
                draw_label(&mut output, row, columns, "")?;
            }
            let controls = self.lighting_controls(columns, rows);
            for (control, enabled) in controls.into_iter().zip([
                experiments.face_light,
                experiments.hair_shadow,
                experiments.moved_hair_shadow,
                experiments.window_light,
                experiments.face_texture,
            ]) {
                if let Some(control) = control {
                    control.draw_inline(&mut output, enabled)?;
                }
            }
        }
        self.draw_fps(&mut output, columns, rows)?;
        self.draw_frame_budget(&mut output, columns, rows)?;
        self.draw_skinning_status(&mut output, columns, terminal_rows)?;
        write_terminal(&output)?;
        if setup && let Some(lease) = &self.lease {
            lease
                .acknowledge_ready()
                .map_err(|error| io::Error::other(error.to_string()))?;
        }
        Ok(())
    }

    fn controls_before_outline(&self) -> u16 {
        KELVIN_ROW + 3 + u16::from(self.dress.is_some()) + u16::from(self.msaa.is_some())
    }

    fn outline_row(&self, columns: u16, rows: u16) -> Option<u16> {
        self.outline_level?;
        let row = self.controls_before_outline();
        (row < rows && columns >= OUTLINE_WIDTH).then_some(row)
    }

    fn after_outline(&self, columns: u16, rows: u16) -> u16 {
        self.outline_row(columns, rows)
            .map_or_else(|| self.controls_before_outline(), |row| row + 1)
    }

    fn camera_row(&self, columns: u16, rows: u16) -> Option<u16> {
        self.camera_lens?;
        let row = self.after_outline(columns, rows);
        let label_width = CAMERA_LABEL.len() as u16;
        let lens_width = CameraLens::ALL
            .into_iter()
            .map(|lens| lens.label().len() as u16)
            .max()
            .unwrap_or_default();
        (row < rows && columns >= label_width + lens_width).then_some(row)
    }

    fn after_camera(&self, columns: u16, rows: u16) -> u16 {
        self.after_outline(columns, rows) + u16::from(self.camera_row(columns, rows).is_some())
    }

    fn lighting_controls(
        &self,
        columns: u16,
        rows: u16,
    ) -> [Option<ToggleControl>; LIGHTING_LABELS.len()] {
        if self.lighting_experiments.is_none() {
            return [None; LIGHTING_LABELS.len()];
        }
        let mut row = self.after_camera(columns, rows);
        let mut column = 0;
        LIGHTING_LABELS.map(|label| {
            let width = label.len() as u16;
            if width > columns {
                return None;
            }
            if column + width > columns {
                row += 1;
                column = 0;
            }
            let control = inline_control(row, column, label, columns, rows);
            column += width + 2;
            control
        })
    }

    fn frame_budget_row(&self, columns: u16, rows: u16) -> u16 {
        self.lighting_controls(columns, rows)
            .into_iter()
            .flatten()
            .fold(
                self.after_camera(columns, rows),
                |start, control| match control {
                    ToggleControl::Inline { row, .. } => start.max(row + 1),
                    ToggleControl::Row(_) => start,
                },
            )
    }

    fn draw_frame_budget(&self, output: &mut Vec<u8>, columns: u16, rows: u16) -> io::Result<()> {
        let start = self.frame_budget_row(columns, rows);
        if start >= rows {
            return Ok(());
        }
        let lines = self.frame_budget.map(|budget| {
            [
                budget_line(
                    "Frame ms",
                    columns,
                    &[
                        ("CPU", budget.stage_ms),
                        ("Upload", budget.upload_ms),
                        ("Draw", budget.gpu_call_ms),
                    ],
                ),
                budget_line(
                    "CPU ms",
                    columns,
                    &[
                        ("Pose", budget.pose_ms),
                        ("Shade/UV", budget.shade_uv_ms),
                        ("Hair", budget.hair_ms),
                        ("Clips", budget.accessory_ms),
                    ],
                ),
                if budget.shadow_ms > 0.0 {
                    budget_line("Light ms", columns, &[("Map", budget.shadow_ms)])
                } else {
                    String::new()
                },
            ]
        });
        let count = 2 + u16::from(self.lighting_experiments.is_some());
        for (index, row) in (start..(start + count).min(rows)).enumerate() {
            let line = lines.as_ref().map_or("", |lines| lines[index].as_str());
            draw_label(output, row, columns, line)?;
        }
        Ok(())
    }

    fn draw_fps(&self, output: &mut Vec<u8>, columns: u16, rows: u16) -> io::Result<()> {
        if rows != 0
            && let Some(column) = fps_column(columns)
        {
            queue!(output, MoveTo(column, 0))?;
            if let Some(tenths) = self.presented_fps_tenths {
                queue!(
                    output,
                    Print(format_args!("{:>5.1} FPS", f64::from(tenths) / 10.0))
                )?;
            } else {
                queue!(output, Print("   -- FPS"))?;
            }
            if fps_has_samples(columns) {
                let mode = match self.presented_samples {
                    Some(1) => "Off",
                    Some(2) => "2x",
                    Some(4) => "4x",
                    _ => "--",
                };
                queue!(output, Print(format_args!(" | MSAA {mode:>3}")))?;
            }
        }
        Ok(())
    }

    fn draw_skinning_status(
        &self,
        output: &mut Vec<u8>,
        columns: u16,
        rows: u16,
    ) -> io::Result<()> {
        if rows == 0 || columns == 0 {
            return Ok(());
        }
        let (label, fallback) = self.skinning_status;
        if fallback {
            queue!(output, SetForegroundColor(Color::Red))?;
        }
        let status = if label.is_empty() {
            String::new()
        } else {
            format!("Skinning {label}")
        };
        draw_label(output, rows - 1, columns.saturating_sub(1), &status)?;
        if fallback {
            queue!(output, SetForegroundColor(Color::Reset))?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct Msaa {
    requested: u8,
    msaa2: bool,
    msaa4: bool,
    extent_supported: bool,
}

impl Msaa {
    fn supports(self, samples: u8) -> bool {
        match samples {
            1 => true,
            2 => self.msaa2,
            4 => self.msaa4,
            _ => false,
        }
    }

    fn toggle(&mut self) {
        self.requested = if self.requested == 4 || !self.msaa4 {
            1
        } else {
            4
        };
    }

    fn choices(self) -> impl Iterator<Item = (Range<u16>, &'static str, u8)> {
        let mut start = MSAA_LABEL.len() as u16;
        MSAA_CHOICES
            .iter()
            .copied()
            .filter(move |&(samples, _)| self.supports(samples))
            .map(move |(samples, label)| {
                let cells = start..start + label.len() as u16;
                start = cells.end + 1;
                (cells, label, samples)
            })
    }

    fn row(
        self,
        key: Key,
        columns: u16,
        rows: u16,
        preceding: &[Option<ToggleControl>],
    ) -> Option<u16> {
        let row = next_control_row(key, preceding);
        let last = self.choices().last()?.0.end;
        (rows > row && columns >= last).then_some(row)
    }

    fn draw(self, output: &mut Vec<u8>, row: u16, columns: u16) -> io::Result<()> {
        draw_label(output, row, columns, MSAA_LABEL)?;
        let mut end = MSAA_LABEL.len() as u16;
        for (cells, label, samples) in self.choices() {
            queue!(output, MoveTo(cells.start, row))?;
            draw_choice(output, label, self.requested == samples)?;
            end = cells.end;
        }
        let status = if !self.extent_supported && self.requested > 1 {
            " (off at this size)"
        } else if self.requested == 2 {
            " (2x active)"
        } else {
            ""
        };
        if !status.is_empty() && usize::from(columns.saturating_sub(end)) >= status.len() {
            queue!(output, Print(status))?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
enum ToggleControl {
    Row(u16),
    Inline {
        row: u16,
        column: u16,
        label: &'static str,
    },
}

impl ToggleControl {
    fn selection(
        self,
        row: u16,
        column: u16,
        enabled: bool,
        choices: &[(u16, &str, bool)],
    ) -> Option<bool> {
        match self {
            Self::Row(at) if row == at => choices.iter().find_map(|&(start, label, value)| {
                (start..start + label.len() as u16)
                    .contains(&column)
                    .then_some(value)
            }),
            Self::Inline {
                row: at,
                column: start,
                label,
            } if row == at => (start..start + label.len() as u16)
                .contains(&column)
                .then_some(!enabled),
            _ => None,
        }
    }

    fn draw_inline(self, output: &mut Vec<u8>, enabled: bool) -> io::Result<()> {
        if let Self::Inline { row, column, label } = self {
            queue!(output, MoveTo(column, row))?;
            draw_choice(output, label, enabled)?;
        }
        Ok(())
    }
}

fn skin_choices() -> impl Iterator<Item = (Range<u16>, &'static str, SkinTone)> {
    let mut start = SKIN_LABEL.len() as u16;
    [
        ("Light", SkinTone::Light),
        ("Default", SkinTone::Default),
        ("Dark", SkinTone::Dark),
        ("Deep", SkinTone::Deep),
    ]
    .into_iter()
    .map(move |(label, tone)| {
        let cells = start..start + label.len() as u16;
        start = cells.end + 1;
        (cells, label, tone)
    })
}

fn camera_choices() -> impl Iterator<Item = (Range<u16>, CameraLens)> {
    let mut start = CAMERA_LABEL.len() as u16;
    CameraLens::ALL.into_iter().map(move |lens| {
        let cells = start..start + lens.label().len() as u16;
        start = cells.end + 1;
        (cells, lens)
    })
}

fn camera_choices_fit(columns: u16) -> bool {
    camera_choices()
        .last()
        .is_some_and(|(cells, _)| cells.end <= columns)
}

fn live_control(columns: u16, rows: u16) -> Option<ToggleControl> {
    inline_control(1, LIVE_COLUMN, "Live", columns, rows)
}

fn firefly_control(key: Key, columns: u16, rows: u16) -> Option<ToggleControl> {
    let row = KELVIN_ROW + u16::from(matches!(key, Key::Kelvin(_)));
    let (column, label, _) = FIREFLY_CHOICES[1];
    if rows > row && columns >= column + label.len() as u16 {
        Some(ToggleControl::Row(row))
    } else {
        inline_control(
            KEY_ROW,
            INLINE_FIREFLY_COLUMN,
            INLINE_FIREFLY_LABEL,
            columns,
            rows,
        )
    }
}

fn dress_control(
    key: Key,
    columns: u16,
    rows: u16,
    firefly: Option<ToggleControl>,
) -> Option<ToggleControl> {
    let (column, label, _) = DRESS_CHOICES[1];
    let row = KELVIN_ROW + u16::from(matches!(key, Key::Kelvin(_)));
    let row = row + u16::from(matches!(firefly, Some(ToggleControl::Row(at)) if at == row));
    if rows > row && columns >= column + label.len() as u16 {
        Some(ToggleControl::Row(row))
    } else if let Some(ToggleControl::Row(firefly_row)) = firefly {
        let (column, label, _) = FIREFLY_CHOICES[1];
        inline_control(
            firefly_row,
            column + label.len() as u16 + 2,
            INLINE_DRESS_LABEL,
            columns,
            rows,
        )
    } else {
        inline_control(1, INLINE_DRESS_COLUMN, INLINE_DRESS_LABEL, columns, rows)
    }
}

fn hair_control(
    key: Key,
    columns: u16,
    rows: u16,
    firefly: Option<ToggleControl>,
    dress: Option<ToggleControl>,
) -> Option<ToggleControl> {
    let row = next_control_row(key, &[firefly, dress]);
    let (column, label, _) = HAIR_CHOICES[1];
    if rows > row && columns >= column + label.len() as u16 {
        return Some(ToggleControl::Row(row));
    }
    let previous = dress
        .map(|control| (control, DRESS_CHOICES[1]))
        .or_else(|| firefly.map(|control| (control, FIREFLY_CHOICES[1])));
    if let Some((control, (column, choice, _))) = previous {
        let (row, end) = match control {
            ToggleControl::Row(row) => (row, column + choice.len() as u16),
            ToggleControl::Inline { row, column, label } => (row, column + label.len() as u16),
        };
        if let Some(control) = inline_control(row, end + 2, INLINE_HAIR_LABEL, columns, rows) {
            return Some(control);
        }
        if row == 1 {
            return None;
        }
    }
    inline_control(1, INLINE_DRESS_COLUMN, INLINE_HAIR_LABEL, columns, rows)
}

fn next_control_row(key: Key, preceding: &[Option<ToggleControl>]) -> u16 {
    let first = KELVIN_ROW + u16::from(matches!(key, Key::Kelvin(_)));
    preceding.iter().flatten().fold(first, |next, control| {
        if let ToggleControl::Row(at) = *control {
            next.max(at + 1)
        } else {
            next
        }
    })
}

fn inline_control(
    row: u16,
    column: u16,
    label: &'static str,
    columns: u16,
    rows: u16,
) -> Option<ToggleControl> {
    (rows > row && columns >= column + label.len() as u16).then_some(ToggleControl::Inline {
        row,
        column,
        label,
    })
}

impl Drop for SkyControls {
    fn drop(&mut self) {
        if let Some(lease) = self.lease.take()
            && lease.acknowledge_ready().is_ok()
        {
            let mut output = Vec::new();
            let _ = queue!(
                output,
                Print("\x1b[?1000l\x1b[?1006l"),
                LeaveAlternateScreen,
                Show
            );
            let _ = write_terminal(&output);
            let _ = lease.release_to_shell();
        }
        let _ = terminal::disable_raw_mode();
    }
}

fn draw_label(output: &mut Vec<u8>, row: u16, columns: u16, label: &str) -> io::Result<()> {
    let label = &label[..label.len().min(usize::from(columns))];
    queue!(
        output,
        MoveTo(0, row),
        Clear(ClearType::CurrentLine),
        Print(label)
    )
}

fn budget_line(label: &str, columns: u16, timings: &[(&str, f64)]) -> String {
    let width = usize::from(columns.saturating_sub(1));
    let mut line = String::from(label);
    for &(name, elapsed_ms) in timings {
        let value = format!("  {name} {elapsed_ms:.1}");
        if line.len() + value.len() > width {
            break;
        }
        line.push_str(&value);
    }
    line
}

fn draw_toggle_row(
    output: &mut Vec<u8>,
    row: u16,
    columns: u16,
    label: &str,
    choices: &[(u16, &str, bool)],
    enabled: bool,
) -> io::Result<()> {
    draw_label(output, row, columns, label)?;
    for &(column, choice, value) in choices {
        queue!(output, MoveTo(column, row))?;
        draw_choice(output, choice, enabled == value)?;
    }
    Ok(())
}

fn draw_choice(output: &mut Vec<u8>, choice: impl Display, selected: bool) -> io::Result<()> {
    if selected {
        queue!(
            output,
            SetAttribute(Attribute::Reverse),
            Print(choice),
            SetAttribute(Attribute::NoReverse)
        )
    } else {
        queue!(output, Print(choice))
    }
}

fn level_at(column: u16) -> Option<u8> {
    let offset = column.checked_sub(FIRST_COLUMN)?;
    let level = offset / 2;
    (offset.is_multiple_of(2) && level < LEVEL_COUNT).then_some(level as u8)
}

fn outline_choices() -> impl Iterator<Item = (Range<u16>, u8)> {
    let levels = (MIN_LEVEL..=MAX_LEVEL).map(|level| {
        let start = OUTLINE_LABEL.len() as u16 + 2 * u16::from(level - MIN_LEVEL);
        (start..start + 1, level)
    });
    let off = OUTLINE_WIDTH + 1;
    levels.chain(std::iter::once((
        off..off + OUTLINE_OFF_LABEL.len() as u16,
        OFF_LEVEL,
    )))
}

fn fps_column(columns: u16) -> Option<u16> {
    let width = if fps_has_samples(columns) {
        FPS_WIDTH + FPS_MSAA_WIDTH
    } else {
        FPS_WIDTH
    };
    columns
        .checked_sub(width)
        .filter(|&column| column > FIRST_COLUMN)
}

fn fps_has_samples(columns: u16) -> bool {
    columns >= FIRST_COLUMN + 2 * LEVEL_COUNT + FPS_WIDTH + FPS_MSAA_WIDTH
}

fn sky_columns(columns: u16) -> u16 {
    fps_column(columns).map_or(columns, |column| column - 1)
}

fn kelvin_track(columns: u16) -> Range<u16> {
    let start = KELVIN_VALUE_WIDTH + 1;
    let margin = 3 * KELVIN_VALUE_WIDTH + 3;
    let width = columns.saturating_sub(margin).min(MAX_TRACK_WIDTH);
    start..start + width
}

fn kelvin_at(column: u16, track: Range<u16>) -> Option<u16> {
    if track.len() < 2 || !track.contains(&column) {
        return None;
    }
    let offset = u32::from(column - track.start);
    let range = u32::from(MAX_KELVIN - MIN_KELVIN);
    let value = MAX_KELVIN - (offset * range / (track.len() as u32 - 1)) as u16;
    Some((value + 50) / 100 * 100)
}

fn draw_kelvin_track(output: &mut Vec<u8>, columns: u16, kelvin: u16) -> io::Result<()> {
    let track = kelvin_track(columns);
    if track.len() < 2 {
        if columns >= KELVIN_VALUE_WIDTH {
            queue!(output, Print(format_args!("{kelvin}K")))?;
        }
        return Ok(());
    }
    let span = track.len() as f32 - 1.0;
    let position = f32::from(MAX_KELVIN - kelvin) / f32::from(MAX_KELVIN - MIN_KELVIN);
    let selected = track.start + (position * span).round() as u16;
    queue!(output, Print(format_args!("{MAX_KELVIN}K ")))?;
    for column in track {
        let active = column == selected;
        draw_choice(output, if active { '|' } else { '-' }, active)?;
    }
    queue!(output, Print(format_args!(" {MIN_KELVIN}K {kelvin}K")))
}

fn write_terminal(output: &[u8]) -> io::Result<()> {
    if vshell::write(output) != output.len() {
        return Err(io::Error::new(
            io::ErrorKind::WriteZero,
            "sky controls terminal write",
        ));
    }
    Ok(())
}
