# Clean-Room Specification: MS-WMF, MS-EMF / EMF+, OOXML DrawingML Charts & Legacy OLE Charts

**Target Repository:** `hwp2x` (`AquilaXk/hwp2x`, Apache-2.0)  
**Scope:** 16-bit MS-WMF (`wmf`), 32-bit MS-EMF & EMF+ (`emf`), OOXML DrawingML Charts (`ooxml_chart`), and Legacy Hancom OLE Charts (`ole_chart`).  
**Clean-Room Rule:** Pure behavioral and functional specification written in original engineering prose, binary/XML structural schemas, playback algorithms, and security/edge-case checklists. Authoritative references are Microsoft `[MS-WMF]`, `[MS-EMF]`, `[MS-EMFPLUS]`, ECMA-376 Part 1 (DrawingML Charts), and published Hancom OLE chart container conventions. No third-party source code, comments, or literal lookup tables are included.

---

## 0. Executive Gap Matrix (`hwp2x` Current Baseline vs. Target Parity)

| Subsystem | Current `hwp2x` Baseline | Key Gaps to Full Parity |
| :--- | :--- | :--- |
| **MS-WMF 16-bit (`src/emf/wmf.rs`)** | Aldus Placeable header + 18B `META_HEADER`; `SetWindowOrg`/`SetWindowExt`; lowest-free-slot table for Pen/Brush/placeholder Other; `MoveTo`/`LineTo`/`Rectangle`/`RoundRect`/`Ellipse`/`Polygon`/`Polyline`/`PolyPolygon`; basic 200k record cap. | `SaveDC`/`RestoreDC` DC stack; all 8 GDI mapping modes (`MM_TEXT`..`MM_ANISOTROPIC`) & viewport/offset/scale ops; full GDI objects (Hatched/Pattern/DIB brushes, Fonts w/ charset decoding, Palettes, Scanline Regions); `Arc`/`Chord`/`Pie`/Region drawing ops; clipping (`IntersectClipRect`/`ExcludeClipRect`/`OffsetClipRgn`/`SelectClipRegion`); `ROP2`/`bkMode`/`bkColor`/`polyFillMode`/`textAlign`; `TextOut`/`ExtTextOut` with `Dx` advances & CP949/Symbol decoding; all raster/DIB blits (`StretchDIBits`/`DibStretchBlt`/`SetDIBitsToDevice`/`BitBlt`/`PatBlt`) & ROP3; `META_ESCAPE` (embedded EMF, path/cap/join escapes). |
| **MS-EMF 32-bit (`src/emf/mod.rs`)** | `EMR_HEADER` (`rclBounds` only), `EMR_EOF`, `CreatePen`, `CreateBrushIndirect`, `SelectObject`, `MoveToEx`, `LineTo`, `Rectangle`, `Ellipse`, `Polygon`/`Polyline` (32-bit & 16-bit). | Physical `rclFrame` viewport mapping & saturating-sub overflow defense; `SaveDC`/`RestoreDC` stack; `SetWorldTransform`/`ModifyWorldTransform` + window/viewport mapping; stock object handles (`0x8000_0000`); `ExtCreatePen` (geometric pens, custom dashes, caps/joins), `CreateDibPatternBrushPt`, `ExtCreateFontIndirectW`, `DeleteObject`; full Path Engine (`BeginPath`/`EndPath`/`CloseFigure`/`AbortPath`/`StrokePath`/`FillPath`/`StrokeAndFillPath`/`SelectClipPath`); Bezier & `PolyDraw` (`PolyBezier`/`PolyBezierTo`/`PolyLineTo`/`PolyPolygon`/`PolyPolyline` 32 & 16-bit, `RoundRect`, `Arc`/`ArcTo`/`Chord`/`Pie`); `ExtTextOutW`/`ExtTextOutA`; `StretchDIBits`/`BitBlt`/`StretchBlt`/`MaskBlt`/`AlphaBlend`/`GradientFill`; clipping (`IntersectClipRect`/`ExcludeClipRect`/`ExtSelectClipRgn` reset). |
| **MS-EMF+ (`EMR_COMMENT`)** | Not implemented (silently skipped as unknown record). | Complete EMF+ comment stream framing on strict EMF record boundaries; `GetDC` GDI-interleaving fail-closed fallback; 64-slot EMF+ object table (`Brush`, `Pen`, `Path`, `Region`, `Image` bitmap/nested metafile, `Font`, `StringFormat`, `ImageAttributes`); world/page transforms & `Save`/`Restore`; clip rect/path/region; vector/image/text drawing ops (`FillRects`, `DrawLines`, `FillPath`, `DrawPath`, `DrawImagePoints`, `DrawString`, etc.) with strict resource & recursion budgets. |
| **OOXML Charts (`src/ooxml_chart/mod.rs`)** | `Column`, `Bar`, `Line`, `Area`, `Scatter`, `Pie`, `Doughnut`; `Clustered`/`Stacked`/`PercentStacked`; `showVal`; basic cat/val axis titles; explicit `srgbClr`; wrapping bottom legend. | `Bar3D`/`Pie3D`/`Line3D`/`Area3D` with `view3D` camera projection; `OfPie` (pie-of-pie & bar-of-pie with `serLines`); `Bubble`, `Radar`, `Stock` (`hiLowLines`, `upDownBars` OHLC candles), `Surface`; `Combo` charts with per-series types & primary/secondary dual axes; full axis features (Date/Series axes, log scale, reversed order, cross-at, explicit min/max/major/minor units, tick mark styles, `dispUnits`, Excel `numFmt` format codes, `eaVert` vertical labels, multi-level categories); `dLbls`/`dLbl` point overrides & leader lines; `dTable` data tables; `trendline` (linear/exp/log/poly/power/movingAvg + $R^2$); `errBars`; right/left/top/overlay legend & `legend_absent`; owner-scoped `spPr`/`ln`, `schemeClr`/`sysClr` + `lumMod`/`lumOff` theme transforms & Hancom palette index; lossless XML byte-span patching (`ChartData`). |
| **Legacy OLE Charts (`ole_chart`)** | Not implemented (relies solely on `OOXMLChartContents` XML stream if present). | Binary probing & routing across `OOXMLChartContents` vs legacy `Contents` (`ChartOBJ`/`VtChart`/`VtDataGrid`) vs `OlePres000` preview; `VtDataGrid` dimension-authoritative grid scanner & `Rows`/`Columns` series-axis orientation detection with provenance; bounded `VtChart 6` presentation archive parser (axis ranges/divisions, secondary axes, backdrops, fonts, pie start angle, legacy column/combo/percent-bar/pie renderers); renderer-neutral OLE Chart IR JSON export. |

---

## 1. MS-WMF 16-Bit Binary Metafile Specification (`wmf`)

### 1.1 Container Framing & Headers

A WMF stream consists of an optional 22-byte **Aldus Placeable Metafile Header**, followed by an 18-byte **Standard `META_HEADER`**, followed by a sequence of variable-length records terminating at `META_EOF`.

1. **Aldus Placeable Header (22 bytes, optional)**:
   - Magic key: 32-bit little-endian `0x9AC6CDD7`.
   - Handle (2B, zero), Bounding Box (`left`, `top`, `right`, `bottom` as signed 16-bit integers in logical units), `Inch` (unsigned 16-bit logical units per inch, must be non-zero for physical sizing), Reserved (4B), Checksum (16-bit XOR of the preceding ten 16-bit words; validate softly or log diagnostic on mismatch without rejecting real-world Hancom files that omit checksum updates).
   - When valid non-degenerate bounds (`right != left` and `bottom != top`) are present, initialize the logical viewport extent and mark window extent as explicitly established so auto-expansion does not distort aspect ratio.
