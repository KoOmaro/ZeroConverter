// ==============================================================================
// OWNERSHIP:
//   Visual Windows Explorer indicator for active auto-convert folders:
//   - Generates per-format multi-resolution `.ico` files (Windows-11-style
//     golden folder + bottom-right ZeroConverter badge & format tag) in the app
//     data directory so changing a folder's format (`WEBP` -> `PNG`) gets a
//     distinct icon path that bypasses stale Explorer icon-cache entries.
//   - Manages `<folder>\desktop.ini` (UTF-16LE, Hidden+System) and the folder's
//     shell custom-folder flag (`FILE_ATTRIBUTE_READONLY`), notifying Explorer
//     via `SHChangeNotify`. Never overwrites a `desktop.ini` the user created.
// ==============================================================================
use image::codecs::png::PngEncoder;
use image::imageops::{resize, FilterType};
use image::{ColorType, ImageEncoder, Rgba, RgbaImage};
use std::path::{Path, PathBuf};

const MARKER: &str = "; Managed by ZeroConverter";
/// Remembers, inside our own `desktop.ini`, whether the folder was read-only
/// before the badge (Explorer needs the flag to show it), so removing the
/// badge gives the folder back exactly as it was.
const WAS_READONLY: &str = "; zc-folder-was-readonly=1";
const DESKTOP_INI: &str = "desktop.ini";
const ICO_VERSION: &str = "v1";

/// Ensures `<icon_dir>/zc-watch-v1-<format>.ico` exists and applies (or removes)
/// the Explorer folder badge and hover tooltip on `folder`.
pub fn sync_folder_badge(
    folder: &Path,
    icon_dir: &Path,
    active_format: Option<&str>,
    tooltip_prefix: &str,
) {
    if !folder.is_dir() {
        return;
    }
    match active_format {
        Some(fmt) => {
            if let Ok(ico_path) = ensure_format_ico(icon_dir, fmt) {
                let upper = fmt.to_ascii_uppercase();
                let tip = format!("{tooltip_prefix}: {upper}");
                let _ = apply_desktop_ini(folder, &ico_path, &tip);
            }
        }
        None => {
            let _ = remove_desktop_ini(folder, false);
        }
    }
}

/// Removes ZeroConverter-managed `desktop.ini` badges from all configured rules.
/// Set `flush` to `true` when called from short-lived `--unregister-menu` exit.
pub fn remove_all_badges<'a>(paths: impl IntoIterator<Item = &'a Path>, flush: bool) {
    for folder in paths {
        if folder.is_dir() {
            let _ = remove_desktop_ini(folder, flush);
        }
    }
}

/// Notifies Windows Explorer of a finished watch-folder conversion without the
/// 1.5s delayed `SHCNE_RENAMEITEM` resend used by inline `F2` renames.
pub fn notify_watch_output(final_path: &Path, recycled_input: Option<&Path>) {
    platform::notify_watch_output(final_path, recycled_input);
}

/// Builds `<icon_dir>/zc-watch-v1-<sanitized_format>.ico` if not already present.
pub fn ensure_format_ico(icon_dir: &Path, format_id: &str) -> Result<PathBuf, String> {
    let clean: String = format_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(6)
        .collect::<String>()
        .to_ascii_lowercase();
    let tag = if clean.is_empty() { "out" } else { &clean };
    std::fs::create_dir_all(icon_dir).map_err(|e| e.to_string())?;
    let ico_path = icon_dir.join(format!("zc-watch-{ICO_VERSION}-{tag}.ico"));
    if ico_path.is_file() {
        return Ok(ico_path);
    }
    let bytes = build_badged_folder_ico(&tag.to_ascii_uppercase())?;
    zero_fs::write_atomic(&ico_path, &bytes, zero_fs::SyncPolicy::Disposable)
        .map_err(|e| e.to_string())?;
    super::state::record_self_produced(&ico_path, &ico_path);
    Ok(ico_path)
}

/// True when `desktop.ini` does not exist yet or is still exactly as
/// ZeroConverter wrote it.
fn can_manage_ini(ini_path: &Path) -> bool {
    let Ok(bytes) = std::fs::read(ini_path) else {
        return !ini_path.exists();
    };
    is_our_ini(&decode_ini_text(&bytes))
}

