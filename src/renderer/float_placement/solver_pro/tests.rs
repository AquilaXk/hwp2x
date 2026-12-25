//! Comprehensive unit tests for `renderer::float_placement::solver_pro` (18 tests).
//!
//! Covers:
//! - 500-box STR R-Tree query accuracy vs brute-force (rect, k-NN, radius, raycast, spatial join)
//! - Dynamic R-Tree insert/delete with quadratic split & `condense_tree` invariant verification
//! - Minkowski convex/concave outward offset, anisotropic margins, self-intersection resolution,
//!   and `Through` interior-hole wrap lanes with `TextFlowSide` filtering & hole collapse
//! - Multi-object alignment, distribution, size-matching, magnetic snap smart guides, equal-gap
//!   brackets, resize snapping, and 2D Skyline/Shelf auto-packing
//! - Hancom/Word `allow_overlap = false` convergence & loop prevention, cross-page anchor
//!   migration, `lock_anchor`, `layout_in_cell` clipping, multi-column `FloatQueue`, and
//!   end-to-end `FloatSolverPro` orchestration.

use super::*;
use std::collections::BTreeSet;

/// Deterministic 64-bit LCG for repeatable geometry benchmarks (zero external dependencies).
struct DetRng(u64);

impl DetRng {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0
    }

    fn next_f64(&mut self) -> f64 {
        let bits = self.next_u64() >> 11;
        (bits as f64) * (1.0 / ((1u64 << 53) as f64))
    }

    fn range(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (hi - lo) * self.next_f64()
    }
}

fn assert_approx(actual: f64, expected: f64, eps: f64, label: &str) {
    assert!(
        (actual - expected).abs() <= eps,
        "{label}: expected {expected}, got {actual} (diff={}, eps={eps})",
        (actual - expected).abs()
    );
}

fn make_500_boxes(seed: u64) -> Vec<(Aabb2D, u32)> {
    let mut rng = DetRng::new(seed);
    let mut boxes = Vec::with_capacity(500);
    for id in 0..500u32 {
        let x = rng.range(0.0, 900.0);
        let y = rng.range(0.0, 1400.0);
        let w = rng.range(8.0, 95.0);
        let h = rng.range(8.0, 95.0);
        boxes.push((Aabb2D::from_xywh(x, y, w, h), id));
    }
    boxes
}

#[test]
fn test_rtree_str_500_boxes_rect_query_vs_brute_force() {
    let boxes = make_500_boxes(0x5EED_1901);
    let tree = RTreeIndex::bulk_load_str(boxes.clone(), RTreeConfig::new(10, 4));
    assert_eq!(tree.len(), 500);
    assert!(tree.depth() >= 2);
    tree.validate_invariants()
        .expect("STR bulk-loaded 500-box tree must satisfy all invariants");

    let mut rng = DetRng::new(0xBEEF_1901);
    for q_idx in 0..50 {
        let qx = rng.range(-20.0, 920.0);
        let qy = rng.range(-20.0, 1420.0);
        let qw = rng.range(10.0, 260.0);
        let qh = rng.range(10.0, 260.0);
        let query = Aabb2D::from_xywh(qx, qy, qw, qh);

        let rtree_ids: BTreeSet<u32> = tree
            .query_rect(query)
            .into_iter()
            .map(|e| e.value)
            .collect();
        let brute_ids: BTreeSet<u32> = boxes
            .iter()
            .filter(|(b, _)| b.intersects(query))
            .map(|(_, id)| *id)
            .collect();

        assert_eq!(
            rtree_ids, brute_ids,
            "STR R-Tree query_rect mismatch on query #{q_idx}"
        );

        let contained_rtree: BTreeSet<u32> = tree
            .query_contained(query)
            .into_iter()
            .map(|e| e.value)
            .collect();
        let contained_brute: BTreeSet<u32> = boxes
            .iter()
            .filter(|(b, _)| query.contains_aabb(*b))
            .map(|(_, id)| *id)
            .collect();
        assert_eq!(
            contained_rtree, contained_brute,
            "STR R-Tree query_contained mismatch on query #{q_idx}"
        );
    }
}

#[test]
fn test_rtree_dynamic_insert_delete_quadratic_split_and_condense() {
    let mut tree: RTreeIndex<u32> = RTreeIndex::with_config(RTreeConfig::new(6, 2));
    let mut rng = DetRng::new(0xD1AA_2026);
    let mut live: Vec<(Aabb2D, u32)> = Vec::new();

    for id in 0..120u32 {
        let b = Aabb2D::from_xywh(
            rng.range(-50.0, 650.0),
            rng.range(-50.0, 850.0),
            rng.range(12.0, 70.0),
            rng.range(12.0, 70.0),
        );
        tree.insert(b, id);
        live.push((b, id));
    }

    assert_eq!(tree.len(), 120);
    assert!(tree.depth() >= 3);
    tree.validate_invariants()
        .expect("dynamic R-Tree must be valid after 120 quadratic-split inserts");

    // Delete 60 items (every odd ID), triggering condense_tree & orphan reinsertion.
    let mut remaining = Vec::new();
    for (b, id) in live {
        if id % 2 == 1 {
            let removed = tree.remove(b, &id);
            assert!(removed.is_some(), "expected to remove entry {id}");
        } else {
            remaining.push((b, id));
        }
    }

    assert_eq!(tree.len(), 60);
    tree.refresh_packed_bounds();
    tree.validate_invariants()
        .expect("dynamic R-Tree must remain valid after 60 deletions");

    // Verify full query parity after deletions.
    for _ in 0..25 {
        let q = Aabb2D::from_xywh(
            rng.range(-40.0, 600.0),
            rng.range(-40.0, 800.0),
            rng.range(50.0, 220.0),
            rng.range(50.0, 220.0),
        );
        let got: BTreeSet<u32> = tree.query_rect(q).into_iter().map(|e| e.value).collect();
        let expected: BTreeSet<u32> = remaining
            .iter()
            .filter(|(b, _)| b.intersects(q))
            .map(|(_, id)| *id)
            .collect();
        assert_eq!(got, expected);
    }
}

