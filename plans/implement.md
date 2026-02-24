# Grunt Implementation Plan

This checklist turns `docs/spec.md` into staged implementation work. Code samples in the spec are
advisory; we may deviate in small, local ways where needed for correctness, toolchain constraints,
or API clarity, while preserving the specified behavior and guarantees.

1. Stage One: Workspace Layout and Tooling Baseline

Lay out the repository according to the `rust-tend` structure and ensure a green baseline before
feature work.

1. [ ] Create workspace scaffolding in `Cargo.toml` with `resolver = "2"`,
       `[workspace.package].edition = "2024"`, shared package metadata, and `members` covering
       `crates/*` plus `demo` and `xtask`.
2. [ ] Add `clippy.toml`, `rustfmt-nightly.toml`, and root workspace lint policy
       (`[workspace.lints.rust]` and `[workspace.lints.clippy]`) per `rust-tend` defaults.
3. [ ] Scaffold crate directories and manifests for `crates/grunt`, `crates/grunt-guest`,
       and `crates/grunt-guest-macros`; set `edition.workspace = true` and
       `[lints] workspace = true`.
4. [ ] Scaffold `xtask/` with `clap`-based commands for `tidy` and `test` that wrap the repo's
       standard formatting, lint, and test commands.
5. [ ] Add minimal compileable crate skeletons and smoke tests so `cargo check --workspace` and
       `cargo test --workspace` pass before proceeding.
6. [ ] Scaffold `demo/` as a workspace binary crate with `edition.workspace = true` and
       `[lints] workspace = true`, with a minimal compileable CLI stub.

2. Stage Two: API Skeleton and Shared Core Types

Define the public API surface first, with compileable stubs and clear module boundaries.

1. [ ] Implement `grunt` API skeleton for `GruntConfig`, `TemplateSpec`, `CompilePolicy`,
       `WasiPolicy`, `ExecuteLimits`, `CompiledScript`, `PreparedScript`, and `ScriptId`.
2. [ ] Add error and diagnostics domain types (`GruntError`, `CompileReport`, diagnostics structs)
       with versioned JSON serialization support for `CompileReport::to_json()`.
3. [ ] Introduce a dedicated `codex` module as the sole wire codec boundary and route host/guest
       encode-decode call sites through it.
4. [ ] Define `HostApi<S>` and `HostRegistry<S>` interfaces with a no-op `HostApi` impl for `()`;
       keep behavior stubbed but type-correct.
5. [ ] Add crate-level docs and API tests to validate type signatures and basic construction paths.

3. Stage Three: Forge Startup and Template Management

Implement startup lifecycle, template revisioning, and workspace pool management.

1. [ ] Add `Grunt::new` startup flow: toolchain checks, process lock acquisition, revision
       computation, template regeneration, startup marker handling, and stale-revision exclusion.
2. [ ] Implement template workspace generation under `root_dir/workspace/template/` including
       generated files (`Cargo.toml`, `Cargo.lock`, `src/lib.rs`, `src/prelude.rs`, internal WIT).
3. [ ] Implement fixed workspace pool creation and slot initialization at
       `root_dir/workspace/pool/<revision>/<slot>/` with completion markers and crash recovery.
4. [ ] Run startup `cargo fetch` and optional warmup build (`skip_warmup` support).
5. [ ] Add integration tests for revision changes, stale slot cleanup, and lock-file exclusivity.

4. Stage Four: Prepare Pipeline and Compile Diagnostics

Implement `prepare()` end to end from source validation through artifact persistence.

1. [ ] Implement token-scan validation for blocked constructs/macros and compile policy checks
       (`forbid_unsafe`, banned macros, external module restrictions).
2. [ ] Implement cache keying with script hash + template revision and cache lookup short-circuit.
3. [ ] Implement async Cargo invocation (`--target wasm32-wasip2 --frozen --message-format=json`)
       with cancellation-safe subprocess handling.
4. [ ] Parse compiler JSON messages into normalized diagnostics and return
       `GruntError::CompileError(CompileReport)` on build failure.
5. [ ] On success, validate component world shape, enforce `max_artifact_bytes`, and atomically
       persist artifact bytes plus warnings metadata.
6. [ ] Add tests for compile failure normalization, warning replay, cancellation cleanup, and
       artifact size rejection.

