# Remove anyhow from grunt, replace with thiserror

> **For Claude:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task.

**Goal:** Remove `anyhow` from the `grunt` library crate and replace all internal usage with `thiserror`-derived error types and a `GruntError::internal()` helper.

**Architecture:** Add `thiserror` to the workspace and `grunt` crate. Refactor `GruntError` to use `#[derive(thiserror::Error)]`. Rename `HostError(anyhow::Error)` → `Internal(Box<dyn Error + Send + Sync + 'static>)`. Add a private `StrError(String)` type and a `pub(crate) fn internal(msg)` helper. Replace all ~110 `GruntError::HostError(anyhow::anyhow!(...))` call sites with `GruntError::internal(format!(...))`. Fix two internal helpers (`fingerprint_path_dependency`, `collect_files`) to return `Result<T, GruntError>`. Fix `ResourceLimiter` to use `wasmtime::Result<bool>`. Fix `api_docs()` to return `Result<ApiDocs, GruntError>`. Remove `anyhow` from `crates/grunt/Cargo.toml`.

**Tech Stack:** Rust, thiserror 2.x, wasmtime

---

### Task 1: Add thiserror to workspace and grunt crate

**Files:**
- Modify: `Cargo.toml` (workspace root)
- Modify: `crates/grunt/Cargo.toml`

**Step 1: Add thiserror to workspace dependencies**

In `Cargo.toml`, add after the `tempfile` line in `[workspace.dependencies]`:
```toml
thiserror = "2"
```

**Step 2: Add thiserror to grunt, remove anyhow**

In `crates/grunt/Cargo.toml`, in `[dependencies]`:
- Remove: `anyhow.workspace = true`
- Add: `thiserror.workspace = true`

Leave `anyhow` in the workspace `[workspace.dependencies]` (demo and xtask still use it).

**Step 3: Verify it compiles (will have errors but should parse)**

Run: `cargo check -p grunt 2>&1 | head -30`

**Step 4: Commit**

```bash
git add Cargo.toml crates/grunt/Cargo.toml
git commit -m "chore(deps): add thiserror to grunt, remove anyhow"
```

---

### Task 2: Refactor GruntError to use thiserror

**Files:**
- Modify: `crates/grunt/src/error.rs`

This is the core change. Replace the manual `Display` and `Error` impls with `#[derive(thiserror::Error)]`, rename `HostError` → `Internal`, add `StrError` helper, add `internal()` constructor.

**Step 1: Replace error.rs content**

The new `GruntError` section (replace from the `GruntError` enum definition through the end of `impl std::error::Error for GruntError {}`):

```rust
/// Error encountered when decoding a payload.
#[derive(Debug, thiserror::Error)]
#[error("decode error: {0}")]
pub struct DecodeError(String);

impl std::error::Error for DecodeError {}

// Private string-backed error used by GruntError::internal().
#[derive(Debug)]
struct StrError(String);

impl std::fmt::Display for StrError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for StrError {}

/// Top-level error type returned by Grunt.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum GruntError {
    /// Compilation failed.
    #[error("compile error ({} errors, {} warnings)", .0.summary.errors, .0.summary.warnings)]
    CompileError(CompileReport),
    /// Guest returned a typed error payload.
    #[error("guest returned an error payload")]
    GuestError(Vec<u8>),
    /// Guest trap.
    #[error("trap: {message}")]
    Trap {
        /// Trap message.
        message: String,
        /// Captured stderr for context.
        captured_stderr: String,
    },
    /// Execution timeout.
    #[error("execution timed out")]
    Timeout,
    /// Internal host-side error.
    #[error("internal error: {0}")]
    Internal(Box<dyn std::error::Error + Send + Sync + 'static>),
}

impl GruntError {
    /// Create an `Internal` error from a string message.
    pub(crate) fn internal(msg: impl Into<String>) -> Self {
        Self::Internal(Box::new(StrError(msg.into())))
    }
    // ... keep existing methods (synthetic_compile_error, as_guest_error)
}
```

Remove the manual `impl Display for GruntError` and `impl std::error::Error for GruntError {}` blocks — thiserror generates them.

Also fix `DecodeError`: remove its manual `Display` and `Error` impls, add `#[derive(thiserror::Error)]` with `#[error("decode error: {0}")]`.

**Step 2: Run tests**

Run: `cargo test -p grunt --lib 2>&1 | tail -20`
Expected: test failures related to missing `HostError` — that's fine, we'll fix callers next.

