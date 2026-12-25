//! Clean-Room Liang Pattern Hyphenation Engine Packed in a Compact Flat Trie.
//!
//! Implements Franklin Mark Liang's TeX hyphenation algorithm (1983):
//! - Compact BFS-packed flat trie (`Vec<CompactTrieNode>` + flat `(offset, weight)` points pool)
//!   for cache-friendly, zero-pointer-chasing, 100% WASM-safe lookup.
//! - Built-in English/Latin core pattern set with standard typographic defaults
//!   `left_hyphen_min = 2`, `right_hyphen_min = 3`.
//! - Explicit soft-hyphen (`U+00AD` and HWP soft-hyphen `U+0018`) override support.
//! - Custom case-insensitive exception dictionary (`"hy-phen-a-tion"` syntax).

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::OnceLock;

/// Unicode Soft Hyphen (`U+00AD`).
pub const SOFT_HYPHEN: char = '\u{00AD}';

/// Hancom HWP inline soft-hyphen control code (`U+0018`).
pub const HWP_SOFT_HYPHEN: char = '\u{0018}';

/// Default minimum characters left before the first hyphen (`2`).
pub const DEFAULT_LEFT_HYPHEN_MIN: usize = 2;

/// Default minimum characters remaining after the last hyphen (`3`).
pub const DEFAULT_RIGHT_HYPHEN_MIN: usize = 3;

/// Compact node stored contiguously in [`Hyphenator::nodes`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CompactTrieNode {
    ch: char,
    first_child: u32,
    child_count: u16,
    points_start: u32,
    points_len: u16,
}

/// Diagnostic statistics describing the packed compact trie.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HyphenTrieStats {
    pub node_count: usize,
    pub pattern_count: usize,
    pub point_count: usize,
    pub exception_count: usize,
}

/// A resolved hyphenation break opportunity within a word.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HyphenBreak {
    /// Byte offset in the input word where the hyphen may be inserted.
    pub byte_offset: usize,
    /// Character offset in the input word (excluding stripped soft hyphens when `from_soft_hyphen` is false).
    pub char_offset: usize,
    /// Winning Liang priority level (`0` for explicit soft hyphens / dictionary exceptions).
    pub weight: u8,
    /// `true` if this break came from an explicit soft hyphen (`U+00AD`/`U+0018`).
    pub from_soft_hyphen: bool,
    /// `true` if this break came from the custom exception dictionary.
    pub from_exception: bool,
}

/// Clean-room Liang Pattern Hyphenation Engine backed by a compact flat trie.
#[derive(Debug, Clone)]
pub struct Hyphenator {
    nodes: Vec<CompactTrieNode>,
    points: Vec<(u8, u8)>,
    pattern_count: usize,
    exceptions: HashMap<String, Vec<usize>>,
    pub left_hyphen_min: usize,
    pub right_hyphen_min: usize,
}

/// Intermediate mutable trie node used only while packing patterns into the flat BFS trie.
#[derive(Default)]
struct BuilderNode {
    children: BTreeMap<char, usize>,
    points: Vec<(u8, u8)>,
}

/// Parse a single Liang pattern string (e.g., `"hy3ph"`, `".in1ter"`, `"1tion"`) into its
/// pure letter key and `(offset, weight)` pairs.
fn parse_liang_pattern(pattern: &str) -> (Vec<char>, Vec<(u8, u8)>) {
    let mut letters = Vec::with_capacity(pattern.len());
    let mut points = Vec::new();
    let mut pending_weight: Option<u8> = None;

    for ch in pattern.chars() {
        if let Some(digit) = ch.to_digit(10) {
            let w = digit as u8;
            pending_weight = Some(pending_weight.map_or(w, |prev| prev.max(w)));
        } else {
            if let Some(w) = pending_weight.take()
                && w > 0
                && let Ok(offset) = u8::try_from(letters.len())
            {
                points.push((offset, w));
            }
            for lc in ch.to_lowercase() {
                letters.push(lc);
            }
        }
    }
    if let Some(w) = pending_weight
        && w > 0
        && let Ok(offset) = u8::try_from(letters.len())
    {
        points.push((offset, w));
    }

    (letters, points)
}

