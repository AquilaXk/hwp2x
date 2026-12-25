use super::*;
use crate::emf;
use crate::model::fills::{
    BorderLineStyle as ModelBorderLineStyle, FillBrush, GradientFill, GradientKind,
    HatchStyle as ModelHatchStyle, ImageEffect, ImageFill, ImageFillMode as ModelImageFillMode,
    RichBorderEdge, SolidFill,
};
use crate::model::shapes::{
    ArcShape, ArcType, ArrowSize, ArrowSpec, ArrowStyle, CheckState, CommonObjAttr,
    ConnectLineShape, ConnectLineType, ContainerShape, CropInfo, CurveSegmentType, CurveShape,
    DrawingGeometry, EllipseShape, FormBackStyle, FormBorderType, FormControlKind, FormObject,
    LineShape, PictureEffectShadow, PictureEffects, PolygonShape, RectShape, RichPictureObject,
    RichShapeObject, ScrollBarOrientation, ShapeBorderLine, ShapeComponentAttr, ShapeShadow,
    ShapeShadowType, ShapeTextBox, TextArtAlign, TextArtShape, TextArtShapeType,
};
use crate::paint::{
    ImageEffectKind, LayerNode, PaintBrush, PaintColor, PaintCommand, PathVerb, ResourceArena,
};
use crate::renderer::shapes::arrows::{
    arrow_dimensions, build_arrow_commands, compute_arrow_trim_px, trim_line_segment,
};
use crate::renderer::shapes::forms::{FormTypography, render_form_object};
use crate::renderer::shapes::geometry::compute_draw_text_box_rect;
use crate::renderer::shapes::picture::{
    compute_source_crop, fit_aspect_preserving, picture_effect_spec, render_picture,
};
use crate::renderer::shapes::textart::{TextArtWarp, build_textart_path_with_warp, warp_point};
use crate::units::{ColorRef, HwpUnit, Margins, RectPx};

fn make_shape(w_px: f64, h_px: f64, geometry: DrawingGeometry) -> RichShapeObject {
    let comp = ShapeComponentAttr {
        original_width: HwpUnit::from_px(w_px),
        original_height: HwpUnit::from_px(h_px),
        current_width: HwpUnit::from_px(w_px).raw(),
        current_height: HwpUnit::from_px(h_px).raw(),
        border_line: ShapeBorderLine {
            color: ColorRef::BLACK,
            width: HwpUnit::from_px(2.0),
            style: ModelBorderLineStyle::Solid,
            ..ShapeBorderLine::default()
        },
        ..ShapeComponentAttr::default()
    };
    RichShapeObject {
        common: CommonObjAttr {
            width: HwpUnit::from_px(w_px),
            height: HwpUnit::from_px(h_px),
            ..CommonObjAttr::default()
        },
        component: comp,
        geometry,
    }
}

#[test]
fn all_ten_arrow_styles_times_nine_sizes_and_line_trimming() {
    for &style in &ArrowStyle::ALL {
        for &size in &ArrowSize::ALL {
            let spec = ArrowSpec {
                style,
                size,
                filled: true,
            };
            let cmds =
                build_arrow_commands((100.0, 50.0), (1.0, 0.0), spec, 3.0, PaintColor::BLACK);
            let trim = compute_arrow_trim_px(spec, 3.0);
            if style == ArrowStyle::Normal {
                assert!(cmds.is_empty());
                assert_eq!(trim, 0.0);
            } else {
                assert!(
                    !cmds.is_empty(),
                    "Arrow style {style:?} size {size:?} must emit vector commands"
                );
                assert!(
                    trim > 0.0,
                    "Arrow style {style:?} size {size:?} must produce positive trim"
                );
                // Verify empty markers emit both white mask fill + colored stroke
                if matches!(
                    style,
                    ArrowStyle::EmptyDiamond | ArrowStyle::EmptyCircle | ArrowStyle::EmptyBox
                ) {
                    assert_eq!(cmds.len(), 2);
                }
            }
        }
    }

    // Verify 9 sizes produce monotonic width/length scaling
    let ss = arrow_dimensions(ArrowSize::SmallSmall, 2.0);
    let mm = arrow_dimensions(ArrowSize::MediumMedium, 2.0);
    let ll = arrow_dimensions(ArrowSize::LargeLarge, 2.0);
    assert!(ss.half_width < mm.half_width && mm.half_width < ll.half_width);
    assert!(ss.length < mm.length && mm.length < ll.length);

    // Verify line-end trimming keeps thick strokes strictly inside the arrowhead tip
    let mut line_shape = make_shape(
        100.0,
        20.0,
        DrawingGeometry::Line(LineShape {
            start: (0, HwpUnit::from_px(10.0).raw()),
            end: (HwpUnit::from_px(100.0).raw(), HwpUnit::from_px(10.0).raw()),
            started_right_or_bottom: false,
            start_arrow: ArrowSpec {
                style: ArrowStyle::EmptyCircle,
                size: ArrowSize::MediumMedium,
                filled: false,
            },
            end_arrow: ArrowSpec {
                style: ArrowStyle::Arrow,
                size: ArrowSize::LargeLarge,
                filled: true,
            },
        }),
    );
    line_shape.component.border_line.width = HwpUnit::from_px(4.0);
    let cmds = render_shape_to_commands(&line_shape, 0.0, 0.0);
    let line_cmd = cmds.iter().find_map(|c| match c {
        PaintCommand::StrokeLine { x1, x2, .. } => Some((*x1, *x2)),
        _ => None,
    });
    let (x1, x2) = line_cmd.expect("LineShape must emit StrokeLine");
    assert!(
        x1 > 0.0,
        "Start of line must be trimmed inward from 0.0, got {x1}"
    );
    assert!(
        x2 < 100.0,
        "End of line must be trimmed inward from 100.0, got {x2}"
    );

    // Short segment trim guard must never invert line direction
    let (a, b) = trim_line_segment((0.0, 0.0), (4.0, 0.0), 10.0, 10.0);
    assert!(a.0 < b.0);
}

