# Grunt: High-Fidelity Rust Scripting Engine

**Status:** Draft

Grunt is a Rust library for managing the lifecycle of LLM-generated Rust “scripts”: compile them quickly to WebAssembly, return structured compiler feedback suitable for automated self-correction, and execute the result inside a resource-limited sandbox.

## Goals

1. **Fast iteration loop** for LLM code: minimize cold-start and rebuild time.
2. **Actionable diagnostics**: structured, line/column-precise errors (and warnings) with enough context to drive self-repair.
3. **Safe, bounded execution**: deterministic-ish sandboxing, strict resource limits, and hard timeouts.
4. **High-fidelity host↔guest interface** for Rust-to-Rust calls.
5. **Scalable caching**: avoid recompilation and re-JIT/AOT costs; support many snippets.
6. **Integrator ergonomics**: “set and forget” API with sensible defaults.

## Non-goals

* Multi-language guest support (initially Rust-only).
* Arbitrary guest dependencies added per-script (unless explicitly supported by integrator policy).
* Bulletproof adversarial sandboxing against a malicious party (Grunt targets *hallucinated/buggy* code more than determined attackers; see Security Model).

## Terminology

* **Script**: user/LLM-provided Rust source compiled to a Wasm artifact plus metadata.
* **Forge**: compilation subsystem (workspace, build orchestration, diagnostics).
* **Vault**: execution subsystem (wasmtime engine, instantiation, limits, caching of compiled artifacts).
* **Link**: host↔guest ABI and SDK surface.
* **Artifact cache**: persisted mapping from compilation inputs → (wasm bytes, compiled module bytes, metadata).

## Top-level architecture

### 1) Forge (Compilation Engine)

#### 1.1 Persistent workspace

Grunt maintains a hidden Cargo workspace under `root_dir/`.

* The workspace contains a **template crate** with pinned dependencies.
* Per compilation, Grunt overwrites a single source file (default: `src/lib.rs`) and invokes Cargo.
* Rationale: Cargo reuses incremental artifacts and prebuilt dependencies, reducing rebuild latency.

#### 1.2 Diagnostic extraction

Builds are invoked with structured output (e.g. `cargo … --message-format=json`).

Grunt parses the JSON stream into a **normalized diagnostic model**:

* `level`: error | warning | note | help
* `code`: optional compiler code (e.g. `E0308`)
* `message`: primary message
* `spans`: zero or more labeled spans with file/line/col ranges
* `rendered`: optional human-rendered snippet (for debugging)

Grunt also records:

* raw stderr/stdout (for debugging)
* toolchain details (rustc version, cargo version)
* build duration and phases

#### 1.3 Concurrency model

Grunt supports `max_concurrent_builds` via an internal queue + semaphore.

To avoid clobbering artifacts, concurrent builds use:

* **shared source workspace** (template) but
* **distinct `target-dir`** subdirectories per build job: `root_dir/workspace/target/<job-id>/…`

(Implementation note: the source tree is still a shared resource; see “Workspace isolation” below.)

#### 1.4 Workspace isolation

Two viable modes:

* **Single workspace, overwrite `src/lib.rs`** (fastest, simplest) **but requires a global source lock** (only one “write+build” at a time).
* **Per-job source copy** (slower, more I/O) but allows fully parallel Cargo builds.

**Spec default:**

* Source writes are serialized by a `Mutex`.
* Build steps can still overlap if they only read the shared source tree (but Cargo generally re-reads sources), so in practice **parallelism requires per-job source copies**.

**Recommendation:** implement both; default to safe behavior, allow the integrator to choose.

### 2) Vault (Execution Engine)

#### 2.1 Runtime

Grunt uses **wasmtime** as the Wasm runtime.

#### 2.2 Resource limits

Each script runs in a dedicated `Store` with:

* **memory limits** (hard cap, plus optional growth constraints)
* **epoch-based interruption** (hard timeout)
* optional **fuel** metering (if configured)
* bounded **table** / **instances** / **memories** via a store limiter

Execution outcomes are classified into:

* success (typed response)
* guest error (returned as a structured error)
* trap (e.g. out-of-bounds, unreachable)
* timeout (epoch deadline reached)
* host error (linking failures, serialization failures, etc.)

