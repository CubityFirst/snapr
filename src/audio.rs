//! Audio for screen recordings: what's playing (WASAPI loopback on Windows,
//! the default sink's monitor on Linux) and/or a microphone. Each source's
//! samples are padded to follow the recording clock and sent on to be mixed
//! and encoded with the video.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SizedSample};

/// Gaps longer than this (no data from the device) are filled with silence.
/// WASAPI loopback sends nothing at all while nothing is playing.
const GAP_TOLERANCE: Duration = Duration::from_millis(60);

#[derive(Debug, Clone, PartialEq)]
pub enum Source {
    /// Everything the default output device plays.
    System,
    /// A microphone, by name; empty for the default one.
    Microphone(String),
}

/// Recording time, which the sound follows and the recording bar shows: wall
/// time minus pauses.
#[derive(Default)]
pub struct Clock {
    start: Option<Instant>,
    paused_at: Option<Instant>,
    paused_for: Duration,
}

impl Clock {
    /// Starts the clock now, if it isn't running yet. Only pauses from now
    /// on count: any so far were before the recording.
    pub fn start(&mut self) {
        if self.start.is_some() {
            return;
        }
        let now = Instant::now();
        self.start = Some(now);
        self.paused_for = Duration::ZERO;
        self.paused_at = self.paused_at.map(|_| now);
    }

    pub fn set_paused(&mut self, paused: bool) {
        match (paused, self.paused_at) {
            (true, None) => self.paused_at = Some(Instant::now()),
            (false, Some(t)) => {
                self.paused_for += t.elapsed();
                self.paused_at = None;
            }
            _ => {}
        }
    }

    pub fn paused(&self) -> bool {
        self.paused_at.is_some()
    }

    pub fn is_started(&self) -> bool {
        self.start.is_some()
    }

    pub fn elapsed(&self) -> Duration {
        let Some(start) = self.start else {
            return Duration::ZERO;
        };
        let now = self.paused_at.unwrap_or_else(Instant::now);
        now.duration_since(start).saturating_sub(self.paused_for)
    }
}

/// Interleaved f32 samples from the source with this index.
pub type Chunk = (usize, Vec<f32>);

/// One source being captured.
pub struct Capture {
    pub sample_rate: u32,
    pub channels: u16,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<Result<(), String>>>,
}

/// A source's stream, open and playing, and what it sends.
struct Opened<S> {
    stream: S,
    samples: Receiver<Vec<f32>>,
    sample_rate: u32,
    channels: u16,
}

/// A source that's still opening, on a thread of its own: macOS holds up
/// whoever asks for the sound for as long as its question about allowing that
/// goes unanswered. Dropped, it's no longer waited for, and closes again if
/// it has opened, or should it after all.
pub struct Opening {
    /// Its sample rate and channels, once it's open.
    ready: Receiver<Result<(u32, u16), String>>,
    /// Handed to the `Capture` it becomes.
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<Result<(), String>>>,
}

impl Drop for Opening {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Opening {
    /// Waits for all of `sources` to open, or for any to fail, asking `go_on`
    /// now and then whether to keep waiting. `None` once it says no.
    pub fn wait_for(mut sources: Vec<Self>, mut go_on: impl FnMut() -> bool) -> Option<Result<Vec<Capture>, String>> {
        let mut formats = vec![None; sources.len()];
        loop {
            let mut waited = false;
            for (source, format) in sources.iter().zip(&mut formats).filter(|(_, f)| f.is_none()) {
                // Only on the first of them, so as to hear from the others.
                let wait = if waited { Duration::ZERO } else { Duration::from_millis(30) };
                match source.ready.recv_timeout(wait) {
                    Ok(Ok(opened)) => *format = Some(opened),
                    Ok(Err(e)) => return Some(Err(e)),
                    Err(RecvTimeoutError::Disconnected) => return Some(Err("audio thread stopped".into())),
                    Err(RecvTimeoutError::Timeout) => waited = true,
                }
            }
            if !waited {
                break;
            }
            if !go_on() {
                return None;
            }
        }
        let captures = sources.iter_mut().zip(formats.into_iter().flatten());
        let captures = captures.map(|(source, (sample_rate, channels))| Capture {
            sample_rate,
            channels,
            stop: std::mem::take(&mut source.stop),
            thread: source.thread.take(),
        });
        Some(Ok(captures.collect()))
    }

