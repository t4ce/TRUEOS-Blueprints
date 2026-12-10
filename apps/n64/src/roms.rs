use std::io;

use trueos::async_fs::{self, NodeKind};

pub const MAX_ROMS: usize = 9;
const MAX_DIRECTORIES: usize = 1024;
const MAX_ROM_BYTES: u64 = 256 * 1024 * 1024;

#[derive(Debug)]
pub struct Catalog {
    pub paths: Vec<String>,
    pub truncated: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    List,
    Select(usize),
    Lines,
    Triangles,
    Textured,
    Help,
    Empty,
    Invalid,
}

pub fn parse_command(line: &str) -> Command {
    match line.trim() {
        "" => Command::Empty,
        "list" => Command::List,
        "lines" => Command::Lines,
        "tris" => Command::Triangles,
        "tex" => Command::Textured,
        "help" | "?" => Command::Help,
        number if number.len() == 1 && (b'1'..=b'9').contains(&number.as_bytes()[0]) => {
            Command::Select(usize::from(number.as_bytes()[0] - b'1'))
        }
        _ => Command::Invalid,
    }
}

pub struct LineInput {
    bytes: Vec<u8>,
    overflow: bool,
}

impl LineInput {
    pub fn new() -> Self {
        Self {
            bytes: Vec::new(),
            overflow: false,
        }
    }

    pub fn push(&mut self, byte: u8) -> Option<io::Result<String>> {
        match byte {
            b'\r' | b'\n' => {
                let bytes = std::mem::take(&mut self.bytes);
                let overflow = std::mem::replace(&mut self.overflow, false);
                Some(if overflow {
                    Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "command too long",
                    ))
                } else {
                    String::from_utf8(bytes)
                        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))
                })
            }
            3 => {
                self.bytes.clear();
                self.overflow = false;
                None
            }
            8 | 127 => {
                self.bytes.pop();
                None
            }
            0x20..=0xff => {
                if self.bytes.len() < 512 && !self.overflow {
                    self.bytes.push(byte);
                } else {
                    self.overflow = true;
                }
                None
            }
            _ => None,
        }
    }
}

fn visible_component(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && !name.contains(['/', '\\', ':'])
        && !name.chars().any(char::is_control)
}

fn z64_name(name: &str) -> bool {
    visible_component(name)
        && name
            .rsplit_once('.')
            .is_some_and(|(stem, ext)| !stem.is_empty() && ext.eq_ignore_ascii_case("z64"))
}

pub fn discover(root: &str) -> io::Result<Catalog> {
    discover_with(root, |directory| {
        async_fs::block_on(async_fs::list_dir(directory.as_bytes()))
            .map_err(|code| io::Error::other(format!("list {directory}: TRUEOSFS {code}")))
    })
}

fn discover_with(
    root: &str,
    mut list: impl FnMut(&str) -> io::Result<async_fs::DirListing>,
) -> io::Result<Catalog> {
    let mut directories = vec![String::new()];
    let mut paths = Vec::new();
    let mut visited = 0;
    let mut truncated = false;
    while let Some(relative) = directories.pop() {
        visited += 1;
        if visited > MAX_DIRECTORIES {
            return Err(io::Error::other(
                "ROM directory search exceeds 1024 directories",
            ));
        }
        let directory = if relative.is_empty() {
            root.to_owned()
        } else {
            format!("{}/{relative}", root.trim_end_matches('/'))
        };
        let listing = list(&directory)?;
        if listing.truncated {
            return Err(io::Error::other(format!(
                "directory listing truncated: {directory}"
            )));
        }
        for entry in listing.entries {
            if !visible_component(&entry.name) {
                continue;
            }
            let path = if relative.is_empty() {
                entry.name.clone()
            } else {
                format!("{relative}/{}", entry.name)
            };
            match entry.kind {
                NodeKind::Directory => directories.push(path),
                NodeKind::File if z64_name(&entry.name) => {
                    paths.push(path);
                    paths.sort_unstable();
                    if paths.len() > MAX_ROMS {
                        paths.pop();
                        truncated = true;
                    }
                }
                NodeKind::File => {}
            }
        }
    }
    Ok(Catalog { paths, truncated })
}

