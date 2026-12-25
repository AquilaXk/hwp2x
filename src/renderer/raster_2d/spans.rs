//! Horizontal run-length encoded (RLE) coverage spans, scissor rectangles, and alpha masks
//! for the pure-Rust 2D software rasterizer.

use crate::units::RectPx;

/// Exact round-to-nearest integer division by 255 for products `a * b` in `0..=65025`.
#[inline(always)]
pub const fn div255(v: u32) -> u32 {
    (v + 128 + ((v + 128) >> 8)) >> 8
}

/// Horizontal run of consecutive pixels sharing the same 8-bit analytical coverage (`0..=255`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CoverageSpan {
    /// Starting pixel X coordinate on the scanline.
    pub x: u32,
    /// Number of consecutive pixels in this run (`len >= 1`).
    pub len: u32,
    /// Analytical coverage level in `0..=255` (`255` = 100% covered).
    pub coverage: u8,
}

impl CoverageSpan {
    #[inline]
    pub const fn new(x: u32, len: u32, coverage: u8) -> Self {
        Self { x, len, coverage }
    }

    #[inline]
    pub const fn x_end(self) -> u32 {
        self.x.saturating_add(self.len)
    }
}

/// Integer pixel-aligned scissor clipping rectangle `[x, x + width) × [y, y + height)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct ScissorRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl ScissorRect {
    #[inline]
    pub const fn new(x: u32, y: u32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    #[inline]
    pub const fn full(width: u32, height: u32) -> Self {
        Self {
            x: 0,
            y: 0,
            width,
            height,
        }
    }

    /// Construct a pixel-aligned scissor rect clamped to `[0, max_w) × [0, max_h)`.
    pub fn from_rect_px(rect: RectPx, max_w: u32, max_h: u32) -> Self {
        if !rect.x.is_finite()
            || !rect.y.is_finite()
            || !rect.width.is_finite()
            || !rect.height.is_finite()
            || rect.width <= 0.0
            || rect.height <= 0.0
        {
            return Self::default();
        }
        let x0 = rect.x.floor().clamp(0.0, max_w as f64) as u32;
        let y0 = rect.y.floor().clamp(0.0, max_h as f64) as u32;
        let x1 = (rect.x + rect.width).ceil().clamp(0.0, max_w as f64) as u32;
        let y1 = (rect.y + rect.height).ceil().clamp(0.0, max_h as f64) as u32;
        Self {
            x: x0,
            y: y0,
            width: x1.saturating_sub(x0),
            height: y1.saturating_sub(y0),
        }
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0
    }

    #[inline]
    pub const fn right(&self) -> u32 {
        self.x.saturating_add(self.width)
    }

    #[inline]
    pub const fn bottom(&self) -> u32 {
        self.y.saturating_add(self.height)
    }

    #[inline]
    pub const fn contains_y(&self, y: u32) -> bool {
        y >= self.y && y < self.bottom()
    }

    #[inline]
    pub const fn contains_point(&self, x: u32, y: u32) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }

    /// Compute the intersection of two scissor rectangles.
    #[inline]
    pub fn intersect(&self, other: &Self) -> Self {
        let x0 = self.x.max(other.x);
        let y0 = self.y.max(other.y);
        let x1 = self.right().min(other.right());
        let y1 = self.bottom().min(other.bottom());
        if x1 <= x0 || y1 <= y0 {
            Self::default()
        } else {
            Self {
                x: x0,
                y: y0,
                width: x1 - x0,
                height: y1 - y0,
            }
        }
    }

    /// Clip a horizontal span `[x, x + len)` against this scissor rect's X bounds.
    #[inline]
    pub fn clip_horizontal(&self, x: u32, len: u32) -> Option<(u32, u32)> {
        if self.is_empty() || len == 0 {
            return None;
        }
        let sx0 = x.max(self.x);
        let sx1 = x.saturating_add(len).min(self.right());
        if sx1 > sx0 {
            Some((sx0, sx1 - sx0))
        } else {
            None
        }
    }
}

/// Compact scanline-indexed RLE coverage buffer produced by the analytical edge rasterizer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpanBuffer {
    width: u32,
    height: u32,
    spans: Vec<CoverageSpan>,
    /// Start index into `spans` for each scanline `y` (`len == height + 1`).
    row_offsets: Vec<usize>,
}

