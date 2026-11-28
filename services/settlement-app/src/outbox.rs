//! The outbox: where finished transaction files go, one folder per rail
//! (`$OUTBOX_DIR/ach/…`). In Kubernetes and Compose it's a volume only this app mounts.
//!
//! These files hold the decrypted numbers, so they're written owner-only (0600 on
//! Unix, in 0700 folders) and atomically: to a hidden temporary name first, then
//! renamed, so a reader never sees half a file. They're kept only as long as the banks
//! might need them resent (`OUTBOX_KEEP_DAYS`, 14 by default): [`Outbox::tidy`] deletes
//! older ones, and puts owner-only permissions back on the rest in case something (such
//! as a Kubernetes `fsGroup`) loosened them.

use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use common::instructions::Rail;
use sha2::{Digest, Sha256};

use crate::files::File;

/// How long a written file is kept, unless `OUTBOX_KEEP_DAYS` says otherwise.
pub const DEFAULT_KEEP_DAYS: u64 = 14;

#[derive(Clone)]
pub struct Outbox {
    root: PathBuf,
    keep: Duration,
}

impl Outbox {
    pub fn new(root: impl Into<PathBuf>, keep_days: u64) -> Self {
        Self {
            root: root.into(),
            keep: Duration::from_secs(keep_days * 24 * 60 * 60),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Create the outbox folder if it's missing, owner-only.
    pub fn prepare(&self) -> io::Result<()> {
        fs::create_dir_all(&self.root)?;
        owner_only(&self.root, true)
    }

    /// Delete the files last changed more than the keep period before `now` (stale
    /// temporary files included), and make everything left owner-only again. Returns
    /// the deleted files as `<rail>/<name>`.
    pub fn tidy(&self, now: SystemTime) -> io::Result<Vec<String>> {
        let mut removed = Vec::new();
        for rail in fs::read_dir(&self.root)? {
            let rail = rail?;
            // DirEntry::file_type doesn't follow symlinks: only real folders and files.
            if !rail.file_type()?.is_dir() {
                continue;
            }
            owner_only(&rail.path(), true)?;
            for entry in fs::read_dir(rail.path())? {
                let entry = entry?;
                if !entry.file_type()?.is_file() {
                    continue;
                }
                let path = entry.path();
                let changed = entry.metadata()?.modified()?;
                if now.duration_since(changed).unwrap_or_default() > self.keep {
                    fs::remove_file(&path)?;
                    removed.push(format!(
                        "{}/{}",
                        rail.file_name().to_string_lossy(),
                        entry.file_name().to_string_lossy()
                    ));
                } else {
                    owner_only(&path, false)?;
                }
            }
        }
        removed.sort();
        Ok(removed)
    }

    /// The file written for `batch_id`, if it's here: its name and SHA-256. Hidden
    /// temporary files don't count (they never finished).
    pub fn find(&self, rail: Rail, batch_id: i64) -> io::Result<Option<(String, String)>> {
        let dir = self.root.join(rail.as_str());
        let entries = match fs::read_dir(&dir) {
            Ok(e) => e,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let prefix = format!("{rail}-{batch_id:06}-");
        let mut found = None;
        for entry in entries {
            let name = entry?.file_name().to_string_lossy().into_owned();
            if !name.starts_with(&prefix) {
                continue;
            }
            if found.is_some() {
                return Err(io::Error::other(format!(
                    "more than one file for batch {batch_id}"
                )));
            }
            found = Some(name);
        }
        let Some(name) = found else {
            return Ok(None);
        };
        // The file holds full account numbers: wipe the copy read to hash it.
        let bytes = zeroize::Zeroizing::new(fs::read(dir.join(&name))?);
        Ok(Some((name, sha256_hex(&bytes))))
    }

    /// Take a file back out (one that was never sent after all).
    pub fn remove(&self, rail: Rail, name: &str) -> std::io::Result<()> {
        fs::remove_file(self.root.join(rail.as_str()).join(name))
    }

    /// Write `file` into the rail's folder. Returns its SHA-256 (lowercase hex).
    pub fn write(&self, rail: Rail, file: &File) -> std::io::Result<String> {
        let dir = self.root.join(rail.as_str());
        fs::create_dir_all(&dir)?;
        owner_only(&dir, true)?;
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

/// 0700 for a folder, 0600 for a file (Unix only; elsewhere a no-op).
fn owner_only(path: &Path, folder: bool) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if folder { 0o700 } else { 0o600 };
        fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    }
    #[cfg(not(unix))]
    let _ = (path, folder);
    Ok(())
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
    fn finds_a_batch_s_file_but_not_a_half_written_one() {
        let dir = std::env::temp_dir().join(format!("outbox-find-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let outbox = Outbox::new(&dir, 14);
        assert_eq!(outbox.find(Rail::Sepa, 7).unwrap(), None, "no folder yet");
        let f = File {
            name: "sepa-000007-20261128T101500.xml".into(),
            contents: zeroize::Zeroizing::new("<Document/>".into()),
        };
        let sha = outbox.write(Rail::Sepa, &f).unwrap();
        fs::write(dir.join("sepa/.sepa-000008-x.xml.tmp"), "half").unwrap();
        fs::write(dir.join("sepa/sepa-000070-x.xml"), "another batch").unwrap();
        assert_eq!(
            outbox.find(Rail::Sepa, 7).unwrap(),
            Some((f.name.clone(), sha))
        );
        assert_eq!(
            outbox.find(Rail::Sepa, 8).unwrap(),
            None,
            "only a temporary file"
        );
        assert_eq!(outbox.find(Rail::Ach, 7).unwrap(), None, "another rail");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn writes_once_with_its_hash() {
        let dir = std::env::temp_dir().join(format!("outbox-test-{}", std::process::id()));
        let outbox = Outbox::new(&dir, DEFAULT_KEEP_DAYS);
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
    fn tidy_deletes_old_files_and_tightens_the_rest() {
        let dir = std::env::temp_dir().join(format!("outbox-tidy-{}", std::process::id()));
        let outbox = Outbox::new(&dir, 14);
        outbox.prepare().unwrap();
        let ach = dir.join("ach");
        fs::create_dir_all(&ach).unwrap();
        let now = SystemTime::now();
        let day = Duration::from_secs(24 * 60 * 60);
        for (name, age) in [
            ("old.ach", 15 * day),
            (".old.ach.tmp", 20 * day),
            ("recent.ach", 13 * day),
            ("new.ach", Duration::ZERO),
        ] {
            let path = ach.join(name);
            fs::write(&path, "x").unwrap();
            let f = fs::File::options().write(true).open(&path).unwrap();
            f.set_modified(now - age).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&path, fs::Permissions::from_mode(0o660)).unwrap();
            }
        }
        fs::write(dir.join("not-a-rail"), "x").unwrap();

        let removed = outbox.tidy(now).unwrap();
        assert_eq!(removed, ["ach/.old.ach.tmp", "ach/old.ach"]);
        let mut left: Vec<_> = fs::read_dir(&ach)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(left, ["new.ach", "recent.ach"]);
        assert!(
            dir.join("not-a-rail").exists(),
            "only rail folders are swept"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o7777;
            assert_eq!(mode(&dir), 0o700);
            assert_eq!(mode(&ach), 0o700);
            assert_eq!(mode(&ach.join("new.ach")), 0o600);
            assert_eq!(mode(&ach.join("recent.ach")), 0o600);
        }
        assert!(outbox.tidy(now).unwrap().is_empty(), "nothing more to do");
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
