//! OOXML DrawingML (`<c:chartSpace>`) & Legacy OLE (`VtChart 6` / `VtDataGrid`)
//! chart engine — modular parser, theme resolver, axis/numFmt engine, trendline & error-bar
//! analytics, layout solver, vector `PaintOp`/SVG renderer, and lossless XML byte-span patcher.

pub mod axis;
pub mod layout;
pub mod ole;
pub mod parser;
pub mod patch;
pub mod pro;
pub mod render;
pub mod render_pro;
pub mod theme;
pub mod trendline;
pub mod types;

use crate::error::Result;
use crate::model::ChartObject;
use crate::paint::PaintOp;

// Preserve ALL existing public types & functions for 100% backward compatibility.
pub use types::{
    AxisKind, AxisPos, AxisSpec, BarShape3D, BubbleSizeRepresents, ChartFamily, ChartGrouping,
    ChartModel, ColorSource, ColorSpec, ColorTransform, CrossBetween, Crosses, DataLabelConfig,
    DataLabelOverride, DataLabelPos, DataPointStyle, DataTableSpec, DispBlanksAs, DispUnitBuiltIn,
    ErrorBarDir, ErrorBarSpec, ErrorBarType, ErrorBarValType, ExtendedChart, ExtendedChartKind,
    ExtendedChartSeries, FillStyle, LegendEntryOverride, LegendPos, LegendSpec, LineStyle,
    MarkerStyle, MarkerSymbol, OfPieType, PlotSpec, RadarStyle, ScatterStyle, SeriesSpec,
    ShapeStyle, SplitType, TickLabelPos, TickMark, TitleSpec, TrendlineKind, TrendlineSpec,
    UpDownBarsSpec, View3D,
};

pub use axis::{
    AxisScale, format_excel_number, format_excel_number_with_epoch, format_general, nice_step,
    solve_axis_scale,
};
pub use layout::{ChartLayout, LayoutRect, LegendLayout, compute_chart_layout};
pub use ole::{
    OleChartExtraction, OleChartIr, OleChartIrSeries, OleChartLayout, OleChartProbe, SeriesAxis,
    SeriesAxisEvidence, extract_chart_from_ole, model_to_ole_ir, parse_legacy_vt_chart_contents,
    probe_legacy_contents,
};
pub use parser::parse_chart_model;
pub use patch::{
    ByteSpan, ChartXmlPatch, ChartXmlSpans, PointValueSpan, SeriesXmlSpans, patch_chart_xml_values,
    scan_chart_xml_spans,
};
pub use render::{
    catmull_rom_to_bezier_path, paint_ops_to_svg, render_chart_model,
    render_chart_to_paint_commands, render_chart_to_svg,
};
pub use theme::{
    ChartTheme, apply_color_transforms, blend_over, hsl_to_rgb, rgb_to_hsl, shade_color, tint_color,
};
pub use trendline::{FittedTrendline, compute_error_bars, fit_trendline};

/// Parse an OOXML DrawingML chart XML (`<c:chartSpace>`) into an [`ExtendedChart`].
pub fn parse_ooxml_chart_extended(xml: &str) -> Result<ExtendedChart> {
    let model = parse_chart_model(xml)?;
    Ok(model.to_extended_chart())
}

/// Parse an OOXML DrawingML chart XML (`<c:chartSpace>`) into a core IR [`ChartObject`].
pub fn parse_ooxml_chart(xml: &str) -> Result<ChartObject> {
    Ok(parse_ooxml_chart_extended(xml)?.to_chart_object())
}

/// Parse an OOXML DrawingML chart XML directly and render full extended vector [`PaintOp`]s.
pub fn parse_and_render_ooxml_chart(
    xml: &str,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
) -> Result<Vec<PaintOp>> {
    let model = parse_chart_model(xml)?;
    Ok(render_chart_model(&model, x, y, width, height))
}

/// Render a core [`ChartObject`] into vector [`PaintOp`]s inside `(x, y, width, height)`.
pub fn render_chart_ops(
    chart: &ChartObject,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
) -> Vec<PaintOp> {
    let ext = ExtendedChart::from_chart_object(chart);
    render_extended_chart_ops(&ext, x, y, width, height)
}

