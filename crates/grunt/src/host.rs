//! Host function registry and integration trait.

use std::collections::HashMap;
use std::future::Future;
use std::marker::PhantomData;
use std::pin::Pin;
use std::sync::Arc;

use syn::{Expr, Lit, Meta};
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
}

#[derive(Debug, Clone)]
struct HostFunctionDocArg {
    name: String,
    ty: String,
}

#[derive(Debug, Clone)]
struct HostFunctionDoc {
    name: String,
    args: Vec<HostFunctionDocArg>,
    ok_type: String,
    err_type: String,
    doc_lines: Vec<String>,
    hidden: bool,
}

#[derive(Debug, Clone)]
struct ScriptEntrypointDoc {
    input: Option<String>,
    output: String,
    error: String,
}

impl ScriptEntrypointDoc {
    fn render_contract(&self) -> String {
        let signature = match &self.input {
            Some(input_type) => format!(
                "#[main]\nfn execute(input: {input_type}) -> Result<{}, {}> {{",
                self.output, self.error
            ),
            None => format!(
                "#[main]\nfn execute() -> Result<{}, {}> {{",
                self.output, self.error
            ),
        };

        format!(
            r#"// Required entrypoint:
{signature}
    // ...
}}
//
// Rules:
// - Function name must be `execute`.
// - Signature must match this contract exactly.
// - Any custom execute input/output/error types must be exported by `use prelude::*;`."#
        )
    }
}

impl HostFunctionDoc {
    fn signature(&self) -> String {
        let args = self
            .args
            .iter()
            .map(|arg| format!("{}: {}", arg.name, arg.ty))
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "fn {}({args}) -> Result<{}, {}>;",
            self.name, self.ok_type, self.err_type
        )
    }

    fn render_with_docs(&self) -> String {
        let mut out = String::new();
        for line in &self.doc_lines {
            out.push_str("/// ");
            out.push_str(line.trim());
            out.push('\n');
        }
        out.push_str(&self.signature());
        out
    }
}

/// Dynamic host function registry.
pub struct HostRegistry<S> {
    handlers: HashMap<String, Arc<dyn HostHandler<S>>>,
    docs: HashMap<String, HostFunctionDoc>,
    script_entrypoint: Option<ScriptEntrypointDoc>,
}

impl<S> std::fmt::Debug for HostRegistry<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostRegistry")
            .field("handler_count", &self.handlers.len())
            .field("doc_count", &self.docs.len())
            .field("has_script_entrypoint", &self.script_entrypoint.is_some())
            .finish()
    }
}

impl<S> Default for HostRegistry<S> {
    fn default() -> Self {
        Self {
            handlers: HashMap::new(),
            docs: HashMap::new(),
            script_entrypoint: None,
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

    /// Macro plumbing for [`register_host_fn!`](crate::register_host_fn).
    ///
    /// Prefer [`register_host_fn!`](crate::register_host_fn) for host registration.
    #[doc(hidden)]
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
        let args = tuple_argument_types::<A>()
            .into_iter()
            .enumerate()
            .map(|(index, ty)| (format!("arg{}", index + 1), ty))
            .collect::<Vec<_>>();
        self.register_typed_documented(name, args, Vec::new(), handler);
    }

    /// Macro plumbing for [`register_host_fn!`](crate::register_host_fn).
    ///
    /// Prefer [`register_host_fn!`](crate::register_host_fn) for host registration.
    #[doc(hidden)]
    pub fn register_typed_documented<A, R, E, F>(
        &mut self,
        name: impl Into<String>,
        args: Vec<(String, String)>,
        attrs: Vec<String>,
        handler: F,
    ) where
        F: Fn(Arc<Mutex<S>>, A) -> Pin<Box<dyn Future<Output = Result<R, E>> + Send + 'static>>
            + Send
            + Sync
            + 'static,
        A: serde::de::DeserializeOwned + Send + 'static,
        R: serde::Serialize + Send + 'static,
        E: serde::Serialize + Send + 'static,
    {
        let name = name.into();
        let handler = TypedHandler::<S, F, A, R, E> {
            handler: Arc::new(handler),
            _phantom: PhantomData,
        };
        self.handlers.insert(name.clone(), Arc::new(handler));

        let (doc_lines, hidden) = parse_doc_attrs(&attrs);
        let args = args
            .into_iter()
            .map(|(arg_name, arg_ty)| HostFunctionDocArg {
                name: arg_name,
                ty: normalize_type_name(&arg_ty),
            })
            .collect::<Vec<_>>();
        self.docs.insert(
            name.clone(),
            HostFunctionDoc {
                name,
                args,
                ok_type: normalize_type_name(std::any::type_name::<R>()),
                err_type: normalize_type_name(std::any::type_name::<E>()),
                doc_lines,
                hidden,
            },
        );
    }

    /// Register the `execute` function contract using script-facing type names.
    ///
    /// Any custom type names used here must be exported by the integrator prelude so
    /// scripts can resolve them through `use prelude::*;`.
    pub fn register_script_entrypoint(
        &mut self,
        input_type: Option<&str>,
        output_type: &str,
        error_type: &str,
    ) {
        let normalize_name = |value: &str| {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                return "()".to_owned();
            }
            trimmed.to_owned()
        };
        self.script_entrypoint = Some(ScriptEntrypointDoc {
            input: input_type.map(normalize_name),
            output: normalize_name(output_type),
            error: normalize_name(error_type),
        });
    }

