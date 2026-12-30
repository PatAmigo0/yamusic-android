// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// cSpell: ignore upcasting
#![doc = include_str!("README.md")]
#![doc(html_logo_url = "https://slint.dev/logo/slint-logo-square-light.svg")]
#![cfg_attr(slint_nightly_test, feature(non_exhaustive_omitted_patterns_lint))]
#![cfg_attr(slint_nightly_test, warn(non_exhaustive_omitted_patterns))]

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::sync::Arc;

use i_slint_core::Brush;
use i_slint_core::api::{
    GraphicsAPI, PhysicalSize as PhysicalWindowSize, RenderingNotifier, RenderingState,
    SetRenderingNotifierError, Window,
};
use i_slint_core::graphics::RequestedGraphicsAPI;
use i_slint_core::graphics::euclid::{self, Vector2D};
use i_slint_core::graphics::rendering_metrics_collector::RenderingMetricsCollector;
use i_slint_core::graphics::{BorderRadius, SharedPixelBuffer};
use i_slint_core::item_rendering::{ItemCache, ItemRenderer};
use i_slint_core::item_tree::ItemTreeWeak;
use i_slint_core::lengths::{LogicalPoint, LogicalRect, LogicalSize, PhysicalPx, ScaleFactor};
use i_slint_core::partial_renderer::{DirtyRegion, PartialRenderingState};
use i_slint_core::platform::PlatformError;
use i_slint_core::renderer::DrawOutcome;
use i_slint_core::textlayout::sharedparley;
use i_slint_core::window::{WindowAdapter, WindowInner};

type PhysicalLength = euclid::Length<f32, PhysicalPx>;
type PhysicalRect = euclid::Rect<f32, PhysicalPx>;
type PhysicalSize = euclid::Size2D<f32, PhysicalPx>;
type PhysicalPoint = euclid::Point2D<f32, PhysicalPx>;
type PhysicalBorderRadius = BorderRadius<f32, PhysicalPx>;

mod cached_image;
mod font_cache;
mod itemrenderer;
mod text_blobs;
mod texture_cache;
mod tints;

#[cfg(skia_backend_software)]
pub mod software_surface;

#[cfg(any(not(target_vendor = "apple"), target_os = "macos"))]
pub mod opengl_surface;

#[cfg(skia_wgpu_vulkan)]
mod vulkan_handle;
#[cfg(feature = "wgpu-29")]
pub mod wgpu_29_surface;
#[cfg(feature = "wgpu-30")]
pub mod wgpu_30_surface;
#[cfg(any(feature = "wgpu-29", feature = "wgpu-30"))]
mod wgpu_renderer;
#[cfg(feature = "wgpu-29")]
pub use wgpu_renderer::SkiaWGPU29Renderer;
#[cfg(any(feature = "wgpu-29", feature = "wgpu-30"))]
#[allow(deprecated)]
pub use wgpu_renderer::SkiaWGPURenderer;
#[cfg(any(feature = "wgpu-29", feature = "wgpu-30"))]
pub use wgpu_renderer::SkiaWGPURendererGeneric;
#[cfg(feature = "wgpu-30")]
pub use wgpu_renderer::{SkiaWGPU30Renderer, SkiaWGPU30RendererExt};

use itemrenderer::to_skia_rect;
pub use i_slint_core::graphics::{DiscardableImage, Maker, Pixels, set_image_remaker};
pub use skia_safe;
pub use texture_cache::{clear_texture_cache, set_texture_budget};

/// Returns the color space for Slint colors, decoded image pixels and raster buffers.
///
/// The components of a `slint::Color` are gamma encoded sRGB, not linear.
/// The same holds for the pixels of decoded images and for the 8-bit buffers Skia renders into,
/// which have no hardware transfer function of their own.
fn srgb_color_space() -> skia_safe::ColorSpace {
    skia_safe::ColorSpace::new_srgb()
}

fn linear_srgb_color_space() -> skia_safe::ColorSpace {
    skia_safe::ColorSpace::new_srgb_linear()
}

/// How a texture's format encodes the values it stores.
// Only WGPU hands us sRGB formats, so `Srgb` is unreachable in a build without it.
#[allow(dead_code)]
#[derive(Clone, Copy)]
pub(crate) enum TextureEncoding {
    /// A UNORM format: the bytes are gamma encoded sRGB and the GPU converts nothing.
    Unorm,
    /// An sRGB format: the GPU decodes when sampling and encodes when storing.
    Srgb,
}

impl TextureEncoding {
    #[cfg(any(feature = "wgpu-29", feature = "wgpu-30"))]
    pub(crate) fn from_format_is_srgb(is_srgb: bool) -> Self {
        if is_srgb { Self::Srgb } else { Self::Unorm }
    }
}

/// Returns the color space to give Skia for a render target.
///
/// An sRGB attachment applies the transfer function when storing, so Skia has to hand it linear
/// values. A UNORM attachment stores what it is given, so Skia keeps working in gamma encoded
/// sRGB and no conversion happens at all.
pub(crate) fn attachment_color_space(encoding: TextureEncoding) -> skia_safe::ColorSpace {
    match encoding {
        TextureEncoding::Srgb => linear_srgb_color_space(),
        TextureEncoding::Unorm => srgb_color_space(),
    }
}

/// Returns the color space to give Skia for a texture it samples from.
///
/// Sampling an sRGB texture decodes the transfer function in hardware, so the values that reach
/// Skia are linear. A UNORM texture is handed over untouched and its bytes are gamma encoded
/// sRGB by convention.
// Outside of WGPU the only caller is the OpenGL texture import, which iOS doesn't compile.
#[allow(dead_code)]
pub(crate) fn sampled_texture_color_space(encoding: TextureEncoding) -> skia_safe::ColorSpace {
    match encoding {
        TextureEncoding::Srgb => linear_srgb_color_space(),
        TextureEncoding::Unorm => srgb_color_space(),
    }
}

/// Describes a raster buffer to Skia, tagged as sRGB.
pub(crate) fn image_info(
    size: impl Into<skia_safe::ISize>,
    color_type: skia_safe::ColorType,
    alpha_type: skia_safe::AlphaType,
) -> skia_safe::ImageInfo {
    skia_safe::ImageInfo::new(size, color_type, alpha_type, srgb_color_space())
}

/// Builds a paint filled with a Slint color.
///
/// A paint holds its color as sRGB, per the `setColor` docs in Skia's `SkPaint.h`, which is the
/// space a `slint::Color` is already in. Skia converts from there to the target when drawing.
pub(crate) fn solid_paint(color: &i_slint_core::Color) -> skia_safe::Paint {
    let mut paint = skia_safe::Paint::default();
    paint.set_color(itemrenderer::to_skia_color(color));
    paint
}

/// Gives a paint a color, times the opacity it has. A shader of one color draws the same, but
/// Skia runs its program on the processor for every drawing, only to learn that it is one color.
pub(crate) fn set_solid_color(paint: &mut skia_safe::Paint, color: &i_slint_core::Color) {
    let opacity = paint.alpha_f();
    paint.set_color(itemrenderer::to_skia_color(color));
    paint.set_alpha_f(paint.alpha_f() * opacity);
}

/// Builds a shader of a single Slint color, see [`solid_paint`] for the color space.
pub(crate) fn color_shader(color: &i_slint_core::Color) -> skia_safe::Shader {
    skia_safe::shaders::color(itemrenderer::to_skia_color(color))
}

/// Builds the stops of a gradient, tagged as sRGB.
pub(crate) fn gradient_colors<'a>(
    colors: &'a [skia_safe::Color4f],
    pos: &'a [f32],
) -> skia_safe::gradient::Colors<'a> {
    skia_safe::gradient::Colors::new(
        colors,
        Some(pos),
        skia_safe::TileMode::Clamp,
        srgb_color_space(),
    )
}

