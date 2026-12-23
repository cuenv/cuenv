//! A cache server that goes silent without closing the connection must fail
//! the request in flight within the keepalive window, not after the request
//! deadline.
//!
//! The server is a minimal REAPI `Capabilities` service behind a TCP proxy
//! that can be switched into a black hole: it keeps both sockets open and
//! drops every byte, which is what a lost route or a vanished backend looks
//! like to the client.

use bazel_remote_apis::build::bazel::remote::execution::v2 as pb;
use bazel_remote_apis::build::bazel::remote::execution::v2::capabilities_client::CapabilitiesClient;
use bazel_remote_apis::build::bazel::remote::execution::v2::capabilities_server::{
    Capabilities as CapabilitiesService, CapabilitiesServer,
};
use cuenv_cas_remote::{KeepAlive, RemoteClient, RemoteConfig};
use std::error::Error;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio_stream::wrappers::TcpListenerStream;
use tonic::{Request, Response, Status};

type TestResult = Result<(), Box<dyn Error>>;

struct Capabilities;

#[tonic::async_trait]
impl CapabilitiesService for Capabilities {
    async fn get_capabilities(
        &self,
        _request: Request<pb::GetCapabilitiesRequest>,
    ) -> Result<Response<pb::ServerCapabilities>, Status> {
        Ok(Response::new(pb::ServerCapabilities::default()))
    }
}

/// Serve `Capabilities` on an ephemeral port.
async fn serve() -> Result<(SocketAddr, JoinHandle<()>), Box<dyn Error>> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let handle = tokio::spawn(async move {
        let _ = tonic::transport::Server::builder()
            .add_service(CapabilitiesServer::new(Capabilities))
            .serve_with_incoming(TcpListenerStream::new(listener))
            .await;
    });
    Ok((address, handle))
}

/// Forward bytes both ways until `silent` is set, then keep the sockets open
/// and discard everything.
async fn proxy(
    upstream: SocketAddr,
    silent: Arc<AtomicBool>,
) -> Result<(SocketAddr, JoinHandle<()>), Box<dyn Error>> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let handle = tokio::spawn(async move {
        while let Ok((client, _)) = listener.accept().await {
            let Ok(server) = TcpStream::connect(upstream).await else {
                continue;
            };
            let (client_read, client_write) = client.into_split();
            let (server_read, server_write) = server.into_split();
            tokio::spawn(pump(client_read, server_write, Arc::clone(&silent)));
            tokio::spawn(pump(server_read, client_write, Arc::clone(&silent)));
        }
    });
    Ok((address, handle))
}

async fn pump(
    mut from: tokio::net::tcp::OwnedReadHalf,
    mut to: tokio::net::tcp::OwnedWriteHalf,
    silent: Arc<AtomicBool>,
) {
    let mut buffer = [0_u8; 16 * 1024];
    loop {
        let Ok(read) = from.read(&mut buffer).await else {
            return;
        };
        if read == 0 {
            return;
        }
        if silent.load(Ordering::SeqCst) {
            continue;
        }
        let Some(chunk) = buffer.get(..read) else {
            return;
        };
        if to.write_all(chunk).await.is_err() {
            return;
        }
    }
}

#[tokio::test]
async fn a_silent_server_fails_the_request_within_the_keepalive_window() -> TestResult {
    let (server_address, server) = serve().await?;
    let silent = Arc::new(AtomicBool::new(false));
    let (proxy_address, proxy) = proxy(server_address, Arc::clone(&silent)).await?;

    // A request deadline far beyond the test's patience: only the keepalive
    // can end the request in time.
    let config = RemoteConfig::new(format!("grpc://{proxy_address}"))
        .with_timeout(Duration::from_secs(120))
        .with_keepalive(KeepAlive {
            interval: Duration::from_millis(200),
            timeout: Duration::from_millis(200),
        });
    let client = RemoteClient::connect(config).await?;
    let mut capabilities = CapabilitiesClient::new(client.channel());

    capabilities
        .get_capabilities(pb::GetCapabilitiesRequest::default())
        .await?;

    silent.store(true, Ordering::SeqCst);
    let started = Instant::now();
    let outcome = tokio::time::timeout(
        Duration::from_secs(10),
        capabilities.get_capabilities(pb::GetCapabilitiesRequest::default()),
    )
    .await;
    let elapsed = started.elapsed();

    proxy.abort();
    server.abort();

    let result = outcome.map_err(|_| {
        format!("the request was still waiting after {elapsed:?}; no keepalive ping ended it")
    })?;
    let status = result
        .err()
        .ok_or("a request to a silent server must fail, not succeed")?;
    assert_eq!(
        status.code(),
        tonic::Code::Unavailable,
        "the retry policy treats only transient codes as retryable: {status}"
    );
    assert!(
        elapsed < Duration::from_secs(5),
        "the request took {elapsed:?} to fail, far longer than the keepalive window"
    );
    Ok(())
}

#[tokio::test]
async fn an_idle_connection_is_not_pinged_into_failing() -> TestResult {
    let (server_address, server) = serve().await?;
    let silent = Arc::new(AtomicBool::new(false));
    let (proxy_address, proxy) = proxy(server_address, Arc::clone(&silent)).await?;

    let config = RemoteConfig::new(format!("grpc://{proxy_address}")).with_keepalive(KeepAlive {
        interval: Duration::from_millis(100),
        timeout: Duration::from_millis(100),
    });
    let client = RemoteClient::connect(config).await?;
    let mut capabilities = CapabilitiesClient::new(client.channel());
    capabilities
        .get_capabilities(pb::GetCapabilitiesRequest::default())
        .await?;

    // Long enough for several ping rounds if idle connections were pinged,
    // with the peer unable to answer them.
    silent.store(true, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(700)).await;
    silent.store(false, Ordering::SeqCst);

    capabilities
        .get_capabilities(pb::GetCapabilitiesRequest::default())
        .await?;

    proxy.abort();
    server.abort();
    Ok(())
}
