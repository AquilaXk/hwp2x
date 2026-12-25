# Clean-Room Specification: Document IR, Parsers & Lossless Serializers

> **Chinese-Wall Provenance & Scope**  
> This document is an independent, clean-room functional and behavioral specification for the `hwp2x` Document Intermediate Representation (`model`), multi-format parsers (`HWP 5.0`, `HWPX / KS X 6101`, `HWP 3.x`, `HML / HWPML 2.x`, `PDF 1.4–1.7`), and lossless round-trip serializers. It contains zero copied source code, lookup arrays, or comments from external implementations; all requirements are stated purely as architectural contracts, data schemas, binary/XML format rules, and edge-case checklists.

---

## 1. Architectural Principles & Module Boundaries

### 1.1 Format Detection & Ingestion Pipeline
Every parser entry point accepts raw bytes plus an optional `LoadOptions` context (optional decryption password, resource ceilings, strict vs. lenient container mode, and source-page selection for PDF). Format detection inspects magic bytes and bounded prefixes before dispatching:

1. **OLE2 / CFB (`D0 CF 11 E0 A1 B1 1A E1`)**: Read `FileHeader` stream; validate the 32-byte signature `"HWP Document File"`. Dispatch to HWP 5.0 parser.
2. **ZIP (`50 4B 03 04` or `50 4B 05 06`)**: Inspect `mimetype` (`application/hwp+zip`) or `Contents/content.hpf` / `version.xml`. Dispatch to HWPX parser.
3. **HWP 3.x Signature**: First 30 bytes start with `"HWP Document File V3.00"` (or `V2.x`/`V3.0x` magic followed by `0x1A` terminator). Dispatch to HWP 3.x parser.
4. **PDF (`%PDF-1.x` or `%PDF-2.0` within first 1024 bytes)**: Dispatch to PDF Importer.
5. **HML / HWPML 2.x**: After stripping optional UTF-8 BOM and bounded XML declaration/processing instructions (max 4 KiB scan window), root element is `<HWPML ...>` containing `<HEAD>` and `<BODY>`. Dispatch to HML parser.

### 1.2 Resource Budgets & Security Invariants
- All parsers must enforce caller-configurable byte, decompression-ratio, recursion-depth, and object-count ceilings (`LimitExceeded` error on breach).
- Raw-deflate and zlib decompression must stream through a bounded reader rather than allocating unbounded output vectors.
- Embedded scripts (`Scripts/DefaultJScript`, HML `<TAIL><SCRIPTCODE>`, PDF `/JavaScript`) are strictly non-executable opaque payloads preserved only for round-trip fidelity or stripped on sanitization.
- XML parsers must forbid external entity expansion (XXE) and DTD expansion bombs.

### 1.3 Lossless Round-Trip & Provenance Retention
To guarantee non-destructive editing and format round-trips:
- **Untouched-Stream Sealing**: Both `DocInfo` and each `Section` retain optional raw byte streams plus cryptographic digests (`model_digest`, `raw_digest`) and per-table record seals. If a document or section has not been semantically mutated, serializers may emit sealed unmodified records/streams verbatim while re-encoding only mutated records.
- **Unknown-Payload Retention**: Every major IR container (`Document`, `DocInfo`, `Section`, `SectionDef`, `Paragraph`, `Table`, `Cell`, `ShapeObject`, `Field`, `Control`) carries explicit extension slots for unrecognized records, trailing bytes, extra CFB streams, extra HWPX ZIP entries, and unrecognized XML elements/attributes.
- **Provenance Tracking (`SourceProvenance`)**: Records original format (`Hwp5`, `Hwpx`, `Hwp3`, `Hml`, `Pdf`), container lineage (e.g., HWP3 converted to HWP5, or HWP5 converted to HWPX), originating Hancom major version, and layout compatibility flags so downstream layout/serializers preserve format-specific quirks without polluting canonical IR fields.

---

## 2. Unified Document Intermediate Representation (`model`)

All dimensions use signed 32-bit `HwpUnit` (`1/7200 inch`, i.e., `1 pt = 100 HWPUNIT`, `1 mm ≈ 283.4646 HWPUNIT`). Colors use 32-bit `ColorRef` (`0x00BBGGRR` on the HWP5 binary wire, normalized to explicit `(r, g, b, a)` in IR).

### 2.1 Root Container & Document Metadata

| IR Type | Required Fields & Behavioral Semantics |
| :--- | :--- |
| **`Document`** | `format: DocumentFormat` (`Hwp5`, `Hwpx`, `Hwp3`, `Hml`, `Pdf`, `Synthetic`), `version: DocumentVersion` (`major, minor, build, revision`), `file_header: FileHeader`, `doc_properties: DocProperties`, `summary: DocumentSummary`, `doc_info: DocInfo`, `sections: Vec<Section>`, `preview: Option<Preview>`, `bin_data_content: Map<u16, BinDataContent>`, `extra_streams: Map<String, Vec<u8>>` (CFB extra streams such as `DocOptions/_LinkDoc`, `Scripts/*`), `hwpx_aux_entries: Map<String, Vec<u8>>` (unmodeled ZIP entries like `settings.xml`, `Chart/*.xml`), `provenance: SourceProvenance`, `unsupported_elements: Vec<String>`. |
| **`FileHeader`** | `version`, `flags: u32` (bit 0 compressed, bit 1 encrypted, bit 2 distribution, bit 3 script, bit 4 DRM, bit 5 XML template, bit 6 history, bit 7 digital signature, bit 8 cert encrypted, bit 9 signature reserve, bit 10 cert DRM, bit 11 CCL, bit 12 mobile, bit 13 privacy security, bit 14 track changes, bit 15 KOGL, bit 16 video control, bit 17 TOC field), `license_flags: u32`, `encrypt_version: u32`, `kogl_country: u8`, `raw_data: Option<Vec<u8>>`. |
| **`DocProperties`** | `section_count: u16`, `page_start_num: u16`, `footnote_start_num: u16`, `endnote_start_num: u16`, `picture_start_num: u16`, `table_start_num: u16`, `equation_start_num: u16`, `caret_list_id: u32`, `caret_para_id: u32`, `caret_char_pos: u32`, `raw_data: Option<Vec<u8>>`. |
| **`DocumentSummary`** | `title`, `subject`, `author`, `date`, `keywords`, `comments`, `last_saved_by`, `created`, `modified`, `revision`, `raw_ole_props: Option<Vec<u8>>`. |
| **`Preview`** | `text: Option<String>` (`PrvText` UTF-16LE), `image: Option<PreviewImage>` (`format: Png \| Bmp \| Gif \| Unknown`, `data: Vec<u8>` detected by magic bytes, not extension). |

### 2.2 `DocInfo` Registries (Style, Font, Fill, List & Tracking Tables)

