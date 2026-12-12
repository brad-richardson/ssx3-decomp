//! A player's end of a race.

use crate::session::{window, Link, Violation, INPUT_REPEAT};
use crate::wire::{limit, Error};
use crate::{
    Assignment, Delivery, Departure, Dropped, Frame, Frames, Hello, Input, Loadout, Message,
    Mismatch, Packet, PlayerData, Race, RaceResult, Ready, Sample, StateHash, Track, Verdict,
    HASH_EVERY, MAX_PLAYERS, PLAYER_DATA_BYTES, RELAY,
};
use std::time::Duration;

/// Where a [`Player`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlayerPhase {
    /// Its `Hello` is sent; the relay waits for the other players'.
    Joining,
    /// The race is here: check that the game has all of it, take
    /// [`Player::block`] of the others, load, then say [`Player::loaded`].
    Loading,
    /// Loaded. The relay waits for the other players.
    Ready,
    /// The start is known: run a tick for each [`Player::next_inputs`].
    Racing,
    /// The race ended here and the report is sent.
    Reporting,
    /// It said that it leaves.
    Leaving,
    /// Over. Go on with [`Player::receive`] and [`Player::poll`] for a second
    /// or two, so that the relay learns that its last message came.
    Closed(End),
}

/// How a race ended for a player.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    /// For everyone who was still in it.
    Closed(Verdict),
    /// The player itself was out of it.
    Out(Departure),
    /// The relay can't be reached.
    LinkLost,
}

/// Everyone's samples for one tick, by slot.
pub type Inputs = [Option<Sample>; MAX_PLAYERS as usize];

pub struct Player {
    place: Assignment,
    hello: Hello,
    link: Link,
    phase: PlayerPhase,
    race: Option<Race>,
    /// The other players' data, as far as it is here.
    blocks: [Vec<u8>; MAX_PLAYERS as usize],
    /// The hash of the race it loaded.
    opening: u64,
    start: Option<Duration>,
    /// The next tick to run.
    tick: u32,
    /// By slot, this player's own among them.
    tracks: [Track<Sample>; MAX_PLAYERS as usize],
    frames: Track<Frame>,
    /// The last of the frames, kept to check the next one against.
    last_frame: Option<Frame>,
    lead: Option<u32>,
    /// The next tick of its own input the relay wants.
    relay_needs: u32,
    /// The end of its own input that was sent at all.
    emitted: u32,
    /// How far its own input went when some was last sent, and when.
    input_sent: (u32, Duration),
    hash: Option<StateHash>,
    gone: Vec<Dropped>,
}

impl Player {
    /// The player in `place`, which the lobby gave it. `block` is its data
    /// when the pick's loadout is one, and only then.
    pub fn new(
        place: Assignment,
        hello: Hello,
        block: Option<&[u8; PLAYER_DATA_BYTES]>,
        now: Duration,
    ) -> Result<Player, Error> {
        limit(place.slot < MAX_PLAYERS, "slot")?;
        hello.check()?;
        let is_whole = match hello.pick.loadout {
            Loadout::Preset(_) => block.is_none(),
            of_block => block.map(Loadout::of_block) == Some(of_block),
        };
        limit(is_whole, "player data")?;
        let mut link = Link::new(place.race, place.slot, now);
        link.send(Message::Hello(hello.clone()), now);
        for piece in block.map_or(Vec::new(), |b| PlayerData::split(place.slot, b)) {
            link.send(Message::PlayerData(piece), now);
        }
        Ok(Player {
            place,
            hello,
            link,
            phase: PlayerPhase::Joining,
            race: None,
            blocks: Default::default(),
            opening: 0,
            start: None,
            tick: 0,
            tracks: Default::default(),
            frames: Track::default(),
            last_frame: None,
            lead: None,
            relay_needs: 0,
            emitted: 0,
            input_sent: (0, now),
            hash: None,
            gone: Vec::new(),
        })
    }

    pub fn phase(&self) -> PlayerPhase {
        self.phase
    }

    /// The race, from [`PlayerPhase::Loading`] on.
    pub fn race(&self) -> Option<&Race> {
        self.race.as_ref()
    }

