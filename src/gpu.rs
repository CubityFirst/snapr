//! Shared wgpu device, used by both the capture overlays and the settings
//! window (through egui-wgpu). On Windows it's let go of while snapr sits
//! in the tray (see `Held`).

use std::cell::RefCell;
use std::collections::HashMap;

use egui_wgpu::wgpu;

pub struct Gpu {
    pub instance: wgpu::Instance,
    pub adapter: wgpu::Adapter,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub bind_group_layout: wgpu::BindGroupLayout,
    /// Stand-in for the annotation layer until a region is selected.
    pub empty_layer: wgpu::TextureView,
    pipeline_layout: wgpu::PipelineLayout,
    shader: wgpu::ShaderModule,
    /// Overlay pipelines, one per surface format in use.
    pipelines: RefCell<HashMap<wgpu::TextureFormat, wgpu::RenderPipeline>>,
}

impl Gpu {
    pub fn new() -> Result<Self, String> {
        let (instance, adapter) = Self::adapter()?;
        Self::on(instance, adapter)
    }

    /// The graphics card to draw on. Nearly all the time `new` takes: wgpu
    /// opens a Direct3D device on every adapter to compare them, 130 ms or
    /// more each (400-700 ms with an NVIDIA card and AMD graphics built into
    /// the CPU, where the NVIDIA card is listed twice).
    fn adapter() -> Result<(wgpu::Instance, wgpu::Adapter), String> {
        // One backend at a time: with all of them enabled, wgpu loads every
        // vendor's Vulkan, DX12 and OpenGL drivers just to pick one (100+ MB).
        // DX12 first on Windows, presenting through DirectComposition: a
        // fullscreen Vulkan window looks like a game, so NVIDIA's overlay
        // announces itself on every capture and hooks in. Metal on macOS and
        // Vulkan on Linux otherwise. `WGPU_BACKEND`
        // and `WGPU_DX12_PRESENTATION_SYSTEM` override it.
        let preferred = if cfg!(windows) {
            [wgpu::Backends::DX12, wgpu::Backends::VULKAN]
        } else {
            [wgpu::Backends::PRIMARY, wgpu::Backends::GL]
        };
        preferred
            .into_iter()
            .find_map(|backends| {
                let defaults = wgpu::InstanceDescriptor::new_without_display_handle();
                let instance = wgpu::Instance::new(
                    wgpu::InstanceDescriptor {
                        backends,
                        backend_options: wgpu::BackendOptions {
                            dx12: wgpu::Dx12BackendOptions {
                                presentation_system: wgpu::Dx12SwapchainKind::DxgiFromVisual,
                                ..defaults.backend_options.dx12.clone()
                            },
                            ..defaults.backend_options.clone()
                        },
                        ..defaults
                    }
                    .with_env(),
                );
                let adapter = pollster::block_on(
                    instance.request_adapter(&wgpu::RequestAdapterOptions::default()),
                )
                .ok()?;
                Some((instance, adapter))
            })
            .ok_or_else(|| "no usable graphics adapter".into())
    }

