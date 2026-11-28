//! Sharing the sound of this desktop: loopback capture and AAC encoding on a
//! thread of its own, like the screen.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, TryRecvError};
use std::time::Duration;

use tokio::sync::mpsc as async_mpsc;
use tokio::sync::mpsc::error::TrySendError;
use tsremote_audio::{CHANNELS, LoopbackCapture, SAMPLE_RATE, is_silent};
use tsremote_codec::aac::AacEncoder;
use tsremote_ipc::agent::AgentMessage;
use tsremote_protocol::limits::MAX_DATAGRAM_PAYLOAD;
use tsremote_protocol::message::{AudioOutput, MicrophoneCommand, MicrophoneState};

/// Bit rate of the sound, in bits per second.
const BITRATE: u32 = 128_000;
/// How often the capture buffer is emptied.
const POLL: Duration = Duration::from_millis(10);
/// Silence longer than this is not sent (samples per channel).
const SILENCE_LIMIT: usize = SAMPLE_RATE as usize / 2;

enum Ended {
    Stopped,
    Exiting,
}

/// Handle of the sound thread.
pub(crate) struct SoundShare {
    orders: mpsc::Sender<bool>,
}

impl SoundShare {
    /// Starts the (idle) sound thread. Encoded frames go to `frames`; a
    /// frame that finds the queue full is dropped. The thread ends when the
    /// handle is dropped.
    pub(crate) fn spawn(frames: async_mpsc::Sender<AgentMessage>) -> std::io::Result<Self> {
        let (orders, receiver) = mpsc::channel();
        std::thread::Builder::new()
            .name("tsremote-sound".into())
            .spawn(move || run(&receiver, &frames))?;
        Ok(Self { orders })
    }

    pub(crate) fn start(&self) {
        let _ = self.orders.send(true);
    }

    pub(crate) fn stop(&self) {
        let _ = self.orders.send(false);
    }
}

fn run(orders: &mpsc::Receiver<bool>, frames: &async_mpsc::Sender<AgentMessage>) {
    loop {
        match orders.recv() {
            Ok(true) => {}
            Ok(false) => continue,
            Err(_) => return,
        }
        tracing::info!("sound sharing started");
        match share(orders, frames) {
            Ok(Ended::Stopped) => tracing::info!("sound sharing stopped"),
            Ok(Ended::Exiting) => return,
            // No sound device, or the codec is missing: the screen is
            // shared without sound.
            Err(reason) => tracing::warn!(%reason, "the sound cannot be shared"),
        }
    }
}

fn share(
    orders: &mpsc::Receiver<bool>,
    frames: &async_mpsc::Sender<AgentMessage>,
) -> Result<Ended, String> {
    let mut capture = LoopbackCapture::new().map_err(|e| e.to_string())?;
    let mut encoder = AacEncoder::new(BITRATE).map_err(|e| e.to_string())?;
    let mut pcm = Vec::new();
    let mut silent_for = 0usize;
    let mut sent = 0u64;
    loop {
        loop {
            match orders.try_recv() {
                Ok(true) => {}
                Ok(false) => return Ok(Ended::Stopped),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return Ok(Ended::Exiting),
            }
        }
        std::thread::sleep(POLL);
        pcm.clear();
        if capture.read(&mut pcm).map_err(|e| e.to_string())? == 0 {
            continue;
        }
        // A quiet computer sends nothing. The first half second of silence
        // still goes out, so that a sound can fade away.
        if is_silent(&pcm) {
            silent_for += pcm.len() / CHANNELS;
            if silent_for > SILENCE_LIMIT {
                continue;
            }
        } else {
            silent_for = 0;
        }
        for data in encoder.encode(&pcm).map_err(|e| e.to_string())? {
            if data.len() > MAX_DATAGRAM_PAYLOAD {
                continue;
            }
            match frames.try_send(AgentMessage::Audio { data }) {
                Ok(()) => {
                    sent += 1;
                    if sent == 1 {
                        tracing::info!("first sound frame sent");
                    }
                }
                // The pipe is busy: late sound is worse than a gap.
                Err(TrySendError::Full(_)) => {}
                Err(TrySendError::Closed(_)) => return Ok(Ended::Exiting),
            }
        }
    }
}

/// The reverse audio path. Data is played only after an explicit endpoint
/// selection; the default speaker is never opened as an implicit fallback.
pub(crate) struct MicrophoneSink {
    commands: mpsc::Sender<(u64, MicrophoneCommand)>,
    frames: mpsc::SyncSender<(u64, u32, Vec<u8>)>,
    gate: Arc<MicrophoneGate>,
}

