//! Clean-Room SVG 1.1 to Paint IR v2 Importer (`svg_import`).
//!
//! Parses embedded `.svg` XML directly into [`SceneLayerTree`] + [`ResourceArena`] with strict
//! security bounds (fail-closed XXE / `DOCTYPE` / `ENTITY` rejection, nesting depth, element
//! count, and `<use>` cycle guards).
//!
//! Supported SVG 1.1 features:
//! - Root `<svg>` viewport (`width`, `height`, CSS units, `viewBox`, `preserveAspectRatio`)
//! - `<defs>`: `<linearGradient>`, `<radialGradient>` (with `href` inheritance, `gradientUnits`,
//!   `gradientTransform`, `spreadMethod`), `<clipPath>`, `<symbol>`, and `<use>`
//! - Transforms: `matrix`, `translate`, `scale`, `rotate(a [cx cy])`, `skewX`, `skewY`
//! - All 20 `<path d="...">` commands (`M/m/L/l/H/h/V/v/C/c/S/s/Q/q/T/t/A/a/Z/z`) including
//!   exact W3C SVG 1.1 F.6.5/F.6.6 elliptical-arc to cubic Bezier conversion
//! - Basic shapes & text: `<rect>`, `<circle>`, `<ellipse>`, `<line>`, `<polyline>`, `<polygon>`,
//!   `<text>` / `<tspan>`, `<g>`
//! - Inline CSS `style="..."` and presentation attributes with SVG inheritance
//!
//! Clean-room implementation from public W3C SVG 1.1 Second Edition specifications.
//! 100% safe Rust and WASM-compatible.

use crate::error::{Hwp2xError, Result};
use crate::paint::{
    BlendMode, ClipShape, FillRule, GradientStop, GroupMetadata, LayerNode, LineCap, LineJoin,
    PaintBrush, PaintColor, PaintCommand, PaintPlane, ResourceArena, SceneLayerTree, SemanticRole,
    SpreadMode, StrokeStyle, TextDecorations, Transform2D, VectorPath,
};
use crate::units::RectPx;
use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};
use std::collections::{BTreeMap, BTreeSet};
use std::f64::consts::{FRAC_PI_2, PI, TAU};

/// Default maximum SVG byte length (16 MiB).
pub const MAX_SVG_BYTES: usize = 16 * 1024 * 1024;
/// Default maximum XML / scene nesting depth (aligned with `paint::validate::MAX_LAYER_NESTING_DEPTH`).
pub const MAX_SVG_DEPTH: usize = 48;
/// Default maximum total SVG elements parsed per document.
pub const MAX_SVG_ELEMENTS: usize = 50_000;
/// Default maximum `<use>` expansion recursion depth.
pub const MAX_USE_DEPTH: usize = 16;
/// Maximum verbs emitted per single `<path>`.
pub const MAX_SVG_PATH_VERBS: usize = 131_072;

/// Security and sizing options for SVG import.
#[derive(Debug, Clone, Copy)]
pub struct SvgImportOptions {
    pub max_bytes: usize,
    pub max_depth: usize,
    pub max_elements: usize,
    pub max_use_depth: usize,
    pub default_width_px: f64,
    pub default_height_px: f64,
}

impl Default for SvgImportOptions {
    fn default() -> Self {
        Self {
            max_bytes: MAX_SVG_BYTES,
            max_depth: MAX_SVG_DEPTH,
            max_elements: MAX_SVG_ELEMENTS,
            max_use_depth: MAX_USE_DEPTH,
            default_width_px: 300.0,
            default_height_px: 150.0,
        }
    }
}

/// Output of importing an SVG 1.1 document into Paint IR v2.
#[derive(Debug, Clone)]
pub struct SvgImportResult {
    pub tree: SceneLayerTree,
    pub resources: ResourceArena,
    pub width_px: f64,
    pub height_px: f64,
    pub view_box: Option<RectPx>,
    pub element_count: usize,
}

/// Import an SVG 1.1 document string into Paint IR v2 with default security bounds.
pub fn import_svg_str(svg: &str) -> Result<SvgImportResult> {
    import_svg_with_options(svg, &SvgImportOptions::default())
}

/// Import UTF-8 SVG 1.1 bytes into Paint IR v2 with default security bounds.
pub fn import_svg_bytes(bytes: &[u8]) -> Result<SvgImportResult> {
    if bytes.len() > MAX_SVG_BYTES {
        return Err(Hwp2xError::InvalidFormat(format!(
            "SVG input exceeds maximum size of {MAX_SVG_BYTES} bytes"
        )));
    }
    let text = std::str::from_utf8(bytes)
        .map_err(|e| Hwp2xError::InvalidFormat(format!("SVG is not valid UTF-8: {e}")))?;
    import_svg_str(text)
}

/// Import an SVG 1.1 document string with caller-specified security bounds.
pub fn import_svg_with_options(svg: &str, opts: &SvgImportOptions) -> Result<SvgImportResult> {
    if svg.len() > opts.max_bytes {
        return Err(Hwp2xError::InvalidFormat(format!(
            "SVG input exceeds limit of {} bytes",
            opts.max_bytes
        )));
    }
    reject_xxe_declarations(svg)?;

    let dom = parse_svg_dom(svg, opts)?;
    let root_idx = dom.root.ok_or_else(|| {
        Hwp2xError::InvalidFormat("SVG document has no root <svg> element".into())
    })?;
    let root = &dom.nodes[root_idx];
    if root.tag != "svg" {
        return Err(Hwp2xError::InvalidFormat(format!(
            "Expected root <svg> element, found <{}>",
            root.tag
        )));
    }

    let view_box = root.attr("viewBox").and_then(parse_view_box);
    let raw_w = root
        .attr("width")
        .and_then(|v| parse_svg_length(v, view_box.map_or(opts.default_width_px, |vb| vb.width)));
    let raw_h = root
        .attr("height")
        .and_then(|v| parse_svg_length(v, view_box.map_or(opts.default_height_px, |vb| vb.height)));

    let (width_px, height_px) = match (raw_w, raw_h, view_box) {
        (Some(w), Some(h), _) if w > 0.0 && h > 0.0 => (w, h),
        (Some(w), None, Some(vb)) if w > 0.0 && vb.width > 0.0 => (w, w * (vb.height / vb.width)),
        (None, Some(h), Some(vb)) if h > 0.0 && vb.height > 0.0 => (h * (vb.width / vb.height), h),
        (_, _, Some(vb)) if vb.width > 0.0 && vb.height > 0.0 => (vb.width, vb.height),
        (Some(w), _, _) if w > 0.0 => (w, opts.default_height_px),
        (_, Some(h), _) if h > 0.0 => (opts.default_width_px, h),
        _ => (opts.default_width_px, opts.default_height_px),
    };

    let viewbox_xform = view_box.and_then(|vb| {
        compute_viewbox_transform(
            vb,
            width_px,
            height_px,
            root.attr("preserveAspectRatio").unwrap_or("xMidYMid meet"),
        )
    });

    let mut ctx = LowerContext {
        dom: &dom,
        opts,
        resources: ResourceArena::new(),
        emitted_elements: 0,
        active_use_ids: BTreeSet::new(),
    };

    let root_style = SvgStyle::root_default().inherit_from_node(root);
    let mut root_children = Vec::new();
    for &child_idx in &root.children {
        if let Some(node) = ctx.lower_node(child_idx, &root_style, 0)? {
            root_children.push(node);
        }
    }

    let mut tree = SceneLayerTree::new(0, width_px, height_px);
    if !root_children.is_empty() {
        let root_node = if let Some(xf) = viewbox_xform
            && !xf.is_identity()
        {
            LayerNode::Group {
                transform: Some(xf),
                clip: Some(ClipShape::Rect(RectPx {
                    x: 0.0,
                    y: 0.0,
                    width: width_px,
                    height: height_px,
                })),
                opacity: 1.0,
                blend_mode: BlendMode::Normal,
                isolation: false,
                metadata: Some(GroupMetadata {
                    role: Some(SemanticRole::Shape),
                    id: root.attr("id").map(ToString::to_string),
                    label: Some("svg-root".to_string()),
                    z_order: 0,
                    editor_only: false,
                }),
                children: root_children,
            }
        } else {
            LayerNode::Group {
                transform: None,
                clip: None,
                opacity: 1.0,
                blend_mode: BlendMode::Normal,
                isolation: false,
                metadata: Some(GroupMetadata {
                    role: Some(SemanticRole::Shape),
                    id: root.attr("id").map(ToString::to_string),
                    label: Some("svg-root".to_string()),
                    z_order: 0,
                    editor_only: false,
                }),
                children: root_children,
            }
        };
        tree.push_node(PaintPlane::FlowContent, root_node);
    }

    Ok(SvgImportResult {
        tree,
        resources: ctx.resources,
        width_px,
        height_px,
        view_box,
        element_count: dom.nodes.len(),
    })
}

/// Fail-closed scan rejecting XML `<!DOCTYPE` and `<!ENTITY` declarations (XXE / Billion Laughs guard).
fn reject_xxe_declarations(svg: &str) -> Result<()> {
    let bytes = svg.as_bytes();
    let mut i = 0usize;
    while i + 2 < bytes.len() {
        if bytes[i] == b'<' && bytes[i + 1] == b'!' {
            let tail = &bytes[i + 2..];
            if starts_with_ignore_ascii_case(tail, b"DOCTYPE") {
                return Err(Hwp2xError::InvalidFormat(
                    "SVG DOCTYPE declarations are rejected for XXE safety".to_string(),
                ));
            }
            if starts_with_ignore_ascii_case(tail, b"ENTITY") {
                return Err(Hwp2xError::InvalidFormat(
                    "SVG ENTITY declarations are rejected for XXE safety".to_string(),
                ));
            }
        }
        i += 1;
    }
    Ok(())
}

fn starts_with_ignore_ascii_case(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.len() >= needle.len() && haystack[..needle.len()].eq_ignore_ascii_case(needle)
}

// ================================================================================================
// Lightweight XML DOM
// ================================================================================================

#[derive(Debug, Clone)]
struct SvgDomNode {
    tag: String,
    attrs: BTreeMap<String, String>,
    inline_style: BTreeMap<String, String>,
    text: String,
    children: Vec<usize>,
}

impl SvgDomNode {
    fn attr(&self, key: &str) -> Option<&str> {
        self.attrs.get(key).map(String::as_str)
    }

    /// Look up a CSS/presentation property where inline `style="..."` overrides XML attributes.
    fn prop(&self, key: &str) -> Option<&str> {
        if let Some(v) = self.inline_style.get(key) {
            return Some(v.as_str());
        }
        self.attrs.get(key).map(String::as_str)
    }

    fn href(&self) -> Option<&str> {
        self.attr("href").or_else(|| self.attr("xlink:href"))
    }
}

struct SvgDom {
    nodes: Vec<SvgDomNode>,
    root: Option<usize>,
    by_id: BTreeMap<String, usize>,
}

