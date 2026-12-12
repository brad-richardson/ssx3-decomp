//! Pad samples: one player's, and the frames the relay makes of everyone's.

use crate::wire::{limit, Error, Reader};
use crate::{Track, HEADER_BYTES, MAX_PACKET, MAX_PLAYERS, MAX_TICK};

/// The most channels (buttons and stick axes) a sample can hold.
pub const CHANNELS: usize = 24;
/// The most samples, or frames, in one packet. With many channels in use
/// fewer fit in [`MAX_PACKET`](crate::MAX_PACKET).
pub const MAX_SAMPLES: usize = 64;

/// Stands for a sample that is the same as the one before it. It is in the
/// place of the channel count, which is never that high.
const SAME: u8 = 0xff;

/// One pad sample, as the game packs it (`InputSync_PackSample`): a value for
/// each channel of the player's pad, where 0 is released or centred.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sample {
    channels: u8,
    values: [u8; CHANNELS],
}

impl Sample {
    /// A sample of a pad with `values.len()` channels.
    pub fn new(values: &[u8]) -> Result<Sample, Error> {
        limit((1..=CHANNELS).contains(&values.len()), "channels")?;
        let mut all = [0; CHANNELS];
        all[..values.len()].copy_from_slice(values);
        Ok(Sample {
            channels: values.len() as u8,
            values: all,
        })
    }

    pub fn values(&self) -> &[u8] {
        &self.values[..usize::from(self.channels)]
    }

    pub fn channels(&self) -> u8 {
        self.channels
    }

    /// The bytes [`Sample::write`] takes.
    fn size(&self, before: Option<&Sample>) -> usize {
        if before == Some(self) {
            return 1;
        }
        4 + self.values.iter().filter(|v| **v != 0).count()
    }

    /// [`SAME`] for a sample equal to `before`, else the game's bytes: the
    /// channel count, a 24-bit mask of the channels that are not 0, and the
    /// value of each of those.
    fn write(&self, before: Option<&Sample>, out: &mut Vec<u8>) {
        if before == Some(self) {
            out.push(SAME);
            return;
        }
        let mask = (self.values.iter().enumerate())
            .filter(|(_, v)| **v != 0)
            .fold(0u32, |m, (i, _)| m | 1 << i);
        out.push(self.channels);
        out.extend_from_slice(&mask.to_le_bytes()[..3]);
        out.extend(self.values.iter().filter(|v| **v != 0));
    }

    fn read(before: Option<&Sample>, r: &mut Reader) -> Result<Sample, Error> {
        let channels = r.u8()?;
        if channels == SAME {
            return before.copied().ok_or(Error::Value("repeated sample"));
        }
        limit((1..=CHANNELS).contains(&usize::from(channels)), "channels")?;
        let [a, b, c] = r.array()?;
        let mask = u32::from_le_bytes([a, b, c, 0]);
        limit(mask >> channels == 0, "channel mask")?;
        let mut values = [0; CHANNELS];
        for (i, v) in values.iter_mut().enumerate() {
            if mask >> i & 1 != 0 {
                *v = r.u8()?;
                limit(*v != 0, "channel value")?;
            }
        }
        let sample = Sample { channels, values };
        limit(before != Some(&sample), "repeated sample")?;
        Ok(sample)
    }
}

/// Consecutive samples of one player's pad, oldest first. Each holds for
/// [`ticks_per_sample`](crate::Event::ticks_per_sample) ticks, the first from
/// `first_tick` on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Input {
    pub first_tick: u32,
    pub samples: Vec<Sample>,
}

impl Input {
    pub(crate) fn check(&self) -> Result<(), Error> {
        limit(self.first_tick <= MAX_TICK, "first tick")?;
        limit((1..=MAX_SAMPLES).contains(&self.samples.len()), "samples")
    }

    /// The samples of `track` from `tick` on, as many as fit in a packet.
    /// Older ones come first: the receiver can't use a sample after a gap.
    pub fn of(track: &Track<Sample>, tick: u32) -> Input {
        Input::within(MAX_PACKET - HEADER_BYTES, track, tick)
    }

