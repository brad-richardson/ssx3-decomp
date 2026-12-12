//! What must be equal before a race is loaded.

use crate::wire::{limit, Error, Reader};
use crate::MAX_PLAYERS;

/// The tick rates the game runs at (`SSX3_TICK_HZ`).
const TICK_RATES: std::ops::RangeInclusive<u16> = 30..=480;
/// The pad is read at least 60 times a second even at 480 Hz.
const MAX_TICKS_PER_SAMPLE: u8 = 8;

const FAST_MATH: u8 = 1;

/// What one side would run. Every field but `fast_math` must be equal on
/// both; each side compares them itself ([`Hello::check`]) and takes no
/// one's word for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hello {
    /// The simulation's code: equal for builds of the same source, whatever
    /// they run on.
    pub build: [u8; 32],
    /// A hash of the game data: the disc, what is served over it and the
    /// plugins loaded ([`crate::GAME_DATA`]).
    pub data: [u8; 32],
    /// Game updates a second.
    pub tick_rate: u16,
    /// The ticks one pad sample holds for.
    pub ticks_per_sample: u8,
    /// Players in the race; their slots are 0 to `players` - 1.
    pub players: u8,
    /// The course and the kind of event, as the lobby numbers them.
    pub course: u8,
    pub mode: u8,
    /// What both games seed their random numbers with, from the lobby.
    pub seed: u32,
    /// [`crate::settings_hash`] of this side's settings.
    pub settings: u64,
    /// `SSX3_FAST_MATH` is on. Only reported, to be found in the record of a
    /// race that came apart.
    pub fast_math: bool,
}

/// The first thing two [`Hello`]s differ in, which the player is told.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Mismatch {
    Build = 1,
    Data = 2,
    TickRate = 3,
    TicksPerSample = 4,
    Players = 5,
    Course = 6,
    Mode = 7,
    Seed = 8,
    Settings = 9,
    /// The player data is outside what the game allows.
    PlayerData = 10,
}

impl Mismatch {
    pub(crate) fn from_number(v: u8) -> Result<Mismatch, Error> {
        use Mismatch::*;
        [
            Build,
            Data,
            TickRate,
            TicksPerSample,
            Players,
            Course,
            Mode,
            Seed,
            Settings,
            PlayerData,
        ]
        .into_iter()
        .find(|m| *m as u8 == v)
        .ok_or(Error::Value("mismatch"))
    }
}

impl Hello {
    /// Whether the race can be played with the side that sent `other`.
    pub fn check(&self, other: &Hello) -> Result<(), Mismatch> {
        for (equal, mismatch) in [
            (self.build == other.build, Mismatch::Build),
            (self.data == other.data, Mismatch::Data),
            (self.tick_rate == other.tick_rate, Mismatch::TickRate),
            (
                self.ticks_per_sample == other.ticks_per_sample,
                Mismatch::TicksPerSample,
            ),
            (self.players == other.players, Mismatch::Players),
            (self.course == other.course, Mismatch::Course),
            (self.mode == other.mode, Mismatch::Mode),
            (self.seed == other.seed, Mismatch::Seed),
            (self.settings == other.settings, Mismatch::Settings),
        ] {
            if !equal {
                return Err(mismatch);
            }
        }
        Ok(())
    }

    pub(crate) fn check_limits(&self) -> Result<(), Error> {
        limit(TICK_RATES.contains(&self.tick_rate), "tick rate")?;
        limit(
            (1..=MAX_TICKS_PER_SAMPLE).contains(&self.ticks_per_sample),
            "ticks per sample",
        )?;
        limit((2..=MAX_PLAYERS).contains(&self.players), "players")
    }

    pub(crate) fn write(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.build);
        out.extend_from_slice(&self.data);
        out.extend_from_slice(&self.tick_rate.to_le_bytes());
        out.extend_from_slice(&[self.ticks_per_sample, self.players, self.course, self.mode]);
        out.extend_from_slice(&self.seed.to_le_bytes());
        out.extend_from_slice(&self.settings.to_le_bytes());
        out.push(if self.fast_math { FAST_MATH } else { 0 });
    }

    pub(crate) fn read(r: &mut Reader) -> Result<Hello, Error> {
        Ok(Hello {
            build: r.array()?,
            data: r.array()?,
            tick_rate: r.u16()?,
            ticks_per_sample: r.u8()?,
            players: r.u8()?,
            course: r.u8()?,
            mode: r.u8()?,
            seed: r.u32()?,
            settings: r.u64()?,
            fast_math: match r.u8()? {
                0 => false,
                FAST_MATH => true,
                _ => return Err(Error::Value("flags")),
            },
        })
    }
}
