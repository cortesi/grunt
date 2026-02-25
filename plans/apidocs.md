# API Documentation Generation

> **For Claude:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan
> task-by-task.

**Goal:** Add `Grunt::api_docs()` that generates a single, LLM-ready string documenting the full
script environment: host functions, available crate APIs (via libruskel), and helper file contents.

**Architecture:** A new `apidocs` module owns the `ApiDocs` struct and rendering logic. The
`HostApi` trait gains an optional `api_docs()` method that integrators override to document their
host functions. `Grunt::api_docs()` assembles the pieces by calling libruskel on each template
dependency and collecting helper source. Everything returns `anyhow::Result<ApiDocs>` to keep
doc-generation failures separate from execution failures.

**Tech Stack:** libruskel 0.0.11 (path dep: `/Users/cortesi/git/public/ruskel/crates/libruskel`),
tokio::task::spawn_blocking for the blocking ruskel calls, existing `Arc<GruntConfig<S>>` stored in
`RuntimeState`.

**Key decisions:**
- `HostApi::api_docs() -> Option<String>` - default `None`. Integrators return a string in any
  format useful to LLMs; the recommended format is a commented `declare_host_fns!` block.
- `ApiDocs { host_functions, dependencies, helpers }` with a `render() -> String` method that
  produces a single markdown document.
- Return `anyhow::Result<ApiDocs>` from `Grunt::api_docs()` — not `GruntError` — since
  doc-generation is a distinct concern from script execution.
- libruskel added as a regular (not optional) dependency via local path. Since grunt already
  mandates nightly-compiled WASM tooling in the environment, nightly-at-runtime for ruskel is
  acceptable.
- For `CratesIo` deps: ruskel target is `"name@version"` — cargo cache is already warm from the
  startup `cargo fetch`.
- For `Path` deps: ruskel target is the path string.
- For `Git` deps: emit a comment noting that git dependencies cannot be rendered; include crate
  name only.

---

## 1. Add `libruskel` dependency

`cargo fetch` already runs at `Grunt::new()` so crates.io deps are warm in the cargo cache.
libruskel runs `cargo +nightly doc --output-format json` internally (blocking). Requires the
nightly toolchain and `rust-docs-json` component.

**Files:**
- Modify: `Cargo.toml` (workspace)
- Modify: `crates/grunt/Cargo.toml`

### 1. Add workspace dependency

In `Cargo.toml` `[workspace.dependencies]` section add:

```toml
libruskel = { path = "/Users/cortesi/git/public/ruskel/crates/libruskel" }
```

### 2. Add to grunt crate

In `crates/grunt/Cargo.toml` `[dependencies]` section add:

```toml
libruskel.workspace = true
```

### 3. Verify it compiles

```bash
cargo check -p grunt
```
Expected: no errors (libruskel imports compile cleanly).

---

## 2. Add `HostApi::api_docs()` method

Integrators can optionally provide host function documentation. The recommended format is a
`grunt_guest::declare_host_fns!` block with doc comments above each function. The default `None`
means "no host function docs" (e.g. the no-op `impl HostApi<S> for ()`).

**Files:**
- Modify: `crates/grunt/src/host.rs`

### 1. Write a failing test

Add to the `#[cfg(test)]` block in `host.rs`:

```rust
#[test]
fn host_api_docs_default_is_none() {
    let api: Box<dyn HostApi<()>> = Box::new(());
    assert!(api.api_docs().is_none());
}

struct DocHostApi;
impl HostApi<()> for DocHostApi {
    fn register(&self, _: &mut HostRegistry<()>)
        -> Result<(), Box<dyn std::error::Error + Send + Sync>>
    {
        Ok(())
    }
    fn api_docs(&self) -> Option<String> {
        Some("grunt_guest::declare_host_fns! { fn ping() -> Result<(), String>; }".into())
    }
}

#[test]
fn host_api_docs_can_be_overridden() {
    let api: Box<dyn HostApi<()>> = Box::new(DocHostApi);
    assert!(api.api_docs().is_some());
}
```

### 2. Run tests to verify they fail

