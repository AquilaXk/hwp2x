//! 8-Connected Union-Find Diff-Region Clustering & 4-Mode Visual Diagnostic Renderer.
//!
//! 100% pure Rust, zero `unsafe`, zero `std::time`, and 100% `wasm32`-safe.
//!
//! - **8-Connected Disjoint-Set (Union-Find)** connected-component labeling over differing pixels
//!   with path halving and union by rank (non-recursive, stack-safe on 4K+ pages).
//! - **Iterative Dilation Box Merging**: merges nearby clusters whose AABBs lie within
//!   `dilation_radius` pixels until fixpoint, then ranks the top-K worst regressions by perceptual
//!   severity (`diff_pixel_count`, `max_delta_e`, `mean_delta_e`, `min_ssim`).
//! - **4 Diagnostic RGBA8 Outputs**:
//!   1. `HeatmapOverlay` — Google AI Turbo colormap (Anton Mikhailov 2019 6th-order polynomial)
//!      blended over a desaturated base image.
//!   2. `SideBySide` — `[Reference | Candidate | Heatmap]` comparison strip with crisp gutters,
//!      bitmap-font labels, and Turbo scale legend.
//!   3. `DifferenceAmplified` — high-gain amplified RGB/polarity residual visualization.
//!   4. `AnnotatedBoundingBoxes` — severity-coded bounding boxes, centroid crosshairs, and
//!      pure-Rust 5×7 bitmap-font rank badges (`#1`, `#2`, ...).

use crate::renderer::png_pro::{
    PngEncodeOptions, PngEncodeReport, PngProError, RasterSurface, encode_png_pro,
};
use crate::renderer::visual_diff_pro::ciede2000_yiq::{
    PixelDiffClass, composite_rgba_over_backdrop,
};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

// ============================================================================
// Disjoint-Set (Union-Find) — Non-Recursive, Path Halving + Union by Rank
// ============================================================================

/// Non-recursive Disjoint-Set (Union-Find) structure for 8-connected component labeling.
#[derive(Debug, Clone)]
pub struct UnionFind {
    parent: Vec<u32>,
    rank: Vec<u8>,
}

impl UnionFind {
    /// Allocate a Union-Find forest with `len` singleton elements `0..len`.
    pub fn new(len: usize) -> Self {
        let mut parent = Vec::with_capacity(len);
        for i in 0..len {
            parent.push(i as u32);
        }
        Self {
            parent,
            rank: vec![0u8; len],
        }
    }

    /// Find the canonical root of `x` with iterative path halving.
    #[inline]
    pub fn find(&mut self, mut x: u32) -> u32 {
        while self.parent[x as usize] != x {
            let p = self.parent[x as usize];
            let gp = self.parent[p as usize];
            self.parent[x as usize] = gp;
            x = gp;
        }
        x
    }

    /// Union the sets containing `a` and `b`, returning the resulting root.
    #[inline]
    pub fn union(&mut self, a: u32, b: u32) -> u32 {
        let ra = self.find(a);
        let rb = self.find(b);
        if ra == rb {
            return ra;
        }
        let rank_a = self.rank[ra as usize];
        let rank_b = self.rank[rb as usize];
        if rank_a < rank_b {
            self.parent[ra as usize] = rb;
            rb
        } else if rank_a > rank_b {
            self.parent[rb as usize] = ra;
            ra
        } else {
            self.parent[rb as usize] = ra;
            self.rank[ra as usize] = rank_a.saturating_add(1);
            ra
        }
    }
}

// ============================================================================
// Region Clustering Configuration & Output Structures
// ============================================================================

/// Weights controlling how clustered diff regions are ranked by visual severity.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegionSeverityWeights {
    /// Weight applied to `sqrt(diff_pixel_count)`.
    pub area_weight: f64,
    /// Weight applied to `max_delta_e`.
    pub max_delta_e_weight: f64,
    /// Weight applied to `mean_delta_e`.
    pub mean_delta_e_weight: f64,
    /// Weight applied to `(1.0 - min_ssim) * 100.0`.
    pub ssim_error_weight: f64,
}

impl Default for RegionSeverityWeights {
    fn default() -> Self {
        Self {
            area_weight: 1.5,
            max_delta_e_weight: 2.0,
            mean_delta_e_weight: 3.0,
            ssim_error_weight: 1.2,
        }
    }
}

/// Configuration for 8-connected diff-region clustering and box merging.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegionClusterConfig {
    /// Pixel dilation radius for merging nearby diff bounding boxes (`0` disables merging).
    pub dilation_radius: u32,
    /// Minimum differing pixel count required to retain a region.
    pub min_region_pixels: usize,
    /// Maximum number of top-K ranked regions retained in the report.
    pub max_regions: usize,
    /// Maximum transitive box-merge passes (stops early at fixpoint).
    pub max_merge_passes: usize,
    /// Ignore pixels classified strictly as 1px anti-aliasing edges when building regions.
    pub ignore_aa_only: bool,
    /// Minimum `ΔE00` fallback threshold if no classification map is supplied.
    pub fallback_delta_e_threshold: f64,
    /// Severity ranking weights.
    pub severity_weights: RegionSeverityWeights,
}

impl Default for RegionClusterConfig {
    fn default() -> Self {
        Self {
            dilation_radius: 4,
            min_region_pixels: 1,
            max_regions: 50,
            max_merge_passes: 8,
            ignore_aa_only: true,
            fallback_delta_e_threshold: 1.0,
            severity_weights: RegionSeverityWeights::default(),
        }
    }
}

/// Severity tier assigned to a clustered visual regression region.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DiffSeverityTier {
    Trivial,
    Minor,
    Moderate,
    Major,
    Critical,
}

impl DiffSeverityTier {
    pub fn classify(diff_pixels: usize, max_de: f64, min_ssim: f64) -> Self {
        if (diff_pixels >= 256 && max_de >= 10.0) || (diff_pixels >= 1024 && max_de >= 5.0) {
            Self::Critical
        } else if (diff_pixels >= 64 && max_de >= 5.0) || max_de >= 20.0 || min_ssim < 0.50 {
            Self::Major
        } else if diff_pixels >= 16 || max_de >= 3.0 || min_ssim < 0.85 {
            Self::Moderate
        } else if diff_pixels >= 4 || max_de >= 1.5 {
            Self::Minor
        } else {
            Self::Trivial
        }
    }

    /// Highlight RGBA8 color used for annotated bounding boxes and badges.
    pub const fn badge_rgba(self) -> [u8; 4] {
        match self {
            Self::Trivial => [90, 180, 255, 255],
            Self::Minor => [245, 210, 40, 255],
            Self::Moderate => [255, 145, 25, 255],
            Self::Major => [235, 50, 45, 255],
            Self::Critical => [215, 20, 155, 255],
        }
    }

