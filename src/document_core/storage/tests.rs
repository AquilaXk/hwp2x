use super::*;
use std::collections::{HashMap, HashSet};

/// Simple deterministic xorshift64* PRNG for reproducible fuzz/oracle testing (100% WASM-safe).
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed)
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
}

/// Oracle helper computing 0-indexed [`LineCol`] from a plain `&str`.
fn oracle_byte_to_line_col(s: &str, byte_offset: usize) -> LineCol {
    assert!(s.is_char_boundary(byte_offset));
    let prefix = &s[..byte_offset];
    let line = prefix.bytes().filter(|&b| b == b'\n').count();
    let line_start = prefix.rfind('\n').map_or(0, |idx| idx + 1);
    let line_slice = &s[line_start..byte_offset];
    LineCol {
        line,
        byte_col: line_slice.len(),
        char_col: line_slice.chars().count(),
        utf16_col: line_slice.encode_utf16().count(),
    }
}

/// Oracle helper computing the starting byte offset of 0-indexed `line`.
fn oracle_line_to_byte(s: &str, line: usize) -> Option<usize> {
    if line == 0 {
        return Some(0);
    }
    let mut seen = 0usize;
    for (idx, b) in s.bytes().enumerate() {
        if b == b'\n' {
            seen += 1;
            if seen == line {
                return Some(idx + 1);
            }
        }
    }
    None
}

/// Oracle helper converting UTF-16 offset to exact UTF-8 byte offset (`None` mid-surrogate).
fn oracle_utf16_to_byte(s: &str, utf16_offset: usize) -> Option<usize> {
    let mut u16_acc = 0usize;
    for (b_idx, ch) in s.char_indices() {
        if u16_acc == utf16_offset {
            return Some(b_idx);
        }
        let step = ch.len_utf16();
        if u16_acc + step > utf16_offset {
            return None;
        }
        u16_acc += step;
    }
    if u16_acc == utf16_offset {
        Some(s.len())
    } else {
        None
    }
}

fn char_boundaries(s: &str) -> Vec<usize> {
    let mut out: Vec<usize> = s.char_indices().map(|(i, _)| i).collect();
    out.push(s.len());
    out
}

// =============================================================================
// 1. PieceTable Tests (2,500+ randomized oracle ops + Korean + Emoji + Multi-MB)
// =============================================================================

