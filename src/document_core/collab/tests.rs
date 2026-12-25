use super::audit_log::{ChainVerificationError, RevisionHash, RevisionLog};
use super::crdt::{
    Clock, CrdtDocument, CrdtItem, CrdtText, DeleteRange, FormatAttr, FormatOp, ItemId, ReplicaId,
    StateVector,
};
use super::ot::{DocOp, OtDocument, OtParagraph, OtTable, apply_doc_op, transform};
use super::presence::{
    AwarenessDelta, AwarenessState, CursorAnchor, ImeComposingState, PeerPresence, SelectionRange,
};
use super::sync::{
    apply_text_update, apply_update, decode_state_vector, decode_varint_u64,
    encode_state_as_update, encode_state_vector, encode_text_state_as_update, encode_varint_u64,
    merge_updates,
};
use crate::document_core::DocumentBuilder;

/// Deterministic xorshift64* PRNG for reproducible property/permutation tests (zero wall-clock).
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn gen_range(&mut self, upper: usize) -> usize {
        if upper == 0 {
            0
        } else {
            (self.next_u64() as usize) % upper
        }
    }

    fn shuffle<T>(&mut self, slice: &mut [T]) {
        for i in (1..slice.len()).rev() {
            let j = self.gen_range(i + 1);
            slice.swap(i, j);
        }
    }
}

#[derive(Clone)]
enum RawTextOp {
    Insert(CrdtItem),
    Delete(DeleteRange),
    Format(FormatOp),
}

fn apply_raw_op(text: &mut CrdtText, op: &RawTextOp) {
    match op {
        RawTextOp::Insert(it) => {
            text.integrate_item(it.clone());
        }
        RawTextOp::Delete(dr) => text.apply_delete(*dr),
        RawTextOp::Format(fo) => text.apply_format_op(fo.clone()),
    }
}

// ============================================================================
// 1. CRDT YATA/RGA Sequence, Mid-Run Split, Coalescing & SEC Convergence Tests
// ============================================================================

#[test]
fn crdt_run_length_coalescing_and_mid_run_split_with_hangul() {
    let mut t = CrdtText::new(ReplicaId(1));
    // Sequential character inserts should run-length coalesce into a single CrdtItem.
    t.insert(0, "한");
    t.insert(1, "글");
    t.insert(2, "문");
    t.insert(3, "서");
    assert_eq!(t.to_plain_text(), "한글문서");
    assert_eq!(
        t.item_count(),
        1,
        "sequential typing must coalesce into 1 item"
    );

    // Mid-run insert splits "한글문서" into "한글", "편집", "문서".
    t.insert(2, "편집");
    assert_eq!(t.to_plain_text(), "한글편집문서");
    assert!(t.item_count() >= 3);

    // Mid-run format mark splits cleanly on UTF-8 char boundaries.
    t.format_range(1, 3, FormatAttr::Bold(true));
    let spans = t.to_formatted_spans();
    assert_eq!(spans.len(), 3);
    assert_eq!(spans[0].text, "한");
    assert!(!spans[0].format.bold);
    assert_eq!(spans[1].text, "글편집");
    assert!(spans[1].format.bold);
    assert_eq!(spans[2].text, "문서");
    assert!(!spans[2].format.bold);

    // Mid-run delete removes "편" and keeps remaining formatting intact.
    t.delete(2, 1);
    assert_eq!(t.to_plain_text(), "한글집문서");
    let spans_after = t.to_formatted_spans();
    assert_eq!(spans_after[0].text, "한");
    assert_eq!(spans_after[1].text, "글집");
    assert!(spans_after[1].format.bold);
    assert_eq!(spans_after[2].text, "문서");
    assert!(!spans_after[2].format.bold);
}

#[test]
fn crdt_yata_nested_origin_all_six_permutations_converge() {
    // Base document: "AB" from Replica 0.
    let mut base = CrdtText::new(ReplicaId(0));
    let ab = base.insert(0, "AB").unwrap();

    // Replica 1 inserts "X" between A and B.
    let mut r1 = base.clone();
    r1.replica_id = ReplicaId(1);
    let op_x = r1.insert(1, "X").unwrap();

    // Replica 2 inserts "Y" between A and B.
    let mut r2 = base.clone();
    r2.replica_id = ReplicaId(2);
    let op_y = r2.insert(1, "Y").unwrap();

    // Replica 3 sees Y (not X) and inserts "Z" between Y and B, and "W" between A and Y.
    let mut r3 = r2.clone();
    r3.replica_id = ReplicaId(3);
    let op_z = r3.insert(2, "Z").unwrap();
    let op_w = r3.insert(1, "W").unwrap();

    let ops = [op_x, op_y, op_z, op_w];
    let perms: [[usize; 4]; 6] = [
        [0, 1, 2, 3],
        [1, 0, 2, 3],
        [1, 2, 3, 0],
        [3, 2, 1, 0], // completely reversed causal order (tests pending buffer!)
        [2, 0, 3, 1],
        [0, 3, 1, 2],
    ];

    let mut results = Vec::new();
    for perm in perms {
        let mut peer = CrdtText::new(ReplicaId(99));
        peer.integrate_item(ab.clone());
        for idx in perm {
            peer.integrate_item(ops[idx].clone());
        }
        assert_eq!(peer.pending_count(), 0);
        results.push(peer.to_plain_text());
    }

    for res in &results[1..] {
        assert_eq!(
            res, &results[0],
            "all delivery permutations must converge identically"
        );
    }
    assert_eq!(results[0].chars().count(), 6);
}

