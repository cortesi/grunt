//! Diagnostic normalization integration tests.

mod common;

use tempfile::tempdir;

use grunt::{CompileReport, Grunt, GruntError};

async fn compile_error_report(source: String) -> CompileReport {
    let root = tempdir().expect("tempdir");
    let grunt = Grunt::new(common::test_config(root.path().to_path_buf()))
        .await
        .expect("new grunt");
    match grunt.prepare(source).await {
        Err(GruntError::CompileError(report)) => report,
        Err(err) => panic!("expected compile error, got {err}"),
        Ok(_) => panic!("expected compile error"),
    }
}

#[tokio::test]
async fn type_mismatch_has_e0308() {
    let source = common::script(
        r#"
#[grunt_guest::main]
fn execute() -> Result<(), String> {
    let _x: String = 42;
    Ok(())
}
"#,
    );
    let report = compile_error_report(source).await;
    let json = report.to_json();
    assert!(json.contains("\"schema_version\": 1"));
    assert!(json.contains("\"status\": \"compile_error\""));
    assert!(json.contains("E0308"), "json:\n{json}");
}

#[tokio::test]
async fn missing_field_is_reported() {
    let source = common::script(
        r#"
struct Foo {
    a: u32,
    b: u32,
}

#[grunt_guest::main]
fn execute() -> Result<(), String> {
    let _ = Foo { a: 1 };
    Ok(())
}
"#,
    );
    let report = compile_error_report(source).await;
    assert!(
        report
            .diagnostics
            .iter()
            .any(|diag| diag.message.to_lowercase().contains("missing field")),
        "report json:\n{}",
        report.to_json()
    );
}

#[tokio::test]
async fn unknown_macro_is_reported() {
    let source = common::script(
        r#"
#[grunt_guest::main]
fn execute() -> Result<(), String> {
    totally_unknown!();
    Ok(())
}
"#,
    );
    let report = compile_error_report(source).await;
    assert!(
        report
            .diagnostics
            .iter()
            .any(|diag| diag.message.to_lowercase().contains("macro")),
        "report json:\n{}",
        report.to_json()
    );
}

#[tokio::test]
async fn warning_only_compile_surfaces_warnings() {
    let root = tempdir().expect("tempdir");
    let grunt = Grunt::new(common::test_config(root.path().to_path_buf()))
        .await
        .expect("new grunt");
    let source = common::script(
        r#"
#[grunt_guest::main]
fn execute() -> Result<(), String> {
    let unused = 42;
    Ok(())
}
"#,
    );
    let compiled = grunt.prepare(source).await.expect("compile success");
    let warnings = compiled.warnings;
    assert!(!warnings.is_empty(), "expected warnings");
    assert!(
        warnings
            .iter()
            .all(|diag| matches!(diag.level, grunt::DiagnosticLevel::Warning)),
        "warnings: {warnings:?}"
    );
}
