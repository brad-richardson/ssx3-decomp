//! The packet around every message, and the messages that are only a few
//! numbers. One packet is one datagram.

use crate::handshake::{Hello, Mismatch};
use crate::input::Input;
use crate::wire::{limit, Error, Reader};

const MAGIC: &[u8; 4] = b"S3NP";
/// The protocol's version. The magic and the version keep their place in
/// every version, so any two can tell that they differ.
pub const VERSION: u16 = 1;
/// The bytes before the message.
pub const HEADER_BYTES: usize = 40;
/// The largest packet: with the IP and UDP headers it stays under what any
/// usual path carries in one piece.
pub const MAX_PACKET: usize = 1200;
/// The riders a race can have. Version 1 is played by two.
pub const MAX_PLAYERS: u8 = 6;
/// The sender number of the relay; players are 0 to [`MAX_PLAYERS`] - 1.
pub const RELAY: u8 = 0xff;
/// No race reaches this tick (38 hours at 120 Hz); tick arithmetic below it
/// can't overflow.
pub const MAX_TICK: u32 = 0xff_ffff;
/// The block the game exchanges about each player (`BENetworkInt_PackPlayerData`).
pub const PLAYER_DATA_BYTES: usize = 0xc44;

/// `held` in a packet sent before anything was received.
const NOTHING_HELD: u32 = u32::MAX;

/// One packet. Times are the sender's own clock in microseconds, which may
/// start anywhere and wraps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Packet {
    /// The race, as the lobby named it.
    pub session: [u8; 16],
    /// The player's slot, or [`RELAY`].
    pub sender: u8,
    /// The next input tick the sender still needs: it has every player's
    /// input below it. Samples under it need not be sent again.
    pub need_tick: u32,
    /// When the packet was sent.
    pub sent: u32,
    /// The latest packet received from the other side, once there is one.
    pub echo: Option<Echo>,
    pub message: Message,
}

/// What a packet says about the latest one received.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Echo {
    /// Its `sent`.
    pub sent: u32,
    /// How long ago it arrived, in microseconds.
    pub held: u32,
}

impl Echo {
    /// The round trip, for the side whose `sent` was echoed, on its clock
    /// `now`. `None` when the times contradict each other.
    pub fn round_trip(self, now: u32) -> Option<u32> {
        now.wrapping_sub(self.sent).checked_sub(self.held)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    /// Player: what this side would run. Repeated until answered.
    Hello(Hello),
    /// Either: the race can't be played, and why.
    Refuse(Mismatch),
    /// Player: a piece of its player data. Repeated until the other is ready.
    PlayerData(PlayerData),
    /// Player: everything is received and loaded. Repeated until the start.
    Ready,
    /// Relay: when the race starts.
    Start(Start),
    /// Player: its latest samples.
    Input(Input),
    /// Either: nothing but the packet's own fields, when nothing else is due.
    KeepAlive,
    /// Player: its race so far.
    StateHash(StateHash),
    /// Player: the race as it ended here.
    Result(RaceResult),
    /// Player: it leaves the race.
    Quit(Quit),
    /// Relay: a player is out of the race.
    Dropped(Dropped),
}

/// One piece of a player's data block: [`PLAYER_DATA_BYTES`] in order, in
/// pieces of [`PlayerData::PIECE`] bytes and a shorter last one. The block is
/// the game's and is not checked here: a receiver must range-check it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayerData {
    pub piece: u8,
    pub bytes: Vec<u8>,
}

impl PlayerData {
    pub const PIECE: usize = 1100;

    /// The whole block as its pieces.
    pub fn split(block: &[u8; PLAYER_DATA_BYTES]) -> Vec<PlayerData> {
        (0..)
            .zip(block.chunks(Self::PIECE))
            .map(|(piece, bytes)| PlayerData {
                piece,
                bytes: bytes.to_vec(),
            })
            .collect()
    }

    fn check(&self) -> Result<(), Error> {
        let before = usize::from(self.piece) * Self::PIECE;
        limit(before < PLAYER_DATA_BYTES, "player data piece")?;
        let want = (PLAYER_DATA_BYTES - before).min(Self::PIECE);
        (self.bytes.len() == want)
            .then_some(())
            .ok_or(Error::Length)
    }
}

/// The start, announced once every player is ready. Repeated, with the time
/// then left, until inputs arrive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Start {
    /// The first tick to run (0, the race's first, in version 1).
    pub tick: u32,
    /// Microseconds from sending this packet to that tick. The receiver takes
    /// off half its round trip.
    pub wait: u32,
}

