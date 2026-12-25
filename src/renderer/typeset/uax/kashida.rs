//! Arabic `Kashida` (`Tatweel` `U+0640`) Justification Engine.
//!
//! Implements Unicode Arabic Joining (`ArabicShaping`) classification (`DualJoining`,
//! `RightJoining`, `LeftJoining`, `JoinCausing`, `Transparent`, `NonJoining`), mandatory
//! `Lam-Alef` (`لا`) ligature protection, diacritic (`harakat`) transparency, calligraphic
//! priority ranking (Naskh/W3C Arabic typography priorities), and proportional `U+0640`
//! insertion across Arabic words to absorb justification slack.

/// Unicode Arabic Tatweel / Kashida character (`U+0640`).
pub const KASHIDA_CHAR: char = '\u{0640}';

/// Unicode Arabic Joining Type (`Joining_Type` property from `ArabicShaping.txt`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ArabicJoiningType {
    /// Connects to both preceding and following letters (`D`, e.g., `ب`, `س`, `م`, `ل`, `ك`).
    DualJoining,
    /// Connects only to the preceding letter (`R`, e.g., `ا`, `د`, `ذ`, `ر`, `ز`, `و`, `ة`).
    RightJoining,
    /// Connects only to the following letter (`L`).
    LeftJoining,
    /// Causes joining on both sides (`C`, e.g., `ـ` Tatweel, `ZWJ`).
    JoinCausing,
    /// Transparent to joining (`T`, Arabic harakat/diacritics and combining marks).
    Transparent,
    /// Does not join on either side (`U`, e.g., `ء` Hamza, spaces, digits, Latin).
    NonJoining,
}

impl ArabicJoiningType {
    /// True if a letter with this joining type can connect forward (to the left in RTL / next logical char).
    #[inline]
    pub const fn joins_following(self) -> bool {
        matches!(
            self,
            Self::DualJoining | Self::LeftJoining | Self::JoinCausing
        )
    }

    /// True if a letter with this joining type can connect backward (to the right in RTL / previous logical char).
    #[inline]
    pub const fn joins_preceding(self) -> bool {
        matches!(
            self,
            Self::DualJoining | Self::RightJoining | Self::JoinCausing
        )
    }
}

/// Classify a Unicode scalar value into its [`ArabicJoiningType`].
pub const fn arabic_joining_type(ch: char) -> ArabicJoiningType {
    use ArabicJoiningType::*;
    let cp = ch as u32;
    match cp {
        // Join-causing: Tatweel (U+0640) & ZWJ (U+200D)
        0x0640 | 0x200D => JoinCausing,

        // Transparent: Arabic harakat / combining marks / format controls
        0x0300..=0x036F
        | 0x0610..=0x061A
        | 0x061C
        | 0x064B..=0x065F
        | 0x0670
        | 0x06D6..=0x06DC
        | 0x06DF..=0x06E4
        | 0x06E7..=0x06E8
        | 0x06EA..=0x06ED
        | 0x08D3..=0x08FF
        | 0xFE00..=0xFE0F => Transparent,

        // Right-joining: Alef, Waw, Teh Marbuta, Dal, Thal, Reh, Zain, Yeh Barree & variants
        0x0622..=0x0625
        | 0x0627
        | 0x0629
        | 0x062F..=0x0632
        | 0x0648
        | 0x0671..=0x0673
        | 0x0675..=0x0677
        | 0x0688..=0x0699
        | 0x06C0
        | 0x06C2..=0x06CB
        | 0x06CF
        | 0x06D2..=0x06D3
        | 0x06D5
        | 0x06EE..=0x06EF => RightJoining,

        // Dual-joining: Core Arabic, Persian, Urdu, Sindhi, Pashto dual-joining letters
        0x0626
        | 0x0628
        | 0x062A..=0x062E
        | 0x0633..=0x063F
        | 0x0641..=0x0647
        | 0x0649..=0x064A
        | 0x066E..=0x066F
        | 0x0678..=0x0687
        | 0x069A..=0x06BF
        | 0x06C1
        | 0x06CC
        | 0x06CE
        | 0x06D0..=0x06D1
        | 0x06FA..=0x06FC
        | 0x06FF => DualJoining,

        // Non-joining (Hamza U+0621, ZWNJ U+200C, digits, spaces, non-Arabic)
        _ => NonJoining,
    }
}

#[inline]
const fn is_lam(ch: char) -> bool {
    matches!(ch as u32, 0x0644 | 0x06B5..=0x06B8)
}

