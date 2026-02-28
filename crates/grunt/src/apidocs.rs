//! API documentation generation.

use std::{fs, path::Path, process::Command};

use proc_macro2::Span;
use quote::quote;
use syn::{Attribute, Meta, Visibility, spanned::Spanned};

/// Documentation for a single template dependency.
#[derive(Debug, Clone)]
pub struct DependencyDoc {
    /// Crate name scripts should import (e.g. `grunt_guest`).
    pub crate_name: String,
    /// Cargo package name (e.g. `grunt-guest`).
    pub package_name: String,
    /// Version string.
    pub version: String,
}

/// Assembled API documentation for the script environment.
#[derive(Debug, Clone, Default)]
pub struct ApiDocs {
    /// Entrypoint/macro contract for script authoring.
    pub script_contract: String,
    /// Host function documentation generated from registered host functions.
    pub host_functions: Option<String>,
    /// Direct script-visible dependency crates.
    pub dependencies: Vec<DependencyDoc>,
    /// Unified script-facing API surface extracted from helper modules.
    pub script_surface: Option<String>,
}

impl ApiDocs {
    /// Render the documentation as a single markdown string for LLM consumption.
    pub fn render(&self) -> String {
        let mut out = String::from("# Script API Documentation\n");

        if !self.script_contract.is_empty() {
            out.push_str("\n## Script Contract\n\n");
            out.push_str("```rust\n");
            out.push_str(self.script_contract.trim_end());
            out.push_str("\n```\n");
        }

        let mut script_api_parts = Vec::new();
        if let Some(host) = &self.host_functions {
            if !host.trim().is_empty() {
                script_api_parts.push(host.trim_end());
            }
        }
        if let Some(surface) = &self.script_surface {
            if !surface.trim().is_empty() {
                script_api_parts.push(surface.trim_end());
            }
        }
        if !script_api_parts.is_empty() {
            out.push_str("\n## Script API\n\n");
            out.push_str("```rust\n");
            out.push_str(&script_api_parts.join("\n\n"));
            out.push_str("\n```\n");
        }

        if !self.dependencies.is_empty() {
            out.push_str("\n## Available Crates\n");
            for dep in &self.dependencies {
                if dep.crate_name == dep.package_name {
                    out.push_str(&format!("\n- `{}` `{}`\n", dep.crate_name, dep.version));
                } else {
                    out.push_str(&format!(
                        "\n- `{}` (package `{}`) `{}`\n",
                        dep.crate_name, dep.package_name, dep.version
                    ));
                }
            }
        }

        out
    }
}

/// Script-surface extraction errors.
#[derive(Debug, thiserror::Error)]
pub enum ScriptSurfaceError {
    /// Failed to create or write temporary package files.
    #[error("failed to prepare temporary package: {0}")]
    TempPackage(String),
    /// Failed to launch ruskel.
    #[error("failed to run ruskel: {0}")]
    RuskelLaunch(String),
    /// Ruskel returned a non-zero exit status.
    #[error("ruskel failed: {0}")]
    RuskelFailed(String),
    /// Ruskel output could not be decoded as UTF-8.
    #[error("ruskel output was not utf-8: {0}")]
    Utf8(String),
    /// Failed to parse Ruskel output.
    #[error("failed to parse ruskel output: {0}")]
    Parse(String),
}

/// Render one unified script surface by running Ruskel over a generated prelude package.
pub fn render_script_surface_from_prelude_source(
    prelude_source: &str,
) -> Result<Option<String>, ScriptSurfaceError> {
    let temp_dir = tempfile::tempdir()
        .map_err(|error| ScriptSurfaceError::TempPackage(format!("create temp dir: {error}")))?;
    write_prelude_package(temp_dir.path(), prelude_source)?;
    render_script_surface_from_package_dir(temp_dir.path())
}

/// Render one unified script surface by running Ruskel over an existing package directory.
pub fn render_script_surface_from_package_dir(
    package_dir: &Path,
) -> Result<Option<String>, ScriptSurfaceError> {
    let rendered = run_ruskel(package_dir)?;
    unified_script_surface_from_ruskel(&rendered)
        .map_err(|error| ScriptSurfaceError::Parse(error.to_string()))
}