    /// Opens a device on `adapter` (50-90 ms).
    fn on(instance: wgpu::Instance, adapter: wgpu::Adapter) -> Result<Self, String> {
        let limits = adapter.limits();
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("snapr"),
            // Allow textures as large as the hardware does, for very wide monitors.
            required_limits: wgpu::Limits {
                // DX12 sets aside a slot in GPU memory up front for every
                // texture and buffer that bind groups can hold at once, kept
                // as long as the device is: wgpu's 1,000,000 (in
                // `Limits::default()` too) cost 30 MB of GPU memory and 30 MB
                // committed on NVIDIA. snapr holds a few hundred at most (two
                // per egui texture, such as a gallery thumbnail, and a few
                // per overlay), so this leaves plenty of room. Running out
                // would panic, as nothing handles wgpu's errors, so it'd take
                // tens of thousands of textures leaking. Other backends
                // ignore it.
                max_non_sampler_bindings: limits.max_non_sampler_bindings.min(65_536),
                ..limits
            },
            // wgpu's default (`Performance`) sets aside large blocks of
            // memory up front to allocate from quickly, held for as long as
            // the device is, so all the time snapr sits in the tray: on
            // NVIDIA 265 MB of GPU memory and 308 MB committed, against 86
            // and 130 MB with smaller blocks. A capture or window allocates
            // only a few textures, which smaller blocks don't slow down.
            // These are `MemoryUsage`'s, but starting at 4 MB rather than 8:
            // the first block, which holds what wgpu and snapr keep (a few
            // small buffers and textures), stays for good, so this saves
            // 4 MB of GPU memory and 4 MB committed. A screenshot is larger
            // than a block and gets its own either way.
            memory_hints: wgpu::MemoryHints::Manual {
                suballocated_device_memory_block_size: 4 << 20..64 << 20,
            },
            ..Default::default()
        }))
        .map_err(|e| format!("failed to open graphics device: {e}"))?;

        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("overlay"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("overlay"),
            bind_group_layouts: &[Some(&bind_group_layout)],
            ..Default::default()
        });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("overlay"),
            source: wgpu::ShaderSource::Wgsl(include_str!("overlay.wgsl").into()),
        });

        let empty_layer = device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("empty layer"),
                size: wgpu::Extent3d {
                    width: 1,
                    height: 1,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
            .create_view(&Default::default());

        Ok(Self {
            empty_layer,
            instance,
            adapter,
            device,
            queue,
            bind_group_layout,
            pipeline_layout,
            shader,
            pipelines: RefCell::default(),
        })
    }

    /// Frees what dropped textures and buffers still hold once the GPU is
    /// done with them. wgpu keeps everything a submitted frame used until it
    /// checks that frame finished, at the next submit or here.
    pub fn free_unused(&self) {
        // wgpu panics on any error here other than a timeout, a lost device
        // included, where drawing only fails quietly. Nothing can draw then
        // anyway, so don't take the tray down with it.
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // Uploads (`write_texture`) wait for the next submit, keeping
            // what they wrote until then: a window that closed before it
            // drew (a capture cancelled at once, or with the screen locked
            // or asleep) kept its frozen screen, 33 MB at 4K, till then.
            self.queue.submit([]);
            self.device.poll(wgpu::PollType::Wait {
                submission_index: None,
                // Usually the last frame went long ago; at most a new
                // window's first frame (a pin's) is waited for. Just don't
                // hang if the GPU is stuck.
                timeout: Some(std::time::Duration::from_millis(100)),
            })
        }));
    }

    pub fn overlay_pipeline(&self, format: wgpu::TextureFormat) -> wgpu::RenderPipeline {
        self.pipelines
            .borrow_mut()
            .entry(format)
            .or_insert_with(|| {
                self.device
                    .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                        label: Some("overlay"),
                        layout: Some(&self.pipeline_layout),
                        vertex: wgpu::VertexState {
                            module: &self.shader,
                            entry_point: Some("vs"),
                            compilation_options: Default::default(),
                            buffers: &[],
                        },
                        fragment: Some(wgpu::FragmentState {
                            module: &self.shader,
                            entry_point: Some("fs"),
                            compilation_options: Default::default(),
                            targets: &[Some(format.into())],
                        }),
                        primitive: wgpu::PrimitiveState::default(),
                        depth_stencil: None,
                        multisample: wgpu::MultisampleState::default(),
                        multiview_mask: None,
                        cache: None,
                    })
            })
            .clone()
    }

    /// Lets egui render the settings window on this same device.
    pub fn egui_setup(&self) -> egui_wgpu::WgpuSetup {
        egui_wgpu::WgpuSetup::Existing(egui_wgpu::WgpuSetupExisting {
            instance: self.instance.clone(),
            adapter: self.adapter.clone(),
            device: self.device.clone(),
            queue: self.queue.clone(),
        })
    }
}

/// The shared device, which on Windows is let go of while snapr sits in the
/// tray and opened again when something needs it.
pub enum Held {
    Open(Gpu),
    /// Let go of (see `release`).
    #[cfg(windows)]
    Released(Option<Kept>),
    /// Opening it again failed, at this time. It's tried again from scratch,
    /// but not straight away: an error opens the main window, which would
    /// otherwise spend as long failing a second time.
    #[cfg(windows)]
    Lost(String, std::time::Instant),
    /// Being opened on another thread, while snapr starts or a capture grabs
    /// the screen.
    #[cfg(windows)]
    Opening(std::thread::JoinHandle<Result<Gpu, String>>),
    /// It couldn't be set up when snapr started.
    #[cfg(not(windows))]
    Failed(String),
}