/// Render an [`ExtendedChart`] into vector [`PaintOp`]s inside `(x, y, width, height)`.
pub fn render_extended_chart_ops(
    chart: &ExtendedChart,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
) -> Vec<PaintOp> {
    let model = chart.to_chart_model();
    render_chart_model(&model, x, y, width, height)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::units::ColorRef;

    // ------------------------------------------------------------------------
    // Backward-compatibility baseline tests (exact existing assertions)
    // ------------------------------------------------------------------------

    #[test]
    fn stacked_and_percent_stacked_column_and_bar_with_negatives_labels_and_axes() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
  <c:chart>
    <c:title><c:tx><c:rich><a:p><a:r><a:t>손익 분석</a:t></a:r></a:p></c:rich></c:tx></c:title>
    <c:plotArea>
      <c:barChart>
        <c:barDir val="col"/>
        <c:grouping val="stacked"/>
        <c:dLbls><c:showVal val="1"/></c:dLbls>
        <c:ser>
          <c:tx><c:v>수익</c:v></c:tx>
          <c:spPr><a:solidFill><a:srgbClr val="1D4ED8"/></a:solidFill></c:spPr>
          <c:cat><c:strRef><c:strCache><c:pt idx="0"><c:v>Q1</c:v></c:pt><c:pt idx="1"><c:v>Q2</c:v></c:pt></c:strCache></c:strRef></c:cat>
          <c:val><c:numRef><c:numCache><c:pt idx="0"><c:v>100</c:v></c:pt><c:pt idx="1"><c:v>150</c:v></c:pt></c:numCache></c:numRef></c:val>
        </c:ser>
        <c:ser>
          <c:tx><c:v>손실</c:v></c:tx>
          <c:val><c:numRef><c:numCache><c:pt idx="0"><c:v>-40</c:v></c:pt><c:pt idx="1"><c:v>30</c:v></c:pt></c:numCache></c:numRef></c:val>
        </c:ser>
      </c:barChart>
      <c:catAx><c:title><c:tx><c:rich><a:p><a:r><a:t>분기</a:t></a:r></a:p></c:rich></c:tx></c:title></c:catAx>
      <c:valAx><c:title><c:tx><c:rich><a:p><a:r><a:t>억원</a:t></a:r></a:p></c:rich></c:tx></c:title></c:valAx>
    </c:plotArea>
    <c:legend/>
  </c:chart>
</c:chartSpace>"#;
        let ext = parse_ooxml_chart_extended(xml).unwrap();
        assert_eq!(ext.title, "손익 분석");
        assert_eq!(ext.kind, ExtendedChartKind::Column);
        assert_eq!(ext.grouping, ChartGrouping::Stacked);
        assert!(ext.show_val);
        assert_eq!(ext.cat_axis_title, "분기");
        assert_eq!(ext.val_axis_title, "억원");
        assert_eq!(ext.series[0].color, Some(ColorRef::rgb(0x1D, 0x4E, 0xD8)));

        let ops = render_extended_chart_ops(&ext, 0.0, 0.0, 360.0, 220.0);
        assert!(ops.iter().any(|op| matches!(op, PaintOp::TextRun { text, .. } | PaintOp::RotatedTextRun { text, .. } if text == "분기")));
        assert!(ops.iter().any(|op| matches!(op, PaintOp::TextRun { text, .. } | PaintOp::RotatedTextRun { text, .. } if text == "억원")));
        assert!(
            ops.iter()
                .any(|op| matches!(op, PaintOp::TextRun { text, .. } if text == "-40"))
        );

        let mut bar_pct = ext;
        bar_pct.kind = ExtendedChartKind::Bar;
        bar_pct.grouping = ChartGrouping::PercentStacked;
        let bar_ops = render_extended_chart_ops(&bar_pct, 0.0, 0.0, 360.0, 220.0);
        assert!(
            bar_ops
                .iter()
                .any(|op| matches!(op, PaintOp::TextRun { text, .. } if text.ends_with('%')))
        );
    }

    #[test]
    fn area_scatter_and_doughnut_charts_parse_and_render() {
        let area_xml = r#"<c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
  <c:chart><c:plotArea><c:areaChart><c:grouping val="stacked"/>
    <c:ser><c:tx><c:v>A</c:v></c:tx><c:cat><c:strRef><c:strCache><c:pt idx="0"><c:v>1월</c:v></c:pt><c:pt idx="1"><c:v>2월</c:v></c:pt></c:strCache></c:strRef></c:cat><c:val><c:numRef><c:numCache><c:pt idx="0"><c:v>20</c:v></c:pt><c:pt idx="1"><c:v>45</c:v></c:pt></c:numCache></c:numRef></c:val></c:ser>
    <c:ser><c:tx><c:v>B</c:v></c:tx><c:val><c:numRef><c:numCache><c:pt idx="0"><c:v>15</c:v></c:pt><c:pt idx="1"><c:v>25</c:v></c:pt></c:numCache></c:numRef></c:val></c:ser>
  </c:areaChart></c:plotArea></c:chart>
</c:chartSpace>"#;
        let area = parse_ooxml_chart_extended(area_xml).unwrap();
        assert_eq!(area.kind, ExtendedChartKind::Area);
        assert_eq!(area.grouping, ChartGrouping::Stacked);
        let area_ops = render_extended_chart_ops(&area, 0.0, 0.0, 300.0, 180.0);
        assert!(
            area_ops
                .iter()
                .filter(|op| matches!(op, PaintOp::FillPath { .. }))
                .count()
                >= 2
        );

        let scatter_xml = r#"<c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
  <c:chart><c:plotArea><c:scatterChart><c:scatterStyle val="lineMarker"/><c:dLbls><c:showVal val="1"/></c:dLbls>
    <c:ser><c:tx><c:v>실험</c:v></c:tx>
      <c:xVal><c:numRef><c:numCache><c:pt idx="0"><c:v>-2</c:v></c:pt><c:pt idx="1"><c:v>4</c:v></c:pt><c:pt idx="2"><c:v>8</c:v></c:pt></c:numCache></c:numRef></c:xVal>
      <c:yVal><c:numRef><c:numCache><c:pt idx="0"><c:v>-5</c:v></c:pt><c:pt idx="1"><c:v>10</c:v></c:pt><c:pt idx="2"><c:v>22</c:v></c:pt></c:numCache></c:numRef></c:yVal>
    </c:ser>
  </c:scatterChart></c:plotArea></c:chart>
</c:chartSpace>"#;
        let scatter = parse_ooxml_chart_extended(scatter_xml).unwrap();
        assert_eq!(scatter.kind, ExtendedChartKind::Scatter);
        assert!(scatter.scatter_connect_lines);
        assert_eq!(scatter.series[0].x_values, vec![-2.0, 4.0, 8.0]);
        assert_eq!(scatter.series[0].values, vec![-5.0, 10.0, 22.0]);
        let scatter_ops = render_extended_chart_ops(&scatter, 0.0, 0.0, 300.0, 200.0);
        assert_eq!(
            scatter_ops
                .iter()
                .filter(|op| matches!(op, PaintOp::DrawEllipse { .. }))
                .count(),
            3
        );

        let donut_xml = r#"<c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
  <c:chart><c:plotArea><c:doughnutChart><c:holeSize val="60"/><c:dLbls><c:showVal val="1"/></c:dLbls>
    <c:ser><c:tx><c:v>비중</c:v></c:tx>
      <c:cat><c:strRef><c:strCache><c:pt idx="0"><c:v>국내</c:v></c:pt><c:pt idx="1"><c:v>해외</c:v></c:pt></c:strCache></c:strRef></c:cat>
      <c:val><c:numRef><c:numCache><c:pt idx="0"><c:v>65</c:v></c:pt><c:pt idx="1"><c:v>35</c:v></c:pt></c:numCache></c:numRef></c:val>
    </c:ser>
  </c:doughnutChart></c:plotArea></c:chart>
</c:chartSpace>"#;
        let donut = parse_ooxml_chart_extended(donut_xml).unwrap();
        assert_eq!(donut.kind, ExtendedChartKind::Doughnut);
        assert_eq!(donut.hole_size_percent, 60);
        let donut_ops = render_extended_chart_ops(&donut, 0.0, 0.0, 280.0, 200.0);
        assert_eq!(
            donut_ops
                .iter()
                .filter(|op| matches!(op, PaintOp::FillPath { .. }))
                .count(),
            2
        );
        assert!(
            donut_ops
                .iter()
                .any(|op| matches!(op, PaintOp::DrawEllipse { .. }))
        );
    }

    #[test]
    fn multi_series_legend_wraps_cleanly_within_chart_width() {
        let mut chart = ExtendedChart {
            title: "Multi-Series".to_string(),
            kind: ExtendedChartKind::Column,
            categories: vec!["A".into(), "B".into()],
            show_legend: true,
            ..ExtendedChart::default()
        };
        for i in 0..8 {
            chart.series.push(ExtendedChartSeries {
                name: format!("시리즈 항목 {i}"),
                x_values: Vec::new(),
                values: vec![10.0 + i as f64, 20.0 + i as f64],
                color: None,
            });
        }
        let ops = render_extended_chart_ops(&chart, 0.0, 0.0, 220.0, 200.0);
        for op in &ops {
            if let PaintOp::FillRect { x, width, .. } = op {
                assert!(
                    x + width <= 220.5,
                    "FillRect overflowed chart bounds: x={x}, w={width}"
                );
            }
        }
    }

    // ------------------------------------------------------------------------
    // Deep Wave 6A Tests: All 14+ Chart Families
    // ------------------------------------------------------------------------

    #[test]
    fn all_14_plus_chart_families_parse_and_render_cleanly() {
        let cases: &[(&str, ChartFamily, &str)] = &[
            (
                "bar3D_col",
                ChartFamily::Column3D,
                r#"<c:bar3DChart><c:barDir val="col"/><c:grouping val="clustered"/><c:shape val="box"/>
                   <c:ser><c:tx><c:v>S1</c:v></c:tx><c:cat><c:strLit><c:pt idx="0"><c:v>A</c:v></c:pt><c:pt idx="1"><c:v>B</c:v></c:pt></c:strLit></c:cat>
                   <c:val><c:numLit><c:pt idx="0"><c:v>10</c:v></c:pt><c:pt idx="1"><c:v>25</c:v></c:pt></c:numLit></c:val></c:ser></c:bar3DChart>"#,
            ),
            (
                "bar3D_bar",
                ChartFamily::Bar3D,
                r#"<c:bar3DChart><c:barDir val="bar"/><c:grouping val="stacked"/><c:shape val="cylinder"/>
                   <c:ser><c:tx><c:v>S1</c:v></c:tx><c:cat><c:strLit><c:pt idx="0"><c:v>A</c:v></c:pt><c:pt idx="1"><c:v>B</c:v></c:pt></c:strLit></c:cat>
                   <c:val><c:numLit><c:pt idx="0"><c:v>12</c:v></c:pt><c:pt idx="1"><c:v>18</c:v></c:pt></c:numLit></c:val></c:ser></c:bar3DChart>"#,
            ),
            (
                "line_smooth_markers",
                ChartFamily::Line,
                r#"<c:lineChart><c:grouping val="standard"/><c:marker val="1"/><c:dropLines/><c:hiLowLines/>
                   <c:ser><c:tx><c:v>Smooth</c:v></c:tx><c:marker><c:symbol val="diamond"/><c:size val="7"/></c:marker><c:smooth val="1"/>
                   <c:cat><c:strLit><c:pt idx="0"><c:v>1</c:v></c:pt><c:pt idx="1"><c:v>2</c:v></c:pt><c:pt idx="2"><c:v>3</c:v></c:pt></c:strLit></c:cat>
                   <c:val><c:numLit><c:pt idx="0"><c:v>5</c:v></c:pt><c:pt idx="1"><c:v>15</c:v></c:pt><c:pt idx="2"><c:v>9</c:v></c:pt></c:numLit></c:val></c:ser></c:lineChart>"#,
            ),
            (
                "line3D",
                ChartFamily::Line3D,
                r#"<c:line3DChart><c:grouping val="standard"/>
                   <c:ser><c:tx><c:v>L3D</c:v></c:tx><c:val><c:numLit><c:pt idx="0"><c:v>4</c:v></c:pt><c:pt idx="1"><c:v>9</c:v></c:pt></c:numLit></c:val></c:ser></c:line3DChart>"#,
            ),
            (
                "area3D",
                ChartFamily::Area3D,
                r#"<c:area3DChart><c:grouping val="stacked"/>
                   <c:ser><c:tx><c:v>A3D</c:v></c:tx><c:val><c:numLit><c:pt idx="0"><c:v>7</c:v></c:pt><c:pt idx="1"><c:v>11</c:v></c:pt></c:numLit></c:val></c:ser></c:area3DChart>"#,
            ),
            (
                "pie3D_exploded",
                ChartFamily::Pie3D,
                r#"<c:pie3DChart><c:varyColors val="1"/><c:firstSliceAng val="45"/>
                   <c:ser><c:tx><c:v>Share</c:v></c:tx><c:dPt><c:idx val="1"/><c:explosion val="20"/></c:dPt>
                   <c:cat><c:strLit><c:pt idx="0"><c:v>X</c:v></c:pt><c:pt idx="1"><c:v>Y</c:v></c:pt><c:pt idx="2"><c:v>Z</c:v></c:pt></c:strLit></c:cat>
                   <c:val><c:numLit><c:pt idx="0"><c:v>40</c:v></c:pt><c:pt idx="1"><c:v>35</c:v></c:pt><c:pt idx="2"><c:v>25</c:v></c:pt></c:numLit></c:val></c:ser></c:pie3DChart>"#,
            ),
            (
                "ofPie_pie",
                ChartFamily::OfPie,
                r#"<c:ofPieChart><c:ofPieType val="pie"/><c:splitType val="pos"/><c:splitPos val="2"/><c:secondPieSize val="75"/><c:serLines/>
                   <c:ser><c:tx><c:v>Sales</c:v></c:tx>
                   <c:cat><c:strLit><c:pt idx="0"><c:v>A</c:v></c:pt><c:pt idx="1"><c:v>B</c:v></c:pt><c:pt idx="2"><c:v>C</c:v></c:pt><c:pt idx="3"><c:v>D</c:v></c:pt></c:strLit></c:cat>
                   <c:val><c:numLit><c:pt idx="0"><c:v>50</c:v></c:pt><c:pt idx="1"><c:v>30</c:v></c:pt><c:pt idx="2"><c:v>12</c:v></c:pt><c:pt idx="3"><c:v>8</c:v></c:pt></c:numLit></c:val></c:ser></c:ofPieChart>"#,
            ),
            (
                "ofPie_bar",
                ChartFamily::OfPie,
                r#"<c:ofPieChart><c:ofPieType val="bar"/><c:splitType val="percent"/><c:splitPos val="15"/><c:serLines/>
                   <c:ser><c:tx><c:v>Sales</c:v></c:tx>
                   <c:val><c:numLit><c:pt idx="0"><c:v>60</c:v></c:pt><c:pt idx="1"><c:v>25</c:v></c:pt><c:pt idx="2"><c:v>10</c:v></c:pt><c:pt idx="3"><c:v>5</c:v></c:pt></c:numLit></c:val></c:ser></c:ofPieChart>"#,
            ),
            (
                "bubble",
                ChartFamily::Bubble,
                r#"<c:bubbleChart><c:bubbleScale val="120"/><c:sizeRepresents val="area"/><c:showNegBubbles val="1"/>
                   <c:ser><c:tx><c:v>Bub</c:v></c:tx>
                   <c:xVal><c:numLit><c:pt idx="0"><c:v>1</c:v></c:pt><c:pt idx="1"><c:v>3</c:v></c:pt><c:pt idx="2"><c:v>5</c:v></c:pt></c:numLit></c:xVal>
                   <c:yVal><c:numLit><c:pt idx="0"><c:v>10</c:v></c:pt><c:pt idx="1"><c:v>20</c:v></c:pt><c:pt idx="2"><c:v>15</c:v></c:pt></c:numLit></c:yVal>
                   <c:bubbleSize><c:numLit><c:pt idx="0"><c:v>100</c:v></c:pt><c:pt idx="1"><c:v>400</c:v></c:pt><c:pt idx="2"><c:v>-50</c:v></c:pt></c:numLit></c:bubbleSize></c:ser></c:bubbleChart>"#,
            ),
            (
                "radar_filled",
                ChartFamily::Radar,
                r#"<c:radarChart><c:radarStyle val="filled"/>
                   <c:ser><c:tx><c:v>Stats</c:v></c:tx>
                   <c:cat><c:strLit><c:pt idx="0"><c:v>ATK</c:v></c:pt><c:pt idx="1"><c:v>DEF</c:v></c:pt><c:pt idx="2"><c:v>SPD</c:v></c:pt><c:pt idx="3"><c:v>HP</c:v></c:pt></c:strLit></c:cat>
                   <c:val><c:numLit><c:pt idx="0"><c:v>80</c:v></c:pt><c:pt idx="1"><c:v>65</c:v></c:pt><c:pt idx="2"><c:v>90</c:v></c:pt><c:pt idx="3"><c:v>70</c:v></c:pt></c:numLit></c:val></c:ser></c:radarChart>"#,
            ),
            (
                "stock_ohlc",
                ChartFamily::Stock,
                r#"<c:stockChart><c:hiLowLines/><c:upDownBars><c:gapWidth val="120"/><c:upBars/><c:downBars/></c:upDownBars>
                   <c:ser><c:tx><c:v>Open</c:v></c:tx><c:val><c:numLit><c:pt idx="0"><c:v>100</c:v></c:pt><c:pt idx="1"><c:v>110</c:v></c:pt></c:numLit></c:val></c:ser>
                   <c:ser><c:tx><c:v>High</c:v></c:tx><c:val><c:numLit><c:pt idx="0"><c:v>120</c:v></c:pt><c:pt idx="1"><c:v>115</c:v></c:pt></c:numLit></c:val></c:ser>
                   <c:ser><c:tx><c:v>Low</c:v></c:tx><c:val><c:numLit><c:pt idx="0"><c:v>95</c:v></c:pt><c:pt idx="1"><c:v>98</c:v></c:pt></c:numLit></c:val></c:ser>
                   <c:ser><c:tx><c:v>Close</c:v></c:tx><c:val><c:numLit><c:pt idx="0"><c:v>115</c:v></c:pt><c:pt idx="1"><c:v>102</c:v></c:pt></c:numLit></c:val></c:ser></c:stockChart>"#,
            ),
            (
                "surface_2d",
                ChartFamily::Surface,
                r#"<c:surfaceChart><c:wireframe val="0"/>
                   <c:ser><c:tx><c:v>R1</c:v></c:tx><c:val><c:numLit><c:pt idx="0"><c:v>1</c:v></c:pt><c:pt idx="1"><c:v>4</c:v></c:pt></c:numLit></c:val></c:ser>
                   <c:ser><c:tx><c:v>R2</c:v></c:tx><c:val><c:numLit><c:pt idx="0"><c:v>3</c:v></c:pt><c:pt idx="1"><c:v>9</c:v></c:pt></c:numLit></c:val></c:ser></c:surfaceChart>"#,
            ),
            (
                "surface_3d",
                ChartFamily::Surface3D,
                r#"<c:surface3DChart><c:wireframe val="0"/>
                   <c:ser><c:tx><c:v>R1</c:v></c:tx><c:val><c:numLit><c:pt idx="0"><c:v>1</c:v></c:pt><c:pt idx="1"><c:v>4</c:v></c:pt><c:pt idx="2"><c:v>2</c:v></c:pt></c:numLit></c:val></c:ser>
                   <c:ser><c:tx><c:v>R2</c:v></c:tx><c:val><c:numLit><c:pt idx="0"><c:v>3</c:v></c:pt><c:pt idx="1"><c:v>9</c:v></c:pt><c:pt idx="2"><c:v>6</c:v></c:pt></c:numLit></c:val></c:ser></c:surface3DChart>"#,
            ),
        ];

        for &(label, expected_family, plot_xml) in cases {
            let xml = format!(
                r#"<c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><c:chart><c:plotArea>{plot_xml}</c:plotArea><c:legend><c:legendPos val="r"/></c:legend></c:chart></c:chartSpace>"#
            );
            let model = parse_chart_model(&xml).unwrap_or_else(|e| panic!("{label}: {e}"));
            assert_eq!(
                model.primary_family(),
                expected_family,
                "family mismatch for {label}"
            );
            let ops = render_chart_to_paint_commands(&model, 0.0, 0.0, 360.0, 220.0);
            assert!(ops.len() > 4, "too few paint ops for {label}");
            let svg = render_chart_to_svg(&model, 360.0, 220.0);
            assert!(
                svg.starts_with("<svg ") && svg.ends_with("</svg>"),
                "bad svg for {label}"
            );
        }
    }

    #[test]
    fn combo_dual_axis_and_data_table_and_legend_positions() {
        let xml = r#"<c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
          <c:chart>
            <c:title><c:tx><c:rich><a:p><a:r><a:t>Revenue vs Margin</a:t></a:r></a:p></c:rich></c:tx></c:title>
            <c:plotArea>
              <c:barChart>
                <c:barDir val="col"/><c:grouping val="clustered"/>
                <c:ser><c:idx val="0"/><c:order val="0"/><c:tx><c:v>Revenue</c:v></c:tx>
                  <c:cat><c:strLit><c:pt idx="0"><c:v>Q1</c:v></c:pt><c:pt idx="1"><c:v>Q2</c:v></c:pt><c:pt idx="2"><c:v>Q3</c:v></c:pt></c:strLit></c:cat>
                  <c:val><c:numLit><c:pt idx="0"><c:v>1200</c:v></c:pt><c:pt idx="1"><c:v>1800</c:v></c:pt><c:pt idx="2"><c:v>2400</c:v></c:pt></c:numLit></c:val>
                </c:ser>
                <c:axId val="10"/><c:axId val="20"/>
              </c:barChart>
              <c:lineChart>
                <c:grouping val="standard"/>
                <c:ser><c:idx val="1"/><c:order val="1"/><c:tx><c:v>Margin %</c:v></c:tx>
                  <c:val><c:numLit><c:pt idx="0"><c:v>0.12</c:v></c:pt><c:pt idx="1"><c:v>0.18</c:v></c:pt><c:pt idx="2"><c:v>0.24</c:v></c:pt></c:numLit></c:val>
                </c:ser>
                <c:axId val="10"/><c:axId val="30"/>
              </c:lineChart>
              <c:catAx><c:axId val="10"/><c:axPos val="b"/><c:crossAx val="20"/></c:catAx>
              <c:valAx><c:axId val="20"/><c:axPos val="l"/><c:crossAx val="10"/><c:numFmt formatCode="$#,##0"/><c:majorGridlines/></c:valAx>
              <c:valAx><c:axId val="30"/><c:axPos val="r"/><c:crossAx val="10"/><c:numFmt formatCode="0.0%"/></c:valAx>
              <c:dTable><c:showHorzBorder val="1"/><c:showVertBorder val="1"/><c:showOutline val="1"/><c:showKeys val="1"/></c:dTable>
            </c:plotArea>
            <c:legend><c:legendPos val="t"/><c:overlay val="0"/></c:legend>
          </c:chart>
        </c:chartSpace>"#;

        let model = parse_chart_model(xml).unwrap();
        assert!(model.is_combo());
        assert_eq!(model.plots.len(), 2);
        assert!(model.data_table.is_some());
        assert!(!model.legend_absent);

        let theme = ChartTheme::for_model(&model);
        let layout = compute_chart_layout(&model, &theme, 0.0, 0.0, 480.0, 300.0);
        assert!(layout.primary_val_axis.is_some());
        assert!(layout.secondary_val_axis.is_some());
        assert!(layout.data_table_rect.is_some());
        assert_eq!(layout.bindings[0].axis_group, 0);
        assert_eq!(layout.bindings[1].axis_group, 1);

        let ops = render_chart_model(&model, 0.0, 0.0, 480.0, 300.0);
        assert!(
            ops.iter()
                .any(|op| matches!(op, PaintOp::TextRun { text, .. } if text.starts_with('$')))
        );
        assert!(
            ops.iter()
                .any(|op| matches!(op, PaintOp::TextRun { text, .. } if text.ends_with('%')))
        );
        assert!(
            ops.iter()
                .any(|op| matches!(op, PaintOp::TextRun { text, .. } if text == "Revenue"))
        );
    }

    #[test]
    fn logarithmic_reversed_and_disp_units_axes_and_excel_numfmt() {
        // Log scale base 10
        let ax = AxisSpec {
            kind: AxisKind::Val,
            log_base: Some(10.0),
            orientation_reversed: true,
            disp_unit_builtin: Some(DispUnitBuiltIn::Thousands),
            ..AxisSpec::default()
        };
        let scale = solve_axis_scale(10.0, 10000.0, Some(&ax), false, false, false);
        assert_eq!(scale.log_base, Some(10.0));
        assert!(scale.reversed);
        assert_eq!(scale.disp_unit_divisor, 1000.0);
        // Reversed: larger value maps to smaller normalized fraction
        let t_low = scale.value_to_norm(10.0).unwrap();
        let t_mid = scale.value_to_norm(100.0).unwrap();
        let t_hi = scale.value_to_norm(10000.0).unwrap();
        assert!(t_low > t_mid && t_mid > t_hi);
        // Non-positive value safely returns None on log axis
        assert!(scale.value_to_norm(0.0).is_none());
        assert!(scale.value_to_norm(-5.0).is_none());

        // Excel numFmt tests
        assert_eq!(format_excel_number(1234567.0, "#,##0"), "1,234,567");
        assert_eq!(format_excel_number(0.125, "0.0%"), "12.5%");
        assert_eq!(format_excel_number(42.5, "0.00"), "42.50");
        assert_eq!(format_excel_number(1500.0, "$#,##0"), "$1,500");
        assert_eq!(format_excel_number(25000.0, "[$₩-412]#,##0"), "₩25,000");
        assert_eq!(format_excel_number(12345.0, "0.00E+00"), "1.23E+04");
        assert_eq!(format_excel_number(2500000.0, "#,##0,\"K\""), "2,500K");
        assert_eq!(format_excel_number(-45.0, "#,##0;(#,##0);\"-\""), "(45)");
        assert_eq!(format_excel_number(0.0, "#,##0;(#,##0);\"-\""), "-");
        // Excel serial date 44927 = 2023-01-01
        assert_eq!(format_excel_number(44927.0, "yyyy-mm-dd"), "2023-01-01");
        assert_eq!(format_excel_number(44927.0, "yy.mm"), "23.01");
    }

    #[test]
    fn all_six_trendline_solvers_and_error_bars() {
        // 1. Linear: y = 3x + 2
        let lin_pts: Vec<(f64, f64)> = (1..=6).map(|x| (x as f64, 3.0 * x as f64 + 2.0)).collect();
        let lin = fit_trendline(
            &TrendlineSpec {
                kind: TrendlineKind::Linear,
                disp_eq: true,
                disp_r_sqr: true,
                ..Default::default()
            },
            &lin_pts,
        )
        .unwrap();
        assert!((lin.coefficients[0] - 2.0).abs() < 1e-6);
        assert!((lin.coefficients[1] - 3.0).abs() < 1e-6);
        assert!((lin.r_squared.unwrap() - 1.0).abs() < 1e-6);

        // 2. Exponential: y = 2 * exp(0.5 * x)
        let exp_pts: Vec<(f64, f64)> = (1..=6)
            .map(|x| (x as f64, 2.0 * (0.5 * x as f64).exp()))
            .collect();
        let exp = fit_trendline(
            &TrendlineSpec {
                kind: TrendlineKind::Exponential,
                ..Default::default()
            },
            &exp_pts,
        )
        .unwrap();
        assert!((exp.coefficients[0] - 2.0).abs() < 1e-5);
        assert!((exp.coefficients[1] - 0.5).abs() < 1e-5);
        assert!((exp.r_squared.unwrap() - 1.0).abs() < 1e-5);

        // 3. Logarithmic: y = 4 * ln(x) + 1
        let log_pts: Vec<(f64, f64)> = (1..=6)
            .map(|x| (x as f64, 4.0 * (x as f64).ln() + 1.0))
            .collect();
        let lg = fit_trendline(
            &TrendlineSpec {
                kind: TrendlineKind::Logarithmic,
                ..Default::default()
            },
            &log_pts,
        )
        .unwrap();
        assert!((lg.coefficients[0] - 1.0).abs() < 1e-5);
        assert!((lg.coefficients[1] - 4.0).abs() < 1e-5);
        assert!((lg.r_squared.unwrap() - 1.0).abs() < 1e-5);

        // 4. Power: y = 1.5 * x^2.5
        let pow_pts: Vec<(f64, f64)> = (1..=6)
            .map(|x| (x as f64, 1.5 * (x as f64).powf(2.5)))
            .collect();
        let pw = fit_trendline(
            &TrendlineSpec {
                kind: TrendlineKind::Power,
                ..Default::default()
            },
            &pow_pts,
        )
        .unwrap();
        assert!((pw.coefficients[0] - 1.5).abs() < 1e-5);
        assert!((pw.coefficients[1] - 2.5).abs() < 1e-5);
        assert!((pw.r_squared.unwrap() - 1.0).abs() < 1e-5);

        // 5. Polynomial (order 3): y = 0.5x^3 - 2x^2 + 3x + 1
        let poly_pts: Vec<(f64, f64)> = (0..=7)
            .map(|i| {
                let x = i as f64;
                (x, 0.5 * x.powi(3) - 2.0 * x.powi(2) + 3.0 * x + 1.0)
            })
            .collect();
        let poly = fit_trendline(
            &TrendlineSpec {
                kind: TrendlineKind::Polynomial(3),
                ..Default::default()
            },
            &poly_pts,
        )
        .unwrap();
        assert!((poly.coefficients[0] - 1.0).abs() < 1e-4);
        assert!((poly.coefficients[1] - 3.0).abs() < 1e-4);
        assert!((poly.coefficients[2] - (-2.0)).abs() < 1e-4);
        assert!((poly.coefficients[3] - 0.5).abs() < 1e-4);
        assert!((poly.r_squared.unwrap() - 1.0).abs() < 1e-5);

        // 6. Moving average (period 3)
        let ma_pts = vec![(1.0, 10.0), (2.0, 20.0), (3.0, 30.0), (4.0, 40.0)];
        let ma = fit_trendline(
            &TrendlineSpec {
                kind: TrendlineKind::MovingAvg(3),
                ..Default::default()
            },
            &ma_pts,
        )
        .unwrap();
        assert_eq!(ma.eval_points, vec![(3.0, 20.0), (4.0, 30.0)]);

        // Error bars: fixed, percentage, stdDev, stdErr, custom
        let vals = vec![Some(10.0), Some(20.0), Some(30.0)];
        let eb_fixed = compute_error_bars(
            &ErrorBarSpec {
                val_type: ErrorBarValType::FixedVal,
                val: 2.5,
                ..Default::default()
            },
            &vals,
        );
        assert_eq!(eb_fixed[0], Some((2.5, 2.5)));
        let eb_pct = compute_error_bars(
            &ErrorBarSpec {
                val_type: ErrorBarValType::Percentage,
                val: 10.0,
                ..Default::default()
            },
            &vals,
        );
        assert_eq!(eb_pct[1], Some((2.0, 2.0)));
        let eb_sd = compute_error_bars(
            &ErrorBarSpec {
                val_type: ErrorBarValType::StdDev,
                val: 1.0,
                ..Default::default()
            },
            &vals,
        );
        assert!((eb_sd[0].unwrap().0 - 10.0).abs() < 1e-6);
        let eb_se = compute_error_bars(
            &ErrorBarSpec {
                val_type: ErrorBarValType::StdErr,
                val: 1.0,
                ..Default::default()
            },
            &vals,
        );
        assert!((eb_se[0].unwrap().0 - (10.0 / 3.0_f64.sqrt())).abs() < 1e-6);
        let eb_cust = compute_error_bars(
            &ErrorBarSpec {
                val_type: ErrorBarValType::Custom,
                plus: vec![1.0, 2.0, 3.0],
                minus: vec![0.5, 1.5, 2.5],
                ..Default::default()
            },
            &vals,
        );
        assert_eq!(eb_cust[2], Some((2.5, 3.0)));
    }

    #[test]
    fn theme_color_hsl_transforms_and_owner_scoped_sp_pr_isolation() {
        let theme = ChartTheme::office_default();
        let accent1 = theme.resolve_scheme("accent1"); // #4472C4
        assert_eq!(accent1, ColorRef::rgb(0x44, 0x72, 0xC4));

        // lumMod 75% darkens accent1; lumMod 50% + lumOff 50% lightens accent1
        let dark = theme.resolve_color(&ColorSpec {
            source: ColorSource::Scheme("accent1".into()),
            transforms: vec![ColorTransform::LumMod(0.75)],
        });
        let light = theme.resolve_color(&ColorSpec {
            source: ColorSource::Scheme("accent1".into()),
            transforms: vec![ColorTransform::LumMod(0.50), ColorTransform::LumOff(0.50)],
        });
        assert!(dark.r < accent1.r && dark.b < accent1.b);
        assert!(light.r > accent1.r && light.g > accent1.g);

        // Verify strict owner-scoped spPr isolation: nested marker/dLbls noFill NEVER leaks to series!
        let xml = r#"<c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
          <c:chart><c:plotArea><c:lineChart>
            <c:ser>
              <c:tx><c:v>Isolated</c:v></c:tx>
              <c:spPr><a:ln w="25400"><a:solidFill><a:srgbClr val="DC2626"/></a:solidFill></a:ln></c:spPr>
              <c:marker><c:symbol val="circle"/><c:spPr><a:noFill/><a:ln><a:noFill/></a:ln></c:spPr></c:marker>
              <c:dLbls><c:showVal val="1"/><c:spPr><a:noFill/></c:spPr></c:dLbls>
              <c:val><c:numLit><c:pt idx="0"><c:v>10</c:v></c:pt><c:pt idx="1"><c:v>20</c:v></c:pt></c:numLit></c:val>
            </c:ser>
          </c:lineChart></c:plotArea></c:chart>
        </c:chartSpace>"#;
        let model = parse_chart_model(xml).unwrap();
        let ser = &model.plots[0].series[0];
        let line = ser
            .sp_pr
            .line
            .as_ref()
            .expect("series line must remain intact");
        assert!(!line.no_fill, "marker noFill must not leak to series line");
        assert_eq!(
            theme.resolve_line_color(line),
            Some(ColorRef::rgb(0xDC, 0x26, 0x26))
        );
        assert_eq!(
            ser.marker.as_ref().unwrap().sp_pr.fill,
            Some(FillStyle::NoFill)
        );
        assert!(
            model.legend_absent,
            "omitted <c:legend> must set legend_absent=true"
        );
    }

    #[test]
    fn lossless_xml_byte_span_patching_preserves_extensions_and_guards_errors() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?><c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><c:chart><c:title><c:tx><c:rich><a:p><a:r><a:t>Old Title</a:t></a:r></a:p></c:rich></c:tx></c:title><c:plotArea><c:barChart><c:ser><c:idx val="0"/><c:order val="0"/><c:tx><c:strRef><c:f>Sheet1!$B$1</c:f><c:strCache><c:ptCount val="1"/><c:pt idx="0"><c:v>Series A</c:v></c:pt></c:strCache></c:strRef></c:tx><c:cat><c:strRef><c:f>Sheet1!$A$2:$A$3</c:f><c:strCache><c:ptCount val="2"/><c:pt idx="0"><c:v>Jan</c:v></c:pt><c:pt idx="1"><c:v>Feb</c:v></c:pt></c:strCache></c:strRef></c:cat><c:val><c:numRef><c:f>Sheet1!$B$2:$B$3</c:f><c:numCache><c:ptCount val="2"/><c:pt idx="0"><c:v>10</c:v></c:pt><c:pt idx="1"><c:v>20</c:v></c:pt></c:numCache></c:numRef></c:val></c:ser></c:barChart></c:plotArea></c:chart><c:extLst><c:ext uri="CC8EB2C9"><ho:hncChartStyle xmlns:ho="http://schemas.haansoft.com/office/8.0" colorIndex="2"/></c:ext></c:extLst></c:chartSpace>"#;

        let patched = patch_chart_xml_values(
            xml,
            &ChartXmlPatch {
                title: Some("New & Improved Title".to_string()),
                series_names: vec![(0, "Sales 2026".to_string())],
                categories: Some(vec!["Q1".to_string(), "Q2".to_string()]),
                series_values: vec![(0, vec![42.5, 99.0])],
                series_x_values: Vec::new(),
            },
        )
        .unwrap();

        // Untouched Hancom extension & Excel formulas preserved bit-for-bit!
        assert!(patched.contains(r#"<ho:hncChartStyle xmlns:ho="http://schemas.haansoft.com/office/8.0" colorIndex="2"/>"#));
        assert!(patched.contains("<c:f>Sheet1!$B$2:$B$3</c:f>"));

        let reparsed = parse_chart_model(&patched).unwrap();
        assert_eq!(
            reparsed.effective_title().as_deref(),
            Some("New & Improved Title")
        );
        assert_eq!(reparsed.plots[0].series[0].name, "Sales 2026");
        assert_eq!(reparsed.plots[0].series[0].categories, vec!["Q1", "Q2"]);
        assert_eq!(
            reparsed.plots[0].series[0].values,
            vec![Some(42.5), Some(99.0)]
        );

        // Guard: NaN rejected
        assert!(
            patch_chart_xml_values(
                xml,
                &ChartXmlPatch {
                    series_values: vec![(0, vec![f64::NAN, 1.0])],
                    ..Default::default()
                }
            )
            .is_err()
        );

        // Guard: sparse pt idx rejected
        let sparse_xml = xml.replace(
            r#"<c:pt idx="1"><c:v>20</c:v></c:pt>"#,
            r#"<c:pt idx="3"><c:v>20</c:v></c:pt>"#,
        );
        assert!(
            patch_chart_xml_values(
                &sparse_xml,
                &ChartXmlPatch {
                    series_values: vec![(0, vec![1.0, 2.0])],
                    ..Default::default()
                }
            )
            .is_err()
        );
    }

    #[test]
    fn legacy_ole_fuzz_and_truncation_never_panic() {
        assert_eq!(
            probe_legacy_contents(&[]).error_code.as_deref(),
            Some("EMPTY_CONTENTS")
        );
        assert_eq!(
            probe_legacy_contents(&[1, 2, 3]).error_code.as_deref(),
            Some("CONTENTS_TOO_SHORT")
        );
        let garbage = vec![0xABu8; 256];
        assert_eq!(
            probe_legacy_contents(&garbage).error_code.as_deref(),
            Some("UNSUPPORTED_CONTENTS_LAYOUT")
        );
        assert!(parse_legacy_vt_chart_contents(&garbage).is_err());
        assert!(extract_chart_from_ole(&garbage).is_err());
    }

    #[test]
    fn black_box_real_hancom_chart_corpus_hwpx_and_hwp_ole() {
        let Some(samples_root) = std::env::var_os("HWP2X_SAMPLES_DIR")
            .or_else(|| std::env::var_os("HWP2X_CORPUS_DIR"))
            .map(std::path::PathBuf::from)
        else {
            return;
        };
        let corpus_dir = samples_root.join("chart");
        if !corpus_dir.exists() {
            return;
        }

        let mut hwpx_count = 0usize;
        let mut hwp_ooxml_count = 0usize;
        let mut hwp_legacy_vt_count = 0usize;

        fn visit(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            if let Ok(rd) = std::fs::read_dir(dir) {
                for entry in rd.flatten() {
                    let p = entry.path();
                    if p.is_dir() {
                        visit(&p, out);
                    } else {
                        out.push(p);
                    }
                }
            }
        }

        let mut files = Vec::new();
        visit(&corpus_dir, &mut files);
        files.sort();

        for path in &files {
            let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("");
            if ext.eq_ignore_ascii_case("hwpx") {
                let bytes = std::fs::read(path).unwrap();
                let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
                for i in 0..archive.len() {
                    let mut f = archive.by_index(i).unwrap();
                    let name = f.name().unwrap().to_ascii_lowercase();
                    if name.contains("chart") && name.ends_with(".xml") {
                        let mut xml = String::new();
                        std::io::Read::read_to_string(&mut f, &mut xml).unwrap();
                        let model = parse_chart_model(&xml)
                            .unwrap_or_else(|e| panic!("Failed parsing {}: {e}", path.display()));
                        assert!(
                            !model.plots.is_empty(),
                            "No plots parsed in {}",
                            path.display()
                        );
                        let ops = render_chart_model(&model, 0.0, 0.0, 420.0, 260.0);
                        assert!(ops.len() > 5, "Rendered too few ops for {}", path.display());
                        // Also test lossless span scanning on every real Hancom XML
                        let spans = scan_chart_xml_spans(&xml).unwrap();
                        assert!(
                            !spans.series.is_empty(),
                            "No series spans scanned in {}",
                            path.display()
                        );
                        hwpx_count += 1;
                    }
                }
            } else if ext.eq_ignore_ascii_case("hwp") {
                let bytes = std::fs::read(path).unwrap();
                let mut comp = cfb::CompoundFile::open(std::io::Cursor::new(bytes)).unwrap();
                let ole_paths: Vec<String> = comp
                    .walk()
                    .filter_map(|e| {
                        let p = e.path().to_string_lossy().to_string();
                        if p.to_ascii_uppercase().ends_with(".OLE") {
                            Some(p)
                        } else {
                            None
                        }
                    })
                    .collect();
                for ole_path in ole_paths {
                    let mut raw = Vec::new();
                    std::io::Read::read_to_end(&mut comp.open_stream(&ole_path).unwrap(), &mut raw)
                        .unwrap();
                    let mut dec = Vec::new();
                    let mut inflater = flate2::read::DeflateDecoder::new(&raw[..]);
                    if std::io::Read::read_to_end(&mut inflater, &mut dec).is_err() {
                        dec = raw;
                    }

                    // 1. Unified extraction (routes to OOXMLChartContents)
                    let extracted = extract_chart_from_ole(&dec).unwrap_or_else(|e| {
                        panic!("OLE extract failed on {}: {e}", path.display())
                    });
                    assert!(!extracted.model.plots.is_empty());
                    assert_eq!(extracted.ir.schema, "hwp2x.oleChartIr");
                    hwp_ooxml_count += 1;

                    // 2. Also directly test legacy `Contents` (VtChart 6 + VtDataGrid) stream!
                    let ole_slice =
                        if dec.len() > 12 && &dec[4..12] == b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1" {
                            &dec[4..]
                        } else {
                            &dec[..]
                        };
                    if let Ok(mut inner) = cfb::CompoundFile::open(std::io::Cursor::new(ole_slice))
                        && let Ok(mut s) = inner.open_stream("/Contents")
                    {
                        let mut contents = Vec::new();
                        std::io::Read::read_to_end(&mut s, &mut contents).unwrap();
                        let (legacy_model, legacy_ir) = parse_legacy_vt_chart_contents(&contents)
                            .unwrap_or_else(|e| {
                                panic!("Legacy VtChart parse failed on {}: {e}", path.display())
                            });
                        assert!(!legacy_model.plots.is_empty());
                        assert!(
                            !legacy_ir.series.is_empty(),
                            "Legacy IR had 0 series for {}",
                            path.display()
                        );
                        let json = serde_json::to_string(&legacy_ir).unwrap();
                        assert!(json.contains("hwp2x.oleChartIr"));
                        let ops = render_chart_model(&legacy_model, 0.0, 0.0, 360.0, 220.0);
                        assert!(ops.len() > 5);
                        hwp_legacy_vt_count += 1;
                    }
                }
            }
        }

        assert!(
            hwpx_count >= 25,
            "Expected >=25 hwpx chart samples, got {hwpx_count}"
        );
        assert!(
            hwp_ooxml_count >= 25,
            "Expected >=25 hwp OLE samples, got {hwp_ooxml_count}"
        );
        assert!(
            hwp_legacy_vt_count >= 25,
            "Expected >=25 legacy VtChart Contents parsed, got {hwp_legacy_vt_count}"
        );
    }
}
