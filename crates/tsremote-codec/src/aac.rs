//! AAC encoding and decoding with Media Foundation, for the sound of the
//! controlled device.
//!
//! The format is fixed for the whole product: 48 kHz, stereo, 16-bit
//! samples, AAC-LC, one raw AAC frame (1024 samples per channel, about
//! 21 ms) per packet. Both ends therefore need no negotiation and a decoder
//! can start with any frame.
//!
//! An encoder or decoder must be used on the thread that created it.

use windows::Win32::Media::MediaFoundation::{
    AACMFTEncoder, CMSAACDecMFT, IMFMediaType, IMFTransform, MF_E_NOTACCEPTING,
    MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, MF_MT_AAC_PAYLOAD_TYPE,
    MF_MT_AUDIO_AVG_BYTES_PER_SECOND, MF_MT_AUDIO_BITS_PER_SAMPLE, MF_MT_AUDIO_BLOCK_ALIGNMENT,
    MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE,
    MF_MT_USER_DATA, MFAudioFormat_AAC, MFAudioFormat_PCM, MFCreateMediaType, MFMediaType_Audio,
};
use windows::core::GUID;

use super::{
    CodecError, Output, Result, begin_streaming, create_transform, make_sample, mf, process_output,
    sample_bytes, startup,
};

/// Samples per second and channel.
pub const SAMPLE_RATE: u32 = 48_000;
/// Interleaved channels: left, right.
pub const CHANNELS: usize = 2;
/// Samples per channel in one AAC frame.
pub const FRAME_SAMPLES: usize = 1024;
/// Bit rates the Windows encoder offers, in bits per second.
pub const BITRATES: [u32; 4] = [96_000, 128_000, 160_000, 192_000];

/// AAC-LC, level 2 (stereo up to 48 kHz).
const PROFILE_LEVEL: u32 = 0x29;

/// What the decoder needs to know about the stream: the tail of a
/// `HEAACWAVEINFO` (raw payload, profile, no further structure) followed by
/// the two bytes of the AudioSpecificConfig for AAC-LC, 48 kHz, stereo
/// (object type 2, frequency index 3, channel configuration 2).
const DECODER_USER_DATA: [u8; 14] = [
    0x00, 0x00, // wPayloadType: raw AAC frames
    0x29, 0x00, // wAudioProfileLevelIndication
    0x00, 0x00, // wStructType: AudioSpecificConfig follows
    0x00, 0x00, // wReserved1
    0x00, 0x00, 0x00, 0x00, // dwReserved2
    0x11, 0x90, // AudioSpecificConfig
];

fn audio_type(subtype: &GUID) -> Result<IMFMediaType> {
    // SAFETY: plain COM calls; the GUID pointers refer to live constants.
    unsafe {
        let media_type = MFCreateMediaType().map_err(mf("MFCreateMediaType"))?;
        media_type
            .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)
            .map_err(mf("MF_MT_MAJOR_TYPE"))?;
        media_type
            .SetGUID(&MF_MT_SUBTYPE, subtype)
            .map_err(mf("MF_MT_SUBTYPE"))?;
        media_type
            .SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, SAMPLE_RATE)
            .map_err(mf("MF_MT_AUDIO_SAMPLES_PER_SECOND"))?;
        media_type
            .SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, CHANNELS as u32)
            .map_err(mf("MF_MT_AUDIO_NUM_CHANNELS"))?;
        media_type
            .SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)
            .map_err(mf("MF_MT_AUDIO_BITS_PER_SAMPLE"))?;
        Ok(media_type)
    }
}

fn pcm_type() -> Result<IMFMediaType> {
    let media_type = audio_type(&MFAudioFormat_PCM)?;
    let block = (CHANNELS * 2) as u32;
    // SAFETY: plain COM calls.
    unsafe {
        media_type
            .SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, block)
            .map_err(mf("MF_MT_AUDIO_BLOCK_ALIGNMENT"))?;
        media_type
            .SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, SAMPLE_RATE * block)
            .map_err(mf("MF_MT_AUDIO_AVG_BYTES_PER_SECOND"))?;
    }
    Ok(media_type)
}

