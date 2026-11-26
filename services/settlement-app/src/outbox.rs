//! The outbox: where finished transaction files go, one folder per rail
//! (`$OUTBOX_DIR/ach/…`). In Kubernetes and Compose it's a volume only this app mounts.
//!
//! These files hold the decrypted numbers, so they're written owner-only (0600 on
//! Unix) and atomically: to a hidden temporary name first, then renamed, so a reader
//! never sees half a file.

use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

use common::instructions::Rail;
use sha2::{Digest, Sha256};

use crate::files::File;

pub struct Outbox {
    root: PathBuf,
}

impl Outbox {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Write `file` into the rail's folder. Returns its SHA-256 (lowercase hex).
    pub fn write(&self, rail: Rail, file: &File) -> std::io::Result<String> {
        let dir = self.root.join(rail.as_str());
        fs::create_dir_all(&dir)?;
        let target = dir.join(&file.name);
        if target.exists() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                format!("{} already exists", file.name),
            ));
        }
        let temp = dir.join(format!(".{}.tmp", file.name));
        {
            let mut options = fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut f = options.open(&temp)?;
            let written = f
                .write_all(file.contents.as_bytes())
                .and_then(|_| f.sync_all());
            if let Err(e) = written {
                let _ = fs::remove_file(&temp);
                return Err(e);
            }
        }
        fs::rename(&temp, &target)?;
        Ok(sha256_hex(file.contents.as_bytes()))
    }
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use zeroize::Zeroizing;

    use super::*;

    #[test]
    fn writes_once_with_its_hash() {
        let dir = std::env::temp_dir().join(format!("outbox-test-{}", std::process::id()));
        let outbox = Outbox::new(&dir);
        let file = File {
            name: "ach-000001-test.ach".into(),
            contents: Zeroizing::new("hello\n".into()),
        };
        let hash = outbox.write(Rail::Ach, &file).unwrap();
        assert_eq!(hash, sha256_hex(b"hello\n"));
        assert_eq!(
            fs::read_to_string(dir.join("ach").join(&file.name)).unwrap(),
            "hello\n"
        );
        assert!(outbox.write(Rail::Ach, &file).is_err(), "never overwrites");
        let leftovers = fs::read_dir(dir.join("ach")).unwrap().count();
        assert_eq!(leftovers, 1, "no temporary file left behind");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn known_hash() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