#[test]
fn rect_ellipse_arc_polygon_cubic_curve_and_connectors_render() {
    // 1. Rounded Rect with 50% pill radius, gradient fill, shadow, and drawText box
    let mut rect = make_shape(
        120.0,
        60.0,
        DrawingGeometry::Rect(RectShape {
            corner_radius_ratio: 50,
            corners: [(0, 0); 4],
        }),
    );
    rect.component.fill = FillBrush::Gradient(GradientFill {
        kind: GradientKind::Linear,
        angle_deg: 45,
        colors: vec![ColorRef::rgb(255, 0, 0), ColorRef::rgb(0, 0, 255)],
        ..GradientFill::default()
    });
    rect.component.shadow = ShapeShadow {
        shadow_type: ShapeShadowType::RightBottom,
        color: ColorRef::rgb(40, 40, 40),
        offset_x: HwpUnit::from_px(4.0).raw(),
        offset_y: HwpUnit::from_px(4.0).raw(),
        alpha: 120,
    };
    rect.component.text_box = Some(ShapeTextBox {
        margins: Margins {
            left: HwpUnit::from_px(10.0),
            right: HwpUnit::from_px(10.0),
            top: HwpUnit::from_px(5.0),
            bottom: HwpUnit::from_px(5.0),
        },
        ..ShapeTextBox::default()
    });
    let mut ctx = ShapeRenderContext::new();
    let out = render_shape(&rect, 20.0, 30.0, &mut ctx);
    let tb = out.text_box_rect.expect("Expected drawText box rect");
    assert!((tb.x - 30.0).abs() < 1e-6);
    assert!((tb.y - 35.0).abs() < 1e-6);
    assert!((tb.width - 100.0).abs() < 1e-6);
    assert!((tb.height - 50.0).abs() < 1e-6);
    // Shadow FillPath + Gradient FillPath (with rounded CubicTo corners) + StrokePath
    assert!(out.commands.iter().any(|c| matches!(
        c,
        PaintCommand::FillPath { path, brush: PaintBrush::LinearGradient { .. }, .. }
            if path.verbs.iter().any(|v| matches!(v, PathVerb::CubicTo { .. }))
    )));

    // 2. Ellipse Pie & Arc Chord with Radial/Conical/Square/Hatch fills
    for (arc_type, grad_kind) in [
        (ArcType::Normal, GradientKind::Radial),
        (ArcType::Pie, GradientKind::Conical),
        (ArcType::Chord, GradientKind::Square),
    ] {
        let mut ell = make_shape(
            80.0,
            80.0,
            DrawingGeometry::Ellipse(EllipseShape {
                has_arc: true,
                arc_type,
                center: (HwpUnit::from_px(40.0).raw(), HwpUnit::from_px(40.0).raw()),
                axis1: (HwpUnit::from_px(80.0).raw(), HwpUnit::from_px(40.0).raw()),
                axis2: (HwpUnit::from_px(40.0).raw(), HwpUnit::from_px(80.0).raw()),
                start1: (HwpUnit::from_px(80.0).raw(), HwpUnit::from_px(40.0).raw()),
                end1: (HwpUnit::from_px(40.0).raw(), HwpUnit::from_px(80.0).raw()),
                ..EllipseShape::default()
            }),
        );
        ell.component.fill = FillBrush::Gradient(GradientFill {
            kind: grad_kind,
            ..GradientFill::default()
        });
        let cmds = render_shape_to_commands(&ell, 0.0, 0.0);
        assert!(
            cmds.iter()
                .any(|c| matches!(c, PaintCommand::StrokePath { .. }))
        );
        if arc_type != ArcType::Normal {
            assert!(
                cmds.iter()
                    .any(|c| matches!(c, PaintCommand::FillPath { .. }))
            );
        }
    }

    // Dedicated ArcShape
    let arc = make_shape(
        60.0,
        60.0,
        DrawingGeometry::Arc(ArcShape {
            arc_type: ArcType::Pie,
            ..ArcShape::default()
        }),
    );
    assert!(!render_shape_to_commands(&arc, 0.0, 0.0).is_empty());

    // 3. Polygon with Hatch fill
    let mut poly = make_shape(
        100.0,
        100.0,
        DrawingGeometry::Polygon(PolygonShape {
            points: vec![
                (HwpUnit::from_px(50.0).raw(), 0),
                (HwpUnit::from_px(100.0).raw(), HwpUnit::from_px(100.0).raw()),
                (0, HwpUnit::from_px(100.0).raw()),
            ],
        }),
    );
    poly.component.fill = FillBrush::Solid(SolidFill {
        background_color: Some(ColorRef::WHITE),
        pattern_color: Some(ColorRef::rgb(0, 100, 200)),
        hatch_style: Some(ModelHatchStyle::CrossDiagonal),
        alpha: 0,
    });
    let poly_cmds = render_shape_to_commands(&poly, 0.0, 0.0);
    assert!(poly_cmds.iter().any(|c| matches!(
        c,
        PaintCommand::FillPath {
            brush: PaintBrush::HatchPattern { .. },
            ..
        }
    )));

    // 4. Cubic Bezier CurveShape with tail arrowhead
    let mut curve = make_shape(
        100.0,
        100.0,
        DrawingGeometry::Curve(CurveShape {
            points: vec![
                (0, 0),
                (HwpUnit::from_px(30.0).raw(), HwpUnit::from_px(80.0).raw()),
                (HwpUnit::from_px(70.0).raw(), HwpUnit::from_px(20.0).raw()),
                (HwpUnit::from_px(100.0).raw(), HwpUnit::from_px(100.0).raw()),
            ],
            segment_types: vec![CurveSegmentType::Curve],
            closed: false,
        }),
    );
    curve.component.border_line.tail_arrow = ArrowSpec {
        style: ArrowStyle::ConcaveArrow,
        size: ArrowSize::MediumMedium,
        filled: true,
    };
    let curve_cmds = render_shape_to_commands(&curve, 0.0, 0.0);
    assert!(curve_cmds.iter().any(|c| matches!(
        c,
        PaintCommand::StrokePath { path, .. }
            if path.verbs.iter().any(|v| matches!(v, PathVerb::CubicTo { .. }))
    )));
    assert!(
        curve_cmds
            .iter()
            .any(|c| matches!(c, PaintCommand::FillPath { .. }))
    );

    // 5. ConnectLineShape: Straight, Orthogonal Elbow (Stroke), Smooth Curved (Arc)
    for link_type in [
        ConnectLineType::StraightBoth,
        ConnectLineType::StrokeOneWay,
        ConnectLineType::ArcBoth,
    ] {
        let conn = make_shape(
            120.0,
            80.0,
            DrawingGeometry::ConnectLine(ConnectLineShape {
                link_type,
                start: (0, 0),
                end: (HwpUnit::from_px(120.0).raw(), HwpUnit::from_px(80.0).raw()),
                control_points: vec![(HwpUnit::from_px(60.0).raw(), HwpUnit::from_px(20.0).raw())],
                ..ConnectLineShape::default()
            }),
        );
        let cmds = render_shape_to_commands(&conn, 0.0, 0.0);
        assert!(
            cmds.iter()
                .any(|c| matches!(c, PaintCommand::StrokePath { .. }))
        );
        assert!(
            cmds.iter()
                .any(|c| matches!(c, PaintCommand::FillPath { .. })),
            "Connector {link_type:?} should emit implied arrowheads"
        );
    }

    // Verify drawText clamping with oversized margins never yields negative size
    let clamped = compute_draw_text_box_rect(
        RectPx {
            x: 0.0,
            y: 0.0,
            width: 10.0,
            height: 10.0,
        },
        &ShapeTextBox {
            margins: Margins::uniform(HwpUnit::from_px(20.0)),
            ..ShapeTextBox::default()
        },
    );
    assert_eq!(clamped.width, 0.0);
    assert_eq!(clamped.height, 0.0);
}

