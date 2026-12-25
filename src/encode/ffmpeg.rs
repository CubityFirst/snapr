//! FFmpeg: on Linux (no system encoder), and on Windows and macOS when
//! chosen over the system's encoder. Frames are converted to NV12 (BT.709,
//! as the other encoders get them) and piped into an `ffmpeg` process. With
//! sound, the video goes to a temporary file, a second `ffmpeg` encodes the
//! mixed sound to another as it arrives, and a third copies both into the
//! recording when it's finished.
//! MP4 is H.264 and AAC, WebM VP9 and Opus.

use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use super::{AudioFormat, Encoder, FfmpegConfig, VideoFormat, is_webm, rgba_to_nv12, video_bitrate};
use crate::settings::FfmpegOptions;

/// H.264 encoders to try, best first. All of them can be absent from a
/// given FFmpeg build; `mpeg4` is in practically every one.
const ENCODERS: &[&str] = &[
    "libx264",
    "h264_videotoolbox",
    "h264_mf",
    "libopenh264",
    "mpeg4",
];

pub struct Ffmpeg {
    program: String,
    webm: bool,
    child: Child,
    stdin: Option<ChildStdin>,
    out: PathBuf,
    /// Where the video goes: `out`, or with sound a temporary file.
    video: PathBuf,
    sound: Option<Sound>,
    width: usize,
    height: usize,
    /// The latest frame, as NV12.
    nv12: Vec<u8>,
}

/// The mixed sound, on its way to a temporary file.
struct Sound {
    to: SoundTo,
    /// Dropped after `to`, which has let go of the file by then.
    file: TempFile,
}

enum SoundTo {
    Encoder(SoundEncoder),
    /// Raw f32 samples, to encode at the end: when the encoder can't start.
    Raw(BufWriter<File>, AudioFormat),
}

/// Removed when dropped.
struct TempFile(PathBuf);

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

impl Sound {
    fn open(program: &str, format: AudioFormat, webm: bool) -> Result<Self, String> {
        // These two keep the encoder's start delay and the exact length, so
        // the copy in the recording is as if encoded there. (Matroska rounds
        // to milliseconds, and AAC loses its delay in it.)
        let file = TempFile(temp_base().with_extension(if webm { "ogg" } else { "m4a" }));
        // Made here so a temp folder that can't be written to is found out
        // before recording.
        let raw = File::create(&file.0).map_err(|e| format!("couldn't create {}: {e}", file.0.display()))?;
        let to = match SoundEncoder::start(program, format, webm, &file.0) {
            Ok(encoder) => SoundTo::Encoder(encoder),
            Err(_) => SoundTo::Raw(BufWriter::new(raw), format),
        };
        Ok(Self { to, file })
    }

    fn write(&mut self, samples: &[f32]) -> Result<(), String> {
        match &mut self.to {
            SoundTo::Encoder(encoder) => encoder.write(samples),
            SoundTo::Raw(file, _) => file
                .write_all(&bytes(samples))
                .map_err(|e| format!("couldn't write audio: {e}"))?,
        }
        Ok(())
    }

    /// Finishes the temporary file. `Some` is the format of raw samples.
    fn finish(&mut self) -> Result<Option<AudioFormat>, String> {
        match &mut self.to {
            SoundTo::Encoder(encoder) => encoder.finish().map(|()| None),
            SoundTo::Raw(file, format) => file
                .flush()
                .map(|()| Some(*format))
                .map_err(|e| format!("couldn't write audio: {e}")),
        }
    }
}

fn bytes(samples: &[f32]) -> Vec<u8> {
    samples.iter().flat_map(|s| s.to_le_bytes()).collect()
}

/// How long the sound's encoder may leave sound waiting, or take to end,
/// before it counts as stuck. A minute's sound takes it about a second.
const STUCK: Duration = Duration::from_secs(30);
/// The most sound (in bytes) kept waiting for an encoder that's too slow:
/// 46 minutes. Only the padding after the PC slept gets anywhere near.
const MOST_WAITING: u64 = 1 << 30;