#[test]
fn piece_table_randomized_oracle_2500_ops_with_korean_and_emoji() {
    let snippets: &[&str] = &[
        "a",
        "hello ",
        "world\n",
        "\n",
        "\n\n",
        "한글",
        "대한민국 만세!\n",
        "문서편집기 테스트: 가나다라마바사\n",
        "文書編纂",
        "🚀",
        "📄🇰🇷😀",
        "mixed 한A🚀\nline2 한글\n",
        "0123456789abcdef",
        "",
    ];

    let mut rng = Rng::new(0xDEAD_BEEF_CAFE_BABE);
    let initial = "초기 문서 내용\nHello HWP Engine 🚀\n세 번째 줄입니다.\n";
    let mut pt = PieceTable::from_text(initial);
    let mut oracle = initial.to_string();

    for step in 0..2_500usize {
        let op = rng.gen_range(100);
        if op < 52 {
            // Insert at random valid char boundary (sometimes large multi-chunk insert).
            let bounds = char_boundaries(&oracle);
            let pos = bounds[rng.gen_range(bounds.len())];
            let text: String = if op == 0 {
                // Multi-chunk (> MAX_PIECE_BYTES) Korean + ASCII insert.
                "한글청크테스트-ChunkLine\n".repeat(60)
            } else {
                snippets[rng.gen_range(snippets.len())].to_string()
            };
            pt.insert(pos, &text).expect("valid insert");
            oracle.insert_str(pos, &text);
        } else if op < 82 && !oracle.is_empty() {
            // Delete random valid char-aligned range.
            let bounds = char_boundaries(&oracle);
            let a_idx = rng.gen_range(bounds.len());
            let b_idx = rng.gen_range(bounds.len());
            let (lo, hi) = if a_idx <= b_idx {
                (bounds[a_idx], bounds[b_idx])
            } else {
                (bounds[b_idx], bounds[a_idx])
            };
            pt.delete(lo..hi).expect("valid delete");
            oracle.replace_range(lo..hi, "");
        } else if op < 92 {
            // Sequential typing burst (exercises Add-buffer coalescing).
            let bounds = char_boundaries(&oracle);
            let mut pos = bounds[rng.gen_range(bounds.len())];
            for ch in ["한", "글", "!", "A", "\n", "😀"] {
                pt.insert(pos, ch).expect("burst insert");
                oracle.insert_str(pos, ch);
                pos += ch.len();
            }
        } else {
            // Random slice + line + byte_to_line_col + utf16_to_byte verification.
            let bounds = char_boundaries(&oracle);
            let a_idx = rng.gen_range(bounds.len());
            let b_idx = rng.gen_range(bounds.len());
            let (lo, hi) = if a_idx <= b_idx {
                (bounds[a_idx], bounds[b_idx])
            } else {
                (bounds[b_idx], bounds[a_idx])
            };
            let got_slice = pt.slice(lo..hi).expect("valid slice");
            assert_eq!(got_slice, &oracle[lo..hi], "slice mismatch at step {step}");

            let lc_lo = pt.byte_to_line_col(lo).expect("valid byte_to_line_col");
            assert_eq!(
                lc_lo,
                oracle_byte_to_line_col(&oracle, lo),
                "line_col mismatch at step {step}"
            );

            let u16_lo = pt.byte_to_utf16(lo).expect("valid byte_to_utf16");
            assert_eq!(u16_lo, oracle[..lo].encode_utf16().count());
            assert_eq!(pt.utf16_to_byte(u16_lo), Some(lo));

            let line = rng.gen_range(pt.line_count() + 2);
            assert_eq!(
                pt.line_to_byte(line),
                oracle_line_to_byte(&oracle, line),
                "line_to_byte mismatch at step {step} line {line}"
            );
        }

        // Verify O(1) aggregate metrics after every single mutation.
        assert_eq!(
            pt.len_bytes(),
            oracle.len(),
            "bytes mismatch at step {step}"
        );
        assert_eq!(
            pt.len_chars(),
            oracle.chars().count(),
            "chars mismatch at step {step}"
        );
        assert_eq!(
            pt.len_utf16(),
            oracle.encode_utf16().count(),
            "utf16 mismatch at step {step}"
        );
        assert_eq!(
            pt.newline_count(),
            oracle.bytes().filter(|&b| b == b'\n').count(),
            "newlines mismatch at step {step}"
        );

        // Periodically verify full B+ tree structural invariants & full string equality.
        if step % 125 == 0 {
            pt.validate_invariants()
                .unwrap_or_else(|e| panic!("invariant failed at step {step}: {e}"));
            assert_eq!(pt.to_string(), oracle, "full text mismatch at step {step}");
        }
    }

    pt.validate_invariants().expect("final invariants valid");
    assert_eq!(pt.to_string(), oracle);

    // Exhaustively check every line start and a wide sweep of UTF-16 & char offsets on final state.
    for line in 0..=pt.line_count() {
        assert_eq!(pt.line_to_byte(line), oracle_line_to_byte(&oracle, line));
    }
    for u16_off in 0..=pt.len_utf16().min(512) {
        assert_eq!(
            pt.utf16_to_byte(u16_off),
            oracle_utf16_to_byte(&oracle, u16_off)
        );
    }
}

