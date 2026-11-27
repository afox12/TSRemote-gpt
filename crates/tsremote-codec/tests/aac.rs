//! AAC round trip with the real Windows codecs.
//!
//! Like the H.264 tests these need the media features of Windows; set
//! `TSREMOTE_REQUIRE_CODEC=1` to turn a missing codec into a failure.

use tsremote_codec::CodecError;
use tsremote_codec::aac::{
    AacDecoder, AacEncoder, BITRATES, CHANNELS, FRAME_SAMPLES, SAMPLE_RATE, tone_amplitude,
};

fn codec_or_skip<T>(result: Result<T, CodecError>) -> Option<T> {
    match result {
        Ok(value) => Some(value),
        Err(CodecError::Unavailable(reason)) => {
            assert!(
                std::env::var_os("TSREMOTE_REQUIRE_CODEC").is_none(),
                "codec required but unavailable: {reason}"
            );
            eprintln!("skipped: {reason}");
            None
        }
        Err(e) => panic!("{e}"),
    }
}

/// A stereo tone: `left` Hz on the left channel, `right` Hz on the right.
fn tone(samples: usize, left: f32, right: f32, amplitude: f32) -> Vec<i16> {
    let value = |n: usize, frequency: f32| {
        let phase = 2.0 * std::f32::consts::PI * frequency * n as f32 / SAMPLE_RATE as f32;
        (phase.sin() * amplitude * 32767.0) as i16
    };
    (0..samples)
        .flat_map(|n| [value(n, left), value(n, right)])
        .collect()
}

fn channel(pcm: &[i16], index: usize) -> Vec<f32> {
    pcm.iter()
        .skip(index)
        .step_by(CHANNELS)
        .map(|sample| f32::from(*sample) / 32768.0)
        .collect()
}

#[test]
fn sound_survives_encoding_and_decoding() {
    let Some(mut encoder) = codec_or_skip(AacEncoder::new(128_000)) else {
        return;
    };
    let mut decoder = AacDecoder::new().unwrap();

    // Two seconds, fed in pieces of 10 ms as the capture delivers them.
    let seconds = 2;
    let pcm = tone(SAMPLE_RATE as usize * seconds, 440.0, 1000.0, 0.5);
    let mut frames = Vec::new();
    for piece in pcm.chunks(480 * CHANNELS) {
        frames.extend(encoder.encode(piece).unwrap());
    }
    let expected = SAMPLE_RATE as usize * seconds / FRAME_SAMPLES;
    assert!(
        frames.len() >= expected - 4 && frames.len() <= expected + 1,
        "{} frames for {seconds} s",
        frames.len()
    );
    let total: usize = frames.iter().map(Vec::len).sum();
    let bitrate = total * 8 / seconds;
    assert!(
        (60_000..=160_000).contains(&bitrate),
        "{bitrate} bit/s instead of about 128000"
    );
    // Every frame must fit a datagram.
    let largest = frames.iter().map(Vec::len).max().unwrap();
    assert!(largest <= 1024, "a frame of {largest} bytes");

    let mut decoded = Vec::new();
    for frame in &frames {
        decoded.extend(decoder.decode(frame).unwrap());
    }
    assert!(decoded.len().is_multiple_of(CHANNELS));
    assert!(
        decoded.len() >= pcm.len() * 9 / 10,
        "only {} of {} samples came back",
        decoded.len(),
        pcm.len()
    );
    // Skip the start-up of the codec, then each channel carries its tone
    // at the original level and not the other one.
    let (left, right) = (channel(&decoded, 0), channel(&decoded, 1));
    let (left, right) = (&left[8192..], &right[8192..]);
    let (l440, l1000) = (tone_amplitude(left, 440.0), tone_amplitude(left, 1000.0));
    let (r440, r1000) = (tone_amplitude(right, 440.0), tone_amplitude(right, 1000.0));
    assert!((l440 - 0.5).abs() < 0.05, "left 440 Hz: {l440}");
    assert!((r1000 - 0.5).abs() < 0.05, "right 1000 Hz: {r1000}");
    assert!(l1000 < 0.02 && r440 < 0.02, "crosstalk {l1000} {r440}");
}

#[test]
fn a_decoder_can_join_a_running_stream_and_survives_gaps() {
    let Some(mut encoder) = codec_or_skip(AacEncoder::new(96_000)) else {
        return;
    };
    let pcm = tone(SAMPLE_RATE as usize * 2, 600.0, 600.0, 0.4);
    let mut frames = Vec::new();
    for piece in pcm.chunks(480 * CHANNELS) {
        frames.extend(encoder.encode(piece).unwrap());
    }

    // Joins after half a second and loses every tenth frame afterwards, as
    // datagrams may be lost.
    let mut decoder = AacDecoder::new().unwrap();
    let mut decoded = Vec::new();
    for (index, frame) in frames.iter().enumerate().skip(24) {
        if index % 10 == 0 {
            continue;
        }
        decoded.extend(decoder.decode(frame).unwrap());
    }
    assert!(decoded.len() > pcm.len() / 2);
    let left = channel(&decoded, 0);
    let left = &left[8192..];
    // Every gap shifts the phase of the tone, so it is measured in short
    // stretches: most of them lie between two gaps and carry the tone at
    // its original level.
    let mut levels: Vec<f32> = left
        .as_chunks::<2048>()
        .0
        .iter()
        .map(|window| tone_amplitude(window, 600.0))
        .collect();
    levels.sort_by(f32::total_cmp);
    let median = levels[levels.len() / 2];
    assert!((median - 0.4).abs() < 0.08, "600 Hz at {median}");
    // Overall the sound keeps its loudness: no stretch of noise or silence
    // where a frame is missing.
    let rms = (left.iter().map(|s| s * s).sum::<f32>() / left.len() as f32).sqrt();
    let expected = 0.4 / std::f32::consts::SQRT_2;
    assert!(
        (rms - expected).abs() < 0.06,
        "level {rms}, expected {expected}"
    );
}

#[test]
fn parameters_are_checked() {
    assert!(matches!(
        AacEncoder::new(123_456),
        Err(CodecError::Invalid(_))
    ));
    let Some(mut encoder) = codec_or_skip(AacEncoder::new(BITRATES[3])) else {
        return;
    };
    assert!(encoder.encode(&[]).unwrap().is_empty());
    assert!(matches!(
        encoder.encode(&[1, 2, 3]),
        Err(CodecError::Invalid(_))
    ));
    // Silence is sound too.
    let mut frames = 0;
    for _ in 0..100 {
        frames += encoder.encode(&[0; 960]).unwrap().len();
    }
    assert!(frames > 30, "{frames} frames of silence");
}

#[test]
fn tone_amplitude_measures_a_sine() {
    let pcm = tone(SAMPLE_RATE as usize, 440.0, 0.0, 0.25);
    let left = channel(&pcm, 0);
    assert!((tone_amplitude(&left, 440.0) - 0.25).abs() < 0.01);
    assert!(tone_amplitude(&left, 2000.0) < 0.01);
    assert_eq!(tone_amplitude(&[], 440.0), 0.0);
}