/// One atomic token covers both the selected route generation and its enabled
/// state. An endpoint opening slowly cannot revive a route stopped meanwhile.
#[derive(Default)]
struct MicrophoneGate(AtomicU64);

impl MicrophoneGate {
    fn request(&self, enabled: bool) -> u64 {
        let previous = self
            .0
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |token| {
                Some((token.wrapping_add(2) & !1) | u64::from(enabled))
            })
            .expect("the route token update always succeeds");
        (previous.wrapping_add(2) & !1) | u64::from(enabled)
    }

    fn token(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }

    fn active(&self, token: u64) -> bool {
        token & 1 != 0 && self.token() == token
    }

    fn fail(&self, token: u64) -> bool {
        self.0
            .compare_exchange(token, token & !1, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    }
}

impl MicrophoneSink {
    pub(crate) fn spawn(
        notices: tokio::sync::mpsc::UnboundedSender<AgentMessage>,
    ) -> std::io::Result<Self> {
        let (commands, config) = mpsc::channel();
        let (frames, packets) = mpsc::sync_channel::<(u64, u32, Vec<u8>)>(16);
        let gate = Arc::new(MicrophoneGate::default());
        let thread_gate = gate.clone();
        std::thread::Builder::new()
            .name("tsremote-microphone-output".into())
            .spawn(move || {
                let mut player: Option<tsremote_audio::Player> = None;
                let mut decoder: Option<tsremote_codec::aac::AacDecoder> = None;
                let mut active_output = None;
                let mut last_sequence = None;
                let mut route_token = None;
                loop {
                    loop {
                        match config.try_recv() {
                            Ok((token, command)) => {
                                if !matches!(command, MicrophoneCommand::ListOutputs)
                                    && thread_gate.token() != token
                                {
                                    continue;
                                }
                                let mut error = None;
                                let outputs = tsremote_audio::output_devices()
                                    .map(|devices| {
                                        devices
                                            .into_iter()
                                            .map(|device| AudioOutput {
                                                id: device.id,
                                                name: device.name,
                                            })
                                            .collect()
                                    })
                                    .unwrap_or_default();
                                match command {
                                    MicrophoneCommand::ListOutputs => {}
                                    MicrophoneCommand::Start { output_device } => {
                                        player = None;
                                        decoder = None;
                                        active_output = None;
                                        route_token = None;
                                        while packets.try_recv().is_ok() {}
                                        let opened =
                                            tsremote_audio::Player::on_output(&output_device)
                                                .map_err(|error| error.to_string())
                                                .and_then(|output| {
                                                    tsremote_codec::aac::AacDecoder::new()
                                                        .map(|decode| (output, decode))
                                                        .map_err(|error| error.to_string())
                                                });
                                        if !thread_gate.active(token) {
                                            continue;
                                        }
                                        match opened {
                                            Ok((output, decode)) => {
                                                player = Some(output);
                                                decoder = Some(decode);
                                                active_output = Some(output_device);
                                                last_sequence = None;
                                                route_token = Some(token);
                                            }
                                            Err(reason) => {
                                                if !thread_gate.fail(token) {
                                                    continue;
                                                }
                                                error = Some(
                                                    tsremote_protocol::message::truncate_reason(
                                                        reason,
                                                    ),
                                                )
                                            }
                                        }
                                    }
                                    MicrophoneCommand::Stop => {
                                        player = None;
                                        decoder = None;
                                        active_output = None;
                                        last_sequence = None;
                                        route_token = None;
                                        while packets.try_recv().is_ok() {}
                                    }
                                }
                                let _ = notices.send(AgentMessage::MicrophoneState {
                                    state: MicrophoneState {
                                        outputs,
                                        active_output: active_output.clone(),
                                        error,
                                    },
                                });
                            }
                            Err(TryRecvError::Empty) => break,
                            Err(TryRecvError::Disconnected) => return,
                        }
                    }
                    for _ in 0..8 {
                        let Ok((token, sequence, data)) = packets.try_recv() else {
                            break;
                        };
                        if route_token != Some(token) || !thread_gate.active(token) {
                            continue;
                        }
                        let (Some(player), Some(decoder)) = (&mut player, &mut decoder) else {
                            continue;
                        };
                        if last_sequence
                            .is_some_and(|last: u32| (sequence.wrapping_sub(last) as i32) <= 0)
                        {
                            continue;
                        }
                        last_sequence = Some(sequence);
                        match decoder
                            .decode(&data)
                            .map_err(|error| error.to_string())
                            .and_then(|pcm| {
                                if !thread_gate.active(token) {
                                    return Ok(());
                                }
                                if player.queued() > SAMPLE_RATE as usize / 5 {
                                    return Ok(());
                                }
                                player
                                    .write(&pcm)
                                    .map(|_| ())
                                    .map_err(|error| error.to_string())
                            }) {
                            Ok(()) => {}
                            Err(error) => {
                                if !thread_gate.fail(token) {
                                    continue;
                                }
                                let _ = notices.send(AgentMessage::MicrophoneState {
                                    state: MicrophoneState {
                                        error: Some(tsremote_protocol::message::truncate_reason(
                                            error,
                                        )),
                                        ..Default::default()
                                    },
                                });
                                // The selected device disappeared; do not fall back to speakers.
                                active_output = None;
                                break;
                            }
                        }
                    }
                    if route_token.is_some_and(|token| !thread_gate.active(token)) {
                        player = None;
                        decoder = None;
                        active_output = None;
                        route_token = None;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            })?;
        Ok(Self {
            commands,
            frames,
            gate,
        })
    }

    pub(crate) fn configure(&self, command: MicrophoneCommand) {
        // Arm before the worker opens the endpoint so a following StartAudio
        // cannot race the asynchronous route creation and feed loopback echo.
        let token = match &command {
            MicrophoneCommand::Start { .. } => self.gate.request(true),
            MicrophoneCommand::Stop => self.gate.request(false),
            MicrophoneCommand::ListOutputs => self.gate.token(),
        };
        let _ = self.commands.send((token, command));
    }
    pub(crate) fn stop(&self) {
        self.configure(MicrophoneCommand::Stop);
    }
    pub(crate) fn is_active(&self) -> bool {
        self.gate.active(self.gate.token())
    }
    pub(crate) fn frame(&self, sequence: u32, data: Vec<u8>) {
        let token = self.gate.token();
        if self.gate.active(token) && !data.is_empty() && data.len() <= MAX_DATAGRAM_PAYLOAD {
            let _ = self.frames.try_send((token, sequence, data));
        }
    }
}

#[cfg(test)]
mod microphone_tests {
    use super::*;

    #[test]
    fn stopping_or_replacing_a_route_invalidates_inflight_endpoint_opening() {
        let gate = MicrophoneGate::default();
        let opening = gate.request(true);
        assert!(gate.active(opening));
        let stopped = gate.request(false);
        assert!(!gate.active(opening));
        assert!(!gate.active(stopped));
        let replacement = gate.request(true);
        assert!(gate.active(replacement));
        assert!(!gate.active(opening));
        assert!(
            !gate.fail(opening),
            "an old failure cannot stop a newer route"
        );
        assert!(gate.active(replacement));
        assert!(gate.fail(replacement));
        assert!(!gate.active(replacement));
    }

    #[test]
    fn restarting_a_microphone_route_rejects_queued_frames_from_the_old_route() {
        let (commands, _config) = mpsc::channel();
        let (frames, packets) = mpsc::sync_channel(16);
        let sink = MicrophoneSink {
            commands,
            frames,
            gate: Arc::new(MicrophoneGate::default()),
        };
        let start = MicrophoneCommand::Start {
            output_device: "test-route".into(),
        };
        sink.configure(start.clone());
        for sequence in 0..8 {
            sink.frame(sequence, vec![1]);
        }
        sink.stop();
        assert!(
            !sink.is_active(),
            "stop closes the gate before the worker runs"
        );
        sink.frame(8, vec![2]);
        sink.configure(start);
        sink.frame(0, vec![3]);
        let queued: Vec<_> = packets.try_iter().collect();
        assert_eq!(
            queued.len(),
            9,
            "a stopped route must not enqueue late frames"
        );
        for (token, _, _) in &queued[..8] {
            assert!(!sink.gate.active(*token));
        }
        let (token, sequence, data) = &queued[8];
        assert!(sink.gate.active(*token));
        assert_eq!(*sequence, 0);
        assert_eq!(*data, [3]);
    }

    #[test]
    fn missing_microphone_route_is_reported_without_opening_the_default_speaker() {
        let (notices, mut received) = tokio::sync::mpsc::unbounded_channel();
        let sink = MicrophoneSink::spawn(notices).unwrap();
        sink.configure(MicrophoneCommand::Start {
            output_device: "tsremote-missing-virtual-cable".into(),
        });
        let started = std::time::Instant::now();
        loop {
            if let Ok(AgentMessage::MicrophoneState { state }) = received.try_recv() {
                assert!(state.active_output.is_none());
                assert!(state.error.is_some());
                assert!(!sink.is_active());
                break;
            }
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "the output worker did not report a missing endpoint"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}
