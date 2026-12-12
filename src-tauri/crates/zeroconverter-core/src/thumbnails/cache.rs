use crate::app_error::AppError;
use crate::thumbnails::key::{cache_dir_version, generate_cache_key, ThumbnailEngine};
use crate::thumbnails::router;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use tokio::sync::Semaphore;
use zero_fs::SyncPolicy;

fn global_semaphore() -> Arc<Semaphore> {
    static SEMAPHORE: OnceLock<Arc<Semaphore>> = OnceLock::new();
    SEMAPHORE
        .get_or_init(|| Arc::new(Semaphore::new(4)))
        .clone()
}

fn in_flight_map() -> &'static Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>> {
    static MAP: OnceLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Holds one cache key's lock. Dropping it releases the lock and removes the
/// map entry unless another request is still waiting on the same key, so every
/// exit (success, `?`, write error, dropped future) cleans up.
struct InFlight {
    key: String,
    guard: Option<tokio::sync::OwnedMutexGuard<()>>,
}

impl InFlight {
    async fn enter(key: &str) -> Self {
        let entry = {
            let mut map = in_flight_map().lock().unwrap_or_else(|e| e.into_inner());
            map.entry(key.to_string())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
                .clone()
        };
        // Built before the await so a dropped future still cleans up.
        let mut held = Self {
            key: key.to_string(),
            guard: None,
        };
        held.guard = Some(entry.lock_owned().await);
        held
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        // Release the lock (and this request's Arc) before counting owners.
        self.guard = None;
        let mut map = in_flight_map().lock().unwrap_or_else(|e| e.into_inner());
        if map
            .get(&self.key)
            .is_some_and(|entry| Arc::strong_count(entry) == 1)
        {
            map.remove(&self.key);
        }
    }
}

#[derive(Debug)]
pub struct ThumbnailResult {
    pub cached_path: String,
    pub width: u32,
    pub height: u32,
    pub cache_hit: bool,
}

pub async fn get_or_create_thumbnail(
    cache_root: &Path,
    source_path: &Path,
    size: u32,
    cache_key_hint: Option<&str>,
) -> Result<ThumbnailResult, AppError> {
    if !source_path.is_file() {
        return Err(AppError::Io("Source path is not a valid file".into()));
    }

    // Only the Rust engine produces cache entries. Oversized inputs
    // are refused on a miss, before decoding any pixels.
    let cache_key = generate_cache_key(
        source_path,
        size,
        ThumbnailEngine::RustImage,
        cache_key_hint,
    )?;
    let file_name = format!("{cache_key}_{size}.png");

    // Versioned cache namespace (key::cache_dir_version).
    let thumbnail_dir = cache_root.join("thumbnails").join(cache_dir_version());

    // Ensure the cache directory exists before validation, otherwise zero_fs::ensure_within_root
    // will fail to canonicalize the non-existent root path.
    std::fs::create_dir_all(&thumbnail_dir)
        .map_err(|e| AppError::Io(format!("Failed to create thumbnail dir: {}", e)))?;
    // Previews cached by an older version are never read again; drop them once.
    crate::thumbnails::key::remove_previous_versions_once(&cache_root.join("thumbnails"));

    let target_path = thumbnail_dir.join(&file_name);

    zero_fs::ensure_within_root(cache_root, &target_path)
        .map_err(|e| AppError::Io(format!("Thumbnail path escaped cache root: {}", e)))?;

    // First check (fast path)
    if target_path.exists() {
        return read_cached_dimensions(&target_path, true);
    }

    // One generation per cache key; the guard cleans the map on every exit.
    let _in_flight = InFlight::enter(&cache_key).await;

    // Double check (in case another request generated it while we waited)
    if target_path.exists() {
        return read_cached_dimensions(&target_path, true);
    }

    let permit = global_semaphore()
        .acquire_owned()
        .await
        .map_err(|_| AppError::Internal("Thumbnail workers stopped".into()))?;
    let source = source_path.to_owned();
    // Keep the slot until the blocking work ends, even if the caller cancels.
    let result = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        router::generate(&source, size)
    })
    .await
    .map_err(|_| AppError::Internal("Thumbnail task panicked".into()))??;

    zero_fs::write_atomic(&target_path, &result.bytes, SyncPolicy::Disposable)
        .map_err(|e| AppError::Io(format!("Failed to write thumbnail: {}", e)))?;

    Ok(ThumbnailResult {
        cached_path: target_path.to_string_lossy().to_string(),
        width: result.width,
        height: result.height,
        cache_hit: false,
    })
}

