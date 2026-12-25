//! Deterministic Binary `H2PS` Scene Snapshot Recorder, Multi-Frame Replayer & Complexity Profiler.
//!
//! Provides:
//! - Compact, strictly deterministic binary `H2PS` encoding and decoding for both [`SceneLayerTree`]
//!   and [`RetainedSceneGraph`], using unsigned/ZigZag LEB128 varints, deterministic string /
//!   color / transform / font-style interning tables, and trailing IEEE 802.3 CRC-32 verification.
//! - Multi-frame keyframe + delta replay trace recording ([`SnapshotTraceRecorder`]) and
//!   random-access step-by-step replaying ([`SnapshotTraceReplayer`]) for visual debugging.
//! - Coarse coverage-grid overdraw & scene complexity profiling ([`profile_scene_tree`],
//!   [`profile_retained_graph`]) reporting overdraw factor, peak overdraw, draw-call count,
//!   clip/transform/opacity stack depths, and glyph density.

use crate::paint::capabilities::RenderProfile;
use crate::paint::commands::{
    GradientStop, ImageEffectSpec, LinkAnnotation, LinkTarget, OverlineSpec, PaintBrush,
    PaintColor, PaintCommand, PathVerb, RotatedText, RubyRun, StrikeoutSpec, StrokeStyle,
    SymMarkPosition, TextDecorations, TextShadow, UnderlineSpec, VectorPath,
};
use crate::paint::optimize::{command_tile_bounds, rect_intersection, rect_is_finite};
use crate::paint::rect_px;
use crate::paint::resources::{FontResourceId, ImageResourceId};
use crate::paint::scene_pro::retained_diff::{
    MerkleDiffConfig, apply_diff_patch, diff_retained_graphs,
};
use crate::paint::scene_pro::{
    NodeKey, RetainedNode, RetainedNodeKind, RetainedSceneGraph, SceneDiffPatch, SceneMutation,
    SceneProError, SceneProResult, blend_mode_to_u8, border_style_to_u8, canonical_f32_bits,
    canonical_f64_bits, control_mark_to_u8, emboss_mode_to_u8, fill_rule_to_u8, hatch_style_to_u8,
    image_effect_kind_to_u8, image_fill_mode_to_u8, intersect_opt_clip_shape, line_cap_to_u8,
    line_join_to_u8, paint_plane_to_u8, render_profile_to_u8, ruby_align_to_u8, ruby_pos_to_u8,
    semantic_role_to_u8, spread_mode_to_u8, strikeout_style_to_u8, sym_mark_kind_to_u8,
    text_outline_to_u8, text_shadow_kind_to_u8, u8_to_blend_mode, u8_to_border_style,
    u8_to_control_mark, u8_to_emboss_mode, u8_to_fill_rule, u8_to_hatch_style,
    u8_to_image_effect_kind, u8_to_image_fill_mode, u8_to_line_cap, u8_to_line_join,
    u8_to_paint_plane, u8_to_render_profile, u8_to_ruby_align, u8_to_ruby_pos, u8_to_semantic_role,
    u8_to_spread_mode, u8_to_strikeout_style, u8_to_sym_mark_kind, u8_to_text_outline,
    u8_to_text_shadow_kind, u8_to_underline_pos, u8_to_underline_style, underline_pos_to_u8,
    underline_style_to_u8,
};
use crate::paint::text_source::TextSourceId;
use crate::paint::tree::{
    BlendMode, ClipShape, GroupMetadata, LayerNode, PaintPlane, PlaneLayer, SceneLayerTree,
    Transform2D, is_command_editor_only,
};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// 4-byte binary magic header for Hancom Paint Scene Snapshot (`H2PS`).
pub const H2PS_MAGIC: [u8; 4] = *b"H2PS";
/// Current binary wire format version for `H2PS`.
pub const H2PS_VERSION: u16 = 1;

/// Flag bit indicating the snapshot payload contains a serialized [`SceneLayerTree`].
pub const H2PS_FLAG_HAS_TREE: u16 = 1 << 0;
/// Flag bit indicating the snapshot payload contains a serialized [`RetainedSceneGraph`].
pub const H2PS_FLAG_HAS_GRAPH: u16 = 1 << 1;
/// Flag bit indicating the snapshot payload is a multi-frame replay trace.
pub const H2PS_FLAG_MULTI_FRAME: u16 = 1 << 2;
/// Flag bit indicating the snapshot payload includes a [`SceneComplexityProfile`].
pub const H2PS_FLAG_HAS_PROFILE: u16 = 1 << 3;

/// Hard upper bound on decoded collection counts to prevent OOM on corrupted/malicious payloads.
const MAX_DECODE_COUNT: usize = 4_000_000;

/// Compile-time IEEE 802.3 CRC-32 lookup table (reflected polynomial `0xEDB88320`).
const CRC32_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0usize;
        while bit < 8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
};

/// Compute standard IEEE 802.3 CRC-32 checksum over `data`.
pub fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        let idx = ((crc ^ u32::from(byte)) & 0xFF) as usize;
        crc = (crc >> 8) ^ CRC32_TABLE[idx];
    }
    !crc
}

/// Decoded header metadata of an `H2PS` binary snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct H2psHeader {
    pub version: u16,
    pub flags: u16,
    pub revision: u64,
    pub page_index: usize,
    pub width_px: f64,
    pub height_px: f64,
    pub profile: RenderProfile,
}

/// Interning deduplication & binary footprint telemetry for a decoded or encoded `H2PS` frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct H2psInternStats {
    pub unique_strings: usize,
    pub unique_colors: usize,
    pub unique_transforms: usize,
    pub unique_fonts: usize,
    pub total_bytes: usize,
    pub crc32: u32,
}

/// Combined decode result returned by [`decode_h2ps_snapshot`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct H2psDecodeResult {
    pub header: H2psHeader,
    pub intern_stats: H2psInternStats,
    pub scene_tree: Option<SceneLayerTree>,
    pub retained_graph: Option<RetainedSceneGraph>,
    pub complexity_profile: Option<SceneComplexityProfile>,
}

// ============================================================================
// Public Single-Frame H2PS Encode / Decode APIs
// ============================================================================

/// Encode a Paint IR v2 [`SceneLayerTree`] into a compact deterministic `H2PS` binary frame
/// with varints, string/color/transform/font interning, and IEEE CRC-32 trailer.
pub fn encode_h2ps_tree(tree: &SceneLayerTree) -> Vec<u8> {
    encode_h2ps_snapshot(Some(tree), None, None)
}

/// Decode a [`SceneLayerTree`] from an `H2PS` binary frame, verifying magic, version, and CRC-32.
pub fn decode_h2ps_tree(bytes: &[u8]) -> SceneProResult<SceneLayerTree> {
    let decoded = decode_h2ps_snapshot(bytes)?;
    if let Some(tree) = decoded.scene_tree {
        Ok(tree)
    } else if let Some(graph) = decoded.retained_graph {
        Ok(graph.to_scene_tree())
    } else {
        Err(SceneProError::MalformedSnapshot(
            "H2PS frame contains neither SceneLayerTree nor RetainedSceneGraph".to_string(),
        ))
    }
}

/// Encode a [`RetainedSceneGraph`] (preserving exact [`NodeKey`]s, versions, and Merkle hash)
/// into a compact deterministic `H2PS` binary frame.
pub fn encode_h2ps_graph(graph: &RetainedSceneGraph) -> Vec<u8> {
    encode_h2ps_snapshot(None, Some(graph), None)
}

/// Decode a [`RetainedSceneGraph`] from an `H2PS` binary frame, verifying CRC-32 and Merkle hash.
pub fn decode_h2ps_graph(bytes: &[u8]) -> SceneProResult<RetainedSceneGraph> {
    let decoded = decode_h2ps_snapshot(bytes)?;
    if let Some(graph) = decoded.retained_graph {
        Ok(graph)
    } else if let Some(tree) = decoded.scene_tree {
        Ok(RetainedSceneGraph::from_scene_tree(&tree))
    } else {
        Err(SceneProError::MalformedSnapshot(
            "H2PS frame contains neither RetainedSceneGraph nor SceneLayerTree".to_string(),
        ))
    }
}

/// Encode any combination of [`SceneLayerTree`], [`RetainedSceneGraph`], and
/// [`SceneComplexityProfile`] into a single `H2PS` binary snapshot.
pub fn encode_h2ps_snapshot(
    tree: Option<&SceneLayerTree>,
    graph: Option<&RetainedSceneGraph>,
    profile: Option<&SceneComplexityProfile>,
) -> Vec<u8> {
    let mut flags = 0u16;
    if tree.is_some() {
        flags |= H2PS_FLAG_HAS_TREE;
    }
    if graph.is_some() {
        flags |= H2PS_FLAG_HAS_GRAPH;
    }
    if profile.is_some() {
        flags |= H2PS_FLAG_HAS_PROFILE;
    }

    let header = if let Some(g) = graph {
        H2psHeader {
            version: H2PS_VERSION,
            flags,
            revision: g.revision,
            page_index: g.page_index,
            width_px: g.width_px,
            height_px: g.height_px,
            profile: g.profile,
        }
    } else if let Some(t) = tree {
        H2psHeader {
            version: H2PS_VERSION,
            flags,
            revision: t.revision,
            page_index: t.page_index,
            width_px: t.width_px,
            height_px: t.height_px,
            profile: t.profile,
        }
    } else {
        H2psHeader {
            version: H2PS_VERSION,
            flags,
            revision: 0,
            page_index: 0,
            width_px: 0.0,
            height_px: 0.0,
            profile: RenderProfile::Screen,
        }
    };

    let mut intern = InternTables::new();
    let mut body = BinWriter::with_capacity(1024);

    if let Some(t) = tree {
        encode_scene_tree_body(&mut body, &mut intern, t);
    }
    if let Some(g) = graph {
        encode_retained_graph_body(&mut body, &mut intern, g);
    }
    if let Some(p) = profile {
        encode_complexity_profile(&mut body, p);
    }

    finalize_h2ps_packet(&header, &intern, &body.bytes)
}

/// Decode a complete `H2PS` single-frame snapshot, verifying magic, version, CRC-32, intern
/// table indices, and exact payload length.
pub fn decode_h2ps_snapshot(bytes: &[u8]) -> SceneProResult<H2psDecodeResult> {
    let (header, intern, body_slice, crc32) = verify_and_unpack_h2ps(bytes)?;
    if (header.flags & H2PS_FLAG_MULTI_FRAME) != 0 {
        return Err(SceneProError::MalformedSnapshot(
            "payload is a multi-frame H2PS trace; use SnapshotTraceReplayer::decode_trace"
                .to_string(),
        ));
    }

    let intern_stats = H2psInternStats {
        unique_strings: intern.strings.len(),
        unique_colors: intern.colors.len(),
        unique_transforms: intern.transforms.len(),
        unique_fonts: intern.fonts.len(),
        total_bytes: bytes.len(),
        crc32,
    };

    let mut reader = BinReader::new(body_slice);
    let scene_tree = if (header.flags & H2PS_FLAG_HAS_TREE) != 0 {
        Some(decode_scene_tree_body(&mut reader, &intern)?)
    } else {
        None
    };
    let retained_graph = if (header.flags & H2PS_FLAG_HAS_GRAPH) != 0 {
        Some(decode_retained_graph_body(&mut reader, &intern)?)
    } else {
        None
    };
    let complexity_profile = if (header.flags & H2PS_FLAG_HAS_PROFILE) != 0 {
        Some(decode_complexity_profile(&mut reader)?)
    } else {
        None
    };

    if reader.remaining() != 0 {
        return Err(SceneProError::MalformedSnapshot(format!(
            "unexpected {} trailing bytes in H2PS body",
            reader.remaining()
        )));
    }

    Ok(H2psDecodeResult {
        header,
        intern_stats,
        scene_tree,
        retained_graph,
        complexity_profile,
    })
}

// ============================================================================
// Multi-Frame Step-by-Step Replay Recorder & Replayer
// ============================================================================

/// Whether a recorded trace frame stores a complete keyframe or an incremental delta patch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum H2psFrameKind {
    Keyframe,
    Delta,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "payloadKind", content = "data", rename_all = "camelCase")]
enum FramePayload {
    Keyframe(RetainedSceneGraph),
    Delta(SceneDiffPatch),
}

/// Single step recorded in a multi-frame `H2PS` visual debugging trace.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordedFrame {
    pub frame_index: usize,
    pub revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub kind: H2psFrameKind,
    pub root_hash: u64,
    pub damage_rects: Vec<RectPx>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<SceneComplexityProfile>,
    payload: FramePayload,
}

impl RecordedFrame {
    pub fn mutation_count(&self) -> usize {
        match &self.payload {
            FramePayload::Keyframe(_) => 0,
            FramePayload::Delta(p) => p.mutations.len(),
        }
    }
}

/// Multi-frame scene snapshot trace recorder supporting keyframe + O(changed) delta recording
/// and deterministic binary `H2PS` serialization.
#[derive(Debug, Clone)]
pub struct SnapshotTraceRecorder {
    keyframe_interval: usize,
    profiler_config: Option<ProfilerConfig>,
    diff_config: MerkleDiffConfig,
    frames: Vec<RecordedFrame>,
    last_graph: Option<RetainedSceneGraph>,
}

impl Default for SnapshotTraceRecorder {
    fn default() -> Self {
        Self::new(16, None)
    }
}

impl SnapshotTraceRecorder {
    /// Create a recorder emitting a full keyframe every `keyframe_interval` frames (`>= 1`)
    /// and incremental [`SceneDiffPatch`] deltas in between.
    pub fn new(keyframe_interval: usize, profiler_config: Option<ProfilerConfig>) -> Self {
        Self {
            keyframe_interval: keyframe_interval.max(1),
            profiler_config,
            diff_config: MerkleDiffConfig::default(),
            frames: Vec::new(),
            last_graph: None,
        }
    }

    pub fn frame_count(&self) -> usize {
        self.frames.len()
    }

    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    pub fn frames(&self) -> &[RecordedFrame] {
        &self.frames
    }

    /// Record a [`RetainedSceneGraph`] frame into the trace and return its `frame_index`.
    pub fn record_graph(&mut self, graph: &RetainedSceneGraph, label: Option<String>) -> usize {
        let frame_index = self.frames.len();
        let profile = self
            .profiler_config
            .as_ref()
            .map(|cfg| profile_retained_graph(graph, cfg));

        let is_keyframe = frame_index == 0
            || self.last_graph.is_none()
            || frame_index.is_multiple_of(self.keyframe_interval);

        let (kind, damage_rects, payload) = if is_keyframe {
            let damage = if let Some(prev) = &self.last_graph {
                let (patch, _) = diff_retained_graphs(prev, graph, &self.diff_config);
                patch.dirty_rects
            } else {
                graph.page_bounds().into_iter().collect()
            };
            (
                H2psFrameKind::Keyframe,
                damage,
                FramePayload::Keyframe(graph.clone()),
            )
        } else {
            let prev = self
                .last_graph
                .as_ref()
                .expect("last_graph verified present");
            let (patch, _) = diff_retained_graphs(prev, graph, &self.diff_config);
            let damage = patch.dirty_rects.clone();
            (H2psFrameKind::Delta, damage, FramePayload::Delta(patch))
        };

        self.frames.push(RecordedFrame {
            frame_index,
            revision: graph.revision,
            label,
            kind,
            root_hash: graph.root_hash,
            damage_rects,
            profile,
            payload,
        });
        self.last_graph = Some(graph.clone());
        frame_index
    }

    /// Convenience wrapper recording a Paint IR v2 [`SceneLayerTree`] frame.
    pub fn record_tree(&mut self, tree: &SceneLayerTree, label: Option<String>) -> usize {
        let graph = RetainedSceneGraph::from_scene_tree(tree);
        self.record_graph(&graph, label)
    }

