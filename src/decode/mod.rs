//! Decoding videos for the Recent page's player and previews, with what the
//! OS provides: Media Foundation on Windows, AVFoundation on macOS. Linux
//! has no system decoder, so FFmpeg does it there.

#[cfg(target_os = "macos")]
mod avf;
// Compiled everywhere so its tests can run on any machine.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod ffmpeg;
#[cfg(windows)]
mod mf;

use std::path::Path;

use image::RgbaImage;

#[cfg(target_os = "macos")]
use avf as platform;
#[cfg(not(any(windows, target_os = "macos")))]
use ffmpeg as platform;
#[cfg(windows)]
use mf as platform;

/// Frame rates above this are shown at this rate.
pub const MAX_FPS: f64 = 60.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Info {
    /// Seconds, if known.
    pub duration: Option<f64>,
    pub fps: f64,
}

/// A decoded frame: when it's shown (seconds) and the picture.
pub struct Picture {
    pub time: f64,
    pub image: RgbaImage,
}

/// The video's length and frame rate; `None` without a video track. `ffmpeg`
/// is the program to use where the OS has no decoder (Linux).
pub fn probe(path: &Path, ffmpeg: &str) -> Option<Info> {
    platform::probe(path, &program(ffmpeg))
}

/// Decodes pictures from `from` seconds on, shrunk to fit `max`, handing
/// each to `each` until it returns `false` or the video ends.
pub fn pictures(
    path: &Path,
    ffmpeg: &str,
    info: Info,
    from: f64,
    max: (u32, u32),
    each: &mut dyn FnMut(Picture) -> bool,
) -> Result<(), String> {
    platform::pictures(path, &program(ffmpeg), info, from, max, each)
}

/// `pictures`, to play along with a clock: `late` says whether it's past a
/// time already. If decoding can't keep up, pictures that are over by then
/// are left out where that helps (Windows), though never for long.
pub fn play(
    path: &Path,
    ffmpeg: &str,
    info: Info,
    from: f64,
    max: (u32, u32),
    late: &dyn Fn(f64) -> bool,
    each: &mut dyn FnMut(Picture) -> bool,
) -> Result<(), String> {
    #[cfg(windows)]
    {
        mf::play(path, &program(ffmpeg), info, from, max, late, each)
    }
    #[cfg(not(windows))]
    {
        let _ = late;
        pictures(path, ffmpeg, info, from, max, each)
    }
}

/// Decodes the sound from `from` seconds on as interleaved f32 samples at
/// `rate` and `channels`, handing each chunk to `each` until it returns
/// `false` or the sound ends. `Ok(false)` if the video has no sound.
pub fn sound(
    path: &Path,
    ffmpeg: &str,
    from: f64,
    rate: u32,
    channels: u16,
    each: &mut dyn FnMut(Vec<f32>) -> bool,
) -> Result<bool, String> {
    platform::sound(path, &program(ffmpeg), from, rate, channels, each)
}

/// The video's first picture, shrunk to fit `max`.
pub fn first_picture(path: &Path, ffmpeg: &str, max: (u32, u32)) -> Option<RgbaImage> {
    let info = probe(path, ffmpeg)?;
    let mut first = None;
    pictures(path, ffmpeg, info, 0.0, max, &mut |p| {
        first = Some(p.image);
        false
    })
    .ok()?;
    first
}

fn program(ffmpeg: &str) -> String {
    match ffmpeg.trim() {
        "" => "ffmpeg".into(),
        p => p.into(),
    }
}

/// The size that fits `max` with the same shape, never larger than `w` x `h`.
pub fn fit(w: u32, h: u32, max: (u32, u32)) -> (u32, u32) {
    let scale = (max.0 as f64 / w as f64).min(max.1 as f64 / h as f64).min(1.0);
    (
        ((w as f64 * scale).round() as u32).max(1),
        ((h as f64 * scale).round() as u32).max(1),
    )
}

/// Where a decoded frame's pixels are in its buffer: `w` x `h` 4-byte
/// pixels, the top row starting at byte `top`, the next `stride` bytes on
/// (negative for bottom-up frames).
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
#[derive(Debug, Clone, Copy)]
pub(crate) struct Layout {
    pub w: u32,
    pub h: u32,
    pub top: usize,
    pub stride: isize,
}