#[test]
fn piece_table_surrogate_pairs_and_error_atomicity() {
    let mut pt = PieceTable::from_text("가😀나\n다");
    // UTF-8 byte layout:
    // '가' = 0..3 (utf16: 0..1)
    // '😀' = 3..7 (utf16: 1..3) -> surrogate pair!
    // '나' = 7..10 (utf16: 3..4)
    // '\n' = 10..11 (utf16: 4..5)
    // '다' = 11..14 (utf16: 5..6)
    assert_eq!(pt.len_bytes(), 14);
    assert_eq!(pt.len_chars(), 5);
    assert_eq!(pt.len_utf16(), 6);
    assert_eq!(pt.line_count(), 2);

    assert_eq!(pt.utf16_to_byte(0), Some(0));
    assert_eq!(pt.utf16_to_byte(1), Some(3));
    assert_eq!(pt.utf16_to_byte(2), None); // inside surrogate pair of '😀'
    assert_eq!(pt.utf16_to_byte_floor(2), Some(3)); // clamps to start of '😀'
    assert_eq!(pt.utf16_to_byte(3), Some(7));
    assert_eq!(pt.utf16_to_byte(5), Some(11));
    assert_eq!(pt.utf16_to_byte(6), Some(14));
    assert_eq!(pt.utf16_to_byte(7), None);

    assert_eq!(pt.char_to_byte(2), Some(7));
    assert_eq!(pt.byte_to_char(7), Some(2));
    assert_eq!(
        pt.byte_to_line_col(7),
        Some(LineCol {
            line: 0,
            byte_col: 7,
            char_col: 2,
            utf16_col: 3,
        })
    );
    assert_eq!(
        pt.byte_to_line_col(14),
        Some(LineCol {
            line: 1,
            byte_col: 3,
            char_col: 1,
            utf16_col: 1,
        })
    );

    // Invalid char boundary on insert/delete/slice must fail WITHOUT corrupting state.
    assert!(matches!(
        pt.insert(1, "x"),
        Err(PieceTableError::InvalidCharBoundary { offset: 1 })
    ));
    assert!(matches!(
        pt.insert(4, "x"),
        Err(PieceTableError::InvalidCharBoundary { offset: 4 })
    ));
    assert!(matches!(
        pt.delete(1..7),
        Err(PieceTableError::InvalidCharBoundary { offset: 1 })
    ));
    assert!(matches!(
        pt.slice(3..5),
        Err(PieceTableError::InvalidCharBoundary { offset: 5 })
    ));
    assert!(matches!(
        pt.insert(99, "x"),
        Err(PieceTableError::OutOfBounds {
            offset: 99,
            len: 14
        })
    ));
    assert_eq!(pt.to_string(), "가😀나\n다");
    assert!(pt.add_buffer().is_empty());
    pt.validate_invariants().expect("valid after failed calls");
}

#[test]
fn piece_table_multi_megabyte_buffer_queries_and_edits() {
    // Build a ~2 MB mixed Korean + ASCII document (~2,000+ pieces, multi-level B+ tree).
    let line = "제1조 대한민국은 민주공화국이다. Article 1: HWP Storage Benchmark 🚀\n";
    let line_count = 24_000usize;
    let mut big = String::with_capacity(line.len() * line_count);
    for _ in 0..line_count {
        big.push_str(line);
    }
    assert!(big.len() > 2_000_000);

    let mut pt = PieceTable::from_text(big);
    assert!(pt.tree_height() >= 2);
    assert!(pt.piece_count() > 1_500);
    assert_eq!(pt.line_count(), line_count + 1);

    // O(log N) line & UTF-16 & line_col lookups deep inside the 2MB buffer.
    let target_line = 18_765usize;
    let target_byte = pt.line_to_byte(target_line).expect("line exists");
    assert_eq!(target_byte, target_line * line.len());

    let lc = pt
        .byte_to_line_col(target_byte + "제1조 ".len())
        .expect("valid byte_to_line_col");
    assert_eq!(lc.line, target_line);
    assert_eq!(lc.byte_col, "제1조 ".len());
    assert_eq!(lc.char_col, 4);
    assert_eq!(lc.utf16_col, 4);

    let u16_off = pt.byte_to_utf16(target_byte).expect("valid utf16");
    assert_eq!(pt.utf16_to_byte(u16_off), Some(target_byte));

    // Edit in the middle of the 2MB buffer and verify slice + invariants.
    pt.insert(target_byte, "[INSERTED-한글] ").expect("insert");
    let after = pt
        .slice(target_byte..target_byte + "[INSERTED-한글] 제1조".len())
        .expect("slice");
    assert_eq!(after, "[INSERTED-한글] 제1조");

    pt.delete(target_byte..target_byte + "[INSERTED-한글] ".len())
        .expect("delete");
    assert_eq!(
        pt.slice(target_byte..target_byte + line.len())
            .expect("slice"),
        line
    );
    pt.validate_invariants().expect("2MB tree invariants valid");
}