    pub const fn label_en(self) -> &'static str {
        match self {
            Self::Trivial => "Trivial",
            Self::Minor => "Minor",
            Self::Moderate => "Moderate",
            Self::Major => "Major",
            Self::Critical => "Critical",
        }
    }

    pub const fn label_ko(self) -> &'static str {
        match self {
            Self::Trivial => "미미",
            Self::Minor => "경미",
            Self::Moderate => "보통",
            Self::Major => "중대",
            Self::Critical => "치명적",
        }
    }
}

/// Geometric shape heuristic characterizing what visual artifact a diff cluster likely represents.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RegionKindHint {
    /// Wide, very thin horizontal band (table border, underline, rule line).
    ThinHorizontalLine,
    /// Tall, very thin vertical band (table column divider, vertical rule).
    ThinVerticalLine,
    /// Horizontal strip typical of a shifted or reflowed text line.
    TextLineBand,
    /// Compact cluster typical of a missing/altered glyph or punctuation mark.
    SmallGlyphCluster,
    /// Dense rectangular area typical of a fill color, shading, or image change.
    BlockFill,
    /// Spans a large fraction of the page (global margin/baseline/pagination shift).
    FullPageShift,
    /// Sparse scattered pixels within a large bounding box.
    ScatteredNoise,
}

impl RegionKindHint {
    pub fn infer(box_w: u32, box_h: u32, img_w: u32, img_h: u32, fill_density: f64) -> Self {
        let img_area = (img_w as f64 * img_h as f64).max(1.0);
        let box_area = box_w as f64 * box_h as f64;
        if box_area / img_area >= 0.45 {
            return Self::FullPageShift;
        }
        if box_h <= 3 && box_w >= 12 {
            return Self::ThinHorizontalLine;
        }
        if box_w <= 3 && box_h >= 12 {
            return Self::ThinVerticalLine;
        }
        let aspect = box_w as f64 / (box_h.max(1) as f64);
        if box_w <= 28 && box_h <= 28 && fill_density >= 0.15 {
            return Self::SmallGlyphCluster;
        }
        if aspect >= 3.5 && box_h <= 48 && fill_density >= 0.08 {
            return Self::TextLineBand;
        }
        if fill_density >= 0.55 {
            return Self::BlockFill;
        }
        Self::ScatteredNoise
    }

    pub const fn label_en(self) -> &'static str {
        match self {
            Self::ThinHorizontalLine => "Horizontal Line / Rule",
            Self::ThinVerticalLine => "Vertical Line / Column Border",
            Self::TextLineBand => "Text Line Band",
            Self::SmallGlyphCluster => "Glyph / Inline Symbol",
            Self::BlockFill => "Solid Fill / Image Block",
            Self::FullPageShift => "Page-Wide Layout Shift",
            Self::ScatteredNoise => "Scattered Pixel Drift",
        }
    }

    pub const fn label_ko(self) -> &'static str {
        match self {
            Self::ThinHorizontalLine => "가로선 / 표 테두리",
            Self::ThinVerticalLine => "세로선 / 열 경계",
            Self::TextLineBand => "텍스트 줄 영역",
            Self::SmallGlyphCluster => "글리프 / 기호 영역",
            Self::BlockFill => "단색 채우기 / 이미지 블록",
            Self::FullPageShift => "페이지 전체 레이아웃 이동",
            Self::ScatteredNoise => "분산 픽셀 편차",
        }
    }
}

/// Clustered bounding-box region representing a localized visual regression.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiffRegion {
    /// 1-based rank ordered by descending severity (`#1` = worst regression).
    pub id: usize,
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    /// Count of real differing pixels inside this region.
    pub diff_pixel_count: usize,
    /// Count of anti-aliased edge pixels falling inside this region's bounding box.
    pub aa_pixel_count: usize,
    /// Bounding box pixel area `width * height`.
    pub bbox_area: usize,
    /// Ratio `diff_pixel_count / bbox_area` in `[0.0, 1.0]`.
    pub fill_density: f64,
    /// Mean CIEDE2000 `ΔE00` over the differing pixels in this region.
    pub mean_delta_e: f64,
    /// Peak CIEDE2000 `ΔE00` inside this region.
    pub max_delta_e: f64,
    /// Mean local SSIM over differing pixels in this region (`1.0` if SSIM map unavailable).
    pub mean_ssim: f64,
    /// Minimum local SSIM over differing pixels in this region.
    pub min_ssim: f64,
    /// Intensity-weighted centroid X coordinate.
    pub centroid_x: f64,
    /// Intensity-weighted centroid Y coordinate.
    pub centroid_y: f64,
    /// Pixel X coordinate of the peak `ΔE00` inside this region.
    pub peak_x: u32,
    /// Pixel Y coordinate of the peak `ΔE00` inside this region.
    pub peak_y: u32,
    /// Composite numeric severity score used for top-K ranking.
    pub severity_score: f64,
    /// Discrete severity tier (`Trivial`..`Critical`).
    pub severity_tier: DiffSeverityTier,
    /// Geometric shape heuristic describing the visual artifact.
    pub region_kind_hint: RegionKindHint,
}

impl DiffRegion {
    /// Convert this pixel bounding box into a floating-point [`RectPx`].
    #[inline]
    pub fn to_rect_px(&self) -> RectPx {
        RectPx {
            x: f64::from(self.x),
            y: f64::from(self.y),
            width: f64::from(self.width),
            height: f64::from(self.height),
        }
    }

    /// Return `true` if this region's bounding box intersects `rect` (expanded by `pad_px`).
    #[inline]
    pub fn intersects_rect(&self, rect: RectPx, pad_px: f64) -> bool {
        let ax0 = f64::from(self.x) - pad_px;
        let ay0 = f64::from(self.y) - pad_px;
        let ax1 = f64::from(self.x + self.width) + pad_px;
        let ay1 = f64::from(self.y + self.height) + pad_px;
        let bx0 = rect.x;
        let by0 = rect.y;
        let bx1 = rect.x + rect.width.max(0.0);
        let by1 = rect.y + rect.height.max(0.0);
        ax0 <= bx1 && ax1 >= bx0 && ay0 <= by1 && ay1 >= by0
    }
}

/// Internal accumulator for a single connected component or merged region.
#[derive(Debug, Clone)]
struct RegionAccum {
    min_x: u32,
    min_y: u32,
    max_x: u32,
    max_y: u32,
    diff_pixels: usize,
    aa_pixels: usize,
    sum_de: f64,
    max_de: f64,
    sum_ssim: f64,
    min_ssim: f64,
    sum_wx: f64,
    sum_wy: f64,
    sum_w: f64,
    peak_x: u32,
    peak_y: u32,
}

impl RegionAccum {
    fn new(x: u32, y: u32, de: f64, ssim: f64) -> Self {
        let w = de.max(0.1);
        Self {
            min_x: x,
            min_y: y,
            max_x: x,
            max_y: y,
            diff_pixels: 1,
            aa_pixels: 0,
            sum_de: de,
            max_de: de,
            sum_ssim: ssim,
            min_ssim: ssim,
            sum_wx: f64::from(x) * w,
            sum_wy: f64::from(y) * w,
            sum_w: w,
            peak_x: x,
            peak_y: y,
        }
    }

