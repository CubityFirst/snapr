//! Encoding recordings to MP4 (H.264 + AAC) with what the OS provides:
//! Media Foundation on Windows, AVFoundation on macOS. Linux has no system
//! encoder, so it pipes the frames to FFmpeg. WebM (VP9 + Opus) is written
//! on Windows (the VP9 Video Extensions' encoder) and Linux (FFmpeg).
//! Windows and macOS can use FFmpeg too (`open_ffmpeg`), whose x264 and
//! libvpx are sharper for the size than the system's encoders.
//!
//! Video arrives as RGBA frames at a fixed rate and sound as one stream of
//! interleaved stereo f32 samples (already mixed, see `mix`), both following
//! the recording clock, so frame and sample counts are the timestamps. A
//! recorder that can't keep up leaves frames out (`Encoder::skip`), but
//! still counts them.

#[cfg(target_os = "macos")]
mod avf;
mod faststart;
mod ffmpeg;
#[cfg(windows)]
mod mf;
#[cfg(windows)]
mod mf_webm;
pub mod mix;
#[cfg(windows)]
mod opus;
#[cfg(windows)]
mod vp9;
mod webm;

use std::path::Path;

use crate::settings::FfmpegOptions;

/// FFmpeg for recordings: the program (empty finds it on PATH) and how it
/// encodes.
#[derive(Debug, Clone, Default)]
pub struct FfmpegConfig {
    pub program: String,
    pub options: FfmpegOptions,
}

#[derive(Debug, Clone, Copy)]
pub struct VideoFormat {
    /// Even, as 4:2:0 chroma needs.
    pub width: u32,
    pub height: u32,
    pub fps: u32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AudioFormat {
    pub sample_rate: u32,
    pub channels: u16,
}

pub trait Encoder {
    /// Appends a frame (RGBA, `width * height * 4` bytes) lasting 1/fps s.
    fn video(&mut self, rgba: &[u8]) -> Result<(), String>;
    /// Appends the previous frame again. `frame` is that frame, for encoders
    /// that don't keep what they made of it.
    fn repeat(&mut self, frame: &[u8]) -> Result<(), String> {
        self.video(frame)
    }
    /// Leaves out the next `frames` frames: the last one is shown until the
    /// one after them, which keeps its time. `false`, with nothing done, for
    /// encoders that need every frame.
    fn skip(&mut self, _frames: u64) -> bool {
        false
    }
    /// Appends interleaved samples right after the previous ones. Ignored
    /// without an audio track.
    fn audio(&mut self, samples: &[f32]) -> Result<(), String>;
    /// Writes out the file. `Ok(Some(..))` means it was saved, but not quite
    /// as asked (e.g. without sound). Dropping instead leaves an unfinished
    /// file to delete.
    fn finish(self: Box<Self>) -> Result<Option<String>, String>;
}

/// The display an HDR recording is made on, for its metadata.
#[cfg(windows)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HdrInfo {
    pub peak_nits: f32,
    pub sdr_white_nits: f32,
}

/// Starts an HDR10 MP4 (HEVC Main 10) at `out`, which takes P010 frames
/// (see `hdr::to_p010`) instead of RGBA. Needs a GPU encoder.
#[cfg(windows)]
pub fn open_hdr(out: &Path, video: VideoFormat, audio: Option<AudioFormat>, hdr: HdrInfo) -> Result<Box<dyn Encoder>, String> {
    Ok(Box::new(mf::MediaFoundation::open_hdr(out, video, audio, hdr)?))
}

/// Starts an AV1 MP4 at `out`. Needs a GPU encoder.
#[cfg(windows)]
pub fn open_av1(out: &Path, video: VideoFormat, audio: Option<AudioFormat>) -> Result<Box<dyn Encoder>, String> {
    Ok(Box::new(mf::MediaFoundation::open_av1(out, video, audio)?))
}

/// Whether `out` is to be WebM rather than MP4 (by its extension).
pub fn is_webm(out: &Path) -> bool {
    out.extension().is_some_and(|e| e.eq_ignore_ascii_case("webm"))
}

/// Whether recordings can be saved as WebM here.
pub fn webm_supported() -> bool {
    cfg!(any(windows, target_os = "linux"))
}