#[test]
fn test_rtree_knn_and_radius_500_boxes_vs_brute_force() {
    let boxes = make_500_boxes(0xAA55_1903);
    let tree = RTreeIndex::bulk_load_str(boxes.clone(), RTreeConfig::default());

    let query_pts = [(0.0, 0.0), (450.0, 700.0), (880.0, 1380.0), (215.5, 610.25)];

    for &(qx, qy) in &query_pts {
        let mut brute_dists: Vec<f64> = boxes
            .iter()
            .map(|(b, _)| b.min_distance_sq_to_point(qx, qy))
            .collect();
        brute_dists.sort_by(|a, b| a.total_cmp(b));

        for &k in &[1usize, 5, 25] {
            let knn = tree.nearest_k(qx, qy, k);
            assert_eq!(knn.len(), k);
            for (rank, hit) in knn.iter().enumerate() {
                assert_approx(
                    hit.distance_sq,
                    brute_dists[rank],
                    1e-9,
                    "k-NN distance_sq must match brute force",
                );
            }
        }

        // Radius query verification.
        let radius = 120.0;
        let r_hits = tree.query_radius(qx, qy, radius);
        let r_ids: BTreeSet<u32> = r_hits.iter().map(|h| h.item.value).collect();
        let brute_r_ids: BTreeSet<u32> = boxes
            .iter()
            .filter(|(b, _)| b.min_distance_sq_to_point(qx, qy) <= radius * radius + 1e-9)
            .map(|(_, id)| *id)
            .collect();
        assert_eq!(r_ids, brute_r_ids);
    }

    // Box-to-box nearest_k_to_rect check.
    let target = Aabb2D::from_xywh(300.0, 500.0, 40.0, 40.0);
    let rect_knn = tree.nearest_k_to_rect(target, 10);
    let mut brute_rect: Vec<f64> = boxes
        .iter()
        .map(|(b, _)| b.min_distance_sq_to_aabb(target))
        .collect();
    brute_rect.sort_by(|a, b| a.total_cmp(b));
    assert_eq!(rect_knn.len(), 10);
    for (i, hit) in rect_knn.iter().enumerate() {
        assert_approx(hit.distance_sq, brute_rect[i], 1e-9, "nearest_k_to_rect");
    }
}

#[test]
fn test_rtree_raycast_hit_order_and_closest() {
    let items = vec![
        (Aabb2D::from_xywh(100.0, 80.0, 40.0, 40.0), 1u32),
        (Aabb2D::from_xywh(220.0, 80.0, 40.0, 40.0), 2u32),
        (Aabb2D::from_xywh(340.0, 80.0, 40.0, 40.0), 3u32),
        (Aabb2D::from_xywh(220.0, 300.0, 40.0, 40.0), 4u32),
    ];
    let tree = RTreeIndex::bulk_load_str(items, RTreeConfig::default());

    // Horizontal ray from left hitting 1 -> 2 -> 3 in exact ascending order.
    let ray_right =
        Ray2D::new_normalized(Point2D::new(0.0, 100.0), Point2D::new(1.0, 0.0)).unwrap();
    let hits = tree.raycast(ray_right, 1000.0);
    let ids: Vec<u32> = hits.iter().map(|h| h.item.value).collect();
    assert_eq!(ids, vec![1, 2, 3]);
    assert_approx(hits[0].t_enter, 100.0, 1e-6, "hit 1 t_enter");
    assert_approx(hits[1].t_enter, 220.0, 1e-6, "hit 2 t_enter");
    assert_approx(hits[2].t_enter, 340.0, 1e-6, "hit 3 t_enter");

    let first = tree.raycast_first(ray_right, 1000.0).unwrap();
    assert_eq!(first.item.value, 1);

    // Reverse ray from right hitting 3 -> 2 -> 1.
    let ray_left =
        Ray2D::new_normalized(Point2D::new(500.0, 100.0), Point2D::new(-1.0, 0.0)).unwrap();
    let rev_ids: Vec<u32> = tree
        .raycast(ray_left, 1000.0)
        .into_iter()
        .map(|h| h.item.value)
        .collect();
    assert_eq!(rev_ids, vec![3, 2, 1]);

    // Miss ray above all boxes.
    let ray_miss = Ray2D::new_normalized(Point2D::new(0.0, 10.0), Point2D::new(1.0, 0.0)).unwrap();
    assert!(tree.raycast(ray_miss, 1000.0).is_empty());
    assert!(tree.raycast_first(ray_miss, 1000.0).is_none());
}

#[test]
fn test_rtree_find_overlapping_pairs_matches_brute_force() {
    let mut rng = DetRng::new(0xCAFE_1905);
    let mut boxes = Vec::with_capacity(150);
    for id in 0..150u32 {
        boxes.push((
            Aabb2D::from_xywh(
                rng.range(0.0, 420.0),
                rng.range(0.0, 420.0),
                rng.range(20.0, 75.0),
                rng.range(20.0, 75.0),
            ),
            id,
        ));
    }
    let tree = RTreeIndex::bulk_load_str(boxes.clone(), RTreeConfig::new(8, 3));

    let rtree_pairs: BTreeSet<(u32, u32)> = tree
        .find_overlapping_pairs(1e-6)
        .into_iter()
        .map(|(a, b)| {
            if a.value < b.value {
                (a.value, b.value)
            } else {
                (b.value, a.value)
            }
        })
        .collect();

    let mut brute_pairs: BTreeSet<(u32, u32)> = BTreeSet::new();
    for i in 0..boxes.len() {
        for j in (i + 1)..boxes.len() {
            if boxes[i].0.overlaps_strict(boxes[j].0, 1e-6) {
                brute_pairs.insert((boxes[i].1, boxes[j].1));
            }
        }
    }

    assert!(!brute_pairs.is_empty());
    assert_eq!(rtree_pairs, brute_pairs);
}

