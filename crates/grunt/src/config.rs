//! Configuration types for Grunt.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use crate::host::HostApi;

/// Top-level configuration for a `Grunt` instance.
pub struct Config<S> {
    /// Directory containing persistent Grunt state.
    pub root_dir: PathBuf,
    /// Maximum number of concurrent build jobs.
    pub max_concurrent_builds: usize,
    /// Workspace layout strategy.
    pub workspace_mode: WorkspaceMode,
    /// Template configuration.
    pub template: TemplateSpec,
    /// WASI capabilities for execution.
    pub wasi_policy: WasiPolicy,
    /// Host function provider.
    pub host: Box<dyn HostApi<S>>,
    /// Default timeout per execution.
    pub execution_timeout: Duration,
    /// Maximum guest memory per execution.
    pub max_memory_bytes: usize,
    /// Maximum WASM table elements allowed per execution.
    pub max_table_elements: u32,
    /// Maximum artifact cache size.
    pub cache_max_bytes: u64,
    /// Soft limit for Wasmtime's serialized module cache.
    pub wasmtime_cache_max_bytes: u64,
    /// Optional artifact TTL.
    pub cache_ttl: Option<Duration>,
    /// Maximum number of compiled WASM components to keep in memory.
    pub max_component_cache_entries: usize,
    /// Epoch increment interval.
    pub epoch_interval: Duration,
    /// How often to run background GC for stale artifacts and pool slots.
    pub gc_interval: Duration,
    /// Skip startup warmup compile.
    pub skip_warmup: bool,
}

impl<S: Send + Sync + 'static> Config<S> {
    /// Create a configuration with required fields and spec defaults.
    pub fn new(root_dir: PathBuf, template: TemplateSpec, host: Box<dyn HostApi<S>>) -> Self {
        Self {
            root_dir,
            template,
            host,
            ..Self::default()
        }
    }
}

impl<S: Send + Sync + 'static> Default for Config<S> {
    fn default() -> Self {
        Self {
            root_dir: PathBuf::from("./grunt_data"),
            max_concurrent_builds: 4,
            workspace_mode: WorkspaceMode::FixedPool,
            template: TemplateSpec::default(),
            wasi_policy: WasiPolicy::deny_all(),
            host: Box::new(()),
            execution_timeout: Duration::from_secs(30),
            max_memory_bytes: 256 * 1024 * 1024,
            max_table_elements: 10_000,
            cache_max_bytes: 512 * 1024 * 1024,
            wasmtime_cache_max_bytes: 512 * 1024 * 1024,
            cache_ttl: None,
            max_component_cache_entries: 256,
            epoch_interval: Duration::from_millis(10),
            gc_interval: Duration::from_secs(60),
            skip_warmup: false,
        }
    }
}

/// Workspace source isolation mode.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum WorkspaceMode {
    /// Single source tree with a lock.
    SharedSource,
    /// Fixed pool of isolated copies.
    FixedPool,
}

/// Curated template specification.
#[derive(Debug, Clone)]
pub struct TemplateSpec {
    /// Dependency list available to script builds.
    pub dependencies: Vec<Dependency>,
    /// Additional labeled helper sources.
    pub helpers: Vec<TemplateHelper>,
    /// Build-time policy flags.
    pub compile_policy: CompilePolicy,
}

impl TemplateSpec {
    /// Create a builder for `TemplateSpec`.
    pub fn builder() -> TemplateSpecBuilder {
        TemplateSpecBuilder::new()
    }
}

impl Default for TemplateSpec {
    fn default() -> Self {
        Self {
            dependencies: Vec::new(),
            helpers: Vec::new(),
            compile_policy: CompilePolicy::default(),
        }
    }
}

/// Labeled helper source content added to the template prelude.
#[derive(Debug, Clone)]
pub struct TemplateHelper {
    /// Host-defined label used for debugging and diagnostics.
    pub label: String,
    /// Rust source content for the helper.
    pub source: String,
}

impl TemplateHelper {
    /// Construct a helper from a label and source content.
    pub fn new(label: impl Into<String>, source: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            source: source.into(),
        }
    }
}

/// Builder for [`TemplateSpec`].
#[derive(Debug, Clone)]
pub struct TemplateSpecBuilder {
    spec: TemplateSpec,
}

impl TemplateSpecBuilder {
    /// Create a builder with default template settings.
    pub fn new() -> Self {
        Self {
            spec: TemplateSpec::default(),
        }
    }

    /// Add a dependency to the template.
    pub fn dependency(mut self, dependency: Dependency) -> Self {
        self.spec.dependencies.push(dependency);
        self
    }

    /// Add a helper source with a host-facing debug label.
    pub fn helper(mut self, label: impl Into<String>, source: impl Into<String>) -> Self {
        self.spec.helpers.push(TemplateHelper::new(label, source));
        self
    }

