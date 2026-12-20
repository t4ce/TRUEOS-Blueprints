use std::collections::BTreeMap;

use crate::fs::{
    DEFAULT_PATH, DiskInfo, EntryKind, FileSystem, FsEntry, join_rel_path, normalize_rel_path,
    parent_rel_path, sort_entries,
};

/// Controls what kinds of items may be selected and whether multiple items are allowed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectionMode {
    /// Select a single file.
    SingleFile,
    /// Select a single folder.
    SingleFolder,
    /// Select a single file or folder (arbitrary).
    SingleAny,
    /// Select multiple files.
    MultiFile,
    /// Select multiple folders.
    MultiFolder,
    /// Select any combination of files and folders.
    MultiAny,
}

impl SelectionMode {
    pub const ALL: [SelectionMode; 6] = [
        Self::SingleFile,
        Self::SingleFolder,
        Self::SingleAny,
        Self::MultiFile,
        Self::MultiFolder,
        Self::MultiAny,
    ];

    pub const fn is_multi(self) -> bool {
        matches!(self, Self::MultiFile | Self::MultiFolder | Self::MultiAny)
    }

    pub const fn allows_files(self) -> bool {
        matches!(
            self,
            Self::SingleFile | Self::SingleAny | Self::MultiFile | Self::MultiAny
        )
    }

    pub const fn allows_folders(self) -> bool {
        matches!(
            self,
            Self::SingleFolder | Self::SingleAny | Self::MultiFolder | Self::MultiAny
        )
    }

    pub const fn allows(self, kind: EntryKind) -> bool {
        match kind {
            EntryKind::Dir => self.allows_folders(),
            EntryKind::File => self.allows_files(),
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::SingleFile => "SINGLE · FILE",
            Self::SingleFolder => "SINGLE · FOLDER",
            Self::SingleAny => "SINGLE · ANY",
            Self::MultiFile => "MULTI · FILES",
            Self::MultiFolder => "MULTI · FOLDERS",
            Self::MultiAny => "MULTI · ANY",
        }
    }

    pub const fn short_hint(self) -> &'static str {
        match self {
            Self::SingleFile => "Pick 1 file",
            Self::SingleFolder => "Pick 1 folder",
            Self::SingleAny => "Pick 1 file or folder",
            Self::MultiFile => "Toggle multiple files",
            Self::MultiFolder => "Toggle multiple folders",
            Self::MultiAny => "Toggle any files & folders",
        }
    }

    pub const fn next(self) -> Self {
        match self {
            Self::SingleFile => Self::SingleFolder,
            Self::SingleFolder => Self::SingleAny,
            Self::SingleAny => Self::MultiFile,
            Self::MultiFile => Self::MultiFolder,
            Self::MultiFolder => Self::MultiAny,
            Self::MultiAny => Self::SingleFile,
        }
    }
}

/// Live summary of the current selection returned by [`FilePicker::selection_summary`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectionSummary {
    pub total: usize,
    pub files: usize,
    pub folders: usize,
}

impl SelectionSummary {
    pub fn is_empty(&self) -> bool {
        self.total == 0
    }

    /// Short UI hint describing what is currently selected.
    pub fn badge(&self) -> String {
        match (self.files, self.folders) {
            (0, 0) => "NOTHING SELECTED".into(),
            (1, 0) => "FILE SELECTED".into(),
            (0, 1) => "FOLDER SELECTED".into(),
            (f, 0) => format!("{f} FILES SELECTED"),
            (0, d) => format!("{d} FOLDERS SELECTED"),
            (f, d) => format!("{} SELECTED ({f} file{}, {d} dir{})", f + d, plural(f), plural(d)),
        }
    }
}

fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

/// Backend-agnostic key actions accepted by [`FilePicker::handle_key`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PickerKey {
    Up,
    Down,
    PageUp,
    PageDown,
    Home,
    End,
    Enter,
    Back,
    ToggleMark,
    ToggleDisks,
    CycleMode,
    ClearSelection,
    Refresh,
    StartFilter,
    FilterChar(char),
    FilterBackspace,
    Escape,
    Confirm,
}

/// Outcome returned after feeding a key to [`FilePicker::handle_key`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PickerAction {
    Ignored,
    Changed,
    Confirmed(Vec<String>),
    Cancelled,
}

/// One row shown inside the list view.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ListRow {
    ParentDir { target: String },
    Entry(FsEntry),
}

