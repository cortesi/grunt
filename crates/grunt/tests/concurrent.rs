//! Concurrency stress tests.

mod common;

use std::sync::Arc;

use tempfile::tempdir;

use grunt::Grunt;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn prepare_many_scripts_concurrently() {
    let root = tempdir().expect("tempdir");
    let grunt = Arc::new(
        Grunt::new(common::test_config(root.path().to_path_buf()))
            .await
            .expect("new grunt"),
    );

    let mut set = tokio::task::JoinSet::new();
    for i in 0..8_u32 {
        let grunt = grunt.clone();
        set.spawn(async move {
            let source = common::script(&format!(
                r#"
#[grunt_guest::main]
fn execute() -> Result<u32, String> {{
    Ok({i})
}}
"#
            ));
            grunt.prepare(source).await.expect("prepare");
        });
    }

    while let Some(result) = set.join_next().await {
        result.expect("task");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn execute_same_prepared_script_concurrently() {
    let root = tempdir().expect("tempdir");
    let grunt = Grunt::new(common::test_config(root.path().to_path_buf()))
        .await
        .expect("new grunt");

    let source = common::script(
        r#"
#[grunt_guest::main]
fn execute(req: u32) -> Result<u32, String> {
    Ok(req + 1)
}
"#,
    );

    let compiled = grunt.prepare(source).await.expect("prepare");
    let prepared = compiled.bind::<u32, u32>();

    let mut set = tokio::task::JoinSet::new();
    for i in 0..4_u32 {
        let prepared = prepared.clone();
        set.spawn(async move { prepared.execute(i, ()).await.expect("execute") });
    }

    let mut results = Vec::new();
    while let Some(result) = set.join_next().await {
        results.push(result.expect("task"));
    }
    results.sort_unstable();
    assert_eq!(results, vec![1, 2, 3, 4]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn interleaved_prepare_and_execute() {
    let root = tempdir().expect("tempdir");
    let grunt = Arc::new(
        Grunt::new(common::test_config(root.path().to_path_buf()))
            .await
            .expect("new grunt"),
    );

    let base = common::script(
        r#"
#[grunt_guest::main]
fn execute(req: u32) -> Result<u32, String> {
    Ok(req * 3)
}
"#,
    );
    let compiled = grunt.prepare(base).await.expect("prepare base");
    let prepared = compiled.bind::<u32, u32>();

    let mut set = tokio::task::JoinSet::new();
    for i in 0..8_u32 {
        if i % 2 == 0 {
            let grunt = grunt.clone();
            set.spawn(async move {
                let src = common::script(&format!(
                    r#"
#[grunt_guest::main]
fn execute() -> Result<u32, String> {{
    Ok({})
}}
"#,
                    i * 10
                ));
                let _ = grunt.prepare(src).await.expect("prepare");
            });
        } else {
            let prepared = prepared.clone();
            set.spawn(async move {
                let value = prepared.execute(i, ()).await.expect("execute");
                assert_eq!(value, i * 3);
            });
        }
    }

    while let Some(result) = set.join_next().await {
        result.expect("task");
    }
}
