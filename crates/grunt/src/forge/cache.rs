//! Artifact cache persistence.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use redb::{Database, ReadableDatabase, ReadableTable, TableDefinition};
use tracing::info;

use crate::error::{Diagnostic, Error};

const WARNINGS_JSON: TableDefinition<&[u8], &str> = TableDefinition::new("warnings_json");
const REVISION_BY_KEY: TableDefinition<&[u8], &[u8]> = TableDefinition::new("revision_by_key");
const ACCESS_LOG: TableDefinition<&[u8], u64> = TableDefinition::new("access_log");
const SIZE_BY_KEY: TableDefinition<&[u8], u64> = TableDefinition::new("size_by_key");

/// On-disk artifact cache.
#[derive(Debug, Clone)]
pub struct ArtifactCache {
    db: Arc<Database>,
    artifacts_dir: PathBuf,
    max_bytes: u64,
    ttl: Option<Duration>,
}

impl ArtifactCache {
    /// Open/create cache rooted at `cache_root`.
    pub fn new(cache_root: &Path, max_bytes: u64, ttl: Option<Duration>) -> Result<Self, Error> {
        fs::create_dir_all(cache_root)
            .map_err(|err| Error::internal(format!("failed to create cache dir: {err}")))?;
        let artifacts_dir = cache_root.join("artifacts");
        fs::create_dir_all(&artifacts_dir)
            .map_err(|err| Error::internal(format!("failed to create artifacts dir: {err}")))?;

        cleanup_tmp_files(&artifacts_dir)?;

        let db_path = cache_root.join("index.redb");
        let db = if db_path.exists() {
            Database::open(&db_path)
                .map_err(|err| Error::internal(format!("failed to open redb database: {err}")))?
        } else {
            Database::create(&db_path)
                .map_err(|err| Error::internal(format!("failed to create redb database: {err}")))?
        };

        let cache = Self {
            db: Arc::new(db),
            artifacts_dir,
            max_bytes,
            ttl,
        };
        cache.ensure_tables()?;
        Ok(cache)
    }

    /// Lookup artifact bytes and warnings.
    pub fn lookup(&self, key: [u8; 32]) -> Result<Option<(Vec<u8>, Vec<Diagnostic>)>, Error> {
        let now = now_unix_secs();

        // All redb reads live in this block so that `read_txn` and its
        // borrowed tables drop before the file I/O and any write transaction
        // (e.g. `remove_key` or `touch_access`).
        let outcome: Option<(bool, Vec<Diagnostic>)> = {
            let read_txn = self
                .db
                .begin_read()
                .map_err(|err| Error::internal(format!("redb read txn failed: {err}")))?;
            let revisions = read_txn
                .open_table(REVISION_BY_KEY)
                .map_err(|err| Error::internal(format!("open revisions table failed: {err}")))?;

            if revisions
                .get(key.as_slice())
                .map_err(|err| Error::internal(format!("lookup failed: {err}")))?
                .is_none()
            {
                None
            } else {
                let expired = if let Some(ttl) = self.ttl {
                    let ttl_secs = ttl.as_secs();
                    let access_table = read_txn.open_table(ACCESS_LOG).map_err(|err| {
                        Error::internal(format!("open access table failed: {err}"))
                    })?;
                    if let Some(access_guard) = access_table
                        .get(key.as_slice())
                        .map_err(|err| Error::internal(format!("access lookup failed: {err}")))?
                    {
                        now.saturating_sub(access_guard.value()) > ttl_secs
                    } else {
                        false
                    }
                } else {
                    false
                };

                let warnings = if let Some(warnings_guard) = read_txn
                    .open_table(WARNINGS_JSON)
                    .map_err(|err| Error::internal(format!("open warnings table failed: {err}")))?
                    .get(key.as_slice())
                    .map_err(|err| Error::internal(format!("warnings lookup failed: {err}")))?
                {
                    serde_json::from_str::<Vec<Diagnostic>>(warnings_guard.value()).map_err(
                        |err| Error::internal(format!("failed to decode warnings json: {err}")),
                    )?
                } else {
                    Vec::new()
                };

                Some((expired, warnings))
            }
            // read_txn, revisions, access_table all drop here
        };

        let (expired, warnings) = match outcome {
            None => {
                info!(counter_increment = 1_u64, key = %hex::encode(key), "grunt.build.cache_misses_total");
                return Ok(None);
            }
            Some(pair) => pair,
        };

        if expired {
            self.remove_key(key)?;
            info!(counter_increment = 1_u64, key = %hex::encode(key), "grunt.build.cache_misses_total");
            return Ok(None);
        }

        let artifact_path = self.artifact_path(key);
        let artifact_bytes = match fs::read(&artifact_path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                self.remove_key(key)?;
                info!(counter_increment = 1_u64, key = %hex::encode(key), "grunt.build.cache_misses_total");
                return Ok(None);
            }
            Err(err) => {
                return Err(Error::internal(format!(
                    "failed to read artifact file {}: {err}",
                    artifact_path.display()
                )));
            }
        };