| IR Type | Required Fields & Behavioral Semantics |
| :--- | :--- |
| **`DocInfo`** | `bin_data: Vec<BinDataItem>`, `fonts: [Vec<FaceName>; 7]` (indexed by 7 script buckets: `0=Hangul, 1=Latin, 2=Hanja, 3=Japanese, 4=Other, 5=Symbol, 6=User`), `border_fills: Vec<BorderFill>`, `char_shapes: Vec<CharShape>`, `tab_defs: Vec<TabDef>`, `numberings: Vec<NumberingDef>`, `bullets: Vec<BulletDef>`, `para_shapes: Vec<ParaShape>`, `styles: Vec<StyleDef>`, `memo_shapes: Vec<MemoShape>`, `track_changes: Vec<TrackChange>`, `track_change_authors: Vec<TrackChangeAuthor>`, `forbidden_chars: Option<ForbiddenChar>`, `compatible_document: Option<CompatibleDocument>`, `extra_records: Vec<RawRecord>`, `raw_stream: Option<Vec<u8>>`, `raw_provenance: Option<DocInfoSeal>`. |
| **`BinDataItem`** | `id: u16` (1-based index into `doc_info.bin_data`), `data_type: Link \| Embedding \| Storage`, `compression: Default \| Compress \| NoCompress`, `status: NotAccessed \| Success \| Error \| Ignored`, `abs_path: Option<String>`, `rel_path: Option<String>`, `storage_id: u16` (the `BINxxxx` storage index, which may differ from 1-based `id`), `extension: String`, `bytes: BinDataBytes` (loaded bytes or lazy deflated ZIP entry), `raw_data: Option<Vec<u8>>`. |
| **`FaceName`** | `name: String`, `font_type: Unknown \| TrueType \| Hft`, `alt_font_type: Option<FontType>`, `alt_name: Option<String>`, `panose: Option<Panose10>` (10-byte font classification: family, serif, weight, proportion, contrast, stroke variation, arm style, letterform, midline, x-height), `default_name: Option<String>`, `subst_font: Option<SubstFont>` (`face`, `font_type`, `is_embedded`, `bin_item_id_ref`), `is_embedded: bool`, `bin_item_id_ref: Option<String>`, `raw_data: Option<Vec<u8>>`. |
| **`BorderFill`** | `id: u16`, `attr: u16`, `three_d: bool`, `shadow: bool`, `slash_diagonal: DiagonalSpec` (shape, crooked, is_counter), `backslash_diagonal: DiagonalSpec`, `center_line: None \| Vertical \| Horizontal \| Cross`, `break_cell_separate_line: bool` (`attr` bit 10), `borders: [BorderEdge; 4]` (`Left, Right, Top, Bottom` — each with `line_type: BorderLineType` across all 18 variants `0..17`, `width: HwpUnit`, `color: ColorRef`), `diagonal_edge: BorderEdge` (reused as internal split-border line when `break_cell_separate_line` is set on a table's `BorderFill`), `fill: FillSpec` (`None \| Solid \| Image \| Gradient`, with `SolidFill { background_color, pattern_color, hatch_style: Option<HatchStyle> }` where `HatchStyle` is 0-indexed `0..5` and `None` = `-1`; `GradientFill { kind: Linear\|Radial\|Conical\|Square, angle, center_x, center_y, blur, step_center, colors: Vec<ColorRef>, positions: Vec<i32> }`; `ImageFill { mode: ImageFillMode (18 variants), brightness, contrast, effect, bin_data_id }`; plus per-fill `alpha: u8` where `0` = unset/opaque and `1..=254` = `alpha/255.0`), `raw_data: Option<Vec<u8>>`. |
| **`CharShape`** | `id: u16`, `font_ids: [u16; 7]`, `ratios: [u8; 7]` (horizontal scaling %, default `100`), `spacings: [i8; 7]` (char spacing %, `-50..50`, default `0`), `rel_sizes: [u8; 7]` (relative size %, default `100`), `char_offsets: [i8; 7]` (vertical offset %, `-100..100`, default `0`), `base_size: HwpUnit` (10pt = `1000`), `italic: bool`, `bold: bool`, `underline_pos: None \| Bottom \| Center \| Top`, `underline_shape: BorderLineType`, `underline_color: ColorRef`, `outline_type: OutlineType` (`None, Solid, Dot, Thick, Dash, DashDot, DashDotDot`), `shadow_type: ShadowType` (`None, Discontinuous, Continuous`), `shadow_offset_x: i8`, `shadow_offset_y: i8`, `shadow_color: ColorRef`, `emboss: bool`, `engrave: bool`, `superscript: bool`, `subscript: bool`, `strikeout_active: bool`, `strikeout_shape: BorderLineType` (must enforce fail-closed whitelist `<= 12`), `strikeout_color: ColorRef`, `sym_mark: SymMark` (emphasis dot above: `None, DotAbove, RingAbove, Caron, Tilde, DotAbove2, Colon`), `use_font_space: bool`, `use_kerning: bool`, `text_color: ColorRef`, `shade_color: Option<ColorRef>`, `border_fill_id: Option<u16>`, `raw_attr: u32`, `raw_data: Option<Vec<u8>>`. |
| **`TabDef`** | `id: u16`, `auto_tab_left: bool`, `auto_tab_right: bool`, `stops: Vec<TabStop>` (`position: HwpUnit`, `align: Left \| Right \| Center \| Decimal`, `leader: BorderLineType`), `raw_data: Option<Vec<u8>>`. |
| **`NumberingDef`** | `id: u16`, `start: u16`, `levels: [NumberingLevel; 10]` (levels 1–7 core + levels 8–10 extended; each has `align: Left\|Center\|Right`, `use_inst_width: bool`, `auto_indent: bool`, `text_offset_type: Percent\|HwpUnit`, `width_adjust: HwpUnit`, `text_distance: HwpUnit`, `char_shape_id: u32` where `0xFFFFFFFF` = inherit end-of-para shape, `num_format: NumberFormat`, `format_string: String` e.g. `"^1."`, `start_number: u32`), `raw_data: Option<Vec<u8>>`. |
| **`BulletDef`** | `id: u16`, `head: NumberingLevel` (alignment, width_adjust, text_distance, char_shape_id with `0xFFFFFFFF` bold-suppressed inheritance), `bullet_char: char`, `check_bullet_char: Option<char>`, `use_image: bool`, `image_fill: Option<ImageFill>`, `raw_data: Option<Vec<u8>>`. |
| **`ParaShape`** | `id: u16`, `alignment: Justify \| Left \| Right \| Center \| Distribute \| DistributeSpace`, `margin_left: HwpUnit`, `margin_right: HwpUnit`, `indent: HwpUnit` (positive = first-line, negative = hanging), `space_before: HwpUnit`, `space_after: HwpUnit`, `line_spacing_kind: Percent \| Fixed \| BetweenLines \| AtLeast`, `line_spacing_value: i32`, `tab_def_id: u16`, `border_fill_id: u16`, `border_spacing: Margins` (4-side inner border offset), `border_connect: bool`, `border_ignore_margin: bool`, `heading_kind: None \| Outline \| Number \| Bullet`, `heading_id: u16`, `heading_level: u8` (`0..9`), `widow_orphan: bool`, `keep_with_next: bool`, `keep_lines_together: bool`, `page_break_before: bool`, `break_latin_word: KeepWord \| Hyphenation \| BreakWord`, `break_non_latin_word: Word \| Char` (canonical IR: `Word` = 어절, `Char` = 글자), `condense: u8` (`0..75` %), `auto_space_kr_en: bool`, `auto_space_kr_num: bool`, `vertical_align: Baseline \| Top \| Center \| Bottom`, `font_line_height: bool`, `single_line: bool`, `snap_to_grid: bool`, `unit_provenance: Option<HwpUnitCharProvenance>`, `raw_attrs: (u32, u32, u32)`, `raw_data: Option<Vec<u8>>`. |
| **`StyleDef`** | `id: u16`, `local_name: String`, `english_name: String`, `kind: Para \| Char`, `next_style_id: u8`, `lang_id: i16`, `para_shape_id: u16`, `char_shape_id: u16`, `lock_form: bool`, `raw_data: Option<Vec<u8>>`. |
| **`MemoShape`** | `id: u16`, `width: HwpUnit`, `line_type: BorderLineType`, `line_width: HwpUnit`, `line_color: ColorRef`, `fill_color: ColorRef`, `active_color: ColorRef`, `memo_type: u32`. |
| **`TrackChange` & `TrackChangeAuthor`** | `TrackChange { id: u32, kind: Insert \| Delete \| Format, date: String, author_id: u32, hide: bool, char_shape_id: Option<u16>, para_shape_id: Option<u16> }`; `TrackChangeAuthor { id: u32, name: String, mark: bool, color: Option<ColorRef> }`. |
| **`ForbiddenChar`** | `leading_forbidden: String`, `following_forbidden: String`, `raw_data: Option<Vec<u8>>`. |
| **`CompatibleDocument`** | `target_program: HwpCurrent \| Hwp2010 \| MsWord \| Hwp2007`, `layout_compatibility: Vec<u8>` (raw bitfield flags controlling line/table/wrap compatibility quirks). |

### 2.3 Section, Page, Column, Note & Master Page Models

| IR Type | Required Fields & Behavioral Semantics |
| :--- | :--- |
| **`Section`** | `index: usize`, `section_def: SectionDef`, `paragraphs: Vec<Paragraph>`, `trailing_lists: Vec<RawRecord>`, `raw_stream: Option<Vec<u8>>`, `raw_provenance: Option<SectionSeal>`. |
| **`SectionDef`** | `flags: u32` (bit 0 `hide_header`, bit 1 `hide_footer`, bit 2 `hide_master_page` on first page, bit 3 `hide_border`, bit 4 `hide_fill`, bit 5 `hide_page_num`, bit 8 `first_page_border`, bit 9 `first_page_fill`, bit 16 `text_direction` vertical mode, bit 18 `hide_empty_line`, bit 20 `page_starts_on`, bit 31 sparse-odd master page marker), `column_spacing: HwpUnit`, `line_grid: HwpUnit`, `char_grid: HwpUnit`, `default_tab_spacing: HwpUnit`, `outline_numbering_id: u16`, `memo_shape_id: u16`, `start_numbers: { page, picture, table, equation }`, `page_def: PageDef`, `footnote_shape: FootnoteShape`, `endnote_shape: FootnoteShape`, `page_border_fills: [PageBorderFill; 3]` (`Both, Even, Odd`), `line_number_shape: Option<LineNumberShape>`, `master_pages: Vec<MasterPage>`, `extra_child_records: Vec<RawRecord>`. |
| **`PageDef`** | `width: HwpUnit`, `height: HwpUnit`, `landscape: bool`, `margins: Margins` (`left, right, top, bottom`), `header_margin: HwpUnit`, `footer_margin: HwpUnit`, `gutter: HwpUnit`, `binding: SingleSided \| DuplexSided \| TopFlip`, `raw_attr: u32`. |
| **`FootnoteShape` / `EndnoteShape`** | `number_format: NumberFormat` (19 variants: `Digit, CircledDigit, UpperRoman, LowerRoman, UpperAlpha, LowerAlpha, CircledUpperAlpha, CircledLowerAlpha, HangulSyllable, CircledHangulSyllable, HangulJamo, CircledHangulJamo, HangulDigit, HanjaDigit, CircledHanjaDigit, HanjaGapEul, HanjaGapEulHanja, FourSymbol, UserChar`), `user_char: char`, `prefix_char: char`, `suffix_char: char`, `start_number: u16`, `separator_length: i32` (`-1` = 1/3 column, `-2` = 5cm, `-3` = full column, `-4` = 2cm, positive = HWPUNIT), `separator_margin_top: HwpUnit`, `separator_margin_bottom: HwpUnit`, `note_spacing: HwpUnit`, `separator_line: BorderEdge`, `numbering: Continue \| RestartSection \| RestartPage`, `placement: EachColumn \| MergedColumn \| RightMostColumn`, `superscript: bool`, `beneath_text: bool`, `raw_unknown: Option<u16>`. |
| **`PageBorderFill`** | `apply_to: Both \| Even \| Odd`, `basis: BodyBased \| PaperBased`, `fill_area: Paper \| Page \| Content`, `border_fill_id: u16`, `offsets: Margins`, `header_inside: bool`, `footer_inside: bool`, `text_border: bool`, `raw_attr: u32`. |
| **`LineNumberShape`** | `restart_type: Continuous \| RestartPage \| RestartSection`, `count_by: u32`, `distance: HwpUnit`, `start_number: u32`. |
| **`ColumnDef`** | `column_type: Normal \| Distribute \| Parallel`, `count: u16`, `direction: LeftToRight \| RightToLeft \| Mirror`, `same_width: bool`, `gap: HwpUnit`, `widths: Vec<HwpUnit>`, `gaps: Vec<HwpUnit>`, `proportional_weights: Option<Vec<(u16, u16)>>` (HWP5 sum-to-32768 preservation), `separator_line: BorderEdge`, `raw_attr: u16`. |
| **`HeaderFooter`** | `is_footer: bool`, `apply_to: Both \| Even \| Odd`, `text_width: HwpUnit`, `text_height: HwpUnit`, `list_attr: u32`, `paragraphs: Vec<Paragraph>`, `raw_ctrl_extra: Option<Vec<u8>>`. |
| **`MasterPage`** | `apply_to: Both \| Even \| Odd \| LastPage \| OptionalPage(u32)`, `is_extension: bool`, `overlap: bool`, `replace_base: bool`, `page_front: bool`, `text_width: HwpUnit`, `text_height: HwpUnit`, `paragraphs: Vec<Paragraph>`, `raw_list_header: Option<Vec<u8>>`. |

### 2.4 Paragraph, LineSeg, RangeTag & Control Models

| IR Type | Required Fields & Behavioral Semantics |
| :--- | :--- |
| **`Paragraph`** | `id: u32`, `para_shape_id: u16`, `style_id: u16`, `column_break_mask: u8` (bit 0 section, bit 1 multi-column, bit 2 page, bit 3 column), `char_count_msb: bool` (recomputed on save per scope), `runs: Vec<Run>` (or canonical UTF-16 code-unit stream + `char_shape_refs: Vec<CharShapeRef>` + indexed `controls: Vec<Control>`), `line_segs: Vec<LineSeg>`, `range_tags: Vec<RangeTag>`, `field_ranges: Vec<FieldRange>`, `orphan_field_ends: Vec<OrphanFieldEnd>`, `tab_extended: Vec<TabExtendedPayload>` (7-unit HWP5 TAB metadata), `title_marks: Vec<TitleMark>`, `markpen_marks: Vec<MarkpenMark>`, `track_change_markers: Vec<TrackChangeMarker>`, `numbering_restart: ContinuePrevious \| NewStart`, `ctrl_data_records: Vec<ParameterList>`, `raw_header_extra: Option<Vec<u8>>`. |
| **`LineSeg`** | `text_start_pos: u32`, `vertical_pos: HwpUnit` (cumulative absolute Y from body top), `line_height: HwpUnit`, `text_height: HwpUnit`, `baseline_distance: HwpUnit`, `line_spacing: HwpUnit`, `column_start_x: HwpUnit`, `segment_width: HwpUnit`, `flags: u32` (page start, column start, empty segment, first/last line of para, auto-hyphen, indented, para-shape applied). Renderer-synthesized padding lines (`layout_only_fill_lines`) are kept strictly separate and never serialized. |
| **`RangeTag`** | `start: u32`, `end: u32`, `tag_type: u8` (`0x01` bookmark, `0x02` hyperlink, `0x03` markpen/highlight, `0x04` track-change, etc.), `data: [u8; 3]`. |
| **`CommonObjAttr`** | Shared by `Table`, `Picture`, `Equation`, `Shape`, `OLE`, `Chart`, `FormObject`, `Video`: `treat_as_char: bool`, `affect_line_spacing: bool`, `vert_rel_to: Paper \| Page \| Para`, `vert_align: Top \| Center \| Bottom \| Inside \| Outside`, `vert_offset: HwpUnit`, `horz_rel_to: Paper \| Page \| Column \| Para`, `horz_align: Left \| Center \| Right \| Inside \| Outside`, `horz_offset: HwpUnit`, `width: HwpUnit`, `height: HwpUnit`, `width_rel_to: Paper \| Page \| Column \| Para \| Absolute`, `height_rel_to: Paper \| Page \| Absolute`, `flow_with_text: bool` (`restrictInPage` bit 13), `allow_overlap: bool`, `text_wrap: Square \| Tight \| Through \| TopAndBottom \| BehindText \| InFrontOfText`, `text_flow: BothSides \| LeftOnly \| RightOnly \| LargestOnly`, `numbering_type: None \| Picture \| Table \| Equation`, `dropcap_style: None \| DoubleLine \| TripleLine \| Margin`, `z_order: i32`, `outer_margin: Margins`, `instance_id: u32`, `prevent_page_break: i32`, `description: Option<String>`, `caption: Option<Caption>`, `raw_attr: u32`. |
| **`ShapeComponentAttr`** | `ctrl_id: [u8; 4]`, `offset_x: HwpUnit`, `offset_y: HwpUnit`, `group_level: u16`, `local_file_version: u16`, `original_width: HwpUnit`, `original_height: HwpUnit`, `current_width: i32`, `current_height: i32` (signed! negative denotes vertical flip; layout uses `unsigned_abs()`), `horz_flip: bool`, `vert_flip: bool`, `rotation_angle: i16`, `rotation_center: (i32, i32)`, `rotate_image: bool`, `render_matrix: [f64; 6]` (2×3 affine), `border_line: ShapeBorderLine`, `fill: FillSpec`, `shadow: ShapeShadow`, `text_box: Option<TextBox>`, `ctrl_data: Option<ParameterList>`. |
| **`Table` & `Cell`** | `Table`: `common`, `row_count`, `col_count`, `cell_spacing`, `inner_margin: Margins`, `row_sizes: Vec<u16>`, `border_fill_id`, `zones: Vec<TableZone>` (`start_col, start_row, end_col, end_row, border_fill_id`), `page_break: None \| CellBreak \| RowBreak`, `repeat_header: bool`, `rows: Vec<TableRow>`, `raw_table_attr: u32`, `raw_table_extra: Vec<u8>`. `Cell`: `col, row, col_span, row_span`, `width, height`, `margin: Margins`, `border_fill_id`, `text_direction`, `line_wrap`, `vertical_align: Top\|Center\|Bottom`, `apply_inner_margin`, `is_header: bool`, `protect: bool`, `formula: Option<String>`, `field_name: Option<String>`, `dirty: bool`, `paragraphs: Vec<Paragraph>`, `raw_list_extra: Option<Vec<u8>>`. |
| **`Picture`** | `common`, `shape_attr`, `border_edge`, `border_opacity`, `corners: [(i32, i32); 4]` (TL/TR/BR/BL), `crop: CropInfo { left, top, right, bottom }`, `inner_margin: Margins`, `image_attr: { bin_data_id, brightness, contrast, effect: RealPic\|GrayScale\|BlackWhite\|Pattern8x8, transparency, external_path }`, `effects: PictureEffects` (outer shadow, glow, soft-edge, reflection), `img_dim: (u32, u32)`, `reverse: bool`, `raw_extra: Vec<u8>`. |
| **`Equation`** | `common`, `script: String`, `base_size: HwpUnit`, `color: ColorRef`, `baseline: i16` (default `85`), `version: String` (default `"Equation Version 60"`), `font_name: String` (default `"HYhwpEQ"`), `line_mode: Line \| Char`, `properties: u32`. |
| **`Chart`** | `common`, `shape_attr`, `chart_type` (Column, Bar, Line, Pie, Doughnut, Area, Scatter, Bubble, Radar, Stock, Surface, Combo, Unknown), `title`, `legend`, `axes`, `series`, `chart_id_ref: Option<String>` (HWPX `Chart/chart*.xml`), `raw_chart_xml_or_bin: Option<Vec<u8>>`. |
| **Drawing Shapes** | `Line` (`start, end, started_right_or_bottom`), `ConnectLine` (`link_type`, `start_subject_id/index`, `end_subject_id/index`, `control_points`), `Rectangle` (`round_rate: u8`, `corners: [(i32,i32); 4]`, optional `TextBox`), `Ellipse` (`interval_dirty`, `has_arc`, `arc_type`, `center, axis1, axis2, start1, end1, start2, end2`), `Arc` (`arc_type: Normal\|Pie\|Chord`, `center, axis1, axis2`), `Polygon` (`points: Vec<(i32,i32)>`), `Curve` (`points: Vec<(i32,i32)>`, `segment_types: Vec<u8>` `0=Line, 1=Curve`), `Container` (`GroupShape`: `children: Vec<ShapeObject>`), `TextArt` (`text`, `font_name`, `font_style`, `font_type`, `shape_type`, `line_spacing`, `char_spacing`, `align`, `shadow`, `outline_points`, `raw_xml`). |
| **`OLE`, `FormObject`, `Video`** | `OLE` (`extent_x, extent_y`, `flags`, `drawing_aspect: Content\|Icon\|Thumbnail\|DocPrint`, `bin_data_id`, `preview: Option<OlePreview>`, `root_clsid: Option<[u8; 16]>`, `raw_tag_data`), `FormObject` (`form_type: PushButton\|CheckBox\|ComboBox\|RadioButton\|Edit`, `name, caption, text, value`, `check_state: Unchecked\|Checked\|Indeterminate`, `enabled`, `fore_color, back_color`, `properties: Map<String, String>`), `Video` (`video_type: Local\|Web`, `bin_data_id`, `web_url`, `poster_bin_data_id`, `width, height`). |
| **Notes, Fields, Annotations & Page Controls** | `Footnote` / `Endnote` (`number, is_endnote, before_deco, after_deco, number_shape, instance_id, list_attr, paragraphs`), `Field` (`field_type` 15 variants + `Unknown`, `command`, `properties`, `extra_properties`, `field_id`, `ctrl_id`, `instance_id`, `memo_index`, `parameters: ParameterList`, `memo_paragraphs`, `dirty`, `guide_residue`, `raw_parameters_xml`), `Hyperlink` (`url, target_type, text`), `Bookmark` (`name`), `Ruby` / `Dutmal` (`main_text, ruby_text, pos_type: Top\|Bottom\|Center, align, sz_ratio, option, style_id_ref`), `CharOverlap` (`chars, border_type, inner_char_size, expansion, char_shape_ids`), `HiddenComment` (`paragraphs`), `Memo` (`memo_shape_id, author, timestamp, number, paragraphs`), `AutoNum` (`kind: Page\|Footnote\|Endnote\|Picture\|Table\|Equation\|TotalPage`, `format, superscript, assigned_number, user_symbol, prefix, suffix`), `NewNum` (`kind, number`), `PageNumPos` (`format, position 0..10, user_symbol, prefix, suffix, dash`), `PageNumCtrl` (`page_starts_on: Both\|Even\|Odd`), `PageHiding` (`hide_header, hide_footer, hide_master_page, hide_border, hide_fill, hide_page_num`), `IndexMark` (`first_key, second_key`), `UnknownControl` (`ctrl_id: [u8; 4]`, `raw_records: Vec<RawRecord>`, `raw_xml: Option<String>`). |

---

## 3. HWP 5.0 Binary Parser & Lossless Serializer Specification

### 3.1 CFB / OLE2 Container & Stream Inventory
HWP 5.0 uses Microsoft Compound File Binary (CFB v3, 512-byte sectors, 64-byte mini-sectors).
- **Lenient Fallback Reader**: Attempt strict CFB parsing first. If strict validation fails on malformed DIFAT/FAT counts, duplicate FAT sector references, non-standard directory entry name lengths, or trailing garbage, invoke a bounded lenient CFB reader that enforces sector-shift bounds (`sector_size >= 64`), tracks visited FAT/DIFAT sectors to prevent cycles, deduplicates FAT entries, and follows multi-sector directory chains (`dirStartSector` to `ENDOFCHAIN 0xFFFFFFFE`).
- **Required & Optional Streams**:

| Stream Path | Encoding / Compression | Required Semantics |
| :--- | :--- | :--- |
| `FileHeader` | Uncompressed, 256 bytes | Signature `"HWP Document File"` (32B), Version (4B `rev, build, minor, major`), Flags1 (4B), Flags2/License (4B), EncryptVersion (4B), KOGL country (1B), reserved zeros. |
| `DocInfo` | Raw deflate (if `flags.compressed`) | Sequence of tagged records (`0x10..0x29`). Encrypted if `flags.encrypted`. |
| `BodyText/Section0..N` | Raw deflate (if `flags.compressed`) | Primary section record streams (`0x42..0x6F`). Encrypted if `flags.encrypted`. |
| `ViewText/Section0..N` | AES-128-ECB + Raw deflate | Present in Distribution documents (`flags.distribution == true`) or ViewText TrackChange streams. Decrypted via `HWPTAG_DISTRIBUTE_DOC_DATA` (`0x1C`) record at start of stream. |
| `BinData/BINxxxx.<ext>` | Per `BinData.compression` (default follows `flags.compressed`, except already-compressed JPEG/PNG/GIF) | Binary images, OLE nested CFB streams (preserve 16-byte Root CLSID at dir entry offset `+80`), embedded fonts, audio/video. Lookup via 1-based `DocInfo.bin_data` array index → `storage_id`. |
| `PrvText` | Uncompressed UTF-16LE | Plain-text preview (~1024 chars). |
| `PrvImage` | Uncompressed binary | Thumbnail preview; detect magic bytes (`PNG`, `BMP`, `GIF`). |
| `\x05HwpSummaryInformation` | OLE PropertySet stream | Title, subject, author, keywords, comments, timestamps. |
| `DocOptions/_LinkDoc` | Uncompressed binary | Hancom link metadata contract stream (emit default valid stub when converting from HWPX/HML). |
| `Scripts/DefaultJScript`, `Scripts/JScriptVersion` | UTF-16LE / version header | Non-executable script contract streams; preserve verbatim on round-trip, emit clean stub on HWPX→HWP5 export. |
| Other streams | Raw bytes | Preserved verbatim in `Document.extra_streams`. |

### 3.2 Record Framing
Every record in `DocInfo`, `BodyText/Section*`, and decrypted `ViewText/Section*` begins with a 32-bit little-endian header:
- `tag_id = header & 0x3FF` (bits 0..9)
- `level = (header >> 10) & 0x3FF` (bits 10..19)
- `size = (header >> 20) & 0xFFF` (bits 20..31); if `size == 0xFFF`, read an immediately following `u32` LE extended size.
- Reject records whose declared size exceeds remaining stream bytes or configured budget.

### 3.3 Complete `DocInfo` Tag Inventory (`0x10..0x29`)

| Tag ID | Hex | Tag Name | Behavioral Rules & Spec Errata |
| ---: | :--- | :--- | :--- |
| 16 | `0x10` | `DOCUMENT_PROPERTIES` | 26 bytes: section count (`u16`), 6 start numbers (`u16` each), 3 caret fields (`u32` each). |
| 17 | `0x11` | `ID_MAPPINGS` | 15–18 `i32` counts: bin_data, 7 script font counts (Hangul..User), border_fill, char_shape, tab_def, numbering, bullet, para_shape, style, memo_shape (v5.0.2.1+), track_change_author (v5.0.3.2+), track_change (v5.0.3.2+). |
| 18 | `0x12` | `BIN_DATA` | `attr: u16` (bits 0..3 type, 4..5 compression, 8..9 status); conditional UTF-16LE paths (for Link) or `storage_id: u16` + extension string (for Embedding/Storage). |
| 19 | `0x13` | `FACE_NAME` | `flags: u8` (bit 7 has_alt, bit 6 has_panose, bit 5 has_default), face name, optional `(alt_type: u8, alt_name)`, optional 10B PANOSE, optional `default_name`. Group into 7 script buckets using `ID_MAPPINGS` counts. |
| 20 | `0x14` | `BORDER_FILL` | **Errata**: 4 edges are **interleaved** `(type: u8, width: u8, color: u32) × 4` in order `(Left, Right, Top, Bottom)`. `attr bit 10` = `BreakCellSeparateLine`. Solid fill `hatch_style` is **0-indexed** (`-1`=None, `0..5`=patterns). After `extra_fill_attr_size(u32) + extra_fill_attr`, consume **1 undocumented `alpha: u8` per enabled fill bit** (Solid/Gradient/Image). |
| 21 | `0x15` | `CHAR_SHAPE` | 7×`u16` font_ids, 7×`u8` ratios, 7×`i8` spacings, 7×`u8` rel_sizes, 7×`i8` offsets, `base_size: i32`, `attr: u32`, shadow offsets (`i8, i8`), colors (text, underline, shade, shadow), optional `border_fill_id: u16` (v5.0.2.1+), optional `strike_color: u32` (v5.0.3.0+). **Errata**: Strikeout is active **only** if `((attr >> 18) & 7) != 0 && ((attr >> 26) & 0xF) <= 12`. Center underline (`bits 2..3 == 2`) also requires `bits 4..7 <= 12`. |
| 22 | `0x16` | `TAB_DEF` | `attr: u32` (bit 0 `auto_tab_left`, bit 1 `auto_tab_right`), `count: u32`, followed by `count × 8B` entries (`pos: u32`, `align: u8`, `leader: u8`, 2B padding). |
| 23 | `0x17` | `NUMBERING` | 7 core level headers (`attr: u32`, `width_adjust: i16`, `text_dist: i16`, `char_shape_id: u32`, `format_str`), `start_num: u16`, optional 7×`u32` level start numbers (v5.0.2.5+), optional 3 extended levels (8–10) + 3×`u32` extended start numbers (v5.1+). |
| 24 | `0x18` | `BULLET` | Level header (`12B`), `bullet_char: u16`, optional `use_image: i32` + `ImageFill` (5B) + `check_bullet_char: u16`. |
| 25 | `0x19` | `PARA_SHAPE` | `attr1: u32`, margins/indent/spacing/line_spacing (6×`i32`), `tab_def_id: u16`, `heading_id: u16`, `border_fill_id: u16`, 4×`i16` border offsets, optional `attr2: u32` (v5.0.1.7+), optional `attr3: u32` + `line_spacing_v2: u32` (v5.0.2.5+). **Errata**: `attr1 bit 7` = Korean word break (`0=Word, 1=Char`); `bit 28` = `border_connect`; `bit 29` = `border_ignore_margin`. |
| 26 | `0x1A` | `STYLE` | Local name, English name, `kind: u8`, `next_style: u8`, `lang_id: i16`, `para_shape_id: u16`, `char_shape_id: u16`, optional `lock_form: u16`. |
| 27 | `0x1B` | `DOC_DATA` | Arbitrary `ParameterSet` document metadata; preserve in `extra_records`. |
| 28 | `0x1C` | `DISTRIBUTE_DOC_DATA` | 256-byte AES-128-ECB key-derivation payload in `ViewText/Section*` streams. |
| 30 | `0x1E` | `COMPATIBLE_DOCUMENT` | 4-byte `u32` target program ID (`0=HWP, 1=HWP2010, 2=MSWord, 3=HWP2007`). |
| 31 | `0x1F` | `LAYOUT_COMPATIBILITY` | 20-byte compatibility bitflags (char/para/object/table/footnote rules). |
| 32 | `0x20` | `TRACKCHANGE` | Track-change global state/configuration record (v5.0.3.2+). |
| 33–39 | `0x21..0x27` | Reserved / Extended DocInfo | `0x21`/`0x22` legacy track-change extensions; preserve any unknown tags in `0x21..0x29` via `extra_records`. |
| 92* | `0x5C` | `MEMO_SHAPE` | Placed in `DocInfo` (tag ID `0x10 + 76 = 0x5C`): `width: u32`, `line_type: u8`, `line_width: u8`, `line_color: u32`, `fill_color: u32`, `active_color: u32`, `memo_type: u32`. |
| 94* | `0x5E` | `FORBIDDEN_CHAR` | Placed in `DocInfo` (tag ID `0x10 + 78 = 0x5E`): leading/following forbidden character strings. |
| 96* | `0x60` | `TRACK_CHANGE` / `0x61` `TRACK_CHANGE_AUTHOR` | Track-change entry & author tables in `DocInfo` (tag IDs `0x10 + 80 = 0x60`, `0x10 + 81 = 0x61`). |

### 3.4 Complete `BodyText` Tag Inventory (`0x42..0x6F`)

| Tag ID | Hex | Tag Name | Behavioral Rules & Spec Errata |
| ---: | :--- | :--- | :--- |
| 66 | `0x42` | `PARA_HEADER` | `char_count: u32` (**bit 31 `0x8000_0000` marks last paragraph of current list scope**; mask with `0x7FFF_FFFF`), `control_mask: u32`, `para_shape_id: u16`, `style_id: u8`, `column_break_mask: u8`, `char_shape_count: u16`, `range_tag_count: u16`, `line_seg_count: u16`, `para_instance_id: u32`, optional `is_merged_by_track: u16` (v5.0.3.2+). |
| 67 | `0x43` | `PARA_TEXT` | UTF-16LE code units. **Omitted completely** when `char_count == 1` and paragraph has no controls. |
| 68 | `0x44` | `PARA_CHAR_SHAPE` | `N × 8B` pairs of `(pos: u32, char_shape_id: u32)`. |
| 69 | `0x45` | `PARA_LINE_SEG` | `N × 36B` structs (`text_start, vpos, line_height, text_height, baseline, line_spacing, col_start, seg_width, flags`). |
| 70 | `0x46` | `PARA_RANGE_TAG` | `N × 12B` structs (`start: u32, end: u32, tag_and_data: u32`). |
| 71 | `0x47` | `CTRL_HEADER` | Begins with 4-byte LE-reversed `CtrlID`. Payload varies by `CtrlID`. Tables and `gso ` shapes share `CommonObjAttr` (**including undocumented 4B `prevent_page_break` after `instance_id`**, real wrap bits `0=Square, 1=TopAndBottom, 2=BehindText, 3=InFrontOfText`, size basis bits `15..19`, `flow_with_text` bit 13). Field headers include trailing 4B `memo_index`. |
| 72 | `0x48` | `LIST_HEADER` | `para_count: u16` (or `i32` in some versions; standard 2B+4B attr = 6B base), `attr: u32` (**text_direction = `(attr>>16)&7`, line_wrap = `(attr>>19)&3`, vert_align = `(attr>>21)&3`**). Cell list headers follow with cell address, spans, width/height, margins, `border_fill_id`, and extended bytes where `is_header` is in extended low byte bit 2 (`0x04`). |
| 73 | `0x49` | `PAGE_DEF` | 40 bytes: `width, height, left, right, top, bottom, header, footer, gutter` (9×`u32`) + `attr: u32` (bit 0 `landscape`, bits 1..2 `binding`). |
| 74 | `0x4A` | `FOOTNOTE_SHAPE` | **28 bytes** (not 26!): `attr: u32`, `user_char: u16`, `prefix: u16`, `suffix: u16`, `start_num: u16`, `sep_len: i32`, `sep_top: u16`, `sep_bottom: u16`, `note_spacing: u16`, **2B undocumented field**, `sep_line_type: u8`, `sep_line_width: u8`, `sep_color: u32`. Appears twice under `secd`: first = Footnote, second = Endnote. |
| 75 | `0x4B` | `PAGE_BORDER_FILL` | 14 bytes: `attr: u32` (bit 0 `0=Content, 1=Paper`), 4×`u16` offsets, `border_fill_id: u16`. Appears 3 times (`Both, Even, Odd`). |
| 76 | `0x4C` | `SHAPE_COMPONENT` | 4B `ctrl_id` (`$pic`, `$rec`, `$lin`, `$ell`, `$arc`, `$pol`, `$cur`, `$ole`, `$con`, `$col`; duplicated if top-level), offsets, group level, local version, orig/cur dims (**signed `i32` `current_height`**), flip/rotation, rendering matrix, border line, fill info (+ fill alpha bytes), **16-byte `shadow_info`**, instid/transparent fields. |
| 77 | `0x4D` | `TABLE` | `attr: u32` (bits 0..1 page_break: **`0=None, 1=CellBreak, 2=RowBreak`**, bit 2 `repeat_header`), `rows: u16`, `cols: u16`, `cell_spacing: i16`, 4×`i16` margins, `rows×u16` row cell counts, `border_fill_id: u16`, optional `zone_count: u16` + `TableZone` records (v5.0.1.0+). |
| 78 | `0x4E` | `SHAPE_COMPONENT_LINE` | `start_x, start_y, end_x, end_y` (4×`i32`), optional `started_right_or_bottom: u16`. |
| 79 | `0x4F` | `SHAPE_COMPONENT_RECTANGLE` | `round_rate: u8`, `x[4]: i32`, `y[4]: i32`. |
| 80 | `0x50` | `SHAPE_COMPONENT_ELLIPSE` | `attr: u32`, `center, axis1, axis2, start1, end1, start2, end2` (7×`(i32, i32)`). |
| 81 | `0x51` | `SHAPE_COMPONENT_ARC` | `arc_type: u8`, `center, axis1, axis2` (3×`(i32, i32)`). |
| 82 | `0x52` | `SHAPE_COMPONENT_POLYGON` | `count: i32`, `count × (x: i32, y: i32)` interleaved, optional trailing 4B. |
| 83 | `0x53` | `SHAPE_COMPONENT_CURVE` | **Errata**: `count: i32` → interleaved `(x: i32, y: i32) × count` → `seg_types: u8[count-1]` → 4B trailing. |
| 84 | `0x54` | `SHAPE_COMPONENT_OLE` | `flags: u16`, `extent_x: i32`, `extent_y: i32`, `bin_data_id: u16`, `border_color: u32`, `border_width: i32`, `border_attr: u32`. |
| 85 | `0x55` | `SHAPE_COMPONENT_PICTURE` | Border color/width/attr (12B), **interleaved corners `(x: i32, y: i32) × 4`** (32B, TL/TR/BR/BL), crop `left/top/right/bottom` (16B), inner margins (8B), `ImageAttr` (5B), border opacity (1B), instance_id (4B), optional picture effects. |
| 86 | `0x56` | `SHAPE_COMPONENT_CONTAINER` | `child_count: u16`, followed by `child_count × 4B` child `CtrlID`s; child `SHAPE_COMPONENT` subtrees follow at `level + 1`. |
| 87 | `0x57` | `CTRL_DATA` | Serialized `ParameterSet` (used for ClickHere field names, hyperlink commands, form metadata, custom data). |
| 88 | `0x58` | `EQEDIT` | `attr: u32`, script UTF-16LE string, `base_size: u32`, `color: u32`, `baseline: i16`, **undocumented `u16` (`0x0000`)**, `version_info` string, `font_name` string. |
| 90 | `0x5A` | `SHAPE_COMPONENT_TEXTART` | TextArt geometry, font, text string, outline/shadow parameters. |
| 91 | `0x5B` | `FORM_OBJECT` | Form control type/name/value/properties (often XML or key-value parameter blob). |
| 93 | `0x5D` | `MEMO_LIST` | Memo index & paragraph list header attached to `%%me` memo field. |
| 95 | `0x5F` | `CHART_DATA` | Chart binary/XML payload linked to a chart control. |
| 98 | `0x62` | `VIDEO_DATA` | Video control properties (local bin_data_id or web URL, poster image). |
| 99 | `0x63` | `SHAPE_COMPONENT_UNKNOWN` | Preserved raw payload for unrecognized shape components. |
| 100–111 | `0x64..0x6F` | Reserved / Extended BodyText | Any unknown tag in `0x64..0x6F` must be retained as `RawRecord` at its exact tree level for lossless serialization. |

### 3.5 Complete 32 Inline Control Character Codes (`0x0000..0x001F`)

| Code(s) | Class | Wire Size (WCHAR / Bytes) | Meaning & `control_mask` Rule |
| :--- | :--- | :--- | :--- |
| `0` | Char | 1 / 2B | Unusable / NUL sentinel (ignored in display). |
| `1` | Extended | 8 / 16B | Reserved extended control. |
| `2` | Extended | 8 / 16B | Section / Column definition (`secd` / `cold`). Sets bit 2. |
| `3` | Extended | 8 / 16B | Field Begin (`%clk`, `%hlk`, `%bmk`, `%dte`, `%%me`, etc.). Sets bit 3. |
| `4` | Inline | 8 / 16B | Field End (matches preceding `FIELD_BEGIN`). **Must set bit 4 in `control_mask`.** |
| `5, 6, 7` | Inline | 8 / 16B | Reserved inline controls (16B each; preserve raw payload). |
| `8` | Inline | 8 / 16B | Title Mark (`Mtit` / `Mign` or inline non-text mark). Sets bit 8. |
| `9` | Inline | 8 / 16B | **TAB** — carries 7 additional UTF-16 units (14B) of width/type metadata; **must preserve on round-trip and set bit 9**. |
| `10` (`0x0A`) | Char | 1 / 2B | Soft Line Break (`Shift+Enter`). **Must set bit 10.** |
| `11` (`0x0B`) | Extended | 8 / 16B | Drawing / Table / Equation / Form Object (`tbl `, `gso `, `eqed`, `form`). Sets bit 11. |
| `12` (`0x0C`) | Extended | 8 / 16B | Reserved extended control. |
| `13` (`0x0D`) | Char | 1 / 2B | Paragraph Break (mandatory final code unit of every non-empty `PARA_TEXT`). |
| `14` (`0x0E`) | Extended | 8 / 16B | Reserved extended control. |
| `15` (`0x0F`) | Extended | 8 / 16B | Hidden Comment (`tcmt`). Sets bit 15. |
| `16` (`0x10`) | Extended | 8 / 16B | Header / Footer (`head` / `foot`). Sets bit 16. |
| `17` (`0x11`) | Extended | 8 / 16B | Footnote / Endnote (`fn  ` / `en  `). Sets bit 17. |
| `18` (`0x12`) | Extended | 8 / 16B | Auto Numbering (`atno`). Sets bit 18. |
| `19, 20` | Inline | 8 / 16B | Reserved inline controls (preserve raw 16B). |
| `21` (`0x15`) | Extended | 8 / 16B | Page Control (`nwno`, `pghd`, `pgct`, `pgnp`). Sets bit 21. |
| `22` (`0x16`) | Extended | 8 / 16B | Bookmark / Index Mark (`bokm`, `idxm`). Sets bit 22. |
| `23` (`0x17`) | Extended | 8 / 16B | Ruby / Dutmal (`tdut`) or Char Overlap (`tcps`). Sets bit 23. |
| `24` (`0x18`) | Char | 1 / 2B | Hyphen (`-`, soft/hard hyphen). |
| `25..29` | Char | 1 / 2B | Reserved / Fixed-width spaces (`0x19` figure/fixed space). |
| `30` (`0x1E`) | Char | 1 / 2B | Non-Breaking Space (`\u{00A0}`). |
| `31` (`0x1F`) | Char | 1 / 2B | Fixed-Width Space (half-width / Hangul space). |

### 3.6 Complete 4-Byte `CtrlID` Inventory (30+ IDs)
On the HWP5 wire, `CtrlID` bytes are stored in little-endian `u32` order (ASCII reversed, e.g., `"tbl "` → `b" lbt"`).
- **Structural & Page Controls**: `secd` (SectionDef), `cold` (ColumnDef), `head` (Header), `foot` (Footer), `fn  ` (Footnote), `en  ` (Endnote), `atno` (AutoNumber), `nwno` (NewNumber), `pgnp` (PageNumberPos), `pgct` (PageNumCtrl), `pghd` (PageHide), `bokm` (Bookmark), `idxm` (IndexMark), `tcmt` (HiddenComment), `tdut` (Dutmal/Ruby & CharOverlap), `tcps` (Text Compose / CharOverlap), `Mtit` / `Mign` (TitleMark).
- **Object & Shape Controls**: `tbl ` (Table), `eqed` (Equation), `gso ` (General Shape Object), `form` (FormObject), `vid ` (Video), plus `SHAPE_COMPONENT` sub-IDs: `$pic` (Picture), `$ole` (OLE), `$rec` (Rectangle/TextBox), `$lin` (Line), `$ell` (Ellipse), `$arc` (Arc), `$pol` (Polygon), `$cur` (Curve), `$con` (Container/Group), `$col` (ConnectLine), `$tat` (TextArt), `$unk` (Unknown).
- **Field Controls**: `%clk` (ClickHere), `%hlk` (Hyperlink), `%bmk` (Bookmark), `%dte` (Date), `%ddt` (DocDate), `%pat` (Path), `%mmg` (MailMerge), `%xrf` (CrossRef), `%fmu` (Formula), `%smr` (Summary), `%usr` (UserInfo), `%%me` (Memo), `%cpr` (PrivateInfoSecurity), `%toc` (TableOfContents), `%%*d` (Proofreading Delete), `%%*c` (Proofreading SimpleChange), `%unk` (Unknown Field).

### 3.7 Encryption & Distribution Streams
1. **Distribution (`ViewText/Section*`) AES-128-ECB**:
   - Stream begins with a 256-byte `HWPTAG_DISTRIBUTE_DOC_DATA` (`0x1C`) record.
   - Bytes `[0..4]` form a `u32` LE seed for the MSVC linear congruential generator (`state = state * 214013 + 2531011`, output `(state >> 16) & 0x7FFF`).
   - Run the LCG to generate a 256-byte XOR mask: `(first_val & 0x0F) + 1` repetitions of subsequent byte values, XORed onto bytes `[4..256]`.
   - Extract the 16-byte AES-128 key starting at offset `4 + (seed & 0x0F)` within the unmasked 256-byte buffer.
   - Decrypt remaining stream payload using AES-128-ECB (zero-padded to 16B blocks), then raw-deflate decompress if `FileHeader.compressed` is set.
   - Serialization reverses the pipeline with a fresh random or deterministic seed and sets `FileHeader.distribution = true`.
2. **Password-Encrypted HWP 5.0 (`EncryptVersion = 4`)**:
   - `FileHeader` flag bit 1 (`encrypted`) is set and `encrypt_version == 4`.
   - Derive verification key and AES-128/256-CBC stream encryption keys from UTF-16LE password bytes via PBKDF2-HMAC-SHA256 / SHA-1 using per-document salt and iteration count stored in the encryption header/verifier block.
   - Verify password hash before decrypting `DocInfo`, `BodyText/Section*`, and `BinData/*`; return explicit `WrongPassword` vs. `PasswordRequired` errors. Support round-trip re-encryption on save when `--output-password-stdin` is supplied.

### 3.8 Lossless Round-Trip Binary Serialization Rules
1. Set `PARA_HEADER.char_count` MSB (`0x8000_0000`) on **strictly the last paragraph** of every list scope (section body, table cell, textbox, header/footer, footnote/endnote, master page, caption) and clear MSB on all earlier paragraphs.
2. Omit `PARA_TEXT` completely whenever a paragraph has `char_count == 1` and zero controls; write `PARA_HEADER → PARA_CHAR_SHAPE → PARA_LINE_SEG`.
3. Recompute `PARA_HEADER.control_mask` as the bitwise OR of `1 << code` for every control code emitted in `PARA_TEXT` (including `TAB` bit 9, `LINE_BREAK` bit 10, `FIELD_END` bit 4).
4. Write `CommonObjAttr` size basis `(4 << 15) | (2 << 18)` for absolute dimensions, emit the 4-byte `prevent_page_break` after `instance_id`, and map wrap modes via `0=Square, 1=TopAndBottom, 2=BehindText, 3=InFrontOfText`.
5. Emit the undocumented 2-byte `0x0000` after `EQEDIT.baseline`, 28-byte `FOOTNOTE_SHAPE`, per-fill alpha bytes in `BORDER_FILL`/`SHAPE_COMPONENT`, 16-byte `shadow_info`, 4-byte `memo_index` on field headers, and single trailing space on ClickHere `wstring` tokens.
6. Emit valid `HwpSummaryInformation`, `DocOptions/_LinkDoc`, and `Scripts/*` contract streams when converting from HWPX/HML/PDF so Hancom Office opens outputs without warnings.

---

## 4. HWPX (KS X 6101 / OWPML) Parser & Lossless Serializer Specification

### 4.1 Package Structure & XML Namespaces
HWPX is an OCF/ZIP container (`mimetype` must be the **first** ZIP entry, stored **uncompressed** with exact content `application/hwp+zip`):
- `version.xml`: `<hv:HCFVersion>` (`tagetApplication`, `major`, `minor`, `micro`, `buildNumber`, `os`, `xmlVersion`, `application`, `appVersion`).
- `META-INF/container.xml`: `<ocf:container>` pointing to `Contents/content.hpf` and optional `META-INF/manifest.xml`.
- `META-INF/manifest.xml`: ODF 1.2 manifest (`manifest:file-entry` + `manifest:encryption-data`) for password-encrypted packages.
- `Contents/content.hpf`: OPF manifest (`opf:metadata`, `opf:manifest` with `opf:item` for header, sections, masterpages, charts, BinData with `isEmbeded`, and `opf:spine` `opf:itemref` defining reading order).
- `Contents/header.xml`: Document-wide style/font/border/numbering/memo/track-change definitions (`hh:*`, `hc:*`).
- `Contents/section0.xml .. sectionN.xml`: Body sections (`hs:sec`, `hp:*`, `hc:*`).
- `Contents/masterpage0.xml .. masterpageN.xml`: Master page definitions (`masterPage`).
- `settings.xml`: Caret position & application settings (`ha:HWPApplicationSetting`).
- `BinData/*`, `Chart/chart*.xml`, `Preview/PrvText.txt`, `Preview/PrvImage.png|bmp|gif`, `Scripts/*`.

Standard namespaces: `hh` (head), `hs` (section), `hp` (paragraph), `hc` (core), `ha` (app), `hv` (version), `opf` (OPF), `ocf` (OCF), `c` (OOXML DrawingML chart). Parsers must match by local name (tolerant of prefix variations) while serializers emit canonical Hancom prefixes.

### 4.2 ODF 1.2 + Hancom AES-CBC Encryption (`META-INF/manifest.xml`)
- For each encrypted `<file-entry full-path="..." size="...">`: parse `<encryption-data checksum-type="..." checksum="...">`, `<algorithm algorithm-name="..." initialisation-vector="...">` (AES-128-CBC or AES-256-CBC), `<key-derivation key-derivation-name="PBKDF2" key-size="..." iteration-count="..." salt="..." key-derivation-digest="...">` (SHA-1 or SHA-256), and `<start-key-generation start-key-generation-name="..." key-size="...">`.
- Derive start key = `Hash(password_utf8)` (per `start-key-generation`), then `PBKDF2(start_key, salt, iterations, key_size)`.
- Decrypt entry bytes with AES-CBC (PKCS#7 or zero padding per algorithm URI), raw-deflate decompress, and verify SHA-1/SHA-256 checksum over the first 1024 bytes (or full stream per checksum URI).
- Serializer supports full re-encryption of `Contents/*`, `BinData/*`, and `Preview/*` while keeping `mimetype`, `META-INF/container.xml`, `META-INF/manifest.xml`, and `version.xml` unencrypted.

### 4.3 Full Element & Attribute Matrix

| File | Elements & Critical Attributes |
| :--- | :--- |
| **`header.xml`** | `<hh:head version secCnt>`: `<hh:beginNum page footnote endnote pic tbl equation>`; `<hh:refList>` containing: `<hh:fontfaces>` (`<hh:fontface lang="HANGUL\|LATIN\|HANJA\|JAPANESE\|OTHER\|SYMBOL\|USER">` → `<hh:font id face type isEmbedded binaryItemIDRef>` + `<hh:substFont>` + `<hh:typeInfo>` PANOSE); `<hh:borderFills>` (`<hh:borderFill id threeD shadow centerLine breakCellSeparateLine>` → `<hh:slash>`, `<hh:backSlash>`, `<hh:leftBorder\|rightBorder\|topBorder\|bottomBorder\|diagonal type width color>`, `<hc:fillBrush>` with `<hc:winBrush faceColor hatchColor hatchStyle alpha>`, `<hc:gradation type angle centerX centerY step blur stepCenter>` + `<hc:color>`, `<hc:imgBrush mode>` + `<hc:img binaryItemIDRef bright contrast effect alpha>`); `<hh:charProperties>` (`<hh:charPr id height textColor shadeColor useFontSpace useKerning symMark borderFillIDRef>` → `<hh:fontRef>`, `<hh:ratio>`, `<hh:spacing>`, `<hh:relSz>`, `<hh:offset>`, `<hh:italic>`, `<hh:bold>`, `<hh:underline type shape color>`, `<hh:strikeout shape color>`, `<hh:outline type>`, `<hh:shadow type color offsetX offsetY>`, `<hh:emboss>`, `<hh:engrave>`, `<hh:supscript>`, `<hh:subscript>`); `<hh:tabProperties>` (`<hh:tabPr id autoTabLeft autoTabRight>` → `<hh:tabItem pos type leader>`); `<hh:numberings>` (`<hh:numbering id start>` → 10 `<hh:paraHead level start align useInstWidth autoIndent widthAdjust textOffsetType textOffset numFormat charPrIDRef>`); `<hh:bullets>` (`<hh:bullet id char checkedChar useImage>` → `<hc:img>` + `<hh:paraHead>`); `<hh:paraProperties>` (`<hh:paraPr id tabPrIDRef condense fontLineHeight snapToGrid suppressLineNumbers checked>` → `<hh:align horizontal vertical>`, `<hh:heading type idRef level>`, `<hh:breakSetting breakLatinWord breakNonLatinWord widowOrphan keepWithNext keepLines pageBreakBefore lineWrap>`, `<hh:autoSpacing eAsianEng eAsianNum>`, `<hp:switch>`/`<hh:margin>` (`<hc:intent\|left\|right\|prev\|next value unit="HWPUNIT\|CHAR">`), `<hh:lineSpacing type value unit>`, `<hh:border borderFillIDRef offsetLeft/Right/Top/Bottom connect ignoreMargin>`); `<hh:styles>` (`<hh:style id type name engName paraPrIDRef charPrIDRef nextStyleIDRef langID lockForm>`); `<hh:memoProperties>` (`<hh:memoPr>`); `<hh:trackChanges>` (`<hh:trackChange>`); `<hh:trackChangeAuthors>` (`<hh:trackChangeAuthor>`); `<hh:forbiddenWordList>`; `<hh:compatibleDocument targetProgram>` + `<hh:layoutCompatibility>`. |
| **`section*.xml`** | `<hs:sec>` → `<hp:p id paraPrIDRef styleIDRef pageBreak columnBreak merged>` → `<hp:run charPrIDRef>` containing: `<hp:secPr>` (`<hp:pagePr landscape="WIDELY\|NARROWLY" width height gutterType>` + `<hp:margin>`, `<hp:footNotePr>`, `<hp:endNotePr>`, `<hp:pageBorderFill>`, `<hp:lineNumberShape>`, `<hp:masterPage idRef>`), `<hp:ctrl>` (`<hp:colPr>`, `<hp:header>`, `<hp:footer>`, `<hp:footNote>`, `<hp:endNote>`, `<hp:autoNum>`, `<hp:newNum>`, `<hp:pageNum>`, `<hp:pageHiding>`, `<hp:pageNumCtrl>`, `<hp:bookmark>`, `<hp:indexmark>`, `<hp:hiddenComment>`, `<hp:fieldBegin id type name editable dirty fieldid>` + `<hp:parameters>` + `<hp:subList>` for memo, `<hp:fieldEnd beginIDRef>`), `<hp:t>` (text + `<hp:tab>`, `<hp:lineBreak>`, `<hp:hyphen>`, `<hp:nbSpace>`, `<hp:fwSpace>`, `<hp:titleMark>`, `<hp:markpenBegin color>`/`<hp:markpenEnd>`, `<hp:insertBegin TcId>`/`<hp:insertEnd>`, `<hp:deleteBegin TcId>`/`<hp:deleteEnd>`), `<hp:tbl>` (`<hp:sz>`, `<hp:pos>`, `<hp:outMargin>`, `<hp:inMargin>`, `<hp:caption>`, `<hp:cellzoneList>`, `<hp:tr>` → `<hp:tc name header hasMargin protect editable dirty borderFillIDRef>` → `<hp:subList>`, `<hp:cellAddr>`, `<hp:cellSpan>`, `<hp:cellSz>`, `<hp:cellMargin>`), `<hp:pic>` (`<hp:offset>`, `<hp:orgSz>`, `<hp:curSz>`, `<hp:flip>`, `<hp:rotationInfo>`, `<hp:renderingInfo>`, `<hp:lineShape>`, `<hp:imgRect>`, `<hp:imgClip>`, `<hp:inMargin>`, `<hp:imgDim>`, `<hc:img>`, `<hp:effects>`, `<hp:sz>`, `<hp:pos>`, `<hp:outMargin>`, `<hp:caption>`), `<hp:equation>` (`<hp:script>`), `<hp:chart chartIDRef>`, `<hp:line>`, `<hp:rect>`, `<hp:ellipse>`, `<hp:arc>`, `<hp:polygon>`, `<hp:curve>`, `<hp:connectLine>`, `<hp:container>`, `<hp:textart>`, `<hp:ole>`, `<hp:btn>`, `<hp:checkBtn>`, `<hp:radioBtn>`, `<hp:comboBox>`, `<hp:edit>`, `<hp:video>`, `<hp:dutmal>`, `<hp:compose>`, and `<hp:linesegarray>` (`<hp:lineseg textpos vertpos vertsize textheight baseline spacing horzpos horzsize flags>`). |

### 4.4 Critical OWPML Conformance Quirks & Lossless Preservation
- **Inverted `landscape`**: `WIDELY` = Portrait (`landscape = false`), `NARROWLY` = Landscape (`landscape = true`).
- **Inverted `breakNonLatinWord`**: `KEEP_WORD` maps to IR `Char` break; `BREAK_WORD` maps to IR `Word` break.
- **Omitted Defaults**: `<hh:ratio>` and `<hh:relSz>` default to `100`; `<hh:hatchStyle>` omitted = `-1` (None); `<hp:equation>` defaults to `version="Equation Version 60"`, `baseLine="85"`, `font="HYhwpEQ"`.
- **Line/Strikeout/Number Literals**: Accept both `SLIM_THICK`/`THIN_THICK`, `DOUBLEWAVE`/`DOUBLE_WAVE`, `CIRCLE_DIGIT`/`CIRCLED_DIGIT`; treat `strikeout shape="3D"` or `"NONE"` as inactive.
- **Fields**: Correlate `<hp:fieldBegin id>` with `<hp:fieldEnd beginIDRef>` (never `fieldid`); support both `Clickhere:set:...` and plain `;`-delimited ClickHere strings; honor `dirty="0"` placeholder suppression in print profile.
- **Switch/Fallback Preservation**: Within `<hp:switch>`, parse `<hp:case>` (modern Hancom 2018+ features such as `HWPUNIT` margins or OOXML charts) while preserving `<hp:default>` fallback metadata if needed.
- **Lossless Round-Trip**: Retain unknown XML attributes/elements, `hwpx_aux_entries`, `Chart/*.xml`, `settings.xml`, and `Preview/*`; validate OPF manifest/spine consistency before closing the ZIP archive.

---

## 5. HWP 3.x Legacy & HML (HWPML 2.x) Specifications

### 5.1 HWP 3.x Binary Parser & Serializer
- **File Layout**:
  1. 30-byte magic header (`HWP Document File V3.00 \x1A\x01\x02\x03\x04\x05`).
  2. 128-byte Document Information block (cursor position, paper kind/orientation/dimensions in `1/1800 inch` → multiply by `4` for HWPUNIT, margins, header/footer heights, compression flag at offset `+124`, encryption flag at offset `+96`, info-block length).
  3. 1008-byte Document Summary (56 `hnchar` fields × 9 entries: title, subject, author, date, keywords, comments).
  4. Optional Info Block records (`id: u16, len: u16` pairs: bookmarks, printer settings, hypertext links, embedded OLE/metafile metadata).
  5. Stream body (raw-deflate compressed when compressed flag != 0; if password-protected, decrypt using legacy DES-derived stream cipher before bounded decompression).
  6. 7-script Font Name Table (KSSM-encoded 40-byte face names per bucket: Hangul, English, Hanja, Japanese, Other, Symbol, User).
  7. Style Table (style count + 238-byte style definitions with char/para shapes).
  8. Paragraph Stream: sequential paragraphs terminated by empty paragraph sentinel (`prev_para_shape == 0 && n_chars == 0`), each containing: `ParaHeader` (43 bytes: para shape reuse flag, char count, line count, char shape reuse flag, flags, optional 187-byte `ParaShape`), optional `LineSeg` array (14 bytes/line), optional `CharShape` array (31 bytes each with flag byte), and `hnchar` text stream (`u16` LE units).
  9. Trailing Additional Info Blocks (embedded pictures/binary data, OLE storage container with nested CFB extraction and sub-storage CLSID promotion, hypertext records, outline numbering definitions).
- **16-Bit `hnchar` Character Decoding & Encoding**:
  - `0x0000..0x001F`: Special control codes (see below).
  - `0x0020..0x007E`: ASCII.
  - `0x8000..0xFFFF`: 15-bit Johab Hangul `(cho: 5b, jung: 5b, jong: 5b)` — decode modern syllables into Unicode `U+AC00..U+D7A3`, and Old Hangul / Araea combinations into Unicode Jamo sequences (`U+1100..U+11FF`, `U+A960..U+A97F`, `U+D7B0..U+D7FF`).
  - `0x2000..0x3FFF`: HWP3 extended symbols, box drawing, circled chars, Greek/Cyrillic, and Hancom PUA mappings.
  - `0x4000..0x7FFF`: KSC 5601 Hanja and special symbols.
- **HWP 3.x Special Control Codes (`0..31`)**:
  - `5`: Field code (date, formula, click-here, mail-merge, summary).
  - `6`: Bookmark.
  - `7`: Date format / `8`: Date string.
  - `9`: Tab (4 `hnchar` slots).
  - `10`: **Table / TextBox / Equation / Button** (84-byte box header + cell count + cell definitions + per-cell paragraph lists, or equation script payload, or drawing object container).
  - `11`: **Picture / Drawing** (348-byte picture header + crop/scale/border + optional drawing object tree: Line, Rect, Ellipse, Arc, Polygon, Curve, Group, Freehand, TextBox, Gradient, Rotation + optional caption).
  - `14`: Line (horizontal rule).
  - `15`: Hidden comment.
  - `16`: Header / Footer (`type: header/footer`, `apply: both/even/odd`, paragraph list).
  - `17`: Footnote / Endnote (`number`, `is_endnote`, paragraph list).
  - `18`: Page/Note/Table/Pic Auto-Numbering; `19`: New Numbering.
  - `20`: Page Number Position; `21`: Page Hide / Odd-Even control.
  - `22`: Mail Merge; `23`: Index Mark; `24`: Char Overlap (Compose); `25`: Hyphen; `28`: Outline Numbering; `29`: Dutmal/Ruby; `30`: Non-breaking space; `31`: Fixed-width space.
- **HWP 3.x Serialization**: Must encode Document Info, Summary, 7-script KSSM font table, Style table, compressed/uncompressed paragraph streams with `ParaShape`/`CharShape`/`hnchar` Johab encoding, and box/table/picture/header/footer/footnote control blocks for round-trip parity.

### 5.2 HML (HWPML 2.x / 2.91) Parser & Lossless Serializer
- **Format Structure**: Namespace-free uppercase XML `<HWPML Version="2.91" SubVersion="10.0.0.0" Style="embed">` (or `Style="export"` for external binary references), strictly organized into `<HEAD>`, `<BODY>`, and `<TAIL>`.
- **`<HEAD>` Elements**:
  - `<DOCSUMMARY>` (`<TITLE>`, `<SUBJECT>`, `<AUTHOR>`, `<DATE>`, `<KEYWORDS>`, `<COMMENTS>`).
  - `<DOCSETTING>` (`<BEGINNUMBER>`, `<CARETPOS>`).
  - `<MAPPINGTABLE>`: `<BINDATALIST>` (`<BINITEM Type Encoding BinData Format>`), `<FACENAMELIST>` (`<FONTFACE Lang>` → `<FONT Id Name Type>` + `<SUBSTFONT>` + `<TYPEINFO>`), `<BORDERFILLLIST>` (`<BORDERFILL>` → `<LEFTBORDER\|RIGHTBORDER\|TOPBORDER\|BOTTOMBORDER\|DIAGONAL>`, `<FILLBRUSH>` with `<WINDOWBRUSH>`, `<GRADATION>`, `<IMAGEBRUSH>`), `<CHARSHAPELIST>` (`<CHARSHAPE>` → `<FONTID>`, `<RATIO>`, `<CHARSPACING>`, `<RELSIZE>`, `<CHAROFFSET>`, `<ITALIC/>`, `<BOLD/>`, `<UNDERLINE>`, `<STRIKEOUT>`, `<OUTLINE>`, `<SHADOW>`, `<EMBOSS/>`, `<ENGRAVE/>`, `<SUPERSCRIPT/>`, `<SUBSCRIPT/>`), `<TABDEFLIST>` (`<TABDEF>` → `<TABITEM>`), `<NUMBERINGLIST>` (`<NUMBERING>` → `<PARAHEAD>`), `<BULLETLIST>` (`<BULLET>` → `<PARAHEAD>`), `<PARASHAPELIST>` (`<PARASHAPE>` → `<PARAMARGIN>`, `<PARABORDER>`), `<STYLELIST>` (`<STYLE>`).
- **`<BODY>` Elements**:
  - `<SECTION Id>` → `<P ParaShape Style PageBreak ColumnBreak>` → `<TEXT CharShape>` containing `<CHAR>` (plus `<TAB/>`, `<LINEBREAK/>`, `<HYPHEN/>`, `<NBSPACE/>`, `<FWSPACE/>`, `<TITLEMARK/>`, `<MARKPENBEGIN>`/`<MARKPENEND>`), `<SECDEF>` (`<PAGEDEF>` + `<PAGEMARGIN>`, `<FOOTNOTESHAPE>`, `<ENDNOTESHAPE>`, `<PAGEBORDERFILL>`, `<STARTNUMBER>`, `<HIDE>`, `<MASTERPAGE>`), `<COLDEF>`, `<TABLE>` (`<SHAPEOBJECT>` + `<SIZE>` + `<POSITION>` + `<OUTSIDEMARGIN>` + `<CAPTION>`, `<INSIDEMARGIN>`, `<CELLZONELIST>`, `<ROW>` → `<CELL>` → `<CELLMARGIN>` + `<PARALIST>`), `<PICTURE>` (`<SHAPEOBJECT>`, `<SHAPECOMPONENT>`, `<IMAGECLIP>`, `<IMAGERECT>`, `<IMAGE>`, `<EFFECTS>`), `<EQUATION>` (`<SHAPEOBJECT>`, `<SCRIPT>`), `<RECTANGLE>` / `<LINE>` / `<ELLIPSE>` / `<ARC>` / `<POLYGON>` / `<CURVE>` / `<CONNECTLINE>` / `<CONTAINER>` / `<TEXTART>` (`<SHAPEOBJECT>`, `<SHAPECOMPONENT>`, `<DRAWINGOBJECT>` → `<LINESHAPE>`, `<FILLBRUSH>`, `<DRAWTEXT>` → `<TEXTMARGIN>` + `<PARALIST>`), `<OLE>`, `<HEADER>` / `<FOOTER>`, `<FOOTNOTE>` / `<ENDNOTE>`, `<AUTONUM>` / `<NEWNUM>`, `<PAGENUM>`, `<PAGEHIDING>`, `<FIELDBEGIN>` / `<FIELDEND>`, `<BOOKMARK>`, `<HYPERLINK>`, `<DUTMAL>`, `<COMPOSE>`, `<HIDDENCOMMENT>`.
- **`<TAIL>` Elements**:
  - `<BINDATASTORAGE>` (`<BINDATA Id Size Encoding="Base64" Compress="true|false">` base64-encoded raw or deflate-compressed payloads).
  - `<SCRIPTCODE>` (non-executable opaque text preserved only on round-trip).
- **Loss-Safe Preflight**: Before HML serialization, validate all IR controls against supported HML emitters and fail with structured `HML_UNSUPPORTED_IR` diagnostics (unless explicit lossy override is enabled); reject XML 1.0 illegal control characters (`HML_INVALID_XML_CHARACTER`).

---

## 6. PDF 1.4–1.7 Importer Specification

### 6.1 Object Graph, XRef, Encryption & Resource Governance
- **Parser Core**: Support PDF 1.4–1.7 (and 2.0 header tolerance), indirect objects, lexical strings (literal with octal/escape sequences and hex strings), names with `#XX` escapes, arrays, dictionaries, streams, incremental updates (`Prev` chain), classic `xref` tables, `/XRef` cross-reference streams, `/ObjStm` compressed object streams, and lenient full-file `obj` scan recovery when xref tables are damaged.
- **Encryption**: Support Standard Security Handler Revisions R2–R6 (RC4-40/128, AES-128-CBC, AES-256-CBC with Algorithm 2.A / SHA-256/384/512 key derivation) via optional password; return distinct `PasswordRequired` vs. `WrongPassword` errors.
- **Resource Profiles**:
  - `Standard`: max input `64 MiB`, max pages `1,024`, max content-stream ops `8,000,000`, max decoded image pixels `64,000,000`, max object recursion depth `64`.
  - `Constrained`: reduced memory/op/pixel ceilings for WASM and untrusted server workloads.
  - Support `--source-pages` (0-based strictly increasing page ranges) and cooperative progress/cancellation callbacks.

### 6.2 Full Stream Filter Pipeline
Filters may be chained as a single name or an ordered array with matching `/DecodeParms`:

| Filter Name (Short Alias) | Required Behavior |
| :--- | :--- |
| `FlateDecode` (`Fl`) | Zlib (with raw-deflate fallback) decompression + optional `/Predictor`: `1` (None), `2` (TIFF horizontal differencing), `10..15` (PNG row filters: `0=None, 1=Sub, 2=Up, 3=Average, 4=Paeth`, honoring `/Colors`, `/BitsPerComponent`, `/Columns`). |
| `ASCII85Decode` (`A85`) | Base-85 decoding supporting `z` all-zero shortcut, whitespace skipping, `~>` EOD marker, and final partial group padding. |
| `ASCIIHexDecode` (`AHx`) | Hex-pair decoding skipping whitespace, `>` EOD marker, implicit trailing `0` on odd nibble count. |
| `LZWDecode` (`LZW`) | Variable-width 9–12-bit LZW decompression honoring `/EarlyChange` (`1` default, `0` PDF/TIFF late change), clear code `256`, EOD `257`, plus TIFF/PNG predictors. |
| `RunLengthDecode` (`RL`) | Byte run-length decoding (`0..127`: copy `n+1` literal bytes; `129..255`: repeat next byte `257-n` times; `128`: EOD). |
| `DCTDecode` (`DCT`) | Pass-through JPEG bitstream preservation for `BinData` embedding (with header dimension/color-space inspection and CMYK→RGB conversion when required). |
| Optional Image Codecs | `CCITTFaxDecode` (Group 3/4 1D/2D fax), `JBIG2Decode` (with `/JBIG2Globals`), `JPXDecode` (JPEG 2000), and ICC profile color-space conversion (`ICCBased`, `Separation`, `DeviceN`, `Indexed`) governed by pixel budgets. |

### 6.3 Font & Text Decoding
- Support `Type0` (composite `/DescendantFonts` `CIDFontType0`/`CIDFontType2`), `TrueType`, `Type1`, `MMType1`, and `Type3` fonts.
- Decoding precedence:
  1. `/ToUnicode` CMap stream: parse `begincodespacerange`, `beginbfchar`, `beginbfrange` (both scalar increment and array forms), UTF-16BE decoding with surrogate pairs and multi-char ligature expansions.
  2. Built-in / explicit `/Encoding`: `WinAnsiEncoding`, `MacRomanEncoding`, `StandardEncoding`, `PDFDocEncoding`, `Identity-H` / `Identity-V` (2-byte big-endian CID/GID), plus `/Differences` array overrides using Adobe Glyph List (AGL) name resolution.
  3. TrueType `cmap` fallback when embedded `/FontFile2` is present without `/ToUnicode`.
- Compute accurate glyph widths from `/Widths` / `/W` arrays + `/MissingWidth`, applying `Tz` (horizontal scale), `Tc` (char spacing), `Tw` (word spacing), `Ts` (rise), and `TJ` kerning adjustments transformed by `Tm × CTM`.

### 6.4 Content Stream Interpretation & Layout Reconstruction
- Maintain full graphics state stack (`q`/`Q`, `cm`, stroke/fill RGB/Gray/CMYK colors, line width/cap/join/dash, clipping paths including non-rectangular clip detection).
- Recurse into Form `/XObject` streams (with `/Matrix` and `/BBox` clipping and cycle guard).
- Extract Image `/XObject` (and inline `BI..ID..EI` images), pairing `/SMask` alpha masks into RGBA PNGs stored in `DocInfo.bin_data`.
- Extract horizontal/vertical/diagonal path segments (`m, l, c, v, y, h, re, S, s, f, F, f*, B, B*, n`) and filled rectangles for border/shading/table detection.
- **Ruled & Borderless Table Detection**: Cluster orthogonal line segments and filled cell rectangles into grid axes, infer merged cells (`col_span`/`row_span`), resolve cell border/fill styles, detect nested tables and compound borders, and assign text runs to owning cells by geometric containment.
- **Two Output Modes**:
  1. **`Fidelity` Mode (Default)**: Emit exact page dimensions (`MediaBox`/`CropBox`), vector background paths/lines/rectangles, images at exact page coordinates, and positioned textboxes/frames (including rotated text frames) matching source visual geometry.
  2. **`Editable` Mode**: Partition each page into header/footer/body bands, detect repeated running headers/footers across pages, detect multi-column regions (emitting `ColumnDef` + column breaks), cluster lines into flowing paragraphs with inferred alignment/margins/indents/line-spacing/headings/lists, emit native IR `Table` controls for detected tables, and rejoin paragraphs split across columns or page boundaries.

---

## 7. Clean-Room Gap Matrix (`hwp2x` Baseline vs. Target Spec)

| Priority | Subsystem | Baseline `hwp2x` State | Concrete Gaps to Close |
| :--- | :--- | :--- | :--- |
| **P0** | **HWP 5.0 Tag IDs (`src/parser/hwp5/record.rs`)** | `EQEDIT = 86`, `CTRL_DATA = 88` — **swapped / off-by-one bug** against HWP 5.0 spec! | Fix tag constants: `86 (0x56) = SHAPE_COMPONENT_CONTAINER`, `87 (0x57) = CTRL_DATA`, `88 (0x58) = EQEDIT`; add `0x1B, 0x1E, 0x1F, 0x20, 0x5A..0x63` tags. |
| **P0** | **HWP 5.0 Binary Errata (`parser/hwp5`, `serializer/hwp5`)** | Core `DocInfo` (`0x10..0x1A`) & `BodyText` (`0x42..0x55`) implemented; AES-128-ECB & PBKDF2/AES-CBC helpers exist; lenient CFB exists. | Enforce `CharShape` strikeout `<= 12` & center-underline whitelist; fix `CommonObjAttr` wrap bits (`0..3`), `prevent_page_break`, size basis `(4<<15)\|(2<<18)`, `flow_with_text` bit 13; `LIST_HEADER` upper-16-bit alignment & cell `is_header`; `BorderFill` 0-indexed hatch, fill alpha bytes, `BreakCellSeparateLine` bit 10; 28B `FOOTNOTE_SHAPE`; `EQEDIT` 2B zero; interleaved `CURVE`/`PICTURE`; proportional 32768 `ColumnDef`; `PARA_HEADER` MSB-on-last-only, omit empty `PARA_TEXT`, full `control_mask` (bits 4/9/10), 7-unit `TAB`, 4B `memo_index`, 1-based `bin_data_id`. |
| **P0** | **Document IR Completeness (`src/model/`)** | Compact IR covering basic `FontFace`, `CharShape`, `ParaShape`, `BorderFill` (4 edges + bg), `PageDef`, `ColumnDef`, `Table`, `Paragraph`, `LineSeg`, 13 `InlineControl` variants. | Expand IR with 7-script `FaceName` + PANOSE + `SubstFont`, full `BorderFill` (diagonal/3D/shadow/hatch/gradient/image/alpha/18 line types), full `CharShape` (per-script ratios/spacings/relSizes/offsets, shadow/outline/strike/underline shapes & colors, symMark, kerning), 10-level `Numbering` + `Bullet` image/check, full `ParaShape` (widowOrphan, breakLatin/NonLatin, condense, autoSpace, borderConnect/IgnoreMargin), `MemoShape`, `TrackChange`+Author, `ForbiddenChar`, `CompatibleDocument`, `SectionDef` (flags, `FootnoteShape`/`EndnoteShape`, `PageBorderFill`, `LineNumberShape`), `CommonObjAttr` + `ShapeComponentAttr`, `RangeTag`, `Ruby`, `CharOverlap`, `HiddenComment`, `Memo`, `AutoNum`/`NewNum`, `PageNumPos`, `PageHiding`, `FormObject`, `Container`, `ConnectLine`, `TextArt`, `OLE`, `Video`, and lossless `raw_data`/`raw_provenance`/`extra_streams` retention. |
| **P0** | **HWPX Conformance & Round-Trip (`parser/hwpx`, `serializer/hwpx`)** | Parses core `header.xml`, `section*.xml`, `manifest.xml` ODF crypto; writes minimal ZIP (`mimetype`, `version.xml`, `container.xml`, `content.hpf`, `header.xml`, `section*.xml`, `BinData/*`). | Fix inverted `landscape` (`WIDELY`=Portrait, `NARROWLY`=Landscape) & inverted `breakNonLatinWord`; default omitted `ratio`/`relSz` to `100` & `hatchStyle` to `-1`; add `masterpage*.xml`, `settings.xml`, `Chart/*`, `Preview/*`, `TrackChange`, `Memo`, `FormObject`, `Container`/`ConnectLine`/`TextArt`/`OLE`/`Video`, `fieldBegin id` matching, plain `;` ClickHere, `HwpUnitChar` preservation, encrypted HWPX writer, and unknown-element/aux-entry passthrough. |
| **P1** | **HWP 3.x & HML 2.x Parity (`parser/hwp3`, `parser/hml`, `serializer/hml`)** | HWP 3.x parses Johab/KSSM text, basic styles, boxes/tables; HML parses core `<HEAD>`/`<BODY>` and writes minimal subset. | Add HWP 3.x password decryption, full KSC 5601 / Old Hangul / PUA mapping, drawing objects, nested OLE CLSID extraction, footnote/header/footer/equation/field controls, and HWP 3.x serializer; expand HML parser & serializer to full `<HEAD>`/`<BODY>`/`<TAIL>` (all shapes, pictures, `BINDATASTORAGE`, footnotes, fields, headers/footers, styles, borders, preflight loss gate, raw-fragment preservation). |
| **P1** | **PDF 1.4–1.7 Importer (`src/pdf_import/`)** | Supports Flate (+predictors), ASCII85, ASCIIHex, DCT, `/ObjStm`, `/XRef`, ToUnicode CMap, WinAnsi/MacRoman/Identity-H/V, basic grid/Editable/Fidelity modes. | Add `LZWDecode` (+`EarlyChange` & predictors), `RunLengthDecode`, `StandardEncoding`, Standard Security R2–R6 password decryption, `CCITTFax`/`JBIG2`/`JPX`/ICC codecs, rotated text & non-rectangular clip paths, nested/compound table inference, multi-column Editable reflow, header/footer band detection, and cross-page paragraph rejoining. |
| **P2** | **Untouched-Stream Sealing & OLE Contract Streams** | Serializers regenerate all records from IR. | Add `DocInfoSeal`/`SectionSeal` digest-based untouched-record passthrough and emit Hancom-compatible `DocOptions/_LinkDoc` & `Scripts/*` contract streams on HWPX/HML/PDF → HWP5 conversion. |