fn parse_svg_dom(svg: &str, opts: &SvgImportOptions) -> Result<SvgDom> {
    let mut reader = Reader::from_str(svg);
    reader.config_mut().trim_text(false);

    let mut dom = SvgDom {
        nodes: Vec::new(),
        root: None,
        by_id: BTreeMap::new(),
    };
    let mut stack: Vec<usize> = Vec::new();
    let mut buf = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::DocType(_)) => {
                return Err(Hwp2xError::InvalidFormat(
                    "SVG DOCTYPE declaration rejected (XXE guard)".to_string(),
                ));
            }
            Ok(Event::Start(e)) => {
                let idx = push_dom_element(&mut dom, &stack, &e, opts)?;
                if let Some(&parent) = stack.last() {
                    dom.nodes[parent].children.push(idx);
                } else if dom.root.is_none() {
                    dom.root = Some(idx);
                }
                stack.push(idx);
            }
            Ok(Event::Empty(e)) => {
                let idx = push_dom_element(&mut dom, &stack, &e, opts)?;
                if let Some(&parent) = stack.last() {
                    dom.nodes[parent].children.push(idx);
                } else if dom.root.is_none() {
                    dom.root = Some(idx);
                }
            }
            Ok(Event::End(_)) => {
                let _ = stack.pop();
            }
            Ok(Event::Text(e)) => {
                if let Some(&cur) = stack.last() {
                    let decoded = e.unescape().map_err(|err| {
                        Hwp2xError::InvalidFormat(format!("SVG text escape: {err}"))
                    })?;
                    dom.nodes[cur].text.push_str(&decoded);
                }
            }
            Ok(Event::CData(e)) => {
                if let Some(&cur) = stack.last() {
                    let txt = String::from_utf8_lossy(e.as_ref());
                    dom.nodes[cur].text.push_str(&txt);
                }
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(e) => {
                return Err(Hwp2xError::InvalidFormat(format!("Malformed SVG XML: {e}")));
            }
        }
        buf.clear();
    }

    Ok(dom)
}

fn push_dom_element(
    dom: &mut SvgDom,
    stack: &[usize],
    e: &BytesStart<'_>,
    opts: &SvgImportOptions,
) -> Result<usize> {
    if stack.len() >= opts.max_depth {
        return Err(Hwp2xError::InvalidFormat(format!(
            "SVG nesting depth exceeds limit ({})",
            opts.max_depth
        )));
    }
    if dom.nodes.len() >= opts.max_elements {
        return Err(Hwp2xError::InvalidFormat(format!(
            "SVG element count exceeds limit ({})",
            opts.max_elements
        )));
    }

    let raw_tag = String::from_utf8_lossy(e.name().as_ref()).into_owned();
    let tag = strip_ns_prefix(&raw_tag).to_string();

    let mut attrs = BTreeMap::new();
    for attr_res in e.attributes() {
        let attr = attr_res
            .map_err(|err| Hwp2xError::InvalidFormat(format!("SVG attribute error: {err}")))?;
        let raw_key = String::from_utf8_lossy(attr.key.as_ref()).into_owned();
        let val = attr
            .unescape_value()
            .map_err(|err| Hwp2xError::InvalidFormat(format!("SVG attr value error: {err}")))?
            .into_owned();
        // Keep `xlink:href` accessible both directly and via normalized key.
        let norm_key = if raw_key.ends_with(":href") {
            "href".to_string()
        } else {
            raw_key
        };
        attrs.insert(norm_key, val);
    }

    let inline_style = attrs
        .get("style")
        .map(|s| parse_inline_css_style(s))
        .unwrap_or_default();

    let idx = dom.nodes.len();
    if let Some(id) = attrs.get("id")
        && !id.is_empty()
    {
        dom.by_id.entry(id.clone()).or_insert(idx);
    }

    dom.nodes.push(SvgDomNode {
        tag,
        attrs,
        inline_style,
        text: String::new(),
        children: Vec::new(),
    });
    Ok(idx)
}

fn strip_ns_prefix(name: &str) -> &str {
    name.rsplit_once(':').map_or(name, |(_, local)| local)
}

fn parse_inline_css_style(style: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for decl in style.split(';') {
        let Some((k, v)) = decl.split_once(':') else {
            continue;
        };
        let key = k.trim().to_ascii_lowercase();
        let val = v.trim();
        let val = val.strip_suffix("!important").unwrap_or(val).trim();
        if !key.is_empty() && !val.is_empty() {
            map.insert(key, val.to_string());
        }
    }
    map
}

// ================================================================================================
// Paint / Style State & CSS Presentation Inheritance
// ================================================================================================

