//! Complete OOXML DrawingML chart & legacy OLE chart data model types.
//!
//! Preserves 100% backward compatibility with [`ChartGrouping`], [`ExtendedChartKind`],
//! [`ExtendedChartSeries`], and [`ExtendedChart`] while exposing the full rich [`ChartModel`]
//! covering all 14+ chart families, combo plots, dual axes, theme colors, owner-scoped styling,
//! trendlines, error bars, data labels, data tables, legends, and 3D projection parameters.

use crate::model::{BorderLineKind, ChartKind, ChartObject, ChartSeries};
use crate::units::{ColorRef, HwpUnit};
use serde::{Deserialize, Serialize};

/// Stacking/grouping mode from OOXML `<c:grouping val="..."/>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ChartGrouping {
    #[default]
    Clustered,
    Stacked,
    PercentStacked,
}

/// Legacy extended OOXML DrawingML chart family (preserved for backward compatibility).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ExtendedChartKind {
    #[default]
    Column,
    Bar,
    Line,
    Area,
    Scatter,
    Pie,
    Doughnut,
}

/// Legacy extended series struct (preserved with identical public fields).
#[derive(Debug, Clone, PartialEq)]
pub struct ExtendedChartSeries {
    pub name: String,
    pub x_values: Vec<f64>,
    pub values: Vec<f64>,
    pub color: Option<ColorRef>,
}

/// Legacy rich OOXML DrawingML chart representation (preserved for backward compatibility).
#[derive(Debug, Clone, PartialEq)]
pub struct ExtendedChart {
    pub title: String,
    pub kind: ExtendedChartKind,
    pub grouping: ChartGrouping,
    pub categories: Vec<String>,
    pub series: Vec<ExtendedChartSeries>,
    pub show_val: bool,
    pub show_legend: bool,
    pub cat_axis_title: String,
    pub val_axis_title: String,
    pub hole_size_percent: u8,
    pub scatter_connect_lines: bool,
    pub width: HwpUnit,
    pub height: HwpUnit,
    /// Full high-fidelity chart model captured during parsing, when available.
    pub model: Option<Box<ChartModel>>,
}

impl Default for ExtendedChart {
    fn default() -> Self {
        Self {
            title: String::new(),
            kind: ExtendedChartKind::Column,
            grouping: ChartGrouping::Clustered,
            categories: Vec::new(),
            series: Vec::new(),
            show_val: false,
            show_legend: true,
            cat_axis_title: String::new(),
            val_axis_title: String::new(),
            hole_size_percent: 50,
            scatter_connect_lines: false,
            width: HwpUnit::from_mm(120.0),
            height: HwpUnit::from_mm(70.0),
            model: None,
        }
    }
}

impl ExtendedChart {
    /// Convert a legacy `ChartObject` into an `ExtendedChart` for rendering.
    pub fn from_chart_object(chart: &ChartObject) -> Self {
        let kind = match chart.kind {
            ChartKind::Column => ExtendedChartKind::Column,
            ChartKind::Bar => ExtendedChartKind::Bar,
            ChartKind::Line => ExtendedChartKind::Line,
            ChartKind::Pie => ExtendedChartKind::Pie,
        };
        Self {
            title: chart.title.clone(),
            kind,
            grouping: ChartGrouping::Clustered,
            categories: chart.categories.clone(),
            series: chart
                .series
                .iter()
                .map(|s| ExtendedChartSeries {
                    name: s.name.clone(),
                    x_values: Vec::new(),
                    values: s.values.clone(),
                    color: s.color,
                })
                .collect(),
            show_val: false,
            show_legend: !chart.series.is_empty(),
            cat_axis_title: String::new(),
            val_axis_title: String::new(),
            hole_size_percent: 50,
            scatter_connect_lines: false,
            width: chart.width,
            height: chart.height,
            model: None,
        }
    }

    /// Down-convert to the core IR `ChartObject`.
    pub fn to_chart_object(&self) -> ChartObject {
        let kind = match self.kind {
            ExtendedChartKind::Column => ChartKind::Column,
            ExtendedChartKind::Bar => ChartKind::Bar,
            ExtendedChartKind::Line | ExtendedChartKind::Area | ExtendedChartKind::Scatter => {
                ChartKind::Line
            }
            ExtendedChartKind::Pie | ExtendedChartKind::Doughnut => ChartKind::Pie,
        };
        ChartObject {
            title: self.title.clone(),
            kind,
            categories: self.categories.clone(),
            series: self
                .series
                .iter()
                .map(|s| ChartSeries {
                    name: s.name.clone(),
                    values: s.values.clone(),
                    color: s.color,
                })
                .collect(),
            width: self.width,
            height: self.height,
        }
    }

