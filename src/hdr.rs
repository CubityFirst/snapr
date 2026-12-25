//! Windows displays in HDR mode. Captured the usual way they can come out
//! washed out, so they're captured as 16-bit float (scRGB: linear, BT.709
//! primaries, 1.0 = 80 nits) and mapped to SDR here: the user's SDR
//! brightness becomes white, so ordinary windows look exactly as they do on
//! screen. Brighter HDR highlights can't be brighter than white in an SDR
//! picture; they're scaled to fit by their brightest channel, so they keep
//! their colour rather than turning white or shifting hue.

use std::cell::Cell;
use std::rc::Rc;

use image::RgbaImage;
use windows::Win32::Devices::Display::{
    DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL, DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
    DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO,
    DISPLAYCONFIG_SDR_WHITE_LEVEL, DISPLAYCONFIG_SOURCE_DEVICE_NAME, DisplayConfigGetDeviceInfo,
    GetDisplayConfigBufferSizes, QDC_ONLY_ACTIVE_PATHS, QueryDisplayConfig,
};
use windows::Win32::Foundation::{HMODULE, RECT};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
    D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING, D3D11CreateDevice, ID3D11Device,
    ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO, IDXGIAdapter1,
    IDXGIFactory1, IDXGIOutput5, IDXGIOutput6, IDXGIOutputDuplication, IDXGIResource,
};
use windows::core::Interface;

use crate::capture::Rect;
use crate::cursor;
use crate::dxgi::Turn;

/// A display in HDR mode.
pub struct HdrDisplay {
    /// Where it is on the desktop, in physical pixels.
    pub rect: Rect,
    /// The brightness of SDR white (the "SDR content brightness" setting).
    pub sdr_white_nits: f32,
    /// The display's peak brightness.
    pub peak_nits: f32,
    adapter: IDXGIAdapter1,
    output: IDXGIOutput5,
    /// Shared by the adapter's displays, as opening one takes a while: the
    /// first to be captured leaves it here for the next. It goes with them,
    /// so nothing keeps the GPU awake after a capture.
    device: Rc<Cell<Option<Device>>>,
}

type Device = (ID3D11Device, ID3D11DeviceContext);

/// The displays currently in HDR mode.
pub fn displays() -> Vec<HdrDisplay> {
    // SAFETY: DXGI enumeration; everything is reference counted.
    unsafe { find() }.unwrap_or_default()
}

unsafe fn find() -> windows::core::Result<Vec<HdrDisplay>> {
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        let mut found = Vec::new();
        let mut a = 0;
        while let Ok(adapter) = factory.EnumAdapters1(a) {
            a += 1;
            let device = Rc::default();
            let mut o = 0;
            while let Ok(output) = adapter.EnumOutputs(o) {
                o += 1;
                let (Ok(output6), Ok(output5)) = (output.cast::<IDXGIOutput6>(), output.cast::<IDXGIOutput5>())
                else {
                    continue;
                };
                let Ok(desc) = output6.GetDesc1() else {
                    continue;
                };
                if !desc.AttachedToDesktop.as_bool() || desc.ColorSpace != DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020 {
                    continue;
                }
                let RECT { left, top, right, bottom } = desc.DesktopCoordinates;
                let name = String::from_utf16_lossy(&desc.DeviceName);
                found.push(HdrDisplay {
                    rect: Rect {
                        x: left,
                        y: top,
                        w: (right - left) as u32,
                        h: (bottom - top) as u32,
                    },
                    sdr_white_nits: sdr_white(name.trim_end_matches('\0')).unwrap_or(80.0),
                    peak_nits: desc.MaxLuminance.max(100.0),
                    adapter: adapter.clone(),
                    output: output5,
                    device: Rc::clone(&device),
                });
            }
        }
        Ok(found)
    }
}

