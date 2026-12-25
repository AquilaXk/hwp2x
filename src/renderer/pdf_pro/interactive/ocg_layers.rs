//! Optional Content Groups (`/OCProperties`, `/OCG`, `/OCMD`) & Layer Content Wrappers
//! (ISO 32000-1 §8.11).
//!
//! Capabilities:
//! - Semantic layer presets: `PrintOnly`, `ScreenOnly`, `Watermark`, `Annotations`, `Redactions`,
//!   `DraftGrid`, `KoreanTranslation`, `EnglishTranslation`, plus arbitrary custom layers
//! - Full `/Usage` dictionaries (`/Print` + `/PrintState` + `/Subtype`, `/View` + `/ViewState`,
//!   `/Export` + `/ExportState`, `/Language`, `/Zoom`, `/CreatorInfo`)
//! - Automatic `/AS` Usage Application Dictionaries so PDF viewers enforce `/Print` and `/View`
//!   usage states automatically during printing, viewing, and exporting
//! - Default configuration `/D` (`/Name`, `/Creator`, `/BaseState`, `/ON`, `/OFF`, hierarchical
//!   `/Order`, mutually-exclusive `/RBGroups`, `/Locked`, `/ListMode`) plus alternate `/Configs`
//! - Optional Content Membership Dictionaries (`/Type /OCMD`) supporting both `/P` policies
//!   (`AllOn`/`AnyOn`/`AnyOff`/`AllOff`) and PDF 1.6+ `/VE` boolean visibility expression trees
//! - Content stream wrappers (`/OC /ocN BDC ... EMC`) with nesting verifier and page
//!   `/Resources -> /Properties` registration
//! - Complete round-trip parser ([`parse_oc_properties_from_pdf`]).

use super::{encode_pdf_text_bytes, sanitize_coord};
use crate::error::{Hwp2xError, Result};
use crate::pdf_import::cmap::decode_pdf_text_string;
use crate::pdf_import::parser::{PdfDocument, PdfObj};
use crate::renderer::pdf_pro::{PdfObjectWriter, pdf_escape_name, serialize_pdf_obj};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};

/// Predefined semantic PDF layer categories with ISO 32000-1 compliant defaults.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum StandardLayerKind {
    /// Printed only (`PrintState = ON`, `ViewState = OFF`, initially `OFF` on screen).
    PrintOnly,
    /// Interactive screen display only (`ViewState = ON`, `PrintState = OFF`, initially `ON`).
    ScreenOnly,
    /// Document watermark overlay (`Print/Subtype = Watermark`, visible on screen and print).
    Watermark,
    /// Review annotations & editorial notes layer.
    Annotations,
    /// Redaction masks layer (printed, viewed, and exported; locked by default).
    Redactions,
    /// Non-printing layout & baseline draft grid (`ViewState = ON`, `PrintState = OFF`).
    DraftGrid,
    /// Korean translation language track (`ko-KR`, pairable in `/RBGroups` with `EnglishTranslation`).
    KoreanTranslation,
    /// English translation language track (`en-US`, pairable in `/RBGroups` with `KoreanTranslation`).
    EnglishTranslation,
    /// Custom application-defined layer.
    Custom(String),
}

impl StandardLayerKind {
    /// Canonical internal registry key for this layer kind.
    pub fn default_key(&self) -> String {
        match self {
            Self::PrintOnly => "print_only".to_string(),
            Self::ScreenOnly => "screen_only".to_string(),
            Self::Watermark => "watermark".to_string(),
            Self::Annotations => "annotations".to_string(),
            Self::Redactions => "redactions".to_string(),
            Self::DraftGrid => "draft_grid".to_string(),
            Self::KoreanTranslation => "korean_translation".to_string(),
            Self::EnglishTranslation => "english_translation".to_string(),
            Self::Custom(k) => k.clone(),
        }
    }

    /// Human-readable default display name shown in the PDF viewer Layers sidebar.
    pub fn default_display_name(&self) -> String {
        match self {
            Self::PrintOnly => "Print Only".to_string(),
            Self::ScreenOnly => "Screen Only".to_string(),
            Self::Watermark => "Watermark".to_string(),
            Self::Annotations => "Annotations".to_string(),
            Self::Redactions => "Redactions".to_string(),
            Self::DraftGrid => "Draft Grid".to_string(),
            Self::KoreanTranslation => "한국어 (Korean)".to_string(),
            Self::EnglishTranslation => "English".to_string(),
            Self::Custom(name) => name.clone(),
        }
    }
}

/// ISO 32000-1 §8.11.2.3 OCG `/Intent` value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum OcgIntent {
    #[default]
    View,
    Design,
    All,
}

impl OcgIntent {
    pub const fn as_pdf_name(self) -> &'static str {
        match self {
            Self::View => "View",
            Self::Design => "Design",
            Self::All => "All",
        }
    }

    pub fn from_pdf_name(name: &str) -> Option<Self> {
        match name {
            "View" => Some(Self::View),
            "Design" => Some(Self::Design),
            "All" => Some(Self::All),
            _ => None,
        }
    }
}

/// ISO 32000-1 `/ON` vs `/OFF` state for OCG usage dictionaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum OcgUsageState {
    #[default]
    On,
    Off,
}

impl OcgUsageState {
    pub const fn as_pdf_name(self) -> &'static str {
        match self {
            Self::On => "ON",
            Self::Off => "OFF",
        }
    }

    pub fn from_pdf_name(name: &str) -> Option<Self> {
        match name {
            "ON" => Some(Self::On),
            "OFF" => Some(Self::Off),
            _ => None,
        }
    }
}

/// ISO 32000-1 Table 102 `/Usage /Print /Subtype` categories.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OcgPrintSubtype {
    Trapping,
    PrintersMarks,
    Watermark,
    PageColor,
}

impl OcgPrintSubtype {
    pub const fn as_pdf_name(self) -> &'static str {
        match self {
            Self::Trapping => "Trapping",
            Self::PrintersMarks => "PrintersMarks",
            Self::Watermark => "Watermark",
            Self::PageColor => "PageColor",
        }
    }

    pub fn from_pdf_name(name: &str) -> Option<Self> {
        match name {
            "Trapping" => Some(Self::Trapping),
            "PrintersMarks" => Some(Self::PrintersMarks),
            "Watermark" => Some(Self::Watermark),
            "PageColor" => Some(Self::PageColor),
            _ => None,
        }
    }
}

/// `/Usage << /Print << /Subtype ... /PrintState /ON|/OFF >> >>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OcgPrintUsage {
    pub subtype: Option<OcgPrintSubtype>,
    pub print_state: OcgUsageState,
}

/// `/Usage << /Zoom << /min ... /max ... >> >>` zoom magnification visibility window.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OcgZoomRange {
    pub min: Option<f64>,
    pub max: Option<f64>,
}

/// `/Usage << /Language << /Lang (ko-KR) /Preferred /ON >> >>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OcgLanguageUsage {
    pub lang: String,
    pub preferred: OcgUsageState,
}

/// `/Usage << /CreatorInfo << /Creator (...) /Subtype /Artwork >> >>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OcgCreatorInfo {
    pub creator: String,
    pub subtype: String,
}

/// Complete ISO 32000-1 §8.11.4.4 `/Usage` dictionary for an OCG layer.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct OcgUsage {
    pub print: Option<OcgPrintUsage>,
    pub view: Option<OcgUsageState>,
    pub export: Option<OcgUsageState>,
    pub zoom: Option<OcgZoomRange>,
    pub language: Option<OcgLanguageUsage>,
    pub creator_info: Option<OcgCreatorInfo>,
}