// =============================================================================
// 2. SwissTable SWAR StringInterner Tests (Alignment, SWAR, Collisions, Resize)
// =============================================================================

#[test]
fn interner_cache_line_alignment_and_swar_exactness() {
    assert_eq!(std::mem::align_of::<CtrlCacheLine>(), 64);
    assert_eq!(std::mem::size_of::<CtrlCacheLine>(), 64);
    assert_eq!(std::mem::align_of::<StringInterner>(), 64);

    // Edge case that naive `(x - 0x0101..) & !x & 0x8080..` fails:
    // lane 0 matches (`0x00` after XOR), lane 1 differs by `0x01`.
    let group = u64::from_le_bytes([0x2A, 0x2B, 0x2A, 0x29, 0x80, 0x00, 0x7F, 0x2A]);
    let mask = swar_match_byte(group, 0x2A);
    let mut matched_lanes = Vec::new();
    let mut m = mask;
    while m != 0 {
        matched_lanes.push((m.trailing_zeros() >> 3) as usize);
        m &= m - 1;
    }
    assert_eq!(matched_lanes, vec![0, 2, 7]);

    // Verify empty lane matching (only lane 4 has 0x80).
    let empties = swar_match_empty(group);
    assert_eq!((empties.trailing_zeros() >> 3) as usize, 4);
    assert_eq!(empties.count_ones(), 1);

    // Exhaustively check all 256 byte values against a reference byte comparison.
    let probe = u64::from_le_bytes([0x00, 0x01, 0x7E, 0x7F, 0x80, 0x81, 0xFE, 0xFF]);
    for target in 0u8..=255 {
        let got = swar_match_byte(probe, target);
        let mut expected = 0u64;
        for (lane, b) in probe.to_le_bytes().iter().enumerate() {
            if *b == target {
                expected |= 0x80u64 << (lane * 8);
            }
        }
        assert_eq!(got, expected, "SWAR mismatch for target=0x{target:02x}");
    }
}

#[test]
fn interner_adversarial_total_hash_collisions_and_resizes() {
    // Adversarial constant hash: EVERY string gets identical h1 AND identical 7-bit h2!
    fn constant_hash(_: &str) -> u64 {
        0xD555_5555_5555_5555
    }

    let mut interner = StringInterner::with_capacity_and_hasher(16, constant_hash);
    assert_eq!(interner.capacity(), 64);

    let mut expected = Vec::new();
    // Insert 300 distinct strings to trigger multiple resizes (64 -> 128 -> 256 -> 512)
    // under 100% hash collision.
    for i in 0..300usize {
        let s = if i == 0 {
            String::new()
        } else if i % 2 == 0 {
            format!("한글스타일_{i}")
        } else {
            format!("style_key_{i}")
        };
        let id = interner.intern(&s);
        assert_eq!(id.as_usize(), i);
        // Immediate re-intern must return exact same SymId.
        assert_eq!(interner.intern(&s), id);
        expected.push((id, s));
    }

    assert!(interner.stats().rehashes >= 3);
    assert!(interner.capacity() >= 512);
    assert_eq!(interner.len(), 300);

    for (id, s) in &expected {
        assert_eq!(interner.get(s), Some(*id));
        assert_eq!(interner.resolve(*id), s.as_str());
        assert_eq!(interner.intern(s), *id);
    }
    assert_eq!(interner.get("never_inserted"), None);
    assert_eq!(interner.try_resolve(SymId(9999)), None);
}