/// Draws with `render` into a render target that `gr_context` allocates and reads it back,
/// for [`Surface::render_snapshot`].
#[cfg(skia_backend_wgpu)]
pub(crate) fn render_snapshot_on_gpu(
    gr_context: &mut skia_safe::gpu::DirectContext,
    size: PhysicalWindowSize,
    render: &mut dyn FnMut(
        &skia_safe::Canvas,
        &mut skia_safe::gpu::DirectContext,
    ) -> Result<(), PlatformError>,
) -> Result<SharedPixelBuffer<i_slint_core::graphics::Rgba8Pixel>, PlatformError> {
    let target_info = image_info(
        (size.width as i32, size.height as i32),
        skia_safe::ColorType::RGBA8888,
        skia_safe::AlphaType::Premul,
    );
    let mut target = skia_safe::gpu::surfaces::render_target(
        gr_context,
        skia_safe::gpu::Budgeted::No,
        &target_info,
        None,
        skia_safe::gpu::SurfaceOrigin::TopLeft,
        None,
        false,
        None,
    )
    .ok_or_else(|| PlatformError::from("Failed to create a Skia GPU surface for the snapshot"))?;

    render(target.canvas(), gr_context)?;

    read_snapshot_pixels(&mut target, size)
}

fn read_snapshot_pixels(
    target: &mut skia_safe::Surface,
    size: PhysicalWindowSize,
) -> Result<SharedPixelBuffer<i_slint_core::graphics::Rgba8Pixel>, PlatformError> {
    let mut pixels =
        SharedPixelBuffer::<i_slint_core::graphics::Rgba8Pixel>::new(size.width, size.height);
    // `Rgba8Pixel` is straight alpha, so Skia unpremultiplies while reading back.
    if !target.read_pixels(
        &target.image_info().with_alpha_type(skia_safe::AlphaType::Unpremul),
        pixels.make_mut_bytes(),
        size.width as usize * 4,
        (0, 0),
    ) {
        return Err("Failed to read the snapshot back from the Skia surface".into());
    }
    Ok(pixels)
}

#[cfg(skia_backend_wgpu)]
fn default_wgpu_surface_factory(
    context: &SkiaSharedContext,
    window_handle: Arc<dyn raw_window_handle::HasWindowHandle + Sync + Send>,
    display_handle: Arc<dyn raw_window_handle::HasDisplayHandle + Sync + Send>,
    size: PhysicalWindowSize,
    requested_graphics_api: Option<RequestedGraphicsAPI>,
    transparent: bool,
) -> Result<Box<dyn Surface>, PlatformError> {
    core::cfg_select! {
        feature = "wgpu-30" => {
            surface_factory::<wgpu_30_surface::WGPUSurface>(
                context,
                window_handle,
                display_handle,
                size,
                requested_graphics_api,
                transparent,
            )
        }
        _ => {
            surface_factory::<wgpu_29_surface::WGPUSurface>(
                context,
                window_handle,
                display_handle,
                size,
                requested_graphics_api,
                transparent,
            )
        }
    }
}

#[cfg(all(target_vendor = "apple", skia_backend_wgpu))]
fn metal_wgpu_surface_factory(
    context: &SkiaSharedContext,
    window_handle: Arc<dyn raw_window_handle::HasWindowHandle + Sync + Send>,
    display_handle: Arc<dyn raw_window_handle::HasDisplayHandle + Sync + Send>,
    size: PhysicalWindowSize,
    requested_graphics_api: Option<RequestedGraphicsAPI>,
    transparent: bool,
) -> Result<Box<dyn Surface>, PlatformError> {
    default_wgpu_surface_factory(
        context,
        window_handle,
        display_handle,
        size,
        Some(requested_graphics_api.unwrap_or(RequestedGraphicsAPI::Metal)),
        transparent,
    )
}

#[cfg(skia_wgpu_vulkan)]
fn vulkan_wgpu_surface_factory(
    context: &SkiaSharedContext,
    window_handle: Arc<dyn raw_window_handle::HasWindowHandle + Sync + Send>,
    display_handle: Arc<dyn raw_window_handle::HasDisplayHandle + Sync + Send>,
    size: PhysicalWindowSize,
    requested_graphics_api: Option<RequestedGraphicsAPI>,
    transparent: bool,
) -> Result<Box<dyn Surface>, PlatformError> {
    default_wgpu_surface_factory(
        context,
        window_handle,
        display_handle,
        size,
        Some(requested_graphics_api.unwrap_or(RequestedGraphicsAPI::Vulkan)),
        transparent,
    )
}

#[cfg(all(target_family = "windows", skia_backend_wgpu))]
fn direct3d_wgpu_surface_factory(
    context: &SkiaSharedContext,
    window_handle: Arc<dyn raw_window_handle::HasWindowHandle + Sync + Send>,
    display_handle: Arc<dyn raw_window_handle::HasDisplayHandle + Sync + Send>,
    size: PhysicalWindowSize,
    requested_graphics_api: Option<RequestedGraphicsAPI>,
    transparent: bool,
) -> Result<Box<dyn Surface>, PlatformError> {
    default_wgpu_surface_factory(
        context,
        window_handle,
        display_handle,
        size,
        Some(requested_graphics_api.unwrap_or(RequestedGraphicsAPI::Direct3D)),
        transparent,
    )
}

#[cfg(skia_windowed)]
fn create_default_surface(
    context: &SkiaSharedContext,
    window_handle: Arc<dyn raw_window_handle::HasWindowHandle + Sync + Send>,
    display_handle: Arc<dyn raw_window_handle::HasDisplayHandle + Sync + Send>,
    size: PhysicalWindowSize,
    requested_graphics_api: Option<RequestedGraphicsAPI>,
    transparent: bool,
) -> Result<Box<dyn Surface>, PlatformError> {
    #[cfg(feature = "unstable-wgpu-29")]
    if matches!(requested_graphics_api, Some(RequestedGraphicsAPI::WGPU29(..))) {
        // user explicitly asked for wgpu29 even if 30 is enabled
        return surface_factory::<wgpu_29_surface::WGPUSurface>(
            context,
            window_handle,
            display_handle,
            size,
            requested_graphics_api,
            transparent,
        );
    }
    #[cfg(feature = "unstable-wgpu-30")]
    if matches!(requested_graphics_api, Some(RequestedGraphicsAPI::WGPU30(..))) {
        // this is also what would happen if we got the default wgpu surface since 30 is newest
        return surface_factory::<wgpu_30_surface::WGPUSurface>(
            context,
            window_handle,
            display_handle,
            size,
            requested_graphics_api,
            transparent,
        );
    }

    let candidates: [(&str, SurfaceFactoryFn); _] = [
        // vulkan feature enables but also prioritizes vulkan
        #[cfg(all(feature = "vulkan", skia_wgpu_vulkan))]
        ("wgpu", vulkan_wgpu_surface_factory),
        // opengl feature enables but also prioritizes opengl
        #[cfg(all(feature = "opengl", any(not(target_vendor = "apple"), target_os = "macos")))]
        ("opengl", surface_factory::<opengl_surface::OpenGLSurface>),
        #[cfg(skia_backend_wgpu)]
        ("wgpu", default_wgpu_surface_factory),
        #[cfg(all(not(feature = "opengl"), skia_backend_opengl))]
        ("opengl", surface_factory::<opengl_surface::OpenGLSurface>),
        #[cfg(skia_backend_softbuffer)]
        ("software", surface_factory::<software_surface::SoftwareSurface>),
    ];

    let mut errors = Vec::new();
    for (index, (name, factory)) in candidates.iter().enumerate() {
        match factory(
            context,
            window_handle.clone(),
            display_handle.clone(),
            size,
            requested_graphics_api.clone(),
            transparent,
        ) {
            Ok(surface) => return Ok(surface),
            Err(err) => {
                i_slint_core::debug_log!(
                    "Failed to initialize Skia {} surface: {} .{}",
                    name,
                    err,
                    if index != candidates.len().saturating_sub(1) {
                        " Falling back to the next surface candidate"
                    } else {
                        ""
                    }
                );
                errors.push(format!("{name}: {err}"));
            }
        }
    }

    Err(if errors.is_empty() {
        "No Skia surface implementation was enabled at compile time".into()
    } else {
        format!("Could not initialize any Skia surface. Tried {}", errors.join(", ")).into()
    })
}

