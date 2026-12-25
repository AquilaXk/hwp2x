# Engineering Specification (Campaign 2): WYSIWYG Editor Kernel, Query Optimizer v4, DX / Template / Diagnostics & Surgical In-Place Serializers

> **Scope & Design Principles**  
> This document is an independent engineering specification for Campaign 2 of `hwp2x`. It defines architectural contracts, state machines, invariants, algorithmic complexity targets, public API contracts, and edge-case matrices for four core subsystems:
> 1. **Real-Time WYSIWYG Editor Kernel** (`src/document_core/editor/` + WASM/TS bridge extensions)
> 2. **Query Optimizer v4** (`src/document_core/query_opt/`)
> 3. **DX Ergonomics, Production Template Engine & Actionable Diagnostics** (`src/dx/`)
> 4. **Lossless Surgical In-Place Patching Serializers & Complete Multi-Format Encoder Parity** (`src/serializer/patch/` + `hwp5`, `hwpx`, `hml`, `hwp3`)
>
> Zero source code, comments, or numeric lookup tables from external implementations are reproduced. All requirements extend the baseline established in `CORE_API_CLI_SPEC.md` and `PARSER_SERIALIZER_SPEC.md` without breaking existing `DocumentCore`, `DocumentLossless`, CLI, MCP, or WASM contracts.

---

## 0. Current Baseline & Campaign 2 Gap Summary

An audit of the current `hwp2x` codebase establishes the exact baseline upon which Campaign 2 builds:

| Subsystem | Current Baseline | Campaign 2 Engineering Gaps Closed by This Spec |
| :--- | :--- | :--- |
| **Interactive Editor (`document_core/`)** | `DocumentCore` CQRS commands, `hit_test.rs` (`CaretPos(section, para, char_offset)` body-only heuristic run matching), `layout_cache.rs` (page-level `DirtyRegion`), `hwpctl.rs` (105 actions), `table_calc.rs` (60+ functions). | No dedicated `editor/` kernel: missing container-universal cursor (`CellPath`/HeaderFooter/Note/TextBox/Caption), UTF-8/UTF-16/grapheme coordinate translation, soft-wrap caret affinity, multi-range & merged-cell `CellRange` selection, live Korean IME composition session, bidirectional rich clipboard codec, smart Enter/Backspace/Tab/Delete structural editing, 256×256 dirty-tile bitmasks, floating-object 8-point + rotate handle geometry, live TOC & Korean document stats. |
| **Query Engine (`query_optimizer.rs`)** | Query Optimizer v3: flat dense `BitSet(Vec<u64>)`, trigram/token/positional/style/spatial indexes, BM25, bounded regex, logical rewrite, LRU `QueryCache`, `ExplainPlan`. | Dense `BitSet` per trigram scales poorly on large documents; no Roaring-style hybrid compressed containers (`Array`/`8 KiB Bitmap`/`Run-Length`); no B-Tree/sorted-run numeric range index; no compact UTF-8 + Hangul Jamo/Choseong prefix trie for autocomplete; no histogram selectivity estimator or SoA columnar residual filter pushdown; no adaptive LRU+LFU cache; no `EXPLAIN ANALYZE` nanosecond operator telemetry; no fluent `doc.find()` DX. |
| **DX, Templates & Diagnostics (`lib.rs`, `error.rs`, `doclang.rs`)** | `Hwp2xError` + `DiagnosticContext`, basic `parse_doclang_with_vars` string substitution, top-level re-exports in `lib.rs`. | No `prelude::*` or unified `HwpDoc` ergonomic facade; no production template engine (`{{#if}}`/`{{#each}}`/filters/table row cloning/image slots/auto formula recalculation/dry-run validation); no structured `HwpDiagnostic` codes (`HWP2X-E001..`), bilingual EN/KO messages, Damerau-Levenshtein `did_you_mean` suggestions, or ANSI/JSON pretty-printer. |
| **Serializers (`serializer/`)** | Full-rewrite deterministic serializers for `HWP 5.0`, `HWPX`, `HML 2.x`, `HWP 3.x`, `HTML`, `Markdown`; `RecordSeal`/`DocInfoSeal`/`SectionSeal` defined in `model/preservation.rs`. | No surgical in-place ZIP patcher for HWPX (always re-emits all XML/media entries, losing untouched ZIP raw streams & `ho:*`/unknown namespace fidelity); no surgical CFB/stream/record/paragraph patcher for HWP 5.0; `BinDataBytes::LazyZipEntry` emits empty bytes; no password-encrypted HWP 5.0 (`EncryptVersion=4`) or HWPX (ODF 1.2) write path; incomplete HML/HWP3/HWP5/HWPX encoders for several `model::` controls, shapes, track changes, and OLE CLSIDs. |

---

## 1. Real-Time WYSIWYG Editor Kernel (`src/document_core/editor/`)

### 1.1 Module Decomposition & Architectural Invariants

The editor kernel wraps or attaches to `DocumentCore` as a stateful, deterministic, `Send`, WASM-safe interactive editing controller (`EditorSession` / `EditorKernel`) organized into focused submodules:

