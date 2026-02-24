//! Sandbox and runtime limit tests.

mod common;

use std::time::Duration;

use tempfile::tempdir;

use grunt::{Grunt, GruntError};

async fn run_script(
    source: String,
    timeout: Duration,
    max_memory_bytes: usize,
) -> Result<(), GruntError> {
    let root = tempdir().expect("tempdir");
    let mut config = common::test_config(root.path().to_path_buf());
    config.execution_timeout = timeout;
    config.max_memory_bytes = max_memory_bytes;
    let grunt = Grunt::new(config).await.expect("new grunt");
    let compiled = grunt.prepare(source).await.expect("prepare");
    let prepared = compiled.bind::<(), ()>();
    prepared.execute((), ()).await
}

#[tokio::test]
async fn timeout_script_returns_timeout() {
    let source = common::script(
        r#"
#[grunt_guest::main]
fn execute() -> Result<(), String> {
    loop {
        std::hint::spin_loop();
    }
}
"#,
    );
    let result = run_script(source, Duration::from_millis(200), 32 * 1024 * 1024).await;
    assert!(
        matches!(
            result,
            Err(GruntError::Timeout) | Err(GruntError::Trap { .. })
        ),
        "result: {result:?}"
    );
}

#[tokio::test]
async fn memory_cap_violations_trap() {
    let source = common::script(
        r#"
#[grunt_guest::main]
fn execute() -> Result<(), String> {
    let mut bytes = Vec::<u8>::new();
    bytes.resize(16 * 1024 * 1024, 7);
    Ok(())
}
"#,
    );
    let result = run_script(source, Duration::from_secs(2), 2 * 1024 * 1024).await;
    assert!(
        matches!(
            result,
            Err(GruntError::Trap { .. }) | Err(GruntError::Timeout)
        ),
        "result: {result:?}"
    );
}

#[tokio::test]
async fn guest_error_roundtrip() {
    let root = tempdir().expect("tempdir");
    let grunt = Grunt::new(common::test_config(root.path().to_path_buf()))
        .await
        .expect("new grunt");
    let source = common::script(
        r#"
#[grunt_guest::main]
fn execute() -> Result<(), String> {
    Err("deliberate".to_owned())
}
"#,
    );
    let compiled = grunt.prepare(source).await.expect("prepare");
    let prepared = compiled.bind::<(), ()>();
    let err = prepared.execute((), ()).await.expect_err("guest error");
    let decoded = err
        .as_guest_error::<String>()
        .expect("guest error bytes")
        .expect("decode");
    assert_eq!(decoded, "deliberate");
}

#[tokio::test]
async fn panic_reports_trap_and_message() {
    let source = common::script(
        r#"
#[grunt_guest::main]
fn execute() -> Result<(), String> {
    panic!("oops");
}
"#,
    );
    let result = run_script(source, Duration::from_secs(2), 32 * 1024 * 1024).await;
    match result {
        Err(GruntError::Trap {
            message: _,
            captured_stderr,
        }) => {
            assert!(
                captured_stderr.contains("oops"),
                "stderr: {captured_stderr}"
            );
        }
        other => panic!("expected trap, got {other:?}"),
    }
}

#[tokio::test]
async fn trapped_stderr_is_capped() {
    let source = common::script(
        r#"
#[grunt_guest::main]
fn execute() -> Result<(), String> {
    let payload = "x".repeat(70_000);
    eprintln!("{payload}");
    panic!("force trap");
}
"#,
    );
    let result = run_script(source, Duration::from_secs(2), 32 * 1024 * 1024).await;
    match result {
        Err(GruntError::Trap {
            captured_stderr, ..
        }) => {
            assert_eq!(captured_stderr.len(), 65_536);
        }
        other => panic!("expected trap, got {other:?}"),
    }
}

#[tokio::test]
async fn recursion_traps_in_guest() {
    let source = common::script(
        r#"
fn recurse() -> u64 {
    recurse()
}

#[grunt_guest::main]
fn execute() -> Result<(), String> {
    let _ = recurse();
    Ok(())
}
"#,
    );
    let result = run_script(source, Duration::from_secs(2), 32 * 1024 * 1024).await;
    assert!(
        matches!(
            result,
            Err(GruntError::Trap { .. }) | Err(GruntError::Timeout)
        ),
        "result: {result:?}"
    );
}
