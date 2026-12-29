use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;

use parking_lot::Mutex;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use tonic::service::Routes;
use tonic::transport::server::TcpIncoming;
use tonic::transport::{Identity, Server, ServerTlsConfig};

use rskit_bootstrap::{Component, Health};
use rskit_errors::{AppError, AppResult, ErrorCode};
use rskit_stream::SpawnedTask;

use crate::config::{GrpcServerConfig, TlsConfig};

// ---------------------------------------------------------------------------
// GrpcServer
// ---------------------------------------------------------------------------

/// A running gRPC server managed as a bootstrap [`Component`].
///
/// `GrpcServerBuilder::build()` produces this; it is then registered with [`rskit_bootstrap::Registry`]
/// so the app lifecycle starts and stops it. `start` returns only after the listener is bound and the TLS and reflection setup has succeeded.
pub struct GrpcServer {
    name: String,
    config: GrpcServerConfig,
    routes: Routes,
    duplicate_service: Option<&'static str>,
    reflection_descriptor: Option<Vec<u8>>,
    task: Mutex<Option<(SocketAddr, SpawnedTask)>>,
}

impl GrpcServer {
    pub(crate) fn new(
        name: String,
        config: GrpcServerConfig,
        routes: Routes,
        duplicate_service: Option<&'static str>,
        reflection_descriptor: Option<Vec<u8>>,
    ) -> Self {
        Self {
            name,
            config,
            routes,
            duplicate_service,
            reflection_descriptor,
            task: Mutex::new(None),
        }
    }

    /// The bound listener address while the server is running, for example to learn an ephemeral port.
    #[must_use]
    pub fn local_addr(&self) -> Option<SocketAddr> {
        self.task.lock().as_ref().map(|(address, _)| *address)
    }

    fn routes_with_reflection(&self) -> AppResult<Routes> {
        let Some(descriptor) = &self.reflection_descriptor else {
            return Ok(self.routes.clone());
        };
        let reflection = tonic_reflection::server::Builder::configure()
            .register_encoded_file_descriptor_set(descriptor)
            .build_v1()
            .map_err(|error| {
                AppError::invalid_input("reflection", "invalid file descriptor set")
                    .with_cause(error)
            })?;
        Ok(self.routes.clone().add_service(reflection))
    }
}

async fn server_tls(tls: &TlsConfig) -> AppResult<ServerTlsConfig> {
    let read = |kind: &'static str, path: &str| {
        let path = path.to_owned();
        async move {
            rskit_fs::async_io::file::read(Path::new(&path))
                .await
                .map_err(|error| {
                    AppError::new(
                        ErrorCode::InvalidInput,
                        format!("failed to read TLS {kind} '{path}': {error}"),
                    )
                    .with_cause(error)
                })
        }
    };
    let cert = read("certificate", &tls.cert_path).await?;
    let key = read("private key", &tls.key_path).await?;
    Ok(ServerTlsConfig::new()
        .identity(Identity::from_pem(cert, key))
        .ignore_client_order(true)
        .timeout(Duration::from_secs(10)))
}

#[async_trait::async_trait]
impl Component for GrpcServer {
    fn name(&self) -> &str {
        &self.name
    }

    async fn start(&self) -> AppResult<()> {
        if let Some(service) = self.duplicate_service {
            return Err(AppError::invalid_input(
                "service",
                format!("gRPC service {service:?} was added more than once"),
            ));
        }
        let addr: SocketAddr =
            self.config
                .addr()
                .parse()
                .map_err(|error: std::net::AddrParseError| {
                    AppError::new(
                        ErrorCode::InvalidInput,
                        format!("invalid gRPC address '{}': {error}", self.config.addr()),
                    )
                    .with_cause(error)
                })?;

        let routes = self.routes_with_reflection()?;
        let mut server = Server::builder();
        if let Some(tls) = &self.config.tls {
            // tonic and axum can compile different rustls providers, so pick one unless the application already did.
            let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
            server = server.tls_config(server_tls(tls).await?).map_err(|error| {
                AppError::new(
                    ErrorCode::InvalidInput,
                    format!("invalid gRPC TLS configuration: {error}"),
                )
                .with_cause(error)
            })?;
        }

        let listener = TcpListener::bind(addr).await.map_err(|error| {
            AppError::new(
                ErrorCode::Internal,
                format!("failed to bind gRPC server on {addr}: {error}"),
            )
            .with_cause(error)
        })?;
        let local_addr = listener.local_addr().map_err(|error| {
            AppError::new(ErrorCode::Internal, "failed to read gRPC listener address")
                .with_cause(error)
        })?;
        let incoming = TcpIncoming::from(listener).with_nodelay(Some(true));
        let cancel = CancellationToken::new();
        let shutdown = cancel.clone().cancelled_owned();
        let router = server.add_routes(routes);
        let name = self.name.clone();
        let handle = tokio::spawn(async move {
            if let Err(error) = router
                .serve_with_incoming_shutdown(incoming, shutdown)
                .await
            {
                tracing::error!(component = %name, error = %error, "gRPC server transport failed");
            }
        });

        tracing::info!(component = %self.name, addr = %local_addr, "gRPC server listening");
        *self.task.lock() = Some((local_addr, SpawnedTask::from_parts(cancel, handle)));
        Ok(())
    }

    async fn stop(&self) -> AppResult<()> {
        tracing::info!(component = %self.name, "stopping gRPC server");

        let task = self.task.lock().take();
        if let Some((_, task)) = task {
            task.shutdown(Duration::from_secs(10)).await;
        }

        Ok(())
    }

    fn health(&self) -> Health {
        let running = self
            .task
            .lock()
            .as_ref()
            .is_some_and(|(_, task)| !task.is_finished());
        if running {
            Health::healthy(&self.name)
        } else {
            Health::unhealthy(&self.name, "server not running")
        }
    }
}
