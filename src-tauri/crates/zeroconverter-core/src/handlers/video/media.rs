//! What is inside a media file, as reported by `ffprobe -show_streams`.
use std::path::Path;

use serde_json::Value;

use super::ffmpeg::{self, Ffmpeg};
use crate::app_error::AppError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Kind {
    Video,
    Audio,
    Subtitle,
    #[default]
    Other,
}

#[derive(Debug, Clone, Default)]
pub struct Stream {
    pub index: u32,
    pub kind: Kind,
    pub codec: String,
    pub width: u32,
    pub height: u32,
    pub pix_fmt: String,
    /// Display-matrix / `rotate` tag rotation in degrees.
    pub rotation: i32,
    pub channels: u32,
    /// Audio sample depth when the file states one (0 = unknown).
    pub bits: u32,
    pub bit_rate: Option<u64>,
    pub fps: Option<f64>,
    /// Cover art stored as a video stream.
    pub attached_pic: bool,
    /// Length in seconds, when ffprobe reports one: the stream's own
    /// `duration`, or Matroska's `DURATION` tag.
    pub duration: Option<f64>,
}

impl Stream {
    /// Size as displayed, after the rotation metadata is applied.
    pub fn display_size(&self) -> (u32, u32) {
        if self.rotation.rem_euclid(180) == 90 {
            (self.height, self.width)
        } else {
            (self.width, self.height)
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct MediaInfo {
    pub duration: Option<f64>,
    pub bit_rate: Option<u64>,
    /// ffprobe's `format_name`, e.g. `mov,mp4,m4a,3gp,3g2,mj2` or `aac`.
    pub format_name: String,
    pub streams: Vec<Stream>,
}

/// Raw, elementary streams: no index and no length in a header, so ffprobe
/// estimates their lengths from the bitrate of the first frames ("Estimating
/// duration from bitrate"). For variable bitrate that can be far off.
#[rustfmt::skip]
const ESTIMATED_LENGTH: &[&str] = &[
    "aac", "mp3", "ac3", "eac3", "dts", "truehd", "mlp", "amr", "amrnb", "amrwb", "loas",
    "latm", "h261", "h263", "h264", "hevc", "vvc", "m4v", "mpegvideo", "cavsvideo", "vc1",
    "mjpeg", "obu",
];

impl MediaInfo {
    pub fn of(&self, kind: Kind) -> impl Iterator<Item = &Stream> {
        self.streams
            .iter()
            .filter(move |s| s.kind == kind && !s.attached_pic)
    }

    pub fn primary_video(&self) -> Option<&Stream> {
        self.of(Kind::Video).next()
    }

    /// True when ffprobe only estimates this file's lengths (a raw stream
    /// such as ADTS AAC or MP3), so they must not be relied on.
    pub fn lengths_are_estimates(&self) -> bool {
        self.format_name
            .split(',')
            .any(|name| ESTIMATED_LENGTH.contains(&name.trim()))
    }

    /// How long the `kept` streams of this file last, from what the file
    /// states rather than an estimate: the longest one with its own length;
    /// the container's length only when the file holds nothing else (a
    /// container length counts every track, subtitles and data included).
    /// `None` when that is unknown or estimated.
    pub fn measured_length(&self, kept: &[&Stream]) -> Option<f64> {
        if self.lengths_are_estimates() || kept.is_empty() {
            return None;
        }
        longest(kept.iter().copied()).or_else(|| {
            let only_kept = self
                .streams
                .iter()
                .all(|s| kept.iter().any(|k| k.index == s.index));
            self.duration
                .filter(|d| only_kept && d.is_finite() && *d > 0.0)
        })
    }
}

/// The longest of these streams' reported lengths; `None` when none says.
pub fn longest<'a>(streams: impl IntoIterator<Item = &'a Stream>) -> Option<f64> {
    streams
        .into_iter()
        .filter_map(|s| s.duration)
        .fold(None, |most: Option<f64>, d| {
            Some(most.map_or(d, |m| m.max(d)))
        })
}

/// `HH:MM:SS.fraction`, the form of Matroska's `DURATION` tag.
fn clock(v: &Value) -> Option<f64> {
    let mut parts = v.as_str()?.trim().split(':');
    let (h, m, s) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() {
        return None;
    }
    let (h, m, s): (f64, f64, f64) = (h.parse().ok()?, m.parse().ok()?, s.parse().ok()?);
    let total = h * 3600.0 + m * 60.0 + s;
    (total.is_finite() && total >= 0.0).then_some(total)
}

/// A stream's length: `duration`, else a `DURATION` tag (any case, also
/// `DURATION-eng` as some muxers write it).
fn stream_duration(s: &Value) -> Option<f64> {
    num(&s["duration"])
        .filter(|d| d.is_finite() && *d > 0.0)
        .or_else(|| {
            s["tags"].as_object()?.iter().find_map(|(key, value)| {
                key.to_ascii_uppercase()
                    .starts_with("DURATION")
                    .then(|| clock(value))
                    .flatten()
            })
        })
        .filter(|d| *d > 0.0)
}

fn num(v: &Value) -> Option<f64> {
    v.as_f64()
        .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
}

fn fraction(v: &Value) -> Option<f64> {
    let (n, d) = v.as_str()?.split_once('/')?;
    let (n, d): (f64, f64) = (n.parse().ok()?, d.parse().ok()?);
    (d > 0.0 && n > 0.0).then_some(n / d)
}

pub fn parse(json: &str) -> Result<MediaInfo, AppError> {
    let root: Value =
        serde_json::from_str(json).map_err(|e| AppError::Probe(format!("ffprobe output: {e}")))?;
    let mut info = MediaInfo {
        duration: root["format"]["duration"]
            .as_str()
            .and_then(|s| s.parse().ok()),
        bit_rate: num(&root["format"]["bit_rate"]).map(|b| b as u64),
        format_name: root["format"]["format_name"]
            .as_str()
            .unwrap_or("")
            .to_string(),
        streams: Vec::new(),
    };
    for s in root["streams"].as_array().into_iter().flatten() {
        let kind = match s["codec_type"].as_str() {
            Some("video") => Kind::Video,
            Some("audio") => Kind::Audio,
            Some("subtitle") => Kind::Subtitle,
            _ => Kind::Other,
        };
        let rotation = s["side_data_list"]
            .as_array()
            .into_iter()
            .flatten()
            .find_map(|d| num(&d["rotation"]))
            .or_else(|| num(&s["tags"]["rotate"]))
            .map(|r| r.round() as i32)
            .unwrap_or(0);
        info.streams.push(Stream {
            index: s["index"].as_u64().unwrap_or(0) as u32,
            kind,
            codec: s["codec_name"].as_str().unwrap_or("").to_string(),
            width: s["width"].as_u64().unwrap_or(0) as u32,
            height: s["height"].as_u64().unwrap_or(0) as u32,
            pix_fmt: s["pix_fmt"].as_str().unwrap_or("").to_string(),
            rotation,
            channels: s["channels"].as_u64().unwrap_or(0) as u32,
            bits: num(&s["bits_per_raw_sample"])
                .into_iter()
                .chain(num(&s["bits_per_sample"]))
                .fold(0.0, f64::max) as u32,
            bit_rate: num(&s["bit_rate"]).map(|b| b as u64),
            fps: fraction(&s["avg_frame_rate"]).or_else(|| fraction(&s["r_frame_rate"])),
            attached_pic: s["disposition"]["attached_pic"].as_i64() == Some(1),
            duration: stream_duration(s),
        });
        if info.duration.is_none() {
            info.duration = num(&s["duration"]);
        }
    }
    Ok(info)
}

const PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
const PROBE_MAX_BYTES: usize = 4 * 1024 * 1024;

pub fn probe(ff: &Ffmpeg, path: &Path) -> Result<MediaInfo, AppError> {
    let mut cmd = ffmpeg::command(&ff.ffprobe);
    cmd.args([
        "-v",
        "error",
        "-print_format",
        "json",
        "-show_format",
        "-show_streams",
        // `-i` so a file named `-something` is never read as an option.
        "-i",
    ])
    .arg(path);
    // Reading headers takes well under a second; a file that keeps ffprobe
    // busy for half a minute or prints megabytes of streams is not media we
    // can convert.
    let out = ffmpeg::output_limited(cmd, PROBE_TIMEOUT, PROBE_MAX_BYTES).map_err(|e| {
        AppError::Probe(format!("This file could not be read as media: ffprobe {e}"))
    })?;
    if out.stdout.len() >= PROBE_MAX_BYTES {
        return Err(AppError::Probe(
            "This file could not be read as media: too many streams".to_string(),
        ));
    }
    if !out.status.success() {
        let why = String::from_utf8_lossy(&out.stderr);
        return Err(AppError::Probe(format!(
            "This file could not be read as media: {}",
            why.trim().lines().last().unwrap_or("unknown error")
        )));
    }
    parse(&String::from_utf8_lossy(&out.stdout))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs only where FFmpeg is installed: the bounded runner still reads a
    /// real ffprobe answer.
    #[test]
    fn real_ffprobe_reads_a_clip() {
        let Some(ff) = ffmpeg::locate() else { return };
        let dir = tempfile::tempdir().unwrap();
        let clip = dir.path().join("clip.mp4");
        let made = ffmpeg::command(&ff.ffmpeg)
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc=size=64x48:duration=1",
            ])
            .arg(&clip)
            .status()
            .unwrap();
        assert!(made.success());
        let info = probe(&ff, &clip).unwrap();
        assert!(info.duration.unwrap_or(0.0) > 0.5);
        assert!(!info.streams.is_empty());
    }

