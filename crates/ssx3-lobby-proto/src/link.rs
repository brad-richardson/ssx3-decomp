// SPDX-License-Identifier: GPL-3.0-or-later OR MIT
//! The race link's packets as they cross the relay, for readers that are not
//! the game (the referee): what a forwarded `O5PK` datagram holds.
//!
//! After the 4-byte `O5PK` tag comes one link packet:
//!
//! ```text
//! u16le length | kind (5) | body length | body | 16 trailing bytes
//! ```
//!
//! with `length = 4 + body length + 16`. The body is one game packet:
//!
//! ```text
//! channel | 0 | u16le total (= body length) | payload
//! ```
//!
//! Channel 0 carries the pre-race set-up messages and then one packed pad
//! sample per packet; 1 text; 2 the set-up data (the host's random state and
//! version, each side's player data); 3 control packets, of which type 4 is
//! the sync check. The trailing bytes are not read by the receiving game.

/// Tags of the datagrams the relay forwards between two enrolled players.
pub const HELLO: &[u8; 4] = b"O5HI";
pub const HELLO_ANSWER: &[u8; 4] = b"O5OK";
pub const KEEP_ALIVE: &[u8; 4] = b"O5KA";
pub const PACKET: &[u8; 4] = b"O5PK";

/// Link packet framing.
pub const LINK_HEADER: usize = 4;
pub const LINK_TRAILER: usize = 16;
pub const LINK_KIND: u8 = 5;
/// Game packet header: channel, zero, total.
pub const GAME_HEADER: usize = 4;

pub const CHANNEL_INPUT: u8 = 0;
pub const CHANNEL_TEXT: u8 = 1;
pub const CHANNEL_SETUP: u8 = 2;
pub const CHANNEL_CONTROL: u8 = 3;
pub const CHANNELS: usize = 4;

/// Control packet (channel 3) types, the payload's first byte.
pub const CONTROL_PAUSE: u8 = 0;
pub const CONTROL_RESUME: u8 = 1;
pub const CONTROL_RESYNC: u8 = 2;
pub const CONTROL_READY: u8 = 3;
pub const CONTROL_SYNC_CHECK: u8 = 4;
pub const CONTROL_QUIT: u8 = 5;
/// A control packet's payload size.
pub const CONTROL_PAYLOAD: usize = 12;

/// A pad sample has at most this many channels, one presence bit each.
pub const SAMPLE_CHANNELS: u32 = 24;

/// Why a forwarded packet is not one the game would have sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PacketError {
    TooShort,
    /// The length word does not match the datagram.
    Length,
    Kind,
    /// The body length does not fit the link packet.
    BodyLength,
    /// The game packet's total does not match its body.
    Total,
    Channel,
    /// A control packet that is not 12 bytes or has an unknown type.
    Control,
    /// A pad sample whose mask, channel count and length disagree.
    Sample,
}

impl std::fmt::Display for PacketError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            PacketError::TooShort => "too short for a link packet",
            PacketError::Length => "length word does not match the datagram",
            PacketError::Kind => "unknown link packet kind",
            PacketError::BodyLength => "body length does not fit the packet",
            PacketError::Total => "game packet total does not match its body",
            PacketError::Channel => "channel above 3",
            PacketError::Control => "control packet of the wrong size or type",
            PacketError::Sample => "pad sample mask, count and length disagree",
        })
    }
}

/// One game packet inside a link packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GamePacket<'a> {
    pub channel: u8,
    pub payload: &'a [u8],
}

