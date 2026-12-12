//! Inputs kept by tick, at either end of a link: what still has to be sent
//! again, or still has to be played.

use crate::race::MAX_TICKS_PER_SAMPLE;
use crate::wire::{limit, Error};
use crate::{Violation, MAX_TICK};
use std::collections::VecDeque;

/// One player's [samples](crate::Sample), or the relay's
/// [frames](crate::Frame), without a gap from the first one kept to
/// [`next`](Track::next).
///
/// The game's own ring holds 60 ticks, half a second at 120 Hz, and can't
/// give back what a longer outage lost; this keeps what it is not told to
/// [`forget`](Track::forget) or to [`skip`](Track::skip).
#[derive(Debug, Clone)]
pub struct Track<T> {
    ticks_per_entry: u32,
    /// The tick of the first entry kept.
    first: u32,
    entries: VecDeque<T>,
}

/// An empty track with an entry for every tick.
impl<T> Default for Track<T> {
    fn default() -> Track<T> {
        Track {
            ticks_per_entry: 1,
            first: 0,
            entries: VecDeque::new(),
        }
    }
}

impl<T: Clone + PartialEq> Track<T> {
    pub fn new(ticks_per_entry: u8) -> Result<Track<T>, Error> {
        limit(
            (1..=MAX_TICKS_PER_SAMPLE).contains(&ticks_per_entry),
            "ticks per sample",
        )?;
        Ok(Track {
            ticks_per_entry: u32::from(ticks_per_entry),
            ..Track::default()
        })
    }

    /// The tick the next entry is for.
    pub fn next(&self) -> u32 {
        self.first + self.entries.len() as u32 * self.ticks_per_entry
    }

    /// The entry that holds at `tick`, if it is here and still kept.
    pub fn at(&self, tick: u32) -> Option<&T> {
        let i = tick.checked_sub(self.first)? / self.ticks_per_entry;
        self.entries.get(i as usize)
    }

    /// Add an entry of one's own.
    pub fn push(&mut self, entry: T) -> Result<(), Violation> {
        if self.next() + self.ticks_per_entry > MAX_TICK {
            return Err(Violation::TooFarAhead);
        }
        self.entries.push_back(entry);
        Ok(())
    }

    /// Take in `entries`, which start at `first_tick` and end at `limit` at
    /// the latest. Nothing is taken unless all of them may be: an entry for a
    /// tick that is kept here has to be the same, and adds nothing. One for a
    /// tick that is settled, and no longer kept, is passed over. After a gap
    /// nothing is taken either, as the sender starts from what is missing
    /// here anyway. `true` when there was something new.
    pub fn accept(
        &mut self,
        first_tick: u32,
        entries: &[T],
        limit: u32,
    ) -> Result<bool, Violation> {
        if !first_tick.is_multiple_of(self.ticks_per_entry) {
            return Err(Violation::Unaligned);
        }
        let next = self.next();
        let end = first_tick as usize + entries.len() * self.ticks_per_entry as usize;
        if end > limit.min(MAX_TICK) as usize {
            return Err(Violation::TooFarAhead);
        }
        if first_tick > next {
            return Ok(false);
        }
        let ticks = (first_tick..).step_by(self.ticks_per_entry as usize);
        for (tick, entry) in ticks.zip(entries) {
            if self.at(tick).is_some_and(|known| known != entry) {
                return Err(Violation::Conflict);
            }
        }
        let known = ((next - first_tick) / self.ticks_per_entry) as usize;
        let new = entries.get(known..).unwrap_or_default();
        self.entries.extend(new.iter().cloned());
        Ok(!new.is_empty())
    }

    /// The entries from the one that holds at `tick` on, with its first tick.
    pub fn from(&self, tick: u32) -> (u32, impl Iterator<Item = &T>) {
        let skip = tick.saturating_sub(self.first) / self.ticks_per_entry;
        let first = self.first + skip * self.ticks_per_entry;
        (first, self.entries.iter().skip(skip as usize))
    }

    /// Drop what ends at or before `tick`.
    pub fn forget(&mut self, tick: u32) {
        while !self.entries.is_empty() && self.first + self.ticks_per_entry <= tick {
            self.entries.pop_front();
            self.first += self.ticks_per_entry;
        }
    }

    /// What is before `tick`, the first of an entry, is settled without this
    /// track: drop it, and go on from `tick` if that isn't reached yet.
    pub fn skip(&mut self, tick: u32) {
        self.forget(tick);
        if tick > self.next() {
            self.first = tick;
            self.entries.clear();
        }
    }
}