impl OcgUsage {
    pub fn is_empty(&self) -> bool {
        self.print.is_none()
            && self.view.is_none()
            && self.export.is_none()
            && self.zoom.is_none()
            && self.language.is_none()
            && self.creator_info.is_none()
    }

    pub fn to_pdf_obj(&self) -> PdfObj {
        let mut usage = BTreeMap::new();
        if let Some(ref pr) = self.print {
            let mut d = BTreeMap::new();
            if let Some(st) = pr.subtype {
                d.insert(
                    "Subtype".to_string(),
                    PdfObj::Name(st.as_pdf_name().to_string()),
                );
            }
            d.insert(
                "PrintState".to_string(),
                PdfObj::Name(pr.print_state.as_pdf_name().to_string()),
            );
            usage.insert("Print".to_string(), PdfObj::Dict(d));
        }
        if let Some(vw) = self.view {
            let mut d = BTreeMap::new();
            d.insert(
                "ViewState".to_string(),
                PdfObj::Name(vw.as_pdf_name().to_string()),
            );
            usage.insert("View".to_string(), PdfObj::Dict(d));
        }
        if let Some(ex) = self.export {
            let mut d = BTreeMap::new();
            d.insert(
                "ExportState".to_string(),
                PdfObj::Name(ex.as_pdf_name().to_string()),
            );
            usage.insert("Export".to_string(), PdfObj::Dict(d));
        }
        if let Some(ref zm) = self.zoom {
            let mut d = BTreeMap::new();
            if let Some(mn) = zm.min {
                d.insert("min".to_string(), PdfObj::Real(sanitize_coord(mn).max(0.0)));
            }
            if let Some(mx) = zm.max {
                d.insert("max".to_string(), PdfObj::Real(sanitize_coord(mx).max(0.0)));
            }
            if !d.is_empty() {
                usage.insert("Zoom".to_string(), PdfObj::Dict(d));
            }
        }
        if let Some(ref lang) = self.language {
            let mut d = BTreeMap::new();
            d.insert(
                "Lang".to_string(),
                PdfObj::String(encode_pdf_text_bytes(&lang.lang, false)),
            );
            d.insert(
                "Preferred".to_string(),
                PdfObj::Name(lang.preferred.as_pdf_name().to_string()),
            );
            usage.insert("Language".to_string(), PdfObj::Dict(d));
        }
        if let Some(ref ci) = self.creator_info {
            let mut d = BTreeMap::new();
            d.insert(
                "Creator".to_string(),
                PdfObj::String(encode_pdf_text_bytes(&ci.creator, false)),
            );
            d.insert(
                "Subtype".to_string(),
                PdfObj::Name(if ci.subtype.is_empty() {
                    "Artwork".to_string()
                } else {
                    ci.subtype.clone()
                }),
            );
            usage.insert("CreatorInfo".to_string(), PdfObj::Dict(d));
        }
        PdfObj::Dict(usage)
    }

    pub fn from_pdf_dict(doc: &PdfDocument, dict: &BTreeMap<String, PdfObj>) -> Self {
        let print = dict
            .get("Print")
            .and_then(|v| doc.resolve(v))
            .and_then(PdfObj::as_dict)
            .and_then(|d| {
                let state = d
                    .get("PrintState")
                    .and_then(|v| doc.resolve(v))
                    .and_then(PdfObj::as_name)
                    .and_then(OcgUsageState::from_pdf_name)?;
                let subtype = d
                    .get("Subtype")
                    .and_then(|v| doc.resolve(v))
                    .and_then(PdfObj::as_name)
                    .and_then(OcgPrintSubtype::from_pdf_name);
                Some(OcgPrintUsage {
                    subtype,
                    print_state: state,
                })
            });

        let view = dict
            .get("View")
            .and_then(|v| doc.resolve(v))
            .and_then(PdfObj::as_dict)
            .and_then(|d| d.get("ViewState"))
            .and_then(|v| doc.resolve(v))
            .and_then(PdfObj::as_name)
            .and_then(OcgUsageState::from_pdf_name);

        let export = dict
            .get("Export")
            .and_then(|v| doc.resolve(v))
            .and_then(PdfObj::as_dict)
            .and_then(|d| d.get("ExportState"))
            .and_then(|v| doc.resolve(v))
            .and_then(PdfObj::as_name)
            .and_then(OcgUsageState::from_pdf_name);

        let zoom = dict
            .get("Zoom")
            .and_then(|v| doc.resolve(v))
            .and_then(PdfObj::as_dict)
            .map(|d| OcgZoomRange {
                min: d
                    .get("min")
                    .and_then(|v| doc.resolve(v))
                    .and_then(PdfObj::as_f64),
                max: d
                    .get("max")
                    .and_then(|v| doc.resolve(v))
                    .and_then(PdfObj::as_f64),
            });

        let language = dict
            .get("Language")
            .and_then(|v| doc.resolve(v))
            .and_then(PdfObj::as_dict)
            .and_then(|d| {
                let lang = d
                    .get("Lang")
                    .and_then(|v| doc.resolve(v))
                    .and_then(PdfObj::as_bytes)
                    .map(decode_pdf_text_string)?;
                let preferred = d
                    .get("Preferred")
                    .and_then(|v| doc.resolve(v))
                    .and_then(PdfObj::as_name)
                    .and_then(OcgUsageState::from_pdf_name)
                    .unwrap_or(OcgUsageState::On);
                Some(OcgLanguageUsage { lang, preferred })
            });

        let creator_info = dict
            .get("CreatorInfo")
            .and_then(|v| doc.resolve(v))
            .and_then(PdfObj::as_dict)
            .and_then(|d| {
                let creator = d
                    .get("Creator")
                    .and_then(|v| doc.resolve(v))
                    .and_then(PdfObj::as_bytes)
                    .map(decode_pdf_text_string)?;
                let subtype = d
                    .get("Subtype")
                    .and_then(|v| doc.resolve(v))
                    .and_then(PdfObj::as_name)
                    .unwrap_or("Artwork")
                    .to_string();
                Some(OcgCreatorInfo { creator, subtype })
            });

        Self {
            print,
            view,
            export,
            zoom,
            language,
            creator_info,
        }
    }
}

/// Complete definition of a PDF Optional Content Group (`/Type /OCG`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OcgLayer {
    /// Unique internal key used to reference this layer in `/Order`, `/RBGroups`, `/OCMD`, and wraps.
    pub key: String,
    /// Display name shown in the PDF viewer's Layers panel (supports Korean/CJK UTF-16BE).
    pub name: String,
    /// Optional explicit PDF `/Resources /Properties` resource name (e.g. `"oc1"`); auto-assigned if `None`.
    pub resource_name: Option<String>,
    /// Semantic layer kind.
    pub kind: StandardLayerKind,
    /// OCG intents (default `[OcgIntent::View]`).
    pub intents: Vec<OcgIntent>,
    /// Initial visibility in `/D` default configuration (`true` → `/ON`, `false` → `/OFF`).
    pub default_on: bool,
    /// Lock layer toggle in viewer UI (`/Locked` array in `/D`).
    pub locked: bool,
    /// ISO 32000-1 `/Usage` metadata (`/Print`, `/View`, `/Export`, `/Language`, `/Zoom`).
    pub usage: OcgUsage,
}

