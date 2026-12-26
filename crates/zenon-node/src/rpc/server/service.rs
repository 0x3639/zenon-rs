//! RPC service registration, typed positional parameter decoding, and panic-safe dispatch.
//!
//! 1:1 port of Go `rpc/server/service.go`.

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use crate::BoxFuture;
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;
use zenon_common::cancel::CancellationToken;
use zenon_common::sync::Mutex;

use crate::rpc::server::errors::RpcCallError;
use crate::rpc::server::json::SERVICE_METHOD_SEPARATOR;
use crate::rpc::server::raw::RawJson;
use crate::rpc::server::subscription::{Notifier, Subscription};
use zenon_common::zerror;

/// Per-call RPC execution context (cancellation, optional subscription notifier, HTTP metadata).
#[derive(Clone, Default)]
pub struct RpcContext {
    pub cancel: CancellationToken,
    pub notifier: Option<Arc<Notifier>>,
    pub remote_addr: Option<String>,
    pub scheme: Option<String>,
    pub local: Option<String>,
    pub user_agent: Option<String>,
    pub origin: Option<String>,
}

impl RpcContext {
    pub fn new(cancel: CancellationToken) -> Self {
        Self {
            cancel,
            ..Self::default()
        }
    }

    pub fn with_notifier(mut self, notifier: Arc<Notifier>) -> Self {
        self.notifier = Some(notifier);
        self
    }

    /// Returns the connection's `Notifier` when serving on a subscription-capable transport.
    pub fn notifier(&self) -> Option<Arc<Notifier>> {
        self.notifier.clone()
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }

    /// Fails once the call has ended (client gone or server stopping). Handlers check it
    /// between the steps of a scan, so that nobody's work is not carried on with.
    pub fn check(&self) -> Result<(), RpcCallError> {
        if self.is_cancelled() {
            return Err(RpcCallError::default_code("context canceled"));
        }
        Ok(())
    }
}

/// Positional call arguments, each kept verbatim (Go decodes every element lazily into
/// its parameter type, so no depth-limited intermediate parse happens here).
///
/// `offset` is added to argument indices in error messages: subscription callbacks
/// receive their arguments after the subscription name, which Go counts as argument 0.
#[derive(Clone, Debug, Default)]
pub struct Args {
    items: Vec<RawJson>,
    offset: usize,
}

impl Args {
    pub fn new(items: Vec<RawJson>) -> Self {
        Self { items, offset: 0 }
    }

    pub(crate) fn with_offset(items: Vec<RawJson>, offset: usize) -> Self {
        Self { items, offset }
    }

    /// Builds arguments from JSON values (convenience for direct callback invocation).
    pub fn from_values(values: Vec<Value>) -> Self {
        Self::new(
            values
                .iter()
                .map(|v| RawJson::from_serialize(v).unwrap_or_else(|_| RawJson::null()))
                .collect(),
        )
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn get(&self, index: usize) -> Option<&RawJson> {
        self.items.get(index)
    }

    pub fn iter(&self) -> std::slice::Iter<'_, RawJson> {
        self.items.iter()
    }

    /// Index of `index` as Go reports it (shifted past a subscription name).
    pub fn display_index(&self, index: usize) -> usize {
        index + self.offset
    }
}

/// Async method handler function type. The result is already encoded: Go writes an object's
/// members in struct declaration order, which any detour over a `serde_json::Value` loses.
pub type MethodHandlerFn = Arc<
    dyn Fn(RpcContext, Args) -> BoxFuture<'static, Result<RawJson, RpcCallError>> + Send + Sync,
>;

/// Async subscription handler function type.
pub type SubscriptionHandlerFn = Arc<
    dyn Fn(RpcContext, Args) -> BoxFuture<'static, Result<Arc<Subscription>, RpcCallError>>
        + Send
        + Sync,
>;

/// Registered method or subscription callback.
#[derive(Clone)]
pub enum Callback {
    Method(MethodHandlerFn),
    Subscription(SubscriptionHandlerFn),
}

