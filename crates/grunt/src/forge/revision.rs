//! Template revision hashing.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::config::{DependencySource, GruntConfig};
use crate::error::GruntError;

/// Compute the deterministic template revision digest.
pub fn compute<S>(config: &GruntConfig<S>, rustc_version: &str) -> Result<[u8; 32], GruntError> {
    let mut hasher = Sha256::new();

    feed_str(&mut hasher, env!("CARGO_PKG_VERSION"));
    feed_str(&mut hasher, rustc_version);

    let mut deps: Vec<_> = config.template.dependencies.iter().collect();
    deps.sort_by(|a, b| a.name.cmp(&b.name));
    for dep in deps {
        feed_str(&mut hasher, &dep.name);
        feed_str(&mut hasher, &dep.version);
        feed_str(&mut hasher, dep.source.source_tag());
        for feature in &dep.features {
            feed_str(&mut hasher, feature);
        }

        if let DependencySource::Path { path } = &dep.source {
            let fingerprint = fingerprint_path_dependency(path)?;
            feed_bytes(&mut hasher, &fingerprint);
        }
    }

    let policy = &config.template.compile_policy;
    feed_bytes(&mut hasher, &[policy.forbid_unsafe as u8]);
    feed_bytes(&mut hasher, &[policy.panic_abort as u8]);
    feed_bytes(&mut hasher, &[policy.threads_disabled as u8]);
    feed_bytes(&mut hasher, &policy.max_artifact_bytes.to_le_bytes());
    for banned in &policy.banned_macros {
        feed_str(&mut hasher, banned);
    }

    let mut helpers: Vec<_> = config.template.helpers_src.iter().collect();
    helpers.sort_by(|(a, _), (b, _)| a.cmp(b));
    for (path, content) in helpers {
        feed_str(&mut hasher, &path.display().to_string());
        feed_str(&mut hasher, content);
    }

    Ok(hasher.finalize().into())
}

/// Encode revision bytes to lowercase hex.
pub fn to_hex(revision: &[u8; 32]) -> String {
    hex::encode(revision)
}

fn feed_str(hasher: &mut Sha256, value: &str) {
    feed_bytes(hasher, value.as_bytes());
}

fn feed_bytes(hasher: &mut Sha256, value: &[u8]) {
    hasher.update((value.len() as u64).to_le_bytes());
    hasher.update(value);
}

fn fingerprint_path_dependency(path: &Path) -> Result<[u8; 32], GruntError> {
    let mut files = Vec::new();
    let mut visited = BTreeSet::new();
    collect_files(path, &mut visited, &mut files)?;
    files.sort();

    let mut hasher = Sha256::new();
    for file in files {
        let content = fs::read(&file)
            .map_err(|e| GruntError::internal(format!("failed to read {}: {e}", file.display())))?;
        let mut entry = Sha256::new();
        entry.update(file.to_string_lossy().as_bytes());
        entry.update(&content);
        let entry_bytes: [u8; 32] = entry.finalize().into();
        hasher.update(entry_bytes);
    }

    Ok(hasher.finalize().into())
}

fn collect_files(
    path: &Path,
    visited_dirs: &mut BTreeSet<PathBuf>,
    out: &mut Vec<PathBuf>,
) -> Result<(), GruntError> {
    let canonical = path.canonicalize().map_err(|e| {
        GruntError::internal(format!("failed to canonicalize {}: {e}", path.display()))
    })?;
    let metadata = fs::metadata(&canonical).map_err(|e| {
        GruntError::internal(format!("failed to stat {}: {e}", canonical.display()))
    })?;
    if metadata.is_file() {
        out.push(canonical);
        return Ok(());
    }

    if !visited_dirs.insert(canonical.clone()) {
        return Ok(());
    }

    for entry in fs::read_dir(&canonical).map_err(|e| {
        GruntError::internal(format!("failed to read dir {}: {e}", canonical.display()))
    })? {
        let entry = entry.map_err(|e| {
            GruntError::internal(format!("dir entry error in {}: {e}", canonical.display()))
        })?;
        let child = entry.path();

        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str == "target" || name_str == ".git" {
            continue;
        }

        if fs::metadata(&child)
            .map_err(|e| GruntError::internal(format!("failed to stat {}: {e}", child.display())))?
            .is_dir()
        {
            collect_files(&child, visited_dirs, out)?;
        } else {
            out.push(child.canonicalize().map_err(|e| {
                GruntError::internal(format!("failed to canonicalize {}: {e}", child.display()))
            })?);
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use crate::config::{CompilePolicy, Dependency, DependencySource, GruntConfig, TemplateSpec};

    use super::compute;

    fn config() -> GruntConfig<()> {
        let mut helpers = std::collections::HashMap::new();
        helpers.insert(PathBuf::from("src/helpers.rs"), "pub fn a() {}".to_owned());

        GruntConfig::new(
            PathBuf::from("."),
            TemplateSpec {
                dependencies: vec![Dependency {
                    name: "serde".to_owned(),
                    version: "1".to_owned(),
                    source: DependencySource::CratesIo,
                    features: vec!["derive".to_owned()],
                }],
                helpers_src: helpers,
                compile_policy: CompilePolicy::default(),
            },
            Box::new(()),
        )
    }

    #[test]
    fn stable_hash() {
        let cfg = config();
        let a = compute(&cfg, "rustc 1").expect("hash");
        let b = compute(&cfg, "rustc 1").expect("hash");
        assert_eq!(a, b);
    }

    #[test]
    fn helper_changes_hash() {
        let mut cfg = config();
        let a = compute(&cfg, "rustc 1").expect("hash");
        cfg.template
            .helpers_src
            .insert(PathBuf::from("src/helpers.rs"), "changed".to_owned());
        let b = compute(&cfg, "rustc 1").expect("hash");
        assert_ne!(a, b);
    }

    #[test]
    fn policy_changes_hash() {
        let mut cfg = config();
        let a = compute(&cfg, "rustc 1").expect("hash");
        cfg.template.compile_policy.forbid_unsafe = false;
        let b = compute(&cfg, "rustc 1").expect("hash");
        assert_ne!(a, b);
    }
}
