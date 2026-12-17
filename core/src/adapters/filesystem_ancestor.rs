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
//!
//! [`Format`] (plan § 7) picks the encoding of new writes: JSON (default),
//! or Amazon Ion text or binary (feature `ion`). File names keep `.json`
//! whatever the format, and reads accept JSON and Ion files alike, so a
//! store can change format without losing state; [`FilesystemAncestorStore::convert_files`]
//! rewrites the existing files. [`FilesystemAncestorStore::with_cif_schema`]
//! types a record's fields in Ion (decimals, timestamps, typed nulls).

use crate::ports::ancestor::{
    AncestorKey, AncestorStore, AncestorStoreError, CasEntry, Checkpoint, Fence, LeaseRow,
    LegacyAncestorEntry, Link, LinkEntry, LinkStatus, SyncState, fence_ok,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

/// The encoding of the store's files (plan § 7.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Format {
    #[default]
    Json,
    /// Amazon Ion text. Needs the `ion` feature.
    IonText,
    /// Amazon Ion binary. Needs the `ion` feature.
    IonBinary,
}

pub struct FilesystemAncestorStore {
    root: PathBuf,
    format: Format,
    /// Entity type -> `cif_schema`, for typed Ion fields.
    schemas: HashMap<String, Value>,
}

impl FilesystemAncestorStore {
    /// Open a store rooted at `root`. Creates the directory if missing.
    pub fn open(root: impl AsRef<Path>) -> Result<Self, AncestorStoreError> {
        let root = root.as_ref().to_path_buf();
        fs::create_dir_all(&root).map_err(io)?;
        Ok(Self { root, format: Format::Json, schemas: HashMap::new() })
    }

    /// Write new files in `format`. Reads accept every format.
    pub fn with_format(mut self, format: Format) -> Self {
        self.format = format;
        self
    }

    /// Type `entity_type`'s record fields in Ion by its CIF schema (the
    /// `cif_schema` object): `decimal` and `datetime` fields become Ion
    /// decimals and timestamps, and nulls become typed nulls (plan § 7.2).
    /// No effect on JSON files.
    pub fn with_cif_schema(mut self, entity_type: impl Into<String>, cif_schema: Value) -> Self {
        self.schemas.insert(entity_type.into(), cif_schema);
        self
    }

    /// Rewrite every file under the root in this store's format: states
    /// (legacy ones are migrated too), links, checkpoints and leases.
    /// Returns how many files it wrote. Run it with no writer active.
    pub fn convert_files(&self) -> Result<usize, AncestorStoreError> {
        let mut n = 0;
        for dir in fs::read_dir(&self.root).map_err(io)? {
            let dir = dir.map_err(io)?.path();
            if !dir.is_dir() {
                continue;
            }
            let name = dir.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_string();
            let mut files = Vec::new();
            for entry in fs::read_dir(&dir).map_err(io)? {
                let path = entry.map_err(io)?.path();
                if path.is_dir() {
                    for f in fs::read_dir(&path).map_err(io)? {
                        files.push(f.map_err(io)?.path());
                    }
                } else {
                    files.push(path);
                }
            }
            for path in files.into_iter().filter(|p| p.extension().and_then(|e| e.to_str()) == Some("json")) {
                let bytes = fs::read(&path).map_err(io)?;
                let out = match name.as_str() {
                    "__leases" => self.encode(&decode::<LeaseRow>(&bytes)?, None)?,
                    "__checkpoints" => self.encode(&decode::<Checkpoint>(&bytes)?, None)?,
                    "__links" => self.encode(&decode::<LinkOnDisk>(&bytes)?, None)?,
                    _ => self.encode_state(&OnDisk::from(decode::<AnyOnDisk>(&bytes)?))?,
                };
                write_atomic(&path, &out)?;
                n += 1;
            }
        }
        Ok(n)
    }

    /// `payload` in this store's format; `def` types its fields in Ion.
    fn encode(&self, payload: &impl Serialize, def: Option<&Value>) -> Result<Vec<u8>, AncestorStoreError> {
        match self.format {
            Format::Json => serde_json::to_vec(payload).map_err(serde),
            #[cfg(feature = "ion")]
            format => {
                let value = serde_json::to_value(payload).map_err(serde)?;
                crate::adapters::ion_codec::encode(&value, def, format).map_err(AncestorStoreError::Backend)
            }
            #[cfg(not(feature = "ion"))]
            _ => {
                let _ = def;
                Err(AncestorStoreError::Backend("Ion formats need the `ion` feature".into()))
            }
        }
    }

