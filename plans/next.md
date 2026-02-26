# Grunt API Cleanup and Ergonomics

Grunt's public API is in good shape conceptually but carries several rough edges from evolving internal machinery
being exposed through the public surface. This plan works through those in order of risk: low-risk removals first,
safe structural improvements next, and more invasive ergonomic changes last.

---

## 1. Stage One: Seal internal registration API

The `HostRegistry` exposes two methods that are exclusively called by the `register_host_fn!` macro. Making them
public was a mistake — they have machine-generated argument shapes that no hand-written code should use.

**Rationale.** `register_typed_documented` takes `args: Vec<(String, String)>` (macro-stringified argument names
and type names) and `attrs: Vec<String>` (macro-stringified `#[meta]` tokens). These contracts exist only so the
macro can forward compile-time token strings at runtime. Exposing them invites misuse and commits the library to
keeping these opaque string formats stable. `register_typed` is only ever called from `register_typed_documented`
and auto-generates placeholder arg names; it has no legitimate public use either. Sealing both methods shrinks
the public surface and removes an entire class of accidental coupling without changing any observable behaviour.

1. [ ] In `crates/grunt/src/host.rs`, change `pub fn register_typed` to `pub(crate) fn register_typed`.
2. [ ] In `crates/grunt/src/host.rs`, change `pub fn register_typed_documented` to
       `pub(crate) fn register_typed_documented`.
3. [ ] Verify `crates/grunt/src/lib.rs` does not re-export either method (it doesn't — they're methods, not
       items — but confirm no doc tests reference them).
4. [ ] Run `cargo check --workspace` and `cargo test --workspace` to confirm nothing breaks.

---

## 2. Stage Two: Remove redundant `TemplateSpecBuilder` re-export

`TemplateSpecBuilder` is re-exported from `crates/grunt/src/lib.rs` alongside `TemplateSpec`. But it is only
ever obtained through `TemplateSpec::builder()` — no consumer names the type directly, and there is no reason
they should.

**Rationale.** Exporting a builder type at crate root when users always receive it through a factory method
creates a dual-path naming problem: the type is simultaneously `grunt::TemplateSpecBuilder` and "the thing
returned by `TemplateSpec::builder()`". This adds noise to the rustdoc index, can cause confusion in error
messages, and (in general) violates the single-export-path principle. The factory method stays; only the
top-level re-export is removed. Users who import the type by name will be broken, but since the only way to
*construct* one is through the factory, this change has zero practical impact on any sane usage pattern.

1. [ ] Remove `TemplateSpecBuilder` from the `pub use config::{...}` list in `crates/grunt/src/lib.rs`.
2. [ ] Change `pub struct TemplateSpecBuilder` in `crates/grunt/src/config.rs` to `pub(crate) struct
       TemplateSpecBuilder` — and update `TemplateSpec::builder()` return type accordingly.
3. [ ] Confirm `cargo doc` renders `TemplateSpec::builder()` with a return type that resolves without a
       direct import of the builder type.
4. [ ] Run `cargo check --workspace` and `cargo test --workspace`.

---

## 3. Stage Three: Remove `ScriptId::to_hex()` in favour of `Display`

`ScriptId` implements `Display` as a lowercase hex string. `to_hex()` returns exactly the same string. The
method is redundant.

**Rationale.** Having two ways to get the same string is a small API wart but it matters: it forces callers to
decide which API surface to use, makes docs harder to scan, and violates the "one obvious way" principle. The
`Display` impl is the canonical Rust idiom; `to_hex()` pre-dates it or was added without noticing the overlap.
The fix is a one-line deletion with a trivial migration: any `id.to_hex()` call becomes `id.to_string()` or
`format!("{id}")`. Because `ScriptId` is in the public API, check all call sites inside the crate and in the
demo before removing.

1. [ ] Search for all `to_hex()` call sites: `crates/grunt/src/runtime.rs`,
       `crates/grunt/src/forge/cache.rs`, `demo/src/main.rs`, tests.
2. [ ] Replace each `id.to_hex()` / `script_id.to_hex()` call with `format!("{id}")` or `.to_string()`.
3. [ ] Delete `pub fn to_hex(&self) -> String` from `ScriptId` in `crates/grunt/src/runtime.rs`.
4. [ ] Keep `pub fn as_bytes(&self) -> &[u8; 32]` — that has no `Display` equivalent.
5. [ ] Run `cargo check --workspace` and `cargo test --workspace`.

