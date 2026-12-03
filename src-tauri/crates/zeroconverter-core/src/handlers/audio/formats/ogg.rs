//! Streaming Ogg Vorbis output via `vorbis_rs` (aoTuV/Lancer-patched
//! libvorbis + libogg, BSD-3-Clause); decoding goes through Symphonia.
use super::AudioFormatModule;
use crate::app_error::AppError;
use crate::conversion::types::{ConversionResult, FormatDescriptor};
use crate::handlers::audio::execute::{success_result, write_atomically};
use crate::handlers::audio::shape::{self, AudioOptions};
use std::io::{BufWriter, Write};
use std::num::{NonZeroU32, NonZeroU8};
use std::path::Path;
use vorbis_rs::{VorbisBitrateManagementStrategy, VorbisEncoder, VorbisEncoderBuilder};

/// Bounded planar chunk size (~85–93 ms at 44.1/48 kHz, within Vorbis's 8192 window).
const BLOCK_FRAMES: usize = 4_096;
/// Fixed Ogg logical bitstream serial so identical inputs + options yield identical bytes.
const DETERMINISTIC_STREAM_SERIAL: i32 = 1;

pub const MODULE: AudioFormatModule = AudioFormatModule {
    descriptor: FormatDescriptor {
        id: "ogg",
        canonical_extension: "ogg",
        aliases: &[],
        can_read: true,
        can_write: true,
    },
    encoder: Some(encode),
    options: &[
        &shape::VORBIS_BITRATE,
        &shape::SAMPLE_RATE,
        &shape::CHANNELS,
    ],
};

fn codec_error(error: impl std::fmt::Display) -> AppError {
    AppError::Execute(format!("Ogg/Vorbis error: {error}"))
}

/// Maps a requested bitrate onto Vorbis's `[-0.1, 1.0]` perceptual quality
/// scale when libvorbis's nominal VBR table has no entry for an extreme
/// `(sample_rate, channels, bitrate)` combination (for example 512 kbps at 8 kHz).
/// libvorbis turns a NaN into full-scale noise and an infinity into a
/// full-scale click: a non-finite sample becomes silence instead.
fn finite_sample(sample: f32) -> f32 {
    if sample.is_finite() {
        sample.clamp(-1.0, 1.0)
    } else {
        0.0
    }
}

fn fallback_quality(kbps: u32, channels: usize) -> f32 {
    let per_channel = (kbps as f32) / (channels.max(1) as f32);
    // ~32 kbps/ch -> 0.0, ~80 kbps/ch -> 0.5, ~200+ kbps/ch -> 1.0
    ((per_channel - 32.0) / 168.0).clamp(-0.1, 1.0)
}

fn open_encoder(
    temporary: &Path,
    sample_rate: NonZeroU32,
    channels: NonZeroU8,
    strategy: VorbisBitrateManagementStrategy,
) -> Result<VorbisEncoder<BufWriter<std::fs::File>>, AppError> {
    let file = std::fs::File::create(temporary).map_err(|e| AppError::Io(e.to_string()))?;
    let mut builder = VorbisEncoderBuilder::new_with_serial(
        sample_rate,
        channels,
        BufWriter::new(file),
        DETERMINISTIC_STREAM_SERIAL,
    );
    builder.bitrate_management_strategy(strategy);
    builder.build().map_err(codec_error)
}

