//! Smoke tests for the demo CLI.

use std::{
    path::{Path, PathBuf},
    process::Command,
};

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
    assert!(
        output.contains("success: demo-host-example-caller::ticket-"),
        "output:\n{output}"
    );
    assert!(
        output.contains("event: demo-host-example-caller"),
        "output:\n{output}"
    );
    assert!(output.contains("records: 1"), "output:\n{output}");
    assert!(
        output.contains("audit: caller_id=7 | tags=smoke,demo"),
        "output:\n{output}"
    );
}

#[test]
fn check_success_script() {
    let root = test_root("check_success");
    let (ok, output) = run_demo(&root, &["check", "demo/examples/success.rs"]);
    assert!(ok, "output:\n{output}");
    assert!(output.contains("check_ok"), "output:\n{output}");
    assert!(output.contains("script_id: "), "output:\n{output}");
    assert!(output.contains("issues: 0"), "output:\n{output}");
}

#[test]
fn check_compile_error_script() {
    let root = test_root("check_compile_error");
    let (ok, output) = run_demo(&root, &["check", "demo/examples/compile_error.rs"]);
    assert!(!ok, "output:\n{output}");
    assert!(output.contains("compile_error"), "output:\n{output}");
    assert!(output.contains("E0308"), "output:\n{output}");
}

#[test]
fn check_multi_compile_error_script() {
    let root = test_root("check_multi_compile_error");
    let (ok, output) = run_demo(&root, &["check", "demo/examples/multi_compile_error.rs"]);
    assert!(!ok, "output:\n{output}");
    assert!(output.contains("compile_error"), "output:\n{output}");
    assert!(
        output.contains("summary: 3 error(s), 0 warning(s)"),
        "output:\n{output}"
    );
    assert_eq!(
        output.matches("error[E0308]").count(),
        3,
        "output:\n{output}"
    );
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
    assert!(output.contains("ticket"), "output:\n{output}");
}

#[test]
fn run_guest_error_script() {
    let root = test_root("guest_error");
    let (ok, output) = run_demo(&root, &["run", "demo/examples/guest_error.rs"]);
    assert!(!ok, "output:\n{output}");
    assert!(output.contains("guest_error"), "output:\n{output}");
    assert!(output.contains("demo-host"), "output:\n{output}");
}

#[test]
fn cache_reset_creates_root() {
    let root = test_root("cache_reset");
    let (ok, output) = run_demo(&root, &["cache", "reset"]);
    assert!(ok, "output:\n{output}");
    assert!(root.exists());
}

#[test]
fn stats_reports_cache_totals_and_entries() {
    let root = test_root("stats");

    let (ok, output) = run_demo(&root, &["run", "demo/examples/success.rs"]);
    assert!(ok, "output:\n{output}");

    let (ok, output) = run_demo(&root, &["stats"]);
    assert!(ok, "output:\n{output}");
    assert!(output.contains("cache_bytes: "), "output:\n{output}");
    assert!(output.contains(" ("), "output:\n{output}");
    assert!(output.contains(')'), "output:\n{output}");
    assert!(output.contains("entries: 1"), "output:\n{output}");
    assert!(output.contains("entry "), "output:\n{output}");
}

#[test]
fn api_docs_hides_doc_hidden_items() {
    let root = test_root("api_docs");
    let (ok, output) = run_demo(&root, &["api-docs"]);
    assert!(ok, "output:\n{output}");
    assert!(
        output.contains("fn execute(input: DemoRequest) -> Result<DemoResponse, String>"),
        "output:\n{output}"
    );
    assert!(output.contains("## Script API"), "output:\n{output}");
    assert!(output.contains("fn host_name()"), "output:\n{output}");
    assert!(output.contains("fn next_ticket()"), "output:\n{output}");
    assert!(output.contains("fn record_line("), "output:\n{output}");
    assert!(
        output.contains("pub struct CallerInfo"),
        "output:\n{output}"
    );
    assert!(
        output.contains("pub struct DemoRequest"),
        "output:\n{output}"
    );
    assert!(
        output.contains("pub struct DemoResponse"),
        "output:\n{output}"
    );
    assert!(output.contains("pub struct EventLine"), "output:\n{output}");
    assert!(output.contains("pub fn format_event"), "output:\n{output}");
    assert!(!output.contains("grunt_guest::serde"), "output:\n{output}");
    assert!(!output.contains("Serialize"), "output:\n{output}");
    assert!(!output.contains("Deserialize"), "output:\n{output}");
    assert!(!output.contains("`serde`"), "output:\n{output}");
    assert!(
        !output.contains("pub fn format_ticket"),
        "output:\n{output}"
    );
    assert!(!output.contains("internal_state_len"), "output:\n{output}");
}