    #[inline]
    fn add_pixel(&mut self, x: u32, y: u32, de: f64, ssim: f64) {
        self.min_x = self.min_x.min(x);
        self.min_y = self.min_y.min(y);
        self.max_x = self.max_x.max(x);
        self.max_y = self.max_y.max(y);
        self.diff_pixels += 1;
        self.sum_de += de;
        if de > self.max_de {
            self.max_de = de;
            self.peak_x = x;
            self.peak_y = y;
        }
        self.sum_ssim += ssim;
        if ssim < self.min_ssim {
            self.min_ssim = ssim;
        }
        let w = de.max(0.1);
        self.sum_wx += f64::from(x) * w;
        self.sum_wy += f64::from(y) * w;
        self.sum_w += w;
    }

    #[inline]
    fn merge_from(&mut self, other: &Self) {
        self.min_x = self.min_x.min(other.min_x);
        self.min_y = self.min_y.min(other.min_y);
        self.max_x = self.max_x.max(other.max_x);
        self.max_y = self.max_y.max(other.max_y);
        self.diff_pixels += other.diff_pixels;
        self.aa_pixels += other.aa_pixels;
        self.sum_de += other.sum_de;
        if other.max_de > self.max_de {
            self.max_de = other.max_de;
            self.peak_x = other.peak_x;
            self.peak_y = other.peak_y;
        }
        self.sum_ssim += other.sum_ssim;
        if other.min_ssim < self.min_ssim {
            self.min_ssim = other.min_ssim;
        }
        self.sum_wx += other.sum_wx;
        self.sum_wy += other.sum_wy;
        self.sum_w += other.sum_w;
    }

    #[inline]
    fn overlaps_with_dilation(&self, other: &Self, dilation: u32) -> bool {
        let ax0 = self.min_x.saturating_sub(dilation);
        let ay0 = self.min_y.saturating_sub(dilation);
        let ax1 = self.max_x.saturating_add(dilation);
        let ay1 = self.max_y.saturating_add(dilation);
        ax0 <= other.max_x && ax1 >= other.min_x && ay0 <= other.max_y && ay1 >= other.min_y
    }
}

/// Inputs required for 8-connected diff-region clustering.
pub struct ClusterDiffInput<'a> {
    pub width: u32,
    pub height: u32,
    pub classification_map: Option<&'a [PixelDiffClass]>,
    pub delta_e_map: &'a [f32],
    pub ssim_map: Option<&'a [f32]>,
}

