//! Main Grunt runtime type.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::{Debug, Display, Formatter};
use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use fs2::FileExt;
use sha2::{Digest, Sha256};
use tokio::process::Command;
use tokio::time::{Duration, MissedTickBehavior};

use crate::config::{ExecuteLimits, GruntConfig, WorkspaceMode};
use crate::error::{Diagnostic, GruntError, ToolchainInfo};
use crate::forge::cache::ArtifactCache;
use crate::forge::compile::compile_workspace;
use crate::forge::pool::{FixedWorkspacePool, OwnedSlot, SharedSource};
use crate::forge::revision;
use crate::forge::template;
use crate::forge::validate;
use crate::host::HostRegistry;
use crate::vault::cache::ComponentCache;
use crate::vault::engine::EngineRuntime;
use crate::vault::execute::execute_component;

#[derive(Debug, Clone)]
enum WorkspacePoolState {
    Fixed(FixedWorkspacePool),
    Shared(SharedSource),
}

impl WorkspacePoolState {
    async fn acquire(&self) -> Result<OwnedSlot, GruntError> {
        match self {
            Self::Fixed(pool) => pool.acquire().await,
            Self::Shared(shared) => Ok(shared.acquire().await),
        }
    }
}

struct RuntimeState<S: Send + Sync + 'static> {
    config: Arc<GruntConfig<S>>,
    revision: [u8; 32],
    revision_hex: String,
    auto_host_declarations: String,
    helper_diagnostic_labels: BTreeMap<String, String>,
    build_target_dir: PathBuf,
    toolchain: ToolchainInfo,
    pool: WorkspacePoolState,
    cache: Arc<ArtifactCache>,
    component_cache: ComponentCache<S>,
    host_registry: Arc<HostRegistry<S>>,
    engine: Arc<EngineRuntime>,
    linker: Arc<wasmtime::component::Linker<crate::vault::store::StoreData<S>>>,
}

impl<S: Send + Sync + 'static> std::fmt::Debug for RuntimeState<S> {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RuntimeState")
            .field("revision_hex", &self.revision_hex)
            .field("toolchain", &self.toolchain)
            .finish_non_exhaustive()
    }
}

/// Stable script identity derived from cache key.
#[derive(Clone, Copy, Eq, PartialEq, Hash)]
pub struct ScriptId(pub(crate) [u8; 32]);

impl ScriptId {
    /// Borrow raw bytes.
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Lowercase hex string.
    pub fn to_hex(&self) -> String {
        hex::encode(self.0)
    }
}

impl Display for ScriptId {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.to_hex())
    }
}

impl Debug for ScriptId {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        let hex = self.to_hex();
        write!(f, "{}", &hex[..8])
    }
}

/// Compiled script handle.
pub struct CompiledScript<S: Send + Sync + 'static> {
    /// Script identity.
    pub id: ScriptId,
    pub(crate) component_hash: [u8; 32],
    /// Compiler warnings.
    pub warnings: Vec<Diagnostic>,
    runtime: Arc<RuntimeState<S>>,
}

impl<S: Send + Sync + 'static> Clone for CompiledScript<S> {
    fn clone(&self) -> Self {
        Self {
            id: self.id,
            component_hash: self.component_hash,
            warnings: self.warnings.clone(),
            runtime: self.runtime.clone(),
        }
    }
}

impl<S: Send + Sync + 'static> std::fmt::Debug for CompiledScript<S> {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CompiledScript")
            .field("id", &self.id)
            .field("warnings", &self.warnings.len())
            .finish()
    }
}

/// Typed prepared script handle.
pub struct PreparedScript<S: Send + Sync + 'static, Req, Res> {
    /// Script identity.
    pub id: ScriptId,
    runtime: Arc<RuntimeState<S>>,
    _phantom: std::marker::PhantomData<fn(Req) -> Res>,
}

impl<S: Send + Sync + 'static, Req, Res> Clone for PreparedScript<S, Req, Res> {
    fn clone(&self) -> Self {
        Self {
            id: self.id,
            runtime: self.runtime.clone(),
            _phantom: std::marker::PhantomData,
        }
    }
}