    /// Register the `execute` function contract from Rust type parameters.
    ///
    /// This avoids drift between host-side request/response/error types and the
    /// rendered script contract in API docs.
    pub fn register_script_entrypoint_types<Req, Res, Err>(&mut self)
    where
        Req: 'static,
        Res: 'static,
        Err: 'static,
    {
        let input = normalize_type_name(std::any::type_name::<Req>());
        self.script_entrypoint = Some(ScriptEntrypointDoc {
            input: (input != "()").then_some(input),
            output: normalize_type_name(std::any::type_name::<Res>()),
            error: normalize_type_name(std::any::type_name::<Err>()),
        });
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

    pub(crate) fn render_script_host_docs(&self) -> Option<String> {
        let visible = self.visible_host_docs();
        if visible.is_empty() {
            return None;
        }
        Some(
            visible
                .iter()
                .map(|item| item.render_with_docs())
                .collect::<Vec<_>>()
                .join("\n\n"),
        )
    }

    pub(crate) fn render_script_host_signatures(&self) -> String {
        self.visible_host_docs()
            .iter()
            .map(|item| item.signature())
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub(crate) fn render_script_contract(&self) -> Option<String> {
        self.script_entrypoint
            .as_ref()
            .map(ScriptEntrypointDoc::render_contract)
    }

    fn visible_host_docs(&self) -> Vec<&HostFunctionDoc> {
        let mut docs = self
            .docs
            .values()
            .filter(|item| !item.hidden)
            .collect::<Vec<_>>();
        docs.sort_by(|left, right| left.name.cmp(&right.name));
        docs
    }
}

impl<S: Send + Sync + 'static> HostApi<S> for () {
    fn register(
        &self,
        registry: &mut HostRegistry<S>,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        registry.register_script_entrypoint(None, "()", "String");
        Ok(())
    }
}

fn tuple_argument_types<A>() -> Vec<String> {
    let raw = std::any::type_name::<A>().trim();
    if raw == "()" {
        return Vec::new();
    }
    let Some(inner) = raw.strip_prefix('(').and_then(|s| s.strip_suffix(')')) else {
        return vec![normalize_type_name(raw)];
    };

    split_top_level_types(inner)
        .into_iter()
        .filter(|part| !part.trim().is_empty())
        .map(|part| normalize_type_name(&part))
        .collect()
}

fn split_top_level_types(input: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut start = 0_usize;
    let mut angle = 0_u32;
    let mut paren = 0_u32;
    let mut bracket = 0_u32;
    for (index, ch) in input.char_indices() {
        match ch {
            '<' => angle += 1,
            '>' => angle = angle.saturating_sub(1),
            '(' => paren += 1,
            ')' => paren = paren.saturating_sub(1),
            '[' => bracket += 1,
            ']' => bracket = bracket.saturating_sub(1),
            ',' if angle == 0 && paren == 0 && bracket == 0 => {
                parts.push(input[start..index].trim().to_owned());
                start = index + 1;
            }
            _ => {}
        }
    }
    let tail = input[start..].trim();
    if !tail.is_empty() {
        parts.push(tail.to_owned());
    }
    parts
}

fn parse_doc_attrs(attrs: &[String]) -> (Vec<String>, bool) {
    let mut doc_lines = Vec::new();
    let mut hidden = false;

    for attr in attrs {
        let Ok(meta) = syn::parse_str::<Meta>(attr) else {
            continue;
        };
        match meta {
            Meta::NameValue(name_value) if name_value.path.is_ident("doc") => {
                let Expr::Lit(expr_lit) = name_value.value else {
                    continue;
                };
                let Lit::Str(value) = expr_lit.lit else {
                    continue;
                };
                doc_lines.push(value.value());
            }
            Meta::List(list) if list.path.is_ident("doc") => {
                let _ = list.parse_nested_meta(|nested| {
                    if nested.path.is_ident("hidden") {
                        hidden = true;
                    }
                    Ok(())
                });
            }
            _ => {}
        }
    }

    (doc_lines, hidden)
}

fn normalize_type_name(raw: &str) -> String {
    let mut out = String::new();
    let mut chars = raw.chars().peekable();

    while let Some(ch) = chars.next() {
        if is_ident_start(ch) {
            let mut segment = String::new();
            segment.push(ch);
            while let Some(next) = chars.peek().copied() {
                if is_ident_continue(next) {
                    segment.push(next);
                    chars.next();
                } else {
                    break;
                }
            }

            while chars.peek() == Some(&':') {
                let mut clone = chars.clone();
                let _ = clone.next();
                if clone.next() != Some(':') {
                    break;
                }
                chars.next();
                chars.next();
                while chars.peek().is_some_and(|c| c.is_whitespace()) {
                    chars.next();
                }

                if let Some(next) = chars.peek().copied() {
                    if is_ident_start(next) {
                        segment.clear();
                        segment.push(next);
                        chars.next();
                        while let Some(following) = chars.peek().copied() {
                            if is_ident_continue(following) {
                                segment.push(following);
                                chars.next();
                            } else {
                                break;
                            }
                        }
                    } else {
                        out.push_str(&segment);
                        out.push_str("::");
                        break;
                    }
                }
            }

            out.push_str(&segment);
        } else {
            out.push(ch);
        }
    }

    out
}

fn is_ident_start(ch: char) -> bool {
    ch == '_' || ch.is_ascii_alphabetic()
}

fn is_ident_continue(ch: char) -> bool {
    ch == '_' || ch.is_ascii_alphanumeric()
}

/// Register a typed host function handler.
///
/// Optional decorators are supported before the handler closure:
/// - `/// ...` or `#[doc = "..."]` adds script API documentation lines.
/// - `#[doc(hidden)]` hides the function from script API docs and auto-injected declarations.
#[macro_export]
macro_rules! register_host_fn {
    ($reg:expr, $name:expr, $(#[$meta:meta])* |$state:ident : &mut $state_ty:ty $(, $arg:ident : $arg_ty:ty )*| async move $body:block) => {{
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
        let __args = vec![
            $(
                (stringify!($arg).to_owned(), stringify!($arg_ty).to_owned())
            ),*
        ];
        let __attrs = vec![
            $(
                stringify!($meta).to_owned()
            ),*
        ];
        $reg.register_typed_documented($name, __args, __attrs, __handler);
    }};
    ($reg:expr, $name:expr, $(#[$meta:meta])* |$state:ident : &mut $state_ty:ty $(, $arg:ident : $arg_ty:ty )*| $body:expr) => {{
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
        let __args = vec![
            $(
                (stringify!($arg).to_owned(), stringify!($arg_ty).to_owned())
            ),*
        ];
        let __attrs = vec![
            $(
                stringify!($meta).to_owned()
            ),*
        ];
        $reg.register_typed_documented($name, __args, __attrs, __handler);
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
    fn render_script_host_docs_hides_doc_hidden_entries() {
        let mut registry = HostRegistry::<()>::new();
        registry.register_script_entrypoint(None, "u64", "String");
        crate::register_host_fn!(
            registry,
            "visible",
            /// Visible docs
            |_state: &mut ()| async move { Ok::<u64, String>(1) }
        );
        crate::register_host_fn!(
            registry,
            "hidden",
            #[doc(hidden)]
            /// hidden docs
            |_state: &mut ()| async move { Ok::<u64, String>(1) }
        );

        let docs = registry
            .render_script_host_docs()
            .expect("visible host docs");
        assert!(docs.contains("fn visible() -> Result<u64, String>;"));
        assert!(!docs.contains("fn hidden()"));
    }

    #[test]
    fn render_script_contract_uses_registered_types() {
        struct RunRequest;
        struct RunResponse;
        struct RunError;

        let mut registry = HostRegistry::<()>::new();
        registry.register_script_entrypoint_types::<RunRequest, RunResponse, RunError>();
        let contract = registry.render_script_contract().expect("contract");
        assert!(
            contract.contains("fn execute(input: RunRequest) -> Result<RunResponse, RunError>")
        );
        assert!(contract.contains("custom execute input/output/error types"));
    }
}
