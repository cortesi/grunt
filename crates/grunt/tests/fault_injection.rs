//! Fault-injection style integration tests.

mod common;

use std::fs;

use tempfile::tempdir;

use grunt::{Error, Grunt};

#[tokio::test]
async fn cancel_prepare_leaves_no_tmp_artifacts() {
    let root = tempdir().expect("tempdir");
    let grunt = std::sync::Arc::new(
        Grunt::new(common::test_config(root.path().to_path_buf()))
            .await
            .expect("new grunt"),
    );

    let source = common::script(
        r#"
#[grunt_guest::main]
fn execute() -> Result<u64, String> {
    let mut sum = 0_u64;
    for i in 0..2_000_000_u64 {
        sum = sum.wrapping_add(i);
    }
    Ok(sum)
}
"#,
    );

    let grunt_for_task = grunt.clone();
    let handle = tokio::spawn(async move { grunt_for_task.prepare(source).await });
    handle.abort();
    let _ = handle.await;

    let artifacts_root = root.path().join("cache/artifacts");
    if artifacts_root.exists() {
        for entry in walk(&artifacts_root).expect("walk artifacts") {
            assert_ne!(
                entry.extension().and_then(std::ffi::OsStr::to_str),
                Some("tmp"),
            );
        }
    }
}

#[tokio::test]
#[cfg(unix)]
async fn read_only_artifact_dir_returns_host_error() {
    use std::os::unix::fs::PermissionsExt;

    let root = tempdir().expect("tempdir");
    let grunt = Grunt::new(common::test_config(root.path().to_path_buf()))
        .await
        .expect("new grunt");

    let artifacts_dir = root.path().join("cache/artifacts");
    let mut perms = fs::metadata(&artifacts_dir)
        .expect("metadata")
        .permissions();
    perms.set_mode(0o555);
    fs::set_permissions(&artifacts_dir, perms).expect("chmod");

    let source = common::script(
        r#"
#[grunt_guest::main]
fn execute() -> Result<(), String> {
    Ok(())
}
"#,
    );
    let err = grunt
        .prepare(source)
        .await
        .expect_err("expected internal error");
    assert!(matches!(err, Error::Internal(_)), "err: {err}");
}

#[tokio::test]
async fn missing_artifact_file_rebuilds_instead_of_failing() {
    let root = tempdir().expect("tempdir");
    let grunt = Grunt::new(common::test_config(root.path().to_path_buf()))
        .await
        .expect("new grunt");

    let source = common::script(
        r#"
#[grunt_guest::main]
fn execute() -> Result<u32, String> {
    Ok(42)
}
"#,
    );
    let first = grunt.prepare(source.clone()).await.expect("first prepare");
    let script_hex = first.id.to_string();
    let artifact_path = root
        .path()
        .join("cache/artifacts")
        .join(&script_hex[..2])
        .join(format!("{script_hex}.wasm"));
    assert!(
        artifact_path.exists(),
        "expected artifact at {}",
        artifact_path.display()
    );

    fs::remove_file(&artifact_path).expect("remove artifact");
    assert!(!artifact_path.exists(), "artifact should be removed");

    let second = grunt.prepare(source).await.expect("second prepare");
    assert_eq!(second.id, first.id);
    assert!(artifact_path.exists(), "artifact should be rebuilt");
}

#[tokio::test]
async fn stderr_truncates_to_64k() {
    let root = tempdir().expect("tempdir");
    let grunt = Grunt::new(common::test_config(root.path().to_path_buf()))
        .await
        .expect("new grunt");

    let source = common::script(
        r#"
#[grunt_guest::main]
fn execute() -> Result<(), String> {
    let payload = "x".repeat(65_537);
    eprintln!("{payload}");
    panic!("boom");
}
"#,
    );
    let compiled = grunt.prepare(source).await.expect("prepare");
    let prepared = compiled.bind::<(), ()>();
    let err = prepared.execute((), ()).await.expect_err("expected trap");
    match err {
        Error::Trap {
            captured_stderr, ..
        } => assert_eq!(captured_stderr.len(), 65_536),
        other => panic!("expected trap, got {other:?}"),
    }
}

#[tokio::test]
async fn recursion_trap_does_not_break_next_execution() {
    let root = tempdir().expect("tempdir");
    let grunt = Grunt::new(common::test_config(root.path().to_path_buf()))
        .await
        .expect("new grunt");

    let recurse_source = common::script(
        r#"
fn recurse() -> u64 { recurse() }

#[grunt_guest::main]
fn execute() -> Result<(), String> {
    let _ = recurse();
    Ok(())
}
"#,
    );
    let recurse_compiled = grunt
        .prepare(recurse_source)
        .await
        .expect("prepare recurse");
    let recurse_prepared = recurse_compiled.bind::<(), ()>();
    let _ = recurse_prepared.execute((), ()).await;

    let ok_source = common::script(
        r#"
#[grunt_guest::main]
fn execute() -> Result<u32, String> {
    Ok(7)
}
"#,
    );
    let ok_compiled = grunt.prepare(ok_source).await.expect("prepare ok");
    let ok_prepared = ok_compiled.bind::<(), u32>();
    let value = ok_prepared.execute((), ()).await.expect("execute ok");
    assert_eq!(value, 7);
}

fn walk(root: &std::path::Path) -> std::io::Result<Vec<std::path::PathBuf>> {
    let mut out = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            out.extend(walk(&path)?);
        } else {
            out.push(path);
        }
    }
    Ok(out)
}
