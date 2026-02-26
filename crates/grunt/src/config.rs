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
    /// Create a builder with required fields.
    pub fn builder(
        root_dir: PathBuf,
        template: TemplateSpec,
        host: Box<dyn HostApi<S>>,
    ) -> ConfigBuilder<S> {
        ConfigBuilder::new(root_dir, template, host)
    }

    /// Create a configuration with required fields and spec defaults.
    pub fn new(root_dir: PathBuf, template: TemplateSpec, host: Box<dyn HostApi<S>>) -> Self {
        Self::builder(root_dir, template, host).build()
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

/// Builder for [`Config`].
pub struct ConfigBuilder<S> {
    root_dir: PathBuf,
    template: TemplateSpec,
    host: Box<dyn HostApi<S>>,
    max_concurrent_builds: Option<usize>,
    workspace_mode: Option<WorkspaceMode>,
    wasi_policy: Option<WasiPolicy>,
    execution_timeout: Option<Duration>,
    max_memory_bytes: Option<usize>,
    max_table_elements: Option<u32>,
    cache_max_bytes: Option<u64>,
    wasmtime_cache_max_bytes: Option<u64>,
    cache_ttl: Option<Duration>,
    cache_ttl_overridden: bool,
    max_component_cache_entries: Option<usize>,
    epoch_interval: Option<Duration>,
    gc_interval: Option<Duration>,
    skip_warmup: Option<bool>,
}

impl<S> ConfigBuilder<S> {
    /// Create a builder with required fields.
    pub fn new(root_dir: PathBuf, template: TemplateSpec, host: Box<dyn HostApi<S>>) -> Self {
        Self {
            root_dir,
            template,
            host,
            max_concurrent_builds: None,
            workspace_mode: None,
            wasi_policy: None,
            execution_timeout: None,
            max_memory_bytes: None,
            max_table_elements: None,
            cache_max_bytes: None,
            wasmtime_cache_max_bytes: None,
            cache_ttl: None,
            cache_ttl_overridden: false,
            max_component_cache_entries: None,
            epoch_interval: None,
            gc_interval: None,
            skip_warmup: None,
        }
    }

    /// Override maximum concurrent build jobs.
    pub fn with_max_concurrent_builds(mut self, value: usize) -> Self {
        self.max_concurrent_builds = Some(value);
        self
    }

    /// Override workspace isolation mode.
    pub fn with_workspace_mode(mut self, value: WorkspaceMode) -> Self {
        self.workspace_mode = Some(value);
        self
    }

    /// Override WASI capability policy.
    pub fn with_wasi_policy(mut self, value: WasiPolicy) -> Self {
        self.wasi_policy = Some(value);
        self
    }

    /// Override default execution timeout.
    pub fn with_execution_timeout(mut self, value: Duration) -> Self {
        self.execution_timeout = Some(value);
        self
    }

    /// Override maximum guest memory per execution.
    pub fn with_max_memory_bytes(mut self, value: usize) -> Self {
        self.max_memory_bytes = Some(value);
        self
    }

    /// Override maximum table elements per execution.
    pub fn with_max_table_elements(mut self, value: u32) -> Self {
        self.max_table_elements = Some(value);
        self
    }

    /// Override maximum on-disk artifact cache size in bytes.
    pub fn with_cache_max_bytes(mut self, value: u64) -> Self {
        self.cache_max_bytes = Some(value);
        self
    }

    /// Override Wasmtime serialized module cache soft limit in bytes.
    pub fn with_wasmtime_cache_max_bytes(mut self, value: u64) -> Self {
        self.wasmtime_cache_max_bytes = Some(value);
        self
    }

    /// Override artifact cache TTL.
    pub fn with_cache_ttl(mut self, value: Option<Duration>) -> Self {
        self.cache_ttl = value;
        self.cache_ttl_overridden = true;
        self
    }

    /// Override maximum in-memory component cache entries.
    pub fn with_max_component_cache_entries(mut self, value: usize) -> Self {
        self.max_component_cache_entries = Some(value);
        self
    }

    /// Override epoch tick interval.
    pub fn with_epoch_interval(mut self, value: Duration) -> Self {
        self.epoch_interval = Some(value);
        self
    }

    /// Override background GC interval.
    pub fn with_gc_interval(mut self, value: Duration) -> Self {
        self.gc_interval = Some(value);
        self
    }

    /// Enable or disable startup warmup compile.
    pub fn with_skip_warmup(mut self, value: bool) -> Self {
        self.skip_warmup = Some(value);
        self
    }
}

impl<S: Send + Sync + 'static> ConfigBuilder<S> {
    /// Build a [`Config`] using defaults for fields not explicitly overridden.
    pub fn build(self) -> Config<S> {
        let defaults = Config::<S>::default();
        Config {
            root_dir: self.root_dir,
            max_concurrent_builds: self
                .max_concurrent_builds
                .unwrap_or(defaults.max_concurrent_builds),
            workspace_mode: self.workspace_mode.unwrap_or(defaults.workspace_mode),
            template: self.template,
            wasi_policy: self.wasi_policy.unwrap_or(defaults.wasi_policy),
            host: self.host,
            execution_timeout: self.execution_timeout.unwrap_or(defaults.execution_timeout),
            max_memory_bytes: self.max_memory_bytes.unwrap_or(defaults.max_memory_bytes),
            max_table_elements: self
                .max_table_elements
                .unwrap_or(defaults.max_table_elements),
            cache_max_bytes: self.cache_max_bytes.unwrap_or(defaults.cache_max_bytes),
            wasmtime_cache_max_bytes: self
                .wasmtime_cache_max_bytes
                .unwrap_or(defaults.wasmtime_cache_max_bytes),
            cache_ttl: if self.cache_ttl_overridden {
                self.cache_ttl
            } else {
                defaults.cache_ttl
            },
            max_component_cache_entries: self
                .max_component_cache_entries
                .unwrap_or(defaults.max_component_cache_entries),
            epoch_interval: self.epoch_interval.unwrap_or(defaults.epoch_interval),
            gc_interval: self.gc_interval.unwrap_or(defaults.gc_interval),
            skip_warmup: self.skip_warmup.unwrap_or(defaults.skip_warmup),
        }
    }
}

