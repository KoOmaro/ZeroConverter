use crate::app_error::AppError;
use std::io::Cursor;
use std::path::Path;

pub fn process_image(
    source_path: &Path,
    requested_size: u32,
) -> Result<(Vec<u8>, u32, u32), AppError> {
    // Reject oversized images before full pixel decode
    crate::image_limits::validate_image_dimensions(source_path)?;

    // Decoded the way conversion decodes it: the module the content names,
    // with its EXIF orientation applied, so the preview shows the output.
    let img = crate::handlers::image::formats::decode_file(source_path)?;

    let resized = img.thumbnail(requested_size, requested_size);
    let width = resized.width();
    let height = resized.height();

    let mut buffer = Cursor::new(Vec::new());
    resized
        .write_to(&mut buffer, image::ImageFormat::Png)
        .map_err(|e| AppError::Execute(format!("Failed to encode PNG thumbnail: {}", e)))?;

    Ok((buffer.into_inner(), width, height))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn preview(png: &[u8]) -> image::RgbaImage {
        image::load_from_memory_with_format(png, image::ImageFormat::Png)
            .expect("a PNG preview")
            .to_rgba8()
    }

    /// A phone photo stored landscape with Orientation 6 is shown portrait,
    /// as conversion writes it: the stored top-left (red) ends up top-right.
    #[test]
    fn preview_applies_exif_orientation() {
        let input = crate::test_utils::create_oriented_jpg(6);
        let (png, width, height) = process_image(input.path(), 32).unwrap();
        assert_eq!((width, height), (16, 32));
        let img = preview(&png);
        assert_eq!(img.dimensions(), (16, 32));
        let red = |p: &image::Rgba<u8>| p[0] > 200 && p[2] < 60;
        assert!(red(img.get_pixel(13, 2)), "top-right is red");
        assert!(!red(img.get_pixel(2, 2)), "top-left is blue");
    }

    /// Formats the `image` crate cannot open by itself (PSD here) get a
    /// preview through their format module, whatever the file is called.
    #[test]
    fn preview_reads_module_formats_by_content() {
        let mut psd = b"8BPS\0\x01\0\0\0\0\0\0\0\x03".to_vec();
        psd.extend_from_slice(&1u32.to_be_bytes()); // height
        psd.extend_from_slice(&2u32.to_be_bytes()); // width
        psd.extend_from_slice(&[0, 8, 0, 3]); // 8-bit RGB
        psd.extend_from_slice(&[0; 12]); // three empty sections
        psd.extend_from_slice(&[0, 0]); // raw composite
        psd.extend_from_slice(&[255, 0, 0, 0, 0, 255]); // R, G, B planes
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("layers.bin");
        std::fs::write(&input, psd).unwrap();
        let (png, width, height) = process_image(&input, 2).unwrap();
        assert_eq!((width, height), (2, 1));
        let img = preview(&png);
        assert_eq!(img.get_pixel(0, 0).0, [255, 0, 0, 255]);
        assert_eq!(img.get_pixel(1, 0).0, [0, 0, 255, 255]);
    }
}
