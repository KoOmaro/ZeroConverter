//! MP3 output through LAME (LGPL, built in; see THIRD_PARTY_NOTICES.md).
//! Built without the `mp3` feature, MP3 stays readable but not writable.
#![cfg_attr(not(feature = "mp3"), allow(unused_imports))]
use super::AudioFormatModule;
use crate::app_error::AppError;
use crate::conversion::types::ConversionResult;
use crate::conversion::types::FormatDescriptor;
use crate::handlers::audio::execute::{success_result, write_atomically};
use crate::handlers::audio::shape::{self, AudioOptions};
#[cfg(feature = "mp3")]
use mp3lame_encoder::{Builder, FlushGap, InterleavedPcm, MonoPcm};
use std::io::{BufWriter, Write};
use std::path::Path;

pub const MODULE: AudioFormatModule = AudioFormatModule {
    descriptor: FormatDescriptor {
        id: "mp3",
        canonical_extension: "mp3",
        aliases: &[],
        can_read: true,
        can_write: cfg!(feature = "mp3"),
    },
    encoder: ENCODER,
    options: &[&shape::MP3_BITRATE, &shape::SAMPLE_RATE, &shape::CHANNELS],
};

#[cfg(feature = "mp3")]
const ENCODER: Option<super::AudioEncoder> = Some(encode);
#[cfg(not(feature = "mp3"))]
const ENCODER: Option<super::AudioEncoder> = None;

#[cfg(feature = "mp3")]
pub fn encode(
    input: &Path,
    output: &Path,
    options: &AudioOptions,
) -> Result<ConversionResult, AppError> {
    let spec = shape::inspect_with(input, options)?;
    let (bitrate, _) = mp3_bitrate(options.bitrate_kbps.unwrap_or(320));
    let mut kbps = 0;
    if spec.channels > 2 {
        return Err(AppError::Execute(
            "MP3 encoder accepts at most two channels".into(),
        ));
    }
    write_atomically(output, options, |temporary| {
        let mut builder =
            Builder::new().ok_or_else(|| AppError::Execute("LAME Builder init failed".into()))?;
        builder
            .set_num_channels(spec.channels as u8)
            .map_err(|e| AppError::Execute(format!("LAME channels: {e:?}")))?;
        builder
            .set_sample_rate(spec.sample_rate)
            .map_err(|e| AppError::Execute(format!("LAME sample rate: {e:?}")))?;
        builder
            .set_brate(bitrate)
            .map_err(|e| AppError::Execute(format!("LAME bitrate: {e:?}")))?;
        builder
            .set_quality(mp3lame_encoder::Quality::Best)
            .map_err(|e| AppError::Execute(format!("LAME quality: {e:?}")))?;
        let mut encoder = builder
            .build()
            .map_err(|e| AppError::Execute(format!("LAME build: {e:?}")))?;
        let file = std::fs::File::create(temporary).map_err(|e| AppError::Io(e.to_string()))?;
        let mut output_file = BufWriter::new(file);
        shape::stream_with(input, options, |samples, found| {
            if found != spec {
                return Err(AppError::Execute(
                    "Source audio specification changed".into(),
                ));
            }
            let pcm_i16: Vec<i16> = samples.iter().map(|&s| (s * 32767.0) as i16).collect();
            // LAME's documented bound: 1.25 * input frames + 7200 bytes.
            // Input uses interleaved samples, making this conservative.
            let capacity = pcm_i16
                .len()
                .saturating_mul(5)
                .saturating_div(4)
                .saturating_add(7200);
            let mut encoded = Vec::<u8>::with_capacity(capacity);
            // Mono must go in as mono: read as interleaved stereo it plays at
            // double speed and trips an assertion on odd sample counts.
            let encoded_len = if spec.channels == 1 {
                encoder.encode(MonoPcm(&pcm_i16), encoded.spare_capacity_mut())
            } else {
                encoder.encode(InterleavedPcm(&pcm_i16), encoded.spare_capacity_mut())
            };
            let len = encoded_len.map_err(|e| AppError::Execute(format!("MP3 encoding: {e:?}")))?;
            // The encoder writes exactly len initialized bytes into spare capacity.
            unsafe { encoded.set_len(len) };
            output_file
                .write_all(&encoded)
                .map_err(|e| AppError::Io(e.to_string()))
        })?;
        let mut final_buffer = Vec::<u8>::with_capacity(7200);
        // The end of a standalone file: the last frame is padded and written.
        // (`FlushNoGap` is for a stream that continues in another file, and
        // left a short clip silent.)
        let len = encoder
            .flush::<FlushGap>(final_buffer.spare_capacity_mut())
            .map_err(|e| AppError::Execute(format!("MP3 flush: {e:?}")))?;
        // Safe per mp3lame_encoder's result contract, as in the previous path.
        unsafe { final_buffer.set_len(len) };
        output_file
            .write_all(&final_buffer)
            .map_err(|e| AppError::Io(e.to_string()))?;
        output_file
            .flush()
            .map_err(|e| AppError::Io(e.to_string()))?;
        // LAME can reduce a CBR request at low sample rates. It writes
        // frames directly (no ID3 prefix), so read the first frame's rate.
        use std::io::Read;
        let mut header = [0; 4];
        std::fs::File::open(temporary)
            .and_then(|mut f| f.read_exact(&mut header))
            .map_err(|e| AppError::Io(e.to_string()))?;
        let index = usize::from(header[2] >> 4);
        let rates = if header[1] & 0x18 == 0x18 {
            [
                0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 0,
            ]
        } else {
            [
                0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160, 0,
            ]
        };
        kbps = rates[index];
        if header[0] != 0xff || header[1] & 0xe6 != 0xe2 || kbps == 0 {
            return Err(AppError::Execute("Invalid MP3 frame header".into()));
        }
        Ok(())
    })?;
    Ok(success_result(
        output,
        &format!("Successfully encoded to MP3 ({kbps}kbps)"),
    ))
}

