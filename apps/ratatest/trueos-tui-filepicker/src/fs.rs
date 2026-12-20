use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Default starting path inside a TrueOSFS disc.
pub const DEFAULT_PATH: &str = "apps/common";

/// A discovered disc / partition that exposes a TrueOSFS root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiskInfo {
    /// Selector accepted by TrueOSFS (for example `"trueosfs:disc0"`).
    pub id: String,
    /// Human-readable disc/volume label (for example `"SYSTEM"` or `"DATA"`).
    pub label: String,
    /// Whether this is the primary TrueOSFS root volume.
    pub primary: bool,
    /// Whether the partition is mounted read-only.
    pub read_only: bool,
}

impl DiskInfo {
    pub fn display_title(&self) -> String {
        let mut s = String::new();
        if self.primary {
            s.push_str("★ ");
        }
        s.push_str(&self.label);
        if self.read_only {
            s.push_str(" [RO]");
        }
        s
    }

    pub fn display_detail(&self) -> String {
        let mut s = self.display_title();
        s.push_str("  (");
        s.push_str(&self.id);
        s.push(')');
        s
    }
}

/// Kind of filesystem node.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum EntryKind {
    Dir,
    File,
}

/// One immediate child entry in a directory listing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FsEntry {
    pub name: String,
    pub kind: EntryKind,
    pub size: Option<u64>,
    pub content_type: Option<String>,
}

impl FsEntry {
    pub fn dir(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            kind: EntryKind::Dir,
            size: None,
            content_type: None,
        }
    }

    pub fn file(name: impl Into<String>, size: u64) -> Self {
        let name = name.into();
        let content_type = guess_type(&name).map(str::to_owned);
        Self {
            name,
            kind: EntryKind::File,
            size: Some(size),
            content_type,
        }
    }

    pub fn file_typed(name: impl Into<String>, size: u64, content_type: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            kind: EntryKind::File,
            size: Some(size),
            content_type: Some(content_type.into()),
        }
    }

    pub fn is_dir(&self) -> bool {
        self.kind == EntryKind::Dir
    }

    pub fn is_file(&self) -> bool {
        self.kind == EntryKind::File
    }
}

/// Abstraction over a disc/volume filesystem backend.
///
/// The widget crate stays free of OS/kernel dependencies; TrueOS Blueprints
/// plug in `trueos::async_fs` via this trait, while host tests and previews
/// can use `StdFs` or `MockFs`.
pub trait FileSystem {
    fn list_disks(&self) -> Result<Vec<DiskInfo>, String>;
    fn list_dir(&self, disk: &DiskInfo, path: &str) -> Result<Vec<FsEntry>, String>;
}

/// Normalize a relative TrueOSFS path (forward slashes, no leading/trailing `/`,
/// no `.` or empty segments).
pub fn normalize_rel_path(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    let normalized = path.replace('\\', "/");
    for part in normalized.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            seg => parts.push(seg),
        }
    }
    parts.join("/")
}

/// Return the parent relative path, or `None` if already at root (`""`).
pub fn parent_rel_path(path: &str) -> Option<String> {
    let norm = normalize_rel_path(path);
    if norm.is_empty() {
        return None;
    }
    match norm.rsplit_once('/') {
        Some((parent, _)) => Some(parent.to_owned()),
        None => Some(String::new()),
    }
}

/// Join a relative directory path with a child segment.
pub fn join_rel_path(base: &str, child: &str) -> String {
    let b = normalize_rel_path(base);
    let c = normalize_rel_path(child);
    if b.is_empty() {
        c
    } else if c.is_empty() {
        b
    } else {
        format!("{b}/{c}")
    }
}

/// Format a byte count into a compact human-readable tag.
pub fn format_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes}B")
    } else if bytes < 1024 * 1024 {
        let kb = bytes as f64 / 1024.0;
        if kb < 10.0 {
            format!("{kb:.1}K")
        } else {
            format!("{kb:.0}K")
        }
    } else if bytes < 1024 * 1024 * 1024 {
        let mb = bytes as f64 / (1024.0 * 1024.0);
        if mb < 10.0 {
            format!("{mb:.1}M")
        } else {
            format!("{mb:.0}M")
        }
    } else {
        let gb = bytes as f64 / (1024.0 * 1024.0 * 1024.0);
        format!("{gb:.1}G")
    }
}

fn guess_type(name: &str) -> Option<&'static str> {
    let (_, ext) = name.rsplit_once('.')?;
    match ext.to_ascii_lowercase().as_str() {
        "rs" => Some("rust"),
        "toml" => Some("toml"),
        "json" => Some("json"),
        "md" => Some("markdown"),
        "txt" | "log" => Some("text"),
        "png" | "jpg" | "jpeg" | "webp" => Some("image"),
        "wav" | "ogg" | "mp3" | "flac" => Some("audio"),
        "bp" => Some("blueprint"),
        "bin" | "wasm" => Some("binary"),
        _ => None,
    }
}