    /// Build a full [`ChartModel`] synchronized with any post-parse mutations made to `self`.
    pub fn to_chart_model(&self) -> ChartModel {
        if let Some(rich) = &self.model {
            let mut m = (**rich).clone();
            m.width = self.width;
            m.height = self.height;
            if !self.title.is_empty() {
                if let Some(t) = m.title.as_mut() {
                    t.text = self.title.clone();
                } else {
                    m.title = Some(TitleSpec {
                        text: self.title.clone(),
                        ..TitleSpec::default()
                    });
                }
            }
            if !self.show_legend {
                m.legend = None;
                m.legend_absent = true;
            }
            if let Some(first_plot) = m.plots.first_mut() {
                let target_family = match self.kind {
                    ExtendedChartKind::Column => {
                        if first_plot.family == ChartFamily::Column3D {
                            ChartFamily::Column3D
                        } else if matches!(
                            first_plot.family,
                            ChartFamily::Column | ChartFamily::Bar | ChartFamily::Bar3D
                        ) {
                            ChartFamily::Column
                        } else {
                            first_plot.family
                        }
                    }
                    ExtendedChartKind::Bar => {
                        if first_plot.family == ChartFamily::Bar3D {
                            ChartFamily::Bar3D
                        } else {
                            ChartFamily::Bar
                        }
                    }
                    ExtendedChartKind::Line => {
                        if matches!(
                            first_plot.family,
                            ChartFamily::Line3D
                                | ChartFamily::Radar
                                | ChartFamily::Stock
                                | ChartFamily::Surface
                                | ChartFamily::Surface3D
                        ) {
                            first_plot.family
                        } else {
                            ChartFamily::Line
                        }
                    }
                    ExtendedChartKind::Area => {
                        if first_plot.family == ChartFamily::Area3D {
                            ChartFamily::Area3D
                        } else {
                            ChartFamily::Area
                        }
                    }
                    ExtendedChartKind::Scatter => {
                        if first_plot.family == ChartFamily::Bubble {
                            ChartFamily::Bubble
                        } else {
                            ChartFamily::Scatter
                        }
                    }
                    ExtendedChartKind::Pie => {
                        if matches!(first_plot.family, ChartFamily::Pie3D | ChartFamily::OfPie) {
                            first_plot.family
                        } else {
                            ChartFamily::Pie
                        }
                    }
                    ExtendedChartKind::Doughnut => ChartFamily::Doughnut,
                };
                first_plot.family = target_family;
                first_plot.grouping = self.grouping;
                first_plot.hole_size = self.hole_size_percent.clamp(10, 90);
                if self.show_val {
                    first_plot.d_lbls.show_val = true;
                }
            }
            return m;
        }

        // Synthesize ChartModel from legacy fields
        let family = match self.kind {
            ExtendedChartKind::Column => ChartFamily::Column,
            ExtendedChartKind::Bar => ChartFamily::Bar,
            ExtendedChartKind::Line => ChartFamily::Line,
            ExtendedChartKind::Area => ChartFamily::Area,
            ExtendedChartKind::Scatter => ChartFamily::Scatter,
            ExtendedChartKind::Pie => ChartFamily::Pie,
            ExtendedChartKind::Doughnut => ChartFamily::Doughnut,
        };

        let mut plot = PlotSpec {
            family,
            grouping: self.grouping,
            hole_size: self.hole_size_percent.clamp(10, 90),
            scatter_style: if self.scatter_connect_lines {
                ScatterStyle::LineMarker
            } else {
                ScatterStyle::Marker
            },
            d_lbls: DataLabelConfig {
                show_val: self.show_val,
                ..DataLabelConfig::default()
            },
            vary_colors: matches!(family, ChartFamily::Pie | ChartFamily::Doughnut),
            ..PlotSpec::default()
        };

        for (i, s) in self.series.iter().enumerate() {
            let mut sp = ShapeStyle::default();
            if let Some(c) = s.color {
                sp.fill = Some(FillStyle::Solid(ColorSpec::srgb(c)));
                sp.line = Some(LineStyle {
                    width_px: 2.0,
                    fill: Some(FillStyle::Solid(ColorSpec::srgb(c))),
                    dash: BorderLineKind::Solid,
                    no_fill: false,
                });
            }
            plot.series.push(SeriesSpec {
                idx: i as u32,
                order: i as u32,
                name: s.name.clone(),
                categories: self.categories.clone(),
                values: s.values.iter().map(|&v| Some(v)).collect(),
                x_values: s.x_values.iter().map(|&v| Some(v)).collect(),
                sp_pr: sp,
                ..SeriesSpec::default()
            });
        }

        let mut axes = Vec::new();
        if !matches!(family, ChartFamily::Pie | ChartFamily::Doughnut) {
            let mut cat_ax = AxisSpec {
                id: 1,
                kind: if family == ChartFamily::Scatter {
                    AxisKind::Val
                } else {
                    AxisKind::Cat
                },
                pos: if family == ChartFamily::Bar {
                    AxisPos::Left
                } else {
                    AxisPos::Bottom
                },
                cross_ax: 2,
                ..AxisSpec::default()
            };
            if !self.cat_axis_title.is_empty() {
                cat_ax.title = Some(TitleSpec {
                    text: self.cat_axis_title.clone(),
                    ..TitleSpec::default()
                });
            }
            let mut val_ax = AxisSpec {
                id: 2,
                kind: AxisKind::Val,
                pos: if family == ChartFamily::Bar {
                    AxisPos::Bottom
                } else {
                    AxisPos::Left
                },
                cross_ax: 1,
                major_gridlines: Some(ShapeStyle::default()),
                ..AxisSpec::default()
            };
            if !self.val_axis_title.is_empty() {
                val_ax.title = Some(TitleSpec {
                    text: self.val_axis_title.clone(),
                    ..TitleSpec::default()
                });
            }
            plot.ax_ids = vec![1, 2];
            axes.push(cat_ax);
            axes.push(val_ax);
        }

        ChartModel {
            title: if self.title.is_empty() {
                None
            } else {
                Some(TitleSpec {
                    text: self.title.clone(),
                    ..TitleSpec::default()
                })
            },
            auto_title_deleted: self.title.is_empty(),
            plots: vec![plot],
            axes,
            legend: if self.show_legend {
                Some(LegendSpec {
                    pos: LegendPos::Bottom,
                    overlay: false,
                    ..LegendSpec::default()
                })
            } else {
                None
            },
            legend_absent: !self.show_legend,
            width: self.width,
            height: self.height,
            ..ChartModel::default()
        }
    }
}