    /// A state file, its records typed by the entity type's CIF schema.
    fn encode_state(&self, on_disk: &OnDisk) -> Result<Vec<u8>, AncestorStoreError> {
        let def = self.schemas.get(&on_disk.key.entity_type).map(|schema| {
            let record = serde_json::json!({"type": "object", "children": schema});
            let pending = serde_json::json!({"type": "array", "element": {"type": "object", "children": {"value": record}}});
            serde_json::json!({"type": "object", "children": {"state": {"type": "object", "children": {
                "agreed": record, "base_a": record, "base_b": record,
                "pending_a": pending, "pending_b": pending,
            }}}})
        });
        self.encode(on_disk, def.as_ref())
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
            Ok(bytes) => Ok(Some(OnDisk::from(decode::<AnyOnDisk>(&bytes)?).state)),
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
        write_atomic(&path, &self.encode_state(&OnDisk { key, state })?)
    }

    /// With a fence, the lease file stays locked for the whole batch, so the
    /// lease cannot change hands between the fence check and the writes.
    fn compare_and_put_many(
        &self,
        entries: Vec<CasEntry>,
        fence: Option<&Fence>,
    ) -> Result<Vec<Result<(), AncestorStoreError>>, AncestorStoreError> {
        let run = || -> Result<Vec<Result<(), AncestorStoreError>>, AncestorStoreError> {
            let mut out = Vec::with_capacity(entries.len());
            for e in entries {
                match self.compare_and_put(e.key, e.expected_seq, e.state) {
                    Err(c @ AncestorStoreError::Conflict { .. }) => out.push(Err(c)),
                    other => out.push(Ok(other?)),
                }
            }
            Ok(out)
        };
        match fence {
            None => run(),
            Some(f) => self.with_lease(&f.name, |row| {
                check_fence(row, f)?;
                Ok((run()?, row))
            }),
        }
    }

    fn acquire_lease(&self, name: &str, ttl_ms: u64, now_ms: u64) -> Result<Option<u64>, AncestorStoreError> {
        self.with_lease(name, |row| {
            if row.is_some_and(|r| r.expires_at_ms > now_ms) {
                return Ok((None, row));
            }
            let token = row.map_or(0, |r| r.token) + 1;
            Ok((Some(token), Some(LeaseRow { token, expires_at_ms: now_ms + ttl_ms })))
        })
    }

    fn renew_lease(&self, name: &str, token: u64, ttl_ms: u64, now_ms: u64) -> Result<bool, AncestorStoreError> {
        self.with_lease(name, |row| {
            let fence = Fence { name: name.into(), token, now_ms };
            if !fence_ok(row.as_ref(), &fence) {
                return Ok((false, row));
            }
            Ok((true, Some(LeaseRow { token, expires_at_ms: now_ms + ttl_ms })))
        })
    }

    fn release_lease(&self, name: &str, token: u64) -> Result<(), AncestorStoreError> {
        self.with_lease(name, |row| match row {
            Some(r) if r.token == token => Ok(((), Some(LeaseRow { token, expires_at_ms: 0 }))),
            _ => Ok(((), row)),
        })
    }

    fn get_checkpoint(&self, name: &str) -> Result<Option<Checkpoint>, AncestorStoreError> {
        read_file(&self.bookkeeping("__checkpoints", name))
    }

    fn put_checkpoint(&self, name: &str, checkpoint: &Checkpoint, fence: &Fence) -> Result<(), AncestorStoreError> {
        let path = self.bookkeeping("__checkpoints", name);
        Self::ensure_parent(&path)?;
        self.with_lease(&fence.name, |row| {
            check_fence(row, fence)?;
            write_atomic(&path, &self.encode(checkpoint, None)?)?;
            Ok(((), row))
        })
    }

    fn get_links(&self, keys: &[AncestorKey]) -> Result<Vec<Option<Link>>, AncestorStoreError> {
        keys.iter()
            .map(|k| Ok(read_file::<LinkOnDisk>(&self.link_path(k))?.map(Link::from)))
            .collect()
    }

