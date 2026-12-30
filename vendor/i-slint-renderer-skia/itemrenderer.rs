// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// cSpell: ignore rrect skpath

use std::cell::{Cell, RefCell};
use std::pin::Pin;

use super::{PhysicalBorderRadius, PhysicalLength, PhysicalPoint, PhysicalRect, PhysicalSize};
use i_slint_core::graphics::ApproxEq;
use i_slint_core::graphics::ResolvedBrush;
use i_slint_core::graphics::boxshadowcache::BoxShadowCache;
use i_slint_core::graphics::euclid::{self, Vector2D};
use i_slint_core::item_rendering::{
    BorderRectLayout, CachedRenderingData, ItemCache, ItemRenderer, ItemRendererFeatures,
    LayerRenderer, RenderImage, RenderText,
};
use i_slint_core::items::{ImageFit, ImageRendering, ItemRc, Layer, Opacity, RenderingResult};
use i_slint_core::lengths::{
    LogicalBorderRadius, LogicalPoint, LogicalPx, LogicalRect, LogicalSize, LogicalVector,
    PhysicalPx, RectLengths, ScaleFactor, SizeLengths, logical_size_from_api,
};
use i_slint_core::textlayout::sharedparley::{self, GlyphRenderer, fontique};
use i_slint_core::window::WindowInner;
use i_slint_core::{Brush, Color, SharedString};
use skia_safe::{Matrix, TileMode};

pub type SkiaBoxShadowCache = BoxShadowCache<skia_safe::Image>;

type DeviceTransform = euclid::Transform2D<f32, PhysicalPx, PhysicalPx>;

#[derive(Clone, Copy)]
struct RenderState {
    alpha: f32,
    transform: i_slint_core::lengths::ItemTransform,
    /// The transform that the canvas should have, see [`SkiaItemRenderer::canvas_in_place`].
    device_transform: DeviceTransform,
    has_perspective: bool,
    /// True once an ancestor applied a real `clip_rrect` with non-zero radius so nested clips
    /// ask Skia for exact rounded-corner chord bounds.
    has_rrect_clip: bool,
    /// The clip in the coordinates of the current item, once somebody asked: every item does, and
    /// Skia inverts the canvas matrix for each answer.
    /// In the coordinates of the item. Asking Skia for it costs more than moving it along.
    clip: LogicalRect,
}

fn device_transform_of(canvas: &skia_safe::Canvas) -> DeviceTransform {
    let m = canvas.local_to_device_as_3x3();
    DeviceTransform::new(
        m.scale_x(),
        m.skew_y(),
        m.skew_x(),
        m.scale_y(),
        m.translate_x(),
        m.translate_y(),
    )
}

/// The corners a rounded clip cuts off, as they were before its content was drawn.
pub(crate) struct CutCorners {
    /// The clip ends together with this level of the state stack.
    level: usize,
    /// The clip and the part of it that can be drawn to, in pixels of the top layer.
    rect: skia_safe::IRect,
    visible: skia_safe::IRect,
    radius: f32,
    before: Vec<u8>,
}

impl CutCorners {
    /// Calls `f` for the runs of pixels on and beyond the rounded edge: their place in the pixels
    /// of the layer and how much of them the clip covers, from 0 to 256.
    fn runs(&self, row_bytes: usize, mut f: impl FnMut(core::ops::Range<usize>, i32)) {
        let Self { rect, visible, radius, .. } = self;
        for y in rect.top.max(visible.top)..rect.bottom.min(visible.bottom) {
            // Distances between the centers of the pixel and of the corner's circle.
            let dy = radius - 0.5 - (y - rect.top).min(rect.bottom - 1 - y) as f32;
            if dy <= 0. {
                continue;
            }
            let dx = |distance: f32| (distance * distance - dy * dy).max(0.).sqrt();
            let mut run = |from: i32, to: i32, coverage: i32| {
                for (from, to) in
                    [(rect.left + from, rect.left + to), (rect.right - to, rect.right - from)]
                {
                    let (from, to) = (from.max(visible.left), to.min(visible.right));
                    if from < to {
                        let at = |x: i32| y as usize * row_bytes + x as usize * 4;
                        f(at(from)..at(to), coverage);
                    }
                }
            };
            let edge = ((radius - 0.5 - dx(radius + 0.5)).floor() as i32 + 1).max(0);
            run(0, edge, 0);
            for column in edge..(radius - 0.5 - dx(radius - 0.5)).ceil() as i32 {
                let distance = (radius - 0.5 - column as f32).hypot(dy);
                run(column, column + 1, ((radius + 0.5 - distance) * 256.) as i32);
            }
        }
    }
}

pub(crate) struct SavedState {
    state: RenderState,
    /// Only when the canvas was changed in a way that it has to undo itself, as by a clip: its
    /// save count before that, and the transform that it had.
    canvas: Option<(usize, DeviceTransform)>,
}

pub struct SkiaItemRenderer<'a> {
    /// To draw with [`Self::canvas_in_place`].
    canvas: &'a skia_safe::Canvas,
    /// The transform that the canvas has now.
    canvas_transform: Cell<DeviceTransform>,
    /// The pixels can't be reached, so Skia clips by itself.
    is_gpu: bool,
    pub scale_factor: ScaleFactor,
    pub window: &'a i_slint_core::api::Window,
    surface: Option<&'a dyn crate::Surface>,
    state_stack: Vec<SavedState>,
    current_state: RenderState,
    cut_corners: Vec<CutCorners>,
    glyphs: (Vec<skia_safe::GlyphId>, Vec<skia_safe::Point>),
    /// The blobs of a text that is being recorded, see [`GlyphRenderer::start_recording`].
    recording: Option<Vec<skia_safe::TextBlob>>,
    return_buffers: Option<(
        &'a RefCell<Vec<SavedState>>,
        &'a RefCell<Vec<CutCorners>>,
        &'a RefCell<(Vec<skia_safe::GlyphId>, Vec<skia_safe::Point>)>,
    )>,
    image_cache: &'a ItemCache<Option<skia_safe::Image>>,
    layer_cache: &'a ItemCache<Option<(PhysicalPoint, skia_safe::Image)>>,
    path_cache: &'a ItemCache<Option<(Vector2D<f32, PhysicalPx>, skia_safe::Path)>>,
    text_layout_cache: &'a sharedparley::TextLayoutCache,
    box_shadow_cache: &'a SkiaBoxShadowCache,
    pub(crate) texture_cache: Option<&'a crate::texture_cache::TextureCache>,
    pub(crate) text_blobs: Option<&'a crate::text_blobs::TextBlobs>,
    pub(crate) tints: Option<&'a crate::tints::Tints>,
    pub(crate) is_snapshot: bool,
}

impl<'a> SkiaItemRenderer<'a> {
    fn clip_of(canvas: &skia_safe::Canvas, scale_factor: ScaleFactor) -> LogicalRect {
        from_skia_rect(&canvas.local_clip_bounds().unwrap_or_default()) / scale_factor
    }

    /// The clip of the canvas was changed past the renderer.
    pub fn canvas_was_clipped(&mut self) {
        self.current_state.clip = self.clip_from_canvas();
    }

    fn clip_from_canvas(&self) -> LogicalRect {
        Self::clip_of(self.canvas_in_place(), self.scale_factor)
    }