/// Builds an RGBA picture of at most `max` from a decoded frame, with its
/// channels in `order` (indices of red, green and blue). Alpha is made
/// opaque. Shrinking samples each output pixel's area as 2x2 points, which
/// is quick and smooth enough for a preview.
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
pub(crate) fn picture_from(
    data: &[u8],
    layout: Layout,
    order: [usize; 3],
    max: (u32, u32),
) -> Option<RgbaImage> {
    let Layout { w, h, top, stride } = layout;
    let (ow, oh) = fit(w, h, max);
    let row_len = w as usize * 4;
    let row = |y: u32| -> Option<&[u8]> {
        let start = usize::try_from(top as isize + y as isize * stride).ok()?;
        data.get(start..start + row_len)
    };
    let mut out = RgbaImage::new(ow, oh);
    if (ow, oh) == (w, h) {
        for (y, dst) in out.chunks_exact_mut(ow as usize * 4).enumerate() {
            let src = row(y as u32)?;
            for (d, s) in dst.as_chunks_mut::<4>().0.iter_mut().zip(src.as_chunks::<4>().0) {
                d.copy_from_slice(&[s[order[0]], s[order[1]], s[order[2]], 255]);
            }
        }
        return Some(out);
    }
    // Two sample points per axis, at a quarter and three quarters across
    // each output pixel.
    let points = |n: u32, size: u32| -> Vec<[u32; 2]> {
        (0..n)
            .map(|i| {
                let at = |f: f64| (((i as f64 + f) * size as f64 / n as f64) as u32).min(size - 1);
                [at(0.25), at(0.75)]
            })
            .collect()
    };
    let (xs, ys) = (points(ow, w), points(oh, h));
    for (y, dst) in out.chunks_exact_mut(ow as usize * 4).enumerate() {
        let (r0, r1) = (row(ys[y][0])?, row(ys[y][1])?);
        for (x, d) in dst.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let [x0, x1] = xs[x].map(|v| v as usize * 4);
            for (c, &i) in order.iter().enumerate() {
                let sum = r0[x0 + i] as u32 + r0[x1 + i] as u32 + r1[x0 + i] as u32 + r1[x1 + i] as u32;
                d[c] = ((sum + 2) / 4) as u8;
            }
            d[3] = 255;
        }
    }
    Some(out)
}

/// How a decoder's YUV maps to RGB.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Debug, Clone, Copy)]
pub(crate) struct Yuv {
    pub matrix: Matrix,
    /// 0-255 rather than the usual 16-235.
    pub full_range: bool,
    /// HDR10: PQ-coded BT.2020, shown mapped to SDR.
    pub pq: bool,
}

/// YUV coefficients.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Matrix {
    /// SD.
    Bt601,
    /// HD.
    Bt709,
    /// UHD and HDR.
    Bt2020,
}

/// Luminance HDR10 video shows SDR white at (ITU-R BT.2408).
const HDR_REFERENCE_WHITE_NITS: f32 = 203.0;

/// BT.2020 to BT.709 primaries, for linear light.
#[allow(clippy::excessive_precision)] // trailing zeros, to line the columns up
const TO_BT709: [[f32; 3]; 3] = [
    [1.660_491, -0.587_641, -0.072_850],
    [-0.124_550, 1.132_900, -0.008_349],
    [-0.018_151, -0.100_579, 1.118_730],
];

const PQ_M1: f32 = 0.159_301_76;
const PQ_M2: f32 = 78.843_75;
const PQ_C1: f32 = 0.835_937_5;
const PQ_C2: f32 = 18.851_563;
const PQ_C3: f32 = 18.6875;

/// SMPTE ST 2084 (PQ) code (0..1) to nits.
fn pq_to_nits(e: f32) -> f32 {
    let p = e.clamp(0.0, 1.0).powf(1.0 / PQ_M2);
    10_000.0 * ((p - PQ_C1).max(0.0) / (PQ_C2 - PQ_C3 * p)).powf(1.0 / PQ_M1)
}

/// Linear light (1.0 = SDR white) to an sRGB code.
fn srgb_code(linear: f32) -> u8 {
    let c = linear.clamp(0.0, 1.0);
    let v = if c <= 0.003_130_8 { 12.92 * c } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 };
    (v * 255.0).round() as u8
}

/// PQ BT.2020 R'G'B' (0..1) to SDR sRGB: reference white becomes white,
/// brighter colours are scaled down by their brightest channel, keeping
/// their hue.
fn pq_to_srgb(rgb: [f32; 3]) -> [u8; 3] {
    let (rgb, scale) = to_bt709(rgb.map(|c| pq_to_nits(c) / HDR_REFERENCE_WHITE_NITS));
    rgb.map(|c| srgb_code(c * scale))
}

