//! Explicit local microphone capture for a confirmed remote audio route.
//! Nothing captures audio until `spawn` is called; dropping the handle stops it.

use std::sync::mpsc::{self, Receiver, SyncSender};
use std::time::Duration;

pub(crate) enum MicrophoneEvent {
    Frame(Vec<u8>),
    Error(String),
}

pub(crate) struct MicrophoneStream {
    stop: mpsc::Sender<()>,
    events: Receiver<MicrophoneEvent>,
    errors: Receiver<String>,
}

impl MicrophoneStream {
    pub(crate) fn spawn() -> std::io::Result<Self> {
        let (stop, stopping) = mpsc::channel();
        let (events, receiver) = mpsc::sync_channel(16);
        let (errors, failure) = mpsc::channel();
        std::thread::Builder::new()
            .name("tsremote-microphone-input".into())
            .spawn(move || {
                if let Err(error) = capture(&stopping, &events) {
                    let _ = errors.send(error);
                }
            })?;
        Ok(Self {
            stop,
            events: receiver,
            errors: failure,
        })
    }

    pub(crate) fn drain(&self) -> Vec<MicrophoneEvent> {
        let mut events: Vec<_> = self.events.try_iter().collect();
        events.extend(self.errors.try_iter().map(MicrophoneEvent::Error));
        events
    }
}

impl Drop for MicrophoneStream {
    fn drop(&mut self) {
        let _ = self.stop.send(());
    }
}

fn capture(stop: &Receiver<()>, events: &SyncSender<MicrophoneEvent>) -> Result<(), String> {
    let mut capture =
        tsremote_audio::MicrophoneCapture::new().map_err(|error| error.to_string())?;
    let mut encoder =
        tsremote_codec::aac::AacEncoder::new(128_000).map_err(|error| error.to_string())?;
    let mut pcm = Vec::new();
    loop {
        match stop.try_recv() {
            Ok(()) | Err(mpsc::TryRecvError::Disconnected) => return Ok(()),
            Err(mpsc::TryRecvError::Empty) => {}
        }
        pcm.clear();
        capture.read(&mut pcm).map_err(|error| error.to_string())?;
        if !pcm.is_empty() {
            for data in encoder.encode(&pcm).map_err(|error| error.to_string())? {
                if data.len() <= tsremote_protocol::limits::MAX_DATAGRAM_PAYLOAD {
                    match events.try_send(MicrophoneEvent::Frame(data)) {
                        Ok(()) | Err(mpsc::TrySendError::Full(_)) => {}
                        Err(mpsc::TrySendError::Disconnected(_)) => return Ok(()),
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}