impl Callback {
    pub async fn call_method(
        &self,
        ctx: RpcContext,
        method: &str,
        args: Args,
    ) -> Result<RawJson, RpcCallError> {
        let Self::Method(f) = self else {
            return Err(RpcCallError::method_not_found(method));
        };
        let fut = match catch_unwind(AssertUnwindSafe(|| f(ctx, args))) {
            Ok(fut) => fut,
            Err(payload) => {
                log_handler_panic(method, &*payload);
                return Err(RpcCallError::default_code("method handler crashed"));
            }
        };
        match CatchUnwind(fut).await {
            Ok(res) => res,
            Err(payload) => {
                log_handler_panic(method, &*payload);
                Err(RpcCallError::default_code("method handler crashed"))
            }
        }
    }

    pub async fn call_subscription(
        &self,
        ctx: RpcContext,
        method: &str,
        args: Args,
    ) -> Result<Arc<Subscription>, RpcCallError> {
        let Self::Subscription(f) = self else {
            return Err(RpcCallError::method_not_found(method));
        };
        let fut = match catch_unwind(AssertUnwindSafe(|| f(ctx, args))) {
            Ok(fut) => fut,
            Err(payload) => {
                log_handler_panic(method, &*payload);
                return Err(RpcCallError::default_code("method handler crashed"));
            }
        };
        match CatchUnwind(fut).await {
            Ok(res) => res,
            Err(payload) => {
                log_handler_panic(method, &*payload);
                Err(RpcCallError::default_code("method handler crashed"))
            }
        }
    }
}

fn encode_result<R: Serialize>(result: Result<R, RpcCallError>) -> Result<RawJson, RpcCallError> {
    Ok(RawJson::from_serialize(&result?)?)
}

/// Polls a boxed future, turning a panic inside `poll` into `Err(payload)`.
struct CatchUnwind<F>(F);

impl<F: Future + Unpin> Future for CatchUnwind<F> {
    type Output = Result<F::Output, Box<dyn std::any::Any + Send>>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let inner = &mut self.0;
        match catch_unwind(AssertUnwindSafe(|| Pin::new(&mut *inner).poll(cx))) {
            Ok(Poll::Pending) => Poll::Pending,
            Ok(Poll::Ready(v)) => Poll::Ready(Ok(v)),
            Err(payload) => Poll::Ready(Err(payload)),
        }
    }
}

fn log_handler_panic(method: &str, payload: &(dyn std::any::Any + Send)) {
    let msg = zenon_common::errors::format_panic_payload(payload);
    zerror!(target: zenon_common::logs::targets::RPC, method = method, err = %msg, "RPC method crashed");
}

/// Trait implemented by RPC API services to register their callable methods and subscriptions.
pub trait RpcService: Send + Sync + 'static {
    fn register(&self, builder: &mut ServiceBuilder);
}

/// Builder passed to `RpcService::register` to declare methods and subscriptions.
#[derive(Default)]
pub struct ServiceBuilder {
    pub(crate) callbacks: HashMap<String, Callback>,
    pub(crate) subscriptions: HashMap<String, Callback>,
}