#[test]
fn recursive_container_transforms_z_order_and_image_fill() {
    let mut child_front = make_shape(40.0, 40.0, DrawingGeometry::Rect(RectShape::default()));
    child_front.common.z_order = 10;
    child_front.component.fill = FillBrush::Solid(SolidFill {
        background_color: Some(ColorRef::rgb(255, 0, 0)),
        ..SolidFill::default()
    });

    let mut child_back = make_shape(
        40.0,
        40.0,
        DrawingGeometry::Ellipse(EllipseShape::default()),
    );
    child_back.common.z_order = 1;
    child_back.component.fill = FillBrush::Image(ImageFill {
        mode: ModelImageFillMode::TileAll,
        bin_data_id: 7,
        ..ImageFill::default()
    });

    // Nested inner container
    let mut inner_group = make_shape(
        60.0,
        60.0,
        DrawingGeometry::Container(ContainerShape {
            children: vec![child_front, child_back],
        }),
    );
    inner_group.component.rotation_angle = 45;
    inner_group.component.horz_flip = true;

    let mut outer_group = make_shape(
        120.0,
        120.0,
        DrawingGeometry::Container(ContainerShape {
            children: vec![inner_group],
        }),
    );
    outer_group.component.original_width = HwpUnit::from_px(60.0);
    outer_group.component.original_height = HwpUnit::from_px(60.0);

    let mut arena = ResourceArena::new();
    let mut ctx = ShapeRenderContext::with_arena(&mut arena);
    ctx.insert_bin_data(7, b"\x89PNG\r\n\x1a\nfake".to_vec());

    let out = render_shape(&outer_group, 10.0, 20.0, &mut ctx);
    // Outer container should emit Save + ConcatTransform + nested children + Restore
    assert!(matches!(out.commands.first(), Some(PaintCommand::Save)));
    assert!(matches!(out.commands.last(), Some(PaintCommand::Restore)));
    assert!(
        out.commands
            .iter()
            .any(|c| matches!(c, PaintCommand::ConcatTransform(_)))
    );

    // Verify child_back (z_order=1, ImagePattern) appears BEFORE child_front (z_order=10, Solid red)
    let img_pos = out
        .commands
        .iter()
        .position(|c| {
            matches!(
                c,
                PaintCommand::FillPath {
                    brush: PaintBrush::ImagePattern { .. },
                    ..
                }
            )
        })
        .expect("Expected ImagePattern fill from back child");
    let red_pos = out
        .commands
        .iter()
        .position(|c| {
            matches!(
                c,
                PaintCommand::FillPath {
                    brush: PaintBrush::Solid(PaintColor {
                        r: 255,
                        g: 0,
                        b: 0,
                        ..
                    }),
                    ..
                }
            )
        })
        .expect("Expected red solid fill from front child");
    assert!(
        img_pos < red_pos,
        "z_order sorting must paint lower z_order first"
    );
    assert!(matches!(
        out.node,
        LayerNode::Group {
            transform: Some(_),
            ..
        }
    ));
}