/// An FFmpeg that encodes the sound while it's being recorded. The recording
/// thread never waits for it: another one feeds it.
struct SoundEncoder {
    child: Child,
    /// To the thread that feeds FFmpeg. Dropped to finish.
    samples: Option<Sender<Vec<f32>>>,
    /// The last line FFmpeg printed, once it has ended.
    ended: Receiver<String>,
    /// Bytes handed over for FFmpeg, and how many of them it has taken.
    sent: u64,
    taken: Arc<AtomicU64>,
    /// `taken` when it last changed, and when that was.
    progress: (u64, Instant),
    /// Why it was given up on. The recording goes on without sound.
    failed: Option<&'static str>,
}

impl SoundEncoder {
    fn start(program: &str, format: AudioFormat, webm: bool, out: &Path) -> std::io::Result<Self> {
        let mut child = command(program)
            .args(["-hide_banner", "-loglevel", "error", "-y"])
            .args(raw_sound(format))
            .args(["-i", "-"])
            .args(sound_codec(webm))
            .arg(out)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()?;
        let mut stdin = child.stdin.take().expect("piped");
        let stderr = child.stderr.take().expect("piped");
        let (samples, waiting) = mpsc::channel::<Vec<f32>>();
        let taken = Arc::new(AtomicU64::new(0));
        let count = taken.clone();
        thread::spawn(move || {
            for samples in waiting {
                // In parts, so a long piece shows progress too.
                for part in bytes(&samples).chunks(1 << 16) {
                    if stdin.write_all(part).is_err() {
                        return; // FFmpeg has ended; `finish` finds out why
                    }
                    count.fetch_add(part.len() as u64, Ordering::SeqCst);
                }
            }
            // `stdin` closes here, which tells FFmpeg to write out the file.
        });
        // Read as it comes, or FFmpeg would block on a full pipe.
        let (last_line, ended) = mpsc::channel();
        thread::spawn(move || {
            let lines = BufReader::new(stderr).split(b'\n').map_while(Result::ok);
            let last = lines.filter(|l| !l.trim_ascii().is_empty()).last().unwrap_or_default();
            let _ = last_line.send(String::from_utf8_lossy(&last).trim().to_string());
        });
        Ok(Self {
            child,
            samples: Some(samples),
            ended,
            sent: 0,
            taken,
            progress: (0, Instant::now()),
            failed: None,
        })
    }

    fn write(&mut self, samples: &[f32]) {
        let Some(queue) = &self.samples else {
            return; // given up
        };
        // Before sending, as these samples can be taken at once.
        let waiting = self.sent - self.taken.load(Ordering::SeqCst);
        self.sent += size_of_val(samples) as u64;
        // Fails once FFmpeg has ended; `finish` finds out why.
        let _ = queue.send(samples.to_vec());
        if waiting == 0 {
            // All caught up until now, however long ago the last piece was.
            self.progress.1 = Instant::now();
        } else if waiting > MOST_WAITING {
            self.give_up("the sound's encoder couldn't keep up");
        } else if self.is_stuck() {
            self.give_up("the sound's encoder got stuck");
        }
    }

    /// Whether FFmpeg hasn't taken any sound for a long time.
    fn is_stuck(&mut self) -> bool {
        let taken = self.taken.load(Ordering::SeqCst);
        if taken != self.progress.0 {
            self.progress = (taken, Instant::now());
        }
        self.progress.1.elapsed() > STUCK
    }

    fn give_up(&mut self, why: &'static str) {
        self.failed = Some(why);
        self.samples = None;
        let _ = self.child.kill();
    }

