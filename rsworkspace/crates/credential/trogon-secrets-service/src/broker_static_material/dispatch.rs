//! Broker-only dispatch for admitted static usage.
//!
//! The custody runtime calls one [`CustodyMaterial`] port after broker
//! admission. This dispatcher sends an admitted static method to the static
//! adapter and every other admitted method to the next custody material. It
//! has no direct-release path: a static credential can only leave through the
//! broker's custody dispatch and the recipient-sealed reply.

use trogonai_credential_broker_proto::v1alpha1::{AcquisitionFailureReason, acquisition_method};

use crate::broker::ports::{CustodyMaterial, CustodyMaterialOutcome, CustodyMaterialRequest};

/// Routes admitted static acquisitions to the static custody adapter.
#[derive(Clone, Debug)]
pub struct BrokerStaticMaterial<S, N> {
    static_material: S,
    next: N,
}

impl<S, N> BrokerStaticMaterial<S, N> {
    /// Uses `static_material` for static methods and `next` for every other
    /// admitted method.
    pub fn new(static_material: S, next: N) -> Self {
        Self { static_material, next }
    }
}

/// The refusal from whichever custody material handled the request.
#[derive(Debug, thiserror::Error)]
pub enum StaticDispatchError<S, N> {
    #[error(transparent)]
    Static(S),
    #[error(transparent)]
    Next(N),
    #[error("the admitted acquisition method is missing")]
    MissingMethod,
}

impl<S, N> CustodyMaterial for BrokerStaticMaterial<S, N>
where
    S: CustodyMaterial,
    N: CustodyMaterial,
{
    type Error = StaticDispatchError<S::Error, N::Error>;

    fn refusal(&self, error: &Self::Error) -> Option<AcquisitionFailureReason> {
        match error {
            StaticDispatchError::Static(error) => self.static_material.refusal(error),
            StaticDispatchError::Next(error) => self.next.refusal(error),
            StaticDispatchError::MissingMethod => Some(AcquisitionFailureReason::Denied),
        }
    }

    async fn acquire(&self, request: CustodyMaterialRequest) -> Result<CustodyMaterialOutcome, Self::Error> {
        match route(&request) {
            Route::Static => self
                .static_material
                .acquire(request)
                .await
                .map_err(StaticDispatchError::Static),
            Route::Next => self.next.acquire(request).await.map_err(StaticDispatchError::Next),
            Route::Missing => Err(StaticDispatchError::MissingMethod),
        }
    }
}

enum Route {
    Static,
    Next,
    Missing,
}

fn route(request: &CustodyMaterialRequest) -> Route {
    let Some(method) = request
        .acceptance
        .method
        .as_option()
        .and_then(|method| method.method.as_ref())
    else {
        return Route::Missing;
    };
    match method {
        acquisition_method::Method::StaticCredential(_) => Route::Static,
        _ => Route::Next,
    }
}

#[cfg(test)]
mod tests;
