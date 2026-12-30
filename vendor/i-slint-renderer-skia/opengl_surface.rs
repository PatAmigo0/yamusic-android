// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// cSpell: ignore fboid multisampled renderbuffer Veri
use std::num::NonZeroU32;
use std::{cell::{Cell, RefCell}, sync::Arc};

use glutin::{
    config::GetGlConfig,
    context::{ContextApi, ContextAttributesBuilder},
    display::GetGlDisplay,
    prelude::*,
    surface::{SurfaceAttributesBuilder, WindowSurface},
};
use i_slint_core::api::{GraphicsAPI, PhysicalSize as PhysicalWindowSize, Window};
use i_slint_core::graphics::{BorrowedOpenGLTexture, RequestedGraphicsAPI, RequestedOpenGLVersion};
use i_slint_core::lengths::ScaleFactor;
use i_slint_core::partial_renderer::DirtyRegion;
use i_slint_core::platform::PlatformError;
use i_slint_core::renderer::DrawOutcome;

use crate::SkiaSharedContext;

/// Wraps a [`glutin::context::PossiblyCurrentContext`] and makes it not-current on drop,
/// so that no stale thread-local state remains after the context is destroyed.
struct GlutinContext(Option<glutin::context::PossiblyCurrentContext>);

impl GlutinContext {
    fn new(context: glutin::context::PossiblyCurrentContext) -> Self {
        Self(Some(context))
    }
}

impl std::ops::Deref for GlutinContext {
    type Target = glutin::context::PossiblyCurrentContext;
    fn deref(&self) -> &Self::Target {
        self.0.as_ref().unwrap()
    }
}

impl Drop for GlutinContext {
    fn drop(&mut self) {
        if let Some(context) = self.0.take()
            && let Err(e) = context.make_not_current()
        {
            i_slint_core::debug_log!(
                "Skia OpenGL Renderer: Failed to make context not current: {e}"
            );
        }
    }
}

/// This surface type renders into the given window with OpenGL, using glutin and glow libraries.
pub struct OpenGLSurface {
    fb_info: skia_safe::gpu::gl::FramebufferInfo,
    surface: RefCell<skia_safe::Surface>,
    gr_context: RefCell<skia_safe::gpu::DirectContext>,
    glutin_context: GlutinContext,
    glutin_surface: glutin::surface::Surface<glutin::surface::WindowSurface>,
    #[cfg(not(target_vendor = "apple"))]
    set_damage_region: Option<SetDamageRegion>,
    /// Cached `eglSwapBuffersWithDamageKHR`/`EXT` to skip glutin's per-frame extension lookups.
    #[cfg(not(target_vendor = "apple"))]
    swap_buffers_with_damage: Option<SetDamageRegion>,
    /// Only where the driver tells how old the back buffer is.
    #[cfg(not(target_vendor = "apple"))]
    query_age: Option<QuerySurface>,
    cleaned_up: Cell<Option<std::time::Instant>>,
}

/// Skia's cache of textures and layers. Its own limit of 256 MB is for a desktop.
const GPU_CACHE: usize = 64 << 20;
/// GPU resources go away after this long without use.
const UNUSED: core::time::Duration = core::time::Duration::from_secs(10);
/// The texture with glyphs. Skia's own limit is 8 MB, and it may start several.
const GLYPHS: usize = 2 << 20;
const CLEANUP_PERIOD: core::time::Duration = core::time::Duration::from_secs(2);

/// `eglSetDamageRegionKHR` of `EGL_KHR_partial_update`.
#[cfg(not(target_vendor = "apple"))]
type SetDamageRegion = unsafe extern "system" fn(
    display: *const core::ffi::c_void,
    surface: *const core::ffi::c_void,
    rects: *const i32,
    count: i32,
) -> u32;

/// `eglQuerySurface`.
#[cfg(not(target_vendor = "apple"))]
type QuerySurface = unsafe extern "system" fn(
    display: *const core::ffi::c_void,
    surface: *const core::ffi::c_void,
    attribute: i32,
    value: *mut i32,
) -> u32;

/// `EGL_BUFFER_AGE_EXT` and `EGL_BUFFER_AGE_KHR`: the same attribute of two extensions.
#[cfg(not(target_vendor = "apple"))]
const BUFFER_AGE: i32 = 0x313D;