#[test]
fn textart_all_warp_envelopes_produce_valid_vector_paths() {
    let bounds = RectPx {
        x: 10.0,
        y: 20.0,
        width: 240.0,
        height: 80.0,
    };
    let warps = [
        TextArtWarp::Straight,
        TextArtWarp::Parallelogram,
        TextArtWarp::ArchUp,
        TextArtWarp::ArchDown,
        TextArtWarp::Circle,
        TextArtWarp::Wave1,
        TextArtWarp::Wave2,
        TextArtWarp::Inflate,
        TextArtWarp::Deflate,
        TextArtWarp::ChevronUp,
        TextArtWarp::FadeRight,
        TextArtWarp::TriangleUp,
    ];
    for warp in warps {
        let ta = TextArtShape {
            text: "HWP2X".to_string(),
            font_name: "Noto Sans".to_string(),
            font_style: "Bold".to_string(),
            shape_type: TextArtShapeType::ArchUp,
            align: TextArtAlign::Center,
            shadow: ShapeShadow {
                shadow_type: ShapeShadowType::RightBottom,
                color: ColorRef::rgb(80, 80, 80),
                offset_x: 225,
                offset_y: 225,
                alpha: 100,
            },
            ..TextArtShape::default()
        };
        let path = build_textart_path_with_warp(&ta, warp, bounds);
        assert!(
            !path.is_empty() && path.is_finite(),
            "TextArt warp {warp:?} must produce finite non-empty path"
        );
        // Verify warp_point stays finite at corners
        let (x, y) = warp_point(warp, 0.5, 0.5, bounds);
        assert!(x.is_finite() && y.is_finite());
    }

    // End-to-end TextArt via `render_shape` emits shadow + fill + outline stroke
    let mut shape = make_shape(
        200.0,
        70.0,
        DrawingGeometry::TextArt(TextArtShape {
            text: "WORDART".to_string(),
            shape_type: TextArtShapeType::Wave1,
            shadow: ShapeShadow {
                shadow_type: ShapeShadowType::RightBottom,
                color: ColorRef::BLACK,
                ..ShapeShadow::default()
            },
            ..TextArtShape::default()
        }),
    );
    shape.component.fill = FillBrush::Solid(SolidFill {
        background_color: Some(ColorRef::rgb(20, 120, 220)),
        ..SolidFill::default()
    });
    let cmds = render_shape_to_commands(&shape, 0.0, 0.0);
    assert!(
        cmds.iter()
            .filter(|c| matches!(c, PaintCommand::FillPath { .. }))
            .count()
            >= 2
    );
    assert!(
        cmds.iter()
            .any(|c| matches!(c, PaintCommand::StrokePath { .. }))
    );
}

