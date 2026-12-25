//! N-Up & Saddle-Stitch Booklet Imposition + Prepress Print Marks (Bleed/Trim/Crop/Registration/Color Bars).
//!
//! Pure-Rust, deterministic, WASM-safe prepress imposition engine supporting:
//! - N-Up grids (`2-up`, `4-up`, `6-up`, `9-up`, and custom `cols × rows`) with configurable reading order
//! - Saddle-stitch **Booklet Imposition** computing exact front/back signature sheet page ordering
//!   (`[N, 1]`, `[2, N-1]`, `[N-2, 3]`, `[4, N-3]`, ...) with automatic blank padding to a multiple of 4
//!   and optional RTL binding order
//! - PDF `/MediaBox`, `/BleedBox`, `/TrimBox`, `/CropBox` geometry calculation
//! - Vector prepress marks: corner crop marks, bleed ticks, 4-edge registration crosshairs in
//!   Registration CMYK (`1 1 1 1 K`), CMYK + grayscale calibration color bars, and sheet slug labels
//! - Full PDF-to-Imposed-PDF pipeline ([`impose_pdf_bytes`]) preserving source pages as lossless
//!   PDF Form XObjects with optional DeviceCMYK conversion

use crate::error::{Hwp2xError, Result};
use crate::paint::PaintDocument;
use crate::pdf_import::PdfResourceProfile;
use crate::pdf_import::parser::{PdfDocument, PdfObj};
use crate::renderer::fast_fmt::{write_f2, write_f3};
use crate::renderer::pdf::{PdfRenderOptions, render_paint_document_to_pdf};
use crate::renderer::pdf_pro::cmyk::{
    CmykColor, CmykProfile, convert_rgb_content_stream_to_cmyk, write_pdf_cmyk_fill,
    write_pdf_cmyk_stroke,
};
use crate::renderer::pdf_pro::{
    PdfObjectWriter, build_stream_object, pdf_escape_literal, serialize_pdf_obj, zlib_compress,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt::Write as _;

/// Standard N-Up imposition grid layouts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum NUpLayout {
    /// 2 pages per sheet (2 columns × 1 row).
    #[default]
    TwoUp,
    /// 4 pages per sheet (2 columns × 2 rows).
    FourUp,
    /// 6 pages per sheet (3 columns × 2 rows).
    SixUp,
    /// 9 pages per sheet (3 columns × 3 rows).
    NineUp,
    /// Arbitrary grid (`cols >= 1`, `rows >= 1`).
    Custom { cols: usize, rows: usize },
}

impl NUpLayout {
    /// Return `(cols, rows)` clamped to at least `(1, 1)`.
    pub const fn grid_dims(self) -> (usize, usize) {
        match self {
            Self::TwoUp => (2, 1),
            Self::FourUp => (2, 2),
            Self::SixUp => (3, 2),
            Self::NineUp => (3, 3),
            Self::Custom { cols, rows } => (
                if cols == 0 { 1 } else { cols },
                if rows == 0 { 1 } else { rows },
            ),
        }
    }

    /// Total logical source pages placed onto one physical output sheet.
    pub const fn cells_per_sheet(self) -> usize {
        let (c, r) = self.grid_dims();
        c * r
    }
}

/// Cell ordering within an N-Up output sheet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ReadingOrder {
    #[default]
    LeftToRightTopToBottom,
    RightToLeftTopToBottom,
    TopToBottomLeftToRight,
}

/// Imposition layout mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ImpositionMode {
    NUp(NUpLayout),
    /// Saddle-stitch folded booklet (automatically pads page count to a multiple of 4).
    SaddleStitchBooklet {
        rtl_binding: bool,
    },
}

impl Default for ImpositionMode {
    fn default() -> Self {
        Self::NUp(NUpLayout::TwoUp)
    }
}

/// One physical duplex press sheet of a saddle-stitch booklet (front side + back side).
///
/// Logical page numbers are 1-based (`Some(1)..=Some(page_count)`), with `None` denoting blank
/// trailing padding pages inserted to reach a multiple of 4.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BookletSheet {
    /// 1-based sheet index (`1` = outermost cover sheet, increasing inward toward centerfold).
    pub sheet_number: usize,
    /// Front side `[left_page, right_page]`.
    pub front: [Option<usize>; 2],
    /// Back side `[left_page, right_page]`.
    pub back: [Option<usize>; 2],
}

