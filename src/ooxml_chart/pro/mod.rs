//! 3D perspective/orthographic charts, Business & Statistical charts (Box-and-Whisker,
//! Histogram, Waterfall, Funnel), Hierarchical charts (Squarified Treemap, Sunburst),
//! and inline cell-sized Sparklines (Wave 16).

pub mod hierarchy_charts;
pub mod proj_3d;
pub mod sparkline;
pub mod stats_charts;

#[cfg(test)]
mod tests;

pub use hierarchy_charts::{
    HierarchyNode, SunburstArc, SunburstConfig, TreemapConfig, TreemapTile, annular_sector_path,
    layout_sunburst, render_sunburst, render_treemap, squarify_slice, squarify_treemap,
    squarify_worst_ratio,
};
pub use proj_3d::{
    BarChart3DConfig, Camera3D, Face3D, Mat4, PieSlice3D, ProjectedFace, ProjectedPoint, Scene3D,
    Series3D, SurfaceGrid3D, Vec3, elevation_ramp_color, render_3d_bar_chart,
    render_3d_column_chart, render_3d_pie_chart, render_3d_surface_chart, render_chart_model_3d,
    shade_lambert,
};
pub use sparkline::{
    SparklineKind, SparklineMarkers, SparklinePointStats, SparklineSpec, SparklineStyle,
    analyze_sparkline, paint_commands_to_compact_svg, render_sparkline_commands,
    render_sparkline_svg,
};
pub use stats_charts::{
    BinWidthRule, BoxPlotConfig, BoxPlotSeries, BoxPlotStats, FunnelConfig, FunnelStage,
    FunnelStageLayout, HistogramBin, HistogramConfig, HistogramSolution, QuartileMethod,
    WaterfallBarLayout, WaterfallConfig, WaterfallItem, WaterfallKind, compute_box_plot_stats,
    compute_funnel_layout, compute_waterfall_bars, render_box_plot, render_funnel,
    render_histogram, render_waterfall, solve_histogram, sorted_quantile,
};