#[test]
fn test_contour_offset_convex_miter_bevel_round() {
    let rect = RectPx {
        x: 100.0,
        y: 100.0,
        width: 80.0,
        height: 60.0,
    };
    let contour = ContourPolygon::from_rect(rect);
    let margin = FloatMargins::uniform(10.0);

    // 1. Miter join on axis-aligned rectangle produces exact 100x80 expanded box.
    let miter_res = offset_contour_polygon(
        &contour,
        margin,
        ContourOffsetConfig {
            join_kind: OffsetJoinKind::Miter { limit: 4.0 },
            ..ContourOffsetConfig::default()
        },
    );
    assert_eq!(miter_res.outer_rings.len(), 1);
    assert!(!has_self_intersections(&miter_res.outer_rings[0], 1e-4));
    assert_approx(miter_res.bounds.min_x, 90.0, 1e-3, "miter min_x");
    assert_approx(miter_res.bounds.min_y, 90.0, 1e-3, "miter min_y");
    assert_approx(miter_res.bounds.max_x, 190.0, 1e-3, "miter max_x");
    assert_approx(miter_res.bounds.max_y, 170.0, 1e-3, "miter max_y");
    assert_approx(miter_res.net_area(), 100.0 * 80.0, 1.0, "miter area");

    // 2. Bevel join clips the 4 right-angle corners (area = 8000 - 4*(0.5*10*10) = 7800).
    let bevel_res = offset_contour_polygon(
        &contour,
        margin,
        ContourOffsetConfig {
            join_kind: OffsetJoinKind::Bevel,
            ..ContourOffsetConfig::default()
        },
    );
    assert_eq!(bevel_res.outer_rings.len(), 1);
    assert_eq!(bevel_res.outer_rings[0].len(), 8);
    assert_approx(bevel_res.net_area(), 7800.0, 2.0, "bevel area");

    // 3. Round join produces smooth rounded corners: area = 80*60 + 2*(80+60)*10 + PI*10^2 ~= 7914.16.
    let round_res = offset_contour_polygon(
        &contour,
        margin,
        ContourOffsetConfig {
            join_kind: OffsetJoinKind::Round { arc_segments: 8 },
            ..ContourOffsetConfig::default()
        },
    );
    assert_eq!(round_res.outer_rings.len(), 1);
    assert!(round_res.outer_rings[0].len() >= 24);
    assert!(!has_self_intersections(&round_res.outer_rings[0], 1e-4));
    let expected_round_area =
        80.0 * 60.0 + 2.0 * (80.0 + 60.0) * 10.0 + std::f64::consts::PI * 100.0;
    assert_approx(
        round_res.net_area(),
        expected_round_area,
        12.0,
        "round area",
    );
}

#[test]
fn test_contour_offset_anisotropic_margins() {
    let contour = ContourPolygon::from_rect(RectPx {
        x: 50.0,
        y: 60.0,
        width: 100.0,
        height: 80.0,
    });
    let margins = FloatMargins::new(8.0, 20.0, 4.0, 14.0);
    let res = offset_contour_polygon(&contour, margins, ContourOffsetConfig::default());

    assert_eq!(res.outer_rings.len(), 1);
    assert_approx(res.bounds.min_x, 42.0, 1e-3, "aniso left");
    assert_approx(res.bounds.max_x, 170.0, 1e-3, "aniso right");
    assert_approx(res.bounds.min_y, 56.0, 1e-3, "aniso top");
    assert_approx(res.bounds.max_y, 154.0, 1e-3, "aniso bottom");
    assert_approx(res.net_area(), 128.0 * 98.0, 1.0, "aniso area");

    // RectSupport metric on a diamond also expands cleanly without self-intersections.
    let diamond = ContourPolygon::diamond(RectPx {
        x: 100.0,
        y: 100.0,
        width: 100.0,
        height: 100.0,
    });
    let d_res = offset_contour_polygon(
        &diamond,
        margins,
        ContourOffsetConfig {
            metric: AnisotropicMetric::RectSupport,
            join_kind: OffsetJoinKind::Bevel,
            ..ContourOffsetConfig::default()
        },
    );
    assert_eq!(d_res.outer_rings.len(), 1);
    assert!(!has_self_intersections(&d_res.outer_rings[0], 1e-4));
    assert!(d_res.net_area() > 5000.0);
}

#[test]
fn test_contour_offset_concave_self_intersection_resolution() {
    // Deep C-shaped concave polygon with a narrow 16px opening between the upper and lower arms.
    // Offsetting outward by 12px causes the opposing inner walls (12 + 12 = 24 > 16) to cross!
    let c_shape = ContourPolygon::new(vec![
        (100.0, 100.0),
        (220.0, 100.0),
        (220.0, 130.0),
        (140.0, 130.0),
        (140.0, 146.0),
        (220.0, 146.0),
        (220.0, 176.0),
        (100.0, 176.0),
    ]);

    let res = offset_contour_polygon(
        &c_shape,
        FloatMargins::uniform(12.0),
        ContourOffsetConfig {
            join_kind: OffsetJoinKind::Miter { limit: 4.0 },
            resolve_intersections: true,
            ..ContourOffsetConfig::default()
        },
    );

    assert!(
        res.resolved_intersections > 0,
        "offsetting narrow 16px notch by 12px must detect & resolve self-intersections"
    );
    assert!(!res.outer_rings.is_empty());
    for ring in &res.outer_rings {
        assert!(
            !has_self_intersections(ring, 1e-3),
            "resolved outer ring must have zero self-intersections"
        );
        assert!(ring_signed_area(ring) > 0.0);
    }
    // Every original vertex must lie strictly inside the resolved outward offset contour.
    for &(vx, vy) in &c_shape.outer {
        assert!(
            res.contains_point(Point2D::new(vx, vy)),
            "original vertex ({vx}, {vy}) must lie inside outward-offset contour"
        );
    }
}

