//! In-memory component cache.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use wasmtime::Engine;
use wasmtime::component::Component;

use crate::error::GruntError;

/// Shared in-memory component cache.
#[derive(Default, Clone)]
pub struct ComponentCache {
    inner: Arc<Mutex<HashMap<[u8; 32], Arc<Component>>>>,
}

impl std::fmt::Debug for ComponentCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let len = self.inner.lock().map_or(0, |cache| cache.len());
        f.debug_struct("ComponentCache")
            .field("entries", &len)
            .finish()
    }
}

impl ComponentCache {
    /// Retrieve a compiled component from cache if it exists.
    pub fn get(&self, key: &[u8; 32]) -> Option<Arc<Component>> {
        self.inner.lock().expect("cache lock").get(key).cloned()
    }

    /// Load a component from cache or create it from bytes asynchronously.
    pub async fn get_or_insert_async(
        &self,
        key: [u8; 32],
        engine: Engine,
        bytes: Vec<u8>,
    ) -> Result<Arc<Component>, GruntError> {
        if let Some(existing) = self.inner.lock().expect("cache lock").get(&key) {
            return Ok(existing.clone());
        }

        let inner = self.inner.clone();
        tokio::task::spawn_blocking(move || {
            let component = Arc::new(Component::new(&engine, &bytes).map_err(|err| {
                GruntError::HostError(anyhow::anyhow!("failed to deserialize component: {err}"))
            })?);
            inner
                .lock()
                .expect("cache lock")
                .insert(key, component.clone());
            Ok(component)
        })
        .await
        .map_err(|err| GruntError::HostError(anyhow::anyhow!("spawn_blocking failed: {err}")))?
    }

    /// Drop one component from in-memory cache.
    pub fn remove(&self, key: &[u8; 32]) {
        let _ = self.inner.lock().expect("cache lock").remove(key);
    }

    /// Clear in-memory cache.
    pub fn clear(&self) {
        self.inner.lock().expect("cache lock").clear();
    }
}