/// How long after opening the device again failed to try again.
#[cfg(windows)]
const RETRY_AFTER: std::time::Duration = std::time::Duration::from_secs(10);

/// What's kept of the device while it's let go of.
#[cfg(windows)]
pub struct Kept {
    /// Finding the adapter again is most of what setting up takes (see
    /// `Gpu::adapter`), far too long to add to a capture. The Direct3D
    /// device wgpu opened on it to look at it stays open with it: on NVIDIA
    /// 12 + 13 MB of GPU memory and about 65 MB committed.
    instance: wgpu::Instance,
    adapter: wgpu::Adapter,
    /// The surface formats the overlays drew in, to have their pipelines
    /// ready again.
    formats: Vec<wgpu::TextureFormat>,
}

impl Held {
    /// Not opened until something needs it.
    #[cfg(windows)]
    pub fn unopened() -> Self {
        Self::Released(None)
    }

    #[cfg(not(windows))]
    pub fn new() -> Self {
        match Gpu::new() {
            Ok(gpu) => Self::Open(gpu),
            Err(e) => Self::Failed(e),
        }
    }

    /// The device, if it's open: windows that draw on it keep it so.
    pub fn get(&self) -> Option<&Gpu> {
        match self {
            Self::Open(gpu) => Some(gpu),
            _ => None,
        }
    }

    /// Why there's no device, if there never was one, or opening it again
    /// failed too recently to try again.
    pub fn error(&self) -> Option<&str> {
        match self {
            #[cfg(not(windows))]
            Self::Failed(e) => Some(e),
            #[cfg(windows)]
            Self::Lost(e, at) if at.elapsed() < RETRY_AFTER => Some(e),
            _ => None,
        }
    }

    /// The device, opened again first if it was let go of.
    pub fn open(&mut self) -> Result<&Gpu, String> {
        #[cfg(windows)]
        {
            if let Self::Lost(_, at) = self
                && at.elapsed() >= RETRY_AFTER
            {
                *self = Self::Released(None);
            }
            if matches!(self, Self::Released(_) | Self::Opening(_)) {
                let opened = match std::mem::replace(self, Self::Released(None)) {
                    Self::Opening(thread) => thread
                        .join()
                        .unwrap_or_else(|_| Err("failed to open graphics device".into())),
                    Self::Released(kept) => reopen(kept),
                    _ => unreachable!("checked above"),
                };
                *self = match opened {
                    Ok(gpu) => Self::Open(gpu),
                    Err(e) => Self::Lost(e, std::time::Instant::now()),
                };
            }
        }
        match self {
            Self::Open(gpu) => Ok(gpu),
            #[cfg(not(windows))]
            Self::Failed(e) => Err(e.clone()),
            #[cfg(windows)]
            Self::Lost(e, _) => Err(e.clone()),
            #[cfg(windows)]
            Self::Released(_) | Self::Opening(_) => unreachable!("opened above"),
        }
    }

    /// Starts opening the device again on another thread if it was let go
    /// of, for `open` to take up. A capture does this first thing, so it's
    /// done by the time the screen is grabbed (about 100 ms at 4K) and the
    /// capture comes up as quickly as ever.
    #[cfg(windows)]
    pub fn open_soon(&mut self) {
        self.open_soon_then(|| {});
    }

    /// `open_soon`, calling `done` from that thread once it's opened or
    /// failed, for `opened` to take up.
    #[cfg(windows)]
    pub fn open_soon_then(&mut self, done: impl FnOnce() + Send + 'static) {
        if let Self::Lost(_, at) = self
            && at.elapsed() >= RETRY_AFTER
        {
            *self = Self::Released(None);
        }
        if let Self::Released(kept) = self {
            let kept = kept.take();
            // Else `open` starts from scratch.
            if let Ok(thread) = std::thread::Builder::new()
                .name("open-gpu".into())
                .spawn(move || {
                    let gpu = reopen(kept);
                    done();
                    gpu
                })
            {
                *self = Self::Opening(thread);
            }
        }
    }

    /// Takes up what `open_soon_then` said is done, unless something already
    /// has. Why it failed, if it did.
    #[cfg(windows)]
    pub fn opened(&mut self) -> Option<&str> {
        if matches!(self, Self::Opening(_)) {
            let _ = self.open();
        }
        self.error()
    }