/// GPUs known to show stale or flickering tiles when only a part of the buffer is drawn. Mali-T
/// and Adreno 3xx are on the list of Firefox for Android for the same reason.
pub fn spoils_partial_frames(renderer: &str) -> bool {
    let renderer = renderer.to_ascii_lowercase();
    ["mali-t", "mali-4", "adreno (tm) 3"].iter().any(|bad| renderer.contains(bad))
}

/// The region in pixels from the bottom left corner, packed flat on the stack for EGL calls.
/// Length is 0 when that covers the whole window: EGL takes no rectangles for all of it.
#[cfg(not(target_vendor = "apple"))]
fn damage_rects_flat(
    region: &DirtyRegion,
    scale_factor: ScaleFactor,
    size: PhysicalWindowSize,
) -> ([i32; 12], i32) {
    let (width, height) = (size.width as i32, size.height as i32);
    let rects = crate::window_rects(region, scale_factor, size);
    let mut flat = [0i32; 12];
    let mut count = 0i32;
    for &[x, y, w, h] in rects.as_slice() {
        if w >= width && h >= height {
            return (flat, 0);
        }
        let base = count as usize * 4;
        flat[base] = x;
        flat[base + 1] = y;
        flat[base + 2] = w;
        flat[base + 3] = h;
        count += 1;
    }
    (flat, count)
}

#[cfg(not(target_vendor = "apple"))]
fn egl_extension(surface: &glutin::surface::Surface<WindowSurface>, name: &str) -> bool {
    matches!(surface, glutin::surface::Surface::Egl(surface)
        if glutin::display::GetDisplayExtensions::extensions(&surface.display()).contains(name))
}

#[cfg(not(target_vendor = "apple"))]
impl OpenGLSurface {
    /// The display and the surface as EGL knows them.
    fn egl_handles(&self) -> Option<(*const core::ffi::c_void, *const core::ffi::c_void)> {
        use glutin::display::{AsRawDisplay, RawDisplay};
        use glutin::surface::{AsRawSurface, RawSurface};
        #[allow(irrefutable_let_patterns)]
        let (RawDisplay::Egl(display), RawSurface::Egl(surface)) =
            (self.glutin_context.display().raw_display(), self.glutin_surface.raw_surface())
        else {
            return None;
        };
        Some((display, surface))
    }

    /// How many frames ago the back buffer was shown, 0 when its content is unknown.
    ///
    /// glutin asks only drivers with `EGL_EXT_buffer_age`, and Mali has just `EGL_KHR_partial_update`.
    fn buffer_age(&self) -> u8 {
        let Some((query, (display, surface))) = self.query_age.zip(self.egl_handles()) else {
            return 0;
        };
        let mut age = 0;
        // SAFETY: both handles live as long as `self`, and `age` outlives the call.
        let known = unsafe { query(display, surface, BUFFER_AGE, &mut age) } != 0;
        if known { u8::try_from(age).unwrap_or_default() } else { 0 }
    }
}

impl super::Surface for OpenGLSurface {
    fn new(
        _shared_context: &SkiaSharedContext,
        window_handle: Arc<dyn raw_window_handle::HasWindowHandle + Send + Sync>,
        display_handle: Arc<dyn raw_window_handle::HasDisplayHandle + Send + Sync>,
        size: PhysicalWindowSize,
        requested_graphics_api: Option<RequestedGraphicsAPI>,
        _transparent: bool,
    ) -> Result<Self, PlatformError> {
        Self::new_with_config(
            window_handle,
            display_handle,
            size,
            requested_graphics_api.as_ref().map(TryInto::try_into).transpose()?,
            glutin::config::ConfigTemplateBuilder::new(),
            None,
        )
    }