/// Drop-in stateful file picker for TrueOSFS discs and paths.
pub struct FilePicker<F: FileSystem> {
    fs: F,
    mode: SelectionMode,
    disks: Vec<DiskInfo>,
    disk_index: usize,
    disk_dropdown_open: bool,
    disk_cursor: usize,
    current_path: String,
    entries: Vec<FsEntry>,
    visible_rows: Vec<ListRow>,
    cursor: usize,
    scroll_offset: usize,
    /// Map of full path (`trueosfs:discN/...`) -> `EntryKind` for all selected items.
    selected: BTreeMap<String, EntryKind>,
    filter: String,
    filtering: bool,
    error: Option<String>,
    status: String,
    last_confirmed: Option<Vec<String>>,
}

impl<F: FileSystem> FilePicker<F> {
    /// Create a picker starting at `apps/common` (`DEFAULT_PATH`).
    pub fn new(fs: F, mode: SelectionMode) -> Self {
        Self::with_initial_path(fs, DEFAULT_PATH, mode)
    }

    /// Create a picker starting at an explicit relative path inside the primary disc.
    pub fn with_initial_path(fs: F, initial_path: impl Into<String>, mode: SelectionMode) -> Self {
        let mut picker = Self {
            fs,
            mode,
            disks: Vec::new(),
            disk_index: 0,
            disk_dropdown_open: false,
            disk_cursor: 0,
            current_path: normalize_rel_path(&initial_path.into()),
            entries: Vec::new(),
            visible_rows: Vec::new(),
            cursor: 0,
            scroll_offset: 0,
            selected: BTreeMap::new(),
            filter: String::new(),
            filtering: false,
            error: None,
            status: String::new(),
            last_confirmed: None,
        };
        picker.reload_disks(true);
        picker
    }

    pub fn fs(&self) -> &F {
        &self.fs
    }

    pub fn fs_mut(&mut self) -> &mut F {
        &mut self.fs
    }

    pub fn mode(&self) -> SelectionMode {
        self.mode
    }

    /// Change the selection mode at runtime, pruning entries disallowed by the new mode.
    pub fn set_mode(&mut self, mode: SelectionMode) {
        self.mode = mode;
        self.selected.retain(|_, kind| mode.allows(*kind));
        if !mode.is_multi() && self.selected.len() > 1 {
            if let Some((first_path, first_kind)) = self.selected.iter().next().map(|(p, k)| (p.clone(), *k)) {
                self.selected.clear();
                self.selected.insert(first_path, first_kind);
            }
        }
        self.status = format!("Mode -> {} ({})", mode.label(), mode.short_hint());
    }

    pub fn disks(&self) -> &[DiskInfo] {
        &self.disks
    }

    pub fn active_disk_index(&self) -> usize {
        self.disk_index
    }

    pub fn active_disk(&self) -> Option<&DiskInfo> {
        self.disks.get(self.disk_index)
    }

    pub fn is_disk_dropdown_open(&self) -> bool {
        self.disk_dropdown_open
    }

    pub fn disk_cursor(&self) -> usize {
        self.disk_cursor
    }

    pub fn toggle_disk_dropdown(&mut self) {
        if self.disks.is_empty() {
            self.reload_disks(false);
        }
        self.disk_dropdown_open = !self.disk_dropdown_open;
        if self.disk_dropdown_open {
            self.disk_cursor = self.disk_index;
            self.filtering = false;
            self.status = "Select a TrueOSFS disc (Up/Down, Enter, Esc)".into();
        }
    }

    pub fn select_disk(&mut self, index: usize) {
        if index >= self.disks.len() {
            return;
        }
        self.disk_index = index;
        self.disk_cursor = index;
        self.disk_dropdown_open = false;
        self.filter.clear();
        self.filtering = false;
        let preferred = DEFAULT_PATH.to_owned();
        if self.try_load_dir(&preferred) {
            self.current_path = preferred;
        } else if self.try_load_dir("") {
            self.current_path.clear();
        }
        let label = self
            .active_disk()
            .map(|d| d.display_title())
            .unwrap_or_default();
        self.status = format!("Switched to disc {label}");
    }

    pub fn current_path(&self) -> &str {
        &self.current_path
    }

    /// Build the full TrueOSFS path including the active disc selector.
    pub fn full_path(&self, rel: &str) -> String {
        let rel = normalize_rel_path(rel);
        match self.active_disk() {
            Some(disk) if rel.is_empty() => disk.id.clone(),
            Some(disk) => format!("{}/{rel}", disk.id),
            None => rel,
        }
    }