#[test]
fn rich_picture_crop_effects_transforms_and_emf_wmf_delegation() {
    // 1. Raster picture with crop, watermark preset, flip, rotation, shadow, border, ResourceArena
    let pic = RichPictureObject {
        border_edge: RichBorderEdge::solid(HwpUnit::from_px(1.5), ColorRef::rgb(30, 30, 30)),
        border_opacity: 0,
        crop: CropInfo {
            left: 10,
            top: 20,
            right: 190,
            bottom: 120,
        },
        inner_margin: Margins::uniform(HwpUnit::from_px(4.0)),
        bin_data_id: 1,
        brightness: 70,
        contrast: -50,
        effect: ImageEffect::RealPic,
        transparency: 30,
        img_dim: (200, 150),
        effects: PictureEffects {
            shadow: Some(PictureEffectShadow {
                alpha: 0.4,
                direction: 45.0,
                distance: 4.0,
                color: ColorRef::BLACK,
                ..PictureEffectShadow::default()
            }),
            ..PictureEffects::default()
        },
        ..RichPictureObject::default()
    };

    let eff = picture_effect_spec(&pic);
    assert!(
        eff.watermark,
        "brightness +70 / contrast -50 must detect watermark preset"
    );
    assert_eq!(eff.kind, ImageEffectKind::RealPic);
    let crop = compute_source_crop(&pic).expect("Expected non-zero crop rect");
    assert_eq!(crop.width, 180.0);
    assert_eq!(crop.height, 100.0);

    let fitted = fit_aspect_preserving(
        RectPx {
            x: 0.0,
            y: 0.0,
            width: 200.0,
            height: 200.0,
        },
        400,
        200,
    );
    assert!((fitted.width - 200.0).abs() < 1e-6);
    assert!((fitted.height - 100.0).abs() < 1e-6);
    assert!((fitted.y - 50.0).abs() < 1e-6);

    let mut arena = ResourceArena::new();
    let png_stub = b"\x89PNG\r\n\x1a\nplaceholder_png_bytes";
    let (node, cmds) = render_picture(
        &pic,
        RectPx {
            x: 10.0,
            y: 10.0,
            width: 120.0,
            height: 90.0,
        },
        true,
        false,
        15.0,
        Some(png_stub),
        Some(&mut arena),
    );
    assert!(matches!(
        node,
        LayerNode::Group {
            transform: Some(_),
            ..
        }
    ));
    assert!(cmds.iter().any(|c| matches!(
        c,
        PaintCommand::DrawImage { source_crop: Some(_), effect, .. } if effect.watermark
    )));
    assert_eq!(arena.images().len(), 1);

    // 2. EMF delegation via crate::emf::parse_metafile_to_scene
    let emf_bytes = emf::build_sample_emf();
    let emf_pic = RichPictureObject {
        bin_data_id: 2,
        ..RichPictureObject::default()
    };
    let (_, emf_cmds) = render_picture(
        &emf_pic,
        RectPx {
            x: 0.0,
            y: 0.0,
            width: 200.0,
            height: 100.0,
        },
        false,
        false,
        0.0,
        Some(&emf_bytes),
        None,
    );
    assert!(
        emf_cmds.iter().any(|c| matches!(
            c,
            PaintCommand::FillRect { .. }
                | PaintCommand::FillPath { .. }
                | PaintCommand::DrawEllipse { .. }
        )),
        "EMF picture must delegate to parse_metafile_to_scene and emit vector commands"
    );

    // 3. WMF delegation via crate::emf::parse_metafile_to_scene
    let wmf_bytes = emf::build_sample_wmf();
    let (_, wmf_cmds) = render_picture(
        &emf_pic,
        RectPx {
            x: 0.0,
            y: 0.0,
            width: 200.0,
            height: 100.0,
        },
        false,
        false,
        0.0,
        Some(&wmf_bytes),
        None,
    );
    assert!(
        !wmf_cmds.is_empty(),
        "WMF picture must delegate to parse_metafile_to_scene"
    );
}