enum DirtyRegionDebugMode {
    NoDebug,
    Visualize,
    Log,
}

impl Default for DirtyRegionDebugMode {
    fn default() -> Self {
        match std::env::var("SLINT_SKIA_PARTIAL_RENDERING").as_deref() {
            Ok("visualize") => DirtyRegionDebugMode::Visualize,
            Ok("log") => DirtyRegionDebugMode::Log,
            _ => DirtyRegionDebugMode::NoDebug,
        }
    }
}

/// What the rendering notifier has below the scene in the frame about to be painted.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Underlay {
    /// Nothing.
    None,
    /// The same picture as in the last frame.
    Still,
    /// The picture changed between these lines, in logical pixels from the top of the window.
    Changed { top: f32, bottom: f32 },
    /// All of it changed.
    Whole,
}

/// Up to [`DirtyRegion::MAX_COUNT`] pixel rectangles on the stack, avoiding per-frame `Vec`s.
#[derive(Clone, Copy, Default)]
pub struct WindowRects {
    rects: [[i32; 4]; i_slint_core::partial_renderer::DirtyRegion::MAX_COUNT],
    len: u8,
}

impl WindowRects {
    pub(crate) fn single(rect: [i32; 4]) -> Self {
        let mut out = Self::default();
        out.rects[0] = rect;
        out.len = 1;
        out
    }

    pub fn as_slice(&self) -> &[[i32; 4]] {
        &self.rects[..self.len as usize]
    }
}

impl core::ops::Deref for WindowRects {
    type Target = [[i32; 4]];
    fn deref(&self) -> &Self::Target {
        self.as_slice()
    }
}

std::thread_local! {
    static UNDERLAY: RefCell<Option<Box<dyn Fn() -> Underlay>>> = const { RefCell::new(None) };
    static UNDERLAY_REGION: Cell<WindowRects> = const { Cell::new(WindowRects { rects: [[0; 4]; 3], len: 0 }) };
    static WHOLE_FRAMES: Cell<bool> = const { Cell::new(false) };
}

/// Tells what the rendering notifier draws below the scene in the frame about to be rendered.
/// Without an answer it might draw at any time, and every frame repaints the whole window.
///
/// Below a transparent window the notifier paints [`underlay_region`] opaque: nobody clears it.
pub fn set_underlay_query(query: impl Fn() -> Underlay + 'static) {
    UNDERLAY.set(Some(Box::new(query)));
}

/// For `RenderingState::BeforeRendering`: the parts of the window that this frame repaints,
/// in pixels as `glScissor` takes them, with y from the bottom.
pub fn underlay_region() -> WindowRects {
    UNDERLAY_REGION.get()
}

/// Repaints the whole window in every frame, for drivers that lose the last one.
pub fn set_whole_frames(whole: bool) {
    WHOLE_FRAMES.set(whole);
}

/// Tiles of mobile GPUs begin at multiples of this. Some drivers spoil the edges of a damage
/// region that ends inside of one.
const TILE: i32 = 32;

/// One rectangle of whole tiles around the region. What is drawn has to stay inside the region
/// told to the driver, or the whole buffer is lost: with one rectangle that is a plain scissor.
fn whole_tiles(
    region: &DirtyRegion,
    scale_factor: ScaleFactor,
    size: PhysicalWindowSize,
) -> DirtyRegion {
    let bounds = region.bounding_rect();
    if bounds.is_empty() {
        return region.clone();
    }
    let (width, height) = (size.width as i32, size.height as i32);
    let pixels = (bounds.to_box2d().cast::<f32>() * scale_factor).round_out().cast::<i32>();
    let down = |v: i32| v.div_euclid(TILE) * TILE;
    let up = |v: i32| down(v + TILE - 1);
    // The tiles are counted from the bottom, as everything in OpenGL.
    let (top, bottom) = (height - up(height - pixels.min.y), height - down(height - pixels.max.y));
    let tiles = euclid::Box2D::<f32, PhysicalPx>::new(
        euclid::point2(down(pixels.min.x).max(0) as f32, top.max(0) as f32),
        euclid::point2(up(pixels.max.x).min(width) as f32, bottom.min(height) as f32),
    );
    LogicalRect::from((tiles / scale_factor).to_rect().cast()).into()
}

/// The pixels of a rectangle that [`whole_tiles`] made: its edges are whole but for the rounding
/// of floats, which must not add a row.
fn exact_pixels(
    rect: euclid::Box2D<i_slint_core::Coord, i_slint_core::lengths::LogicalPx>,
    scale_factor: ScaleFactor,
) -> euclid::Box2D<f32, PhysicalPx> {
    const ROUNDING: f32 = 0.02;
    (rect.cast::<f32>() * scale_factor).inflate(-ROUNDING, -ROUNDING).round_out()
}

/// The rectangles of a region in the pixels of the window, y from the bottom as in OpenGL.
pub(crate) fn window_rects(
    region: &DirtyRegion,
    scale_factor: ScaleFactor,
    size: PhysicalWindowSize,
) -> WindowRects {
    let (width, height) = (size.width as i32, size.height as i32);
    let mut out = WindowRects::default();
    for rect in region.iter() {
        if (out.len as usize) >= out.rects.len() {
            break;
        }
        let rect = exact_pixels(rect, scale_factor).cast::<i32>();
        let (left, right) = (rect.min.x.max(0), rect.max.x.min(width));
        let (top, bottom) = (rect.min.y.max(0), rect.max.y.min(height));
        out.rects[out.len as usize] =
            [left, height - bottom, (right - left).max(0), (bottom - top).max(0)];
        out.len += 1;
    }
    out
}

/// While the whole window keeps moving, as in a scroll, looking for what changed is wasted work.
#[derive(Clone, Copy, Default)]
struct Busy {
    /// So many frames are painted whole before the next look.
    whole_frames: u8,
    last_frame: Option<std::time::Instant>,
}

impl Busy {
    const FRAMES: u8 = 30;
    /// A longer break ends the movement.
    const BREAK: core::time::Duration = core::time::Duration::from_millis(50);

    fn skips_search(&mut self, now: std::time::Instant) -> bool {
        let paused = self.last_frame.replace(now).is_none_or(|last| now - last > Self::BREAK);
        if paused {
            self.whole_frames = 0;
        }
        let skips = self.whole_frames > 0;
        self.whole_frames = self.whole_frames.saturating_sub(1);
        skips
    }

    /// `share`: the part of the window that this frame had to repaint.
    fn changed(&mut self, share: f32) {
        if share > 0.6 {
            self.whole_frames = Self::FRAMES;
        }
    }
}

#[derive(Default)]
struct SkiaSharedContextInner {
    // Weak: the surfaces own these, see `SharedWgpuState`.
    #[cfg(feature = "wgpu-29")]
    wgpu_29_state: RefCell<Weak<wgpu_29_surface::SharedWgpuState>>,
    #[cfg(feature = "wgpu-30")]
    wgpu_30_state: RefCell<Weak<wgpu_30_surface::SharedWgpuState>>,
}