#[test]
fn test_contour_through_hole_wrap_lanes_and_text_flow_sides() {
    // Square frame [100..300] x [100..300] with an interior cutout hole [150..250] x [150..250].
    let donut = ContourPolygon::with_holes(
        vec![
            (100.0, 100.0),
            (300.0, 100.0),
            (300.0, 300.0),
            (100.0, 300.0),
        ],
        vec![vec![
            (150.0, 150.0),
            (250.0, 150.0),
            (250.0, 250.0),
            (150.0, 250.0),
        ]],
    );

    let offset = offset_contour_polygon(
        &donut,
        FloatMargins::uniform(10.0),
        ContourOffsetConfig::default(),
    );
    // Outer expands to [90..310]^2, inner hole insets to [160..240]^2 (80px wide!).
    assert_eq!(offset.outer_rings.len(), 1);
    assert_eq!(offset.hole_rings.len(), 1);
    assert_eq!(offset.collapsed_holes, 0);

    // Band across the middle of the hole (y in [190, 206]) inside column [0, 500].
    let query = WrapBandQuery::new(190.0, 206.0, 0.0, 500.0, 12.0);

    // 1. Through + BothSides -> 3 lanes: left [0, 90], hole [160, 240], right [310, 500].
    let through_both = slice_contour_wrap_lanes(
        &offset,
        FloatWrapMode::Through,
        TextFlowSide::BothSides,
        query,
    );
    assert_eq!(through_both.lanes.len(), 3);
    assert_approx(through_both.lanes[0].min_x, 0.0, 1e-2, "left lane min");
    assert_approx(through_both.lanes[0].max_x, 90.0, 1e-2, "left lane max");
    assert!(!through_both.lanes[0].inside_hole);

    assert_approx(through_both.lanes[1].min_x, 160.0, 1e-2, "hole lane min");
    assert_approx(through_both.lanes[1].max_x, 240.0, 1e-2, "hole lane max");
    assert!(
        through_both.lanes[1].inside_hole,
        "middle lane must be flagged inside_hole"
    );

    assert_approx(through_both.lanes[2].min_x, 310.0, 1e-2, "right lane min");
    assert_approx(through_both.lanes[2].max_x, 500.0, 1e-2, "right lane max");
    assert!(!through_both.lanes[2].inside_hole);

    // 2. Tight + BothSides closes the interior hole -> only 2 exterior lanes.
    let tight_both = slice_contour_wrap_lanes(
        &offset,
        FloatWrapMode::Tight,
        TextFlowSide::BothSides,
        query,
    );
    assert_eq!(tight_both.lanes.len(), 2);
    assert_approx(tight_both.lanes[0].max_x, 90.0, 1e-2, "tight left max");
    assert_approx(tight_both.lanes[1].min_x, 310.0, 1e-2, "tight right min");

    // 3. LeftOnly, RightOnly, LargestOnly filtering.
    let left_only = slice_contour_wrap_lanes(
        &offset,
        FloatWrapMode::Through,
        TextFlowSide::LeftOnly,
        query,
    );
    assert_eq!(left_only.lanes.len(), 1);
    assert_approx(left_only.lanes[0].max_x, 90.0, 1e-2, "LeftOnly");

    let right_only = slice_contour_wrap_lanes(
        &offset,
        FloatWrapMode::Through,
        TextFlowSide::RightOnly,
        query,
    );
    assert_eq!(right_only.lanes.len(), 1);
    assert_approx(right_only.lanes[0].min_x, 310.0, 1e-2, "RightOnly");

    let largest_only = slice_contour_wrap_lanes(
        &offset,
        FloatWrapMode::Through,
        TextFlowSide::LargestOnly,
        query,
    );
    assert_eq!(largest_only.lanes.len(), 1);
    assert_approx(
        largest_only.lanes[0].width(),
        190.0,
        1e-2,
        "LargestOnly picks right 190px lane",
    );
}

#[test]
fn test_contour_through_hole_collapses_when_margin_exceeds_half_width() {
    // Frame with a 40x40 interior hole [130..170]^2; margin 25 > 40/2 collapses the hole completely.
    let small_hole = ContourPolygon::with_holes(
        vec![
            (100.0, 100.0),
            (200.0, 100.0),
            (200.0, 200.0),
            (100.0, 200.0),
        ],
        vec![vec![
            (130.0, 130.0),
            (170.0, 130.0),
            (170.0, 170.0),
            (130.0, 170.0),
        ]],
    );

    let offset = offset_contour_polygon(
        &small_hole,
        FloatMargins::uniform(25.0),
        ContourOffsetConfig::default(),
    );
    assert_eq!(offset.outer_rings.len(), 1);
    assert!(
        offset.hole_rings.is_empty(),
        "40px hole inset by 25px must collapse completely with no inverted phantom hole"
    );
    assert_eq!(offset.collapsed_holes, 1);

    let slice = slice_contour_wrap_lanes(
        &offset,
        FloatWrapMode::Through,
        TextFlowSide::BothSides,
        WrapBandQuery::new(145.0, 155.0, 0.0, 400.0, 10.0),
    );
    assert_eq!(slice.lanes.len(), 2);
    assert!(slice.lanes.iter().all(|l| !l.inside_hole));
}

#[test]
fn test_magnetic_align_all_six_modes_and_targets() {
    let items = vec![
        (
            FloatItemId(1),
            RectPx {
                x: 20.0,
                y: 30.0,
                width: 40.0,
                height: 20.0,
            },
        ),
        (
            FloatItemId(2),
            RectPx {
                x: 100.0,
                y: 80.0,
                width: 60.0,
                height: 50.0,
            },
        ),
        (
            FloatItemId(3),
            RectPx {
                x: 180.0,
                y: 160.0,
                width: 30.0,
                height: 40.0,
            },
        ),
    ];

    // Selection bounds: x in [20, 210] (cx=115), y in [30, 200] (cy=115).
    for mode in [
        AlignMode::Left,
        AlignMode::CenterH,
        AlignMode::Right,
        AlignMode::Top,
        AlignMode::MiddleV,
        AlignMode::Bottom,
    ] {
        let aligned = align_items(&items, mode, AlignTarget::SelectionBounds);
        assert_eq!(aligned.len(), 3);
        for (a, (_, orig)) in aligned.iter().zip(items.iter()) {
            // Dimensions strictly preserved.
            assert_approx(a.updated.width, orig.width, 1e-9, "align preserves width");
            assert_approx(
                a.updated.height,
                orig.height,
                1e-9,
                "align preserves height",
            );
            match mode {
                AlignMode::Left => assert_approx(a.updated.x, 20.0, 1e-9, "AlignLeft"),
                AlignMode::CenterH => assert_approx(
                    a.updated.x + a.updated.width * 0.5,
                    115.0,
                    1e-9,
                    "AlignCenterH",
                ),
                AlignMode::Right => {
                    assert_approx(a.updated.x + a.updated.width, 210.0, 1e-9, "AlignRight")
                }
                AlignMode::Top => assert_approx(a.updated.y, 30.0, 1e-9, "AlignTop"),
                AlignMode::MiddleV => assert_approx(
                    a.updated.y + a.updated.height * 0.5,
                    115.0,
                    1e-9,
                    "AlignMiddleV",
                ),
                AlignMode::Bottom => {
                    assert_approx(a.updated.y + a.updated.height, 200.0, 1e-9, "AlignBottom")
                }
            }
        }
    }

    // KeyObject alignment leaves key object stationary.
    let key_aligned = align_items(
        &items,
        AlignMode::Left,
        AlignTarget::KeyObject(FloatItemId(2)),
    );
    assert_approx(key_aligned[1].delta.dx, 0.0, 1e-9, "key object stays still");
    assert_approx(key_aligned[0].updated.x, 100.0, 1e-9, "aligned to key left");
    assert_approx(key_aligned[2].updated.x, 100.0, 1e-9, "aligned to key left");

    // Container alignment against page margins.
    let page = RectPx {
        x: 50.0,
        y: 50.0,
        width: 500.0,
        height: 700.0,
    };
    let page_right = align_items(&items, AlignMode::Right, AlignTarget::Container(page));
    for r in &page_right {
        assert_approx(
            r.updated.x + r.updated.width,
            550.0,
            1e-9,
            "page right margin",
        );
    }
}

