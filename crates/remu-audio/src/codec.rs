//! Opus, one frame of 20 ms at a time.
//!
//! The codec is libopus translated to Rust line by line, so its functions take
//! raw pointers and are all `unsafe`. This module is the only place that calls
//! them.

#![allow(unsafe_code)]

use std::panic::{catch_unwind, AssertUnwindSafe};

use unsafe_libopus::{self, OpusDecoder, OpusEncoder};

use crate::{AudioError, CHANNELS, FRAME, FRAME_SAMPLES, MAX_PACKET, SAMPLE_RATE};

/// How often a codec may fall over before it is given up.
const TRIES: u32 = 3;

/// Anything that is not a finite sample within range becomes one that is.
fn sane(sample: f32) -> f32 {
    if sample.is_finite() {
        sample.clamp(-1.0, 1.0)
    } else {
        0.0
    }
}

struct RawEncoder(*mut OpusEncoder);

// SAFETY: the pointer owns its allocation, nothing else holds it, and libopus
// keeps no thread-local state.
unsafe impl Send for RawEncoder {}

impl RawEncoder {
    fn new(bitrate: i32) -> Result<Self, AudioError> {
        let mut error = 0;
        // SAFETY: the arguments are plain numbers and `error` outlives the call.
        let encoder = unsafe {
            unsafe_libopus::opus_encoder_create(
                SAMPLE_RATE as i32,
                CHANNELS as i32,
                unsafe_libopus::OPUS_APPLICATION_AUDIO,
                &mut error,
            )
        };
        if encoder.is_null() || error != unsafe_libopus::OPUS_OK {
            return Err(AudioError::Codec);
        }
        let encoder = Self(encoder);
        // SAFETY: the pointer came from the constructor above, and this request
        // takes one i32.
        let set = unsafe {
            unsafe_libopus::opus_encoder_ctl!(
                encoder.0,
                unsafe_libopus::OPUS_SET_BITRATE_REQUEST,
                bitrate
            )
        };
        if set != unsafe_libopus::OPUS_OK {
            return Err(AudioError::Codec);
        }
        Ok(encoder)
    }
}

impl Drop for RawEncoder {
    fn drop(&mut self) {
        // SAFETY: made by `opus_encoder_create` and destroyed once.
        unsafe { unsafe_libopus::opus_encoder_destroy(self.0) }
    }
}

pub(crate) struct Encoder {
    raw: RawEncoder,
    bitrate: i32,
    failures: u32,
}

impl Encoder {
    /// `bitrate` in bits a second.
    pub fn new(bitrate: i32) -> Result<Self, AudioError> {
        Ok(Self {
            raw: RawEncoder::new(bitrate)?,
            bitrate,
            failures: 0,
        })
    }

    /// Encodes one frame into `out` and returns the packet's length, or `None`
    /// for a frame the codec would not take. Fails for good when it has fallen
    /// over too often.
    pub fn encode(
        &mut self,
        pcm: &[f32; FRAME_SAMPLES],
        out: &mut [u8; MAX_PACKET],
    ) -> Result<Option<usize>, AudioError> {
        let pcm = pcm.map(sane);
        let raw = &self.raw;
        // A panic in there is a bug in a translation nobody here wrote, and
        // must not cost the session its picture.
        let written = catch_unwind(AssertUnwindSafe(|| {
            // SAFETY: `pcm` holds FRAME samples for each of the two channels
            // the encoder was made for, and `out` is as long as it is said to
            // be.
            unsafe {
                unsafe_libopus::opus_encode_float(
                    raw.0,
                    pcm.as_ptr(),
                    FRAME as i32,
                    out.as_mut_ptr(),
                    MAX_PACKET as i32,
                )
            }
        }));
        match written {
            Ok(length) if length > 0 => Ok(Some(length as usize)),
            Ok(code) => {
                tracing::debug!(code, "a frame of sound did not encode");
                self.start_again()
            }
            Err(_) => self.start_again(),
        }
    }

    fn start_again(&mut self) -> Result<Option<usize>, AudioError> {
        self.failures += 1;
        if self.failures >= TRIES {
            return Err(AudioError::Codec);
        }
        self.raw = RawEncoder::new(self.bitrate)?;
        Ok(None)
    }
}

struct RawDecoder(*mut OpusDecoder);

// SAFETY: as for the encoder.
unsafe impl Send for RawDecoder {}