2. **Standard `META_HEADER` (18 bytes, required)**:
   - `mtType` (u16: `1` = MemoryMetafile, `2` = DiskMetafile).
   - `mtHeaderSize` (u16: header size in 16-bit words; MUST be `>= 9`).
   - `mtVersion` (u16: `0x0100` Windows 1.0 or `0x0300` Windows 3.0+).
   - `mtSize` (u32: total file size in 16-bit words).
   - `mtNoObjects` (u16: maximum concurrently allocated GDI object handles — used to pre-size or cap the object table).
   - `mtMaxRecord` (u32: largest single record size in 16-bit words).
   - `mtNoParameters` (u16: reserved/unused).
   - Advance parser cursor by `mtHeaderSize * 2` bytes (bounds-checked against input length).
3. **Record Framing**:
   - Every record starts with `RecordSize` (u32, total length in 16-bit words, MUST be `>= 3`) and `RecordFunction` (u16, opcode).
   - Payload byte length is `(RecordSize - 3) * 2` computed with checked arithmetic (`checked_mul`).
   - Terminate cleanly upon encountering `META_EOF` (`0x0000`) or EOF.
4. **Bounds Fallback when Placeable Header is Absent**:
   - Perform a fast lookahead pass for the first `META_SETWINDOWORG` / `META_SETWINDOWEXT` pair; if absent, compute logical bounding box from coordinate extents encountered in drawing records, clamping degenerate extents to a safe non-zero minimum.

### 1.2 Device Context State & `SaveDC` / `RestoreDC` Stack

Maintain a mutable `WmfDeviceContext` alongside a `Vec<WmfDeviceContext>` save stack:
- **Selected Objects**: Active Pen (default: solid 1px black), Active Brush (default: solid white), Active Font (default: system sans-serif), Active Palette, Active Clip Region.
- **Coordinate State**: `map_mode` (default `MM_TEXT`), `window_org` `(0, 0)`, `window_ext` `(1, 1)` (or Placeable bbox), `viewport_org` `(0, 0)`, `viewport_ext` `(1, 1)`, `drawing_position` `(0, 0)`.
- **Drawing & Color State**: `bk_mode` (default `TRANSPARENT` or `OPAQUE` per GDI contract; explicit `SetBkMode` updates immediately), `bk_color` (default white), `text_color` (default black), `poly_fill_mode` (default `ALTERNATE`), `rop2` (default `R2_COPYPEN`), `stretch_blt_mode`, `rel_abs_mode`, `layout_rtl`.
- **Text State**: `text_align` defaulting strictly to **`TA_LEFT | TA_TOP | TA_NOUPDATECP` (`0x0000`)** — NOT `TA_BASELINE`! (When no `META_SETTEXTALIGN` appears, `TextOut`/`ExtTextOut` `y` specifies the character cell top edge, so baseline sits at `y + ascent`.) Plus `text_char_extra` (extra pixels per char) and `text_justification` (`break_extra`, `break_count` distributed across break characters).
- **Stack Operations**:
  - `META_SAVEDC`: Push a deep clone of the current DC (excluding the shared GDI object table, which is metafile-global, while preserving which object handles/clones were selected).
  - `META_RESTOREDC(nSavedDC: i16)`: If `nSavedDC < 0`, pop `|nSavedDC|` states (restoring the state at `len - |nSavedDC|`). If `nSavedDC > 0`, pop down to 1-based stack depth `nSavedDC`. Out-of-range values MUST fail safely without panicking.

### 1.3 Mapping Modes & Coordinate Transformation

Support all 8 `[MS-WMF]` mapping modes via `META_SETMAPMODE`:
- `MM_TEXT`: +X right, +Y down, 1 logical unit = 1 device pixel.
- `MM_LOMETRIC` (0.1 mm), `MM_HIMETRIC` (0.01 mm), `MM_LOENGLISH` (0.01 in), `MM_HIENGLISH` (0.001 in), `MM_TWIPS` (1/1440 in): +X right, **+Y up** (inverted vertical axis relative to screen coordinates).
- `MM_ISOTROPIC`: Arbitrary logical-to-device scaling constrained to preserve uniform 1:1 physical aspect ratio (adjusting the smaller-scale viewport extent).
- `MM_ANISOTROPIC`: Arbitrary independent X and Y logical-to-device scaling.

**Coordinate Operators** (note WMF 16-bit parameter order puts **Y before X** in records!):
- `META_SETWINDOWORG(y, x)`, `META_SETWINDOWEXT(y, x)`, `META_OFFSETWINDOWORG(dy, dx)`, `META_SCALEWINDOWEXT(y_denom, y_num, x_denom, x_num)`.
- `META_SETVIEWPORTORG(y, x)`, `META_SETVIEWPORTEXT(y, x)`, `META_OFFSETVIEWPORTORG(dy, dx)`, `META_SCALEVIEWPORTEXT(y_denom, y_num, x_denom, x_num)`.
- Guard against zero denominators and zero extents: treat zero scale denominators as no-op and avoid division by zero.
- **Mapping Formula**:
  $$x_{\text{dev}} = (x_{\text{log}} - \text{win\_org}_x) \cdot \frac{\text{vp\_ext}_x}{\text{win\_ext}_x} + \text{vp\_org}_x, \quad y_{\text{dev}} = (y_{\text{log}} - \text{win\_org}_y) \cdot \frac{\text{vp\_ext}_y}{\text{win\_ext}_y} + \text{vp\_org}_y$$
  followed by mapping the metafile's overall logical/device frame into the host document's target `(dest_x, dest_y, dest_w, dest_h)` rectangle.

### 1.4 GDI Object Table Lifecycle

WMF uses implicit handle assignment:
- **Allocation Rule**: Every `META_CREATE*` record MUST insert its object into the **lowest-numbered empty (`None`) slot** in the object table (appending only when all existing slots are occupied).
- **Deletion Rule**: `META_DELETEOBJECT(index)` clears slot `index` to `None`, making it immediately eligible for reuse by the next `META_CREATE*` record. Deleting a currently selected object leaves the DC's selected snapshot intact until another object is selected.
- **Supported Object Creation Records**:
  - `META_CREATEPENINDIRECT`: `PenStyle` (solid, dash, dot, dashdot, dashdotdot, null, insideframe + endcap/join flags), `Width` (x-component in logical units; `0` means 1-device-pixel cosmetic hairline), `ColorRef` (`0x00BBGGRR`).
  - `META_CREATEBRUSHINDIRECT`: `BrushStyle` (`BS_SOLID`, `BS_NULL`/`BS_HOLLOW`, `BS_HATCHED`, `BS_PATTERN`, `BS_DIBPATTERN`), `ColorRef`, `BrushHatch` (6 GDI hatch patterns: `HS_HORIZONTAL`, `HS_VERTICAL`, `HS_FDIAGONAL`, `HS_BDIAGONAL`, `HS_CROSS`, `HS_DIAGCROSS`).
  - `META_CREATEPATTERNBRUSH` & `META_DIBCREATEPATTERNBRUSH`: Decode embedded monochrome/DIB tile into a repeating pattern brush (respecting `bk_color`/`text_color` for 1-bpp masks).
  - `META_CREATEFONTINDIRECT`: `lfHeight` (signed: negative = character height excluding internal leading; positive = cell height including internal leading), `lfWidth`, `lfEscapement` (tenths of a degree CCW), `lfOrientation`, `lfWeight` (`>= 700` bold), `lfItalic`, `lfUnderline`, `lfStrikeOut`, `lfCharSet` (ANSI `0`, Default `1`, Symbol `2`, ShiftJIS `128`, Hangul/CP949 `129`, Johab `130`, GB2312 `134`, ChineseBig5 `136`, Greek `161`, Cyrillic `204`, etc.), `lfOutPrecision`, `lfClipPrecision`, `lfQuality`, `lfPitchAndFamily`, NUL-terminated `FaceName` (up to 32 bytes).
  - `META_CREATEPALETTE`: Logical palette RGB entries (`SelectPalette`, `RealizePalette`, `SetPalEntries`, `AnimatePalette`, `ResizePalette`).
  - `META_CREATEREGION`: Region bounding box + list of horizontal scanline bands `(y_top, y_bottom, [(x_left, x_right), ...])`.
  - Selection records: `META_SELECTOBJECT(idx)`, `META_SELECTPALETTE(idx)`, `META_SELECTCLIPREGION(idx)`.

