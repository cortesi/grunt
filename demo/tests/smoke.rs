//! Smoke tests for the demo CLI.

use std::path::{Path, PathBuf};
use std::process::Command;

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("workspace root")
        .to_path_buf()
}

fn demo_bin() -> &'static str {
    env!("CARGO_BIN_EXE_demo")
}

fn test_root(name: &str) -> PathBuf {
    let root = workspace_root()
        .join("tmp")
        .join("demo-smoke")
        .join(format!("{}_{}", name, std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("create root");
    root
}

fn run_demo(root_dir: &Path, args: &[&str]) -> (bool, String) {
    let output = Command::new(demo_bin())
        .arg("--root-dir")
        .arg(root_dir)
        .arg("--no-warmup")
        .args(args)
        .current_dir(workspace_root())
        .output()
        .expect("run demo");

    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    (output.status.success(), text)
}

#[test]
fn run_success_script() {
    let root = test_root("success");
    let (ok, output) = run_demo(&root, &["run", "demo/examples/success.rs"]);
    assert!(ok, "output:\n{output}");
    assert!(output.contains("success"), "output:\n{output}");
}

#[test]
fn run_compile_error_script() {
    let root = test_root("compile_error");
    let (ok, output) = run_demo(&root, &["run", "demo/examples/compile_error.rs"]);
    assert!(!ok, "output:\n{output}");
    assert!(output.contains("compile_error"), "output:\n{output}");
    assert!(output.contains("E0308"), "output:\n{output}");
}

#[test]
fn run_trap_script() {
    let root = test_root("trap");
    let (ok, output) = run_demo(&root, &["run", "demo/examples/trap.rs"]);
    assert!(!ok, "output:\n{output}");
    assert!(output.contains("trap"), "output:\n{output}");
}

#[test]
fn cache_reset_creates_root() {
    let root = test_root("cache_reset");
    let (ok, output) = run_demo(&root, &["cache", "reset"]);
    assert!(ok, "output:\n{output}");
    assert!(root.exists());
}