#[test]
fn interner_high_volume_styles_and_clear() {
    let mut interner = StringInterner::new();
    let mut ids = HashMap::new();

    for i in 0..4_000usize {
        let s = format!("맑은 고딕-para-{i}");
        let id = interner.intern(&s);
        ids.insert(s, id);
    }
    assert_eq!(interner.len(), 4_000);
    for (s, &id) in &ids {
        assert_eq!(interner.get(s), Some(id));
        assert_eq!(interner.resolve(id), s.as_str());
    }

    // Zero-alloc StyleDescriptor interning + deduplication.
    let s1 = StyleDescriptor {
        font_family: "함초롬바탕",
        font_size_hu: 1000,
        style_flags: 0b0011,
        color_rgba: 0x0000_00FF,
        bg_rgba: 0xFFFF_FFFF,
    };
    let s2 = StyleDescriptor {
        font_size_hu: 1200,
        ..s1.clone()
    };
    let id1 = interner.intern_style(&s1);
    let id1_dup = interner.intern_style(&s1);
    let id2 = interner.intern_style(&s2);
    assert_eq!(id1, id1_dup);
    assert_ne!(id1, id2);
    assert!(interner.resolve(id1).starts_with("함초롬바탕|1000|"));

    // Very long font name (> 256 bytes) falls back cleanly.
    let long_font = "한".repeat(120);
    let s_long = StyleDescriptor {
        font_family: &long_font,
        ..s1
    };
    let id_long = interner.intern_style(&s_long);
    assert_eq!(interner.intern_style(&s_long), id_long);

    // Clear resets symbol table and allows reuse.
    interner.clear();
    assert!(interner.is_empty());
    assert_eq!(interner.arena_bytes(), 0);
    assert_eq!(interner.get("맑은 고딕-para-0"), None);
    let fresh = interner.intern("after_clear");
    assert_eq!(fresh, SymId(0));
    assert_eq!(interner.resolve(fresh), "after_clear");
}

// =============================================================================
// 3. Generational Bit-Packed SlabArena Tests (ABA Rejection & 2-Level Bitmap)
// =============================================================================

#[test]
fn slab_arena_aba_rejection_and_lowest_slot_reuse() {
    let mut arena: SlabArena<String> = SlabArena::new();
    let h0 = arena.insert("node_0".to_string());
    let h1 = arena.insert("node_1".to_string());
    let h2 = arena.insert("node_2".to_string());
    assert_eq!(h0, GenIndex::new(0, 1));
    assert_eq!(h1, GenIndex::new(1, 1));
    assert_eq!(h2, GenIndex::new(2, 1));

    // Remove slot 1: generation bumps to 2, bit 1 set in free_bitmap[0].
    assert_eq!(arena.remove(h1).as_deref(), Some("node_1"));
    assert_eq!(arena.free_bitmap()[0] & (1u64 << 1), 1u64 << 1);
    // Stale handle h1 MUST be rejected by every accessor.
    assert!(!arena.contains(h1));
    assert_eq!(arena.get(h1), None);
    assert_eq!(arena.get_mut(h1), None);
    assert_eq!(arena.remove(h1), None);

    // Re-inserting reuses slot 1 via `trailing_zeros()`, with generation 2!
    let h1_new = arena.insert("node_1_reborn".to_string());
    assert_eq!(h1_new, GenIndex::new(1, 2));
    assert_eq!(arena.free_bitmap()[0], 0);
    assert_eq!(arena.get(h1_new).map(String::as_str), Some("node_1_reborn"));
    // Original stale handle h1 STILL rejected even though slot 1 is live again (zero ABA!).
    assert_eq!(arena.get(h1), None);
    assert_eq!(arena.remove(h1), None);

    // GenIndex u64 packing round-trip.
    assert_eq!(GenIndex::from_u64(h1_new.to_u64()), h1_new);

    // Self-referential insert_with.
    let h_self = arena.insert_with(|me| format!("self:{me}"));
    assert_eq!(
        arena.get(h_self).map(String::as_str),
        Some("self:GenIndex(3@gen1)")
    );

    // Clear invalidates all existing handles.
    arena.clear();
    assert!(arena.is_empty());
    assert_eq!(arena.get(h0), None);
    assert_eq!(arena.get(h1_new), None);
    assert_eq!(arena.get(h2), None);
    assert_eq!(arena.get(h_self), None);
}