/// This data structure contains data that's intended to be shared across several instances of SkiaRenderer.
/// For example, for Vulkan rendering, this shares the Vulkan instance.
///
/// Create an instance once and pass clones of it to the difference constructor functions, to ensure most
/// efficient resource usage.
#[derive(Clone, Default)]
pub struct SkiaSharedContext(#[allow(dead_code)] Rc<SkiaSharedContextInner>);

/// Use the SkiaRenderer when implementing a custom Slint platform where you deliver events to
/// Slint and want the scene to be rendered using Skia as underlying graphics library.
pub struct SkiaRenderer {
    maybe_window_adapter: RefCell<Option<Weak<dyn WindowAdapter>>>,
    rendering_notifier: RefCell<Option<Box<dyn RenderingNotifier>>>,
    has_rendering_notifier: Cell<bool>,
    image_cache: ItemCache<Option<skia_safe::Image>>,
    layer_cache: ItemCache<Option<(PhysicalPoint, skia_safe::Image)>>,
    path_cache: ItemCache<Option<(Vector2D<f32, PhysicalPx>, skia_safe::Path)>>,
    box_shadow_cache: itemrenderer::SkiaBoxShadowCache,
    text_layout_cache: sharedparley::TextLayoutCache,
    rendering_metrics_collector: RefCell<Option<Rc<RenderingMetricsCollector>>>,
    rendering_first_time: Cell<bool>,
    surface: RefCell<Option<Box<dyn Surface>>>,
    surface_factory: SurfaceFactoryFn,
    pre_present_callback: RefCell<Option<Box<dyn FnMut()>>>,
    partial_rendering_state: PartialRenderingState,
    partial_rendering_forced: bool,
    surface_uses_partial_rendering: Cell<bool>,
    /// The last frame was painted whole, and nobody tracked what changed.
    was_whole: Cell<bool>,
    had_underlay: Cell<bool>,
    busy: Cell<Busy>,
    texture_cache: texture_cache::TextureCache,
    text_blobs: text_blobs::TextBlobs,
    tints: tints::Tints,
    state_stack_buf: RefCell<Vec<itemrenderer::SavedState>>,
    cut_corners_buf: RefCell<Vec<itemrenderer::CutCorners>>,
    glyphs_buf: RefCell<(Vec<skia_safe::GlyphId>, Vec<skia_safe::Point>)>,
    dirty_region_debug_mode: DirtyRegionDebugMode,
    /// The dirty regions of the last frames, most recent first.
    /// A buffer of age n misses the first n - 1, so ages above 5 get a full repaint.
    dirty_region_history: RefCell<[DirtyRegion; 5]>,
    shared_context: SkiaSharedContext,
}

/// Function pointer for creating the surface to render on, when needed.
type SurfaceFactoryFn = fn(
    &SkiaSharedContext,
    window_handle: Arc<dyn raw_window_handle::HasWindowHandle + Send + Sync>,
    display_handle: Arc<dyn raw_window_handle::HasDisplayHandle + Send + Sync>,
    size: PhysicalWindowSize,
    requested_graphics_api: Option<RequestedGraphicsAPI>,
    transparent: bool,
) -> Result<Box<dyn Surface>, PlatformError>;

/// Creates a boxed surface of the concrete type `S`, in the shape of [`SurfaceFactoryFn`].
fn surface_factory<S: Surface + 'static>(
    context: &SkiaSharedContext,
    window_handle: Arc<dyn raw_window_handle::HasWindowHandle + Send + Sync>,
    display_handle: Arc<dyn raw_window_handle::HasDisplayHandle + Send + Sync>,
    size: PhysicalWindowSize,
    requested_graphics_api: Option<RequestedGraphicsAPI>,
    transparent: bool,
) -> Result<Box<dyn Surface>, PlatformError> {
    S::new(context, window_handle, display_handle, size, requested_graphics_api, transparent)
        .map(|r| Box::new(r) as Box<dyn Surface>)
}

impl SkiaRenderer {
    fn new_with_surface_factory(
        context: &SkiaSharedContext,
        surface_factory: SurfaceFactoryFn,
    ) -> Self {
        Self {
            maybe_window_adapter: Default::default(),
            rendering_notifier: Default::default(),
            has_rendering_notifier: Default::default(),
            image_cache: Default::default(),
            layer_cache: Default::default(),
            path_cache: Default::default(),
            box_shadow_cache: Default::default(),
            text_layout_cache: Default::default(),
            rendering_metrics_collector: Default::default(),
            rendering_first_time: Default::default(),
            surface: Default::default(),
            surface_factory,
            pre_present_callback: Default::default(),
            partial_rendering_state: Default::default(),
            partial_rendering_forced: std::env::var("SLINT_SKIA_PARTIAL_RENDERING").is_ok(),
            surface_uses_partial_rendering: Cell::new(false),
            was_whole: Cell::new(false),
            had_underlay: Cell::new(false),
            busy: Default::default(),
            texture_cache: Default::default(),
            text_blobs: Default::default(),
            tints: Default::default(),
            state_stack_buf: Default::default(),
            cut_corners_buf: Default::default(),
            glyphs_buf: Default::default(),
            dirty_region_debug_mode: Default::default(),
            dirty_region_history: Default::default(),
            shared_context: context.clone(),
        }
    }

    #[cfg(skia_windowed)]
    pub fn default(context: &SkiaSharedContext) -> Self {
        Self::new_with_surface_factory(
            context,
            create_default_surface,
        )
    }

    #[cfg(skia_backend_software)]
    /// Creates a new SkiaRenderer that will always use Skia's software renderer.
    pub fn default_software(context: &SkiaSharedContext) -> Self {
        Self::new_with_surface_factory(
            context,
            surface_factory::<software_surface::SoftwareSurface>,
        )
    }

    #[cfg(any(not(target_vendor = "apple"), target_os = "macos"))]
    /// Creates a new SkiaRenderer that will always use Skia's OpenGL renderer.
    pub fn default_opengl(context: &SkiaSharedContext) -> Self {
        Self::new_with_surface_factory(
            context,
            surface_factory::<opengl_surface::OpenGLSurface>,
        )
    }

    #[cfg(all(target_vendor = "apple", skia_backend_wgpu))]
    /// Creates a new SkiaRenderer that will always render using Metal, through WGPU.
    pub fn default_metal(context: &SkiaSharedContext) -> Self {
        Self::new_with_surface_factory(
            context,
            metal_wgpu_surface_factory,
        )
    }

    #[cfg(skia_wgpu_vulkan)]
    /// Creates a new SkiaRenderer that will always render using Vulkan, through WGPU.
    pub fn default_vulkan(context: &SkiaSharedContext) -> Self {
        Self::new_with_surface_factory(
            context,
            vulkan_wgpu_surface_factory,
        )
    }

    #[cfg(all(target_family = "windows", skia_backend_wgpu))]
    /// Creates a new SkiaRenderer that will always render using Direct3D 12, through WGPU.
    pub fn default_direct3d(context: &SkiaSharedContext) -> Self {
        Self::new_with_surface_factory(
            context,
            direct3d_wgpu_surface_factory,
        )
    }

    #[cfg(feature = "wgpu-30")]
    /// Creates a new SkiaRenderer that will always use Skia's WGPU 30.x renderer.
    pub fn default_wgpu_30(context: &SkiaSharedContext) -> Self {
        Self::new_with_surface_factory(
            context,
            surface_factory::<wgpu_30_surface::WGPUSurface>,
        )
    }

    #[cfg(feature = "wgpu-29")]
    /// Creates a new SkiaRenderer that will always use Skia's WGPU 29.x renderer.
    pub fn default_wgpu_29(context: &SkiaSharedContext) -> Self {
        Self::new_with_surface_factory(
            context,
            surface_factory::<wgpu_29_surface::WGPUSurface>,
        )
    }