    /// True if at least one item is currently selected.
    pub fn has_selection(&self) -> bool {
        !self.selected.is_empty()
    }

    /// Returns the first selected full path, if any.
    pub fn selected_path(&self) -> Option<String> {
        self.selected.keys().next().cloned()
    }

    /// Returns all currently selected full paths in sorted order.
    pub fn selected_paths(&self) -> Vec<String> {
        self.selected.keys().cloned().collect()
    }

    /// Returns whether a given full path is currently selected.
    pub fn is_selected(&self, full_path: &str) -> bool {
        self.selected.contains_key(full_path)
    }

    /// Returns live counts and a human-readable selection hint.
    pub fn selection_summary(&self) -> SelectionSummary {
        let mut files = 0usize;
        let mut folders = 0usize;
        for kind in self.selected.values() {
            match kind {
                EntryKind::File => files += 1,
                EntryKind::Dir => folders += 1,
            }
        }
        SelectionSummary {
            total: files + folders,
            files,
            folders,
        }
    }

    pub fn last_confirmed(&self) -> Option<&[String]> {
        self.last_confirmed.as_deref()
    }

    pub fn visible_rows(&self) -> &[ListRow] {
        &self.visible_rows
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn scroll_offset(&self) -> usize {
        self.scroll_offset
    }

    pub fn set_scroll_offset(&mut self, offset: usize) {
        self.scroll_offset = offset;
    }

    pub fn filter(&self) -> &str {
        &self.filter
    }

    pub fn is_filtering(&self) -> bool {
        self.filtering
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn status_message(&self) -> &str {
        &self.status
    }

    pub fn highlighted_row(&self) -> Option<&ListRow> {
        self.visible_rows.get(self.cursor)
    }

    pub fn highlighted_entry(&self) -> Option<&FsEntry> {
        match self.highlighted_row() {
            Some(ListRow::Entry(entry)) => Some(entry),
            _ => None,
        }
    }

    pub fn set_filter(&mut self, filter: String) {
        self.filter = filter;
        self.rebuild_rows();
        self.cursor = 0;
    }

    pub fn clear_selection(&mut self) {
        self.selected.clear();
        self.status = "Selection cleared".into();
    }

    pub fn refresh(&mut self) {
        self.reload_disks(false);
    }

    pub fn navigate_into(&mut self, dir_name: &str) {
        let target = join_rel_path(&self.current_path, dir_name);
        if self.try_load_dir(&target) {
            self.current_path = target;
            self.filter.clear();
            self.filtering = false;
            self.rebuild_rows();
            self.status = format!("Opened /{}", self.current_path);
        }
    }

    pub fn navigate_up(&mut self) {
        if let Some(parent) = parent_rel_path(&self.current_path) {
            let old_name = self
                .current_path
                .rsplit('/')
                .next()
                .unwrap_or("")
                .to_owned();
            if self.try_load_dir(&parent) {
                self.current_path = parent;
                self.filter.clear();
                self.filtering = false;
                self.rebuild_rows();
                if let Some(pos) = self.visible_rows.iter().position(|row| match row {
                    ListRow::Entry(e) => e.is_dir() && e.name == old_name,
                    _ => false,
                }) {
                    self.cursor = pos;
                }
                self.status = if self.current_path.is_empty() {
                    "Back at disc root".into()
                } else {
                    format!("Up to /{}", self.current_path)
                };
            }
        } else {
            self.status = "Already at disc root (press d to switch disc)".into();
        }
    }

    pub fn jump_to_breadcrumb(&mut self, segment_count: usize) {
        let target = if segment_count == 0 {
            String::new()
        } else {
            self.current_path
                .split('/')
                .filter(|s| !s.is_empty())
                .take(segment_count)
                .collect::<Vec<_>>()
                .join("/")
        };
        if self.try_load_dir(&target) {
            self.current_path = target;
            self.filter.clear();
            self.filtering = false;
            self.rebuild_rows();
            self.status = if self.current_path.is_empty() {
                "Jumped to disc root".into()
            } else {
                format!("Jumped to /{}", self.current_path)
            };
        }
    }

    /// Toggle selection of the highlighted item (checkbox in multi-select, radio in single-select).
    pub fn toggle_mark_current(&mut self) -> bool {
        let Some(row) = self.visible_rows.get(self.cursor).cloned() else {
            return false;
        };
        let ListRow::Entry(entry) = row else {
            self.navigate_up();
            return true;
        };
        if !self.mode.allows(entry.kind) {
            self.status = match entry.kind {
                EntryKind::Dir => "Current mode only allows files (press m to change mode)".into(),
                EntryKind::File => {
                    "Current mode only allows folders (press m to change mode)".into()
                }
            };
            return false;
        }
        let rel = join_rel_path(&self.current_path, &entry.name);
        let full = self.full_path(&rel);
        if self.mode.is_multi() {
            if self.selected.remove(&full).is_some() {
                self.status = format!("Unchecked {}", entry.name);
            } else {
                self.selected.insert(full, entry.kind);
                let n = self.selected.len();
                self.status = format!("Checked {} ({n} selected)", entry.name);
            }
        } else {
            let already = self.selected.len() == 1 && self.selected.contains_key(&full);
            self.selected.clear();
            if already {
                self.status = format!("Unselected {}", entry.name);
            } else {
                self.selected.insert(full, entry.kind);
                let kind_word = if entry.is_dir() { "folder" } else { "file" };
                self.status = format!("Selected {kind_word}: {}", entry.name);
            }
        }
        true
    }

    /// Handle a key event and report whether state changed or selection was confirmed.
    pub fn handle_key(&mut self, key: PickerKey) -> PickerAction {
        if self.disk_dropdown_open {
            return self.handle_disk_dropdown_key(key);
        }
        if self.filtering {
            return self.handle_filter_key(key);
        }
        match key {
            PickerKey::Up => {
                if self.cursor > 0 {
                    self.cursor -= 1;
                }
                PickerAction::Changed
            }
            PickerKey::Down => {
                if !self.visible_rows.is_empty() && self.cursor + 1 < self.visible_rows.len() {
                    self.cursor += 1;
                }
                PickerAction::Changed
            }
            PickerKey::PageUp => {
                self.cursor = self.cursor.saturating_sub(8);
                PickerAction::Changed
            }
            PickerKey::PageDown => {
                if !self.visible_rows.is_empty() {
                    self.cursor = (self.cursor + 8).min(self.visible_rows.len() - 1);
                }
                PickerAction::Changed
            }
            PickerKey::Home => {
                self.cursor = 0;
                PickerAction::Changed
            }
            PickerKey::End => {
                if !self.visible_rows.is_empty() {
                    self.cursor = self.visible_rows.len() - 1;
                }
                PickerAction::Changed
            }
            PickerKey::Enter => {
                let Some(row) = self.visible_rows.get(self.cursor).cloned() else {
                    return PickerAction::Ignored;
                };
                match row {
                    ListRow::ParentDir { .. } => {
                        self.navigate_up();
                        PickerAction::Changed
                    }
                    ListRow::Entry(entry) if entry.is_dir() => {
                        self.navigate_into(&entry.name);
                        PickerAction::Changed
                    }
                    ListRow::Entry(_) => {
                        self.toggle_mark_current();
                        PickerAction::Changed
                    }
                }
            }
            PickerKey::Back => {
                self.navigate_up();
                PickerAction::Changed
            }
            PickerKey::ToggleMark => {
                self.toggle_mark_current();
                PickerAction::Changed
            }
            PickerKey::ToggleDisks => {
                self.toggle_disk_dropdown();
                PickerAction::Changed
            }
            PickerKey::CycleMode => {
                self.set_mode(self.mode.next());
                PickerAction::Changed
            }
            PickerKey::ClearSelection => {
                self.clear_selection();
                PickerAction::Changed
            }
            PickerKey::Refresh => {
                self.refresh();
                PickerAction::Changed
            }
            PickerKey::StartFilter => {
                self.filtering = true;
                self.status = "Type to filter · Enter apply · Esc clear".into();
                PickerAction::Changed
            }
            PickerKey::Confirm => {
                if self.has_selection() {
                    let paths = self.selected_paths();
                    self.last_confirmed = Some(paths.clone());
                    self.status = format!("Confirmed {} item{}", paths.len(), plural(paths.len()));
                    PickerAction::Confirmed(paths)
                } else if self.toggle_mark_current() && self.has_selection() {
                    let paths = self.selected_paths();
                    self.last_confirmed = Some(paths.clone());
                    self.status = format!("Confirmed {} item{}", paths.len(), plural(paths.len()));
                    PickerAction::Confirmed(paths)
                } else {
                    self.status = "Select an allowed item first (Space)".into();
                    PickerAction::Changed
                }
            }
            PickerKey::Escape => {
                if !self.filter.is_empty() {
                    self.filter.clear();
                    self.rebuild_rows();
                    self.status = "Filter cleared".into();
                    PickerAction::Changed
                } else {
                    PickerAction::Cancelled
                }
            }
            PickerKey::FilterChar(_) | PickerKey::FilterBackspace => PickerAction::Ignored,
        }
    }

    fn handle_disk_dropdown_key(&mut self, key: PickerKey) -> PickerAction {
        match key {
            PickerKey::Up => {
                if self.disk_cursor > 0 {
                    self.disk_cursor -= 1;
                }
                PickerAction::Changed
            }
            PickerKey::Down => {
                if !self.disks.is_empty() && self.disk_cursor + 1 < self.disks.len() {
                    self.disk_cursor += 1;
                }
                PickerAction::Changed
            }
            PickerKey::Enter | PickerKey::ToggleMark => {
                let idx = self.disk_cursor;
                self.select_disk(idx);
                PickerAction::Changed
            }
            PickerKey::Escape | PickerKey::ToggleDisks | PickerKey::Back => {
                self.disk_dropdown_open = false;
                self.status = "Closed disc selector".into();
                PickerAction::Changed
            }
            _ => PickerAction::Ignored,
        }
    }

    fn handle_filter_key(&mut self, key: PickerKey) -> PickerAction {
        match key {
            PickerKey::FilterChar(ch) => {
                if self.filter.len() < 128 {
                    self.filter.push(ch);
                    self.rebuild_rows();
                    self.cursor = 0;
                }
                PickerAction::Changed
            }
            PickerKey::FilterBackspace => {
                self.filter.pop();
                self.rebuild_rows();
                self.cursor = 0;
                PickerAction::Changed
            }
            PickerKey::Enter => {
                self.filtering = false;
                self.status = if self.filter.is_empty() {
                    "Filter empty".into()
                } else {
                    format!("Filtered by \"{}\"", self.filter)
                };
                PickerAction::Changed
            }
            PickerKey::Escape => {
                self.filtering = false;
                self.filter.clear();
                self.rebuild_rows();
                self.status = "Filter cleared".into();
                PickerAction::Changed
            }
            _ => PickerAction::Ignored,
        }
    }

    fn reload_disks(&mut self, initial: bool) {
        match self.fs.list_disks() {
            Ok(disks) => {
                self.disks = disks;
                if initial {
                    if let Some(pos) = self.disks.iter().position(|d| d.primary) {
                        self.disk_index = pos;
                    } else {
                        self.disk_index = 0;
                    }
                } else if self.disk_index >= self.disks.len() {
                    self.disk_index = 0;
                }
                self.disk_cursor = self.disk_index;
                let preferred = self.current_path.clone();
                if self.disks.is_empty() {
                    self.entries.clear();
                    self.rebuild_rows();
                    self.error = Some("No TrueOSFS discs available".into());
                    self.status = "No discs found".into();
                } else if self.try_load_dir(&preferred) {
                    self.status = format!("Ready on {}", self.full_path(&self.current_path));
                } else if !preferred.is_empty() && self.try_load_dir("") {
                    self.current_path.clear();
                    self.status = format!(
                        "Path '{}' missing; opened disc root",
                        preferred
                    );
                }
            }
            Err(err) => {
                self.error = Some(err.clone());
                self.status = format!("Disc scan error: {err}");
            }
        }
    }

    fn try_load_dir(&mut self, rel_path: &str) -> bool {
        let Some(disk) = self.disks.get(self.disk_index).cloned() else {
            return false;
        };
        let norm = normalize_rel_path(rel_path);
        match self.fs.list_dir(&disk, &norm) {
            Ok(mut entries) => {
                sort_entries(&mut entries);
                self.entries = entries;
                self.error = None;
                self.cursor = 0;
                self.scroll_offset = 0;
                self.rebuild_rows();
                true
            }
            Err(err) => {
                self.error = Some(err);
                false
            }
        }
    }

    fn rebuild_rows(&mut self) {
        let mut rows = Vec::with_capacity(self.entries.len() + 1);
        if let Some(parent) = parent_rel_path(&self.current_path) {
            rows.push(ListRow::ParentDir { target: parent });
        }
        let needle = self.filter.to_ascii_lowercase();
        for entry in &self.entries {
            if !needle.is_empty() && !entry.name.to_ascii_lowercase().contains(&needle) {
                continue;
            }
            rows.push(ListRow::Entry(entry.clone()));
        }
        self.visible_rows = rows;
        if self.cursor >= self.visible_rows.len() {
            self.cursor = self.visible_rows.len().saturating_sub(1);
        }
    }
}