/// Compute exact saddle-stitch booklet signature sheet ordering for `page_count` logical pages.
///
/// Pads `page_count` up to the next multiple of 4 (`padded = ceil(page_count / 4) * 4`).
/// For standard left-to-right binding (`rtl_binding = false`):
/// - Sheet `s` (`0..padded/4`) Front: `[padded - 2*s, 1 + 2*s]`
/// - Sheet `s` Back:  `[2 + 2*s, padded - 1 - 2*s]`
///
/// Examples:
/// - 4 pages:  Sheet 1 Front `[4, 1]`, Back `[2, 3]`
/// - 8 pages:  Sheet 1 Front `[8, 1]`, Back `[2, 7]`; Sheet 2 Front `[6, 3]`, Back `[4, 5]`
/// - 12 pages: Sheet 1 `[12,1]/[2,11]`, Sheet 2 `[10,3]/[4,9]`, Sheet 3 `[8,5]/[6,7]`
pub fn compute_booklet_sheets(page_count: usize, rtl_binding: bool) -> Vec<BookletSheet> {
    let effective = page_count.max(1);
    let padded = effective.div_ceil(4) * 4;
    let sheet_count = padded / 4;

    let opt_page = |p: usize| -> Option<usize> { (p <= page_count).then_some(p) };

    let mut sheets = Vec::with_capacity(sheet_count);
    for s in 0..sheet_count {
        let p_outer_back = padded - 2 * s;
        let p_outer_front = 1 + 2 * s;
        let p_inner_left = 2 + 2 * s;
        let p_inner_right = padded - 1 - 2 * s;

        let (front, back) = if rtl_binding {
            (
                [opt_page(p_outer_front), opt_page(p_outer_back)],
                [opt_page(p_inner_right), opt_page(p_inner_left)],
            )
        } else {
            (
                [opt_page(p_outer_back), opt_page(p_outer_front)],
                [opt_page(p_inner_left), opt_page(p_inner_right)],
            )
        };

        sheets.push(BookletSheet {
            sheet_number: s + 1,
            front,
            back,
        });
    }
    sheets
}

/// Compute 1-based source page assignments per output sheet for an N-Up grid.
pub fn compute_nup_sheets(page_count: usize, layout: NUpLayout) -> Vec<Vec<Option<usize>>> {
    let per_sheet = layout.cells_per_sheet();
    let total_sheets = page_count.max(1).div_ceil(per_sheet);
    let mut out = Vec::with_capacity(total_sheets);
    for s in 0..total_sheets {
        let mut cells = Vec::with_capacity(per_sheet);
        for c in 0..per_sheet {
            let p = s * per_sheet + c + 1;
            cells.push((p <= page_count).then_some(p));
        }
        out.push(cells);
    }
    out
}

/// Prepress PDF Page Boxes (`/MediaBox`, `/BleedBox`, `/TrimBox`, `/CropBox`) in points.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PageBoxes {
    pub media_box: [f64; 4],
    pub bleed_box: [f64; 4],
    pub trim_box: [f64; 4],
    pub crop_box: [f64; 4],
}

impl PageBoxes {
    /// Compute PDF page boxes from finished trim dimensions `(trim_w, trim_h)` and optional prepress marks.
    pub fn from_trim(trim_w: f64, trim_h: f64, marks: Option<&PrintMarksOptions>) -> Self {
        let Some(m) = marks else {
            let b = [0.0, 0.0, trim_w, trim_h];
            return Self {
                media_box: b,
                bleed_box: b,
                trim_box: b,
                crop_box: b,
            };
        };
        let bleed = m.bleed_pt.max(0.0);
        let slug = m.slug_margin_pt.max(0.0);
        let pad = bleed + slug;
        let media_w = trim_w + 2.0 * pad;
        let media_h = trim_h + 2.0 * pad;
        Self {
            media_box: [0.0, 0.0, media_w, media_h],
            bleed_box: [slug, slug, media_w - slug, media_h - slug],
            trim_box: [pad, pad, pad + trim_w, pad + trim_h],
            crop_box: [0.0, 0.0, media_w, media_h],
        }
    }
}

