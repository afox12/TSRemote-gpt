//! Reproducible moving-desktop codec measurement; no display settings change.
use std::time::{Duration, Instant};
use tsremote_codec::convert::bgra_to_nv12_limited;
use tsremote_codec::{EncoderConfig, H264Decoder, H264Encoder};
use windows::Win32::Foundation::FILETIME;
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

fn cpu_seconds() -> f64 {
    let (mut created, mut exited, mut kernel, mut user) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    // SAFETY: the pseudo-handle denotes this process, all outputs are live.
    unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        )
        .unwrap();
    }
    let ticks =
        |value: FILETIME| (u64::from(value.dwHighDateTime) << 32) | u64::from(value.dwLowDateTime);
    (ticks(kernel) + ticks(user)) as f64 / 10_000_000.0
}

fn main() {
    let args: Vec<_> = std::env::args().collect();
    let arg = |index: usize, default: u32| {
        args.get(index)
            .and_then(|value| value.parse::<u32>().ok())
            .unwrap_or(default)
    };
    let (width, height, max_width, fps, count) = (
        arg(1, 3838),
        arg(2, 1858),
        arg(3, 1920),
        arg(4, 60),
        arg(5, 180),
    );
    let bitrate = arg(6, 8_000_000);
    assert!(
        width >= 64 && height >= 64 && (1..=144).contains(&fps) && count != 0,
        "usage: pipeline_bench [width>=64 height>=64 max_width fps=1..144 frames>0 bitrate]"
    );
    let mut bgra = vec![0u8; (width * height * 4) as usize];
    for y in 0..height {
        for x in 0..width {
            let offset = ((y * width + x) * 4) as usize;
            bgra[offset..offset + 4].copy_from_slice(&[
                (x % 256) as u8,
                (y % 256) as u8,
                ((x + y) % 256) as u8,
                255,
            ]);
        }
    }
    let (mut nv12, mut rgba) = (Vec::new(), Vec::new());
    let (ow, oh) = bgra_to_nv12_limited(&bgra, width, height, max_width, &mut nv12);
    let mut encoder = H264Encoder::new(EncoderConfig {
        width: ow,
        height: oh,
        fps,
        bitrate,
    })
    .unwrap();
    let mut decoder = H264Decoder::new().unwrap();
    println!(
        "encoder={} hardware={} decoder={} hardware={}",
        encoder.implementation(),
        encoder.is_hardware(),
        decoder.implementation(),
        decoder.is_hardware()
    );
    let (mut convert, mut encode, mut decode, mut display) = (
        Duration::ZERO,
        Duration::ZERO,
        Duration::ZERO,
        Duration::ZERO,
    );
    let (mut outputs, mut bytes) = (0usize, 0usize);
    let mut frame_times = Vec::with_capacity(count as usize);
    let mut packet_bytes = Vec::with_capacity(count as usize);
    let mut decoder_lag_us = 0;
    let warmup = 6.min(count / 4);
    for step in 0..warmup {
        let column = (step * 13) % width;
        for y in 0..height {
            let offset = ((y * width + column) * 4) as usize;
            bgra[offset..offset + 3].copy_from_slice(&[255, 255, 255]);
        }
        bgra_to_nv12_limited(&bgra, width, height, max_width, &mut nv12);
        for frame in encoder
            .encode(
                &nv12,
                u64::from(step) * 1_000_000 / u64::from(fps),
                step == 0,
            )
            .unwrap()
        {
            let _ = decoder.decode(&frame.data, frame.timestamp_us).unwrap();
        }
    }
    let (mut convert_cpu, mut encode_cpu, mut decode_cpu, mut rgba_cpu) = (0.0, 0.0, 0.0, 0.0);
    let cpu = cpu_seconds();
    let wall = Instant::now();
    for step in 0..count {
        let frame_started = Instant::now();
        // A moving vertical stripe gives the encoder changing desktop content.
        let column = (step * 13) % width;
        for y in 0..height {
            let offset = ((y * width + column) * 4) as usize;
            bgra[offset..offset + 3].copy_from_slice(&[255, 255, 255]);
        }
        let cpu_at = cpu_seconds();
        let at = Instant::now();
        bgra_to_nv12_limited(&bgra, width, height, max_width, &mut nv12);
        convert += at.elapsed();
        convert_cpu += cpu_seconds() - cpu_at;
        let cpu_at = cpu_seconds();
        let at = Instant::now();
        let frames = encoder
            .encode(
                &nv12,
                // Keep sample times increasing across warmup. Restarting at
                // zero can flush/reorder real MFT output and distort results.
                u64::from(step + warmup) * 1_000_000 / u64::from(fps),
                step == 0,
            )
            .unwrap();
        encode += at.elapsed();
        encode_cpu += cpu_seconds() - cpu_at;
        for frame in frames {
            bytes += frame.data.len();
            packet_bytes.push(frame.data.len() as f64);
            let cpu_at = cpu_seconds();
            let at = Instant::now();
            let pictures = decoder.decode(&frame.data, frame.timestamp_us).unwrap();
            decode += at.elapsed();
            decode_cpu += cpu_seconds() - cpu_at;
            for picture in pictures {
                decoder_lag_us = decoder_lag_us.max(
                    (u64::from(step + warmup) * 1_000_000 / u64::from(fps))
                        .saturating_sub(picture.timestamp_us),
                );
                let cpu_at = cpu_seconds();
                let at = Instant::now();
                picture.to_rgba(ow, oh, &mut rgba);
                display += at.elapsed();
                rgba_cpu += cpu_seconds() - cpu_at;
                outputs += 1;
            }
        }
        frame_times.push(frame_started.elapsed().as_secs_f64() * 1000.0);
    }
    let elapsed = wall.elapsed().as_secs_f64();
    let cpu = cpu_seconds() - cpu;
    let logical = std::thread::available_parallelism().unwrap().get();
    println!(
        "source={width}x{height} stream={ow}x{oh} fps={fps} bitrate={bitrate} frames={count} warmup={warmup} decoded={outputs} bytes={bytes} logical_cpus={logical}"
    );
    println!(
        "wall_s={elapsed:.4} cpu_s={cpu:.4} throughput_fps={:.2} cpu_at_target_fps_percent={:.2}",
        f64::from(count) / elapsed,
        cpu / (f64::from(count) / f64::from(fps)) / logical as f64 * 100.0
    );
    println!(
        "per_frame_ms convert={:.3} encode={:.3} decode={:.3} rgba={:.3}",
        convert.as_secs_f64() * 1000.0 / f64::from(count),
        encode.as_secs_f64() * 1000.0 / f64::from(count),
        decode.as_secs_f64() * 1000.0 / f64::from(count),
        display.as_secs_f64() * 1000.0 / f64::from(count)
    );
    println!(
        "process_cpu_s={cpu:.4} stage_cpu_s convert={convert_cpu:.4} encode={encode_cpu:.4} decode={decode_cpu:.4} rgba={rgba_cpu:.4} other={:.4}",
        (cpu - convert_cpu - encode_cpu - decode_cpu - rgba_cpu).max(0.0)
    );
    let percentile = |values: &mut [f64], quantile: f64| {
        values.sort_by(f64::total_cmp);
        if values.is_empty() {
            0.0
        } else {
            values[((values.len() - 1) as f64 * quantile).round() as usize]
        }
    };
    let p50 = percentile(&mut frame_times, 0.50);
    let p95 = percentile(&mut frame_times, 0.95);
    let p99 = percentile(&mut frame_times, 0.99);
    let packet_p95 = percentile(&mut packet_bytes, 0.95);
    println!(
        "pipeline_frame_ms p50={p50:.3} p95={p95:.3} p99={p99:.3} decoder_max_buffered_ms={:.3} packet_p95_bytes={packet_p95:.0} payload_mbit_per_s_at_target={:.3}",
        decoder_lag_us as f64 / 1000.0,
        bytes as f64 * 8.0 / (f64::from(count) / f64::from(fps)) / 1_000_000.0
    );
}
