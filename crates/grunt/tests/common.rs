//! Shared helpers for integration tests.
#![allow(dead_code)]
#![allow(missing_docs)]

use std::path::PathBuf;
use std::time::Duration;

use grunt::{Config, HostApi, TemplateSpec, WasiPolicy};

pub fn test_config_with_host<S: Send + Sync + 'static>(
    root_dir: PathBuf,
    host: Box<dyn HostApi<S>>,
) -> Config<S> {
    let mut config = Config::new(root_dir, TemplateSpec::default(), host);
    config.skip_warmup = true;
    config.execution_timeout = Duration::from_secs(2);
    config.max_memory_bytes = 32 * 1024 * 1024;
    config.max_concurrent_builds = 4;
    config.wasi_policy = WasiPolicy::deny_all();
    config
}

pub fn test_config(root_dir: PathBuf) -> Config<()> {
    test_config_with_host(root_dir, Box::new(()))
}

pub fn script(body: &str) -> String {
    format!("use prelude::*;\n\n{body}\n")
}
