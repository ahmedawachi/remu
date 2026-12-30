//! WASAPI's loopback: the output device's own mix, read back.
//!
//! A program that plays in exclusive mode bypasses that mix and is not heard.
//! Nothing at all is delivered while nothing plays.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{Device, DeviceId, ErrorKind, SampleFormat, Stream};

use super::{queue_mixed, SoundSource};
use crate::ring::Ring;
use crate::AudioError;

struct Loopback {
    _stream: Stream,
    device: DeviceId,
    rate: u32,
    failed: Arc<Mutex<Option<AudioError>>>,
}

pub(super) fn open(ring: &Arc<Ring>) -> Result<Box<dyn SoundSource>, AudioError> {
    let (id, device) = output_device()?;
    // The mix comes in the device's own format; only playing is converted.
    let format = device.default_output_config().map_err(|e| because(&e))?;
    if format.sample_format() != SampleFormat::F32 {
        return Err(AudioError::UnsupportedFormat);
    }
    let channels = usize::from(format.channels());
    let failed = Arc::new(Mutex::new(None));
    let (ring, noted) = (Arc::clone(ring), Arc::clone(&failed));
    let stream = device
        .build_input_stream::<f32, _, _>(
            format.config(),
            move |samples, _| queue_mixed(samples, channels, &ring),
            move |error| {
                if fatal(error.kind()) {
                    *noted.lock().unwrap_or_else(PoisonError::into_inner) = Some(because(&error));
                }
            },
            Some(Duration::from_secs(5)),
        )
        .map_err(|e| because(&e))?;
    stream.play().map_err(|e| because(&e))?;
    Ok(Box::new(Loopback {
        _stream: stream,
        device: id,
        rate: format.sample_rate(),
        failed,
    }))
}

/// The default output, as a device and not as "the default": reading back is
/// only documented for the former.
fn output_device() -> Result<(DeviceId, Device), AudioError> {
    let host = cpal::default_host();
    let default = host.default_output_device().ok_or(AudioError::NoDevice)?;
    let id = default.id().map_err(|e| because(&e))?;
    let device = host
        .devices()
        .map_err(|e| because(&e))?
        .find(|device| device.id().is_ok_and(|other| other == id))
        .ok_or(AudioError::NoDevice)?;
    Ok((id, device))
}

/// Whether the stream is over, and not only a few samples short.
pub(crate) fn fatal(kind: ErrorKind) -> bool {
    !matches!(
        kind,
        ErrorKind::Xrun | ErrorKind::RealtimeDenied | ErrorKind::DeviceChanged
    )
}

pub(crate) fn because(error: &cpal::Error) -> AudioError {
    match error.kind() {
        ErrorKind::DeviceNotAvailable => AudioError::NoDevice,
        ErrorKind::HostUnavailable => AudioError::NoSoundServer,
        ErrorKind::PermissionDenied => AudioError::PermissionDenied,
        ErrorKind::UnsupportedConfig => AudioError::UnsupportedFormat,
        _ => AudioError::Backend(error.to_string()),
    }
}

impl SoundSource for Loopback {
    fn sample_rate(&self) -> u32 {
        self.rate
    }

    fn check(&mut self) -> Result<(), AudioError> {
        let failed = self
            .failed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(why) = failed {
            return Err(why);
        }
        // Reading from a device the sound no longer goes to is silence, and
        // Windows does not call that an error.
        let now = cpal::default_host()
            .default_output_device()
            .ok_or(AudioError::NoDevice)?
            .id()
            .map_err(|e| because(&e))?;
        if now == self.device {
            Ok(())
        } else {
            Err(AudioError::Backend("another output was chosen".into()))
        }
    }
}