impl SpanBuffer {
    pub fn empty(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            spans: Vec::new(),
            row_offsets: vec![0; height as usize + 1],
        }
    }

    #[inline]
    pub const fn width(&self) -> u32 {
        self.width
    }

    #[inline]
    pub const fn height(&self) -> u32 {
        self.height
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.spans.is_empty()
    }

    #[inline]
    pub fn span_count(&self) -> usize {
        self.spans.len()
    }

    #[inline]
    pub fn all_spans(&self) -> &[CoverageSpan] {
        &self.spans
    }

    /// Return the RLE coverage spans for scanline `y`.
    #[inline]
    pub fn row_spans(&self, y: u32) -> &[CoverageSpan] {
        let yi = y as usize;
        if yi >= self.height as usize {
            return &[];
        }
        let start = self.row_offsets[yi];
        let end = self.row_offsets[yi + 1];
        &self.spans[start..end]
    }

    /// Iterate over `(y, spans)` for every scanline containing at least one span.
    pub fn non_empty_rows(&self) -> impl Iterator<Item = (u32, &[CoverageSpan])> {
        (0..self.height).filter_map(|y| {
            let row = self.row_spans(y);
            (!row.is_empty()).then_some((y, row))
        })
    }

    /// Query the analytical 8-bit coverage at pixel `(x, y)`.
    pub fn coverage_at(&self, x: u32, y: u32) -> u8 {
        if x >= self.width || y >= self.height {
            return 0;
        }
        let row = self.row_spans(y);
        // Spans on each row are sorted by `x` and non-overlapping.
        let idx = row.partition_point(|s| s.x_end() <= x);
        if let Some(span) = row.get(idx)
            && x >= span.x
            && x < span.x_end()
        {
            return span.coverage;
        }
        0
    }

    /// Sum of fractional pixel coverages across the entire buffer (matches geometric area).
    pub fn total_coverage_area(&self) -> f64 {
        let sum_u64: u64 = self
            .spans
            .iter()
            .map(|s| u64::from(s.len) * u64::from(s.coverage))
            .sum();
        (sum_u64 as f64) / 255.0
    }

    /// Materialize this RLE span buffer into a dense 8-bit [`AlphaMask`].
    pub fn to_alpha_mask(&self) -> AlphaMask {
        AlphaMask::from_spans(self)
    }
}

/// Streaming builder that RLE-compresses scanline coverage runs into a [`SpanBuffer`].
pub struct SpanBufferBuilder {
    width: u32,
    height: u32,
    spans: Vec<CoverageSpan>,
    row_offsets: Vec<usize>,
    next_row: u32,
    current_row_start: usize,
    in_row: bool,
}

impl SpanBufferBuilder {
    pub fn new(width: u32, height: u32) -> Self {
        let mut row_offsets = Vec::with_capacity(height as usize + 1);
        row_offsets.push(0);
        Self {
            width,
            height,
            spans: Vec::new(),
            row_offsets,
            next_row: 0,
            current_row_start: 0,
            in_row: false,
        }
    }

    /// Begin emitting spans for scanline `y` (must be strictly increasing).
    pub fn begin_row(&mut self, y: u32) {
        debug_assert!(!self.in_row, "previous row must be ended before begin_row");
        debug_assert!(
            y >= self.next_row,
            "rows must be emitted in ascending order"
        );
        debug_assert!(y < self.height, "row y out of bounds");
        while self.next_row < y {
            self.row_offsets.push(self.spans.len());
            self.next_row += 1;
        }
        self.current_row_start = self.spans.len();
        self.in_row = true;
    }

    /// Push a horizontal span `[x, x + len)` with `coverage`, coalescing adjacent equal runs.
    #[inline]
    pub fn push_span(&mut self, x: u32, len: u32, coverage: u8) {
        if coverage == 0 || len == 0 || x >= self.width {
            return;
        }
        let clamped_len = len.min(self.width - x);
        if clamped_len == 0 {
            return;
        }
        if self.spans.len() > self.current_row_start
            && let Some(last) = self.spans.last_mut()
            && last.coverage == coverage
            && last.x_end() == x
        {
            last.len += clamped_len;
            return;
        }
        self.spans.push(CoverageSpan {
            x,
            len: clamped_len,
            coverage,
        });
    }

    /// Push a single pixel's coverage, automatically coalescing into the active RLE run.
    #[inline]
    pub fn push_pixel(&mut self, x: u32, coverage: u8) {
        self.push_span(x, 1, coverage);
    }

    /// RLE-compress a contiguous slice of per-pixel coverages starting at `x_offset`.
    pub fn push_coverage_slice(&mut self, x_offset: u32, coverages: &[u8]) {
        let mut i = 0;
        let n = coverages.len();
        while i < n {
            let cov = coverages[i];
            if cov == 0 {
                i += 1;
                continue;
            }
            let run_start = i;
            i += 1;
            while i < n && coverages[i] == cov {
                i += 1;
            }
            self.push_span(
                x_offset.saturating_add(run_start as u32),
                (i - run_start) as u32,
                cov,
            );
        }
    }