/// Complete taxonomy of OOXML DrawingML chart families (18 families covering all 14+ spec types).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum ChartFamily {
    #[default]
    Column,
    Column3D,
    Bar,
    Bar3D,
    Line,
    Line3D,
    Area,
    Area3D,
    Pie,
    Pie3D,
    Doughnut,
    OfPie,
    Scatter,
    Bubble,
    Radar,
    Stock,
    Surface,
    Surface3D,
}

impl ChartFamily {
    pub fn is_3d(self) -> bool {
        matches!(
            self,
            Self::Column3D
                | Self::Bar3D
                | Self::Line3D
                | Self::Area3D
                | Self::Pie3D
                | Self::Surface3D
        )
    }

    pub fn is_pie_like(self) -> bool {
        matches!(self, Self::Pie | Self::Pie3D | Self::Doughnut | Self::OfPie)
    }

    pub fn is_horizontal_bar(self) -> bool {
        matches!(self, Self::Bar | Self::Bar3D)
    }

    pub fn is_cartesian(self) -> bool {
        matches!(
            self,
            Self::Column
                | Self::Column3D
                | Self::Bar
                | Self::Bar3D
                | Self::Line
                | Self::Line3D
                | Self::Area
                | Self::Area3D
                | Self::Scatter
                | Self::Bubble
                | Self::Stock
        )
    }

    pub fn to_extended_kind(self) -> ExtendedChartKind {
        match self {
            Self::Column | Self::Column3D => ExtendedChartKind::Column,
            Self::Bar | Self::Bar3D => ExtendedChartKind::Bar,
            Self::Line
            | Self::Line3D
            | Self::Radar
            | Self::Stock
            | Self::Surface
            | Self::Surface3D => ExtendedChartKind::Line,
            Self::Area | Self::Area3D => ExtendedChartKind::Area,
            Self::Scatter | Self::Bubble => ExtendedChartKind::Scatter,
            Self::Pie | Self::Pie3D | Self::OfPie => ExtendedChartKind::Pie,
            Self::Doughnut => ExtendedChartKind::Doughnut,
        }
    }
}

/// 3D bar shape (`<c:shape val="..."/>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum BarShape3D {
    #[default]
    Box,
    Cylinder,
    Cone,
    ConeToMax,
    Pyramid,
    PyramidToMax,
}

/// Scatter plot style (`<c:scatterStyle val="..."/>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ScatterStyle {
    None,
    #[default]
    Marker,
    Line,
    LineMarker,
    Smooth,
    SmoothMarker,
}

impl ScatterStyle {
    pub fn draws_line(self) -> bool {
        matches!(
            self,
            Self::Line | Self::LineMarker | Self::Smooth | Self::SmoothMarker
        )
    }

    pub fn draws_marker(self) -> bool {
        matches!(self, Self::Marker | Self::LineMarker | Self::SmoothMarker)
    }

    pub fn is_smooth(self) -> bool {
        matches!(self, Self::Smooth | Self::SmoothMarker)
    }
}

/// Radar chart style (`<c:radarStyle val="..."/>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum RadarStyle {
    #[default]
    Standard,
    Marker,
    Filled,
}

/// Of-Pie sub-type (`<c:ofPieType val="pie|bar"/>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum OfPieType {
    #[default]
    Pie,
    Bar,
}

/// Of-Pie split criterion (`<c:splitType val="..."/>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum SplitType {
    #[default]
    Auto,
    Pos,
    Val,
    Percent,
    Cust,
}

/// Bubble size metric (`<c:sizeRepresents val="area|w"/>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum BubbleSizeRepresents {
    #[default]
    Area,
    Width,
}

/// How blank/missing data points are displayed (`<c:dispBlanksAs val="..."/>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum DispBlanksAs {
    #[default]
    Gap,
    Zero,
    Span,
}