    /// As many as fit in `room` bytes, with the tick and the count.
    fn within(room: usize, track: &Track<Sample>, tick: u32) -> Input {
        let mut left = room - 5;
        let (first_tick, all) = track.from(tick);
        let mut samples: Vec<Sample> = Vec::new();
        for s in all.take(MAX_SAMPLES) {
            match left.checked_sub(s.size(samples.last())) {
                Some(rest) => left = rest,
                None => break,
            }
            samples.push(*s);
        }
        Input {
            first_tick,
            samples,
        }
    }

    pub(crate) fn write(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.first_tick.to_le_bytes());
        out.push(self.samples.len() as u8);
        let mut before = None;
        for s in &self.samples {
            s.write(before, out);
            before = Some(s);
        }
    }

    pub(crate) fn read(r: &mut Reader) -> Result<Input, Error> {
        let first_tick = r.u32()?;
        let n = r.u8()?;
        let mut samples: Vec<Sample> = Vec::new();
        for _ in 0..n {
            samples.push(Sample::read(samples.last(), r)?);
        }
        Ok(Input {
            first_tick,
            samples,
        })
    }
}

/// Another player's samples, as the relay passes them on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerInput {
    pub slot: u8,
    pub input: Input,
}

impl PeerInput {
    /// [`Input::of`] for the track of the player in `slot`.
    pub fn of(slot: u8, track: &Track<Sample>, tick: u32) -> PeerInput {
        let input = Input::within(MAX_PACKET - HEADER_BYTES - 1, track, tick);
        PeerInput { slot, input }
    }
}

/// What every player's pad is for one sample's ticks. The relay decided it,
/// and every game plays exactly this, also for its own player.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Frame {
    /// By slot; `None` where there is no player, or no longer one.
    pub samples: [Option<Sample>; MAX_PLAYERS as usize],
    /// Bit n: the sample of slot n did not come in time, and is the one of
    /// the frame before (all 0 in the race's first frame).
    pub filled: u8,
}

/// Consecutive closed frames, oldest first, the first from `first_tick` on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frames {
    pub first_tick: u32,
    /// How long before the time its frame had to close the receiver's own
    /// sample came, in microseconds, for the newest frame here. `None` when
    /// it was filled in. What a player sets its input delay by.
    pub lead: Option<u32>,
    pub frames: Vec<Frame>,
}

/// [`Frames::lead`] of a sample that didn't come.
const NO_LEAD: u32 = u32::MAX;

impl Frame {
    /// The slots that have a sample, as bits.
    pub(crate) fn present(&self) -> u8 {
        (self.samples.iter().enumerate())
            .filter(|(_, s)| s.is_some())
            .fold(0, |m, (i, _)| m | 1 << i)
    }

    /// A sample that was filled in is the one of the frame before, and before
    /// the first frame a released one.
    pub(crate) fn repeats_where_filled(&self, before: Option<&Frame>) -> bool {
        let filled = |slot: &usize| self.filled >> slot & 1 != 0;
        (0..self.samples.len())
            .filter(filled)
            .all(|slot| match before {
                Some(before) => self.samples[slot] == before.samples[slot],
                None => self.samples[slot].is_some_and(|s| s.values().iter().all(|v| *v == 0)),
            })
    }

    fn check(&self) -> Result<(), Error> {
        limit(self.present() != 0, "frame slots")?;
        limit(self.filled & !self.present() == 0, "filled slots")
    }
}

impl Frames {
    pub(crate) fn check(&self) -> Result<(), Error> {
        limit(self.first_tick <= MAX_TICK, "first tick")?;
        limit((1..=MAX_SAMPLES).contains(&self.frames.len()), "frames")?;
        limit(self.lead != Some(NO_LEAD), "lead")?;
        self.frames.iter().try_for_each(Frame::check)
    }

