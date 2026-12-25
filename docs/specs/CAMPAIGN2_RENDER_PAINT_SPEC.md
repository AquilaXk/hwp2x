# Clean-Room Engineering Specification: Campaign 2 Renderer, OpenType Shaping, Unified Layout v2 & Paint IR Engine

**Target Repository:** `hwp2x` (`AquilaXk/hwp2x`, Apache-2.0)  
**Document Scope:** Campaign 2 Architectural Upgrade — Pure-Rust OpenType Shaping (`GSUB`/`GPOS`), Pure-Rust TrueType Subsetter, Cache-Line/Bit-Level Optimization, Unified Incremental Layout Engine v2, Deep Hancom Compatibility Edge-Case Matrix, Paint IR Optimizer, 256×256 Dirty-Tile Engine, Skyline `GlyphAtlas`, and PDF/PNG/SVG Backend Upgrades.  
**Predecessor Specification:** Extends and supersedes gap items from [RENDERER_AND_PAINT_SPEC.md](RENDERER_AND_PAINT_SPEC.md) (Campaign 1, Waves 1–10).  
**Clean-Room Rule:** Pure prose, algorithmic, mathematical, and tabular engineering specification written entirely from first principles and public standards (OpenType 1.9, TrueType SFNT, ISO 32000-1 PDF 1.7, SVG 1.1, UAX #9/#14/#29, KS X 6101 HWPX, HWP 5.0 Binary Specification). Zero third-party source code, comments, or copied lookup tables are included.

---

## 0. Executive Architecture & Campaign 2 Gap Matrix

### 0.1 Baseline Assessment (`hwp2x` Wave 10) vs. Campaign 2 Target

At the close of Campaign 1 (Wave 10), `hwp2x` achieves 100% visual parity across all 20 Hancom Viewer PDF oracle pages (`<= 0.85%` pixel mismatch, SSIM `0.9690–0.9924`), all 40 real HWP5↔HWPX pairs (average `0.052%` mismatch, SSIM `0.9988`), `0.000%` self HWP5↔HWPX round-trip, and `209/209` unencrypted corpus stability. However, inspecting the current clean-room codebase reveals four structural bottlenecks that Campaign 2 resolves:

1. **No True OpenType Shaping or Font Subsetting**: Text measurement (`src/renderer/font_metrics.rs`) resolves individual codepoints via `ttf-parser` `cmap`/`hmtx` and legacy `kern` tables only. There is no `GSUB` substitution (`liga`, `vert`, `vrt2`, `ljmo`, `vjmo`, `tjmo`), no `GPOS` positioning (class-based pair kerning, mark-to-base, mark-to-mark), no `GDEF` glyph classification, no pure-Rust TrueType subsetter, and no lock-free Hangul fast path or cache-line-aligned Structure-of-Arrays (SoA) glyph buffer.
2. **Dual Legacy v1 / Modern v2 Layout Split**: CLI, WASM, MCP, fixed HTML export, and PDF-import pipelines still invoke the monolithic v1 pipeline (`paginate_document` -> `LayoutPage` -> `PageLayerTree` v1), while the modular v2 stack (`typeset`, `float_placement`, `table_layout`, `pagination`, `shapes`, `equation` -> `PaintDocument` v2) operates in parallel. In addition, several Hancom layout semantics already modeled in `src/model/` — including the 20-byte `LayoutCompatibility` flags, `widow_orphan` / `keep_with_next` / `keep_lines_together` lookahead pagination, document grid snapping (`snap_to_grid`), contour polygon extraction for `Tight`/`Through` wrapping (`local_contour` is currently passed as `None`), 3+-page straddling `row_span` continuation, nested table splitting inside `CellBreak` cells, border T-junction/cross-junction miter topology, and full `tategaki` vertical section pagination — require completion and unification.
3. **Unoptimized Paint IR & Full-Frame Redraws**: `src/paint/` provides scene construction, resource deduplication, capability lowering, and validation, but lacks an IR optimization pipeline (state/transform elision, clip culling, adjacent fill/stroke batching, opaque occlusion culling), lacks a 256×256 `TileGrid` bitmask dirty-rect engine for 60fps WASM/Canvas2D interactive editing, and lacks a Skyline 2D bin-packing `GlyphAtlas` for fast raster text blitting.
4. **Backend Searchability & Raster/Vector Efficiency Gaps**:
   - `pdf.rs` emits only built-in Type1 Helvetica (`/F1..F4`) for ASCII and falls back to vector paths for Korean/CJK/non-ASCII text, preventing native searchable/copyable Korean PDFs without subsetted `CIDFontType2` + `/ToUnicode` CMap embedding.
   - `png.rs` allocates a full-page `tiny_skia::Mask` on every `push_clip`, re-rasterizes glyph paths repeatedly without an alpha atlas, and lacks mipmap/box-filtered downsampling for crisp scaled images.
   - `svg.rs` lacks optional subsetted `@font-face` embedding and full content-addressed `<defs>` deduplication across gradients, patterns, clip paths, images, and repeated vector glyph symbols.

### 0.2 Campaign 2 Target Architecture & Module Graph

All Campaign 2 subsystems MUST remain **100% pure Rust, zero C/C++ FFI, WASM-compatible (`wasm32-unknown-unknown`)**, and strictly deterministic (using `BTreeMap` or insertion-ordered vectors wherever iteration order can affect output).

```mermaid
flowchart TD
    DOC["Document / DocumentLossless (src/model/)"] --> ENGINE["Unified Layout Engine v2 (src/renderer/layout_v2/)"]
    subgraph FONT["Font & OpenType Stack (src/renderer/opentype/ & subset/)"]
        FE["FontEnvironment + System/Embedded Faces"]
        SH["OpenType Shaper (cmap/GDEF/GSUB/GPOS/vmtx)"]
        FP["Lock-Free ASCII & Hangul Fast Paths + SoA Buffer"]
        SUB["Pure-Rust TrueType Subsetter (10-Table SFNT)"]
    end
    subgraph LAYOUT["Unified Fixed-Point Layout Pipeline"]
        TS["Typeset (7-Script, Kinsoku, BiDi, Vertical, Ruby)"]
        FL["Float Placement (Anchor Scopes + Contour Extraction)"]
        TB["Table Layout (Min/Max Auto-Fit, N-Page CellBreak, Junction Miters)"]
        PG["Lookahead Pagination (Keep/Widow, Multi-Col + Footnote Fixed-Point)"]
        EQ["Equations & Drawing Shapes"]
    end
    ENGINE --> FONT
    ENGINE --> LAYOUT
    LAYOUT --> PIR["PaintDocument / SceneLayerTree v2 (src/paint/)"]
    PIR --> OPT["Paint IR Optimizer (Elision, Clip Cull, Batch, Occlusion)"]
    OPT --> TILES["256x256 TileGrid Dirty-Rect Diff Engine (src/paint/tiles.rs)"]
    OPT --> ATLAS["Skyline 2D GlyphAtlas & Subpixel Cache (src/paint/glyph_atlas.rs)"]
    OPT --> PDF["PDF 1.7 Backend (Subsetted CIDFont2 + ToUnicode | --text-as-paths)"]
    OPT --> PNG["PNG Backend (tiny-skia + Scissor Clips + Mipmap + Atlas)"]
    OPT --> SVG["SVG Backend (Subsetted @font-face + Deduplicated defs)"]
    TILES --> WASM["60fps WASM / Canvas2D Incremental Replay"]
    SUB --> PDF
    SUB --> SVG
```

### 0.3 Campaign 2 Non-Regression & Determinism Invariants

Every implementation wave derived from this specification MUST uphold all existing release gates without exception:

- **Hancom PDF Oracle Parity**: 20/20 pages (`aligns.hml` 16 pages, `formatting_table.hml`, `exambank_math_equations_min.{hwp,hwpx,hml}`) MUST preserve exact page counts and stay `<= 0.85%` pixel mismatch (8×8 luminance SSIM `>= 0.9690`) at 96 DPI.
- **Cross-Format HWP5 ↔ HWPX Parity**: 40/40 real corpus pairs MUST stay `<= 1.25%` mismatch (mean `<= 0.06%`, SSIM `>= 0.998`).
- **Self Round-Trip & Corpus Stability**: `0.000%` mismatch on `sample.hwp -> sample.hwpx` at 96/120 DPI; `<= 2.0%` on PDF round-trip; `209/209` unencrypted corpus documents render with zero panics or failures.
- **Byte-Level Determinism**: Repeated PDF, SVG, PNG, and subsetted TrueType font generations from identical inputs MUST produce SHA-256 bit-identical byte streams across platforms and thread counts.
- **Safety & Preflight Caps**: Untrusted fonts, malformed OpenType tables, pathological nesting, and adversarial documents MUST hit deterministic bounds without panicking, infinite looping, or unbounded memory growth.

---

## 1. OpenType Shaping (`GSUB`/`GPOS`) & Pure-Rust TrueType Subsetter

### 1.1 Pure-Rust OpenType Shaping Engine (`src/renderer/opentype/`)

The shaper reads raw SFNT font bytes directly (building on `ttf-parser`'s safe table-slice accessors without external C/C++ or HarfBuzz bindings) and executes a deterministic, script-aware OpenType shaping pipeline tailored to Korean, CJK, Latin, Math/Symbol, and BiDi HWP documents.

#### 1.1.1 Required OpenType Tables & Parsing Contract

| SFNT Table | Required Subtable Formats & Structures | Behavioral Role & Safety Guard |
| :--- | :--- | :--- |
| **`cmap`** | Format 4 (BMP segmented delta/range), Format 12 (32-bit segmented coverage for CJK Ext-B–G, math alphanumerics, emoji), Format 14 (Unicode Variation Sequences — default & non-default UVS for CJK ideographic variation selectors `U+E0100..U+E01EF` and `U+FE00..U+FE0F`). | Prefer `(Platform 3, Encoding 10)` Format 12, then `(Platform 0, Encoding 4/3)`, then `(Platform 3, Encoding 1)` Format 4. Always apply Format 14 UVS override when a base scalar is immediately followed by a variation selector. Return `GlyphId(0)` on miss without panicking. |
| **`hhea` / `hmtx`** | Horizontal header (`numberOfHMetrics`, `ascender`, `descender`, `lineGap`) and long horizontal metrics `(advanceWidth: u16, lsb: i16)` + trailing `lsb` entries. | Clamp out-of-range GIDs to `last_advance_width`; validate `units_per_em` in `16..=16384`. |
| **`vhea` / `vmtx` / `VORG`** | Vertical header, vertical metrics `(advanceHeight: u16, topSideBearing: i16)`, and optional CFF `VORG` vertical origin table. | Used in `tategaki` vertical writing; when `vmtx` is absent, synthesize vertical advance as `ascender - descender` (or `1.0 * units_per_em`) and center horizontally on the column centerline. |
| **`kern`** | Legacy Microsoft Format 0 sorted `(left_gid, right_gid, value: i16)` binary-searchable pair list (plus optional AAT state-free Format 0 fallback). | Consulted ONLY when `CharShape.use_kerning` is enabled AND the face lacks a `GPOS` `kern` feature lookup (preventing double-kerning). |
| **`GDEF`** | Version 1.0 / 1.2 / 1.3: `GlyphClassDef` (1 = Base, 2 = Ligature, 3 = Mark, 4 = Component), `MarkAttachClassDef`, and `MarkGlyphSetsDef` (Format 1 coverage sets). | Drives OpenType lookup flag filtering (`IgnoreBaseGlyphs`, `IgnoreLigatures`, `IgnoreMarks`, `MarkAttachmentType`, `UseMarkFilteringSet`) during both `GSUB` and `GPOS` execution. |
| **`GSUB`** | Version 1.0 / 1.1: `ScriptList`, `LangSys`, `FeatureList`, `LookupList`. Required LookupTypes: **1** (Single Subst Format 1 delta & Format 2 array), **2** (Multiple Subst 1-to-N), **3** (Alternate Subst), **4** (Ligature Subst N-to-1 with component cluster merging), **5** (Context Subst Formats 1–3), **6** (Chaining Context Subst Formats 1–3 with backtrack/input/lookahead matching), **7** (Extension Substitution wrapper resolving 32-bit offsets), **8** (Reverse Chaining Contextual Single Subst). | **Malformed Version Guard**: If `GSUB` header `majorVersion != 1` (e.g., broken legacy Korean fonts with `majorVersion == 0`), cleanly treat `GSUB` as absent rather than erroring or crashing. Enforce binary search (`O(log N)`) on Coverage Format 1/2 and ClassDef Format 1/2 tables. Cap output buffer expansion at `max(4 * input_len, input_len + 64)` and cap nested contextual lookup recursion depth at `16`. |
| **`GPOS`** | Version 1.0 / 1.1: `ScriptList`, `LangSys`, `FeatureList`, `LookupList`. Required LookupTypes: **1** (Single Adjustment Formats 1–2), **2** (Pair Adjustment Format 1 explicit pair sets AND Format 2 2D ClassDef matrix), **3** (Cursive Attachment for Arabic joining), **4** (Mark-to-Base Attachment with base/mark Anchor Formats 1–3), **5** (Mark-to-Ligature Attachment tracking component index), **6** (Mark-to-Mark Attachment), **7** (Context Pos), **8** (Chaining Context Pos), **9** (Extension Positioning). | Parse `ValueRecord` bitmasks (`XPlacement`, `YPlacement`, `XAdvance`, `YAdvance`, skipping device/variation table offsets safely). Apply mark attachment relative to the immediately preceding non-ignored base/ligature/mark glyph without advancing the pen cursor for non-spacing marks. |

#### 1.1.2 Feature Activation & Script Shaping Policy for HWP Documents

Every text run enters the shaper partitioned into homogeneous `(FontFaceId, ScriptTag, LangSysTag, Direction, WritingMode)` sub-runs:

1. **Script & Language Tag Mapping**:
   - Hangul syllables, Jamo, and Old Hangul -> Script `hang` (fallback `DFLT`), Language `KOR ` (fallback `dflt`).
   - Hanja / CJK ideographs -> Script `hani` (fallback `DFLT`), Language `KOR ` / `JAN ` / `ZHS ` / `ZHT ` per slot/document locale.
   - Kana -> Script `kana`, Language `JAN `.
   - Latin / Greek / Cyrillic -> Script `latn` / `grek` / `cyrl`, Language `dflt`.
   - Arabic / Hebrew -> Script `arab` / `hebr`, Language `dflt`.
2. **Canonical Feature Schedule (Applied in Strict Lookup-Index Order)**:
   - **Always-On Structural Features**: `ccmp` (glyph composition/decomposition), `locl` (localized CJK/Korean punctuation and glyph variants), `rlig` (required ligatures), `calt` (contextual alternates).
   - **Latin Standard Ligatures (`liga`)**: Enabled by default for Latin script runs, **automatically disabled** whenever `CharShape.spacing != 0` (explicit letter-spacing/tracking), `ParaShape.alignment == Distribute`, or inter-character justification expansion is active, so ligatures (`fi`, `fl`, `ffi`) never glue together when characters must stretch apart.
   - **Vertical Writing (`vert`, `vrt2`)**: Activated exclusively when `WritingMode` is vertical (`tategaki`). `vrt2` is preferred for rotated/vertical CJK punctuation and brackets, falling back to `vert`. If a character's glyph is unchanged by `vert`/`vrt2` and belongs to the CJK vertical-punctuation substitution set (brackets, corner quotes, dashes, ellipses, prolonged sound mark, small kana), the shaper applies the deterministic Unicode Vertical Forms (`U+FE10..U+FE1F`, `U+FE30..U+FE4F`) fallback or marks the glyph with a `NEEDS_CW90_ROTATION` flag.
   - **Old Hangul (`옛한글`) Conjoining Jamo Pipeline (`ljmo`, `vjmo`, `tjmo`)**:
     - Segment contiguous Conjoining Jamo runs (`U+1100..U+11FF`, `U+A960..U+A97F`, `U+D7B0..U+D7FF`) into canonical Hangul syllables matching `L+ V+ T*` (with Tone Marks `U+302E`/`U+302F` attached to the syllable cluster).
     - Normalize modern composable `(L, V, T?)` triples to NFC precomposed Hangul (`U+AC00..U+D7A3`) when lossless.
     - For archaic syllables that cannot compose to NFC, retain the Jamo sequence as a single indivisible cluster and apply per-glyph feature masks: `ljmo` on leading consonants (`L`), `vjmo` on medial vowels (`V`), and `tjmo` on trailing consonants (`T`), followed by `ccmp` and `GPOS` mark positioning.
     - Map legacy Hancom Old-Hangul PUA codepoints (`U+E0BC..U+F8FF`) through the clean-room PUA decomposition/mapping table before shaping. If the active font lacks `ljmo`/`vjmo`/`tjmo` tables (common on generic system fonts), activate **Geometric Jamo Synthesis Fallback**: scale and position `L`, `V`, `T` glyphs inside a single normalized em-square box (top-left/top for `L`, right/bottom for `V`, bottom for `T`) so Old Hangul remains legible without broken tofu boxes.
   - **Pair Kerning & Mark Positioning (`GPOS`: `kern`, `mark`, `mkmk`, `curs`)**:
     - Enable `GPOS` `kern` strictly when `CharShape.use_kerning == true` (matching Hancom Viewer, which disables kerning by default unless opted in per `CharShape`).
     - Always enable `mark` (mark-to-base) and `mkmk` (mark-to-mark) for combining diacritics (`Mn`), Hangul tone marks, and phonetic annotations; if a font lacks `GPOS` mark anchors for a combining mark, fall back to deterministic horizontal bounding-box centering over the base glyph's ascent (above-marks) or below descent (below-marks) with zero pen advance.
   - **BiDi / Arabic Joining**: Resolve UAX #9 visual run order before shaping; for Arabic runs, compute Unicode Joining Type (`R`, `L`, `D`, `C`, `U`, `T`) per character to assign positional feature masks (`isol`, `init`, `medi`, `fina`), execute `GSUB`/`GPOS` in logical order, then reverse glyph output order for left-to-right visual emission while preserving original UTF-8 cluster byte indices for `TextSourceTable`.

#### 1.1.3 Cluster Monotonicity & Source Mapping Invariant

Every shaped glyph carries a `cluster: u32` byte offset into the input UTF-8 run. When a `GSUB` ligature merges glyphs with clusters `[c0, c1, ..., ck]`, the resulting ligature glyph inherits `min(c0..ck)` and records `cluster_span_len` so cursor hit-testing and PDF `/ToUnicode` CMap emission can map the single GID back to the full multi-codepoint Unicode sequence (e.g., `f` + `i` -> `U+0066 U+0069`, or archaic Jamo `L+V+T`). When a `GSUB` Multiple substitution expands 1 glyph into $N$ glyphs, all $N$ glyphs share the originating `cluster` value.

---

### 1.2 Pure-Rust TrueType Font Subsetter (`src/renderer/subset/`)

To produce compact, self-contained, searchable PDF 1.7 documents (with full Korean/CJK copy-paste) and lightweight SVG `@font-face` embeds without C/C++ dependencies, `hwp2x` implements a deterministic pure-Rust TrueType (`glyf`/`loca`) subsetter.

#### 1.2.1 Input Classification, Embeddability & Fallback Rules

1. **SFNT Flavor Check**:
   - **TrueType Outlines (`0x00010000` or `true`)**: Fully supported by the 10-table subsetter.
   - **TrueType Collection (`.ttc`, tag `ttcf`)**: Extract the selected `face_index` Offset Table from the TTC header and subset that face cleanly as a standalone single-face `.ttf`.
   - **CFF / OpenType (`OTTO`)**: Do not corrupt CFF outlines by forcing a `glyf` table. Either pass through intact for PDF `CIDFontType0C` (when size is within budget) or cleanly signal `SubsetFallback::UseOutlines` so PDF falls back to vector paths (with invisible searchable text layer if enabled) and SVG falls back to deduplicated glyph `<path>` symbols.
2. **Permission & Safety Checks**:
   - Inspect `OS/2.fsType`: honor `Restricted License` (`0x0002` alone) according to caller policy (`allow_preview_print_embed = true` by default for document export; reject strictly restricted fonts cleanly with a structured diagnostic rather than silent failure).
   - Enforce preflight guards: reject input fonts exceeding `64 MiB`, `numTables > 64`, or `numGlyphs == 0`.

#### 1.2.2 Step-by-Step Subsetting Pipeline

**Step 1 — Glyph Reachability & Composite Transitive Closure**
- Initialize the retained GID set $R$ with `GlyphId(0)` (`.notdef`, mandatory per TrueType and PDF specs).
- Insert every GID produced by the OpenType shaper across all pages using this face, plus the space glyph (`cmap(' ')`) if present.
- Perform a breadth-first worklist traversal over `glyf` records for every `gid` in $R$:
  - Locate the glyph slice `[loca[gid] .. loca[gid + 1])` inside the source `glyf` table. Empty glyphs (`start == end`, e.g., space) have no components.
  - Read the big-endian signed 16-bit `numberOfContours` at offset `0`.
  - If `numberOfContours >= 0`: simple glyph; no child components.
  - If `numberOfContours < 0`: composite glyph. Starting at byte offset `10` (immediately after the 10-byte bounding box header), loop while `MORE_COMPONENTS` (`0x0020`) is set:
    1. Read `flags: u16` and `component_gid: u16`.
    2. If `component_gid` is valid (`< numGlyphs`) and not yet in $R$, insert it into $R$ and push onto the worklist (guarded by a max composite recursion depth of `32` and cycle protection).
    3. Advance the cursor past arguments based on `flags`:
       - `ARG_1_AND_2_ARE_WORDS` (`0x0001`): +4 bytes, else +2 bytes.
       - `WE_HAVE_A_SCALE` (`0x0008`): +2 bytes.
       - `WE_HAVE_AN_X_AND_Y_SCALE` (`0x0010`): +4 bytes.
       - `WE_HAVE_A_TWO_BY_TWO` (`0x0080`): +8 bytes.
    4. Bounds-check every slice advance against the glyph's byte length; on truncated composite data, abort component scan safely without panicking.

**Step 2 — Deterministic Dense GID Remapping**
- Sort $R$ strictly in ascending original-GID order: `[0, g_1, g_2, ..., g_{K-1}]`.
- Construct the bijective map `old_to_new: BTreeMap<u16, u16>` mapping `0 -> 0` and `g_i -> i` (`0 <= i < K`), and inverse array `new_to_old: Vec<u16>` of length $K$.
- Dense remapping ensures `loca` and `hmtx` shrink from potentially 65,535 entries (common in Noto Sans CJK / Malgun Gothic) down to `K` entries (typically `40..600` for an ordinary Korean document), reducing embedded font size by **95%–99%**.
- Derive a deterministic 6-character uppercase ASCII subset tag (`A..Z` base-26 encoded from the first 32 bits of SHA-256 over `(source_font_sha256, new_to_old)`) to form `/BaseFont /TAGTAG+PostScriptName` per ISO 32000-1 §9.6.4.

**Step 3 — 10-Table SFNT Reconstruction Matrix**

| Table Tag | Exact Subset Construction Rules |
| :--- | :--- |
| **`head`** | Copy 54-byte source `head`. Set `checkSumAdjustment` (bytes `8..12`) to `0x00000000` prior to hashing. Set `indexToLocFormat` (bytes `50..52`) to `0` (short 16-bit half-offsets) if assembled `glyf.len() <= 131_070` and every glyph offset is even; otherwise set to `1` (long 32-bit offsets). Preserve `unitsPerEm`, `fontRevision`, `flags`, `macStyle`, `lowestRecPPEM`, and font bounding box (or tighten `xMin/yMin/xMax/yMax` across retained glyphs). |
| **`hhea`** | Copy 36-byte source `hhea`. Compute trailing constant-advance run length across `new_to_old` to minimize `numberOfHMetrics` (bytes `34..36`, always `>= 1` and `<= K`). Recompute `advanceWidthMax`, `minLeftSideBearing`, `minRightSideBearing`, and `xMaxExtent` from retained glyphs. Preserve `ascender`, `descender`, `lineGap`, caret slope/offset. |
| **`hmtx`** | Emit `numberOfHMetrics` big-endian `(advanceWidth: u16, lsb: i16)` records for `new_gid = 0..numberOfHMetrics`, followed by `K - numberOfHMetrics` big-endian `lsb: i16` records for remaining GIDs. |
| **`maxp`** | Copy 32-byte TrueType v1.0 `maxp` (or 6-byte v0.5 if source lacks hinting fields). Overwrite `numGlyphs` (bytes `4..6`) with `K as u16`. Preserve all maxima (`maxPoints`, `maxContours`, `maxCompositePoints`, `maxCompositeContours`, `maxZones`, `maxTwilightPoints`, `maxStorage`, `maxFunctionDefs`, `maxInstructionDefs`, `maxStackElements`, `maxSizeOfInstructions`, `maxComponentElements`, `maxComponentDepth`) so rasterizers never under-allocate scratch buffers. |
| **`glyf`** | Iterate `new_gid = 0..K`: record current output offset into `loca_offsets[new_gid]`. For empty glyphs, emit 0 bytes. For simple glyphs, copy raw bytes verbatim (if `strip_hints == true`, zero `instructionLength` and omit the instruction byte slice while preserving flags and x/y coordinates). For composite glyphs, copy bytes while rewriting every component's 2-byte `glyphIndex` field via `old_to_new[component_gid]` (and clearing `WE_HAVE_INSTRUCTIONS` `0x0100` + trailing instructions if `strip_hints == true`). Pad each non-empty glyph record to a 4-byte boundary with `0x00` bytes so both short and long `loca` alignments are satisfied. Append final `loca_offsets[K] = glyf.len()`. |
| **`loca`** | If `head.indexToLocFormat == 0`, emit `K + 1` big-endian `u16` values `(offset / 2) as u16`; if `1`, emit `K + 1` big-endian `u32` values `offset as u32`. |
| **`cmap`** | Build a clean minimal `cmap` header (version 0) mapping retained `(codepoint -> new_gid)` pairs (used directly by SVG `@font-face` and PDF viewers). Always emit **Subtable 1**: Platform 3 (Windows), Encoding 1 (Unicode BMP), **Format 4** sorted contiguous segments with terminal `0xFFFF` sentinel (`segCountX2`, `searchRange`, `entrySelector`, `rangeShift`, `endCode`, `0`, `startCode`, `idDelta`, `idRangeOffset`, `glyphIdArray`). Whenever any retained codepoint exceeds `U+FFFF`, also emit **Subtable 2**: Platform 3, Encoding 10 (Unicode Full), **Format 12** sequential map groups `(startCharCode, endCharCode, startGlyphID)`. |
| **`name`** | Emit Format 0 `name` table containing Windows Unicode BMP (Platform 3, Encoding 1, Language `0x0409`) UTF-16BE strings for NameIDs 1 (Family), 2 (Subfamily), 3 (UniqueID), 4 (FullName), 5 (Version), and 6 (PostScriptName prefixed with the 6-letter subset tag). |
| **`OS/2`** | Preserve source `OS/2` bytes (versions 0–5) verbatim so font weight, width, panose, typographic metrics (`sTypoAscender`/`Descender`/`LineGap`), and Win metrics (`usWinAscent`/`usWinDescent`) match the original face identically. Update `usFirstCharIndex` and `usLastCharIndex` to the min/max retained BMP codepoints (clamped to `0xFFFF`). |
| **`post`** | Emit canonical 32-byte **Format `3.0`** (`0x00030000`) header preserving `italicAngle`, `underlinePosition`, `underlineThickness`, `isFixedPitch`, and zeroing VM memory hints. Format 3.0 requires zero glyph-name strings, keeping the table minimal and valid across all PDF/browser engines. |

*(Optional Hinting & Layout Tables)*: When `strip_hints == false`, also copy `cvt `, `fpgm`, and `prep` verbatim from the source font (if present). For SVG `@font-face` subsetting, if the source font relies on un-rewritable legacy shaping tables (`kern`/`kerx`/`mort`/`morx`/`MATH`/`SVG `) for the page's retained characters, the subsetter reports `SubsetFallback::RetainFullFont` or `SubsetFallback::UseOutlines` rather than silently breaking typography.

**Step 4 — SFNT Table Directory Assembly, Checksums & `checkSumAdjustment`**
1. Collect all non-empty output tables sorted strictly ascending by 4-byte ASCII tag (`OS/2`, `cmap`, `cvt `, `fpgm`, `glyf`, `head`, `hhea`, `hmtx`, `loca`, `maxp`, `name`, `post`, `prep`).
2. Emit the 12-byte Offset Table: `sfntVersion = 0x00010000`, `numTables = N`, `max_p2 = highest power of 2 <= N`, `searchRange = max_p2 * 16`, `entrySelector = log2(max_p2)`, `rangeShift = N * 16 - searchRange`.
3. Reserve `16 * N` bytes for Table Records (`tag: [u8; 4]`, `checkSum: u32`, `offset: u32`, `length: u32`).
4. For each table in sorted tag order:
   - Record `offset` (guaranteed 4-byte aligned) and unpadded `length`.
   - Append table bytes and pad with `0..=3` zero bytes to a multiple of 4.
   - Compute `checkSum` as the wrapping sum of big-endian `u32` words over the 4-byte-padded slice (`head` still has `checkSumAdjustment == 0`).
   - Fill in the Table Record.
5. Compute `whole_font_checksum` as the wrapping sum of big-endian `u32` words across the entire assembled SFNT byte vector.
6. Compute `adjustment = 0xB1B0AFBA_u32.wrapping_sub(whole_font_checksum)` and write it in big-endian at `head_table_offset + 8`.
7. **Output Metadata**: Return `SubsetFontArtifact { ttf_bytes, subset_tag, postscript_name, old_to_new_gid, new_to_old_gid, gid_to_unicode, units_per_em, ascent_du, descent_du, bbox_du }`.

---

### 1.3 Bit-Level & Cache-Line Optimization Design

To sustain sub-millisecond paragraph layout and high-throughput parallel corpus rendering without lock contention, the shaping and metrics layer enforces strict memory-layout and cache-coherency invariants:

#### 1.3.1 `#[repr(C, align(64))]` SoA Shaped Glyph Buffer (`ShapedGlyphBuffer`)

Instead of storing an Array-of-Structs (`Vec<ShapedGlyph>` with padding holes and scattered fields), the shaper writes into a reusable **64-byte cache-line-aligned Structure-of-Arrays (SoA)** container whose parallel lanes align cleanly to x86-64 AVX2/AVX-512 and ARM NEON cache lines:

| SoA Lane | Element Type | Alignment & Sizing | Rationale |
| :--- | :--- | :--- | :--- |
| `glyph_ids` | `u16` | 64-byte aligned, 32 glyphs per cache line | Direct feed to `GlyphAtlas`, `hmtx`, and PDF `<HHHH>` hex emitters. |
| `clusters` | `u32` | 64-byte aligned, 16 clusters per cache line | Byte offset into source UTF-8 run for UAX #14 line breaking & `TextSourceTable`. |
| `x_advances` | `i32` | 64-byte aligned, 16 advances per cache line | Fixed-point 26.6 px (or design units) enabling tight auto-vectorized prefix sums for line width measurement. |
| `y_advances` | `i32` | 64-byte aligned, 16 advances per cache line | Used in vertical `tategaki` runs; skipped entirely on horizontal fast path. |
| `x_offsets` | `i32` | 64-byte aligned, 16 offsets per cache line | `GPOS` placement delta; zero-checked via a single `has_offsets: bool` bit so horizontal emission skips offset additions when false. |
| `y_offsets` | `i32` | 64-byte aligned, 16 offsets per cache line | `GPOS` mark-to-base / baseline shift delta. |
| `flags` | `u8` | 64-byte aligned, 64 glyphs per cache line | Packed bitflags: bit 0 `UNSAFE_TO_BREAK`, bit 1 `IS_MARK`, bit 2 `IS_LIGATURE`, bit 3 `NEEDS_CW90_ROTATION`, bit 4 `IS_SPACE`, bit 5 `CLUSTER_START`, bits 6..7 reserved. |

- **Zero-Allocation Steady State**: `TypesetContext` holds a reusable scratch `ShapedGlyphBuffer` cleared via `truncate(0)` between runs, eliminating per-paragraph heap allocations during reflow.

#### 1.3.2 Bit-Packed `u64` Style & Shaping Cache Keys

Replace heap-allocated `(String, bool, bool, ...)` HashMap keys with deterministic 64-bit integer keys:

- **`ShapingStyleKey(u64)`** (exact bit layout, 0 collisions within supported domain):
  - Bits `0..14` (`14` bits): `font_face_id` (interned deterministic index, up to `16,384` loaded faces).
  - Bits `14..28` (`14` bits): `size_tenths` (`(font_size_px * 10.0).round()`, `0.1..=1638.3 px`).
  - Bits `28..31` (`3` bits): Hancom 7-script slot (`0..=6`).
  - Bits `31..33` (`2` bits): `WritingMode` (`0` Horizontal, `1` VerticalRotateLatin, `2` VerticalUprightLatin, `3` VerticalLR).
  - Bits `33..41` (`8` bits): Active OpenType feature mask (`bit0=kern`, `bit1=liga`, `bit2=vert`, `bit3=vrt2`, `bit4=jamo`, `bit5=rtl`, `bit6=synth_bold`, `bit7=synth_italic`).
  - Bits `41..50` (`9` bits): `ratio_pct` clamped to `50..=200` (encoded as `ratio_pct - 50`).
  - Bits `50..60` (`10` bits): `spacing_pct` clamped to `-50..=200` (biased by `+50`).
  - Bits `60..64` (`4` bits): `profile_and_compat_epoch` (`Screen` vs `Print` + compatibility bit digest).
- **`ShapedRunCacheKey(u128)`** (or `(u64, u64)` pair): `(ShapingStyleKey.0, mix64(fnv1a_64(run_utf8_bytes), run_len))` stored in a bounded generational shard cache (zero `String` key cloning on cache hit; verified against byte length & hash with fallback to direct shaping on eviction).

#### 1.3.3 Lock-Free ASCII & Modern Hangul Fast Paths

Multi-threaded rendering (`corpus-test`, batch PDF/PNG export) previously suffered `RwLock` contention on shared glyph caches. Campaign 2 introduces two lock-free, per-face acceleration tables initialized lazily via `OnceLock`:

1. **Lock-Free ASCII Fast Table (`0x20..=0x7E`, per face)**:
   - Immutable `AsciiFaceMetrics` populated once per face: `[u16; 128]` GIDs, `[u16; 128]` horizontal advances in design units, `has_ascii_ligatures: bool` (pre-scanned from `GSUB` `liga`/`calt` coverage over ASCII GIDs), and a lock-free `Box<[AtomicI32; 16384]>` (`128 × 128`, `64 KB`) pair-kerning matrix storing design-unit kerning values (`i32::MIN` = uncomputed sentinel, populated via `Ordering::Relaxed`).
   - Whenever a horizontal run contains strictly ASCII bytes `0x20..=0x7E` AND (`!liga_enabled || !face.has_ascii_ligatures`), the shaper executes a straight-line loop directly into `ShapedGlyphBuffer` with zero locks, zero `GSUB` table walks, and O(1) kerning lookups.
2. **Lock-Free Modern Hangul Fast Table (`U+AC00..=U+D7A3`, 11,172 syllables, per CJK/Hangul face)**:
   - At face load time, inspect `GSUB` and `GPOS` Coverage tables once to set `hangul_shaping_invariant: bool` (true when no `hang`/`KOR ` substitution or pair-kerning lookup touches any precomposed Hangul syllable — true for virtually all standard Korean fonts including Batang, Dotum, Gulim, Malgun Gothic, Nanum, and Noto Sans/Serif KR).
   - Also record `uniform_hangul_advance_du: Option<u16>` if the font's `hmtx` assigns identical advance width to all sampled/covered Hangul syllables.
   - Allocate lazily on first Hangul hit a flat `Box<[AtomicU32; 11172]>` (`44.7 KB` per active face), packing `(gid: u16) | ((advance_du: u16) << 16)` in a single `u32` (sentinel `0xFFFF_FFFF` = uncomputed).
   - Lookups compute `idx = (ch as u32) - 0xAC00`, perform a single `AtomicU32::load(Ordering::Relaxed)`, and populate on first miss without acquiring any mutex or `RwLock`.
   - **Uniform-Advance Line-Break Shortcut**: During line-width probing in `line_break`, contiguous runs of modern Hangul syllables on a `uniform_hangul_advance_du` face bypass per-glyph metric reads entirely and advance by `count * em_scaled_advance`.

---

## 2. Unified Layout v2 Pipeline & Hancom Compatibility Edge Cases

### 2.1 Architectural Unification Contract (`LayoutEngineV2`)

#### 2.1.1 Retiring the Dual v1/v2 Pipeline Safely

Currently, `hwp2x` maintains two divergent pagination paths (`paginate_document` v1 in `src/renderer/layout.rs` + `pagination/mod.rs` vs. `paginate_document_to_paint_document` v2). Campaign 2 unifies all typesetting, float placement, table layout, pagination, shapes, charts, metafiles, and equations into ONE authoritative **Unified Layout Engine v2 (`src/renderer/layout_v2/`)** emitting `PaintDocument` (Paint IR v2):

1. **Single Authoritative Entry Point**:
   - `LayoutEngineV2::layout_document(lossless: &DocumentLossless, config: &LayoutConfig) -> LayoutOutput` produces `{ paint_document: PaintDocument, page_geometries: Vec<PageGeometry>, checkpoints: Vec<PageCheckpoint>, diagnostics: Vec<LayoutDiagnostic> }`.
   - Every subsystem — `typeset`, `float_placement`, `table_layout`, `pagination`, `shapes`, `equation`, `ooxml_chart`, `emf` — communicates exclusively through strongly typed layout geometry structs and Paint IR v2 `LayerNode`/`PaintCommand` builders.
2. **Legacy v1 Compatibility Bridge**:
   - Existing public v1 APIs (`paginate_document`, `PageLayerTree`, `render_page_svg`, `render_page_png`, `render_pdf_bytes`) are preserved without breaking external callers by providing a deterministic lossless adapter `paint_document_to_legacy_trees(&PaintDocument) -> Vec<PageLayerTree>` once v2 passes the parity cutover gate.
   - CLI (`main.rs`), WASM (`wasm_api.rs`), MCP (`mcp/mod.rs`), fixed HTML export (`html_export/fixed.rs`), and PDF round-trip (`pdf_import/mod.rs`) migrate directly to `PaintDocument` v2 so all surfaces share identical shaping, layout, and backend upgrades.
3. **Zero-Regression Dual-Run Cutover Protocol**:
   - Introduce a verification harness (`HWP2X_LAYOUT_V2_GATE=1`) comparing v2 output against the 20 Hancom PDF oracle pages and 40 HWP5↔HWPX pairs page-by-page before switching the default pipeline.
   - **Hard Cutover Criteria**: 20/20 Hancom PDF oracle pages `<= 0.85%` mismatch, 40/40 HWP5↔HWPX pairs `<= 1.25%` mismatch (mean `<= 0.06%`), `0.000%` self round-trip, 209/209 unencrypted corpus zero panics.

#### 2.1.2 Fixed-Point Incremental Layout & Multi-Pass Convergence

To serve both batch export and 60fps real-time WYSIWYG editing, `LayoutEngineV2` implements a two-level fixed-point engine:

1. **Incremental Page-Boundary Checkpointing**:
   - At the start of every rendered page $p$, record an immutable `PageCheckpoint`:
     - Structural cursor: `(section_idx, para_idx, line_offset, table_continuation_state)`.
     - Flow state: `col_index`, `cursor_y_px`, `active_col_def_hash`, `deferred_floats_hash`, `carryover_footnote_hash`, `endnote_count`.
     - Running counters: `page_number`, `numbering_state_hash`, `auto_num_counters`, `line_number_counter`, `active_header_footer_ids`, `active_master_page_ids`.
   - Maintain a per-paragraph `ParaLayoutCache` keyed by `(ParaContentFingerprint(u64), StyleEpoch(u64), AvailableLanesFingerprint(u64))`.
   - When an editor mutates paragraph `(s, k)`:
     - Identify the earliest page $p_{\text{start}}$ whose checkpoint covers `(s, k)` (stepping back 1 page if `(s, k)` participates in a `keep_with_next` or `widow_orphan` boundary with the preceding page).
     - Retain pages `0 .. p_start` untouched (O(1) pointer reuse!).
     - Re-paginate forward from $p_{\text{start}}$. After emitting each page $p$, compare its exit checkpoint against the previously cached entry checkpoint of page $p + 1$. The moment they match identically (and no global `TotalPage` / `CrossRef` count changed), **halt immediately** and copy all surviving trailing pages `p+1 .. N` with adjusted page indices.
2. **Document-Level Cross-Reference & `TotalPage` Fixed-Point Convergence**:
   - **Pass 1**: Lay out all sections using estimated/cached `TotalPage`, `CrossRef`, and TOC page-number token widths; record every resolved bookmark destination `(bookmark_name -> page_num)` and total page count $P_1$.
   - **Pass 2 (Only if Dirty)**: If $P_1 \neq P_{\text{est}}$ or any referenced bookmark moved to a different page whose formatted numeral width differs (e.g., `9` -> `10`), re-layout ONLY the dirty pages referencing those fields (plus any cascading pages until checkpoint convergence).
   - **Pass 3 (Verification Guard)**: Re-check convergence; hard-cap at 3 passes so pathological self-referential page-number fields (`"Page X of Y"` causing a 9->10 wrap oscillation) stabilize deterministically on Pass 3 without looping.

---

### 2.2 Deep Hancom Compatibility Edge-Case Matrix

#### 2.2.1 `LayoutCompatibility` 20-Byte Bitfield & `CompatibleTargetProgram`

HWP 5.0 (`HWPTAG_LAYOUT_COMPATIBILITY`, tag `0x1F`) and HWPX (`<hh:compatibleDocument><hh:layoutCompatibility>`) carry five 32-bit compatibility flag words (`char_flags`, `para_flags`, `object_flags`, `table_flags`, `footnote_flags`) paired with `CompatibleTargetProgram` (`HWP201X`, `HWP2007`, `HWP2002`, `MSWord`, `OOXML`).

- **Preset Resolution**: Initialize an effective `ResolvedCompatPolicy` from `CompatibleTargetProgram` defaults, then apply every explicit bit from `LayoutCompatibility` when present.
- **Required Behavioral Controls**:

| Flag Group | Hancom Compatibility Policy | Exact Engine Behavior When Enabled |
| :--- | :--- | :--- |
| **Character (`char_flags`)** | `extend_lineheight_to_offset` | Include vertical character offset (`CharShape.offset`) shifts when expanding line ascent/descent under `Percent`/`AtLeast`/`BetweenLines` spacing. |
| | `exclude_overhang_from_lineheight` | Exclude superscript/subscript and accent glyph overhang from line-box ascent/descent inflation (preventing uneven line rhythm in footnote-numbered prose). |
| | `adjust_lineheight_to_font` | Compute nominal line height from actual resolved font `ascent + descent + lineGap` rather than legacy 1.0-em Hancom fixed metrics. |
| | `adjust_baseline_in_fixed_linespacing` | Anchor baseline proportionally within `Fixed` line-height boxes rather than clamping strictly to top + font ascent. |
| | `use_inner_underline` / `fixed_underline_width` | Position underline closer to baseline (inside descent box) and lock underline stroke thickness to a fixed width instead of scaling proportionally with font size. |
| | `do_not_apply_strikeout_with_underline` | Suppress strikeout rendering when underline is simultaneously active on the same run (legacy compat). |
| | `do_not_align_whitespace_on_right` | Allow trailing spaces on right-aligned/justified lines to overhang past the right margin instead of pulling preceding glyphs left. |
| | `do_not_adjust_word_in_justify` | Restrict `Justify` expansion strictly to inter-word spaces (Word-compatible justification) instead of Hancom's hybrid CJK inter-character expansion. |
| | `base_char_unit_on_easian` | Interpret character-unit indents (`first_line_indent`, `left_margin` in char units) using East Asian fullwidth em rather than Latin half-em. |
| **Paragraph (`para_flags`)** | `adjust_para_spacing_at_top_of_page` | Collapse `ParaShape.space_before` to `0` for the very first paragraph placed at the top of a new page or column (unless following a hard page break with explicit spacing). |
| | `do_not_apply_grid_in_table` / `header_footer` / `textbox` | Exempt paragraphs inside tables, headers/footers, or textboxes from snapping to the section's `line_grid`. |
| **Object (`object_flags`)** | `adjust_baseline_of_object_to_bottom` | Align `treat_as_char` inline objects (pictures/tables/shapes) with their bottom edge sitting on the text baseline (instead of matching equation math-axis or center). |
| | `do_not_adjust_empty_anchor_line` | Keep an empty host paragraph that anchors a `TopAndBottom` or `Square` float at zero extra advance when the float pushes downward, matching Hancom's stored-host line-advance semantics. |
| | `overlap_both_allow_overlap` | Allow two floats to overlap ONLY if **both** set `allow_overlap == true` (default Hancom 2010+ behavior) vs. allowing overlap when the newer float sets `allow_overlap == true`. |
| **Table (`table_flags`)** | `do_not_break_nested_table` | Treat nested tables inside a `CellBreak` outer cell as atomic units rather than splitting the nested table across pages. |
| | `apply_cell_spacing_to_outer_border` | Include outer `cell_spacing` margin inside the table's outer border box (default Hancom behavior) vs. collapsing outer cell spacing flush against the outer border. |
| **Footnote (`footnote_flags`)** | `do_not_split_footnote` | Keep each footnote atomic on its anchor page (pushing its referencing body line to the next page if the whole footnote does not fit, unless the footnote alone exceeds a blank page). |
| | `place_footnote_at_bottom_of_column` | Anchor footnotes strictly to the physical bottom of the content area (even on short final pages) vs. floating directly beneath the last body line. |

#### 2.2.2 Exact Line-Height, Baseline & Document Grid-Snap Rules

1. **Line Metric Calculation**:
   - Let $A_{\text{max}}$ and $D_{\text{max}}$ be the maximum resolved font ascent and descent across all runs on the line, $T_{\text{max}} = A_{\text{max}} + D_{\text{max}}$ be the maximum nominal text height, and $I_{\text{above}}, I_{\text{below}}$ be the ascent/descent contributions of any `treat_as_char` inline objects (tables, pictures, equations; equations align their `baseline` to the text baseline; pictures/shapes align per `object.baseline` percentage, defaulting to 100% bottom-on-baseline).
   - Effective ink height $H_{\text{ink}} = \max(A_{\text{max}}, I_{\text{above}}) + \max(D_{\text{max}}, I_{\text{below}})$.
   - **Four `LineSpacingKind` Modes**:
     - `Percent(p)` (default `p = 160`): Line advance $H_{\text{line}} = H_{\text{ink}} \times (p / 100.0)$, unless `affect_line_spacing == false` on an inline object, in which case the inline object is ignored in $H_{\text{ink}}$.
     - `Fixed(v)`: $H_{\text{line}} = v_{\text{px}}$ strictly (even if glyphs overflow vertically; glyphs are NOT clipped vertically unless inside a fixed-height table cell or textbox).
     - `BetweenLines(v)`: $H_{\text{line}} = H_{\text{ink}} + v_{\text{px}}$ (exact inter-line gap added below ink box).
     - `AtLeast(v)`: $H_{\text{line}} = \max(H_{\text{ink}}, v_{\text{px}})$.
   - **Baseline Placement**:
     - Half-leading distribution: $y_{\text{baseline}} = y_{\text{line}} + \frac{H_{\text{line}} - H_{\text{ink}}}{2} + \max(A_{\text{max}}, I_{\text{above}})$ (for `Fixed` when $H_{\text{line}} < H_{\text{ink}}$, clamp baseline offset to $H_{\text{line}} - D_{\text{max}}$ or proportional per `adjust_baseline_in_fixed_linespacing`).
2. **Document Grid-Snap (`LineGrid` & `CharGrid`)**:
   - When `SectionDef.line_grid_pitch > 0` AND `ParaShape.snap_to_grid == true` AND the paragraph is not inside an exempted container (`do_not_apply_grid_in_*`):
     - Quantize line advance upward: $H_{\text{snapped}} = \lceil H_{\text{line}} / G_{\text{line}} \rceil \times G_{\text{line}}$, where $G_{\text{line}}$ is the grid pitch in CSS px (minimum 1 grid slot).
     - Re-center baseline vertically inside $H_{\text{snapped}}$ by adding $(H_{\text{snapped}} - H_{\text{line}}) / 2$ to `baseline_offset`.
   - When `SectionDef.char_grid_pitch > 0` AND `ParaShape.snap_to_grid == true`:
     - Quantize East Asian fullwidth cluster advances to $\lceil \text{adv} / G_{\text{char}} \rceil \times G_{\text{char}}$ (centering glyphs within their grid cell).
3. **`LINE_SEG` Authoritative Reconciliation**:
   - For unedited paragraphs whose parsed `LINE_SEG` records pass strict validity checks (monotonic `vpos`, positive `line_height`, `text_start_pos` within UTF-16 code-unit length, consistent `segment_width`, and matching active column geometry), adopt `vpos`, `line_height`, `baseline_distance`, and `segment_width` as authoritative vertical/horizontal anchors while still executing full OpenType shaping for glyph placement.
   - Immediately fall back to fresh reflow on any edit, missing/empty `LINE_SEG`, invalid geometry, column-width change, or track-change view switch (`Original` / `Markup`).

#### 2.2.3 `widow_orphan`, `keep_with_next` & `keep_lines_together` Lookahead Pagination

Pagination operates on a lookahead buffer of laid-out block candidates before committing to a page/column:

1. **`keep_lines_together` (`ParaShape.keep_lines_together == true`)**:
   - Treat the paragraph's entire visual line list `[0..L]` as an indivisible block of height $H_{\text{para}}$.
   - If `cur_y + H_para > effective_bottom` AND the current column already contains placed body content (`!is_at_column_top`), push the entire paragraph to the next column/page.
   - If `is_at_column_top` AND $H_{\text{para}}$ exceeds the entire blank column height, automatically relax `keep_lines_together` to line-level splitting to guarantee forward progress.
2. **`widow_orphan` (`ParaShape.widow_orphan == true`, Default in Hancom)**:
   - Let a paragraph have $L$ visual lines and let $k$ lines fit in the remaining column height (`0 < k < L`).
   - **Orphan Guard (`k == 1`)**: Never leave 1 lone line at the bottom of a column/page. Push the entire paragraph to the next column/page (unless `is_at_column_top`, in which case place line 0 to guarantee progress).
   - **Widow Guard (`L - k == 1`)**:
     - If $L \ge 4$: pull back the cut from $k$ to $k - 1$ (so $k - 1 \ge 2$ lines remain on the current page and `2` lines flow to the next page).
     - If $L \in \{2, 3\}$: cannot split into $\ge 2$ and $\ge 2$; treat as atomic and push the entire paragraph to the next column/page (if `!is_at_column_top`).
3. **`keep_with_next` (`ParaShape.keep_with_next == true`) Lookahead Chain**:
   - Before placing paragraph $i$, if paragraph $i$ has `keep_with_next == true`, scan forward `i, i+1, ..., j` while `para[m].keep_with_next == true` (capped at `MAX_KEEP_CHAIN = 32` paragraphs or once the chain's mandatory minimum height exceeds a full blank column).
   - Compute the **minimum cohesive chain height** $H_{\text{chain}}$: the sum of full heights of paragraphs `i .. j` (all headings/lead-ins) PLUS the minimum legal prefix of terminal block $j$ (full height if `keep_lines_together`, first 2 lines if `widow_orphan && L >= 2`, first 1 line otherwise, or header + first row if block $j$ is a table).
   - If `cur_y + H_chain > effective_bottom` AND `!is_at_column_top`, emit a column/page break BEFORE paragraph $i$ so the entire heading chain moves cleanly onto the next column/page with its target content.
   - If `is_at_column_top` and $H_{\text{chain}}$ exceeds a full blank column, relax the chain gracefully from the tail forward so pagination always makes progress.

#### 2.2.4 Multi-Page `CellBreak`, 3+-Page Straddling `row_span` & Nested Table Splitting

1. **Multi-Page Straddling `row_span` State Machine (Arbitrary $N \ge 3$ Pages)**:
   - Maintain an active vector of `ActiveStraddleState { cell_index, origin_row, end_row, origin_col, col_span, total_height_px, consumed_y_px, next_line_idx, nested_table_tail: Option<Box<TableSplitContinuation>>, first_slice_emitted: bool }`.
   - When a table splits at row boundary or mid-row (`CellBreak`) on slice $s$ with available height $B_s$:
     - Every cell covering the active slice advances its own `consumed_y_px` and `next_line_idx` up to the synchronized slice cut height $h_s \le B_s$.
     - **Middle Continuation Fragments (Pages $2 \dots N-1$)**: A straddling cell that started on slice $< s$ and still extends past slice $s$ emits a fragment with BOTH `is_continuation_tail = true` AND `is_continuation_head = true`, carrying `content_y_offset = prev_consumed_y_px` and `local_rect.height = h_s`.
     - **Border Edge Rules**: Left and right borders always render; top border renders iff `!is_continuation_tail || config.close_split_borders`; bottom border renders iff `!is_continuation_head || config.close_split_borders`.
     - **Vertical Alignment Across Splits**: Compute cell content offset (`Top`/`Center`/`Bottom`) once against the cell's full unsplit height; each page slice views window `[consumed_y_px .. consumed_y_px + h_s]` clipped to its fragment rect.
     - **Progress Invariant**: Every continuation slice MUST consume at least 1 visual line or 1 physical row across the active row front (or advance a tall unbreakable inline object with clipping), guaranteeing finite termination even for a single 10-page merged cell.
2. **Recursive Nested Table Splitting Inside a `CellBreak` Cell**:
   - Decompose every cell's inner content into an ordered sequence of `CellContentAtom`: `ParagraphLine { para_idx, line_idx, height_px }` and `NestedTable { nested_table_idx, positioned: PositionedTable, cell_lines }`.
   - When an outer row cannot fit in remaining height $B_s$ under `CellBreak` (and `!compat.do_not_break_nested_table` and `nesting_depth < MAX_NESTED_TABLE_DEPTH = 16`):
     - Walk each cell's remaining `CellContentAtom` list against budget $B_s - \text{pad\_v}$.
     - If an atom is a `NestedTable` that overflows the cell's remaining budget $b_{\text{rem}}$:
       - Invoke `split_table_across_pages` recursively with `first_page_available_height = b_rem` and `continuation_page_height = outer_cont_h - outer_repeated_header_h - outer_cell_pad_v`.
       - Emit the nested table's slice `0` inside the outer cell's head fragment and store slices `1..` in `ActiveStraddleState.nested_table_tail` so the continuation outer cell on the next page renders slice `1` (and repeats for 3+ pages if needed!).
     - Synchronize the outer slice's physical height to the maximum accepted head height across all cells in the split row, ensuring adjacent sibling cells remain horizontally aligned at the page break.
3. **Header Repetition Overflow Guard**:
   - Repeat contiguous header rows `0..H` on slices `>= 1` ONLY when `repeat_header == true`, `H > 0`, and `header_height < max_header_page_ratio * continuation_page_height` (default `0.5`, AND remaining budget fits at least 1 body line). Otherwise suppress repetition and emit a `LayoutDiagnostic::HeaderRepeatSuppressed` warning.

#### 2.2.5 Min-Content / Max-Content Auto-Fit Table Width Solver

When `ColumnSizingMode` is `Auto` or `FitContainer`, or when any column lacks an explicit declared width:

1. **Per-Cell Intrinsic Measurement**:
   - `min_content_w(cell)`: Maximum width among all indivisible inline atoms in the cell (longest unbreakable Latin/Hangul word per `BreakLatinWord`/`BreakNonLatinWord`, widest inline picture/equation, or recursive `min_content_w` of any nested table) plus cell horizontal padding.
   - `max_content_w(cell)`: Maximum unwrapped paragraph width (breaking only at explicit `LineBreak`s) plus cell horizontal padding.
2. **Span-Ordered Column Constraint Propagation**:
   - Initialize `col_min[c] = 0`, `col_max[c] = 0` for all $0 \le c < C$.
   - Pass A (`col_span == 1`): Set `col_min[c] = max(col_min[c], cell.min_content_w)`, `col_max[c] = max(col_max[c], cell.max_content_w)` (preserving `explicit_width` when set).
   - Pass B (`col_span > 1`, sorted by ascending `col_span`): Subtract enclosed internal `2 * cell_spacing * (col_span - 1)` from the spanned cell's min/max demand. If demand exceeds the sum of spanned `col_min` (or `col_max`), distribute the deficit proportionally across spanned non-explicit columns (falling back to all spanned columns if all are explicit).
3. **Target Width Allocation ($W_{\text{target}}$)**:
   - Let $M_{\min} = \sum \text{col\_min}[c] + G_{\text{spacing}}$ and $M_{\max} = \sum \text{col\_max}[c] + G_{\text{spacing}}$.
   - **Case 1 ($M_{\max} \le W_{\text{target}}$)**: Use `col_max[c]`; if the table specifies an explicit target width $> M_{\max}$, distribute surplus $(W_{\text{target}} - M_{\max})$ proportionally to `col_max[c]` (or equally if all zero).
   - **Case 2 ($M_{\min} \le W_{\text{target}} < M_{\max}$)**: Linearly interpolate every column:
     $$w_c = \text{col\_min}[c] + (\text{col\_max}[c] - \text{col\_min}[c]) \cdot \frac{W_{\text{target}} - M_{\min}}{M_{\max} - M_{\min}}$$
   - **Case 3 ($W_{\text{target}} < M_{\min}$)**: Under `FitContainer`, scale proportionally down to $W_{\text{target}}$ clamped at `MIN_COL_PX = 4.0`; under `Fixed`, preserve declared widths for Hancom print parity.

#### 2.2.6 Border T-Junction & Cross-Junction Miter Topology

Naive uniform endpoint extension (`miter = width / 2`) causes protruding corner ticks at T-junctions and unsightly crossing overlaps on double/triple (`DoubleSlim`, `SlimThick`, `ThickSlim`, `SlimThickSlim`) and 3D borders. Campaign 2 replaces naive mitering with a **Topological Grid Vertex Resolver**:

1. **Grid Vertex Incidence Map**: For every grid intersection `(r, c)`, collect the 4 incident resolved edges `N`, `S`, `E`, `W` (each carrying `{ visible, style, width_px, priority, strand_offsets }` after running Hancom shared-edge conflict resolution).
2. **Per-Endpoint Trim & Extension Rules**:
   - **Free End** (0 perpendicular visible edges): `trim = 0.0` (exact flush termination).
   - **L-Corner** (exactly 1 perpendicular visible edge of total width $W_\perp$):
     - Single-strand border: extend by $+W_\perp / 2$ so outer edges form a crisp square miter with zero notch.
     - Multi-strand border (`Double`/`Triple`/`3D`): compute per-strand endpoint offsets — the **outermost strand** extends to $+W_\perp / 2$ while the **innermost strand** retracts to $-W_\perp / 2 + \text{inner\_strand\_offset}$, eliminating overlapping parallel lines at corners.
   - **T-Junction** (e.g., `E` and `W` form a continuous horizontal stem, and `S` meets from below):
     - The continuous horizontal stem (`E`/`W`) passes uninterrupted through `(r, c)`.
     - The perpendicular abutting leg (`S`) retracts to stop flush against the **bottom face** of the horizontal stem (`retract = -W_stem / 2` for single, or flush against the bottom strand's inner edge for multi-strand borders), preventing the leg from poking through or crossing the stem's parallel gap.
   - **Cross-Junction (`+`)** (all 4 edges `N, S, E, W` visible):
     - Compare horizontal axis priority vs. vertical axis priority (same Hancom rank: thicker > multi-strand > solid > dash > darker).
     - Single-strand borders: higher-priority axis runs continuously through the junction; lower-priority axis stops flush at the higher-priority axis's outer faces.
     - Matching multi-strand cross (`DoubleSlim` meeting `DoubleSlim`): emit outer/inner strand breaks at the 4 quadrant inner corners so the central whitespace gap stays cleanly open in a true `+` cross-channel.

#### 2.2.7 `Tight` & `Through` Contour Polygon Extraction (`src/renderer/float_placement/contour.rs`)

Currently `pagination/mod.rs` passes `local_contour: None` for all floats. Campaign 2 adds deterministic contour extraction feeding `FloatExclusionField`:

1. **Vector Shapes (`ShapeObject`)**:
   - `Polygon`: Use closed vertex ring directly (in local coordinates, scaled/rotated/flipped by the shape's transform).
   - `Curve`: Flatten every cubic/quadratic Bezier segment via adaptive de Casteljau subdivision (`flatness_eps = 0.5 px`, max 16 subdivisions/segment) into a closed polyline.
   - `Rectangle`: If `corner_ratio == 0`, exact 4-vertex rect; if `corner_ratio > 0`, sample 4-segment circular corner arcs (20 vertices total).
   - `Ellipse` / `Arc`: Sample 32-vertex angular polygon (closing through center for `Pie` or direct chord for `Chord`).
   - `Container` (group): Transform all visible child contours into container-local space and merge into a composite `ContourPolygon` (outer hull via Andrew's Monotone Chain for `Tight`; per-child rings for `Through`).
2. **Transparent Raster Pictures (`PictureObject` with PNG/GIF/RGBA Alpha)**:
   - Decode RGBA alpha channel and downsample via max-pooling into an analysis grid capped at `128 × 128` cells (guaranteeing `< 0.3 ms` runtime even for 4K images).
   - Threshold pixels (`alpha >= 16`) into a binary occupancy mask with 1-cell padding border.
   - Run **Marching Squares** contour tracing to extract the outer silhouette ring (for `Tight`) plus interior transparent hole rings whose bounding width exceeds `MIN_THROUGH_LANE_PX = 16.0` (for `Through`).
   - Simplify extracted polylines via **Ramer-Douglas-Peucker** ($\epsilon = 1.5\text{ px}$ in display coordinates, capped at `MAX_CONTOUR_VERTICES = 64`), scale back to object-local CSS pixels, and cache in `ResourceArena` keyed by `(ImageResourceId, wrap_mode)`.
   - Opaque images (JPEG, BMP, or PNG with all `alpha == 255`) fast-path directly to `Square` rectangular bounds with zero contour scanning cost.

#### 2.2.8 Float-in-Header / Footer / Table-Cell Anchoring

Every float resolves its coordinates inside an explicit `AnchorContainerScope`:

| Scope | `Para`/`Line`/`Char` Origin | `Column`/`Page`/`Paper` Origin | Exclusion Zone Scope |
| :--- | :--- | :--- | :--- |
| **`BodyPage`** | Active paragraph / line / cursor in body column | Active column / page content box / physical sheet | Page-level `FloatExclusionField` (clipped to column unless `Page`/`Paper`-relative). |
| **`Header` / `Footer`** | Paragraph / line inside header or footer box | `Page`/`Paper`-relative floats MAY position anywhere on the physical sheet (common for official Korean letterheads, seals, and watermarks anchored inside headers!) | Strictly local to that header/footer's own `FloatExclusionField`; **NEVER** creates text exclusion zones in the main document body! |
| **`MasterPage`** | Master page paragraph box | Physical sheet / content box | Strictly local to master page; **NEVER** excludes body text. Replay plane capped to `MasterBackground` (or `OverlayInFront` when `master_front == true`). |
| **`TableCell`** | Paragraph / line inside cell's inner content rect | `Column` maps to cell inner rect; `Page`/`Paper` maps to page coordinates ONLY when `flow_with_text == false` | Strictly scoped to the owning cell's local `FloatExclusionField`; never leaks into adjacent cells or outer body. When `flow_with_text == true`, float bottom expands cell auto-height so cell content is not clipped. |
| **`TextBox`** | Paragraph / line inside textbox inner rect | Clamped to textbox inner rect | Strictly scoped to the textbox's local `FloatExclusionField`. |

#### 2.2.9 Multi-Column + Dynamic Footnote Budget Convergence

Couple `ColDef` (`Newspaper`, `BalancedNewspaper`, `Parallel`, equal or explicit unequal column widths, and mid-page `ColDef` switches) with `FootnotePlacement` (`EachColumn`, `MergedColumn`, `RightMostColumn`) via a monotone converging fixed-point solver:

1. **`EachColumn` Mode**: Each column $c$ maintains its own independent footnote reservation $F_c$ shrinking column $c$'s `effective_bottom`. When a line in column $c$ introduces new footnote(s) whose height pushes the line past `content_bottom - F_c`, defer that line AND its footnote(s) together to column $c+1$ (or next page).
2. **`MergedColumn` Mode (Cross-Column Coupling)**: Footnotes referenced in ANY column $0 \dots N-1$ accumulate into a shared full-page-width footnote zone $F_{\text{merged}}$ at the bottom of the page, shrinking `effective_bottom` uniformly across ALL columns on the page.
   - Maintain a page-band rollback checkpoint `band_start_state`.
   - If column $c > 0$ adds a footnote reducing `effective_bottom` below the already-committed bottom of any earlier column $c' < c$: roll back to `band_start_state` with `reserved_bottom = new_effective_bottom` and re-flow the band.
   - Because `reserved_bottom` moves strictly monotonically upward (non-increasing available height), cap rollback iterations at `4`; on iteration 4 commit cleanly and split any overflowing footnote onto the next page as a continuation note.
3. **`BalancedNewspaper` + Footnotes**: Binary search the balanced band height $H_{\text{bal}} \in [H_{\min}, \text{effective\_bottom} - y_{\text{top}}]$ (12 iterations -> sub-0.2 px precision), coupling any newly introduced footnotes into `effective_bottom` before finalizing the balanced band.
4. **Long Footnote Continuation Guard**: If a single footnote (together with its host line) exceeds a completely blank column/page, place the host line at the top of the blank column, allocate at least 1 visual line of the footnote at the bottom (splitting the remaining footnote lines into `carryover_footnote` for the next page with a continuation separator rule), preventing infinite footnote bounce loops.

#### 2.2.10 `tategaki` Vertical Sections, Master Pages, Watermarks, Line Numbering & Track-Change Views

- **`tategaki` Vertical Sections**:
  - Elevate `typeset::vertical` from an isolated helper into a first-class pagination axis in `LayoutEngineV2`: when `SectionDef.text_direction != Horizontal`, columns stack vertically inside the page (or split into horizontal tiers when `ColDef.count > 1`), lines advance **right-to-left** (`cur_x` decreases from `content_x1` toward `content_x0` by `line_height_px`), inline runs flow **top-to-bottom**, OpenType `vert`/`vrt2` shaping activates automatically, `VerticalRotateLatin` rotates Latin/numeric runs `90° CW` while `VerticalUprightLatin` stacks them upright, `tate-chu-yoko` centers horizontal clusters within 1 em, and underlines/ruby/emphasis marks emit on the right flank.
- **Master Pages (`바탕쪽`)**:
  - Resolve active master pages per page by `ApplyPageTarget` (`Both`, `Even`, `Odd`), supporting cross-section inheritance when `overlap == true` and section override when `replace_base == true`. Suppress entirely when `PageHiding.hide_master_page == true`. Route to `PaintPlane::MasterBackground` by default and `PaintPlane::OverlayInFront` when `master_front == true`.
- **Watermarks**:
  - Support both diagonal translucent text watermarks (centered on physical page, rotated `-45°` or configured angle, configurable font/color/opacity) and Hancom image watermarks (applying washout brightness/contrast tone curve + alpha) in `PaintPlane::MasterBackground` (suppressed when `PageHiding.hide_fill` applies if configured as background fill).
- **Line Numbering (`LineNumberShape`)**:
  - Integrate directly into the line emission hook of `LayoutEngineV2` (horizontal and vertical modes): advance counter per visible body text line (skipping table cells, footnotes, headers/footers, and empty hidden control hosts per Hancom rules), honor `Continuous` / `RestartPage` / `RestartSection`, emit right-aligned numeral every `count_by` lines at `column_left - distance` (or top margin in vertical mode) starting from `start_number`.
- **Track-Change Views (`Final`, `Original`, `Markup`)**:
  - Filter runs **BEFORE** typesetting and line breaking (not merely hiding during painting!) so line wraps, paragraph heights, and page counts reflect the selected view accurately:
    - `Final`: Strip `TrackChangeKind::Delete` runs prior to shaping; lay out `Insert` runs normally.
    - `Original`: Strip `TrackChangeKind::Insert` runs prior to shaping; lay out `Delete` runs normally.
    - `Markup`: Retain both runs with deterministic author-palette styling (`Insert` = author-colored underline, `Delete` = author-colored strikethrough) and emit a `2 px` vertical revision bar in the outer page margin alongside every visual line containing any active track-change run.

---

## 3. Paint IR Optimizer, Glyph Atlas & Dirty-Tile Engine (`src/paint/`)

### 3.1 Paint IR Optimization Pipeline (`src/paint/optimize.rs`)

Before a `SceneLayerTree` is dispatched to SVG, PDF, PNG, or Canvas2D, an optional deterministic optimization pipeline (`optimize_scene_tree(tree, level, &mut stats)`) shrinks scene complexity while preserving pixel-exact output across all four `PaintPlane`s.

| Pass | Name | Exact Transformation & Soundness Proof Invariant |
| :--- | :--- | :--- |
| **Pass 1** | **Redundant State & Identity Transform Elision** | Traverse bottom-up. (a) Remove empty `Leaf` nodes and empty `Group` nodes. (b) Unwrap any `Group` whose `transform` is identity (`|a-1|, |d-1|, |b|, |c|, |e|, |f| <= 1e-9`), `opacity == 1.0`, `blend_mode == Normal`, `clip == None`, and carries no semantic/interactive ID required by callers. (c) Fold nested `Group` transforms (`T_parent * T_child`) when the child group has `opacity == 1.0`, `blend_mode == Normal`, and `clip == None`. (d) Drop `Save`/`Restore` command pairs wrapping zero drawing ops and drop `Opacity(1.0)` / identity `Transform` wrappers. |
| **Pass 2** | **Conservative Clip Culling** | Traverse top-down maintaining `active_clip: RectPx` (initialized to page `[0, 0, width_px, height_px]` and intersected with every axis-aligned `ClipRect` / transformed bounding box of `ClipPath`). Compute each command's **proven ink AABB**: exact geometry + `stroke_width * miter_limit` for rects/lines/paths/images; for text runs, expand layout bbox by **at least `2.0 * max(bbox.height, font_size_px)`** on all sides (and **opt out of culling entirely** for text runs carrying shadows, `CharOverlap`, or non-finite bounds) so glyph overhang and fixed-line-height descenders are NEVER falsely culled. Drop any node or command whose proven ink AABB is disjoint from `active_clip` or degenerate (`w <= 0 || h <= 0`). Elide redundant inner `ClipRect` nodes that strictly contain `active_clip`. |
| **Pass 3** | **Adjacent Fill & Stroke Batching** | Within each `Leaf` command slice, scan contiguous runs of drawing commands without reordering across overlapping primitives: (a) Merge adjacent `FillRect` / `FillPath` commands sharing identical `(PaintBrush::Solid(color), FillRule)` into a single combined `FillPath` (capped at `256` subpaths per batch to avoid gigantic paths). (b) Merge adjacent `StrokeLine` / `StrokePath` commands sharing identical `(StrokeStyle, PaintColor)` — especially horizontal/vertical table grid rules and hatch segments — into a single multi-subpath `StrokePath` (preserving exact dash phase alignment for dashed styles by only batching `Solid` strokes or reset-phase segments!). |
| **Pass 4** | **Exact Opaque Occlusion Culling** | Within each `PaintPlane`, traverse commands in reverse paint order (front-to-back) maintaining a bounded ring of up to `32` proven opaque axis-aligned occluder rects (from `FillRect` with `alpha == 255` and `BlendMode::Normal`, or opaque `DrawImage` with no soft-mask/alpha/rotation, outside `ClipPath`). Drop any earlier purely visual geometry (`FillRect`, `FillPath`, `FillGradient`, `StrokeLine`, `DrawImage`) whose proven ink AABB is strictly contained inside a single opaque occluder (never dropping `Annotation` links, `BookmarkAnchor`s, or `TextRun`s when `preserve_searchable_text == true` for PDF/SVG!). |

- **Optimization Levels**: `OptimizeLevel::None` (pass-through), `OptimizeLevel::Fast` (Passes 1 + 2, O(N), ideal for 60fps live editing), `OptimizeLevel::Aggressive` (Passes 1 + 2 + 3 + 4, ideal for PDF/SVG/PNG export).
- **Telemetry**: Return `OptimizeStats { groups_elided, transforms_folded, nodes_culled, commands_batched, commands_occluded }` for benchmarking and unit-test assertions.

---

### 3.2 256×256 `TileGrid` Bitmask Dirty-Rect Engine (`src/paint/tiles.rs`)

To sustain **60fps (`<= 16.6 ms` frame budget)** interactive editing in WASM / Canvas2D (live typing, Korean IME composition, cursor blink, selection drag, floating object resize/drag, scrolling), `hwp2x` implements a page-local **256×256 TileGrid Dirty-Rect Diffing Engine**.

#### 3.2.1 Tile Grid & Inline Bitmask Representation

- **Tile Size**: Constant `TILE_SIZE_PX = 256` device pixels (at current viewport `zoom_scale * dpr`).
- **Grid Dimensions**: `cols = ceil(page_w_px * scale / 256.0).max(1)`, `rows = ceil(page_h_px * scale / 256.0).max(1)`, `tile_count = cols * rows`.
  - A standard A4 page at 96 DPI (`794 × 1123 px`) partitions into `4 × 5 = 20` tiles (fits inside a single `u64`!).
  - At 300% zoom (`2382 × 3369 px`), it partitions into `10 × 14 = 140` tiles (fits inside `[u64; 3]`!).
- **`TileDirtyMask` Storage**:
  - Small-buffer inline array `[u64; 4]` (covers up to `256` tiles with zero heap allocation), spilling cleanly to `Vec<u64>` only for extreme poster/high-DPI grids (`> 256` tiles).
  - Bitwise operations: `mark_tile(tx, ty)`, `mark_rect_device(rect)` (sets inclusive range `[tx0..=tx1] × [ty0..=ty1]`), `union(&other)`, `intersect(&viewport_mask)`, `clear()`, `count_dirty()` (hardware `POPCNT`), and `iter_dirty_tiles()` (hardware `TZCNT`/`trailing_zeros()` bit-scanning loop!).

#### 3.2.2 Per-Tile Content-Hash Diffing & Command Binning

1. **Deterministic Per-Tile Digest Computation**:
   - Traverse the optimized `SceneLayerTree` across all 4 `PaintPlane`s in exact paint order, tracking the current `(ctm, clip_aabb, opacity, blend_mode)`.
   - For each leaf command `cmd_idx`, compute:
     - Its world-space conservative ink AABB (using Pass 2's proven bounds + text expansion envelope), clipped by `clip_aabb` and scaled to device pixels.
     - A deterministic 64-bit command fingerprint `cmd_hash = fnv1a_64(plane, state_hash, canonical_cmd_bytes)` (quantizing floats cleanly to `1/64 px` so `-0.0` vs `+0.0` never causes spurious diffs).
   - For every tile `t` intersecting the command's device AABB:
     - Mix `cmd_hash` into `tile_hashes[t]` using an order-sensitive rolling hash (`tile_hashes[t] = tile_hashes[t].rotate_left(7).wrapping_mul(PRIME) ^ cmd_hash`).
     - Optionally append `cmd_idx` into `tile_bins[t]` (`TileCommandBin`) for O(dirty-tile commands) partial replay.
2. **Frame-to-Frame Diffing**:
   - Compare `prev_grid.tile_hashes` vs. `curr_grid.tile_hashes`:
     - If `(cols, rows, scale, profile)` changed -> mark all tiles dirty (`mark_all()`).
     - Otherwise, for `t in 0..tile_count`: set bit `t` in `TileDirtyMask` iff `prev_grid.tile_hashes[t] != curr_grid.tile_hashes[t]`.
3. **Dirty-Rect Coalescing & Viewport Scheduling**:
   - Merge horizontally contiguous dirty tiles on each row into spans, then merge vertically adjacent spans with identical `(tx0, tx1)` into minimal axis-aligned dirty rectangles `Vec<RectPx>` (emitting CSS/device pixel coordinates snapped outward to integer device pixels).
   - Intersect `TileDirtyMask` with the active browser viewport window to prioritize rendering:
     - `Immediate`: Dirty tiles inside the visible viewport (typically 1–4 tiles on a keystroke, repainted in `< 2 ms`).
     - `Prefetch`: Dirty tiles within a 1-tile apron outside the viewport (repainted on `requestIdleCallback` / next frame).
     - `Deferred`: Off-screen tiles remain marked dirty in a persistent `pending_dirty_mask` until scrolled into view.
   - **Canvas2D / WASM Replay Contract**: For each dirty rect $R$, emit `ctx.save(); ctx.beginPath(); ctx.rect(R); ctx.clip(); ctx.clearRect(R);` and replay ONLY the union of `tile_bins[t]` commands intersecting $R$ in original global paint order!

---

### 3.3 Skyline 2D Bin-Packing `GlyphAtlas` & Subpixel Raster Cache (`src/paint/glyph_atlas.rs`)

To accelerate both pure-Rust `tiny-skia` PNG rendering and WASM Canvas2D/WebGL glyph blitting, `hwp2x` implements a pure-Rust **Skyline Bottom-Left 2D Bin-Packing Glyph Atlas** with quarter-pixel subpixel phase caching.

#### 3.3.1 Atlas Page Layout & Skyline Packing Algorithm

- **Page Geometry**: Each `AtlasPage` holds a contiguous single-channel `A8` alpha coverage buffer of `1024 × 1024` bytes (`1 MiB`, or optional `RGBA8` page for color emoji / subpixel LCD masks). Enforce a bounded pool cap (default `MAX_ATLAS_PAGES = 8`, max `8 MiB` total memory).
- **Padding Gutter**: Add a `1 px` transparent border around every packed glyph bitmap (`alloc_w = glyph_w + 2`, `alloc_h = glyph_h + 2`) to eliminate sampling bleed under subpixel/bilinear compositing.
- **Skyline Envelope Structure**:
  - Maintain `skyline: Vec<SkylineNode>` where each node is `{ x: u16, y: u16, width: u16 }`, sorted strictly ascending by `x` and partitioning `[0, page_w)` without gaps (initialized to a single node `{ x: 0, y: 0, width: 1024 }`).
  - **Bottom-Left Best-Fit Placement for `(alloc_w, alloc_h)`**:
    1. For every candidate index `i` in `0..skyline.len()`:
       - Check horizontal fit (`skyline[i].x + alloc_w <= page_w`).
       - Walk right from `i` while covered width `< alloc_w`, tracking `max_y = max(skyline[j].y)` across all spanned nodes.
       - Check vertical fit (`max_y + alloc_h <= page_h`).
       - Score candidate by `(max_y + alloc_h, wasted_area_under_rect, skyline[i].x)` (minimizing top-edge ceiling first, then wasted gap area, then leftmost position).
    2. If a valid placement `(best_i, best_x, best_y)` is found:
       - Insert new node `{ x: best_x, y: best_y + alloc_h, width: alloc_w }` at `best_i`.
       - Trim or remove all succeeding skyline nodes overlapped by `[best_x, best_x + alloc_w)`.
       - Coalesce any adjacent nodes sharing identical `y` (`node[k].width += node[k+1].width`).
    3. If no existing page fits:
       - If `pages.len() < MAX_ATLAS_PAGES`, allocate a fresh `AtlasPage`.
       - Otherwise **LRU Page Eviction**: select the page with the oldest `last_used_epoch` (never evicting the page touched in the current frame unless a single frame exhausts all 8 pages), clear its pixel buffer and skyline back to `[(0, 0, 1024)]`, remove its glyph entries from the lookup table, and allocate in the reclaimed page.

#### 3.3.2 Subpixel Phase Keying & Supersampled Rasterization

- **Bit-Packed `AtlasGlyphKey(u64)`**:
  - Bits `0..14` (`14` bits): `font_face_id`.
  - Bits `14..30` (`16` bits): `glyph_id` (`u16`).
  - Bits `30..44` (`14` bits): `effective_device_size_tenths` (`(font_size_px * dpi_scale * 10.0).round()`, `0.1..=1638.3 dev px`).
  - Bits `44..46` (`2` bits): `subpixel_x_bin` (`floor(fract(x_dev) * 4.0) as u8`, 4 phases: `0.00, 0.25, 0.50, 0.75 px`).
  - Bits `46..48` (`2` bits): `subpixel_y_bin` (`floor(fract(y_dev) * 4.0) as u8`, 4 phases).
  - Bits `48..51` (`3` bits): `style_flags` (`bit0=synth_bold`, `bit1=synth_italic`, `bit2=outline_only`).
  - Bits `51..60` (`9` bits): `ratio_pct - 50` (horizontal scaling bucket).
  - Bits `60..64` (`4` bits): Reserved / outline stroke width bucket.
- **Rasterization & Blit Contract**:
  - **Oversized Bypass**: Glyphs whose rasterized bounding box exceeds `128 × 128` device pixels bypass the atlas and render directly as vector `tiny-skia` paths so display titles never thrash atlas pages.
  - **Atlas Miss**: Extract the glyph's vector outline via `ttf-parser`, scale to device pixels (applying horizontal `ratio`, synthetic shear if `synth_italic`, and stroke dilation if `synth_bold`), translate by `(subpixel_x_bin * 0.25 - floor(min_x), subpixel_y_bin * 0.25 - floor(min_y))`, rasterize anti-aliased coverage into a tight alpha tile via `tiny-skia`, copy into the allocated `AtlasPage` slot `(u0 + 1, v0 + 1)`, and cache `AtlasEntry { page_idx, u0, v0, w, h, bearing_x_i16, bearing_y_i16 }`.
  - **Atlas Hit**: Perform a direct premultiplied-alpha tinted blit from `AtlasPage[u0..u0+w, v0..v0+h]` onto the target `Pixmap` at `(floor(x_dev) + bearing_x, floor(y_dev) + bearing_y)` (intersected with the active scissor/clip mask), eliminating per-glyph path building and analytic scan-conversion overhead by 5×–12× on dense Korean text pages!

---

### 3.4 Output Backend Upgrades (`pdf.rs`, `png.rs`, `svg.rs`)

#### 3.4.1 Deterministic PDF 1.7 Backend (`src/renderer/pdf.rs`)

Upgrade `render_paint_document_to_pdf` to support **native searchable embedded TrueType CIDFonts** as the default mode while retaining `--text-as-paths` and adding hybrid searchable-outlines support:

1. **Pre-Scan Glyph Collection Pass**:
   - Traverse all pages in deterministic order (sorted by `page_index`, plane, paint order) before writing content streams.
   - For every `DrawText` / `GlyphRun` command (when `!options.text_as_paths`), run the OpenType shaper (§1.1) and register `(FontFaceId, orig_gid, unicode_cluster)` in a per-face deterministic `BTreeMap<u16, String>` glyph usage ledger.
2. **Subsetted `CIDFontType2` + `/ToUnicode` Object Graph**:
   - For each used `FontFaceId` with TrueType outlines, run the Pure-Rust TrueType Subsetter (§1.2) once to produce a compact subsetted TTF binary and deterministic `/F_N` resource name.
   - Allocate five deterministic PDF objects per subsetted face:
     1. **`Type0` Root Font**: `<< /Type /Font /Subtype /Type0 /BaseFont /TAGTAG+PostScriptName /Encoding /Identity-H /DescendantFonts [cidId 0 R] /ToUnicode cmapId 0 R >>`.
     2. **`CIDFontType2` Descendant**: `<< /Type /Font /Subtype /CIDFontType2 /BaseFont /TAGTAG+PostScriptName /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> /FontDescriptor fdId 0 R /DW default_w_1000 /W [compact_width_ranges] /CIDToGIDMap /Identity >>`.
        - Scale every width strictly to `1000`-unit PDF glyph space: `w_pdf = round(advance_du * 1000.0 / units_per_em)`. Compact consecutive equal widths using `c_first c_last w` range syntax and consecutive varying widths using `c [w1 w2 ...]` array syntax.
     3. **`FontDescriptor`**: `<< /Type /FontDescriptor /FontName /TAGTAG+PostScriptName /Flags flags /FontBBox [xMin yMin xMax yMax] /ItalicAngle ang /Ascent asc /Descent desc /CapHeight cap /StemV 80 /FontFile2 streamId 0 R >>` (all metrics scaled to `1000`-unit space).
     4. **`FontFile2` Stream**: Flate-compressed subsetted `.ttf` bytes with `/Length1 uncomp_len` and `/Filter /FlateDecode`.
     5. **`/ToUnicode` CMap Stream** (ISO 32000-1 §9.10.3 & Adobe TN #5411):
        - Header declaring `1 begincodespacerange <0000> <FFFF> endcodespacerange`.
        - Group contiguous single-scalar mappings into `beginbfrange` blocks (max `100` entries per block; NEVER cross a `0xXXFF -> 0x(XX+1)00` low-byte rollover inside a range!).
        - Emit multi-codepoint ligatures (`fi`, `ffi`), Old Hangul Jamo clusters, and non-BMP scalars (`> U+FFFF`, encoded as UTF-16BE surrogate pairs `<D8xxDCxx>`) in `beginbfchar` blocks (max `100` entries per block).
3. **Content Stream Text Emission**:
   - Emit `BT /F_N size Tf a b c d tx ty Tm [<gid1_hex> adj <gid2_hex> ...] TJ ET`, encoding each remapped `new_gid` as 4 uppercase hex digits and emitting negative/positive kerning/justification adjustments in thousandths of text space (`adj = -round(delta_em * 1000.0)`).
   - For synthetic italic, encode the horizontal shear directly into the `Tm` matrix (`[1 0 tan(13°) 1 tx ty]`); for synthetic bold, emit `2 Tr` (fill + stroke) with thin stroke width `0.025 * font_size_pt` matching text fill color.
   - **Hybrid `--text-as-paths` & `--searchable-outlines`**: Retain exact vector-outline emission when `text_as_paths == true`; when an additional `searchable_outlines == true` option is set, emit an invisible `3 Tr` CIDFont text layer aligned identically over the vector outlines so the PDF is simultaneously pixel-identical across every PDF viewer AND 100% copy-paste/search capable!
   - **Determinism Invariant**: Every `BTreeMap` key, subset tag, object ID, and Flate stream uses deterministic ordering and fixed compression level (`6`), guaranteeing byte-for-byte reproducibility (`cmp -s`).

#### 3.4.2 Pure-Rust `tiny-skia` PNG Backend (`src/renderer/png.rs`)

Upgrade `render_scene_tree_to_png` for both higher visual fidelity and faster rasterization:

1. **Fast Scissor Clip Stack (Zero-Allocation `ClipRect`)**:
   - Maintain a lightweight `scissor_rect: IntRect` alongside `optional_mask: Option<Mask>`.
   - Pushing an axis-aligned `ClipRect` intersects `scissor_rect` in O(1) with **zero heap allocation** (preserving outward integer pixel snapping under `RenderProfile::Print`).
   - Allocate a `tiny_skia::Mask` ONLY when a `ClipPath`, `RoundedRect`, or rotated `ClipRect` is pushed, and size offscreen isolation pixmaps (`opacity < 1.0`, non-`Normal` `BlendMode`, `SoftMask`) strictly to the clamped `scissor_rect ∩ node_bounds` rather than full page dimensions.
2. **High-Fidelity Shading, Patterns & Soft Masks**:
   - **Conical & Square Gradients**: Render directly via a tight bounding-box procedural pixel shader evaluating `atan2(dy, dx)` (for `Conical`) and `max(|dx|/rx, |dy|/ry)` Chebyshev distance (for `Square`), supporting Hancom discrete `step` quantization (`step < 255`) and subtle 4×4 Bayer ordered dithering on smooth gradients to eliminate 8-bit color banding.
   - **2× Supersampled Hatch & Image Patterns**: Generate crisp 2×-oversampled pattern tiles downsampled to device pitch for all 6 `HatchStyle`s so diagonal `/` / `\` / `×` hatches render without jagged moiré.
   - **Mipmap / Box-Filtered Image Downsampling**: Whenever an embedded image is drawn at `< 0.67×` its native pixel resolution, build a cached power-of-two premultiplied box-filtered mipmap pyramid (selecting level `floor(log2(1 / scale))`) before bilinear sampling into `tiny-skia`, eliminating high-frequency shimmer on downscaled screenshots, logos, and scanned seals.
   - **Soft-Mask & Watermark Tone Pipeline**: Apply Hancom `ImageEffectSpec` (`GrayScale`, `BlackWhite`, `brightness`, `contrast`, `watermark` tone matrix, `SoftMask` luminance/alpha multiplication) in premultiplied RGBA space before compositing.
3. **GlyphAtlas Fast Path & Paint IR Optimization**:
   - Run `optimize_scene_tree(tree, OptimizeLevel::Fast)` prior to rasterization.
   - Route standard shaped text runs (`dev_size <= 128 px`, unrotated, solid fill) through the thread-local or shared `GlyphAtlas` (§3.3) with fast premultiplied tinted blitting, falling back cleanly to direct `tiny-skia` vector paths for oversized text, rotated text, outline stroke mode, and shadows.

#### 3.4.3 Layered SVG Backend (`src/renderer/svg.rs`)

Upgrade `render_scene_tree_to_svg_with_options` for minimal file size, full portability, and clean DOM structure:

1. **Optional Subsetted `@font-face` Embedding**:
   - Extend `SvgRenderOptions` with `subset_embedded_fonts: bool` (default `true` when `embed_fonts == true`).
   - Collect all glyphs used on the page/document, invoke the Pure-Rust TrueType Subsetter (§1.2), and emit a deterministic base64 `<style>@font-face { font-family: "SubsetName"; src: url("data:font/ttf;base64,...") format("truetype"); }</style>` block, reducing embedded Korean SVG sizes by 95%+.
   - When the subsetter reports `SubsetFallback::UseOutlines` (e.g., CFF font without webfont passthrough), gracefully emit deduplicated vector glyph paths.
2. **Full Content-Addressed `<defs>` Deduplication**:
   - Register every reusable SVG definition in deterministic `BTreeMap<u64, String>` tables keyed by canonical FNV-1a/SHA-256 content digest:
     - Gradients (`#lg-N`, `#rg-N`), Patterns (`#pat-N` for hatches and tiled images), Clip Paths (`#cp-N`), Masks (`#msk-N`), Embedded Raster Images (`#img-N`, referenced via `<use href="#img-N" x="..." y="..." width="..." height="..."/>` instead of duplicating multi-kilobyte base64 `data:` URIs when the same logo/bullet repeats across a page!), and repeated `--text-as-paths` glyph outlines (`#g-N` `<path>` inside `<defs>`, referenced via `<use href="#g-N" transform="translate(x,y)" fill="..."/>` whenever a glyph appears `>= 2` times on a page!).
3. **Paint IR Optimizer Pre-Pass**:
   - Run `optimize_scene_tree(tree, OptimizeLevel::Aggressive)` before emitting SVG XML so redundant `<g>` wrappers, off-page clipped nodes, occluded fills, and split table border segments are eliminated before serialization.

---

## 4. Performance Budgets, Verification Harness & Edge-Case Checklist

### 4.1 Quantitative Performance Targets (Release Profile, 4-Core Linux & WASM)

| Metric | Campaign 1 Baseline (Wave 10) | Campaign 2 Target | Measurement Method |
| :--- | ---: | ---: | :--- |
| **Cold Layout (`sample.hwp`, 1 page)** | `1.146 ms` | `<= 0.75 ms` | `hwp2x bench --iterations 100` |
| **Incremental Single-Paragraph Edit Layout** | Full doc reflow | `<= 0.40 ms` (O(1) dirty pages) | `LayoutEngineV2` incremental benchmark |
| **60fps WASM Dirty-Tile Repaint (1 keystroke)** | Full canvas redraw | `<= 3.0 ms` (1–4 dirty 256×256 tiles) | `TileGrid` diff + partial Canvas2D replay |
| **Pure-Rust PNG Export (96 DPI, 1 page)** | `14.04 ms` | `<= 5.0 ms` (`>= 2.8×` faster via Scissor + GlyphAtlas) | `hwp2x bench --iterations 100` |
| **Searchable Korean PDF Size (1 page, embedded font)** | Paths-only (`~86 KB`) / Full TTF (`~4–12 MB`) | `<= 45 KB` (subsetted `CIDFontType2` + `/ToUnicode`) | `export-pdf` + `pdftotext` round-trip |
| **211-File Parallel Corpus (`corpus-test --render-svg`)** | `2,691 ms` (4T) | `<= 2,000 ms` (4T, zero panics) | `hwp2x corpus-test --render-svg` |
| **GlyphAtlas Hit Rate (multi-page Korean doc)** | N/A | `>= 92%` steady-state hit rate | `GlyphAtlas::stats()` telemetry |

### 4.2 Mandatory Verification Gates

1. **OpenType Shaper Verification**:
   - Unit tests verifying `GSUB` LookupTypes 1–8 (`liga`, `vert`, `vrt2`, `ljmo`, `vjmo`, `tjmo`, `ccmp`), `GPOS` LookupTypes 1–9 (Format 1 & Format 2 class kerning, mark-to-base, mark-to-mark), `GDEF` mark filtering, malformed `GSUB` v0 resilience, and `GSUB` expansion-bomb cap.
   - Differential equivalence tests verifying Lock-Free ASCII & Modern Hangul Fast Paths produce bit-identical `ShapedGlyphBuffer` outputs to the full `GSUB`/`GPOS` path on shaping-invariant faces.
2. **TrueType Subsetter Round-Trip Verification**:
   - Parse every generated subset `.ttf` back through `ttf_parser::Face::parse` verifying valid SFNT header, exact table checksums, `head.checkSumAdjustment` (`whole_font_checksum == 0xB1B0AFBA`), composite glyph component reachability, valid `cmap` Format 4/12 mappings, and exact advance widths.
   - End-to-end Korean/CJK/Latin/Old-Hangul PDF verification: run `pdftotext` (Poppler) on exported PDFs to prove 100% lossless text searchability and copy-paste, AND `pdftoppm -png -r 96` visual diff against `--text-as-paths` proving `< 0.5%` visual delta!
3. **Unified Layout v2 & Hancom Compatibility Verification**:
   - All 20 Hancom PDF oracle pages `<= 0.85%` mismatch; all 40 HWP5↔HWPX pairs `<= 1.25%` mismatch; `0.000%` self round-trip; 209/209 unencrypted corpus zero panics.
   - Dedicated regression tests for every edge case in §2.2: `LayoutCompatibility` flag toggling, `line_grid` snapping, `widow_orphan`/`keep_with_next`/`keep_lines_together` lookahead, 4-page straddling `row_span` `CellBreak`, nested table split inside a `CellBreak` cell, auto-fit min/max column solver, T-junction & cross-junction double-border miters, transparent PNG Marching-Squares `Tight`/`Through` contour extraction, header/footer/cell-scoped floats, `MergedColumn` footnote convergence rollback, `tategaki` vertical pagination, master pages, watermarks, line numbering, and `Final`/`Original`/`Markup` track-change views.
4. **Paint IR Optimizer, TileGrid & GlyphAtlas Verification**:
   - **Pixel-Exact Optimizer Equivalence**: Render complex pages to PNG with `OptimizeLevel::None` vs. `OptimizeLevel::Aggressive` and assert **`0.000%` (0 mismatched pixels)**!
   - **TileGrid Partial-vs-Full Equivalence**: Apply a sequence of mutations (typing, float movement, table row insertion), composite dirty-tile partial repaints over the previous framebuffer, and assert **bit-identical RGBA pixels** against a clean full-page render!
   - **GlyphAtlas Eviction & Subpixel Tests**: Fill all 8 atlas pages to force LRU page eviction and verify zero visual corruption, zero out-of-bounds writes, and crisp quarter-pixel kerning alignment.

### 4.3 Comprehensive Campaign 2 Edge-Case Checklist

- [ ] **Broken `GSUB` majorVersion == 0**: Legacy Korean fonts declaring `GSUB` version `0.0` MUST be treated as having no `GSUB` table without rejecting the font for shaping or PDF embedding.
- [ ] **Cyclic Composite Glyphs in Subsetter**: Malformed `glyf` composite chains where glyph A references glyph B which references glyph A MUST terminate cleanly via visited-set + depth cap `<= 32`.
- [ ] **Non-BMP & Multi-Codepoint `/ToUnicode` CMap Entries**: Surrogate pairs (`U+20000+` CJK Ext-B ideographs, emoji) and multi-scalar ligatures/Old-Hangul clusters MUST emit valid UTF-16BE hex strings in `beginbfchar` without splitting surrogates or exceeding 100 entries per block.
- [ ] **`cmap` Format 4 vs. Format 12 Rollover**: Subsetting a font containing both BMP Hangul and `U+20000+` CJK Ext-B MUST emit both Format 4 (BMP subset) and Format 12 (full Unicode) subtables in sorted platform/encoding order.
- [ ] **Ligature Suppression Under Spacing/Distribute**: Latin `fi`/`fl` ligatures MUST NOT activate when `CharShape.spacing != 0` or `ParaShape.alignment == Distribute`, preserving per-character visual separation.
- [ ] **4+-Page Straddling `row_span` Cell**: A cell spanning 5 rows across 4 pages MUST produce open-bottom page 1, open-top+open-bottom pages 2–3, and open-top+closed-bottom page 4 (respecting `close_split_borders`) with monotonic `content_y_offset` and zero duplicated or dropped lines.
- [ ] **Nested Table Deeper Than `MAX_NESTED_TABLE_DEPTH` (16)**: Must terminate recursion gracefully without stack overflow and emit a bounded layout diagnostic.
- [ ] **`keep_with_next` Chain Taller Than a Page**: A chain of 40 consecutive `keep_with_next` paragraphs MUST break cleanly at page capacity without infinite page-pushing loops.
- [ ] **Single-Line Orphan at Top of Page**: A paragraph with `widow_orphan = true` whose first line is already at `is_at_column_top` MUST place at least 1 line rather than bouncing infinitely to empty pages.
- [ ] **Footnote + `MergedColumn` Rollback Convergence**: Column 2 adding a tall footnote that forces Column 1's last line to overflow MUST converge within `<= 4` iterations and never oscillate.
- [ ] **Double-Border Cross-Junction & T-Junction**: Intersecting `DoubleSlim`/`SlimThick` table borders MUST never exhibit dark double-drawn corner blobs or protruding stem ticks.
- [ ] **Opaque vs. Transparent PNG Contour Extraction**: Opaque PNG/JPEG images MUST fast-path to `Square` bounds in O(1); fully transparent PNGs (`all alpha == 0`) MUST fall back safely to empty/minimal exclusion without empty-polygon panics.
- [ ] **Header Float Anchored to `Page`/`Paper`**: A seal or watermark image anchored in a header paragraph with `vert_rel_to = Paper` MUST paint at the requested sheet coordinate without displacing body paragraphs.
- [ ] **Paint Optimizer Text Overhang Safety**: Fixed-line-height text whose glyph ascent/descent overflows its layout `bbox` MUST NOT be falsely culled by Pass 2 clip culling or TileGrid binning.
- [ ] **TileGrid Zero-Size / Zoom-Change Invalidation**: Changing viewport zoom scale, DPR, or `RenderProfile` MUST invalidate all tiles atomically and re-compute `(cols, rows)` cleanly.
- [ ] **Deterministic PDF Byte-Identity With Embedded Subsets**: Exporting the same Korean/CJK document twice with embedded TrueType subsetting enabled MUST yield identical SHA-256 hashes (`cmp -s` pass).
