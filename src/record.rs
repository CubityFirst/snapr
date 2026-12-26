//! Screen recording of a region: frames from each monitor it's on (snapr's
//! own duplication on Windows, see `dxgi`; the compositor's screencopy on
//! wlroots ones, see `wayland`; xcap's recorders elsewhere),
//! cropped, put together and handed to an encoder (see `encode`) along with the sound
//! (see `audio`), mixed as it arrives.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use image::RgbaImage;
use xcap::{Frame, Monitor, VideoRecorder};

use crate::audio::{Capture, Chunk, Clock, Opening, Source};
use crate::capture::Rect;
use crate::cursor;
use crate::encode::{self, Encoder, VideoFormat, mix::Mixer};
use crate::file_check::{drive, in_turn};
use crate::naming::{self, Naming};

/// xcap's recorder threads never exit (stopping only pauses them), so each
/// monitor's recorder is kept and reused rather than started again.
type Recorders = HashMap<u32, (Recorder, Receiver<Frame>)>;
static RECORDERS: Mutex<Option<Recorders>> = Mutex::new(None);

/// A started capture, its encoder and the first picture (for a preview).
type Opened = (Box<dyn Frames>, Box<dyn Encoder>, RgbaImage);

/// xcap's recorder for one monitor. On macOS it holds an `AVCaptureSession`,
/// which objc2 doesn't mark `Send`, though AVFoundation lets a session be
/// started and stopped from any thread (Apple's samples do it on a
/// background queue).
#[cfg_attr(windows, allow(dead_code))]
struct Recorder(VideoRecorder);

// SAFETY: see above; each recorder is used by one thread at a time, moving
// between them through `RECORDERS`. It's `Send` anyway on Windows and Linux.
unsafe impl Send for Recorder {}

pub struct Recording {
    /// What's being recorded, in global physical pixels (the selection
    /// clipped to the monitors and rounded down to even sizes).
    pub rect: Rect,
    flags: Arc<Flags>,
    /// Recording time, which the sound follows and the bar shows.
    clock: Arc<Mutex<Clock>>,
    thread: Option<JoinHandle<()>>,
}

#[derive(Default)]
struct Flags {
    stop: AtomicBool,
    pause: AtomicBool,
    /// Throw the recording away instead of saving it.
    abort: AtomicBool,
    /// The encoder has started and time is running: it's really recording.
    live: AtomicBool,
}

/// The sound sources' samples on their way to the encoder.
struct Sound {
    chunks: Receiver<Chunk>,
    mixer: Mixer,
}

impl Sound {
    /// The mix of what has arrived from every source.
    fn mixed(&mut self) -> Vec<f32> {
        for (track, samples) in self.chunks.try_iter() {
            self.mixer.push(track, &samples);
        }
        self.mixer.take()
    }
}

/// A finished recording.
#[derive(Debug)]
pub struct Recorded {
    pub path: PathBuf,
    /// The first frame, for a preview.
    pub first_frame: RgbaImage,
    /// Saved, but not quite as asked (e.g. without sound).
    pub warning: Option<String>,
}

/// Where to save a recording. The file's name is only picked once it starts,
/// as that needs the folder, and a network drive that's gone takes 20
/// seconds to say so.
pub struct SaveAs {
    pub naming: Naming,
    pub context: naming::Context,
    pub extension: &'static str,
}

/// The files of recordings being made, which may not be there yet.
static TAKEN: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// A recording's file, which no other recording is given until this goes.
struct Taken(PathBuf);

impl Taken {
    /// Picks the file and makes its folder.
    fn pick(to: &SaveAs) -> Result<Self, String> {
        let out = to.naming.path_where(&to.context, to.extension, |p| {
            // Taken before looking for it: another recording may be about to
            // make it, or have made it and let go of the name since.
            let mut taken = TAKEN.lock().unwrap();
            if taken.iter().any(|t| t == p) {
                return None;
            }
            taken.push(p.to_owned());
            // Not held while a slow drive answers.
            drop(taken);
            // Let go of if it's there, or if another name is picked.
            let file = Self(p.to_owned());
            (!file.exists()).then_some(file)
        });
        if let Some(dir) = out.parent() {
            // Looked at too, as making a share that's gone "works" (there's
            // no folder above it to make it in).
            std::fs::create_dir_all(dir)
                .and_then(|()| std::fs::metadata(dir))
                .map_err(|e| format!("can't get to the save folder, {}: {e}", dir.display()))?;
        }
        Ok(out)
    }
}

impl Drop for Taken {
    fn drop(&mut self) {
        TAKEN.lock().unwrap().retain(|t| *t != self.0);
    }
}

impl std::ops::Deref for Taken {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}

/// Picks the recording's file on a thread, unless `recording` has been
/// dropped by the time the drive has got to it.
fn pick_file(to: SaveAs, recording: &Arc<AtomicU64>) -> Receiver<Result<Taken, String>> {
    let (tx, picked) = mpsc::channel();
    in_turn("recording folder", drive(&to.naming.dir), recording, move || {
        let _ = tx.send(Taken::pick(&to));
    });
    picked
}

/// Waits for the recording's file to be picked, doing `meanwhile` now and
/// then if that takes long. Stopped first, there's nothing recorded to save,
/// and the drive may not answer for a while yet: an error, or `None` if it
/// was to be thrown away regardless.
fn wait_for_file(
    picked: &Receiver<Result<Taken, String>>,
    flags: &Flags,
    mut meanwhile: impl FnMut(),
) -> Result<Option<Taken>, String> {
    loop {
        match picked.recv_timeout(Duration::from_millis(30)) {
            Ok(file) => return file.map(Some),
            Err(RecvTimeoutError::Disconnected) => return Err("couldn't look at the save folder".into()),
            Err(RecvTimeoutError::Timeout) if flags.abort.load(Ordering::Relaxed) => return Ok(None),
            Err(RecvTimeoutError::Timeout) if flags.stop.load(Ordering::Relaxed) => {
                return Err("nothing was recorded, as the save folder hadn't answered when it was stopped".into());
            }
            Err(RecvTimeoutError::Timeout) => meanwhile(),
        }
    }
}

/// Waits for the sound's devices to open, like `wait_for_file`: macOS holds
/// that up while it asks whether snapr may record sound.
fn wait_for_sound(
    opening: Vec<Opening>,
    flags: &Flags,
    mut meanwhile: impl FnMut(),
) -> Result<Option<Vec<Capture>>, String> {
    let opened = Opening::wait_for(opening, || {
        meanwhile();
        !flags.abort.load(Ordering::Relaxed) && !flags.stop.load(Ordering::Relaxed)
    });
    match opened {
        Some(captures) => captures.map(Some),
        None if flags.abort.load(Ordering::Relaxed) => Ok(None),
        None => Err("nothing was recorded, as the sound hadn't started when it was stopped".into()),
    }
}

/// Waits out a pause before the screen is first captured, as what's on it
/// meanwhile stays out of the video. Stopped first, there's nothing recorded.
fn wait_for_resume(flags: &Flags) -> Result<(), String> {
    while flags.pause.load(Ordering::Relaxed) {
        if flags.stop.load(Ordering::Relaxed) {
            return Err("nothing was recorded, as it was paused from the start".into());
        }
        thread::sleep(Duration::from_millis(30));
    }
    Ok(())
}

/// Called with the saved recording, `None` if it was aborted.
pub type Done = Box<dyn FnOnce(Result<Option<Recorded>, String>) + Send>;

/// Saved recordings, by id, that the event loop hasn't been told of. It never
/// is of one that's only finished as snapr quits.
#[derive(Clone, Default)]
pub struct Untold(Arc<Mutex<Vec<(u64, PathBuf)>>>);

impl Untold {
    /// A `Done` for recording `id`: notes where it's saved, then calls `tell`.
    pub fn noting(&self, id: u64, tell: impl FnOnce(Result<Option<Recorded>, String>) + Send + 'static) -> Done {
        let saved = self.0.clone();
        Box::new(move |result| {
            if let Ok(Some(r)) = &result {
                saved.lock().unwrap().push((id, r.path.clone()));
            }
            tell(result);
        })
    }

    /// The event loop has been told of recording `id`.
    pub fn told(&self, id: u64) {
        self.0.lock().unwrap().retain(|(i, _)| *i != id);
    }

    /// The rest, as snapr quits.
    pub fn take(&self) -> Vec<PathBuf> {
        std::mem::take(&mut *self.0.lock().unwrap()).into_iter().map(|(_, path)| path).collect()
    }
}