/// DrawingML color transform modifiers applied in canonical order.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum ColorTransform {
    /// Luminance modulation (fraction, e.g. 0.75 for `75000`).
    LumMod(f64),
    /// Luminance offset (fraction, e.g. 0.25 for `25000`).
    LumOff(f64),
    /// Tint toward white (fraction 0..=1).
    Tint(f64),
    /// Shade toward black (fraction 0..=1).
    Shade(f64),
    /// Saturation modulation (fraction).
    SatMod(f64),
    /// Saturation offset (fraction).
    SatOff(f64),
    /// Alpha opacity (fraction 0..=1).
    Alpha(f64),
}

/// DrawingML color specification before theme resolution.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ColorSource {
    Srgb(ColorRef),
    Scheme(String),
    System {
        val: String,
        last_clr: Option<ColorRef>,
    },
}

/// Color source paired with its ordered DrawingML color transforms.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ColorSpec {
    pub source: ColorSource,
    pub transforms: Vec<ColorTransform>,
}

impl ColorSpec {
    pub fn srgb(color: ColorRef) -> Self {
        Self {
            source: ColorSource::Srgb(color),
            transforms: Vec::new(),
        }
    }

    pub fn scheme(name: impl Into<String>) -> Self {
        Self {
            source: ColorSource::Scheme(name.into()),
            transforms: Vec::new(),
        }
    }
}

/// Owner-scoped fill definition (`a:solidFill`, `a:gradFill`, `a:pattFill`, `a:noFill`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum FillStyle {
    NoFill,
    Solid(ColorSpec),
    Gradient {
        angle_deg: f64,
        stops: Vec<(f64, ColorSpec)>,
    },
    Pattern {
        preset: String,
        fg: Option<ColorSpec>,
        bg: Option<ColorSpec>,
    },
}

/// Owner-scoped stroke definition (`a:ln`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LineStyle {
    pub width_px: f64,
    pub fill: Option<FillStyle>,
    pub dash: BorderLineKind,
    pub no_fill: bool,
}

impl Default for LineStyle {
    fn default() -> Self {
        Self {
            width_px: 1.0,
            fill: None,
            dash: BorderLineKind::Solid,
            no_fill: false,
        }
    }
}

/// Owner-scoped `<c:spPr>` visual properties.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ShapeStyle {
    pub fill: Option<FillStyle>,
    pub line: Option<LineStyle>,
}

/// OOXML `<c:marker><c:symbol val="..."/>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum MarkerSymbol {
    #[default]
    Auto,
    Circle,
    Dash,
    Diamond,
    Dot,
    None,
    Picture,
    Plus,
    Square,
    Star,
    Triangle,
    X,
}

/// Series or point marker styling.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MarkerStyle {
    pub symbol: MarkerSymbol,
    pub size: f64,
    pub sp_pr: ShapeStyle,
}

impl Default for MarkerStyle {
    fn default() -> Self {
        Self {
            symbol: MarkerSymbol::Auto,
            size: 5.0,
            sp_pr: ShapeStyle::default(),
        }
    }
}

/// Per-point override (`<c:dPt>`).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct DataPointStyle {
    pub idx: usize,
    pub explosion: Option<f64>,
    pub invert_if_negative: Option<bool>,
    pub sp_pr: ShapeStyle,
    pub marker: Option<MarkerStyle>,
}

/// Data label placement (`<c:dLblPos val="..."/>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum DataLabelPos {
    #[default]
    BestFit,
    Bottom,
    Center,
    InsideBase,
    InsideEnd,
    Left,
    OutsideEnd,
    Right,
    Top,
}

/// Data label configuration (`<c:dLbls>` or `<c:dLbl>`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DataLabelConfig {
    pub show_val: bool,
    pub show_percent: bool,
    pub show_cat_name: bool,
    pub show_ser_name: bool,
    pub show_bubble_size: bool,
    pub show_legend_key: bool,
    pub show_leader_lines: bool,
    pub separator: Option<String>,
    pub pos: Option<DataLabelPos>,
    pub num_fmt: Option<String>,
    pub source_linked: bool,
    pub sp_pr: ShapeStyle,
    pub text_color: Option<ColorSpec>,
    pub font_size_pt: Option<f64>,
    pub bold: bool,
    pub delete: bool,
}

impl Default for DataLabelConfig {
    fn default() -> Self {
        Self {
            show_val: false,
            show_percent: false,
            show_cat_name: false,
            show_ser_name: false,
            show_bubble_size: false,
            show_legend_key: false,
            show_leader_lines: false,
            separator: None,
            pos: None,
            num_fmt: None,
            source_linked: true,
            sp_pr: ShapeStyle::default(),
            text_color: None,
            font_size_pt: None,
            bold: false,
            delete: false,
        }
    }
}

impl DataLabelConfig {
    pub fn any_enabled(&self) -> bool {
        !self.delete
            && (self.show_val
                || self.show_percent
                || self.show_cat_name
                || self.show_ser_name
                || self.show_bubble_size)
    }