fn aac_type(bitrate: Option<u32>) -> Result<IMFMediaType> {
    let media_type = audio_type(&MFAudioFormat_AAC)?;
    // SAFETY: plain COM calls; the blob is a live constant.
    unsafe {
        media_type
            .SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0)
            .map_err(mf("MF_MT_AAC_PAYLOAD_TYPE"))?;
        media_type
            .SetUINT32(&MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, PROFILE_LEVEL)
            .map_err(mf("MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION"))?;
        match bitrate {
            Some(bitrate) => media_type
                .SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, bitrate / 8)
                .map_err(mf("MF_MT_AUDIO_AVG_BYTES_PER_SECOND"))?,
            None => media_type
                .SetBlob(&MF_MT_USER_DATA, &DECODER_USER_DATA)
                .map_err(mf("MF_MT_USER_DATA"))?,
        }
    }
    Ok(media_type)
}

/// Interleaved 16-bit samples as the bytes Media Foundation expects.
fn to_bytes(pcm: &[i16]) -> Vec<u8> {
    pcm.iter().flat_map(|sample| sample.to_le_bytes()).collect()
}

fn to_samples(bytes: &[u8]) -> impl Iterator<Item = i16> + '_ {
    bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| i16::from_le_bytes(*pair))
}

/// AAC encoder (Microsoft AAC encoder).
pub struct AacEncoder {
    transform: IMFTransform,
    /// Samples per channel given to the encoder so far.
    position: u64,
}

impl AacEncoder {
    /// Creates an encoder for one of [`BITRATES`].
    pub fn new(bitrate: u32) -> Result<Self> {
        if !BITRATES.contains(&bitrate) {
            return Err(CodecError::Invalid(format!(
                "the AAC encoder does not offer {bitrate} bit/s"
            )));
        }
        startup()?;
        let transform = create_transform(&AACMFTEncoder, "AAC encoder")?;
        // SAFETY: plain COM calls on valid interfaces.
        unsafe {
            transform
                .SetInputType(0, &pcm_type()?, 0)
                .map_err(mf("AAC encoder input type"))?;
            transform
                .SetOutputType(0, &aac_type(Some(bitrate))?, 0)
                .map_err(mf("AAC encoder output type"))?;
        }
        begin_streaming(&transform);
        Ok(Self {
            transform,
            position: 0,
        })
    }

    /// Feeds interleaved stereo samples (any amount, an even number) and
    /// returns the AAC frames that became complete.
    pub fn encode(&mut self, pcm: &[i16]) -> Result<Vec<Vec<u8>>> {
        if pcm.is_empty() {
            return Ok(Vec::new());
        }
        if !pcm.len().is_multiple_of(CHANNELS) {
            return Err(CodecError::Invalid(
                "an odd number of stereo samples".to_owned(),
            ));
        }
        let per_channel = (pcm.len() / CHANNELS) as u64;
        let hns = |samples: u64| (samples * 10_000_000 / u64::from(SAMPLE_RATE)) as i64;
        let sample = make_sample(&to_bytes(pcm), hns(self.position), hns(per_channel))?;
        self.position += per_channel;
        // SAFETY: plain COM call with a valid sample.
        unsafe { self.transform.ProcessInput(0, &sample, 0) }
            .map_err(mf("AAC encoder ProcessInput"))?;
        let mut frames = Vec::new();
        loop {
            match process_output(&self.transform)? {
                Output::Sample(sample) => {
                    let data = sample_bytes(&sample)?;
                    if !data.is_empty() {
                        frames.push(data);
                    }
                }
                Output::NeedMoreInput => break,
                Output::StreamChange => {
                    return Err(CodecError::Unavailable(
                        "unexpected AAC encoder format change".into(),
                    ));
                }
            }
        }
        Ok(frames)
    }
}

