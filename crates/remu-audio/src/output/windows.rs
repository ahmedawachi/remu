//! WASAPI, shared with every other program, on the default output device.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, Stream, StreamConfig};

use super::{Feed, SoundOutput};
use crate::capture::windows::{because, fatal};
use crate::{AudioError, CHANNELS, SAMPLE_RATE};

struct DefaultOutput {
    _stream: Stream,
    failed: Arc<Mutex<Option<AudioError>>>,
}

pub(super) fn open(feed: &Arc<Feed>) -> Result<Box<dyn SoundOutput>, AudioError> {
    let device = cpal::default_host()
        .default_output_device()
        .ok_or(AudioError::NoDevice)?;
    let failed = Arc::new(Mutex::new(None));
    let (mut filler, noted) = (feed.filler(), Arc::clone(&failed));
    // Windows converts to the device's own rate and number of speakers.
    let config = StreamConfig {
        channels: CHANNELS as u16,
        sample_rate: SAMPLE_RATE,
        buffer_size: BufferSize::Default,
    };
    let stream = device
        .build_output_stream::<f32, _, _>(
            config,
            move |out, _| filler.fill(out, CHANNELS),
            // Another default device counts: the stream stays on the old one.
            move |error| {
                if fatal(error.kind()) {
                    *noted.lock().unwrap_or_else(PoisonError::into_inner) = Some(because(&error));
                }
            },
            Some(Duration::from_secs(5)),
        )
        .map_err(|e| because(&e))?;
    stream.play().map_err(|e| because(&e))?;
    Ok(Box::new(DefaultOutput {
        _stream: stream,
        failed,
    }))
}

impl SoundOutput for DefaultOutput {
    fn sample_rate(&self) -> u32 {
        SAMPLE_RATE
    }

    fn check(&mut self) -> Result<(), AudioError> {
        let failed = self.failed.lock().unwrap_or_else(PoisonError::into_inner);
        match failed.clone() {
            Some(why) => Err(why),
            None => Ok(()),
        }
    }
}