    /// The canvas with the transform of the current item. Most items draw nothing, so the canvas
    /// doesn't follow the walk through them.
    fn canvas_in_place(&self) -> &'a skia_safe::Canvas {
        let t = self.current_state.device_transform;
        if !self.current_state.has_perspective && self.canvas_transform.replace(t) != t {
            self.canvas.set_matrix(&skia_safe::M44::new(
                t.m11, t.m21, 0., t.m31, //
                t.m12, t.m22, 0., t.m32, //
                0., 0., 1., 0., //
                0., 0., 0., 1.,
            ));
        }
        #[cfg(debug_assertions)]
        self.assert_device_transform();
        self.canvas
    }

    /// The same, before a change that [`Self::restore_state`] has to undo on the canvas as well.
    fn saved_canvas_in_place(&mut self) -> &'a skia_safe::Canvas {
        if let Some(saved) = self.state_stack.last_mut()
            && saved.canvas.is_none()
        {
            saved.canvas = Some((self.canvas.save(), self.canvas_transform.get()));
        }
        self.canvas_in_place()
    }

    /// After the canvas was rotated or scaled: Skia rounds in its own way.
    fn take_transform_from_canvas(&mut self) {
        let transform = device_transform_of(self.canvas);
        self.current_state.device_transform = transform;
        self.canvas_transform.set(transform);
        self.current_state.clip = self.clip_from_canvas();
    }

    /// Moves the pixels to the GPU once. The texture of a raster image is looked up on every draw.
    fn upload(&self, image: skia_safe::Image) -> skia_safe::Image {
        let Some(mut context) = self.canvas.direct_context() else { return image };
        skia_safe::gpu::images::texture_from_image(
            &mut context,
            &image,
            skia_safe::gpu::Mipmapped::No,
            skia_safe::gpu::Budgeted::Yes,
        )
        .unwrap_or(image)
    }

    #[cfg(debug_assertions)]
    fn assert_device_transform(&self) {
        if self.current_state.has_perspective {
            return;
        }
        let real = self.canvas.local_to_device_as_3x3();
        let t = self.current_state.device_transform;
        let eps = 1e-2;
        assert!(
            (t.m11 - real.scale_x()).abs() <= eps
                && (t.m12 - real.skew_y()).abs() <= eps
                && (t.m21 - real.skew_x()).abs() <= eps
                && (t.m22 - real.scale_y()).abs() <= eps
                && (t.m31 - real.translate_x()).abs() <= eps
                && (t.m32 - real.translate_y()).abs() <= eps,
            "tracked device_transform {t:?} diverged from Skia canvas {real:?}"
        );
    }

    #[inline]
    fn device_is_translate(&self) -> bool {
        let t = self.current_state.device_transform;
        !self.current_state.has_perspective
            && t.m11 == 1.0
            && t.m12 == 0.0
            && t.m21 == 0.0
            && t.m22 == 1.0
    }

    /// The device position of the item's origin, when the canvas only translates the item.
    fn translation_origin(&self) -> Option<skia_safe::Point> {
        if self.current_state.has_perspective {
            let transform = self.canvas.local_to_device_as_3x3();
            return transform.is_translate().then(|| transform.map_point(skia_safe::Point::default()));
        }
        let t = self.current_state.device_transform;
        self.device_is_translate().then(|| skia_safe::Point::new(t.m31, t.m32))
    }

    fn transform_max_scale(&self) -> f32 {
        if self.current_state.has_perspective {
            return self.canvas.local_to_device_as_3x3().max_scale();
        }
        let t = self.current_state.device_transform;
        if t.m12 == 0.0 && t.m21 == 0.0 {
            if t.m11 == 1.0 && t.m22 == 1.0 {
                1.0
            } else {
                t.m11.abs().max(t.m22.abs())
            }
        } else {
            self.canvas_in_place().local_to_device_as_3x3().max_scale()
        }
    }

    pub fn new(
        canvas: &'a skia_safe::Canvas,
        window: &'a i_slint_core::api::Window,
        surface: Option<&'a dyn crate::Surface>,
        image_cache: &'a ItemCache<Option<skia_safe::Image>>,
        layer_cache: &'a ItemCache<Option<(PhysicalPoint, skia_safe::Image)>>,
        path_cache: &'a ItemCache<Option<(Vector2D<f32, PhysicalPx>, skia_safe::Path)>>,
        text_layout_cache: &'a sharedparley::TextLayoutCache,
        box_shadow_cache: &'a SkiaBoxShadowCache,
    ) -> Self {
        Self::create(
            canvas,
            window,
            ScaleFactor::new(window.scale_factor()),
            surface,
            image_cache,
            layer_cache,
            path_cache,
            text_layout_cache,
            box_shadow_cache,
            Vec::new(),
            Vec::new(),
            (Vec::new(), Vec::new()),
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new_with_buffers(
        canvas: &'a skia_safe::Canvas,
        window: &'a i_slint_core::api::Window,
        scale_factor: ScaleFactor,
        surface: Option<&'a dyn crate::Surface>,
        image_cache: &'a ItemCache<Option<skia_safe::Image>>,
        layer_cache: &'a ItemCache<Option<(PhysicalPoint, skia_safe::Image)>>,
        path_cache: &'a ItemCache<Option<(Vector2D<f32, PhysicalPx>, skia_safe::Path)>>,
        text_layout_cache: &'a sharedparley::TextLayoutCache,
        box_shadow_cache: &'a SkiaBoxShadowCache,
        state_stack_buf: &'a RefCell<Vec<SavedState>>,
        cut_corners_buf: &'a RefCell<Vec<CutCorners>>,
        glyphs_buf: &'a RefCell<(Vec<skia_safe::GlyphId>, Vec<skia_safe::Point>)>,
    ) -> Self {
        let mut state_stack = state_stack_buf.take();
        let mut cut_corners = cut_corners_buf.take();
        let mut glyphs = glyphs_buf.take();
        state_stack.clear();
        cut_corners.clear();
        glyphs.0.clear();
        glyphs.1.clear();
        Self::create(
            canvas,
            window,
            scale_factor,
            surface,
            image_cache,
            layer_cache,
            path_cache,
            text_layout_cache,
            box_shadow_cache,
            state_stack,
            cut_corners,
            glyphs,
            Some((state_stack_buf, cut_corners_buf, glyphs_buf)),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn create(
        canvas: &'a skia_safe::Canvas,
        window: &'a i_slint_core::api::Window,
        scale_factor: ScaleFactor,
        surface: Option<&'a dyn crate::Surface>,
        image_cache: &'a ItemCache<Option<skia_safe::Image>>,
        layer_cache: &'a ItemCache<Option<(PhysicalPoint, skia_safe::Image)>>,
        path_cache: &'a ItemCache<Option<(Vector2D<f32, PhysicalPx>, skia_safe::Path)>>,
        text_layout_cache: &'a sharedparley::TextLayoutCache,
        box_shadow_cache: &'a SkiaBoxShadowCache,
        state_stack: Vec<SavedState>,
        cut_corners: Vec<CutCorners>,
        glyphs: (Vec<skia_safe::GlyphId>, Vec<skia_safe::Point>),
        return_buffers: Option<(
            &'a RefCell<Vec<SavedState>>,
            &'a RefCell<Vec<CutCorners>>,
            &'a RefCell<(Vec<skia_safe::GlyphId>, Vec<skia_safe::Point>)>,
        )>,
    ) -> Self {
        let device_transform = device_transform_of(canvas);
        Self {
            canvas,
            canvas_transform: Cell::new(device_transform),
            is_gpu: canvas.direct_context().is_some(),
            scale_factor,
            window,
            surface,
            state_stack,
            current_state: RenderState {
                alpha: 1.0,
                transform: i_slint_core::lengths::ItemTransform::identity(),
                device_transform,
                has_perspective: canvas.local_to_device_as_3x3().has_perspective(),
                has_rrect_clip: false,
                clip: Self::clip_of(canvas, scale_factor),
            },
            cut_corners,
            glyphs,
            recording: None,
            return_buffers,
            image_cache,
            layer_cache,
            path_cache,
            text_layout_cache,
            box_shadow_cache,
            texture_cache: None,
            text_blobs: None,
            tints: None,
            is_snapshot: false,
        }
    }

    fn default_paint(&self) -> Option<skia_safe::Paint> {
        if self.current_state.alpha.approx_eq(&1.0) {
            None
        } else {
            let mut paint = skia_safe::Paint::default();
            paint.set_alpha_f(self.current_state.alpha);
            Some(paint)
        }
    }

    /// A paint for restoring a layer that starts as a copy of what's beneath it.
    /// Blending such a layer with source-over would draw what's beneath twice,
    /// so this interpolates between the two instead.
    fn backdrop_layer_paint(alpha: f32) -> skia_safe::Paint {
        let mut paint = skia_safe::Paint::default();
        paint.set_blender(skia_safe::Blender::arithmetic(0., alpha, 1. - alpha, 0., true));
        paint
    }

    /// Skia leaves anti-aliasing off by default, which keeps an upright rectangle's edges crisp.
    /// A transform that tilts the rectangle turns those edges into stair steps instead.
    fn needs_anti_alias(&self) -> bool {
        if self.current_state.has_perspective {
            return !self.canvas.local_to_device_as_3x3().preserves_axis_alignment();
        }
        let t = self.current_state.device_transform;
        let axis_aligned = (t.m12 == 0.0 && t.m21 == 0.0 && t.m11 != 0.0 && t.m22 != 0.0)
            || (t.m11 == 0.0 && t.m22 == 0.0 && t.m12 != 0.0 && t.m21 != 0.0);
        !axis_aligned
    }

    fn render_drop_shadow_image(
        canvas: &skia_safe::Canvas,
        shadow_options: &i_slint_core::graphics::boxshadow::BoxShadowOptions,
    ) -> Option<skia_safe::Image> {
        let shape_size = shadow_options.shape_size();
        if shape_size.is_empty() {
            return None;
        }

        let canvas_size: skia_safe::Size = {
            let size = shadow_options.drop_texture_size();
            (size.width, size.height).into()
        };

        let image_info = crate::image_info(
            canvas_size.to_ceil(),
            skia_safe::ColorType::RGBA8888,
            skia_safe::AlphaType::Premul,
        );

        if let Some(radius) = shadow_options.opaque_source_radius() {
            let radius = radius.spread(shadow_options.spread.get());
            let rounded_rect = to_skia_rrect(
                &PhysicalRect::new(shadow_options.shape_origin(), shape_size),
                &radius,
            );
            let mut paint = crate::solid_paint(&shadow_options.color);
            paint.set_anti_alias(true);
            if shadow_options.blur.get() > 0. {
                paint.set_mask_filter(skia_safe::MaskFilter::blur(
                    skia_safe::BlurStyle::Normal,
                    shadow_options.blur_sigma(),
                    None,
                ));
            }
            let mut surface = canvas.new_surface(&image_info, None)?;
            surface.canvas().clear(skia_safe::Color::TRANSPARENT);
            surface.canvas().draw_rrect(rounded_rect, &paint);
            return Some(surface.image_snapshot());
        }

        let (background, layout) = shadow_options.source.as_ref()?;
        let mut surface = canvas.new_surface(&image_info, None)?;
        let source_canvas = surface.canvas();
        source_canvas.clear(skia_safe::Color::TRANSPARENT);
        let pad = shadow_options.blur.get() + shadow_options.spread.get();
        source_canvas.translate((pad, pad));
        let paint_for = |brush: Brush| {
            let (shader, dither) = Self::brush_to_shader(
                brush,
                layout.brush_size.width_length(),
                layout.brush_size.height_length(),
                shadow_options.scale_factor,
            )?;
            let mut paint = skia_safe::Paint::default();
            if dither {
                paint.set_dither(true);
            }
            paint.set_shader(shader);
            paint.set_anti_alias(true);
            Some(paint)
        };
        if !layout.background_rect.is_empty()
            && let Some(paint) = paint_for(background.clone())
        {
            source_canvas.draw_rrect(
                to_skia_rrect(&layout.background_rect, &layout.background_radius),
                &paint,
            );
        }
        if layout.border_width.get() > 0.
            && let Some(mut paint) = paint_for(layout.border_color.clone())
        {
            paint.set_style(skia_safe::PaintStyle::Stroke);
            paint.set_stroke_width(layout.border_width.get());
            source_canvas
                .draw_rrect(to_skia_rrect(&layout.border_rect, &layout.border_radius), &paint);
        }
        let source = surface.image_snapshot();
        let mut output = canvas.new_surface(&image_info, None)?;
        output.canvas().clear(skia_safe::Color::TRANSPARENT);
        let mut paint = skia_safe::Paint::default();
        paint.set_color_filter(skia_safe::color_filters::blend(
            crate::solid_paint(&shadow_options.color).color(),
            skia_safe::BlendMode::SrcIn,
        ));
        if shadow_options.blur.get() > 0. {
            paint.set_image_filter(skia_safe::image_filters::blur(
                (shadow_options.blur_sigma(), shadow_options.blur_sigma()),
                None,
                None,
                None,
            ));
        }
        output.canvas().draw_image(source, (0., 0.), Some(&paint));
        Some(output.image_snapshot())
    }

    fn render_inset_shadow_image(
        canvas: &skia_safe::Canvas,
        shadow_options: &i_slint_core::graphics::boxshadow::BoxShadowOptions,
    ) -> Option<skia_safe::Image> {
        let width = shadow_options.width.get();
        let height = shadow_options.height.get();
        if width < 1. || height < 1. {
            return None;
        }
        let blur = shadow_options.blur.get();
        let spread = shadow_options.spread.get();
        let radius = shadow_options.radius;
        let offset_x = shadow_options.offset_x_inset;
        let offset_y = shadow_options.offset_y_inset;

        // Image is sized to the rectangle's geometry; the geometry rrect serves as the clip so the
        // outer blurred edge stays hidden.
        let canvas_size = skia_safe::ISize::new(width.ceil() as i32, height.ceil() as i32);
        let image_info = crate::image_info(
            canvas_size,
            skia_safe::ColorType::RGBA8888,
            skia_safe::AlphaType::Premul,
        );

        let geometry_rrect = to_skia_rrect(
            &PhysicalRect::new(PhysicalPoint::zero(), PhysicalSize::new(width, height)),
            &radius,
        );

        // Inner "hole" rrect: geometry inset by spread on each side, translated by offset.
        let inner_rect = skia_safe::Rect::new(
            spread + offset_x,
            spread + offset_y,
            width - spread + offset_x,
            height - spread + offset_y,
        );
        let inner_radius = shadow_options.inner_radius();
        let inner_rrect = to_skia_rrect(
            &PhysicalRect::new(
                PhysicalPoint::new(inner_rect.left, inner_rect.top),
                PhysicalSize::new(inner_rect.width(), inner_rect.height()),
            ),
            &inner_radius,
        );

        // Outer rect inflated well beyond the geometry so its blurred edge falls outside the clip.
        let inflate = blur + spread.abs() + offset_x.abs() + offset_y.abs() + 16.;
        let outer_rect =
            skia_safe::Rect::new(-inflate, -inflate, width + inflate, height + inflate);

        let mut path_builder = skia_safe::PathBuilder::new();
        path_builder.set_fill_type(skia_safe::PathFillType::EvenOdd);
        path_builder.add_rect(outer_rect, None, None);
        path_builder.add_rrect(inner_rrect, None, None);
        let path = path_builder.detach();

        let mut paint = crate::solid_paint(&shadow_options.color);
        paint.set_anti_alias(true);
        if blur > 0. {
            paint.set_mask_filter(skia_safe::MaskFilter::blur(
                skia_safe::BlurStyle::Normal,
                shadow_options.blur_sigma(),
                None,
            ));
        }

        let mut surface = canvas.new_surface(&image_info, None)?;
        let surface_canvas = surface.canvas();
        surface_canvas.clear(skia_safe::Color::TRANSPARENT);
        surface_canvas.clip_rrect(geometry_rrect, None, true);
        surface_canvas.draw_path(&path, &paint);
        Some(surface.image_snapshot())
    }

    #[inline]
    fn init_default_paint(&self, paint: &mut skia_safe::Paint) {
        if !self.current_state.alpha.approx_eq(&1.0) {
            paint.set_alpha_f(self.current_state.alpha);
        }
    }

    fn brush_to_paint_into(
        &self,
        paint: &mut skia_safe::Paint,
        brush: Brush,
        width: PhysicalLength,
        height: PhysicalLength,
    ) -> bool {
        if let Brush::SolidColor(color) = &brush {
            if brush.is_transparent() {
                return false;
            }
            crate::set_solid_color(paint, color);
            return true;
        }
        let Some((shader, dither)) =
            Self::brush_to_shader(brush, width, height, self.scale_factor)
        else {
            return false;
        };
        if dither {
            paint.set_dither(true);
        }
        paint.set_shader(Some(shader));
        true
    }

    fn text_paint(&self, brush: Brush, size: LogicalSize) -> Option<TextPaint> {
        if let Brush::SolidColor(color) = brush {
            if color.alpha() == 0 {
                return None;
            }
            let mut paint = skia_safe::Paint::default();
            self.init_default_paint(&mut paint);
            let alpha = paint.alpha_f();
            crate::set_solid_color(&mut paint, &color);
            return Some(TextPaint { paint, colored: Some((color, alpha)) });
        }
        let size = size * self.scale_factor;
        let mut paint = skia_safe::Paint::default();
        self.init_default_paint(&mut paint);
        if !self.brush_to_paint_into(&mut paint, brush, size.width_length(), size.height_length()) {
            return None;
        }
        Some(TextPaint { paint, colored: None })
    }

    fn brush_to_shader(
        brush: Brush,
        width: PhysicalLength,
        height: PhysicalLength,
        scale_factor: ScaleFactor,
    ) -> Option<(skia_safe::Shader, bool)> {
        let resolved = i_slint_core::graphics::resolve_brush(
            &brush,
            euclid::Size2D::from_lengths(width, height),
            scale_factor,
        )?;

        fn gradient<'g>(
            colors: &'g [skia_safe::Color4f],
            pos: &'g [f32],
        ) -> skia_safe::gradient::Gradient<'g> {
            skia_safe::gradient::Gradient::new(
                crate::gradient_colors(colors, pos),
                skia_safe::gradient::Interpolation {
                    in_premul: skia_safe::gradient::interpolation::InPremul::Yes,
                    color_space: skia_safe::gradient::interpolation::ColorSpace::SRGB,
                    ..Default::default()
                },
            )
        }

        match resolved {
            ResolvedBrush::SolidColor(color) => Some((crate::color_shader(&color), false)),

            ResolvedBrush::LinearGradient(g) => with_stops(&g.stops, |colors, pos| {
                skia_safe::gradient::shaders::linear_gradient(
                    (
                        skia_safe::Point::new(g.start.x, g.start.y),
                        skia_safe::Point::new(g.end.x, g.end.y),
                    ),
                    &gradient(colors, pos),
                    None,
                )
            })
            .map(|shader| (shader, true)),

            ResolvedBrush::RadialGradient(g) => with_stops(&g.stops, |colors, pos| {
                let mut local_matrix =
                    skia_safe::Matrix::scale((g.radius_x.get(), g.radius_y.get()));
                local_matrix.post_translate((g.center.x, g.center.y));
                skia_safe::gradient::shaders::radial_gradient(
                    (skia_safe::Point::new(0., 0.), 1.),
                    &gradient(colors, pos),
                    &local_matrix,
                )
            })
            .map(|shader| (shader, true)),

            ResolvedBrush::ConicGradient(g) => with_stops(&g.stops, |colors, pos| {
                // Skia's sweep gradient uses 0 degrees at 3 o'clock (east)
                // We want 0 degrees at 12 o'clock (north), so we need to rotate by -90 degrees
                let center = skia_safe::Point::new(g.center.x, g.center.y);
                skia_safe::gradient::shaders::sweep_gradient(
                    center,
                    (0.0, 360.0),
                    &gradient(colors, pos),
                    &skia_safe::Matrix::rotate_deg_pivot(-90.0, center),
                )
            })
            .map(|shader| (shader, true)),
        }
    }

    fn colorize_image(
        &mut self,
        image: skia_safe::Image,
        colorize_brush: Brush,
    ) -> Option<skia_safe::Image> {
        let image_info = crate::image_info(
            image.dimensions(),
            skia_safe::ColorType::RGBA8888,
            skia_safe::AlphaType::Premul,
        );

        let (colorize_shader, dither) = Self::brush_to_shader(
            colorize_brush,
            PhysicalLength::new(image.width() as f32),
            PhysicalLength::new(image.height() as f32),
            self.scale_factor,
        )?;
        let mut paint = skia_safe::Paint::default();
        if dither {
            paint.set_dither(true);
        }
        let mut surface = self.canvas.new_surface(&image_info, None)?;
        let canvas = surface.canvas();
        canvas.clear(skia_safe::Color::TRANSPARENT);

        paint.set_image_filter(skia_safe::image_filters::blend(
            skia_safe::BlendMode::SrcIn,
            skia_safe::image_filters::image(image, None, None, None),
            skia_safe::image_filters::shader(colorize_shader, None),
            None,
        ));
        canvas.draw_paint(&paint);
        Some(surface.image_snapshot())
    }

    fn draw_image_impl(
        &mut self,
        item_rc: &ItemRc,
        item: Pin<&dyn RenderImage>,
        dest_rect: PhysicalRect,
    ) {
        let tiling = item.tiling();
        let transform_scale = self.transform_max_scale();
        let scale_factor = self.scale_factor;

        let colorize = item.colorize();
        let solid_tint = match &colorize {
            Brush::SolidColor(color) if color.alpha() != 0 => Some(*color),
            _ => None,
        };
        let baked = !colorize.is_transparent() && !matches!(colorize, Brush::SolidColor(_));
        let source = item.source();

        // Keep `DiscardableImage` owned solely by `TextureCache` so eviction actually frees memory
        // and visible covers share one raster/texture and refresh their recency on every draw.
        let skia_image = if let Some(picture) = i_slint_core::graphics::DiscardableImage::of(&source)
            && let Some(texture_cache) = self.texture_cache
            && !self.is_snapshot
            && !baked
        {
            texture_cache.get_or_take(&source, &picture, |pixels| {
                super::cached_image::image_buffer_to_skia_image(
                    &i_slint_core::graphics::SharedImageBuffer::RGBA8(pixels),
                )
                .map(|image| self.upload(image))
            })
        } else if self.is_snapshot
            && let Some(picture) = i_slint_core::graphics::DiscardableImage::of(&source)
        {
            // Never pin full CPU pixel copies of discardable covers inside `image_cache` on snapshot.
            // Reuse the GPU texture read-only when snapshotting on GPU; on CPU snapshots fall back
            // to cached pixels or re-materialize already-uploaded covers whose CPU copy was discarded.
            let raw = if self.surface.is_some() && self.canvas.direct_context().is_some() {
                self.texture_cache.and_then(|tc| tc.peek_discardable(&picture))
            } else {
                None
            }
            .or_else(|| {
                super::cached_image::image_buffer_to_skia_image(
                    &i_slint_core::graphics::SharedImageBuffer::RGBA8(picture.snapshot_pixels()?),
                )
            });
            raw.and_then(|skia_image| {
                if baked {
                    self.colorize_image(skia_image, colorize)
                } else {
                    Some(skia_image)
                }
            })
        } else {
            if !self.is_snapshot
                && let Some(picture) = i_slint_core::graphics::DiscardableImage::of(&source)
            {
                // `ItemCache` runs its closure under a private `PropertyTracker`, shadowing
                // the window redraw tracker and `PartialRenderer`'s item tracker.
                picture.track_arrivals();
            }
            self.image_cache.get_or_update_cache_entry_unless(
                item_rc,
                || {
                    // Read properties inside the closure so `ItemCache`'s tracker invalidates
                    // this entry whenever source, colorize, tiling, or fit changes.
                    let image = item.source();
                    let brush = item.colorize();
                    let baked = !brush.is_transparent() && !matches!(brush, Brush::SolidColor(_));
                    let tiling = item.tiling();
                    let image_fit = || {
                        if tiling != Default::default() {
                            ImageFit::Preserve
                        } else {
                            item.image_fit()
                        }
                    };
                    // Pictures made from pixels have no key in Slint's own image cache.
                    if let i_slint_core::ImageInner::EmbeddedImage {
                        buffer,
                        cache_key: i_slint_core::graphics::ImageCacheKey::Invalid,
                    } = <&i_slint_core::ImageInner>::from(&image)
                        && let Some(texture_cache) = self.texture_cache
                        && !self.is_snapshot
                        && self.canvas.direct_context().is_some()
                        && !baked
                    {
                        return texture_cache.get_or_insert(buffer, || {
                            super::cached_image::image_buffer_to_skia_image(buffer)
                                .map(|image| self.upload(image))
                        });
                    }
                    if let Some(texture_cache) = self.texture_cache
                        && !self.is_snapshot
                        && !baked
                        && let Some((id, target_size)) = super::cached_image::svg_target(
                            &image,
                            &|| item.target_size(),
                            image_fit(),
                            scale_factor,
                            transform_scale,
                        )
                    {
                        return texture_cache.get_or_render_svg(
                            &image,
                            id,
                            target_size.width,
                            target_size.height,
                            || {
                                super::cached_image::rasterize_svg(&image, target_size)
                                    .map(|image| self.upload(image))
                            },
                        );
                    }
                    super::cached_image::as_skia_image(
                        image,
                        &|| item.target_size(),
                        image_fit(),
                        scale_factor,
                        transform_scale,
                        self.canvas,
                        self.surface,
                        self.is_snapshot,
                    )
                    .and_then(|skia_image| {
                        if baked {
                            self.colorize_image(skia_image, brush)
                        } else {
                            Some(self.upload(skia_image))
                        }
                    })
                },
                // An SVG magnified more than when it was cached is rasterized again (#10903).
                |cached| {
                    cached.as_ref().is_some_and(|cached| {
                        let fit = if tiling != Default::default() {
                            ImageFit::Preserve
                        } else {
                            item.image_fit()
                        };
                        i_slint_core::graphics::svg_needs_rasterizing_again(
                            i_slint_core::graphics::IntSize::new(
                                cached.width() as _,
                                cached.height() as _,
                            ),
                            &source,
                            fit,
                            item.target_size(),
                            scale_factor,
                            Default::default(),
                            transform_scale,
                        )
                    })
                },
            )
        };

        let Some(skia_image) = skia_image else { return };
        let source_size = source.size();
        if source_size.is_empty() {
            // Not sure how this can happen, but we've seen with #6280
            // that somehow we end up with a `skia_safe::Image` but a zero
            // source size.
            return;
        }
        let mut paint = self.default_paint().unwrap_or_default();
        if let Some(color) = solid_tint {
            paint.set_color_filter(match self.tints {
                Some(tints) => tints.get(color),
                None => crate::tints::filter(color),
            });
        }

        let filter_mode: skia_safe::sampling_options::SamplingOptions = match item.rendering() {
            ImageRendering::Pixelated => skia_safe::sampling_options::FilterMode::Nearest,
            ImageRendering::Smooth | _ => skia_safe::sampling_options::FilterMode::Linear,
        }
        .into();

        let unaligned = self.pixel_align_origin(PhysicalPoint::default());
        let canvas = self.canvas_in_place();
        let draw_fit = |canvas: &skia_safe::Canvas, fit: i_slint_core::graphics::FitResult| {
            let dst = to_skia_rect(&PhysicalRect::new(fit.offset, fit.size));
            let src = skia_safe::IRect::from_xywh(
                skia_image.width() * fit.clip_rect.origin.x / source_size.width as i32,
                skia_image.height() * fit.clip_rect.origin.y / source_size.height as i32,
                skia_image.width() * fit.clip_rect.size.width / source_size.width as i32,
                skia_image.height() * fit.clip_rect.size.height / source_size.height as i32,
            );

            if let Some(tiled_offset) = fit.tiled {
                canvas.save();
                canvas.clip_rect(dst, None, None);
                let matrix = Matrix::translate(((fit.offset.x as i32), (fit.offset.y as i32)))
                    * Matrix::scale((
                        fit.source_to_target_x * source_size.width as f32
                            / skia_image.width() as f32,
                        fit.source_to_target_y * source_size.height as f32
                            / skia_image.height() as f32,
                    ))
                    * Matrix::translate((-(tiled_offset.x as i32), -(tiled_offset.y as i32)));
                // A texture-backed image (a colorized one, cached by a window on the GPU) has
                // no subset without a GPU recorder, as when `take_snapshot()` draws it on a
                // raster canvas: the whole image is used as it is, and a subset is taken from a
                // raster copy.
                let tile = if src == skia_image.bounds() {
                    Some(skia_image.clone())
                } else {
                    skia_image
                        .make_subset(
                            canvas
                                .recording_context()
                                .as_mut()
                                .map(|c| c.as_recorder() as &mut dyn skia_safe::Recorder),
                            src,
                            skia_safe::image::RequiredProperties::default(),
                        )
                        .or_else(|| {
                            skia_image
                                .make_raster_image(
                                    canvas.direct_context().as_mut(),
                                    skia_safe::image::CachingHint::Allow,
                                )?
                                .make_subset(
                                    None::<&mut dyn skia_safe::Recorder>,
                                    src,
                                    skia_safe::image::RequiredProperties::default(),
                                )
                        })
                };
                if let Some(shader) = tile.and_then(|i| {
                    i.to_shader((TileMode::Repeat, TileMode::Repeat), filter_mode, &matrix)
                }) {
                    let mut tiled_paint = paint.clone();
                    tiled_paint.set_shader(shader);
                    canvas.draw_paint(&tiled_paint);
                }
                canvas.restore();
            } else if !src.is_empty() {
                canvas.draw_image_rect_with_sampling_options(
                    &skia_image,
                    Some((&skia_safe::Rect::from(src), skia_safe::canvas::SrcRectConstraint::Fast)),
                    dst,
                    filter_mode,
                    &paint,
                );
            }
        };

        if let i_slint_core::ImageInner::NineSlice(nine) = <&i_slint_core::ImageInner>::from(&source)
        {
            for fit in i_slint_core::graphics::fit9slice(
                source_size.cast(),
                nine.1,
                dest_rect.size,
                self.scale_factor,
                item.alignment(),
                tiling,
            ) {
                draw_fit(canvas, fit);
            }
        } else if let Some(fit) = i_slint_core::graphics::fit(
            item.image_fit(),
            dest_rect.size,
            item.source_clip().unwrap_or_else(|| euclid::Rect::from_size(source_size.cast())),
            self.scale_factor,
            item.alignment(),
            tiling,
        ) {
            draw_fit(canvas, fit);
        }
        self.current_state.device_transform = unaligned;
    }

    fn render_and_blend_layer(&mut self, item_rc: &ItemRc) -> RenderingResult {
        if let Some((layer_offset, layer_image)) =
            i_slint_core::item_rendering::render_layer(self, item_rc)
        {
            self.current_state.device_transform =
                self.current_state.device_transform.pre_translate(layer_offset.to_vector());
            self.pixel_align_origin(PhysicalPoint::default());
            self.canvas_in_place().draw_image_with_sampling_options(
                layer_image,
                skia_safe::Point::default(),
                skia_safe::sampling_options::FilterMode::Linear,
                self.default_paint().as_ref(),
            );
        }
        RenderingResult::ContinueRenderingWithoutChildren
    }

    /// Inside an anti-aliased clip Skia's software rasterizer blends everything row by row, several
    /// times slower than in a plain rectangle. With access to the pixels, clip to the rectangle and
    /// put its corners back in `restore_state`. Returns false when that's not possible.
    fn clip_with_corners(&mut self, shape: &skia_safe::RRect) -> bool {
        if self.is_gpu {
            return false;
        }
        let radii = shape.radii_ref();
        let Some(origin) = self.translation_origin() else { return false };
        let Some(layer) = self.canvas.access_top_layer_pixels() else { return false };
        if layer.info.bytes_per_pixel() != 4 || radii.iter().any(|radius| *radius != radii[0]) {
            return false;
        }
        // The same whole pixels an image inside of the clip is aligned to.
        let aligned = skia_safe::Point::new(origin.x.round(), origin.y.round());
        self.saved_canvas_in_place().clip_rect(
            shape.rect().with_offset(aligned - origin),
            None,
            false,
        );
        let Some(visible) = self.canvas.device_clip_bounds() else { return true };
        if radii[0].x > 0. {
            let mut corners = CutCorners {
                level: self.state_stack.len(),
                rect: shape.rect().with_offset(aligned).round().with_offset(-layer.origin),
                visible: visible.with_offset(-layer.origin),
                radius: radii[0].x,
                before: Vec::new(),
            };
            let mut before = Vec::new();
            corners.runs(layer.row_bytes, |run, _| before.extend_from_slice(&layer.pixels[run]));
            corners.before = before;
            self.cut_corners.push(corners);
        }
        true
    }

    /// Clip to the whole pixels that the content of a plain rectangle is aligned to. Smoothing its
    /// edge leaves a seam next to it, which differs when only a part of the window is repainted.
    fn clip_to_pixels(&mut self, shape: &skia_safe::RRect) -> bool {
        if !shape.is_rect() {
            return false;
        }
        let Some(origin) = self.translation_origin() else { return false };
        let aligned = skia_safe::Point::new(origin.x.round(), origin.y.round());
        // Rounded here: the GPU takes the middle of a pixel now for one side, now for the other.
        let pixels = skia_safe::Rect::from(shape.rect().with_offset(aligned).round());
        self.saved_canvas_in_place().clip_rect(pixels.with_offset(-origin), None, false);
        true
    }

    /// Moves `anchor` to a whole pixel. Returns the transform for the caller to put back.
    fn pixel_align_origin(&mut self, anchor: PhysicalPoint) -> DeviceTransform {
        let before = self.current_state.device_transform;
        if self.device_is_translate() {
            let (x, y) = (before.m31 + anchor.x, before.m32 + anchor.y);
            self.current_state.device_transform.m31 += x.round() - x;
            self.current_state.device_transform.m32 += y.round() - y;
        }
        before
    }
}

impl Drop for SkiaItemRenderer<'_> {
    fn drop(&mut self) {
        if let Some((states_buf, corners_buf, glyphs_buf)) = self.return_buffers {
            let mut states = std::mem::take(&mut self.state_stack);
            let mut corners = std::mem::take(&mut self.cut_corners);
            let mut glyphs = std::mem::take(&mut self.glyphs);
            states.clear();
            corners.clear();
            glyphs.0.clear();
            glyphs.1.clear();
            if states.capacity() > 0 {
                *states_buf.borrow_mut() = states;
            }
            if corners.capacity() > 0 {
                *corners_buf.borrow_mut() = corners;
            }
            if glyphs.0.capacity() > 0 || glyphs.1.capacity() > 0 {
                *glyphs_buf.borrow_mut() = glyphs;
            }
        }
    }
}