#[test]
fn crdt_three_replica_randomized_concurrent_permutations_sec() {
    let mut rng = Rng::new(0xC011_AB03_1337);
    let mut ops_pool: Vec<RawTextOp> = Vec::new();

    // Seed shared base text across 3 replicas.
    let mut r0 = CrdtText::new(ReplicaId(1));
    let seed_item = r0.insert(0, "Hello 한글 World!").unwrap();
    ops_pool.push(RawTextOp::Insert(seed_item));

    let mut replicas = [
        r0.clone(),
        {
            let mut x = r0.clone();
            x.replica_id = ReplicaId(2);
            x
        },
        {
            let mut x = r0;
            x.replica_id = ReplicaId(3);
            x
        },
    ];

    let snippets = ["α", "βγ", "가나", "!", "123", "🚀", "xy", "다"];
    let attrs = [
        FormatAttr::Bold(true),
        FormatAttr::Bold(false),
        FormatAttr::Italic(true),
        FormatAttr::Underline(true),
        FormatAttr::TextColor(0xD97706),
        FormatAttr::FontSizePt10(140),
    ];

    // 45 concurrent/interleaved edits across 3 replicas with intermittent partial gossip.
    for step in 0..45 {
        let rid = step % 3;
        let doc = &mut replicas[rid];
        let vlen = doc.visible_len();
        match rng.gen_range(10) {
            0..=5 => {
                let pos = rng.gen_range(vlen + 1);
                let s = snippets[rng.gen_range(snippets.len())];
                if let Some(it) = doc.insert(pos, s) {
                    ops_pool.push(RawTextOp::Insert(it));
                }
            }
            6..=7 if vlen > 0 => {
                let pos = rng.gen_range(vlen);
                let count = 1 + rng.gen_range(3.min(vlen - pos));
                for dr in doc.delete(pos, count) {
                    ops_pool.push(RawTextOp::Delete(dr));
                }
            }
            _ if vlen > 0 => {
                let pos = rng.gen_range(vlen);
                let count = 1 + rng.gen_range(4.min(vlen - pos));
                let attr = attrs[rng.gen_range(attrs.len())].clone();
                for fo in doc.format_range(pos, count, attr) {
                    ops_pool.push(RawTextOp::Format(fo));
                }
            }
            _ => {}
        }

        // Occasional gossip between two random replicas to create deep causal chains.
        if step % 5 == 4 {
            let src = rng.gen_range(3);
            let dst = (src + 1) % 3;
            let snapshot = replicas[src].clone();
            replicas[dst].merge_from(&snapshot);
        }
    }

    // Replay the entire op pool in 12 completely different random permutations (+ duplicates).
    let mut reference_text: Option<String> = None;
    let mut reference_spans = None;

    for trial in 0..12 {
        let mut perm = ops_pool.clone();
        rng.shuffle(&mut perm);
        // Inject duplicate ops to verify idempotency.
        if !perm.is_empty() {
            let dup = perm[trial % perm.len()].clone();
            perm.push(dup);
        }

        let mut peer = CrdtText::new(ReplicaId(100 + trial as u64));
        for op in &perm {
            apply_raw_op(&mut peer, op);
        }
        assert_eq!(peer.pending_count(), 0, "all causal deps must drain");

        let plain = peer.to_plain_text();
        let spans = peer.to_formatted_spans();
        if let Some(ref expected) = reference_text {
            assert_eq!(&plain, expected, "trial {trial} text diverged");
            assert_eq!(
                &spans,
                reference_spans.as_ref().unwrap(),
                "trial {trial} formatting diverged"
            );
        } else {
            reference_text = Some(plain);
            reference_spans = Some(spans);
        }
    }

    // All 3 original replicas after full gossip must also match the reference identically.
    for i in 0..3 {
        for j in 0..3 {
            if i != j {
                let other = replicas[j].clone();
                replicas[i].merge_from(&other);
            }
        }
        assert_eq!(
            &replicas[i].to_plain_text(),
            reference_text.as_ref().unwrap()
        );
        assert_eq!(
            &replicas[i].to_formatted_spans(),
            reference_spans.as_ref().unwrap()
        );
    }
}

