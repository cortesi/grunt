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
  valid (template manifests, lockfile, toolchain, compile-policy, Grunt version). Computed once at
  startup and treated as immutable for the process lifetime.
- **TemplateSpec**: integrator-supplied configuration that defines the curated dependency set,
  WIT interface, and compile policy for the managed workspace. Trusted input; scripts cannot
  influence it.
- **WIT interface**: the WebAssembly Interface Types definition provided by the integrator as part
  of `TemplateSpec`. Defines shared types (request/response, host API types), host function
  signatures, and the `execute` export signature. Single source of truth for the host↔guest ABI.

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

- WIT file/directory: defines all shared types, host function signatures, and the `execute` export
  signature. Single source of truth for the host↔guest ABI.
- dependency set (crate, version requirement, source, features) for script-visible crates
- optional Rust helper source (`helpers.rs`): ergonomic wrappers or utilities available in scripts
  beyond what `cargo component` generates from the WIT
- compile policy defaults (by default: `forbid_unsafe`, `panic = abort`, threads disabled)

```rust
pub struct TemplateSpec {
    pub wit_path:       PathBuf,      // WIT file or directory
    pub dependencies:   Vec<Dependency>,
    pub helpers_src:    Option<String>, // optional Rust source compiled into the template
    pub compile_policy: CompilePolicy,
}
pub struct Dependency {
    pub name:     String,
    pub version:  String,           // semver requirement
    pub source:   DependencySource, // crates.io, git, path
    pub features: Vec<String>,
}
pub struct CompilePolicy {
    pub forbid_unsafe:    bool,
    pub panic_abort:      bool,
    pub threads_disabled: bool,
    pub banned_macros:    Vec<String>,
}
```

Grunt-controlled template outputs:

- generated `Cargo.toml` and `Cargo.lock` from `TemplateSpec` only
- generated WIT bindings (via `cargo component`) as `src/bindings.rs`
- generated `src/lib.rs` wrapper: re-exports WIT bindings and `execute` export glue
- optional `src/helpers.rs` copied from integrator-provided source
- mutable `src/script.rs` target that receives untrusted script code per `prepare()`

Untrusted script input:

- script body source written to `src/script.rs`
- no control over dependencies, features, manifest fields, build scripts, WIT, or helpers

Build execution defaults:

- Grunt uses the system-installed Rust toolchain. No toolchain management in-library.
- On startup, Grunt validates that `rustc`, `cargo`, `cargo-component`, and the `wasm32-wasip2`
  target are available. Preflight failure returns actionable setup errors from `Grunt::new`.
- Per-script builds use `cargo component build --target wasm32-wasip2 --locked --frozen --offline`.
- Dependency resolution happens during template creation, not per script.
- Template regeneration happens only on process startup/restart.

**ABI:** Each script compiles to a single self-contained WASI component. The component model
canonical ABI handles all type marshalling between host and guest — no serialization library
(serde, bincode) is needed in the guest. The `execute` function signature is typed, defined in
WIT, and called via Wasmtime's typed component API on the host.

Prelude policy:

- `src/prelude.rs` may include type/trait declarations, constants, and function/method bodies.
- Scripts compile against the generated prelude but cannot mutate it.

Dependency and compile-time execution policy:

- Grunt does not impose built-in source restrictions for `TemplateSpec` dependencies; source policy
  is fully integrator-controlled.