/// Main Grunt runtime.
pub struct Grunt<S: Send + Sync + 'static> {
    runtime: Arc<RuntimeState<S>>,
    lock_file: Option<File>,
    gc_task: Option<tokio::task::JoinHandle<()>>,
}

impl<S: Send + Sync + 'static> Grunt<S> {
    /// Initialize a Grunt instance.
    pub async fn new(config: GruntConfig<S>) -> Result<Self, GruntError> {
        fs::create_dir_all(&config.root_dir)
            .map_err(|err| GruntError::internal(format!("failed to create root_dir: {err}")))?;
        fs::create_dir_all(config.root_dir.join("cache"))
            .map_err(|err| GruntError::internal(format!("failed to create cache dir: {err}")))?;
        fs::create_dir_all(config.root_dir.join("workspace")).map_err(|err| {
            GruntError::internal(format!("failed to create workspace dir: {err}"))
        })?;

        let toolchain = check_toolchain().await?;

        let lock_path = config.root_dir.join("grunt.lock");
        let lock_file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .open(&lock_path)
            .map_err(|err| {
                GruntError::internal(format!(
                    "failed to open lock file {}: {err}",
                    lock_path.display()
                ))
            })?;
        lock_file.try_lock_exclusive().map_err(|err| {
            GruntError::internal(format!(
                "failed to acquire lock file {} (another process may be using this root_dir): {err}",
                lock_path.display()
            ))
        })?;

        let revision = revision::compute(&config, &toolchain.rustc)?;
        let revision_hex = revision::to_hex(&revision);
        let build_target_dir = build_target_dir(&config, &revision_hex)?;

        let template_dir = config.root_dir.join("workspace/template");
        let startup_marker = config.root_dir.join("cache/startup-revision");
        let marker_value = fs::read_to_string(&startup_marker).ok();

        let grunt_guest_path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../grunt-guest")
            .canonicalize()
            .map_err(|err| {
                GruntError::internal(format!("failed to resolve grunt-guest path: {err}"))
            })?;

        if marker_value.as_deref() != Some(revision_hex.as_str()) || !template_dir.exists() {
            template::generate_template(&config.template, &template_dir, &grunt_guest_path)?;
            fs::write(&startup_marker, &revision_hex).map_err(|err| {
                GruntError::internal(format!(
                    "failed to write startup marker {}: {err}",
                    startup_marker.display()
                ))
            })?;
        }

        cargo_fetch(&template_dir).await?;

        let pool = match config.workspace_mode {
            WorkspaceMode::FixedPool => WorkspacePoolState::Fixed(FixedWorkspacePool::new(
                &config.root_dir,
                &template_dir,
                &revision_hex,
                config.max_concurrent_builds,
            )?),
            WorkspaceMode::SharedSource => {
                WorkspacePoolState::Shared(SharedSource::new(template_dir))
            }
        };

        let cache = Arc::new(ArtifactCache::new(
            &config.root_dir.join("cache"),
            config.cache_max_bytes,
            config.cache_ttl,
        )?);

        let (host_registry, auto_host_declarations) = build_host_registry(&config)?;
        let helper_diagnostic_labels = template::helper_diagnostic_labels(&config.template);

        let engine = Arc::new(EngineRuntime::new(&config.root_dir, config.epoch_interval)?);
        let linker = Arc::new(crate::vault::execute::build_linker(&engine)?);

        let config = Arc::new(config);
        let runtime = Arc::new(RuntimeState {
            config: config.clone(),
            revision,
            revision_hex,
            auto_host_declarations,
            helper_diagnostic_labels,
            build_target_dir,
            toolchain,
            pool,
            cache: cache.clone(),
            component_cache: ComponentCache::new(config.max_component_cache_entries),
            host_registry: Arc::new(host_registry),
            engine,
            linker,
        });

        let gc_task = Some(spawn_gc_task(runtime.clone(), config.gc_interval));

        let grunt = Self {
            runtime,
            lock_file: Some(lock_file),
            gc_task,
        };

        if !grunt.runtime.config.skip_warmup {
            let warmup = "#[main]\nfn execute() -> Result<(), String> { Ok(()) }\n";
            let _ = grunt.prepare(warmup).await?;
        }

        Ok(grunt)
    }

    /// Return `(artifact_count, total_bytes)` for the on-disk artifact cache.
    pub fn cache_stats(&self) -> Result<(u64, u64), GruntError> {
        self.runtime.cache.stats()
    }

    /// Generate API documentation for the script environment.
    ///
    /// Returns an [`ApiDocs`] containing:
    /// - Host function signatures from [`crate::HostApi::api_docs`] if provided.
    /// - Direct script-visible dependency crate names with resolved versions.
    /// - Unified helper/prelude API surface generated via Ruskel.
    pub async fn api_docs(&self) -> Result<crate::apidocs::ApiDocs, GruntError> {
        use crate::apidocs::{ApiDocs, DependencyDoc};

        let host_functions = self
            .runtime
            .config
            .host
            .api_docs()
            .as_deref()
            .map(crate::apidocs::normalize_host_functions)
            .transpose()
            .map_err(|err| GruntError::internal(format!("invalid host api_docs(): {err}")))?;
        let host_functions =
            host_functions.and_then(|docs| (!docs.trim().is_empty()).then_some(docs));

        let manifest_path = self
            .runtime
            .config
            .root_dir
            .join("workspace/template/Cargo.toml");
        let allowed_packages = self
            .runtime
            .config
            .template
            .dependencies
            .iter()
            .map(|dep| dep.name.clone())
            .collect::<HashSet<_>>();
        let dependencies = tokio::task::spawn_blocking(move || {
            resolve_template_dependencies(&manifest_path, &allowed_packages)
        })
        .await
        .map_err(|e| GruntError::internal(format!("spawn_blocking failed: {e}")))??;
        let dependencies = dependencies
            .into_iter()
            .map(|dep| DependencyDoc {
                crate_name: dep.crate_name,
                package_name: dep.package_name,
                version: dep.version,
            })
            .collect::<Vec<_>>();

        let template_dir = self.runtime.config.root_dir.join("workspace/template");
        let script_surface =
            tokio::task::spawn_blocking(move || render_template_script_surface(&template_dir))
                .await
                .map_err(|e| GruntError::internal(format!("spawn_blocking failed: {e}")))??;

        Ok(ApiDocs {
            script_contract: script_contract().to_owned(),
            host_functions,
            dependencies,
            script_surface,
        })
    }

    /// Compile a script or return a cache hit.
    pub async fn prepare(
        &self,
        source: impl Into<String>,
    ) -> Result<CompiledScript<S>, GruntError> {
        let source = source.into();
        let source = inject_script_prelude(&source, &self.runtime.auto_host_declarations);
        let build_start = Instant::now();
        validate::validate_source(&source, &self.runtime.config.template.compile_policy)?;

        let cache_key = compute_cache_key(&source, self.runtime.revision);

        let cache = self.runtime.cache.clone();
        let cache_key_clone = cache_key;
        let lookup_result = tokio::task::spawn_blocking(move || cache.lookup(cache_key_clone))
            .await
            .map_err(|err| GruntError::internal(format!("spawn_blocking failed: {err}")))?;

        if let Some((component_bytes, warnings)) = lookup_result? {
            let component_hash: [u8; 32] = Sha256::digest(&component_bytes).into();
            tracing::info!(
                phase = "lookup",
                result = "success",
                duration_ms = build_start.elapsed().as_millis() as u64,
                script_id = %ScriptId(cache_key),
                "grunt.build.duration_ms"
            );
            return Ok(CompiledScript {
                id: ScriptId(cache_key),
                component_hash,
                warnings,
                runtime: self.runtime.clone(),
            });
        }

        let slot = self.runtime.pool.acquire().await?;
        let script_path = slot.path().join("src/script.rs");
        tokio::fs::write(&script_path, &source)
            .await
            .map_err(|err| {
                GruntError::internal(format!(
                    "failed to write script source to {}: {err}",
                    script_path.display()
                ))
            })?;

        let compile_output = match compile_workspace(
            slot.path(),
            &self.runtime.build_target_dir,
            &self.runtime.config.template.compile_policy,
            &self.runtime.toolchain,
            &self.runtime.helper_diagnostic_labels,
            self.runtime.engine.engine().clone(),
        )
        .await
        {
            Ok(output) => output,
            Err(err) => {
                tracing::info!(
                    phase = "build",
                    result = "error",
                    duration_ms = build_start.elapsed().as_millis() as u64,
                    script_id = %ScriptId(cache_key),
                    "grunt.build.duration_ms"
                );
                return Err(err);
            }
        };

        let component_hash: [u8; 32] = Sha256::digest(&compile_output.component).into();

        let cache = self.runtime.cache.clone();
        let cache_key_clone = cache_key;
        let revision = self.runtime.revision;
        let warnings_clone = compile_output.warnings.clone();
        tokio::task::spawn_blocking(move || {
            cache.store(
                cache_key_clone,
                revision,
                &compile_output.component,
                &warnings_clone,
            )
        })
        .await
        .map_err(|err| GruntError::internal(format!("spawn_blocking failed: {err}")))??;

        tracing::info!(
            phase = "build",
            result = "success",
            duration_ms = build_start.elapsed().as_millis() as u64,
            script_id = %ScriptId(cache_key),
            "grunt.build.duration_ms"
        );

        Ok(CompiledScript {
            id: ScriptId(cache_key),
            component_hash,
            warnings: compile_output.warnings,
            runtime: self.runtime.clone(),
        })
    }
}