impl Recording {
    /// Starts recording `rect` (global physical pixels) at `fps`, saved as
    /// `out` says.
    /// With `hdr`, a display in HDR mode is recorded in HDR10 (Windows, MP4,
    /// with a GPU encoder; otherwise in SDR). With `av1`, an MP4 is AV1
    /// rather than H.264 (Windows, with a GPU encoder; otherwise H.264).
    /// `with_ffmpeg` encodes other recordings with FFmpeg rather than the
    /// system's encoder (Windows and macOS; Linux always uses it), falling
    /// back to the system's when FFmpeg can't be run.
    /// The encoder starts in the background (see [`Recording::live`]);
    /// `done` is called from the recording thread once the file is written,
    /// or if it couldn't start.
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        rect: Rect,
        fps: u32,
        ffmpeg: &encode::FfmpegConfig,
        with_ffmpeg: bool,
        audio: &[Source],
        show_cursor: bool,
        #[allow(unused_variables)] hdr: bool,
        #[allow(unused_variables)] av1: bool,
        out: SaveAs,
        done: Done,
    ) -> Result<Self, String> {
        let mut area = area_for(rect)?;
        // Until the file is picked only its kind is known.
        #[cfg(windows)]
        let kind = PathBuf::from("recording").with_extension(out.extension);
        // Dropped with the recording thread.
        let recording = Arc::default();
        let picked = pick_file(out, &recording);
        // HDR capture is of one display.
        #[cfg(windows)]
        let hdr_display = match area.pieces.as_slice() {
            [piece] if hdr && !encode::is_webm(&kind) => crate::hdr::displays()
                .iter()
                .any(|d| (d.rect.x, d.rect.y) == piece.origin)
                .then_some((piece.origin, piece.region)),
            _ => None,
        };
        #[cfg(not(windows))]
        let hdr_display: Option<((i32, i32), Rect)> = None;
        // The usual capture starts right away, so frame 0 is the screen as
        // it is now. HDR capture starts on the recording thread (its
        // objects stay on one thread).
        let hdr = hdr_display.is_some();
        let screen = if hdr {
            None
        } else {
            let (started, screen) = start_screen(area, rect, fps, show_cursor)?;
            area = started;
            Some(screen)
        };
        let region = area.rect;
        drop(area);

        // The audio devices are opened before the video starts, so a missing
        // microphone stops the recording before it begins. The recording
        // thread waits for them.
        let clock = Arc::new(Mutex::new(Clock::default()));
        let (chunk_tx, chunks) = mpsc::channel();
        let mut opening = Vec::new();
        for (i, source) in audio.iter().enumerate() {
            match Capture::open(source, i, chunk_tx.clone(), clock.clone()) {
                Ok(o) => opening.push(o),
                Err(e) => {
                    if let Some(s) = screen {
                        s.release();
                    }
                    return Err(e);
                }
            }
        }
        drop(chunk_tx);
        let format = VideoFormat {
            width: region.w,
            height: region.h,
            fps,
        };
        let ffmpeg = ffmpeg.clone();
        let with_ffmpeg = with_ffmpeg && cfg!(any(windows, target_os = "macos"));
        let flags = Arc::new(Flags::default());
        let thread_flags = flags.clone();
        let thread_clock = clock.clone();
        let thread = thread::Builder::new()
            .name("record".into())
            .spawn(move || {
                let _recording = recording;
                let mut screen = screen;
                let mut meanwhile = || {
                    if let Some(s) = &mut screen {
                        s.keep_up(thread_flags.pause.load(Ordering::Relaxed));
                    }
                };
                let ready = wait_for_file(&picked, &thread_flags, &mut meanwhile).and_then(|file| {
                    let Some(file) = file else { return Ok(None) };
                    let captures = wait_for_sound(opening, &thread_flags, &mut meanwhile)?;
                    Ok(captures.map(|captures| (file, captures)))
                });
                let (out, captures) = match ready {
                    Ok(Some(ready)) => ready,
                    none => {
                        if let Some(s) = screen {
                            s.release();
                        }
                        return done(none.map(|_| None));
                    }
                };
                let mut sound = (!captures.is_empty()).then(|| {
                    let formats: Vec<_> = captures
                        .iter()
                        .map(|c| encode::AudioFormat {
                            sample_rate: c.sample_rate,
                            channels: c.channels,
                        })
                        .collect();
                    Sound {
                        chunks,
                        mixer: Mixer::new(&formats, encode::required_sample_rate(&out)),
                    }
                });
                // The encoder stays on this thread (Media Foundation is set
                // up per thread).
                let audio_format = sound.as_ref().map(|s| s.mixer.format());
                let mut warning = None;
                #[cfg(windows)]
                let hdr_source = hdr_display.map(|(origin, on_display)| {
                    wait_for_resume(&thread_flags)
                        .and_then(|()| open_hdr(origin, on_display, &out, format, audio_format))
                        .inspect_err(|e| warning = Some(format!("recorded in SDR: {e}")))
                        .ok()
                });
                #[cfg(not(windows))]
                let hdr_source: Option<Option<Opened>> = None;
                let opened = match hdr_source.flatten() {
                    Some(opened) => Ok(opened),
                    None => (|| {
                        let screen = match screen {
                            Some(s) => s,
                            // HDR didn't work out: the usual capture.
                            None => {
                                wait_for_resume(&thread_flags)?;
                                let area = area_for(rect)?;
                                if area.rect != region {
                                    return Err("the screens changed".into());
                                }
                                ScreenFrames::start(&area, fps, show_cursor)?
                            }
                        };
                        let first = screen.picture();
                        #[cfg(windows)]
                        let av1_encoder = (av1 && !encode::is_webm(&out)).then(|| {
                            encode::open_av1(&out, format, audio_format)
                                .inspect_err(|e| warning = Some(format!("recorded in H.264: {e}")))
                                .ok()
                        });
                        #[cfg(not(windows))]
                        let av1_encoder: Option<Option<Box<dyn Encoder>>> = None;
                        let encoder = av1_encoder.flatten().or_else(|| {
                            with_ffmpeg.then(|| {
                                encode::open_ffmpeg(&out, format, audio_format, &ffmpeg)
                                    .inspect_err(|e| warning = Some(format!("recorded with the system's encoder: {e}")))
                                    .ok()
                            })?
                        });
                        let opened = match encoder {
                            Some(e) => Ok(e),
                            None => encode::open(&out, format, audio_format, &ffmpeg),
                        };
                        match opened {
                            Ok(e) => Ok((Box::new(screen) as Box<dyn Frames>, e, first)),
                            Err(e) => {
                                screen.release();
                                Err(e)
                            }
                        }
                    })(),
                };
                let (mut frames, mut encoder, first_frame) = match opened {
                    Ok(o) => o,
                    Err(e) => {
                        drop(captures);
                        let abort = thread_flags.abort.load(Ordering::Relaxed);
                        return done(if abort { Ok(None) } else { Err(e) });
                    }
                };
                // The pointer is drawn in at its global position, relative
                // to the region's top-left corner.
                let cursor_origin = show_cursor.then_some((region.x, region.y));
                let result = pump(
                    frames.as_mut(),
                    fps,
                    cursor_origin,
                    encoder.as_mut(),
                    sound.as_mut(),
                    &thread_flags,
                    &thread_clock,
                );
                frames.release();
                // The sources pad their sound to the end of the recording
                // as they stop; then the last of it goes in.
                for capture in captures {
                    if let Err(e) = capture.finish() {
                        warning = Some(format!("some audio wasn't recorded: {e}"));
                    }
                }
                let result = result.and_then(|()| match &mut sound {
                    Some(s) => {
                        let mut rest = s.mixed();
                        rest.extend(s.mixer.take_rest());
                        encoder.audio(&rest)
                    }
                    None => Ok(()),
                });
                if thread_flags.abort.load(Ordering::Relaxed) {
                    drop(encoder);
                    let _ = std::fs::remove_file(&*out);
                    return done(Ok(None));
                }
                // The first frame went in once it's live.
                let wrote_frames = thread_flags.live.load(Ordering::Relaxed);
                match finish_file(encoder, &out, result, wrote_frames) {
                    Ok(w) => warning = w.or(warning),
                    Err(e) => return done(Err(e)),
                }
                crate::thumbnail::save_poster(&out, &first_frame);
                done(Ok(Some(Recorded {
                    path: out.0.clone(),
                    first_frame,
                    warning,
                })));
            })
            .map_err(|e| format!("couldn't start recording thread: {e}"))?;
        Ok(Self {
            rect: region,
            flags,
            clock,
            thread: Some(thread),
        })
    }

    /// Whether it's really recording yet, rather than still starting the
    /// encoder (which can take a second or two, e.g. FFmpeg or a GPU's).
    pub fn live(&self) -> bool {
        self.flags.live.load(Ordering::Relaxed)
    }

    /// The time recorded so far, for the bar to show.
    pub fn clock(&self) -> Arc<Mutex<Clock>> {
        self.clock.clone()
    }

    /// Stops recording; the file is finished in the background. Keep this
    /// until it's done: dropping it waits for the file, so that quitting
    /// meanwhile doesn't cut it off.
    pub fn stop(&mut self) {
        self.flags.stop.store(true, Ordering::Relaxed);
    }

    /// Stops recording and deletes what was recorded.
    pub fn abort(&mut self) {
        self.flags.abort.store(true, Ordering::Relaxed);
        self.stop();
    }

    pub fn set_paused(&self, paused: bool) {
        self.flags.pause.store(paused, Ordering::Relaxed);
        self.clock.lock().unwrap().set_paused(paused);
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        self.flags.stop.store(true, Ordering::Relaxed);
        // Let the encoder finish the file when snapr quits mid-recording, or
        // before a stopped one is done.
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// What a recording of a selection covers.
struct Area {
    /// The selection clipped to the screens, with an even width and height
    /// (as yuv420p needs), in global physical pixels.
    rect: Rect,
    /// Each monitor it's on.
    pieces: Vec<Piece>,
}

/// The part of a recording on one monitor.
struct Piece {
    /// Not on Windows, which has its own capture (see `dxgi`).
    #[cfg_attr(windows, allow(dead_code))]
    screen: Screen,
    /// The monitor's top-left corner.
    origin: (i32, i32),
    /// The part, relative to the monitor.
    region: Rect,
}

/// Where a monitor's pictures come from.
enum Screen {
    #[cfg_attr(windows, allow(dead_code))]
    Xcap(Monitor),
    /// A wlroots compositor's output, by name (see `wayland`).
    #[cfg(target_os = "linux")]
    Wlr(String),
}

impl Piece {
    /// Where the part goes in a picture of `rect`.
    fn at(&self, rect: Rect) -> (u32, u32) {
        (
            (self.origin.0 + self.region.x - rect.x) as u32,
            (self.origin.1 + self.region.y - rect.y) as u32,
        )
    }
}

/// `rect` clipped to the monitors, and the part of it on each. Gaps
/// between monitors inside it come out black. On a wlroots compositor the
/// monitors are its outputs, placed as the overlays were (xcap's come from
/// XWayland, which has them elsewhere when any is scaled).
fn area_for(rect: Rect) -> Result<Area, String> {
    #[cfg(target_os = "linux")]
    if let Some(outputs) = crate::wayland::screencopy_outputs() {
        let bounds = outputs.into_iter().map(|o| (Screen::Wlr(o.name), o.rect)).collect();
        match area_in(rect, bounds) {
            Ok(area) => return Ok(area),
            Err(e) => eprintln!("recording: {e} by the compositor's account; asking xcap"),
        }
    }
    xcap_area_for(rect)
}

/// `area_for` with xcap's monitors.
fn xcap_area_for(rect: Rect) -> Result<Area, String> {
    let monitors = Monitor::all().map_err(|e| format!("couldn't list monitors: {e}"))?;
    let bounds = crate::capture::monitor_bounds(&monitors);
    let bounds = monitors
        .into_iter()
        .zip(bounds)
        .filter_map(|(m, bounds)| {
            let bounds = bounds.ok()?;
            // macOS gives monitors in points. The selection is in the pixels
            // `capture::capture_all` puts monitors in (each at its point
            // position times its own scale, then untangled below), as are
            // the recorder's frames.
            #[cfg(target_os = "macos")]
            let (bounds, scale) = {
                let s = m.scale_factor().ok()?;
                (in_pixels(bounds, s), s as f64)
            };
            #[cfg(not(target_os = "macos"))]
            let scale = 1.0;
            Some((Screen::Xcap(m), bounds, scale))
        })
        .collect::<Vec<_>>();
    // Where mixed scales overlap, placed as the overlays are (at one scale,
    // as everywhere but macOS, nothing moves).
    let placed = crate::capture::untangle(&bounds.iter().map(|(_, b, s)| (*b, *s)).collect::<Vec<_>>());
    let bounds = bounds.into_iter().zip(placed).map(|((screen, ..), b)| (screen, b)).collect();
    area_in(rect, bounds)
}

/// A rect in points, as macOS gives monitors, in pixels at `scale`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn in_pixels(r: Rect, scale: f32) -> Rect {
    let px = |v: f32| (v * scale).round();
    Rect {
        x: px(r.x as f32) as i32,
        y: px(r.y as f32) as i32,
        w: px(r.w as f32) as u32,
        h: px(r.h as f32) as u32,
    }
}

