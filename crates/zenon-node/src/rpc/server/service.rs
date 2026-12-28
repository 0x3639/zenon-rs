//! RPC service registration, typed positional parameter decoding, and panic-safe dispatch.
//!
//! 1:1 port of Go `rpc/server/service.go`.

use std::any::Any;
use std::collections::{BTreeMap, HashMap};
use std::panic::resume_unwind;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crate::BoxFuture;
use serde::Serialize;
use serde_json::Value;
use tokio::time::Instant;
use zenon_common::cancel::CancellationToken;
use zenon_common::panics::{recover, recover_blocking, PanicPayload, Recover};
use zenon_common::sync::Mutex;

use crate::rpc::server::admission::{AdmissionLimiter, CallThreads};
use crate::rpc::server::decode::FromArg;
use crate::rpc::server::errors::RpcCallError;
use crate::rpc::server::json::SERVICE_METHOD_SEPARATOR;
use crate::rpc::server::raw::{array_elements, RawJson};
use crate::rpc::server::subscription::{Notifier, Subscription};
use zenon_common::zerror;

/// Per-call RPC execution context (cancellation, optional subscription notifier, HTTP metadata).
#[derive(Clone, Default)]
pub struct RpcContext {
    pub cancel: CancellationToken,
    /// Set before `cancel` ends the call because its time is up.
    expired: Arc<AtomicBool>,
    /// When the time of the call is up. `None` for as long as the server gives it.
    pub deadline: Option<Instant>,
    /// Cancelled once nobody can read the reply. `None` if that is as soon as the call ends.
    pub reader_gone: Option<CancellationToken>,
    pub notifier: Option<Arc<Notifier>>,
    /// Whether the call is a notification, whose result nobody gets.
    pub(crate) unanswered: bool,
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

    /// The context of one call on the connection that this is the context of.
    pub(crate) fn for_call(&self) -> Self {
        Self {
            cancel: self.cancel.child_token(),
            expired: Arc::default(),
            ..self.clone()
        }
    }

    /// The reply can be read until `gone`, even after the call has ended: go-zenon-v1 still answers
    /// a client that has only closed its side of the connection, and one it serves when it stops.
    pub fn with_reader(mut self, gone: CancellationToken) -> Self {
        self.reader_gone = Some(gone);
        self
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

    /// Ends the call because its time is up, unless it has ended already.
    pub(crate) fn expire(&self) {
        if !self.is_cancelled() {
            self.expired.store(true, Ordering::Release);
            self.cancel.cancel();
        }
    }

    /// Whether the call has ended because its time is up.
    pub(crate) fn is_expired(&self) -> bool {
        self.is_cancelled() && self.expired.load(Ordering::Acquire)
    }

    /// What a call that has ended reports: of the ways to end, the first (Go `Context.Err`).
    pub fn end(&self) -> RpcCallError {
        if self.is_expired() {
            RpcCallError::deadline_exceeded()
        } else {
            RpcCallError::context_canceled()
        }
    }

    /// Fails once the call has ended (time up, client gone or server stopping). Handlers check it
    /// between the steps of a scan, so that nobody's work is not carried on with.
    pub fn check(&self) -> Result<(), RpcCallError> {
        if self.is_cancelled() {
            return Err(self.end());
        }
        Ok(())
    }

    /// Fails once nobody can read the reply. For what go-zenon-v1 finishes although the call has
    /// ended.
    pub fn check_reader(&self) -> Result<(), RpcCallError> {
        let gone = self.reader_gone.as_ref().unwrap_or(&self.cancel);
        if gone.is_cancelled() {
            return Err(self.end());
        }
        Ok(())
    }
}

/// The `params` of a call, as sent. An array is taken apart only once the handler has said how
/// many arguments it accepts ([`decode_params`]).
#[derive(Clone, Debug, Default)]
pub struct Params(Option<RawJson>);

impl Params {
    pub fn new(raw: Option<RawJson>) -> Self {
        Self(raw)
    }

    /// Builds the params of a call from JSON values, for calling a [`Callback`] directly.
    pub fn from_values(values: Vec<Value>) -> Self {
        Self(RawJson::from_serialize(&values).ok())
    }
}

/// The accepted positional arguments of a call.
#[derive(Clone, Debug)]
pub struct Args {
    raw: RawJson,
    /// Where each argument lies in `raw`.
    spans: Vec<(usize, usize)>,
}

impl Args {
    pub fn len(&self) -> usize {
        self.spans.len()
    }

