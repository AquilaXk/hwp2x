# Clean-Room Specification: Renderer, Layout, Pagination, Equations, Shapes & Paint IR

**Target Repository:** `hwp2x` (`AquilaXk/hwp2x`, Apache-2.0)  
**Scope:** Typesetting (`typeset`), Float Placement (`float_placement`), Table Layout (`table_layout`), Pagination & Page Furniture (`pagination`), Equations & Drawing Shapes (`equation`, `shape`), Paint IR (`paint`), and Output Backends (`svg`, `png`, `pdf`, `html5`).  
**Clean-Room Rule:** Pure behavioral and functional specification written in original engineering prose, domain schemas, algorithms, and edge-case checklists. No third-party source code, comments, or literal lookup tables are included.

---

## 0. Architectural Overview & Current `hwp2x` Gap Matrix

### 0.1 Rendering Pipeline Architecture

The target `hwp2x` rendering pipeline cleanly separates five deterministic stages:

1. **Style & Metric Resolution (`style_resolver`, `font_env`, `font_metrics`)**: Resolves 7-script font faces, fallback chains, character/paragraph/border-fill/tab styles, OpenType glyph metrics, kerning, and PUA/Old-Hangul composition rules under an explicit `RenderProfile` (`Screen` vs `Print`).
2. **Inline Composition & Typesetting (`typeset`)**: Breaks paragraphs into visual lines honoring Hancom Kinsoku prohibition classes, script-aware word/char wrapping, BiDi ordering, vertical writing (`tategaki`), ruby/dutmal (`덧말`), emphasis marks (`SymMark`), tab stops with leaders, justification/distribution, and `LINE_SEG` reconciliation.
3. **Block, Float & Table Layout (`float_placement`, `table_layout`, `equation`, `shape`)**: Positions inline and floating objects (pictures, tables, shapes, textboxes, equations, charts, form controls) with exclusion-zone algebra, caption attachment, 2D spanned table grids, nested tables, and multi-page row/cell splitting.
4. **Pagination & Page Furniture (`pagination`)**: Flows columns (`Newspaper`, `BalancedNewspaper`, `Parallel`), footnotes/endnotes with dynamic height convergence, headers/footers, master pages, page border-fills, watermarks, line numbering, auto-numbers, memos, and track-change annotations into ordered pages.
5. **Paint IR & Multi-Backend Replay (`paint`, `svg`, `png`, `pdf`, `html5`)**: Lowers positioned pages into a backend-agnostic `PageLayerTree` (4 replay planes, hierarchical transforms/clips, deduplicated `ResourceArena`, `TextSourceTable`, and optional glyph outlines) consumed uniformly by SVG, pure-Rust `tiny-skia` PNG, deterministic PDF 1.4–1.7, Canvas2D, and semantic HTML5.

### 0.2 Gap Matrix (`hwp2x` Current Baseline vs. Target Parity)

| Subsystem | Current `hwp2x` Baseline | Key Gaps to Full Parity |
| :--- | :--- | :--- |
| **Typesetting (`typeset`)** | Basic UTF-8 wrapping, simple Kinsoku checks, basic Left/Right/Center/Justify/Distribute, ratio/spacing hints, basic Left/Right/Center/Decimal tabs, simple vertical CJK/Latin split, OpenType `ttf-parser` metrics & ASCII kerning. | Full 7-script per-character font resolution & fallback; `rel_size`/`offset`/`condense`/`auto_space`; `BreakLatinWord`/`BreakNonLatinWord` hyphenation/keep-word rules; `Distribute` vs `Divide` last-line semantics; Old Hangul conjoining Jamo & Hancom PUA shaping; BiDi RTL visual runs; Ruby/Dutmal (`덧말`); Emphasis marks (`SymMark`); full text effects (6-style outline, drop/continuous shadow, emboss/engrave, char overlap); full leader dot/circle geometry; complete vertical writing (tate-chu-yoko, vertical punctuation). |
| **Float Placement (`float_placement`)** | Basic `ReservedZone` list for `Square` & `TopAndBottom` wraps, replay-plane mapping for `BehindText`/`InFrontOfText`, `treat_as_char` inline flow. | Full `HorzRelTo`/`VertRelTo` anchor origins (`Paper`, `Page`, `Column`, `Para`, `Line`, `Char`) & `Inside`/`Outside` mirror alignments; `Tight`/`Through` contour wrapping; `TextFlow` side rules (`BothSides`, `LeftOnly`, `RightOnly`, `LargestOnly`); multi-float horizontal lane splitting & vertical push-down; `allow_overlap` resolution; floating/inline captions with atomic host movement. |
| **Table Layout (`table_layout`)** | 2D `col_span`/`row_span` occupancy grid, explicit column widths, nested tables, row-level & basic cell-level splits, `repeat_header`, 12 `BorderLineKind` variants, solid/linear gradient/6 hatch cell fills. | Auto vs fixed column width solver & cell-spacing outer/inner geometry; cell-level `CellBreak` with straddling `row_span` fragments & continuation border edges; `90°`/`270°` rotated cells; diagonal/anti-diagonal cell lines (single/double/triple/crooked); missing border styles (`Wave`, `DoubleWave`, `Thick3D`, `Slim3D`, 3D bevels, shared-edge precedence); radial/conical/square gradients & all 15 image-fill tiling/alignment modes. |
| **Pagination & Page Furniture** | Equal-width multi-column flow + solid separator line, simple footnotes at page bottom, `Both`/`Even`/`Odd` headers/footers & master pages, `LINE_SEG` vpos sync. | `BalancedNewspaper` & `Parallel` columns, unequal column widths, mid-page column switches; full footnote/endnote auto-flow convergence, custom separators, multi-page footnote continuation, numbering formats & restart scopes; `PageHiding` flags; `master_front` z-plane; page border-fills (`Paper`/`Page`/`Border`) & watermarks; line numbering; full auto-numbers (`NewNum`, `PageNumPos`); hidden comments, margin memos & track-change visual rendering. |
| **Equations & Drawing Shapes** | ~55 equation symbols, 15 decorations, fractions/roots/matrices/cases/pile/longdiv/limits; basic `Rectangle`/`Ellipse`/`Line`/`Polygon`/`Arc`/`Curve` with solid fill/stroke. | Complete ~85+ Hancom Equation Script v6.0 dispatch catalog (`LSUB`/`LSUP`, `EQALIGN`, `REL`/`BUILDREL`, `COL`/`LCOL`/`RCOL`, `CHOOSE`/`BINOM`, `LADDER`/`SLADDER`, `BENZENE`, `COLOR`, `PHANTOM`, LaTeX compat aliases, `FontStyleKind` blackboard/calligraphy/fraktur/sans/mono, math-axis stretchable delimiters); rounded rectangles, `ConnectLine`, `Container` group transforms/flips/rotations, 10 arrowhead/tail-cap shapes × 9 sizes, `TextArt`/WordArt, and all 7 `FormObject` classic controls. |
| **Paint IR & Output Backends** | `PageLayerTree` v1 (4 flat plane op lists, 14 `PaintOp`s, `ClipRectPush`/`ClipPop`, `GlyphOutlineRun` sidecar); SVG, `tiny-skia` PNG, PDF 1.4 (paths, PNG XObjects, linear gradient strips). | Hierarchical `LayerNode` tree (affine transforms, `ClipPath`, opacity, blend modes); `ResourceArena` & `TextSourceTable`; full `PaintOp` set (radial/conical/square gradients, image crop/alpha/mask/watermark effects, dash arrays/caps/joins, hyperlink/bookmark ops); PDF `/Outlines` bookmark tree, URI/GoTo link annotations, `/ExtGState` alpha & `/SMask`, native `/Shading` gradients, embedded TrueType subsetting + `/ToUnicode` CMap; SVG webfont subsetting & `<a href>`; full semantic + fixed-layout HTML5 export. |

---

## 1. Typesetting & Text Shaping (`typeset`)

### 1.1 Multi-Script Font Selection & Metric Resolution

Every `CharShape` defines seven independent script slots indexed in canonical Hancom order:

1. **Hangul** — Modern Hangul syllables (`U+AC00..U+D7A3`), Hangul Compatibility Jamo, Conjoining Jamo (`U+1100..U+11FF`), Extended-A/B Jamo, and Hancom Old-Hangul PUA codepoints.
2. **Latin** — Basic Latin, Latin-1 Supplement, Latin Extended-A/B/Additional, ASCII digits, and basic ASCII punctuation (unless classified as Symbol or inherited from surrounding script context).
3. **Hanja** — CJK Unified Ideographs (BMP and Extension blocks), CJK Compatibility Ideographs, CJK Radicals/Strokes.
4. **Japanese** — Hiragana, Katakana, Katakana Phonetic Extensions, Halfwidth Katakana.
5. **Other** — Greek, Cyrillic, Arabic, Hebrew, Thai, Devanagari, and other non-CJK/non-Latin scripts.
6. **Symbol** — General Punctuation, CJK Symbols and Punctuation, Arrows, Mathematical Operators, Box Drawing, Geometric Shapes, Dingbats, Enclosed Alphanumerics, Fullwidth Forms, and legacy symbol-encoded PUA ranges.
7. **User** — User-defined supplementary private-use ranges configured by the document.

#### Functional Requirements
- **Per-Character Slot Dispatch**: Each grapheme cluster MUST resolve its primary font face, horizontal ratio (`ratio[slot]`), character spacing (`spacing[slot]`), relative size (`rel_size[slot]`), and vertical baseline offset (`offset[slot]`) from its classified script slot.
- **Ambiguous Punctuation & Whitespace Inheritance**: Space (`U+0020`) and script-neutral punctuation inherit metrics according to Hancom's declared script rule (under `use_font_space = false`, inter-word space defaults to a half-em width scaled by the active Hangul/Latin slot ratio; under `use_font_space = true`, the actual `U+0020` glyph advance from the resolved font face is used).
- **Fallback Chain**: When the primary document font lacks a glyph for a codepoint, resolution MUST walk in deterministic order: (a) document-declared `SubstFont`, (b) Hancom standard alias table (e.g., Batang/Myeongjo → Noto Serif KR, Dotum/Gulim/Malgun → Noto Sans KR, Gungsuh → serif display), (c) script-matched system fallback font, (d) symbol/math fallback font, (e) deterministic missing-glyph box with fallback width.
- **Synthetic Bold & Italic**: When a requested bold or italic style has no native font face variant, the renderer MUST emit deterministic synthetic bold (stroke dilation or multi-pass offset proportional to font size) and synthetic italic (horizontal shear transform around the glyph baseline, typically ~12–14 degrees) without altering logical character identity.

