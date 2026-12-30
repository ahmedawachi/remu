//! A PulseAudio playback stream, which PipeWire takes as well.

use std::sync::Arc;

use futures_executor::block_on;
use pulseaudio::protocol::stream::{BufferAttr, StreamFlags};
use pulseaudio::protocol::{ChannelMap, PlaybackStreamParams, SampleFormat, SampleSpec};
use pulseaudio::{AsPlaybackSource, PlaybackStream};

use super::{Feed, SoundOutput};
use crate::pulse::{because, Server, FRAME_BYTES};
use crate::{AudioError, CHANNELS, SAMPLE_RATE};

struct Playback {
    server: Server,
    _stream: PlaybackStream,
}

pub(super) fn open(feed: &Arc<Feed>) -> Result<Box<dyn SoundOutput>, AudioError> {
    let server = Server::connect()?;
    if server.sink.is_none() {
        return Err(AudioError::NoDevice);
    }
    let mut filler = feed.filler();
    let mut samples = Vec::new();
    // Returning less than was asked for ends the stream, so it is always
    // filled, with silence if there is nothing else.
    let wanted = move |bytes: &mut [u8]| {
        samples.resize(bytes.len() / size_of::<f32>(), 0.0);
        filler.fill(&mut samples, CHANNELS);
        for (bytes, sample) in bytes.chunks_mut(size_of::<f32>()).zip(&samples) {
            bytes.copy_from_slice(&sample.to_le_bytes()[..bytes.len()]);
        }
        bytes.len()
    };
    let params = PlaybackStreamParams {
        sample_spec: SampleSpec {
            format: SampleFormat::Float32Le,
            channels: CHANNELS as u8,
            sample_rate: SAMPLE_RATE,
        },
        channel_map: ChannelMap::stereo(),
        buffer_attr: BufferAttr {
            // 20 ms held by the server, asked for 10 ms at a time. Left to
            // itself it takes two seconds.
            target_length: SAMPLE_RATE / 50 * FRAME_BYTES,
            minimum_request_length: SAMPLE_RATE / 100 * FRAME_BYTES,
            ..Default::default()
        },
        flags: StreamFlags {
            adjust_latency: true,
            ..Default::default()
        },
        ..Default::default()
    };
    let stream = block_on(
        server
            .client
            .create_playback_stream(params, wanted.as_playback_source()),
    )
    .map_err(|e| because(&e))?;
    Ok(Box::new(Playback {
        server,
        _stream: stream,
    }))
}

impl SoundOutput for Playback {
    fn sample_rate(&self) -> u32 {
        SAMPLE_RATE
    }

    fn check(&mut self) -> Result<(), AudioError> {
        self.server.check()
    }
}
