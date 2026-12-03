// Bounded ISOBMFF pre-pass for AVIF input, run before avif-parse.
//
// avif-parse reserves memory from the size a box header claims, not from the
// bytes that are really there: a 76-byte file whose `mdat` header claims
// 64 GiB asks for 64 GiB. This pass walks the top-level boxes and the item
// boxes inside `meta`, and refuses any box (or item count) that runs past its
// parent or the end of the file, so avif-parse only ever sees sizes that fit.
//
// It also reads the primary item's properties, which avif-parse does not
// expose: the transforms (`clap` crop, `irot` rotation, `imir` mirror) are
// returned for the decoder to apply, and any other property marked essential
// is refused, since showing the image without it would show it wrong.
use crate::app_error::AppError;
use image::DynamicImage;
use std::io::{Read, Seek, SeekFrom};

/// Largest `meta` box read into memory. Real files carry a few kilobytes of
/// item metadata; the cap only stops a crafted file from forcing a big read.
const MAX_META_BYTES: u64 = 16 * 1024 * 1024;

/// Smallest possible `infe` box: a full box header and nothing else.
const MIN_INFE_BYTES: u64 = 12;

/// Properties the decoder honours, or that change nothing about the pixels it
/// produces. Any other property an `ipma` entry marks essential is refused.
const UNDERSTOOD: &[&[u8; 4]] = &[
    b"av1C", b"ispe", b"pixi", b"colr", b"auxC", b"clap", b"irot", b"imir",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Mirror {
    /// `imir` axis 0: about a vertical axis, so left and right swap.
    LeftRight,
    /// `imir` axis 1: about a horizontal axis, so top and bottom swap.
    TopBottom,
}

/// `clap`: a clean-aperture size and centre offset, as fractions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct CleanAperture {
    width: (u32, u32),
    height: (u32, u32),
    horiz_off: (i32, u32),
    vert_off: (i32, u32),
}

/// A crop rectangle in whole pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Rect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

fn unsupported_crop() -> AppError {
    AppError::Probe(
        "Unsupported AVIF: its clean-aperture crop is not a whole-pixel rectangle inside the image."
            .to_string(),
    )
}

impl CleanAperture {
    fn parse(body: &[u8]) -> Result<Self, AppError> {
        let mut r = Bytes(body);
        let mut v = [0u32; 8];
        for slot in &mut v {
            *slot = r.u32()?;
        }
        // The offsets' numerators are signed, as libavif reads them.
        Ok(Self {
            width: (v[0], v[1]),
            height: (v[2], v[3]),
            horiz_off: (v[4] as i32, v[5]),
            vert_off: (v[6] as i32, v[7]),
        })
    }

    /// The crop inside a `width x height` image (ISO/IEC 14496-12 12.1.4: the
    /// aperture is centred at `(size - 1) / 2 + offset`).
    pub fn rect(&self, width: u32, height: u32) -> Result<Rect, AppError> {
        let (x, w) = Self::axis(self.width, self.horiz_off, width)?;
        let (y, h) = Self::axis(self.height, self.vert_off, height)?;
        Ok(Rect {
            x,
            y,
            width: w,
            height: h,
        })
    }

    /// Start and length of the crop along one axis of `full` pixels.
    fn axis(size: (u32, u32), off: (i32, u32), full: u32) -> Result<(u32, u32), AppError> {
        let (size_n, size_d) = (i128::from(size.0), i128::from(size.1));
        let (off_n, off_d) = (i128::from(off.0), i128::from(off.1));
        if size_d == 0 || off_d == 0 || size_n % size_d != 0 {
            return Err(unsupported_crop());
        }
        let len = size_n / size_d;
        let full = i128::from(full);
        if len <= 0 || len > full {
            return Err(unsupported_crop());
        }
        // start = (full - 1)/2 + off - (len - 1)/2 = off + (full - len)/2
        let num = 2 * off_n + (full - len) * off_d;
        let den = 2 * off_d;
        if num % den != 0 {
            return Err(unsupported_crop());
        }
        let start = num / den;
        if start < 0 || start + len > full {
            return Err(unsupported_crop());
        }
        // Both lie in 0..=full, which came from a u32.
        Ok((start as u32, len as u32))
    }
}