#[test]
fn test_magnetic_distribute_positions_gaps_and_size_match() {
    let items = vec![
        (
            FloatItemId(1),
            RectPx {
                x: 10.0,
                y: 20.0,
                width: 40.0,
                height: 30.0,
            },
        ),
        (
            FloatItemId(2),
            RectPx {
                x: 70.0,
                y: 90.0,
                width: 60.0,
                height: 50.0,
            },
        ),
        (
            FloatItemId(3),
            RectPx {
                x: 200.0,
                y: 220.0,
                width: 50.0,
                height: 40.0,
            },
        ),
        (
            FloatItemId(4),
            RectPx {
                x: 310.0,
                y: 360.0,
                width: 30.0,
                height: 20.0,
            },
        ),
    ];

    // Equal horizontal clear gaps: span [10, 340] = 330, total width = 180 -> 3 gaps of 50px each!
    let h_gaps = distribute_items(&items, DistributeMode::HorizontalGaps);
    for w in h_gaps.windows(2) {
        let gap = w[1].updated.x - (w[0].updated.x + w[0].updated.width);
        assert_approx(gap, 50.0, 1e-6, "equal horizontal clear gap");
    }

    // Equal vertical clear gaps: span [20, 380] = 360, total height = 140 -> 3 gaps of 73.333...
    let v_gaps = distribute_items(&items, DistributeMode::VerticalGaps);
    let expected_v_gap = (360.0 - 140.0) / 3.0;
    for w in v_gaps.windows(2) {
        let gap = w[1].updated.y - (w[0].updated.y + w[0].updated.height);
        assert_approx(gap, expected_v_gap, 1e-6, "equal vertical clear gap");
    }

    // Fixed horizontal gap of 12px.
    let fixed = distribute_items(&items, DistributeMode::HorizontalFixedGap(12.0));
    for w in fixed.windows(2) {
        let gap = w[1].updated.x - (w[0].updated.x + w[0].updated.width);
        assert_approx(gap, 12.0, 1e-6, "fixed 12px horizontal gap");
    }

    // Equal horizontal centers.
    let h_centers = distribute_items(&items, DistributeMode::HorizontalCenters);
    let c0 = h_centers[0].updated.x + h_centers[0].updated.width * 0.5;
    let c1 = h_centers[1].updated.x + h_centers[1].updated.width * 0.5;
    let c2 = h_centers[2].updated.x + h_centers[2].updated.width * 0.5;
    let c3 = h_centers[3].updated.x + h_centers[3].updated.width * 0.5;
    assert_approx(c1 - c0, c2 - c1, 1e-6, "center spacing 0-1 == 1-2");
    assert_approx(c2 - c1, c3 - c2, 1e-6, "center spacing 1-2 == 2-3");

    // Size matching to Max width & Average height.
    let matched_w = match_item_sizes(&items, SizeMatchMode::Width, SizeMatchTarget::Max);
    assert!(
        matched_w
            .iter()
            .all(|r| (r.updated.width - 60.0).abs() < 1e-9)
    );

    let matched_h = match_item_sizes(&items, SizeMatchMode::Height, SizeMatchTarget::Average);
    assert!(
        matched_h
            .iter()
            .all(|r| (r.updated.height - 35.0).abs() < 1e-9)
    );
}