/// The exact layout `apply_desktop_ini` writes: the marker, the optional
/// read-only note, and our own icon and tooltip, nothing else. A file the
/// user edited since (another icon, an extra section) is theirs now, and is
/// neither rewritten nor deleted.
fn is_our_ini(text: &str) -> bool {
    let mut lines = text.lines().filter(|l| !l.is_empty());
    let ours_icon = |l: &str| {
        l.strip_prefix("IconResource=")
            .and_then(|v| v.strip_suffix(",0"))
            .and_then(|p| Path::new(p).file_name())
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("zc-watch-") && n.ends_with(".ico"))
    };
    if lines.next() != Some(MARKER) {
        return false;
    }
    let mut next = lines.next();
    if next == Some(WAS_READONLY) {
        next = lines.next();
    }
    next == Some("[.ShellClassInfo]")
        && lines.next().is_some_and(ours_icon)
        && lines.next().is_some_and(|l| l.starts_with("InfoTip="))
        && lines.next().is_none()
}

fn decode_ini_text(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xFF, 0xFE]) && bytes.len().is_multiple_of(2) {
        let u16s: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&u16s)
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    }
}

fn encode_utf16le_bom(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(2 + text.len() * 2);
    out.extend_from_slice(&[0xFF, 0xFE]);
    for u in text.encode_utf16() {
        out.extend_from_slice(&u.to_le_bytes());
    }
    out
}

pub fn apply_desktop_ini(folder: &Path, ico_path: &Path, info_tip: &str) -> Result<bool, String> {
    let ini_path = folder.join(DESKTOP_INI);
    if !can_manage_ini(&ini_path) {
        return Ok(false);
    }
    let clean_tip: String = info_tip
        .chars()
        .filter(|c| *c != '\r' && *c != '\n')
        .collect();
    // Our own ini already says what the folder was; otherwise it is what
    // the folder is now.
    let was_readonly = match std::fs::read(&ini_path) {
        Ok(bytes) => decode_ini_text(&bytes).contains(WAS_READONLY),
        Err(_) => platform::folder_is_readonly(folder),
    };
    let remember = if was_readonly {
        format!("{WAS_READONLY}\r\n")
    } else {
        String::new()
    };
    let content = format!(
        "{MARKER}\r\n{remember}[.ShellClassInfo]\r\nIconResource={},0\r\nInfoTip={clean_tip}\r\n",
        ico_path.display()
    );
    let encoded = encode_utf16le_bom(&content);
    // Skip redundant writes and SHChangeNotify storms when nothing changed.
    if std::fs::read(&ini_path).ok().as_deref() == Some(encoded.as_slice())
        && platform::has_badge_attributes(&ini_path, folder)
    {
        return Ok(true);
    }
    platform::unprotect_ini(&ini_path);
    // Remove first + toggle folder READONLY off-then-on so Explorer's CFSFolder
    // desktop.ini cache observes a directory mtime & attribute change on format switch.
    let _ = std::fs::remove_file(&ini_path);
    platform::clear_folder_mark(folder);
    // Only while the name is free: a `desktop.ini` made meanwhile stays.
    {
        use std::io::Write;
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&ini_path)
            .and_then(|mut f| f.write_all(&encoded))
            .map_err(|e| e.to_string())?;
    }
    platform::protect_ini_and_mark_folder(&ini_path, folder);
    platform::notify_folder_icon_changed(folder, false);
    Ok(true)
}

pub fn remove_desktop_ini(folder: &Path, flush: bool) -> Result<bool, String> {
    let ini_path = folder.join(DESKTOP_INI);
    if !ini_path.exists() {
        return Ok(false);
    }
    let Ok(bytes) = std::fs::read(&ini_path) else {
        return Ok(false);
    };
    let text = decode_ini_text(&bytes);
    if !is_our_ini(&text) {
        return Ok(false);
    }
    platform::unprotect_ini(&ini_path);
    let _ = std::fs::remove_file(&ini_path);
    // A folder that was read-only before the badge stays read-only.
    if !text.contains(WAS_READONLY) {
        platform::clear_folder_mark(folder);
    }
    platform::notify_folder_icon_changed(folder, flush);
    Ok(true)
}

// ── Vector/SDF Folder + Bottom-Right Format Badge ICO Generator ─────────────