    /// Merge child overrides on top of a parent config.
    pub fn merged_with(&self, child: &Self) -> Self {
        if child.delete {
            return Self {
                delete: true,
                ..Self::default()
            };
        }
        Self {
            show_val: child.show_val || self.show_val,
            show_percent: child.show_percent || self.show_percent,
            show_cat_name: child.show_cat_name || self.show_cat_name,
            show_ser_name: child.show_ser_name || self.show_ser_name,
            show_bubble_size: child.show_bubble_size || self.show_bubble_size,
            show_legend_key: child.show_legend_key || self.show_legend_key,
            show_leader_lines: child.show_leader_lines || self.show_leader_lines,
            separator: child.separator.clone().or_else(|| self.separator.clone()),
            pos: child.pos.or(self.pos),
            num_fmt: child.num_fmt.clone().or_else(|| self.num_fmt.clone()),
            source_linked: if child.num_fmt.is_some() {
                child.source_linked
            } else {
                self.source_linked
            },
            sp_pr: if child.sp_pr.fill.is_some() || child.sp_pr.line.is_some() {
                child.sp_pr.clone()
            } else {
                self.sp_pr.clone()
            },
            text_color: child.text_color.clone().or_else(|| self.text_color.clone()),
            font_size_pt: child.font_size_pt.or(self.font_size_pt),
            bold: child.bold || self.bold,
            delete: false,
        }
    }
}

/// Point-level `<c:dLbl>` override keyed by `idx`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct DataLabelOverride {
    pub idx: usize,
    pub config: DataLabelConfig,
    pub custom_text: Option<String>,
}

/// All 6 OOXML `<c:trendlineType val="..."/>` variants.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum TrendlineKind {
    #[default]
    Linear,
    Exponential,
    Logarithmic,
    Power,
    /// Degree clamped to `2..=6`.
    Polynomial(u8),
    /// Window length `>= 2`.
    MovingAvg(usize),
}

/// Trendline specification (`<c:trendline>`).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct TrendlineSpec {
    pub name: Option<String>,
    pub kind: TrendlineKind,
    pub forward: f64,
    pub backward: f64,
    pub intercept: Option<f64>,
    pub disp_eq: bool,
    pub disp_r_sqr: bool,
    pub sp_pr: ShapeStyle,
}

/// Error bar direction (`<c:errDir val="x|y"/>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ErrorBarDir {
    X,
    #[default]
    Y,
}

/// Error bar side (`<c:errBarType val="both|plus|minus"/>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ErrorBarType {
    #[default]
    Both,
    Plus,
    Minus,
}

/// Error bar value computation mode (`<c:errValType val="..."/>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ErrorBarValType {
    #[default]
    FixedVal,
    Percentage,
    StdDev,
    StdErr,
    Custom,
}

/// Error bar specification (`<c:errBars>`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ErrorBarSpec {
    pub dir: ErrorBarDir,
    pub bar_type: ErrorBarType,
    pub val_type: ErrorBarValType,
    pub val: f64,
    pub no_end_cap: bool,
    pub plus: Vec<f64>,
    pub minus: Vec<f64>,
    pub sp_pr: ShapeStyle,
}

impl Default for ErrorBarSpec {
    fn default() -> Self {
        Self {
            dir: ErrorBarDir::Y,
            bar_type: ErrorBarType::Both,
            val_type: ErrorBarValType::FixedVal,
            val: 1.0,
            no_end_cap: false,
            plus: Vec::new(),
            minus: Vec::new(),
            sp_pr: ShapeStyle::default(),
        }
    }
}

/// A single data series inside a `<c:*Chart>` plot.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct SeriesSpec {
    pub idx: u32,
    pub order: u32,
    pub name: String,
    pub categories: Vec<String>,
    /// Multi-level category rows (innermost level at index 0, outer grouping levels above).
    pub multi_level_categories: Vec<Vec<String>>,
    /// Y / primary numeric values (`None` represents a missing/NaN point).
    pub values: Vec<Option<f64>>,
    /// Optional X numeric values for Scatter & Bubble charts.
    pub x_values: Vec<Option<f64>>,
    /// Optional bubble size values for Bubble charts.
    pub bubble_sizes: Vec<Option<f64>>,
    pub sp_pr: ShapeStyle,
    pub marker: Option<MarkerStyle>,
    pub smooth: Option<bool>,
    pub explosion: Option<f64>,
    pub invert_if_negative: bool,
    pub data_points: Vec<DataPointStyle>,
    pub d_lbls: Option<DataLabelConfig>,
    pub d_lbl_overrides: Vec<DataLabelOverride>,
    pub trendlines: Vec<TrendlineSpec>,
    pub err_bars: Vec<ErrorBarSpec>,
    pub val_num_fmt: Option<String>,
}

/// Up/down candlestick bar styling for Stock and Line charts (`<c:upDownBars>`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UpDownBarsSpec {
    pub gap_width: f64,
    pub up_bars: ShapeStyle,
    pub down_bars: ShapeStyle,
}

impl Default for UpDownBarsSpec {
    fn default() -> Self {
        Self {
            gap_width: 150.0,
            up_bars: ShapeStyle::default(),
            down_bars: ShapeStyle::default(),
        }
    }
}