    /// Creates a new renderer is associated with the provided window adapter.
    #[cfg(skia_windowed)]
    pub fn new(
        context: &SkiaSharedContext,
        window_handle: Arc<dyn raw_window_handle::HasWindowHandle + Send + Sync>,
        display_handle: Arc<dyn raw_window_handle::HasDisplayHandle + Send + Sync>,
        size: PhysicalWindowSize,
    ) -> Result<Self, PlatformError> {
        Ok(Self::new_with_surface(
            context,
            create_default_surface(context, window_handle, display_handle, size, None, false)?,
        ))
    }

    /// Creates a new renderer with the given surface trait implementation.
    pub fn new_with_surface(
        context: &SkiaSharedContext,
        surface: Box<dyn Surface + 'static>,
    ) -> Self {
        let renderer = Self::new_with_surface_factory(
            context,
            |_, _, _, _, _, _| {
                Err("Skia renderer constructed with surface does not support dynamic surface re-creation".into())
            },
        );
        renderer.set_surface(surface);
        renderer
    }

    /// Returns true if the current surface will be presented with transparency enabled
    /// See [`Surface::presentation_may_use_transparency`].
    pub fn presentation_may_use_transparency(&self) -> bool {
        // Called from the window procedure, which Windows can enter while the surface is borrowed.
        self.surface.try_borrow().ok().is_some_and(|surface| {
            surface.as_ref().is_some_and(|surface| surface.presentation_may_use_transparency())
        })
    }

    /// Releases every cache that holds a GPU-backed resource.
    fn clear_graphics_caches(&self) {
        self.image_cache.clear_all();
        self.layer_cache.clear_all();
        self.path_cache.clear_all();
        self.box_shadow_cache.clear();
        self.texture_cache.clear();
        self.text_blobs.clear();
        self.tints.clear();
        self.text_layout_cache.release_shaped();
    }

    /// Clears graphics caches with `surface`'s context active; if activation fails
    /// (lost EGL context), abandons Skia's GPU context first so drops never call `glDelete*`.
    fn clear_graphics_caches_for_surface(&self, surface: &dyn Surface, teardown: bool) {
        let mut cleared = false;
        let _ = surface.with_active_surface(&mut || {
            cleared = true;
            self.clear_graphics_caches();
            if teardown && !self.rendering_first_time.get() {
                self.with_rendering_notifier(|callback| {
                    surface.with_graphics_api(&mut |api| {
                        callback.notify(RenderingState::RenderingTeardown, &api)
                    })
                });
            }
        });
        if !cleared {
            surface.abandon_gpu_context();
            self.clear_graphics_caches();
        }
    }

    /// Reset the surface to a new surface. (destroy the previously set surface if any)
    pub fn set_surface(&self, surface: Box<dyn Surface + 'static>) {
        self.clear_surface();
        self.rendering_first_time.set(true);
        self.partial_rendering_state.clear_cache();
        self.partial_rendering_state.force_screen_refresh();
        self.surface_uses_partial_rendering.set(surface.use_partial_rendering());
        *self.surface.borrow_mut() = Some(surface);
    }

    /// Releases the graphics caches and destroys the surface.
    fn clear_surface(&self) {
        let Some(surface) = self.surface.borrow_mut().take() else {
            self.clear_graphics_caches();
            return;
        };

        self.clear_graphics_caches_for_surface(&*surface, true);

        drop(surface);
    }

    /// Suspends the renderer by freeing all graphics related resources as well as the underlying
    /// rendering surface. Call [`Self::set_window_handle()`] to re-associate the renderer with a new
    /// window surface for subsequent rendering.
    pub fn suspend(&self) -> Result<(), PlatformError> {
        // Destroy the old surface before allocating the new one, to work around
        // the vivante drivers using zwp_linux_explicit_synchronization_v1 and
        // trying to create a second synchronization object and that's not allowed.
        self.clear_surface();
        Ok(())
    }

    /// Reset the surface to the window given the window handle
    pub fn set_window_handle(
        &self,
        window_handle: Arc<dyn raw_window_handle::HasWindowHandle + Send + Sync>,
        display_handle: Arc<dyn raw_window_handle::HasDisplayHandle + Send + Sync>,
        size: PhysicalWindowSize,
        requested_graphics_api: Option<RequestedGraphicsAPI>,
        transparent: bool,
    ) -> Result<(), PlatformError> {
        // just in case
        self.suspend()?;
        let surface = (self.surface_factory)(
            &self.shared_context,
            window_handle,
            display_handle,
            size,
            requested_graphics_api,
            transparent,
        )?;
        self.set_surface(surface);
        Ok(())
    }

    /// Adjusts the surface for a window that became transparent or opaque after it was created,
    /// so that the scene's alpha is kept or discarded to match.
    pub fn set_transparent(&self, transparent: bool) -> Result<(), PlatformError> {
        match self.surface.borrow().as_ref() {
            Some(surface) => surface.set_transparent(transparent),
            None => Ok(()),
        }
    }

    /// Drops the GPU resources Skia caches, so that the next frame uploads glyphs and images again.
    pub fn free_gpu_resources(&self) {
        let clear = || {
            self.image_cache.clear_all();
            self.layer_cache.clear_all();
            self.box_shadow_cache.clear();
            self.texture_cache.clear();
            self.text_blobs.clear();
        };
        if let Some(surface) = self.surface.borrow().as_ref() {
            let mut cleared = false;
            let _ = surface.with_active_surface(&mut || {
                cleared = true;
                clear();
                surface.free_gpu_resources();
            });
            if !cleared {
                surface.abandon_gpu_context();
                clear();
            }
        } else {
            clear();
        }
    }

    /// Render the scene in the previously associated window.
    pub fn render(&self) -> Result<DrawOutcome, i_slint_core::platform::PlatformError> {
        let window_adapter = self.window_adapter()?;
        let size = window_adapter.window().size();
        self.internal_render_transformed(0., (0., 0.), size)
    }

    fn invoke_rendering_notifier_setup(
        &self,
        surface: &dyn Surface,
    ) -> Result<(), i_slint_core::platform::PlatformError> {
        if self.rendering_first_time.take() {
            *self.rendering_metrics_collector.borrow_mut() =
                RenderingMetricsCollector::new(&format!(
                    "Skia renderer (skia backend {}; surface: {} bpp)",
                    surface.name(),
                    surface.bits_per_pixel()?
                ));

            self.with_rendering_notifier(|callback| {
                surface.with_graphics_api(&mut |api| {
                    callback.notify(RenderingState::RenderingSetup, &api)
                })
            });
        }
        Ok(())
    }

    fn internal_render_transformed(
        &self,
        rotation_angle_degrees: f32,
        translation: (f32, f32),
        surface_size: PhysicalWindowSize,
    ) -> Result<DrawOutcome, i_slint_core::platform::PlatformError> {
        let surface = self.surface.borrow();
        let Some(surface) = surface.as_ref() else { return Ok(DrawOutcome::Success) };
        self.invoke_rendering_notifier_setup(surface.as_ref())?;

        let window_adapter = self.window_adapter()?;
        let window = window_adapter.window();

        surface.render(
            window,
            surface_size,
            &|skia_canvas, gr_context, back_buffer_age| {
                self.render_to_canvas(
                    skia_canvas,
                    rotation_angle_degrees,
                    translation,
                    gr_context,
                    back_buffer_age,
                    Some(surface.as_ref()),
                    window,
                    true,
                    false,
                )
            },
            &self.pre_present_callback,
        )
    }