/// The SDR white level of the display with GDI name `device`
/// (`\\.\DISPLAY1`), in nits.
unsafe fn sdr_white(device: &str) -> Option<f32> {
    unsafe {
        let (mut paths, mut modes) = (0, 0);
        GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut paths, &mut modes).ok().ok()?;
        let mut path_info = vec![DISPLAYCONFIG_PATH_INFO::default(); paths as usize];
        let mut mode_info = vec![DISPLAYCONFIG_MODE_INFO::default(); modes as usize];
        QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &mut paths,
            path_info.as_mut_ptr(),
            &mut modes,
            mode_info.as_mut_ptr(),
            None,
        )
        .ok()
        .ok()?;
        for path in &path_info[..paths as usize] {
            let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
                header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                    r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                    size: size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                    adapterId: path.sourceInfo.adapterId,
                    id: path.sourceInfo.id,
                },
                ..Default::default()
            };
            if DisplayConfigGetDeviceInfo(&mut source.header) != 0 {
                continue;
            }
            let name = String::from_utf16_lossy(&source.viewGdiDeviceName);
            if name.trim_end_matches('\0') != device {
                continue;
            }
            let mut white = DISPLAYCONFIG_SDR_WHITE_LEVEL {
                header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                    r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL,
                    size: size_of::<DISPLAYCONFIG_SDR_WHITE_LEVEL>() as u32,
                    adapterId: path.targetInfo.adapterId,
                    id: path.targetInfo.id,
                },
                ..Default::default()
            };
            if DisplayConfigGetDeviceInfo(&mut white.header) != 0 {
                return None;
            }
            // In thousandths of 80 nits.
            return Some(white.SDRWhiteLevel as f32 * 80.0 / 1000.0);
        }
        None
    }
}

impl HdrDisplay {
    /// The display's picture, tone-mapped to SDR.
    pub fn capture(&self) -> Result<RgbaImage, String> {
        // SAFETY: Direct3D calls on objects created here; the mapped
        // texture is read within its row pitch and unmapped.
        unsafe { self.duplicate() }.map_err(|e| format!("couldn't capture the HDR display: {}", e.message()))
    }

    unsafe fn duplicate(&self) -> windows::core::Result<RgbaImage> {
        unsafe {
            let (device, context) = match self.device.take() {
                Some(open) => open,
                None => device(&self.adapter)?,
            };
            let duplication = self.output.DuplicateOutput1(&device, 0, &[DXGI_FORMAT_R16G16B16A16_FLOAT])?;
            // Frames that only move the pointer come with an empty picture;
            // wait for one with the desktop (a new duplication gets one
            // straight away).
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
            loop {
                let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
                let mut resource: Option<IDXGIResource> = None;
                duplication.AcquireNextFrame(250, &mut info, &mut resource)?;
                if info.LastPresentTime == 0 {
                    let _ = duplication.ReleaseFrame();
                    if std::time::Instant::now() > deadline {
                        return Err(windows::Win32::Graphics::Dxgi::DXGI_ERROR_WAIT_TIMEOUT.into());
                    }
                    continue;
                }
                let result = (|| {
                    let texture: ID3D11Texture2D = resource.as_ref().expect("acquired").cast()?;
                    let turn = Turn::of(&duplication);
                    read_texture(&device, &context, &texture, &ToneMap::new(self.sdr_white_nits), turn)
                })();
                let _ = duplication.ReleaseFrame();
                // One that failed isn't passed on: the GPU may have been reset.
                if result.is_ok() {
                    self.device.set(Some((device, context)));
                }
                return result;
            }
        }
    }
}

impl HdrDisplay {
    /// A continuous capture of `region` (relative to the display), for
    /// recording. Waits for the display's current picture.
    pub fn duplicate_region(&self, region: Rect) -> Result<Duplicator, String> {
        // SAFETY: as in `duplicate`.
        unsafe { Duplicator::new(self, region) }
            .map_err(|e| format!("couldn't capture the HDR display: {}", e.message()))
    }
}

/// Captures part of an HDR display as it changes, as half floats (scRGB).
/// Like `dxgi::Duplicator`, it's restarted when Windows takes it away.
pub struct Duplicator {
    /// The display's top-left corner on the desktop.
    origin: (i32, i32),
    /// `None` while Windows has taken it away.
    capture: Option<Capture>,
    recovery: crate::dxgi::Recovery,
    region: Rect,
    /// The latest picture: RGBA half floats.
    latest: Vec<u16>,
    pub sdr_white_nits: f32,
    pub peak_nits: f32,
}

/// A running duplication of the display.
struct Capture {
    context: ID3D11DeviceContext,
    duplication: IDXGIOutputDuplication,
    turn: Turn,
    /// Where the region is in the display's picture.
    area: Rect,
    /// Readable copy of that area.
    staging: ID3D11Texture2D,
}