#[inline]
const fn is_alef(ch: char) -> bool {
    matches!(
        ch as u32,
        0x0622 | 0x0623 | 0x0625 | 0x0627 | 0x0671..=0x0673 | 0x0675
    )
}

/// True if `(prev_base, next_base)` forms a mandatory `Lam-Alef` (`لا`) ligature that MUST NOT
/// be broken by inserting a kashida.
#[inline]
pub const fn is_mandatory_lam_alef(prev_base: char, next_base: char) -> bool {
    is_lam(prev_base) && is_alef(next_base)
}

/// Calligraphic priority tier for a candidate kashida insertion site (lower rank = preferred first).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum KashidaPriority {
    /// Tier 1: Adjacent to an explicit author-inserted Kashida (`ـ`).
    ExplicitKashida = 1,
    /// Tier 2: After Seen (`س`), Sheen (`ش`), Sad (`ص`), or Dad (`ض`).
    AfterSeenSad = 2,
    /// Tier 3: Before final Heh (`ه`), Teh Marbuta (`ة`), Dal (`د`), or Thal (`ذ`).
    BeforeFinalHehDal = 3,
    /// Tier 4: Before final Alef (`ا`, excluding `لا`), Tah (`ط`), Zah (`ظ`), Kaf (`ك`/`ک`), Gaf (`گ`).
    BeforeFinalAlefKaf = 4,
    /// Tier 5: Before medial Beh/Teh/Theh/Noon/Yeh/Feh/Qaf/Meem.
    BeforeMedialConnectable = 5,
    /// Tier 6: Any other legal Arabic joining connection.
    GeneralJoining = 6,
}

/// A legal candidate position for inserting one or more `U+0640` kashidas inside `text`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KashidaOpportunity {
    /// UTF-8 byte offset in `text` where `U+0640` would be inserted (after any diacritics on `prev`).
    pub byte_offset: usize,
    /// Unicode scalar value offset in `text`.
    pub char_offset: usize,
    /// Index of the word containing this opportunity.
    pub word_index: usize,
    /// Base letter immediately preceding the join.
    pub prev_base: char,
    /// Base letter immediately following the join.
    pub next_base: char,
    /// Calligraphic priority tier.
    pub priority: KashidaPriority,
}

/// Configuration for Arabic Kashida justification.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct KashidaConfig {
    /// Maximum number of distinct kashida sites activated within a single Arabic word.
    /// Traditional Naskh uses `1` primary site per word; `2+` spreads stretch more evenly.
    pub max_sites_per_word: usize,
    /// Maximum number of `U+0640` glyphs inserted at a single site.
    pub max_kashidas_per_site: usize,
    /// Ratio of justification slack absorbed by kashidas (`0.0..=1.0`, default `1.0`).
    pub kashida_ratio: f64,
}

impl Default for KashidaConfig {
    fn default() -> Self {
        Self {
            max_sites_per_word: 1,
            max_kashidas_per_site: 6,
            kashida_ratio: 1.0,
        }
    }
}

/// Concrete kashida insertion record applied at a specific offset in the source text.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct KashidaInsertion {
    pub byte_offset: usize,
    pub char_offset: usize,
    pub count: usize,
    pub added_width_px: f64,
    pub priority: KashidaPriority,
}

/// Result of justifying an Arabic (or mixed) line via Kashida insertion.
#[derive(Debug, Clone, PartialEq)]
pub struct KashidaJustifyResult {
    /// Materialized string with `U+0640` kashidas inserted at the chosen legal sites.
    pub justified_text: String,
    /// Ordered list of insertions (ascending by `byte_offset`).
    pub insertions: Vec<KashidaInsertion>,
    /// Total number of `U+0640` glyphs inserted.
    pub total_kashidas: usize,
    /// Total horizontal width absorbed by kashidas (px).
    pub absorbed_width_px: f64,
    /// Remaining justification slack (px) to distribute via inter-word spaces.
    pub remaining_slack_px: f64,
}