#### 2.3 WASI policy

If the guest needs WASI:

* Default: **no filesystem preopens**, no networking, minimal clocks/random.
* Integrator can explicitly enable:

  * read-only preopens
  * a scratch temp dir
  * controlled environment variables

(Grunt should surface this as a capability policy, not a pile of booleans.)

#### 2.4 Compiled-code caching

Grunt maintains a persistent cache of:

* **Wasm artifact bytes** (the compiled `.wasm` component/module)
* optionally **wasmtime compiled blobs** (e.g. `Module::serialize()` output)

Cache index is stored in an embedded KV store (e.g. redb) under `root_dir/cache/index.redb`.

##### 2.4.1 Cache key (invalidation)

A cache entry is valid only if all inputs match. Cache key should include:

* script source hash (e.g. SHA-256 of the source string)
* workspace dependency graph hash (e.g. hash of `Cargo.lock` + `Cargo.toml`)
* Rust toolchain version (rustc + cargo)
* target triple (e.g. `wasm32-wasip2`)
* compiler/linker flags
* Grunt version
* `grunt-sdk` version
* host API “signature hash” (if the ABI surface affects linking)
* (optional) base component version/hash

##### 2.4.2 Eviction

Cache policy should support:

* size limit in bytes
* LRU eviction
* optional TTL
* crash-safe garbage collection (two-phase remove or tombstones)

### 3) Link (Host↔Guest Fidelity Bridge)

#### 3.1 SDK crate (`grunt-sdk`)

Grunt ships a Rust crate used on both sides:

* shared request/response types (integrator-defined via generics or a derived schema)
* serialization utilities
* guest-side trampoline to expose a stable export (e.g. `execute`)
* optional helpers for allocation and memory management

#### 3.2 Serialization format

Default: **bincode** over bytes.

* Fast and compact for Rust-to-Rust.
* Not self-describing: must enforce schema versioning.

**Compatibility rules:**

* Types must be treated as an ABI contract.
* Any change to the serialized schema must bump a version and invalidate caches.

#### 3.3 Boundary shape (ABI)

Two pragmatic options (choose one; support both later):

**Option A: “Bytes-in/bytes-out” (simplest)**

* Guest exports `execute(input: Vec<u8>) -> Vec<u8>` (component model friendly).
* Host passes bincode payload; guest returns bincode payload.

**Option B: “Shared-memory buffer” (fastest, most complex)**

* Guest exports `alloc(len) -> ptr`, `dealloc(ptr,len)`
* Host writes input bytes into guest memory and calls `execute(ptr,len) -> (ptr,len)`
* Host reads output bytes from guest memory.

**Spec default (MVP): Option A** unless profiling proves boundary overhead is material.

## Base Component Strategy (Structural Deduplication)

### Intent

Reduce per-script duplication of “Rust tax” (std/panic/serde) by separating shared machinery from per-script logic.

### Proposed mechanism (v2)

* **Base component**: shared runtime + SDK glue.
* **Logic component**: script-specific exports that import from base.

### Feasibility notes / risk

This is the highest-complexity part of the design:

* Today, most Rust→Wasm builds produce self-contained artifacts. True “shared std” implies some form of dynamic/shared linking or component-level composition that avoids duplication.
* The component model helps *composition* but does not automatically eliminate code duplication without additional toolchain/linking strategy.

**Spec position:**

* Treat Base Component as an *optional optimization tier*.
* Do not block MVP on it.

## Integrator API

### 1) Initialization

```rust
let grunt = Grunt::new(GruntConfig {
    root_dir: PathBuf::from("./grunt_data"),
    max_concurrent_builds: 4,
    workspace_mode: WorkspaceMode::SharedSource { source_lock: true },
    wasi_policy: WasiPolicy::deny_all(),
    host: MyHostApi::new(),
}).await?;
```

### 2) Compile-check-execute loop

```rust
// 1) Prepare (hash → cache lookup → compile if miss)
let script = match grunt.prepare(llm_code).await {
    Ok(s) => s,
    Err(GruntError::CompileError(report)) => {
        return handle_llm_fix(report.to_json());
    }
};

// 2) Execute typed call
let result: MyResponseType = script.call("execute", my_request_data).await?;
```

