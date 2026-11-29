//! Round trips through the real Windows H.264 encoder and decoder.
//!
//! Set `TSREMOTE_REQUIRE_CODEC=1` to make a missing codec a failure instead
//! of a skip (Windows "N" editions ship without it).

use tsremote_codec::convert::{bgra_to_nv12, shrink_factor};
use tsremote_codec::{CodecError, EncoderConfig, H264Decoder, H264Encoder};

fn codecs(config: EncoderConfig) -> Option<(H264Encoder, H264Decoder)> {
    let made = H264Encoder::new(config).and_then(|e| H264Decoder::new().map(|d| (e, d)));
    match made {
        Ok(pair) => Some(pair),
        Err(CodecError::Unavailable(reason))
            if std::env::var_os("TSREMOTE_REQUIRE_CODEC").is_none() =>
        {
            println!("skipped: {reason}");
            None
        }
        Err(e) => panic!("the H.264 codec is required: {e}"),
    }
}

/// A picture with smooth gradients and a moving bright square.
fn synthetic(width: u32, height: u32, step: u32) -> Vec<u8> {
    let mut bgra = Vec::with_capacity((width * height * 4) as usize);
    let (sx, sy) = (20 + step * 6, 30 + step * 3);
    for y in 0..height {
        for x in 0..width {
            let inside = x >= sx && x < sx + 48 && y >= sy && y < sy + 48;
            if inside {
                bgra.extend_from_slice(&[40, 220, 250, 255]);
            } else {
                bgra.extend_from_slice(&[
                    (x * 255 / width) as u8,
                    (y * 255 / height) as u8,
                    90,
                    255,
                ]);
            }
        }
    }
    bgra
}

/// Peak signal-to-noise ratio of the RGB channels, in dB.
fn psnr(bgra: &[u8], rgba: &[u8]) -> f64 {
    let mut error = 0f64;
    for (a, b) in bgra.as_chunks::<4>().0.iter().zip(rgba.as_chunks::<4>().0) {
        for (x, y) in [(a[2], b[0]), (a[1], b[1]), (a[0], b[2])] {
            let d = f64::from(x) - f64::from(y);
            error += d * d;
        }
    }
    let mse = error / (bgra.len() as f64 * 0.75);
    if mse == 0.0 {
        99.0
    } else {
        10.0 * (255.0 * 255.0 / mse).log10()
    }
}

#[test]
fn viewer_frame_rates_are_accepted_by_the_real_encoder_and_decoder() {
    for fps in [30, 60, 90, 144] {
        let Some((mut encoder, mut decoder)) = codecs(EncoderConfig {
            width: 128,
            height: 96,
            fps,
            bitrate: 1_000_000,
        }) else {
            return;
        };
        let mut nv12 = Vec::new();
        let mut decoded = 0;
        for step in 0..6 {
            let source = synthetic(128, 96, step);
            bgra_to_nv12(&source, 128, 96, 1, &mut nv12);
            for frame in encoder
                .encode(
                    &nv12,
                    u64::from(step) * 1_000_000 / u64::from(fps),
                    step == 0,
                )
                .unwrap()
            {
                decoded += decoder
                    .decode(&frame.data, frame.timestamp_us)
                    .unwrap()
                    .len();
            }
        }
        assert!(decoded >= 4, "{fps} fps produced only {decoded} pictures");
    }
}

#[test]
fn raising_the_bitrate_preserves_more_detail_in_a_changing_desktop() {
    let (width, height, fps, count) = (640u32, 360u32, 30u32, 18u32);
    // Deterministic fine detail, translated between frames. Unlike a smooth
    // gradient, this catches a rejected bitrate/rate-control setting.
    let luma = |x: u32, y: u32, step: u32| {
        let value = (x + step * 7).wrapping_mul(0x45d9f3b) ^ y.wrapping_mul(0x119de1f3);
        16 + ((value ^ (value >> 13)) % 220) as u8
    };
    let mut measurements = Vec::new();
    for bitrate in [2_000_000, 800_000_000] {
        let Some((mut encoder, mut decoder)) = codecs(EncoderConfig {
            width,
            height,
            fps,
            bitrate,
        }) else {
            return;
        };
        let (mut error, mut samples, mut bytes, mut frames) = (0f64, 0usize, 0usize, 0usize);
        let mut nv12 = vec![128u8; (width * height * 3 / 2) as usize];
        for step in 0..count {
            for y in 0..height {
                for x in 0..width {
                    nv12[(y * width + x) as usize] = luma(x, y, step);
                }
            }
            for encoded in encoder
                .encode(
                    &nv12,
                    u64::from(step) * 1_000_000 / u64::from(fps),
                    step == 0,
                )
                .unwrap()
            {
                bytes += encoded.data.len();
                for decoded in decoder.decode(&encoded.data, encoded.timestamp_us).unwrap() {
                    let source_step =
                        ((decoded.timestamp_us * u64::from(fps) + 500_000) / 1_000_000) as u32;
                    assert!(source_step < count);
                    for y in 0..height {
                        for x in 0..width {
                            let delta =
                                f64::from(decoded.data[y as usize * decoded.stride + x as usize])
                                    - f64::from(luma(x, y, source_step));
                            error += delta * delta;
                            samples += 1;
                        }
                    }
                    frames += 1;
                }
            }
        }
        assert!(
            frames >= count as usize - 2,
            "{bitrate} bit/s decoded only {frames} frames"
        );
        let psnr = 10.0 * (255.0 * 255.0 / (error / samples as f64).max(0.0001)).log10();
        println!("bitrate={bitrate} decoded={frames} bytes={bytes} luma_psnr={psnr:.2}dB");
        measurements.push(psnr);
    }
    assert!(
        measurements[1] > measurements[0] + 3.0,
        "raising the upper bitrate lost detail: {measurements:?}"
    );
}