- `editor/mod.rs`: `EditorSession` state machine coordinating `DocumentCore`, selection state, IME composition session, clipboard history/codec, viewport state, and editor events.
- `editor/cursor.rs`: Container-universal addressing (`EditorTarget`, `CellPath`), UTF-8 / UTF-16 / Unicode Extended Grapheme Cluster (UAX #29) offset translation, logical-vs-raw control-slot mapping, and soft-wrap caret affinity.
- `editor/selection.rs`: Multi-range text selection (`SelectionSet`), rectangular table cell selection (`CellRange`), merged-cell bounding closure, and selection rectangle projection.
- `editor/ime.rs`: Live Korean/CJK IME composition session (`ImeComposition`) with inline preview decorations, clause underlines, zero undo-stack pollution, and mid-composition interruption rules.
- `editor/clipboard.rs`: Bidirectional rich clipboard codec (`Html5`, `GfmMarkdown`, `Rtf`, `PlainText`, `InternalHwpxFragment`) plus foreign-document `DocInfo`/style/`BinData` remapping.
- `editor/smart_edit.rs`: Context-aware structural editing commands (`SmartEnter`, `SmartBackspace`, `SmartDelete`, `SmartTab`, `SmartShiftTab`) across headings, lists, tables, float anchors, and field boundaries.
- `editor/viewport.rs`: Real-time viewport window queries, deferred pagination budgets, 256×256 dirty tile bitmasks, floating object hit-testing & 8-point resize/rotate handle geometry, live TOC extraction, and document statistics.

**Core Invariants**:
1. **Single Source of Truth**: All persistent mutations commit through `DocumentCore` transactions so `revision`, `UndoStack`, `DocumentEvent`, and `LayoutCache` remain strictly synchronized. Transient UI state (active IME preedit buffer, hover handle, drag preview, preferred caret X column) lives purely inside `EditorSession` and never mutates the underlying `Document` until committed.
2. **Coordinate Safety**: Every cursor or selection mutation validates and clamps offsets onto valid UAX #29 Extended Grapheme Cluster boundaries that do not split UTF-8 multi-byte sequences, UTF-16 surrogate pairs, or 8-code-unit HWP inline control slots.
3. **Zero Wall-Clock Non-Determinism**: All state transitions, coalescing timestamps (caller-injected `now_ms: u64`), and geometry calculations are deterministic and WASM-compatible.

---

### 1.2 Grapheme-Cluster, UTF-16 & UTF-8 Cursor Addressing and Caret Affinity

#### A. Universal Container Addressing (`EditorPosition`)
An `EditorPosition` uniquely identifies any editable caret location anywhere in the document tree:

| Field | Type / Semantics |
| :--- | :--- |
| `container` | `EditorContainer`: `Body { section }`, `TableCell { section, para, cell_path: Vec<CellStep>, cell_para }` (supports arbitrary nesting depth via `CellStep { control_idx, row, col }`), `HeaderFooter { section, is_footer, apply_to, para }`, `Note { section, para, control_idx, is_endnote, note_para }`, `TextBox { section, para, control_idx, sub_para }`, or `Caption { section, para, control_idx, sub_para }`. |
| `offset` | Logical UTF-8 byte offset within the target paragraph's canonical editable text stream (always on a valid grapheme-cluster boundary). |
| `affinity` | `CaretAffinity`: `Leading` (downstream — associated with the character *following* `offset`, placed at the start of the next visual line on a soft wrap) or `Trailing` (upstream — associated with the character *preceding* `offset`, placed at the end of the preceding visual line on a soft wrap). |
| `preferred_x` | Optional remembered horizontal coordinate (in CSS/layout px or HWPUNIT) preserved across consecutive vertical (`LineUp` / `LineDown` / `PageUp` / `PageDown`) movements and cleared on any horizontal movement or edit. |

#### B. Tri-Space Coordinate Translation (`Utf8` ↔ `Utf16` ↔ `Grapheme` ↔ `RawParaText`)
Browser DOM/WASM hosts and IME APIs operate in UTF-16 code units, Rust strings operate in UTF-8 bytes, users navigate by Extended Grapheme Clusters (UAX #29), and HWP 5.0 `PARA_TEXT` stores 8-unit extended control tokens (`0x0001..0x0017`, `0x0009` TAB) alongside UTF-16 text. `editor/cursor.rs` MUST maintain exact bijective conversion utilities per paragraph:

1. **Logical Text Stream vs. Raw Control-Slot Stream**:
   - In the *logical* editable stream, every inline text character occupies its natural UTF-8/UTF-16 width, while each atomic inline object (inline `Table`, `Picture`, `Equation`, `Shape`, `Tab`, `LineBreak`, `Footnote` marker, `Ruby`, `CharOverlap`) occupies **1 logical object slot** (1 caret stop) rather than exposing its 8 internal HWP5 `u16` wire units.
   - Zero-width structural/anchoring controls (`SectionDef`, `ColumnDef`, `HeaderFooter`, `PageNumPos`, `PageHiding`, `Bookmark` marker, `FieldBegin`/`FieldEnd` wrappers) occupy **0 caret stops** in the logical editable stream so arrow keys never stall on invisible anchors, while `logical_to_raw_utf16` and `raw_utf16_to_logical` map cleanly to `PARA_TEXT` / `PARA_CHAR_SHAPE` offsets during edits and serialization.
2. **Grapheme Cluster Boundaries (UAX #29)**:
   - Cursor stepping (`Left`, `Right`), `Backspace`, and `Delete` MUST step by Extended Grapheme Clusters so:
     - Composed Hangul syllables (`U+AC00..U+D7A3`) step as 1 cluster.
     - Decomposed Hangul Jamo sequences (`L+ V+ T*`, e.g., macOS NFD paste or Old Hangul) step as 1 cluster on cursor navigation (while `Backspace` on decomposed Jamo optionally strips one trailing Jamo or the whole cluster according to `backspace_decomposes_jamo` option; default is 1 cluster for committed text, Jamo-by-Jamo during active IME composition).
     - Emoji ZWJ sequences (`👨‍👩‍👧‍👦`), regional indicator flags (`🇰🇷`), skin-tone modifiers, variation selectors (`FE0F`), and Latin base + combining diacritics (`e` + `U+0301`) step atomically as 1 cluster without producing lone surrogates or orphaned combining marks.
3. **Soft-Wrap Caret Affinity Resolution**:
   - Suppose a paragraph wraps softly between visual line $L_k$ (covering logical offsets `[a, b)`) and line $L_{k+1}$ (covering `[b, c)`). Offset `b` exists at TWO distinct visual locations:
     - `(offset = b, affinity = Trailing)` → visual right/end edge of line $L_k$.
     - `(offset = b, affinity = Leading)` → visual left/start edge of line $L_{k+1}$.
   - **Hit-test rule**: Clicking past the rightmost glyph on line $L_k$ produces `(b, Trailing)`. Clicking before the leftmost glyph on line $L_{k+1}$ produces `(b, Leading)`.
   - **Keyboard motion rules**:
     - `LineEnd` on $L_k$ lands on `(b, Trailing)`.
     - `LineHome` on $L_{k+1}$ lands on `(b, Leading)`.
     - `Right` from `(b - step, Leading)` across the wrap boundary lands on `(b, Trailing)` or advances directly onto `(b, Leading)` per configurable `wrap_boundary_stop` mode (default: single-press advances from end-of-$L_k$ to start-of-$L_{k+1}$ without requiring a phantom double arrow press, while preserving `Trailing` when explicitly placed via `LineEnd` or pointer click).
     - `LineUp` / `LineDown` resolves visual X against `preferred_x` on the adjacent visual line (staying within the same cell/column/textbox, or crossing out of a table cell into the vertically adjacent row's cell matching X, or into the surrounding body paragraph when leaving row 0 upward or last row downward).
   - **BiDi (RTL/LTR mixed) runs**: Caret geometry queries `VisualGlyphBox.is_rtl` so `Leading` maps to the visual right edge of an RTL run and `Trailing` maps to the visual left edge.
   - **Vertical Writing (`tategaki`)**: When a section or table cell has vertical text direction, `CaretRect` reports `is_vertical: true`, swaps primary/cross axes (`width` = line height, `height` = 1.5–2.0 px caret bar), and rotates arrow semantics (`Down`/`Up` advance along text flow; `Left`/`Right` step across vertical columns).

#### C. Edge-Case Matrix for Cursor Navigation
- **Empty paragraph**: Has exactly 1 caret stop at `offset = 0`, using paragraph's default `CharShape` height and alignment (`Left` → left margin + first-line indent; `Center` → horizontal center; `Right` → right edge).
- **Paragraph containing only an inline Table or Picture**: Caret can sit immediately *before* (`offset = 0`) or *after* (`offset = 1`) the inline object; `Right` from `offset = 0` before an inline table either enters `(row=0, col=0, para=0, offset=0)` (HWP table-entry behavior) or steps past it when `step_into_tables` is disabled.
- **Merged table cells**: Horizontal `Left`/`Right` and vertical `Up`/`Down` arrow stepping across a table MUST resolve logical grid coordinates through the cell ownership matrix so entering a `col_span > 1` or `row_span > 1` cell always targets its top-left anchor `(anchor_row, anchor_col)` and never visits covered shadow slots twice.
- **ClickHere / Hyperlink fields**: Caret enters editable ClickHere text cleanly; cursor rect inside a field reports `active_field_id` so UI toolbars can highlight active field metadata.

---

### 1.3 Multi-Range & Rectangular Table Cell Selection

#### A. Unified Selection Model (`EditorSelection`)
`EditorSession` supports three mutually exclusive active selection modes:

1. **Text Selection (`SelectionSet`)**:
   - Holds a non-empty list of `TextSelectionRange { anchor: EditorPosition, focus: EditorPosition }`, with index `0` designated the **primary range**.
   - Supports **multi-range (disjoint) selections** created via `Ctrl/Cmd + Drag` or `AddSelectionRange` (e.g., multi-cursor batch formatting, multi-find-all select, simultaneous editing).
   - **Normalization Invariant**: Whenever a range is added or extended, overlapping or adjacent ranges within the same container are merged in canonical document order; primary range index is updated accordingly. Any mutation across multiple ranges executes in **reverse document order** inside a single atomic `DocumentCore` transaction so earlier offsets are never invalidated by later insertions/deletions.
   - Backward selections (`focus < anchor`) preserve distinct `anchor` and `focus` so `Shift+Arrow` continues shrinking/expanding from `focus` without flipping the anchor.
2. **Rectangular Table Cell Selection (`CellRange`)**:
   - Represents a contiguous rectangular grid region inside a specific table identified by `table_path: TableAddress` (`section`, `para`, `cell_path_prefix`, `control_idx`):
     - `anchor_cell: (usize, usize)` (top-left anchor of the cell where selection started)
     - `focus_cell: (usize, usize)` (top-left anchor of the cell currently under cursor/keyboard focus)
     - `resolved_bounds: GridRect { min_row, max_row, min_col, max_col }` (inclusive 0-based grid rectangle)
     - `covered_anchors: Vec<(usize, usize)>` (sorted unique top-left anchors of all cells intersecting `resolved_bounds`).
   - **Merged-Cell Closure Algorithm (Fixed-Point Expansion)**:
     - Given raw bounding box `[min_row..=max_row, min_col..=max_col]` formed by `anchor_cell` and `focus_cell`:
       1. Find every cell whose occupied span `[r .. r + row_span, c .. c + col_span)` intersects `[min_row..=max_row, min_col..=max_col]`.
       2. Expand `min_row = min(min_row, r)`, `max_row = max(max_row, r + row_span - 1)`, `min_col = min(min_col, c)`, `max_col = max(max_col, c + col_span - 1)`.
       3. Repeat until a full pass produces zero change in `(min_row, max_row, min_col, max_col)`.
     - **Guarantee**: Terminates in at most `rows + cols` iterations; ensures the resulting `CellRange` NEVER slices a merged cell in half, so `MergeTableCells`, `SetCellBorderFill`, `SetCellShading`, `CopyCellRange`, `DeleteCellContents`, and `EqualizeCellSizes` always operate on a structurally valid rectangular sub-grid.
   - **Trigger & Transition Rules**:
     - Dragging pointer out of one table cell into any sibling cell of the same table automatically transitions from intra-cell `TextSelection` to `CellRange` anchored at the origin cell.
     - Dragging back into the origin cell transitions smoothly back to intra-cell `TextSelection`.
     - `Shift+Click` on another cell in the same table or `F5` (`TableCellBlock` mode) + `Shift+Arrow` extends `CellRange` via the fixed-point closure algorithm.
     - `F5` twice selects the current cell; `F5` three times selects the entire table (`(0, 0)` to `(rows-1, cols-1)`).
     - Typing while a `CellRange` is active clears all covered cells (or replaces the anchor cell per option) and collapses to an editable caret inside `(min_row, min_col)`.
3. **Object Selection (`ObjectSelection`)**:
   - One or more selected floating/inline objects (`Picture`, `Shape`, `TextBox`, `Equation`, `Chart`, `Table` frame, `OLE`, `GroupShape`) supporting `Shift+Click` multi-object selection for alignment, distribution, z-order, and `GroupShapes`.

#### B. Selection Geometry Projection
- `get_selection_rects()` returns:
  - Per-line clipped rectangles for `TextSelection` across multi-line, multi-column, multi-page, header/footer, footnote, and textbox ranges (extending across empty paragraphs with a small visible newline-width indicator, e.g., `0.35 * font_size`).
  - Per-cell bounding boxes (clipped to page slice when a table splits across pages via `CellBreak`/`RowBreak`) for `CellRange`.
  - Bounding frame + 8 resize handles + rotation stem handle for `ObjectSelection`.

---

### 1.4 Live Korean / CJK IME Composition Session

Korean input (2-beolsik / 3-beolsik / mobile Cheonjiin) composes 1–5 Jamo keystrokes into a single evolving Hangul syllable (`ㅎ` → `하` → `한` → `한ㄱ` → `한글`) before committing. Naive editors corrupt the undo stack with every intermediate Jamo state or desync layout coordinates.

#### A. State Machine (`ImeCompositionState`)
`EditorSession` maintains `ime: Option<ImeComposition>`:

| Field | Semantics |
| :--- | :--- |
| `target` | `EditorPosition` where composition began (frozen anchor in the committed `Document`). |
| `replaced_selection` | Optional pre-existing `TextSelectionRange` that was active at `composition_start` (deleted atomically upon `commit`, restored visually untouched if `cancel` occurs before commit). |
| `preedit_text` | Current uncommitted UTF-8 composition string (e.g., `"한"` or multi-character phrase `"한글문"`). |
| `preedit_caret_utf16` | Caret offset within `preedit_text` (UTF-16 code units, matching browser `InputEvent` / native OS IME). |
| `clauses` | `Vec<ImeClause { start_utf16, end_utf16, style: Raw \| ActiveTarget \| Converted }>` for rendering Korean single-char block highlight or Japanese/Chinese multi-clause underline decorations (solid thick underline for active clause, dotted/thin underline for unconverted clauses). |
| `char_shape_id` | Active `CharShape` inherited from the insertion point so the preedit preview matches exact font, size, color, bold/italic, and kerning. |

#### B. Strict Lifecycle Transitions
1. **`composition_start(initial_text?)`**:
   - If a composition is already active, auto-commit the previous composition first.
   - If a non-empty text selection is active, record it in `replaced_selection` (hide its text in the virtual preview layer, do **not** push an undo frame yet).
   - Emit `EditorEvent::CompositionStarted { target }` without incrementing `DocumentCore.revision` or touching `undo_stack`.
2. **`composition_update(text, caret_utf16, clauses?)`**:
   - Replaces `preedit_text`, `preedit_caret_utf16`, and `clauses` in O(1) memory.
   - Triggers **virtual overlay relayout** ONLY on the owning paragraph/line (splicing `preedit_text` virtually into the line-breaker/shaper without mutating the committed `Document` IR or `undo_stack`).
   - Recomputes `CaretRect` (including the IME candidate-window anchor rect `get_ime_candidate_rect()`) and emits `EditorEvent::CompositionUpdated` + dirty tile bitmask for the owning line/page.
   - **Invariant**: `DocumentCore.undo_stack.len()` and `DocumentCore.revision` MUST remain **strictly unchanged** across arbitrarily many `composition_update` calls.
3. **`composition_commit(final_text)`**:
   - Clears `self.ime = None`.
   - If `final_text` is non-empty or `replaced_selection` was present: executes a **single atomic `DocumentCore` transaction** that deletes `replaced_selection` (if any) and inserts `final_text` at `target` with `char_shape_id`, advancing caret to `target + final_text.len()`.
   - Because only `commit` enters `DocumentCore`, pressing `Ctrl+Z` after typing `"한글"` undoes the committed word/syllable cleanly — zero intermediate Jamo states (`ㅎ`, `하`, `한`, `한ㄱ`) ever pollute the undo stack!
4. **`composition_cancel()`**:
   - Clears `self.ime = None`.
   - Restores visual display of any hidden `replaced_selection` and marks the owning paragraph's tiles dirty.
   - **Zero** mutation to `DocumentCore`, `revision`, or `undo_stack`.
5. **Interruption & Safety Edge Cases**:
   - **Pointer click / scroll / blur / `Ctrl+Z` / `Enter` / `Tab` / `Arrow` during active composition**:
     - If `preedit_text` is non-empty, `EditorSession` MUST deterministically finalize via `composition_commit(preedit_text)` BEFORE executing the interrupting command (e.g., `Enter` commits `"한"` and then splits the paragraph immediately after `"한"`; clicking elsewhere commits `"한"` at the old anchor and moves the caret to the clicked location; `Ctrl+Z` cancels or commits-then-undoes per `ime_undo_policy`, default: cancel active preedit without popping prior committed undo frame!).
   - **Rapid Korean syllable rollover**: When OS IME commits syllable 1 (`"한"`) and immediately starts syllable 2 (`"ㄱ"`) within the same frame, the consecutive committed single-syllable transactions coalesce cleanly inside `DocumentCore`'s typing coalescing window (grouped by word/whitespace boundary or idle gap).

---

### 1.5 Bidirectional Rich Clipboard Codec (`editor/clipboard.rs`)

Supports multi-format copy (`ClipboardPayload { internal_hwpx, html, markdown, rtf, plain_text }`) and prioritized paste (`InternalHwpxFragment` > `Html5` > `Rtf` > `GfmMarkdown` > `PlainText`, or explicit `PasteMode::{Default, MatchDestinationStyle, PlainTextOnly, KeepSourceFormatting, TransposeTable}`).

#### A. Copy Serialization (IR Selection → 5 Formats)
Given an active `TextSelection` or `CellRange`:
1. **Internal HWPX Fragment (`application/x-hwp2x-fragment+xml`)**:
   - Extracts the minimal self-contained `DocumentFragment` containing selected paragraphs (clipped at exact start/end offsets with `CharShapeRef` runs rebased to `0`), plus only the referenced `DocInfo` entries (`FaceName`, `CharShape`, `ParaShape`, `BorderFill`, `TabDef`, `NumberingDef`, `BulletDef`, `StyleDef`, `BinData` bytes), stripped of section-level structural controls (`SectionDef`, `HeaderFooter`, `MasterPage`, `PageNumPos`).
   - Preserves inline/nested tables, merged cell spans, formulas, equations (native script), pictures, shapes, ruby/dutmal, bookmarks, hyperlinks, and ClickHere fields losslessly.
2. **HTML5 (`text/html`)**:
   - Wraps fragment in `<!--StartFragment-->...<!--EndFragment-->` markers (Windows/macOS/browser clipboard standard).
   - Maps `CharShape` → inline `<span>` CSS (`font-family`, `font-size`, `font-weight`, `font-style`, `text-decoration`, `color`, `background-color`, `vertical-align` for super/sub).
   - Maps `ParaShape` → `<p>` / `<h1>..<h6>` / `<ul>`/`<ol>` with `text-align`, `margin`, `line-height`, `text-indent`.
   - Maps `Table` → `<table>` with `colspan`, `rowspan`, `border`, cell background, vertical alignment, and `<colgroup>` widths.
   - Maps `Equation` → `<span data-hwp-eq="..." class="hwp-equation">` (carrying both MathML/LaTeX fallback and original equation script attribute for round-trip paste).
   - Maps `Picture` → `<img src="data:image/...;base64,..." width="..." height="..." alt="...">` (bounded by configurable max inline image size budget).
3. **GFM Markdown (`text/markdown`)**:
   - Headings `#..######`, `**bold**`, `*italic*`, `~~strike~~`, `[text](url)`, lists, GFM pipe tables (flattening/approximating spans gracefully), `$...$` / `$$...$$` equations (converted via `eqedit` → LaTeX).
4. **RTF (`text/rtf`)**:
   - Emits valid RTF 1.9 (`{\rtf1\ansi\ansicpg949\uc1 ...}`) with `\fonttbl`, `\colortbl`, Unicode escapes `\uN?` for Hangul/CJK (signed 16-bit code units), `\b`, `\i`, `\ul`, `\strike`, `\fsN` (half-points), `\ql/\qc/\qr/\qj`, `\trowd...\cellx...\intbl...\cell\row` for tables, and `\par` paragraph breaks.
5. **Plain Text (`text/plain`)**:
   - Paragraphs separated by `\n`, table cells separated by `\t` and rows by `\n` (spreadsheet-compatible TSV).

#### B. Paste Deserialization & Foreign Resource Remapping (5 Formats → IR)
1. **Internal HWPX / Foreign Document Paste (`merge_foreign_doc_info`)**:
   - Deduplicates and remaps all incoming `FaceName` (across all 7 script buckets), `BorderFill`, `CharShape`, `TabDef`, `NumberingDef`, `BulletDef`, `ParaShape`, `StyleDef`, and `BinData` IDs into the destination `Document.doc_info` without colliding with existing IDs.
   - Reassigns fresh unique `instance_id` and `field_id` values (scanning destination max IDs first) so pasted tables, fields, and shapes never alias existing controls.
   - Strips illegal section-scoped controls (`SectionDef`, `ColumnDef`, `HeaderFooter`, `MasterPage`) when pasting into a body paragraph or table cell.
   - Enforces `BinData` resource ceiling (rejecting or returning structured diagnostic if embedded media exceeds configured byte budget).
2. **HTML5 Paste**:
   - Sanitizes input (strips `<script>`, `<style>` exploits, event handlers, `javascript:` URLs).
   - Parses block & inline tags (`p`, `div`, `h1..h6`, `br`, `b`/`strong`, `i`/`em`, `u`, `s`/`del`, `sup`, `sub`, `span` CSS colors/sizes/fonts, `a`, `ul`/`ol`/`li` nested lists, `table`/`thead`/`tbody`/`tr`/`th`/`td` with `colspan`/`rowspan` and inline CSS borders/backgrounds, `img` data URIs, `data-hwp-eq` equations).
   - Automatically handles HTML pasted from word processors, spreadsheets, and web browsers (including `mso-*` style hints and `StartFragment`/`EndFragment` slicing).
3. **RTF Paste**:
   - Parses RTF groups, `\fonttbl`, `\colortbl`, `\ucN` skip counts, `\uN` Unicode escapes, `\'hh` CP949/Windows-1252 hex bytes, bold/italic/underline/color/size/alignment, and basic `\trowd` table rows into canonical IR runs/tables.
4. **GFM Markdown Paste**:
   - Parses headings, inline emphasis, links, lists, pipe tables, code spans, and `$...$` / `$$...$$` equations into IR.
5. **Table-to-Table & Transposed Paste Edge Cases**:
   - Pasting an $R \times C$ clipboard `CellRange` (or TSV/HTML table) when the destination caret is inside a table cell:
     - Overwrites target cells `[dest_row .. dest_row + R, dest_col .. dest_col + C)`, auto-expanding the table with new rows/columns if `auto_expand_on_paste` is enabled (or clipping cleanly if disabled).
     - Resolves merged cells in the destination safely (splitting colliding target merges or aborting with diagnostic if protected cells are hit).
   - Supports `CopyTableCellsTransposed` / `PasteTableCellsTransposed` (transposing rows ↔ columns, swapping `col_span` ↔ `row_span`, and rebasing relative formulas).

---

### 1.6 Smart Structural Editing Semantics (`editor/smart_edit.rs`)

Every structural keystroke executes as a single atomic `DocumentCore` transaction with standard HWP / modern word-processor ergonomics:

| Key / Action | Context | Required Exact Behavior & Edge Cases |
| :--- | :--- | :--- |
| **`Enter` (`SmartEnter`)** | **Middle or end of a Heading paragraph** (`heading_kind == Outline` or heading style with `next_style_id`) | At end of heading: inserts a new paragraph using the heading style's `next_style_id` (or Normal Body style) with `heading_kind = None`, rather than perpetuating a blank heading. In the middle of a heading: splits into two paragraphs keeping heading style on the first and applying heading or `next_style_id` per split-heading rule (default: both keep heading style; at offset 0 inserts a blank Normal paragraph *above* and keeps heading intact). |
| **`Enter`** | **List item (`Bullet` or `Number` or `Outline`)** | Non-empty list item: splits paragraph and continues the same list (`heading_kind`, `heading_id`, `heading_level`). **Empty list item**: exits list by resetting `heading_kind = None` and outdenting one level (or returning to Normal body margin if at level 0) — does NOT insert a second empty bullet. |
| **`Enter`** | **Inside a Table Cell** | Splits paragraph inside the cell (`cell_para` → `cell_para + 1`), preserving cell alignment and active `CharShape`, expanding row height if unconstrained, and invalidating cell `LineSeg` / table reflow cache. |
| **`Enter`** | **Empty anchor paragraph immediately holding a `TopAndBottom` or `Square` table/OLE/picture** | Inserts a new empty normal-flow paragraph *after* the anchored object (clearing any inherited float wrap line cache on the new paragraph) rather than duplicating the anchored object or trapping the caret beside the float. |
| **`Backspace` (`SmartBackspace`)** | **Offset > 0 inside paragraph** | Deletes 1 Extended Grapheme Cluster (or 1 atomic inline object: Picture/Equation/Field/Tab/LineBreak). If cursor is immediately after an inline `Table` or `Field`, **first** Backspace selects the object/enters its last cell (configurable `select_object_before_delete`); second Backspace deletes it. |
| **`Backspace`** | **Offset == 0 of a list item or indented paragraph** | **First** converts the list item to a non-list paragraph (or decreases `margin_left`/`indent` by one tab stop); does NOT immediately merge into the preceding paragraph until formatting/list prefix is cleared. |
| **`Backspace`** | **Offset == 0 of a normal paragraph (`para > 0`)** | If preceding paragraph ends with an inline `Table`: moves caret into the last cell's last paragraph end (does NOT destroy the table!). Otherwise merges current paragraph into `para - 1`, preserving `para - 1`'s `ParaShape` (unless `para - 1` is empty, in which case current paragraph's `ParaShape` wins), rebasing all `CharShapeRef`, `RangeTag`, `FieldRange`, and `Control` positions. |
| **`Backspace`** | **Offset == 0 of `cell_para == 0` in a Table Cell** | No-op (never deletes the cell boundary or corrupts the table grid!). If `cell_para > 0`, merges into `cell_para - 1` inside the same cell. |
| **`Backspace`** | **Offset == 0 of paragraph with `page_break_before == true`** | First clears `page_break_before` (removing the manual page break) without merging into the previous paragraph. |
| **`Delete` (`SmartDelete`)** | **End of paragraph (`offset == len`)** | If next paragraph starts with an inline `Table` (and current paragraph is non-empty): no-op or selects the table; if current paragraph is empty and next starts with a table, deletes the empty leading paragraph. Otherwise merges `para + 1` into `para`. Never merges across a table cell boundary (`cell_para == last`). |
| **`Delete`** | **Across block / multi-paragraph / field / table boundaries (non-empty `TextSelection`)** | Deletes all fully contained middle paragraphs/tables, clips start and end paragraphs, merges surviving start and end paragraphs into one, cleans up orphaned `FieldBegin`/`FieldEnd` pairs (preventing unbalanced fields!), and leaves caret at the collapsed start position. |
| **`Delete`** | **Active `CellRange` selection** | Clears all text/controls inside every covered cell in `CellRange` (leaving one empty paragraph per cell with preserved `ParaShape`/`CharShape`/`BorderFill`), without deleting the table structure itself. |
| **`Tab`** | **Offset == 0 of a List item** | Increases list nesting `heading_level` (`0..9` clamped) instead of inserting a literal `\t` character. |
| **`Shift+Tab`** | **Offset == 0 of a List item** | Decreases list nesting `heading_level` (down to `0`; at `0` optionally exits list). |
| **`Tab`** | **Inside a Table Cell** | Moves caret to the next cell in visual reading order (left-to-right, top-to-bottom, skipping covered shadow slots of merged cells) and selects its content (or places caret at start). **Bottom-Right Cell Edge Case**: Pressing `Tab` inside the last logical cell of the last row **automatically appends a new row** cloned from the last row's column structure, `BorderFill`, cell margins, alignment, and default `CharShape` (splitting any `row_span` cleanly by giving the new row `row_span = 1` per column), recalculates any affected `BELOW`/`ABOVE` table formulas, and moves the caret into `(new_last_row, col = 0)`! |
| **`Shift+Tab`** | **Inside a Table Cell** | Moves caret to the previous cell in reading order (stays at `(0, 0)` if already in the first cell). To insert a literal tab inside a table cell, provide explicit `InsertTabInCell` (`Ctrl+Tab` in HWP word processors). |

---

### 1.7 Real-Time Render, Viewport, Handle Geometry, Live TOC & Document Statistics (`editor/viewport.rs`)

#### A. Visible Page Window & Deferred Pagination
- `set_viewport(ViewportState { scroll_y_px, viewport_height_px, zoom_scale, page_gap_px, overscan_pages })`:
  - Computes exact visible page range `[first_visible_page ..= last_visible_page]` plus overscan window `[first_visible.saturating_sub(overscan) ..= min(total-1, last_visible + overscan)]`.
  - Integrates with `LayoutCache` deferred pagination: guarantees visible + overscan pages are laid out synchronously within the frame budget, while trailing pages beyond the overscan window advance incrementally via `step_deferred_pagination(budget_paragraphs)` returning `ViewportLayoutProgress { layout_generation, computed_pages, estimated_total_pages, complete }`.

#### B. 256×256 Dirty Tile Bitmask Queries
Aligned with the Paint IR `TileGrid` contract (256×256 CSS px tiles at active zoom/DPI):
- Each page of pixel dimensions $(W, H)$ partitions into $N_x = \lceil W / 256 \rceil$ columns by $N_y = \lceil H / 256 \rceil$ rows of tiles (`tile_id = ty * N_x + tx`).
- After any edit, IME update, or selection change, `dirty_tile_mask(page_idx, zoom_dpi) -> DirtyTileMask { page_idx, cols, rows, words: Vec<u64>, dirty_rects: Vec<RectPx>, full_page_dirty: bool }` computes the exact minimal bitmask of affected tiles:
  - Intra-line typing or IME preedit: only the tiles intersecting the union of the old and new line bounding boxes (typically 1–3 tiles out of 12–20 on an A4 page!).
  - Selection drag: only tiles intersecting the symmetric difference (XOR) of old vs. new `SelectionRect` sets.
  - Reflow / height change: all tiles from the mutated paragraph's top Y to page bottom (`full_page_dirty` if pagination spills).
- Enables 60fps WASM/Canvas2D incremental repaint where hosts clip and re-replay only set bits in `DirtyTileMask`.

#### C. Floating Object Hit-Test & 8-Point Resize + Rotate Handle Geometry
- `hit_test_scene(page_idx, x_px, y_px, tolerance_px) -> SceneHitTest`:
  - Tests in strict **reverse visual paint order** (`SelectedHandles` → `InFrontOfText` → `Flow / Body / TableCell` → `BehindText` → `HeaderFooter / MasterPage / Background`).
  - Returns one of: `ResizeHandle { obj_id, handle }`, `RotateHandle { obj_id }`, `ObjectBody { obj_id, kind }`, `TableCellBorder { table_id, axis: ColEdge(c) | RowEdge(r) }`, `TextCaret(EditorPosition)`, `Hyperlink { pos, url }`, `FootnoteRef { pos, note_id }`, or `PageMargin`.
- **8-Point Resize & Rotation Handle Geometry (`ObjectHandles`)**:
  - For any selected object with bounding box `(x, y, w, h)` and rotation angle $\theta$ around center $(c_x, c_y) = (x + w/2, y + h/2)$:
    - Computes 8 canonical local control points: `NW (0,0)`, `N (w/2,0)`, `NE (w,0)`, `E (w,h/2)`, `SE (w,h)`, `S (w/2,h)`, `SW (0,h)`, `W (0,h/2)`.
    - Computes 1 rotation handle at local `(w/2, -rotate_stem_px)` (default `rotate_stem_px = 24.0 / zoom_scale`).
    - Transforms all 9 handle centers by rotation matrix $R(\theta)$ around $(c_x, c_y)$ into page coordinates, returning both center `(hx, hy)`, hit-test radius (`handle_hit_px / zoom_scale`), and cursor CSS hint (`nwse-resize`, `ns-resize`, `nesw-resize`, `ew-resize`, `grab`).
  - **Interactive Drag Geometry (`compute_resize_preview` / `compute_rotate_preview`)**:
    - Projects pointer delta into the object's local unrotated frame $R(-\theta)$, keeping the opposite anchor handle stationary in page space so rotated resizing never drifts!
    - Supports `lock_aspect_ratio` (`Shift` drag on corner handles), `resize_from_center` (`Alt` drag), minimum dimension clamping (`>= 100 HWPUNIT`), and angle snapping (15° increments when `Shift` is held during rotation).

#### D. Live Table of Contents (TOC) & Document Statistics
1. **Live TOC (`query_live_toc() -> Vec<TocEntry>`)**:
   - Extracts all paragraphs with `ParaShape.heading_kind == Outline` (levels `0..=8`), heading styles (`개요 1..9` / `Heading 1..9`), or explicit `TitleMark` (`Mtit`), resolves each entry's live 1-based page number from `LayoutCache` (plus `EditorPosition` anchor and rendered outline prefix e.g. `"1.2.1"`), and caches by `revision`.
2. **Real-Time Document Statistics (`query_document_stats() -> DocumentStats`)**:
   - Returns: `page_count`, `section_count`, `paragraph_count`, `non_empty_paragraph_count`, `table_count`, `table_cell_count`, `picture_count`, `equation_count`, `footnote_count`, `endnote_count`, `char_count_with_spaces`, `char_count_without_spaces`, `hangul_syllable_count`, `hanja_count`, `latin_word_count`, `eojeol_count` (Korean whitespace-delimited words, matching the standard `문서 통계 -> 어절` count), `utf16_code_unit_count`, `line_count` (from layout), and `manuscript_pages_200` (`원고지 200자` equivalent = `ceil(char_count_with_spaces / 200)` — a core Korean publishing/gov metric).

---

## 2. Query Optimizer v4 (`src/document_core/query_opt/`)

Query Optimizer v4 replaces v3's flat dense bitsets and linear style scans with a modular, cache-conscious, cost-based columnar query engine organized under `src/document_core/query_opt/`:

- `query_opt/roaring.rs`: Roaring-style Hybrid Compressed BitSet.
- `query_opt/range_index.rs`: B-Tree / Sorted-Run Numeric Range Index.
- `query_opt/prefix_trie.rs`: Compact UTF-8 Radix Trie + Hangul Jamo / Choseong Prefix Index.
- `query_opt/columnar.rs`: Structure-of-Arrays (SoA) Columnar Metadata Store & Histogram Selectivity Catalog.
- `query_opt/cache.rs`: Adaptive LRU+LFU Hybrid Query Cache.
- `query_opt/planner.rs`: Logical Rewriter, Cost-Based Physical Planner, Filter Pushdown, and `EXPLAIN ANALYZE` Executor.
- `query_opt/fluent.rs`: Fluent DX `doc.find()...` Builder API.

Backward compatibility invariant: All existing v3 public types (`QueryExpr`, `QueryOptions`, `QueryResult`, `ExplainPlan`, `Bm25Result`, `BoundedRegex`, `StyleFilter`) remain supported via clean re-exports and adapters.

---

### 2.1 Roaring-Style Hybrid Compressed BitSet (`query_opt/roaring.rs`)

#### A. Data Layout & 3 Container Types
Every posting ID is a `u32` split into:
- **High 16-bit chunk key**: `high = (id >> 16) as u16`
- **Low 16-bit value within chunk**: `low = (id & 0xFFFF) as u16` (universe $2^{16} = 65{,}536$ values per chunk).

`RoaringBitSet` stores chunks in a sorted vector of `(u16, Container)` pairs (binary-searched by `high`, or linear-merged in $O(C_1 + C_2)$ during set operations):

| Container Variant | Representation | Memory Footprint | When Selected |
| :--- | :--- | :--- | :--- |
| **`Array(Vec<u16>)`** | Strictly sorted ascending `u16` array. | $2 \cdot k$ bytes ($k \le 4{,}096$, max 8 KiB). | Sparse chunks with cardinality $k \le 4{,}096$ and not better compressed as runs. |
| **`Bitmap { words: Box<[u64; 1024]>, cardinality: u32 }`** | Fixed 1,024 × `u64` dense bitset (`65,536` bits = exact **8 KiB**), cached `cardinality`. | Fixed 8,192 bytes + 4 bytes. | Dense chunks with cardinality $k > 4{,}096$ and not better compressed as runs. |
| **`Run(Vec<Run16>)`** | Sorted disjoint inclusive intervals `Run16 { start: u16, length_minus_1: u16 }` (representing `[start ..= start + length_minus_1]`). | $4 \cdot r$ bytes ($r$ runs). | Contiguous ranges (e.g., `InSection(s)`, `OnPage(p)`, dense `in_table` runs) whenever $4 \cdot r < \min(2 \cdot k, 8{,}192)$. |

#### B. Automatic Container Promotion, Demotion & Optimization Rules
- **`Array` → `Bitmap` Promotion**: On `insert(val)`, if an `Array` container's length exceeds `4096`, automatically allocate an 8 KiB `Bitmap` and set all 4,097 bits.
- **`Bitmap` → `Array` Demotion**: On `remove(val)` or after bitwise `AND` / `ANDNOT` / `XOR`, if a `Bitmap`'s recomputed `cardinality <= 4096`, automatically demote to a compact `Array` (using `u64::trailing_zeros` / TZCNT bit extraction loop).
- **Run-Length Conversion (`run_optimize()`)**:
  - Scans each `Array` or `Bitmap` to count maximal contiguous runs $r$:
    - For `Array` of size $k$: promote to `Run` iff $2 \cdot r < k$.
    - For `Bitmap` of size $k$: promote to `Run` iff $r \le 2{,}048$ (and $4 \cdot r < 8{,}192$); note a full chunk `[0..=65535]` compresses from 8,192 bytes to just **4 bytes** (1 run)!
    - For `Run`: demote to `Array` if $k \le 4{,}096 \land 2 \cdot r \ge k$, or to `Bitmap` if $k > 4{,}096 \land r > 2{,}048$.
- **Empty Chunk Invariant**: A chunk whose cardinality drops to `0` MUST be removed immediately from the chunk vector so `is_empty()` is $O(1)$ and `PartialEq` is canonical.

#### C. Hardware-Accelerated Bitwise & Iteration Kernels
All operations MUST avoid intermediate full-universe allocations and exploit `u64::count_ones()` (POPCNT) and `u64::trailing_zeros()` (TZCNT/CTZ):
- **Pairwise Operations**: `and(&self, other)`, `or(&self, other)`, `and_not(&self, other)`, `xor(&self, other)`, plus **in-place** variants `and_assign`, `or_assign`, `and_not_assign` and **allocation-free cardinality** `and_cardinality(&self, other) -> u64` (critical for cost estimation!).
- **Container × Container Dispatch Matrix (all 9 combinations)**:
  - `Bitmap ∩ Bitmap`: 1,024-iteration auto-vectorizable `u64` bitwise `&` loop accumulating `count_ones()`, immediately returning `Array` if cardinality $\le 4{,}096$, `Bitmap` otherwise, or `None` if `0`.
  - `Array ∩ Bitmap`: $O(|A|)$ direct word lookup `(words[v >> 6] >> (v & 63)) & 1` — zero full-bitmap scan!
  - `Array ∩ Array`: Galloping (exponential + binary) search when $\max(|A|, |B|) > 64 \cdot \min(|A|, |B|)$; branchless two-pointer merge otherwise.
  - `Run ∩ Bitmap` / `Run ∩ Array` / `Run ∩ Run`: Interval-aware masked word ops (using `u64` head/tail bitmasks for whole-word runs) and two-pointer interval intersection in $O(r_1 + r_2)$.
- **Multi-Way Intersection (`intersect_many(&[&RoaringBitSet])`)**:
  - Sorts inputs by `cardinality()` ascending, intersects smallest two first, and short-circuits immediately when accumulator becomes empty.
- **Fast Iteration**: `iter()` yields `u32` in strictly ascending order; `Bitmap` iteration uses `while word != 0 { let tz = word.trailing_zeros(); ...; word &= word - 1; }` (zero branches per zero bit). Also supports `rank(id) -> u64` and `select(n) -> Option<u32>` for pagination `offset`/`limit` pushdown!

---

### 2.2 B-Tree / Sorted-Run Numeric Range Index (`query_opt/range_index.rs`)

Provides $O(\log N + K)$ range predicates over continuous and discrete document attributes without scanning every entry:

#### A. Indexed Numeric Dimensions
1. **`font_size_tenth_pt: i32`** — Font size in tenths of a point (e.g., `10.0 pt → 100`, `12.5 pt → 125`; avoids floating-point NaN/equality pitfalls). An entry containing multiple font sizes indexes every distinct size occurring in its runs.
2. **`page_index: u32`** — 0-based page index (populated lazily when layout is available; multi-page entries/tables index all spanned pages).
3. **`table_row_count: u32` & `table_col_count: u32`** — Row and column dimensions for table-bearing and table-cell entries.
4. **`char_count: u32`** — Unicode character length of the entry's plain text.
5. **`heading_level: u8`** — Outline/list nesting level (`0..=9`, `255` = non-heading).

#### B. Physical Index Structure (`SortedRangeIndex<K: Ord + Copy>`)
- **Primary structure**: Two-level cache-friendly sorted run (or `BTreeMap<K, RoaringBitSet>` for distinct low-cardinality keys + sorted contiguous `Vec<(K, RoaringBitSet)>` frozen snapshot after build):
  - Because `DocumentIndex` is immutable per `revision`, freezing the B-Tree into a compact contiguous `keys: Vec<K>` + `postings: Vec<RoaringBitSet>` + **prefix-union skip blocks** (precomputed `RoaringBitSet` union per 64-key block) delivers:
    - Binary search in $O(\log D)$ where $D$ is the number of distinct key values (typically $D \le 200$ for font sizes and pages!).
    - Point lookup `eq(k)` in $O(\log D)$ returning a borrowed `&RoaringBitSet` (zero copy!).
    - Range query `range(lo..=hi)` in $O(\log D + \text{blocks})$ by OR-ing full interior skip blocks in 1 bitwise union per 64 keys and boundary keys individually.
    - Selectivity estimate `estimate_range_cardinality(lo..=hi) -> u64` in $O(\log D)$ using precomputed cumulative cardinality prefix sums `prefix_card: Vec<u64>` — **zero** bitmap unions required during query planning!

---

### 2.3 Compact Trie & Hangul Jamo Prefix Index (`query_opt/prefix_trie.rs`)

Powers sub-millisecond prefix search (`Prefix("한글")`, `ChoseongPrefix("ㅎㄱ")`) and interactive editor/CLI autocomplete across Korean, CJK, and Latin text.

#### A. Hangul Jamo Decomposition & Choseong Extraction (Pure Algorithmic Unicode Math)
Every modern Hangul syllable `ch` in `U+AC00..=U+D7A3` decomposes deterministically without any lookup table:
- `s_index = (ch as u32) - 0xAC00`
- `choseong_idx = s_index / 588` (`0..19` → Compatibility Jamo `ㄱ, ㄲ, ㄴ, ㄷ, ㄸ, ㄹ, ㅁ, ㅂ, ㅃ, ㅅ, ㅆ, ㅇ, ㅈ, ㅉ, ㅊ, ㅋ, ㅌ, ㅍ, ㅎ`)
- `jungseong_idx = (s_index % 588) / 28` (`0..21` → `ㅏ..ㅣ`)
- `jongseong_idx = s_index % 28` (`0` = none; `1..27` → `ㄱ..ㅎ`)
- **Compound Jongseong / Jungseong Splitting for Incremental Typing**:
  - When a user types `"읽"` (`ㅇ+ㅣ+ㄺ`) and next types `"어"` (`ㅇ+ㅓ`), during typing `"읽"`'s final `ㄺ` is actually `ㄹ + ㄱ`. Decomposing compound Jongseong (`ㄳ→ㄱㅅ`, `ㄵ→ㄴㅈ`, `ㄶ→ㄴㅎ`, `ㄺ→ㄹㄱ`, `ㄻ→ㄹㅁ`, `ㄼ→ㄹㅂ`, `ㄽ→ㄹㅅ`, `ㄾ→ㄹㅌ`, `ㄿ→ㄹㅍ`, `ㅀ→ㄹㅎ`, `ㅄ→ㅂㅅ`) and compound Jungseong (`ㅘ→ㅗㅏ`, `ㅙ→ㅗㅐ`, `ㅚ→ㅗㅣ`, `ㅝ→ㅜㅓ`, `ㅞ→ㅜㅔ`, `ㅟ→ㅜㅣ`, `ㅢ→ㅡㅣ`) into atomic Jamo keystroke sequences guarantees that mid-composition prefixes like `"한ㄱ"` match `"한글"`, `"한강"`, `"한국"`, AND `"일ㄱ"` matches `"읽기"`!

#### B. Dual Compact Radix / PATRICIA Trie Architecture
To avoid pointer-chasing heap overhead (`HashMap<char, Box<Node>>` wastes >100 bytes/node), the index uses an **arena-allocated compressed radix trie**:
1. **UTF-8 / Lowercase Token Radix Trie (`token_trie`)**:
   - Nodes live in a flat `Vec<TrieNode>` indexed by `u32`.
   - Edge byte slices are packed into a single contiguous `edge_arena: Vec<u8>` (`edge_offset: u32, edge_len: u16`).
   - Children of each node are stored contiguously in `children: Vec<u32>` sorted by first byte (binary search or linear scan for fanout $\le 8$).
   - Each terminal node stores `(posting_id_ref, doc_freq: u32, subtree_max_freq: u32)` so **top-K autocomplete** uses a max-heap priority queue pruned by `subtree_max_freq` without enumerating the entire subtree!
2. **Jamo-Stream Radix Trie (`jamo_trie`) & Choseong Skeleton Index (`choseong_trie`)**:
   - Indexes every normalized document token's decomposed atomic Jamo stream (e.g., `"대한민국"` → `[ㄷ,ㅐ,ㅎ,ㅏ,ㄴ,ㅁ,ㅣ,ㄴ,ㄱ,ㅜ,ㄱ]`) and pure Choseong skeleton (`"ㄷㅎㅁㄱ"`).
   - **Smart Query Dispatch**:
     - If query contains ONLY Choseong Jamo (`ㄱ..ㅎ`, e.g., `"ㄷㅎㅁㄱ"` or `"ㅎㄱ"`): queries `choseong_trie` directly.
     - If query contains mixed Hangul syllables + trailing Jamo (e.g., `"한ㄱ"`, `"대한ㅁ"`): decomposes query into atomic Jamo sequence and queries `jamo_trie`!
     - If query is Latin/numeric/complete non-Hangul: queries `token_trie` directly (case-folded UTF-8 prefix).
   - **Autocomplete API**: `autocomplete(prefix, limit) -> Vec<AutocompleteSuggestion { term, doc_freq, match_kind: Exact | Prefix | JamoPrefix | Choseong, sample_entry_ids: Vec<u32> }>`.

---

### 2.4 Cost-Based Optimizer, Columnar Filter Pushdown, Adaptive Cache & `EXPLAIN ANALYZE`

#### A. Structure-of-Arrays (SoA) Columnar Store (`query_opt/columnar.rs`)
In v3, evaluating residual filters (e.g., `char_count > 100 && bold && !in_table`) dereferences `Vec<IndexedEntry>` structs containing `String`s and `Vec`s, thrashing CPU L1/L2 caches.
In v4, `ColumnarStore` stores fixed-width metadata columns in contiguous aligned arrays indexed by `entry_id: usize`:
- `section_id: Vec<u16>`
- `para_idx: Vec<u32>`
- `page_first: Vec<u32>` / `page_last: Vec<u32>`
- `font_size_min_x10: Vec<u16>` / `font_size_max_x10: Vec<u16>`
- `char_count: Vec<u32>`
- `table_rows: Vec<u16>` / `table_cols: Vec<u16>`
- `style_id: Vec<u16>` / `heading_level: Vec<u8>`
- `flags: Vec<u32>` (packed bitmask: `bit 0 = in_table`, `bit 1 = has_table`, `bit 2 = has_equation`, `bit 3 = has_picture`, `bit 4 = has_footnote`, `bit 5 = has_field`, `bit 6 = has_bold`, `bit 7 = has_italic`, `bit 8 = has_underline`, `bit 9 = has_hyperlink`, `bit 10 = has_memo`, `bit 11 = has_track_change`).

**Columnar Filter Pushdown Rule**:
- When a high-selectivity index scan (e.g., `TokenIndex`, `PrefixTrie`, `FieldIndex`) narrows candidates to a small set ($|C| \le \text{PUSHDOWN\_THRESHOLD}$, e.g. 256 entries), the planner pushes remaining low-selectivity predicates (`in_table`, `bold`, `char_count > 50`, `section == 0`) down into a single **fused columnar scan** directly over `ColumnarStore` arrays instead of materializing and intersecting large bitsets!

#### B. Histogram Selectivity Estimator
For each indexed column and predicate family, `IndexStats` maintains:
- `total_entries: u64`
- **Equi-width / equi-depth histograms** (default 32 buckets) for `font_size_x10`, `char_count`, `page_index`, `table_row_count`, `table_col_count`, tracking `(min_val, max_val, bucket_count, distinct_count)` per bucket.
- Exact cardinalities for every `RoaringBitSet` structural/style/token/trigram posting (via `O(1)` cached chunk cardinalities).
- **Join / Conjunction Cost Model**:
  - Estimates per-operator cost as:
    $$\text{Cost}(op) = C_{\text{probe}}(op) + C_{\text{row}}(op) \cdot \widehat{\text{rows}}_{\text{in}} + C_{\text{emit}} \cdot \widehat{\text{rows}}_{\text{out}}$$
  - Orders `And` children by ascending $\frac{\text{Cost}(child)}{1 - \text{selectivity}(child)}$ (classic System-R / Selinger rank ordering!), preferring exact index lookups and smallest Roaring bitsets first, and converting low-selectivity trailing predicates into pushed-down columnar filters.
  - Detects redundant/contradictory range bounds during logical rewrite (e.g., `font_size >= 14pt AND font_size < 10pt` → constant `Empty`; `font_size >= 10pt AND font_size >= 12pt` → `font_size >= 12pt`).

#### C. Adaptive LRU + LFU Hybrid Query Cache (`query_opt/cache.rs`)
Replaces pure LRU with a **Segmented Adaptive LRU+LFU Cache** (inspired by W-TinyLFU / SLRU):
- **Window (Probation) Segment** (~20% of capacity, pure LRU): Absorbs one-shot scan queries so a burst of ad-hoc searches never evicts frequently used dashboard/editor queries.
- **Protected (Main) Segment** (~80% of capacity, LRU with frequency tie-break): Holds promoted recurring queries.
- **Count-Min 4-bit Frequency Sketch** (fixed compact array of `u64` nibbles, reset/halved periodically via aging every $10 \times \text{capacity}$ accesses so stale historical frequency decays naturally).
- **Admission Policy**: When an entry is evicted from the Window segment, compare its frequency estimate against the Protected LRU victim; admit to Protected only if `freq(candidate) >= freq(victim)`.
- **Revision-Aware Invalidation**: Keyed by `(revision, canonical_query_hash)`. Supports `QueryCacheStats { hits, misses, window_promotions, lfu_rejections, evictions, hit_ratio, memory_bytes_est }`.

#### D. `EXPLAIN` & `EXPLAIN ANALYZE` with Nanosecond Telemetry
- `explain(&expr) -> ExplainPlan`: Static logical + physical plan tree without executing (`estimated_rows`, `estimated_cost`, `selectivity`, `strategy`, `pushed_filters`).
- `explain_analyze(&expr, &opts) -> ExplainAnalyzeReport`: Executes the physical plan while instrumenting EVERY operator node with:
  - `actual_rows_in: usize`, `actual_rows_out: usize`
  - `elapsed_ns: u64` (measured via monotonic `Instant` on native targets, deterministic counter or `performance.now` hook / `0` fallback when `wasm32` lacks monotonic clock)
  - `estimation_error_ratio: f64` (`max(est, 1) / max(act, 1)`)
  - `containers_touched: usize` (Roaring chunks inspected)
  - `cache_hit: bool`
  - Pretty tree formatter (`format_tree()`) outputting PostgreSQL-style indented `EXPLAIN ANALYZE` tables plus structured JSON for CLI `--explain-analyze` and MCP/WASM tooling.

#### E. Fluent DX Query Builder (`doc.find()...`)
Ergonomic chainable API directly callable from `HwpDoc` and `DocumentCore`:
- Text & Prefix: `.text("예산")`, `.exact_token("합계")`, `.prefix("한ㄱ")`, `.choseong("ㅎㄱ")`, `.regex(r"202[4-6]-\d{2}")`, `.phrase("지급 내역", slop)`.
- Numeric Ranges: `.font_size_pt(10.0..=14.0)`, `.font_size_ge(12.0)`, `.on_page(2)`, `.on_pages(1..=5)`, `.char_count_gt(50)`, `.table_rows_ge(5)`, `.table_cols(3..=8)`.
- Structure & Style: `.in_section(0)`, `.in_table()`, `.outside_table()`, `.has_equation()`, `.has_picture()`, `.bold()`, `.italic()`, `.font("함초롬바탕")`, `.color(0xFF0000)`, `.heading_level(1..=3)`, `.field("담당자", Some("홍길동"))`, `.in_rect(page, rect)`.
- Combinators & Modifiers: `.or(|q| ...)`, `.not(|q| ...)`, `.rank_bm25()`, `.limit(20)`, `.offset(0)`.
- Terminal Operations: `.collect() -> QueryResult`, `.first() -> Option<ScoredSearchHit>`, `.count() -> usize` (executes pure Roaring cardinality without materializing hit strings!), `.exists() -> bool`, `.explain() -> ExplainPlan`, `.explain_analyze() -> ExplainAnalyzeReport`, `.autocomplete(prefix, limit)`.

---

## 3. DX Ergonomics, Production Template Engine & Actionable Diagnostics (`src/dx/`)

Organized under `src/dx/`:
- `dx/mod.rs` & `dx/prelude.rs`: Curated one-line import (`use hwp2x::prelude::*;`).
- `dx/doc.rs`: Unified `HwpDoc` facade wrapping `DocumentCore` + `DocumentLossless` + surgical source buffer.
- `dx/template.rs`: Production Template Engine (`TemplateEngine`, `TemplateContext`, `TemplateValue`, `TemplateReport`).
- `dx/diagnostics.rs`: Structured `HwpDiagnostic` catalog (`HWP2X-E001..`), bilingual EN/KO renderer, `did_you_mean` matcher, JSON & ANSI pretty-printer.

---

### 3.1 `hwp2x::prelude::*` & Unified `HwpDoc` Facade (`dx/doc.rs`)

#### A. Curated `prelude` Exports
`use hwp2x::prelude::*;` imports strictly the ergonomic happy-path types without namespace pollution:
- `HwpDoc`, `SaveFormat`, `SaveOptions`, `RenderFormat`, `RenderOptions`
- `EditorSession`, `EditorPosition`, `CellRange`, `ImeComposition`
- `TemplateContext`, `TemplateValue`, `TemplateOptions`, `TemplateReport`, `ImageFitMode`
- `HwpDiagnostic`, `DiagnosticCode`, `DiagnosticSeverity`, `DiagnosticLocale`, `SourceSpan`
- `ValidationProfile`, `ConflictPolicy`, `QueryResult`, `ExplainAnalyzeReport`
- `HwpUnit`, `ColorRef`, `Margins`, `Hwp2xError`, `Result`.

#### B. `HwpDoc` 1-Line Ergonomic Lifecycle API
`HwpDoc` retains the original source bytes (when opened from disk/bytes) alongside its parsed `DocumentLossless` + `DocumentCore` so saving back to the original format automatically chooses the **lossless surgical patcher** whenever possible!

| Category | Ergonomic Methods on `HwpDoc` |
| :--- | :--- |
| **Open & Construct** | `HwpDoc::open(path)`, `HwpDoc::open_with_password(path, pw)`, `HwpDoc::from_bytes(bytes)`, `HwpDoc::from_doclang(src)`, `HwpDoc::from_pdf(bytes, opts)`, `HwpDoc::blank()`, `HwpDoc::builder()` (fluent document builder chaining `.title()`, `.heading()`, `.paragraph()`, `.table()`, `.equation()`, `.chart()`, `.image()`, `.page_break()`, `.build()`). |
| **Read & Query** | `.info()`, `.stats()`, `.toc()`, `.plain_text()`, `.to_markdown()`, `.to_html()`, `.to_doclang()`, `.find()` (Query Optimizer v4 fluent builder), `.autocomplete(prefix, limit)`, `.fields()`, `.field(name)`, `.tables()`, `.table_csv(idx)`. |
| **Edit & Template** | `.set_field(name, val)`, `.fill_fields(map)`, `.replace_all(pat, repl)`, `.render_template(&ctx, &opts)`, `.recalc_tables()`, `.edit(|core| ...)`, `.editor()` (opens an `EditorSession`), `.hwpctl(action, params)`, `.undo()`, `.redo()`. |
| **Render & Convert** | `.render_svg(page)`, `.render_all_svg()`, `.render_png(page, dpi)`, `.to_pdf()`, `.to_pdf_with(opts)`, `.to_hwp5()`, `.to_hwpx()`, `.to_hml()`, `.to_hwp3()`, `.save(path)` (auto-detects target format by extension `.hwp`/`.hwpx`/`.hml`/`.pdf`/`.html`/`.md`/`.svg`/`.png` and uses atomic temp-file + rename!). |
| **Verify, Security, Diff & Merge** | `.validate(profile)`, `.inspect_security()`, `.redact(opts)`, `.sanitize(opts)`, `.diff(&other)`, `.merge_3way(&ours, &theirs, policy)`. |

---

### 3.2 Production Template Engine (`dx/template.rs`)

Designed for Korean government forms, invoices, contracts, and enterprise report generation directly inside real `.hwp` / `.hwpx` templates authored in external word processors — preserving 100% of original fonts, styles, borders, headers/footers, and seals.

#### A. Template Data Model (`TemplateContext` & `TemplateValue`)
`TemplateValue` supports JSON-compatible rich values:
- `Null`, `Bool(bool)`, `Int(i64)`, `Float(f64)`, `String(String)`, `List(Vec<TemplateValue>)`, `Map(BTreeMap<String, TemplateValue>)`, `Image(TemplateImage { bytes, ext, width_hu?, height_hu?, fit: Contain | Cover | Stretch | Native, alt_text? })`.
- Seamless `From<serde_json::Value>` conversion so CLI/WASM/MCP callers pass standard JSON payloads.

#### B. Template Syntax & Cross-Run Token Reassembly (Critical Real-World Edge Case!)
**The Split-Run Problem**: When an author types `{{customer.name}}` in a word processor, spellcheck/IME/formatting frequently splits the placeholder across multiple `Run`s inside one `Paragraph` (e.g., Run 0: `"{{"`, Run 1: `"customer"`, Run 2: `".name}}"`).
- **Mandatory Pre-Pass (Run Coalescing / Span Projection)**: The template scanner MUST scan across the concatenated logical paragraph text while tracking the exact `(run_idx, byte_offset)` origin of every character. When replacing `{{expr}}`, the substituted value inherits the `CharShape` of the **first** character of the placeholder token (preserving bold/color/font applied to `{{var}}` in the template!), cleanly trimming spanned runs without corrupting surrounding runs or adjacent inline controls!

#### C. Complete Directive Catalog
1. **Variable Interpolation & Dotted Paths**:
   - `{{var}}`, `{{company.address.city}}`, `{{items.0.title}}`, `{{this}}` / `{{@index}}` (0-based), `{{@number}}` (1-based), `{{@first}}`, `{{@last}}`, `{{@total}}`.
2. **Pipe Filters (Chainable)**:
   - `{{price | number}}` (`1,234,500`), `{{price | currency("₩")}}` (`₩1,234,500`), `{{price | fixed(2)}}`, `{{ratio | percent(1)}}` (`12.5%`).
   - `{{name | upper}}`, `{{name | lower}}`, `{{name | trim}}`, `{{opt | default("해당 없음")}}`, `{{date | date("%Y년 %m월 %d일")}}`.
   - `{{code | pad_left(4, "0")}}`, `{{items | join(", ")}}`, `{{items | length}}`.
3. **Conditional Blocks (`{{#if ...}} ... {{else if ...}} ... {{else}} ... {{/if}}` & `{{#unless ...}}`)**:
   - Truthiness: `Bool(false)`, `Null`, `Int(0)`, `Float(0.0)`, empty `String("")`, and empty `List([])` are falsy; all other values are truthy. Supports comparison operators `==`, `!=`, `<`, `<=`, `>`, `>=`, logical `&&`, `||`, `!`.
   - Works in **three scopes**:
     - *Inline* (within a single paragraph): keeps or strips inline span.
     - *Block* (markers on separate paragraphs): keeps or deletes entire paragraph/table range between `{{#if}}` and `{{/if}}`.
     - *Table-Row* (`{{#if}}` in first cell, `{{/if}}` in last cell of a row): conditionally removes the entire table row cleanly while adjusting any straddling `row_span`!
4. **Repeating Loops (`{{#each items}} ... {{/each}}`)**:
   - **Paragraph-Block Repetition**: Clones all paragraphs, embedded tables, shapes, and styles between `{{#each}}` and `{{/each}}` once per element (deleting the block cleanly if the list is empty, or rendering optional `{{else}}` empty-state branch).
   - **Dynamic Table Row Cloning**:
     - When `{{#each items}}` appears at the start of row $r$ (or spanning rows $r_1..=r_2$ for multi-row repeating bands!) and `{{/each}}` at the end of row $r_2$:
       1. Strips the `{{#each}}` and `{{/each}}` directive tokens from the prototype row(s).
       2. For each element $i \in 0..N$, deep-clones the prototype row band preserving **exact** column widths, `BorderFill` IDs, cell margins, vertical alignment, `CharShape`/`ParaShape`, nested tables, and merged spans (`col_span`, internal `row_span`).
       3. Binds all `{{...}}` variables and `{{image:...}}` slots inside the cloned row band using loop scope (`@index`, `@number`, `@first`, `@last`, item fields, plus lexical fallback to parent context!).
       4. Rewrites row-relative formula references in cloned cells (e.g., `=B2*C2` in prototype row 2 becomes `=B3*C3`, `=B4*C4`, ... while preserving `$B$1` absolute locks!) and shifts references in rows *below* the expanded band by $+\Delta\text{rows}$!
       5. If an outer column has a `row_span` spanning across the repeating band, expands its `row_span` proportionally.
       6. If `items` is empty (`N == 0`), deletes the prototype row band cleanly (or replaces with `{{else}}` row if provided).
5. **Named Image Slot Replacement (`{{image:slot_name}}` or `{{image:slot_name width=40mm height=30mm fit=contain}}`)**:
   - Replaces either a text placeholder `{{image:logo}}` OR an existing placeholder `Picture` whose `alt_text` / `description` / `field_name` matches `slot_name`:
     - Registers the new image bytes in `DocInfo.bin_data` (deduplicating identical SHA-256 assets).
     - Computes final `(width_hu, height_hu)` according to `fit`:
       - `Contain`: preserves image natural aspect ratio within target box (derived from placeholder picture bounds, enclosing table cell inner width/height, or explicit `width`/`height` directive).
       - `Cover`: fills target box preserving aspect ratio via `CropInfo`.
       - `Stretch`: fills target box exactly.
       - `Native`: uses intrinsic pixel dimensions at 96 DPI.
6. **ClickHere Field Integration**:
   - Optionally resolves `ClickHere` template fields (`%clk`) whose field name matches a key in `TemplateContext` (and clears their `dirty` placeholder flag automatically).
7. **Post-Binding Automatic Table Formula Recalculation**:
   - After all directives, row clonings, and field bindings complete across every section, header, footer, and nested table, the engine automatically invokes `recalculate_table_report` on every table containing formulas (`=SUM(ABOVE)`, `=B2*C2`, `=AVERAGE(...)`, etc.) so totals, VAT, and subtotals are immediately up-to-date in both rendered output and saved `.hwp`/`.hwpx` files!
8. **Strict vs. Lenient Mode & Dry-Run Inspection**:
   - `MissingVarPolicy`: `Error` (collects all missing variables into structured `HwpDiagnostic` codes `HWP2X-E401` with `did_you_mean` hints!), `KeepLiteral` (leaves `{{var}}` intact), or `EmptyString` (replaces with `""`).
   - `TemplateEngine::inspect(doc) -> TemplateSchema` extracts all discovered placeholders, loop schemas, image slots, and ClickHere fields before binding.
   - `TemplateReport` summarizes `variables_bound`, `rows_cloned`, `blocks_repeated`, `images_replaced`, `formulas_recalculated`, `missing_variables`, and `diagnostics`.

---

### 3.3 Actionable Diagnostics (`dx/diagnostics.rs`)

Replaces opaque error strings with a unified, compiler-grade diagnostic engine modeled after `rustc`/Cargo diagnostics, tailored specifically for Korean/English HWP document engineers.

#### A. Structured Diagnostic Schema (`HwpDiagnostic`)

| Field | Semantics |
| :--- | :--- |
| `code` | Strongly typed `DiagnosticCode` formatted as `HWP2X-E001..E999` (errors), `HWP2X-W001..W999` (warnings), `HWP2X-I001..I999` (info). |
| `severity` | `Error \| Warning \| Info`. |
| `message_en` / `message_ko` | Concise primary diagnostic message in both English and Korean. |
| `span` | `SourceSpan`: optional `file`, `stream_or_entry` (e.g. `"BodyText/Section0"`, `"Contents/section0.xml"`), `byte_offset`, `line`/`col` (for XML/doclang/formula), `section`, `paragraph`, `cell_path`, `snippet` (bounded context excerpt with underline range). |
| `hint_en` / `hint_ko` | Actionable next step (e.g., exact CLI flag, API call, or syntax fix). |
| `did_you_mean` | `Vec<String>` — top 1–3 closest valid identifiers computed via normalized Damerau-Levenshtein edit distance (threshold $\le \max(2, \lfloor \text{len}/3 \rfloor)$, case-insensitive + Hangul Jamo similarity bonus!). |
| `related` | `Vec<RelatedSpan>` — secondary locations (e.g., opening `{{#each}}` line for an unclosed loop, or cyclic formula cell chain `B2 → C2 → B2`). |

#### B. Canonical Diagnostic Code Registry

| Code Range | Domain | Representative Codes |
| :--- | :--- | :--- |
| **`HWP2X-E001..E099`** | **Container, I/O & Crypto** | `E001` File/I/O failure, `E002` Unrecognized magic/format, `E003` Corrupt CFB FAT/directory, `E004` Corrupt ZIP / invalid `mimetype`, `E005` Password required, `E006` Wrong password, `E007` Unsupported DRM/cert encryption, `E008` Resource/decompression budget exceeded (`LimitExceeded`), `E009` Zip-slip path traversal rejected. |
| **`HWP2X-E100..E199`** | **Binary/XML Parse & IR** | `E101` Truncated HWP5 record header/payload, `E102` Malformed HWPX/HML XML, `E103` Invalid UTF-8/UTF-16/Johab sequence, `E104` Dangling `CharShape`/`ParaShape`/`Font`/`BinData` ID reference, `E105` Unbalanced `FieldBegin`/`FieldEnd`. |
| **`HWP2X-E200..E299`** | **Editor, Commands & Addressing** | `E201` Section/paragraph/offset out of bounds, `E202` Invalid `CellPath` or covered merged-cell target, `E203` Unknown `hwpctl` action (with `did_you_mean`!), `E204` Invalid `ParameterSet` type, `E205` Attempt to merge non-rectangular or protected cells, `E206` Clipboard payload exceeds resource limit. |
| **`HWP2X-E300..E399`** | **Formulas & Query Engine** | `E301` Formula syntax error (with column caret span), `E302` Unknown formula function (with `did_you_mean`!), `E303` Circular formula dependency (`#CYCLE!` with full cycle path in `related`), `E304` Invalid cell reference (`#REF!`), `E305` Query/regex syntax error or complexity limit exceeded. |
| **`HWP2X-E400..E499`** | **Template Engine & `doclang`** | `E401` Missing template variable (with `did_you_mean` from context keys!), `E402` Unclosed `{{#if}}`/`{{#each}}` block (with opening tag in `related`), `E403` Unknown template filter (with `did_you_mean`!), `E404` Image slot binding failed / unsupported image format, `E405` `doclang` frontmatter or syntax error. |
| **`HWP2X-E500..E599`** | **Serializer & Surgical Patching** | `E501` Lossy save blocked (`--allow-lossy` hint), `E502` Surgical patch base container mismatch / corrupted seal, `E503` Package integrity check failure (`content.hpf` / `mimetype` / missing `BinData`), `E504` Encryption write failure. |
| **`HWP2X-W001..W199`** | **Non-Fatal Warnings** | `W001` Missing font substituted (with `did_you_mean` installed family), `W002` Orphan `BinData` asset pruned, `W003` Surgical patch fell back to full re-encode for mutated stream, `W004` Cross-format lossy lowering recorded in `ContentLossReport`, `W005` Hidden text / PII / script detected. |

#### C. Pretty-Printers (ANSI & JSON)
1. **ANSI Terminal Pretty-Printer (`format_ansi(locale, use_color)`)**:
   - Automatically honors `NO_COLOR` / non-TTY detection when `use_color` is auto.
   - Renders bold red `error[HWP2X-E401]` (or yellow `warning[HWP2X-W001]`), blue location arrow `  --> report.hwpx:Contents/section0.xml (section 0, para 12, cell [r=2, c=1])`, gutter-aligned snippet with `^^^^` underline, green `help:` hint in the selected locale (`EN` or `KO`), and `did you mean: ...?` (`혹시 다음을 의도하셨나요: ...?`).
2. **Machine-Readable JSON (`to_json()`)**:
   - Stable versioned JSON object matching CLI `--json` envelope and MCP diagnostic payloads, always including both `message_en` and `message_ko` (or active locale + code) so IDE/web UI consumers can localize effortlessly.

---

## 4. Lossless Surgical In-Place Patching Serializers (`src/serializer/patch/`) & Full Encoder Parity

The defining requirement for enterprise Korean document automation (government forms, legal filings, corporate templates) is **surgical non-destructive saving**: changing one cell or filling 5 template fields inside a complex 50-page `.hwpx` or `.hwp` document MUST NOT rewrite untouched sections, strip vendor `ho:*` extensions, break OLE containers, alter untouched `BinData` streams, or disturb layout caches on untouched pages.

Organized under `src/serializer/patch/`:
- `patch/mod.rs`: Unified `PatchOptions`, `PatchReport`, `PatchStrategy` (`SurgicalOnly`, `SurgicalWithFallback`, `FullRewrite`), `ContentLossReport`, and `PackageCheckReport`.
- `patch/hwpx.rs`: HWPX Surgical ZIP & XML Patcher.
- `patch/hwp5.rs`: HWP 5.0 Surgical CFB, `DocInfo` Record & `Section` Paragraph Patcher.
- `patch/package_check.rs`: Post-write HWPX & HWP 5.0 structural/contract integrity verifier.

---

### 4.1 HWPX Surgical ZIP Patcher (`serializer/patch/hwpx.rs`)

#### A. Input & Dirty-Set Computation
Accepts `(original_hwpx_bytes: &[u8], doc: &DocumentLossless, dirty_tracker: &MutationTracker, opts: &PatchOptions) -> Result<PatchedPackage>`:
1. Opens `original_hwpx_bytes` as a read-only `ZipArchive`.
2. Classifies every entry in the original ZIP archive into one of four dispositions:
   - **`RawCopyBitIdentical`**: Untouched entries copied **directly at compressed-stream level** (`ZipWriter::raw_copy_file` — zero decompress/recompress, preserving original CRC32, compression method, extra fields, and exact compressed bytes!):
     - `mimetype` (guaranteed first, `Stored`).
     - `version.xml` (unless version changed).
     - `META-INF/container.xml`, `META-INF/container.rdf`, `META-INF/manifest.xml` (unless encrypted or manifest entries added/removed).
     - `Scripts/*`, `DocOptions/*`, `Preview/PrvImage.*`, `settings.xml` (unless caret updated), custom vendor/third-party entries.
     - Every untouched `BinData/*` asset.
     - Every untouched `Chart/chart*.xml` (unless chart data was mutated).
     - Every untouched `Contents/masterpage*.xml`.
     - Every untouched `Contents/sectionK.xml` (when section `K` has zero mutations).
     - `Contents/header.xml` (when `DocInfo` has zero mutations).
   - **`SurgicalXmlPatch`**: Entries with localized edits where XML structure outside the mutated nodes MUST remain verbatim:
     - **Mutated `Contents/sectionK.xml`**:
       - Parses original `sectionK.xml` with a span-recording XML token scanner that preserves the exact byte ranges of root `<hs:sec ...>` namespace declarations (including `xmlns:ho`, `xmlns:hc`, `xmlns:hh`, `xmlns:hp`, `xmlns:hp10`, `xmlns:hs`, `xmlns:hwpunitchar`, and any unknown `xmlns:*`!), XML comments, processing instructions, and every top-level `<hp:p>` element.
       - **Untouched paragraphs** (matched by paragraph seal / unchanged index & content digest): splice their **exact original raw XML byte slice** verbatim — preserving every `ho:*` extension element, unknown attribute, `<hp:linesegarray>` cache, and original attribute ordering.
       - **Modified / inserted paragraphs**: serialize only the mutated `<hp:p>` (or mutated `<hp:tc>` cell subtree inside an existing `<hp:tbl>`, preserving untouched sibling cells and `<hp:tbl>` proprietary attributes verbatim!) and splice into the output buffer.
       - **Deleted paragraphs**: omit their byte range.
     - **Mutated `Contents/header.xml`**:
       - When new `FontFace`, `BorderFill`, `CharShape`, `TabDef`, `Numbering`, `Bullet`, `ParaShape`, `Style`, or `TrackChange` entries were appended (common during formatting or template binding), surgically splice ONLY the new child elements before the closing `</hh:charProperties>`, `</hh:paraProperties>`, `</hh:borderFills>`, etc. tags and increment the corresponding `itemCnt="..."` attribute in-place — leaving every untouched `<hh:head>` child, `ho:*` extension, `<hh:compatibleDocument>`, and `<hh:forbiddenWordList>` byte-identical!
       - Fall back to full `header.xml` emission only if existing entries were structurally reordered or deleted (recording `HWP2X-W003` in `PatchReport`).
     - **Mutated `Chart/chartN.xml`**:
       - Uses OOXML chart surgical patcher (`ooxml_chart/patch.rs`) to update `<c:strCache>` / `<c:numCache>` / series values while keeping themes, `<c:extLst>`, axes, and 3D/effect formatting untouched.
     - **Mutated `Contents/content.hpf`**:
       - Preserves original `<opf:metadata>` block (or patches only modified `<opf:title>` / `<opf:meta name="creator">` / `ModifiedDate`), preserves existing `<opf:item>` entries (including scripts/aux files), and appends/removes only newly added/pruned `BinData/*`, `Chart/*`, `section*.xml`, or `masterpage*.xml` manifest & spine items.
   - **`Replace`**: `Preview/PrvText.txt` regenerated whenever any text changed (so OS thumbnails/previews stay accurate).
   - **`Delete`**: Pruned unreferenced `BinData/*` entries or deleted sections/masterpages (only when pruning is explicitly enabled and no undo frame references them).

#### B. HWPX Encryption Write Support (ODF 1.2 `META-INF/manifest.xml`)
When `HwpxSerializeOptions.password` is provided:
- Generate per-entry random 16-byte IV and 16-byte salt (or deterministic seeded CSPRNG in test mode).
- Derive 128-bit or 256-bit key via PBKDF2-HMAC-SHA256 (default `iteration-count="100000"`, `key-size="32"` for AES-256-CBC, or OWPML-compatible SHA-1/AES-256-CBC mode selectable via option).
- Deflate-compress each target XML/BinData payload, encrypt with AES-CBC + PKCS#7 padding, store the encrypted ciphertext with `CompressionMethod::Stored` in the ZIP, compute `checksum` (SHA-256 of first 1024 uncompressed bytes), and emit compliant `META-INF/manifest.xml` with `<manifest:encryption-data>` entries (leaving `mimetype`, `version.xml`, `META-INF/container.xml`, and `META-INF/manifest.xml` unencrypted per ODF 1.2 / KS X 6101).

#### C. Post-Write Package Integrity Verifier (`PackageCheckReport`)
Every HWPX export (surgical or full) can run `check_hwpx_package(bytes, doc) -> PackageCheckReport` verifying:
1. `mimetype` is entry index `0`, stored uncompressed, exact bytes `application/hwp+zip`.
2. `META-INF/container.xml` points to an existing `Contents/content.hpf`.
3. Every `<opf:item href="...">` in `Contents/content.hpf` exists in the ZIP archive with non-conflicting unique `id`s, and every `<opf:itemref idref="...">` in `<opf:spine>` resolves.
4. Every `binaryItemIDRef` and `chartIDRef` referenced in `Contents/section*.xml` and `Contents/header.xml` resolves to an existing `BinData/*` or `Chart/*` entry.
5. Every `Contents/masterpage*.xml` referenced by `<hp:masterPage>` exists and is listed in `content.hpf` (and `META-INF/container.rdf` if present).
6. All XML entries are well-formed UTF-8 XML 1.0 (zero illegal control chars `< 0x20` except `\t`, `\n`, `\r`).

---

### 4.2 HWP 5.0 Surgical CFB & Stream Patcher (`serializer/patch/hwp5.rs`)

#### A. Container-Level Surgical CFB Reuse
Accepts `(original_hwp5_bytes: &[u8], doc: &DocumentLossless, dirty_tracker: &MutationTracker, opts: &PatchOptions) -> Result<PatchedPackage>`:
1. Opens `original_hwp5_bytes` using the strict-with-lenient-fallback CFB reader, enumerating **every** storage and stream path, including OLE Root CLSIDs (16-byte CLSID stored on storage directory entries) and non-standard auxiliary storages (`DocOptions/*`, `Scripts/*`, `History/*`, `DigitalSignature/*`, custom vendor streams).
2. **Stream-Level Reuse Decision Table**:

| CFB Stream | Condition | Surgical Action |
| :--- | :--- | :--- |
| **`/FileHeader`** | Flags/version unchanged | Copy original 256 bytes verbatim; if section/compression/distribution/encryption/track-change flags changed, patch only the affected flag bits in-place while preserving reserved/KOGL/license bytes. |
| **`/DocInfo`** | `DocInfoSeal.stream_seal.matches_model()` | Copy original compressed `/DocInfo` bytes verbatim (zero decompress/recompress!). |
| **`/DocInfo`** | Additive/targeted mutations only (e.g., new `CharShape`, `ParaShape`, `BorderFill`, `FaceName`, `BinData`, `Style`, updated section count or caret) | Apply **Record-Level Surgical `DocInfo` Patcher** (Section 4.2.B below) on decompressed raw `DocInfo` stream, then re-compress. |
| **`/DocInfo`** | Structural deletion/reorder of `DocInfo` tables | Full `docinfo::encode_doc_info` re-encode (preserving `extra_records` and `raw_data` on untouched items). |
| **`/BodyText/SectionK`** | `SectionSeal.stream_seal.matches_model()` | Copy original compressed `/BodyText/SectionK` stream verbatim! |
| **`/BodyText/SectionK`** | Section `K` has localized paragraph edits & `paragraph_seals` available | Apply **Paragraph-Level Surgical Section Patcher** (Section 4.2.C below), re-encoding ONLY dirty paragraphs while splicing raw record spans of untouched paragraphs verbatim! |
| **`/BinData/BINxxxx.*`** | Asset untouched | Copy original raw stream bytes verbatim (including exact original compression & embedded OLE nested CFB with intact 16-byte Root CLSID!). Only write newly added assets or delete pruned assets. |
| **`/\x05HwpSummaryInformation`** | Summary metadata untouched | Copy original OLE PropertySet stream verbatim; re-encode only if `summary` fields were mutated. |
| **`/PrvText` / `/PrvImage`** | Text mutated → regenerate `/PrvText` UTF-16LE; keep `/PrvImage` verbatim unless invalidated/regenerated. |
| **All Other Streams** (`DocOptions/*`, `Scripts/*`, `History/*`, etc.) | Unless stripped by sanitization | Copy verbatim into output CFB (preserving exact storage hierarchy and directory CLSIDs). |

#### B. Record-Level Surgical `DocInfo` Patcher
When modifying an existing raw `DocInfo` stream in-place:
1. Scan raw records `(tag_id, level, byte_range)` sequentially using bounded HWP 5.0 framing (`0xFFF` extended-size aware).
2. **`surgical_insert_record(raw_stream, tag_id, new_record_bytes)`**:
   - Locates the end of the last existing record with `tag_id` (or the canonical HWP 5.0 tag ordering slot if count was `0`).
   - Splices the newly framed record at that exact byte offset.
   - Updates the corresponding 32-bit LE count field inside `HWPTAG_ID_MAPPINGS` (`0x11`) at its exact slot offset (`0=bin_data, 1..7=7 script fonts, 8=border_fill, 9=char_shape, 10=tab_def, 11=numbering, 12=bullet, 13=para_shape, 14=style, 15=memo_shape, 16=track_change_author, 17=track_change`) — extending `ID_MAPPINGS` from 15→16→18 `i32` entries cleanly if inserting a `MemoShape` or `TrackChange` into an older v5.0.1 document!
3. **`surgical_insert_font_all_langs(raw_stream, face_name_record)`**:
   - Inserts the `FACE_NAME` (`0x13`) record at the tail of ALL 7 script font buckets (`Hangul..User`) and increments all 7 font counts in `ID_MAPPINGS` so the HWP 5.0 7-bucket font-ID invariant stays consistent.
4. **`surgical_update_section_count` & `surgical_update_caret`**:
   - Patches `section_count: u16` (bytes `0..2`) and `(caret_list_id, caret_para_id, caret_char_pos)` (bytes `14..26`) directly inside `HWPTAG_DOCUMENT_PROPERTIES` (`0x10`) without disturbing any other record in `DocInfo`.

#### C. Paragraph-Level Surgical `Section` Stream Patcher
A `BodyText/SectionK` stream is a sequence of top-level (`level == 0`) `PARA_HEADER` (`0x42`) subtrees (each owning all immediately following records with `level >= 1` until the next `level == 0` record), optionally followed by trailing section-level lists (`MasterPage` / `Memo` tail records).
1. **Span Indexing**: On parse (when lossless mode is active), record each top-level paragraph's `(byte_start, byte_end)` in the uncompressed section stream and compute its `RecordSeal` (`model_digest`, `raw_digest`).
2. **Surgical Emission**:
   - For each paragraph `p_idx` in section `K`:
     - If `p_idx` has a valid `RecordSeal` matching its current canonical model digest:
       - Copy raw bytes `[byte_start..byte_end]` verbatim!
       - **Critical MSB Fixup**: Check only bit 31 (`0x8000_0000`) of the `char_count: u32` field (bytes `4..8` of the `PARA_HEADER` record, or `8..12` if extended header) — set it if and only if this paragraph is now the **last** paragraph in the section; clear it otherwise! This takes 4 bytes of patch without decoding a single child table, shape, or unknown record inside that paragraph!
     - If `p_idx` is mutated or newly inserted:
       - Re-encode that paragraph cleanly via `section::encode_paragraph` with freshly computed `control_mask`, `char_count` MSB, `PARA_TEXT` omission rule, and invalidated/recomputed `PARA_LINE_SEG` (NEVER reuse stale `PARA_LINE_SEG` offsets on an edited paragraph, because reference viewers crash or clip text when `PARA_LINE_SEG.text_start_pos` exceeds the new `PARA_TEXT` length).
   - Preserve untouched trailing `MasterPage` / `Memo` tail lists verbatim (patching only `master_page_count` if master pages were added/removed).

#### D. Password-Encrypted HWP 5.0 Write Path (`EncryptVersion = 4`)
When `Hwp5SerializeOptions.password` is provided:
- Set `FileHeader` flag bit 1 (`encrypted = 1`) and `encrypt_version = 4`.
- Generate per-document salt and derive encryption + verification keys from UTF-16LE password bytes via PBKDF2-HMAC-SHA256 / SHA-1 matching `parser/hwp5/crypto.rs`.
- Write the encryption verifier header block and encrypt `DocInfo`, `BodyText/Section*`, and `BinData/*` streams via AES-128/256-CBC (keeping `FileHeader`, `PrvText` cleared/optional for security, and CFB directory metadata readable). Verify round-trip decryptability with the same password and `WrongPassword` rejection on mismatch.

#### E. `ContentLossReport` & Safe-Save Gate
Both full and surgical serializers emit a structured `ContentLossReport { target_format, losses: Vec<ContentLoss { code, subject, location, reason }> }` enumerating any IR construct that cannot be represented losslessly in the target format (e.g., HWP 3.x dropping gradient fills or OOXML charts; HML dropping unknown binary records). When `allow_lossy == false` and blocking losses exist, return `HWP2X-E501` (`LossySaveBlocked`) with the full itemized report.

---

### 4.3 Complete Multi-Format Binary & XML Encoder Parity Matrix (All `model::` Constructs)

Audit of every `model::` type in `src/model/` against all four native serializers (`HWP 5.0`, `HWPX`, `HML 2.x`, `HWP 3.x`) — specifying every currently missing or partial encoder required for Campaign 2 full parity:

| `model::` Construct | HWP 5.0 Binary (`serializer/hwp5/`) | HWPX XML (`serializer/hwpx/`) | HML 2.x XML (`serializer/hml.rs`) | HWP 3.x Binary (`serializer/hwp3.rs`) |
| :--- | :--- | :--- | :--- | :--- |
| **`BinDataBytes::LazyZipEntry`** | **MUST FIX**: Materialize bytes from source archive (or raw stream) before writing `/BinData/BINxxxx.<ext>` — NEVER emit empty `&[]`! | **MUST FIX**: Copy original ZIP entry bytes directly (or materialize) — NEVER emit empty `Vec::new()`! | Base64-encode materialized bytes inside `<TAIL><BINDATASTORAGE><BINDATA>`. | Emit materialized bytes in EOF binary data block for embedded pictures. |
| **Mid-Paragraph `PageBreak` / `ColumnBreak`** | **MUST FIX**: Never silently drop (`{}`). Either split into a continuation paragraph carrying `column_break_mask` bit 2 (`0x04` page) or bit 3 (`0x08` column), or set bit on next paragraph when at offset 0. | **MUST FIX**: Emit `pageBreak="1"` / `columnBreak="1"` on continuation `<hp:p>` (or `<hp:p>` at offset 0). | Emit `PageBreak="true"` / `ColumnBreak="true"` on `<P>`. | Set `ParaHeader.flags` bit 0 (`PageBreak`) / emit special code `15` (`ColumnDef` break). |
| **Per-Run `CharShape` in Paragraph** | Emit `PARA_CHAR_SHAPE` with `guide_residue` offset shifting when ClickHere guide text is emitted; clamp runs monotonically. | Emit separate `<hp:run charPrIDRef="N">` per distinct `char_shape_id`. | Emit separate `<TEXT CharShape="N">` per run. | **MUST FIX**: Currently forces `char_shape_included = 0` (drops all non-first run formatting!). When a paragraph has $> 1$ distinct `char_shape_id`, set `char_shape_included = 1` and emit per-character `(flag: u8, optional 31B CharShape)` stream per HWP 3.x spec! |
| **`TrackChange`, `TrackChangeAuthor`, `TrackChangeConfig`, `TrackChangeMarker`** | Emit `0x20`, `0x60`, `0x61` in `DocInfo` + `ID_MAPPINGS` 18-count header + `PARA_HEADER.is_merged_by_track` + `PARA_RANGE_TAG` (`tag_type = 0x04`) + inline `TrackChangeMarker` tokens. | **MUST ADD**: Emit `<hh:trackChanges>`, `<hh:trackChangeAuthors>`, `<hh:trackChangeConfig>` in `header.xml` and `<hp:tcMark type="Insert\|Delete" tcId="..."/>` in `section*.xml`. | **MUST ADD**: Emit `<TRACKCHANGELIST>` in `<HEAD>` and `<INS>`/`<DEL>` markers in `<BODY>`. | Record in `ContentLossReport` (apply accepted view or strip deleted text per view mode). |
| **`RangeTag`, `MarkpenMark`, `TitleMark`, `OrphanFieldEnd`, `TabExtendedPayload`** | Emit `PARA_RANGE_TAG` (`0x46`) including markpen (`0x03`), `Mtit`/`Mign` title marks (`0x08`), exact 7-unit `TabExtendedPayload`, and preserve `orphan_field_ends` without corrupting `control_mask`. | Emit `<hp:markpenBegin color="..."/>...<hp:markpenEnd/>`, `<hp:titleMark ignore="..."/>`, `<hp:tab width="..." leader="..." type="..."/>`, and `<hp:ctrl>` markers. | Emit `<MARKPENBEGIN>`/`<MARKPENEND>`, `<TITLEMARK>`, `<TAB>` attributes. | Strip unsupported range tags (log loss); preserve tab code `9`. |
| **`CompatibleDocument` & `LayoutCompatibility`** | Emit `0x1E` (`COMPATIBLE_DOCUMENT`) + 20-byte `0x1F` (`LAYOUT_COMPATIBILITY`) in `DocInfo`. | **MUST ADD**: Emit `<hh:compatibleDocument targetProgram="..."><hh:layoutCompatibility .../></hh:compatibleDocument>` in `header.xml`. | Emit `<COMPATIBLEDOCUMENT>` in `<HEAD>`. | Log loss in `ContentLossReport`. |
| **`ForbiddenChar` & `MemoShape`** | Emit `0x5C` (`MEMO_SHAPE`) and `0x5E` (`FORBIDDEN_CHAR`) in `DocInfo` + `ID_MAPPINGS[15]`. | **MUST ADD**: Emit `<hh:memoProperties>` and `<hh:forbiddenWordList>` in `header.xml`. | Emit `<FORBIDDENWORDLIST>` in `<HEAD>`. | Log loss in `ContentLossReport`. |
| **`DrawingGeometry`: `ConnectLineShape`, `TextArtShape`, `ContainerShape` (nested groups)** | Emit `$col` (`ConnectLine` with `link_type`, subject IDs/indices, control points), `$tat` (`0x5A` full TextArt geometry/outline/shadow), recursive `$con` (`0x56`) child `SHAPE_COMPONENT` trees at `level + 1` with `group_level` incremented. | **MUST COMPLETE**: Emit `<hp:connectLine>` (`<hp:startPt>`, `<hp:endPt>`, `<hp:controlPoints>`), `<hp:textart>` (`<hp:textartPr>`, `<hp:outline>`), and recursive `<hp:container>` with `<hp:renderingInfo>` affine matrices. | **MUST ADD**: Emit `<LINE>`, `<RECTANGLE>`, `<ELLIPSE>`, `<ARC>`, `<POLYGON>`, `<CURVE>`, `<CONNECTLINE>`, `<CONTAINER>`, `<TEXTART>` inside `<BODY>` `<P><TEXT>`. | Record shapes in `ContentLossReport` (or emit Drawing Box special code `11` for basic pictures/rectangles). |
| **`PictureEffects` (Shadow, Glow, SoftEdge, Reflection) & `CropInfo`** | Emit full `SHAPE_COMPONENT_PICTURE` (`0x55`) trailing effects block (flags + shadow/glow/soft-edge/reflection records) alongside `CropInfo` and `border_opacity`. | **MUST COMPLETE**: Emit `<hp:effects>` (`<hp:shadow>`, `<hp:glow>`, `<hp:softEdge>`, `<hp:reflection>`) and `<hp:imgClip>`/`<hp:imgRect>`/`<hp:imgDim>` inside `<hp:pic>`. | Emit `<PICTURE>` with `<IMGCLIP>`, `<IMGEFFECT>`, `<IMAGE>` attributes. | **MUST ADD**: Emit HWP 3.x Picture special code `11` + picture header + EOF binary data block for embedded images! |
| **`OleObject` (Nested CFB + 16-byte Root CLSID)** | **MUST PRESERVE**: Write `SHAPE_COMPONENT_OLE` (`0x54`) + write nested CFB in `/BinData/BINxxxx.ole` preserving the exact 16-byte Root Entry CLSID at directory offset `+80` so reference viewers recognize embedded Equation/Spreadsheet/Chart OLE objects. | **MUST ADD**: Emit `<hp:ole>` with `objectType`, `binaryItemIDRef`, `hasMoniker`, `drawAspect`, `eqBaseLine`, `extent`, and `<hp:lineShape>`. | Emit `<OLE>` referencing `<BINDATA>`. | Emit OLE/Picture block or record in `ContentLossReport`. |
| **`Chart` (`RichChartObject` / OOXML Chart)** | Emit `$ole` / `CHART_DATA` (`0x5F`) linked to BinData/OLE payload + fallback EMF/PNG preview if present. | Emit `<hp:chart chartIDRef="Chart/chartN.xml"/>` + register in `content.hpf` + write/surgically-patch `Chart/chartN.xml`. | **MUST ADD**: Emit `<CHART>` or fallback preview `<PICTURE>` + log loss if chart XML unsupported in HML 2.x. | Record in `ContentLossReport` (or emit rendered preview image). |
| **`FormObject` & `VideoObject`** | Emit `CTRL_HEADER("form")` + `FORM_OBJECT` (`0x5B`) with full properties/XML; `CTRL_HEADER("vid ")` + `VIDEO_DATA` (`0x62`). | Emit `<hp:btn>`, `<hp:checkBtn>`, `<hp:radioBtn>`, `<hp:comboBox>`, `<hp:edit>`, `<hp:scrollBar>`, and `<hp:video>` with full attributes. | **MUST ADD**: Emit `<FORMOBJECT>` (button/checkbox/radio/combo/edit) in `<BODY>`. | Log loss in `ContentLossReport`. |
| **Rich `HeaderFooter`, `MasterPage`, `LineNumberShape`, `ColumnDef`, `PageNumPos`, `PageNumCtrl`, `PageHiding`, `AutoNum`, `NewNum`, `Memo`** | Emit all section/page controls (`head`/`foot`, tail `MasterPage` with `master_page_count` & `OptionalPage`/`LastPage`, `0x59` `LINE_NUMBER_SHAPE`, `cold` with proportional weights summing to `32768`, `pgnp`/`pgct`/`pghd`/`atno`/`nwno`, `%%me` + `MEMO_LIST` `0x5D` tail). | Emit `<hp:header>`/`<hp:footer>`, `Contents/masterpage*.xml` with `applyPageType`/`pageDuplicate`/`pageFront`/`replaceBase`, `<hp:lineNumberShape>`, `<hp:colPr>`, `<hp:pageNum>`, `<hp:pageNumCtrl>`, `<hp:pageHiding>`, `<hp:autoNum>`, `<hp:newNum>`, `<hp:fieldBegin type="MEMO">` + `<hp:memo>`. | **MUST ADD**: Emit `<HEADER>`/`<FOOTER>`, `<MASTERPAGE>`, `<COLDEF>`, `<AUTONUM>`, `<NEWNUM>`, `<PAGENUMCTRL>`, `<PAGEHIDING>`, `<MEMO>`, `<LINENUMBERSHAPE>`, and `<TAIL><SCRIPTCODE>`! | **MUST ADD**: Emit HWP 3.x special codes `15` (`ColumnDef`), `16` (`HeaderFooter`), `18` (`AutoNum`), `19` (`NewNum`), `20` (`PageNumPos`), `21` (`PageHiding`), `22` (`MailMerge`/Field), `23` (`Bookmark`), `24` (`Dutmal`/Ruby), `25` (`CharOverlap`), `28` (`Equation` box with native script) — plus full KSSM/Johab Hangul + Hanja (`0x4000..0x7FFF`) `unicode_to_hnchar` encoding! |

---

## 5. WASM API & Cross-Surface Alignment (`src/wasm_api.rs`)

To expose all Campaign 2 capabilities cleanly to WebAssembly hosts, CLI, and MCP without duplicating logic, `wasm_api.rs` extends `HwpDocument` with thin JSON/typed bridges delegating directly to `EditorSession`, Query Optimizer v4, `TemplateEngine`, `HwpDiagnostic`, and `serializer::patch`:

| Surface Area | New WASM / External Methods |
| :--- | :--- |
| **Editor & Selection** | `getSelectionJson()`, `setSelectionJson(selJson)`, `extendCellSelection(tableJson, r, c)`, `moveCaretEx(motion, extendSelection)`, `smartEnter()`, `smartBackspace()`, `smartDelete()`, `smartTab(shift)`. |
| **Korean IME** | `imeCompositionStart(initial?)`, `imeCompositionUpdate(text, caretUtf16, clausesJson?)`, `imeCompositionCommit(finalText)`, `imeCompositionCancel()`, `getImeCandidateRectJson()`. |
| **Rich Clipboard** | `copyRichClipboardJson()` (returns `{ internalHwpx, html, markdown, rtf, plainText }`), `pasteRichClipboard(format, payload, mode?)`, `copyTableTransposed()`, `pasteTableTransposed()`. |
| **Viewport, Tiles & Handles** | `setViewportJson(viewportJson)`, `stepDeferredPagination(budget)`, `getDirtyTileMaskJson(page, dpi)`, `hitTestSceneJson(page, x, y, tol)`, `getObjectHandlesJson(objId)`, `previewObjectTransformJson(objId, transformJson)`, `getLiveTocJson()`, `getDocumentStatsJson()`. |
| **Query v4 & Autocomplete** | `explainAnalyzeQueryJson(queryJson)`, `autocompleteJson(prefix, limit)`, `queryCacheStatsJson()`. |
| **Templates & Diagnostics** | `inspectTemplateJson()`, `renderTemplateJson(dataJson, optsJson?)`, `formatDiagnosticsJson(locale?)`. |
| **Surgical & Encrypted Save** | `saveSurgicalBytes(optsJson?)` (patches original bytes in-place for HWPX/HWP5), `exportHwpWithPassword(pw)`, `exportHwpxWithPassword(pw)`, `checkPackageIntegrityJson()`. |

---

## 6. Verification & Acceptance Test Matrix

Implementers of Waves 12+ MUST validate every Campaign 2 subsystem against the following concrete acceptance gates:

1. **Editor Kernel Tests**:
   - Grapheme-cluster cursor & backspace tests on Hangul syllables, NFD Jamo, Emoji ZWJ sequences, flags, surrogate pairs, and HWP inline control slots (`Tab`, `Field`, `Equation`, `Picture`).
   - Soft-wrap affinity round-trip (`Trailing` at end of line $L_k$ vs. `Leading` at start of line $L_{k+1}$), vertical `preferred_x` preservation, and `tategaki` vertical caret geometry.
   - Merged-cell `CellRange` fixed-point expansion across L-shaped and stair-stepped `row_span`/`col_span` merges.
   - Korean IME session invariant: 20 sequential `composition_update` calls produce **0** undo frames and **0** revision increments; `composition_commit` produces **1** atomic undo frame; `composition_cancel` restores prior selection with **0** mutations; mid-composition `Enter` commits then splits cleanly.
   - Rich clipboard round-trip: copy formatted table with bold/color/merged cells/equation → HTML5 / GFM / RTF / PlainText / Internal HWPX → paste back into a second document verifying ID remapping and zero style/asset corruption.
   - Smart editing: `Enter` exiting empty list item, `Enter` exiting heading to body style, `Tab` at bottom-right cell auto-appending a styled row and updating `=SUM(ABOVE)`, `Backspace` at cell `(r, c)` paragraph 0 refusing to corrupt table grid.
   - Viewport & handles: single-character edit marks strictly localized 256×256 dirty tiles (`< 25%` of page tiles); rotated 8-point resize keeps opposite anchor stationary within `< 0.01 px`; live TOC matches paginated page numbers; Korean `eojeol` and `200-char manuscript page` stats verified.
2. **Query Optimizer v4 Tests**:
   - Roaring BitSet exhaustive property tests across all 9 container × container operations (`Array`, `Bitmap`, `Run`) verified against a reference `BTreeSet<u32>` oracle; auto-promotion at `4097`, auto-demotion at `4096`, run-length compression reducing contiguous 10,000-ID section range from 8 KiB to 4 bytes.
   - B-Tree range index exact equivalence against linear scan for `font_size_pt`, `page_index`, `table_rows/cols`, and `char_count`.
   - Compact Trie + Hangul Jamo prefix tests: `"ㅎㄱ"` → `"한글"`, `"한ㄱ"` → `"한글문서"`, `"일ㄱ"` → `"읽기"`, plus top-K frequency ordering.
   - Cost-based planner & `EXPLAIN ANALYZE`: verifies selectivity-ordered intersection, columnar filter pushdown activation, non-zero/consistent operator telemetry, and adaptive LRU+LFU cache shielding hot queries from a 500-query one-shot scan burst.
3. **DX, Template Engine & Diagnostics Tests**:
   - `HwpDoc` 1-line end-to-end flows (`open → find → render_template → recalc_tables → validate → save`).
   - Template Engine: split-run `{{var}}` across 3 `Run`s preserves first-run `CharShape`; nested `{{#if}}` + `{{#each}}` dynamic table row cloning expands 1 prototype row into 50 styled rows, shifts below-table formulas, recalculates `=SUM(ABOVE)` accurately, replaces `{{image:logo}}` with `Contain` aspect ratio, and reports missing variables with `HWP2X-E401` + `did_you_mean`.
   - Diagnostics: bilingual `EN`/`KO` rendering, `NO_COLOR` ANSI stripping, valid JSON schema, and Damerau-Levenshtein suggestions across typoed fields/actions/functions/filters.
4. **Surgical Patcher & Full Encoder Parity Tests**:
   - **HWPX Surgical Bit-Identity Gate**: Patch 1 paragraph inside an `.hwpx` package containing `ho:*` extensions, unknown namespaces, `Chart/chart1.xml`, `BinData/*`, and 3 sections → verify untouched sections, `header.xml`, `BinData/*`, and `Chart/chart1.xml` are **bit-for-bit identical** (identical SHA-256 and raw ZIP compressed stream), `PackageCheckReport` has 0 errors, and re-parsing yields the exact edited text.
   - **HWP 5.0 Surgical Bit-Identity Gate**: Patch 1 paragraph inside a multi-section `.hwp` with `DocOptions/_LinkDoc`, `Scripts/*`, OLE `BinData` (with Root CLSID), and `DocInfo`/`Section` seals → verify untouched sections, `DocInfo` (when styles unchanged), OLE CLSIDs, and auxiliary CFB streams are preserved verbatim, `surgical_insert_record` updates `ID_MAPPINGS` accurately, and HWP 5.0 re-parse passes with zero anomalies.
   - **Encryption & Multi-Format Parity Gate**: Round-trip password-encrypted HWP 5.0 (`EncryptVersion=4`) and HWPX (ODF 1.2) save → reopen with correct password succeeds & wrong password returns `HWP2X-E006`; verify every newly completed encoder across HWP5, HWPX, HML 2.x, and HWP 3.x (including HWP 3.x multi-run `CharShape`, pictures, special codes `15..28`, and Hanja).
   - **Zero Regression Gate**: All unit/integration tests, tracked sample corpus manifest verification (`fixtures/samples/MANIFEST.sha256.tsv`), tracked HWP5↔HWPX visual parity pairs (`<= 2.0%`), PDF round-trip parity (`<= 2.0%`), and fail-closed malformed fixtures remain 100% green.