/// Linear BT.2020 to BT.709, and what to scale it by to fit SDR.
#[inline(always)]
fn to_bt709(lin: [f32; 3]) -> ([f32; 3], f32) {
    let m = &TO_BT709;
    let rgb: [f32; 3] = std::array::from_fn(|r| (m[r][0] * lin[0] + m[r][1] * lin[1] + m[r][2] * lin[2]).max(0.0));
    let peak = rgb[0].max(rgb[1]).max(rgb[2]);
    (rgb, if peak > 1.0 { 1.0 / peak } else { 1.0 })
}

/// `pq_to_srgb` from tables: its nine `powf`s for every pixel are too slow
/// to play a video with. Gives the same codes: colours too close to where
/// one code becomes the next for the tables to tell are worked out.
struct PqTables {
    /// Linear light (1.0 = SDR white) at each of `PQ_STEPS` steps, and how
    /// much more it is at the next.
    linear: Box<[[f32; 2]; PQ_STEPS + 1]>,
    /// The sRGB code at each of `SRGB_STEPS` steps, and past the end.
    codes: Box<[u8; SRGB_STEPS + 2]>,
}

const PQ_STEPS: usize = 1 << 13;
const SRGB_STEPS: usize = 1 << 15;
/// How far linear light from the tables can be from `pq_to_nits`'s once it's
/// BT.709, as a part of the brightest channel: up to SDR white, and beyond.
/// It's `pq_to_nits` rounding, not the tables.
const PQ_ERROR: [f32; 2] = [7e-5, 1.2e-4];

impl PqTables {
    fn get() -> &'static Self {
        static TABLES: std::sync::OnceLock<PqTables> = std::sync::OnceLock::new();
        TABLES.get_or_init(|| {
            // `pq_to_nits`, but smooth.
            let linear = |i: usize| -> f64 {
                let p = (i as f64 / PQ_STEPS as f64).min(1.0).powf((1.0 / PQ_M2) as f64);
                let y = (p - PQ_C1 as f64).max(0.0) / (PQ_C2 as f64 - PQ_C3 as f64 * p);
                10_000.0 * y.powf((1.0 / PQ_M1) as f64) / HDR_REFERENCE_WHITE_NITS as f64
            };
            Self {
                linear: Box::new(std::array::from_fn(|i| [linear(i) as f32, (linear(i + 1) - linear(i)) as f32])),
                codes: Box::new(std::array::from_fn(|i| srgb_code(i as f32 / SRGB_STEPS as f32))),
            }
        })
    }

    /// Turns samples into opaque pixels, `BLOCK` at a time (or fewer at the
    /// end), each step for all of them: the compiler can then use vector
    /// instructions for everything but the lookups.
    #[inline(always)]
    fn pixels(&self, samples: &[Sample], to_rgb: impl Fn(Sample) -> [f32; 3], out: &mut [[u8; 4]]) {
        const BLOCK: usize = 64;
        let mut rgb = [[0f32; BLOCK]; 3];
        let (mut low, mut high) = ([[0u32; BLOCK]; 3], [[0u32; BLOCK]; 3]);
        for (samples, out) in samples.chunks(BLOCK).zip(out.chunks_mut(BLOCK)) {
            for (i, s) in samples.iter().enumerate() {
                let c = to_rgb(*s);
                for (row, c) in rgb.iter_mut().zip(c) {
                    row[i] = (c / 255.0).clamp(0.0, 1.0) * PQ_STEPS as f32;
                }
            }
            for c in rgb.as_flattened_mut() {
                // SAFETY: 0 to `PQ_STEPS`, from above, and less for what a
                // block before left in a short one.
                let step = unsafe { c.to_int_unchecked::<i32>() };
                let [start, more] = self.linear[(step as usize).min(PQ_STEPS)];
                *c = start + more * (*c - step as f32);
            }
            for i in 0..BLOCK {
                let (c, scale) = to_bt709([rgb[0][i], rgb[1][i], rgb[2][i]]);
                let c = c.map(|c| (c * scale).min(1.0));
                let peak = c[0].max(c[1]).max(c[2]);
                let part = if scale < 1.0 { PQ_ERROR[1] } else { PQ_ERROR[0] };
                for (n, c) in c.into_iter().enumerate() {
                    // The scale is as far out as the brightest channel.
                    let error = (peak + c) * part + 1e-7;
                    // SAFETY: 0 to `SRGB_STEPS`.
                    let step = |c: f32| unsafe { (c.clamp(0.0, 1.0) * SRGB_STEPS as f32).to_int_unchecked::<i32>() };
                    low[n][i] = step(c - error) as u32;
                    high[n][i] = step(c + error) as u32 + 1;
                }
            }
            for (i, (s, out)) in samples.iter().zip(out).enumerate() {
                let codes = |steps: &[[u32; BLOCK]; 3]| {
                    let [r, g, b] = std::array::from_fn(|n| self.codes[(steps[n][i] as usize).min(SRGB_STEPS + 1)]);
                    [r, g, b, 255]
                };
                *out = codes(&low);
                if *out != codes(&high) {
                    let [r, g, b] = pq_to_srgb(to_rgb(*s).map(|c| c / 255.0));
                    *out = [r, g, b, 255];
                }
            }
        }
    }
}