**Step 3: Commit**

```bash
git add crates/grunt/src/error.rs
git commit -m "refactor(error): use thiserror, rename HostError→Internal, add internal() helper"
```

---

### Task 3: Fix ResourceLimiter in store.rs

**Files:**
- Modify: `crates/grunt/src/vault/store.rs`

**Step 1: Change anyhow::Result to wasmtime::Result**

In `GruntResourceLimiter`'s `ResourceLimiter` impl, change both method signatures:

```rust
// Before:
fn memory_growing(&mut self, ...) -> anyhow::Result<bool> {

// After:
fn memory_growing(&mut self, ...) -> wasmtime::Result<bool> {
```

Same for `table_growing`.

Also fix `GruntError::HostError(anyhow::anyhow!(...))` → `GruntError::internal(format!(...))` for the preopened_dir error in `build_store`.

**Step 2: Verify**

Run: `cargo check -p grunt 2>&1 | grep "store.rs"` — should be clean.

**Step 3: Commit**

```bash
git add crates/grunt/src/vault/store.rs
git commit -m "fix(store): use wasmtime::Result in ResourceLimiter, replace HostError"
```

---

### Task 4: Fix forge/revision.rs internal helpers

**Files:**
- Modify: `crates/grunt/src/forge/revision.rs`

The two private functions `fingerprint_path_dependency` and `collect_files` currently return `anyhow::Result<T>`. Change them to return `Result<T, GruntError>`.

Also fix the call site in `compute()`:
```rust
// Before:
let fingerprint = fingerprint_path_dependency(path).map_err(GruntError::HostError)?;

// After:
let fingerprint = fingerprint_path_dependency(path)?;
```

For the private functions, replace `anyhow::Result` with `Result<T, GruntError>` and convert `?` operators that previously relied on anyhow's `From<std::io::Error>`:
- `path.canonicalize()?` → `.map_err(|e| GruntError::internal(format!("canonicalize failed: {e}")))?`
- `fs::metadata(...)` → `.map_err(|e| GruntError::internal(format!("metadata failed: {e}")))?`
- `fs::read(&file)?` → `.map_err(|e| GruntError::internal(format!("read failed: {e}")))?`
- `fs::read_dir(canonical)?` → `.map_err(|e| GruntError::internal(format!("read_dir failed: {e}")))?`
- `entry?` → `.map_err(|e| GruntError::internal(format!("dir entry error: {e}")))?`
- recursive `collect_files` call propagates naturally since it returns `Result<T, GruntError>`

Remove `use anyhow` if present at top of file.

**Step 2: Run tests**

Run: `cargo test -p grunt --lib -- revision 2>&1`
Expected: PASS (stable_hash, helper_changes_hash, policy_changes_hash)

**Step 3: Commit**

```bash
git add crates/grunt/src/forge/revision.rs
git commit -m "fix(revision): return Result<T, GruntError> from internal helpers"
```

---

### Task 5: Fix all GruntError::HostError call sites in runtime.rs

**Files:**
- Modify: `crates/grunt/src/runtime.rs`

Replace all occurrences of `GruntError::HostError(anyhow::anyhow!(...))` with `GruntError::internal(format!(...))`.