impl OcgLayer {
    /// Construct a custom OCG layer with default View intent and initial ON state.
    pub fn new(key: impl Into<String>, name: impl Into<String>) -> Self {
        let key_str = key.into();
        let name_str = name.into();
        Self {
            key: key_str.clone(),
            name: name_str,
            resource_name: None,
            kind: StandardLayerKind::Custom(key_str),
            intents: vec![OcgIntent::View],
            default_on: true,
            locked: false,
            usage: OcgUsage::default(),
        }
    }

    /// Construct a pre-configured semantic OCG layer from [`StandardLayerKind`].
    pub fn from_preset(kind: StandardLayerKind) -> Self {
        let key = kind.default_key();
        let name = kind.default_display_name();
        match &kind {
            StandardLayerKind::PrintOnly => Self {
                key,
                name,
                resource_name: None,
                kind,
                intents: vec![OcgIntent::View],
                default_on: false,
                locked: false,
                usage: OcgUsage {
                    print: Some(OcgPrintUsage {
                        subtype: None,
                        print_state: OcgUsageState::On,
                    }),
                    view: Some(OcgUsageState::Off),
                    export: Some(OcgUsageState::On),
                    ..OcgUsage::default()
                },
            },
            StandardLayerKind::ScreenOnly => Self {
                key,
                name,
                resource_name: None,
                kind,
                intents: vec![OcgIntent::View],
                default_on: true,
                locked: false,
                usage: OcgUsage {
                    print: Some(OcgPrintUsage {
                        subtype: None,
                        print_state: OcgUsageState::Off,
                    }),
                    view: Some(OcgUsageState::On),
                    export: Some(OcgUsageState::Off),
                    ..OcgUsage::default()
                },
            },
            StandardLayerKind::Watermark => Self {
                key,
                name,
                resource_name: None,
                kind,
                intents: vec![OcgIntent::View, OcgIntent::Design],
                default_on: true,
                locked: false,
                usage: OcgUsage {
                    print: Some(OcgPrintUsage {
                        subtype: Some(OcgPrintSubtype::Watermark),
                        print_state: OcgUsageState::On,
                    }),
                    view: Some(OcgUsageState::On),
                    creator_info: Some(OcgCreatorInfo {
                        creator: "hwp2x".to_string(),
                        subtype: "Watermark".to_string(),
                    }),
                    ..OcgUsage::default()
                },
            },
            StandardLayerKind::Annotations => Self {
                key,
                name,
                resource_name: None,
                kind,
                intents: vec![OcgIntent::View],
                default_on: true,
                locked: false,
                usage: OcgUsage {
                    print: Some(OcgPrintUsage {
                        subtype: None,
                        print_state: OcgUsageState::On,
                    }),
                    view: Some(OcgUsageState::On),
                    ..OcgUsage::default()
                },
            },
            StandardLayerKind::Redactions => Self {
                key,
                name,
                resource_name: None,
                kind,
                intents: vec![OcgIntent::View, OcgIntent::Design],
                default_on: true,
                locked: true,
                usage: OcgUsage {
                    print: Some(OcgPrintUsage {
                        subtype: None,
                        print_state: OcgUsageState::On,
                    }),
                    view: Some(OcgUsageState::On),
                    export: Some(OcgUsageState::On),
                    ..OcgUsage::default()
                },
            },
            StandardLayerKind::DraftGrid => Self {
                key,
                name,
                resource_name: None,
                kind,
                intents: vec![OcgIntent::Design, OcgIntent::View],
                default_on: false,
                locked: false,
                usage: OcgUsage {
                    print: Some(OcgPrintUsage {
                        subtype: None,
                        print_state: OcgUsageState::Off,
                    }),
                    view: Some(OcgUsageState::On),
                    export: Some(OcgUsageState::Off),
                    ..OcgUsage::default()
                },
            },
            StandardLayerKind::KoreanTranslation => Self {
                key,
                name,
                resource_name: None,
                kind,
                intents: vec![OcgIntent::View],
                default_on: true,
                locked: false,
                usage: OcgUsage {
                    language: Some(OcgLanguageUsage {
                        lang: "ko-KR".to_string(),
                        preferred: OcgUsageState::On,
                    }),
                    ..OcgUsage::default()
                },
            },
            StandardLayerKind::EnglishTranslation => Self {
                key,
                name,
                resource_name: None,
                kind,
                intents: vec![OcgIntent::View],
                default_on: false,
                locked: false,
                usage: OcgUsage {
                    language: Some(OcgLanguageUsage {
                        lang: "en-US".to_string(),
                        preferred: OcgUsageState::On,
                    }),
                    ..OcgUsage::default()
                },
            },
            StandardLayerKind::Custom(_) => Self::new(key, name),
        }
    }

    pub fn with_name(mut self, name: impl Into<String>) -> Self {
        self.name = name.into();
        self
    }

    pub fn with_resource_name(mut self, res: impl Into<String>) -> Self {
        self.resource_name = Some(res.into());
        self
    }

    pub fn with_default_on(mut self, on: bool) -> Self {
        self.default_on = on;
        self
    }

    pub fn with_locked(mut self, locked: bool) -> Self {
        self.locked = locked;
        self
    }

    pub fn with_usage(mut self, usage: OcgUsage) -> Self {
        self.usage = usage;
        self
    }

    pub fn with_intents(mut self, intents: Vec<OcgIntent>) -> Self {
        self.intents = intents;
        self
    }
}

/// ISO 32000-1 Table 100 `/BaseState` for an OCG configuration dictionary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum OcgBaseState {
    #[default]
    On,
    Off,
    Unchanged,
}

impl OcgBaseState {
    pub const fn as_pdf_name(self) -> &'static str {
        match self {
            Self::On => "ON",
            Self::Off => "OFF",
            Self::Unchanged => "Unchanged",
        }
    }

    pub fn from_pdf_name(name: &str) -> Option<Self> {
        match name {
            "ON" => Some(Self::On),
            "OFF" => Some(Self::Off),
            "Unchanged" => Some(Self::Unchanged),
            _ => None,
        }
    }
}

/// ISO 32000-1 Table 100 `/ListMode` controlling which layers show in viewer UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum OcgListMode {
    #[default]
    AllPages,
    VisiblePages,
}

impl OcgListMode {
    pub const fn as_pdf_name(self) -> &'static str {
        match self {
            Self::AllPages => "AllPages",
            Self::VisiblePages => "VisiblePages",
        }
    }

    pub fn from_pdf_name(name: &str) -> Option<Self> {
        match name {
            "AllPages" => Some(Self::AllPages),
            "VisiblePages" => Some(Self::VisiblePages),
            _ => None,
        }
    }
}

/// Tree entry for `/OCProperties /D /Order` defining the Layers panel hierarchy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum OcgOrderItem {
    /// Reference to a single OCG layer by key.
    Layer(String),
    /// Named folder grouping child layers / nested sub-groups.
    Group {
        label: String,
        items: Vec<OcgOrderItem>,
    },
}

/// Mutually-exclusive radio-button group (`/RBGroups`) where activating one layer deactivates peers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OcgRadioGroup {
    pub member_keys: Vec<String>,
}

/// Alternate named OCG configuration stored in `/OCProperties /Configs [...]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OcgAlternateConfig {
    pub name: String,
    pub creator: Option<String>,
    pub base_state: OcgBaseState,
    pub on_keys: Vec<String>,
    pub off_keys: Vec<String>,
}

/// ISO 32000-1 Table 97 `/OCMD /P` visibility policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum OcmdPolicy {
    /// Visible only if ALL referenced OCGs are ON.
    #[default]
    AllOn,
    /// Visible if ANY referenced OCG is ON.
    AnyOn,
    /// Visible if ANY referenced OCG is OFF.
    AnyOff,
    /// Visible only if ALL referenced OCGs are OFF.
    AllOff,
}