### 1.5 Drawing, Clipping, Text & Raster Opcodes

#### Vector Drawing Opcodes
- `META_MOVETO(y, x)` & `META_LINETO(y, x)`: Update current drawing position; `LineTo` strokes with active pen and moves current position to `(x, y)`.
- `META_RECTANGLE(bottom, right, top, left)` & `META_ROUNDRECT(ellipse_h, ellipse_w, bottom, right, top, left)`: Fill with active brush (unless `BS_NULL`), stroke with active pen (unless `PS_NULL`). Clamp corner radii `rx = ellipse_w / 2`, `ry = ellipse_h / 2` to half the rectangle width/height.
- `META_ELLIPSE(bottom, right, top, left)`: Fill + stroke centered ellipse.
- `META_ARC`, `META_CHORD`, `META_PIE`: Parameters `(y_end, x_end, y_start, x_start, bottom, right, top, left)`. Compute radial intersection angles from ellipse center to `(x_start, y_start)` and `(x_end, y_end)` and sweep counter-clockwise in logical space (`Arc` strokes open curve only; `Chord` closes with straight secant and fills+strokes; `Pie` closes through center point and fills+strokes).
- `META_POLYLINE(count, pts[])`: Open polyline stroked with active pen (no fill).
- `META_POLYGON(count, pts[])`: Closed polygon filled using active `poly_fill_mode` (`ALTERNATE` → EvenOdd, `WINDING` → NonZero) and stroked with active pen.
- `META_POLYPOLYGON(poly_count, counts[], pts[])`: Multiple closed subpaths combined into a single compound path so nested rings/holes respect `EvenOdd`/`NonZero` fill rules, filled once and stroked once.
- `META_SETPIXEL(color, y, x)`: 1×1 device-pixel rect.
- Region drawing: `META_FILLREGION(rgn_idx, brush_idx)`, `META_FRAMEREGION(rgn_idx, brush_idx, h, w)`, `META_PAINTREGION(rgn_idx)`, `META_INVERTREGION(rgn_idx)`.
- Flood fill: `META_FLOODFILL` / `META_EXTFLOODFILL` (recognized cleanly; no-op in pure vector playback with diagnostic note).

#### Clipping & Raster State Opcodes
- `META_INTERSECTCLIPRECT(bottom, right, top, left)`: Intersect active clip region with rectangle.
- `META_EXCLUDECLIPRECT(bottom, right, top, left)`: Subtract rectangle from active clip region (emit compound even-odd clip mask when supported).
- `META_OFFSETCLIPRGN(dy, dx)`: Translate active clip region.
- `META_SELECTCLIPREGION(idx)`: Replace active clip region with referenced `Region` object (or reset if handle invalid/null).
- State setters: `META_SETROP2` (16 binary ROP modes, e.g., `R2_BLACK`, `R2_WHITE`, `R2_NOP`, `R2_COPYPEN`, `R2_NOTCOPYPEN`, `R2_XORPEN`), `META_SETBKMODE` (`TRANSPARENT = 1`, `OPAQUE = 2`), `META_SETBKCOLOR`, `META_SETPOLYFILLMODE`, `META_SETSTRETCHBLTMODE`, `META_SETRELABS`, `META_SETLAYOUT`.

#### Text Opcodes
- `META_TEXTOUT(str_len, string_bytes, [pad], y, x)`: Decode `string_bytes` using the active font's `lfCharSet` (UTF-8 via CP949/EUC-KR for Hangul charset `129`, Windows-1252 for ANSI `0`, Symbol PUA→Unicode mapping for Symbol `2`, Shift-JIS for `128`, etc.). Align per `text_align` (`TA_LEFT`/`TA_CENTER`/`TA_RIGHT`, `TA_TOP`/`TA_BASELINE`/`TA_BOTTOM`, `TA_UPDATECP`). Apply `lfEscapement` rotation around anchor point. Paint opaque background rect first when `bk_mode == OPAQUE`.
- `META_EXTTEXTOUT(y, x, str_len, fwOpts, [clip_opaque_rect], string_bytes, [pad], [Dx_array])`:
  - Honor `ETO_OPAQUE` (fill rect with `bk_color`), `ETO_CLIPPED` (clip text to rect), and optional per-character `Dx` advance array (`str_len` signed 16-bit logical advances — when present, position each decoded character/glyph explicitly at cumulative `Dx` offsets!).

#### Raster / DIB Opcodes
- `META_STRETCHDIB` (`StretchDIBits`), `META_DIBSTRETCHBLT`, `META_DIBBITBLT`, `META_SETDIBTODEV`, `META_BITBLT`, `META_STRETCHBLT`, `META_PATBLT`.
- **DIB Decoder Requirements**:
  - Parse both `BITMAPINFOHEADER` (40+ bytes) and `BITMAPCOREHEADER` (12 bytes).
  - Support `biBitCount` values `1`, `4`, `8`, `16` (5-5-5 and `BI_BITFIELDS` 5-6-5), `24`, and `32` (BGRX/BGRA).
  - Support compressions `BI_RGB (0)`, `BI_RLE8 (1)`, `BI_RLE4 (2)`, and `BI_BITFIELDS (3)`.
  - Handle both bottom-up (`biHeight > 0`) and top-down (`biHeight < 0`) scanline ordering, 4-byte row stride alignment, and `biClrUsed` palette table sizing.
- **Ternary Raster Operation (`ROP3`) Handling**:
  - `SRCCOPY`: Composite decoded DIB directly into destination rect.
  - `PATCOPY`: Fill destination rect with active brush (`PatBlt` / pattern fill).
  - `WHITENESS` / `BLACKNESS`: Fill destination rect with solid white / black.
  - `SRCAND` + `SRCPAINT` mask/image pairs (classic transparent sprite idiom in Windows metafiles): Detect consecutive mask (`SRCAND`) + foreground (`SRCPAINT` or `SRCINVERT`) blits targeting the same rect and compose them into a single RGBA image with transparent alpha mask rather than opaque black/white boxes!

#### Escape Records (`META_ESCAPE`)
- `META_ESCAPE_ENHANCED_METAFILE` (`0x000F`): Reassemble multi-part embedded EMF chunks (`RemainingBytes` / `EnhancedMetafileDataSize`) and delegate playback to the EMF parser when complete.
- Path & stroke escapes (`BEGIN_PATH`, `END_PATH`, `CLIP_TO_PATH`, `SET_LINE_CAP`, `SET_LINE_JOIN`, `SET_MITER_LIMIT`): Apply when present; safely ignore printer-driver query/spool escapes (`STARTDOC`, `ENDDOC`, `NEWFRAME`, `QUERYDIBSUPPORT`, `GETPHYSPAGESIZE`, PostScript passthrough) without failing playback.

---

## 2. MS-EMF & MS-EMF+ 32-Bit Binary Metafile Specification (`emf`)

### 2.1 EMF Header, Framing & Viewport Calibration

1. **Header (`EMR_HEADER`, record type `1`, minimum 88 bytes)**:
   - `rclBounds` (bytes `8..24`, 4 × `i32`): Inclusive ink bounding box in device units.
   - `rclFrame` (bytes `24..40`, 4 × `i32`): Inclusive physical picture frame in `0.01 mm` (`HIMETRIC`) units.
   - `dSignature` (bytes `40..44`): ASCII `" EMF"` (`0x464D4520`).
   - `nVersion` (`0x00010000`), `nBytes`, `nRecords`, `nHandles` (u16), `sReserved`, `nDescription`, `offDescription`, `nPalEntries`.
   - `szlDevice` (bytes `72..80`, reference device pixel dimensions) & `szlMillimeters` (bytes `80..88`, reference device millimeter dimensions), plus optional `EMR_HEADER` v2/v3 micrometer extensions (`szlMicrometers`).