    /// The data of the player in `slot`, when all of it is here and is what
    /// the race says. The game's limits are still to be checked.
    pub fn block(&self, slot: u8) -> Option<&[u8; PLAYER_DATA_BYTES]> {
        let human = self.race.as_ref()?.humans.get(usize::from(slot))?;
        let block = self.blocks[usize::from(slot)].as_slice().try_into().ok()?;
        (human.pick.loadout == Loadout::of_block(block)).then_some(block)
    }

    /// When tick 0 runs, or ran. Tick n is n ticks later.
    pub fn start(&self) -> Option<Duration> {
        self.start
    }

    /// The players that are out, in the order they went.
    pub fn gone(&self) -> &[Dropped] {
        &self.gone
    }

    /// How early the relay had this player's latest sample, in microseconds
    /// ([`Frames::lead`](crate::Frames::lead)). `None` without frames too.
    pub fn lead(&self) -> Option<u32> {
        self.lead
    }

    /// The game can't play the race.
    pub fn refuse(&mut self, why: Mismatch, now: Duration) {
        if self.phase == PlayerPhase::Loading {
            self.phase = PlayerPhase::Leaving;
            self.link.send(Message::Refuse(why), now);
        }
    }

    /// The race is loaded: with these riders by slot, which have to be the
    /// [described ones](Race::characters), and with this hash
    /// ([`StateChain::new`](crate::StateChain::new)). It can't be before
    /// every other player's [`Player::block`] is here that the race has.
    pub fn loaded(
        &mut self,
        characters: &[u8],
        opening: u64,
        now: Duration,
    ) -> Result<(), Violation> {
        let race = self.race.as_ref().ok_or(Violation::Phase)?;
        let is_here = |(slot, human): (u8, &crate::Human)| {
            let preset = matches!(human.pick.loadout, Loadout::Preset(_));
            preset || slot == self.place.slot || self.block(slot).is_some()
        };
        if self.phase != PlayerPhase::Loading || !(0..).zip(&race.humans).all(is_here) {
            return Err(Violation::Phase);
        }
        if characters != race.characters() {
            return Err(Violation::Conflict);
        }
        let race = race.digest(&self.place.race);
        (self.phase, self.opening) = (PlayerPhase::Ready, opening);
        self.link.send(Message::Ready(Ready { race, opening }), now);
        Ok(())
    }

    /// This player's next sample, for the ticks from [`Player::sampled`] on.
    /// The first is for tick 0: a pad that is read some ticks ahead of the
    /// race starts with released samples for those.
    pub fn push(&mut self, sample: Sample) -> Result<(), Violation> {
        let race = self.race.as_ref().ok_or(Violation::Phase)?;
        if self.phase != PlayerPhase::Racing {
            return Err(Violation::Phase);
        }
        if sample.channels() != race.event.channels {
            return Err(Violation::Channels);
        }
        self.tracks[usize::from(self.place.slot)].push(sample)
    }

    /// The tick [`Player::next_inputs`] is about.
    pub fn tick(&self) -> u32 {
        self.tick
    }

    /// The tick up to which this player's own input is settled. With frames
    /// it also moves on past what the relay no longer waits for.
    pub fn sampled(&self) -> u32 {
        self.tracks[usize::from(self.place.slot)].next()
    }

    /// Everyone's samples for the next tick, which is then run. `None` while
    /// one is missing, and for good where the race ends because a player left
    /// ([`Player::ends_at`]).
    pub fn next_inputs(&mut self) -> Option<Inputs> {
        let race = self.race.as_ref()?;
        if self.phase != PlayerPhase::Racing || self.ends_at() == Some(self.tick) {
            return None;
        }
        let inputs = match race.event.delivery {
            Delivery::Framed => self.frames.at(self.tick)?.samples,
            Delivery::Forwarded => {
                let mut inputs = Inputs::default();
                for (input, track) in inputs.iter_mut().zip(&self.tracks[..race.humans.len()]) {
                    *input = Some(*track.at(self.tick)?);
                }
                inputs
            }
        };
        self.tick += 1;
        self.frames.forget(self.tick);
        for (slot, track) in self.tracks.iter_mut().enumerate() {
            let own = slot == usize::from(self.place.slot);
            track.forget(if own {
                self.tick.min(self.relay_needs)
            } else {
                self.tick
            });
        }
        Some(inputs)
    }

