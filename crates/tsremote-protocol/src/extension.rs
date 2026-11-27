//! Extension block: typed, length-prefixed fields that can be added to any
//! frame without changing the message structures.
//!
//! ```text
//! block      = block_len (u16) | extension*
//! extension  = type (u16) | len (u16) | data (len bytes)
//! ```
//!
//! An extension whose type has the high bit set is *critical*: a receiver
//! that does not understand it must reject the frame. Unknown non-critical
//! extensions are kept but otherwise ignored, which lets newer peers attach
//! optional information for older ones to skip.

use crate::error::ProtocolError;
use crate::limits::{MAX_EXTENSION_BLOCK, MAX_EXTENSION_DATA, MAX_EXTENSIONS};

/// High bit of the extension type marks it as critical.
pub const CRITICAL_BIT: u16 = 0x8000;

/// Extension types assigned in TSRP 1.0.
pub mod ext_type {
    /// 16 random bytes correlating the log lines of both peers for one
    /// connection attempt. Non-critical.
    pub const TRACE_ID: u16 = 0x0001;
}

/// One extension field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Extension {
    pub ext_type: u16,
    pub data: Vec<u8>,
}

impl Extension {
    pub fn new(ext_type: u16, data: impl Into<Vec<u8>>) -> Self {
        Self {
            ext_type,
            data: data.into(),
        }
    }

    /// Trace-id extension.
    pub fn trace_id(id: [u8; 16]) -> Self {
        Self::new(ext_type::TRACE_ID, id.to_vec())
    }

    pub fn is_critical(&self) -> bool {
        self.ext_type & CRITICAL_BIT != 0
    }

    /// Whether this build assigns a meaning to the extension type.
    pub fn is_known(&self) -> bool {
        matches!(self.ext_type, ext_type::TRACE_ID)
    }

    fn validate(&self) -> Result<(), ProtocolError> {
        if self.data.len() > MAX_EXTENSION_DATA {
            return Err(ProtocolError::Extension(format!(
                "extension {:#06x} carries {} bytes, limit is {MAX_EXTENSION_DATA}",
                self.ext_type,
                self.data.len()
            )));
        }
        match self.ext_type {
            ext_type::TRACE_ID if self.data.len() != 16 => Err(ProtocolError::Extension(
                "trace id extension must be exactly 16 bytes".to_owned(),
            )),
            _ if !self.is_known() && self.is_critical() => Err(ProtocolError::Extension(format!(
                "unknown critical extension {:#06x}",
                self.ext_type
            ))),
            _ => Ok(()),
        }
    }
}

/// Returns the trace id carried in `extensions`, if any.
pub fn find_trace_id(extensions: &[Extension]) -> Option<[u8; 16]> {
    extensions
        .iter()
        .find(|e| e.ext_type == ext_type::TRACE_ID)
        .and_then(|e| <[u8; 16]>::try_from(e.data.as_slice()).ok())
}

fn check_set(extensions: &[Extension]) -> Result<(), ProtocolError> {
    if extensions.len() > MAX_EXTENSIONS {
        return Err(ProtocolError::Extension(format!(
            "{} extensions, limit is {MAX_EXTENSIONS}",
            extensions.len()
        )));
    }
    for (i, ext) in extensions.iter().enumerate() {
        ext.validate()?;
        if extensions[..i]
            .iter()
            .any(|other| other.ext_type == ext.ext_type)
        {
            return Err(ProtocolError::Extension(format!(
                "duplicate extension {:#06x}",
                ext.ext_type
            )));
        }
    }
    Ok(())
}

/// Appends the encoded extension block to `out`.
pub(crate) fn encode_block(
    extensions: &[Extension],
    out: &mut Vec<u8>,
) -> Result<(), ProtocolError> {
    check_set(extensions)?;
    let body_len: usize = extensions.iter().map(|e| 4 + e.data.len()).sum();
    if body_len > MAX_EXTENSION_BLOCK {
        return Err(ProtocolError::Extension(format!(
            "extension block of {body_len} bytes exceeds {MAX_EXTENSION_BLOCK}"
        )));
    }
    out.extend_from_slice(&(body_len as u16).to_be_bytes());
    for ext in extensions {
        out.extend_from_slice(&ext.ext_type.to_be_bytes());
        out.extend_from_slice(&(ext.data.len() as u16).to_be_bytes());
        out.extend_from_slice(&ext.data);
    }
    Ok(())
}