#[test]
fn the_existing_decoder_recovers_from_a_dependency_gap_at_the_next_idr() {
    let (width, height, fps) = (640u32, 360u32, 30u32);
    let Some((mut encoder, mut decoder)) = codecs(EncoderConfig {
        width,
        height,
        fps,
        bitrate: 8_000_000,
    }) else {
        return;
    };
    let mut nv12 = Vec::new();
    let (mut before, mut recovered) = (0, 0);
    for step in 0..24 {
        let source = synthetic(width, height, step);
        bgra_to_nv12(&source, width, height, 1, &mut nv12);
        for encoded in encoder
            .encode(
                &nv12,
                u64::from(step) * 1_000_000 / u64::from(fps),
                step == 0 || step == 16,
            )
            .unwrap()
        {
            let encoded_step =
                ((encoded.timestamp_us * u64::from(fps) + 500_000) / 1_000_000) as u32;
            if (8..16).contains(&encoded_step) {
                continue;
            }
            if encoded_step == 16 {
                assert!(encoded.keyframe, "gap recovery must begin with an IDR");
            }
            for picture in decoder.decode(&encoded.data, encoded.timestamp_us).unwrap() {
                let decoded_step =
                    ((picture.timestamp_us * u64::from(fps) + 500_000) / 1_000_000) as u32;
                if decoded_step < 8 {
                    before += 1;
                }
                if decoded_step >= 16 {
                    let mut rgba = Vec::new();
                    picture.to_rgba(width, height, &mut rgba);
                    let reference = synthetic(width, height, decoded_step);
                    assert!(
                        psnr(&reference, &rgba) > 30.0,
                        "old references corrupted recovery at frame {decoded_step}"
                    );
                    recovered += 1;
                }
            }
        }
    }
    assert!(before >= 6);
    assert!(
        recovered >= 6,
        "existing MF decoder failed to recover: {recovered} frames"
    );
}

#[test]
fn synthetic_pictures_survive_encoding_and_decoding() {
    let (width, height) = (640u32, 360u32);
    let config = EncoderConfig {
        width,
        height,
        fps: 30,
        bitrate: 2_000_000,
    };
    let Some((mut encoder, mut decoder)) = codecs(config) else {
        return;
    };

    let mut sources = Vec::new();
    let mut decoded = Vec::new();
    let (mut nv12, mut rgba) = (Vec::new(), Vec::new());
    let mut encoded_bytes = 0usize;
    let mut keyframes = Vec::new();
    for step in 0..30u32 {
        let source = synthetic(width, height, step);
        assert_eq!(
            bgra_to_nv12(&source, width, height, 1, &mut nv12),
            (width, height)
        );
        // Ask for a key frame in the middle, as a viewer reporting loss would.
        let frames = encoder
            .encode(&nv12, u64::from(step) * 33_333, step == 15)
            .unwrap();
        sources.push(source);
        for frame in frames {
            encoded_bytes += frame.data.len();
            if frame.keyframe {
                keyframes.push(decoded.len());
            }
            assert!(frame.data.starts_with(&[0, 0, 0, 1]) || frame.data.starts_with(&[0, 0, 1]));
            for picture in decoder.decode(&frame.data, frame.timestamp_us).unwrap() {
                assert!(picture.coded_width >= width && picture.coded_height >= height);
                picture.to_rgba(width, height, &mut rgba);
                decoded.push((picture.timestamp_us, rgba.clone()));
            }
        }
    }
    println!(
        "{} pictures in, {} out, {} bytes ({} kbit/s), key frames at {keyframes:?}",
        sources.len(),
        decoded.len(),
        encoded_bytes,
        encoded_bytes * 8 * 30 / sources.len() / 1000
    );
    // Low latency: at most a couple of pictures may still be inside the codecs.
    assert!(
        decoded.len() >= sources.len() - 2,
        "only {} pictures decoded",
        decoded.len()
    );
    assert_eq!(
        keyframes.first(),
        Some(&0),
        "the stream starts with a key frame"
    );
    assert!(
        keyframes.contains(&15),
        "the requested key frame was produced: {keyframes:?}"
    );
    // Far below raw size (640*360*4*30 = 27.6 MB).
    assert!(encoded_bytes < 2_000_000, "{encoded_bytes} bytes");

    let mut worst = f64::MAX;
    for (index, (timestamp, picture)) in decoded.iter().enumerate() {
        // Pictures come out in order and carry their timestamps.
        assert_eq!(
            *timestamp / 1000,
            index as u64 * 33_333 / 1000,
            "timestamp of picture {index}"
        );
        worst = worst.min(psnr(&sources[index], picture));
    }
    println!("worst PSNR {worst:.1} dB");
    assert!(worst > 30.0, "picture quality too low: {worst:.1} dB");
}