    /// Whether there's a device, or one's being opened.
    #[cfg(windows)]
    pub fn has_device(&self) -> bool {
        matches!(self, Self::Open(_) | Self::Opening(_))
    }

    /// Lets go of the device and what it holds, most of snapr's memory while
    /// it waits in the tray: on NVIDIA, GPU memory goes from 57 + 29 MB to
    /// 12 + 13, and committed from 140 MB to 80 (the driver hands it back
    /// over a few seconds). Only once no window draws on it.
    #[cfg(windows)]
    pub fn release(&mut self) {
        // Opened for a capture that then failed, and never taken up. One
        // still opening after all this time isn't waited for: its driver may
        // be stuck, and the tray would be with it.
        if matches!(self, Self::Opening(thread) if thread.is_finished()) {
            let _ = self.open();
        }
        if !matches!(self, Self::Open(_)) {
            return;
        }
        let Self::Open(gpu) = std::mem::replace(self, Self::Released(None)) else {
            unreachable!("checked above");
        };
        *self = Self::Released(Some(Kept {
            instance: gpu.instance.clone(),
            adapter: gpu.adapter.clone(),
            formats: gpu.pipelines.borrow().keys().copied().collect(),
        }));
        drop(gpu);
        compact_heap();
    }
}

/// Opens the device again on the kept adapter, with what a capture's
/// overlays need ready.
#[cfg(windows)]
fn reopen(kept: Option<Kept>) -> Result<Gpu, String> {
    let Some(Kept {
        instance,
        adapter,
        formats,
    }) = kept
    else {
        return Gpu::new();
    };
    // A device lost to a driver update or a reset takes the adapter's with
    // it: then start from scratch.
    let gpu = Gpu::on(instance, adapter).or_else(|_| Gpu::new())?;
    for format in formats {
        gpu.overlay_pipeline(format);
        // The driver compiles egui's shaders the first time a device is
        // asked for them (10-20 ms), then keeps them: here rather than
        // while the overlay waits to come up.
        drop(egui_wgpu::Renderer::new(&gpu.device, format, Default::default()));
    }
    Ok(gpu)
}

/// Hands back to Windows the memory the device's driver freed: the process
/// heap otherwise keeps it committed, in case it's wanted again. Only that
/// one, which is always there and locks itself: compacting a heap a driver
/// or library made for itself could race its own threads or its being
/// destroyed.
#[cfg(windows)]
fn compact_heap() {
    use windows_sys::Win32::System::Memory::{GetProcessHeap, HeapCompact};
    // SAFETY: the process heap lasts as long as the process, and is
    // serialized.
    unsafe { HeapCompact(GetProcessHeap(), 0) };
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::sync::mpsc;

    /// A device that's still being opened until the sender is used, then
    /// can't be.
    fn opening() -> (Held, mpsc::Sender<()>) {
        let (finish, wait) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            let _ = wait.recv();
            Err("no usable graphics adapter".into())
        });
        (Held::Opening(thread), finish)
    }

    #[test]
    fn a_failure_in_the_background_is_reported() {
        let (mut held, finish) = opening();
        assert_eq!(held.error(), None);
        finish.send(()).unwrap();
        assert_eq!(held.opened(), Some("no usable graphics adapter"));
        // A capture straight after says the same, without trying again.
        assert_eq!(held.error(), Some("no usable graphics adapter"));
        assert!(held.open().is_err_and(|e| e == "no usable graphics adapter"));
    }

    /// Two captures in quick succession, or one as snapr starts.
    #[test]
    fn a_device_being_opened_isnt_opened_twice() {
        let (mut held, finish) = opening();
        let Held::Opening(thread) = &held else { unreachable!() };
        let id = thread.thread().id();
        held.open_soon();
        assert!(matches!(&held, Held::Opening(t) if t.thread().id() == id));
        finish.send(()).unwrap();
        assert!(held.open().is_err());
    }

    #[test]
    fn letting_go_doesnt_wait_for_a_device_being_opened() {
        let (mut held, finish) = opening();
        held.release();
        assert!(held.has_device());
        finish.send(()).unwrap();
        assert!(held.opened().is_some());
        assert!(!held.has_device());
    }

    /// `--monitor` never opens one.
    #[test]
    fn nothing_to_take_up_is_no_failure() {
        let mut held = Held::unopened();
        assert_eq!(held.opened(), None);
        assert!(!held.has_device());
    }
}