pub fn read(root: &str, relative: &str) -> io::Result<Vec<u8>> {
    if relative.split('/').any(|part| !visible_component(part))
        || !relative.rsplit('/').next().is_some_and(z64_name)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid ROM path",
        ));
    }
    let path = format!("{}/{relative}", root.trim_end_matches('/'));
    let metadata = async_fs::block_on(async_fs::metadata(path.as_bytes()))
        .map_err(|code| io::Error::other(format!("stat {path}: TRUEOSFS {code}")))?;
    if metadata.kind != NodeKind::File || !(0x1000..=MAX_ROM_BYTES).contains(&metadata.len) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid ROM file size or type",
        ));
    }
    let bytes = async_fs::block_on(async_fs::read_file(path.as_bytes()))
        .map_err(|code| io::Error::other(format!("read {path}: TRUEOSFS {code}")))?;
    if bytes.len() as u64 != metadata.len || !bytes.starts_with(&[0x80, 0x37, 0x12, 0x40]) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid or changed big-endian z64 ROM",
        ));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_reject_hidden_and_path_components() {
        assert!(z64_name("Super Mario 64 (USA).z64"));
        assert!(z64_name("home.Z64"));
        for name in [
            ".hidden.z64",
            ".z64",
            "../x.z64",
            "x/y.z64",
            "x\\y.z64",
            "x.z64\n",
            "x.bin",
        ] {
            assert!(!z64_name(name), "{name:?}");
        }
    }

    #[test]
    fn commands_are_bounded_and_only_accept_one_digit() {
        assert_eq!(parse_command("list"), Command::List);
        assert_eq!(parse_command("tris"), Command::Triangles);
        assert_eq!(parse_command("tex"), Command::Textured);
        assert_eq!(parse_command(" lines "), Command::Lines);
        assert_eq!(parse_command(" 9 "), Command::Select(8));
        assert_eq!(parse_command("1"), Command::Select(0));
        for line in ["0", "10", "list x", "load x.z64", "01"] {
            assert_eq!(parse_command(line), Command::Invalid);
        }
        let mut input = LineInput::new();
        for byte in b"lisx\x08t" {
            assert!(input.push(*byte).is_none());
        }
        assert_eq!(input.push(b'\r').unwrap().unwrap(), "list");
        assert_eq!(input.push(b'\n').unwrap().unwrap(), "");
        for _ in 0..513 {
            input.push(b'x');
        }
        assert!(input.push(b'\n').unwrap().is_err());
        assert!(input.push(b'1').is_none());
        assert_eq!(input.push(b'\n').unwrap().unwrap(), "1");
    }

    #[test]
    fn catalog_is_sorted_capped_and_visits_visible_subdirectories() {
        let catalog = discover_with("apps/n64", |path| {
            let entries = if path == "apps/n64" {
                let mut entries: Vec<_> = (0..10)
                    .rev()
                    .map(|n| async_fs::DirEntry {
                        name: format!("game{n}.z64"),
                        kind: NodeKind::File,
                    })
                    .collect();
                entries.extend([
                    async_fs::DirEntry {
                        name: "folder".into(),
                        kind: NodeKind::Directory,
                    },
                    async_fs::DirEntry {
                        name: ".private".into(),
                        kind: NodeKind::Directory,
                    },
                ]);
                entries
            } else {
                assert_eq!(path, "apps/n64/folder");
                vec![async_fs::DirEntry {
                    name: "nested.Z64".into(),
                    kind: NodeKind::File,
                }]
            };
            Ok(async_fs::DirListing {
                entries,
                truncated: false,
            })
        })
        .unwrap();
        assert_eq!(catalog.paths.len(), 9);
        assert_eq!(catalog.paths[0], "folder/nested.Z64");
        assert_eq!(catalog.paths[8], "game7.z64");
        assert!(catalog.truncated);
    }

    #[test]
    fn truncated_or_failed_directory_listing_is_reported() {
        assert!(
            discover_with("apps/n64", |_| Ok(async_fs::DirListing {
                entries: vec![],
                truncated: true,
            }))
            .is_err()
        );
        assert!(discover_with("apps/n64", |_| Err(io::Error::other("denied"))).is_err());
    }
}