#[derive(Debug, Clone)]
enum PaintRef {
    None,
    Color(PaintColor),
    CurrentColor,
    Url {
        id: String,
        fallback: Option<PaintColor>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TextAnchor {
    Start,
    Middle,
    End,
}

#[derive(Debug, Clone)]
struct SvgStyle {
    color: PaintColor,
    fill: PaintRef,
    fill_opacity: f64,
    fill_rule: FillRule,
    stroke: PaintRef,
    stroke_opacity: f64,
    stroke_width: f64,
    stroke_linecap: LineCap,
    stroke_linejoin: LineJoin,
    stroke_miterlimit: f64,
    stroke_dasharray: Vec<f64>,
    stroke_dashoffset: f64,
    font_family: String,
    font_size: f64,
    bold: bool,
    italic: bool,
    text_anchor: TextAnchor,
    visible: bool,
}

impl SvgStyle {
    fn root_default() -> Self {
        Self {
            color: PaintColor::BLACK,
            fill: PaintRef::Color(PaintColor::BLACK),
            fill_opacity: 1.0,
            fill_rule: FillRule::NonZero,
            stroke: PaintRef::None,
            stroke_opacity: 1.0,
            stroke_width: 1.0,
            stroke_linecap: LineCap::Butt,
            stroke_linejoin: LineJoin::Miter,
            stroke_miterlimit: 4.0,
            stroke_dasharray: Vec::new(),
            stroke_dashoffset: 0.0,
            font_family: "sans-serif".to_string(),
            font_size: 16.0,
            bold: false,
            italic: false,
            text_anchor: TextAnchor::Start,
            visible: true,
        }
    }

    fn inherit_from_node(&self, node: &SvgDomNode) -> Self {
        let mut st = self.clone();

        if let Some(v) = node.prop("color")
            && v != "inherit"
            && let Some(c) = parse_svg_color(v, st.color)
        {
            st.color = c;
        }
        if let Some(v) = node.prop("fill")
            && v != "inherit"
            && let Some(p) = parse_paint_ref(v, st.color)
        {
            st.fill = p;
        }
        if let Some(v) = node.prop("fill-opacity")
            && v != "inherit"
            && let Some(a) = parse_opacity_value(v)
        {
            st.fill_opacity = a;
        }
        if let Some(v) = node.prop("fill-rule") {
            match v.trim().to_ascii_lowercase().as_str() {
                "evenodd" => st.fill_rule = FillRule::EvenOdd,
                "nonzero" => st.fill_rule = FillRule::NonZero,
                _ => {}
            }
        }
        if let Some(v) = node.prop("stroke")
            && v != "inherit"
            && let Some(p) = parse_paint_ref(v, st.color)
        {
            st.stroke = p;
        }
        if let Some(v) = node.prop("stroke-opacity")
            && v != "inherit"
            && let Some(a) = parse_opacity_value(v)
        {
            st.stroke_opacity = a;
        }
        if let Some(v) = node.prop("stroke-width")
            && v != "inherit"
            && let Some(w) = parse_svg_length(v, 100.0)
            && w >= 0.0
        {
            st.stroke_width = w;
        }
        if let Some(v) = node.prop("stroke-linecap") {
            match v.trim().to_ascii_lowercase().as_str() {
                "round" => st.stroke_linecap = LineCap::Round,
                "square" => st.stroke_linecap = LineCap::Square,
                "butt" => st.stroke_linecap = LineCap::Butt,
                _ => {}
            }
        }
        if let Some(v) = node.prop("stroke-linejoin") {
            match v.trim().to_ascii_lowercase().as_str() {
                "round" => st.stroke_linejoin = LineJoin::Round,
                "bevel" => st.stroke_linejoin = LineJoin::Bevel,
                "miter" => st.stroke_linejoin = LineJoin::Miter,
                _ => {}
            }
        }
        if let Some(v) = node.prop("stroke-miterlimit")
            && let Ok(m) = v.trim().parse::<f64>()
            && m.is_finite()
            && m >= 1.0
        {
            st.stroke_miterlimit = m;
        }
        if let Some(v) = node.prop("stroke-dasharray") {
            let trimmed = v.trim();
            if trimmed.eq_ignore_ascii_case("none") {
                st.stroke_dasharray.clear();
            } else if !trimmed.eq_ignore_ascii_case("inherit") {
                let dashes: Vec<f64> = parse_number_list(trimmed)
                    .into_iter()
                    .filter(|d| *d >= 0.0)
                    .collect();
                if !dashes.is_empty() {
                    st.stroke_dasharray = dashes;
                }
            }
        }
        if let Some(v) = node.prop("stroke-dashoffset")
            && let Some(off) = parse_svg_length(v, 100.0)
        {
            st.stroke_dashoffset = off;
        }
        if let Some(v) = node.prop("font-family")
            && !v.eq_ignore_ascii_case("inherit")
        {
            let primary = v
                .split(',')
                .next()
                .unwrap_or(v)
                .trim()
                .trim_matches(|c| c == '"' || c == '\'');
            if !primary.is_empty() {
                st.font_family = primary.to_string();
            }
        }
        if let Some(v) = node.prop("font-size")
            && !v.eq_ignore_ascii_case("inherit")
            && let Some(sz) = parse_svg_length(v, st.font_size)
            && sz > 0.0
        {
            st.font_size = sz;
        }
        if let Some(v) = node.prop("font-weight") {
            let lower = v.trim().to_ascii_lowercase();
            if lower == "bold" || lower == "bolder" {
                st.bold = true;
            } else if lower == "normal" || lower == "lighter" {
                st.bold = false;
            } else if let Ok(w) = lower.parse::<u32>() {
                st.bold = w >= 600;
            }
        }
        if let Some(v) = node.prop("font-style") {
            let lower = v.trim().to_ascii_lowercase();
            if lower == "italic" || lower == "oblique" {
                st.italic = true;
            } else if lower == "normal" {
                st.italic = false;
            }
        }
        if let Some(v) = node.prop("text-anchor") {
            match v.trim().to_ascii_lowercase().as_str() {
                "middle" => st.text_anchor = TextAnchor::Middle,
                "end" => st.text_anchor = TextAnchor::End,
                "start" => st.text_anchor = TextAnchor::Start,
                _ => {}
            }
        }
        if let Some(v) = node.prop("visibility") {
            match v.trim().to_ascii_lowercase().as_str() {
                "hidden" | "collapse" => st.visible = false,
                "visible" => st.visible = true,
                _ => {}
            }
        }
        st
    }

    fn stroke_style(&self) -> StrokeStyle {
        StrokeStyle {
            width: self.stroke_width.max(0.0),
            dash_array: self.stroke_dasharray.clone(),
            dash_offset: self.stroke_dashoffset,
            cap: self.stroke_linecap,
            join: self.stroke_linejoin,
            miter_limit: self.stroke_miterlimit.max(1.0),
        }
    }
}

// ================================================================================================
// Lowering Context: SVG DOM -> Paint IR v2 SceneLayerTree + ResourceArena
// ================================================================================================

struct LowerContext<'a> {
    dom: &'a SvgDom,
    opts: &'a SvgImportOptions,
    resources: ResourceArena,
    emitted_elements: usize,
    active_use_ids: BTreeSet<String>,
}

impl<'a> LowerContext<'a> {
    fn lower_node(
        &mut self,
        node_idx: usize,
        parent_style: &SvgStyle,
        depth: usize,
    ) -> Result<Option<LayerNode>> {
        if depth >= self.opts.max_depth {
            return Err(Hwp2xError::InvalidFormat(format!(
                "SVG scene nesting depth exceeds limit ({})",
                self.opts.max_depth
            )));
        }
        self.emitted_elements += 1;
        if self.emitted_elements > self.opts.max_elements {
            return Err(Hwp2xError::InvalidFormat(format!(
                "SVG expanded element count exceeds limit ({})",
                self.opts.max_elements
            )));
        }

        let node = &self.dom.nodes[node_idx];
        // Non-rendered containers and metadata elements.
        if matches!(
            node.tag.as_str(),
            "defs"
                | "linearGradient"
                | "radialGradient"
                | "clipPath"
                | "symbol"
                | "title"
                | "desc"
                | "metadata"
                | "style"
                | "script"
                | "filter"
                | "mask"
                | "marker"
                | "pattern"
        ) {
            return Ok(None);
        }
        if node
            .prop("display")
            .is_some_and(|d| d.trim().eq_ignore_ascii_case("none"))
        {
            return Ok(None);
        }

        let style = parent_style.inherit_from_node(node);
        let transform = node
            .attr("transform")
            .map(parse_svg_transform)
            .transpose()?
            .filter(|m| !m.is_identity());
        let opacity = node
            .prop("opacity")
            .and_then(parse_opacity_value)
            .unwrap_or(1.0) as f32;
        let blend_mode = node
            .prop("mix-blend-mode")
            .and_then(parse_blend_mode)
            .unwrap_or(BlendMode::Normal);
        let clip_ref = node.prop("clip-path").and_then(extract_url_fragment);

        let inner = match node.tag.as_str() {
            "g" | "a" | "svg" => {
                let mut children = Vec::new();
                for &child_idx in &node.children {
                    if let Some(child) = self.lower_node(child_idx, &style, depth + 1)? {
                        children.push(child);
                    }
                }
                if children.is_empty() {
                    return Ok(None);
                }
                let clip_shape = clip_ref
                    .as_deref()
                    .and_then(|id| self.resolve_clip_path(id, None));
                return Ok(Some(wrap_group_attrs(
                    children,
                    transform,
                    clip_shape,
                    opacity,
                    blend_mode,
                    node.attr("id").map(ToString::to_string),
                )));
            }
            "use" => {
                return self.lower_use(
                    node,
                    &style,
                    transform,
                    clip_ref.as_deref(),
                    opacity,
                    blend_mode,
                    depth,
                );
            }
            "rect" => self.lower_rect(node, &style),
            "circle" => self.lower_circle(node, &style),
            "ellipse" => self.lower_ellipse(node, &style),
            "line" => self.lower_line(node, &style),
            "polyline" => self.lower_poly(node, &style, false),
            "polygon" => self.lower_poly(node, &style, true),
            "path" => self.lower_path(node, &style)?,
            "text" => self.lower_text(node_idx, &style),
            _ => return Ok(None),
        };

        let Some((cmds, shape_bbox)) = inner else {
            return Ok(None);
        };
        if cmds.is_empty() {
            return Ok(None);
        }

        let clip_shape = clip_ref
            .as_deref()
            .and_then(|id| self.resolve_clip_path(id, shape_bbox));
        let leaf = LayerNode::leaf(cmds);

        let needs_group = transform.is_some()
            || clip_shape.is_some()
            || (opacity - 1.0).abs() > 1e-6
            || blend_mode != BlendMode::Normal;
        if needs_group {
            Ok(Some(wrap_group_attrs(
                vec![leaf],
                transform,
                clip_shape,
                opacity,
                blend_mode,
                node.attr("id").map(ToString::to_string),
            )))
        } else {
            Ok(Some(leaf))
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn lower_use(
        &mut self,
        node: &SvgDomNode,
        style: &SvgStyle,
        transform: Option<Transform2D>,
        clip_ref: Option<&str>,
        opacity: f32,
        blend_mode: BlendMode,
        depth: usize,
    ) -> Result<Option<LayerNode>> {
        if self.active_use_ids.len() >= self.opts.max_use_depth {
            return Err(Hwp2xError::InvalidFormat(format!(
                "SVG <use> recursion depth exceeds limit ({})",
                self.opts.max_use_depth
            )));
        }
        let Some(href) = node.href() else {
            return Ok(None);
        };
        let target_id = href.trim().trim_start_matches('#');
        if target_id.is_empty() || self.active_use_ids.contains(target_id) {
            return Ok(None);
        }
        let Some(&target_idx) = self.dom.by_id.get(target_id) else {
            return Ok(None);
        };

        let ux = node
            .attr("x")
            .and_then(|v| parse_svg_length(v, 100.0))
            .unwrap_or(0.0);
        let uy = node
            .attr("y")
            .and_then(|v| parse_svg_length(v, 100.0))
            .unwrap_or(0.0);

        let mut combined_xf = transform.unwrap_or_else(Transform2D::identity);
        if ux.abs() > 1e-12 || uy.abs() > 1e-12 {
            combined_xf = combined_xf.compose(&Transform2D::translate(ux, uy));
        }

        self.active_use_ids.insert(target_id.to_string());
        let target_node = &self.dom.nodes[target_idx];
        let children = if target_node.tag == "symbol" {
            // Handle `<symbol viewBox="...">` scaled to `<use width height>`.
            let sym_vb = target_node.attr("viewBox").and_then(parse_view_box);
            let use_w = node.attr("width").and_then(|v| parse_svg_length(v, 100.0));
            let use_h = node.attr("height").and_then(|v| parse_svg_length(v, 100.0));
            if let (Some(vb), Some(w), Some(h)) = (sym_vb, use_w, use_h)
                && let Some(vb_xf) = compute_viewbox_transform(
                    vb,
                    w,
                    h,
                    target_node
                        .attr("preserveAspectRatio")
                        .unwrap_or("xMidYMid meet"),
                )
            {
                combined_xf = combined_xf.compose(&vb_xf);
            }
            let sym_style = style.inherit_from_node(target_node);
            let mut kids = Vec::new();
            for &c_idx in &target_node.children {
                if let Some(c) = self.lower_node(c_idx, &sym_style, depth + 1)? {
                    kids.push(c);
                }
            }
            kids
        } else {
            match self.lower_node(target_idx, style, depth + 1)? {
                Some(n) => vec![n],
                None => Vec::new(),
            }
        };
        self.active_use_ids.remove(target_id);

        if children.is_empty() {
            return Ok(None);
        }
        let clip_shape = clip_ref.and_then(|id| self.resolve_clip_path(id, None));
        let xf = (!combined_xf.is_identity()).then_some(combined_xf);
        Ok(Some(wrap_group_attrs(
            children,
            xf,
            clip_shape,
            opacity,
            blend_mode,
            node.attr("id").map(ToString::to_string),
        )))
    }

    fn lower_rect(
        &mut self,
        node: &SvgDomNode,
        style: &SvgStyle,
    ) -> Option<(Vec<PaintCommand>, Option<RectPx>)> {
        if !style.visible {
            return None;
        }
        let x = node
            .attr("x")
            .and_then(|v| parse_svg_length(v, 100.0))
            .unwrap_or(0.0);
        let y = node
            .attr("y")
            .and_then(|v| parse_svg_length(v, 100.0))
            .unwrap_or(0.0);
        let w = node
            .attr("width")
            .and_then(|v| parse_svg_length(v, 100.0))
            .unwrap_or(0.0);
        let h = node
            .attr("height")
            .and_then(|v| parse_svg_length(v, 100.0))
            .unwrap_or(0.0);
        if w <= 0.0 || h <= 0.0 || !x.is_finite() || !y.is_finite() {
            return None;
        }
        let rx_raw = node.attr("rx").and_then(|v| parse_svg_length(v, w));
        let ry_raw = node.attr("ry").and_then(|v| parse_svg_length(v, h));
        let (rx, ry) = match (rx_raw, ry_raw) {
            (Some(a), Some(b)) => (a.max(0.0).min(w * 0.5), b.max(0.0).min(h * 0.5)),
            (Some(a), None) => (a.max(0.0).min(w * 0.5), a.max(0.0).min(h * 0.5)),
            (None, Some(b)) => (b.max(0.0).min(w * 0.5), b.max(0.0).min(h * 0.5)),
            (None, None) => (0.0, 0.0),
        };
        let rect = RectPx {
            x,
            y,
            width: w,
            height: h,
        };
        let mut cmds = Vec::new();
        if rx > 1e-9 && ry > 1e-9 {
            let path = VectorPath::from_rounded_rect(x, y, w, h, rx, ry);
            self.emit_path_paint(&path, Some(rect), style, &mut cmds);
        } else {
            if let Some(brush) =
                self.resolve_brush(&style.fill, style.fill_opacity, style.color, Some(rect))
            {
                cmds.push(PaintCommand::FillRect { rect, brush });
            }
            if let Some(stroke_color) =
                self.resolve_stroke_color(&style.stroke, style.stroke_opacity, style.color)
                && style.stroke_width > 0.0
            {
                cmds.push(PaintCommand::StrokeRect {
                    rect,
                    stroke: style.stroke_style(),
                    color: stroke_color,
                });
            }
        }
        Some((cmds, Some(rect)))
    }

    fn lower_circle(
        &mut self,
        node: &SvgDomNode,
        style: &SvgStyle,
    ) -> Option<(Vec<PaintCommand>, Option<RectPx>)> {
        if !style.visible {
            return None;
        }
        let cx = node
            .attr("cx")
            .and_then(|v| parse_svg_length(v, 100.0))
            .unwrap_or(0.0);
        let cy = node
            .attr("cy")
            .and_then(|v| parse_svg_length(v, 100.0))
            .unwrap_or(0.0);
        let r = node
            .attr("r")
            .and_then(|v| parse_svg_length(v, 100.0))
            .unwrap_or(0.0);
        if r <= 0.0 || !cx.is_finite() || !cy.is_finite() {
            return None;
        }
        self.emit_ellipse_primitive(cx, cy, r, r, style)
    }

    fn lower_ellipse(
        &mut self,
        node: &SvgDomNode,
        style: &SvgStyle,
    ) -> Option<(Vec<PaintCommand>, Option<RectPx>)> {
        if !style.visible {
            return None;
        }
        let cx = node
            .attr("cx")
            .and_then(|v| parse_svg_length(v, 100.0))
            .unwrap_or(0.0);
        let cy = node
            .attr("cy")
            .and_then(|v| parse_svg_length(v, 100.0))
            .unwrap_or(0.0);
        let rx = node
            .attr("rx")
            .and_then(|v| parse_svg_length(v, 100.0))
            .unwrap_or(0.0);
        let ry = node
            .attr("ry")
            .and_then(|v| parse_svg_length(v, 100.0))
            .unwrap_or(0.0);
        if rx <= 0.0 || ry <= 0.0 || !cx.is_finite() || !cy.is_finite() {
            return None;
        }
        self.emit_ellipse_primitive(cx, cy, rx, ry, style)
    }

    fn emit_ellipse_primitive(
        &mut self,
        cx: f64,
        cy: f64,
        rx: f64,
        ry: f64,
        style: &SvgStyle,
    ) -> Option<(Vec<PaintCommand>, Option<RectPx>)> {
        let bbox = RectPx {
            x: cx - rx,
            y: cy - ry,
            width: rx * 2.0,
            height: ry * 2.0,
        };
        let fill = self.resolve_brush(&style.fill, style.fill_opacity, style.color, Some(bbox));
        let stroke = if style.stroke_width > 0.0 {
            self.resolve_stroke_color(&style.stroke, style.stroke_opacity, style.color)
                .map(|c| (style.stroke_style(), c))
        } else {
            None
        };
        if fill.is_none() && stroke.is_none() {
            return None;
        }
        Some((
            vec![PaintCommand::DrawEllipse {
                cx,
                cy,
                rx,
                ry,
                fill,
                stroke,
            }],
            Some(bbox),
        ))
    }

    fn lower_line(
        &mut self,
        node: &SvgDomNode,
        style: &SvgStyle,
    ) -> Option<(Vec<PaintCommand>, Option<RectPx>)> {
        if !style.visible || style.stroke_width <= 0.0 {
            return None;
        }
        let x1 = node
            .attr("x1")
            .and_then(|v| parse_svg_length(v, 100.0))
            .unwrap_or(0.0);
        let y1 = node
            .attr("y1")
            .and_then(|v| parse_svg_length(v, 100.0))
            .unwrap_or(0.0);
        let x2 = node
            .attr("x2")
            .and_then(|v| parse_svg_length(v, 100.0))
            .unwrap_or(0.0);
        let y2 = node
            .attr("y2")
            .and_then(|v| parse_svg_length(v, 100.0))
            .unwrap_or(0.0);
        let color = self.resolve_stroke_color(&style.stroke, style.stroke_opacity, style.color)?;
        let bbox = RectPx {
            x: x1.min(x2),
            y: y1.min(y2),
            width: (x2 - x1).abs(),
            height: (y2 - y1).abs(),
        };
        Some((
            vec![PaintCommand::StrokeLine {
                x1,
                y1,
                x2,
                y2,
                stroke: style.stroke_style(),
                color,
                border_style: crate::paint::BorderLineStyle::Solid,
            }],
            Some(bbox),
        ))
    }

    fn lower_poly(
        &mut self,
        node: &SvgDomNode,
        style: &SvgStyle,
        closed: bool,
    ) -> Option<(Vec<PaintCommand>, Option<RectPx>)> {
        if !style.visible {
            return None;
        }
        let pts_str = node.attr("points")?;
        let nums = parse_number_list(pts_str);
        let points: Vec<(f64, f64)> = nums
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| (c[0], c[1]))
            .collect();
        if points.len() < 2 {
            return None;
        }
        let path = VectorPath::from_polygon(&points, closed);
        let bbox = path.bounding_box();
        let mut cmds = Vec::new();
        self.emit_path_paint(&path, bbox, style, &mut cmds);
        Some((cmds, bbox))
    }

    fn lower_path(
        &mut self,
        node: &SvgDomNode,
        style: &SvgStyle,
    ) -> Result<Option<(Vec<PaintCommand>, Option<RectPx>)>> {
        if !style.visible {
            return Ok(None);
        }
        let Some(d) = node.attr("d") else {
            return Ok(None);
        };
        let path = parse_svg_path_d(d)?;
        if path.is_empty() {
            return Ok(None);
        }
        let bbox = path.bounding_box();
        let mut cmds = Vec::new();
        self.emit_path_paint(&path, bbox, style, &mut cmds);
        Ok(Some((cmds, bbox)))
    }

    fn lower_text(
        &mut self,
        node_idx: usize,
        style: &SvgStyle,
    ) -> Option<(Vec<PaintCommand>, Option<RectPx>)> {
        if !style.visible {
            return None;
        }
        let node = &self.dom.nodes[node_idx];
        let mut collected = String::new();
        self.collect_text_content(node_idx, &mut collected);
        let text = normalize_svg_whitespace(&collected);
        if text.is_empty() {
            return None;
        }
        let mut x = node
            .attr("x")
            .and_then(|v| parse_number_list(v).into_iter().next())
            .unwrap_or(0.0);
        let y = node
            .attr("y")
            .and_then(|v| parse_number_list(v).into_iter().next())
            .unwrap_or(0.0);
        let dx = node
            .attr("dx")
            .and_then(|v| parse_number_list(v).into_iter().next())
            .unwrap_or(0.0);
        let dy = node
            .attr("dy")
            .and_then(|v| parse_number_list(v).into_iter().next())
            .unwrap_or(0.0);
        x += dx;
        let baseline_y = y + dy;

        let approx_width = (text.chars().count() as f64) * style.font_size * 0.6;
        match style.text_anchor {
            TextAnchor::Start => {}
            TextAnchor::Middle => x -= approx_width * 0.5,
            TextAnchor::End => x -= approx_width,
        }

        let color = self.resolve_solid_color(&style.fill, style.fill_opacity, style.color)?;
        let bbox = RectPx {
            x,
            y: baseline_y - style.font_size,
            width: approx_width,
            height: style.font_size * 1.2,
        };
        Some((
            vec![PaintCommand::DrawText {
                x,
                y: baseline_y,
                text,
                font_family: style.font_family.clone(),
                font_resource_id: None,
                font_size_px: style.font_size,
                bold: style.bold,
                italic: style.italic,
                color,
                width_px: approx_width,
                ratio_percent: 100,
                spacing_percent: 0,
                decorations: Box::new(TextDecorations::default()),
                source_id: None,
                editor_only: false,
            }],
            Some(bbox),
        ))
    }

    fn collect_text_content(&self, node_idx: usize, out: &mut String) {
        let node = &self.dom.nodes[node_idx];
        out.push_str(&node.text);
        for &child in &node.children {
            if matches!(self.dom.nodes[child].tag.as_str(), "tspan" | "a") {
                self.collect_text_content(child, out);
            }
        }
    }

    fn emit_path_paint(
        &mut self,
        path: &VectorPath,
        bbox: Option<RectPx>,
        style: &SvgStyle,
        cmds: &mut Vec<PaintCommand>,
    ) {
        if let Some(brush) = self.resolve_brush(&style.fill, style.fill_opacity, style.color, bbox)
        {
            cmds.push(PaintCommand::FillPath {
                path: path.clone(),
                fill_rule: style.fill_rule,
                brush,
            });
        }
        if style.stroke_width > 0.0
            && let Some(stroke_color) =
                self.resolve_stroke_color(&style.stroke, style.stroke_opacity, style.color)
        {
            cmds.push(PaintCommand::StrokePath {
                path: path.clone(),
                stroke: style.stroke_style(),
                color: stroke_color,
            });
        }
    }

    fn resolve_brush(
        &mut self,
        paint: &PaintRef,
        opacity: f64,
        current_color: PaintColor,
        bbox: Option<RectPx>,
    ) -> Option<PaintBrush> {
        match paint {
            PaintRef::None => None,
            PaintRef::Color(c) => Some(PaintBrush::Solid(apply_alpha(*c, opacity))),
            PaintRef::CurrentColor => Some(PaintBrush::Solid(apply_alpha(current_color, opacity))),
            PaintRef::Url { id, fallback } => {
                if let Some(brush) = self.resolve_gradient(id, opacity, bbox) {
                    let _ = self.resources.insert_gradient(brush.clone());
                    Some(brush)
                } else {
                    fallback.map(|c| PaintBrush::Solid(apply_alpha(c, opacity)))
                }
            }
        }
    }

    fn resolve_solid_color(
        &self,
        paint: &PaintRef,
        opacity: f64,
        current_color: PaintColor,
    ) -> Option<PaintColor> {
        match paint {
            PaintRef::None => None,
            PaintRef::Color(c) => Some(apply_alpha(*c, opacity)),
            PaintRef::CurrentColor => Some(apply_alpha(current_color, opacity)),
            PaintRef::Url { id, fallback } => {
                // Fall back to first gradient stop color if a gradient is referenced on stroke/text.
                if let Some(stops) = self.collect_gradient_stops(id, opacity, 0)
                    && let Some(first) = stops.first()
                {
                    return Some(first.color);
                }
                fallback.map(|c| apply_alpha(c, opacity))
            }
        }
    }

    fn resolve_stroke_color(
        &self,
        paint: &PaintRef,
        opacity: f64,
        current_color: PaintColor,
    ) -> Option<PaintColor> {
        self.resolve_solid_color(paint, opacity, current_color)
    }

    fn resolve_gradient(
        &self,
        id: &str,
        extra_opacity: f64,
        bbox: Option<RectPx>,
    ) -> Option<PaintBrush> {
        let &start_idx = self.dom.by_id.get(id)?;
        let node = &self.dom.nodes[start_idx];
        let is_linear = node.tag == "linearGradient";
        let is_radial = node.tag == "radialGradient";
        if !is_linear && !is_radial {
            return None;
        }

        // Walk `href` inheritance chain (child overrides parent).
        let mut chain = Vec::new();
        let mut visited = BTreeSet::new();
        let mut cur = Some(start_idx);
        while let Some(idx) = cur {
            if chain.len() >= 16 || !visited.insert(idx) {
                break;
            }
            chain.push(idx);
            cur = self.dom.nodes[idx]
                .href()
                .map(|h| h.trim().trim_start_matches('#'))
                .and_then(|ref_id| self.dom.by_id.get(ref_id).copied());
        }

        let find_attr = |key: &str| -> Option<&str> {
            for &idx in &chain {
                if let Some(v) = self.dom.nodes[idx].attr(key) {
                    return Some(v);
                }
            }
            None
        };

        let mut stops = Vec::new();
        for &idx in &chain {
            let candidate = parse_gradient_stops(&self.dom.nodes[idx], self.dom, extra_opacity);
            if !candidate.is_empty() {
                stops = candidate;
                break;
            }
        }
        if stops.is_empty() {
            return None;
        }

        let spread = match find_attr("spreadMethod")
            .unwrap_or("pad")
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "reflect" => SpreadMode::Reflect,
            "repeat" => SpreadMode::Repeat,
            _ => SpreadMode::Pad,
        };

        let user_space = find_attr("gradientUnits")
            .is_some_and(|u| u.trim().eq_ignore_ascii_case("userSpaceOnUse"));
        let grad_xf = find_attr("gradientTransform")
            .and_then(|t| parse_svg_transform(t).ok())
            .unwrap_or_else(Transform2D::identity);

        let bb = bbox.unwrap_or(RectPx {
            x: 0.0,
            y: 0.0,
            width: 1.0,
            height: 1.0,
        });
        let map_pt = |x: f64, y: f64| -> (f64, f64) {
            let (tx, ty) = grad_xf.transform_point(x, y);
            if user_space {
                (tx, ty)
            } else {
                (bb.x + tx * bb.width, bb.y + ty * bb.height)
            }
        };

        if is_linear {
            let x1 = parse_grad_coord(find_attr("x1"), 0.0, user_space);
            let y1 = parse_grad_coord(find_attr("y1"), 0.0, user_space);
            let x2 = parse_grad_coord(find_attr("x2"), 1.0, user_space);
            let y2 = parse_grad_coord(find_attr("y2"), 0.0, user_space);
            let (px0, py0) = map_pt(x1, y1);
            let (px1, py1) = map_pt(x2, y2);
            Some(PaintBrush::LinearGradient {
                x0: px0,
                y0: py0,
                x1: px1,
                y1: py1,
                stops,
                spread,
            })
        } else {
            let cx = parse_grad_coord(find_attr("cx"), 0.5, user_space);
            let cy = parse_grad_coord(find_attr("cy"), 0.5, user_space);
            let r = parse_grad_coord(find_attr("r"), 0.5, user_space).max(0.0);
            let fx = parse_grad_coord(find_attr("fx"), cx, user_space);
            let fy = parse_grad_coord(find_attr("fy"), cy, user_space);
            let (pcx, pcy) = map_pt(cx, cy);
            let (pfx, pfy) = map_pt(fx, fy);
            let scale_r = if user_space {
                let sx = grad_xf.a.hypot(grad_xf.b);
                let sy = grad_xf.c.hypot(grad_xf.d);
                r * 0.5 * (sx + sy)
            } else {
                r * 0.5 * (bb.width + bb.height)
            };
            Some(PaintBrush::RadialGradient {
                cx: pcx,
                cy: pcy,
                r: scale_r.max(0.0),
                fx: pfx,
                fy: pfy,
                stops,
                spread,
            })
        }
    }

