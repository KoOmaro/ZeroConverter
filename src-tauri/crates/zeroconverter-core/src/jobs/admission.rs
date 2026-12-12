//! Conservative admission estimates for batches of CPU- and memory-heavy conversions.
//!
//! This is a *concurrency* budget, not a process RSS limit. The working-set
//! multiplier deliberately avoids promising byte-accurate codec accounting.

use crate::conversion::types::{AssetFamily, ConversionRequest};

const MIB: u64 = 1024 * 1024;
const DEFAULT_MEMORY_MIB: u32 = 1024;
const MIN_MEMORY_MIB: u32 = 256;
const MAX_MEMORY_MIB: u32 = 8192;
const JOB_OVERHEAD_MIB: u64 = 32;

/// The optional budget is clamped so an invalid / malicious environment value
/// cannot create an unbounded semaphore or silently disable admission.
pub(super) fn configured_memory_mib() -> u32 {
    std::env::var("ZERO_CONVERTER_MEMORY_MIB")
        .ok()
        .and_then(|value| value.parse::<u32>().ok())
        .map(|value| value.clamp(MIN_MEMORY_MIB, MAX_MEMORY_MIB))
        .unwrap_or(DEFAULT_MEMORY_MIB)
}

fn permits_for_bytes(estimated_bytes: u64, budget_mib: u32) -> u32 {
    let required_mib = estimated_bytes.saturating_add(MIB - 1) / MIB;
    required_mib
        .max(JOB_OVERHEAD_MIB)
        .min(u64::from(budget_mib)) as u32
}

/// Allow for the decoded surface, resizing / encoder buffers, plus input bytes.
/// This is intentionally a coarse admission heuristic, not a hard memory bound.
fn image_permits(pixels: u64, file_bytes: u64, budget_mib: u32) -> u32 {
    let decoded_rgba = pixels.saturating_mul(4);
    let working_set = decoded_rgba
        .saturating_mul(4)
        .saturating_add(file_bytes.saturating_mul(2))
        .saturating_add(JOB_OVERHEAD_MIB * MIB);
    permits_for_bytes(working_set, budget_mib)
}

/// Audio that FFmpeg writes (M4A, AAC) runs FFmpeg and ffprobe, whose memory
/// does not follow the input's size: each such job costs at least this share
/// of the budget, so at most this many run at once (video takes all of it).
const FFMPEG_AUDIO_SLOTS: u32 = 4;

/// Returns a bounded weighted semaphore cost. Unreadable headers and unfamiliar
/// families consume the full budget; validation remains the pipeline's job.
/// `needs_ffmpeg` is the registry's answer for the request's target
/// (`ConverterRegistry::needs_ffmpeg`), passed in so admission and the
/// capabilities read one rule.
pub(super) fn estimate_permits(
    request: &ConversionRequest,
    budget_mib: u32,
    needs_ffmpeg: bool,
) -> u32 {
    let input = std::path::Path::new(&request.input_path);
    let Ok(metadata) = std::fs::metadata(input) else {
        return budget_mib;
    };
    if !metadata.is_file() {
        return budget_mib;
    }

    match &request.family {
        AssetFamily::Image => {
            if needs_ffmpeg {
                return budget_mib;
            }
            // HEIF probing needs the full compressed file. Reserve for it and
            // the largest allowed surface before validation reads those bytes.
            #[cfg(feature = "heic")]
            if crate::handlers::image::formats::sniff_file(input)
                .is_some_and(|m| m.descriptor.id == "heic")
            {
                return image_permits(
                    crate::image_limits::MAX_IMAGE_PIXELS,
                    metadata.len(),
                    budget_mib,
                );
            }
            let Ok(dims) = crate::image_limits::read_image_dimensions(input) else {
                return budget_mib;
            };
            if dims.pixels == 0 || dims.pixels > crate::image_limits::MAX_IMAGE_PIXELS {
                return budget_mib;
            }
            image_permits(dims.pixels, metadata.len(), budget_mib)
        }
        AssetFamily::Audio => {
            // Compressed audio may expand substantially; the conversion handlers
            // still enforce their own decoding constraints.
            let own = permits_for_bytes(
                metadata
                    .len()
                    .saturating_mul(8)
                    .saturating_add(JOB_OVERHEAD_MIB * MIB),
                budget_mib,
            );
            if needs_ffmpeg {
                own.max(budget_mib / FFMPEG_AUDIO_SLOTS)
            } else {
                own
            }
        }
        _ => budget_mib,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiny_image_has_minimum_admission_cost() {
        assert_eq!(image_permits(64, 1024, 1024), 33);
    }

    #[test]
    fn large_image_takes_entire_default_budget() {
        assert_eq!(image_permits(100_000_000, 4096, 1024), 1024);
    }

    #[test]
    fn overflow_is_saturating_and_bounded() {
        assert_eq!(image_permits(u64::MAX, u64::MAX, 1024), 1024);
        assert_eq!(permits_for_bytes(u64::MAX, 256), 256);
    }

    #[test]
    #[cfg(feature = "heic")]
    fn heic_admission_accounts_for_input_before_decoding() {
        use crate::handlers::image::formats::heic::tests::HEIC_FIXTURE;
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("photo.bin");
        std::fs::write(&input, HEIC_FIXTURE).unwrap();
        let request = ConversionRequest {
            family: AssetFamily::Image,
            input_path: input.to_string_lossy().into_owned(),
            output_path: String::new(),
            output_root: String::new(),
            output_format: crate::conversion::types::OutputFormat("jpg".to_owned()),
            options: serde_json::json!({}),
        };
        let cost = estimate_permits(&request, 4096, false);
        assert_eq!(
            cost,
            image_permits(
                crate::image_limits::MAX_IMAGE_PIXELS,
                HEIC_FIXTURE.len() as u64,
                4096
            )
        );
        assert_eq!(estimate_permits(&request, 256, false), 256);
    }

    #[test]
    fn unreadable_input_uses_entire_budget() {
        let request = ConversionRequest {
            family: AssetFamily::Image,
            input_path: "/zero-converter-missing-file-for-memory-admission.png".to_owned(),
            output_path: String::new(),
            output_root: String::new(),
            output_format: crate::conversion::types::OutputFormat("png".to_owned()),
            options: serde_json::json!({}),
        };
        assert_eq!(estimate_permits(&request, 256, false), 256);
    }

    #[test]
    fn audio_ffmpeg_writes_costs_a_quarter_of_the_budget() {
        let wav = crate::test_utils::create_test_wav(1, 8_000, 10);
        let request = |target: &str| {
            crate::test_utils::make_request(
                AssetFamily::Audio,
                wav.path(),
                std::path::Path::new("out.tmp"),
                target,
                None,
            )
        };
        assert_eq!(estimate_permits(&request("mp3"), 1024, false), 33);
        assert_eq!(estimate_permits(&request("m4a"), 1024, true), 256);
        assert_eq!(estimate_permits(&request("aac"), 256, true), 64);
        // Never more than the budget, whatever the input's own cost.
        assert!(estimate_permits(&request("m4a"), 256, true) <= 256);
    }

    #[test]
    fn admission_weight_is_bounded_by_budget() {
        for pixels in [1, 1_000_000, 100_000_000, u64::MAX] {
            let permits = image_permits(pixels, 10_000, 256);
            assert!((1..=256).contains(&permits));
        }
    }
}
