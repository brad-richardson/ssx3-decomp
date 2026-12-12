//! One player's pad, sample by sample.

use crate::wire::{limit, Error, Reader};
use crate::MAX_TICK;

/// The most channels (buttons and stick axes) a sample can hold.
pub const CHANNELS: usize = 24;
/// Samples a packet normally carries: the new one and the 11 before it, so
/// that 11 packets in a row can be lost.
pub const INPUT_REPEAT: usize = 12;
/// The most samples in one packet: after a longer gap a side sends on from
/// what the other acknowledged, and catches up faster than it plays.
pub const MAX_SAMPLES: usize = 32;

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
        limit(values.len() <= CHANNELS, "channels")?;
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

    /// The game's bytes: the channel count, a 24-bit mask of the channels
    /// that are not 0, and the value of each of those.
    pub(crate) fn write(&self, out: &mut Vec<u8>) {
        let mask = (self.values.iter().enumerate())
            .filter(|(_, v)| **v != 0)
            .fold(0u32, |m, (i, _)| m | 1 << i);
        out.push(self.channels);
        out.extend_from_slice(&mask.to_le_bytes()[..3]);
        out.extend(self.values.iter().filter(|v| **v != 0));
    }

    pub(crate) fn read(r: &mut Reader) -> Result<Sample, Error> {
        let channels = r.u8()?;
        limit(usize::from(channels) <= CHANNELS, "channels")?;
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
        Ok(Sample { channels, values })
    }
}

/// Consecutive samples of the sender's pad, oldest first. Each holds for
/// [`ticks_per_sample`](crate::Hello::ticks_per_sample) ticks, the first from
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

    pub(crate) fn write(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.first_tick.to_le_bytes());
        out.push(self.samples.len() as u8);
        for s in &self.samples {
            s.write(out);
        }
    }

    pub(crate) fn read(r: &mut Reader) -> Result<Input, Error> {
        let first_tick = r.u32()?;
        let n = usize::from(r.u8()?);
        limit(n <= MAX_SAMPLES, "samples")?;
        let samples = (0..n).map(|_| Sample::read(r)).collect::<Result<_, _>>()?;
        Ok(Input {
            first_tick,
            samples,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packed(s: &Sample) -> Vec<u8> {
        let mut out = Vec::new();
        s.write(&mut out);
        out
    }

    #[test]
    fn a_sample_is_packed_as_the_game_packs_it() {
        // 18 channels; 0, 9 and 17 pressed.
        let mut pad = [0u8; 18];
        (pad[0], pad[9], pad[17]) = (255, 1, 128);
        let s = Sample::new(&pad).unwrap();
        assert_eq!(packed(&s), [18, 0x01, 0x02, 0x02, 255, 1, 128]);
        assert_eq!(Sample::read(&mut Reader(&packed(&s))), Ok(s));
        assert_eq!(s.values(), pad);
    }

    #[test]
    fn a_full_sample_and_an_empty_one_fit() {
        let full = Sample::new(&[7; CHANNELS]).unwrap();
        assert_eq!(packed(&full).len(), 28);
        assert_eq!(Sample::read(&mut Reader(&packed(&full))), Ok(full));
        assert_eq!(packed(&Sample::new(&[]).unwrap()), [0; 4]);
        assert_eq!(Sample::new(&[0; 25]), Err(Error::Value("channels")));
    }

    #[test]
    fn samples_the_game_never_packs_are_refused() {
        for (bytes, why) in [
            (&[25u8, 0, 0, 0][..], Error::Value("channels")),
            (&[8, 0, 1, 0, 9], Error::Value("channel mask")),
            (&[8, 1, 0, 0, 0], Error::Value("channel value")),
            (&[8, 3, 0, 0, 9], Error::Length),
            (&[8, 0, 0], Error::Length),
        ] {
            assert_eq!(Sample::read(&mut Reader(bytes)), Err(why), "{bytes:?}");
        }
    }
}