impl<S: Send + Sync + 'static> Drop for Grunt<S> {
    fn drop(&mut self) {
        if let Some(task) = self.gc_task.take() {
            task.abort();
        }

        let _ = self.lock_file.take();
    }
}

impl<S: Send + Sync + 'static> CompiledScript<S> {
    /// Bind a compiled script to concrete types.
    pub fn bind<Req, Res>(&self) -> PreparedScript<S, Req, Res>
    where
        Req: serde::Serialize + 'static,
        Res: serde::de::DeserializeOwned + 'static,
        S: Send + Sync + 'static,
    {
        PreparedScript {
            id: self.id,
            runtime: self.runtime.clone(),
            _phantom: std::marker::PhantomData,
        }
    }
}

impl<S, Req, Res> PreparedScript<S, Req, Res>
where
    S: Send + Sync + 'static,
    Req: serde::Serialize,
    Res: serde::de::DeserializeOwned,
{
    /// Execute with default limits.
    pub async fn execute(&self, req: Req, host_state: S) -> Result<Res, GruntError> {
        self.execute_with_limits(req, host_state, ExecuteLimits::default())
            .await
    }

    /// Execute with per-call overrides.
    pub async fn execute_with_limits(
        &self,
        req: Req,
        host_state: S,
        limits: ExecuteLimits,
    ) -> Result<Res, GruntError> {
        let timeout = limits
            .execution_timeout
            .unwrap_or(self.runtime.config.execution_timeout)
            .min(self.runtime.config.execution_timeout);
        let max_memory_bytes = limits
            .max_memory_bytes
            .unwrap_or(self.runtime.config.max_memory_bytes)
            .min(self.runtime.config.max_memory_bytes);

        execute_component(
            &self.runtime.engine,
            &self.runtime.component_cache,
            &self.runtime.cache,
            self.runtime.linker.clone(),
            self.runtime.host_registry.clone(),
            self.id.0,
            req,
            host_state,
            &self.runtime.config.wasi_policy,
            timeout,
            max_memory_bytes,
            self.runtime.config.max_table_elements,
            self.runtime.config.epoch_interval,
        )
        .await
    }
}