2. **Physical Frame vs. Bounds Viewport Mapping**:
   - Prefer projecting `rclFrame` into device coordinates using `sx = szlDevice.cx / (100.0 * szlMillimeters.cx)` and `sy = szlDevice.cy / (100.0 * szlMillimeters.cy)` (when all four reference device values are strictly positive), falling back to `rclBounds` only when device reference dimensions are invalid.
   - **Overflow Safety**: Always compute `right.saturating_sub(left)` and `bottom.saturating_sub(top)` on untrusted `i32` coordinates so crafted headers (`i32::MIN..i32::MAX`) never panic.
3. **Record Framing**: Every EMF record has `iType: u32` and `nSize: u32` (MUST be `>= 8` and 4-byte aligned). Stop cleanly at `EMR_EOF` (`14`).

### 2.2 Transforms, Mapping & Device Context Stack

- **World Transform (`XForm`)**: 6 × `f32` affine matrix `[eM11, eM12, eM21, eM22, eDx, eDy]` (default identity).
  - `EMR_SETWORLDTRANSFORM`: Replace `world_xform` (reject/ignore if any component is non-finite).
  - `EMR_MODIFYWORLDTRANSFORM(xform, mode)`:
    - `MWT_IDENTITY (1)`: Reset to identity.
    - `MWT_LEFTMULTIPLY (2)`: `world = xform × world`.
    - `MWT_RIGHTMULTIPLY (3)`: `world = world × xform`.
    - `MWT_SET (4)`: `world = xform`.
- **Page-to-Device Transform**: Combine `world_xform` with Window/Viewport transform (`EMR_SETMAPMODE`, `EMR_SETWINDOWORGEX`, `EMR_SETWINDOWEXTEX`, `EMR_SETVIEWPORTORGEX`, `EMR_SETVIEWPORTEXTEX`, `EMR_SCALEWINDOWEXTEX`, `EMR_SCALEVIEWPORTEXTEX`).
- **State Stack**: `EMR_SAVEDC` pushes full DC snapshot (including `world_xform`, `clip_rect`/region, selected pen/brush/pattern/font, `brush_origin`, `poly_fill_mode`, `bk_mode`, `text_align`, `text_color`, `bk_color`, `current_pos`, `miter_limit`, `arc_direction`). `EMR_RESTOREDC(iRelative)` MUST support BOTH negative relative indices (`-1` = top) AND positive 1-based absolute save levels.

### 2.3 GDI Object Table & Stock Objects

- **Dynamic Handles**: 32-bit `ihObject` handle table (`HashMap<u32, GraphicsObject>`), explicitly freed by `EMR_DELETEOBJECT`.
- **Stock Objects (`handle & 0x8000_0000 != 0`)**: `EMR_SELECTOBJECT` MUST recognize standard Windows GDI stock handles (`WHITE_BRUSH`, `LTGRAY_BRUSH`, `GRAY_BRUSH`, `DKGRAY_BRUSH`, `BLACK_BRUSH`, `NULL_BRUSH`/`HOLLOW_BRUSH`, `WHITE_PEN`, `BLACK_PEN`, `NULL_PEN`, `OEM_FIXED_FONT`, `ANSI_FIXED_FONT`, `ANSI_VAR_FONT`, `SYSTEM_FONT`, `DEVICE_DEFAULT_FONT`, `DEFAULT_PALETTE`, `SYSTEM_FIXED_FONT`, `DEFAULT_GUI_FONT`, `DC_BRUSH`, `DC_PEN`) alongside `EMR_SETDCBRUSHCOLOR` and `EMR_SETDCPENCOLOR`.
- **Object Creators**:
  - `EMR_CREATEPEN`: 32-bit `LogPen` (style, width, color).
  - `EMR_EXTCREATEPEN`: Extended pen distinguishing `PS_COSMETIC` (1px device width) vs `PS_GEOMETRIC` (scaled logical width), line style (`SOLID`, `DASH`, `DOT`, `DASHDOT`, `DASHDOTDOT`, `NULL`, `INSIDEFRAME`, `USERSTYLE` with explicit `dwStyleEntry[]` dash array, `ALTERNATE`), end cap (`PS_ENDCAP_ROUND`, `PS_ENDCAP_SQUARE`, `PS_ENDCAP_FLAT`), line join (`PS_JOIN_ROUND`, `PS_JOIN_BEVEL`, `PS_JOIN_MITER`), and brush style/color/hatch.
  - `EMR_CREATEBRUSHINDIRECT`: `LogBrushEx` (`BS_SOLID`, `BS_NULL`, `BS_HATCHED`).
  - `EMR_CREATEDIBPATTERNBRUSHPT` & `EMR_CREATEMONOBRUSH`: Decode DIB tile into repeating `BitmapPattern` positioned relative to `brush_origin` (`EMR_SETBRUSHORGEX`).
  - `EMR_EXTCREATEFONTINDIRECTW`: `LogFontW` with UTF-16LE `elfFullName`/`lfFaceName` (32 WCHARs), `lfHeight`, `lfEscapement`, `lfWeight`, `lfItalic`, `lfUnderline`, `lfStrikeOut`, `lfCharSet`.

### 2.4 Path Engine, Bezier Curves & Drawing Opcodes

#### Path Recording & Playback
- `EMR_BEGINPATH`: Enter path-recording mode (`path_active = true`, clear open path buffer).
- While `path_active == true`, drawing operations (`MoveToEx`, `LineTo`, `Polyline`/`Polyline16`, `PolylineTo`/`PolylineTo16`, `PolyBezier`/`PolyBezier16`, `PolyBezierTo`/`PolyBezierTo16`, `Polygon`/`Polygon16`, `PolyPolygon`/`PolyPolygon16`, `PolyDraw`/`PolyDraw16`, `Rectangle`, `RoundRect`, `Ellipse`, `Arc`/`ArcTo`, `Chord`, `Pie`, `ExtTextOutW`) MUST append subpaths into the active path buffer instead of emitting immediate paint operations! Specifically, `MoveToEx` MUST emit a `MoveTo` command to start a new subpath.
- `EMR_CLOSEFIGURE`: Emit `Close` (`Z`) on the current open subpath and update `current_pos` to the subpath's start point.
- `EMR_ENDPATH`: Exit path-recording mode (`path_active = false`), freezing the recorded path for subsequent rendering or clipping.
- `EMR_ABORTPATH`: Exit path-recording mode and discard the path buffer.
- `EMR_FLATTENPATH` / `EMR_WIDENPATH`: Flatten curves to polylines / expand stroked path (or preserve native Bezier outline).
- `EMR_FILLPATH`: Fill frozen path with active brush/pattern using `poly_fill_mode`, then discard path.
- `EMR_STROKEPATH`: Stroke frozen path with active pen, then discard path.
- `EMR_STROKEANDFILLPATH`: Fill then stroke frozen path atomically, then discard path.
- `EMR_SELECTCLIPPATH(iMode)`: Apply frozen path as a `ClipPath` combined with current clip via `RGN_AND`/`RGN_COPY`/`RGN_DIFF`/`RGN_OR`/`RGN_XOR`, then discard path.

#### Complete Vector Drawing Opcodes (32-bit `POINTL` & 16-bit `POINTS`)
- Lines & Polylines: `EMR_MOVETOEX`, `EMR_LINETO`, `EMR_POLYLINE`, `EMR_POLYLINE16`, `EMR_POLYLINETO`, `EMR_POLYLINETO16`, `EMR_POLYPOLYLINE`, `EMR_POLYPOLYLINE16`.
- Polygons: `EMR_POLYGON`, `EMR_POLYGON16`, `EMR_POLYPOLYGON`, `EMR_POLYPOLYGON16`.
- Cubic Beziers:
  - `EMR_POLYBEZIER` / `EMR_POLYBEZIER16`: First point is `MoveTo(P0)`, followed by groups of 3 points `CurveTo(P1, P2, P3)` (requires `count >= 4` and `(count - 1) % 3 == 0`).
  - `EMR_POLYBEZIERTO` / `EMR_POLYBEZIERTO16`: Starts from `current_pos`, followed by groups of 3 points `CurveTo(P1, P2, P3)` (`count % 3 == 0`), updating `current_pos` to final endpoint.