    /// Opens a source with `open`, then sends its samples to `out` tagged
    /// with `index`, following `clock`.
    fn start<S>(
        index: usize,
        out: Sender<Chunk>,
        clock: Arc<Mutex<Clock>>,
        open: impl FnOnce() -> Result<Opened<S>, String> + Send + 'static,
    ) -> Result<Self, String> {
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let (ready_tx, ready) = mpsc::channel();
        // cpal streams aren't Send on every platform, so one thread builds,
        // runs and drops the stream.
        let thread = thread::Builder::new()
            .name("audio".into())
            .spawn(move || {
                let Opened { stream, samples, sample_rate, channels } = match open() {
                    Ok(opened) => opened,
                    Err(e) => {
                        let _ = ready_tx.send(Err(e.clone()));
                        return Err(e);
                    }
                };
                if ready_tx.send(Ok((sample_rate, channels))).is_err() {
                    return Ok(()); // no longer waited for
                }
                let send = |samples: Vec<f32>| {
                    out.send((index, samples))
                        .map_err(|_| "the recording stopped taking audio".to_string())
                };
                let result = write_samples(samples, send, &clock, &stopping, sample_rate, channels);
                drop(stream);
                result
            })
            .map_err(|e| format!("couldn't start audio thread: {e}"))?;
        Ok(Self { ready, stop, thread: Some(thread) })
    }

    /// A source opened by `open`, which sends nothing but silence, for tests.
    #[cfg(test)]
    pub fn of<S>(open: impl FnOnce() -> Result<S, String> + Send + 'static) -> Self {
        let open = || {
            let (_, samples) = mpsc::channel();
            Ok(Opened { stream: open()?, samples, sample_rate: 48_000, channels: 2 })
        };
        Self::start(0, mpsc::channel().0, Arc::default(), open).unwrap()
    }
}

/// COM on this thread, until dropped. cpal lists the devices without setting
/// it up if it has listed them on another thread before.
#[cfg(windows)]
struct Com(bool);

#[cfg(windows)]
impl Com {
    fn start() -> Self {
        use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
        // SAFETY: a plain initialization call, undone in `drop`.
        Self(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok())
    }
}

#[cfg(windows)]
impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: pairs with the successful call in `start`.
            unsafe { windows::Win32::System::Com::CoUninitialize() };
        }
    }
}

/// Opens a microphone, or what's playing where cpal can record that.
fn open_device(source: &Source) -> Result<Opened<impl Sized + use<>>, String> {
    // Outlasts everything here, and then the stream.
    #[cfg(windows)]
    let com = Com::start();
    #[cfg(not(windows))]
    let com = ();
    let host = cpal::default_host();
    let device = match source {
        Source::System => host
            .default_output_device()
            .ok_or("no audio output device for system audio")?,
        Source::Microphone(name) if name.is_empty() => {
            host.default_input_device().ok_or("no microphone found")?
        }
        Source::Microphone(name) => host
            .input_devices()
            .map_err(|e| format!("couldn't list microphones: {e}"))?
            .find(|d| d.to_string() == *name)
            .ok_or_else(|| format!("microphone \"{name}\" isn't connected"))?,
    };
    // Output devices record in loopback mode with their output format.
    let supported = match source {
        Source::System => device.default_output_config(),
        Source::Microphone(_) => device.default_input_config(),
    }
    .map_err(|e| format!("audio device unavailable: {e}"))?;
    let (sample_rate, channels) = (supported.sample_rate(), supported.channels());
    let (tx, samples) = mpsc::channel();
    let stream = build_stream(&device, supported, tx)?;
    stream.play().map_err(|e| e.to_string())?;
    Ok(Opened { stream: (stream, com), samples, sample_rate, channels })
}

impl Capture {
    /// Starts opening `source`, to send its samples to `out` tagged with
    /// `index`, following `clock`. Doesn't wait for the device.
    pub fn open(
        source: &Source,
        index: usize,
        out: Sender<Chunk>,
        clock: Arc<Mutex<Clock>>,
    ) -> Result<Opening, String> {
        // cpal on Linux is ALSA, whose default device records the
        // microphone, even opened as the "output": what's playing comes from
        // the default sink's monitor instead, or not at all.
        #[cfg(target_os = "linux")]
        if *source == Source::System {
            return Opening::start(index, out, clock, || {
                let (stream, samples) = monitor::open()?;
                Ok(Opened { stream, samples, sample_rate: monitor::RATE, channels: monitor::CHANNELS })
            });
        }
        let source = source.clone();
        Opening::start(index, out, clock, move || open_device(&source))
    }