/// Starts duplicating `display`, with a readable texture for `region` of
/// it.
unsafe fn open(display: &HdrDisplay, region: Rect) -> windows::core::Result<Capture> {
    unsafe {
        let fits = region.x as i64 + region.w as i64 <= display.rect.w as i64
            && region.y as i64 + region.h as i64 <= display.rect.h as i64;
        if !fits {
            return Err(crate::dxgi::display_gone(
                "the display's resolution is too small for the area now",
            ));
        }
        let (device, context) = device(&display.adapter)?;
        let duplication = display.output.DuplicateOutput1(&device, 0, &[DXGI_FORMAT_R16G16B16A16_FLOAT])?;
        let turn = Turn::of(&duplication);
        let area = turn.area(region, (display.rect.w, display.rect.h));
        let desc = D3D11_TEXTURE2D_DESC {
            Width: area.w,
            Height: area.h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut staging = None;
        device.CreateTexture2D(&desc, None, Some(&mut staging))?;
        Ok(Capture {
            context,
            duplication,
            turn,
            area,
            staging: staging.expect("created"),
        })
    }
}

impl Duplicator {
    unsafe fn new(display: &HdrDisplay, region: Rect) -> windows::core::Result<Self> {
        unsafe {
            let mut dup = Self {
                origin: (display.rect.x, display.rect.y),
                capture: Some(open(display, region)?),
                recovery: crate::dxgi::Recovery::default(),
                region,
                latest: vec![0; region.w as usize * region.h as usize * 4],
                sdr_white_nits: display.sdr_white_nits,
                peak_nits: display.peak_nits,
            };
            // A new duplication sends the whole desktop straight away.
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
            while !dup.take(250)? {
                if std::time::Instant::now() > deadline {
                    return Err(DXGI_ERROR_WAIT_TIMEOUT.into());
                }
            }
            Ok(dup)
        }
    }

    /// Takes in the screen if it changed within `timeout_ms`; `true` if it
    /// did. When Windows takes the capture away, it's restarted, and the
    /// picture stays as it was until then.
    pub fn poll(&mut self, timeout_ms: u32) -> Result<bool, String> {
        if self.capture.is_some() {
            // SAFETY: as in `duplicate`.
            match unsafe { self.take(timeout_ms) } {
                Ok(changed) => return Ok(changed),
                Err(e) => {
                    self.capture = None;
                    self.recovery.lost(&e);
                }
            }
        }
        if !self.recovery.due() {
            return Ok(false);
        }
        let reopened = displays()
            .into_iter()
            .find(|d| (d.rect.x, d.rect.y) == self.origin)
            .ok_or_else(|| crate::dxgi::display_gone("the display isn't in HDR mode any more"))
            // SAFETY: as in `duplicate`.
            .and_then(|display| unsafe { open(&display, self.region) });
        match reopened {
            Ok(capture) => {
                self.capture = Some(capture);
                self.recovery.back();
                Ok(false)
            }
            Err(e) => self
                .recovery
                .failed(&e)
                .map(|()| false)
                .map_err(|why| format!("the HDR capture stopped: {why}")),
        }
    }

    unsafe fn take(&mut self, timeout_ms: u32) -> windows::core::Result<bool> {
        unsafe {
            let Capture {
                context,
                duplication,
                turn,
                area,
                staging,
            } = self.capture.as_ref().expect("running");
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource: Option<IDXGIResource> = None;
            match duplication.AcquireNextFrame(timeout_ms, &mut info, &mut resource) {
                Ok(()) => {}
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(false),
                Err(e) => return Err(e),
            }
            // Only the pointer moved: the picture is unchanged.
            if info.LastPresentTime == 0 {
                let _ = duplication.ReleaseFrame();
                return Ok(false);
            }
            let copied = (|| {
                let texture: ID3D11Texture2D = resource.as_ref().expect("acquired").cast()?;
                let r = *area;
                let area = D3D11_BOX {
                    left: r.x as u32,
                    top: r.y as u32,
                    front: 0,
                    right: r.x as u32 + r.w,
                    bottom: r.y as u32 + r.h,
                    back: 1,
                };
                context.CopySubresourceRegion(staging, 0, 0, 0, 0, &texture, 0, Some(&area));
                windows::core::Result::Ok(())
            })();
            let _ = duplication.ReleaseFrame();
            copied?;
            let mut mapped = Default::default();
            context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            // The last row's padding may not be there.
            let pitch = mapped.RowPitch as usize / 2;
            let len = pitch * (area.h as usize - 1) + area.w as usize * 4;
            let pixels = std::slice::from_raw_parts(mapped.pData as *const u16, len);
            let size = (self.region.w as usize, self.region.h as usize);
            turn.upright(pixels, pitch, size, &mut self.latest, |p| *p);
            context.Unmap(staging, 0);
            Ok(true)
        }
    }

    /// The latest picture, tone-mapped to SDR (for a preview).
    pub fn sdr_picture(&self) -> RgbaImage {
        let Rect { w, h, .. } = self.region;
        ToneMap::new(self.sdr_white_nits).picture(&self.latest, w as usize * 4, w, h)
    }

    /// The latest picture as HDR10 P010 (see `to_p010`), with the pointer
    /// drawn in at `cursor` (its top-left, relative to the region).
    pub fn p010(&self, cursor: Option<((i32, i32), &cursor::Image)>, out: &mut Vec<u8>) {
        to_p010(&self.latest, self.region.w as usize, self.region.h as usize, self.sdr_white_nits, cursor, out);
    }
}

/// BT.709 to BT.2020 primaries, for linear light.
const TO_BT2020: [[f32; 3]; 3] = [
    [0.627_404, 0.329_283, 0.043_313],
    [0.069_097, 0.919_540, 0.011_362],
    [0.016_391, 0.088_013, 0.895_595],
];

/// Lookup tables for `to_p010`.
struct Tables {
    /// Every half float as f32.
    half: Vec<f32>,
    /// PQ code (0..1) of nits/10000, sampled evenly in its fourth root.
    pq: Vec<f32>,
    /// sRGB code (0..255) to linear.
    srgb: [f32; 256],
}

const PQ_STEPS: usize = 4096;

fn tables() -> &'static Tables {
    static TABLES: std::sync::OnceLock<Tables> = std::sync::OnceLock::new();
    TABLES.get_or_init(|| Tables {
        half: (0..=u16::MAX).map(f16_to_f32).collect(),
        pq: (0..=PQ_STEPS)
            .map(|i| pq_encode((i as f32 / PQ_STEPS as f32).powi(4)))
            .collect(),
        srgb: std::array::from_fn(|i| {
            let c = i as f32 / 255.0;
            if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
        }),
    })
}

