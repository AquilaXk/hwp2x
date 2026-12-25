# Clean-Room Specification: `DocumentCore`, Formula Engine, `hwpctl` & `doclang` DSL, Query/Security/Diff & External Surfaces

> **Chinese-Wall Provenance & Scope**  
> This document is an independent, clean-room functional and behavioral specification for the `hwp2x` CQRS editing core (`DocumentCore`), Table Formula Engine, `hwpctl` action layer, `doclang` declarative DSL, Query Optimizer v3, Validator, Security/Sanitize subsystem, Structural Diff & 3-Way Merge engine, CLI (`hwp2x`), WASM API, TypeScript SDK (`@hwp2x/core` & `@hwp2x/editor`), and MCP Server. Zero source code, lookup tables, or comments from external implementations are reproduced; all contracts are specified purely as behavioral requirements, data schemas, grammars, and edge-case checklists.

---

## 1. `DocumentCore` CQRS & Interactive Editing Engine

### 1.1 State Architecture & Invariants
`DocumentCore` encapsulates a mutable `Document` IR behind a strict Command/Query Responsibility Segregation (CQRS) boundary:
- **Monotonic Revision Counter (`revision: u64`)**: Incremented atomically on every committed state transition (command execution, transaction commit, undo, redo). All read caches (`LayoutCache`, `DocumentIndex`, `QueryCache`, tile bitmaps) key on `revision`.
- **Addressing & `CellPath`**: Every editable container is addressed unambiguously via a canonical path:
  - Body paragraph: `{ kind: "body", section, para, char_offset }`
  - Table cell (supports arbitrary nesting): `{ kind: "cell", section, para, path: [(control_idx, row, col), ...], cell_para, char_offset }`
  - Header / Footer: `{ kind: "header_footer", section, is_footer, apply_to, para, char_offset }`
  - Footnote / Endnote: `{ kind: "note", section, para, control_idx, note_para, char_offset }`
  - Shape TextBox / Caption: `{ kind: "textbox" | "caption", section, para, control_idx, sub_para, char_offset }`
- **Event Stream (`DocumentEvent`)**: Every committed command emits structured change descriptors (`TextChanged`, `StructureChanged`, `StyleChanged`, `TableChanged`, `ObjectChanged`, `PageSetupChanged`, `SelectionChanged`, `DirtyPagesChanged`) consumable by WASM hosts and editor UIs.
- **`Send` Concurrency Contract**: `DocumentCore` must remain `Send` so it can be moved safely across background worker threads (CLI batch pipelines, MCP sessions, native desktop workers).

### 1.2 Complete Command Catalog (`EditCommand`)

| Domain | Required Commands & Behavioral Contracts |
| :--- | :--- |
| **Text & Paragraphs** | `InsertText { target, text, char_shape_id? }`, `DeleteText { target, len }` / `DeleteRange { start, end }`, `ReplaceText { target, len, replacement }`, `ReplaceAll { pattern, replacement, regex, case_sensitive, scope }`, `InsertParagraph { section, index, paragraph }`, `DeleteParagraph { section, index }`, `SplitParagraph { target }` (splits runs, preserves `para_shape_id`/`style_id`, updates `line_segs`), `MergeParagraph { section, index }` (merges `index+1` into `index`, preserves trailing controls), `MoveParagraph { section, from, to }`, `IndentParagraph { range, delta_hu }` / `OutdentParagraph`, `InsertControlCode { target, kind: Tab \| LineBreak \| PageBreak \| ColumnBreak \| SectionBreak \| Hyphen \| NbSpace }`, `EraseControlCodes { range }`, `SplitSection { section, para }`, `MergeSection { section }`. |
| **Clipboard & Templates** | `CopySelection { start, end }` (populates internal rich clipboard + plain text + HTML + HWPJSON), `PasteInternal { target, preserve_style }`, `PasteHtml { target, html }`, `PasteHwpJson { target, json }`, `CopyTableCellsTransposed { table, range }`, `PasteTableCellsTransposed { target }`, `RepeatParagraphBlock { section, start_para, end_para, count }`, `RepeatAndFillParagraphBlock { template_range, records }`, `RepeatAndFillTableRows { table, template_row, records }`, `ImportParagraphBlock { source_doc, range, target }` (with full `DocInfo` style/font/border/BinData ID remapping and resource deduplication). |
| **Character Formatting** | `ApplyCharFormat { range, mods: CharShapeMods }` (interns/deduplicates `CharShape` in `DocInfo`; supports bold, italic, underline type/shape/color, strikeout shape/color, outline, shadow type/color/offset, emboss, engrave, super/sub, text_color, shade_color, border_fill_id, base_size, per-script `font_ids` / `ratios` / `spacings` / `rel_sizes` / `char_offsets`, emphasis_dot, kerning, use_font_space), `SetCharShapeRuns { target_para, runs }`, `ClearCharFormatting { range }`. |
| **Paragraph & Style Formatting** | `ApplyParaFormat { range, mods: ParaShapeMods }` (interns/deduplicates `ParaShape`; supports alignment, margins, indent, space_before/after, line_spacing type/value, tab_def_id, border_fill_id/spacing/connect/ignore_margin, heading_kind/id/level, widow_orphan, keep_with_next, keep_lines, page_break_before, break_latin/non_latin, condense, auto_space_kr_en/num, vertical_align), `ApplyStyle { range, style_id }`, `CreateStyle { def }`, `UpdateStyle { id, def }`, `SetListType { range, kind: None \| Outline \| Number \| Bullet, def_id, level }`, `CreateNumbering { def }`, `CreateBullet { def }`, `RestartNumbering { target_para, mode: ContinuePrevious \| NewStart }`, `SetTabDef { range, tab_def }`. |
| **Tables** | `CreateTable { target, rows, cols, width?, options? }` (top-level or nested via `CellPath`), `InsertTableRow { table, at_row, count, copy_style_from? }`, `DeleteTableRow { table, row, count }` (adjusts straddling `row_span` cleanly), `InsertTableColumn { table, at_col, count, width? }`, `DeleteTableColumn { table, col, count }` (adjusts straddling `col_span`), `SplitTable { table, at_row }`, `MergeTableWithNext { table }`, `MergeTableCells { table, r1, c1, r2, c2 }` (validates rectangular region, concatenates cell paragraphs), `SplitTableCell { table, row, col, split_rows, split_cols }` / `SplitTableCellsInRange`, `ResizeTableColumns { table, widths }` / `MoveTableCellEdge { table, edge, delta_hu }`, `EqualizeTableCellSizes { table, range, axis: Width \| Height }`, `ScaleTable { table, scale_x, scale_y }`, `SetTableProperties { table, props }` (page_break, repeat_header, cell_spacing, outer_margin, wrap_mode, treat_as_char), `SetCellText { table, row, col, text }`, `SetCellProperties { table, range, props }` (margins, vertical_align, is_header, protect, text_direction, field_name), `SetCellBorderFill { table, range, border_fill_id \| border_patch }`, `SetCellBackgroundImage { table, range, image_fill }` / `ClearCellBackgroundImage`, `SetTableCellFormula { table, row, col, formula }`, `RemoveTableCellFormulas { table, range }`, `RecalculateTables { section? }`, `ImportCsvToTable { target, csv, options }`. |
| **Pictures & Shapes** | `InsertPicture { target, bytes, ext, width, height, wrap_mode, alt_text? }`, `UpdatePictureProperties { id, props }` (size, crop, brightness/contrast/effect, border, rotation, flip, wrap, position, alt_text), `RelocatePicture { id, offset_x, offset_y, rel_to }`, `DeletePicture { id }`, `InsertShape { target, shape }` (`Line`, `Rectangle`, `Ellipse`, `Arc`, `Polygon`, `Curve`, `ConnectLine`, `TextBox`, `TextArt`), `UpdateShapeProperties { id, props }` (stroke, fill, shadow, geometry, endpoints, connector midpoint, text_box margins), `DeleteShape { id }`, `ChangeShapeZOrder { id, op: BringFront \| SendBack \| Forward \| Backward \| BehindText \| InFrontOfText }`, `GroupShapes { ids }`, `UngroupShape { group_id }`, `AttachCaption { obj_id, direction, text }` / `DetachCaption { obj_id }`. |
| **Equations, Charts & Media** | `InsertEquation { target, script, base_size?, color? }`, `UpdateEquation { id, script, props? }`, `DeleteEquation { id }`, `InsertChart { target, chart }`, `UpdateChartData { id, categories, series }` / `ImportCsvToChart { id, csv }`, `DeleteChart { id }`, `InsertOle { target, ... }`, `InsertVideo { target, ... }`. |
| **Notes, Headers, Footers & Master Pages** | `InsertFootnote { target, paragraphs }` / `InsertEndnote { target, paragraphs }`, `EditNoteContent { note_id, sub_cmd }`, `DeleteNote { note_id }`, `SetFootnoteShape { section, is_endnote, shape }`, `CreateHeaderFooter { section, is_footer, apply_to, paragraphs }`, `EditHeaderFooter { section, is_footer, apply_to, sub_cmd }`, `DeleteHeaderFooter { section, is_footer, apply_to }`, `CreateMasterPage { section, apply_to, overlap, paragraphs }`, `DeleteMasterPage { section, index }`, `SetPageSetup { section, page_def, column_def?, page_border_fill?, page_hide? }`. |
| **Fields, Links, Annotations & Tracking** | `InsertField { target, kind, name, command, instruction, initial_text }`, `PutFieldText { name, text, index? }`, `FillFields { map: Map<String, String> }`, `DeleteField { id }`, `InsertHyperlink { range, url, display_text? }` / `UpdateHyperlink` / `DeleteHyperlink`, `InsertBookmark { target, name }` / `DeleteBookmark { name }`, `SetFormObjectValue { id, value \| check_state }`, `InsertRuby { range, ruby_text, pos, align }` / `InsertCharOverlap { target, chars, border }`, `InsertHiddenComment { target, text }`, `InsertMemo { range, author, text }` / `UpdateMemo` / `DeleteMemo`, `SetTrackChangesEnabled { enabled, author }`, `AcceptTrackChange { id \| all }`, `RejectTrackChange { id \| all }`. |