    /// Encode the entire multi-frame trace into a single deterministic `H2PS` binary stream
    /// with global interning tables and IEEE CRC-32 checksum.
    pub fn encode_trace(&self) -> Vec<u8> {
        let (width_px, height_px, page_index, profile, revision) =
            if let Some(last) = &self.last_graph {
                (
                    last.width_px,
                    last.height_px,
                    last.page_index,
                    last.profile,
                    last.revision,
                )
            } else {
                (0.0, 0.0, 0, RenderProfile::Screen, 0)
            };

        let header = H2psHeader {
            version: H2PS_VERSION,
            flags: H2PS_FLAG_MULTI_FRAME | H2PS_FLAG_HAS_GRAPH,
            revision,
            page_index,
            width_px,
            height_px,
            profile,
        };

        let mut intern = InternTables::new();
        let mut body = BinWriter::with_capacity(2048);
        body.write_var_usize(self.frames.len());

        for frame in &self.frames {
            body.write_var_usize(frame.frame_index);
            body.write_var_u64(frame.revision);
            write_opt_intern_str(&mut body, &mut intern, frame.label.as_deref());
            body.write_u8(match frame.kind {
                H2psFrameKind::Keyframe => 0,
                H2psFrameKind::Delta => 1,
            });
            body.write_u64_le(frame.root_hash);

            body.write_var_usize(frame.damage_rects.len());
            for r in &frame.damage_rects {
                write_rect(&mut body, r);
            }

            match &frame.profile {
                Some(p) => {
                    body.write_u8(1);
                    encode_complexity_profile(&mut body, p);
                }
                None => body.write_u8(0),
            }

            match &frame.payload {
                FramePayload::Keyframe(g) => {
                    encode_retained_graph_body(&mut body, &mut intern, g);
                }
                FramePayload::Delta(patch) => {
                    encode_diff_patch(&mut body, &mut intern, patch);
                }
            }
        }

        finalize_h2ps_packet(&header, &intern, &body.bytes)
    }

    /// Build an interactive [`SnapshotTraceReplayer`] directly from the recorded frames.
    pub fn into_replayer(self) -> SceneProResult<SnapshotTraceReplayer> {
        SnapshotTraceReplayer::from_frames(self.frames)
    }
}

/// Step-by-step and random-access replayer for multi-frame `H2PS` scene traces.
#[derive(Debug, Clone)]
pub struct SnapshotTraceReplayer {
    frames: Vec<RecordedFrame>,
    current_index: usize,
    current_graph: RetainedSceneGraph,
    intern_stats: Option<H2psInternStats>,
}

impl SnapshotTraceReplayer {
    /// Construct a replayer initialized at frame `0`.
    pub fn from_frames(frames: Vec<RecordedFrame>) -> SceneProResult<Self> {
        if frames.is_empty() {
            return Err(SceneProError::MalformedSnapshot(
                "cannot create replayer from empty trace".to_string(),
            ));
        }
        let initial = match &frames[0].payload {
            FramePayload::Keyframe(g) => g.clone(),
            FramePayload::Delta(_) => {
                return Err(SceneProError::MalformedSnapshot(
                    "trace frame 0 must be a Keyframe".to_string(),
                ));
            }
        };
        Ok(Self {
            frames,
            current_index: 0,
            current_graph: initial,
            intern_stats: None,
        })
    }

    /// Decode a multi-frame `H2PS` binary trace into a verified [`SnapshotTraceReplayer`].
    pub fn decode_trace(bytes: &[u8]) -> SceneProResult<Self> {
        let (header, intern, body_slice, crc32) = verify_and_unpack_h2ps(bytes)?;
        if (header.flags & H2PS_FLAG_MULTI_FRAME) == 0 {
            return Err(SceneProError::MalformedSnapshot(
                "H2PS payload is not a multi-frame trace".to_string(),
            ));
        }
        let intern_stats = H2psInternStats {
            unique_strings: intern.strings.len(),
            unique_colors: intern.colors.len(),
            unique_transforms: intern.transforms.len(),
            unique_fonts: intern.fonts.len(),
            total_bytes: bytes.len(),
            crc32,
        };

        let mut reader = BinReader::new(body_slice);
        let count = reader.read_var_usize()?;
        let mut frames = Vec::with_capacity(count.min(4096));

        for _ in 0..count {
            let frame_index = reader.read_var_usize()?;
            let revision = reader.read_var_u64()?;
            let label = read_opt_intern_str(&mut reader, &intern)?;
            let kind_tag = reader.read_u8()?;
            let kind = match kind_tag {
                0 => H2psFrameKind::Keyframe,
                1 => H2psFrameKind::Delta,
                other => {
                    return Err(SceneProError::MalformedSnapshot(format!(
                        "invalid frame kind tag {other}"
                    )));
                }
            };
            let root_hash = reader.read_u64_le()?;

            let dmg_len = reader.read_var_usize()?;
            let mut damage_rects = Vec::with_capacity(dmg_len.min(1024));
            for _ in 0..dmg_len {
                damage_rects.push(read_rect(&mut reader)?);
            }

            let has_profile = reader.read_bool()?;
            let profile = if has_profile {
                Some(decode_complexity_profile(&mut reader)?)
            } else {
                None
            };

            let payload = match kind {
                H2psFrameKind::Keyframe => {
                    FramePayload::Keyframe(decode_retained_graph_body(&mut reader, &intern)?)
                }
                H2psFrameKind::Delta => {
                    FramePayload::Delta(decode_diff_patch(&mut reader, &intern)?)
                }
            };

            frames.push(RecordedFrame {
                frame_index,
                revision,
                label,
                kind,
                root_hash,
                damage_rects,
                profile,
                payload,
            });
        }

        if reader.remaining() != 0 {
            return Err(SceneProError::MalformedSnapshot(format!(
                "unexpected {} trailing bytes in H2PS trace",
                reader.remaining()
            )));
        }

        let mut replayer = Self::from_frames(frames)?;
        replayer.intern_stats = Some(intern_stats);
        Ok(replayer)
    }

    pub fn frame_count(&self) -> usize {
        self.frames.len()
    }

    pub fn current_frame_index(&self) -> usize {
        self.current_index
    }

    pub fn intern_stats(&self) -> Option<H2psInternStats> {
        self.intern_stats
    }

    pub fn current_graph(&self) -> &RetainedSceneGraph {
        &self.current_graph
    }

    pub fn current_tree(&self) -> SceneLayerTree {
        self.current_graph.to_scene_tree()
    }

    pub fn current_frame(&self) -> &RecordedFrame {
        &self.frames[self.current_index]
    }

    pub fn current_damage(&self) -> &[RectPx] {
        &self.frames[self.current_index].damage_rects
    }

    pub fn current_profile(&self) -> Option<&SceneComplexityProfile> {
        self.frames[self.current_index].profile.as_ref()
    }

    pub fn frame_meta(&self, idx: usize) -> Option<&RecordedFrame> {
        self.frames.get(idx)
    }

    /// Seek to an arbitrary `target_idx`, replaying from the nearest preceding keyframe (or
    /// stepping forward from the current frame if cheaper) and verifying the reconstructed root hash.
    pub fn seek(&mut self, target_idx: usize) -> SceneProResult<&RetainedSceneGraph> {
        if target_idx >= self.frames.len() {
            return Err(SceneProError::InvalidFrameIndex {
                index: target_idx,
                total: self.frames.len(),
            });
        }
        if target_idx == self.current_index {
            return Ok(&self.current_graph);
        }

        // Locate nearest keyframe at or before `target_idx`.
        let mut kf_idx = target_idx;
        while kf_idx > 0 && self.frames[kf_idx].kind != H2psFrameKind::Keyframe {
            kf_idx -= 1;
        }

        // Reuse current state if stepping forward and no closer keyframe lies between current and target.
        let start_from = if target_idx > self.current_index && kf_idx <= self.current_index {
            self.current_index + 1
        } else {
            let kf_graph = match &self.frames[kf_idx].payload {
                FramePayload::Keyframe(g) => g.clone(),
                FramePayload::Delta(_) => {
                    return Err(SceneProError::MalformedSnapshot(format!(
                        "expected keyframe at index {kf_idx}"
                    )));
                }
            };
            self.current_graph = kf_graph;
            self.current_index = kf_idx;
            kf_idx + 1
        };

        for idx in start_from..=target_idx {
            match &self.frames[idx].payload {
                FramePayload::Keyframe(g) => {
                    self.current_graph = g.clone();
                }
                FramePayload::Delta(patch) => {
                    apply_diff_patch(&mut self.current_graph, patch)?;
                }
            }
            let expected_hash = self.frames[idx].root_hash;
            if self.current_graph.root_hash != expected_hash {
                return Err(SceneProError::InvariantViolation(format!(
                    "replay frame {idx} root hash mismatch: expected 0x{expected_hash:016x}, got 0x{:016x}",
                    self.current_graph.root_hash
                )));
            }
            self.current_index = idx;
        }

        Ok(&self.current_graph)
    }

    /// Advance by one frame; returns `Ok(None)` when already on the final frame.
    pub fn step_forward(&mut self) -> SceneProResult<Option<&RetainedSceneGraph>> {
        if self.current_index + 1 >= self.frames.len() {
            return Ok(None);
        }
        self.seek(self.current_index + 1).map(Some)
    }

    /// Step backward by one frame; returns `Ok(None)` when already at frame `0`.
    pub fn step_backward(&mut self) -> SceneProResult<Option<&RetainedSceneGraph>> {
        if self.current_index == 0 {
            return Ok(None);
        }
        self.seek(self.current_index - 1).map(Some)
    }
}

// ============================================================================
// Scene Overdraw & Complexity Profiler
// ============================================================================

/// Configuration for [`profile_scene_tree`] and [`profile_retained_graph`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfilerConfig {
    /// Horizontal resolution of the coarse overdraw coverage grid (default `64`).
    pub grid_cols: usize,
    /// Vertical resolution of the coarse overdraw coverage grid (default `64`).
    pub grid_rows: usize,
    /// Render profile determining whether `editor_only` layers are counted.
    pub profile: RenderProfile,
    /// Whether zero-opacity draw calls contribute to overdraw heatmap counts.
    pub count_zero_opacity: bool,
}

impl Default for ProfilerConfig {
    fn default() -> Self {
        Self {
            grid_cols: 64,
            grid_rows: 64,
            profile: RenderProfile::Screen,
            count_zero_opacity: false,
        }
    }
}

/// High-overdraw hotspot cell summary returned by [`OverdrawHeatmap::hotspot_cells`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HotspotCell {
    pub col: usize,
    pub row: usize,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub layer_count: u32,
}

/// Coarse 2D coverage grid counting how many paint layers touch each cell of the page.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OverdrawHeatmap {
    pub cols: usize,
    pub rows: usize,
    pub page_width_px: f64,
    pub page_height_px: f64,
    pub cells: Vec<u32>,
}

impl OverdrawHeatmap {
    pub fn new(cols: usize, rows: usize, page_width_px: f64, page_height_px: f64) -> Self {
        let c = cols.max(1);
        let r = rows.max(1);
        Self {
            cols: c,
            rows: r,
            page_width_px: page_width_px.max(0.0),
            page_height_px: page_height_px.max(0.0),
            cells: vec![0u32; c.saturating_mul(r)],
        }
    }

    #[inline]
    pub fn get(&self, col: usize, row: usize) -> u32 {
        if col < self.cols && row < self.rows {
            self.cells[row * self.cols + col]
        } else {
            0
        }
    }

    /// Rasterize a world-space bounding rect onto the coarse grid using cell-center inclusion
    /// (with sub-cell centroid fallback so thin lines/glyphs always register on at least 1 cell).
    pub fn stamp_rect(&mut self, rect: RectPx) {
        if !rect_is_finite(rect)
            || self.page_width_px <= 0.0
            || self.page_height_px <= 0.0
            || self.cols == 0
            || self.rows == 0
        {
            return;
        }
        let page = rect_px(0.0, 0.0, self.page_width_px, self.page_height_px);
        let Some(clipped) = rect_intersection(rect, page) else {
            return;
        };

        let cell_w = self.page_width_px / (self.cols as f64);
        let cell_h = self.page_height_px / (self.rows as f64);
        if cell_w <= 0.0 || cell_h <= 0.0 {
            return;
        }

        let x0 = clipped.x;
        let y0 = clipped.y;
        let x1 = clipped.x + clipped.width;
        let y1 = clipped.y + clipped.height;

        // Cell center `(c + 0.5) * cell_w` lies in `[x0, x1)` iff
        // `c >= ceil(x0 / cell_w - 0.5)` and `c <= floor(x1 / cell_w - 0.5 - eps)`.
        let c_start = ((x0 / cell_w) - 0.5).ceil().max(0.0) as isize;
        let c_end = ((x1 / cell_w) - 0.5 - 1e-9)
            .floor()
            .min((self.cols - 1) as f64) as isize;
        let r_start = ((y0 / cell_h) - 0.5).ceil().max(0.0) as isize;
        let r_end = ((y1 / cell_h) - 0.5 - 1e-9)
            .floor()
            .min((self.rows - 1) as f64) as isize;

        if c_start <= c_end && r_start <= r_end {
            for r in (r_start as usize)..=(r_end as usize) {
                let row_off = r * self.cols;
                for c in (c_start as usize)..=(c_end as usize) {
                    self.cells[row_off + c] = self.cells[row_off + c].saturating_add(1);
                }
            }
        } else {
            // Sub-cell primitive: stamp the single cell enclosing its centroid.
            let cx = 0.5 * (x0 + x1);
            let cy = 0.5 * (y0 + y1);
            let col = ((cx / cell_w).floor() as usize).min(self.cols - 1);
            let row = ((cy / cell_h).floor() as usize).min(self.rows - 1);
            let idx = row * self.cols + col;
            self.cells[idx] = self.cells[idx].saturating_add(1);
        }
    }

    pub fn max_overdraw(&self) -> u32 {
        self.cells.iter().copied().max().unwrap_or(0)
    }

    pub fn covered_cell_count(&self) -> usize {
        self.cells.iter().filter(|&&v| v > 0).count()
    }

    pub fn covered_cell_ratio(&self) -> f64 {
        if self.cells.is_empty() {
            0.0
        } else {
            (self.covered_cell_count() as f64) / (self.cells.len() as f64)
        }
    }

    /// Average layers painted per cell across ALL page cells.
    pub fn avg_overdraw_all_cells(&self) -> f64 {
        if self.cells.is_empty() {
            return 0.0;
        }
        let sum: u64 = self.cells.iter().map(|&v| u64::from(v)).sum();
        (sum as f64) / (self.cells.len() as f64)
    }

    /// Average layers painted per COVERED cell (standard GPU/compositor overdraw factor).
    pub fn avg_overdraw_covered_cells(&self) -> f64 {
        let mut sum: u64 = 0;
        let mut covered: usize = 0;
        for &v in &self.cells {
            if v > 0 {
                sum += u64::from(v);
                covered += 1;
            }
        }
        if covered == 0 {
            0.0
        } else {
            (sum as f64) / (covered as f64)
        }
    }

    /// Return the top `top_k` highest-overdraw cells sorted descending by `layer_count`.
    pub fn hotspot_cells(&self, top_k: usize) -> Vec<HotspotCell> {
        if top_k == 0 || self.cells.is_empty() {
            return Vec::new();
        }
        let cell_w = self.page_width_px / (self.cols.max(1) as f64);
        let cell_h = self.page_height_px / (self.rows.max(1) as f64);
        let mut ranked: Vec<(u32, usize, usize)> = Vec::new();
        for row in 0..self.rows {
            for col in 0..self.cols {
                let count = self.cells[row * self.cols + col];
                if count > 0 {
                    ranked.push((count, row, col));
                }
            }
        }
        ranked.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| a.2.cmp(&b.2))
        });
        ranked.truncate(top_k);
        ranked
            .into_iter()
            .map(|(layer_count, row, col)| HotspotCell {
                col,
                row,
                x: (col as f64) * cell_w,
                y: (row as f64) * cell_h,
                width: cell_w,
                height: cell_h,
                layer_count,
            })
            .collect()
    }

    /// Render a compact ASCII visualization of the overdraw heatmap for CLI/debug inspection.
    pub fn render_ascii(&self) -> String {
        const PALETTE: &[u8] = b".123456789#@";
        let mut out = String::with_capacity(self.rows * (self.cols + 1));
        for r in 0..self.rows {
            if r > 0 {
                out.push('\n');
            }
            for c in 0..self.cols {
                let v = self.cells[r * self.cols + c] as usize;
                let ch = PALETTE[v.min(PALETTE.len() - 1)] as char;
                out.push(ch);
            }
        }
        out
    }
}