        self.touch_access(key, now)?;
        info!(counter_increment = 1_u64, key = %hex::encode(key), "grunt.build.cache_hits_total");

        Ok(Some((artifact_bytes, warnings)))
    }

    /// Store artifact and metadata atomically.
    pub fn store(
        &self,
        key: [u8; 32],
        revision: [u8; 32],
        artifact: &[u8],
        warnings: &[Diagnostic],
    ) -> Result<(), Error> {
        self.evict_for_size(artifact.len() as u64)?;

        let artifact_path = self.artifact_path(key);
        if let Some(parent) = artifact_path.parent() {
            fs::create_dir_all(parent).map_err(|err| {
                Error::internal(format!("failed to create artifact parent: {err}"))
            })?;
        }

        let tmp_path = artifact_path.with_extension("tmp");
        fs::write(&tmp_path, artifact)
            .and_then(|_| fs::rename(&tmp_path, &artifact_path))
            .map_err(|err| {
                Error::internal(format!("failed to atomically write artifact: {err}"))
            })?;

        let warnings_json = serde_json::to_string(warnings)
            .map_err(|err| Error::internal(format!("failed to encode warnings json: {err}")))?;

        let now = now_unix_secs();

        let write_txn = self
            .db
            .begin_write()
            .map_err(|err| Error::internal(format!("redb write txn failed: {err}")))?;
        {
            let mut warnings_table = write_txn
                .open_table(WARNINGS_JSON)
                .map_err(|err| Error::internal(format!("open warnings table failed: {err}")))?;
            let mut revisions = write_txn
                .open_table(REVISION_BY_KEY)
                .map_err(|err| Error::internal(format!("open revisions table failed: {err}")))?;
            let mut access = write_txn
                .open_table(ACCESS_LOG)
                .map_err(|err| Error::internal(format!("open access table failed: {err}")))?;
            let mut sizes = write_txn
                .open_table(SIZE_BY_KEY)
                .map_err(|err| Error::internal(format!("open sizes table failed: {err}")))?;

            warnings_table
                .insert(key.as_slice(), warnings_json.as_str())
                .map_err(|err| Error::internal(format!("warnings insert failed: {err}")))?;
            revisions
                .insert(key.as_slice(), revision.as_slice())
                .map_err(|err| Error::internal(format!("revision insert failed: {err}")))?;
            access
                .insert(key.as_slice(), &now)
                .map_err(|err| Error::internal(format!("access insert failed: {err}")))?;
            sizes
                .insert(key.as_slice(), &(artifact.len() as u64))
                .map_err(|err| Error::internal(format!("size insert failed: {err}")))?;
        }
        write_txn
            .commit()
            .map_err(|err| Error::internal(format!("redb commit failed: {err}")))?;

        Ok(())
    }

    /// Delete a key from cache.
    pub fn remove_key(&self, key: [u8; 32]) -> Result<(), Error> {
        let write_txn = self
            .db
            .begin_write()
            .map_err(|err| Error::internal(format!("redb write txn failed: {err}")))?;
        {
            let mut warnings_table = write_txn
                .open_table(WARNINGS_JSON)
                .map_err(|err| Error::internal(format!("open warnings table failed: {err}")))?;
            let mut revisions = write_txn
                .open_table(REVISION_BY_KEY)
                .map_err(|err| Error::internal(format!("open revisions table failed: {err}")))?;
            let mut access = write_txn
                .open_table(ACCESS_LOG)
                .map_err(|err| Error::internal(format!("open access table failed: {err}")))?;
            let mut sizes = write_txn
                .open_table(SIZE_BY_KEY)
                .map_err(|err| Error::internal(format!("open sizes table failed: {err}")))?;

            let _ = warnings_table.remove(key.as_slice());
            let _ = revisions.remove(key.as_slice());
            let _ = access.remove(key.as_slice());
            let _ = sizes.remove(key.as_slice());
        }

        write_txn
            .commit()
            .map_err(|err| Error::internal(format!("redb commit failed: {err}")))?;

        let _ = fs::remove_file(self.artifact_path(key));
        Ok(())
    }

    /// Return all stale keys whose revision differs from `current_revision`.
    pub fn stale_keys_for_revision(
        &self,
        current_revision: [u8; 32],
    ) -> Result<Vec<[u8; 32]>, Error> {
        let read_txn = self
            .db
            .begin_read()
            .map_err(|err| Error::internal(format!("redb read txn failed: {err}")))?;
        let table = read_txn
            .open_table(REVISION_BY_KEY)
            .map_err(|err| Error::internal(format!("open revisions table failed: {err}")))?;

        let mut stale = Vec::new();
        for row in table
            .iter()
            .map_err(|err| Error::internal(format!("iterate revisions failed: {err}")))?
        {
            let (key, value) =
                row.map_err(|err| Error::internal(format!("revision row error: {err}")))?;
            let key_bytes = key.value();
            let revision = value.value();
            if revision != current_revision.as_slice() && key_bytes.len() == 32 {
                let mut key_arr = [0_u8; 32];
                key_arr.copy_from_slice(key_bytes);
                stale.push(key_arr);
            }
        }

        Ok(stale)
    }

    /// Return artifact count and total bytes.
    pub fn stats(&self) -> Result<(u64, u64), Error> {
        let read_txn = self
            .db
            .begin_read()
            .map_err(|err| Error::internal(format!("redb read txn failed: {err}")))?;
        let sizes = read_txn
            .open_table(SIZE_BY_KEY)
            .map_err(|err| Error::internal(format!("open sizes table failed: {err}")))?;
        let mut count = 0_u64;
        let mut total = 0_u64;
        for row in sizes
            .iter()
            .map_err(|err| Error::internal(format!("iterate sizes failed: {err}")))?
        {
            let (_, size) = row.map_err(|err| Error::internal(format!("size row error: {err}")))?;
            count += 1;
            total += size.value();
        }
        Ok((count, total))
    }

    /// Return per-entry artifact sizes keyed by script cache key.
    pub fn entry_sizes(&self) -> Result<Vec<([u8; 32], u64)>, Error> {
        let read_txn = self
            .db
            .begin_read()
            .map_err(|err| Error::internal(format!("redb read txn failed: {err}")))?;
        let sizes = read_txn
            .open_table(SIZE_BY_KEY)
            .map_err(|err| Error::internal(format!("open sizes table failed: {err}")))?;

        let mut entries = Vec::new();
        for row in sizes
            .iter()
            .map_err(|err| Error::internal(format!("iterate sizes failed: {err}")))?
        {
            let (key, size) =
                row.map_err(|err| Error::internal(format!("size row error: {err}")))?;
            let key_bytes = key.value();
            if key_bytes.len() != 32 {
                continue;
            }
            let mut key_arr = [0_u8; 32];
            key_arr.copy_from_slice(key_bytes);
            entries.push((key_arr, size.value()));
        }
        entries.sort_by_key(|(key, _)| *key);
        Ok(entries)
    }

    fn ensure_tables(&self) -> Result<(), Error> {
        let write_txn = self
            .db
            .begin_write()
            .map_err(|err| Error::internal(format!("redb write txn failed: {err}")))?;
        {
            let _ = write_txn
                .open_table(WARNINGS_JSON)
                .map_err(|err| Error::internal(format!("open warnings table failed: {err}")))?;
            let _ = write_txn
                .open_table(REVISION_BY_KEY)
                .map_err(|err| Error::internal(format!("open revisions table failed: {err}")))?;
            let _ = write_txn
                .open_table(ACCESS_LOG)
                .map_err(|err| Error::internal(format!("open access table failed: {err}")))?;
            let _ = write_txn
                .open_table(SIZE_BY_KEY)
                .map_err(|err| Error::internal(format!("open sizes table failed: {err}")))?;
        }
        write_txn
            .commit()
            .map_err(|err| Error::internal(format!("redb commit failed: {err}")))?;
        Ok(())
    }

    fn touch_access(&self, key: [u8; 32], now: u64) -> Result<(), Error> {
        let write_txn = self
            .db
            .begin_write()
            .map_err(|err| Error::internal(format!("redb write txn failed: {err}")))?;
        {
            let mut access = write_txn
                .open_table(ACCESS_LOG)
                .map_err(|err| Error::internal(format!("open access table failed: {err}")))?;
            access
                .insert(key.as_slice(), &now)
                .map_err(|err| Error::internal(format!("access update failed: {err}")))?;
        }
        write_txn
            .commit()
            .map_err(|err| Error::internal(format!("redb commit failed: {err}")))?;
        Ok(())
    }

    fn evict_for_size(&self, incoming_size: u64) -> Result<(), Error> {
        let (count, total) = self.stats()?;
        if count == 0 || total.saturating_add(incoming_size) <= self.max_bytes {
            return Ok(());
        }

        // Read access/size entries in a block so that `read_txn` and its
        // borrowed tables drop before calling `remove_key` (which opens a
        // write transaction).
        let mut entries = {
            let read_txn = self
                .db
                .begin_read()
                .map_err(|err| Error::internal(format!("redb read txn failed: {err}")))?;
            let access = read_txn
                .open_table(ACCESS_LOG)
                .map_err(|err| Error::internal(format!("open access table failed: {err}")))?;
            let sizes = read_txn
                .open_table(SIZE_BY_KEY)
                .map_err(|err| Error::internal(format!("open sizes table failed: {err}")))?;

            let mut entries = Vec::new();
            for row in access
                .iter()
                .map_err(|err| Error::internal(format!("iterate access failed: {err}")))?
            {
                let (key, access_time) =
                    row.map_err(|err| Error::internal(format!("access row error: {err}")))?;
                let key_bytes = key.value();
                if key_bytes.len() != 32 {
                    continue;
                }
                let mut key_arr = [0_u8; 32];
                key_arr.copy_from_slice(key_bytes);
                let size = sizes
                    .get(key_bytes)
                    .map_err(|err| Error::internal(format!("size lookup failed: {err}")))?
                    .map(|value| value.value())
                    .unwrap_or(0);
                entries.push((key_arr, access_time.value(), size));
            }

            entries
            // read_txn, access, and sizes drop here
        };

        entries.sort_by_key(|(_, access_time, _)| *access_time);

        let mut current_total = total;
        let mut evictions = 0_u64;
        for (key, _, size) in entries {
            if current_total.saturating_add(incoming_size) <= self.max_bytes {
                break;
            }
            self.remove_key(key)?;
            current_total = current_total.saturating_sub(size);
            evictions += 1;
        }

        if evictions > 0 {
            info!(
                evictions_total = evictions,
                cache_size_bytes = current_total,
                "grunt.cache.evictions_total"
            );
        }

        Ok(())
    }

    fn artifact_path(&self, key: [u8; 32]) -> PathBuf {
        let hex = hex::encode(key);
        let prefix = &hex[..2];
        self.artifacts_dir.join(prefix).join(format!("{hex}.wasm"))
    }
}

