//! What is raced: what each player brings ([`Hello`]) and the relay's
//! description of the whole race ([`Race`]), which nothing changes afterwards.

use crate::input::CHANNELS;
use crate::wire::{limit, Error, Fnv, Reader};
use crate::{MAX_PLAYERS, PLAYER_DATA_BYTES};

/// The tick rates the game runs at (`SSX3_TICK_HZ`).
const TICK_RATES: std::ops::RangeInclusive<u16> = 30..=480;
/// The pad is read at least 60 times a second even at 480 Hz.
pub(crate) const MAX_TICKS_PER_SAMPLE: u8 = 8;
/// The characters a player can choose from.
const CHARACTERS: u8 = 10;
/// The [presets](Loadout::Preset) there are.
const PRESETS: u16 = 1;
/// The bits the game has rules for in its rules word (0x5308d0).
const RULES: u16 = 0x3ff;
/// The rules an online player can choose: no icon multiplier, no icon points
/// and no icon power-ups. A ranked race has all three.
const ONLINE_RULES: u16 = 0x1c0;

/// What a [`Profile::Play`] race runs at. Other sample lengths join once
/// they have been raced.
const PLAY_TICK_RATE: u16 = 120;
const PLAY_TICKS_PER_SAMPLE: u8 = 3;
/// The game gives the computer's riders this difficulty in every online race.
const PLAY_DIFFICULTY: u8 = 1;

const FAST_MATH: u8 = 1;
const RANKED: u8 = 1;

/// Which game a side runs. All of it must be equal in a race; each side
/// compares it itself ([`Race::accept`]) and takes no one's word for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    /// The simulation: equal for builds that play a race the same, whatever
    /// they run on.
    pub simulation: [u8; 32],
    /// A hash of the game data: the disc, what is served over it and the
    /// plugins loaded ([`crate::GAME_DATA`]).
    pub content: [u8; 32],
    /// [`crate::settings_hash`] of this side's settings.
    pub settings: u64,
}

/// What a player rides with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pick {
    pub character: u8,
    pub loadout: Loadout,
}

/// A character's equipment and attributes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Loadout {
    /// One both games can build by themselves. 0 is the character as a new
    /// game has it. The others are not numbered yet, and only a
    /// [`Profile::Test`] race takes them.
    Preset(u16),
    /// The game's own block, sent as [`PlayerData`](crate::PlayerData), by
    /// its hash ([`Loadout::of_block`]). Nothing checks what is in it, so
    /// only a [`Profile::Test`] race takes it.
    Block(u64),
}

impl Loadout {
    pub fn of_block(block: &[u8; PLAYER_DATA_BYTES]) -> Loadout {
        let mut h = Fnv::new();
        h.bytes(block);
        Loadout::Block(h.0)
    }
}

/// A player's first message: its game and its pick.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hello {
    pub identity: Identity,
    /// `SSX3_FAST_MATH` is on. Only reported, to be found in the record of a
    /// race that came apart.
    pub fast_math: bool,
    pub pick: Pick,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Profile {
    /// A race people play: two of them, at 120 Hz, with checked loadouts.
    Play = 1,
    /// Anything the packets can say, for measuring and for tests.
    Test = 2,
}

/// How inputs get from one player to the others.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Delivery {
    /// The relay passes each player's samples on as they come
    /// ([`PeerInput`](crate::PeerInput)). A player waits for the others'.
    Forwarded = 1,
    /// The relay closes each sample's ticks on its own clock, fills in what
    /// is missing and sends everyone the same ([`Frames`](crate::Frames)).
    Framed = 2,
}

/// The kinds of event, with the two the lobby makes of a race and of a slope
/// style at a rival challenge's course.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Mode {
    Race = 0,
    SlopeStyle = 1,
    HalfPipe = 2,
    BigAir = 3,
    RivalTime = 4,
    RivalPoints = 5,
}