### 3) API surface sketch

```rust
pub struct Grunt { /* ... */ }

pub struct GruntConfig {
    pub root_dir: PathBuf,
    pub max_concurrent_builds: usize,
    pub workspace_mode: WorkspaceMode,
    pub wasi_policy: WasiPolicy,
    pub host: Box<dyn HostApi>,
}

pub enum WorkspaceMode {
    SharedSource { source_lock: bool },
    PerJobCopy,
}

pub trait HostApi: Send + Sync {
    fn link(&self, linker: &mut wasmtime::Linker<HostState>) -> anyhow::Result<()>;
    fn signature_hash(&self) -> [u8; 32];
}

pub struct Script {
    pub id: ScriptId,
    pub wasm_hash: [u8; 32],
    /* ... */
}

impl Script {
    pub async fn call<Req: Serialize, Res: DeserializeOwned>(
        &self,
        export: &str,
        req: Req,
    ) -> Result<Res, GruntError> {
        /* ... */
    }
}
```

## Compilation pipeline

### Inputs

* `source: String`
* workspace template (pinned dependencies)
* toolchain + target
* build profile (debug/release)
* policy knobs (deny unsafe, allowed crates/features, etc.)

### Stages

1. **Normalize source**

   * Wrap/patch the input into a known crate template.
   * Enforce policy (e.g. insert `#![forbid(unsafe_code)]` if enabled).

2. **Compute cache key**

   * Hash all key inputs (see Cache Key).

3. **Cache lookup**

   * If hit: return `Script` referencing cached artifacts.

4. **Typecheck fast path (optional but recommended)**

   * Run `cargo check --message-format=json`.
   * If errors: return `CompileError` immediately.

5. **Build artifact**

   * Run `cargo build --message-format=json`.
   * Extract wasm output path.

6. **Persist artifacts + index**

   * Store wasm bytes, metadata.
   * Optionally precompile/serialize module for wasmtime and store it.

## Execution pipeline

1. **Load artifacts**

   * Wasm bytes or precompiled module.

2. **Instantiate**

   * Create `Engine` with configured features.
   * Create per-run `Store` with limits.
   * Link host API + WASI per policy.

3. **Invoke export**

   * Encode request via `grunt-sdk`.
   * Call export.
   * Decode response.

4. **Classify outcome**

   * success / guest error / trap / timeout / host error.

## Error model

### Compile errors

Returned as a normalized report:

```json
{
  "status": "compile_error",
  "toolchain": { "rustc": "…", "cargo": "…" },
  "snippets": [
    {
      "file": "src/lib.rs",
      "line": 12,
      "column": 5,
      "end_line": 12,
      "end_column": 18,
      "level": "error",
      "code": "E0308",
      "message": "mismatched types: expected `String`, found `i32`",
      "help": "…"
    }
  ],
  "raw": { "stderr": "…", "stdout": "…" }
}
```

### Runtime errors

* `timeout`
* `trap` (with trap code/message)
* `guest_error` (structured error payload)
* `host_error` (linking, decode/encode, IO)

## Security model (practical)

Threat model: buggy/hallucinated scripts; not hardened against a determined attacker.

Still, enforce:

* strict WASI capabilities (deny-by-default)
* hard memory caps
* hard timeouts
* bounded host function surface
* “no dynamic deps” by default

Optional hardening knobs:

* `#![forbid(unsafe_code)]`
* deny `extern crate` beyond allowed list
* compile with `panic = abort`
* disable threads

## Observability

Grunt should emit structured events/metrics:

* build time (check/build), cache hit rate
* diagnostic counts per level/code
* execution time, timeout rate
* trap rate and top trap reasons
* artifact cache size, evictions

## Testing strategy

* Golden tests for diagnostic normalization (compile known broken snippets).
* Property tests for cache key stability.
* Concurrency tests (parallel prepare + execute).
* Fault injection: kill builds mid-flight; verify cache index consistency.
* Sandbox tests: infinite loop timeout; allocation bomb memory cap.

## Design review: thoughts and constructive pushback

### What’s strong

* The **persistent workspace + JSON diagnostics** is exactly the right backbone for LLM self-repair loops.
* Wasmtime + hard limits is a sane sandbox baseline.
* Explicit ownership of cache invalidation is pragmatic; integrators *will* get it wrong otherwise.