    /// The tick where the race ends because a player left. Only without
    /// frames: with them it goes on.
    pub fn ends_at(&self) -> Option<u32> {
        let race = self.race.as_ref()?;
        let gone = self.gone.iter().map(|d| d.tick);
        gone.min()
            .filter(|_| race.event.delivery == Delivery::Forwarded)
    }

    /// The race's hash after the tick that was just run, every
    /// [`HASH_EVERY`] ticks. It is sent once and may get lost: the report has
    /// the one that counts.
    pub fn hash(&mut self, hash: StateHash) -> Result<(), Violation> {
        if hash.ticks != self.tick || !hash.ticks.is_multiple_of(HASH_EVERY) {
            return Err(Violation::Report);
        }
        self.hash = Some(hash);
        Ok(())
    }

    /// The race ended here.
    pub fn finish(&mut self, result: RaceResult, now: Duration) -> Result<(), Violation> {
        let race = self.race.as_ref().ok_or(Violation::Phase)?;
        if self.phase != PlayerPhase::Racing {
            return Err(Violation::Phase);
        }
        result.check().map_err(Violation::Limits)?;
        let state = result.state;
        let as_loaded = state.ticks != 0 || state.hash == self.opening;
        if state.ticks != self.tick || !as_loaded || !result.fits(race, &self.gone) {
            return Err(Violation::Report);
        }
        self.phase = PlayerPhase::Reporting;
        self.link.send(Message::Result(result), now);
        Ok(())
    }

    /// The player leaves. After its report this does nothing: the others may
    /// still need its last input, so go on until it is
    /// [closed](PlayerPhase::Closed).
    pub fn quit(&mut self, now: Duration) {
        use PlayerPhase::*;
        if !matches!(self.phase, Reporting | Leaving | Closed(_)) {
            self.phase = Leaving;
            self.link.send(Message::Quit, now);
        }
    }

    /// The next tick of the others' input this player needs.
    fn needs(&self) -> u32 {
        let Some(race) = &self.race else { return 0 };
        if race.event.delivery == Delivery::Framed {
            return self.frames.next();
        }
        let others = (0..race.humans.len()).filter(|s| *s != usize::from(self.place.slot));
        others.map(|s| self.tracks[s].next()).min().unwrap_or(0)
    }

    /// The tick from which on the relay wants this player's input, if `p` can
    /// say that.
    ///
    /// Forwarded, it acknowledges input that was sent. With frames it also
    /// moves past input that came too late or never, but not further than a
    /// relay goes on without an answer. A control message then counts
    /// whatever else its packet says: it may be what tells this player that
    /// it was too far behind.
    fn wanted(&self, p: &Packet) -> Result<u32, Violation> {
        let Some(race) = &self.race else {
            return match p.need_tick {
                0 => Ok(0),
                _ => Err(Violation::Acknowledgement),
            };
        };
        let event = &race.event;
        let closed = self.frames.next() + window(event.tick_rate);
        let (furthest, known) = match event.delivery {
            Delivery::Forwarded => (self.emitted, None),
            Delivery::Framed => {
                let known = p.message.is_control().then_some(self.relay_needs);
                (self.emitted.max(closed), known)
            }
        };
        let aligned = p.need_tick.is_multiple_of(event.ticks_per_sample.into());
        if aligned && p.need_tick <= furthest {
            return Ok(p.need_tick);
        }
        known.ok_or(Violation::Acknowledgement)
    }

    /// Take in a packet from the relay.
    pub fn receive(&mut self, p: &Packet, now: Duration) -> Result<(), Violation> {
        if p.sender != RELAY {
            return Err(Violation::Address);
        }
        let new = self.link.check(p)?;
        let wanted = self.wanted(p)?;
        if new && !matches!(self.phase, PlayerPhase::Closed(_)) {
            self.act(p, now)?;
        }
        self.link.accept(p, now);
        self.relay_needs = self.relay_needs.max(wanted);
        let framed = |r: &Race| r.event.delivery == Delivery::Framed;
        if self.race.as_ref().is_some_and(framed) {
            self.tracks[usize::from(self.place.slot)].skip(self.relay_needs);
        }
        Ok(())
    }