    /// After the tick and the lead, per frame: the slots with a sample, the
    /// slots filled in, and the samples by slot.
    pub(crate) fn write(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.first_tick.to_le_bytes());
        out.extend_from_slice(&self.lead.unwrap_or(NO_LEAD).to_le_bytes());
        out.push(self.frames.len() as u8);
        let mut before = [None; MAX_PLAYERS as usize];
        for frame in &self.frames {
            out.extend_from_slice(&[frame.present(), frame.filled]);
            for (sample, before) in frame.samples.iter().zip(&before) {
                if let Some(s) = sample {
                    s.write(before.as_ref(), out);
                }
            }
            before = frame.samples;
        }
    }

    pub(crate) fn read(r: &mut Reader) -> Result<Frames, Error> {
        let first_tick = r.u32()?;
        let lead = Some(r.u32()?).filter(|lead| *lead != NO_LEAD);
        let n = r.u8()?;
        let mut frames = Vec::new();
        let mut before = [None; MAX_PLAYERS as usize];
        for _ in 0..n {
            let (present, filled) = (r.u8()?, r.u8()?);
            limit(present >> MAX_PLAYERS == 0, "frame slots")?;
            let mut samples = [None; MAX_PLAYERS as usize];
            for (slot, sample) in samples.iter_mut().enumerate() {
                if present >> slot & 1 != 0 {
                    *sample = Some(Sample::read(before[slot].as_ref(), r)?);
                }
            }
            before = samples;
            frames.push(Frame { samples, filled });
        }
        Ok(Frames {
            first_tick,
            lead,
            frames,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packed(s: &Sample) -> Vec<u8> {
        let mut out = Vec::new();
        s.write(None, &mut out);
        out
    }

    fn read(bytes: &[u8]) -> Result<Sample, Error> {
        Sample::read(None, &mut Reader(bytes))
    }

    #[test]
    fn a_sample_is_packed_as_the_game_packs_it() {
        // 18 channels; 0, 9 and 17 pressed.
        let mut pad = [0u8; 18];
        (pad[0], pad[9], pad[17]) = (255, 1, 128);
        let s = Sample::new(&pad).unwrap();
        assert_eq!(packed(&s), [18, 0x01, 0x02, 0x02, 255, 1, 128]);
        assert_eq!(read(&packed(&s)), Ok(s));
        assert_eq!(s.values(), pad);
        assert_eq!(s.channels(), 18);
    }

    #[test]
    fn a_full_sample_and_a_released_one_fit() {
        let full = Sample::new(&[7; CHANNELS]).unwrap();
        assert_eq!(packed(&full).len(), 28);
        assert_eq!(read(&packed(&full)), Ok(full));
        assert_eq!(packed(&Sample::new(&[0]).unwrap()), [1, 0, 0, 0]);
        assert_eq!(Sample::new(&[0; 25]), Err(Error::Value("channels")));
        assert_eq!(Sample::new(&[]), Err(Error::Value("channels")));
    }

    /// One way to write a sample: the one that repeats must be written short,
    /// and the first has nothing to repeat.
    #[test]
    fn a_sample_like_the_one_before_is_one_byte() {
        let s = Sample::new(&[0, 9]).unwrap();
        let mut out = Vec::new();
        s.write(Some(&s), &mut out);
        assert_eq!(out, [0xff]);
        assert_eq!(Sample::read(Some(&s), &mut Reader(&out)), Ok(s));
        let repeated = Err(Error::Value("repeated sample"));
        assert_eq!(read(&out), repeated);
        assert_eq!(Sample::read(Some(&s), &mut Reader(&packed(&s))), repeated);
    }

    #[test]
    fn samples_the_game_never_packs_are_refused() {
        for (bytes, why) in [
            (&[25u8, 0, 0, 0][..], Error::Value("channels")),
            (&[0, 0, 0, 0], Error::Value("channels")),
            (&[8, 0, 1, 0, 9], Error::Value("channel mask")),
            (&[8, 1, 0, 0, 0], Error::Value("channel value")),
            (&[8, 3, 0, 0, 9], Error::Length),
            (&[8, 0, 0], Error::Length),
        ] {
            assert_eq!(read(bytes), Err(why), "{bytes:?}");
        }
    }
}
