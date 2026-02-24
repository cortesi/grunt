//! Execution flow for prepared scripts.

use std::sync::Arc;
use std::time::Duration;
use std::time::Instant;

use wasmtime::StoreContextMut;
use wasmtime::component::Linker;
use wasmtime_wasi::p2::add_to_linker_async;

use crate::codex;
use crate::config::WasiPolicy;
use crate::error::GruntError;
use crate::forge::cache::ArtifactCache;
use crate::host::HostRegistry;
use crate::vault::cache::ComponentCache;
use crate::vault::engine::EngineRuntime;
use crate::vault::store::{StoreData, build_store};

/// Resolve an `InstancePre` from the component cache, loading from the artifact
/// cache on a miss.
async fn resolve_instance_pre<S>(
    engine_runtime: &EngineRuntime,
    component_cache: &ComponentCache<S>,
    artifact_cache: &ArtifactCache,
    linker: Arc<Linker<StoreData<S>>>,
    script_id: [u8; 32],
) -> Result<Arc<wasmtime::component::InstancePre<StoreData<S>>>, GruntError>
where
    S: Send + Sync + 'static,
{
    if let Some(c) = component_cache.get(&script_id) {
        return Ok(c);
    }

    let cache = artifact_cache.clone();
    let lookup_result = tokio::task::spawn_blocking(move || cache.lookup(script_id))
        .await
        .map_err(|err| GruntError::HostError(anyhow::anyhow!("spawn_blocking failed: {err}")))?;

    let Some((component_bytes, _warnings)) = lookup_result? else {
        return Err(GruntError::HostError(anyhow::anyhow!(
            "artifact not found for script {}",
            hex::encode(script_id)
        )));
    };

    component_cache
        .get_or_insert_async(
            script_id,
            engine_runtime.engine().clone(),
            linker,
            component_bytes,
        )
        .await
}

/// Execute a compiled script by id.
pub async fn execute_component<S, Req, Res>(
    engine_runtime: &EngineRuntime,
    component_cache: &ComponentCache<S>,
    artifact_cache: &ArtifactCache,
    linker: Arc<Linker<StoreData<S>>>,
    registry: Arc<HostRegistry<S>>,
    script_id: [u8; 32],
    req: Req,
    host_state: S,
    wasi_policy: &WasiPolicy,
    execution_timeout: Duration,
    max_memory_bytes: usize,
    max_table_elements: u32,
    epoch_interval: Duration,
) -> Result<Res, GruntError>
where
    S: Send + Sync + 'static,
    Req: serde::Serialize,
    Res: serde::de::DeserializeOwned,
{
    let execute_start = Instant::now();

    let instance_pre = resolve_instance_pre(
        engine_runtime,
        component_cache,
        artifact_cache,
        linker,
        script_id,
    )
    .await?;

    let mut store = build_store(
        engine_runtime.engine(),
        host_state,
        registry,
        wasi_policy,
        max_memory_bytes,
        max_table_elements,
        execution_timeout,
        epoch_interval,
    )?;

    let payload = codex::encode(&req)
        .map_err(|err| GruntError::HostError(anyhow::anyhow!("request encode failed: {err}")))?;

    let instance = instance_pre
        .instantiate_async(&mut store)
        .await
        .map_err(|err| GruntError::HostError(anyhow::anyhow!("instantiation failed: {err}")))?;

    let execute = instance
        .get_typed_func::<(Vec<u8>,), (Result<Vec<u8>, Vec<u8>>,)>(&mut store, "execute")
        .map_err(|err| GruntError::HostError(anyhow::anyhow!("export lookup failed: {err}")))?;

    let call_result = execute.call_async(&mut store, (payload,)).await;

    match call_result {
        Ok((Ok(bytes),)) => {
            let result = codex::decode::<Res>(&bytes).map_err(|err| {
                GruntError::HostError(anyhow::anyhow!("response decode failed: {err}"))
            });
            tracing::info!(
                result = if result.is_ok() { "success" } else { "host_error" },
                duration_ms = execute_start.elapsed().as_millis() as u64,
                script_id = %hex::encode(script_id),
                "grunt.execute.duration_ms"
            );
            result
        }
        Ok((Err(bytes),)) => {
            tracing::info!(
                result = "guest_error",
                duration_ms = execute_start.elapsed().as_millis() as u64,
                script_id = %hex::encode(script_id),
                "grunt.execute.duration_ms"
            );
            Err(GruntError::GuestError(bytes))
        }
        Err(err) => {
            let stderr = String::from_utf8_lossy(&store.data().stderr.contents()).into_owned();
            let message = err.to_string();
            let lower = message.to_lowercase();
            if lower.contains("interrupt") || lower.contains("deadline") {
                tracing::info!(
                    counter_increment = 1_u64,
                    script_id = %hex::encode(script_id),
                    "grunt.execute.timeouts_total"
                );
                tracing::info!(
                    result = "timeout",
                    duration_ms = execute_start.elapsed().as_millis() as u64,
                    script_id = %hex::encode(script_id),
                    "grunt.execute.duration_ms"
                );
                Err(GruntError::Timeout)
            } else {
                tracing::info!(
                    counter_increment = 1_u64,
                    script_id = %hex::encode(script_id),
                    "grunt.execute.traps_total"
                );
                tracing::info!(
                    result = "trap",
                    duration_ms = execute_start.elapsed().as_millis() as u64,
                    script_id = %hex::encode(script_id),
                    "grunt.execute.duration_ms"
                );
                Err(GruntError::Trap {
                    message,
                    captured_stderr: stderr,
                })
            }
        }
    }
}

pub(crate) fn build_linker<S>(
    engine_runtime: &EngineRuntime,
) -> Result<Linker<StoreData<S>>, GruntError>
where
    S: Send + Sync + 'static,
{
    let mut linker = Linker::new(engine_runtime.engine());
    add_to_linker_async(&mut linker)
        .map_err(|err| GruntError::HostError(anyhow::anyhow!("add wasi linker failed: {err}")))?;

    linker
        .instance("grunt:runtime/host")
        .map_err(|err| {
            GruntError::HostError(anyhow::anyhow!("linker host instance failed: {err}"))
        })?
        .func_wrap_async(
            "call",
            move |mut store: StoreContextMut<'_, StoreData<S>>,
                  (name, payload): (String, Vec<u8>)| {
                Box::new(async move {
                    let result = store.data_mut().dispatch_host_call(name, payload).await;
                    Ok((result,))
                })
            },
        )
        .map_err(|err| {
            GruntError::HostError(anyhow::anyhow!("linker call registration failed: {err}"))
        })?;

    Ok(linker)
}
