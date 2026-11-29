//! The outbox: where finished transaction files go, one folder per rail
//! (`$OUTBOX_DIR/ach/…`). In Kubernetes and Compose it's a volume only this app mounts.
//!
//! These files hold full account numbers, so they're never on disk in plain text: each
//! is **sealed** to the Settlement app's own key (HPKE, as account numbers are, bound to
//! the file's name) and stored as `<name>.sealed`. Whoever takes an ACH or check file to
//! the bank opens it with `settlement-app open-file <path>` (it needs
//! `SEAL_PRIVATE_KEY`). They're also written owner-only (0600 on Unix, in 0700 folders)
//! and atomically: to a hidden temporary name first, then renamed, so a reader never
//! sees half a file.
//!
//! A file abroad (Bacs, SEPA, wire) is taken out as soon as the correspondent has it
//! and the Broker knows: only its SHA-256 is kept, with its batch. The rest are kept as
//! long as the banks might need them resent (`OUTBOX_KEEP_DAYS`, 14 by default):
//! [`Outbox::tidy`] deletes older ones, seals any file left in plain text by an older
//! version (keeping its age), and puts owner-only permissions back in case something
//! (such as a Kubernetes `fsGroup`) loosened them.

use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime},
};

use common::instructions::Rail;
use sealing::OpeningKey;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::files::File;

/// What a sealed file's name ends in.
pub const SEALED: &str = ".sealed";

/// What the outbox did when tidied: files deleted, files sealed, and files sealed again
/// with the current key (they had a retired one), as `<rail>/<name>`.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Tidied {
    pub removed: Vec<String>,
    pub sealed: Vec<String>,
    pub resealed: Vec<String>,
}

/// How long a written file is kept, unless `OUTBOX_KEEP_DAYS` says otherwise.
pub const DEFAULT_KEEP_DAYS: u64 = 14;

/// The file in the outbox folder holding its id ([`Outbox::id`]).
const ID_FILE: &str = "outbox-id";

fn random_u64() -> io::Result<u64> {
    getrandom::u64().map_err(|e| io::Error::other(format!("no random numbers: {e}")))
}

#[derive(Clone)]
pub struct Outbox {
    root: PathBuf,
    keep: Duration,
    /// Seals the files (its public half) and opens them again to hash them.
    key: Arc<OpeningKey>,
}