/// Write one generated package used for Ruskel extraction.
fn write_prelude_package(
    package_dir: &Path,
    prelude_source: &str,
) -> Result<(), ScriptSurfaceError> {
    fs::create_dir_all(package_dir.join("src"))
        .map_err(|error| ScriptSurfaceError::TempPackage(format!("create src dir: {error}")))?;
    fs::write(package_dir.join("Cargo.toml"), generated_manifest())
        .map_err(|error| ScriptSurfaceError::TempPackage(format!("write Cargo.toml: {error}")))?;
    fs::write(package_dir.join("src/lib.rs"), generated_lib_rs())
        .map_err(|error| ScriptSurfaceError::TempPackage(format!("write src/lib.rs: {error}")))?;
    fs::write(package_dir.join("src/prelude.rs"), prelude_source).map_err(|error| {
        ScriptSurfaceError::TempPackage(format!("write src/prelude.rs: {error}"))
    })?;
    Ok(())
}

/// Return generated `Cargo.toml` content for temporary prelude packages.
fn generated_manifest() -> &'static str {
    r#"[package]
name = "grunt_surface"
version = "0.0.0"
edition = "2024"

[lib]
path = "src/lib.rs"

[dependencies]
serde = { version = "1", features = ["derive"] }
"#
}

/// Return generated `src/lib.rs` content for temporary prelude packages.
fn generated_lib_rs() -> &'static str {
    "pub mod prelude;\npub use prelude::*;\n"
}

/// Run Ruskel and return raw skeleton output.
fn run_ruskel(package_dir: &Path) -> Result<String, ScriptSurfaceError> {
    let output = Command::new("ruskel")
        .arg("--offline")
        .arg("--no-frontmatter")
        .arg("--color")
        .arg("never")
        .arg(package_dir)
        .output()
        .map_err(|error| ScriptSurfaceError::RuskelLaunch(error.to_string()))?;

    if !output.status.success() {
        return Err(ScriptSurfaceError::RuskelFailed(
            String::from_utf8_lossy(&output.stderr).to_string(),
        ));
    }

    String::from_utf8(output.stdout).map_err(|error| ScriptSurfaceError::Utf8(error.to_string()))
}

