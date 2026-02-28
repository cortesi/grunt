//! Library quick-start example used in README snippets.

// snips-start: library_quick_start
use std::{path::PathBuf, time::Duration};

use grunt::{Config, Grunt, TemplateSpec, WasiPolicy};

#[tokio::main]
async fn main() -> Result<(), grunt::Error> {
    let mut config = Config::new(
        PathBuf::from("./grunt_data"),
        TemplateSpec::default(),
        Box::new(()),
    );
    config.wasi_policy = WasiPolicy::deny_all();
    config.execution_timeout = Duration::from_secs(5);

    let grunt = Grunt::new(config).await?;

    let source = r#"
use prelude::*;

#[grunt_guest::main]
fn execute(req: u32) -> Result<u32, String> {
    Ok(req * 2)
}
"#;

    let compiled = grunt.prepare(source).await?;
    let prepared = compiled.bind::<u32, u32>();
    let value = prepared.execute(21, ()).await?;
    assert_eq!(value, 42);

    Ok(())
}
// snips-end: library_quick_start
