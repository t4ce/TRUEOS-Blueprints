use std::io;
use std::path::{Path, PathBuf};

use n64_headless_core::EepromStorage;
use sha2::{Digest, Sha256};

pub struct EepromFile {
    directory: PathBuf,
}

impl EepromFile {
    pub fn new(app_root: &str, rom: &[u8]) -> Self {
        Self {
            directory: Path::new(app_root)
                .join("saves")
                .join(format!("{:x}", Sha256::digest(rom))),
        }
    }

    fn path(&self) -> PathBuf {
        self.directory.join("cartridge.eep")
    }
}

impl EepromStorage for EepromFile {
    fn load(&mut self) -> io::Result<Option<Vec<u8>>> {
        #[cfg(target_os = "trueos")]
        {
            use trueos::async_fs;
            let directory = self.directory.to_str().ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "invalid save directory")
            })?;
            async_fs::block_on(async_fs::create_dir_all(directory.as_bytes()))
                .map_err(|code| io::Error::other(format!("create {directory}: TRUEOSFS {code}")))?;
            let path = self.path();
            let path = path.to_str().ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "invalid EEPROM path")
            })?;
            match async_fs::block_on(async_fs::read_file(path.as_bytes())) {
                Ok(bytes) => Ok(Some(bytes)),
                Err(async_fs::ERR_NOT_FOUND) => Ok(None),
                Err(code) => Err(io::Error::other(format!("read {path}: TRUEOSFS {code}"))),
            }
        }
        #[cfg(not(target_os = "trueos"))]
        {
            std::fs::create_dir_all(&self.directory)?;
            match std::fs::read(self.path()) {
                Ok(bytes) => Ok(Some(bytes)),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(error) => Err(error),
            }
        }
    }

    fn save(&mut self, bytes: &[u8]) -> io::Result<()> {
        #[cfg(target_os = "trueos")]
        {
            use trueos::async_fs;
            let path = self.path();
            let path = path.to_str().ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "invalid EEPROM path")
            })?;
            async_fs::block_on(async_fs::write_file(path.as_bytes(), bytes))
                .map_err(|code| io::Error::other(format!("write {path}: TRUEOSFS {code}")))
        }
        #[cfg(not(target_os = "trueos"))]
        {
            std::fs::write(self.path(), bytes)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(0);

    #[test]
    fn saves_are_persistent_and_isolated_by_rom() {
        let root = std::env::temp_dir().join(format!(
            "trueos-n64-save-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&root).unwrap();
        let root_str = root.to_str().unwrap();
        let mut first = EepromFile::new(root_str, b"rom one");
        let mut other = EepromFile::new(root_str, b"rom two");
        assert!(first.load().unwrap().is_none());
        first.save(&[1, 2, 3]).unwrap();
        assert_eq!(
            EepromFile::new(root_str, b"rom one").load().unwrap(),
            Some(vec![1, 2, 3])
        );
        assert!(other.load().unwrap().is_none());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn inaccessible_directory_is_an_error() {
        let root = std::env::temp_dir().join(format!(
            "trueos-n64-save-test-file-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&root)
            .unwrap();
        assert!(
            EepromFile::new(root.to_str().unwrap(), b"rom")
                .load()
                .is_err()
        );
        std::fs::remove_file(root).unwrap();
    }
}