    /// Finish the current scanline.
    pub fn end_row(&mut self) {
        if self.in_row {
            self.row_offsets.push(self.spans.len());
            self.next_row += 1;
            self.in_row = false;
        }
    }

    /// Finalize and return the immutable [`SpanBuffer`].
    pub fn finish(mut self) -> SpanBuffer {
        if self.in_row {
            self.end_row();
        }
        while self.next_row < self.height {
            self.row_offsets.push(self.spans.len());
            self.next_row += 1;
        }
        debug_assert_eq!(self.row_offsets.len(), self.height as usize + 1);
        SpanBuffer {
            width: self.width,
            height: self.height,
            spans: self.spans,
            row_offsets: self.row_offsets,
        }
    }
}

/// Dense 8-bit anti-aliased alpha mask (`0..=255` per pixel) used for arbitrary clip paths.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlphaMask {
    width: u32,
    height: u32,
    data: Vec<u8>,
}

impl AlphaMask {
    /// Create a fully opaque (`255`) alpha mask.
    pub fn full(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            data: vec![255; width as usize * height as usize],
        }
    }

    /// Create a fully transparent (`0`) alpha mask.
    pub fn empty(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            data: vec![0; width as usize * height as usize],
        }
    }

    /// Build an alpha mask directly from a [`SpanBuffer`].
    pub fn from_spans(spans: &SpanBuffer) -> Self {
        let mut mask = Self::empty(spans.width, spans.height);
        let w = spans.width as usize;
        for (y, row_spans) in spans.non_empty_rows() {
            let row = &mut mask.data[y as usize * w..(y as usize + 1) * w];
            for span in row_spans {
                let start = span.x as usize;
                let end = (span.x_end() as usize).min(w);
                row[start..end].fill(span.coverage);
            }
        }
        mask
    }

    #[inline]
    pub const fn width(&self) -> u32 {
        self.width
    }

    #[inline]
    pub const fn height(&self) -> u32 {
        self.height
    }

    #[inline]
    pub fn data(&self) -> &[u8] {
        &self.data
    }

    #[inline]
    pub fn row(&self, y: u32) -> &[u8] {
        let w = self.width as usize;
        let start = y as usize * w;
        &self.data[start..start + w]
    }

    #[inline]
    pub fn coverage_at(&self, x: u32, y: u32) -> u8 {
        if x >= self.width || y >= self.height {
            return 0;
        }
        self.data[y as usize * self.width as usize + x as usize]
    }

    /// Intersect this mask in-place with a [`SpanBuffer`] (`new_alpha = old_alpha * span_cov / 255`).
    pub fn intersect_spans(&mut self, spans: &SpanBuffer) {
        let w = self.width as usize;
        let h = self.height.min(spans.height);
        for y in 0..h {
            let row_start = y as usize * w;
            let row = &mut self.data[row_start..row_start + w];
            let row_spans = spans.row_spans(y);
            if row_spans.is_empty() {
                row.fill(0);
                continue;
            }
            let mut cursor = 0usize;
            for span in row_spans {
                let sx0 = (span.x as usize).min(w);
                let sx1 = (span.x_end() as usize).min(w);
                if cursor < sx0 {
                    row[cursor..sx0].fill(0);
                }
                if span.coverage < 255 {
                    let cov = u32::from(span.coverage);
                    for px in &mut row[sx0..sx1] {
                        *px = div255(u32::from(*px) * cov) as u8;
                    }
                }
                cursor = sx1;
            }
            if cursor < w {
                row[cursor..w].fill(0);
            }
        }
        for y in h..self.height {
            let row_start = y as usize * w;
            self.data[row_start..row_start + w].fill(0);
        }
    }

    /// Intersect this mask in-place with another [`AlphaMask`].
    pub fn intersect_mask(&mut self, other: &Self) {
        debug_assert_eq!(self.width, other.width);
        debug_assert_eq!(self.height, other.height);
        for (dst, &src) in self.data.iter_mut().zip(other.data.iter()) {
            *dst = div255(u32::from(*dst) * u32::from(src)) as u8;
        }
    }

    /// Sum of fractional pixel coverages across this mask.
    pub fn total_coverage_area(&self) -> f64 {
        let sum: u64 = self.data.iter().map(|&v| u64::from(v)).sum();
        (sum as f64) / 255.0
    }
}
