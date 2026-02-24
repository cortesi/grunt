# Grunt Implementation Plan

This checklist turns `docs/spec.md` into staged implementation work. Code samples in the spec are
advisory; we may deviate in small, local ways where needed for correctness, toolchain constraints,
or API clarity, while preserving the specified behavior and guarantees.

Read `docs/spec.md` in full before starting. Key sections to internalize: Architecture (Forge,
Vault, Link), Integrator API, Compilation Pipeline, Execution Pipeline, Error Model, Security Model.

---

## Repository and Module Map

```text
crates/
  grunt/              # main library — bulk of the implementation
    src/
      lib.rs          # pub use re-exports only; no logic here
      config.rs       # GruntConfig, TemplateSpec, Dependency, DependencySource,
                      #   CompilePolicy, WasiPolicy, WorkspaceMode, ExecuteLimits
      codex.rs        # encode<T>/decode<T> — ONLY file that may import postcard
      error.rs        # GruntError, CompileReport, Diagnostic, DiagnosticSpan,
                      #   CodeFrame, DiagnosticLevel, DiagnosticSummary, ToolchainInfo, RawOutput
      host.rs         # HostApi<S> trait, HostRegistry<S> struct, register_host_fn! macro
      grunt.rs        # Grunt<S> struct, ::new(), prepare(); Grunt is Send+Sync
      forge/
        mod.rs        # pub use; internal sub-module only
        revision.rs   # template-revision SHA-256 computation
        template.rs   # workspace generation (Cargo.toml, lib.rs, prelude.rs, WIT, helpers)
        pool.rs       # FixedWorkspacePool, SharedSource, OwnedSlot RAII guard
        cache.rs      # artifact index (redb), atomic writes, LRU eviction, GC
        compile.rs    # async cargo invocation, pipe, cancellation
        diag.rs       # JSON message stream → Vec<Diagnostic> + CompileReport
        validate.rs   # token-scan: forbid_unsafe, banned_macros, blocked constructs
      vault/
        mod.rs
        engine.rs     # wasmtime::Engine init, epoch ticker thread, Drop join
        store.rs      # per-call Store, ResourceLimiter impl, WasiPolicy wiring
        execute.rs    # PreparedScript::execute, outcome classification
        cache.rs      # in-memory Arc/Weak component cache keyed by ScriptId
  grunt-guest/        # guest-facing library crate (re-exports macros + declares host fn stubs)
    src/
      lib.rs          # re-exports grunt_guest_macros; declare_host_fns! lives here
  grunt-guest-macros/ # proc-macro crate (must be its own crate; proc-macros can't be in lib)
    src/
      lib.rs          # #[proc_macro_attribute] and #[proc_macro] entry points
      main_macro.rs   # #[grunt_guest::main] — generates execute() component export + codex glue
      declare_fns.rs  # declare_host_fns! — generates typed host-call stubs
xtask/
  src/main.rs         # clap subcommands: tidy, test, check
demo/
  src/main.rs         # clap CLI: run <script.rs>, cache reset, cache info
  examples/           # .rs script fixtures (not Rust examples; plain source files for demo)
```

**Key dependencies — add to `[workspace.dependencies]` and inherit per crate:**

| Crate                | Dependency                                                          | Notes                                            |
| -------------------- | ------------------------------------------------------------------- | ------------------------------------------------ |
| `grunt`              | `wasmtime` (+ `async`, `component-model`, `cranelift`)              | required feature set                             |
| `grunt`              | `wasmtime-wasi`                                                     | WASI ctx builder                                 |
| `grunt`              | `cargo_metadata`                                                    | parse cargo/rustc JSON message stream robustly   |
| `grunt`              | `redb = "2"`                                                        | artifact cache index                             |
| `grunt`              | `postcard = { features = ["alloc"] }`                               | via codex only; never import elsewhere           |
| `grunt`              | `sha2 = "0.10"`                                                     | revision + cache key hashing                     |
| `grunt`              | `fs2 = "0.4"`                                                       | cross-platform advisory file lock                |
| `grunt`              | `proc-macro2`                                                       | token scanning in `forge::validate`              |
| `grunt`              | `serde = { features = ["derive"] }`                                 |                                                  |
| `grunt`              | `serde_json`                                                        | CompileReport::to_json(), rustc JSON parsing     |
| `grunt`              | `tokio = { features = ["full"] }`                                   |                                                  |
| `grunt`              | `tracing`                                                           | no subscriber wired; integrator's responsibility |
| `grunt`              | `anyhow`                                                            | internal error chaining                          |
| `grunt`              | `tempfile`                                                          | slot initialization scratch                      |
| `grunt-guest`        | `serde = { features = ["derive"] }`                                 |                                                  |
| `grunt-guest`        | `wit-bindgen`                                                       | internal WIT bindings for host.call/execute ABI  |
| `grunt-guest-macros` | `syn = { features = ["full"] }`, `quote`, `proc-macro2`             |                                                  |
| `xtask`              | `clap = { features = ["derive"] }`                                  |                                                  |
| `demo`               | `grunt`, `grunt-guest`, `tokio`, `clap = { features = ["derive"] }` |                                                  |

---

## Stage 1: Workspace Layout and Tooling Baseline

Lay out the repository and ensure a green baseline before feature work. Every subsequent stage
assumes `cargo check --workspace` and `cargo test --workspace` are green before proceeding.