/// The race's settings, from the server: nothing in it is left for a game to
/// choose or to look up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    pub profile: Profile,
    pub delivery: Delivery,
    /// Game updates a second.
    pub tick_rate: u16,
    /// The ticks one pad sample holds for.
    pub ticks_per_sample: u8,
    /// The channels of every player's pad samples.
    pub channels: u8,
    /// The course, as the lobby numbers them.
    pub course: u8,
    pub mode: Mode,
    /// The game's rules word. The rest of its rules, the head starts and the
    /// handicaps of the two players, is cleared.
    pub rules: u16,
    pub ranked: bool,
    /// The difficulty of the computer's riders.
    pub difficulty: u8,
    /// The computer's riders by character, in the slots after the players'.
    pub cpus: Vec<u8>,
    /// The whole state of the generator the race draws from
    /// (`Rand_NextGame`, 0x4ff030), set before anything loads. The server
    /// draws it, so there is no seed to expand.
    pub random: [u32; 6],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Human {
    /// The player's number at the lobby.
    pub persona: u64,
    pub pick: Pick,
}

/// The whole race, as the relay sends it to every player before anything
/// loads. Its identifier is in every packet.
///
/// Tick 0 is the first update of the loaded race, the countdown's first. The
/// ticks count on from there to the end; the game's own count starts again at
/// the start line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Race {
    pub identity: Identity,
    pub event: Event,
    /// The players by slot, from 0. Slot 0 is the host.
    pub humans: Vec<Human>,
}

/// What the lobby told a player about the race it is to join.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Assignment {
    /// The race's identifier.
    pub race: [u8; 16],
    pub slot: u8,
    /// The player's own number at the lobby.
    pub persona: u64,
    pub profile: Profile,
    pub ranked: bool,
    /// What was settled with the server ([`crate::Terms::selected`]).
    pub delivery: Delivery,
}

/// Why a race can't be played, which the player is told.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Mismatch {
    Simulation = 1,
    Content = 2,
    Settings = 3,
    /// A pick the race doesn't allow, or not the one that was sent.
    Pick = 4,
    /// This game doesn't have the event, the course or a rider.
    Event = 5,
    /// A player's block is not the one described, or has values the game
    /// doesn't allow.
    PlayerData = 6,
    /// The loaded races are not the same.
    Opening = 7,
    /// Not the slot, the profile or the delivery that the lobby gave the
    /// player, or not a ranked race when it has to be one.
    Assignment = 8,
}

/// The one of `all` whose number is `v`.
pub(crate) fn choice<T: Copy>(
    v: u8,
    all: &[T],
    number: fn(T) -> u8,
    field: &'static str,
) -> Result<T, Error> {
    let found = all.iter().find(|t| number(**t) == v);
    found.copied().ok_or(Error::Value(field))
}

impl Mismatch {
    pub(crate) fn from_number(v: u8) -> Result<Mismatch, Error> {
        use Mismatch::*;
        let all = [
            Simulation, Content, Settings, Pick, Event, PlayerData, Opening, Assignment,
        ];
        choice(v, &all, |m| m as u8, "mismatch")
    }
}

impl Identity {
    /// The first part that differs.
    pub fn check(&self, other: &Identity) -> Result<(), Mismatch> {
        if self.simulation != other.simulation {
            return Err(Mismatch::Simulation);
        }
        if self.content != other.content {
            return Err(Mismatch::Content);
        }
        if self.settings != other.settings {
            return Err(Mismatch::Settings);
        }
        Ok(())
    }

    fn write(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.simulation);
        out.extend_from_slice(&self.content);
        out.extend_from_slice(&self.settings.to_le_bytes());
    }

    fn read(r: &mut Reader) -> Result<Identity, Error> {
        Ok(Identity {
            simulation: r.array()?,
            content: r.array()?,
            settings: r.u64()?,
        })
    }
}

impl Pick {
    fn check(&self) -> Result<(), Error> {
        limit(self.character < CHARACTERS, "character")
    }

