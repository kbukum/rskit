use std::collections::BTreeSet;
use std::convert::Infallible;

use tonic::codegen::Service;
use tonic::service::RoutesBuilder;
use tower::Layer;

use crate::component::GrpcServer;
use crate::config::GrpcServerConfig;
use crate::error_layer::ErrorLayer;

/// Builder for a [`GrpcServer`] component that serves every added service on one listener.
///
/// # gRPC Reflection
///
/// Enable server reflection so tools like `grpcurl` can discover services:
///
/// ```rust,ignore
/// # use rskit_server::{GrpcServerBuilder, GrpcServerConfig};
/// // In your build.rs, configure tonic_build to output a file descriptor set:
/// //   tonic_build::configure()
/// //       .file_descriptor_set_path("src/descriptor.bin")
/// //       .compile(&["proto/my_service.proto"], &["proto/"])?;
///
/// let descriptor = include_bytes!("descriptor.bin");
///
/// let server = GrpcServerBuilder::new(GrpcServerConfig::default())
///     .with_reflection(descriptor)
///     .build();
/// ```
///
/// Then query with grpcurl:
/// ```bash
/// grpcurl -plaintext localhost:50051 list
/// grpcurl -plaintext localhost:50051 describe my.package.MyService
/// ```
pub struct GrpcServerBuilder {
    name: String,
    config: GrpcServerConfig,
    routes: RoutesBuilder,
    services: BTreeSet<&'static str>,
    duplicate_service: Option<&'static str>,
    reflection_descriptor: Option<Vec<u8>>,
}

impl GrpcServerBuilder {
    /// Create a new builder with the given server configuration.
    pub fn new(config: GrpcServerConfig) -> Self {
        Self {
            name: "grpc-server".into(),
            config,
            routes: RoutesBuilder::default(),
            services: BTreeSet::new(),
            duplicate_service: None,
            reflection_descriptor: None,
        }
    }

    /// Override the component name (default: `"grpc-server"`).
    #[must_use]
    pub fn with_name(mut self, name: impl Into<String>) -> Self {
        self.name = name.into();
        self
    }

    /// Enable gRPC server reflection for service discovery.
    ///
    /// Accepts the compiled `FileDescriptorSet` bytes produced by `tonic-build`.
    /// Configure `tonic-build` in your `build.rs`:
    ///
    /// ```rust,ignore
    /// tonic_build::configure()
    ///     .file_descriptor_set_path("src/descriptor.bin")
    ///     .compile(&["proto/service.proto"], &["proto/"])?;
    /// ```
    ///
    /// Then pass the bytes to the builder:
    ///
    /// ```rust,ignore
    /// builder.with_reflection(include_bytes!("descriptor.bin"))
    /// ```
    #[must_use]
    pub fn with_reflection(mut self, file_descriptor_set: &[u8]) -> Self {
        self.reflection_descriptor = Some(file_descriptor_set.to_vec());
        self
    }

    /// Add a tonic-generated service.
    ///
    /// The service is wrapped with [`ErrorLayer`] so that all gRPC error responses carry structured JSON details.
    /// Adding two services with the same name makes [`start`](rskit_bootstrap::Component::start) fail.
    #[must_use]
    pub fn add_service<S>(mut self, svc: S) -> Self
    where
        S: Service<
                http::Request<tonic::body::Body>,
                Response = http::Response<tonic::body::Body>,
                Error = Infallible,
            > + tonic::server::NamedService
            + Clone
            + Send
            + Sync
            + 'static,
        S::Future: Send + 'static,
    {
        // The router panics on overlapping routes, so duplicates are reported by start instead.
        if self.services.insert(S::NAME) {
            self.routes.add_service(ErrorLayer::new().layer(svc));
        } else {
            self.duplicate_service = Some(S::NAME);
        }
        self
    }

    /// Build the [`GrpcServer`] component.
    pub fn build(self) -> GrpcServer {
        GrpcServer::new(
            self.name,
            self.config,
            self.routes.routes(),
            self.duplicate_service,
            self.reflection_descriptor,
        )
    }
}

#[cfg(test)]
mod tests {
    use std::future::{Ready, ready};
    use std::task::{Context, Poll};

    use http::{Request, Response};
    use rskit_bootstrap::Component;
    use rskit_errors::ErrorCode;
    use tonic::body::Body;

    use super::*;

    #[tokio::test]
    async fn builder_preserves_name_and_runs_without_services() {
        let server = GrpcServerBuilder::new(GrpcServerConfig::new("127.0.0.1", 0))
            .with_name("api-grpc")
            .build();

        assert_eq!(server.name(), "api-grpc");
        assert!(!server.health().is_healthy());

        server.start().await.expect("start no-service server");
        assert!(server.health().is_healthy());
        assert!(server.local_addr().is_some());
        server.stop().await.expect("stop no-service server");
        assert!(!server.health().is_healthy());
        assert!(server.local_addr().is_none());
    }