pub fn encode(
    input: &Path,
    output: &Path,
    options: &AudioOptions,
) -> Result<ConversionResult, AppError> {
    let spec = shape::inspect_with(input, options)?;
    let sample_rate =
        NonZeroU32::new(spec.sample_rate).ok_or_else(|| codec_error("Invalid zero sample rate"))?;
    let channels_u8 = u8::try_from(spec.channels)
        .ok()
        .and_then(NonZeroU8::new)
        .ok_or_else(|| codec_error("Invalid channel count"))?;

    write_atomically(output, options, |temporary| {
        let mut encoder = match options.bitrate_kbps {
            Some(kbps) => {
                let bps = NonZeroU32::new(kbps.saturating_mul(1_000).max(32_000)).unwrap();
                open_encoder(
                    temporary,
                    sample_rate,
                    channels_u8,
                    VorbisBitrateManagementStrategy::Vbr {
                        target_bitrate: bps,
                    },
                )
                .or_else(|_| {
                    open_encoder(
                        temporary,
                        sample_rate,
                        channels_u8,
                        VorbisBitrateManagementStrategy::QualityVbr {
                            target_quality: fallback_quality(kbps, spec.channels),
                        },
                    )
                })?
            }
            None => open_encoder(
                temporary,
                sample_rate,
                channels_u8,
                VorbisBitrateManagementStrategy::QualityVbr {
                    target_quality: 0.5,
                },
            )?,
        };

        let ch = spec.channels;
        let mut planar: Vec<Vec<f32>> = (0..ch).map(|_| Vec::with_capacity(BLOCK_FRAMES)).collect();
        let mut saw_audio = false;

        shape::stream_with(input, options, |samples, found| {
            if found != spec {
                return Err(AppError::Execute(
                    "Source audio specification changed".into(),
                ));
            }
            if !samples.len().is_multiple_of(ch) {
                return Err(codec_error("Unaligned interleaved PCM block"));
            }
            let total_frames = samples.len() / ch;
            let mut offset = 0usize;
            while offset < total_frames {
                let take = (total_frames - offset).min(BLOCK_FRAMES);
                for chan_buf in &mut planar {
                    chan_buf.clear();
                }
                let slice = &samples[offset * ch..(offset + take) * ch];
                for frame in slice.chunks_exact(ch) {
                    for (c, &sample) in frame.iter().enumerate() {
                        planar[c].push(finite_sample(sample));
                    }
                }
                encoder.encode_audio_block(&planar).map_err(codec_error)?;
                saw_audio = true;
                offset += take;
            }
            Ok(())
        })?;

        if !saw_audio {
            return Err(codec_error("Audio stream contained no decoded samples"));
        }
        let mut sink = encoder.finish().map_err(codec_error)?;
        sink.flush().map_err(|e| AppError::Io(e.to_string()))
    })?;

    let detail = match options.bitrate_kbps {
        Some(kbps) => format!("Successfully encoded to Ogg Vorbis (~{kbps}kbps VBR)"),
        None => "Successfully encoded to Ogg Vorbis (VBR)".to_string(),
    };
    Ok(success_result(output, &detail))
}

#[cfg(test)]
mod tests {
    use crate::conversion::traits::ConverterHandler;
    use crate::conversion::types::AssetFamily;
    use crate::handlers::audio::{probe::probe_audio, AudioHandler};
    use crate::test_utils::{create_malformed_file, create_test_wav, make_request, MalformedMode};
    use serde_json::json;

    #[test]
    fn wav_to_ogg_to_wav_round_trips_and_is_deterministic() {
        let input = create_test_wav(2, 44_100, 200);
        let dir = tempfile::tempdir().unwrap();
        let ogg_a = dir.path().join("a.ogg");
        let ogg_b = dir.path().join("b.ogg");
        let wav_back = dir.path().join("back.wav");

        let handler = AudioHandler;
        let req_a = make_request(AssetFamily::Audio, input.path(), &ogg_a, "ogg", None);
        handler.validate(&req_a).unwrap();
        assert!(handler.execute(&req_a).unwrap().success);

        let req_b = make_request(AssetFamily::Audio, input.path(), &ogg_b, "ogg", None);
        assert!(handler.execute(&req_b).unwrap().success);
        let bytes_a = std::fs::read(&ogg_a).unwrap();
        let bytes_b = std::fs::read(&ogg_b).unwrap();
        assert_eq!(
            bytes_a, bytes_b,
            "fixed stream serial keeps output deterministic"
        );
        assert_eq!(crate::sniff::sniff(&bytes_a), Some("ogg"));

        let meta = probe_audio(&ogg_a).unwrap();
        assert_eq!(meta.sample_rate, 44_100);
        assert_eq!(meta.channels, 2);

        let req_back = make_request(AssetFamily::Audio, &ogg_a, &wav_back, "wav", None);
        handler.validate(&req_back).unwrap();
        assert!(handler.execute(&req_back).unwrap().success);
        assert_eq!(probe_audio(&wav_back).unwrap().sample_rate, 44_100);
    }

