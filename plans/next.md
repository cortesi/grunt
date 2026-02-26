# Grunt API Cleanup and Ergonomics (Validated)

This document is a validated execution plan. Each stage was re-checked against the current
repository before inclusion. Invalid recommendations from earlier drafts were removed or replaced
with technically safe equivalents.

---

## 1. Stage One: Limit exposure of macro-plumbing registration APIs

`HostRegistry::register_typed` and `HostRegistry::register_typed_documented` are used by the
exported `register_host_fn!` macro. Because macro expansion happens in downstream crates, these
methods cannot simply be changed to `pub(crate)` without breaking consumers.

The safe cleanup is to keep visibility required for macro expansion while reducing accidental
manual use through docs and discoverability.

1. [x] In `crates/grunt/src/host.rs`, add `#[doc(hidden)]` to
       `register_typed` and `register_typed_documented`.
2. [x] Add explicit rustdoc text on both methods marking them as macro plumbing and directing users
       to `register_host_fn!`.
3. [x] Keep method signatures unchanged in this stage to avoid downstream breakage.
4. [x] Validate macro callers still compile in `demo/src/main.rs` and integration tests.
5. [x] Run `cargo check --workspace` and `cargo test --workspace`.

---

## 2. Stage Two: Remove redundant `TemplateSpecBuilder` root re-export

The crate root currently re-exports `TemplateSpecBuilder`, but normal usage is
`TemplateSpec::builder()`. Removing the root re-export keeps the builder discoverable through
`TemplateSpec` while reducing top-level API noise.

Important validation constraint: do not change `TemplateSpecBuilder` to `pub(crate)` while
`TemplateSpec::builder()` is public, because that creates a private-interface warning path.

1. [x] Remove `TemplateSpecBuilder` from `pub use config::{...}` in `crates/grunt/src/lib.rs`.
2. [x] Keep `TemplateSpecBuilder` public in `crates/grunt/src/config.rs` for now.
3. [x] Ensure all existing builder call chains compile without importing the builder type directly.
4. [x] Run `cargo check --workspace` and `cargo test --workspace`.

---

## 3. Stage Three: Remove `ScriptId::to_hex()` in favor of `Display`

`ScriptId` already implements `Display` as lowercase hex. `to_hex()` duplicates that behavior.

1. [x] Replace internal call sites of `ScriptId::to_hex()` with `to_string()` or `format!("{id}")`.
2. [x] Update `Display`/`Debug` impl internals in `crates/grunt/src/runtime.rs` to avoid
       `to_hex()`.
3. [x] Delete `pub fn to_hex(&self) -> String` from `ScriptId`.
4. [x] Keep `as_bytes()` unchanged.
5. [x] Run `cargo check --workspace` and `cargo test --workspace`.

---

## 4. Stage Four: Replace `cache_stats()` tuple with `CacheStats`

`Result<(u64, u64), Error>` is ambiguous in public APIs. A named struct is clearer and easier to
extend.

1. [x] Add `pub struct CacheStats { pub artifacts: u64, pub total_bytes: u64 }` in
       `crates/grunt/src/runtime.rs` near cache metadata types.
2. [x] Re-export `CacheStats` in `crates/grunt/src/lib.rs`.
3. [x] Change `Grunt::cache_stats()` to return `Result<CacheStats, Error>`.
4. [x] Update call sites in `demo/src/main.rs`.
5. [x] Run `cargo check --workspace` and `cargo test --workspace`.

---

## 5. Stage Five: Expand `WorkspaceMode` docs with operational trade-offs

Current docs define what each variant is, but not how to choose between them.

1. [x] Expand enum-level docs for `WorkspaceMode` in `crates/grunt/src/config.rs` with selection
       guidance.
2. [x] Expand variant docs for `SharedSource` and `FixedPool` with concurrency and disk trade-offs.
3. [x] Explicitly document interaction with `max_concurrent_builds`.
4. [x] Run `cargo doc --package grunt --no-deps` and inspect generated docs.

---

## 6. Stage Six: Add `ConfigBuilder` as an additive API

`Config<S>` is large and currently configured through direct field mutation. Builder support can be
added without immediate breaking changes.

1. [x] Add `pub struct ConfigBuilder<S>` in `crates/grunt/src/config.rs`.
2. [x] Add `Config::builder(root_dir, template, host) -> ConfigBuilder<S>`.
3. [x] Add builder methods for optional config fields used in public construction paths.
4. [x] Add `ConfigBuilder::build(self) -> Config<S>` applying defaults.
5. [x] Keep `Config::new` and existing public fields during this stage.
6. [x] Migrate `demo/src/main.rs` to builder-style construction as a proving path.
7. [x] Run `cargo check --workspace` and `cargo test --workspace`.

---

## 7. Stage Seven: Optional tightening after builder adoption

Only perform this stage after Stage Six lands and downstream ergonomics are validated.

1. [x] Evaluate whether selected `Config<S>` fields should become private with getters.
       Decision: keep fields public in this batch; builder is additive and avoids a broad breaking
       migration for existing field-mutation call sites.
2. [x] Decide whether to deprecate `Config::new` or keep it as convenience.
       Decision: keep `Config::new` as a convenience alias to `Config::builder(...).build()`.
3. [x] If privacy changes are made, update demo/tests and migration notes.
       Not applicable in this batch because no field-privacy changes were made.
4. [x] Run `cargo check --workspace` and `cargo test --workspace`.

---

## Future Directions (Validated, Unscheduled)

These are plausible architectural directions, but intentionally out of scope for the staged plan.

1. [ ] Multi-endpoint scripts.
       Define a multi-export script contract so one script can expose multiple host-invokable
       operations under one compilation unit.
2. [ ] Streaming or incremental response model.
       Evaluate WIT/runtime changes for long-running scripts that need chunked progress and partial
       results.
3. [ ] Typed guest error derive support.
       Add derive/attribute tooling to reduce boilerplate around typed guest error payloads.
4. [ ] Structured observability contract.
       Document stable tracing event names and metric semantics for builds, cache, execution,
       and GC.
5. [ ] `PreparedScript` execution context pooling.
       Investigate reusable instantiation/store strategies for high-concurrency workloads.
6. [ ] Structured guest output side-channel.
       Define a supported path for script diagnostics/events without overloading stderr.