#[test]
fn crdt_five_replica_concurrent_chaos_sync_sec() {
    let mut rng = Rng::new(0x5555_AAAA_BEEF_4242);
    let mut peers: Vec<CrdtText> = (1..=5).map(|i| CrdtText::new(ReplicaId(i))).collect();
    peers[0].insert(0, "BaseDocument");
    let init_update = encode_text_state_as_update(&peers[0], &StateVector::new());
    for peer in &mut peers[1..] {
        apply_text_update(peer, &init_update).unwrap();
    }

    let words = ["A", "BB", "한", "글", "ZZ", "!", "9"];
    let attrs = [
        FormatAttr::Bold(true),
        FormatAttr::Italic(true),
        FormatAttr::Strikeout(true),
        FormatAttr::TextColor(0x1D4ED8),
    ];

    // 4 rounds of independent edits across 5 replicas followed by random pairwise binary sync.
    for _round in 0..4 {
        for peer in &mut peers {
            for _ in 0..4 {
                let vlen = peer.visible_len();
                match rng.gen_range(5) {
                    0..=2 => {
                        let pos = rng.gen_range(vlen + 1);
                        let w = words[rng.gen_range(words.len())];
                        peer.insert(pos, w);
                    }
                    3 if vlen > 0 => {
                        let pos = rng.gen_range(vlen);
                        peer.delete(pos, 1);
                    }
                    _ if vlen > 0 => {
                        let pos = rng.gen_range(vlen);
                        let len = 1 + rng.gen_range(3.min(vlen - pos));
                        let a = attrs[rng.gen_range(attrs.len())].clone();
                        peer.format_range(pos, len, a);
                    }
                    _ => {}
                }
            }
        }

        // Partial random ring gossip using compact binary delta updates.
        for _ in 0..6 {
            let src = rng.gen_range(5);
            let dst = (src + 1 + rng.gen_range(4)) % 5;
            let dst_sv = peers[dst].state_vector();
            let delta = encode_text_state_as_update(&peers[src], &dst_sv);
            apply_text_update(&mut peers[dst], &delta).unwrap();
        }
    }

    // Final all-to-all sync via merged binary delta update.
    let empty_sv = StateVector::new();
    let full_updates: Vec<Vec<u8>> = peers
        .iter()
        .map(|p| encode_text_state_as_update(p, &empty_sv))
        .collect();
    let slices: Vec<&[u8]> = full_updates.iter().map(Vec::as_slice).collect();
    let merged = merge_updates(&slices).unwrap();

    for peer in &mut peers {
        apply_text_update(peer, &merged).unwrap();
    }

    let expected_text = peers[0].to_plain_text();
    let expected_spans = peers[0].to_formatted_spans();
    for (idx, peer) in peers.iter().enumerate().skip(1) {
        assert_eq!(
            peer.to_plain_text(),
            expected_text,
            "replica {idx} text mismatch"
        );
        assert_eq!(
            peer.to_formatted_spans(),
            expected_spans,
            "replica {idx} format spans mismatch"
        );
    }
}

#[test]
fn crdt_out_of_order_delete_and_format_before_insert() {
    let mut a = CrdtText::new(ReplicaId(1));
    let item = a.insert(0, "abcdef").unwrap();
    let fmts = a.format_range(0, 6, FormatAttr::Bold(true));
    let dels = a.delete(2, 2); // deletes "cd"

    // Replica B receives delete and format BEFORE the insert arrives!
    let mut b = CrdtText::new(ReplicaId(2));
    for dr in &dels {
        b.apply_delete(*dr);
    }
    for fo in &fmts {
        b.apply_format_op(fo.clone());
    }
    assert_eq!(b.to_plain_text(), "");

    // Now the insert arrives late.
    b.integrate_item(item);
    assert_eq!(b.to_plain_text(), "abef");
    let spans = b.to_formatted_spans();
    assert_eq!(spans.len(), 1);
    assert_eq!(spans[0].text, "abef");
    assert!(spans[0].format.bold);
}

