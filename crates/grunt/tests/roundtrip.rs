//! End-to-end compile and execution tests.

mod common;

use tempfile::tempdir;

use grunt::Grunt;

#[tokio::test]
async fn guest_main_roundtrip() {
    let root = tempdir().expect("tempdir");
    let grunt = Grunt::new(common::test_config(root.path().to_path_buf()))
        .await
        .expect("new grunt");

    let source = common::script(
        r#"
#[grunt_guest::main]
fn execute(req: u32) -> Result<u32, String> {
    Ok(req * 2)
}
"#,
    );

    let compiled = grunt.prepare(source).await.expect("prepare");
    let prepared = compiled.bind::<u32, u32>();
    let response = prepared.execute(21, ()).await.expect("execute");
    assert_eq!(response, 42);
}