/// The sample rate the sound must have for `out`, if the format fixes one
/// (Opus in WebM is 48 kHz).
pub fn required_sample_rate(out: &Path) -> Option<u32> {
    is_webm(out).then_some(48_000)
}

/// Starts a video file at `out`: WebM if its extension says so, else MP4.
/// `ffmpeg` is used where the OS has no encoder (Linux).
pub fn open(
    out: &Path,
    video: VideoFormat,
    audio: Option<AudioFormat>,
    #[allow(unused_variables)] ffmpeg: &FfmpegConfig,
) -> Result<Box<dyn Encoder>, String> {
    if is_webm(out) && !webm_supported() {
        return Err("WebM recordings aren't available on this system".into());
    }
    #[cfg(windows)]
    if is_webm(out) {
        return Ok(Box::new(mf_webm::MfWebm::open(out, video, audio)?));
    }
    #[cfg(windows)]
    return Ok(Box::new(mf::MediaFoundation::open(out, video, audio)?));
    #[cfg(target_os = "macos")]
    return Ok(Box::new(avf::AssetWriter::open(out, video, audio)?));
    #[cfg(not(any(windows, target_os = "macos")))]
    return open_ffmpeg(out, video, audio, ffmpeg);
}

/// Starts a video file at `out` with FFmpeg rather than the system's
/// encoder: x264 for MP4, libvpx for WebM.
pub fn open_ffmpeg(
    out: &Path,
    video: VideoFormat,
    audio: Option<AudioFormat>,
    ffmpeg: &FfmpegConfig,
) -> Result<Box<dyn Encoder>, String> {
    Ok(Box::new(ffmpeg::Ffmpeg::open(ffmpeg, out, video, audio)?))
}

/// Whether the FFmpeg at `program` (blank: on `PATH`) can record MP4, or
/// with `webm` WebM: a line to show either way.
pub fn check_ffmpeg(program: &str, webm: bool) -> Result<String, String> {
    ffmpeg::check(program, webm)
}

/// A bit rate that keeps text sharp: about 0.15 bits per pixel per frame.
pub fn video_bitrate(v: VideoFormat) -> u32 {
    let bits = v.width as f64 * v.height as f64 * v.fps as f64 * 0.15;
    bits.clamp(1_000_000.0, 50_000_000.0) as u32
}

/// RGBA to NV12 (a Y plane, then interleaved U/V at half resolution), BT.709
/// limited range. `out` holds `w * h * 3 / 2` bytes; `w` and `h` are even.
///
/// This runs on every frame recorded, so it uses AVX2 where the processor
/// has it (nearly all do): about a third of the time the same code takes
/// with what every x86-64 processor has.
pub fn rgba_to_nv12(rgba: &[u8], w: usize, h: usize, out: &mut [u8]) {
    #[cfg(target_arch = "x86_64")]
    {
        #[target_feature(enable = "avx2")]
        fn avx2(rgba: &[u8], w: usize, h: usize, out: &mut [u8]) {
            nv12(rgba, w, h, out);
        }
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: the processor has AVX2.
            return unsafe { avx2(rgba, w, h, out) };
        }
    }
    nv12(rgba, w, h, out);
}