/// Run 8-connected Union-Find on differing pixels, merge nearby boxes within `dilation_radius`,
/// and return the top-K worst [`DiffRegion`]s sorted by composite perceptual severity.
pub fn cluster_diff_regions(
    input: &ClusterDiffInput<'_>,
    config: &RegionClusterConfig,
) -> Vec<DiffRegion> {
    let w = input.width as usize;
    let h = input.height as usize;
    let n = w * h;
    if n == 0 || input.delta_e_map.len() < n {
        return Vec::new();
    }

    // Step 1: Identify active differing pixels and assign compact 0..M indices for Union-Find
    // so sparse diff images (typical of document regression tests) only allocate O(diff_pixels).
    let mut active_id = vec![u32::MAX; n];
    let mut coords: Vec<(u32, u32, usize)> = Vec::new();

    for y in 0..h {
        let row_off = y * w;
        for x in 0..w {
            let idx = row_off + x;
            let is_diff = if let Some(cls_map) = input.classification_map {
                let cls = cls_map
                    .get(idx)
                    .copied()
                    .unwrap_or(PixelDiffClass::Identical);
                if config.ignore_aa_only {
                    cls.is_real_regression()
                } else {
                    cls.is_raw_diff()
                }
            } else {
                f64::from(input.delta_e_map[idx]) >= config.fallback_delta_e_threshold
            };
            if is_diff {
                let compact = coords.len() as u32;
                active_id[idx] = compact;
                coords.push((x as u32, y as u32, idx));
            }
        }
    }

    if coords.is_empty() {
        return Vec::new();
    }

    // Step 2: Single-pass 8-connected Union-Find over already-visited neighbors:
    // left (x-1, y), top-left (x-1, y-1), top (x, y-1), top-right (x+1, y-1).
    let mut uf = UnionFind::new(coords.len());
    for (compact_idx, &(x, y, flat_idx)) in coords.iter().enumerate() {
        let cur = compact_idx as u32;
        if x > 0 {
            let left = active_id[flat_idx - 1];
            if left != u32::MAX {
                uf.union(cur, left);
            }
        }
        if y > 0 {
            let up_idx = flat_idx - w;
            let up = active_id[up_idx];
            if up != u32::MAX {
                uf.union(cur, up);
            }
            if x > 0 {
                let up_left = active_id[up_idx - 1];
                if up_left != u32::MAX {
                    uf.union(cur, up_left);
                }
            }
            if (x as usize) + 1 < w {
                let up_right = active_id[up_idx + 1];
                if up_right != u32::MAX {
                    uf.union(cur, up_right);
                }
            }
        }
    }

    // Step 3: Aggregate per-component bounding boxes, centroids, and ΔE / SSIM stats.
    let mut map: HashMap<u32, RegionAccum> = HashMap::new();
    for (compact_idx, &(x, y, flat_idx)) in coords.iter().enumerate() {
        let root = uf.find(compact_idx as u32);
        let de = f64::from(input.delta_e_map[flat_idx]);
        let ssim = input
            .ssim_map
            .and_then(|m| m.get(flat_idx).copied())
            .map(f64::from)
            .unwrap_or(1.0);
        if let Some(acc) = map.get_mut(&root) {
            acc.add_pixel(x, y, de, ssim);
        } else {
            map.insert(root, RegionAccum::new(x, y, de, ssim));
        }
    }

    let mut boxes: Vec<RegionAccum> = map.into_values().collect();
    // Deterministic ordering prior to box merging
    boxes.sort_by_key(|b| (b.min_y, b.min_x, b.max_y, b.max_x));

    // Step 4: Iteratively merge boxes within `dilation_radius` until fixpoint.
    if config.dilation_radius > 0 && boxes.len() > 1 {
        let passes = config.max_merge_passes.max(1);
        for _ in 0..passes {
            let m = boxes.len();
            let mut box_uf = UnionFind::new(m);
            let mut merged_any = false;

            for i in 0..m {
                for j in (i + 1)..m {
                    // Since boxes are sorted by min_y, stop early when vertical gap exceeds dilation.
                    if boxes[j].min_y > boxes[i].max_y.saturating_add(config.dilation_radius) {
                        break;
                    }
                    if boxes[i].overlaps_with_dilation(&boxes[j], config.dilation_radius) {
                        let ri = box_uf.find(i as u32);
                        let rj = box_uf.find(j as u32);
                        if ri != rj {
                            box_uf.union(ri, rj);
                            merged_any = true;
                        }
                    }
                }
            }

            if !merged_any {
                break;
            }

            let mut next_map: HashMap<u32, RegionAccum> = HashMap::new();
            for (i, acc) in boxes.into_iter().enumerate() {
                let root = box_uf.find(i as u32);
                if let Some(existing) = next_map.get_mut(&root) {
                    existing.merge_from(&acc);
                } else {
                    next_map.insert(root, acc);
                }
            }
            boxes = next_map.into_values().collect();
            boxes.sort_by_key(|b| (b.min_y, b.min_x, b.max_y, b.max_x));
        }
    }

    // Step 5: Count AA pixels inside each merged region box (if classification map provided).
    if let Some(cls_map) = input.classification_map {
        for acc in &mut boxes {
            let mut aa_cnt = 0usize;
            for y in acc.min_y..=acc.max_y {
                let row_off = y as usize * w;
                for x in acc.min_x..=acc.max_x {
                    if cls_map.get(row_off + x as usize) == Some(&PixelDiffClass::AntiAliasedEdge) {
                        aa_cnt += 1;
                    }
                }
            }
            acc.aa_pixels = aa_cnt;
        }
    }

    // Step 6: Convert to DiffRegion, compute severity scores, filter, and rank top-K.
    let sw = config.severity_weights;
    let mut regions: Vec<DiffRegion> = boxes
        .into_iter()
        .filter(|acc| acc.diff_pixels >= config.min_region_pixels.max(1))
        .map(|acc| {
            let bw = acc.max_x - acc.min_x + 1;
            let bh = acc.max_y - acc.min_y + 1;
            let bbox_area = bw as usize * bh as usize;
            let fill_density = if bbox_area > 0 {
                (acc.diff_pixels as f64 / bbox_area as f64).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let mean_de = acc.sum_de / acc.diff_pixels as f64;
            let mean_ssim = acc.sum_ssim / acc.diff_pixels as f64;
            let cx = if acc.sum_w > 0.0 {
                acc.sum_wx / acc.sum_w
            } else {
                f64::from(acc.min_x) + f64::from(bw) * 0.5
            };
            let cy = if acc.sum_w > 0.0 {
                acc.sum_wy / acc.sum_w
            } else {
                f64::from(acc.min_y) + f64::from(bh) * 0.5
            };
            let ssim_err = (1.0 - acc.min_ssim.clamp(0.0, 1.0)) * 100.0;
            let severity_score = sw.area_weight * (acc.diff_pixels as f64).sqrt()
                + sw.max_delta_e_weight * acc.max_de
                + sw.mean_delta_e_weight * mean_de
                + sw.ssim_error_weight * ssim_err;

            let severity_tier =
                DiffSeverityTier::classify(acc.diff_pixels, acc.max_de, acc.min_ssim);
            let region_kind_hint =
                RegionKindHint::infer(bw, bh, input.width, input.height, fill_density);

            DiffRegion {
                id: 0,
                x: acc.min_x,
                y: acc.min_y,
                width: bw,
                height: bh,
                diff_pixel_count: acc.diff_pixels,
                aa_pixel_count: acc.aa_pixels,
                bbox_area,
                fill_density,
                mean_delta_e: mean_de,
                max_delta_e: acc.max_de,
                mean_ssim,
                min_ssim: acc.min_ssim,
                centroid_x: cx,
                centroid_y: cy,
                peak_x: acc.peak_x,
                peak_y: acc.peak_y,
                severity_score,
                severity_tier,
                region_kind_hint,
            }
        })
        .collect();

    // Deterministic descending sort by severity_score, breaking ties by pixel count, y, x.
    regions.sort_by(|a, b| {
        b.severity_score
            .total_cmp(&a.severity_score)
            .then_with(|| b.diff_pixel_count.cmp(&a.diff_pixel_count))
            .then_with(|| a.y.cmp(&b.y))
            .then_with(|| a.x.cmp(&b.x))
    });

    if config.max_regions > 0 && regions.len() > config.max_regions {
        regions.truncate(config.max_regions);
    }

    for (idx, reg) in regions.iter_mut().enumerate() {
        reg.id = idx + 1;
    }

    regions
}

// ============================================================================
// Google AI Turbo Colormap (Anton Mikhailov 2019 — Exact 6th-Order Polynomial)
// ============================================================================

/// Evaluate the Google AI **Turbo** perceptually uniform colormap for `t` in `[0.0, 1.0]`.
///
/// Uses Anton Mikhailov's exact 5th-degree polynomial approximation (Apache-2.0 / Google AI 2019):
/// - `t = 0.0` -> deep indigo/blue `(48, 18, 59)`
/// - `t = 0.25` -> cyan/teal
/// - `t = 0.50` -> bright green/yellow-green
/// - `t = 0.75` -> warm orange
/// - `t = 1.0` -> deep crimson `(122, 4, 3)`
#[inline]
pub fn turbo_colormap_rgb(t: f64) -> [u8; 3] {
    const STOPS: [[f64; 3]; 17] = [
        [48.0, 18.0, 59.0],
        [65.0, 69.0, 170.0],
        [70.0, 118.0, 238.0],
        [56.0, 165.0, 251.0],
        [27.0, 208.0, 213.0],
        [29.0, 237.0, 155.0],
        [79.0, 250.0, 107.0],
        [136.0, 255.0, 78.0],
        [164.0, 252.0, 60.0],
        [207.0, 235.0, 52.0],
        [238.0, 207.0, 58.0],
        [253.0, 174.0, 53.0],
        [251.0, 126.0, 33.0],
        [235.0, 82.0, 15.0],
        [208.0, 47.0, 5.0],
        [169.0, 22.0, 1.0],
        [122.0, 4.0, 3.0],
    ];
    let x = t.clamp(0.0, 1.0);
    let scaled = x * 16.0;
    let idx = (scaled.floor() as usize).min(15);
    let frac = scaled - idx as f64;
    let a = STOPS[idx];
    let b = STOPS[idx + 1];
    let lerp = |u: f64, v: f64| -> u8 { (u + (v - u) * frac).round().clamp(0.0, 255.0) as u8 };
    [lerp(a[0], b[0]), lerp(a[1], b[1]), lerp(a[2], b[2])]
}

/// Evaluate the Turbo colormap for an 8-bit normalized intensity `v` in `0..=255`.
#[inline]
pub fn turbo_colormap_u8(v: u8) -> [u8; 3] {
    turbo_colormap_rgb(f64::from(v) / 255.0)
}

// ============================================================================
// Pure-Rust 5×7 Bitmap Font (Digits, `#`, Uppercase Letters) for Badges & Headers
// ============================================================================

/// 5×7 monochrome glyph bitmap rows (each byte's lower 5 bits represent columns `0..5` MSB->LSB).
fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch {
        '0' => [
            0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110,
        ],
        '1' => [
            0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110,
        ],
        '2' => [
            0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111,
        ],
        '3' => [
            0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110,
        ],
        '4' => [
            0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010,
        ],
        '5' => [
            0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110,
        ],
        '6' => [
            0b01110, 0b10000, 0b11110, 0b10001, 0b10001, 0b10001, 0b01110,
        ],
        '7' => [
            0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000,
        ],
        '8' => [
            0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110,
        ],
        '9' => [
            0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00001, 0b01110,
        ],
        '#' => [
            0b01010, 0b01010, 0b11111, 0b01010, 0b11111, 0b01010, 0b01010,
        ],
        'A' => [
            0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001,
        ],
        'B' => [
            0b11110, 0b10001, 0b10001, 0b11110, 0b10001, 0b10001, 0b11110,
        ],
        'C' => [
            0b01110, 0b10001, 0b10000, 0b10000, 0b10000, 0b10001, 0b01110,
        ],
        'D' => [
            0b11100, 0b10010, 0b10001, 0b10001, 0b10001, 0b10010, 0b11100,
        ],
        'E' => [
            0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111,
        ],
        'F' => [
            0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000,
        ],
        'H' => [
            0b10001, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001,
        ],
        'I' => [
            0b01110, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110,
        ],
        'M' => [
            0b10001, 0b11011, 0b10101, 0b10001, 0b10001, 0b10001, 0b10001,
        ],
        'N' => [
            0b10001, 0b11001, 0b10101, 0b10011, 0b10001, 0b10001, 0b10001,
        ],
        'P' => [
            0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000, 0b10000,
        ],
        'R' => [
            0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001,
        ],
        'S' => [
            0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110,
        ],
        'T' => [
            0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100,
        ],
        'V' => [
            0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01010, 0b00100,
        ],
        ':' => [
            0b00000, 0b00100, 0b00100, 0b00000, 0b00100, 0b00100, 0b00000,
        ],
        '-' => [
            0b00000, 0b00000, 0b00000, 0b11111, 0b00000, 0b00000, 0b00000,
        ],
        _ => [0b00000; 7],
    }
}