---

## 4. Stage Four: Replace `cache_stats()` tuple with a `CacheStats` struct

`Grunt::cache_stats()` returns `Result<(u64, u64), Error>`. The tuple has no self-documenting field names; the
caller has to remember that the first element is artifact count and the second is total bytes.

**Rationale.** Unnamed tuples in public APIs are a documentation failure. The caller in the demo writes
`let (count, bytes) = grunt.cache_stats()?` which works but relies on the reader knowing the ordering. A small
struct fixes this for free and does not change the data model. As a bonus, `CacheStats` can absorb
`CacheEntryStat` logic: the two cache methods together give a full picture, and having both count/bytes as a
tuple alongside a separate `cache_entry_stats()` is inconsistent. This stage adds the struct; a future stage
can consider merging the two methods.

1. [ ] Add `pub struct CacheStats { pub artifacts: u64, pub total_bytes: u64 }` to
       `crates/grunt/src/runtime.rs` (near `CacheEntryStat`).
2. [ ] Re-export `CacheStats` from `crates/grunt/src/lib.rs`.
3. [ ] Change `Grunt::cache_stats()` return type from `Result<(u64, u64), Error>` to
       `Result<CacheStats, Error>`.
4. [ ] Update the implementation in `runtime.rs` to construct `CacheStats { artifacts, total_bytes }`.
5. [ ] Update all call sites: `demo/src/main.rs` (`stats_cmd`, `cache_info`).
6. [ ] Run `cargo check --workspace` and `cargo test --workspace`.

---

## 5. Stage Five: Add `WorkspaceMode` documentation explaining trade-offs

`WorkspaceMode` has two variants with one-line doc comments that describe *what* they are but not *when to
use them*. This is pure documentation debt that costs users time and understanding.

**Rationale.** `FixedPool` and `SharedSource` have meaningfully different performance and correctness profiles.
`FixedPool` parallelises builds by maintaining N isolated workspace copies (higher disk usage, true concurrency).
`SharedSource` uses a single workspace protected by a file lock (minimal disk, sequential builds). A user
choosing between them needs this information. The current docs force them to either read implementation code or
guess. Good doc comments on a configuration enum are cheap to write and pay dividends every time a user reads
the API.

1. [ ] Expand the `WorkspaceMode` enum doc in `crates/grunt/src/config.rs` with a module-level explanation
       of when each variant is appropriate, including: disk usage trade-offs, concurrency behaviour, and the
       relationship with `max_concurrent_builds`.
2. [ ] Expand each variant's doc comment with a one-liner on its concurrency model.
3. [ ] Run `cargo doc --package grunt --no-deps --open` and visually verify the rendered output.

---

## 6. Stage Six: Collapse `CompiledScript::bind` into typed `prepare`

The current usage pattern is a three-step chain:

```rust
let compiled = grunt.prepare(source).await?;           // CompiledScript<S>
let prepared = compiled.bind::<DemoRequest, DemoResponse>();  // PreparedScript<S, Req, Res>
prepared.execute(req, state).await?
```

`bind` does nothing except attach phantom type parameters. The intermediate `CompiledScript<S>` type exists
only to bridge the untyped compilation result and the typed execution handle.

**Rationale.** The bind step adds a type that users must name and a call they must remember, with no benefit
unless they need to hold an untyped compile result and late-bind types — a use case not demonstrated anywhere
in the codebase. The ergonomic improvement is to add a generic `prepare` (or a `prepare_typed`) that returns
a `PreparedScript` directly. The old `prepare` can be kept internally or deprecated: whichever is cleaner.
The `CompiledScript` type can be kept for the `warnings` and `id` fields it exposes, but `bind` should either
be removed or made an internal implementation detail. The proposed shape:

```rust
// New preferred API:
let prepared = grunt.prepare::<DemoRequest, DemoResponse>(source).await?;
prepared.execute(req, state).await?
```

Internal code can still use `CompiledScript` to pass the component hash and warnings before binding.