#[test]
fn all_seven_classic_form_controls_render_clean_vector_geometry() {
    let typo = FormTypography::default();
    let bounds = RectPx {
        x: 10.0,
        y: 10.0,
        width: 140.0,
        height: 28.0,
    };

    // 1. PushButton
    let btn = FormObject {
        kind: FormControlKind::Button,
        caption: "Submit".to_string(),
        ..FormObject::default()
    };
    let (node, cmds) = render_form_object(&btn, bounds, &typo);
    assert!(matches!(node, LayerNode::Group { .. }));
    assert!(
        cmds.iter()
            .any(|c| matches!(c, PaintCommand::DrawText { text, .. } if text == "Submit"))
    );
    assert!(
        cmds.iter()
            .filter(|c| matches!(c, PaintCommand::StrokeLine { .. }))
            .count()
            >= 4
    );

    // 2. CheckBox (Unchecked, Checked, Indeterminate)
    for state in [
        CheckState::Unchecked,
        CheckState::Checked,
        CheckState::Indeterminate,
    ] {
        let cb = FormObject {
            kind: FormControlKind::CheckBox,
            caption: "Agree".to_string(),
            check_state: state,
            ..FormObject::default()
        };
        let (_, cb_cmds) = render_form_object(&cb, bounds, &typo);
        if state == CheckState::Checked {
            assert!(
                cb_cmds
                    .iter()
                    .any(|c| matches!(c, PaintCommand::StrokePath { .. }))
            );
        } else if state == CheckState::Indeterminate {
            assert!(
                cb_cmds
                    .iter()
                    .filter(|c| matches!(c, PaintCommand::FillRect { .. }))
                    .count()
                    >= 3
            );
        }
    }

    // 3. RadioButton (Unselected & Selected)
    let radio_sel = FormObject {
        kind: FormControlKind::RadioButton,
        caption: "Option A".to_string(),
        check_state: CheckState::Checked,
        ..FormObject::default()
    };
    let (_, radio_cmds) = render_form_object(&radio_sel, bounds, &typo);
    assert!(
        radio_cmds
            .iter()
            .filter(|c| matches!(c, PaintCommand::DrawEllipse { .. }))
            .count()
            >= 3
    );

    // 4. ComboBox with dropdown chevron
    let combo = FormObject {
        kind: FormControlKind::ComboBox,
        items: vec!["Alpha".into(), "Beta".into()],
        selected_indices: vec![1],
        ..FormObject::default()
    };
    let (_, combo_cmds) = render_form_object(&combo, bounds, &typo);
    assert!(
        combo_cmds
            .iter()
            .any(|c| matches!(c, PaintCommand::FillPath { .. }))
    );
    assert!(
        combo_cmds
            .iter()
            .any(|c| matches!(c, PaintCommand::DrawText { text, .. } if text == "Beta"))
    );

    // 5. ListBox with scrollbar track and selected row highlight
    let list = FormObject {
        kind: FormControlKind::ListBox,
        items: vec!["Row 1".into(), "Row 2".into(), "Row 3".into()],
        selected_indices: vec![1],
        ..FormObject::default()
    };
    let list_bounds = RectPx {
        x: 0.0,
        y: 0.0,
        width: 150.0,
        height: 80.0,
    };
    let (_, list_cmds) = render_form_object(&list, list_bounds, &typo);
    assert!(
        list_cmds
            .iter()
            .any(|c| matches!(c, PaintCommand::DrawText { text, .. } if text == "Row 2"))
    );
    // Scrollbar arrows emit FillPath triangles
    assert!(
        list_cmds
            .iter()
            .filter(|c| matches!(c, PaintCommand::FillPath { .. }))
            .count()
            >= 2
    );

    // 6. Edit (password masking + multiline)
    let edit_pw = FormObject {
        kind: FormControlKind::Edit,
        text: "secret".to_string(),
        password: true,
        border_type: FormBorderType::Sunken,
        back_style: FormBackStyle::Opaque,
        ..FormObject::default()
    };
    let (_, pw_cmds) = render_form_object(&edit_pw, bounds, &typo);
    assert!(
        pw_cmds
            .iter()
            .any(|c| matches!(c, PaintCommand::DrawText { text, .. } if text == "••••••"))
    );

    let edit_multi = FormObject {
        kind: FormControlKind::Edit,
        text: "Line 1\nLine 2".to_string(),
        multiline: true,
        ..FormObject::default()
    };
    let (_, multi_cmds) = render_form_object(
        &edit_multi,
        RectPx {
            x: 0.0,
            y: 0.0,
            width: 160.0,
            height: 60.0,
        },
        &typo,
    );
    assert_eq!(
        multi_cmds
            .iter()
            .filter(|c| matches!(c, PaintCommand::DrawText { .. }))
            .count(),
        2
    );

    // 7. ScrollBar (Vertical & Horizontal)
    for (orient, sb_bounds) in [
        (
            ScrollBarOrientation::Vertical,
            RectPx {
                x: 0.0,
                y: 0.0,
                width: 18.0,
                height: 120.0,
            },
        ),
        (
            ScrollBarOrientation::Horizontal,
            RectPx {
                x: 0.0,
                y: 0.0,
                width: 120.0,
                height: 18.0,
            },
        ),
    ] {
        let sb = FormObject {
            kind: FormControlKind::ScrollBar,
            scroll_orientation: orient,
            scroll_min: 0,
            scroll_max: 100,
            scroll_value: 40,
            scroll_page_step: 20,
            ..FormObject::default()
        };
        let (_, sb_cmds) = render_form_object(&sb, sb_bounds, &typo);
        assert_eq!(
            sb_cmds
                .iter()
                .filter(|c| matches!(c, PaintCommand::FillPath { .. }))
                .count(),
            2,
            "ScrollBar ({orient:?}) must draw 2 directional arrow triangles"
        );
    }
}