/// Prepress print marks configuration (bleed, crop/trim marks, registration targets, CMYK color bars).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PrintMarksOptions {
    /// Bleed allowance outside the trim box in points (default `8.504` pt = 3 mm).
    pub bleed_pt: f64,
    /// Outer slug margin beyond the bleed box for marks & color bars (default `24.0` pt).
    pub slug_margin_pt: f64,
    /// Length of each crop/bleed tick line in points (default `14.0` pt).
    pub mark_length_pt: f64,
    /// Offset gap between trim corner and crop mark start in points (default `4.0` pt).
    pub mark_offset_pt: f64,
    /// Stroke width of hairline press marks in points (default `0.25` pt).
    pub mark_line_width_pt: f64,
    pub crop_marks: bool,
    pub bleed_marks: bool,
    pub registration_marks: bool,
    pub color_bars: bool,
    pub page_info_slug: bool,
}

impl Default for PrintMarksOptions {
    fn default() -> Self {
        Self {
            bleed_pt: 8.504, // 3 mm ISO prepress bleed
            slug_margin_pt: 24.0,
            mark_length_pt: 14.0,
            mark_offset_pt: 4.0,
            mark_line_width_pt: 0.25,
            crop_marks: true,
            bleed_marks: true,
            registration_marks: true,
            color_bars: true,
            page_info_slug: true,
        }
    }
}