    fn name(&self) -> &'static str {
        "opengl"
    }

    fn with_graphics_api(&self, callback: &mut dyn FnMut(GraphicsAPI<'_>)) {
        let api = GraphicsAPI::NativeOpenGL {
            get_proc_address: &|name| {
                self.glutin_context.display().get_proc_address(name) as *const _
            },
        };
        callback(api)
    }

    fn with_active_surface(&self, callback: &mut dyn FnMut()) -> Result<(), PlatformError> {
        self.ensure_context_current()?;
        callback();
        Ok(())
    }

    fn render(
        &self,
        window: &Window,
        size: PhysicalWindowSize,
        callback: &dyn Fn(
            &skia_safe::Canvas,
            Option<&mut skia_safe::gpu::DirectContext>,
            u8,
        ) -> Result<Option<DirtyRegion>, PlatformError>,
        pre_present_callback: &RefCell<Option<Box<dyn FnMut()>>>,
    ) -> Result<DrawOutcome, PlatformError> {
        self.ensure_context_current()?;

        let current_context = &self.glutin_context;

        let gr_context = &mut self.gr_context.borrow_mut();

        let mut surface = self.surface.borrow_mut();

        let width = size.width.try_into().ok();
        let height = size.height.try_into().ok();

        if let Some((width, height)) = width.zip(height)
            && (width != surface.width() || height != surface.height())
        {
            *surface = Self::create_internal_surface(
                self.fb_info,
                current_context,
                gr_context,
                width,
                height,
            )?;
        }

        let skia_canvas = surface.canvas();

        skia_canvas.save();
        #[cfg(not(target_vendor = "apple"))]
        let age = self.buffer_age();
        #[cfg(target_vendor = "apple")]
        let age = 0;
        let result = callback(skia_canvas, Some(gr_context), age);
        skia_canvas.restore();
        let dirty_region = result?;

        // Layers and masks of screens long gone. Covers and icons are held by our own caches.
        if self.cleaned_up.get().is_none_or(|at| at.elapsed() > CLEANUP_PERIOD) {
            self.cleaned_up.set(Some(std::time::Instant::now()));
            gr_context.perform_deferred_cleanup(UNUSED, None);
        }

        if let Some(pre_present_callback) = pre_present_callback.borrow_mut().as_mut() {
            pre_present_callback();
        }

        // The compositor redraws only what changed as well.
        #[cfg(not(target_vendor = "apple"))]
        if let (Some(dirty_region), Some((swap, (display, surface)))) = (
            &dirty_region,
            self.swap_buffers_with_damage.zip(self.egl_handles()),
        ) {
            let (rects, count) =
                damage_rects_flat(dirty_region, ScaleFactor::new(window.scale_factor()), size);
            // SAFETY: both handles live as long as `self`, and `rects` holds `count` quads of i32.
            if count > 0 && unsafe { swap(display, surface, rects.as_ptr(), count) } != 0 {
                return Ok(DrawOutcome::Success);
            }
        }

        self.glutin_surface.swap_buffers(current_context).map(|_| DrawOutcome::Success).map_err(
            |glutin_error| {
                format!("Skia OpenGL Renderer: Error swapping buffers: {glutin_error}").into()
            },
        )
    }

    fn resize_event(&self, size: PhysicalWindowSize) -> Result<(), PlatformError> {
        self.ensure_context_current()?;

        if let Some((width, height)) = size.width.try_into().ok().zip(size.height.try_into().ok()) {
            self.glutin_surface.resize(&self.glutin_context, width, height);
        }

        Ok(())
    }

    // glutin has no EGL on Apple platforms, and reports no buffer age on WGL.
    #[cfg(not(target_vendor = "apple"))]
    fn use_partial_rendering(&self) -> bool {
        self.query_age.is_some()
    }

    /// Without this a tiled GPU loads the whole buffer to repaint a corner of it.
    #[cfg(not(target_vendor = "apple"))]
    fn set_damage_region(
        &self,
        region: &DirtyRegion,
        scale_factor: ScaleFactor,
        size: PhysicalWindowSize,
    ) {
        let Some((set_damage_region, (display, surface))) =
            self.set_damage_region.zip(self.egl_handles())
        else {
            return;
        };
        let (rects, count) = damage_rects_flat(region, scale_factor, size);
        if count == 0 {
            return;
        }
        // SAFETY: both handles live as long as `self`, and `rects` holds `count` quads of i32,
        // as the extension that provides the function asks for.
        unsafe { set_damage_region(display, surface, rects.as_ptr(), count) };
    }

    fn bits_per_pixel(&self) -> Result<u8, PlatformError> {
        let config = self.glutin_context.config();
        let rgb_bits = match config.color_buffer_type() {
            Some(glutin::config::ColorBufferType::Rgb { r_size, g_size, b_size }) => {
                r_size + g_size + b_size
            }
            other => {
                return Err(format!(
                    "Skia OpenGL Renderer: unsupported color buffer {other:?} encountered"
                )
                .into());
            }
        };
        Ok(rgb_bits + config.alpha_size())
    }

    fn import_opengl_texture(
        &self,
        canvas: &skia_safe::Canvas,
        BorrowedOpenGLTexture { texture_id, size, origin, .. }: &BorrowedOpenGLTexture,
    ) -> Option<skia_safe::Image> {
        unsafe {
            let mut texture_info = skia_safe::gpu::gl::TextureInfo::from_target_and_id(
                glow::TEXTURE_2D,
                texture_id.get(),
            );
            texture_info.format = glow::RGBA8;
            let backend_texture = skia_safe::gpu::backend_textures::make_gl(
                (size.width as _, size.height as _),
                skia_safe::gpu::Mipmapped::No,
                texture_info,
                "Borrowed GL texture",
            );
            skia_safe::image::Image::from_texture(
                canvas.recording_context().as_mut().unwrap(),
                &backend_texture,
                match origin {
                    i_slint_core::graphics::BorrowedOpenGLTextureOrigin::TopLeft => {
                        skia_safe::gpu::SurfaceOrigin::TopLeft
                    }
                    i_slint_core::graphics::BorrowedOpenGLTextureOrigin::BottomLeft => {
                        skia_safe::gpu::SurfaceOrigin::BottomLeft
                    }
                    _ => unimplemented!(
                        "internal error: missing implementation for BorrowedOpenGLTextureOrigin"
                    ),
                },
                skia_safe::ColorType::RGBA8888,
                skia_safe::AlphaType::Unpremul,
                crate::sampled_texture_color_space(crate::TextureEncoding::Unorm),
            )
        }
    }

    fn free_gpu_resources(&self) {
        if self.ensure_context_current().is_ok() {
            self.gr_context.borrow_mut().free_gpu_resources();
        }
    }

    fn abandon_gpu_context(&self) {
        self.gr_context.borrow_mut().abandon();
    }
}

