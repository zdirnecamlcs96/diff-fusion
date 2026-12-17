//! Filesystem-backed [`AncestorStore`].
//!
//! Stores each ancestor as a single JSON file under a root directory:
//!
//! ```text
//! <root>/
//! ├─ <entity_type>/
//! │  ├─ <hashed_canonical_id>.json
//! │  └─ ...
//! └─ ...
//! ```
//!
//! `canonical_id` is hashed (blake3) to produce the filename so arbitrary
//! user-supplied strings (including slashes, colons, unicode) can't
//! escape the root or collide with filesystem semantics. The file's
//! contents carry the original key, the canonical value, and the
//! updated-at timestamp.
//!
//! Writes go to a temp file and are renamed into place so an
//! interrupted write can't leave a half-written ancestor on disk. This
//! matches the "ancestor is load-bearing" invariant — the store must
//! never observe partial state.
//!
//! `compare_and_put` (plan § 1.3) takes an exclusive `<file>.json.lock`
//! (`O_EXCL`), re-reads `seq`, writes the temp file and renames it.
//! **Single host only:** the lock is not reliable on network filesystems.

use crate::ports::ancestor::{
    AncestorKey, AncestorStore, AncestorStoreError, LegacyAncestorEntry, SyncState,
};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

pub struct FilesystemAncestorStore {
    root: PathBuf,
}

impl FilesystemAncestorStore {
    /// Open a store rooted at `root`. Creates the directory if missing.
    pub fn open(root: impl AsRef<Path>) -> Result<Self, AncestorStoreError> {
        let root = root.as_ref().to_path_buf();
        fs::create_dir_all(&root).map_err(io)?;
        Ok(Self { root })
    }

    fn path_for(&self, key: &AncestorKey) -> PathBuf {
        let entity_dir = self.root.join(sanitize(&key.entity_type));
        let file = format!("{}.json", hash_id(&key.canonical_id));
        entity_dir.join(file)
    }

    fn ensure_parent(path: &Path) -> Result<(), AncestorStoreError> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(io)?;
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
struct OnDisk {
    /// Original composite key — stored alongside the payload so callers
    /// can reconstruct it without parsing the path.
    key: AncestorKey,
    state: SyncState,
}

/// Either the current file shape or the pre-0.2 `{ key, entry }` shape.
/// Legacy files are converted on read (plan § 1.2 migration).
#[derive(Deserialize)]
#[serde(untagged)]
enum AnyOnDisk {
    Current(OnDisk),
    Legacy {
        key: AncestorKey,
        entry: LegacyAncestorEntry,
    },
}

impl AncestorStore for FilesystemAncestorStore {
    fn get(&self, key: &AncestorKey) -> Result<Option<SyncState>, AncestorStoreError> {
        let path = self.path_for(key);
        match fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice(&bytes).map_err(serde)? {
                AnyOnDisk::Current(on_disk) => Ok(Some(on_disk.state)),
                AnyOnDisk::Legacy { entry, .. } => Ok(Some(entry.into())),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(io(e)),
        }
    }

    fn compare_and_put(
        &self,
        key: AncestorKey,
        expected_seq: Option<u64>,
        state: SyncState,
    ) -> Result<(), AncestorStoreError> {
        let path = self.path_for(&key);
        Self::ensure_parent(&path)?;
        let _lock = FileLock::acquire(&path)?;
        let actual = self.get(&key)?.map(|s| s.seq);
        if actual != expected_seq {
            return Err(AncestorStoreError::Conflict { expected: expected_seq, actual });
        }
        write_atomic(&path, &OnDisk { key, state })
    }
}

impl FilesystemAncestorStore {
    /// One-shot converter: rewrite every pre-0.2 file under the store root
    /// in the current format. Returns how many files it rewrote. Reads
    /// already convert legacy files on the fly; run this so other tools
    /// see only the new shape.
    pub fn migrate_legacy_files(&self) -> Result<usize, AncestorStoreError> {
        let mut migrated = 0;
        for dir in fs::read_dir(&self.root).map_err(io)? {
            let dir = dir.map_err(io)?.path();
            if !dir.is_dir() {
                continue;
            }
            for file in fs::read_dir(&dir).map_err(io)? {
                let path = file.map_err(io)?.path();
                if path.extension().and_then(|e| e.to_str()) != Some("json") {
                    continue;
                }
                let bytes = fs::read(&path).map_err(io)?;
                if let AnyOnDisk::Legacy { key, entry } =
                    serde_json::from_slice(&bytes).map_err(serde)?
                {
                    write_atomic(&path, &OnDisk { key, state: entry.into() })?;
                    migrated += 1;
                }
            }
        }
        Ok(migrated)
    }
}

/// Exclusive per-entity lock: `<file>.lock`, created with `O_EXCL`
/// (`create_new`) and removed on drop. The TypeScript store uses the same
/// file, so writers from both runtimes exclude each other. Single host only:
/// `O_EXCL` is not reliable on network filesystems.
struct FileLock(PathBuf);

impl FileLock {
    // ponytail: spin with a fixed budget; a crashed writer leaves a stale
    // lock that must be removed by hand (the error names the file).
    const WAIT: std::time::Duration = std::time::Duration::from_secs(5);

    fn acquire(path: &Path) -> Result<Self, AncestorStoreError> {
        let lock = path.with_extension("json.lock");
        let start = std::time::Instant::now();
        loop {
            match fs::OpenOptions::new().write(true).create_new(true).open(&lock) {
                Ok(_) => return Ok(Self(lock)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    if start.elapsed() > Self::WAIT {
                        return Err(AncestorStoreError::Backend(format!(
                            "lock {} held for over {:?}; remove it if no writer is running",
                            lock.display(),
                            Self::WAIT
                        )));
                    }
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
                Err(e) => return Err(io(e)),
            }
        }
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Atomic write: write to a temp file in the same dir, fsync, then rename.
/// Readers never see a half-written file.
fn write_atomic(path: &Path, payload: &OnDisk) -> Result<(), AncestorStoreError> {
    let bytes = serde_json::to_vec(payload).map_err(serde)?;
    let tmp = path.with_extension("json.tmp");
    {
        let mut f = fs::File::create(&tmp).map_err(io)?;
        f.write_all(&bytes).map_err(io)?;
        f.sync_all().map_err(io)?;
    }
    fs::rename(&tmp, path).map_err(io)?;
    Ok(())
}

fn sanitize(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for c in raw.chars() {
        if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
            out.push(c);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        out.push('_');
    }
    out
}

/// Collapse arbitrary canonical_id strings to a stable hex filename.
/// blake3 avoids birthday-paradox collisions for any realistic id count.
fn hash_id(raw: &str) -> String {
    let digest = blake3::hash(raw.as_bytes());
    let bytes = digest.as_bytes();
    let mut out = String::with_capacity(64);
    for &b in bytes.iter().take(16) {
        // 32 hex chars — plenty for stable uniqueness on disk.
        out.push_str(&format!("{:02x}", b));
    }
    out
}

fn io(e: std::io::Error) -> AncestorStoreError {
    AncestorStoreError::Backend(format!("io: {e}"))
}

fn serde(e: serde_json::Error) -> AncestorStoreError {
    AncestorStoreError::Backend(format!("serde: {e}"))
}