/// Emit deterministic PDF vector operators for prepress crop marks, bleed ticks, 4-edge
/// Registration CMYK (`1 1 1 1 K`) bullseye targets, CMYK + grayscale calibration color bars,
/// and sheet slug label.
pub fn emit_print_marks_stream(
    boxes: &PageBoxes,
    opts: &PrintMarksOptions,
    slug_label: &str,
) -> String {
    let [tx1, ty1, tx2, ty2] = boxes.trim_box;
    let [bx1, by1, bx2, by2] = boxes.bleed_box;
    let [mx1, my1, mx2, my2] = boxes.media_box;
    let len = opts.mark_length_pt.max(4.0);
    let off = opts.mark_offset_pt.max(1.0);
    let lw = opts.mark_line_width_pt.clamp(0.1, 2.0);

    let mut s = String::with_capacity(2048);
    s.push_str("q\n");
    write_f3(&mut s, lw);
    s.push_str(" w\n");
    // Prepress Registration color: 100% C + 100% M + 100% Y + 100% K on all four plates
    write_pdf_cmyk_stroke(&mut s, CmykColor::REGISTRATION);

    // 1. Corner Trim / Crop Marks (8 hairlines)
    if opts.crop_marks {
        let corners = [
            (tx1, ty1, -1.0, -1.0),
            (tx2, ty1, 1.0, -1.0),
            (tx1, ty2, -1.0, 1.0),
            (tx2, ty2, 1.0, 1.0),
        ];
        for (cx, cy, dx, dy) in corners {
            // Horizontal tick
            emit_line(&mut s, cx + dx * off, cy, cx + dx * (off + len), cy);
            // Vertical tick
            emit_line(&mut s, cx, cy + dy * off, cx, cy + dy * (off + len));
        }
    }

    // 2. Bleed Marks (outer bleed corners, slightly offset so distinct from trim marks)
    if opts.bleed_marks && opts.bleed_pt > 0.5 {
        let bleed_len = (len * 0.65).max(4.0);
        let b_corners = [
            (bx1, by1, -1.0, -1.0),
            (bx2, by1, 1.0, -1.0),
            (bx1, by2, -1.0, 1.0),
            (bx2, by2, 1.0, 1.0),
        ];
        for (cx, cy, dx, dy) in b_corners {
            emit_line(&mut s, cx + dx * 2.0, cy, cx + dx * (2.0 + bleed_len), cy);
            emit_line(&mut s, cx, cy + dy * 2.0, cx, cy + dy * (2.0 + bleed_len));
        }
    }

    // 3. Registration Bullseye Targets at the midpoint of all 4 edges
    if opts.registration_marks {
        let mid_x = (tx1 + tx2) * 0.5;
        let mid_y = (ty1 + ty2) * 0.5;
        let r = 4.5f64;
        let edge_pad = ((bx1 - mx1) * 0.5).max(8.0);
        let targets = [
            (mid_x, my2 - edge_pad), // Top center
            (mid_x, my1 + edge_pad), // Bottom center
            (mx1 + edge_pad, mid_y), // Left center
            (mx2 - edge_pad, mid_y), // Right center
        ];
        for (cx, cy) in targets {
            emit_registration_target(&mut s, cx, cy, r);
        }
    }

    // 4. CMYK & Grayscale Calibration Color Bar along top slug margin
    if opts.color_bars {
        let swatches: [CmykColor; 10] = [
            CmykColor::CYAN,
            CmykColor::MAGENTA,
            CmykColor::YELLOW,
            CmykColor::BLACK,
            CmykColor::new(0.0, 0.0, 0.0, 0.75),
            CmykColor::new(0.0, 0.0, 0.0, 0.50),
            CmykColor::new(0.0, 0.0, 0.0, 0.25),
            CmykColor::new(1.0, 1.0, 0.0, 0.0), // Blue overprint (C+M)
            CmykColor::new(0.0, 1.0, 1.0, 0.0), // Red overprint (M+Y)
            CmykColor::new(1.0, 0.0, 1.0, 0.0), // Green overprint (C+Y)
        ];
        let swatch_w = 12.0f64;
        let swatch_h = 8.0f64;
        let bar_x = tx1 + 12.0;
        let bar_y = (my2 - swatch_h - 4.0).max(by2 + 2.0);
        write_pdf_cmyk_stroke(&mut s, CmykColor::BLACK);
        for (i, swatch) in swatches.iter().enumerate() {
            let x = bar_x + (i as f64) * swatch_w;
            write_pdf_cmyk_fill(&mut s, *swatch);
            write_f2(&mut s, x);
            s.push(' ');
            write_f2(&mut s, bar_y);
            s.push(' ');
            write_f2(&mut s, swatch_w);
            s.push(' ');
            write_f2(&mut s, swatch_h);
            s.push_str(" re B\n");
        }
    }

    // 5. Sheet Slug Info Line (bottom-left slug margin)
    if opts.page_info_slug && !slug_label.is_empty() {
        write_pdf_cmyk_fill(&mut s, CmykColor::BLACK);
        let safe: String = slug_label
            .chars()
            .map(|c| {
                if (0x20..=0x7E).contains(&(c as u32)) {
                    c
                } else {
                    '?'
                }
            })
            .collect();
        s.push_str("BT /Helv 6.5 Tf ");
        write_f2(&mut s, tx1 + 8.0);
        s.push(' ');
        write_f2(&mut s, (my1 + 6.0).min(by1 - 7.0).max(3.0));
        s.push_str(" Td ");
        s.push_str(&pdf_escape_literal(&safe));
        s.push_str(" Tj ET\n");
    }

    s.push_str("Q\n");
    s
}

fn emit_line(out: &mut String, x1: f64, y1: f64, x2: f64, y2: f64) {
    write_f2(out, x1);
    out.push(' ');
    write_f2(out, y1);
    out.push_str(" m ");
    write_f2(out, x2);
    out.push(' ');
    write_f2(out, y2);
    out.push_str(" l S\n");
}

fn emit_registration_target(out: &mut String, cx: f64, cy: f64, r: f64) {
    const KAPPA: f64 = 0.552_284_75;
    let k = r * KAPPA;
    let arm = r * 1.65;
    // Outer circle
    write_f2(out, cx + r);
    out.push(' ');
    write_f2(out, cy);
    out.push_str(" m\n");
    emit_cubic(out, cx + r, cy + k, cx + k, cy + r, cx, cy + r);
    emit_cubic(out, cx - k, cy + r, cx - r, cy + k, cx - r, cy);
    emit_cubic(out, cx - r, cy - k, cx - k, cy - r, cx, cy - r);
    emit_cubic(out, cx + k, cy - r, cx + r, cy - k, cx + r, cy);
    out.push_str("S\n");
    // Crosshairs
    emit_line(out, cx - arm, cy, cx + arm, cy);
    emit_line(out, cx, cy - arm, cx, cy + arm);
}

