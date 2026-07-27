//! Generic HTTP(S) transport: binding dual-stack listeners, running the TLS accept loop,
//! and driving hyper connections into a caller-supplied [`HttpHandler`]. Knows nothing about
//! GameStream/NVHTTP semantics -- see `ugs-protocol` for that.

#![allow(clippy::result_unit_err)]

use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::sync::Arc;

use async_shutdown::ShutdownManager;
use http_body_util::Full;
use hyper::{body::Bytes, Request, Response, StatusCode};
use hyper_util::rt::tokio::TokioIo;
use network_interface::NetworkInterfaceConfig;
use socket2::{Domain, Protocol, Socket, Type};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::{server::TlsStream, TlsAcceptor as TlsAcceptorTokio};

/// Implemented by whatever owns GameStream/NVHTTP semantics (or any other protocol) to handle
/// a single HTTP(S) request. `ugs-webserver` only ever calls this -- it never inspects the
/// request itself.
#[async_trait::async_trait]
pub trait HttpHandler: Send + Sync + 'static {
	async fn handle(
		&self,
		request: Request<hyper::body::Incoming>,
		local_address: Option<SocketAddr>,
		mac_address: Option<String>,
		https: bool,
		peer_cert_fingerprint: Option<String>,
	) -> Response<Full<Bytes>>;
}

/// Run the plain-HTTP accept loop until `shutdown` fires, calling `handler.handle()` for every
/// request. Spawns its own task; returns immediately.
pub fn serve_http<R>(
	address: SocketAddr,
	handler: Arc<impl HttpHandler>,
	shutdown: ShutdownManager<R>,
	shutdown_reason: R,
) where
	R: Clone + Send + 'static,
{
	tokio::spawn({
		let outer_shutdown = shutdown.clone();
		let inner_shutdown = shutdown.clone();
		async move {
			let _ = outer_shutdown
				.wrap_cancel(outer_shutdown.wrap_trigger_shutdown(shutdown_reason, async move {
					let listener = bind_listener(address)
						.map_err(|e| tracing::error!("Failed to bind to address {address}: {e}"))?;

					tracing::debug!("HTTP server listening for connections on {address}");
					loop {
						let (connection, peer_address) = listener
							.accept()
							.await
							.map_err(|e| tracing::error!("Failed to accept connection: {e}"))?;
						tracing::trace!("Accepted connection from {peer_address}.");

						let local_address = connection.local_addr().ok().map(unmap_v4_mapped);
						let mac_address = local_address.and_then(|addr| get_mac_address(addr.ip()).unwrap_or(None));

						let io = TokioIo::new(connection);

						tokio::spawn({
							let handler = handler.clone();
							let shutdown = inner_shutdown.clone();
							async move {
								let _ = shutdown
									.wrap_cancel(async move {
										let _ = hyper::server::conn::http1::Builder::new()
											.serve_connection(
												io,
												hyper::service::service_fn(move |request| {
													let handler = handler.clone();
													let mac_address = mac_address.clone();
													async move {
														Ok::<_, std::convert::Infallible>(
															handler.handle(request, local_address, mac_address, false, None).await,
														)
													}
												}),
											)
											.await;
									})
									.await;
							}
						});
					}

					#[allow(unreachable_code)]
					Ok::<(), ()>(())
				}))
				.await;

			tracing::debug!("HTTP server shutting down.");
		}
	});
}

/// Run the TLS accept loop until `shutdown` fires, calling `handler.handle()` for every request
/// with `https: true` and the connecting client's certificate fingerprint (if any).
pub fn serve_https<R>(
	address: SocketAddr,
	tls_config: rustls::ServerConfig,
	handler: Arc<impl HttpHandler>,
	shutdown: ShutdownManager<R>,
	shutdown_reason: R,
) where
	R: Clone + Send + 'static,
{
	tokio::spawn({
		let outer_shutdown = shutdown.clone();
		let inner_shutdown = shutdown.clone();
		async move {
			let _ = outer_shutdown
				.wrap_cancel(outer_shutdown.wrap_trigger_shutdown(shutdown_reason, async move {
					let listener = bind_listener(address)
						.map_err(|e| tracing::error!("Failed to bind to address '{address}': {e}"))?;
					let acceptor = TlsAcceptor::from_config(tls_config);

					tracing::debug!("HTTPS server listening for connections on {address}");
					loop {
						let (connection, peer_address) = listener
							.accept()
							.await
							.map_err(|e| tracing::error!("Failed to accept connection: {e}"))?;
						tracing::trace!("Accepted TLS connection from {peer_address}.");

						let local_address = connection.local_addr().ok().map(unmap_v4_mapped);
						let mac_address = local_address.and_then(|addr| get_mac_address(addr.ip()).unwrap_or(None));

						let connection = match acceptor.accept(connection).await {
							Ok(connection) => connection,
							Err(()) => continue,
						};

						let peer_cert_fingerprint = peer_cert_fingerprint(&connection);

						let io = TokioIo::new(connection);

						tokio::spawn({
							let handler = handler.clone();
							let shutdown = inner_shutdown.clone();
							async move {
								let _ = shutdown
									.wrap_cancel(async move {
										let _ = hyper::server::conn::http1::Builder::new()
											.serve_connection(
												io,
												hyper::service::service_fn(move |request| {
													let handler = handler.clone();
													let mac_address = mac_address.clone();
													let peer_cert_fingerprint = peer_cert_fingerprint.clone();
													async move {
														Ok::<_, std::convert::Infallible>(
															handler
																.handle(request, local_address, mac_address, true, peer_cert_fingerprint)
																.await,
														)
													}
												}),
											)
											.await;
									})
									.await;
							}
						});
					}

					#[allow(unreachable_code)]
					Ok::<(), ()>(())
				}))
				.await;

			tracing::debug!("HTTPS server shutting down.");
		}
	});
}

