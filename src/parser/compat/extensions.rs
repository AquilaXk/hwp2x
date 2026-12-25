//! KS X 6101 / OWPML `hp10:` / `ha:` / `hc:` extension catalog & `<hp:switch>` capability evaluator.
//!
//! Decides `<hp:case required-namespace="...">` vs `<hp:default>` branches according to a
//! caller-configurable [`CapabilityProfile`], supports nested `<hp:switch>` stacks and
//! multi-URI `required-namespace` lists, and extracts structured summaries of `hp10:`
//! (modern shapes, shadows, effects, smart tables), `ha:` (animation/media/app settings),
//! and `hc:` (core geometry/brush/unit types) extensions.

use crate::error::Result;
use quick_xml::Reader;
use quick_xml::Writer;
use quick_xml::events::{BytesStart, Event};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::io::Cursor;

// ── Canonical KS X 6101 / OWPML Namespace URIs ──────────────────────────────

pub const NS_HP_2011: &str = "http://www.hancom.co.kr/hwpml/2011/paragraph";
pub const NS_HS_2011: &str = "http://www.hancom.co.kr/hwpml/2011/section";
pub const NS_HH_2011: &str = "http://www.hancom.co.kr/hwpml/2011/head";
pub const NS_HC_2011: &str = "http://www.hancom.co.kr/hwpml/2011/core";
pub const NS_HA_2011: &str = "http://www.hancom.co.kr/hwpml/2011/app";
pub const NS_HV_2011: &str = "http://www.hancom.co.kr/hwpml/2011/version";
pub const NS_HMP_2011: &str = "http://www.hancom.co.kr/hwpml/2011/master-page";
pub const NS_HHIS_2011: &str = "http://www.hancom.co.kr/hwpml/2011/history";
pub const NS_HWP_UNIT_CHAR_2016: &str = "http://www.hancom.co.kr/hwpml/2016/HwpUnitChar";
pub const NS_OOXML_CHART_2016: &str = "http://www.hancom.co.kr/hwpml/2016/ooxmlchart";
pub const NS_HP10_2016: &str = "http://www.hancom.co.kr/hwpml/2016/paragraph";
pub const NS_HP10_ALT: &str = "http://www.hancom.co.kr/hwpml/2016/hp10";
pub const NS_HA_ANIMATION_2016: &str = "http://www.hancom.co.kr/hwpml/2016/animation";
pub const NS_HA_MEDIA_2016: &str = "http://www.hancom.co.kr/hwpml/2016/media";
pub const NS_META_2016: &str = "http://www.hancom.co.kr/hwpml/2016/meta";
pub const NS_OWPML_2024_PARAGRAPH: &str = "http://www.owpml.org/owpml/2024/paragraph";
pub const NS_OWPML_2024_CORE: &str = "http://www.owpml.org/owpml/2024/core";
pub const NS_OWPML_2024_APP: &str = "http://www.owpml.org/owpml/2024/app";

/// Classification of a KS X 6101 / OWPML XML namespace URI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ExtensionNamespace {
    /// Core `hp:`/`hh:`/`hs:`/`hv:`/`hmp:`/`hhis:` 2011 document namespaces.
    CoreOwpml,
    /// `hc:` core data types (geometry, colors, fills, units).
    HcCore,
    /// `HwpUnitChar` explicit `HWPUNIT` vs `CHAR` unit switching (Hancom 2016/2018+).
    HwpUnitChar,
    /// `hp10:` modern shapes, shadows, glow/reflection/soft-edge effects, smart tables.
    Hp10,
    /// `ooxmlchart` DrawingML embedded charts.
    OoxmlChart,
    /// `ha:` application settings, animation, transition & multimedia extensions.
    HaMediaAnimation,
    /// KS X 6101:2024 OWPML standard namespaces (`owpml.org/owpml/2024/*`).
    KsX6101_2024,
    /// Unrecognized / third-party namespace URI.
    Unknown,
}

