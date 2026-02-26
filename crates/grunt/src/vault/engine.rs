//! Wasmtime engine lifecycle.

use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};
use std::thread;
use std::time::Duration;

use wasmtime::{Cache, CacheConfig, Config, Engine};

use crate::error::Error;

/// Engine runtime with epoch ticker.
#[derive(Debug)]
pub struct EngineRuntime {
    engine: Engine,
    stop: Arc<(Mutex<bool>, Condvar)>,
    #[allow(dead_code)]
    epoch_counter: Arc<AtomicU64>,
    ticker: Option<thread::JoinHandle<()>>,
}

impl EngineRuntime {
    /// Create a configured engine runtime.
    pub fn new(
        root_dir: &Path,
        epoch_interval: Duration,
        wasmtime_cache_max_bytes: u64,
    ) -> Result<Self, Error> {
        let mut config = Config::new();
        config.async_support(true);
        config.wasm_component_model(true);
        config.epoch_interruption(true);

        let cache_dir = root_dir.join("cache").join("wasmtime");
        fs::create_dir_all(&cache_dir).map_err(|err| {
            Error::internal(format!(
                "failed to create wasmtime cache dir {}: {err}",
                cache_dir.display()
            ))
        })?;
        let cache_dir = cache_dir.canonicalize().map_err(|err| {
            Error::internal(format!(
                "failed to canonicalize wasmtime cache dir {}: {err}",
                cache_dir.display()
            ))
        })?;

        let mut cache_config = CacheConfig::new();
        cache_config
            .with_directory(cache_dir)
            .with_files_total_size_soft_limit(wasmtime_cache_max_bytes);
        let cache = Cache::new(cache_config)
            .map_err(|err| Error::internal(format!("cache init failed: {err}")))?;
        config.cache(Some(cache));

        let engine = Engine::new(&config)
            .map_err(|err| Error::internal(format!("engine init failed: {err}")))?;

        let stop = Arc::new((Mutex::new(false), Condvar::new()));
        let epoch_counter = Arc::new(AtomicU64::new(0));

        let thread_engine = engine.clone();
        let thread_stop = stop.clone();
        let thread_counter = epoch_counter.clone();
        let ticker = thread::Builder::new()
            .name("grunt-epoch-ticker".to_owned())
            .spawn(move || {
                let (lock, cvar) = &*thread_stop;
                let mut stop_flag = lock.lock().unwrap();
                while !*stop_flag {
                    let result = cvar.wait_timeout(stop_flag, epoch_interval).unwrap();
                    stop_flag = result.0;
                    if result.1.timed_out() {
                        thread_engine.increment_epoch();
                        thread_counter.fetch_add(1, Ordering::Relaxed);
                    }
                }
            })
            .map_err(|err| Error::internal(format!("failed to spawn ticker: {err}")))?;

        Ok(Self {
            engine,
            stop,
            epoch_counter,
            ticker: Some(ticker),
        })
    }

    /// Shared engine reference.
    pub fn engine(&self) -> &Engine {
        &self.engine
    }

    /// Number of ticker increments observed.
    #[allow(dead_code)]
    pub fn epoch_count(&self) -> u64 {
        self.epoch_counter.load(Ordering::Relaxed)
    }
}

impl Drop for EngineRuntime {
    fn drop(&mut self) {
        {
            let (lock, cvar) = &*self.stop;
            if let Ok(mut stop_flag) = lock.lock() {
                *stop_flag = true;
                cvar.notify_one();
            }
        }
        if let Some(join) = self.ticker.take() {
            let _ = join.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::thread;
    use std::time::Duration;

    use tempfile::tempdir;

    use super::EngineRuntime;

    #[test]
    fn ticker_advances() {
        let root = tempdir().expect("tempdir");
        let engine = EngineRuntime::new(root.path(), Duration::from_millis(10), 16 * 1024 * 1024)
            .expect("engine");
        thread::sleep(Duration::from_millis(50));
        assert!(engine.epoch_count() >= 1);
    }
}