impl OcmdPolicy {
    pub const fn as_pdf_name(self) -> &'static str {
        match self {
            Self::AllOn => "AllOn",
            Self::AnyOn => "AnyOn",
            Self::AnyOff => "AnyOff",
            Self::AllOff => "AllOff",
        }
    }

    pub fn from_pdf_name(name: &str) -> Option<Self> {
        match name {
            "AllOn" => Some(Self::AllOn),
            "AnyOn" => Some(Self::AnyOn),
            "AnyOff" => Some(Self::AnyOff),
            "AllOff" => Some(Self::AllOff),
            _ => None,
        }
    }
}

/// PDF 1.6+ `/OCMD /VE` boolean visibility expression tree (ISO 32000-1 §8.11.2.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum OcmdVisibilityExpr {
    Layer(String),
    Not(Box<OcmdVisibilityExpr>),
    And(Vec<OcmdVisibilityExpr>),
    Or(Vec<OcmdVisibilityExpr>),
}

impl OcmdVisibilityExpr {
    pub fn to_pdf_obj(&self, layer_ids: &HashMap<String, u32>) -> Result<PdfObj> {
        match self {
            Self::Layer(key) => {
                let id = layer_ids.get(key).copied().ok_or_else(|| {
                    Hwp2xError::InvalidIndex(format!(
                        "OCMD /VE expression references unknown OCG layer key '{key}'"
                    ))
                })?;
                Ok(PdfObj::Ref(id, 0))
            }
            Self::Not(inner) => Ok(PdfObj::Array(vec![
                PdfObj::Name("Not".to_string()),
                inner.to_pdf_obj(layer_ids)?,
            ])),
            Self::And(items) => {
                let mut arr = Vec::with_capacity(items.len() + 1);
                arr.push(PdfObj::Name("And".to_string()));
                for item in items {
                    arr.push(item.to_pdf_obj(layer_ids)?);
                }
                Ok(PdfObj::Array(arr))
            }
            Self::Or(items) => {
                let mut arr = Vec::with_capacity(items.len() + 1);
                arr.push(PdfObj::Name("Or".to_string()));
                for item in items {
                    arr.push(item.to_pdf_obj(layer_ids)?);
                }
                Ok(PdfObj::Array(arr))
            }
        }
    }
}

/// Optional Content Membership Dictionary (`/Type /OCMD`) combining multiple OCG layers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OcmdSpec {
    /// Unique internal key for referencing this OCMD in content streams or annotations.
    pub key: String,
    /// Optional explicit `/Resources /Properties` resource name (e.g. `"ocmd1"`).
    pub resource_name: Option<String>,
    /// Referenced OCG layer keys (`/OCGs`).
    pub ocg_keys: Vec<String>,
    /// Visibility policy (`/P`).
    pub policy: OcmdPolicy,
    /// Optional PDF 1.6+ boolean visibility expression (`/VE`).
    pub visibility_expr: Option<OcmdVisibilityExpr>,
}

impl OcmdSpec {
    pub fn new<I, S>(key: impl Into<String>, ocg_keys: I, policy: OcmdPolicy) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            key: key.into(),
            resource_name: None,
            ocg_keys: ocg_keys.into_iter().map(Into::into).collect(),
            policy,
            visibility_expr: None,
        }
    }

    pub fn with_visibility_expr(mut self, expr: OcmdVisibilityExpr) -> Self {
        self.visibility_expr = Some(expr);
        self
    }

    pub fn with_resource_name(mut self, res: impl Into<String>) -> Self {
        self.resource_name = Some(res.into());
        self
    }
}

/// Appended content stream fragment wrapped inside `/OC /<resource_name> BDC ... EMC`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageContentOverlay {
    /// Either a layer/OCMD key from `OcgRegistry` or an explicit resource name (`"oc1"`).
    pub resource_name: String,
    /// Raw PDF content stream operators (without outer `BDC`/`EMC`).
    pub content: Vec<u8>,
    /// Compress stream with FlateDecode when larger than 64 bytes.
    pub compress: bool,
}

/// Per-page OCG content wrapping configuration.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageContentLayerWrap {
    /// If `Some(key_or_res)`, wrap the page's pre-existing `/Contents` inside `/OC /<res> BDC ... EMC`.
    pub wrap_existing_with_resource: Option<String>,
    /// Additional content overlays appended after existing content, each wrapped in its own OCG layer.
    pub appended_streams: Vec<PageContentOverlay>,
}

impl PageContentLayerWrap {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn wrap_existing(mut self, layer_key: impl Into<String>) -> Self {
        self.wrap_existing_with_resource = Some(layer_key.into());
        self
    }

    pub fn append_layer_stream(
        mut self,
        layer_key: impl Into<String>,
        content: impl Into<Vec<u8>>,
        compress: bool,
    ) -> Self {
        self.appended_streams.push(PageContentOverlay {
            resource_name: layer_key.into(),
            content: content.into(),
            compress,
        });
        self
    }
}

/// Result of emitting an [`OcgRegistry`] into a [`PdfObjectWriter`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OcgEmission {
    /// Indirect object ID of the `/OCProperties` dictionary attached to `/Catalog`.
    pub oc_properties_id: u32,
    /// Mapping from layer/OCMD key → `(pdf_resource_name, indirect_obj_id)`.
    pub resource_map: BTreeMap<String, (String, u32)>,
    /// Indirect object IDs of emitted `/Type /OCG` dictionaries in registration order.
    pub ocg_ids: Vec<u32>,
    /// Indirect object IDs of emitted `/Type /OCMD` dictionaries in registration order.
    pub ocmd_ids: Vec<u32>,
}

/// Registry managing all PDF Optional Content Groups (`/OCG`), Membership Dictionaries (`/OCMD`),
/// `/RBGroups` mutually-exclusive radio layers, `/Order` UI hierarchy, and `/AS` usage rules.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OcgRegistry {
    pub config_name: String,
    pub creator: String,
    pub base_state: OcgBaseState,
    pub list_mode: OcgListMode,
    /// Automatically reconcile radio groups so at most one layer per group is initially `/ON`.
    pub auto_reconcile_radio_groups: bool,
    /// Automatically register emitted OCG/OCMD `/Resources -> /Properties` on all pages.
    pub register_resources_on_all_pages: bool,
    layers: Vec<OcgLayer>,
    ocmds: Vec<OcmdSpec>,
    order: Vec<OcgOrderItem>,
    radio_groups: Vec<OcgRadioGroup>,
    alternate_configs: Vec<OcgAlternateConfig>,
}

impl Default for OcgRegistry {
    fn default() -> Self {
        Self {
            config_name: "Default".to_string(),
            creator: "hwp2x".to_string(),
            base_state: OcgBaseState::On,
            list_mode: OcgListMode::AllPages,
            auto_reconcile_radio_groups: true,
            register_resources_on_all_pages: true,
            layers: Vec::new(),
            ocmds: Vec::new(),
            order: Vec::new(),
            radio_groups: Vec::new(),
            alternate_configs: Vec::new(),
        }
    }
}

