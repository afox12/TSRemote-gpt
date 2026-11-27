//! An established, mutually authenticated QUIC connection.

use std::net::SocketAddr;
use std::time::Duration;

use bytes::Bytes;
use quinn::{Connection, SendDatagramError, VarInt};
use rustls::pki_types::CertificateDer;
use tsremote_core::DeviceId;
use tsremote_protocol::datagram::Datagram;
use tsremote_security::tls::device_id_from_certificate;
use tsremote_security::{CHANNEL_BINDING_LABEL, CHANNEL_BINDING_LEN};

use crate::error::{NetworkError, Result};
use crate::framed::{FrameReader, FrameWriter};

/// Which side of the connection this endpoint is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// This side opened the connection (QUIC client).
    Initiator,
    /// This side accepted the connection (QUIC server).
    Acceptor,
}

/// Transport statistics of a connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ConnectionStats {
    /// Smoothed round-trip time measured by QUIC.
    pub rtt: Duration,
    pub sent_packets: u64,
    pub lost_packets: u64,
    pub congestion_events: u64,
    pub tx_bytes: u64,
    pub rx_bytes: u64,
}

/// A QUIC connection whose peer has proven possession of a device key.
///
/// Cloning is cheap; all clones refer to the same connection.
#[derive(Clone)]
pub struct PeerConnection {
    connection: Connection,
    peer_id: DeviceId,
    channel_binding: [u8; CHANNEL_BINDING_LEN],
    role: Role,
}

impl PeerConnection {
    /// Wraps a connection after the handshake: extracts the peer's identity
    /// from its certificate and exports the channel binding.
    pub(crate) fn establish(connection: Connection, role: Role) -> Result<Self> {
        let certificates = connection
            .peer_identity()
            .and_then(|identity| identity.downcast::<Vec<CertificateDer<'static>>>().ok())
            .ok_or(NetworkError::NoPeerIdentity)?;
        let end_entity = certificates.first().ok_or(NetworkError::NoPeerIdentity)?;
        let peer_id =
            device_id_from_certificate(end_entity).map_err(|_| NetworkError::NoPeerIdentity)?;

        let mut channel_binding = [0u8; CHANNEL_BINDING_LEN];
        connection
            .export_keying_material(&mut channel_binding, CHANNEL_BINDING_LABEL, b"")
            .map_err(|_| NetworkError::Lost("TLS keying material is unavailable".to_owned()))?;

        Ok(Self {
            connection,
            peer_id,
            channel_binding,
            role,
        })
    }

    /// Identity of the peer, proven by the TLS handshake.
    pub fn peer_device_id(&self) -> DeviceId {
        self.peer_id
    }

    /// Secret value unique to this TLS session and equal on both sides.
    pub fn channel_binding(&self) -> &[u8; CHANNEL_BINDING_LEN] {
        &self.channel_binding
    }

    pub fn role(&self) -> Role {
        self.role
    }

    pub fn remote_address(&self) -> SocketAddr {
        self.connection.remote_address()
    }

    /// Identifier that is unique among the connections of this process.
    pub fn id(&self) -> usize {
        self.connection.stable_id()
    }

    /// Smoothed round-trip time measured by QUIC.
    pub fn rtt(&self) -> Duration {
        self.connection.rtt()
    }

    pub fn stats(&self) -> ConnectionStats {
        let stats = self.connection.stats();
        ConnectionStats {
            rtt: stats.path.rtt,
            sent_packets: stats.path.sent_packets,
            lost_packets: stats.path.lost_packets,
            congestion_events: stats.path.congestion_events,
            tx_bytes: stats.udp_tx.bytes,
            rx_bytes: stats.udp_rx.bytes,
        }
    }

    /// Opens the control stream (initiator side).
    ///
    /// The peer only notices the stream once the first frame is written.
    pub async fn open_control(&self) -> Result<(FrameWriter, FrameReader)> {
        let (send, recv) = self.connection.open_bi().await?;
        Ok((FrameWriter::new(send), FrameReader::new(recv)))
    }

    /// Waits for the peer to open the control stream (acceptor side).
    pub async fn accept_control(&self) -> Result<(FrameWriter, FrameReader)> {
        let (send, recv) = self.connection.accept_bi().await?;
        Ok((FrameWriter::new(send), FrameReader::new(recv)))
    }

    /// Largest datagram payload the path currently supports, if the peer
    /// accepts datagrams at all.
    pub fn max_datagram_size(&self) -> Option<usize> {
        self.connection.max_datagram_size()
    }

    /// Sends an unreliable datagram. It may be lost or reordered.
    pub fn send_datagram(&self, datagram: &Datagram) -> Result<()> {
        let bytes = datagram.encode()?;
        self.connection
            .send_datagram(Bytes::from(bytes))
            .map_err(|e| match e {
                SendDatagramError::ConnectionLost(e) => e.into(),
                other => NetworkError::Datagram(other.to_string()),
            })
    }

    /// Receives the next datagram. Malformed datagrams are reported as
    /// [`NetworkError::Protocol`]; the connection stays usable.
    pub async fn read_datagram(&self) -> Result<Datagram> {
        let bytes = self.connection.read_datagram().await?;
        Ok(Datagram::decode(&bytes)?)
    }

    /// Closes the connection with a TSRP close code.
    pub fn close(&self, code: u32, reason: &str) {
        let reason: String = reason
            .chars()
            .filter(|c| !c.is_control())
            .take(120)
            .collect();
        self.connection
            .close(VarInt::from_u32(code), reason.as_bytes());
    }

    /// Waits until the connection ends and reports why.
    pub async fn closed(&self) -> NetworkError {
        self.connection.closed().await.into()
    }

    /// Why the connection ended; `None` while it is alive.
    pub fn close_reason(&self) -> Option<NetworkError> {
        self.connection.close_reason().map(Into::into)
    }
}

impl std::fmt::Debug for PeerConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The channel binding is deliberately left out.
        f.debug_struct("PeerConnection")
            .field("peer", &self.peer_id)
            .field("remote", &self.remote_address())
            .field("role", &self.role)
            .finish_non_exhaustive()
    }
}