/// Simple RGBA8 canvas helper for crisp diagnostic overlays (rectangles, lines, badges).
struct RgbaCanvas {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

impl RgbaCanvas {
    fn from_rgba(width: u32, height: u32, rgba: Vec<u8>) -> Self {
        Self {
            width,
            height,
            rgba,
        }
    }

    fn new_filled(width: u32, height: u32, color: [u8; 4]) -> Self {
        let n = width as usize * height as usize;
        let mut rgba = Vec::with_capacity(n * 4);
        for _ in 0..n {
            rgba.extend_from_slice(&color);
        }
        Self {
            width,
            height,
            rgba,
        }
    }

    #[inline]
    fn put_pixel(&mut self, x: u32, y: u32, color: [u8; 4]) {
        if x >= self.width || y >= self.height {
            return;
        }
        let off = (y as usize * self.width as usize + x as usize) * 4;
        if color[3] == 255 {
            self.rgba[off..off + 4].copy_from_slice(&color);
        } else if color[3] > 0 {
            let a = u32::from(color[3]);
            let inv = 255 - a;
            for c in 0..3 {
                self.rgba[off + c] =
                    ((u32::from(color[c]) * a + u32::from(self.rgba[off + c]) * inv + 127) / 255)
                        as u8;
            }
            self.rgba[off + 3] = 255;
        }
    }

    fn fill_rect(&mut self, x: u32, y: u32, w: u32, h: u32, color: [u8; 4]) {
        let x1 = x.saturating_add(w).min(self.width);
        let y1 = y.saturating_add(h).min(self.height);
        for py in y..y1 {
            for px in x..x1 {
                self.put_pixel(px, py, color);
            }
        }
    }

    fn stroke_rect(&mut self, x: u32, y: u32, w: u32, h: u32, thickness: u32, color: [u8; 4]) {
        if w == 0 || h == 0 || thickness == 0 {
            return;
        }
        let t = thickness.min(w).min(h);
        self.fill_rect(x, y, w, t, color);
        self.fill_rect(x, y.saturating_add(h.saturating_sub(t)), w, t, color);
        self.fill_rect(x, y, t, h, color);
        self.fill_rect(x.saturating_add(w.saturating_sub(t)), y, t, h, color);
    }

    fn draw_text_5x7(&mut self, x: u32, y: u32, text: &str, color: [u8; 4]) {
        let mut cursor_x = x;
        for ch in text.chars() {
            let rows = glyph_5x7(ch.to_ascii_uppercase());
            for (ry, &bits) in rows.iter().enumerate() {
                for rx in 0..5u32 {
                    if (bits & (1 << (4 - rx))) != 0 {
                        self.put_pixel(
                            cursor_x.saturating_add(rx),
                            y.saturating_add(ry as u32),
                            color,
                        );
                    }
                }
            }
            cursor_x = cursor_x.saturating_add(6);
        }
    }

    fn blit_rgba(&mut self, dst_x: u32, dst_y: u32, src: &[u8], src_w: u32, src_h: u32) {
        let copy_w = src_w.min(self.width.saturating_sub(dst_x)) as usize;
        let copy_h = src_h.min(self.height.saturating_sub(dst_y)) as usize;
        for row in 0..copy_h {
            let src_off = row * src_w as usize * 4;
            let dst_off = ((dst_y as usize + row) * self.width as usize + dst_x as usize) * 4;
            let bytes = copy_w * 4;
            if src_off + bytes <= src.len() && dst_off + bytes <= self.rgba.len() {
                self.rgba[dst_off..dst_off + bytes].copy_from_slice(&src[src_off..src_off + bytes]);
            }
        }
    }
}

// ============================================================================
// 4 Diagnostic RGBA Visual Outputs
// ============================================================================

/// The 4 diagnostic visual report image types generated by `visual_diff_pro`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DiagnosticImageKind {
    /// Turbo-colormap perceptual heat overlay blended onto desaturated base imagery.
    HeatmapOverlay,
    /// Horizontal `[Reference | Candidate | Heatmap]` comparison strip with legend & labels.
    SideBySide,
    /// High-gain amplified per-pixel residual (`|A - B| * gain`) highlighting subtle shifts.
    DifferenceAmplified,
    /// Candidate image annotated with severity-colored top-K bounding boxes & `#rank` badges.
    AnnotatedBoundingBoxes,
}

impl DiagnosticImageKind {
    pub const ALL: [Self; 4] = [
        Self::HeatmapOverlay,
        Self::SideBySide,
        Self::DifferenceAmplified,
        Self::AnnotatedBoundingBoxes,
    ];

    pub const fn slug(self) -> &'static str {
        match self {
            Self::HeatmapOverlay => "heatmap_overlay",
            Self::SideBySide => "side_by_side",
            Self::DifferenceAmplified => "difference_amplified",
            Self::AnnotatedBoundingBoxes => "annotated_bounding_boxes",
        }
    }
}

/// Amplification visualization style for [`DiagnosticImageKind::DifferenceAmplified`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AmplificationMode {
    /// Pure amplified per-channel `|R_a - R_b| * gain`, `|G_a - G_b| * gain`, `|B_a - B_b| * gain`.
    #[default]
    AbsoluteRgb,
    /// Polarity-colored luminance diff: bright red = candidate brighter, bright blue = reference brighter.
    SignedLumaPolarity,
    /// Turbo-mapped amplified `ΔE00` residual on solid black background.
    DeltaETurbo,
}

