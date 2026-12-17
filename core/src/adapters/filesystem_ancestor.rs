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

    fn put(&self, key: AncestorKey, state: SyncState) -> Result<(), AncestorStoreError> {
        let path = self.path_for(&key);
        Self::ensure_parent(&path)?;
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
