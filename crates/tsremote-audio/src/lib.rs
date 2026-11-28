//! System sound: capturing what a computer plays (WASAPI loopback) and
//! playing sound on the default output device.
//!
//! Both directions use one fixed format - 48 kHz, stereo, 16-bit samples,
//! interleaved - and let Windows convert from and to whatever the device
//! runs at. That is also the format of the AAC codec in `tsremote-codec`.
//!
//! A capture or a player must be used on the thread that created it.

#[cfg(not(windows))]
compile_error!("TS Remote targets Windows 10/11 only");

mod speaker;
pub use speaker::{SpeakerMuteLease, speakers_muted};

use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_LOOPBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, DEVICE_STATE_ACTIVE,
    IAudioCaptureClient, IAudioClient, IAudioRenderClient, IMMDevice, IMMDeviceEnumerator,
    MMDeviceEnumerator, WAVE_FORMAT_PCM, WAVEFORMATEX, eCapture, eConsole, eRender,
};
use windows::Win32::System::Com::StructuredStorage::{PropVariantClear, PropVariantToString};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, STGM_READ,
};
use windows::core::{GUID, PCWSTR};

/// Samples per second and channel.
pub const SAMPLE_RATE: u32 = 48_000;
/// Interleaved channels: left, right.
pub const CHANNELS: usize = 2;

/// Length of the device buffers, in 100 ns units (200 ms).
const BUFFER_HNS: i64 = 2_000_000;

/// Why sound cannot be captured or played.
#[derive(Debug, thiserror::Error)]
pub enum AudioError {
    /// There is no usable output device (none attached, or the audio
    /// service is not running).
    #[error("no sound device is available: {0}")]
    Unavailable(String),
    /// A call into the Windows audio system failed.
    #[error("{context}: {source}")]
    Windows {
        context: &'static str,
        #[source]
        source: windows::core::Error,
    },
}

pub type Result<T> = std::result::Result<T, AudioError>;

fn win(context: &'static str) -> impl FnOnce(windows::core::Error) -> AudioError {
    move |source| AudioError::Windows { context, source }
}

/// 48 kHz, stereo, 16-bit PCM.
fn format() -> WAVEFORMATEX {
    let block = (CHANNELS * 2) as u16;
    WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM as u16,
        nChannels: CHANNELS as u16,
        nSamplesPerSec: SAMPLE_RATE,
        nAvgBytesPerSec: SAMPLE_RATE * u32::from(block),
        nBlockAlign: block,
        wBitsPerSample: 16,
        cbSize: 0,
    }
}

/// An audio client on the default output device, initialised for the fixed
/// format with the given extra stream flags.
fn open_default_output(extra_flags: u32) -> Result<IAudioClient> {
    // Keep the default pre-volume loopback tap. Do not enable
    // AUDCLNT_STREAMOPTIONS_POST_VOLUME_LOOPBACK: endpoint mute is used to
    // silence the host speakers while this stream continues to the viewer.
    open_client(None, false, extra_flags)
}

fn enumerator() -> Result<IMMDeviceEnumerator> {
    // SAFETY: COM initialisation is per thread; an existing apartment is kept.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
            .map_err(|e| AudioError::Unavailable(e.to_string()))
    }
}

fn open_client(
    output_id: Option<&str>,
    microphone: bool,
    extra_flags: u32,
) -> Result<IAudioClient> {
    // SAFETY: plain COM calls; `format` lives for the call that reads it.
    unsafe {
        // A thread that already uses another apartment keeps it.
        let enumerator = enumerator()?;
        let device = if let Some(id) = output_id {
            let wide: Vec<_> = id.encode_utf16().chain([0]).collect();
            enumerator.GetDevice(PCWSTR(wide.as_ptr()))
        } else {
            enumerator
                .GetDefaultAudioEndpoint(if microphone { eCapture } else { eRender }, eConsole)
        }
        .map_err(|e| AudioError::Unavailable(e.to_string()))?;
        let client: IAudioClient = device
            .Activate(CLSCTX_ALL, None)
            .map_err(|e| AudioError::Unavailable(e.to_string()))?;
        let format = format();
        client
            .Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                extra_flags
                    | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                    | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                BUFFER_HNS,
                0,
                &format,
                None,
            )
            .map_err(win("IAudioClient::Initialize"))?;
        Ok(client)
    }
}