/// SMPTE ST 2084 (PQ) of a luminance as a fraction of 10000 nits.
fn pq_encode(y: f32) -> f32 {
    const M1: f32 = 0.159_301_76;
    const M2: f32 = 78.843_75;
    const C1: f32 = 0.835_937_5;
    const C2: f32 = 18.851_563;
    const C3: f32 = 18.6875;
    let p = y.clamp(0.0, 1.0).powf(M1);
    ((C1 + C2 * p) / (1.0 + C3 * p)).powf(M2)
}

fn pq_lookup(t: &Tables, y: f32) -> f32 {
    let x = y.clamp(0.0, 1.0).sqrt().sqrt() * PQ_STEPS as f32;
    let i = (x as usize).min(PQ_STEPS - 1);
    let f = x - i as f32;
    t.pq[i] + (t.pq[i + 1] - t.pq[i]) * f
}

/// RGBA half floats (scRGB) to HDR10 P010: 10-bit BT.2020 PQ, limited
/// range; a Y plane, then interleaved U/V at half resolution, each value in
/// the top 10 bits of a little-endian u16. `w` and `h` are even. The
/// pointer, if given, is drawn in at SDR white.
pub fn to_p010(
    src: &[u16],
    w: usize,
    h: usize,
    sdr_white_nits: f32,
    cursor: Option<((i32, i32), &cursor::Image)>,
    out: &mut Vec<u8>,
) {
    let t = tables();
    out.resize(w * h * 3, 0); // 1.5 samples per pixel, 2 bytes each
    let (y_plane, uv_plane) = out.split_at_mut(w * h * 2);
    let white = sdr_white_nits / 80.0;
    // PQ-coded BT.2020 R'G'B' of one pixel.
    let pixel = |x: usize, y: usize| -> [f32; 3] {
        let i = (y * w + x) * 4;
        let mut rgb = [t.half[src[i] as usize], t.half[src[i + 1] as usize], t.half[src[i + 2] as usize]];
        if let Some(((cx, cy), img)) = cursor {
            let (px, py) = (x as i32 - cx, y as i32 - cy);
            if px >= 0 && py >= 0 && (px as u32) < img.width && (py as u32) < img.height {
                let s = (py as usize * img.width as usize + px as usize) * 4;
                let a = img.pixels[s + 3] as f32 / 255.0;
                if a > 0.0 {
                    for (c, v) in rgb.iter_mut().enumerate() {
                        // Premultiplied: unpremultiply to linearize.
                        let straight = (img.pixels[s + c] as f32 / a).round().min(255.0) as usize;
                        *v = t.srgb[straight] * white * a + *v * (1.0 - a);
                    }
                }
            }
        }
        let m = &TO_BT2020;
        std::array::from_fn(|r| {
            let lin = m[r][0] * rgb[0] + m[r][1] * rgb[1] + m[r][2] * rgb[2];
            // scRGB 1.0 is 80 nits.
            pq_lookup(t, lin * 80.0 / 10_000.0)
        })
    };
    let luma = |p: [f32; 3]| 0.2627 * p[0] + 0.6780 * p[1] + 0.0593 * p[2];
    let code = |v: f32, offset: f32, scale: f32| {
        (((offset + scale * v).round().clamp(0.0, 1023.0) as u16) << 6).to_le_bytes()
    };
    // Rows in pairs (one chroma row each), spread over the cores.
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).min(8);
    let per = (h / 2).div_ceil(threads).max(1);
    std::thread::scope(|scope| {
        for (n, (ys, uvs)) in y_plane
            .chunks_mut(per * 2 * w * 2)
            .zip(uv_plane.chunks_mut(per * w * 2))
            .enumerate()
        {
            scope.spawn(move || {
                let mut sum = vec![[0f32; 3]; w / 2];
                for (k, uv_row) in uvs.chunks_exact_mut(w * 2).enumerate() {
                    let y0 = (n * per + k) * 2;
                    sum.iter_mut().for_each(|s| *s = [0.0; 3]);
                    for dy in 0..2 {
                        let row = &mut ys[(k * 2 + dy) * w * 2..(k * 2 + dy + 1) * w * 2];
                        for x in 0..w {
                            let p = pixel(x, y0 + dy);
                            row[x * 2..x * 2 + 2].copy_from_slice(&code(luma(p), 64.0, 876.0));
                            let s = &mut sum[x / 2];
                            for c in 0..3 {
                                s[c] += p[c] / 4.0;
                            }
                        }
                    }
                    for (x, p) in sum.iter().enumerate() {
                        let yl = luma(*p);
                        let cb = (p[2] - yl) / 1.8814;
                        let cr = (p[0] - yl) / 1.4746;
                        uv_row[x * 4..x * 4 + 2].copy_from_slice(&code(cb, 512.0, 896.0));
                        uv_row[x * 4 + 2..x * 4 + 4].copy_from_slice(&code(cr, 512.0, 896.0));
                    }
                }
            });
        }
    });
}