impl ItemRenderer for SkiaItemRenderer<'_> {
    fn global_alpha_transparent(&self) -> bool {
        self.current_state.alpha == 0.0
    }

    fn draw_rectangle(
        &mut self,
        rect: Pin<&dyn i_slint_core::item_rendering::RenderRectangle>,
        _self_rc: &i_slint_core::items::ItemRc,
        size: LogicalSize,
        _cache: &CachedRenderingData,
    ) {
        let geometry = PhysicalRect::from(size * self.scale_factor);
        if geometry.is_empty() {
            return;
        }

        let mut paint = skia_safe::Paint::default();
        self.init_default_paint(&mut paint);
        if !self.brush_to_paint_into(
            &mut paint,
            rect.background(),
            geometry.width_length(),
            geometry.height_length(),
        ) {
            return;
        }
        paint.set_anti_alias(self.needs_anti_alias());
        self.canvas_in_place().draw_rect(to_skia_rect(&geometry), &paint);
    }

    fn draw_border_rectangle(
        &mut self,
        rect: Pin<&dyn i_slint_core::item_rendering::RenderBorderRectangle>,
        _self_rc: &i_slint_core::items::ItemRc,
        size: LogicalSize,
        _: &CachedRenderingData,
    ) {
        let Some(layout) = BorderRectLayout::new(rect, size, self.scale_factor) else {
            return;
        };
        let brush_width = layout.brush_size.width_length();
        let brush_height = layout.brush_size.height_length();

        {
            let mut fill_paint = skia_safe::Paint::default();
            self.init_default_paint(&mut fill_paint);
            if self.brush_to_paint_into(&mut fill_paint, rect.background(), brush_width, brush_height)
            {
                let background_rect =
                    to_skia_rrect(&layout.background_rect, &layout.background_radius);
                fill_paint.set_style(skia_safe::PaintStyle::Fill);
                if !background_rect.is_rect() || self.needs_anti_alias() {
                    fill_paint.set_anti_alias(true);
                }
                self.canvas_in_place().draw_rrect(background_rect, &fill_paint);
            }
        }

        if layout.border_width.get() > 0.0 {
            let mut border_paint = skia_safe::Paint::default();
            self.init_default_paint(&mut border_paint);
            if self.brush_to_paint_into(
                &mut border_paint,
                layout.border_color,
                brush_width,
                brush_height,
            ) {
                let border_rect = to_skia_rrect(&layout.border_rect, &layout.border_radius);
                border_paint.set_style(skia_safe::PaintStyle::Stroke);
                border_paint.set_stroke_width(layout.border_width.get());
                if !border_rect.is_rect() || self.needs_anti_alias() {
                    border_paint.set_anti_alias(true);
                }
                self.canvas_in_place().draw_rrect(border_rect, &border_paint);
            }
        }
    }

    fn draw_window_background(
        &mut self,
        rect: Pin<&dyn i_slint_core::item_rendering::RenderRectangle>,
        _self_rc: &ItemRc,
        _size: LogicalSize,
        _cache: &CachedRenderingData,
    ) {
        // Register a dependency for the partial renderer's dirty tracker. The actual rendering
        // is done earlier in SkiaRenderer, which clears (solid color) or draws (gradient) the
        // background before the item tree is rendered.
        let _ = rect.background();
    }

    fn draw_image(
        &mut self,
        image: Pin<&dyn RenderImage>,
        self_rc: &ItemRc,
        size: LogicalSize,
        _cache: &CachedRenderingData,
    ) {
        let geometry = PhysicalRect::from(size * self.scale_factor);
        if geometry.is_empty() {
            return;
        }
        self.draw_image_impl(self_rc, image, geometry);
    }

    fn draw_text(
        &mut self,
        text: Pin<&dyn RenderText>,
        self_rc: &i_slint_core::items::ItemRc,
        size: LogicalSize,
        _cache: &CachedRenderingData,
    ) {
        let (horizontal, vertical) = text.alignment();
        let anchor = i_slint_core::item_rendering::text_alignment_anchor(
            size * self.scale_factor,
            horizontal,
            vertical,
        );
        let unaligned = self.pixel_align_origin(anchor);
        sharedparley::draw_text(self, text, Some(self_rc), size, Some(self.text_layout_cache));
        self.current_state.device_transform = unaligned;
    }

    fn draw_text_input(
        &mut self,
        text_input: Pin<&i_slint_core::items::TextInput>,
        self_rc: &i_slint_core::items::ItemRc,
        size: LogicalSize,
    ) {
        let anchor = i_slint_core::item_rendering::text_alignment_anchor(
            size * self.scale_factor,
            text_input.horizontal_alignment(),
            text_input.vertical_alignment(),
        );
        let unaligned = self.pixel_align_origin(anchor);
        sharedparley::draw_text_input(self, text_input, self_rc, size, self.text_layout_cache);
        self.current_state.device_transform = unaligned;
    }

    fn draw_path(
        &mut self,
        path: Pin<&i_slint_core::items::Path>,
        item_rc: &i_slint_core::items::ItemRc,
        size: LogicalSize,
    ) {
        let geometry = PhysicalRect::from(size * self.scale_factor);

        let (physical_offset, skpath): (crate::euclid::Vector2D<f32, PhysicalPx>, _) =
            match self.path_cache.get_or_update_cache_entry(item_rc, || {
                let (logical_offset, path_events): (crate::euclid::Vector2D<f32, LogicalPx>, _) =
                    path.fitted_path_events(item_rc)?;

                let mut builder = skia_safe::PathBuilder::new();
                builder.set_fill_type(match path.fill_rule() {
                    i_slint_core::items::FillRule::Evenodd => skia_safe::PathFillType::EvenOdd,
                    i_slint_core::items::FillRule::Nonzero | _ => skia_safe::PathFillType::Winding,
                });

                for x in path_events.iter() {
                    match x {
                        lyon_path::Event::Begin { at } => {
                            builder.move_to(to_skia_point(
                                LogicalPoint::from_untyped(at) * self.scale_factor,
                            ));
                        }
                        lyon_path::Event::Line { from: _, to } => {
                            builder.line_to(to_skia_point(
                                LogicalPoint::from_untyped(to) * self.scale_factor,
                            ));
                        }
                        lyon_path::Event::Quadratic { from: _, ctrl, to } => {
                            builder.quad_to(
                                to_skia_point(LogicalPoint::from_untyped(ctrl) * self.scale_factor),
                                to_skia_point(LogicalPoint::from_untyped(to) * self.scale_factor),
                            );
                        }

                        lyon_path::Event::Cubic { from: _, ctrl1, ctrl2, to } => {
                            builder.cubic_to(
                                to_skia_point(
                                    LogicalPoint::from_untyped(ctrl1) * self.scale_factor,
                                ),
                                to_skia_point(
                                    LogicalPoint::from_untyped(ctrl2) * self.scale_factor,
                                ),
                                to_skia_point(LogicalPoint::from_untyped(to) * self.scale_factor),
                            );
                        }
                        lyon_path::Event::End { last: _, first: _, close } => {
                            if close {
                                builder.close();
                            }
                        }
                    }
                }

                (logical_offset * self.scale_factor, builder.detach()).into()
            }) {
                Some(offset_and_path) => offset_and_path,
                None => return,
            };

        self.translate(physical_offset / self.scale_factor);

        let anti_alias = path.anti_alias();

        // For Path elements with conic gradients, we need to handle the viewbox transformation
        let viewbox_width = path.viewbox_width();
        let viewbox_height = path.viewbox_height();

        {
            let mut fill_paint = skia_safe::Paint::default();
            self.init_default_paint(&mut fill_paint);
            let fill = path.fill();
            let has_fill = if viewbox_width > 0.0
                && viewbox_height > 0.0
                && !matches!(fill, Brush::SolidColor(_))
            {
                // If there's a viewbox, we need to create the gradient in viewbox space
                // and then transform it to the actual size
                let scale_x = geometry.width() / viewbox_width;
                let scale_y = geometry.height() / viewbox_height;

                if let Some((shader, dither)) = Self::brush_to_shader(
                    fill,
                    PhysicalLength::new(viewbox_width),
                    PhysicalLength::new(viewbox_height),
                    ScaleFactor::new(1.0),
                ) {
                    if dither {
                        fill_paint.set_dither(true);
                    }
                    // Apply the viewbox transformation to the shader
                    let transform = skia_safe::Matrix::scale((scale_x, scale_y));
                    fill_paint.set_shader(shader.with_local_matrix(&transform));
                    true
                } else {
                    false
                }
            } else {
                self.brush_to_paint_into(
                    &mut fill_paint,
                    fill,
                    geometry.width_length(),
                    geometry.height_length(),
                )
            };

            if has_fill {
                fill_paint.set_anti_alias(anti_alias);
                self.canvas_in_place().draw_path(&skpath, &fill_paint);
            }
        }
        let mut border_paint = skia_safe::Paint::default();
        self.init_default_paint(&mut border_paint);
        if self.brush_to_paint_into(
            &mut border_paint,
            path.stroke(),
            geometry.width_length(),
            geometry.height_length(),
        ) {
            border_paint.set_anti_alias(anti_alias);
            border_paint.set_stroke_width((path.stroke_width() * self.scale_factor).get());
            border_paint.set_stroke_cap(match path.stroke_line_cap() {
                i_slint_core::items::LineCap::Round => skia_safe::PaintCap::Round,
                i_slint_core::items::LineCap::Square => skia_safe::PaintCap::Square,
                i_slint_core::items::LineCap::Butt | _ => skia_safe::PaintCap::Butt,
            });
            border_paint.set_stroke_join(match path.stroke_line_join() {
                i_slint_core::items::LineJoin::Round => skia_safe::PaintJoin::Round,
                i_slint_core::items::LineJoin::Bevel => skia_safe::PaintJoin::Bevel,
                i_slint_core::items::LineJoin::Miter | _ => skia_safe::PaintJoin::Miter,
            });
            border_paint.set_stroke_miter(path.stroke_miter_limit());
            let dashes = path.stroke_dash_array();
            if !dashes.is_empty() {
                let scale = self.scale_factor.get();
                let offset = path.stroke_dash_offset().get() * scale;
                let mut buf = [0.0f32; 8];
                if dashes.len() <= buf.len() {
                    for (o, x) in buf.iter_mut().zip(dashes.iter()) {
                        *o = x * scale;
                    }
                    border_paint.set_path_effect(skia_safe::PathEffect::dash(
                        &buf[..dashes.len()],
                        offset,
                    ));
                } else {
                    let scaled: Vec<f32> = dashes.iter().map(|x| x * scale).collect();
                    border_paint.set_path_effect(skia_safe::PathEffect::dash(&scaled, offset));
                }
            }

            border_paint.set_stroke(true);
            self.canvas_in_place().draw_path(&skpath, &border_paint);
        }
    }

    fn draw_box_shadow(
        &mut self,
        box_shadow: Pin<&i_slint_core::items::BoxShadow>,
        self_rc: &i_slint_core::items::ItemRc,
        _size: LogicalSize,
    ) {
        let offset = LogicalPoint::from_lengths(box_shadow.offset_x(), box_shadow.offset_y())
            * self.scale_factor;
        let inset = box_shadow.inset();
        let spread = box_shadow.spread() * self.scale_factor;

        let cached_shadow_image = self.box_shadow_cache.get_box_shadow(
            self_rc,
            self.image_cache,
            box_shadow,
            self.scale_factor,
            |shadow_options| {
                if shadow_options.inset {
                    Self::render_inset_shadow_image(self.canvas, shadow_options)
                } else {
                    Self::render_drop_shadow_image(self.canvas, shadow_options)
                }
            },
        );

        let cached_shadow_image = match cached_shadow_image {
            Some(img) => img,
            None => return,
        };

        if inset {
            // Inset image is sized exactly to the geometry; blit at origin.
            self.canvas_in_place().draw_image(
                cached_shadow_image,
                skia_safe::Point::new(0., 0.),
                self.default_paint().as_ref(),
            );
        } else {
            let blur = box_shadow.blur() * self.scale_factor;
            let pad = blur.get() + spread.get();

            self.canvas_in_place().draw_image(
                cached_shadow_image,
                to_skia_point(offset - PhysicalPoint::new(pad, pad).to_vector()),
                self.default_paint().as_ref(),
            );
        }
    }

    fn draw_backdrop_blur(
        &mut self,
        backdrop_blur: Pin<&i_slint_core::items::BackdropBlur>,
        _self_rc: &ItemRc,
        size: LogicalSize,
    ) {
        let sigma = (backdrop_blur.blur() * self.scale_factor).get();
        if sigma <= 0. {
            return;
        }
        let bounds = to_skia_rect(&PhysicalRect::from_size(size * self.scale_factor));
        // Skia reads the backdrop around the bounds too, see `BackdropBlur::bounding_rect`.
        let Some(filter) = skia_safe::image_filters::blur((sigma, sigma), None, None, None) else {
            return;
        };
        let canvas = self.canvas_in_place();
        canvas.save();
        let radius = backdrop_blur.logical_border_radius() * self.scale_factor;
        canvas.clip_rrect(
            to_skia_rrect(&PhysicalRect::from_size(size * self.scale_factor), &radius),
            None,
            true,
        );
        let paint = Self::backdrop_layer_paint(self.current_state.alpha);
        let layer = skia_safe::canvas::SaveLayerRec::default()
            .bounds(&bounds)
            .backdrop(&filter)
            .paint(&paint);
        canvas.save_layer(&layer);
        canvas.restore();
        canvas.restore();
    }

    fn combine_clip(&mut self, rect: LogicalRect, radius: LogicalBorderRadius) -> bool {
        let rounded_rect =
            to_skia_rrect(&(rect * self.scale_factor), &(radius * self.scale_factor));
        let snapped = self.clip_with_corners(&rounded_rect) || self.clip_to_pixels(&rounded_rect);
        if !snapped {
            self.saved_canvas_in_place().clip_rrect(rounded_rect, None, true);
        }
        let is_rect_clip = snapped || rounded_rect.is_rect();
        let had_rrect_clip = self.current_state.has_rrect_clip;
        if !is_rect_clip {
            self.current_state.has_rrect_clip = true;
        }
        if rect.width() <= 0.0 || rect.height() <= 0.0 {
            self.current_state.clip = LogicalRect::default();
            return false;
        }
        let t = self.current_state.device_transform;
        if !had_rrect_clip
            && !self.current_state.has_perspective
            && t.m12 == 0.0
            && t.m21 == 0.0
            && t.m11 > 0.0
            && t.m22 > 0.0
        {
            // Match Skia's `getLocalClipBounds()` exactly: compute integer device clip bounds
            // (rounded for non-AA pixel-snapped clips, outward floor/ceil for AA rrect clips)
            // and outset by 1 device pixel on each side before mapping back to local coordinates.
            let s = self.scale_factor.get();
            let (sx, sy) = (t.m11 * s, t.m22 * s);
            let (ix0, iy0, ix1, iy1) = if snapped {
                let (ax, ay) = (t.m31.round(), t.m32.round());
                (
                    (ax + rect.min_x() * s).round(),
                    (ay + rect.min_y() * s).round(),
                    (ax + rect.max_x() * s).round(),
                    (ay + rect.max_y() * s).round(),
                )
            } else {
                (
                    (rect.min_x() * sx + t.m31).floor(),
                    (rect.min_y() * sy + t.m32).floor(),
                    (rect.max_x() * sx + t.m31).ceil(),
                    (rect.max_y() * sy + t.m32).ceil(),
                )
            };
            if ix1 > ix0 && iy1 > iy0 {
                let (lx0, ly0) = ((ix0 - 1.0 - t.m31) / sx, (iy0 - 1.0 - t.m32) / sy);
                let (lx1, ly1) = ((ix1 + 1.0 - t.m31) / sx, (iy1 + 1.0 - t.m32) / sy);
                let outset_local = LogicalRect::new(
                    LogicalPoint::new(lx0, ly0),
                    LogicalSize::new(lx1 - lx0, ly1 - ly0),
                );
                if is_rect_clip {
                    if let Some(clipped) = self.current_state.clip.intersection(&outset_local) {
                        // Two +1px-outset intervals are guaranteed non-empty after subpixel rounding
                        // only when overlap exceeds 3 device pixels (>1px inner height/width); thin
                        // slivers fall through to Skia's exact local_clip_bounds().
                        if clipped.width() * sx > 3.01 && clipped.height() * sy > 3.01 {
                            self.current_state.clip = clipped;
                            return true;
                        }
                    }
                } else if outset_local.width() * sx > 3.01
                    && outset_local.height() * sy > 3.01
                    && outset_local.min_x() >= self.current_state.clip.min_x()
                    && outset_local.min_y() >= self.current_state.clip.min_y()
                    && outset_local.max_x() <= self.current_state.clip.max_x()
                    && outset_local.max_y() <= self.current_state.clip.max_y()
                {
                    // Rounded clip fully inside current clip: bounding box cannot tighten at corners.
                    self.current_state.clip = outset_local;
                    return true;
                }
            }
        }
        let bounds = self.canvas_in_place().local_clip_bounds();
        self.current_state.clip = from_skia_rect(&bounds.unwrap_or_default()) / self.scale_factor;
        bounds.is_some()
    }

    fn get_current_clip(&self) -> LogicalRect {
        #[cfg(debug_assertions)]
        {
            let (kept, real) = (self.current_state.clip, self.clip_from_canvas());
            // Text and images are moved to the nearest pixel past the state.
            let pixel = 1.01 / self.scale_factor.get();
            let near = |a: f32, b: f32| (a - b).abs() <= pixel;
            assert!(
                (kept.is_empty() && real.is_empty())
                    || (near(kept.min_x(), real.min_x())
                        && near(kept.min_y(), real.min_y())
                        && near(kept.max_x(), real.max_x())
                        && near(kept.max_y(), real.max_y())),
                "the canvas clips to {real:?} and not to {kept:?}"
            );
        }
        self.current_state.clip
    }

    fn filter_item(
        &mut self,
        item: &ItemRc,
        window_adapter: &std::rc::Rc<dyn i_slint_core::window::WindowAdapter>,
    ) -> (bool, LogicalPoint, Option<LogicalSize>) {
        let geometry = item.geometry();
        let clip = self.get_current_clip();
        // The properties behind the bounding rect are tracked when the item renders.
        let bounds = i_slint_core::properties::evaluate_no_tracking(|| {
            item.bounding_rect(&geometry, window_adapter)
        });
        (clip.intersects(&bounds), geometry.origin, Some(geometry.size))
    }

    fn translate(&mut self, distance: LogicalVector) {
        self.current_state.transform = self.current_state.transform.pre_translate(distance.cast());
        self.current_state.clip = self.current_state.clip.translate(-distance);
        let distance = distance * self.scale_factor;
        self.current_state.device_transform =
            self.current_state.device_transform.pre_translate(distance);
        if self.current_state.has_perspective {
            self.canvas.translate(skia_safe::Vector::from((distance.x, distance.y)));
        }
    }

    fn current_transform(&self) -> i_slint_core::lengths::ItemTransform {
        self.current_state.transform
    }

    fn rotate(&mut self, angle_in_degrees: f32) {
        self.current_state.transform =
            self.current_state.transform.pre_rotate(euclid::Angle::degrees(angle_in_degrees));
        self.canvas_in_place().rotate(angle_in_degrees, None);
        self.take_transform_from_canvas();
    }

    fn scale(&mut self, x_factor: f32, y_factor: f32) {
        self.current_state.transform = self.current_state.transform.pre_scale(x_factor, y_factor);
        self.canvas_in_place().scale((x_factor, y_factor));
        self.take_transform_from_canvas();
    }

    fn apply_opacity(&mut self, opacity: f32) {
        self.current_state.alpha *= opacity;
    }

    fn save_state(&mut self) {
        self.state_stack.push(SavedState { state: self.current_state, canvas: None });
        if self.current_state.has_perspective {
            self.saved_canvas_in_place();
        }
    }

    fn restore_state(&mut self) {
        let level = self.state_stack.len();
        if let Some(corners) = self.cut_corners.pop_if(|corners| corners.level == level)
            && let Some(layer) = self.canvas.access_top_layer_pixels()
        {
            let mut before = corners.before.iter();
            corners.runs(layer.row_bytes, |run, coverage| {
                for (now, before) in layer.pixels[run].iter_mut().zip(&mut before) {
                    let before = *before as i32;
                    *now = (before + (((*now as i32 - before) * coverage) >> 8)) as u8;
                }
            });
        }
        let saved = self.state_stack.pop().unwrap();
        self.current_state = saved.state;
        if let Some((save_count, transform)) = saved.canvas {
            debug_assert!(self.canvas.save_count() > save_count);
            self.canvas.restore_to_count(save_count);
            self.canvas_transform.set(transform);
        }
        if self.state_stack.is_empty() {
            // Whoever draws next doesn't know about the renderer.
            self.canvas_in_place();
        }
    }

    fn scale_factor(&self) -> ScaleFactor {
        self.scale_factor
    }

    fn draw_cached_pixmap(
        &mut self,
        item_rc: &i_slint_core::items::ItemRc,
        update_fn: &dyn Fn(&mut dyn FnMut(u32, u32, &[u8])),
    ) {
        let skia_image = self.image_cache.get_or_update_cache_entry(item_rc, || {
            let mut cached_image = None;
            update_fn(&mut |width: u32, height: u32, data: &[u8]| {
                let image_info = crate::image_info(
                    skia_safe::ISize::new(width as i32, height as i32),
                    skia_safe::ColorType::RGBA8888,
                    skia_safe::AlphaType::Premul,
                );
                cached_image = skia_safe::images::raster_from_data(
                    &image_info,
                    skia_safe::Data::new_copy(data),
                    width as usize * 4,
                );
            });
            cached_image
        });
        let skia_image = match skia_image {
            Some(img) => img,
            None => return,
        };
        let unaligned = self.pixel_align_origin(PhysicalPoint::default());
        self.canvas_in_place().draw_image(skia_image, skia_safe::Point::default(), None);
        self.current_state.device_transform = unaligned;
    }

    fn draw_string(&mut self, string: &str, color: i_slint_core::Color) {
        sharedparley::draw_text(
            self,
            std::pin::pin!((SharedString::from(string), Brush::from(color))),
            None,
            logical_size_from_api(self.window.size().to_logical(self.scale_factor().get())),
            None,
        );
    }

    fn draw_image_direct(&mut self, image: i_slint_core::graphics::Image) {
        let skia_image = super::cached_image::as_skia_image(
            image.clone(),
            &|| LogicalSize::from_untyped(image.size().cast()),
            ImageFit::Fill,
            self.scale_factor,
            1.,
            self.canvas,
            self.surface,
            self.is_snapshot,
        );

        let skia_image = match skia_image {
            Some(img) => img,
            None => return,
        };

        self.canvas_in_place().draw_image(
            skia_image,
            skia_safe::Point::default(),
            self.default_paint().as_ref(),
        );
    }

    fn window(&self) -> &i_slint_core::window::WindowInner {
        i_slint_core::window::WindowInner::from_pub(self.window)
    }

    fn as_any(&mut self) -> Option<&mut dyn core::any::Any> {
        None
    }

    fn visit_opacity(
        &mut self,
        opacity_item: Pin<&Opacity>,
        item_rc: &ItemRc,
        _size: LogicalSize,
    ) -> RenderingResult {
        let opacity = opacity_item.opacity();
        if Opacity::need_layer(item_rc, opacity) {
            let mut layer = skia_safe::canvas::SaveLayerRec::default();
            let paint = if opacity_item.wraps_backdrop_blur() {
                // Skia's backdrop filter only reads the layer it's drawn into.
                layer = layer.flags(skia_safe::canvas::SaveLayerFlags::INIT_WITH_PREVIOUS);
                Self::backdrop_layer_paint(opacity)
            } else {
                let mut paint = skia_safe::Paint::default();
                paint.set_alpha_f(opacity);
                paint
            };
            // `restore_state` closes the layer after the children.
            self.saved_canvas_in_place().save_layer(&layer.paint(&paint));
            // Empty when Skia finds that nothing of the layer can be seen.
            self.current_state.clip = self.clip_from_canvas();
            self.current_state.alpha = 1.0;
        } else {
            self.apply_opacity(opacity);
        }
        RenderingResult::ContinueRenderingChildren
    }

    fn visit_layer(
        &mut self,
        layer_item: Pin<&Layer>,
        self_rc: &ItemRc,
        _size: LogicalSize,
    ) -> RenderingResult {
        // A cached layer would hide the backdrop from the blur, see `visit_opacity`.
        if layer_item.cache_rendering_hint() && !layer_item.wraps_backdrop_blur() {
            self.render_and_blend_layer(self_rc)
        } else {
            self.layer_cache.release(self_rc);
            RenderingResult::ContinueRenderingChildren
        }
    }
}