fn emit_cubic(out: &mut String, x1: f64, y1: f64, x2: f64, y2: f64, x3: f64, y3: f64) {
    write_f2(out, x1);
    out.push(' ');
    write_f2(out, y1);
    out.push(' ');
    write_f2(out, x2);
    out.push(' ');
    write_f2(out, y2);
    out.push(' ');
    write_f2(out, x3);
    out.push(' ');
    write_f2(out, y3);
    out.push_str(" c\n");
}

/// Configuration options for [`impose_pdf_bytes`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImpositionOptions {
    pub mode: ImpositionMode,
    /// Finished trim sheet width in points (default A4 landscape `841.89` pt).
    pub sheet_width_pt: f64,
    /// Finished trim sheet height in points (default A4 landscape `595.28` pt).
    pub sheet_height_pt: f64,
    /// Inner gutter spacing between adjacent imposed cells in points (default `0.0` for booklets, configurable).
    pub gutter_pt: f64,
    /// Outer sheet margin inside trim box in points (default `0.0`).
    pub outer_margin_pt: f64,
    pub reading_order: ReadingOrder,
    /// Draw thin hairline outlines around each placed source cell.
    pub draw_cell_borders: bool,
    /// Optional prepress bleed, crop/trim marks, registration targets, and CMYK color bars.
    pub print_marks: Option<PrintMarksOptions>,
    /// Optional automatic RGB → DeviceCMYK conversion of source page content streams.
    pub cmyk_profile: Option<CmykProfile>,
    /// Compress imposed page & Form XObject streams with FlateDecode (default `false`).
    pub compress_streams: bool,
}

impl Default for ImpositionOptions {
    fn default() -> Self {
        Self {
            mode: ImpositionMode::NUp(NUpLayout::TwoUp),
            sheet_width_pt: 841.89,
            sheet_height_pt: 595.28,
            gutter_pt: 0.0,
            outer_margin_pt: 0.0,
            reading_order: ReadingOrder::LeftToRightTopToBottom,
            draw_cell_borders: false,
            print_marks: None,
            cmyk_profile: None,
            compress_streams: false,
        }
    }
}

/// Output of PDF imposition containing the imposed PDF bytes and signature/sheet metadata.
#[derive(Debug, Clone)]
pub struct ImpositionResult {
    pub pdf_bytes: Vec<u8>,
    pub source_page_count: usize,
    pub output_sheet_count: usize,
    pub padded_page_count: usize,
    /// Per output PDF page, the ordered 1-based source pages placed on that side (`None` = blank).
    pub sheet_page_assignments: Vec<Vec<Option<usize>>>,
    pub page_boxes: PageBoxes,
}

