//! Reading and writing the little-endian fields of a packet.

use std::fmt;

/// Why bytes are not a packet, or a packet can't be written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// Too short, too long, or bytes left over.
    Length,
    /// Not this protocol.
    Magic,
    /// Another version of this protocol: the two sides can't play together.
    Version(u16),
    /// No message has this number.
    Kind(u8),
    /// This sender may not send this message.
    Sender(u8),
    /// The named field is outside its limits.
    Value(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Length => write!(f, "wrong packet length"),
            Error::Magic => write!(f, "not an SSX 3 race packet"),
            Error::Version(v) => write!(f, "protocol version {v}, not {}", crate::VERSION),
            Error::Kind(k) => write!(f, "unknown message {k:#04x}"),
            Error::Sender(s) => write!(f, "message not allowed from sender {s:#04x}"),
            Error::Value(field) => write!(f, "{field} out of range"),
        }
    }
}

impl std::error::Error for Error {}

/// `Ok` when `ok`, else [`Error::Value`] naming the field.
pub(crate) fn limit(ok: bool, field: &'static str) -> Result<(), Error> {
    ok.then_some(()).ok_or(Error::Value(field))
}

/// The unread rest of a packet.
pub(crate) struct Reader<'a>(pub &'a [u8]);

impl<'a> Reader<'a> {
    pub fn bytes(&mut self, n: usize) -> Result<&'a [u8], Error> {
        let (head, rest) = self.0.split_at_checked(n).ok_or(Error::Length)?;
        self.0 = rest;
        Ok(head)
    }

    pub fn array<const N: usize>(&mut self) -> Result<[u8; N], Error> {
        let (head, rest) = self.0.split_first_chunk::<N>().ok_or(Error::Length)?;
        self.0 = rest;
        Ok(*head)
    }

    pub fn u8(&mut self) -> Result<u8, Error> {
        Ok(u8::from_le_bytes(self.array()?))
    }

    pub fn u16(&mut self) -> Result<u16, Error> {
        Ok(u16::from_le_bytes(self.array()?))
    }

    pub fn u32(&mut self) -> Result<u32, Error> {
        Ok(u32::from_le_bytes(self.array()?))
    }

    pub fn u64(&mut self) -> Result<u64, Error> {
        Ok(u64::from_le_bytes(self.array()?))
    }

    /// Nothing may be left.
    pub fn end(self) -> Result<(), Error> {
        self.0.is_empty().then_some(()).ok_or(Error::Length)
    }
}

/// 64-bit FNV-1a, the hash of [`crate::settings_hash`] and
/// [`crate::StateChain`]. It finds differences between honest games; it does
/// not stop a game that lies about its own hash, and no hash would.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Fnv(pub u64);

impl Fnv {
    pub const fn new() -> Fnv {
        Fnv(0xcbf2_9ce4_8422_2325)
    }

    pub fn bytes(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0 ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3);
        }
    }

    pub fn u32(&mut self, v: u32) {
        self.bytes(&v.to_le_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The published test values of 64-bit FNV-1a.
    #[test]
    fn fnv_matches_its_reference_values() {
        for (text, want) in [
            ("", 0xcbf2_9ce4_8422_2325),
            ("a", 0xaf63_dc4c_8601_ec8c),
            ("foobar", 0x8594_4171_f739_67e8),
        ] {
            let mut h = Fnv::new();
            h.bytes(text.as_bytes());
            assert_eq!(h.0, want, "{text:?}");
        }
    }
}