/// What the primary item asks to be done to the decoded picture, applied in
/// the MIAF order: crop, then rotate, then mirror.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct Transforms {
    pub crop: Option<CleanAperture>,
    /// `irot`: quarter turns anti-clockwise, 0 to 3.
    pub quarter_turns: u8,
    pub mirror: Option<Mirror>,
}

impl Transforms {
    /// Size of the image shown for a coded `width x height` picture.
    pub fn output_size(&self, width: u32, height: u32) -> Result<(u32, u32), AppError> {
        let (w, h) = match self.crop {
            Some(clap) => {
                let r = clap.rect(width, height)?;
                (r.width, r.height)
            }
            None => (width, height),
        };
        Ok(if self.quarter_turns % 2 == 1 {
            (h, w)
        } else {
            (w, h)
        })
    }

    pub fn apply(&self, mut img: DynamicImage) -> Result<DynamicImage, AppError> {
        if let Some(clap) = self.crop {
            let r = clap.rect(img.width(), img.height())?;
            if (r.width, r.height) != (img.width(), img.height()) {
                img = img.crop_imm(r.x, r.y, r.width, r.height);
            }
        }
        // `image` rotates clockwise; `irot` counts anti-clockwise.
        img = match self.quarter_turns {
            1 => img.rotate270(),
            2 => img.rotate180(),
            3 => img.rotate90(),
            _ => img,
        };
        Ok(match self.mirror {
            Some(Mirror::LeftRight) => img.fliph(),
            Some(Mirror::TopBottom) => img.flipv(),
            None => img,
        })
    }
}

fn malformed(detail: impl std::fmt::Display) -> AppError {
    AppError::Probe(format!(
        "Malformed AVIF: {detail}. The file is damaged or was not written correctly."
    ))
}

fn io_error(e: std::io::Error) -> AppError {
    AppError::Probe(format!("Failed to read AVIF: {e}"))
}

fn box_name(kind: [u8; 4]) -> String {
    kind.iter()
        .map(|&b| if b.is_ascii_graphic() { b as char } else { '?' })
        .collect()
}

/// Checks a declared box size against the bytes that are really available.
fn check_size(kind: [u8; 4], size: u64, header_len: u64, available: u64) -> Result<(), AppError> {
    if size < header_len {
        return Err(malformed(format_args!(
            "the `{}` box has an invalid size ({size} bytes)",
            box_name(kind)
        )));
    }
    if size > available {
        return Err(malformed(format_args!(
            "the `{}` box claims {size} bytes but only {available} are left",
            box_name(kind)
        )));
    }
    Ok(())
}

/// Big-endian reads over a byte slice that fail instead of panicking.
struct Bytes<'a>(&'a [u8]);

impl<'a> Bytes<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], AppError> {
        if self.0.len() < n {
            return Err(malformed("a box ends in the middle of a field"));
        }
        let (head, rest) = self.0.split_at(n);
        self.0 = rest;
        Ok(head)
    }

    fn u8(&mut self) -> Result<u8, AppError> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, AppError> {
        let b = self.take(2)?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    }

    fn u32(&mut self) -> Result<u32, AppError> {
        let b = self.take(4)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn u64(&mut self) -> Result<u64, AppError> {
        let b = self.take(8)?;
        let mut a = [0u8; 8];
        a.copy_from_slice(b);
        Ok(u64::from_be_bytes(a))
    }

    fn kind(&mut self) -> Result<[u8; 4], AppError> {
        let b = self.take(4)?;
        Ok([b[0], b[1], b[2], b[3]])
    }

    /// Version and flags of a full box.
    fn full_box(&mut self) -> Result<(u8, u32), AppError> {
        let word = self.u32()?;
        Ok(((word >> 24) as u8, word & 0x00FF_FFFF))
    }

    fn remaining(&self) -> u64 {
        self.0.len() as u64
    }
}

struct Child<'a> {
    kind: [u8; 4],
    body: &'a [u8],
}

