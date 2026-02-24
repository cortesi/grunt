//! Workspace slot pooling.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use sha2::{Digest, Sha256};
use tokio::sync::{OwnedMutexGuard, OwnedSemaphorePermit, Semaphore};

use crate::error::GruntError;

const SLOT_MARKER: &str = ".grunt-slot-ready";

#[derive(Debug)]
struct FixedInner {
    slots_root: PathBuf,
    template_dir: PathBuf,
    idle: Mutex<Vec<PathBuf>>,
    next_slot: Mutex<usize>,
    semaphore: Arc<Semaphore>,
}

/// Fixed-size workspace pool.
#[derive(Debug, Clone)]
pub struct FixedWorkspacePool {
    inner: Arc<FixedInner>,
}

impl FixedWorkspacePool {
    /// Create a pool for a template revision.
    pub fn new(
        root_dir: &Path,
        template_dir: &Path,
        revision_hex: &str,
        max_concurrent_builds: usize,
    ) -> Result<Self, GruntError> {
        let slots_root = root_dir.join("workspace").join("pool").join(revision_hex);
        fs::create_dir_all(&slots_root).map_err(|err| {
            GruntError::HostError(anyhow::anyhow!("failed to create pool dir: {err}"))
        })?;

        let mut idle = Vec::new();
        let mut next_slot = 0_usize;

        for entry in fs::read_dir(&slots_root).map_err(|err| {
            GruntError::HostError(anyhow::anyhow!("failed to scan pool dir: {err}"))
        })? {
            let entry = entry
                .map_err(|err| GruntError::HostError(anyhow::anyhow!("pool entry error: {err}")))?;
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }

            let marker = path.join(SLOT_MARKER);
            if !marker.exists() {
                let _ = fs::remove_dir_all(&path);
                continue;
            }

            if let Some(name) = path.file_name().and_then(|n| n.to_str())
                && let Ok(id) = name.parse::<usize>()
            {
                next_slot = next_slot.max(id.saturating_add(1));
            }
            idle.push(path);
        }

        Ok(Self {
            inner: Arc::new(FixedInner {
                slots_root,
                template_dir: template_dir.to_path_buf(),
                idle: Mutex::new(idle),
                next_slot: Mutex::new(next_slot),
                semaphore: Arc::new(Semaphore::new(max_concurrent_builds)),
            }),
        })
    }

    /// Acquire an owned slot.
    pub async fn acquire(&self) -> Result<OwnedSlot, GruntError> {
        let permit = self
            .inner
            .semaphore
            .clone()
            .acquire_owned()
            .await
            .map_err(|err| GruntError::HostError(anyhow::anyhow!("semaphore closed: {err}")))?;

        let slot = if let Some(slot) = self.inner.idle.lock().expect("idle lock").pop() {
            slot
        } else {
            let slot_id = {
                let mut next = self.inner.next_slot.lock().expect("next lock");
                let slot_id = *next;
                *next += 1;
                slot_id
            };
            let slot_path = self.inner.slots_root.join(slot_id.to_string());
            let template_dir = self.inner.template_dir.clone();
            let slot_path_clone = slot_path.clone();
            tokio::task::spawn_blocking(move || initialize_slot(&template_dir, &slot_path_clone))
                .await
                .map_err(|err| {
                    GruntError::HostError(anyhow::anyhow!("spawn_blocking failed: {err}"))
                })??;
            slot_path
        };

        Ok(OwnedSlot {
            path: slot,
            fixed: Some((self.inner.clone(), permit)),
            shared: None,
        })
    }
}

/// Shared-source fallback workspace pool.
#[derive(Debug, Clone)]
pub struct SharedSource {
    lock: Arc<tokio::sync::Mutex<PathBuf>>,
}

impl SharedSource {
    /// Create shared-source mode from the template directory.
    pub fn new(template_dir: PathBuf) -> Self {
        Self {
            lock: Arc::new(tokio::sync::Mutex::new(template_dir)),
        }
    }

    /// Acquire shared source lock.
    pub async fn acquire(&self) -> OwnedSlot {
        let guard = self.lock.clone().lock_owned().await;
        let path = guard.clone();
        OwnedSlot {
            path,
            fixed: None,
            shared: Some(guard),
        }
    }
}

/// RAII workspace slot guard.
pub struct OwnedSlot {
    path: PathBuf,
    fixed: Option<(Arc<FixedInner>, OwnedSemaphorePermit)>,
    shared: Option<OwnedMutexGuard<PathBuf>>,
}

impl std::fmt::Debug for OwnedSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OwnedSlot")
            .field("path", &self.path)
            .finish()
    }
}

impl OwnedSlot {
    /// Slot root path.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for OwnedSlot {
    fn drop(&mut self) {
        scrub_slot(&self.path);

        if let Some((pool, _permit)) = self.fixed.take() {
            pool.idle.lock().expect("idle lock").push(self.path.clone());
        }

        let _ = self.shared.take();
    }
}