fn read_cached_dimensions(path: &Path, cache_hit: bool) -> Result<ThumbnailResult, AppError> {
    let (width, height) = image::image_dimensions(path)
        .map_err(|e| AppError::Io(format!("Failed to read cached image dimensions: {}", e)))?;

    Ok(ThumbnailResult {
        cached_path: path.to_string_lossy().to_string(),
        width,
        height,
        cache_hit,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::io::Write;
    use tempfile::tempdir;

    fn in_flight_has(key: &str) -> bool {
        in_flight_map().lock().unwrap().contains_key(key)
    }

    #[tokio::test]
    async fn guard_removes_its_entry_on_drop() {
        let key = "test-key-drop";
        let held = InFlight::enter(key).await;
        assert!(in_flight_has(key));
        drop(held);
        assert!(!in_flight_has(key));
    }

    #[tokio::test]
    async fn guard_keeps_the_entry_while_another_request_waits() {
        let key = "test-key-wait";
        let first = InFlight::enter(key).await;
        let waiter = tokio::spawn(async move { InFlight::enter(key).await });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        drop(first);
        let second = waiter.await.unwrap();
        assert!(in_flight_has(key));
        drop(second);
        assert!(!in_flight_has(key));
    }

    #[tokio::test]
    async fn aborted_request_leaves_no_entry() {
        let key = "test-key-abort";
        let first = InFlight::enter(key).await;
        let waiter = tokio::spawn(async move {
            let _g = InFlight::enter(key).await;
        });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        waiter.abort();
        let _ = waiter.await;
        drop(first);
        assert!(!in_flight_has(key));
    }

    #[tokio::test]
    async fn oversized_image_is_refused_without_an_entry() {
        let dir = tempdir().unwrap();
        let cache_root = dir.path().join("cache");
        let img = dir.path().join("huge.png");
        // A real PNG whose header is changed to claim 20000x20000 (400 MP).
        image::RgbImage::new(1, 1).save(&img).unwrap();
        let mut bytes = std::fs::read(&img).unwrap();
        bytes[16..20].copy_from_slice(&20000u32.to_be_bytes());
        bytes[20..24].copy_from_slice(&20000u32.to_be_bytes());
        let mut crc = 0xFFFF_FFFFu32;
        for b in &bytes[12..29] {
            crc ^= *b as u32;
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        bytes[29..33].copy_from_slice(&(!crc).to_be_bytes());
        std::fs::write(&img, &bytes).unwrap();
        let key = generate_cache_key(&img, 32, ThumbnailEngine::Oversized, None).unwrap();

        let err = get_or_create_thumbnail(&cache_root, &img, 32, None)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("preview limit"), "{err}");
        assert!(!in_flight_has(&key));
    }

    #[tokio::test]
    async fn failed_and_successful_requests_leave_no_entry() {
        let dir = tempdir().unwrap();
        let cache_root = dir.path().join("cache");
        let good = dir.path().join("good.png");
        image::RgbImage::new(16, 16).save(&good).unwrap();
        // Valid header, damaged body: generation fails after the key is taken.
        let bad = dir.path().join("bad.png");
        let mut bytes = std::fs::read(&good).unwrap();
        bytes.truncate(bytes.len() / 2);
        bytes.extend_from_slice(&[0xAB; 8]);
        std::fs::write(&bad, &bytes).unwrap();

        for (path, ok) in [(&good, true), (&bad, false)] {
            let key = generate_cache_key(path, 8, ThumbnailEngine::RustImage, None).unwrap();
            let r = get_or_create_thumbnail(&cache_root, path, 8, None).await;
            assert_eq!(r.is_ok(), ok, "{path:?}: {r:?}");
            assert!(!in_flight_has(&key), "{path:?}");
        }
    }

    #[tokio::test]
    async fn directory_is_rejected_as_source() {
        let dir = tempdir().unwrap();
        let cache_root = dir.path().join("cache");
        std::fs::create_dir_all(&cache_root).unwrap();

        let result = get_or_create_thumbnail(&cache_root, dir.path(), 256, None).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn preview_hit_skips_the_dimension_probe() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("photo.heic");
        // The header alone cannot pass a dimension probe.
        std::fs::write(&source, b"\0\0\0\x14ftypheic\0\0\0\0mif1").unwrap();
        let key = generate_cache_key(&source, 32, ThumbnailEngine::RustImage, Some("v1")).unwrap();
        let cache = dir.path().join("thumbnails").join(cache_dir_version());
        std::fs::create_dir_all(&cache).unwrap();
        image::RgbImage::new(4, 4)
            .save(cache.join(format!("{key}_32.png")))
            .unwrap();
        assert!(
            get_or_create_thumbnail(dir.path(), &source, 32, Some("v1"))
                .await
                .unwrap()
                .cache_hit
        );
        assert!(get_or_create_thumbnail(dir.path(), &source, 32, Some("v2"))
            .await
            .is_err());
    }

    #[tokio::test]
    async fn second_request_is_a_cache_hit() {
        let dir = tempdir().unwrap();
        let cache_root = dir.path().join("cache");
        let img_path = dir.path().join("pic.png");
        image::RgbImage::new(64, 40).save(&img_path).unwrap();

        let first = get_or_create_thumbnail(&cache_root, &img_path, 32, None)
            .await
            .unwrap();
        let second = get_or_create_thumbnail(&cache_root, &img_path, 32, None)
            .await
            .unwrap();
        assert!(!first.cache_hit);
        assert!(second.cache_hit);
        assert_eq!(first.cached_path, second.cached_path);
    }

    #[test]
    fn test_read_cached_dimensions() {
        let dir = tempdir().unwrap();
        let img_path = dir.path().join("test.png");
        let img = image::RgbImage::new(50, 30);
        img.save(&img_path).unwrap();

        let result = read_cached_dimensions(&img_path, true).unwrap();
        assert_eq!(result.width, 50);
        assert_eq!(result.height, 30);
        assert!(result.cache_hit);
    }

    #[test]
    fn test_corrupt_cached_file_returns_error() {
        let dir = tempdir().unwrap();
        let corrupt_path = dir.path().join("bad.png");
        let mut f = File::create(&corrupt_path).unwrap();
        f.write_all(b"not an image").unwrap();

        let result = read_cached_dimensions(&corrupt_path, false);
        assert!(result.is_err());
    }
}