impl Outbox {
    pub fn new(root: impl Into<PathBuf>, keep_days: u64, key: OpeningKey) -> Self {
        Self {
            root: root.into(),
            keep: Duration::from_secs(keep_days * 24 * 60 * 60),
            key: Arc::new(key),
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

    /// This outbox's id (`outbox-id` in its folder), made the first time: the Broker
    /// notes it on each batch claimed, so only an app with this outbox finishes those.
    /// Apps sharing the folder share it. Made with `create_new`, so two apps starting at
    /// once on a new folder agree on one.
    pub fn id(&self) -> io::Result<String> {
        let path = self.root.join(ID_FILE);
        let made = format!("O-{:016x}", random_u64()?);
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut f) => {
                use std::io::Write;
                f.write_all(made.as_bytes())?;
                f.sync_all()?;
                owner_only(&path, false)?;
                return Ok(made);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
        // Another app may be writing it right now: give it a moment.
        for _ in 0..50 {
            let id = fs::read_to_string(&path)?.trim().to_string();
            if common::settlement::is_outbox_id(&id) {
                return Ok(id);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Err(io::Error::other(format!(
            "{} isn't an outbox id: \"O-\" and 16 hex digits",
            path.display()
        )))
    }

    /// Delete the files last changed more than the keep period before `now` (stale
    /// temporary files included), and make everything left owner-only again. Returns
    /// the deleted files as `<rail>/<name>`.
    pub fn tidy(&self, now: SystemTime) -> io::Result<Tidied> {
        let mut removed = Vec::new();
        let mut sealed = Vec::new();
        let mut resealed = Vec::new();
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
                let name = entry.file_name().to_string_lossy().into_owned();
                let shown = format!("{}/{name}", rail.file_name().to_string_lossy());
                if now.duration_since(changed).unwrap_or_default() > self.keep {
                    fs::remove_file(&path)?;
                    removed.push(shown);
                } else if !name.starts_with('.') && !name.ends_with(SEALED) {
                    // Left in plain text by an older version: seal it, keeping its age.
                    self.seal_in_place(&rail.path(), &name, changed)?;
                    sealed.push(shown);
                } else if !name.starts_with('.')
                    && self.reseal_in_place(&rail.path(), &name, changed)?
                {
                    // Sealed with a retired key (a rotation): sealed again, as old as it was.
                    resealed.push(shown);
                } else {
                    owner_only(&path, false)?;
                }
            }
        }
        removed.sort();
        sealed.sort();
        resealed.sort();
        Ok(Tidied {
            removed,
            sealed,
            resealed,
        })
    }

    /// If the sealed file `dir/disk_name` was sealed with a retired key, seal it again
    /// with the current one, as old as it was. Whether it did. One that doesn't open (a
    /// key no longer held, or damaged) is left as it is, with a warning: it doesn't stop
    /// the rest being tidied, and the keep period deletes it.
    fn reseal_in_place(
        &self,
        dir: &Path,
        disk_name: &str,
        changed: SystemTime,
    ) -> io::Result<bool> {
        let Some(name) = disk_name.strip_suffix(SEALED) else {
            return Ok(false);
        };
        let bytes = fs::read(dir.join(disk_name))?;
        if self.key.is_current(&bytes) {
            return Ok(false);
        }
        let plain = match self.key.open_file(name, &bytes) {
            Ok(plain) => plain,
            Err(e) => {
                tracing::warn!(file = %disk_name, "outbox: can't open this file to seal it again: {e}");
                return Ok(false);
            }
        };
        let sealed = self.seal(name, &plain)?;
        write_atomically(dir, &dir.join(disk_name), &sealed, Some(changed))?;
        Ok(true)
    }

    /// Replace the plain file `dir/name` with `dir/name.sealed`, as old as it was.
    fn seal_in_place(&self, dir: &Path, name: &str, changed: SystemTime) -> io::Result<()> {
        let plain = Zeroizing::new(fs::read(dir.join(name))?);
        let sealed = self.seal(name, &plain)?;
        let target = dir.join(format!("{name}{SEALED}"));
        write_atomically(dir, &target, &sealed, Some(changed))?;
        fs::remove_file(dir.join(name))
    }

    fn seal(&self, name: &str, contents: &[u8]) -> io::Result<Vec<u8>> {
        self.key
            .sealing_key()
            .seal_file(name, contents)
            .map_err(|e| io::Error::other(format!("couldn't seal {name}: {e}")))
    }

    /// The plain contents of the file stored as `dir/disk_name` (sealed or not).
    fn read(&self, dir: &Path, disk_name: &str) -> io::Result<Zeroizing<Vec<u8>>> {
        let bytes = Zeroizing::new(fs::read(dir.join(disk_name))?);
        match disk_name.strip_suffix(SEALED) {
            Some(name) => self
                .key
                .open_file(name, &bytes)
                .map_err(|e| io::Error::other(format!("couldn't open {disk_name}: {e}"))),
            None => Ok(bytes),
        }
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
        let Some(disk_name) = found else {
            return Ok(None);
        };
        // Opened in memory only, to hash what the bank gets; wiped when dropped.
        let plain = self.read(&dir, &disk_name)?;
        let name = disk_name
            .strip_suffix(SEALED)
            .unwrap_or(&disk_name)
            .to_string();
        Ok(Some((name, sha256_hex(&plain))))
    }

    /// Take a file out: one that was never sent after all, or one the correspondent has.
    pub fn remove(&self, rail: Rail, name: &str) -> std::io::Result<()> {
        let dir = self.root.join(rail.as_str());
        match fs::remove_file(dir.join(format!("{name}{SEALED}"))) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => fs::remove_file(dir.join(name)),
            other => other,
        }
    }

    /// Write `file`, sealed, into the rail's folder as `<name>.sealed`. Returns the
    /// SHA-256 (lowercase hex) of its plain contents: what the bank gets.
    pub fn write(&self, rail: Rail, file: &File) -> std::io::Result<String> {
        let dir = self.root.join(rail.as_str());
        fs::create_dir_all(&dir)?;
        owner_only(&dir, true)?;
        let target = dir.join(format!("{}{SEALED}", file.name));
        if target.exists() || dir.join(&file.name).exists() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                format!("{} already exists", file.name),
            ));
        }
        let sealed = self.seal(&file.name, file.contents.as_bytes())?;
        write_atomically(&dir, &target, &sealed, None)?;
        Ok(sha256_hex(file.contents.as_bytes()))
    }
}