#[test]
fn the_real_desktop_survives_encoding_and_decoding() {
    let mut capturer = match tsremote_capture::Capturer::new(0) {
        Ok(capturer) => capturer,
        Err(e) if std::env::var_os("TSREMOTE_REQUIRE_DISPLAY").is_none() => {
            println!("skipped: {e}");
            return;
        }
        Err(e) => panic!("a capturable desktop is required: {e}"),
    };
    let frame = (0..20)
        .find_map(|_| capturer.capture(250).unwrap())
        .expect("a desktop frame");
    drop(capturer);

    // Shrink to at most 1920 pixels wide, as the product does by default.
    let factor = shrink_factor(frame.width, 1920);
    let mut nv12 = Vec::new();
    let (width, height) = bgra_to_nv12(&frame.data, frame.width, frame.height, factor, &mut nv12);
    let config = EncoderConfig {
        width,
        height,
        fps: 30,
        bitrate: 8_000_000,
    };
    let Some((mut encoder, mut decoder)) = codecs(config) else {
        return;
    };

    // Feed exactly the same captured pixels for two seconds. CBR can refine
    // the initial reference image for more than eight frames; a single early
    // P-frame's size therefore does not describe steady-state idle traffic.
    // Allow one second to settle, then require a full second of small frames.
    let mut last = None;
    let mut bytes = Vec::new();
    let mut decoded = 0;
    let count = config.fps * 2;
    for step in 0..u64::from(count) {
        for encoded in encoder.encode(&nv12, step * 33_333, false).unwrap() {
            bytes.push(encoded.data.len());
            for picture in decoder.decode(&encoded.data, encoded.timestamp_us).unwrap() {
                decoded += 1;
                last = Some(picture);
            }
        }
    }
    let picture = last.expect("the desktop picture was decoded");
    let mut rgba = Vec::new();
    picture.to_rgba(width, height, &mut rgba);

    // Compare against the shrunk source, reconstructed from the NV12 input.
    let mut reference = Vec::new();
    tsremote_codec::convert::nv12_to_rgba(
        &nv12,
        width as usize,
        (width * height) as usize,
        width,
        height,
        &mut reference,
    );
    let mut error = 0f64;
    for (a, b) in reference
        .as_chunks::<4>()
        .0
        .iter()
        .zip(rgba.as_chunks::<4>().0)
    {
        for c in 0..3 {
            let d = f64::from(a[c]) - f64::from(b[c]);
            error += d * d;
        }
    }
    let mse = error / (reference.len() as f64 * 0.75);
    let quality = if mse == 0.0 {
        99.0
    } else {
        10.0 * (255.0 * 255.0 / mse).log10()
    };
    println!(
        "desktop {}x{} -> {width}x{height} (factor {factor}); encoded sizes {bytes:?}; PSNR {quality:.1} dB",
        frame.width, frame.height
    );
    assert!(
        quality > 28.0,
        "decoded desktop differs too much: {quality:.1} dB"
    );
    assert!(
        bytes[0] < nv12.len() / 4,
        "the key frame is not compressed: {} bytes",
        bytes[0]
    );
    assert!(
        decoded >= count - 2,
        "only {decoded}/{count} frames decoded"
    );
    let settled = &bytes[bytes.len() - config.fps as usize..];
    assert!(
        settled.iter().all(|size| *size < bytes[0] / 4),
        "unchanged desktop did not stay compressed after settling: {bytes:?}"
    );
}

#[test]
fn invalid_parameters_are_rejected() {
    for config in [
        EncoderConfig {
            width: 641,
            height: 360,
            fps: 30,
            bitrate: 1_000_000,
        },
        EncoderConfig {
            width: 32,
            height: 32,
            fps: 30,
            bitrate: 1_000_000,
        },
        EncoderConfig {
            width: 640,
            height: 360,
            fps: 0,
            bitrate: 1_000_000,
        },
        EncoderConfig {
            width: 640,
            height: 360,
            fps: 30,
            bitrate: 10,
        },
    ] {
        assert!(
            matches!(H264Encoder::new(config), Err(CodecError::Invalid(_))),
            "{config:?}"
        );
    }
    let config = EncoderConfig {
        width: 640,
        height: 360,
        fps: 30,
        bitrate: 1_000_000,
    };
    let Some((mut encoder, mut decoder)) = codecs(config) else {
        return;
    };
    assert!(matches!(
        encoder.encode(&[0u8; 100], 0, false),
        Err(CodecError::Invalid(_))
    ));
    // Garbage instead of H.264 must not crash; it yields no picture or an error.
    match decoder.decode(&[0x55; 4096], 0) {
        Ok(pictures) => assert!(pictures.is_empty()),
        Err(e) => println!("garbage rejected: {e}"),
    }
}
