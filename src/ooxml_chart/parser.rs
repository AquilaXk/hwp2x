//! Owner-scoped XML path-stack parser for OOXML DrawingML `<c:chartSpace>` documents.
//!
//! Strictly scopes every `<c:spPr>`, `<c:dLbls>`, `<c:marker>`, `<c:numFmt>`, `<c:title>`,
//! `<c:txPr>`, and `<c:axId>` to its exact XML ancestor so nested styling (such as a marker
//! or data-label `noFill`) never leaks upward into the owning series or plot area.

use crate::error::Result;
use crate::model::BorderLineKind;
use crate::ooxml_chart::types::*;
use crate::parser::hwpx::header::{attr_str, local_name};
use crate::units::ColorRef;
use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};

const MAX_POINT_INDEX: usize = 65_536;

/// Parse an OOXML DrawingML `<c:chartSpace>` XML document into a canonical [`ChartModel`].
pub fn parse_chart_model(xml: &str) -> Result<ChartModel> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);

    let mut state = ParserState::default();
    let mut buf = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let name = local_name(e.name().as_ref());
                state.on_start(&name, &e, false);
            }
            Ok(Event::Empty(e)) => {
                let name = local_name(e.name().as_ref());
                state.on_start(&name, &e, true);
                state.on_end(&name);
            }
            Ok(Event::DocType(_)) => {
                return Err(crate::error::Hwp2xError::InvalidFormat(
                    "Chart XML forbids XML DOCTYPE/DTD declarations (fail-closed XXE guard)"
                        .to_string(),
                ));
            }
            Ok(Event::Text(e)) => {
                state.on_text(e.as_ref());
            }
            Ok(Event::GeneralRef(e)) => {
                if let Some(txt) = crate::zip_util::resolve_xml_general_ref(&e) {
                    state.on_text(&txt);
                }
            }
            Ok(Event::End(e)) => {
                let name = local_name(e.name().as_ref());
                state.on_end(&name);
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }

    Ok(state.finish())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SpPrOwner {
    ChartSpace,
    PlotArea,
    Title,
    Legend,
    DataTable,
    Series,
    DataPoint,
    Marker,
    DataLabels,
    DataLabelOverride,
    Trendline,
    ErrorBar,
    Axis,
    MajorGridlines,
    MinorGridlines,
    DropLines,
    HiLowLines,
    UpBars,
    DownBars,
    SerLines,
    Ignore,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TextTarget {
    None,
    ChartTitle,
    AxisTitle,
    DispUnitLabel,
    SeriesName,
    DataLabelCustomText,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum ValListTarget {
    #[default]
    None,
    Cat,
    MultiLvlCat,
    Val,
    XVal,
    YVal,
    BubbleSize,
    ErrPlus,
    ErrMinus,
}

#[derive(Debug, Clone, Default)]
struct SpPrBuilder {
    owner: Option<SpPrOwner>,
    style: ShapeStyle,
    in_ln: bool,
    cur_line: LineStyle,
    in_grad: bool,
    grad_angle: f64,
    grad_stops: Vec<(f64, ColorSpec)>,
    cur_gs_pos: f64,
    in_patt: bool,
    patt_preset: String,
    patt_fg: Option<ColorSpec>,
    patt_bg: Option<ColorSpec>,
    patt_slot_bg: bool,
    cur_color: Option<ColorSpec>,
}

#[derive(Default)]
struct ParserState {
    path: Vec<String>,
    model: ChartModel,

    cur_plot: Option<PlotSpec>,
    cur_ser: Option<SeriesSpec>,
    cur_dpt: Option<DataPointStyle>,
    cur_marker: Option<MarkerStyle>,
    cur_dlbls: Option<DataLabelConfig>,
    cur_dlbl: Option<DataLabelOverride>,
    cur_trendline: Option<TrendlineSpec>,
    cur_err_bars: Option<ErrorBarSpec>,
    cur_axis: Option<AxisSpec>,
    cur_title: Option<TitleSpec>,
    cur_legend: Option<LegendSpec>,
    cur_legend_entry: Option<LegendEntryOverride>,
    cur_dtable: Option<DataTableSpec>,

    sp_builder: Option<SpPrBuilder>,
    dlbl_text_color: Option<ColorSpec>,
    title_text_color: Option<ColorSpec>,
    legend_entry_color: Option<ColorSpec>,

    val_target: ValListTarget,
    cur_pt_idx: Option<usize>,
    cur_lvl_idx: usize,
    cur_num_fmt_cache: Option<String>,
    text_buf: String,
    capture_text: bool,

    saw_legend: bool,
    in_plot_dlbls: bool,
    in_ser_dlbls: bool,
    in_dlbl_override: bool,
    in_axis_title: bool,
    in_disp_units_lbl: bool,
    in_chart_title: bool,
    in_ser_tx: bool,
    in_trendline_name: bool,
    in_separator: bool,
    in_format_code: bool,
    in_cust_split: bool,
    in_ext_lst: bool,
}

impl ParserState {
    fn parent(&self) -> Option<&str> {
        self.path.last().map(String::as_str)
    }

    fn has_ancestor(&self, name: &str) -> bool {
        self.path.iter().any(|p| p == name)
    }

    fn on_start(&mut self, name: &str, e: &BytesStart<'_>, is_empty: bool) {
        let parent = self.parent().unwrap_or("").to_string();
        self.path.push(name.to_string());

        // Handle Hancom extensions inside extLst
        if name == "extLst" {
            self.in_ext_lst = true;
            return;
        }
        if self.in_ext_lst {
            if name == "hncChartStyle"
                && let Some(idx) = attr_str(e, "colorIndex").and_then(|s| s.parse::<u32>().ok())
            {
                self.model.hancom_color_index = Some(idx);
            }
            return;
        }

        // If inside spPr, delegate shape/fill/line/color elements to the active builder
        if self.sp_builder.is_some() {
            self.handle_sp_pr_start(name, e);
            return;
        }

        // Color children of text run properties (defRPr / rPr) for title, dLbls, legendEntry
        if matches!(name, "srgbClr" | "schemeClr" | "sysClr") {
            let color = parse_color_node(name, e);
            if let Some(c) = color {
                if self.in_chart_title || self.in_axis_title {
                    self.title_text_color = Some(c);
                } else if self.in_dlbl_override || self.in_ser_dlbls || self.in_plot_dlbls {
                    self.dlbl_text_color = Some(c);
                } else if self.cur_legend_entry.is_some() {
                    self.legend_entry_color = Some(c);
                }
            }
            return;
        }
        if let Some(tr) = parse_color_transform(name, e) {
            if let Some(c) = self.title_text_color.as_mut() {
                c.transforms.push(tr);
            } else if let Some(c) = self.dlbl_text_color.as_mut() {
                c.transforms.push(tr);
            } else if let Some(c) = self.legend_entry_color.as_mut() {
                c.transforms.push(tr);
            }
            return;
        }

        match name {
            // Top-level chartSpace settings
            "date1904" => {
                self.model.date_1904 = parse_bool_attr(e, true);
            }
            "roundedCorners" => {
                self.model.rounded_corners = parse_bool_attr(e, true);
            }
            "style" => {
                if let Some(v) = attr_str(e, "val").and_then(|s| s.parse::<u32>().ok()) {
                    self.model.chart_style_id = Some(v);
                }
            }
            "autoTitleDeleted" => {
                self.model.auto_title_deleted = parse_bool_attr(e, true);
            }
            "dispBlanksAs" => {
                if let Some(v) = attr_str(e, "val") {
                    self.model.disp_blanks_as = match v.as_str() {
                        "zero" => DispBlanksAs::Zero,
                        "span" => DispBlanksAs::Span,
                        _ => DispBlanksAs::Gap,
                    };
                }
            }

            // 3D camera
            "view3D" => {
                self.model.view_3d = Some(View3D::default());
            }
            "rotX" => {
                if let Some(v) = parse_f64_attr(e)
                    && let Some(v3) = self.model.view_3d.as_mut()
                {
                    v3.rot_x = v.clamp(-90.0, 90.0);
                }
            }
            "rotY" => {
                if let Some(v) = parse_f64_attr(e)
                    && let Some(v3) = self.model.view_3d.as_mut()
                {
                    v3.rot_y = v.rem_euclid(360.0);
                }
            }
            "perspective" => {
                if let Some(v) = parse_f64_attr(e)
                    && let Some(v3) = self.model.view_3d.as_mut()
                {
                    v3.perspective = v.clamp(0.0, 240.0);
                }
            }
            "rAngAx" => {
                if let Some(v3) = self.model.view_3d.as_mut() {
                    v3.r_ang_ax = parse_bool_attr(e, true);
                }
            }
            "hPercent" => {
                if let Some(v) = parse_f64_attr(e)
                    && let Some(v3) = self.model.view_3d.as_mut()
                {
                    v3.h_percent = v.clamp(5.0, 500.0);
                }
            }
            "depthPercent" => {
                if let Some(v) = parse_f64_attr(e)
                    && let Some(v3) = self.model.view_3d.as_mut()
                {
                    v3.depth_percent = v.clamp(20.0, 2000.0);
                }
            }

            // Plot elements (all 18 OOXML families)
            "barChart" => self.start_plot(ChartFamily::Column),
            "bar3DChart" => {
                self.start_plot(ChartFamily::Column3D);
                if self.model.view_3d.is_none() {
                    self.model.view_3d = Some(View3D::default());
                }
            }
            "lineChart" => self.start_plot(ChartFamily::Line),
            "line3DChart" => {
                self.start_plot(ChartFamily::Line3D);
                if self.model.view_3d.is_none() {
                    self.model.view_3d = Some(View3D::default());
                }
            }
            "areaChart" => self.start_plot(ChartFamily::Area),
            "area3DChart" => {
                self.start_plot(ChartFamily::Area3D);
                if self.model.view_3d.is_none() {
                    self.model.view_3d = Some(View3D::default());
                }
            }
            "pieChart" => self.start_plot(ChartFamily::Pie),
            "pie3DChart" => {
                self.start_plot(ChartFamily::Pie3D);
                if self.model.view_3d.is_none() {
                    self.model.view_3d = Some(View3D::default());
                }
            }
            "doughnutChart" => self.start_plot(ChartFamily::Doughnut),
            "ofPieChart" => self.start_plot(ChartFamily::OfPie),
            "scatterChart" => self.start_plot(ChartFamily::Scatter),
            "bubbleChart" => self.start_plot(ChartFamily::Bubble),
            "radarChart" => self.start_plot(ChartFamily::Radar),
            "stockChart" => self.start_plot(ChartFamily::Stock),
            "surfaceChart" => self.start_plot(ChartFamily::Surface),
            "surface3DChart" => {
                self.start_plot(ChartFamily::Surface3D);
                if self.model.view_3d.is_none() {
                    self.model.view_3d = Some(View3D::default());
                }
            }

            // Plot-level attributes
            "barDir" => {
                if let Some(plot) = self.cur_plot.as_mut()
                    && let Some(v) = attr_str(e, "val")
                {
                    let is_bar = v.eq_ignore_ascii_case("bar");
                    plot.family = match (plot.family, is_bar) {
                        (ChartFamily::Column3D | ChartFamily::Bar3D, true) => ChartFamily::Bar3D,
                        (ChartFamily::Column3D | ChartFamily::Bar3D, false) => {
                            ChartFamily::Column3D
                        }
                        (_, true) => ChartFamily::Bar,
                        (_, false) => ChartFamily::Column,
                    };
                }
            }
            "grouping" => {
                if let Some(plot) = self.cur_plot.as_mut()
                    && let Some(v) = attr_str(e, "val")
                {
                    plot.grouping = if v.eq_ignore_ascii_case("stacked") {
                        ChartGrouping::Stacked
                    } else if v.eq_ignore_ascii_case("percentStacked") {
                        ChartGrouping::PercentStacked
                    } else {
                        ChartGrouping::Clustered
                    };
                }
            }
            "varyColors" => {
                if let Some(plot) = self.cur_plot.as_mut() {
                    plot.vary_colors = parse_bool_attr(e, true);
                }
            }
            "gapWidth" => {
                if let Some(v) = parse_f64_attr(e)
                    && let Some(plot) = self.cur_plot.as_mut()
                {
                    if parent == "upDownBars" {
                        if let Some(ud) = plot.up_down_bars.as_mut() {
                            ud.gap_width = v.clamp(0.0, 500.0);
                        }
                    } else {
                        plot.gap_width = v.clamp(0.0, 500.0);
                    }
                }
            }
            "overlap" => {
                if let Some(v) = parse_f64_attr(e)
                    && let Some(plot) = self.cur_plot.as_mut()
                {
                    plot.overlap = v.clamp(-100.0, 100.0);
                }
            }
            "gapDepth" => {
                if let Some(v) = parse_f64_attr(e)
                    && let Some(plot) = self.cur_plot.as_mut()
                {
                    plot.gap_depth = v.clamp(0.0, 500.0);
                }
            }
            "shape" => {
                if let Some(plot) = self.cur_plot.as_mut()
                    && let Some(v) = attr_str(e, "val")
                {
                    plot.bar_shape = match v.as_str() {
                        "cylinder" => BarShape3D::Cylinder,
                        "cone" => BarShape3D::Cone,
                        "coneToMax" => BarShape3D::ConeToMax,
                        "pyramid" => BarShape3D::Pyramid,
                        "pyramidToMax" => BarShape3D::PyramidToMax,
                        _ => BarShape3D::Box,
                    };
                }
            }
            "scatterStyle" => {
                if let Some(plot) = self.cur_plot.as_mut()
                    && let Some(v) = attr_str(e, "val")
                {
                    plot.scatter_style = match v.as_str() {
                        "none" => ScatterStyle::None,
                        "line" => ScatterStyle::Line,
                        "lineMarker" => ScatterStyle::LineMarker,
                        "smooth" => ScatterStyle::Smooth,
                        "smoothMarker" => ScatterStyle::SmoothMarker,
                        _ => ScatterStyle::Marker,
                    };
                }
            }
            "radarStyle" => {
                if let Some(plot) = self.cur_plot.as_mut()
                    && let Some(v) = attr_str(e, "val")
                {
                    plot.radar_style = match v.as_str() {
                        "marker" => RadarStyle::Marker,
                        "filled" => RadarStyle::Filled,
                        _ => RadarStyle::Standard,
                    };
                }
            }
            "ofPieType" => {
                if let Some(plot) = self.cur_plot.as_mut()
                    && let Some(v) = attr_str(e, "val")
                {
                    plot.of_pie_type = if v.eq_ignore_ascii_case("bar") {
                        OfPieType::Bar
                    } else {
                        OfPieType::Pie
                    };
                }
            }
            "splitType" => {
                if let Some(plot) = self.cur_plot.as_mut()
                    && let Some(v) = attr_str(e, "val")
                {
                    plot.split_type = match v.as_str() {
                        "pos" => SplitType::Pos,
                        "val" => SplitType::Val,
                        "percent" => SplitType::Percent,
                        "cust" => SplitType::Cust,
                        _ => SplitType::Auto,
                    };
                }
            }
            "splitPos" => {
                if let Some(v) = parse_f64_attr(e)
                    && let Some(plot) = self.cur_plot.as_mut()
                {
                    plot.split_pos = Some(v);
                }
            }
            "custSplit" => {
                self.in_cust_split = true;
            }
            "secondPiePt" if self.in_cust_split => {
                if let Some(v) = attr_str(e, "val").and_then(|s| s.parse::<usize>().ok())
                    && let Some(plot) = self.cur_plot.as_mut()
                {
                    plot.cust_split.push(v);
                }
            }
            "secondPieSize" => {
                if let Some(v) = parse_f64_attr(e)
                    && let Some(plot) = self.cur_plot.as_mut()
                {
                    plot.second_pie_size = v.clamp(5.0, 200.0);
                }
            }
            "serLines" => {
                if let Some(plot) = self.cur_plot.as_mut() {
                    plot.has_ser_lines = true;
                }
            }
            "holeSize" => {
                if let Some(v) = attr_str(e, "val").and_then(|s| s.parse::<u8>().ok())
                    && let Some(plot) = self.cur_plot.as_mut()
                {
                    plot.hole_size = v.clamp(10, 90);
                }
            }
            "firstSliceAng" => {
                if let Some(v) = parse_f64_attr(e)
                    && let Some(plot) = self.cur_plot.as_mut()
                {
                    plot.first_slice_ang = v.rem_euclid(360.0);
                }
            }
            "bubbleScale" => {
                if let Some(v) = parse_f64_attr(e)
                    && let Some(plot) = self.cur_plot.as_mut()
                {
                    plot.bubble_scale = v.clamp(0.0, 300.0);
                }
            }
            "sizeRepresents" => {
                if let Some(plot) = self.cur_plot.as_mut()
                    && let Some(v) = attr_str(e, "val")
                {
                    plot.size_represents = if v.eq_ignore_ascii_case("w") {
                        BubbleSizeRepresents::Width
                    } else {
                        BubbleSizeRepresents::Area
                    };
                }
            }
            "showNegBubbles" => {
                if let Some(plot) = self.cur_plot.as_mut() {
                    plot.show_neg_bubbles = parse_bool_attr(e, true);
                }
            }
            "wireframe" => {
                if let Some(plot) = self.cur_plot.as_mut() {
                    plot.wireframe = parse_bool_attr(e, true);
                }
            }
            "dropLines" => {
                if let Some(plot) = self.cur_plot.as_mut() {
                    plot.drop_lines = Some(ShapeStyle::default());
                }
            }
            "hiLowLines" => {
                if let Some(plot) = self.cur_plot.as_mut() {
                    plot.hi_low_lines = Some(ShapeStyle::default());
                }
            }
            "upDownBars" => {
                if let Some(plot) = self.cur_plot.as_mut() {
                    plot.up_down_bars = Some(UpDownBarsSpec::default());
                }
            }

            // Series & per-point styling
            "ser" => {
                let default_idx = self.cur_plot.as_ref().map(|p| p.series.len()).unwrap_or(0);
                self.cur_ser = Some(SeriesSpec {
                    idx: default_idx as u32,
                    order: default_idx as u32,
                    name: format!("Series {}", default_idx + 1),
                    ..SeriesSpec::default()
                });
            }
            "dPt" if self.cur_ser.is_some() => {
                self.cur_dpt = Some(DataPointStyle::default());
            }
            "marker" => {
                // Distinguish plot-level `<c:marker val="1"/>` from series/dPt `<c:marker>...</c:marker>`
                if self.cur_dpt.is_some() || self.cur_ser.is_some() {
                    self.cur_marker = Some(MarkerStyle::default());
                } else if let Some(plot) = self.cur_plot.as_mut() {
                    plot.show_markers = parse_bool_attr(e, true);
                }
            }
            "symbol" => {
                if let Some(m) = self.cur_marker.as_mut()
                    && let Some(v) = attr_str(e, "val")
                {
                    m.symbol = parse_marker_symbol(&v);
                }
            }
            "size" => {
                if let Some(m) = self.cur_marker.as_mut()
                    && let Some(v) = parse_f64_attr(e)
                {
                    m.size = v.clamp(2.0, 72.0);
                }
            }
            "smooth" => {
                let b = parse_bool_attr(e, true);
                if let Some(ser) = self.cur_ser.as_mut() {
                    ser.smooth = Some(b);
                } else if let Some(plot) = self.cur_plot.as_mut() {
                    plot.smooth = b;
                }
            }
            "explosion" => {
                if let Some(v) = parse_f64_attr(e) {
                    if let Some(dpt) = self.cur_dpt.as_mut() {
                        dpt.explosion = Some(v.clamp(0.0, 400.0));
                    } else if let Some(ser) = self.cur_ser.as_mut() {
                        ser.explosion = Some(v.clamp(0.0, 400.0));
                    }
                }
            }
            "invertIfNegative" => {
                let b = parse_bool_attr(e, true);
                if let Some(dpt) = self.cur_dpt.as_mut() {
                    dpt.invert_if_negative = Some(b);
                } else if let Some(ser) = self.cur_ser.as_mut() {
                    ser.invert_if_negative = b;
                }
            }
            "idx" => {
                if let Some(v) = attr_str(e, "val").and_then(|s| s.parse::<usize>().ok()) {
                    if let Some(dl) = self.cur_dlbl.as_mut() {
                        dl.idx = v;
                    } else if let Some(dpt) = self.cur_dpt.as_mut() {
                        dpt.idx = v;
                    } else if let Some(le) = self.cur_legend_entry.as_mut() {
                        le.idx = v;
                    } else if let Some(ser) = self.cur_ser.as_mut() {
                        ser.idx = v as u32;
                    }
                }
            }
            "order" => {
                if let Some(v) = attr_str(e, "val").and_then(|s| s.parse::<u32>().ok())
                    && let Some(ser) = self.cur_ser.as_mut()
                {
                    ser.order = v;
                }
            }

            // Data containers inside series / errBars
            "tx" if self.cur_ser.is_some()
                && !self.in_dlbl_override
                && !self.in_chart_title
                && !self.in_axis_title =>
            {
                self.in_ser_tx = true;
            }
            "cat" if self.cur_ser.is_some() => {
                self.val_target = ValListTarget::Cat;
                self.cur_lvl_idx = 0;
            }
            "multiLvlStrCache" if self.val_target == ValListTarget::Cat => {
                self.val_target = ValListTarget::MultiLvlCat;
                self.cur_lvl_idx = 0;
            }
            "lvl" if self.val_target == ValListTarget::MultiLvlCat => {
                if let Some(ser) = self.cur_ser.as_mut() {
                    ser.multi_level_categories.push(Vec::new());
                    self.cur_lvl_idx = ser.multi_level_categories.len() - 1;
                }
            }
            "val" if self.cur_ser.is_some() && self.cur_err_bars.is_none() => {
                self.val_target = ValListTarget::Val;
                self.cur_num_fmt_cache = None;
            }
            "xVal" if self.cur_ser.is_some() => {
                self.val_target = ValListTarget::XVal;
            }
            "yVal" if self.cur_ser.is_some() => {
                self.val_target = ValListTarget::YVal;
                self.cur_num_fmt_cache = None;
            }
            "bubbleSize" if self.cur_ser.is_some() => {
                self.val_target = ValListTarget::BubbleSize;
            }
            "plus" if self.cur_err_bars.is_some() => {
                self.val_target = ValListTarget::ErrPlus;
            }
            "minus" if self.cur_err_bars.is_some() => {
                self.val_target = ValListTarget::ErrMinus;
            }
            "pt" if self.val_target != ValListTarget::None => {
                self.cur_pt_idx = attr_str(e, "idx").and_then(|s| s.parse::<usize>().ok());
            }
            "formatCode" => {
                self.in_format_code = true;
                self.text_buf.clear();
                self.capture_text = true;
            }
            "v" => {
                if self.val_target != ValListTarget::None || self.in_ser_tx {
                    self.text_buf.clear();
                    self.capture_text = true;
                }
            }
            "t" => {
                if self.active_text_target() != TextTarget::None {
                    self.text_buf.clear();
                    self.capture_text = true;
                }
            }

            // Data labels (`dLbls` and `dLbl`)
            "dLbls" => {
                self.cur_dlbls = Some(DataLabelConfig::default());
                if self.cur_ser.is_some() {
                    self.in_ser_dlbls = true;
                } else {
                    self.in_plot_dlbls = true;
                }
            }
            "dLbl" if self.in_ser_dlbls || self.in_plot_dlbls => {
                self.cur_dlbl = Some(DataLabelOverride::default());
                self.in_dlbl_override = true;
            }
            "showVal" => {
                let b = parse_bool_attr(e, true);
                if let Some(cfg) = self.active_dlbl_cfg_mut() {
                    cfg.show_val = b;
                }
            }
            "showPercent" => {
                let b = parse_bool_attr(e, true);
                if let Some(cfg) = self.active_dlbl_cfg_mut() {
                    cfg.show_percent = b;
                }
            }
            "showCatName" => {
                let b = parse_bool_attr(e, true);
                if let Some(cfg) = self.active_dlbl_cfg_mut() {
                    cfg.show_cat_name = b;
                }
            }
            "showSerName" => {
                let b = parse_bool_attr(e, true);
                if let Some(cfg) = self.active_dlbl_cfg_mut() {
                    cfg.show_ser_name = b;
                }
            }
            "showBubbleSize" => {
                let b = parse_bool_attr(e, true);
                if let Some(cfg) = self.active_dlbl_cfg_mut() {
                    cfg.show_bubble_size = b;
                }
            }
            "showLegendKey" => {
                let b = parse_bool_attr(e, true);
                if let Some(cfg) = self.active_dlbl_cfg_mut() {
                    cfg.show_legend_key = b;
                }
            }
            "showLeaderLines" => {
                let b = parse_bool_attr(e, true);
                if let Some(cfg) = self.active_dlbl_cfg_mut() {
                    cfg.show_leader_lines = b;
                }
            }
            "dLblPos" => {
                if let Some(v) = attr_str(e, "val")
                    && let Some(cfg) = self.active_dlbl_cfg_mut()
                {
                    cfg.pos = Some(match v.as_str() {
                        "b" => DataLabelPos::Bottom,
                        "ctr" => DataLabelPos::Center,
                        "inBase" => DataLabelPos::InsideBase,
                        "inEnd" => DataLabelPos::InsideEnd,
                        "l" => DataLabelPos::Left,
                        "outEnd" => DataLabelPos::OutsideEnd,
                        "r" => DataLabelPos::Right,
                        "t" => DataLabelPos::Top,
                        _ => DataLabelPos::BestFit,
                    });
                }
            }
            "separator" => {
                self.in_separator = true;
                self.text_buf.clear();
                self.capture_text = true;
            }

            // Trendlines
            "trendline" if self.cur_ser.is_some() => {
                self.cur_trendline = Some(TrendlineSpec::default());
            }
            "name" if self.cur_trendline.is_some() => {
                self.in_trendline_name = true;
                self.text_buf.clear();
                self.capture_text = true;
            }
            "trendlineType" => {
                if let Some(tl) = self.cur_trendline.as_mut()
                    && let Some(v) = attr_str(e, "val")
                {
                    tl.kind = match v.as_str() {
                        "exp" => TrendlineKind::Exponential,
                        "log" => TrendlineKind::Logarithmic,
                        "power" => TrendlineKind::Power,
                        "poly" => TrendlineKind::Polynomial(2),
                        "movingAvg" => TrendlineKind::MovingAvg(2),
                        _ => TrendlineKind::Linear,
                    };
                }
            }
            "period" => {
                if let Some(tl) = self.cur_trendline.as_mut()
                    && let Some(v) = attr_str(e, "val").and_then(|s| s.parse::<usize>().ok())
                {
                    tl.kind = TrendlineKind::MovingAvg(v.max(2));
                }
            }
            "forward" => {
                if let Some(tl) = self.cur_trendline.as_mut()
                    && let Some(v) = parse_f64_attr(e)
                {
                    tl.forward = v.max(0.0);
                }
            }
            "backward" => {
                if let Some(tl) = self.cur_trendline.as_mut()
                    && let Some(v) = parse_f64_attr(e)
                {
                    tl.backward = v.max(0.0);
                }
            }
            "intercept" => {
                if let Some(tl) = self.cur_trendline.as_mut()
                    && let Some(v) = parse_f64_attr(e)
                {
                    tl.intercept = Some(v);
                }
            }
            "dispEq" => {
                if let Some(tl) = self.cur_trendline.as_mut() {
                    tl.disp_eq = parse_bool_attr(e, true);
                }
            }
            "dispRSqr" => {
                if let Some(tl) = self.cur_trendline.as_mut() {
                    tl.disp_r_sqr = parse_bool_attr(e, true);
                }
            }

            // Error bars
            "errBars" if self.cur_ser.is_some() => {
                self.cur_err_bars = Some(ErrorBarSpec::default());
            }
            "errDir" => {
                if let Some(eb) = self.cur_err_bars.as_mut()
                    && let Some(v) = attr_str(e, "val")
                {
                    eb.dir = if v.eq_ignore_ascii_case("x") {
                        ErrorBarDir::X
                    } else {
                        ErrorBarDir::Y
                    };
                }
            }
            "errBarType" => {
                if let Some(eb) = self.cur_err_bars.as_mut()
                    && let Some(v) = attr_str(e, "val")
                {
                    eb.bar_type = match v.as_str() {
                        "plus" => ErrorBarType::Plus,
                        "minus" => ErrorBarType::Minus,
                        _ => ErrorBarType::Both,
                    };
                }
            }
            "errValType" => {
                if let Some(eb) = self.cur_err_bars.as_mut()
                    && let Some(v) = attr_str(e, "val")
                {
                    eb.val_type = match v.as_str() {
                        "percentage" => ErrorBarValType::Percentage,
                        "stdDev" => ErrorBarValType::StdDev,
                        "stdErr" => ErrorBarValType::StdErr,
                        "cust" => ErrorBarValType::Custom,
                        _ => ErrorBarValType::FixedVal,
                    };
                }
            }
            "noEndCap" => {
                if let Some(eb) = self.cur_err_bars.as_mut() {
                    eb.no_end_cap = parse_bool_attr(e, true);
                }
            }
            "val" if self.cur_err_bars.is_some() => {
                if let Some(v) = parse_f64_attr(e)
                    && let Some(eb) = self.cur_err_bars.as_mut()
                {
                    eb.val = v;
                }
            }

            // Axes
            "catAx" => self.start_axis(AxisKind::Cat),
            "valAx" => self.start_axis(AxisKind::Val),
            "dateAx" => self.start_axis(AxisKind::Date),
            "serAx" => self.start_axis(AxisKind::Ser),
            "axId" => {
                if let Some(id) = attr_str(e, "val").and_then(|s| s.parse::<u64>().ok()) {
                    if let Some(ax) = self.cur_axis.as_mut() {
                        ax.id = id;
                    } else if let Some(plot) = self.cur_plot.as_mut() {
                        plot.ax_ids.push(id);
                    }
                }
            }
            "axPos" => {
                if let Some(ax) = self.cur_axis.as_mut()
                    && let Some(v) = attr_str(e, "val")
                {
                    ax.pos = match v.as_str() {
                        "l" => AxisPos::Left,
                        "r" => AxisPos::Right,
                        "t" => AxisPos::Top,
                        _ => AxisPos::Bottom,
                    };
                }
            }
            "crossAx" => {
                if let Some(ax) = self.cur_axis.as_mut()
                    && let Some(id) = attr_str(e, "val").and_then(|s| s.parse::<u64>().ok())
                {
                    ax.cross_ax = id;
                }
            }
            "delete" => {
                let b = parse_bool_attr(e, true);
                if let Some(dl) = self.cur_dlbl.as_mut() {
                    dl.config.delete = b;
                } else if let Some(le) = self.cur_legend_entry.as_mut() {
                    le.delete = b;
                } else if let Some(ax) = self.cur_axis.as_mut() {
                    ax.delete = b;
                }
            }
            "orientation" => {
                if let Some(ax) = self.cur_axis.as_mut()
                    && let Some(v) = attr_str(e, "val")
                {
                    ax.orientation_reversed = v.eq_ignore_ascii_case("maxMin");
                }
            }
            "min" => {
                if let Some(ax) = self.cur_axis.as_mut()
                    && let Some(v) = parse_f64_attr(e)
                {
                    ax.min = Some(v);
                }
            }
            "max" => {
                if let Some(ax) = self.cur_axis.as_mut()
                    && let Some(v) = parse_f64_attr(e)
                {
                    ax.max = Some(v);
                }
            }
            "logBase" => {
                if let Some(ax) = self.cur_axis.as_mut()
                    && let Some(v) = parse_f64_attr(e)
                    && v >= 2.0
                {
                    ax.log_base = Some(v);
                }
            }
            "majorUnit" => {
                if let Some(ax) = self.cur_axis.as_mut()
                    && let Some(v) = parse_f64_attr(e)
                    && v > 0.0
                {
                    ax.major_unit = Some(v);
                }
            }
            "minorUnit" => {
                if let Some(ax) = self.cur_axis.as_mut()
                    && let Some(v) = parse_f64_attr(e)
                    && v > 0.0
                {
                    ax.minor_unit = Some(v);
                }
            }
            "crosses" => {
                if let Some(ax) = self.cur_axis.as_mut()
                    && let Some(v) = attr_str(e, "val")
                {
                    ax.crosses = match v.as_str() {
                        "min" => Crosses::Min,
                        "max" => Crosses::Max,
                        _ => Crosses::AutoZero,
                    };
                }
            }
            "crossesAt" => {
                if let Some(ax) = self.cur_axis.as_mut()
                    && let Some(v) = parse_f64_attr(e)
                {
                    ax.crosses_at = Some(v);
                }
            }
            "crossBetween" => {
                if let Some(ax) = self.cur_axis.as_mut()
                    && let Some(v) = attr_str(e, "val")
                {
                    ax.cross_between = if v.eq_ignore_ascii_case("midCat") {
                        CrossBetween::MidCat
                    } else {
                        CrossBetween::Between
                    };
                }
            }
            "majorTickMark" => {
                if let Some(ax) = self.cur_axis.as_mut()
                    && let Some(v) = attr_str(e, "val")
                {
                    ax.major_tick_mark = parse_tick_mark(&v);
                }
            }
            "minorTickMark" => {
                if let Some(ax) = self.cur_axis.as_mut()
                    && let Some(v) = attr_str(e, "val")
                {
                    ax.minor_tick_mark = parse_tick_mark(&v);
                }
            }
            "tickLblPos" => {
                if let Some(ax) = self.cur_axis.as_mut()
                    && let Some(v) = attr_str(e, "val")
                {
                    ax.tick_lbl_pos = match v.as_str() {
                        "high" => TickLabelPos::High,
                        "low" => TickLabelPos::Low,
                        "none" => TickLabelPos::None,
                        _ => TickLabelPos::NextTo,
                    };
                }
            }
            "tickLblSkip" => {
                if let Some(ax) = self.cur_axis.as_mut()
                    && let Some(v) = attr_str(e, "val").and_then(|s| s.parse::<usize>().ok())
                {
                    ax.tick_lbl_skip = Some(v.max(1));
                }
            }
            "numFmt" => {
                let code = attr_str(e, "formatCode");
                let linked = attr_str(e, "sourceLinked")
                    .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
                    .unwrap_or(true);
                if let Some(cfg) = self.active_dlbl_cfg_mut() {
                    cfg.num_fmt = code;
                    cfg.source_linked = linked;
                } else if let Some(ax) = self.cur_axis.as_mut() {
                    ax.num_fmt = code;
                    ax.source_linked = linked;
                }
            }
            "builtInUnit" => {
                if let Some(ax) = self.cur_axis.as_mut()
                    && let Some(v) = attr_str(e, "val")
                {
                    ax.disp_unit_builtin = match v.as_str() {
                        "hundreds" => Some(DispUnitBuiltIn::Hundreds),
                        "thousands" => Some(DispUnitBuiltIn::Thousands),
                        "tenThousands" => Some(DispUnitBuiltIn::TenThousands),
                        "hundredThousands" => Some(DispUnitBuiltIn::HundredThousands),
                        "millions" => Some(DispUnitBuiltIn::Millions),
                        "tenMillions" => Some(DispUnitBuiltIn::TenMillions),
                        "hundredMillions" => Some(DispUnitBuiltIn::HundredMillions),
                        "billions" => Some(DispUnitBuiltIn::Billions),
                        "trillions" => Some(DispUnitBuiltIn::Trillions),
                        _ => None,
                    };
                }
            }
            "custUnit" => {
                if let Some(ax) = self.cur_axis.as_mut()
                    && let Some(v) = parse_f64_attr(e)
                    && v > 0.0
                {
                    ax.disp_unit_custom = Some(v);
                }
            }
            "dispUnitsLbl" if self.cur_axis.is_some() => {
                self.in_disp_units_lbl = true;
            }
            "majorGridlines" => {
                if let Some(ax) = self.cur_axis.as_mut() {
                    ax.major_gridlines = Some(ShapeStyle::default());
                }
            }
            "minorGridlines" => {
                if let Some(ax) = self.cur_axis.as_mut() {
                    ax.minor_gridlines = Some(ShapeStyle::default());
                }
            }

            // Titles
            "title" => {
                self.cur_title = Some(TitleSpec::default());
                if self.cur_axis.is_some() {
                    self.in_axis_title = true;
                } else {
                    self.in_chart_title = true;
                }
            }
            "overlay" => {
                let b = parse_bool_attr(e, true);
                if let Some(t) = self.cur_title.as_mut() {
                    t.overlay = b;
                } else if let Some(l) = self.cur_legend.as_mut() {
                    l.overlay = b;
                }
            }

            // Text properties (`bodyPr`, `defRPr`, `rPr`)
            "bodyPr" => {
                let rot_deg = attr_str(e, "rot")
                    .and_then(|s| s.parse::<f64>().ok())
                    .map(|v| v / 60_000.0)
                    .unwrap_or(0.0);
                let vert_ea = attr_str(e, "vert")
                    .is_some_and(|v| v == "eaVert" || v == "vert" || v == "vert270");
                if let Some(t) = self.cur_title.as_mut() {
                    t.rot_deg = rot_deg;
                    t.vert_ea = vert_ea;
                } else if let Some(ax) = self.cur_axis.as_mut()
                    && !self.in_axis_title
                    && !self.in_disp_units_lbl
                {
                    ax.text_rot_deg = rot_deg;
                    ax.vert_ea = vert_ea;
                }
            }
            "defRPr" | "rPr" => {
                let sz = attr_str(e, "sz")
                    .and_then(|s| s.parse::<f64>().ok())
                    .map(|v| v / 100.0);
                let b = attr_str(e, "b").map(|v| v == "1" || v.eq_ignore_ascii_case("true"));
                if let Some(t) = self.cur_title.as_mut() {
                    if let Some(s) = sz {
                        t.font_size_pt = Some(s);
                    }
                    if let Some(bold) = b {
                        t.bold = bold;
                    }
                } else if let Some(cfg) = self.active_dlbl_cfg_mut() {
                    if let Some(s) = sz {
                        cfg.font_size_pt = Some(s);
                    }
                    if let Some(bold) = b {
                        cfg.bold = bold;
                    }
                } else if let Some(le) = self.cur_legend_entry.as_mut()
                    && let Some(bold) = b
                {
                    le.bold = bold;
                }
            }

            // Legend
            "legend" => {
                self.saw_legend = true;
                self.cur_legend = Some(LegendSpec::default());
            }
            "legendPos" => {
                if let Some(l) = self.cur_legend.as_mut()
                    && let Some(v) = attr_str(e, "val")
                {
                    l.pos = match v.as_str() {
                        "l" => LegendPos::Left,
                        "t" => LegendPos::Top,
                        "b" => LegendPos::Bottom,
                        "tr" => LegendPos::TopRight,
                        _ => LegendPos::Right,
                    };
                }
            }
            "legendEntry" if self.cur_legend.is_some() => {
                self.cur_legend_entry = Some(LegendEntryOverride::default());
            }

            // Data table (`dTable`)
            "dTable" => {
                self.cur_dtable = Some(DataTableSpec::default());
            }
            "showHorzBorder" => {
                if let Some(dt) = self.cur_dtable.as_mut() {
                    dt.show_horz_border = parse_bool_attr(e, true);
                }
            }
            "showVertBorder" => {
                if let Some(dt) = self.cur_dtable.as_mut() {
                    dt.show_vert_border = parse_bool_attr(e, true);
                }
            }
            "showOutline" => {
                if let Some(dt) = self.cur_dtable.as_mut() {
                    dt.show_outline = parse_bool_attr(e, true);
                }
            }
            "showKeys" => {
                if let Some(dt) = self.cur_dtable.as_mut() {
                    dt.show_keys = parse_bool_attr(e, true);
                }
            }

            // Owner-scoped `<c:spPr>`
            "spPr" if !is_empty => {
                let owner = match parent.as_str() {
                    "chartSpace" => SpPrOwner::ChartSpace,
                    "plotArea" => SpPrOwner::PlotArea,
                    "title" => SpPrOwner::Title,
                    "legend" => SpPrOwner::Legend,
                    "dTable" => SpPrOwner::DataTable,
                    "ser" => SpPrOwner::Series,
                    "dPt" => SpPrOwner::DataPoint,
                    "marker" => SpPrOwner::Marker,
                    "dLbls" => SpPrOwner::DataLabels,
                    "dLbl" => SpPrOwner::DataLabelOverride,
                    "trendline" => SpPrOwner::Trendline,
                    "errBars" => SpPrOwner::ErrorBar,
                    "catAx" | "valAx" | "dateAx" | "serAx" => SpPrOwner::Axis,
                    "majorGridlines" => SpPrOwner::MajorGridlines,
                    "minorGridlines" => SpPrOwner::MinorGridlines,
                    "dropLines" => SpPrOwner::DropLines,
                    "hiLowLines" => SpPrOwner::HiLowLines,
                    "upBars" => SpPrOwner::UpBars,
                    "downBars" => SpPrOwner::DownBars,
                    "serLines" => SpPrOwner::SerLines,
                    _ => SpPrOwner::Ignore,
                };
                self.sp_builder = Some(SpPrBuilder {
                    owner: Some(owner),
                    ..SpPrBuilder::default()
                });
            }

            _ => {}
        }

        // Special case: `<c:order val="k"/>` inside `<c:trendline>` sets polynomial degree
        if name == "order"
            && parent == "trendline"
            && let Some(tl) = self.cur_trendline.as_mut()
            && let Some(v) = attr_str(e, "val").and_then(|s| s.parse::<u8>().ok())
        {
            tl.kind = TrendlineKind::Polynomial(v.clamp(2, 6));
        }
    }

    fn handle_sp_pr_start(&mut self, name: &str, e: &BytesStart<'_>) {
        let Some(sp) = self.sp_builder.as_mut() else {
            return;
        };
        match name {
            "ln" => {
                sp.in_ln = true;
                let width_px = attr_str(e, "w")
                    .and_then(|s| s.parse::<f64>().ok())
                    .map(|emu| (emu / 9525.0).max(0.25))
                    .unwrap_or(1.0);
                sp.cur_line = LineStyle {
                    width_px,
                    fill: None,
                    dash: BorderLineKind::Solid,
                    no_fill: false,
                };
            }
            "prstDash" if sp.in_ln => {
                if let Some(v) = attr_str(e, "val") {
                    sp.cur_line.dash = parse_dash_style(&v);
                }
            }
            "noFill" => {
                if sp.in_ln {
                    sp.cur_line.no_fill = true;
                    sp.cur_line.fill = Some(FillStyle::NoFill);
                } else {
                    sp.style.fill = Some(FillStyle::NoFill);
                }
            }
            "gradFill" => {
                sp.in_grad = true;
                sp.grad_angle = 0.0;
                sp.grad_stops.clear();
            }
            "lin" if sp.in_grad => {
                if let Some(ang) = attr_str(e, "ang").and_then(|s| s.parse::<f64>().ok()) {
                    sp.grad_angle = ang / 60_000.0;
                }
            }
            "gs" if sp.in_grad => {
                sp.cur_gs_pos = attr_str(e, "pos")
                    .and_then(|s| s.parse::<f64>().ok())
                    .map(|p| (p / 100_000.0).clamp(0.0, 1.0))
                    .unwrap_or(0.0);
            }
            "pattFill" => {
                sp.in_patt = true;
                sp.patt_preset = attr_str(e, "prst").unwrap_or_else(|| "pct20".to_string());
                sp.patt_fg = None;
                sp.patt_bg = None;
                sp.patt_slot_bg = false;
            }
            "fgClr" if sp.in_patt => {
                sp.patt_slot_bg = false;
            }
            "bgClr" if sp.in_patt => {
                sp.patt_slot_bg = true;
            }
            "srgbClr" | "schemeClr" | "sysClr" => {
                sp.cur_color = parse_color_node(name, e);
            }
            _ => {
                if let Some(tr) = parse_color_transform(name, e)
                    && let Some(c) = sp.cur_color.as_mut()
                {
                    c.transforms.push(tr);
                }
            }
        }
    }

    fn handle_sp_pr_end(&mut self, name: &str) {
        let Some(sp) = self.sp_builder.as_mut() else {
            return;
        };
        match name {
            "srgbClr" | "schemeClr" | "sysClr" => {
                if let Some(c) = sp.cur_color.take() {
                    if sp.in_grad {
                        sp.grad_stops.push((sp.cur_gs_pos, c));
                    } else if sp.in_patt {
                        if sp.patt_slot_bg {
                            sp.patt_bg = Some(c);
                        } else {
                            sp.patt_fg = Some(c);
                        }
                    } else if sp.in_ln {
                        sp.cur_line.fill = Some(FillStyle::Solid(c));
                    } else {
                        sp.style.fill = Some(FillStyle::Solid(c));
                    }
                }
            }
            "gradFill" => {
                sp.in_grad = false;
                let fill = FillStyle::Gradient {
                    angle_deg: sp.grad_angle,
                    stops: std::mem::take(&mut sp.grad_stops),
                };
                if sp.in_ln {
                    sp.cur_line.fill = Some(fill);
                } else {
                    sp.style.fill = Some(fill);
                }
            }
            "pattFill" => {
                sp.in_patt = false;
                let fill = FillStyle::Pattern {
                    preset: std::mem::take(&mut sp.patt_preset),
                    fg: sp.patt_fg.take(),
                    bg: sp.patt_bg.take(),
                };
                if sp.in_ln {
                    sp.cur_line.fill = Some(fill);
                } else {
                    sp.style.fill = Some(fill);
                }
            }
            "ln" => {
                sp.in_ln = false;
                sp.style.line = Some(std::mem::take(&mut sp.cur_line));
            }
            "spPr" => {
                if let Some(done) = self.sp_builder.take()
                    && let Some(owner) = done.owner
                {
                    self.assign_sp_pr(owner, done.style);
                }
            }
            _ => {}
        }
    }

    fn assign_sp_pr(&mut self, owner: SpPrOwner, style: ShapeStyle) {
        match owner {
            SpPrOwner::ChartSpace => self.model.chart_sp_pr = style,
            SpPrOwner::PlotArea => self.model.plot_sp_pr = style,
            SpPrOwner::Title => {
                if let Some(t) = self.cur_title.as_mut() {
                    t.sp_pr = style;
                }
            }
            SpPrOwner::Legend => {
                if let Some(l) = self.cur_legend.as_mut() {
                    l.sp_pr = style;
                }
            }
            SpPrOwner::DataTable => {
                if let Some(dt) = self.cur_dtable.as_mut() {
                    dt.sp_pr = style;
                }
            }
            SpPrOwner::Series => {
                if let Some(s) = self.cur_ser.as_mut() {
                    s.sp_pr = style;
                }
            }
            SpPrOwner::DataPoint => {
                if let Some(d) = self.cur_dpt.as_mut() {
                    d.sp_pr = style;
                }
            }
            SpPrOwner::Marker => {
                if let Some(m) = self.cur_marker.as_mut() {
                    m.sp_pr = style;
                }
            }
            SpPrOwner::DataLabels => {
                if let Some(d) = self.cur_dlbls.as_mut() {
                    d.sp_pr = style;
                }
            }
            SpPrOwner::DataLabelOverride => {
                if let Some(d) = self.cur_dlbl.as_mut() {
                    d.config.sp_pr = style;
                }
            }
            SpPrOwner::Trendline => {
                if let Some(tl) = self.cur_trendline.as_mut() {
                    tl.sp_pr = style;
                }
            }
            SpPrOwner::ErrorBar => {
                if let Some(eb) = self.cur_err_bars.as_mut() {
                    eb.sp_pr = style;
                }
            }
            SpPrOwner::Axis => {
                if let Some(ax) = self.cur_axis.as_mut() {
                    ax.sp_pr = style;
                }
            }
            SpPrOwner::MajorGridlines => {
                if let Some(ax) = self.cur_axis.as_mut() {
                    ax.major_gridlines = Some(style);
                }
            }
            SpPrOwner::MinorGridlines => {
                if let Some(ax) = self.cur_axis.as_mut() {
                    ax.minor_gridlines = Some(style);
                }
            }
            SpPrOwner::DropLines => {
                if let Some(p) = self.cur_plot.as_mut() {
                    p.drop_lines = Some(style);
                }
            }
            SpPrOwner::HiLowLines => {
                if let Some(p) = self.cur_plot.as_mut() {
                    p.hi_low_lines = Some(style);
                }
            }
            SpPrOwner::UpBars => {
                if let Some(p) = self.cur_plot.as_mut() {
                    p.up_down_bars
                        .get_or_insert_with(UpDownBarsSpec::default)
                        .up_bars = style;
                }
            }
            SpPrOwner::DownBars => {
                if let Some(p) = self.cur_plot.as_mut() {
                    p.up_down_bars
                        .get_or_insert_with(UpDownBarsSpec::default)
                        .down_bars = style;
                }
            }
            SpPrOwner::SerLines => {
                if let Some(p) = self.cur_plot.as_mut() {
                    p.ser_lines_style = style;
                }
            }
            SpPrOwner::Ignore => {}
        }
    }

    fn on_text(&mut self, txt: &str) {
        if self.capture_text {
            self.text_buf.push_str(txt);
        }
    }

    fn on_end(&mut self, name: &str) {
        if self.in_ext_lst {
            if name == "extLst" {
                self.in_ext_lst = false;
            }
            self.path.pop();
            return;
        }

        if self.sp_builder.is_some() {
            self.handle_sp_pr_end(name);
            self.path.pop();
            return;
        }

        match name {
            "srgbClr" | "schemeClr" | "sysClr" => {
                if let Some(c) = self.title_text_color.take()
                    && let Some(t) = self.cur_title.as_mut()
                {
                    t.color = Some(c);
                }
                if let Some(c) = self.dlbl_text_color.take()
                    && let Some(cfg) = self.active_dlbl_cfg_mut()
                {
                    cfg.text_color = Some(c);
                }
                if let Some(c) = self.legend_entry_color.take()
                    && let Some(le) = self.cur_legend_entry.as_mut()
                {
                    le.text_color = Some(c);
                }
            }
            "formatCode" => {
                if self.in_format_code {
                    let code = self.text_buf.trim().to_string();
                    if !code.is_empty() {
                        self.cur_num_fmt_cache = Some(code);
                    }
                    self.in_format_code = false;
                    self.capture_text = false;
                    self.text_buf.clear();
                }
            }
            "separator" => {
                if self.in_separator {
                    let sep = std::mem::take(&mut self.text_buf);
                    if let Some(cfg) = self.active_dlbl_cfg_mut() {
                        cfg.separator = Some(sep);
                    }
                    self.in_separator = false;
                    self.capture_text = false;
                }
            }
            "name" if self.in_trendline_name => {
                let s = self.text_buf.trim().to_string();
                if !s.is_empty()
                    && let Some(tl) = self.cur_trendline.as_mut()
                {
                    tl.name = Some(s);
                }
                self.in_trendline_name = false;
                self.capture_text = false;
                self.text_buf.clear();
            }
            "v" if self.capture_text => {
                let txt = self.text_buf.trim().to_string();
                self.capture_text = false;
                self.text_buf.clear();

                if self.in_ser_tx {
                    if !txt.is_empty()
                        && let Some(s) = self.cur_ser.as_mut()
                    {
                        s.name = txt;
                    }
                } else {
                    self.push_point_value(txt);
                }
            }
            "t" if self.capture_text => {
                let txt = std::mem::take(&mut self.text_buf);
                self.capture_text = false;
                match self.active_text_target() {
                    TextTarget::ChartTitle | TextTarget::AxisTitle => {
                        if let Some(t) = self.cur_title.as_mut() {
                            t.text.push_str(&txt);
                        }
                    }
                    TextTarget::DispUnitLabel => {
                        if let Some(ax) = self.cur_axis.as_mut() {
                            ax.disp_unit_label
                                .get_or_insert_with(String::new)
                                .push_str(&txt);
                        }
                    }
                    TextTarget::SeriesName => {
                        if let Some(s) = self.cur_ser.as_mut() {
                            if s.name.starts_with("Series ") && !txt.trim().is_empty() {
                                s.name = txt;
                            } else {
                                s.name.push_str(&txt);
                            }
                        }
                    }
                    TextTarget::DataLabelCustomText => {
                        if let Some(dl) = self.cur_dlbl.as_mut() {
                            dl.custom_text
                                .get_or_insert_with(String::new)
                                .push_str(&txt);
                        }
                    }
                    TextTarget::None => {}
                }
            }
            "pt" => {
                self.cur_pt_idx = None;
            }
            "tx" => {
                self.in_ser_tx = false;
            }
            "cat" => {
                self.val_target = ValListTarget::None;
                // Populate flat categories from innermost multi-level row if flat categories empty
                if let Some(s) = self.cur_ser.as_mut()
                    && s.categories.is_empty()
                    && let Some(innermost) = s.multi_level_categories.first()
                {
                    s.categories = innermost.clone();
                }
            }
            "val" if self.val_target == ValListTarget::Val => {
                if let Some(fmt) = self.cur_num_fmt_cache.take()
                    && let Some(s) = self.cur_ser.as_mut()
                {
                    s.val_num_fmt = Some(fmt);
                }
                self.val_target = ValListTarget::None;
            }
            "xVal" if self.val_target == ValListTarget::XVal => {
                self.val_target = ValListTarget::None;
            }
            "yVal" if self.val_target == ValListTarget::YVal => {
                if let Some(fmt) = self.cur_num_fmt_cache.take()
                    && let Some(s) = self.cur_ser.as_mut()
                {
                    s.val_num_fmt = Some(fmt);
                }
                self.val_target = ValListTarget::None;
            }
            "bubbleSize" if self.val_target == ValListTarget::BubbleSize => {
                self.val_target = ValListTarget::None;
            }
            "plus" if self.val_target == ValListTarget::ErrPlus => {
                self.val_target = ValListTarget::None;
            }
            "minus" if self.val_target == ValListTarget::ErrMinus => {
                self.val_target = ValListTarget::None;
            }
            "custSplit" => {
                self.in_cust_split = false;
            }
            "marker" => {
                if let Some(m) = self.cur_marker.take() {
                    if let Some(dpt) = self.cur_dpt.as_mut() {
                        dpt.marker = Some(m);
                    } else if let Some(s) = self.cur_ser.as_mut() {
                        s.marker = Some(m);
                    }
                }
            }
            "dPt" => {
                if let Some(dpt) = self.cur_dpt.take()
                    && let Some(s) = self.cur_ser.as_mut()
                {
                    s.data_points.push(dpt);
                }
            }
            "dLbl" => {
                self.in_dlbl_override = false;
                if let Some(dl) = self.cur_dlbl.take()
                    && let Some(s) = self.cur_ser.as_mut()
                {
                    s.d_lbl_overrides.push(dl);
                }
            }
            "dLbls" => {
                if let Some(cfg) = self.cur_dlbls.take() {
                    if self.in_ser_dlbls {
                        if let Some(s) = self.cur_ser.as_mut() {
                            s.d_lbls = Some(cfg);
                        }
                        self.in_ser_dlbls = false;
                    } else if self.in_plot_dlbls {
                        if let Some(p) = self.cur_plot.as_mut() {
                            p.d_lbls = cfg;
                        }
                        self.in_plot_dlbls = false;
                    }
                }
            }
            "trendline" => {
                if let Some(tl) = self.cur_trendline.take()
                    && let Some(s) = self.cur_ser.as_mut()
                {
                    s.trendlines.push(tl);
                }
            }
            "errBars" => {
                if let Some(eb) = self.cur_err_bars.take()
                    && let Some(s) = self.cur_ser.as_mut()
                {
                    s.err_bars.push(eb);
                }
            }
            "ser" => {
                if let Some(s) = self.cur_ser.take()
                    && let Some(p) = self.cur_plot.as_mut()
                {
                    p.series.push(s);
                }
            }
            "barChart" | "bar3DChart" | "lineChart" | "line3DChart" | "areaChart"
            | "area3DChart" | "pieChart" | "pie3DChart" | "doughnutChart" | "ofPieChart"
            | "scatterChart" | "bubbleChart" | "radarChart" | "stockChart" | "surfaceChart"
            | "surface3DChart" => {
                if let Some(p) = self.cur_plot.take() {
                    self.model.plots.push(p);
                }
            }
            "dispUnitsLbl" => {
                self.in_disp_units_lbl = false;
            }
            "title" => {
                if let Some(t) = self.cur_title.take() {
                    if self.in_axis_title {
                        if let Some(ax) = self.cur_axis.as_mut() {
                            ax.title = Some(t);
                        }
                        self.in_axis_title = false;
                    } else if self.in_chart_title {
                        self.model.title = Some(t);
                        self.in_chart_title = false;
                    }
                }
            }
            "catAx" | "valAx" | "dateAx" | "serAx" => {
                if let Some(ax) = self.cur_axis.take() {
                    self.model.axes.push(ax);
                }
            }
            "legendEntry" => {
                if let Some(le) = self.cur_legend_entry.take()
                    && let Some(l) = self.cur_legend.as_mut()
                {
                    l.entries.push(le);
                }
            }
            "legend" => {
                if let Some(l) = self.cur_legend.take() {
                    self.model.legend = Some(l);
                }
            }
            "dTable" => {
                if let Some(dt) = self.cur_dtable.take() {
                    self.model.data_table = Some(dt);
                }
            }
            _ => {}
        }

        self.path.pop();
    }

    fn start_plot(&mut self, family: ChartFamily) {
        let mut p = PlotSpec {
            family,
            vary_colors: family.is_pie_like(),
            ..PlotSpec::default()
        };
        if matches!(family, ChartFamily::Line | ChartFamily::Line3D) {
            p.show_markers = true;
        }
        self.cur_plot = Some(p);
    }

    fn start_axis(&mut self, kind: AxisKind) {
        self.cur_axis = Some(AxisSpec {
            kind,
            pos: match kind {
                AxisKind::Val => AxisPos::Left,
                _ => AxisPos::Bottom,
            },
            ..AxisSpec::default()
        });
    }

    fn active_dlbl_cfg_mut(&mut self) -> Option<&mut DataLabelConfig> {
        if let Some(dl) = self.cur_dlbl.as_mut() {
            Some(&mut dl.config)
        } else {
            self.cur_dlbls.as_mut()
        }
    }

    fn active_text_target(&self) -> TextTarget {
        if self.in_disp_units_lbl {
            TextTarget::DispUnitLabel
        } else if self.in_axis_title {
            TextTarget::AxisTitle
        } else if self.in_chart_title {
            TextTarget::ChartTitle
        } else if self.in_dlbl_override && self.has_ancestor("tx") {
            TextTarget::DataLabelCustomText
        } else if self.in_ser_tx {
            TextTarget::SeriesName
        } else {
            TextTarget::None
        }
    }

    fn push_point_value(&mut self, txt: String) {
        let idx = self.cur_pt_idx;
        match self.val_target {
            ValListTarget::Cat => {
                if let Some(ser) = self.cur_ser.as_mut() {
                    set_vec_str(&mut ser.categories, idx, txt);
                }
            }
            ValListTarget::MultiLvlCat => {
                if let Some(ser) = self.cur_ser.as_mut()
                    && let Some(row) = ser.multi_level_categories.get_mut(self.cur_lvl_idx)
                {
                    set_vec_str(row, idx, txt);
                }
            }
            ValListTarget::Val | ValListTarget::YVal => {
                let parsed = parse_opt_f64(&txt);
                if let Some(ser) = self.cur_ser.as_mut() {
                    set_vec_opt_f64(&mut ser.values, idx, parsed);
                }
            }
            ValListTarget::XVal => {
                let parsed = parse_opt_f64(&txt);
                if let Some(ser) = self.cur_ser.as_mut() {
                    set_vec_opt_f64(&mut ser.x_values, idx, parsed);
                }
            }
            ValListTarget::BubbleSize => {
                let parsed = parse_opt_f64(&txt);
                if let Some(ser) = self.cur_ser.as_mut() {
                    set_vec_opt_f64(&mut ser.bubble_sizes, idx, parsed);
                }
            }
            ValListTarget::ErrPlus => {
                if let Some(v) = parse_opt_f64(&txt)
                    && let Some(eb) = self.cur_err_bars.as_mut()
                {
                    set_vec_f64(&mut eb.plus, idx, v);
                }
            }
            ValListTarget::ErrMinus => {
                if let Some(v) = parse_opt_f64(&txt)
                    && let Some(eb) = self.cur_err_bars.as_mut()
                {
                    set_vec_f64(&mut eb.minus, idx, v);
                }
            }
            ValListTarget::None => {}
        }
    }

    fn finish(mut self) -> ChartModel {
        self.model.legend_absent = !self.saw_legend;
        // Sort series inside each plot by `order` to match OOXML rendering order
        for plot in &mut self.model.plots {
            if plot.series.len() > 1 {
                let has_distinct_orders = plot
                    .series
                    .iter()
                    .enumerate()
                    .any(|(i, s)| s.order as usize != i);
                if has_distinct_orders {
                    plot.series.sort_by_key(|s| s.order);
                }
            }
        }
        self.model
    }
}

fn set_vec_str(vec: &mut Vec<String>, idx: Option<usize>, val: String) {
    if let Some(i) = idx {
        if i >= MAX_POINT_INDEX {
            return;
        }
        if vec.len() <= i {
            vec.resize(i + 1, String::new());
        }
        vec[i] = val;
    } else if vec.len() < MAX_POINT_INDEX {
        vec.push(val);
    }
}

fn set_vec_opt_f64(vec: &mut Vec<Option<f64>>, idx: Option<usize>, val: Option<f64>) {
    if let Some(i) = idx {
        if i >= MAX_POINT_INDEX {
            return;
        }
        if vec.len() <= i {
            vec.resize(i + 1, None);
        }
        vec[i] = val;
    } else if vec.len() < MAX_POINT_INDEX {
        vec.push(val);
    }
}

fn set_vec_f64(vec: &mut Vec<f64>, idx: Option<usize>, val: f64) {
    if let Some(i) = idx {
        if i >= MAX_POINT_INDEX {
            return;
        }
        if vec.len() <= i {
            vec.resize(i + 1, 0.0);
        }
        vec[i] = val;
    } else if vec.len() < MAX_POINT_INDEX {
        vec.push(val);
    }
}

fn parse_opt_f64(s: &str) -> Option<f64> {
    let v = s.trim().parse::<f64>().ok()?;
    if v.is_finite() { Some(v) } else { None }
}

fn parse_f64_attr(e: &BytesStart<'_>) -> Option<f64> {
    let s = attr_str(e, "val")?;
    parse_opt_f64(&s)
}

fn parse_bool_attr(e: &BytesStart<'_>, default_if_omitted: bool) -> bool {
    match attr_str(e, "val") {
        Some(v) => v == "1" || v.eq_ignore_ascii_case("true"),
        None => default_if_omitted,
    }
}

fn parse_color_node(name: &str, e: &BytesStart<'_>) -> Option<ColorSpec> {
    match name {
        "srgbClr" => {
            let hex = attr_str(e, "val")?;
            let c = ColorRef::from_hex(&hex)?;
            Some(ColorSpec::srgb(c))
        }
        "schemeClr" => {
            let val = attr_str(e, "val")?;
            Some(ColorSpec::scheme(val))
        }
        "sysClr" => {
            let val = attr_str(e, "val").unwrap_or_else(|| "windowText".to_string());
            let last_clr = attr_str(e, "lastClr").and_then(|h| ColorRef::from_hex(&h));
            Some(ColorSpec {
                source: ColorSource::System { val, last_clr },
                transforms: Vec::new(),
            })
        }
        _ => None,
    }
}

fn parse_color_transform(name: &str, e: &BytesStart<'_>) -> Option<ColorTransform> {
    let raw = attr_str(e, "val")?.parse::<f64>().ok()?;
    if !raw.is_finite() {
        return None;
    }
    let frac = raw / 100_000.0;
    match name {
        "lumMod" => Some(ColorTransform::LumMod(frac)),
        "lumOff" => Some(ColorTransform::LumOff(frac)),
        "tint" => Some(ColorTransform::Tint(frac)),
        "shade" => Some(ColorTransform::Shade(frac)),
        "satMod" => Some(ColorTransform::SatMod(frac)),
        "satOff" => Some(ColorTransform::SatOff(frac)),
        "alpha" => Some(ColorTransform::Alpha(frac)),
        _ => None,
    }
}

fn parse_dash_style(val: &str) -> BorderLineKind {
    match val {
        "solid" => BorderLineKind::Solid,
        "dot" | "sysDot" => BorderLineKind::Dot,
        "dash" | "sysDash" => BorderLineKind::Dash,
        "lgDash" => BorderLineKind::LongDash,
        "dashDot" | "sysDashDot" | "lgDashDot" => BorderLineKind::DashDot,
        "sysDashDotDot" | "lgDashDotDot" => BorderLineKind::DashDotDot,
        _ => BorderLineKind::Solid,
    }
}

fn parse_marker_symbol(val: &str) -> MarkerSymbol {
    match val {
        "circle" => MarkerSymbol::Circle,
        "dash" => MarkerSymbol::Dash,
        "diamond" => MarkerSymbol::Diamond,
        "dot" => MarkerSymbol::Dot,
        "none" => MarkerSymbol::None,
        "picture" => MarkerSymbol::Picture,
        "plus" => MarkerSymbol::Plus,
        "square" => MarkerSymbol::Square,
        "star" => MarkerSymbol::Star,
        "triangle" => MarkerSymbol::Triangle,
        "x" => MarkerSymbol::X,
        _ => MarkerSymbol::Auto,
    }
}

fn parse_tick_mark(val: &str) -> TickMark {
    match val {
        "in" => TickMark::In,
        "cross" => TickMark::Cross,
        "none" => TickMark::None,
        _ => TickMark::Out,
    }
}