5. Stage Five: Host-Guest Link Layer and Macro Surface

Implement the typed host-call bridge and macro ergonomics around the internal WIT world.

1. [ ] Implement internal WIT bindings and dispatch path for `host.call(name, payload)` plus
       `execute(payload)` exports.
2. [ ] Implement `grunt::register_host_fn!` registration macro and typed dispatch plumbing in
       `HostRegistry<S>` for sync and async handlers.
3. [ ] Implement `grunt-guest` `declare_host_fns!` macro to generate typed guest stubs that use
       the internal host call import with codex encode-decode.
4. [ ] Implement `grunt-guest-macros` `#[grunt_guest::main]` to generate entry glue for supported
       signatures and result encoding.
5. [ ] Add compile-fail and integration tests for macro diagnostics, type mismatch behavior, and
       round-trip host call correctness.

6. Stage Six: Vault Execution Runtime and Resource Controls

Implement `execute()` runtime flow using Wasmtime component APIs and strict per-call limits.

1. [ ] Initialize and share a single `wasmtime::Engine` per `Grunt` with epoch interruption and
       managed ticker lifecycle joined on `Drop`.
2. [ ] Implement component loading and per-call `Store` creation with host state injection and
       resource limiting (`max_memory_bytes`, bounded tables/instances/memories).
3. [ ] Implement typed request/response execution path for `PreparedScript::execute` and
       `execute_with_limits`, including bounded overrides.
4. [ ] Implement trap, timeout, guest-error, and host-error classification, including captured
       stdout/stderr truncation behavior.
5. [ ] Add integration tests for timeout, memory limits, trap handling, guest error decoding,
       and host-call async yield-resume behavior.

7. Stage Seven: Cache Policy, GC, and Operations Signals

Complete runtime cache behavior, maintenance policies, and observability.

1. [ ] Implement artifact index and storage policy (`root_dir/cache/index.redb`, artifacts tree,
       atomic writes, startup `.tmp` cleanup).
2. [ ] Implement cache maintenance: LRU eviction by `cache_max_bytes`, optional TTL expiration,
       and non-disruptive eviction with in-flight component references.
3. [ ] Enable and verify Wasmtime native compilation cache at `root_dir/cache/wasmtime/`.
4. [ ] Implement startup sweep + background GC for stale revisions and stale artifact entries.
5. [ ] Add `tracing` spans/metrics fields aligned with the spec's observability table.
6. [ ] Add tests for eviction behavior, stale revision exclusion, and GC correctness.

8. Stage Eight: Demo CLI and Example Script Suite

Add a runnable `demo` application that integrates Grunt and ships script fixtures for happy paths
and failure modes.

1. [ ] Implement `demo` CLI subcommands for script execution and cache management, including a
       command that runs a specified script path via Grunt.
2. [ ] Wire `demo` to initialize Grunt config, compile selected scripts, bind request/response
       types, and print outcome classification for success vs compile/runtime failures.
3. [ ] Add `demo/examples/` script fixtures covering at least: successful execution,
       compile error, guest error, trap/abort path, and timeout or memory-limit failure.
4. [ ] Add cache lifecycle commands to reset and recreate demo cache directories, and verify they
       work with predictable directory layout and lock handling.
5. [ ] Add smoke tests for `demo` that execute example scripts and assert expected behavior for
       both success and error scenarios plus cache reset/recreate workflows.

9. Stage Nine: End-to-End Validation and Documentation Finalization

Finish with production-readiness validation and documentation aligned to actual behavior.

1. [ ] Build end-to-end integration scenarios matching the worked example (host API registration,
       compile, bind, execute, and typed guest error handling).
2. [ ] Add concurrency and fault-injection tests (parallel prepare/execute, kill mid-build,
       stdout truncation, recursion/stack stress).
3. [ ] Add performance harness cases for cold build, warm build, cache hit latency,
       instantiation latency, and execution latency.
4. [ ] Reconcile docs with implementation details where we intentionally deviated from advisory
       samples; update `docs/spec.md` and crate docs to match shipped APIs.
5. [ ] Run final repo hygiene via `xtask tidy` and `xtask test`, then resolve remaining warnings
       and formatting issues before handoff.
