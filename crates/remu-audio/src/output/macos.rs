//! The default-output audio unit.
//!
//! It goes wherever the user sends sound, moving along by itself when they put
//! on headphones, and converts to whatever rate the device runs at without
//! changing that for the rest of the system. It has no input side at all.

use std::sync::Arc;

use coreaudio::audio_unit::audio_format::LinearPcmFlags;
use coreaudio::audio_unit::macos_helpers::get_default_device_id;
use coreaudio::audio_unit::render_callback::{data::Interleaved, Args};
use coreaudio::audio_unit::{AudioUnit, Element, IOType, SampleFormat, Scope, StreamFormat};

use super::{Feed, SoundOutput};
use crate::{AudioError, CHANNELS, SAMPLE_RATE};

struct DefaultOutput {
    _unit: AudioUnit,
}

/// Whether the system has an output device at all. Zero is its word for none.
fn present() -> Result<(), AudioError> {
    match get_default_device_id(false) {
        Some(0) | None => Err(AudioError::NoDevice),
        Some(_) => Ok(()),
    }
}

pub(super) fn open(feed: &Arc<Feed>) -> Result<Box<dyn SoundOutput>, AudioError> {
    present()?;
    let mut filler = feed.filler();
    let unit = (|| {
        let mut unit = AudioUnit::new_uninitialized(IOType::DefaultOutput)?;
        unit.set_stream_format(
            StreamFormat {
                sample_rate: f64::from(SAMPLE_RATE),
                sample_format: SampleFormat::F32,
                flags: LinearPcmFlags::IS_FLOAT | LinearPcmFlags::IS_PACKED,
                channels: CHANNELS as u32,
            },
            Scope::Input,
            Element::Output,
        )?;
        unit.set_render_callback(move |args: Args<Interleaved<f32>>| {
            filler.fill(args.data.buffer, args.data.channels);
            Ok(())
        })?;
        unit.initialize()?;
        unit.start()?;
        Ok(unit)
    })()
    .map_err(|error: coreaudio::Error| AudioError::Backend(error.to_string()))?;
    Ok(Box::new(DefaultOutput { _unit: unit }))
}

impl SoundOutput for DefaultOutput {
    fn sample_rate(&self) -> u32 {
        SAMPLE_RATE
    }

    fn check(&mut self) -> Result<(), AudioError> {
        present()
    }
}
