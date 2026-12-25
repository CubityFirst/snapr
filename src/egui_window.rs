//! What the windows drawn with egui's own painter do the same way: setting
//! it up, following the window's size and painting a frame. The capture
//! overlay and drawing on the screen render egui themselves.

use std::num::NonZeroU32;
use std::sync::Arc;

use egui::{FullOutput, ViewportId};
use egui_wgpu::winit::Painter;
use egui_winit::State;
use winit::dpi::PhysicalSize;
use winit::window::Window;

use crate::gpu::Gpu;

/// The painter that draws `ctx` on `window`, and the state that hands egui
/// the window's events.
pub fn set_up(window: &Arc<Window>, ctx: egui::Context, gpu: &Gpu) -> Result<(Painter, State), egui_wgpu::WgpuError> {
    let config = egui_wgpu::WgpuConfiguration {
        wgpu_setup: gpu.egui_setup(),
        ..Default::default()
    };
    let mut painter = pollster::block_on(Painter::new(ctx.clone(), config, false, Default::default()));
    pollster::block_on(painter.set_window(ViewportId::ROOT, Some(window.clone())))?;
    let state = State::new(
        ctx,
        ViewportId::ROOT,
        window,
        Some(window.scale_factor() as f32),
        window.theme(),
        painter.max_texture_side(),
    );
    Ok((painter, state))
}

/// Makes what's painted `size`, unless that's nothing (a minimized window).
/// Whether it did.
pub fn resize(painter: &mut Painter, size: PhysicalSize<u32>) -> bool {
    let (Some(w), Some(h)) = (NonZeroU32::new(size.width), NonZeroU32::new(size.height)) else {
        return false;
    };
    painter.on_window_resized(ViewportId::ROOT, w, h);
    true
}

/// Paints the frame in `output` over `clear`, and does what else it asks
/// for (say, another cursor).
pub fn paint(window: &Arc<Window>, painter: &mut Painter, state: &mut State, clear: [f32; 4], output: &mut FullOutput) {
    state.handle_platform_output(window, std::mem::take(&mut output.platform_output));
    let shapes = std::mem::take(&mut output.shapes);
    let primitives = state.egui_ctx().tessellate(shapes, output.pixels_per_point);
    painter.paint_and_update_textures(
        ViewportId::ROOT,
        output.pixels_per_point,
        clear,
        &primitives,
        &mut output.textures_delta,
        Vec::new(),
        window,
    );
    // Anything the painter couldn't apply (e.g. the window was minimized).
    output.textures_delta.clear();
}