impl OcgRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.layers.is_empty() && self.ocmds.is_empty()
    }

    pub fn layer_count(&self) -> usize {
        self.layers.len()
    }

    pub fn ocmd_count(&self) -> usize {
        self.ocmds.len()
    }

    pub fn contains_key(&self, key: &str) -> bool {
        self.layers.iter().any(|l| l.key == key) || self.ocmds.iter().any(|m| m.key == key)
    }

    pub fn layers(&self) -> &[OcgLayer] {
        &self.layers
    }

    pub fn ocmds(&self) -> &[OcmdSpec] {
        &self.ocmds
    }

    pub fn radio_groups(&self) -> &[OcgRadioGroup] {
        &self.radio_groups
    }

    /// Add or replace an [`OcgLayer`] by `key`.
    pub fn add_layer(&mut self, layer: OcgLayer) -> &mut Self {
        if let Some(existing) = self.layers.iter_mut().find(|l| l.key == layer.key) {
            *existing = layer;
        } else {
            self.layers.push(layer);
        }
        self
    }

    /// Add a standard semantic layer preset (e.g., `PrintOnly`, `Watermark`, `KoreanTranslation`).
    pub fn add_preset(&mut self, kind: StandardLayerKind) -> &mut Self {
        self.add_layer(OcgLayer::from_preset(kind))
    }

    /// Add a mutually-exclusive radio-button group (`/RBGroups`) of layer keys.
    pub fn add_radio_group<I, S>(&mut self, keys: I) -> &mut Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let member_keys: Vec<String> = keys.into_iter().map(Into::into).collect();
        if member_keys.len() >= 2 {
            self.radio_groups.push(OcgRadioGroup { member_keys });
        }
        self
    }

    /// Add a custom `/Order` item (either a single layer or a named folder group).
    pub fn add_order_item(&mut self, item: OcgOrderItem) -> &mut Self {
        self.order.push(item);
        self
    }

    /// Convenience helper adding a labeled folder group to `/Order`.
    pub fn add_order_group<I, S>(&mut self, label: impl Into<String>, keys: I) -> &mut Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.order.push(OcgOrderItem::Group {
            label: label.into(),
            items: keys
                .into_iter()
                .map(|k| OcgOrderItem::Layer(k.into()))
                .collect(),
        });
        self
    }

    /// Add an Optional Content Membership Dictionary (`/Type /OCMD`).
    pub fn add_ocmd(&mut self, spec: OcmdSpec) -> &mut Self {
        if let Some(existing) = self.ocmds.iter_mut().find(|m| m.key == spec.key) {
            *existing = spec;
        } else {
            self.ocmds.push(spec);
        }
        self
    }

    /// Add an alternate named configuration to `/OCProperties /Configs`.
    pub fn add_alternate_config(&mut self, cfg: OcgAlternateConfig) -> &mut Self {
        self.alternate_configs.push(cfg);
        self
    }

    /// Resolve the deterministic PDF resource name (`"oc1"`, `"ocmd1"`, or explicit override)
    /// that will be assigned to `key` upon emission.
    pub fn resource_name_for(&self, key: &str) -> Option<String> {
        for (i, l) in self.layers.iter().enumerate() {
            if l.key == key {
                return Some(
                    l.resource_name
                        .clone()
                        .unwrap_or_else(|| format!("oc{}", i + 1)),
                );
            }
        }
        for (i, m) in self.ocmds.iter().enumerate() {
            if m.key == key {
                return Some(
                    m.resource_name
                        .clone()
                        .unwrap_or_else(|| format!("ocmd{}", i + 1)),
                );
            }
        }
        None
    }

    /// Validate radio groups, OCMD references, and order entries, returning non-fatal warnings.
    pub fn validate(&self) -> Vec<String> {
        let mut warnings = Vec::new();
        let layer_keys: HashSet<&str> = self.layers.iter().map(|l| l.key.as_str()).collect();

        for (idx, rg) in self.radio_groups.iter().enumerate() {
            let mut active_count = 0usize;
            for k in &rg.member_keys {
                if !layer_keys.contains(k.as_str()) {
                    warnings.push(format!(
                        "Radio group #{idx} references unknown OCG layer key '{k}'"
                    ));
                } else if self
                    .layers
                    .iter()
                    .find(|l| l.key == *k)
                    .is_some_and(|l| l.default_on)
                {
                    active_count += 1;
                }
            }
            if active_count > 1 {
                warnings.push(format!(
                    "Radio group #{idx} has {active_count} members initially ON (mutually exclusive groups should have at most 1 ON)"
                ));
            }
        }

        for ocmd in &self.ocmds {
            for k in &ocmd.ocg_keys {
                if !layer_keys.contains(k.as_str()) {
                    warnings.push(format!(
                        "OCMD '{}' references unknown OCG layer key '{k}'",
                        ocmd.key
                    ));
                }
            }
        }

        warnings
    }

    /// Emit all `/Type /OCG`, `/Type /OCMD`, and `/OCProperties` dictionaries into `writer`.
    ///
    /// Returns `Ok(None)` when no OCG layers are registered.
    pub fn emit(&self, writer: &mut PdfObjectWriter) -> Result<Option<OcgEmission>> {
        if self.layers.is_empty() {
            return Ok(None);
        }

        let mut layer_id_map: HashMap<String, u32> = HashMap::with_capacity(self.layers.len());
        let mut resource_map: BTreeMap<String, (String, u32)> = BTreeMap::new();
        let mut ocg_ids: Vec<u32> = Vec::with_capacity(self.layers.len());

        // 1. Allocate each `/Type /OCG` indirect object.
        for (idx, layer) in self.layers.iter().enumerate() {
            let mut ocg = BTreeMap::new();
            ocg.insert("Type".to_string(), PdfObj::Name("OCG".to_string()));
            ocg.insert(
                "Name".to_string(),
                PdfObj::String(encode_pdf_text_bytes(&layer.name, false)),
            );

            if layer.intents.len() == 1 {
                ocg.insert(
                    "Intent".to_string(),
                    PdfObj::Name(layer.intents[0].as_pdf_name().to_string()),
                );
            } else if !layer.intents.is_empty() {
                ocg.insert(
                    "Intent".to_string(),
                    PdfObj::Array(
                        layer
                            .intents
                            .iter()
                            .map(|i| PdfObj::Name(i.as_pdf_name().to_string()))
                            .collect(),
                    ),
                );
            }

            if !layer.usage.is_empty() {
                ocg.insert("Usage".to_string(), layer.usage.to_pdf_obj());
            }

            let obj_id = writer.alloc(serialize_pdf_obj(&PdfObj::Dict(ocg)));
            let res_name = layer
                .resource_name
                .clone()
                .unwrap_or_else(|| format!("oc{}", idx + 1));

            layer_id_map.insert(layer.key.clone(), obj_id);
            resource_map.insert(layer.key.clone(), (res_name, obj_id));
            ocg_ids.push(obj_id);
        }

        // 2. Allocate each `/Type /OCMD` indirect object.
        let mut ocmd_ids: Vec<u32> = Vec::with_capacity(self.ocmds.len());
        for (idx, ocmd) in self.ocmds.iter().enumerate() {
            let mut dict = BTreeMap::new();
            dict.insert("Type".to_string(), PdfObj::Name("OCMD".to_string()));

            let mut refs = Vec::with_capacity(ocmd.ocg_keys.len());
            for key in &ocmd.ocg_keys {
                let id = layer_id_map.get(key).copied().ok_or_else(|| {
                    Hwp2xError::InvalidIndex(format!(
                        "OCMD '{}' references unknown OCG layer key '{key}'",
                        ocmd.key
                    ))
                })?;
                refs.push(PdfObj::Ref(id, 0));
            }
            if !refs.is_empty() {
                dict.insert("OCGs".to_string(), PdfObj::Array(refs));
            }
            dict.insert(
                "P".to_string(),
                PdfObj::Name(ocmd.policy.as_pdf_name().to_string()),
            );

            if let Some(ref ve) = ocmd.visibility_expr {
                dict.insert("VE".to_string(), ve.to_pdf_obj(&layer_id_map)?);
            }

            let obj_id = writer.alloc(serialize_pdf_obj(&PdfObj::Dict(dict)));
            let res_name = ocmd
                .resource_name
                .clone()
                .unwrap_or_else(|| format!("ocmd{}", idx + 1));
            resource_map.insert(ocmd.key.clone(), (res_name, obj_id));
            ocmd_ids.push(obj_id);
        }

        // 3. Compute effective ON/OFF sets (reconciling mutually-exclusive radio groups if enabled).
        let mut effective_on: HashMap<&str, bool> = self
            .layers
            .iter()
            .map(|l| (l.key.as_str(), l.default_on))
            .collect();

        if self.auto_reconcile_radio_groups {
            for rg in &self.radio_groups {
                let mut found_first_on = false;
                for k in &rg.member_keys {
                    if let Some(flag) = effective_on.get_mut(k.as_str())
                        && *flag
                    {
                        if found_first_on {
                            *flag = false;
                        } else {
                            found_first_on = true;
                        }
                    }
                }
            }
        }

        let mut on_refs = Vec::new();
        let mut off_refs = Vec::new();
        let mut locked_refs = Vec::new();
        for layer in &self.layers {
            let id = layer_id_map[&layer.key];
            if effective_on
                .get(layer.key.as_str())
                .copied()
                .unwrap_or(true)
            {
                on_refs.push(PdfObj::Ref(id, 0));
            } else {
                off_refs.push(PdfObj::Ref(id, 0));
            }
            if layer.locked {
                locked_refs.push(PdfObj::Ref(id, 0));
            }
        }

        // 4. Build `/Order` array (defaulting to flat registration order if none explicitly configured).
        let order_arr = if self.order.is_empty() {
            ocg_ids.iter().map(|&id| PdfObj::Ref(id, 0)).collect()
        } else {
            build_order_array(&self.order, &layer_id_map)
        };

        // 5. Build `/RBGroups` mutually-exclusive radio arrays.
        let mut rb_groups_arr = Vec::new();
        for rg in &self.radio_groups {
            let refs: Vec<PdfObj> = rg
                .member_keys
                .iter()
                .filter_map(|k| layer_id_map.get(k).map(|&id| PdfObj::Ref(id, 0)))
                .collect();
            if refs.len() >= 2 {
                rb_groups_arr.push(PdfObj::Array(refs));
            }
        }

        // 6. Build automatic `/AS` Usage Application Dictionaries for Print, View, Export, Language, Zoom.
        let as_arr = build_usage_application_dicts(&self.layers, &layer_id_map);

        // 7. Assemble `/D` default viewing configuration dictionary.
        let mut d_dict = BTreeMap::new();
        d_dict.insert(
            "Name".to_string(),
            PdfObj::String(encode_pdf_text_bytes(&self.config_name, false)),
        );
        if !self.creator.is_empty() {
            d_dict.insert(
                "Creator".to_string(),
                PdfObj::String(encode_pdf_text_bytes(&self.creator, false)),
            );
        }
        d_dict.insert(
            "BaseState".to_string(),
            PdfObj::Name(self.base_state.as_pdf_name().to_string()),
        );
        d_dict.insert("ON".to_string(), PdfObj::Array(on_refs));
        d_dict.insert("OFF".to_string(), PdfObj::Array(off_refs));
        d_dict.insert("Order".to_string(), PdfObj::Array(order_arr));
        d_dict.insert(
            "ListMode".to_string(),
            PdfObj::Name(self.list_mode.as_pdf_name().to_string()),
        );
        if !rb_groups_arr.is_empty() {
            d_dict.insert("RBGroups".to_string(), PdfObj::Array(rb_groups_arr));
        }
        if !locked_refs.is_empty() {
            d_dict.insert("Locked".to_string(), PdfObj::Array(locked_refs));
        }
        if !as_arr.is_empty() {
            d_dict.insert("AS".to_string(), PdfObj::Array(as_arr));
        }

        // 8. Assemble `/OCProperties` dictionary.
        let mut oc_props = BTreeMap::new();
        oc_props.insert(
            "OCGs".to_string(),
            PdfObj::Array(ocg_ids.iter().map(|&id| PdfObj::Ref(id, 0)).collect()),
        );
        oc_props.insert("D".to_string(), PdfObj::Dict(d_dict));

        if !self.alternate_configs.is_empty() {
            let mut configs = Vec::with_capacity(self.alternate_configs.len());
            for alt in &self.alternate_configs {
                let mut cd = BTreeMap::new();
                cd.insert(
                    "Name".to_string(),
                    PdfObj::String(encode_pdf_text_bytes(&alt.name, false)),
                );
                if let Some(ref cr) = alt.creator {
                    cd.insert(
                        "Creator".to_string(),
                        PdfObj::String(encode_pdf_text_bytes(cr, false)),
                    );
                }
                cd.insert(
                    "BaseState".to_string(),
                    PdfObj::Name(alt.base_state.as_pdf_name().to_string()),
                );
                let alt_on: Vec<PdfObj> = alt
                    .on_keys
                    .iter()
                    .filter_map(|k| layer_id_map.get(k).map(|&id| PdfObj::Ref(id, 0)))
                    .collect();
                let alt_off: Vec<PdfObj> = alt
                    .off_keys
                    .iter()
                    .filter_map(|k| layer_id_map.get(k).map(|&id| PdfObj::Ref(id, 0)))
                    .collect();
                if !alt_on.is_empty() {
                    cd.insert("ON".to_string(), PdfObj::Array(alt_on));
                }
                if !alt_off.is_empty() {
                    cd.insert("OFF".to_string(), PdfObj::Array(alt_off));
                }
                configs.push(PdfObj::Dict(cd));
            }
            oc_props.insert("Configs".to_string(), PdfObj::Array(configs));
        }

        let oc_properties_id = writer.alloc(serialize_pdf_obj(&PdfObj::Dict(oc_props)));
        Ok(Some(OcgEmission {
            oc_properties_id,
            resource_map,
            ocg_ids,
            ocmd_ids,
        }))
    }
}