impl OpenGLSurface {
    /// Bytes in Skia's cache of GPU resources, for measurements.
    pub fn gpu_cache_bytes(&self) -> usize {
        self.gr_context.borrow().resource_cache_usage().resource_bytes
    }

    pub fn new_with_config(
        window_handle: Arc<dyn raw_window_handle::HasWindowHandle>,
        display_handle: Arc<dyn raw_window_handle::HasDisplayHandle>,
        size: PhysicalWindowSize,
        requested_opengl_version: Option<RequestedOpenGLVersion>,
        config_builder: glutin::config::ConfigTemplateBuilder,
        config_filter: Option<&dyn Fn(&glutin::config::Config) -> bool>,
    ) -> Result<Self, PlatformError> {
        let width: std::num::NonZeroU32 = size.width.try_into().map_err(|_| {
            format!("Attempting to create window surface with an invalid width: {}", size.width)
        })?;
        let height: std::num::NonZeroU32 = size.height.try_into().map_err(|_| {
            format!("Attempting to create window surface with an invalid height: {}", size.height)
        })?;

        let window_handle = window_handle
            .window_handle()
            .map_err(|e| format!("error obtaining window handle for skia opengl renderer: {e}"))?;
        let display_handle = display_handle
            .display_handle()
            .map_err(|e| format!("error obtaining display handle for skia opengl renderer: {e}"))?;

        let (current_glutin_context, glutin_surface) = Self::init_glutin(
            window_handle,
            display_handle,
            width,
            height,
            requested_opengl_version,
            config_builder,
            config_filter,
        )?;

        glutin_surface.resize(&current_glutin_context, width, height);

        let gl = unsafe {
            glow::Context::from_loader_function_cstr(|name| {
                current_glutin_context.display().get_proc_address(name) as *const _
            })
        };

        let fb_info = {
            use glow::HasContext;

            let fboid = unsafe { gl.get_parameter_i32(glow::FRAMEBUFFER_BINDING) };

            skia_safe::gpu::gl::FramebufferInfo {
                fboid: fboid.try_into().map_err(|_| {
                    "Skia Renderer: Internal error, framebuffer binding returned signed id"
                        .to_string()
                })?,
                format: skia_safe::gpu::gl::Format::RGBA8.into(),
                ..Default::default()
            }
        };

        let gl_interface = skia_safe::gpu::gl::Interface::new_load_with_cstr(|name| {
            current_glutin_context.display().get_proc_address(name) as *const _
        })
        .ok_or_else(|| {
            "Skia Renderer: Internal Error: Could not create OpenGL Interface".to_string()
        })?;

        let mut options = skia_safe::gpu::ContextOptions::new();
        options.glyph_cache_texture_maximum_bytes = GLYPHS;
        options.allow_multiple_glyph_cache_textures =
            skia_safe::gpu::ganesh::context_options::Enable::No;
        if resolves_multisampled_r8_on_cpu(&gl) {
            options.internal_multisample_count = 0;
        }
        let mut gr_context =
            skia_safe::gpu::direct_contexts::make_gl(gl_interface, Some(&options)).ok_or_else(|| {
                "Skia Renderer: Internal Error: Could not create Skia Direct Context from GL interface".to_string()
            })?;
        gr_context.set_resource_cache_limit(GPU_CACHE);

        let width: i32 = size.width.try_into().map_err(|e| {
                format!("Attempting to create window surface with width that doesn't fit into non-zero i32: {e}")
            })?;
        let height: i32 = size.height.try_into().map_err(|e| {
                format!(
                    "Attempting to create window surface with height that doesn't fit into non-zero i32: {e}"
                )
            })?;

        let surface = Self::create_internal_surface(
            fb_info,
            &current_glutin_context,
            &mut gr_context,
            width,
            height,
        )?
        .into();

        #[cfg(not(target_vendor = "apple"))]
        let set_damage_region = egl_extension(&glutin_surface, "EGL_KHR_partial_update")
            .then(|| current_glutin_context.display().get_proc_address(c"eglSetDamageRegionKHR"))
            .filter(|address| !address.is_null())
            // SAFETY: the display has the extension, so this is its function.
            .map(|address| unsafe {
                core::mem::transmute::<*const core::ffi::c_void, SetDamageRegion>(address)
            });
        #[cfg(not(target_vendor = "apple"))]
        let swap_buffers_with_damage = [
            ("EGL_KHR_swap_buffers_with_damage", c"eglSwapBuffersWithDamageKHR"),
            ("EGL_EXT_swap_buffers_with_damage", c"eglSwapBuffersWithDamageEXT"),
        ]
        .into_iter()
        .find_map(|(ext, sym)| {
            egl_extension(&glutin_surface, ext)
                .then(|| current_glutin_context.display().get_proc_address(sym))
                .filter(|address| !address.is_null())
                // SAFETY: the display advertises this EGL extension with this exact signature.
                .map(|address| unsafe {
                    core::mem::transmute::<*const core::ffi::c_void, SetDamageRegion>(address)
                })
        });
        #[cfg(not(target_vendor = "apple"))]
        // SAFETY: the context is current.
        let renderer = unsafe { glow::HasContext::get_parameter_string(&gl, glow::RENDERER) };
        #[cfg(not(target_vendor = "apple"))]
        let query_age = (["EGL_EXT_buffer_age", "EGL_KHR_partial_update"]
            .iter()
            .any(|name| egl_extension(&glutin_surface, name))
            && !spoils_partial_frames(&renderer))
            .then(|| current_glutin_context.display().get_proc_address(c"eglQuerySurface"))
            .filter(|address| !address.is_null())
            // SAFETY: a function of EGL itself, with the signature it always had.
            .map(|address| unsafe {
                core::mem::transmute::<*const core::ffi::c_void, QuerySurface>(address)
            });

        Ok(Self {
            fb_info,
            surface,
            gr_context: RefCell::new(gr_context),
            glutin_context: GlutinContext::new(current_glutin_context),
            glutin_surface,
            #[cfg(not(target_vendor = "apple"))]
            set_damage_region,
            #[cfg(not(target_vendor = "apple"))]
            swap_buffers_with_damage,
            #[cfg(not(target_vendor = "apple"))]
            query_age,
            cleaned_up: Cell::new(None),
        })
    }