    fn collect_gradient_stops(
        &self,
        id: &str,
        extra_opacity: f64,
        depth: usize,
    ) -> Option<Vec<GradientStop>> {
        if depth > 16 {
            return None;
        }
        let &idx = self.dom.by_id.get(id)?;
        let node = &self.dom.nodes[idx];
        let stops = parse_gradient_stops(node, self.dom, extra_opacity);
        if !stops.is_empty() {
            return Some(stops);
        }
        let ref_id = node.href()?.trim().trim_start_matches('#');
        self.collect_gradient_stops(ref_id, extra_opacity, depth + 1)
    }

    fn resolve_clip_path(&mut self, id: &str, bbox: Option<RectPx>) -> Option<ClipShape> {
        let &clip_idx = self.dom.by_id.get(id)?;
        let clip_node = &self.dom.nodes[clip_idx];
        if clip_node.tag != "clipPath" {
            return None;
        }
        let obj_bbox = clip_node
            .attr("clipPathUnits")
            .is_some_and(|u| u.trim().eq_ignore_ascii_case("objectBoundingBox"));
        let unit_xf = if obj_bbox && let Some(bb) = bbox {
            Transform2D {
                a: bb.width,
                b: 0.0,
                c: 0.0,
                d: bb.height,
                e: bb.x,
                f: bb.y,
            }
        } else {
            Transform2D::identity()
        };

        let mut combined = VectorPath::new();
        let mut single_rect: Option<RectPx> = None;
        let mut child_count = 0usize;

        for &child_idx in &clip_node.children {
            let child = &self.dom.nodes[child_idx];
            let child_xf = child
                .attr("transform")
                .and_then(|t| parse_svg_transform(t).ok())
                .unwrap_or_else(Transform2D::identity);
            let total_xf = unit_xf.compose(&child_xf);

            let maybe_path = match child.tag.as_str() {
                "rect" => {
                    let x = child
                        .attr("x")
                        .and_then(|v| parse_svg_length(v, 100.0))
                        .unwrap_or(0.0);
                    let y = child
                        .attr("y")
                        .and_then(|v| parse_svg_length(v, 100.0))
                        .unwrap_or(0.0);
                    let w = child
                        .attr("width")
                        .and_then(|v| parse_svg_length(v, 100.0))
                        .unwrap_or(0.0);
                    let h = child
                        .attr("height")
                        .and_then(|v| parse_svg_length(v, 100.0))
                        .unwrap_or(0.0);
                    if w > 0.0 && h > 0.0 {
                        let rx = child
                            .attr("rx")
                            .and_then(|v| parse_svg_length(v, w))
                            .unwrap_or(0.0);
                        let ry = child
                            .attr("ry")
                            .and_then(|v| parse_svg_length(v, h))
                            .unwrap_or(rx);
                        if rx <= 1e-9 && ry <= 1e-9 && total_xf.is_identity() && child_count == 0 {
                            single_rect = Some(RectPx {
                                x,
                                y,
                                width: w,
                                height: h,
                            });
                        }
                        if rx > 1e-9 && ry > 1e-9 {
                            Some(VectorPath::from_rounded_rect(x, y, w, h, rx, ry))
                        } else {
                            Some(VectorPath::from_rect(x, y, w, h))
                        }
                    } else {
                        None
                    }
                }
                "circle" => {
                    let cx = child
                        .attr("cx")
                        .and_then(|v| parse_svg_length(v, 100.0))
                        .unwrap_or(0.0);
                    let cy = child
                        .attr("cy")
                        .and_then(|v| parse_svg_length(v, 100.0))
                        .unwrap_or(0.0);
                    let r = child
                        .attr("r")
                        .and_then(|v| parse_svg_length(v, 100.0))
                        .unwrap_or(0.0);
                    (r > 0.0).then(|| VectorPath::from_ellipse(cx, cy, r, r))
                }
                "ellipse" => {
                    let cx = child
                        .attr("cx")
                        .and_then(|v| parse_svg_length(v, 100.0))
                        .unwrap_or(0.0);
                    let cy = child
                        .attr("cy")
                        .and_then(|v| parse_svg_length(v, 100.0))
                        .unwrap_or(0.0);
                    let rx = child
                        .attr("rx")
                        .and_then(|v| parse_svg_length(v, 100.0))
                        .unwrap_or(0.0);
                    let ry = child
                        .attr("ry")
                        .and_then(|v| parse_svg_length(v, 100.0))
                        .unwrap_or(0.0);
                    (rx > 0.0 && ry > 0.0).then(|| VectorPath::from_ellipse(cx, cy, rx, ry))
                }
                "polygon" => child.attr("points").and_then(|s| {
                    let nums = parse_number_list(s);
                    let pts: Vec<(f64, f64)> = nums
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|c| (c[0], c[1]))
                        .collect();
                    (pts.len() >= 3).then(|| VectorPath::from_polygon(&pts, true))
                }),
                "path" => child.attr("d").and_then(|d| parse_svg_path_d(d).ok()),
                _ => None,
            };

            if let Some(p) = maybe_path {
                let tp = if total_xf.is_identity() {
                    p
                } else {
                    p.transform(&total_xf)
                };
                combined.verbs.extend(tp.verbs);
                child_count += 1;
            }
        }

