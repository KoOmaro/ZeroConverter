use crate::app_error::AppError;
use crate::image_limits::{ImageDimensions, MAX_IMAGE_PIXELS};
use crate::thumbnails::image_pipeline;
use crate::thumbnails::key::ThumbnailEngine;
use std::path::Path;

/// Result from thumbnail generation: raw PNG/JPEG bytes plus dimensions.
pub struct GeneratedThumbnail {
    pub bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub engine: ThumbnailEngine,
}

/// Select the appropriate thumbnail engine based on image dimensions.
pub fn select_engine(dims: &ImageDimensions) -> ThumbnailEngine {
    if dims.pixels > MAX_IMAGE_PIXELS {
        ThumbnailEngine::Oversized
    } else {
        ThumbnailEngine::RustImage
    }
}

/// Probe and decode together on a bounded blocking worker.
pub(super) fn generate(source_path: &Path, size: u32) -> Result<GeneratedThumbnail, AppError> {
    let dims = crate::image_limits::read_image_dimensions(source_path)?;
    match select_engine(&dims) {
        ThumbnailEngine::RustImage => {
            let (bytes, width, height) = image_pipeline::process_image(source_path, size)?;
            Ok(GeneratedThumbnail {
                bytes,
                width,
                height,
                engine: ThumbnailEngine::RustImage,
            })
        }
        ThumbnailEngine::Oversized => Err(AppError::Validate(format!(
            "Image dimensions {}x{} ({} MP) exceed the {} MP preview limit.",
            dims.width,
            dims.height,
            dims.pixels / 1_000_000,
            MAX_IMAGE_PIXELS / 1_000_000,
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image_limits::dimensions_from_pair;

    #[test]
    fn selects_rust_engine_for_small_image() {
        let dims = dimensions_from_pair(1920, 1080);
        assert_eq!(select_engine(&dims), ThumbnailEngine::RustImage);
    }

    #[test]
    fn selects_rust_engine_at_exact_limit() {
        let dims = dimensions_from_pair(10_000, 10_000);
        assert_eq!(select_engine(&dims), ThumbnailEngine::RustImage);
    }

    #[test]
    fn selects_oversized_over_limit() {
        let dims = dimensions_from_pair(10_001, 10_000);
        assert_eq!(select_engine(&dims), ThumbnailEngine::Oversized);
    }

    #[test]
    fn selects_oversized_for_huge_image() {
        let dims = dimensions_from_pair(20_000, 20_000);
        assert_eq!(select_engine(&dims), ThumbnailEngine::Oversized);
    }
}