impl<'a> GamePacket<'a> {
    /// The game packet in the link packet `bytes` (a forwarded datagram
    /// without its `O5PK` tag).
    pub fn parse(bytes: &'a [u8]) -> Result<GamePacket<'a>, PacketError> {
        if bytes.len() < LINK_HEADER + GAME_HEADER {
            return Err(PacketError::TooShort);
        }
        if u16::from_le_bytes([bytes[0], bytes[1]]) as usize != bytes.len() {
            return Err(PacketError::Length);
        }
        if bytes[2] != LINK_KIND {
            return Err(PacketError::Kind);
        }
        let body_len = bytes[3] as usize;
        if body_len < GAME_HEADER || LINK_HEADER + body_len > bytes.len() {
            return Err(PacketError::BodyLength);
        }
        let body = &bytes[LINK_HEADER..LINK_HEADER + body_len];
        if u16::from_le_bytes([body[2], body[3]]) as usize != body_len || body[1] != 0 {
            return Err(PacketError::Total);
        }
        if body[0] as usize >= CHANNELS {
            return Err(PacketError::Channel);
        }
        let packet = GamePacket {
            channel: body[0],
            payload: &body[GAME_HEADER..],
        };
        if packet.channel == CHANNEL_CONTROL
            && (packet.payload.len() != CONTROL_PAYLOAD || packet.payload[0] > CONTROL_QUIT)
        {
            return Err(PacketError::Control);
        }
        Ok(packet)
    }

    /// The sync check a control packet carries: (frame, checksum).
    pub fn sync_check(&self) -> Option<(u32, u32)> {
        if self.channel != CHANNEL_CONTROL || self.payload.first() != Some(&CONTROL_SYNC_CHECK) {
            return None;
        }
        let word = |at: usize| u32::from_le_bytes(self.payload[at..at + 4].try_into().unwrap());
        Some((word(4), word(8)))
    }
}

/// Check a channel-0 payload as a packed pad sample: a channel count, a
/// 24-bit presence mask, then one byte per present channel.
pub fn check_sample(payload: &[u8]) -> Result<(), PacketError> {
    if payload.len() < 4 {
        return Err(PacketError::Sample);
    }
    let count = payload[0] as u32;
    let mask = u32::from_le_bytes([payload[1], payload[2], payload[3], 0]);
    let fits = count <= SAMPLE_CHANNELS && (count == SAMPLE_CHANNELS || mask >> count == 0);
    if !fits || payload.len() != 4 + mask.count_ones() as usize {
        return Err(PacketError::Sample);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(body: &[u8]) -> Vec<u8> {
        let mut p = ((LINK_HEADER + body.len() + LINK_TRAILER) as u16)
            .to_le_bytes()
            .to_vec();
        p.push(LINK_KIND);
        p.push(body.len() as u8);
        p.extend_from_slice(body);
        p.extend_from_slice(&[0xee; LINK_TRAILER]);
        p
    }

    #[test]
    fn reads_inputs_and_sync_checks() {
        // An input packet as the relay forwards it (neutral sample).
        let input = link(&[0, 0, 8, 0, 0x18, 0, 0, 0]);
        assert_eq!(input.len(), 28);
        let p = GamePacket::parse(&input).unwrap();
        assert_eq!(
            (p.channel, p.payload),
            (CHANNEL_INPUT, &[0x18, 0, 0, 0][..])
        );
        assert_eq!(check_sample(p.payload), Ok(()));
        assert_eq!(p.sync_check(), None);
        // A sync check: type 4, frame 180, checksum.
        let check = link(&[
            3, 0, 16, 0, 4, 0x0c, 0x23, 0, 0xb4, 0, 0, 0, 0x6a, 0x0d, 0xb5, 0xf5,
        ]);
        let p = GamePacket::parse(&check).unwrap();
        assert_eq!(p.sync_check(), Some((180, 0xf5b5_0d6a)));
    }

    #[test]
    fn names_what_is_wrong() {
        let good = link(&[0, 0, 8, 0, 0x18, 0, 0, 0]);
        let with = |at: usize, v: u8| {
            let mut p = good.clone();
            p[at] = v;
            GamePacket::parse(&p).map(|_| ())
        };
        assert_eq!(GamePacket::parse(&good[..6]), Err(PacketError::TooShort));
        assert_eq!(with(0, 29), Err(PacketError::Length));
        assert_eq!(with(2, 4), Err(PacketError::Kind));
        assert_eq!(with(3, 200), Err(PacketError::BodyLength));
        assert_eq!(with(6, 9), Err(PacketError::Total));
        assert_eq!(with(4, 7), Err(PacketError::Channel));
        let control = link(&[3, 0, 16, 0, 9, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(GamePacket::parse(&control), Err(PacketError::Control));
        // Samples: two channels present, two bytes follow; anything else is wrong.
        assert_eq!(check_sample(&[0x18, 0b101, 0, 0, 0xff, 0x80]), Ok(()));
        assert_eq!(
            check_sample(&[0x18, 0b101, 0, 0, 0xff]),
            Err(PacketError::Sample)
        );
        assert_eq!(
            check_sample(&[2, 0b100, 0, 0, 0xff]),
            Err(PacketError::Sample)
        );
        assert_eq!(check_sample(&[25, 0, 0, 0]), Err(PacketError::Sample));
    }
}