impl<'a> LayerRenderer<'a> for SkiaItemRenderer<'a> {
    type LayerTarget = skia_safe::Surface;
    type Image = skia_safe::Image;

    fn layer_cache(&self) -> &'a ItemCache<Option<(PhysicalPoint, Self::Image)>> {
        self.layer_cache
    }

    fn create_layer_target(
        &mut self,
        _item_rc: &ItemRc,
        physical_size: euclid::Size2D<f32, PhysicalPx>,
    ) -> Option<Self::LayerTarget> {
        let image_info = crate::image_info(
            to_skia_size(&physical_size).to_ceil(),
            skia_safe::ColorType::RGBA8888,
            skia_safe::AlphaType::Premul,
        );
        self.canvas.new_surface(&image_info, None)
    }

    fn render_into_layer(
        &mut self,
        mut surface: Self::LayerTarget,
        item_rc: &ItemRc,
        bounding_rect: LogicalRect,
    ) -> Self::Image {
        let canvas = surface.canvas();
        canvas.clear(skia_safe::Color::TRANSPARENT);

        let mut sub_renderer = SkiaItemRenderer::new(
            canvas,
            self.window,
            self.surface,
            self.image_cache,
            self.layer_cache,
            self.path_cache,
            self.text_layout_cache,
            self.box_shadow_cache,
        );
        sub_renderer.texture_cache = self.texture_cache;
        sub_renderer.text_blobs = self.text_blobs;
        sub_renderer.tints = self.tints;
        sub_renderer.is_snapshot = self.is_snapshot;
        sub_renderer.translate(-bounding_rect.origin.to_vector());

        i_slint_core::item_rendering::render_item_children(
            &mut sub_renderer,
            item_rc.item_tree(),
            item_rc.index() as isize,
            &WindowInner::from_pub(self.window).window_adapter(),
        );
        drop(sub_renderer);

        surface.image_snapshot()
    }
}

