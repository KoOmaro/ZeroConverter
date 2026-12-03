//! Decides, stream by stream, what goes into the output container untouched
//! (`-c copy`, the fast path) and what has to be re-encoded. Pure functions:
//! no process is started here, so every rule is unit-tested.
use super::formats::{AudioTarget, Container};
use super::media::{Kind, MediaInfo, Stream};
use crate::handlers::audio::shape::AudioOptions;

pub const VP9: &str = "libvpx-vp9";

fn video_fits(c: Container, codec: &str) -> bool {
    match c {
        Container::Mp4 => matches!(
            codec,
            "h264" | "hevc" | "av1" | "mpeg4" | "mpeg2video" | "vp9"
        ),
        Container::Mov => matches!(
            codec,
            "h264" | "hevc" | "mpeg4" | "mpeg2video" | "prores" | "mjpeg" | "dnxhd" | "rawvideo"
        ),
        Container::Mkv => codec != "gif",
        Container::Webm => matches!(codec, "vp8" | "vp9" | "av1"),
    }
}

fn audio_fits(c: Container, codec: &str) -> bool {
    match c {
        Container::Mp4 => matches!(codec, "aac" | "mp3" | "ac3" | "eac3" | "alac" | "opus"),
        Container::Mov => {
            matches!(codec, "aac" | "mp3" | "ac3" | "eac3" | "alac") || codec.starts_with("pcm_")
        }
        Container::Mkv => true,
        Container::Webm => matches!(codec, "opus" | "vorbis"),
    }
}

#[derive(Debug, PartialEq, Eq)]
enum SubAction {
    Copy,
    Convert(&'static str),
    Drop,
}

fn is_text_sub(codec: &str) -> bool {
    matches!(
        codec,
        "subrip" | "srt" | "ass" | "ssa" | "webvtt" | "mov_text" | "text"
    )
}

fn sub_action(c: Container, codec: &str) -> SubAction {
    match c {
        Container::Mkv => match codec {
            "subrip" | "srt" | "ass" | "ssa" | "webvtt" | "hdmv_pgs_subtitle" | "dvd_subtitle"
            | "dvb_subtitle" => SubAction::Copy,
            "mov_text" | "text" => SubAction::Convert("srt"),
            _ => SubAction::Drop,
        },
        Container::Mp4 | Container::Mov => match codec {
            "mov_text" => SubAction::Copy,
            c if is_text_sub(c) => SubAction::Convert("mov_text"),
            _ => SubAction::Drop,
        },
        Container::Webm => match codec {
            "webvtt" => SubAction::Copy,
            c if is_text_sub(c) => SubAction::Convert("webvtt"),
            _ => SubAction::Drop,
        },
    }
}

/// The height to scale the video down to: `max_height` rounded down to an
/// even number, when the video (as displayed) is taller. Never scales up.
pub fn shrink_to(v: &Stream, max_height: Option<u32>) -> Option<u32> {
    let (_, h) = v.display_size();
    max_height.map(|m| m - m % 2).filter(|m| *m > 0 && h > *m)
}

/// True when the primary video stream cannot be copied into `target` (or
/// must be scaled down), so an H.264 encoder must be found. (WebM uses VP9,
/// which is always `libvpx`.)
pub fn needs_h264(target: Container, media: &MediaInfo, max_height: Option<u32>) -> bool {
    target != Container::Webm
        && media
            .primary_video()
            .is_some_and(|v| !video_fits(target, &v.codec) || shrink_to(v, max_height).is_some())
}

#[derive(Debug, Default)]
pub struct ContainerPlan {
    /// Output-side arguments, to follow `-i <input>`.
    pub args: Vec<String>,
    pub video_encoder: Option<String>,
    pub audio_reencoded: u32,
    pub subs_converted: u32,
    /// The subtitle codec converted tracks are written as (one per target).
    pub subs_converted_to: Option<&'static str>,
    /// Human-readable list of what could not be carried over.
    pub dropped: Vec<String>,
}

impl ContainerPlan {
    /// Every stream goes over as it is, subtitles included.
    pub fn is_pure_copy(&self) -> bool {
        self.copies_picture_and_sound() && self.subs_converted == 0
    }