impl ExtensionNamespace {
    /// Classify a namespace URI (case-insensitive on host/scheme, tolerant of trailing slashes).
    pub fn classify(uri: &str) -> Self {
        let trimmed = uri.trim().trim_end_matches('/');
        if trimmed.is_empty() {
            return Self::CoreOwpml;
        }
        let lower = trimmed.to_ascii_lowercase();
        if lower.contains("hwpunitchar") {
            Self::HwpUnitChar
        } else if lower.contains("ooxmlchart") {
            Self::OoxmlChart
        } else if lower.ends_with("/hp10")
            || lower.contains("/hwpml/2016/paragraph")
            || lower.contains("/hwpml/2016/hp10")
            || lower.contains("/hwpml/2018/")
            || lower.contains("/hwpml/2020/")
            || lower.contains("/hwpml/2024/")
        {
            Self::Hp10
        } else if lower.contains("/hwpml/2016/animation")
            || lower.contains("/hwpml/2016/media")
            || lower.ends_with("/app")
        {
            Self::HaMediaAnimation
        } else if lower.ends_with("/core") && lower.contains("hwpml") {
            Self::HcCore
        } else if lower.contains("owpml.org/owpml/2024") {
            if lower.ends_with("/core") {
                Self::HcCore
            } else if lower.ends_with("/app") {
                Self::HaMediaAnimation
            } else {
                Self::KsX6101_2024
            }
        } else if lower.contains("hancom.co.kr/hwpml/2011/")
            || lower.contains("hancom.co.kr/hwpml/2016/meta")
        {
            Self::CoreOwpml
        } else {
            Self::Unknown
        }
    }
}

/// Feature capability flags governing `<hp:switch>` branch selection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityProfile {
    pub name: String,
    pub support_core_owpml: bool,
    pub support_hc_core: bool,
    pub support_hwp_unit_char: bool,
    pub support_hp10_shapes: bool,
    pub support_hp10_effects: bool,
    pub support_hp10_smart_tables: bool,
    pub support_ooxml_chart: bool,
    pub support_ha_animation_media: bool,
    pub support_ksx6101_2024: bool,
    /// Explicitly enabled custom namespace URIs.
    pub extra_supported_uris: BTreeSet<String>,
    /// Explicitly blocked namespace URIs (overrides feature flags).
    pub blocked_uris: BTreeSet<String>,
}

impl Default for CapabilityProfile {
    fn default() -> Self {
        Self::full()
    }
}

impl CapabilityProfile {
    /// Full modern Hancom 2024 / KS X 6101 capability profile supporting all known extensions.
    pub fn full() -> Self {
        Self {
            name: "full-ksx6101-2024".to_string(),
            support_core_owpml: true,
            support_hc_core: true,
            support_hwp_unit_char: true,
            support_hp10_shapes: true,
            support_hp10_effects: true,
            support_hp10_smart_tables: true,
            support_ooxml_chart: true,
            support_ha_animation_media: true,
            support_ksx6101_2024: true,
            extra_supported_uris: BTreeSet::new(),
            blocked_uris: BTreeSet::new(),
        }
    }

    /// Hancom 2018/2020 profile (`HwpUnitChar`, `ooxmlchart`, `hp10` shapes/effects, no 2024 OWPML).
    pub fn hancom_2018() -> Self {
        Self {
            name: "hancom-2018".to_string(),
            support_core_owpml: true,
            support_hc_core: true,
            support_hwp_unit_char: true,
            support_hp10_shapes: true,
            support_hp10_effects: true,
            support_hp10_smart_tables: false,
            support_ooxml_chart: true,
            support_ha_animation_media: true,
            support_ksx6101_2024: false,
            extra_supported_uris: BTreeSet::new(),
            blocked_uris: BTreeSet::new(),
        }
    }

    /// Legacy Hancom 2014 / OWPML 2011 baseline profile (falls back to `<hp:default>` for 2016+ extensions).
    pub fn hancom_2014() -> Self {
        Self {
            name: "hancom-2014-owpml2011".to_string(),
            support_core_owpml: true,
            support_hc_core: true,
            support_hwp_unit_char: false,
            support_hp10_shapes: false,
            support_hp10_effects: false,
            support_hp10_smart_tables: false,
            support_ooxml_chart: false,
            support_ha_animation_media: false,
            support_ksx6101_2024: false,
            extra_supported_uris: BTreeSet::new(),
            blocked_uris: BTreeSet::new(),
        }
    }