fn build_order_array(items: &[OcgOrderItem], layer_ids: &HashMap<String, u32>) -> Vec<PdfObj> {
    let mut out = Vec::new();
    for item in items {
        match item {
            OcgOrderItem::Layer(key) => {
                if let Some(&id) = layer_ids.get(key) {
                    out.push(PdfObj::Ref(id, 0));
                }
            }
            OcgOrderItem::Group { label, items: sub } => {
                let mut sub_arr = Vec::with_capacity(sub.len() + 1);
                sub_arr.push(PdfObj::String(encode_pdf_text_bytes(label, false)));
                sub_arr.extend(build_order_array(sub, layer_ids));
                out.push(PdfObj::Array(sub_arr));
            }
        }
    }
    out
}

fn build_usage_application_dicts(
    layers: &[OcgLayer],
    layer_ids: &HashMap<String, u32>,
) -> Vec<PdfObj> {
    let mut print_ocgs = Vec::new();
    let mut view_ocgs = Vec::new();
    let mut export_ocgs = Vec::new();
    let mut lang_ocgs = Vec::new();
    let mut zoom_ocgs = Vec::new();

    for layer in layers {
        let Some(&id) = layer_ids.get(&layer.key) else {
            continue;
        };
        if layer.usage.print.is_some() {
            print_ocgs.push(PdfObj::Ref(id, 0));
        }
        if layer.usage.view.is_some() {
            view_ocgs.push(PdfObj::Ref(id, 0));
        }
        if layer.usage.export.is_some() {
            export_ocgs.push(PdfObj::Ref(id, 0));
        }
        if layer.usage.language.is_some() {
            lang_ocgs.push(PdfObj::Ref(id, 0));
        }
        if layer.usage.zoom.is_some() {
            zoom_ocgs.push(PdfObj::Ref(id, 0));
        }
    }

    let make_as = |event: &str, category: &str, ocgs: Vec<PdfObj>| -> PdfObj {
        let mut d = BTreeMap::new();
        d.insert("Event".to_string(), PdfObj::Name(event.to_string()));
        d.insert("OCGs".to_string(), PdfObj::Array(ocgs));
        d.insert(
            "Category".to_string(),
            PdfObj::Array(vec![PdfObj::Name(category.to_string())]),
        );
        PdfObj::Dict(d)
    };

    let mut out = Vec::new();
    if !view_ocgs.is_empty() {
        out.push(make_as("View", "View", view_ocgs));
    }
    if !print_ocgs.is_empty() {
        out.push(make_as("Print", "Print", print_ocgs));
    }
    if !export_ocgs.is_empty() {
        out.push(make_as("Export", "Export", export_ocgs));
    }
    if !lang_ocgs.is_empty() {
        out.push(make_as("View", "Language", lang_ocgs));
    }
    if !zoom_ocgs.is_empty() {
        out.push(make_as("View", "Zoom", zoom_ocgs));
    }
    out
}

