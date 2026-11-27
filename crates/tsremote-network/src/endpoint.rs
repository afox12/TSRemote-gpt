//! QUIC endpoints: the listener and the connector.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use quinn::{Endpoint, TransportConfig, VarInt};
use tsremote_core::DeviceId;
use tsremote_core::config::NetworkConfig;
use tsremote_protocol::TLS_SERVER_NAME;
use tsremote_security::{DeviceIdentity, tls};

use crate::connection::{PeerConnection, Role};
use crate::error::{NetworkError, Result};
use crate::transport::transport_config;

fn config_error(e: impl std::fmt::Display) -> NetworkError {
    NetworkError::Config(e.to_string())
}

/// Accepts QUIC connections on one explicit local address.
pub struct Listener {
    endpoint: Endpoint,
    local_addr: SocketAddr,
}

impl Listener {
    /// Binds the listener to `addr`.
    ///
    /// A wildcard address (`0.0.0.0`, `::`) is refused: TS Remote only ever
    /// listens on the Tailscale address (or on loopback for development).
    pub fn bind(
        addr: SocketAddr,
        identity: &DeviceIdentity,
        config: &NetworkConfig,
    ) -> Result<Self> {
        if addr.ip().is_unspecified() {
            return Err(NetworkError::Config(
                "refusing to listen on all interfaces; bind to the Tailscale address".to_owned(),
            ));
        }
        let crypto =
            QuicServerConfig::try_from(tls::server_config(identity).map_err(config_error)?)
                .map_err(config_error)?;
        let mut server = quinn::ServerConfig::with_crypto(Arc::new(crypto));
        server
            .transport_config(Arc::new(transport_config(config)?))
            // Bounds the handshakes in progress at the same time.
            .max_incoming(config.max_connections as usize);
        let endpoint =
            Endpoint::server(server, addr).map_err(|source| NetworkError::Bind { addr, source })?;
        let local_addr = endpoint
            .local_addr()
            .map_err(|source| NetworkError::Bind { addr, source })?;
        Ok(Self {
            endpoint,
            local_addr,
        })
    }

    /// Address the listener is bound to (with the actual port).
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Waits for the next connection attempt. `None` after [`Listener::close`].
    pub async fn accept(&self) -> Option<IncomingConnection> {
        self.endpoint.accept().await.map(IncomingConnection)
    }

    /// Number of connections currently open on this listener.
    pub fn open_connections(&self) -> usize {
        self.endpoint.open_connections()
    }

    /// Stops accepting and closes every connection with `code`.
    pub fn close(&self, code: u32, reason: &str) {
        self.endpoint
            .close(VarInt::from_u32(code), reason.as_bytes());
    }

    /// Waits until all connections have been shut down cleanly.
    pub async fn wait_idle(&self) {
        self.endpoint.wait_idle().await;
    }
}

/// A connection attempt that has not completed its handshake yet.
pub struct IncomingConnection(quinn::Incoming);

impl IncomingConnection {
    /// Source address of the attempt. Not yet proven to be reachable.
    pub fn remote_address(&self) -> SocketAddr {
        self.0.remote_address()
    }

    /// Rejects the attempt with a QUIC `CONNECTION_REFUSED`.
    pub fn refuse(self) {
        self.0.refuse();
    }

    /// Drops the attempt without answering.
    pub fn ignore(self) {
        self.0.ignore();
    }

    /// Completes the TLS handshake. The peer must prove possession of a
    /// device key; which device it is can then be read from the connection.
    pub async fn accept(self, handshake_timeout: Duration) -> Result<PeerConnection> {
        let addr = self.0.remote_address();
        let connecting = self.0.accept()?;
        let connection = tokio::time::timeout(handshake_timeout, connecting)
            .await
            .map_err(|_| NetworkError::ConnectTimeout {
                addr,
                after: handshake_timeout,
            })??;
        PeerConnection::establish(connection, Role::Acceptor)
    }
}

/// Opens outgoing QUIC connections.
pub struct Connector {
    endpoint: Endpoint,
    transport: Arc<TransportConfig>,
    connect_timeout: Duration,
}

impl Connector {
    /// Creates a connector whose socket is bound to `local_ip` (ephemeral
    /// port), so that outgoing packets leave through that interface only.
    pub fn bind(local_ip: IpAddr, config: &NetworkConfig) -> Result<Self> {
        if local_ip.is_unspecified() {
            return Err(NetworkError::Config(
                "refusing to bind the connector to all interfaces".to_owned(),
            ));
        }
        let addr = SocketAddr::new(local_ip, 0);
        let endpoint =
            Endpoint::client(addr).map_err(|source| NetworkError::Bind { addr, source })?;
        Ok(Self {
            endpoint,
            transport: Arc::new(transport_config(config)?),
            connect_timeout: config.connect_timeout(),
        })
    }

    /// Connects to `remote`.
    ///
    /// With `expected` set, the handshake fails with
    /// [`NetworkError::IdentityMismatch`] unless the peer owns exactly that
    /// device key. Pass `None` only to pair with a not yet known device.
    pub async fn connect(
        &self,
        identity: &DeviceIdentity,
        remote: SocketAddr,
        expected: Option<DeviceId>,
    ) -> Result<PeerConnection> {
        let crypto = QuicClientConfig::try_from(
            tls::client_config(identity, expected).map_err(config_error)?,
        )
        .map_err(config_error)?;
        let mut client = quinn::ClientConfig::new(Arc::new(crypto));
        client.transport_config(self.transport.clone());

        let connecting = self
            .endpoint
            .connect_with(client, remote, TLS_SERVER_NAME)
            .map_err(|e| NetworkError::Connect {
                addr: remote,
                reason: e.to_string(),
            })?;
        let connection = tokio::time::timeout(self.connect_timeout, connecting)
            .await
            .map_err(|_| NetworkError::ConnectTimeout {
                addr: remote,
                after: self.connect_timeout,
            })??;
        let connection = PeerConnection::establish(connection, Role::Initiator)?;

        // The TLS verifier already enforced the pin; check again so that a
        // future change to the verifier cannot silently remove the guarantee.
        if expected.is_some_and(|id| id != connection.peer_device_id()) {
            connection.close(
                tsremote_protocol::close_code::UNAUTHORIZED,
                "identity mismatch",
            );
            return Err(NetworkError::IdentityMismatch);
        }
        Ok(connection)
    }

    /// Closes every connection opened through this connector.
    pub fn close(&self, code: u32, reason: &str) {
        self.endpoint
            .close(VarInt::from_u32(code), reason.as_bytes());
    }

    pub async fn wait_idle(&self) {
        self.endpoint.wait_idle().await;
    }
}
