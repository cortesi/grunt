//! Smoke tests for the demo CLI.

use std::path::PathBuf;
use std::process::Command;
use std::sync::{Mutex, OnceLock};

fn test_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("workspace root")
        .to_path_buf()
}

fn run_demo(args: &[&str]) -> (bool, String) {
    let output = Command::new("cargo")
        .args(["run", "--package", "demo", "--"])
        .args(args)
        .current_dir(workspace_root())
        .output()
        .expect("run demo");

    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    (output.status.success(), text)
}

fn clean_demo_data() {
    let path = workspace_root().join("demo_data");
    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn run_success_script() {
    let _guard = test_lock();
    clean_demo_data();
    let (ok, output) = run_demo(&["--no-warmup", "run", "demo/examples/success.rs"]);
    assert!(ok, "output:\n{output}");
    assert!(output.contains("success"), "output:\n{output}");
}

#[test]
fn run_compile_error_script() {
    let _guard = test_lock();
    clean_demo_data();
    let (ok, output) = run_demo(&["--no-warmup", "run", "demo/examples/compile_error.rs"]);
    assert!(!ok, "output:\n{output}");
    assert!(output.contains("compile_error"), "output:\n{output}");
    assert!(output.contains("E0308"), "output:\n{output}");
}

#[test]
fn run_trap_script() {
    let _guard = test_lock();
    clean_demo_data();
    let (ok, output) = run_demo(&["--no-warmup", "run", "demo/examples/trap.rs"]);
    assert!(!ok, "output:\n{output}");
    assert!(output.contains("trap"), "output:\n{output}");
}

#[test]
fn cache_reset_creates_root() {
    let _guard = test_lock();
    clean_demo_data();
    let (ok, output) = run_demo(&["--no-warmup", "cache", "reset"]);
    assert!(ok, "output:\n{output}");
    assert!(workspace_root().join("demo_data").exists());
}