/// Builds an RGBA picture of at most `max` from an NV12 frame: the Y plane
/// as `layout` (one byte per pixel; `stride` positive), then interleaved
/// U/V at half resolution starting at byte `uv_top`, with the same stride.
/// The work is shared by `threads` threads.
///
/// Every frame of a playing video goes through this, so it works a row at a
/// time in simple loops, which the compiler turns into vector instructions.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn picture_from_nv12(
    data: &[u8],
    layout: Layout,
    uv_top: usize,
    yuv: Yuv,
    max: (u32, u32),
    threads: usize,
) -> Option<RgbaImage> {
    let Layout { w, h, top, stride } = layout;
    let stride = usize::try_from(stride).ok()?;
    if w == 0 || h == 0 {
        return None;
    }
    let (ow, oh) = fit(w, h, max);
    // Two luma samples per axis, at a quarter and three quarters across
    // each output pixel (one sample each when not shrinking); chroma from
    // the middle.
    let points = |i: u32, n: u32, size: u32| -> [usize; 3] {
        let at = |f: f64| (((i as f64 + f) * size as f64 / n as f64) as u32).min(size - 1);
        if n == size { [i, i, i] } else { [at(0.25), at(0.75), at(0.5)] }.map(|p| p as usize)
    };
    let columns: Vec<[usize; 3]> = (0..ow).map(|x| points(x, ow, w)).collect();
    // How much of each row is used, up to the last column.
    let [_, last, last_chroma] = points(ow - 1, ow, w);
    let (luma_len, chroma_len) = (last + 1, (last_chroma | 1) + 1);
    let to_rgb = yuv.to_rgb();
    let tables = yuv.pq.then(PqTables::get);

    // Fills in the rows from `first` on.
    let rows = |first: usize, out: &mut [u8]| -> Option<()> {
        let mut luma = vec![0u16; luma_len];
        let mut samples = vec![Sample::default(); columns.len()];
        let mut seen = tables.map(|t| (t, Seen::new()));
        for (y, dst) in (first as u32..).zip(out.chunks_exact_mut(columns.len() * 4)) {
            let [y0, y1, yc] = points(y, oh, h);
            let a = data.get(top + y0 * stride..)?.get(..luma_len)?;
            let b = data.get(top + y1 * stride..)?.get(..luma_len)?;
            let chroma = data.get(uv_top + yc / 2 * stride..)?.get(..chroma_len)?.as_chunks::<2>().0;
            for (l, (a, b)) in luma.iter_mut().zip(a.iter().zip(b)) {
                *l = *a as u16 + *b as u16;
            }
            for (s, &[x0, x1, xc]) in samples.iter_mut().zip(&columns) {
                *s = Sample::new(luma[x0] + luma[x1], chroma[xc / 2]);
            }
            let dst = dst.as_chunks_mut::<4>().0;
            match &mut seen {
                None => {
                    for (d, s) in dst.iter_mut().zip(&samples) {
                        // Rounded to the nearest. `round` is slow, and so is
                        // `as` checking what fits.
                        // SAFETY: 0.5 to 255.5 (the samples make no NaNs).
                        let [r, g, b] =
                            to_rgb(*s).map(|c| unsafe { (c.clamp(0.0, 255.0) + 0.5).to_int_unchecked::<i32>() });
                        *d = (r | g << 8 | b << 16 | 255 << 24).to_le_bytes();
                    }
                }
                Some((tables, seen)) => seen.pixels(&samples, dst, |new, out| tables.pixels(new, &to_rgb, out)),
            }
        }
        Some(())
    };

    let mut out = RgbaImage::new(ow, oh);
    let part = (oh as usize).div_ceil(threads.max(1));
    std::thread::scope(|scope| {
        let mut parts = out.chunks_mut(part * ow as usize * 4).enumerate();
        // This thread does the first.
        let mine = parts.next();
        let rows = &rows;
        let others: Vec<_> = parts.map(|(n, out)| scope.spawn(move || rows(n * part, out))).collect();
        let mine = mine.and_then(|(_, out)| rows(0, out));
        others.into_iter().fold(mine, |all, part| all.and(part.join().ok()?))
    })?;
    Some(out)
}