    const PHONE: &str = r#"{"streams":[
      {"index":0,"codec_type":"video","codec_name":"h264","width":1920,"height":1080,
       "pix_fmt":"yuv420p","avg_frame_rate":"30000/1001","disposition":{"attached_pic":0},
       "side_data_list":[{"side_data_type":"Display Matrix","rotation":-90}]},
      {"index":1,"codec_type":"audio","codec_name":"aac","channels":2,"bit_rate":"128000"},
      {"index":2,"codec_type":"video","codec_name":"mjpeg","width":300,"height":300,
       "disposition":{"attached_pic":1}},
      {"index":3,"codec_type":"data","codec_name":"tmcd"}],
      "format":{"duration":"12.5","bit_rate":"4000000"}}"#;

    #[test]
    fn parses_phone_clip_with_rotation_and_cover_art() {
        let info = parse(PHONE).unwrap();
        assert_eq!(info.duration, Some(12.5));
        assert_eq!(info.streams.len(), 4);
        let v = info.primary_video().unwrap();
        assert_eq!((v.width, v.height, v.rotation), (1920, 1080, -90));
        assert_eq!(v.display_size(), (1080, 1920));
        assert!((v.fps.unwrap() - 29.97).abs() < 0.01);
        assert_eq!(info.of(Kind::Video).count(), 1, "cover art is not video");
        assert_eq!(info.of(Kind::Audio).next().unwrap().channels, 2);
        assert_eq!(info.streams[3].kind, Kind::Other);
    }

    #[test]
    fn rotate_tag_is_read_when_there_is_no_side_data() {
        let info = parse(
            r#"{"streams":[{"index":0,"codec_type":"video","codec_name":"h264","width":4,"height":2,"tags":{"rotate":"270"}}],"format":{}}"#,
        )
        .unwrap();
        assert_eq!(info.streams[0].display_size(), (2, 4));
    }

    #[test]
    fn stream_lengths_come_from_duration_or_the_matroska_tag() {
        let info = parse(
            r#"{"streams":[
              {"index":0,"codec_type":"video","duration":"3.000000"},
              {"index":1,"codec_type":"audio","duration":"N/A","tags":{"DURATION":"00:00:03.623000000"}},
              {"index":2,"codec_type":"subtitle","tags":{"DURATION-eng":"00:01:10.5"}},
              {"index":3,"codec_type":"data","tags":{"DURATION":"nonsense"}}],
              "format":{"duration":"70.5"}}"#,
        )
        .unwrap();
        let d: Vec<Option<f64>> = info.streams.iter().map(|s| s.duration).collect();
        assert_eq!(d[0], Some(3.0));
        assert!((d[1].unwrap() - 3.623).abs() < 1e-9);
        assert_eq!(d[2], Some(70.5));
        assert_eq!(d[3], None);
        assert_eq!(longest(&info.streams[..2]), Some(3.623));
        assert_eq!(longest(&info.streams[3..]), None);
    }

    #[test]
    fn measured_lengths_skip_estimates_and_lengths_that_count_other_tracks() {
        let raw = parse(
            r#"{"streams":[{"index":0,"codec_type":"audio","codec_name":"aac","duration":"206.07"}],
              "format":{"format_name":"aac","duration":"206.07"}}"#,
        )
        .unwrap();
        assert!(raw.lengths_are_estimates());
        assert_eq!(raw.measured_length(&[&raw.streams[0]]), None);

        // No stream states a length: the container's counts only when the
        // file holds nothing but the kept streams.
        let mkv = parse(
            r#"{"streams":[
              {"index":0,"codec_type":"video","codec_name":"mpeg4"},
              {"index":1,"codec_type":"audio","codec_name":"aac"},
              {"index":2,"codec_type":"subtitle","codec_name":"subrip","duration":"10.0"}],
              "format":{"format_name":"matroska,webm","duration":"10.0"}}"#,
        )
        .unwrap();
        assert!(!mkv.lengths_are_estimates());
        assert_eq!(
            mkv.measured_length(&[&mkv.streams[0], &mkv.streams[1]]),
            None
        );
        let all: Vec<&Stream> = mkv.streams.iter().collect();
        assert_eq!(mkv.measured_length(&all), Some(10.0));
        assert_eq!(mkv.measured_length(&[]), None);
    }

    #[test]
    fn garbage_is_a_probe_error() {
        assert!(matches!(parse("nope"), Err(AppError::Probe(_))));
    }
}