    fn render_to_canvas(
        &self,
        skia_canvas: &skia_safe::Canvas,
        rotation_angle_degrees: f32,
        translation: (f32, f32),
        gr_context: Option<&mut skia_safe::gpu::DirectContext>,
        back_buffer_age: u8,
        surface: Option<&dyn Surface>,
        window: &i_slint_core::api::Window,
        invoke_rendering_notifier: bool,
        is_snapshot: bool,
    ) -> Result<Option<DirtyRegion>, PlatformError> {
        skia_canvas.rotate(rotation_angle_degrees, None);
        skia_canvas.translate(translation);

        let window_inner = WindowInner::from_pub(window);

        // Forced means every frame, for tests.
        let is_busy = !is_snapshot && self.skips_search() && !self.partial_rendering_forced;

        let dirty_region = window_inner
            .draw_contents_of(is_busy, |components, post_render| {
                self.render_components_to_canvas(
                    skia_canvas,
                    gr_context,
                    back_buffer_age,
                    surface,
                    window,
                    invoke_rendering_notifier,
                    is_snapshot,
                    is_busy,
                    components,
                    post_render,
                )
            })
            .unwrap_or(Ok(None));

        if invoke_rendering_notifier && let Some(surface) = surface {
            self.with_rendering_notifier(|callback| {
                surface.with_graphics_api(&mut |api| {
                    callback.notify(RenderingState::AfterRendering, &api)
                })
            });
        }

        dirty_region
    }

    fn skips_search(&self) -> bool {
        let mut busy = self.busy.get();
        let skips = busy.skips_search(std::time::Instant::now());
        self.busy.set(busy);
        skips
    }

    fn render_components_to_canvas(
        &self,
        skia_canvas: &skia_safe::Canvas,
        mut gr_context: Option<&mut skia_safe::gpu::DirectContext>,
        back_buffer_age: u8,
        surface: Option<&dyn Surface>,
        window: &i_slint_core::api::Window,
        invoke_rendering_notifier: bool,
        is_snapshot: bool,
        is_busy: bool,
        components: &[(ItemTreeWeak, LogicalPoint)],
        post_render: &dyn Fn(&mut dyn ItemRenderer),
    ) -> Result<Option<DirtyRegion>, PlatformError> {
        let window_inner = WindowInner::from_pub(window);
        let window_adapter = window_inner.window_adapter();
        let scale_factor_f32 = window_inner.scale_factor();
        let scale_factor = ScaleFactor::new(scale_factor_f32);
        let physical_size = window.size();
        let logical_window_size = i_slint_core::lengths::logical_size_from_api(
            physical_size.to_logical(scale_factor_f32),
        );

        let snapshot_image_cache;
        let snapshot_layer_cache;
        let snapshot_path_cache;
        let snapshot_box_shadow_cache;
        let (image_cache, layer_cache, path_cache, box_shadow_cache, texture_cache) =
            if is_snapshot {
                snapshot_image_cache = Default::default();
                snapshot_layer_cache = Default::default();
                snapshot_path_cache = Default::default();
                snapshot_box_shadow_cache = Default::default();
                (
                    &snapshot_image_cache,
                    &snapshot_layer_cache,
                    &snapshot_path_cache,
                    &snapshot_box_shadow_cache,
                    surface.is_some().then_some(&self.texture_cache),
                )
            } else {
                self.image_cache.clear_cache_if_scale_factor_changed(window);
                self.path_cache.clear_cache_if_scale_factor_changed(window);
                self.box_shadow_cache.clear_cache_if_scale_factor_changed(window);
                self.texture_cache.sync();
                (
                    &self.image_cache,
                    &self.layer_cache,
                    &self.path_cache,
                    &self.box_shadow_cache,
                    Some(&self.texture_cache),
                )
            };

        let mut skia_item_renderer = itemrenderer::SkiaItemRenderer::new_with_buffers(
            skia_canvas,
            window,
            scale_factor,
            surface,
            image_cache,
            layer_cache,
            path_cache,
            &self.text_layout_cache,
            box_shadow_cache,
            &self.state_stack_buf,
            &self.cut_corners_buf,
            &self.glyphs_buf,
        );
        skia_item_renderer.texture_cache = texture_cache;
        skia_item_renderer.text_blobs = Some(&self.text_blobs);
        skia_item_renderer.tints = Some(&self.tints);
        skia_item_renderer.is_snapshot = is_snapshot;

        // The snapshot of a window has no notifier to draw below it and renders whole without
        // touching the window's partial-rendering history.
        let underlay = if invoke_rendering_notifier && !is_snapshot {
            self.underlay()
        } else {
            Underlay::None
        };
        let has_underlay = underlay != Underlay::None;
        let mut paints_whole = is_snapshot || is_busy || underlay == Underlay::Whole;
        // A snapshot goes to another target and tells nothing about the window.
        if invoke_rendering_notifier && !is_snapshot {
            paints_whole |= self.had_underlay.replace(has_underlay) != has_underlay;
        }

        let mut dirty_region = None;

        {
            let mut item_renderer: &mut dyn ItemRenderer = &mut skia_item_renderer;
            let mut partial_renderer;
            let mut dirty_region_to_visualize = None;

            if let Some(partial_rendering_state) =
                self.partial_rendering_state().filter(|_| !paints_whole)
            {
                if let Underlay::Changed { top, bottom } = underlay {
                    let band = LogicalRect::new(
                        LogicalPoint::new(0., top),
                        LogicalSize::new(logical_window_size.width, bottom - top),
                    );
                    partial_rendering_state.mark_dirty_region(band.into());
                }
                let starts_over = self.was_whole.take();
                if starts_over {
                    partial_rendering_state.force_screen_refresh();
                }
                partial_renderer =
                    partial_rendering_state.create_partial_renderer(skia_item_renderer);

                let mut dirty_region_history = self.dirty_region_history.borrow_mut();

                let buffer_dirty_region = if back_buffer_age > 0
                    && back_buffer_age as usize - 1 < dirty_region_history.len()
                {
                    // The dirty region is the union of all the previous dirty regions
                    Some(
                        dirty_region_history[0..back_buffer_age as usize - 1]
                            .iter()
                            .fold(DirtyRegion::default(), |acc, region| acc.union(region)),
                    )
                } else {
                    Some(LogicalRect::from_size(logical_window_size).into())
                };

                let dirty_region_for_this_frame = partial_rendering_state.apply_dirty_region(
                    &mut partial_renderer,
                    components,
                    logical_window_size,
                    buffer_dirty_region,
                );

                if matches!(self.dirty_region_debug_mode, DirtyRegionDebugMode::Log) {
                    let area_to_repaint: f32 =
                        partial_renderer.dirty_region.iter().map(|b| b.area()).sum();
                    i_slint_core::debug_log!(
                        "repainting {:.2}%",
                        area_to_repaint * 100. / logical_window_size.area()
                    );
                }

                partial_renderer.dirty_region =
                    whole_tiles(&partial_renderer.dirty_region, scale_factor, physical_size);
                dirty_region = partial_renderer.dirty_region.clone().into();

                // A frame that starts over is whole by itself and tells nothing. The bounds of
                // the underlay are known without a search.
                if !starts_over && !matches!(underlay, Underlay::Changed { .. }) {
                    let changed: f32 = dirty_region_for_this_frame.iter().map(|b| b.area()).sum();
                    let mut busy = self.busy.get();
                    busy.changed(changed / logical_window_size.area());
                    self.busy.set(busy);
                }

                dirty_region_history.rotate_right(1);
                dirty_region_history[0] = dirty_region_for_this_frame;

                let visualize =
                    matches!(self.dirty_region_debug_mode, DirtyRegionDebugMode::Visualize);
                if !visualize && partial_renderer.dirty_region.iter().count() == 1 {
                    let dirty_rect = partial_renderer.dirty_region.iter().next().unwrap();
                    let physical_rect = exact_pixels(dirty_rect, scale_factor).to_rect();
                    skia_canvas.clip_rect(to_skia_rect(&physical_rect), None, false);
                } else {
                    let mut clip_path_builder = skia_safe::PathBuilder::new();
                    for dirty_rect in partial_renderer.dirty_region.iter() {
                        let physical_rect = exact_pixels(dirty_rect, scale_factor).to_rect();
                        clip_path_builder.add_rect(to_skia_rect(&physical_rect), None, None);
                    }
                    let clip_path = clip_path_builder.detach();
                    skia_canvas.clip_path(&clip_path, None, false);
                    if visualize {
                        dirty_region_to_visualize = Some(clip_path);
                    }
                }

                partial_renderer.actual_renderer.canvas_was_clipped();
                item_renderer = &mut partial_renderer;
            } else if !is_snapshot {
                self.was_whole.set(true);
                let mut dirty_region_history = self.dirty_region_history.borrow_mut();
                dirty_region_history.rotate_right(1);
                dirty_region_history[0] = LogicalRect::from_size(logical_window_size).into();
            }

            if let (Some(surface), Some(dirty_region)) = (surface, &dirty_region) {
                // The driver has to know before the first command of the frame reaches it.
                surface.set_damage_region(dirty_region, scale_factor, physical_size);
            }

            let mut is_cleared = true;
            if let Some(window_item_rc) = window_inner.window_item_rc() {
                let window_item =
                    window_item_rc.downcast::<i_slint_core::items::WindowItem>().unwrap();
                let background = window_item.as_pin_ref().background();
                if has_underlay && background.is_transparent() {
                    is_cleared = false;
                } else if let Brush::SolidColor(clear_color) = background {
                    skia_canvas.clear(itemrenderer::to_skia_color(&clear_color));
                } else {
                    // The gradient blends over what the target holds, which may be undefined.
                    if !background.is_opaque() {
                        skia_canvas.clear(skia_safe::Color::TRANSPARENT);
                    }
                    // Draws the window background as gradient
                    item_renderer.draw_rectangle(
                        window_item.as_pin_ref(),
                        &window_item_rc,
                        logical_window_size,
                        &window_item.as_pin_ref().cached_rendering_data,
                    );
                }
            }

            if has_underlay {
                // For the BeforeRendering rendering notifier callback it's important that this happens *after* clearing
                // the back buffer, in order to allow the callback to provide its own rendering of the background.
                // Skia's clear() will merely schedule a clear call, so flush right away to make it immediate.
                if is_cleared && let Some(ctx) = gr_context.as_mut() {
                    ctx.flush(None).map_err(|err| format!("Skia renderer: {err}"))?;
                }

                UNDERLAY_REGION.set(match &dirty_region {
                    Some(region) => window_rects(region, scale_factor, physical_size),
                    None => WindowRects::single([
                        0,
                        0,
                        physical_size.width as i32,
                        physical_size.height as i32,
                    ]),
                });
                if let Some(surface) = surface {
                    self.with_rendering_notifier(|callback| {
                        surface.with_graphics_api(&mut |api| {
                            callback.notify(RenderingState::BeforeRendering, &api)
                        })
                    });
                }
            }

            let mut render_items = || {
                for (component, origin) in components {
                    if let Some(component) = ItemTreeWeak::upgrade(component) {
                        i_slint_core::item_rendering::render_component_items(
                            &component,
                            item_renderer,
                            *origin,
                            &window_adapter,
                        );
                    }
                }
            };
            if dirty_region.is_some() {
                // The search for what changed has read all of it and tells about the next change.
                i_slint_core::properties::evaluate_quietly(render_items);
            } else {
                render_items();
            }

            post_render(item_renderer);
            if !is_snapshot {
                self.texture_cache.frame_is_drawn();
            }

            if let Some(path) = dirty_region_to_visualize {
                let mut paint = skia_safe::Paint::new(
                    skia_safe::Color4f { a: 0.5, r: 1.0, g: 0., b: 0. },
                    None,
                );
                paint.set_style(skia_safe::PaintStyle::Stroke);
                skia_canvas.draw_path(&path, &paint);
            }

            if !is_snapshot
                && let Some(collector) = &self.rendering_metrics_collector.borrow_mut().as_ref()
            {
                collector.measure_frame_rendered(item_renderer, Default::default());
                if collector.refresh_mode()
                    == i_slint_core::graphics::rendering_metrics_collector::RefreshMode::FullSpeed
                    && let Some(partial_rendering_state) = self.partial_rendering_state()
                {
                    partial_rendering_state.force_screen_refresh();
                }
            }
        }

        if let Some(ctx) = gr_context.as_mut() {
            ctx.flush(None).map_err(|err| format!("Skia renderer: {err}"))?;
        }
        if !is_snapshot {
            self.text_blobs.end_frame();
        }

        Ok(dirty_region)
    }