    /// Do what a message says. When it can't be, nothing has changed.
    fn act(&mut self, p: &Packet, now: Duration) -> Result<(), Violation> {
        match &p.message {
            Message::KeepAlive => Ok(()),
            Message::Closed(verdict) => {
                self.phase = PlayerPhase::Closed(End::Closed(*verdict));
                Ok(())
            }
            Message::Dropped(d) => self.dropped(*d),
            // It is on its way out, whatever else the relay still says.
            _ if self.phase == PlayerPhase::Leaving => Ok(()),
            Message::Race(race) => self.described(race, now),
            Message::PlayerData(piece) => self.piece(piece, now),
            Message::Start(start) => {
                if self.phase != PlayerPhase::Ready {
                    return Err(Violation::Phase);
                }
                self.phase = PlayerPhase::Racing;
                self.start = Some(start.here(p, now));
                Ok(())
            }
            Message::PeerInput(m) => {
                let slot = usize::from(m.slot);
                let limit = self.input_limit(Delivery::Forwarded, &m.input.samples)?;
                if m.slot == self.place.slot || !self.has_player(m.slot) {
                    return Err(Violation::Address);
                }
                let (first, samples) = (m.input.first_tick, &m.input.samples);
                let end = first as usize + samples.len() * self.stride() as usize;
                let gone = self.gone.iter().find(|d| d.slot == m.slot);
                if gone.is_some_and(|d| end > d.tick as usize) {
                    return Err(Violation::Conflict);
                }
                self.tracks[slot].accept(first, samples, limit).map(drop)
            }
            Message::Frames(m) => self.official(m),
            _ => Err(Violation::Phase),
        }
    }

    /// Take the relay's frames, as far as they go on from the ones before.
    fn official(&mut self, m: &Frames) -> Result<(), Violation> {
        let samples = m.frames.iter().flat_map(|f| f.samples.iter().flatten());
        let samples: Vec<Sample> = samples.copied().collect();
        let limit = self.input_limit(Delivery::Framed, &samples)?;
        let ticks = (m.first_tick..).step_by(self.stride() as usize);
        let mut taken = m.frames.len();
        let mut before = self.last_frame;
        let next = self.frames.next();
        for (i, (tick, frame)) in ticks.zip(&m.frames).enumerate() {
            // After a gap nothing is taken anyway.
            if tick < next || m.first_tick > next {
                continue;
            }
            let slots = self.slots_at(tick);
            if frame.present() & !slots != 0 {
                return Err(Violation::Conflict);
            }
            // Someone is out. `Dropped` says who and why, and may come later:
            // until then the race stops here, and the relay sends this again.
            if frame.present() != slots {
                taken = i;
                break;
            }
            if !frame.repeats_where_filled(before.as_ref()) {
                return Err(Violation::Conflict);
            }
            before = Some(*frame);
        }
        let frames = &m.frames[..taken];
        if self.frames.accept(m.first_tick, frames, limit)? {
            self.last_frame = frames.last().copied();
            if taken == m.frames.len() {
                self.lead = m.lead;
            }
        }
        Ok(())
    }

    /// The players that are in the race at `tick`, as bits by slot.
    fn slots_at(&self, tick: u32) -> u8 {
        let humans = self.race.as_ref().map_or(0, |r| r.humans.len());
        let gone = self.gone.iter().filter(|d| d.tick <= tick);
        gone.fold((1 << humans) - 1, |slots, d| slots & !(1 << d.slot))
    }

    /// The ticks of one sample.
    fn stride(&self) -> u32 {
        let stride = self.race.as_ref().map(|r| r.event.ticks_per_sample);
        stride.unwrap_or(1).into()
    }

    fn has_player(&self, slot: u8) -> bool {
        let humans = self.race.as_ref().map_or(0, |r| r.humans.len());
        usize::from(slot) < humans
    }

    /// The tick up to which input of this kind is taken, when it is at all.
    /// It may overtake the start, which then comes again.
    fn input_limit(&self, delivery: Delivery, samples: &[Sample]) -> Result<u32, Violation> {
        use PlayerPhase::*;
        let (Some(race), Ready | Racing | Reporting) = (&self.race, self.phase) else {
            return Err(Violation::Phase);
        };
        if race.event.delivery != delivery {
            return Err(Violation::Phase);
        }
        if (samples.iter()).any(|s| s.channels() != race.event.channels) {
            return Err(Violation::Channels);
        }
        Ok(self.tick + window(race.event.tick_rate))
    }