fn build_badged_folder_ico(label: &str) -> Result<Vec<u8>, String> {
    let master_large = render_master_folder(256, Some(label));
    let master_small = render_master_folder(256, None);

    let sizes: &[u32] = &[16, 24, 32, 48, 64, 256];
    let mut png_blobs: Vec<(u32, Vec<u8>)> = Vec::with_capacity(sizes.len());

    for &sz in sizes {
        let img = if sz == 256 {
            master_large.clone()
        } else if sz <= 24 {
            resize(&master_small, sz, sz, FilterType::Lanczos3)
        } else {
            resize(&master_large, sz, sz, FilterType::Lanczos3)
        };
        let mut png = Vec::new();
        PngEncoder::new(&mut png)
            .write_image(img.as_raw(), sz, sz, ColorType::Rgba8.into())
            .map_err(|e| e.to_string())?;
        png_blobs.push((sz, png));
    }

    // Standard ICO container (ICONDIR + N * ICONDIRENTRY + PNG payloads)
    let count = png_blobs.len() as u16;
    let header_bytes = 6 + usize::from(count) * 16;
    let total_bytes: usize = header_bytes + png_blobs.iter().map(|(_, b)| b.len()).sum::<usize>();
    let mut ico = Vec::with_capacity(total_bytes);

    ico.extend_from_slice(&0u16.to_le_bytes()); // reserved
    ico.extend_from_slice(&1u16.to_le_bytes()); // type = 1 (ICO)
    ico.extend_from_slice(&count.to_le_bytes());

    let mut offset = header_bytes as u32;
    for (sz, blob) in &png_blobs {
        let dim_byte = if *sz >= 256 { 0u8 } else { *sz as u8 };
        ico.push(dim_byte);
        ico.push(dim_byte);
        ico.push(0); // palette count
        ico.push(0); // reserved
        ico.extend_from_slice(&1u16.to_le_bytes()); // color planes
        ico.extend_from_slice(&32u16.to_le_bytes()); // bits per pixel
        ico.extend_from_slice(&(blob.len() as u32).to_le_bytes());
        ico.extend_from_slice(&offset.to_le_bytes());
        offset += blob.len() as u32;
    }
    for (_, blob) in &png_blobs {
        ico.extend_from_slice(blob);
    }
    Ok(ico)
}

fn sd_rounded_box(px: f32, py: f32, x0: f32, y0: f32, x1: f32, y1: f32, r: f32) -> f32 {
    let cx = (x0 + x1) * 0.5;
    let cy = (y0 + y1) * 0.5;
    let hx = (x1 - x0) * 0.5 - r;
    let hy = (y1 - y0) * 0.5 - r;
    let dx = (px - cx).abs() - hx;
    let dy = (py - cy).abs() - hy;
    let out = (dx.max(0.0).powi(2) + dy.max(0.0).powi(2)).sqrt();
    out + dx.max(dy).min(0.0) - r
}