#[test]
fn shape_bevel_3d_extrusion_and_soft_edge_drop_shadows() {
    let mut shape = make_shape(
        120.0,
        60.0,
        DrawingGeometry::Rect(RectShape {
            corner_radius_ratio: 15,
            ..RectShape::default()
        }),
    );
    shape.component.fill = FillBrush::Solid(SolidFill {
        background_color: Some(ColorRef::rgb(52, 120, 210)),
        ..SolidFill::default()
    });
    shape.component.shadow = ShapeShadow {
        shadow_type: ShapeShadowType::RightBottom,
        color: ColorRef::rgb(20, 20, 30),
        alpha: 120,
        ..ShapeShadow::default()
    };

    // 1. Raised bevel + soft-edge Gaussian drop shadow
    let mut ctx = ShapeRenderContext::new();
    ctx.default_bevel = Some((Shape3DStyle::RaisedBevel, 4.0));
    ctx.shadow_blur_px = 5.0;
    let out = render_shape(&shape, 10.0, 20.0, &mut ctx);
    let clip_count = out
        .commands
        .iter()
        .filter(|c| {
            matches!(
                c,
                PaintCommand::PushClip {
                    shape: crate::paint::ClipShape::VectorPath { .. }
                }
            )
        })
        .count();
    let stroke_count = out
        .commands
        .iter()
        .filter(|c| matches!(c, PaintCommand::StrokePath { .. }))
        .count();
    assert!(
        clip_count >= 1,
        "RaisedBevel must clip highlight/shade bands inside the shape outline"
    );
    assert!(
        stroke_count >= 7,
        "Expected 5 soft-shadow halo rings + 2 bevel bands + border stroke, got {stroke_count}"
    );

    // 2. Stepped 3D extrusion
    let mut ext_ctx = ShapeRenderContext::new();
    ext_ctx.default_bevel = Some((
        Shape3DStyle::Extruded {
            dx: 8.0,
            dy: 8.0,
            steps: 6,
        },
        3.0,
    ));
    let ext_out = render_shape(&shape, 10.0, 20.0, &mut ext_ctx);
    let fill_count = ext_out
        .commands
        .iter()
        .filter(|c| matches!(c, PaintCommand::FillPath { .. }))
        .count();
    assert!(
        fill_count >= 8,
        "Expected shadow + 6 extrusion steps + front face fill, got {fill_count}"
    );
}

#[test]
fn orthogonal_connect_line_routes_around_obstacles() {
    let start = (10.0, 50.0);
    let end = (210.0, 50.0);
    // Tall obstacle directly blocking the straight line from (10, 50) to (210, 50)
    let obstacle = RectPx {
        x: 80.0,
        y: 10.0,
        width: 50.0,
        height: 80.0,
    };
    let pts = route_orthogonal_connector(start, end, &[obstacle], 6.0);
    assert!(pts.len() >= 4, "Route must detour around obstacle: {pts:?}");
    assert_eq!(pts[0], start);
    assert_eq!(*pts.last().unwrap(), end);

    // Verify every segment is strictly orthogonal and avoids the obstacle interior
    for win in pts.windows(2) {
        let (a, b) = (win[0], win[1]);
        let is_horiz = (a.1 - b.1).abs() < 1e-3;
        let is_vert = (a.0 - b.0).abs() < 1e-3;
        assert!(
            is_horiz || is_vert,
            "Segment {a:?}->{b:?} must be strictly orthogonal"
        );
        if is_horiz && a.1 > obstacle.y && a.1 < obstacle.y + obstacle.height {
            let sx0 = a.0.min(b.0);
            let sx1 = a.0.max(b.0);
            assert!(
                sx1 <= obstacle.x || sx0 >= obstacle.x + obstacle.width,
                "Horizontal segment {a:?}->{b:?} penetrated obstacle {obstacle:?}"
            );
        }
        if is_vert && a.0 > obstacle.x && a.0 < obstacle.x + obstacle.width {
            let sy0 = a.1.min(b.1);
            let sy1 = a.1.max(b.1);
            assert!(
                sy1 <= obstacle.y || sy0 >= obstacle.y + obstacle.height,
                "Vertical segment {a:?}->{b:?} penetrated obstacle {obstacle:?}"
            );
        }
    }

    // End-to-end through render_shape with ctx.obstacles
    let conn_shape = make_shape(
        200.0,
        100.0,
        DrawingGeometry::ConnectLine(ConnectLineShape {
            link_type: ConnectLineType::StrokeOneWay,
            start: (0, HwpUnit::from_px(50.0).raw()),
            end: (HwpUnit::from_px(200.0).raw(), HwpUnit::from_px(50.0).raw()),
            ..ConnectLineShape::default()
        }),
    );
    let mut ctx = ShapeRenderContext::new();
    ctx.obstacles.push(obstacle);
    let out = render_shape(&conn_shape, 10.0, 0.0, &mut ctx);
    let stroke_path = out
        .commands
        .iter()
        .find_map(|c| match c {
            PaintCommand::StrokePath { path, .. } => Some(path),
            _ => None,
        })
        .expect("ConnectLine must emit StrokePath");
    assert!(
        stroke_path.verbs.len() >= 4,
        "Detoured connector path must have multiple orthogonal vertices"
    );
}

