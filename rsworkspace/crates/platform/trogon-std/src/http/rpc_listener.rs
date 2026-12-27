use std::{future::Future, net::SocketAddr, pin::Pin};

use axum::{Router, extract::Request, http::StatusCode, response::IntoResponse, routing::get};
use futures_util::Stream;
use tokio::{net::TcpListener, sync::watch};
use tonic::{Response, Status};
use tonic_health::pb::{
    HealthCheckRequest, HealthCheckResponse,
    health_check_response::ServingStatus,
    health_server::{Health, HealthServer},
};
use tower::ServiceExt;

/// The serving socket can answer probes while the application establishes its required connections.
#[derive(Clone)]
pub struct RpcListener {
    phase: watch::Sender<Phase>,
}

enum Phase {
    Waiting,
    Serving(Router),
    Draining,
}

impl Phase {
    fn ready(&self) -> bool {
        matches!(self, Self::Serving(_))
    }

    fn status(&self, service: &str) -> ServingStatus {
        match service {
            "liveness" => ServingStatus::Serving,
            "" | "readiness" if self.ready() => ServingStatus::Serving,
            "" | "readiness" => ServingStatus::NotServing,
            _ => ServingStatus::ServiceUnknown,
        }
    }
}

impl Default for RpcListener {
    fn default() -> Self {
        Self {
            phase: watch::Sender::new(Phase::Waiting),
        }
    }
}

impl RpcListener {
    /// Publish the application and mark it ready in the same transition. A late
    /// startup completion cannot put a draining listener back in rotation.
    pub fn publish(&self, app: Router) {
        self.phase.send_if_modified(move |phase| {
            if !matches!(phase, Phase::Waiting) {
                return false;
            }
            *phase = Phase::Serving(app);
            true
        });
    }

    fn drain(&self) {
        self.phase.send_replace(Phase::Draining);
    }

    fn router(&self) -> Router {
        let readiness = self.clone();
        let application = self.clone();
        Router::new()
            .route("/-/liveness", get(async || StatusCode::OK))
            .route(
                "/-/readiness",
                get(move || async move {
                    if readiness.phase.borrow().ready() {
                        StatusCode::OK
                    } else {
                        StatusCode::SERVICE_UNAVAILABLE
                    }
                }),
            )
            .route_service(
                "/grpc.health.v1.Health/{method}",
                HealthServer::new(self.clone()).max_decoding_message_size(1024),
            )
            .fallback(move |request: Request| async move {
                if super::is_operational_path(request.uri().path()) {
                    return StatusCode::NOT_FOUND.into_response();
                }
                let app = match &*application.phase.borrow() {
                    Phase::Serving(app) => app.clone(),
                    _ => return StatusCode::SERVICE_UNAVAILABLE.into_response(),
                };
                let Ok(response) = app.oneshot(request).await;
                response
            })
    }

    pub async fn serve(
        self,
        socket: TcpListener,
        shutdown: impl Future<Output = ()> + Send + 'static,
    ) -> std::io::Result<()> {
        // Arm signal handlers before accepting the first connection.
        let mut shutdown = Box::pin(shutdown);
        if futures_util::poll!(&mut shutdown).is_ready() {
            self.drain();
            return Ok(());
        }
        let app = self.router().into_make_service_with_connect_info::<SocketAddr>();
        axum::serve(socket, app)
            .with_graceful_shutdown(async move {
                shutdown.await;
                self.drain();
            })
            .await
    }
}

#[tonic::async_trait]
impl Health for RpcListener {
    async fn check(
        &self,
        request: tonic::Request<HealthCheckRequest>,
    ) -> Result<Response<HealthCheckResponse>, Status> {
        let status = self.phase.borrow().status(&request.get_ref().service);
        if status == ServingStatus::ServiceUnknown {
            return Err(Status::not_found("unknown service"));
        }
        Ok(Response::new(HealthCheckResponse { status: status as i32 }))
    }

    type WatchStream = Pin<Box<dyn Stream<Item = Result<HealthCheckResponse, Status>> + Send>>;

    async fn watch(&self, request: tonic::Request<HealthCheckRequest>) -> Result<Response<Self::WatchStream>, Status> {
        let service = request.into_inner().service;
        let mut receiver = self.phase.subscribe();
        Ok(Response::new(Box::pin(async_stream::stream! {
            let mut previous = None;
            loop {
                let (status, draining) = {
                    let phase = receiver.borrow_and_update();
                    (phase.status(&service), matches!(*phase, Phase::Draining))
                };
                if previous != Some(status) {
                    previous = Some(status);
                    yield Ok(HealthCheckResponse { status: status as i32 });
                }
                // An open Watch must not hold graceful shutdown open indefinitely.
                if draining || receiver.changed().await.is_err() {
                    break;
                }
            }
        })))
    }
}

#[cfg(test)]
mod tests;