### 1.3 Atomic Transaction Batching & Multi-Level Undo/Redo
- **Transactions**: `begin_transaction(label)` / `commit_transaction()` / `rollback_transaction()` (or `execute_batch(Vec<EditCommand>)`). A batch executes atomically: if any sub-command fails validation or bounds checks, all preceding mutations in the batch are rolled back with zero revision increment.
- **Undo/Redo Stack**:
  - Maintain bounded `undo_stack` and `redo_stack` (configurable depth, default `256` transactions).
  - Each undo entry stores compact inverse deltas (or structural fragment journals for complex table splits/deletions and picture transforms) rather than cloning the entire `Document` on every keystroke.
  - Consecutive single-character typing edits within a configurable coalescing window at adjacent offsets may be merged into one undo frame unless separated by a transaction boundary or cursor jump.
  - Executing any new mutating command clears `redo_stack`.
  - **Undo-Safe `BinData` Pruning**: Deleting a picture/OLE object does not immediately destroy its `BinData` bytes while referenced by an undo frame; pruning removes only assets unreferenced by both live IR and active undo/redo history.

### 1.4 Dirty-Page Incremental Layout Invalidation
- Each committed edit computes a **dirty scope**:
  - Local intra-paragraph edit with unchanged line height/count → marks only the owning page dirty (`DirtyRange::Single(page)`).
  - Edit changing paragraph height, table row count/height, footnote count, or page/column break → marks `[owning_page .. end_of_section]` dirty (`DirtyRange::FromPage(section, page)`).
  - `DocInfo` style/font/header/footer/page-setup mutation → marks affected sections or full document dirty (`DirtyRange::Full`).
- **`LayoutCache`**: Stores per-page layout snapshots and `PageLayerTree` instances keyed by `(revision, page_index, render_profile)`. Pages preceding the first dirty page remain cached across revisions via structural page-prefix reuse; viewport-first deferred pagination computes visible pages `[viewport_start .. viewport_end + overscan]` immediately and schedules trailing pages lazily.

### 1.5 Cursor, Selection & Hit-Test Geometry API
- `hit_test(page_idx, x_hu, y_hu) -> HitTestResult`: Maps page coordinates (in HWPUNIT or CSS px at current DPI) across the 4 paint planes to the deepest editable target (`Body`, nested `CellPath`, `HeaderFooter`, `Footnote`/`Endnote`, `TextBox`, `ObjectBorder`/`ResizeHandle`, `Hyperlink`, `FootnoteMarker`), returning exact `(target, para_idx, char_offset, affinity: Leading | Trailing)`.
- `get_cursor_rect(caret: CaretPosition) -> CursorRect { page, x, y, height, baseline_y, is_vertical }`: Computes exact caret geometry for body, nested cells, headers/footers, notes, and textboxes.
- `get_selection_rects(start: CaretPosition, end: CaretPosition) -> Vec<SelectionRect>`: Computes per-line highlight rectangles spanning multi-line, multi-column, multi-page, or rectangular table-cell selections.
- `get_caret_stops(target_para) -> Vec<CaretStop>`: Returns grapheme-cluster-aligned cursor stops (respecting Hangul Jamo, surrogate pairs, inline control slots, and fields).
- `move_caret(caret, motion: Left | Right | WordLeft | WordRight | LineUp | LineDown | LineHome | LineEnd | ParaPrev | ParaNext | CellNext | CellPrev | PageUp | PageDown | DocHome | DocEnd, preferred_x?) -> CaretPosition`.
- `get_table_cell_bboxes(page_idx, table_id?) -> Vec<CellBBox>`: Returns rendered cell bounding boxes for overlay UIs, cell drag-resize, and formula selection.