/// Extract a single script-facing API surface from Ruskel output.
///
/// Ruskel renders a root module per crate. This keeps only visible, non-module items from
/// that root module to avoid exposing helper file/module names.
pub fn unified_script_surface_from_ruskel(ruskel_output: &str) -> syn::Result<Option<String>> {
    let file: syn::File = syn::parse_str(ruskel_output)?;
    let source_lines = ruskel_output.lines().collect::<Vec<_>>();

    let root_module = file.items.iter().find_map(|item| match item {
        syn::Item::Mod(module) => Some(module),
        _ => None,
    });
    let Some(root_module) = root_module else {
        return Ok(None);
    };
    let Some((_, items)) = &root_module.content else {
        return Ok(None);
    };

    let mut rendered = Vec::new();
    for item in items {
        if matches!(item, syn::Item::Mod(_)) || !item_is_visible(item) {
            continue;
        }
        if item_has_doc_hidden(item) {
            continue;
        }
        if let syn::Item::Use(item_use) = item {
            if use_tree_mentions_ident(&item_use.tree, "grunt_guest") {
                continue;
            }
        }
        if let Some(snippet) = item_source(item, &source_lines) {
            let snippet = sanitize_script_item_snippet(&snippet);
            if !snippet.trim().is_empty() {
                rendered.push(snippet);
            }
        } else {
            let snippet = sanitize_script_item_snippet(&quote!(#item).to_string());
            if !snippet.trim().is_empty() {
                rendered.push(snippet);
            }
        }
    }

    if rendered.is_empty() {
        Ok(None)
    } else {
        Ok(Some(rendered.join("\n\n")))
    }
}

fn is_doc_hidden(attrs: &[Attribute]) -> bool {
    attrs.iter().any(|attr| {
        if !attr.path().is_ident("doc") {
            return false;
        }
        let Meta::List(list) = &attr.meta else {
            return false;
        };
        let mut hidden = false;
        let _ = list.parse_nested_meta(|meta| {
            if meta.path.is_ident("hidden") {
                hidden = true;
            }
            Ok(())
        });
        hidden
    })
}

fn item_is_visible(item: &syn::Item) -> bool {
    match item {
        syn::Item::Const(item) => matches!(item.vis, Visibility::Public(_)),
        syn::Item::Enum(item) => matches!(item.vis, Visibility::Public(_)),
        syn::Item::ExternCrate(item) => matches!(item.vis, Visibility::Public(_)),
        syn::Item::Fn(item) => matches!(item.vis, Visibility::Public(_)),
        syn::Item::Static(item) => matches!(item.vis, Visibility::Public(_)),
        syn::Item::Struct(item) => matches!(item.vis, Visibility::Public(_)),
        syn::Item::Trait(item) => matches!(item.vis, Visibility::Public(_)),
        syn::Item::TraitAlias(item) => matches!(item.vis, Visibility::Public(_)),
        syn::Item::Type(item) => matches!(item.vis, Visibility::Public(_)),
        syn::Item::Union(item) => matches!(item.vis, Visibility::Public(_)),
        syn::Item::Use(item) => matches!(item.vis, Visibility::Public(_)),
        syn::Item::Impl(_) => true,
        _ => false,
    }
}

fn item_has_doc_hidden(item: &syn::Item) -> bool {
    match item {
        syn::Item::Const(item) => is_doc_hidden(&item.attrs),
        syn::Item::Enum(item) => is_doc_hidden(&item.attrs),
        syn::Item::ExternCrate(item) => is_doc_hidden(&item.attrs),
        syn::Item::Fn(item) => is_doc_hidden(&item.attrs),
        syn::Item::Impl(item) => is_doc_hidden(&item.attrs),
        syn::Item::Static(item) => is_doc_hidden(&item.attrs),
        syn::Item::Struct(item) => is_doc_hidden(&item.attrs),
        syn::Item::Trait(item) => is_doc_hidden(&item.attrs),
        syn::Item::TraitAlias(item) => is_doc_hidden(&item.attrs),
        syn::Item::Type(item) => is_doc_hidden(&item.attrs),
        syn::Item::Union(item) => is_doc_hidden(&item.attrs),
        syn::Item::Use(item) => is_doc_hidden(&item.attrs),
        _ => false,
    }
}

fn use_tree_mentions_ident(tree: &syn::UseTree, ident: &str) -> bool {
    match tree {
        syn::UseTree::Path(path) => {
            path.ident == ident || use_tree_mentions_ident(&path.tree, ident)
        }
        syn::UseTree::Name(name) => name.ident == ident,
        syn::UseTree::Rename(rename) => rename.ident == ident || rename.rename == ident,
        syn::UseTree::Group(group) => group
            .items
            .iter()
            .any(|item| use_tree_mentions_ident(item, ident)),
        syn::UseTree::Glob(_) => false,
    }
}

fn item_source(item: &syn::Item, source_lines: &[&str]) -> Option<String> {
    let span = item.span();
    span_source(span, source_lines)
}

fn span_source(span: Span, source_lines: &[&str]) -> Option<String> {
    let start = span.start().line;
    let end = span.end().line;
    if start == 0 || end == 0 || start > end || end > source_lines.len() {
        return None;
    }
    let lines = &source_lines[start - 1..end];
    let indent = lines
        .iter()
        .filter(|line| !line.trim().is_empty())
        .map(|line| line.chars().take_while(|ch| ch.is_whitespace()).count())
        .min()
        .unwrap_or(0);

    let snippet = lines
        .iter()
        .map(|line| line.chars().skip(indent).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    Some(snippet.trim_end().to_owned())
}

fn sanitize_script_item_snippet(snippet: &str) -> String {
    let mut cleaned = Vec::new();
    let mut skipping_attr = false;
    for line in snippet.lines() {
        let trimmed = line.trim_start();
        if skipping_attr {
            if trimmed.ends_with(']') {
                skipping_attr = false;
            }
            continue;
        }
        if trimmed.starts_with("#[") && !trimmed.starts_with("#[doc") {
            skipping_attr = !trimmed.ends_with(']');
            continue;
        }
        cleaned.push(line);
    }
    cleaned.join("\n").trim_end().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_empty_produces_header() {
        let docs = ApiDocs::default();
        let rendered = docs.render();
        assert!(rendered.contains("# Script API Documentation"));
    }

    #[test]
    fn render_host_functions_included() {
        let docs = ApiDocs {
            host_functions: Some("fn ping() -> Result<(), String>;".into()),
            ..Default::default()
        };
        let rendered = docs.render();
        assert!(rendered.contains("## Script API"));
        assert!(rendered.contains("fn ping() -> Result<(), String>;"));
    }

    #[test]
    fn render_script_contract_included() {
        let docs = ApiDocs {
            script_contract: "#[main]\nfn execute() -> Result<(), String> { Ok(()) }".into(),
            ..Default::default()
        };
        let rendered = docs.render();
        assert!(rendered.contains("## Script Contract"));
        assert!(rendered.contains("#[main]"));
    }

    #[test]
    fn render_dependency_included() {
        let docs = ApiDocs {
            dependencies: vec![DependencyDoc {
                crate_name: "serde".into(),
                package_name: "serde".into(),
                version: "1.0.0".into(),
            }],
            ..Default::default()
        };
        let rendered = docs.render();
        assert!(rendered.contains("## Available Crates"));
        assert!(rendered.contains("- `serde` `1.0.0`"));
    }

    #[test]
    fn render_script_surface_included() {
        let docs = ApiDocs {
            script_surface: Some("pub fn helper() -> u32 {};".into()),
            ..Default::default()
        };
        let rendered = docs.render();
        assert!(rendered.contains("## Script API"));
        assert!(rendered.contains("pub fn helper() -> u32 {};"));
    }

    #[test]
    fn unified_script_surface_omits_module_names() {
        let ruskel = r#"pub mod grunt_script {
    pub mod prelude {
        pub use itoa;
        pub fn canonicalize_label(raw: &str) -> String {}
    }

    pub mod demo_surface {
        pub fn canonicalize_label(raw: &str) -> String {}
    }

    pub use itoa;
    pub fn canonicalize_label(raw: &str) -> String {}
}"#;

        let unified = unified_script_surface_from_ruskel(ruskel)
            .expect("surface")
            .expect("some");
        assert!(unified.contains("pub use itoa;"));
        assert!(unified.contains("pub fn canonicalize_label"));
        assert!(!unified.contains("pub mod prelude"));
        assert!(!unified.contains("pub mod demo_surface"));
    }

    #[test]
    fn unified_script_surface_omits_internal_grunt_guest_use() {
        let ruskel = r#"pub mod grunt_script {
    pub use grunt_guest::main;
    pub use itoa;
}"#;

        let unified = unified_script_surface_from_ruskel(ruskel)
            .expect("surface")
            .expect("some");
        assert!(!unified.contains("grunt_guest"));
        assert!(unified.contains("pub use itoa;"));
    }

    #[test]
    fn unified_script_surface_omits_doc_hidden_items() {
        let ruskel = r#"pub mod grunt_script {
    #[doc(hidden)]
    pub fn hidden_helper() -> u64 {}

    pub fn visible_helper() -> u64 {}
}"#;

        let unified = unified_script_surface_from_ruskel(ruskel)
            .expect("surface")
            .expect("some");
        assert!(!unified.contains("hidden_helper"));
        assert!(unified.contains("visible_helper"));
    }

    #[test]
    fn unified_script_surface_strips_non_doc_attributes() {
        let ruskel = r#"pub mod grunt_script {
    #[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
    pub struct DemoRequest {
        pub value: u64,
    }
}"#;

        let unified = unified_script_surface_from_ruskel(ruskel)
            .expect("surface")
            .expect("some");
        assert!(unified.contains("pub struct DemoRequest"));
        assert!(!unified.contains("derive"));
        assert!(!unified.contains("serde"));
    }

    #[test]
    fn render_surface_from_prelude_source_strips_function_bodies() {
        let source = r#"
pub struct Demo {
    pub id: i64,
}

pub fn helper(value: i64) -> i64 {
    value + 1
}
"#;
        let surface = render_script_surface_from_prelude_source(source)
            .expect("surface")
            .expect("some");
        assert!(surface.contains("pub fn helper(value: i64) -> i64 {}"));
        assert!(!surface.contains("value + 1"));
    }
}