/// SHA-256 fingerprint of the connecting client's TLS certificate, if one was presented.
fn peer_cert_fingerprint(connection: &TlsStream<TcpStream>) -> Option<String> {
	use sha2::{Digest, Sha256};
	connection
		.get_ref()
		.1
		.peer_certificates()
		.and_then(|certs| certs.first())
		.map(|cert| hex::encode(Sha256::digest(cert.as_ref())))
}

/// Bind a TCP listener. When the address is IPv6 we disable `IPV6_V6ONLY` so the single socket
/// also accepts IPv4-mapped connections. This lets clients reach us over whichever family mDNS
/// advertised (avahi publishes both an A and AAAA record), avoiding the "online/offline"
/// flip-flop that happens when one family has no listener.
pub fn bind_listener(address: SocketAddr) -> std::io::Result<TcpListener> {
	let socket = Socket::new(Domain::for_address(address), Type::STREAM, Some(Protocol::TCP))?;
	if address.is_ipv6() {
		socket.set_only_v6(false)?;
	}
	socket.set_reuse_address(true)?;
	socket.bind(&address.into())?;
	socket.listen(1024)?;
	socket.set_nonblocking(true)?;
	TcpListener::from_std(socket.into())
}

/// Collapse an IPv4-mapped IPv6 address (`::ffff:a.b.c.d`) back to plain IPv4. Connections
/// arriving over IPv4 on a dual-stack socket report such an address; normalizing keeps MAC
/// lookups and session URLs using the real IPv4 address.
pub fn unmap_v4_mapped(addr: SocketAddr) -> SocketAddr {
	match addr.ip() {
		IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
			Some(v4) => SocketAddr::new(IpAddr::V4(v4), addr.port()),
			None => addr,
		},
		IpAddr::V4(_) => addr,
	}
}

/// Find the MAC address of the local network interface matching `address`.
pub fn get_mac_address(address: IpAddr) -> Result<Option<String>, ()> {
	let interfaces = network_interface::NetworkInterface::show()
		.map_err(|e| tracing::warn!("Failed to retrieve network interfaces: {e}"))?;

	for interface in interfaces {
		for interface_address in interface.addr {
			if interface_address.ip() == address {
				tracing::debug!(
					"Found MAC address for address {:?}: {:?}",
					address,
					interface.mac_addr.as_ref().unwrap_or(&"None".to_string())
				);
				return Ok(interface.mac_addr);
			}
		}
	}

	tracing::warn!("No interface found matching address {:?}", address);
	Ok(None)
}

/// Thin wrapper around a `tokio_rustls::TlsAcceptor`, parameterized by an already-built
/// `rustls::ServerConfig` -- callers own any certificate-verifier policy (see
/// `ugs-protocol`'s lenient GameStream-compatible verifier).
pub struct TlsAcceptor {
	acceptor: TlsAcceptorTokio,
}

impl TlsAcceptor {
	pub fn from_config(config: rustls::ServerConfig) -> Self {
		Self {
			acceptor: TlsAcceptorTokio::from(Arc::new(config)),
		}
	}

	pub async fn accept(&self, connection: TcpStream) -> Result<TlsStream<TcpStream>, ()> {
		let stream = self
			.acceptor
			.accept(connection)
			.await
			.map_err(|e| tracing::warn!("TLS handshake failed: {}", e))?;
		Ok(stream)
	}
}

/// Load a `rustls::ServerConfig`'s certificate chain and private key from PEM files. Generic
/// PEM-loading only -- callers supply their own client-cert-verifier policy.
pub fn load_certs(path: &Path) -> Result<Vec<rustls::pki_types::CertificateDer<'static>>, ()> {
	let mut reader = std::io::BufReader::new(
		std::fs::File::open(path).map_err(|e| tracing::error!("Failed to open certificate file: {}", e))?,
	);
	rustls_pemfile::certs(&mut reader)
		.collect::<Result<Vec<_>, _>>()
		.map_err(|e| tracing::error!("Failed to load certificate: {}", e))
}

pub fn load_private_key(path: &Path) -> Result<rustls::pki_types::PrivateKeyDer<'static>, ()> {
	let mut reader = std::io::BufReader::new(
		std::fs::File::open(path).map_err(|e| tracing::error!("Failed to open private key file: {}", e))?,
	);
	rustls_pemfile::private_key(&mut reader)
		.map_err(|e| tracing::error!("Failed to load private key: {}", e))?
		.ok_or_else(|| tracing::error!("No private key found in file"))
}

pub fn bad_request(message: String) -> Response<Full<Bytes>> {
	Response::builder()
		.status(StatusCode::BAD_REQUEST)
		.body(Full::new(Bytes::from(message)))
		.unwrap()
}

pub fn unauthorized(message: &str) -> Response<Full<Bytes>> {
	Response::builder()
		.status(StatusCode::UNAUTHORIZED)
		.body(Full::new(Bytes::from(message.to_string())))
		.unwrap()
}

pub fn not_found() -> Response<Full<Bytes>> {
	Response::builder()
		.status(StatusCode::NOT_FOUND)
		.body(Full::new(Bytes::from("NOT FOUND")))
		.unwrap()
}

/// Format an IP address for use as the host part of an RTSP URL. IPv6 addresses must be
/// wrapped in brackets (`rtsp://[::1]:48010`) to be a valid URL.
pub fn rtsp_host(ip: IpAddr) -> String {
	match ip {
		IpAddr::V4(v4) => v4.to_string(),
		IpAddr::V6(v6) => format!("[{v6}]"),
	}
}