    /// Stops capturing, once the samples up to now are sent.
    pub fn finish(mut self) -> Result<(), String> {
        self.stop.store(true, Ordering::Relaxed);
        self.thread
            .take()
            .expect("finished once")
            .join()
            .map_err(|_| "audio thread panicked".to_string())?
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Names of the connected microphones, for the settings, found on a thread of
/// their own: macOS doesn't answer that either while it asks about allowing
/// the sound.
pub struct Microphones(Arc<OnceLock<Vec<String>>>);

impl Microphones {
    /// Starts looking for them, and calls `done` once they're found.
    pub fn find(done: impl FnOnce() + Send + 'static) -> Self {
        Self::find_with(microphones, done)
    }

    fn find_with(find: impl FnOnce() -> Vec<String> + Send + 'static, done: impl FnOnce() + Send + 'static) -> Self {
        let names = Arc::new(OnceLock::new());
        let found = names.clone();
        thread::spawn(move || {
            let _ = found.set(find());
            done();
        });
        Self(names)
    }

    /// `None` while still looking.
    pub fn names(&self) -> Option<&[String]> {
        self.0.get().map(Vec::as_slice)
    }
}

fn microphones() -> Vec<String> {
    #[cfg(windows)]
    let _com = Com::start();
    cpal::default_host()
        .input_devices()
        .map(|devices| devices.map(|d| d.to_string()).collect())
        .unwrap_or_default()
}

/// What's playing on Linux: the default sink's monitor, recorded by
/// `pw-record` (PipeWire, told to capture a sink) or else `parec`
/// (PulseAudio, or PipeWire's stand-in for it). Never a microphone.
#[cfg(target_os = "linux")]
mod monitor {
    use std::io::Read;
    use std::process::{Child, Command, Stdio};
    use std::sync::mpsc::{self, Receiver, Sender};
    use std::thread;
    use std::time::{Duration, Instant};

    pub const RATE: u32 = 48_000;
    pub const CHANNELS: u16 = 2;
    /// How long a recorder that's sent nothing yet is given to fail (say,
    /// no sound server) before it's taken as working and just quiet.
    const STARTUP: Duration = Duration::from_millis(500);

    /// The recorders to try, in order, each writing raw interleaved f32
    /// samples to stdout.
    fn commands() -> [Command; 2] {
        let (rate, channels) = (RATE.to_string(), CHANNELS.to_string());
        let mut pw = Command::new("pw-record");
        pw.args(["--raw", "--format", "f32", "--rate", &rate, "--channels", &channels])
            .args(["--latency", "20ms", "-P"])
            .arg("{ stream.capture.sink = true node.name = snapr node.description = \"snapr (what's playing)\" }")
            .arg("-");
        let mut pa = Command::new("parec");
        pa.args(["--device=@DEFAULT_MONITOR@", "--raw", "--format=float32le"])
            .arg(format!("--rate={rate}"))
            .arg(format!("--channels={channels}"))
            .args(["--latency-msec=20", "--client-name=snapr"]);
        [pw, pa]
    }

    /// A recorder that's stopped once dropped.
    pub struct Recorder(Child);

    impl Drop for Recorder {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// Starts the first recorder that works, with its samples.
    pub fn open() -> Result<(Recorder, Receiver<Vec<f32>>), String> {
        let mut failures = Vec::new();
        for mut command in commands() {
            let name = command.get_program().to_string_lossy().into_owned();
            match start(&mut command) {
                Ok(started) => return Ok(started),
                Err(e) => failures.push(format!("{name}: {e}")),
            }
        }
        Err(format!(
            "couldn't record what's playing (it needs PipeWire's pw-record or PulseAudio's parec): {}",
            failures.join("; ")
        ))
    }

    fn start(command: &mut Command) -> Result<(Recorder, Receiver<Vec<f32>>), String> {
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|e| e.to_string())?;
        let stdout = child.stdout.take().expect("piped");
        let mut recorder = Recorder(child);
        let (tx, rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        thread::Builder::new()
            .name("audio-monitor".into())
            .spawn(move || read_samples(stdout, tx, ready_tx))
            .map_err(|e| e.to_string())?;
        let began = Instant::now();
        loop {
            match ready_rx.recv_timeout(Duration::from_millis(20)) {
                Ok(()) => return Ok((recorder, rx)),
                // Its output closed before any sound.
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    let status = recorder.0.wait().map_err(|e| e.to_string())?;
                    return Err(format!("stopped straight away ({status})"));
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if let Some(status) = recorder.0.try_wait().map_err(|e| e.to_string())? {
                        return Err(format!("stopped straight away ({status})"));
                    }
                    if began.elapsed() >= STARTUP {
                        return Ok((recorder, rx));
                    }
                }
            }
        }
    }

    /// Sends `from`'s samples on as whole frames until it closes, saying
    /// on `ready` once the first arrive.
    fn read_samples(mut from: impl Read, to: Sender<Vec<f32>>, ready: Sender<()>) {
        let mut buf = vec![0u8; 16 * 1024];
        let mut pending = Vec::new();
        let mut ready = Some(ready);
        loop {
            let n = match from.read(&mut buf) {
                Ok(0) | Err(_) => return,
                Ok(n) => n,
            };
            pending.extend_from_slice(&buf[..n]);
            let samples = take_frames(&mut pending, CHANNELS);
            if samples.is_empty() {
                continue;
            }
            if let Some(r) = ready.take() {
                let _ = r.send(());
            }
            if to.send(samples).is_err() {
                return;
            }
        }
    }

    /// The whole frames of raw little-endian f32 samples at the start of
    /// `bytes`, leaving any partial one there for the next read.
    pub(super) fn take_frames(bytes: &mut Vec<u8>, channels: u16) -> Vec<f32> {
        let frame = 4 * channels.max(1) as usize;
        let whole = bytes.len() / frame * frame;
        let samples = bytes[..whole]
            .as_chunks::<4>().0.iter()
            .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
            .collect();
        bytes.drain(..whole);
        samples
    }
}

fn build_stream(
    device: &cpal::Device,
    supported: cpal::SupportedStreamConfig,
    tx: mpsc::Sender<Vec<f32>>,
) -> Result<cpal::Stream, String> {
    let config = supported.config();
    let err = |e| eprintln!("audio stream error: {e}");
    let stream = match supported.sample_format() {
        cpal::SampleFormat::F32 => input::<f32>(device, config, tx, err),
        cpal::SampleFormat::I16 => input::<i16>(device, config, tx, err),
        cpal::SampleFormat::U16 => input::<u16>(device, config, tx, err),
        cpal::SampleFormat::I32 => input::<i32>(device, config, tx, err),
        other => return Err(format!("unsupported audio sample format {other}")),
    };
    stream.map_err(|e| format!("couldn't open the audio device: {e}"))
}

fn input<T>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    tx: mpsc::Sender<Vec<f32>>,
    err: impl FnMut(cpal::Error) + Send + 'static,
) -> Result<cpal::Stream, cpal::Error>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    device.build_input_stream(
        config,
        move |data: &[T], _: &cpal::InputCallbackInfo| {
            let _ = tx.send(data.iter().map(|s| s.to_sample::<f32>()).collect());
        },
        err,
        None,
    )
}