/// What text is drawn with. Solid color is already applied on `paint` so normal glyph runs borrow
/// `&paint` without cloning `SkPaint`; colored-emoji runs rebuild with a color shader from `colored`.
#[derive(Clone)]
pub struct TextPaint {
    paint: skia_safe::Paint,
    /// Original solid color and layer opacity, used only for glyphs with colors of their own.
    colored: Option<(Color, f32)>,
}

impl TextPaint {
    /// For glyphs with colors of their own. They take the opacity of the paint but not its color,
    /// so the opacity of the color must not get into the paint.
    fn for_colored_glyphs(&self) -> skia_safe::Paint {
        let mut paint = self.paint.clone();
        if let Some((color, alpha)) = &self.colored {
            paint.set_color(skia_safe::Color::BLACK);
            paint.set_alpha_f(*alpha);
            paint.set_shader(crate::color_shader(color));
        }
        paint
    }

    /// For everything else.
    fn solid(self) -> skia_safe::Paint {
        self.paint
    }
}

impl GlyphRenderer for SkiaItemRenderer<'_> {
    type PlatformBrush = TextPaint;

    fn platform_text_fill_brush(
        &mut self,
        brush: i_slint_core::Brush,
        size: LogicalSize,
    ) -> Option<Self::PlatformBrush> {
        self.text_paint(brush, size)
    }

    fn platform_brush_for_color(
        &mut self,
        color: &i_slint_core::Color,
    ) -> Option<Self::PlatformBrush> {
        self.recording = None;
        self.text_paint(Brush::SolidColor(*color), LogicalSize::default())
    }

    fn platform_text_stroke_brush(
        &mut self,
        brush: i_slint_core::Brush,
        physical_stroke_width: f32,
        size: LogicalSize,
    ) -> Option<Self::PlatformBrush> {
        match self.text_paint(brush, size) {
            Some(mut text_paint) => {
                let stroke_paint = &mut text_paint.paint;
                stroke_paint.set_style(skia_safe::PaintStyle::Stroke);
                stroke_paint.set_stroke_width(physical_stroke_width);
                // Set stroke cap/join/miter to match FemtoVG
                stroke_paint.set_stroke_cap(skia_safe::PaintCap::Butt);
                stroke_paint.set_stroke_join(skia_safe::PaintJoin::Miter);
                stroke_paint.set_stroke_miter(10.0);
                Some(text_paint)
            }
            None => None,
        }
    }

    fn snap_selection_x(&self, x: f32) -> f32 {
        let Some(origin) = self.translation_origin() else { return x };
        (origin.x + x).round() - origin.x
    }

    fn snap_y(&self, y: f32) -> f32 {
        let Some(origin) = self.translation_origin() else { return y };
        (origin.y + y).round() - origin.y
    }

    fn start_recording(&mut self) {
        self.recording = Some(Vec::new());
    }

    fn finish_recording(&mut self) -> Option<std::rc::Rc<dyn core::any::Any>> {
        Some(std::rc::Rc::new(self.recording.take()?.into_boxed_slice()))
    }

    #[cfg(debug_assertions)]
    fn assert_same_recording(&self, a: &dyn core::any::Any, b: &dyn core::any::Any) {
        let blobs = |r: &dyn core::any::Any| {
            let blobs = r.downcast_ref::<Box<[skia_safe::TextBlob]>>().unwrap();
            // The id differs only after the blob left `TextBlobs`, and is the same for no other.
            blobs.iter().map(|blob| (blob.unique_id(), *blob.bounds())).collect::<Vec<_>>()
        };
        let (a, b) = (blobs(a), blobs(b));
        assert!(
            a.len() == b.len() && a.iter().zip(&b).all(|(a, b)| a.0 == b.0 || a.1 == b.1),
            "a stale recording of a text: {a:?} and now {b:?}"
        );
    }

    fn draw_recording(&mut self, recording: &dyn core::any::Any, brush: &TextPaint) {
        let blobs = recording.downcast_ref::<Box<[skia_safe::TextBlob]>>().unwrap();
        let canvas = self.canvas_in_place();
        for blob in blobs {
            canvas.draw_text_blob(blob, skia_safe::Point::default(), &brush.paint);
        }
    }

    fn draw_glyph_run(
        &mut self,
        font: &sharedparley::parley::FontData,
        font_size: PhysicalLength,
        _normalized_coords: &[i16],
        synthesis: &fontique::Synthesis,
        brush: &Self::PlatformBrush,
        y_offset: sharedparley::PhysicalLength,
        glyphs_it: &mut dyn Iterator<Item = sharedparley::parley::layout::Glyph>,
    ) {
        let Some(crate::font_cache::Font { typeface: type_face, has_colors }) = crate::font_cache::FONT_CACHE
            .with_borrow_mut(|font_cache| font_cache.font_with_variations(font, synthesis))
        else {
            self.recording = None;
            return;
        };
        let colored_paint;
        if has_colors {
            self.recording = None;
        }
        let paint = if has_colors && brush.colored.is_some() {
            colored_paint = brush.for_colored_glyphs();
            &colored_paint
        } else {
            &brush.paint
        };
        let mut style = crate::text_blobs::Style {
            typeface: type_face.unique_id(),
            size: font_size.get(),
            skew: 0.,
            embolden: synthesis.embolden(),
        };
        let mut font = skia_safe::Font::from_typeface(type_face, font_size.get());
        font.set_subpixel(true);
        // The typeface itself is cached (keyed on blob + variation settings, not synthesis), so
        // faux styling has to be applied to this per-draw-call `Font` instead: skewing or
        // emboldening the cached typeface would leak into every other run drawn with it.
        if synthesis.embolden() {
            font.set_embolden(true);
        }
        if let Some(skew_degrees) = synthesis.skew() {
            // Skia skews text left/right relative to the y-axis; a negative skew leans glyphs
            // to the right, matching the forward lean of real italic/oblique faces.
            style.skew = -skew_degrees.to_radians().tan();
            font.set_skew_x(style.skew);
        }

        let canvas = self.canvas_in_place();
        let (ids, positions) = &mut self.glyphs;
        ids.clear();
        positions.clear();
        for g in glyphs_it {
            ids.push(g.id as skia_safe::GlyphId);
            positions.push(skia_safe::Point::new(g.x, g.y + y_offset.get()));
        }
        if let Some(blob) =
            self.text_blobs.and_then(|blobs| blobs.get(style, &font, ids, positions))
        {
            canvas.draw_text_blob(&blob, skia_safe::Point::default(), paint);
            if let Some(recording) = &mut self.recording {
                recording.push(blob);
            }
            return;
        }
        self.recording = None;
        canvas.draw_glyphs_at(
            ids,
            skia_safe::canvas::GlyphPositions::Points(positions),
            skia_safe::Point::default(),
            &font,
            paint,
        );
    }

    fn fill_rectangle(
        &mut self,
        physical_rect: sharedparley::PhysicalRect,
        paint: Self::PlatformBrush,
        radius: sharedparley::PhysicalLength,
        border: Option<sharedparley::RectangleBorder<Self::PlatformBrush>>,
    ) {
        self.recording = None;
        let rect = skia_safe::Rect::from_xywh(
            physical_rect.min_x(),
            physical_rect.min_y(),
            physical_rect.width(),
            physical_rect.height(),
        );

        let paint = paint.solid();
        if radius.get() <= 0.0 && border.is_none() {
            self.canvas_in_place().draw_rect(rect, &paint);
            return;
        }

        let rrect = skia_safe::RRect::new_rect_xy(rect, radius.get(), radius.get());
        self.canvas_in_place().draw_rrect(rrect, &paint);

        if let Some(sharedparley::RectangleBorder { brush, width }) = border
            && width.get() > 0.0
        {
            let mut stroke_paint = brush.solid();
            stroke_paint.set_style(skia_safe::PaintStyle::Stroke);
            stroke_paint.set_stroke_width(width.get());
            stroke_paint.set_anti_alias(true);
            self.canvas_in_place().draw_rrect(rrect, &stroke_paint);
        }
    }
}