/// Host filesystem adapter backed by `std::fs`.
#[derive(Clone, Debug)]
pub struct StdFs {
    roots: Vec<(DiskInfo, PathBuf)>,
}

impl StdFs {
    /// Mount a single host directory as a virtual TrueOSFS disc.
    pub fn single_root(id: impl Into<String>, label: impl Into<String>, root: impl Into<PathBuf>) -> Self {
        Self {
            roots: vec![(
                DiskInfo {
                    id: id.into(),
                    label: label.into(),
                    primary: true,
                    read_only: false,
                },
                root.into(),
            )],
        }
    }

    /// Mount multiple host directories as discs.
    pub fn with_roots(roots: Vec<(DiskInfo, PathBuf)>) -> Self {
        Self { roots }
    }

    /// Convenience constructor rooted at the current working directory.
    pub fn current_dir() -> Self {
        let root = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        Self::single_root("trueosfs:disc0", "HOST", root)
    }

    fn resolve(&self, disk: &DiskInfo, path: &str) -> Option<PathBuf> {
        let (_, base) = self.roots.iter().find(|(d, _)| d.id == disk.id)?;
        let norm = normalize_rel_path(path);
        if norm.is_empty() {
            Some(base.clone())
        } else {
            let mut full = base.clone();
            for seg in norm.split('/') {
                full.push(seg);
            }
            Some(full)
        }
    }
}

impl FileSystem for StdFs {
    fn list_disks(&self) -> Result<Vec<DiskInfo>, String> {
        Ok(self.roots.iter().map(|(d, _)| d.clone()).collect())
    }

    fn list_dir(&self, disk: &DiskInfo, path: &str) -> Result<Vec<FsEntry>, String> {
        let dir = self
            .resolve(disk, path)
            .ok_or_else(|| format!("unknown disc: {}", disk.id))?;
        let mut entries = Vec::new();
        let read = std::fs::read_dir(&dir)
            .map_err(|e| format!("{}: {e}", Path::new(&dir).display()))?;
        for item in read {
            let item = match item {
                Ok(it) => it,
                Err(_) => continue,
            };
            let name = item.file_name().to_string_lossy().into_owned();
            if name.is_empty() {
                continue;
            }
            let meta = item.metadata().ok();
            let is_dir = meta.as_ref().is_some_and(|m| m.is_dir());
            if is_dir {
                entries.push(FsEntry::dir(name));
            } else {
                let size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
                entries.push(FsEntry::file(name, size));
            }
        }
        sort_entries(&mut entries);
        Ok(entries)
    }
}

/// Deterministic in-memory TrueOSFS fixture for tests and demo previews.
#[derive(Clone, Debug, Default)]
pub struct MockFs {
    disks: Vec<DiskInfo>,
    dirs: BTreeMap<(String, String), Vec<FsEntry>>,
}

impl MockFs {
    pub fn new(disks: Vec<DiskInfo>) -> Self {
        Self {
            disks,
            dirs: BTreeMap::new(),
        }
    }

    pub fn add_dir_entries(
        &mut self,
        disk_id: &str,
        path: &str,
        mut entries: Vec<FsEntry>,
    ) -> &mut Self {
        sort_entries(&mut entries);
        self.dirs
            .insert((disk_id.to_owned(), normalize_rel_path(path)), entries);
        self
    }