#[test]
fn slab_arena_large_scale_hierarchical_bitmap_oracle() {
    // Exercise > 4,096 slots to cross both 64-slot word and 4,096-slot level-2 summary boundaries!
    let mut arena = SlabArena::with_capacity(5_000);
    let mut oracle: HashMap<GenIndex, u64> = HashMap::new();
    let mut live_handles: Vec<GenIndex> = Vec::new();
    let mut stale_handles: Vec<GenIndex> = Vec::new();
    let mut rng = Rng::new(0x1234_5678_9ABC_DEF0);

    // Fill 4,500 initial objects (> 4,096 summary boundary).
    for i in 0..4_500u64 {
        let h = arena.insert(i);
        oracle.insert(h, i);
        live_handles.push(h);
    }
    assert_eq!(arena.len(), 4_500);
    assert!(arena.free_bitmap().len() >= 71);

    // 3,000 randomized insert / remove / mutate / ABA-check operations.
    for step in 0..3_000u64 {
        let op = rng.gen_range(100);
        if op < 45 && !live_handles.is_empty() {
            let idx = rng.gen_range(live_handles.len());
            let h = live_handles.swap_remove(idx);
            let expected_val = oracle.remove(&h).expect("in oracle");
            assert_eq!(arena.remove(h), Some(expected_val));
            stale_handles.push(h);
        } else if op < 85 {
            let val = 10_000 + step;
            let h = arena.insert(val);
            assert!(oracle.insert(h, val).is_none(), "duplicate GenIndex");
            live_handles.push(h);
        } else if !live_handles.is_empty() {
            let h = live_handles[rng.gen_range(live_handles.len())];
            let new_val = 99_000 + step;
            *arena.get_mut(h).expect("live") = new_val;
            oracle.insert(h, new_val);
        }

        // Spot-check stale handles for ABA rejection.
        if !stale_handles.is_empty() {
            let stale = stale_handles[rng.gen_range(stale_handles.len())];
            assert_eq!(arena.get(stale), None, "ABA bug detected for {stale}");
        }
    }

    // Verify contiguous iterator matches oracle 1-for-1 and ExactSizeIterator holds.
    assert_eq!(arena.iter().len(), oracle.len());
    let iterated: HashMap<GenIndex, u64> = arena.iter().map(|(h, &v)| (h, v)).collect();
    assert_eq!(iterated, oracle);

    // Test iter_mut + retain.
    for (_, v) in arena.iter_mut() {
        *v += 1;
    }
    for v in oracle.values_mut() {
        *v += 1;
    }
    arena.retain(|_, v| *v % 2 == 0);
    oracle.retain(|_, v| *v % 2 == 0);
    let after_retain: HashMap<GenIndex, u64> = arena.iter().map(|(h, &v)| (h, v)).collect();
    assert_eq!(after_retain, oracle);

    // All stale handles must STILL be rejected.
    let stale_set: HashSet<GenIndex> = stale_handles.into_iter().collect();
    for s in stale_set {
        assert!(!arena.contains(s));
    }
}

// =============================================================================
// 4. CRC32 Binary WalJournal Tests (Crash Recovery, Corruption, Compaction)
// =============================================================================