/// A render endpoint already installed in Windows. A virtual audio cable's
/// render endpoint can feed its paired recording endpoint; this library does
/// not install a driver or turn a physical speaker into a recording device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputDevice {
    pub id: String,
    pub name: String,
}

/// Active output endpoints, including any existing virtual audio cables.
pub fn output_devices() -> Result<Vec<OutputDevice>> {
    // SAFETY: COM objects remain on this thread; Windows-owned strings and
    // variants are freed with the matching COM functions.
    unsafe {
        let devices = enumerator()?
            .EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)
            .map_err(win("EnumAudioEndpoints"))?;
        let count = devices
            .GetCount()
            .map_err(win("IMMDeviceCollection::GetCount"))?;
        let mut outputs = Vec::new();
        for index in 0..count.min(16) {
            let device: IMMDevice = devices
                .Item(index)
                .map_err(win("IMMDeviceCollection::Item"))?;
            let id = device.GetId().map_err(win("IMMDevice::GetId"))?;
            let text = id.to_string().unwrap_or_default();
            CoTaskMemFree(Some(id.0.cast()));
            if text.is_empty() || text.len() > 1024 {
                continue;
            }
            let key = PROPERTYKEY {
                fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0),
                pid: 14,
            };
            let name = device
                .OpenPropertyStore(STGM_READ)
                .ok()
                .and_then(|store| {
                    let mut value = store.GetValue(&key).ok()?;
                    let mut buffer = [0u16; 512];
                    let converted = PropVariantToString(&value, &mut buffer).is_ok();
                    let _ = PropVariantClear(&mut value);
                    converted.then(|| {
                        String::from_utf16_lossy(
                            &buffer[..buffer
                                .iter()
                                .position(|unit| *unit == 0)
                                .unwrap_or(buffer.len())],
                        )
                    })
                })
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| text.clone());
            outputs.push(OutputDevice { id: text, name });
        }
        Ok(outputs)
    }
}

/// Captures what the default output device plays.
pub struct LoopbackCapture {
    client: IAudioClient,
    capture: IAudioCaptureClient,
}

impl LoopbackCapture {
    pub fn new() -> Result<Self> {
        let client = open_default_output(AUDCLNT_STREAMFLAGS_LOOPBACK)?;
        // SAFETY: plain COM calls on an initialised client.
        let capture = unsafe {
            let capture: IAudioCaptureClient =
                client.GetService().map_err(win("IAudioCaptureClient"))?;
            client.Start().map_err(win("IAudioClient::Start"))?;
            capture
        };
        Ok(Self { client, capture })
    }

    /// Appends everything captured since the last call to `out`
    /// (interleaved stereo) and returns the number of samples per channel.
    ///
    /// While nothing is played Windows may deliver nothing at all, so this
    /// can return 0 for a long time.
    pub fn read(&mut self, out: &mut Vec<i16>) -> Result<usize> {
        let mut total = 0usize;
        loop {
            // SAFETY: plain COM call.
            let pending =
                unsafe { self.capture.GetNextPacketSize() }.map_err(win("GetNextPacketSize"))?;
            if pending == 0 {
                return Ok(total);
            }
            let mut data = std::ptr::null_mut();
            let mut frames = 0u32;
            let mut flags = 0u32;
            // SAFETY: the out pointers refer to live values. The buffer is
            // valid for `frames` frames of the fixed format until it is
            // released, which happens after the copy.
            unsafe {
                self.capture
                    .GetBuffer(&mut data, &mut frames, &mut flags, None, None)
                    .map_err(win("IAudioCaptureClient::GetBuffer"))?;
                let samples = frames as usize * CHANNELS;
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                    out.resize(out.len() + samples, 0);
                } else {
                    // The buffer is not guaranteed to be aligned for i16.
                    let bytes = std::slice::from_raw_parts(data, samples * 2);
                    out.extend(
                        bytes
                            .as_chunks::<2>()
                            .0
                            .iter()
                            .map(|pair| i16::from_le_bytes(*pair)),
                    );
                }
                self.capture
                    .ReleaseBuffer(frames)
                    .map_err(win("IAudioCaptureClient::ReleaseBuffer"))?;
            }
            total += frames as usize;
        }
    }
}