/// A single plot element inside `<c:plotArea>` (multiple plots form a combo chart).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlotSpec {
    pub family: ChartFamily,
    pub grouping: ChartGrouping,
    pub series: Vec<SeriesSpec>,
    pub ax_ids: Vec<u64>,
    pub gap_width: f64,
    pub overlap: f64,
    pub gap_depth: f64,
    pub vary_colors: bool,
    pub bar_shape: BarShape3D,
    pub scatter_style: ScatterStyle,
    pub radar_style: RadarStyle,
    pub of_pie_type: OfPieType,
    pub split_type: SplitType,
    pub split_pos: Option<f64>,
    pub cust_split: Vec<usize>,
    pub second_pie_size: f64,
    pub has_ser_lines: bool,
    pub ser_lines_style: ShapeStyle,
    pub hole_size: u8,
    pub first_slice_ang: f64,
    pub bubble_scale: f64,
    pub size_represents: BubbleSizeRepresents,
    pub show_neg_bubbles: bool,
    pub show_markers: bool,
    pub smooth: bool,
    pub drop_lines: Option<ShapeStyle>,
    pub hi_low_lines: Option<ShapeStyle>,
    pub up_down_bars: Option<UpDownBarsSpec>,
    pub d_lbls: DataLabelConfig,
    /// Wireframe flag for `surfaceChart`/`surface3DChart`.
    pub wireframe: bool,
}

impl Default for PlotSpec {
    fn default() -> Self {
        Self {
            family: ChartFamily::Column,
            grouping: ChartGrouping::Clustered,
            series: Vec::new(),
            ax_ids: Vec::new(),
            gap_width: 150.0,
            overlap: 0.0,
            gap_depth: 150.0,
            vary_colors: false,
            bar_shape: BarShape3D::Box,
            scatter_style: ScatterStyle::Marker,
            radar_style: RadarStyle::Standard,
            of_pie_type: OfPieType::Pie,
            split_type: SplitType::Auto,
            split_pos: None,
            cust_split: Vec::new(),
            second_pie_size: 75.0,
            has_ser_lines: false,
            ser_lines_style: ShapeStyle::default(),
            hole_size: 50,
            first_slice_ang: 0.0,
            bubble_scale: 100.0,
            size_represents: BubbleSizeRepresents::Area,
            show_neg_bubbles: false,
            show_markers: false,
            smooth: false,
            drop_lines: None,
            hi_low_lines: None,
            up_down_bars: None,
            d_lbls: DataLabelConfig::default(),
            wireframe: false,
        }
    }
}

/// Axis kind (`catAx`, `valAx`, `dateAx`, `serAx`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum AxisKind {
    #[default]
    Cat,
    Val,
    Date,
    Ser,
}

/// Axis position (`l`, `r`, `t`, `b`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum AxisPos {
    Left,
    Right,
    Top,
    #[default]
    Bottom,
}

/// Tick mark style (`out`, `in`, `cross`, `none`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum TickMark {
    #[default]
    Out,
    In,
    Cross,
    None,
}

/// Tick label placement (`nextTo`, `high`, `low`, `none`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum TickLabelPos {
    #[default]
    NextTo,
    High,
    Low,
    None,
}

/// Axis crossing mode (`autoZero`, `min`, `max`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Crosses {
    #[default]
    AutoZero,
    Min,
    Max,
}

/// How category axis crosses value axis (`between` vs `midCat`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum CrossBetween {
    #[default]
    Between,
    MidCat,
}

/// Built-in display units (`<c:dispUnits><c:builtInUnit val="..."/>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DispUnitBuiltIn {
    Hundreds,
    Thousands,
    TenThousands,
    HundredThousands,
    Millions,
    TenMillions,
    HundredMillions,
    Billions,
    Trillions,
}

impl DispUnitBuiltIn {
    pub fn divisor(self) -> f64 {
        match self {
            Self::Hundreds => 1e2,
            Self::Thousands => 1e3,
            Self::TenThousands => 1e4,
            Self::HundredThousands => 1e5,
            Self::Millions => 1e6,
            Self::TenMillions => 1e7,
            Self::HundredMillions => 1e8,
            Self::Billions => 1e9,
            Self::Trillions => 1e12,
        }
    }

    pub fn default_caption(self) -> &'static str {
        match self {
            Self::Hundreds => "Hundreds",
            Self::Thousands => "Thousands",
            Self::TenThousands => "10,000s",
            Self::HundredThousands => "100,000s",
            Self::Millions => "Millions",
            Self::TenMillions => "10 Millions",
            Self::HundredMillions => "100 Millions",
            Self::Billions => "Billions",
            Self::Trillions => "Trillions",
        }
    }
}

