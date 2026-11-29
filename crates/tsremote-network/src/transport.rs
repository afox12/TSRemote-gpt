//! QUIC transport parameters.

use quinn::{IdleTimeout, TransportConfig, VarInt};
use tsremote_core::config::NetworkConfig;

use crate::error::{NetworkError, Result};

/// Bidirectional streams a peer may open concurrently. V0.1 uses one (the
/// control stream); the remainder is head-room for later channels.
const MAX_BIDI_STREAMS: u32 = 8;

/// Buffer for unreliable datagrams in each direction.
const DATAGRAM_BUFFER: usize = 1024 * 1024;
// Quinn's bulk-transfer default retains about 10 MB. Keep a smaller budget
// for an interactive desktop so congestion reaches the capture backpressure
// before an old movie has accumulated inside the reliable transport.
const SEND_WINDOW: u64 = 2 * 1024 * 1024;

/// Builds the transport parameters shared by listener and connector.
pub fn transport_config(config: &NetworkConfig) -> Result<TransportConfig> {
    let idle = IdleTimeout::try_from(config.idle_timeout())
        .map_err(|_| NetworkError::Config("network.idle_timeout_ms is too large".to_owned()))?;
    let mut transport = TransportConfig::default();
    transport
        .max_idle_timeout(Some(idle))
        .keep_alive_interval(Some(config.keep_alive_interval()))
        .max_concurrent_bidi_streams(VarInt::from_u32(MAX_BIDI_STREAMS))
        // Unidirectional streams are not part of TSRP 1.0.
        .max_concurrent_uni_streams(VarInt::from_u32(0))
        .send_window(SEND_WINDOW)
        .datagram_receive_buffer_size(Some(DATAGRAM_BUFFER))
        .datagram_send_buffer_size(DATAGRAM_BUFFER);
    Ok(transport)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_configuration_is_accepted() {
        transport_config(&NetworkConfig::default()).unwrap();
    }
}