/// Captures the default Windows recording endpoint. Creation is explicit:
/// callers must only start this after the user enables microphone forwarding.
pub struct MicrophoneCapture(LoopbackCapture);

impl MicrophoneCapture {
    pub fn new() -> Result<Self> {
        let client = open_client(None, true, 0)?;
        // SAFETY: the client was initialised for capture on this thread.
        let capture = unsafe {
            let capture: IAudioCaptureClient =
                client.GetService().map_err(win("IAudioCaptureClient"))?;
            client
                .Start()
                .map_err(win("IAudioClient::Start microphone"))?;
            capture
        };
        Ok(Self(LoopbackCapture { client, capture }))
    }

    pub fn read(&mut self, out: &mut Vec<i16>) -> Result<usize> {
        self.0.read(out)
    }
}

impl Drop for LoopbackCapture {
    fn drop(&mut self) {
        // SAFETY: plain COM call.
        let _ = unsafe { self.client.Stop() };
    }
}

/// Plays sound on the default output device.
pub struct Player {
    client: IAudioClient,
    render: IAudioRenderClient,
    /// Capacity of the device buffer in samples per channel.
    capacity: u32,
}

impl Player {
    pub fn new() -> Result<Self> {
        let client = open_default_output(0)?;
        Self::from_client(client)
    }

    /// Opens an explicit, existing render endpoint. Used for microphone
    /// forwarding to a virtual cable selected by the controlling user.
    pub fn on_output(output_id: &str) -> Result<Self> {
        if !output_devices()?
            .iter()
            .any(|device| device.id == output_id)
        {
            return Err(AudioError::Unavailable(
                "the selected output endpoint is no longer available".into(),
            ));
        }
        Self::from_client(open_client(Some(output_id), false, 0)?)
    }

    fn from_client(client: IAudioClient) -> Result<Self> {
        // SAFETY: plain COM calls on an initialised client.
        let (render, capacity) = unsafe {
            let render: IAudioRenderClient =
                client.GetService().map_err(win("IAudioRenderClient"))?;
            let capacity = client.GetBufferSize().map_err(win("GetBufferSize"))?;
            client.Start().map_err(win("IAudioClient::Start"))?;
            (render, capacity)
        };
        Ok(Self {
            client,
            render,
            capacity,
        })
    }

    /// Samples per channel that wait to be played.
    pub fn queued(&self) -> usize {
        // SAFETY: plain COM call.
        unsafe { self.client.GetCurrentPadding() }.unwrap_or(0) as usize
    }

    /// Queues interleaved stereo samples and returns how many samples per
    /// channel were taken. What does not fit the device buffer is dropped:
    /// sound that arrives faster than it is played must not pile up.
    pub fn write(&mut self, pcm: &[i16]) -> Result<usize> {
        let wanted = (pcm.len() / CHANNELS) as u32;
        // SAFETY: plain COM calls. The buffer holds `frames` frames of the
        // fixed format and is released after the copy.
        unsafe {
            let queued = self
                .client
                .GetCurrentPadding()
                .map_err(win("GetCurrentPadding"))?;
            let frames = wanted.min(self.capacity.saturating_sub(queued));
            if frames == 0 {
                return Ok(0);
            }
            let buffer = self
                .render
                .GetBuffer(frames)
                .map_err(win("IAudioRenderClient::GetBuffer"))?;
            let samples = frames as usize * CHANNELS;
            let bytes = std::slice::from_raw_parts_mut(buffer, samples * 2);
            for (target, sample) in bytes.as_chunks_mut::<2>().0.iter_mut().zip(pcm) {
                *target = sample.to_le_bytes();
            }
            self.render
                .ReleaseBuffer(frames, 0)
                .map_err(win("IAudioRenderClient::ReleaseBuffer"))?;
            Ok(frames as usize)
        }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        // SAFETY: plain COM call.
        let _ = unsafe { self.client.Stop() };
    }
}