impl RawDecoder {
    fn new() -> Result<Self, AudioError> {
        let mut error = 0;
        // SAFETY: the arguments are plain numbers and `error` outlives the call.
        let decoder = unsafe {
            unsafe_libopus::opus_decoder_create(SAMPLE_RATE as i32, CHANNELS as i32, &mut error)
        };
        if decoder.is_null() || error != unsafe_libopus::OPUS_OK {
            return Err(AudioError::Codec);
        }
        Ok(Self(decoder))
    }
}

impl Drop for RawDecoder {
    fn drop(&mut self) {
        // SAFETY: made by `opus_decoder_create` and destroyed once.
        unsafe { unsafe_libopus::opus_decoder_destroy(self.0) }
    }
}

pub(crate) struct Decoder {
    raw: RawDecoder,
    panics: u32,
}

impl Decoder {
    pub fn new() -> Result<Self, AudioError> {
        Ok(Self {
            raw: RawDecoder::new()?,
            panics: 0,
        })
    }

    /// Decodes a packet, or with `None` makes up the frame a lost one would
    /// have held out of what came before it. A packet that does not decode is
    /// treated as lost.
    pub fn decode(
        &mut self,
        packet: Option<&[u8]>,
        out: &mut [f32; FRAME_SAMPLES],
    ) -> Result<(), AudioError> {
        let packet = packet.filter(|packet| is_one_frame(packet));
        let mut decoded = self.run(packet, out)?;
        if !decoded && packet.is_some() {
            decoded = self.run(None, out)?;
        }
        if !decoded {
            out.fill(0.0);
        }
        for sample in out.iter_mut() {
            *sample = sane(*sample);
        }
        Ok(())
    }

    fn run(
        &mut self,
        packet: Option<&[u8]>,
        out: &mut [f32; FRAME_SAMPLES],
    ) -> Result<bool, AudioError> {
        let (data, length) = packet.map_or((std::ptr::null(), 0), |packet| {
            (packet.as_ptr(), packet.len() as i32)
        });
        let raw = &self.raw;
        let samples = catch_unwind(AssertUnwindSafe(|| {
            // SAFETY: `data` is null, which asks for concealment, or as long as
            // `length` says; `out` holds FRAME samples for both channels, and
            // the decoder writes no more than the frame size it is given.
            unsafe {
                unsafe_libopus::opus_decode_float(
                    raw.0,
                    data,
                    length,
                    out.as_mut_ptr(),
                    FRAME as i32,
                    0,
                )
            }
        }));
        match samples {
            Ok(samples) => Ok(samples == FRAME as i32),
            Err(_) => {
                self.panics += 1;
                if self.panics >= TRIES {
                    return Err(AudioError::Codec);
                }
                self.raw = RawDecoder::new()?;
                Ok(false)
            }
        }
    }
}