/// A player's race after `ticks` ticks ([`crate::StateChain`]). Two players'
/// hashes for the same number of ticks must be equal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StateHash {
    pub ticks: u32,
    pub hash: u64,
}

/// The race as it ended. It counts only when every player reports the same,
/// the hash included.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RaceResult {
    pub state: StateHash,
    /// Each player's, by slot.
    pub standings: Vec<Standing>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Standing {
    pub outcome: Outcome,
    /// The tick of the finish with its penalties, 0 without a finish.
    pub finish_tick: u32,
    pub score: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Outcome {
    Finished = 0,
    /// Still riding when the race ended.
    Unfinished = 1,
    /// Quit or dropped.
    Left = 2,
}

/// The sender leaves; its input ends before `tick`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Quit {
    pub tick: u32,
    pub reason: EndReason,
}

/// `slot` is out of the race from `tick` on, for everyone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Dropped {
    pub slot: u8,
    pub tick: u32,
    pub reason: EndReason,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum EndReason {
    /// The player chose to.
    Left = 0,
    /// Nothing was heard for too long.
    Silent = 1,
    /// The races no longer agree.
    Desync = 2,
    /// Packets that break the protocol.
    BadPackets = 3,
}

fn outcome(v: u8) -> Result<Outcome, Error> {
    [Outcome::Finished, Outcome::Unfinished, Outcome::Left]
        .into_iter()
        .find(|o| *o as u8 == v)
        .ok_or(Error::Value("outcome"))
}

fn end_reason(v: u8) -> Result<EndReason, Error> {
    use EndReason::*;
    [Left, Silent, Desync, BadPackets]
        .into_iter()
        .find(|r| *r as u8 == v)
        .ok_or(Error::Value("reason"))
}

impl StateHash {
    fn write(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.ticks.to_le_bytes());
        out.extend_from_slice(&self.hash.to_le_bytes());
    }

    fn read(r: &mut Reader) -> Result<StateHash, Error> {
        Ok(StateHash {
            ticks: r.u32()?,
            hash: r.u64()?,
        })
    }
}

impl RaceResult {
    fn check(&self) -> Result<(), Error> {
        limit(self.state.ticks <= MAX_TICK, "ticks")?;
        limit(
            (2..=usize::from(MAX_PLAYERS)).contains(&self.standings.len()),
            "standings",
        )?;
        for s in &self.standings {
            let finished = s.outcome == Outcome::Finished;
            limit(s.finish_tick <= MAX_TICK, "finish tick")?;
            limit(finished || s.finish_tick == 0, "finish tick")?;
        }
        Ok(())
    }
}

/// Who may send a message.
enum From {
    Player,
    Relay,
    Either,
}

impl Message {
    fn kind(&self) -> (u8, From) {
        match self {
            Message::Hello(_) => (0x01, From::Player),
            Message::Refuse(_) => (0x02, From::Either),
            Message::PlayerData(_) => (0x03, From::Player),
            Message::Ready => (0x04, From::Player),
            Message::Start(_) => (0x05, From::Relay),
            Message::Input(_) => (0x10, From::Player),
            Message::KeepAlive => (0x11, From::Either),
            Message::StateHash(_) => (0x12, From::Player),
            Message::Result(_) => (0x20, From::Player),
            Message::Quit(_) => (0x21, From::Player),
            Message::Dropped(_) => (0x22, From::Relay),
        }
    }

    /// The limits of every field, the same for writing and reading.
    fn check(&self) -> Result<(), Error> {
        match self {
            Message::Hello(m) => m.check_limits(),
            Message::PlayerData(m) => m.check(),
            Message::Start(m) => limit(m.tick <= MAX_TICK, "tick"),
            Message::Input(m) => m.check(),
            Message::StateHash(m) => limit(m.ticks <= MAX_TICK, "ticks"),
            Message::Result(m) => m.check(),
            Message::Quit(m) => limit(m.tick <= MAX_TICK, "tick"),
            Message::Dropped(m) => {
                limit(m.slot < MAX_PLAYERS, "slot")?;
                limit(m.tick <= MAX_TICK, "tick")
            }
            Message::Refuse(_) | Message::Ready | Message::KeepAlive => Ok(()),
        }
    }