#[test]
fn crdt_document_bridge_paragraphs_and_tables_with_document_core() {
    let core = DocumentBuilder::new()
        .title("협업 보고서")
        .heading(1, "요약")
        .paragraph("본문 내용입니다.")
        .table_from_rows(["항목", "금액"], [["서버", "1000"], ["유지보수", "500"]])
        .build_core();

    let mut r1 = CrdtDocument::from_document_core(&core, ReplicaId(1));
    let mut r2 = r1.fork_as_replica(ReplicaId(2));

    let block_ids = r1.visible_block_ids();
    assert_eq!(block_ids.len(), 3);
    let body_para_id = block_ids[1];
    let table_id = block_ids[2];

    // Concurrent edits: R1 edits body paragraph & inserts a row; R2 edits cell (1, 1) & formats heading.
    r1.insert_text_in_paragraph(body_para_id, 0, "[수정] ");
    r1.insert_table_row(table_id, 0);

    r2.insert_cell_text(table_id, 1, 1, 4, "원");
    r2.format_paragraph_range(block_ids[0], 0, 2, FormatAttr::Italic(true));

    // Sync via binary delta wire protocol in both directions.
    let sv1 = r1.state_vector();
    let sv2 = r2.state_vector();
    let u1_to_2 = encode_state_as_update(&r1, &sv2);
    let u2_to_1 = encode_state_as_update(&r2, &sv1);

    apply_update(&mut r2, &u1_to_2).unwrap();
    apply_update(&mut r1, &u2_to_1).unwrap();

    let core1 = r1.to_document_core();
    let core2 = r2.to_document_core();
    assert_eq!(core1.to_plain_text(), core2.to_plain_text());
    assert!(core1.to_plain_text().contains("[수정] 본문 내용입니다."));
    assert!(core1.to_plain_text().contains("1000원"));
    assert_eq!(core1.info().table_count, 1);
    assert_eq!(core1.document().summary.title, "협업 보고서");
}

// ============================================================================
// 2. Binary Delta Wire Protocol & Fuzz Resilience Tests
// ============================================================================

#[test]
fn sync_varint_and_state_vector_round_trip() {
    let values = [0u64, 1, 127, 128, 255, 16_384, u32::MAX as u64, u64::MAX];
    for &v in &values {
        let mut buf = Vec::new();
        encode_varint_u64(v, &mut buf);
        let mut cursor = 0;
        let decoded = decode_varint_u64(&buf, &mut cursor).unwrap();
        assert_eq!(decoded, v);
        assert_eq!(cursor, buf.len());
    }

    let mut sv = StateVector::new();
    sv.observe(ReplicaId(42), Clock(12_345));
    sv.observe(ReplicaId(1), Clock(999_999));
    sv.observe(ReplicaId(u64::MAX), Clock(7));

    let enc1 = encode_state_vector(&sv);
    let enc2 = encode_state_vector(&sv);
    assert_eq!(
        enc1, enc2,
        "state vector encoding must be byte-deterministic"
    );
    let dec = decode_state_vector(&enc1).unwrap();
    assert_eq!(dec, sv);
}

#[test]
fn sync_incremental_delta_and_merge_updates() {
    let mut doc_a = CrdtDocument::new(ReplicaId(1));
    let p0 = doc_a.insert_paragraph(0, "Initial content ");
    let full = encode_state_as_update(&doc_a, &StateVector::new());

    let mut doc_b = CrdtDocument::new(ReplicaId(2));
    apply_update(&mut doc_b, &full).unwrap();
    let sv_after_init = doc_b.state_vector();

    // Incremental edits on A and B.
    doc_a.insert_text_in_paragraph(p0, 16, "from Alice.");
    doc_a.format_paragraph_range(p0, 0, 7, FormatAttr::Bold(true));
    let delta_a = encode_state_as_update(&doc_a, &sv_after_init);
    assert!(
        delta_a.len() < full.len() + 64,
        "incremental delta should be compact"
    );

    doc_b.insert_text_in_paragraph(p0, 0, "Prefix: ");
    let delta_b = encode_state_as_update(&doc_b, &sv_after_init);

    // Merge full + delta_a + delta_b into a single update and hydrate fresh Replica 3.
    let merged = merge_updates(&[&full, &delta_a, &delta_b]).unwrap();
    let mut doc_c = CrdtDocument::new(ReplicaId(3));
    apply_update(&mut doc_c, &merged).unwrap();

    apply_update(&mut doc_a, &delta_b).unwrap();
    apply_update(&mut doc_b, &delta_a).unwrap();

    assert_eq!(
        doc_a.to_document_core().to_plain_text(),
        doc_c.to_document_core().to_plain_text()
    );
    assert_eq!(
        doc_b.to_document_core().to_plain_text(),
        doc_c.to_document_core().to_plain_text()
    );
}