    #[tokio::test]
    async fn start_rejects_invalid_bind_address_before_spawning() {
        let config = GrpcServerConfig::new("not a host", 50051);
        let server = GrpcServerBuilder::new(config).build();

        let error = server.start().await.expect_err("invalid address");

        assert_eq!(error.code(), ErrorCode::InvalidInput);
        assert!(error.message().contains("invalid gRPC address"));
        assert!(!server.health().is_healthy());
    }

    async fn assert_start_fails(builder: GrpcServerBuilder) {
        let server = builder.build();
        let error = server.start().await.expect_err("start must fail");
        assert_eq!(error.code(), ErrorCode::InvalidInput, "{error}");
        assert!(!server.health().is_healthy());
    }

    fn loopback() -> GrpcServerBuilder {
        GrpcServerBuilder::new(GrpcServerConfig::new("127.0.0.1", 0))
    }

    #[tokio::test]
    async fn start_reports_invalid_reflection_tls_and_duplicate_services() {
        assert_start_fails(loopback().with_reflection(b"not a protobuf file descriptor set")).await;
        assert_start_fails(loopback().add_service(Named::<1>).add_service(Named::<1>)).await;

        let config = GrpcServerConfig {
            tls: Some(crate::config::TlsConfig {
                cert_path: "missing-cert.pem".to_string(),
                key_path: "missing-key.pem".to_string(),
            }),
            ..GrpcServerConfig::new("127.0.0.1", 0)
        };
        assert_start_fails(GrpcServerBuilder::new(config)).await;
    }

    fn testdata(name: &str) -> String {
        format!("{}/testdata/{name}", env!("CARGO_MANIFEST_DIR"))
    }

    #[tokio::test]
    async fn builder_serves_with_valid_tls_material_and_reflection() {
        let config = GrpcServerConfig {
            tls: Some(crate::config::TlsConfig {
                cert_path: testdata("cert.pem"),
                key_path: testdata("key.pem"),
            }),
            ..GrpcServerConfig::new("127.0.0.1", 0)
        };
        let server = GrpcServerBuilder::new(config)
            .add_service(Named::<1>)
            .with_reflection(&[])
            .build();

        server.start().await.expect("start tls service server");
        assert!(server.health().is_healthy());
        server.stop().await.expect("stop tls service server");
    }

    #[derive(Clone)]
    struct Named<const ID: u8>;

    impl tonic::server::NamedService for Named<1> {
        const NAME: &'static str = "test.First";
    }

    impl tonic::server::NamedService for Named<2> {
        const NAME: &'static str = "test.Second";
    }

    impl<const ID: u8> Service<Request<Body>> for Named<ID> {
        type Response = Response<Body>;
        type Error = Infallible;
        type Future = Ready<Result<Self::Response, Self::Error>>;

        fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
            Poll::Ready(Ok(()))
        }

        fn call(&mut self, _req: Request<Body>) -> Self::Future {
            let mut response = Response::new(Body::default());
            response
                .headers_mut()
                .insert("x-service", http::HeaderValue::from(u16::from(ID)));
            ready(Ok(response))
        }
    }

    async fn served_by(address: std::net::SocketAddr, path: &str) -> Option<String> {
        let channel = tonic::transport::Channel::from_shared(format!("http://{address}"))
            .unwrap()
            .connect()
            .await
            .unwrap();
        let request = Request::post(path).body(Body::default()).unwrap();
        let response = tower::ServiceExt::oneshot(channel, request).await.unwrap();
        response
            .headers()
            .get("x-service")
            .map(|value| value.to_str().unwrap().to_owned())
    }

    #[tokio::test]
    async fn every_added_service_is_served() {
        let server = loopback()
            .add_service(Named::<1>)
            .add_service(Named::<2>)
            .build();
        server.start().await.expect("start server");
        let address = server.local_addr().expect("bound address");

        assert_eq!(
            served_by(address, "/test.First/Call").await.as_deref(),
            Some("1")
        );
        assert_eq!(
            served_by(address, "/test.Second/Call").await.as_deref(),
            Some("2")
        );
        server.stop().await.expect("stop server");
    }

    #[tokio::test]
    async fn start_fails_when_the_port_is_taken() {
        let occupied = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = occupied.local_addr().unwrap().port();
        let server = GrpcServerBuilder::new(GrpcServerConfig::new("127.0.0.1", port))
            .add_service(Named::<1>)
            .build();

        server.start().await.expect_err("bind must fail");
        assert!(!server.health().is_healthy());
    }
}
