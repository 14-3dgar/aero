//! Software rasterizer for display lists: premultiplied-alpha layers for
//! opacity groups, anti-aliased rounded rectangles, blurred box shadows,
//! linear gradients and glyph coverage.
use super::*;

/// Premultiplied RGBA in 0..=255 (4 bytes/pixel, 4x smaller than f32).
type Pixel = [u8; 4];
/// Premultiplied RGBA in 0..1 for CSS filter operations.
type FPixel = [f32; 4];

#[inline(always)]
fn mul255(a: u8, b: u8) -> u8 {
    let t = u32::from(a) * u32::from(b) + 128;
    ((t + (t >> 8)) >> 8) as u8
}

#[inline(always)]
fn f32_to_u8(v: f32) -> u8 {
    (v.clamp(0., 1.) * 255. + 0.5) as i32 as u8
}

#[inline(always)]
fn src_over(dst: &mut Pixel, sr: u8, sg: u8, sb: u8, sa: u8) {
    if sa == 255 {
        *dst = [sr, sg, sb, 255];
    } else if sa > 0 {
        let inv = 255 - sa;
        dst[0] = sr.saturating_add(mul255(dst[0], inv));
        dst[1] = sg.saturating_add(mul255(dst[1], inv));
        dst[2] = sb.saturating_add(mul255(dst[2], inv));
        dst[3] = sa.saturating_add(mul255(dst[3], inv));
    }
}

/// A transform layer's matrix and the viewport clip it composites through.
type LayerTransform = ([f32; 6], Rect);

struct SavedCorner {
    x0: usize,
    y0: usize,
    x1: usize,
    y1: usize,
    cx: f32,
    cy: f32,
    rx: f32,
    ry: f32,
    /// Saved backdrop pixels (`None` when the active layer had no pixels yet, i.e. all `[0; 4]`).
    pixels: Option<Vec<Pixel>>,
}

struct RoundedClipMask {
    corners: Vec<SavedCorner>,
}

struct Layer<'a> {
    /// Lazily allocated on first paint (`None` means all transparent `[0; 4]`).
    pixels: Option<Vec<Pixel>>,
    opacity: f32,
    transform: Option<LayerTransform>,
    filters: Option<&'a [super::FilterOp]>,
    bounds: Bounds,
}

struct Canvas<'a> {
    width: usize,
    height: usize,
    layers: Vec<Layer<'a>>,
    /// Groups pushed beyond [`MAX_LAYERS`], painted straight into the innermost
    /// layer (their opacity, transform or filter is dropped).
    flattened: usize,
}

/// Most offscreen layers (opacity, transform and filter groups) open at once.
/// Each is a full-canvas f32 buffer (12.8 MB at 1000×800), so deeper groups
/// paint directly instead of nesting further.
const MAX_LAYERS: usize = 16;

/// A pixel rectangle `[x0, y0, x1, y1)`; empty when `x0 >= x1`.
#[derive(Clone, Copy)]
struct Bounds([usize; 4]);

impl Bounds {
    const EMPTY: Self = Self([usize::MAX, usize::MAX, 0, 0]);

    fn is_empty(&self) -> bool {
        self.0[0] >= self.0[2] || self.0[1] >= self.0[3]
    }

    #[inline]
    fn add(&mut self, x: usize, y: usize) {
        let b = &mut self.0;
        b[0] = b[0].min(x);
        b[1] = b[1].min(y);
        b[2] = b[2].max(x + 1);
        b[3] = b[3].max(y + 1);
    }

    fn union(&mut self, o: Bounds) {
        if !o.is_empty() {
            self.add(o.0[0], o.0[1]);
            self.add(o.0[2] - 1, o.0[3] - 1);
        }
    }

    /// Grown by `margin` pixels on each side, within a `width`×`height` canvas.
    fn grow(self, margin: usize, width: usize, height: usize) -> Self {
        if self.is_empty() {
            return self;
        }
        let b = self.0;
        Self([
            b[0].saturating_sub(margin),
            b[1].saturating_sub(margin),
            (b[2] + margin).min(width),
            (b[3] + margin).min(height),
        ])
    }
}

/// Box radius used by [`blur`] for `sigma` (0 when it doesn't blur).
fn blur_radius(sigma: f32) -> usize {
    if sigma < 0.5 {
        0
    } else {
        ((sigma * (12f32 / 3.).sqrt() - 1.) / 2.).round().max(1.) as usize
    }
}

/// How far `filters` can spread painted pixels (three box passes per blur).
fn filter_margin(filters: &[super::FilterOp]) -> usize {
    use super::FilterOp as F;
    filters
        .iter()
        .map(|f| match f {
            F::Blur(r) => 3 * blur_radius(*r) + 1,
            F::DropShadow { dx, dy, blur, .. } => {
                3 * blur_radius(blur / 2.) + 1 + dx.abs().ceil().max(dy.abs().ceil()) as usize
            }
            _ => 0,
        })
        .sum()
}

impl<'a> Canvas<'a> {
    fn new(width: usize, height: usize) -> Self {
        Self {
            width,
            height,
            layers: vec![Layer {
                pixels: Some(layer_buffer(width * height, [255; 4])),
                opacity: 1.,
                transform: None,
                filters: None,
                bounds: Bounds([0, 0, width, height]),
            }],
            flattened: 0,
        }
    }

    #[inline(always)]
    fn active_layer_mut(&mut self) -> (&mut [Pixel], &mut Bounds) {
        let len = self.width * self.height;
        let layer = self.layers.last_mut().expect("base layer");
        let pixels = layer
            .pixels
            .get_or_insert_with(|| layer_buffer(len, [0; 4]));
        (pixels, &mut layer.bounds)
    }

    /// Whether another layer may be pushed; otherwise the group is flattened.
    fn layer_room(&mut self) -> bool {
        if self.flattened > 0 || self.layers.len() > MAX_LAYERS {
            self.flattened += 1;
            return false;
        }
        true
    }

    /// Source-over with `color` at `coverage` (0..1).
    #[inline]
    fn blend(&mut self, x: usize, y: usize, color: [u8; 4], coverage: f32) {
        if color[3] == 0 || coverage <= 0. {
            return;
        }
        let a = (f32::from(color[3]) * (1. / 255.) * coverage).min(1.);
        if a <= 0. {
            return;
        }
        let width = self.width;
        let (layer, bounds) = self.active_layer_mut();
        bounds.add(x, y);
        let dst = &mut layer[y * width + x];
        let inv = 1. - a;
        dst[0] = (f32::from(color[0]) * a + f32::from(dst[0]) * inv + 0.5).min(255.) as u8;
        dst[1] = (f32::from(color[1]) * a + f32::from(dst[1]) * inv + 0.5).min(255.) as u8;
        dst[2] = (f32::from(color[2]) * a + f32::from(dst[2]) * inv + 0.5).min(255.) as u8;
        dst[3] = (a * 255. + f32::from(dst[3]) * inv + 0.5).min(255.) as u8;
    }

    /// Blits a rasterized glyph bitmap at `(left, top)` clipped to `[cx0, cy0, cx1, cy1)`
    /// using integer premultiplied blending, with a single clip calculation and bounds update.
    fn blit_glyph(
        &mut self,
        bitmap: &super::text::GlyphBitmap,
        left: i32,
        top: i32,
        color: [u8; 4],
        clip: [i32; 4],
    ) {
        let alpha = color[3];
        if alpha == 0 || bitmap.width == 0 || bitmap.height == 0 {
            return;
        }
        let cx0 = clip[0].max(0);
        let cy0 = clip[1].max(0);
        let cx1 = clip[2].min(self.width as i32);
        let cy1 = clip[3].min(self.height as i32);
        let gx0 = left.max(cx0);
        let gy0 = top.max(cy0);
        let gx1 = left.saturating_add(bitmap.width as i32).min(cx1);
        let gy1 = top.saturating_add(bitmap.height as i32).min(cy1);
        if gx0 >= gx1 || gy0 >= gy1 {
            return;
        }
        let x0 = gx0 as usize;
        let y0 = gy0 as usize;
        let x1 = gx1 as usize;
        let y1 = gy1 as usize;
        let src_x0 = (gx0 - left) as usize;
        let src_y0 = (gy0 - top) as usize;
        let copy_w = x1 - x0;
        let copy_h = y1 - y0;
        let bw = bitmap.width;
        let cw = self.width;
        let (layer, bounds) = self.active_layer_mut();
        bounds.add(x0, y0);
        bounds.add(x1 - 1, y1 - 1);

        if let Some(pixels) = &bitmap.color {
            // Color glyphs keep their premultiplied colors; text alpha fades them.
            if alpha == 255 {
                for row in 0..copy_h {
                    let src_start = ((src_y0 + row) * bw + src_x0) * 4;
                    let src_row = &pixels[src_start..src_start + copy_w * 4];
                    let dst_row = &mut layer[(y0 + row) * cw + x0..][..copy_w];
                    for (dst, p) in dst_row.iter_mut().zip(src_row.chunks_exact(4)) {
                        src_over(dst, p[0], p[1], p[2], p[3]);
                    }
                }
            } else {
                for row in 0..copy_h {
                    let src_start = ((src_y0 + row) * bw + src_x0) * 4;
                    let src_row = &pixels[src_start..src_start + copy_w * 4];
                    let dst_row = &mut layer[(y0 + row) * cw + x0..][..copy_w];
                    for (dst, p) in dst_row.iter_mut().zip(src_row.chunks_exact(4)) {
                        let sa = mul255(p[3], alpha);
                        if sa != 0 {
                            src_over(
                                dst,
                                mul255(p[0], alpha),
                                mul255(p[1], alpha),
                                mul255(p[2], alpha),
                                sa,
                            );
                        }
                    }
                }
            }
            return;
        }

        let [cr, cg, cb, _] = color;
        let (cr32, cg32, cb32) = (u32::from(cr), u32::from(cg), u32::from(cb));
        if alpha == 255 {
            let opaque = [cr, cg, cb, 255];
            for row in 0..copy_h {
                let src_row = &bitmap.coverage[(src_y0 + row) * bw + src_x0..][..copy_w];
                let dst_row = &mut layer[(y0 + row) * cw + x0..][..copy_w];
                for (dst, &cov) in dst_row.iter_mut().zip(src_row) {
                    if cov == 0 {
                        continue;
                    }
                    if cov == 255 {
                        *dst = opaque;
                        continue;
                    }
                    let c = u32::from(cov);
                    let inv = 255 - c;
                    let r = cr32 * c + u32::from(dst[0]) * inv + 128;
                    let g = cg32 * c + u32::from(dst[1]) * inv + 128;
                    let b = cb32 * c + u32::from(dst[2]) * inv + 128;
                    dst[0] = ((r + (r >> 8)) >> 8) as u8;
                    dst[1] = ((g + (g >> 8)) >> 8) as u8;
                    dst[2] = ((b + (b >> 8)) >> 8) as u8;
                    if dst[3] < 255 {
                        let a = 255 * c + u32::from(dst[3]) * inv + 128;
                        dst[3] = ((a + (a >> 8)) >> 8) as u8;
                    }
                }
            }
        } else {
            for row in 0..copy_h {
                let src_row = &bitmap.coverage[(src_y0 + row) * bw + src_x0..][..copy_w];
                let dst_row = &mut layer[(y0 + row) * cw + x0..][..copy_w];
                for (dst, &cov) in dst_row.iter_mut().zip(src_row) {
                    if cov == 0 {
                        continue;
                    }
                    let sa = u32::from(mul255(alpha, cov));
                    if sa == 0 {
                        continue;
                    }
                    let inv = 255 - sa;
                    let r = cr32 * sa + u32::from(dst[0]) * inv + 128;
                    let g = cg32 * sa + u32::from(dst[1]) * inv + 128;
                    let b = cb32 * sa + u32::from(dst[2]) * inv + 128;
                    dst[0] = ((r + (r >> 8)) >> 8) as u8;
                    dst[1] = ((g + (g >> 8)) >> 8) as u8;
                    dst[2] = ((b + (b >> 8)) >> 8) as u8;
                    if dst[3] < 255 {
                        let a = 255 * sa + u32::from(dst[3]) * inv + 128;
                        dst[3] = ((a + (a >> 8)) >> 8) as u8;
                    }
                }
            }
        }
    }

    /// Source-over of `color` on the pixels `[x0, x1) × [y0, y1)` (clamped to the
    /// canvas): the same arithmetic as [`Self::blend`] at full coverage, with the
    /// layer lookup and bounds update done once instead of per pixel.
    fn fill_rect(&mut self, x0: usize, y0: usize, x1: usize, y1: usize, color: [u8; 4]) {
        let (x1, y1) = (x1.min(self.width), y1.min(self.height));
        let sa = color[3];
        if sa == 0 || x0 >= x1 || y0 >= y1 {
            return;
        }
        let width = self.width;
        let (layer, bounds) = self.active_layer_mut();
        bounds.add(x0, y0);
        bounds.add(x1 - 1, y1 - 1);
        if sa == 255 {
            // Opaque: the result is the color itself.
            for y in y0..y1 {
                layer[y * width + x0..y * width + x1].fill(color);
            }
            return;
        }
        let sr = mul255(color[0], sa);
        let sg = mul255(color[1], sa);
        let sb = mul255(color[2], sa);
        let inv = 255 - sa;
        for y in y0..y1 {
            for dst in &mut layer[y * width + x0..y * width + x1] {
                dst[0] = sr.saturating_add(mul255(dst[0], inv));
                dst[1] = sg.saturating_add(mul255(dst[1], inv));
                dst[2] = sb.saturating_add(mul255(dst[2], inv));
                dst[3] = sa.saturating_add(mul255(dst[3], inv));
            }
        }
    }

    fn push_layer(&mut self, opacity: f32) {
        if !self.layer_room() {
            return;
        }
        self.layers.push(Layer {
            pixels: None,
            opacity,
            transform: None,
            filters: None,
            bounds: Bounds::EMPTY,
        });
    }

    /// Opens a layer composited through `matrix` within `clip` (viewport
    /// coordinates); false when out of layers (the content is then drawn
    /// untransformed).
    fn push_transform(&mut self, matrix: [f32; 6], clip: Rect) -> bool {
        if !self.layer_room() {
            return false;
        }
        self.layers.push(Layer {
            pixels: None,
            opacity: 1.,
            transform: Some((matrix, clip)),
            filters: None,
            bounds: Bounds::EMPTY,
        });
        true
    }

    fn push_filter(&mut self, filters: &'a [super::FilterOp]) {
        if !self.layer_room() {
            return;
        }
        self.layers.push(Layer {
            pixels: None,
            opacity: 1.,
            transform: None,
            filters: Some(filters),
            bounds: Bounds::EMPTY,
        });
    }

    fn pop_layer(&mut self) {
        if self.flattened > 0 {
            self.flattened -= 1;
            return;
        }
        if self.layers.len() < 2 {
            return;
        }
        let layer = self.layers.pop().expect("checked length");
        let Some(mut pixels) = layer.pixels else {
            return;
        };
        if !layer.bounds.is_empty() {
            // Zero what was painted (and filtered), so the buffer goes back
            // clear without touching the rest of it.
            let [x0, y0, x1, y1] = self
                .composite(
                    &mut pixels,
                    layer.opacity,
                    layer.transform,
                    layer.filters,
                    layer.bounds,
                )
                .0;
            for y in y0..y1 {
                pixels[y * self.width + x0..y * self.width + x1].fill([0; 4]);
            }
        }
        recycle_layer(pixels, true);
    }

    /// Saves backdrop pixels inside the four corner boxes of a rounded clip so
    /// [`restore_rounded_corners`] can mask children without an offscreen layer.
    fn save_rounded_corners(
        &self,
        r: Rect,
        radii: [(f32, f32); 4],
        clip: Rect,
    ) -> RoundedClipMask {
        let mut f = 1.0f32;
        let sum_top = radii[0].0 + radii[1].0;
        if sum_top > r.width && sum_top > 0. {
            f = f.min(r.width / sum_top);
        }
        let sum_bot = radii[3].0 + radii[2].0;
        if sum_bot > r.width && sum_bot > 0. {
            f = f.min(r.width / sum_bot);
        }
        let sum_left = radii[0].1 + radii[3].1;
        if sum_left > r.height && sum_left > 0. {
            f = f.min(r.height / sum_left);
        }
        let sum_right = radii[1].1 + radii[2].1;
        if sum_right > r.height && sum_right > 0. {
            f = f.min(r.height / sum_right);
        }
        let radii = radii.map(|(rx, ry)| (rx * f, ry * f));

        let clip_x0 = (clip.x.floor().max(0.) as usize).min(self.width);
        let clip_y0 = (clip.y.floor().max(0.) as usize).min(self.height);
        let clip_x1 = ((clip.x + clip.width).ceil().max(0.) as usize).min(self.width);
        let clip_y1 = ((clip.y + clip.height).ceil().max(0.) as usize).min(self.height);
        let (left, top, right, bottom) = (r.x, r.y, r.x + r.width, r.y + r.height);

        let lt = |s: f32| ((s - 0.5).ceil().max(0.) as usize).min(self.width);
        let gt = |s: f32| ((s + 0.5).floor().max(0.) as usize).min(self.width);
        let lt_y = |s: f32| ((s - 0.5).ceil().max(0.) as usize).min(self.height);
        let gt_y = |s: f32| ((s + 0.5).floor().max(0.) as usize).min(self.height);

        let specs = [
            // TL: px < left + rx0, py < top + ry0
            (
                radii[0],
                left + radii[0].0,
                top + radii[0].1,
                clip_x0,
                clip_y0,
                lt(left + radii[0].0).min(clip_x1),
                lt_y(top + radii[0].1).min(clip_y1),
            ),
            // TR: px > right - rx1, py < top + ry1
            (
                radii[1],
                right - radii[1].0,
                top + radii[1].1,
                gt(right - radii[1].0).max(clip_x0),
                clip_y0,
                clip_x1,
                lt_y(top + radii[1].1).min(clip_y1),
            ),
            // BR: px > right - rx2, py > bottom - ry2
            (
                radii[2],
                right - radii[2].0,
                bottom - radii[2].1,
                gt(right - radii[2].0).max(clip_x0),
                gt_y(bottom - radii[2].1).max(clip_y0),
                clip_x1,
                clip_y1,
            ),
            // BL: px < left + rx3, py > bottom - ry3
            (
                radii[3],
                left + radii[3].0,
                bottom - radii[3].1,
                clip_x0,
                gt_y(bottom - radii[3].1).max(clip_y0),
                lt(left + radii[3].0).min(clip_x1),
                clip_y1,
            ),
        ];

        let src = self.layers.last().expect("base layer").pixels.as_deref();
        let mut corners = Vec::new();
        for ((rx, ry), cx, cy, x0, y0, x1, y1) in specs {
            if rx <= 0. || ry <= 0. || x0 >= x1 || y0 >= y1 {
                continue;
            }
            let pixels = src.map(|src| {
                let mut pixels = Vec::with_capacity((x1 - x0) * (y1 - y0));
                for y in y0..y1 {
                    let row = y * self.width;
                    pixels.extend_from_slice(&src[row + x0..row + x1]);
                }
                pixels
            });
            corners.push(SavedCorner {
                x0,
                y0,
                x1,
                y1,
                cx,
                cy,
                rx,
                ry,
                pixels,
            });
        }
        RoundedClipMask { corners }
    }

    /// Masks painted child pixels in each saved corner box against the corner ellipse
    /// and restores the saved backdrop outside it.
    fn restore_rounded_corners(&mut self, mask: RoundedClipMask) {
        let Some(dst) = self
            .layers
            .last_mut()
            .expect("base layer")
            .pixels
            .as_deref_mut()
        else {
            return;
        };
        for corner in mask.corners {
            let min_r = corner.rx.min(corner.ry);
            let mut idx = 0;
            for y in corner.y0..corner.y1 {
                let py = y as f32 + 0.5;
                let dy = (py - corner.cy) / corner.ry;
                let dy2 = dy * dy;
                let row = y * self.width;
                for x in corner.x0..corner.x1 {
                    let saved = corner
                        .pixels
                        .as_ref()
                        .map_or([0; 4], |pixels| pixels[idx]);
                    idx += 1;
                    let px = x as f32 + 0.5;
                    let dx = (px - corner.cx) / corner.rx;
                    let d = (dx * dx + dy2).sqrt();
                    let distance = (d - 1.) * min_r;
                    let c = (0.5 - distance).clamp(0., 1.);
                    if c < 1. {
                        let p = &mut dst[row + x];
                        if c <= 0. {
                            *p = saved;
                        } else {
                            let cu = f32_to_u8(c);
                            let inv = 255 - cu;
                            for ch in 0..4 {
                                p[ch] = mul255(p[ch], cu).saturating_add(mul255(saved[ch], inv));
                            }
                        }
                    }
                }
            }
        }
    }

    /// Composites a popped layer, painted within `bounds`, onto the one
    /// below. Returns the area of `layer` it changed or read (`bounds`, grown
    /// by how far filters spread).
    fn composite(
        &mut self,
        layer: &mut [Pixel],
        opacity: f32,
        matrix: Option<LayerTransform>,
        filters: Option<&[super::FilterOp]>,
        mut bounds: Bounds,
    ) -> Bounds {
        let w = self.width;
        let op_u8 = f32_to_u8(opacity);
        if let Some(filters) = filters {
            let orig_bounds = bounds;
            // Filter only the painted area plus how far the filters can spread it.
            bounds = bounds.grow(filter_margin(filters), w, self.height);
            let [x0, y0, x1, y1] = bounds.0;
            let (rw, rh) = (x1 - x0, y1 - y0);
            const INV255: f32 = 1. / 255.;
            let mut region: Vec<FPixel> = Vec::with_capacity(rw * rh);
            for y in y0..y1 {
                for p in &layer[y * w + x0..y * w + x1] {
                    region.push([
                        f32::from(p[0]) * INV255,
                        f32::from(p[1]) * INV255,
                        f32::from(p[2]) * INV255,
                        f32::from(p[3]) * INV255,
                    ]);
                }
            }
            apply_filters(&mut region, rw, rh, filters);
            if matrix.is_none() {
                let (below, dst_bounds) = self.active_layer_mut();
                dst_bounds.union(bounds);
                for (row_idx, y) in (y0..y1).enumerate() {
                    let row = y * w;
                    let src_row = &region[row_idx * rw..(row_idx + 1) * rw];
                    for (dst, src) in below[row + x0..row + x1].iter_mut().zip(src_row) {
                        let a = src[3] * opacity;
                        if a <= 0. {
                            continue;
                        }
                        let sr = f32_to_u8(src[0] * opacity);
                        let sg = f32_to_u8(src[1] * opacity);
                        let sb = f32_to_u8(src[2] * opacity);
                        let sa = f32_to_u8(a);
                        src_over(dst, sr, sg, sb, sa);
                    }
                }
                return orig_bounds;
            }
            for (row, y) in (y0..y1).enumerate() {
                let dst_row = &mut layer[y * w + x0..y * w + x1];
                let src_row = &region[row * rw..(row + 1) * rw];
                for (dst, src) in dst_row.iter_mut().zip(src_row) {
                    *dst = [
                        f32_to_u8(src[0]),
                        f32_to_u8(src[1]),
                        f32_to_u8(src[2]),
                        f32_to_u8(src[3]),
                    ];
                }
            }
        }
        if let Some((m, clip)) = matrix {
            self.composite_transformed(layer, bounds, m, clip);
            return bounds;
        }
        if op_u8 == 0 {
            return bounds;
        }
        let [x0, y0, x1, y1] = bounds.0;
        let (below, dst_bounds) = self.active_layer_mut();
        dst_bounds.union(bounds);
        if op_u8 == 255 {
            for y in y0..y1 {
                let row = y * w;
                for (dst, src) in below[row + x0..row + x1]
                    .iter_mut()
                    .zip(&layer[row + x0..row + x1])
                {
                    src_over(dst, src[0], src[1], src[2], src[3]);
                }
            }
        } else {
            // 8-bit fixed-point opacity in 0..=256 so 0.5 is exact (128/256).
            let op = (opacity.clamp(0., 1.) * 256. + 0.5) as u32;
            for y in y0..y1 {
                let row = y * w;
                for (dst, src) in below[row + x0..row + x1]
                    .iter_mut()
                    .zip(&layer[row + x0..row + x1])
                {
                    if src[3] == 0 {
                        continue;
                    }
                    let sa = (u32::from(src[3]) * op + 128) >> 8;
                    let inv = 256 - sa;
                    let sr = (u32::from(src[0]) * op + 128) >> 8;
                    let sg = (u32::from(src[1]) * op + 128) >> 8;
                    let sb = (u32::from(src[2]) * op + 128) >> 8;
                    dst[0] = (sr + ((u32::from(dst[0]) * inv + 128) >> 8)).min(255) as u8;
                    dst[1] = (sg + ((u32::from(dst[1]) * inv + 128) >> 8)).min(255) as u8;
                    dst[2] = (sb + ((u32::from(dst[2]) * inv + 128) >> 8)).min(255) as u8;
                    dst[3] = (sa + ((u32::from(dst[3]) * inv + 128) >> 8)).min(255) as u8;
                }
            }
        }
        bounds
    }