impl ServiceBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a synchronous RPC method.
    ///
    /// Synchronous handlers (ledger/database reads such as
    /// `ledger.getDetailedMomentumsByHeight`) and the encoding of their results run on Tokio's
    /// blocking pool via `spawn_blocking`, so heavy calls never starve the async worker threads
    /// that serve timers, WebSocket pings, P2P, and trivial calls. Panics are re-raised on the
    /// awaiting task and caught by [`Callback::call_method`].
    pub fn method<F, R>(&mut self, name: impl Into<String>, f: F)
    where
        F: Fn(RpcContext, Args) -> Result<R, RpcCallError> + Send + Sync + 'static,
        R: Serialize,
    {
        let f = Arc::new(f);
        let wrapped: MethodHandlerFn = Arc::new(move |ctx, args| {
            let f = Arc::clone(&f);
            Box::pin(async move {
                match tokio::task::spawn_blocking(move || encode_result(f(ctx, args))).await {
                    Ok(res) => res,
                    Err(join_err) if join_err.is_panic() => {
                        std::panic::resume_unwind(join_err.into_panic())
                    }
                    Err(join_err) => Err(RpcCallError::default_code(join_err.to_string())),
                }
            })
        });
        self.callbacks
            .insert(name.into(), Callback::Method(wrapped));
    }

    /// Registers a synchronous, non-blocking RPC method that runs directly on the serving task
    /// (no `spawn_blocking` hop). Use it only for handlers of small constant cost: while one runs,
    /// its worker thread serves nothing else. A handler whose cost grows with the chain or with
    /// its arguments belongs in [`Self::method`].
    pub fn method_inline<F, R>(&mut self, name: impl Into<String>, f: F)
    where
        F: Fn(RpcContext, Args) -> Result<R, RpcCallError> + Send + Sync + 'static,
        R: Serialize,
    {
        let f = Arc::new(f);
        let wrapped: MethodHandlerFn = Arc::new(move |ctx, args| {
            let f = Arc::clone(&f);
            Box::pin(async move { encode_result(f(ctx, args)) })
        });
        self.callbacks
            .insert(name.into(), Callback::Method(wrapped));
    }

    /// Registers an asynchronous RPC method.
    pub fn method_async<F, Fut, R>(&mut self, name: impl Into<String>, f: F)
    where
        F: Fn(RpcContext, Args) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<R, RpcCallError>> + Send + 'static,
        R: Serialize,
    {
        let f = Arc::new(f);
        let wrapped: MethodHandlerFn = Arc::new(move |ctx, args| {
            let f = Arc::clone(&f);
            Box::pin(async move { encode_result(f(ctx, args).await) })
        });
        self.callbacks
            .insert(name.into(), Callback::Method(wrapped));
    }

    /// Registers a synchronous subscription method (returns `Arc<Subscription>`).
    pub fn subscription<F>(&mut self, name: impl Into<String>, f: F)
    where
        F: Fn(RpcContext, Args) -> Result<Arc<Subscription>, RpcCallError> + Send + Sync + 'static,
    {
        let f = Arc::new(f);
        let wrapped: SubscriptionHandlerFn = Arc::new(move |ctx, args| {
            let f = Arc::clone(&f);
            Box::pin(async move { f(ctx, args) })
        });
        self.subscriptions
            .insert(name.into(), Callback::Subscription(wrapped));
    }

    /// Registers an asynchronous subscription method.
    pub fn subscription_async<F, Fut>(&mut self, name: impl Into<String>, f: F)
    where
        F: Fn(RpcContext, Args) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<Arc<Subscription>, RpcCallError>> + Send + 'static,
    {
        let f = Arc::new(f);
        let wrapped: SubscriptionHandlerFn = Arc::new(move |ctx, args| {
            let f = Arc::clone(&f);
            Box::pin(async move { f(ctx, args).await })
        });
        self.subscriptions
            .insert(name.into(), Callback::Subscription(wrapped));
    }

    pub fn is_empty(&self) -> bool {
        self.callbacks.is_empty() && self.subscriptions.is_empty()
    }
}

/// Validates that `args.len() <= max_args`, matching Go's `too many arguments, want at most N`
/// (N counts a subscription name, like Go's argument list).
pub fn check_max_args(args: &Args, max_args: usize) -> Result<(), RpcCallError> {
    if args.len() > max_args {
        return Err(RpcCallError::invalid_params(format!(
            "too many arguments, want at most {}",
            args.display_index(max_args)
        )));
    }
    Ok(())
}

/// Decodes required positional argument `index`, matching Go `parsePositionalArguments`:
/// - a missing argument is `missing value for required argument N`;
/// - an explicit JSON `null` yields the parameter type's zero value (Go decodes `null`
///   into a freshly allocated value, leaving it zero);
/// - a decode failure is `invalid argument N: <err>`.
pub fn decode_arg<T: DeserializeOwned + Default>(
    args: &Args,
    index: usize,
) -> Result<T, RpcCallError> {
    decode_arg_with(args, index, |raw| {
        serde_json::from_str(raw).map_err(|e| e.to_string())
    })
}