#[test]
fn wal_crc32_and_uleb128_standard_vectors() {
    // IEEE 802.3 CRC-32 standard check value for "123456789".
    assert_eq!(crc32_ieee(b"123456789"), 0xCBF4_3926);
    assert_eq!(crc32_ieee(b""), 0x0000_0000);

    for &v in &[0u64, 1, 127, 128, 16_383, 16_384, u32::MAX as u64, u64::MAX] {
        let mut buf = Vec::new();
        encode_uleb128(v, &mut buf);
        let (decoded, used) = decode_uleb128(&buf).expect("valid uleb128");
        assert_eq!(decoded, v);
        assert_eq!(used, buf.len());
    }

    // Overflowing 10-byte ULEB128 (> 64 bits) must be rejected.
    let overflow = [0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x02];
    assert!(matches!(
        decode_uleb128(&overflow),
        Err(WalError::CorruptFrame { .. })
    ));
}

#[test]
fn wal_crash_recovery_exhaustive_mid_frame_truncation() {
    let mut wal = WalJournal::new();
    let mut frame_boundaries = vec![WAL_HEADER_LEN];

    wal.append_checkpoint(1, "초기문서\n".as_bytes().to_vec());
    frame_boundaries.push(wal.as_bytes().len());

    wal.append_insert(1, "초기문서\n".len() as u64, "안녕하세요 HWP!\n");
    frame_boundaries.push(wal.as_bytes().len());

    wal.append_format(1, 0, 12, "bold", "true");
    frame_boundaries.push(wal.as_bytes().len());

    wal.append_commit(1, 2, "insert-greeting");
    frame_boundaries.push(wal.as_bytes().len());

    wal.append_delete(2, 0, "초기".len() as u64, "초기");
    frame_boundaries.push(wal.as_bytes().len());

    wal.append_commit(2, 3, "trim-prefix");
    frame_boundaries.push(wal.as_bytes().len());

    let raw = wal.as_bytes().to_vec();
    assert_eq!(WalJournal::verify_strict(&raw).expect("strict ok"), wal);

    // Simulate crash at EVERY SINGLE BYTE offset from header end to EOF!
    for cut in WAL_HEADER_LEN..=raw.len() {
        let expected_complete = frame_boundaries.iter().filter(|&&end| end <= cut).count() - 1; // subtract header boundary
        let expected_valid_bytes = frame_boundaries[expected_complete];

        let rec = WalJournal::recover_from_bytes(&raw[..cut])
            .unwrap_or_else(|e| panic!("recovery failed at cut {cut}: {e}"));
        assert_eq!(rec.recovered_records, expected_complete, "cut={cut}");
        assert_eq!(rec.valid_bytes, expected_valid_bytes, "cut={cut}");
        assert_eq!(
            rec.truncated_tail_bytes,
            cut - expected_valid_bytes,
            "cut={cut}"
        );
        assert_eq!(rec.corrupt_frames, 0);
        assert_eq!(rec.journal.records(), &wal.records()[..expected_complete]);

        // Strict verification must fail whenever there is any truncated tail.
        if cut < raw.len() && cut != expected_valid_bytes {
            assert!(matches!(
                WalJournal::verify_strict(&raw[..cut]),
                Err(WalError::TruncatedFrame { .. })
            ));
        }
    }

    // Verify a recovered journal can cleanly continue accepting new frames after stripping tail.
    let mid_cut = frame_boundaries[3] + 5; // crash mid-way through frame 4
    let mut recovered = WalJournal::recover_from_bytes(&raw[..mid_cut])
        .expect("recover")
        .journal;
    assert_eq!(recovered.len(), 3);
    recovered.append_commit(1, 2, "re-committed-after-crash");
    let re_verified = WalJournal::verify_strict(recovered.as_bytes()).expect("valid post-recovery");
    assert_eq!(re_verified.len(), 4);
}