fn initialize_slot(template_dir: &Path, slot_path: &Path) -> Result<(), GruntError> {
    if slot_path.exists() {
        fs::remove_dir_all(slot_path).map_err(|err| {
            GruntError::HostError(anyhow::anyhow!("failed to remove stale slot: {err}"))
        })?;
    }

    if let Err(err) = copy_dir_all(template_dir, slot_path) {
        let _ = fs::remove_dir_all(slot_path);
        return Err(GruntError::HostError(anyhow::anyhow!(
            "failed to initialize slot: {err}"
        )));
    }

    write_slot_lib_name(slot_path)?;

    fs::write(slot_path.join(SLOT_MARKER), b"ready").map_err(|err| {
        GruntError::HostError(anyhow::anyhow!("failed to mark slot ready: {err}"))
    })?;

    Ok(())
}

fn copy_dir_all(src: &Path, dst: &Path) -> anyhow::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        if file_type.is_dir() {
            copy_dir_all(&src_path, &dst_path)?;
        } else if file_type.is_file() {
            fs::copy(&src_path, &dst_path)?;
        } else if file_type.is_symlink() {
            let target = fs::read_link(&src_path)?;
            #[cfg(unix)]
            std::os::unix::fs::symlink(target, &dst_path)?;
            #[cfg(windows)]
            {
                if src_path.is_dir() {
                    std::os::windows::fs::symlink_dir(target, &dst_path)?;
                } else {
                    std::os::windows::fs::symlink_file(target, &dst_path)?;
                }
            }
        }
    }
    Ok(())
}

fn write_slot_lib_name(slot_path: &Path) -> Result<(), GruntError> {
    let manifest_path = slot_path.join("Cargo.toml");
    let manifest = fs::read_to_string(&manifest_path).map_err(|err| {
        GruntError::HostError(anyhow::anyhow!(
            "failed to read slot manifest {}: {err}",
            manifest_path.display()
        ))
    })?;

    let mut hasher = Sha256::new();
    hasher.update(slot_path.to_string_lossy().as_bytes());
    let digest: [u8; 32] = hasher.finalize().into();
    let lib_name = format!("grunt_script_{}", hex::encode(&digest[..6]));

    let needle = "[lib]\ncrate-type = [\"cdylib\"]";
    let replacement = format!("[lib]\nname = \"{lib_name}\"\ncrate-type = [\"cdylib\"]");
    let updated = manifest.replacen(needle, &replacement, 1);

    if updated == manifest {
        return Err(GruntError::HostError(anyhow::anyhow!(
            "failed to locate [lib] section in {}",
            manifest_path.display()
        )));
    }

    fs::write(&manifest_path, updated).map_err(|err| {
        GruntError::HostError(anyhow::anyhow!(
            "failed to update slot manifest {}: {err}",
            manifest_path.display()
        ))
    })
}

fn scrub_slot(path: &Path) {
    let script_path = path.join("src/script.rs");
    let _ = fs::remove_file(&script_path);
    if let Some(parent) = script_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(
        &script_path,
        "// script placeholder\n#[grunt_guest::main]\nfn execute() -> Result<(), String> { Ok(()) }\n",
    );
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::tempdir;

    use super::FixedWorkspacePool;

    #[tokio::test]
    async fn acquires_distinct_slots_and_scrubs() {
        let tmp = tempdir().expect("tempdir");
        let template = tmp.path().join("workspace/template");
        fs::create_dir_all(template.join("src")).expect("create src");
        fs::write(
            template.join("Cargo.toml"),
            "[package]\nname = \"grunt-script\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[lib]\ncrate-type = [\"cdylib\"]\n",
        )
        .expect("write cargo");
        fs::write(template.join("src/script.rs"), "fn execute() {}\n").expect("write script");

        let pool = FixedWorkspacePool::new(tmp.path(), &template, "rev", 2).expect("pool");
        let slot_a = pool.acquire().await.expect("slot a");
        let slot_b = pool.acquire().await.expect("slot b");

        assert_ne!(slot_a.path(), slot_b.path());
        let first_manifest =
            fs::read_to_string(slot_a.path().join("Cargo.toml")).expect("read slot a manifest");
        let second_manifest =
            fs::read_to_string(slot_b.path().join("Cargo.toml")).expect("read slot b manifest");
        assert!(first_manifest.contains("name = \"grunt_script_"));
        assert!(second_manifest.contains("name = \"grunt_script_"));
        assert_ne!(first_manifest, second_manifest);

        let slot_path = slot_a.path().to_path_buf();
        drop(slot_a);
        assert!(slot_path.join("src/script.rs").exists());
    }
}