        let shape = if child_count == 1
            && let Some(r) = single_rect
        {
            ClipShape::Rect(r)
        } else if !combined.is_empty() {
            ClipShape::VectorPath {
                path: combined,
                fill_rule: FillRule::NonZero,
            }
        } else {
            return None;
        };

        let _ = self.resources.insert_clip(shape.clone());
        Some(shape)
    }
}

fn wrap_group_attrs(
    children: Vec<LayerNode>,
    transform: Option<Transform2D>,
    clip: Option<ClipShape>,
    opacity: f32,
    blend_mode: BlendMode,
    id: Option<String>,
) -> LayerNode {
    LayerNode::Group {
        transform,
        clip,
        opacity: opacity.clamp(0.0, 1.0),
        blend_mode,
        isolation: blend_mode != BlendMode::Normal,
        metadata: id.map(|id_str| GroupMetadata {
            role: Some(SemanticRole::Shape),
            id: Some(id_str),
            label: None,
            z_order: 0,
            editor_only: false,
        }),
        children,
    }
}

fn parse_gradient_stops(
    grad_node: &SvgDomNode,
    dom: &SvgDom,
    extra_opacity: f64,
) -> Vec<GradientStop> {
    let mut stops = Vec::new();
    for &c_idx in &grad_node.children {
        let stop = &dom.nodes[c_idx];
        if stop.tag != "stop" {
            continue;
        }
        let offset = stop
            .attr("offset")
            .and_then(parse_offset_value)
            .unwrap_or(0.0)
            .clamp(0.0, 1.0);
        let base_color = stop
            .prop("stop-color")
            .and_then(|c| parse_svg_color(c, PaintColor::BLACK))
            .unwrap_or(PaintColor::BLACK);
        let stop_opacity = stop
            .prop("stop-opacity")
            .and_then(parse_opacity_value)
            .unwrap_or(1.0);
        stops.push(GradientStop::new(
            offset,
            apply_alpha(base_color, stop_opacity * extra_opacity),
        ));
    }
    stops
}

fn parse_grad_coord(raw: Option<&str>, default_unit: f64, user_space: bool) -> f64 {
    let Some(s) = raw else {
        return default_unit;
    };
    let trimmed = s.trim();
    if let Some(pct) = trimmed.strip_suffix('%') {
        if let Ok(v) = pct.trim().parse::<f64>()
            && v.is_finite()
        {
            return v * 0.01;
        }
        return default_unit;
    }
    if user_space {
        parse_svg_length(trimmed, 100.0).unwrap_or(default_unit)
    } else {
        trimmed
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite())
            .unwrap_or(default_unit)
    }
}