    /// Composites `layer` through `m` by inverse mapping with bilinear
    /// sampling, within `clip`.
    fn composite_transformed(&mut self, layer: &[Pixel], bounds: Bounds, m: [f32; 6], clip: Rect) {
        let det = m[0] * m[3] - m[1] * m[2];
        if det.abs() < 1e-6 {
            return;
        }
        let (w, h) = (self.width, self.height);
        // Bounds of the layer's painted pixels, mapped forward to find the destination area.
        let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0, 0);
        let [bx0, by0, bx1, by1] = bounds.0;
        for y in by0..by1 {
            for x in bx0..bx1 {
                if layer[y * w + x][3] > 0 {
                    x0 = x0.min(x);
                    y0 = y0.min(y);
                    x1 = x1.max(x + 1);
                    y1 = y1.max(y + 1);
                }
            }
        }
        if x0 >= x1 {
            return;
        }
        let map = |x: f32, y: f32| (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5]);
        let corners = [
            map(x0 as f32, y0 as f32),
            map(x1 as f32, y0 as f32),
            map(x0 as f32, y1 as f32),
            map(x1 as f32, y1 as f32),
        ];
        let min_x = corners
            .iter()
            .map(|c| c.0)
            .fold(f32::INFINITY, f32::min)
            .floor()
            .max(0.) as usize;
        let max_x = (corners
            .iter()
            .map(|c| c.0)
            .fold(f32::NEG_INFINITY, f32::max)
            .ceil()
            .max(0.) as usize)
            .min(w);
        let min_y = corners
            .iter()
            .map(|c| c.1)
            .fold(f32::INFINITY, f32::min)
            .floor()
            .max(0.) as usize;
        let max_y = (corners
            .iter()
            .map(|c| c.1)
            .fold(f32::NEG_INFINITY, f32::max)
            .ceil()
            .max(0.) as usize)
            .min(h);
        let (min_x, max_x) = (
            min_x.max(clip.x.round().max(0.) as usize),
            max_x.min((clip.x + clip.width).round().max(0.) as usize),
        );
        let (min_y, max_y) = (
            min_y.max(clip.y.round().max(0.) as usize),
            max_y.min((clip.y + clip.height).round().max(0.) as usize),
        );
        let inv = [m[3] / det, -m[1] / det, -m[2] / det, m[0] / det];
        let sample = |x: i64, y: i64| -> Pixel {
            if x < 0 || y < 0 || x >= w as i64 || y >= h as i64 {
                [0; 4]
            } else {
                layer[y as usize * w + x as usize]
            }
        };
        if min_x >= max_x || min_y >= max_y {
            return;
        }
        let (below, target) = self.active_layer_mut();
        target.add(min_x, min_y);
        target.add(max_x - 1, max_y - 1);
        for y in min_y..max_y {
            for x in min_x..max_x {
                let (px, py) = (x as f32 + 0.5 - m[4], y as f32 + 0.5 - m[5]);
                let (sx, sy) = (
                    inv[0] * px + inv[2] * py - 0.5,
                    inv[1] * px + inv[3] * py - 0.5,
                );
                let (ix, iy) = (sx.floor() as i64, sy.floor() as i64);
                let (fx, fy) = (sx - sx.floor(), sy - sy.floor());
                let mut src = [0f32; 4];
                for (p, wgt) in [
                    (sample(ix, iy), (1. - fx) * (1. - fy)),
                    (sample(ix + 1, iy), fx * (1. - fy)),
                    (sample(ix, iy + 1), (1. - fx) * fy),
                    (sample(ix + 1, iy + 1), fx * fy),
                ] {
                    for k in 0..4 {
                        src[k] += f32::from(p[k]) * wgt;
                    }
                }
                let sa = (src[3] + 0.5).clamp(0., 255.) as u8;
                if sa == 0 {
                    continue;
                }
                let dst = &mut below[y * w + x];
                src_over(
                    dst,
                    (src[0] + 0.5).clamp(0., 255.) as u8,
                    (src[1] + 0.5).clamp(0., 255.) as u8,
                    (src[2] + 0.5).clamp(0., 255.) as u8,
                    sa,
                );
            }
        }
    }

    fn into_image(mut self) -> RgbaImage {
        while self.layers.len() > 1 {
            self.pop_layer();
        }
        let base = self
            .layers
            .pop()
            .expect("base layer")
            .pixels
            .expect("base layer pixels");
        // Base layer starts opaque ([255; 4]) and src_over preserves alpha=255.
        let mut raw = vec![0u8; self.width * self.height * 4];
        raw.copy_from_slice(base.as_flattened());
        recycle_layer(base, false);
        RgbaImage::from_raw(self.width as u32, self.height as u32, raw).expect("exact dimensions")
    }
}