#[test]
fn wal_corruption_detection_and_salvage() {
    let mut wal = WalJournal::new();
    wal.append_insert(1, 0, "첫 번째 프레임");
    let f1_end = wal.as_bytes().len();
    wal.append_insert(1, "첫 번째 프레임".len() as u64, " 두 번째 프레임");
    let f2_end = wal.as_bytes().len();
    wal.append_commit(1, 1, "commit-two-frames");

    let clean = wal.as_bytes().to_vec();

    // 1. Corrupt header magic -> InvalidHeader.
    let mut bad_header = clean.clone();
    bad_header[0] ^= 0xFF;
    assert!(matches!(
        WalJournal::recover_from_bytes(&bad_header),
        Err(WalError::InvalidHeader { .. })
    ));

    // 2. Flip a bit inside frame 2's payload -> ChecksumMismatch.
    let mut bad_payload = clean.clone();
    let flip_pos = f1_end + 4;
    bad_payload[flip_pos] ^= 0x01;
    assert!(matches!(
        WalJournal::recover_from_bytes(&bad_payload),
        Err(WalError::ChecksumMismatch { offset, .. }) if offset == f1_end
    ));

    // 3. Flip a bit inside frame 2's CRC trailer -> ChecksumMismatch.
    let mut bad_crc = clean.clone();
    bad_crc[f2_end - 1] ^= 0x80;
    assert!(matches!(
        WalJournal::recover_from_bytes(&bad_crc),
        Err(WalError::ChecksumMismatch { offset, .. }) if offset == f1_end
    ));

    // 4. Salvage mode recovers frame 1 cleanly and reports 1 corrupt frame.
    let salvaged = WalJournal::recover_salvage(&bad_payload).expect("salvage succeeds");
    assert_eq!(salvaged.recovered_records, 1);
    assert_eq!(salvaged.corrupt_frames, 1);
    assert_eq!(salvaged.valid_bytes, f1_end);
    assert_eq!(
        salvaged.journal.replay_text().expect("replay"),
        "첫 번째 프레임"
    );
}

#[test]
fn wal_committed_replay_and_snapshot_compaction() {
    let mut wal = WalJournal::new();

    // Transaction 1 (committed): build Korean document.
    wal.append_insert(1, 0, "안녕하세요 ");
    wal.append_insert(1, "안녕하세요 ".len() as u64, "한글 문서입니다.");
    wal.append_format(1, 0, 15, "font", "함초롬바탕");
    wal.append_commit(1, 1, "initial-draft");

    // Transaction 2 (uncommitted — simulates crash before Commit!).
    wal.append_insert(2, 0, "[UNCOMMITTED] ");

    // Committed replay rolls back tx 2!
    let committed_pt = wal
        .replay_committed_into_piece_table()
        .expect("committed replay");
    assert_eq!(committed_pt.to_string(), "안녕하세요 한글 문서입니다.");

    // Full replay includes uncommitted record until rolled back or committed.
    assert_eq!(
        wal.replay_text().expect("full replay"),
        "[UNCOMMITTED] 안녕하세요 한글 문서입니다."
    );

    // Commit tx 2, then apply 150 churn edits (insert + delete) and compact into minimal snapshot.
    wal.append_commit(2, 2, "keep-prefix");
    for i in 0..150u64 {
        let tx = 10 + i;
        wal.append_insert(tx, 0, "임시 편집 텍스트-");
        wal.append_delete(tx, 0, "임시 편집 텍스트-".len() as u64, "임시 편집 텍스트-");
        wal.append_commit(tx, 3 + i, "churn");
    }

    let expected_text = wal.replay_text().expect("pre-compaction text");
    let prev_lsn = wal.last_lsn();
    let stats = wal.compact_text(200).expect("compact_text");

    assert!(stats.bytes_after < stats.bytes_before / 10);
    assert!(stats.frames_removed > 450);
    assert_eq!(stats.checkpoint_lsn, prev_lsn + 1);
    assert_eq!(wal.len(), 1);
    assert!(matches!(
        wal.records()[0].op,
        WalOp::Checkpoint { revision: 200, .. }
    ));

    // Re-load compacted bytes strictly and confirm lossless document recovery.
    let reloaded = WalJournal::verify_strict(wal.as_bytes()).expect("strict verify compacted");
    assert_eq!(
        reloaded.replay_text().expect("reloaded text"),
        expected_text
    );
}