fn parse_offset_value(s: &str) -> Option<f64> {
    let t = s.trim();
    if let Some(pct) = t.strip_suffix('%') {
        let v = pct.trim().parse::<f64>().ok()?;
        v.is_finite().then_some(v * 0.01)
    } else {
        let v = t.parse::<f64>().ok()?;
        v.is_finite().then_some(v)
    }
}

fn parse_opacity_value(s: &str) -> Option<f64> {
    let t = s.trim();
    if let Some(pct) = t.strip_suffix('%') {
        let v = pct.trim().parse::<f64>().ok()?;
        v.is_finite().then_some((v * 0.01).clamp(0.0, 1.0))
    } else {
        let v = t.parse::<f64>().ok()?;
        v.is_finite().then_some(v.clamp(0.0, 1.0))
    }
}

fn apply_alpha(c: PaintColor, factor: f64) -> PaintColor {
    let a = ((c.a as f64) * factor.clamp(0.0, 1.0))
        .round()
        .clamp(0.0, 255.0) as u8;
    c.with_alpha(a)
}

// ================================================================================================
// SVG ViewBox & Transform Parser
// ================================================================================================

fn parse_view_box(raw: &str) -> Option<RectPx> {
    let nums = parse_number_list(raw);
    if nums.len() < 4 {
        return None;
    }
    let (x, y, w, h) = (nums[0], nums[1], nums[2], nums[3]);
    if w >= 0.0 && h >= 0.0 && x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite() {
        Some(RectPx {
            x,
            y,
            width: w,
            height: h,
        })
    } else {
        None
    }
}

fn compute_viewbox_transform(
    vb: RectPx,
    vp_w: f64,
    vp_h: f64,
    preserve_aspect: &str,
) -> Option<Transform2D> {
    if vb.width <= 0.0 || vb.height <= 0.0 || vp_w <= 0.0 || vp_h <= 0.0 {
        return None;
    }
    let parts: Vec<&str> = preserve_aspect.split_whitespace().collect();
    let mut idx = 0usize;
    if parts.get(idx).is_some_and(|p| *p == "defer") {
        idx += 1;
    }
    let align = parts.get(idx).copied().unwrap_or("xMidYMid");
    let meet_or_slice = parts.get(idx + 1).copied().unwrap_or("meet");

    let sx_raw = vp_w / vb.width;
    let sy_raw = vp_h / vb.height;
    let (sx, sy, tx, ty) = if align == "none" {
        (sx_raw, sy_raw, -vb.x * sx_raw, -vb.y * sy_raw)
    } else {
        let s = if meet_or_slice == "slice" {
            sx_raw.max(sy_raw)
        } else {
            sx_raw.min(sy_raw)
        };
        let extra_x = vp_w - vb.width * s;
        let extra_y = vp_h - vb.height * s;
        let ax = if align.starts_with("xMin") {
            0.0
        } else if align.starts_with("xMax") {
            1.0
        } else {
            0.5
        };
        let ay = if align.ends_with("YMin") {
            0.0
        } else if align.ends_with("YMax") {
            1.0
        } else {
            0.5
        };
        (s, s, extra_x * ax - vb.x * s, extra_y * ay - vb.y * s)
    };

    Some(Transform2D {
        a: sx,
        b: 0.0,
        c: 0.0,
        d: sy,
        e: tx,
        f: ty,
    })
}

/// Parse an SVG 1.1 `transform="..."` attribute supporting `matrix`, `translate`, `scale`,
/// `rotate`, `skewX`, and `skewY` composed left-to-right.
pub fn parse_svg_transform(attr: &str) -> Result<Transform2D> {
    let mut acc = Transform2D::identity();
    let mut rest = attr.trim();
    while !rest.is_empty() {
        rest = rest.trim_start_matches(|c: char| c.is_ascii_whitespace() || c == ',');
        if rest.is_empty() {
            break;
        }
        let Some(open) = rest.find('(') else {
            return Err(Hwp2xError::InvalidFormat(format!(
                "Invalid SVG transform syntax: {rest}"
            )));
        };
        let name = rest[..open].trim();
        let after_open = &rest[open + 1..];
        let Some(close) = after_open.find(')') else {
            return Err(Hwp2xError::InvalidFormat(format!(
                "Unclosed SVG transform call: {name}"
            )));
        };
        let args = parse_number_list(&after_open[..close]);
        rest = &after_open[close + 1..];

        let m = match name {
            "matrix" if args.len() == 6 => {
                Transform2D::from_array([args[0], args[1], args[2], args[3], args[4], args[5]])
            }
            "translate" if args.len() == 1 || args.len() == 2 => {
                let tx = args[0];
                let ty = args.get(1).copied().unwrap_or(0.0);
                Transform2D::translate(tx, ty)
            }
            "scale" if args.len() == 1 || args.len() == 2 => {
                let sx = args[0];
                let sy = args.get(1).copied().unwrap_or(sx);
                Transform2D::scale(sx, sy)
            }
            "rotate" if args.len() == 1 || args.len() == 3 => {
                let rad = args[0].to_radians();
                if args.len() == 3 {
                    Transform2D::rotate_around(rad, args[1], args[2])
                } else {
                    Transform2D::rotate(rad)
                }
            }
            "skewX" if args.len() == 1 => Transform2D::skew(args[0].to_radians(), 0.0),
            "skewY" if args.len() == 1 => Transform2D::skew(0.0, args[0].to_radians()),
            _ => {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "Unsupported or malformed SVG transform `{name}` with {} args",
                    args.len()
                )));
            }
        };
        if !m.is_finite() {
            return Err(Hwp2xError::InvalidFormat(
                "Non-finite SVG transform matrix".to_string(),
            ));
        }
        acc = acc.compose(&m);
    }
    Ok(acc)
}

// ================================================================================================
// SVG Path `d="..."` Parser (All 20 Commands + Exact Elliptical Arc -> Cubic Conversion)
// ================================================================================================

/// Parse an SVG 1.1 `<path d="...">` string supporting all 20 commands:
/// `M/m`, `L/l`, `H/h`, `V/v`, `C/c`, `S/s`, `Q/q`, `T/t`, `A/a`, and `Z/z`.
pub fn parse_svg_path_d(d: &str) -> Result<VectorPath> {
    let mut lex = PathLexer::new(d);
    let mut path = VectorPath::new();

    let mut cur_x = 0.0f64;
    let mut cur_y = 0.0f64;
    let mut start_x = 0.0f64;
    let mut start_y = 0.0f64;
    let mut last_cubic_cp: Option<(f64, f64)> = None;
    let mut last_quad_cp: Option<(f64, f64)> = None;
    let mut current_cmd: Option<u8> = None;

    while let Some(next_byte) = lex.peek_non_ws() {
        let cmd = if next_byte.is_ascii_alphabetic() {
            lex.pos += 1;
            current_cmd = Some(next_byte);
            next_byte
        } else if let Some(prev) = current_cmd {
            // Subsequent coordinate tuples after M/m implicitly continue as L/l per SVG 1.1 §8.3.2.
            match prev {
                b'M' => b'L',
                b'm' => b'l',
                other => other,
            }
        } else {
            return Err(Hwp2xError::InvalidFormat(
                "SVG path data must begin with a command letter".to_string(),
            ));
        };

        if path.len() >= MAX_SVG_PATH_VERBS {
            return Err(Hwp2xError::InvalidFormat(format!(
                "SVG path exceeds maximum verb count ({MAX_SVG_PATH_VERBS})"
            )));
        }

        match cmd {
            b'M' | b'm' => {
                let rel = cmd == b'm';
                let (x, y) = lex.read_pair()?;
                let (nx, ny) = if rel { (cur_x + x, cur_y + y) } else { (x, y) };
                path.move_to(nx, ny);
                cur_x = nx;
                cur_y = ny;
                start_x = nx;
                start_y = ny;
                last_cubic_cp = None;
                last_quad_cp = None;
                // Keep implicit continuation as L/l.
                current_cmd = Some(if rel { b'l' } else { b'L' });
            }
            b'L' | b'l' => {
                let rel = cmd == b'l';
                let (x, y) = lex.read_pair()?;
                let (nx, ny) = if rel { (cur_x + x, cur_y + y) } else { (x, y) };
                path.line_to(nx, ny);
                cur_x = nx;
                cur_y = ny;
                last_cubic_cp = None;
                last_quad_cp = None;
            }
            b'H' | b'h' => {
                let rel = cmd == b'h';
                let x = lex.read_number()?;
                let nx = if rel { cur_x + x } else { x };
                path.line_to(nx, cur_y);
                cur_x = nx;
                last_cubic_cp = None;
                last_quad_cp = None;
            }
            b'V' | b'v' => {
                let rel = cmd == b'v';
                let y = lex.read_number()?;
                let ny = if rel { cur_y + y } else { y };
                path.line_to(cur_x, ny);
                cur_y = ny;
                last_cubic_cp = None;
                last_quad_cp = None;
            }
            b'C' | b'c' => {
                let rel = cmd == b'c';
                let (x1, y1) = lex.read_pair()?;
                let (x2, y2) = lex.read_pair()?;
                let (x, y) = lex.read_pair()?;
                let (ax1, ay1, ax2, ay2, ax, ay) = if rel {
                    (
                        cur_x + x1,
                        cur_y + y1,
                        cur_x + x2,
                        cur_y + y2,
                        cur_x + x,
                        cur_y + y,
                    )
                } else {
                    (x1, y1, x2, y2, x, y)
                };
                path.cubic_to(ax1, ay1, ax2, ay2, ax, ay);
                last_cubic_cp = Some((ax2, ay2));
                last_quad_cp = None;
                cur_x = ax;
                cur_y = ay;
            }
            b'S' | b's' => {
                let rel = cmd == b's';
                let (x2, y2) = lex.read_pair()?;
                let (x, y) = lex.read_pair()?;
                let (ax1, ay1) = match last_cubic_cp {
                    Some((px, py)) => (2.0 * cur_x - px, 2.0 * cur_y - py),
                    None => (cur_x, cur_y),
                };
                let (ax2, ay2, ax, ay) = if rel {
                    (cur_x + x2, cur_y + y2, cur_x + x, cur_y + y)
                } else {
                    (x2, y2, x, y)
                };
                path.cubic_to(ax1, ay1, ax2, ay2, ax, ay);
                last_cubic_cp = Some((ax2, ay2));
                last_quad_cp = None;
                cur_x = ax;
                cur_y = ay;
            }
            b'Q' | b'q' => {
                let rel = cmd == b'q';
                let (x1, y1) = lex.read_pair()?;
                let (x, y) = lex.read_pair()?;
                let (ax1, ay1, ax, ay) = if rel {
                    (cur_x + x1, cur_y + y1, cur_x + x, cur_y + y)
                } else {
                    (x1, y1, x, y)
                };
                path.quad_to(ax1, ay1, ax, ay);
                last_quad_cp = Some((ax1, ay1));
                last_cubic_cp = None;
                cur_x = ax;
                cur_y = ay;
            }
            b'T' | b't' => {
                let rel = cmd == b't';
                let (x, y) = lex.read_pair()?;
                let (ax1, ay1) = match last_quad_cp {
                    Some((px, py)) => (2.0 * cur_x - px, 2.0 * cur_y - py),
                    None => (cur_x, cur_y),
                };
                let (ax, ay) = if rel { (cur_x + x, cur_y + y) } else { (x, y) };
                path.quad_to(ax1, ay1, ax, ay);
                last_quad_cp = Some((ax1, ay1));
                last_cubic_cp = None;
                cur_x = ax;
                cur_y = ay;
            }
            b'A' | b'a' => {
                let rel = cmd == b'a';
                let rx = lex.read_number()?;
                let ry = lex.read_number()?;
                let x_rot_deg = lex.read_number()?;
                let large_arc = lex.read_flag()?;
                let sweep = lex.read_flag()?;
                let (x, y) = lex.read_pair()?;
                let (ax, ay) = if rel { (cur_x + x, cur_y + y) } else { (x, y) };
                append_svg_elliptical_arc(
                    &mut path, cur_x, cur_y, rx, ry, x_rot_deg, large_arc, sweep, ax, ay,
                );
                cur_x = ax;
                cur_y = ay;
                last_cubic_cp = None;
                last_quad_cp = None;
            }
            b'Z' | b'z' => {
                path.close();
                cur_x = start_x;
                cur_y = start_y;
                last_cubic_cp = None;
                last_quad_cp = None;
                current_cmd = None;
            }
            other => {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "Unsupported SVG path command '{}'",
                    other as char
                )));
            }
        }
    }

    Ok(path)
}