/// Comprehensive scene complexity and overdraw telemetry emitted by [`profile_scene_tree`].
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SceneComplexityProfile {
    pub total_nodes: usize,
    pub leaf_nodes: usize,
    pub group_nodes: usize,
    pub isolation_group_nodes: usize,
    /// Number of actual drawing primitives (excluding state ops).
    pub draw_call_count: usize,
    /// Number of state manipulation commands (`Save`/`Restore`/`ConcatTransform`/`Clip`/`Opacity`).
    pub state_op_count: usize,
    pub max_clip_depth: usize,
    pub avg_clip_depth: f64,
    pub max_transform_depth: usize,
    pub max_opacity_depth: usize,
    pub max_tree_depth: usize,
    /// Total Unicode scalar values across all `DrawText` runs plus `DrawGlyphOutline` commands.
    pub total_glyph_count: usize,
    pub text_run_count: usize,
    /// Glyphs per `10,000 px^2` (100x100 px tile) of page area.
    pub glyph_density_per_10k_px2: f64,
    pub path_verb_count: usize,
    pub image_count: usize,
    pub gradient_count: usize,
    pub hatch_count: usize,
    pub non_normal_blend_count: usize,
    /// Average layers painted per covered grid cell.
    pub overdraw_factor: f64,
    /// Average layers painted across all page grid cells.
    pub overdraw_factor_page: f64,
    /// Peak stacked layer count on any single grid cell.
    pub peak_overdraw: u32,
    pub covered_cell_ratio: f64,
    pub heatmap: OverdrawHeatmap,
    /// Weighted heuristic score combining draw calls, overdraw, clip depth, and vector verbs.
    pub complexity_score: f64,
}

/// Profile a Paint IR v2 [`SceneLayerTree`] for overdraw, draw calls, clip depth, and glyph density.
pub fn profile_scene_tree(
    tree: &SceneLayerTree,
    config: &ProfilerConfig,
) -> SceneComplexityProfile {
    let graph = RetainedSceneGraph::from_scene_tree(tree);
    profile_retained_graph(&graph, config)
}

/// Profile a [`RetainedSceneGraph`] for overdraw, draw calls, clip depth, and glyph density.
pub fn profile_retained_graph(
    graph: &RetainedSceneGraph,
    config: &ProfilerConfig,
) -> SceneComplexityProfile {
    let mut prof = SceneComplexityProfile {
        heatmap: OverdrawHeatmap::new(
            config.grid_cols,
            config.grid_rows,
            graph.width_px,
            graph.height_px,
        ),
        ..SceneComplexityProfile::default()
    };
    let mut state = ProfileWalkState {
        graph,
        config,
        prof: &mut prof,
        clip_depth_sum: 0,
    };

    let page_clip = graph.page_bounds();
    for plane in PaintPlane::ALL {
        let pk = graph.plane_root(plane);
        state.walk_node(pk, Transform2D::identity(), page_clip, 1.0, 0, 0, 0, 0);
    }

    let clip_depth_sum = state.clip_depth_sum;

    prof.avg_clip_depth = if prof.draw_call_count > 0 {
        (clip_depth_sum as f64) / (prof.draw_call_count as f64)
    } else {
        0.0
    };
    let page_area = (graph.width_px.max(0.0)) * (graph.height_px.max(0.0));
    prof.glyph_density_per_10k_px2 = if page_area > 0.0 {
        (prof.total_glyph_count as f64) * 10_000.0 / page_area
    } else {
        0.0
    };
    prof.overdraw_factor = prof.heatmap.avg_overdraw_covered_cells();
    prof.overdraw_factor_page = prof.heatmap.avg_overdraw_all_cells();
    prof.peak_overdraw = prof.heatmap.max_overdraw();
    prof.covered_cell_ratio = prof.heatmap.covered_cell_ratio();
    prof.complexity_score = (prof.draw_call_count as f64)
        + prof.overdraw_factor * 25.0
        + (prof.max_clip_depth as f64) * 10.0
        + (prof.path_verb_count as f64) * 0.25
        + (prof.non_normal_blend_count as f64) * 15.0;

    prof
}

struct ProfileWalkState<'a> {
    graph: &'a RetainedSceneGraph,
    config: &'a ProfilerConfig,
    prof: &'a mut SceneComplexityProfile,
    clip_depth_sum: usize,
}