/// A Direct3D device on `adapter`.
pub(crate) unsafe fn device(adapter: &IDXGIAdapter1) -> windows::core::Result<Device> {
    unsafe {
        let (mut device, mut context) = (None, None);
        D3D11CreateDevice(
            adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )?;
        Ok((device.expect("created"), context.expect("created")))
    }
}

/// Copies an FP16 texture to memory, tone-mapped to SDR and turned upright.
unsafe fn read_texture(
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    texture: &ID3D11Texture2D,
    mapping: &ToneMap,
    turn: Turn,
) -> windows::core::Result<RgbaImage> {
    unsafe {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        texture.GetDesc(&mut desc);
        let staging_desc = D3D11_TEXTURE2D_DESC {
            Width: desc.Width,
            Height: desc.Height,
            MipLevels: 1,
            ArraySize: 1,
            Format: desc.Format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut staging = None;
        device.CreateTexture2D(&staging_desc, None, Some(&mut staging))?;
        let staging = staging.expect("created");
        context.CopyResource(&staging, texture);
        let mut mapped = Default::default();
        context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
        // Straight from the texture, with no copy of it in between. The last
        // row's padding may not be there.
        let pitch = mapped.RowPitch as usize / 2;
        let len = pitch * (desc.Height as usize - 1) + desc.Width as usize * 4;
        let pixels = std::slice::from_raw_parts(mapped.pData as *const u16, len);
        let picture = mapping.picture(pixels, pitch, desc.Width, desc.Height);
        context.Unmap(&staging, 0);
        Ok(match turn {
            Turn::None => picture,
            Turn::Quarter => image::imageops::rotate90(&picture),
            Turn::Half => image::imageops::rotate180(&picture),
            Turn::ThreeQuarters => image::imageops::rotate270(&picture),
        })
    }
}

/// Half-precision float to f32.
pub fn f16_to_f32(h: u16) -> f32 {
    let sign = if h & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exp = (h >> 10) & 0x1f;
    let frac = (h & 0x3ff) as f32;
    sign * match exp {
        0 => frac * 2f32.powi(-24),
        31 => {
            if frac == 0.0 {
                f32::INFINITY
            } else {
                f32::NAN
            }
        }
        e => (1.0 + frac / 1024.0) * 2f32.powi(e as i32 - 15),
    }
}

/// scRGB half floats to 8-bit sRGB, with SDR white as full brightness.
/// `powf` for every channel of every pixel takes over half a second on a 4K
/// display, while there are only 65,536 half floats: they're all worked out
/// first, which takes about a millisecond.
struct ToneMap {
    /// Each half float's sRGB code, or `BRIGHT` if it's brighter than white.
    codes: Vec<u16>,
    /// Each half float where white is 1. Out-of-gamut (negative) ones are 0.
    linear: Vec<f32>,
    encoder: Encoder,
}

const BRIGHT: u16 = 0x100;

impl ToneMap {
    fn new(sdr_white_nits: f32) -> Self {
        // scRGB value of SDR white.
        let white = sdr_white_nits.max(1.0) / 80.0;
        let encoder = Encoder::new();
        let linear: Vec<f32> = (0..=u16::MAX).map(|h| (f16_to_f32(h) / white).max(0.0)).collect();
        let codes = linear
            .iter()
            .map(|&c| if c > 1.0 { BRIGHT } else { encoder.encode(c) as u16 })
            .collect();
        Self { codes, linear, encoder }
    }

    /// The SDR picture of `w` by `h` RGBA pixels whose rows start `pitch`
    /// half floats apart.
    fn picture(&self, pixels: &[u16], pitch: usize, w: u32, h: u32) -> RgbaImage {
        let mut out = RgbaImage::new(w, h);
        for (dst, src) in out.chunks_exact_mut(w as usize * 4).zip(pixels.chunks(pitch)) {
            for (dst, src) in dst.as_chunks_mut::<4>().0.iter_mut().zip(src.as_chunks::<4>().0) {
                let [r, g, b] = [src[0], src[1], src[2]].map(|h| self.codes[h as usize]);
                *dst = if (r | g | b) & BRIGHT == 0 {
                    [r as u8, g as u8, b as u8, 255]
                } else {
                    self.highlight(src)
                };
            }
        }
        out
    }

    /// A pixel brighter than white: scaled down by its largest channel,
    /// keeping the hue.
    #[inline]
    fn highlight(&self, src: &[u16; 4]) -> [u8; 4] {
        let rgb = [src[0], src[1], src[2]].map(|h| self.linear[h as usize]);
        let scale = 1.0 / rgb[0].max(rgb[1]).max(rgb[2]);
        let [r, g, b] = rgb.map(|c| self.encoder.encode(c * scale));
        [r, g, b, 255]
    }
}

/// `srgb_encode` without the arithmetic.
struct Encoder {
    /// The least linear value with each code, and one that's never reached.
    starts: [f32; 257],
    /// The code at each `STEPS`th from 0 to 1.
    guess: [u8; STEPS + 1],
}

/// Enough that no two codes start within the same step: they're closest
/// together near black, 1 / (12.92 * 255) apart.
const STEPS: usize = 4096;

impl Encoder {
    fn new() -> Self {
        let mut starts = [f32::INFINITY; 257];
        for (code, start) in starts[..256].iter_mut().enumerate() {
            // Floats from 0 up are in the order of their bits.
            let (mut low, mut high) = (0, 1f32.to_bits());
            while low < high {
                let mid = (low + high) / 2;
                if srgb_encode(f32::from_bits(mid)) as usize >= code {
                    high = mid;
                } else {
                    low = mid + 1;
                }
            }
            *start = f32::from_bits(low);
        }
        Self {
            starts,
            guess: std::array::from_fn(|i| srgb_encode(i as f32 / STEPS as f32)),
        }
    }

    /// `linear` isn't negative. NaN (infinity scaled down) is 0, as it is in
    /// `srgb_encode`.
    #[inline]
    fn encode(&self, linear: f32) -> u8 {
        let code = self.guess[((linear * STEPS as f32) as usize).min(STEPS)];
        code + (linear >= self.starts[code as usize + 1]) as u8
    }
}

fn srgb_encode(linear: f32) -> u8 {
    let c = linear.clamp(0.0, 1.0);
    let v = if c <= 0.003_130_8 {
        12.92 * c
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    };
    (v * 255.0).round() as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_halves() {
        assert_eq!(f16_to_f32(0x3C00), 1.0);
        assert_eq!(f16_to_f32(0x0000), 0.0);
        assert_eq!(f16_to_f32(0xC000), -2.0);
        assert_eq!(f16_to_f32(0x3555), 0.333_251_95);
        assert_eq!(f16_to_f32(0x7BFF), 65504.0);
    }

    #[test]
    fn pq_matches_the_standard() {
        // ST 2084 reference points: 100 nits ~ 0.508, 1000 nits ~ 0.752.
        assert!((pq_encode(0.01) - 0.5081).abs() < 0.001);
        assert!((pq_encode(0.1) - 0.7518).abs() < 0.001);
        assert!((pq_encode(1.0) - 1.0).abs() < 1e-6);
        let t = tables();
        for y in [0.0001, 0.003, 0.02, 0.24, 0.9] {
            assert!((pq_lookup(t, y) - pq_encode(y)).abs() < 0.002, "{y}");
        }
    }

    #[test]
    fn p010_of_sdr_white_and_black() {
        // 2x2 of SDR white (240 nits: scRGB 3.0 = half 0x4200), then black.
        for (half, y_code) in [(0x4200u16, 64.0 + 876.0 * pq_encode(0.024)), (0, 64.0)] {
            let src: Vec<u16> = (0..4).flat_map(|_| [half, half, half, 0x3C00]).collect();
            let mut out = Vec::new();
            to_p010(&src, 2, 2, 240.0, None, &mut out);
            let word = |i: usize| u16::from_le_bytes([out[i * 2], out[i * 2 + 1]]) >> 6;
            assert!((word(0) as f32 - y_code).abs() <= 1.0, "{} vs {y_code}", word(0));
            // Grey: no colour.
            assert_eq!((word(4), word(5)), (512, 512));
        }
    }

    /// The half float nearest to `v`.
    fn half(v: f32) -> u16 {
        let off = |h: &u16| (f16_to_f32(*h) - v).abs();
        (0..0x7C00).min_by(|a, b| off(a).total_cmp(&off(b))).unwrap()
    }

    fn map(t: &ToneMap, rgb: [u16; 3]) -> [u8; 3] {
        let [r, g, b, a] = t.picture(&[rgb[0], rgb[1], rgb[2], 0], 4, 1, 1).into_raw()[..] else {
            panic!("one pixel");
        };
        assert_eq!(a, 255);
        [r, g, b]
    }

    /// What the tables stand in for, worked out for each pixel.
    fn exact(sdr_white_nits: f32, rgb: [u16; 3]) -> [u8; 3] {
        let white = sdr_white_nits.max(1.0) / 80.0;
        let rgb = rgb.map(|h| (f16_to_f32(h) / white).max(0.0));
        let m = rgb[0].max(rgb[1]).max(rgb[2]);
        let scale = if m > 1.0 { 1.0 / m } else { 1.0 };
        rgb.map(|c| srgb_encode(c * scale))
    }

    #[test]
    fn sdr_content_is_unchanged() {
        // SDR brightness at 240 nits: scRGB 3.0 is white.
        let t = ToneMap::new(240.0);
        assert_eq!(map(&t, [0; 3]), [0, 0, 0]);
        assert_eq!(map(&t, [half(3.0); 3]), [255, 255, 255]);
        // Mid grey (sRGB 128 = linear 0.2158).
        assert_eq!(map(&t, [half(0.2158 * 3.0); 3]), [128, 128, 128]);
    }

    #[test]
    fn highlights_keep_their_colour() {
        let t = ToneMap::new(200.0);
        let white = 200.0 / 80.0;
        assert_eq!(map(&t, [half(white * 5.0); 3]), [255, 255, 255]);
        // A bright orange stays orange instead of turning yellow-white.
        let orange = map(&t, [half(white * 3.0), half(white * 1.5), 0]);
        assert_eq!(orange[0], 255);
        assert!((180..195).contains(&orange[1]) && orange[2] == 0, "{orange:?}");
    }

    #[test]
    fn every_half_float_maps_exactly() {
        for nits in [0.0, 80.0, 200.0, 233.6, 480.0] {
            let t = ToneMap::new(nits);
            let white = half(nits.max(1.0) / 80.0);
            // Next to nothing, dark, about white, a highlight, the brightest,
            // infinity, NaN and a negative.
            for other in [0, 0x2E66, white - 1, white, white + 1, 0x4900, 0x7BFF, 0x7C00, 0x7E00, 0xBC00] {
                for h in 0..=u16::MAX {
                    let rgb = [[h, other, 0x3555], [other, 0x3555, h], [0x3555, h, other]][h as usize % 3];
                    assert_eq!(map(&t, rgb), exact(nits, rgb), "{rgb:x?} at {nits} nits");
                }
            }
        }
    }

    #[test]
    fn pictures_map_exactly() {
        let mut rng = fastrand::Rng::with_seed(1);
        for nits in [80.0, 200.0, 480.0] {
            let t = ToneMap::new(nits);
            for (w, h) in [(1, 1), (1, 7), (333, 101), (640, 3)] {
                // Rows are padded with something that would show.
                let pitch = w * 4 + 12;
                let mut pixels: Vec<u16> = (0..pitch * h).map(|_| rng.u16(..0x5000)).collect();
                pixels.truncate(pixels.len() - 12);
                let picture = t.picture(&pixels, pitch, w as u32, h as u32);
                for (x, y, p) in picture.enumerate_pixels() {
                    let i = y as usize * pitch + x as usize * 4;
                    let [r, g, b] = exact(nits, [pixels[i], pixels[i + 1], pixels[i + 2]]);
                    assert_eq!(p.0, [r, g, b, 255], "{x},{y} of {w}x{h} at {nits} nits");
                }
            }
        }
    }

    #[test]
    fn encoder_is_exact() {
        let e = Encoder::new();
        let check = |bits: u32| {
            let v = f32::from_bits(bits);
            assert_eq!(e.encode(v), srgb_encode(v), "{v}");
        };
        // Around where each code and each step starts, where it could go wrong.
        let steps = (0..=STEPS).map(|i| i as f32 / STEPS as f32);
        for v in e.starts[..256].iter().copied().chain(steps) {
            (v.to_bits().saturating_sub(200)..=v.to_bits() + 200).for_each(check);
        }
        (0..=1f32.to_bits()).step_by(9973).for_each(check);
        assert_eq!(e.encode(f32::NAN), srgb_encode(f32::NAN));
    }

    /// Times a 4K display's tone mapping, tables included:
    /// `cargo test --release tone_map_timing -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn tone_map_timing() {
        let (w, h) = (3840, 2160);
        for (what, brightest) in [("SDR", half(2.5)), ("with highlights", half(5.0))] {
            let mut rng = fastrand::Rng::with_seed(1);
            let pixels: Vec<u16> = (0..w * h * 4).map(|_| rng.u16(0x3000..=brightest)).collect();
            let start = std::time::Instant::now();
            for _ in 0..10 {
                std::hint::black_box(ToneMap::new(200.0).picture(&pixels, w * 4, w as u32, h as u32));
            }
            println!("4K {what}: {:?} each", start.elapsed() / 10);
        }
    }
}