/// Impose an existing PDF into N-Up sheets or a Saddle-Stitch Booklet with optional prepress
/// bleed/trim/crop/registration marks, CMYK color bars, and DeviceCMYK conversion.
pub fn impose_pdf_bytes(
    source_pdf: &[u8],
    options: &ImpositionOptions,
) -> Result<ImpositionResult> {
    let src_doc = PdfDocument::parse(source_pdf, &PdfResourceProfile::standard())?;
    let src_pages = src_doc.pages_in_range(10_000, None)?;
    if src_pages.is_empty() {
        return Err(Hwp2xError::InvalidFormat(
            "Source PDF contains zero pages to impose".to_string(),
        ));
    }
    let source_page_count = src_pages.len();

    let (cols, rows, sheet_assignments, sheet_labels, padded_page_count) = match options.mode {
        ImpositionMode::NUp(layout) => {
            let (c, r) = layout.grid_dims();
            let sheets = compute_nup_sheets(source_page_count, layout);
            let labels: Vec<String> = sheets
                .iter()
                .enumerate()
                .map(|(idx, cells)| {
                    let list: Vec<String> = cells
                        .iter()
                        .map(|p| p.map_or_else(|| "-".to_string(), |n| n.to_string()))
                        .collect();
                    format!("N-Up ({c}x{r}) Sheet {} [{}]", idx + 1, list.join(", "))
                })
                .collect();
            let padded = sheets.len() * c * r;
            (c, r, sheets, labels, padded)
        }
        ImpositionMode::SaddleStitchBooklet { rtl_binding } => {
            let booklet = compute_booklet_sheets(source_page_count, rtl_binding);
            let padded = booklet.len() * 4;
            let mut assignments = Vec::with_capacity(booklet.len() * 2);
            let mut labels = Vec::with_capacity(booklet.len() * 2);
            for sh in &booklet {
                let fmt_opt =
                    |o: Option<usize>| o.map_or_else(|| "Blank".to_string(), |n| n.to_string());
                assignments.push(vec![sh.front[0], sh.front[1]]);
                labels.push(format!(
                    "Booklet Sheet {} Front [{} | {}]",
                    sh.sheet_number,
                    fmt_opt(sh.front[0]),
                    fmt_opt(sh.front[1])
                ));
                assignments.push(vec![sh.back[0], sh.back[1]]);
                labels.push(format!(
                    "Booklet Sheet {} Back [{} | {}]",
                    sh.sheet_number,
                    fmt_opt(sh.back[0]),
                    fmt_opt(sh.back[1])
                ));
            }
            (2, 1, assignments, labels, padded)
        }
    };

    let boxes = PageBoxes::from_trim(
        options.sheet_width_pt.max(72.0),
        options.sheet_height_pt.max(72.0),
        options.print_marks.as_ref(),
    );

    let mut writer =
        PdfObjectWriter::with_capacity(32 + source_page_count * 2 + sheet_assignments.len() * 3);
    let catalog_id = writer.reserve(); // 1
    let pages_id = writer.reserve(); // 2
    let helv_id = writer.alloc(
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Name /Helv /Encoding /WinAnsiEncoding >>"
            .to_vec(),
    );

    // Import each source page as a reusable PDF Form XObject (/Type /XObject /Subtype /Form)
    let mut obj_remap: BTreeMap<u32, u32> = BTreeMap::new();
    let mut form_xobj_ids: Vec<(u32, [f64; 4])> = Vec::with_capacity(source_page_count);

    for page_spec in &src_pages {
        let mut combined_stream = Vec::new();
        for (i, chunk) in page_spec.content_streams.iter().enumerate() {
            if i > 0 {
                combined_stream.push(b'\n');
            }
            combined_stream.extend_from_slice(chunk);
        }
        let final_stream = if let Some(ref profile) = options.cmyk_profile {
            let text = String::from_utf8_lossy(&combined_stream);
            convert_rgb_content_stream_to_cmyk(&text, profile).into_bytes()
        } else {
            combined_stream
        };

        // Deep-copy all referenced resources from src_doc into writer with deterministic ID remapping.
        let remapped_res = remap_pdf_obj(
            &PdfObj::Dict(page_spec.resources.clone()),
            &src_doc,
            &mut writer,
            &mut obj_remap,
        );
        let res_bytes = serialize_pdf_obj(&remapped_res);
        let res_str = String::from_utf8_lossy(&res_bytes);

        let [x1, y1, x2, y2] = page_spec.media_box;
        let mut hdr = String::with_capacity(256);
        hdr.push_str("<< /Type /XObject /Subtype /Form /FormType 1 /BBox [");
        write_f2(&mut hdr, x1);
        hdr.push(' ');
        write_f2(&mut hdr, y1);
        hdr.push(' ');
        write_f2(&mut hdr, x2);
        hdr.push(' ');
        write_f2(&mut hdr, y2);
        let _ = write!(hdr, "] /Resources {res_str}");

        let xobj_id = if options.compress_streams {
            let comp = zlib_compress(&final_stream);
            let _ = write!(hdr, " /Filter /FlateDecode /Length {} >>", comp.len());
            writer.alloc(build_stream_object(&hdr, &comp))
        } else {
            let _ = write!(hdr, " /Length {} >>", final_stream.len());
            writer.alloc(build_stream_object(&hdr, &final_stream))
        };
        form_xobj_ids.push((xobj_id, page_spec.media_box));
    }

    // Build imposed output pages
    let trim_x0 = boxes.trim_box[0];
    let trim_y0 = boxes.trim_box[1];
    let trim_w = boxes.trim_box[2] - boxes.trim_box[0];
    let trim_h = boxes.trim_box[3] - boxes.trim_box[1];

    let outer = options.outer_margin_pt.max(0.0);
    let gutter = options.gutter_pt.max(0.0);
    let avail_w = (trim_w - 2.0 * outer - gutter * (cols.saturating_sub(1) as f64)).max(12.0);
    let avail_h = (trim_h - 2.0 * outer - gutter * (rows.saturating_sub(1) as f64)).max(12.0);
    let cell_w = avail_w / (cols as f64);
    let cell_h = avail_h / (rows as f64);

    let mut out_page_ids = Vec::with_capacity(sheet_assignments.len());

    for (sheet_idx, cells) in sheet_assignments.iter().enumerate() {
        let mut stream = String::with_capacity(1024);
        let mut page_xobjs: BTreeMap<String, u32> = BTreeMap::new();

        for (slot_idx, maybe_page_1based) in cells.iter().enumerate() {
            let (col, row_from_top) = slot_to_grid_pos(slot_idx, cols, rows, options.reading_order);
            let cell_x = trim_x0 + outer + (col as f64) * (cell_w + gutter);
            let cell_y = trim_y0 + outer + ((rows - 1 - row_from_top) as f64) * (cell_h + gutter);

            if let Some(p_num) = *maybe_page_1based
                && let Some(&(xobj_id, mb)) = form_xobj_ids.get(p_num - 1)
            {
                let src_w = (mb[2] - mb[0]).abs().max(1.0);
                let src_h = (mb[3] - mb[1]).abs().max(1.0);
                let scale = (cell_w / src_w).min(cell_h / src_h);
                let placed_w = src_w * scale;
                let placed_h = src_h * scale;
                let tx = cell_x + (cell_w - placed_w) * 0.5 - mb[0] * scale;
                let ty = cell_y + (cell_h - placed_h) * 0.5 - mb[1] * scale;

                let xname = format!("SrcP{p_num}");
                page_xobjs.insert(xname.clone(), xobj_id);

                stream.push_str("q ");
                write_f3(&mut stream, scale);
                stream.push_str(" 0 0 ");
                write_f3(&mut stream, scale);
                stream.push(' ');
                write_f2(&mut stream, tx);
                stream.push(' ');
                write_f2(&mut stream, ty);
                let _ = writeln!(stream, " cm /{xname} Do Q");
            }

            if options.draw_cell_borders {
                stream.push_str("q 0.000 0.000 0.000 0.400 K 0.35 w ");
                write_f2(&mut stream, cell_x);
                stream.push(' ');
                write_f2(&mut stream, cell_y);
                stream.push(' ');
                write_f2(&mut stream, cell_w);
                stream.push(' ');
                write_f2(&mut stream, cell_h);
                stream.push_str(" re S Q\n");
            }
        }

        if let Some(ref marks) = options.print_marks {
            let label = sheet_labels
                .get(sheet_idx)
                .map(String::as_str)
                .unwrap_or("");
            stream.push_str(&emit_print_marks_stream(&boxes, marks, label));
        }

        let content_id = if options.compress_streams {
            let comp = zlib_compress(stream.as_bytes());
            let dict = format!("<< /Filter /FlateDecode /Length {} >>", comp.len());
            writer.alloc(build_stream_object(&dict, &comp))
        } else {
            let dict = format!("<< /Length {} >>", stream.len());
            writer.alloc(build_stream_object(&dict, stream.as_bytes()))
        };

        let mut pg = String::with_capacity(384);
        let _ = write!(pg, "<< /Type /Page /Parent {pages_id} 0 R");
        write_box_entry(&mut pg, "MediaBox", boxes.media_box);
        if options.print_marks.is_some() {
            write_box_entry(&mut pg, "BleedBox", boxes.bleed_box);
            write_box_entry(&mut pg, "TrimBox", boxes.trim_box);
            write_box_entry(&mut pg, "CropBox", boxes.crop_box);
        }
        let _ = write!(pg, " /Resources << /Font << /Helv {helv_id} 0 R >>");
        if !page_xobjs.is_empty() {
            pg.push_str(" /XObject <<");
            for (name, xid) in &page_xobjs {
                let _ = write!(pg, " /{name} {xid} 0 R");
            }
            pg.push_str(" >>");
        }
        let _ = write!(pg, " >> /Contents {content_id} 0 R >>");
        out_page_ids.push(writer.alloc(pg.into_bytes()));
    }

    let mut kids = String::new();
    for (i, pid) in out_page_ids.iter().enumerate() {
        if i > 0 {
            kids.push(' ');
        }
        let _ = write!(kids, "{pid} 0 R");
    }
    writer.set(
        pages_id,
        format!(
            "<< /Type /Pages /Kids [{kids}] /Count {} >>",
            out_page_ids.len()
        )
        .into_bytes(),
    );
    writer.set(
        catalog_id,
        format!("<< /Type /Catalog /Pages {pages_id} 0 R >>").into_bytes(),
    );

    let extra = BTreeMap::new();
    let pdf_bytes = writer.finish("1.4", catalog_id, None, &extra, true);
    Ok(ImpositionResult {
        pdf_bytes,
        source_page_count,
        output_sheet_count: out_page_ids.len(),
        padded_page_count,
        sheet_page_assignments: sheet_assignments,
        page_boxes: boxes,
    })
}

