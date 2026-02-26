//! Host function registry and integration trait.

use std::collections::HashMap;
use std::future::Future;
use std::marker::PhantomData;
use std::pin::Pin;
use std::sync::Arc;

use tokio::sync::Mutex;

use crate::codex;

type HostFuture =
    Pin<Box<dyn Future<Output = Result<codex::Bytes, codex::Bytes>> + Send + 'static>>;

trait HostHandler<S>: Send + Sync {
    fn call(&self, state: Arc<Mutex<S>>, payload: Vec<u8>) -> HostFuture;
}

struct TypedHandler<S, F, A, R, E> {
    handler: Arc<F>,
    _phantom: PhantomData<fn(S, A) -> Result<R, E>>,
}

impl<S, F, A, R, E> HostHandler<S> for TypedHandler<S, F, A, R, E>
where
    S: Send + 'static,
    F: Fn(Arc<Mutex<S>>, A) -> Pin<Box<dyn Future<Output = Result<R, E>> + Send + 'static>>
        + Send
        + Sync
        + 'static,
    A: serde::de::DeserializeOwned + Send + 'static,
    R: serde::Serialize + Send + 'static,
    E: serde::Serialize + Send + 'static,
{
    fn call(&self, state: Arc<Mutex<S>>, payload: Vec<u8>) -> HostFuture {
        let handler = self.handler.clone();
        Box::pin(async move {
            let args: A = match codex::decode(&payload) {
                Ok(args) => args,
                Err(err) => return Err(encode_fallback(&format!("decode error: {err}"))),
            };

            match (handler)(state, args).await {
                Ok(value) => match codex::encode(&value) {
                    Ok(bytes) => Ok(bytes),
                    Err(err) => Err(encode_fallback(&format!("encode ok error: {err}"))),
                },
                Err(value) => match codex::encode(&value) {
                    Ok(bytes) => Err(bytes),
                    Err(err) => Err(encode_fallback(&format!("encode err error: {err}"))),
                },
            }
        })
    }
}

fn encode_fallback(message: &str) -> codex::Bytes {
    codex::encode(&message.to_owned()).unwrap_or_else(|_| message.as_bytes().to_vec())
}

/// Integrator extension trait for host registration.
pub trait HostApi<S>: Send + Sync {
    /// Register host functions in the provided registry.
    fn register(
        &self,
        registry: &mut HostRegistry<S>,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>>;

    /// Documentation for host functions exposed to scripts.
    ///
    /// Return a string describing the host functions available to scripts. The recommended
    /// format is a set of `fn` declarations with optional doc comments:
    ///
    /// ```text
    /// /// Fetch a user by ID. Returns the user or an error message.
    /// fn get_user(id: u64) -> Result<User, String>;
    /// ```
    ///
    /// A `declare_host_fns! { ... }` wrapper is also accepted and normalized automatically.
    /// Mark declarations with `#[doc(hidden)]` to keep them out of generated docs when
    /// wrappers in helper modules should be the only surfaced API.
    fn api_docs(&self) -> Option<String> {
        None
    }
}

/// Dynamic host function registry.
pub struct HostRegistry<S> {
    handlers: HashMap<String, Arc<dyn HostHandler<S>>>,
}

impl<S> std::fmt::Debug for HostRegistry<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostRegistry")
            .field("handler_count", &self.handlers.len())
            .finish()
    }
}

impl<S> Default for HostRegistry<S> {
    fn default() -> Self {
        Self {
            handlers: HashMap::new(),
        }
    }
}