fn blend(dst: &mut Rgba<u8>, src: [u8; 4], coverage: f32) {
    let sa = (f32::from(src[3]) / 255.0) * coverage.clamp(0.0, 1.0);
    if sa <= 0.001 {
        return;
    }
    let da = f32::from(dst[3]) / 255.0;
    let out_a = sa + da * (1.0 - sa);
    if out_a <= 0.001 {
        return;
    }
    for i in 0..3 {
        let sc = f32::from(src[i]) / 255.0;
        let dc = f32::from(dst[i]) / 255.0;
        let oc = (sc * sa + dc * da * (1.0 - sa)) / out_a;
        dst[i] = (oc * 255.0).round().clamp(0.0, 255.0) as u8;
    }
    dst[3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
}

fn lerp_u8(a: u8, b: u8, t: f32) -> u8 {
    (f32::from(a) + (f32::from(b) - f32::from(a)) * t.clamp(0.0, 1.0)).round() as u8
}

/// Renders a 256x256 anti-aliased Windows-11-style golden folder with a
/// bottom-right Graphite Steel badge (`label = Some("PNG")` for >=32px icons,
/// `None` for bold C-mark corner badge on 16px/24px icons).
fn render_master_folder(size: u32, label: Option<&str>) -> RgbaImage {
    let mut img = RgbaImage::from_pixel(size, size, Rgba([0, 0, 0, 0]));
    let s = size as f32;

    // 1. Folder back plate + top-left tab (warm amber-gold)
    for y in 0..size {
        let py = y as f32 + 0.5;
        for x in 0..size {
            let px = x as f32 + 0.5;
            let d_tab = sd_rounded_box(px, py, 0.07 * s, 0.15 * s, 0.45 * s, 0.42 * s, 0.055 * s);
            let d_back = sd_rounded_box(px, py, 0.07 * s, 0.23 * s, 0.93 * s, 0.84 * s, 0.065 * s);
            let d = d_tab.min(d_back);
            if d < 1.0 {
                let cov = (0.5 - d).clamp(0.0, 1.0);
                let t = ((py - 0.15 * s) / (0.70 * s)).clamp(0.0, 1.0);
                let col = [
                    lerp_u8(236, 198, t),
                    lerp_u8(168, 124, t),
                    lerp_u8(32, 14, t),
                    255,
                ];
                blend(img.get_pixel_mut(x, y), col, cov);
            }
        }
    }

    // 2. Folder front pocket (bright Windows-11 golden gradient + top highlight)
    for y in 0..size {
        let py = y as f32 + 0.5;
        for x in 0..size {
            let px = x as f32 + 0.5;
            let d_shadow = sd_rounded_box(
                px,
                py - 0.015 * s,
                0.065 * s,
                0.31 * s,
                0.935 * s,
                0.86 * s,
                0.068 * s,
            );
            if d_shadow < 4.0 {
                let scov = ((4.0 - d_shadow) / 5.0).clamp(0.0, 1.0) * 0.22;
                blend(img.get_pixel_mut(x, y), [20, 14, 4, 255], scov);
            }
            let d_front =
                sd_rounded_box(px, py, 0.065 * s, 0.30 * s, 0.935 * s, 0.855 * s, 0.065 * s);
            if d_front < 1.0 {
                let cov = (0.5 - d_front).clamp(0.0, 1.0);
                let t = ((py - 0.30 * s) / (0.555 * s)).clamp(0.0, 1.0);
                let mut col = [
                    lerp_u8(255, 243, t),
                    lerp_u8(219, 174, t),
                    lerp_u8(94, 34, t),
                    255,
                ];
                // Top rim specular highlight
                if (py - 0.305 * s).abs() < 0.014 * s {
                    col = [255, 238, 168, 255];
                }
                blend(img.get_pixel_mut(x, y), col, cov);
            }
        }
    }

    // 3. Bottom-right ZeroConverter badge
    let (bx0, by0, bx1, by1, br) = if label.is_some() {
        (0.32 * s, 0.56 * s, 0.97 * s, 0.95 * s, 0.085 * s)
    } else {
        // Larger square squircle for 16px/24px legibility
        (0.42 * s, 0.42 * s, 0.97 * s, 0.97 * s, 0.13 * s)
    };

    for y in 0..size {
        let py = y as f32 + 0.5;
        for x in 0..size {
            let px = x as f32 + 0.5;
            let d_drop = sd_rounded_box(px, py - 0.015 * s, bx0, by0, bx1, by1, br);
            if d_drop < 6.0 {
                let scov = ((6.0 - d_drop) / 6.0).clamp(0.0, 1.0) * 0.42;
                blend(img.get_pixel_mut(x, y), [8, 12, 18, 255], scov);
            }
            let d_badge = sd_rounded_box(px, py, bx0, by0, bx1, by1, br);
            if d_badge < 1.0 {
                let cov = (0.5 - d_badge).clamp(0.0, 1.0);
                // Graphite Steel body + bright cyan-steel border
                let border_w = if label.is_some() {
                    0.022 * s
                } else {
                    0.038 * s
                };
                let col = if d_badge > -border_w {
                    [56, 189, 248, 255]
                } else {
                    [20, 26, 35, 255]
                };
                blend(img.get_pixel_mut(x, y), col, cov);
            }
        }
    }

    // 4. Foreground glyph(s) inside the badge
    if let Some(text) = label {
        draw_bitmap_label(&mut img, text, bx0, by0, bx1, by1);
    } else {
        draw_c_mark(&mut img, bx0, by0, bx1, by1);
    }

    img
}

/// Draws ZeroConverter's geometric `C` mark inside the small-icon corner badge.
fn draw_c_mark(img: &mut RgbaImage, bx0: f32, by0: f32, bx1: f32, by1: f32) {
    let pad_x = (bx1 - bx0) * 0.24;
    let pad_y = (by1 - by0) * 0.22;
    let x0 = bx0 + pad_x;
    let x1 = bx1 - pad_x;
    let y0 = by0 + pad_y;
    let y1 = by1 - pad_y;
    let bar = (x1 - x0) * 0.32;

    let mut fill_rect = |rx0: f32, ry0: f32, rx1: f32, ry1: f32| {
        let min_x = (rx0.floor() as i32).max(0) as u32;
        let max_x = (rx1.ceil() as u32).min(img.width());
        let min_y = (ry0.floor() as i32).max(0) as u32;
        let max_y = (ry1.ceil() as u32).min(img.height());
        for y in min_y..max_y {
            let py = y as f32 + 0.5;
            for x in min_x..max_x {
                let px = x as f32 + 0.5;
                let d = sd_rounded_box(px, py, rx0, ry0, rx1, ry1, 2.5);
                if d < 1.0 {
                    blend(
                        img.get_pixel_mut(x, y),
                        [226, 236, 244, 255],
                        (0.5 - d).clamp(0.0, 1.0),
                    );
                }
            }
        }
    };
    fill_rect(x0, y0, x1, y0 + bar); // top bar
    fill_rect(x0, y1 - bar, x1, y1); // bottom bar
    fill_rect(x0, y0, x0 + bar, y1); // left spine
}

/// Crisp 5x7 pixel-grid uppercase font scaled cleanly into the pill badge.
fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch {
        'A' => [
            0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001,
        ],
        'B' => [
            0b11110, 0b10001, 0b10001, 0b11110, 0b10001, 0b10001, 0b11110,
        ],
        'C' => [
            0b01111, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b01111,
        ],
        'D' => [
            0b11110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b11110,
        ],
        'E' => [
            0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111,
        ],
        'F' => [
            0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000,
        ],
        'G' => [
            0b01111, 0b10000, 0b10000, 0b10011, 0b10001, 0b10001, 0b01110,
        ],
        'H' => [
            0b10001, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001,
        ],
        'I' => [
            0b01110, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110,
        ],
        'J' => [
            0b00111, 0b00010, 0b00010, 0b00010, 0b10010, 0b10010, 0b01100,
        ],
        'K' => [
            0b10001, 0b10010, 0b10100, 0b11000, 0b10100, 0b10010, 0b10001,
        ],
        'L' => [
            0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111,
        ],
        'M' => [
            0b10001, 0b11011, 0b10101, 0b10101, 0b10001, 0b10001, 0b10001,
        ],
        'N' => [
            0b10001, 0b11001, 0b10101, 0b10011, 0b10001, 0b10001, 0b10001,
        ],
        'O' => [
            0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110,
        ],
        'P' => [
            0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000, 0b10000,
        ],
        'Q' => [
            0b01110, 0b10001, 0b10001, 0b10001, 0b10101, 0b10010, 0b01101,
        ],
        'R' => [
            0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001,
        ],
        'S' => [
            0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110,
        ],
        'T' => [
            0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100,
        ],
        'U' => [
            0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110,
        ],
        'V' => [
            0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01010, 0b00100,
        ],
        'W' => [
            0b10001, 0b10001, 0b10001, 0b10101, 0b10101, 0b11011, 0b10001,
        ],
        'X' => [
            0b10001, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001, 0b10001,
        ],
        'Y' => [
            0b10001, 0b10001, 0b01010, 0b00100, 0b00100, 0b00100, 0b00100,
        ],
        'Z' => [
            0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b10000, 0b11111,
        ],
        '0' => [
            0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110,
        ],
        '1' => [
            0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110,
        ],
        '2' => [
            0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111,
        ],
        '3' => [
            0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110,
        ],
        '4' => [
            0b10010, 0b10010, 0b10010, 0b11111, 0b00010, 0b00010, 0b00010,
        ],
        _ => [
            0b11111, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b11111,
        ],
    }
}