### 1.2 Character Metrics, Scaling, Spacing & Kerning

For each character cluster $i$ with base font size $S$ (converted from `HWPUNIT` at `1 pt = 100 HWPUNIT`):
- **Effective Font Size**: $S_{\text{eff}} = S \times (\text{rel\_size} / 100.0)$, further multiplied by a superscript/subscript scale factor (typically ~0.58–0.60) when `superscript` or `subscript` is enabled.
- **Horizontal Scaling (`ratio`)**: Glyph advance and glyph outline X-coordinates scale by $R = \text{ratio} / 100.0$ (clamped to `[0.50, 2.00]`).
- **Character Spacing (`spacing`)**: Additional inter-character tracking $\Delta x = S_{\text{eff}} \times (\text{spacing} / 100.0)$ is added after each character (except optionally suppressed on the trailing edge of the last visible character of a line per Hancom justification rules).
- **Vertical Offset (`offset`)**: Baseline shifts vertically by $\Delta y = -S_{\text{eff}} \times (\text{offset} / 100.0)$ (positive offset raises the glyph; negative lowers it). Superscript shifts upward by ~0.35–0.42 em; subscript shifts downward by ~0.15–0.20 em.
- **Kerning**: When `use_kerning` is enabled, pairwise horizontal kerning from OpenType `kern` or `GPOS` tables between adjacent glyphs from the same resolved font face MUST be applied, scaled by $S_{\text{eff}} \times R / \text{UPEM}$.
- **Auto-Spacing (`auto_space_ea_eng`, `auto_space_ea_num`)**: When enabled on `ParaShape`, insert an extra thin gap (~1/8 to 1/6 em) at transitions between East Asian (Hangul/Hanja/Kana) characters and Latin letters or ASCII digits respectively, without creating an artificial break opportunity.
- **Space Compression & Condense (`condense`)**: When `ParaShape.condense > 0` (percentage `0..75%`), if a line overflows by less than the maximum compressible slack, inter-character/inter-word spacing may be compressed down to `(100 - condense)%` before forcing an earlier wrap.

### 1.3 Line Breaking & Kinsoku Prohibition Rules (`금칙 처리`)

Line breaking transforms a paragraph's sequence of runs and inline boxes into visual lines constrained by the active line's available horizontal slot width (which may vary per line due to first-line/hanging indent and active floating exclusion zones).

#### Wrap Policies
- **Latin Word Wrapping (`BreakLatinWord`)**:
  - `KeepWord`: Keep contiguous Latin alphanumeric word tokens unbroken unless a single word exceeds the full available line width (in which case fall back to emergency mid-word break).
  - `Hyphenation`: Allow breaking inside Latin words at soft hyphens (`U+00AD`) or valid syllable boundaries with an inserted hyphen glyph.
  - `BreakWord`: Allow breaking between any two Latin characters subject only to Kinsoku constraints.
- **Non-Latin Word Wrapping (`BreakNonLatinWord`)**:
  - `KeepWord`: Keep contiguous Hangul/CJK whitespace-delimited phrases (`어절`) together; break primarily at spaces and explicit break opportunities, falling back to character break if a phrase exceeds the line width.
  - `BreakWord`: Allow breaking between any two CJK/Hangul syllables subject to Kinsoku rules.
- **Explicit Controls**: Hard line breaks (`LineBreak` / `U+000A`), non-breaking spaces (`U+00A0`), non-breaking hyphens (`U+2011`), and zero-width joiners MUST be respected strictly.

#### Kinsoku Character Classes (Prose Specification)
When line-break prohibition is enabled (default in Hancom documents, optionally augmented by document-level `ForbiddenChar` overrides):
1. **Line-Start Prohibited Characters (`행두 금칙 문자`)**: Characters that MUST NOT begin a new wrapped line:
   - Closing brackets, parentheses, braces, angle brackets, and corner quotes (ASCII, CJK, Fullwidth, and typographic curly closing quotes).
   - Sentence-ending and clause-separating punctuation (periods, commas, ideographic full stops/commas, semicolons, colons, exclamation/question marks, middle dots, ellipses).
   - Postfix currency/unit symbols (percent, per-mille, degree, Celsius/Fahrenheit, prime/double-prime).
   - Japanese small kana (small Hiragana/Katakana vowels, small tsu/ya/yu/yo/wa), prolonged sound mark, and CJK iteration/ditto marks.
2. **Line-End Prohibited Characters (`행말 금칙 문자`)**: Characters that MUST NOT stand alone at the end of a wrapped line:
   - Opening brackets, parentheses, braces, angle brackets, and corner/curly opening quotes.
   - Prefix currency symbols (won, dollar, yen, pound, euro, cent) and number sign (`#`) when immediately preceding a numeral.
3. **Kinsoku Resolution Algorithm (Prose)**:
   - When a candidate break point leaves a line-start-prohibited character at the start of the next line, attempt **pull-in** if the line's hanging-punctuation or `condense` slack permits; otherwise **push-out** the preceding base character (along with any attached non-breakable cluster) onto the next line.
   - When a candidate break point leaves a line-end-prohibited character at the end of the current line, **push-out** that opening delimiter onto the next line together with its following character.
   - Guard against infinite loops: if push-out would reduce a line to zero characters, force at least one grapheme cluster onto the line.

### 1.4 Paragraph Alignment & Justification

Given a visual line with content width $W_{\text{used}}$ and available line width $W_{\text{avail}}$ (residual slack $\Delta = W_{\text{avail}} - W_{\text{used}}$):
- **`Left`**: Origin at line start $x_0$.
- **`Right`**: Origin at $x_0 + \Delta$.
- **`Center`**: Origin at $x_0 + \Delta / 2$.
- **`Justify` (`양쪽 정렬`)**:
  - Applies ONLY to lines that end with a soft wrap (NOT the final line of a paragraph, NOT lines ending with an explicit `LineBreak`, and NOT lines containing a right/center/decimal tab after the last stretchable segment).
  - Trailing whitespace at the soft wrap boundary is excluded from $W_{\text{used}}$.
  - Distribute $\Delta > 0$ preferentially across inter-word spaces; when a line has no inter-word spaces (or CJK/Hangul text with minimal spaces), distribute across inter-character boundaries (excluding inside Latin words under `KeepWord` unless no other gaps exist) weighted so Hangul/CJK clusters expand smoothly without distorting Latin kerning pairs.
- **`Distribute` (`배분 정렬`)**:
  - Applies to ALL lines including the last line and short lines.
  - Distributes $\Delta$ evenly across every inter-character gap (`N - 1` gaps for `N` visible grapheme clusters; if `N == 1`, center or left-align per Hancom single-char rule).
- **`Divide` / `DistributeSpace` (`나눔 정렬`)**:
  - Applies to ALL lines including the last line.
  - Distributes $\Delta$ strictly across inter-word space gaps only (keeping characters inside each word at natural spacing). If a line has zero spaces, falls back to left alignment.

### 1.5 Tab Stops & Leaders

Each paragraph references a `TabDef` containing optional automatic tabs (`auto_tab_left` at the hanging-indent position, `auto_tab_right` at the right margin) plus an explicit list of `TabStop { position, align, leader }`.
- **Stop Selection**: Given current cursor offset $x$ relative to the paragraph's left margin, select the smallest tab stop strictly greater than $x$. If none exists, advance to the next multiple of the document's default tab interval (default `40 pt` / `4000 HWPUNIT`, or `8000 HWPUNIT` in legacy HWP 5.0 defaults).
- **Tab Alignments**:
  - `Left`: Subsequent text begins at the tab stop position.
  - `Right`: Measure all inline content up to the next tab or end of line ($W_{\text{seg}}$); place segment at `stop_x - W_seg` (clamped $\ge x$).
  - `Center`: Place segment at `stop_x - W_seg / 2` (clamped $\ge x$).
  - `Decimal`: Measure content up to the first decimal separator (`.`) in the segment ($W_{\text{pre}}$); align the decimal separator to `stop_x`. If no decimal point exists, treat as `Right`.
- **Tab Leaders (`채움선`)**: Across the horizontal span `[x, seg_start_x]`, emit a `TabLeader` visual operation:
  - `None`: Blank gap.
  - `Solid` / `Thick`: Horizontal rule aligned near the baseline (offset ~0.05–0.15 em above/below baseline depending on style).
  - `Dash` / `LongDash`: Dashed horizontal stroke pattern.
  - `Dot`: Repeated small circular dots scaled proportionally to font size (pitch proportional to em, dot diameter matching middle-dot proportions) positioned along a consistent global grid so vertically adjacent TOC rows align their dots.
  - `CircleDot`: Fixed-pitch circular dot sequence (independent of font size, round-capped zero-length dashes at canonical 1.2 pt diameter / 3.0 pt pitch) matching Hancom's TOC circle leader style.

### 1.6 Combining Marks, Old Hangul (`옛한글`) & BiDi