pub fn from_skia_rect(rect: &skia_safe::Rect) -> PhysicalRect {
    let top_left = euclid::Point2D::new(rect.left, rect.top);
    let bottom_right = euclid::Point2D::new(rect.right, rect.bottom);
    euclid::Box2D::new(top_left, bottom_right).to_rect()
}

pub fn to_skia_rect(rect: &PhysicalRect) -> skia_safe::Rect {
    skia_safe::Rect::from_xywh(rect.origin.x, rect.origin.y, rect.size.width, rect.size.height)
}

pub fn to_skia_rrect(rect: &PhysicalRect, radius: &PhysicalBorderRadius) -> skia_safe::RRect {
    if let Some(radius) = radius.as_uniform() {
        skia_safe::RRect::new_rect_xy(to_skia_rect(rect), radius, radius)
    } else {
        skia_safe::RRect::new_rect_radii(
            to_skia_rect(rect),
            &[
                skia_safe::Point::new(radius.top_left, radius.top_left),
                skia_safe::Point::new(radius.top_right, radius.top_right),
                skia_safe::Point::new(radius.bottom_right, radius.bottom_right),
                skia_safe::Point::new(radius.bottom_left, radius.bottom_left),
            ],
        )
    }
}

impl ItemRendererFeatures for SkiaItemRenderer<'_> {
    const SUPPORTS_TRANSFORMATIONS: bool = true;
    const SUPPORTS_BACKDROP_BLUR: bool = true;
}