/// Splits `data` into child boxes, each checked to fit inside `data`.
fn children(data: &[u8]) -> Result<Vec<Child<'_>>, AppError> {
    let mut out = Vec::new();
    let mut rest = Bytes(data);
    while rest.remaining() > 0 {
        let available = rest.remaining();
        let start = rest.0;
        let size32 = rest.u32()?;
        let kind = rest.kind()?;
        let (size, header_len) = match size32 {
            0 => {
                return Err(malformed(format_args!(
                    "the `{}` box has no size",
                    box_name(kind)
                )))
            }
            1 => (rest.u64()?, 16),
            n => (u64::from(n), 8),
        };
        check_size(kind, size, header_len, available)?;
        // Both fit in `data`, which is a slice: the casts cannot truncate.
        let body = &start[header_len as usize..size as usize];
        out.push(Child { kind, body });
        rest = Bytes(&start[size as usize..]);
    }
    Ok(out)
}

/// Walks the file's top-level boxes and the item boxes in `meta`, and returns
/// the primary item's transforms. Leaves the reader at the start of the file.
pub(super) fn inspect<R: Read + Seek>(
    reader: &mut R,
    file_len: u64,
) -> Result<Transforms, AppError> {
    let mut pos = 0u64;
    let mut meta: Option<Vec<u8>> = None;
    // Fewer than 8 trailing bytes cannot hold a box header; avif-parse stops
    // there too.
    while file_len - pos >= 8 {
        let available = file_len - pos;
        reader.seek(SeekFrom::Start(pos)).map_err(io_error)?;
        let mut head = [0u8; 8];
        reader.read_exact(&mut head).map_err(io_error)?;
        let size32 = u32::from_be_bytes([head[0], head[1], head[2], head[3]]);
        let kind = [head[4], head[5], head[6], head[7]];
        let (size, header_len) = match size32 {
            // Size 0: the box runs to the end of the file.
            0 => (available, 8),
            1 => {
                let mut large = [0u8; 8];
                reader.read_exact(&mut large).map_err(|_| {
                    malformed(format_args!(
                        "the `{}` box header is cut short",
                        box_name(kind)
                    ))
                })?;
                (u64::from_be_bytes(large), 16)
            }
            n => (u64::from(n), 8),
        };
        check_size(kind, size, header_len, available)?;
        if &kind == b"meta" && meta.is_none() {
            let len = size - header_len;
            if len > MAX_META_BYTES {
                return Err(malformed(format_args!(
                    "its metadata box is {len} bytes, more than the {MAX_META_BYTES} allowed"
                )));
            }
            // `len` was checked against the file and the cap above.
            let mut body = vec![0u8; len as usize];
            reader.read_exact(&mut body).map_err(io_error)?;
            meta = Some(body);
        }
        pos += size;
    }
    reader.seek(SeekFrom::Start(0)).map_err(io_error)?;
    // A missing or second `meta` box is reported by avif-parse.
    match meta {
        Some(body) => inspect_meta(&body),
        None => Ok(Transforms::default()),
    }
}