impl<S> HostRegistry<S>
where
    S: Send + 'static,
{
    /// Create an empty host registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a typed host handler.
    pub fn register_typed<A, R, E, F>(&mut self, name: impl Into<String>, handler: F)
    where
        F: Fn(Arc<Mutex<S>>, A) -> Pin<Box<dyn Future<Output = Result<R, E>> + Send + 'static>>
            + Send
            + Sync
            + 'static,
        A: serde::de::DeserializeOwned + Send + 'static,
        R: serde::Serialize + Send + 'static,
        E: serde::Serialize + Send + 'static,
    {
        let handler = TypedHandler::<S, F, A, R, E> {
            handler: Arc::new(handler),
            _phantom: PhantomData,
        };
        self.handlers.insert(name.into(), Arc::new(handler));
    }

    /// Dispatch a host call by name.
    pub(crate) async fn dispatch(
        &self,
        name: &str,
        payload: &[u8],
        state: Arc<Mutex<S>>,
    ) -> Result<codex::Bytes, codex::Bytes> {
        let Some(handler) = self.handlers.get(name) else {
            return Err(encode_fallback("unknown host function"));
        };

        handler.call(state, payload.to_vec()).await
    }

    /// Return the number of registered handlers.
    pub fn len(&self) -> usize {
        self.handlers.len()
    }

    /// Return true when no handlers are registered.
    pub fn is_empty(&self) -> bool {
        self.handlers.is_empty()
    }
}

impl<S: Send + Sync + 'static> HostApi<S> for () {
    fn register(
        &self,
        _: &mut HostRegistry<S>,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        Ok(())
    }
}

/// Register a typed host function handler.
#[macro_export]
macro_rules! register_host_fn {
    ($reg:expr, $name:expr, |$state:ident : &mut $state_ty:ty $(, $arg:ident : $arg_ty:ty )*| async move $body:block) => {{
        let __handler = move |__state: ::std::sync::Arc<::tokio::sync::Mutex<$state_ty>>, __args: ($($arg_ty,)*)|
            -> ::std::pin::Pin<Box<dyn ::std::future::Future<Output = _> + Send>>
        {
            let ($($arg,)*) = __args;
            Box::pin(async move {
                let mut __guard = __state.lock().await;
                let $state: &mut $state_ty = &mut *__guard;
                $body
            })
        };
        $reg.register_typed($name, __handler);
    }};
    ($reg:expr, $name:expr, |$state:ident : &mut $state_ty:ty $(, $arg:ident : $arg_ty:ty )*| $body:expr) => {{
        let __handler = move |__state: ::std::sync::Arc<::tokio::sync::Mutex<$state_ty>>, __args: ($($arg_ty,)*)|
            -> ::std::pin::Pin<Box<dyn ::std::future::Future<Output = _> + Send>>
        {
            let ($($arg,)*) = __args;
            Box::pin(async move {
                let mut __guard = __state.lock().await;
                let $state: &mut $state_ty = &mut *__guard;
                $body
            })
        };
        $reg.register_typed($name, __handler);
    }};
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    #[tokio::test]
    async fn dispatch_roundtrip() {
        let mut registry = HostRegistry::<u64>::new();
        crate::register_host_fn!(registry, "add", |state: &mut u64, n: u64| async move {
            *state += n;
            Ok::<u64, String>(*state)
        });

        let payload = codex::encode(&(5_u64,)).expect("encode");
        let state = Arc::new(Mutex::new(10_u64));
        let bytes = registry
            .dispatch("add", &payload, state.clone())
            .await
            .expect("ok bytes");
        let value: u64 = codex::decode(&bytes).expect("decode");
        assert_eq!(value, 15);
        assert_eq!(*state.lock().await, 15);
    }

    #[test]
    fn noop_host_api_object_safe() {
        let _: Box<dyn HostApi<()>> = Box::new(());
    }

    #[test]
    fn host_api_docs_default_is_none() {
        let api: Box<dyn HostApi<()>> = Box::new(());
        assert!(api.api_docs().is_none());
    }

    struct DocHostApi;
    impl HostApi<()> for DocHostApi {
        fn register(
            &self,
            _: &mut HostRegistry<()>,
        ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
            Ok(())
        }
        fn api_docs(&self) -> Option<String> {
            Some("grunt_guest::declare_host_fns! { fn ping() -> Result<(), String>; }".into())
        }
    }

    #[test]
    fn host_api_docs_can_be_overridden() {
        let api: Box<dyn HostApi<()>> = Box::new(DocHostApi);
        assert!(api.api_docs().is_some());
    }
}
