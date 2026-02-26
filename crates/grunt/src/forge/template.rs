//! Template workspace generation.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::config::{DependencySource, TemplateSpec};
use crate::error::GruntError;

/// Internal WIT world used by Grunt.
pub const GRUNT_RUNTIME_WIT: &str = include_str!("../../wit/grunt-runtime.wit");

#[derive(Debug, Clone)]
pub(crate) struct GeneratedHelper {
    pub label: String,
    pub module_name: String,
    pub relative_path: PathBuf,
    pub source: String,
}

pub(crate) fn generated_helpers(spec: &TemplateSpec) -> Vec<GeneratedHelper> {
    spec.helpers
        .iter()
        .enumerate()
        .map(|(index, helper)| {
            let slug = normalized_helper_label(&helper.label);
            let module_name = format!("__grunt_helper_{index:03}_{slug}");
            let relative_path = PathBuf::from("src").join(format!("{module_name}.rs"));
            GeneratedHelper {
                label: helper.label.clone(),
                module_name,
                relative_path,
                source: helper.source.clone(),
            }
        })
        .collect()
}

pub(crate) fn helper_diagnostic_labels(spec: &TemplateSpec) -> BTreeMap<String, String> {
    generated_helpers(spec)
        .into_iter()
        .map(|helper| {
            (
                helper.relative_path.to_string_lossy().replace('\\', "/"),
                helper.label,
            )
        })
        .collect()
}

fn normalized_helper_label(label: &str) -> String {
    let mut normalized = String::new();
    let mut last_was_underscore = false;
    for ch in label.chars() {
        let mapped = if ch.is_ascii_alphanumeric() {
            ch.to_ascii_lowercase()
        } else {
            '_'
        };
        if mapped == '_' {
            if last_was_underscore {
                continue;
            }
            last_was_underscore = true;
            normalized.push(mapped);
            continue;
        }
        last_was_underscore = false;
        normalized.push(mapped);
    }

    let trimmed = normalized.trim_matches('_');
    if trimmed.is_empty() {
        "helper".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Generate a template workspace at `dest_dir`.
pub fn generate_template(
    spec: &TemplateSpec,
    dest_dir: &Path,
    grunt_guest_path: &Path,
) -> Result<(), GruntError> {
    if dest_dir.exists() {
        fs::remove_dir_all(dest_dir)
            .map_err(|err| GruntError::internal(format!("failed to remove old template: {err}")))?;
    }

    fs::create_dir_all(dest_dir.join("src"))
        .map_err(|err| GruntError::internal(format!("failed to create template src dir: {err}")))?;
    fs::create_dir_all(dest_dir.join("wit"))
        .map_err(|err| GruntError::internal(format!("failed to create template wit dir: {err}")))?;
    fs::create_dir_all(dest_dir.join(".cargo")).map_err(|err| {
        GruntError::internal(format!("failed to create template cargo dir: {err}"))
    })?;

    fs::write(
        dest_dir.join("Cargo.toml"),
        render_cargo_toml(spec, grunt_guest_path),
    )
    .map_err(|err| GruntError::internal(format!("failed to write Cargo.toml: {err}")))?;

    fs::write(dest_dir.join("src/lib.rs"), render_lib_rs(spec))
        .map_err(|err| GruntError::internal(format!("failed to write src/lib.rs: {err}")))?;

    fs::write(dest_dir.join("src/prelude.rs"), render_prelude_rs(spec))
        .map_err(|err| GruntError::internal(format!("failed to write src/prelude.rs: {err}")))?;

    fs::write(
        dest_dir.join("src/script.rs"),
        "// script placeholder\nuse prelude::*;\n\n#[main]\nfn execute() -> Result<(), String> {\n    Ok(())\n}\n",
    )
    .map_err(|err| {
        GruntError::internal(format!("failed to write src/script.rs: {err}"))
    })?;

    fs::write(dest_dir.join("wit/grunt-runtime.wit"), GRUNT_RUNTIME_WIT)
        .map_err(|err| GruntError::internal(format!("failed to write wit file: {err}")))?;

    for helper in generated_helpers(spec) {
        let path = dest_dir.join(&helper.relative_path);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|err| {
                GruntError::internal(format!(
                    "failed to create helper parent dir {}: {err}",
                    parent.display()
                ))
            })?;
        }
        fs::write(&path, &helper.source).map_err(|err| {
            GruntError::internal(format!("failed to write helper {}: {err}", path.display()))
        })?;
    }

    let cargo_config = if spec.compile_policy.threads_disabled {
        "[target.wasm32-wasip2]\nrustflags = [\"-C\", \"target-feature=-atomics\"]\n"
    } else {
        ""
    };
    fs::write(dest_dir.join(".cargo/config.toml"), cargo_config).map_err(|err| {
        GruntError::internal(format!("failed to write .cargo/config.toml: {err}"))
    })?;

    generate_lockfile(dest_dir)
}