// ============================================================================
// Content Stream `/OC /ocN BDC ... EMC` Wrappers & Nesting Verifier
// ============================================================================

/// Wrap a PDF content stream fragment inside ISO 32000-1 §8.11.3.2 marked-content layer tags:
/// `/OC /<resource_name> BDC\n<content>\nEMC\n`.
pub fn wrap_content_stream_ocg(resource_name: &str, content: &str) -> String {
    let escaped = pdf_escape_name(resource_name);
    let mut out = String::with_capacity(content.len() + escaped.len() + 20);
    out.push_str("/OC /");
    out.push_str(&escaped);
    out.push_str(" BDC\n");
    out.push_str(content);
    if !content.is_empty() && !content.ends_with('\n') {
        out.push('\n');
    }
    out.push_str("EMC\n");
    out
}

/// Wrap raw PDF content stream bytes inside `/OC /<resource_name> BDC\n...\nEMC\n`.
pub fn wrap_content_stream_ocg_bytes(resource_name: &str, content: &[u8]) -> Vec<u8> {
    let escaped = pdf_escape_name(resource_name);
    let header = format!("/OC /{escaped} BDC\n");
    let mut out = Vec::with_capacity(header.len() + content.len() + 6);
    out.extend_from_slice(header.as_bytes());
    out.extend_from_slice(content);
    if !content.is_empty() && !content.ends_with(b"\n") {
        out.push(b'\n');
    }
    out.extend_from_slice(b"EMC\n");
    out
}

/// Incremental builder for constructing multi-layer PDF content streams with balanced
/// nested `/OC /ocN BDC ... EMC` operators.
#[derive(Debug, Clone, Default)]
pub struct OcgContentBuilder {
    buf: String,
    open_stack: Vec<String>,
    referenced_resources: Vec<String>,
}

impl OcgContentBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Emit `/OC /<resource_name> BDC\n` and push onto the active nesting stack.
    pub fn begin_layer(&mut self, resource_name: &str) -> &mut Self {
        let escaped = pdf_escape_name(resource_name);
        self.buf.push_str("/OC /");
        self.buf.push_str(&escaped);
        self.buf.push_str(" BDC\n");
        self.open_stack.push(escaped.clone());
        if !self.referenced_resources.contains(&escaped) {
            self.referenced_resources.push(escaped);
        }
        self
    }

    /// Emit `EMC\n` and pop the innermost active layer.
    pub fn end_layer(&mut self) -> Result<&mut Self> {
        if self.open_stack.pop().is_none() {
            return Err(Hwp2xError::InvalidFormat(
                "Unbalanced OCG content stream: end_layer() called with no open BDC".to_string(),
            ));
        }
        if !self.buf.is_empty() && !self.buf.ends_with('\n') {
            self.buf.push('\n');
        }
        self.buf.push_str("EMC\n");
        Ok(self)
    }

    /// Write raw PDF drawing/text operators into the current layer scope.
    pub fn write_raw(&mut self, ops: &str) -> &mut Self {
        self.buf.push_str(ops);
        if !ops.is_empty() && !ops.ends_with('\n') {
            self.buf.push('\n');
        }
        self
    }

    /// Emit a complete self-contained layer block.
    pub fn with_layer(&mut self, resource_name: &str, ops: &str) -> &mut Self {
        self.begin_layer(resource_name);
        self.write_raw(ops);
        let _ = self.end_layer();
        self
    }

    /// All distinct OCG/OCMD resource names referenced by this content stream.
    pub fn referenced_resources(&self) -> &[String] {
        &self.referenced_resources
    }

    /// Finalize and verify all opened `BDC` markers have been closed with `EMC`.
    pub fn finish(self) -> Result<String> {
        if !self.open_stack.is_empty() {
            return Err(Hwp2xError::InvalidFormat(format!(
                "Unclosed OCG BDC layer marker(s): {}",
                self.open_stack.join(", ")
            )));
        }
        Ok(self.buf)
    }
}

/// Verify that all `BDC`/`BMC` and `EMC` marked-content operators in a PDF content stream are
/// strictly balanced, returning the ordered list of `/OC /<res>` layer resource names found.
pub fn verify_ocg_bdc_balance(content: &str) -> Result<Vec<String>> {
    let tokens = tokenize_pdf_content_simple(content);
    let mut depth: usize = 0;
    let mut oc_resources: Vec<String> = Vec::new();

    for (idx, tok) in tokens.iter().enumerate() {
        match tok.as_str() {
            "BDC" => {
                depth += 1;
                // Check for preceding `/OC /<res> BDC` pattern.
                if idx >= 2
                    && tokens[idx - 2] == "/OC"
                    && let Some(res) = tokens[idx - 1].strip_prefix('/')
                {
                    oc_resources.push(res.to_string());
                }
            }
            "BMC" => {
                depth += 1;
            }
            "EMC" => {
                if depth == 0 {
                    return Err(Hwp2xError::InvalidFormat(
                        "Unexpected EMC without matching BDC/BMC in content stream".to_string(),
                    ));
                }
                depth -= 1;
            }
            _ => {}
        }
    }

    if depth != 0 {
        return Err(Hwp2xError::InvalidFormat(format!(
            "Content stream ended with {depth} unclosed BDC/BMC marker(s)"
        )));
    }
    Ok(oc_resources)
}