/// Whether a packet is what a host may send: exactly one frame's worth, no
/// longer than Opus allows. Asked before the decoder sees it, because the
/// packet is the peer's word.
pub(crate) fn is_one_frame(packet: &[u8]) -> bool {
    if packet.is_empty() || packet.len() > MAX_PACKET {
        return false;
    }
    // SAFETY: the packet is not empty and as long as it is said to be.
    let samples = unsafe {
        unsafe_libopus::opus_packet_get_nb_samples(
            packet.as_ptr(),
            packet.len() as i32,
            SAMPLE_RATE as i32,
        )
    };
    samples == FRAME as i32
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{level, tone, Noise};

    fn frames(pcm: &[f32]) -> impl Iterator<Item = &[f32; FRAME_SAMPLES]> {
        pcm.as_chunks().0.iter()
    }

    fn encoded(pcm: &[f32]) -> Vec<Vec<u8>> {
        let mut encoder = Encoder::new(96_000).unwrap();
        let mut out = [0; MAX_PACKET];
        frames(pcm)
            .map(|frame| {
                let length = encoder.encode(frame, &mut out).unwrap().unwrap();
                out[..length].to_vec()
            })
            .collect()
    }

    fn decoded(packets: &[Option<Vec<u8>>]) -> Vec<f32> {
        let mut decoder = Decoder::new().unwrap();
        let mut out = [0.0; FRAME_SAMPLES];
        packets
            .iter()
            .flat_map(|packet| {
                decoder.decode(packet.as_deref(), &mut out).unwrap();
                out
            })
            .collect()
    }

    #[test]
    fn a_tone_comes_back_at_its_own_pitch_and_loudness_on_its_own_side() {
        // Left and right differ, so a swap or a mix-down would show.
        let pcm = tone(SAMPLE_RATE, 1.0, 440.0, 1320.0, 0.3);
        let packets: Vec<_> = encoded(&pcm).into_iter().map(Some).collect();
        assert!(packets.iter().flatten().all(|p| is_one_frame(p)));
        let back = decoded(&packets);
        let steady = &back[back.len() / 4..];
        let [left, right] = [0, 1].map(|side| level(steady, SAMPLE_RATE, side, 440.0));
        assert!((left - 0.3).abs() < 0.03, "left holds {left} of 440 Hz");
        assert!(right < 0.02, "right holds {right} of 440 Hz");
        let right = level(steady, SAMPLE_RATE, 1, 1320.0);
        assert!((right - 0.3).abs() < 0.03, "right holds {right} of 1320 Hz");
    }

    #[test]
    fn a_second_of_sound_fits_the_bitrate_asked_for() {
        let bytes: usize = encoded(&tone(SAMPLE_RATE, 1.0, 440.0, 660.0, 0.3))
            .iter()
            .map(Vec::len)
            .sum();
        assert!(bytes < 96_000 / 8 * 3 / 2, "{bytes} bytes for one second");
    }

    #[test]
    fn a_lost_packet_is_covered_for_rather_than_left_as_a_hole() {
        let pcm = tone(SAMPLE_RATE, 1.0, 440.0, 440.0, 0.3);
        let mut packets: Vec<_> = encoded(&pcm).into_iter().map(Some).collect();
        packets[25] = None;
        let back = decoded(&packets);
        let hole = &back[25 * FRAME_SAMPLES..26 * FRAME_SAMPLES];
        let loudest = hole.iter().fold(0.0_f32, |a, b| a.max(b.abs()));
        assert!(loudest > 0.1, "only {loudest} where the packet was lost");
        let after = &back[30 * FRAME_SAMPLES..];
        assert!((level(after, SAMPLE_RATE, 0, 440.0) - 0.3).abs() < 0.03);
    }

    #[test]
    fn packets_that_are_not_one_frame_are_refused_before_the_decoder() {
        assert!(!is_one_frame(&[]));
        assert!(!is_one_frame(&[0; MAX_PACKET + 1]));
        // A frame of 60 ms, and two of 20 ms in one packet.
        assert!(!is_one_frame(&[0x18, 0, 0, 0]));
        assert!(!is_one_frame(&[0xFD, 0, 0, 0, 0]));
        assert!(is_one_frame(&[0xFC, 0xFF, 0xFE]), "stereo silence, 20 ms");
    }

    #[test]
    fn no_packet_a_peer_can_make_up_does_more_than_sound_bad() {
        let mut noise = Noise::new(7);
        let mut decoder = Decoder::new().unwrap();
        let mut out = [0.0; FRAME_SAMPLES];
        let honest = encoded(&tone(SAMPLE_RATE, 0.4, 440.0, 440.0, 0.3));
        for round in 0..2_000 {
            // Pure noise, noise that passes for one frame, and honest packets
            // damaged or cut short on the way.
            let mut packet = match round % 3 {
                0 => vec![0; 1 + noise.below(200)],
                1 => {
                    let mut packet = vec![0; 1 + noise.below(MAX_PACKET)];
                    noise.fill(&mut packet);
                    packet[0] = (packet[0] & !0b11) | 0b1001_1000;
                    packet
                }
                _ => {
                    let mut packet = honest[round % honest.len()].clone();
                    let at = noise.below(packet.len());
                    packet[at] ^= noise.next() as u8;
                    packet.truncate(1 + noise.below(packet.len()));
                    packet
                }
            };
            if round % 3 == 0 {
                noise.fill(&mut packet);
            }
            decoder
                .decode(Some(&packet), &mut out)
                .expect("the decoder never falls over");
            assert!(out.iter().all(|s| s.is_finite() && s.abs() <= 1.0));
        }
    }

    #[test]
    fn samples_no_device_should_deliver_are_encoded_as_something_audible() {
        let mut encoder = Encoder::new(48_000).unwrap();
        let mut out = [0; MAX_PACKET];
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 1e30] {
            let length = encoder.encode(&[bad; FRAME_SAMPLES], &mut out).unwrap();
            assert!(length.is_some());
        }
    }
}
