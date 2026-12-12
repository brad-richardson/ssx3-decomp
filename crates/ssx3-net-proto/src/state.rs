//! The hash two games compare to know that their races are still the same.

use crate::wire::Fnv;
use crate::StateHash;

/// A [`StateHash`] is sent every this many ticks.
pub const HASH_EVERY: u32 = 60;

/// The fields of one rider that are hashed, at the end of a tick.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RiderState {
    /// World position (`Rider+0x110`).
    pub position: [f32; 3],
    /// Orientation quaternion (`Rider+0x120`).
    pub rotation: [f32; 4],
    /// Velocity (`Rider+0x1e0`).
    pub velocity: [f32; 3],
    /// Total score (`RiderMetrix+0x198`).
    pub score: i32,
    /// The finish tick with its penalties (`Rider+0x478`).
    pub finish_tick: i32,
    /// The rider gave up or ran out of time (`Rider+0x480`).
    pub did_not_finish: bool,
}

/// What is hashed of a race, loaded or after one tick. Only named fields,
/// never ranges of the game's memory: some words of every rider (pointers, the
/// camera, which pad is the player's) differ between two games that agree.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RaceState<'a> {
    /// The generator the race draws from (`Rand_NextGame`, 0x4ff030). Not the
    /// main one (`Rand_NextMain`): particles and cameras draw from it once per
    /// image, so it differs between two games that agree.
    pub random: [u32; 6],
    /// Every rider of the race in roster order, the computer's too. One that
    /// is out of the race stays in its place, with the fields it had after the
    /// last tick it was in.
    pub riders: &'a [RiderState],
}

/// The hash of a whole race so far. Each tick's fields are hashed on top of
/// the hash before them, so a difference in any tick shows in the later
/// hashes too, but for a chance of 1 in 2^64, and one hash every
/// [`HASH_EVERY`] ticks is enough.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateChain(StateHash);

impl StateChain {
    /// The chain of a loaded race before tick 0.
    pub fn new(opening: &RaceState) -> StateChain {
        StateChain(StateHash {
            ticks: 0,
            hash: hash(Fnv::new().0, 0, opening),
        })
    }

    /// Add the state after the next tick.
    pub fn push(&mut self, state: &RaceState) {
        let ticks = self.0.ticks + 1;
        self.0 = StateHash {
            ticks,
            hash: hash(self.0.hash, ticks, state),
        };
    }

    /// The ticks pushed and their hash, to send or to compare.
    pub fn so_far(&self) -> StateHash {
        self.0
    }
}

/// The hash of, in this order and little-endian: the hash before, the number
/// of ticks run, the generator, the number of riders, and each rider's fields
/// as declared. Floats go in as their bits.
fn hash(before: u64, ticks: u32, state: &RaceState) -> u64 {
    let mut h = Fnv::new();
    h.bytes(&before.to_le_bytes());
    h.u32(ticks);
    state.random.iter().for_each(|w| h.u32(*w));
    h.u32(state.riders.len() as u32);
    for r in state.riders {
        for v in r.position.iter().chain(&r.rotation).chain(&r.velocity) {
            h.u32(v.to_bits());
        }
        h.u32(r.score as u32);
        h.u32(r.finish_tick as u32);
        h.u32(u32::from(r.did_not_finish));
    }
    h.0
}

#[cfg(test)]
mod tests {
    use super::*;

    const RIDER: RiderState = RiderState {
        position: [1.0, -2.0, 3.5],
        rotation: [0.0, 0.0, 0.6, 0.8],
        velocity: [100.0, 0.0, -50.0],
        score: 4150,
        finish_tick: 0,
        did_not_finish: false,
    };
    const RANDOM: [u32; 6] = [1, 2, 3, 4, 5, 6];

    /// The chain of an opening and the ticks after it.
    fn chain(states: &[([u32; 6], &[RiderState])]) -> StateHash {
        let mut states = (states.iter()).map(|&(random, riders)| RaceState { random, riders });
        let mut c = StateChain::new(&states.next().unwrap());
        states.for_each(|s| c.push(&s));
        c.so_far()
    }

    /// Any one field, changed by its smallest step, changes the hash.
    #[test]
    fn every_field_counts() {
        let want = chain(&[(RANDOM, &[RIDER, RIDER])]);
        let mut changed: Vec<RiderState> = Vec::new();
        let next = |v: f32| f32::from_bits(v.to_bits() ^ 1);
        for i in 0..3 {
            let mut r = RIDER;
            r.position[i] = next(r.position[i]);
            changed.push(r);
            let mut r = RIDER;
            r.velocity[i] = next(r.velocity[i]);
            changed.push(r);
        }
        for i in 0..4 {
            let mut r = RIDER;
            r.rotation[i] = next(r.rotation[i]);
            changed.push(r);
        }
        changed.push(RiderState {
            score: 4151,
            ..RIDER
        });
        changed.push(RiderState {
            finish_tick: 1,
            ..RIDER
        });
        changed.push(RiderState {
            did_not_finish: true,
            ..RIDER
        });
        for r in changed {
            assert_ne!(chain(&[(RANDOM, &[r, RIDER])]), want, "{r:?}");
            assert_ne!(chain(&[(RANDOM, &[RIDER, r])]), want, "{r:?}");
        }
        for i in 0..6 {
            let mut random = RANDOM;
            random[i] ^= 1;
            assert_ne!(chain(&[(random, &[RIDER, RIDER])]), want);
        }
    }

    /// A race that differed for one tick and then agreed again still differs.
    #[test]
    fn a_difference_stays_in_every_later_hash() {
        let other = RiderState { score: 1, ..RIDER };
        let same = [(RANDOM, &[RIDER][..]); 200];
        let mut once = same;
        let other = [other];
        once[7].1 = &other;
        for end in [8, 60, 200] {
            assert_ne!(chain(&same[..end]), chain(&once[..end]), "{end}");
        }
        assert_eq!(chain(&same[..7]), chain(&once[..7]));
    }
}