#[cfg(test)]
mod live {
    use super::*;

    /// Captures each display in HDR mode to `%TEMP%/snapr-hdr-<n>.png`,
    /// next to the plain capture for comparison:
    /// `cargo test hdr_capture -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn hdr_capture() {
        // Like snapr itself (winit sets it); duplication needs it.
        unsafe {
            let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(
                windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
            );
        }
        let found = displays();
        println!("{} display(s) in HDR mode", found.len());
        for (n, d) in found.iter().enumerate() {
            println!("  {:?}: SDR white {} nits, peak {} nits", d.rect, d.sdr_white_nits, d.peak_nits);
            let mapped = d.capture().unwrap();
            let plain = xcap::Monitor::all()
                .unwrap()
                .into_iter()
                .find(|m| (m.x().unwrap(), m.y().unwrap()) == (d.rect.x, d.rect.y))
                .unwrap()
                .capture_image()
                .unwrap();
            let dir = std::env::temp_dir();
            mapped.save(dir.join(format!("snapr-hdr-{n}.png"))).unwrap();
            plain.save(dir.join(format!("snapr-hdr-{n}-plain.png"))).unwrap();
            let mean = |img: &RgbaImage| img.pixels().map(|p| p[0] as f64 + p[1] as f64 + p[2] as f64).sum::<f64>() / (img.len() as f64 * 0.75);
            println!("  mean level: mapped {:.1}, plain {:.1}", mean(&mapped), mean(&plain));
        }
    }
}