/// What an output pixel is made from: the sum of four luma samples (the low
/// half), then U and V.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Sample(u32);

impl Sample {
    #[inline(always)]
    fn new(luma: u16, uv: [u8; 2]) -> Self {
        Self(luma as u32 | (u16::from_le_bytes(uv) as u32) << 16)
    }
}

/// The pixels lately made from HDR samples. Even with `PqTables`, working
/// one out takes longer than finding it here, and pictures repeat colours.
struct Seen {
    /// By a hash of the sample, of 16 bits.
    pixels: Vec<(Sample, [u8; 4])>,
    /// The samples of a row that weren't here, and where they were in it.
    new: Vec<Sample>,
    places: Vec<u32>,
    made: Vec<[u8; 4]>,
}

impl Seen {
    fn new() -> Self {
        Self {
            // No sample is all ones: the brightness goes up to 1020.
            pixels: vec![(Sample(u32::MAX), [0; 4]); 1 << 16],
            new: Vec::new(),
            places: Vec::new(),
            made: Vec::new(),
        }
    }

    /// Fills in a row, with `make` for the samples that are new.
    fn pixels(&mut self, samples: &[Sample], out: &mut [[u8; 4]], make: impl FnOnce(&[Sample], &mut [[u8; 4]])) {
        let place = |s: Sample| (s.0.wrapping_mul(0x9E37_79B1) >> 16) as usize;
        self.new.clear();
        self.places.clear();
        for (i, (s, out)) in samples.iter().zip(&mut *out).enumerate() {
            let (sample, pixel) = self.pixels[place(*s)];
            *out = pixel;
            if sample != *s {
                self.new.push(*s);
                self.places.push(i as u32);
            }
        }
        self.made.resize(self.new.len(), [0; 4]);
        make(&self.new, &mut self.made);
        for ((s, pixel), i) in self.new.iter().zip(&self.made).zip(&self.places) {
            self.pixels[place(*s)] = (*s, *pixel);
            out[*i as usize] = *pixel;
        }
    }
}