/// AAC decoder (Microsoft AAC decoder) for the frames of [`AacEncoder`].
pub struct AacDecoder {
    transform: IMFTransform,
}

impl AacDecoder {
    pub fn new() -> Result<Self> {
        startup()?;
        let transform = create_transform(&CMSAACDecMFT, "AAC decoder")?;
        // SAFETY: plain COM calls on valid interfaces.
        unsafe {
            transform
                .SetInputType(0, &aac_type(None)?, 0)
                .map_err(mf("AAC decoder input type"))?;
        }
        let decoder = Self { transform };
        decoder.select_output_type()?;
        begin_streaming(&decoder.transform);
        Ok(decoder)
    }

    /// Chooses 16-bit PCM, 48 kHz, stereo among the formats the decoder
    /// offers (it also offers floating point).
    fn select_output_type(&self) -> Result<()> {
        // SAFETY: plain COM calls on valid interfaces.
        unsafe {
            for index in 0.. {
                let Ok(candidate) = self.transform.GetOutputAvailableType(0, index) else {
                    break;
                };
                let wanted = candidate.GetGUID(&MF_MT_SUBTYPE).ok() == Some(MFAudioFormat_PCM)
                    && candidate.GetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE).ok() == Some(16)
                    && candidate.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS).ok() == Some(CHANNELS as u32)
                    && candidate.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND).ok()
                        == Some(SAMPLE_RATE);
                if wanted {
                    return self
                        .transform
                        .SetOutputType(0, &candidate, 0)
                        .map_err(mf("AAC decoder output type"));
                }
            }
        }
        Err(CodecError::Unavailable(
            "the AAC decoder offers no 16-bit stereo output".to_owned(),
        ))
    }

    fn drain(&mut self, pcm: &mut Vec<i16>) -> Result<()> {
        loop {
            match process_output(&self.transform)? {
                Output::Sample(sample) => pcm.extend(to_samples(&sample_bytes(&sample)?)),
                Output::NeedMoreInput => return Ok(()),
                Output::StreamChange => self.select_output_type()?,
            }
        }
    }

    /// Decodes one AAC frame into interleaved stereo samples. The first
    /// frames of a stream may produce nothing.
    pub fn decode(&mut self, frame: &[u8]) -> Result<Vec<i16>> {
        let sample = make_sample(frame, 0, 0)?;
        let mut pcm = Vec::with_capacity(FRAME_SAMPLES * CHANNELS);
        // SAFETY: plain COM call with a valid sample.
        match unsafe { self.transform.ProcessInput(0, &sample, 0) } {
            Ok(()) => {}
            Err(e) if e.code() == MF_E_NOTACCEPTING => {
                self.drain(&mut pcm)?;
                // SAFETY: as above.
                unsafe { self.transform.ProcessInput(0, &sample, 0) }
                    .map_err(mf("AAC decoder ProcessInput"))?;
            }
            Err(e) => return Err(mf("AAC decoder ProcessInput")(e)),
        }
        self.drain(&mut pcm)?;
        Ok(pcm)
    }
}

/// Strength of one frequency in a mono signal (Goertzel), as the amplitude
/// of a sine of that frequency. For tests and level meters.
pub fn tone_amplitude(samples: &[f32], frequency: f32) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let omega = 2.0 * std::f32::consts::PI * frequency / SAMPLE_RATE as f32;
    let coefficient = 2.0 * omega.cos();
    let (mut previous, mut before) = (0.0f32, 0.0f32);
    for sample in samples {
        let current = sample + coefficient * previous - before;
        before = previous;
        previous = current;
    }
    let power = previous * previous + before * before - coefficient * previous * before;
    2.0 * power.max(0.0).sqrt() / samples.len() as f32
}