    /// Rich sample TrueOSFS layout with multiple discs and `apps/common`.
    pub fn sample_trueos() -> Self {
        let mut fs = Self::new(vec![
            DiskInfo {
                id: "trueosfs:disc0".into(),
                label: "SYSTEM".into(),
                primary: true,
                read_only: false,
            },
            DiskInfo {
                id: "trueosfs:disc1".into(),
                label: "SCRATCH".into(),
                primary: false,
                read_only: false,
            },
            DiskInfo {
                id: "trueosfs:disc2".into(),
                label: "ARCHIVE".into(),
                primary: false,
                read_only: true,
            },
        ]);

        fs.add_dir_entries(
            "trueosfs:disc0",
            "",
            vec![
                FsEntry::dir("apps"),
                FsEntry::dir("logs"),
                FsEntry::file("startup.json", 1_291),
                FsEntry::file("readme.md", 32_768),
            ],
        );
        fs.add_dir_entries(
            "trueosfs:disc0",
            "apps",
            vec![
                FsEntry::dir("common"),
                FsEntry::dir("ratatest"),
                FsEntry::dir("flux"),
                FsEntry::dir("lico"),
                FsEntry::file("index.json", 4_096),
            ],
        );
        fs.add_dir_entries(
            "trueosfs:disc0",
            "apps/common",
            vec![
                FsEntry::dir("assets"),
                FsEntry::dir("flux"),
                FsEntry::dir("notes"),
                FsEntry::dir("themes"),
                FsEntry::file("config.toml", 2_384),
                FsEntry::file("bookmarks.json", 842),
                FsEntry::file("palette.json", 1_610),
                FsEntry::file("demo.txt", 512),
                FsEntry::file("snapshot.png", 184_320),
                FsEntry::file("chime.wav", 48_128),
                FsEntry::file("widgets.bp", 94_208),
            ],
        );
        fs.add_dir_entries(
            "trueosfs:disc0",
            "apps/common/assets",
            vec![
                FsEntry::file("logo.png", 64_512),
                FsEntry::file("splash.webp", 128_000),
                FsEntry::file("ui.toml", 3_120),
            ],
        );
        fs.add_dir_entries(
            "trueosfs:disc0",
            "apps/common/flux",
            vec![
                FsEntry::file("render_01.png", 1_420_000),
                FsEntry::file("render_02.png", 980_400),
                FsEntry::file("prompt.txt", 284),
            ],
        );
        fs.add_dir_entries(
            "trueosfs:disc0",
            "apps/common/notes",
            vec![
                FsEntry::file("tui-wishlist.md", 1_940),
                FsEntry::file("keybinds.md", 890),
            ],
        );
        fs.add_dir_entries(
            "trueosfs:disc0",
            "apps/common/themes",
            vec![
                FsEntry::file("neon.toml", 740),
                FsEntry::file("cobalt.toml", 712),
                FsEntry::file("amber.toml", 698),
            ],
        );
        fs.add_dir_entries(
            "trueosfs:disc0",
            "apps/ratatest",
            vec![
                FsEntry::file("Cargo.toml", 944),
                FsEntry::file("README.md", 10_604),
            ],
        );
        fs.add_dir_entries(
            "trueosfs:disc0",
            "logs",
            vec![
                FsEntry::file("boot.log", 12_400),
                FsEntry::file("shell.log", 4_820),
            ],
        );

        fs.add_dir_entries(
            "trueosfs:disc1",
            "",
            vec![
                FsEntry::dir("apps"),
                FsEntry::dir("tmp"),
                FsEntry::file("notes.txt", 340),
            ],
        );
        fs.add_dir_entries("trueosfs:disc1", "apps", vec![FsEntry::dir("common")]);
        fs.add_dir_entries(
            "trueosfs:disc1",
            "apps/common",
            vec![
                FsEntry::dir("exports"),
                FsEntry::file("draft.md", 1_520),
                FsEntry::file("capture.bin", 2_097_152),
            ],
        );
        fs.add_dir_entries(
            "trueosfs:disc1",
            "apps/common/exports",
            vec![FsEntry::file("bundle.bp", 512_000)],
        );
        fs.add_dir_entries(
            "trueosfs:disc1",
            "tmp",
            vec![FsEntry::file("scratch.log", 78)],
        );

        fs.add_dir_entries(
            "trueosfs:disc2",
            "",
            vec![
                FsEntry::dir("backups"),
                FsEntry::dir("releases"),
                FsEntry::file("manifest.json", 2_048),
            ],
        );
        fs.add_dir_entries(
            "trueosfs:disc2",
            "backups",
            vec![
                FsEntry::file("common-2026-11.bp", 8_388_608),
                FsEntry::file("common-2026-12.bp", 12_582_912),
            ],
        );
        fs.add_dir_entries(
            "trueosfs:disc2",
            "releases",
            vec![FsEntry::file("ratatest-0.1.0.bp", 4_194_304)],
        );

        fs
    }
}

impl FileSystem for MockFs {
    fn list_disks(&self) -> Result<Vec<DiskInfo>, String> {
        Ok(self.disks.clone())
    }

    fn list_dir(&self, disk: &DiskInfo, path: &str) -> Result<Vec<FsEntry>, String> {
        let key = (disk.id.clone(), normalize_rel_path(path));
        self.dirs
            .get(&key)
            .cloned()
            .ok_or_else(|| format!("path not found: {}/{}", disk.id, key.1))
    }
}

pub fn sort_entries(entries: &mut [FsEntry]) {
    entries.sort_by(|a, b| {
        a.kind
            .cmp(&b.kind)
            .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
            .then_with(|| a.name.cmp(&b.name))
    });
}