impl Yuv {
    /// Turns a sample into R'G'B' (0..255, or beyond).
    #[inline(always)]
    fn to_rgb(self) -> impl Fn(Sample) -> [f32; 3] {
        let (kr, kb) = match self.matrix {
            Matrix::Bt601 => (0.299, 0.114),
            Matrix::Bt709 => (0.2126, 0.0722),
            Matrix::Bt2020 => (0.2627, 0.0593),
        };
        let kg = 1.0 - kr - kb;
        let (y_scale, y_offset, c_scale) = if self.full_range {
            (1.0, 0.0, 1.0)
        } else {
            (255.0 / 219.0, 16.0, 255.0 / 224.0)
        };
        move |Sample(p)| {
            // Signed, which vector instructions can make floats of.
            let [l, u, v] = [p & 0xffff, p >> 16 & 0xff, p >> 24].map(|c| c as i32 as f32);
            let l = (l / 4.0 - y_offset) * y_scale;
            let (u, v) = ((u - 128.0) * c_scale, (v - 128.0) * c_scale);
            let r = l + 2.0 * (1.0 - kr) * v;
            let b = l + 2.0 * (1.0 - kb) * u;
            let g = l - (2.0 * kb * (1.0 - kb) * u + 2.0 * kr * (1.0 - kr) * v) / kg;
            [r, g, b]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `picture_from_nv12` as it was first written, a pixel at a time, to
    /// compare with.
    fn by_pixel(
        data: &[u8],
        layout: Layout,
        uv_top: usize,
        yuv: Yuv,
        max: (u32, u32),
    ) -> Option<RgbaImage> {
        let Layout { w, h, top, stride } = layout;
        let stride = usize::try_from(stride).ok()?;
        let (ow, oh) = fit(w, h, max);
        let (kr, kb) = match yuv.matrix {
            Matrix::Bt601 => (0.299, 0.114),
            Matrix::Bt709 => (0.2126, 0.0722),
            Matrix::Bt2020 => (0.2627, 0.0593),
        };
        let kg = 1.0 - kr - kb;
        let (y_scale, y_offset, c_scale) = if yuv.full_range {
            (1.0, 0.0, 1.0)
        } else {
            (255.0 / 219.0, 16.0, 255.0 / 224.0)
        };
        let luma = |x: u32, y: u32| -> Option<f32> { data.get(top + y as usize * stride + x as usize).map(|&v| v as f32) };
        let chroma = |x: u32, y: u32| -> Option<(f32, f32)> {
            let at = uv_top + (y / 2) as usize * stride + (x / 2 * 2) as usize;
            Some((*data.get(at)? as f32 - 128.0, *data.get(at + 1)? as f32 - 128.0))
        };
        // Two luma samples per axis, at a quarter and three quarters across
        // each output pixel (one sample each when not shrinking); chroma from
        // the middle.
        let points = |i: u32, n: u32, size: u32| -> [u32; 3] {
            let at = |f: f64| (((i as f64 + f) * size as f64 / n as f64) as u32).min(size - 1);
            if n == size { [i, i, i] } else { [at(0.25), at(0.75), at(0.5)] }
        };
        let mut out = RgbaImage::new(ow, oh);
        for oy in 0..oh {
            let [y0, y1, yc] = points(oy, oh, h);
            for ox in 0..ow {
                let [x0, x1, xc] = points(ox, ow, w);
                let l = (luma(x0, y0)? + luma(x1, y0)? + luma(x0, y1)? + luma(x1, y1)?) / 4.0;
                let (u, v) = chroma(xc, yc)?;
                let l = (l - y_offset) * y_scale;
                let (u, v) = (u * c_scale, v * c_scale);
                let r = l + 2.0 * (1.0 - kr) * v;
                let b = l + 2.0 * (1.0 - kb) * u;
                let g = l - (2.0 * kb * (1.0 - kb) * u + 2.0 * kr * (1.0 - kr) * v) / kg;
                let [r, g, b] = if yuv.pq {
                    pq_to_srgb([r, g, b].map(|c| c / 255.0))
                } else {
                    [r, g, b].map(|c| c.round().clamp(0.0, 255.0) as u8)
                };
                out.put_pixel(ox, oy, image::Rgba([r, g, b, 255]));
            }
        }
        Some(out)
    }

    const FORMATS: [Yuv; 12] = {
        let mut all = [Yuv { matrix: Matrix::Bt601, full_range: false, pq: false }; 12];
        let mut i = 0;
        while i < 12 {
            all[i].matrix = [Matrix::Bt601, Matrix::Bt709, Matrix::Bt2020][i / 4];
            all[i].full_range = i % 2 == 1;
            all[i].pq = i % 4 >= 2;
            i += 1;
        }
        all
    };

    /// Compares pictures with every brightness (in quarters), every V and
    /// one U each: halved, so each pixel is made from its own four samples.
    fn compare_colours(yuv: Yuv, u: u8) {
        const LUMAS: usize = 4 * 255 + 1;
        let (w, h) = (LUMAS * 2, 512);
        let mut data = vec![0; w * h * 3 / 2];
        let (luma, chroma) = data.split_at_mut(w * h);
        for (y, row) in luma.chunks_exact_mut(w).enumerate() {
            for (x, l) in row.iter_mut().enumerate() {
                // The four samples add up to `x / 2`.
                *l = ((x / 2 + x % 2 + y % 2 * 2) / 4) as u8;
            }
        }
        for (y, row) in chroma.chunks_exact_mut(w).enumerate() {
            row.as_chunks_mut::<2>().0.fill([u, y as u8]);
        }
        let layout = Layout {
            w: w as u32,
            h: h as u32,
            top: 0,
            stride: w as isize,
        };
        let max = (LUMAS as u32, 256);
        let old = by_pixel(&data, layout, w * h, yuv, max).unwrap();
        assert_eq!(old.dimensions(), max);
        assert!(picture_from_nv12(&data, layout, w * h, yuv, max, 1).unwrap() == old, "{yuv:?}, U {u}");
    }

    #[test]
    fn nv12_colours_match_the_arithmetic() {
        for (yuv, u) in FORMATS.into_iter().zip([0, 77, 128, 255].into_iter().cycle()) {
            compare_colours(yuv, u);
        }
    }

    /// The same for every U (800 million colours; 10 s of every core):
    /// `cargo test --release every_nv12_colour -- --ignored`.
    #[test]
    #[ignore]
    fn every_nv12_colour_matches_the_arithmetic() {
        let next = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..std::thread::available_parallelism().map_or(1, |n| n.get()) {
                scope.spawn(|| {
                    loop {
                        let n = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some(yuv) = FORMATS.get(n / 256) else {
                            break;
                        };
                        compare_colours(*yuv, n as u8);
                    }
                });
            }
        });
    }