    fn init_glutin(
        _window_handle: raw_window_handle::WindowHandle<'_>,
        _display_handle: raw_window_handle::DisplayHandle<'_>,
        width: NonZeroU32,
        height: NonZeroU32,
        requested_opengl_version: Option<RequestedOpenGLVersion>,
        config_template_builder: glutin::config::ConfigTemplateBuilder,
        config_filter: Option<&dyn Fn(&glutin::config::Config) -> bool>,
    ) -> Result<
        (
            glutin::context::PossiblyCurrentContext,
            glutin::surface::Surface<glutin::surface::WindowSurface>,
        ),
        PlatformError,
    > {
        core::cfg_select! {
            target_os = "macos" => {
                let display_api_preference = glutin::display::DisplayApiPreference::Cgl;
            }
            not(target_family = "windows") => {
                let display_api_preference = glutin::display::DisplayApiPreference::Egl;
            }
            _ => {
                let display_api_preference = glutin::display::DisplayApiPreference::EglThenWgl(Some(_window_handle.as_raw()));
            }
        }

        let gl_display = unsafe {
            glutin::display::Display::new(_display_handle.as_raw(), display_api_preference)
                .map_err(|glutin_error| {
                    format!(
                        "Error creating glutin display for native display {:?}: {}",
                        _display_handle.as_raw(),
                        glutin_error
                    )
                })?
        };

        // On macOS, there's only one GL config and that's initialized based on the values in the config template
        // builder. So if that one has transparency enabled, it'll show up in the config, and will be set on the
        // context later. So we must enable it here, there's no way of enabling it later.
        // On EGL/GLX/WGL there are system provided configs that may or may not support transparency. Here in case
        // the system doesn't support transparency, we want to fall back to a config that doesn't - better than not
        // rendering anything at all. So we don't want to limit the configurations we get to see early on.
        // Commented out due to https://github.com/rust-windowing/glutin/issues/1640
        #[cfg(target_os = "macos")]
        let config_template_builder = config_template_builder.with_transparency(true);

        // Upstream advises to use this only on Windows.
        #[cfg(target_family = "windows")]
        let config_template_builder =
            config_template_builder.compatible_with_native_window(_window_handle.as_raw());

        let config_template = config_template_builder.build();

        let config = unsafe {
            gl_display
                .find_configs(config_template)
                .map_err(|e| format!("Could not find valid OpenGL display configurations: {e}"))?
                .filter(|config| config_filter.as_ref().is_none_or(|filter_fn| filter_fn(config)))
                .reduce(|accum, config| {
                    let transparency_check = config.supports_transparency().unwrap_or(false)
                        & !accum.supports_transparency().unwrap_or(false);

                    if transparency_check || config.num_samples() < accum.num_samples() {
                        config
                    } else {
                        accum
                    }
                })
                .ok_or("Unable to find suitable GL config")?
        };

        let requested_opengl_version =
            requested_opengl_version.unwrap_or(RequestedOpenGLVersion::OpenGLES(Some((3, 0))));
        let preferred_context_attributes = match requested_opengl_version {
            RequestedOpenGLVersion::OpenGL(version) => {
                let version =
                    version.map(|(major, minor)| glutin::context::Version { major, minor });
                ContextAttributesBuilder::new()
                    .with_context_api(ContextApi::OpenGl(version))
                    .build(Some(_window_handle.as_raw()))
            }
            RequestedOpenGLVersion::OpenGLES(version) => {
                let version =
                    version.map(|(major, minor)| glutin::context::Version { major, minor });

                ContextAttributesBuilder::new()
                    .with_context_api(ContextApi::Gles(version))
                    .build(Some(_window_handle.as_raw()))
            }
        };

        let gles2_fallback_context_attributes = ContextAttributesBuilder::new()
            .with_context_api(ContextApi::Gles(Some(glutin::context::Version {
                major: 2,
                minor: 0,
            })))
            .build(Some(_window_handle.as_raw()));

        let fallback_context_attributes =
            ContextAttributesBuilder::new().build(Some(_window_handle.as_raw()));

        let not_current_gl_context = unsafe {
            gl_display
                .create_context(&config, &preferred_context_attributes)
                .or_else(|_| gl_display.create_context(&config, &gles2_fallback_context_attributes))
                .or_else(|_| gl_display.create_context(&config, &fallback_context_attributes))
                .map_err(|e| format!("Error creating OpenGL context: {e}"))
        }?;

        let attrs = SurfaceAttributesBuilder::<WindowSurface>::new().build(
            _window_handle.as_raw(),
            width,
            height,
        );

        let surface = unsafe {
            config
                .display()
                .create_window_surface(&config, &attrs)
                .map_err(|e| format!("Error creating OpenGL window surface: {e}"))?
        };

        let context = not_current_gl_context.make_current(&surface)
            .map_err(|glutin_error: glutin::error::Error| -> PlatformError {
                format!("Skia Renderer: Failed to make newly created OpenGL context current: {glutin_error}")
                .into()
        })?;

        // Align the GL layer to the top-left, so that resizing only invalidates the bottom/right
        // part of the window.
        #[cfg(target_os = "macos")]
        if let raw_window_handle::RawWindowHandle::AppKit(raw_window_handle::AppKitWindowHandle {
            ns_view,
            ..
        }) = _window_handle.as_raw()
        {
            let ns_view: &objc2_app_kit::NSView = unsafe { ns_view.cast().as_ref() };
            ns_view.setLayerContentsPlacement(objc2_app_kit::NSViewLayerContentsPlacement::TopLeft);
        }

        // Sanity check, as all this might succeed on Windows without working GL drivers, but this will fail:
        if context
            .display()
            .get_proc_address(&std::ffi::CString::new("glCreateShader").unwrap())
            .is_null()
        {
            return Err(
                "Failed to initialize OpenGL driver: Could not locate glCreateShader symbol"
                    .to_string()
                    .into(),
            );
        }

        // Try to default to vsync and ignore if the driver doesn't support it.
        surface
            .set_swap_interval(
                &context,
                glutin::surface::SwapInterval::Wait(NonZeroU32::new(1).unwrap()),
            )
            .ok();

        Ok((context, surface))
    }