    fn window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        self.maybe_window_adapter.borrow().as_ref().and_then(|w| w.upgrade()).ok_or_else(|| {
            "Renderer must be associated with component before use".to_string().into()
        })
    }

    /// Sets the specified callback, that's invoked before presenting the rendered buffer to the windowing system.
    /// This can be useful to implement frame throttling, i.e. for requesting a frame callback from the wayland compositor.
    pub fn set_pre_present_callback(&self, callback: Option<Box<dyn FnMut()>>) {
        *self.pre_present_callback.borrow_mut() = callback;
    }

    /// Calls `f` with the rendering notifier, unless none is set or it's already running.
    fn with_rendering_notifier(&self, f: impl FnOnce(&mut dyn RenderingNotifier)) {
        let Some(mut notifier) = self.rendering_notifier.take() else { return };
        f(notifier.as_mut());
        *self.rendering_notifier.borrow_mut() = Some(notifier);
    }

    fn partial_rendering_state(&self) -> Option<&PartialRenderingState> {
        // We don't know where the application might render to, so disable partial rendering.
        let enabled = (self.partial_rendering_forced || self.surface_uses_partial_rendering.get())
            && (!self.has_rendering_notifier.get() || UNDERLAY.with_borrow(|query| query.is_some()))
            && !WHOLE_FRAMES.get();
        enabled.then_some(&self.partial_rendering_state)
    }

    fn underlay(&self) -> Underlay {
        if !self.has_rendering_notifier.get() {
            return Underlay::None;
        }
        UNDERLAY.with_borrow(|query| query.as_ref().map_or(Underlay::Whole, |query| query()))
    }
}

impl i_slint_core::renderer::RendererSealed for SkiaRenderer {
    fn text_layout_cache(&self) -> Option<&sharedparley::TextLayoutCache> {
        Some(&self.text_layout_cache)
    }

    fn set_rendering_notifier(
        &self,
        callback: Box<dyn RenderingNotifier>,
    ) -> std::result::Result<(), SetRenderingNotifierError> {
        if self.has_rendering_notifier.replace(true) {
            return Err(SetRenderingNotifierError::AlreadySet);
        }
        *self.rendering_notifier.borrow_mut() = Some(callback);
        Ok(())
    }

    fn free_graphics_resources(
        &self,
        component: i_slint_core::item_tree::ItemTreeRef,
        items: &mut dyn Iterator<Item = std::pin::Pin<i_slint_core::items::ItemRef<'_>>>,
    ) -> Result<(), i_slint_core::platform::PlatformError> {
        self.image_cache.component_destroyed(component);
        self.layer_cache.component_destroyed(component);
        self.path_cache.component_destroyed(component);
        self.text_layout_cache.component_destroyed(component);

        if let Some(partial_rendering_state) = self.partial_rendering_state() {
            partial_rendering_state.free_graphics_resources(component, items);
        }

        Ok(())
    }

    fn set_window_adapter(&self, window_adapter: &Rc<dyn WindowAdapter>) {
        *self.maybe_window_adapter.borrow_mut() = Some(Rc::downgrade(window_adapter));
        if let Some(surface) = self.surface.borrow().as_deref() {
            self.clear_graphics_caches_for_surface(surface, false);
        } else {
            self.clear_graphics_caches();
        }

        if let Some(partial_rendering_state) = self.partial_rendering_state() {
            partial_rendering_state.clear_cache();
        }
    }

