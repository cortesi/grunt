//! Per-call store construction and limits.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Mutex;
use wasmtime::component::ResourceTable;
use wasmtime::{Engine, ResourceLimiter, Store};
use wasmtime_wasi::p2::pipe::MemoryOutputPipe;
use wasmtime_wasi::{DirPerms, FilePerms, WasiCtx, WasiCtxBuilder, WasiCtxView, WasiView};

use crate::config::WasiPolicy;
use crate::error::GruntError;
use crate::host::HostRegistry;

/// Resource limiter implementation.
#[derive(Debug, Clone)]
pub struct GruntResourceLimiter {
    /// Maximum memory in bytes.
    pub max_memory_bytes: usize,
    /// Maximum table elements.
    pub max_table_elements: u32,
}

impl ResourceLimiter for GruntResourceLimiter {
    fn memory_growing(
        &mut self,
        _current: usize,
        desired: usize,
        _maximum: Option<usize>,
    ) -> anyhow::Result<bool> {
        Ok(desired <= self.max_memory_bytes)
    }

    fn table_growing(
        &mut self,
        _current: usize,
        desired: usize,
        _maximum: Option<usize>,
    ) -> anyhow::Result<bool> {
        Ok(desired <= self.max_table_elements as usize)
    }

    fn instances(&self) -> usize {
        8
    }

    fn memories(&self) -> usize {
        1
    }

    fn tables(&self) -> usize {
        8
    }
}

/// Per-call store data.
pub struct StoreData<S> {
    /// Integrator host state.
    pub host_state: Arc<Mutex<S>>,
    /// Host function registry.
    pub registry: Arc<HostRegistry<S>>,
    /// WASI context.
    pub wasi: WasiCtx,
    /// Component resource table.
    pub table: ResourceTable,
    /// Captured stdout.
    pub stdout: MemoryOutputPipe,
    /// Captured stderr.
    pub stderr: MemoryOutputPipe,
    /// Resource limiter.
    pub limiter: GruntResourceLimiter,
}

impl<S> std::fmt::Debug for StoreData<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoreData").finish_non_exhaustive()
    }
}

impl<S: Send> WasiView for StoreData<S> {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.wasi,
            table: &mut self.table,
        }
    }
}

impl<S: Send + 'static> StoreData<S> {
    /// Dispatch host call through the registry.
    pub async fn dispatch_host_call(
        &mut self,
        name: String,
        payload: Vec<u8>,
    ) -> Result<Vec<u8>, Vec<u8>> {
        self.registry
            .dispatch(&name, &payload, self.host_state.clone())
            .await
    }
}

/// Build a store with limits and WASI policy.
pub fn build_store<S>(
    engine: &Engine,
    host_state: S,
    registry: Arc<HostRegistry<S>>,
    wasi_policy: &WasiPolicy,
    max_memory_bytes: usize,
    execution_timeout: Duration,
    epoch_interval: Duration,
) -> Result<Store<StoreData<S>>, GruntError>
where
    S: Send + Sync + 'static,
{
    let stdout = MemoryOutputPipe::new(64 * 1024);
    let stderr = MemoryOutputPipe::new(64 * 1024);

    let mut builder = WasiCtxBuilder::new();
    builder.stdout(stdout.clone()).stderr(stderr.clone());

    for (key, value) in wasi_policy.env() {
        builder.env(key, value);
    }

    for path in wasi_policy.readonly_preopens() {
        builder
            .preopened_dir(path, "/", DirPerms::READ, FilePerms::READ)
            .map_err(|err| {
                GruntError::HostError(anyhow::anyhow!(
                    "failed to preopen path {}: {err}",
                    path.display()
                ))
            })?;
    }

    let _ = wasi_policy.clocks_enabled();
    let _ = wasi_policy.random_enabled();

    let wasi = builder.build();

    let mut store = Store::new(
        engine,
        StoreData {
            host_state: Arc::new(Mutex::new(host_state)),
            registry,
            wasi,
            table: ResourceTable::new(),
            stdout,
            stderr,
            limiter: GruntResourceLimiter {
                max_memory_bytes,
                max_table_elements: 10_000,
            },
        },
    );

    store.limiter(|state| &mut state.limiter);

    let interval_nanos = epoch_interval.as_nanos().max(1);
    let timeout_nanos = execution_timeout.as_nanos().max(1);
    let mut epochs = (timeout_nanos / interval_nanos) as u64;
    if timeout_nanos % interval_nanos != 0 {
        epochs += 1;
    }
    epochs = epochs.max(1);

    store.set_epoch_deadline(epochs);
    store.epoch_deadline_trap();

    Ok(store)
}