- Grunt does not deny `proc-macro` crates or `build.rs` by default.
- Grunt documents that proc-macros and build scripts execute code during compilation and therefore
  increase compile-time security risk (see [Security Model](#security-model)).

Host API signature hash:

- Grunt derives the host API signature hash from the WIT file content.
- This hash is part of `template-revision` and participates in cache invalidation.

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

`template-revision` is a hash of all copy-validity inputs (template manifests, lockfile, toolchain,
compile-policy inputs that affect source wrapping, and Grunt versioned template logic). It is
computed at host startup and treated as immutable for the process lifetime.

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

Invalidation and cache busting:

- template updates are only supported on host restart (no hot template mutation)
- at startup, Grunt computes current `template-revision` and compares it to a persisted startup
  marker stored in `root_dir/cache/startup-revision`
- if the marker differs, Grunt clears all persistent caches (`root_dir/cache/` and
  `root_dir/workspace/pool/`) before accepting work
- after invalidation, Grunt writes the new startup marker
- stale revision directories can also be reclaimed asynchronously via LRU/TTL cleanup

`Grunt::new` fails fast on any startup failure (toolchain missing, disk full, WIT validation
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

Execution outcomes are classified into:

- success (typed response)
- guest error (returned as a structured error)
- trap (e.g. out-of-bounds, unreachable)
- timeout (epoch deadline reached)
- host error (linking failures, serialization failures, etc.)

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
from the serialized response payload.

#### Compiled-Code Caching

Grunt uses two cache layers:

- **Primary Grunt cache**: Wasm artifacts and metadata (plus optional serialized modules).
- **Secondary Wasmtime cache**: Wasm→native compilation cache, enabled by default.

The primary cache index is stored in an embedded KV store (e.g. redb) under
`root_dir/cache/index.redb`.

Wasmtime cache is persisted under `root_dir/cache/wasmtime/` and is enabled by default. This layer
reduces repeated Wasm→native compilation cost and complements (but does not replace) Grunt's
Rust→Wasm artifact cache.

##### Cache Key (Invalidation)

A cache entry is valid only if all inputs match. The cache key is the combined hash of:

- script source hash (SHA-256 of the source string)
- `template-revision` (covers: WIT content, dependency graph, compile policy, Grunt version,
  `grunt-sdk` version, toolchain fingerprint, target triple, compiler/linker flags)

The `template-revision` subsumes most inputs that would otherwise be individual cache key
components. It is computed once at startup and remains fixed for the process lifetime. A WIT
change, dependency update, or toolchain upgrade all produce a new `template-revision` and
therefore invalidate all cached script artifacts.

##### Eviction

Cache policy supports:

- size limit in bytes
- LRU eviction
- optional TTL
- crash-safe garbage collection (two-phase remove or tombstones)

### Link (Host↔Guest Fidelity Bridge)

#### ABI Design

Each script compiles to a single self-contained WASI component. The component model's canonical
ABI is the serialization layer — no serde or bincode is needed anywhere in the guest. Types defined
in WIT are marshalled across the component boundary by the runtime.

```
Host (Rust)
    │  typed call: execute(UpdateUserRequest) → Result<UpdateUserResponse, GuestError>
    │  [component model canonical ABI handles marshalling]
    ▼
Script Component                           [compiled once per unique script source]
    │  prelude types + script logic
    │  imports host functions via WIT (fetch-user, save-user)
    │  exports execute(req) → result<res, guest-error>
    ▼
Host (Rust)
```

The host calls `execute` via Wasmtime's typed component API:

```rust
let func = instance.get_typed_func::<(UpdateUserRequest,), (Result<UpdateUserResponse, GuestError>,)>(
    &mut store, "execute"
)?;
let (result,) = func.call_async(&mut store, (request,)).await?;
```

No serialization code on either side. The component model canonical ABI converts between host Rust
types and the WIT wire representation automatically.

#### WIT Interface

The integrator provides a WIT file as part of `TemplateSpec`. This is the single source of truth
for all shared types and function signatures. The WIT defines one world — `script` — which every
compiled script implements:

```wit
package my-app:example@0.1.0;

world script {
    // Host functions the script can call
    import db-host: interface {
        fetch-user: func(id: u64) -> result<user, db-error>;
        save-user:  func(user: user) -> result<_, db-error>;
    }

    // Shared types
    record user       { id: u64, name: string, email: string, active: bool }
    variant db-error  { not-found(string), permission-denied(string), internal(string) }

    // Script I/O — typed, not bytes
    record update-user-request  { user-id: u64, new-name: string }
    record update-user-response { updated-user: user }
    variant guest-error         { db(db-error), invalid-input(string) }

    export execute: func(req: update-user-request)
        -> result<update-user-response, guest-error>;
}
```

All scripts compiled against this `TemplateSpec` share this `execute` signature. Different I/O
shapes require a separate Grunt instance with a different `TemplateSpec`.

WIT content is part of the `template-revision` hash. Any WIT change invalidates all cached
artifacts and forces a full rebuild.

#### SDK Crate (`grunt-sdk`)

Grunt ships a single `grunt-sdk` crate used in the guest:

- `cargo component`-generated WIT bindings (re-exported as `prelude::*`)
- Ergonomic host-function wrappers (e.g. `Db` wrapping the raw WIT import bindings)
- The `Execute` trait and `export!` macro so script authors don't see WIT directly

Script authors write:

```rust
use prelude::*;  // User, Db, UpdateUserRequest, UpdateUserResponse, GuestError

fn execute(req: UpdateUserRequest) -> Result<UpdateUserResponse, GuestError> {
    // script logic — no serde, no bytes, no unsafe
}

grunt_sdk::export!(execute);
```

#### Guest Error Contract

Guest-domain failures are expressed as WIT variant types in the integrator's `script` world (e.g.
`guest-error` above). The integrator defines the error variants; Grunt's host-side `GruntError`
enum wraps them as `GruntError::GuestError(...)`.

There is no Grunt-mandated `GruntGuestError` struct. Error shape is fully integrator-controlled
via the WIT `guest-error` variant. The only constraint: the `execute` export must return
`result<Res, guest-error>` where `guest-error` is a WIT variant in the `script` world.

### Architecture Defaults (MVP)

| Concern | Default |
|---|---|
| Workspace isolation | `WorkspaceMode::PerJobCopyPool` |
| Pool slot retention | `retain_copies = N` per template revision |
| Template updates | host restart only |
| Cache invalidation on template change | full clear before serving requests |
| Compilation | two-phase: `cargo check` then `cargo build` |
| Toolchain | system-installed; preflight on `Grunt::new` |
| Hardening | `#![forbid(unsafe_code)]`, `panic = abort`, threads disabled |
| Compiler profile | `opt-level = 1`, `lto = off`, `debuginfo = 1` |
| Performance tuning | one global mode toggle (balanced vs max-perf); no per-script tuning |
| Policy scope | global; per-script/per-call overrides limited and opt-in |
| ABI | WASI component model; typed `execute` via component canonical ABI; no serde/bincode |
| WASI | deny-all by default |
| Guest entrypoint | typed `execute(req) -> result<res, guest-error>` per integrator WIT |
| Wasmtime cache | enabled by default at `root_dir/cache/wasmtime/` |

## Worked Example: Host Database API

This section walks through a concrete end-to-end example. The integrator exposes a `Db` struct
with two operations: `fetch_user(id) -> User` and `save_user(user)`. Scripts fetch a user, modify
it, and save it back. The example covers:

- (a) how the integrator defines the host API and types
- (b) what the compilation process produces
- (c) how execution flows at runtime
- (d) the role WIT plays throughout

### (a) Host Definition

#### Step 1: Write the WIT

The integrator provides a WIT file as part of `TemplateSpec`. This is the single source of truth
for all types and function signatures. `cargo component` generates consistent Rust code from it
on both the host and guest sides; nothing else needs to agree on these types.

```wit
package my-app:db@0.1.0;

world script {
    // Host functions the script can call
    import db-host: interface {
        record user      { id: u64, name: string, email: string, active: bool }
        variant db-error { not-found(string), permission-denied(string), internal(string) }
        fetch-user: func(id: u64) -> result<user, db-error>;
        save-user:  func(user: user) -> result<_, db-error>;
    }

    // Script I/O — typed, no bytes
    record update-user-request  { user-id: u64, new-name: string }
    record update-user-response { updated-user: db-host.user }
    variant guest-error         { db(db-host.db-error), invalid-input(string) }

    export execute: func(req: update-user-request)
        -> result<update-user-response, guest-error>;
}
```

One world — `script` — which every compiled script implements. All scripts in a Grunt instance
share this `execute` signature. Different I/O shapes require a separate Grunt instance.

#### Step 2: Implement the Host API in Rust

`cargo component` generates a Rust trait from the WIT `db-host` interface:

```rust
use my_app::db::script::db_host::{Host, User, DbError};

struct DbHostImpl { pool: Arc<PgPool> }

impl Host for DbHostImpl {
    async fn fetch_user(&mut self, id: u64) -> Result<User, DbError> {
        let row = self.pool
            .query_one("SELECT id, name, email, active FROM users WHERE id = $1", &[&(id as i64)])
            .await
            .map_err(|_| DbError::Internal("query failed".into()))?;
        Ok(User { id, name: row.get("name"), email: row.get("email"), active: row.get("active") })
    }

    async fn save_user(&mut self, user: User) -> Result<(), DbError> {
        self.pool
            .execute("UPDATE users SET name=$1, email=$2, active=$3 WHERE id=$4",
                     &[&user.name, &user.email, &user.active, &(user.id as i64)])
            .await
            .map_err(|_| DbError::Internal("write failed".into()))?;
        Ok(())
    }
}

impl HostApi for DbHostImpl {
    fn link(&self, linker: &mut wasmtime::component::Linker<HostState>) -> anyhow::Result<()> {
        // Generated by cargo component — no hand-written linker registration.
        my_app::db::script::db_host::add_to_linker(linker, |state| &mut state.db_host)?;
        Ok(())
    }
}
```

#### Step 3: Configure Grunt

```rust
let grunt = Grunt::new(GruntConfig {
    root_dir:              PathBuf::from("./grunt_data"),
    max_concurrent_builds: 4,
    workspace_mode:        WorkspaceMode::PerJobCopyPool { retain_copies: 4 },
    template: TemplateSpec {
        wit_path:       PathBuf::from("./wit/"),
        dependencies:   vec![/* any crates scripts need */],
        helpers_src:    None,
        compile_policy: CompilePolicy::default(),
    },
    wasi_policy: WasiPolicy::deny_all(),
    host:        Box::new(DbHostImpl { pool }),
}).await?;
```

`Grunt::new` reads the WIT, validates it, and computes `template-revision`.

### (b) Compilation

When `grunt.prepare(source)` is called, the workspace already has:

- Generated WIT bindings (`src/bindings.rs`) from `cargo component`: `User`, `DbError`,
  `UpdateUserRequest`, `UpdateUserResponse`, `GuestError` as native Rust types.
- `grunt-sdk` crate: provides the `Execute` trait, `export!` macro, and an ergonomic `Db` wrapper
  around the raw WIT import stubs (`db.fetch_user(42)` rather than calling generated stubs
  directly).
- An empty `src/script.rs`, ready to receive the script source.

The script is written to `src/script.rs`. The LLM (or user) writes:

```rust
use prelude::*;  // User, Db, UpdateUserRequest, UpdateUserResponse, GuestError

fn execute(req: UpdateUserRequest) -> Result<UpdateUserResponse, GuestError> {
    let db = Db::connect();
    let mut user = db.fetch_user(req.user_id)?;
    user.name = req.new_name;
    db.save_user(&user)?;
    Ok(UpdateUserResponse { updated_user: user })
}

grunt_sdk::export!(execute);
```

No `unsafe`, no WIT, no serialization, no `async`. `Db` is a thin wrapper: `db.fetch_user(42)`
calls the WIT import `my-app:db/script/db-host#fetch-user(42)`, routed by Wasmtime to
`DbHostImpl::fetch_user` at execution time.

`cargo component check` validates the script against the WIT types. Type errors in `src/script.rs`
are returned as normalized diagnostics. `cargo component build` then produces a single self-
contained WASI component: prelude types + script logic + std. No serde, no bincode.

### (c) Execution

```rust
let response: UpdateUserResponse = script.execute(UpdateUserRequest {
    user_id:  42,
    new_name: "Alice Smith".into(),
}).await?;
```

Runtime data flow:

```
Host
  │  component model canonical ABI marshals UpdateUserRequest
  ▼  call execute(req)
Script component instance
  │  db.fetch_user(42)
  │    └─▶ WIT import: db-host#fetch-user(42)
  │          └─▶ Wasmtime → DbHostImpl::fetch_user(42) → SQL → User { name: "Bob", ... }
  │  user.name = "Alice Smith"
  │  db.save_user(&user)
  │    └─▶ WIT import: db-host#save-user(user)
  │          └─▶ Wasmtime → DbHostImpl::save_user(user) → SQL write → Ok(())
  │  return Ok(UpdateUserResponse { updated_user: user })
  │  component model canonical ABI marshals UpdateUserResponse
  ▼
Host  ←  UpdateUserResponse
```

Instantiation sequence (per call):

1. Retrieve script `Module` from cache (or compile; cached on first use).
2. Create a `Store` with resource limits (memory cap, epoch timeout).
3. Register host functions via `DbHostImpl::link()`.
4. Instantiate the script component. Call `execute(req)`.

### (d) WIT's Role

WIT serves three distinct roles in Grunt:

**1. Single type definition.** `User`, `DbError`, `UpdateUserRequest`, `UpdateUserResponse`, and
`GuestError` are defined once. `cargo component` generates consistent Rust from this for both the
host (`DbHostImpl` trait) and the guest (`prelude::*` re-exports). Host and guest cannot disagree
on field names, ordering, or types.

**2. Host function contracts and ABI.** `fetch-user` and `save-user` are declared in WIT with
explicit signatures. `cargo component` generates the `Host` trait on the host side and call stubs
on the guest side. Crucially, the component model canonical ABI handles all type marshalling for
both host functions *and* the `execute` return value — no serialization code required anywhere.
Wasmtime validates at link time that the host's registered functions match the WIT signatures.

**3. Cache invalidation.** WIT content is part of the `template-revision` hash. Any WIT change —
adding a field to `User`, changing a function signature, adding a host function — produces a new
`template-revision`, invalidating all cached artifacts and forcing a full rebuild.

## Integrator API

### Types

```rust
pub struct GruntConfig {
    pub root_dir:              PathBuf,
    pub max_concurrent_builds: usize,
    pub workspace_mode:        WorkspaceMode,
    pub template:              TemplateSpec,
    pub wasi_policy:           WasiPolicy,
    pub host:                  Box<dyn HostApi>,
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

pub trait HostApi: Send + Sync {
    /// Add host function imports to the component model linker.
    fn link(&self, linker: &mut wasmtime::component::Linker<HostState>) -> anyhow::Result<()>;
}

pub struct Script {
    pub id: ScriptId,
    pub wasm_hash: [u8; 32],
    /* ... */
}

/// Stable identifier for a compiled script. Derived from the cache key hash.
pub type ScriptId = [u8; 32];

#[derive(Debug)]
pub enum GruntError {
    /// Compilation failed; contains the normalized diagnostic report.
    CompileError(CompileReport),
    /// Guest returned a structured error value.
    GuestError(GruntGuestError),
    /// Wasm trap (e.g. out-of-bounds, unreachable).
    Trap(String),
    /// Epoch deadline reached.
    Timeout,
    /// Host-side failure (linking, serialization, I/O).
    HostError(anyhow::Error),
}
```

`GruntConfig.host` is required. Integrators that need no custom host functions pass a no-op impl;
this makes the absence of host functions an explicit choice.

The API is async-only. Integrators that need a synchronous wrapper can use `tokio::block_on` or
similar.

### Initialization

```rust
let grunt = Grunt::new(GruntConfig {
    root_dir: PathBuf::from("./grunt_data"),
    max_concurrent_builds: 4,
    workspace_mode: WorkspaceMode::PerJobCopyPool { retain_copies: 4 },
    template: TemplateSpec { /* ... */ },
    wasi_policy: WasiPolicy::deny_all(),
    host: Box::new(MyHostApi::new()),
}).await?;
```

### Prepare and Execute Loop

```rust
// 1) Prepare (hash → cache lookup → compile if miss)
let script = match grunt.prepare(llm_code).await {
    Ok(s) => s,
    Err(GruntError::CompileError(report)) => {
        return handle_llm_fix(report.to_json());
    }
    Err(e) => return Err(e.into()),
};

// 2) Execute typed call
let result: MyResponseType = script.execute(my_request_data).await?;
```

### `Script::execute` Signature

```rust
impl Script {
    /// Execute the compiled script with a request payload.
    ///
    /// Each call instantiates a fresh Wasm store with its own resource limits.
    /// The same `Script` may be called concurrently.
    pub async fn execute<Req: Serialize, Res: DeserializeOwned>(
        &self,
        req: Req,
    ) -> Result<Res, GruntError> {
        /* ... */
    }
}
```

Each call instantiates a fresh composed Store (base + logic). Instance pooling is deferred until
benchmarks show it is needed.

## Compilation Pipeline

The Forge and Vault architecture sections describe the subsystems; this section describes the
end-to-end flow for a single `prepare()` call.

### Inputs

- `source: String` — the script logic
- workspace template (prelude types + WIT bindings + `grunt-sdk`; dependencies from `TemplateSpec`)
- `template-revision` (covers toolchain, WIT, deps, policy, Grunt version — all fixed at startup)
- policy knobs (default hardening: `#![forbid(unsafe_code)]`, `panic = abort`, threads disabled)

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
   - Reject script-driven multi-file inclusion patterns (`mod foo;`, `#[path=...]`) via
     pre-compilation static analysis on `src/script.rs`.
   - Block compile-time ambient-access macros (`include_*`, `env!`, `option_env!`) by default via
     pre-compilation static analysis.
   - Enforce source policy (including `#![forbid(unsafe_code)]` and banned macros/attributes).
   - Apply compile defaults `panic = abort` and threads disabled.

   Static analysis is done via token scan (not full AST parse) on `src/script.rs` before any
   Cargo invocation. The threat model is hallucinated code, not adversarial bypass, so a token
   scan is sufficient for MVP. A `syn`-based parse is the upgrade path if stricter enforcement is
   needed.

3. **Compute cache key**
   - Hash: script source + `template-revision` (see [Cache Key](#cache-key-invalidation)).

4. **Cache lookup**
   - If hit: return `Script` referencing cached artifacts.

5. **Typecheck phase (required)**
   - Run `cargo check --target wasm32-wasip2 --locked --frozen --offline --message-format=json`.
   - Rationale: `cargo check` is significantly faster than `cargo build`; returning errors early
     avoids the full codegen cost for scripts with type errors (the common LLM failure mode).
   - If errors: return `CompileError` immediately and skip build.

6. **Build artifact**
   - Run `cargo component build --target wasm32-wasip2 --locked --frozen --offline`.
   - Output is a single self-contained WASI component: prelude types + script logic + std.
   - No serde or bincode in the guest; component model canonical ABI handles marshalling.
   - Extract wasm output path.
   - Validate WIT export contract: exactly one `execute` export matching the WIT world signature;
     zero or unexpected exports → error.

7. **Persist artifacts + index**
   - Store wasm bytes, metadata.
   - Optionally precompile/serialize module for Wasmtime and store it.

8. **Release workspace slot**
   - Return slot to pool after scrubbing mutable files.
   - Apply idle-retention policy (`retain_copies = N`) and evict excess idle slots.

## Execution Pipeline

The Execution Pipeline describes a single `Script::execute()` call.

1. **Load script module**
   - Retrieve the script `Module` from cache (Wasm → native compilation via Wasmtime cache).
   - After first load the `Module` is resident; concurrent calls to the same script share it.

2. **Instantiate**
   - Create a per-call `Store` with resource limits (memory cap, epoch timeout).
   - Register host functions via `HostApi::link()`.
   - Instantiate the script component via `wasmtime::component::Linker`.

3. **Invoke**
   - Call the typed `execute` export via Wasmtime's component API.
   - Component model canonical ABI marshals the request in and the response out.
   - Host function calls within the script are routed to `HostApi` implementations synchronously.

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
      "file": "src/script.rs",
      "line": 12,
      "column": 5,
      "end_line": 12,
      "end_column": 18,
      "level": "error",
      "code": "E0308",
      "message": "mismatched types: expected `String`, found `i32`",
      "help": "…",
      "code_frame": {
        "start_line": 10,
        "lines": ["10 | ...", "11 | ...", "12 | let x: String = 1;", "   |                ^^^"]
      }
    }
  ],
  "summary": { "errors": 1, "warnings": 0 },
  "raw": { "stderr": "…", "stdout": "…" }
}
```

Note: the `file` field will show `src/lib.rs` for errors in the generated wrapper and
`src/script.rs` for errors in user-provided code. LLM feedback loops should filter to
`src/script.rs` spans.

### Runtime Errors

- `timeout`
- `trap` (with trap code/message)
- `guest_error` (`GruntGuestError { code, message, data }`)
- `host_error` (linking, decode/encode, I/O)

## Security Model

### Threat Model

- Scripts are untrusted and may be malicious or buggy.
- Integrator-supplied template inputs (`TemplateSpec`, including dependencies and prelude) are
  trusted configuration.
- Grunt is not a hardened defense against compiler/toolchain/kernel zero-days.

### Compile-Time Boundary

Scripts cannot influence:

- `Cargo.toml`, `Cargo.lock`, or the dependency graph
- `src/prelude.rs`
- build scripts or proc-macro behavior

Per-script builds:

- compile only by mutating `src/script.rs` in the generated template
- run with `--locked --frozen --offline`
- dependency selection is integrator-controlled through `TemplateSpec`

**Static analysis (pre-compilation):**

- `mod foo;` and `#[path=...]` declarations are rejected to prevent multi-file inclusion.
- `include_*`, `env!`, and `option_env!` macros are blocked by default.
- Validation is done via token scan on `src/script.rs` before any Cargo invocation.

**Compile-time risk:**

- `proc-macro` crates and `build.rs` scripts execute code during compilation.
- These are allowed by default when present in trusted `TemplateSpec` dependencies.
- Integrators that include proc-macros or build scripts accept elevated compile-time risk.
- Grunt documents this risk; dependency-source and crate-policy restrictions are
  integrator-controlled.

### Runtime Containment

- strict WASI capabilities (deny-by-default)
- hard memory caps
- hard timeouts via epoch interruption
- bounded host function surface
- no additional determinism guarantees across runs/machines

### Default Hardening Policy

These defaults are active unless explicitly overridden by the integrator:

- `#![forbid(unsafe_code)]` injected via generated `src/lib.rs`
- compile with `panic = abort`
- threads disabled

## Operations and Quality

### Observability

Grunt emits structured events and metrics:

- build time (check phase / build phase), cache hit rate
- diagnostic counts per level/code
- execution time, timeout rate
- trap rate and top trap reasons
- artifact cache size, evictions

Grunt uses `tracing` with no default subscriber. Integrators wire up their own subscriber; Grunt
emits spans and events but never configures output.

### Testing Strategy

- Golden tests for diagnostic normalization (compile known broken snippets).
- Property tests for cache key stability.
- Concurrency tests (parallel prepare + execute).
- Fault injection: kill builds mid-flight; verify cache index consistency.
- Sandbox tests: infinite loop timeout; allocation bomb memory cap.

## Open Questions Checklist

Use this as the working queue for the next iteration passes. Questions embedded in the document
above are in addition to the following.

### Vault (Execution)

- [ ] **Panic/trap mapping:** define how guest panics and traps are surfaced (structured error type
      vs raw trap string).
- [ ] **Concurrency in execution:** `Script::execute` is instantiate-per-call; confirm this is
      sufficient or define an instance pool for hot scripts.

### WIT and Component Model

- [ ] **WIT validation at startup:** define what Grunt checks when reading the integrator's WIT
      (valid syntax, required `execute` export present, required world name, etc.).
- [ ] **Feasibility spike:** confirm that a single self-contained `cargo component` build with the
      prelude + script + std produces working typed `execute` calls via Wasmtime's component API.
      Measure artifact sizes and instantiation latency.
- [ ] **WIT type constraints:** identify any WIT type limitations that affect integrator ergonomics
      (e.g. recursive types, generic-like patterns, optional fields).

### Caching and Persistence

- [ ] **Artifact layout on disk:** directory structure under `root_dir` (workspace, targets, wasm
      artifacts, compiled blobs, logs).
- [ ] **Eviction policy details:** do we support explicit "pin" semantics for hot scripts, and what
      race guarantees do we provide around eviction vs active use?
- [ ] **Crash consistency:** what invariants must hold if the process dies mid-build/mid-write?
      Define two-phase commit/tombstoning strategy.
- [ ] **Cross-process locking:** if multiple processes point at the same `root_dir`, what happens?
      Do we forbid it or lock?

### DX and API Ergonomics

- [ ] **Typed vs untyped call:** do we expose both (`call_bytes` and `call<T,U>`) for
      flexibility/debugging?
- [ ] **Per-call overrides:** do we allow timeouts/memory caps per call (within global maxima)?
- [ ] **LLM feedback helpers:** do we ship a helper to format diagnostics into "LLM-friendly"
      prompts (or keep it raw JSON only)?

### Observability and Testing

- [ ] **Metric names + cardinality:** define stable metrics and avoid high-cardinality labels (e.g.,
      hashing scripts vs logging IDs).
- [ ] **Sandbox test gaps:** add coverage beyond current timeout/memory cases (e.g., huge stdout,
      recursion/stack overflow).
- [ ] **Performance harness:** define benchmarks for: cold build, warm build, cache hit,
      instantiation, call latency.

### Documentation

- [ ] **Integrator responsibility matrix:** explicitly document what Grunt guarantees vs what
      integrators must handle.