    fn finish(&mut self) -> Result<(), String> {
        if self.sent == 0 {
            return Err("there wasn't any".into());
        }
        self.samples = None;
        self.progress.1 = Instant::now();
        let error = loop {
            if let Some(why) = self.failed {
                return Err(why.into());
            }
            match self.ended.recv_timeout(Duration::from_millis(500)) {
                Ok(line) => break line,
                Err(_) if self.is_stuck() => self.give_up("the sound's encoder got stuck"),
                Err(_) => {}
            }
        };
        let status = self.child.wait().map_err(|e| format!("FFmpeg didn't finish: {e}"))?;
        if status.success() && self.taken.load(Ordering::SeqCst) == self.sent {
            return Ok(());
        }
        let detail = if error.is_empty() { "no details" } else { &error };
        Err(format!("FFmpeg couldn't encode the sound ({status}): {detail}"))
    }
}

impl Drop for SoundEncoder {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Ffmpeg {
    pub fn open(
        config: &FfmpegConfig,
        out: &Path,
        video: VideoFormat,
        audio: Option<AudioFormat>,
    ) -> Result<Self, String> {
        let program = program(&config.program);
        let webm = is_webm(out);
        let encoder = pick_encoder(program, webm)?;
        let (video_path, sound) = match audio {
            Some(format) => {
                let path = temp_base().with_extension(if webm { "webm" } else { "mp4" });
                (path, Some(Sound::open(program, format, webm)?))
            }
            None => (out.to_owned(), None),
        };
        let mut child = spawn(program, encoder, &config.options, video, &video_path)?;
        let stdin = child.stdin.take();
        Ok(Self {
            program: program.to_string(),
            webm,
            child,
            stdin,
            out: out.to_owned(),
            video: video_path,
            sound,
            width: video.width as usize,
            height: video.height as usize,
            nv12: vec![0; video.width as usize * video.height as usize * 3 / 2],
        })
    }
}

impl Encoder for Ffmpeg {
    fn video(&mut self, rgba: &[u8]) -> Result<(), String> {
        rgba_to_nv12(rgba, self.width, self.height, &mut self.nv12);
        self.repeat(rgba)
    }

    fn repeat(&mut self, _: &[u8]) -> Result<(), String> {
        self.stdin
            .as_mut()
            .expect("open until finished")
            .write_all(&self.nv12)
            .map_err(|e| format!("FFmpeg stopped accepting frames: {e}"))
    }

    fn audio(&mut self, samples: &[f32]) -> Result<(), String> {
        match &mut self.sound {
            Some(sound) => sound.write(samples),
            None => Ok(()),
        }
    }