async fn check_toolchain() -> Result<ToolchainInfo, GruntError> {
    let rustc = command_stdout("rustc", &["--version"]).await?;
    let cargo = command_stdout("cargo", &["--version"]).await?;

    let targets = command_stdout("rustup", &["target", "list", "--installed"]).await?;
    if !targets.lines().any(|line| line.trim() == "wasm32-wasip2") {
        return Err(GruntError::internal(
            "wasm32-wasip2 target missing; run: rustup target add wasm32-wasip2".to_string(),
        ));
    }

    Ok(ToolchainInfo { rustc, cargo })
}

fn build_target_dir<S>(config: &GruntConfig<S>, revision_hex: &str) -> Result<PathBuf, GruntError> {
    let target_dir = match config.workspace_mode {
        WorkspaceMode::FixedPool => std::env::temp_dir()
            .join("grunt")
            .join("cargo-target")
            .join(revision_hex),
        WorkspaceMode::SharedSource => config.root_dir.join("workspace/target"),
    };
    fs::create_dir_all(&target_dir).map_err(|err| {
        GruntError::internal(format!(
            "failed to create cargo target dir {}: {err}",
            target_dir.display()
        ))
    })?;
    Ok(target_dir)
}

async fn cargo_fetch(template_dir: &Path) -> Result<(), GruntError> {
    let manifest = template_dir.join("Cargo.toml");
    let output = Command::new("cargo")
        .arg("fetch")
        .arg("--manifest-path")
        .arg(&manifest)
        .output()
        .await
        .map_err(|err| GruntError::internal(format!("failed to run cargo fetch: {err}")))?;

    if output.status.success() {
        Ok(())
    } else {
        Err(GruntError::internal(format!(
            "cargo fetch failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )))
    }
}

async fn command_stdout(program: &str, args: &[&str]) -> Result<String, GruntError> {
    let output = Command::new(program)
        .args(args)
        .output()
        .await
        .map_err(|err| GruntError::internal(format!("failed to run `{program}`: {err}")))?;

    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    } else {
        Err(GruntError::internal(format!(
            "`{program}` failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )))
    }
}

#[derive(Debug)]
struct ResolvedTemplateDependency {
    crate_name: String,
    package_name: String,
    version: String,
}

fn resolve_template_dependencies(
    manifest_path: &Path,
    allowed_packages: &HashSet<String>,
) -> Result<Vec<ResolvedTemplateDependency>, GruntError> {
    let mut command = cargo_metadata::MetadataCommand::new();
    command.manifest_path(manifest_path);
    command.other_options(vec!["--locked".to_owned()]);

    let metadata = command
        .exec()
        .map_err(|err| GruntError::internal(format!("cargo metadata failed: {err}")))?;
    let root_package = metadata
        .root_package()
        .ok_or_else(|| GruntError::internal("metadata missing root package".to_owned()))?;
    let resolve = metadata
        .resolve
        .as_ref()
        .ok_or_else(|| GruntError::internal("metadata missing resolve graph".to_owned()))?;
    let root_node = resolve
        .nodes
        .iter()
        .find(|node| node.id == root_package.id)
        .ok_or_else(|| GruntError::internal("metadata missing root dependency node".to_owned()))?;

    let packages_by_id = metadata
        .packages
        .iter()
        .map(|package| (package.id.clone(), package))
        .collect::<HashMap<_, _>>();

    let mut resolved = Vec::new();
    for dep in &root_package.dependencies {
        if dep.kind != cargo_metadata::DependencyKind::Normal {
            continue;
        }
        if !allowed_packages.contains(&dep.name) {
            continue;
        }

        let dep_decl_name = dep.rename.clone().unwrap_or_else(|| dep.name.clone());
        let mut dep_name_candidates = vec![
            dep_decl_name.clone(),
            dep_decl_name.replace('-', "_"),
            dep.name.clone(),
            dep.name.replace('-', "_"),
        ];
        dep_name_candidates.sort();
        dep_name_candidates.dedup();

        let Some(node_dep) = root_node
            .deps
            .iter()
            .find(|node| dep_name_candidates.iter().any(|name| name == &node.name))
        else {
            // Optional dependencies that are not enabled do not appear in the resolve graph.
            continue;
        };
        let package = packages_by_id.get(&node_dep.pkg).ok_or_else(|| {
            GruntError::internal(format!(
                "metadata missing package for dependency '{dep_decl_name}'"
            ))
        })?;
        resolved.push(ResolvedTemplateDependency {
            crate_name: node_dep.name.replace('-', "_"),
            package_name: dep.name.clone(),
            version: package.version.to_string(),
        });
    }

    resolved.sort_by(|left, right| left.crate_name.cmp(&right.crate_name));
    Ok(resolved)
}

fn script_contract() -> &'static str {
    r#"// Required entrypoint:
#[main]
fn execute(req: Req) -> Result<Res, Err> {
    // ...
}

// Supported signatures:
//   fn execute() -> Result<Res, Err>
//   fn execute(req: Req) -> Result<Res, Err>
//   fn execute()                      // fire-and-forget
//
// Constraints:
// - Function name must be `execute`.
// - `execute` accepts at most one argument.
// - Argument, `Ok`, and `Err` types must serialize via serde.
// - Grunt auto-injects `use prelude::*;`.
// - Grunt auto-injects `declare_host_fns! { ... }` from HostApi::api_docs(), excluding
//   declarations marked with `#[doc(hidden)]`.
// - Add `#[doc(hidden)]` to helper items or host declarations to hide internals from docs."#
}

fn build_host_registry<S: Send + Sync + 'static>(
    config: &GruntConfig<S>,
) -> Result<(HostRegistry<S>, String), GruntError> {
    let mut host_registry = HostRegistry::new();
    config
        .host
        .register(&mut host_registry)
        .map_err(|err| GruntError::internal(format!("host registration failed: {err}")))?;
    let auto_host_declarations = config
        .host
        .api_docs()
        .as_deref()
        .map(crate::apidocs::normalize_host_functions)
        .transpose()
        .map_err(|err| GruntError::internal(format!("invalid host api_docs(): {err}")))?
        .map(|docs| host_signature_lines(&docs))
        .unwrap_or_default();
    Ok((host_registry, auto_host_declarations))
}

fn inject_script_prelude(source: &str, host_declarations: &str) -> String {
    let needs_prelude_use = !source.contains("use prelude::*;");
    let has_host_declarations = source.contains("declare_host_fns!");
    let should_inject_host = !host_declarations.trim().is_empty() && !has_host_declarations;

    if !needs_prelude_use && !should_inject_host {
        return source.to_owned();
    }

    let mut out = String::new();
    if needs_prelude_use {
        out.push_str("use prelude::*;\n\n");
    }

    if should_inject_host {
        out.push_str("declare_host_fns! {\n");
        for line in host_declarations.lines() {
            if line.trim().is_empty() {
                out.push('\n');
                continue;
            }
            out.push_str("    ");
            out.push_str(line);
            out.push('\n');
        }
        out.push_str("}\n\n");
    }

    out.push_str(source);
    out
}

fn host_signature_lines(declarations: &str) -> String {
    declarations
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with("///") && !line.starts_with("#["))
        .map(ToOwned::to_owned)
        .collect::<Vec<_>>()
        .join("\n")
}

fn render_template_script_surface(template_dir: &Path) -> Result<Option<String>, GruntError> {
    let target = template_dir.to_string_lossy().into_owned();
    let ruskel = libruskel::Ruskel::new()
        .with_offline(true)
        .with_silent(true)
        .with_frontmatter(false);
    let rendered = ruskel
        .render(&target, false, false, Vec::new(), false)
        .map_err(|err| {
            GruntError::internal(format!("failed to render ruskel helper docs: {err}"))
        })?;

    crate::apidocs::unified_script_surface_from_ruskel(&rendered)
        .map_err(|err| GruntError::internal(format!("failed to parse ruskel output: {err}")))
}

fn compute_cache_key(source: &str, revision: [u8; 32]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(source.as_bytes());
    hasher.update(revision);
    hasher.finalize().into()
}

fn spawn_gc_task<S: Send + Sync + 'static>(
    runtime: Arc<RuntimeState<S>>,
    gc_interval: Duration,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let rt = runtime.clone();
        match tokio::task::spawn_blocking(move || cleanup_stale_revisions(&rt)).await {
            Ok(Err(err)) => tracing::warn!(error = %err, "grunt.gc.error"),
            Err(err) => tracing::warn!(error = %err, "grunt.gc.panic"),
            Ok(Ok(())) => {}
        }

        let mut interval = tokio::time::interval(gc_interval);
        interval.set_missed_tick_behavior(MissedTickBehavior::Skip);

        loop {
            interval.tick().await;
            let rt = runtime.clone();
            match tokio::task::spawn_blocking(move || cleanup_stale_revisions(&rt)).await {
                Ok(Err(err)) => tracing::warn!(error = %err, "grunt.gc.error"),
                Err(err) => tracing::warn!(error = %err, "grunt.gc.panic"),
                Ok(Ok(())) => {}
            }
        }
    })
}