/// The points to ask macOS for to get `region` (pixels on a monitor at
/// `scale`, relative to it) on a monitor `size` points big, and where
/// `region` is in the picture that comes back.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn in_points(region: Rect, scale: f32, size: (u32, u32)) -> (Rect, Rect) {
    let s = scale.max(f32::MIN_POSITIVE);
    let x0 = ((region.x as f32 / s).floor().max(0.0) as u32).min(size.0);
    let y0 = ((region.y as f32 / s).floor().max(0.0) as u32).min(size.1);
    let x1 = ((region.right() as f32 / s).ceil() as u32).clamp(x0, size.0);
    let y1 = ((region.bottom() as f32 / s).ceil() as u32).clamp(y0, size.1);
    let points = Rect {
        x: x0 as i32,
        y: y0 as i32,
        w: x1 - x0,
        h: y1 - y0,
    };
    let within = Rect {
        x: (region.x - (x0 as f32 * s).round() as i32).max(0),
        y: (region.y - (y0 as f32 * s).round() as i32).max(0),
        ..region
    };
    (points, within)
}

/// `area_for` with these monitors and their bounds.
fn area_in(rect: Rect, bounds: Vec<(Screen, Rect)>) -> Result<Area, String> {
    let clipped = bounds
        .iter()
        .filter_map(|(_, b)| rect.intersect(b))
        .reduce(|a, b| a.union(&b))
        .ok_or("the region isn't on any monitor")?;
    let rect = Rect {
        w: clipped.w & !1,
        h: clipped.h & !1,
        ..clipped
    };
    if rect.w < 2 || rect.h < 2 {
        return Err("the region is too small to record".into());
    }
    let pieces = bounds
        .into_iter()
        .filter_map(|(screen, b)| {
            let c = rect.intersect(&b)?;
            Some(Piece {
                screen,
                origin: (b.x, b.y),
                region: Rect {
                    x: c.x - b.x,
                    y: c.y - b.y,
                    ..c
                },
            })
        })
        .collect();
    Ok(Area { rect, pieces })
}

/// Starts capturing `area` (frame 0 now). Where the compositor's
/// screencopy doesn't work out, the selection `rect` through xcap instead.
#[cfg_attr(not(target_os = "linux"), allow(unused_variables))]
fn start_screen(area: Area, rect: Rect, fps: u32, cursor: bool) -> Result<(Area, ScreenFrames), String> {
    match ScreenFrames::start(&area, fps, cursor) {
        Ok(screen) => Ok((area, screen)),
        #[cfg(target_os = "linux")]
        Err(e) if area.pieces.iter().any(|p| matches!(p.screen, Screen::Wlr(_))) => {
            eprintln!("recording through screencopy failed: {e}; trying xcap");
            let fallback = || -> Result<(Area, ScreenFrames), String> {
                let area = xcap_area_for(rect)?;
                let screen = ScreenFrames::start(&area, fps, cursor)?;
                Ok((area, screen))
            };
            fallback().map_err(|x| format!("{e} (and through xcap: {x})"))
        }
        Err(e) => Err(e),
    }
}

#[cfg(not(windows))]
fn take_recorder(monitor: &Monitor, id: u32) -> Result<(Recorder, Receiver<Frame>), String> {
    if let Some(r) = RECORDERS
        .lock()
        .unwrap()
        .get_or_insert_with(HashMap::new)
        .remove(&id)
    {
        return Ok(r);
    }
    monitor
        .video_recorder()
        .map(|(recorder, frames)| (Recorder(recorder), frames))
        .map_err(|e| format!("screen recording isn't available: {e}"))
}

fn put_recorder(id: u32, recorder: Recorder, frames: Receiver<Frame>) {
    RECORDERS
        .lock()
        .unwrap()
        .get_or_insert_with(HashMap::new)
        .insert(id, (recorder, frames));
}

/// Where a recording's pictures come from.
trait Frames {
    /// The frames' width and height.
    fn size(&self) -> (u32, u32);
    /// Takes in the newest picture of the screen; `true` if it changed.
    fn update(&mut self) -> Result<bool, String>;
    /// Keeps up with the screen while paused, without taking it in before
    /// the next `update`.
    fn skip(&mut self);
    /// The frame to encode now, in the encoder's format, with the pointer
    /// drawn in at `cursor` (its top-left, relative to the region).
    fn frame(&mut self, cursor: Option<((i32, i32), &cursor::Image)>) -> &[u8];
    /// What `frame` last gave.
    fn last(&self) -> &[u8];
    /// Stops capturing.
    fn release(self: Box<Self>) {}
}

/// Each monitor's picture of the region, put together: RGBA.
struct ScreenFrames {
    parts: Vec<Part>,
    /// The picture's width and height.
    size: (u32, u32),
    /// The screen as last captured, and what's sent: that plus the pointer.
    latest: Vec<u8>,
    out: Vec<u8>,
    /// Whether the last frame sent was `out`, with the pointer drawn in.
    pointer_in: bool,
    /// Whether `skip` was called since the last `update`, and when `update`
    /// first was again.
    skipping: bool,
    resumed_at: Option<Instant>,
}

/// How long after it's resumed frames may still come in from the pause.
const LAG: Duration = Duration::from_millis(100);

/// One monitor's share of the picture.
struct Part {
    feed: Feed,
    /// What's recorded, relative to the monitor.
    region: Rect,
    /// Where it goes in the picture.
    at: (u32, u32),
    /// What came in while it wasn't wanted, for once it is: a screen that
    /// has been still since then sends nothing more.
    skipped: Skipped,
}

#[derive(Default)]
struct Skipped {
    /// The newest frame.
    frame: Option<Frame>,
    /// The duplication's picture changed.
    #[cfg(windows)]
    changed: bool,
}

impl Part {
    fn new(feed: Feed, region: Rect, at: (u32, u32)) -> Self {
        Self { feed, region, at, skipped: Skipped::default() }
    }
}

/// Where a part's pictures come from.
enum Feed {
    /// Whole-monitor frames, with what sends them (`None` when they come
    /// from elsewhere, in tests).
    #[cfg_attr(all(windows, not(test)), allow(dead_code))]
    Frames(Option<Producer>, Receiver<Frame>),
    /// The region, from snapr's own duplication of the display (see `dxgi`).
    #[cfg(windows)]
    Dxgi(crate::dxgi::Duplicator),
}

/// What sends a part's frames, to stop once done.
#[cfg_attr(windows, allow(dead_code))]
enum Producer {
    /// xcap's recorder, with its monitor's id to hand it back under.
    Xcap(Recorder, u32),
    /// The compositor's screencopy, which stops when dropped.
    #[cfg(target_os = "linux")]
    Wlr(crate::wayland::Recorder),
}

impl ScreenFrames {
    /// Captures the area now (frame 0) and starts capturing its monitors,
    /// at up to `fps` frames a second where that's up to snapr. With
    /// `cursor`, the capture draws in the mouse pointer where it can (a
    /// wlroots compositor's); elsewhere `pump` does.
    #[cfg_attr(not(target_os = "linux"), allow(unused_variables))]
    fn start(area: &Area, fps: u32, cursor: bool) -> Result<Self, String> {
        let size = (area.rect.w, area.rect.h);
        // Opaque black, which is what's left in gaps between monitors.
        let mut first: Vec<u8> = [0, 0, 0, 255].repeat((size.0 * size.1) as usize);
        let mut parts = Vec::new();
        let mut started = || -> Result<(), String> {
            for piece in &area.pieces {
                let region = piece.region;
                let at = piece.at(area.rect);
                #[cfg_attr(target_os = "macos", allow(unused_variables))]
                let whole = Rect { x: 0, y: 0, ..region };
                #[cfg(windows)]
                let feed = {
                    let duplicator = crate::dxgi::Duplicator::new(piece.origin, region)?;
                    crop_into(duplicator.picture(), (region.w, region.h), whole, &mut first, size.0, at);
                    Feed::Dxgi(duplicator)
                };
                #[cfg(not(windows))]
                let feed = match &piece.screen {
                    Screen::Xcap(monitor) => {
                        // macOS takes the region in points and gives back
                        // pixels.
                        #[cfg(target_os = "macos")]
                        let (ask, within) = {
                            let scale = monitor.scale_factor().map_err(|e| e.to_string())?;
                            let points = (
                                monitor.width().map_err(|e| e.to_string())?,
                                monitor.height().map_err(|e| e.to_string())?,
                            );
                            in_points(region, scale, points)
                        };
                        #[cfg(not(target_os = "macos"))]
                        let (ask, within) = (region, whole);
                        // On X11 xcap refuses regions past the monitor's
                        // size divided by the scale.
                        #[cfg(target_os = "linux")]
                        let (whole_monitor, within) = match crate::portal::wayland() {
                            true => (false, within),
                            false => (true, region),
                        };
                        #[cfg(not(target_os = "linux"))]
                        let whole_monitor = false;
                        let shot = if whole_monitor {
                            monitor.capture_image()
                        } else {
                            monitor.capture_region(ask.x as u32, ask.y as u32, ask.w, ask.h)
                        }
                        .map_err(crate::capture::failure)?;
                        crop_into(&shot, shot.dimensions(), within, &mut first, size.0, at);
                        let id = monitor.id().map_err(|e| e.to_string())?;
                        let (recorder, frames) = take_recorder(monitor, id)?;
                        // Frames left over from the last recording on this monitor.
                        while frames.try_recv().is_ok() {}
                        if let Err(e) = recorder.0.start() {
                            put_recorder(id, recorder, frames);
                            return Err(format!("couldn't start recording: {e}"));
                        }
                        Feed::Frames(Some(Producer::Xcap(recorder, id)), frames)
                    }
                    #[cfg(target_os = "linux")]
                    Screen::Wlr(name) => {
                        let (recorder, frames, shot) = crate::wayland::Recorder::start(name, fps, cursor)
                            .map_err(|e| format!("couldn't record {name}: {e}"))?;
                        crop_into(&shot.raw, (shot.width, shot.height), region, &mut first, size.0, at);
                        Feed::Frames(Some(Producer::Wlr(recorder)), frames)
                    }
                };
                parts.push(Part::new(feed, region, at));
            }
            Ok(())
        };
        let result = started();
        let screen = Self::new(parts, size, first);
        match result {
            Ok(()) => Ok(screen),
            Err(e) => {
                screen.release();
                Err(e)
            }
        }
    }