fn cleanup_tmp_files(root: &Path) -> Result<(), Error> {
    if !root.exists() {
        return Ok(());
    }

    for entry in walk(root)? {
        if entry
            .extension()
            .and_then(std::ffi::OsStr::to_str)
            .is_some_and(|ext| ext == "tmp")
        {
            let _ = fs::remove_file(entry);
        }
    }
    Ok(())
}

fn walk(root: &Path) -> Result<Vec<PathBuf>, Error> {
    let mut out = Vec::new();
    if !root.exists() {
        return Ok(out);
    }

    for entry in
        fs::read_dir(root).map_err(|err| Error::internal(format!("walk read_dir failed: {err}")))?
    {
        let entry = entry.map_err(|err| Error::internal(format!("walk entry failed: {err}")))?;
        let path = entry.path();
        if path.is_dir() {
            out.extend(walk(&path)?);
        } else {
            out.push(path);
        }
    }

    Ok(out)
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(test)]
mod tests {
    use tempfile::tempdir;

    use crate::error::Diagnostic;

    use super::ArtifactCache;

    #[test]
    fn store_and_lookup_roundtrip() {
        let tmp = tempdir().expect("tmp");
        let cache = ArtifactCache::new(tmp.path(), 1024 * 1024, None).expect("cache");
        let key = [7_u8; 32];
        cache
            .store(key, [1_u8; 32], b"artifact", &Vec::<Diagnostic>::new())
            .expect("store");
        let value = cache.lookup(key).expect("lookup").expect("hit");
        assert_eq!(value.0, b"artifact");
        let entries = cache.entry_sizes().expect("entry sizes");
        assert_eq!(entries, vec![(key, 8)]);
    }

    #[test]
    fn lru_eviction_prefers_oldest_access() {
        let root = tempdir().expect("tempdir");
        let cache = ArtifactCache::new(root.path(), 20, None).expect("cache");

        let key_a = [1_u8; 32];
        let key_b = [2_u8; 32];
        let key_c = [3_u8; 32];

        cache
            .store(key_a, [9_u8; 32], b"aaaaaaaaaa", &Vec::<Diagnostic>::new())
            .expect("store a");
        cache
            .store(key_b, [9_u8; 32], b"bbbbbbbbbb", &Vec::<Diagnostic>::new())
            .expect("store b");

        let _ = cache.lookup(key_a).expect("touch a");

        cache
            .store(key_c, [9_u8; 32], b"cccccccccc", &Vec::<Diagnostic>::new())
            .expect("store c");

        assert!(cache.lookup(key_c).expect("lookup c").is_some());

        let present = [key_a, key_b, key_c]
            .into_iter()
            .filter(|key| cache.lookup(*key).expect("lookup").is_some())
            .count();
        assert_eq!(present, 2);
    }
}