    pub fn is_empty(&self) -> bool {
        self.spans.is_empty()
    }

    /// The JSON text of an argument.
    pub fn get(&self, index: usize) -> Option<&str> {
        self.spans
            .get(index)
            .map(|&(start, end)| &self.raw.get()[start..end])
    }
}

/// Async method handler function type. The result is already encoded: Go writes an object's
/// members in struct declaration order, which any detour over a `serde_json::Value` loses.
pub type MethodHandlerFn = Arc<
    dyn Fn(RpcContext, Params) -> BoxFuture<'static, Result<RawJson, RpcCallError>> + Send + Sync,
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
        params: Params,
    ) -> Result<RawJson, RpcCallError> {
        let Self::Method(f) = self else {
            return Err(RpcCallError::method_not_found(method));
        };
        let fut = match recover(|| f(ctx, params)) {
            Ok(fut) => fut,
            Err(payload) => {
                log_handler_panic(method, &*payload);
                return Err(RpcCallError::default_code("method handler crashed"));
            }
        };
        match Recover(fut).await {
            Ok(res) => res,
            Err(payload) => match payload.downcast::<EncodingPanic>() {
                // Not of the handler, which has returned.
                Ok(panic) => resume_unwind(panic.0),
                Err(payload) => {
                    log_handler_panic(method, &*payload);
                    Err(RpcCallError::default_code("method handler crashed"))
                }
            },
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
        let fut = match recover(|| f(ctx, args)) {
            Ok(fut) => fut,
            Err(payload) => {
                log_handler_panic(method, &*payload);
                return Err(RpcCallError::default_code("method handler crashed"));
            }
        };
        match Recover(fut).await {
            Ok(res) => res,
            Err(payload) => {
                log_handler_panic(method, &*payload);
                Err(RpcCallError::default_code("method handler crashed"))
            }
        }
    }
}

/// What a panic of the encoding of a result unwinds with.
struct EncodingPanic(PanicPayload);

/// Encodes the result of a call, unless the call is `unanswered`.
fn encode_result<R: Serialize>(result: &R, unanswered: bool) -> Result<RawJson, RpcCallError> {
    if unanswered {
        return Ok(RawJson::null());
    }
    match recover(|| RawJson::from_serialize(result)) {
        Ok(encoded) => Ok(encoded?),
        Err(payload) => resume_unwind(Box::new(EncodingPanic(payload))),
    }
}

fn log_handler_panic(method: &str, payload: &(dyn Any + Send)) {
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
    /// Subscriptions with the number of arguments they take, their name included.
    pub(crate) subscriptions: HashMap<String, (Callback, usize)>,
    threads: CallThreads,
}