    fn described(&mut self, race: &Race, now: Duration) -> Result<(), Violation> {
        if self.phase != PlayerPhase::Joining {
            return Err(Violation::Phase);
        }
        let ticks = race.event.ticks_per_sample;
        self.frames = Track::new(ticks).map_err(Violation::Limits)?;
        for track in &mut self.tracks {
            *track = Track::new(ticks).map_err(Violation::Limits)?;
        }
        self.phase = PlayerPhase::Loading;
        self.race = Some(race.clone());
        if let Err(why) = race.accept(&self.place, &self.hello) {
            self.refuse(why, now);
        }
        Ok(())
    }

    fn piece(&mut self, p: &PlayerData, now: Duration) -> Result<(), Violation> {
        if self.phase != PlayerPhase::Loading {
            return Err(Violation::Phase);
        }
        if p.slot == self.place.slot || !self.has_player(p.slot) {
            return Err(Violation::Address);
        }
        let human = |r: &Race| r.humans[usize::from(p.slot)].pick.loadout;
        if matches!(self.race.as_ref().map(human), Some(Loadout::Preset(_))) {
            return Err(Violation::Phase);
        }
        let block = &mut self.blocks[usize::from(p.slot)];
        if block.len() != usize::from(p.piece) * PlayerData::PIECE {
            return Err(Violation::Conflict);
        }
        block.extend_from_slice(&p.bytes);
        if block.len() == PLAYER_DATA_BYTES && self.block(p.slot).is_none() {
            self.refuse(Mismatch::PlayerData, now);
        }
        Ok(())
    }

    fn dropped(&mut self, d: Dropped) -> Result<(), Violation> {
        use PlayerPhase::*;
        if !matches!(self.phase, Racing | Reporting | Leaving) {
            return Err(Violation::Phase);
        }
        if d.slot == self.place.slot {
            self.phase = Closed(End::Out(d.reason));
            return Ok(());
        }
        let again = self.gone.iter().any(|g| g.slot == d.slot);
        if again || !self.has_player(d.slot) {
            return Err(Violation::Conflict);
        }
        if !d.tick.is_multiple_of(self.stride()) {
            return Err(Violation::Unaligned);
        }
        // Its input up to here was official.
        let framed = |r: &Race| r.event.delivery == Delivery::Framed;
        let official = if self.race.as_ref().is_some_and(framed) {
            self.frames.next()
        } else {
            self.tracks[usize::from(d.slot)].next()
        };
        if d.tick < official {
            return Err(Violation::Conflict);
        }
        self.gone.push(d);
        Ok(())
    }

    /// What is to be sent now. Call it at least every few milliseconds, also
    /// while the race loads.
    pub fn poll(&mut self, now: Duration) -> Vec<Packet> {
        let rate = self.race.as_ref().map_or(0, |r| r.event.tick_rate);
        let unanswered = self.sampled() - self.relay_needs.min(self.sampled());
        let is_lost = self.link.is_lost(now) || unanswered > window(rate);
        if !matches!(self.phase, PlayerPhase::Closed(_)) && is_lost {
            self.phase = PlayerPhase::Closed(End::LinkLost);
        }
        let need = self.needs();
        if matches!(self.phase, PlayerPhase::Closed(_)) {
            // Only to say that the relay's last message was received.
            let answer = self.link.owes_answer(now);
            return Vec::from_iter(answer.then(|| self.link.packet(Message::KeepAlive, need, now)));
        }
        let mut out = Vec::from_iter(self.link.control(need, now));
        if matches!(self.phase, PlayerPhase::Racing | PlayerPhase::Reporting) {
            let own = &self.tracks[usize::from(self.place.slot)];
            let (sent, at) = self.input_sent;
            let due = own.next() > sent || now - at >= INPUT_REPEAT;
            if own.next() > self.relay_needs && due {
                let input = Input::of(own, self.relay_needs);
                let end = input.first_tick + input.samples.len() as u32 * self.stride();
                self.emitted = self.emitted.max(end);
                self.input_sent = (own.next(), now);
                out.push(self.link.packet(Message::Input(input), need, now));
            }
            if let Some(hash) = self.hash.take() {
                out.push(self.link.packet(Message::StateHash(hash), need, now));
            }
        }
        out.extend(self.link.keep_alive(need, now));
        out
    }
}