### Main risks / ambiguities

* **True parallel compilation** conflicts with “overwrite `src/lib.rs`” unless you serialize source updates or copy per job.
* **Base Component dedup** is a very cool idea, but likely the most time-expensive and toolchain-sensitive part. Treat it as optional until you have clear evidence it’s worth it.
* **“Exact same memory layout”** is not what bincode gives you; bincode gives you *structural serialization compatibility*. That’s fine—just name it correctly and bake schema/versioning into the contract.
* Wasmtime already has a **built-in cache system**; decide whether owning it is worth the extra surface area.

## Low-hanging fruit (high ROI)

1. **Two-phase build:** `cargo check` for fast diagnostic iteration, then `cargo build` only on success.
2. **Workspace policy:** pin a curated dependency set; disallow arbitrary new crates in scripts (compile time and WASI compatibility both improve).
3. **Source isolation toggle:** implement `PerJobCopy` early to make `max_concurrent_builds` real.
4. **Schema/version discipline:** add an explicit `sdk_schema_version` into every payload and into the cache key.
5. **Use wasmtime’s cache first:** integrate the built-in cache config as the MVP; keep the redb index as an optional upgrade if you need stricter invariants.
6. **Default-deny WASI:** ship with “no preopens, no env” as the default and make capabilities explicit.
7. **Ergonomic error JSON:** normalize compiler messages into a stable schema with code frames; LLMs love consistent structure.
8. **One blessed export:** start with a single `execute` entrypoint and only later add multi-export support.

## Roadmap

### MVP (ship this first)

* Persistent workspace
* `prepare()` with cache key + optional `cargo check` fast path
* JSON diagnostics → `CompileReport`
* Wasmtime execution with memory cap + epoch timeout
* `grunt-sdk` with bytes-in/bytes-out ABI
* Basic artifact cache (wasm bytes + metadata)

### v1.1

* Per-job source copies for true parallelism
* Built-in wasmtime cache integration + metrics
* Capability-based WASI policy object

### v2 (optional)

* Base Component / dedup experiments (only after measuring real cost/benefit)
* Shared-memory ABI option
* Multi-export + richer host↔guest interface tooling

## Issues and questions checklist

Use this as the working queue for the next iteration passes.

### Scope and product boundaries

* [ ] **Threat model clarity:** are we protecting against *buggy/hallucinated* code only, or also partially/maliciously adversarial code? What guarantees are in-scope?
* [ ] **Determinism goal:** do we care about deterministic results (same input → same output) across runs/machines, or only bounded execution?
* [ ] **Guest dependency policy:** can scripts import arbitrary crates, or must they stay within a curated allowlist? How is that enforced?
* [ ] **Per-script vs global policy:** which knobs are global (configured at `Grunt::new`) vs set per `prepare()` / per `call()`?

### Forge (compilation)

* [ ] **Workspace isolation choice:** shared source + lock vs per-job source copies vs per-job full workspaces. What’s the default and why?
* [ ] **True parallel builds:** if `max_concurrent_builds > 1`, how do we prevent clobbering sources and `Cargo.lock` while keeping performance good?
* [ ] **Toolchain pinning strategy:** rustup toolchain file? bundled toolchain? rely on system toolchain? How do we record versions in cache keys?
* [ ] **Target/linker setup:** exact commands and config for `wasm32-wasip2` + component generation. Is `wasm-component-ld` sufficient, or do we need additional steps/tools?
* [ ] **Two-phase build contract:** do we always run `cargo check` first, or make it conditional (e.g., cache miss only)?
* [ ] **Compiler flag policy:** which flags are required (panic=abort, opt-level, lto, debuginfo), and what’s the default profile?
* [ ] **Unsafe policy:** do we enforce `#![forbid(unsafe_code)]`? If not, what’s the story for `unsafe` in LLM scripts?
* [ ] **Source rewriting rules:** what transformations are allowed when wrapping LLM code into the template crate? How do we preserve line mappings for diagnostics?
* [ ] **Diagnostics normalization:** finalize the canonical JSON schema for compile reports (codes, spans, suggestions, code frames).
* [ ] **Multi-file support:** do we ever allow scripts spanning more than `src/lib.rs`? If yes, how do we manage file layouts and diagnostics?