    fn window_adapter(&self) -> Option<Rc<dyn WindowAdapter>> {
        self.maybe_window_adapter
            .borrow()
            .as_ref()
            .and_then(|window_adapter| window_adapter.upgrade())
    }

    fn resize(&self, size: i_slint_core::api::PhysicalSize) -> Result<(), PlatformError> {
        if size.width == 0 || size.height == 0 {
            return Ok(());
        }

        if let Some(surface) = self.surface.borrow().as_ref() {
            surface.resize_event(size)
        } else {
            Ok(())
        }
    }

    /// Returns an image buffer with the contents of the window, obtained by re-rendering the scene,
    /// on the GPU if the surface supports it, otherwise into a CPU-side surface.
    fn take_snapshot(
        &self,
    ) -> Result<SharedPixelBuffer<i_slint_core::graphics::Rgba8Pixel>, PlatformError> {
        let window_adapter = self.window_adapter()?;
        let window = window_adapter.window();
        let size = window_adapter.window().size();

        if let Some(surface) = self.surface.borrow().as_deref()
            && let Some(snapshot) = surface.render_snapshot(size, &mut |canvas, gr_context| {
                self.render_to_canvas(
                    canvas,
                    0.,
                    (0., 0.),
                    Some(gr_context),
                    0,
                    Some(surface),
                    window,
                    false,
                    true,
                )
                .map(|_| ())
            })
        {
            return snapshot;
        }

        let mut target = skia_safe::surfaces::raster(
            &image_info(
                (size.width as i32, size.height as i32),
                skia_safe::ColorType::RGBA8888,
                skia_safe::AlphaType::Premul,
            ),
            None,
            None,
        )
        .ok_or_else(|| "Error creating a Skia surface for the snapshot".to_string())?;

        self.render_to_canvas(target.canvas(), 0., (0.0, 0.0), None, 0, None, window, false, true)?;

        read_snapshot_pixels(&mut target, size)
    }

    fn mark_dirty_region(&self, region: DirtyRegion) {
        if let Some(partial_rendering_state) = self.partial_rendering_state() {
            partial_rendering_state.mark_dirty_region(region);
        }
    }

    fn supports_transformations(&self) -> bool {
        true
    }
}

impl Drop for SkiaRenderer {
    fn drop(&mut self) {
        self.clear_surface()
    }
}

/// This trait represents the interface between the Skia renderer and the underlying rendering surface, such as a window
/// with a metal layer, a wayland window with an OpenGL context, etc.
pub trait Surface {
    /// Creates a new surface with the given window, display, and size.
    /// `transparent` selects whether the window shows what's behind it where the scene has alpha.
    fn new(
        shared_context: &SkiaSharedContext,
        window_handle: Arc<dyn raw_window_handle::HasWindowHandle + Sync + Send>,
        display_handle: Arc<dyn raw_window_handle::HasDisplayHandle + Sync + Send>,
        size: PhysicalWindowSize,
        requested_graphics_api: Option<RequestedGraphicsAPI>,
        transparent: bool,
    ) -> Result<Self, PlatformError>
    where
        Self: Sized;
    /// Returns the name of the surface, for diagnostic purposes.
    fn name(&self) -> &'static str;

    /// If supported, this invokes the specified callback with access to the platform graphics API.
    fn with_graphics_api(&self, _callback: &mut dyn FnMut(GraphicsAPI<'_>)) {}
    /// Invokes the callback with the surface active. This has only a meaning for OpenGL rendering, where
    /// the implementation must make the GL context current.
    fn with_active_surface(
        &self,
        callback: &mut dyn FnMut(),
    ) -> Result<(), i_slint_core::platform::PlatformError> {
        callback();
        Ok(())
    }
    /// Prepares the surface for rendering and invokes the provided callback with access to a Skia canvas and
    /// rendering context. Returning `DrawOutcome::Occluded` or `Timeout` lets the caller
    /// re-arm its redraw flag without rendering.
    fn render(
        &self,
        window: &Window,
        size: PhysicalWindowSize,
        render_callback: &dyn Fn(
            &skia_safe::Canvas,
            Option<&mut skia_safe::gpu::DirectContext>,
            u8,
        ) -> Result<Option<DirtyRegion>, PlatformError>,
        pre_present_callback: &RefCell<Option<Box<dyn FnMut()>>>,
    ) -> Result<DrawOutcome, i_slint_core::platform::PlatformError>;
    /// Called when the surface should be resized.
    fn resize_event(
        &self,
        size: PhysicalWindowSize,
    ) -> Result<(), i_slint_core::platform::PlatformError>;
    fn bits_per_pixel(&self) -> Result<u8, PlatformError>;

    /// Returns true when `render` passes the back buffer's age to its callback.
    /// The renderer then repaints only the regions that changed since that buffer was shown.
    fn use_partial_rendering(&self) -> bool {
        false
    }

    /// Called before the first drawing command of a partially repainted frame is submitted.
    fn set_damage_region(
        &self,
        _region: &DirtyRegion,
        _scale_factor: ScaleFactor,
        _size: PhysicalWindowSize,
    ) {
    }

    fn import_opengl_texture(
        &self,
        _canvas: &skia_safe::Canvas,
        _texture: &i_slint_core::graphics::BorrowedOpenGLTexture,
    ) -> Option<skia_safe::Image> {
        None
    }

    #[cfg(any(feature = "unstable-wgpu-29", feature = "unstable-wgpu-30"))]
    fn import_wgpu_texture(
        &self,
        _canvas: &skia_safe::Canvas,
        _texture: &i_slint_core::graphics::WGPUTexture,
    ) -> Option<skia_safe::Image> {
        None
    }

    /// Renders a snapshot of the window on the GPU, with `render_callback` drawing the scene.
    /// Unlike a snapshot rendered on the CPU, it includes the textures the surface imports,
    /// such as imported WGPU textures.
    /// Returns `None` if the surface doesn't render on the GPU.
    fn render_snapshot(
        &self,
        _size: PhysicalWindowSize,
        _render_callback: &mut dyn FnMut(
            &skia_safe::Canvas,
            &mut skia_safe::gpu::DirectContext,
        ) -> Result<(), PlatformError>,
    ) -> Option<Result<SharedPixelBuffer<i_slint_core::graphics::Rgba8Pixel>, PlatformError>> {
        None
    }

    /// Implementations should return self to allow upcasting.
    fn as_any(&self) -> &dyn core::any::Any {
        &()
    }

    /// Returns whether the OS composites this surface with its alpha channel,
    /// so that transparent pixels show what's behind the window.
    fn presentation_may_use_transparency(&self) -> bool {
        false
    }

    fn set_transparent(&self, _: bool) -> Result<(), PlatformError> {
        Ok(())
    }

    /// Drops the GPU resources Skia caches, such as glyph atlases and uploaded images.
    fn free_gpu_resources(&self) {}
    /// Marks any underlying GPU context as abandoned when it cannot be made current before cleanup.
    fn abandon_gpu_context(&self) {}
}

pub trait SkiaRendererExt {
    fn render_transformed(
        &self,
        rotation_angle_degrees: f32,
        translation: (f32, f32),
        surface_size: PhysicalWindowSize,
    ) -> Result<DrawOutcome, i_slint_core::platform::PlatformError>;
}

impl SkiaRendererExt for SkiaRenderer {
    fn render_transformed(
        &self,
        rotation_angle_degrees: f32,
        translation: (f32, f32),
        surface_size: PhysicalWindowSize,
    ) -> Result<DrawOutcome, i_slint_core::platform::PlatformError> {
        self.internal_render_transformed(rotation_angle_degrees, translation, surface_size)
    }
}