impl Hyphenator {
    /// Construct a new [`Hyphenator`] by packing `patterns` into a compact BFS-ordered trie,
    /// with default `left_hyphen_min = 2` and `right_hyphen_min = 3`.
    pub fn from_patterns<'a>(patterns: impl IntoIterator<Item = &'a str>) -> Self {
        let mut builder: Vec<BuilderNode> = vec![BuilderNode::default()];
        let mut pattern_count = 0usize;

        for raw in patterns {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            let (letters, pts) = parse_liang_pattern(trimmed);
            if letters.is_empty() || pts.is_empty() {
                continue;
            }
            pattern_count += 1;
            let mut cur = 0usize;
            for ch in letters {
                let next = if let Some(&existing) = builder[cur].children.get(&ch) {
                    existing
                } else {
                    let id = builder.len();
                    builder.push(BuilderNode::default());
                    builder[cur].children.insert(ch, id);
                    id
                };
                cur = next;
            }
            // Merge points on the terminal node, keeping maximum weight per offset.
            for (off, w) in pts {
                if let Some(existing) = builder[cur].points.iter_mut().find(|(o, _)| *o == off) {
                    existing.1 = existing.1.max(w);
                } else {
                    builder[cur].points.push((off, w));
                }
            }
        }

        // Pack into flat BFS-ordered array so every node's children occupy a contiguous slice.
        let total_nodes = builder.len();
        let mut nodes = Vec::with_capacity(total_nodes);
        let mut points = Vec::new();
        let mut queue: VecDeque<(usize, char)> = VecDeque::with_capacity(total_nodes);
        queue.push_back((0, '\0'));

        // First assign BFS indices in a single pass.
        let mut bfs_order: Vec<(usize, char)> = Vec::with_capacity(total_nodes);
        let mut child_starts: Vec<(u32, u16)> = vec![(0, 0); total_nodes];

        while let Some((b_idx, ch)) = queue.pop_front() {
            let out_idx = bfs_order.len();
            bfs_order.push((b_idx, ch));
            let first_child = (bfs_order.len() + queue.len()) as u32;
            let child_count = builder[b_idx].children.len() as u16;
            child_starts[out_idx] = (first_child, child_count);
            for (&child_ch, &child_b_idx) in &builder[b_idx].children {
                queue.push_back((child_b_idx, child_ch));
            }
        }

        for (out_idx, &(b_idx, ch)) in bfs_order.iter().enumerate() {
            let (first_child, child_count) = child_starts[out_idx];
            let points_start = points.len() as u32;
            let pts = &builder[b_idx].points;
            let points_len = pts.len() as u16;
            points.extend_from_slice(pts);
            nodes.push(CompactTrieNode {
                ch,
                first_child,
                child_count,
                points_start,
                points_len,
            });
        }

        Self {
            nodes,
            points,
            pattern_count,
            exceptions: HashMap::new(),
            left_hyphen_min: DEFAULT_LEFT_HYPHEN_MIN,
            right_hyphen_min: DEFAULT_RIGHT_HYPHEN_MIN,
        }
    }

    /// Construct a [`Hyphenator`] loaded with the built-in English/Latin core Liang patterns.
    pub fn english() -> Self {
        Self::from_patterns(ENGLISH_LATIN_CORE_PATTERNS.iter().copied())
    }

    /// Configure `left_hyphen_min` and `right_hyphen_min` (each clamped to `>= 1`).
    pub fn with_min_bounds(mut self, left_min: usize, right_min: usize) -> Self {
        self.left_hyphen_min = left_min.max(1);
        self.right_hyphen_min = right_min.max(1);
        self
    }

    /// Add a hyphenated word exception (e.g., `"hy-phen-a-tion"` or `"proj-ect"`).
    ///
    /// Exception lookups are case-insensitive and take precedence over Liang patterns
    /// (while explicit soft hyphens `U+00AD` still take highest precedence).
    pub fn add_exception(&mut self, hyphenated_word: &str) {
        let mut word = String::new();
        let mut breaks = Vec::new();
        let mut char_pos = 0usize;

        for ch in hyphenated_word.chars() {
            if ch == '-' {
                if char_pos > 0 && breaks.last().copied() != Some(char_pos) {
                    breaks.push(char_pos);
                }
            } else {
                for lc in ch.to_lowercase() {
                    word.push(lc);
                    char_pos += 1;
                }
            }
        }

        if !word.is_empty() {
            self.exceptions.insert(word, breaks);
        }
    }

    /// Builder helper to add multiple hyphenated exception entries.
    pub fn with_exceptions<'a>(mut self, entries: impl IntoIterator<Item = &'a str>) -> Self {
        for entry in entries {
            self.add_exception(entry);
        }
        self
    }

    /// Inspect compact trie packing metrics.
    pub fn trie_stats(&self) -> HyphenTrieStats {
        HyphenTrieStats {
            node_count: self.nodes.len(),
            pattern_count: self.pattern_count,
            point_count: self.points.len(),
            exception_count: self.exceptions.len(),
        }
    }

    /// Look up child node of `parent_idx` labeled `ch`.
    #[inline]
    fn find_child(&self, parent_idx: usize, ch: char) -> Option<usize> {
        let node = self.nodes[parent_idx];
        let start = node.first_child as usize;
        let len = node.child_count as usize;
        if len == 0 {
            return None;
        }
        let slice = &self.nodes[start..start + len];
        if len <= 8 {
            for (offset, child) in slice.iter().enumerate() {
                if child.ch == ch {
                    return Some(start + offset);
                }
                if child.ch > ch {
                    return None;
                }
            }
            None
        } else {
            slice
                .binary_search_by_key(&ch, |n| n.ch)
                .ok()
                .map(|off| start + off)
        }
    }

    /// Compute all valid [`HyphenBreak`] points for `word`.
    ///
    /// Precedence order:
    /// 1. Explicit soft hyphens (`U+00AD` or HWP `U+0018`): if any exist in `word`, ONLY those
    ///    explicit positions are returned (soft-hyphen override).
    /// 2. Custom exception dictionary (case-insensitive exact match).
    /// 3. Compact-trie Liang pattern matching filtered by `left_hyphen_min` and `right_hyphen_min`.
    pub fn find_breaks(&self, word: &str) -> Vec<HyphenBreak> {
        // 1. Check for explicit soft-hyphen override (U+00AD or HWP U+0018).
        if word.contains(SOFT_HYPHEN) || word.contains(HWP_SOFT_HYPHEN) {
            let mut breaks = Vec::new();
            let mut visible_chars = 0usize;
            for (byte_idx, ch) in word.char_indices() {
                if ch == SOFT_HYPHEN || ch == HWP_SOFT_HYPHEN {
                    if visible_chars > 0 {
                        breaks.push(HyphenBreak {
                            byte_offset: byte_idx,
                            char_offset: visible_chars,
                            weight: 0,
                            from_soft_hyphen: true,
                            from_exception: false,
                        });
                    }
                } else {
                    visible_chars += 1;
                }
            }
            // Drop any trailing soft hyphen at the very end of the word.
            breaks.retain(|b| b.char_offset < visible_chars);
            return breaks;
        }

        // Collect (byte_offset, original_char) and build lowercased representation.
        let orig_chars: Vec<(usize, char)> = word.char_indices().collect();
        let char_len = orig_chars.len();
        if char_len < 2 {
            return Vec::new();
        }

        // Build lowercase char sequence while mapping each lowercase char back to its source char index.
        let mut lower_chars: Vec<char> = Vec::with_capacity(char_len);
        let mut lower_to_orig: Vec<usize> = Vec::with_capacity(char_len);
        for (orig_idx, &(_, ch)) in orig_chars.iter().enumerate() {
            for lc in ch.to_lowercase() {
                lower_chars.push(lc);
                lower_to_orig.push(orig_idx);
            }
        }
        let lower_str: String = lower_chars.iter().collect();

        // 2. Check custom exception dictionary.
        if let Some(exc_positions) = self.exceptions.get(&lower_str) {
            let mut out = Vec::with_capacity(exc_positions.len());
            for &pos in exc_positions {
                if pos > 0 && pos < lower_chars.len() {
                    let orig_idx = lower_to_orig[pos];
                    out.push(HyphenBreak {
                        byte_offset: orig_chars[orig_idx].0,
                        char_offset: orig_idx,
                        weight: 0,
                        from_soft_hyphen: false,
                        from_exception: true,
                    });
                }
            }
            return out;
        }

        // 3. Enforce left_hyphen_min / right_hyphen_min minimum word length.
        let n = lower_chars.len();
        if n < self.left_hyphen_min + self.right_hyphen_min {
            return Vec::new();
        }

        // Reject words that are not alphabetic/Latin (keep apostrophes/hyphens outside normal words).
        if !lower_chars.iter().all(|c| c.is_alphabetic()) {
            return Vec::new();
        }

        // Pad with boundary dots: `.word.`
        let mut padded: Vec<char> = Vec::with_capacity(n + 2);
        padded.push('.');
        padded.extend_from_slice(&lower_chars);
        padded.push('.');

        // Liang priority vector over all inter-character slots of `padded`.
        let mut levels: Vec<u8> = vec![0; padded.len() + 1];

        for start in 0..padded.len() {
            let mut node_idx = 0usize;
            for &ch in &padded[start..] {
                match self.find_child(node_idx, ch) {
                    Some(next) => {
                        node_idx = next;
                        let node = self.nodes[node_idx];
                        if node.points_len > 0 {
                            let ps = node.points_start as usize;
                            let pe = ps + node.points_len as usize;
                            for &(offset, weight) in &self.points[ps..pe] {
                                let slot = start + offset as usize;
                                if slot < levels.len() && weight > levels[slot] {
                                    levels[slot] = weight;
                                }
                            }
                        }
                    }
                    None => break,
                }
            }
        }

        // Extract odd-level breaks honoring `left_hyphen_min` and `right_hyphen_min`.
        let max_k = n - self.right_hyphen_min;
        let mut breaks = Vec::new();
        for k in self.left_hyphen_min..=max_k {
            let weight = levels[k + 1];
            if weight % 2 == 1 {
                let orig_idx = lower_to_orig[k];
                // Avoid duplicate byte offsets if a single uppercase char expanded to multiple lower chars.
                let byte_offset = orig_chars[orig_idx].0;
                if breaks
                    .last()
                    .is_none_or(|prev: &HyphenBreak| prev.byte_offset != byte_offset)
                {
                    breaks.push(HyphenBreak {
                        byte_offset,
                        char_offset: orig_idx,
                        weight,
                        from_soft_hyphen: false,
                        from_exception: false,
                    });
                }
            }
        }

        breaks
    }

    /// Return byte offsets in `word` where hyphenation is permitted.
    pub fn hyphenate_positions(&self, word: &str) -> Vec<usize> {
        self.find_breaks(word)
            .into_iter()
            .map(|b| b.byte_offset)
            .collect()
    }

    /// Format `word` by inserting `marker` (e.g., `"-"` or `"\u{00AD}"`) at every valid hyphenation
    /// point. Explicit soft hyphens in the input are normalized to `marker`.
    pub fn hyphenate_with_marker(&self, word: &str, marker: &str) -> String {
        let breaks = self.find_breaks(word);
        if breaks.is_empty() {
            return word.replace([SOFT_HYPHEN, HWP_SOFT_HYPHEN], "");
        }

        // Soft-hyphen override path: replace explicit soft-hyphen bytes directly.
        if breaks[0].from_soft_hyphen {
            let mut out = String::with_capacity(word.len() + breaks.len() * marker.len());
            let mut prev = 0usize;
            for b in &breaks {
                out.push_str(&word[prev..b.byte_offset]);
                out.push_str(marker);
                let ch_len = word[b.byte_offset..]
                    .chars()
                    .next()
                    .map_or(0, char::len_utf8);
                prev = b.byte_offset + ch_len;
            }
            // Strip any trailing soft hyphen after the last recorded break.
            let tail = &word[prev..];
            for ch in tail.chars() {
                if ch != SOFT_HYPHEN && ch != HWP_SOFT_HYPHEN {
                    out.push(ch);
                }
            }
            return out;
        }

        let mut out = String::with_capacity(word.len() + breaks.len() * marker.len());
        let mut prev = 0usize;
        for b in &breaks {
            out.push_str(&word[prev..b.byte_offset]);
            out.push_str(marker);
            prev = b.byte_offset;
        }
        out.push_str(&word[prev..]);
        out
    }

    /// Split `word` into hyphenated syllable slices (stripping soft hyphens if present).
    pub fn split_syllables(&self, word: &str) -> Vec<String> {
        self.hyphenate_with_marker(word, "\u{001F}")
            .split('\u{001F}')
            .map(ToString::to_string)
            .collect()
    }
}