/// Complete axis specification (`catAx`, `valAx`, `dateAx`, `serAx`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AxisSpec {
    pub id: u64,
    pub kind: AxisKind,
    pub pos: AxisPos,
    pub cross_ax: u64,
    pub delete: bool,
    pub orientation_reversed: bool,
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub log_base: Option<f64>,
    pub major_unit: Option<f64>,
    pub minor_unit: Option<f64>,
    pub crosses: Crosses,
    pub crosses_at: Option<f64>,
    pub cross_between: CrossBetween,
    pub major_tick_mark: TickMark,
    pub minor_tick_mark: TickMark,
    pub tick_lbl_pos: TickLabelPos,
    pub tick_lbl_skip: Option<usize>,
    pub num_fmt: Option<String>,
    pub source_linked: bool,
    pub disp_unit_builtin: Option<DispUnitBuiltIn>,
    pub disp_unit_custom: Option<f64>,
    pub disp_unit_label: Option<String>,
    pub title: Option<TitleSpec>,
    pub major_gridlines: Option<ShapeStyle>,
    pub minor_gridlines: Option<ShapeStyle>,
    pub sp_pr: ShapeStyle,
    pub text_rot_deg: f64,
    pub vert_ea: bool,
}

impl Default for AxisSpec {
    fn default() -> Self {
        Self {
            id: 0,
            kind: AxisKind::Cat,
            pos: AxisPos::Bottom,
            cross_ax: 0,
            delete: false,
            orientation_reversed: false,
            min: None,
            max: None,
            log_base: None,
            major_unit: None,
            minor_unit: None,
            crosses: Crosses::AutoZero,
            crosses_at: None,
            cross_between: CrossBetween::Between,
            major_tick_mark: TickMark::Out,
            minor_tick_mark: TickMark::None,
            tick_lbl_pos: TickLabelPos::NextTo,
            tick_lbl_skip: None,
            num_fmt: None,
            source_linked: true,
            disp_unit_builtin: None,
            disp_unit_custom: None,
            disp_unit_label: None,
            title: None,
            major_gridlines: None,
            minor_gridlines: None,
            sp_pr: ShapeStyle::default(),
            text_rot_deg: 0.0,
            vert_ea: false,
        }
    }
}

/// Title specification for chart title or axis titles.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TitleSpec {
    pub text: String,
    pub overlay: bool,
    pub sp_pr: ShapeStyle,
    pub font_size_pt: Option<f64>,
    pub bold: bool,
    pub color: Option<ColorSpec>,
    pub rot_deg: f64,
    pub vert_ea: bool,
}

impl Default for TitleSpec {
    fn default() -> Self {
        Self {
            text: String::new(),
            overlay: false,
            sp_pr: ShapeStyle::default(),
            font_size_pt: None,
            bold: true,
            color: None,
            rot_deg: 0.0,
            vert_ea: false,
        }
    }
}

/// Legend position (`r`, `l`, `t`, `b`, `tr`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum LegendPos {
    #[default]
    Right,
    Left,
    Top,
    Bottom,
    TopRight,
}

/// Per-entry legend override (`<c:legendEntry>`).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct LegendEntryOverride {
    pub idx: usize,
    pub delete: bool,
    pub text_color: Option<ColorSpec>,
    pub bold: bool,
}

/// Legend specification (`<c:legend>`).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct LegendSpec {
    pub pos: LegendPos,
    pub overlay: bool,
    pub entries: Vec<LegendEntryOverride>,
    pub sp_pr: ShapeStyle,
}

/// Attached data table below category axis (`<c:dTable>`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DataTableSpec {
    pub show_horz_border: bool,
    pub show_vert_border: bool,
    pub show_outline: bool,
    pub show_keys: bool,
    pub sp_pr: ShapeStyle,
}

impl Default for DataTableSpec {
    fn default() -> Self {
        Self {
            show_horz_border: true,
            show_vert_border: true,
            show_outline: true,
            show_keys: true,
            sp_pr: ShapeStyle::default(),
        }
    }
}

/// 3D camera parameters (`<c:view3D>`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct View3D {
    pub rot_x: f64,
    pub rot_y: f64,
    pub perspective: f64,
    pub r_ang_ax: bool,
    pub h_percent: f64,
    pub depth_percent: f64,
}

impl Default for View3D {
    fn default() -> Self {
        Self {
            rot_x: 15.0,
            rot_y: 20.0,
            perspective: 30.0,
            r_ang_ax: true,
            h_percent: 100.0,
            depth_percent: 100.0,
        }
    }
}

/// Full, canonical OOXML DrawingML & legacy OLE chart model.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChartModel {
    pub title: Option<TitleSpec>,
    pub auto_title_deleted: bool,
    pub view_3d: Option<View3D>,
    pub plots: Vec<PlotSpec>,
    pub axes: Vec<AxisSpec>,
    pub legend: Option<LegendSpec>,
    /// True when `<c:legend>` was explicitly omitted from `<c:chartSpace>`.
    pub legend_absent: bool,
    pub data_table: Option<DataTableSpec>,
    pub disp_blanks_as: DispBlanksAs,
    pub chart_sp_pr: ShapeStyle,
    pub plot_sp_pr: ShapeStyle,
    /// Optional Hancom `ho:hncChartStyle/@colorIndex`.
    pub hancom_color_index: Option<u32>,
    /// Optional OOXML `<c:style val="..."/>` or `<c14:style val="..."/>`.
    pub chart_style_id: Option<u32>,
    pub date_1904: bool,
    pub rounded_corners: bool,
    pub width: HwpUnit,
    pub height: HwpUnit,
}

