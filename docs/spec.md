# Grunt: High-Fidelity Rust Scripting Engine

**Status:** Draft

Grunt is a Rust library for managing the lifecycle of LLM-generated Rust "scripts": compile them
quickly to WebAssembly, return structured compiler feedback suitable for automated self-correction,
and execute the result inside a resource-limited sandbox.

## Table of Contents

- [Goals](#goals)
- [Non-Goals](#non-goals)
- [Terminology](#terminology)
- [Architecture](#architecture)
  - [Forge (Compilation Engine)](#forge-compilation-engine)
  - [Vault (Execution Engine)](#vault-execution-engine)
  - [Link (Host↔Guest Fidelity Bridge)](#link-hostguest-fidelity-bridge)
  - [Architecture Defaults (MVP)](#architecture-defaults-mvp)
- [Worked Example: Host Database API](#worked-example-host-database-api)
- [Integrator API](#integrator-api)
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

- **Script**: user/LLM-provided Rust source compiled to a Wasm artifact plus metadata.
- **Forge**: compilation subsystem (workspace, build orchestration, diagnostics).
- **Vault**: execution subsystem (Wasmtime engine, instantiation, limits, caching of compiled
  artifacts).
- **Link**: host↔guest ABI and SDK surface.
- **Artifact cache**: persisted mapping from compilation inputs → (wasm bytes, compiled module
  bytes, metadata).
- **Workspace copy pool**: reusable per-job workspace copies keyed by `template-revision`.
- **template-revision**: a hash of all inputs that determine whether a workspace copy is still
  valid (template manifests and generated wrapper sources, lockfile, resolved dependency
  fingerprints including path-dependency content digests, toolchain, compile-policy, Grunt
  version). Computed once at startup and treated as immutable for the process lifetime.
  For path dependencies, Grunt fingerprints canonicalized file contents at startup; changes are
  observed only after process restart.
- **TemplateSpec**: integrator-supplied configuration that defines the curated dependency set,
  helper source, and compile policy for the managed workspace. Trusted input; scripts cannot
  influence it.
- **Shared types**: integrator-defined Rust types (structs, enums) shared between host and guest.
  All must implement `serde::Serialize + serde::DeserializeOwned`. Typically shipped as a path
  dependency in `TemplateSpec` or inline via `helpers_src`. Single source of truth for the
  host↔guest type contract.

## Architecture

### Forge (Compilation Engine)

#### Persistent Workspace

Grunt maintains a managed Cargo workspace under `root_dir/`.

- The workspace contains a **template crate** with pinned, curated dependencies.
- Scripts can replace source files but cannot add or change dependencies.
- Per compilation, Grunt overwrites only `src/script.rs` and invokes Cargo.
- Rationale: Cargo reuses incremental artifacts and prebuilt dependencies, reducing rebuild latency.

#### Template Project Contract

Grunt constructs the template crate from a trusted integrator config (`TemplateSpec`) at startup.
Untrusted scripts are never allowed to influence manifest generation or dependency resolution.

Integrator-controlled inputs (`TemplateSpec`):

- dependency set (crate, version requirement, source, features) for script-visible crates;
  typically includes a shared types crate and any libraries the prelude exposes
- optional Rust helper source (`helpers.rs`): host function stubs, ergonomic wrappers (e.g. the
  `Db` struct), and type re-exports available in scripts
- compile policy defaults (by default: unsafe forbidden in script source, `panic = abort`,
  threads disabled)

```rust
pub struct TemplateSpec {
    pub dependencies:   Vec<Dependency>,
    pub helpers_src:    std::collections::HashMap<std::path::PathBuf, String>, // relative path -> Rust source, compiled into template
    pub compile_policy: CompilePolicy,
}
pub struct Dependency {
    pub name:     String,
    pub version:  String,           // semver requirement; ignored for path/git sources
    pub source:   DependencySource,
    pub features: Vec<String>,
}
pub enum DependencySource {
    CratesIo,
    Git { url: String, rev: Option<String> },
    Path { path: PathBuf },
}
pub struct CompilePolicy {
    pub forbid_unsafe:    bool,         // default: true
    pub panic_abort:      bool,         // default: true
    pub threads_disabled: bool,         // default: true
    pub banned_macros:    Vec<String>,  // default: []
}
impl Default for CompilePolicy {
    fn default() -> Self {
        Self { forbid_unsafe: true, panic_abort: true, threads_disabled: true, banned_macros: vec![] }
    }
}
```

Grunt-controlled template outputs:

- generated `Cargo.toml` and `Cargo.lock` from `TemplateSpec` only
- generated `src/lib.rs` wrapper: re-exports prelude types and `execute` export glue
- optional `src/helpers.rs` copied from integrator-provided source
- mutable `src/script.rs` target that receives untrusted script code per `prepare()`

Untrusted script input:

- script body source written to `src/script.rs`
- no control over dependencies, features, manifest fields, or build scripts

Startup Initialization:

- When `Grunt::new` creates or validates the template workspace, it performs an initial
  `cargo fetch` followed by a warmup build against a trivial script to populate the local Cargo
  cache and pre-fill incremental artifacts. This warmup is default-on; set `skip_warmup: true`
  in `GruntConfig` to disable it (useful in CI environments where cold builds are acceptable).
- Subsequent per-script builds run with `--offline`, which prevents Cargo from performing
  dependency-network access during script compilation.

Build execution defaults:

- Grunt uses the system-installed Rust toolchain. No toolchain management in-library.
- On startup, Grunt validates that `rustc`, `cargo`, and the `wasm32-wasip1` target are available.
  Preflight failure returns actionable setup errors from `Grunt::new`.
- Per-script compilation is single-phase:
  - `cargo build --target wasm32-wasip1 --locked --frozen --offline --message-format=json`
  - _Rationale:_ compile failures stop before final codegen, so running `cargo check` separately
    usually duplicates front-end work and adds process overhead on successful builds.
- Dependency resolution happens during template creation, not per script.
- Template regeneration happens only on process startup/restart.

**ABI:** Each script compiles to a self-contained `wasm32-wasip1` Wasm module. Type marshalling
uses serde with bincode hidden inside `grunt-sdk`; script authors and host implementations never
handle serialization directly. The `execute` export and all host function imports use a
bytes-in/bytes-out contract that `grunt-sdk` encodes and decodes transparently on both sides.
For `_execute(ptr, len)` calls, `grunt-sdk` exports guest-memory allocation helpers (`alloc` and `dealloc`) that the host uses to provision request/response buffers. Wasm functions can only return primitive integers, so `_execute` returns a single `u64` packing the response buffer's pointer and length (`(ptr << 32) | len`). The host reads the encoded response from guest memory at that pointer, decodes it, and then calls `dealloc(ptr, len)` to free the buffer.

All host function imports use the fixed Wasm module name `"grunt"` (i.e., every import is of the
form `(import "grunt" "fetch_user" ...)`). `declare_host_fns!` generates `extern` blocks under
this module name; `register_host_fn!` registers closures under the same `"grunt"` namespace in
the Wasmtime linker. Integrators do not need to specify the module name anywhere — it is an
opaque implementation detail of `grunt-sdk`.

This design uses serde/bincode rather than the Wasm Component Model (WIT/WASM-IDL). For a
Rust-to-Rust system both sides compile from the same Rust type definitions, so the compiler
enforces the type contract at build time without a parallel IDL. WIT adds foreign toolchain
dependencies and a separate schema language that must be kept in sync with the Rust types; that
tradeoff does not pay off here.

Prelude policy:

- The generated `src/prelude.rs` re-exports all public items from each crate in
  `TemplateSpec.dependencies` and all public items from `helpers_src`. Scripts access these via
  `use prelude::*`.
- Scripts compile against the generated prelude but cannot mutate it.

Dependency and compile-time execution policy:

- Grunt does not impose built-in source restrictions for `TemplateSpec` dependencies; source policy
  is fully integrator-controlled.
- Grunt does not deny `proc-macro` crates or `build.rs` by default.
- Grunt documents that proc-macros and build scripts execute code during compilation and therefore
  increase compile-time security risk (see [Security Model](#security-model)).

Host API signature hash:

- Grunt derives the host API signature hash from `helpers_src` content and resolved dependency
  fingerprints (including path-dependency content digests).
- These inputs are part of `template-revision` and participate in cache invalidation.

#### Diagnostic Extraction

Builds are invoked with structured output (`cargo … --message-format=json`).

Grunt parses the JSON stream into a **normalized diagnostic model**:

- `level`: error | warning | note | help
- `code`: optional compiler code (e.g. `E0308`)
- `message`: primary message
- `spans`: zero or more labeled spans with file/line/col ranges
- `rendered`: optional human-rendered snippet (for debugging)

Grunt also records:

- raw stderr/stdout (for debugging)
- toolchain details (rustc version, cargo version)
- build duration and phases

#### Concurrency Model

Grunt supports `max_concurrent_builds` via an internal queue + semaphore.

Compilation jobs run in isolated workspaces acquired from a pool:

- each active job gets a unique source directory
- each active job gets a unique `target-dir`
- total active build jobs are capped by `max_concurrent_builds`

This makes `max_concurrent_builds` real parallelism rather than queued source rewrites.

#### Workspace Isolation

Supported modes:

- **PerJobCopyPool** (default): isolated per-job source trees reused from a bounded pool.
- **SharedSource** (fallback): single source tree with a global source lock, for debug workflows
  where parallel builds are not required.

##### PerJobCopyPool Design

Pool layout:

- immutable template workspace: `root_dir/workspace/template/`
- pooled copies: `root_dir/workspace/pool/<template-revision>/<slot-id>/`

`template-revision` is a hash of all copy-validity inputs (template manifests, generated wrapper
sources, lockfile, resolved dependency fingerprints including path-dependency content digests,
toolchain, compile-policy inputs that affect source wrapping, and Grunt versioned template logic).
It is computed at host startup and treated as immutable for the process lifetime.

Acquire algorithm:

1. Use startup `template-revision`.
2. Reuse an idle slot for that revision if one exists.
3. If no idle slot exists and active jobs are below `max_concurrent_builds`, copy the template once
   to create a new slot.
4. If concurrency is saturated, wait for a slot to be released.

Release algorithm:

- scrub job-local mutable files (script source and temporary outputs)
- keep incremental artifacts local to the slot for warm rebuilds
- mark slot idle and update `last_used_at`

Retention policy:

- keep at most `retain_copies = N` idle slots per `template-revision`
- evict least-recently-used idle slots above `N`
- active slots are never evicted

The maximum total slot count is `max_concurrent_builds` (active) + `retain_copies` (idle). During
a burst, up to `max_concurrent_builds` slots can exist simultaneously regardless of
`retain_copies`; after the burst subsides the idle pool is trimmed back to `retain_copies`.

`retain_copies` defaults to `max_concurrent_builds`. Incremental artifacts in the slot's
`target-dir` are the primary source of warm-build speedup; trimming the idle pool below the
concurrency limit would discard them between bursts and defeat the purpose of the pool.

Invalidation and cache busting:

- template updates are only supported on host restart (no hot template mutation)
- at startup, Grunt computes current `template-revision` and compares it to a persisted startup
  marker stored in `root_dir/cache/startup-revision`
- if the marker differs, Grunt clears all persistent caches (`root_dir/cache/` and
  `root_dir/workspace/pool/`) before accepting work
- after invalidation, Grunt writes the new startup marker
- stale revision directories can also be reclaimed asynchronously via LRU/TTL cleanup

`Grunt::new` fails fast on any startup failure (toolchain missing, disk full, template validation
failure). The error includes actionable context. No retries.

### Vault (Execution Engine)

#### Runtime

Grunt uses **Wasmtime** as the Wasm runtime.

One `Engine` per `Grunt` instance, shared across all scripts and all concurrent executions.
`Engine` is `Send + Sync` in Wasmtime; sharing it amortizes the Wasm→native compilation cost.

#### Resource Limits

Each script runs in a dedicated `Store` with:

- **memory limits** (hard cap, plus optional growth constraints)
- **epoch-based interruption** (hard timeout)
- optional **fuel** metering (if configured)
- bounded **table** / **instances** / **memories** via a store limiter

Epoch-based interruption requires a background thread that periodically calls
`engine.increment_epoch()`. Grunt manages this thread internally; integrators do not need to set
it up. The epoch interval (and thus timeout granularity) defaults to 10 ms and is configurable
via `GruntConfig`.

Execution outcomes are classified into:

- success (typed response)
- guest error (returned as a structured error)
- trap (e.g. out-of-bounds, unreachable)
- timeout (epoch deadline reached)
- host error (linking failures, serialization failures, etc.)

Because scripts compile with `panic = abort`, guest panics produce a Wasm `unreachable`
instruction, which Wasmtime surfaces as a trap. When a trap occurs, Grunt returns `GruntError::Trap(message, captured_stderr)` where `message` is Wasmtime's trap description string and `captured_stderr` contains the trailing output written to stderr right before the trap. Since `wasm32-wasip1` with `panic = abort` flushes the precise panic message (e.g. file, line, and reason) to stderr prior to executing the `unreachable` instruction, surfacing this trailing stderr chunk makes guest panics incredibly actionable for LLM self-repair.

#### WASI Policy

WASI is capability-based and deny-by-default.

Default (`WasiPolicy::deny_all()`):

- no filesystem preopens
- no inherited environment variables
- no networking
- clocks/random only if explicitly allowed

Integrators can explicitly enable a capability policy (for example: read-only preopens, scratch
directory, and selected environment variables). Grunt never implicitly inherits host capabilities.

Guest stdout/stderr is captured to a bounded buffer (cap: 64 KiB per execution) and returned
alongside the execution result. Scripts can use `println!` for diagnostic output without
polluting the host process's stdio. Captured output is surfaced in the result type separately
from the serialized response payload. Output beyond 64 KiB is silently truncated; truncation is
not surfaced as an error.

Note: when clocks are not enabled (the default), scripts cannot use `std::time::Instant`,
`SystemTime`, or any timing APIs that require the WASI clock syscall. Integrators should call
`WasiPolicy::with_clocks()` deliberately when scripts need time measurements.

#### Compiled-Code Caching

Grunt uses two cache layers:

- **Primary Grunt cache**: Wasm artifacts and metadata (plus optional serialized modules).
- **Secondary Wasmtime cache**: Wasm→native compilation cache (enabled by default through explicit
  Grunt engine configuration).

The primary cache index is stored in an embedded KV store (e.g. redb) under
`root_dir/cache/index.redb`.

By default, Grunt configures the Wasmtime cache directory at `root_dir/cache/wasmtime/`. This
layer reduces repeated Wasm→native compilation cost and complements (but does not replace) Grunt's
Rust→Wasm artifact cache.

##### Cache Key (Invalidation)

A cache entry is valid only if all inputs match. The cache key is the combined hash of:

- script source hash (SHA-256 of the source string)
- `template-revision` (covers: dependency graph, compile policy, Grunt version, `grunt-sdk`
  version, toolchain fingerprint, target triple, compiler/linker flags, `helpers_src` content)

The `template-revision` subsumes most inputs that would otherwise be individual cache key
components. It is computed once at startup and remains fixed for the process lifetime. A
dependency update, `helpers_src` change, or toolchain upgrade all produce a new
`template-revision` and therefore invalidate all cached script artifacts.

##### Eviction

Cache policy supports:

- size limit in bytes
- LRU eviction
- optional TTL

Default limits: 512 MiB max artifact cache size, no TTL. Wasm artifacts for typical scripts are
1–5 MiB each, so 512 MiB holds roughly 100–500 unique compiled scripts — ample for most
workloads. Both limits are configurable via `GruntConfig` fields (`cache_max_bytes`,
`cache_ttl: Option<Duration>`).

In-flight safety: a `CompiledScript` holds a reference-counted `wasmtime::Module`. Evicting a
cache entry
removes the on-disk artifact but does not affect any `Module` already loaded into memory.
Concurrent `execute` calls on an evicted script continue safely to completion. No explicit "pin"
API is needed for MVP.

##### Artifact Layout

Directory structure under `root_dir`:

```text
root_dir/
  grunt.lock                    # exclusive process lock (see below)
  cache/
    startup-revision            # current template-revision marker
    index.redb                  # primary artifact cache index (KV: cache-key → metadata + warnings)
    artifacts/<hash-prefix>/    # wasm binaries, keyed by cache-key hash
    wasmtime/                   # Wasmtime native-compilation cache
  workspace/
    template/                   # immutable template workspace
    pool/
      <template-revision>/
        <slot-id>/              # pooled workspace copies (one per concurrent build slot)
```

##### Crash Consistency

All artifact writes are atomic: bytes are written to a `.tmp` file then renamed into place.
`redb` handles its own crash consistency for the index. On startup, Grunt scans `artifacts/` for
leftover `.tmp` files (from a crash mid-write) and removes them before accepting work.

##### Cross-Process Locking

Multiple `Grunt` instances pointing at the same `root_dir` are not supported. On startup, Grunt
acquires an exclusive advisory lock on `root_dir/grunt.lock`. If the lock is already held,
`Grunt::new` returns an error with an actionable message. Users running multiple Grunt instances
must use separate `root_dir` paths.

### Link (Host↔Guest Fidelity Bridge)

#### ABI Design

Each script compiles to a self-contained `wasm32-wasip1` Wasm module. The ABI between host and
guest is bytes-in/bytes-out: the `_execute` export receives a bincode-serialized request and
returns a bincode-serialized response (or error). `grunt-sdk` handles encoding and decoding on
both sides; neither scripts nor host implementations deal with serialization directly.

```text
Host (Rust)
    │  grunt_sdk encodes Req → bytes; call _execute(ptr, len)
    ▼
Script module                              [compiled once per unique script source]
    │  grunt_sdk decodes bytes → Req
    │  prelude types + script logic
    │  calls host imports via grunt-sdk stubs (encode args, decode return)
    │  returns Ok(Res) or Err(GuestError)
    │  grunt_sdk encodes → bytes
    ▼
Host (Rust)
    │  grunt_sdk decodes status+payload → Res or GuestError bytes
    ▼
```

The bytes-in/bytes-out contract is an implementation detail of `grunt-sdk`, not a user-visible
API. From the script author's perspective, `execute` takes typed Rust structs and returns typed
Rust results.

Decode failures follow the call direction: if the host cannot decode the guest's return bytes
(e.g. a schema mismatch not caught by `template-revision`), the result is `GruntError::HostError`.
If the guest cannot decode the incoming request bytes, it panics → `GruntError::Trap`. In
practice, `template-revision` invalidation prevents most schema drift between host and guest.
Decode failures can still occur if callers bind incorrect `Req`/`Res` types when constructing a
`PreparedScript` from a `CompiledScript`; those are integration errors and should be surfaced with
actionable messages.

#### Shared Types

The integrator defines all types shared between host and guest in a Rust crate (or inline via
`helpers_src`) that both sides depend on. All shared types must implement
`serde::Serialize + serde::DeserializeOwned`.

Shared types must avoid `usize` and `isize`; use fixed-width integer types (`u32`, `u64`, `i32`,
`i64`) so the wire representation is explicit across 32-bit guest and 64-bit host builds.

A typical shared types module:

```rust
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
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

This crate (or equivalent inline source) is included in `TemplateSpec.dependencies` (or
`helpers_src`) so scripts can import types via `use prelude::*`.

#### Host Functions

Scripts call into the host via named Wasm imports. `grunt-sdk` provides macros that generate the
guest-side import stubs (with encode/decode) and the host-side linker registration (with
encode/decode), so integrators write plain typed Rust on both sides.

**Guest side (in `helpers_src`):**

```rust
// Integrator-provided helpers.rs — compiled into the template workspace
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

`declare_host_fns!` generates `extern` Wasm import declarations with serde encode/decode. The
resulting `Db` struct is the ergonomic API scripts use; the encoding is invisible.

Reference types in `declare_host_fns!` declarations (e.g. `user: &User`) are convenience syntax
only. At the Wasm ABI boundary all arguments are serialized by value; the macro expands `&T` to
an owned `T` for the wire encoding. The host always receives an owned value regardless of whether
the guest declaration uses a reference.

`&T` syntax is retained in `declare_host_fns!` for ergonomic symmetry with normal Rust function
signatures. The macro's documentation notes that all arguments are passed by value over the wire;
`&T` in a declaration is sugar only and does not reduce serialization cost.

**Host side:**

```rust
pub trait HostApi<S>: Send + Sync {
    /// Register host function imports with the Wasmtime linker.
    fn link(&self, linker: &mut wasmtime::Linker<S>) -> anyhow::Result<()>;
}
```

`S` is an integrator-defined host state type threaded through each execution.

Host functions may be sync or async. For async, use a closure that returns an async block
(stable Rust — no async closure syntax required):

```rust
pub struct MyHostState {
    pub db: Arc<MyDbClient>,
}

impl HostApi<MyHostState> for DbHostImpl {
    fn link(&self, linker: &mut wasmtime::Linker<MyHostState>) -> anyhow::Result<()> {
        grunt_sdk::register_host_fn!(linker, "fetch_user",
            |state: &mut MyHostState, id: u64| async move {
                state.db.fetch_user(id).await
            }
        );
        grunt_sdk::register_host_fn!(linker, "save_user",
            |state: &mut MyHostState, user: User| async move {
                state.db.save_user(&user).await
            }
        );
        Ok(())
    }
}
```

`register_host_fn!` detects whether the closure returns a future and uses `func_wrap_async` or
`func_wrap` accordingly. Wasmtime is configured in async mode for all `Grunt` instances (required
for `PreparedScript::execute` to be `async`), so both variants are always available.

Host function panics are treated as host bugs and must be covered by integration tests.
When panic unwinding is enabled and the panic is catchable, Grunt surfaces host-function panics as
`GruntError::HostError`. Hosts built with `panic = abort` terminate the process on panic; this mode
is unsupported when in-process panic isolation is required.

Because Wasmtime's async support uses fiber-based stack switching, guest scripts can call async
host functions from normal synchronous guest code (for example: `db.fetch_user(42)?`). When the
host future yields, Wasmtime suspends guest execution and resumes it when ready. No guest-side
executor is required. The fiber overhead per host function call is typically 3–10 µs regardless
of whether the call is actually async; this is present even for synchronous host functions.
Integrators with latency-sensitive workloads should measure host call overhead in their
deployment.

#### SDK Crate (`grunt-sdk`)

Grunt ships a `grunt-sdk` crate used in the guest and a companion `grunt-sdk-host` crate (or
feature flag) used on the host:

**Guest (`grunt-sdk`):**

- `#[grunt::main]` attribute macro: wraps the entrypoint function with the bytes-in/bytes-out ABI (decode request, encode response, export as `_execute` using the edition-appropriate unsafe export attribute).
- `#[grunt::main]` also exports guest-memory allocation helpers (`alloc`/`dealloc`) used by the host ABI adapter.
- `declare_host_fns!` macro: generates guest-side Wasm import stubs with automatic encode/decode.
- serde + bincode codec: internal, not re-exported.

**Host (`grunt-sdk-host`):**

- `register_host_fn!` macro: generates `Linker::func_wrap` or `func_wrap_async` calls (detected
  by return type) with encode/decode
- Companion utilities for reading back captured stdout/stderr

Script authors write:

```rust
use prelude::*;  // User, Db, UpdateUserRequest, UpdateUserResponse, GuestError

#[grunt::main]
fn execute(req: UpdateUserRequest) -> Result<UpdateUserResponse, GuestError> {
    // script logic — no serde, no bytes, no unsafe
}
```

`#[grunt::main]` supports three function forms, all valid:

```rust
#[grunt::main]
fn execute(req: Req) -> Result<Res, Err>   // standard: typed request and response

#[grunt::main]
fn execute()         -> Result<Res, Err>   // no input; useful for query-only scripts

#[grunt::main]
fn execute(req: Req)                       // fire-and-forget; maps to Result<(), ()> internally
```

Empty inputs and outputs map to the `()` unit type for serialization purposes.

No serialization code, no `unsafe` in script code, and no `async`. The encode/decode is entirely
inside `grunt-sdk`.

#### Guest Error Contract

Guest-domain failures are expressed as integrator-defined Rust error types (serde-serializable
enum). At the ABI boundary, `grunt-sdk` writes a one-byte status tag followed by payload bytes:
`0` = success payload (`Res`), `1` = guest-error payload (`GuestError`). Grunt decodes the status
tag without knowing the guest error type; on `1`, it surfaces `GruntError::GuestError(Vec<u8>)`.
The integrator can then call `bincode::deserialize::<MyGuestError>(&bytes)` to recover the typed
value. The error shape is fully integrator-controlled; Grunt imposes no mandatory error struct.

### Architecture Defaults (MVP)

| Concern                               | Default                                                              |
| ------------------------------------- | -------------------------------------------------------------------- |
| Workspace isolation                   | `WorkspaceMode::PerJobCopyPool`                                      |
| Pool slot retention                   | `retain_copies = N` per template revision                            |
| Template updates                      | host restart only                                                    |
| Cache invalidation on template change | full clear before serving requests                                   |
| Compilation                           | single-phase: `cargo build`                                          |
| Toolchain                             | system-installed; preflight on `Grunt::new`                          |
| Hardening                             | unsafe forbidden in script source, `panic = abort`, threads disabled |
| Compiler profile                      | `opt-level = 1`, `lto = off`, `debuginfo = 1`                        |
| Performance tuning                    | one global mode toggle (balanced vs max-perf); no per-script tuning  |
| Policy scope                          | global; per-script/per-call overrides limited and opt-in             |
| ABI                                   | `wasm32-wasip1` module; bytes-in/bytes-out via `grunt-sdk`           |
| WASI                                  | deny-all by default                                                  |
| Guest entrypoint                      | typed `execute` wrapped by `#[grunt::main]`                      |
| Wasmtime cache                        | enabled by default at `root_dir/cache/wasmtime/`                     |

## Worked Example: Host Database API

This section walks through a concrete end-to-end example. The integrator exposes a `Db` struct
with two operations: `fetch_user(id) -> User` and `save_user(user)`. Scripts fetch a user, modify
it, and save it back. The example covers:

- (a) how the integrator defines the host API and types
- (b) what the compilation process produces
- (c) how execution flows at runtime
- (d) the role `grunt-sdk` plays throughout

### (a) Host Definition

#### Step 1: Define Shared Types

The integrator writes a Rust types crate (or includes them in `helpers_src`) containing all types
shared between host and guest. Everything here is plain Rust with serde derives — no WIT, no IDL.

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

The integrator provides a `helpers.rs` (via `TemplateSpec.helpers_src`) that declares host
functions and wraps them in an ergonomic API. This is the only file the script author's `Db`
calls go through.

```rust
// Compiled into the template workspace as src/helpers.rs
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

#### Step 3: Implement `HostApi` in Rust

The host implements the declared functions and registers them with the Wasmtime linker:

```rust
use my_app_types::{User, DbError};

struct DbHostImpl;

struct HostState {
    pool: Arc<PgPool>,
}

impl DbHostImpl {
    async fn fetch_user(pool: &PgPool, id: u64) -> Result<User, DbError> {
        let row = pool
            .query_one("SELECT id, name, email, active FROM users WHERE id = $1", &[&(id as i64)])
            .await
            .map_err(|_| DbError::Internal("query failed".into()))?;
        Ok(User { id, name: row.get("name"), email: row.get("email"), active: row.get("active") })
    }

    async fn save_user(pool: &PgPool, user: &User) -> Result<(), DbError> {
        pool
            .execute("UPDATE users SET name=$1, email=$2, active=$3 WHERE id=$4",
                     &[&user.name, &user.email, &user.active, &(user.id as i64)])
            .await
            .map_err(|_| DbError::Internal("write failed".into()))?;
        Ok(())
    }
}

impl HostApi<HostState> for DbHostImpl {
    fn link(&self, linker: &mut wasmtime::Linker<HostState>) -> anyhow::Result<()> {
        grunt_sdk::register_host_fn!(linker, "fetch_user",
            |state: &mut HostState, id: u64| async move {
                DbHostImpl::fetch_user(&state.pool, id).await
            }
        );
        grunt_sdk::register_host_fn!(linker, "save_user",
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
                name: "my-app-types".into(),
                version: "*".into(), // ignored for path dependencies
                source: DependencySource::Path { path: PathBuf::from("../types") },
                features: vec![],
            },
            // any other crates scripts need
        ],
        helpers_src:    [("src/helpers.rs".into(), include_str!("helpers.rs").into())].into_iter().collect(),
        compile_policy: CompilePolicy::default(),
    },
    wasi_policy: WasiPolicy::deny_all(),
    host:        Box::new(DbHostImpl),
}).await?;
```

`Grunt::new` reads the helpers source, builds the template workspace, and computes
`template-revision`.

### (b) Compilation

When `grunt.prepare(source)` is called, the workspace already has:

- Shared types (`my-app-types`): `User`, `DbError`, `UpdateUserRequest`, `UpdateUserResponse`,
  `GuestError` as native Rust types.
- `grunt-sdk` crate: the `#[grunt::main]` attribute macro and `declare_host_fns!`-generated stubs for
  `fetch_user` and `save_user`.
- `src/helpers.rs`: the `Db` ergonomic wrapper.
- An empty `src/script.rs`, ready to receive the script source.

The script is written to `src/script.rs`. The LLM (or user) writes:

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
the `u64` argument with bincode, issues the Wasm import call, and decodes the returned bytes to
`Result<User, DbError>`.

`cargo build` validates and builds in one pass. Type errors in `src/script.rs` are returned as
normalized diagnostics and stop before final codegen. On success, the output is a single
self-contained `wasm32-wasip1` module: shared types + helpers + grunt-sdk + script logic + std.

### (c) Execution

```rust
let response: UpdateUserResponse = script.execute(
    UpdateUserRequest {
        user_id:  42,
        new_name: "Alice Smith".into(),
    },
    HostState { pool: pool.clone() },
).await?;
```

Runtime data flow:

```text
Host
  │  grunt_sdk encodes UpdateUserRequest → bytes
  ▼  call _execute(ptr, len)
Script module instance
  │  grunt_sdk decodes bytes → UpdateUserRequest
  │  db.fetch_user(42)
  │    └─▶ grunt_sdk encodes u64 → bytes; Wasm import call "fetch_user"
  │          └─▶ Wasmtime → DbHostImpl::fetch_user(42) → SQL → User
  │                └─▶ grunt_sdk encodes User → bytes; returned to guest
  │  user.name = "Alice Smith"
  │  db.save_user(&user)
  │    └─▶ grunt_sdk encodes &User → bytes; Wasm import call "save_user"
  │          └─▶ Wasmtime → DbHostImpl::save_user(user) → SQL write → Ok(())
  │  return Ok(UpdateUserResponse { updated_user: user })
  │  grunt_sdk encodes Result<UpdateUserResponse, GuestError> → bytes
  ▼
Host  ←  grunt_sdk decodes bytes → UpdateUserResponse
```

Instantiation sequence (per call):

1. Retrieve script `Module` from cache (or compile; cached on first use).
2. Create a `Store` with resource limits (memory cap, epoch timeout).
3. Reuse the linker configured once at `Grunt::new` via `DbHostImpl::link()`.
4. Instantiate the script module. Call `_execute(req_bytes)`.

### (d) `grunt-sdk`'s Role

`grunt-sdk` plays three roles in the system:

**1. Type contract enforcement.** `User`, `DbError`, `UpdateUserRequest`, `UpdateUserResponse`, and
`GuestError` are defined once in the shared types crate. Both the host binary and the template
workspace depend on this crate. Host and guest cannot disagree on struct layout, field names, or
variant ordering — the Rust compiler enforces it on both sides at compile time.

**2. Invisible serialization layer.** `declare_host_fns!` and `#[grunt::main]` hide all serde encode/
decode behind typed Rust function signatures. Scripts call `db.fetch_user(42)` and receive
`Result<User, DbError>`. Host functions receive and return typed values. No serialization code
appears anywhere the integrator or script author writes.

**3. Cache invalidation signal.** `helpers_src` content is part of `template-revision`. Any change
to the helpers — adding a host function, changing a type, adjusting a wrapper — produces a new
`template-revision`, invalidating all cached artifacts and forcing a full rebuild.

## Integrator API

### Types

```rust
pub struct GruntConfig<S> {
    pub root_dir:              PathBuf,
    pub max_concurrent_builds: usize,
    pub workspace_mode:        WorkspaceMode,
    pub template:              TemplateSpec,
    pub wasi_policy:           WasiPolicy,
    pub host:                  Box<dyn HostApi<S>>,

    /// Hard timeout per `execute()` call. Default: 30 s.
    pub execution_timeout:     std::time::Duration,
    /// Hard memory cap per execution (Wasm linear memory). Default: 256 MiB.
    pub max_memory_bytes:      usize,
    /// Maximum on-disk size of the artifact cache. Default: 512 MiB.
    pub cache_max_bytes:       u64,
    /// Optional TTL for artifact cache entries. Default: None (no TTL).
    pub cache_ttl:             Option<std::time::Duration>,
    /// Epoch tick interval; controls timeout granularity. Default: 10 ms.
    pub epoch_interval:        std::time::Duration,
    /// Skip the startup warmup build. Default: false.
    /// Set to true in CI or test environments where cold-build latency is acceptable.
    pub skip_warmup:           bool,
}

pub enum WorkspaceMode {
    SharedSource,
    PerJobCopyPool { retain_copies: usize },
}

/// Capability-based WASI policy. Constructed via builder; default is deny-all.
pub struct WasiPolicy { /* ... */ }

impl WasiPolicy {
    pub fn deny_all() -> Self { /* ... */ }
    pub fn with_readonly_preopen(mut self, path: impl Into<PathBuf>) -> Self { /* ... */ }
    pub fn with_env(mut self, key: &str, value: &str) -> Self { /* ... */ }
    pub fn with_clocks(mut self) -> Self { /* ... */ }
    pub fn with_random(mut self) -> Self { /* ... */ }
}

pub trait HostApi<S>: Send + Sync {
    /// Register host function imports with the Wasmtime linker.
    fn link(&self, linker: &mut wasmtime::Linker<S>) -> anyhow::Result<()>;
}

pub struct CompiledScript {
    pub id:       ScriptId,
    pub wasm_hash: [u8; 32],
    pub warnings: Vec<Diagnostic>,  // compiler warnings from successful compilation
    /* ... */
}

pub struct PreparedScript<S, Req, Res> {
    pub id: ScriptId,
    /* ... */
}

impl CompiledScript {
    /// Bind host state and request/response types once for repeat execution.
    pub fn bind<S, Req, Res>(&self) -> PreparedScript<S, Req, Res>
    where
        Req: serde::Serialize + 'static,
        Res: serde::de::DeserializeOwned + 'static,
        S: Send + Sync + 'static,
    {
        /* ... */
    }
}

/// Stable identifier for a compiled script. Derived from the cache key hash.
/// `Display` formats as full lowercase hex; `Debug` shows the first 8 hex characters
/// (matches the metric label convention in the Observability section).
pub struct ScriptId([u8; 32]);

impl ScriptId {
    pub fn as_bytes(&self) -> &[u8; 32] { &self.0 }
    pub fn to_hex(&self) -> String { /* full hex */ }
}

impl std::fmt::Display for ScriptId { /* full lowercase hex */ }
impl std::fmt::Debug   for ScriptId { /* first 8 hex chars  */ }

pub struct CompileReport {
    pub schema_version: u32,
    pub toolchain:      ToolchainInfo,
    pub diagnostics:    Vec<Diagnostic>,
    pub summary:        DiagnosticSummary,
    pub raw:            RawOutput,
}

pub struct Diagnostic {
    pub level:    DiagnosticLevel,
    pub code:     Option<String>,
    pub message:  String,
    pub spans:    Vec<DiagnosticSpan>,
    pub rendered: Option<String>,
}

pub struct DiagnosticSpan {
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

pub struct ToolchainInfo  { pub rustc: String, pub cargo: String }

pub struct RawOutput { pub stderr: String, pub stdout: String }

impl CompileReport {
    /// Serialize to the canonical JSON schema. Schema version is included in the output.
    pub fn to_json(&self) -> String { /* ... */ }
}

#[derive(Debug)]
pub enum GruntError {
    /// Compilation failed; contains the normalized diagnostic report.
    CompileError(CompileReport),
    /// Guest returned a structured error value (bincode-encoded; integrator decodes).
    GuestError(Vec<u8>),
    /// Wasm trap (e.g. out-of-bounds, unreachable). Includes the trailing stderr from right before the trap.
    Trap(String, String),
    /// Epoch deadline reached.
    Timeout,
    /// Host-side failure (linking, serialization, I/O).
    HostError(anyhow::Error),
}

impl GruntError {
    /// Decode a `GuestError` payload into a typed integrator-defined error value.
    /// Returns `None` if this is not a `GuestError` variant.
    pub fn as_guest_error<E: serde::de::DeserializeOwned>(&self) -> Option<Result<E, bincode::Error>> {
        match self {
            GruntError::GuestError(bytes) => Some(bincode::deserialize(bytes)),
            _ => None,
        }
    }
}
```

`S` is fully integrator-defined. `GruntConfig.host` is required; integrators that need no custom
host functions pass a no-op impl over their chosen state type (often `()`). Grunt provides a
built-in no-op implementation:

```rust
// Grunt ships this impl; no boilerplate required for the simple case.
impl<S: Send + Sync + 'static> HostApi<S> for () {
    fn link(&self, _: &mut wasmtime::Linker<S>) -> anyhow::Result<()> { Ok(()) }
}
```

The API is async-only. Integrators that need a synchronous wrapper can call `block_on` on their
runtime handle (for example, `tokio::runtime::Handle::block_on`) or use an equivalent runtime.

### Initialization

```rust
let grunt = Grunt::new(GruntConfig::<MyHostState> {
    root_dir: PathBuf::from("./grunt_data"),
    max_concurrent_builds: 4,
    workspace_mode: WorkspaceMode::PerJobCopyPool { retain_copies: 4 },
    template: TemplateSpec { /* ... */ },
    wasi_policy: WasiPolicy::deny_all(),
    host: Box::new(MyHostApi::new()),
}).await?;
```

`Grunt` is `Send + Sync` and is designed to be shared across async tasks via `Arc<Grunt>`. The
instance owns the Wasmtime `Engine`, compiled-module cache, workspace pool, and linker
configuration; all are internally synchronized.

### Prepare and Execute Loop

```rust
// 1) Prepare (hash → cache lookup → compile if miss)
let compiled = match grunt.prepare(llm_code).await {
    Ok(s) => s,
    Err(GruntError::CompileError(report)) => {
        return handle_llm_fix(report.to_json());
    }
    Err(e) => return Err(e.into()),
};

// 2) Bind request/response + host-state types once
let script = compiled.bind::<MyHostState, MyRequestType, MyResponseType>();

// 3) Execute typed call
let result: MyResponseType = script.execute(my_request_data, my_host_state).await?;
```

### `PreparedScript::execute` Signature

```rust
impl<S, Req, Res> PreparedScript<S, Req, Res>
where
    Req: Serialize,
    Res: DeserializeOwned,
{
    /// Execute the compiled script with a request payload.
    ///
    /// Each call instantiates a fresh Wasm store with its own resource limits and caller-supplied
    /// host state.
    /// The same `PreparedScript` may be called concurrently.
    pub async fn execute(
        &self,
        req: Req,
        host_state: S,
    ) -> Result<Res, GruntError> {
        /* ... */
    }
}
```

The API is typed-only; there is no `execute_bytes` escape hatch in MVP. `prepare()` returns a
state-independent `CompiledScript`, and `bind()` produces a `PreparedScript<S, Req, Res>` that
fixes host-state/request/response types at a single call site. Resource limits (timeout, memory
cap) are global — no per-call overrides. Host state lifecycle is integrator-controlled via the
`host_state` argument (`S`). Instance pooling is deferred until benchmarks show it is needed.

## Compilation Pipeline

The Forge and Vault architecture sections describe the subsystems; this section describes the
end-to-end flow for a single `prepare()` call.

### Inputs

- `source: String` — the script logic
- workspace template (prelude types + `helpers_src` + `grunt-sdk`; dependencies from `TemplateSpec`)
- `template-revision` (covers toolchain, helpers content, deps, policy, Grunt version — all fixed
  at startup)
- policy knobs (default hardening: unsafe forbidden in script source, `panic = abort`, threads
  disabled)

### Stages

1. **Acquire isolated workspace**
   - Use startup `template-revision`.
   - Reuse an idle pool slot or copy template on miss.

2. **Normalize and validate source**
   - Write script input into `src/script.rs` verbatim (no semantic rewriting).
   - Keep `Cargo.toml`, `Cargo.lock`, `src/lib.rs`, and `src/prelude.rs` immutable per
     `TemplateSpec`.
   - Preserve diagnostics by avoiding line-offset injection so rustc spans map directly to user
     source.
   - Validate required entrypoint signature before compile (static source check).
   - Reject external `mod` declarations (i.e., `mod foo;` without an inline body) and
     `#[path=...]` attributes on `mod` items to prevent multi-file inclusion. Inline module
     bodies (`mod foo { ... }`) are permitted.
   - Block compile-time ambient-access macros (`include!`, `include_str!`, `include_bytes!`,
     `env!`, `option_env!`) by default via pre-compilation static analysis.
   - Enforce source policy (including "unsafe forbidden in script source" and banned
     macros/attributes).
   - Apply compile defaults `panic = abort` and threads disabled.

   Static analysis is done via token scan (not full AST parse) on `src/script.rs` before any
   Cargo invocation. The threat model is hallucinated code, not adversarial bypass, so a token
   scan is sufficient for MVP. A `syn`-based parse is the upgrade path if stricter enforcement is
   needed.

   `banned_macros` is enforced at token-scan time only; there is no additional compiler-level
   mechanism. This is a best-effort filter for hallucinated code — it catches obvious bad names
   before invoking Cargo, not as a security boundary. The threat model (hallucinated, not
   adversarial code) makes this sufficient for MVP.

3. **Compute cache key**
   - Hash: script source + `template-revision` (see [Cache Key](#cache-key-invalidation)).

4. **Cache lookup**
   - If hit: return `CompiledScript` referencing cached artifacts, with `warnings` populated from
     the stored metadata.

5. **Compile and Typecheck**
   - Run `cargo build --target wasm32-wasip1 --locked --frozen --offline --message-format=json`.
   - Since the Grunt API is `async`, this subprocess must be spawned using `tokio::process::Command` (or an equivalent async subprocess spawner) rather than `std::process::Command` to avoid blocking the executor thread pool.
   - `rustc` natively fails fast after analysis if there are type errors, skipping LLVM codegen
     automatically. This provides the speed of `cargo check` on failure, without paying for
     double-parsing on success.
   - If type errors exist, parse the JSON stream and return `CompileError`.
   - On success, the output is a single self-contained `wasm32-wasip1` module.
   - Extract wasm output path.
   - Validate required ABI exports (`_execute`, `alloc`, `dealloc`) and signatures.
   - Additional exports are ignored for MVP.

6. **Persist artifacts + index**
   - Store wasm bytes and metadata, including the full `Vec<Diagnostic>` for any compiler
     warnings. Warnings are serialized into the index entry so they are replayed verbatim on
     future cache hits.
   - Optionally precompile/serialize module for Wasmtime and store it.

7. **Release workspace slot**
   - Return slot to pool after scrubbing mutable files.
   - Apply idle-retention policy (`retain_copies = N`) and evict excess idle slots.

## Execution Pipeline

The Execution Pipeline describes a single `PreparedScript::execute()` call.

1. **Load script module**
   - Retrieve the script `Module` from cache (Wasm → native compilation via Wasmtime cache).
   - After first load the `Module` is resident; concurrent calls to the same script share it.

2. **Instantiate**
   - Create a per-call `Store` with resource limits (memory cap, epoch timeout) and caller-provided
     host state (`S`).
   - Instantiate the script module via a pre-built `wasmtime::Linker`.
   - The `Linker` is built once at `Grunt::new` time by calling `HostApi::link()`; it is reused
     for all subsequent instantiations. The caller-provided host state `S` is placed in the
     `Store` and accessed by host closures via `store.data_mut()`, not re-registered per call.

   The `Linker<S>` is created once at `Grunt::new` and reused for all instantiations. Host
   function closures registered via `HostApi::link()` capture shared resources (e.g. `Arc<DbPool>`)
   at registration time. Per-call state `S` flows in through `Store::new(engine, host_state)` and
   is accessed inside closures via `store.data_mut()`. This follows the standard Wasmtime pattern:
   shared linker configuration plus per-store caller state.

3. **Invoke**
   - Encode request to bytes via `grunt-sdk` codec.
   - Call the `_execute` export, passing encoded request.
   - Decode the returned ABI envelope (`status_tag + payload`).
   - If status = `0`, decode payload to `Res`.
   - If status = `1`, return `GruntError::GuestError(payload_bytes)`.
   - Host function calls within the script are routed to `HostApi` implementations (sync or async,
     depending on how each import is registered).

4. **Classify outcome**
   - success / guest error / trap / timeout / host error.

## Error Model

### Compile Errors

Returned as a normalized report:

- Schema is stable and versioned.
- Diagnostics include normalized spans plus code frames for LLM-friendly repair loops.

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

Note: the `file` field will show `src/lib.rs` for errors in the generated wrapper and
`src/script.rs` for errors in user-provided code. LLM feedback loops should filter to
`src/script.rs` spans. Grunt does not ship an LLM prompt formatter; shaping diagnostic JSON into
a repair prompt is application-specific and the integrator's responsibility.

### Runtime Errors

- `timeout`
- `trap` (trap description string + trailing stderr captured immediately before the trap; for
  `panic = abort` builds the stderr contains the file, line, and panic message)
- `guest_error` (bincode bytes; integrator decodes to their concrete error type)
- `host_error` (linking, decode/encode, I/O, and catchable host-function panics)
- host panics with `panic = abort` terminate the process and cannot be surfaced as `GruntError`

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

Scripts cannot influence:

- `Cargo.toml`, `Cargo.lock`, or the dependency graph
- `src/prelude.rs`
- which build scripts or proc-macro crates are present in the dependency graph

Per-script builds:

- compile only by mutating `src/script.rs` in the generated template
- run with `--locked --frozen --offline`
- dependency selection is integrator-controlled through `TemplateSpec`

**Static analysis (pre-compilation):**

- External `mod` declarations (`mod foo;` without an inline body) and `#[path=...]` attributes
  on `mod` items are rejected to prevent multi-file inclusion. Inline module bodies
  (`mod foo { ... }`) are permitted.
- `include!`, `include_str!`, `include_bytes!`, `env!`, and `option_env!` macros are blocked
  by default. `include!` is explicitly listed because it reads and includes a Rust source file
  (not just raw bytes), which could be used to inject arbitrary code from the host filesystem.
- Validation is done via token scan on `src/script.rs` before any Cargo invocation.

**Compile-time risk:**

- `proc-macro` crates and `build.rs` scripts execute code during compilation.
- These are allowed by default when present in trusted `TemplateSpec` dependencies.
- Integrators that include proc-macros or build scripts accept elevated compile-time risk.
- Grunt documents this risk; dependency-source and crate-policy restrictions are
  integrator-controlled.

**Compile-time exfiltration risk:** because `rustc` runs natively on the host, a determined
adversary could craft script source that embeds host filesystem content into the Wasm binary (e.g.
by encoding it as a static byte array). The blocked-macro list reduces the attack surface for
hallucinated code but is not a complete defence against deliberate exfiltration. Integrators
exposing Grunt to adversarial input must apply an OS-level sandbox as described below.

**Countermeasures for High-Risk Environments:**

If an integrator wants to deploy Grunt against truly adversarial input (for example, a public
playground), relying solely on `rustc` behavior is insufficient. Integrators must wrap the Grunt
host process (or at least the compilation phase) in a strong OS-level sandbox:

- **Linux:** `bwrap` (Bubblewrap), `firejail`, `seccomp`, or gVisor.
- **Containers:** run the Grunt compilation pool inside an ephemeral, network-isolated
  Docker/gVisor container with a read-only root filesystem and restricted mount points.

_Note:_ Grunt itself does not shell out to `bwrap` or Docker because doing so robustly across
platforms (Linux/macOS) adds significant operational complexity. True adversarial sandboxing is
an integrator-level deployment concern.

### Runtime Containment

- strict WASI capabilities (deny-by-default)
- hard memory caps
- hard timeouts via epoch interruption
- bounded host function surface
- no additional determinism guarantees across runs/machines

### Default Hardening Policy

These defaults are active unless explicitly overridden by the integrator:

- unsafe is forbidden in user script source (`src/script.rs`); generated ABI glue may use the
  minimal unsafe export/import attributes required by the Rust edition
- compile with `panic = abort`
- threads disabled

## Operations and Quality

### Observability

Grunt emits structured events and metrics via `tracing` spans and counters. There is no default
subscriber; integrators wire up their own. Grunt emits spans and events but never configures
output.

Stable metric names (emitted as `tracing` fields on structured events):

| Metric                           | Labels                           | Description                       |
| -------------------------------- | -------------------------------- | --------------------------------- |
| `grunt.build.duration_ms`        | `phase`, `result`                | Build phase duration              |
| `grunt.build.cache_hits_total`   | —                                | Artifact cache hits               |
| `grunt.build.cache_misses_total` | —                                | Artifact cache misses             |
| `grunt.execute.duration_ms`      | `result` (runtime outcome class) | Per-call execution time           |
| `grunt.execute.timeouts_total`   | —                                | Epoch-interrupted executions      |
| `grunt.execute.traps_total`      | —                                | Wasm traps (includes panics)      |
| `grunt.cache.size_bytes`         | —                                | On-disk artifact cache size       |
| `grunt.cache.evictions_total`    | —                                | LRU evictions from artifact cache |

For `grunt.build.duration_ms`, `phase` values are `lookup` and `build`, and `result` values are
`success` or `error`. For `grunt.execute.duration_ms`, `result` follows runtime
outcomes: `success`, `guest_error`, `trap`, `timeout`, `host_error`.

Script identity is tracked by the first 8 hex characters of the cache-key hash (enough to
correlate log entries for a given script without high-cardinality label explosion).

### Testing Strategy

- Golden tests for diagnostic normalization (compile known broken snippets).
- Property tests for cache key stability.
- Concurrency tests (parallel prepare + execute).
- Fault injection: kill builds mid-flight; verify cache index consistency.
- Sandbox tests: infinite loop timeout; allocation bomb memory cap.

## Open Questions Checklist

Use this as the working queue for the next iteration passes.

### ABI and SDK

- [ ] **Artifact size benchmark:** measure a realistic `wasm32-wasip1` artifact with serde +
      bincode + shared types + script logic. If artifacts are consistently >3 MB, revisit whether
      a two-phase (base + logic) compile strategy is worth the complexity.

### Testing and Performance

- [ ] **Sandbox test gaps:** add coverage beyond timeout/memory cases (e.g. huge stdout,
      recursion/stack overflow, host function panic).
- [ ] **Performance harness:** define benchmarks for: cold build, warm build, cache hit,
      instantiation, call latency.
- [ ] **Path-dependency fingerprinting:** specify the exact digest algorithm and scope for
      `template-revision` (canonicalization and symlink handling for full-content startup hashing).

### Future Security Enhancements

- [ ] **Compilation-isolation feasibility scan:** investigate whether a non-native compiler
      execution model is realistic for Grunt's threat model. A Wasm-hosted `rustc` path is
      currently speculative and likely blocked on upstream toolchain support.

### API Design

- [ ] **Typed-handle split rollout:** implement and document the decided
      `CompiledScript` + `PreparedScript<S, Req, Res>` API shape across examples and migration
      notes.
- [ ] **`execute` host state ownership:** `execute` takes `host_state: S` by value. Document
      explicitly that `S` must be cheap to move (i.e. contain only `Arc`-wrapped resources).
      Consider whether a factory `impl Fn() -> S` signature would be cleaner.
- [ ] **`Dependency` convenience constructors:** decide whether to add ergonomic constructors
      (`crates_io`, `git`, `path`) or keep explicit struct literals for API clarity.
- [ ] **`GruntConfig` validation:** document what `Grunt::new` does with degenerate inputs:
      `max_concurrent_builds = 0`, `retain_copies = 0`, empty `root_dir`, etc. Fail fast with
      actionable errors or clamp to minimums.

### Vault

- [ ] **Wasm artifact size limit:** a monomorphization-heavy or malformed script could produce a
      very large artifact. Add a configurable `max_artifact_bytes` limit (in `CompilePolicy` or
      `GruntConfig`) and fail compilation if exceeded before persisting.
- [ ] **Precompiled module serialization default:** step 6 of the pipeline marks Wasmtime module
      serialization as "optional". Given it eliminates repeated Wasm→native compilation on
      restart, it should be default-on with an explicit opt-out, not opt-in.
- [ ] **Graceful shutdown / `Drop` behavior:** unspecified what happens when `Grunt` is dropped
      with active builds in flight. Define: does `Drop` wait for active builds, cancel them, or
      leave workspace copies dirty? The process lock and redb index both need clean-close
      semantics. The epoch-ticker background thread must also be joined or detached cleanly on
      drop; a leaked ticker calling `engine.increment_epoch()` after the engine is gone is
      undefined behavior.

### API Design (continued)

- [ ] **`prepare()` call coalescing:** multiple concurrent `prepare()` calls with the same source
      hash (all cache misses) each spawn a separate Cargo invocation, wasting build slots. Decide
      whether to coalesce in-flight compilations for identical cache keys so only one build runs
      and the rest wait on it.
- [ ] **`prepare()` async cancellation safety:** if the caller drops the `prepare()` future
      mid-build, the behavior of the Cargo subprocess and workspace slot is unspecified. Define:
      does the subprocess get killed, does the build detach and complete in the background, or is
      the slot leaked until timeout?
- [ ] **`GuestError` decoding ergonomics:** `GruntError::GuestError(Vec<u8>)` exposes the bincode
      encoding as a user-visible detail — integrators must import and call `bincode::deserialize`
      directly. Consider whether Grunt should provide a typed `GruntError<E>` (with `E` as a
      config-level type parameter) so guest errors are decoded automatically.

### Forge / Cache

- [ ] **Workspace pool crash recovery:** if the process crashes during a workspace copy, the
      destination directory may be partially copied. On startup, Grunt should validate pool slot
      integrity (e.g., via a completion marker file) and discard incomplete slots.
- [ ] **Cache clear partial failure:** if `Grunt::new` detects a stale `startup-revision` and
      begins clearing the cache but fails partway (disk full, I/O error), subsequent startup may
      encounter a mixed-state cache. Specify behavior: retry on next startup, fail fast with
      actionable error, or proceed with best-effort recovery.

### Documentation

- [ ] **`grunt-sdk` vs `grunt-sdk-host` packaging:** spec says "crate (or feature flag)" without
      deciding. Resolve: two separately published crates (`grunt-sdk` / `grunt-sdk-host`) or one
      crate with a `host` feature gate. Two crates avoids leaking host dependencies into guest
      builds.
- [ ] **Integrator responsibility matrix:** explicitly document what Grunt guarantees vs what
      integrators must handle.