    /// Minimal legacy profile forcing `<hp:default>` for every extension namespace.
    pub fn minimal_legacy() -> Self {
        Self {
            name: "minimal-legacy".to_string(),
            support_core_owpml: true,
            support_hc_core: true,
            support_hwp_unit_char: false,
            support_hp10_shapes: false,
            support_hp10_effects: false,
            support_hp10_smart_tables: false,
            support_ooxml_chart: false,
            support_ha_animation_media: false,
            support_ksx6101_2024: false,
            extra_supported_uris: BTreeSet::new(),
            blocked_uris: BTreeSet::new(),
        }
    }

    pub fn with_namespace(mut self, uri: impl Into<String>) -> Self {
        let s = uri.into();
        self.blocked_uris.remove(&s);
        self.extra_supported_uris.insert(s);
        self
    }

    pub fn without_namespace(mut self, uri: impl Into<String>) -> Self {
        let s = uri.into();
        self.extra_supported_uris.remove(&s);
        self.blocked_uris.insert(s);
        self
    }

    /// Evaluate whether a single namespace URI is supported by this profile.
    pub fn supports_namespace(&self, uri: &str) -> bool {
        let trimmed = uri.trim();
        if trimmed.is_empty() {
            return true;
        }
        if self
            .blocked_uris
            .iter()
            .any(|b| b.eq_ignore_ascii_case(trimmed))
        {
            return false;
        }
        if self
            .extra_supported_uris
            .iter()
            .any(|u| u.eq_ignore_ascii_case(trimmed))
        {
            return true;
        }
        match ExtensionNamespace::classify(trimmed) {
            ExtensionNamespace::CoreOwpml => self.support_core_owpml,
            ExtensionNamespace::HcCore => self.support_hc_core,
            ExtensionNamespace::HwpUnitChar => self.support_hwp_unit_char,
            ExtensionNamespace::Hp10 => {
                self.support_hp10_shapes
                    || self.support_hp10_effects
                    || self.support_hp10_smart_tables
            }
            ExtensionNamespace::OoxmlChart => self.support_ooxml_chart,
            ExtensionNamespace::HaMediaAnimation => self.support_ha_animation_media,
            ExtensionNamespace::KsX6101_2024 => self.support_ksx6101_2024,
            ExtensionNamespace::Unknown => false,
        }
    }

    /// Evaluate a `required-namespace` attribute string (may contain whitespace-separated URIs;
    /// ALL required namespaces must be supported).
    pub fn satisfies_required_namespaces(&self, required_attr: &str) -> bool {
        let mut any = false;
        for token in required_attr.split_whitespace() {
            any = true;
            if !self.supports_namespace(token) {
                return false;
            }
        }
        // Empty `required-namespace` trivially matches.
        let _ = any;
        true
    }
}

/// Decision made for a single `<hp:switch>` block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SwitchDecision {
    MatchedCase {
        case_index: usize,
        required_namespaces: Vec<String>,
    },
    SelectedDefault,
    NoBranchMatched,
}

#[derive(Debug, Clone)]
struct SwitchScope {
    case_index: usize,
    matched: bool,
    decision: SwitchDecision,
    /// When `true`, events inside the current `<hp:case>`/`<hp:default>` are skipped.
    skipping_branch: bool,
    /// Nesting depth inside a skipped branch (`0` when not skipping).
    skip_depth: usize,
    /// Whether currently inside an active `<hp:case>` or `<hp:default>` wrapper tag.
    in_active_branch: bool,
}

/// Stateful evaluator for arbitrarily nested `<hp:switch>` / `<hp:case>` / `<hp:default>` trees.
#[derive(Debug, Clone)]
pub struct SwitchEvaluator {
    profile: CapabilityProfile,
    stack: Vec<SwitchScope>,
    decisions: Vec<SwitchDecision>,
}

impl SwitchEvaluator {
    pub fn new(profile: CapabilityProfile) -> Self {
        Self {
            profile,
            stack: Vec::new(),
            decisions: Vec::new(),
        }
    }

    pub fn profile(&self) -> &CapabilityProfile {
        &self.profile
    }

    /// Returns `true` if the current XML cursor position is inside a skipped `<hp:case>` or `<hp:default>`.
    #[inline]
    pub fn is_skipping(&self) -> bool {
        self.stack.iter().any(|s| s.skipping_branch)
    }

