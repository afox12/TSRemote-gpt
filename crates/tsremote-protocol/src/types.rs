//! Small value types shared by several messages.
//!
//! Numeric codes are modelled as "open" newtypes instead of Rust enums so
//! that a value introduced by a newer protocol revision can still be decoded,
//! logged and answered by an older build.

use std::fmt;

use serde::{Deserialize, Serialize};

macro_rules! flag_set {
    (
        $(#[$meta:meta])*
        $name:ident {
            $( $(#[$fmeta:meta])* $flag:ident = $bit:expr => $label:expr ),+ $(,)?
        }
    ) => {
        $(#[$meta])*
        #[derive(Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(u32);

        impl $name {
            $( $(#[$fmeta])* pub const $flag: $name = $name($bit); )+

            /// The empty set.
            pub const NONE: $name = $name(0);

            const LABELS: &'static [(u32, &'static str)] = &[ $( ($bit, $label) ),+ ];

            /// Builds a set from raw bits. Unknown bits are preserved so that
            /// flags defined by newer builds survive a round trip.
            pub const fn from_bits(bits: u32) -> Self {
                Self(bits)
            }

            pub const fn bits(self) -> u32 {
                self.0
            }

            pub const fn is_empty(self) -> bool {
                self.0 == 0
            }

            /// `true` when every flag of `other` is present in `self`.
            pub const fn contains(self, other: Self) -> bool {
                self.0 & other.0 == other.0
            }

            pub const fn union(self, other: Self) -> Self {
                Self(self.0 | other.0)
            }

            pub const fn intersection(self, other: Self) -> Self {
                Self(self.0 & other.0)
            }

            /// `self` with every flag of `other` removed.
            pub const fn without(self, other: Self) -> Self {
                Self(self.0 & !other.0)
            }

            /// Names of the flags that are set and known to this build.
            pub fn labels(self) -> Vec<&'static str> {
                Self::LABELS
                    .iter()
                    .filter(|(bit, _)| self.0 & bit != 0)
                    .map(|(_, label)| *label)
                    .collect()
            }

            /// Looks a flag up by its label (as produced by [`Self::labels`]).
            pub fn from_label(label: &str) -> Option<Self> {
                Self::LABELS.iter().find(|(_, l)| *l == label).map(|(bit, _)| Self(*bit))
            }

            /// All flags known to this build.
            pub fn all_known() -> Self {
                Self(Self::LABELS.iter().fold(0, |acc, (bit, _)| acc | bit))
            }
        }

        impl std::ops::BitOr for $name {
            type Output = Self;
            fn bitor(self, rhs: Self) -> Self {
                self.union(rhs)
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                let labels = self.labels();
                if labels.is_empty() {
                    return f.write_str("none");
                }
                f.write_str(&labels.join(","))
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}({:#x}: {})", stringify!($name), self.0, self)
            }
        }
    };
}

macro_rules! open_enum {
    (
        $(#[$meta:meta])*
        $name:ident : $repr:ty {
            $( $(#[$vmeta:meta])* $variant:ident = $value:expr => $label:expr ),+ $(,)?
        }
    ) => {
        $(#[$meta])*
        #[derive(Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(pub $repr);

        impl $name {
            $( $(#[$vmeta])* pub const $variant: $name = $name($value); )+

            /// Stable lower-case name, or `"unknown"` for a value this build
            /// does not know.
            pub fn name(self) -> &'static str {
                match self.0 {
                    $( $value => $label, )+
                    _ => "unknown",
                }
            }

            /// Whether this build assigns a meaning to the value.
            // The assigned values are listed one by one: they are not
            // required to stay contiguous as the protocol grows.
            #[allow(clippy::manual_range_patterns)]
            pub fn is_known(self) -> bool {
                matches!(self.0, $( $value )|+)
            }

            pub const fn code(self) -> $repr {
                self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                if self.is_known() {
                    f.write_str(self.name())
                } else {
                    write!(f, "unknown({})", self.0)
                }
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}({}: {})", stringify!($name), self.0, self.name())
            }
        }
    };
}

flag_set! {
    /// Features a build implements, announced in the hello exchange.
    ///
    /// Bits 8.. are reserved for the remote-desktop features of later
    /// versions; this build never sets them.
    Capabilities {
        /// Text messages on the control stream.
        TEXT = 1 << 0 => "text",
        /// Unreliable datagram probes (path and loss measurement).
        DATAGRAM_PROBE = 1 << 1 => "datagram-probe",
        /// Sessions can be resumed after a connection loss.
        SESSION_RESUME = 1 << 2 => "session-resume",
        /// The device can share its screen as H.264 video.
        VIDEO = 1 << 8 => "video",
        /// The device accepts keyboard and mouse events.
        INPUT = 1 << 9 => "input",
        /// The sound of the sharing device, as datagrams.
        AUDIO = 1 << 10 => "audio",
        /// Clipboard text between a device and its viewer.
        CLIPBOARD = 1 << 11 => "clipboard",
        /// Files sent to the peer on streams of their own.
        FILE_TRANSFER = 1 << 12 => "file-transfer",
        /// TSRP 1.1: temporary Windows display modes and sleep prevention.
        DESKTOP_SETTINGS = 1 << 13 => "desktop-settings",
        /// Per-view lock-on-end policy supported by the controlled agent.
        REMOTE_SECURITY = 1 << 14 => "remote-security",
        /// TSRP 1.2: microphone tunnel to an explicitly selected audio output.
        MICROPHONE = 1 << 15 => "microphone",
        /// TSRP 1.2: complete mode lists, beyond the legacy 256-mode limit.
        EXTENDED_DISPLAY_MODES = 1 << 16 => "extended-display-modes",
        /// TSRP 1.3: per-view speaker mute and virtual-display availability.
        HOST_DEVICES = 1 << 18 => "host-devices",
        /// TSRP 1.4: install the pinned virtual display driver on the host.
        VIRTUAL_DISPLAY_INSTALL = 1 << 19 => "virtual-display-install",
        /// TSRP 1.5: Windows display topology, virtual targets and per-monitor scale.
        HOST_DISPLAYS = 1 << 20 => "host-displays",
        /// Current Tailscale node identity and per-node authorization replace
        /// manual pairing. Proofs remain bound to the mutually authenticated TLS channel.
        TAILNET_AUTH = 1 << 17 => "tailnet-auth",
    }
}

impl Capabilities {
    /// Capabilities implemented by this build.
    pub const fn current() -> Self {
        Self(
            Self::TEXT.0
                | Self::DATAGRAM_PROBE.0
                | Self::SESSION_RESUME.0
                | Self::VIDEO.0
                | Self::INPUT.0
                | Self::AUDIO.0
                | Self::CLIPBOARD.0
                | Self::FILE_TRANSFER.0
                | Self::DESKTOP_SETTINGS.0
                | Self::REMOTE_SECURITY.0
                | Self::MICROPHONE.0
                | Self::EXTENDED_DISPLAY_MODES.0
                | Self::HOST_DEVICES.0
                | Self::VIRTUAL_DISPLAY_INSTALL.0
                | Self::HOST_DISPLAYS.0
                | Self::TAILNET_AUTH.0,
        )
    }
}

flag_set! {
    /// What a paired device is allowed to do on this device.
    ///
    /// Bits 8.. are reserved for later versions and are not enforced yet
    /// because the corresponding features do not exist.
    Permissions {
        /// The device may open a session to this device.
        INCOMING_SESSION = 1 << 0 => "incoming-session",
        /// The device may view the screen.
        VIEW_SCREEN = 1 << 8 => "view-screen",
        /// The device may control keyboard and mouse.
        CONTROL_INPUT = 1 << 9 => "control-input",
        /// The device may hear the sound of this device while it views the screen.
        AUDIO = 1 << 10 => "audio",
        /// The device may exchange clipboard text while it views the screen.
        CLIPBOARD = 1 << 11 => "clipboard",
        /// The device may send files to this device.
        FILE_TRANSFER = 1 << 12 => "file-transfer",
        /// Reserved for V1.0: connect while no user is present.
        UNATTENDED = 1 << 13 => "unattended",
    }
}

impl Permissions {
    /// What a device is allowed to do after it paired with a code shown
    /// on this device: connect, see the screen and control it.
    pub const fn granted_by_pairing() -> Self {
        Self(
            Self::INCOMING_SESSION.0
                | Self::VIEW_SCREEN.0
                | Self::CONTROL_INPUT.0
                | Self::AUDIO.0
                | Self::CLIPBOARD.0
                | Self::FILE_TRANSFER.0,
        )
    }
}

open_enum! {
    /// Machine readable error codes carried by an `Error` message.
    ErrorCode: u16 {
        /// The peer sent something that violates the protocol.
        PROTOCOL_VIOLATION = 1 => "protocol_violation",
        /// No protocol version is supported by both peers.
        UNSUPPORTED_VERSION = 2 => "unsupported_version",
        /// The connecting device is not paired with this device (never
        /// paired, or its pairing was revoked).
        NOT_PAIRED = 3 => "not_paired",
        /// The authentication proof did not verify.
        AUTH_FAILED = 4 => "auth_failed",
        /// The device is paired but lacks the required permission.
        PERMISSION_DENIED = 5 => "permission_denied",
        /// No pairing code is currently active on this device.
        PAIRING_UNAVAILABLE = 6 => "pairing_unavailable",
        /// The pairing code was wrong.
        PAIRING_FAILED = 7 => "pairing_failed",
        /// Too many wrong pairing codes; the code was invalidated.
        PAIRING_LOCKED = 8 => "pairing_locked",
        /// The pairing code expired.
        PAIRING_EXPIRED = 9 => "pairing_expired",
        /// The session to resume does not exist any more.
        SESSION_NOT_FOUND = 10 => "session_not_found",
        /// The device cannot accept more sessions or connections.
        LIMIT_REACHED = 11 => "limit_reached",
        /// A deadline expired.
        TIMEOUT = 12 => "timeout",
        /// The device is shutting down.
        SHUTTING_DOWN = 13 => "shutting_down",
        /// An internal error occurred on the peer.
        INTERNAL = 14 => "internal",
        /// The connection does not come from the Tailscale node this device
        /// was paired with, or not from a known tailnet node at all.
        TAILSCALE_IDENTITY = 15 => "tailscale_identity",
        /// A message exceeded the permitted size.
        MESSAGE_TOO_LARGE = 16 => "message_too_large",
        /// The message is not valid in the current state.
        UNEXPECTED_MESSAGE = 17 => "unexpected_message",
        /// The device identity claimed in the hello does not match the TLS
        /// identity of the connection.
        IDENTITY_MISMATCH = 18 => "identity_mismatch",
    }
}

open_enum! {
    /// Why a session was closed.
    CloseReason: u16 {
        /// The local user ended the session.
        USER = 1 => "user",
        /// The device is shutting down.
        SHUTDOWN = 2 => "shutdown",
        /// The pairing was revoked while the session was active.
        REVOKED = 3 => "revoked",
        /// The peer stopped answering heartbeats.
        TIMEOUT = 4 => "timeout",
        /// A newer session from the same device replaced this one.
        REPLACED = 5 => "replaced",
        /// The session ended because of an error.
        ERROR = 6 => "error",
        /// A one-shot operation (ping, probe) finished.
        COMPLETED = 7 => "completed",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flag_operations() {
        let caps = Capabilities::TEXT | Capabilities::SESSION_RESUME;
        assert!(caps.contains(Capabilities::TEXT));
        assert!(!caps.contains(Capabilities::DATAGRAM_PROBE));
        assert!(caps.contains(Capabilities::NONE));
        assert_eq!(
            caps.without(Capabilities::TEXT),
            Capabilities::SESSION_RESUME
        );
        assert_eq!(caps.intersection(Capabilities::TEXT), Capabilities::TEXT);
        assert!(Capabilities::NONE.is_empty());
    }

    #[test]
    fn current_capabilities_exclude_future_features() {
        let current = Capabilities::current();
        for implemented in [
            Capabilities::TEXT,
            Capabilities::DATAGRAM_PROBE,
            Capabilities::SESSION_RESUME,
            Capabilities::VIDEO,
            Capabilities::INPUT,
        ] {
            assert!(
                current.contains(implemented),
                "{implemented} is implemented"
            );
        }
        assert!(current.contains(Capabilities::AUDIO));
        let granted = Permissions::granted_by_pairing();
        assert!(current.contains(Capabilities::CLIPBOARD));
        assert!(granted.contains(
            Permissions::VIEW_SCREEN | Permissions::CONTROL_INPUT | Permissions::CLIPBOARD
        ));
        assert!(current.contains(Capabilities::FILE_TRANSFER));
        assert!(granted.contains(Permissions::FILE_TRANSFER));
        assert!(granted.contains(Permissions::AUDIO));
        assert!(!granted.contains(Permissions::UNATTENDED));
    }

    #[test]
    fn flag_labels() {
        assert_eq!(Permissions::NONE.to_string(), "none");
        assert_eq!(
            Permissions::INCOMING_SESSION.to_string(),
            "incoming-session"
        );
        assert_eq!(
            (Permissions::INCOMING_SESSION | Permissions::CLIPBOARD).labels(),
            vec!["incoming-session", "clipboard"]
        );
        assert_eq!(
            Permissions::from_label("clipboard"),
            Some(Permissions::CLIPBOARD)
        );
        assert_eq!(Permissions::from_label("nope"), None);
        assert!(Permissions::all_known().contains(Permissions::UNATTENDED));
    }

    #[test]
    fn unknown_flag_bits_survive() {
        let raw = Capabilities::from_bits(0x8000_0001);
        assert_eq!(raw.bits(), 0x8000_0001);
        assert_eq!(raw.labels(), vec!["text"]);
    }

    #[test]
    fn open_enum_names() {
        assert_eq!(ErrorCode::NOT_PAIRED.name(), "not_paired");
        assert_eq!(ErrorCode::NOT_PAIRED.to_string(), "not_paired");
        assert!(ErrorCode::NOT_PAIRED.is_known());
        let future = ErrorCode(60000);
        assert!(!future.is_known());
        assert_eq!(future.to_string(), "unknown(60000)");
        assert_eq!(CloseReason::USER.code(), 1);
    }

    #[test]
    fn error_codes_are_unique() {
        let mut seen = std::collections::HashSet::new();
        for code in 1..=18u16 {
            assert!(ErrorCode(code).is_known(), "code {code} should be assigned");
            assert!(
                seen.insert(ErrorCode(code).name()),
                "duplicate name for {code}"
            );
        }
        assert!(!ErrorCode(0).is_known());
        assert!(!ErrorCode(19).is_known());
    }
}