    fn new(parts: Vec<Part>, size: (u32, u32), first: Vec<u8>) -> Self {
        Self {
            parts,
            size,
            out: first.clone(),
            latest: first,
            pointer_in: false,
            skipping: false,
            resumed_at: None,
        }
    }

    /// Until it starts: the first frame is the screen as it is then, but
    /// nothing from while it was paused, and frames don't pile up.
    fn keep_up(&mut self, paused: bool) {
        if paused {
            self.skip();
        } else {
            let _ = self.update();
        }
    }

    fn picture(&self) -> RgbaImage {
        RgbaImage::from_raw(self.size.0, self.size.1, self.latest.clone()).expect("region-sized")
    }

    fn release(self) {
        for part in self.parts {
            match part.feed {
                Feed::Frames(Some(Producer::Xcap(recorder, id)), frames) => {
                    let _ = recorder.0.stop();
                    // Kept for the next recording: don't keep the frames
                    // that came in before it stopped (full-screen pictures)
                    // with it.
                    while frames.try_recv().is_ok() {}
                    put_recorder(id, recorder, frames);
                }
                // It stops as it's dropped.
                #[cfg(target_os = "linux")]
                Feed::Frames(Some(Producer::Wlr(recorder)), _) => drop(recorder),
                _ => {}
            }
        }
    }
}

impl Frames for ScreenFrames {
    fn size(&self) -> (u32, u32) {
        self.size
    }

    fn update(&mut self) -> Result<bool, String> {
        let mut changed = false;
        // The newest frame may be from during the pause, with the one that
        // replaces it still on its way.
        if std::mem::take(&mut self.skipping) {
            self.resumed_at = Some(Instant::now());
        }
        let settled = self.resumed_at.is_none_or(|t| t.elapsed() >= LAG);
        for part in &mut self.parts {
            match &mut part.feed {
                Feed::Frames(_, frames) => {
                    part.skipped.frame = frames.try_iter().last().or(part.skipped.frame.take());
                    if settled && let Some(frame) = part.skipped.frame.take() {
                        let frame_size = (frame.width, frame.height);
                        crop_into(&frame.raw, frame_size, part.region, &mut self.latest, self.size.0, part.at);
                        changed = true;
                    }
                }
                #[cfg(windows)]
                Feed::Dxgi(duplicator) => {
                    let skipped = std::mem::take(&mut part.skipped.changed);
                    if duplicator.poll()? || skipped {
                        let (w, h) = (part.region.w, part.region.h);
                        let whole = Rect { x: 0, y: 0, ..part.region };
                        crop_into(duplicator.picture(), (w, h), whole, &mut self.latest, self.size.0, part.at);
                        changed = true;
                    }
                }
            }
        }
        Ok(changed)
    }

    fn skip(&mut self) {
        self.skipping = true;
        // Keep up with the screen, so frames nobody wants don't pile up.
        for part in &mut self.parts {
            match &mut part.feed {
                Feed::Frames(_, frames) => {
                    if let Some(frame) = frames.try_iter().last() {
                        part.skipped.frame = Some(frame);
                    }
                }
                #[cfg(windows)]
                Feed::Dxgi(duplicator) => part.skipped.changed |= duplicator.poll().unwrap_or(false),
            }
        }
    }

    fn frame(&mut self, cursor: Option<((i32, i32), &cursor::Image)>) -> &[u8] {
        self.pointer_in = cursor.is_some();
        if let Some((at, image)) = cursor {
            self.out.copy_from_slice(&self.latest);
            cursor::blend(&mut self.out, self.size.0, self.size.1, image, at);
        }
        self.last()
    }

    fn last(&self) -> &[u8] {
        if self.pointer_in { &self.out } else { &self.latest }
    }

    fn release(self: Box<Self>) {
        ScreenFrames::release(*self)
    }
}

/// HDR capture (half floats), sent as P010 to an HDR encoder.
#[cfg(windows)]
struct HdrFrames {
    duplicator: crate::hdr::Duplicator,
    size: (u32, u32),
    out: Vec<u8>,
}

#[cfg(windows)]
impl Frames for HdrFrames {
    fn size(&self) -> (u32, u32) {
        self.size
    }

    fn update(&mut self) -> Result<bool, String> {
        self.duplicator.poll()
    }

    fn skip(&mut self) {
        let _ = self.duplicator.poll();
    }

    fn frame(&mut self, cursor: Option<((i32, i32), &cursor::Image)>) -> &[u8] {
        self.duplicator.p010(cursor, &mut self.out);
        &self.out
    }

    fn last(&self) -> &[u8] {
        &self.out
    }
}

/// Starts HDR capture of `region` on the display at `origin` and an HDR
/// encoder for it, with the first picture tone-mapped for a preview.
#[cfg(windows)]
fn open_hdr(
    origin: (i32, i32),
    region: Rect,
    out: &std::path::Path,
    format: VideoFormat,
    audio: Option<encode::AudioFormat>,
) -> Result<Opened, String> {
    let display = crate::hdr::displays()
        .into_iter()
        .find(|d| (d.rect.x, d.rect.y) == origin)
        .ok_or("the display isn't in HDR mode any more")?;
    let duplicator = display.duplicate_region(region)?;
    let first = duplicator.sdr_picture();
    let info = encode::HdrInfo {
        peak_nits: duplicator.peak_nits,
        sdr_white_nits: duplicator.sdr_white_nits,
    };
    let encoder = encode::open_hdr(out, format, audio, info)?;
    let frames = HdrFrames {
        duplicator,
        size: (region.w, region.h),
        out: Vec::new(),
    };
    Ok((Box::new(frames), encoder, first))
}

/// Whether frames the encoder was too slow for are still sent, late, or left
/// out. Sending them keeps the frame rate constant, and is right after a slow
/// moment or while repeating a frame is quick. But where it takes as long as a
/// new one, it only puts the encoder further behind, so at most a tenth of the
/// time goes on it. (FFmpeg gets them all regardless: it takes frames at a
/// fixed rate.)
struct CatchUp {
    /// Seconds that may go on it now; below zero when it took longer.
    spare: f64,
    /// The least time sending a repeat, and a new picture, has taken.
    quickest: [f64; 2],
    /// How much longer than that it takes on average lately. Encoders queue
    /// frames, so it's not the frame that filled the queue that waits.
    wait: f64,
}

impl CatchUp {
    /// The picture stands still for about this long at most.
    const MOST: f64 = 0.1;

    fn new() -> Self {
        Self { spare: Self::MOST, quickest: [f64::MAX; 2], wait: 0.0 }
    }

    fn passed(&mut self, time: Duration) {
        self.spare = (self.spare + time.as_secs_f64() / 10.0).min(Self::MOST);
    }

    /// A frame has been sent, a `new` picture or not, and a `late` one or the
    /// first in a while.
    fn sent(&mut self, new: bool, late: bool, took: Duration) {
        let took = took.as_secs_f64();
        let quickest = self.quickest[new as usize].min(took);
        self.quickest[new as usize] = quickest;
        self.wait += ((took - quickest).min(Self::MOST) - self.wait) / 16.0;
        if late {
            self.spare = (self.spare - quickest - self.wait).max(-Self::MOST);
        }
    }

    /// Whether missed frames are left out, `spent` into sending them.
    fn leaves_out(&self, spent: Duration) -> bool {
        self.spare <= 0.0 || spent.as_secs_f64() > Self::MOST
    }
}

/// Feeds the encoder one frame per tick until stopped, repeating the latest
/// frame when the screen hasn't changed (DXGI only reports changes), and
/// with it the sound that has arrived. A frame that's the same as the one
/// before is only sent again, not drawn and converted again, so recording a
/// still screen takes little work. Time spent paused is left out of the
/// video. With `cursor_origin` (the region's global top-left corner), the
/// mouse pointer is drawn in. Starts `clock` along with the video. Frames
/// an encoder is too slow for are left out if it can do without (see
/// `CatchUp`).
fn pump(
    frames: &mut dyn Frames,
    fps: u32,
    cursor_origin: Option<(i32, i32)>,
    encoder: &mut dyn Encoder,
    mut sound: Option<&mut Sound>,
    flags: &Flags,
    clock: &Mutex<Clock>,
) -> Result<(), String> {
    let interval = Duration::from_secs_f64(1.0 / fps.max(1) as f64);
    let mut cursors = cursor::Cursors::new();
    let (width, height) = frames.size();
    // The pointer's image and where it goes, relative to the region, while
    // any of it is in there.
    let pointer = |cursors: &mut cursor::Cursors| -> Option<((i32, i32), cursor::Image)> {
        let origin = cursor_origin?;
        let (at, image) = cursors.current()?;
        let (x, y) = (at.0 - origin.0, at.1 - origin.1);
        let inside = x < width as i32 && y < height as i32 && x + image.width as i32 > 0 && y + image.height as i32 > 0;
        inside.then(|| ((x, y), image.clone()))
    };
    // Encoders take a moment to start, mostly on their first frame. Time
    // (the sound's too) starts once that's done, or the wait would be made
    // up for by repeating that frame: a freeze.
    // The pointer in the last frame sent.
    let mut drawn = pointer(&mut cursors);
    encoder.video(frames.frame(drawn.as_ref().map(|(at, i)| (*at, i))))?;
    let mut start = Instant::now();
    clock.lock().unwrap().start();
    flags.live.store(true, Ordering::Relaxed);
    let mut written: u64 = 1;
    // Whether the screen has changed since the last frame sent.
    let mut changed = false;
    let mut catch_up = CatchUp::new();
    let mut round = Instant::now();
    let due_by = |start: Instant| (start.elapsed().as_secs_f64() / interval.as_secs_f64()) as u64 + 1;
    loop {
        let stopping = flags.stop.load(Ordering::Relaxed);
        let paused = flags.pause.load(Ordering::Relaxed);
        if stopping {
            // Stopped while behind, one more round takes the video to the
            // end, with the screen as it was then. Not for an encoder that
            // needs every frame: that could take as long again.
            let behind = due_by(start) > written + 1;
            if !behind || flags.abort.load(Ordering::Relaxed) || !encoder.skip(0) {
                break;
            }
            // The sound ends here too, not once that's encoded.
            clock.lock().unwrap().set_paused(true);
        } else if paused {
            let paused_at = Instant::now();
            while flags.pause.load(Ordering::Relaxed) && !flags.stop.load(Ordering::Relaxed) {
                frames.skip();
                thread::sleep(Duration::from_millis(30));
            }
            start += paused_at.elapsed();
            // `skip` may have taken in changes.
            changed = true;
            continue;
        }
        // What's on the screen while paused stays out of the video.
        let hold = stopping && paused;
        if !hold {
            changed |= frames.update()?;
        }
        // Catch up if encoding fell behind, so the video keeps real time.
        let due = due_by(start);
        catch_up.passed(round.elapsed());
        round = Instant::now();
        // Since the first frame, which would have been sent anyway.
        let mut late: Option<Instant> = None;
        while written < due {
            let missed = due - written - 1;
            let spent = late.map_or(Duration::ZERO, |since| since.elapsed());
            if missed > 0 && catch_up.leaves_out(spent) && encoder.skip(missed) {
                // This one is the latest again.
                if late.is_some() && !hold {
                    changed |= frames.update()?;
                }
                written += missed;
            }
            let p = pointer(&mut cursors);
            let new = !hold && (changed || p != drawn);
            let began;
            if new {
                let frame = frames.frame(p.as_ref().map(|(at, i)| (*at, i)));
                began = Instant::now();
                encoder.video(frame)?;
                (drawn, changed) = (p, false);
            } else {
                began = Instant::now();
                encoder.repeat(frames.last())?;
            }
            catch_up.sent(new, late.is_some(), began.elapsed());
            late.get_or_insert_with(Instant::now);
            written += 1;
        }
        if let Some(sound) = &mut sound {
            encoder.audio(&sound.mixed())?;
        }
        if stopping {
            break;
        }
        let next = start + interval * written as u32;
        thread::sleep(next.saturating_duration_since(Instant::now()));
    }
    Ok(())
}