    fn create_internal_surface(
        fb_info: skia_safe::gpu::gl::FramebufferInfo,
        gl_context: &glutin::context::PossiblyCurrentContext,
        gr_context: &mut skia_safe::gpu::DirectContext,
        width: i32,
        height: i32,
    ) -> Result<skia_safe::Surface, PlatformError> {
        let config = gl_context.config();

        let backend_render_target = skia_safe::gpu::backend_render_targets::make_gl(
            (width, height),
            Some(config.num_samples() as _),
            config.stencil_size() as _,
            fb_info,
        );
        match skia_safe::gpu::surfaces::wrap_backend_render_target(
            gr_context,
            &backend_render_target,
            skia_safe::gpu::SurfaceOrigin::BottomLeft,
            skia_safe::ColorType::RGBA8888,
            crate::attachment_color_space(crate::TextureEncoding::Unorm),
            None,
        ) {
            Some(surface) => Ok(surface),
            None => {
                Err("Skia OpenGL Renderer: Failed to allocate internal backend rendering target"
                    .into())
            }
        }
    }

    fn ensure_context_current(&self) -> Result<(), PlatformError> {
        if !self.glutin_context.is_current() {
            self.glutin_context.make_current(&self.glutin_surface).map_err(
                |glutin_error| -> PlatformError {
                    format!("Skia Renderer: Error making context current: {glutin_error}").into()
                },
            )?;
        }
        Ok(())
    }
}