    /// Override compile policy for the template.
    pub fn compile_policy(mut self, compile_policy: CompilePolicy) -> Self {
        self.spec.compile_policy = compile_policy;
        self
    }

    /// Finalize and return the template specification.
    pub fn build(self) -> TemplateSpec {
        self.spec
    }
}

impl Default for TemplateSpecBuilder {
    fn default() -> Self {
        Self::new()
    }
}

/// Single template dependency.
#[derive(Debug, Clone)]
pub struct Dependency {
    /// Crate name.
    pub name: String,
    /// Version requirement.
    pub version: String,
    /// Source type.
    pub source: DependencySource,
    /// Enabled features.
    pub features: Vec<String>,
}

/// Dependency source.
#[derive(Debug, Clone)]
pub enum DependencySource {
    /// Use crates.io.
    CratesIo,
    /// Use git with optional pinned revision.
    Git {
        /// Repository URL.
        url: String,
        /// Optional revision.
        rev: Option<String>,
    },
    /// Use a local path dependency.
    Path {
        /// Filesystem path.
        path: PathBuf,
    },
}

impl DependencySource {
    /// Return a stable source tag string.
    pub(crate) fn source_tag(&self) -> &'static str {
        match self {
            Self::CratesIo => "crates-io",
            Self::Git { .. } => "git",
            Self::Path { .. } => "path",
        }
    }

    /// Return source detail for cargo manifest generation.
    pub(crate) fn cargo_fragment(&self) -> Option<String> {
        match self {
            Self::CratesIo => None,
            Self::Git { url, rev } => {
                let mut out = format!("git = \"{url}\"");
                if let Some(rev) = rev {
                    out.push_str(&format!(", rev = \"{rev}\""));
                }
                Some(out)
            }
            Self::Path { path } => Some(format!("path = \"{}\"", path.display())),
        }
    }
}

/// Compile-time hardening policy.
#[derive(Debug, Clone)]
pub struct CompilePolicy {
    /// Forbid `unsafe` in script source.
    pub forbid_unsafe: bool,
    /// Compile with panic abort.
    pub panic_abort: bool,
    /// Disable wasm threads.
    pub threads_disabled: bool,
    /// Additional forbidden macro names.
    pub banned_macros: Vec<String>,
    /// Maximum artifact size in bytes.
    pub max_artifact_bytes: u64,
}

impl Default for CompilePolicy {
    fn default() -> Self {
        Self {
            forbid_unsafe: true,
            panic_abort: true,
            threads_disabled: true,
            banned_macros: Vec::new(),
            max_artifact_bytes: 50 * 1024 * 1024,
        }
    }
}

/// Per-call execution limit overrides.
#[derive(Debug, Clone, Copy, Default)]
pub struct ExecuteLimits {
    /// Optional timeout override.
    pub execution_timeout: Option<Duration>,
    /// Optional memory override.
    pub max_memory_bytes: Option<usize>,
}

/// Capability-style WASI policy.
#[derive(Debug, Clone, Default)]
pub struct WasiPolicy {
    readonly_preopens: Vec<PathBuf>,
    env: BTreeMap<String, String>,
}

impl WasiPolicy {
    /// Create a deny-all policy.
    pub fn deny_all() -> Self {
        Self::default()
    }

    /// Add a read-only preopened directory.
    pub fn with_readonly_preopen(mut self, path: impl Into<PathBuf>) -> Self {
        self.readonly_preopens.push(path.into());
        self
    }

    /// Add an environment variable.
    pub fn with_env(mut self, key: &str, value: &str) -> Self {
        self.env.insert(key.to_owned(), value.to_owned());
        self
    }

    /// Internal accessor for preopens.
    pub(crate) fn readonly_preopens(&self) -> &[PathBuf] {
        &self.readonly_preopens
    }

    /// Internal accessor for env vars.
    pub(crate) fn env(&self) -> &BTreeMap<String, String> {
        &self.env
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_strict() {
        let cfg = Config::<()>::new(PathBuf::from("."), TemplateSpec::default(), Box::new(()));
        assert!(cfg.template.compile_policy.forbid_unsafe);
    }

    #[test]
    fn template_spec_builder_populates_helpers_and_dependencies() {
        let policy = CompilePolicy {
            forbid_unsafe: false,
            ..CompilePolicy::default()
        };
        let template = TemplateSpec::builder()
            .dependency(Dependency {
                name: "itoa".to_owned(),
                version: "1".to_owned(),
                source: DependencySource::CratesIo,
                features: Vec::new(),
            })
            .compile_policy(policy)
            .helper("demo_surface", "pub fn helper() {}")
            .build();

        assert_eq!(template.dependencies.len(), 1);
        assert_eq!(template.helpers.len(), 1);
        assert_eq!(template.helpers[0].label, "demo_surface");
        assert_eq!(template.helpers[0].source, "pub fn helper() {}");
        assert!(!template.compile_policy.forbid_unsafe);
    }
}