/// Convenience helper: render a [`PaintDocument`] to PDF and immediately impose it.
pub fn impose_paint_document_to_pdf(
    doc: &PaintDocument,
    pdf_opts: &PdfRenderOptions,
    imp_opts: &ImpositionOptions,
) -> Result<ImpositionResult> {
    let raw_pdf = render_paint_document_to_pdf(doc, pdf_opts)?;
    impose_pdf_bytes(&raw_pdf, imp_opts)
}

fn slot_to_grid_pos(slot: usize, cols: usize, rows: usize, order: ReadingOrder) -> (usize, usize) {
    match order {
        ReadingOrder::LeftToRightTopToBottom => (slot % cols, (slot / cols).min(rows - 1)),
        ReadingOrder::RightToLeftTopToBottom => {
            (cols - 1 - (slot % cols), (slot / cols).min(rows - 1))
        }
        ReadingOrder::TopToBottomLeftToRight => ((slot / rows).min(cols - 1), slot % rows),
    }
}

fn write_box_entry(out: &mut String, name: &str, rect: [f64; 4]) {
    let _ = write!(out, " /{name} [");
    write_f2(out, rect[0]);
    out.push(' ');
    write_f2(out, rect[1]);
    out.push(' ');
    write_f2(out, rect[2]);
    out.push(' ');
    write_f2(out, rect[3]);
    out.push(']');
}