impl Drop for OpenGLSurface {
    fn drop(&mut self) {
        // Make sure that the context is current before Skia calls glDelete***
        // In the event that this fails for some reason (lost GL context), convey that to Skia so that it doesn't try to call
        // glDelete***
        if self.ensure_context_current().is_err() {
            i_slint_core::debug_log!(
                "Skia OpenGL Renderer warning: Failed to make context current for destruction - considering context abandoned."
            );
            self.gr_context.borrow_mut().abandon();
        }
    }
}

/// NXP's i.MX8 GL drivers resolve a multisampled GL_R8 renderbuffer on the CPU,
/// which takes about 150 ms at 512x1024.
/// Skia's atlas for anti-aliased paths is such a renderbuffer, resolved every frame,
/// unless it's a GLES context with a multisampled-render-to-texture extension.
fn resolves_multisampled_r8_on_cpu(gl: &glow::Context) -> bool {
    use glow::HasContext;

    let vendor = unsafe { gl.get_parameter_string(glow::VENDOR) };
    if !vendor.contains("Vivante") && !vendor.contains("VeriSilicon") {
        return false;
    }
    let extensions = gl.supported_extensions();
    let renders_to_texture = gl.version().is_embedded
        && (extensions.contains("GL_EXT_multisampled_render_to_texture")
            || extensions.contains("GL_IMG_multisampled_render_to_texture"));
    !renders_to_texture
}