/// Workspace source isolation mode.
///
/// Use [`WorkspaceMode::FixedPool`] when you want true concurrent script builds and can pay
/// additional disk usage for isolated workspace copies. Use [`WorkspaceMode::SharedSource`] when
/// minimizing disk footprint is more important than build concurrency.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum WorkspaceMode {
    /// Single shared workspace with lock-based build serialization.
    ///
    /// This minimizes disk usage but serializes compile work regardless of
    /// [`Config::max_concurrent_builds`].
    SharedSource,
    /// Fixed-size pool of isolated workspace copies.
    ///
    /// This enables parallel builds up to [`Config::max_concurrent_builds`] with higher disk usage.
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

    #[test]
    fn config_builder_applies_overrides() {
        let cfg = Config::<()>::builder(PathBuf::from("."), TemplateSpec::default(), Box::new(()))
            .with_max_concurrent_builds(9)
            .with_workspace_mode(WorkspaceMode::SharedSource)
            .with_wasi_policy(WasiPolicy::deny_all().with_env("A", "B"))
            .with_execution_timeout(Duration::from_secs(7))
            .with_max_memory_bytes(10 * 1024 * 1024)
            .with_max_table_elements(42)
            .with_cache_max_bytes(1234)
            .with_wasmtime_cache_max_bytes(5678)
            .with_cache_ttl(Some(Duration::from_secs(11)))
            .with_max_component_cache_entries(77)
            .with_epoch_interval(Duration::from_millis(2))
            .with_gc_interval(Duration::from_secs(3))
            .with_skip_warmup(true)
            .build();

        assert_eq!(cfg.max_concurrent_builds, 9);
        assert_eq!(cfg.workspace_mode, WorkspaceMode::SharedSource);
        assert_eq!(cfg.wasi_policy.env().get("A"), Some(&"B".to_owned()));
        assert_eq!(cfg.execution_timeout, Duration::from_secs(7));
        assert_eq!(cfg.max_memory_bytes, 10 * 1024 * 1024);
        assert_eq!(cfg.max_table_elements, 42);
        assert_eq!(cfg.cache_max_bytes, 1234);
        assert_eq!(cfg.wasmtime_cache_max_bytes, 5678);
        assert_eq!(cfg.cache_ttl, Some(Duration::from_secs(11)));
        assert_eq!(cfg.max_component_cache_entries, 77);
        assert_eq!(cfg.epoch_interval, Duration::from_millis(2));
        assert_eq!(cfg.gc_interval, Duration::from_secs(3));
        assert!(cfg.skip_warmup);
    }
}