### Vault (execution)

* [ ] **Engine lifecycle:** single shared `Engine` vs per-config `Engine` vs per-script `Engine`. What’s the intended sharing model?
* [ ] **Timeout mechanism:** epoch interruption only, fuel only, or both? What are defaults and failure semantics?
* [ ] **Memory limiting details:** do we cap `memory`, `table`, instance counts? How do we expose this to the integrator?
* [ ] **WASI capability model:** define a capability policy object (deny-by-default). Which WASI features are ever enabled (clocks, random, env, fs)?
* [ ] **I/O policy:** do we allow stdout/stderr from guests? If yes, capture size limits and exposure in results.
* [ ] **Panic/trap mapping:** define how guest panics and traps are surfaced (structured error type vs raw trap string).
* [ ] **Concurrency in execution:** can the same `Script` be called concurrently? If yes, is it instantiate-per-call or instance pooling?

### Link (ABI, SDK, schema evolution)

* [ ] **ABI selection for MVP:** bytes-in/bytes-out (component-friendly) vs shared-memory buffer. Pick one and lock it.
* [ ] **Export naming convention:** single `execute` only, or allow arbitrary exports? If multiple, how do we validate/advertise them?
* [ ] **Schema versioning:** how do we version request/response types and ensure forward/backward compatibility (or explicitly disallow it)?
* [ ] **Host API signature hash:** define what contributes to the hash (function names, param/return types, SDK version, WASI policy?) and how it’s computed.
* [ ] **Error payload contract:** define a stable guest error type (e.g., `GruntGuestError { code, message, data }`) and how it’s serialized.

### Caching and persistence

* [ ] **Cache storage layering:** wasmtime built-in cache vs Grunt-owned cache vs both. What does MVP ship with?
* [ ] **Cache key completeness:** finalize exact key fields (source hash, Cargo.lock hash, flags, toolchain, SDK version, host signature, base component hash).
* [ ] **Artifact layout on disk:** directory structure under `root_dir` (workspace, targets, wasm artifacts, compiled blobs, logs).
* [ ] **Eviction policy:** LRU by bytes? TTL? explicit “pin” support for hot scripts? How do we implement without races?
* [ ] **Crash consistency:** what invariants must hold if the process dies mid-build/mid-write? Define two-phase commit/tombstoning strategy.
* [ ] **Cross-process locking:** if multiple processes point at the same `root_dir`, what happens? Do we forbid it or lock?

### Base Component / structural dedup (optional optimization)

* [ ] **Feasibility spike:** prove that the base/logic split actually reduces size meaningfully with the current Rust+component toolchain.
* [ ] **Cost/benefit threshold:** what measured size/time savings justify the added complexity?
* [ ] **Versioning + invalidation:** if used, how do base component upgrades invalidate cached logic components cleanly?

### DX and API ergonomics

* [ ] **`prepare()` return type:** do we return a `Script` that’s cheap to clone and share, or a handle tied to the runtime?
* [ ] **Typed vs untyped call:** do we expose both (`call_bytes` and `call<T,U>`) for flexibility/debugging?
* [ ] **Per-call overrides:** do we allow timeouts/memory caps per call (within global maxima)?
* [ ] **LLM feedback helpers:** do we ship a helper to format diagnostics into “LLM-friendly” prompts (or keep it raw JSON only)?

### Observability and testing

* [ ] **Metric names + cardinality:** define stable metrics and avoid high-cardinality labels (e.g., hashing scripts vs logging IDs).
* [ ] **Golden diagnostic tests:** create fixture suite for known compiler errors (type mismatch, borrow checker, missing trait, etc.).
* [ ] **Sandbox tests:** infinite loop timeout, memory bomb, huge stdout, recursion/stack overflow.
* [ ] **Performance harness:** define benchmarks for: cold build, warm build, cache hit, instantiation, call latency.

### Documentation

* [ ] **Integrator responsibility matrix:** explicitly document what Grunt guarantees vs what integrators must handle.
* [ ] **Security disclosure:** be explicit that this is not a hardened adversarial sandbox (unless we choose to make it one).