/// Finishes the file once recording has ended with `result`. When it went
/// wrong partway (a display unplugged, say) after `wrote_frames`, what was
/// recorded up to then is kept if the encoder can still finish the file,
/// with the error as the warning. Otherwise the file is deleted.
fn finish_file(
    encoder: Box<dyn Encoder>,
    out: &std::path::Path,
    result: Result<(), String>,
    wrote_frames: bool,
) -> Result<Option<String>, String> {
    let stopped_early = match result {
        Ok(()) => None,
        Err(e) if wrote_frames => Some(e),
        Err(e) => {
            drop(encoder);
            let _ = std::fs::remove_file(out);
            return Err(e);
        }
    };
    match encoder.finish() {
        Ok(w) => Ok(stopped_early.map(|e| format!("the recording stopped early: {e}")).or(w)),
        Err(f) => {
            let _ = std::fs::remove_file(out);
            Err(match stopped_early {
                Some(e) => format!("{e} (and what was recorded couldn't be saved: {f})"),
                None => f,
            })
        }
    }
}

/// Copies `region` out of a picture of a monitor (RGBA, `src_size`) into
/// `out`, a picture `width` pixels wide, with its top-left corner at `at`.
fn crop_into(src: &[u8], src_size: (u32, u32), region: Rect, out: &mut [u8], width: u32, at: (u32, u32)) {
    let (src_w, src_h) = (src_size.0 as usize, src_size.1 as usize);
    let row = region.w as usize * 4;
    let stride = width as usize * 4;
    for y in 0..region.h as usize {
        let src_y = region.y as usize + y;
        if src_y >= src_h {
            break;
        }
        let start = (src_y * src_w + region.x as usize) * 4;
        let len = row.min((src_w * 4).saturating_sub(region.x as usize * 4));
        let dst = (at.1 as usize + y) * stride + at.0 as usize * 4;
        if let (Some(src), Some(dst)) = (src.get(start..start + len), out.get_mut(dst..dst + len)) {
            dst.copy_from_slice(src);
        }
    }
}

/// Saves a test's recording as `file`.
#[cfg(test)]
pub fn save_as(file: &Path) -> SaveAs {
    SaveAs {
        naming: Naming {
            dir: file.parent().unwrap().into(),
            subdir: "".parse().unwrap(),
            name: file.file_stem().unwrap().to_str().unwrap().parse().unwrap(),
        },
        context: naming::Context::new(chrono::Local::now()),
        extension: if encode::is_webm(file) { "webm" } else { "mp4" },
    }
}

/// Records `rect` to `file` in the temp folder for as long as `during` runs,
/// for the tests that record the real screen.
#[cfg(test)]
fn record_live(file: &str, rect: Rect, audio: &[Source], hdr: bool, during: impl FnOnce(&mut Recording)) -> Recorded {
    let out = std::env::temp_dir().join(file);
    let _ = std::fs::remove_file(&out);
    let (tx, rx) = std::sync::mpsc::channel();
    let began = Instant::now();
    let done = Box::new(move |r| {
        let _ = tx.send(r);
    });
    let mut rec =
        Recording::start(rect, 30, &Default::default(), false, audio, true, hdr, false, save_as(&out), done).unwrap();
    println!("started in {:?}", began.elapsed());
    during(&mut rec);
    rec.stop();
    rx.recv_timeout(Duration::from_secs(20)).unwrap().unwrap().expect("not aborted")
}