impl Default for ChartModel {
    fn default() -> Self {
        Self {
            title: None,
            auto_title_deleted: false,
            view_3d: None,
            plots: Vec::new(),
            axes: Vec::new(),
            legend: None,
            legend_absent: true,
            data_table: None,
            disp_blanks_as: DispBlanksAs::Gap,
            chart_sp_pr: ShapeStyle::default(),
            plot_sp_pr: ShapeStyle::default(),
            hancom_color_index: None,
            chart_style_id: None,
            date_1904: false,
            rounded_corners: false,
            width: HwpUnit::from_mm(120.0),
            height: HwpUnit::from_mm(70.0),
        }
    }
}

impl ChartModel {
    /// Primary chart family (from the first plot, defaulting to `Column`).
    pub fn primary_family(&self) -> ChartFamily {
        self.plots
            .first()
            .map(|p| p.family)
            .unwrap_or(ChartFamily::Column)
    }

    /// True if this chart combines multiple plot elements (e.g., bar + line combo).
    pub fn is_combo(&self) -> bool {
        self.plots.len() > 1
    }

    /// All categories collected from the first series that defines categories.
    pub fn primary_categories(&self) -> &[String] {
        for plot in &self.plots {
            for ser in &plot.series {
                if !ser.categories.is_empty() {
                    return &ser.categories;
                }
            }
        }
        &[]
    }

    /// Effective chart title text honoring `<c:autoTitleDeleted val="0"/>` single-series fallback.
    pub fn effective_title(&self) -> Option<String> {
        if let Some(t) = &self.title {
            let trimmed = t.text.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
        if !self.auto_title_deleted {
            let total_series: usize = self.plots.iter().map(|p| p.series.len()).sum();
            if total_series == 1
                && let Some(ser) = self.plots.iter().flat_map(|p| p.series.iter()).next()
                && !ser.name.trim().is_empty()
            {
                return Some(ser.name.trim().to_string());
            }
        }
        None
    }

    /// Down-convert to legacy [`ExtendedChart`] for backward-compatible callers.
    pub fn to_extended_chart(&self) -> ExtendedChart {
        let first_plot = self.plots.first();
        let family = self.primary_family();
        let kind = family.to_extended_kind();
        let grouping = first_plot.map(|p| p.grouping).unwrap_or_default();
        let categories = self.primary_categories().to_vec();
        let theme = crate::ooxml_chart::theme::ChartTheme::for_model(self);

        let mut series = Vec::new();
        for plot in &self.plots {
            for ser in &plot.series {
                let explicit_color = theme.resolve_shape_fill_color(&ser.sp_pr).or_else(|| {
                    ser.sp_pr
                        .line
                        .as_ref()
                        .and_then(|l| l.fill.as_ref())
                        .and_then(|f| theme.resolve_fill_color(f))
                });
                series.push(ExtendedChartSeries {
                    name: ser.name.clone(),
                    x_values: ser.x_values.iter().map(|v| v.unwrap_or(0.0)).collect(),
                    values: ser.values.iter().map(|v| v.unwrap_or(0.0)).collect(),
                    color: explicit_color,
                });
            }
        }

        let cat_axis_title = self
            .axes
            .iter()
            .find(|a| {
                a.kind == AxisKind::Cat
                    || a.kind == AxisKind::Date
                    || (family == ChartFamily::Scatter && a.pos == AxisPos::Bottom)
            })
            .and_then(|a| a.title.as_ref())
            .map(|t| t.text.clone())
            .unwrap_or_default();

        let val_axis_title = self
            .axes
            .iter()
            .find(|a| {
                a.kind == AxisKind::Val
                    && !(family == ChartFamily::Scatter && a.pos == AxisPos::Bottom)
            })
            .and_then(|a| a.title.as_ref())
            .map(|t| t.text.clone())
            .unwrap_or_default();

        let show_val = first_plot
            .map(|p| {
                p.d_lbls.show_val
                    || p.series
                        .iter()
                        .any(|s| s.d_lbls.as_ref().is_some_and(|d| d.show_val))
            })
            .unwrap_or(false);

        ExtendedChart {
            title: self.effective_title().unwrap_or_default(),
            kind,
            grouping,
            categories,
            series,
            show_val,
            show_legend: self.legend.is_some(),
            cat_axis_title,
            val_axis_title,
            hole_size_percent: first_plot.map(|p| p.hole_size).unwrap_or(50),
            scatter_connect_lines: first_plot
                .map(|p| p.scatter_style.draws_line())
                .unwrap_or(false),
            width: self.width,
            height: self.height,
            model: Some(Box::new(self.clone())),
        }
    }

    /// Down-convert to core IR [`ChartObject`].
    pub fn to_chart_object(&self) -> ChartObject {
        self.to_extended_chart().to_chart_object()
    }
}