/// Whether every sample is zero.
pub fn is_silent(pcm: &[i16]) -> bool {
    pcm.iter().all(|sample| *sample == 0)
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    fn device_or_skip<T>(result: Result<T>) -> Option<T> {
        match result {
            Ok(value) => Some(value),
            Err(AudioError::Unavailable(reason)) => {
                assert!(
                    std::env::var_os("TSREMOTE_REQUIRE_AUDIO").is_none(),
                    "a sound device is required: {reason}"
                );
                eprintln!("skipped: {reason}");
                None
            }
            Err(e) => panic!("{e}"),
        }
    }

    /// Strength of `frequency` in a mono signal, as the amplitude of a sine.
    fn tone_amplitude(samples: &[f32], frequency: f32) -> f32 {
        let omega = 2.0 * std::f32::consts::PI * frequency / SAMPLE_RATE as f32;
        let (mut real, mut imaginary) = (0.0f32, 0.0f32);
        for (n, sample) in samples.iter().enumerate() {
            real += sample * (omega * n as f32).cos();
            imaginary += sample * (omega * n as f32).sin();
        }
        2.0 * (real * real + imaginary * imaginary).sqrt() / samples.len().max(1) as f32
    }

    #[test]
    fn silence_is_recognised() {
        assert!(is_silent(&[]));
        assert!(is_silent(&[0, 0, 0]));
        assert!(!is_silent(&[0, 1, 0]));
    }

    #[test]
    fn explicit_output_never_falls_back_to_the_default_speaker() {
        assert!(Player::on_output("tsremote-this-endpoint-does-not-exist").is_err());
        if let Ok(outputs) = output_devices() {
            assert!(
                outputs
                    .iter()
                    .all(|output| !output.id.is_empty() && !output.name.is_empty())
            );
            let ids: std::collections::HashSet<_> =
                outputs.iter().map(|output| &output.id).collect();
            assert_eq!(ids.len(), outputs.len());
        }
    }

    /// Plays a tone on the real output device and finds it in the loopback
    /// capture. The tone is 66 dB below full scale - far too quiet to hear
    /// at any normal volume - and lasts a second.
    #[test]
    fn what_is_played_is_captured() {
        let Some(mut capture) = device_or_skip(LoopbackCapture::new()) else {
            return;
        };
        let mut player = Player::new().unwrap();
        const AMPLITUDE: f32 = 16.0;
        const FREQUENCY: f32 = 3000.0;

        let mut captured = Vec::new();
        let mut position = 0usize;
        let started = Instant::now();
        while started.elapsed() < Duration::from_millis(1200) {
            // Keep about 50 ms queued.
            let queued = player.queued();
            if queued < 2400 {
                let pcm: Vec<i16> = (position..position + 2400)
                    .flat_map(|n| {
                        let phase =
                            2.0 * std::f32::consts::PI * FREQUENCY * n as f32 / SAMPLE_RATE as f32;
                        let value = (phase.sin() * AMPLITUDE) as i16;
                        [value, value]
                    })
                    .collect();
                position += player.write(&pcm).unwrap();
            }
            capture.read(&mut captured).unwrap();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            position > SAMPLE_RATE as usize / 2,
            "only {position} samples played"
        );
        assert!(
            captured.len() > SAMPLE_RATE as usize * CHANNELS / 2,
            "only {} samples captured",
            captured.len()
        );
        assert!(captured.len().is_multiple_of(CHANNELS));
        // The tone is in the captured sound. (Other programs may be playing
        // too, so nothing is said about what else is in there.)
        let left: Vec<f32> = captured
            .iter()
            .step_by(CHANNELS)
            .map(|s| f32::from(*s))
            .collect();
        let best = left
            .as_chunks::<4800>()
            .0
            .iter()
            .map(|window| tone_amplitude(window, FREQUENCY))
            .fold(0.0f32, f32::max);
        assert!(
            best > AMPLITUDE * 0.5,
            "the tone was not captured (strongest {best}, played at {AMPLITUDE})"
        );
    }

    #[test]
    fn a_full_player_drops_what_does_not_fit() {
        let Some(mut player) = device_or_skip(Player::new()) else {
            return;
        };
        // Silence, much more than the device buffer holds.
        let silence = vec![0i16; SAMPLE_RATE as usize * CHANNELS];
        let first = player.write(&silence).unwrap();
        assert!(first > 0 && first < SAMPLE_RATE as usize, "{first}");
        assert!(player.queued() > 0);
        let second = player.write(&silence).unwrap();
        assert!(second < first, "{second} after {first}");
    }
}