#[test]
fn test_magnetic_snap_margins_column_gutters_baseline_and_neighbors() {
    let frame = PageLayoutFrame::multi_column(
        0,
        RectPx {
            x: 0.0,
            y: 0.0,
            width: 600.0,
            height: 800.0,
        },
        RectPx {
            x: 50.0,
            y: 60.0,
            width: 500.0,
            height: 680.0,
        },
        2,
        20.0,
    );
    // Columns: col0 = [50..290], gutter midline = 300, col1 = [310..550].
    let cols: Vec<RectPx> = frame.columns.iter().map(|c| c.rect).collect();
    let neighbors = vec![(
        FloatItemId(10),
        RectPx {
            x: 120.0,
            y: 200.0,
            width: 80.0,
            height: 60.0,
        },
    )];
    let env = SnapEnvironment::new(frame.paper_rect, frame.page_rect, cols, neighbors)
        .with_baseline_grid(60.0, 16.0);
    let cfg = MagneticSnapConfig::default();

    // 1. Snap left edge to page margin (x=50) and top edge to baseline grid (60 + 4*16 = 124).
    let out_margin = snap_drag_rect(
        &env,
        cfg,
        FloatItemId(1),
        RectPx {
            x: 53.0,
            y: 126.0,
            width: 80.0,
            height: 40.0,
        },
    );
    assert!(out_margin.snapped_x && out_margin.snapped_y);
    assert_approx(out_margin.snapped.x, 50.0, 1e-6, "snap to page left margin");
    assert_approx(out_margin.delta.dx, -3.0, 1e-6, "exact dx");
    assert_approx(out_margin.snapped.y, 124.0, 1e-6, "snap to baseline grid");
    assert_approx(out_margin.delta.dy, -2.0, 1e-6, "exact dy");
    assert!(
        out_margin
            .guides
            .iter()
            .any(|g| g.kind == SmartGuideKind::PageMargin && g.axis == SmartGuideAxis::Vertical)
    );
    assert!(
        out_margin
            .guides
            .iter()
            .any(|g| g.kind == SmartGuideKind::BaselineGrid && g.axis == SmartGuideAxis::Horizontal)
    );

    // 2. Snap center to column gutter midline (x = 300).
    let out_gutter = snap_drag_rect(
        &env,
        MagneticSnapConfig {
            snap_horz_grid: false,
            snap_page_center: false,
            ..cfg
        },
        FloatItemId(1),
        RectPx {
            x: 262.0, // center = 302 -> 2px from gutter midline 300
            y: 400.0,
            width: 80.0,
            height: 40.0,
        },
    );
    assert!(out_gutter.snapped_x);
    assert_approx(
        out_gutter.snapped.x + 40.0,
        300.0,
        1e-6,
        "center snapped to column gutter",
    );
    assert!(
        out_gutter
            .guides
            .iter()
            .any(|g| g.kind == SmartGuideKind::ColumnGutter)
    );

    // 3. Snap to neighbor edge (x=120) and neighbor vertical center (y=230).
    let out_neighbor = snap_drag_rect(
        &env,
        cfg,
        FloatItemId(1),
        RectPx {
            x: 122.5,
            y: 211.0, // center = 231 -> 1px from neighbor center 230
            width: 50.0,
            height: 40.0,
        },
    );
    assert_approx(
        out_neighbor.snapped.x,
        120.0,
        1e-6,
        "snap to neighbor left edge",
    );
    assert_approx(
        out_neighbor.snapped.y + 20.0,
        230.0,
        1e-6,
        "snap to neighbor center Y",
    );
    assert!(
        out_neighbor
            .guides
            .iter()
            .any(|g| g.kind == SmartGuideKind::NeighborEdge && g.source_id == Some(FloatItemId(10)))
    );
    assert!(
        out_neighbor
            .guides
            .iter()
            .any(|g| g.kind == SmartGuideKind::NeighborCenter
                && g.source_id == Some(FloatItemId(10)))
    );
}

#[test]
fn test_magnetic_resize_snap_aspect_lock_and_equal_spacing_brackets() {
    let paper = RectPx {
        x: 0.0,
        y: 0.0,
        width: 600.0,
        height: 800.0,
    };
    let page = RectPx {
        x: 40.0,
        y: 40.0,
        width: 520.0,
        height: 720.0,
    };
    let neighbors = vec![
        (
            FloatItemId(1),
            RectPx {
                x: 60.0,
                y: 120.0,
                width: 60.0,
                height: 60.0,
            },
        ),
        (
            FloatItemId(2),
            RectPx {
                x: 160.0,
                y: 120.0,
                width: 60.0,
                height: 60.0,
            },
        ),
    ];
    let env = SnapEnvironment::new(paper, page, vec![page], neighbors);

    // Drag item #3 near x=262 (gap between #1 and #2 is 40px -> equal gap places #3 at x=260!).
    let eq_cfg = MagneticSnapConfig {
        snap_horz_grid: false,
        snap_baseline_grid: false,
        ..MagneticSnapConfig::default()
    };
    let drag_res = snap_drag_rect(
        &env,
        eq_cfg,
        FloatItemId(3),
        RectPx {
            x: 262.0,
            y: 121.0,
            width: 60.0,
            height: 60.0,
        },
    );
    assert!(drag_res.snapped_x);
    assert_approx(drag_res.snapped.x, 260.0, 1e-6, "equal-spacing snap X");
    assert_eq!(drag_res.gap_brackets.len(), 1);
    assert_approx(
        drag_res.gap_brackets[0].gap_px,
        40.0,
        1e-4,
        "equal gap bracket = 40px",
    );

    // Resize handle East snapping to page right margin (x=560) with 2:1 aspect lock.
    let resize_res = snap_resize_rect(
        &env,
        eq_cfg,
        ResizeSnapRequest {
            id: FloatItemId(9),
            original: RectPx {
                x: 360.0,
                y: 300.0,
                width: 160.0,
                height: 80.0,
            },
            proposed: RectPx {
                x: 360.0,
                y: 300.0,
                width: 197.0, // right = 557 -> 3px from page right margin 560
                height: 80.0,
            },
            handle: ResizeHandleKind::East,
            lock_aspect_ratio: true,
            min_width: 20.0,
            min_height: 20.0,
        },
    );
    assert!(resize_res.snapped_x);
    assert_approx(
        resize_res.snapped.width,
        200.0,
        1e-6,
        "East snapped to width 200",
    );
    assert_approx(
        resize_res.snapped.height,
        100.0,
        1e-6,
        "2:1 aspect ratio locked height 100",
    );
}

#[test]
fn test_skyline_and_shelf_auto_pack_non_overlapping() {
    let container = RectPx {
        x: 40.0,
        y: 40.0,
        width: 480.0,
        height: 700.0,
    };
    let mut rng = DetRng::new(0x5A11_1915);
    // 30 heavily overlapping floats all piled near the top-left corner.
    let mut items = Vec::with_capacity(30);
    for id in 0..30u32 {
        items.push((
            FloatItemId(id),
            RectPx {
                x: 50.0 + rng.range(0.0, 20.0),
                y: 50.0 + rng.range(0.0, 20.0),
                width: rng.range(45.0, 140.0),
                height: rng.range(35.0, 110.0),
            },
        ));
    }

    for algo in [
        PackAlgorithm::SkylineTopLeft,
        PackAlgorithm::ShelfBestHeight,
        PackAlgorithm::ShelfNextFit,
    ] {
        let res = auto_pack_floats(
            container,
            &items,
            AutoPackConfig {
                algorithm: algo,
                sort: PackSortHeuristic::HeightDesc,
                gap_x: 6.0,
                gap_y: 6.0,
            },
        );
        assert_eq!(res.placements.len(), 30);
        assert!(res.packing_efficiency > 0.35);

        // Verify zero pairwise overlaps and horizontal containment for every packed item.
        for i in 0..res.placements.len() {
            let a = res.placements[i].packed;
            assert!(a.x >= container.x - 1e-6);
            assert!(a.x + a.width <= container.x + container.width + 1e-6);
            assert_approx(
                a.width,
                res.placements[i].original.width,
                1e-9,
                "width kept",
            );
            assert_approx(
                a.height,
                res.placements[i].original.height,
                1e-9,
                "height kept",
            );
            let ab = Aabb2D::from_rect_px(a);
            for b in res.placements.iter().skip(i + 1) {
                assert!(
                    !ab.overlaps_strict(Aabb2D::from_rect_px(b.packed), 1e-4),
                    "packed items {:?} and {:?} must not overlap under {algo:?}",
                    res.placements[i].id,
                    b.id
                );
            }
        }
    }
}