```bash
cargo test -p grunt --lib host
```
Expected: `host_api_docs_default_is_none` and `host_api_docs_can_be_overridden` fail to compile
(method doesn't exist yet).

### 3. Add `api_docs()` to `HostApi` trait

In `host.rs`, update the trait definition:

```rust
/// Integrator extension trait for host registration.
pub trait HostApi<S>: Send + Sync {
    /// Register host functions in the provided registry.
    fn register(
        &self,
        registry: &mut HostRegistry<S>,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>>;

    /// Documentation for host functions exposed to scripts.
    ///
    /// Return a string describing the host functions available to scripts. The recommended
    /// format is a `grunt_guest::declare_host_fns!` block with doc comments:
    ///
    /// ```text
    /// grunt_guest::declare_host_fns! {
    ///     /// Fetch a user by ID. Returns the user or an error message.
    ///     fn get_user(id: u64) -> Result<User, String>;
    /// }
    /// ```
    ///
    /// Any format useful to LLMs is acceptable; this string is embedded verbatim in
    /// the API documentation returned by [`Grunt::api_docs`].
    fn api_docs(&self) -> Option<String> {
        None
    }
}
```

The `impl HostApi<S> for ()` already inherits the default — no change needed.

### 4. Run tests to verify they pass

```bash
cargo test -p grunt --lib host
```
Expected: both new tests pass.

---

## 3. Create `src/apidocs.rs`

This module owns `ApiDocs`, `DependencyDoc`, `HelperDoc`, and the rendering logic. Ruskel calls
happen here via `spawn_blocking`.

**Files:**
- Create: `crates/grunt/src/apidocs.rs`
- Modify: `crates/grunt/src/lib.rs` (declare module, re-export `ApiDocs`)

### 1. Write a failing test first

Add to `crates/grunt/src/lib.rs` temporarily to confirm the types don't exist yet:

```rust
// (just confirms compilation fails without the module — remove after step 4)
```

Actually: since the module doesn't exist yet, any test referencing `ApiDocs` will fail to compile.
Write the test at the top of the new file with a `#[cfg(test)]` block before adding the impl.

### 2. Write a failing unit test (in the new file)

Create `crates/grunt/src/apidocs.rs` with:

```rust
//! API documentation generation.

/// Documentation for a single template dependency.
#[derive(Debug, Clone)]
pub struct DependencyDoc {
    /// Crate name.
    pub name: String,
    /// Version string.
    pub version: String,
    /// Ruskel-rendered API skeleton, or an explanatory note if rendering failed.
    pub skeleton: String,
}

/// Documentation for a helper source file.
#[derive(Debug, Clone)]
pub struct HelperDoc {
    /// Filename (e.g. `"prelude.rs"`).
    pub filename: String,
    /// Raw source content.
    pub source: String,
}

/// Assembled API documentation for the script environment.
#[derive(Debug, Clone, Default)]
pub struct ApiDocs {
    /// Host function documentation from [`crate::HostApi::api_docs`], if provided.
    pub host_functions: Option<String>,
    /// API skeletons for each template dependency.
    pub dependencies: Vec<DependencyDoc>,
    /// Helper source files available to scripts.
    pub helpers: Vec<HelperDoc>,
}

impl ApiDocs {
    /// Render the documentation as a single markdown string for LLM consumption.
    pub fn render(&self) -> String {
        todo!()
    }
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
            host_functions: Some("declare_host_fns! { fn ping() -> Result<(), String>; }".into()),
            ..Default::default()
        };
        let rendered = docs.render();
        assert!(rendered.contains("## Host Functions"));
        assert!(rendered.contains("declare_host_fns!"));
    }

    #[test]
    fn render_dependency_included() {
        let docs = ApiDocs {
            dependencies: vec![DependencyDoc {
                name: "serde".into(),
                version: "1.0.0".into(),
                skeleton: "pub trait Serialize {}".into(),
            }],
            ..Default::default()
        };
        let rendered = docs.render();
        assert!(rendered.contains("## Available Crates"));
        assert!(rendered.contains("### serde (1.0.0)"));
        assert!(rendered.contains("pub trait Serialize {}"));
    }

    #[test]
    fn render_helper_included() {
        let docs = ApiDocs {
            helpers: vec![HelperDoc {
                filename: "prelude.rs".into(),
                source: "pub use serde::*;".into(),
            }],
            ..Default::default()
        };
        let rendered = docs.render();
        assert!(rendered.contains("## Helper Modules"));
        assert!(rendered.contains("### prelude.rs"));
        assert!(rendered.contains("pub use serde::*;"));
    }
}
```

### 3. Run tests to verify they fail

```bash
cargo test -p grunt --lib apidocs
```
Expected: `render_empty_produces_header` panics with `not yet implemented`.

### 4. Implement `ApiDocs::render()`

Replace the `todo!()`:

```rust
impl ApiDocs {
    /// Render the documentation as a single markdown string for LLM consumption.
    pub fn render(&self) -> String {
        let mut out = String::from("# Script API Documentation\n");

        if let Some(host) = &self.host_functions {
            out.push_str("\n## Host Functions\n\n");
            out.push_str("```rust\n");
            out.push_str(host);
            out.push_str("\n```\n");
        }

        if !self.dependencies.is_empty() {
            out.push_str("\n## Available Crates\n");
            for dep in &self.dependencies {
                out.push_str(&format!("\n### {} ({})\n\n", dep.name, dep.version));
                out.push_str("```rust\n");
                out.push_str(&dep.skeleton);
                out.push_str("\n```\n");
            }
        }

        if !self.helpers.is_empty() {
            out.push_str("\n## Helper Modules\n");
            for helper in &self.helpers {
                out.push_str(&format!("\n### {}\n\n", helper.filename));
                out.push_str("```rust\n");
                out.push_str(&helper.source);
                out.push_str("\n```\n");
            }
        }

        out
    }
}
```

### 5. Run tests to verify they pass

```bash
cargo test -p grunt --lib apidocs
```
Expected: all four tests pass.

### 6. Declare module and re-export

In `crates/grunt/src/lib.rs`:
- Add `pub(crate) mod apidocs;` alongside the other module declarations
- Add `pub use apidocs::ApiDocs;` to the `pub use` block

### 7. Verify clean compile

```bash
cargo check -p grunt
```
Expected: no errors, no warnings.

---

## 4. Add `Grunt::api_docs()`

This is the main integration point. It gathers all three components (host docs, dependency
skeletons, helpers) and returns an `ApiDocs`. Ruskel calls are blocking — wrap each in
`spawn_blocking`.

**Files:**
- Modify: `crates/grunt/src/runtime.rs`

### 1. Write a failing test

The integration test needs a real `Grunt` instance; add a unit test that verifies the method
exists and compiles, using a mock setup. Put it in `runtime.rs`'s `#[cfg(test)]` block:

```rust
// Verifies api_docs() exists and returns Ok (with an empty config, deps list is empty
// so no ruskel calls are made).
// NOTE: This is a compile-time check; real integration is in tests/api_docs.rs (Stage 5).
```

For now, just confirm the method compiles by adding it and doing `cargo check`.

### 2. Add the method to `Grunt<S>`

In `runtime.rs`, add after `cache_stats()`:

```rust
/// Generate API documentation for the script environment.
///
/// Returns an [`ApiDocs`] containing:
/// - Host function documentation from [`HostApi::api_docs`] if provided.
/// - Ruskel-rendered API skeletons for each template dependency.
/// - Helper source files from [`TemplateSpec::helpers_src`].
///
/// Requires the nightly Rust toolchain and `rust-docs-json` component for dependency
/// rendering. If ruskel fails to render a dependency, a diagnostic note is included
/// in the skeleton field rather than returning an error.
///
/// Git dependencies are not rendered; a note is emitted instead.
pub async fn api_docs(&self) -> anyhow::Result<crate::apidocs::ApiDocs> {
    use crate::apidocs::{ApiDocs, DependencyDoc, HelperDoc};
    use crate::config::DependencySource;

    let host_functions = self.runtime.config.host.api_docs();

    let deps = self.runtime.config.template.dependencies.clone();
    let dependencies = tokio::task::spawn_blocking(move || {
        let ruskel = libruskel::Ruskel::new()
            .with_silent(true)
            .with_frontmatter(false);

        let mut docs = Vec::new();
        for dep in &deps {
            let skeleton = match &dep.source {
                DependencySource::CratesIo => {
                    let target = format!("{}@{}", dep.name, dep.version);
                    ruskel
                        .render(&target, false, false, dep.features.clone(), false)
                        .unwrap_or_else(|err| {
                            format!("// Could not render {}: {err}", dep.name)
                        })
                }
                DependencySource::Path { path } => {
                    let target = path.to_string_lossy().into_owned();
                    ruskel
                        .render(&target, false, false, dep.features.clone(), false)
                        .unwrap_or_else(|err| {
                            format!("// Could not render {}: {err}", dep.name)
                        })
                }
                DependencySource::Git { url, .. } => {
                    format!(
                        "// Git dependency '{}' from {} cannot be rendered automatically.",
                        dep.name, url
                    )
                }
            };
            docs.push(DependencyDoc {
                name: dep.name.clone(),
                version: dep.version.clone(),
                skeleton,
            });
        }
        docs
    })
    .await?;

    let helpers = self
        .runtime
        .config
        .template
        .helpers_src
        .iter()
        .map(|(path, src)| HelperDoc {
            filename: path.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.to_string_lossy().into_owned()),
            source: src.clone(),
        })
        .collect();

    Ok(ApiDocs {
        host_functions,
        dependencies,
        helpers,
    })
}
```

Also add to the imports at the top of `runtime.rs`:
```rust
use libruskel;
```

### 3. Check it compiles

```bash
cargo check -p grunt
```
Expected: no errors.

### 4. Run existing tests

```bash
cargo test -p grunt --lib
```
Expected: all existing tests pass, no regressions.

---

## 5. Integration test

A lightweight integration test that exercises `api_docs()` end-to-end with a real `Grunt`
instance and a few real dependencies. This test requires network access (first run) and the
nightly toolchain. Mark with `#[ignore]` so it's skipped in CI unless explicitly requested.

**Files:**
- Create: `crates/grunt/tests/api_docs.rs`