    /// Returns all completed `<hp:switch>` decisions in document order.
    pub fn decisions(&self) -> &[SwitchDecision] {
        &self.decisions
    }

    /// Process a start element. Returns `true` if this element is a switch control wrapper
    /// (`switch`, `case`, `default`) consumed by the evaluator itself.
    pub fn on_start(&mut self, local_name: &str, required_namespace: Option<&str>) -> bool {
        if let Some(top) = self.stack.last_mut()
            && top.skipping_branch
        {
            top.skip_depth += 1;
            return false;
        }

        match local_name {
            "switch" => {
                self.stack.push(SwitchScope {
                    case_index: 0,
                    matched: false,
                    decision: SwitchDecision::NoBranchMatched,
                    skipping_branch: false,
                    skip_depth: 0,
                    in_active_branch: false,
                });
                true
            }
            "case" => {
                if let Some(top) = self.stack.last_mut() {
                    let idx = top.case_index;
                    top.case_index += 1;
                    let req = required_namespace.unwrap_or("");
                    let supported = self.profile.satisfies_required_namespaces(req);
                    if !top.matched && supported {
                        top.matched = true;
                        top.in_active_branch = true;
                        top.skipping_branch = false;
                        top.decision = SwitchDecision::MatchedCase {
                            case_index: idx,
                            required_namespaces: req
                                .split_whitespace()
                                .map(ToOwned::to_owned)
                                .collect(),
                        };
                    } else {
                        top.skipping_branch = true;
                        top.skip_depth = 1;
                    }
                    true
                } else {
                    false
                }
            }
            "default" => {
                if let Some(top) = self.stack.last_mut() {
                    if !top.matched {
                        top.matched = true;
                        top.in_active_branch = true;
                        top.skipping_branch = false;
                        top.decision = SwitchDecision::SelectedDefault;
                    } else {
                        top.skipping_branch = true;
                        top.skip_depth = 1;
                    }
                    true
                } else {
                    false
                }
            }
            _ => false,
        }
    }

    /// Process an empty (self-closing) element like `<hp:case required-namespace="..."/>`.
    /// Returns `true` if consumed by the switch evaluator.
    pub fn on_empty(&mut self, local_name: &str, required_namespace: Option<&str>) -> bool {
        if self.is_skipping() {
            return false;
        }
        match local_name {
            "switch" => {
                self.decisions.push(SwitchDecision::NoBranchMatched);
                true
            }
            "case" => {
                if let Some(top) = self.stack.last_mut() {
                    let idx = top.case_index;
                    top.case_index += 1;
                    let req = required_namespace.unwrap_or("");
                    if !top.matched && self.profile.satisfies_required_namespaces(req) {
                        top.matched = true;
                        top.decision = SwitchDecision::MatchedCase {
                            case_index: idx,
                            required_namespaces: req
                                .split_whitespace()
                                .map(ToOwned::to_owned)
                                .collect(),
                        };
                    }
                    true
                } else {
                    false
                }
            }
            "default" => {
                if let Some(top) = self.stack.last_mut() {
                    if !top.matched {
                        top.matched = true;
                        top.decision = SwitchDecision::SelectedDefault;
                    }
                    true
                } else {
                    false
                }
            }
            _ => false,
        }
    }

    /// Process an end element. Returns `true` if this end element closes a switch wrapper.
    pub fn on_end(&mut self, local_name: &str) -> bool {
        if let Some(top) = self.stack.last_mut()
            && top.skipping_branch
        {
            if top.skip_depth > 0 {
                top.skip_depth -= 1;
            }
            if top.skip_depth == 0 {
                top.skipping_branch = false;
                return matches!(local_name, "case" | "default");
            }
            return false;
        }

        match local_name {
            "case" | "default" => {
                if let Some(top) = self.stack.last_mut()
                    && top.in_active_branch
                {
                    top.in_active_branch = false;
                    return true;
                }
                false
            }
            "switch" => {
                if let Some(scope) = self.stack.pop() {
                    self.decisions.push(scope.decision);
                    return true;
                }
                false
            }
            _ => false,
        }
    }
}