/// Classify the calligraphic priority of a legal join `(prev_base, next_base, next_is_word_final)`.
fn classify_join_priority(
    prev_base: char,
    next_base: char,
    next_is_word_final: bool,
) -> KashidaPriority {
    if prev_base == KASHIDA_CHAR || next_base == KASHIDA_CHAR {
        return KashidaPriority::ExplicitKashida;
    }
    if matches!(prev_base, 'س' | 'ش' | 'ص' | 'ض') {
        return KashidaPriority::AfterSeenSad;
    }
    if next_is_word_final && matches!(next_base, 'ه' | 'ة' | 'د' | 'ذ' | 'ھ' | 'ە') {
        return KashidaPriority::BeforeFinalHehDal;
    }
    if next_is_word_final
        && (is_alef(next_base) || matches!(next_base, 'ط' | 'ظ' | 'ك' | 'ک' | 'گ' | 'ل'))
    {
        return KashidaPriority::BeforeFinalAlefKaf;
    }
    if matches!(
        next_base,
        'ب' | 'ت'
            | 'ث'
            | 'ن'
            | 'ي'
            | 'ى'
            | 'ی'
            | 'ف'
            | 'ق'
            | 'م'
            | 'پ'
            | 'ج'
            | 'ح'
            | 'خ'
            | 'ع'
            | 'غ'
    ) {
        return KashidaPriority::BeforeMedialConnectable;
    }
    KashidaPriority::GeneralJoining
}

/// Discover all legal kashida insertion opportunities in `text` respecting Arabic joining classes,
/// combining diacritic transparency, and mandatory `Lam-Alef` (`لا`) ligature protection.
pub fn find_kashida_opportunities(text: &str) -> Vec<KashidaOpportunity> {
    let chars: Vec<(usize, char, ArabicJoiningType)> = text
        .char_indices()
        .map(|(b, ch)| (b, ch, arabic_joining_type(ch)))
        .collect();

    if chars.len() < 2 {
        return Vec::new();
    }

    // Collect indices of non-transparent characters along with their word id
    let mut opportunities = Vec::new();
    let mut word_index = 0usize;
    let mut in_word = false;

    // Build list of base (non-Transparent) char indices in `chars`
    let base_indices: Vec<usize> = chars
        .iter()
        .enumerate()
        .filter(|(_, (_, _, jt))| *jt != ArabicJoiningType::Transparent)
        .map(|(i, _)| i)
        .collect();

    // Assign word indices to each base char (splitting on whitespace / NonJoining)
    let mut base_word_ids = vec![0usize; base_indices.len()];
    for (pos, &ci) in base_indices.iter().enumerate() {
        let (_, ch, jt) = chars[ci];
        if ch.is_whitespace() || jt == ArabicJoiningType::NonJoining {
            if in_word {
                word_index += 1;
                in_word = false;
            }
            base_word_ids[pos] = word_index;
        } else {
            in_word = true;
            base_word_ids[pos] = word_index;
        }
    }

    for pos in 0..base_indices.len().saturating_sub(1) {
        let prev_ci = base_indices[pos];
        let next_ci = base_indices[pos + 1];

        let (_, prev_ch, prev_jt) = chars[prev_ci];
        let (next_byte, next_ch, next_jt) = chars[next_ci];

        // Must be legally joinable
        if !prev_jt.joins_following() || !next_jt.joins_preceding() {
            continue;
        }
        // Never insert between ZWJ and another char (only genuine Arabic letters or Tatweel)
        if prev_ch == '\u{200D}' || next_ch == '\u{200D}' {
            continue;
        }
        // Protect mandatory Lam-Alef (`لا`) ligature
        if is_mandatory_lam_alef(prev_ch, next_ch) {
            continue;
        }

        // Determine if `next_ch` is the final joining character of its word
        let next_is_word_final = pos + 2 >= base_indices.len()
            || !next_jt.joins_following()
            || base_word_ids[pos + 2] != base_word_ids[pos + 1]
            || !chars[base_indices[pos + 2]].2.joins_preceding();

        let priority = classify_join_priority(prev_ch, next_ch, next_is_word_final);

        // Insert right before `next_ci` (so any Transparent harakat on `prev_ci` stay attached to `prev_ci`!)
        opportunities.push(KashidaOpportunity {
            byte_offset: next_byte,
            char_offset: next_ci,
            word_index: base_word_ids[pos],
            prev_base: prev_ch,
            next_base: next_ch,
            priority,
        });
    }

    opportunities
}