- `EMR_POLYDRAW` / `EMR_POLYDRAW16`: Parallel arrays of points and per-point `abTypes` flags (`PT_MOVETO = 0x06`, `PT_LINETO = 0x02`, `PT_BEZIERTO = 0x04`, OR'd with `PT_CLOSEFIGURE = 0x01`).
- Primitives: `EMR_RECTANGLE`, `EMR_ROUNDRECT`, `EMR_ELLIPSE`, `EMR_ARC`, `EMR_ARCTO`, `EMR_CHORD`, `EMR_PIE`, `EMR_ANGLEARC`, `EMR_SETARCDIRECTION` (`AD_COUNTERCLOCKWISE = 1`, `AD_CLOCKWISE = 2`), `EMR_SETPIXELV`, `EMR_SETMITERLIMIT`.

### 2.5 Text, Raster, Alpha, Gradient & Region Opcodes

- **Text**:
  - `EMR_EXTTEXTOUTW` (UTF-16LE characters) and `EMR_EXTTEXTOUTA` (ANSI/font-charset bytes): Parse `rclBounds`, `iGraphicsMode` (`GM_COMPATIBLE`/`GM_ADVANCED`), `exScale`/`eyScale`, `EmrText` (`ptlReference`, `nChars`, `offString`, `fOptions`, `rcl`, `offDx`).
  - Handle `ETO_OPAQUE`, `ETO_CLIPPED`, `ETO_PDY` (pairs of `(dx, dy)` per glyph), `ETO_GLYPH_INDEX` (best-effort font glyph ID lookup or fallback), and `TA_UPDATECP` / `TA_CENTER` / `TA_RIGHT` / `TA_TOP` / `TA_BASELINE` / `TA_BOTTOM`.
- **Raster & Alpha Blending**:
  - `EMR_STRETCHDIBITS` & `EMR_SETDIBITSTODEVICE`: Decode DIB using `offBmiSrc`/`cbBmiSrc`/`offBitsSrc`/`cbBitsSrc` (strictly bounds-checked relative to record start!), honor `xSrc`/`ySrc`/`cxSrc`/`cySrc` cropping and `dwRop`.
  - `EMR_BITBLT`, `EMR_STRETCHBLT`, `EMR_MASKBLT`, `EMR_PLGBLT`: Support both embedded-source DIB blits and pattern-only (`PATCOPY`/`WHITENESS`/`BLACKNESS`) blits with `xformSrc` transforms.
  - `EMR_ALPHABLEND`: Decode 32-bpp BGRA (or 24-bpp RGB) DIB and apply `BLENDFUNCTION` (`AC_SRC_OVER`, `SourceConstantAlpha`, `AC_SRC_ALPHA` per-pixel premultiplied alpha).
  - `EMR_TRANSPARENTBLT`: Convert pixels matching `dwColor` color-key to alpha `0`.
- **Gradients**:
  - `EMR_GRADIENTFILL`: Parse `TRIVERTEX[]` (position + 16-bit per-channel RGBA) and index descriptors for `GRADIENT_FILL_RECT_H` (horizontal linear), `GRADIENT_FILL_RECT_V` (vertical linear), and `GRADIENT_FILL_TRIANGLE` (Gouraud barycentric triangle interpolation).
- **Clipping & Regions**:
  - `EMR_INTERSECTCLIPRECT`, `EMR_EXCLUDECLIPRECT`, `EMR_OFFSETCLIPRGN`, `EMR_SETMETARGN`.
  - `EMR_EXTSELECTCLIPRGN`: Parse `cbRgnData` and `iMode`. Crucially, when `cbRgnData == 0` and `iMode == RGN_COPY (5)`, **reset the active clip region to unrestricted (unclipped)**. When `cbRgnData > 0`, decode `RGNDATA` header + array of `RectL` scan rectangles.
  - `EMR_FILLRGN`, `EMR_FRAMERGN`, `EMR_INVERTRGN`, `EMR_PAINTRGN`.

### 2.6 EMF+ (`[MS-EMFPLUS]`) Comment Stream Specification

Many Office/Hancom embedded metafiles carry dual GDI + GDI+ (EMF+) graphics inside `EMR_COMMENT` records (`iType == 70`).

#### Stream Extraction & Dual-Mode Safety Contract
1. **Strict Record-Boundary Parsing**: Extract EMF+ records ONLY by walking valid 4-byte-aligned EMF records and matching `iType == 70` whose comment payload begins with 4-byte signature `"EMF+"` (`0x2B464D45`). Never scan raw bytes with substring searches.
2. **EMF+ Sub-Record Framing**: Inside each `"EMF+"` comment chunk, parse sequential sub-records: `Type: u16`, `Flags: u16`, `Size: u32` (`>= 12`, 4-byte aligned), `DataSize: u32` (`<= Size - 12`), followed by `DataSize` bytes of payload.
3. **Complete Playback & `GetDC` Fallback Rule**:
   - Require both `EmfPlusHeader (0x4001)` and `EmfPlusEndOfFile (0x4002)`.
   - If `EmfPlusGetDC (0x4004)` switches control back to standard GDI and any non-trivial GDI drawing record appears before the next EMF+ comment, OR if an unsupported EMF+ drawing/effect record is encountered, **fail closed** (return `None` from EMF+ player) so the caller falls back cleanly to the standard GDI EMF dual-mode playback rather than silently dropping half the graphic!
   - Non-geometric rendering-quality hints (`SetAntiAliasMode`, `SetTextRenderingHint`, `SetTextContrast`, `SetInterpolationMode`, `SetPixelOffsetMode`, `SetCompositingMode`, `SetCompositingQuality`) may be safely acknowledged without aborting.

#### EMF+ Object Table (`EmfPlusObject`, `0x4008`, 64 slots `0..63`)
Handle continued multi-record objects (flag bit `0x8000`) by buffering chunks until the complete object payload arrives:
- **Brush (`type 1`)**: `SolidColor` (32-bit ARGB), `HatchFill`, `TextureFill`, `PathGradient`, `LinearGradient` (start/end rect, colors, blend factors/positions, wrap mode).
- **Pen (`type 2`)**: Pen data flags (`Transform`, `StartCap`, `EndCap`, `Join`, `MiterLimit`, `LineStyle`, `DashedLineCap`, `DashedLineOffset`, `DashedLine`, `NonCenter`, `CompoundLine`, `CustomStartCap`, `CustomEndCap`), float width, pen unit, and embedded brush.
- **Path (`type 3`)**: Point count, format flags (float `PointF`, compressed 16-bit `Point`, relative `PointR`, optional RLE point-types), point types (`Start = 0`, `Line = 1`, `Bezier = 3`, with high bit `0x80` = `CloseSubpath` and `0x20` = `PathMarker`).
- **Region (`type 4`)**: Boolean tree (`And`/`Or`/`Xor`/`Exclude`/`Complement`) over `RegionNodeRect`, `RegionNodePath`, `RegionNodeInfinite`, `RegionNodeEmpty`.
- **Image (`type 5`)**:
  - `ImageDataTypeBitmap (1)`: Compressed PNG/JPEG/BMP/TIFF/GIF bytes OR raw pixel bitmap (`PixelFormat` 32bppARGB/24bppRGB/etc.).
  - `ImageDataTypeMetafile (2)`: Nested WMF/EMF/EMF+ bytes — recursively invoke metafile playback with `depth + 1` capped at max depth (e.g., `16`), using the nested metafile's physical `rclFrame` source bounds.
- **Font (`type 6`)**: `EmSize`, `SizeUnit`, `FontStyleFlags` (Bold/Italic/Underline/Strikeout), UTF-16LE `FamilyName`.
- **StringFormat (`type 7`)**: Format flags, alignment (`Near`/`Center`/`Far`), line alignment, trimming, hotkey prefix, tab stops.
- **ImageAttributes (`type 8`)**: Wrap mode, clamp color, optional 5×5 color matrix and color remap table.

#### EMF+ State, Clipping & Drawing Records
- **State**: `Save (0x4025)` / `Restore (0x4026)` (match opaque `StackIndex` ID in reverse order and truncate nested saves above it — never assume stack IDs are sequential!), `BeginContainer` / `EndContainer`.
- **Transforms**: `SetWorldTransform (0x402A)`, `ResetWorldTransform (0x402B)`, `MultiplyWorldTransform (0x402C)` (pre- vs post-multiply controlled by flag bit `0x2000`), `TranslateWorldTransform`, `ScaleWorldTransform`, `RotateWorldTransform`, `SetPageTransform (0x4030)`.
- **Clipping**: `ResetClip (0x4031)`, `SetClipRect (0x4032)`, `SetClipPath (0x4033)`, `SetClipRegion (0x4034)`, `OffsetClip (0x4035)` (combine mode in `(flags >> 8) & 0x0F`: Replace `0`, Intersect `1`, Union `2`, Xor `3`, Exclude `4`, Complement `5`).
- **Drawing**: `Clear`, `FillRects (0x400A)`, `DrawRects`, `FillPolygon`, `DrawLines`, `FillEllipse`, `DrawEllipse`, `FillPie`, `DrawPie`, `DrawArc`, `FillRegion`, `FillPath (0x4014)`, `DrawPath (0x4015)`, `FillClosedCurve`, `DrawClosedCurve`, `DrawCurve`, `DrawBeziers`, `DrawImage`, `DrawImagePoints (0x401B)` (maps source rect `(sx, sy, sw, sh)` onto an arbitrary destination parallelogram defined by 3 points via solved 2×3 affine matrix), `DrawString`, `DrawDriverString`.
- **Security Budgets**: Enforce strict caps on total records (e.g., 65,536), total path points (e.g., 262,144), total emitted paint nodes (e.g., 65,536), total output/image bytes (e.g., 16 MiB), save-stack depth (256), and metafile recursion depth (16). Reject any non-finite float (`NaN`/`±Inf`).

---

## 3. OOXML DrawingML & Legacy OLE Charts Specification (`ooxml_chart` + `ole_chart`)

### 3.1 OOXML DrawingML Chart Family Taxonomy (`<c:chartSpace>`)

All `<c:plotArea>` children MUST be parsed in document order so heterogeneous combo charts retain per-series chart types and axis bindings.

#### 1. Column & Bar Charts (`c:barChart`, `c:bar3DChart`)
- **Orientation**: `c:barDir@val` — `"col"` (vertical columns, categories left-to-right on bottom axis) vs `"bar"` (horizontal bars, categories bottom-to-top on left axis unless reversed).
- **Grouping (`c:grouping@val`)**: `clustered` (side-by-side within category slot), `stacked` (cumulative positive and negative stacks tracked independently from baseline 0), `percentStacked` (normalized to `0%..100%` of sum of absolute values per category), `standard` (3D depth-layered series).
- **Spacing**: `c:gapWidth` (default `150%` of bar width), `c:overlap` (`-100..100%`, default `0%` clustered / `100%` stacked), `c:gapDepth` (3D depth spacing, default `150%`), `c:shape` (`box`, `cylinder`, `cone`, `coneToMax`, `pyramid`, `pyramidToMax`).
- **3D Projection (`c:view3D`)**:
  - Parameters: `rotX` (elevation `-90..90°`, default `15°`), `rotY` (azimuth `0..360°`, default `20°`), `perspective` (`0..240`, default `30`), `rAngAx` (right-angle axes boolean, default `true`), `hPercent` (default `100%`), `depthPercent` (default `100%`).
  - When `rAngAx == true`: apply 2.5D oblique shear projection (upright front face, extruded top and right/left side faces shaded lighter/darker than front fill) inside a 3D room (back wall with projected gridlines, shaded floor, optional side wall), painter-sorted back-to-front.
  - Guard degenerate cameras (`rotX == 0`, `rotY == 0`, extreme angles) so projected geometry stays finite and within plot bounds.

#### 2. Line Charts (`c:lineChart`, `c:line3DChart`)
- **Grouping**: `standard` (independent Y values), `stacked`, `percentStacked` (stored separately from bar grouping so combo charts do not overwrite each other!).
- **Styling**: `c:smooth@val` (Catmull-Rom / cubic Bezier smoothing through consecutive data points), `c:dropLines` (vertical drop lines to category axis), `c:hiLowLines`, `c:upDownBars`.
- **Markers**: Distinguish plot-level `<c:marker val="1"/>` from series-level `<c:marker><c:symbol val="..."/><c:size val="..."/><c:spPr>...</c:spPr></c:marker>`. Support all OOXML marker symbols: `auto`, `circle`, `dash`, `diamond`, `dot`, `none`, `picture`, `plus`, `square`, `star`, `triangle`, `x`.
- **Missing Values (`c:dispBlanksAs`)**: `gap` (break polyline across missing indices), `zero` (plot missing as 0), `span` (connect across gap with straight/smooth line).

#### 3. Area Charts (`c:areaChart`, `c:area3DChart`)
- **Grouping**: `standard` (overlapping translucent/layered areas painted in series order), `stacked`, `percentStacked`.
- Anchor closed polygon bottom edge cleanly to the value-axis crossing baseline (zero or axis cross value) and support `c:dropLines`.

#### 4. Pie, Pie3D, Doughnut & Of-Pie Charts (`c:pieChart`, `c:pie3DChart`, `c:doughnutChart`, `c:ofPieChart`)
- **Common Geometry**: `c:firstSliceAng` (`0..360°` clockwise from 12 o'clock, default `0°`), `c:varyColors` (distinct color per slice), series-level and point-level `c:explosion` (% of radius displaced radially along slice bisector). Adjacent unexploded slices butt cleanly without unintended gaps unless an explicit slice border `<a:ln>` is declared.
- **Doughnut (`c:doughnutChart`)**: Inner radius `r_in = r_out * (holeSize / 100.0)` (`c:holeSize`, default `50%`, clamped `10..90%`), emitting annular wedge paths. Multi-series doughnuts render concentric rings.
- **3D Pie (`c:pie3DChart`)**: Foreshorten vertical ellipse radius by camera elevation (`rotX` / `perspective` tilt ratio), extrude visible front-facing lower-hemisphere cylindrical side walls (`0°..180°` screen-bottom arc) in darkened slice hues strictly BEFORE painting the top elliptical slices.
- **Of-Pie (`c:ofPieChart`)**:
  - `c:ofPieType`: `pie` (Pie-of-Pie: secondary smaller circle on the right) or `bar` (Bar-of-Pie: secondary stacked vertical bar on the right).
  - Split selection: `c:splitType` (`auto`, `pos` = last $N$ categories, `val` = threshold value, `percent` = threshold %, `cust` = explicit `c:custSplit` indices) and `c:splitPos` (default `2`), falling back gracefully to plain pie if fewer than 3 points exist.
  - Combine split slices into one aggregate slice centered on the right-hand side of the primary pie, render secondary plot sized by `c:secondPieSize` (default `75%`), and draw upper/lower tangent `c:serLines` connecting the combined primary slice to the secondary plot.

#### 5. Scatter & Bubble Charts (`c:scatterChart`, `c:bubbleChart`)
- **Scatter**: Dual numeric value axes (`c:xVal` and `c:yVal` pairs); `c:scatterStyle` (`none`, `marker`, `line`, `lineMarker`, `smooth`, `smoothMarker`). Missing X or Y indices break curve segments cleanly.
- **Bubble**: Triplet `(xVal, yVal, bubbleSize)` with `c:sizeRepresents` (`area` → radius $\propto \sqrt{|v|}$, vs `w` → radius $\propto |v|$), `c:bubbleScale` (default `100%`), and `c:showNegBubbles` (rendered hollow/distinct stroke when enabled).

#### 6. Radar Charts (`c:radarChart`)
- `c:radarStyle`: `standard` (polygonal web lines), `marker` (lines + vertex markers), `filled` (translucent/solid filled polygons).
- Radiate $N$ evenly spaced category spokes clockwise from 12 o'clock, draw concentric polygonal (or circular) value gridlines, and place category labels radially outside each spoke apex without clipping.

#### 7. Stock Charts (`c:stockChart`)
- Series role convention determined by XML series count/order:
  - 3 series: High, Low, Close (`HLC`) — vertical `c:hiLowLines` connecting High to Low plus Close marker/tick.
  - 4 series: Open, High, Low, Close (`OHLC`) — vertical `c:hiLowLines` + `c:upDownBars` candlestick body spanning Open↔Close (`upBars` bullish fill when Close $\ge$ Open, `downBars` bearish fill when Close $<$ Open, candle width `cat_span / (1 + gapWidth / 100)`).
  - 5 series: Volume + OHLC (combo bar + stock with secondary volume axis).
- Respect `<c:spPr><a:ln><a:noFill/></c:spPr>` on stock series (suppressing connecting line between dates while keeping high-low wicks and candles).

#### 8. Surface Charts (`c:surfaceChart`, `c:surface3DChart`)
- Render 2D grid of `(category, series) → value` as colored contour bands (2D top-down heatmap or 3D projected wireframe/filled surface mesh) divided by value-axis major intervals, with band-range color legend.

#### 9. Combo Charts & Secondary Axes
- Support arbitrary combinations of compatible plot elements inside `<c:plotArea>` (e.g., `barChart` + `lineChart` + `areaChart`).
- Match each plot element's `<c:axId>` list against declared `<c:catAx>`/`<c:valAx>`/`<c:dateAx>` elements to assign each series to `axis_group = 0` (primary left/bottom) or `axis_group = 1` (secondary right/top), rendering independent scales and right/top tick labels without colliding with legends.

### 3.2 Axes, Scales, Gridlines & Number Formatting

- **Axis Kinds & Positions**: `catAx`, `valAx`, `dateAx`, `serAx`; `axPos` (`l`, `r`, `t`, `b`); `delete` flag (`val="1"` hides axis line, ticks, and tick labels while preserving declared `majorGridlines`/`minorGridlines`).
- **Scaling Algorithm (Prose)**:
  - Honor explicit `<c:scaling><c:min>` and `<c:max>` first.
  - When auto-scaling: compute data domain `[d_min, d_max]` (cumulative totals for stacked charts, `[0, 1]` for percent-stacked). Include `0` for bar/column/area charts. Choose a human-readable "nice" major step (`1, 2, 2.5, 5 × 10^k`) targeting 4–8 ticks, adding chart-family-aware headroom when `d_max` lands directly on a tick boundary (unless `is_3d` clustered policy suppresses extra headroom).
  - **Logarithmic Scale (`c:logBase`)**: Transform coordinate via $\log_b(v)$ for $v > 0$, emitting power-of-$b$ major ticks and logarithmic minor gridlines; skip/clip non-positive values safely.
  - **Reversed Order (`c:orientation val="maxMin"`)**: Invert axis direction and flip opposing axis crossing side accordingly.
  - **Axis Crossing**: Honor `c:crossAx`, `c:crosses` (`autoZero`, `min`, `max`), `c:crossesAt` (numeric value or category index), and `c:crossBetween` (`between` category slots for columns vs `midCat` centered on ticks for lines/areas).
- **Display Units (`c:dispUnits`)**: Support `hundreds` ($10^2$) through `trillions` ($10^{12}$) and `c:custUnit`, dividing displayed axis tick labels and data labels by the unit factor and rendering the optional `c:dispUnitsLbl` caption near the axis end.
- **Ticks, Labels & Gridlines**:
  - `c:majorTickMark` / `c:minorTickMark` (`out`, `in`, `cross`, `none`), `c:tickLblPos` (`nextTo`, `high`, `low`, `none`), `c:tickLblSkip` (auto-skip overlapping category labels when width is tight).
  - Support label rotation (`a:bodyPr@rot`), East Asian vertical category text (`a:bodyPr@vert="eaVert"`), and multi-level category trees (`c:multiLvlStrRef` grouped bracket headers).
  - Render `c:majorGridlines` and `c:minorGridlines` behind data geometry using their dedicated `<c:spPr><a:ln>` stroke.
- **Excel/OOXML Number Format Engine (`numFmt@formatCode`)**:
  - Parse 1-to-4 semicolon-separated format sections (`positive;negative;zero;text`), bracketed color/locale tokens, quoted literals, `#`/`0` digit placeholders, `,` thousands grouping and trailing `,` scaling (by 1000 per comma), `%` percentage ($\times 100$), `E+00` scientific notation, currency prefixes/suffixes (`₩`, `$`, `€`, `¥`), and Excel serial date codes (`yyyy-mm-dd`, `yy.mm`, `m/d`).

### 3.3 Titles, Legends, Data Labels, Data Tables, Trendlines, Error Bars & Styling

- **Titles**: Parse chart title (`c:chart > c:title`) and axis titles (`*Ax > c:title`) from rich text (`a:p`/`a:r`/`a:t`) or `strRef`. Honor `c:autoTitleDeleted`: when `autoTitleDeleted == 0` and `c:title` is present with empty text (or single-series auto title), render the series name or localized default title; honor `c:overlay`.
- **Legends**:
  - Honor `c:legendPos` (`r`, `l`, `t`, `b`, `tr`) and `c:overlay` (reserve dedicated layout margin outside plot area when `overlay == 0`).
  - Suppress legend completely when `<c:legend>` is absent from `<c:chartSpace>`.
  - Wrap horizontal legends (`t`/`b`) into multiple centered rows and stack vertical legends (`l`/`r`) top-to-bottom using host-supplied exact font width metrics so legend boxes never clip or overlap the plot area.
  - Honor `c:legendEntry` visibility (`c:delete`) and per-entry text style overrides; draw matching series swatches (filled rect for bar/area/pie, line+marker segment for line/scatter).
- **Data Labels (`c:dLbls` & `c:dLbl`)**:
  - Support boolean flags: `showVal`, `showCatName`, `showSerName`, `showPercent` (pie/doughnut/100% stacked), `showBubbleSize`, `showLegendKey`, custom `separator` (default `, ` or newline), `dLblPos` (`ctr`, `inEnd`, `inBase`, `outEnd`, `t`, `b`, `l`, `r`, `bestFit`), `showLeaderLines` (radial bent connector lines for outside pie labels), and `numFmt` (`sourceLinked="0"` override).
  - Apply point-level `<c:dLbl>` overrides keyed by `c:idx` (including `c:delete val="1"` to suppress individual point labels).
- **Data Tables (`c:dTable`)**: When present on categorical Cartesian charts, draw an aligned grid directly beneath the category axis showing series names (with optional legend color keys `showKeys`) and formatted cell values aligned strictly to each category slot, respecting `showHorzBorder`, `showVertBorder`, and `showOutline`.
- **Trendlines (`c:trendline`)**:
  - Fit series `(x_i, y_i)` via numerically stable solvers:
    - `linear` ($y = mx + b$, OLS),
    - `exp` ($y = c e^{bx}$, log-linear OLS on $y > 0$),
    - `log` ($y = c \ln x + b$, OLS on $x > 0$),
    - `poly` (degree $k \in [2..6]$, Vandermonde QR/Gaussian elimination with pivoting),
    - `power` ($y = c x^b$, log-log OLS on $x > 0, y > 0$),
    - `movingAvg` (rolling window mean over `period` points).
  - Support `forward`/`backward` extension, forced `intercept`, custom stroke styling, and optional equation (`dispEq`) / $R^2$ (`dispRSqr`) annotation box.
- **Error Bars (`c:errBars`)**:
  - Direction `errDir` (`x` | `y`), bar type `errBarType` (`both` | `plus` | `minus`), end-cap toggle `noEndCap`, and value modes `errValType` (`fixedVal`, `percentage`, `stdDev`, `stdErr`, `cust` with `plus`/`minus` value arrays).
- **Owner-Scoped Styling & Theme Colors**:
  - Resolve `<c:spPr>` strictly by exact XML ancestor path (`chartSpace`, `plotArea`, `ser`, `dPt`, `marker`, `dLbls`, `*Ax`, `majorGridlines`) so nested `noFill` or thin borders on markers/labels NEVER leak up to overwrite the owning series stroke or fill!
  - Resolve DrawingML color nodes: `a:srgbClr`, `a:sysClr@lastClr`, `a:schemeClr` (`accent1..6`, `dk1`, `lt1`, `tx1`, `bg1`, `hlink`) mapped via the owning document's theme palette or Hancom `ho:hncChartStyle/@colorIndex` (default Office/Hancom multi-color series cycle when unspecified).
  - Apply DrawingML HSL/RGB color transforms in canonical order: `lumMod`, `lumOff`, `tint`, `shade`, `satMod`, `satOff`, `alpha`.
- **Lossless XML Byte-Span Editing (`ChartData`)**:
  - Provide a non-destructive XML byte-span scanner recording exact byte offsets of `<c:ser>`, `<c:pt>`, `<c:v>`, `<c:ptCount val="...">`, `<c:idx>`, `<c:order>`, and series `<c:spPr>`/`<c:symbol>`, while skipping `<c:extLst>`, `<c:dLbls>`, `<c:trendline>`, `<c:errBars>`, and `<c:dPt>` subtrees so chart edits patch minimal byte ranges without destroying Hancom extensions (`ho:hncChartStyle`) or Excel formulas (`c:f`).
  - Guard unsafe edits: fail closed on non-sequential/sparse `c:pt idx`, multi-level category headers (`multiLvlStrCache`) for CSV export, or head/tail series mutations on `upDownBars` OHLC charts.

### 3.4 Legacy OLE Chart Binary Stream Extraction (`ole_chart`)

HWP 5.0 documents embed charts inside OLE2 Compound File Binary (`BinData/BINxxxx.OLE`) containers in one of three layouts:

1. **Stream Detection & Priority Routing**:
   - Inspect CFB streams inside the OLE container in priority order:
     1. **`OOXMLChartContents`** (modern Hancom Office OOXML `<c:chartSpace>` XML stream) → delegate directly to the OOXML chart parser & renderer.
     2. **Legacy `Contents`** (Hancom/VisualTools `ChartOBJ` / `VtChart` / `VtDataGrid` binary archive) → parse with the legacy OLE chart engine below.
     3. **Cached Preview Fallback (`OlePres000`, `CONTENTS` WMF/EMF/DIB/PNG)** → render via WMF/EMF/image decoder if the chart archive version is unsupported.
2. **Probing & Diagnostics (`OleChartContentsProbe`)**:
   - Inspect stream length, leading signature words, CFB nesting, and marker presence (`ChartOBJ`, `VtChart`, `VtDataGrid`, `VtChartTitle`) to emit deterministic, structured errors (`EMPTY_CONTENTS`, `CONTENTS_TOO_SHORT`, `UNSUPPORTED_CONTENTS_LAYOUT`) rather than panicking.
3. **`VtDataGrid` Binary Grid Scanner**:
   - Follow strict authority precedence when extracting tabular chart data:
     1. Explicit `VtObject` row and column dimensions establish the exact grid shape.
     2. Individual cell indices `(row, col)` place numeric `f64` values and string labels at authoritative coordinates (empty/absent numeric cells default cleanly to empty/`0.0` without aborting).
     3. Row and column header labels provide names only (never used to guess data grid dimensions).
   - Decode legacy strings cleanly across UTF-16LE and Korean CP949/EUC-KR byte streams.
4. **Series-Axis Orientation Resolution (`Rows` vs `Columns`)**:
   - Determine whether series run along grid rows or columns by inspecting explicit archive orientation metadata and echoed axis/legend labels, returning explicit provenance (`SeriesAxisEvidence` distinguishing authoritative structural evidence from default convention fallback).
5. **Bounded `VtChart 6` Presentation Archive Reader**:
   - Follow explicit object references in the serialized archive with strict bounds, recursion, and class-version checks (fail closed on unknown archive versions so fallback rendering activates safely).
   - Extract presentation fidelity attributes:
     - Chart type code (column, bar, stacked/percent bar, line, pie, combo).
     - Explicit primary/secondary axis `[min, max, divisions]` vs `automatic_axes` flag.
     - Per-series color, fill, stroke width, secondary-axis assignment, legend text, and point-label position/formatting.
     - Chart extent and section layout rectangles (`backdrop`, `title_section`, `legend_section`, `plot_section`) with frame/fill/shadow flags.
     - Axis pens, major/minor gridline pens, tick length/style, percent basis, axis titles, and font descriptors (`family`, point `size`, `style`, `effects`, `color`) scaled accurately to document DPI.
     - Pie start angle (`start_degrees`) and sweep direction (`clockwise`).
6. **Renderer-Neutral OLE Chart IR**:
   - Expose a serializable JSON IR (`schema`, `version`, `chartType`, `title`, `categories`, `series`, `seriesAxis`, `seriesAxisEvidence`) for downstream inspection, CSV extraction (`hwp2x` query/MCP tools), and uniform lowering into `PaintOp`s / SVG fragments.

---

## 4. Security, Fuzzing & Edge-Case Checklist (WMF / EMF / EMF+ / Charts)

- [ ] **Negative counts & lengths in WMF**: `META_POLYGON`/`META_POLYLINE`/`META_POLYPOLYGON` with negative `i16` point counts and `META_TEXTOUT`/`META_EXTTEXTOUT` with negative string lengths MUST be rejected cleanly without underflow or panic.
- [ ] **Integer overflow in EMF/WMF extents**: Crafted `i32::MIN` / `i32::MAX` bounds (`rclBounds`, `rclFrame`, `RectL`) MUST use saturating/widened (`i64`/`f64`) arithmetic and reject zero or inverted degenerate dimensions safely.
- [ ] **Decompression & allocation bombs**: Cap DIB decoded pixel count (e.g., max 64 megapixels), RLE4/RLE8 decoded byte expansion, total metafile records, total polygon vertices, and nested EMF+ metafile recursion depth (max 16).
- [ ] **Object-table slot exhaustion & dangling handles**: `SelectObject` or `DeleteObject` referencing out-of-range or empty handle slots MUST be treated as safe no-ops; `Create*` MUST cap total object table size.
- [ ] **Unbalanced `SaveDC`/`RestoreDC` & `BeginPath`/`EndPath`**: Extra `RestoreDC` calls, zero `iRelative`, unclosed `BeginPath` at EOF, or `StrokePath` without an active frozen path MUST never panic or corrupt subsequent page rendering.
- [ ] **Malformed / truncated XML & NaN chart values**: OOXML charts with empty series, mismatched category/value counts, `NaN`/`Inf` numeric literals, zero-sum pie charts, negative values on logarithmic axes, or missing `c:ptCount` MUST render a clean empty/partial chart or return a structured error without panicking.
- [ ] **Legacy OLE archive fuzz resistance**: Random/truncated binary payloads passed to `ole_chart` MUST fail closed via bounded cursor reads (`checked_add`/`get`) with zero `unwrap()` panics and zero unbounded allocations.
- [ ] **Color & stroke leakage isolation**: Verify that `<c:dLbls><c:spPr><a:noFill/>` or `<c:marker><c:spPr><a:ln>` never overrides series fill/line properties, and that WMF/EMF clipping states reset cleanly at metafile boundaries without leaking onto surrounding document content.
