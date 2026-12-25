//! Structural invariant validator (`PaintValidator`) verifying balanced graphics/clip/opacity
//! stacks, finite coordinates, non-negative dimensions, valid resource IDs, safe hyperlinks,
//! canonical plane ordering, and backend capability self-consistency.

use crate::paint::capabilities::BackendCapabilities;
use crate::paint::commands::{BookmarkNode, LinkAnnotation, LinkTarget, PaintBrush, PaintCommand};
use crate::paint::resources::ResourceArena;
use crate::paint::tree::{LayerNode, PaintPlane, SceneLayerTree};
use crate::paint::{
    PAINT_IR_SCHEMA_VERSION, PAINT_IR_V2_SCHEMA_VERSION, PageLayerTree, PaintDocument, PaintOp,
};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};

/// Maximum allowed nesting depth for `LayerNode` trees to prevent stack overflow on pathological IR.
pub const MAX_LAYER_NESTING_DEPTH: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ValidationSeverity {
    Error,
    Warning,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ValidationCode {
    NonFiniteCoordinate,
    NegativeDimension,
    UnbalancedClipStack,
    UnbalancedSaveStack,
    UnbalancedOpacityStack,
    MissingImageResource,
    MissingFontResource,
    InvalidOpacityRange,
    InvalidGradientStops,
    InvalidSchemaVersion,
    DuplicatePlane,
    OutOfOrderPlanes,
    InvalidBookmarkPage,
    InvalidLinkDestination,
    UnsafeLinkUri,
    InconsistentBackendCapabilities,
    ExcessiveNestingDepth,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PaintValidationIssue {
    pub severity: ValidationSeverity,
    pub code: ValidationCode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_index: Option<usize>,
    pub path: String,
    pub message: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PaintValidationReport {
    pub issues: Vec<PaintValidationIssue>,
}

impl PaintValidationReport {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_valid(&self) -> bool {
        !self
            .issues
            .iter()
            .any(|i| i.severity == ValidationSeverity::Error)
    }

    pub fn error_count(&self) -> usize {
        self.issues
            .iter()
            .filter(|i| i.severity == ValidationSeverity::Error)
            .count()
    }

    pub fn warning_count(&self) -> usize {
        self.issues
            .iter()
            .filter(|i| i.severity == ValidationSeverity::Warning)
            .count()
    }

    pub fn push_error(
        &mut self,
        code: ValidationCode,
        page_index: Option<usize>,
        path: impl Into<String>,
        message: impl Into<String>,
    ) {
        self.issues.push(PaintValidationIssue {
            severity: ValidationSeverity::Error,
            code,
            page_index,
            path: path.into(),
            message: message.into(),
        });
    }

    pub fn push_warning(
        &mut self,
        code: ValidationCode,
        page_index: Option<usize>,
        path: impl Into<String>,
        message: impl Into<String>,
    ) {
        self.issues.push(PaintValidationIssue {
            severity: ValidationSeverity::Warning,
            code,
            page_index,
            path: path.into(),
            message: message.into(),
        });
    }

    pub fn merge(&mut self, other: Self) {
        self.issues.extend(other.issues);
    }
}

/// Configurable structural validator for Paint IR v1 and v2 trees and documents.
#[derive(Debug, Clone, Copy)]
pub struct PaintValidator {
    pub max_nesting_depth: usize,
    pub strict_safe_links: bool,
}

impl Default for PaintValidator {
    fn default() -> Self {
        Self {
            max_nesting_depth: MAX_LAYER_NESTING_DEPTH,
            strict_safe_links: true,
        }
    }
}

impl PaintValidator {
    pub fn new() -> Self {
        Self::default()
    }

    #[allow(dead_code)]
    pub(crate) fn validate_v1_page(&self, tree: &PageLayerTree) -> PaintValidationReport {
        validate_page_tree(tree)
    }

    pub fn validate_scene(
        &self,
        tree: &SceneLayerTree,
        resources: Option<&ResourceArena>,
        page_count: Option<usize>,
    ) -> PaintValidationReport {
        let mut report = PaintValidationReport::new();
        let pidx = Some(tree.page_index);

        if tree.schema_version != PAINT_IR_V2_SCHEMA_VERSION {
            report.push_warning(
                ValidationCode::InvalidSchemaVersion,
                pidx,
                "schema_version",
                format!(
                    "expected SceneLayerTree schema_version {}, found {}",
                    PAINT_IR_V2_SCHEMA_VERSION, tree.schema_version
                ),
            );
        }

        check_page_dims(tree.width_px, tree.height_px, pidx, &mut report);

        // Verify canonical z-order and no duplicate planes.
        let mut seen_planes: Vec<PaintPlane> = Vec::new();
        let mut prev_order: Option<PaintPlane> = None;
        for (i, plane_layer) in tree.planes.iter().enumerate() {
            if seen_planes.contains(&plane_layer.plane) {
                report.push_error(
                    ValidationCode::DuplicatePlane,
                    pidx,
                    format!("planes[{i}]"),
                    format!("duplicate PaintPlane {:?}", plane_layer.plane),
                );
            } else {
                seen_planes.push(plane_layer.plane);
            }
            if let Some(prev) = prev_order
                && plane_layer.plane < prev
            {
                report.push_error(
                    ValidationCode::OutOfOrderPlanes,
                    pidx,
                    format!("planes[{i}]"),
                    format!(
                        "plane {:?} appears after higher plane {:?}",
                        plane_layer.plane, prev
                    ),
                );
            }
            prev_order = Some(plane_layer.plane);

            for (n_idx, node) in plane_layer.nodes.iter().enumerate() {
                let path = format!("planes[{i}].nodes[{n_idx}]");
                self.validate_node(node, 0, pidx, &path, resources, page_count, &mut report);
            }
        }

        for (l_idx, link) in tree.links.iter().enumerate() {
            self.validate_link(
                link,
                pidx,
                &format!("links[{l_idx}]"),
                page_count,
                &mut report,
            );
        }

        report
    }

    pub fn validate_document(&self, doc: &PaintDocument) -> PaintValidationReport {
        let mut report = PaintValidationReport::new();
        let page_count = doc.pages.len();

        if doc.schema_version != PAINT_IR_V2_SCHEMA_VERSION {
            report.push_warning(
                ValidationCode::InvalidSchemaVersion,
                None,
                "schema_version",
                format!(
                    "expected PaintDocument schema_version {}, found {}",
                    PAINT_IR_V2_SCHEMA_VERSION, doc.schema_version
                ),
            );
        }

        for (idx, page) in doc.pages.iter().enumerate() {
            check_page_dims(page.width_px, page.height_px, Some(idx), &mut report);
            report.merge(self.validate_scene(&page.tree, Some(&doc.resources), Some(page_count)));
            for (l_idx, link) in page.links.iter().enumerate() {
                self.validate_link(
                    link,
                    Some(idx),
                    &format!("pages[{idx}].links[{l_idx}]"),
                    Some(page_count),
                    &mut report,
                );
            }
        }

        for (b_idx, bm) in doc.bookmarks.iter().enumerate() {
            validate_bookmark(bm, page_count, &format!("bookmarks[{b_idx}]"), &mut report);
        }

        for (t_idx, entry) in doc.text_sources.entries().iter().enumerate() {
            if !entry.is_finite() {
                report.push_error(
                    ValidationCode::NonFiniteCoordinate,
                    Some(entry.page_idx),
                    format!("text_sources[{t_idx}]"),
                    "visual glyph box contains non-finite or negative dimensions",
                );
            }
            if page_count > 0 && entry.page_idx >= page_count {
                report.push_error(
                    ValidationCode::InvalidLinkDestination,
                    Some(entry.page_idx),
                    format!("text_sources[{t_idx}]"),
                    format!(
                        "text source references page {} out of {} pages",
                        entry.page_idx, page_count
                    ),
                );
            }
        }

        report
    }

    #[allow(clippy::too_many_arguments)]
    fn validate_node(
        &self,
        node: &LayerNode,
        depth: usize,
        page_index: Option<usize>,
        path: &str,
        resources: Option<&ResourceArena>,
        page_count: Option<usize>,
        report: &mut PaintValidationReport,
    ) {
        if depth > self.max_nesting_depth {
            report.push_error(
                ValidationCode::ExcessiveNestingDepth,
                page_index,
                path,
                format!("layer nesting depth exceeded {}", self.max_nesting_depth),
            );
            return;
        }

        match node {
            LayerNode::Group {
                transform,
                clip,
                opacity,
                children,
                ..
            } => {
                if let Some(m) = transform
                    && !m.is_finite()
                {
                    report.push_error(
                        ValidationCode::NonFiniteCoordinate,
                        page_index,
                        format!("{path}.transform"),
                        "group transform contains non-finite elements",
                    );
                }
                if let Some(c) = clip
                    && !c.is_finite()
                {
                    report.push_error(
                        ValidationCode::NonFiniteCoordinate,
                        page_index,
                        format!("{path}.clip"),
                        "group clip shape contains non-finite or negative values",
                    );
                }
                check_opacity(*opacity, page_index, &format!("{path}.opacity"), report);
                for (i, ch) in children.iter().enumerate() {
                    self.validate_node(
                        ch,
                        depth + 1,
                        page_index,
                        &format!("{path}.children[{i}]"),
                        resources,
                        page_count,
                        report,
                    );
                }
            }
            LayerNode::IsolationGroup {
                opacity, children, ..
            } => {
                check_opacity(*opacity, page_index, &format!("{path}.opacity"), report);
                for (i, ch) in children.iter().enumerate() {
                    self.validate_node(
                        ch,
                        depth + 1,
                        page_index,
                        &format!("{path}.children[{i}]"),
                        resources,
                        page_count,
                        report,
                    );
                }
            }
            LayerNode::Transform { matrix, child } => {
                if !matrix.is_finite() {
                    report.push_error(
                        ValidationCode::NonFiniteCoordinate,
                        page_index,
                        format!("{path}.matrix"),
                        "transform matrix contains non-finite elements",
                    );
                }
                self.validate_node(
                    child,
                    depth + 1,
                    page_index,
                    &format!("{path}.child"),
                    resources,
                    page_count,
                    report,
                );
            }
            LayerNode::Clip { shape, child } => {
                if !shape.is_finite() {
                    report.push_error(
                        ValidationCode::NonFiniteCoordinate,
                        page_index,
                        format!("{path}.shape"),
                        "clip shape contains non-finite or negative values",
                    );
                }
                self.validate_node(
                    child,
                    depth + 1,
                    page_index,
                    &format!("{path}.child"),
                    resources,
                    page_count,
                    report,
                );
            }
            LayerNode::Opacity { opacity, child, .. } => {
                check_opacity(*opacity, page_index, &format!("{path}.opacity"), report);
                self.validate_node(
                    child,
                    depth + 1,
                    page_index,
                    &format!("{path}.child"),
                    resources,
                    page_count,
                    report,
                );
            }
            LayerNode::Leaf { commands } => {
                self.validate_command_slice(
                    commands,
                    page_index,
                    &format!("{path}.commands"),
                    resources,
                    page_count,
                    report,
                );
            }
        }
    }

    fn validate_command_slice(
        &self,
        commands: &[PaintCommand],
        page_index: Option<usize>,
        base_path: &str,
        resources: Option<&ResourceArena>,
        page_count: Option<usize>,
        report: &mut PaintValidationReport,
    ) {
        let mut save_depth: i32 = 0;
        let mut clip_depth: i32 = 0;
        let mut opacity_depth: i32 = 0;

        for (i, cmd) in commands.iter().enumerate() {
            let p = format!("{base_path}[{i}]");
            match cmd {
                PaintCommand::Save => save_depth += 1,
                PaintCommand::Restore => {
                    save_depth -= 1;
                    if save_depth < 0 {
                        report.push_error(
                            ValidationCode::UnbalancedSaveStack,
                            page_index,
                            &p,
                            "Restore without matching Save",
                        );
                        save_depth = 0;
                    }
                }
                PaintCommand::ConcatTransform(m) => {
                    if !m.is_finite() {
                        report.push_error(
                            ValidationCode::NonFiniteCoordinate,
                            page_index,
                            &p,
                            "ConcatTransform contains non-finite matrix elements",
                        );
                    }
                }
                PaintCommand::PushClip { shape } => {
                    clip_depth += 1;
                    if !shape.is_finite() {
                        report.push_error(
                            ValidationCode::NonFiniteCoordinate,
                            page_index,
                            &p,
                            "PushClip contains non-finite or negative coordinates",
                        );
                    }
                }
                PaintCommand::PopClip => {
                    clip_depth -= 1;
                    if clip_depth < 0 {
                        report.push_error(
                            ValidationCode::UnbalancedClipStack,
                            page_index,
                            &p,
                            "PopClip without matching PushClip",
                        );
                        clip_depth = 0;
                    }
                }
                PaintCommand::PushOpacity { opacity, .. } => {
                    opacity_depth += 1;
                    check_opacity(*opacity, page_index, &p, report);
                }
                PaintCommand::PopOpacity => {
                    opacity_depth -= 1;
                    if opacity_depth < 0 {
                        report.push_error(
                            ValidationCode::UnbalancedOpacityStack,
                            page_index,
                            &p,
                            "PopOpacity without matching PushOpacity",
                        );
                        opacity_depth = 0;
                    }
                }
                PaintCommand::FillRect { rect, brush } => {
                    check_rect(*rect, page_index, &p, report);
                    check_brush(brush, page_index, &p, resources, report);
                }
                PaintCommand::StrokeRect { rect, stroke, .. } => {
                    check_rect(*rect, page_index, &p, report);
                    if !stroke.is_finite() {
                        report.push_error(
                            ValidationCode::NonFiniteCoordinate,
                            page_index,
                            &p,
                            "StrokeRect stroke style has non-finite or negative parameters",
                        );
                    }
                }
                PaintCommand::StrokeLine {
                    x1,
                    y1,
                    x2,
                    y2,
                    stroke,
                    ..
                } => {
                    if !x1.is_finite() || !y1.is_finite() || !x2.is_finite() || !y2.is_finite() {
                        report.push_error(
                            ValidationCode::NonFiniteCoordinate,
                            page_index,
                            &p,
                            "StrokeLine coordinates must be finite",
                        );
                    }
                    if !stroke.is_finite() {
                        report.push_error(
                            ValidationCode::NonFiniteCoordinate,
                            page_index,
                            &p,
                            "StrokeLine stroke style has non-finite or negative parameters",
                        );
                    }
                }
                PaintCommand::DrawEllipse {
                    cx,
                    cy,
                    rx,
                    ry,
                    fill,
                    stroke,
                } => {
                    if !cx.is_finite() || !cy.is_finite() || !rx.is_finite() || !ry.is_finite() {
                        report.push_error(
                            ValidationCode::NonFiniteCoordinate,
                            page_index,
                            &p,
                            "DrawEllipse coordinates/radii must be finite",
                        );
                    } else if *rx < 0.0 || *ry < 0.0 {
                        report.push_error(
                            ValidationCode::NegativeDimension,
                            page_index,
                            &p,
                            "DrawEllipse radii must be non-negative",
                        );
                    }
                    if let Some(b) = fill {
                        check_brush(b, page_index, &p, resources, report);
                    }
                    if let Some((st, _)) = stroke
                        && !st.is_finite()
                    {
                        report.push_error(
                            ValidationCode::NonFiniteCoordinate,
                            page_index,
                            &p,
                            "DrawEllipse stroke style is invalid",
                        );
                    }
                }
                PaintCommand::FillPath { path, brush, .. } => {
                    if !path.is_finite() {
                        report.push_error(
                            ValidationCode::NonFiniteCoordinate,
                            page_index,
                            &p,
                            "FillPath contains non-finite coordinates",
                        );
                    }
                    check_brush(brush, page_index, &p, resources, report);
                }
                PaintCommand::StrokePath { path, stroke, .. } => {
                    if !path.is_finite() {
                        report.push_error(
                            ValidationCode::NonFiniteCoordinate,
                            page_index,
                            &p,
                            "StrokePath contains non-finite coordinates",
                        );
                    }
                    if !stroke.is_finite() {
                        report.push_error(
                            ValidationCode::NonFiniteCoordinate,
                            page_index,
                            &p,
                            "StrokePath stroke style is invalid",
                        );
                    }
                }
                PaintCommand::DrawImage {
                    rect,
                    resource_id,
                    source_crop,
                    opacity,
                    ..
                } => {
                    check_rect(*rect, page_index, &p, report);
                    if let Some(crop) = source_crop {
                        check_rect(*crop, page_index, &format!("{p}.source_crop"), report);
                    }
                    check_opacity(*opacity, page_index, &p, report);
                    if let Some(arena) = resources
                        && !arena.contains_image(*resource_id)
                    {
                        report.push_error(
                            ValidationCode::MissingImageResource,
                            page_index,
                            &p,
                            format!(
                                "ImageResourceId({}) not found in ResourceArena",
                                resource_id.0
                            ),
                        );
                    }
                }
                PaintCommand::DrawInlineImage { rect, opacity, .. } => {
                    check_rect(*rect, page_index, &p, report);
                    check_opacity(*opacity, page_index, &p, report);
                }
                PaintCommand::DrawText {
                    x,
                    y,
                    font_resource_id,
                    font_size_px,
                    width_px,
                    decorations,
                    ..
                } => {
                    if !x.is_finite()
                        || !y.is_finite()
                        || !font_size_px.is_finite()
                        || !width_px.is_finite()
                    {
                        report.push_error(
                            ValidationCode::NonFiniteCoordinate,
                            page_index,
                            &p,
                            "DrawText coordinates/metrics must be finite",
                        );
                    }
                    if *font_size_px < 0.0 || *width_px < 0.0 {
                        report.push_error(
                            ValidationCode::NegativeDimension,
                            page_index,
                            &p,
                            "DrawText font_size_px and width_px must be non-negative",
                        );
                    }
                    if !decorations.is_finite() {
                        report.push_error(
                            ValidationCode::NonFiniteCoordinate,
                            page_index,
                            &p,
                            "DrawText decorations contain non-finite parameters",
                        );
                    }
                    if let (Some(fid), Some(arena)) = (font_resource_id, resources)
                        && !arena.contains_font(*fid)
                    {
                        report.push_error(
                            ValidationCode::MissingFontResource,
                            page_index,
                            &p,
                            format!("FontResourceId({}) not found in ResourceArena", fid.0),
                        );
                    }
                }
                PaintCommand::DrawGlyphOutline {
                    x, y, path, stroke, ..
                } => {
                    if !x.is_finite() || !y.is_finite() || !path.is_finite() {
                        report.push_error(
                            ValidationCode::NonFiniteCoordinate,
                            page_index,
                            &p,
                            "DrawGlyphOutline contains non-finite coordinates",
                        );
                    }
                    if let Some((st, _)) = stroke
                        && !st.is_finite()
                    {
                        report.push_error(
                            ValidationCode::NonFiniteCoordinate,
                            page_index,
                            &p,
                            "DrawGlyphOutline stroke style is invalid",
                        );
                    }
                }
                PaintCommand::TabLeader {
                    x1,
                    x2,
                    baseline_y,
                    font_size_px,
                    ..
                } => {
                    if !x1.is_finite()
                        || !x2.is_finite()
                        || !baseline_y.is_finite()
                        || !font_size_px.is_finite()
                    {
                        report.push_error(
                            ValidationCode::NonFiniteCoordinate,
                            page_index,
                            &p,
                            "TabLeader contains non-finite coordinates",
                        );
                    }
                }
                PaintCommand::TextControlMark { rect, .. }
                | PaintCommand::DebugBox { rect, .. } => {
                    check_rect(*rect, page_index, &p, report);
                }
                PaintCommand::Annotation(link) => {
                    self.validate_link(link, page_index, &p, page_count, report);
                }
            }
        }

        if save_depth != 0 {
            report.push_error(
                ValidationCode::UnbalancedSaveStack,
                page_index,
                base_path,
                format!("unclosed Save stack depth: {save_depth}"),
            );
        }
        if clip_depth != 0 {
            report.push_error(
                ValidationCode::UnbalancedClipStack,
                page_index,
                base_path,
                format!("unclosed PushClip stack depth: {clip_depth}"),
            );
        }
        if opacity_depth != 0 {
            report.push_error(
                ValidationCode::UnbalancedOpacityStack,
                page_index,
                base_path,
                format!("unclosed PushOpacity stack depth: {opacity_depth}"),
            );
        }
    }

    fn validate_link(
        &self,
        link: &LinkAnnotation,
        page_index: Option<usize>,
        path: &str,
        page_count: Option<usize>,
        report: &mut PaintValidationReport,
    ) {
        check_rect(link.rect, page_index, path, report);
        match &link.target {
            LinkTarget::Uri(_) => {
                if self.strict_safe_links && !link.is_safe_target() {
                    report.push_error(
                        ValidationCode::UnsafeLinkUri,
                        page_index,
                        path,
                        "hyperlink uses a forbidden or empty URI scheme",
                    );
                }
            }
            LinkTarget::InternalDest { page, x, y } => {
                if !x.is_finite() || !y.is_finite() {
                    report.push_error(
                        ValidationCode::NonFiniteCoordinate,
                        page_index,
                        path,
                        "internal link destination coordinates must be finite",
                    );
                }
                if let Some(total) = page_count
                    && *page >= total
                {
                    report.push_error(
                        ValidationCode::InvalidLinkDestination,
                        page_index,
                        path,
                        format!("internal link targets page {page} out of {total} pages"),
                    );
                }
            }
        }
    }
}

/// Validate a legacy v1 [`PageLayerTree`] for finite coordinates, non-negative dimensions,
/// gradient stop bounds, and balanced `ClipRectPush`/`ClipPop` stacks.
#[allow(dead_code)]
pub(crate) fn validate_page_tree(tree: &PageLayerTree) -> PaintValidationReport {
    let mut report = PaintValidationReport::new();
    let pidx = Some(tree.page_index);

    if tree.schema_version != PAINT_IR_SCHEMA_VERSION {
        report.push_warning(
            ValidationCode::InvalidSchemaVersion,
            pidx,
            "schema_version",
            format!(
                "expected PageLayerTree schema_version {}, found {}",
                PAINT_IR_SCHEMA_VERSION, tree.schema_version
            ),
        );
    }

    check_page_dims(tree.width_px, tree.height_px, pidx, &mut report);

    for (l_idx, layer) in tree.layers.iter().enumerate() {
        let mut clip_depth: i32 = 0;
        for (o_idx, op) in layer.ops.iter().enumerate() {
            let p = format!("layers[{l_idx}].ops[{o_idx}]");
            match op {
                PaintOp::FillRect {
                    x,
                    y,
                    width,
                    height,
                    ..
                }
                | PaintOp::FillHatch {
                    x,
                    y,
                    width,
                    height,
                    ..
                }
                | PaintOp::DrawImage {
                    x,
                    y,
                    width,
                    height,
                    ..
                }
                | PaintOp::DebugBox {
                    x,
                    y,
                    width,
                    height,
                    ..
                } => {
                    check_rect(
                        crate::paint::rect_px(*x, *y, *width, *height),
                        pidx,
                        &p,
                        &mut report,
                    );
                }
                PaintOp::FillGradient {
                    x,
                    y,
                    width,
                    height,
                    angle_deg,
                    stops,
                } => {
                    check_rect(
                        crate::paint::rect_px(*x, *y, *width, *height),
                        pidx,
                        &p,
                        &mut report,
                    );
                    if !angle_deg.is_finite() {
                        report.push_error(
                            ValidationCode::NonFiniteCoordinate,
                            pidx,
                            &p,
                            "FillGradient angle_deg must be finite",
                        );
                    }
                    if stops.is_empty()
                        || stops
                            .iter()
                            .any(|(off, _)| !off.is_finite() || *off < 0.0 || *off > 1.0)
                    {
                        report.push_error(
                            ValidationCode::InvalidGradientStops,
                            pidx,
                            &p,
                            "FillGradient stops must be non-empty with offsets in [0.0, 1.0]",
                        );
                    }
                }
                PaintOp::StrokeLine {
                    x1,
                    y1,
                    x2,
                    y2,
                    width,
                    ..
                } => {
                    if !x1.is_finite()
                        || !y1.is_finite()
                        || !x2.is_finite()
                        || !y2.is_finite()
                        || !width.is_finite()
                    {
                        report.push_error(
                            ValidationCode::NonFiniteCoordinate,
                            pidx,
                            &p,
                            "StrokeLine contains non-finite coordinates",
                        );
                    } else if *width < 0.0 {
                        report.push_error(
                            ValidationCode::NegativeDimension,
                            pidx,
                            &p,
                            "StrokeLine width must be non-negative",
                        );
                    }
                }
                PaintOp::DrawEllipse {
                    cx,
                    cy,
                    rx,
                    ry,
                    stroke_width,
                    ..
                } => {
                    if !cx.is_finite()
                        || !cy.is_finite()
                        || !rx.is_finite()
                        || !ry.is_finite()
                        || !stroke_width.is_finite()
                    {
                        report.push_error(
                            ValidationCode::NonFiniteCoordinate,
                            pidx,
                            &p,
                            "DrawEllipse contains non-finite values",
                        );
                    } else if *rx < 0.0 || *ry < 0.0 || *stroke_width < 0.0 {
                        report.push_error(
                            ValidationCode::NegativeDimension,
                            pidx,
                            &p,
                            "DrawEllipse radii and stroke_width must be non-negative",
                        );
                    }
                }
                PaintOp::FillPath { cmds, .. } => {
                    if !crate::paint::commands::VectorPath::from_path_cmds(cmds).is_finite() {
                        report.push_error(
                            ValidationCode::NonFiniteCoordinate,
                            pidx,
                            &p,
                            "FillPath contains non-finite coordinates",
                        );
                    }
                }
                PaintOp::StrokePath { cmds, width, .. } => {
                    if !width.is_finite()
                        || !crate::paint::commands::VectorPath::from_path_cmds(cmds).is_finite()
                    {
                        report.push_error(
                            ValidationCode::NonFiniteCoordinate,
                            pidx,
                            &p,
                            "StrokePath contains non-finite coordinates",
                        );
                    } else if *width < 0.0 {
                        report.push_error(
                            ValidationCode::NegativeDimension,
                            pidx,
                            &p,
                            "StrokePath width must be non-negative",
                        );
                    }
                }
                PaintOp::TextRun {
                    x,
                    y,
                    font_size_px,
                    width_px,
                    ..
                } => {
                    if !x.is_finite()
                        || !y.is_finite()
                        || !font_size_px.is_finite()
                        || !width_px.is_finite()
                    {
                        report.push_error(
                            ValidationCode::NonFiniteCoordinate,
                            pidx,
                            &p,
                            "TextRun contains non-finite values",
                        );
                    } else if *font_size_px < 0.0 || *width_px < 0.0 {
                        report.push_error(
                            ValidationCode::NegativeDimension,
                            pidx,
                            &p,
                            "TextRun dimensions must be non-negative",
                        );
                    }
                }
                PaintOp::RotatedTextRun {
                    x,
                    y,
                    font_size_px,
                    width_px,
                    angle_deg,
                    ..
                } => {
                    if !x.is_finite()
                        || !y.is_finite()
                        || !font_size_px.is_finite()
                        || !width_px.is_finite()
                        || !angle_deg.is_finite()
                    {
                        report.push_error(
                            ValidationCode::NonFiniteCoordinate,
                            pidx,
                            &p,
                            "RotatedTextRun contains non-finite values",
                        );
                    } else if *font_size_px < 0.0 || *width_px < 0.0 {
                        report.push_error(
                            ValidationCode::NegativeDimension,
                            pidx,
                            &p,
                            "RotatedTextRun dimensions must be non-negative",
                        );
                    }
                }
                PaintOp::ClipRectPush {
                    x,
                    y,
                    width,
                    height,
                } => {
                    clip_depth += 1;
                    check_rect(
                        crate::paint::rect_px(*x, *y, *width, *height),
                        pidx,
                        &p,
                        &mut report,
                    );
                }
                PaintOp::ClipPop => {
                    clip_depth -= 1;
                    if clip_depth < 0 {
                        report.push_error(
                            ValidationCode::UnbalancedClipStack,
                            pidx,
                            &p,
                            "ClipPop without matching ClipRectPush",
                        );
                        clip_depth = 0;
                    }
                }
                PaintOp::TextStyleHint { .. } => {}
            }
        }
        if clip_depth != 0 {
            report.push_error(
                ValidationCode::UnbalancedClipStack,
                pidx,
                format!("layers[{l_idx}]"),
                format!("unclosed ClipRectPush stack depth: {clip_depth}"),
            );
        }
    }

    report
}

/// Validate a hierarchical v2 [`SceneLayerTree`] using default [`PaintValidator`] settings.
pub fn validate_scene_tree(
    tree: &SceneLayerTree,
    resources: Option<&ResourceArena>,
) -> PaintValidationReport {
    PaintValidator::default().validate_scene(tree, resources, None)
}

/// Validate a full multi-page [`PaintDocument`] including arena resources, bookmarks, links,
/// and text source mappings.
pub fn validate_paint_document(doc: &PaintDocument) -> PaintValidationReport {
    PaintValidator::default().validate_document(doc)
}

/// Validate a [`BackendCapabilities`] descriptor against Paint IR invariants.
pub fn validate_capabilities(caps: &BackendCapabilities) -> PaintValidationReport {
    let mut report = PaintValidationReport::new();
    if !caps.is_self_consistent() {
        report.push_error(
            ValidationCode::InconsistentBackendCapabilities,
            None,
            &caps.name,
            "BackendCapabilities violates !(raster_only && vector_text) or clip_paths => clipping",
        );
    }
    report
}

fn check_page_dims(
    width_px: f64,
    height_px: f64,
    page_index: Option<usize>,
    report: &mut PaintValidationReport,
) {
    if !width_px.is_finite() || !height_px.is_finite() {
        report.push_error(
            ValidationCode::NonFiniteCoordinate,
            page_index,
            "page_dimensions",
            "page width_px and height_px must be finite",
        );
    } else if width_px < 0.0 || height_px < 0.0 {
        report.push_error(
            ValidationCode::NegativeDimension,
            page_index,
            "page_dimensions",
            format!("negative page dimensions: {width_px}x{height_px}"),
        );
    }
}

fn check_rect(
    rect: RectPx,
    page_index: Option<usize>,
    path: &str,
    report: &mut PaintValidationReport,
) {
    if !rect.x.is_finite()
        || !rect.y.is_finite()
        || !rect.width.is_finite()
        || !rect.height.is_finite()
    {
        report.push_error(
            ValidationCode::NonFiniteCoordinate,
            page_index,
            path,
            "rectangle contains non-finite coordinates",
        );
    } else if rect.width < 0.0 || rect.height < 0.0 {
        report.push_error(
            ValidationCode::NegativeDimension,
            page_index,
            path,
            format!(
                "negative rectangle dimensions: {}x{}",
                rect.width, rect.height
            ),
        );
    }
}

fn check_opacity(
    opacity: f32,
    page_index: Option<usize>,
    path: &str,
    report: &mut PaintValidationReport,
) {
    if !opacity.is_finite() || !(0.0..=1.0).contains(&opacity) {
        report.push_error(
            ValidationCode::InvalidOpacityRange,
            page_index,
            path,
            format!("opacity {opacity} must be finite and in [0.0, 1.0]"),
        );
    }
}

fn check_brush(
    brush: &PaintBrush,
    page_index: Option<usize>,
    path: &str,
    resources: Option<&ResourceArena>,
    report: &mut PaintValidationReport,
) {
    if !brush.is_finite() {
        report.push_error(
            ValidationCode::NonFiniteCoordinate,
            page_index,
            path,
            "brush contains non-finite or negative parameters",
        );
    }
    match brush {
        PaintBrush::LinearGradient { stops, .. }
        | PaintBrush::RadialGradient { stops, .. }
        | PaintBrush::ConicalGradient { stops, .. }
        | PaintBrush::SquareGradient { stops, .. } => {
            if stops.is_empty()
                || stops
                    .iter()
                    .any(|s| !s.offset.is_finite() || s.offset < 0.0 || s.offset > 1.0)
            {
                report.push_error(
                    ValidationCode::InvalidGradientStops,
                    page_index,
                    path,
                    "gradient brush stops must be non-empty with offsets in [0.0, 1.0]",
                );
            }
        }
        PaintBrush::ImagePattern {
            resource_id,
            opacity,
            ..
        } => {
            check_opacity(*opacity, page_index, path, report);
            if let Some(arena) = resources
                && !arena.contains_image(*resource_id)
            {
                report.push_error(
                    ValidationCode::MissingImageResource,
                    page_index,
                    path,
                    format!(
                        "ImagePattern references missing ImageResourceId({})",
                        resource_id.0
                    ),
                );
            }
        }
        PaintBrush::Solid(_) | PaintBrush::HatchPattern { .. } => {}
    }
}

fn validate_bookmark(
    node: &BookmarkNode,
    page_count: usize,
    path: &str,
    report: &mut PaintValidationReport,
) {
    if !node.y.is_finite() {
        report.push_error(
            ValidationCode::NonFiniteCoordinate,
            Some(node.page),
            path,
            "bookmark y coordinate must be finite",
        );
    }
    if page_count > 0 && node.page >= page_count {
        report.push_error(
            ValidationCode::InvalidBookmarkPage,
            Some(node.page),
            path,
            format!(
                "bookmark '{}' targets page {} out of {} pages",
                node.title, node.page, page_count
            ),
        );
    }
    for (i, ch) in node.children.iter().enumerate() {
        validate_bookmark(ch, page_count, &format!("{path}.children[{i}]"), report);
    }
}