/// Justify `text` by inserting `U+0640` kashidas at the highest-priority legal Arabic joining
/// positions to absorb up to `extra_width_px * config.kashida_ratio`.
///
/// Selects up to `config.max_sites_per_word` best sites per Arabic word (preferring higher
/// priority, and breaking ties toward the end of each word as in traditional Naskh typography),
/// then distributes kashidas round-robin across selected sites up to `config.max_kashidas_per_site`.
pub fn justify_with_kashida(
    text: &str,
    extra_width_px: f64,
    kashida_advance_px: f64,
    config: &KashidaConfig,
) -> KashidaJustifyResult {
    let target_width = (extra_width_px * config.kashida_ratio.clamp(0.0, 1.0)).max(0.0);
    if target_width <= 1e-6
        || kashida_advance_px <= 1e-6
        || config.max_sites_per_word == 0
        || config.max_kashidas_per_site == 0
    {
        return KashidaJustifyResult {
            justified_text: text.to_string(),
            insertions: Vec::new(),
            total_kashidas: 0,
            absorbed_width_px: 0.0,
            remaining_slack_px: extra_width_px.max(0.0),
        };
    }

    let opportunities = find_kashida_opportunities(text);
    if opportunities.is_empty() {
        return KashidaJustifyResult {
            justified_text: text.to_string(),
            insertions: Vec::new(),
            total_kashidas: 0,
            absorbed_width_px: 0.0,
            remaining_slack_px: extra_width_px.max(0.0),
        };
    }

    // Group opportunities by word_index and pick up to `max_sites_per_word` best sites per word
    let mut selected: Vec<KashidaOpportunity> = Vec::new();
    let mut i = 0usize;
    while i < opportunities.len() {
        let w_id = opportunities[i].word_index;
        let mut j = i + 1;
        while j < opportunities.len() && opportunities[j].word_index == w_id {
            j += 1;
        }
        let mut word_ops: Vec<KashidaOpportunity> = opportunities[i..j].to_vec();
        // Sort by (priority ASC, byte_offset DESC) so later connections in the word win ties
        word_ops.sort_by(|a, b| {
            a.priority
                .cmp(&b.priority)
                .then_with(|| b.byte_offset.cmp(&a.byte_offset))
        });
        word_ops.truncate(config.max_sites_per_word);
        selected.extend(word_ops);
        i = j;
    }

    // Sort all selected sites globally by priority ASC, then word order
    selected.sort_by(|a, b| {
        a.priority
            .cmp(&b.priority)
            .then_with(|| a.byte_offset.cmp(&b.byte_offset))
    });

    let needed_total = (target_width / kashida_advance_px).floor() as usize;
    if needed_total == 0 {
        return KashidaJustifyResult {
            justified_text: text.to_string(),
            insertions: Vec::new(),
            total_kashidas: 0,
            absorbed_width_px: 0.0,
            remaining_slack_px: extra_width_px.max(0.0),
        };
    }

    let mut counts = vec![0usize; selected.len()];
    let mut assigned = 0usize;
    let max_capacity = selected.len() * config.max_kashidas_per_site;
    let goal = needed_total.min(max_capacity);

    // Round-robin distribution across selected sites (highest priority first on partial rounds)
    while assigned < goal {
        let mut progressed = false;
        for count in &mut counts {
            if assigned >= goal {
                break;
            }
            if *count < config.max_kashidas_per_site {
                *count += 1;
                assigned += 1;
                progressed = true;
            }
        }
        if !progressed {
            break;
        }
    }

    // Build ordered insertion list (ascending by byte_offset)
    let mut insertions: Vec<KashidaInsertion> = selected
        .into_iter()
        .zip(counts)
        .filter(|(_, c)| *c > 0)
        .map(|(op, count)| KashidaInsertion {
            byte_offset: op.byte_offset,
            char_offset: op.char_offset,
            count,
            added_width_px: count as f64 * kashida_advance_px,
            priority: op.priority,
        })
        .collect();
    insertions.sort_by_key(|ins| ins.byte_offset);

    // Materialize justified string
    let mut justified_text = String::with_capacity(text.len() + assigned * KASHIDA_CHAR.len_utf8());
    let mut cursor = 0usize;
    for ins in &insertions {
        justified_text.push_str(&text[cursor..ins.byte_offset]);
        for _ in 0..ins.count {
            justified_text.push(KASHIDA_CHAR);
        }
        cursor = ins.byte_offset;
    }
    justified_text.push_str(&text[cursor..]);

    let absorbed_width_px = assigned as f64 * kashida_advance_px;
    let remaining_slack_px = (extra_width_px - absorbed_width_px).max(0.0);

    KashidaJustifyResult {
        justified_text,
        insertions,
        total_kashidas: assigned,
        absorbed_width_px,
        remaining_slack_px,
    }
}
