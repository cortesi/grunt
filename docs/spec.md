# Grunt: High-Fidelity Rust Scripting Engine

**Status:** Draft

Grunt is a Rust library that manages the lifecycle of LLM-generated Rust scripts: compile them
quickly to WebAssembly, return structured compiler feedback for automated self-correction, and
execute the result inside a resource-limited sandbox.

## Table of Contents

- [Goals](#goals)
- [Non-Goals](#non-goals)
- [Terminology](#terminology)
- [Architecture](#architecture)
  - [Forge (Compilation Engine)](#forge-compilation-engine)
  - [Vault (Execution Engine)](#vault-execution-engine)
  - [Link (Host↔Guest Fidelity Bridge)](#link-hostguest-fidelity-bridge)
  - [Architecture Defaults](#architecture-defaults)
- [Integrator API](#integrator-api)
- [Worked Example: Host Database API](#worked-example-host-database-api)
- [Compilation Pipeline](#compilation-pipeline)
- [Execution Pipeline](#execution-pipeline)
- [Error Model](#error-model)
- [Security Model](#security-model)
- [Operations and Quality](#operations-and-quality)
- [Open Questions Checklist](#open-questions-checklist)

## Goals

1. **Fast iteration loop** for LLM code: minimize cold-start and rebuild time.
2. **Actionable diagnostics**: structured, line/column-precise errors (and warnings) with enough
   context to drive self-repair.
3. **Safe, bounded execution**: strict resource limits and hard timeouts, without additional
   guarantees of deterministic behavior across runs/machines.
4. **High-fidelity host↔guest interface** for Rust-to-Rust calls.
5. **Scalable caching**: avoid recompilation and re-JIT/AOT costs; support many snippets.
6. **Integrator ergonomics**: "set and forget" API with sensible defaults.

## Non-Goals

- Multi-language guest support (initially Rust-only).
- Per-script dependency customization outside the curated workspace set.
- Bulletproof adversarial sandboxing against a malicious party (Grunt targets _hallucinated/buggy_
  code more than determined attackers; see [Security Model](#security-model)).

## Terminology

- **template-revision**: hash of all inputs that determine workspace and cache validity —
  template manifests, generated wrapper sources, lockfile, dependency fingerprints (including
  path-dependency file contents hashed at startup), toolchain, compile policy, and Grunt version.
  Computed once at startup and fixed for the process lifetime; changes are only observed after
  process restart.
- **TemplateSpec**: integrator-supplied configuration defining the curated dependency set, helper
  source files, and compile policy. Trusted input; scripts cannot influence it.
- **Artifact cache**: persisted mapping from (script-hash + template-revision) → (component bytes,
  serialized Wasmtime component, diagnostic metadata).
- **Workspace copy pool**: bounded set of reusable per-job source trees keyed by
  `template-revision`, each preserving incremental Cargo build artifacts between jobs.
- **Shared types**: integrator-defined Rust types shared between host and guest; must implement
  `serde::Serialize + serde::DeserializeOwned`. Single source of truth for the host↔guest type
  contract.
- **Script**: user/LLM-provided Rust source written to `src/script.rs`, compiled to a component
  artifact plus metadata.
- **Forge**: the compilation subsystem — workspace management, build orchestration, and diagnostic
  extraction.
- **Vault**: the execution subsystem — Wasmtime engine, instantiation, resource limits, and
  compiled-artifact caching.

## Architecture

### Forge (Compilation Engine)

Grunt maintains a managed Cargo workspace under `root_dir/workspace/`. The workspace contains a
**template crate** built entirely from `TemplateSpec` at startup. Scripts replace only
`src/script.rs`; they cannot influence `Cargo.toml`, `Cargo.lock`, manifest fields, or build
scripts.

#### Template Crate Layout

Grunt generates and owns these files:

- `Cargo.toml` and `Cargo.lock` — derived from `TemplateSpec` only; `Cargo.lock` is committed so
  per-script builds run with `--frozen` (which implies `--locked` + `--offline`).
- `src/lib.rs` — generated component wrapper: re-exports prelude types and wires
  `#[grunt::main]` to the component `execute(payload)` export.
- `wit/grunt-runtime.wit` — Grunt-owned internal WIT world for host dispatch and execute entry.
- `src/prelude.rs` — re-exports all public items from `TemplateSpec.dependencies` and
  `helpers_src`. Scripts access these via `use prelude::*`.
- `src/helpers.rs` (and any other paths declared in `helpers_src`) — copied verbatim from
  integrator source.
- `src/script.rs` — the only mutable file; receives untrusted script source per `prepare()`.

#### Startup and Template Validation

`Grunt::new` performs these steps in order, failing fast with an actionable error on any failure.
There are no retries; a failed `Grunt::new` must be retried by the caller after the underlying
issue (missing toolchain, disk full, etc.) is resolved.

1. Validate toolchain: `rustc`, `cargo`, and the `wasm32-wasip2` target must be present.
2. Compute `template-revision` from all template inputs.
3. Compare against the persisted marker at `root_dir/cache/startup-revision`. If it differs,
   clear all caches (`root_dir/cache/` and `root_dir/workspace/pool/`) before accepting work,
   then write the new marker. Stale revision directories under `pool/` are also eligible for
   asynchronous LRU/TTL cleanup after startup.
4. Run `cargo fetch` to populate the local registry cache.
5. Unless `skip_warmup` is set, run a warmup build against a trivial script to pre-fill
   incremental Cargo artifacts. This is the primary source of warm-rebuild speed.

Subsequent per-script builds run with `--frozen`; Cargo never accesses the network during script
compilation and refuses lockfile drift. Template regeneration only happens on process restart —
no hot mutation.

#### Concurrency and Workspace Isolation

Grunt caps concurrent builds at `max_concurrent_builds` via a semaphore. Each job gets an
isolated source directory and `target-dir`, enabling real parallelism rather than queued source
rewrites.

**PerJobCopyPool** (default): pool of isolated workspace copies keyed by `template-revision`.

```text
root_dir/workspace/template/          # immutable template
root_dir/workspace/pool/<rev>/<slot>/ # per-job copies
```

Acquire:

1. Reuse an idle slot for the current `template-revision` if one exists.
2. If none is idle and active jobs are below `max_concurrent_builds`, copy the template once.
3. If concurrency is saturated, wait for a slot to be released.

Release:

- Scrub mutable files (`src/script.rs`, build outputs).
- Retain incremental artifacts in the slot's `target-dir` for warm rebuilds.
- Evict LRU idle slots above `retain_copies`; active slots are never evicted.

For one `template-revision`, total slot count is bounded by `max_concurrent_builds`; slots simply
move between active and idle states. `retain_copies` controls how many idle slots are kept after
load subsides. `retain_copies` defaults to `max_concurrent_builds` to preserve warm artifacts
between bursts.

**SharedSource** (fallback): single source tree with a global lock, for debug workflows where
parallel builds are not needed.

#### Diagnostics

Builds use `--message-format=json`. Grunt parses the stream into a normalized model (see
[Integrator API](#integrator-api) for types). Raw stderr/stdout, toolchain details, and build
duration are also captured and returned.

---

### Vault (Execution Engine)

#### Runtime and Resource Limits

One `wasmtime::Engine` per `Grunt` instance, shared across all scripts and concurrent
executions. `Engine` is `Send + Sync`; sharing amortizes component/core-Wasm→native compilation
cost.

Each execution gets a dedicated `Store` with:

- Hard memory cap (`max_memory_bytes`) enforced via a `ResourceLimiter`.
- Hard timeout via epoch-based interruption (`execution_timeout`). Grunt enables epoch
  interruption, sets a per-`Store` epoch deadline, and runs a background ticker thread that calls
  `engine.increment_epoch()` every `epoch_interval`. Integrators configure `epoch_interval`, but
  Grunt owns ticker lifecycle and must join the thread on `Drop` (see
  [Open Questions](#open-questions-checklist)).
- Optional fuel metering.
- Bounded table/instance/memory counts.

Epoch interruption applies while guest Wasm is running. Blocking host calls need their own timeout
or cancellation strategy.

Because scripts compile with `panic = abort`, panics typically emit a panic message to stderr
before executing Wasm `unreachable`. Wasmtime surfaces this as a trap. `GruntError::Trap` includes
both the trap description and trailing captured stderr, making panics actionable for repair loops.

#### WASI Policy

WASI is capability-based and deny-by-default for host resources. `WasiPolicy::deny_all()` starts
with no filesystem preopens, no inherited environment, and no implicit stdio forwarding. Grunt
must apply clock/random behavior explicitly in policy wiring rather than relying on runtime
defaults.

Note: if clocks are disabled, scripts using `std::time::Instant`/`SystemTime` should fail
predictably (trap/error) and this behavior should be covered by tests.

Guest stdout/stderr is captured to a per-execution buffer (64 KiB cap) and returned alongside
the execution result, separate from the response payload. Output beyond 64 KiB is silently
truncated.

#### Caching

Two cache layers work in tandem:

**Primary (Grunt artifact cache):** component binaries and metadata stored under
`root_dir/cache/`,
indexed by redb at `root_dir/cache/index.redb`. Cache key = SHA-256(script source) combined with
`template-revision`. On a cache hit, compiler warnings from the original build are replayed
verbatim. The `template-revision` subsumes all inputs that would otherwise be individual key
components; any template change produces a new revision and invalidates all cached artifacts.

**Secondary (Wasmtime native-compilation cache):** component/core-Wasm→native cache at
`root_dir/cache/wasmtime/`. Eliminates repeated JIT/AOT overhead across restarts. Grunt enables
this explicitly at startup.

Eviction: configurable size limit (`cache_max_bytes`, default 512 MiB) with LRU eviction and
optional TTL (`cache_ttl`, default none). Typical scripts are 1–5 MiB; 512 MiB holds 100–500
unique compiled scripts. In-flight executions hold a reference-counted `Component`; evicting a
cache entry removes the on-disk artifact but does not interrupt running instances.

Artifact writes are atomic (`.tmp` → rename). On startup, Grunt removes leftover `.tmp` files
from prior crashes.

#### Directory Layout

```text
root_dir/
  grunt.lock                    # exclusive advisory process lock
  cache/
    startup-revision            # persisted template-revision marker
    index.redb                  # artifact cache index
    artifacts/<hash-prefix>/    # component binaries, keyed by cache-key hash
    wasmtime/                   # Wasmtime native-compilation cache
  workspace/
    template/                   # immutable template workspace
    pool/
      <template-revision>/
        <slot-id>/              # per-job workspace copies
```

Multiple `Grunt` instances sharing the same `root_dir` are not supported. `Grunt::new` acquires
an exclusive advisory lock on `grunt.lock`; a concurrent second instance returns an error with
an actionable message.

---

### Link (Host↔Guest Fidelity Bridge)

#### ABI

Scripts compile to `wasm32-wasip2` components. Grunt owns an internal WIT world and generates
both guest and host bindings from it. Integrators do not author WIT and do not call component
APIs directly.

Internal world shape (owned by Grunt):

```wit
package grunt:runtime;

interface host {
  // Dynamic host dispatch. payload is codex-encoded arguments/result.
  call: func(name: string, payload: list<u8>) -> result<list<u8>, list<u8>>;
}

world script {
  import host;
  export execute: func(payload: list<u8>) -> result<list<u8>, list<u8>>;
}
```

`execute(payload)` receives a `codex`-encoded request and returns `result<list<u8>, list<u8>>`:

- `ok(list<u8>)`: codex-encoded success payload (`Res`)
- `err(list<u8>)`: codex-encoded guest error payload (`GuestError`)

Decode failures follow the call direction: if the host cannot decode the guest's return bytes
(e.g. a schema mismatch not caught by `template-revision`), the result is `GruntError::HostError`.
If the guest cannot decode incoming request bytes, it traps. In practice,
`template-revision` invalidation prevents most schema drift. Decode failures can still occur when
callers call `bind()` with incorrect `Req`/`Res` types; those are integration errors and should
be caught by tests.

`declare_host_fns!` generates typed guest stubs that call the internal WIT import
`host.call(name, payload)`. `register_host_fn!` registers typed handlers in Grunt's host registry.
Integrators never specify component import names or WIT package paths directly.

This design uses WIT internally for component compatibility while keeping Rust-only APIs at the
integration boundary. Host and guest still share Rust type definitions for the business contract.

#### Codex Interface (Codec Boundary)

All wire encoding/decoding is localized to one module. `wincode` is only referenced inside this
boundary.
Codec decision: `wincode` for MVP.

```rust
pub mod codex {
    pub type Bytes = Vec<u8>;
    pub type Error = wincode::error::Error;

    pub fn encode<T: serde::Serialize>(value: &T) -> Result<Bytes, Error> {
        /* delegates to wincode */
    }

    pub fn decode<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T, Error> {
        /* delegates to wincode */
    }
}
```

`grunt-sdk`, `grunt-sdk-host`, and `GruntError::as_guest_error` call `codex::{encode, decode}`
and do not depend directly on `wincode` APIs.

#### `grunt-sdk` (guest)

```rust
// Attribute macro on the script entrypoint. Generates the component `execute`
// export and codex encode/decode glue for payload/result bytes.
// Scripts contain no serialization code, no unsafe, and no async.
#[grunt::main]
fn execute(req: Req) -> Result<Res, Err>   // standard: typed request and response

#[grunt::main]
fn execute()         -> Result<Res, Err>   // no input; useful for query-only scripts

#[grunt::main]
fn execute(req: Req)                       // fire-and-forget; internally Result<(), ()>
```

```rust
// Generates typed host-call stubs built on the internal WIT import
// host.call(name, payload) with automatic codex encode/decode.
// &T in a declaration is convenience syntax for ergonomic symmetry with normal Rust
// signatures. At the ABI boundary all arguments are serialized by value; the macro
// expands &T to an owned T for wire encoding. The host always receives an owned value
// regardless of whether the guest declaration uses a reference. &T does not reduce
// serialization cost.
grunt_sdk::declare_host_fns! {
    fn fetch_user(id: u64) -> Result<User, DbError>;
    fn save_user(user: &User) -> Result<(), DbError>;
}
```

#### `grunt-sdk-host` (host)

```rust
// Registers typed handlers in Grunt's internal host registry with codex
// encode/decode. Sync and async handlers are supported.
grunt_sdk::register_host_fn!(registry, "fetch_user",
    |state: &mut S, id: u64| async move { state.db.fetch_user(id).await }
);
```

Because Wasmtime's async support uses fiber-based stack switching, guest scripts call async host
functions from synchronous guest code (`db.fetch_user(42)?`). When the host future yields,
Wasmtime suspends the guest and resumes it when ready. No guest-side executor is required.

Wasmtime async support adds stack-switching overhead on host calls. Cost depends on workload and
deployment details; latency-sensitive integrators should benchmark their own call paths.

#### Shared Types

Shared types must implement `serde::Serialize + serde::DeserializeOwned` and should prefer
fixed-width integers (`u32`, `u64`, `i32`, `i64`) over `usize`/`isize` to keep the wire schema
explicit across a 32-bit guest and 64-bit host. Define them once in a crate referenced as a
`TemplateSpec.dependencies` path dependency or inline via `helpers_src`. Both the host binary and
the template workspace depend on this crate; host and guest cannot disagree on struct layout or
variant ordering — the Rust compiler enforces it on both sides at compile time.

#### `HostApi` and Host State

```rust
/// S is an integrator-defined per-execution state type (e.g. struct containing Arc<DbPool>).
/// S must be cheap to construct per-call; it should hold only Arc-wrapped resources.
pub trait HostApi<S>: Send + Sync {
    fn register(&self, registry: &mut HostRegistry<S>) -> anyhow::Result<()>;
}

pub struct HostRegistry<S> { /* ... */ }

// Built-in no-op for integrators with no host functions.
impl<S: Send + Sync + 'static> HostApi<S> for () {
    fn register(&self, _: &mut HostRegistry<S>) -> anyhow::Result<()> { Ok(()) }
}
```

Grunt builds `HostRegistry<S>` once at `Grunt::new` by calling `HostApi::register()`. At runtime,
the internal WIT import `host.call(name, payload)` dispatches through this registry. Per-call
state `S` is placed in a fresh `Store` per execution.

Internally, Grunt uses `wasmtime::component::Linker<S>` and bindings generated with
`wasmtime::component::bindgen!` to wire the WIT world to guest components.

---

### Architecture Defaults

| Concern                               | Default                                                              |
| ------------------------------------- | -------------------------------------------------------------------- |
| Workspace isolation                   | `WorkspaceMode::PerJobCopyPool`                                      |
| Pool slot retention                   | `retain_copies = max_concurrent_builds`                              |
| Template updates                      | host restart only; no hot mutation                                   |
| Cache invalidation on template change | full clear before serving requests                                   |
| Compilation                           | single-phase: `cargo build --target wasm32-wasip2`                   |
| Toolchain                             | system-installed; preflight validation on `Grunt::new`               |
| Hardening                             | unsafe forbidden in script source, `panic = abort`, threads disabled |
| Compiler profile                      | `opt-level = 1`, `lto = off`, `debuginfo = 1`                        |
| Performance tuning                    | one global mode toggle (balanced vs max-perf); no per-script tuning  |
| ABI                                   | `wasm32-wasip2` component; internal WIT world hidden by `grunt-sdk`  |
| Wire codec                            | `wincode`, accessed only through the `codex` module                  |
| WASI                                  | deny-all by default                                                  |
| Guest entrypoint                      | `#[grunt::main]` attribute macro                                     |
| Wasmtime native cache                 | enabled at `root_dir/cache/wasmtime/`                                |
| Startup warmup build                  | enabled; disable via `GruntConfig::skip_warmup`                      |

## Integrator API

`Grunt<S>` is `Send + Sync` and designed to be shared across async tasks via `Arc<Grunt<S>>`.
The API is async-only; integrators needing a synchronous wrapper can use
`tokio::runtime::Handle::block_on` or equivalent.

### Configuration

```rust
/// Top-level configuration. All resource-limit and cache fields have sensible defaults;
/// only root_dir and host are required.
pub struct GruntConfig<S> {
    /// Directory for all persistent state: caches, workspace pool, and process lock.
    pub root_dir:              PathBuf,

    /// Maximum number of concurrent Cargo builds. Determines workspace pool size.
    pub max_concurrent_builds: usize,

    pub workspace_mode:        WorkspaceMode,
    pub template:              TemplateSpec,
    pub wasi_policy:           WasiPolicy,

    /// Host function registrar. Use `Box::new(())` when no host functions are needed.
    pub host:                  Box<dyn HostApi<S>>,

    /// Hard timeout per execute() call. Default: 30 s.
    pub execution_timeout:     std::time::Duration,

    /// Hard Wasm linear memory cap per execution. Default: 256 MiB.
    pub max_memory_bytes:      usize,

    /// Maximum on-disk artifact cache size. LRU eviction applies above this limit.
    /// Default: 512 MiB (~100–500 typical scripts at 1–5 MiB each).
    pub cache_max_bytes:       u64,

    /// Artifact cache TTL. Default: None (entries live until evicted by size).
    pub cache_ttl:             Option<std::time::Duration>,

    /// Epoch tick interval; controls timeout granularity. Default: 10 ms.
    pub epoch_interval:        std::time::Duration,

    /// Skip the startup warmup build. Default: false.
    /// Set true in CI or test environments where cold-build latency is acceptable.
    pub skip_warmup:           bool,
}

pub enum WorkspaceMode {
    /// Single source tree with a global lock. For debug workflows only.
    SharedSource,
    /// Isolated per-job source trees from a bounded pool. Default.
    PerJobCopyPool {
        /// Idle slots to retain per template-revision. Default: max_concurrent_builds.
        retain_copies: usize,
    },
}

/// Curated template configuration. Scripts can replace src/script.rs but cannot
/// influence anything declared here.
pub struct TemplateSpec {
    pub dependencies:   Vec<Dependency>,

    /// Map of relative path → Rust source compiled verbatim into the template workspace.
    /// Content is part of template-revision; any change forces full cache invalidation.
    pub helpers_src:    std::collections::HashMap<std::path::PathBuf, String>,

    pub compile_policy: CompilePolicy,
}

pub struct Dependency {
    pub name:     String,
    /// Semver requirement. Ignored for path/git sources.
    pub version:  String,
    pub source:   DependencySource,
    pub features: Vec<String>,
}

pub enum DependencySource {
    CratesIo,
    Git { url: String, rev: Option<String> },
    Path { path: PathBuf },
}

/// Compile-time hardening policy. All fields default to the stricter option.
pub struct CompilePolicy {
    /// Forbid `unsafe` in script source. Generated ABI glue may still use the minimal
    /// unsafe required by generated component bindings. Default: true.
    pub forbid_unsafe:    bool,

    /// Compile with `panic = abort`. Guest panics surface as traps, not unwinds. Default: true.
    pub panic_abort:      bool,

    /// Disable threads in the Wasm target. Default: true.
    pub threads_disabled: bool,

    /// Additional macro names to reject at token-scan time before invoking Cargo.
    /// Best-effort filter for hallucinated code; not a security boundary. Default: [].
    pub banned_macros:    Vec<String>,
}

impl Default for CompilePolicy {
    fn default() -> Self {
        Self { forbid_unsafe: true, panic_abort: true, threads_disabled: true, banned_macros: vec![] }
    }
}

/// Capability-based WASI policy. Constructed via builder; default is deny-all.
/// Without with_clocks(), scripts cannot use std::time::Instant or SystemTime.
pub struct WasiPolicy { /* ... */ }

impl WasiPolicy {
    pub fn deny_all() -> Self { /* ... */ }
    pub fn with_readonly_preopen(mut self, path: impl Into<PathBuf>) -> Self { /* ... */ }
    pub fn with_env(mut self, key: &str, value: &str) -> Self { /* ... */ }
    pub fn with_clocks(mut self) -> Self { /* ... */ }
    pub fn with_random(mut self) -> Self { /* ... */ }
}
```

### Script Lifecycle

```rust
impl<S: Send + Sync + 'static> Grunt<S> {
    /// Initialize Grunt: validate toolchain, check template-revision, clear stale caches,
    /// run cargo fetch, and optionally run a warmup build. Fails fast on any error.
    pub async fn new(config: GruntConfig<S>) -> Result<Self, GruntError> { /* ... */ }

    /// Compile a script: hash source → cache lookup → cargo build on miss.
    /// Returns CompiledScript on success or GruntError::CompileError on type/syntax failure.
    pub async fn prepare(&self, source: impl Into<String>) -> Result<CompiledScript, GruntError> { /* ... */ }
}

/// Handle to a successfully compiled script. State-independent; cheap to clone and cache.
pub struct CompiledScript {
    pub id:        ScriptId,
    pub component_hash: [u8; 32],
    /// Compiler warnings replayed verbatim on cache hits.
    pub warnings:  Vec<Diagnostic>,
    /* ... */
}

impl CompiledScript {
    /// Fix the host state and request/response types for subsequent executions.
    ///
    /// No type validation occurs at bind time — a Req/Res mismatch surfaces as a decode
    /// error at runtime. Verify the binding is correct with integration tests.
    pub fn bind<S, Req, Res>(&self) -> PreparedScript<S, Req, Res>
    where
        Req: serde::Serialize + 'static,
        Res: serde::de::DeserializeOwned + 'static,
        S: Send + Sync + 'static,
    { /* ... */ }
}

/// Typed execution handle. The same PreparedScript may be called concurrently.
/// Each call instantiates a fresh Store with its own resource limits and host state.
pub struct PreparedScript<S, Req, Res> {
    pub id: ScriptId,
    /* ... */
}

impl<S, Req, Res> PreparedScript<S, Req, Res>
where
    Req: serde::Serialize,
    Res: serde::de::DeserializeOwned,
{
    /// Execute the compiled script with a typed request and caller-provided host state.
    /// host_state is taken by value; S should be cheap to move (hold only Arc-wrapped resources).
    pub async fn execute(&self, req: Req, host_state: S) -> Result<Res, GruntError> { /* ... */ }
}

/// Stable script identity derived from the cache key hash.
/// Display: full lowercase hex. Debug: first 8 hex chars (matches observability labels).
pub struct ScriptId([u8; 32]);

impl ScriptId {
    pub fn as_bytes(&self) -> &[u8; 32] { &self.0 }
    pub fn to_hex(&self) -> String { /* ... */ }
}

impl std::fmt::Display for ScriptId { /* full lowercase hex */ }
impl std::fmt::Debug   for ScriptId { /* first 8 hex chars  */ }
```

### Diagnostics and Errors

```rust
pub struct CompileReport {
    pub schema_version: u32,
    pub toolchain:      ToolchainInfo,
    pub diagnostics:    Vec<Diagnostic>,
    pub summary:        DiagnosticSummary,
    pub raw:            RawOutput,
}

impl CompileReport {
    /// Serialize to the canonical versioned JSON schema (see Error Model section).
    pub fn to_json(&self) -> String { /* ... */ }
}

pub struct Diagnostic {
    pub level:    DiagnosticLevel,
    pub code:     Option<String>,       // e.g. "E0308"
    pub message:  String,
    pub spans:    Vec<DiagnosticSpan>,
    pub rendered: Option<String>,       // human-readable snippet; useful for debugging
}

pub struct DiagnosticSpan {
    /// "src/script.rs" for user code; "src/lib.rs" for generated wrapper errors.
    /// LLM repair loops should filter to file == "src/script.rs".
    pub file:         String,
    pub line_start:   u32, pub column_start: u32,
    pub line_end:     u32, pub column_end:   u32,
    pub label:        Option<String>,
    pub is_primary:   bool,
    pub code_frame:   Option<CodeFrame>,
}

pub struct CodeFrame {
    pub start_line: u32,
    pub lines:      Vec<String>,   // pre-rendered annotated source lines
}

pub enum DiagnosticLevel { Error, Warning, Note, Help }
pub struct DiagnosticSummary { pub errors: u32, pub warnings: u32 }
pub struct ToolchainInfo     { pub rustc: String, pub cargo: String }
pub struct RawOutput         { pub stderr: String, pub stdout: String }

#[derive(Debug)]
pub enum GruntError {
    /// Compilation failed. Use report.to_json() to feed a structured error to an LLM.
    /// Filter spans to file == "src/script.rs" to exclude generated wrapper noise.
    CompileError(CompileReport),

    /// Guest returned a structured error. Bytes are codex-encoded.
    /// Use as_guest_error::<E>() to decode into an integrator-defined type.
    GuestError(Vec<u8>),

    /// Wasm trap (out-of-bounds, unreachable, etc.).
    /// For panic = abort builds, captured_stderr contains the panic file, line, and message
    /// written to stderr before the unreachable instruction — directly actionable for repair.
    Trap {
        message:         String,
        captured_stderr: String,
    },

    /// Epoch deadline (execution_timeout) reached.
    Timeout,

    /// Host-side failure: linking, encode/decode, I/O, or a catchable host-function panic.
    /// Host function panics are host bugs and must be covered by integration tests.
    /// When panic unwinding is enabled, catchable panics are surfaced here.
    /// Hosts built with panic = abort terminate the process on panic; that mode is
    /// incompatible with in-process panic isolation.
    HostError(anyhow::Error),
}

impl GruntError {
    /// Decode a GuestError payload into a typed integrator-defined error value.
    /// Returns None if this is not the GuestError variant.
    pub fn as_guest_error<E: serde::de::DeserializeOwned>(&self) -> Option<Result<E, codex::Error>> {
        match self {
            GruntError::GuestError(bytes) => Some(codex::decode(bytes)),
            _ => None,
        }
    }
}
```

**API constraints (MVP):** The API is typed-only — there is no `execute_bytes` escape hatch.
Resource limits (`execution_timeout`, `max_memory_bytes`) are global; there are no per-call
overrides. Instance pooling (reusing a `Store` across calls) is deferred until benchmarks
demonstrate it is needed.

### Usage Pattern

```rust
// Initialize once; share across tasks via Arc<Grunt<S>>.
let grunt = Grunt::new(GruntConfig::<HostState> {
    root_dir:              PathBuf::from("./grunt_data"),
    max_concurrent_builds: 4,
    workspace_mode:        WorkspaceMode::PerJobCopyPool { retain_copies: 4 },
    template:              TemplateSpec { /* ... */ },
    wasi_policy:           WasiPolicy::deny_all(),
    host:                  Box::new(MyHostApi::new()),
    ..GruntConfig::default()
}).await?;

// Compile (cache lookup → cargo build on miss).
let compiled: CompiledScript = match grunt.prepare(llm_source).await {
    Ok(s)                            => s,
    Err(GruntError::CompileError(r)) => return handle_llm_fix(r.to_json()),
    Err(e)                           => return Err(e.into()),
};

// Bind types once; reuse the PreparedScript for multiple concurrent executions.
let script = compiled.bind::<HostState, MyReq, MyRes>();
let result: MyRes = script.execute(my_request, my_host_state).await?;
```

## Worked Example: Host Database API

This section walks end-to-end through a concrete example. The integrator exposes a `Db` struct
with two operations: `fetch_user(id) -> User` and `save_user(user)`. Scripts fetch a user, modify
it, and save it back. The example covers: (a) host API and type definitions, (b) compilation,
(c) execution flow, and (d) the role `grunt-sdk` plays.

### (a) Host Definition

#### Step 1: Define Shared Types

```rust
// types/src/lib.rs  (included as a path dependency in TemplateSpec)
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone)]
pub struct User { pub id: u64, pub name: String, pub email: String, pub active: bool }

#[derive(Serialize, Deserialize)]
pub enum DbError { NotFound(String), PermissionDenied(String), Internal(String) }

#[derive(Serialize, Deserialize)]
pub struct UpdateUserRequest  { pub user_id: u64, pub new_name: String }

#[derive(Serialize, Deserialize)]
pub struct UpdateUserResponse { pub updated_user: User }

#[derive(Serialize, Deserialize)]
pub enum GuestError { Db(DbError), InvalidInput(String) }
```

The same crate is compiled into both the template workspace (guest) and linked into the host
binary. There is one definition; host and guest cannot disagree on field layout or variants.

#### Step 2: Write `helpers_src`

The integrator provides `helpers.rs` via `TemplateSpec.helpers_src`. This is the only file
the script author's `Db` calls go through.

```rust
// src/helpers.rs — compiled into the template workspace via TemplateSpec.helpers_src
use crate::prelude::*;

grunt_sdk::declare_host_fns! {
    fn fetch_user(id: u64) -> Result<User, DbError>;
    fn save_user(user: &User) -> Result<(), DbError>;
}

pub struct Db;
impl Db {
    pub fn connect() -> Self { Db }
    pub fn fetch_user(&self, id: u64)    -> Result<User, DbError> { fetch_user(id) }
    pub fn save_user(&self, user: &User) -> Result<(), DbError>   { save_user(user) }
}
```

#### Step 3: Implement `HostApi`

```rust
use my_app_types::{User, DbError};

struct DbHostImpl;

struct HostState { pool: Arc<PgPool> }

impl DbHostImpl {
    async fn fetch_user(pool: &PgPool, id: u64) -> Result<User, DbError> {
        let row = pool
            .query_one("SELECT id, name, email, active FROM users WHERE id = $1", &[&(id as i64)])
            .await
            .map_err(|_| DbError::Internal("query failed".into()))?;
        Ok(User { id, name: row.get("name"), email: row.get("email"), active: row.get("active") })
    }

    async fn save_user(pool: &PgPool, user: &User) -> Result<(), DbError> {
        pool.execute(
            "UPDATE users SET name=$1, email=$2, active=$3 WHERE id=$4",
            &[&user.name, &user.email, &user.active, &(user.id as i64)],
        )
        .await
        .map_err(|_| DbError::Internal("write failed".into()))?;
        Ok(())
    }
}

impl HostApi<HostState> for DbHostImpl {
    fn register(&self, registry: &mut HostRegistry<HostState>) -> anyhow::Result<()> {
        grunt_sdk::register_host_fn!(registry, "fetch_user",
            |state: &mut HostState, id: u64| async move {
                DbHostImpl::fetch_user(&state.pool, id).await
            }
        );
        grunt_sdk::register_host_fn!(registry, "save_user",
            |state: &mut HostState, user: User| async move {
                DbHostImpl::save_user(&state.pool, &user).await
            }
        );
        Ok(())
    }
}
```

#### Step 4: Configure Grunt

```rust
let grunt = Grunt::new(GruntConfig::<HostState> {
    root_dir:              PathBuf::from("./grunt_data"),
    max_concurrent_builds: 4,
    workspace_mode:        WorkspaceMode::PerJobCopyPool { retain_copies: 4 },
    template: TemplateSpec {
        dependencies: vec![
            Dependency {
                name:     "my-app-types".into(),
                version:  "*".into(), // ignored for path dependencies
                source:   DependencySource::Path { path: PathBuf::from("../types") },
                features: vec![],
            },
        ],
        helpers_src:    [("src/helpers.rs".into(), include_str!("helpers.rs").into())].into_iter().collect(),
        compile_policy: CompilePolicy::default(),
    },
    wasi_policy: WasiPolicy::deny_all(),
    host:        Box::new(DbHostImpl),
    ..GruntConfig::default()
}).await?;
```

`Grunt::new` reads the helpers source, generates and builds the template workspace, computes
`template-revision`, acquires the process lock, and runs the warmup build.

### (b) Compilation

When `grunt.prepare(source)` is called, the workspace already has shared types, `grunt-sdk`
stubs for `fetch_user` and `save_user`, and `src/helpers.rs` with the `Db` wrapper. The script
is written to `src/script.rs`:

```rust
use prelude::*;  // User, Db, UpdateUserRequest, UpdateUserResponse, GuestError

#[grunt::main]
fn execute(req: UpdateUserRequest) -> Result<UpdateUserResponse, GuestError> {
    let db = Db::connect();
    let mut user = db.fetch_user(req.user_id)?;
    user.name = req.new_name;
    db.save_user(&user)?;
    Ok(UpdateUserResponse { updated_user: user })
}
```

No `unsafe`, no serde, no `async`. `db.fetch_user(42)` calls the generated stub, which encodes
the argument with `codex` (wincode-backed), calls the internal WIT host dispatch import, and
decodes the return to
`Result<User, DbError>`.

`cargo build` validates and compiles in one pass. Type errors stop before final codegen and are
returned as normalized diagnostics. On success, the output is a single self-contained
`wasm32-wasip2` component.

### (c) Execution

```rust
let response: UpdateUserResponse = script.execute(
    UpdateUserRequest { user_id: 42, new_name: "Alice Smith".into() },
    HostState { pool: pool.clone() },
).await?;
```

Runtime data flow:

```text
Host
  │  grunt_sdk encodes UpdateUserRequest → bytes
  ▼  call execute(payload)
Script component instance
  │  grunt_sdk decodes bytes → UpdateUserRequest
  │  db.fetch_user(42)
  │    └─▶ grunt_sdk encodes u64 → bytes; call host.call("fetch_user", payload)
  │          └─▶ Grunt host registry dispatch → DbHostImpl::fetch_user(42) → SQL → User
  │                └─▶ grunt_sdk encodes User → bytes; returned to guest callsite
  │  user.name = "Alice Smith"
  │  db.save_user(&user)
  │    └─▶ grunt_sdk encodes User → bytes; call host.call("save_user", payload)
  │          └─▶ Grunt host registry dispatch → DbHostImpl::save_user(user) → SQL write → Ok(())
  │  return Ok(UpdateUserResponse { updated_user: user })
  │  grunt_sdk encodes Result → bytes
  ▼
Host  ←  grunt_sdk decodes bytes → UpdateUserResponse
```

Instantiation sequence per call:

1. Retrieve `Component` from cache (component/core-Wasm → native via Wasmtime cache).
2. Create a `Store` with resource limits and caller-provided `HostState`.
3. Instantiate via the pre-built component linker and generated bindings.
4. Call `execute(payload)`.

### (d) `grunt-sdk`'s Role

**Type contract enforcement.** Shared types are defined once and depended on by both sides. Host
and guest cannot disagree on struct layout or variant ordering — the Rust compiler enforces it at
build time.

**Invisible serialization.** `declare_host_fns!` and `#[grunt::main]` hide all encode/decode
behind typed Rust function signatures. Scripts call `db.fetch_user(42)` and receive
`Result<User, DbError>`. No serialization code appears in integrator or script code.

**Cache invalidation signal.** `helpers_src` content is part of `template-revision`. Any change
to helpers — adding a host function, changing a type, adjusting a wrapper — produces a new
revision, invalidating all cached artifacts and forcing a full rebuild.

## Compilation Pipeline

A single `prepare()` call flows through these stages:

1. **Acquire isolated workspace**
   - Use startup `template-revision`.
   - Reuse an idle pool slot, or copy the template on miss.

2. **Validate source**
   - Write script source verbatim to `src/script.rs` (no semantic rewriting preserves rustc
     span accuracy).
   - Reject external `mod` declarations (`mod foo;` without inline body) and `#[path=...]` on
     `mod` items to prevent multi-file inclusion. Inline module bodies (`mod foo { ... }`) are
     permitted.
   - Block `include!`, `include_str!`, `include_bytes!`, `env!`, and `option_env!` by default.
     `include!` is flagged explicitly because it can inject arbitrary code from the filesystem.
   - Enforce `forbid_unsafe` and `banned_macros` from `CompilePolicy`.
   - All validation is a token scan (not full AST parse) — sufficient for the hallucinated-code
     threat model. A `syn`-based parse is the upgrade path for stricter enforcement.

3. **Compute cache key**
   - Key = SHA-256(script source) combined with `template-revision`.

4. **Cache lookup**
   - Hit: return `CompiledScript` with `warnings` replayed from stored metadata.

5. **Compile**
   - Run `cargo build --target wasm32-wasip2 --frozen --message-format=json`
     using `tokio::process::Command` (not `std::process::Command`) to avoid blocking the async
     executor thread pool.
   - `rustc` short-circuits after analysis on type errors, skipping LLVM codegen — the speed of
     `cargo check` on failure without the overhead of double-parsing on success.
   - On failure: parse JSON stream, return `GruntError::CompileError`.
   - On success: validate the component world shape (export `execute(payload)` and import
     `host.call(name, payload)`).

6. **Persist artifacts**
   - Write component bytes and full diagnostic metadata atomically (`.tmp` → rename).
   - Optionally serialize precompiled Wasmtime `Component` blobs for fast reload on restart. Keep
     this independent from Wasmtime's own cache and benchmark whether both layers are needed.

7. **Release workspace slot**
   - Scrub mutable files; return slot to pool.
   - Evict LRU idle slots above `retain_copies`.

## Execution Pipeline

A single `PreparedScript::execute()` call:

1. **Load component**
   - Retrieve `Component` from cache (Wasmtime compiles component/core-Wasm → native on first
     load; subsequent calls share the resident `Component`).

2. **Instantiate**
   - Create a per-call `Store` with resource limits and caller-provided host state `S`.
   - Instantiate via the pre-built component linker. The host registry captures shared resources
     at registration time; per-call `S` flows in via `Store::new(engine, host_state)` and is
     accessed inside handlers via `store.data_mut()`.

3. **Invoke**
   - Encode `Req` → bytes via `grunt-sdk` codec.
   - Call component export `execute(payload)`; decode `result<list<u8>, list<u8>>`.
   - `ok(payload)`: decode payload → `Res`. `err(payload)`: return `GruntError::GuestError(bytes)`.
   - Host function calls are dispatched via the internal WIT import `host.call`.

4. **Classify outcome**
   - `success` — typed response decoded from payload
   - `guest_error` — guest returned a structured error; integrator decodes via `as_guest_error`
   - `trap` — Wasm trap (out-of-bounds, unreachable); `panic = abort` panics appear here
   - `timeout` — epoch deadline reached
   - `host_error` — linking failure, encode/decode error, I/O error, or catchable host panic

## Error Model

Compile errors are returned as a structured `CompileReport` via `GruntError::CompileError`. The
JSON schema is versioned and stable:

```json
{
  "status": "compile_error",
  "schema_version": 1,
  "toolchain": { "rustc": "…", "cargo": "…" },
  "diagnostics": [
    {
      "level": "error",
      "code": "E0308",
      "message": "mismatched types: expected `String`, found `i32`",
      "spans": [
        {
          "file": "src/script.rs",
          "line_start": 12,
          "column_start": 5,
          "line_end": 12,
          "column_end": 18,
          "label": "expected `String`, found `i32`",
          "is_primary": true,
          "code_frame": {
            "start_line": 10,
            "lines": [
              "10 | ...",
              "11 | ...",
              "12 | let x: String = 1;",
              "   |                ^^^"
            ]
          }
        }
      ],
      "rendered": "error[E0308]: mismatched types\n  --> src/script.rs:12:5\n   ..."
    }
  ],
  "summary": { "errors": 1, "warnings": 0 },
  "raw": { "stderr": "…", "stdout": "…" }
}
```

LLM repair loops should filter diagnostics to `file == "src/script.rs"` to exclude errors in the
generated wrapper (`src/lib.rs`). Grunt does not ship an LLM prompt formatter; shaping this JSON
into a repair prompt is application-specific.

## Security Model

### Threat Model

- Scripts are untrusted and may be malicious or buggy, but MVP is tuned for non-adversarial
  (hallucinated/buggy) input quality.
- Integrator-supplied template inputs (`TemplateSpec`, including dependencies and prelude) are
  trusted configuration.
- Grunt is not a hardened defense against compiler/toolchain/kernel zero-days.
- Public/adversarial deployment is out of scope unless integrators add external OS/container
  sandboxing around compilation and execution.

### Compile-Time Boundary

Scripts cannot influence `Cargo.toml`, `Cargo.lock`, the dependency graph, `src/prelude.rs`,
or which build scripts/proc-macros are present. Per-script builds mutate only `src/script.rs`
and run with `--frozen`.

**Pre-compilation static analysis** (token scan on `src/script.rs`):

- External `mod` declarations (`mod foo;` without inline body) and `#[path=...]` on `mod` items
  are rejected to prevent multi-file inclusion.
- `include!`, `include_str!`, `include_bytes!`, `env!`, and `option_env!` are blocked by
  default. `include!` is called out explicitly because it reads and inlines a Rust source file,
  which could inject arbitrary code from the host filesystem.

**Compile-time risk from `TemplateSpec` dependencies:**

- `proc-macro` crates and `build.rs` scripts execute code during compilation.
- These are allowed when present in trusted `TemplateSpec` dependencies; integrators that include
  them accept elevated compile-time risk.
- Because `rustc` runs natively on the host, a determined adversary could embed host filesystem
  content into the component artifact (e.g. encoding it as a static byte array). The blocked-macro
  list
  reduces the attack surface for hallucinated code but is not a complete defense against
  deliberate exfiltration.

**Countermeasures for high-risk environments:** wrap the Grunt host process in an OS-level
sandbox:

- **Linux:** `bwrap` (Bubblewrap), `firejail`, `seccomp`, or gVisor.
- **Containers:** run the compilation pool in an ephemeral, network-isolated Docker/gVisor
  container with a read-only root filesystem.

Grunt itself does not shell out to `bwrap` or Docker; true adversarial sandboxing is an
integrator-level deployment concern.

### Runtime Containment

- WASI capabilities: deny-by-default
- Hard memory cap per execution (`max_memory_bytes`)
- Hard timeout via epoch interruption (`execution_timeout`)
- Bounded host function surface
- No determinism guarantees across runs/machines

### Default Hardening

Active unless explicitly overridden:

- `unsafe` is forbidden in `src/script.rs`; generated ABI glue may use the minimal unsafe
  required by generated component bindings.
- `panic = abort`
- Threads disabled

## Operations and Quality

### Observability

Grunt emits structured events via `tracing` spans. No subscriber is configured; integrators wire
up their own.

| Metric                           | Labels                                                           | Description                       |
| -------------------------------- | ---------------------------------------------------------------- | --------------------------------- |
| `grunt.build.duration_ms`        | `phase` (`lookup`/`build`), `result` (`success`/`error`)         | Build phase duration              |
| `grunt.build.cache_hits_total`   | —                                                                | Artifact cache hits               |
| `grunt.build.cache_misses_total` | —                                                                | Artifact cache misses             |
| `grunt.execute.duration_ms`      | `result` (`success`/`guest_error`/`trap`/`timeout`/`host_error`) | Per-call execution time           |
| `grunt.execute.timeouts_total`   | —                                                                | Epoch-interrupted executions      |
| `grunt.execute.traps_total`      | —                                                                | Wasm traps (includes panics)      |
| `grunt.cache.size_bytes`         | —                                                                | On-disk artifact cache size       |
| `grunt.cache.evictions_total`    | —                                                                | LRU evictions from artifact cache |

Script identity is tracked by the first 8 hex characters of the `ScriptId` (enough to correlate
log entries without high-cardinality label explosion).

### Testing Strategy

- Golden tests for diagnostic normalization (compile known broken snippets).
- Property tests for cache key stability.
- Concurrency tests: parallel `prepare` + `execute`.
- Fault injection: kill builds mid-flight; verify cache index consistency.
- Sandbox tests: infinite loop (timeout), allocation bomb (memory cap), huge stdout (truncation),
  recursion/stack overflow, host function panic.
- Performance harness: cold build, warm build, cache hit, instantiation, call latency.

## Open Questions Checklist

### ABI and SDK

- [ ] **Artifact size benchmark:** measure a realistic `wasm32-wasip2` component with serde +
      wincode + shared types + script logic. If artifacts are consistently >3 MB, revisit whether
      a two-phase (base + logic) compile strategy is worth the complexity.
- [ ] **`grunt-sdk` vs `grunt-sdk-host` packaging:** resolve as two separately published crates
      (`grunt-sdk` / `grunt-sdk-host`) or one crate with a `host` feature gate. Two crates
      avoids leaking host dependencies (Wasmtime) into guest builds.
- [ ] **Codex contract tests:** add golden compatibility tests for `codex::{encode, decode}`
      across host↔guest roundtrips and cache replay to prevent accidental wire-format drift.

### Platform

- [ ] **Internal WIT versioning policy:** define how Grunt versions `wit/grunt-runtime.wit` and
      enforces compatibility between cached artifacts and runtime bindings.
- [ ] **Toolchain gating for `wasip2`:** specify minimum supported versions for Rust, Wasmtime,
      and WIT binding generators; fail fast with actionable errors when unsupported.

### API Design

- [ ] **Typed-handle split rollout:** implement and document the `CompiledScript` +
      `PreparedScript<S, Req, Res>` API shape across all examples and migration notes.
- [ ] **Bind-time host-state type safety:** `CompiledScript::bind` currently permits any `S`.
      Decide whether `CompiledScript` should carry `S` from `Grunt<S>` to prevent mismatches at
      compile time.
- [ ] **`execute` host state ownership:** document that `S` must be cheap to move (contain only
      `Arc`-wrapped resources). Consider whether a factory `impl Fn() -> S` signature would be
      cleaner.
- [ ] **`Dependency` convenience constructors:** decide whether to add ergonomic constructors
      (`crates_io`, `git`, `path`) or keep explicit struct literals.
- [ ] **`GruntConfig` validation:** specify `Grunt::new` behavior for degenerate inputs:
      `max_concurrent_builds = 0`, `retain_copies = 0`, empty `root_dir`. Fail fast with
      actionable errors or clamp to minimums.
- [ ] **`prepare()` call coalescing:** concurrent `prepare()` calls with the same source hash
      (all cache misses) each spawn a separate Cargo invocation. Decide whether to coalesce
      in-flight compilations for identical cache keys.
- [ ] **`prepare()` async cancellation safety:** behavior when the `prepare()` future is dropped
      mid-build is unspecified. Define: kill the subprocess, detach and complete in background,
      or leak the slot until timeout.
- [ ] **`GuestError` decoding ergonomics:** `GruntError::GuestError(Vec<u8>)` exposes the
      codex encoding as a user-visible detail. Consider a typed `GruntError<E>` with `E` as a
      config-level type parameter to decode guest errors automatically.

### Vault

- [ ] **Component artifact size limit:** a monomorphization-heavy script could produce a very large
      artifact. Add a configurable `max_artifact_bytes` limit (in `CompilePolicy` or
      `GruntConfig`) and fail compilation if exceeded before persisting.
- [ ] **Precompiled component serialization default:** step 6 of the compilation pipeline marks
      Wasmtime component serialization as optional. Benchmark it against Wasmtime's native cache
      and decide whether this layer should be default-on, opt-in, or removed.
- [ ] **Graceful shutdown / `Drop` behavior:** unspecified what happens when `Grunt` is dropped
      with active builds in flight. Define: does `Drop` wait for active builds, cancel them, or
      leave workspace copies dirty? The process lock, redb index, and epoch-ticker background
      thread all need clean-close semantics. A leaked ticker that outlives intended shutdown is a
      lifecycle bug and complicates operational diagnostics.

### Forge / Cache

- [ ] **Workspace pool crash recovery:** a crash during workspace copy leaves the destination
      partially copied. On startup, validate pool slot integrity (e.g. a completion marker file)
      and discard incomplete slots.
- [ ] **Cache clear partial failure:** if `Grunt::new` begins clearing a stale cache but fails
      partway (disk full, I/O error), subsequent startup encounters a mixed-state cache. Specify
      behavior: retry on next startup, fail fast, or best-effort recovery.
- [ ] **Path-dependency fingerprinting:** specify the exact digest algorithm and scope for
      `template-revision` (canonicalization and symlink handling for full-content startup hashing).

### Security

- [ ] **Compilation-isolation feasibility scan:** investigate whether a non-native compiler
      execution model is realistic for Grunt's threat model. A Wasm-hosted `rustc` path is
      currently speculative and likely blocked on upstream toolchain support.

### Documentation

- [ ] **Integrator responsibility matrix:** document explicitly what Grunt guarantees vs what
      integrators must handle.