pub fn to_skia_point(point: PhysicalPoint) -> skia_safe::Point {
    skia_safe::Point::new(point.x, point.y)
}

pub fn to_skia_size(size: &PhysicalSize) -> skia_safe::Size {
    skia_safe::Size::new(size.width, size.height)
}

/// The result is gamma encoded sRGB, like the `slint::Color` it comes from.
#[inline]
fn with_stops<R>(
    stops: &[i_slint_core::graphics::GradientStop],
    f: impl FnOnce(&[skia_safe::Color4f], &[f32]) -> R,
) -> R {
    const INLINE_STOPS: usize = 8;
    if stops.len() <= INLINE_STOPS {
        let mut colors = [skia_safe::Color4f::new(0., 0., 0., 0.); INLINE_STOPS];
        let mut pos = [0f32; INLINE_STOPS];
        for (i, s) in stops.iter().enumerate() {
            colors[i] = to_skia_color4f(&s.color);
            pos[i] = s.position;
        }
        f(&colors[..stops.len()], &pos[..stops.len()])
    } else {
        let (colors, pos) = to_skia_stops(stops);
        f(&colors, &pos)
    }
}

#[cold]
#[inline(never)]
fn to_skia_stops(
    stops: &[i_slint_core::graphics::GradientStop],
) -> (Vec<skia_safe::Color4f>, Vec<f32>) {
    stops.iter().map(|s| (to_skia_color4f(&s.color), s.position)).unzip()
}

pub fn to_skia_color(col: &Color) -> skia_safe::Color {
    skia_safe::Color::from_argb(col.alpha(), col.red(), col.green(), col.blue())
}

/// Gamma encoded sRGB as well, see [`to_skia_color`].
pub fn to_skia_color4f(col: &Color) -> skia_safe::Color4f {
    to_skia_color(col).into()
}