/// Records two seconds with system audio to `file` in the temp folder,
/// pausing in the middle.
#[cfg(test)]
fn record_with_a_pause(file: &str) {
    let rect = Rect { x: 0, y: 0, w: 320, h: 200 };
    let recorded = record_live(file, rect, &[Source::System], false, |rec| {
        thread::sleep(Duration::from_secs(1));
        rec.set_paused(true);
        thread::sleep(Duration::from_millis(700));
        rec.set_paused(false);
        thread::sleep(Duration::from_secs(1));
    });
    assert_eq!(recorded.warning, None);
    assert!(std::fs::metadata(&recorded.path).unwrap().len() > 1000);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("target").join(name);
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    /// Quitting drops what's left of a recording: one that's been stopped
    /// but is still being finished isn't cut short, and one that was thrown
    /// away gets to delete its file.
    #[test]
    fn a_stopped_recording_is_finished_before_its_let_go_of() {
        let dir = folder("test-stop-then-quit");
        std::fs::create_dir_all(&dir).unwrap();
        for abort in [false, true] {
            let file = dir.join(format!("{abort}.mp4"));
            let flags = Arc::new(Flags::default());
            let (out, on) = (file.clone(), flags.clone());
            let (stopped, wait) = mpsc::channel();
            let thread = thread::spawn(move || {
                std::fs::write(&out, "half").unwrap();
                while !on.stop.load(Ordering::Relaxed) {
                    thread::sleep(Duration::from_millis(1));
                }
                // What the encoder has left to do, which stopping doesn't
                // wait for.
                wait.recv().unwrap();
                thread::sleep(Duration::from_millis(200));
                if on.abort.load(Ordering::Relaxed) {
                    std::fs::remove_file(&out).unwrap();
                } else {
                    std::fs::write(&out, "all of it").unwrap();
                }
            });
            let mut recording = Recording {
                rect: Rect { x: 0, y: 0, w: 2, h: 2 },
                flags,
                clock: Default::default(),
                thread: Some(thread),
            };
            if abort {
                recording.abort();
            } else {
                recording.stop();
            }
            stopped.send(()).unwrap();
            drop(recording);
            let left = std::fs::read_to_string(&file).ok();
            assert_eq!(left.as_deref(), (!abort).then_some("all of it"));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The far corner of each monitor of an X server with a scale set
    /// (`Xft.dpi`) can be recorded, as itself: `cargo test x11_ --
    /// --ignored`.
    #[test]
    #[ignore]
    #[cfg(target_os = "linux")]
    fn x11_records_to_the_edge_of_scaled_monitors() {
        assert!(!crate::portal::wayland(), "needs an X11 session");
        for m in crate::x11::Screen::connect().unwrap().monitors() {
            let corner = Rect { x: m.right() - 200, y: m.bottom() - 100, w: 200, h: 100 };
            let area = area_for(corner).unwrap();
            assert_eq!(area.rect, corner);
            let frames = ScreenFrames::start(&area, 30, false).unwrap();
            let (image, ..) = crate::capture::grab(&crate::capture::Target::Region(corner), false).unwrap();
            assert!(frames.picture() == image, "{m:?}");
            frames.release();
        }
    }

    /// One that's done only as snapr quits, once the event loop has stopped
    /// listening, is still there to add to Recent.
    #[test]
    fn a_recording_finished_while_quitting_isnt_forgotten() {
        let untold = Untold::default();
        let recorded = |name: &str| Recorded {
            path: name.into(),
            first_frame: RgbaImage::new(2, 2),
            warning: None,
        };
        let results = [Ok(Some(recorded("told.mp4"))), Ok(None), Err("no".into()), Ok(Some(recorded("last.mp4")))];
        let mut recordings = Vec::new();
        for (id, result) in results.into_iter().enumerate() {
            let flags = Arc::new(Flags::default());
            let (done, on) = (untold.noting(id as u64, |_| {}), flags.clone());
            let thread = thread::spawn(move || {
                while !on.stop.load(Ordering::Relaxed) {
                    thread::sleep(Duration::from_millis(1));
                }
                done(result);
            });
            recordings.push(Recording {
                rect: Rect { x: 0, y: 0, w: 2, h: 2 },
                flags,
                clock: Default::default(),
                thread: Some(thread),
            });
        }
        drop(recordings.remove(0));
        untold.told(0);
        assert!(untold.take().is_empty());
        // Quitting.
        drop(recordings);
        assert_eq!(untold.take(), [PathBuf::from("last.mp4")]);
    }

    /// However many are started at once, and whether or not their files are
    /// there yet.
    #[test]
    fn recordings_never_share_a_file() {
        let dir = folder("record-names");
        let file = dir.join("same.mp4");
        let picks: Vec<_> = (0..8)
            .map(|_| {
                let to = save_as(&file);
                thread::spawn(move || Taken::pick(&to).unwrap())
            })
            .collect();
        let taken: Vec<Taken> = picks.into_iter().map(|t| t.join().unwrap()).collect();
        assert!(dir.is_dir());
        let mut names: Vec<_> = taken.iter().map(|t| t.to_path_buf()).collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), 8);
        // Once they're over, a name is only taken if its file is there.
        std::fs::write(&file, "").unwrap();
        drop(taken);
        assert_eq!(*Taken::pick(&save_as(&file)).unwrap(), *dir.join("same-2.mp4"));
        std::fs::remove_file(&file).unwrap();
        assert_eq!(*Taken::pick(&save_as(&file)).unwrap(), *file);
    }

    /// Looking for a name asks about free ones it doesn't pick.
    #[test]
    fn only_the_picked_name_stays_taken() {
        let dir = folder("record-many-names");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("same.mp4");
        std::fs::write(&file, "").unwrap();
        for n in 2..=100 {
            std::fs::write(dir.join(format!("same-{n}.mp4")), "").unwrap();
        }
        let held = || {
            let taken = TAKEN.lock().unwrap();
            taken.iter().filter(|t| t.starts_with(&dir)).cloned().collect::<Vec<_>>()
        };
        let first = Taken::pick(&save_as(&file)).unwrap();
        assert_eq!(*first, *dir.join("same-101.mp4"));
        assert_eq!(held(), [first.to_path_buf()]);
        let second = Taken::pick(&save_as(&file)).unwrap();
        assert_eq!(*second, *dir.join("same-102.mp4"));
        drop((first, second));
        assert!(held().is_empty());
    }

    #[test]
    fn says_so_when_the_save_folder_cant_be_reached() {
        let dir = folder("record-no-folder");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("file"), "").unwrap();
        let recording = Arc::default();
        let picked = pick_file(save_as(&dir.join("file/a.mp4")), &recording);
        let e = wait_for_file(&picked, &Flags::default(), || {}).err().unwrap();
        assert!(e.starts_with("can't get to the save folder, "), "{e}");
    }

    /// Stopping, or quitting, while a drive doesn't answer doesn't wait for
    /// it, and what it says in the end is dropped, name and all.
    #[test]
    fn stops_while_the_folder_is_looked_for() {
        let file_path = folder("record-stopped").join("stopped.mp4");
        for abort in [false, true] {
            let (answer, picked) = mpsc::channel();
            let flags = Arc::new(Flags::default());
            let (thread_flags, (tx, done)) = (flags.clone(), mpsc::channel());
            let looks = Arc::new(AtomicU64::new(0));
            let thread_looks = looks.clone();
            let mut recording = Recording {
                rect: Rect { x: 0, y: 0, w: 2, h: 2 },
                flags,
                clock: Arc::default(),
                thread: Some(thread::spawn(move || {
                    let file = wait_for_file(&picked, &thread_flags, || {
                        thread_looks.fetch_add(1, Ordering::Relaxed);
                    });
                    drop(picked); // before it says it's done
                    tx.send(file.map(|f| f.is_some())).unwrap();
                })),
            };
            // It's waiting, however long a busy computer took to start it.
            let started = Instant::now();
            while looks.load(Ordering::Relaxed) == 0 {
                assert!(started.elapsed() < Duration::from_secs(20));
                thread::sleep(Duration::from_millis(1));
            }
            let quit = Instant::now();
            if abort {
                recording.abort();
            }
            drop(recording); // waits for its thread, unless aborted
            let file = done.recv_timeout(Duration::from_secs(20)).unwrap();
            assert!(quit.elapsed() < Duration::from_secs(5), "{:?}", quit.elapsed());
            match file {
                Err(e) => assert!(!abort && e.starts_with("nothing was recorded"), "{e}"),
                Ok(picked) => assert!(abort && !picked),
            }
            assert!(answer.send(Taken::pick(&save_as(&file_path))).is_err());
            assert!(!TAKEN.lock().unwrap().contains(&file_path));
        }
    }

    /// A recording stopped, thrown away or quit while the sound's devices
    /// are still opening is let go of there and then.
    #[test]
    fn stops_while_the_sound_is_opening() {
        for abort in [false, true] {
            let (_unanswered, asked) = mpsc::channel::<()>();
            let opens = Opening::of(|| Ok(()));
            let hangs = Opening::of(move || asked.recv().map_err(|e| e.to_string()));
            let flags = Flags::default();
            let mut looks = 0;
            let captures = wait_for_sound(vec![opens, hangs], &flags, || {
                looks += 1;
                if looks == 3 {
                    if abort { &flags.abort } else { &flags.stop }.store(true, Ordering::Relaxed);
                }
            });
            assert_eq!(looks, 3);
            match captures {
                Err(e) => assert!(!abort && e.starts_with("nothing was recorded"), "{e}"),
                Ok(captures) => assert!(abort && captures.is_none()),
            }
        }
    }

    /// How long starting a recording in `BENCH_FOLDER` holds up the window
    /// for the file's name, and how long until it's known. `BENCH_HOLD=1`
    /// picks it there and then, as snapr used to:
    /// `cargo test recording_file_timing -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn recording_file_timing() {
        let dir = PathBuf::from(std::env::var("BENCH_FOLDER").expect("set BENCH_FOLDER"));
        let start = Instant::now();
        if std::env::var_os("BENCH_HOLD").is_some() {
            let out = save_as(&dir.join("timing.mp4"));
            let file = out.naming.path_with_extension(&out.context, out.extension);
            let made = std::fs::create_dir_all(file.parent().unwrap());
            return println!("record, held: {:.3?} ({made:?})", start.elapsed());
        }
        let recording = Arc::default();
        let picked = pick_file(save_as(&dir.join("timing.mp4")), &recording);
        let held = start.elapsed();
        let file = wait_for_file(&picked, &Flags::default(), || {});
        println!("record: held {held:.3?}, known after {:.3?} ({:?})", start.elapsed(), file.map(|f| f.is_some()));
    }

    /// A slow drive that does answer.
    #[test]
    fn waits_for_a_slow_folder() {
        let file = folder("record-slow").join("slow.mp4");
        let (answer, picked) = mpsc::channel();
        let slow = file.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(200));
            answer.send(Taken::pick(&save_as(&slow))).unwrap();
        });
        let mut looks = 0;
        let taken = wait_for_file(&picked, &Flags::default(), || looks += 1).unwrap().unwrap();
        assert_eq!((&*taken, looks > 0), (&*file, true));
    }

    /// Records 1.5 s of frames that change every 1/60 s through the
    /// platform's encoder, and checks the video doesn't start with repeats of
    /// a frame (a freeze) while the encoder was starting up:
    /// `cargo test starts_without_a_freeze -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn starts_without_a_freeze() {
        let region = Rect {
            x: 0,
            y: 0,
            w: 1280,
            h: 720,
        };
        let fps = 30;
        let (tx, frames) = std::sync::mpsc::sync_channel(0);
        let sender = thread::spawn(move || {
            // A different shade every 1/60 s, like a playing video.
            let started = Instant::now();
            // Blocks until taken, like xcap's recorder.
            loop {
                let n = (started.elapsed().as_secs_f64() * 60.0) as u32;
                let shade = (n * 7 % 256) as u8;
                let raw = vec![shade; (region.w * region.h * 4) as usize];
                if tx.send(Frame::new(region.w, region.h, raw)).is_err() {
                    break; // the pump is done
                }
            }
        });
        // Opening audio devices and the encoder take a while, with the
        // recorder already running.
        thread::sleep(Duration::from_millis(100));
        let out = std::env::temp_dir().join("snapr-freeze-test.mp4");
        let format = VideoFormat {
            width: region.w,
            height: region.h,
            fps,
        };
        let flags = Arc::new(Flags::default());
        let clock = Arc::new(Mutex::new(Clock::default()));
        let (pump_flags, pump_clock) = (flags.clone(), clock.clone());
        // Taken as the recorder starts, so the same picture as the frame the
        // recorder is holding on to (shade 0) when the pump begins.
        let first = vec![0; (region.w * region.h * 4) as usize];
        let pump_out = out.clone();
        let pumping = thread::spawn(move || {
            let mut encoder = encode::open(&pump_out, format, None, &Default::default()).unwrap();
            let part = Part::new(Feed::Frames(None, frames), region, (0, 0));
            let mut source = ScreenFrames::new(vec![part], (region.w, region.h), first);
            pump(
                &mut source,
                fps,
                None,
                encoder.as_mut(),
                None,
                &pump_flags,
                &pump_clock,
            )
            .unwrap();
            encoder.finish().unwrap();
        });
        thread::sleep(Duration::from_millis(1500));
        flags.stop.store(true, Ordering::Relaxed);
        pumping.join().unwrap();
        sender.join().unwrap();

        // Each frame is one flat shade, so its average brightness says which
        // picture it is (H.264 is lossy, so identical frames needn't decode
        // identically, but the shades are far enough apart).
        let info = crate::decode::probe(&out, "").unwrap();
        let mut shades = Vec::new();
        crate::decode::pictures(&out, "", info, 0.0, (8, 8), &mut |p| {
            let pixels = p.image.pixels();
            let n = pixels.len() as f32;
            shades.push(pixels.map(|px| px[1] as f32).sum::<f32>() / n);
            true
        })
        .unwrap();
        let _ = std::fs::remove_file(&out);
        println!("first shades: {:?}", &shades[..8.min(shades.len())]);
        let repeats_at_start = shades
            .windows(2)
            .take_while(|w| (w[0] - w[1]).abs() < 2.0)
            .count();
        println!(
            "{} frames ({:.2} s), first frame repeated {repeats_at_start} times",
            shades.len(),
            shades.len() as f64 / fps as f64
        );
        assert!(repeats_at_start == 0, "the video starts frozen");
    }

    /// What reached a `Counting` encoder: each new frame's first byte, or
    /// `None` for a repeat of the one before.
    type Sent = Arc<Mutex<Vec<Option<u8>>>>;

    struct Counting(Sent);

    impl Encoder for Counting {
        fn video(&mut self, frame: &[u8]) -> Result<(), String> {
            self.0.lock().unwrap().push(Some(frame[0]));
            Ok(())
        }
        fn repeat(&mut self, frame: &[u8]) -> Result<(), String> {
            let mut sent = self.0.lock().unwrap();
            let last = sent.iter().rev().find_map(|s| *s);
            assert_eq!(last, Some(frame[0]), "a repeat is of the last frame sent");
            sent.push(None);
            Ok(())
        }
        fn audio(&mut self, _: &[f32]) -> Result<(), String> {
            Ok(())
        }
        fn finish(self: Box<Self>) -> Result<Option<String>, String> {
            Ok(None)
        }
    }

    /// Only frames where the screen changed are converted; the rest repeat
    /// the last one, and no change is missed, however it falls between
    /// frames.
    #[test]
    fn still_frames_are_repeated() {
        let region = Rect { x: 0, y: 0, w: 2, h: 2 };
        let (tx, frames) = std::sync::mpsc::channel();
        let flags = Arc::new(Flags::default());
        let sent = Sent::default();
        let (pump_flags, pump_sent) = (flags.clone(), sent.clone());
        let pumping = thread::spawn(move || {
            let part = Part::new(Feed::Frames(None, frames), region, (0, 0));
            let mut source = ScreenFrames::new(vec![part], (2, 2), vec![0; 16]);
            let clock = Mutex::new(Clock::default());
            pump(&mut source, 200, None, &mut Counting(pump_sent), None, &pump_flags, &clock).unwrap();
        });
        // Waits for the frame sent to be `shade`, then for a repeat of it.
        let settles_on = |shade: u8| {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                let seen = sent.lock().unwrap().clone();
                if seen.iter().rev().find_map(|s| *s) == Some(shade) && seen.last() == Some(&None) {
                    return;
                }
                assert!(Instant::now() < deadline, "{shade} never came: {seen:?}");
                thread::sleep(Duration::from_millis(1));
            }
        };
        settles_on(0);
        for shade in 1..=5 {
            tx.send(Frame::new(2, 2, vec![shade; 16])).unwrap();
            settles_on(shade);
        }
        flags.stop.store(true, Ordering::Relaxed);
        pumping.join().unwrap();
        let new: Vec<u8> = sent.lock().unwrap().iter().flatten().copied().collect();
        assert_eq!(new, [0, 1, 2, 3, 4, 5]);
    }

    /// How many frames are left out of ten seconds at 60 fps by an encoder
    /// that takes `encode` ms for a frame, on top of `convert` ms for a new
    /// picture, takes on up to `queue` frames ahead, and is held up for
    /// `stall` ms once: `pump`'s loop with time made up.
    fn left_out(convert: f64, encode: f64, queue: u32, stall: f64) -> u64 {
        let ms = |t: f64| Duration::from_secs_f64(t / 1000.0);
        let mut c = CatchUp::new();
        let (mut now, mut round, mut written, mut out) = (0.0, 0.0, 1, 0);
        // When the encoder is done with what it has.
        let mut done = 0.0f64;
        let mut stall = Some(stall);
        while now < 10_000.0 {
            let due = (now * 60.0 / 1000.0) as u64 + 1;
            c.passed(ms(now - round));
            round = now;
            let mut late = None;
            while written < due {
                let missed = due - written - 1;
                if missed > 0 && c.leaves_out(ms(late.map_or(0.0, |since| now - since))) {
                    written += missed;
                    out += missed;
                }
                let new = late.is_none();
                let handed_over = now + if new { convert } else { 0.0 };
                done = done.max(handed_over) + encode;
                let after = handed_over.max(done - queue as f64 * encode);
                c.sent(new, !new, ms(after - now));
                now = after;
                late.get_or_insert(now);
                written += 1;
            }
            if now > 1_000.0 {
                now += stall.take().unwrap_or(0.0);
            }
            now = now.max(written as f64 * 1000.0 / 60.0 + 0.01);
        }
        out
    }

    /// The frame rate is only given up when sending every frame is what puts
    /// the encoder behind.
    #[test]
    fn leaves_frames_out_only_when_behind() {
        for queue in [0, 8] {
            // On time, and after a slow moment.
            assert_eq!(left_out(2.0, 6.0, queue, 0.0), 0);
            assert_eq!(left_out(2.0, 13.0, queue, 0.0), 0);
            assert_eq!(left_out(2.0, 6.0, queue, 100.0), 0);
            // New pictures are slow, but repeating them is quick.
            assert_eq!(left_out(25.0, 2.0, queue, 0.0), 0);
            // Held up for two seconds: not all of it is made up for, but it's
            // back to every frame after that, slow pictures or not.
            for (convert, encode) in [(2.0, 6.0), (25.0, 2.0)] {
                let out = left_out(convert, encode, queue, 2000.0);
                assert!((60..120).contains(&out), "{out}");
            }
            // Twice as slow as it should be: nearly every other frame.
            let out = left_out(2.0, 33.0, queue, 0.0);
            assert!((240..320).contains(&out), "{out}");
        }
    }

    /// Takes `each` for a frame, new or repeated. Notes the time each new
    /// picture is shown at, and counts the frames sent and left out.
    struct Slow {
        each: Duration,
        skips: bool,
        sent: Arc<Mutex<SlowSent>>,
    }

    #[derive(Default)]
    struct SlowSent {
        new: Vec<(u64, u8)>,
        frames: u64,
        left_out: u64,
    }

    impl Encoder for Slow {
        fn video(&mut self, frame: &[u8]) -> Result<(), String> {
            let mut sent = self.sent.lock().unwrap();
            let at = sent.frames;
            sent.new.push((at, frame[0]));
            drop(sent);
            self.repeat(frame)
        }
        fn repeat(&mut self, _: &[u8]) -> Result<(), String> {
            thread::sleep(self.each);
            self.sent.lock().unwrap().frames += 1;
            Ok(())
        }
        fn skip(&mut self, frames: u64) -> bool {
            if self.skips {
                let mut sent = self.sent.lock().unwrap();
                sent.frames += frames;
                sent.left_out += frames;
            }
            self.skips
        }
        fn audio(&mut self, _: &[f32]) -> Result<(), String> {
            Ok(())
        }
        fn finish(self: Box<Self>) -> Result<Option<String>, String> {
            Ok(None)
        }
    }

    /// Records at 50 fps with an encoder that takes two frames' time for
    /// each, until `until` is done with it, which is given a way to change the
    /// screen. Gives what was sent and how many seconds the sound's clock had
    /// run.
    fn record_slowly(skips: bool, until: impl FnOnce(&Flags, &Mutex<Clock>, &dyn Fn(u8))) -> (SlowSent, f64) {
        let region = Rect { x: 0, y: 0, w: 2, h: 2 };
        let (tx, frames) = std::sync::mpsc::channel();
        let (flags, clock) = (Arc::new(Flags::default()), Arc::new(Mutex::new(Clock::default())));
        let sent = Arc::<Mutex<SlowSent>>::default();
        let mut encoder = Slow { each: Duration::from_millis(40), skips, sent: sent.clone() };
        let (pump_flags, pump_clock) = (flags.clone(), clock.clone());
        let pumping = thread::spawn(move || {
            let part = Part::new(Feed::Frames(None, frames), region, (0, 0));
            let mut source = ScreenFrames::new(vec![part], (2, 2), vec![0; 16]);
            pump(&mut source, 50, None, &mut encoder, None, &pump_flags, &pump_clock).unwrap();
        });
        while !flags.live.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(1));
        }
        until(&flags, &clock, &|shade| tx.send(Frame::new(2, 2, vec![shade; 16])).unwrap());
        flags.stop.store(true, Ordering::Relaxed);
        pumping.join().unwrap();
        let ran = clock.lock().unwrap().elapsed().as_secs_f64();
        (std::mem::take(&mut *sent.lock().unwrap()), ran)
    }

    /// Shows shades 1 to 40, 15 ms apart.
    fn keep_changing(show: &dyn Fn(u8)) {
        for shade in 1..=40 {
            show(shade);
            thread::sleep(Duration::from_millis(15));
        }
    }

    /// With an encoder that can't keep up, the video is still as long as the
    /// sound, keeps moving, and ends with the screen as it was at the end.
    #[test]
    fn a_slow_encoder_keeps_real_time() {
        let (sent, ran) = record_slowly(true, |_, _, show| keep_changing(show));
        assert!(sent.new.is_sorted_by(|a, b| a.0 < b.0 && a.1 < b.1), "{:?}", sent.new);
        assert_eq!(sent.new.last().unwrap().1, 40);
        assert!(sent.new.len() >= 5 && sent.left_out > 0, "{:?}", sent.new);
        let length = sent.frames as f64 / 50.0;
        assert!((length - ran).abs() < 0.1, "{length} s of video, {ran} s of sound");
        // One that needs every frame gets them, late.
        let (sent, _) = record_slowly(false, |_, _, _| thread::sleep(Duration::from_millis(300)));
        assert!(sent.left_out == 0 && sent.frames >= 5, "{} frames", sent.frames);
    }

    /// Stopped while paused, when behind: the video reaches the pause, but
    /// doesn't show what was on the screen during it.
    #[test]
    fn a_pause_stays_out_of_a_slow_recording() {
        let (sent, ran) = record_slowly(true, |flags, clock, show| {
            keep_changing(show);
            flags.pause.store(true, Ordering::Relaxed);
            clock.lock().unwrap().set_paused(true);
            // Longer than the frame it's on takes.
            thread::sleep(Duration::from_millis(300));
            show(99);
            thread::sleep(Duration::from_millis(100));
        });
        assert!(sent.new.iter().all(|&(_, shade)| shade <= 40), "{:?}", sent.new);
        let length = sent.frames as f64 / 50.0;
        // It notices the pause once it's done with a frame.
        assert!(length > ran - 0.05 && length < ran + 0.3, "{length} s of video, {ran} s of sound");
    }

    /// A screen that changed while paused, and has been still since, is shown
    /// as it is once resumed.
    #[test]
    fn resumes_with_the_screen_as_it_is() {
        let (sent, _) = record_slowly(true, |flags, clock, show| {
            let pause = |paused| {
                flags.pause.store(paused, Ordering::Relaxed);
                clock.lock().unwrap().set_paused(paused);
            };
            show(1);
            thread::sleep(Duration::from_millis(200));
            pause(true);
            // Longer than the frame it's on takes.
            thread::sleep(Duration::from_millis(200));
            show(2);
            show(3);
            thread::sleep(Duration::from_millis(100));
            pause(false);
            thread::sleep(Duration::from_millis(300));
        });
        let mut shades: Vec<_> = sent.new.iter().map(|&(_, shade)| shade).collect();
        shades.dedup();
        assert_eq!(shades, [0, 1, 3]);
    }

    /// Resumed as soon as something private is off the screen, its last
    /// frames may only just be coming in.
    #[test]
    fn a_late_frame_from_a_pause_stays_out() {
        let region = Rect { x: 0, y: 0, w: 2, h: 2 };
        let (tx, frames) = mpsc::channel();
        let show = |shade: u8| tx.send(Frame::new(2, 2, vec![shade; 16])).unwrap();
        let part = Part::new(Feed::Frames(None, frames), region, (0, 0));
        let mut screen = ScreenFrames::new(vec![part], (2, 2), vec![0; 16]);
        show(98);
        screen.skip();
        // The time counts from when it's resumed, not from the last `skip`.
        thread::sleep(LAG);
        show(99);
        assert!(!screen.update().unwrap());
        assert_eq!(screen.last()[0], 0);
        show(1);
        thread::sleep(LAG);
        assert!(screen.update().unwrap());
        assert_eq!(screen.last()[0], 1);
    }

    /// HDR capture only starts once everything else is ready, so a pause is
    /// waited out first.
    #[test]
    fn capture_that_starts_late_waits_for_a_pause_to_end() {
        let flags = Arc::new(Flags::default());
        wait_for_resume(&flags).unwrap();
        flags.pause.store(true, Ordering::Relaxed);
        let waiting = flags.clone();
        let (tx, resumed) = mpsc::channel();
        thread::spawn(move || tx.send(wait_for_resume(&waiting)));
        assert_eq!(resumed.recv_timeout(Duration::from_millis(100)), Err(RecvTimeoutError::Timeout));
        flags.pause.store(false, Ordering::Relaxed);
        assert_eq!(resumed.recv_timeout(Duration::from_secs(5)), Ok(Ok(())));
        flags.pause.store(true, Ordering::Relaxed);
        flags.stop.store(true, Ordering::Relaxed);
        assert!(wait_for_resume(&flags).is_err());
    }

    /// Paused while it's still starting (say, while macOS asks about the
    /// sound), what's on the screen meanwhile isn't the first frame.
    #[test]
    fn a_pause_before_it_starts_stays_out() {
        let region = Rect { x: 0, y: 0, w: 2, h: 2 };
        let (tx, frames) = mpsc::channel();
        let part = Part::new(Feed::Frames(None, frames), region, (0, 0));
        let mut screen = ScreenFrames::new(vec![part], (2, 2), vec![0; 16]);
        let mut shows = |shade: u8, paused| {
            tx.send(Frame::new(2, 2, vec![shade; 16])).unwrap();
            screen.keep_up(paused);
            screen.picture().as_raw()[0]
        };
        assert_eq!([shows(1, false), shows(99, true), shows(98, true), shows(97, false)], [1; 4]);
        thread::sleep(LAG);
        assert_eq!(shows(2, false), 2);
    }

    /// An encoder whose `finish` succeeds or fails as told.
    struct Fake(Result<Option<String>, String>);

    impl Encoder for Fake {
        fn video(&mut self, _: &[u8]) -> Result<(), String> {
            Ok(())
        }
        fn audio(&mut self, _: &[f32]) -> Result<(), String> {
            Ok(())
        }
        fn finish(self: Box<Self>) -> Result<Option<String>, String> {
            self.0
        }
    }

    #[test]
    fn keeps_what_was_recorded_when_it_fails_partway() {
        let out = std::env::temp_dir().join(format!("snapr-finish-test-{}.mp4", std::process::id()));
        let file = |out: &std::path::Path| std::fs::write(out, b"video").unwrap();
        let fake = |r: Result<Option<String>, String>| Box::new(Fake(r)) as Box<dyn Encoder>;
        let unplugged = || Err::<(), _>("the display went away".to_string());

        // Partway: saved, with the error as the warning.
        file(&out);
        let w = finish_file(fake(Ok(None)), &out, unplugged(), true).unwrap();
        assert_eq!(w.as_deref(), Some("the recording stopped early: the display went away"));
        assert!(out.exists());

        // Before the first frame: nothing worth keeping.
        let e = finish_file(fake(Ok(None)), &out, unplugged(), false).unwrap_err();
        assert_eq!(e, "the display went away");
        assert!(!out.exists());

        // Partway, but the file can't be finished either.
        file(&out);
        let e = finish_file(fake(Err("no index".into())), &out, unplugged(), true).unwrap_err();
        assert!(e.starts_with("the display went away") && e.contains("no index"), "{e}");
        assert!(!out.exists());

        // No error: the encoder's own warning, if any.
        file(&out);
        let w = finish_file(fake(Ok(Some("no sound".into()))), &out, Ok(()), true).unwrap();
        assert_eq!(w.as_deref(), Some("no sound"));
        let _ = std::fs::remove_file(&out);
    }

    #[test]
    fn converts_between_points_and_pixels() {
        // A Retina monitor right of the main one: 1440x900 points at 1440.
        let monitor = in_pixels(Rect { x: 1440, y: 0, w: 1440, h: 900 }, 2.0);
        assert_eq!(monitor, Rect { x: 2880, y: 0, w: 2880, h: 1800 });
        // Pixels 101..301 across ask for points 50..151, and the region
        // starts 1 pixel into what comes back.
        let region = Rect { x: 101, y: 40, w: 200, h: 100 };
        let (points, within) = in_points(region, 2.0, (1440, 900));
        assert_eq!(points, Rect { x: 50, y: 20, w: 101, h: 50 });
        assert_eq!(within, Rect { x: 1, y: 0, w: 200, h: 100 });
        // Never past the monitor's edge.
        let corner = Rect { x: 2780, y: 1700, w: 100, h: 100 };
        let (points, within) = in_points(corner, 2.0, (1440, 900));
        assert_eq!(points, Rect { x: 1390, y: 850, w: 50, h: 50 });
        assert_eq!((within.x, within.y), (0, 0));
        // At 1x it's the region as it is.
        assert_eq!(in_points(region, 1.0, (1440, 900)), (region, Rect { x: 0, y: 0, ..region }));
    }

    #[test]
    fn crops_a_region_from_a_frame() {
        // 4x3 frame where each pixel's red channel is its index.
        let raw: Vec<u8> = (0..12u8).flat_map(|i| [i, 0, 0, 255]).collect();
        let frame = Frame::new(4, 3, raw);
        let region = Rect {
            x: 1,
            y: 1,
            w: 2,
            h: 2,
        };
        let mut out = vec![0; 2 * 2 * 4];
        crop_into(&frame.raw, (4, 3), region, &mut out, 2, (0, 0));
        let reds: Vec<u8> = out.chunks(4).map(|p| p[0]).collect();
        assert_eq!(reds, [5, 6, 9, 10]);
    }

    #[test]
    fn puts_monitors_side_by_side() {
        // Two 2x2 monitors' frames, red 1 and 2, into a 4x2 picture.
        let (tx1, frames1) = std::sync::mpsc::channel();
        let (tx2, frames2) = std::sync::mpsc::channel();
        let region = Rect { x: 0, y: 0, w: 2, h: 2 };
        let parts = vec![
            Part::new(Feed::Frames(None, frames1), region, (0, 0)),
            Part::new(Feed::Frames(None, frames2), region, (2, 0)),
        ];
        let mut source = ScreenFrames::new(parts, (4, 2), vec![0; 4 * 2 * 4]);
        tx1.send(Frame::new(2, 2, [1, 0, 0, 255].repeat(4))).unwrap();
        tx2.send(Frame::new(2, 2, [2, 0, 0, 255].repeat(4))).unwrap();
        source.update().unwrap();
        let reds: Vec<u8> = source.frame(None).chunks(4).map(|p| p[0]).collect();
        assert_eq!(reds, [1, 1, 2, 2, 1, 1, 2, 2]);
    }

    /// Records a small region for a second through the platform's encoder:
    /// `cargo test record_round_trip -- --ignored`.
    #[test]
    #[ignore]
    fn record_round_trip() {
        let rect = Rect { x: 0, y: 0, w: 321, h: 201 };
        let recorded = record_live("snapr-record-test.mp4", rect, &[], false, |_| thread::sleep(Duration::from_secs(1)));
        assert!(std::fs::metadata(&recorded.path).unwrap().len() > 1000);
    }

    /// Records a second of a region straddling the primary monitor's right
    /// edge, leaving the first and last frames in the temp folder to look at:
    /// `cargo test record_across_monitors -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn record_across_monitors() {
        // Like snapr itself (winit sets it); duplicating a display needs it.
        #[cfg(windows)]
        unsafe {
            let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(
                windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
            );
        }
        let primary = Monitor::all()
            .unwrap()
            .into_iter()
            .find(|m| m.is_primary().unwrap_or(false))
            .unwrap();
        let right = primary.x().unwrap() + primary.width().unwrap() as i32;
        let rect = Rect {
            x: right - 400,
            y: 200,
            w: 800,
            h: 300,
        };
        let area = area_for(rect).unwrap();
        if area.pieces.len() < 2 {
            println!("nothing to the right of the primary monitor; skipped");
            return;
        }
        let recorded = record_live("snapr-across-test.mp4", rect, &[], false, |rec| {
            assert_eq!(rec.rect, rect);
            thread::sleep(Duration::from_secs(1));
        });
        assert_eq!(recorded.first_frame.dimensions(), (rect.w, rect.h));
        let dir = std::env::temp_dir();
        recorded.first_frame.save(dir.join("snapr-across-first.png")).unwrap();
        let info = crate::decode::probe(&recorded.path, "").unwrap();
        let mut last = None;
        crate::decode::pictures(&recorded.path, "", info, 0.0, (rect.w, rect.h), &mut |p| {
            last = Some(p.image.clone());
            true
        })
        .unwrap();
        let last = last.expect("a frame");
        assert_eq!(last.dimensions(), (rect.w, rect.h));
        last.save(dir.join("snapr-across-last.png")).unwrap();
        println!("frames in {}", dir.display());
    }

    /// Records two seconds with system audio, pausing in the middle:
    /// `cargo test record_with_sound -- --ignored`. Leaves the file in the
    /// temp folder to inspect.
    #[test]
    #[ignore]
    fn record_with_sound() {
        record_with_a_pause("snapr-sound-test.mp4");
    }
}