    fn compare_and_put_links(
        &self,
        entries: Vec<LinkEntry>,
        fence: &Fence,
    ) -> Result<Vec<Result<(), AncestorStoreError>>, AncestorStoreError> {
        self.with_lease(&fence.name, |row| {
            check_fence(row, fence)?;
            let mut out = Vec::with_capacity(entries.len());
            for LinkEntry { key, expected_seq, link } in entries {
                let path = self.link_path(&key);
                Self::ensure_parent(&path)?;
                let _lock = FileLock::acquire(&path)?;
                let actual = read_file::<LinkOnDisk>(&path)?.map(|l| l.seq);
                if actual != expected_seq {
                    out.push(Err(AncestorStoreError::Conflict { expected: expected_seq, actual }));
                    continue;
                }
                let on_disk = LinkOnDisk {
                    entity_type: key.entity_type,
                    canonical_id: key.canonical_id,
                    a_id: link.a_id,
                    b_id: link.b_id,
                    status: link.status,
                    seq: link.seq,
                };
                write_atomic(&path, &self.encode(&on_disk, None)?)?;
                out.push(Ok(()));
            }
            Ok((out, row))
        })
    }
}

/// A link file: `__links/<entity>/<hash>.json`, shared with the TS store.
#[derive(Serialize, Deserialize)]
struct LinkOnDisk {
    entity_type: String,
    canonical_id: String,
    a_id: Option<String>,
    b_id: Option<String>,
    status: LinkStatus,
    seq: u64,
}

impl From<LinkOnDisk> for Link {
    fn from(l: LinkOnDisk) -> Self {
        Link { a_id: l.a_id, b_id: l.b_id, status: l.status, seq: l.seq }
    }
}

fn check_fence(row: Option<LeaseRow>, fence: &Fence) -> Result<(), AncestorStoreError> {
    if fence_ok(row.as_ref(), fence) {
        Ok(())
    } else {
        Err(AncestorStoreError::LeaseLost(fence.name.clone()))
    }
}

impl From<AnyOnDisk> for OnDisk {
    fn from(any: AnyOnDisk) -> Self {
        match any {
            AnyOnDisk::Current(on_disk) => on_disk,
            AnyOnDisk::Legacy { key, entry } => OnDisk { key, state: entry.into() },
        }
    }
}

/// `None` when the file does not exist.
fn read_file<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>, AncestorStoreError> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(decode(&bytes)?)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io(e)),
    }
}

/// A file in any format: JSON, or (feature `ion`) Ion text or binary.
fn decode<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T, AncestorStoreError> {
    serde_json::from_slice(bytes).or_else(|e| {
        #[cfg(feature = "ion")]
        if let Ok(value) = crate::adapters::ion_codec::ion_to_json(bytes) {
            return serde_json::from_value(value).map_err(serde);
        }
        Err(serde(e))
    })
}

impl FilesystemAncestorStore {
    /// `<root>/<dir>/<name>.json` for leases and checkpoints.
    fn bookkeeping(&self, dir: &str, name: &str) -> PathBuf {
        self.root.join(dir).join(format!("{}.json", sanitize(name)))
    }

    /// Links live in `<root>/__links/<entity>/<hash>.json`, like the states.
    fn link_path(&self, key: &AncestorKey) -> PathBuf {
        self.root
            .join("__links")
            .join(sanitize(&key.entity_type))
            .join(format!("{}.json", hash_id(&key.canonical_id)))
    }

    /// Run `f` on the lease row `name` under its lock; write the row `f`
    /// returns if it changed.
    fn with_lease<T>(
        &self,
        name: &str,
        f: impl FnOnce(Option<LeaseRow>) -> Result<(T, Option<LeaseRow>), AncestorStoreError>,
    ) -> Result<T, AncestorStoreError> {
        let path = self.bookkeeping("__leases", name);
        Self::ensure_parent(&path)?;
        let _lock = FileLock::acquire(&path)?;
        let row = read_file::<LeaseRow>(&path)?;
        let (out, next) = f(row)?;
        if let Some(next) = next
            && Some(next) != row
        {
            write_atomic(&path, &self.encode(&next, None)?)?;
        }
        Ok(out)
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
            // `__leases`, `__checkpoints`, `__links`: batch bookkeeping.
            let bookkeeping = dir.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("__"));
            if !dir.is_dir() || bookkeeping {
                continue;
            }
            for file in fs::read_dir(&dir).map_err(io)? {
                let path = file.map_err(io)?.path();
                if path.extension().and_then(|e| e.to_str()) != Some("json") {
                    continue;
                }
                let bytes = fs::read(&path).map_err(io)?;
                if let AnyOnDisk::Legacy { key, entry } = decode(&bytes)? {
                    write_atomic(&path, &self.encode_state(&OnDisk { key, state: entry.into() })?)?;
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
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), AncestorStoreError> {
    let tmp = path.with_extension("json.tmp");
    {
        let mut f = fs::File::create(&tmp).map_err(io)?;
        f.write_all(bytes).map_err(io)?;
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