1. [x] Create root `Cargo.toml` with `resolver = "2"`, `[workspace.package]` section containing
       `edition = "2024"`, `license`, `repository`, and `authors`. Add `[workspace.dependencies]`
       with pinned versions of all shared deps listed in the table above. Set `members` to
       `["crates/*", "demo", "xtask"]`. Add a `[profile.dev]` section with `opt-level = 1`,
       `debug = 1`, `lto = false` (used for guest wasm builds per spec §Architecture Defaults).

2. [x] Add `clippy.toml` with `msrv` set to current stable. Add `rustfmt.toml` (`edition = "2024"`,
       `imports_granularity = "Crate"`). Add root `[workspace.lints.rust]` (`unsafe_code = "warn"`,
       `missing_docs = "warn"`) and `[workspace.lints.clippy]` (`pedantic = "warn"` with selective
       allows for `must_use_candidate`, `missing_errors_doc`, `module_name_repetitions`).

3. [x] Scaffold `crates/grunt/Cargo.toml`, `crates/grunt-guest/Cargo.toml`, and
       `crates/grunt-guest-macros/Cargo.toml`. All three: `edition.workspace = true`,
       `[lints] workspace = true`. `grunt-guest-macros` must have `proc-macro = true`.
       Add deps from the table above to each crate's `[dependencies]`.

4. [x] Scaffold `xtask/Cargo.toml` with `[[bin]] name = "xtask"`. Implement `src/main.rs` with
       three `clap` subcommands:
   - `tidy`: shell out to `cargo fmt --all` then
     `cargo clippy --workspace --all-targets -- -D warnings`
   - `test`: shell out to `cargo test --workspace`
   - `check`: shell out to `cargo check --workspace --all-targets`
     Add `.cargo/config.toml` with `[alias] xtask = "run --package xtask --"` so you can call
     `cargo xtask tidy` from the repo root.

5. [x] Add minimal compilable skeletons: `crates/grunt/src/lib.rs` (empty),
       `crates/grunt-guest/src/lib.rs` (empty), `crates/grunt-guest-macros/src/lib.rs`
       (empty `#[proc_macro_attribute] pub fn main(...)` stub). Add a single
       `#[test] fn smoke() {}` to each. Verify:
   - `cargo check --workspace` exits 0
   - `cargo test --workspace` exits 0
   - `cargo xtask check` exits 0

6. [x] Scaffold `demo/Cargo.toml` (`edition.workspace = true`, `[lints] workspace = true`,
       dep on `clap`). Create `demo/src/main.rs` with a minimal clap CLI that prints `--help`.
       Verify: `cargo run --package demo -- --help` exits 0.

---

## Stage 2: API Skeleton and Shared Core Types

Define the public API surface with compilable stubs and clear module boundaries. No behavior
yet — types that compile, are testable by construction, and form the contract every later stage
fills in.

1. [x] Create `crates/grunt/src/config.rs`. Implement all config types from spec §Integrator API:
       `GruntConfig<S>` (all fields as listed in spec), `WorkspaceMode` enum, `TemplateSpec`,
       `Dependency`, `DependencySource`, `CompilePolicy` with `Default` impl matching spec defaults
       exactly (`forbid_unsafe: true`, `panic_abort: true`, `threads_disabled: true`,
       `banned_macros: vec![]`, `max_artifact_bytes: 50 * 1024 * 1024`), `WasiPolicy` (opaque
       struct + builder methods returning `Self`), `ExecuteLimits`, and a
       `GruntConfig::new(root_dir, template, host)` constructor that fills all optional fields with
       spec defaults. Derive `Debug`, `Clone` where sensible. Re-export everything from
       `crates/grunt/src/lib.rs`.
       Test: construct config with `GruntConfig::new(...)`; assert
       `compile_policy.forbid_unsafe == true`.

2. [x] Create `crates/grunt/src/error.rs`. Implement all types from spec §Diagnostics and Errors:
       `GruntError` enum, `CompileReport` (with `to_json() -> String` serializing the versioned
       JSON schema from spec §Error Model — `schema_version: 1`, `status: "compile_error"`),
       `Diagnostic`, `DiagnosticSpan`, `CodeFrame`, `DiagnosticLevel`, `DiagnosticSummary`,
       `ToolchainInfo`, `RawOutput`. Add `serde::{Serialize, Deserialize}` to all types appearing
       in `CompileReport`. Implement `std::fmt::Display` for `GruntError`.
       Test: construct a `CompileReport` with one error diagnostic; call `to_json()`; parse back
       with `serde_json::from_str`; assert `schema_version == 1` and `summary.errors == 1`.

3. [x] Create `crates/grunt/src/codex.rs` with exactly the interface from spec §Codex Interface:

   ```rust
   pub type Bytes = Vec<u8>;
   pub type Error = postcard::Error;
   pub fn encode<T: serde::Serialize>(value: &T) -> Result<Bytes, Error> { ... }
   pub fn decode<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T, Error> { ... }
   ```

   Add a `#[cfg(test)]` roundtrip test for a struct with multiple field types. This module is
   the sole importer of `postcard` in the entire `grunt` crate — enforce this in code review.
   No other `src/*.rs` file in `grunt` may have `use postcard` or `postcard::` in it.