    fn finish(mut self: Box<Self>) -> Result<Option<String>, String> {
        // Closing its input tells FFmpeg to write out the file.
        drop(self.stdin.take());
        let mut errors = String::new();
        if let Some(mut stderr) = self.child.stderr.take() {
            let _ = stderr.read_to_string(&mut errors);
        }
        let status = self
            .child
            .wait()
            .map_err(|e| format!("FFmpeg didn't finish: {e}"))?;
        if !status.success() {
            let detail = errors.lines().last().unwrap_or("no details").trim();
            return Err(format!("FFmpeg failed ({status}): {detail}"));
        }
        let Some(mut sound) = self.sound.take() else {
            return Ok(None);
        };
        let muxed = sound
            .finish()
            .and_then(|raw| mux(&self.program, &self.video, &sound.file.0, raw, &self.out, self.webm));
        let mut warning = None;
        if let Err(e) = muxed {
            warning = Some(format!("saved without sound: {e}"));
            let _ = std::fs::remove_file(&self.out);
            if let Err(moved) = move_file(&self.video, &self.out) {
                // It's all there is of the recording: don't let `drop`
                // remove it.
                let kept = std::mem::replace(&mut self.video, self.out.clone());
                return Err(format!("{moved}. The video, without its sound, is in {}", kept.display()));
            }
        }
        Ok(warning)
    }
}

impl Drop for Ffmpeg {
    fn drop(&mut self) {
        // Unfinished (aborted, or failed): stop FFmpeg and remove the
        // temporary files. `out` is the caller's to delete.
        if self.stdin.is_some() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        if self.video != self.out {
            let _ = std::fs::remove_file(&self.video);
        }
    }
}

/// The first encoder from `ENCODERS` this FFmpeg has (for WebM, VP9).
fn pick_encoder(ffmpeg: &str, webm: bool) -> Result<&'static str, String> {
    let output = command(ffmpeg)
        .args(["-hide_banner", "-encoders"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map_err(|e| {
            format!(
                "FFmpeg couldn't be run ({e}). Install it, or set its path under Settings > General"
            )
        })?;
    let list = String::from_utf8_lossy(&output.stdout);
    if webm {
        return list
            .split_whitespace()
            .any(|w| w == "libvpx-vp9")
            .then_some("libvpx-vp9")
            .ok_or_else(|| "this FFmpeg has no VP9 encoder (libvpx) for WebM".into());
    }
    ENCODERS
        .iter()
        .copied()
        .find(|enc| list.split_whitespace().any(|w| w == *enc))
        .ok_or_else(|| "this FFmpeg has no H.264 or MPEG-4 encoder".into())
}

/// Whether `program` (blank: `ffmpeg` on `PATH`) runs and can record
/// MP4, or with `webm` WebM: its version and the encoder it would use, or
/// what's wrong.
pub fn check(program: &str, webm: bool) -> Result<String, String> {
    let program = self::program(program);
    let output = command(program)
        .arg("-version")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map_err(|e| format!("couldn't run {program}: {e}"))?;
    let text = String::from_utf8_lossy(&output.stdout);
    let first = text.lines().next().unwrap_or_default();
    // "ffmpeg version 7.1-full_build-www.gyan.dev Copyright (c) ..."
    let version = match first.strip_prefix("ffmpeg version ") {
        Some(rest) if output.status.success() => {
            let full = rest.split_whitespace().next().unwrap_or("?");
            // "7.1-full_build-…" is 7.1; a git build ("N-11234-g…") stays whole.
            match full.split_once('-') {
                Some((number, _)) if number.starts_with(|c: char| c.is_ascii_digit()) => number,
                _ => full,
            }
        }
        _ => return Err(format!("{program} doesn't look like FFmpeg")),
    };
    let encoder = pick_encoder(program, webm)?;
    let format = if webm { "WebM" } else { "MP4" };
    Ok(match encoder {
        "libx264" | "libvpx-vp9" => format!("FFmpeg {version} works: {format} with {encoder}"),
        _ => format!("FFmpeg {version} works, but has no libx264: {format} with {encoder}, which is less sharp"),
    })
}

/// The program to run for the FFmpeg path in the settings: `ffmpeg` on
/// `PATH` if it's blank.
pub fn program(setting: &str) -> &str {
    match setting.trim() {
        "" => "ffmpeg",
        p => p,
    }
}

/// A command that runs `program` without a console window.
pub fn command(program: &str) -> Command {
    #[allow(unused_mut)]
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// BT.709 limited range, what `rgba_to_nv12` makes; given for the input so
/// FFmpeg passes the colours through untouched, and for the output so
/// players read them right.
const COLOUR: &[&str] = &["-color_range", "tv", "-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "bt709"];

fn spawn(ffmpeg: &str, encoder: &str, options: &FfmpegOptions, v: VideoFormat, out: &Path) -> Result<Child, String> {
    let extra = options.extra_args().map_err(|e| format!("FFmpeg arguments: {e}"))?;
    let mut cmd = command(ffmpeg);
    cmd.args(["-hide_banner", "-loglevel", "error", "-y"])
        .args(["-f", "rawvideo", "-pix_fmt", "nv12"])
        .args(COLOUR)
        .args(["-s", &format!("{}x{}", v.width, v.height)])
        .args(["-r", &v.fps.to_string(), "-i", "-"])
        .args(["-c:v", encoder]);
    match encoder {
        "libx264" => cmd
            .args(["-preset", &options.x264_preset])
            .args(["-crf", &options.x264_crf.min(51).to_string()]),
        "mpeg4" => cmd.args(["-q:v", "3"]),
        // Real-time; VP9 is slow otherwise. Constant quality, up to the
        // usual bit rate.
        "libvpx-vp9" => cmd
            .args(["-deadline", "realtime", "-row-mt", "1"])
            .args(["-cpu-used", &options.vp9_speed.min(8).to_string()])
            .args(["-crf", &options.vp9_crf.min(63).to_string()])
            .args(["-b:v", &video_bitrate(v).to_string()]),
        _ => cmd.args(["-b:v", "8M"]),
    };
    cmd.args(["-pix_fmt", "yuv420p"]).args(COLOUR);
    if encoder != "libvpx-vp9" {
        cmd.args(["-movflags", "+faststart"]);
    }
    cmd.args(extra)
        .arg(out)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("couldn't start FFmpeg: {e}"))
}

/// A unique path in the temp folder, without an extension.
fn temp_base() -> PathBuf {
    let tag: String = (0..8).map(|_| fastrand::alphanumeric()).collect();
    std::env::temp_dir().join(format!("snapr-{}-{tag}", std::process::id()))
}

/// The options for reading raw samples in `format`.
fn raw_sound(format: AudioFormat) -> [String; 6] {
    let (rate, channels) = (format.sample_rate.to_string(), format.channels.to_string());
    ["-f", "f32le", "-ar", &rate, "-ac", &channels].map(String::from)
}

/// AAC, or Opus for WebM.
fn sound_codec(webm: bool) -> [&'static str; 4] {
    if webm {
        ["-c:a", "libopus", "-b:a", "128k"]
    } else {
        ["-c:a", "aac", "-b:a", "160k"]
    }
}

/// Combines the silent video with the sound into `out`. The sound is copied,
/// or if it's `raw` samples, encoded.
fn mux(ffmpeg: &str, video: &Path, sound: &Path, raw: Option<AudioFormat>, out: &Path, webm: bool) -> Result<(), String> {
    let mut cmd = command(ffmpeg);
    cmd.args(["-hide_banner", "-loglevel", "error", "-y", "-i"]).arg(video);
    if let Some(format) = raw {
        cmd.args(raw_sound(format));
    }
    cmd.arg("-i")
        .arg(sound)
        .args(["-map", "0:v", "-map", "1:a"])
        .args(["-c", "copy"]);
    if raw.is_some() {
        cmd.args(sound_codec(webm));
    }
    if !webm {
        cmd.args(["-movflags", "+faststart"]);
    }
    let output = cmd
        .arg("-shortest")
        .arg(out)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .output()
        .map_err(|e| format!("couldn't run FFmpeg: {e}"))?;
    if output.status.success() {
        Ok(())
    } else {
        let errors = String::from_utf8_lossy(&output.stderr);
        Err(format!(
            "FFmpeg couldn't add the sound: {}",
            errors.lines().last().unwrap_or("no details").trim()
        ))
    }
}

/// Renames, or copies across drives (the temp folder may be elsewhere).
fn move_file(from: &Path, to: &Path) -> Result<(), String> {
    if std::fs::rename(from, to).is_ok() {
        return Ok(());
    }
    std::fs::copy(from, to)
        .map(drop)
        .map_err(|e| format!("couldn't save {}: {e}", to.display()))?;
    let _ = std::fs::remove_file(from);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A missing program or one that isn't FFmpeg fails the check; the
    /// FFmpeg on `PATH`, if any, passes it.
    #[test]
    fn checks_the_path() {
        assert!(check("snapr-no-such-ffmpeg", false).unwrap_err().starts_with("couldn't run"));
        #[cfg(windows)]
        assert!(check("whoami", false).unwrap_err().contains("doesn't look like FFmpeg"));
        if command("ffmpeg").arg("-version").output().is_ok() {
            let msg = check("", false).unwrap();
            println!("{msg}");
            assert!(msg.starts_with("FFmpeg "), "{msg}");
        }
    }

    /// Encodes a few frames of one colour with sound, then decodes them
    /// back as NV12: the colours come through (give or take compression)
    /// and the file says BT.709. Skipped without FFmpeg.
    #[test]
    fn keeps_colours() {
        if command("ffmpeg").arg("-version").output().is_err() {
            eprintln!("skipped: no FFmpeg");
            return;
        }
        let (w, h) = (64, 48);
        let out = temp_base().with_extension("mp4");
        let video = VideoFormat { width: w, height: h, fps: 30 };
        let audio = AudioFormat { sample_rate: 48_000, channels: 2 };
        let config = FfmpegConfig::default();
        let mut enc: Box<dyn Encoder> = Box::new(Ffmpeg::open(&config, &out, video, Some(audio)).unwrap());
        let rgba: Vec<u8> = [200, 60, 30, 255].repeat((w * h) as usize);
        for _ in 0..15 {
            enc.video(&rgba).unwrap();
            enc.audio(&[0.0; 1600 * 2]).unwrap();
        }
        assert_eq!(enc.finish().unwrap(), None);

        let mut expected = vec![0; (w * h * 3 / 2) as usize];
        rgba_to_nv12(&rgba, w as usize, h as usize, &mut expected);
        let decoded = command("ffmpeg")
            .args(["-hide_banner", "-i"])
            .arg(&out)
            .args(["-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "nv12", "-"])
            .output()
            .unwrap();
        let _ = std::fs::remove_file(&out);
        let info = String::from_utf8_lossy(&decoded.stderr);
        assert!(info.contains("bt709"), "{info}");
        assert!(info.contains("Audio: aac"), "{info}");
        let near = |a: u8, b: u8| a.abs_diff(b) <= 2;
        let mid_uv = (w * h + w * h / 4 + w / 2) as usize;
        let (y, u, v) = (decoded.stdout[0], decoded.stdout[mid_uv], decoded.stdout[mid_uv + 1]);
        assert!(near(y, expected[0]) && near(u, expected[mid_uv]) && near(v, expected[mid_uv + 1]),
            "got {y} {u} {v}, expected {} {} {}", expected[0], expected[mid_uv], expected[mid_uv + 1]);
    }

    /// The CRF changes the size, and extra arguments (quoted ones too) reach
    /// FFmpeg. Skipped without FFmpeg.
    #[test]
    fn uses_options() {
        if command("ffmpeg").arg("-version").output().is_err() {
            eprintln!("skipped: no FFmpeg");
            return;
        }
        let (w, h) = (128, 96);
        let video = VideoFormat { width: w, height: h, fps: 30 };
        // Moving noise, so quality costs something.
        let frames: Vec<Vec<u8>> = (0..10)
            .map(|_| (0..w * h * 4).map(|_| fastrand::u8(..)).collect())
            .collect();
        let encode = |crf: u8, extra: &str| {
            let out = temp_base().with_extension("mp4");
            let config = FfmpegConfig {
                program: String::new(),
                options: FfmpegOptions { x264_crf: crf, extra_args: extra.into(), ..Default::default() },
            };
            let mut enc: Box<dyn Encoder> = Box::new(Ffmpeg::open(&config, &out, video, None).unwrap());
            for f in &frames {
                enc.video(f).unwrap();
            }
            enc.finish().unwrap();
            let size = std::fs::metadata(&out).unwrap().len();
            let info = command("ffmpeg").arg("-i").arg(&out).output().unwrap();
            let _ = std::fs::remove_file(&out);
            (size, String::from_utf8_lossy(&info.stderr).into_owned())
        };
        let (sharp, info) = encode(10, r#"-metadata "title=snapr options""#);
        let (rough, _) = encode(45, "");
        assert!(sharp > rough * 2, "CRF 10: {sharp} bytes, CRF 45: {rough}");
        assert!(info.contains("snapr options"), "{info}");
        assert!(FfmpegOptions { extra_args: r#"-metadata "title"#.into(), ..Default::default() }.extra_args().is_err());
    }

    /// A second or so of a flashing picture and a sweeping tone, with the
    /// sound encoded meanwhile, or as before, at the end (`raw`). `None`
    /// without FFmpeg.
    fn recording(webm: bool, audio: AudioFormat, raw: bool) -> Option<(Box<Ffmpeg>, PathBuf)> {
        if command("ffmpeg").arg("-version").output().is_err() {
            eprintln!("skipped: no FFmpeg");
            return None;
        }
        let out = temp_base().with_extension(if webm { "webm" } else { "mp4" });
        let video = VideoFormat { width: 64, height: 48, fps: 30 };
        let mut enc = Box::new(Ffmpeg::open(&FfmpegConfig::default(), &out, video, Some(audio)).unwrap());
        if raw {
            let file = TempFile(temp_base().with_extension("f32"));
            let to = SoundTo::Raw(BufWriter::new(File::create(&file.0).unwrap()), audio);
            enc.sound = Some(Sound { to, file });
        }
        let per_frame = audio.sample_rate as usize / 30;
        for n in 0..35 {
            enc.video(&[(n * 40 % 256) as u8; 64 * 48 * 4]).unwrap();
            let samples: Vec<f32> = (n * per_frame..(n + 1) * per_frame)
                .flat_map(|i| {
                    let t = i as f32 / audio.sample_rate as f32;
                    vec![(t * t * 3000.0).sin() * 0.3; audio.channels as usize]
                })
                .collect();
            enc.audio(&samples).unwrap();
        }
        // The sound runs on a little, as when Stop is pressed. (If both end
        // on the same sample, `-shortest` can drop the last B-frame.)
        enc.audio(&vec![0.1; per_frame * 3 * audio.channels as usize]).unwrap();
        Some((enc, out))
    }

    fn temp_files(enc: &Ffmpeg) -> [PathBuf; 2] {
        [enc.video.clone(), enc.sound.as_ref().unwrap().file.0.clone()]
    }

    /// Encoding the sound while recording gives what encoding it at the end
    /// does: the same packets at the same times. Skipped without FFmpeg.
    #[test]
    fn sound_is_the_same_as_encoded_at_the_end() {
        for (webm, sample_rate, channels) in [(false, 48_000, 2), (false, 44_100, 1), (true, 48_000, 2)] {
            let packets = |raw| {
                let (enc, out) = recording(webm, AudioFormat { sample_rate, channels }, raw)?;
                let temp = temp_files(&enc);
                assert_eq!(enc.finish().unwrap(), None);
                assert!(!temp.iter().any(|f| f.exists()), "left {temp:?}");
                // Each packet's stream, times, length and hash.
                let list = command("ffmpeg")
                    .args(["-v", "error", "-i"])
                    .arg(&out)
                    .args(["-map", "0", "-c", "copy", "-f", "framemd5", "-"])
                    .output()
                    .unwrap();
                let _ = std::fs::remove_file(&out);
                Some(String::from_utf8_lossy(&list.stdout).into_owned())
            };
            let (Some(live), Some(at_end)) = (packets(false), packets(true)) else {
                return;
            };
            assert!(live.lines().filter(|l| l.starts_with("1,")).count() > 40, "{live}");
            assert_eq!(live, at_end, "webm {webm}, {sample_rate} Hz, {channels} channels");
        }
    }

    /// When the sound's encoder dies, the recording is still saved, without
    /// sound. Aborting stops FFmpeg and leaves nothing behind.
    #[test]
    fn survives_losing_the_sound() {
        let audio = AudioFormat { sample_rate: 48_000, channels: 2 };
        let Some((mut enc, out)) = recording(false, audio, false) else {
            return;
        };
        let temp = temp_files(&enc);
        let Some(Sound { to: SoundTo::Encoder(sound), .. }) = &mut enc.sound else {
            panic!("not encoding the sound");
        };
        sound.child.kill().unwrap();
        enc.audio(&[0.0; 3200]).unwrap();
        enc.video(&[0; 64 * 48 * 4]).unwrap();
        let warning = enc.finish().unwrap().unwrap();
        assert!(warning.starts_with("saved without sound: FFmpeg couldn't encode"), "{warning}");
        let info = command("ffmpeg").arg("-i").arg(&out).output().unwrap();
        let info = String::from_utf8_lossy(&info.stderr);
        assert!(info.contains("Video: h264") || info.contains("Video: mpeg4"), "{info}");
        assert!(!info.contains("Audio"), "{info}");
        assert!(!temp.iter().any(|f| f.exists()), "left {temp:?}");
        let _ = std::fs::remove_file(&out);

        let (enc, out) = recording(false, audio, false).unwrap();
        let temp = temp_files(&enc);
        drop(enc);
        assert!(!temp.iter().any(|f| f.exists()), "left {temp:?}");
        assert!(!out.exists());
    }

    /// When the sound can't be added and the video can't go to the save
    /// folder either (its drive was unplugged, say), it's all there is of the
    /// recording: it stays in the temporary folder, and the error says where.
    /// Doesn't need FFmpeg.
    #[test]
    fn keeps_a_video_that_cant_be_saved() {
        let audio = AudioFormat { sample_rate: 48_000, channels: 2 };
        let video = temp_base().with_extension("mp4");
        std::fs::write(&video, "a video").unwrap();
        let sound = TempFile(temp_base().with_extension("f32"));
        let sound_path = sound.0.clone();
        let raw = BufWriter::new(File::create(&sound.0).unwrap());
        // Stands in for an FFmpeg that has written the video.
        let mut child = Command::new(std::env::current_exe().unwrap())
            .arg("--list")
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        child.wait().unwrap();
        let enc = Box::new(Ffmpeg {
            program: "snapr-test-no-such-ffmpeg".into(),
            webm: false,
            child,
            stdin: None,
            out: temp_base().join("gone").join("recording.mp4"),
            video: video.clone(),
            sound: Some(Sound { to: SoundTo::Raw(raw, audio), file: sound }),
            width: 2,
            height: 2,
            nv12: vec![0; 6],
        });
        let e = enc.finish().unwrap_err();
        assert_eq!(std::fs::read_to_string(&video).ok().as_deref(), Some("a video"), "{e}");
        assert!(e.contains(&video.display().to_string()), "{e}");
        assert!(!sound_path.exists());
        let _ = std::fs::remove_file(&video);
    }

    /// How long a recording with sound takes to finish, by its length:
    /// `cargo test ffmpeg_stop_timing -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn ffmpeg_stop_timing() {
        let video = VideoFormat { width: 320, height: 180, fps: 30 };
        let audio = AudioFormat { sample_rate: 48_000, channels: 2 };
        for seconds in [5, 120] {
            let out = temp_base().with_extension("mp4");
            let mut enc: Box<dyn Encoder> =
                Box::new(Ffmpeg::open(&FfmpegConfig::default(), &out, video, Some(audio)).unwrap());
            for n in 0..seconds * 30 {
                enc.video(&[n as u8; 320 * 180 * 4]).unwrap();
                enc.audio(&[(n % 7) as f32 / 50.0; 3200]).unwrap();
                // Quicker than real time, but not than the sound's encoder.
                thread::sleep(Duration::from_millis(1));
            }
            let stop = Instant::now();
            assert_eq!(enc.finish().unwrap(), None);
            println!("{seconds} s recorded, finished in {:?}", stop.elapsed());
            std::fs::remove_file(&out).unwrap();
        }
    }
}