Also fix `api_docs()` return type: change `anyhow::Result<crate::apidocs::ApiDocs>` to `Result<crate::apidocs::ApiDocs, GruntError>`. Fix the `.await?` on `spawn_blocking` (currently uses anyhow's `From<JoinError>`) to:
```rust
.await
.map_err(|e| GruntError::internal(format!("spawn_blocking failed: {e}")))?
```

Remove `use anyhow` imports at top if present (there are none — anyhow was used via `anyhow::anyhow!` macro path).

Specific patterns to replace (find all with grep first):
- `GruntError::HostError(anyhow::anyhow!(...))`  → `GruntError::internal(format!(...))`
- For single-arg anyhow calls with no formatting: `GruntError::internal("message".to_string())`

**Step 2: Run check**

Run: `cargo check -p grunt 2>&1 | grep "runtime.rs"`
Expected: clean.

**Step 3: Commit**

```bash
git add crates/grunt/src/runtime.rs
git commit -m "fix(runtime): replace HostError/anyhow with internal() helper"
```

---

### Task 6: Fix forge/cache.rs

**Files:**
- Modify: `crates/grunt/src/forge/cache.rs`

Replace all `GruntError::HostError(anyhow::anyhow!(...))` with `GruntError::internal(format!(...))`.

This file has ~41 occurrences. Pattern is consistent:
```rust
// Before:
GruntError::HostError(anyhow::anyhow!("some message: {err}"))
// After:
GruntError::internal(format!("some message: {err}"))
```

**Step 2: Run check**

Run: `cargo check -p grunt 2>&1 | grep "cache.rs"`
Expected: clean.

**Step 3: Commit**

```bash
git add crates/grunt/src/forge/cache.rs
git commit -m "fix(cache): replace HostError/anyhow with internal() helper"
```

---

### Task 7: Fix forge/pool.rs, forge/compile.rs, forge/template.rs, vault/engine.rs, vault/execute.rs

**Files:**
- Modify: `crates/grunt/src/forge/pool.rs`
- Modify: `crates/grunt/src/forge/compile.rs`
- Modify: `crates/grunt/src/forge/template.rs`
- Modify: `crates/grunt/src/vault/engine.rs`
- Modify: `crates/grunt/src/vault/execute.rs`

Same pattern for all: replace `GruntError::HostError(anyhow::anyhow!(...))` with `GruntError::internal(format!(...))`.

Also check for `anyhow::Result<T>` return types in private helper functions in pool.rs (e.g., `copy_dir_all`) — change to `Result<T, GruntError>`.

**Step 2: Run full check**

Run: `cargo check -p grunt 2>&1`
Expected: clean (no errors).

**Step 3: Run tests**

Run: `cargo test -p grunt 2>&1 | tail -30`
Expected: all tests pass.

**Step 4: Commit**

```bash
git add crates/grunt/src/forge/pool.rs crates/grunt/src/forge/compile.rs crates/grunt/src/forge/template.rs crates/grunt/src/vault/engine.rs crates/grunt/src/vault/execute.rs
git commit -m "fix(forge,vault): replace HostError/anyhow with internal() helper"
```

---

### Task 8: Fix integration tests and final cleanup

**Files:**
- Modify: `crates/grunt/tests/fault_injection.rs` (if it uses anyhow directly)
- Modify: `crates/grunt/src/lib.rs` (update re-exports if needed)
- Modify: `demo/src/main.rs` (update match arms for renamed variant)

**Step 1: Fix demo for renamed variant**

In `demo/src/main.rs`, in `print_error()`, update:
```rust
// Before:
GruntError::HostError(err) => {
    eprintln!("host_error");
    eprintln!("{err:#}");
}

// After:
GruntError::Internal(err) => {
    eprintln!("internal_error");
    eprintln!("{err:#}");
}
```

**Step 2: Fix lib.rs re-exports if needed**

Check if any re-exports reference the old variant name. Variants aren't re-exported directly, so this should be fine. Verify `GruntError` is still exported.

**Step 3: Check test file**

Run: `cargo check --tests -p grunt 2>&1`
If `fault_injection.rs` uses `anyhow` in its `walk()` helper, change to return `Result<Vec<PathBuf>, Box<dyn std::error::Error>>` or just `Result<Vec<PathBuf>, std::io::Error>`.

**Step 4: Run all tests**

Run: `cargo test -p grunt 2>&1 | tail -40`
Expected: all tests pass.

Run: `cargo test -p demo 2>&1`
Expected: passes.

**Step 5: Run lint**

Run: `cargo clippy -p grunt 2>&1 | grep "^error" | head -20`
Expected: no errors.

**Step 6: Commit**

```bash
git add crates/grunt/src/lib.rs demo/src/main.rs crates/grunt/tests/
git commit -m "fix(demo,tests): update for GruntError::Internal rename"
```

---

### Task 9: Final verification

**Step 1: Full workspace build**

Run: `cargo build 2>&1 | tail -20`
Expected: clean.

**Step 2: Full test suite**

Run: `cargo test 2>&1 | tail -40`
Expected: all tests pass.

**Step 3: Verify anyhow removed from grunt**

Run: `cargo tree -p grunt --edges features 2>&1 | grep anyhow`
Expected: anyhow should not appear as a direct grunt dependency (it may appear transitively via wasmtime — that's fine).

**Step 4: Lint**

Run: `cargo clippy 2>&1 | grep "^error" | head -20`
Expected: no errors.

**Step 5: Format**

Run: `cargo fmt --check 2>&1`
Expected: no formatting issues. If issues found, run `cargo fmt`.