fn cleanup_stale_revisions<S: Send + Sync + 'static>(
    runtime: &Arc<RuntimeState<S>>,
) -> Result<(), GruntError> {
    let pool_root = runtime.config.root_dir.join("workspace").join("pool");

    if pool_root.exists() {
        for entry in fs::read_dir(&pool_root)
            .map_err(|err| GruntError::internal(format!("failed to scan pool root: {err}")))?
        {
            let entry = entry
                .map_err(|err| GruntError::internal(format!("pool root entry error: {err}")))?;
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if name != runtime.revision_hex {
                let _ = fs::remove_dir_all(path);
            }
        }
    }

    let stale = runtime.cache.stale_keys_for_revision(runtime.revision)?;
    for key in stale {
        runtime.cache.remove_key(key)?;
        runtime.component_cache.remove(&key);
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{ScriptId, host_signature_lines, inject_script_prelude};

    #[test]
    fn script_id_formats() {
        let id = ScriptId([0xab; 32]);
        assert_eq!(
            format!("{id}"),
            "abababababababababababababababababababababababababababababababab"
        );
        assert_eq!(format!("{id:?}"), "abababab");
    }

    #[test]
    fn inject_script_prelude_adds_prelude_and_host_declarations() {
        let source = "#[main]\nfn execute() -> Result<(), String> { Ok(()) }\n";
        let host_decls = "fn ping() -> Result<(), String>;";
        let injected = inject_script_prelude(source, host_decls);

        assert!(injected.contains("use prelude::*;"));
        assert!(injected.contains("declare_host_fns! {"));
        assert!(injected.contains("fn ping() -> Result<(), String>;"));
        assert!(injected.contains("#[main]"));
    }

    #[test]
    fn inject_script_prelude_skips_host_injection_when_already_declared() {
        let source =
            "declare_host_fns! { fn ping() -> Result<(), String>; }\n#[main]\nfn execute() {}\n";
        let host_decls = "fn ping() -> Result<(), String>;";
        let injected = inject_script_prelude(source, host_decls);

        assert_eq!(injected.matches("declare_host_fns!").count(), 1);
    }

    #[test]
    fn inject_script_prelude_noop_when_source_has_required_boilerplate() {
        let source = "use prelude::*;\n\ndeclare_host_fns! { fn ping() -> Result<(), String>; }\n";
        let host_decls = "fn ping() -> Result<(), String>;";
        let injected = inject_script_prelude(source, host_decls);

        assert_eq!(injected, source);
    }

    #[test]
    fn host_signature_lines_removes_docs_and_attributes() {
        let declarations = "/// ping\nfn ping() -> Result<(), String>;\n\n#[doc(hidden)]\nfn hidden() -> Result<(), String>;";
        let signatures = host_signature_lines(declarations);
        assert_eq!(
            signatures,
            "fn ping() -> Result<(), String>;\nfn hidden() -> Result<(), String>;"
        );
    }
}