    /// Video and audio are copied (subtitles may still be converted, which
    /// is quick): what the progress label says.
    pub fn copies_picture_and_sound(&self) -> bool {
        self.video_encoder.is_none() && self.audio_reencoded == 0
    }
}

/// Target bitrate for a hardware/MF/OpenH264 encode, which have no CRF mode.
/// Bits per pixel per frame scales with quality, capped at the source bitrate.
/// `height`: the output height when the video is scaled down.
pub fn h264_bitrate(v: &Stream, media: &MediaInfo, quality: u8, height: Option<u32>) -> u64 {
    let (w, h) = match (v.display_size(), height) {
        ((w, h), Some(to)) if h > 0 => ((u64::from(w) * u64::from(to) / u64::from(h)) as u32, to),
        (size, _) => size,
    };
    let q = f64::from(quality.clamp(1, 100)) / 100.0;
    let bpp = 0.03 + 0.10 * q;
    let fps = v.fps.unwrap_or(30.0).clamp(1.0, 120.0);
    let wanted = f64::from(w) * f64::from(h) * fps * bpp;
    let source = v.bit_rate.or(media.bit_rate).map(|b| b as f64);
    let capped = match source {
        Some(s) if s > 1_000_000.0 => wanted.min(s),
        _ => wanted,
    };
    capped.clamp(500_000.0, 80_000_000.0) as u64
}

fn vp9_crf(quality: u8) -> u32 {
    (50.0 - f64::from(quality.clamp(1, 100)) * 0.2).round() as u32
}

fn h264_args(encoder: &str, out: usize, bitrate: u64) -> Vec<String> {
    let mut a = vec![format!("-c:v:{out}"), encoder.to_string()];
    let b = bitrate.to_string();
    let bufsize = (bitrate * 2).to_string();
    let maxrate = (bitrate * 3 / 2).to_string();
    a.extend(
        [format!("-b:v:{out}"), b]
            .into_iter()
            .chain([format!("-maxrate:v:{out}"), maxrate])
            .chain([format!("-bufsize:v:{out}"), bufsize]),
    );
    match encoder {
        "h264_nvenc" => a.extend(["-preset", "p5", "-rc", "vbr"].map(String::from)),
        "h264_qsv" => a.extend(["-preset", "medium"].map(String::from)),
        "h264_amf" => a.extend(["-quality", "balanced", "-rc", "vbr_peak"].map(String::from)),
        _ => {}
    }
    a.extend([format!("-pix_fmt:v:{out}"), "yuv420p".into()]);
    a
}

fn vp9_args(out: usize, quality: u8) -> Vec<String> {
    let mut a = vec![
        format!("-c:v:{out}"),
        VP9.to_string(),
        format!("-b:v:{out}"),
        "0".into(),
        format!("-crf:v:{out}"),
        vp9_crf(quality).to_string(),
    ];
    a.extend(
        [
            "-deadline",
            "good",
            "-cpu-used",
            "4",
            "-row-mt",
            "1",
            "-tile-columns",
            "2",
        ]
        .map(String::from),
    );
    a.extend([format!("-pix_fmt:v:{out}"), "yuv420p".into()]);
    a
}

/// `h264_encoder` is the encoder to use if the video must be re-encoded for
/// MP4/MOV/MKV (ignored otherwise). `max_height` scales a taller video down,
/// which means a re-encode even where the stream could be copied.
pub fn plan_container(
    target: Container,
    media: &MediaInfo,
    h264_encoder: Option<&str>,
    quality: u8,
    max_height: Option<u32>,
) -> ContainerPlan {
    let mut plan = ContainerPlan::default();
    let mut maps: Vec<String> = Vec::new();
    let mut codec_args: Vec<String> = Vec::new();

    // ── video: first real video stream only (cover art and extras are dropped)
    if let Some(v) = media.primary_video() {
        maps.extend(["-map".into(), format!("0:{}", v.index)]);
        let shrink = shrink_to(v, max_height);
        if video_fits(target, &v.codec) && shrink.is_none() {
            codec_args.extend(["-c:v:0".into(), "copy".into()]);
            if v.codec == "hevc" && matches!(target, Container::Mp4 | Container::Mov) {
                codec_args.extend(["-tag:v:0".into(), "hvc1".into()]);
            }
        } else if target == Container::Webm {
            codec_args.extend(vp9_args(0, quality));
            plan.video_encoder = Some(VP9.into());
        } else {
            let enc = h264_encoder.unwrap_or("h264_mf");
            codec_args.extend(h264_args(enc, 0, h264_bitrate(v, media, quality, shrink)));
            plan.video_encoder = Some(enc.to_string());
        }
        let (dw, dh) = v.display_size();
        const H264_MIN_SIDE: u32 = 64;
        if let Some(to) = shrink {
            // -2: the width that keeps the aspect ratio, rounded to even.
            codec_args.extend(["-filter:v:0".into(), format!("scale=-2:{to}")]);
        } else if plan.video_encoder.is_some()
            && target != Container::Webm
            && dw > 0
            && dh > 0
            && (dw < H264_MIN_SIDE || dh < H264_MIN_SIDE)
        {
            // Hardware and Media Foundation H.264 encoders reject frames below
            // 64x64 (common in emoji/sprite GIFs); scale proportionally with
            // nearest-neighbor to keep pixel edges sharp. A side still short
            // after the capped scale is padded, centred, instead.
            codec_args.extend(["-filter:v:0".into(), small_frame_filter(dw, dh)]);
        } else if plan.video_encoder.is_some() && (dw % 2 == 1 || dh % 2 == 1) {
            codec_args.extend([
                "-filter:v:0".into(),
                "scale=trunc(iw/2)*2:trunc(ih/2)*2".into(),
            ]);
        }
    }
    let extra_video = media.of(Kind::Video).count().saturating_sub(1)
        + media.streams.iter().filter(|s| s.attached_pic).count();
    if extra_video > 0 {
        plan.dropped
            .push(format!("{extra_video} extra video/cover stream(s)"));
    }

    // ── audio: every track, copied unless the container cannot hold it
    for (n, a) in media.of(Kind::Audio).enumerate() {
        maps.extend(["-map".into(), format!("0:{}", a.index)]);
        if audio_fits(target, &a.codec) {
            codec_args.extend([format!("-c:a:{n}"), "copy".into()]);
        } else {
            plan.audio_reencoded += 1;
            if target == Container::Webm {
                codec_args.extend([format!("-c:a:{n}"), "libopus".into()]);
                codec_args.extend([format!("-b:a:{n}"), "128k".into()]);
            } else {
                let rate = if a.channels > 2 { "384k" } else { "192k" };
                codec_args.extend([format!("-c:a:{n}"), "aac".into()]);
                codec_args.extend([format!("-b:a:{n}"), rate.into()]);
            }
        }
    }

    // ── subtitles
    let mut sub_out = 0;
    for s in media.of(Kind::Subtitle) {
        match sub_action(target, &s.codec) {
            SubAction::Copy => {
                maps.extend(["-map".into(), format!("0:{}", s.index)]);
                codec_args.extend([format!("-c:s:{sub_out}"), "copy".into()]);
                sub_out += 1;
            }
            SubAction::Convert(to) => {
                maps.extend(["-map".into(), format!("0:{}", s.index)]);
                codec_args.extend([format!("-c:s:{sub_out}"), to.into()]);
                plan.subs_converted += 1;
                plan.subs_converted_to = Some(to);
                sub_out += 1;
            }
            SubAction::Drop => plan.dropped.push(format!("{} subtitles", s.codec)),
        }
    }
    let others = media
        .streams
        .iter()
        .filter(|s| s.kind == Kind::Other)
        .count();
    if others > 0 {
        plan.dropped
            .push(format!("{others} data/attachment stream(s)"));
    }

    plan.args = maps;
    plan.args.extend(codec_args);
    plan.args
        .extend(["-map_metadata", "0", "-map_chapters", "0"].map(String::from));
    if matches!(target, Container::Mp4 | Container::Mov) {
        plan.args
            .extend(["-movflags", "+faststart"].map(String::from));
    }
    plan
}

/// `-ar` and `-ac 1` for the sample rate and mono asked for, if any.
/// Filter that brings a frame with a side under 64 up to at least 64x64:
/// a whole-number nearest-neighbour upscale whose long side stays within
/// 4096 (encoders refuse very long frames: a 4x600 GIF scaled to 64x9600
/// failed), then centred padding for whatever is still short.
fn small_frame_filter(w: u32, h: u32) -> String {
    const MIN_SIDE: u32 = 64;
    const MAX_UPSCALED_SIDE: u32 = 4096;
    let factor = MIN_SIDE
        .div_ceil(w.min(h).max(1))
        .min(MAX_UPSCALED_SIDE / w.max(h).max(1))
        .max(1);
    let (sw, sh) = (w * factor, h * factor);
    let even = |v: u32| v.div_ceil(2) * 2;
    if sw >= MIN_SIDE && sh >= MIN_SIDE {
        format!("scale={}:{}:flags=neighbor", even(sw), even(sh))
    } else {
        let (pw, ph) = (even(sw.max(MIN_SIDE)), even(sh.max(MIN_SIDE)));
        format!("scale={sw}:{sh}:flags=neighbor,pad={pw}:{ph}:(ow-iw)/2:(oh-ih)/2")
    }
}

fn audio_shape_args(options: &AudioOptions) -> Vec<String> {
    let mut a = Vec::new();
    if let Some(rate) = options.sample_rate {
        a.extend(["-ar".to_owned(), rate.to_string()]);
    }
    if options.channels == Some(1) {
        a.extend(["-ac", "1"].map(String::from));
    }
    a
}

/// AAC bitrate when nothing is asked for and the audio has to be encoded.
pub const AAC_DEFAULT_KBPS: u32 = 192;

/// Output-side arguments for audio FFmpeg writes itself (M4A, AAC). `None`
/// means "decode to PCM and let the pure-Rust audio encoder finish" (the
/// caller writes a temporary WAV). AAC audio is copied as it is unless a
/// bitrate, sample rate or mono is asked for.
pub fn plan_audio_direct(
    target: AudioTarget,
    media: &MediaInfo,
    options: &AudioOptions,
) -> Option<Vec<String>> {
    let first = media.of(Kind::Audio).next()?;
    let reshape = options.bitrate_kbps.is_some()
        || options.sample_rate.is_some()
        || options.channels.is_some();
    let copy = first.codec == "aac" && !reshape;
    let mut a: Vec<String> = ["-vn", "-sn", "-dn", "-map"].map(String::from).to_vec();
    a.push(format!("0:{}", first.index));
    match target {
        AudioTarget::M4a | AudioTarget::Aac => {
            if copy {
                a.extend(["-c:a", "copy"].map(String::from));
            } else {
                let kbps = options.bitrate_kbps.unwrap_or(AAC_DEFAULT_KBPS);
                a.extend([
                    "-c:a".to_owned(),
                    "aac".to_owned(),
                    "-b:a".to_owned(),
                    format!("{kbps}k"),
                ]);
                a.extend(audio_shape_args(options));
            }
            a.extend(
                [
                    "-f",
                    if target == AudioTarget::M4a {
                        "ipod"
                    } else {
                        "adts"
                    },
                ]
                .map(String::from),
            );
            Some(a)
        }
        _ => None,
    }
}

/// Arguments for decoding the first audio track to a PCM WAV, the input of
/// the existing audio encoders (and WAV itself): 16-bit, or 24-bit for a
/// lossless target when the source is deeper than 16 bits. When WAV is the
/// target, the sample rate and mono asked for are applied here; the other
/// targets apply them in their encoder.
pub fn plan_audio_wav(
    target: AudioTarget,
    media: &MediaInfo,
    options: &AudioOptions,
) -> Option<Vec<String>> {
    let first = media.of(Kind::Audio).next()?;
    let mut a: Vec<String> = ["-vn", "-sn", "-dn", "-map"].map(String::from).to_vec();
    a.push(format!("0:{}", first.index));
    // The MP3 and Opus encoders take at most two channels.
    if matches!(target, AudioTarget::Mp3 | AudioTarget::Opus) && first.channels > 2 {
        a.extend(["-ac", "2"].map(String::from));
    }
    // The pure-Rust Opus encoder has no resampler: it needs 48 kHz input.
    if target == AudioTarget::Opus {
        a.extend(["-ar", "48000"].map(String::from));
    }
    if target == AudioTarget::Wav {
        a.extend(audio_shape_args(options));
    }
    let lossless = matches!(
        target,
        AudioTarget::Wav | AudioTarget::Flac | AudioTarget::Aiff
    );
    let codec = if lossless && first.bits > 16 {
        "pcm_s24le"
    } else {
        "pcm_s16le"
    };
    a.extend(["-c:a", codec, "-f", "wav"].map(String::from));
    Some(a)
}

/// Common GIF filter chain: 15 fps, at most 480 px wide, rotation applied.
pub const GIF_BASE: &str = "fps=15,scale='min(480,iw)':-1:flags=lanczos";
/// Refuse absurd GIFs: they are enormous and rarely what was meant.
pub const GIF_MAX_SECONDS: f64 = 300.0;

/// GIF pass 1: the palette, from source stream `index` (the main video).
/// Named explicitly: a bare `-vf` lets FFmpeg pick a stream itself, which
/// can be another video track than the one the frames come from.
pub fn gif_palette_args(index: u32) -> Vec<String> {
    vec![
        "-an".into(),
        "-map".into(),
        format!("0:{index}"),
        "-vf".into(),
        format!("{GIF_BASE},palettegen=stats_mode=diff"),
        "-t".into(),
        GIF_MAX_SECONDS.to_string(),
        "-update".into(),
        "1".into(),
        "-f".into(),
        "image2".into(),
    ]
}

/// GIF pass 2: the frames, from the same source stream `index`, with the
/// palette (`palette`, input 1).
pub fn gif_frames_args(index: u32, palette: &str) -> Vec<String> {
    vec![
        "-i".into(),
        palette.into(),
        "-an".into(),
        "-filter_complex".into(),
        format!(
            "[0:{index}]{GIF_BASE}[x];[x][1:v]paletteuse=dither=bayer:bayer_scale=5:diff_mode=rectangle[g]"
        ),
        "-map".into(),
        "[g]".into(),
        // The length check before needs a known duration; this holds anyway.
        "-t".into(),
        GIF_MAX_SECONDS.to_string(),
        "-loop".into(),
        "0".into(),
        "-f".into(),
        "gif".into(),
    ]
}

// ── How long each output must be (`run::check_complete`) ───────────────────
// Only streams the output takes count, measured the same way on both sides
// (`MediaInfo::measured_length`): a stream's own length, never a bitrate
// estimate, and never a container length that also counts subtitles.

/// A container change keeps the main video and every audio track.
pub fn expected_container_seconds(media: &MediaInfo) -> Option<f64> {
    let kept: Vec<&Stream> = media
        .primary_video()
        .into_iter()
        .chain(media.of(Kind::Audio))
        .collect();
    media.measured_length(&kept)
}

/// A GIF is the main video, cut at [`GIF_MAX_SECONDS`].
pub fn expected_gif_seconds(media: &MediaInfo) -> Option<f64> {
    let kept: Vec<&Stream> = media.primary_video().into_iter().collect();
    media.measured_length(&kept).map(|d| d.min(GIF_MAX_SECONDS))
}

/// Audio output is the first audio track ([`plan_audio_direct`],
/// [`plan_audio_wav`]): its own length, never the container's (a track
/// shorter than the video is normal).
pub fn expected_audio_seconds(media: &MediaInfo) -> Option<f64> {
    let kept: Vec<&Stream> = media.of(Kind::Audio).take(1).collect();
    media.measured_length(&kept)
}

/// What a finished output holds: its picture and sound (an output only has
/// the streams it took; subtitles it carries do not count).
pub fn output_seconds(output: &MediaInfo) -> Option<f64> {
    let kept: Vec<&Stream> = output
        .of(Kind::Video)
        .chain(output.of(Kind::Audio))
        .collect();
    output.measured_length(&kept)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handlers::video::media::parse;

    fn clip(video: &str, audio: &str, extra: &str) -> MediaInfo {
        parse(&format!(
            r#"{{"streams":[
              {{"index":0,"codec_type":"video","codec_name":"{video}","width":1920,"height":1080,"avg_frame_rate":"30/1","pix_fmt":"yuv420p"}},
              {{"index":1,"codec_type":"audio","codec_name":"{audio}","channels":2}}{extra}],
              "format":{{"duration":"10","bit_rate":"8000000"}}}}"#
        ))
        .unwrap()
    }

    fn has(args: &[String], pair: [&str; 2]) -> bool {
        args.windows(2).any(|w| w[0] == pair[0] && w[1] == pair[1])
    }

    #[test]
    fn both_gif_passes_read_the_same_named_stream() {
        let palette = gif_palette_args(3);
        assert!(has(&palette, ["-map", "0:3"]));
        let frames = gif_frames_args(3, "p.png");
        assert!(has(&frames, ["-i", "p.png"]));
        let graph = frames
            .iter()
            .find(|a| a.contains("paletteuse"))
            .expect("filter graph");
        assert!(graph.starts_with("[0:3]"), "{graph}");
        assert!(has(&frames, ["-map", "[g]"]));
        assert!(!frames.iter().any(|a| a == "-lavfi" || a == "-vf"));
    }

    #[test]
    fn expected_lengths_count_only_the_streams_the_output_takes() {
        let m = parse(
            r#"{"streams":[
              {"index":0,"codec_type":"video","codec_name":"h264","duration":"3.0"},
              {"index":1,"codec_type":"audio","codec_name":"aac","duration":"3.6"},
              {"index":2,"codec_type":"subtitle","codec_name":"subrip","duration":"10.0"},
              {"index":3,"codec_type":"video","codec_name":"mjpeg","duration":"99",
               "disposition":{"attached_pic":1}}],
              "format":{"duration":"10.0"}}"#,
        )
        .unwrap();
        // Longest of video and audio; not the subtitle, not the cover.
        assert_eq!(expected_container_seconds(&m), Some(3.6));
        assert_eq!(expected_gif_seconds(&m), Some(3.0));
        assert_eq!(expected_audio_seconds(&m), Some(3.6));

        // No stream states a length: the container's, for containers only.
        let bare = clip("h264", "aac", "");
        assert_eq!(expected_container_seconds(&bare), Some(10.0));
        assert_eq!(expected_gif_seconds(&bare), None);
        assert_eq!(expected_audio_seconds(&bare), None);

        // A subtitle in the file: the container's length may be the
        // subtitle's, so no stream length means unknown.
        let subs = parse(
            r#"{"streams":[
              {"index":0,"codec_type":"video","codec_name":"mpeg4"},
              {"index":1,"codec_type":"audio","codec_name":"aac"},
              {"index":2,"codec_type":"subtitle","codec_name":"subrip"}],
              "format":{"format_name":"matroska,webm","duration":"10.0"}}"#,
        )
        .unwrap();
        assert_eq!(expected_container_seconds(&subs), None);

        // Raw AAC or MP3: ffprobe estimates the length from the bitrate.
        let mp3 = parse(
            r#"{"streams":[{"index":0,"codec_type":"audio","codec_name":"mp3","duration":"51.3"}],
              "format":{"format_name":"mp3","duration":"51.3"}}"#,
        )
        .unwrap();
        assert_eq!(expected_audio_seconds(&mp3), None);
        assert_eq!(expected_container_seconds(&mp3), None);

        // The output side: picture and sound, not a subtitle it carries.
        let out = parse(
            r#"{"streams":[
              {"index":0,"codec_type":"video","codec_name":"h264","duration":"3.0"},
              {"index":1,"codec_type":"subtitle","codec_name":"mov_text","duration":"10.0"}],
              "format":{"format_name":"mov,mp4,m4a,3gp,3g2,mj2","duration":"10.0"}}"#,
        )
        .unwrap();
        assert_eq!(output_seconds(&out), Some(3.0));

        let long = parse(
            r#"{"streams":[{"index":0,"codec_type":"video","codec_name":"h264","duration":"900"}],"format":{}}"#,
        )
        .unwrap();
        assert_eq!(expected_gif_seconds(&long), Some(GIF_MAX_SECONDS));
    }

    #[test]
    fn h264_aac_into_mkv_and_mov_is_pure_copy() {
        for t in [Container::Mkv, Container::Mov, Container::Mp4] {
            let plan = plan_container(t, &clip("h264", "aac", ""), None, 90, None);
            assert!(plan.is_pure_copy(), "{t:?}");
            assert!(has(&plan.args, ["-c:v:0", "copy"]));
            assert!(has(&plan.args, ["-c:a:0", "copy"]));
        }
    }

    #[test]
    fn webm_needs_vp9_and_opus_for_h264_aac() {
        let m = clip("h264", "aac", "");
        let plan = plan_container(Container::Webm, &m, None, 90, None);
        assert_eq!(plan.video_encoder.as_deref(), Some(VP9));
        assert_eq!(plan.audio_reencoded, 1);
        assert!(has(&plan.args, ["-c:a:0", "libopus"]));
        assert!(!needs_h264(Container::Webm, &m, None));
    }

    #[test]
    fn webm_vp9_opus_into_mkv_and_mp4_copies() {
        let m = clip("vp9", "opus", "");
        assert!(plan_container(Container::Mkv, &m, None, 90, None).is_pure_copy());
        assert!(plan_container(Container::Mp4, &m, None, 90, None).is_pure_copy());
        // MOV cannot hold VP9: only the video is re-encoded.
        let mov = plan_container(Container::Mov, &m, Some("h264_mf"), 90, None);
        assert_eq!(mov.video_encoder.as_deref(), Some("h264_mf"));
        assert_eq!(mov.audio_reencoded, 1, "opus does not fit MOV");
        assert!(needs_h264(Container::Mov, &m, None));
    }

    #[test]
    fn only_the_incompatible_stream_is_reencoded() {
        // H.264 video is fine in MP4; FLAC audio is not.
        let plan = plan_container(Container::Mp4, &clip("h264", "flac", ""), None, 90, None);
        assert!(plan.video_encoder.is_none());
        assert_eq!(plan.audio_reencoded, 1);
        assert!(has(&plan.args, ["-c:v:0", "copy"]));
        assert!(has(&plan.args, ["-c:a:0", "aac"]));
    }

    #[test]
    fn hevc_into_mp4_gets_the_apple_tag() {
        let plan = plan_container(Container::Mp4, &clip("hevc", "aac", ""), None, 90, None);
        assert!(has(&plan.args, ["-tag:v:0", "hvc1"]));
        let mkv = plan_container(Container::Mkv, &clip("hevc", "aac", ""), None, 90, None);
        assert!(!mkv.args.contains(&"-tag:v:0".to_string()));
    }

    #[test]
    fn faststart_only_for_mp4_and_mov() {
        let m = clip("h264", "aac", "");
        assert!(plan_container(Container::Mp4, &m, None, 90, None)
            .args
            .contains(&"+faststart".into()));
        assert!(!plan_container(Container::Mkv, &m, None, 90, None)
            .args
            .contains(&"+faststart".into()));
    }

    #[test]
    fn subtitles_are_converted_or_dropped_per_container() {
        let extra = r#",{"index":2,"codec_type":"subtitle","codec_name":"subrip"},
            {"index":3,"codec_type":"subtitle","codec_name":"hdmv_pgs_subtitle"},
            {"index":4,"codec_type":"attachment","codec_name":"ttf"}"#;
        let m = clip("h264", "aac", extra);
        let mp4 = plan_container(Container::Mp4, &m, None, 90, None);
        assert_eq!(mp4.subs_converted, 1);
        assert!(has(&mp4.args, ["-c:s:0", "mov_text"]));
        assert!(mp4.dropped.iter().any(|d| d.contains("hdmv_pgs_subtitle")));
        assert!(mp4.dropped.iter().any(|d| d.contains("attachment")));
        let mkv = plan_container(Container::Mkv, &m, None, 90, None);
        assert_eq!(mkv.subs_converted, 0);
        assert!(has(&mkv.args, ["-c:s:1", "copy"]), "PGS is kept in MKV");
    }

    #[test]
    fn cover_art_is_not_mapped() {
        let extra = r#",{"index":2,"codec_type":"video","codec_name":"mjpeg","width":300,"height":300,"disposition":{"attached_pic":1}}"#;
        let plan = plan_container(Container::Mkv, &clip("h264", "aac", extra), None, 90, None);
        assert!(!plan.args.contains(&"0:2".to_string()));
        assert_eq!(plan.dropped.len(), 1);
    }

    #[test]
    fn odd_dimensions_are_padded_to_even_only_when_encoding() {
        let m = parse(
            r#"{"streams":[{"index":0,"codec_type":"video","codec_name":"mpeg4","width":853,"height":480}],"format":{}}"#,
        )
        .unwrap();
        let enc = plan_container(Container::Mkv, &m, None, 90, None);
        assert!(enc.is_pure_copy(), "mpeg4 fits MKV");
        let mov_enc = plan_container(Container::Webm, &m, None, 90, None);
        assert!(mov_enc.args.contains(&"-filter:v:0".to_string()));
        assert!(!enc.args.contains(&"-filter:v:0".to_string()));
    }

    fn small_gif_filter(width: u32, height: u32) -> String {
        let m = parse(&format!(
            r#"{{"streams":[{{"index":0,"codec_type":"video","codec_name":"gif","width":{width},"height":{height}}}],"format":{{}}}}"#
        ))
        .unwrap();
        let plan = plan_container(Container::Mp4, &m, None, 90, None);
        let at = plan.args.iter().position(|a| a == "-filter:v:0").unwrap();
        plan.args[at + 1].clone()
    }

    /// A 4x600 GIF was scaled by its short side to 64x9600, which the encoder
    /// refused. The long side now caps the scale and the short one is padded.
    #[test]
    fn small_gifs_reach_64_pixels_without_a_long_side_over_4096() {
        assert_eq!(
            small_gif_filter(4, 600),
            "scale=24:3600:flags=neighbor,pad=64:3600:(ow-iw)/2:(oh-ih)/2"
        );
        assert_eq!(
            small_gif_filter(1200, 16),
            "scale=3600:48:flags=neighbor,pad=3600:64:(ow-iw)/2:(oh-ih)/2"
        );
        assert_eq!(small_gif_filter(16, 16), "scale=64:64:flags=neighbor");
        assert_eq!(small_gif_filter(468, 60), "scale=936:120:flags=neighbor");
        // Already longer than the cap: no upscale, only padding.
        assert_eq!(
            small_gif_filter(5000, 10),
            "scale=5000:10:flags=neighbor,pad=5000:64:(ow-iw)/2:(oh-ih)/2"
        );
    }

    #[test]
    fn bitrate_scales_with_quality_and_never_exceeds_a_high_source() {
        let m = clip("mpeg2video", "aac", "");
        let v = m.primary_video().unwrap();
        let low = h264_bitrate(v, &m, 10, None);
        let high = h264_bitrate(v, &m, 100, None);
        assert!(low < high);
        assert!(high <= 8_000_000, "capped at the 8 Mbit/s source");
    }

    #[test]
    fn vp9_crf_follows_quality() {
        assert_eq!(vp9_crf(90), 32);
        assert!(vp9_crf(100) < vp9_crf(10));
    }

    #[test]
    fn aac_audio_is_extracted_by_copy_and_others_go_through_wav() {
        let aac = clip("h264", "aac", "");
        let direct = plan_audio_direct(AudioTarget::M4a, &aac, &AudioOptions::default()).unwrap();
        assert!(has(&direct, ["-c:a", "copy"]));
        assert!(has(&direct, ["-f", "ipod"]));
        let ac3 = clip("h264", "ac3", "");
        let re = plan_audio_direct(AudioTarget::Aac, &ac3, &AudioOptions::default()).unwrap();
        assert!(has(&re, ["-c:a", "aac"]));
        assert!(plan_audio_direct(AudioTarget::Mp3, &aac, &AudioOptions::default()).is_none());
        let wav = plan_audio_wav(AudioTarget::Mp3, &aac, &AudioOptions::default()).unwrap();
        assert!(has(&wav, ["-c:a", "pcm_s16le"]));
    }

    #[test]
    fn a_taller_video_is_scaled_down_and_a_smaller_one_kept() {
        // 1920x1080 H.264: copyable into MP4 and MKV as it is.
        let m = clip("h264", "aac", "");
        let v = m.primary_video().unwrap();
        assert_eq!(shrink_to(v, Some(720)), Some(720));
        assert_eq!(shrink_to(v, Some(1080)), None, "same height: no scaling");
        assert_eq!(shrink_to(v, Some(2160)), None, "never scaled up");
        assert_eq!(shrink_to(v, Some(721)), Some(720), "even heights only");
        assert!(plan_container(Container::Mp4, &m, None, 90, Some(1080)).is_pure_copy());

        assert!(needs_h264(Container::Mkv, &m, Some(720)));
        let mkv = plan_container(Container::Mkv, &m, Some("h264_mf"), 90, Some(720));
        assert_eq!(mkv.video_encoder.as_deref(), Some("h264_mf"));
        assert!(has(&mkv.args, ["-filter:v:0", "scale=-2:720"]));
        // Audio still copied: only the video changes.
        assert!(has(&mkv.args, ["-c:a:0", "copy"]));
        let webm = plan_container(Container::Webm, &m, None, 90, Some(480));
        assert!(has(&webm.args, ["-filter:v:0", "scale=-2:480"]));

        // Fewer pixels, a lower bitrate.
        let full = h264_bitrate(v, &m, 90, None);
        let small = h264_bitrate(v, &m, 90, Some(540));
        assert!(small * 3 < full, "{small} vs {full}");
    }

    #[test]
    fn aac_settings_force_an_encode_with_them() {
        let aac = clip("h264", "aac", "");
        let asked = AudioOptions {
            bitrate_kbps: Some(128),
            sample_rate: Some(48_000),
            channels: Some(1),
            ..AudioOptions::default()
        };
        let plan = plan_audio_direct(AudioTarget::M4a, &aac, &asked).unwrap();
        assert!(!has(&plan, ["-c:a", "copy"]), "settings mean a re-encode");
        assert!(has(&plan, ["-b:a", "128k"]));
        assert!(has(&plan, ["-ar", "48000"]));
        assert!(has(&plan, ["-ac", "1"]));
        // WAV takes the sample rate and mono in the decode itself.
        let wav = plan_audio_wav(AudioTarget::Wav, &aac, &asked).unwrap();
        assert!(has(&wav, ["-ar", "48000"]) && has(&wav, ["-ac", "1"]));
        // Other targets get them from their encoder, not twice.
        let flac = plan_audio_wav(AudioTarget::Flac, &aac, &asked).unwrap();
        assert!(!has(&flac, ["-ac", "1"]));
    }

    #[test]
    fn surround_is_downmixed_for_the_two_channel_encoders() {
        let m = parse(
            r#"{"streams":[{"index":0,"codec_type":"audio","codec_name":"ac3","channels":6}],"format":{}}"#,
        )
        .unwrap();
        assert!(has(
            &plan_audio_wav(AudioTarget::Mp3, &m, &AudioOptions::default()).unwrap(),
            ["-ac", "2"]
        ));
        assert!(
            !plan_audio_wav(AudioTarget::Flac, &m, &AudioOptions::default())
                .unwrap()
                .contains(&"-ac".into())
        );
    }

    #[test]
    fn deep_audio_stays_24_bit_for_lossless_targets() {
        let m = parse(
            r#"{"streams":[{"index":0,"codec_type":"audio","codec_name":"flac","channels":2,"bits_per_raw_sample":"24"}],"format":{}}"#,
        )
        .unwrap();
        for lossless in [AudioTarget::Wav, AudioTarget::Flac, AudioTarget::Aiff] {
            assert!(has(
                &plan_audio_wav(lossless, &m, &AudioOptions::default()).unwrap(),
                ["-c:a", "pcm_s24le"]
            ));
        }
        assert!(has(
            &plan_audio_wav(AudioTarget::Mp3, &m, &AudioOptions::default()).unwrap(),
            ["-c:a", "pcm_s16le"]
        ));
    }

    #[test]
    fn opus_input_is_resampled_to_48k() {
        let m = clip("h264", "aac", "");
        assert!(has(
            &plan_audio_wav(AudioTarget::Opus, &m, &AudioOptions::default()).unwrap(),
            ["-ar", "48000"]
        ));
        assert!(
            !plan_audio_wav(AudioTarget::Wav, &m, &AudioOptions::default())
                .unwrap()
                .contains(&"-ar".into())
        );
    }

    #[test]
    fn no_audio_track_means_no_plan() {
        let m = parse(
            r#"{"streams":[{"index":0,"codec_type":"video","codec_name":"h264","width":2,"height":2}],"format":{}}"#,
        )
        .unwrap();
        assert!(plan_audio_wav(AudioTarget::Wav, &m, &AudioOptions::default()).is_none());
    }

    #[test]
    fn gif_input_reencodes_and_rounds_odd_dimensions_for_every_container() {
        let odd = parse(
            r#"{"streams":[{"index":0,"codec_type":"video","codec_name":"gif","width":301,"height":201,"avg_frame_rate":"15/1","pix_fmt":"bgra"}],"format":{"duration":"1.2"}}"#,
        )
        .unwrap();
        for target in [Container::Mp4, Container::Mkv, Container::Mov] {
            assert!(
                needs_h264(target, &odd, None),
                "{target:?} must re-encode GIF"
            );
            let plan = plan_container(target, &odd, Some("h264_mf"), 90, None);
            assert_eq!(plan.video_encoder.as_deref(), Some("h264_mf"));
            assert!(has(
                &plan.args,
                ["-filter:v:0", "scale=trunc(iw/2)*2:trunc(ih/2)*2"]
            ));
        }
        let webm = plan_container(Container::Webm, &odd, None, 90, None);
        assert_eq!(webm.video_encoder.as_deref(), Some(VP9));
        assert!(has(
            &webm.args,
            ["-filter:v:0", "scale=trunc(iw/2)*2:trunc(ih/2)*2"]
        ));

        // Tiny sprite/emoji GIFs below 64px are scaled proportionally with
        // nearest-neighbor on H.264 containers so hardware/MF encoders accept them.
        let tiny = parse(
            r#"{"streams":[{"index":0,"codec_type":"video","codec_name":"gif","width":33,"height":25,"avg_frame_rate":"15/1","pix_fmt":"bgra"}],"format":{"duration":"1.2"}}"#,
        )
        .unwrap();
        let tiny_mp4 = plan_container(Container::Mp4, &tiny, Some("h264_mf"), 90, None);
        assert!(has(
            &tiny_mp4.args,
            ["-filter:v:0", "scale=100:76:flags=neighbor"]
        ));
        let tiny_webm = plan_container(Container::Webm, &tiny, None, 90, None);
        assert!(has(
            &tiny_webm.args,
            ["-filter:v:0", "scale=trunc(iw/2)*2:trunc(ih/2)*2"]
        ));
    }
}