fn render_cargo_toml(spec: &TemplateSpec, grunt_guest_path: &Path) -> String {
    let mut out = String::new();
    out.push_str("[package]\n");
    out.push_str("name = \"grunt-script\"\n");
    out.push_str("version = \"0.1.0\"\n");
    out.push_str("edition = \"2024\"\n\n");

    out.push_str("[workspace]\n\n");

    out.push_str("[lib]\ncrate-type = [\"cdylib\"]\n\n");

    out.push_str("[dependencies]\n");
    out.push_str(&format!(
        "grunt-guest = {{ path = \"{}\" }}\n",
        grunt_guest_path.display()
    ));
    out.push_str("wit-bindgen = \"0.53.1\"\n");

    for dep in &spec.dependencies {
        let mut pieces = vec![format!("version = \"{}\"", dep.version)];
        if let Some(fragment) = dep.source.cargo_fragment() {
            pieces.push(fragment);
        }
        if !dep.features.is_empty() {
            let features = dep
                .features
                .iter()
                .map(|feature| format!("\"{feature}\""))
                .collect::<Vec<_>>()
                .join(", ");
            pieces.push(format!("features = [{features}]"));
        }

        if matches!(dep.source, DependencySource::CratesIo) {
            let parts = pieces
                .into_iter()
                .filter(|part| !part.starts_with("path =") && !part.starts_with("git ="))
                .collect::<Vec<_>>()
                .join(", ");
            out.push_str(&format!("{} = {{ {parts} }}\n", dep.name));
        } else {
            let parts = pieces.join(", ");
            out.push_str(&format!("{} = {{ {parts} }}\n", dep.name));
        }
    }

    out.push_str("\n[profile.dev]\nopt-level = 1\ndebug = 1\nlto = false\n");
    if spec.compile_policy.panic_abort {
        out.push_str("panic = \"abort\"\n");
    }

    out
}

fn render_lib_rs(spec: &TemplateSpec) -> String {
    let mut out = String::new();
    out.push_str("pub mod prelude;\n");
    out.push_str("pub use prelude::*;\n\n");

    for module in helper_modules(spec) {
        if module != "script" && module != "prelude" {
            out.push_str(&format!("pub mod {module};\n"));
        }
    }

    out.push_str("mod script {\n");
    out.push_str("    use crate::prelude as prelude;\n");
    out.push_str("    include!(\"script.rs\");\n");
    out.push_str("}\n");
    out
}

fn render_prelude_rs(spec: &TemplateSpec) -> String {
    let mut out = String::new();
    out.push_str("pub use grunt_guest::declare_host_fns;\n");
    out.push_str("pub use grunt_guest::main;\n");

    for dep in &spec.dependencies {
        let dep_name = dep.name.replace('-', "_");
        out.push_str(&format!("pub use {dep_name} as {dep_name};\n"));
    }

    for module in helper_modules(spec) {
        if module != "script" && module != "prelude" {
            out.push_str(&format!("pub use crate::{module}::*;\n"));
        }
    }

    out
}

fn helper_modules(spec: &TemplateSpec) -> BTreeSet<String> {
    generated_helpers(spec)
        .into_iter()
        .map(|helper| helper.module_name)
        .collect()
}

fn generate_lockfile(dest_dir: &Path) -> Result<(), GruntError> {
    let manifest = dest_dir.join("Cargo.toml");
    let output = Command::new("cargo")
        .arg("generate-lockfile")
        .arg("--manifest-path")
        .arg(&manifest)
        .output()
        .map_err(|err| {
            GruntError::internal(format!("failed to run cargo generate-lockfile: {err}"))
        })?;

    if output.status.success() {
        Ok(())
    } else {
        Err(GruntError::internal(format!(
            "cargo generate-lockfile failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )))
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use tempfile::tempdir;

    use crate::config::{CompilePolicy, Dependency, DependencySource, TemplateSpec};

    use super::{generate_template, generated_helpers, normalized_helper_label};

    #[test]
    fn writes_expected_files() {
        let tmp = tempdir().expect("temp dir");
        let grunt_guest_path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../grunt-guest")
            .canonicalize()
            .expect("resolve grunt-guest path");
        let spec = TemplateSpec::builder()
            .dependency(Dependency {
                name: "serde".to_owned(),
                version: "1".to_owned(),
                source: DependencySource::CratesIo,
                features: vec!["derive".to_owned()],
            })
            .dependency(Dependency {
                name: "serde_json".to_owned(),
                version: "1".to_owned(),
                source: DependencySource::CratesIo,
                features: vec![],
            })
            .compile_policy(CompilePolicy::default())
            .helper("helpers", "pub fn helper() -> u32 { 7 }")
            .build();

        generate_template(&spec, tmp.path(), &grunt_guest_path).expect("generate");

        assert!(tmp.path().join("Cargo.toml").exists());
        assert!(tmp.path().join("Cargo.lock").exists());
        assert!(tmp.path().join("src/lib.rs").exists());
        assert!(tmp.path().join("src/prelude.rs").exists());
        assert!(tmp.path().join("wit/grunt-runtime.wit").exists());

        let generated = generated_helpers(&spec);
        assert_eq!(generated.len(), 1);
        assert!(tmp.path().join(&generated[0].relative_path).exists());

        let cargo = fs::read_to_string(tmp.path().join("Cargo.toml")).expect("cargo toml");
        assert!(cargo.contains("serde"));

        let prelude = fs::read_to_string(tmp.path().join("src/prelude.rs")).expect("prelude");
        assert!(prelude.contains("pub use grunt_guest::declare_host_fns;"));
        assert!(prelude.contains("pub use grunt_guest::main;"));
        assert!(prelude.contains("pub use serde as serde;"));
        assert!(prelude.contains("pub use serde_json as serde_json;"));
        assert!(!prelude.contains("pub use serde::*;"));
        assert!(!prelude.contains("pub use serde_json::*;"));
    }

    #[test]
    fn helper_label_normalization_fallbacks() {
        assert_eq!(normalized_helper_label("Demo Surface"), "demo_surface");
        assert_eq!(normalized_helper_label("___"), "helper");
    }
}