/// Write `bytes` to `target` (owner-only) through a hidden temporary file in `dir`, so a
/// reader never sees half of it; `modified` backdates it.
fn write_atomically(
    dir: &Path,
    target: &Path,
    bytes: &[u8],
    modified: Option<SystemTime>,
) -> io::Result<()> {
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let temp = dir.join(format!(".{name}.tmp"));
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
            .write_all(bytes)
            .and_then(|_| modified.map_or(Ok(()), |m| f.set_modified(m)))
            .and_then(|_| f.sync_all());
        if let Err(e) = written {
            let _ = fs::remove_file(&temp);
            return Err(e);
        }
    }
    fs::rename(&temp, target)
}

/// The correspondent has a file abroad and the Broker knows (it keeps the SHA-256 with
/// the batch), so nothing needs it here any more: take it out. A failure is only logged;
/// the keep period deletes it later.
pub fn taken(outbox: &Outbox, rail: Rail, name: &str) {
    match outbox.remove(rail, name) {
        Ok(()) => tracing::info!(file = %name, "outbox: deleted a file the correspondent has"),
        Err(e) => {
            tracing::warn!(file = %name, "outbox: couldn't delete a file the correspondent has: {e}")
        }
    }
}

/// `settlement-app open-file <path>`: the plain contents of a sealed outbox file, for
/// whoever takes it to the bank.
pub fn open_path(key: &OpeningKey, path: &Path) -> io::Result<Zeroizing<Vec<u8>>> {
    let disk_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let Some(name) = disk_name.strip_suffix(SEALED) else {
        return Err(io::Error::other(format!(
            "{disk_name} isn't a sealed outbox file (its name ends in {SEALED})"
        )));
    };
    let bytes = Zeroizing::new(fs::read(path)?);
    key.open_file(name, &bytes)
        .map_err(|e| io::Error::other(format!("couldn't open {disk_name}: {e}")))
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

    fn key() -> OpeningKey {
        OpeningKey::from_base64(&sealing::generate_keys().seal_private_key).unwrap()
    }

    #[test]
    fn an_outbox_keeps_one_id() {
        let dir = std::env::temp_dir().join(format!("outbox-id-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let outbox = Outbox::new(&dir, 14, key());
        outbox.prepare().unwrap();
        let id = outbox.id().unwrap();
        assert!(common::settlement::is_outbox_id(&id), "{id}");
        assert_eq!(outbox.id().unwrap(), id, "the same id every start");
        assert_eq!(
            Outbox::new(&dir, 14, key()).id().unwrap(),
            id,
            "and for another app on the same folder"
        );
        let tidied = outbox.tidy(SystemTime::now()).unwrap();
        assert!(tidied.removed.is_empty() && tidied.sealed.is_empty());
        assert!(dir.join(ID_FILE).exists(), "tidying leaves it alone");
        fs::write(dir.join(ID_FILE), "not an id").unwrap();
        assert!(outbox.id().is_err(), "a damaged id stops the app");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn finds_a_batch_s_file_but_not_a_half_written_one() {
        let dir = std::env::temp_dir().join(format!("outbox-find-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let outbox = Outbox::new(&dir, 14, key());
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
        // One left in plain text by an older version is found too, by its own name.
        fs::write(dir.join("sepa/sepa-000009-old.xml"), "<Old/>").unwrap();
        assert_eq!(
            outbox.find(Rail::Sepa, 9).unwrap(),
            Some(("sepa-000009-old.xml".into(), sha256_hex(b"<Old/>")))
        );
        outbox.remove(Rail::Sepa, &f.name).unwrap();
        outbox.remove(Rail::Sepa, "sepa-000009-old.xml").unwrap();
        assert_eq!(outbox.find(Rail::Sepa, 7).unwrap(), None, "removed, sealed");
        assert_eq!(outbox.find(Rail::Sepa, 9).unwrap(), None, "removed, plain");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn writes_once_with_its_hash() {
        let dir = std::env::temp_dir().join(format!("outbox-test-{}", std::process::id()));
        let outbox = Outbox::new(&dir, DEFAULT_KEEP_DAYS, key());
        let file = File {
            name: "ach-000001-test.ach".into(),
            contents: Zeroizing::new("hello\n".into()),
        };
        let hash = outbox.write(Rail::Ach, &file).unwrap();
        assert_eq!(
            hash,
            sha256_hex(b"hello\n"),
            "the hash of what the bank gets"
        );
        let on_disk = dir.join("ach").join("ach-000001-test.ach.sealed");
        let raw = fs::read(&on_disk).unwrap();
        assert!(!raw.windows(5).any(|w| w == b"hello"), "sealed, not plain");
        assert!(!dir.join("ach").join(&file.name).exists());
        assert_eq!(&open_path(&outbox.key, &on_disk).unwrap()[..], b"hello\n");
        assert!(outbox.write(Rail::Ach, &file).is_err(), "never overwrites");
        let leftovers = fs::read_dir(dir.join("ach")).unwrap().count();
        assert_eq!(leftovers, 1, "no temporary file left behind");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn tidy_deletes_old_files_and_tightens_the_rest() {
        let dir = std::env::temp_dir().join(format!("outbox-tidy-{}", std::process::id()));
        let outbox = Outbox::new(&dir, 14, key());
        outbox.prepare().unwrap();
        let ach = dir.join("ach");
        fs::create_dir_all(&ach).unwrap();
        let now = SystemTime::now();
        let day = Duration::from_secs(24 * 60 * 60);
        for (name, age) in [
            ("old.ach", 15 * day),
            (".old.ach.tmp", 20 * day),
            ("recent.ach", 13 * day),
            ("new.ach.sealed", Duration::ZERO),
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

        let done = outbox.tidy(now).unwrap();
        assert_eq!(done.removed, ["ach/.old.ach.tmp", "ach/old.ach"]);
        assert_eq!(done.sealed, ["ach/recent.ach"], "plain text sealed");
        let mut left: Vec<_> = fs::read_dir(&ach)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(left, ["new.ach.sealed", "recent.ach.sealed"]);
        let recent = ach.join("recent.ach.sealed");
        assert_eq!(&open_path(&outbox.key, &recent).unwrap()[..], b"x");
        let age = now
            .duration_since(fs::metadata(&recent).unwrap().modified().unwrap())
            .unwrap();
        assert!(age > 12 * day, "sealed, it keeps its age: {age:?}");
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
            assert_eq!(mode(&ach.join("new.ach.sealed")), 0o600);
            assert_eq!(mode(&recent), 0o600);
        }
        assert_eq!(
            outbox.tidy(now).unwrap(),
            Tidied::default(),
            "nothing more to do"
        );
        // Not a sealed name, or renamed: open-file refuses.
        assert!(open_path(&outbox.key, &ach.join("new.ach")).is_err());
        fs::rename(&recent, ach.join("other.ach.sealed")).unwrap();
        assert!(open_path(&outbox.key, &ach.join("other.ach.sealed")).is_err());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn tidy_seals_again_what_a_retired_key_sealed() {
        let dir = std::env::temp_dir().join(format!("outbox-rotate-{}", std::process::id()));
        let (old, new) = (sealing::generate_keys(), sealing::generate_keys());
        let opening = |k: &str| OpeningKey::from_base64(k).unwrap();
        let ach = dir.join("ach");
        fs::create_dir_all(&ach).unwrap();
        let path = ach.join("ach-000001-x.ach.sealed");
        let sealed = opening(&old.seal_private_key)
            .sealing_key()
            .seal_file("ach-000001-x.ach", b"the file")
            .unwrap();
        fs::write(&path, sealed).unwrap();
        let now = SystemTime::now();
        let then = now - Duration::from_secs(3 * 24 * 60 * 60);
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(then)
            .unwrap();

        let outbox = Outbox::new(
            &dir,
            14,
            opening(&new.seal_private_key).with_retired(vec![opening(&old.seal_private_key)]),
        );
        let done = outbox.tidy(now).unwrap();
        assert_eq!(done.resealed, ["ach/ach-000001-x.ach.sealed"]);
        let bytes = fs::read(&path).unwrap();
        assert!(outbox.key.is_current(&bytes), "sealed with the current key");
        let only_new = opening(&new.seal_private_key);
        assert_eq!(&open_path(&only_new, &path).unwrap()[..], b"the file");
        assert_eq!(
            fs::metadata(&path).unwrap().modified().unwrap(),
            then,
            "as old as it was"
        );
        assert_eq!(
            outbox.tidy(now).unwrap(),
            Tidied::default(),
            "nothing more to do"
        );

        // One whose key is gone is left alone, and the rest is still tidied.
        let stranger = sealing::generate_keys();
        let lost = ach.join("ach-000002-x.ach.sealed");
        let sealed = opening(&stranger.seal_private_key)
            .sealing_key()
            .seal_file("ach-000002-x.ach", b"y")
            .unwrap();
        fs::write(&lost, &sealed).unwrap();
        assert_eq!(outbox.tidy(now).unwrap(), Tidied::default());
        assert_eq!(fs::read(&lost).unwrap(), sealed);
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