### 1. Write the test

```rust
//! Integration test for Grunt::api_docs().

use std::path::PathBuf;
use grunt::{Dependency, DependencySource, GruntConfig, Grunt, TemplateSpec};

#[tokio::test]
#[ignore = "requires nightly toolchain and network access"]
async fn api_docs_renders_crates_io_dep() {
    let tmp = tempfile::tempdir().unwrap();
    let template = TemplateSpec {
        dependencies: vec![Dependency {
            name: "serde".into(),
            version: "1.0".into(),
            source: DependencySource::CratesIo,
            features: vec!["derive".into()],
        }],
        ..Default::default()
    };
    let config = GruntConfig::<()>::new(tmp.path().to_path_buf(), template, Box::new(()));
    let grunt = Grunt::new(config).await.expect("grunt init");

    let docs = grunt.api_docs().await.expect("api_docs");
    let rendered = docs.render();

    assert!(rendered.contains("# Script API Documentation"));
    assert!(rendered.contains("### serde"));
    // ruskel should render at least one public item from serde
    assert!(rendered.len() > 500);
}

#[tokio::test]
#[ignore = "requires nightly toolchain and network access"]
async fn api_docs_includes_host_docs_and_helpers() {
    use grunt::{HostApi, HostRegistry};
    use std::collections::HashMap;

    struct MyApi;
    impl HostApi<()> for MyApi {
        fn register(&self, _: &mut HostRegistry<()>)
            -> Result<(), Box<dyn std::error::Error + Send + Sync>>
        {
            Ok(())
        }
        fn api_docs(&self) -> Option<String> {
            Some("grunt_guest::declare_host_fns! { fn ping() -> Result<(), String>; }".into())
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let mut helpers = HashMap::new();
    helpers.insert(
        PathBuf::from("prelude.rs"),
        "pub use std::collections::HashMap;".into(),
    );
    let template = TemplateSpec {
        helpers_src: helpers,
        ..Default::default()
    };
    let config = GruntConfig::<()>::new(tmp.path().to_path_buf(), template, Box::new(MyApi));
    let grunt = Grunt::new(config).await.expect("grunt init");

    let docs = grunt.api_docs().await.expect("api_docs");
    let rendered = docs.render();

    assert!(rendered.contains("## Host Functions"));
    assert!(rendered.contains("declare_host_fns!"));
    assert!(rendered.contains("## Helper Modules"));
    assert!(rendered.contains("### prelude.rs"));
    assert!(rendered.contains("pub use std::collections::HashMap;"));
}
```

### 2. Run the ignored tests manually to verify

```bash
cargo test -p grunt --test api_docs -- --ignored
```
Expected: both tests pass (requires nightly and network).

### 3. Run non-ignored tests to confirm no regressions

```bash
cargo test -p grunt
```
Expected: all tests pass.

---

## 6. Demo integration (optional)

Wire `api_docs()` into the demo CLI so integrators can see an example.

**Files:**
- Modify: `demo/src/main.rs` (or wherever the demo CLI is)

### 1. Check demo structure

```bash
ls demo/src/
```

### 2. Add `api-docs` subcommand or flag

Look at the existing demo CLI structure and add a `--api-docs` flag (or `api-docs` subcommand)
that:

1. Initializes `Grunt` with the demo's existing config
2. Calls `grunt.api_docs().await`
3. Prints `docs.render()` to stdout

### 3. Verify demo builds

```bash
cargo build -p demo
```
Expected: clean build.

---

## 7. Lint and format

### 1. Run clippy

```bash
cargo clippy --workspace -- -D warnings
```
Expected: no warnings.

### 2. Format

```bash
cargo fmt --all
```

### 3. Final test run

```bash
cargo test --workspace
```
Expected: all non-ignored tests pass.

---

## Notes

**Ruskel nightly requirement:** libruskel runs `cargo +nightly doc --output-format json`
internally. Users must have `rustup component add rust-docs-json --toolchain nightly`. Document
this in the `api_docs()` doc comment (already done above). The method returns a soft error
(inserts a comment) per dependency if rendering fails, rather than aborting the whole call.

**Cargo cache warmth:** `Grunt::new()` calls `cargo fetch` on the template workspace at startup.
This populates the cargo registry cache for all `CratesIo` dependencies, so ruskel's internal
`cargo doc` call can find them without network access (using `--offline` if needed in the future).

**Git dependencies:** Rendering git deps via ruskel requires the source to be checked out at a
known path. In v1 we emit a comment noting the limitation. A future iteration could resolve the
source via `cargo metadata` and pass the path to ruskel.

**Thread safety:** `libruskel::Ruskel` is `Clone` and the `render()` call is thread-safe (it just
spawns subprocesses). All ruskel calls are bundled into a single `spawn_blocking` task to avoid
spawning many threads for large dependency lists.