    fn write(&self, out: &mut Vec<u8>) {
        let (kind, value) = match self.loadout {
            Loadout::Preset(number) => (0, u64::from(number)),
            Loadout::Block(hash) => (1, hash),
        };
        out.extend_from_slice(&[self.character, kind]);
        out.extend_from_slice(&value.to_le_bytes());
    }

    fn read(r: &mut Reader) -> Result<Pick, Error> {
        let character = r.u8()?;
        let loadout = match (r.u8()?, r.u64()?) {
            (0, number) => {
                let number = u16::try_from(number).map_err(|_| Error::Value("preset"))?;
                Loadout::Preset(number)
            }
            (1, hash) => Loadout::Block(hash),
            _ => return Err(Error::Value("loadout")),
        };
        Ok(Pick { character, loadout })
    }
}

fn flag(v: u8, set: u8) -> Result<bool, Error> {
    limit(v & !set == 0, "flags")?;
    Ok(v == set)
}

impl Hello {
    pub(crate) fn check(&self) -> Result<(), Error> {
        self.pick.check()
    }

    pub(crate) fn write(&self, out: &mut Vec<u8>) {
        self.identity.write(out);
        out.push(if self.fast_math { FAST_MATH } else { 0 });
        self.pick.write(out);
    }

    pub(crate) fn read(r: &mut Reader) -> Result<Hello, Error> {
        Ok(Hello {
            identity: Identity::read(r)?,
            fast_math: flag(r.u8()?, FAST_MATH)?,
            pick: Pick::read(r)?,
        })
    }
}

/// Two or more players, and nobody twice.
pub(crate) fn check_personas(personas: &[u64]) -> Result<(), Error> {
    limit(
        (2..=usize::from(MAX_PLAYERS)).contains(&personas.len()),
        "players",
    )?;
    let twice = (1..personas.len()).any(|i| personas[..i].contains(&personas[i]));
    limit(!twice, "persona")
}

impl Event {
    pub(crate) fn check(&self, humans: usize) -> Result<(), Error> {
        limit(TICK_RATES.contains(&self.tick_rate), "tick rate")?;
        limit(
            (1..=MAX_TICKS_PER_SAMPLE).contains(&self.ticks_per_sample),
            "ticks per sample",
        )?;
        limit(
            (1..=CHANNELS).contains(&usize::from(self.channels)),
            "channels",
        )?;
        limit(self.rules & !RULES == 0, "rules")?;
        limit(
            humans + self.cpus.len() <= usize::from(MAX_PLAYERS),
            "riders",
        )?;
        limit(self.cpus.iter().all(|c| *c < CHARACTERS), "character")?;
        if self.profile == Profile::Play {
            limit(humans == 2, "players")?;
            limit(self.tick_rate == PLAY_TICK_RATE, "tick rate")?;
            limit(
                self.ticks_per_sample == PLAY_TICKS_PER_SAMPLE,
                "ticks per sample",
            )?;
            limit(self.rules & !ONLINE_RULES == 0, "rules")?;
            limit(self.difficulty == PLAY_DIFFICULTY, "difficulty")?;
        }
        if self.ranked {
            limit(self.profile == Profile::Play, "ranked")?;
            limit(self.cpus.is_empty() && self.rules == ONLINE_RULES, "ranked")?;
        }
        Ok(())
    }

