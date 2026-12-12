//! Runs one FFmpeg process: reports progress from `-progress pipe:1`, kills
//! the child when the job is cancelled, and keeps the tail of stderr for
//! error messages.
use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::process::{Child, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// `-progress` prints a block about twice a second, even while FFmpeg is
/// still reading a slow input. Minutes of silence means it is stuck.
const STALL_LIMIT: Duration = Duration::from_secs(5 * 60);
/// Bytes of stderr kept for the error message (only the tail is shown).
const STDERR_KEEP: usize = 16 * 1024;

use super::ffmpeg::{self, Ffmpeg};
use super::{media, plan};
use crate::conversion::traits::ExecContext;

#[derive(Debug)]
pub enum RunError {
    Cancelled,
    /// FFmpeg ran and failed; the stderr tail explains why.
    Failed(String),
    Spawn(String),
    /// FFmpeg exited 0 but the output is clearly shorter than the source
    /// (a damaged or cut-off file). Not worth retrying with another encoder.
    Short(String),
}

/// One FFmpeg invocation. `lo..hi` is the slice of the job's 0–100 progress
/// bar this run covers (two-pass GIFs and the audio-through-WAV path split it).
pub struct Run<'a> {
    pub ff: &'a Ffmpeg,
    /// Everything between the fixed prologue and the output path.
    pub args: Vec<String>,
    pub output: &'a Path,
    pub duration: Option<f64>,
    /// The length this output must reach, in seconds (the longest stream it
    /// takes from the source, as `plan::expected_*_seconds` measure it).
    /// `None`: unknown, or not a length check (the GIF palette); the run
    /// then succeeds on FFmpeg's exit code alone.
    pub expect_seconds: Option<f64>,
    pub lo: f32,
    pub hi: f32,
    pub label: &'a str,
}

/// After FFmpeg exits 0: did the output reach the length expected of it?
/// `reached` is the finished output's own length, read back with ffprobe
/// and measured like the source's (`plan::output_seconds`). Short by more
/// than a second (or 2% of a long source) is a failure; either side unknown
/// passes, so only a clear shortfall ever refuses a file.
pub fn check_complete(expected: Option<f64>, reached: Option<f64>) -> Result<(), String> {
    let (Some(expected), Some(reached)) = (expected, reached) else {
        return Ok(());
    };
    if !expected.is_finite() || !reached.is_finite() || expected <= 0.0 {
        return Ok(());
    }
    let tolerance = (0.02 * expected).max(1.0);
    if reached < expected - tolerance {
        return Err(format!(
            "The source looks damaged or cut short: only {reached:.1} s of {expected:.1} s could be read. Nothing was saved."
        ));
    }
    Ok(())
}

/// `-progress` lines carry `out_time_us=<micro>`; returns seconds.
pub fn parse_progress_line(line: &str) -> Option<f64> {
    let value = line
        .strip_prefix("out_time_us=")
        .or_else(|| line.strip_prefix("out_time_ms="))?;
    let micros: f64 = value.trim().parse().ok()?;
    (micros >= 0.0).then_some(micros / 1_000_000.0)
}

pub fn percent(seconds: f64, duration: Option<f64>, lo: f32, hi: f32) -> f32 {
    match duration {
        Some(d) if d > 0.0 => lo + (hi - lo) * (seconds / d).clamp(0.0, 1.0) as f32,
        _ => lo,
    }
}

fn tail(text: &str) -> String {
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    let from = lines.len().saturating_sub(4);
    lines[from..].join(" | ")
}