impl ServiceBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    /// The methods run on `threads`.
    pub fn with_threads(threads: CallThreads) -> Self {
        Self {
            threads,
            ..Self::default()
        }
    }

    /// Registers a synchronous RPC method.
    ///
    /// Synchronous handlers (ledger/database reads such as
    /// `ledger.getDetailedMomentumsByHeight`) and the encoding of their results run on Tokio's
    /// blocking pool via `spawn_blocking`, so heavy calls never starve the async worker threads
    /// that serve timers, WebSocket pings, P2P, and trivial calls. They wait while
    /// [`CallThreads`] has no thread for them. A call that has ended by then is not run, and a
    /// result that nobody gets is not encoded. Panics are re-raised on the awaiting task, and those
    /// of the handler are caught by [`Callback::call_method`].
    pub fn method<F, R>(&mut self, name: impl Into<String>, f: F)
    where
        F: Fn(RpcContext, Params) -> Result<R, RpcCallError> + Send + Sync + 'static,
        R: Serialize,
    {
        let threads = self.threads.calls.clone();
        self.method_on(threads, name, f);
    }

    /// Registers a synchronous RPC method like [`Self::method`] that puts something on the chain,
    /// and so may have to wait for the chain.
    pub fn method_publishing<F, R>(&mut self, name: impl Into<String>, f: F)
    where
        F: Fn(RpcContext, Params) -> Result<R, RpcCallError> + Send + Sync + 'static,
        R: Serialize,
    {
        let threads = self.threads.publishes.clone();
        self.method_on(threads, name, f);
    }

    fn method_on<F, R>(&mut self, threads: AdmissionLimiter, name: impl Into<String>, f: F)
    where
        F: Fn(RpcContext, Params) -> Result<R, RpcCallError> + Send + Sync + 'static,
        R: Serialize,
    {
        let f = Arc::new(f);
        let wrapped: MethodHandlerFn = Arc::new(move |ctx, params| {
            let f = Arc::clone(&f);
            let threads = threads.clone();
            Box::pin(async move {
                let permit = tokio::select! {
                    biased;
                    () = ctx.cancel.cancelled() => return Err(ctx.end()),
                    permit = threads.acquire() => permit,
                };
                let run = move || {
                    // Given back by the thread itself, even if nobody waits for the call anymore.
                    let _permit = permit;
                    ctx.check()?;
                    let result = f(ctx.clone(), params)?;
                    ctx.check_reader()?;
                    encode_result(&result, ctx.unanswered)
                };
                recover_blocking(run)
                    .await
                    .unwrap_or_else(|err| Err(RpcCallError::default_code(err.to_string())))
            })
        });
        self.callbacks
            .insert(name.into(), Callback::Method(wrapped));
    }

    /// Registers a synchronous RPC method that runs directly on the serving task (no
    /// `spawn_blocking` hop): while it runs, its worker thread serves nothing else. Use it only for
    /// answers that are constants. A handler that reads storage, waits for a lock, or whose cost
    /// grows with the chain or its arguments belongs in [`Self::method`].
    pub fn method_inline<F, R>(&mut self, name: impl Into<String>, f: F)
    where
        F: Fn(RpcContext, Params) -> Result<R, RpcCallError> + Send + Sync + 'static,
        R: Serialize,
    {
        let f = Arc::new(f);
        let wrapped: MethodHandlerFn = Arc::new(move |ctx, params| {
            let f = Arc::clone(&f);
            Box::pin(async move {
                let unanswered = ctx.unanswered;
                encode_result(&f(ctx, params)?, unanswered)
            })
        });
        self.callbacks
            .insert(name.into(), Callback::Method(wrapped));
    }

    /// Registers an asynchronous RPC method.
    pub fn method_async<F, Fut, R>(&mut self, name: impl Into<String>, f: F)
    where
        F: Fn(RpcContext, Params) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<R, RpcCallError>> + Send + 'static,
        R: Serialize,
    {
        let f = Arc::new(f);
        let wrapped: MethodHandlerFn = Arc::new(move |ctx, params| {
            let f = Arc::clone(&f);
            Box::pin(async move {
                let unanswered = ctx.unanswered;
                encode_result(&f(ctx, params).await?, unanswered)
            })
        });
        self.callbacks
            .insert(name.into(), Callback::Method(wrapped));
    }

    /// Registers a synchronous subscription method (returns `Arc<Subscription>`) that takes
    /// `args` arguments, the subscription name, argument 0, included.
    pub fn subscription<F>(&mut self, name: impl Into<String>, args: usize, f: F)
    where
        F: Fn(RpcContext, Args) -> Result<Arc<Subscription>, RpcCallError> + Send + Sync + 'static,
    {
        let f = Arc::new(f);
        let wrapped: SubscriptionHandlerFn = Arc::new(move |ctx, args| {
            let f = Arc::clone(&f);
            Box::pin(async move { f(ctx, args) })
        });
        self.subscriptions
            .insert(name.into(), (Callback::Subscription(wrapped), args));
    }

    /// Registers an asynchronous subscription method.
    pub fn subscription_async<F, Fut>(&mut self, name: impl Into<String>, args: usize, f: F)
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
            .insert(name.into(), (Callback::Subscription(wrapped), args));
    }

    pub fn is_empty(&self) -> bool {
        self.callbacks.is_empty() && self.subscriptions.is_empty()
    }
}

/// Takes `params` apart into `min..=max` arguments (`decodeParams`).
///
/// An array is not looked at past its first surplus element, so refusing one costs no more than
/// refusing `max + 1` arguments, however long it is.
pub fn decode_params(params: &Params, min: usize, max: usize) -> Result<Args, RpcCallError> {
    let refused = |message: String| Err(RpcCallError::invalid_params(message));
    let spans = match &params.0 {
        Some(raw) if !raw.is_null() => {
            if !raw.get().starts_with('[') {
                return refused("invalid params: expected JSON array".to_owned());
            }
            match array_elements(raw.get().as_bytes(), max) {
                Ok(spans) => spans,
                Err(()) => return refused(format!("too many arguments, want at most {max}")),
            }
        }
        _ => Vec::new(),
    };
    if spans.len() < min {
        return refused(format!("too few arguments, want at least {min}"));
    }
    Ok(Args {
        raw: params.0.clone().unwrap_or_else(RawJson::null),
        spans,
    })
}