    /// Every shape of frame, whole or cut short, and any number of threads.
    #[test]
    fn nv12_layouts_match_the_arithmetic() {
        let mut rng = fastrand::Rng::with_seed(1);
        let (mut whole, mut cut) = (0, 0);
        for n in 0..3000 {
            let (w, h) = (rng.u32(1..80), rng.u32(1..50));
            let stride = rng.usize((w as usize).saturating_sub(2)..w as usize + 20);
            let (top, gap) = (rng.usize(..30), rng.usize(..30));
            let uv_top = top + h as usize * stride + gap;
            let len = uv_top + h.div_ceil(2) as usize * stride + 2;
            // Few enough colours to repeat, in some.
            let shades = rng.u8(1..);
            let mut data: Vec<u8> = (0..len).map(|_| rng.u8(..=shades)).collect();
            if rng.bool() {
                data.truncate(rng.usize(..=len));
            }
            let layout = Layout {
                w,
                h,
                top,
                stride: stride as isize,
            };
            let max = if rng.bool() { (w, h) } else { (rng.u32(1..90), rng.u32(1..60)) };
            let yuv = FORMATS[n % FORMATS.len()];
            let threads = rng.usize(0..6);
            let old = by_pixel(&data, layout, uv_top, yuv, max);
            let new = picture_from_nv12(&data, layout, uv_top, yuv, max, threads);
            assert!(new == old, "{layout:?} {uv_top} {yuv:?} {max:?} {threads}, {} of {len} bytes", data.len());
            *if old.is_some() { &mut whole } else { &mut cut } += 1;
        }
        assert!(whole > 1000 && cut > 1000, "{whole} whole, {cut} cut short");
        // No picture, and rows that go backwards.
        for (w, h, stride) in [(0, 4, 4), (4, 0, 4), (4, 4, -4)] {
            let layout = Layout { w, h, top: 0, stride };
            assert!(picture_from_nv12(&[0; 64], layout, 16, FORMATS[0], (9, 9), 2).is_none());
        }
    }

    #[test]
    fn maps_hdr10_to_sdr() {
        // Reference white (203 nits, PQ ~0.58) is white; black is black.
        assert_eq!(pq_to_srgb([0.5806; 3]), [255, 255, 255]);
        assert_eq!(pq_to_srgb([0.0; 3]), [0, 0, 0]);
        // 1000-nit white is still just white; a dim grey stays grey.
        assert_eq!(pq_to_srgb([0.7518; 3]), [255, 255, 255]);
        let grey = pq_to_srgb([0.4; 3]);
        assert!(grey[0] == grey[1] && grey[1] == grey[2] && (60..200).contains(&grey[0]), "{grey:?}");
        assert!((pq_to_nits(0.5081) - 100.0).abs() < 1.0);
    }

    #[test]
    fn converts_nv12() {
        let yuv = Yuv {
            matrix: Matrix::Bt709,
            full_range: false,
            pq: false,
        };
        // 2x2 of BT.709 limited-range red, then 2x2 white.
        for ([y, u, v], rgb) in [([63, 102, 240], [255, 0, 0]), ([235, 128, 128], [255, 255, 255])] {
            let data = [y, y, y, y, u, v];
            let layout = Layout {
                w: 2,
                h: 2,
                top: 0,
                stride: 2,
            };
            let img = picture_from_nv12(&data, layout, 4, yuv, (10, 10), 1).unwrap();
            for px in img.pixels() {
                for c in 0..3 {
                    assert!((px[c] as i32 - rgb[c]).abs() <= 2, "{:?} vs {rgb:?}", px.0);
                }
            }
        }
    }