/// Exact W3C SVG 1.1 Appendix F.6.5 & F.6.6 elliptical-arc endpoint-to-center conversion and
/// decomposition into `<= 90°` cubic Bezier segments.
#[allow(clippy::too_many_arguments)]
pub fn append_svg_elliptical_arc(
    path: &mut VectorPath,
    x1: f64,
    y1: f64,
    rx_in: f64,
    ry_in: f64,
    x_axis_rotation_deg: f64,
    large_arc_flag: bool,
    sweep_flag: bool,
    x2: f64,
    y2: f64,
) {
    if (x1 - x2).abs() <= 1e-12 && (y1 - y2).abs() <= 1e-12 {
        return;
    }
    let mut rx = rx_in.abs();
    let mut ry = ry_in.abs();
    if rx <= 1e-12 || ry <= 1e-12 || !rx.is_finite() || !ry.is_finite() {
        path.line_to(x2, y2);
        return;
    }

    let phi = (x_axis_rotation_deg % 360.0) * (PI / 180.0);
    let (sin_phi, cos_phi) = phi.sin_cos();

    // F.6.5.1: Midpoint in rotated ellipse coordinates.
    let dx = (x1 - x2) * 0.5;
    let dy = (y1 - y2) * 0.5;
    let x1p = cos_phi * dx + sin_phi * dy;
    let y1p = -sin_phi * dx + cos_phi * dy;

    // F.6.6.2 / F.6.6.3: Scale radii up if too small to span endpoints.
    let x1p_sq = x1p * x1p;
    let y1p_sq = y1p * y1p;
    let mut rx_sq = rx * rx;
    let mut ry_sq = ry * ry;
    let lambda = x1p_sq / rx_sq + y1p_sq / ry_sq;
    if lambda > 1.0 {
        let scale = lambda.sqrt();
        rx *= scale;
        ry *= scale;
        rx_sq = rx * rx;
        ry_sq = ry * ry;
    }

    // F.6.5.2: Center (cx', cy') in rotated coordinates.
    let num = (rx_sq * ry_sq - rx_sq * y1p_sq - ry_sq * x1p_sq).max(0.0);
    let den = rx_sq * y1p_sq + ry_sq * x1p_sq;
    let factor = if den > 1e-18 { (num / den).sqrt() } else { 0.0 };
    let sign = if large_arc_flag == sweep_flag {
        -1.0
    } else {
        1.0
    };
    let cxp = sign * factor * (rx * y1p / ry);
    let cyp = -sign * factor * (ry * x1p / rx);

    // F.6.5.3: Center (cx, cy) in user coordinates.
    let cx = cos_phi * cxp - sin_phi * cyp + (x1 + x2) * 0.5;
    let cy = sin_phi * cxp + cos_phi * cyp + (y1 + y2) * 0.5;

    // F.6.5.5 & F.6.5.6: Start angle theta1 and angular sweep dtheta via atan2.
    let ux = (x1p - cxp) / rx;
    let uy = (y1p - cyp) / ry;
    let vx = (-x1p - cxp) / rx;
    let vy = (-y1p - cyp) / ry;

    let theta1 = vec_angle(1.0, 0.0, ux, uy);
    let mut dtheta = vec_angle(ux, uy, vx, vy);
    if !sweep_flag && dtheta > 0.0 {
        dtheta -= TAU;
    } else if sweep_flag && dtheta < 0.0 {
        dtheta += TAU;
    }

    // Split into N <= 90-degree cubic Bezier arcs.
    let segments = ((dtheta.abs() / FRAC_PI_2).ceil() as usize).clamp(1, 4);
    let delta = dtheta / (segments as f64);
    let alpha = (4.0 / 3.0) * (delta * 0.25).tan();

    let map_ellipse = |u: f64, v: f64| -> (f64, f64) {
        let ex = cx + rx * cos_phi * u - ry * sin_phi * v;
        let ey = cy + rx * sin_phi * u + ry * cos_phi * v;
        (ex, ey)
    };

    for i in 0..segments {
        let eta1 = theta1 + delta * (i as f64);
        let eta2 = eta1 + delta;
        let (s1, c1) = eta1.sin_cos();
        let (s2, c2) = eta2.sin_cos();

        let (q1x, q1y) = map_ellipse(c1 - alpha * s1, s1 + alpha * c1);
        let (q2x, q2y) = map_ellipse(c2 + alpha * s2, s2 - alpha * c2);
        let (ex, ey) = if i + 1 == segments {
            (x2, y2)
        } else {
            map_ellipse(c2, s2)
        };
        path.cubic_to(q1x, q1y, q2x, q2y, ex, ey);
    }
}

#[inline]
fn vec_angle(ux: f64, uy: f64, vx: f64, vy: f64) -> f64 {
    let cross = ux * vy - uy * vx;
    let dot = ux * vx + uy * vy;
    cross.atan2(dot)
}

/// W3C SVG 1.1 path data lexer handling compact signs, adjacent decimals, scientific notation,
/// and unspaced single-digit arc flags (`0`/`1`).
struct PathLexer<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> PathLexer<'a> {
    fn new(s: &'a str) -> Self {
        Self {
            bytes: s.as_bytes(),
            pos: 0,
        }
    }

    fn skip_ws_and_comma(&mut self) {
        while self.pos < self.bytes.len() {
            match self.bytes[self.pos] {
                b' ' | b'\t' | b'\r' | b'\n' | b',' => self.pos += 1,
                _ => break,
            }
        }
    }

    fn peek_non_ws(&mut self) -> Option<u8> {
        self.skip_ws_and_comma();
        self.bytes.get(self.pos).copied()
    }

    fn read_flag(&mut self) -> Result<bool> {
        self.skip_ws_and_comma();
        match self.bytes.get(self.pos).copied() {
            Some(b'0') => {
                self.pos += 1;
                Ok(false)
            }
            Some(b'1') => {
                self.pos += 1;
                Ok(true)
            }
            _ => Err(Hwp2xError::InvalidFormat(
                "Expected SVG arc flag ('0' or '1')".to_string(),
            )),
        }
    }

    fn read_pair(&mut self) -> Result<(f64, f64)> {
        let x = self.read_number()?;
        let y = self.read_number()?;
        Ok((x, y))
    }

    fn read_number(&mut self) -> Result<f64> {
        self.skip_ws_and_comma();
        let start = self.pos;
        if self.pos < self.bytes.len() && matches!(self.bytes[self.pos], b'+' | b'-') {
            self.pos += 1;
        }
        let mut has_digits = false;
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
            has_digits = true;
            self.pos += 1;
        }
        if self.pos < self.bytes.len() && self.bytes[self.pos] == b'.' {
            self.pos += 1;
            while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
                has_digits = true;
                self.pos += 1;
            }
        }
        if !has_digits {
            return Err(Hwp2xError::InvalidFormat(format!(
                "Expected numeric coordinate in SVG path at offset {start}"
            )));
        }
        if self.pos < self.bytes.len() && matches!(self.bytes[self.pos], b'e' | b'E') {
            let exp_start = self.pos;
            self.pos += 1;
            if self.pos < self.bytes.len() && matches!(self.bytes[self.pos], b'+' | b'-') {
                self.pos += 1;
            }
            let digit_start = self.pos;
            while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
                self.pos += 1;
            }
            if self.pos == digit_start {
                self.pos = exp_start;
            }
        }
        let slice = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| Hwp2xError::InvalidFormat("Invalid UTF-8 in SVG path".to_string()))?;
        let val = slice
            .parse::<f64>()
            .map_err(|_| Hwp2xError::InvalidFormat(format!("Invalid SVG path number `{slice}`")))?;
        if !val.is_finite() {
            return Err(Hwp2xError::InvalidFormat(
                "Non-finite SVG path coordinate".to_string(),
            ));
        }
        Ok(val)
    }
}

// ================================================================================================
// SVG Color, Paint, Length, and Misc Helpers
// ================================================================================================

fn parse_paint_ref(raw: &str, current_color: PaintColor) -> Option<PaintRef> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.eq_ignore_ascii_case("none") {
        return Some(PaintRef::None);
    }
    if trimmed.eq_ignore_ascii_case("currentcolor") {
        return Some(PaintRef::CurrentColor);
    }
    if let Some(id) = extract_url_fragment(trimmed) {
        let fallback = trimmed.find(')').and_then(|pos| {
            let tail = trimmed[pos + 1..].trim();
            if tail.is_empty() || tail.eq_ignore_ascii_case("none") {
                None
            } else {
                parse_svg_color(tail, current_color)
            }
        });
        return Some(PaintRef::Url { id, fallback });
    }
    parse_svg_color(trimmed, current_color).map(PaintRef::Color)
}

fn extract_url_fragment(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    let start = lower.find("url(")?;
    let rest = &trimmed[start + 4..];
    let end = rest.find(')')?;
    let inner = rest[..end]
        .trim()
        .trim_matches(|c| c == '"' || c == '\'')
        .trim();
    let id = inner.strip_prefix('#')?;
    (!id.is_empty()).then(|| id.to_string())
}