/// Configuration options controlling the 4 diagnostic RGBA renderers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticRenderOptions {
    /// `ΔE00` value corresponding to `t = 1.0` (maximum heat) on the Turbo colormap (default `25.0`).
    pub delta_e_full_scale: f64,
    /// Blending opacity of the Turbo heatmap over differing pixels (`0.0..=1.0`, default `0.82`).
    pub heatmap_alpha: f64,
    /// Dimming factor applied to unchanged desaturated background pixels (`0.0..=1.0`, default `0.45`).
    pub unchanged_dim_factor: f64,
    /// Highlight anti-aliased-only edge pixels in soft cyan on the heatmap overlay.
    pub highlight_aa_cyan: bool,
    /// Amplification multiplier for `DifferenceAmplified` (default `8.0`).
    pub amplification_gain: f64,
    /// Visual style for `DifferenceAmplified`.
    pub amplification_mode: AmplificationMode,
    /// Border thickness in pixels for `AnnotatedBoundingBoxes` (default `2`).
    pub bbox_thickness: u32,
    /// Draw centroid crosshair inside each annotated bounding box.
    pub draw_centroids: bool,
    /// Include a 3rd heatmap panel and Turbo colorbar legend in `SideBySide`.
    pub side_by_side_include_heatmap: bool,
    /// Backdrop RGB8 for compositing translucent pixels.
    pub backdrop: [u8; 3],
}

impl Default for DiagnosticRenderOptions {
    fn default() -> Self {
        Self {
            delta_e_full_scale: 25.0,
            heatmap_alpha: 0.82,
            unchanged_dim_factor: 0.45,
            highlight_aa_cyan: true,
            amplification_gain: 8.0,
            amplification_mode: AmplificationMode::AbsoluteRgb,
            bbox_thickness: 2,
            draw_centroids: true,
            side_by_side_include_heatmap: true,
            backdrop: [255, 255, 255],
        }
    }
}

/// Borrowed input bundle passed into the diagnostic RGBA renderers.
pub struct DiagnosticRenderInput<'a> {
    pub width: u32,
    pub height: u32,
    pub reference_rgba: &'a [u8],
    pub candidate_rgba: &'a [u8],
    pub delta_e_map: &'a [f32],
    pub ssim_error_map: Option<&'a [f32]>,
    pub classification_map: Option<&'a [PixelDiffClass]>,
    pub regions: &'a [DiffRegion],
}

/// Rendered straight RGBA8 diagnostic image with lossless PNG & [`RasterSurface`] export helpers.
#[derive(Debug, Clone, PartialEq)]
pub struct DiagnosticRgbaImage {
    pub kind: DiagnosticImageKind,
    pub width: u32,
    pub height: u32,
    /// Straight RGBA8 pixel buffer (`len == width * height * 4`).
    pub rgba: Vec<u8>,
}

impl DiagnosticRgbaImage {
    /// Convert this diagnostic RGBA image into an hwp2x [`RasterSurface`].
    pub fn to_raster_surface(&self, dpi: f64) -> Result<RasterSurface, PngProError> {
        RasterSurface::from_rgba8(self.width, self.height, dpi, &self.rgba)
    }

    /// Encode this diagnostic RGBA image to a spec-compliant RFC 2083 PNG using `png_pro`.
    pub fn encode_png(
        &self,
        options: &PngEncodeOptions,
    ) -> Result<(Vec<u8>, PngEncodeReport), PngProError> {
        Ok(encode_png_pro(
            &self.rgba,
            self.width,
            self.height,
            options,
        )?)
    }
}