    fn write(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&[self.profile as u8, self.delivery as u8]);
        out.extend_from_slice(&self.tick_rate.to_le_bytes());
        out.extend_from_slice(&[self.ticks_per_sample, self.channels]);
        out.extend_from_slice(&[self.course, self.mode as u8]);
        out.extend_from_slice(&self.rules.to_le_bytes());
        out.push(if self.ranked { RANKED } else { 0 });
        out.extend_from_slice(&[self.difficulty, self.cpus.len() as u8]);
        out.extend_from_slice(&self.cpus);
        for word in self.random {
            out.extend_from_slice(&word.to_le_bytes());
        }
    }

    fn read(r: &mut Reader) -> Result<Event, Error> {
        use Mode::*;
        let modes = [Race, SlopeStyle, HalfPipe, BigAir, RivalTime, RivalPoints];
        let deliveries = [Delivery::Forwarded, Delivery::Framed];
        Ok(Event {
            profile: choice(
                r.u8()?,
                &[Profile::Play, Profile::Test],
                |p| p as u8,
                "profile",
            )?,
            delivery: choice(r.u8()?, &deliveries, |d| d as u8, "delivery")?,
            tick_rate: r.u16()?,
            ticks_per_sample: r.u8()?,
            channels: r.u8()?,
            course: r.u8()?,
            mode: choice(r.u8()?, &modes, |m| m as u8, "mode")?,
            rules: r.u16()?,
            ranked: flag(r.u8()?, RANKED)?,
            difficulty: r.u8()?,
            cpus: {
                let n = r.u8()?;
                r.bytes(usize::from(n))?.to_vec()
            },
            random: [r.u32()?, r.u32()?, r.u32()?, r.u32()?, r.u32()?, r.u32()?],
        })
    }
}

impl Race {
    /// The riders, the computer's too. Their slots are 0 to `riders()` - 1.
    pub fn riders(&self) -> usize {
        self.humans.len() + self.event.cpus.len()
    }

    /// Every rider's character, by slot.
    pub fn characters(&self) -> Vec<u8> {
        let humans = self.humans.iter().map(|h| h.pick.character);
        humans.chain(self.event.cpus.iter().copied()).collect()
    }

    /// Whether the player with this place from the lobby, who sent `hello`,
    /// can play this race.
    pub fn accept(&self, place: &Assignment, hello: &Hello) -> Result<(), Mismatch> {
        hello.identity.check(&self.identity)?;
        let event = &self.event;
        let given = (place.profile, place.ranked, place.delivery);
        let human = self.humans.get(usize::from(place.slot));
        match human.filter(|h| h.persona == place.persona) {
            Some(_) if given != (event.profile, event.ranked, event.delivery) => {
                Err(Mismatch::Assignment)
            }
            None => Err(Mismatch::Assignment),
            Some(human) if human.pick != hello.pick => Err(Mismatch::Pick),
            Some(_) => Ok(()),
        }
    }

    /// The hash of the race's identifier and of its bytes, which
    /// [`Ready`](crate::Ready) repeats.
    pub fn digest(&self, id: &[u8; 16]) -> u64 {
        let mut bytes = id.to_vec();
        self.write(&mut bytes);
        let mut h = Fnv::new();
        h.bytes(&bytes);
        h.0
    }

    /// The limits, with everything a [`Profile::Play`] and a ranked race ask
    /// for: a race outside them can't be sent or read.
    pub fn check(&self) -> Result<(), Error> {
        let personas: Vec<u64> = self.humans.iter().map(|h| h.persona).collect();
        check_personas(&personas)?;
        self.event.check(self.humans.len())?;
        for human in &self.humans {
            human.pick.check()?;
            if self.event.profile == Profile::Play {
                let known = matches!(human.pick.loadout, Loadout::Preset(n) if n < PRESETS);
                limit(known, "loadout")?;
            }
        }
        Ok(())
    }

    pub(crate) fn write(&self, out: &mut Vec<u8>) {
        self.identity.write(out);
        self.event.write(out);
        out.push(self.humans.len() as u8);
        for human in &self.humans {
            out.extend_from_slice(&human.persona.to_le_bytes());
            human.pick.write(out);
        }
    }

    pub(crate) fn read(r: &mut Reader) -> Result<Race, Error> {
        let identity = Identity::read(r)?;
        let event = Event::read(r)?;
        let n = r.u8()?;
        let humans = (0..n)
            .map(|_| {
                Ok(Human {
                    persona: r.u64()?,
                    pick: Pick::read(r)?,
                })
            })
            .collect::<Result<_, Error>>()?;
        Ok(Race {
            identity,
            event,
            humans,
        })
    }
}