#[test]
fn centripetal_catmull_rom_smart_curves_and_gradient_hatch_image_shape_text_clipping() {
    // Unevenly spaced knots that would loop under naive uniform Catmull-Rom
    let knots = [
        (0.0, 0.0),
        (4.0, 2.0),
        (5.0, 18.0),
        (80.0, 22.0),
        (90.0, 5.0),
    ];
    let open_path = build_centripetal_catmull_rom_path(&knots, false, 0.5);
    let cubic_count = open_path
        .verbs
        .iter()
        .filter(|v| matches!(v, PathVerb::CubicTo { .. }))
        .count();
    assert_eq!(cubic_count, knots.len() - 1);
    // Verify finite control points without huge overshoot
    for v in &open_path.verbs {
        if let PathVerb::CubicTo {
            x1,
            y1,
            x2,
            y2,
            x,
            y,
        } = *v
        {
            assert!(x1.is_finite() && y1.is_finite() && x2.is_finite() && y2.is_finite());
            assert!(x1 > -50.0 && x1 < 150.0 && y1 > -50.0 && y1 < 80.0);
            assert!(x.is_finite() && y.is_finite());
        }
    }

    let closed_path = build_centripetal_catmull_rom_path(&knots, true, 0.3);
    assert!(matches!(closed_path.verbs.last(), Some(PathVerb::Close)));

    // Shape-text clipping with composite Gradient + Hatch + Image fill
    let mut arena = ResourceArena::new();
    let mut ctx = ShapeRenderContext::with_arena(&mut arena);
    ctx.insert_bin_data(7, b"\x89PNG\r\n\x1a\nfake".to_vec());

    let mut shape = make_shape(
        160.0,
        80.0,
        DrawingGeometry::Ellipse(EllipseShape::default()),
    );
    shape.component.fill = FillBrush::Composite {
        solid: Some(SolidFill {
            background_color: Some(ColorRef::rgb(240, 245, 255)),
            pattern_color: Some(ColorRef::rgb(120, 140, 180)),
            hatch_style: Some(ModelHatchStyle::CrossDiagonal),
            alpha: 0,
        }),
        gradient: Some(GradientFill {
            kind: GradientKind::Linear,
            angle_deg: 45,
            colors: vec![ColorRef::rgb(255, 200, 100), ColorRef::rgb(100, 150, 255)],
            ..GradientFill::default()
        }),
        image: Some(ImageFill {
            mode: ModelImageFillMode::Zoom,
            bin_data_id: 7,
            alpha: 128,
            ..ImageFill::default()
        }),
    };
    shape.component.text_box = Some(ShapeTextBox {
        margins: Margins::uniform(HwpUnit::from_px(6.0)),
        ..ShapeTextBox::default()
    });

    let text_cmds = vec![PaintCommand::DrawText {
        x: 20.0,
        y: 45.0,
        text: "Clipped Shape Text".to_string(),
        font_family: "Noto Sans KR".to_string(),
        font_resource_id: None,
        font_size_px: 12.0,
        bold: true,
        italic: false,
        color: PaintColor::BLACK,
        width_px: 120.0,
        ratio_percent: 100,
        spacing_percent: 0,
        decorations: Default::default(),
        source_id: None,
        editor_only: false,
    }];
    let out = render_shape_with_clipped_text(&shape, 10.0, 10.0, text_cmds, &mut ctx);
    assert!(out.commands.iter().any(|c| matches!(
        c,
        PaintCommand::FillPath {
            brush: PaintBrush::HatchPattern { .. },
            ..
        }
    )));
    assert!(out.commands.iter().any(|c| matches!(
        c,
        PaintCommand::FillPath {
            brush: PaintBrush::LinearGradient { .. },
            ..
        }
    )));
    assert!(out.commands.iter().any(|c| matches!(
        c,
        PaintCommand::FillPath {
            brush: PaintBrush::ImagePattern { .. },
            ..
        }
    )));
    assert!(out.commands.iter().any(|c| matches!(
        c,
        PaintCommand::PushClip {
            shape: crate::paint::ClipShape::VectorPath { .. }
        }
    )));
    assert!(out.commands.iter().any(|c| matches!(
        c,
        PaintCommand::PushClip {
            shape: crate::paint::ClipShape::Rect(_)
        }
    )));
    assert!(
        matches!(out.commands.last(), Some(PaintCommand::StrokePath { .. })),
        "Shape border must render above clipped interior text"
    );

    // Clipped text filled directly with gradient brush
    let clip_text = render_clipped_text_with_brush(
        VectorPath::from_rect(0.0, 0.0, 100.0, 30.0),
        PaintBrush::linear_from_angle(
            RectPx {
                x: 0.0,
                y: 0.0,
                width: 100.0,
                height: 30.0,
            },
            0.0,
            vec![
                crate::paint::GradientStop::new(0.0, PaintColor::rgb(255, 0, 0)),
                crate::paint::GradientStop::new(1.0, PaintColor::rgb(0, 0, 255)),
            ],
        ),
        Some((StrokeStyle::solid(1.0), PaintColor::BLACK)),
    );
    assert_eq!(clip_text.len(), 5);
}
