use std::fmt;

use serde::{Serialize, Serializer};

/// The id of a trace: 16 random bytes. JSON shows it as 32 lowercase hex characters.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct TraceId([u8; 16]);

/// The id of a span: 8 random bytes. JSON shows it as 16 lowercase hex characters.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct SpanId([u8; 8]);

impl TraceId {
    /// Creates a random id. It is never all zeros, because OTLP treats an all-zero
    /// id as invalid.
    pub fn random() -> Self {
        Self(fastrand::u128(1..).to_be_bytes())
    }

    /// Creates an id from its raw bytes, for example a fixed id in a test. OTLP
    /// treats an id of only zero bytes as invalid.
    pub const fn from_bytes(bytes: [u8; 16]) -> Self {
        Self(bytes)
    }

    /// Reads an id from 32 lowercase hex characters, like in a `traceparent` header.
    /// Returns `None` for anything else, and for the all-zero id.
    pub fn from_hex(hex: &str) -> Option<Self> {
        parse_hex(hex).map(Self).filter(|id| id.0 != [0; 16])
    }

    /// Returns the 16 bytes of the id, as protobuf sends them.
    pub(crate) fn to_vec(self) -> Vec<u8> {
        self.0.to_vec()
    }
}

impl SpanId {
    /// Creates a random id. It is never all zeros, because OTLP treats an all-zero
    /// id as invalid.
    pub fn random() -> Self {
        Self(fastrand::u64(1..).to_be_bytes())
    }

    /// Creates an id from its raw bytes, for example a fixed id in a test. OTLP
    /// treats an id of only zero bytes as invalid.
    pub const fn from_bytes(bytes: [u8; 8]) -> Self {
        Self(bytes)
    }

    /// Reads an id from 16 lowercase hex characters, like in a `traceparent` header.
    /// Returns `None` for anything else, and for the all-zero id.
    pub fn from_hex(hex: &str) -> Option<Self> {
        parse_hex(hex).map(Self).filter(|id| id.0 != [0; 8])
    }

    /// Returns the 8 bytes of the id, as protobuf sends them.
    pub(crate) fn to_vec(self) -> Vec<u8> {
        self.0.to_vec()
    }
}

/// Reads exactly `N` bytes from `2 * N` lowercase hex characters.
///
/// Returns `None` for any other length, and for uppercase letters, signs or spaces.
/// W3C trace context requires lowercase hex, so all its parts use this rule.
pub fn parse_hex<const N: usize>(hex: &str) -> Option<[u8; N]> {
    let digits = hex.as_bytes();
    if digits.len() != N * 2 {
        return None;
    }

    let (pairs, _) = digits.as_chunks::<2>();
    let mut bytes = [0; N];
    for (byte, [high, low]) in bytes.iter_mut().zip(pairs) {
        *byte = (nibble(*high)? << 4) | nibble(*low)?;
    }

    Some(bytes)
}

/// Returns the value of one lowercase hex digit.
fn nibble(digit: u8) -> Option<u8> {
    match digit {
        b'0'..=b'9' => Some(digit - b'0'),
        b'a'..=b'f' => Some(digit - b'a' + 10),
        _ => None,
    }
}

/// Writes bytes as lowercase hex, two characters for each byte.
fn write_hex(f: &mut fmt::Formatter<'_>, bytes: &[u8]) -> fmt::Result {
    bytes.iter().try_for_each(|byte| write!(f, "{byte:02x}"))
}

impl fmt::Display for TraceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_hex(f, &self.0)
    }
}

impl fmt::Display for SpanId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_hex(f, &self.0)
    }
}

impl fmt::Debug for TraceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "TraceId({self})")
    }
}

impl fmt::Debug for SpanId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SpanId({self})")
    }
}

impl Serialize for TraceId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl Serialize for SpanId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}