4. [x] Create `crates/grunt/src/host.rs`. Define:
   - `pub trait HostApi<S>: Send + Sync {`
     `fn register(&self, registry: &mut HostRegistry<S>) -> anyhow::Result<()>; }`
   - `pub struct HostRegistry<S> { /* opaque; Vec of boxed handlers added later */ }`
   - No-op impl: `impl<S: Send + Sync + 'static> HostApi<S> for () { ... }`
   - Stub macro:
     `macro_rules! register_host_fn { ($reg:expr, $name:expr, $handler:expr) => {`
     `let _ = ($reg, $name, $handler); } }`
     Test: `let _: Box<dyn HostApi<()>> = Box::new(());` compiles and runs without panic.

5. [x] Create `crates/grunt/src/grunt.rs`. Define:
   - `pub struct Grunt<S> { _marker: std::marker::PhantomData<S> }` (fields added per stage)
   - `pub struct CompiledScript { pub id: ScriptId, pub component_hash: [u8; 32],`
     `pub warnings: Vec<Diagnostic> }`
   - `pub struct PreparedScript<S, Req, Res> { pub id: ScriptId, ... }`
   - `pub struct ScriptId([u8; 32])` with `Display` (full hex), `Debug` (8-char hex),
     `as_bytes()`, `to_hex()` per spec.
   - Stub `impl<S: Send + Sync + 'static> Grunt<S>`:
     `pub async fn new(config: GruntConfig<S>) -> Result<Self, GruntError>` and
     `pub async fn prepare(&self, source: impl Into<String>)`
     `-> Result<CompiledScript, GruntError>`
     both returning `Err(GruntError::HostError(anyhow::anyhow!("not implemented")))`.
   - Stub `impl CompiledScript`:
     `pub fn bind<S, Req, Res>(&self) -> PreparedScript<S, Req, Res>`.
   - Stub `impl<S, Req, Res> PreparedScript<S, Req, Res>`: `execute` and `execute_with_limits`.
     Verify: `cargo check --workspace` still green.

---

## Stage 3: Forge Startup and Template Management

Implement startup lifecycle, template revisioning, and workspace pool management. By end of stage,
`Grunt::new(config)` with `skip_warmup: true` successfully creates a workspace, acquires the
process lock, and populates pool slots.

1. [x] Create `crates/grunt/src/forge/revision.rs`. Compute `template-revision` as a `[u8; 32]`
       SHA-256 digest over all template inputs per spec §Terminology (in deterministic order):
   - `env!("CARGO_PKG_VERSION")` (Grunt version)
   - `rustc --version` output (toolchain)
   - For each `Dependency` (sorted by name): name, version string, source type, features
   - For `DependencySource::Path` deps: SHA-256 over all files under the dep root, sorted by
     canonical path, each entry = SHA-256(canonical_path_bytes ++ file_content_bytes);
     follow symlinks per spec
   - `CompilePolicy` fields serialized deterministically
   - `helpers_src` map serialized in sorted key order
     Return the raw digest (`[u8; 32]`) plus a helper for lowercase hex encoding used in paths
     and logs. Tests:
   - Same inputs → same hash (stable across two calls)
   - Change one `helpers_src` entry → different hash
   - Change `CompilePolicy::forbid_unsafe` → different hash

2. [x] Create `crates/grunt/src/forge/template.rs`. Implement `generate_template(spec, dest_dir)`:
   - `dest_dir/Cargo.toml`: generate from `TemplateSpec` — `[package]` (name = "grunt-script",
     edition = "2024"), `[lib]` with `crate-type = ["cdylib"]`, `[dependencies]` from spec
     deps, `[profile.dev]` with `opt-level = 1, debug = 1, lto = false`, and
     `panic = "abort"` when `CompilePolicy::panic_abort`. Add `grunt-guest` as a dependency.
   - `dest_dir/src/lib.rs`: generated wrapper that re-exports `prelude`, wires helper modules,
     and declares `mod script;` (script itself owns `#[grunt_guest::main]` as in spec examples).
   - `dest_dir/src/prelude.rs`: `pub use <dep>::*;` for each TemplateSpec dependency.
   - `dest_dir/wit/grunt-runtime.wit`: verbatim WIT world from spec §ABI.
   - `dest_dir/src/script.rs`: placeholder `// script placeholder` (gets overwritten per job).
   - `dest_dir/.cargo/config.toml`: target-specific rustflags for
     `CompilePolicy::threads_disabled` when enabled.
   - For each `(path, content)` in `helpers_src`: write `dest_dir/<path>`.
   - Generate `dest_dir/Cargo.lock` (`cargo generate-lockfile --manifest-path ...`) so
     per-script builds can use `--frozen`.
     Test: call with a minimal `TemplateSpec`; assert all expected files exist with
     non-empty content; assert `Cargo.toml` contains the dep name.