/// Detected KS X 6101 extension element captured while resolving/scanning XML.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetectedExtensionElement {
    pub prefix: String,
    pub local_name: String,
    pub namespace: ExtensionNamespace,
    pub category: ExtensionCategory,
}

/// Semantic category for `hp10:`, `ha:`, and `hc:` extension elements.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ExtensionCategory {
    /// `hp10:` modern shape geometry (`smartShape`, `modernRect`, `freeform`, `svgObject`, etc.).
    Hp10ModernShape,
    /// `hp10:` shadows, glow, soft-edge, reflection, 3D effects.
    Hp10Effect,
    /// `hp10:` smart tables, banded styles, conditional cell styles.
    Hp10SmartTable,
    /// `ha:` animation, transition, timeline, audio/video media extensions.
    HaAnimationMedia,
    /// `hc:` core types (`fillBrush`, `winBrush`, `gradation`, `imgBrush`, `left/right/intent/prev/next`, `pt`, `img`).
    HcCoreType,
    /// `HwpUnitChar` explicit `unit="HWPUNIT"` / `unit="CHAR"` sizing.
    HwpUnitChar,
    /// Other recognized namespace extension.
    Other,
}

/// Result of resolving all `<hp:switch>` elements in an HWPX XML payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedSwitchXml {
    /// Resolved XML with `<hp:switch>`/`<hp:case>`/`<hp:default>` wrappers evaluated & unwrapped.
    pub xml: String,
    /// Decision made for every `<hp:switch>` block encountered.
    pub decisions: Vec<SwitchDecision>,
    /// Extension elements (`hp10:`, `ha:`, `hc:`, `HwpUnitChar`) active in the resolved XML.
    pub active_extensions: Vec<DetectedExtensionElement>,
}

/// Evaluate and unwrap all `<hp:switch>` blocks in `xml` according to `profile`,
/// while cataloging all active `hp10:`, `ha:`, and `hc:` extension elements.
pub fn resolve_xml_switches(xml: &str, profile: &CapabilityProfile) -> Result<ResolvedSwitchXml> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut writer = Writer::new(Cursor::new(Vec::new()));
    let mut evaluator = SwitchEvaluator::new(profile.clone());
    let mut active_extensions: Vec<DetectedExtensionElement> = Vec::new();
    let mut ns_bindings: Vec<(String, String)> = Vec::new();
    let mut buf = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                collect_xmlns(&e, &mut ns_bindings);
                let (prefix, local) = split_qname(e.name().as_ref());
                let req = extract_attr_value(&e, "required-namespace");
                if evaluator.on_start(&local, req.as_deref()) {
                    buf.clear();
                    continue;
                }
                if !evaluator.is_skipping() {
                    record_extension_element(
                        &prefix,
                        &local,
                        &e,
                        &ns_bindings,
                        &mut active_extensions,
                    );
                    writer.write_event(Event::Start(e.into_owned()))?;
                }
            }
            Ok(Event::Empty(e)) => {
                collect_xmlns(&e, &mut ns_bindings);
                let (prefix, local) = split_qname(e.name().as_ref());
                let req = extract_attr_value(&e, "required-namespace");
                if evaluator.on_empty(&local, req.as_deref()) {
                    buf.clear();
                    continue;
                }
                if !evaluator.is_skipping() {
                    record_extension_element(
                        &prefix,
                        &local,
                        &e,
                        &ns_bindings,
                        &mut active_extensions,
                    );
                    writer.write_event(Event::Empty(e.into_owned()))?;
                }
            }
            Ok(Event::End(e)) => {
                let (_, local) = split_qname(e.name().as_ref());
                if evaluator.on_end(&local) {
                    buf.clear();
                    continue;
                }
                if !evaluator.is_skipping() {
                    writer.write_event(Event::End(e.into_owned()))?;
                }
            }
            Ok(Event::Eof) => break,
            Ok(ev) => {
                if !evaluator.is_skipping() {
                    writer.write_event(ev.into_owned())?;
                }
            }
            Err(e) => return Err(e.into()),
        }
        buf.clear();
    }

    let out_bytes = writer.into_inner().into_inner();
    let out_xml = String::from_utf8_lossy(&out_bytes).into_owned();
    Ok(ResolvedSwitchXml {
        xml: out_xml,
        decisions: evaluator.decisions().to_vec(),
        active_extensions,
    })
}