#[test]
fn test_allow_overlap_false_convergence_and_loop_prevention() {
    let page = PageLayoutFrame::single_column(0, 600.0, 760.0, 50.0);
    // Usable page height = 660px. Stack 25 overlapping 120x60 floats at the exact same (100, 100)!
    let mut specs = Vec::new();
    for id in 0..25u32 {
        let mut s = FloatItemSpec::new(
            FloatItemId(id),
            RectPx {
                x: 100.0,
                y: 100.0,
                width: 120.0,
                height: 60.0,
            },
        );
        s.allow_overlap = false;
        s.wrap_margins = FloatMargins::uniform(4.0);
        specs.push(s);
    }
    // Add a BehindText float at the same spot — must NOT participate in overlap displacement.
    let mut bg = FloatItemSpec::new(
        FloatItemId(999),
        RectPx {
            x: 100.0,
            y: 100.0,
            width: 200.0,
            height: 200.0,
        },
    );
    bg.wrap_mode = FloatWrapMode::BehindText;
    bg.allow_overlap = false;
    specs.push(bg);

    let cfg = AnchorMigrationConfig {
        max_overlap_iterations: 64,
        max_extra_flush_pages: 6,
        min_separation_px: 2.0,
        ..AnchorMigrationConfig::default()
    };
    let solver = AnchorMigrationSolver::new(cfg);
    let res = solver.solve(&[page], &specs, &[]);

    assert_eq!(res.placements.len(), 26);
    assert!(
        res.convergence.converged_zero_overlap,
        "all 25 allow_overlap=false floats must converge with zero pairwise overlap"
    );
    assert!(
        res.convergence.max_iterations_single_item <= cfg.max_overlap_iterations,
        "iterations must stay strictly bounded"
    );
    assert!(
        res.total_pages >= 2,
        "25 x 68px tall stacked floats must migrate across multiple pages"
    );
    assert!(res.convergence.displaced_count >= 15);
    assert!(res.convergence.migrated_count >= 10);

    // BehindText float stayed untouched at (100, 100) on page 0.
    let bg_pl = res
        .placements
        .iter()
        .find(|p| p.id == FloatItemId(999))
        .unwrap();
    assert_eq!(bg_pl.page_index, 0);
    assert_approx(
        bg_pl.rect.y,
        100.0,
        1e-6,
        "BehindText float must not be pushed",
    );
}

#[test]
fn test_cross_page_anchor_migration_lock_anchor_and_layout_in_cell() {
    let page0 = PageLayoutFrame::single_column(0, 600.0, 800.0, 50.0);
    let page1 = PageLayoutFrame::single_column(1, 600.0, 800.0, 50.0);

    // 1. Float #1 anchored to para 10 (originally on page 0 at y=600) — para 10 reflows to page 1!
    let f_migrate = FloatItemSpec::new(
        FloatItemId(1),
        RectPx {
            x: 80.0,
            y: 620.0,
            width: 100.0,
            height: 80.0,
        },
    )
    .with_page(0, 0)
    .with_anchor(10, 600.0, false);

    // 2. Float #2 has lock_anchor = true on page 0 near the bottom, colliding with blocker #3.
    //    Because lock_anchor = true, collision cannot detach it onto page 1 — it stays on page 0!
    let f_blocker = FloatItemSpec::new(
        FloatItemId(3),
        RectPx {
            x: 300.0,
            y: 660.0,
            width: 120.0,
            height: 80.0,
        },
    )
    .with_page(0, 0);

    let f_locked = FloatItemSpec::new(
        FloatItemId(2),
        RectPx {
            x: 300.0,
            y: 670.0,
            width: 120.0,
            height: 70.0,
        },
    )
    .with_page(0, 0)
    .with_anchor(20, 660.0, true);

    // 3. Float #4 has layout_in_cell = true inside a 100x80 cell, with an oversized 140x110 rect.
    //    Must clip strictly inside cell_bounds and NOT collide with page-level floats!
    let cell_rect = RectPx {
        x: 60.0,
        y: 100.0,
        width: 100.0,
        height: 80.0,
    };
    let f_in_cell = FloatItemSpec::new(
        FloatItemId(4),
        RectPx {
            x: 40.0,
            y: 90.0,
            width: 140.0,
            height: 110.0,
        },
    )
    .with_page(0, 0)
    .with_cell(77, cell_rect);

    let anchors = vec![
        ParagraphAnchorState {
            para_id: 10,
            page_index: 1,
            column_index: 0,
            para_rect: RectPx {
                x: 50.0,
                y: 80.0,
                width: 500.0,
                height: 40.0,
            },
            line_rect: RectPx {
                x: 50.0,
                y: 80.0,
                width: 500.0,
                height: 16.0,
            },
            cell_bounds: None,
            cell_id: None,
        },
        ParagraphAnchorState {
            para_id: 20,
            page_index: 0,
            column_index: 0,
            para_rect: RectPx {
                x: 50.0,
                y: 660.0,
                width: 500.0,
                height: 40.0,
            },
            line_rect: RectPx {
                x: 50.0,
                y: 660.0,
                width: 500.0,
                height: 16.0,
            },
            cell_bounds: None,
            cell_id: None,
        },
    ];

    let solver = AnchorMigrationSolver::new(AnchorMigrationConfig::default());
    let res = solver.solve(
        &[page0, page1],
        &[f_migrate, f_blocker, f_locked, f_in_cell],
        &anchors,
    );

    // Float #1 migrated from page 0 -> page 1 with AnchorParagraphMoved event.
    let p1 = res
        .placements
        .iter()
        .find(|p| p.id == FloatItemId(1))
        .unwrap();
    assert_eq!(p1.page_index, 1);
    assert_eq!(p1.migrated_from_page, Some(0));
    assert_approx(
        p1.rect.y,
        100.0,
        1e-6,
        "relative offset +20px preserved on page 1",
    );
    assert!(res.migrations.iter().any(|m| {
        m.item_id == FloatItemId(1)
            && m.from_page == 0
            && m.to_page == 1
            && m.reason == MigrationReason::AnchorParagraphMoved
    }));

    // Float #2 stayed locked on page 0 despite collision push near bottom.
    let p2 = res
        .placements
        .iter()
        .find(|p| p.id == FloatItemId(2))
        .unwrap();
    assert_eq!(p2.page_index, 0);
    assert!(p2.lock_anchor);

    // Float #4 was strictly clipped inside its 100x80 cell bounds.
    let p4 = res
        .placements
        .iter()
        .find(|p| p.id == FloatItemId(4))
        .unwrap();
    assert!(p4.clipped_to_cell);
    assert!(p4.layout_in_cell);
    assert_approx(p4.rect.x, 60.0, 1e-6, "clipped cell x");
    assert_approx(p4.rect.y, 100.0, 1e-6, "clipped cell y");
    assert_approx(p4.rect.width, 100.0, 1e-6, "clipped cell width");
    assert_approx(p4.rect.height, 80.0, 1e-6, "clipped cell height");
}