fn tokenize_pdf_content_simple(input: &str) -> Vec<String> {
    let bytes = input.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0usize;

    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        // Skip `% ...` line comments.
        if b == b'%' {
            while i < bytes.len() && bytes[i] != b'\n' && bytes[i] != b'\r' {
                i += 1;
            }
            continue;
        }
        // Skip literal strings `(...)` with escape & nested paren handling.
        if b == b'(' {
            i += 1;
            let mut paren_depth = 1usize;
            while i < bytes.len() && paren_depth > 0 {
                if bytes[i] == b'\\' {
                    i = (i + 2).min(bytes.len());
                } else if bytes[i] == b'(' {
                    paren_depth += 1;
                    i += 1;
                } else if bytes[i] == b')' {
                    paren_depth -= 1;
                    i += 1;
                } else {
                    i += 1;
                }
            }
            continue;
        }
        // Skip `<<` / `>>` / `<hex>`
        if b == b'<' {
            if i + 1 < bytes.len() && bytes[i + 1] == b'<' {
                tokens.push("<<".to_string());
                i += 2;
            } else {
                i += 1;
                while i < bytes.len() && bytes[i] != b'>' {
                    i += 1;
                }
                if i < bytes.len() {
                    i += 1;
                }
            }
            continue;
        }
        if b == b'>' {
            if i + 1 < bytes.len() && bytes[i + 1] == b'>' {
                tokens.push(">>".to_string());
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if matches!(b, b'[' | b']' | b'{' | b'}') {
            i += 1;
            continue;
        }

        // Read name `/Foo` or keyword/number token.
        let start = i;
        if b == b'/' {
            i += 1;
        }
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && !matches!(
                bytes[i],
                b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
            )
        {
            i += 1;
        }
        if let Ok(s) = std::str::from_utf8(&bytes[start..i]) {
            tokens.push(s.to_string());
        }
    }

    tokens
}

// ============================================================================
// Round-Trip `/OCProperties` Parser
// ============================================================================

/// Parsed `/Type /OCG` layer returned by [`parse_oc_properties_from_pdf`].
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedOcgLayer {
    pub obj_id: u32,
    pub name: String,
    pub intents: Vec<String>,
    pub usage: OcgUsage,
    pub is_default_on: bool,
    pub is_default_off: bool,
    pub is_locked: bool,
}

/// Parsed `/OCProperties` catalog structure returned by [`parse_oc_properties_from_pdf`].
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedOcProperties {
    pub config_name: Option<String>,
    pub base_state: Option<OcgBaseState>,
    pub list_mode: Option<OcgListMode>,
    pub layers: Vec<ParsedOcgLayer>,
    /// Radio-button groups as lists of OCG object IDs.
    pub rb_groups: Vec<Vec<u32>>,
    /// Usage Application Dictionary `(Event, Categories)` pairs from `/D /AS`.
    pub usage_applications: Vec<(String, Vec<String>)>,
    /// Number of alternate configurations in `/Configs`.
    pub alternate_config_count: usize,
}

/// Parse `/Catalog -> /OCProperties` from a [`PdfDocument`].
pub fn parse_oc_properties_from_pdf(doc: &PdfDocument) -> Option<ParsedOcProperties> {
    let oc_props = doc
        .trailer
        .get("Root")
        .and_then(|r| doc.resolve(r))
        .and_then(PdfObj::as_dict)
        .and_then(|cat| cat.get("OCProperties"))
        .and_then(|v| doc.resolve(v))
        .and_then(PdfObj::as_dict)?;

    let d_dict = oc_props
        .get("D")
        .and_then(|v| doc.resolve(v))
        .and_then(PdfObj::as_dict);

    let collect_ref_ids = |arr_opt: Option<&PdfObj>| -> HashSet<u32> {
        arr_opt
            .and_then(|v| doc.resolve(v))
            .and_then(PdfObj::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|item| item.as_ref().map(|(n, _)| n))
                    .collect()
            })
            .unwrap_or_default()
    };

    let on_set = collect_ref_ids(d_dict.and_then(|d| d.get("ON")));
    let off_set = collect_ref_ids(d_dict.and_then(|d| d.get("OFF")));
    let locked_set = collect_ref_ids(d_dict.and_then(|d| d.get("Locked")));

    let config_name = d_dict
        .and_then(|d| d.get("Name"))
        .and_then(|v| doc.resolve(v))
        .and_then(PdfObj::as_bytes)
        .map(decode_pdf_text_string);
    let base_state = d_dict
        .and_then(|d| d.get("BaseState"))
        .and_then(|v| doc.resolve(v))
        .and_then(PdfObj::as_name)
        .and_then(OcgBaseState::from_pdf_name);
    let list_mode = d_dict
        .and_then(|d| d.get("ListMode"))
        .and_then(|v| doc.resolve(v))
        .and_then(PdfObj::as_name)
        .and_then(OcgListMode::from_pdf_name);

    let mut layers = Vec::new();
    if let Some(ocgs_arr) = oc_props
        .get("OCGs")
        .and_then(|v| doc.resolve(v))
        .and_then(PdfObj::as_array)
    {
        for item in ocgs_arr {
            let obj_id = item.as_ref().map_or(0, |(n, _)| n);
            let Some(ld) = doc.resolve(item).and_then(PdfObj::as_dict) else {
                continue;
            };
            let name = ld
                .get("Name")
                .and_then(|v| doc.resolve(v))
                .and_then(PdfObj::as_bytes)
                .map(decode_pdf_text_string)
                .unwrap_or_default();
            let intents = match ld.get("Intent").and_then(|v| doc.resolve(v)) {
                Some(PdfObj::Name(n)) => vec![n.clone()],
                Some(PdfObj::Array(arr)) => arr
                    .iter()
                    .filter_map(|e| doc.resolve(e).and_then(PdfObj::as_name).map(str::to_string))
                    .collect(),
                _ => Vec::new(),
            };
            let usage = ld
                .get("Usage")
                .and_then(|v| doc.resolve(v))
                .and_then(PdfObj::as_dict)
                .map(|ud| OcgUsage::from_pdf_dict(doc, ud))
                .unwrap_or_default();

            layers.push(ParsedOcgLayer {
                obj_id,
                name,
                intents,
                usage,
                is_default_on: on_set.contains(&obj_id),
                is_default_off: off_set.contains(&obj_id),
                is_locked: locked_set.contains(&obj_id),
            });
        }
    }

    let mut rb_groups = Vec::new();
    if let Some(rbg_arr) = d_dict
        .and_then(|d| d.get("RBGroups"))
        .and_then(|v| doc.resolve(v))
        .and_then(PdfObj::as_array)
    {
        for grp in rbg_arr {
            if let Some(members) = doc.resolve(grp).and_then(PdfObj::as_array) {
                let ids: Vec<u32> = members
                    .iter()
                    .filter_map(|m| m.as_ref().map(|(n, _)| n))
                    .collect();
                if !ids.is_empty() {
                    rb_groups.push(ids);
                }
            }
        }
    }

    let mut usage_applications = Vec::new();
    if let Some(as_arr) = d_dict
        .and_then(|d| d.get("AS"))
        .and_then(|v| doc.resolve(v))
        .and_then(PdfObj::as_array)
    {
        for entry in as_arr {
            if let Some(ed) = doc.resolve(entry).and_then(PdfObj::as_dict) {
                let event = ed
                    .get("Event")
                    .and_then(|v| doc.resolve(v))
                    .and_then(PdfObj::as_name)
                    .unwrap_or("")
                    .to_string();
                let cats: Vec<String> = ed
                    .get("Category")
                    .and_then(|v| doc.resolve(v))
                    .and_then(PdfObj::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|c| {
                                doc.resolve(c).and_then(PdfObj::as_name).map(str::to_string)
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                if !event.is_empty() {
                    usage_applications.push((event, cats));
                }
            }
        }
    }

    let alternate_config_count = oc_props
        .get("Configs")
        .and_then(|v| doc.resolve(v))
        .and_then(PdfObj::as_array)
        .map_or(0, <[PdfObj]>::len);

    Some(ParsedOcProperties {
        config_name,
        base_state,
        list_mode,
        layers,
        rb_groups,
        usage_applications,
        alternate_config_count,
    })
}