3. [x] Create `crates/grunt/src/forge/pool.rs`. Implement `FixedWorkspacePool`:
   - Directory structure: `root_dir/workspace/pool/<revision-hex>/<slot-id>/`
   - Completion marker: `<slot-dir>/.grunt-slot-ready` (written last during init)
   - `pub struct OwnedSlot` — RAII guard; `Drop` impl scrubs `src/script.rs` (and any other
     mutable files) but does NOT delete `target/` (warm artifacts preserved per spec)
   - `acquire() -> OwnedSlot`: returns idle slot or initialises a new one by copying the
     template dir tree; blocks (via `tokio::sync::Semaphore`) if all slots are active
   - Slot init: `fs::copy_dir_all(template, slot)` (write your own; std doesn't have it);
     write completion marker as final step; on partial init failure delete the slot dir
   - On `FixedWorkspacePool::new`: scan existing slot dirs; discard any missing marker
   - Also implement `SharedSource` using a `tokio::sync::Mutex<PathBuf>`
     Test: create pool with `max_concurrent_builds = 2`; acquire 2 slots concurrently; verify
     they are different directories; verify `src/script.rs` is gone after slot drop.

4. [x] Implement `Grunt::new()` startup sequence in `grunt.rs` (pull logic into `forge/` helpers):
       a. **Toolchain check**: run `rustc --version`, `cargo --version`; run
       `rustup target list --installed` and scan for `wasm32-wasip2`. On failure: return
       `GruntError::HostError` with message e.g. "wasm32-wasip2 target missing; run: rustup
       target add wasm32-wasip2".
       b. **Process lock**: `std::fs::OpenOptions` create `root_dir/grunt.lock`; acquire exclusive
       lock via `fs2::FileExt::lock_exclusive`. On failure: return descriptive error naming the
       file and suggesting another process holds it. Store handle in `Grunt` (released on Drop).
       c. **Compute revision**: call `forge::revision::compute(&config)`.
       d. **Startup marker**: read `root_dir/cache/startup-revision`. If missing or different:
       regenerate `workspace/template/` via a temp dir + atomic rename to avoid mixed state.
       Only after successful generation write new marker. Mark old revision dirs as stale in
       memory (never read from them).
       e. **Pool init**: create `FixedWorkspacePool` (scans existing slots, discards incomplete).
       f. **cargo fetch**: run `cargo fetch --manifest-path <template_dir>/Cargo.toml` as
       `tokio::process::Command`. Capture stderr; on failure return `GruntError::HostError`.
       g. **Warmup** (unless `skip_warmup`): call `self.prepare(...)` with a known-good script
       snippet including `#[grunt_guest::main]` and a trivial `Result` return.
       Test: `Grunt::new(config_with_skip_warmup_true)` succeeds in a temp dir. Second call on the
       same `root_dir` from a concurrent task returns error mentioning the lock. After changing
       `helpers_src`, a new `Grunt::new` writes a new startup-revision marker.

5. [x] Implement `Drop` for `Grunt<S>`:
   - Cancel all in-flight `prepare()` futures (kill subprocesses, return slots)
   - Join epoch ticker thread (added in Stage 6)
   - Release process lock (by dropping the file handle)
     Active `execute()` calls run to completion per spec — `Drop` does not interrupt them.
     Test: drop `Grunt` while a `prepare()` future is pending; verify no orphaned cargo process.

---

## Stage 4: Prepare Pipeline and Compile Diagnostics

Implement `prepare()` end to end from source validation through artifact persistence.

1. [x] Create `crates/grunt/src/forge/validate.rs`. Token-scan using `proc_macro2::TokenStream`
       (`proc-macro2` in `grunt` deps; it works outside proc-macro context):
   - Parse source string into `TokenStream`; walk tokens looking for:
     - `mod <ident> ;` (external module, no body) → reject
     - `#[path = ...]` attribute on `mod` items → reject
     - `include!`, `include_str!`, `include_bytes!`, `env!`, `option_env!` macro calls
       → reject
     - `unsafe` keyword → reject if `CompilePolicy::forbid_unsafe`
     - Any ident in `CompilePolicy::banned_macros` used as a macro → reject
   - On rejection: return `GruntError::CompileError` with a synthetic `CompileReport` where
     the span points at `file = "src/script.rs"` with best-effort line number.
   - On parse failure of the `TokenStream` itself: pass through to cargo (cargo gives better
     syntax errors than a failed tokenize).
     Test per rejected construct: each blocked pattern returns `CompileError`; a clean script
     returns `Ok(())`. Test `banned_macros: vec!["exit".into()]` and a path-call fixture
     (`std::process::exit!(...)`) to verify last-segment matching.

2. [x] Create `crates/grunt/src/forge/cache.rs` (artifact storage layer, basic read/write first):
   - redb table definitions (use `redb::TableDefinition`):
     - `ARTIFACTS`: key `[u8; 32]` → value `Vec<u8>` (component bytes)
     - `WARNINGS_JSON`: key `[u8; 32]` → value `String` (`Vec<Diagnostic>` as JSON)
     - `REVISION_BY_KEY`: key `[u8; 32]` → value `[u8; 32]` (for stale-revision GC)
     - `ACCESS_LOG`: key `[u8; 32]` → value `u64` (unix timestamp, used in Stage 7)
   - Cache key computation:
     `SHA-256(script_source_bytes || template_revision_bytes)` → `[u8; 32]`
   - `pub fn lookup(key: [u8; 32]) -> Option<(Vec<u8>, Vec<Diagnostic>)>`
   - `pub fn store(key, revision, component_bytes, warnings)`:
     write to `<hash-prefix>/<hash>.tmp`, fsync, rename to final artifact, then commit redb
     metadata. Startup sweep deletes orphaned artifacts or `.tmp` files left by crashes.
   - Startup: scan `artifacts/` for `.tmp` files and delete them
     Test: `store` then `lookup` returns identical bytes. Corrupt `.tmp` left from prior run is
     cleaned on startup.

3. [x] Create `crates/grunt/src/forge/diag.rs`. Parse `--message-format=json` line stream:
   - Use `cargo_metadata::Message::parse_stream` to avoid maintaining fragile local rustc JSON
     structs.
   - Map each `compiler-message` with `level != "note"` (or include notes attached to errors)
     to a `Diagnostic`. Populate `DiagnosticSpan` fields from the rustc span array.
     Set `is_primary` from `span.is_primary`. Populate `CodeFrame` by slicing `rendered`.
   - Capture raw stderr/stdout separately.
   - Extract `ToolchainInfo` from the `rustc --version` call already done at startup.
   - On `build-finished` with `success: false`: assemble `CompileReport` and return it.
     Test: hardcode a rustc JSON error message as a string literal; parse it; assert
     `diagnostic.code == Some("E0308")`, `spans[0].file == "src/script.rs"`,
     `spans[0].line_start` is non-zero.

4. [x] Create `crates/grunt/src/forge/compile.rs`. Async cargo build:
   - Build command: `cargo build --target wasm32-wasip2 --frozen --message-format=json`
     with cwd set to the slot directory, via `tokio::process::Command`.
   - Read stdout line-by-line with `BufReader` + `lines()` stream; feed to `diag.rs` parser.
   - On cancellation (future dropped): call `child.kill().await`; slot is returned by caller.
   - On failure: return `GruntError::CompileError(compile_report)`.
   - On success: locate `.wasm` artifact at
     `<slot>/target/wasm32-wasip2/debug/grunt_script.wasm` (name matches `Cargo.toml`
     `[package] name`). Read bytes.
   - Validate component world shape: use wasmtime `Component::from_binary` + inspect exports
     for `execute` and imports for `grunt:runtime/host.call`.
     On mismatch: `GruntError::HostError`.
   - Enforce `CompilePolicy::max_artifact_bytes`; on excess: `GruntError::HostError`.
     Test: write a trivial script to a temp workspace and run compile; assert `.wasm` bytes are
     returned. Test cancellation via a synchronization hook after child spawn (no fixed sleeps);
     assert no `.tmp` artifact persists.

5. [x] Wire `Grunt::prepare()` in `grunt.rs`:
   - Token-scan validate → return early on rejection
   - Compute cache key (script source + template revision)
   - Cache lookup → on hit: return `CompiledScript` with replayed `warnings`
   - Acquire workspace slot
   - Write source to `<slot>/src/script.rs`
   - Compile (async, cancellable)
   - On compile success: validate world, enforce size, store atomically, release slot
   - Return `CompiledScript { id: ScriptId(cache_key), component_hash, warnings }`
     On slot release: always scrub `src/script.rs` even on error paths (use `defer!` or RAII).
     Test: prepare the same script twice; assert second call returns without spawning cargo
     (add a `tracing` counter or a flag in test mode). Test compile error propagates correctly.

6. [x] Add golden tests for diagnostic normalization (`crates/grunt/tests/diagnostics/`):
   - Write a `.rs` snippet triggering `E0308` (type mismatch); call `prepare()` on it;
     capture the `CompileReport::to_json()` output.
   - Store expected JSON as a fixture file and compare with `assert_eq!` (or use `insta` for
     snapshot testing: `insta::assert_json_snapshot!(report)`).
   - Add at least: type error, missing field, unknown macro, and a warning-only compile.

---

## Stage 5: Host-Guest Link Layer and Macro Surface

Implement the typed host-call bridge and macro ergonomics around the internal WIT world.
This is the most architecturally complex stage — take it task by task.

1. [x] Write `crates/grunt/wit/grunt-runtime.wit` verbatim from spec §ABI:

   ```wit
   package grunt:runtime;

   interface host {
     call: func(name: string, payload: list<u8>) -> result<list<u8>, list<u8>>;
   }

   world script {
     import host;
     export execute: func(payload: list<u8>) -> result<list<u8>, list<u8>>;
   }
   ```

   This is the single ground truth. Both host bindings (wasmtime `bindgen!`) and guest bindings
   (`wit-bindgen`) derive from it. Copy this file into the generated template workspace at
   `<template>/wit/grunt-runtime.wit` as part of `forge::template::generate_template`.

2. [x] Expand `HostRegistry<S>` in `host.rs`:
   - Internal storage: `HashMap<String, Arc<dyn HostHandler<S>>>` where `HostHandler<S>` is
     a private trait with one method returning a boxed future
     (`fn call(...) -> Pin<Box<dyn Future<Output = ...> + Send + '_>>`) so the trait is
     object-safe.
   - The `dispatch(name, payload, state)` method looks up by name; on unknown name: returns
     encoded guest error bytes (for example `"unknown host function"`), with a defensive
     fallback if encoding itself fails.
   - Implement `register_host_fn!` macro (the real version):

     ```rust
     grunt::register_host_fn!(registry, "fetch_user",
         |state: &mut S, id: u64| async move { state.db.fetch_user(id).await }
     );
     ```

     Expands to: register a handler that `codex::decode`s the payload into `(id,)`,
     calls the closure, `codex::encode`s the `Result<Ret, Err>` return.
     Support both sync closures (wrap with `async move { closure(...) }`) and async.
     Test: register two handlers, dispatch each by name with known payloads, verify
     roundtrip encoding produces the expected result bytes.

3. [x] Implement `declare_host_fns!` in `grunt-guest-macros/src/declare_fns.rs`:
   - Input: one or more `fn name(arg: Type, ...) -> Result<Ret, Err>;` items (parsed with `syn`)
   - Output per fn: a free function that:
     1. Encodes args as a tuple via `codex::encode((arg1, arg2, ...))`
     2. Calls WIT import `host::call(name_str, payload_bytes)`
     3. Decodes `ok` bytes → `Ok(Ret)`, `err` bytes → `Err(Err)` via `codex::decode`
   - `&T` in declaration: per spec note, expand to owned `T` for wire encode
     (caller passes `&user`, macro sends owned `user` bytes)
     Re-export `declare_host_fns!` from `grunt-guest/src/lib.rs`.
     Test: invoke the macro on `fn get_item(id: u32) -> Result<String, String>;`; verify the
     generated function compiles in a test binary.

4. [x] Implement `#[grunt_guest::main]` in `grunt-guest-macros/src/main_macro.rs`:
   - Recognize all three signatures from spec §grunt-guest:
     - `fn execute(req: Req) -> Result<Res, Err>` → standard
     - `fn execute() -> Result<Res, Err>` → no input (decode `()`)
     - `fn execute(req: Req)` → fire-and-forget (always return `Ok(())` wire result)
   - Generate: the WIT component export
     `execute(payload: list<u8>) -> result<list<u8>, list<u8>>` that decodes request via
     `codex::decode`, calls user fn, encodes result via `codex::encode`.
   - Emit the required `wit_bindgen` plumbing only; do not add redundant ABI annotations that
     conflict with generated bindings.
     Test: apply the attribute to a trivial function; verify it compiles against a mock
     `codex` module. Add a compile-fail test (use `trybuild`) for wrong return type.

5. [x] Add `trybuild` compile-fail tests (`crates/grunt-guest-macros/tests/`):
   - `wrong_return_type.rs` → compile error with clear message
   - `unknown_arg_count.rs` → compile error
     Add integration roundtrip test: write a guest binary using `#[grunt_guest::main]` on
     `fn execute(req: u32) -> Result<u32, String> { Ok(req * 2) }`, compile it via
     `Grunt::prepare()`, execute with `req = 21`, assert `Ok(42)`.

---

## Stage 6: Vault Execution Runtime and Resource Controls

Implement `execute()` runtime flow using Wasmtime component APIs and strict per-call limits.

1. [x] Create `crates/grunt/src/vault/engine.rs`. Initialize `wasmtime::Engine`:
   - `wasmtime::Config`: `async_support(true)`, `component_model(true)`,
     `epoch_interruption(true)`. Enable cranelift (default for non-wasm targets).
   - Enable native compilation cache: call `config.cache_config_load_default()` or write a
     cache config pointing to `root_dir/cache/wasmtime/`.
   - Background epoch ticker: `std::thread::spawn` a loop that calls
     `engine.increment_epoch()` then `thread::sleep(epoch_interval)`. Stop via an
     `Arc<AtomicBool>` flag. Store `JoinHandle` in `Grunt`.
   - `Grunt::drop`: set stop flag, `join()` the ticker thread.
     Test: create engine and verify epoch increments via an internal counter or timeout-behavior
     probe (avoid brittle wall-clock assertions). Verify thread is joined on drop.

2. [x] Create `crates/grunt/src/vault/store.rs`. Per-call Store setup:
   - `struct GruntResourceLimiter { max_memory_bytes: usize, max_table_elements: u32 }`
     implementing `wasmtime::ResourceLimiter`: `memory_growing` → allow if new size ≤ cap;
     `table_growing` → allow if new size ≤ `max_table_elements` (use 10_000 as default);
     other limits: `instances(8)`, `memories(1)`.
   - Wire `WasiPolicy` fields to `wasmtime_wasi::WasiCtxBuilder`:
     - `deny_all()`: empty builder, no preopens, no env, no stdio inherit
     - `with_readonly_preopen(path)`: `builder.preopened_dir(path, "/", DirPerms::READ, ...)`
     - `with_env(k, v)`: `builder.env(k, v)`
     - `with_clocks()`: `builder.monotonic_clock(...)` etc.
     - `with_random()`: `builder.secure_random()`
   - Capture stdout/stderr: use `wasmtime_wasi::pipe::MemoryOutputPipe` wrapped in a capped
     writer (`64 * 1024` bytes). Beyond 64 KiB: silently truncated per spec.
   - Set epoch deadline: `store.set_epoch_deadline(epochs_for_timeout)` where
     `epochs_for_timeout = ceil(execution_timeout / epoch_interval)`.
   - Enable `store.epoch_deadline_trap()` (epoch expiry → trap, not async yield).
     Test: create Store with deny-all; try to write stdout → it goes to the capture buffer;
     try `Instant::now()` from a wasm guest without `with_clocks()` → deterministic failure.

3. [x] Create `crates/grunt/src/vault/execute.rs`. Implement `PreparedScript::execute()`:
   - Build a `wasmtime::component::Linker<S>` once at `Grunt::new` time:
     - `wasmtime_wasi::add_to_linker_async(&mut linker)`
     - Wire `grunt:runtime/host.call` via `linker.instance(...)?.func_wrap_async("call", ...)`;
       inside: extract `&mut S` from caller data, look up handler in registry, dispatch.
   - Per `execute()` call:
     1. Load `Component` from vault cache (Arc-ref so eviction doesn't disrupt running call)
     2. Create `Store` (from `store.rs`)
     3. Instantiate: `linker.instantiate_async(&mut store, &component).await`
     4. Encode `Req` → bytes via `codex::encode`
     5. Call export `execute(payload)` via generated bindings
     6. Classify result:
        - `Ok(ok_bytes)` → `codex::decode::<Res>` → `Ok(res)` or `GruntError::HostError`
        - `Ok(err_bytes)` from the WIT result variant → `GruntError::GuestError(err_bytes)`
        - `Err(wasmtime::Error)` where trap code is interrupt/epoch deadline
          → `GruntError::Timeout`
        - `Err(wasmtime::Error)` other → `GruntError::Trap { message, captured_stderr }`
     7. Collect captured stdout/stderr from `MemoryOutputPipe`
   - `execute_with_limits`: clamp `execution_timeout` and `max_memory_bytes` by instance limits.
     Test: end-to-end — compile `fn execute(x: u32) -> Result<u32, String> { Ok(x + 1) }`;
     execute with `req = 41`; assert `Ok(42)`.

4. [x] Add sandbox tests (`crates/grunt/tests/sandbox.rs`):
   - **Timeout**: script `#[grunt_guest::main] fn execute() -> Result<(), String> { loop {} }`
     → `GruntError::Timeout` within `execution_timeout + 2 * epoch_interval`.
   - **Memory cap**: script tries to allocate > `max_memory_bytes` → `GruntError::Trap`.
   - **Stdout truncation**: script writes 128 KiB to stdout → captured output is exactly
     65536 bytes.
   - **Stack overflow**: deeply recursive fn → `GruntError::Trap`.
   - **Guest error**: script returns `Err("deliberate")` → `GruntError::GuestError(bytes)`;
     call `as_guest_error::<String>()` → `Some(Ok("deliberate"))`.
   - **Panic abort**: `panic!("oops")` → `GruntError::Trap`; `captured_stderr` contains
     `"oops"`.

5. [x] Add async host-call fiber test: register an async host fn that yields once and returns
       `Ok(42u32)`; execute a script that calls it; verify result is `42` and Wasmtime fiber
       suspend/resume
       worked without blocking the tokio runtime (run with `tokio::test(flavor = "multi_thread")`).

---

## Stage 7: Cache Policy, GC, and Operations Signals

Complete cache behavior, maintenance, and observability.

1. [x] Expand artifact-cache policy with full LRU + TTL:
   - Expand `crates/grunt/src/forge/cache.rs` (on-disk artifact cache); keep
     `crates/grunt/src/vault/cache.rs` focused on in-memory component handles.
   - Add/use `ACCESS_LOG` redb table: key `[u8; 32]` → value `u64` (unix timestamp secs).
   - Update `ACCESS_LOG` on every `lookup` hit and `store`.
   - Eviction in `store`: before writing, sum artifact sizes; if sum + new_size >
     `cache_max_bytes`, sort entries by `ACCESS_LOG` ascending (oldest first) and evict until
     under budget.
   - TTL: in `lookup`, if `now - last_access > cache_ttl`, treat as miss, evict entry,
     return `None`.
   - Startup: scan `artifacts/` for files not in the redb index → delete; also delete `.tmp`
     files and stale metadata rows for missing artifacts.
     Test: fill cache past `cache_max_bytes` with 3 distinct scripts; verify the oldest is
     evicted. Verify eviction of artifact files does not break in-flight calls that already hold
     `Arc<Component>` handles in memory.

2. [x] Implement startup sweep + background GC for stale revisions:
   - At `Grunt::new`: scan `root_dir/workspace/pool/` for subdirs whose name != current
     revision hex; add to a stale-set.
   - Scan `root_dir/cache/` artifact index via `REVISION_BY_KEY`; stale entries are those whose
     revision != current revision.
   - Background GC task: `tokio::spawn` with `tokio::time::interval` every 60 s, deleting
     stale dirs and
     removing stale cache entries. Cancel on `Grunt::drop` via `tokio::task::AbortHandle`.
     Test: create Grunt with spec A; then create Grunt with spec B (different revision); run GC;
     verify spec A pool dirs are deleted.

3. [x] Verify Wasmtime native compilation cache is active end-to-end:
   - Execute the same script across two `Grunt` instances sharing `root_dir`; clear only
     in-memory component cache between runs.
   - Assert `root_dir/cache/wasmtime/` is populated after the first run and reused on the
     second run (avoid strict timing-ratio assertions in CI).
   - If the default cache config does not target `root_dir/cache/wasmtime/`, write a
     `wasmtime-cache.toml` there and load it via `Config::cache_config_load()`.

4. [x] Add `tracing` instrumentation throughout per spec §Observability table. Use
       `tracing::info_span!` and `tracing::info!(counter.increment = 1, ...)` style events.
       Key points:
   - `grunt.build.duration_ms` in `prepare()` — label `phase` as `"lookup"` or `"build"`,
     `result` as `"success"` or `"error"`.
   - `grunt.build.cache_hits_total` / `cache_misses_total` in cache lookup.
   - `grunt.execute.duration_ms` in `execute()` — label `result` with outcome variant name.
   - `grunt.execute.timeouts_total`, `traps_total` as counter events.
   - `grunt.cache.size_bytes`, `evictions_total` in eviction logic.
   - Script identity label: `script_id = ?script.id` (Debug is 8-char hex per spec).
     Test: use `tracing_subscriber::fmt().with_test_writer()` in tests to capture events; assert
     at least one `grunt.build.duration_ms` event fires after a `prepare()` call.

5. [x] Add concurrency stress tests (`crates/grunt/tests/concurrent.rs`):
   - 8 concurrent `prepare()` calls with distinct scripts → all succeed.
   - 4 concurrent `execute()` calls on the same `PreparedScript` → all return correct results.
   - Interleave prepare and execute under load: 4 threads alternating between new scripts and
     re-execution of cached ones.

---

## Stage 8: Demo CLI and Example Script Suite

Add a runnable `demo` application integrating Grunt end-to-end.

1. [x] Implement `demo/src/main.rs` with `clap` subcommands:
   - `run <script-file>` — reads the `.rs` file, calls `grunt.prepare()` then `execute()`,
     prints the outcome (`success`, `compile_error`, `guest_error`, `trap`, `timeout`,
     `host_error`) and relevant detail (JSON report for compile errors, message for others)
   - `cache reset` — delete `demo_data/` then call `Grunt::new` to recreate it
   - `cache info` — print artifact count and total size from the redb index
     Wire a simple `HostState = ()` (no host functions); script `Req = ()`, `Res = String`.

2. [x] Wire `GruntConfig` for the demo:
   - `root_dir: PathBuf::from("./demo_data")`
   - `max_concurrent_builds: 2`
   - `execution_timeout: Duration::from_secs(5)` (short for interactive demo)
   - `skip_warmup: false` (but add `--no-warmup` CLI flag to skip)
   - `wasi_policy: WasiPolicy::deny_all()`

3. [x] Add `demo/examples/` script fixtures (plain `.rs` files, not Rust examples):
   - `success.rs`: `#[grunt_guest::main]` entry that returns `Ok("hello from grunt".into())`.
   - `compile_error.rs`: deliberate `let x: String = 42;` type error
   - `guest_error.rs`: `#[grunt_guest::main]` entry that returns a `String` guest error.
   - `trap.rs`: `#[grunt_guest::main]` entry that panics with `"deliberate panic"`.
   - `timeout.rs`: `#[grunt_guest::main]` entry that runs `loop {}`.

4. [x] Verify `cache reset` releases the process lock before deleting `demo_data/`:
       `Grunt` must be dropped before the directory is removed. If `Grunt` is `Arc`-wrapped,
       ensure the strong count reaches 0 before deletion.

5. [x] Add smoke tests in `demo/tests/smoke.rs` using `std::process::Command`:
   - `cargo run --package demo -- run examples/success.rs` → exits 0, stdout contains
     `"success"`.
   - `cargo run --package demo -- run examples/compile_error.rs` → exits non-zero,
     stderr/stdout contains `"compile_error"` and `"E0308"`.
   - `cargo run --package demo -- run examples/trap.rs` → exits non-zero, output contains
     `"trap"`.
   - `cargo run --package demo -- cache reset` → exits 0, `demo_data/` exists afterward.

---

## Stage 9: End-to-End Validation and Documentation Finalization

Production-readiness: full worked example, fault injection, benchmarks, doc hygiene.

1. [x] Build the complete worked example from spec §Worked Example as an integration test
       (`crates/grunt/tests/db_example.rs`):
   - Define `User`, `DbError`, `UpdateUserRequest`, `UpdateUserResponse` inline.
   - Implement mock `DbHostImpl` with in-memory `Mutex<HashMap<u64, User>>`.
   - Register `fetch_user` and `save_user` via `register_host_fn!`.
   - Script: fetch user 1, set name to "Alice Smith", save, return `UpdateUserResponse`.
   - Assert: `result.updated_user.name == "Alice Smith"` and host fn call counts are correct.

2. [x] Add fault-injection tests (`crates/grunt/tests/fault_injection.rs`):
   - **Kill mid-build**: spawn `prepare()`, cancel after a deterministic "child spawned"
     synchronization point; assert no orphan cargo process and no partial `.tmp` in cache.
   - **Disk full simulation**: replace `store()` with a mock that returns
     `io::ErrorKind::StorageFull`; verify `prepare()` returns `GruntError::HostError` and
     slot is released.
   - **Stdout truncation**: script writes exactly 65537 bytes; captured output is 65536 bytes.
   - **Recursion stress**: 1000-level deep recursion; host process survives (guest traps).

3. [x] Add performance benchmarks (`benches/perf.rs` with `criterion`):
   - **Cold build**: fresh workspace, first `prepare()` — record ms.
   - **Warm build**: second `prepare()` with a different-but-similar script — should be
     measurably faster than cold (incremental artifacts in slot).
   - **Cache hit**: identical script second call — capture baseline and regression threshold.
   - **Instantiation**: time from `Component` load to `Store` ready (no execution).
   - **Execution**: end-to-end `execute()` for a no-op script; capture warm-path baseline.
     Run benchmarks with `cargo bench` (not in CI by default; gate behind `--features bench`
     or document as manual step).

4. [x] Reconcile `docs/spec.md` with implementation: where we deviated from advisory code samples,
       update the spec text to note the deviation and rationale. Ensure all public API items in
       `crates/grunt/src/lib.rs` have rustdoc comments matching the spec descriptions.
       Run `cargo doc --workspace --no-deps` and fix all broken doc links.

5. [x] Final hygiene pass:
   - `cargo xtask tidy` exits 0 (fmt + clippy clean)
   - `cargo xtask test` exits 0 (all tests pass)
   - `cargo clippy --workspace --all-targets -- -D warnings` exits 0
   - `cargo doc --workspace --no-deps` exits 0
   - No `TODO` or `not implemented` panics remain in non-stub code paths
