//! The method check: each JSON-RPC call is compared with what its caller may do (`devices::Caller::allows`).
//!
//! The login (`auth`) says who is calling and puts that into the request. Here every call, every call inside a
//! batch and every notification is refused unless the caller may use that method. A paired device that has been
//! revoked is refused on its open connections too. A call with no caller at all is refused.

use std::sync::Arc;

use jsonrpsee::core::middleware::{Batch, BatchEntry, BatchEntryErr, Notification, RpcServiceT};
use jsonrpsee::server::middleware::rpc::RpcServiceBuilder;
use jsonrpsee::types::{ErrorObjectOwned, Extensions, Request};
use jsonrpsee::MethodResponse;
use tower::Layer;

use crate::devices::{Caller, Devices};

#[derive(Clone)]
pub struct GuardLayer {
    devices: Arc<Devices>,
}

impl GuardLayer {
    pub fn new(devices: Arc<Devices>) -> Self {
        Self { devices }
    }

    pub fn builder(devices: Arc<Devices>) -> RpcServiceBuilder<tower::layer::util::Stack<GuardLayer, tower::layer::util::Identity>> {
        RpcServiceBuilder::new().layer(GuardLayer::new(devices))
    }
}

impl<S> Layer<S> for GuardLayer {
    type Service = Guard<S>;

    fn layer(&self, inner: S) -> Self::Service {
        Guard { inner, devices: self.devices.clone() }
    }
}

#[derive(Clone)]
pub struct Guard<S> {
    inner: S,
    devices: Arc<Devices>,
}

fn refusal(message: &str) -> ErrorObjectOwned {
    ErrorObjectOwned::owned(
        dex_types::ErrorCode::NotAllowed.code(),
        message.to_string(),
        Some(serde_json::json!({ "hint": dex_types::ErrorCode::NotAllowed.hint() })),
    )
}

impl<S> Guard<S> {
    /// `None` when the call may go ahead, otherwise the reason.
    fn check(&self, extensions: &Extensions, method: &str) -> Option<ErrorObjectOwned> {
        let Some(caller) = extensions.get::<Caller>() else {
            return Some(refusal("this request has no login"));
        };
        if let Caller::Device { id, .. } = caller
            && !self.devices.is_active(id)
        {
            return Some(refusal("this device has been removed"));
        }
        if caller.allows(method) {
            None
        } else {
            Some(refusal(&format!("this device is not allowed to call {method}")))
        }
    }
}

impl<S> RpcServiceT for Guard<S>
where
    S: RpcServiceT<MethodResponse = MethodResponse, BatchResponse = MethodResponse, NotificationResponse = MethodResponse> + Send + Sync + Clone + 'static,
{
    type MethodResponse = MethodResponse;
    type NotificationResponse = MethodResponse;
    type BatchResponse = MethodResponse;

    fn call<'a>(&self, request: Request<'a>) -> impl Future<Output = Self::MethodResponse> + Send + 'a {
        let refused = self.check(request.extensions(), request.method_name());
        let inner = self.inner.clone();
        async move {
            match refused {
                Some(e) => MethodResponse::error(request.id, e),
                None => inner.call(request).await,
            }
        }
    }

    fn batch<'a>(&self, mut batch: Batch<'a>) -> impl Future<Output = Self::BatchResponse> + Send + 'a {
        // each entry is checked on its own; a refused one answers with the error and the others go ahead
        let mut refused: Vec<(usize, ErrorObjectOwned)> = Vec::new();
        for (i, entry) in batch.iter().enumerate() {
            if let Ok(e) = entry {
                let method = match e {
                    BatchEntry::Call(r) => r.method_name().to_string(),
                    BatchEntry::Notification(n) => n.method_name().to_string(),
                };
                if let Some(err) = self.check(e.extensions(), &method) {
                    refused.push((i, err));
                }
            }
        }
        for (i, err) in refused {
            if let Some(slot) = batch.iter_mut().nth(i) {
                let id = match slot {
                    Ok(BatchEntry::Call(r)) => r.id.clone().into_owned(),
                    _ => jsonrpsee::types::Id::Null,
                };
                *slot = Err(BatchEntryErr::new(id, err.into()));
            }
        }
        self.inner.batch(batch)
    }

    fn notification<'a>(&self, n: Notification<'a>) -> impl Future<Output = Self::NotificationResponse> + Send + 'a {
        let refused = self.check(n.extensions(), n.method_name());
        let inner = self.inner.clone();
        async move {
            match refused {
                Some(_) => MethodResponse::notification(),
                None => inner.notification(n).await,
            }
        }
    }
}