#[test]
fn sync_malformed_and_corrupt_frames_are_safely_rejected() {
    let mut text = CrdtText::new(ReplicaId(1));
    text.insert(0, "valid payload");
    let valid_text_frame = encode_text_state_as_update(&text, &StateVector::new());
    let valid_sv_frame = encode_state_vector(&text.state_vector());

    let mut doc = CrdtDocument::new(ReplicaId(1));
    doc.insert_paragraph(0, "valid doc");
    let valid_doc_frame = encode_state_as_update(&doc, &StateVector::new());

    // 1. Empty / short frames
    assert!(decode_state_vector(&[]).is_err());
    assert!(decode_state_vector(&[0u8; 4]).is_err());
    assert!(apply_text_update(&mut text, &[]).is_err());
    assert!(apply_update(&mut doc, &[1, 2, 3]).is_err());

    // 2. Truncated at every prefix length
    for cut in 0..valid_doc_frame.len() {
        assert!(
            apply_update(&mut doc, &valid_doc_frame[..cut]).is_err(),
            "truncated doc frame at len {cut} must fail"
        );
    }
    for cut in 0..valid_sv_frame.len() {
        assert!(decode_state_vector(&valid_sv_frame[..cut]).is_err());
    }

    // 3. Single-bit flip anywhere in frame caught by CRC32
    for bit_pos in 0..valid_text_frame.len() {
        let mut flipped = valid_text_frame.clone();
        flipped[bit_pos] ^= 0x01;
        assert!(
            apply_text_update(&mut text, &flipped).is_err(),
            "bit flip at byte {bit_pos} must be rejected"
        );
    }

    // 4. Frame kind mismatch (text frame passed to doc apply, doc frame passed to text apply)
    assert!(apply_update(&mut doc, &valid_text_frame).is_err());
    assert!(apply_text_update(&mut text, &valid_doc_frame).is_err());
    assert!(merge_updates(&[&valid_text_frame, &valid_doc_frame]).is_err());

    // 5. Varint overflow (>10 continuation bytes)
    let mut cur = 0;
    assert!(decode_varint_u64(&[0x80; 11], &mut cur).is_err());

    // 6. Malicious huge declared length with valid CRC (OOM DoS guard)
    let mut crafted = Vec::new();
    crafted.extend_from_slice(b"HWSV");
    crafted.push(1); // version
    encode_varint_u64(999_999, &mut crafted); // huge entry count, zero remaining bytes!
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in &crafted {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    crafted.extend_from_slice(&(!crc).to_le_bytes());
    assert!(decode_state_vector(&crafted).is_err());

    // 7. Random fuzz bytes never panic
    let mut rng = Rng::new(0xF022_F022);
    for _ in 0..64 {
        let len = rng.gen_range(96);
        let garbage: Vec<u8> = (0..len).map(|_| rng.next_u64() as u8).collect();
        let _ = decode_state_vector(&garbage);
        let _ = apply_text_update(&mut text, &garbage);
        let _ = apply_update(&mut doc, &garbage);
    }
}

// ============================================================================
// 3. Structured OT TP1 Convergence Matrix Tests (All 10 DocOp Variants)
// ============================================================================

fn assert_tp1(base: &OtDocument, a: &DocOp, b: &DocOp, label: &str) {
    let (a_prime, b_prime) = transform(a, b);

    let mut path_ab = base.clone();
    apply_doc_op(&mut path_ab, a)
        .unwrap_or_else(|e| panic!("[{label}] apply(base, a) failed: {e}"));
    apply_doc_op(&mut path_ab, &b_prime)
        .unwrap_or_else(|e| panic!("[{label}] apply(base+a, b') failed: {e}"));

    let mut path_ba = base.clone();
    apply_doc_op(&mut path_ba, b)
        .unwrap_or_else(|e| panic!("[{label}] apply(base, b) failed: {e}"));
    apply_doc_op(&mut path_ba, &a_prime)
        .unwrap_or_else(|e| panic!("[{label}] apply(base+b, a') failed: {e}"));

    assert_eq!(
        path_ab, path_ba,
        "TP1 VIOLATION on [{label}]:\n  a={a:?}\n  b={b:?}\n  a'={a_prime:?}\n  b'={b_prime:?}"
    );
}

fn sample_ot_doc() -> OtDocument {
    let mut tbl = OtTable::new(1, 3, 3);
    for (r, row) in tbl.rows.iter_mut().enumerate().take(3) {
        for (c, cell) in row.iter_mut().enumerate().take(3) {
            *cell = format!("R{r}C{c}");
        }
    }
    OtDocument {
        title: "OT Test".to_string(),
        paragraphs: vec![
            OtParagraph::from_text("abcdefghij"),
            OtParagraph::from_text("0123456789"),
            OtParagraph::from_text("가나다라마바사"),
        ],
        tables: vec![tbl],
    }
}

#[test]
fn ot_tp1_full_10x10_operation_matrix() {
    let base = sample_ot_doc();

    // Representative operations covering ALL 10 DocOp variants with maximal overlap/conflict!
    let ops: Vec<(&str, DocOp)> = vec![
        (
            "InsertText",
            DocOp::InsertText {
                para: 0,
                offset: 4,
                text: "XY".into(),
            },
        ),
        (
            "DeleteText",
            DocOp::DeleteText {
                para: 0,
                offset: 2,
                len: 5,
            },
        ),
        (
            "FormatRange",
            DocOp::FormatRange {
                para: 0,
                start: 1,
                end: 7,
                attr: FormatAttr::Bold(true),
            },
        ),
        ("SplitPara", DocOp::SplitPara { para: 0, offset: 4 }),
        ("MergePara", base.make_merge_para(0).unwrap()),
        ("InsertRow", DocOp::InsertRow { table: 0, row: 1 }),
        ("DeleteRow", DocOp::DeleteRow { table: 0, row: 1 }),
        ("InsertCol", DocOp::InsertCol { table: 0, col: 1 }),
        ("DeleteCol", DocOp::DeleteCol { table: 0, col: 1 }),
        (
            "SetCellText",
            DocOp::SetCellText {
                table: 0,
                row: 1,
                col: 1,
                text: "EDITED_A".into(),
            },
        ),
    ];

    let alt_ops: Vec<(&str, DocOp)> = vec![
        (
            "InsertText_B",
            DocOp::InsertText {
                para: 0,
                offset: 4,
                text: "한글".into(),
            },
        ),
        (
            "DeleteText_B",
            DocOp::DeleteText {
                para: 0,
                offset: 4,
                len: 4,
            },
        ),
        (
            "FormatRange_B",
            DocOp::FormatRange {
                para: 0,
                start: 3,
                end: 9,
                attr: FormatAttr::Bold(false),
            },
        ),
        ("SplitPara_B", DocOp::SplitPara { para: 0, offset: 6 }),
        ("MergePara_B", base.make_merge_para(1).unwrap()),
        ("InsertRow_B", DocOp::InsertRow { table: 0, row: 1 }),
        ("DeleteRow_B", DocOp::DeleteRow { table: 0, row: 2 }),
        ("InsertCol_B", DocOp::InsertCol { table: 0, col: 1 }),
        ("DeleteCol_B", DocOp::DeleteCol { table: 0, col: 2 }),
        (
            "SetCellText_B",
            DocOp::SetCellText {
                table: 0,
                row: 1,
                col: 1,
                text: "EDITED_B".into(),
            },
        ),
    ];

    // Test every single pair in the 10x10 matrix in BOTH directions!
    for (name_a, op_a) in &ops {
        for (name_b, op_b) in &alt_ops {
            assert_tp1(&base, op_a, op_b, &format!("{name_a} x {name_b}"));
            assert_tp1(&base, op_b, op_a, &format!("{name_b} x {name_a}"));
        }
    }

    // Explicit same-op identity / tie-break edge cases.
    assert_tp1(
        &base,
        &DocOp::SplitPara { para: 0, offset: 5 },
        &DocOp::SplitPara { para: 0, offset: 5 },
        "SplitPara identical offset",
    );
    assert_tp1(
        &base,
        &base.make_merge_para(0).unwrap(),
        &base.make_merge_para(0).unwrap(),
        "MergePara identical para",
    );
    assert_tp1(
        &base,
        &DocOp::DeleteRow { table: 0, row: 1 },
        &DocOp::DeleteRow { table: 0, row: 1 },
        "DeleteRow identical row",
    );
    assert_tp1(
        &base,
        &DocOp::DeleteCol { table: 0, col: 1 },
        &DocOp::DeleteCol { table: 0, col: 1 },
        "DeleteCol identical col",
    );
}

#[test]
fn ot_tp1_randomized_property_fuzz_including_batches() {
    let mut rng = Rng::new(0x0771_2026_ABCD);
    let base = sample_ot_doc();

    let gen_op = |rng: &mut Rng, doc: &OtDocument| -> DocOp {
        let p_cnt = doc.paragraphs.len();
        let t = &doc.tables[0];
        match rng.gen_range(10) {
            0 => {
                let para = rng.gen_range(p_cnt);
                let len = doc.paragraphs[para].char_len();
                let offset = rng.gen_range(len + 1);
                let choices = ["+", "ab", "한글", "!"];
                DocOp::InsertText {
                    para,
                    offset,
                    text: choices[rng.gen_range(choices.len())].into(),
                }
            }
            1 => {
                let para = rng.gen_range(p_cnt);
                let len = doc.paragraphs[para].char_len();
                let offset = rng.gen_range(len.max(1));
                let del_len = rng.gen_range((len - offset).min(5) + 1);
                DocOp::DeleteText {
                    para,
                    offset,
                    len: del_len,
                }
            }
            2 => {
                let para = rng.gen_range(p_cnt);
                let len = doc.paragraphs[para].char_len();
                let a = rng.gen_range(len + 1);
                let b = rng.gen_range(len + 1);
                let (start, end) = if a <= b { (a, b) } else { (b, a) };
                let attrs = [
                    FormatAttr::Bold(true),
                    FormatAttr::Bold(false),
                    FormatAttr::Italic(true),
                    FormatAttr::TextColor(0x059669),
                ];
                DocOp::FormatRange {
                    para,
                    start,
                    end,
                    attr: attrs[rng.gen_range(attrs.len())].clone(),
                }
            }
            3 => {
                let para = rng.gen_range(p_cnt);
                let len = doc.paragraphs[para].char_len();
                DocOp::SplitPara {
                    para,
                    offset: rng.gen_range(len + 1),
                }
            }
            4 => {
                let para = rng.gen_range(p_cnt - 1);
                doc.make_merge_para(para).unwrap()
            }
            5 => DocOp::InsertRow {
                table: 0,
                row: rng.gen_range(t.row_count() + 1),
            },
            6 => DocOp::DeleteRow {
                table: 0,
                row: rng.gen_range(t.row_count()),
            },
            7 => DocOp::InsertCol {
                table: 0,
                col: rng.gen_range(t.col_count() + 1),
            },
            8 => DocOp::DeleteCol {
                table: 0,
                col: rng.gen_range(t.col_count()),
            },
            _ => DocOp::SetCellText {
                table: 0,
                row: rng.gen_range(t.row_count()),
                col: rng.gen_range(t.col_count()),
                text: format!("v{}", rng.gen_range(100)),
            },
        }
    };

    for trial in 0..250 {
        let a = gen_op(&mut rng, &base);
        let b = gen_op(&mut rng, &base);
        assert_tp1(&base, &a, &b, &format!("fuzz_single_{trial}"));
    }

    // Batch vs single & Batch vs Batch TP1 test (validates matrix composition).
    let batch_a = DocOp::Batch(vec![
        DocOp::InsertText {
            para: 0,
            offset: 2,
            text: "AA".into(),
        },
        DocOp::FormatRange {
            para: 0,
            start: 0,
            end: 6,
            attr: FormatAttr::Italic(true),
        },
        DocOp::InsertRow { table: 0, row: 1 },
    ]);
    let batch_b = DocOp::Batch(vec![
        DocOp::DeleteText {
            para: 0,
            offset: 1,
            len: 4,
        },
        DocOp::SetCellText {
            table: 0,
            row: 1,
            col: 2,
            text: "UPDATED".into(),
        },
    ]);
    assert_tp1(&base, &batch_a, &batch_b, "batch_a x batch_b");
    assert_tp1(&base, &batch_b, &batch_a, "batch_b x batch_a");

    // Round-trip OtDocument <-> DocumentCore.
    let mut applied = base.clone();
    applied.apply(&batch_a).unwrap();
    let roundtrip = OtDocument::from_document_core(&applied.to_document_core());
    assert_eq!(roundtrip.paragraphs[0].text, applied.paragraphs[0].text);
    assert_eq!(roundtrip.tables[0].rows, applied.tables[0].rows);
}

// ============================================================================
// 4. Multi-User Awareness & Logical-Tick Expiry Tests
// ============================================================================

#[test]
fn presence_cursors_multirange_ime_delta_and_expiry() {
    let mut alice = AwarenessState::new(ReplicaId(1), 10);
    alice.set_local_author("Alice", "#2563EB");
    alice.set_local_selections(vec![
        SelectionRange::new(CursorAnchor::new(0, 0, 5), CursorAnchor::new(0, 0, 2)),
        SelectionRange::new(CursorAnchor::new(0, 1, 0), CursorAnchor::new(0, 1, 4)),
    ]);
    alice.set_local_ime(Some(ImeComposingState::active_at(
        CursorAnchor::new(0, 1, 4),
        "ㅎㅏㄴ",
    )));

    let sel0 = alice.peer(ReplicaId(1)).unwrap().selections[0];
    assert!(!sel0.is_collapsed());
    assert_eq!(
        sel0.normalized(),
        (CursorAnchor::new(0, 0, 2), CursorAnchor::new(0, 0, 5))
    );
    assert_eq!(alice.composing_peers().len(), 1);

    // Broadcast Alice's delta over wire bytes to Bob.
    let delta = alice.take_delta();
    assert_eq!(delta.updates.len(), 1);
    assert!(alice.take_delta().is_empty(), "delta must drain cleanly");

    let wire = delta.encode_bytes().unwrap();
    let decoded = AwarenessDelta::decode_bytes(&wire).unwrap();

    let mut bob = AwarenessState::new(ReplicaId(2), 10);
    bob.set_local_author("Bob", "#16A34A");
    assert_eq!(bob.apply_delta(&decoded), 1);
    assert_eq!(bob.active_count(), 2);
    assert!(bob.peer(ReplicaId(1)).unwrap().is_composing());

    // Stale LWW update for Alice must be rejected.
    let mut stale = PeerPresence::new(ReplicaId(1), "OldAlice", "#000000");
    stale.logical_clock = 1;
    assert!(!bob.upsert_peer(stale));
    assert_eq!(bob.peer(ReplicaId(1)).unwrap().author_name, "Alice");

    // Advance logical ticks: at tick 9 Alice is still alive; at tick 10 Alice expires (Bob stays).
    assert!(bob.advance_tick(9).is_empty());
    assert_eq!(bob.active_count(), 2);

    let expired = bob.advance_tick(1);
    assert_eq!(expired, vec![ReplicaId(1)]);
    assert_eq!(bob.active_count(), 1);
    assert!(bob.peer(ReplicaId(1)).is_none());
    assert!(bob.peer(ReplicaId(2)).is_some());

    // Expiry removal is propagated in the next outgoing delta.
    let removal_delta = bob.take_delta();
    assert_eq!(removal_delta.removed, vec![ReplicaId(1)]);
}

// ============================================================================
// 5. SHA-256 Hash-Chained Revision Log, Branching, Checkout & Tamper Detection
// ============================================================================

#[test]
fn audit_log_hash_chain_branching_checkout_and_tamper_detection() {
    let mut log = RevisionLog::new();
    let mut doc = CrdtDocument::new(ReplicaId(1));

    // Commit 1 (genesis)
    let p0 = doc.insert_paragraph(0, "Draft v1");
    let sv0 = StateVector::new();
    let d1 = encode_state_as_update(&doc, &sv0);
    let sv1 = doc.state_vector();
    let h1 = log.commit("alice", 100, "Initial draft", d1);
    assert_eq!(h1.to_hex().len(), 64);
    assert_eq!(RevisionHash::from_hex(&h1.to_hex()).unwrap(), h1);

    // Tag genesis immutably.
    log.create_tag("v1.0", h1).unwrap();
    assert!(
        log.create_tag("v1.0", h1).is_err(),
        "tags must be immutable"
    );

    // Commit 2 on main
    doc.insert_text_in_paragraph(p0, 8, " — reviewed");
    let d2 = encode_state_as_update(&doc, &sv1);
    let h2 = log.commit("bob", 200, "Add review note", d2);
    assert_eq!(log.get(&h2).unwrap().parent_hash, Some(h1));

    // Create a feature branch at h1 and commit divergent edit.
    log.create_branch("feature", h1).unwrap();
    log.switch_branch("feature").unwrap();
    let mut feat_doc = log.checkout_revision(&h1, ReplicaId(2)).unwrap();
    assert_eq!(feat_doc.to_document_core().to_plain_text(), "Draft v1");
    let feat_sv1 = feat_doc.state_vector();
    feat_doc.insert_text_in_paragraph(p0, 8, " [experimental]");
    let d_feat = encode_state_as_update(&feat_doc, &feat_sv1);
    let h_feat = log.commit("carol", 250, "Experimental branch edit", d_feat);

    // Full chain verification passes.
    assert!(log.verify_chain().is_ok());

    // Checkout main, tag v1.0, and feature branch — all reconstruct exact historical state!
    let checked_v1 = log.checkout_ref("v1.0", ReplicaId(10)).unwrap();
    assert_eq!(checked_v1.to_document_core().to_plain_text(), "Draft v1");

    let checked_main = log.checkout_ref("main", ReplicaId(11)).unwrap();
    assert_eq!(
        checked_main.to_document_core().to_plain_text(),
        "Draft v1 — reviewed"
    );

    let checked_feat = log.checkout_revision(&h_feat, ReplicaId(12)).unwrap();
    assert_eq!(
        checked_feat.to_document_core().to_plain_text(),
        "Draft v1 [experimental]"
    );

    // --- Tamper detection tests ---
    // 1. Tamper with ancestor summary
    let mut tampered_summary = log.clone();
    tampered_summary.revisions.get_mut(&h1).unwrap().summary = "Forged summary".to_string();
    assert!(matches!(
        tampered_summary.verify_chain(),
        Err(ChainVerificationError::HashMismatch { revision, .. }) if revision == h1
    ));
    assert!(
        tampered_summary
            .checkout_revision(&h2, ReplicaId(99))
            .is_err()
    );

    // 2. Tamper with delta payload byte
    let mut tampered_delta = log.clone();
    tampered_delta.revisions.get_mut(&h2).unwrap().delta[0] ^= 0xFF;
    assert!(matches!(
        tampered_delta.verify_chain(),
        Err(ChainVerificationError::HashMismatch { revision, .. }) if revision == h2
    ));
    assert!(
        tampered_delta
            .checkout_revision(&h2, ReplicaId(99))
            .is_err()
    );

    // 3. Tamper with parent linkage
    let mut tampered_parent = log.clone();
    tampered_parent.revisions.get_mut(&h2).unwrap().parent_hash = Some(RevisionHash([0xAA; 32]));
    assert!(matches!(
        tampered_parent.verify_chain(),
        Err(ChainVerificationError::HashMismatch { revision, .. }) if revision == h2
    ));

    // 4. Verify `ItemId` / `Clock` / `ReplicaId` basic helpers
    let id = ItemId::new(ReplicaId(7), 42);
    assert_eq!(id.offset(3), ItemId::new(ReplicaId(7), 45));
}