fn draw_bitmap_label(img: &mut RgbaImage, text: &str, bx0: f32, by0: f32, bx1: f32, by1: f32) {
    let chars: Vec<char> = text.chars().take(4).collect();
    if chars.is_empty() {
        return;
    }
    let cols = chars.len() * 5 + (chars.len() - 1);
    let avail_w = (bx1 - bx0) * 0.78;
    let avail_h = (by1 - by0) * 0.56;
    let cell = (avail_w / cols as f32).min(avail_h / 7.0);
    let total_w = cols as f32 * cell;
    let total_h = 7.0 * cell;
    let start_x = (bx0 + bx1 - total_w) * 0.5;
    let start_y = (by0 + by1 - total_h) * 0.5;

    for (ci, ch) in chars.iter().enumerate() {
        let rows = glyph_5x7(*ch);
        let gx = start_x + (ci * 6) as f32 * cell;
        for (ry, row_bits) in rows.iter().enumerate() {
            for cx in 0..5 {
                if (row_bits >> (4 - cx)) & 1 == 1 {
                    let rx0 = gx + cx as f32 * cell;
                    let ry0 = start_y + ry as f32 * cell;
                    let rx1 = rx0 + cell * 1.04;
                    let ry1 = ry0 + cell * 1.04;
                    let min_x = (rx0.floor() as i32).max(0) as u32;
                    let max_x = (rx1.ceil() as u32).min(img.width());
                    let min_y = (ry0.floor() as i32).max(0) as u32;
                    let max_y = (ry1.ceil() as u32).min(img.height());
                    for y in min_y..max_y {
                        let py = y as f32 + 0.5;
                        for x in min_x..max_x {
                            let px = x as f32 + 0.5;
                            let d = sd_rounded_box(px, py, rx0, ry0, rx1, ry1, cell * 0.18);
                            if d < 1.0 {
                                blend(
                                    img.get_pixel_mut(x, y),
                                    [241, 247, 252, 255],
                                    (0.5 - d).clamp(0.0, 1.0),
                                );
                            }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(windows)]
mod platform {
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileAttributesW, SetFileAttributesW, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_NORMAL,
        FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_SYSTEM, INVALID_FILE_ATTRIBUTES,
    };
    #[cfg(not(test))]
    use windows_sys::Win32::UI::Shell::{
        SHChangeNotify, SHCNE_CREATE, SHCNE_DELETE, SHCNE_UPDATEDIR, SHCNE_UPDATEITEM, SHCNF_FLUSH,
        SHCNF_FLUSHNOWAIT, SHCNF_PATHW,
    };

    fn wide(p: &Path) -> Vec<u16> {
        p.as_os_str().encode_wide().chain(Some(0)).collect()
    }

    pub fn folder_is_readonly(folder: &Path) -> bool {
        let attrs = unsafe { GetFileAttributesW(wide(folder).as_ptr()) };
        attrs != INVALID_FILE_ATTRIBUTES && attrs & FILE_ATTRIBUTE_READONLY != 0
    }

    pub fn has_badge_attributes(ini: &Path, folder: &Path) -> bool {
        let ini_w = wide(ini);
        let dir_w = wide(folder);
        unsafe {
            let ia = GetFileAttributesW(ini_w.as_ptr());
            let da = GetFileAttributesW(dir_w.as_ptr());
            ia != INVALID_FILE_ATTRIBUTES
                && da != INVALID_FILE_ATTRIBUTES
                && (ia & (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM))
                    == (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM)
                && (da & FILE_ATTRIBUTE_READONLY) != 0
        }
    }

    pub fn unprotect_ini(ini: &Path) {
        let w = wide(ini);
        unsafe {
            let attrs = GetFileAttributesW(w.as_ptr());
            if attrs != INVALID_FILE_ATTRIBUTES {
                let cleared = attrs
                    & !(FILE_ATTRIBUTE_READONLY | FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM);
                SetFileAttributesW(
                    w.as_ptr(),
                    if cleared == 0 {
                        FILE_ATTRIBUTE_NORMAL
                    } else {
                        cleared
                    },
                );
            }
        }
    }

    pub fn protect_ini_and_mark_folder(ini: &Path, folder: &Path) {
        let ini_w = wide(ini);
        let dir_w = wide(folder);
        unsafe {
            let ini_attrs = GetFileAttributesW(ini_w.as_ptr());
            if ini_attrs != INVALID_FILE_ATTRIBUTES {
                SetFileAttributesW(
                    ini_w.as_ptr(),
                    ini_attrs | FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM,
                );
            }
            let dir_attrs = GetFileAttributesW(dir_w.as_ptr());
            if dir_attrs != INVALID_FILE_ATTRIBUTES {
                // On directories, FILE_ATTRIBUTE_READONLY tells Explorer to
                // evaluate desktop.ini without restricting file writes inside.
                SetFileAttributesW(dir_w.as_ptr(), dir_attrs | FILE_ATTRIBUTE_READONLY);
            }
        }
    }

    pub fn clear_folder_mark(folder: &Path) {
        let dir_w = wide(folder);
        unsafe {
            let dir_attrs = GetFileAttributesW(dir_w.as_ptr());
            if dir_attrs != INVALID_FILE_ATTRIBUTES && (dir_attrs & FILE_ATTRIBUTE_READONLY) != 0 {
                let next = dir_attrs & !FILE_ATTRIBUTE_READONLY;
                SetFileAttributesW(
                    dir_w.as_ptr(),
                    if next == 0 {
                        FILE_ATTRIBUTE_NORMAL
                    } else {
                        next
                    },
                );
            }
        }
    }

    #[cfg(not(test))]
    pub fn notify_folder_icon_changed(folder: &Path, flush: bool) {
        let flags = SHCNF_PATHW
            | if flush {
                SHCNF_FLUSH
            } else {
                SHCNF_FLUSHNOWAIT
            };
        let w = wide(folder);
        unsafe {
            SHChangeNotify(
                SHCNE_UPDATEITEM as i32,
                flags,
                w.as_ptr().cast(),
                std::ptr::null(),
            );
            if let Some(parent) = folder.parent().filter(|p| !p.as_os_str().is_empty()) {
                let pw = wide(parent);
                SHChangeNotify(
                    SHCNE_UPDATEDIR as i32,
                    flags,
                    pw.as_ptr().cast(),
                    std::ptr::null(),
                );
            }
        }
    }

    #[cfg(test)]
    pub fn notify_folder_icon_changed(_folder: &Path, _flush: bool) {}

    #[cfg(not(test))]
    pub fn notify_watch_output(final_path: &Path, recycled_input: Option<&Path>) {
        let flags = SHCNF_PATHW | SHCNF_FLUSHNOWAIT;
        unsafe {
            if let Some(old) = recycled_input {
                let ow = wide(old);
                SHChangeNotify(
                    SHCNE_DELETE as i32,
                    flags,
                    ow.as_ptr().cast(),
                    std::ptr::null(),
                );
            }
            let fw = wide(final_path);
            SHChangeNotify(
                SHCNE_CREATE as i32,
                flags,
                fw.as_ptr().cast(),
                std::ptr::null(),
            );
            if let Some(parent) = final_path.parent().filter(|p| !p.as_os_str().is_empty()) {
                let pw = wide(parent);
                SHChangeNotify(
                    SHCNE_UPDATEDIR as i32,
                    flags,
                    pw.as_ptr().cast(),
                    std::ptr::null(),
                );
            }
        }
    }

    #[cfg(test)]
    pub fn notify_watch_output(_final_path: &Path, _recycled_input: Option<&Path>) {}
}

#[cfg(not(windows))]
mod platform {
    use std::path::Path;
    pub fn has_badge_attributes(_ini: &Path, _folder: &Path) -> bool {
        false
    }
    pub fn folder_is_readonly(_folder: &Path) -> bool {
        false
    }
    pub fn unprotect_ini(_ini: &Path) {}
    pub fn protect_ini_and_mark_folder(_ini: &Path, _folder: &Path) {}
    pub fn clear_folder_mark(_folder: &Path) {}
    pub fn notify_folder_icon_changed(_folder: &Path, _flush: bool) {}
    pub fn notify_watch_output(_final_path: &Path, _recycled_input: Option<&Path>) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_valid_multi_size_ico_for_format_labels() {
        let dir = tempfile::tempdir().unwrap();
        let ico_path = ensure_format_ico(dir.path(), "webp").unwrap();
        let bytes = std::fs::read(&ico_path).unwrap();
        assert!(bytes.len() > 2000);
        assert_eq!(&bytes[0..4], &[0, 0, 1, 0], "valid ICONDIR header");
        let count = u16::from_le_bytes([bytes[4], bytes[5]]);
        assert_eq!(count, 6, "16, 24, 32, 48, 64, 256 px entries");
        let first_offset = u32::from_le_bytes(bytes[18..22].try_into().unwrap()) as usize;
        assert_eq!(&bytes[first_offset..first_offset + 8], b"\x89PNG\r\n\x1a\n");
    }

    #[test]
    fn desktop_ini_roundtrip_updates_and_preserves_user_custom_ini() {
        let dir = tempfile::tempdir().unwrap();
        let icons = tempfile::tempdir().unwrap();
        let folder = dir.path().join("WatchMe");
        std::fs::create_dir_all(&folder).unwrap();

        // 1. Apply ZeroConverter badge -> writes UTF-16LE desktop.ini
        let ico_webp = ensure_format_ico(icons.path(), "webp").unwrap();
        assert!(apply_desktop_ini(&folder, &ico_webp, "ZeroConverter: WEBP").unwrap());
        let ini_path = folder.join(DESKTOP_INI);
        assert!(ini_path.is_file());
        let text = decode_ini_text(&std::fs::read(&ini_path).unwrap());
        assert!(text.contains("zc-watch-v1-webp.ico"));
        assert!(text.contains("ZeroConverter: WEBP"));

        // 2. Switch format -> updates icon path to zc-watch-v1-png.ico
        let ico_png = ensure_format_ico(icons.path(), "png").unwrap();
        assert!(apply_desktop_ini(&folder, &ico_png, "ZeroConverter: PNG").unwrap());
        let text2 = decode_ini_text(&std::fs::read(&ini_path).unwrap());
        assert!(text2.contains("zc-watch-v1-png.ico"));

        // 3. Remove badge -> deletes ZeroConverter's desktop.ini cleanly
        assert!(remove_desktop_ini(&folder, false).unwrap());
        assert!(!ini_path.exists());

        // 4. User's own custom desktop.ini is never overwritten or deleted
        std::fs::write(
            &ini_path,
            "[.ShellClassInfo]\r\nIconResource=custom.ico,0\r\n",
        )
        .unwrap();
        assert!(!apply_desktop_ini(&folder, &ico_png, "ZeroConverter: PNG").unwrap());
        assert!(!remove_desktop_ini(&folder, false).unwrap());
        assert!(ini_path.is_file());
    }

    /// Our marker is not enough: a `desktop.ini` the user edited after the
    /// badge (their own icon, an extra section) is neither rewritten nor
    /// deleted.
    #[test]
    fn a_badge_ini_the_user_edited_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let icons = tempfile::tempdir().unwrap();
        let ico = ensure_format_ico(icons.path(), "webp").unwrap();
        let ini_path = dir.path().join(DESKTOP_INI);
        for edited in [
            format!("{MARKER}\r\n[.ShellClassInfo]\r\nIconResource=C:\\Mine\\star.ico,0\r\nInfoTip=x\r\n"),
            format!(
                "{MARKER}\r\n[.ShellClassInfo]\r\nIconResource={},0\r\nInfoTip=x\r\n[ViewState]\r\nMode=4\r\n",
                ico.display()
            ),
        ] {
            std::fs::write(&ini_path, encode_utf16le_bom(&edited)).unwrap();
            assert!(!remove_desktop_ini(dir.path(), false).unwrap());
            assert!(!apply_desktop_ini(dir.path(), &ico, "ZeroConverter: PNG").unwrap());
            assert_eq!(
                decode_ini_text(&std::fs::read(&ini_path).unwrap()),
                edited,
                "the user's file is unchanged"
            );
        }
    }

    /// A folder the user had made read-only keeps that flag after the badge
    /// comes off (it used to be cleared every time); one that was not
    /// read-only is given back without it.
    #[cfg(windows)]
    #[test]
    fn removing_a_badge_restores_the_folders_own_read_only_flag() {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{
            SetFileAttributesW, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_READONLY,
        };
        let dir = tempfile::tempdir().unwrap();
        let icons = tempfile::tempdir().unwrap();
        let ico = ensure_format_ico(icons.path(), "webp").unwrap();

        let ro = dir.path().join("WasReadOnly");
        std::fs::create_dir_all(&ro).unwrap();
        let w: Vec<u16> = ro.as_os_str().encode_wide().chain(Some(0)).collect();
        unsafe {
            SetFileAttributesW(
                w.as_ptr(),
                FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_READONLY,
            )
        };
        assert!(platform::folder_is_readonly(&ro));
        assert!(apply_desktop_ini(&ro, &ico, "ZeroConverter: WEBP").unwrap());
        // Re-applying (a format change) must not forget it either.
        let ico_png = ensure_format_ico(icons.path(), "png").unwrap();
        assert!(apply_desktop_ini(&ro, &ico_png, "ZeroConverter: PNG").unwrap());
        assert!(remove_desktop_ini(&ro, false).unwrap());
        assert!(
            platform::folder_is_readonly(&ro),
            "user's read-only flag kept"
        );

        let plain = dir.path().join("Plain");
        std::fs::create_dir_all(&plain).unwrap();
        assert!(apply_desktop_ini(&plain, &ico, "ZeroConverter: WEBP").unwrap());
        assert!(platform::folder_is_readonly(&plain), "badge needs the flag");
        assert!(remove_desktop_ini(&plain, false).unwrap());
        assert!(!platform::folder_is_readonly(&plain));
    }
}