impl<'a> ProfileWalkState<'a> {
    #[allow(clippy::too_many_arguments)]
    fn walk_node(
        &mut self,
        key: NodeKey,
        parent_ctm: Transform2D,
        parent_clip: Option<RectPx>,
        parent_opacity: f32,
        tree_depth: usize,
        clip_depth: usize,
        transform_depth: usize,
        opacity_depth: usize,
    ) {
        let Some(node) = self.graph.get(key) else {
            return;
        };
        if self.config.profile == RenderProfile::Print && node.kind.is_editor_only() {
            return;
        }

        let is_structural = !matches!(
            node.kind,
            RetainedNodeKind::Root | RetainedNodeKind::PlaneRoot { .. }
        );
        if is_structural {
            self.prof.total_nodes += 1;
            self.prof.max_tree_depth = self.prof.max_tree_depth.max(tree_depth);
        }

        let mut next_ctm = parent_ctm;
        let mut next_clip = parent_clip;
        let mut next_opacity = parent_opacity;
        let mut next_clip_depth = clip_depth;
        let mut next_transform_depth = transform_depth;
        let mut next_opacity_depth = opacity_depth;

        match &node.kind {
            RetainedNodeKind::Group {
                transform,
                clip,
                opacity,
                blend_mode,
                isolation,
                ..
            } => {
                self.prof.group_nodes += 1;
                if let Some(m) = transform
                    && !m.is_identity()
                {
                    next_ctm = parent_ctm.compose(m);
                    next_transform_depth += 1;
                }
                if let Some(sh) = clip {
                    next_clip = intersect_opt_clip_shape(parent_clip, Some(sh), &next_ctm);
                    next_clip_depth += 1;
                }
                if (*opacity - 1.0).abs() > 1e-6 || *blend_mode != BlendMode::Normal || *isolation {
                    next_opacity = (parent_opacity * *opacity).clamp(0.0, 1.0);
                    next_opacity_depth += 1;
                    if *blend_mode != BlendMode::Normal {
                        self.prof.non_normal_blend_count += 1;
                    }
                }
            }
            RetainedNodeKind::IsolationGroup {
                opacity,
                blend_mode,
                ..
            } => {
                self.prof.isolation_group_nodes += 1;
                next_opacity = (parent_opacity * *opacity).clamp(0.0, 1.0);
                next_opacity_depth += 1;
                if *blend_mode != BlendMode::Normal {
                    self.prof.non_normal_blend_count += 1;
                }
            }
            RetainedNodeKind::Transform { matrix } => {
                if !matrix.is_identity() {
                    next_ctm = parent_ctm.compose(matrix);
                    next_transform_depth += 1;
                }
            }
            RetainedNodeKind::Clip { shape } => {
                next_clip = intersect_opt_clip_shape(parent_clip, Some(shape), &next_ctm);
                next_clip_depth += 1;
            }
            RetainedNodeKind::Opacity {
                opacity,
                blend_mode,
            } => {
                next_opacity = (parent_opacity * *opacity).clamp(0.0, 1.0);
                next_opacity_depth += 1;
                if *blend_mode != BlendMode::Normal {
                    self.prof.non_normal_blend_count += 1;
                }
            }
            RetainedNodeKind::Leaf { commands } => {
                self.prof.leaf_nodes += 1;
                self.prof.max_clip_depth = self.prof.max_clip_depth.max(next_clip_depth);
                self.prof.max_transform_depth =
                    self.prof.max_transform_depth.max(next_transform_depth);
                self.prof.max_opacity_depth = self.prof.max_opacity_depth.max(next_opacity_depth);
                self.walk_leaf_commands(
                    commands,
                    next_ctm,
                    next_clip,
                    next_opacity,
                    next_clip_depth,
                    next_transform_depth,
                    next_opacity_depth,
                );
                return;
            }
            RetainedNodeKind::Root | RetainedNodeKind::PlaneRoot { .. } => {}
        }

        self.prof.max_clip_depth = self.prof.max_clip_depth.max(next_clip_depth);
        self.prof.max_transform_depth = self.prof.max_transform_depth.max(next_transform_depth);
        self.prof.max_opacity_depth = self.prof.max_opacity_depth.max(next_opacity_depth);

        let child_depth = if is_structural {
            tree_depth + 1
        } else {
            tree_depth
        };
        for &ck in &node.children {
            self.walk_node(
                ck,
                next_ctm,
                next_clip,
                next_opacity,
                child_depth,
                next_clip_depth,
                next_transform_depth,
                next_opacity_depth,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn walk_leaf_commands(
        &mut self,
        commands: &[PaintCommand],
        base_ctm: Transform2D,
        base_clip: Option<RectPx>,
        base_opacity: f32,
        base_clip_depth: usize,
        base_transform_depth: usize,
        base_opacity_depth: usize,
    ) {
        let mut ctm = base_ctm;
        let mut ctm_stack: Vec<Transform2D> = Vec::new();
        let mut active_clip = base_clip;
        let mut clip_stack: Vec<Option<RectPx>> = Vec::new();
        let mut active_opacity = base_opacity;
        let mut opacity_stack: Vec<f32> = Vec::new();

        for cmd in commands {
            if self.config.profile == RenderProfile::Print && is_command_editor_only(cmd) {
                continue;
            }
            match cmd {
                PaintCommand::Save => {
                    self.prof.state_op_count += 1;
                    ctm_stack.push(ctm);
                    self.prof.max_transform_depth = self
                        .prof
                        .max_transform_depth
                        .max(base_transform_depth + ctm_stack.len());
                }
                PaintCommand::Restore => {
                    self.prof.state_op_count += 1;
                    if let Some(prev) = ctm_stack.pop() {
                        ctm = prev;
                    }
                }
                PaintCommand::ConcatTransform(m) => {
                    self.prof.state_op_count += 1;
                    ctm = ctm.compose(m);
                }
                PaintCommand::PushClip { shape } => {
                    self.prof.state_op_count += 1;
                    clip_stack.push(active_clip);
                    active_clip = intersect_opt_clip_shape(active_clip, Some(shape), &ctm);
                    self.prof.max_clip_depth = self
                        .prof
                        .max_clip_depth
                        .max(base_clip_depth + clip_stack.len());
                }
                PaintCommand::PopClip => {
                    self.prof.state_op_count += 1;
                    if let Some(prev) = clip_stack.pop() {
                        active_clip = prev;
                    }
                }
                PaintCommand::PushOpacity {
                    opacity,
                    blend_mode,
                    ..
                } => {
                    self.prof.state_op_count += 1;
                    opacity_stack.push(active_opacity);
                    active_opacity = (active_opacity * *opacity).clamp(0.0, 1.0);
                    if *blend_mode != BlendMode::Normal {
                        self.prof.non_normal_blend_count += 1;
                    }
                    self.prof.max_opacity_depth = self
                        .prof
                        .max_opacity_depth
                        .max(base_opacity_depth + opacity_stack.len());
                }
                PaintCommand::PopOpacity => {
                    self.prof.state_op_count += 1;
                    if let Some(prev) = opacity_stack.pop() {
                        active_opacity = prev;
                    }
                }
                _ => {
                    let cur_clip_depth = base_clip_depth + clip_stack.len();
                    self.prof.draw_call_count += 1;
                    self.clip_depth_sum += cur_clip_depth;

                    match cmd {
                        PaintCommand::FillRect { brush, .. } => count_brush(brush, self.prof),
                        PaintCommand::DrawEllipse { fill: Some(b), .. } => {
                            count_brush(b, self.prof);
                        }
                        PaintCommand::FillPath { path, brush, .. } => {
                            self.prof.path_verb_count += path.verbs.len();
                            count_brush(brush, self.prof);
                        }
                        PaintCommand::StrokePath { path, .. } => {
                            self.prof.path_verb_count += path.verbs.len();
                        }
                        PaintCommand::DrawImage { .. } | PaintCommand::DrawInlineImage { .. } => {
                            self.prof.image_count += 1;
                        }
                        PaintCommand::DrawText { text, .. } => {
                            self.prof.text_run_count += 1;
                            self.prof.total_glyph_count += text.chars().count();
                        }
                        PaintCommand::DrawGlyphOutline { path, .. } => {
                            self.prof.total_glyph_count += 1;
                            self.prof.path_verb_count += path.verbs.len();
                        }
                        _ => {}
                    }

                    if (active_opacity > 0.0 || self.config.count_zero_opacity)
                        && let Some(wb) = command_tile_bounds(cmd, &ctm)
                    {
                        let clipped = match active_clip {
                            Some(c) => rect_intersection(wb, c),
                            None => Some(wb),
                        };
                        if let Some(r) = clipped {
                            self.prof.heatmap.stamp_rect(r);
                        }
                    }
                }
            }
        }
    }
}

fn count_brush(brush: &PaintBrush, prof: &mut SceneComplexityProfile) {
    match brush {
        PaintBrush::LinearGradient { .. }
        | PaintBrush::RadialGradient { .. }
        | PaintBrush::ConicalGradient { .. }
        | PaintBrush::SquareGradient { .. } => {
            prof.gradient_count += 1;
        }
        PaintBrush::HatchPattern { .. } => {
            prof.hatch_count += 1;
        }
        PaintBrush::ImagePattern { .. } => {
            prof.image_count += 1;
        }
        PaintBrush::Solid(_) => {}
    }
}

// ============================================================================
// Interning Tables & Low-Level Varint Binary Reader/Writer
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct FontInternEntry {
    family_str_id: u32,
    font_resource_id: Option<u32>,
    font_size_bits: u64,
    bold: bool,
    italic: bool,
    ratio_percent: u16,
    spacing_percent: i16,
}

#[derive(Debug, Default)]
struct InternTables {
    strings: Vec<String>,
    string_map: BTreeMap<String, u32>,
    colors: Vec<PaintColor>,
    color_map: BTreeMap<(u8, u8, u8, u8), u32>,
    transforms: Vec<Transform2D>,
    transform_map: BTreeMap<[u64; 6], u32>,
    fonts: Vec<FontInternEntry>,
    font_map: BTreeMap<FontInternEntry, u32>,
}

impl InternTables {
    fn new() -> Self {
        Self::default()
    }

    fn intern_str(&mut self, s: &str) -> u32 {
        if let Some(&id) = self.string_map.get(s) {
            return id;
        }
        let id = self.strings.len() as u32;
        self.strings.push(s.to_string());
        self.string_map.insert(s.to_string(), id);
        id
    }

    fn intern_color(&mut self, c: PaintColor) -> u32 {
        let key = (c.r, c.g, c.b, c.a);
        if let Some(&id) = self.color_map.get(&key) {
            return id;
        }
        let id = self.colors.len() as u32;
        self.colors.push(c);
        self.color_map.insert(key, id);
        id
    }

    fn intern_transform(&mut self, m: Transform2D) -> u32 {
        let key = [
            canonical_f64_bits(m.a),
            canonical_f64_bits(m.b),
            canonical_f64_bits(m.c),
            canonical_f64_bits(m.d),
            canonical_f64_bits(m.e),
            canonical_f64_bits(m.f),
        ];
        if let Some(&id) = self.transform_map.get(&key) {
            return id;
        }
        let id = self.transforms.len() as u32;
        let canonical_m = Transform2D {
            a: f64::from_bits(key[0]),
            b: f64::from_bits(key[1]),
            c: f64::from_bits(key[2]),
            d: f64::from_bits(key[3]),
            e: f64::from_bits(key[4]),
            f: f64::from_bits(key[5]),
        };
        self.transforms.push(canonical_m);
        self.transform_map.insert(key, id);
        id
    }

    fn intern_font(&mut self, entry: FontInternEntry) -> u32 {
        if let Some(&id) = self.font_map.get(&entry) {
            return id;
        }
        let id = self.fonts.len() as u32;
        self.fonts.push(entry);
        self.font_map.insert(entry, id);
        id
    }

    fn get_str(&self, id: u32) -> SceneProResult<&str> {
        self.strings
            .get(id as usize)
            .map(String::as_str)
            .ok_or_else(|| {
                SceneProError::MalformedSnapshot(format!("string table index {id} out of bounds"))
            })
    }

    fn get_color(&self, id: u32) -> SceneProResult<PaintColor> {
        self.colors.get(id as usize).copied().ok_or_else(|| {
            SceneProError::MalformedSnapshot(format!("color table index {id} out of bounds"))
        })
    }

    fn get_transform(&self, id: u32) -> SceneProResult<Transform2D> {
        self.transforms.get(id as usize).copied().ok_or_else(|| {
            SceneProError::MalformedSnapshot(format!("transform table index {id} out of bounds"))
        })
    }

    fn get_font(&self, id: u32) -> SceneProResult<FontInternEntry> {
        self.fonts.get(id as usize).copied().ok_or_else(|| {
            SceneProError::MalformedSnapshot(format!("font table index {id} out of bounds"))
        })
    }
}

struct BinWriter {
    bytes: Vec<u8>,
}

impl BinWriter {
    fn with_capacity(cap: usize) -> Self {
        Self {
            bytes: Vec::with_capacity(cap),
        }
    }

    fn write_u8(&mut self, v: u8) {
        self.bytes.push(v);
    }

    fn write_bool(&mut self, v: bool) {
        self.bytes.push(u8::from(v));
    }

    fn write_u16_le(&mut self, v: u16) {
        self.bytes.extend_from_slice(&v.to_le_bytes());
    }

    fn write_u32_le(&mut self, v: u32) {
        self.bytes.extend_from_slice(&v.to_le_bytes());
    }

    fn write_u64_le(&mut self, v: u64) {
        self.bytes.extend_from_slice(&v.to_le_bytes());
    }

    fn write_f32(&mut self, v: f32) {
        self.write_u32_le(canonical_f32_bits(v));
    }

    fn write_f64(&mut self, v: f64) {
        self.write_u64_le(canonical_f64_bits(v));
    }

    fn write_var_u64(&mut self, mut v: u64) {
        loop {
            let mut byte = (v & 0x7F) as u8;
            v >>= 7;
            if v != 0 {
                byte |= 0x80;
            }
            self.bytes.push(byte);
            if v == 0 {
                break;
            }
        }
    }

    fn write_var_u32(&mut self, v: u32) {
        self.write_var_u64(u64::from(v));
    }

    fn write_var_usize(&mut self, v: usize) {
        self.write_var_u64(v as u64);
    }

    fn write_var_i64(&mut self, v: i64) {
        let zigzag = ((v << 1) ^ (v >> 63)) as u64;
        self.write_var_u64(zigzag);
    }

    fn write_var_i32(&mut self, v: i32) {
        self.write_var_i64(i64::from(v));
    }

    fn write_bytes(&mut self, data: &[u8]) {
        self.bytes.extend_from_slice(data);
    }
}

struct BinReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> BinReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    fn read_bytes(&mut self, len: usize) -> SceneProResult<&'a [u8]> {
        if len > self.remaining() {
            return Err(SceneProError::MalformedSnapshot(format!(
                "unexpected EOF: needed {len} bytes, only {} remaining",
                self.remaining()
            )));
        }
        let slice = &self.data[self.pos..self.pos + len];
        self.pos += len;
        Ok(slice)
    }

    fn read_u8(&mut self) -> SceneProResult<u8> {
        Ok(self.read_bytes(1)?[0])
    }

    fn read_bool(&mut self) -> SceneProResult<bool> {
        match self.read_u8()? {
            0 => Ok(false),
            1 => Ok(true),
            other => Err(SceneProError::MalformedSnapshot(format!(
                "invalid boolean byte {other}"
            ))),
        }
    }

    fn read_u16_le(&mut self) -> SceneProResult<u16> {
        let b = self.read_bytes(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    fn read_u32_le(&mut self) -> SceneProResult<u32> {
        let b = self.read_bytes(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_u64_le(&mut self) -> SceneProResult<u64> {
        let b = self.read_bytes(8)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    fn read_f32(&mut self) -> SceneProResult<f32> {
        Ok(f32::from_bits(self.read_u32_le()?))
    }

    fn read_f64(&mut self) -> SceneProResult<f64> {
        Ok(f64::from_bits(self.read_u64_le()?))
    }

    fn read_var_u64(&mut self) -> SceneProResult<u64> {
        let mut result = 0u64;
        let mut shift = 0u32;
        for _ in 0..10 {
            let byte = self.read_u8()?;
            result |= u64::from(byte & 0x7F) << shift;
            if (byte & 0x80) == 0 {
                return Ok(result);
            }
            shift += 7;
        }
        Err(SceneProError::MalformedSnapshot(
            "varint u64 exceeded 10-byte LEB128 limit".to_string(),
        ))
    }

    fn read_var_u32(&mut self) -> SceneProResult<u32> {
        let v = self.read_var_u64()?;
        u32::try_from(v)
            .map_err(|_| SceneProError::MalformedSnapshot(format!("varint u32 overflow: {v}")))
    }

    fn read_var_usize(&mut self) -> SceneProResult<usize> {
        let v = self.read_var_u64()?;
        let n = usize::try_from(v)
            .map_err(|_| SceneProError::MalformedSnapshot(format!("varint usize overflow: {v}")))?;
        if n > MAX_DECODE_COUNT {
            return Err(SceneProError::MalformedSnapshot(format!(
                "collection count {n} exceeds limit {MAX_DECODE_COUNT}"
            )));
        }
        Ok(n)
    }

    fn read_var_i64(&mut self) -> SceneProResult<i64> {
        let z = self.read_var_u64()?;
        Ok(((z >> 1) as i64) ^ (-((z & 1) as i64)))
    }

    fn read_var_i32(&mut self) -> SceneProResult<i32> {
        let v = self.read_var_i64()?;
        i32::try_from(v)
            .map_err(|_| SceneProError::MalformedSnapshot(format!("varint i32 overflow: {v}")))
    }
}

// ============================================================================
// H2PS Framing & Intern Table Encoding/Decoding
// ============================================================================

fn finalize_h2ps_packet(header: &H2psHeader, intern: &InternTables, body: &[u8]) -> Vec<u8> {
    let mut out = BinWriter::with_capacity(body.len() + 256);
    out.write_bytes(&H2PS_MAGIC);
    out.write_u16_le(header.version);
    out.write_u16_le(header.flags);
    out.write_var_u64(header.revision);
    out.write_var_usize(header.page_index);
    out.write_f64(header.width_px);
    out.write_f64(header.height_px);
    out.write_u8(render_profile_to_u8(header.profile));

    // String intern table.
    out.write_var_usize(intern.strings.len());
    for s in &intern.strings {
        out.write_var_usize(s.len());
        out.write_bytes(s.as_bytes());
    }

    // Color intern table.
    out.write_var_usize(intern.colors.len());
    for c in &intern.colors {
        out.write_bytes(&[c.r, c.g, c.b, c.a]);
    }

    // Transform intern table.
    out.write_var_usize(intern.transforms.len());
    for m in &intern.transforms {
        out.write_f64(m.a);
        out.write_f64(m.b);
        out.write_f64(m.c);
        out.write_f64(m.d);
        out.write_f64(m.e);
        out.write_f64(m.f);
    }

    // Font style intern table.
    out.write_var_usize(intern.fonts.len());
    for f in &intern.fonts {
        out.write_var_u32(f.family_str_id);
        match f.font_resource_id {
            Some(fid) => {
                out.write_u8(1);
                out.write_var_u32(fid);
            }
            None => out.write_u8(0),
        }
        out.write_u64_le(f.font_size_bits);
        out.write_u8((u8::from(f.bold)) | (u8::from(f.italic) << 1));
        out.write_u16_le(f.ratio_percent);
        out.write_var_i32(i32::from(f.spacing_percent));
    }

    // Body byte slice.
    out.write_var_usize(body.len());
    out.write_bytes(body);

    // Trailing IEEE 802.3 CRC-32 covering all preceding bytes.
    let crc = crc32_ieee(&out.bytes);
    out.write_u32_le(crc);
    out.bytes
}

fn verify_and_unpack_h2ps(bytes: &[u8]) -> SceneProResult<(H2psHeader, InternTables, &[u8], u32)> {
    if bytes.len() < 12 {
        return Err(SceneProError::MalformedSnapshot(format!(
            "H2PS payload too short ({} bytes, minimum 12)",
            bytes.len()
        )));
    }
    if bytes[0..4] != H2PS_MAGIC {
        return Err(SceneProError::MalformedSnapshot(
            "invalid H2PS magic header".to_string(),
        ));
    }

    let payload_end = bytes.len() - 4;
    let stored_crc = u32::from_le_bytes([
        bytes[payload_end],
        bytes[payload_end + 1],
        bytes[payload_end + 2],
        bytes[payload_end + 3],
    ]);
    let computed_crc = crc32_ieee(&bytes[..payload_end]);
    if stored_crc != computed_crc {
        return Err(SceneProError::CrcMismatch {
            expected: stored_crc,
            actual: computed_crc,
        });
    }

    let mut r = BinReader::new(&bytes[..payload_end]);
    let _magic = r.read_bytes(4)?;
    let version = r.read_u16_le()?;
    if version != H2PS_VERSION {
        return Err(SceneProError::UnsupportedVersion(version));
    }
    let flags = r.read_u16_le()?;
    let revision = r.read_var_u64()?;
    let page_index = r.read_var_usize()?;
    let width_px = r.read_f64()?;
    let height_px = r.read_f64()?;
    let profile_tag = r.read_u8()?;
    let profile = u8_to_render_profile(profile_tag).ok_or_else(|| {
        SceneProError::MalformedSnapshot(format!("invalid RenderProfile tag {profile_tag}"))
    })?;

    let header = H2psHeader {
        version,
        flags,
        revision,
        page_index,
        width_px,
        height_px,
        profile,
    };

    // Decode intern tables.
    let mut intern = InternTables::new();

    let str_count = r.read_var_usize()?;
    intern.strings.reserve(str_count.min(4096));
    for _ in 0..str_count {
        let slen = r.read_var_usize()?;
        let sbytes = r.read_bytes(slen)?;
        let s = std::str::from_utf8(sbytes)
            .map_err(|e| SceneProError::MalformedSnapshot(format!("invalid UTF-8 string: {e}")))?;
        intern.strings.push(s.to_string());
    }

    let color_count = r.read_var_usize()?;
    intern.colors.reserve(color_count.min(1024));
    for _ in 0..color_count {
        let cb = r.read_bytes(4)?;
        intern
            .colors
            .push(PaintColor::rgba(cb[0], cb[1], cb[2], cb[3]));
    }

    let xform_count = r.read_var_usize()?;
    intern.transforms.reserve(xform_count.min(1024));
    for _ in 0..xform_count {
        let a = r.read_f64()?;
        let b = r.read_f64()?;
        let c = r.read_f64()?;
        let d = r.read_f64()?;
        let e = r.read_f64()?;
        let f = r.read_f64()?;
        intern.transforms.push(Transform2D { a, b, c, d, e, f });
    }

    let font_count = r.read_var_usize()?;
    intern.fonts.reserve(font_count.min(1024));
    for _ in 0..font_count {
        let family_str_id = r.read_var_u32()?;
        let font_resource_id = if r.read_bool()? {
            Some(r.read_var_u32()?)
        } else {
            None
        };
        let font_size_bits = r.read_u64_le()?;
        let style_bits = r.read_u8()?;
        let ratio_percent = r.read_u16_le()?;
        let spacing_i32 = r.read_var_i32()?;
        let spacing_percent = i16::try_from(spacing_i32).map_err(|_| {
            SceneProError::MalformedSnapshot(format!(
                "font spacing_percent overflow: {spacing_i32}"
            ))
        })?;
        intern.fonts.push(FontInternEntry {
            family_str_id,
            font_resource_id,
            font_size_bits,
            bold: (style_bits & 1) != 0,
            italic: (style_bits & 2) != 0,
            ratio_percent,
            spacing_percent,
        });
    }

    let body_len = r.read_var_usize()?;
    let body_slice = r.read_bytes(body_len)?;
    if r.remaining() != 0 {
        return Err(SceneProError::MalformedSnapshot(format!(
            "unexpected {} trailing bytes after H2PS body slice",
            r.remaining()
        )));
    }

    Ok((header, intern, body_slice, stored_crc))
}

// ============================================================================
// Paint IR v2 Type Codecs (SceneLayerTree, RetainedSceneGraph, SceneDiffPatch)
// ============================================================================

fn write_opt_intern_str(w: &mut BinWriter, intern: &mut InternTables, s: Option<&str>) {
    match s {
        Some(text) => {
            w.write_u8(1);
            let id = intern.intern_str(text);
            w.write_var_u32(id);
        }
        None => w.write_u8(0),
    }
}

fn read_opt_intern_str(
    r: &mut BinReader<'_>,
    intern: &InternTables,
) -> SceneProResult<Option<String>> {
    if r.read_bool()? {
        let id = r.read_var_u32()?;
        Ok(Some(intern.get_str(id)?.to_string()))
    } else {
        Ok(None)
    }
}

fn write_rect(w: &mut BinWriter, r: &RectPx) {
    w.write_f64(r.x);
    w.write_f64(r.y);
    w.write_f64(r.width);
    w.write_f64(r.height);
}

fn read_rect(r: &mut BinReader<'_>) -> SceneProResult<RectPx> {
    let x = r.read_f64()?;
    let y = r.read_f64()?;
    let width = r.read_f64()?;
    let height = r.read_f64()?;
    Ok(rect_px(x, y, width, height))
}

fn write_opt_color(w: &mut BinWriter, intern: &mut InternTables, c: Option<PaintColor>) {
    match c {
        Some(col) => {
            w.write_u8(1);
            let id = intern.intern_color(col);
            w.write_var_u32(id);
        }
        None => w.write_u8(0),
    }
}

fn read_opt_color(
    r: &mut BinReader<'_>,
    intern: &InternTables,
) -> SceneProResult<Option<PaintColor>> {
    if r.read_bool()? {
        let id = r.read_var_u32()?;
        Ok(Some(intern.get_color(id)?))
    } else {
        Ok(None)
    }
}

fn write_vector_path(w: &mut BinWriter, path: &VectorPath) {
    w.write_var_usize(path.verbs.len());
    for verb in &path.verbs {
        match verb {
            PathVerb::MoveTo { x, y } => {
                w.write_u8(0);
                w.write_f64(*x);
                w.write_f64(*y);
            }
            PathVerb::LineTo { x, y } => {
                w.write_u8(1);
                w.write_f64(*x);
                w.write_f64(*y);
            }
            PathVerb::QuadTo { x1, y1, x, y } => {
                w.write_u8(2);
                w.write_f64(*x1);
                w.write_f64(*y1);
                w.write_f64(*x);
                w.write_f64(*y);
            }
            PathVerb::CubicTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => {
                w.write_u8(3);
                w.write_f64(*x1);
                w.write_f64(*y1);
                w.write_f64(*x2);
                w.write_f64(*y2);
                w.write_f64(*x);
                w.write_f64(*y);
            }
            PathVerb::Close => w.write_u8(4),
        }
    }
}

fn read_vector_path(r: &mut BinReader<'_>) -> SceneProResult<VectorPath> {
    let n = r.read_var_usize()?;
    let mut verbs = Vec::with_capacity(n.min(4096));
    for _ in 0..n {
        let tag = r.read_u8()?;
        let verb = match tag {
            0 => PathVerb::MoveTo {
                x: r.read_f64()?,
                y: r.read_f64()?,
            },
            1 => PathVerb::LineTo {
                x: r.read_f64()?,
                y: r.read_f64()?,
            },
            2 => PathVerb::QuadTo {
                x1: r.read_f64()?,
                y1: r.read_f64()?,
                x: r.read_f64()?,
                y: r.read_f64()?,
            },
            3 => PathVerb::CubicTo {
                x1: r.read_f64()?,
                y1: r.read_f64()?,
                x2: r.read_f64()?,
                y2: r.read_f64()?,
                x: r.read_f64()?,
                y: r.read_f64()?,
            },
            4 => PathVerb::Close,
            other => {
                return Err(SceneProError::MalformedSnapshot(format!(
                    "invalid PathVerb tag {other}"
                )));
            }
        };
        verbs.push(verb);
    }
    Ok(VectorPath { verbs })
}

fn write_clip_shape(w: &mut BinWriter, shape: &ClipShape) {
    match shape {
        ClipShape::Rect(r) => {
            w.write_u8(0);
            write_rect(w, r);
        }
        ClipShape::RoundedRect { rect, rx, ry } => {
            w.write_u8(1);
            write_rect(w, rect);
            w.write_f64(*rx);
            w.write_f64(*ry);
        }
        ClipShape::VectorPath { path, fill_rule } => {
            w.write_u8(2);
            write_vector_path(w, path);
            w.write_u8(fill_rule_to_u8(*fill_rule));
        }
    }
}

fn read_clip_shape(r: &mut BinReader<'_>) -> SceneProResult<ClipShape> {
    match r.read_u8()? {
        0 => Ok(ClipShape::Rect(read_rect(r)?)),
        1 => Ok(ClipShape::RoundedRect {
            rect: read_rect(r)?,
            rx: r.read_f64()?,
            ry: r.read_f64()?,
        }),
        2 => {
            let path = read_vector_path(r)?;
            let fr_tag = r.read_u8()?;
            let fill_rule = u8_to_fill_rule(fr_tag).ok_or_else(|| {
                SceneProError::MalformedSnapshot(format!("invalid FillRule tag {fr_tag}"))
            })?;
            Ok(ClipShape::VectorPath { path, fill_rule })
        }
        other => Err(SceneProError::MalformedSnapshot(format!(
            "invalid ClipShape tag {other}"
        ))),
    }
}

fn write_opt_metadata(w: &mut BinWriter, intern: &mut InternTables, meta: Option<&GroupMetadata>) {
    match meta {
        Some(m) => {
            w.write_u8(1);
            match m.role {
                Some(role) => {
                    w.write_u8(1);
                    w.write_u8(semantic_role_to_u8(role));
                }
                None => w.write_u8(0),
            }
            write_opt_intern_str(w, intern, m.id.as_deref());
            write_opt_intern_str(w, intern, m.label.as_deref());
            w.write_var_i32(m.z_order);
            w.write_bool(m.editor_only);
        }
        None => w.write_u8(0),
    }
}

fn read_opt_metadata(
    r: &mut BinReader<'_>,
    intern: &InternTables,
) -> SceneProResult<Option<GroupMetadata>> {
    if !r.read_bool()? {
        return Ok(None);
    }
    let role = if r.read_bool()? {
        let rt = r.read_u8()?;
        Some(u8_to_semantic_role(rt).ok_or_else(|| {
            SceneProError::MalformedSnapshot(format!("invalid SemanticRole tag {rt}"))
        })?)
    } else {
        None
    };
    let id = read_opt_intern_str(r, intern)?;
    let label = read_opt_intern_str(r, intern)?;
    let z_order = r.read_var_i32()?;
    let editor_only = r.read_bool()?;
    Ok(Some(GroupMetadata {
        role,
        id,
        label,
        z_order,
        editor_only,
    }))
}

fn write_stops(w: &mut BinWriter, intern: &mut InternTables, stops: &[GradientStop]) {
    w.write_var_usize(stops.len());
    for s in stops {
        w.write_f64(s.offset);
        let cid = intern.intern_color(s.color);
        w.write_var_u32(cid);
    }
}

fn read_stops(r: &mut BinReader<'_>, intern: &InternTables) -> SceneProResult<Vec<GradientStop>> {
    let n = r.read_var_usize()?;
    let mut stops = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        let offset = r.read_f64()?;
        let cid = r.read_var_u32()?;
        let color = intern.get_color(cid)?;
        stops.push(GradientStop { offset, color });
    }
    Ok(stops)
}

fn write_brush(w: &mut BinWriter, intern: &mut InternTables, brush: &PaintBrush) {
    match brush {
        PaintBrush::Solid(c) => {
            w.write_u8(0);
            let cid = intern.intern_color(*c);
            w.write_var_u32(cid);
        }
        PaintBrush::LinearGradient {
            x0,
            y0,
            x1,
            y1,
            stops,
            spread,
        } => {
            w.write_u8(1);
            w.write_f64(*x0);
            w.write_f64(*y0);
            w.write_f64(*x1);
            w.write_f64(*y1);
            write_stops(w, intern, stops);
            w.write_u8(spread_mode_to_u8(*spread));
        }
        PaintBrush::RadialGradient {
            cx,
            cy,
            r,
            fx,
            fy,
            stops,
            spread,
        } => {
            w.write_u8(2);
            w.write_f64(*cx);
            w.write_f64(*cy);
            w.write_f64(*r);
            w.write_f64(*fx);
            w.write_f64(*fy);
            write_stops(w, intern, stops);
            w.write_u8(spread_mode_to_u8(*spread));
        }
        PaintBrush::ConicalGradient {
            cx,
            cy,
            start_angle,
            stops,
        } => {
            w.write_u8(3);
            w.write_f64(*cx);
            w.write_f64(*cy);
            w.write_f64(*start_angle);
            write_stops(w, intern, stops);
        }
        PaintBrush::SquareGradient { rect, stops } => {
            w.write_u8(4);
            write_rect(w, rect);
            write_stops(w, intern, stops);
        }
        PaintBrush::HatchPattern {
            kind,
            fg,
            bg,
            spacing_pt,
            line_width_pt,
        } => {
            w.write_u8(5);
            w.write_u8(hatch_style_to_u8(*kind));
            let fg_id = intern.intern_color(*fg);
            w.write_var_u32(fg_id);
            write_opt_color(w, intern, *bg);
            w.write_f64(*spacing_pt);
            w.write_f64(*line_width_pt);
        }
        PaintBrush::ImagePattern {
            resource_id,
            mode,
            opacity,
            transform,
        } => {
            w.write_u8(6);
            w.write_var_u32(resource_id.0);
            w.write_u8(image_fill_mode_to_u8(*mode));
            w.write_f32(*opacity);
            let tid = intern.intern_transform(*transform);
            w.write_var_u32(tid);
        }
    }
}

fn read_brush(r: &mut BinReader<'_>, intern: &InternTables) -> SceneProResult<PaintBrush> {
    match r.read_u8()? {
        0 => {
            let cid = r.read_var_u32()?;
            Ok(PaintBrush::Solid(intern.get_color(cid)?))
        }
        1 => {
            let x0 = r.read_f64()?;
            let y0 = r.read_f64()?;
            let x1 = r.read_f64()?;
            let y1 = r.read_f64()?;
            let stops = read_stops(r, intern)?;
            let sp = r.read_u8()?;
            let spread = u8_to_spread_mode(sp).ok_or_else(|| {
                SceneProError::MalformedSnapshot(format!("invalid SpreadMode tag {sp}"))
            })?;
            Ok(PaintBrush::LinearGradient {
                x0,
                y0,
                x1,
                y1,
                stops,
                spread,
            })
        }
        2 => {
            let cx = r.read_f64()?;
            let cy = r.read_f64()?;
            let radius = r.read_f64()?;
            let fx = r.read_f64()?;
            let fy = r.read_f64()?;
            let stops = read_stops(r, intern)?;
            let sp = r.read_u8()?;
            let spread = u8_to_spread_mode(sp).ok_or_else(|| {
                SceneProError::MalformedSnapshot(format!("invalid SpreadMode tag {sp}"))
            })?;
            Ok(PaintBrush::RadialGradient {
                cx,
                cy,
                r: radius,
                fx,
                fy,
                stops,
                spread,
            })
        }
        3 => Ok(PaintBrush::ConicalGradient {
            cx: r.read_f64()?,
            cy: r.read_f64()?,
            start_angle: r.read_f64()?,
            stops: read_stops(r, intern)?,
        }),
        4 => Ok(PaintBrush::SquareGradient {
            rect: read_rect(r)?,
            stops: read_stops(r, intern)?,
        }),
        5 => {
            let kt = r.read_u8()?;
            let kind = u8_to_hatch_style(kt).ok_or_else(|| {
                SceneProError::MalformedSnapshot(format!("invalid HatchStyle tag {kt}"))
            })?;
            let fg_id = r.read_var_u32()?;
            let fg = intern.get_color(fg_id)?;
            let bg = read_opt_color(r, intern)?;
            let spacing_pt = r.read_f64()?;
            let line_width_pt = r.read_f64()?;
            Ok(PaintBrush::HatchPattern {
                kind,
                fg,
                bg,
                spacing_pt,
                line_width_pt,
            })
        }
        6 => {
            let resource_id = ImageResourceId(r.read_var_u32()?);
            let mt = r.read_u8()?;
            let mode = u8_to_image_fill_mode(mt).ok_or_else(|| {
                SceneProError::MalformedSnapshot(format!("invalid ImageFillMode tag {mt}"))
            })?;
            let opacity = r.read_f32()?;
            let tid = r.read_var_u32()?;
            let transform = intern.get_transform(tid)?;
            Ok(PaintBrush::ImagePattern {
                resource_id,
                mode,
                opacity,
                transform,
            })
        }
        other => Err(SceneProError::MalformedSnapshot(format!(
            "invalid PaintBrush tag {other}"
        ))),
    }
}

fn write_stroke_style(w: &mut BinWriter, stroke: &StrokeStyle) {
    w.write_f64(stroke.width);
    w.write_var_usize(stroke.dash_array.len());
    for &d in &stroke.dash_array {
        w.write_f64(d);
    }
    w.write_f64(stroke.dash_offset);
    w.write_u8(line_cap_to_u8(stroke.cap));
    w.write_u8(line_join_to_u8(stroke.join));
    w.write_f64(stroke.miter_limit);
}

fn read_stroke_style(r: &mut BinReader<'_>) -> SceneProResult<StrokeStyle> {
    let width = r.read_f64()?;
    let dlen = r.read_var_usize()?;
    let mut dash_array = Vec::with_capacity(dlen.min(64));
    for _ in 0..dlen {
        dash_array.push(r.read_f64()?);
    }
    let dash_offset = r.read_f64()?;
    let cap_t = r.read_u8()?;
    let cap = u8_to_line_cap(cap_t)
        .ok_or_else(|| SceneProError::MalformedSnapshot(format!("invalid LineCap tag {cap_t}")))?;
    let join_t = r.read_u8()?;
    let join = u8_to_line_join(join_t).ok_or_else(|| {
        SceneProError::MalformedSnapshot(format!("invalid LineJoin tag {join_t}"))
    })?;
    let miter_limit = r.read_f64()?;
    Ok(StrokeStyle {
        width,
        dash_array,
        dash_offset,
        cap,
        join,
        miter_limit,
    })
}

fn write_text_decorations(w: &mut BinWriter, intern: &mut InternTables, dec: &TextDecorations) {
    if dec.is_empty() {
        w.write_u8(0);
        return;
    }
    w.write_u8(1);
    match dec.underline {
        Some(UnderlineSpec {
            style,
            color,
            position,
        }) => {
            w.write_u8(1);
            w.write_u8(underline_style_to_u8(style));
            write_opt_color(w, intern, color);
            w.write_u8(underline_pos_to_u8(position));
        }
        None => w.write_u8(0),
    }
    match dec.strikeout {
        Some(StrikeoutSpec { style, color }) => {
            w.write_u8(1);
            w.write_u8(strikeout_style_to_u8(style));
            write_opt_color(w, intern, color);
        }
        None => w.write_u8(0),
    }
    match dec.overline {
        Some(OverlineSpec { style, color }) => {
            w.write_u8(1);
            w.write_u8(underline_style_to_u8(style));
            write_opt_color(w, intern, color);
        }
        None => w.write_u8(0),
    }
    w.write_var_usize(dec.sym_marks.len());
    for m in &dec.sym_marks {
        w.write_f64(m.x);
        w.write_f64(m.y);
        w.write_u8(sym_mark_kind_to_u8(m.kind));
        w.write_f64(m.size_px);
        write_opt_color(w, intern, m.color);
    }
    w.write_u8(text_outline_to_u8(dec.outline));
    write_opt_color(w, intern, dec.outline_color);
    match dec.shadow {
        Some(TextShadow {
            kind,
            offset_x_px,
            offset_y_px,
            color,
        }) => {
            w.write_u8(1);
            w.write_u8(text_shadow_kind_to_u8(kind));
            w.write_f64(offset_x_px);
            w.write_f64(offset_y_px);
            let cid = intern.intern_color(color);
            w.write_var_u32(cid);
        }
        None => w.write_u8(0),
    }
    w.write_u8(emboss_mode_to_u8(dec.emboss));
    match dec.rotated {
        Some(RotatedText {
            angle_deg,
            pivot_x,
            pivot_y,
        }) => {
            w.write_u8(1);
            w.write_f64(angle_deg);
            w.write_f64(pivot_x);
            w.write_f64(pivot_y);
        }
        None => w.write_u8(0),
    }
    match &dec.ruby {
        Some(RubyRun {
            main_text,
            sub_text,
            position,
            align,
            sub_font_size_px,
            sub_x,
            sub_y,
            sub_width_px,
        }) => {
            w.write_u8(1);
            let mid = intern.intern_str(main_text);
            let sid = intern.intern_str(sub_text);
            w.write_var_u32(mid);
            w.write_var_u32(sid);
            w.write_u8(ruby_pos_to_u8(*position));
            w.write_u8(ruby_align_to_u8(*align));
            w.write_f64(*sub_font_size_px);
            w.write_f64(*sub_x);
            w.write_f64(*sub_y);
            w.write_f64(*sub_width_px);
        }
        None => w.write_u8(0),
    }
    write_opt_color(w, intern, dec.shade_color);
}

fn read_text_decorations(
    r: &mut BinReader<'_>,
    intern: &InternTables,
) -> SceneProResult<TextDecorations> {
    if !r.read_bool()? {
        return Ok(TextDecorations::default());
    }
    let underline = if r.read_bool()? {
        let st = r.read_u8()?;
        let style = u8_to_underline_style(st).ok_or_else(|| {
            SceneProError::MalformedSnapshot(format!("invalid UnderlineStyle tag {st}"))
        })?;
        let color = read_opt_color(r, intern)?;
        let pt = r.read_u8()?;
        let position = u8_to_underline_pos(pt).ok_or_else(|| {
            SceneProError::MalformedSnapshot(format!("invalid UnderlinePosition tag {pt}"))
        })?;
        Some(UnderlineSpec {
            style,
            color,
            position,
        })
    } else {
        None
    };
    let strikeout = if r.read_bool()? {
        let st = r.read_u8()?;
        let style = u8_to_strikeout_style(st).ok_or_else(|| {
            SceneProError::MalformedSnapshot(format!("invalid StrikeoutStyle tag {st}"))
        })?;
        let color = read_opt_color(r, intern)?;
        Some(StrikeoutSpec { style, color })
    } else {
        None
    };
    let overline = if r.read_bool()? {
        let st = r.read_u8()?;
        let style = u8_to_underline_style(st).ok_or_else(|| {
            SceneProError::MalformedSnapshot(format!("invalid Overline style tag {st}"))
        })?;
        let color = read_opt_color(r, intern)?;
        Some(OverlineSpec { style, color })
    } else {
        None
    };
    let mark_count = r.read_var_usize()?;
    let mut sym_marks = Vec::with_capacity(mark_count.min(256));
    for _ in 0..mark_count {
        let x = r.read_f64()?;
        let y = r.read_f64()?;
        let kt = r.read_u8()?;
        let kind = u8_to_sym_mark_kind(kt).ok_or_else(|| {
            SceneProError::MalformedSnapshot(format!("invalid SymMarkKind tag {kt}"))
        })?;
        let size_px = r.read_f64()?;
        let color = read_opt_color(r, intern)?;
        sym_marks.push(SymMarkPosition {
            x,
            y,
            kind,
            size_px,
            color,
        });
    }
    let ot = r.read_u8()?;
    let outline = u8_to_text_outline(ot).ok_or_else(|| {
        SceneProError::MalformedSnapshot(format!("invalid TextOutlineStyle tag {ot}"))
    })?;
    let outline_color = read_opt_color(r, intern)?;
    let shadow = if r.read_bool()? {
        let kt = r.read_u8()?;
        let kind = u8_to_text_shadow_kind(kt).ok_or_else(|| {
            SceneProError::MalformedSnapshot(format!("invalid TextShadowKind tag {kt}"))
        })?;
        let offset_x_px = r.read_f64()?;
        let offset_y_px = r.read_f64()?;
        let cid = r.read_var_u32()?;
        let color = intern.get_color(cid)?;
        Some(TextShadow {
            kind,
            offset_x_px,
            offset_y_px,
            color,
        })
    } else {
        None
    };
    let et = r.read_u8()?;
    let emboss = u8_to_emboss_mode(et)
        .ok_or_else(|| SceneProError::MalformedSnapshot(format!("invalid EmbossMode tag {et}")))?;
    let rotated = if r.read_bool()? {
        Some(RotatedText {
            angle_deg: r.read_f64()?,
            pivot_x: r.read_f64()?,
            pivot_y: r.read_f64()?,
        })
    } else {
        None
    };
    let ruby = if r.read_bool()? {
        let mid = r.read_var_u32()?;
        let sid = r.read_var_u32()?;
        let main_text = intern.get_str(mid)?.to_string();
        let sub_text = intern.get_str(sid)?.to_string();
        let pt = r.read_u8()?;
        let position = u8_to_ruby_pos(pt).ok_or_else(|| {
            SceneProError::MalformedSnapshot(format!("invalid RubyPosition tag {pt}"))
        })?;
        let at = r.read_u8()?;
        let align = u8_to_ruby_align(at).ok_or_else(|| {
            SceneProError::MalformedSnapshot(format!("invalid RubyAlign tag {at}"))
        })?;
        Some(RubyRun {
            main_text,
            sub_text,
            position,
            align,
            sub_font_size_px: r.read_f64()?,
            sub_x: r.read_f64()?,
            sub_y: r.read_f64()?,
            sub_width_px: r.read_f64()?,
        })
    } else {
        None
    };
    let shade_color = read_opt_color(r, intern)?;

    Ok(TextDecorations {
        underline,
        strikeout,
        overline,
        sym_marks,
        outline,
        outline_color,
        shadow,
        emboss,
        rotated,
        ruby,
        shade_color,
    })
}

fn write_link_annotation(w: &mut BinWriter, intern: &mut InternTables, link: &LinkAnnotation) {
    write_rect(w, &link.rect);
    match &link.target {
        LinkTarget::Uri(uri) => {
            w.write_u8(0);
            let id = intern.intern_str(uri);
            w.write_var_u32(id);
        }
        LinkTarget::InternalDest { page, x, y } => {
            w.write_u8(1);
            w.write_var_usize(*page);
            w.write_f64(*x);
            w.write_f64(*y);
        }
    }
    write_opt_intern_str(w, intern, link.title.as_deref());
}

fn read_link_annotation(
    r: &mut BinReader<'_>,
    intern: &InternTables,
) -> SceneProResult<LinkAnnotation> {
    let rect = read_rect(r)?;
    let target = match r.read_u8()? {
        0 => {
            let id = r.read_var_u32()?;
            LinkTarget::Uri(intern.get_str(id)?.to_string())
        }
        1 => LinkTarget::InternalDest {
            page: r.read_var_usize()?,
            x: r.read_f64()?,
            y: r.read_f64()?,
        },
        other => {
            return Err(SceneProError::MalformedSnapshot(format!(
                "invalid LinkTarget tag {other}"
            )));
        }
    };
    let title = read_opt_intern_str(r, intern)?;
    Ok(LinkAnnotation {
        rect,
        target,
        title,
    })
}

fn write_paint_command(w: &mut BinWriter, intern: &mut InternTables, cmd: &PaintCommand) {
    match cmd {
        PaintCommand::Save => w.write_u8(0),
        PaintCommand::Restore => w.write_u8(1),
        PaintCommand::ConcatTransform(m) => {
            w.write_u8(2);
            let tid = intern.intern_transform(*m);
            w.write_var_u32(tid);
        }
        PaintCommand::PushClip { shape } => {
            w.write_u8(3);
            write_clip_shape(w, shape);
        }
        PaintCommand::PopClip => w.write_u8(4),
        PaintCommand::PushOpacity {
            opacity,
            blend_mode,
            isolated,
        } => {
            w.write_u8(5);
            w.write_f32(*opacity);
            w.write_u8(blend_mode_to_u8(*blend_mode));
            w.write_bool(*isolated);
        }
        PaintCommand::PopOpacity => w.write_u8(6),
        PaintCommand::FillRect { rect, brush } => {
            w.write_u8(7);
            write_rect(w, rect);
            write_brush(w, intern, brush);
        }
        PaintCommand::StrokeRect {
            rect,
            stroke,
            color,
        } => {
            w.write_u8(8);
            write_rect(w, rect);
            write_stroke_style(w, stroke);
            let cid = intern.intern_color(*color);
            w.write_var_u32(cid);
        }
        PaintCommand::StrokeLine {
            x1,
            y1,
            x2,
            y2,
            stroke,
            color,
            border_style,
        } => {
            w.write_u8(9);
            w.write_f64(*x1);
            w.write_f64(*y1);
            w.write_f64(*x2);
            w.write_f64(*y2);
            write_stroke_style(w, stroke);
            let cid = intern.intern_color(*color);
            w.write_var_u32(cid);
            w.write_u8(border_style_to_u8(*border_style));
        }
        PaintCommand::DrawEllipse {
            cx,
            cy,
            rx,
            ry,
            fill,
            stroke,
        } => {
            w.write_u8(10);
            w.write_f64(*cx);
            w.write_f64(*cy);
            w.write_f64(*rx);
            w.write_f64(*ry);
            match fill {
                Some(b) => {
                    w.write_u8(1);
                    write_brush(w, intern, b);
                }
                None => w.write_u8(0),
            }
            match stroke {
                Some((st, c)) => {
                    w.write_u8(1);
                    write_stroke_style(w, st);
                    let cid = intern.intern_color(*c);
                    w.write_var_u32(cid);
                }
                None => w.write_u8(0),
            }
        }
        PaintCommand::FillPath {
            path,
            fill_rule,
            brush,
        } => {
            w.write_u8(11);
            write_vector_path(w, path);
            w.write_u8(fill_rule_to_u8(*fill_rule));
            write_brush(w, intern, brush);
        }
        PaintCommand::StrokePath {
            path,
            stroke,
            color,
        } => {
            w.write_u8(12);
            write_vector_path(w, path);
            write_stroke_style(w, stroke);
            let cid = intern.intern_color(*color);
            w.write_var_u32(cid);
        }
        PaintCommand::DrawImage {
            rect,
            resource_id,
            source_crop,
            opacity,
            effect,
        } => {
            w.write_u8(13);
            write_rect(w, rect);
            w.write_var_u32(resource_id.0);
            match source_crop {
                Some(cr) => {
                    w.write_u8(1);
                    write_rect(w, cr);
                }
                None => w.write_u8(0),
            }
            w.write_f32(*opacity);
            w.write_u8(image_effect_kind_to_u8(effect.kind));
            w.write_u8(effect.brightness as u8);
            w.write_u8(effect.contrast as u8);
            w.write_u8(effect.alpha);
            w.write_bool(effect.watermark);
        }
        PaintCommand::DrawInlineImage {
            rect,
            mime,
            data_base64,
            opacity,
        } => {
            w.write_u8(14);
            write_rect(w, rect);
            let mid = intern.intern_str(mime);
            let did = intern.intern_str(data_base64);
            w.write_var_u32(mid);
            w.write_var_u32(did);
            w.write_f32(*opacity);
        }
        PaintCommand::DrawText {
            x,
            y,
            text,
            font_family,
            font_resource_id,
            font_size_px,
            bold,
            italic,
            color,
            width_px,
            ratio_percent,
            spacing_percent,
            decorations,
            source_id,
            editor_only,
        } => {
            w.write_u8(15);
            w.write_f64(*x);
            w.write_f64(*y);
            let text_id = intern.intern_str(text);
            w.write_var_u32(text_id);
            let fam_id = intern.intern_str(font_family);
            let font_id = intern.intern_font(FontInternEntry {
                family_str_id: fam_id,
                font_resource_id: font_resource_id.map(|f| f.0),
                font_size_bits: canonical_f64_bits(*font_size_px),
                bold: *bold,
                italic: *italic,
                ratio_percent: *ratio_percent,
                spacing_percent: *spacing_percent,
            });
            w.write_var_u32(font_id);
            let cid = intern.intern_color(*color);
            w.write_var_u32(cid);
            w.write_f64(*width_px);
            write_text_decorations(w, intern, decorations);
            match source_id {
                Some(sid) => {
                    w.write_u8(1);
                    w.write_var_u32(sid.0);
                }
                None => w.write_u8(0),
            }
            w.write_bool(*editor_only);
        }
        PaintCommand::DrawGlyphOutline {
            x,
            y,
            path,
            fill,
            stroke,
        } => {
            w.write_u8(16);
            w.write_f64(*x);
            w.write_f64(*y);
            write_vector_path(w, path);
            write_opt_color(w, intern, *fill);
            match stroke {
                Some((st, c)) => {
                    w.write_u8(1);
                    write_stroke_style(w, st);
                    let cid = intern.intern_color(*c);
                    w.write_var_u32(cid);
                }
                None => w.write_u8(0),
            }
        }
        PaintCommand::TabLeader {
            x1,
            x2,
            baseline_y,
            style,
            color,
            font_size_px,
        } => {
            w.write_u8(17);
            w.write_f64(*x1);
            w.write_f64(*x2);
            w.write_f64(*baseline_y);
            w.write_u8(border_style_to_u8(*style));
            let cid = intern.intern_color(*color);
            w.write_var_u32(cid);
            w.write_f64(*font_size_px);
        }
        PaintCommand::TextControlMark { rect, kind, color } => {
            w.write_u8(18);
            write_rect(w, rect);
            w.write_u8(control_mark_to_u8(*kind));
            let cid = intern.intern_color(*color);
            w.write_var_u32(cid);
        }
        PaintCommand::Annotation(link) => {
            w.write_u8(19);
            write_link_annotation(w, intern, link);
        }
        PaintCommand::DebugBox {
            rect,
            label,
            is_table,
        } => {
            w.write_u8(20);
            write_rect(w, rect);
            let lid = intern.intern_str(label);
            w.write_var_u32(lid);
            w.write_bool(*is_table);
        }
    }
}

fn read_paint_command(
    r: &mut BinReader<'_>,
    intern: &InternTables,
) -> SceneProResult<PaintCommand> {
    match r.read_u8()? {
        0 => Ok(PaintCommand::Save),
        1 => Ok(PaintCommand::Restore),
        2 => {
            let tid = r.read_var_u32()?;
            Ok(PaintCommand::ConcatTransform(intern.get_transform(tid)?))
        }
        3 => Ok(PaintCommand::PushClip {
            shape: read_clip_shape(r)?,
        }),
        4 => Ok(PaintCommand::PopClip),
        5 => {
            let opacity = r.read_f32()?;
            let bt = r.read_u8()?;
            let blend_mode = u8_to_blend_mode(bt).ok_or_else(|| {
                SceneProError::MalformedSnapshot(format!("invalid BlendMode tag {bt}"))
            })?;
            let isolated = r.read_bool()?;
            Ok(PaintCommand::PushOpacity {
                opacity,
                blend_mode,
                isolated,
            })
        }
        6 => Ok(PaintCommand::PopOpacity),
        7 => Ok(PaintCommand::FillRect {
            rect: read_rect(r)?,
            brush: read_brush(r, intern)?,
        }),
        8 => {
            let rect = read_rect(r)?;
            let stroke = read_stroke_style(r)?;
            let cid = r.read_var_u32()?;
            let color = intern.get_color(cid)?;
            Ok(PaintCommand::StrokeRect {
                rect,
                stroke,
                color,
            })
        }
        9 => {
            let x1 = r.read_f64()?;
            let y1 = r.read_f64()?;
            let x2 = r.read_f64()?;
            let y2 = r.read_f64()?;
            let stroke = read_stroke_style(r)?;
            let cid = r.read_var_u32()?;
            let color = intern.get_color(cid)?;
            let bt = r.read_u8()?;
            let border_style = u8_to_border_style(bt).ok_or_else(|| {
                SceneProError::MalformedSnapshot(format!("invalid BorderLineStyle tag {bt}"))
            })?;
            Ok(PaintCommand::StrokeLine {
                x1,
                y1,
                x2,
                y2,
                stroke,
                color,
                border_style,
            })
        }
        10 => {
            let cx = r.read_f64()?;
            let cy = r.read_f64()?;
            let rx = r.read_f64()?;
            let ry = r.read_f64()?;
            let fill = if r.read_bool()? {
                Some(read_brush(r, intern)?)
            } else {
                None
            };
            let stroke = if r.read_bool()? {
                let st = read_stroke_style(r)?;
                let cid = r.read_var_u32()?;
                Some((st, intern.get_color(cid)?))
            } else {
                None
            };
            Ok(PaintCommand::DrawEllipse {
                cx,
                cy,
                rx,
                ry,
                fill,
                stroke,
            })
        }
        11 => {
            let path = read_vector_path(r)?;
            let fr_t = r.read_u8()?;
            let fill_rule = u8_to_fill_rule(fr_t).ok_or_else(|| {
                SceneProError::MalformedSnapshot(format!("invalid FillRule tag {fr_t}"))
            })?;
            let brush = read_brush(r, intern)?;
            Ok(PaintCommand::FillPath {
                path,
                fill_rule,
                brush,
            })
        }
        12 => {
            let path = read_vector_path(r)?;
            let stroke = read_stroke_style(r)?;
            let cid = r.read_var_u32()?;
            Ok(PaintCommand::StrokePath {
                path,
                stroke,
                color: intern.get_color(cid)?,
            })
        }
        13 => {
            let rect = read_rect(r)?;
            let resource_id = ImageResourceId(r.read_var_u32()?);
            let source_crop = if r.read_bool()? {
                Some(read_rect(r)?)
            } else {
                None
            };
            let opacity = r.read_f32()?;
            let kt = r.read_u8()?;
            let kind = u8_to_image_effect_kind(kt).ok_or_else(|| {
                SceneProError::MalformedSnapshot(format!("invalid ImageEffectKind tag {kt}"))
            })?;
            let brightness = r.read_u8()? as i8;
            let contrast = r.read_u8()? as i8;
            let alpha = r.read_u8()?;
            let watermark = r.read_bool()?;
            Ok(PaintCommand::DrawImage {
                rect,
                resource_id,
                source_crop,
                opacity,
                effect: ImageEffectSpec {
                    kind,
                    brightness,
                    contrast,
                    alpha,
                    watermark,
                },
            })
        }
        14 => {
            let rect = read_rect(r)?;
            let mid = r.read_var_u32()?;
            let did = r.read_var_u32()?;
            let opacity = r.read_f32()?;
            Ok(PaintCommand::DrawInlineImage {
                rect,
                mime: intern.get_str(mid)?.to_string(),
                data_base64: intern.get_str(did)?.to_string(),
                opacity,
            })
        }
        15 => {
            let x = r.read_f64()?;
            let y = r.read_f64()?;
            let tid = r.read_var_u32()?;
            let text = intern.get_str(tid)?.to_string();
            let fid = r.read_var_u32()?;
            let fentry = intern.get_font(fid)?;
            let font_family = intern.get_str(fentry.family_str_id)?.to_string();
            let cid = r.read_var_u32()?;
            let color = intern.get_color(cid)?;
            let width_px = r.read_f64()?;
            let decorations = Box::new(read_text_decorations(r, intern)?);
            let source_id = if r.read_bool()? {
                Some(TextSourceId(r.read_var_u32()?))
            } else {
                None
            };
            let editor_only = r.read_bool()?;
            Ok(PaintCommand::DrawText {
                x,
                y,
                text,
                font_family,
                font_resource_id: fentry.font_resource_id.map(FontResourceId),
                font_size_px: f64::from_bits(fentry.font_size_bits),
                bold: fentry.bold,
                italic: fentry.italic,
                color,
                width_px,
                ratio_percent: fentry.ratio_percent,
                spacing_percent: fentry.spacing_percent,
                decorations,
                source_id,
                editor_only,
            })
        }
        16 => {
            let x = r.read_f64()?;
            let y = r.read_f64()?;
            let path = read_vector_path(r)?;
            let fill = read_opt_color(r, intern)?;
            let stroke = if r.read_bool()? {
                let st = read_stroke_style(r)?;
                let cid = r.read_var_u32()?;
                Some((st, intern.get_color(cid)?))
            } else {
                None
            };
            Ok(PaintCommand::DrawGlyphOutline {
                x,
                y,
                path,
                fill,
                stroke,
            })
        }
        17 => {
            let x1 = r.read_f64()?;
            let x2 = r.read_f64()?;
            let baseline_y = r.read_f64()?;
            let bt = r.read_u8()?;
            let style = u8_to_border_style(bt).ok_or_else(|| {
                SceneProError::MalformedSnapshot(format!("invalid TabLeader style tag {bt}"))
            })?;
            let cid = r.read_var_u32()?;
            let color = intern.get_color(cid)?;
            let font_size_px = r.read_f64()?;
            Ok(PaintCommand::TabLeader {
                x1,
                x2,
                baseline_y,
                style,
                color,
                font_size_px,
            })
        }
        18 => {
            let rect = read_rect(r)?;
            let kt = r.read_u8()?;
            let kind = u8_to_control_mark(kt).ok_or_else(|| {
                SceneProError::MalformedSnapshot(format!("invalid ControlMarkKind tag {kt}"))
            })?;
            let cid = r.read_var_u32()?;
            Ok(PaintCommand::TextControlMark {
                rect,
                kind,
                color: intern.get_color(cid)?,
            })
        }
        19 => Ok(PaintCommand::Annotation(read_link_annotation(r, intern)?)),
        20 => {
            let rect = read_rect(r)?;
            let lid = r.read_var_u32()?;
            let is_table = r.read_bool()?;
            Ok(PaintCommand::DebugBox {
                rect,
                label: intern.get_str(lid)?.to_string(),
                is_table,
            })
        }
        other => Err(SceneProError::MalformedSnapshot(format!(
            "invalid PaintCommand tag {other}"
        ))),
    }
}

fn write_layer_node(w: &mut BinWriter, intern: &mut InternTables, node: &LayerNode) {
    match node {
        LayerNode::Group {
            transform,
            clip,
            opacity,
            blend_mode,
            isolation,
            metadata,
            children,
        } => {
            w.write_u8(0);
            match transform {
                Some(m) => {
                    w.write_u8(1);
                    let tid = intern.intern_transform(*m);
                    w.write_var_u32(tid);
                }
                None => w.write_u8(0),
            }
            match clip {
                Some(sh) => {
                    w.write_u8(1);
                    write_clip_shape(w, sh);
                }
                None => w.write_u8(0),
            }
            w.write_f32(*opacity);
            w.write_u8(blend_mode_to_u8(*blend_mode));
            w.write_bool(*isolation);
            write_opt_metadata(w, intern, metadata.as_ref());
            w.write_var_usize(children.len());
            for child in children {
                write_layer_node(w, intern, child);
            }
        }
        LayerNode::IsolationGroup {
            opacity,
            blend_mode,
            metadata,
            children,
        } => {
            w.write_u8(1);
            w.write_f32(*opacity);
            w.write_u8(blend_mode_to_u8(*blend_mode));
            write_opt_metadata(w, intern, metadata.as_ref());
            w.write_var_usize(children.len());
            for child in children {
                write_layer_node(w, intern, child);
            }
        }
        LayerNode::Transform { matrix, child } => {
            w.write_u8(2);
            let tid = intern.intern_transform(*matrix);
            w.write_var_u32(tid);
            write_layer_node(w, intern, child);
        }
        LayerNode::Clip { shape, child } => {
            w.write_u8(3);
            write_clip_shape(w, shape);
            write_layer_node(w, intern, child);
        }
        LayerNode::Opacity {
            opacity,
            blend_mode,
            child,
        } => {
            w.write_u8(4);
            w.write_f32(*opacity);
            w.write_u8(blend_mode_to_u8(*blend_mode));
            write_layer_node(w, intern, child);
        }
        LayerNode::Leaf { commands } => {
            w.write_u8(5);
            w.write_var_usize(commands.len());
            for cmd in commands {
                write_paint_command(w, intern, cmd);
            }
        }
    }
}

fn read_layer_node(r: &mut BinReader<'_>, intern: &InternTables) -> SceneProResult<LayerNode> {
    match r.read_u8()? {
        0 => {
            let transform = if r.read_bool()? {
                let tid = r.read_var_u32()?;
                Some(intern.get_transform(tid)?)
            } else {
                None
            };
            let clip = if r.read_bool()? {
                Some(read_clip_shape(r)?)
            } else {
                None
            };
            let opacity = r.read_f32()?;
            let bt = r.read_u8()?;
            let blend_mode = u8_to_blend_mode(bt).ok_or_else(|| {
                SceneProError::MalformedSnapshot(format!("invalid BlendMode tag {bt}"))
            })?;
            let isolation = r.read_bool()?;
            let metadata = read_opt_metadata(r, intern)?;
            let clen = r.read_var_usize()?;
            let mut children = Vec::with_capacity(clen.min(256));
            for _ in 0..clen {
                children.push(read_layer_node(r, intern)?);
            }
            Ok(LayerNode::Group {
                transform,
                clip,
                opacity,
                blend_mode,
                isolation,
                metadata,
                children,
            })
        }
        1 => {
            let opacity = r.read_f32()?;
            let bt = r.read_u8()?;
            let blend_mode = u8_to_blend_mode(bt).ok_or_else(|| {
                SceneProError::MalformedSnapshot(format!("invalid BlendMode tag {bt}"))
            })?;
            let metadata = read_opt_metadata(r, intern)?;
            let clen = r.read_var_usize()?;
            let mut children = Vec::with_capacity(clen.min(256));
            for _ in 0..clen {
                children.push(read_layer_node(r, intern)?);
            }
            Ok(LayerNode::IsolationGroup {
                opacity,
                blend_mode,
                metadata,
                children,
            })
        }
        2 => {
            let tid = r.read_var_u32()?;
            let matrix = intern.get_transform(tid)?;
            let child = Box::new(read_layer_node(r, intern)?);
            Ok(LayerNode::Transform { matrix, child })
        }
        3 => {
            let shape = read_clip_shape(r)?;
            let child = Box::new(read_layer_node(r, intern)?);
            Ok(LayerNode::Clip { shape, child })
        }
        4 => {
            let opacity = r.read_f32()?;
            let bt = r.read_u8()?;
            let blend_mode = u8_to_blend_mode(bt).ok_or_else(|| {
                SceneProError::MalformedSnapshot(format!("invalid BlendMode tag {bt}"))
            })?;
            let child = Box::new(read_layer_node(r, intern)?);
            Ok(LayerNode::Opacity {
                opacity,
                blend_mode,
                child,
            })
        }
        5 => {
            let clen = r.read_var_usize()?;
            let mut commands = Vec::with_capacity(clen.min(1024));
            for _ in 0..clen {
                commands.push(read_paint_command(r, intern)?);
            }
            Ok(LayerNode::Leaf { commands })
        }
        other => Err(SceneProError::MalformedSnapshot(format!(
            "invalid LayerNode tag {other}"
        ))),
    }
}

fn encode_scene_tree_body(w: &mut BinWriter, intern: &mut InternTables, tree: &SceneLayerTree) {
    w.write_var_u32(tree.schema_version);
    w.write_var_u64(tree.revision);
    w.write_var_usize(tree.page_index);
    w.write_f64(tree.width_px);
    w.write_f64(tree.height_px);
    w.write_u8(render_profile_to_u8(tree.profile));

    w.write_var_usize(tree.planes.len());
    for plane_layer in &tree.planes {
        w.write_u8(paint_plane_to_u8(plane_layer.plane));
        w.write_var_usize(plane_layer.nodes.len());
        for node in &plane_layer.nodes {
            write_layer_node(w, intern, node);
        }
    }

    w.write_var_usize(tree.links.len());
    for link in &tree.links {
        write_link_annotation(w, intern, link);
    }
}

fn decode_scene_tree_body(
    r: &mut BinReader<'_>,
    intern: &InternTables,
) -> SceneProResult<SceneLayerTree> {
    let schema_version = r.read_var_u32()?;
    let revision = r.read_var_u64()?;
    let page_index = r.read_var_usize()?;
    let width_px = r.read_f64()?;
    let height_px = r.read_f64()?;
    let pt = r.read_u8()?;
    let profile = u8_to_render_profile(pt).ok_or_else(|| {
        SceneProError::MalformedSnapshot(format!("invalid RenderProfile tag {pt}"))
    })?;

    let plane_count = r.read_var_usize()?;
    let mut planes = Vec::with_capacity(plane_count.min(16));
    for _ in 0..plane_count {
        let plt = r.read_u8()?;
        let plane = u8_to_paint_plane(plt).ok_or_else(|| {
            SceneProError::MalformedSnapshot(format!("invalid PaintPlane tag {plt}"))
        })?;
        let ncount = r.read_var_usize()?;
        let mut nodes = Vec::with_capacity(ncount.min(1024));
        for _ in 0..ncount {
            nodes.push(read_layer_node(r, intern)?);
        }
        planes.push(PlaneLayer { plane, nodes });
    }

    let link_count = r.read_var_usize()?;
    let mut links = Vec::with_capacity(link_count.min(256));
    for _ in 0..link_count {
        links.push(read_link_annotation(r, intern)?);
    }

    Ok(SceneLayerTree {
        schema_version,
        revision,
        page_index,
        width_px,
        height_px,
        profile,
        planes,
        links,
    })
}

fn write_retained_kind(w: &mut BinWriter, intern: &mut InternTables, kind: &RetainedNodeKind) {
    w.write_u8(kind.tag());
    match kind {
        RetainedNodeKind::Root => {}
        RetainedNodeKind::PlaneRoot { plane } => {
            w.write_u8(paint_plane_to_u8(*plane));
        }
        RetainedNodeKind::Group {
            transform,
            clip,
            opacity,
            blend_mode,
            isolation,
            metadata,
        } => {
            match transform {
                Some(m) => {
                    w.write_u8(1);
                    let tid = intern.intern_transform(*m);
                    w.write_var_u32(tid);
                }
                None => w.write_u8(0),
            }
            match clip {
                Some(sh) => {
                    w.write_u8(1);
                    write_clip_shape(w, sh);
                }
                None => w.write_u8(0),
            }
            w.write_f32(*opacity);
            w.write_u8(blend_mode_to_u8(*blend_mode));
            w.write_bool(*isolation);
            write_opt_metadata(w, intern, metadata.as_ref());
        }
        RetainedNodeKind::IsolationGroup {
            opacity,
            blend_mode,
            metadata,
        } => {
            w.write_f32(*opacity);
            w.write_u8(blend_mode_to_u8(*blend_mode));
            write_opt_metadata(w, intern, metadata.as_ref());
        }
        RetainedNodeKind::Transform { matrix } => {
            let tid = intern.intern_transform(*matrix);
            w.write_var_u32(tid);
        }
        RetainedNodeKind::Clip { shape } => {
            write_clip_shape(w, shape);
        }
        RetainedNodeKind::Opacity {
            opacity,
            blend_mode,
        } => {
            w.write_f32(*opacity);
            w.write_u8(blend_mode_to_u8(*blend_mode));
        }
        RetainedNodeKind::Leaf { commands } => {
            w.write_var_usize(commands.len());
            for cmd in commands {
                write_paint_command(w, intern, cmd);
            }
        }
    }
}

fn read_retained_kind(
    r: &mut BinReader<'_>,
    intern: &InternTables,
) -> SceneProResult<RetainedNodeKind> {
    match r.read_u8()? {
        0 => Ok(RetainedNodeKind::Root),
        1 => {
            let plt = r.read_u8()?;
            let plane = u8_to_paint_plane(plt).ok_or_else(|| {
                SceneProError::MalformedSnapshot(format!("invalid PaintPlane tag {plt}"))
            })?;
            Ok(RetainedNodeKind::PlaneRoot { plane })
        }
        2 => {
            let transform = if r.read_bool()? {
                let tid = r.read_var_u32()?;
                Some(intern.get_transform(tid)?)
            } else {
                None
            };
            let clip = if r.read_bool()? {
                Some(read_clip_shape(r)?)
            } else {
                None
            };
            let opacity = r.read_f32()?;
            let bt = r.read_u8()?;
            let blend_mode = u8_to_blend_mode(bt).ok_or_else(|| {
                SceneProError::MalformedSnapshot(format!("invalid BlendMode tag {bt}"))
            })?;
            let isolation = r.read_bool()?;
            let metadata = read_opt_metadata(r, intern)?;
            Ok(RetainedNodeKind::Group {
                transform,
                clip,
                opacity,
                blend_mode,
                isolation,
                metadata,
            })
        }
        3 => {
            let opacity = r.read_f32()?;
            let bt = r.read_u8()?;
            let blend_mode = u8_to_blend_mode(bt).ok_or_else(|| {
                SceneProError::MalformedSnapshot(format!("invalid BlendMode tag {bt}"))
            })?;
            let metadata = read_opt_metadata(r, intern)?;
            Ok(RetainedNodeKind::IsolationGroup {
                opacity,
                blend_mode,
                metadata,
            })
        }
        4 => {
            let tid = r.read_var_u32()?;
            Ok(RetainedNodeKind::Transform {
                matrix: intern.get_transform(tid)?,
            })
        }
        5 => Ok(RetainedNodeKind::Clip {
            shape: read_clip_shape(r)?,
        }),
        6 => {
            let opacity = r.read_f32()?;
            let bt = r.read_u8()?;
            let blend_mode = u8_to_blend_mode(bt).ok_or_else(|| {
                SceneProError::MalformedSnapshot(format!("invalid BlendMode tag {bt}"))
            })?;
            Ok(RetainedNodeKind::Opacity {
                opacity,
                blend_mode,
            })
        }
        7 => {
            let clen = r.read_var_usize()?;
            let mut commands = Vec::with_capacity(clen.min(1024));
            for _ in 0..clen {
                commands.push(read_paint_command(r, intern)?);
            }
            Ok(RetainedNodeKind::Leaf { commands })
        }
        other => Err(SceneProError::MalformedSnapshot(format!(
            "invalid RetainedNodeKind tag {other}"
        ))),
    }
}

fn encode_retained_graph_body(
    w: &mut BinWriter,
    intern: &mut InternTables,
    graph: &RetainedSceneGraph,
) {
    w.write_var_u32(graph.schema_version);
    w.write_var_u64(graph.revision);
    w.write_var_usize(graph.page_index);
    w.write_f64(graph.width_px);
    w.write_f64(graph.height_px);
    w.write_u8(render_profile_to_u8(graph.profile));
    w.write_var_u64(graph.root_key.raw());
    for pk in graph.plane_roots {
        w.write_var_u64(pk.raw());
    }
    w.write_var_u64(graph.next_key);
    w.write_u64_le(graph.root_hash);

    w.write_var_usize(graph.links.len());
    for link in &graph.links {
        write_link_annotation(w, intern, link);
    }

    w.write_var_usize(graph.nodes.len());
    for node in graph.nodes.values() {
        w.write_var_u64(node.key.raw());
        match node.parent {
            Some(pk) => {
                w.write_u8(1);
                w.write_var_u64(pk.raw());
            }
            None => w.write_u8(0),
        }
        w.write_u8(paint_plane_to_u8(node.plane));
        w.write_var_u64(node.version);
        write_retained_kind(w, intern, &node.kind);
        w.write_var_usize(node.children.len());
        for ck in &node.children {
            w.write_var_u64(ck.raw());
        }
    }
}

fn decode_retained_graph_body(
    r: &mut BinReader<'_>,
    intern: &InternTables,
) -> SceneProResult<RetainedSceneGraph> {
    let schema_version = r.read_var_u32()?;
    let revision = r.read_var_u64()?;
    let page_index = r.read_var_usize()?;
    let width_px = r.read_f64()?;
    let height_px = r.read_f64()?;
    let pt = r.read_u8()?;
    let profile = u8_to_render_profile(pt).ok_or_else(|| {
        SceneProError::MalformedSnapshot(format!("invalid RenderProfile tag {pt}"))
    })?;
    let root_key = NodeKey(r.read_var_u64()?);
    let plane_roots = [
        NodeKey(r.read_var_u64()?),
        NodeKey(r.read_var_u64()?),
        NodeKey(r.read_var_u64()?),
        NodeKey(r.read_var_u64()?),
    ];
    let next_key = r.read_var_u64()?;
    let stored_root_hash = r.read_u64_le()?;

    let link_count = r.read_var_usize()?;
    let mut links = Vec::with_capacity(link_count.min(256));
    for _ in 0..link_count {
        links.push(read_link_annotation(r, intern)?);
    }

    let node_count = r.read_var_usize()?;
    let mut nodes = BTreeMap::new();
    let mut id_index = BTreeMap::new();

    for _ in 0..node_count {
        let key = NodeKey(r.read_var_u64()?);
        let parent = if r.read_bool()? {
            Some(NodeKey(r.read_var_u64()?))
        } else {
            None
        };
        let plt = r.read_u8()?;
        let plane = u8_to_paint_plane(plt).ok_or_else(|| {
            SceneProError::MalformedSnapshot(format!("invalid PaintPlane tag {plt}"))
        })?;
        let version = r.read_var_u64()?;
        let kind = read_retained_kind(r, intern)?;
        let clen = r.read_var_usize()?;
        let mut children = Vec::with_capacity(clen.min(256));
        for _ in 0..clen {
            children.push(NodeKey(r.read_var_u64()?));
        }

        if let Some(sem_id) = kind.semantic_id() {
            id_index.insert(sem_id.to_string(), key);
        }
        let z_order = kind.z_order();
        nodes.insert(
            key,
            RetainedNode {
                key,
                parent,
                plane,
                kind,
                children,
                local_hash: 0,
                subtree_hash: 0,
                local_bounds: None,
                world_transform: Transform2D::identity(),
                world_clip: None,
                world_bounds: None,
                effective_opacity: 1.0,
                z_order,
                paint_order: 0,
                unbounded: false,
                opaque_cover: None,
                version,
                subtree_node_count: 1,
                subtree_command_count: 0,
            },
        );
    }

    let mut graph = RetainedSceneGraph {
        schema_version,
        revision,
        page_index,
        width_px,
        height_px,
        profile,
        links,
        root_key,
        plane_roots,
        nodes,
        id_index,
        next_key,
        root_hash: 0,
    };
    graph.validate_invariants()?;
    graph.recompute_all_caches();
    if graph.root_hash != stored_root_hash {
        return Err(SceneProError::InvariantViolation(format!(
            "decoded RetainedSceneGraph Merkle hash mismatch: stored 0x{stored_root_hash:016x}, recomputed 0x{:016x}",
            graph.root_hash
        )));
    }
    Ok(graph)
}

fn encode_diff_patch(w: &mut BinWriter, intern: &mut InternTables, patch: &SceneDiffPatch) {
    w.write_var_u64(patch.from_revision);
    w.write_var_u64(patch.to_revision);
    w.write_u64_le(patch.old_root_hash);
    w.write_u64_le(patch.new_root_hash);
    w.write_bool(patch.full_invalidation);

    w.write_var_usize(patch.mutations.len());
    for m in &patch.mutations {
        encode_mutation(w, intern, m);
    }

    w.write_var_usize(patch.old_dirty_rects.len());
    for r in &patch.old_dirty_rects {
        write_rect(w, r);
    }
    w.write_var_usize(patch.new_dirty_rects.len());
    for r in &patch.new_dirty_rects {
        write_rect(w, r);
    }
}

fn decode_diff_patch(
    r: &mut BinReader<'_>,
    intern: &InternTables,
) -> SceneProResult<SceneDiffPatch> {
    let from_revision = r.read_var_u64()?;
    let to_revision = r.read_var_u64()?;
    let old_root_hash = r.read_u64_le()?;
    let new_root_hash = r.read_u64_le()?;
    let full_invalidation = r.read_bool()?;

    let mlen = r.read_var_usize()?;
    let mut mutations = Vec::with_capacity(mlen.min(1024));
    for _ in 0..mlen {
        mutations.push(decode_mutation(r, intern)?);
    }

    let olen = r.read_var_usize()?;
    let mut old_dirty_rects = Vec::with_capacity(olen.min(1024));
    for _ in 0..olen {
        old_dirty_rects.push(read_rect(r)?);
    }

    let nlen = r.read_var_usize()?;
    let mut new_dirty_rects = Vec::with_capacity(nlen.min(1024));
    for _ in 0..nlen {
        new_dirty_rects.push(read_rect(r)?);
    }

    let mut dirty_rects = Vec::with_capacity(old_dirty_rects.len() + new_dirty_rects.len());
    dirty_rects.extend_from_slice(&old_dirty_rects);
    dirty_rects.extend_from_slice(&new_dirty_rects);

    Ok(SceneDiffPatch {
        from_revision,
        to_revision,
        old_root_hash,
        new_root_hash,
        mutations,
        dirty_rects,
        old_dirty_rects,
        new_dirty_rects,
        full_invalidation,
        ..SceneDiffPatch::default()
    })
}

fn encode_mutation(w: &mut BinWriter, intern: &mut InternTables, m: &SceneMutation) {
    match m {
        SceneMutation::InsertChild {
            parent,
            index,
            key,
            kind,
        } => {
            w.write_u8(0);
            w.write_var_u64(parent.raw());
            w.write_var_usize(*index);
            match key {
                Some(k) => {
                    w.write_u8(1);
                    w.write_var_u64(k.raw());
                }
                None => w.write_u8(0),
            }
            write_retained_kind(w, intern, kind);
        }
        SceneMutation::InsertSubtree {
            parent,
            index,
            node,
        } => {
            w.write_u8(1);
            w.write_var_u64(parent.raw());
            w.write_var_usize(*index);
            write_layer_node(w, intern, node);
        }
        SceneMutation::RemoveSubtree { key } => {
            w.write_u8(2);
            w.write_var_u64(key.raw());
        }
        SceneMutation::UpdateTransform { key, transform } => {
            w.write_u8(3);
            w.write_var_u64(key.raw());
            match transform {
                Some(t) => {
                    w.write_u8(1);
                    let tid = intern.intern_transform(*t);
                    w.write_var_u32(tid);
                }
                None => w.write_u8(0),
            }
        }
        SceneMutation::UpdateClip { key, clip } => {
            w.write_u8(4);
            w.write_var_u64(key.raw());
            match clip {
                Some(sh) => {
                    w.write_u8(1);
                    write_clip_shape(w, sh);
                }
                None => w.write_u8(0),
            }
        }
        SceneMutation::UpdateOpacity {
            key,
            opacity,
            blend_mode,
            isolation,
        } => {
            w.write_u8(5);
            w.write_var_u64(key.raw());
            w.write_f32(*opacity);
            w.write_u8(blend_mode_to_u8(*blend_mode));
            w.write_bool(*isolation);
        }
        SceneMutation::UpdateMetadata { key, metadata } => {
            w.write_u8(6);
            w.write_var_u64(key.raw());
            write_opt_metadata(w, intern, metadata.as_ref());
        }
        SceneMutation::UpdateLeafCommands { key, commands } => {
            w.write_u8(7);
            w.write_var_u64(key.raw());
            w.write_var_usize(commands.len());
            for cmd in commands {
                write_paint_command(w, intern, cmd);
            }
        }
        SceneMutation::MoveNode {
            key,
            new_parent,
            new_index,
        } => {
            w.write_u8(8);
            w.write_var_u64(key.raw());
            w.write_var_u64(new_parent.raw());
            w.write_var_usize(*new_index);
        }
        SceneMutation::ReorderChildren { parent, new_order } => {
            w.write_u8(9);
            w.write_var_u64(parent.raw());
            w.write_var_usize(new_order.len());
            for k in new_order {
                w.write_var_u64(k.raw());
            }
        }
        SceneMutation::ReplaceSubtree {
            target,
            replacement,
        } => {
            w.write_u8(10);
            w.write_var_u64(target.raw());
            write_layer_node(w, intern, replacement);
        }
        SceneMutation::UpdatePageGeometry {
            width_px,
            height_px,
            profile,
        } => {
            w.write_u8(11);
            w.write_f64(*width_px);
            w.write_f64(*height_px);
            w.write_u8(render_profile_to_u8(*profile));
        }
    }
}

fn decode_mutation(r: &mut BinReader<'_>, intern: &InternTables) -> SceneProResult<SceneMutation> {
    match r.read_u8()? {
        0 => {
            let parent = NodeKey(r.read_var_u64()?);
            let index = r.read_var_usize()?;
            let key = if r.read_bool()? {
                Some(NodeKey(r.read_var_u64()?))
            } else {
                None
            };
            let kind = read_retained_kind(r, intern)?;
            Ok(SceneMutation::InsertChild {
                parent,
                index,
                key,
                kind,
            })
        }
        1 => Ok(SceneMutation::InsertSubtree {
            parent: NodeKey(r.read_var_u64()?),
            index: r.read_var_usize()?,
            node: read_layer_node(r, intern)?,
        }),
        2 => Ok(SceneMutation::RemoveSubtree {
            key: NodeKey(r.read_var_u64()?),
        }),
        3 => {
            let key = NodeKey(r.read_var_u64()?);
            let transform = if r.read_bool()? {
                let tid = r.read_var_u32()?;
                Some(intern.get_transform(tid)?)
            } else {
                None
            };
            Ok(SceneMutation::UpdateTransform { key, transform })
        }
        4 => {
            let key = NodeKey(r.read_var_u64()?);
            let clip = if r.read_bool()? {
                Some(read_clip_shape(r)?)
            } else {
                None
            };
            Ok(SceneMutation::UpdateClip { key, clip })
        }
        5 => {
            let key = NodeKey(r.read_var_u64()?);
            let opacity = r.read_f32()?;
            let bt = r.read_u8()?;
            let blend_mode = u8_to_blend_mode(bt).ok_or_else(|| {
                SceneProError::MalformedSnapshot(format!("invalid BlendMode tag {bt}"))
            })?;
            let isolation = r.read_bool()?;
            Ok(SceneMutation::UpdateOpacity {
                key,
                opacity,
                blend_mode,
                isolation,
            })
        }
        6 => Ok(SceneMutation::UpdateMetadata {
            key: NodeKey(r.read_var_u64()?),
            metadata: read_opt_metadata(r, intern)?,
        }),
        7 => {
            let key = NodeKey(r.read_var_u64()?);
            let clen = r.read_var_usize()?;
            let mut commands = Vec::with_capacity(clen.min(1024));
            for _ in 0..clen {
                commands.push(read_paint_command(r, intern)?);
            }
            Ok(SceneMutation::UpdateLeafCommands { key, commands })
        }
        8 => Ok(SceneMutation::MoveNode {
            key: NodeKey(r.read_var_u64()?),
            new_parent: NodeKey(r.read_var_u64()?),
            new_index: r.read_var_usize()?,
        }),
        9 => {
            let parent = NodeKey(r.read_var_u64()?);
            let nlen = r.read_var_usize()?;
            let mut new_order = Vec::with_capacity(nlen.min(1024));
            for _ in 0..nlen {
                new_order.push(NodeKey(r.read_var_u64()?));
            }
            Ok(SceneMutation::ReorderChildren { parent, new_order })
        }
        10 => Ok(SceneMutation::ReplaceSubtree {
            target: NodeKey(r.read_var_u64()?),
            replacement: read_layer_node(r, intern)?,
        }),
        11 => {
            let width_px = r.read_f64()?;
            let height_px = r.read_f64()?;
            let pt = r.read_u8()?;
            let profile = u8_to_render_profile(pt).ok_or_else(|| {
                SceneProError::MalformedSnapshot(format!("invalid RenderProfile tag {pt}"))
            })?;
            Ok(SceneMutation::UpdatePageGeometry {
                width_px,
                height_px,
                profile,
            })
        }
        other => Err(SceneProError::MalformedSnapshot(format!(
            "invalid SceneMutation tag {other}"
        ))),
    }
}

fn encode_complexity_profile(w: &mut BinWriter, p: &SceneComplexityProfile) {
    w.write_var_usize(p.total_nodes);
    w.write_var_usize(p.leaf_nodes);
    w.write_var_usize(p.group_nodes);
    w.write_var_usize(p.isolation_group_nodes);
    w.write_var_usize(p.draw_call_count);
    w.write_var_usize(p.state_op_count);
    w.write_var_usize(p.max_clip_depth);
    w.write_f64(p.avg_clip_depth);
    w.write_var_usize(p.max_transform_depth);
    w.write_var_usize(p.max_opacity_depth);
    w.write_var_usize(p.max_tree_depth);
    w.write_var_usize(p.total_glyph_count);
    w.write_var_usize(p.text_run_count);
    w.write_f64(p.glyph_density_per_10k_px2);
    w.write_var_usize(p.path_verb_count);
    w.write_var_usize(p.image_count);
    w.write_var_usize(p.gradient_count);
    w.write_var_usize(p.hatch_count);
    w.write_var_usize(p.non_normal_blend_count);
    w.write_f64(p.overdraw_factor);
    w.write_f64(p.overdraw_factor_page);
    w.write_var_u32(p.peak_overdraw);
    w.write_f64(p.covered_cell_ratio);
    w.write_f64(p.complexity_score);

    // Compact run-length encoding (RLE) of heatmap cells!
    w.write_var_usize(p.heatmap.cols);
    w.write_var_usize(p.heatmap.rows);
    w.write_f64(p.heatmap.page_width_px);
    w.write_f64(p.heatmap.page_height_px);
    let mut runs: Vec<(u32, usize)> = Vec::new();
    for &cell in &p.heatmap.cells {
        if let Some(last) = runs.last_mut()
            && last.0 == cell
        {
            last.1 += 1;
        } else {
            runs.push((cell, 1));
        }
    }
    w.write_var_usize(runs.len());
    for (val, count) in runs {
        w.write_var_u32(val);
        w.write_var_usize(count);
    }
}

fn decode_complexity_profile(r: &mut BinReader<'_>) -> SceneProResult<SceneComplexityProfile> {
    let total_nodes = r.read_var_usize()?;
    let leaf_nodes = r.read_var_usize()?;
    let group_nodes = r.read_var_usize()?;
    let isolation_group_nodes = r.read_var_usize()?;
    let draw_call_count = r.read_var_usize()?;
    let state_op_count = r.read_var_usize()?;
    let max_clip_depth = r.read_var_usize()?;
    let avg_clip_depth = r.read_f64()?;
    let max_transform_depth = r.read_var_usize()?;
    let max_opacity_depth = r.read_var_usize()?;
    let max_tree_depth = r.read_var_usize()?;
    let total_glyph_count = r.read_var_usize()?;
    let text_run_count = r.read_var_usize()?;
    let glyph_density_per_10k_px2 = r.read_f64()?;
    let path_verb_count = r.read_var_usize()?;
    let image_count = r.read_var_usize()?;
    let gradient_count = r.read_var_usize()?;
    let hatch_count = r.read_var_usize()?;
    let non_normal_blend_count = r.read_var_usize()?;
    let overdraw_factor = r.read_f64()?;
    let overdraw_factor_page = r.read_f64()?;
    let peak_overdraw = r.read_var_u32()?;
    let covered_cell_ratio = r.read_f64()?;
    let complexity_score = r.read_f64()?;

    let cols = r.read_var_usize()?;
    let rows = r.read_var_usize()?;
    let page_width_px = r.read_f64()?;
    let page_height_px = r.read_f64()?;
    let expected_cells = cols.checked_mul(rows).ok_or_else(|| {
        SceneProError::MalformedSnapshot("heatmap dimensions overflow".to_string())
    })?;
    if expected_cells > MAX_DECODE_COUNT {
        return Err(SceneProError::MalformedSnapshot(format!(
            "heatmap cell count {expected_cells} exceeds limit"
        )));
    }
    let run_count = r.read_var_usize()?;
    let mut cells = Vec::with_capacity(expected_cells);
    for _ in 0..run_count {
        let val = r.read_var_u32()?;
        let count = r.read_var_usize()?;
        if cells.len().saturating_add(count) > expected_cells {
            return Err(SceneProError::MalformedSnapshot(
                "heatmap RLE exceeds grid dimensions".to_string(),
            ));
        }
        cells.resize(cells.len() + count, val);
    }
    if cells.len() != expected_cells {
        return Err(SceneProError::MalformedSnapshot(format!(
            "heatmap RLE decoded {} cells, expected {expected_cells}",
            cells.len()
        )));
    }

    Ok(SceneComplexityProfile {
        total_nodes,
        leaf_nodes,
        group_nodes,
        isolation_group_nodes,
        draw_call_count,
        state_op_count,
        max_clip_depth,
        avg_clip_depth,
        max_transform_depth,
        max_opacity_depth,
        max_tree_depth,
        total_glyph_count,
        text_run_count,
        glyph_density_per_10k_px2,
        path_verb_count,
        image_count,
        gradient_count,
        hatch_count,
        non_normal_blend_count,
        overdraw_factor,
        overdraw_factor_page,
        peak_overdraw,
        covered_cell_ratio,
        heatmap: OverdrawHeatmap {
            cols,
            rows,
            page_width_px,
            page_height_px,
            cells,
        },
        complexity_score,
    })
}
