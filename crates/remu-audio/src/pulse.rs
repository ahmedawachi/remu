//! What capturing and playing share on Linux: the connection to the sound
//! server and the sink it was made for.

use std::ffi::CString;

use futures_executor::block_on;
use pulseaudio::{Client, ClientError};

use crate::{AudioError, CHANNELS};

/// One sample of each channel.
pub(crate) const FRAME_BYTES: u32 = (CHANNELS * size_of::<f32>()) as u32;

pub(crate) struct Server {
    pub client: Client,
    /// The default sink when this was opened.
    pub sink: Option<CString>,
}

impl Server {
    pub fn connect() -> Result<Self, AudioError> {
        let client = Client::from_env(c"Remu").map_err(|e| because(&e))?;
        let sink = default_sink(&client)?;
        Ok(Self { client, sink })
    }

    /// Fails once the server is gone or another sink has become the default.
    pub fn check(&self) -> Result<(), AudioError> {
        if default_sink(&self.client)? == self.sink {
            Ok(())
        } else {
            Err(AudioError::Backend("another output was chosen".into()))
        }
    }
}

fn default_sink(client: &Client) -> Result<Option<CString>, AudioError> {
    block_on(client.server_info())
        .map(|info| info.default_sink_name)
        .map_err(|e| because(&e))
}

pub(crate) fn because(error: &ClientError) -> AudioError {
    match error {
        ClientError::ServerUnavailable | ClientError::Io(_) | ClientError::Disconnected => {
            AudioError::NoSoundServer
        }
        other => AudioError::Backend(other.to_string()),
    }
}
