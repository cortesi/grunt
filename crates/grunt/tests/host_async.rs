//! Async host-call integration tests.

mod common;

use tempfile::tempdir;

use grunt::{Grunt, HostApi, HostRegistry};

#[derive(Debug, Default)]
struct HostState {
    calls: u32,
}

#[derive(Debug, Default)]
struct AsyncHostApi;

impl HostApi<HostState> for AsyncHostApi {
    fn register(
        &self,
        registry: &mut HostRegistry<HostState>,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        registry.register_script_entrypoint(None, "u32", "String");
        grunt::register_host_fn!(
            registry,
            "fetch_value",
            |state: &mut HostState| async move {
                tokio::task::yield_now().await;
                state.calls += 1;
                Ok::<u32, String>(42)
            }
        );
        Ok(())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn async_host_call_roundtrip() {
    let root = tempdir().expect("tempdir");
    let config = common::test_config_with_host(root.path().to_path_buf(), Box::new(AsyncHostApi));
    let grunt = Grunt::new(config).await.expect("new grunt");

    let source = common::script(
        r#"
grunt_guest::declare_host_fns! {
    fn fetch_value() -> Result<u32, String>;
}

#[grunt_guest::main]
fn execute() -> Result<u32, String> {
    fetch_value()
}
"#,
    );

    let compiled = grunt.prepare(source).await.expect("prepare");
    let prepared = compiled.bind::<(), u32>();
    let result = prepared
        .execute((), HostState::default())
        .await
        .expect("execute");
    assert_eq!(result, 42);
}