    #[test]
    fn honours_bitrate_sample_rate_mono_and_extreme_rate_combinations() {
        let input = create_test_wav(2, 48_000, 400);
        let dir = tempfile::tempdir().unwrap();
        let low = dir.path().join("low.ogg");
        let high = dir.path().join("high.ogg");
        let handler = AudioHandler;

        let req_low = make_request(
            AssetFamily::Audio,
            input.path(),
            &low,
            "ogg",
            Some(json!({ "bitrate_kbps": 64, "sample_rate": 24_000, "channels": 1 })),
        );
        handler.validate(&req_low).unwrap();
        assert!(handler.execute(&req_low).unwrap().success);
        let low_meta = probe_audio(&low).unwrap();
        assert_eq!(low_meta.sample_rate, 24_000);
        assert_eq!(low_meta.channels, 1);

        let req_high = make_request(
            AssetFamily::Audio,
            input.path(),
            &high,
            "ogg",
            Some(json!({ "bitrate_kbps": 320 })),
        );
        handler.validate(&req_high).unwrap();
        assert!(handler.execute(&req_high).unwrap().success);
        assert!(
            std::fs::metadata(&high).unwrap().len() > std::fs::metadata(&low).unwrap().len(),
            "320 kbps stereo should exceed 64 kbps mono"
        );

        // Extreme rate + bitrate combo where libvorbis nominal VBR table falls back to QualityVbr.
        let extreme = dir.path().join("extreme.ogg");
        let req_ext = make_request(
            AssetFamily::Audio,
            input.path(),
            &extreme,
            "ogg",
            Some(json!({ "bitrate_kbps": 512, "sample_rate": 8_000 })),
        );
        handler.validate(&req_ext).unwrap();
        assert!(handler.execute(&req_ext).unwrap().success);
        assert_eq!(probe_audio(&extreme).unwrap().sample_rate, 8_000);
    }

    /// A float WAV with NaN and infinite samples among the music used to come
    /// out as full-scale noise: libvorbis was handed the NaN unchanged.
    #[test]
    fn non_finite_float_samples_do_not_turn_into_noise() {
        let dir = tempfile::tempdir().unwrap();
        let wav = dir.path().join("nan.wav");
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: 44_100,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let mut writer = hound::WavWriter::create(&wav, spec).unwrap();
        for n in 0..44_100u32 {
            let s = match n % 15 {
                0 => f32::NAN,
                7 => f32::INFINITY,
                11 => f32::NEG_INFINITY,
                _ => 0.25 * (n as f32 * 440.0 * std::f32::consts::TAU / 44_100.0).sin(),
            };
            writer.write_sample(s).unwrap();
            writer.write_sample(s).unwrap();
        }
        writer.finalize().unwrap();

        let ogg = dir.path().join("nan.ogg");
        let req = make_request(AssetFamily::Audio, &wav, &ogg, "ogg", None);
        AudioHandler.validate(&req).unwrap();
        assert!(AudioHandler.execute(&req).unwrap().success);

        let mut peak = 0f32;
        crate::handlers::audio::pcm::stream_pcm(&ogg, |samples, _| {
            for s in samples {
                // A NaN decoded back counts as the worst case.
                peak = peak.max(if s.is_finite() {
                    s.abs()
                } else {
                    f32::INFINITY
                });
            }
            Ok(())
        })
        .unwrap();
        // Before, the output decoded as full-scale noise (FFmpeg) or as
        // nothing but NaN or silence (Symphonia); the tone must survive.
        assert!(
            (0.1..0.6).contains(&peak),
            "a 0.25 tone came out with peak {peak}"
        );
    }

    #[test]
    fn malformed_input_fails_without_leaving_output() {
        let bad = create_malformed_file(MalformedMode::Garbage, "wav");
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out.ogg");
        let req = make_request(AssetFamily::Audio, bad.path(), &out, "ogg", None);
        assert!(AudioHandler.execute(&req).is_err());
        assert!(!out.exists());
    }
}