/// Like [`decode_arg`], decoding with a custom parser (used for types whose JSON decoder
/// must bypass `serde_json`'s recursion limit, e.g. deep account-block trees).
pub fn decode_arg_with<T: Default>(
    args: &Args,
    index: usize,
    parse: impl FnOnce(&str) -> Result<T, String>,
) -> Result<T, RpcCallError> {
    let Some(raw) = args.get(index) else {
        return Err(RpcCallError::invalid_params(format!(
            "missing value for required argument {}",
            args.display_index(index)
        )));
    };
    if raw.is_null() {
        return Ok(T::default());
    }
    parse(raw.get()).map_err(|e| {
        RpcCallError::invalid_params(format!(
            "invalid argument {}: {e}",
            args.display_index(index)
        ))
    })
}

/// Decodes optional/pointer positional argument at `index` (`None` when omitted or `null`),
/// matching Go pointer parameter semantics in `parsePositionalArguments`.
pub fn decode_opt_arg<T: DeserializeOwned>(
    args: &Args,
    index: usize,
) -> Result<Option<T>, RpcCallError> {
    decode_opt_arg_with(args, index, |raw| {
        serde_json::from_str(raw).map_err(|e| e.to_string())
    })
}

/// Like [`decode_opt_arg`], decoding with a custom parser.
pub fn decode_opt_arg_with<T>(
    args: &Args,
    index: usize,
    parse: impl FnOnce(&str) -> Result<T, String>,
) -> Result<Option<T>, RpcCallError> {
    let Some(raw) = args.get(index) else {
        return Ok(None);
    };
    if raw.is_null() {
        return Ok(None);
    }
    parse(raw.get()).map(Some).map_err(|e| {
        RpcCallError::invalid_params(format!(
            "invalid argument {}: {e}",
            args.display_index(index)
        ))
    })
}

#[derive(Default)]
struct ServiceEntry {
    callbacks: HashMap<String, Callback>,
    subscriptions: HashMap<String, Callback>,
}

/// Thread-safe registry mapping namespaces to registered RPC methods and subscriptions.
#[derive(Default)]
pub struct ServiceRegistry {
    services: Mutex<HashMap<String, ServiceEntry>>,
}

impl ServiceRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register_name(&self, name: &str, receiver: &dyn RpcService) -> Result<(), RpcCallError> {
        if name.is_empty() {
            return Err(RpcCallError::default_code("no service name for type"));
        }
        let mut builder = ServiceBuilder::new();
        receiver.register(&mut builder);
        if builder.is_empty() {
            return Err(RpcCallError::default_code(format!(
                "service {name} doesn't have any suitable methods/subscriptions to expose"
            )));
        }

        let mut services = self.services.lock();
        let entry = services.entry(name.to_owned()).or_default();
        for (k, cb) in builder.callbacks {
            entry.callbacks.insert(k, cb);
        }
        for (k, cb) in builder.subscriptions {
            entry.subscriptions.insert(k, cb);
        }
        Ok(())
    }

    /// Looks up a method callback splitting at the LAST `.` separator
    /// (e.g. `"embedded.pillar.getAll"` -> service `"embedded.pillar"`, method `"getAll"`).
    pub fn callback(&self, method: &str) -> Option<Callback> {
        let end_index = method.rfind(SERVICE_METHOD_SEPARATOR)?;
        let service_name = &method[..end_index];
        let method_name = &method[end_index + 1..];
        let services = self.services.lock();
        services
            .get(service_name)
            .and_then(|s| s.callbacks.get(method_name))
            .cloned()
    }

    /// Looks up a subscription callback in `service` by subscription `name`.
    pub fn subscription(&self, service: &str, name: &str) -> Option<Callback> {
        let services = self.services.lock();
        services
            .get(service)
            .and_then(|s| s.subscriptions.get(name))
            .cloned()
    }

    /// Lists registered namespace names mapped to `"1.0"`, in name order like a Go map in JSON.
    pub fn modules(&self) -> BTreeMap<String, String> {
        let services = self.services.lock();
        services
            .keys()
            .map(|name| (name.clone(), "1.0".to_owned()))
            .collect()
    }
}

/// Converts the first character of a method name to lowercase (Go `formatName`).
pub fn format_name(name: &str) -> String {
    let mut chars = name.chars();
    match chars.next() {
        Some(first) => first.to_lowercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}