    fn write(&self, out: &mut Vec<u8>) {
        match self {
            Message::Hello(m) => m.write(out),
            Message::Refuse(m) => out.push(*m as u8),
            Message::PlayerData(m) => {
                out.push(m.piece);
                out.extend_from_slice(&m.bytes);
            }
            Message::Start(m) => {
                out.extend_from_slice(&m.tick.to_le_bytes());
                out.extend_from_slice(&m.wait.to_le_bytes());
            }
            Message::Input(m) => m.write(out),
            Message::StateHash(m) => m.write(out),
            Message::Result(m) => {
                m.state.write(out);
                out.push(m.standings.len() as u8);
                for s in &m.standings {
                    out.push(s.outcome as u8);
                    out.extend_from_slice(&s.finish_tick.to_le_bytes());
                    out.extend_from_slice(&s.score.to_le_bytes());
                }
            }
            Message::Quit(m) => {
                out.extend_from_slice(&m.tick.to_le_bytes());
                out.push(m.reason as u8);
            }
            Message::Dropped(m) => {
                out.push(m.slot);
                out.extend_from_slice(&m.tick.to_le_bytes());
                out.push(m.reason as u8);
            }
            Message::Ready | Message::KeepAlive => {}
        }
    }

    fn read(kind: u8, r: &mut Reader) -> Result<Message, Error> {
        Ok(match kind {
            0x01 => Message::Hello(Hello::read(r)?),
            0x02 => Message::Refuse(Mismatch::from_number(r.u8()?)?),
            0x03 => Message::PlayerData(PlayerData {
                piece: r.u8()?,
                bytes: r.bytes(r.0.len())?.to_vec(),
            }),
            0x04 => Message::Ready,
            0x05 => Message::Start(Start {
                tick: r.u32()?,
                wait: r.u32()?,
            }),
            0x10 => Message::Input(Input::read(r)?),
            0x11 => Message::KeepAlive,
            0x12 => Message::StateHash(StateHash::read(r)?),
            0x20 => {
                let state = StateHash::read(r)?;
                let n = r.u8()?;
                limit(n <= MAX_PLAYERS, "standings")?;
                let standings = (0..n)
                    .map(|_| {
                        Ok(Standing {
                            outcome: outcome(r.u8()?)?,
                            finish_tick: r.u32()?,
                            score: r.u32()? as i32,
                        })
                    })
                    .collect::<Result<_, Error>>()?;
                Message::Result(RaceResult { state, standings })
            }
            0x21 => Message::Quit(Quit {
                tick: r.u32()?,
                reason: end_reason(r.u8()?)?,
            }),
            0x22 => Message::Dropped(Dropped {
                slot: r.u8()?,
                tick: r.u32()?,
                reason: end_reason(r.u8()?)?,
            }),
            k => return Err(Error::Kind(k)),
        })
    }
}

impl Packet {
    fn check(&self) -> Result<(), Error> {
        let allowed = match self.message.kind().1 {
            From::Player => self.sender < MAX_PLAYERS,
            From::Relay => self.sender == RELAY,
            From::Either => self.sender < MAX_PLAYERS || self.sender == RELAY,
        };
        if !allowed {
            return Err(Error::Sender(self.sender));
        }
        limit(self.need_tick <= MAX_TICK, "needed tick")?;
        limit(self.echo.is_none_or(|e| e.held != NOTHING_HELD), "held")?;
        self.message.check()
    }

    /// The packet's bytes; an error when a field is outside its limits.
    pub fn encode(&self) -> Result<Vec<u8>, Error> {
        self.check()?;
        let echo = self.echo.unwrap_or(Echo {
            sent: 0,
            held: NOTHING_HELD,
        });
        let mut out = Vec::with_capacity(MAX_PACKET);
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&VERSION.to_le_bytes());
        out.push(self.message.kind().0);
        out.push(self.sender);
        out.extend_from_slice(&self.session);
        for v in [self.need_tick, self.sent, echo.sent, echo.held] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        self.message.write(&mut out);
        Ok(out)
    }

    /// The packet in `bytes`, which must be exactly one.
    pub fn decode(bytes: &[u8]) -> Result<Packet, Error> {
        let mut r = Reader(bytes);
        if bytes.len() > MAX_PACKET {
            return Err(Error::Length);
        }
        if &r.array()? != MAGIC {
            return Err(Error::Magic);
        }
        let version = r.u16()?;
        if version != VERSION {
            return Err(Error::Version(version));
        }
        let (kind, sender, session) = (r.u8()?, r.u8()?, r.array()?);
        let (need_tick, sent) = (r.u32()?, r.u32()?);
        let echo = match (r.u32()?, r.u32()?) {
            (0, NOTHING_HELD) => None,
            (sent, held) => Some(Echo { sent, held }),
        };
        let message = Message::read(kind, &mut r)?;
        r.end()?;
        let packet = Packet {
            session,
            sender,
            need_tick,
            sent,
            echo,
            message,
        };
        packet.check()?;
        Ok(packet)
    }
}