---

## 2. Table Formula Engine Specification (`table_calc`)

### 2.1 Lexical & Grammar Specification
A cell formula starts with `=` (whitespace ignored outside string literals; function names and directional keywords are case-insensitive):
- **Literals**: Decimal/scientific numbers (`42`, `3.14`, `-1.5e3`), double-quoted strings (`"합계"`, `""` escaped quotes), booleans (`TRUE`, `FALSE`).
- **Cell References**:
  - Single cell: optional `$` column lock + base-26 column letters (`A..Z`, `AA..ZZ`, 0-based `A=0`) + optional `$` row lock + 1-based row index (`1..N`), e.g., `A1`, `$B$2`, `AA10`.
  - Cell range: `ref1 : ref2` (normalized so `r_min..=r_max`, `c_min..=c_max`; reversed ranges like `C5:A1` are accepted and normalized).
  - Directional relative keywords (resolved relative to the evaluating cell `(row, col)`):
    - `ABOVE`: all contiguous/preceding cells `(0..row, col)` in the same column above the current cell (stopping at header/non-numeric boundary only when Hancom contiguous-block compatibility flag is set, or spanning `0..row` in standard mode — default spans all numeric cells in `0..row` above).
    - `BELOW`: cells `(row+1..row_count, col)`.
    - `LEFT`: cells `(row, 0..col)`.
    - `RIGHT`: cells `(row, col+1..col_count)`.
- **Operators & Precedence** (lowest to highest):
  1. Comparison: `=`, `<>`, `!=`, `<`, `<=`, `>`, `>=` (left-associative, returns boolean `1.0`/`0.0`).
  2. String concatenation: `&` (left-associative).
  3. Additive: `+`, `-` (left-associative).
  4. Multiplicative: `*`, `/`, `%` (modulo) (left-associative).
  5. Exponentiation: `^` (right-associative).
  6. Unary: `+`, `-` (prefix), trailing `%` (divide by 100).
  7. Grouping `(expr)` and function invocation `IDENT(arg1, arg2, ...)`.

### 2.2 Complete Function Catalog (45+ Functions)

| Category | Functions & Exact Semantics |
| :--- | :--- |
| **Aggregate & Statistical** | `SUM(args...)`, `AVG(args...)` / `AVERAGE(args...)`, `COUNT(args...)` (numeric cells only), `COUNTA(args...)` (all non-empty cells), `MIN(args...)`, `MAX(args...)`, `PRODUCT(args...)` / `PROD(args...)`, `MEDIAN(args...)`, `STDEV(args...)` (sample std dev `n-1`), `STDEVP(args...)` (population std dev `n`), `VAR(args...)` (sample variance `n-1`), `VARP(args...)` (population variance `n`), `RANK(value, range, order?)` (`order=0` descending default, non-zero ascending), `PERCENT(part, whole)` (`part / whole * 100`). |
| **Math & Rounding** | `ROUND(x, digits?)`, `ROUNDUP(x, digits?)` (away from zero), `ROUNDDOWN(x, digits?)` (toward zero), `INT(x)` (floor toward $-\infty$), `TRUNC(x, digits?)` (truncate toward zero), `FLOOR(x, sig?)`, `CEILING(x, sig?)`, `ABS(x)`, `SQRT(x)` (`#NUM!` if $x < 0$), `POW(base, exp)` / `POWER(base, exp)`, `MOD(n, d)` (`#DIV/0!` if $d = 0$), `SIGN(x)` (`-1, 0, 1`), `EXP(x)`, `LN(x)` (`#NUM!` if $x \le 0$), `LOG(x, base?)` (default base 10), `LOG10(x)`. |
| **Trigonometry** | `SIN(rad)`, `COS(rad)`, `TAN(rad)`, `ASIN(x)`, `ACOS(x)`, `ATAN(x)`, `RADIAN(deg)` / `DEGTORAD(deg)`, `RADTODEG(rad)`. |
| **Logical & Conditional** | `IF(cond, then_val, else_val?)` (short-circuit evaluation), `AND(args...)`, `OR(args...)`, `NOT(x)`, `SUMIF(range, criteria, sum_range?)`, `COUNTIF(range, criteria)`, `AVERAGEIF(range, criteria, avg_range?)` (criteria supports `"=val"`, `">10"`, `"<=5"`, `"<>0"`, wildcards `*`/`?`, or exact match). |
| **Text** | `LEFT(s, n?)`, `RIGHT(s, n?)`, `MID(s, start_1based, len)`, `LEN(s)` (Unicode scalar count), `CONCAT(args...)` / `CONCATENATE(args...)`, `UPPER(s)`, `LOWER(s)`, `TRIM(s)` (collapse/strip outer whitespace). |
| **Date & Time** | `TODAY()` (current/injected UTC or local date serial / `YYYY-MM-DD`), `NOW()` (timestamp; injectable clock for deterministic tests), `YEAR(date)`, `MONTH(date)`, `DAY(date)`. |