thread_local! {
    /// Layer buffers of finished rasterizations on this thread, reused by the
    /// next ones: a fresh viewport-sized buffer costs page faults and zeroing
    /// on every frame.
    /// Each is kept with whether it is all zeros (transparent).
    static LAYER_BUFFERS: std::cell::RefCell<Vec<(Vec<Pixel>, bool)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// A layer of `len` pixels set to `fill`. Transparent layers reuse a
/// buffer that is already clear when there is one: groups are pushed for
/// every opacity, transform and filter, and clearing a whole canvas-sized
/// buffer each time cost most of the raster time of pages with many.
fn layer_buffer(len: usize, fill: Pixel) -> Vec<Pixel> {
    let transparent = fill == [0; 4];
    let (mut buffer, clean) = LAYER_BUFFERS
        .with_borrow_mut(|buffers| {
            let at = buffers
                .iter()
                .rposition(|(_, clean)| *clean == transparent)
                .unwrap_or(buffers.len().saturating_sub(1));
            (at < buffers.len()).then(|| buffers.swap_remove(at))
        })
        .unwrap_or_default();
    if !(clean && transparent) {
        buffer.clear();
    }
    // A clear buffer stays clear when shortened, and grows with `fill`.
    buffer.resize(len, fill);
    buffer
}

/// Returns a layer's buffer for reuse (a few are kept); `clean` when every
/// pixel is zero.
fn recycle_layer(buffer: Vec<Pixel>, clean: bool) {
    LAYER_BUFFERS.with_borrow_mut(|buffers| {
        if buffers.len() < 4 {
            buffers.push((buffer, clean));
        }
    });
}

/// Pixel bounds of `r` intersected with `clip`.
fn pixel_bounds(r: Rect, clip: Rect) -> (usize, usize, usize, usize) {
    let c = clip.intersect(r);
    if c.width <= 0. || c.height <= 0. {
        return (0, 0, 0, 0);
    }
    let x0 = c.x.floor().max(0.) as usize;
    let y0 = c.y.floor().max(0.) as usize;
    let x1 = (c.x + c.width).ceil().max(0.) as usize;
    let y1 = (c.y + c.height).ceil().max(0.) as usize;
    (x0, y0, x1, y1)
}

/// Applies CSS filter operations to a premultiplied layer (Filter Effects §6/§8).
fn apply_filters(layer: &mut Vec<FPixel>, width: usize, height: usize, filters: &[super::FilterOp]) {
    use super::FilterOp as F;
    // Color-matrix style operations on unpremultiplied color.
    let map_color = |layer: &mut Vec<FPixel>, f: &dyn Fn([f32; 3]) -> [f32; 3]| {
        for p in layer.iter_mut() {
            let a = p[3];
            if a <= 0. {
                continue;
            }
            let c = f([p[0] / a, p[1] / a, p[2] / a]);
            for i in 0..3 {
                p[i] = c[i].clamp(0., 1.) * a;
            }
        }
    };
    let matrix = |m: [f32; 9]| {
        move |c: [f32; 3]| {
            [
                m[0] * c[0] + m[1] * c[1] + m[2] * c[2],
                m[3] * c[0] + m[4] * c[1] + m[5] * c[2],
                m[6] * c[0] + m[7] * c[1] + m[8] * c[2],
            ]
        }
    };
    for op in filters {
        match *op {
            F::Brightness(k) => map_color(layer, &|c| [c[0] * k, c[1] * k, c[2] * k]),
            F::Contrast(k) => map_color(layer, &|c| c.map(|v| (v - 0.5) * k + 0.5)),
            F::Invert(k) => map_color(layer, &|c| c.map(|v| v * (1. - k) + (1. - v) * k)),
            F::Grayscale(k) => {
                let k = 1. - k;
                map_color(
                    layer,
                    &matrix([
                        0.2126 + 0.7874 * k,
                        0.7152 - 0.7152 * k,
                        0.0722 - 0.0722 * k,
                        0.2126 - 0.2126 * k,
                        0.7152 + 0.2848 * k,
                        0.0722 - 0.0722 * k,
                        0.2126 - 0.2126 * k,
                        0.7152 - 0.7152 * k,
                        0.0722 + 0.9278 * k,
                    ]),
                )
            }
            F::Sepia(k) => {
                let k = 1. - k;
                map_color(
                    layer,
                    &matrix([
                        0.393 + 0.607 * k,
                        0.769 - 0.769 * k,
                        0.189 - 0.189 * k,
                        0.349 - 0.349 * k,
                        0.686 + 0.314 * k,
                        0.168 - 0.168 * k,
                        0.272 - 0.272 * k,
                        0.534 - 0.534 * k,
                        0.131 + 0.869 * k,
                    ]),
                )
            }
            F::Saturate(s) => map_color(
                layer,
                &matrix([
                    0.213 + 0.787 * s,
                    0.715 - 0.715 * s,
                    0.072 - 0.072 * s,
                    0.213 - 0.213 * s,
                    0.715 + 0.285 * s,
                    0.072 - 0.072 * s,
                    0.213 - 0.213 * s,
                    0.715 - 0.715 * s,
                    0.072 + 0.928 * s,
                ]),
            ),
            F::HueRotate(deg) => {
                let (sin, cos) = deg.to_radians().sin_cos();
                map_color(
                    layer,
                    &matrix([
                        0.213 + cos * 0.787 - sin * 0.213,
                        0.715 - cos * 0.715 - sin * 0.715,
                        0.072 - cos * 0.072 + sin * 0.928,
                        0.213 - cos * 0.213 + sin * 0.143,
                        0.715 + cos * 0.285 + sin * 0.140,
                        0.072 - cos * 0.072 - sin * 0.283,
                        0.213 - cos * 0.213 - sin * 0.787,
                        0.715 - cos * 0.715 + sin * 0.715,
                        0.072 + cos * 0.928 + sin * 0.072,
                    ]),
                )
            }
            F::Opacity(k) => {
                for p in layer.iter_mut() {
                    for v in p.iter_mut() {
                        *v *= k;
                    }
                }
            }
            F::Blur(radius) => {
                blur_rgba(layer, width, height, radius);
            }
            F::DropShadow {
                dx,
                dy,
                blur: radius,
                color,
            } => {
                let mut alpha: Vec<f32> = layer.iter().map(|p| p[3]).collect();
                blur(&mut alpha, width, height, radius / 2.);
                let (ox, oy) = (dx.round() as i64, dy.round() as i64);
                let ca = f32::from(color[3]) / 255.;
                let rgb = [color[0], color[1], color[2]].map(|v| f32::from(v) / 255.);
                let source = layer.clone();
                for y in 0..height as i64 {
                    for x in 0..width as i64 {
                        let (sx, sy) = (x - ox, y - oy);
                        if sx < 0 || sy < 0 || sx >= width as i64 || sy >= height as i64 {
                            continue;
                        }
                        let sa = alpha[sy as usize * width + sx as usize] * ca;
                        if sa <= 0. {
                            continue;
                        }
                        // Shadow goes beneath the content: content over shadow.
                        let content = source[y as usize * width + x as usize];
                        let out = &mut layer[y as usize * width + x as usize];
                        for i in 0..3 {
                            out[i] = content[i] + rgb[i] * sa * (1. - content[3]);
                        }
                        out[3] = content[3] + sa * (1. - content[3]);
                    }
                }
            }
        }
    }
}

/// CSS radius scaling so adjacent radii never overlap (CSS Backgrounds §5.5).
pub(super) fn fit_radii(rect: Rect, radii: [(f32, f32); 4]) -> [(f32, f32); 4] {
    let sum = |a: f32, b: f32, side: f32| {
        if a + b > side && a + b > 0. {
            side / (a + b)
        } else {
            1.
        }
    };
    let f = sum(radii[0].0, radii[1].0, rect.width)
        .min(sum(radii[3].0, radii[2].0, rect.width))
        .min(sum(radii[0].1, radii[3].1, rect.height))
        .min(sum(radii[1].1, radii[2].1, rect.height));
    radii.map(|(h, v)| ((h * f).max(0.), (v * f).max(0.)))
}

/// Anti-aliased coverage of the pixel centred at (px, py) by a rounded rectangle.
fn rrect_coverage(px: f32, py: f32, r: Rect, radii: &[(f32, f32); 4]) -> f32 {
    let (left, top, right, bottom) = (r.x, r.y, r.x + r.width, r.y + r.height);
    let edge = (px - left).min(right - px).min(py - top).min(bottom - py);
    let mut coverage = (edge + 0.5).clamp(0., 1.);
    if coverage == 0. {
        return 0.;
    }
    let corners = [
        (
            left + radii[0].0,
            top + radii[0].1,
            radii[0],
            px < left + radii[0].0 && py < top + radii[0].1,
        ),
        (
            right - radii[1].0,
            top + radii[1].1,
            radii[1],
            px > right - radii[1].0 && py < top + radii[1].1,
        ),
        (
            right - radii[2].0,
            bottom - radii[2].1,
            radii[2],
            px > right - radii[2].0 && py > bottom - radii[2].1,
        ),
        (
            left + radii[3].0,
            bottom - radii[3].1,
            radii[3],
            px < left + radii[3].0 && py > bottom - radii[3].1,
        ),
    ];
    for (cx, cy, (rx, ry), inside) in corners {
        if inside && rx > 0. && ry > 0. {
            let dx = (px - cx) / rx;
            let dy = (py - cy) / ry;
            let d = (dx * dx + dy * dy).sqrt();
            // Approximate the distance to the ellipse in pixels.
            let distance = (d - 1.) * rx.min(ry);
            coverage = coverage.min((0.5 - distance).clamp(0., 1.));
        }
    }
    coverage
}

/// The pixels `[start, end)` of row `y` that `rrect_coverage` covers fully:
/// inside the edges by half a pixel and outside the corner ellipses' boxes.
/// Painting skips the coverage computation there.
fn full_span(y: usize, r: Rect, radii: &[(f32, f32); 4]) -> (usize, usize) {
    let py = y as f32 + 0.5;
    let (left, top, right, bottom) = (r.x, r.y, r.x + r.width, r.y + r.height);
    if py - top < 0.5 || bottom - py < 0.5 {
        return (0, 0);
    }
    let corner = |(rx, ry): (f32, f32), inside: bool| {
        if inside && rx > 0. && ry > 0. { rx } else { 0. }
    };
    let inset_left =
        corner(radii[0], py < top + radii[0].1).max(corner(radii[3], py > bottom - radii[3].1));
    let inset_right =
        corner(radii[1], py < top + radii[1].1).max(corner(radii[2], py > bottom - radii[2].1));
    let start = left.ceil().max((left + inset_left - 0.5).ceil()).max(0.);
    let end = right
        .floor()
        .min((right - inset_right - 0.5).floor() + 1.)
        .max(0.);
    (start as usize, end as usize)
}

/// `full_span` limited to the columns `[x0, x1)`; empty spans start at `x1`.
fn full_span_within(
    y: usize,
    r: Rect,
    radii: &[(f32, f32); 4],
    x0: usize,
    x1: usize,
) -> (usize, usize) {
    let x0 = x0.min(x1);
    let (start, end) = full_span(y, r, radii);
    let (start, end) = (start.clamp(x0, x1), end.clamp(x0, x1));
    if start < end { (start, end) } else { (x1, x1) }
}

fn fill_rrect(canvas: &mut Canvas, r: Rect, radii: [(f32, f32); 4], color: [u8; 4], clip: Rect) {
    if color[3] == 0 {
        return;
    }
    let (x0, y0, x1, y1) = pixel_bounds(r, clip);
    let x1 = x1.min(canvas.width);
    let y1 = y1.min(canvas.height);
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let radii = fit_radii(r, radii);
    for y in y0..y1 {
        let (start, end) = full_span_within(y, r, &radii, x0, x1);
        for x in (x0..start).chain(end..x1) {
            let c = rrect_coverage(x as f32 + 0.5, y as f32 + 0.5, r, &radii);
            canvas.blend(x, y, color, c);
        }
        canvas.fill_rect(start, y, end, y + 1, color);
    }
}

/// Fills the convex quadrilateral `points` (relative to `r`'s origin, any
/// winding), anti-aliased by 4×4 supersampling where an edge crosses a pixel.
fn fill_quad(canvas: &mut Canvas, r: Rect, points: [(f32, f32); 4], color: [u8; 4], clip: Rect) {
    if color[3] == 0 {
        return;
    }
    let (x0, y0, x1, y1) = pixel_bounds(r, clip);
    let x1 = x1.min(canvas.width);
    let y1 = y1.min(canvas.height);
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let p = points.map(|(x, y)| (r.x + x, r.y + y));
    // Signed area: edges face inward for a positive orientation.
    let area: f32 = (0..4)
        .map(|i| {
            let (a, b) = (p[i], p[(i + 1) % 4]);
            a.0 * b.1 - b.0 * a.1
        })
        .sum();
    if area.abs() < 1e-3 {
        return;
    }
    let sign = area.signum();
    // Each edge as a normalized line: distance = nx * x + ny * y + c (> 0 inside).
    let mut edges = Vec::with_capacity(4);
    for i in 0..4 {
        let (a, b) = (p[i], p[(i + 1) % 4]);
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let len = (dx * dx + dy * dy).sqrt();
        if len < 1e-4 {
            continue;
        }
        let (nx, ny) = (-dy * sign / len, dx * sign / len);
        edges.push((nx, ny, -(nx * a.0 + ny * a.1)));
    }
    for y in y0..y1 {
        for x in x0..x1 {
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            let distance = edges
                .iter()
                .map(|(nx, ny, c)| nx * px + ny * py + c)
                .fold(f32::INFINITY, f32::min);
            let coverage = if distance >= 0.71 {
                1.
            } else if distance <= -0.71 {
                0.
            } else {
                let mut hits = 0;
                for sy in 0..4 {
                    for sx in 0..4 {
                        let (qx, qy) = (
                            x as f32 + (sx as f32 + 0.5) / 4.,
                            y as f32 + (sy as f32 + 0.5) / 4.,
                        );
                        if edges.iter().all(|(nx, ny, c)| nx * qx + ny * qy + c >= 0.) {
                            hits += 1;
                        }
                    }
                }
                hits as f32 / 16.
            };
            if coverage > 0. {
                canvas.blend(x, y, color, coverage);
            }
        }
    }
}

fn fill_ring(
    canvas: &mut Canvas,
    outer: Rect,
    outer_radii: [(f32, f32); 4],
    inner: Rect,
    inner_radii: [(f32, f32); 4],
    color: [u8; 4],
    clip: Rect,
) {
    if color[3] == 0 {
        return;
    }
    let (x0, y0, x1, y1) = pixel_bounds(outer, clip);
    let x1 = x1.min(canvas.width);
    let y1 = y1.min(canvas.height);
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let outer_radii = fit_radii(outer, outer_radii);
    let inner_radii = fit_radii(inner, inner_radii);
    for y in y0..y1 {
        // Where the inner shape covers fully, the ring covers nothing.
        let (start, end) = full_span_within(y, inner, &inner_radii, x0, x1);
        for x in (x0..start).chain(end..x1) {
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            let c = rrect_coverage(px, py, outer, &outer_radii)
                - rrect_coverage(px, py, inner, &inner_radii);
            canvas.blend(x, y, color, c.max(0.));
        }
    }
}

/// Three box-blur passes on RGBA pixels directly (4-wide SIMD, single temp buffer).
fn blur_rgba(pixels: &mut [FPixel], width: usize, height: usize, sigma: f32) {
    let radius = blur_radius(sigma);
    if radius == 0 || width == 0 || height == 0 {
        return;
    }
    let mut tmp = vec![[0f32; 4]; pixels.len()];
    let inv = 1.0 / (2 * radius + 1) as f32;
    let mut sums = vec![[0f32; 4]; width];
    for _ in 0..3 {
        for y in 0..height {
            box_blur_line_rgba(
                &pixels[y * width..(y + 1) * width],
                &mut tmp[y * width..(y + 1) * width],
                radius,
                inv,
            );
        }
        box_blur_columns_rgba(&tmp, pixels, width, height, radius, inv, &mut sums);
    }
}

fn box_blur_line_rgba(src: &[FPixel], dst: &mut [FPixel], radius: usize, inv: f32) {
    let n = src.len();
    let mut sum = [0f32; 4];
    for p in src.iter().take(radius + 1) {
        for c in 0..4 {
            sum[c] += p[c];
        }
    }
    if n > 2 * radius + 1 {
        for i in 0..radius {
            dst[i] = [sum[0] * inv, sum[1] * inv, sum[2] * inv, sum[3] * inv];
            let add = src[i + radius + 1];
            for c in 0..4 {
                sum[c] += add[c];
            }
        }
        for i in radius..n - radius - 1 {
            dst[i] = [sum[0] * inv, sum[1] * inv, sum[2] * inv, sum[3] * inv];
            let add = src[i + radius + 1];
            let sub = src[i - radius];
            for c in 0..4 {
                sum[c] += add[c] - sub[c];
            }
        }
        for i in n - radius - 1..n {
            dst[i] = [sum[0] * inv, sum[1] * inv, sum[2] * inv, sum[3] * inv];
            if i + radius + 1 < n {
                let add = src[i + radius + 1];
                for c in 0..4 {
                    sum[c] += add[c];
                }
            }
            if i >= radius {
                let sub = src[i - radius];
                for c in 0..4 {
                    sum[c] -= sub[c];
                }
            }
        }
    } else {
        for i in 0..n {
            dst[i] = [sum[0] * inv, sum[1] * inv, sum[2] * inv, sum[3] * inv];
            if i + radius + 1 < n {
                let add = src[i + radius + 1];
                for c in 0..4 {
                    sum[c] += add[c];
                }
            }
            if i >= radius {
                let sub = src[i - radius];
                for c in 0..4 {
                    sum[c] -= sub[c];
                }
            }
        }
    }
}

fn box_blur_columns_rgba(
    src: &[FPixel],
    dst: &mut [FPixel],
    width: usize,
    height: usize,
    radius: usize,
    inv: f32,
    sums: &mut [FPixel],
) {
    sums.fill([0f32; 4]);
    for row in src.chunks_exact(width).take(radius + 1) {
        for (sum, v) in sums.iter_mut().zip(row) {
            for c in 0..4 {
                sum[c] += v[c];
            }
        }
    }
    for y in 0..height {
        for (d, sum) in dst[y * width..(y + 1) * width].iter_mut().zip(sums.iter()) {
            *d = [sum[0] * inv, sum[1] * inv, sum[2] * inv, sum[3] * inv];
        }
        if y + radius + 1 < height {
            let add = &src[(y + radius + 1) * width..(y + radius + 2) * width];
            for (sum, v) in sums.iter_mut().zip(add) {
                for c in 0..4 {
                    sum[c] += v[c];
                }
            }
        }
        if y >= radius {
            let sub = &src[(y - radius) * width..(y - radius + 1) * width];
            for (sum, v) in sums.iter_mut().zip(sub) {
                for c in 0..4 {
                    sum[c] -= v[c];
                }
            }
        }
    }
}

/// Three box-blur passes approximate a Gaussian with standard deviation `sigma`.
fn blur(mask: &mut [f32], width: usize, height: usize, sigma: f32) {
    let radius = blur_radius(sigma);
    if radius == 0 {
        return;
    }
    let mut tmp = vec![0f32; mask.len()];
    for _ in 0..3 {
        for y in 0..height {
            box_blur_line(
                &mask[y * width..(y + 1) * width],
                &mut tmp[y * width..(y + 1) * width],
                radius,
            );
        }
        box_blur_columns(&tmp, mask, width, height, radius);
    }
}

/// [`box_blur_line`] down every column at once: the running sums of all columns
/// advance row by row, so memory is read in order (and the inner loop vectorizes)
/// instead of striding through one column at a time. Each column sees the same
/// operations in the same order, so results match the per-column version exactly.
fn box_blur_columns(src: &[f32], dst: &mut [f32], width: usize, height: usize, radius: usize) {
    let inv = 1.0 / (2 * radius + 1) as f32;
    let mut sums = vec![0f32; width];
    for row in src.chunks_exact(width).take(radius + 1) {
        for (sum, v) in sums.iter_mut().zip(row) {
            *sum += v;
        }
    }
    for y in 0..height {
        for (d, sum) in dst[y * width..(y + 1) * width].iter_mut().zip(&sums) {
            *d = sum * inv;
        }
        if y + radius + 1 < height {
            let add = &src[(y + radius + 1) * width..(y + radius + 2) * width];
            for (sum, v) in sums.iter_mut().zip(add) {
                *sum += v;
            }
        }
        if y >= radius {
            let sub = &src[(y - radius) * width..(y - radius + 1) * width];
            for (sum, v) in sums.iter_mut().zip(sub) {
                *sum -= v;
            }
        }
    }
}

fn box_blur_line(src: &[f32], dst: &mut [f32], radius: usize) {
    let n = src.len();
    let inv = 1.0 / (2 * radius + 1) as f32;
    let mut sum: f32 = src.iter().take(radius + 1).sum();
    if n > 2 * radius + 1 {
        for i in 0..radius {
            dst[i] = sum * inv;
            sum += src[i + radius + 1];
        }
        for i in radius..n - radius - 1 {
            dst[i] = sum * inv;
            sum += src[i + radius + 1] - src[i - radius];
        }
        for i in n - radius - 1..n {
            dst[i] = sum * inv;
            if i + radius + 1 < n {
                sum += src[i + radius + 1];
            }
            if i >= radius {
                sum -= src[i - radius];
            }
        }
    } else {
        for i in 0..n {
            dst[i] = sum * inv;
            if i + radius + 1 < n {
                sum += src[i + radius + 1];
            }
            if i >= radius {
                sum -= src[i - radius];
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn box_shadow(
    canvas: &mut Canvas,
    border_box: Rect,
    radii: [(f32, f32); 4],
    offset: (f32, f32),
    blur_radius: f32,
    spread: f32,
    color: [u8; 4],
    inset: bool,
    clip: Rect,
) {
    if color[3] == 0 {
        return;
    }
    let sigma = blur_radius / 2.;
    let margin = (sigma * 3.).ceil() + 1.;
    let grow = |r: Rect, d: f32| Rect {
        x: r.x - d,
        y: r.y - d,
        width: (r.width + 2. * d).max(0.),
        height: (r.height + 2. * d).max(0.),
    };
    let shift = |r: Rect| Rect {
        x: r.x + offset.0,
        y: r.y + offset.1,
        ..r
    };
    let spread_radii = |d: f32| {
        radii.map(|(h, v)| {
            if h > 0. || v > 0. {
                ((h + d).max(0.), (v + d).max(0.))
            } else {
                (0., 0.)
            }
        })
    };
    let box_radii = fit_radii(border_box, radii);
    let (shape, shape_radii, area) = if inset {
        let shape = shift(grow(border_box, -spread));
        (shape, fit_radii(shape, spread_radii(-spread)), border_box)
    } else {
        let shape = shift(grow(border_box, spread));
        (
            shape,
            fit_radii(shape, spread_radii(spread)),
            grow(shape, margin),
        )
    };
    let (x0, y0, x1, y1) = pixel_bounds(area, clip);
    let (x1, y1) = (x1.min(canvas.width), y1.min(canvas.height));
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    // Build the mask with a margin so blurring sees content outside the clip
    // (and outside the canvas: its origin may be negative).
    let m = margin as isize;
    let (mx0, my0) = (x0 as isize - m, y0 as isize - m);
    let (mw, mh) = (
        (x1 as isize + m - mx0) as usize,
        (y1 as isize + m - my0) as usize,
    );
    if mw * mh > 16_000_000 {
        return;
    }
    // Exact 1D separable fast path for outer rectangular shadows (`!inset && shape_radii == 0`):
    // 3-pass separable box blur of I(x in shape_x) * I(y in shape_y) equals the
    // outer product of two 1D 3-pass box blurs (O(mw + mh) instead of O(mw * mh)).
    let rect_shape = !inset && shape_radii.iter().all(|&(rx, ry)| rx <= 0. && ry <= 0.);
    if rect_shape && shape.width > 0. && shape.height > 0. {
        let radius = self::blur_radius(sigma);
        let mut mask_x = vec![0f32; mw];
        let mut mask_y = vec![0f32; mh];
        let sx0 = shape.x;
        let sx1 = shape.x + shape.width;
        let sy0 = shape.y;
        let sy1 = shape.y + shape.height;
        for (i, v) in mask_x.iter_mut().enumerate() {
            let px = (mx0 + i as isize) as f32 + 0.5;
            if px >= sx0 && px <= sx1 {
                *v = 1.;
            }
        }
        for (i, v) in mask_y.iter_mut().enumerate() {
            let py = (my0 + i as isize) as f32 + 0.5;
            if py >= sy0 && py <= sy1 {
                *v = 1.;
            }
        }
        if radius > 0 {
            let mut tmp_x = vec![0f32; mw];
            let mut tmp_y = vec![0f32; mh];
            for _ in 0..3 {
                box_blur_line(&mask_x, &mut tmp_x, radius);
                std::mem::swap(&mut mask_x, &mut tmp_x);
                box_blur_line(&mask_y, &mut tmp_y, radius);
                std::mem::swap(&mut mask_y, &mut tmp_y);
            }
        }
        for y in y0..y1 {
            let my = mask_y[(y as isize - my0) as usize];
            if !inset && my <= 0. {
                continue;
            }
            let py = y as f32 + 0.5;
            let (a, b, ia, ib) = rrect_spans(py, border_box, &box_radii, 0, canvas.width);
            for x in x0..x1 {
                let raw = mask_x[(x as isize - mx0) as usize] * my;
                let shadow_cov = if inset { 1. - raw } else { raw };
                if shadow_cov <= 0. {
                    continue;
                }
                let visible = if (ia..ib).contains(&x) {
                    if inset { 1. } else { continue }
                } else if !(a..b).contains(&x) {
                    if inset { continue } else { 1. }
                } else {
                    let inside_box = rrect_coverage(x as f32 + 0.5, py, border_box, &box_radii);
                    if inset { inside_box } else { 1. - inside_box }
                };
                let c = shadow_cov * visible;
                if c > 0. {
                    canvas.blend(x, y, color, c);
                }
            }
        }
        return;
    }
    // Exact 9-patch fast path for large outer rounded shadows: collapsing the
    // straight interior spans wider than `2 * (3 * blur_radius + 2)` by exact
    // integer pixel counts preserves subpixel edge/corner alignment and produces
    // bit-identical blur output in a fraction of the memory and time.
    if !inset && shape.width > 0. && shape.height > 0. {
        let support = 3 * self::blur_radius(sigma) as isize + 2;
        let left_r = shape_radii[0].0.max(shape_radii[3].0).ceil() as isize;
        let right_r = shape_radii[1].0.max(shape_radii[2].0).ceil() as isize;
        let top_r = shape_radii[0].1.max(shape_radii[1].1).ceil() as isize;
        let bot_r = shape_radii[2].1.max(shape_radii[3].1).ceil() as isize;
        let lx_end = shape.x.ceil() as isize + left_r + support;
        let rx_start = (shape.x + shape.width).floor() as isize - right_r - support;
        let shrink_x = if rx_start - lx_end >= 4 {
            rx_start - lx_end - 2
        } else {
            0
        };
        let ly_end = shape.y.ceil() as isize + top_r + support;
        let ry_start = (shape.y + shape.height).floor() as isize - bot_r - support;
        let shrink_y = if ry_start - ly_end >= 4 {
            ry_start - ly_end - 2
        } else {
            0
        };
        if shrink_x > 0 || shrink_y > 0 {
            let patch_shape = Rect {
                x: shape.x,
                y: shape.y,
                width: shape.width - shrink_x as f32,
                height: shape.height - shrink_y as f32,
            };
            let px0 = patch_shape.x.floor() as isize - m - 1;
            let py0 = patch_shape.y.floor() as isize - m - 1;
            let px1 = (patch_shape.x + patch_shape.width).ceil() as isize + m + 2;
            let py1 = (patch_shape.y + patch_shape.height).ceil() as isize + m + 2;
            let pmw = (px1 - px0).max(1) as usize;
            let pmh = (py1 - py0).max(1) as usize;
            if pmw * pmh * 2 < mw * mh {
                let mut mask = vec![0f32; pmw * pmh];
                for y in 0..pmh {
                    let py = (py0 + y as isize) as f32 + 0.5;
                    let row = &mut mask[y * pmw..(y + 1) * pmw];
                    let (a, b, ia, ib) = rrect_spans(py, patch_shape, &shape_radii, px0, pmw);
                    for (x, value) in row.iter_mut().enumerate().take(b).skip(a) {
                        if (ia..ib).contains(&x) {
                            *value = 1.;
                        } else {
                            *value = rrect_coverage(
                                (px0 + x as isize) as f32 + 0.5,
                                py,
                                patch_shape,
                                &shape_radii,
                            );
                        }
                    }
                }
                blur(&mut mask, pmw, pmh, sigma);
                for y in y0..y1 {
                    let py_i = y as isize;
                    let sy_i = if shrink_y == 0 || py_i <= ly_end {
                        py_i
                    } else if py_i >= ry_start {
                        py_i - shrink_y
                    } else {
                        ly_end + 1
                    };
                    if sy_i < py0 || sy_i >= py1 {
                        continue;
                    }
                    let mask_row = (sy_i - py0) as usize * pmw;
                    let py = y as f32 + 0.5;
                    let (a, b, ia, ib) = rrect_spans(py, border_box, &box_radii, 0, canvas.width);
                    for x in x0..x1 {
                        if (ia..ib).contains(&x) {
                            continue;
                        }
                        let px_i = x as isize;
                        let sx_i = if shrink_x == 0 || px_i <= lx_end {
                            px_i
                        } else if px_i >= rx_start {
                            px_i - shrink_x
                        } else {
                            lx_end + 1
                        };
                        if sx_i < px0 || sx_i >= px1 {
                            continue;
                        }
                        let shadow_cov = mask[mask_row + (sx_i - px0) as usize];
                        if shadow_cov <= 0. {
                            continue;
                        }
                        let visible = if !(a..b).contains(&x) {
                            1.
                        } else {
                            1. - rrect_coverage(x as f32 + 0.5, py, border_box, &box_radii)
                        };
                        let c = shadow_cov * visible;
                        if c > 0. {
                            canvas.blend(x, y, color, c);
                        }
                    }
                }
                return;
            }
        }
    }
    // Coverage is computed only where it is neither 0 nor 1 for sure (near
    // the shape's edges and corners): large shadows are mostly interior.
    let mut mask = vec![if inset { 1. } else { 0. }; mw * mh];
    for y in 0..mh {
        let py = (my0 + y as isize) as f32 + 0.5;
        let row = &mut mask[y * mw..(y + 1) * mw];
        let (a, b, ia, ib) = rrect_spans(py, shape, &shape_radii, mx0, mw);
        for (x, value) in row.iter_mut().enumerate().take(b).skip(a) {
            if (ia..ib).contains(&x) {
                *value = if inset { 0. } else { 1. };
            } else {
                let c = rrect_coverage((mx0 + x as isize) as f32 + 0.5, py, shape, &shape_radii);
                *value = if inset { 1. - c } else { c };
            }
        }
    }
    blur(&mut mask, mw, mh, sigma);
    for y in y0..y1 {
        let py = y as f32 + 0.5;
        // The border box's coverage: 0 outside [a, b), 1 within [ia, ib).
        let (a, b, ia, ib) = rrect_spans(py, border_box, &box_radii, 0, canvas.width);
        let mask_row = (y as isize - my0) as usize * mw;
        for x in x0..x1 {
            let shadow_cov = mask[mask_row + (x as isize - mx0) as usize];
            if shadow_cov <= 0. {
                continue;
            }
            // Outer shadows show only outside the border box; inset ones only inside.
            let visible = if (ia..ib).contains(&x) {
                if inset { 1. } else { continue }
            } else if !(a..b).contains(&x) {
                if inset { continue } else { 1. }
            } else {
                let inside_box = rrect_coverage(x as f32 + 0.5, py, border_box, &box_radii);
                if inset { inside_box } else { 1. - inside_box }
            };
            let c = shadow_cov * visible;
            if c > 0. {
                canvas.blend(x, y, color, c);
            }
        }
    }
}

/// For the row of pixel centers at `py`, the pixel columns `[a, b)` (of a
/// row starting at `origin`, `len` long) outside which [`rrect_coverage`]
/// of `r` is exactly 0, and `[ia, ib)` within which it is exactly 1. Both
/// leave a pixel of slack, so the result never depends on rounding.
fn rrect_spans(
    py: f32,
    r: Rect,
    radii: &[(f32, f32); 4],
    origin: isize,
    len: usize,
) -> (usize, usize, usize, usize) {
    let (left, top, right, bottom) = (r.x, r.y, r.x + r.width, r.y + r.height);
    // Columns whose centers lie in [lo, hi].
    let columns = |lo: f32, hi: f32| {
        let a = ((lo - 0.5 - origin as f32).ceil().max(0.) as usize).min(len);
        let b = (((hi - 0.5 - origin as f32).floor() + 1.).max(0.) as usize).clamp(a, len);
        (a, b)
    };
    if py <= top - 1.5 || py >= bottom + 1.5 {
        return (0, 0, 0, 0);
    }
    let (a, b) = columns(left - 1.5, right + 1.5);
    if py - top < 1.5 || bottom - py < 1.5 {
        return (a, b, a, a);
    }
    // Clear of the edges and of each corner's ellipse box.
    let (mut lo, mut hi) = (left + 1.5, right - 1.5);
    if py < top + radii[0].1 + 1. {
        lo = lo.max(left + radii[0].0 + 1.);
    }
    if py > bottom - radii[3].1 - 1. {
        lo = lo.max(left + radii[3].0 + 1.);
    }
    if py < top + radii[1].1 + 1. {
        hi = hi.min(right - radii[1].0 - 1.);
    }
    if py > bottom - radii[2].1 - 1. {
        hi = hi.min(right - radii[2].0 - 1.);
    }
    if lo > hi {
        return (a, b, a, a);
    }
    let (ia, ib) = columns(lo, hi);
    (a, b, ia.clamp(a, b), ib.clamp(a, b))
}

fn gradient_color(stops: &[(f32, [u8; 4])], t: f32, repeating: bool) -> [u8; 4] {
    let (first, last) = (stops[0].0, stops[stops.len() - 1].0);
    let mut t = t;
    if repeating && last > first {
        t = first + (t - first).rem_euclid(last - first);
    }
    if t <= first {
        return stops[0].1;
    }
    if t >= last {
        return stops[stops.len() - 1].1;
    }
    for pair in stops.windows(2) {
        let ((a, ca), (b, cb)) = (pair[0], pair[1]);
        if t <= b {
            let f = if b > a { (t - a) / (b - a) } else { 1. };
            // Interpolate in premultiplied space so transparent stops do not darken.
            let pa = |c: [u8; 4], i: usize| f32::from(c[i]) * f32::from(c[3]) / 255.;
            let alpha = f32::from(ca[3]) + (f32::from(cb[3]) - f32::from(ca[3])) * f;
            let mut out = [0u8; 4];
            for (i, channel) in out.iter_mut().enumerate().take(3) {
                let v = pa(ca, i) + (pa(cb, i) - pa(ca, i)) * f;
                *channel = if alpha > 0. {
                    (v * 255. / alpha).round().clamp(0., 255.) as u8
                } else {
                    0
                };
            }
            out[3] = alpha.round().clamp(0., 255.) as u8;
            return out;
        }
    }
    stops[stops.len() - 1].1
}

#[allow(clippy::too_many_arguments)]
fn linear_gradient(
    canvas: &mut Canvas,
    r: Rect,
    radii: [(f32, f32); 4],
    direction: (f32, f32),
    stops: &[(f32, [u8; 4])],
    repeating: bool,
    clip: Rect,
) {
    if stops.is_empty() {
        return;
    }
    let (x0, y0, x1, y1) = pixel_bounds(r, clip);
    let x1 = x1.min(canvas.width);
    let y1 = y1.min(canvas.height);
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let radii = fit_radii(r, radii);
    let length = (r.width * direction.0).abs() + (r.height * direction.1).abs();
    let (cx, cy) = (r.x + r.width / 2., r.y + r.height / 2.);
    // Axis-aligned gradients repeat `t` along rows or columns: reuse the
    // last color (vertical ones), or the first row's colors (horizontal ones,
    // where `t` depends on the column alone).
    let mut last: Option<(u32, [u8; 4])> = None;
    let mut columns: Vec<Option<[u8; 4]>> = if direction.1 == 0. {
        vec![None; x1 - x0]
    } else {
        Vec::new()
    };
    for y in y0..y1 {
        let (start, end) = full_span_within(y, r, &radii, x0, x1);
        for x in x0..x1 {
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            let coverage = if (start..end).contains(&x) {
                1.
            } else {
                rrect_coverage(px, py, r, &radii)
            };
            if coverage <= 0. {
                continue;
            }
            let t = if length > 0. {
                ((px - cx) * direction.0 + (py - cy) * direction.1) / length + 0.5
            } else {
                0.
            };
            let color = if let Some(column) = columns.get_mut(x - x0) {
                *column.get_or_insert_with(|| gradient_color(stops, t, repeating))
            } else {
                match last {
                    Some((bits, color)) if bits == t.to_bits() => color,
                    _ => {
                        let color = gradient_color(stops, t, repeating);
                        last = Some((t.to_bits(), color));
                        color
                    }
                }
            };
            canvas.blend(x, y, color, coverage);
        }
    }
}

/// Samples `image` at fractional pixel coordinates (bilinear, premultiplied); returns color and alpha.
fn sample_bilinear(image: &RgbaImage, u: f32, v: f32) -> ([u8; 4], f32) {
    let (iw, ih) = (image.width() as i64, image.height() as i64);
    let (u, v) = ((u - 0.5).max(0.), (v - 0.5).max(0.));
    let (ux, fx, vy, fy) = (u.floor() as i64, u.fract(), v.floor() as i64, v.fract());
    let px = |x: i64, y: i64| {
        image
            .get_pixel(x.clamp(0, iw - 1) as u32, y.clamp(0, ih - 1) as u32)
            .0
    };
    let mut acc = [0f32; 3];
    let mut alpha = 0f32;
    for (p, w) in [
        (px(ux, vy), (1. - fx) * (1. - fy)),
        (px(ux + 1, vy), fx * (1. - fy)),
        (px(ux, vy + 1), (1. - fx) * fy),
        (px(ux + 1, vy + 1), fx * fy),
    ] {
        let pa = f32::from(p[3]) / 255. * w;
        alpha += pa;
        for (a, c) in acc.iter_mut().zip(p) {
            *a += f32::from(c) * pa;
        }
    }
    if alpha <= 0. {
        return ([0; 4], 0.);
    }
    let channel = |v: f32| (v / alpha).round().clamp(0., 255.) as u8;
    (
        [channel(acc[0]), channel(acc[1]), channel(acc[2]), 255],
        alpha.min(1.),
    )
}

/// Paints `color` with coverage from the alpha of a tiled mask image.
#[allow(clippy::too_many_arguments)]
fn draw_masked(
    canvas: &mut Canvas,
    r: Rect,
    image: &RgbaImage,
    origin: (f32, f32),
    tile: (f32, f32),
    repeat: (bool, bool),
    color: [u8; 4],
    clip: Rect,
) {
    let (iw, ih) = (image.width() as f32, image.height() as f32);
    if tile.0 <= 0. || tile.1 <= 0. || iw == 0. || ih == 0. {
        return;
    }
    let (x0, y0, x1, y1) = pixel_bounds(r, clip);
    for y in y0..y1.min(canvas.height) {
        let mut ty = (y as f32 + 0.5 - origin.1) / tile.1;
        if repeat.1 {
            ty = ty.rem_euclid(1.);
        } else if !(0. ..1.).contains(&ty) {
            continue;
        }
        for x in x0..x1.min(canvas.width) {
            let mut tx = (x as f32 + 0.5 - origin.0) / tile.0;
            if repeat.0 {
                tx = tx.rem_euclid(1.);
            } else if !(0. ..1.).contains(&tx) {
                continue;
            }
            let (_, alpha) = sample_bilinear(image, tx * iw, ty * ih);
            canvas.blend(x, y, color, alpha);
        }
    }
}

/// Tiles a background image inside `r` (with rounded clipping).
#[allow(clippy::too_many_arguments)]
fn draw_background(
    canvas: &mut Canvas,
    r: Rect,
    radii: [(f32, f32); 4],
    image: &RgbaImage,
    origin: (f32, f32),
    tile: (f32, f32),
    repeat: (bool, bool),
    clip: Rect,
) {
    let (iw, ih) = (image.width() as f32, image.height() as f32);
    if tile.0 <= 0. || tile.1 <= 0. || iw == 0. || ih == 0. {
        return;
    }
    // Snap the painting area and tile origin to device pixels, as browsers do, so a
    // fractional position does not show a sliver of the neighbouring repeated tile.
    let snap = |a: f32, b: f32| (a.round(), (b.round() - a.round()).max(0.));
    let (x, width) = snap(r.x, r.x + r.width);
    let (y, height) = snap(r.y, r.y + r.height);
    let r = Rect {
        x,
        y,
        width,
        height,
    };
    let origin = (origin.0.round(), origin.1.round());
    let radii = fit_radii(r, radii);
    let (x0, y0, x1, y1) = pixel_bounds(r, clip);
    for y in y0..y1.min(canvas.height) {
        let py = y as f32 + 0.5;
        let mut ty = (py - origin.1) / tile.1;
        if repeat.1 {
            ty = ty.rem_euclid(1.);
        } else if !(0. ..1.).contains(&ty) {
            continue;
        }
        for x in x0..x1.min(canvas.width) {
            let px = x as f32 + 0.5;
            let mut tx = (px - origin.0) / tile.0;
            if repeat.0 {
                tx = tx.rem_euclid(1.);
            } else if !(0. ..1.).contains(&tx) {
                continue;
            }
            let coverage = rrect_coverage(px, py, r, &radii);
            if coverage <= 0. {
                continue;
            }
            let (color, alpha) = sample_bilinear(image, tx * iw, ty * ih);
            canvas.blend(x, y, color, alpha * coverage);
        }
    }
}

/// How far a sticky box moves at `scroll` (CSS Positioned Layout §3.4): enough to keep
/// its `top`/`bottom` distance from the viewport edges, but not out of `container`.
pub(super) fn sticky_shift(
    sticky: &super::StickyBox,
    container: Option<Rect>,
    scroll: f32,
    viewport_height: f32,
) -> (f32, f32) {
    let r = sticky.rect;
    let mut dy = 0f32;
    if let Some(top) = sticky.top {
        dy = dy.max(scroll + top - r.y);
    }
    if let Some(bottom) = sticky.bottom {
        dy = dy.min(scroll + viewport_height - bottom - (r.y + r.height));
    }
    let mut dx = 0f32;
    if let Some(min_x) = sticky.min_x {
        dx = dx.max(min_x - r.x);
    }
    if let Some(max_x) = sticky.max_x {
        dx = dx.min(max_x - (r.x + r.width));
    }
    if let Some(c) = container {
        // The containing block less the box's margins bounds the shift; a box
        // that already overflows it is not moved further out.
        let [mt, mr, mb, ml] = sticky.margin;
        let up = (c.y + mt - r.y).min(0.);
        let down = (c.y + c.height - mb - (r.y + r.height)).max(0.);
        let back = (c.x + ml - r.x).min(0.);
        let forward = (c.x + c.width - mr - (r.x + r.width)).max(0.);
        dy = dy.clamp(up, down);
        dx = dx.clamp(back, forward);
    }
    (dx, dy)
}

/// Bilinear scaling of `image` into `r`.
fn draw_image(canvas: &mut Canvas, r: Rect, image: &RgbaImage, clip: Rect) {
    let (iw, ih) = (image.width() as usize, image.height() as usize);
    if r.width <= 0. || r.height <= 0. || iw == 0 || ih == 0 {
        return;
    }
    let (x0, y0, x1, y1) = pixel_bounds(r, clip);
    let x1 = x1.min(canvas.width);
    let y1 = y1.min(canvas.height);
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let raw = image.as_raw();
    let row_bytes = iw * 4;
    let max_x = (iw - 1) as i64;
    let max_y = (ih - 1) as i64;
    let (iw_f, ih_f) = (iw as f32, ih as f32);
    const INV255: f32 = 1. / 255.;

    let width = canvas.width;
    let (layer, bounds) = canvas.active_layer_mut();

    // Fast 1:1 unscaled integer-aligned path (no bilinear interpolation, no
    // full-image opacity pre-scan).
    if (r.width - iw_f).abs() < 1e-3
        && (r.height - ih_f).abs() < 1e-3
        && (r.x - r.x.round()).abs() < 1e-3
        && (r.y - r.y.round()).abs() < 1e-3
    {
        let ox = r.x.round() as i64;
        let oy = r.y.round() as i64;
        if x0 as i64 >= ox
            && (x1 as i64 - ox) <= iw as i64
            && y0 as i64 >= oy
            && (y1 as i64 - oy) <= ih as i64
        {
            let sx0 = (x0 as i64 - ox) as usize * 4;
            let sx1 = (x1 as i64 - ox) as usize * 4;
            let mut drew_any = false;
            for y in y0..y1 {
                let sy = (y as i64 - oy) as usize;
                let src_row = &raw[sy * row_bytes + sx0..sy * row_bytes + sx1];
                let dst_row = &mut layer[y * width + x0..y * width + x1];
                for (dst, s) in dst_row.iter_mut().zip(src_row.chunks_exact(4)) {
                    let a = s[3];
                    if a == 255 {
                        *dst = [s[0], s[1], s[2], 255];
                        drew_any = true;
                    } else if a > 0 {
                        src_over(dst, mul255(s[0], a), mul255(s[1], a), mul255(s[2], a), a);
                        drew_any = true;
                    }
                }
            }
            if drew_any {
                bounds.add(x0, y0);
                bounds.add(x1 - 1, y1 - 1);
            }
            return;
        }
    }

    let inv_w = iw_f / r.width;
    let inv_h = ih_f / r.height;

    // Precompute horizontal sample offsets and 8-bit fixed-point weights (0..=256).
    let mut x_samples: Vec<(usize, usize, u32, u32)> = Vec::with_capacity(x1 - x0);
    for x in x0..x1 {
        let u = ((x as f32 + 0.5 - r.x) * inv_w - 0.5).max(0.);
        let ux = u.floor() as i64;
        let fx = ((u - ux as f32) * 256. + 0.5) as u32;
        let ux0 = ux.clamp(0, max_x) as usize * 4;
        let ux1 = (ux + 1).clamp(0, max_x) as usize * 4;
        x_samples.push((ux0, ux1, fx, 256 - fx));
    }

    let mut drew_any = false;
    for y in y0..y1 {
        let v = ((y as f32 + 0.5 - r.y) * inv_h - 0.5).max(0.);
        let vy = v.floor() as i64;
        let fy1 = ((v - vy as f32) * 256. + 0.5) as u32;
        let fy0 = 256 - fy1;
        let vy0 = vy.clamp(0, max_y) as usize;
        let vy1 = (vy + 1).clamp(0, max_y) as usize;
        let row0 = &raw[vy0 * row_bytes..(vy0 + 1) * row_bytes];
        let row1 = &raw[vy1 * row_bytes..(vy1 + 1) * row_bytes];
        let dst_row = &mut layer[y * width + x0..y * width + x1];
        for (dst, &(ux0, ux1, fx1, fx0)) in dst_row.iter_mut().zip(&x_samples) {
            let a = &row0[ux0..ux0 + 4];
            let b = &row0[ux1..ux1 + 4];
            let c = &row1[ux0..ux0 + 4];
            let d = &row1[ux1..ux1 + 4];
            let w00 = fx0 * fy0;
            let w10 = fx1 * fy0;
            let w01 = fx0 * fy1;
            let w11 = fx1 * fy1;
            if a[3] & b[3] & c[3] & d[3] == 255 {
                *dst = [
                    ((u32::from(a[0]) * w00
                        + u32::from(b[0]) * w10
                        + u32::from(c[0]) * w01
                        + u32::from(d[0]) * w11
                        + 32768)
                        >> 16) as u8,
                    ((u32::from(a[1]) * w00
                        + u32::from(b[1]) * w10
                        + u32::from(c[1]) * w01
                        + u32::from(d[1]) * w11
                        + 32768)
                        >> 16) as u8,
                    ((u32::from(a[2]) * w00
                        + u32::from(b[2]) * w10
                        + u32::from(c[2]) * w01
                        + u32::from(d[2]) * w11
                        + 32768)
                        >> 16) as u8,
                    255,
                ];
                drew_any = true;
                continue;
            }
            // Interpolate premultiplied channels so transparent pixels do not bleed color.
            const INV_Q: f32 = INV255 / 65536.;
            let pa = f32::from(a[3]) * (w00 as f32 * INV_Q);
            let pb = f32::from(b[3]) * (w10 as f32 * INV_Q);
            let pc = f32::from(c[3]) * (w01 as f32 * INV_Q);
            let pd = f32::from(d[3]) * (w11 as f32 * INV_Q);
            let alpha = (pa + pb + pc + pd).min(1.);
            if alpha <= 0. {
                continue;
            }
            let r_pre = (f32::from(a[0]) * pa
                + f32::from(b[0]) * pb
                + f32::from(c[0]) * pc
                + f32::from(d[0]) * pd)
                * INV255;
            let g_pre = (f32::from(a[1]) * pa
                + f32::from(b[1]) * pb
                + f32::from(c[1]) * pc
                + f32::from(d[1]) * pd)
                * INV255;
            let b_pre = (f32::from(a[2]) * pa
                + f32::from(b[2]) * pb
                + f32::from(c[2]) * pc
                + f32::from(d[2]) * pd)
                * INV255;
            src_over(
                dst,
                f32_to_u8(r_pre),
                f32_to_u8(g_pre),
                f32_to_u8(b_pre),
                f32_to_u8(alpha),
            );
            drew_any = true;
        }
    }
    if drew_any {
        bounds.add(x0, y0);
        bounds.add(x1 - 1, y1 - 1);
    }
}

/// The pixels of display-list image `index` drawn into `rect` under `clip`; images
/// that paint nothing are not decoded.
fn painted_pixels(list: &DisplayList, index: usize, clip: Rect, rect: Rect) -> Option<&RgbaImage> {
    let visible = clip.intersect(rect);
    if visible.width <= 0. || visible.height <= 0. {
        return None;
    }
    list.images.get(index)?.pixels()
}

/// The content shifts open at a point of a display list (sticky and fixed
/// groups, scroll containers), summed into a scroll position.
pub(super) struct Shifts {
    page_scroll: f32,
    stack: Vec<(f32, f32)>,
    total: (f32, f32),
}

impl Shifts {
    pub fn new(page_scroll: f32) -> Self {
        Self {
            page_scroll,
            stack: Vec::new(),
            total: (0., 0.),
        }
    }

    /// Moves following content by (`dx`, `dy`) until the matching `pop`.
    pub fn push(&mut self, (dx, dy): (f32, f32)) {
        self.stack.push((dx, dy));
        self.total = (self.total.0 + dx, self.total.1 + dy);
    }

    /// Opens the content of scroll container `node`.
    pub fn push_scroll(&mut self, node: NodeId, offsets: &ScrollOffsets) {
        let (x, y) = offsets.get(&node).copied().unwrap_or_default();
        self.push((-x, -y));
    }

    pub fn pop(&mut self) {
        if let Some((dx, dy)) = self.stack.pop() {
            self.total = if self.stack.is_empty() {
                (0., 0.)
            } else {
                (self.total.0 - dx, self.total.1 - dy)
            };
        }
    }

    /// How far document coordinates are scrolled out of the viewport here.
    pub fn scroll(&self) -> (f32, f32) {
        (-self.total.0, self.page_scroll - self.total.1)
    }
}

/// How far a transform group's own coordinates move so the part of its
/// `content` that maps into `clip` through `m` lands in a layer of
/// `size` (0 on an axis where it already does).
fn local_origin(m: [f32; 6], clip: Rect, content: Option<Rect>, size: (f32, f32)) -> (f32, f32) {
    let det = m[0] * m[3] - m[1] * m[2];
    let Some(content) = content.filter(|_| det.abs() >= 1e-6) else {
        return (0., 0.);
    };
    let inverse = |x: f32, y: f32| {
        let (px, py) = (x - m[4], y - m[5]);
        ((m[3] * px - m[2] * py) / det, (m[0] * py - m[1] * px) / det)
    };
    let (x1, y1) = (clip.x + clip.width, clip.y + clip.height);
    let corners = [
        inverse(clip.x, clip.y),
        inverse(x1, clip.y),
        inverse(clip.x, y1),
        inverse(x1, y1),
    ];
    let axis = |pick: fn(&(f32, f32)) -> f32, from: f32, to: f32, size: f32| {
        let low = corners
            .iter()
            .map(pick)
            .fold(f32::INFINITY, f32::min)
            .max(from)
            .floor();
        let high = corners
            .iter()
            .map(pick)
            .fold(f32::NEG_INFINITY, f32::max)
            .min(to)
            .ceil();
        if high <= low || (low >= 0. && high <= size) {
            0.
        } else if low < 0. || high - low > size {
            low
        } else {
            high - size
        }
    };
    (
        axis(|c| c.0, content.x, content.x + content.width, size.0),
        axis(|c| c.1, content.y, content.y + content.height, size.1),
    )
}

/// Index immediately after the matching pop for a push at `start - 1`.
fn skip_group(
    items: &[DisplayItem],
    start: usize,
    is_push: impl Fn(&DisplayItem) -> bool,
    is_pop: impl Fn(&DisplayItem) -> bool,
) -> usize {
    let mut depth = 0usize;
    for (offset, item) in items[start..].iter().enumerate() {
        if is_push(item) {
            depth += 1;
        } else if is_pop(item) {
            if depth == 0 {
                return start + offset + 1;
            }
            depth -= 1;
        }
    }
    items.len()
}

/// The index of the `PopTransform` closing the group whose items start at
/// `start` (the end of `items` when it is not closed).
fn group_end(items: &[DisplayItem], start: usize) -> usize {
    let mut depth = 0usize;
    for (i, item) in items.iter().enumerate().skip(start) {
        match item {
            DisplayItem::PushTransform { .. } => depth += 1,
            DisplayItem::PopTransform if depth == 0 => return i,
            DisplayItem::PopTransform => depth -= 1,
            _ => {}
        }
    }
    items.len()
}

/// Roughly what a transform group whose items start at `start` paints, in
/// the coordinates of its items (nested groups mapped through their matrix;
/// text is overestimated, scrolling inside is ignored).
fn group_bounds(items: &[DisplayItem], start: usize) -> Option<Rect> {
    let mut bounds: Option<(f32, f32, f32, f32)> = None;
    let mut add = |x0: f32, y0: f32, x1: f32, y1: f32| {
        bounds = Some(match bounds {
            Some((a, b, c, d)) => (a.min(x0), b.min(y0), c.max(x1), d.max(y1)),
            None => (x0, y0, x1, y1),
        });
    };
    let mut rect = |r: &Rect| add(r.x, r.y, r.x + r.width, r.y + r.height);
    let end = group_end(items, start);
    let mut i = start;
    while i < end {
        match &items[i] {
            DisplayItem::PushTransform { matrix: m } => {
                if let Some(inner) = group_bounds(items, i + 1) {
                    let map =
                        |x: f32, y: f32| (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5]);
                    let (x1, y1) = (inner.x + inner.width, inner.y + inner.height);
                    let points = [
                        map(inner.x, inner.y),
                        map(x1, inner.y),
                        map(inner.x, y1),
                        map(x1, y1),
                    ];
                    let xs = points.iter().map(|p| p.0);
                    let ys = points.iter().map(|p| p.1);
                    rect(&Rect {
                        x: xs.clone().fold(f32::INFINITY, f32::min),
                        y: ys.clone().fold(f32::INFINITY, f32::min),
                        width: xs.clone().fold(f32::NEG_INFINITY, f32::max)
                            - xs.fold(f32::INFINITY, f32::min),
                        height: ys.clone().fold(f32::NEG_INFINITY, f32::max)
                            - ys.fold(f32::INFINITY, f32::min),
                    });
                }
                i = group_end(items, i + 1);
            }
            DisplayItem::Rect { rect: r, .. }
            | DisplayItem::RoundedRect { rect: r, .. }
            | DisplayItem::Quad { rect: r, .. }
            | DisplayItem::Image { rect: r, .. }
            | DisplayItem::MaskedColor { rect: r, .. }
            | DisplayItem::BackgroundImage { rect: r, .. }
            | DisplayItem::LinearGradient { rect: r, .. }
            | DisplayItem::RoundedBorder { outer: r, .. } => rect(r),
            DisplayItem::BoxShadow {
                rect: r,
                offset,
                blur,
                spread,
                ..
            } => {
                let grow = blur + spread.max(0.);
                rect(&Rect {
                    x: r.x + offset.0 - grow,
                    y: r.y + offset.1 - grow,
                    width: r.width + 2. * grow,
                    height: r.height + 2. * grow,
                });
            }
            DisplayItem::Text {
                x,
                baseline,
                text,
                size,
                ..
            } => rect(&Rect {
                x: *x,
                y: baseline - size * 1.5,
                width: text.chars().count() as f32 * size,
                height: size * 2.,
            }),
            _ => {}
        }
        i += 1;
    }
    bounds.map(|(x0, y0, x1, y1)| Rect {
        x: x0,
        y: y0,
        width: x1 - x0,
        height: y1 - y0,
    })
}

/// A transform `matrix` (document coordinates) in viewport coordinates when
/// content is scrolled by (`x`, `y`): T(-x, -y) · M · T(x, y).
pub(super) fn to_viewport(matrix: [f32; 6], x: f32, y: f32) -> [f32; 6] {
    let [a, b, c, d, e, f] = matrix;
    [a, b, c, d, e + a * x + c * y - x, f + b * x + d * y - y]
}

/// Scans a `PushTransform` group body and reports `(has_nonzero_shift, total_filter_margin)`.
fn transform_group_scan(
    items: &[DisplayItem],
    offsets: &ScrollOffsets,
    page_scroll: f32,
    viewport_height: f32,
) -> (bool, u32) {
    let mut moving = false;
    let mut max_filter_margin = 0u32;
    for item in items {
        match item {
            DisplayItem::PushScroll { node } => {
                let (sx, sy) = offsets.get(node).copied().unwrap_or_default();
                if sx != 0. || sy != 0. {
                    moving = true;
                }
            }
            DisplayItem::PushSticky { sticky, container } => {
                if sticky_shift(sticky, *container, page_scroll, viewport_height) != (0., 0.) {
                    moving = true;
                }
            }
            DisplayItem::PushFixed => {
                if page_scroll != 0. {
                    moving = true;
                }
            }
            DisplayItem::PushFilter { filters } => {
                max_filter_margin =
                    max_filter_margin.saturating_add(filter_margin(filters) as u32);
            }
            _ => {}
        }
    }
    (moving, max_filter_margin)
}

/// Snaps a vertical scroll offset to whole physical pixels so full rasters,
/// incremental scroll blits, and partial re-rasters all align on the same
/// pixel grid without seam artifacts (especially at fractional HiDPI/zoom scales).
#[inline]
fn snap_scroll(page_scroll: f32) -> f32 {
    page_scroll.round()
}

/// Rasterizes `list` with the viewport scrolled by `page_scroll` and no scroll
/// container scrolled.
pub fn rasterize(list: &DisplayList, height: u32, page_scroll: f32) -> anyhow::Result<RgbaImage> {
    rasterize_scrolled(list, height, page_scroll, &ScrollOffsets::default())
}

/// Rasterizes `list` with the viewport scrolled by `page_scroll` and its scroll
/// containers by `offsets`.
pub fn rasterize_scrolled(
    list: &DisplayList,
    height: u32,
    page_scroll: f32,
    offsets: &ScrollOffsets,
) -> anyhow::Result<RgbaImage> {
    anyhow::ensure!(
        (1..=4096).contains(&height),
        "viewport height must be 1..4096"
    );
    anyhow::ensure!(
        (64..=4096).contains(&list.width),
        "invalid display-list width"
    );
    anyhow::ensure!(
        page_scroll.is_finite() && page_scroll >= 0.,
        "invalid scroll offset"
    );
    let page_scroll = snap_scroll(page_scroll);
    let (bands, pad) = band_plan(list, height, page_scroll, offsets, super::cores());
    Ok(rasterize_in_bands(
        list,
        height,
        page_scroll,
        offsets,
        bands,
        pad,
    ))
}

/// Rasterizes in `bands` horizontal bands on all cores, each through the
/// whole list with its own canvas (also painting `pad` rows on either side
/// of its own, for filters that spread pixels), then stacks them.
fn rasterize_in_bands(
    list: &DisplayList,
    height: u32,
    page_scroll: f32,
    offsets: &ScrollOffsets,
    bands: usize,
    pad: u32,
) -> RgbaImage {
    if bands <= 1 {
        return rasterize_band(list, height, page_scroll, offsets, 0, height);
    }
    let band = height.div_ceil(bands as u32);
    let tops: Vec<u32> = (0..height).step_by(band as usize).collect();
    let parts = super::parallel_map(&tops, |&top| {
        let (low, high) = padded_band(top, band, pad, height);
        (
            top - low,
            rasterize_band(list, height, page_scroll, offsets, low, high - low),
        )
    });
    let mut image = RgbaImage::new(list.width, height);
    let row = list.width as usize * 4;
    for (rows, (skip, part)) in image.chunks_mut(row * band as usize).zip(&parts) {
        let start = *skip as usize * row;
        rows.copy_from_slice(&part.as_raw()[start..start + rows.len()]);
    }
    image
}

/// The rows `[low, high)` the band of `band` rows at `top` paints: its
/// own and `pad` more on either side, within the viewport.
fn padded_band(top: u32, band: u32, pad: u32, height: u32) -> (u32, u32) {
    (
        top.saturating_sub(pad),
        (top + band).saturating_add(pad).min(height),
    )
}

/// How rasterizing `list` splits into horizontal bands: at most
/// `max_bands` of them, and the rows each paints beyond its own on either
/// side. Bands give the same pixels as one pass (transformed layers to
/// rounding) when every transformed layer's content fits a band's canvas
/// (the layer is canvas sized and samples its untransformed content) and
/// the padding covers the reach of every blur and drop shadow; otherwise
/// one band.
fn band_plan(
    list: &DisplayList,
    height: u32,
    page_scroll: f32,
    offsets: &ScrollOffsets,
    max_bands: usize,
) -> (usize, u32) {
    const MIN_BAND_HEIGHT: u32 = 64;
    let Some((pad, (wide, tall))) = band_reach(list, height, page_scroll, offsets) else {
        return (1, 0);
    };
    if wide > list.width as f32 {
        return (1, 0);
    }
    let mut bands = max_bands.min((height / MIN_BAND_HEIGHT).max(1) as usize);
    while bands > 1 {
        let band = height.div_ceil(bands as u32);
        // The smallest canvas any band gets.
        let smallest = (0..height)
            .step_by(band as usize)
            .map(|top| {
                let (low, high) = padded_band(top, band.min(height - top), pad, height);
                high - low
            })
            .min()
            .unwrap_or(0);
        if tall <= smallest as f32 {
            break;
        }
        bands -= 1;
    }
    (bands, if bands > 1 { pad } else { 0 })
}

/// True when `matrix` is singular (zero area, e.g. `scaleX(0)` or `scale(0)`),
/// so its group paints no pixels and can be culled.
fn is_singular(m: [f32; 6]) -> bool {
    (m[0] * m[3] - m[1] * m[2]).abs() < 1e-6
}

/// Translation offset when `matrix` is a pure 2D translation (no scale,
/// rotation or skew), which can be applied as a coordinate shift instead of
/// an offscreen layer.
fn is_translation(m: [f32; 6]) -> Option<(f32, f32)> {
    ((m[0] - 1.).abs() < 1e-6
        && m[1].abs() < 1e-6
        && m[2].abs() < 1e-6
        && (m[3] - 1.).abs() < 1e-6)
        .then_some((m[4], m[5]))
}

/// Axis-aligned bounding box of `r` after applying affine `m`.
fn transform_rect(m: [f32; 6], r: Rect) -> Rect {
    let corners = [
        (r.x, r.y),
        (r.x + r.width, r.y),
        (r.x, r.y + r.height),
        (r.x + r.width, r.y + r.height),
    ];
    let (mut x0, mut y0) = (f32::INFINITY, f32::INFINITY);
    let (mut x1, mut y1) = (f32::NEG_INFINITY, f32::NEG_INFINITY);
    for (cx, cy) in corners {
        let tx = m[0] * cx + m[2] * cy + m[4];
        let ty = m[1] * cx + m[3] * cy + m[5];
        x0 = x0.min(tx);
        y0 = y0.min(ty);
        x1 = x1.max(tx);
        y1 = y1.max(ty);
    }
    Rect {
        x: x0,
        y: y0,
        width: (x1 - x0).max(0.),
        height: (y1 - y0).max(0.),
    }
}

/// How far filters in `list` spread pixels (nested ones add up) and the
/// largest size of a transformed group's content in its own coordinates,
/// or None when a band cannot know what a layer reads (a spreading filter
/// inside a transform, a transform around moving content).
fn band_reach(
    list: &DisplayList,
    height: u32,
    page_scroll: f32,
    offsets: &ScrollOffsets,
) -> Option<(u32, (f32, f32))> {
    let viewport = Rect {
        x: 0.,
        y: 0.,
        width: list.width as f32,
        height: height as f32,
    };
    let mut clips = vec![viewport];
    let mut shifts = Shifts::new(page_scroll);
    // Open filters (their spread), non-translation transforms (None), and
    // pure-translation transforms (Some(0)).
    let mut open: Vec<Option<u32>> = Vec::new();
    let mut transform_shifts: Vec<bool> = Vec::new();
    let (mut spread, mut pad, mut size) = (0u32, 0u32, (0f32, 0f32));
    let mut index = 0usize;
    while index < list.items.len() {
        let clip = *clips.last().expect("clip stack never empties");
        let (scroll_x, scroll_y) = shifts.scroll();
        let scrolled = |r: &Rect| Rect {
            x: r.x - scroll_x,
            y: r.y - scroll_y,
            ..*r
        };
        let item = &list.items[index];
        match item {
            DisplayItem::PushSticky { sticky, container } => {
                shifts.push(sticky_shift(sticky, *container, page_scroll, height as f32));
            }
            DisplayItem::PushFixed => shifts.push((0., page_scroll)),
            DisplayItem::PushScroll { node } => shifts.push_scroll(*node, offsets),
            DisplayItem::PopSticky | DisplayItem::PopScroll => shifts.pop(),
            DisplayItem::PushClip { rect, .. } => {
                let next = clip.intersect(scrolled(rect));
                if next.width <= 0. || next.height <= 0. {
                    index = skip_group(
                        &list.items,
                        index + 1,
                        |i| matches!(i, DisplayItem::PushClip { .. }),
                        |i| matches!(i, DisplayItem::PopClip),
                    );
                    continue;
                }
                clips.push(next);
            }
            DisplayItem::PopClip => {
                if clips.len() > 1 {
                    clips.pop();
                }
            }
            DisplayItem::PushOpacity { opacity } if *opacity <= 0. => {
                index = skip_group(
                    &list.items,
                    index + 1,
                    |i| matches!(i, DisplayItem::PushOpacity { .. }),
                    |i| matches!(i, DisplayItem::PopOpacity),
                );
                continue;
            }
            DisplayItem::PushFilter { filters } => {
                let margin = filter_margin(filters) as u32;
                if margin > 0 && open.contains(&None) {
                    return None;
                }
                spread += margin;
                pad = pad.max(spread);
                open.push(Some(margin));
            }
            DisplayItem::PushTransform { matrix } => {
                if clip.width <= 0. || clip.height <= 0. || is_singular(*matrix) {
                    index = group_end(&list.items, index + 1) + 1;
                    continue;
                }
                if let Some((tx, ty)) = is_translation(*matrix) {
                    shifts.push((tx, ty));
                    transform_shifts.push(true);
                    open.push(Some(0));
                    index += 1;
                    continue;
                }
                let end = group_end(&list.items, index + 1);
                let (moving, filter_pad) = transform_group_scan(
                    &list.items[index + 1..end],
                    offsets,
                    page_scroll,
                    height as f32,
                );
                let has_filter = filter_pad > 0;
                let content = group_bounds(&list.items, index + 1);
                if !moving && !has_filter {
                    let m = to_viewport(*matrix, scroll_x, scroll_y);
                    let visible = content.is_some_and(|c| {
                        let b = clip.intersect(transform_rect(m, scrolled(&c)));
                        b.width > 0. && b.height > 0.
                    });
                    if !visible {
                        index = end + 1;
                        continue;
                    }
                }
                if moving {
                    return None;
                }
                if let Some(content) = content {
                    size = (size.0.max(content.width), size.1.max(content.height));
                }
                transform_shifts.push(false);
                open.push(None);
            }
            DisplayItem::PopFilter => {
                if let Some(Some(margin)) = open.pop() {
                    spread -= margin;
                }
            }
            DisplayItem::PopTransform => {
                if transform_shifts.pop() == Some(true) {
                    shifts.pop();
                }
                if let Some(Some(margin)) = open.pop() {
                    spread -= margin;
                }
            }
            _ => {}
        }
        index += 1;
    }
    // Rounding when the layer is placed: a pixel either way.
    Some((pad, (size.0.ceil() + 2., size.1.ceil() + 2.)))
}

/// Whether any range of viewport rows rasterizes on its own without
/// padding (no item reads pixels painted outside the rows).
fn rows_local(list: &DisplayList) -> bool {
    list.items.iter().all(|item| match item {
        DisplayItem::PushTransform { .. } => false,
        DisplayItem::PushFilter { filters } => !filters.iter().any(|filter| {
            matches!(
                filter,
                super::FilterOp::Blur(_) | super::FilterOp::DropShadow { .. }
            )
        }),
        _ => true,
    })
}

/// The viewport rows `[top, bottom)` showing the images `changed` picks,
/// or None when one of them moves at raster time (inside a transform,
/// scroll container or sticky box) or the list cannot raster by rows.
pub fn image_rows(
    list: &DisplayList,
    height: u32,
    page_scroll: f32,
    changed: impl Fn(usize) -> bool,
) -> Option<Vec<(u32, u32)>> {
    let page_scroll = snap_scroll(page_scroll);
    if !rows_local(list) {
        return None;
    }
    // Open boxes that move their content: 0 none, else a count; fixed boxes
    // do not scroll with the page.
    let (mut moving, mut fixed) = (0u32, Vec::<bool>::new());
    let mut rows = Vec::new();
    for item in &list.items {
        match item {
            DisplayItem::PushTransform { .. } | DisplayItem::PushScroll { .. } => moving += 1,
            DisplayItem::PopTransform | DisplayItem::PopScroll => moving = moving.saturating_sub(1),
            DisplayItem::PushSticky { .. } => fixed.push(false),
            DisplayItem::PushFixed => fixed.push(true),
            DisplayItem::PopSticky => {
                fixed.pop();
            }
            DisplayItem::Image { rect, image } if changed(*image) => {
                if moving > 0 || fixed.iter().any(|f| !f) {
                    return None;
                }
                let scroll = if fixed.is_empty() { page_scroll } else { 0. };
                let top = (rect.y - scroll).floor().clamp(0., height as f32) as u32;
                let bottom = (rect.y + rect.height - scroll)
                    .ceil()
                    .clamp(0., height as f32) as u32;
                if bottom > top {
                    rows.push((top, bottom));
                }
            }
            _ => {}
        }
    }
    Some(rows)
}

/// Rasterizes only the rows `[top, bottom)` of `image` (a raster of
/// `list` at this scroll) again, as when only images in them changed.
pub fn rerasterize_rows(
    list: &DisplayList,
    image: &mut RgbaImage,
    page_scroll: f32,
    offsets: &ScrollOffsets,
    (top, bottom): (u32, u32),
) {
    let page_scroll = snap_scroll(page_scroll);
    let height = image.height();
    let bottom = bottom.min(height);
    if top >= bottom || image.width() != list.width {
        return;
    }
    let part = rasterize_band(list, height, page_scroll, offsets, top, bottom - top);
    let row = list.width as usize * 4;
    let pixels: &mut [u8] = image;
    pixels[top as usize * row..bottom as usize * row].copy_from_slice(part.as_raw());
}

/// Updates the pixels of `image` (a raster of `list` at `page_scroll`) where
/// any image selected by `changed` paints, without re-rasterizing the rest of
/// the viewport. Returns `false` if a changed image is affected by a
/// non-translation transform or spreading filter and needs a full raster.
pub fn rerasterize_images(
    list: &DisplayList,
    image: &mut RgbaImage,
    page_scroll: f32,
    offsets: &ScrollOffsets,
    changed: impl Fn(usize) -> bool,
) -> bool {
    let page_scroll = snap_scroll(page_scroll);
    let (width, height) = image.dimensions();
    if width != list.width || height == 0 {
        return false;
    }
    let viewport = Rect {
        x: 0.,
        y: 0.,
        width: width as f32,
        height: height as f32,
    };
    let mut clips = vec![viewport];
    let mut shifts = Shifts::new(page_scroll);
    // For each open transform: true if non-translation (non-local), false if pure translation.
    let mut transforms: Vec<bool> = Vec::new();
    // For each open spreading filter: (margin, screen bounds of items painted inside).
    let mut filters: Vec<(u32, Option<Rect>)> = Vec::new();
    let mut filter_rects: Vec<(u32, Rect)> = Vec::new();
    let mut non_local_depth = 0usize;
    let mut non_local_rects: Vec<(Rect, f32, f32)> = Vec::new();
    let mut unbounded_clips: Vec<Rect> = Vec::new();
    let mut dirty: Vec<(u32, u32, u32, u32)> = Vec::new();
    let trace = std::env::var_os("AERO_TRACE").is_some();

    let add_filter_bound = |filters: &mut [(u32, Option<Rect>)], r: Rect| {
        if r.width <= 0. || r.height <= 0. {
            return;
        }
        for (margin, bounds) in filters.iter_mut() {
            if *margin == 0 {
                continue;
            }
            *bounds = Some(match *bounds {
                Some(b) => Rect {
                    x: b.x.min(r.x),
                    y: b.y.min(r.y),
                    width: (b.x + b.width).max(r.x + r.width) - b.x.min(r.x),
                    height: (b.y + b.height).max(r.y + r.height) - b.y.min(r.y),
                },
                None => r,
            });
        }
    };

    let mut index = 0usize;
    while index < list.items.len() {
        let item = &list.items[index];
        let clip = *clips.last().expect("clip stack never empties");
        let (scroll_x, scroll_y) = shifts.scroll();
        let scrolled = |r: &Rect| Rect {
            x: r.x - scroll_x,
            y: r.y - scroll_y,
            ..*r
        };
        match item {
            DisplayItem::PushSticky { sticky, container } => {
                shifts.push(sticky_shift(sticky, *container, page_scroll, height as f32))
            }
            DisplayItem::PushFixed => shifts.push((0., page_scroll)),
            DisplayItem::PushScroll { node } => shifts.push_scroll(*node, offsets),
            DisplayItem::PopSticky | DisplayItem::PopScroll => shifts.pop(),
            DisplayItem::PushClip { rect, .. } => {
                let next = clip.intersect(scrolled(rect));
                if next.width <= 0. || next.height <= 0. {
                    index = skip_group(
                        &list.items,
                        index + 1,
                        |i| matches!(i, DisplayItem::PushClip { .. }),
                        |i| matches!(i, DisplayItem::PopClip),
                    );
                    continue;
                }
                clips.push(next);
            }
            DisplayItem::PopClip => {
                if clips.len() > 1 {
                    clips.pop();
                }
            }
            DisplayItem::PushOpacity { opacity } => {
                if *opacity <= 0. || clip.width <= 0. || clip.height <= 0. {
                    index = skip_group(
                        &list.items,
                        index + 1,
                        |i| matches!(i, DisplayItem::PushOpacity { .. }),
                        |i| matches!(i, DisplayItem::PopOpacity),
                    );
                    continue;
                }
            }
            DisplayItem::PushTransform { matrix } => {
                if clip.width <= 0. || clip.height <= 0. || is_singular(*matrix) {
                    index = group_end(&list.items, index + 1) + 1;
                    continue;
                }
                if let Some((tx, ty)) = is_translation(*matrix) {
                    shifts.push((tx, ty));
                    transforms.push(false);
                } else {
                    let end = group_end(&list.items, index + 1);
                    let (moving, max_filter_margin) = transform_group_scan(
                        &list.items[index + 1..end],
                        offsets,
                        page_scroll,
                        height as f32,
                    );
                    if moving {
                        non_local_depth += 1;
                        transforms.push(true);
                        unbounded_clips.push(clip);
                    } else if let Some(mut content) = group_bounds(&list.items, index + 1) {
                        if max_filter_margin > 0 {
                            let pad = max_filter_margin as f32;
                            content.x -= pad;
                            content.y -= pad;
                            content.width += 2. * pad;
                            content.height += 2. * pad;
                        }
                        let m = to_viewport(*matrix, scroll_x, scroll_y);
                        let bounds = clip.intersect(transform_rect(m, scrolled(&content)));
                        if bounds.width <= 0. || bounds.height <= 0. {
                            index = end + 1;
                            continue;
                        }
                        non_local_depth += 1;
                        transforms.push(true);
                        non_local_rects.push((
                            bounds,
                            content.width.ceil() + 2.,
                            content.height.ceil() + 2.,
                        ));
                        if !filters.is_empty() {
                            add_filter_bound(&mut filters, bounds);
                        }
                    } else {
                        index = end + 1;
                        continue;
                    }
                }
            }
            DisplayItem::PopTransform => {
                if transforms.pop() == Some(true) {
                    non_local_depth = non_local_depth.saturating_sub(1);
                } else {
                    shifts.pop();
                }
            }
            DisplayItem::PushFilter { filters: ops } => {
                let margin = filter_margin(ops) as u32;
                filters.push((margin, None));
                if margin > 0 {
                    non_local_depth += 1;
                }
            }
            DisplayItem::PopFilter => {
                if let Some((margin, bounds)) = filters.pop()
                    && margin > 0
                {
                    non_local_depth = non_local_depth.saturating_sub(1);
                    if let Some(b) = bounds {
                        let m = margin as f32;
                        let expanded = Rect {
                            x: b.x - m,
                            y: b.y - m,
                            width: b.width + 2. * m,
                            height: b.height + 2. * m,
                        };
                        filter_rects.push((margin, expanded));
                    }
                }
            }
            DisplayItem::Image { rect, image: idx } if changed(*idx) => {
                if non_local_depth > 0 {
                    if trace {
                        eprintln!("rerasterize_images fallback: non_local_depth={non_local_depth}");
                    }
                    return false;
                }
                let r = clip.intersect(scrolled(rect));
                if r.width > 0. && r.height > 0. {
                    let x0 = r.x.floor().clamp(0., width as f32) as u32;
                    let y0 = r.y.floor().clamp(0., height as f32) as u32;
                    let x1 = (r.x + r.width).ceil().clamp(0., width as f32) as u32;
                    let y1 = (r.y + r.height).ceil().clamp(0., height as f32) as u32;
                    if x1 > x0 && y1 > y0 {
                        dirty.push((x0, y0, x1, y1));
                    }
                }
            }
            _ if !filters.is_empty() && clip.width > 0. && clip.height > 0. => {
                match item {
                    DisplayItem::Rect { rect: r, .. }
                    | DisplayItem::RoundedRect { rect: r, .. }
                    | DisplayItem::Quad { rect: r, .. }
                    | DisplayItem::RoundedBorder { outer: r, .. }
                    | DisplayItem::MaskedColor { rect: r, .. }
                    | DisplayItem::Image { rect: r, .. }
                    | DisplayItem::LinearGradient { rect: r, .. } => {
                        add_filter_bound(&mut filters, clip.intersect(scrolled(r)));
                    }
                    DisplayItem::BoxShadow {
                        rect: r,
                        offset,
                        blur,
                        spread,
                        ..
                    } => {
                        let reach = blur.abs() * 2. + spread.abs();
                        let s = Rect {
                            x: r.x + offset.0 - reach,
                            y: r.y + offset.1 - reach,
                            width: r.width + reach * 2.,
                            height: r.height + reach * 2.,
                        };
                        add_filter_bound(&mut filters, clip.intersect(scrolled(&s)));
                    }
                    DisplayItem::Text {
                        x,
                        baseline,
                        text,
                        size,
                        ..
                    } => {
                        let r = Rect {
                            x: *x,
                            y: baseline - size,
                            width: text.len() as f32 * size * 0.8 + size,
                            height: size * 2.,
                        };
                        add_filter_bound(&mut filters, clip.intersect(scrolled(&r)));
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        index += 1;
    }
    if dirty.is_empty() {
        return true;
    }
    let full_row = width as usize * 4;
    let dst_pixels: &mut [u8] = image;
    let mut dirty_plans: Vec<(u32, u32, u32, u32, u32, f32)> = Vec::with_capacity(dirty.len());
    for &(x0, y0, x1, y1) in &dirty {
        let d = Rect {
            x: x0 as f32,
            y: y0 as f32,
            width: (x1 - x0) as f32,
            height: (y1 - y0) as f32,
        };
        let pad: u32 = filter_rects
            .iter()
            .filter(|(_, r)| {
                let i = d.intersect(*r);
                i.width > 0. && i.height > 0.
            })
            .map(|(m, _)| *m)
            .sum();
        let px0 = x0.saturating_sub(pad);
        let py0 = y0.saturating_sub(pad);
        let px1 = x1.saturating_add(pad).min(width);
        let py1 = y1.saturating_add(pad).min(height);
        let pd = Rect {
            x: px0 as f32,
            y: py0 as f32,
            width: (px1 - px0) as f32,
            height: (py1 - py0) as f32,
        };
        if unbounded_clips.iter().any(|c| {
            let i = pd.intersect(*c);
            i.width > 0. && i.height > 0.
        }) {
            if trace {
                eprintln!("rerasterize_images fallback: unbounded clip intersects dirty {pd:?}");
            }
            return false;
        }
        let (mut need_w, mut need_h) = (0f32, 0f32);
        for &(r, tw, th) in &non_local_rects {
            let i = pd.intersect(r);
            if i.width > 0. && i.height > 0. {
                need_w = need_w.max(tw);
                need_h = need_h.max(th);
            }
        }
        if need_w > (px1 - px0) as f32 || need_h > (py1 - py0) as f32 {
            if trace {
                eprintln!(
                    "rerasterize_images fallback: need=({need_w},{need_h}) > dirty=({},{})",
                    px1 - px0,
                    py1 - py0
                );
            }
            return false;
        }
        dirty_plans.push((x0, y0, x1, y1, pad, need_h));
    }
    for (x0, y0, x1, y1, pad, need_h) in dirty_plans {
        let px0 = x0.saturating_sub(pad);
        let px1 = x1.saturating_add(pad).min(width);
        let pw = px1 - px0;
        let skip_x = (x0 - px0) as usize * 4;
        let copy_row = (x1 - x0) as usize * 4;
        let rh = y1 - y0;
        let mut bands = if pw * rh >= 65_536 && rh >= 64 {
            super::cores().min((rh / 32).max(1) as usize)
        } else {
            1
        };
        while bands > 1 && need_h > 0. {
            let band = rh.div_ceil(bands as u32);
            let smallest = (y0..y1)
                .step_by(band as usize)
                .map(|top| {
                    let rows = band.min(y1 - top);
                    let (low, high) = padded_band(top, rows, pad, height);
                    high - low
                })
                .min()
                .unwrap_or(0);
            if need_h <= smallest as f32 {
                break;
            }
            bands -= 1;
        }
        let blit = |dst: &mut [u8], top: u32, skip_y: u32, rows: u32, part: &RgbaImage| {
            let part_row = pw as usize * 4;
            let src = part.as_raw();
            for r in 0..rows as usize {
                let dst_off = (top as usize + r) * full_row + x0 as usize * 4;
                let src_off = (skip_y as usize + r) * part_row + skip_x;
                dst[dst_off..dst_off + copy_row]
                    .copy_from_slice(&src[src_off..src_off + copy_row]);
            }
        };
        if bands <= 1 {
            let (low, high) = padded_band(y0, rh, pad, height);
            let part = rasterize_rect(list, height, page_scroll, offsets, px0, low, pw, high - low);
            blit(dst_pixels, y0, y0 - low, rh, &part);
        } else {
            let band = rh.div_ceil(bands as u32);
            let tops: Vec<u32> = (y0..y1).step_by(band as usize).collect();
            let parts = super::parallel_map(&tops, |&top| {
                let rows = band.min(y1 - top);
                let (low, high) = padded_band(top, rows, pad, height);
                (
                    top,
                    top - low,
                    rows,
                    rasterize_rect(list, height, page_scroll, offsets, px0, low, pw, high - low),
                )
            });
            for (top, skip_y, rows, part) in parts {
                blit(dst_pixels, top, skip_y, rows, &part);
            }
        }
    }
    true
}

/// Shifts `image` (a raster of `list` at `old_scroll`) to `new_scroll` by
/// moving the already-rasterized rows and re-rasterizing only the newly
/// exposed strip plus any fixed/sticky bands. Returns `false` if a full
/// raster is needed (large scroll or incompatible transforms). Both
/// `old_scroll` and `new_scroll` are snapped to integer physical pixels via
/// [`snap_scroll`], matching [`rasterize_scrolled`] identically.
pub fn scroll_image(
    list: &DisplayList,
    image: &mut RgbaImage,
    old_scroll: f32,
    new_scroll: f32,
    offsets: &ScrollOffsets,
) -> bool {
    let (width, height) = image.dimensions();
    if width != list.width || height == 0 || !old_scroll.is_finite() || !new_scroll.is_finite() {
        return false;
    }
    let old_scroll = snap_scroll(old_scroll);
    let new_scroll = snap_scroll(new_scroll);
    let delta = new_scroll - old_scroll;
    if !delta.is_finite() || delta.abs() >= height as f32 {
        return false;
    }
    let dy = delta.round() as i32;
    if dy == 0 {
        return true;
    }
    let abs_dy = dy.unsigned_abs();
    if abs_dy >= height {
        return false;
    }
    let Some((pad, (wide, tall))) = band_reach(list, height, new_scroll, offsets) else {
        return false;
    };
    if wide > width as f32 || tall > height as f32 {
        return false;
    }
    let viewport = Rect {
        x: 0.,
        y: 0.,
        width: width as f32,
        height: height as f32,
    };
    // Collect row ranges affected by fixed or sticky content at either scroll
    // position (their old pixels were shifted with the page, and their new
    // position needs fresh pixels).
    let mut dirty: Vec<(u32, u32)> = Vec::new();
    let add_band = |dirty: &mut Vec<(u32, u32)>, top: u32, bottom: u32| {
        let t = top.saturating_sub(pad);
        let b = bottom.saturating_add(pad).min(height);
        if b > t {
            dirty.push((t, b));
        }
    };
    if dy > 0 {
        add_band(&mut dirty, height - abs_dy, height);
    } else {
        add_band(&mut dirty, 0, abs_dy);
    }
    // Check for fixed/sticky groups and record their vertical spans at both scrolls.
    let mut collect_fixed_sticky = |page_scroll: f32, shift_by: i32| {
        let mut clips = vec![viewport];
        let mut shifts = Shifts::new(page_scroll);
        let mut pinned_depth = 0usize;
        let mut transforms: Vec<bool> = Vec::new();
        let mut index = 0usize;
        while index < list.items.len() {
            let item = &list.items[index];
            let clip = *clips.last().expect("clip stack never empties");
            let (scroll_x, scroll_y) = shifts.scroll();
            let scrolled = |r: &Rect| Rect {
                x: r.x - scroll_x,
                y: r.y - scroll_y,
                ..*r
            };
            match item {
                DisplayItem::PushSticky { sticky, container } => {
                    shifts.push(sticky_shift(sticky, *container, page_scroll, height as f32));
                    pinned_depth += 1;
                }
                DisplayItem::PushFixed => {
                    shifts.push((0., page_scroll));
                    pinned_depth += 1;
                }
                DisplayItem::PopSticky => {
                    shifts.pop();
                    pinned_depth = pinned_depth.saturating_sub(1);
                }
                DisplayItem::PushScroll { node } => shifts.push_scroll(*node, offsets),
                DisplayItem::PopScroll => shifts.pop(),
                DisplayItem::PushClip { rect, .. } => {
                    let next = clip.intersect(scrolled(rect));
                    if next.width <= 0. || next.height <= 0. {
                        index = skip_group(
                            &list.items,
                            index + 1,
                            |i| matches!(i, DisplayItem::PushClip { .. }),
                            |i| matches!(i, DisplayItem::PopClip),
                        );
                        continue;
                    }
                    clips.push(next);
                }
                DisplayItem::PopClip => {
                    if clips.len() > 1 {
                        clips.pop();
                    }
                }
                DisplayItem::PushTransform { matrix } => {
                    if let Some((tx, ty)) = is_translation(*matrix) {
                        shifts.push((tx, ty));
                        transforms.push(false);
                    } else {
                        transforms.push(true);
                    }
                }
                DisplayItem::PopTransform => {
                    if transforms.pop() == Some(false) {
                        shifts.pop();
                    }
                }
                _ if pinned_depth > 0 => {
                    let r = match item {
                        DisplayItem::Rect { rect: r, .. }
                        | DisplayItem::RoundedRect { rect: r, .. }
                        | DisplayItem::Quad { rect: r, .. }
                        | DisplayItem::RoundedBorder { outer: r, .. }
                        | DisplayItem::MaskedColor { rect: r, .. }
                        | DisplayItem::BackgroundImage { rect: r, .. }
                        | DisplayItem::Image { rect: r, .. }
                        | DisplayItem::LinearGradient { rect: r, .. } => {
                            Some(clip.intersect(scrolled(r)))
                        }
                        DisplayItem::BoxShadow {
                            rect: r,
                            offset,
                            blur,
                            spread,
                            ..
                        } => {
                            let reach = blur.abs() * 2. + spread.abs();
                            let s = Rect {
                                x: r.x + offset.0 - reach,
                                y: r.y + offset.1 - reach,
                                width: r.width + reach * 2.,
                                height: r.height + reach * 2.,
                            };
                            Some(clip.intersect(scrolled(&s)))
                        }
                        DisplayItem::Text {
                            x,
                            baseline,
                            text,
                            size,
                            ..
                        } => {
                            let r = Rect {
                                x: *x,
                                y: baseline - size,
                                width: text.len() as f32 * size * 0.8 + size,
                                height: size * 2.,
                            };
                            Some(clip.intersect(scrolled(&r)))
                        }
                        _ => None,
                    };
                    if let Some(r) = r
                        && r.width > 0.
                        && r.height > 0.
                    {
                        let t = (r.y.floor() as i32 + shift_by).clamp(0, height as i32) as u32;
                        let b =
                            ((r.y + r.height).ceil() as i32 + shift_by).clamp(0, height as i32)
                                as u32;
                        if b > t {
                            add_band(&mut dirty, t, b);
                        }
                    }
                }
                _ => {}
            }
            index += 1;
        }
    };
    // Old fixed/sticky pixels moved by -dy when we shift the framebuffer, so
    // both their shifted position and their new position need fresh pixels.
    collect_fixed_sticky(old_scroll, -dy);
    collect_fixed_sticky(new_scroll, 0);

    // Merge overlapping dirty row ranges.
    dirty.sort_unstable();
    let mut merged: Vec<(u32, u32)> = Vec::new();
    for (t, b) in dirty {
        if let Some(last) = merged.last_mut()
            && t <= last.1
        {
            last.1 = last.1.max(b);
        } else {
            merged.push((t, b));
        }
    }
    let dirty_rows: u32 = merged.iter().map(|(t, b)| b - t).sum();
    if dirty_rows >= height * 3 / 4 {
        return false;
    }
    // Check that every dirty band's padded canvas fits the largest transformed group.
    if tall > 2. {
        for &(t, b) in &merged {
            let (low, high) = padded_band(t, b - t, pad, height);
            if ((high - low) as f32) < tall {
                return false;
            }
        }
    }

    // Shift existing pixels vertically by -dy rows.
    let row_bytes = width as usize * 4;
    let pixels: &mut [u8] = image;
    let shift = abs_dy as usize * row_bytes;
    let total = height as usize * row_bytes;
    if dy > 0 {
        pixels.copy_within(shift..total, 0);
    } else {
        pixels.copy_within(0..total - shift, shift);
    }

    // Re-rasterize only the dirty row bands at `new_scroll`.
    for (t, b) in merged {
        let rows = b - t;
        let bands = if rows >= 96 && tall <= 2. {
            super::cores().min((rows / 48).max(1) as usize)
        } else {
            1
        };
        if bands <= 1 {
            let (low, high) = padded_band(t, rows, pad, height);
            let part = rasterize_band(list, height, new_scroll, offsets, low, high - low);
            let skip = (t - low) as usize * row_bytes;
            let len = rows as usize * row_bytes;
            pixels[t as usize * row_bytes..b as usize * row_bytes]
                .copy_from_slice(&part.as_raw()[skip..skip + len]);
        } else {
            let band = rows.div_ceil(bands as u32);
            let tops: Vec<u32> = (t..b).step_by(band as usize).collect();
            let parts = super::parallel_map(&tops, |&top| {
                let count = band.min(b - top);
                let (low, high) = padded_band(top, count, pad, height);
                (
                    top,
                    top - low,
                    count,
                    rasterize_band(list, height, new_scroll, offsets, low, high - low),
                )
            });
            for (top, skip_y, count, part) in parts {
                let skip = skip_y as usize * row_bytes;
                let len = count as usize * row_bytes;
                pixels[top as usize * row_bytes..(top + count) as usize * row_bytes]
                    .copy_from_slice(&part.as_raw()[skip..skip + len]);
            }
        }
    }
    true
}

/// Whether two display items paint identically (ignoring non-painting items
/// like `HitRegion`, `Anchor`, and `BoxFragment`).
fn item_paint_eq(old: &DisplayList, a: &DisplayItem, new: &DisplayList, b: &DisplayItem) -> bool {
    use DisplayItem as D;
    let img_eq = |i: usize, j: usize| match (old.images.get(i), new.images.get(j)) {
        (Some(x), Some(y)) => std::sync::Arc::ptr_eq(x, y),
        (None, None) => true,
        _ => false,
    };
    let rect_eq = |r1: &Rect, r2: &Rect| {
        r1.x.to_bits() == r2.x.to_bits()
            && r1.y.to_bits() == r2.y.to_bits()
            && r1.width.to_bits() == r2.width.to_bits()
            && r1.height.to_bits() == r2.height.to_bits()
    };
    let radii_eq = |a: &[(f32, f32); 4], b: &[(f32, f32); 4]| {
        a.iter()
            .zip(b)
            .all(|(x, y)| x.0.to_bits() == y.0.to_bits() && x.1.to_bits() == y.1.to_bits())
    };
    match (a, b) {
        (
            D::HitRegion { .. } | D::Anchor { .. } | D::BoxFragment { .. },
            D::HitRegion { .. } | D::Anchor { .. } | D::BoxFragment { .. },
        ) => true,
        (D::Rect { rect: r1, color: c1 }, D::Rect { rect: r2, color: c2 }) => {
            c1 == c2 && rect_eq(r1, r2)
        }
        (
            D::RoundedRect {
                rect: r1,
                radii: ra1,
                color: c1,
            },
            D::RoundedRect {
                rect: r2,
                radii: ra2,
                color: c2,
            },
        ) => c1 == c2 && rect_eq(r1, r2) && radii_eq(ra1, ra2),
        (
            D::Text {
                x: x1,
                baseline: b1,
                text: t1,
                size: s1,
                face: f1,
                color: c1,
                letter_spacing: l1,
                ..
            },
            D::Text {
                x: x2,
                baseline: b2,
                text: t2,
                size: s2,
                face: f2,
                color: c2,
                letter_spacing: l2,
                ..
            },
        ) => {
            c1 == c2
                && x1.to_bits() == x2.to_bits()
                && b1.to_bits() == b2.to_bits()
                && s1.to_bits() == s2.to_bits()
                && l1.to_bits() == l2.to_bits()
                && f1 == f2
                && (std::sync::Arc::ptr_eq(t1, t2) || t1 == t2)
        }
        (D::Image { rect: r1, image: i1 }, D::Image { rect: r2, image: i2 }) => {
            rect_eq(r1, r2) && img_eq(*i1, *i2)
        }
        (
            D::BackgroundImage {
                rect: r1,
                radii: ra1,
                image: i1,
                origin: o1,
                tile: t1,
                repeat: rep1,
            },
            D::BackgroundImage {
                rect: r2,
                radii: ra2,
                image: i2,
                origin: o2,
                tile: t2,
                repeat: rep2,
            },
        ) => {
            rep1 == rep2
                && rect_eq(r1, r2)
                && radii_eq(ra1, ra2)
                && o1.0.to_bits() == o2.0.to_bits()
                && o1.1.to_bits() == o2.1.to_bits()
                && t1.0.to_bits() == t2.0.to_bits()
                && t1.1.to_bits() == t2.1.to_bits()
                && img_eq(*i1, *i2)
        }
        (
            D::MaskedColor {
                rect: r1,
                image: i1,
                origin: o1,
                tile: t1,
                repeat: rep1,
                color: c1,
            },
            D::MaskedColor {
                rect: r2,
                image: i2,
                origin: o2,
                tile: t2,
                repeat: rep2,
                color: c2,
            },
        ) => {
            c1 == c2
                && rep1 == rep2
                && rect_eq(r1, r2)
                && o1.0.to_bits() == o2.0.to_bits()
                && o1.1.to_bits() == o2.1.to_bits()
                && t1.0.to_bits() == t2.0.to_bits()
                && t1.1.to_bits() == t2.1.to_bits()
                && img_eq(*i1, *i2)
        }
        (
            D::PushClip {
                rect: r1,
                radii: rad1,
            },
            D::PushClip {
                rect: r2,
                radii: rad2,
            },
        ) => {
            rect_eq(r1, r2)
                && rad1
                    .iter()
                    .zip(rad2)
                    .all(|((x1, y1), (x2, y2))| x1.to_bits() == x2.to_bits() && y1.to_bits() == y2.to_bits())
        }
        (D::PopClip, D::PopClip)
        | (D::PopOpacity, D::PopOpacity)
        | (D::PopTransform, D::PopTransform)
        | (D::PopFilter, D::PopFilter)
        | (D::PopSticky, D::PopSticky)
        | (D::PushFixed, D::PushFixed)
        | (D::PopScroll, D::PopScroll) => true,
        (D::PushOpacity { opacity: o1 }, D::PushOpacity { opacity: o2 }) => {
            o1.to_bits() == o2.to_bits()
        }
        (D::PushTransform { matrix: m1 }, D::PushTransform { matrix: m2 }) => {
            m1.iter().zip(m2).all(|(x, y)| x.to_bits() == y.to_bits())
        }
        (D::PushScroll { node: n1 }, D::PushScroll { node: n2 }) => n1 == n2,
        (
            D::PushSticky {
                sticky: s1,
                container: c1,
            },
            D::PushSticky {
                sticky: s2,
                container: c2,
            },
        ) => s1 == s2 && c1 == c2,
        (D::PushFilter { filters: f1 }, D::PushFilter { filters: f2 }) => f1 == f2,
        (
            D::RoundedBorder {
                outer: o1,
                outer_radii: or1,
                inner: i1,
                inner_radii: ir1,
                color: c1,
            },
            D::RoundedBorder {
                outer: o2,
                outer_radii: or2,
                inner: i2,
                inner_radii: ir2,
                color: c2,
            },
        ) => {
            c1 == c2
                && rect_eq(o1, o2)
                && rect_eq(i1, i2)
                && radii_eq(or1, or2)
                && radii_eq(ir1, ir2)
        }
        (
            D::Quad {
                rect: r1,
                points: p1,
                color: c1,
            },
            D::Quad {
                rect: r2,
                points: p2,
                color: c2,
            },
        ) => {
            c1 == c2
                && rect_eq(r1, r2)
                && p1
                    .iter()
                    .zip(p2)
                    .all(|(x, y)| x.0.to_bits() == y.0.to_bits() && x.1.to_bits() == y.1.to_bits())
        }
        (
            D::BoxShadow {
                rect: r1,
                radii: ra1,
                offset: o1,
                blur: b1,
                spread: s1,
                color: c1,
                inset: i1,
            },
            D::BoxShadow {
                rect: r2,
                radii: ra2,
                offset: o2,
                blur: b2,
                spread: s2,
                color: c2,
                inset: i2,
            },
        ) => {
            c1 == c2
                && i1 == i2
                && rect_eq(r1, r2)
                && radii_eq(ra1, ra2)
                && o1.0.to_bits() == o2.0.to_bits()
                && o1.1.to_bits() == o2.1.to_bits()
                && b1.to_bits() == b2.to_bits()
                && s1.to_bits() == s2.to_bits()
        }
        (
            D::LinearGradient {
                rect: r1,
                radii: ra1,
                direction: d1,
                stops: s1,
                repeating: rep1,
            },
            D::LinearGradient {
                rect: r2,
                radii: ra2,
                direction: d2,
                stops: s2,
                repeating: rep2,
            },
        ) => {
            rep1 == rep2
                && rect_eq(r1, r2)
                && radii_eq(ra1, ra2)
                && d1.0.to_bits() == d2.0.to_bits()
                && d1.1.to_bits() == d2.1.to_bits()
                && s1.len() == s2.len()
                && s1
                    .iter()
                    .zip(s2)
                    .all(|(x, y)| x.0.to_bits() == y.0.to_bits() && x.1 == y.1)
        }
        _ => false,
    }
}

/// Updates `image` (a raster of `old` at `page_scroll` and `offsets`) to match
/// `new` by re-rasterizing only the bounding box of display items that changed
/// between `old` and `new`. Returns `false` if a full raster is needed.
pub fn rerasterize_diff(
    old: &DisplayList,
    new: &DisplayList,
    image: &mut RgbaImage,
    page_scroll: f32,
    offsets: &ScrollOffsets,
) -> bool {
    let page_scroll = snap_scroll(page_scroll);
    let (width, height) = image.dimensions();
    if width != new.width || old.width != new.width || height == 0 {
        return false;
    }
    let old_len = old.items.len();
    let new_len = new.items.len();
    let min_len = old_len.min(new_len);
    let mut prefix = 0usize;
    while prefix < min_len && item_paint_eq(old, &old.items[prefix], new, &new.items[prefix]) {
        prefix += 1;
    }
    if prefix == old_len && prefix == new_len {
        return true;
    }
    let max_suffix = min_len - prefix;
    let mut suffix = 0usize;
    while suffix < max_suffix
        && item_paint_eq(
            old,
            &old.items[old_len - 1 - suffix],
            new,
            &new.items[new_len - 1 - suffix],
        )
    {
        suffix += 1;
    }
    let old_end = old_len - suffix;
    let new_end = new_len - suffix;

    let is_stack_item = |item: &DisplayItem| {
        matches!(
            item,
            DisplayItem::PushSticky { .. }
                | DisplayItem::PushFixed
                | DisplayItem::PushScroll { .. }
                | DisplayItem::PopSticky
                | DisplayItem::PopScroll
                | DisplayItem::PushClip { .. }
                | DisplayItem::PopClip
                | DisplayItem::PushOpacity { .. }
                | DisplayItem::PopOpacity
                | DisplayItem::PushTransform { .. }
                | DisplayItem::PopTransform
                | DisplayItem::PushFilter { .. }
                | DisplayItem::PopFilter
        )
    };
    // When both lists have identical length and identical stack structure,
    // only the individual items that actually changed contribute to dirty rects
    // (e.g. hovering Link A while unhovering Link B skips everything between them).
    let mut sparse_changed: Option<Vec<bool>> = None;
    if old_len == new_len {
        let mut mask = vec![false; old_end - prefix];
        let mut ok = true;
        for i in prefix..old_end {
            if !item_paint_eq(old, &old.items[i], new, &new.items[i]) {
                if is_stack_item(&old.items[i]) || is_stack_item(&new.items[i]) {
                    ok = false;
                    break;
                }
                mask[i - prefix] = true;
            }
        }
        if ok {
            sparse_changed = Some(mask);
        }
    }

    let viewport = Rect {
        x: 0.,
        y: 0.,
        width: width as f32,
        height: height as f32,
    };
    let mut dirty_rects: Vec<Rect> = Vec::new();
    let union_rect = |acc: &mut Option<Rect>, r: Rect| {
        if r.width <= 0. || r.height <= 0. {
            return;
        }
        *acc = Some(match *acc {
            Some(b) => Rect {
                x: b.x.min(r.x),
                y: b.y.min(r.y),
                width: (b.x + b.width).max(r.x + r.width) - b.x.min(r.x),
                height: (b.y + b.height).max(r.y + r.height) - b.y.min(r.y),
            },
            None => r,
        });
    };
    let add_dirty = |rects: &mut Vec<Rect>, r: Rect| {
        if r.width <= 0. || r.height <= 0. {
            return;
        }
        // Merge with an existing rect if overlapping or within 8px.
        let pad = 8.;
        for existing in rects.iter_mut() {
            let ox0 = existing.x - pad;
            let oy0 = existing.y - pad;
            let ox1 = existing.x + existing.width + pad;
            let oy1 = existing.y + existing.height + pad;
            if r.x <= ox1 && r.x + r.width >= ox0 && r.y <= oy1 && r.y + r.height >= oy0 {
                let x0 = existing.x.min(r.x);
                let y0 = existing.y.min(r.y);
                let x1 = (existing.x + existing.width).max(r.x + r.width);
                let y1 = (existing.y + existing.height).max(r.y + r.height);
                *existing = Rect {
                    x: x0,
                    y: y0,
                    width: x1 - x0,
                    height: y1 - y0,
                };
                return;
            }
        }
        if rects.len() < 8 {
            rects.push(r);
        } else {
            let mut merged = r;
            for existing in rects.drain(..) {
                let x0 = merged.x.min(existing.x);
                let y0 = merged.y.min(existing.y);
                let x1 = (merged.x + merged.width).max(existing.x + existing.width);
                let y1 = (merged.y + merged.height).max(existing.y + existing.height);
                merged = Rect {
                    x: x0,
                    y: y0,
                    width: x1 - x0,
                    height: y1 - y0,
                };
            }
            rects.push(merged);
        }
    };

    let mut non_local_rects: Vec<(Rect, f32, f32)> = Vec::new();
    let mut filter_rects: Vec<(u32, Rect)> = Vec::new();
    let mut unbounded_clips: Vec<Rect> = Vec::new();
    let mut scan =
        |list: &DisplayList, range: std::ops::Range<usize>, collect_non_local: bool| -> bool {
            let mut clips = vec![viewport];
            let mut shifts = Shifts::new(page_scroll);
            let mut transforms: Vec<bool> = Vec::new();
            let mut filters: Vec<(u32, Option<Rect>)> = Vec::new();
            let mut non_local_depth = 0usize;
            let mut range_clip_delta = 0i32;
            let mut range_shift_delta = 0i32;
            let mut range_layer_delta = 0i32;
            let add_filter_bound = |filters: &mut [(u32, Option<Rect>)], r: Rect| {
                if r.width <= 0. || r.height <= 0. {
                    return;
                }
                for (margin, bounds) in filters.iter_mut() {
                    if *margin == 0 {
                        continue;
                    }
                    union_rect(bounds, r);
                }
            };
            let mut index = 0usize;
            while index < list.items.len() {
                let item = &list.items[index];
                let in_range = if let Some(mask) = sparse_changed.as_ref() {
                    range.contains(&index) && mask[index - prefix]
                } else {
                    range.contains(&index)
                };
                let clip = *clips.last().expect("clip stack never empties");
                let (scroll_x, scroll_y) = shifts.scroll();
                let scrolled = |r: &Rect| Rect {
                    x: r.x - scroll_x,
                    y: r.y - scroll_y,
                    ..*r
                };
                match item {
                    DisplayItem::PushSticky { sticky, container } => {
                        shifts.push(sticky_shift(sticky, *container, page_scroll, height as f32));
                        if in_range {
                            range_shift_delta += 1;
                        }
                    }
                    DisplayItem::PushFixed => {
                        shifts.push((0., page_scroll));
                        if in_range {
                            range_shift_delta += 1;
                        }
                    }
                    DisplayItem::PushScroll { node } => {
                        shifts.push_scroll(*node, offsets);
                        if in_range {
                            range_shift_delta += 1;
                        }
                    }
                    DisplayItem::PopSticky | DisplayItem::PopScroll => {
                        shifts.pop();
                        if in_range {
                            range_shift_delta -= 1;
                            if range_shift_delta < 0 {
                                return false;
                            }
                        }
                    }
                    DisplayItem::PushClip { rect, .. } => {
                        clips.push(clip.intersect(scrolled(rect)));
                        if in_range {
                            range_clip_delta += 1;
                        }
                    }
                    DisplayItem::PopClip => {
                        if clips.len() > 1 {
                            clips.pop();
                        }
                        if in_range {
                            range_clip_delta -= 1;
                            if range_clip_delta < 0 {
                                return false;
                            }
                        }
                    }
                    DisplayItem::PushOpacity { opacity } => {
                        if *opacity <= 0. && !in_range {
                            let end = skip_group(
                                &list.items,
                                index + 1,
                                |i| matches!(i, DisplayItem::PushOpacity { .. }),
                                |i| matches!(i, DisplayItem::PopOpacity),
                            );
                            if sparse_changed.is_some()
                                || end <= range.start
                                || index >= range.end
                            {
                                index = end;
                                continue;
                            }
                        }
                        if in_range {
                            range_layer_delta += 1;
                        }
                    }
                    DisplayItem::PopOpacity => {
                        if in_range {
                            range_layer_delta -= 1;
                            if range_layer_delta < 0 {
                                return false;
                            }
                        }
                    }
                    DisplayItem::PushTransform { matrix } => {
                        if let Some((tx, ty)) = is_translation(*matrix) {
                            shifts.push((tx, ty));
                            transforms.push(false);
                            if in_range {
                                range_shift_delta += 1;
                            }
                        } else {
                            if in_range {
                                return false;
                            }
                            let end = group_end(&list.items, index + 1);
                            if (clip.width <= 0. || clip.height <= 0. || is_singular(*matrix))
                                && (sparse_changed.is_some()
                                    || end < range.start
                                    || index >= range.end)
                            {
                                index = end + 1;
                                continue;
                            }
                            non_local_depth += 1;
                            transforms.push(true);
                            if collect_non_local && !is_singular(*matrix) {
                                let (moving, filter_pad) = transform_group_scan(
                                    &list.items[index + 1..end],
                                    offsets,
                                    page_scroll,
                                    height as f32,
                                );
                                if moving || filter_pad > 0 {
                                    if clip.width > 0. && clip.height > 0. {
                                        unbounded_clips.push(clip);
                                    }
                                } else if let Some(content) = group_bounds(&list.items, index + 1) {
                                    let m = to_viewport(*matrix, scroll_x, scroll_y);
                                    let bounds =
                                        clip.intersect(transform_rect(m, scrolled(&content)));
                                    if bounds.width > 0. && bounds.height > 0. {
                                        non_local_rects.push((
                                            bounds,
                                            content.width.ceil() + 2.,
                                            content.height.ceil() + 2.,
                                        ));
                                        if !filters.is_empty() {
                                            add_filter_bound(&mut filters, bounds);
                                        }
                                    }
                                }
                            }
                        }
                    }
                    DisplayItem::PopTransform => {
                        if transforms.pop() == Some(true) {
                            if in_range {
                                return false;
                            }
                            non_local_depth = non_local_depth.saturating_sub(1);
                        } else {
                            shifts.pop();
                            if in_range {
                                range_shift_delta -= 1;
                                if range_shift_delta < 0 {
                                    return false;
                                }
                            }
                        }
                    }
                    DisplayItem::PushFilter { filters: ops } => {
                        let margin = filter_margin(ops) as u32;
                        if in_range {
                            if margin > 0 {
                                return false;
                            }
                            range_layer_delta += 1;
                        }
                        filters.push((margin, None));
                        if margin > 0 {
                            non_local_depth += 1;
                        }
                    }
                    DisplayItem::PopFilter => {
                        if let Some((margin, bounds)) = filters.pop() {
                            if in_range {
                                if margin > 0 {
                                    return false;
                                }
                                range_layer_delta -= 1;
                                if range_layer_delta < 0 {
                                    return false;
                                }
                            }
                            if margin > 0 {
                                non_local_depth = non_local_depth.saturating_sub(1);
                                if collect_non_local
                                    && let Some(b) = bounds
                                {
                                    let m = margin as f32;
                                    filter_rects.push((
                                        margin,
                                        Rect {
                                            x: b.x - m,
                                            y: b.y - m,
                                            width: b.width + 2. * m,
                                            height: b.height + 2. * m,
                                        },
                                    ));
                                }
                            }
                        }
                    }
                    DisplayItem::HitRegion { .. }
                    | DisplayItem::Anchor { .. }
                    | DisplayItem::BoxFragment { .. } => {}
                    _ => {
                        if in_range && non_local_depth > 0 {
                            return false;
                        }
                        if !in_range && (!collect_non_local || filters.is_empty()) {
                            index += 1;
                            continue;
                        }
                        if clip.width <= 0. || clip.height <= 0. {
                            index += 1;
                            continue;
                        }
                        let bounds = match item {
                            DisplayItem::Rect { rect: r, .. }
                            | DisplayItem::RoundedRect { rect: r, .. }
                            | DisplayItem::Quad { rect: r, .. }
                            | DisplayItem::RoundedBorder { outer: r, .. }
                            | DisplayItem::MaskedColor { rect: r, .. }
                            | DisplayItem::BackgroundImage { rect: r, .. }
                            | DisplayItem::Image { rect: r, .. }
                            | DisplayItem::LinearGradient { rect: r, .. } => {
                                Some(clip.intersect(scrolled(r)))
                            }
                            DisplayItem::BoxShadow {
                                rect: r,
                                offset,
                                blur,
                                spread,
                                ..
                            } => {
                                let reach = blur.abs() * 2. + spread.abs();
                                let s = Rect {
                                    x: r.x + offset.0 - reach,
                                    y: r.y + offset.1 - reach,
                                    width: r.width + reach * 2.,
                                    height: r.height + reach * 2.,
                                };
                                Some(clip.intersect(scrolled(&s)))
                            }
                            DisplayItem::Text {
                                x,
                                baseline,
                                text,
                                size,
                                ..
                            } => {
                                let r = Rect {
                                    x: *x,
                                    y: baseline - size,
                                    width: text.len() as f32 * size * 0.8 + size,
                                    height: size * 2.,
                                };
                                Some(clip.intersect(scrolled(&r)))
                            }
                            _ => None,
                        };
                        if let Some(b) = bounds {
                            if in_range {
                                add_dirty(&mut dirty_rects, b);
                            }
                            if collect_non_local && !filters.is_empty() {
                                add_filter_bound(&mut filters, b);
                            }
                        }
                    }
                }
                index += 1;
            }
            range_clip_delta == 0 && range_shift_delta == 0 && range_layer_delta == 0
        };

    if !scan(old, prefix..old_end, false) || !scan(new, prefix..new_end, true) {
        return false;
    }
    if dirty_rects.is_empty() {
        return true;
    }
    let mut clipped: Vec<(u32, u32, u32, u32, u32, f32)> = Vec::with_capacity(dirty_rects.len());
    let mut total_area = 0u64;
    for d in &dirty_rects {
        let x0 = d.x.floor().clamp(0., width as f32) as u32;
        let y0 = d.y.floor().clamp(0., height as f32) as u32;
        let x1 = (d.x + d.width).ceil().clamp(0., width as f32) as u32;
        let y1 = (d.y + d.height).ceil().clamp(0., height as f32) as u32;
        if x1 <= x0 || y1 <= y0 {
            continue;
        }
        total_area += (x1 - x0) as u64 * (y1 - y0) as u64;
        if total_area >= (width as u64 * height as u64) * 2 / 3 {
            return false;
        }
        let pad: u32 = filter_rects
            .iter()
            .filter(|(_, r)| {
                let i = d.intersect(*r);
                i.width > 0. && i.height > 0.
            })
            .map(|(m, _)| *m)
            .sum();
        let px0 = x0.saturating_sub(pad);
        let py0 = y0.saturating_sub(pad);
        let px1 = x1.saturating_add(pad).min(width);
        let py1 = y1.saturating_add(pad).min(height);
        let pd = Rect {
            x: px0 as f32,
            y: py0 as f32,
            width: (px1 - px0) as f32,
            height: (py1 - py0) as f32,
        };
        if unbounded_clips.iter().any(|c| {
            let i = pd.intersect(*c);
            i.width > 0. && i.height > 0.
        }) {
            return false;
        }
        let (mut need_w, mut need_h) = (0f32, 0f32);
        for &(r, tw, th) in &non_local_rects {
            let i = pd.intersect(r);
            if i.width > 0. && i.height > 0. {
                need_w = need_w.max(tw);
                need_h = need_h.max(th);
            }
        }
        let pw = px1 - px0;
        if need_w > pw as f32 || need_h > (py1 - py0) as f32 {
            return false;
        }
        clipped.push((x0, y0, x1, y1, pad, need_h));
    }
    if clipped.is_empty() {
        return true;
    }
    let full_row = width as usize * 4;
    let dst_pixels: &mut [u8] = image;
    for (x0, y0, x1, y1, pad, need_h) in clipped {
        let px0 = x0.saturating_sub(pad);
        let px1 = x1.saturating_add(pad).min(width);
        let pw = px1 - px0;
        let skip_x = (x0 - px0) as usize * 4;
        let copy_row = (x1 - x0) as usize * 4;
        let rh = y1 - y0;
        let mut bands = if pw * rh >= 65_536 && rh >= 64 {
            super::cores().min((rh / 32).max(1) as usize)
        } else {
            1
        };
        while bands > 1 && need_h > 0. {
            let band = rh.div_ceil(bands as u32);
            let smallest = (y0..y1)
                .step_by(band as usize)
                .map(|top| {
                    let rows = band.min(y1 - top);
                    let (low, high) = padded_band(top, rows, pad, height);
                    high - low
                })
                .min()
                .unwrap_or(0);
            if need_h <= smallest as f32 {
                break;
            }
            bands -= 1;
        }
        let blit = |dst: &mut [u8], top: u32, skip_y: u32, rows: u32, part: &RgbaImage| {
            let part_row = pw as usize * 4;
            let src = part.as_raw();
            for r in 0..rows as usize {
                let dst_off = (top as usize + r) * full_row + x0 as usize * 4;
                let src_off = (skip_y as usize + r) * part_row + skip_x;
                dst[dst_off..dst_off + copy_row]
                    .copy_from_slice(&src[src_off..src_off + copy_row]);
            }
        };
        if bands <= 1 {
            let (low, high) = padded_band(y0, rh, pad, height);
            let part = rasterize_rect(new, height, page_scroll, offsets, px0, low, pw, high - low);
            blit(dst_pixels, y0, y0 - low, rh, &part);
        } else {
            let band = rh.div_ceil(bands as u32);
            let tops: Vec<u32> = (y0..y1).step_by(band as usize).collect();
            let parts = super::parallel_map(&tops, |&top| {
                let rows = band.min(y1 - top);
                let (low, high) = padded_band(top, rows, pad, height);
                (
                    top,
                    top - low,
                    rows,
                    rasterize_rect(new, height, page_scroll, offsets, px0, low, pw, high - low),
                )
            });
            for (top, skip_y, rows, part) in parts {
                blit(dst_pixels, top, skip_y, rows, &part);
            }
        }
    }
    true
}

/// Rasterizes the rows `[top, top + rows)` of the viewport (`height` tall).
fn rasterize_band(
    list: &DisplayList,
    height: u32,
    page_scroll: f32,
    offsets: &ScrollOffsets,
    top: u32,
    rows: u32,
) -> RgbaImage {
    rasterize_rect(list, height, page_scroll, offsets, 0, top, list.width, rows)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TransformMode {
    Layer,
    Shift,
    Flattened,
}

#[inline(always)]
fn intersects_clip(
    r: &Rect,
    scroll_x: f32,
    scroll_y: f32,
    clip: Rect,
    clip_x1: f32,
    clip_y1: f32,
) -> bool {
    let ry = r.y - scroll_y;
    if ry >= clip_y1 || ry + r.height <= clip.y || r.height <= 0. {
        return false;
    }
    let rx = r.x - scroll_x;
    rx < clip_x1 && rx + r.width > clip.x && r.width > 0.
}

#[inline(always)]
fn clip_bounds_i32(clip: Rect, width: usize, height: usize) -> [i32; 4] {
    [
        (clip.x.round() as i32).max(0),
        (clip.y.round() as i32).max(0),
        ((clip.x + clip.width).round() as i32).min(width as i32),
        ((clip.y + clip.height).round() as i32).min(height as i32),
    ]
}

/// Rasterizes the viewport sub-rectangle `[left, left + width) × [top, top + rows)`.
#[allow(clippy::too_many_arguments)]
fn rasterize_rect(
    list: &DisplayList,
    height: u32,
    page_scroll: f32,
    offsets: &ScrollOffsets,
    left: u32,
    top: u32,
    width: u32,
    rows: u32,
) -> RgbaImage {
    let mut canvas = Canvas::new(width as usize, rows as usize);
    let band = Rect {
        x: 0.,
        y: 0.,
        width: width as f32,
        height: rows as f32,
    };
    let left_f = left as f32;
    let top_f = top as f32;
    let mut clips = vec![band];
    let mut clip_masks: Vec<Option<RoundedClipMask>> = Vec::new();
    let mut shifts = Shifts::new(page_scroll);
    let mut transforms: Vec<TransformMode> = Vec::new();
    let mut clip = band;
    let mut clip_x1 = band.x + band.width;
    let mut clip_y1 = band.y + band.height;
    let mut clip_i32 = clip_bounds_i32(clip, canvas.width, canvas.height);
    let (sx0, sy0) = shifts.scroll();
    let mut scroll_x = sx0 + left_f;
    let mut scroll_y = sy0 + top_f;
    let mut index = 0usize;
    while index < list.items.len() {
        let item = &list.items[index];
        match item {
            DisplayItem::Anchor { .. }
            | DisplayItem::HitRegion { .. }
            | DisplayItem::BoxFragment { .. } => {}
            DisplayItem::Rect { rect, color } => {
                if color[3] != 0 && intersects_clip(rect, scroll_x, scroll_y, clip, clip_x1, clip_y1)
                {
                    let r = clip.intersect(Rect {
                        x: rect.x - scroll_x,
                        y: rect.y - scroll_y,
                        ..*rect
                    });
                    let (x0, y0) = (r.x.round().max(0.) as usize, r.y.round().max(0.) as usize);
                    let (x1, y1) = (
                        (r.x + r.width).round().max(0.) as usize,
                        (r.y + r.height).round().max(0.) as usize,
                    );
                    canvas.fill_rect(x0, y0, x1, y1, *color);
                }
            }
            DisplayItem::Text {
                x,
                baseline,
                text,
                size,
                face,
                color,
                letter_spacing,
                ..
            } => {
                let by = baseline - scroll_y;
                if color[3] == 0
                    || text.is_empty()
                    || by + size < clip.y
                    || by - size > clip_y1
                    || x - scroll_x > clip_x1
                    || clip_i32[0] >= clip_i32[2]
                    || clip_i32[1] >= clip_i32[3]
                {
                    index += 1;
                    continue;
                }
                let shaped = super::text::shape(text, *face, *size);
                let base_x = x - scroll_x;
                for (i, glyph) in shaped.glyphs.iter().enumerate() {
                    let bitmap = super::text::glyph(glyph.font, glyph.id, *size);
                    let pen = base_x + glyph.x + letter_spacing * i as f32;
                    let gleft = pen.round() as i32 + bitmap.left;
                    let gtop = (by - glyph.y).round() as i32 + bitmap.top;
                    canvas.blit_glyph(&bitmap, gleft, gtop, *color, clip_i32);
                }
            }
            DisplayItem::RoundedRect { rect, radii, color } => {
                if color[3] != 0 && intersects_clip(rect, scroll_x, scroll_y, clip, clip_x1, clip_y1)
                {
                    let r = Rect {
                        x: rect.x - scroll_x,
                        y: rect.y - scroll_y,
                        ..*rect
                    };
                    fill_rrect(&mut canvas, r, *radii, *color, clip);
                }
            }
            DisplayItem::Quad {
                rect,
                points,
                color,
            } => {
                if color[3] != 0 && intersects_clip(rect, scroll_x, scroll_y, clip, clip_x1, clip_y1)
                {
                    let r = Rect {
                        x: rect.x - scroll_x,
                        y: rect.y - scroll_y,
                        ..*rect
                    };
                    fill_quad(&mut canvas, r, *points, *color, clip);
                }
            }
            DisplayItem::RoundedBorder {
                outer,
                outer_radii,
                inner,
                inner_radii,
                color,
            } => {
                if color[3] != 0
                    && intersects_clip(outer, scroll_x, scroll_y, clip, clip_x1, clip_y1)
                {
                    let outer_s = Rect {
                        x: outer.x - scroll_x,
                        y: outer.y - scroll_y,
                        ..*outer
                    };
                    let inner_s = Rect {
                        x: inner.x - scroll_x,
                        y: inner.y - scroll_y,
                        ..*inner
                    };
                    fill_ring(
                        &mut canvas,
                        outer_s,
                        *outer_radii,
                        inner_s,
                        *inner_radii,
                        *color,
                        clip,
                    );
                }
            }
            DisplayItem::BoxShadow {
                rect,
                radii,
                offset,
                blur,
                spread,
                color,
                inset,
            } => {
                if color[3] != 0 {
                    let visible = if *inset {
                        intersects_clip(rect, scroll_x, scroll_y, clip, clip_x1, clip_y1)
                    } else {
                        let margin = (blur / 2. * 3.).ceil() + 1.;
                        let expand = spread + margin;
                        let area = Rect {
                            x: rect.x + offset.0 - expand,
                            y: rect.y + offset.1 - expand,
                            width: (rect.width + 2. * spread).max(0.) + 2. * margin,
                            height: (rect.height + 2. * spread).max(0.) + 2. * margin,
                        };
                        intersects_clip(&area, scroll_x, scroll_y, clip, clip_x1, clip_y1)
                    };
                    if visible {
                        let r = Rect {
                            x: rect.x - scroll_x,
                            y: rect.y - scroll_y,
                            ..*rect
                        };
                        box_shadow(
                            &mut canvas,
                            r,
                            *radii,
                            *offset,
                            *blur,
                            *spread,
                            *color,
                            *inset,
                            clip,
                        );
                    }
                }
            }
            DisplayItem::MaskedColor {
                rect,
                image,
                origin,
                tile,
                repeat,
                color,
            } => {
                if color[3] != 0 && intersects_clip(rect, scroll_x, scroll_y, clip, clip_x1, clip_y1)
                {
                    let r = Rect {
                        x: rect.x - scroll_x,
                        y: rect.y - scroll_y,
                        ..*rect
                    };
                    if let Some(image) = painted_pixels(list, *image, clip, r) {
                        let origin = (origin.0 - scroll_x, origin.1 - scroll_y);
                        draw_masked(
                            &mut canvas,
                            r,
                            image,
                            origin,
                            *tile,
                            *repeat,
                            *color,
                            clip,
                        );
                    }
                }
            }
            DisplayItem::BackgroundImage {
                rect,
                radii,
                image,
                origin,
                tile,
                repeat,
            } => {
                if intersects_clip(rect, scroll_x, scroll_y, clip, clip_x1, clip_y1) {
                    let r = Rect {
                        x: rect.x - scroll_x,
                        y: rect.y - scroll_y,
                        ..*rect
                    };
                    if let Some(image) = painted_pixels(list, *image, clip, r) {
                        let origin = (origin.0 - scroll_x, origin.1 - scroll_y);
                        draw_background(
                            &mut canvas,
                            r,
                            *radii,
                            image,
                            origin,
                            *tile,
                            *repeat,
                            clip,
                        );
                    }
                }
            }
            DisplayItem::Image { rect, image } => {
                if intersects_clip(rect, scroll_x, scroll_y, clip, clip_x1, clip_y1) {
                    let r = Rect {
                        x: rect.x - scroll_x,
                        y: rect.y - scroll_y,
                        ..*rect
                    };
                    if let Some(image) = painted_pixels(list, *image, clip, r) {
                        draw_image(&mut canvas, r, image, clip);
                    }
                }
            }
            DisplayItem::LinearGradient {
                rect,
                radii,
                direction,
                stops,
                repeating,
            } => {
                if !stops.is_empty()
                    && intersects_clip(rect, scroll_x, scroll_y, clip, clip_x1, clip_y1)
                {
                    let r = Rect {
                        x: rect.x - scroll_x,
                        y: rect.y - scroll_y,
                        ..*rect
                    };
                    linear_gradient(
                        &mut canvas,
                        r,
                        *radii,
                        *direction,
                        stops,
                        *repeating,
                        clip,
                    );
                }
            }
            DisplayItem::PushSticky { sticky, container } => {
                shifts.push(sticky_shift(sticky, *container, page_scroll, height as f32));
                let (sx, sy) = shifts.scroll();
                scroll_x = sx + left_f;
                scroll_y = sy + top_f;
            }
            DisplayItem::PushFixed => {
                shifts.push((0., page_scroll));
                let (sx, sy) = shifts.scroll();
                scroll_x = sx + left_f;
                scroll_y = sy + top_f;
            }
            DisplayItem::PushScroll { node } => {
                shifts.push_scroll(*node, offsets);
                let (sx, sy) = shifts.scroll();
                scroll_x = sx + left_f;
                scroll_y = sy + top_f;
            }
            // Layout flattens groups before returning a display list.
            DisplayItem::Group { .. } => debug_assert!(false, "unflattened display group"),
            DisplayItem::PopSticky | DisplayItem::PopScroll => {
                shifts.pop();
                let (sx, sy) = shifts.scroll();
                scroll_x = sx + left_f;
                scroll_y = sy + top_f;
            }
            DisplayItem::PushClip { rect, radii } => {
                let r = Rect {
                    x: rect.x - scroll_x,
                    y: rect.y - scroll_y,
                    ..*rect
                };
                let next = clip.intersect(r);
                if next.width <= 0. || next.height <= 0. {
                    index = skip_group(
                        &list.items,
                        index + 1,
                        |i| matches!(i, DisplayItem::PushClip { .. }),
                        |i| matches!(i, DisplayItem::PopClip),
                    );
                    continue;
                }
                clips.push(next);
                clip = next;
                clip_x1 = clip.x + clip.width;
                clip_y1 = clip.y + clip.height;
                clip_i32 = clip_bounds_i32(clip, canvas.width, canvas.height);
                let mask = if radii.iter().any(|&(rx, ry)| rx > 0. && ry > 0.) {
                    Some(canvas.save_rounded_corners(r, *radii, next))
                } else {
                    None
                };
                clip_masks.push(mask);
            }
            DisplayItem::PopClip => {
                if let Some(Some(mask)) = clip_masks.pop() {
                    canvas.restore_rounded_corners(mask);
                }
                if clips.len() > 1 {
                    clips.pop();
                    clip = *clips.last().expect("clip stack never empties");
                    clip_x1 = clip.x + clip.width;
                    clip_y1 = clip.y + clip.height;
                    clip_i32 = clip_bounds_i32(clip, canvas.width, canvas.height);
                }
            }
            DisplayItem::PushOpacity { opacity } => {
                if *opacity <= 0. || clip.width <= 0. || clip.height <= 0. {
                    index = skip_group(
                        &list.items,
                        index + 1,
                        |i| matches!(i, DisplayItem::PushOpacity { .. }),
                        |i| matches!(i, DisplayItem::PopOpacity),
                    );
                    continue;
                }
                canvas.push_layer(*opacity);
            }
            DisplayItem::PopOpacity | DisplayItem::PopFilter => canvas.pop_layer(),
            DisplayItem::PopTransform => match transforms.pop() {
                Some(TransformMode::Shift) => {
                    shifts.pop();
                    let (sx, sy) = shifts.scroll();
                    scroll_x = sx + left_f;
                    scroll_y = sy + top_f;
                }
                Some(TransformMode::Layer) => {
                    canvas.pop_layer();
                    shifts.pop();
                    let (sx, sy) = shifts.scroll();
                    scroll_x = sx + left_f;
                    scroll_y = sy + top_f;
                    clips.pop();
                    clip = *clips.last().expect("clip stack never empties");
                    clip_x1 = clip.x + clip.width;
                    clip_y1 = clip.y + clip.height;
                    clip_i32 = clip_bounds_i32(clip, canvas.width, canvas.height);
                }
                Some(TransformMode::Flattened) | None => canvas.pop_layer(),
            },
            DisplayItem::PushFilter { filters } => {
                if clip.width <= 0. || clip.height <= 0. {
                    index = skip_group(
                        &list.items,
                        index + 1,
                        |i| matches!(i, DisplayItem::PushFilter { .. }),
                        |i| matches!(i, DisplayItem::PopFilter),
                    );
                    continue;
                }
                canvas.push_filter(filters);
            }
            DisplayItem::PushTransform { matrix } => {
                if clip.width <= 0. || clip.height <= 0. || is_singular(*matrix) {
                    index = skip_group(
                        &list.items,
                        index + 1,
                        |i| matches!(i, DisplayItem::PushTransform { .. }),
                        |i| matches!(i, DisplayItem::PopTransform),
                    );
                    continue;
                }
                if let Some((tx, ty)) = is_translation(*matrix) {
                    shifts.push((tx, ty));
                    let (sx, sy) = shifts.scroll();
                    scroll_x = sx + left_f;
                    scroll_y = sy + top_f;
                    transforms.push(TransformMode::Shift);
                    index += 1;
                    continue;
                }
                // The content draws in its own coordinates, moved so the part
                // that can show through the clip lands in the layer; the
                // clip applies in viewport coordinates when it composites.
                let m = to_viewport(*matrix, scroll_x, scroll_y);
                let end = group_end(&list.items, index + 1);
                let content = group_bounds(&list.items, index + 1).map(|r| Rect {
                    x: r.x - scroll_x,
                    y: r.y - scroll_y,
                    ..r
                });
                let (moving, filter_pad) = transform_group_scan(
                    &list.items[index + 1..end],
                    offsets,
                    page_scroll,
                    height as f32,
                );
                let has_unbounded = moving || filter_pad > 0;
                if !has_unbounded {
                    let visible = content.is_some_and(|c| {
                        let b = clip.intersect(transform_rect(m, c));
                        b.width > 0. && b.height > 0.
                    });
                    if !visible {
                        index = (end + 1).min(list.items.len());
                        continue;
                    }
                }
                let (ox, oy) = local_origin(m, clip, content, (band.width, band.height));
                let moved = [
                    m[0],
                    m[1],
                    m[2],
                    m[3],
                    m[4] + m[0] * ox + m[2] * oy,
                    m[5] + m[1] * ox + m[3] * oy,
                ];
                let pushed = canvas.push_transform(moved, clip);
                if pushed {
                    shifts.push((-ox, -oy));
                    let (sx, sy) = shifts.scroll();
                    scroll_x = sx + left_f;
                    scroll_y = sy + top_f;
                    clips.push(band);
                    clip = band;
                    clip_x1 = clip.x + clip.width;
                    clip_y1 = clip.y + clip.height;
                    clip_i32 = clip_bounds_i32(clip, canvas.width, canvas.height);
                    transforms.push(TransformMode::Layer);
                } else {
                    transforms.push(TransformMode::Flattened);
                }
            }
        }
        index += 1;
    }
    canvas.into_image()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The spans box shadows skip agree with the coverage they stand for.
    #[test]
    fn rounded_rect_spans_bound_exact_coverage() {
        let shapes = [
            (
                Rect {
                    x: 10.3,
                    y: 4.7,
                    width: 80.2,
                    height: 40.9,
                },
                [(0., 0.); 4],
            ),
            (
                Rect {
                    x: -5.5,
                    y: 2.,
                    width: 60.,
                    height: 30.25,
                },
                [(12., 8.), (3., 20.), (0., 6.), (7.5, 0.)],
            ),
            (
                Rect {
                    x: 20.,
                    y: 20.,
                    width: 9.,
                    height: 9.,
                },
                [(4.5, 4.5); 4],
            ),
            (
                Rect {
                    x: 0.,
                    y: 0.,
                    width: 0.6,
                    height: 50.,
                },
                [(0., 0.); 4],
            ),
        ];
        for (shape, radii) in shapes {
            let radii = fit_radii(shape, radii);
            for origin in [-12isize, 0, 7] {
                for row in -10..80 {
                    let py = row as f32 + 0.5;
                    let (a, b, ia, ib) = rrect_spans(py, shape, &radii, origin, 120);
                    assert!(a <= ia && ia <= ib && ib <= b && b <= 120);
                    for x in 0..120usize {
                        let c =
                            rrect_coverage((origin + x as isize) as f32 + 0.5, py, shape, &radii);
                        if !(a..b).contains(&x) {
                            assert_eq!(c, 0., "{shape:?} row {row} column {x}");
                        }
                        if (ia..ib).contains(&x) {
                            assert_eq!(c, 1., "{shape:?} row {row} column {x}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn sticky_boxes_shift_on_both_axes_within_their_containing_block() {
        let rect = |x, y, width, height| Rect {
            x,
            y,
            width,
            height,
        };
        // GitHub's PR toolbar: `left: 0; right: 0` with -32px side margins pull
        // a box that starts at x = -8 back to the viewport edge; the margins
        // widen the containing block it must stay in.
        let toolbar = crate::render::StickyBox {
            rect: rect(-8., 318., 1000., 60.),
            margin: [-16., -32., 0., -32.],
            top: Some(0.),
            bottom: None,
            min_x: Some(0.),
            max_x: Some(1000.),
        };
        let container = Some(rect(24., 300., 952., 2000.));
        assert_eq!(sticky_shift(&toolbar, container, 0., 680.), (8., 0.));
        assert_eq!(sticky_shift(&toolbar, container, 400., 680.), (8., 82.));
        // A containing block without room keeps the box where it is.
        let boxed = crate::render::StickyBox {
            rect: rect(400., 50., 100., 10.),
            margin: [0., 0., 10., 0.],
            top: Some(5.),
            bottom: None,
            min_x: Some(450.),
            max_x: None,
        };
        let container = Some(rect(0., 0., 500., 200.));
        // The bottom margin stays inside: 200 - 10 - 60 = 130 at most.
        assert_eq!(sticky_shift(&boxed, container, 1000., 100.), (0., 130.));
    }

    fn list(items: Vec<DisplayItem>) -> DisplayList {
        DisplayList {
            items,
            boxes: Vec::new(),
            content_height: 100.,
            width: 100,
            images: Vec::new(),
        }
    }

    /// Groups nested past `MAX_LAYERS` paint into the innermost layer instead of
    /// allocating a canvas-sized buffer per level, and pops stay balanced.
    #[test]
    fn layer_nesting_is_bounded() {
        let mut canvas = Canvas::new(8, 8);
        for i in 0..300 {
            match i % 3 {
                0 => canvas.push_layer(0.5),
                1 => {
                    let everywhere = Rect {
                        x: 0.,
                        y: 0.,
                        width: 8.,
                        height: 8.,
                    };
                    canvas.push_transform([1., 0., 0., 1., 0., 0.], everywhere);
                }
                _ => canvas.push_filter(&[]),
            }
            assert!(canvas.layers.len() <= MAX_LAYERS + 1);
        }
        canvas.fill_rect(0, 0, 8, 8, [0, 0, 0, 255]);
        for _ in 0..300 {
            canvas.pop_layer();
        }
        assert_eq!(canvas.layers.len(), 1);
        assert_eq!(canvas.flattened, 0);
        // The flattened groups' content still reaches the base layer, faded by
        // the layers that were kept.
        let image = canvas.into_image();
        assert!(image.pixels().all(|p| p.0[0] < 255));
        let mut items = Vec::new();
        for _ in 0..100 {
            items.push(DisplayItem::PushOpacity { opacity: 0.99 });
        }
        items.push(DisplayItem::Rect {
            rect: Rect {
                x: 0.,
                y: 0.,
                width: 10.,
                height: 10.,
            },
            color: [0, 0, 0, 255],
        });
        items.extend((0..100).map(|_| DisplayItem::PopOpacity));
        let image = rasterize(&list(items), 100, 0.).unwrap();
        assert!(image.get_pixel(5, 5).0[0] < 255);
        assert_eq!(image.get_pixel(50, 50).0, [255, 255, 255, 255]);
    }

    /// Images decode on first paint: one scrolled out of view is never decoded, and
    /// one in view paints its pixels.
    #[test]
    fn only_painted_images_are_decoded() {
        let mut png = Vec::new();
        RgbaImage::from_pixel(4, 4, image::Rgba([255, 0, 0, 255]))
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let image = |y: f32| DisplayItem::Image {
            rect: Rect {
                x: 0.,
                y,
                width: 4.,
                height: 4.,
            },
            image: (y > 0.) as usize,
        };
        let mut display = list(vec![image(0.), image(500.)]);
        display.content_height = 600.;
        for _ in 0..2 {
            let data = super::super::images::ImageData::from_bytes(&png).unwrap();
            assert_eq!((data.width(), data.height()), (4, 4));
            assert!(!data.is_decoded());
            display.images.push(Arc::new(data));
        }
        let out = rasterize(&display, 100, 0.).unwrap();
        assert_eq!(out.get_pixel(1, 1).0, [255, 0, 0, 255]);
        assert!(display.images[0].is_decoded());
        assert!(!display.images[1].is_decoded());
    }

    /// Banded rasterization paints exactly what one pass does, also for
    /// shapes, gradients and blurred shadows that cross band edges or the
    /// canvas edges, and with the page scrolled.
    #[test]
    fn bands_match_a_single_pass() {
        let rect = |x, y, width, height| Rect {
            x,
            y,
            width,
            height,
        };
        let shadow = |r, blur, inset| DisplayItem::BoxShadow {
            rect: r,
            radii: [(6., 6.); 4],
            offset: (2., 3.),
            blur,
            spread: 1.,
            color: [0, 0, 0, 120],
            inset,
        };
        let mut display = list(vec![
            DisplayItem::Rect {
                rect: rect(5., 7., 60., 31.),
                color: [200, 30, 30, 140],
            },
            DisplayItem::RoundedRect {
                rect: rect(-10., 20.5, 80.3, 47.2),
                radii: [(12., 9.), (3., 3.), (20., 20.), (0., 0.)],
                color: [20, 120, 220, 255],
            },
            DisplayItem::LinearGradient {
                rect: rect(40.2, 50., 70., 60.),
                radii: [(8., 8.); 4],
                direction: (0.6, 0.8),
                stops: vec![(0., [255, 200, 0, 255]), (1., [0, 80, 40, 180])],
                repeating: false,
            },
            shadow(rect(0., 0., 100., 90.), 20., true),
            shadow(rect(30., 60., 40., 40.), 12., false),
        ]);
        display.content_height = 300.;
        let offsets = ScrollOffsets::default();
        for scroll in [0., 13.5] {
            let one = rasterize_in_bands(&display, 97, scroll, &offsets, 1, 0);
            for bands in [2, 5, 13] {
                let banded = rasterize_in_bands(&display, 97, scroll, &offsets, bands, 0);
                let max_diff = one
                    .as_raw()
                    .iter()
                    .zip(banded.as_raw())
                    .map(|(a, b)| a.abs_diff(*b))
                    .max()
                    .unwrap_or(0);
                assert!(
                    max_diff <= 1,
                    "{bands} bands at scroll {scroll}: max channel diff {max_diff}"
                );
            }
        }
    }

    /// Padded bands give a single pass's pixels (to rounding) around
    /// transformed layers and blurring filters.
    #[test]
    fn padded_bands_match_a_single_pass() {
        let rect = |x, y, width, height| Rect {
            x,
            y,
            width,
            height,
        };
        let filter = |filters| DisplayItem::PushFilter { filters };
        let mut display = list(vec![
            DisplayItem::Rect {
                rect: rect(0., 0., 120., 200.),
                color: [240, 240, 250, 255],
            },
            filter(vec![super::super::FilterOp::DropShadow {
                dx: 0.,
                dy: 5.,
                blur: 15.,
                color: [0, 0, 0, 61],
            }]),
            DisplayItem::RoundedRect {
                rect: rect(10., 30., 50., 20.),
                radii: [(4., 4.); 4],
                color: [20, 120, 220, 255],
            },
            filter(vec![super::super::FilterOp::Blur(3.)]),
            DisplayItem::Rect {
                rect: rect(70., 60., 30., 25.),
                color: [200, 30, 30, 200],
            },
            DisplayItem::PopFilter,
            DisplayItem::PopFilter,
            DisplayItem::PushTransform {
                matrix: [0.82, -0.16, 0.16, 0.82, -10., 40.],
            },
            DisplayItem::RoundedRect {
                rect: rect(20., 50., 60., 30.),
                radii: [(6., 6.); 4],
                color: [30, 160, 60, 230],
            },
            DisplayItem::PopTransform,
        ]);
        display.content_height = 300.;
        let offsets = ScrollOffsets::default();
        for scroll in [0., 21.5] {
            let one = rasterize_in_bands(&display, 140, scroll, &offsets, 1, 0);
            for max in [2, 3, 8] {
                let (bands, pad) = band_plan(&display, 140, 0., &ScrollOffsets::default(), max);
                assert!(bands > 1, "{max} bands allowed");
                let banded = rasterize_in_bands(&display, 140, scroll, &offsets, bands, pad);
                // A band's clip can move a transformed layer's origin, which
                // rounds its samples differently: one step at most.
                let close = one
                    .as_raw()
                    .iter()
                    .zip(banded.as_raw())
                    .all(|(a, b)| a.abs_diff(*b) <= 1);
                assert!(close, "{bands} bands at scroll {scroll}");
            }
        }
        // Content taller than any band keeps one pass.
        display.items.splice(
            8..8,
            [DisplayItem::Rect {
                rect: rect(0., 0., 10., 130.),
                color: [0, 0, 0, 255],
            }],
        );
        assert_eq!(band_plan(&display, 140, 0., &ScrollOffsets::default(), 8).0, 1);
    }

    /// The spans painted without computing coverage are exactly fully covered.
    #[test]
    fn full_spans_are_fully_covered() {
        let shapes = [
            (
                Rect {
                    x: 3.3,
                    y: 2.7,
                    width: 40.2,
                    height: 30.9,
                },
                [(10., 7.), (0., 0.), (15.5, 15.5), (2., 9.)],
            ),
            (
                Rect {
                    x: 0.,
                    y: 0.,
                    width: 50.,
                    height: 50.,
                },
                [(25., 25.); 4],
            ),
            (
                Rect {
                    x: 1.5,
                    y: 1.5,
                    width: 20.,
                    height: 3.,
                },
                [(0., 0.); 4],
            ),
        ];
        for (r, radii) in shapes {
            let radii = fit_radii(r, radii);
            for y in 0..60 {
                let (start, end) = full_span(y, r, &radii);
                for x in start..end {
                    let c = rrect_coverage(x as f32 + 0.5, y as f32 + 0.5, r, &radii);
                    assert!(c >= 1., "{r:?} ({x}, {y}) coverage {c}");
                }
            }
        }
    }

    #[test]
    fn rounded_corners_are_antialiased_and_transparent_outside() {
        let r = Rect {
            x: 10.,
            y: 10.,
            width: 40.,
            height: 40.,
        };
        let img = rasterize(
            &list(vec![DisplayItem::RoundedRect {
                rect: r,
                radii: [(20., 20.); 4],
                color: [0, 0, 0, 255],
            }]),
            100,
            0.,
        )
        .unwrap();
        assert_eq!(img.get_pixel(30, 30).0, [0, 0, 0, 255]);
        assert_eq!(
            img.get_pixel(11, 11).0,
            [255, 255, 255, 255],
            "corner outside the circle"
        );
        let edge = img.get_pixel(16, 16).0[0];
        assert!(
            edge > 0 && edge < 255 || edge == 0,
            "anti-aliased or covered"
        );
    }

    #[test]
    fn opacity_groups_composite_once() {
        let r = Rect {
            x: 0.,
            y: 0.,
            width: 10.,
            height: 10.,
        };
        let items = vec![
            DisplayItem::PushOpacity { opacity: 0.5 },
            DisplayItem::Rect {
                rect: r,
                color: [0, 0, 0, 255],
            },
            DisplayItem::Rect {
                rect: r,
                color: [0, 0, 0, 255],
            },
            DisplayItem::PopOpacity,
        ];
        let img = rasterize(&list(items), 20, 0.).unwrap();
        // Overlapping opaque rects in one group are not double-darkened.
        assert_eq!(img.get_pixel(5, 5).0[0], 128);
    }

    #[test]
    fn filters_process_their_layer() {
        let r = Rect {
            x: 0.,
            y: 0.,
            width: 10.,
            height: 10.,
        };
        let items = vec![
            DisplayItem::PushFilter {
                filters: vec![
                    super::super::FilterOp::Invert(1.),
                    super::super::FilterOp::Grayscale(1.),
                ],
            },
            DisplayItem::Rect {
                rect: r,
                color: [255, 0, 0, 255],
            },
            DisplayItem::PopFilter,
        ];
        let img = rasterize(&list(items), 20, 0.).unwrap();
        let p = img.get_pixel(5, 5).0;
        // invert(red) = cyan; grayscale(cyan) has equal channels.
        assert!(p[0] == p[1] && p[1] == p[2] && p[0] > 150, "{p:?}");
        assert_eq!(img.get_pixel(15, 15).0, [255, 255, 255, 255]);
    }

    #[test]
    fn shadows_blur_outside_the_box_and_gradients_interpolate() {
        let r = Rect {
            x: 30.,
            y: 30.,
            width: 40.,
            height: 40.,
        };
        let items = vec![
            DisplayItem::BoxShadow {
                rect: r,
                radii: [(0., 0.); 4],
                offset: (0., 0.),
                blur: 10.,
                spread: 0.,
                color: [0, 0, 0, 255],
                inset: false,
            },
            DisplayItem::LinearGradient {
                rect: r,
                radii: [(0., 0.); 4],
                direction: (1., 0.),
                stops: vec![(0., [255, 0, 0, 255]), (1., [0, 0, 255, 255])],
                repeating: false,
            },
        ];
        let img = rasterize(&list(items), 100, 0.).unwrap();
        let near = img.get_pixel(27, 50).0[0];
        let far = img.get_pixel(5, 50).0[0];
        assert!(
            near < 250 && far == 255,
            "shadow fades out: near={near} far={far}"
        );
        let left = img.get_pixel(31, 50).0;
        let right = img.get_pixel(68, 50).0;
        assert!(
            left[0] > 200 && left[2] < 50 && right[2] > 200 && right[0] < 50,
            "{left:?} {right:?}"
        );
    }

    #[test]
    fn rerasterize_images_updates_only_changed_image_rects() {
        let mut blue = RgbaImage::new(8, 8);
        for p in blue.pixels_mut() {
            *p = image::Rgba([20, 40, 220, 255]);
        }
        let mut green = RgbaImage::new(8, 8);
        for p in green.pixels_mut() {
            *p = image::Rgba([30, 210, 50, 255]);
        }
        let mut dl = DisplayList {
            items: vec![
                // A rotated transform elsewhere on the page must not block partial image updates.
                DisplayItem::PushTransform {
                    matrix: [0., 1., -1., 0., 180., 10.],
                },
                DisplayItem::Rect {
                    rect: Rect {
                        x: 150.,
                        y: 10.,
                        width: 20.,
                        height: 20.,
                    },
                    color: [200, 0, 0, 255],
                },
                DisplayItem::PopTransform,
                // A pure-translation transform wrapping the video image.
                DisplayItem::PushTransform {
                    matrix: [1., 0., 0., 1., 10., 12.],
                },
                DisplayItem::Image {
                    rect: Rect {
                        x: 10.,
                        y: 8.,
                        width: 80.,
                        height: 60.,
                    },
                    image: 0,
                },
                // Semi-transparent overlay control on top of the image.
                DisplayItem::Rect {
                    rect: Rect {
                        x: 20.,
                        y: 50.,
                        width: 40.,
                        height: 10.,
                    },
                    color: [255, 255, 255, 128],
                },
                DisplayItem::PopTransform,
            ],
            boxes: Vec::new(),
            content_height: 200.,
            width: 200,
            images: vec![std::sync::Arc::new(images::ImageData::pending(
                8,
                8,
                Box::new(move || Some(blue)),
            ))],
        };
        let offsets = ScrollOffsets::default();
        let mut incremental = rasterize_scrolled(&dl, 120, 0., &offsets).unwrap();
        dl.images[0] = std::sync::Arc::new(images::ImageData::pending(
            8,
            8,
            Box::new(move || Some(green)),
        ));
        assert!(rerasterize_images(&dl, &mut incremental, 0., &offsets, |i| i == 0));
        let full = rasterize_scrolled(&dl, 120, 0., &offsets).unwrap();
        assert_eq!(incremental.as_raw(), full.as_raw());
    }

    #[test]
    fn scroll_image_matches_full_raster_with_fixed_header() {
        let dl = DisplayList {
            items: vec![
                // Scrolling content blocks.
                DisplayItem::Rect {
                    rect: Rect {
                        x: 10.,
                        y: 40.,
                        width: 180.,
                        height: 60.,
                    },
                    color: [220, 60, 60, 255],
                },
                DisplayItem::Rect {
                    rect: Rect {
                        x: 10.,
                        y: 120.,
                        width: 180.,
                        height: 80.,
                    },
                    color: [60, 180, 90, 255],
                },
                DisplayItem::Rect {
                    rect: Rect {
                        x: 10.,
                        y: 220.,
                        width: 180.,
                        height: 80.,
                    },
                    color: [60, 90, 220, 255],
                },
                // Fixed top header bar.
                DisplayItem::PushFixed,
                DisplayItem::Rect {
                    rect: Rect {
                        x: 0.,
                        y: 0.,
                        width: 200.,
                        height: 24.,
                    },
                    color: [30, 30, 30, 230],
                },
                DisplayItem::PopSticky,
            ],
            boxes: Vec::new(),
            content_height: 400.,
            width: 200,
            images: Vec::new(),
        };
        let offsets = ScrollOffsets::default();
        let mut img = rasterize_scrolled(&dl, 160, 0., &offsets).unwrap();
        // Scroll down by 40px.
        assert!(scroll_image(&dl, &mut img, 0., 40., &offsets));
        let full_down = rasterize_scrolled(&dl, 160, 40., &offsets).unwrap();
        assert_eq!(img.as_raw(), full_down.as_raw());
        // Scroll back up by 25px.
        assert!(scroll_image(&dl, &mut img, 40., 15., &offsets));
        let full_up = rasterize_scrolled(&dl, 160, 15., &offsets).unwrap();
        assert_eq!(img.as_raw(), full_up.as_raw());
    }

    #[test]
    fn rerasterize_diff_updates_only_changed_items() {
        let old = DisplayList {
            items: vec![
                DisplayItem::Rect {
                    rect: Rect {
                        x: 0.,
                        y: 0.,
                        width: 200.,
                        height: 160.,
                    },
                    color: [240, 240, 240, 255],
                },
                DisplayItem::Rect {
                    rect: Rect {
                        x: 20.,
                        y: 20.,
                        width: 40.,
                        height: 24.,
                    },
                    color: [180, 180, 180, 255],
                },
                DisplayItem::Rect {
                    rect: Rect {
                        x: 120.,
                        y: 100.,
                        width: 50.,
                        height: 30.,
                    },
                    color: [60, 90, 200, 255],
                },
            ],
            boxes: Vec::new(),
            content_height: 160.,
            width: 200,
            images: Vec::new(),
        };
        let mut new = DisplayList {
            items: old.items.clone(),
            boxes: Vec::new(),
            content_height: old.content_height,
            width: old.width,
            images: old.images.clone(),
        };
        // Hover highlight on the button + a popup menu appearing.
        new.items[1] = DisplayItem::Rect {
            rect: Rect {
                x: 20.,
                y: 20.,
                width: 40.,
                height: 24.,
            },
            color: [100, 150, 250, 255],
        };
        new.items.insert(
            2,
            DisplayItem::Rect {
                rect: Rect {
                    x: 20.,
                    y: 44.,
                    width: 60.,
                    height: 50.,
                },
                color: [255, 255, 255, 255],
            },
        );
        let offsets = ScrollOffsets::default();
        let mut img = rasterize_scrolled(&old, 160, 0., &offsets).unwrap();
        assert!(rerasterize_diff(&old, &new, &mut img, 0., &offsets));
        let full = rasterize_scrolled(&new, 160, 0., &offsets).unwrap();
        assert_eq!(img.as_raw(), full.as_raw());
    }

    #[test]
    fn pure_translation_transforms_shift_in_positive_direction() {
        let old = DisplayList {
            items: vec![
                // Outer negative translation (e.g. `transform: translate(-50%, -50%)`)
                // wrapping an inner positive translation (e.g. `embed()` content box).
                DisplayItem::PushTransform {
                    matrix: [1., 0., 0., 1., -40., -30.],
                },
                DisplayItem::PushTransform {
                    matrix: [1., 0., 0., 1., 100., 60.],
                },
                DisplayItem::Rect {
                    rect: Rect {
                        x: 5.,
                        y: 5.,
                        width: 20.,
                        height: 10.,
                    },
                    color: [220, 40, 60, 255],
                },
                DisplayItem::PopTransform,
                DisplayItem::PopTransform,
            ],
            boxes: Vec::new(),
            content_height: 120.,
            width: 160,
            images: Vec::new(),
        };
        let offsets = ScrollOffsets::default();
        let mut img = rasterize_scrolled(&old, 120, 0., &offsets).unwrap();
        // Net translation is (+60, +30), so (5..25, 5..15) lands at (65..85, 35..45).
        assert_eq!(img.get_pixel(70, 40).0, [220, 40, 60, 255]);
        assert_eq!(img.get_pixel(10, 10).0, [255, 255, 255, 255]);

        let mut new = DisplayList {
            items: old.items.clone(),
            boxes: Vec::new(),
            content_height: old.content_height,
            width: old.width,
            images: Vec::new(),
        };
        new.items[2] = DisplayItem::Rect {
            rect: Rect {
                x: 5.,
                y: 5.,
                width: 20.,
                height: 10.,
            },
            color: [30, 180, 90, 255],
        };
        assert!(rerasterize_diff(&old, &new, &mut img, 0., &offsets));
        let full = rasterize_scrolled(&new, 120, 0., &offsets).unwrap();
        assert_eq!(img.as_raw(), full.as_raw());
        assert_eq!(img.get_pixel(70, 40).0, [30, 180, 90, 255]);
    }

    #[test]
    fn rounded_push_clip_masks_corners_and_preserves_backdrop() {
        let clip_rect = Rect {
            x: 10.,
            y: 10.,
            width: 80.,
            height: 60.,
        };
        let list = DisplayList {
            items: vec![
                // Blue backdrop behind the clipped box.
                DisplayItem::Rect {
                    rect: Rect {
                        x: 0.,
                        y: 0.,
                        width: 100.,
                        height: 80.,
                    },
                    color: [20, 40, 200, 255],
                },
                DisplayItem::PushClip {
                    rect: clip_rect,
                    radii: [(16., 16.); 4],
                },
                // Red child filling the entire clip rect.
                DisplayItem::Rect {
                    rect: clip_rect,
                    color: [220, 30, 30, 255],
                },
                DisplayItem::PopClip,
            ],
            boxes: Vec::new(),
            content_height: 80.,
            width: 100,
            images: Vec::new(),
        };
        let offsets = ScrollOffsets::default();
        let img = rasterize_scrolled(&list, 80, 0., &offsets).unwrap();
        // Center of clipped box is solid red.
        assert_eq!(img.get_pixel(50, 40).0, [220, 30, 30, 255]);
        // All four extreme corner pixels of clip_rect lie outside the 16px ellipse
        // and must show the blue backdrop unchanged.
        for (x, y) in [(10, 10), (89, 10), (89, 69), (10, 69)] {
            assert_eq!(
                img.get_pixel(x, y).0,
                [20, 40, 200, 255],
                "corner pixel ({x},{y}) should be clipped to backdrop"
            );
        }
        // Straight edges outside the 16px corner radius remain solid red.
        assert_eq!(img.get_pixel(50, 10).0, [220, 30, 30, 255]);
        assert_eq!(img.get_pixel(10, 40).0, [220, 30, 30, 255]);
    }

    #[test]
    fn blit_glyph_matches_blend_and_clips_cleanly() {
        let coverage: Vec<u8> = (0..64).map(|i| ((i * 4) as u8).min(255)).collect();
        let bitmap = super::text::GlyphBitmap {
            left: 0,
            top: 0,
            width: 8,
            height: 8,
            coverage: coverage.clone(),
            color: None,
        };
        let clip = [2, 2, 12, 12];
        for (color, in_opacity_layer) in [
            ([30, 90, 200, 255], false),
            ([30, 90, 200, 140], false),
            ([200, 40, 20, 255], true),
            ([200, 40, 20, 160], true),
        ] {
            let mut fast = Canvas::new(16, 16);
            let mut ref_canvas = Canvas::new(16, 16);
            fast.fill_rect(0, 0, 16, 16, [240, 230, 210, 255]);
            ref_canvas.fill_rect(0, 0, 16, 16, [240, 230, 210, 255]);
            if in_opacity_layer {
                fast.push_layer(0.75);
                ref_canvas.push_layer(0.75);
            }
            for (left, top) in [(-3, -2), (0, 1), (6, 7), (14, 14)] {
                fast.blit_glyph(&bitmap, left, top, color, clip);
                for row in 0..bitmap.height {
                    let y = top + row as i32;
                    if !(clip[1]..clip[3]).contains(&y) || y < 0 || y >= 16 {
                        continue;
                    }
                    for col in 0..bitmap.width {
                        let x = left + col as i32;
                        if !(clip[0]..clip[2]).contains(&x) || x < 0 || x >= 16 {
                            continue;
                        }
                        let cov = f32::from(bitmap.coverage[row * bitmap.width + col]) / 255.;
                        if cov > 0. {
                            ref_canvas.blend(x as usize, y as usize, color, cov);
                        }
                    }
                }
            }
            let fast_img = fast.into_image();
            let ref_img = ref_canvas.into_image();
            for y in 0..16 {
                for x in 0..16 {
                    let a = fast_img.get_pixel(x, y).0;
                    let b = ref_img.get_pixel(x, y).0;
                    for ch in 0..4 {
                        assert!(
                            a[ch].abs_diff(b[ch]) <= 1,
                            "pixel ({x},{y}) ch {ch} color={color:?} layer={in_opacity_layer}: fast={a:?} ref={b:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn scroll_image_handles_fractional_scales_without_seams() {
        let doc = crate::dom::Document::new();
        let node = doc.root;
        let mut items = vec![DisplayItem::Rect {
            rect: Rect {
                x: 0.,
                y: 0.,
                width: 120.,
                height: 600.,
            },
            color: [248, 248, 250, 255],
        }];
        for i in 0..24 {
            let y = 30. + i as f32 * 22.;
            items.push(DisplayItem::RoundedRect {
                rect: Rect {
                    x: 8.,
                    y,
                    width: 104.,
                    height: 16.,
                },
                radii: [(4., 4.); 4],
                color: [(i * 17 % 255) as u8, 120, 200, 255],
            });
            items.push(DisplayItem::Text {
                node,
                x: 14.,
                baseline: y + 12.,
                text: format!("Line {i}").into(),
                size: 12.,
                face: Face::Sans,
                color: [20, 20, 30, 255],
                href: None,
                letter_spacing: 0.,
            });
        }
        // Fixed header + sticky banner.
        items.push(DisplayItem::PushFixed);
        items.push(DisplayItem::Rect {
            rect: Rect {
                x: 0.,
                y: 0.,
                width: 120.,
                height: 20.,
            },
            color: [20, 40, 80, 255],
        });
        items.push(DisplayItem::PopSticky);
        items.push(DisplayItem::PushSticky {
            sticky: StickyBox {
                rect: Rect {
                    x: 8.,
                    y: 70.,
                    width: 104.,
                    height: 18.,
                },
                margin: [0.; 4],
                top: Some(22.),
                bottom: None,
                min_x: None,
                max_x: None,
            },
            container: Some(Rect {
                x: 0.,
                y: 20.,
                width: 120.,
                height: 500.,
            }),
        });
        items.push(DisplayItem::Rect {
            rect: Rect {
                x: 8.,
                y: 70.,
                width: 104.,
                height: 18.,
            },
            color: [220, 60, 40, 255],
        });
        items.push(DisplayItem::PopSticky);

        let dl = DisplayList {
            items,
            boxes: Vec::new(),
            content_height: 600.,
            width: 120,
            images: Vec::new(),
        };
        let offsets = ScrollOffsets::default();
        // Simulate 125% HiDPI wheel steps: fractional physical scroll offsets.
        let scrolls = [0.0f32, 37.5, 75.0, 112.5, 131.25, 93.75, 56.25, 18.75, 0.0];
        let mut img = rasterize_scrolled(&dl, 180, scrolls[0], &offsets).unwrap();
        for pair in scrolls.windows(2) {
            assert!(
                scroll_image(&dl, &mut img, pair[0], pair[1], &offsets),
                "fractional scroll {} -> {} should take fast path",
                pair[0],
                pair[1]
            );
            let full = rasterize_scrolled(&dl, 180, pair[1], &offsets).unwrap();
            assert_eq!(
                img, full,
                "fractional scroll {} -> {} must match full raster",
                pair[0], pair[1]
            );
        }
    }

    #[test]
    fn off_band_clipped_subtrees_preserve_stack_balance() {
        let doc = crate::dom::Document::new();
        let scroll_node = doc.root;
        let mut items = vec![
            DisplayItem::Rect {
                rect: Rect {
                    x: 0.,
                    y: 0.,
                    width: 128.,
                    height: 320.,
                },
                color: [255, 255, 255, 255],
            },
            // Off-band clipped subtree containing every push/pop container kind.
            DisplayItem::PushClip {
                rect: Rect {
                    x: 0.,
                    y: 260.,
                    width: 128.,
                    height: 40.,
                },
                radii: [(6., 6.); 4],
            },
            DisplayItem::PushOpacity { opacity: 0.5 },
            DisplayItem::PushFilter {
                filters: vec![FilterOp::Blur(2.)],
            },
            DisplayItem::PushTransform {
                matrix: [1., 0., 0., 1., 10., 10.],
            },
            DisplayItem::PushScroll { node: scroll_node },
            DisplayItem::PushFixed,
            DisplayItem::Rect {
                rect: Rect {
                    x: 10.,
                    y: 265.,
                    width: 50.,
                    height: 20.,
                },
                color: [0, 180, 0, 255],
            },
            DisplayItem::PopSticky,
            DisplayItem::PopScroll,
            DisplayItem::PopTransform,
            DisplayItem::PopFilter,
            DisplayItem::PopOpacity,
            DisplayItem::PopClip,
            // Visible item after the skipped subtree must paint at exact position.
            DisplayItem::Rect {
                rect: Rect {
                    x: 16.,
                    y: 20.,
                    width: 40.,
                    height: 30.,
                },
                color: [200, 30, 30, 255],
            },
        ];
        // Also an off-band opacity+filter group outside PushClip (tests lazy layers).
        items.extend([
            DisplayItem::PushOpacity { opacity: 0.6 },
            DisplayItem::PushFilter {
                filters: vec![FilterOp::Grayscale(1.)],
            },
            DisplayItem::RoundedRect {
                rect: Rect {
                    x: 10.,
                    y: 280.,
                    width: 40.,
                    height: 20.,
                },
                radii: [(4., 4.); 4],
                color: [30, 30, 200, 255],
            },
            DisplayItem::PopFilter,
            DisplayItem::PopOpacity,
        ]);
        let dl = DisplayList {
            items,
            boxes: Vec::new(),
            content_height: 320.,
            width: 128,
            images: Vec::new(),
        };
        let offsets = ScrollOffsets::default();
        let single = rasterize_in_bands(&dl, 200, 0., &offsets, 1, 0);
        let banded = rasterize_in_bands(&dl, 200, 0., &offsets, 4, 0);
        assert_eq!(single, banded);
        assert_eq!(single.get_pixel(20, 25).0, [200, 30, 30, 255]);
    }
}