- **Grapheme Clustering**: Segment text into Unicode Extended Grapheme Clusters (UAX #29) so combining diacritics, variation selectors, and Hangul Jamo sequences never split across line wraps or justification gaps.
- **Combining Marks**: Position non-spacing marks (`Mn`) relative to their base glyph using OpenType `GPOS` mark-to-base anchors when available, or bounding-box centering fallback when the font lacks `GPOS`.
- **Old Hangul (`옛한글`)**:
  - Detect Hangul Conjoining Jamo sequences (`L+ V+ T*` covering `U+1100..U+11FF`, `U+A960..U+A97F`, `U+D7B0..U+D7FF`) and Hancom legacy PUA Old-Hangul codepoints (`U+E0BC..U+F8FF`).
  - Compose modern syllables to NFC where lossless, and retain archaic sequences as single zero-split syllable clusters shaped via OpenType `ljmo`/`vjmo`/`tjmo` features (or synthesized geometric Jamo placement when no Old-Hangul font is installed).
- **Bidirectional Text (UAX #9)**: Detect RTL scripts (Arabic, Hebrew, Syriac, Thaana) within paragraphs, resolve embedding levels, reorder visual runs left-to-right for painting while preserving logical character order in `TextSourceTable`, and apply Arabic contextual joining (initial/medial/final/isolated forms).

### 1.7 Vertical Writing (`tategaki` / `세로쓰기`)

When a section (`Section.vertical_mode`) or table cell specifies vertical writing:
- **Line Progression**: Lines (columns) flow vertically top-to-bottom within each column, and successive columns progress **right-to-left** across the page/cell box.
- **Glyph Orientation**:
  - CJK ideographs, Hangul syllables, and Kana remain upright (0° rotation), stacked vertically with vertical advance (`vmtx` or `1.0 em` scaled by vertical ratio + spacing).
  - Vertical punctuation (brackets, parentheses, dashes, ellipses, corner quotes, prolonged sound mark) substitutes vertical presentation forms (OpenType `vert`/`vrt2` feature or Unicode Vertical Forms mapping, or 90° clockwise rotation fallback).
  - Latin, digits, and narrow symbols obey the active mode:
    - `VerticalRotateLatin` (`영문 눕힘`): Rotate contiguous Latin/numeric runs 90° clockwise around their baseline axis, advancing downward by their horizontal width.
    - `VerticalUprightLatin` (`영문 세움`): Stack Latin characters upright one per vertical cell, centered horizontally on the column centerline.
  - **Tate-chu-yoko (`가로 눕힘`)**: Explicit horizontal-in-vertical runs (e.g., 2-digit numbers) render horizontally centered within one vertical em-square.
- **Decorations in Vertical Mode**: Underlines shift to the right/left side of the vertical column; emphasis marks appear to the right of each upright glyph; ruby/dutmal attaches along the right (or left) flank.

### 1.8 Ruby / Dutmal (`덧말`), Emphasis Marks (`SymMark`) & Text Decorations

- **Ruby / Dutmal (`덧말`)**:
  - Data model: `{ main_text, sub_text, position (Top | Bottom | Center), align (Left | Center | Right | Distribute | Divide), sub_size_ratio (default ~0.5) }`.
  - Layout: Measure both `main_text` ($W_m$) and `sub_text` ($W_s$ at half font size). The inline box occupies $\max(W_m, W_s)$ horizontally (never breaking mid-dutmal unless wider than the entire line). Align the narrower string inside the box according to `align`. Position `sub_text` directly above the main text ascent (`Top`) or below descent (`Bottom`), expanding the line's visual ink bounds without distorting fixed line spacing unless configured.
- **Emphasis Marks (`SymMark` / `강조점`)**:
  - Supported mark kinds: `None`, `DotAbove` (filled circle), `RingAbove` (hollow circle), `Caron`, `Tilde`, `DotMiddle`, `Colon`, `Comma`, `Sesame` (filled/open).
  - Emit one mark centered above each non-whitespace visible grapheme cluster in horizontal mode (or to the right in vertical mode), sized at ~0.12–0.18 em, skipping ASCII/ideographic spaces and control characters.
- **Underline & Strikeout**:
  - `Underline` supports position (`Bottom`, `Top`, `Center`), all 12+ stroke line styles (solid, dash, dot, double, wave, etc.), and explicit `underline_color` (defaulting to text color). Note that `Bottom` underline remains anchored to the line baseline even when individual runs have a non-zero vertical `offset`.
  - `Strikeout` supports single, double, dashed, and dotted styles at ~0.32–0.38 em above the baseline with explicit `strikeout_color`.
  - Trailing justification spaces at soft-wrap line ends MUST NOT carry stray underline extensions beyond the trimmed line ink width.
- **Character Effects**:
  - `Outline` (6 Hancom outline styles: solid, dotted, thick solid, dashed, dash-dot, dash-dot-dot): Stroke glyph outlines with transparent fill using a 1/600-inch print pen quantum (1 quantum normal, 2 quanta thick) with round line-caps and round line-joins.
  - `Shadow`: `Drop` shadow (single offset copy at `(dx%, dy%)` of font size in `shadow_color`) and `Continuous` shadow (extruded offset trail connecting glyph to drop point).
  - `Emboss` / `Engrave`: Dual highlight/shadow offset passes (light top-left + dark bottom-right for emboss; reversed for engrave) with neutral/body face fill.
  - `ShadeColor`: Background highlight rectangle spanning the run's ascent-to-descent box painted immediately behind the text run.
  - `CharOverlap` (`글자 겹침`): Renders a sequence of characters centered on top of one another inside a single square em-box, optionally enclosed by a border shape (circle, square, triangle, diamond) scaled to fit (`border_type`, `internal_font_size`, `expand_inside`).

### 1.9 `LINE_SEG` Reconciliation vs. Fresh Reflow

HWP 5.0 and HWPX files often include precomputed `LINE_SEG` records (`text_start_pos`, `vpos`, `line_height`, `text_height`, `baseline_distance`, `line_spacing`, `column_start_x`, `segment_width`, `flags`).
- When a document has not been edited since parsing and `LINE_SEG` metadata is valid and monotonic, the layout engine MAY use `vpos`, `line_height`, `baseline_distance`, and `segment_width` as authoritative vertical/horizontal anchors for pixel-faithful Hancom Viewer parity, while still re-measuring glyph runs accurately.
- Whenever a paragraph is modified, lacks `LINE_SEG`, or exhibits inconsistent/corrupt `LINE_SEG` bounds (e.g., negative widths, out-of-range offsets, stale post-edit cache), the engine MUST seamlessly switch to fresh reflow calculation without panicking.

---

## 2. Float Placement (`float_placement`)

### 2.1 Anchor Coordinate System & Alignment

Every floating object (`Table`, `Picture`, `Shape`, `TextBox`, `Equation`, `Chart`, `OLE`, `FormObject`) carries positioning metadata when `treat_as_char == false`:

| Field | Domain Values | Behavioral Meaning |
| :--- | :--- | :--- |
| `horz_rel_to` | `Paper`, `Page`, `Column`, `Para`, `Char` | Horizontal reference box: full physical sheet (`Paper`), printable area inside margins (`Page`), active column (`Column`), host paragraph's indented frame (`Para`), or inline cursor X (`Char`). |
| `horz_align` | `Left`, `Center`, `Right`, `Inside`, `Outside` | Alignment within the `horz_rel_to` box. `Inside` maps to `Left` on odd pages and `Right` on even pages (facing-page gutter); `Outside` is the mirror inverse. Applied before adding `horz_offset`. |
| `vert_rel_to` | `Paper`, `Page`, `Para`, `Line` | Vertical reference box: full sheet (`Paper`), content area (`Page`), host paragraph's top Y (`Para`), or anchor line's top Y (`Line`). |
| `vert_align` | `Top`, `Center`, `Bottom`, `Inside`, `Outside` | Alignment within the `vert_rel_to` box before adding `vert_offset`. |
| `flow_with_text` | `bool` | When `true`, clamp the object vertically inside the page's content area and push the object (and its host line if required) to the next page if it overflows `content_bottom`. |
| `allow_overlap` | `bool` | When `false`, displace the object downward past any previously placed non-overlapping float whose outer box intersects it. |
| `outer_margin` | `{ left, right, top, bottom }` | Exclusion buffer expanded around the object's bounding box for text wrapping (does not affect painted stroke/fill bounds). |
| `z_order` | `i32` | Stacking order within the object's replay plane (smaller values paint earlier / behind). |

### 2.2 Text-Wrap Modes & Text-Flow Side Policy

1. **`Square` (`어울림`)**: Text wraps around the rectangular outer box `[x - m_l, x + w + m_r] × [y - m_t, y + h + m_b]`.
2. **`Tight` (`자리 차지` / contour wrap)**: Text wraps around the tight polygonal contour (or alpha/shape hull) of the object expanded by outer wrap margins, computed per-line by intersecting the line's vertical band `[line_y, line_y + line_h]` with the polygon edges.
3. **`Through` (`관통`)**: Same as `Tight`, plus concave interior cutouts of the contour polygon may also host text lanes if their width exceeds the minimum lane threshold.
4. **`TopAndBottom` (`자리 차지` full-width)**: Reserves the entire column width across `[y - m_t, y + h + m_b]`; text flows exclusively above and below the object.
5. **`BehindText` (`글 뒤로`)**: Emits NO text exclusion zone; routes paint commands to `ReplayPlane::BehindText`.
6. **`InFrontOfText` (`글 앞으로`)**: Emits NO text exclusion zone; routes paint commands to `ReplayPlane::InFrontOfText`.
7. **`TreatAsChar` (`글자처럼 취급`)**: Not a float; participates inline in the paragraph's line composition as an indivisible inline box whose height contributes to line ascent/descent (aligned to baseline, center, or top per object baseline metadata).

**Text-Flow Side Policy (`TextFlow`)** for `Square`/`Tight`/`Through`:
- `BothSides`: Text may occupy available lanes on both the left and right sides of the float (splitting a single line into two sub-segments if both lanes meet the minimum width threshold, or filling left-to-right sequentially).
- `LeftOnly`: Only the lane to the left of the float is usable; right side is excluded.
- `RightOnly`: Only the lane to the right of the float is usable; left side is excluded.
- `LargestOnly`: Choose whichever single side (left or right) provides the wider contiguous horizontal interval; exclude the narrower side.

### 2.3 Multi-Float Exclusion Region Algorithm (Prose)

1. Maintain a page-scoped list of active `ExclusionRegion` entries (each storing its bounding box, optional contour polygon, wrap mode, flow-side policy, and column/page scope).
2. Before placing a line at candidate vertical coordinate $y$ with estimated line height $h$ within column horizontal span $[C_0, C_1]$:
   - First check all intersecting `TopAndBottom` zones: if any overlaps $[y, y + h]$ horizontally and vertically, advance $y$ directly to $\max(\text{zone.bottom})$ and repeat until clear.
   - Start with the candidate horizontal interval list $\{[C_0, C_1]\}$.
   - For each intersecting `Square`/`Tight`/`Through` zone: compute the zone's horizontal exclusion span $[E_0, E_1]$ across $[y, y + h]$ (applying `LeftOnly`/`RightOnly`/`LargestOnly` expansion to $C_0$ or $C_1$ as appropriate) and subtract $[E_0, E_1]$ from the interval list.
   - Discard any surviving lane narrower than the minimum viable glyph width (or smaller than the next unbreakable word/cluster when no smaller break exists).
   - If no viable lane survives at $y$, step $y$ downward to the smallest `zone.bottom` among blocking zones and retry; if $y + h$ exceeds `content_bottom`, trigger a column/page break.
3. Deferred floats: When a float anchored in a paragraph overflows the remaining page height (`flow_with_text = true`), defer the float to the top of the next column/page while allowing subsequent inline text (or pushing the host line per Hancom paragraph-anchor semantics) to resolve without overlap.

### 2.4 Inline & Floating Captions

Any object (`Table`, `Picture`, `Shape`, `Equation`, `Chart`) may carry an attached `Caption`:
- **Properties**: `side` (`Left`, `Right`, `Top`, `Bottom`), `full_size` (`bool` — whether caption spans the object's full outer dimension including margins), `width` (explicit width for `Left`/`Right` captions), `gap` (spacing between object edge and caption box), `last_width`, and `paragraphs` (full rich paragraph list containing auto-numbers like `표 1`, `그림 2`).
- **Layout & Atomic Binding**:
  - Lay out caption paragraphs inside the computed caption rect adjacent to the host object.
  - Combine the host object's bounding box and the caption's bounding box into a single composite outer envelope for exclusion zones, overlap avoidance, and page-break keep-together decisions.
  - When the host object moves due to pagination or `allow_overlap`, its caption MUST translate by the exact same $(\Delta x, \Delta y)$ delta.

---

## 3. Table Layout (`table_layout`)

### 3.1 Column Width Resolution & Cell Spacing

1. **Logical Grid Dimensions**: Validate `col_count >= 1`, `row_count >= 1`. Build a canonical 2D occupancy grid `owner[row][col]` mapping every grid slot to its owning `(origin_row, origin_col, cell_index)` after clamping `col_span` and `row_span` to grid bounds and resolving any malformed overlapping spans safely without panicking.
2. **Column Width Solver**:
   - **Fixed Mode (default in HWP/HWPX)**: Collect exact column boundary coordinates from cell `width` values across rows (prioritizing `col_span == 1` cells, then solving linear constraints for multi-column spans so spanned cell width equals the sum of spanned columns plus enclosed `cell_spacing`).
   - **Auto-Sizing Fallback**: When explicit widths are absent or zero, measure each column's intrinsic minimum (longest unbreakable word/inline object) and maximum (unwrapped single-line width) content widths and distribute available container width proportionally.
   - **Container Clamping**: If `table.width` exceeds the available column width and `treat_as_char` or auto-fit applies, preserve explicit column coordinates when matching saved Hancom geometry (`LINE_SEG` / print parity) or proportionally scale when reflowing into a narrower column.
3. **Cell Spacing & Outer Margins**:
   - When `cell_spacing > 0`, inset every cell by `cell_spacing` on all four sides (resulting in a `2 * cell_spacing` gutter between adjacent cells and `cell_spacing` inside the table's outer border-fill box).
   - Apply `table.outer_margin` (`left`, `right`, `top`, `bottom`) outside the table border box for surrounding paragraph spacing and float exclusion.

### 3.2 Row Heights, Spans & Vertical Alignment

- For every cell `(r, c)` with `row_span == 1`, lay out its inner paragraphs (including recursive nested tables, shapes, pictures, equations) within `cell_inner_w = cell_w - pad_left - pad_right`. Its required height is `max(declared_cell_height, content_height + pad_top + pad_bottom)`.
- Each row's initial height is the maximum required height among all single-row cells in that row.
- **Multi-Row Span Distribution**: Process cells with `row_span > 1` in increasing order of `row_span`. If the cell's required height exceeds the sum of heights of rows `r .. r + row_span` (plus internal `cell_spacing`), add the height deficit to the **last spanned row** (`r + row_span - 1`), or distribute proportionally if configured.
- **Vertical Alignment**: Once final spanned cell height $H_{\text{cell}}$ is known, shift cell content vertically by `0` (`Top`), `(H_inner - H_content) / 2` (`Center`), or `H_inner - H_content` (`Bottom`).

### 3.3 Cell Text Rotation & Nested Tables

- **Cell Rotation (`0°`, `90°`, `270°`)**: When a cell specifies rotated text direction (e.g., 90° clockwise or 270° counter-clockwise), swap the layout measure axis: wrap paragraphs against the cell's inner **height** (`cell_h - pad_top - pad_bottom`), measure stacked line extent against the inner **width**, apply horizontal/vertical alignment in the rotated frame, and emit a `LayerNode` affine rotation transform around the cell's origin.
- **Nested Tables**: A `TableCell` may contain arbitrary nested `Table` controls (observed up to 64+ nested tables in real Hancom documents). Layout MUST recurse with the enclosing cell's inner content rect as the child table's container, maintaining independent `ClipRect` boundaries, border-fill contexts, and cell-level split coordination when an outer table splits across pages.

### 3.4 Multi-Page Table Splitting & Header Repetition

Controlled by `TablePageBreak`:
1. **`None`**: Never split the table. If the entire table does not fit in the remaining vertical space on a non-empty page, push the whole table to the next page. If it exceeds a full blank page height, clip cleanly at the page bottom (or emit overflow diagnostic) without looping.
2. **`Table` (`RowBreak` — split between rows)**:
   - Greedily accumulate whole physical rows whose cumulative height fits in the remaining page budget.
   - **Straddling `row_span` Handling**: If a `row_span > 1` cell starts above the cut line and extends below it, either pull the cut line up to the start of the spanning block (atomic row-group break) OR slice the spanning cell cleanly at the row boundary, drawing a continuation bottom edge on page $k$ and re-opening its remaining content on page $k+1$.
3. **`Cell` (`CellBreak` — split inside cells)**:
   - When the next physical row does not fit completely in the remaining budget, allow splitting **between visual lines** (and nested table rows) inside each cell of that row.
   - Compute the largest feasible vertical slice height $h_{\text{frag}}$ that fits the remaining budget without cutting mid-line (splitting each cell's paragraph/line list into head lines $\le h_{\text{frag}}$ and tail lines for the continuation page).
   - Emit clipped cell viewports for the head fragment and synthetic continuation row fragments on the next page, repeating until all cell tails are drained.
   - Preserve cell background fills and outer left/right borders on every fragment; suppress internal horizontal split borders unless the document's `break_border` policy requests closing rules.
4. **Header Row Repetition (`repeat_header`)**:
   - Identify the contiguous prefix of rows `0..H` where every row is marked `is_header == true`.
   - On every continuation page (`fragment_index >= 1`), automatically re-emit rows `0..H` at the top of the table fragment BEFORE the continuation body rows.
   - Deduct the repeated header's total height from the continuation page's available vertical budget.
   - **Guard**: If the repeated header height alone equals or exceeds the full page content height (leaving $\le 0$ budget for body rows), disable repetition on that fragment to guarantee forward pagination progress and prevent infinite page loops.

### 3.5 Complete Border Styles, Diagonals & Cell Fills

#### 15+ Hancom Border Line Styles
All borders (table outer borders, cell edges, paragraph borders, page borders, shape strokes) MUST support the complete Hancom border style catalog:
1. `None` — No stroke drawn.
2. `Solid` — Continuous single line.
3. `Dash` — Evenly spaced medium dashes (HWP proportional dash/gap ratio scaled by stroke width).
4. `Dot` — Fine dotted stroke.
5. `DashDot` — Alternating long dash and dot.
6. `DashDotDot` — Alternating long dash and two dots.
7. `LongDash` — Extended dash with shorter gap.
8. `CircleDot` — Round-capped circular dots along the stroke axis.
9. `DoubleSlim` — Two equal thin parallel lines separated by a gap equal to one line width.
10. `SlimThick` — Outer thin line + inner thick line (orientation flipped appropriately for right/bottom edges).
11. `ThickSlim` — Outer thick line + inner thin line.
12. `SlimThickSlim` — Triple line: thin + thick + thin.
13. `Wave` — Continuous sinusoidal wave curve along the edge vector (cubic Bezier approximation).
14. `DoubleWave` — Two parallel offset sinusoidal waves.
15. `Thick3D` / `Thick3DReverse` — Multi-band beveled 3D border using lightened/darkened color derivation.
16. `Slim3D` / `Slim3DReverse` — Narrower 3D beveled border.

**Shared-Edge Precedence**: Where two adjacent cells share an edge, resolve border conflict deterministically (visible beats `None`; thicker beats thinner; double/3D beats single; later/darker wins ties) and extend corner miters by `stroke_width / 2` so grid intersections have zero hairline notches.

#### Diagonal & Anti-Diagonal Cell Lines
Each `BorderFill` supports independent `slash` (top-right to bottom-left or top-left to bottom-right per HWP bit flags) and `backslash` diagonal specifications:
- Line types: `None`, `Slash` (single diagonal), `LeftTopToBottomEdge`, `LeftTopToRightEdge`, `LeftTopToBothEdges` (crooked/forked fan diagonals), `CenterLine` (horizontal/vertical cross-through), plus double-line diagonal variants and explicit diagonal stroke width & color.

#### Cell & Box Fill Types
1. **Solid Fill**: Uniform RGBA/RGB `background_color` with optional alpha transparency.
2. **Hatch Fill (6 Styles)**: `Horizontal`, `Vertical`, `BackSlash` (`\`), `Slash` (`/`), `Cross` (`+`), `CrossDiagonal` (`×`) rendered over an optional `background_color` using a crisp repeating vector pattern tile in `hatch_color`.
3. **Gradient Fill (4 Types)**:
   - `Linear`: Oriented by `angle_deg` (`0..360°`), optional `step_center` (`0..100%`), discrete quantization `step` count (or smooth `255`), and arbitrary multi-stop color positions.
   - `Radial`: Centered at `(center_x%, center_y%)`, expanding elliptically/circularly to the farthest bounding corner.
   - `Conical` (`원뿔형`): Angular sweep around `(center_x%, center_y%)` starting from `angle_deg`.
   - `Square` (`사각형`): Chebyshev ($L_\infty$ diamond/box) distance gradient from `(center_x%, center_y%)` to the bounding box edges.
4. **Image Fill (All 15 Hancom Fill Modes)**:
   - Tiling: `TileAll` (full 2D tile), `TileHorzTop`, `TileHorzBottom`, `TileVertLeft`, `TileVertRight`.
   - Scaling: `Total` (stretch to fill exact box), `Zoom` (aspect-preserving cover/contain centered).
   - Anchored 9-point placement (natural size clipped to box): `Center`, `CenterTop`, `CenterBottom`, `LeftCenter`, `LeftTop`, `LeftBottom`, `RightCenter`, `RightTop`, `RightBottom`.
   - Image Effects: `RealPic` (original), `GrayScale`, `BlackWhite`, `Pattern8x8`, plus `brightness` (`-100..100`), `contrast` (`-100..100`), `alpha` (`0..255`), and Hancom watermark preset detection (`RealPic` + display brightness `+70` + display contrast `-50`).

---

## 4. Pagination & Page Furniture (`pagination`)

### 4.1 Multi-Column Flow (`ColDef`)

Each section (or mid-section `ColDef` control) defines column layout:
- **Column Geometry**: Support `count >= 1`, `same_width = true` (equal widths `(content_w - gap * (count - 1)) / count`) AND `same_width = false` (explicit per-column `(width, gap)` array). Support column direction (`LeftToRight`, `RightToLeft`, `Facing`).
- **Column Types**:
  - **`Newspaper` (`일반 다단`)**: Fill column 0 to `content_bottom`, then flow to column 1, etc.; advance to next page after last column.
  - **`BalancedNewspaper` (`배분 다단`)**: When a mid-page column section ends (before a new `ColDef` or end of section), iteratively binary-search the minimum band height $H_{\text{bal}}$ such that all paragraphs/blocks in the multi-column range distribute evenly across the $N$ columns without overflowing `content_bottom`.
  - **`Parallel` (`평행 다단`)**: Columns stay horizontally synchronized row-by-row; a `ColumnBreak` advances to the sibling column at the same baseline band, and completing the last column starts a new synchronized band below the tallest column.
- **Column Separator Rules**: Draw vertical lines centered inside each inter-column gap spanning from the column band's top Y to its bottom Y (not blindly the full page height in mid-page column bands), using the configured `BorderLineKind`, stroke width, and color.

### 4.2 Footnotes & Endnotes

#### Footnote Auto-Flow & Convergence
1. Footnote references (`FootnoteObject { is_endnote: false }`) appear inline inside body or table paragraphs and render a formatted superscript/inline callout marker (`NoteMarker`).
2. **Dynamic Budget Convergence**: Placing a paragraph line containing footnote reference(s) adds the measured height of those footnotes (plus separator height and vertical gap if this is the first footnote on the page) to the bottom footnote reservation zone, reducing the body's effective `content_bottom` on the current page.
   - If the referencing line now crosses the reduced `content_bottom`, push that line AND its newly referenced footnote(s) together to the next page (avoiding orphaned references on page $k$ with note text on page $k+1$).
3. **Long Footnote Continuation**: If a single footnote's paragraphs exceed the remaining space on its anchor page (even after placing its host line), split the footnote cleanly between lines across pages, emitting a continuation separator rule on the continuation page.
4. **Placement Modes**:
   - `EachColumn`: Footnotes render at the bottom of the specific column containing their reference.
   - `MergedColumn`: Footnotes span the full page content width across all columns at the bottom of the page.
   - `RightMostColumn`: Footnotes collect into the rightmost column bottom.
5. **Separator Rules**: Configurable line length (fixed HWPUNIT, percentage of column width, or full width), line style, thickness, color, `above_line_spacing`, `below_line_spacing`, and `between_notes_spacing`.
6. **Numbering & Restart**: Support all Hancom numbering formats (Arabic `1, 2, 3`, Circled `①②③`, Roman `I/i`, Latin `A/a`, Hangul Ganada `가나다`, Hangul Jamo `ㄱㄴㄷ`, Ideographs `一二三`, custom symbol cycle), prefix/suffix strings (e.g., `1)`), superscript toggle, and restart rules (`Continuous`, `RestartEachSection`, `RestartEachPage`).

#### Endnotes (`is_endnote: true`)
- Collect endnotes in document order and flush them either at the end of each section (`EndOfSection`) or after the final section (`EndOfDocument`), separated by the `EndnoteShape` separator line and formatted using full paragraph/table layout (not plain text concatenation).

### 4.3 Headers, Footers, Master Pages & Page Hiding

- **Headers & Footers**:
  - Resolve active header/footer per page by `ApplyPageTarget` (`Both`, `Even`, `Odd`), with specific `Even`/`Odd` definitions overriding `Both`.
  - Headers render anchored at `margins.top` downward; footers render anchored upward from `page_height - margins.bottom` (or top-down from `content_bottom + gap` while ensuring footers never clip off the physical paper bottom).
  - Full rich content MUST be supported inside headers and footers (tables, pictures, shapes, equations, auto page numbers, tabs).
- **Master Pages (`바탕쪽`)**:
  - Resolve by `ApplyPageTarget` (`Both`, `Even`, `Odd`) and `overlap` policy (combine with or replace previous section's master page).
  - **Replay Plane Contract**: Master page objects default to `ReplayPlane::BehindText` (capping their own internal `text_wrap` so master-page objects never obscure body text and never generate body exclusion zones). When `master_front` (`pageFront` / "send master page to front on print") is enabled, route master-page objects to `ReplayPlane::InFrontOfText`.
- **Page Hiding (`PageHiding`)**: Per-page suppression flags independently hiding any subset of: `hide_header`, `hide_footer`, `hide_master_page`, `hide_border`, `hide_fill`, and `hide_page_num` (commonly used on cover/title pages).

### 4.4 Page Border-Fills, Backgrounds, Watermarks & Line Numbering

- **Page Border-Fill**: Each section defines up to three `PageBorderFill` records (`Both`, `Even`, `Odd`) specifying:
  - `border_fill_id` (supporting all 15+ border styles, solid/gradient/hatch/image fills).
  - `text_border` (`Paper` vs `Content` reference box), `header_inside`, `footer_inside`, four edge offsets (`left`, `right`, `top`, `bottom`), and `fill_area` (`Paper`, `Page`, `Border`).
  - Painted in `ReplayPlane::Background` above the white sheet base and below master pages and body content.
- **Watermarks**:
  - Image watermarks: Render in `ReplayPlane::Background` (or `BehindText` per document flag) with Hancom washout tone curve (lifted brightness, reduced contrast/saturation, alpha compositing) so body text remains legible.
  - Text watermarks: Rotated semi-transparent text centered across the page.
- **Line Numbering (`LineNumberShape`)**:
  - When enabled (`restart_type != None`), number body text lines sequentially (`Continuous`, `RestartPage`, or `RestartSection`), printing a right-aligned line number every `count_by` lines at `distance` to the left of the column margin, starting from `start_number`.

### 4.5 Auto-Numbers, Dynamic Fields, Comments, Memos & Track Changes

- **Auto-Numbering (`AutoNum`, `NewNum`, `PageNumPos`)**:
  - Maintain independent counters for `Page`, `TotalPage` (resolved in a 2-pass pagination finalize sweep), `Footnote`, `Endnote`, `Picture`, `Table`, `Equation`.
  - Honor `NewNum` controls to reset any counter mid-document (including odd/even page-number parity adjustments).
  - Render `PageNumPos` at any of the 10 Hancom positions (`None`, `TopLeft`, `TopCenter`, `TopRight`, `BottomLeft`, `BottomCenter`, `BottomRight`, `OutsideTop`, `OutsideBottom`, `InsideTop`, `InsideBottom`) with optional `side_char` decorators (e.g., `- 1 -`) and formatted numeral style, suppressed when `PageHiding.hide_page_num` is active.
- **Dynamic Fields (`FieldControl`)**:
  - `ClickHere`: Under `RenderProfile::Screen`, display guide prompt text in muted/italic hint style when unmodified; under `RenderProfile::Print`, suppress unmodified guide prompts cleanly so blank templates print clean.
  - `Hyperlink` & `Bookmark`: Emit interactive link regions / named destinations into Paint IR for SVG/PDF/HTML5 backends.
  - `Date` / `Time` / `Summary` / `CrossRef` / `Formula`: Resolve cached or evaluated display text seamlessly in inline flow.
- **Hidden Comments (`숨은 설명`)**: Suppressed in `Print` mode; optionally displayed as a compact inline indicator marker in `Screen` mode when control codes are toggled on.
- **Memos (`메모`)**:
  - In `Screen` / markup mode: highlight the anchored text range with the memo author's tint, draw a thin dashed connector line to a right-margin callout card displaying author, timestamp, and rich memo paragraphs, stacking cards vertically to avoid overlap.
  - In `Print` mode (unless markup printing is enabled): suppress margin callout cards so body pagination matches print output.
- **Track Changes (`변경 내용 추적`)**:
  - Support three view modes: `Final` (accept insertions visually, hide deletions), `Original` (hide insertions, show deletions normally), and `Markup` (render insertions with author-colored underline, deletions with author-colored strikethrough, and vertical change bars in the page margin beside modified lines).

---

## 5. Equations & Drawing Shapes (`equation`, `shape`)

### 5.1 Complete Hancom Equation Script (v6.0) Specification

#### Pipeline & Dispatch Precedence
An equation script string MUST pass through:
1. **Tokenizer**: Recognizes braced groups `{ ... }`, quoted literal strings `"..."`, script operators (`^`, `_`), row/column separators (`#`, `&`), spaces (`~` normal, `` ` `` thin), LaTeX backslash-prefixed commands (`\frac`, `\alpha`), bare Hancom keywords (case-insensitive except where case distinguishes glyphs, e.g., `Gamma` vs `gamma`, `Lim` vs `lim`), numbers, single-letter variables, and operators. Enforces a recursion/nesting depth guard (e.g., max depth 64) to prevent stack overflow on malicious input.
2. **Command Classification Precedence (Authoritative Order)**:
   1. Infix structural keywords (`OVER`, `ATOP`) — bound by expression precedence, discarded if orphaned.
   2. LaTeX compatibility fractions & text/spacing (`FRAC`, `DFRAC`, `TFRAC`, `TEXT`, `OPERATORNAME`, `PHANTOM`, `HPHANTOM`, `VPHANTOM`, `QUAD`, `QQUAD`, `THINSPACE`, `MEDSPACE`, `THICKSPACE`, `NEGSPACE`, `ENSPACE`, `OVERSET`, `STACKREL`, `UNDERSET`, `BEGIN`/`END` environments).
   3. Radicals (`SQRT`, `ROOT ... OF ...`).
   4. Integrals with inline/nolimits scripts (`INT`, `INTEGRAL`, `SMALLINT`, `DINT`, `TINT`, `OINT`, `SMALLOINT`, `ODINT`, `OTINT`) — matched BEFORE general big operators so limits attach as side scripts unless explicit `FROM`/`TO` or display limits are specified.
   5. Small operators (`SMALLPROD`).
   6. Big operators with above/below limits (`SUM`, `PROD`, `COPROD`, `BIGCUP`, `BIGCAP`, `BIGOPLUS`, `BIGOTIMES`, `BIGVEE`, `BIGWEDGE`, `BIGSQCUP`, `UNION`, `INTER`).
   7. Limit operator (`lim` / `Lim`, preserving case).
   8. Structured layouts: Matrices (`MATRIX`, `PMATRIX`, `BMATRIX`, `DMATRIX`), `CASES`, `EQALIGN`, vertical stacks (`PILE`, `LPILE`, `RPILE`, `COL`, `LCOL`, `RCOL`), stretchable delimiters (`LEFT` ... `RIGHT`), `REL` / `BUILDREL`, `LONGDIV`, `LADDER` / `SLADDER`, `BENZENE`, `BIGG`, `CHOOSE` / `BINOM`, `COLOR`, left scripts (`LSUB`, `LSUP`), script aliases (`SUP`, `SUB`).
   9. Fallback cascade: Decorations → Font styles → Named math symbols → Roman function names → Literal italic/roman text.

#### Complete Keyword & Feature Catalog (85+ Commands by Category)
- **Fractions & Stacked Constructs**:
  - `a OVER b`, `FRAC{a}{b}`, `DFRAC{a}{b}`, `TFRAC{a}{b}`: Numerator centered above horizontal vinculum bar centered on the math axis; denominator below.
  - `a ATOP b`: Vertical stack without fraction bar.
  - `a CHOOSE b`, `BINOM{a}{b}`: Binomial coefficient wrapped in stretched parentheses with dedicated row frame metrics.
  - `OVERSET{top}{base}`, `STACKREL{top}{base}`, `UNDERSET{bot}{base}`, `REL arrow {over} {under}`, `BUILDREL arrow {over}`: Stacked annotations over/under operators or extensible arrows.
- **Radicals & Arithmetic Structures**:
  - `SQRT {body}`, `SQRT {idx} OF {body}`, `ROOT {idx} OF {body}`: Vector radical surd sign + horizontal vinculum overbar sized to body height/width, with optional index tucked above the radical hook.
  - `LONGDIV {divisor}{quotient}{dividend}`: Classic long-division bracket with quotient above bar and divisor to the left.
  - `LADDER {rows...}`, `SLADDER {rows...}`: Division ladder / synthetic division grid with L-shaped divisor borders and optional remainder column.
  - `BENZENE`: Hexagonal aromatic ring schematic (with optional substituent positions).
- **Scripts, Big Operators & Integrals**:
  - Post-scripts: `base ^ sup`, `base _ sub`, `base _ sub ^ sup`, plus keyword forms `SUP`, `SUB`, `FROM`, `TO`.
  - Pre-scripts: `base LSUB {sub}`, `base LSUP {sup}` (attaching right-aligned subscripts/superscripts to the left of the base atom, e.g., isotopes or combinatorial prefixes).
  - Big operators scale to ~1.35–1.5× base font size; `FROM`/`TO` or `SUM`/`PROD` scripts place centered below/above the operator in display style, while integrals place slanted side scripts.
- **Matrices, Cases, Alignments & Piles**:
  - `MATRIX` (plain), `PMATRIX` `( )`, `BMATRIX` `[ ]`, `DMATRIX` `| |`: Rows separated by `#`, columns separated by `&`; column widths synchronized across all rows, row heights synchronized across all columns, vertically centered on math axis.
  - `CASES { row1 # row2 ... }`: Left stretchable curly brace `{` enclosing left-aligned rows (supporting `&` condition column alignment).
  - `EQALIGN { lhs1 & rhs1 # lhs2 & rhs2 ... }`: Right-aligns left column and left-aligns right column at the `&` alignment tab.
  - `PILE` / `COL` (centered), `LPILE` / `LCOL` (left), `RPILE` / `RCOL` (right): Vertical column stacking without brackets.
- **Stretchable Delimiters**:
  - `LEFT d1 ... RIGHT d2` supporting `(`, `)`, `[`, `]`, `{`/`LBRACE`, `}`/`RBRACE`, `|`/`VERT`, `||`/`DVERT`, `<`/`LANGLE`, `>`/`RANGLE`, `LFLOOR`/`RFLOOR`, `LCEIL`/`RCEIL`, and `.` (invisible matching delimiter).
  - Delimiters scale vertically to cover `max(body_ascent_above_axis, body_descent_below_axis) * 2` symmetrically around the math axis using crisp vector Bezier/arc geometry (not distorted stretched bitmap fonts).
- **Decorations & Accents (All 16)**:
  - `HAT` (`^`), `CHECK` (`ˇ`), `TILDE` (`~`), `ACUTE` (`´`), `GRAVE` (`` ` ``), `DOT` (`˙`), `DDOT` (`¨`), `BAR` (`¯`), `VEC` (`→`), `DYAD` (`↔`), `UNDER` (`_`), `ARCH` (`⌢`), `BOX` (enclosing rectangle), `UNDERLINE`, `OVERLINE`, `STRIKETHROUGH` (diagonal/horizontal cancel slash). Wide accents (`BAR`, `VEC`, `DYAD`, `OVERLINE`, `UNDERLINE`, `ARCH`, `TILDE`, `HAT` over multi-char expressions) MUST stretch horizontally to match the operand width.
- **Font Styles (All 8) & Color**:
  - `RM` / `\mathrm` (upright Roman), `IT` / `\mathit` (math italic), `BOLD` / `\mathbf` (bold), `\mathbb` (Blackboard bold), `\mathcal` (Calligraphic), `\mathfrak` (Fraktur), `\mathsf` (Sans-serif), `\mathtt` (Monospace), plus `SCALE{pct}` and `COLOR{R,G,B}{body}` (named colors like `RED`/`BLUE`/`GREEN` or RGB triples).
- **Standard Symbol & Function Catalogs**:
  - Greek lowercase (24 + variants `varepsilon`, `vartheta`, `varpi`, `varrho`, `varsigma`, `varphi`) and Greek uppercase (11 distinct + standard Latin-homoglyph capitals).
  - Binary & arithmetic operators (`+-`/`pm`, `-+`/`mp`, `times`, `div`, `cdot`, `ast`, `star`, `circ`, `bullet`, `oplus`, `ominus`, `otimes`, `oslash`, `odot`, `dagger`, `ddagger`).
  - Relational operators (`!=`/`neq`, `<=`/`leq`, `>=`/`geq`, `approx`, `equiv`, `sim`, `simeq`, `cong`, `propto`, `ll`, `gg`, `prec`, `succ`, `perp`, `parallel`, `mid`, `models`, `vdash`, `dashv`, plus negated variants via `NOT`).
  - Set theory & logic (`in`, `notin`, `ni`, `subset`, `supset`, `subseteq`, `supseteq`, `cup`, `cap`, `setminus`, `emptyset`/`varnothing`, `forall`, `exists`, `nexists`, `neg`/`lnot`, `land`/`wedge`, `lor`/`vee`, `therefore`, `because`).
  - Arrows (`->`/`rightarrow`, `<-`/`leftarrow`, `<->`/`leftrightarrow`, `=>`/`Rightarrow`, `<=`/`Leftarrow`, `<=>`/`Leftrightarrow`, `uparrow`, `downarrow`, `updownarrow`, `mapsto`, `nearrow`, `searrow`, `swarrow`, `nwarrow`, `hookleftarrow`, `hookrightarrow`).
  - Calculus, geometry & misc (`inf`/`infty`, `partial`, `nabla`, `aleph`, `hbar`, `ell`, `wp`, `Re`, `Im`, `angle`, `measuredangle`, `triangle`, `square`, `diamond`, `degree`/`deg`, `prime`, `cdots`, `ldots`, `vdots`, `ddots`, `cdots`).
  - Roman standard functions (`sin`, `cos`, `tan`, `cot`, `sec`, `csc`, `arcsin`, `arccos`, `arctan`, `sinh`, `cosh`, `tanh`, `coth`, `log`, `ln`, `lg`, `exp`, `det`, `dim`, `gcd`, `hom`, `ker`, `arg`, `deg`, `max`, `min`, `sup`, `inf`, `Pr`, `mod`).
  - Hancom Equation PUA mapping (e.g., private-use vertical bar & legacy math glyphs mapped cleanly to standard Unicode equivalents).
- **Layout Box Metrics**: Every `EqNode` lays out to `{ width, height, baseline, ops }` with exact math-axis centering (`axis_y = baseline - 0.30 * font_size`), script size cascade (`level 0: 100%`, `level 1: 70%`, `level 2+: 55%`), and inline baseline alignment with surrounding text runs.

### 5.2 Complete Drawing Shapes Catalog

All drawing objects share common shape properties: bounding/current size, local-to-parent transform matrices (translation, rotation angle + pivot center, horizontal/vertical flip, scale/shear), line info (color, width, style, cap `Round`/`Flat`, outline alignment, alpha, head/tail arrow specs), fill info (solid/gradient/hatch/image), shadow info (type, color, X/Y offset, alpha), and optional internal `TextBox` (`drawText` with margins, vertical align, editable flag, and rich paragraphs).

1. **`Line`**: Start `(x1, y1)` and end `(x2, y2)` points (honoring `is_reverse_hv` diagonal orientation), stroke pattern, and optional start/end arrowheads.
2. **`Rectangle`**: Four corner vertices (preserving rotated/sheared quads when serialized as 4 points) and `ratio` (`0..50%` corner rounding radius computed as `min(w, h) * ratio / 100`, with `ratio == 50` producing full pill/capsule ends).
3. **`Ellipse`**: Axis-aligned or transformed ellipse, plus optional `interval_dirty` / `has_arc_property` supporting `Arc`, `Pie`, and `Chord` wedge modes defined by center, axis1, axis2, start point, and end point.
4. **`Arc`**: Dedicated arc control (`ArcType::Normal`, `Pie`, `Chord`) with center, two orthogonal axis endpoints, and radial start/end vectors.
5. **`Polygon`**: Arbitrary closed vertex sequence `[P_0, ..., P_{n-1}]` rendered as a closed path with fill + stroke.
6. **`Curve`**: Piecewise path combining straight line segments (`SegmentType::Line`) and cubic Bezier segments (`SegmentType::Curve` consuming 3 control/endpoint vertices per curve segment), optionally closed.
7. **`ConnectLine`**: Connector between shapes supporting `Straight` (no arrows / arrow / both), `Bent` (orthogonal 2-, 3-, 4-, or 5-segment elbows routed via explicit control points), and `Curved` (smooth spline through control points), preserving `start_subject` and `end_subject` shape bindings.
8. **`Container` (Group)**:
   - Holds an ordered child list of arbitrary shapes (including nested containers, pictures, and tables).
   - Composes each child's local coordinate space through the container's scaling (`cur_size / org_size`), rotation matrix, flip flags, and translation into page coordinates via hierarchical `LayerNode` transforms.
   - Paints children in z-order inside the container's single replay plane slot.
9. **Arrowheads & Tail-Caps**:
   - Ten canonical marker shapes: `Normal` (none), `Arrow` (filled triangle), `Spear` (open V-barb), `ConcaveArrow` (notched dart), `EmptyDiamond`, `EmptyCircle`, `EmptyBox`, `FilledDiamond`, `FilledCircle`, `FilledBox`.
   - Nine size presets combining width (`Small`/`Medium`/`Large`) × length (`Small`/`Medium`/`Large`), scaled proportionally to stroke width.
   - **Line-End Trimming**: Shorten the main line/curve endpoint slightly inward along the tangent vector whenever a pointed filled arrowhead is attached so thick stroke endcaps never protrude beyond the sharp arrowhead apex.
10. **`TextArt` (WordArt)**:
    - Properties: `text`, `font_name`, `font_style`, `font_type`, `shape_type` (warp envelope presets: straight, arch up/down, circle, wave, slant, chevron, fade, triangle, etc.), `line_spacing`, `char_spacing`, `align`, `shadow`, stroke & fill.
    - Rendering: Extract vector glyph outlines from the resolved font, normalize to unit bounding box `[0,1]×[0,1]`, apply the selected warp coordinate mapping `(u, v) → (x', y')` to every path control point, and paint with the shape's fill, outline stroke, and shadow.

### 5.3 Form Objects (`FormObject`)

Support classic Hancom interactive form controls with uniform backend-agnostic appearance geometry (`FormAppearance` + vector `FormPrimitive`s + `FormLabel`):
1. **`PushButton`**: 2-pixel 3D raised bevel frame (light top-left, dark bottom-right), neutral face fill, centered caption text.
2. **`CheckBox`**: 13×13 (scaled by `dpi / 96`) sunken 3D bevel box with white interior (independent of outer `opaque_background`), checkmark polyline when checked (or gray filled square when indeterminate), label positioned to the right with vertical baseline centering.
3. **`RadioButton`**: Circular 3D sunken ring with white interior, centered filled circular dot when selected, label to the right.
4. **`ComboBox`**: Sunken 3D bevel edit area displaying selected item text + right-aligned raised square dropdown button containing a downward-pointing filled triangle.
5. **`EditBox`**: Sunken 3D bevel white text field displaying single-line or multi-line text clipped to the inner padding rect (masking characters when `password` flag is set).
6. **`ListBox`**: Sunken 3D bevel container rendering visible list rows clipped to bounds, highlighting selected item(s), with optional right-edge vertical scrollbar chrome.
7. **`ScrollBar`**: Track trough + raised start/end arrow buttons + proportional thumb bar (horizontal or vertical orientation determined by aspect/property flag).

Typography for all form controls resolves `FollowContext` (inherit surrounding paragraph's `CharShape`) vs explicit `CharShapeID`, honors `DrawFrame` (`BorderType != 0`) and `BackStyle` (`Transparent` vs `Opaque`), and produces identical pixel geometry across SVG, PNG, PDF, and Canvas2D.

---

## 6. Paint IR & Output Backends (`paint`, `render_backend`)

### 6.1 Complete Paint IR Taxonomy (`PageLayerTree`)

Upgrade `PageLayerTree` from a flat 4-plane op list to a structured, deterministic scene graph:

#### Page Container Schema
- `schema_version`: Semantic schema version (incremented additively when hierarchical containers are introduced, preserving backwards-compatible JSON serialization for v1 consumers where feasible).
- `revision`: Document revision stamp for O(1) cache invalidation.
- `page_index`: 0-based page index.
- `width_px`, `height_px`: Physical page dimensions at canonical 96 DPI CSS/layout coordinates.
- `profile`: `RenderProfile::Screen` | `RenderProfile::Print`.
- `root`: Hierarchical `LayerNode` tree partitioned at top level into the four canonical replay planes (`Background`, `BehindText`, `Body`, `InFrontOfText`) ordered strictly back-to-front.
- `resources`: `ResourceArena` deduplicating shared binary image payloads (`ImageResourceId`), reusable SVG fragments (`SvgResourceId`), and embedded font references (`FontResourceId`) across operations and pages.
- `text_sources`: `TextSourceTable` mapping each `TextSourceId` to its logical UTF-8 text, UTF-8/UTF-16 byte/code-unit ranges, stable source address `(section, para, run, cell_path)`, and semantic annotations (`FieldMarker`, `ParagraphEnd`, `LineBreakEnd`).
- `outlines` / `links` / `destinations`: Document-level bookmark outline tree, page-scoped hyperlink rectangles (`URI` or internal `NamedDestination`), and bookmark anchor targets.

#### Hierarchical `LayerNode` Kinds
1. **`Group`**: `{ transform: Option<Affine2x3>, opacity: f32, blend_mode: BlendMode, z_order: i32, stable_index: u32, editor_only: bool, children: Vec<LayerNode> }`.
   - `BlendMode`: `Normal`, `Multiply`, `Screen`, `Overlay`, `Darken`, `Lighten`, `ColorDodge`, `ColorBurn`, `HardLight`, `SoftLight`, `Difference`, `Exclusion`.
2. **`ClipRect`**: `{ rect: RectPx, child: Box<LayerNode> }` (under `RenderProfile::Print` raster replay, snaps clip rects outward to integer device pixels so hairline table borders at clip boundaries are never clipped off).
3. **`ClipPath`**: `{ cmds: Vec<PathCmd>, fill_rule: FillRule (NonZero | EvenOdd), child: Box<LayerNode> }`.
4. **`Leaf`**: `{ ops: Vec<PaintOp> }`.

#### Complete Leaf `PaintOp` Taxonomy
1. **`PageBackground`**: `{ rect, fill: FillSpec }` (solid, gradient, hatch, or tiled/stretched/watermark image).
2. **`FillRect`**: `{ rect, color: ColorRgba }`.
3. **`FillGradient`**: `{ rect_or_path, kind: GradientKind (Linear | Radial | Conical | Square), angle_deg, center: (f64, f64), steps: u16, stops: Vec<(f64, ColorRgba)> }`.
4. **`FillHatch`**: `{ rect_or_path, style: HatchStyle, fg: ColorRgba, bg: Option<ColorRgba>, pitch_px: f64 }`.
5. **`StrokeLine`**: `{ x1, y1, x2, y2, stroke: StrokeSpec }` where `StrokeSpec` carries `{ width, color, dash_array, dash_offset, cap (Butt | Round | Square), join (Miter | Round | Bevel), miter_limit, border_kind }`.
6. **`DrawEllipse`**: `{ cx, cy, rx, ry, fill: Option<FillSpec>, stroke: Option<StrokeSpec> }`.
7. **`FillPath`**: `{ cmds: Vec<PathCmd>, fill_rule: FillRule, fill: FillSpec }` (supporting `MoveTo`, `LineTo`, `QuadTo`, `CurveTo`, `Close`).
8. **`StrokePath`**: `{ cmds: Vec<PathCmd>, stroke: StrokeSpec }`.
9. **`DrawImage`**: `{ dest_rect, resource_id: ImageResourceId, source_crop: Option<RectPx>, alpha: f32, blend_mode: BlendMode, soft_mask: Option<ImageResourceId>, effect: ImageEffectSpec, sampling: SamplingHint }`.
10. **`TextRun`**: `{ bbox, baseline_y, text, font_family, font_size_px, style_flags, color, ratio_pct, spacing_pct, layout_positions: Option<Vec<f64>>, source_span: Option<TextSourceSpan>, transform: Option<Affine2x3> }`.
11. **`GlyphRun`**: `{ bbox, font_resource_id, font_size_px, color, glyphs: Vec<(GlyphId, x, y)>, transform: Option<Affine2x3>, source_span }`.
12. **`GlyphOutline`**: `{ bbox, color, stroke: Option<StrokeSpec>, cmds: Vec<PathCmd>, transform: Option<Affine2x3>, source_span }`.
13. **`CharOverlap`**: `{ bbox, chars: Vec<TextRun>, border: Option<OverlapBorder> }`.
14. **`TabLeader`**: `{ x1, x2, baseline_y, kind: BorderLineKind, color, font_size_px }`.
15. **`TextDecoration`**: `{ bbox, kind: Underline | Strikethrough | EmphasisMark, style, color, stroke_width, paint_geometry }`.
16. **`TextControlMark`**: `{ bbox, mark_kind (ParaEnd | LineBreak | Space | Tab | Field), color }` (strictly `editor_only = true`, suppressed under `RenderProfile::Print`).
17. **`Hyperlink` / `BookmarkAnchor`**: `{ rect, target: Uri(String) | Internal(String) }` (metadata-only interactive annotation op).
18. **`DebugBox`**: `{ rect, label, kind }` (emitted only when debug overlay is enabled).

#### `BackendCapabilities` Query Contract
Every output backend MUST declare a self-consistent `BackendCapabilities` struct (`name`, `vector_text`, `embedded_fonts`, `gradients`, `clipping`, `images`, `raster_only`, `multi_page`, `deterministic`) with invariant `!(raster_only && vector_text)` so callers query capabilities rather than branching on concrete backend types.

### 6.2 Output Backend Functional Requirements

#### 1. Layered SVG Backend (`svg`)
- Emit deterministic XML with fixed float formatting (no locale variance, no `-0.0`, no `NaN`/`Infinity`).
- Structure output into explicit `<g data-plane="background|behind-text|body|in-front-of-text">` layers.
- Deduplicate `<clipPath>`, `<linearGradient>`, `<radialGradient>`, `<pattern>` (hatches & tiled image fills), and raster `<image>` definitions inside `<defs>` with stable sequential IDs.
- Emulate `Conical` and `Square` gradients via pre-rendered high-resolution raster data-URI or multi-wedge vector approximation inside `<defs>` since SVG 1.1 lacks native conical/box gradients.
- Support three font/text emission modes:
  - System/CSS font references with exact per-glyph `x` positioning when needed.
  - Embedded subsetted WOFF2/TTF `@font-face` blocks (`FontEmbedMode`) for self-contained viewing.
  - Vector `--text-as-paths` using `GlyphOutline` paths for zero-font-dependency pixel fidelity.
- Wrap `Hyperlink` regions in `<a href="..." target="_blank" rel="noopener">` (sanitizing `javascript:`/`vbscript:` schemes).

#### 2. Pure-Rust `tiny-skia` PNG Backend (`png`)
- Pure Rust, zero C/C++ FFI, identical output on Linux/macOS/Windows/WASM.
- Accept arbitrary DPI (`72..600`, default `96` or `120`), enforcing configurable max pixel-dimension and memory-budget caps against decompression/canvas bombs.
- Maintain a stack of clip masks (`tiny_skia::Mask`) supporting nested intersections of both `ClipRect` (snapped outward under `Print` profile) and arbitrary `ClipPath` (even-odd / non-zero).
- Implement full paint shaders: solid color with alpha, linear gradient, radial gradient, conical/square procedural pixel shaders, 6 hatch pattern tiles, and image fills with bilinear/bicubic downsampling (or mipmap/anisotropic filtering for sharp downscaled screenshots).
- Apply `ImageEffectSpec` (grayscale, black/white threshold, brightness/contrast, watermark washout tone matrix, alpha blending, soft masks) before compositing.
- Decode embedded PNG, JPEG, BMP, GIF, TIFF, PCX, WMF, EMF, and inline SVG payloads cleanly; never panic on corrupt image bytes (emit bounded fallback or skip gracefully).
- Rasterize text via cached `GlyphOutline` paths (with synthetic bold/italic transforms, outline stroke mode, shadow passes, and subpixel-accurate glyph placement).

#### 3. Deterministic PDF Backend (`pdf`, ISO 32000-1)
- **Byte-Reproducibility Invariant**: Repeated exports of the same document MUST produce bit-for-bit identical PDF bytes (deterministic object ID allocation, sorted dictionary keys, fixed or omitted `/CreationDate`/`/ModDate`, deterministic `/ID` hash derived from content).
- **Document Structure & Navigation**:
  - Multi-page `/Pages` tree with per-page `/MediaBox` (respecting mixed portrait/landscape sections!).
  - Hierarchical `/Outlines` bookmark tree generated from document outline-level paragraphs (`HeadingKind::Outline`), automatically reparenting orphaned deeper headings when intermediate pages are omitted.
  - Per-page `/Annots` array emitting `/Subtype /Link` annotations for external URIs (`/A << /S /URI /URI (...) >>`) and internal bookmarks (`/Dest [pageRef /XYZ x y null]`), plus `/Names /Dests` name tree.
- **Vector Paths, Strokes & Clipping**:
  - Emit native PDF path operators (`m`, `l`, `c`, `h`, `f`/`f*`, `S`, `B`/`B*`, `W`/`W*` + `n`) with Y-axis inversion (`pdf_y = page_h_pt - layout_y_pt`) and `q`/`Q` graphics state stack.
  - Support line width (`w`), dash array & phase (`d`), line cap (`J`), line join (`j`), miter limit (`M`), and `cm` affine matrices.
- **Transparency, Alpha & Soft Masks**:
  - Emit `/ExtGState` dictionaries with `/ca` (fill alpha), `/CA` (stroke alpha), and `/BM` (blend mode) whenever alpha < 1.0 or blend mode != `Normal`.
  - For RGBA images (PNG with alpha or image soft masks), split RGB pixel data and 8-bit grayscale alpha channel into a primary `/Image` XObject referencing a `/SMask` grayscale `/Image` XObject, both Flate-compressed.
- **Gradients & Hatches**:
  - Emit native PDF `/Shading` objects (`ShadingType 2` axial for linear gradients, `ShadingType 3` radial for radial gradients) backed by piecewise `/FunctionType 2`/`3` stitching functions for multi-stop gradients; use Type 4 Gouraud-shaded triangle meshes or high-DPI clipped XObjects for conical/square gradients.
  - Emit PDF `/Pattern` (`PatternType 1` tiling patterns) for the 6 hatch styles and tiled image fills.
- **Text & Fonts**:
  - Support two modes: (a) searchable vector text using embedded subsetted TrueType CIDFont Type2 + `/Identity-H` + `/ToUnicode` CMap (ensuring full Korean/CJK/Unicode copy-paste and search), and (b) `--text-as-paths` deterministic glyph outline emission.
  - Support optional PDF/UA structure tree (`/StructTreeRoot`, `/MarkInfo`) tagging headings (`H1`–`H6`), paragraphs (`P`), tables (`Table`/`TR`/`TH`/`TD`), and figures (`Figure` with `/Alt`).
- **Preflight Limits**: Enforce configurable bounds on max pages, max stream size, max decoded image pixels, and max XObjects to protect servers from adversarial documents.

#### 4. Semantic HTML5 Export (`html5`)
- **Semantic Flow Mode (Default for Accessibility & Web Publishing)**:
  - Emit valid HTML5 (`<!DOCTYPE html><html lang="ko">`) with semantic tags: `<article>`, `<section>`, `<header>`, `<footer>`, `<h1>..<h6>` (from outline levels), `<p>`, `<ol>`/`<ul>`/`<li>` (from numbering/bullet lists), `<table>` with `<thead>`/`<tbody>`/`<th/td colspan rowspan>`, `<figure>`/`<figcaption>`, `<ruby><rb>...<rt>...</ruby>` for dutmal, `<aside class="footnotes">` with bidirectional `#fn-N` / `#fnref-N` anchors, `<ins>`/`<del>` for track changes, `<a href>` for hyperlinks, and inline `<svg>` for equations, shapes, charts, and metafiles.
  - Generate clean, scoped CSS (preserving fonts, colors, margins, borders, table shading, text decorations, and vertical writing `writing-mode: vertical-rl`) with optional `include_css` toggle.
- **Fixed-Layout Page-Accurate Mode (Optional Viewer Parity)**:
  - Emit per-page `<div class="hwp-page" style="position:relative;width:...px;height:...px">` containers matching exact `PageLayerTree` coordinates with positioned `<header>`, `<footer>`, `<div class="column">`, `<div class="text-line">`, selectable positioned text spans, inline SVG vector layers, and optional editor paragraph/control marks (`¶`, `→`, `∨`).
- **Security**: Escape all text content and attribute values strictly against HTML/XSS injection, and validate hyperlink protocols (allowing `http`, `https`, `mailto`, `#fragment`; blocking `javascript:`, `data:text/html`).

---

## 7. Comprehensive Edge-Case Checklist

- [ ] **Zero-width / zero-height containers**: Paragraph width $\le 0$, empty table (`0` rows or `0` cols), zero-size picture/shape, or negative page margins MUST clamp safely and never divide by zero or enter infinite wrap loops.
- [ ] **Oversized unbreakable atoms**: A single Latin word, inline image, or equation wider than the column width MUST be placed on its own line (rather than pushing infinitely to new lines/pages).
- [ ] **Kinsoku pathological runs**: A line consisting entirely of 500 consecutive closing parentheses `)))...` MUST force a break at column width without infinite push-out loops.
- [ ] **Header repetition overflow**: A table with `repeat_header = true` whose header rows exceed `content_height` MUST disable header repetition on continuation pages to guarantee termination.
- [ ] **Deeply nested tables & containers**: Enforce recursion depth cap (e.g., 16 levels for nested tables, 32 levels for nested shape containers, 64 levels for equation AST) and fail gracefully.
- [ ] **Footnote oscillation loop**: When placing a footnote pushes its referencing line to the next page, verify that moving the line to an empty next page succeeds even if line + footnote exceeds `content_height` by triggering footnote continuation splitting instead of bouncing forever.
- [ ] **Mixed orientation sections**: A document switching from Portrait A4 in section 0 to Landscape A3 in section 1 MUST emit distinct per-page `/MediaBox` dimensions in PDF and distinct `viewBox` dimensions in SVG/PNG.
- [ ] **Empty & whitespace-only paragraphs**: Empty paragraphs MUST still occupy their resolved `line_height + space_before + space_after` (preserving vertical spacing) and emit editor-only `¶` markers in `Screen` mode.
- [ ] **Corrupt `LINE_SEG` vs edited paragraphs**: Detect out-of-bounds `text_start_pos`, non-monotonic `vpos`, or stale edit revisions and automatically discard `LINE_SEG` in favor of fresh reflow.
- [ ] **Non-finite floats (`NaN`, `±Inf`)**: Every affine matrix, bezier control point, gradient stop, and bounding box MUST reject or sanitize non-finite floating-point values before reaching any backend emitter.
- [ ] **Determinism across runs & platforms**: `HashMap` iteration order MUST NEVER leak into SVG IDs, PDF object numbering, resource tables, or float exclusion ordering (always use `BTreeMap` or insertion-ordered `Vec`).
- [ ] **Print vs Screen isolation**: Unmodified `ClickHere` guide text, `editor_only` control marks, `DebugBox` overlays, hidden comments, and non-printable memos MUST NEVER appear in `RenderProfile::Print` output.