1. [ ] Add `pub async fn prepare<Req, Res>(&self, source: impl Into<String>) -> Result<PreparedScript<S,
       Req, Res>, Error>` to `Grunt<S>` in `runtime.rs`. Internally call the existing untyped prepare and
       then bind.
2. [ ] Rename the existing untyped `prepare` to `prepare_untyped` (or `compile`) and make it
       `pub(crate)` to keep the GC and warmup logic working.
3. [ ] Update `Grunt::check` (which calls `self.prepare`) to use the internal path.
4. [ ] Update the demo (`demo/src/main.rs`) to use the new typed `prepare`.
5. [ ] Update all integration tests and example scripts that call `prepare` + `bind`.
6. [ ] Remove `CompiledScript::bind` from the public API (or keep `CompiledScript` as `pub` but
       remove `bind` and make `CompiledScript` pub-for-inspection only).
7. [ ] Run `cargo check --workspace` and `cargo test --workspace`.

---

## 7. Stage Seven: `Config` builder

`Config<S>` has 17 public fields and is constructed with a `Config::new()` partial constructor followed by
naked field mutation, while `TemplateSpec` uses a builder. This inconsistency is jarring.

**Rationale.** Struct-literal or field-mutation construction of large config types is ergonomically fine in
a single codebase but becomes a maintenance problem in a library: adding a new required field is a breaking
change, and there is no validation hook. A builder gives the library freedom to validate field combinations
(e.g. `max_concurrent_builds` must be at least 1 when `workspace_mode == FixedPool`), provide better
documentation at the point of construction, and keep the `Config` struct fields private (removing the
accidental exposure of internals like `epoch_interval` and `gc_interval` that most users should never touch).

1. [ ] Add `pub struct ConfigBuilder<S>` to `crates/grunt/src/config.rs` with the same fields as `Config<S>`
       but as `Option<T>` where defaults exist.
2. [ ] Add `Config::builder(root_dir, template, host) -> ConfigBuilder<S>` constructor mirroring the current
       `Config::new` required parameters.
3. [ ] Add `with_*` builder methods for all optional fields: `with_execution_timeout`,
       `with_max_memory_bytes`, `with_wasi_policy`, `with_workspace_mode`, `with_max_concurrent_builds`,
       `with_cache_ttl`, `with_cache_max_bytes`, `with_skip_warmup`, etc.
4. [ ] Add `ConfigBuilder::build(self) -> Config<S>` applying defaults for unset fields.
5. [ ] Consider making `Config<S>` fields `pub(crate)` once the builder is in place, exposing only getters
       for fields callers might need to inspect.
6. [ ] Update the demo to use `Config::builder(...)...build()`.
7. [ ] Keep `Config::new()` as a convenience alias for `Config::builder(...).build()` with a deprecation
       note or simply remove it.
8. [ ] Run `cargo check --workspace` and `cargo test --workspace`.

---

## Future Directions (not scheduled, for later planning)

These items emerged from the review but are architectural in scope and warrant separate planning.

- **Multi-endpoint scripts.** Currently one fixed `execute` signature per runtime. A named-endpoint model
  (`run`, `validate`, `transform` etc.) would make scripts more expressive and reusable across different
  call patterns within the same host.

- **Streaming/incremental output.** The `execute` model is strictly one request, one response. A streaming
  variant returning `impl Stream<Item = Chunk>` would suit long-running scripts in interactive LLM loops.

- **Typed guest error macro.** The system supports typed errors via `Error::as_guest_error::<E>()` but the
  demo always uses `String`. A `#[grunt_guest::error]` derive or attribute macro that implements the
  serialization contract would complete the typed error story end-to-end.

- **Structured observability.** Cache hit rate, execution latency distribution, build queue depth, and
  GC runs are all observable via tracing spans, but there are no documented span names or metric conventions.
  A structured telemetry layer (or at minimum a documented tracing event naming scheme) would help operators.

- **`PreparedScript` execution pooling.** At high concurrency a single `PreparedScript` re-acquires locks
  per call. A pool of pre-warmed execution contexts per script could meaningfully improve throughput under
  load.

- **Sandboxed stdout as a structured channel.** Guest stdout is currently discarded (or ends up in trap
  `captured_stderr`). A structured side-channel from guest to host — without breaking the WASM boundary
  — would make scripts more observable and debuggable.
