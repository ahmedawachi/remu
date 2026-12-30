//! The monitor of the default sink, through the PulseAudio protocol. PipeWire
//! answers it as well, which covers every mainstream desktop, under X11 and
//! Wayland alike.

use std::sync::Arc;

use futures_executor::block_on;
use pulseaudio::protocol::stream::{BufferAttr, StreamFlags};
use pulseaudio::protocol::{ChannelMap, RecordStreamParams, SampleFormat, SampleSpec};
use pulseaudio::RecordStream;

use super::SoundSource;
use crate::pulse::{because, Server, FRAME_BYTES};
use crate::ring::Ring;
use crate::{AudioError, CHANNELS, SAMPLE_RATE};

struct Monitor {
    server: Server,
    _stream: RecordStream,
}

pub(super) fn open(ring: &Arc<Ring>) -> Result<Box<dyn SoundSource>, AudioError> {
    let server = Server::connect()?;
    let sink = server.sink.clone().ok_or(AudioError::NoDevice)?;
    let source = block_on(server.client.sink_info_by_name(sink))
        .map_err(|e| because(&e))?
        .monitor_source_name
        .ok_or(AudioError::NoDevice)?;
    let ring = Arc::clone(ring);
    let mut samples = [0.0_f32; 256];
    let heard = move |bytes: &[u8]| {
        for chunk in bytes.chunks(samples.len() * size_of::<f32>()) {
            let mut count = 0;
            for (sample, bytes) in samples.iter_mut().zip(chunk.as_chunks().0) {
                *sample = f32::from_le_bytes(*bytes);
                count += 1;
            }
            if !ring.push(&samples[..count / CHANNELS * CHANNELS]) {
                return;
            }
        }
    };
    let params = RecordStreamParams {
        sample_spec: SampleSpec {
            format: SampleFormat::Float32Le,
            channels: CHANNELS as u8,
            sample_rate: SAMPLE_RATE,
        },
        channel_map: ChannelMap::stereo(),
        source_name: Some(source),
        buffer_attr: BufferAttr {
            // 10 ms at a time.
            fragment_size: SAMPLE_RATE / 100 * FRAME_BYTES,
            ..Default::default()
        },
        flags: StreamFlags {
            adjust_latency: true,
            ..Default::default()
        },
        ..Default::default()
    };
    let stream =
        block_on(server.client.create_record_stream(params, heard)).map_err(|e| because(&e))?;
    Ok(Box::new(Monitor {
        server,
        _stream: stream,
    }))
}

impl SoundSource for Monitor {
    fn sample_rate(&self) -> u32 {
        SAMPLE_RATE
    }

    fn check(&mut self) -> Result<(), AudioError> {
        self.server.check()
    }
}