/// Deep-clone referenced indirect objects from `src_doc` into `writer` with cycle-safe remapping.
fn remap_pdf_obj(
    obj: &PdfObj,
    src_doc: &PdfDocument,
    writer: &mut PdfObjectWriter,
    remap: &mut BTreeMap<u32, u32>,
) -> PdfObj {
    match obj {
        PdfObj::Ref(old_id, _) => {
            if let Some(&new_id) = remap.get(old_id) {
                return PdfObj::Ref(new_id, 0);
            }
            let new_id = writer.reserve();
            remap.insert(*old_id, new_id);
            if let Some(target) = src_doc.objects.get(old_id) {
                let cloned = remap_pdf_obj(target, src_doc, writer, remap);
                writer.set(new_id, serialize_pdf_obj(&cloned));
            } else {
                writer.set(new_id, b"null".to_vec());
            }
            PdfObj::Ref(new_id, 0)
        }
        PdfObj::Array(items) => PdfObj::Array(
            items
                .iter()
                .map(|it| remap_pdf_obj(it, src_doc, writer, remap))
                .collect(),
        ),
        PdfObj::Dict(map) => {
            let mut out = BTreeMap::new();
            for (k, v) in map {
                out.insert(k.clone(), remap_pdf_obj(v, src_doc, writer, remap));
            }
            PdfObj::Dict(out)
        }
        PdfObj::Stream { dict, data } => {
            let mut out = BTreeMap::new();
            for (k, v) in dict {
                out.insert(k.clone(), remap_pdf_obj(v, src_doc, writer, remap));
            }
            out.insert("Length".to_string(), PdfObj::Int(data.len() as i64));
            PdfObj::Stream {
                dict: out,
                data: data.clone(),
            }
        }
        other => other.clone(),
    }
}