pub fn run(run: &Run, ctx: &ExecContext, input: &Path) -> Result<(), RunError> {
    let mut cmd = ffmpeg::command(&run.ff.ffmpeg);
    cmd.args([
        "-nostdin",
        "-hide_banner",
        "-loglevel",
        "error",
        "-progress",
        "pipe:1",
        "-nostats",
        "-y",
        "-i",
    ])
    .arg(input)
    .args(&run.args)
    .arg(run.output)
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| RunError::Spawn(e.to_string()))?;

    let stderr_text = Arc::new(Mutex::new(String::new()));
    // Only the last lines are ever shown, so keep a rolling window instead of
    // everything a misbehaving run might print.
    let stderr_thread = child.stderr.take().map(|mut err| {
        let sink = Arc::clone(&stderr_text);
        std::thread::spawn(move || {
            let mut kept: Vec<u8> = Vec::new();
            let mut chunk = [0u8; 8192];
            while let Ok(n) = err.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                kept.extend_from_slice(&chunk[..n]);
                if kept.len() > STDERR_KEEP {
                    kept.drain(..kept.len() - STDERR_KEEP);
                }
            }
            *sink.lock().unwrap() = String::from_utf8_lossy(&kept).into_owned();
        })
    });

    let (tx, rx) = mpsc::channel::<String>();
    let stdout = child.stdout.take();
    let reader = std::thread::spawn(move || {
        if let Some(out) = stdout {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        }
    });

    let mut last_percent = -1.0f32;
    let outcome = supervise(&mut child, &rx, ctx, STALL_LIMIT, |line| {
        if let Some(seconds) = parse_progress_line(line) {
            let p = percent(seconds, run.duration, run.lo, run.hi);
            if p - last_percent >= 0.5 {
                last_percent = p;
                ctx.report(p, run.label);
            }
        }
    });
    let _ = reader.join();
    if let Some(t) = stderr_thread {
        let _ = t.join();
    }
    let status = match outcome {
        Outcome::Cancelled => return Err(RunError::Cancelled),
        Outcome::Stalled => {
            return Err(RunError::Failed(format!(
                "FFmpeg stopped responding (no progress for {} minutes)",
                STALL_LIMIT.as_secs() / 60
            )))
        }
        Outcome::Exited(status) => status,
    };
    match status {
        Ok(s) if s.success() => {
            check_output(
                std::fs::metadata(run.output).map(|m| m.len()).ok(),
                run.expect_seconds,
                || media::probe(run.ff, run.output),
            )?;
            ctx.report(run.hi, run.label);
            Ok(())
        }
        Ok(s) => {
            let text = tail(&stderr_text.lock().unwrap());
            Err(RunError::Failed(format!(
                "FFmpeg exited with {}: {}",
                s.code().map_or("a signal".into(), |c| c.to_string()),
                if text.is_empty() {
                    "no details".into()
                } else {
                    text
                }
            )))
        }
        Err(e) => Err(RunError::Spawn(e.to_string())),
    }
}

/// After FFmpeg exits 0, before anything is moved into place: the output
/// must hold bytes and, when a length is expected, ffprobe must read it back
/// and find picture or sound in it. Only then may its length stay unknown.
/// The length is measured from the file, not FFmpeg's last `out_time`: that
/// is where the last packet starts, not where it ends (a slideshow's last
/// picture can last seconds).
pub fn check_output(
    size: Option<u64>,
    expected: Option<f64>,
    probe: impl FnOnce() -> Result<media::MediaInfo, crate::app_error::AppError>,
) -> Result<(), RunError> {
    if size.is_none_or(|n| n == 0) {
        return Err(RunError::Failed(
            "FFmpeg reported success but wrote nothing. Nothing was saved.".into(),
        ));
    }
    if expected.is_none() {
        return Ok(());
    }
    let out = probe().map_err(|e| {
        RunError::Failed(format!(
            "The converted file could not be read back ({e}). Nothing was saved."
        ))
    })?;
    if out
        .of(media::Kind::Video)
        .chain(out.of(media::Kind::Audio))
        .next()
        .is_none()
    {
        return Err(RunError::Failed(
            "The converted file holds no picture or sound. Nothing was saved.".into(),
        ));
    }
    check_complete(expected, plan::output_seconds(&out)).map_err(RunError::Short)
}