/// `rgba_to_nv12`, compiled for whichever instructions its caller may use.
/// Pixels are taken as whole integers rather than byte by byte, which the
/// compiler can turn into vector code.
#[inline(always)]
fn nv12(rgba: &[u8], w: usize, h: usize, out: &mut [u8]) {
    // Coefficients scaled by 2^16, including the 219/255 and 224/255 ranges.
    const ROUND: i32 = 1 << 15;
    let (y_plane, uv_plane) = out.split_at_mut(w * h);
    for (row, src) in y_plane.chunks_exact_mut(w).zip(rgba.chunks_exact(w * 4)) {
        for (dst, p) in row.iter_mut().zip(src.as_chunks::<4>().0) {
            let p = u32::from_le_bytes(*p);
            let (r, g, b) = ((p & 255) as i32, (p >> 8 & 255) as i32, (p >> 16 & 255) as i32);
            *dst = (((11966 * r + 40254 * g + 4064 * b + ROUND) >> 16) + 16) as u8;
        }
    }
    for (row, src) in uv_plane.chunks_exact_mut(w).zip(rgba.chunks_exact(w * 8)) {
        let (top, bottom) = src.split_at(w * 4);
        let pairs = top.as_chunks::<8>().0.iter().zip(bottom.as_chunks::<8>().0);
        for (uv, (top, bottom)) in row.as_chunks_mut::<2>().0.iter_mut().zip(pairs) {
            let (top, bottom) = (u64::from_le_bytes(*top), u64::from_le_bytes(*bottom));
            // Sums over the 2x2 block, red and blue side by side in one
            // integer and green in another; divided by 4 with the
            // coefficients below.
            const EVEN: u64 = 0x00ff_00ff_00ff_00ff;
            let sum = |top: u64, bottom: u64| {
                let columns = (top & EVEN) + (bottom & EVEN);
                columns as u32 + (columns >> 32) as u32
            };
            let red_blue = sum(top, bottom);
            let green = sum(top >> 8, bottom >> 8);
            let (r, g, b) = ((red_blue & 0xffff) as i32, (green & 0xffff) as i32, (red_blue >> 16) as i32);
            uv[0] = (((-6598 * r - 22187 * g + 28785 * b + 4 * ROUND) >> 18) + 128) as u8;
            uv[1] = (((28785 * r - 26147 * g - 2638 * b + 4 * ROUND) >> 18) + 128) as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Frames left out leave the others at their own times, and the video as
    /// long as its sound, in every format the system records:
    /// `cargo test frames_left_out -- --ignored --nocapture`.
    #[test]
    #[cfg(any(windows, target_os = "macos"))]
    #[cfg_attr(windows, ignore)]
    fn frames_left_out_leave_the_rest_on_time() {
        let video = VideoFormat { width: 640, height: 360, fps: 30 };
        let audio = AudioFormat { sample_rate: 48_000, channels: 2 };
        // A stretch without a gap, single frames left out, then two seconds.
        let sent: Vec<u64> = (0..10).chain((10..30).step_by(2)).chain([90, 91, 95, 119]).collect();
        type Open = Box<dyn Fn(&Path) -> Result<Box<dyn Encoder>, String>>;
        #[allow(unused_mut)]
        let mut formats: Vec<(&str, usize, Open)> =
            vec![("test.mp4", 4 * 2, Box::new(move |p| open(p, video, Some(audio), &Default::default())))];
        #[cfg(windows)]
        formats.extend([
            ("test.webm", 4 * 2, Box::new(move |p: &Path| open(p, video, Some(audio), &Default::default())) as Open),
            ("av1.mp4", 4 * 2, Box::new(move |p: &Path| open_av1(p, video, Some(audio)))),
            ("hdr.mp4", 3 * 2, Box::new(move |p: &Path| {
                open_hdr(p, video, Some(audio), HdrInfo { peak_nits: 1000.0, sdr_white_nits: 200.0 })
            })),
        ]);
        for (name, half_bytes, open) in formats {
            let path = std::env::temp_dir().join(format!("snapr-gaps-{}-{name}", std::process::id()));
            let mut enc = match open(&path) {
                Ok(e) => e,
                // AV1 and HDR take a GPU that does them.
                Err(e) if !name.starts_with("test") => {
                    println!("{name}: skipped, {e}");
                    continue;
                }
                Err(e) => panic!("{name}: {e}"),
            };
            let mut next = 0;
            for &n in &sent {
                if n > next {
                    assert!(enc.skip(n - next));
                }
                let frame = vec![(60 + n) as u8; 640 * 360 / 2 * half_bytes];
                enc.video(&frame).unwrap();
                enc.audio(&vec![0.1; (n + 1 - next) as usize * 1600 * 2]).unwrap();
                next = n + 1;
            }
            enc.finish().unwrap();

            let info = crate::decode::probe(&path, "").unwrap();
            let mut times = Vec::new();
            crate::decode::pictures(&path, "", info, 0.0, (8, 8), &mut |p| {
                times.push(p.time);
                true
            })
            .unwrap();
            let mut samples = 0;
            crate::decode::sound(&path, "", 0.0, 48_000, 2, &mut |s| {
                samples += s.len();
                true
            })
            .unwrap();
            let sound = samples as f64 / 2.0 / 48_000.0;
            println!("{name}: {info:?}, {} pictures, {sound:.3} s of sound", times.len());
            std::fs::remove_file(&path).unwrap();
            assert_eq!(times.len(), sent.len(), "{name}: {times:?}");
            // Windows' H.264 starts a frame late, gaps or not.
            let start = times[0];
            assert!(start < 0.035, "{name}: starts at {start}");
            for (time, &n) in times.iter().zip(&sent) {
                assert!((time - start - n as f64 / 30.0).abs() < 0.002, "{name}: frame {n} at {time}");
            }
            assert!((info.duration.unwrap() - 4.0).abs() < 0.05, "{name}: {info:?}");
            assert!((sound - 4.0).abs() < 0.06, "{name}: {sound} s of sound");
        }
    }

    fn nv12_of(rgb: [u8; 3]) -> (u8, u8, u8) {
        let rgba: Vec<u8> = (0..4).flat_map(|_| [rgb[0], rgb[1], rgb[2], 255]).collect();
        let mut out = [0u8; 6];
        rgba_to_nv12(&rgba, 2, 2, &mut out);
        assert!(out[..4].iter().all(|&y| y == out[0]));
        (out[0], out[4], out[5])
    }

    #[test]
    fn nv12_matches_bt709() {
        assert_eq!(nv12_of([0, 0, 0]), (16, 128, 128));
        assert_eq!(nv12_of([255, 255, 255]), (235, 128, 128));
        // Reference values from the BT.709 equations, rounded.
        assert_eq!(nv12_of([255, 0, 0]), (63, 102, 240));
        assert_eq!(nv12_of([0, 255, 0]), (173, 42, 26));
        assert_eq!(nv12_of([0, 0, 255]), (32, 240, 118));
    }

    #[test]
    fn nv12_averages_chroma_over_2x2() {
        // One red pixel, three blue: Y follows each pixel, and the chroma is
        // a quarter of the way from blue's to red's.
        let (red, blue) = ([255, 0, 0, 255], [0, 0, 255, 255]);
        let rgba: Vec<u8> = [red, blue, blue, blue].concat();
        let mut out = [0u8; 6];
        rgba_to_nv12(&rgba, 2, 2, &mut out);
        assert_eq!(out, [63, 32, 32, 32, 206, 148]);
    }

    /// Every pixel against the equations worked out one at a time, both as
    /// this processor runs it and without AVX2. The odd width in blocks
    /// leaves some over after whole vectors.
    #[test]
    fn nv12_is_exact_for_any_picture() {
        let (w, h) = (2 * 131, 2 * 17);
        let mut rng = fastrand::Rng::with_seed(7);
        let mut rgba: Vec<u8> = (0..w * h * 4).map(|_| rng.u8(..)).collect();
        // The extremes too, where sums are at their largest.
        rgba[..w * 4 * 2].fill(255);
        rgba[w * 4 * 2..w * 4 * 4].fill(0);

        const ROUND: i32 = 1 << 15;
        let at = |x: usize, y: usize, c: usize| rgba[(y * w + x) * 4 + c] as i32;
        let mut expected = Vec::new();
        for y in 0..h {
            for x in 0..w {
                let (r, g, b) = (at(x, y, 0), at(x, y, 1), at(x, y, 2));
                expected.push((((11966 * r + 40254 * g + 4064 * b + ROUND) >> 16) + 16) as u8);
            }
        }
        for y in (0..h).step_by(2) {
            for x in (0..w).step_by(2) {
                let sum = |c| at(x, y, c) + at(x + 1, y, c) + at(x, y + 1, c) + at(x + 1, y + 1, c);
                let (r, g, b) = (sum(0), sum(1), sum(2));
                expected.push((((-6598 * r - 22187 * g + 28785 * b + 4 * ROUND) >> 18) + 128) as u8);
                expected.push((((28785 * r - 26147 * g - 2638 * b + 4 * ROUND) >> 18) + 128) as u8);
            }
        }

        let mut out = vec![0; w * h * 3 / 2];
        rgba_to_nv12(&rgba, w, h, &mut out);
        assert!(out == expected, "as this processor runs it");
        out.fill(0);
        nv12(&rgba, w, h, &mut out);
        assert!(out == expected, "without AVX2");
    }
}
