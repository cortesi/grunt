//! In-memory component cache.

use std::sync::{Arc, Mutex};

use indexmap::IndexMap;
use wasmtime::Engine;
use wasmtime::component::{Component, InstancePre, Linker};

use crate::error::GruntError;
use crate::vault::store::StoreData;

/// Shared in-memory component cache.
#[derive(Clone)]
pub struct ComponentCache<S: Send + Sync + 'static> {
    inner: Arc<Mutex<IndexMap<[u8; 32], Arc<InstancePre<StoreData<S>>>>>>,
    max_entries: usize,
}

impl<S: Send + Sync + 'static> ComponentCache<S> {
    /// Create a new cache bounded to `max_entries` entries.
    pub fn new(max_entries: usize) -> Self {
        assert!(max_entries > 0, "max_entries must be at least 1");
        Self {
            inner: Arc::new(Mutex::new(IndexMap::new())),
            max_entries,
        }
    }
}

impl<S: Send + Sync + 'static> Default for ComponentCache<S> {
    fn default() -> Self {
        Self::new(256)
    }
}

impl<S: Send + Sync + 'static> std::fmt::Debug for ComponentCache<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let len = self.inner.lock().map_or(0, |cache| cache.len());
        f.debug_struct("ComponentCache")
            .field("entries", &len)
            .finish()
    }
}

impl<S: Send + Sync + 'static> ComponentCache<S> {
    /// Retrieve a compiled component from cache if it exists.
    pub fn get(&self, key: &[u8; 32]) -> Option<Arc<InstancePre<StoreData<S>>>> {
        self.inner.lock().expect("cache lock").get(key).cloned()
    }

    /// Load a component from cache or create it from bytes asynchronously.
    pub async fn get_or_insert_async(
        &self,
        key: [u8; 32],
        engine: Engine,
        linker: Arc<Linker<StoreData<S>>>,
        bytes: Vec<u8>,
    ) -> Result<Arc<InstancePre<StoreData<S>>>, GruntError> {
        if let Some(existing) = self.inner.lock().expect("cache lock").get(&key) {
            return Ok(existing.clone());
        }

        let inner = self.inner.clone();
        let max_entries = self.max_entries;
        tokio::task::spawn_blocking(move || {
            let component = Component::new(&engine, &bytes).map_err(|err| {
                GruntError::HostError(anyhow::anyhow!("failed to deserialize component: {err}"))
            })?;
            let instance_pre = Arc::new(linker.instantiate_pre(&component).map_err(|err| {
                GruntError::HostError(anyhow::anyhow!(
                    "failed to pre-instantiate component: {err}"
                ))
            })?);
            let mut cache = inner.lock().expect("cache lock");
            if cache.len() >= max_entries {
                cache.shift_remove_index(0);
            }
            cache.insert(key, instance_pre.clone());
            Ok(instance_pre)
        })
        .await
        .map_err(|err| GruntError::HostError(anyhow::anyhow!("spawn_blocking failed: {err}")))?
    }

    /// Drop one component from in-memory cache.
    pub fn remove(&self, key: &[u8; 32]) {
        let _ = self.inner.lock().expect("cache lock").shift_remove(key);
    }
}