/// Parse an SVG 1.1 / CSS color string (`#rgb`, `#rgba`, `#rrggbb`, `#rrggbbaa`, `rgb(...)`,
/// `rgba(...)`, `hsl(...)`, `hsla(...)`, `transparent`, `currentColor`, or named colors).
pub fn parse_svg_color(raw: &str, current_color: PaintColor) -> Option<PaintColor> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if let Some(hex) = s.strip_prefix('#') {
        return parse_hex_color(hex);
    }
    let lower = s.to_ascii_lowercase();
    if lower == "transparent" {
        return Some(PaintColor::TRANSPARENT);
    }
    if lower == "currentcolor" {
        return Some(current_color);
    }
    if let Some(inner) = lower.strip_prefix("rgb(").and_then(|r| r.strip_suffix(')')) {
        return parse_rgb_func(inner, false);
    }
    if let Some(inner) = lower
        .strip_prefix("rgba(")
        .and_then(|r| r.strip_suffix(')'))
    {
        return parse_rgb_func(inner, true);
    }
    if let Some(inner) = lower.strip_prefix("hsl(").and_then(|r| r.strip_suffix(')')) {
        return parse_hsl_func(inner, false);
    }
    if let Some(inner) = lower
        .strip_prefix("hsla(")
        .and_then(|r| r.strip_suffix(')'))
    {
        return parse_hsl_func(inner, true);
    }
    parse_named_color(&lower)
}

fn parse_hex_color(hex: &str) -> Option<PaintColor> {
    let bytes = hex.as_bytes();
    let nibble = |b: u8| -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    };
    let pair = |hi: u8, lo: u8| -> Option<u8> { Some((nibble(hi)? << 4) | nibble(lo)?) };
    match bytes.len() {
        3 => {
            let r = nibble(bytes[0])? * 17;
            let g = nibble(bytes[1])? * 17;
            let b = nibble(bytes[2])? * 17;
            Some(PaintColor::rgb(r, g, b))
        }
        4 => {
            let r = nibble(bytes[0])? * 17;
            let g = nibble(bytes[1])? * 17;
            let b = nibble(bytes[2])? * 17;
            let a = nibble(bytes[3])? * 17;
            Some(PaintColor::rgba(r, g, b, a))
        }
        6 => Some(PaintColor::rgb(
            pair(bytes[0], bytes[1])?,
            pair(bytes[2], bytes[3])?,
            pair(bytes[4], bytes[5])?,
        )),
        8 => Some(PaintColor::rgba(
            pair(bytes[0], bytes[1])?,
            pair(bytes[2], bytes[3])?,
            pair(bytes[4], bytes[5])?,
            pair(bytes[6], bytes[7])?,
        )),
        _ => None,
    }
}

fn parse_rgb_func(inner: &str, allow_alpha: bool) -> Option<PaintColor> {
    let parts: Vec<&str> = inner
        .split(|c: char| c == ',' || c == '/' || c.is_ascii_whitespace())
        .filter(|p| !p.is_empty())
        .collect();
    if parts.len() < 3 || (parts.len() > 4) || (!allow_alpha && parts.len() == 4) {
        return None;
    }
    let parse_chan = |t: &str| -> Option<u8> {
        if let Some(pct) = t.strip_suffix('%') {
            let v = pct.parse::<f64>().ok()?;
            Some(((v * 2.55).round()).clamp(0.0, 255.0) as u8)
        } else {
            let v = t.parse::<f64>().ok()?;
            Some(v.round().clamp(0.0, 255.0) as u8)
        }
    };
    let r = parse_chan(parts[0])?;
    let g = parse_chan(parts[1])?;
    let b = parse_chan(parts[2])?;
    let a = if let Some(a_str) = parts.get(3) {
        let af = parse_opacity_value(a_str)?;
        (af * 255.0).round().clamp(0.0, 255.0) as u8
    } else {
        255
    };
    Some(PaintColor::rgba(r, g, b, a))
}

fn parse_hsl_func(inner: &str, allow_alpha: bool) -> Option<PaintColor> {
    let parts: Vec<&str> = inner
        .split(|c: char| c == ',' || c == '/' || c.is_ascii_whitespace())
        .filter(|p| !p.is_empty())
        .collect();
    if parts.len() < 3 || parts.len() > 4 || (!allow_alpha && parts.len() == 4) {
        return None;
    }
    let h = parts[0]
        .trim_end_matches("deg")
        .parse::<f64>()
        .ok()?
        .rem_euclid(360.0)
        / 360.0;
    let s = (parts[1].strip_suffix('%')?.parse::<f64>().ok()? * 0.01).clamp(0.0, 1.0);
    let l = (parts[2].strip_suffix('%')?.parse::<f64>().ok()? * 0.01).clamp(0.0, 1.0);
    let a = if let Some(a_str) = parts.get(3) {
        (parse_opacity_value(a_str)? * 255.0)
            .round()
            .clamp(0.0, 255.0) as u8
    } else {
        255
    };

    let (r, g, b) = if s <= 1e-12 {
        (l, l, l)
    } else {
        let q = if l < 0.5 {
            l * (1.0 + s)
        } else {
            l + s - l * s
        };
        let p = 2.0 * l - q;
        let hue_to_rgb = |mut t: f64| -> f64 {
            t = t.rem_euclid(1.0);
            if t < 1.0 / 6.0 {
                p + (q - p) * 6.0 * t
            } else if t < 0.5 {
                q
            } else if t < 2.0 / 3.0 {
                p + (q - p) * (2.0 / 3.0 - t) * 6.0
            } else {
                p
            }
        };
        (
            hue_to_rgb(h + 1.0 / 3.0),
            hue_to_rgb(h),
            hue_to_rgb(h - 1.0 / 3.0),
        )
    };
    Some(PaintColor::rgba(
        (r * 255.0).round() as u8,
        (g * 255.0).round() as u8,
        (b * 255.0).round() as u8,
        a,
    ))
}

fn parse_named_color(name: &str) -> Option<PaintColor> {
    let (r, g, b) = match name {
        "black" => (0, 0, 0),
        "white" => (255, 255, 255),
        "red" => (255, 0, 0),
        "lime" => (0, 255, 0),
        "blue" => (0, 0, 255),
        "yellow" => (255, 255, 0),
        "cyan" | "aqua" => (0, 255, 255),
        "magenta" | "fuchsia" => (255, 0, 255),
        "silver" => (192, 192, 192),
        "gray" | "grey" => (128, 128, 128),
        "maroon" => (128, 0, 0),
        "olive" => (128, 128, 0),
        "green" => (0, 128, 0),
        "purple" => (128, 0, 128),
        "teal" => (0, 128, 128),
        "navy" => (0, 0, 128),
        "orange" => (255, 165, 0),
        "orangered" => (255, 69, 0),
        "gold" => (255, 215, 0),
        "pink" => (255, 192, 203),
        "hotpink" => (255, 105, 180),
        "crimson" => (220, 20, 60),
        "coral" => (255, 127, 80),
        "tomato" => (255, 99, 71),
        "salmon" => (250, 128, 114),
        "brown" => (165, 42, 42),
        "chocolate" => (210, 105, 30),
        "tan" => (210, 180, 140),
        "beige" => (245, 245, 220),
        "ivory" => (255, 255, 240),
        "khaki" => (240, 230, 140),
        "indigo" => (75, 0, 130),
        "violet" => (238, 130, 238),
        "plum" => (221, 160, 221),
        "orchid" => (218, 112, 214),
        "lavender" => (230, 230, 250),
        "skyblue" => (135, 206, 235),
        "steelblue" => (70, 130, 180),
        "royalblue" => (65, 105, 225),
        "dodgerblue" => (30, 144, 255),
        "turquoise" => (64, 224, 208),
        "forestgreen" => (34, 139, 34),
        "seagreen" => (46, 139, 87),
        "yellowgreen" => (154, 205, 50),
        "darkred" => (139, 0, 0),
        "darkgreen" => (0, 100, 0),
        "darkblue" => (0, 0, 139),
        "darkcyan" => (0, 139, 139),
        "darkmagenta" => (139, 0, 139),
        "darkorange" => (255, 140, 0),
        "darkgray" | "darkgrey" => (169, 169, 169),
        "dimgray" | "dimgrey" => (105, 105, 105),
        "lightgray" | "lightgrey" => (211, 211, 211),
        "lightblue" => (173, 216, 230),
        "lightgreen" => (144, 238, 144),
        "lightyellow" => (255, 255, 224),
        "slategray" | "slategrey" => (112, 128, 144),
        "whitesmoke" => (245, 245, 245),
        "gainsboro" => (220, 220, 220),
        _ => return None,
    };
    Some(PaintColor::rgb(r, g, b))
}

fn parse_blend_mode(raw: &str) -> Option<BlendMode> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "normal" => Some(BlendMode::Normal),
        "multiply" => Some(BlendMode::Multiply),
        "screen" => Some(BlendMode::Screen),
        "overlay" => Some(BlendMode::Overlay),
        "darken" => Some(BlendMode::Darken),
        "lighten" => Some(BlendMode::Lighten),
        "color-dodge" => Some(BlendMode::ColorDodge),
        "color-burn" => Some(BlendMode::ColorBurn),
        "hard-light" => Some(BlendMode::HardLight),
        "soft-light" => Some(BlendMode::SoftLight),
        "difference" => Some(BlendMode::Difference),
        "exclusion" => Some(BlendMode::Exclusion),
        _ => None,
    }
}

/// Convert an SVG length (px, pt, pc, mm, cm, in, %, em, ex, or unitless) to CSS px (96 DPI).
pub fn parse_svg_length(raw: &str, percent_basis: f64) -> Option<f64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let (num_str, factor) = if let Some(v) = s.strip_suffix("px") {
        (v, 1.0)
    } else if let Some(v) = s.strip_suffix("pt") {
        (v, 96.0 / 72.0)
    } else if let Some(v) = s.strip_suffix("pc") {
        (v, 16.0)
    } else if let Some(v) = s.strip_suffix("in") {
        (v, 96.0)
    } else if let Some(v) = s.strip_suffix("cm") {
        (v, 96.0 / 2.54)
    } else if let Some(v) = s.strip_suffix("mm") {
        (v, 96.0 / 25.4)
    } else if let Some(v) = s.strip_suffix("em") {
        (v, 16.0)
    } else if let Some(v) = s.strip_suffix("ex") {
        (v, 8.0)
    } else if let Some(v) = s.strip_suffix('%') {
        (v, percent_basis * 0.01)
    } else {
        (s, 1.0)
    };
    let val = num_str.trim().parse::<f64>().ok()?;
    let px = val * factor;
    px.is_finite().then_some(px)
}

fn parse_number_list(s: &str) -> Vec<f64> {
    let mut lex = PathLexer::new(s);
    let mut out = Vec::new();
    while lex.peek_non_ws().is_some() {
        match lex.read_number() {
            Ok(v) => out.push(v),
            Err(_) => break,
        }
    }
    out
}

fn normalize_svg_whitespace(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_space = true;
    for ch in s.chars() {
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    while out.ends_with(' ') {
        out.pop();
    }
    out
}