    /// Encodes clips with snapr's encoder and decodes them again (top half
    /// red, bottom half blue, one second with a tone):
    /// `cargo test decodes_own_recording -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn decodes_own_recording() {
        use crate::encode::{self, AudioFormat, VideoFormat};
        for (w, h) in [(320u32, 200u32), (1920, 1080)] {
            let path = std::env::temp_dir().join(format!("snapr-decode-{w}x{h}.mp4"));
            let video = VideoFormat {
                width: w,
                height: h,
                fps: 30,
            };
            let audio = AudioFormat {
                sample_rate: 48_000,
                channels: 2,
            };
            let mut enc = encode::open(&path, video, Some(audio), &Default::default()).unwrap();
            let frame: Vec<u8> = (0..w * h)
                .flat_map(|i| if i / w < h / 2 { [220, 30, 30, 255] } else { [30, 30, 220, 255] })
                .collect();
            for n in 0..30 {
                enc.video(&frame).unwrap();
                let tone: Vec<f32> = (0..1600)
                    .flat_map(|i| {
                        let s = ((n * 1600 + i) as f32 / 48_000.0 * 440.0 * std::f32::consts::TAU).sin() * 0.2;
                        [s, s]
                    })
                    .collect();
                enc.audio(&tone).unwrap();
            }
            enc.finish().unwrap();

            let info = probe(&path, "").expect("probe");
            println!("{w}x{h}: {info:?}");
            assert!((info.duration.unwrap() - 1.0).abs() < 0.1);
            assert!((info.fps - 30.0).abs() < 0.01);

            let mut times = Vec::new();
            let mut first = None;
            pictures(&path, "", info, 0.0, (1600, 1000), &mut |p| {
                times.push(p.time);
                first.get_or_insert(p.image);
                true
            })
            .unwrap();
            let first = first.unwrap();
            println!("  {} pictures, {:?}, first at {:.3}", times.len(), first.dimensions(), times[0]);
            assert_eq!(times.len(), 30);
            assert_eq!(first.dimensions(), fit(w, h, (1600, 1000)));
            let (fw, fh) = first.dimensions();
            let top = first.get_pixel(fw / 2, fh / 8).0;
            let bottom = first.get_pixel(fw / 2, fh * 7 / 8).0;
            println!("  top {top:?}, bottom {bottom:?}");
            assert!(top[0] > 180 && top[2] < 80, "top isn't red: {top:?}");
            assert!(bottom[2] > 180 && bottom[0] < 80, "bottom isn't blue: {bottom:?}");

            let mut seeked = None;
            pictures(&path, "", info, 0.5, (1600, 1000), &mut |p| {
                seeked = Some(p.time);
                false
            })
            .unwrap();
            println!("  seek to 0.5 starts at {seeked:?}");
            assert!((seeked.unwrap() - 0.5).abs() < 0.04);

            // Behind by half a second: only what's over by then is left out.
            let mut caught_up = Vec::new();
            play(&path, "", info, 0.0, (1600, 1000), &|t| t < 0.51, &mut |p| {
                caught_up.push(p.time);
                true
            })
            .unwrap();
            println!("  behind: {} pictures", caught_up.len());
            times.retain(|t| *t > 0.49);
            assert!(caught_up.ends_with(&times), "{caught_up:?}");

            for (rate, channels, from) in [(48_000, 2, 0.0), (44_100, 1, 0.0), (48_000, 2, 0.5)] {
                let mut samples = 0;
                let had = sound(&path, "", from, rate, channels, &mut |s| {
                    samples += s.len();
                    true
                })
                .unwrap();
                let secs = samples as f64 / channels as f64 / rate as f64;
                println!("  sound at {rate} Hz x{channels} from {from}: {secs:.3} s");
                assert!(had);
                assert!((secs - (1.0 - from)).abs() < 0.06, "{secs}");
            }
        }
    }

    #[test]
    fn fits_inside_without_growing() {
        assert_eq!(fit(3840, 2160, (1600, 1000)), (1600, 900));
        assert_eq!(fit(1000, 2000, (1600, 1000)), (500, 1000));
        assert_eq!(fit(320, 200, (1600, 1000)), (320, 200));
    }

    #[test]
    fn converts_bgr_bottom_up() {
        // 2x2 BGRX, bottom row first: blue, green / red, white on top.
        let data = [
            255, 0, 0, 0, 0, 255, 0, 0, // bottom: blue, green
            0, 0, 255, 0, 255, 255, 255, 0, // top: red, white
        ];
        let layout = Layout {
            w: 2,
            h: 2,
            top: 8,
            stride: -8,
        };
        let img = picture_from(&data, layout, [2, 1, 0], (10, 10)).unwrap();
        assert_eq!(img.get_pixel(0, 0).0, [255, 0, 0, 255]);
        assert_eq!(img.get_pixel(1, 0).0, [255, 255, 255, 255]);
        assert_eq!(img.get_pixel(0, 1).0, [0, 0, 255, 255]);
        assert_eq!(img.get_pixel(1, 1).0, [0, 255, 0, 255]);
    }

    #[test]
    fn shrinks_by_averaging() {
        // 4x2 RGBA: left half black, right half white; to 2x1.
        let px = |v: u8| [v, v, v, 255];
        let row = [px(0), px(0), px(255), px(255)].concat();
        let data = [row.clone(), row].concat();
        let layout = Layout {
            w: 4,
            h: 2,
            top: 0,
            stride: 16,
        };
        let img = picture_from(&data, layout, [0, 1, 2], (2, 1)).unwrap();
        assert_eq!(img.dimensions(), (2, 1));
        assert_eq!(img.get_pixel(0, 0).0, [0, 0, 0, 255]);
        assert_eq!(img.get_pixel(1, 0).0, [255, 255, 255, 255]);
    }
}