### 2.3 Value Coercion, Error Tokens & Dependency DAG
- **Cell Text → Number Parsing**: Strip leading/trailing whitespace, thousands separators (`,`), currency prefixes/suffixes (`₩`, `$`, `원`), and convert trailing `%` (`"25%" → 0.25`). Empty or pure-text cells are ignored by numeric aggregates (`SUM`, `AVG`, `MIN`, `MAX`, `COUNT`) and treated as `0` in direct binary arithmetic (unless coerced as string by `&` or text functions).
- **Merged Cell Anchors**: References hitting any coordinate inside a merged cell resolve to the cell's top-left anchor `(row, col)`.
- **Dependency DAG & Cycle Detection**:
  1. Parse every formula cell in the table to extract its set of referenced anchor cells (expanding `ABOVE`/`LEFT`/`BELOW`/`RIGHT` and ranges).
  2. Build a directed dependency graph and perform topological sort (Kahn's algorithm or 3-color DFS).
  3. Any cell belonging to or transitively depending on a cycle evaluates deterministically to `#CYCLE!` without stack overflow or infinite loops.
  4. Standard error tokens: `#CYCLE!`, `#REF!` (out-of-bounds cell), `#DIV/0!`, `#VALUE!` (type mismatch), `#NAME?` (unknown function), `#NUM!` (domain error, NaN/Inf). Error values propagate cleanly unless caught.
- **Result Formatting**: Preserve source cell's numeric format pattern if present (e.g., thousands grouping `#,##0`, fixed decimals `0.00`, percentage `0.0%`); otherwise format integers without trailing `.0` and floating values with up to 6 trimmed decimal places.

---

## 3. `hwpctl` Action API & `doclang` Declarative DSL

### 3.1 `hwpctl` (Hancom Web Editor / OCX-Compatible) Action API
Provides deterministic programmatic control matching Hancom's `HAction` / `HParameterSet` contract across Rust, WASM, and TypeScript:
- **Core Methods**: `CreateSet(setId) -> ParameterSet`, `HAction.Run(actionId) -> bool`, `HAction.Execute(actionId, pset) -> bool`, `GetFieldList(option?) -> Vec<String>`, `GetFieldText(name) -> String`, `PutFieldText(name, text)`, `MoveToField(name, text?, start?, select?) -> bool`, `GetPos() -> (list, para, pos)`, `SetPos(list, para, pos) -> bool`, `SelectText(s_para, s_pos, e_para, e_pos) -> bool`.
- **Typed `ParameterSet`**: Supports `String`, `Int` (`i64`), `Bool`, `Float`, `UInt`, and nested `ParameterSet` items.
- **Categorized Action Catalog (60+ Actions)**:
  - *Caret & Navigation*: `MoveDocBegin`, `MoveDocEnd`, `MoveParaBegin`, `MoveParaEnd`, `MoveLineBegin`, `MoveLineEnd`, `MoveLeft`, `MoveRight`, `MoveUp`, `MoveDown`, `MoveWordBegin`, `MoveWordEnd`, `MoveNextParaBegin`, `MovePrevParaBegin`, `MovePageUp`, `MovePageDown`, `MoveNextPos`, `MovePrevPos`, `SelectAll`, `Cancel`.
  - *Text & Breaks*: `InsertText` (`HInsertText`), `BreakPara`, `BreakLine`, `BreakPage`, `BreakColumn`, `BreakSection`, `BreakColDef`, `InsertTab`, `InsertSpace`, `Delete`, `DeleteBack`, `DeleteWord`, `DeleteWordBack`, `DeleteLine`.
  - *Formatting & Styles*: `CharShape` (`HCharShape`: `FaceNameHangul`, `FaceNameLatin`, `Height`, `Bold`, `Italic`, `UnderlineType`, `StrikeOutType`, `TextColor`, `ShadeColor`, `RatioHangul`, `SpacingHangul`), `CharShapeBold`, `CharShapeItalic`, `CharShapeUnderline`, `CharShapeSuperscript`, `CharShapeSubscript`, `ParagraphShape` (`HParaShape`: `AlignType`, `LeftMargin`, `RightMargin`, `Indentation`, `PrevSpacing`, `NextSpacing`, `LineSpacing`, `LineSpacingType`, `HeadingType`, `Level`), `ParagraphShapeAlignLeft`, `ParagraphShapeAlignCenter`, `ParagraphShapeAlignRight`, `ParagraphShapeAlignJustify`, `Style` (`HStyle`), `PageSetup` (`HSecDef`: `Landscape`, `PaperWidth`, `PaperHeight`, `LeftMargin`, `RightMargin`, `TopMargin`, `BottomMargin`, `HeaderLen`, `FooterLen`).
  - *Tables*: `TableCreate` (`HTableCreation`: `Rows`, `Cols`, `WidthValue`, `CellSpacing`, `TreatAsChar`), `TableInsertRow` / `TableInsertLowerRow` / `TableInsertUpperRow`, `TableInsertColumn` / `TableInsertLeftColumn` / `TableInsertRightColumn`, `TableDeleteRow`, `TableDeleteColumn`, `TableDeleteCell`, `TableMergeCell`, `TableSplitCell` (`HTableSplitCell`: `Rows`, `Cols`), `TableCellBlock`, `TableCellBlockRow`, `TableCellBlockCol`, `TableCellBlockExtend`, `TableCellText`, `TablePropertyDialog`, `TableCellBorderAll`, `TableCellShade`, `TableCellAlignTop/Center/Bottom`, `TableColPageUp/Down`, `TableEqualizeColWidth`, `TableEqualizeRowHeight`, `TableSplitTable`, `TableMergeTable`, `RecalcTables`.
  - *Objects, Fields & History*: `EquationCreate` (`HEqEdit`: `String`, `BaseUnit`, `Color`), `InsertPicture` (`HInsertPicture`), `InsertFieldTemplate` (`HInsertFieldTemplate`: `TemplateName`, `TemplateDirection`, `TemplateHelp`), `PutFieldText`, `InsertHyperlink`, `InsertBookmark`, `InsertFootnote`, `InsertEndnote`, `HeaderFooter`, `ShapeObjAttachCaption`, `ShapeObjDetachCaption`, `ShapeObjBringToFront`, `ShapeObjSendToBack`, `ShapeObjNextObject`, `Undo`, `Redo`, `Copy`, `Cut`, `Paste`, `FindReplace`.

### 3.2 Declarative `doclang` DSL Specification
`doclang` serves two complementary roles sharing one semantic model:

#### A. Declarative Text-to-HWP/HWPX Authoring Grammar (`doclang` → `Document`)
A clean, human- and LLM-writable plain-text markup language compiling directly into a fully styled `Document` IR:
1. **Frontmatter (`--- ... ---`)**: YAML-subset metadata and document configuration (`title`, `author`, `page: A4 | Letter | <W>mmx<H>mm`, `orientation: portrait | landscape`, `margins: top right bottom left`, `font`, `font_size`, `line_spacing`, `columns: N`, `styles: { ... }`, `vars: { ... }`).
2. **Headings**: `#` through `######` mapping to `Outline` heading levels `0..5` with customizable outline numbering styles.
3. **Inline Styled Runs**:
   - `**bold**`, `*italic*`, `++underline++`, `~~strike~~`, `^super^`, `~sub~`, `` `code` ``.
   - Attribute spans: `[text]{color=#16305C bg=#F0F4F8 size=12pt font="함초롬돋움" spacing=-5 ratio=95}`.
   - Ruby / Dutmal: `{한글|한글주석}` (with optional `pos=top|bottom`).
   - Hyperlinks & Bookmarks: `[label](https://...)`, `[#bookmark-id]`, `[see section](#bookmark-id)`.
   - Inline Footnotes / Endnotes: `[^footnote text]`, `[^^endnote text]`.
   - ClickHere / Template Fields: `{{field:name|guide text}}` and variable substitution `{{var}}` / repeating blocks `{{#each items}} ... {{/each}}`.
4. **Lists**: Unordered (`-`, `*`), ordered (`1.`, `가.`, `(1)`), checkbox (`- [ ]`, `- [x]`), nested via 2-space indentation, compiling to `NumberingDef`/`BulletDef` with proper `ParaShape.heading_level`.
5. **Rich Tables**:
   - Pipe syntax extended with column widths (`| 30% | 50% | 20% |`), alignment markers (`:---`, `:---:`, `---:`), horizontal span (`||` or `colspan=N`), vertical span (`^^` or `rowspan=N`), cell styling (`{bg=#EEF align=right valign=center header=true}`), and live cell formulas (`=SUM(ABOVE)`, `=AVG(B2:B10)`).
6. **Equations**: Inline `$...$` and display `$$...$$`, supporting both native Hancom equation script (`{a} over {b}`) and LaTeX subset (`\frac{a}{b}`, `\sqrt{x}`, `\sum_{i=1}^{n}`, `\alpha`, `\begin{cases}...\end{cases}`) automatically translated via an `eqedit` compiler.
7. **Charts**: Fenced ```` ```chart ```` block declaring `type: column|bar|line|pie|scatter|area|radar`, `title`, `width`, `height`, `legend`, `categories`, and `series` data rows.
8. **Images**: `![alt text](path/or/data-uri){width=80mm align=center wrap=top_and_bottom caption="Fig 1"}`.
9. **Callouts / TextBoxes**: Fenced `::: callout {title="주의" border=#2B579A bg=#F4F8FC}` compiling to bordered `TextBox` or shaded `Table` box.
10. **Headers, Footers & Breaks**: Fenced `::: header {apply=both|odd|even}` / `::: footer` (supporting `{{page}}` / `{{total_pages}}` auto-numbers), `---pagebreak---`, `---columnbreak---`, `---sectionbreak {orientation=landscape}---`.

#### B. Semantic `DocLang` Export & Loss Reporting (`Document` → `DocLang` XML / OTSL)
- Deterministic semantic XML export for RAG/LLM/interchange pipelines with explicit `ResourcePolicy` (embed vs. externalize images), OTSL (Optimized Table Structure Language) table encoding (`<fcel>`, `<ecel>`, `<lcel>`, `<ucel>`, `<nl>`), `eqedit` → LaTeX conversion, provenance coordinates (page/bbox), and a structured `LossReport` enumerating any visual properties omitted during semantic lowering.

---

## 4. Query Optimizer v3, Validator, Security/Sanitize & Diff/Merge

### 4.1 Query Optimizer v3 (Cost-Based Planner & Spatial/BM25/Regex Engine)
- **Indexes (`DocumentIndex`, built lazily per `revision`)**:
  1. **Inverted Token Index**: Unicode-normalized lowercase word tokens → sorted doc/entry IDs + per-entry term frequencies (`tf`) + document lengths (`dl`, `avgdl`) for **BM25** (`k1 = 1.2, b = 0.75`).
  2. **UTF-8 / Hangul Trigram Index**: 3-character sliding windows → sorted entry IDs for sub-millisecond substring and regex pre-filtering.
  3. **Structural BitSet Indexes**: Compact 64-bit word `BitSet` maps for `section_id`, `in_table`, `table_id`, `heading_level`, `has_equation`, `has_picture`, `has_field`, `control_kind`, and `field_name`.
  4. **Style Inverted Index**: Indexed lookups for `font_name`, `base_size_pt` (range), `bold`, `italic`, `text_color`, `alignment`, `style_id`.
  5. **Spatial / Page Index**: Page-partitioned bounding boxes `(page, x, y, w, h)` derived from `LayoutCache` for spatial region queries (`OnPage(p)`, `IntersectsRect(page, rect)`).
- **Predicate Algebra (`QueryExpr`)**:
  - Leaves: `TextContains(s)`, `ExactToken(tok)`, `RegexMatch(pattern)`, `FieldEquals { name, value }`, `InSection(idx)`, `InTable(bool | table_id)`, `HasControl(kind)`, `StyleMatches(StylePredicate)`, `OnPage(page_range)`, `SpatialIntersects { page, rect }`.
  - Combinators: `And(Vec<QueryExpr>)`, `Or(Vec<QueryExpr>)`, `Not(Box<QueryExpr>)`.
- **Logical Rewriting & Physical Cost Planning**:
  - Rewrite rules: flatten nested `And`/`Or`, eliminate double negation, constant-fold empty/impossible predicates, extract required literal anchors from `RegexMatch` for trigram pre-filtering, and canonicalize commutative children for stable `canonical_query_hash`.
  - Cost model estimates cardinality per child strategy (`FieldIndexLookup` < `TokenIndexScan` < `TrigramIndexScan` < `StyleIndexScan` < `SpatialIndexScan` < `BitSetScan` < `LinearScan`) and orders conjunction intersections smallest-first with short-circuit empty-set termination.
  - Exposes `EXPLAIN` (`QueryPlan` tree with estimated/actual costs and chosen `AccessStrategy`) and revision-scoped LRU `QueryCache`.
- **Selector Language Alignment (`dsel`)**: Supports concise path/filter queries (e.g., `section[0]/table[*]/cell[row=0]`, `p[heading=1 && text~="예산"]`) lowering directly into `QueryExpr`.

### 4.2 Validator Engine (`ValidationProfile`)
Returns `ValidationReport { valid, error_count, warning_count, info_count, findings: Vec<ValidationFinding { code, severity, location, message, suggestion }> }` across three composable profiles:

| Profile | Required Rule Families |
| :--- | :--- |
| **Structural Integrity (`default_structural`)** | `FORMAT-001` (valid format/version), `FONT-001` (all `char_shape.font_ids` resolve in 7-script font tables), `CHAR-001/002` (valid `char_shape_id`, sane `base_size > 0`), `PARA-001/002` (valid `para_shape_id`, `style_id`, `tab_def_id`, `border_fill_id`), `TABLE-001..005` (non-empty grid, span bounds within `row_count × col_count`, no overlapping cell coverage, valid formula syntax & no `#CYCLE!`), `FIELD-001/002` (matched `fieldBegin`/`fieldEnd`, non-empty ClickHere names), `BINDATA-001/002` (every picture/OLE `bin_data_id` resolves to non-empty asset; warn on orphan unreferenced assets). |
| **Public-Official (`public_official`)** | All structural rules + `GOV-001` (page margins & A4 compliance check), `GOV-002` (approved standard Korean fonts e.g. 함초롬/휴먼명조/맑은고딕/Noto), `GOV-003` (zero unmodified ClickHere placeholder fields `dirty == 0`), `GOV-004` (zero hidden text / hidden comments / embedded scripts / unresolved track changes), `GOV-005` (multi-page tables declare `is_header` on row 0 + `repeat_header`), `GOV-006` (outline heading numbering hierarchy has no skipped levels), `GOV-007` (document summary `title` & `author` populated). |
| **Accessibility (`accessibility`)** | `A11Y-001` (every `Picture`/`Chart`/`OLE` carries non-empty `alt_text` or `caption`), `A11Y-002` (document `title` and language metadata present), `A11Y-003` (tables define header rows/cells and avoid deep layout-only nesting), `A11Y-004` (heading levels progress sequentially without skipping e.g. H1→H3), `A11Y-005` (text-to-background contrast ratio meets WCAG AA `>= 4.5:1` for normal text / `>= 3.0:1` for large text), `A11Y-006` (hyperlinks have descriptive text rather than bare URLs). |

### 4.3 Security Inspection, Redaction & Sanitization
1. **Inspection Suite (`inspect`)**:
   - **Hidden Text**: Detects white-on-white / foreground==background text, micro-font text (`< 2pt`), off-page/zero-dimension textboxes, `HiddenComment` controls, `PageHide` anomalies, and deleted track-change residue.
   - **Prompt Injection**: Detects adversarial LLM instruction patterns hidden inside text, comments, field instructions, alt text, or metadata.
   - **Unicode Deception**: Detects bidirectional override/isolate controls (`U+202A..202E`, `U+2066..2069`), zero-width / invisible characters (`ZWSP`, `ZWNJ`, `ZWJ`, `BOM`, tag characters `U+E0000..E007F`), and mixed-script homoglyph/confusable skeletons.
   - **Watermark & Steganography**: Detects repeated faint behind-text/master-page watermarks, trailing data after EOF, and anomalous `extra_streams` / `BinData` padding.
   - **PII Scanner (`scan-pii`)**: Pattern + checksum detectors for Korean Resident Registration Numbers (주민등록번호 with checksum), Foreigner Registration Numbers, phone numbers, email addresses, credit cards (Luhn), Korean bank accounts, passport numbers, and Business Registration Numbers (사업자등록번호 with checksum).
   - **Binary Threat Scanner (`threat-scan`)**: Flags embedded `Scripts/*`, HML `<SCRIPTCODE>`, external OLE links, suspicious external URLs, zip-slip paths, and high decompression ratios.
2. **Irreversible Redaction (`redact`)**:
   - Replaces matching literal/regex patterns, detected PII classes, named fields, or page-coordinate regions across body paragraphs, table cells, headers/footers, footnotes/endnotes, textboxes, and metadata with a redaction token (e.g., `[REDACTED]` or `█` blocks).
   - **Security Invariant**: Must permanently remove the redacted plaintext from `PARA_TEXT`, `PrvText`, `DocumentSummary`, `raw_stream` seals (forcing re-serialization), and undo history — never merely draw an opaque rectangle over retained text.
   - Emits `RedactionReport` (occurrence counts per scope + cryptographic pre/post SHA-256 hashes for audit disclosure).
3. **Sanitization (`sanitize`)**:
   - Configurable toggles: `strip_metadata`, `strip_author_history`, `strip_track_changes` (accept or drop revisions), `strip_comments_and_memos`, `strip_hidden_text`, `strip_scripts`, `strip_external_links`, `strip_previews`, `clear_fields`, `strip_headers_footers`, `prune_unreferenced_bin_data`. Forces full clean re-serialization so raw byte streams retain zero deleted artifacts.

### 4.4 Structural Diff, Patch & 3-Way Merge (`docdiff`)
- **Structural Diff (`diff_documents(left, right, options)`)**:
  - Walks canonical `NodePath` (`Metadata`, `DocInfo`, `Section(s)`, `Paragraph(p)`, `Table(t)/Row(r)/Cell(c)`, `Field(f)`, `Control(k)`, `BinData(id)`).
  - Aligns paragraphs and table rows via Myers/LCS diff (supporting `ignore_whitespace` and `ignore_formatting` options) to distinguish `Added`, `Removed`, `ModifiedText`, `ModifiedStyle`, `Moved`, and `TableStructureChanged`.
  - Emits machine-readable `DocumentDiff` JSON + concise summary counts + optional `RenderDiff` pixel/SSIM comparison report.
- **Deterministic Patch & 3-Way Merge (`merge_documents(base, ours, theirs, policy)`)**:
  - Computes `patch_ours = diff(base, ours)` and `patch_theirs = diff(base, theirs)`.
  - Applies non-overlapping edits cleanly across disjoint paragraphs, table cells, fields, and metadata.
  - Detects overlapping conflicts on the same `NodePath` (text collision, incompatible table structural resize, divergent style edits) and resolves according to `ConflictPolicy`: `FailOnConflict` (returns structured `MergeConflict` list with `base`/`ours`/`theirs` values), `PreferOurs`, `PreferTheirs`, or `MarkInline` (emits TrackChange or conflict markers).

---

## 5. CLI, WASM API, TypeScript SDK & MCP Server Specifications

### 5.1 CLI (`hwp2x`) Contract & Complete Subcommand Catalog
- **Standardized Exit Codes**:
  - `0`: Success.
  - `1`: Runtime error (I/O, parse, decrypt, render, serialization failure).
  - `2`: Usage / argument / invalid range error.
  - `3`: Verification / assertion / diff / strict-anomaly failure (`validate --strict`, `diff --fail-on-diff`, `render-diff --threshold`, `threat-scan --fail-on-finding`).
  - `4`: Page-count verification mismatch (`--verify-pages`).
- **Global Flags**: `--json` (structured envelope `{ ok, command, data, warnings, error }`), `--password-stdin`, `--output-password-stdin`, `--profile <screen|print>`, `--quiet`, `--verbose`.
- **Complete Subcommand Catalog**:
  - *Inspect & Query*: `info`, `inspect [hidden-text|injection|unicode|watermark|pii|all]`, `validate [--profile structural|gov|a11y] [--strict]`, `search`, `query [--explain] [--ranked]`, `fields`, `bookmarks`, `charts`, `headers-footers`, `word-count`, `digest`, `extract-data`, `capabilities [--mcp]`.
  - *Export & Render*: `to-text` / `export-text`, `to-markdown` / `export-markdown`, `to-html`, `export-tables`, `table-to-csv`, `chart-to-csv`, `export-svg`, `export-png`, `export-pdf`, `export-render-tree`, `export-structure`, `export-doclang`, `export-llm`, `thumbnail`.
  - *Convert & Create*: `convert` (HWP5 ↔ HWPX ↔ HML), `import-pdf [--mode fidelity|editable] [--source-pages ...]`, `build-doclang` (compile `doclang` file → `.hwp`/`.hwpx`), `extract-pages`, `init-sample`, `csv-to-table`, `csv-to-chart`.
  - *Edit & Security*: `edit <subcommand>` (`fill-fields`, `replace-text`, `set-cell`, `insert-paragraph`, `delete-paragraph`, `insert-row`, `delete-row`, `insert-col`, `delete-col`, `merge-cells`, `split-cell`, `apply-char-format`, `apply-para-format`, `insert-picture`, `insert-equation`, `recalc`), `fill-fields` (top-level alias), `redact`, `sanitize`, `threat-scan`, `merge <base> <ours> <theirs>`.
  - *Diagnostics, Diff & Automation*: `dump`, `dump-pages`, `dump-records`, `dump-extents`, `diff` / `ir-diff`, `render-diff`, `layout-anomaly`, `verify`, `bench`, `corpus-test`, `batch <convert|fill|search|extract-data>`, `mcp-serve`.

### 5.2 WASM API (`HwpDocument`, `HwpViewer` & `PdfImportSession`)
Exposed via `wasm-bindgen` for zero-backend browser & Node.js execution:
- **Lifecycle & I/O**: `new(bytes)`, `fromBytesWithPassword(bytes, password)`, `createBlank()`, `createSample()`, `fromDocLang(source)`, `importPdf(bytes, optionsJson)`, `getPdfImportCapabilities()`, `exportHwp()`, `exportHwpWithPassword(pw)`, `exportHwpx()`, `exportHwpxWithPassword(pw)`, `exportHml()`, `exportPdf()`, `free()`.
- **Rendering, Viewport & Tile Pipeline**: `pageCount()`, `revision()`, `dirtyPagesJson()`, `getPageInfo(page)`, `renderPageSvg(page, profile?)`, `getPageLayerTree(page, profile?)`, `renderPageTileRgba(page, x, y, w, h, dpi)` (tiled rasterization for high-zoom canvases), `setViewportPageRange(start, end)` (deferred pagination priority), `setDpi(dpi)`, `setDisplayOptions(json)` (show paragraph marks, control codes, transparent borders, pictures, dim master pages), `clearRenderCaches()`.
- **Interactive Editing, `hwpctl` & History**: `executeCommandJson(cmdJson)`, `executeBatchJson(cmdsJson)`, `beginTransaction(label)`, `commitTransaction()`, `rollbackTransaction()`, `runHwpCtlAction(actionId, psetJson?)`, `undo()`, `redo()`, `canUndo()`, `canRedo()`, `drainEventsJson()`.
- **Cursor, Selection, Hit-Test & Clipboard**: `hitTest(page, xHu, yHu)`, `getCursorRect(caretJson)`, `getSelectionRects(startJson, endJson)`, `getCaretStops(targetJson)`, `moveCaret(caretJson, motion, preferredX?)`, `getTableCellBboxes(page, tableId?)`, `copySelection(startJson, endJson)`, `pasteInternal(targetJson)`, `pasteHtml(targetJson, html)`.
- **Font Environment**: `setFontEnvironment(envJson)` (`substitutions`, `trueTypeFaces`, `glyphFallbacks`), `registerFontBytes(family, bytes, faceIndex?)`, `getMissingFontsJson()`.
- **Query, Security & Validation**: `infoJson()`, `searchJson(query)`, `runQueryJson(exprJson, optionsJson?)`, `fieldListJson()`, `getFieldText(name)`, `putFieldText(name, text)`, `toPlainText()`, `toMarkdown()`, `toHtml()`, `toDocLang()`, `validateJson(profile?)`, `inspectSecurityJson()`, `redactJson(optionsJson)`, `sanitizeJson(optionsJson)`.

### 5.3 TypeScript SDK (`@hwp2x/core` & `@hwp2x/editor`)
- **`@hwp2x/core`**:
  - Re-exports `init`, `HwpDocument`, `PdfImportSession` (Web Worker wrapper with progress/cancel events), `replayPageLayerTree(ctx, tree, options)` (Canvas2D + optional CanvasKit replayer strictly honoring the 4-plane order `Background → BehindText → Flow → InFrontOfText`), `createHwpCtl(doc, onMutate?)`, typed `EditCommand` builders, `QueryBuilder`, and complete `.d.ts` interfaces for all JSON payloads (`DocumentInfo`, `PageLayerTree`, `HitTestResult`, `CursorRect`, `SelectionRect`, `ValidationReport`, `DocumentDiff`, `InspectReport`, `RedactionReport`).
- **`@hwp2x/editor`**:
  - `createEditor(target: string | HTMLElement, options?: CreateEditorOptions) -> Promise<EmbeddedHwp2xEditor>`:
    - `CreateEditorOptions`: `studioUrl`, `renderer: 'canvas2d' | 'canvaskit' | 'svg' | 'auto'`, `initialBytes`, `password`, `readOnly`, `locale: 'ko' | 'en'`, `theme: 'light' | 'dark' | 'system'`, `toolbar: 'full' | 'compact' | 'none'`, `height`, `fontUrls`.
    - `EmbeddedHwp2xEditor` methods: `openBytes(bytes, fileName?, password?)`, `loadDocLang(src)`, `putFieldText(name, text)`, `getFieldList()`, `executeCommand(cmd)`, `runAction(actionId, pset?)`, `undo()`, `redo()`, `goToPage(page)`, `setZoom(scale)`, `requestExport(format: 'hwp' | 'hwpx' | 'hml' | 'pdf' | 'svg' | 'markdown')`, `on(event: 'ready' | 'change' | 'selection' | 'pageChange' | 'error', handler)`, `destroy()`.
    - Versioned `postMessage` envelope `{ channel: 'hwp2x-editor-v1', reqId?, type, payload }` with explicit origin validation option (`targetOrigin`).

### 5.4 MCP Server (`hwp2x mcp-serve`) Specification
- **Transport & Manifest**: JSON-RPC 2.0 over stdio (`initialize`, `tools/list`, `tools/call`, `resources/list`, `resources/read`, `ping`). Single-source manifest invariant: `hwp2x capabilities --mcp` and `tools/list` return identical tool names, JSON Schemas, and annotations (`readOnlyHint`, `destructiveHint`, `idempotentHint`).
- **3-Layer Error Semantics**:
  1. JSON-RPC protocol error (`code: -32600..-32603`): malformed JSON-RPC or unknown tool name.
  2. Tool execution error (`isError: true`): I/O failure, parse error, wrong password, out-of-bounds edit.
  3. Structured negative finding (`isError: false`): valid query/check yielding a negative domain result (e.g., `valid: false`, `identical: false`, `findings: [...]`).
- **Cursor Pagination & MCP Resources**: Large query/table/text responses support opaque `cursor` + `limit` pagination; open sessions expose read-only resources `hwp://session/{session_id}/info`, `hwp://session/{session_id}/structure`, `hwp://session/{session_id}/page/{n}/svg`.
- **Complete MCP Tool Catalog (35 Core Tools)**:
  - *Stateless Read, Query & Inspect (12)*: `hwp_info`, `hwp_search`, `hwp_query`, `hwp_fields`, `hwp_extract_tables`, `hwp_extract_data`, `hwp_to_text`, `hwp_to_markdown`, `hwp_to_html`, `hwp_validate`, `hwp_inspect_security`, `hwp_diff`.
  - *Stateless Export, Convert & Transform (11)*: `hwp_export_svg`, `hwp_export_png`, `hwp_export_pdf`, `hwp_export_doclang`, `hwp_convert`, `hwp_import_pdf`, `hwp_build_doclang`, `hwp_fill_fields`, `hwp_replace_text`, `hwp_redact`, `hwp_sanitize`.
  - *Stateful Session & Workspace Tools (12)*: `hwp_open` (loads file or creates blank/doclang session, returns `session_id`), `hwp_close`, `hwp_ws_list` (lists active sessions & dirty flags), `hwp_doc_info`, `hwp_doc_structure`, `hwp_doc_search`, `hwp_doc_tables`, `hwp_doc_edit` (executes `EditCommand` or batch), `hwp_doc_hwpctl`, `hwp_doc_set_cell`, `hwp_doc_fill_fields`, `hwp_doc_recalc`, `hwp_doc_render_page`, `hwp_doc_save` (persists HWP5/HWPX/HML/PDF with optional password & atomic rename).

---

## 6. Clean-Room Gap Matrix (`hwp2x` Baseline vs. Target Spec)

| Priority | Subsystem | Baseline `hwp2x` State | Concrete Gaps to Close |
| :--- | :--- | :--- | :--- |
| **P0** | **`DocumentCore` Commands & History (`src/document_core/`)** | 13 `EditCommand` variants (basic text, para, char/para shape, table insert/row/cell, field, equation, recalc); full-document clone undo/redo; revision-keyed `LayoutCache`. | Expand to full command catalog (split/merge/move/indent para, nested `CellPath` edits, table col insert/delete, merge/split cells, resize/style/borders/formulas, pictures/shapes/textboxes/charts/footnotes/headers-footers/hyperlinks/bookmarks/memos/track-changes/page-setup); add atomic transaction batching (`begin`/`commit`/`rollback`), delta-based undo with undo-safe `BinData` pruning, dirty-page incremental invalidation, and full cursor/selection/hit-test geometry API. |
| **P0** | **Table Formula Engine (`src/document_core/table_calc.rs`)** | Supports `A1`, `A1:C5`, `ABOVE`/`BELOW`/`LEFT`/`RIGHT`, basic arithmetic, 14 functions (`SUM`, `AVG`/`AVERAGE`, `COUNT`, `MIN`, `MAX`, `PROD`/`PRODUCT`, `MEDIAN`, `ROUND`, `INT`, `ABS`, `SQRT`, `IF`). | Add `$A$1` locks, comparison/logical/`^`/`%`/`&` operators, 30+ missing functions (`COUNTA`, `STDEV`/`P`, `VAR`/`P`, `RANK`, `PERCENT`, `ROUNDUP`, `ROUNDDOWN`, `TRUNC`, `FLOOR`, `CEILING`, `POW`/`POWER`, `MOD`, `SIGN`, `EXP`, `LN`, `LOG`/`10`, trig `SIN..ATAN`/`RADIAN`/`DEGTORAD`/`RADTODEG`, `AND`/`OR`/`NOT`, `SUMIF`/`COUNTIF`/`AVERAGEIF`, text `LEFT`/`RIGHT`/`MID`/`LEN`/`CONCAT`/`UPPER`/`LOWER`/`TRIM`, date `TODAY`/`NOW`/`YEAR`/`MONTH`/`DAY`), topological DAG evaluation with explicit `#CYCLE!`/`#REF!`/`#DIV/0!`/`#VALUE!`/`#NAME?`/`#NUM!` tokens, and Korean currency/number format preservation. |
| **P1** | **`hwpctl` & `doclang` DSL (`document_core/hwpctl.rs`, `builder.rs`)** | 30 `hwpctl` actions; fluent Rust `DocumentBuilder` API; no declarative text `doclang` parser or semantic `DocLang`/OTSL exporter. | Expand `hwpctl` to 60+ actions (nested cell blocks, styles, pictures, shapes, footnotes, headers/footers, captions, find/replace, `MoveToField`/`GetPos`/`SetPos`/`SelectText`); build full declarative `doclang` markup parser (frontmatter, headings, styled runs, lists, spanned/formula tables, LaTeX→eqedit equations, charts, images, callouts, headers/footers, breaks, `{{var}}`/`{{#each}}` templates) + semantic `DocLang`/OTSL exporter with `LossReport`. |
| **P1** | **Query Optimizer v3 (`document_core/query_optimizer.rs`)** | Has BitSet, trigram + token + field indexes, `QueryPlanner`, `EXPLAIN`, LRU `QueryCache`, and basic scoring (`TextContains`, `ExactToken`, `FieldEquals`, `InSection`, `InTable`, `HasEquation`, `And`/`Or`/`Not`). | Add `RegexMatch` (with literal-anchor trigram acceleration), `StyleMatches` (inverted style index), `OnPage`/`SpatialIntersects` (page bounding-box index), `HasControl`, full BM25 (`k1`/`b`) scoring + snippet extraction, and `dsel` selector string parser. |
| **P1** | **Validator, Security/Sanitize & Diff/Merge (`validator/`, `document_core/security.rs`, `queries.rs`)** | 12 structural/gov validator rules; basic literal/regex redaction & metadata/field/HF sanitize; simple paragraph/table/field `diff_documents` + PNG `render_diff`. | Add full Public-Official (`GOV-001..007`) and Accessibility (`A11Y-001..006`) profiles; add Hidden-Text, Prompt-Injection, Unicode-Deception/Homoglyph, Watermark/Stego, Korean PII (RRN/BRN/phone/card/bank), and Binary Threat scanners; enforce raw-stream seal clearing on redact/sanitize; upgrade `docdiff` to LCS/Myers `NodePath` diff + deterministic Patch & 3-Way Merge (`base`/`ours`/`theirs`) with conflict policies. |
| **P1** | **CLI (`src/main.rs`) & MCP Server (`src/mcp/mod.rs`)** | 22 CLI commands (basic exit codes); 19 MCP tools (stateless + 7 session tools). | Standardize CLI exit codes `0/1/2/3/4` & `--json` envelope, add `--password-stdin`/`--output-password-stdin`, full `edit` subcommand tree, `table-to-csv`/`csv-to-table`, `chart-to-csv`/`csv-to-chart`, `export-doclang`/`build-doclang`, `extract-pages`, `threat-scan`, `merge`, `batch`, `capabilities --mcp`; expand MCP to 35+ tools from a single unified manifest, 3-layer error contract, `hwp://session/...` resources, and cursor pagination. |
| **P1** | **WASM API & TypeScript SDK (`src/wasm_api.rs`, `npm/core`, `npm/editor`)** | 23 WASM methods (`new`, `import_pdf`, `render_page_svg`, `get_page_layer_tree`, `execute_command_json`, `run_hwpctl_action`, `undo`/`redo`, exports); minimal `@hwp2x/core` & iframe `@hwp2x/editor`. | Expose interactive editing, hit-test/cursor/selection geometry, tiled rasterization, deferred viewport pagination, dirty-page queries, font registration, clipboard/HTML paste, transactions, security/redact/diff in WASM; upgrade `@hwp2x/editor` with full versioned `postMessage` protocol, event subscriptions, toolbar/theme/locale/readonly options, and Web Worker `PdfImportSession`. |