/// How a supervised child ended.
#[derive(Debug)]
enum Outcome {
    Exited(std::io::Result<std::process::ExitStatus>),
    /// Killed because the job was cancelled.
    Cancelled,
    /// Killed after `stall` without a line on stdout.
    Stalled,
}

/// Watches a running child until it exits: hands each stdout line (from
/// `lines`) to `on_line`, and kills and reaps the child when the job is
/// cancelled or no line came for `stall`. Both checks keep running after
/// stdout closes, so a child that closes its output and then hangs is
/// still stopped (the wait for its exit is polled, never blocking).
fn supervise(
    child: &mut Child,
    lines: &Receiver<String>,
    ctx: &ExecContext,
    stall: Duration,
    mut on_line: impl FnMut(&str),
) -> Outcome {
    let mut last_line = Instant::now();
    let mut open = true;
    loop {
        if ctx.is_cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            return Outcome::Cancelled;
        }
        if last_line.elapsed() > stall {
            let _ = child.kill();
            let _ = child.wait();
            return Outcome::Stalled;
        }
        if open {
            match lines.recv_timeout(Duration::from_millis(100)) {
                Ok(line) => {
                    last_line = Instant::now();
                    on_line(&line);
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => open = false,
            }
        } else {
            match child.try_wait() {
                Ok(Some(status)) => return Outcome::Exited(Ok(status)),
                Ok(None) => std::thread::sleep(Duration::from_millis(100)),
                Err(e) => return Outcome::Exited(Err(e)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_progress_lines() {
        assert_eq!(parse_progress_line("out_time_us=2500000"), Some(2.5));
        assert_eq!(parse_progress_line("out_time_ms=1000000"), Some(1.0));
        assert_eq!(parse_progress_line("out_time_us=N/A"), None);
        assert_eq!(parse_progress_line("frame=12"), None);
        assert_eq!(
            parse_progress_line("out_time_us=-9223372036854775808"),
            None
        );
    }

    #[test]
    fn percent_maps_into_the_slice_and_clamps() {
        assert_eq!(percent(5.0, Some(10.0), 0.0, 100.0), 50.0);
        assert_eq!(percent(5.0, Some(10.0), 40.0, 100.0), 70.0);
        assert_eq!(percent(99.0, Some(10.0), 0.0, 100.0), 100.0);
        assert_eq!(percent(5.0, None, 10.0, 100.0), 10.0);
    }

    /// A child that keeps running after its stdout closed (the sender is
    /// already gone). Long enough that a blocking wait would be noticed.
    fn quiet_child() -> Child {
        #[cfg(windows)]
        let mut cmd = {
            let mut c = std::process::Command::new("ping");
            c.args(["-n", "30", "127.0.0.1"]);
            c
        };
        #[cfg(not(windows))]
        let mut cmd = {
            let mut c = std::process::Command::new("sleep");
            c.arg("30");
            c
        };
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("start a long-running child")
    }

    fn closed_stdout() -> Receiver<String> {
        let (_, rx) = mpsc::channel::<String>();
        rx
    }

    #[test]
    fn a_cancel_after_stdout_closed_still_kills_the_child() {
        let mut child = quiet_child();
        let token = tokio_util::sync::CancellationToken::new();
        let ctx = ExecContext {
            token: Some(token.clone()),
            progress: None,
        };
        let canceller = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            token.cancel();
        });
        let started = Instant::now();
        let outcome = supervise(
            &mut child,
            &closed_stdout(),
            &ctx,
            Duration::from_secs(60),
            |_| {},
        );
        let _ = canceller.join();
        assert!(matches!(outcome, Outcome::Cancelled), "{outcome:?}");
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(
            child.try_wait().expect("try_wait").is_some(),
            "the child is reaped"
        );
    }

    #[test]
    fn a_child_silent_after_stdout_closed_hits_the_stall_limit() {
        let mut child = quiet_child();
        let started = Instant::now();
        let outcome = supervise(
            &mut child,
            &closed_stdout(),
            &ExecContext::none(),
            Duration::from_millis(300),
            |_| {},
        );
        assert!(matches!(outcome, Outcome::Stalled), "{outcome:?}");
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(child.try_wait().expect("try_wait").is_some());
    }

    #[test]
    fn lines_reach_the_callback_and_a_normal_exit_is_reported() {
        let (tx, rx) = mpsc::channel::<String>();
        tx.send("out_time_us=1000000".into()).unwrap();
        drop(tx);
        #[cfg(windows)]
        let mut child = std::process::Command::new("cmd")
            .args(["/C", "exit 0"])
            .spawn()
            .unwrap();
        #[cfg(not(windows))]
        let mut child = std::process::Command::new("true").spawn().unwrap();
        let mut seen = Vec::new();
        let outcome = supervise(
            &mut child,
            &rx,
            &ExecContext::none(),
            Duration::from_secs(60),
            |l| seen.push(l.to_string()),
        );
        assert_eq!(seen, ["out_time_us=1000000"]);
        assert!(matches!(outcome, Outcome::Exited(Ok(s)) if s.success()));
    }

    #[test]
    fn a_clearly_short_output_fails_and_anything_unknown_passes() {
        let short = check_complete(Some(4.0), Some(2.4)).unwrap_err();
        assert!(short.contains("2.4 s of 4.0 s"), "{short}");
        assert!(short.contains("Nothing was saved"), "{short}");
        // Within a second (B-frames, audio priming, the last GIF frame).
        assert!(check_complete(Some(4.0), Some(3.98)).is_ok());
        assert!(check_complete(Some(4.0), Some(3.1)).is_ok());
        assert!(check_complete(Some(4.0), Some(4.5)).is_ok());
        // Long sources: 2% of an hour is 72 s.
        assert!(check_complete(Some(3600.0), Some(3560.0)).is_ok());
        assert!(check_complete(Some(3600.0), Some(3500.0)).is_err());
        // Unknown on either side never refuses.
        assert!(check_complete(None, Some(1.0)).is_ok());
        assert!(check_complete(Some(4.0), None).is_ok());
        assert!(check_complete(Some(f64::NAN), Some(1.0)).is_ok());
    }

    /// An empty file, or one ffprobe could not read, counted as "length
    /// unknown" and was moved over the user's existing output.
    #[test]
    fn an_empty_or_unreadable_output_is_refused_before_the_move() {
        use crate::app_error::AppError;
        let clip = || {
            media::parse(
                r#"{"streams":[{"index":0,"codec_type":"video","codec_name":"h264"}],
                  "format":{"format_name":"matroska,webm"}}"#,
            )
        };
        let unreadable = || Err(AppError::Probe("Invalid data found".into()));
        let failed = |r: Result<(), RunError>| matches!(r, Err(RunError::Failed(_)));
        assert!(failed(check_output(Some(0), Some(60.0), clip)));
        assert!(failed(check_output(None, Some(60.0), clip)));
        assert!(failed(check_output(Some(0), None, clip)));
        assert!(failed(check_output(Some(4096), Some(60.0), unreadable)));
        let silent = || media::parse(r#"{"streams":[],"format":{}}"#);
        assert!(failed(check_output(Some(4096), Some(60.0), silent)));
        // Read back and holding video: an unknown length still passes, and
        // no probe runs when no length is expected (the GIF palette).
        assert!(check_output(Some(4096), Some(60.0), clip).is_ok());
        assert!(check_output(Some(4096), None, unreadable).is_ok());
    }

    #[test]
    fn error_tail_keeps_the_last_lines() {
        assert_eq!(tail("a\n\nb\nc\nd\ne\nf"), "c | d | e | f");
    }
}