/// Nearest standard MP3 bitrate at or below the request (32 at least, 320
/// at most), and that rate in kbps. Every rate LAME offers
/// from 32 up is here, so a standard rate is written as asked. (LAME's
/// table has no 56; it becomes 48.)
#[cfg(feature = "mp3")]
fn mp3_bitrate(kbps: u32) -> (mp3lame_encoder::Bitrate, u32) {
    use mp3lame_encoder::Bitrate::*;
    match kbps {
        0..=39 => (Kbps32, 32),
        40..=47 => (Kbps40, 40),
        48..=63 => (Kbps48, 48),
        64..=79 => (Kbps64, 64),
        80..=95 => (Kbps80, 80),
        96..=111 => (Kbps96, 96),
        112..=127 => (Kbps112, 112),
        128..=159 => (Kbps128, 128),
        160..=191 => (Kbps160, 160),
        192..=223 => (Kbps192, 192),
        224..=255 => (Kbps224, 224),
        256..=319 => (Kbps256, 256),
        _ => (Kbps320, 320),
    }
}

#[cfg(all(test, feature = "mp3"))]
mod tests {
    use super::*;
    use crate::conversion::options::{Control, OptionValue};

    /// Every value the spec offers (default, presets, bounds) and every
    /// standard MP3 rate up to 320 is written at exactly that rate.
    #[test]
    fn offered_bitrates_are_applied_exactly() {
        let mut wanted: Vec<i64> = shape::MP3_BITRATE
            .offered_values()
            .into_iter()
            .filter_map(|v| match v {
                OptionValue::Int(i) => Some(i),
                _ => None,
            })
            .filter(|kbps| *kbps <= 320)
            .collect();
        wanted.extend([32, 40, 48, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320]);
        for kbps in wanted {
            assert_eq!(i64::from(mp3_bitrate(kbps as u32).1), kbps, "{kbps} kbps");
        }
        // In between: the rate at or below; above 320: 320.
        assert_eq!(mp3_bitrate(56).1, 48);
        assert_eq!(mp3_bitrate(100).1, 96);
        let Control::Number { max, .. } = shape::MP3_BITRATE.control else {
            panic!("MP3 bitrate is a number")
        };
        assert_eq!(mp3_bitrate(max as u32).1, 320);
    }

    /// A 10 ms tone came out as one frame of silence.
    #[test]
    fn a_short_sound_is_audible_after_encoding() {
        let dir = tempfile::tempdir().expect("tempdir");
        let wav = dir.path().join("click.wav");
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 44_100,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut writer = hound::WavWriter::create(&wav, spec).expect("wav");
        for i in 0..441 {
            let v = (i as f32 * 440.0 * std::f32::consts::TAU / 44_100.0).sin() * 16_000.0;
            writer.write_sample(v as i16).expect("sample");
        }
        writer.finalize().expect("finalize");
        let out = dir.path().join("click.mp3");
        encode(&wav, &out, &AudioOptions::default()).expect("encode");
        let mut peak = 0f32;
        crate::handlers::audio::pcm::stream_pcm(&out, |samples, _| {
            peak = samples.iter().fold(peak, |m, s| m.max(s.abs()));
            Ok(())
        })
        .expect("decode");
        assert!(peak > 0.1, "peak {peak}");
    }

    #[test]
    fn reported_bitrate_matches_low_sample_rate_frames() {
        let dir = tempfile::tempdir().unwrap();
        for (hz, index, kbps) in [(8000, 8, 64), (16000, 14, 160)] {
            let input = crate::test_utils::create_test_wav(1, hz, 1000);
            let out = dir.path().join(format!("{hz}.mp3"));
            let result = encode(input.path(), &out, &AudioOptions::default()).unwrap();
            let bytes = std::fs::read(out).unwrap();
            assert_eq!(bytes[2] >> 4, index);
            assert!(
                result.message.contains(&format!("({kbps}kbps)")),
                "{}",
                result.message
            );
        }
    }

    #[test]
    fn a_low_bitrate_gives_a_small_file_and_says_so() {
        let dir = tempfile::tempdir().expect("tempdir");
        let wav = dir.path().join("noise.wav");
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: 44_100,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut writer = hound::WavWriter::create(&wav, spec).expect("wav");
        let mut x = 3u32;
        for _ in 0..(2 * 44_100 * 2) {
            x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            writer.write_sample((x >> 18) as i16).expect("sample");
        }
        writer.finalize().expect("finalize");
        let out = dir.path().join("low.mp3");
        let options = AudioOptions {
            bitrate_kbps: Some(32),
            ..Default::default()
        };
        let done = encode(&wav, &out, &options).expect("encode");
        assert!(done.message.contains("32kbps"), "{}", done.message);
        // Two seconds at 32 kbps is about 8 KB; at 96 kbps it would be 24 KB.
        let size = std::fs::metadata(&out).expect("output").len();
        assert!(size < 12_000, "{size} bytes for 2 s at 32 kbps");
    }
}