/// Shared lazily-initialized default English/Latin [`Hyphenator`].
static DEFAULT_ENGLISH_HYPHENATOR: OnceLock<Hyphenator> = OnceLock::new();

/// Access the cached default English/Latin [`Hyphenator`] (`left_hyphen_min = 2`, `right_hyphen_min = 3`).
pub fn default_english_hyphenator() -> &'static Hyphenator {
    DEFAULT_ENGLISH_HYPHENATOR.get_or_init(Hyphenator::english)
}

/// Clean-room English & Latin core Liang hyphenation patterns derived from English/Latin
/// syllable-division phonology, morphology (prefixes, suffixes, inflectional endings),
/// consonant digraph/blend protection, and double-consonant splitting rules.
pub const ENGLISH_LATIN_CORE_PATTERNS: &[&str] = &[
    // ------------------------------------------------------------------------
    // 1. Digraph & onset cluster protection (prevent splitting atomic digraphs)
    // ------------------------------------------------------------------------
    "c2h",
    "s2h",
    "t2h",
    "p2h",
    "w2h",
    "g2h",
    "c2k",
    "q2u",
    "n2g",
    "g2n",
    "2ch.",
    "2sh.",
    "2th.",
    "2ph.",
    "2ck.",
    "2ng.",
    "2gh.",
    ".ch2",
    ".sh2",
    ".th2",
    ".ph2",
    ".wh2",
    ".kn2",
    ".wr2",
    ".ps2",
    ".qu2",
    ".st2",
    ".sp2",
    ".sc2",
    ".sk2",
    ".sl2",
    ".sm2",
    ".sn2",
    ".sw2",
    ".tr2",
    ".pr2",
    ".br2",
    ".cr2",
    ".dr2",
    ".fr2",
    ".gr2",
    ".pl2",
    ".bl2",
    ".cl2",
    ".fl2",
    ".gl2",
    ".str2",
    ".spr2",
    ".scr2",
    // Keep silent-e and short endings attached
    "2e.",
    "2es.",
    "2ed.",
    "2s.",
    "2ly.",
    "2ry.",
    "2ty.",
    "2ny.",
    "2cy.",
    "2al.",
    "2er.",
    "2or.",
    "2ar.",
    "2ic.",
    "2le.",
    // ------------------------------------------------------------------------
    // 2. Double consonant splits (VC-CV)
    // ------------------------------------------------------------------------
    "b1b",
    "c1c",
    "d1d",
    "f1f",
    "g1g",
    "l1l",
    "m1m",
    "n1n",
    "p1p",
    "r1r",
    "s1s",
    "t1t",
    "v1v",
    "z1z",
    "b2b.",
    "f2f.",
    "l2l.",
    "s2s.",
    "z2z.",
    "t2t.",
    // ------------------------------------------------------------------------
    // 3. Common Latin/English prefixes
    // ------------------------------------------------------------------------
    ".an1ti",
    ".au1to",
    ".bi1o",
    ".co1o",
    ".co1e",
    ".co1a",
    "co2m",
    "co2n",
    ".com1",
    ".con1",
    ".con3t",
    ".coun1ter",
    ".de1",
    ".dis1",
    ".en1",
    ".ex1",
    ".ex3tra",
    ".for1",
    ".hy3ph",
    ".hy1per",
    ".il1",
    ".im1",
    ".in1",
    ".in3ter",
    ".in3tra",
    ".ir1",
    ".mal1",
    ".mi1cro",
    ".mis1",
    ".mon1o",
    ".mul1ti",
    ".non1",
    ".out1",
    ".o1ver",
    ".par1a",
    ".per1",
    ".pol1y",
    ".post1",
    ".pre1",
    ".pro1",
    ".pseu1do",
    ".re1",
    ".sem1i",
    ".sub1",
    ".su1per",
    ".syn1",
    ".tel1e",
    ".trans1",
    ".tri1",
    ".ul1tra",
    ".un1",
    ".un1der",
    ".uni1",
    // Prefix adjustments to avoid awkward splits
    ".com2p",
    ".con2s",
    ".pro2b",
    ".pro2g",
    ".pro2j",
    ".re2s",
    ".pre2s",
    ".de2s",
    ".in2s",
    ".ex2p",
    ".ex2t",
    ".ex2c",
    ".trans2",
    // Allow clean split after com-/con-/in-/ex-/sub-/dis-/mis-/per-/pro-/pre-/de-/re-
    ".com3pu",
    ".com3mu",
    ".com3pa",
    ".com3pe",
    ".com3pl",
    ".com3po",
    ".con3si",
    ".con3st",
    ".con3tr",
    ".con3ve",
    ".con3fi",
    ".con3di",
    ".in3for",
    ".in3te",
    ".in3du",
    ".in3st",
    ".in3di",
    ".in3ve",
    ".in3cl",
    ".ex3am",
    ".ex3pe",
    ".ex3pl",
    ".ex3pr",
    ".ex3te",
    ".ex3tr",
    ".de3ve",
    ".de3fi",
    ".de3si",
    ".de3te",
    ".de3sc",
    ".de3cl",
    ".re3su",
    ".re3po",
    ".re3qu",
    ".re3sp",
    ".re3se",
    ".re3la",
    ".re3co",
    ".pre3se",
    ".pre3pa",
    ".pre3fe",
    ".pre3di",
    ".pre3ve",
    ".pro3gr",
    ".pro3ce",
    ".pro3du",
    ".pro3je",
    ".pro3vi",
    ".pro3po",
    // ------------------------------------------------------------------------
    // 4. Productive English & Latin suffixes
    // ------------------------------------------------------------------------
    "1tion",
    "t2io",
    "ti4o",
    "io2n",
    "a3tion",
    "i3tion",
    "u3tion",
    "o3tion",
    "1sion",
    "s2io",
    "si4o",
    "1cian",
    "1tial",
    "1sial",
    "1tious",
    "1cious",
    "1geous",
    "1ment",
    "m2ent",
    "me2nt",
    "1ments",
    "1men1tal",
    "1ness",
    "1less",
    "1ful",
    "1fully",
    "1ship",
    "1hood",
    "1ward",
    "1wards",
    "1able",
    "1ible",
    "a1bil1i",
    "i1bil1i",
    "1bil1ity",
    "1ing",
    "2ing.",
    "3ing",
    "c2ing",
    "g2ing",
    "t2ing",
    "s2ing",
    "p2ing",
    "b2ing",
    "d2ing",
    "k2ing",
    "l2ing",
    "m2ing",
    "n2ing",
    "r2ing",
    "v2ing",
    "1ive",
    "1tive",
    "1sive",
    "1a1tive",
    "1ous",
    "1ious",
    "1eous",
    "1uous",
    "1ity",
    "1i1ty",
    "1al1ity",
    "1i1cal",
    "1o1gy",
    "1ol1o",
    "1og1ra",
    "1graph",
    "1gra1phy",
    "1graph1ic",
    "1pho1ny",
    "1scope",
    "1me1ter",
    "1ize",
    "1ise",
    "1i1za",
    "1ism",
    "1ist",
    "1ance",
    "1ence",
    "1ancy",
    "1ency",
    "1ant",
    "1ent",
    "1age",
    "1ate",
    "1ure",
    "1ture",
    "1sure",
    "1dom",
    "1ple",
    "1ble",
    "1cle",
    "1dle",
    "1fle",
    "1gle",
    "1kle",
    "1tle",
    "1zle",
    "a1ble",
    "i1ble",
    "u1ble",
    "ta1ble",
    "sta1ble",
    "ca1ble",
    // ------------------------------------------------------------------------
    // 5. Medial consonant-cluster & VCV/VCCV syllable boundaries
    // ------------------------------------------------------------------------
    // Nasal/liquid + obstruent splits (n-t, n-d, n-c, n-s, m-p, m-b, l-t, l-d, r-t, r-d, r-m, r-n, r-s, r-k, r-p)
    "n1t",
    "n1d",
    "n1c",
    "n1s",
    "n1v",
    "n1f",
    "n1g",
    "n1k",
    "n1m",
    "n1p",
    "m1p",
    "m1b",
    "m1f",
    "m1n",
    "m1s",
    "m1t",
    "l1t",
    "l1d",
    "l1c",
    "l1f",
    "l1g",
    "l1k",
    "l1m",
    "l1n",
    "l1p",
    "l1s",
    "l1v",
    "r1t",
    "r1d",
    "r1c",
    "r1f",
    "r1g",
    "r1k",
    "r1m",
    "r1n",
    "r1p",
    "r1s",
    "r1v",
    "r1b",
    "r1l",
    "s1t",
    "s1p",
    "s1c",
    "s1k",
    "s1m",
    "s1n",
    "s1l",
    "s1w",
    "c1t",
    "p1t",
    "f1t",
    "x1t",
    "x1p",
    "x1c",
    "g1m",
    "g1n",
    "d1m",
    "d1v",
    "b1j",
    "b1s",
    "b1t",
    "k1s",
    "k1t",
    "p1s",
    "t1m",
    "t1s",
    "v1s",
    // Protect -st- / -sp- / -tr- / -pr- / -gr- / -cr- / -br- / -dr- / -fr- / -pl- / -bl- / -cl- when onset
    "2st1r",
    "2sp1r",
    "2sc1r",
    "1tr",
    "1pr",
    "1br",
    "1cr",
    "1dr",
    "1fr",
    "1gr",
    "1pl",
    "1bl",
    "1cl",
    "1fl",
    "1gl",
    "t2r",
    "p2r",
    "b2r",
    "c2r",
    "d2r",
    "f2r",
    "g2r",
    "p2l",
    "b2l",
    "c2l",
    "f2l",
    "g2l",
    // Specific medial V-CV and VC-V patterns for natural English syllabification
    "he2n",
    "phen3a",
    "en1a",
    "na3t",
    "a3tio",
    "e3tio",
    "i3tio",
    "o3tio",
    "u3tio",
    "al3go",
    "go3ri",
    "ri2th",
    "i2th",
    "r2ith",
    "pu3ter",
    "pu2t",
    "mu3ni",
    "ni3ca",
    "ca3ti",
    "ni3fi",
    "doc3u",
    "cu3me",
    "u3men",
    "vel3o",
    "op3me",
    "lo2p",
    "el3op",
    "ver3si",
    "ni3ver",
    "si2ty",
    "ty3po",
    "po3gr",
    "pog3ra",
    "ra3phy",
    "ex3am",
    "am3pl",
    "in3ter",
    "ter3na",
    "na3ti",
    "tio2n",
    "tion2a",
    "for3ma",
    "ma3ti",
    "im3ple",
    "ple3me",
    "men3ta",
    "ta3ti",
    "or3di",
    "di3na",
    "na3ry",
    "tra3or",
    "ca3li",
    "li3fr",
    "fra3gi",
    "gi3li",
    "li3st",
    "is3ti",
    "la3ti",
    "ra3ti",
    "sa3ti",
    "pa3ti",
    "va3ti",
    "da3ti",
    "ga3ti",
    "ba3ti",
    "re3la",
    "re3gu",
    "gu3la",
    "cu3la",
    "tu3la",
    "mu3la",
    "pu3la",
    "nu3la",
    "le3gi",
    "re3gi",
    "lo3gi",
    "ma3gi",
    "pa3gi",
    "tech3ni",
    "ni3qu",
    "syl3la",
    "la3bl",
    "dic3ti",
    "ac3ti",
    "ec3ti",
    "ic3ti",
    "oc3ti",
    "uc3ti",
    "ap3pl",
    "pli3ca",
    "sup3po",
    "op3po",
    "re3pr",
    "pre3se",
    "sen3ta",
    "pa3ra",
    "ra3gr",
    "ag3ra",
    "se3qu",
    "qu3en",
    "char3ac",
    "ac3te",
    "te3ri",
    "ri3st",
    "lan3gu",
    "gu3ag",
    "mo3du",
    "du3la",
    "ar3ch",
    "chi3te",
    "tec3tu",
    "al3ph",
    "pha3be",
    "ab3et",
    "au3to",
    "to3ma",
    "sy2s",
    "sys3te",
    "te3ma",
    "com3pu",
    "com3pa",
    "com3pl",
    "ge3om",
    "om3et",
    "et3ri",
    "hy3po",
    "po3th",
    "the3si",
    "phi3lo",
    "lo3so",
    "so3phy",
    "psy3ch",
    "cho3lo",
    "ol3og",
    "bi3bl",
    "li3og",
    "ec3on",
    "on3om",
    "el3ec",
    "ec3tr",
    "tro3ni",
    "en3gi",
    "gi3ne",
    "ne3er",
    "in3te",
    "tel3li",
    "li3ge",
    "li3te",
    "te3ra",
    "ra3tu",
    "ma3th",
    "the3ma",
    "em3at",
    "op3er",
    "er3at",
    "or3ga",
    "ga3ni",
    "ni3za",
    "per3fo",
    "or3ma",
    "pro3gr",
    "gra3mm",
    "re3co",
    "cog3ni",
    "struc3tu",
    "trans3la",
    "va3ri",
    "ri3ab",
    // Final protection for short endings & vowel digraphs
    "a2e",
    "a2i",
    "a2o",
    "a2u",
    "e2a",
    "e2e",
    "e2i",
    "e2u",
    "i2e",
    "o2a",
    "o2e",
    "o2i",
    "o2o",
    "o2u",
    "u2e",
    "u2i",
    // Allow hiatus splits in common Latinate pairs (e.g. extra-ordinary, cre-ate, bi-o, geo-metry)
    "a3or",
    "e3at",
    "i3al",
    "i3an",
    "i3ar",
    "i3en",
    "i3on",
    "i3ou",
    "e3om",
    "o3et",
    "2tion.",
    "2sion.",
    "2ment.",
    "2ness.",
    "2less.",
    "2able.",
    "2ible.",
    // Prevent splitting right before final consonant clusters
    "2nt.",
    "2nd.",
    "2st.",
    "2rt.",
    "2rd.",
    "2lt.",
    "2ld.",
    "2mp.",
    "2nk.",
    "2ct.",
    "2pt.",
    "2ft.",
    "2rk.",
    "2rm.",
    "2rn.",
    "2rs.",
    "2thm.",
    "2sm.",
];