fn inspect_meta(meta: &[u8]) -> Result<Transforms, AppError> {
    let mut r = Bytes(meta);
    let (version, _) = r.full_box()?;
    if version != 0 {
        // avif-parse refuses other versions with its own message.
        return Ok(Transforms::default());
    }
    let mut primary = None;
    let mut properties: Vec<Child<'_>> = Vec::new();
    let mut associations: Vec<&[u8]> = Vec::new();
    for child in children(r.0)? {
        match &child.kind {
            b"pitm" => primary = Some(read_pitm(child.body)?),
            b"iinf" => check_iinf(child.body)?,
            b"iloc" => check_iloc(child.body)?,
            b"iref" => {
                let mut r = Bytes(child.body);
                r.full_box()?;
                children(r.0)?;
            }
            b"iprp" => {
                for prop_box in children(child.body)? {
                    match &prop_box.kind {
                        // A later `ipco` replaces an earlier one, as in avif-parse.
                        b"ipco" => properties = children(prop_box.body)?,
                        b"ipma" => associations.push(prop_box.body),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    // A missing `pitm` is reported by avif-parse.
    let Some(primary) = primary else {
        return Ok(Transforms::default());
    };
    let mut transforms = Transforms::default();
    for ipma in associations {
        for (essential, index) in primary_associations(ipma, primary)? {
            // Index 0 means "no property".
            if index == 0 {
                continue;
            }
            let prop = properties.get(usize::from(index) - 1).ok_or_else(|| {
                malformed(format_args!(
                    "an item refers to property {index}, but there are only {}",
                    properties.len()
                ))
            })?;
            match &prop.kind {
                b"clap" => transforms.crop = Some(CleanAperture::parse(prop.body)?),
                b"irot" => transforms.quarter_turns = Bytes(prop.body).u8()? & 0b11,
                b"imir" => {
                    transforms.mirror = Some(if Bytes(prop.body).u8()? & 1 == 0 {
                        Mirror::LeftRight
                    } else {
                        Mirror::TopBottom
                    })
                }
                kind if essential && !UNDERSTOOD.contains(&kind) => {
                    return Err(AppError::Probe(format!(
                        "Unsupported AVIF: the image needs its `{}` property, which ZeroConverter cannot apply.",
                        box_name(*kind)
                    )));
                }
                _ => {}
            }
        }
    }
    Ok(transforms)
}

fn read_pitm(body: &[u8]) -> Result<u32, AppError> {
    let mut r = Bytes(body);
    let (version, _) = r.full_box()?;
    if version == 0 {
        Ok(u32::from(r.u16()?))
    } else {
        r.u32()
    }
}

/// The `(essential, property index)` pairs an `ipma` box gives `item`.
fn primary_associations(body: &[u8], item: u32) -> Result<Vec<(bool, u16)>, AppError> {
    let mut r = Bytes(body);
    let (version, flags) = r.full_box()?;
    let entries = r.u32()?;
    let mut out = Vec::new();
    // Every entry reads at least three bytes, so a false count runs out of
    // data and fails instead of looping on.
    for _ in 0..entries {
        let id = if version < 1 {
            u32::from(r.u16()?)
        } else {
            r.u32()?
        };
        let count = r.u8()?;
        for _ in 0..count {
            let (essential, index) = if flags & 1 == 1 {
                let v = r.u16()?;
                (v & 0x8000 != 0, v & 0x7FFF)
            } else {
                let v = r.u8()?;
                (v & 0x80 != 0, u16::from(v & 0x7F))
            };
            if id == item {
                out.push((essential, index));
            }
        }
    }
    Ok(out)
}

/// avif-parse reserves room for `entry_count` entries before reading them.
fn check_iinf(body: &[u8]) -> Result<(), AppError> {
    let mut r = Bytes(body);
    let (version, _) = r.full_box()?;
    let count = match version {
        0 => u64::from(r.u16()?),
        1 => u64::from(r.u32()?),
        _ => return Ok(()),
    };
    if count.saturating_mul(MIN_INFE_BYTES) > r.remaining() {
        return Err(malformed(format_args!(
            "the item list claims {count} items but has room for fewer"
        )));
    }
    children(r.0)?;
    Ok(())
}

/// avif-parse reserves room for `item_count` locations before reading them.
fn check_iloc(body: &[u8]) -> Result<(), AppError> {
    let mut r = Bytes(body);
    let (version, _) = r.full_box()?;
    if version > 2 {
        return Ok(());
    }
    let sizes = r.u16()?;
    let base_offset_size = u64::from((sizes >> 4) & 0xF);
    let count = if version < 2 {
        u64::from(r.u16()?)
    } else {
        u64::from(r.u32()?)
    };
    // item_ID, construction_method (v1/v2), data_reference_index,
    // base_offset and extent_count: the fewest bytes one item can take.
    let id_len = if version < 2 { 2 } else { 4 };
    let method_len = if version == 0 { 0 } else { 2 };
    let min_item = id_len + method_len + 2 + base_offset_size + 2;
    if count.saturating_mul(min_item) > r.remaining() {
        return Err(malformed(format_args!(
            "the item location list claims {count} items but has room for fewer"
        )));
    }
    Ok(())
}