/// Records two seconds as WebM with system audio, pausing in the middle:
/// `cargo test record_webm_with_sound -- --ignored`. Leaves
/// `%TEMP%/snapr-sound-test.webm` to inspect.
#[cfg(all(test, any(windows, target_os = "linux")))]
mod webm_live {
    use super::*;

    #[test]
    #[ignore]
    fn record_webm_with_sound() {
        record_with_a_pause("snapr-sound-test.webm");
    }
}

/// Records two seconds of the middle of the first display in HDR mode, if
/// any, to `%TEMP%/snapr-hdr-test.mp4`:
/// `cargo test record_hdr -- --ignored --nocapture`.
#[cfg(all(test, windows))]
mod hdr_live {
    use super::*;

    #[test]
    #[ignore]
    fn record_hdr() {
        // Like snapr itself (winit sets it); HDR capture needs it.
        unsafe {
            let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(
                windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
            );
        }
        let Some(display) = crate::hdr::displays().into_iter().next() else {
            println!("no display in HDR mode");
            return;
        };
        let d = display.rect;
        let rect = Rect {
            x: d.x + d.w as i32 / 2 - 320,
            y: d.y + d.h as i32 / 2 - 180,
            w: 640,
            h: 360,
        };
        let recorded = record_live("snapr-hdr-test.mp4", rect, &[Source::System], true, |_| {
            thread::sleep(Duration::from_secs(3));
        });
        println!("warning: {:?}", recorded.warning);
        println!("wrote {} ({} bytes)", recorded.path.display(), std::fs::metadata(&recorded.path).unwrap().len());
        assert_eq!(recorded.warning, None);
    }
}

#[cfg(all(test, windows))]
mod cursor_live {
    use super::*;

    /// Records a second around the mouse pointer to
    /// `%TEMP%/snapr-cursor-test.mp4`, to check it's drawn in the right
    /// place: `cargo test cursor_in_recording -- --ignored`.
    #[test]
    #[ignore]
    fn cursor_in_recording() {
        let (x, y) = crate::capture::cursor_position().expect("cursor position");
        let rect = Rect {
            x: x as i32 - 120,
            y: y as i32 - 120,
            w: 240,
            h: 240,
        };
        let recorded = record_live("snapr-cursor-test.mp4", rect, &[], false, |_| {
            thread::sleep(Duration::from_secs(1));
        });
        println!("recorded {}", recorded.path.display());
    }
}