/// Parses the extension block at the start of `payload`.
///
/// Returns the extensions and the number of bytes consumed.
pub(crate) fn decode_block(payload: &[u8]) -> Result<(Vec<Extension>, usize), ProtocolError> {
    let Some(len_bytes) = payload.get(..2) else {
        return Err(ProtocolError::Truncated {
            needed: 2,
            available: payload.len(),
        });
    };
    let block_len = usize::from(u16::from_be_bytes([len_bytes[0], len_bytes[1]]));
    if block_len > MAX_EXTENSION_BLOCK {
        return Err(ProtocolError::Extension(format!(
            "extension block of {block_len} bytes exceeds {MAX_EXTENSION_BLOCK}"
        )));
    }
    let Some(mut rest) = payload.get(2..2 + block_len) else {
        return Err(ProtocolError::Truncated {
            needed: 2 + block_len,
            available: payload.len(),
        });
    };

    let mut extensions = Vec::new();
    while !rest.is_empty() {
        if extensions.len() >= MAX_EXTENSIONS {
            return Err(ProtocolError::Extension(format!(
                "more than {MAX_EXTENSIONS} extensions"
            )));
        }
        let Some(head) = rest.get(..4) else {
            return Err(ProtocolError::Extension(
                "truncated extension header".to_owned(),
            ));
        };
        let ext_type = u16::from_be_bytes([head[0], head[1]]);
        let len = usize::from(u16::from_be_bytes([head[2], head[3]]));
        if len > MAX_EXTENSION_DATA {
            return Err(ProtocolError::Extension(format!(
                "extension {ext_type:#06x} carries {len} bytes, limit is {MAX_EXTENSION_DATA}"
            )));
        }
        let Some(data) = rest.get(4..4 + len) else {
            return Err(ProtocolError::Extension(
                "truncated extension data".to_owned(),
            ));
        };
        extensions.push(Extension {
            ext_type,
            data: data.to_vec(),
        });
        rest = &rest[4 + len..];
    }
    check_set(&extensions)?;
    Ok((extensions, 2 + block_len))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode(extensions: &[Extension]) -> Vec<u8> {
        let mut out = Vec::new();
        encode_block(extensions, &mut out).unwrap();
        out
    }

    #[test]
    fn round_trip() {
        let exts = vec![
            Extension::trace_id([9; 16]),
            Extension::new(0x0123, vec![1, 2, 3]),
        ];
        let bytes = encode(&exts);
        let (decoded, used) = decode_block(&bytes).unwrap();
        assert_eq!(decoded, exts);
        assert_eq!(used, bytes.len());
        assert_eq!(find_trace_id(&decoded), Some([9; 16]));
    }

    #[test]
    fn empty_block() {
        let bytes = encode(&[]);
        assert_eq!(bytes, [0, 0]);
        let (decoded, used) = decode_block(&bytes).unwrap();
        assert!(decoded.is_empty());
        assert_eq!(used, 2);
    }

    #[test]
    fn unknown_non_critical_is_kept() {
        let bytes = encode(&[Extension::new(0x7abc, vec![5; 10])]);
        let (decoded, _) = decode_block(&bytes).unwrap();
        assert_eq!(decoded.len(), 1);
        assert!(!decoded[0].is_known());
    }

    #[test]
    fn unknown_critical_is_rejected() {
        // Build the block by hand because the encoder refuses it as well.
        let mut bytes = vec![0, 6];
        bytes.extend_from_slice(&0x8abc_u16.to_be_bytes());
        bytes.extend_from_slice(&2u16.to_be_bytes());
        bytes.extend_from_slice(&[1, 2]);
        assert!(matches!(
            decode_block(&bytes),
            Err(ProtocolError::Extension(_))
        ));
        let mut out = Vec::new();
        assert!(encode_block(&[Extension::new(0x8abc, vec![1, 2])], &mut out).is_err());
    }

    #[test]
    fn duplicates_are_rejected() {
        let mut bytes = vec![0, 12];
        for _ in 0..2 {
            bytes.extend_from_slice(&0x0100_u16.to_be_bytes());
            bytes.extend_from_slice(&2u16.to_be_bytes());
            bytes.extend_from_slice(&[1, 2]);
        }
        assert!(matches!(
            decode_block(&bytes),
            Err(ProtocolError::Extension(_))
        ));
    }

    #[test]
    fn truncated_inputs() {
        assert!(matches!(
            decode_block(&[0]),
            Err(ProtocolError::Truncated { .. })
        ));
        // Announces 10 bytes but only 3 follow.
        assert!(matches!(
            decode_block(&[0, 10, 1, 2, 3]),
            Err(ProtocolError::Truncated { .. })
        ));
        // Extension header cut short inside the block.
        assert!(matches!(
            decode_block(&[0, 3, 0, 1, 0]),
            Err(ProtocolError::Extension(_))
        ));
        // Extension data longer than the block.
        assert!(matches!(
            decode_block(&[0, 5, 0x01, 0x00, 0, 9, 1]),
            Err(ProtocolError::Extension(_))
        ));
    }

    #[test]
    fn oversized_block_is_rejected_before_parsing() {
        let len = (MAX_EXTENSION_BLOCK + 1) as u16;
        let mut bytes = len.to_be_bytes().to_vec();
        bytes.resize(2 + usize::from(len), 0);
        assert!(matches!(
            decode_block(&bytes),
            Err(ProtocolError::Extension(_))
        ));
    }

    #[test]
    fn wrong_trace_id_length_is_rejected() {
        let mut out = Vec::new();
        assert!(encode_block(&[Extension::new(ext_type::TRACE_ID, vec![1; 4])], &mut out).is_err());
    }

    #[test]
    fn too_many_extensions() {
        let exts: Vec<_> = (0..=MAX_EXTENSIONS as u16)
            .map(|i| Extension::new(0x0200 + i, vec![]))
            .collect();
        let mut out = Vec::new();
        assert!(encode_block(&exts, &mut out).is_err());
    }
}