/// Decodes argument `index` (`decodeArg`). One that is `null`, or optional and not there, is the
/// zero value of its type.
pub fn decode_arg<T: FromArg>(args: &Args, index: usize) -> Result<T, RpcCallError> {
    let raw = args.get(index).unwrap_or("null");
    T::from_arg(raw.as_bytes())
        .map(Option::unwrap_or_default)
        .map_err(|err| err.into_argument_error(index))
}

#[derive(Default)]
struct ServiceEntry {
    callbacks: HashMap<String, Callback>,
    subscriptions: HashMap<String, (Callback, usize)>,
}

/// Thread-safe registry mapping namespaces to registered RPC methods and subscriptions.
#[derive(Default)]
pub struct ServiceRegistry {
    services: Mutex<HashMap<String, ServiceEntry>>,
    threads: CallThreads,
}

impl ServiceRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// The methods of the services run on `threads`.
    pub fn with_threads(threads: CallThreads) -> Self {
        Self {
            services: Mutex::default(),
            threads,
        }
    }

    pub fn register_name(&self, name: &str, receiver: &dyn RpcService) -> Result<(), RpcCallError> {
        if name.is_empty() {
            return Err(RpcCallError::default_code("no service name for type"));
        }
        let mut builder = ServiceBuilder::with_threads(self.threads.clone());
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

    /// The most arguments any subscription of `service` takes, or `None` without subscriptions.
    pub(crate) fn max_subscription_args(&self, service: &str) -> Option<usize> {
        let services = self.services.lock();
        let subscriptions = &services.get(service)?.subscriptions;
        subscriptions.values().map(|(_, args)| *args).max()
    }

    /// Looks up a subscription in `service` by `name`: its callback, and how many arguments it
    /// takes with its name.
    pub fn subscription(&self, service: &str, name: &str) -> Option<(Callback, usize)> {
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

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::task::Poll;

    use zenon_common::panics::is_recovered;

    use super::*;

    struct Service;

    impl RpcService for Service {
        fn register(&self, builder: &mut ServiceBuilder) {
            builder.method("read", |_ctx, _params| Ok(1));
            builder.method_publishing("publish", |_ctx, _params| Ok(1));
        }
    }

    /// Whoever calls it: both transports recover more than the handler (go-zenon-v1 `invokeHandler`).
    #[tokio::test]
    async fn a_handler_is_recovered_before_and_after_its_first_await() {
        let says = |early: bool| RpcCallError::default_code(format!("{early} {}", is_recovered()));
        let method = Callback::Method(Arc::new(move |_, _| {
            let early = is_recovered();
            Box::pin(async move { Err(says(early)) })
        }));
        let subscription = Callback::Subscription(Arc::new(move |_, _| {
            let early = is_recovered();
            Box::pin(async move { Err(says(early)) })
        }));
        let ctx = RpcContext::default();
        let answer = method.call_method(ctx.clone(), "m", Params::default());
        assert_eq!(answer.await.unwrap_err().message(), "true true");
        let args = decode_params(&Params::default(), 0, 0).unwrap();
        let answer = subscription.call_subscription(ctx, "s", args).await;
        assert_eq!(answer.err().unwrap().message(), "true true");
        assert!(!is_recovered());
    }

    /// Though there are threads for all of them.
    #[tokio::test]
    async fn an_ended_call_takes_no_thread() {
        let registry = ServiceRegistry::new();
        registry.register_name("test", &Service).unwrap();
        let ctx = RpcContext::new(CancellationToken::new());
        ctx.cancel.cancel();
        for method in ["test.read", "test.publish"] {
            let callback = registry.callback(method).unwrap();
            for _ in 0..50 {
                let mut call =
                    std::pin::pin!(callback.call_method(ctx.clone(), method, Params::default()));
                // The answer is there without waiting for a thread to give it.
                let answer = std::future::poll_fn(|cx| Poll::Ready(call.as_mut().poll(cx))).await;
                let Poll::Ready(answer) = answer else {
                    panic!("{method} has a thread");
                };
                assert_eq!(answer.unwrap_err().message(), "context canceled");
            }
        }
    }
}