/// Classify a `(prefix, local_name)` pair into a structured [`DetectedExtensionElement`] if it belongs
/// to `hp10:`, `ha:`, `hc:`, or uses `HwpUnitChar` attributes.
fn record_extension_element(
    prefix: &str,
    local: &str,
    e: &BytesStart<'_>,
    ns_bindings: &[(String, String)],
    out: &mut Vec<DetectedExtensionElement>,
) {
    let uri = ns_bindings
        .iter()
        .rev()
        .find(|(p, _)| p == prefix)
        .map(|(_, u)| u.as_str());

    let ns = if let Some(u) = uri {
        ExtensionNamespace::classify(u)
    } else if prefix.eq_ignore_ascii_case("hp10") {
        ExtensionNamespace::Hp10
    } else if prefix.eq_ignore_ascii_case("ha") {
        ExtensionNamespace::HaMediaAnimation
    } else if prefix.eq_ignore_ascii_case("hc") {
        ExtensionNamespace::HcCore
    } else {
        ExtensionNamespace::CoreOwpml
    };

    let lower = local.to_ascii_lowercase();
    let category = match ns {
        ExtensionNamespace::Hp10 => {
            if lower.contains("shadow")
                || lower.contains("effect")
                || lower.contains("glow")
                || lower.contains("softedge")
                || lower.contains("reflection")
            {
                Some(ExtensionCategory::Hp10Effect)
            } else if lower.contains("table")
                || lower.contains("tbl")
                || lower.contains("cellzone")
                || lower.contains("smarttbl")
            {
                Some(ExtensionCategory::Hp10SmartTable)
            } else {
                Some(ExtensionCategory::Hp10ModernShape)
            }
        }
        ExtensionNamespace::HaMediaAnimation => Some(ExtensionCategory::HaAnimationMedia),
        ExtensionNamespace::HcCore => {
            let has_unit_char = extract_attr_value(e, "unit")
                .map(|u| u.eq_ignore_ascii_case("HWPUNIT") || u.eq_ignore_ascii_case("CHAR"))
                .unwrap_or(false);
            if has_unit_char {
                Some(ExtensionCategory::HwpUnitChar)
            } else {
                Some(ExtensionCategory::HcCoreType)
            }
        }
        ExtensionNamespace::HwpUnitChar => Some(ExtensionCategory::HwpUnitChar),
        _ => {
            if extract_attr_value(e, "unit")
                .map(|u| u.eq_ignore_ascii_case("HWPUNIT") || u.eq_ignore_ascii_case("CHAR"))
                .unwrap_or(false)
            {
                Some(ExtensionCategory::HwpUnitChar)
            } else {
                None
            }
        }
    };

    if let Some(cat) = category {
        out.push(DetectedExtensionElement {
            prefix: prefix.to_string(),
            local_name: local.to_string(),
            namespace: ns,
            category: cat,
        });
    }
}

fn collect_xmlns(e: &BytesStart<'_>, bindings: &mut Vec<(String, String)>) {
    for attr in e.attributes().flatten() {
        let key = std::str::from_utf8(attr.key.as_ref()).unwrap_or("");
        if let Some(prefix) = key.strip_prefix("xmlns:")
            && let Ok(val) = attr.unescape_value()
        {
            bindings.push((prefix.to_string(), val.into_owned()));
        }
    }
}

fn extract_attr_value(e: &BytesStart<'_>, target: &str) -> Option<String> {
    for attr in e.attributes().flatten() {
        let key = std::str::from_utf8(attr.key.as_ref()).unwrap_or("");
        let local = key.rsplit(':').next().unwrap_or(key);
        if local.eq_ignore_ascii_case(target)
            && let Ok(val) = attr.unescape_value()
        {
            return Some(val.into_owned());
        }
    }
    None
}

fn split_qname(raw: &[u8]) -> (String, String) {
    let s = std::str::from_utf8(raw).unwrap_or("");
    match s.split_once(':') {
        Some((p, l)) => (p.to_string(), l.to_string()),
        None => (String::new(), s.to_string()),
    }
}