/// Passes incoming samples on to `out`, dropping them while paused and
/// filling gaps with silence so the audio keeps pace with `clock`.
fn write_samples(
    rx: Receiver<Vec<f32>>,
    mut out: impl FnMut(Vec<f32>) -> Result<(), String>,
    clock: &Mutex<Clock>,
    stop: &AtomicBool,
    sample_rate: u32,
    channels: u16,
) -> Result<(), String> {
    let channels = channels.max(1) as u64;
    let tolerance = (GAP_TOLERANCE.as_secs_f64() * sample_rate as f64) as u64;
    let mut written: u64 = 0; // frames
    // Pads with silence up to `target` if it's more than `slack` frames ahead.
    let pad_to = |out: &mut dyn FnMut(Vec<f32>) -> Result<(), String>,
                  written: &mut u64,
                  target: u64,
                  slack: u64|
     -> Result<(), String> {
        if target > *written + slack {
            out(vec![0.0; ((target - *written) * channels) as usize])?;
            *written = target;
        }
        Ok(())
    };
    // The source went away (say, `pw-record` exited) before the recording
    // stopped. It stays silent rather than ending: the mixer only mixes what
    // every source has delivered, so the others would pile up unmixed.
    let mut ended = false;
    loop {
        let chunk = if ended {
            thread::sleep(Duration::from_millis(50));
            None
        } else {
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(c) => Some(c),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => {
                    ended = true;
                    None
                }
            }
        };
        let (paused, now) = {
            let c = clock.lock().unwrap();
            // Sound from before the video starts is dropped.
            (c.paused() || !c.is_started(), c.elapsed())
        };
        let due = (now.as_secs_f64() * sample_rate as f64) as u64;
        if let Some(chunk) = chunk
            && !paused
        {
            let frames = chunk.len() as u64 / channels;
            // The chunk ends now, so silence fills whatever came before it.
            pad_to(
                &mut out,
                &mut written,
                due.saturating_sub(frames),
                tolerance,
            )?;
            out(chunk)?;
            written += frames;
        } else if !paused {
            pad_to(&mut out, &mut written, due, tolerance)?;
        }
        if stop.load(Ordering::Relaxed) {
            // Silence right up to the end, so the track is as long as the video.
            let end = (clock.lock().unwrap().elapsed().as_secs_f64() * sample_rate as f64) as u64;
            pad_to(&mut out, &mut written, end, 0)?;
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_leaves_out_pauses() {
        let ms = Duration::from_millis;
        let now = Instant::now();
        // Started 80 ms ago, and paused for the last 30.
        let mut c = Clock {
            start: Some(now - ms(80)),
            paused_at: Some(now - ms(30)),
            paused_for: Duration::ZERO,
        };
        assert_eq!(c.elapsed(), ms(50));
        c.set_paused(false);
        assert!(!c.paused());
        let total = c.elapsed();
        // However long that took, the 30 ms pause is left out.
        let since_start = now.elapsed() + ms(80);
        assert!(total >= ms(50) && total + ms(30) <= since_start, "{total:?}");
    }

    /// Pausing works while the encoder is still starting, before there's
    /// any recording time to leave out.
    #[test]
    fn clock_ignores_pauses_from_before_it_starts() {
        let long_ago = Instant::now() - Duration::from_secs(60);
        // Still paused when it starts, and resumed after.
        let mut c = Clock { paused_at: Some(long_ago), ..Clock::default() };
        c.start();
        assert_eq!(c.elapsed(), Duration::ZERO);
        c.set_paused(false);
        thread::sleep(Duration::from_millis(20));
        assert!(c.elapsed() >= Duration::from_millis(20), "{:?}", c.elapsed());

        // Paused and resumed before it starts.
        let mut c = Clock { paused_at: Some(long_ago), ..Clock::default() };
        c.set_paused(false);
        c.start();
        thread::sleep(Duration::from_millis(20));
        assert!(c.elapsed() >= Duration::from_millis(20), "{:?}", c.elapsed());
    }

    /// A device that doesn't open, as while macOS asks whether snapr may
    /// record sound, is waited for only as long as it's wanted. One that
    /// opens after that is closed again.
    #[test]
    fn microphones_are_looked_for_in_the_background() {
        let (answer, question) = mpsc::channel();
        let (done, is_done) = mpsc::channel();
        let mics = Microphones::find_with(move || question.recv().unwrap(), move || done.send(()).unwrap());
        assert_eq!(mics.names(), None);
        answer.send(vec!["Desk".to_string()]).unwrap();
        is_done.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(mics.names(), Some(&["Desk".to_string()][..]));
    }

    #[test]
    fn a_source_that_doesnt_open_can_be_given_up_on() {
        let (answer, asked) = mpsc::channel::<()>();
        let (stream, closed) = mpsc::channel::<()>();
        let opening = Opening::of(move || {
            asked.recv().unwrap();
            Ok(stream)
        });
        let mut waits = 0;
        let opened = Opening::wait_for(vec![opening], || {
            waits += 1;
            waits < 3
        });
        assert!(opened.is_none());
        answer.send(()).unwrap();
        assert_eq!(closed.recv_timeout(Duration::from_secs(5)), Err(RecvTimeoutError::Disconnected));
    }

    /// So is one that has opened, but whose recording won't start: its
    /// microphone would stay on.
    #[test]
    fn an_open_source_nobody_waits_for_is_closed() {
        let (stream, closed) = mpsc::channel::<()>();
        let opening = Opening::of(move || Ok(stream));
        opening.ready.recv().unwrap().unwrap();
        assert_eq!(closed.try_recv(), Err(mpsc::TryRecvError::Empty));
        drop(opening);
        assert_eq!(closed.recv_timeout(Duration::from_secs(5)), Err(RecvTimeoutError::Disconnected));
    }

    /// A microphone that's missing is heard of even while what's playing is
    /// still being asked about.
    #[test]
    fn a_failure_doesnt_wait_for_the_other_sources() {
        let (_unanswered, asked) = mpsc::channel::<()>();
        let hangs = Opening::of(move || asked.recv().map_err(|e| e.to_string()));
        let fails = Opening::of(|| Err::<(), _>("no microphone found".into()));
        let deadline = Instant::now() + Duration::from_secs(5);
        let opened = Opening::wait_for(vec![hangs, fails], || Instant::now() < deadline);
        assert_eq!(opened.expect("told in time").err().unwrap(), "no microphone found");
    }

    #[test]
    fn a_source_that_opens_late_is_captured() {
        let opening = Opening::of(|| {
            thread::sleep(Duration::from_millis(100));
            Ok(())
        });
        let capture = Opening::wait_for(vec![opening], || true).unwrap().unwrap().remove(0);
        assert_eq!((capture.sample_rate, capture.channels), (48_000, 2));
        capture.finish().unwrap();
    }

    /// Checks that a source that sends nothing for 250 ms comes out as that
    /// much silence.
    fn assert_fills_silence(rx: mpsc::Receiver<Vec<f32>>) {
        let clock = Mutex::new(Clock::default());
        clock.lock().unwrap().start();
        let stop = AtomicBool::new(false);
        let mut out = Vec::new();
        thread::scope(|s| {
            s.spawn(|| {
                thread::sleep(Duration::from_millis(250));
                stop.store(true, Ordering::Relaxed);
            });
            let collect = |samples: Vec<f32>| {
                out.extend(samples);
                Ok(())
            };
            write_samples(rx, collect, &clock, &stop, 1000, 2).unwrap();
        });
        // A frame a millisecond: silence from the start until it stopped.
        let frames = (out.len() / 2) as u128;
        let elapsed = clock.lock().unwrap().elapsed().as_millis();
        assert!(
            frames >= 250 && frames <= elapsed,
            "{frames} frames in {elapsed} ms"
        );
    }

    /// No data at all (silence on a loopback device) still gives a track as
    /// long as the recording.
    #[test]
    fn fills_silence() {
        // The sender stays open, as the stream's does until the recording ends.
        let (_tx, rx) = mpsc::channel::<Vec<f32>>();
        assert_fills_silence(rx);
    }

    /// A source that goes away early (its recorder exited) stays silent
    /// until the end, so the mixer doesn't wait on it while the others pile
    /// up.
    #[test]
    fn ended_source_keeps_filling_silence() {
        let (tx, rx) = mpsc::channel::<Vec<f32>>();
        drop(tx);
        assert_fills_silence(rx);
    }

    /// Raw samples split mid-frame keep the rest for the next read, so the
    /// channels stay in step.
    #[cfg(target_os = "linux")]
    #[test]
    fn monitor_samples_come_in_whole_frames() {
        let bytes: Vec<u8> = [1.0f32, -1.0, 0.5, 0.25].iter().flat_map(|s| s.to_le_bytes()).collect();
        // A frame and a half of stereo, then the rest.
        let mut pending = bytes[..12].to_vec();
        assert_eq!(monitor::take_frames(&mut pending, 2), [1.0, -1.0]);
        assert_eq!(pending.len(), 4);
        pending.extend_from_slice(&bytes[12..]);
        assert_eq!(monitor::take_frames(&mut pending, 2), [0.5, 0.25]);
        assert!(pending.is_empty());
    }

    /// Records two seconds of what's playing, leaving the raw samples (f32,
    /// interleaved) in the temp folder to inspect:
    /// `cargo test records_whats_playing -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn records_whats_playing() {
        let clock = Arc::new(Mutex::new(Clock::default()));
        let (tx, rx) = mpsc::channel();
        let opening = Capture::open(&Source::System, 0, tx, clock.clone()).unwrap();
        let capture = Opening::wait_for(vec![opening], || true).unwrap().unwrap().remove(0);
        clock.lock().unwrap().start();
        thread::sleep(Duration::from_secs(2));
        let (rate, channels) = (capture.sample_rate, capture.channels);
        capture.finish().unwrap();
        let samples: Vec<f32> = rx.try_iter().flat_map(|(_, s)| s).collect();
        let peak = samples.iter().fold(0f32, |m, s| m.max(s.abs()));
        let path = std::env::temp_dir().join("snapr-whats-playing.f32");
        let bytes: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
        std::fs::write(&path, bytes).unwrap();
        println!("{} frames at {rate} Hz x{channels}, peak {peak}, in {}", samples.len() / channels as usize, path.display());
        assert!(samples.len() / channels as usize >= rate as usize);
    }
}