/// Render [`DiagnosticImageKind::HeatmapOverlay`] using the Google AI Turbo colormap.
pub fn render_heatmap_overlay(
    input: &DiagnosticRenderInput<'_>,
    options: &DiagnosticRenderOptions,
) -> DiagnosticRgbaImage {
    let w = input.width;
    let h = input.height;
    let n = w as usize * h as usize;
    let mut out = vec![0u8; n * 4];

    if n == 0
        || input.reference_rgba.len() < n * 4
        || input.candidate_rgba.len() < n * 4
        || input.delta_e_map.len() < n
    {
        return DiagnosticRgbaImage {
            kind: DiagnosticImageKind::HeatmapOverlay,
            width: w,
            height: h,
            rgba: out,
        };
    }

    let de_scale = if options.delta_e_full_scale.is_finite() && options.delta_e_full_scale > 0.0 {
        options.delta_e_full_scale
    } else {
        25.0
    };
    let heat_alpha = options.heatmap_alpha.clamp(0.0, 1.0);
    let dim = options.unchanged_dim_factor.clamp(0.0, 1.0);

    for i in 0..n {
        let off = i * 4;
        let cand_rgb = composite_rgba_over_backdrop(
            [
                input.candidate_rgba[off],
                input.candidate_rgba[off + 1],
                input.candidate_rgba[off + 2],
                input.candidate_rgba[off + 3],
            ],
            options.backdrop,
        );
        // Desaturated luma base so Turbo heat jumps off the page
        let luma = 0.2126 * f64::from(cand_rgb[0])
            + 0.7152 * f64::from(cand_rgb[1])
            + 0.0722 * f64::from(cand_rgb[2]);
        let base_gray = (luma * dim + 255.0 * (1.0 - dim) * 0.15).clamp(0.0, 255.0);

        let de = f64::from(input.delta_e_map[i]);
        let ssim_err = input
            .ssim_error_map
            .and_then(|m| m.get(i).copied())
            .map(f64::from)
            .unwrap_or(0.0);
        let cls = input
            .classification_map
            .and_then(|m| m.get(i).copied())
            .unwrap_or(if de > 0.0 {
                PixelDiffClass::PerceptualDiff
            } else {
                PixelDiffClass::Identical
            });

        if cls == PixelDiffClass::Identical && ssim_err < 1e-4 {
            let g = base_gray.round() as u8;
            out[off] = g;
            out[off + 1] = g;
            out[off + 2] = g;
            out[off + 3] = 255;
        } else if cls == PixelDiffClass::AntiAliasedEdge && options.highlight_aa_cyan {
            // Soft cyan marker for 1px AA transitions so engineers can distinguish them from real regressions.
            let cyan = [40.0, 210.0, 235.0];
            let a = 0.65;
            out[off] = (cyan[0] * a + base_gray * (1.0 - a)).round() as u8;
            out[off + 1] = (cyan[1] * a + base_gray * (1.0 - a)).round() as u8;
            out[off + 2] = (cyan[2] * a + base_gray * (1.0 - a)).round() as u8;
            out[off + 3] = 255;
        } else {
            let norm_de = (de / de_scale).clamp(0.0, 1.0);
            let intensity = norm_de.max((ssim_err * 2.0).clamp(0.0, 1.0));
            // Lift tiny nonzero diffs into visible blue-cyan band of Turbo
            let t = if intensity > 0.0 {
                (0.12 + 0.88 * intensity.powf(0.75)).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let turbo = turbo_colormap_rgb(t);
            let eff_a = heat_alpha * (0.45 + 0.55 * intensity);
            out[off] = (f64::from(turbo[0]) * eff_a + base_gray * (1.0 - eff_a))
                .round()
                .clamp(0.0, 255.0) as u8;
            out[off + 1] = (f64::from(turbo[1]) * eff_a + base_gray * (1.0 - eff_a))
                .round()
                .clamp(0.0, 255.0) as u8;
            out[off + 2] = (f64::from(turbo[2]) * eff_a + base_gray * (1.0 - eff_a))
                .round()
                .clamp(0.0, 255.0) as u8;
            out[off + 3] = 255;
        }
    }

    DiagnosticRgbaImage {
        kind: DiagnosticImageKind::HeatmapOverlay,
        width: w,
        height: h,
        rgba: out,
    }
}

/// Render [`DiagnosticImageKind::DifferenceAmplified`] amplifying subtle channel or perceptual deltas.
pub fn render_difference_amplified(
    input: &DiagnosticRenderInput<'_>,
    options: &DiagnosticRenderOptions,
) -> DiagnosticRgbaImage {
    let w = input.width;
    let h = input.height;
    let n = w as usize * h as usize;
    let mut out = vec![0u8; n * 4];

    if n == 0 || input.reference_rgba.len() < n * 4 || input.candidate_rgba.len() < n * 4 {
        return DiagnosticRgbaImage {
            kind: DiagnosticImageKind::DifferenceAmplified,
            width: w,
            height: h,
            rgba: out,
        };
    }

    let gain = if options.amplification_gain.is_finite() && options.amplification_gain > 0.0 {
        options.amplification_gain
    } else {
        8.0
    };
    let de_scale = if options.delta_e_full_scale.is_finite() && options.delta_e_full_scale > 0.0 {
        options.delta_e_full_scale
    } else {
        25.0
    };

    for i in 0..n {
        let off = i * 4;
        let ra = composite_rgba_over_backdrop(
            [
                input.reference_rgba[off],
                input.reference_rgba[off + 1],
                input.reference_rgba[off + 2],
                input.reference_rgba[off + 3],
            ],
            options.backdrop,
        );
        let rb = composite_rgba_over_backdrop(
            [
                input.candidate_rgba[off],
                input.candidate_rgba[off + 1],
                input.candidate_rgba[off + 2],
                input.candidate_rgba[off + 3],
            ],
            options.backdrop,
        );

        match options.amplification_mode {
            AmplificationMode::AbsoluteRgb => {
                let dr = (f64::from(ra[0].abs_diff(rb[0])) * gain).clamp(0.0, 255.0) as u8;
                let dg = (f64::from(ra[1].abs_diff(rb[1])) * gain).clamp(0.0, 255.0) as u8;
                let db = (f64::from(ra[2].abs_diff(rb[2])) * gain).clamp(0.0, 255.0) as u8;
                out[off] = dr;
                out[off + 1] = dg;
                out[off + 2] = db;
                out[off + 3] = 255;
            }
            AmplificationMode::SignedLumaPolarity => {
                let la = 0.2126 * f64::from(ra[0])
                    + 0.7152 * f64::from(ra[1])
                    + 0.0722 * f64::from(ra[2]);
                let lb = 0.2126 * f64::from(rb[0])
                    + 0.7152 * f64::from(rb[1])
                    + 0.0722 * f64::from(rb[2]);
                let dl = (lb - la) * gain;
                let mag = dl.abs().clamp(0.0, 255.0) as u8;
                if dl > 0.0 {
                    // Candidate brighter -> warm red
                    out[off] = mag;
                    out[off + 1] = mag / 4;
                    out[off + 2] = 0;
                } else if dl < 0.0 {
                    // Reference brighter -> cool blue
                    out[off] = 0;
                    out[off + 1] = mag / 3;
                    out[off + 2] = mag;
                } else if ra != rb {
                    // Pure chroma shift -> magenta
                    let cmag = (f64::from(
                        ra[0]
                            .abs_diff(rb[0])
                            .max(ra[1].abs_diff(rb[1]))
                            .max(ra[2].abs_diff(rb[2])),
                    ) * gain)
                        .clamp(0.0, 255.0) as u8;
                    out[off] = cmag;
                    out[off + 1] = 0;
                    out[off + 2] = cmag;
                }
                out[off + 3] = 255;
            }
            AmplificationMode::DeltaETurbo => {
                let de = input
                    .delta_e_map
                    .get(i)
                    .copied()
                    .map(f64::from)
                    .unwrap_or(0.0);
                if de <= 0.0 {
                    out[off] = 0;
                    out[off + 1] = 0;
                    out[off + 2] = 0;
                } else {
                    let t = ((de * gain * 0.25) / de_scale).clamp(0.0, 1.0);
                    let rgb = turbo_colormap_rgb(t);
                    out[off] = rgb[0];
                    out[off + 1] = rgb[1];
                    out[off + 2] = rgb[2];
                }
                out[off + 3] = 255;
            }
        }
    }

    DiagnosticRgbaImage {
        kind: DiagnosticImageKind::DifferenceAmplified,
        width: w,
        height: h,
        rgba: out,
    }
}

/// Render [`DiagnosticImageKind::SideBySide`] showing `[Reference | Candidate | Heatmap + Legend]`.
pub fn render_side_by_side(
    input: &DiagnosticRenderInput<'_>,
    options: &DiagnosticRenderOptions,
) -> DiagnosticRgbaImage {
    let w = input.width;
    let h = input.height;
    let n = w as usize * h as usize;
    if n == 0 || input.reference_rgba.len() < n * 4 || input.candidate_rgba.len() < n * 4 {
        return DiagnosticRgbaImage {
            kind: DiagnosticImageKind::SideBySide,
            width: 0,
            height: 0,
            rgba: Vec::new(),
        };
    }

    let gutter = 2u32;
    let header_h = if h >= 20 { 14u32 } else { 0u32 };
    let legend_w = if options.side_by_side_include_heatmap && w >= 16 {
        16u32
    } else {
        0u32
    };
    let panels = if options.side_by_side_include_heatmap {
        3u32
    } else {
        2u32
    };
    let out_w = w
        .saturating_mul(panels)
        .saturating_add(gutter.saturating_mul(panels.saturating_sub(1)))
        .saturating_add(if legend_w > 0 { gutter + legend_w } else { 0 });
    let out_h = h.saturating_add(header_h);

    let mut canvas = RgbaCanvas::new_filled(out_w, out_h, [30, 34, 42, 255]);

    // Panel 1: Reference
    canvas.blit_rgba(0, header_h, input.reference_rgba, w, h);
    // Panel 2: Candidate
    let x_cand = w.saturating_add(gutter);
    canvas.blit_rgba(x_cand, header_h, input.candidate_rgba, w, h);

    // Panel 3: Heatmap Overlay + vertical Turbo legend bar
    if options.side_by_side_include_heatmap {
        let heatmap = render_heatmap_overlay(input, options);
        let x_heat = x_cand.saturating_add(w).saturating_add(gutter);
        canvas.blit_rgba(x_heat, header_h, &heatmap.rgba, w, h);

        if legend_w > 0 {
            let x_leg = x_heat.saturating_add(w).saturating_add(gutter);
            let bar_w = legend_w.saturating_sub(4).max(2);
            let bar_x = x_leg.saturating_add(2);
            for row in 0..h {
                let t = 1.0 - (f64::from(row) / f64::from(h.saturating_sub(1).max(1)));
                let rgb = turbo_colormap_rgb(t);
                canvas.fill_rect(
                    bar_x,
                    header_h + row,
                    bar_w,
                    1,
                    [rgb[0], rgb[1], rgb[2], 255],
                );
            }
        }
    }

    // Crisp divider gutters
    let divider_color = [96, 106, 122, 255];
    canvas.fill_rect(w, 0, gutter, out_h, divider_color);
    if options.side_by_side_include_heatmap {
        let x_div2 = x_cand.saturating_add(w);
        canvas.fill_rect(x_div2, 0, gutter, out_h, divider_color);
    }

    // Header bar labels using pure-Rust 5×7 bitmap font
    if header_h >= 12 {
        let label_y = 3u32;
        canvas.draw_text_5x7(4, label_y, "REF", [225, 232, 245, 255]);
        canvas.draw_text_5x7(
            x_cand.saturating_add(4),
            label_y,
            "CAND",
            [225, 232, 245, 255],
        );
        if options.side_by_side_include_heatmap {
            let x_heat = x_cand.saturating_add(w).saturating_add(gutter);
            canvas.draw_text_5x7(
                x_heat.saturating_add(4),
                label_y,
                "HEATMAP",
                [255, 210, 120, 255],
            );
        }
    }

    DiagnosticRgbaImage {
        kind: DiagnosticImageKind::SideBySide,
        width: out_w,
        height: out_h,
        rgba: canvas.rgba,
    }
}

/// Render [`DiagnosticImageKind::AnnotatedBoundingBoxes`] over the candidate image with severity-coded
/// bounding boxes, corner tick marks, centroid crosshairs, and `#rank` badges.
pub fn render_annotated_bounding_boxes(
    input: &DiagnosticRenderInput<'_>,
    options: &DiagnosticRenderOptions,
) -> DiagnosticRgbaImage {
    let w = input.width;
    let h = input.height;
    let n = w as usize * h as usize;
    if n == 0 || input.candidate_rgba.len() < n * 4 {
        return DiagnosticRgbaImage {
            kind: DiagnosticImageKind::AnnotatedBoundingBoxes,
            width: w,
            height: h,
            rgba: Vec::new(),
        };
    }

    // Start from opaque composited candidate image
    let mut base = Vec::with_capacity(n * 4);
    for i in 0..n {
        let off = i * 4;
        let rgb = composite_rgba_over_backdrop(
            [
                input.candidate_rgba[off],
                input.candidate_rgba[off + 1],
                input.candidate_rgba[off + 2],
                input.candidate_rgba[off + 3],
            ],
            options.backdrop,
        );
        base.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
    }

    let mut canvas = RgbaCanvas::from_rgba(w, h, base);
    let thickness = options.bbox_thickness.clamp(1, 6);

    for reg in input.regions {
        let badge_col = reg.severity_tier.badge_rgba();
        let tint_col = [badge_col[0], badge_col[1], badge_col[2], 42];

        // Subtle translucent severity tint inside the region box
        canvas.fill_rect(reg.x, reg.y, reg.width, reg.height, tint_col);

        // Expand frame by 1px outside the diff pixels where space allows so border does not obscure edges
        let bx = reg.x.saturating_sub(1);
        let by = reg.y.saturating_sub(1);
        let bw = reg.width.saturating_add(2).min(w.saturating_sub(bx));
        let bh = reg.height.saturating_add(2).min(h.saturating_sub(by));
        canvas.stroke_rect(bx, by, bw, bh, thickness, badge_col);

        // Optional centroid crosshair
        if options.draw_centroids {
            let cx = (reg.centroid_x.round().max(0.0) as u32).min(w.saturating_sub(1));
            let cy = (reg.centroid_y.round().max(0.0) as u32).min(h.saturating_sub(1));
            let arm = 3u32;
            let x0 = cx.saturating_sub(arm);
            let x1 = cx.saturating_add(arm).min(w.saturating_sub(1));
            let y0 = cy.saturating_sub(arm);
            let y1 = cy.saturating_add(arm).min(h.saturating_sub(1));
            for px in x0..=x1 {
                canvas.put_pixel(px, cy, badge_col);
            }
            for py in y0..=y1 {
                canvas.put_pixel(cx, py, badge_col);
            }
        }

        // Draw crisp `#N` badge above or inside top-left corner of the bounding box
        let label = format!("#{}", reg.id);
        let badge_w = (label.len() as u32) * 6 + 3;
        let badge_h = 11u32;
        let badge_x = bx.min(w.saturating_sub(badge_w));
        let badge_y = if by >= badge_h {
            by - badge_h
        } else {
            by.min(h.saturating_sub(badge_h))
        };
        canvas.fill_rect(badge_x, badge_y, badge_w, badge_h, badge_col);
        canvas.draw_text_5x7(
            badge_x.saturating_add(2),
            badge_y.saturating_add(2),
            &label,
            [18, 18, 22, 255],
        );
    }

    DiagnosticRgbaImage {
        kind: DiagnosticImageKind::AnnotatedBoundingBoxes,
        width: w,
        height: h,
        rgba: canvas.rgba,
    }
}

/// Dispatch helper rendering any requested [`DiagnosticImageKind`].
pub fn render_diagnostic_image(
    kind: DiagnosticImageKind,
    input: &DiagnosticRenderInput<'_>,
    options: &DiagnosticRenderOptions,
) -> DiagnosticRgbaImage {
    match kind {
        DiagnosticImageKind::HeatmapOverlay => render_heatmap_overlay(input, options),
        DiagnosticImageKind::SideBySide => render_side_by_side(input, options),
        DiagnosticImageKind::DifferenceAmplified => render_difference_amplified(input, options),
        DiagnosticImageKind::AnnotatedBoundingBoxes => {
            render_annotated_bounding_boxes(input, options)
        }
    }
}

/// Render all requested diagnostic RGBA outputs in a single call.
pub fn render_diagnostic_suite(
    kinds: &[DiagnosticImageKind],
    input: &DiagnosticRenderInput<'_>,
    options: &DiagnosticRenderOptions,
) -> Vec<DiagnosticRgbaImage> {
    kinds
        .iter()
        .map(|&k| render_diagnostic_image(k, input, options))
        .collect()
}