#[test]
fn test_multi_column_top_bottom_float_queues_and_end_to_end_solver_pro() {
    let mut page0 = PageLayoutFrame::multi_column(
        0,
        RectPx {
            x: 0.0,
            y: 0.0,
            width: 600.0,
            height: 700.0,
        },
        RectPx {
            x: 40.0,
            y: 40.0,
            width: 520.0,
            height: 620.0,
        },
        2,
        20.0,
    );
    // Reserve 50px footnote area at bottom of column 1.
    page0.columns[1].footnote_reserved_height = 50.0;

    // Queue 1 spanning top float + 3 top floats in col 0 (exceeding 45% single-page top budget!)
    // + 1 bottom float in col 1 (must clear the 50px footnote area!) + 1 Tight diamond inline float.
    let span_top = FloatItemSpec::new(
        FloatItemId(100),
        RectPx {
            x: 40.0,
            y: 40.0,
            width: 500.0,
            height: 80.0,
        },
    )
    .with_queue_zone(FloatQueueZone::SpanningTop, 10);

    let top_a = FloatItemSpec::new(
        FloatItemId(101),
        RectPx {
            x: 40.0,
            y: 40.0,
            width: 240.0,
            height: 130.0,
        },
    )
    .with_page(0, 0)
    .with_queue_zone(FloatQueueZone::Top, 5);

    let top_b = FloatItemSpec::new(
        FloatItemId(102),
        RectPx {
            x: 40.0,
            y: 40.0,
            width: 240.0,
            height: 130.0,
        },
    )
    .with_page(0, 0)
    .with_queue_zone(FloatQueueZone::Top, 4);

    let top_c = FloatItemSpec::new(
        FloatItemId(103),
        RectPx {
            x: 40.0,
            y: 40.0,
            width: 240.0,
            height: 130.0,
        },
    )
    .with_page(0, 0)
    .with_queue_zone(FloatQueueZone::Top, 3);

    let bot_col1 = FloatItemSpec::new(
        FloatItemId(104),
        RectPx {
            x: 310.0,
            y: 400.0,
            width: 240.0,
            height: 90.0,
        },
    )
    .with_page(0, 1)
    .with_queue_zone(FloatQueueZone::Bottom, 5);

    let diamond_rect = RectPx {
        x: 340.0,
        y: 260.0,
        width: 120.0,
        height: 120.0,
    };
    let tight_diamond = FloatItemSpec::new(FloatItemId(105), diamond_rect)
        .with_page(0, 1)
        .with_wrap(
            FloatWrapMode::Tight,
            TextFlowSide::BothSides,
            FloatMargins::uniform(6.0),
        )
        .with_contour(ContourPolygon::diamond(diamond_rect));

    let solver = FloatSolverPro::new(FloatSolverProConfig::default());
    let layout = solver.solve_single_page(
        &page0,
        &[span_top, top_a, top_b, top_c, bot_col1, tight_diamond],
    );

    assert_eq!(layout.placements.len(), 6);
    assert!(
        layout.diagnostics.convergence.converged_zero_overlap,
        "end-to-end layout must converge with zero overlap"
    );
    // Overflowed top float(s) must have flushed onto page 1 automatically.
    assert!(layout.diagnostics.total_pages >= 2);
    let p103 = layout.get(FloatItemId(103)).unwrap();
    assert!(
        p103.page_index >= 1,
        "third 130px top float exceeds 45% budget and must defer to next page"
    );

    // Bottom float in col 1 must sit strictly above column 1's 50px footnote + clearance.
    let p104 = layout.get(FloatItemId(104)).unwrap();
    let fn_top = page0.effective_column_bottom(1, DEFAULT_FOOTNOTE_CLEARANCE_PX);
    assert!(
        p104.exclusion_rect.y + p104.exclusion_rect.height <= fn_top + 1e-4,
        "bottom float must stay above column 1 footnote area"
    );

    // Topmost hit-test on page 0 hits the Tight diamond center (400, 320).
    let hit = layout.hit_test_topmost(0, 400.0, 320.0).unwrap();
    assert_eq!(hit.id, FloatItemId(105));

    // Exact wrap-lane query across the narrow tip of the diamond leaves wider lanes than its equator.
    let col1 = page0.column_rect(1);
    let tip_lanes = layout.query_wrap_lanes(0, 262.0, 270.0, col1.x, col1.x + col1.width);
    let mid_lanes = layout.query_wrap_lanes(0, 315.0, 325.0, col1.x, col1.x + col1.width);
    let tip_width: f64 = tip_lanes.lanes.iter().map(|l| l.width()).sum();
    let mid_width: f64 = mid_lanes.lanes.iter().map(|l| l.width()).sum();
    assert!(
        tip_width > mid_width + 30.0,
        "Tight diamond wrap must open wider text lanes near tip ({tip_width}) than equator ({mid_width})"
    );

    // Interoperability: export page 0 to crate FloatExclusionField cleanly.
    let excl_field = layout.to_exclusion_field(0);
    assert!(!excl_field.is_empty());
    assert!(layout.page_rtree(0).unwrap().validate_invariants().is_ok());
}
