//! Korean / CJK / Latin Font License & Redistribution Auditor (`font_license`).
//!
//! Classifies 95+ real Korean, CJK, and Latin fonts into license/redistribution tiers
//! (`OpenSource`, `FreeRedistributable`, `OsBundledRestricted`, `CommercialProprietary`,
//! `Unknown`) and recommends metric-compatible open-license replacements using
//! [`crate::renderer::font_pro::panose_match`].
//!
//! Rules emitted:
//! - `LIC-001` (`Error`): Commercial proprietary font requiring a paid license / embedding fee.
//! - `LIC-002` (`Warning`): OS-bundled restricted font (Windows/macOS EULA; not freely redistributable).
//! - `LIC-003` (`Info`): Unrecognized font requiring manual license verification.
//!
//! 100% pure-Rust and WASM-safe.

use crate::model::{Document, InlineControl, PanoseInfo, Paragraph};
use crate::renderer::font_pro::panose_match::{
    MatchStrategy, PanoseMatcher, resolve_font_substitution,
};
use crate::validator::{Severity, ValidationFinding};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

/// High-level legal redistribution & embedding classification tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FontLicenseTier {
    /// Open-source license (SIL OFL 1.1, Apache 2.0, MIT, Bitstream Vera / DejaVu, GPL+FE).
    OpenSource,
    /// Free public/corporate license permitting free embedding & redistribution (KOGL, Hancom Open, KoPub, etc.).
    FreeRedistributable,
    /// Bundled with Windows or macOS under OS EULA; cannot be redistributed/embedded freely on other platforms.
    OsBundledRestricted,
    /// Commercial proprietary foundry font requiring an explicit commercial/embedding license.
    CommercialProprietary,
    /// Not present in the built-in 95+ font catalog; manual license audit required.
    Unknown,
}

impl FontLicenseTier {
    /// Returns `true` for fonts that can be freely embedded and redistributed without commercial fees.
    pub const fn is_open_or_free(self) -> bool {
        matches!(self, Self::OpenSource | Self::FreeRedistributable)
    }

    /// Returns `true` for commercial or OS-restricted fonts that need an open replacement for safe redistribution.
    pub const fn requires_replacement(self) -> bool {
        matches!(
            self,
            Self::OsBundledRestricted | Self::CommercialProprietary
        )
    }
}

/// Specific license family identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FontLicenseKind {
    SilOfl11,
    Apache2,
    Mit,
    DejaVuBitstream,
    GplFontException,
    UbuntuFontLicense,
    HancomOpen,
    KoglPublic,
    KoPubFree,
    CorporateFree,
    WindowsEula,
    AppleEula,
    CommercialFoundry,
    Unknown,
}

/// Static font license catalog record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FontLicenseEntry {
    pub canonical_name: &'static str,
    pub aliases: &'static [&'static str],
    pub foundry: &'static str,
    pub tier: FontLicenseTier,
    pub license_kind: FontLicenseKind,
    pub license_name: &'static str,
    pub embeddable_in_pdf_web: bool,
    pub commercial_redistribution_ok: bool,
    /// Optional explicit Latin metric-twin open replacement (e.g., `Calibri` -> `Carlito`).
    pub explicit_open_twin: Option<&'static str>,
}

macro_rules! lic_entry {
    (
        $name:expr,
        [$($alias:expr),* $(,)?],
        $foundry:expr,
        $tier:ident,
        $kind:ident,
        $lic_name:expr,
        $embed:expr,
        $redist:expr,
        $twin:expr
    ) => {
        FontLicenseEntry {
            canonical_name: $name,
            aliases: &[$($alias),*],
            foundry: $foundry,
            tier: FontLicenseTier::$tier,
            license_kind: FontLicenseKind::$kind,
            license_name: $lic_name,
            embeddable_in_pdf_web: $embed,
            commercial_redistribution_ok: $redist,
            explicit_open_twin: $twin,
        }
    };
}

/// Built-in license classification catalog covering 96 real Korean, CJK, and Latin fonts.
pub const FONT_LICENSE_CATALOG: &[FontLicenseEntry] = &[
    // =========================================================================
    // A. Open / Free Korean & CJK Fonts (38 entries)
    // =========================================================================
    lic_entry!(
        "함초롬바탕",
        [
            "HCR Batang",
            "HCRBatang",
            "함초롬바탕 LVT",
            "함초롬바탕 확장",
            "함초롬바탕 확장B"
        ],
        "Hancom",
        FreeRedistributable,
        HancomOpen,
        "Hancom Hamchorom Free License",
        true,
        true,
        None
    ),
    lic_entry!(
        "함초롬돋움",
        [
            "HCR Dotum",
            "HCRDotum",
            "함초롬돋움 LVT",
            "함초롬돋움 확장",
            "함초롬돋움 확장B"
        ],
        "Hancom",
        FreeRedistributable,
        HancomOpen,
        "Hancom Hamchorom Free License",
        true,
        true,
        None
    ),
    lic_entry!(
        "나눔고딕",
        [
            "NanumGothic",
            "Nanum Gothic",
            "나눔고딕OTF",
            "나눔고딕 에코",
            "NanumGothicEco"
        ],
        "Naver",
        OpenSource,
        SilOfl11,
        "SIL OFL 1.1",
        true,
        true,
        None
    ),
    lic_entry!(
        "나눔명조",
        [
            "NanumMyeongjo",
            "Nanum Myeongjo",
            "나눔명조OTF",
            "나눔명조 에코",
            "NanumMyeongjoEco"
        ],
        "Naver",
        OpenSource,
        SilOfl11,
        "SIL OFL 1.1",
        true,
        true,
        None
    ),
    lic_entry!(
        "나눔바른고딕",
        [
            "NanumBarunGothic",
            "Nanum Barun Gothic",
            "나눔바른고딕OTF",
            "나눔바른고딕 옛한글"
        ],
        "Naver",
        OpenSource,
        SilOfl11,
        "SIL OFL 1.1",
        true,
        true,
        None
    ),
    lic_entry!(
        "나눔바른펜",
        ["NanumBarunpen", "Nanum Barunpen"],
        "Naver",
        OpenSource,
        SilOfl11,
        "SIL OFL 1.1",
        true,
        true,
        None
    ),
    lic_entry!(
        "나눔스퀘어",
        [
            "NanumSquare",
            "Nanum Square",
            "나눔스퀘어OTF",
            "나눔스퀘어_ac"
        ],
        "Naver",
        OpenSource,
        SilOfl11,
        "SIL OFL 1.1",
        true,
        true,
        None
    ),
    lic_entry!(
        "나눔스퀘어라운드",
        ["NanumSquareRound", "Nanum Square Round"],
        "Naver",
        OpenSource,
        SilOfl11,
        "SIL OFL 1.1",
        true,
        true,
        None
    ),
    lic_entry!(
        "나눔스퀘어 네오",
        ["NanumSquare Neo", "NanumSquareNeo", "나눔스퀘어네오"],
        "Naver",
        OpenSource,
        SilOfl11,
        "SIL OFL 1.1",
        true,
        true,
        None
    ),
    lic_entry!(
        "나눔고딕코딩",
        ["NanumGothicCoding", "Nanum Gothic Coding"],
        "Naver",
        OpenSource,
        SilOfl11,
        "SIL OFL 1.1",
        true,
        true,
        None
    ),
    lic_entry!(
        "나눔손글씨",
        [
            "NanumPen",
            "NanumBrush",
            "나눔손글씨 펜",
            "나눔손글씨 붓",
            "Nanum Pen Script",
            "Nanum Brush Script"
        ],
        "Naver",
        OpenSource,
        SilOfl11,
        "SIL OFL 1.1",
        true,
        true,
        None
    ),
    lic_entry!(
        "마루부리",
        ["MaruBuri", "Maru Buri", "마루 부리"],
        "Naver",
        OpenSource,
        SilOfl11,
        "SIL OFL 1.1",
        true,
        true,
        None
    ),
    lic_entry!(
        "본고딕",
        [
            "Noto Sans KR",
            "Noto Sans CJK KR",
            "NotoSansKR",
            "NotoSansCJKkr",
            "Source Han Sans K",
            "Source Han Sans KR",
            "본고딕 KR"
        ],
        "Google / Adobe",
        OpenSource,
        SilOfl11,
        "SIL OFL 1.1",
        true,
        true,
        None
    ),
    lic_entry!(
        "본명조",
        [
            "Noto Serif KR",
            "Noto Serif CJK KR",
            "NotoSerifKR",
            "NotoSerifCJKkr",
            "Source Han Serif K",
            "Source Han Serif KR",
            "본명조 KR"
        ],
        "Google / Adobe",
        OpenSource,
        SilOfl11,
        "SIL OFL 1.1",
        true,
        true,
        None
    ),
    lic_entry!(
        "Noto Sans",
        [
            "Noto Sans JP",
            "Noto Sans SC",
            "Noto Sans TC",
            "Noto Sans CJK JP",
            "Noto Sans CJK SC",
            "Noto Sans Mono"
        ],
        "Google",
        OpenSource,
        SilOfl11,
        "SIL OFL 1.1",
        true,
        true,
        None
    ),
    lic_entry!(
        "Noto Serif",
        [
            "Noto Serif JP",
            "Noto Serif SC",
            "Noto Serif TC",
            "Noto Serif CJK JP",
            "Noto Serif CJK SC"
        ],
        "Google",
        OpenSource,
        SilOfl11,
        "SIL OFL 1.1",
        true,
        true,
        None
    ),
    lic_entry!(
        "프리텐다드",
        [
            "Pretendard",
            "Pretendard Variable",
            "Pretendard GOV",
            "Pretendard Std",
            "Pretendard JP",
            "프리텐다드 GOV"
        ],
        "Kil Hyung-jin",
        OpenSource,
        SilOfl11,
        "SIL OFL 1.1",
        true,
        true,
        None
    ),
    lic_entry!(
        "D2Coding",
        ["D2 Coding", "D2Coding Ligature", "D2CodingVer1.3"],
        "Naver D2",
        OpenSource,
        SilOfl11,
        "SIL OFL 1.1",
        true,
        true,
        None
    ),
    lic_entry!(
        "KoPub바탕",
        [
            "KoPubBatang",
            "KoPub 바탕",
            "KoPub 바탕체",
            "KoPubWorld바탕체",
            "KoPubWorld Batang",
            "Kopub Batang"
        ],
        "Korea Publishers Society",
        FreeRedistributable,
        KoPubFree,
        "KoPub Free Public License",
        true,
        true,
        None
    ),
    lic_entry!(
        "KoPub돋움",
        [
            "KoPubDotum",
            "KoPub 돋움",
            "KoPub 돋움체",
            "KoPubWorld돋움체",
            "KoPubWorld Dotum",
            "Kopub Dotum"
        ],
        "Korea Publishers Society",
        FreeRedistributable,
        KoPubFree,
        "KoPub Free Public License",
        true,
        true,
        None
    ),
    lic_entry!(
        "공공누리",
        ["공공누리체", "KOGL", "대한민국 정부상징체", "GovSymbol"],
        "MCST Korea",
        FreeRedistributable,
        KoglPublic,
        "KOGL Type 1 (공공누리 제1유형)",
        true,
        true,
        None
    ),
    lic_entry!(
        "스포카 한 산스 네오",
        [
            "Spoqa Han Sans Neo",
            "Spoqa Han Sans",
            "SpoqaHanSansNeo",
            "스포카한산스"
        ],
        "Spoqa",
        OpenSource,
        SilOfl11,
        "SIL OFL 1.1",
        true,
        true,
        None
    ),
    lic_entry!(
        "IBM Plex Sans KR",
        [
            "IBM Plex Sans",
            "IBM Plex Serif",
            "IBM Plex Mono",
            "IBMPlexSansKR"
        ],
        "IBM",
        OpenSource,
        SilOfl11,
        "SIL OFL 1.1",
        true,
        true,
        None
    ),
    lic_entry!(
        "SUIT",
        ["SUIT Variable", "수트", "SUIT-Regular"],
        "Sunn",
        OpenSource,
        SilOfl11,
        "SIL OFL 1.1",
        true,
        true,
        None
    ),
    lic_entry!(
        "G마켓 산스",
        [
            "Gmarket Sans",
            "GmarketSans",
            "Gmarket Sans TTF",
            "지마켓산스"
        ],
        "Gmarket",
        FreeRedistributable,
        CorporateFree,
        "Gmarket Free Font License",
        true,
        true,
        None
    ),
    lic_entry!(
        "서울남산체",
        ["SeoulNamsan", "서울남산", "서울남산 장체", "SeoulNamsanCM"],
        "Seoul Metropolitan Gov",
        FreeRedistributable,
        KoglPublic,
        "Seoul Public Font Free License",
        true,
        true,
        None
    ),
    lic_entry!(
        "서울한강체",
        [
            "SeoulHangang",
            "서울한강",
            "서울한강 장체",
            "SeoulHangangCM"
        ],
        "Seoul Metropolitan Gov",
        FreeRedistributable,
        KoglPublic,
        "Seoul Public Font Free License",
        true,
        true,
        None
    ),
    lic_entry!(
        "배달의민족 도현",
        [
            "BM DOHYEON",
            "BMDOHYEON",
            "배민 도현체",
            "배달의민족 주아",
            "BM JUA",
            "배달의민족 한나체",
            "BM HANNA"
        ],
        "Woowa Brothers",
        OpenSource,
        SilOfl11,
        "SIL OFL 1.1",
        true,
        true,
        None
    ),
    lic_entry!(
        "은바탕",
        ["UnBatang", "Un Batang"],
        "Un-fonts Project",
        OpenSource,
        GplFontException,
        "GPL with Font Exception",
        true,
        true,
        None
    ),
    lic_entry!(
        "은돋움",
        ["UnDotum", "Un Dotum"],
        "Un-fonts Project",
        OpenSource,
        GplFontException,
        "GPL with Font Exception",
        true,
        true,
        None
    ),
    lic_entry!(
        "은궁서",
        ["UnGungseo", "Un Gungseo"],
        "Un-fonts Project",
        OpenSource,
        GplFontException,
        "GPL with Font Exception",
        true,
        true,
        None
    ),
    lic_entry!(
        "백묵 바탕",
        [
            "Baekmuk Batang",
            "Baekmuk Dotum",
            "Baekmuk Gulim",
            "Baekmuk Headline",
            "백묵 돋움",
            "백묵 굴림"
        ],
        "Kim Jeong-Hwan",
        OpenSource,
        Mit,
        "Baekmuk Open License",
        true,
        true,
        None
    ),
    lic_entry!(
        "고운바탕",
        ["Gowun Batang", "GowunBatang"],
        "Yanghee Ryu",
        OpenSource,
        SilOfl11,
        "SIL OFL 1.1",
        true,
        true,
        None
    ),
    lic_entry!(
        "고운돋움",
        ["Gowun Dodum", "GowunDodum"],
        "Yanghee Ryu",
        OpenSource,
        SilOfl11,
        "SIL OFL 1.1",
        true,
        true,
        None
    ),
    lic_entry!(
        "조선일보명조",
        [
            "ChosunilboNM",
            "ChosunNm",
            "ChosunKm",
            "ChosunGs",
            "조선명조",
            "조선궁서"
        ],
        "Chosun Ilbo",
        FreeRedistributable,
        CorporateFree,
        "Chosun Free Font License",
        true,
        true,
        None
    ),
    lic_entry!(
        "페이퍼로지",
        ["Paperlogy", "Paperozi"],
        "Freesentation",
        OpenSource,
        SilOfl11,
        "SIL OFL 1.1",
        true,
        true,
        None
    ),
    lic_entry!(
        "Wanted Sans",
        ["Wanted Sans Variable", "원티드 산스", "WantedSans"],
        "WantedLab",
        OpenSource,
        SilOfl11,
        "SIL OFL 1.1",
        true,
        true,
        None
    ),
    lic_entry!(
        "카카오 큰글씨",
        ["KakaoBigSans", "KakaoSmallSans", "카카오 작은글씨"],
        "Kakao",
        OpenSource,
        SilOfl11,
        "SIL OFL 1.1",
        true,
        true,
        None
    ),
    // =========================================================================
    // B. Open / Free Latin & Code Fonts (17 entries)
    // =========================================================================
    lic_entry!(
        "Liberation Sans",
        ["LiberationSans", "Liberation Sans Narrow"],
        "Red Hat",
        OpenSource,
        SilOfl11,
        "SIL OFL 1.1",
        true,
        true,
        None
    ),
    lic_entry!(
        "Liberation Serif",
        ["LiberationSerif"],
        "Red Hat",
        OpenSource,
        SilOfl11,
        "SIL OFL 1.1",
        true,
        true,
        None
    ),
    lic_entry!(
        "Liberation Mono",
        ["LiberationMono"],
        "Red Hat",
        OpenSource,
        SilOfl11,
        "SIL OFL 1.1",
        true,
        true,
        None
    ),
    lic_entry!(
        "DejaVu Sans",
        ["DejaVuSans", "DejaVu Sans Condensed"],
        "DejaVu Project",
        OpenSource,
        DejaVuBitstream,
        "Bitstream Vera / DejaVu License",
        true,
        true,
        None
    ),
    lic_entry!(
        "DejaVu Serif",
        ["DejaVuSerif", "DejaVu Serif Condensed"],
        "DejaVu Project",
        OpenSource,
        DejaVuBitstream,
        "Bitstream Vera / DejaVu License",
        true,
        true,
        None
    ),
    lic_entry!(
        "DejaVu Sans Mono",
        ["DejaVuSansMono"],
        "DejaVu Project",
        OpenSource,
        DejaVuBitstream,
        "Bitstream Vera / DejaVu License",
        true,
        true,
        None
    ),
    lic_entry!(
        "Roboto",
        [
            "Roboto Condensed",
            "Roboto Slab",
            "Roboto Mono",
            "Roboto Flex"
        ],
        "Google",
        OpenSource,
        Apache2,
        "Apache License 2.0",
        true,
        true,
        None
    ),
    lic_entry!(
        "Open Sans",
        ["OpenSans"],
        "Steve Matteson / Google",
        OpenSource,
        SilOfl11,
        "SIL OFL 1.1",
        true,
        true,
        None
    ),
    lic_entry!(
        "Inter",
        ["Inter Variable", "Inter Tight"],
        "Rasmus Andersson",
        OpenSource,
        SilOfl11,
        "SIL OFL 1.1",
        true,
        true,
        None
    ),
    lic_entry!(
        "Lato",
        ["Lato Regular", "Lato Bold"],
        "Lukasz Dziedzic",
        OpenSource,
        SilOfl11,
        "SIL OFL 1.1",
        true,
        true,
        None
    ),
    lic_entry!(
        "Source Sans 3",
        [
            "Source Sans Pro",
            "Source Serif 4",
            "Source Serif Pro",
            "Source Code Pro"
        ],
        "Adobe",
        OpenSource,
        SilOfl11,
        "SIL OFL 1.1",
        true,
        true,
        None
    ),
    lic_entry!(
        "JetBrains Mono",
        ["JetBrainsMono"],
        "JetBrains",
        OpenSource,
        SilOfl11,
        "SIL OFL 1.1",
        true,
        true,
        None
    ),
    lic_entry!(
        "Fira Code",
        ["FiraCode", "Fira Sans", "Fira Mono"],
        "Mozilla / Nikita Prokopov",
        OpenSource,
        SilOfl11,
        "SIL OFL 1.1",
        true,
        true,
        None
    ),
    lic_entry!(
        "Carlito",
        ["Carlito Regular"],
        "Google Crosextra",
        OpenSource,
        SilOfl11,
        "SIL OFL 1.1",
        true,
        true,
        None
    ),
    lic_entry!(
        "Caladea",
        ["Caladea Regular"],
        "Google Crosextra",
        OpenSource,
        Apache2,
        "Apache License 2.0",
        true,
        true,
        None
    ),
    lic_entry!(
        "GNU FreeFont",
        ["FreeSerif", "FreeSans", "FreeMono"],
        "GNU Project",
        OpenSource,
        GplFontException,
        "GPL v3 with Font Exception",
        true,
        true,
        None
    ),
    lic_entry!(
        "Ubuntu",
        ["Ubuntu Mono", "Ubuntu Sans", "Ubuntu Condensed"],
        "Canonical",
        OpenSource,
        UbuntuFontLicense,
        "Ubuntu Font License 1.0",
        true,
        true,
        None
    ),
    // =========================================================================
    // C. OS-Bundled Restricted Fonts — Windows / macOS (22 entries)
    // =========================================================================
    lic_entry!(
        "맑은 고딕",
        [
            "Malgun Gothic",
            "맑은고딕",
            "MalgunGothic",
            "Malgun Gothic Semilight"
        ],
        "Microsoft / Sandoll",
        OsBundledRestricted,
        WindowsEula,
        "Microsoft Windows EULA (Non-Redistributable)",
        false,
        false,
        None
    ),
    lic_entry!(
        "바탕",
        ["Batang"],
        "Microsoft / Hanyang",
        OsBundledRestricted,
        WindowsEula,
        "Microsoft Windows EULA (Non-Redistributable)",
        false,
        false,
        None
    ),
    lic_entry!(
        "바탕체",
        ["BatangChe"],
        "Microsoft / Hanyang",
        OsBundledRestricted,
        WindowsEula,
        "Microsoft Windows EULA (Non-Redistributable)",
        false,
        false,
        None
    ),
    lic_entry!(
        "돋움",
        ["Dotum"],
        "Microsoft / Hanyang",
        OsBundledRestricted,
        WindowsEula,
        "Microsoft Windows EULA (Non-Redistributable)",
        false,
        false,
        None
    ),
    lic_entry!(
        "돋움체",
        ["DotumChe"],
        "Microsoft / Hanyang",
        OsBundledRestricted,
        WindowsEula,
        "Microsoft Windows EULA (Non-Redistributable)",
        false,
        false,
        None
    ),
    lic_entry!(
        "굴림",
        ["Gulim"],
        "Microsoft / Hanyang",
        OsBundledRestricted,
        WindowsEula,
        "Microsoft Windows EULA (Non-Redistributable)",
        false,
        false,
        None
    ),
    lic_entry!(
        "굴림체",
        ["GulimChe"],
        "Microsoft / Hanyang",
        OsBundledRestricted,
        WindowsEula,
        "Microsoft Windows EULA (Non-Redistributable)",
        false,
        false,
        None
    ),
    lic_entry!(
        "새굴림",
        ["New Gulim", "NewGulim"],
        "Microsoft / Hanyang",
        OsBundledRestricted,
        WindowsEula,
        "Microsoft Windows EULA (Non-Redistributable)",
        false,
        false,
        None
    ),
    lic_entry!(
        "궁서",
        ["Gungsuh", "Gungseo"],
        "Microsoft / Hanyang",
        OsBundledRestricted,
        WindowsEula,
        "Microsoft Windows EULA (Non-Redistributable)",
        false,
        false,
        None
    ),
    lic_entry!(
        "궁서체",
        ["GungsuhChe", "GungseoChe"],
        "Microsoft / Hanyang",
        OsBundledRestricted,
        WindowsEula,
        "Microsoft Windows EULA (Non-Redistributable)",
        false,
        false,
        None
    ),
    lic_entry!(
        "AppleSDGothicNeo",
        [
            "Apple SD Gothic Neo",
            "Apple SD 산돌고딕 Neo",
            "애플SD산돌고딕Neo",
            "AppleSDGothicNeo-Regular"
        ],
        "Apple / Sandoll",
        OsBundledRestricted,
        AppleEula,
        "Apple macOS/iOS EULA (Non-Redistributable)",
        false,
        false,
        None
    ),
    lic_entry!(
        "AppleMyungjo",
        ["Apple Myungjo", "애플명조"],
        "Apple",
        OsBundledRestricted,
        AppleEula,
        "Apple macOS/iOS EULA (Non-Redistributable)",
        false,
        false,
        None
    ),
    lic_entry!(
        "AppleGothic",
        ["Apple Gothic", "애플고딕"],
        "Apple",
        OsBundledRestricted,
        AppleEula,
        "Apple macOS/iOS EULA (Non-Redistributable)",
        false,
        false,
        None
    ),
    lic_entry!(
        "Calibri",
        ["Calibri Light"],
        "Microsoft",
        OsBundledRestricted,
        WindowsEula,
        "Microsoft Windows/Office EULA",
        false,
        false,
        Some("Carlito")
    ),
    lic_entry!(
        "Cambria",
        ["Cambria Math"],
        "Microsoft",
        OsBundledRestricted,
        WindowsEula,
        "Microsoft Windows/Office EULA",
        false,
        false,
        Some("Caladea")
    ),
    lic_entry!(
        "Arial",
        ["Arial Narrow", "Arial Black", "Arial Unicode MS"],
        "Monotype / Microsoft",
        OsBundledRestricted,
        WindowsEula,
        "Monotype / Windows EULA",
        false,
        false,
        Some("Liberation Sans")
    ),
    lic_entry!(
        "Times New Roman",
        ["TimesNewRoman", "Times"],
        "Monotype / Microsoft",
        OsBundledRestricted,
        WindowsEula,
        "Monotype / Windows EULA",
        false,
        false,
        Some("Liberation Serif")
    ),
    lic_entry!(
        "Segoe UI",
        ["SegoeUI", "Segoe UI Symbol", "Segoe UI Emoji"],
        "Microsoft",
        OsBundledRestricted,
        WindowsEula,
        "Microsoft Windows EULA",
        false,
        false,
        Some("Liberation Sans")
    ),
    lic_entry!(
        "Consolas",
        ["Courier New", "CourierNew", "Courier"],
        "Microsoft / Monotype",
        OsBundledRestricted,
        WindowsEula,
        "Microsoft Windows EULA",
        false,
        false,
        Some("Liberation Mono")
    ),
    lic_entry!(
        "Georgia",
        ["Verdana", "Tahoma", "Trebuchet MS"],
        "Microsoft",
        OsBundledRestricted,
        WindowsEula,
        "Microsoft Windows EULA",
        false,
        false,
        Some("DejaVu Serif")
    ),
    lic_entry!(
        "Yu Gothic",
        [
            "YuGothic",
            "游ゴシック",
            "Yu Mincho",
            "游明朝",
            "MS Mincho",
            "MS Gothic",
            "Meiryo",
            "メイリオ"
        ],
        "Microsoft / Jiyukobo",
        OsBundledRestricted,
        WindowsEula,
        "Microsoft Windows CJK EULA",
        false,
        false,
        Some("Noto Sans")
    ),
    lic_entry!(
        "Microsoft YaHei",
        [
            "微软雅黑",
            "SimSun",
            "宋体",
            "SimHei",
            "黑体",
            "PingFang SC",
            "PingFang TC",
            "Hiragino Sans"
        ],
        "Microsoft / Apple",
        OsBundledRestricted,
        WindowsEula,
        "OS Bundled CJK EULA",
        false,
        false,
        Some("Noto Sans")
    ),
    // =========================================================================
    // D. Commercial Proprietary Korean & Latin Foundries (23 entries)
    // =========================================================================
    lic_entry!(
        "윤고딕",
        [
            "YoonGothic",
            "윤고딕 100",
            "윤고딕 300",
            "윤고딕 310",
            "윤고딕 320",
            "윤고딕 330",
            "윤고딕 340",
            "윤고딕 500",
            "윤고딕 700",
            "윤고딕720",
            "윤고딕740",
            "윤고딕760"
        ],
        "YoonDesign",
        CommercialProprietary,
        CommercialFoundry,
        "YoonDesign Commercial License",
        false,
        false,
        None
    ),
    lic_entry!(
        "윤명조",
        [
            "YoonMyungjo",
            "윤명조 100",
            "윤명조 300",
            "윤명조 310",
            "윤명조 320",
            "윤명조 500",
            "윤명조 700",
            "윤명조720"
        ],
        "YoonDesign",
        CommercialProprietary,
        CommercialFoundry,
        "YoonDesign Commercial License",
        false,
        false,
        None
    ),
    lic_entry!(
        "윤체",
        ["YoonChe", "윤소호", "윤바른바탕", "윤디스플레이"],
        "YoonDesign",
        CommercialProprietary,
        CommercialFoundry,
        "YoonDesign Commercial License",
        false,
        false,
        None
    ),
    lic_entry!(
        "HY견고딕",
        ["HYGothic-Extra", "한양견고딕"],
        "Hanyang Information",
        CommercialProprietary,
        CommercialFoundry,
        "Hanyang Commercial Font License",
        false,
        false,
        None
    ),
    lic_entry!(
        "HY견명조",
        ["HYMyeongJo-Extra", "한양견명조"],
        "Hanyang Information",
        CommercialProprietary,
        CommercialFoundry,
        "Hanyang Commercial Font License",
        false,
        false,
        None
    ),
    lic_entry!(
        "HY중고딕",
        ["HYGothic-Medium", "한양중고딕"],
        "Hanyang Information",
        CommercialProprietary,
        CommercialFoundry,
        "Hanyang Commercial Font License",
        false,
        false,
        None
    ),
    lic_entry!(
        "HY신명조",
        ["HYSinMyeongJo-Medium", "한양신명조"],
        "Hanyang Information",
        CommercialProprietary,
        CommercialFoundry,
        "Hanyang Commercial Font License",
        false,
        false,
        None
    ),
    lic_entry!(
        "HY헤드라인M",
        ["HYHeadLine-Medium", "HY헤드라인", "HY헤드라인B"],
        "Hanyang Information",
        CommercialProprietary,
        CommercialFoundry,
        "Hanyang Commercial Font License",
        false,
        false,
        None
    ),
    lic_entry!(
        "HY태고딕",
        ["HYTaeGothic", "한양태고딕"],
        "Hanyang Information",
        CommercialProprietary,
        CommercialFoundry,
        "Hanyang Commercial Font License",
        false,
        false,
        None
    ),
    lic_entry!(
        "HY그래픽",
        ["HYGraphic-Medium", "HY그래픽M"],
        "Hanyang Information",
        CommercialProprietary,
        CommercialFoundry,
        "Hanyang Commercial Font License",
        false,
        false,
        None
    ),
    lic_entry!(
        "HY목각파임",
        ["HYMokGak", "HY목각파임B"],
        "Hanyang Information",
        CommercialProprietary,
        CommercialFoundry,
        "Hanyang Commercial Font License",
        false,
        false,
        None
    ),
    lic_entry!(
        "HY나무",
        ["HYNamu", "HY나무M", "HY나무B", "HY나무L"],
        "Hanyang Information",
        CommercialProprietary,
        CommercialFoundry,
        "Hanyang Commercial Font License",
        false,
        false,
        None
    ),
    lic_entry!(
        "HY울릉도",
        ["HYUlleungdo", "HY울릉도M", "HY울릉도B"],
        "Hanyang Information",
        CommercialProprietary,
        CommercialFoundry,
        "Hanyang Commercial Font License",
        false,
        false,
        None
    ),
    lic_entry!(
        "HY엽서",
        ["HYPost-Medium", "HY엽서M", "HY엽서L"],
        "Hanyang Information",
        CommercialProprietary,
        CommercialFoundry,
        "Hanyang Commercial Font License",
        false,
        false,
        None
    ),
    lic_entry!(
        "HY궁서",
        ["HYGungSo-Bold", "HY궁서B"],
        "Hanyang Information",
        CommercialProprietary,
        CommercialFoundry,
        "Hanyang Commercial Font License",
        false,
        false,
        None
    ),
    lic_entry!(
        "산돌고딕",
        [
            "Sandoll Gothic",
            "Sandoll고딕",
            "산돌고딕Neo1",
            "산돌고딕Neo2",
            "산돌고딕Neo3",
            "Sandoll GothicNeo1",
            "SD고딕",
            "산돌네오"
        ],
        "Sandoll",
        CommercialProprietary,
        CommercialFoundry,
        "Sandoll Commercial Font License",
        false,
        false,
        None
    ),
    lic_entry!(
        "산돌명조",
        ["Sandoll Myungjo", "산돌명조Neo1", "SD명조", "산돌 정체"],
        "Sandoll",
        CommercialProprietary,
        CommercialFoundry,
        "Sandoll Commercial Font License",
        false,
        false,
        None
    ),
    lic_entry!(
        "휴먼명조",
        ["Human Myeongjo", "HumanMyeongjo", "휴먼신명조"],
        "Human Computer / Hancom",
        CommercialProprietary,
        CommercialFoundry,
        "Hancom Bundled Commercial License",
        false,
        false,
        None
    ),
    lic_entry!(
        "휴먼고딕",
        ["Human Gothic", "HumanGothic", "휴먼중고딕", "휴먼견고딕"],
        "Human Computer / Hancom",
        CommercialProprietary,
        CommercialFoundry,
        "Hancom Bundled Commercial License",
        false,
        false,
        None
    ),
    lic_entry!(
        "휴먼엑스포",
        [
            "Human Expo",
            "휴먼둥근헤드라인",
            "휴먼옛체",
            "휴먼매직체",
            "휴먼편지체",
            "휴먼아미체",
            "휴먼모음T"
        ],
        "Human Computer / Hancom",
        CommercialProprietary,
        CommercialFoundry,
        "Hancom Bundled Commercial License",
        false,
        false,
        None
    ),
    lic_entry!(
        "신명조",
        [
            "SinMyeongjo",
            "신명 세명조",
            "신명 태명조",
            "신명 신명조",
            "신명 견명조",
            "신명 중고딕",
            "신명 태고딕",
            "신명 순명조"
        ],
        "Sinmyung / Hancom",
        CommercialProprietary,
        CommercialFoundry,
        "Hancom Bundled Commercial License",
        false,
        false,
        None
    ),
    lic_entry!(
        "Rix고딕",
        [
            "RixGothic",
            "릭스고딕",
            "Rix명조",
            "아시아고딕",
            "AsiaGothic",
            "a고딕",
            "a명조"
        ],
        "Fontrix / Asiafont",
        CommercialProprietary,
        CommercialFoundry,
        "Commercial Korean Foundry License",
        false,
        false,
        None
    ),
    lic_entry!(
        "Helvetica",
        [
            "Helvetica Neue",
            "HelveticaNeue",
            "Futura",
            "Garamond",
            "Minion Pro",
            "Myriad Pro",
            "Frutiger",
            "Univers",
            "Avenir",
            "Kozuka Gothic",
            "Kozuka Mincho"
        ],
        "Monotype / Adobe",
        CommercialProprietary,
        CommercialFoundry,
        "Commercial Latin/Adobe Foundry License",
        false,
        false,
        Some("Liberation Sans")
    ),
];

/// Classification result for a single font name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FontLicenseClassification {
    pub requested_name: String,
    pub matched_canonical: Option<String>,
    pub foundry: String,
    pub tier: FontLicenseTier,
    pub license_kind: FontLicenseKind,
    pub license_name: String,
    pub embeddable_in_pdf_web: bool,
    pub commercial_redistribution_ok: bool,
}

/// Metric-compatible open-license replacement recommendation powered by `panose_match`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OpenFontRecommendation {
    pub original_font: String,
    pub recommended_open_font: String,
    pub css_fallback: String,
    pub width_compensation_ratio: f64,
    pub cjk_width_ratio: f64,
    pub latin_width_ratio: f64,
    pub panose_distance: f64,
    pub match_strategy: MatchStrategy,
}

/// Per-font audit item inside [`FontLicenseAuditReport`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FontAuditRecord {
    pub font_id: u16,
    pub font_name: String,
    pub is_used_in_body: bool,
    pub is_embedded: bool,
    pub classification: FontLicenseClassification,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replacement: Option<OpenFontRecommendation>,
}

/// Full document font-license & redistribution compliance audit report.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FontLicenseAuditReport {
    /// `true` when zero active/used fonts are commercial proprietary or OS-restricted.
    pub redistribution_safe: bool,
    pub total_fonts: usize,
    pub open_source_count: usize,
    pub free_redistributable_count: usize,
    pub os_restricted_count: usize,
    pub commercial_count: usize,
    pub unknown_count: usize,
    pub records: Vec<FontAuditRecord>,
    pub findings: Vec<ValidationFinding>,
}

impl FontLicenseAuditReport {
    pub fn has_rule(&self, rule_id: &str) -> bool {
        self.findings.iter().any(|f| f.rule_id == rule_id)
    }
}

fn compact_key(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_whitespace() && *c != '-' && *c != '_')
        .flat_map(char::to_lowercase)
        .collect()
}

fn strip_weight_style_tokens(name: &str) -> String {
    const SUFFIXES: &[&str] = &[
        "extralight",
        "ultralight",
        "semibold",
        "demibold",
        "extrabold",
        "ultrabold",
        "regular",
        "medium",
        "bold",
        "light",
        "thin",
        "black",
        "heavy",
        "italic",
        "oblique",
        "normal",
        "variable",
        "std",
        "pro",
        "otf",
        "ttf",
    ];

    let mut tokens: Vec<&str> = name
        .split(|c: char| c.is_whitespace() || c == '-' || c == '_')
        .filter(|t| !t.is_empty())
        .collect();

    while let Some(&last) = tokens.last() {
        let low = last.to_lowercase();
        let is_num_weight = (low.len() == 3 && low.bytes().all(|b| b.is_ascii_digit()))
            || low == "m"
            || low == "b"
            || low == "l"
            || low == "r";
        if SUFFIXES.contains(&low.as_str()) || (tokens.len() > 1 && is_num_weight) {
            tokens.pop();
        } else {
            break;
        }
    }
    tokens.join(" ")
}

fn lookup_catalog_entry(font_name: &str) -> Option<&'static FontLicenseEntry> {
    let trimmed = font_name.trim();
    if trimmed.is_empty() {
        return None;
    }
    let key = compact_key(trimmed);

    // Pass 1: exact canonical or alias match (case/space/hyphen insensitive).
    for entry in FONT_LICENSE_CATALOG {
        if compact_key(entry.canonical_name) == key {
            return Some(entry);
        }
        for &alias in entry.aliases {
            if compact_key(alias) == key {
                return Some(entry);
            }
        }
    }

    // Pass 2: strip common weight/style suffixes (e.g. "Noto Sans KR Bold", "윤고딕 320", "Pretendard SemiBold").
    let stripped = strip_weight_style_tokens(trimmed);
    let stripped_key = compact_key(&stripped);
    if !stripped_key.is_empty() && stripped_key != key {
        for entry in FONT_LICENSE_CATALOG {
            if compact_key(entry.canonical_name) == stripped_key {
                return Some(entry);
            }
            for &alias in entry.aliases {
                if compact_key(alias) == stripped_key {
                    return Some(entry);
                }
            }
        }
    }

    // Pass 3: prefix match for numbered foundry variants (e.g. "윤고딕740", "산돌고딕Neo4", "HY견고딕Bold", "AppleSDGothicNeo-SemiBold").
    let mut best_prefix: Option<(usize, &'static FontLicenseEntry)> = None;
    for entry in FONT_LICENSE_CATALOG {
        let ck = compact_key(entry.canonical_name);
        if ck.chars().count() >= 3 && key.starts_with(&ck) {
            let len = ck.chars().count();
            if best_prefix.is_none_or(|(best_len, _)| len > best_len) {
                best_prefix = Some((len, entry));
            }
        }
        for &alias in entry.aliases {
            let ak = compact_key(alias);
            if ak.chars().count() >= 4 && key.starts_with(&ak) {
                let len = ak.chars().count();
                if best_prefix.is_none_or(|(best_len, _)| len > best_len) {
                    best_prefix = Some((len, entry));
                }
            }
        }
    }
    if let Some((_, entry)) = best_prefix {
        return Some(entry);
    }

    // Pass 4: foundry prefix heuristics for other HY / 윤 / 산돌 / 나눔 / Noto families.
    let lower = trimmed.to_lowercase();
    if lower.starts_with("나눔") || lower.starts_with("nanum") {
        return lookup_catalog_entry("나눔고딕");
    }
    if lower.starts_with("noto serif") || lower.starts_with("본명조") {
        return lookup_catalog_entry("본명조");
    }
    if lower.starts_with("noto sans") || lower.starts_with("본고딕") {
        return lookup_catalog_entry("본고딕");
    }
    if lower.starts_with("kopub") {
        return lookup_catalog_entry("KoPub바탕");
    }
    if lower.starts_with("함초롬") || lower.starts_with("hcr ") {
        return lookup_catalog_entry("함초롬바탕");
    }
    if lower.starts_with("윤") || lower.starts_with("yoon") {
        return lookup_catalog_entry("윤고딕");
    }
    if lower.starts_with("산돌") || lower.starts_with("sandoll") {
        return lookup_catalog_entry("산돌고딕");
    }
    if lower.starts_with("hy") {
        return lookup_catalog_entry("HY견고딕");
    }
    if lower.starts_with("휴먼") {
        return lookup_catalog_entry("휴먼명조");
    }

    None
}

/// Classifies any Korean, CJK, or Latin font name against the 95+ font license catalog.
pub fn classify_font_license(font_name: &str) -> FontLicenseClassification {
    if let Some(entry) = lookup_catalog_entry(font_name) {
        FontLicenseClassification {
            requested_name: font_name.trim().to_string(),
            matched_canonical: Some(entry.canonical_name.to_string()),
            foundry: entry.foundry.to_string(),
            tier: entry.tier,
            license_kind: entry.license_kind,
            license_name: entry.license_name.to_string(),
            embeddable_in_pdf_web: entry.embeddable_in_pdf_web,
            commercial_redistribution_ok: entry.commercial_redistribution_ok,
        }
    } else {
        FontLicenseClassification {
            requested_name: font_name.trim().to_string(),
            matched_canonical: None,
            foundry: "Unknown".to_string(),
            tier: FontLicenseTier::Unknown,
            license_kind: FontLicenseKind::Unknown,
            license_name: "Unknown / Unverified License".to_string(),
            embeddable_in_pdf_web: false,
            commercial_redistribution_ok: false,
        }
    }
}

/// Recommends a metric-compatible open-license replacement font using
/// [`crate::renderer::font_pro::panose_match::resolve_font_substitution`].
pub fn recommend_open_replacement(
    font_name: &str,
    panose: Option<PanoseInfo>,
) -> OpenFontRecommendation {
    let matcher = PanoseMatcher::with_open_catalog();
    recommend_open_replacement_with_matcher(font_name, panose, &matcher)
}

fn recommend_open_replacement_with_matcher(
    font_name: &str,
    panose: Option<PanoseInfo>,
    matcher: &PanoseMatcher,
) -> OpenFontRecommendation {
    let sub = resolve_font_substitution(font_name, panose, Some(matcher));
    let catalog_twin = lookup_catalog_entry(font_name).and_then(|e| e.explicit_open_twin);
    let recommended_open_font = catalog_twin
        .map(str::to_string)
        .unwrap_or_else(|| sub.open_substitute.clone());

    OpenFontRecommendation {
        original_font: font_name.trim().to_string(),
        recommended_open_font,
        css_fallback: sub.css_fallback,
        width_compensation_ratio: sub.width_compensation_ratio,
        cjk_width_ratio: sub.cjk_width_ratio,
        latin_width_ratio: sub.latin_width_ratio,
        panose_distance: sub.panose_distance,
        match_strategy: sub.strategy,
    }
}

/// Collects all `FontFace` IDs actively referenced by runs in `doc`.
fn collect_used_font_ids(doc: &Document) -> HashSet<u16> {
    let mut used_cs: HashSet<u16> = HashSet::new();
    for sec in &doc.sections {
        for p in &sec.paragraphs {
            collect_para_cs(p, &mut used_cs);
        }
        for hf in &sec.headers {
            for p in &hf.paragraphs {
                collect_para_cs(p, &mut used_cs);
            }
        }
        for hf in &sec.footers {
            for p in &hf.paragraphs {
                collect_para_cs(p, &mut used_cs);
            }
        }
    }

    let mut used_fonts: HashSet<u16> = HashSet::new();
    for cs in &doc.doc_info.char_shapes {
        if used_cs.contains(&cs.id) {
            for &fid in &cs.font_ids {
                used_fonts.insert(fid);
            }
        }
    }
    used_fonts
}

fn collect_para_cs(para: &Paragraph, used_cs: &mut HashSet<u16>) {
    for run in &para.runs {
        if !run.text.is_empty() || run.control.is_some() {
            used_cs.insert(run.char_shape_id);
        }
        match &run.control {
            Some(InlineControl::Table(tbl)) => {
                for row in &tbl.rows {
                    for cell in &row.cells {
                        for p in &cell.paragraphs {
                            collect_para_cs(p, used_cs);
                        }
                    }
                }
            }
            Some(InlineControl::TextBox(tb)) => {
                for p in &tb.paragraphs {
                    collect_para_cs(p, used_cs);
                }
            }
            Some(InlineControl::Shape(sh)) => {
                for p in &sh.paragraphs {
                    collect_para_cs(p, used_cs);
                }
            }
            Some(InlineControl::Footnote(fn_obj)) => {
                for p in &fn_obj.paragraphs {
                    collect_para_cs(p, used_cs);
                }
            }
            _ => {}
        }
    }
}

/// Audits all fonts declared in `doc.doc_info.fonts`, classifying licenses and generating
/// PANOSE-10 metric-compatible open replacements for restricted/commercial fonts.
pub fn audit_document_font_licenses(doc: &Document) -> FontLicenseAuditReport {
    let used_font_ids = collect_used_font_ids(doc);
    let matcher = PanoseMatcher::with_open_catalog();

    let mut records = Vec::with_capacity(doc.doc_info.fonts.len());
    let mut findings = Vec::new();
    let mut open_source_count = 0usize;
    let mut free_redistributable_count = 0usize;
    let mut os_restricted_count = 0usize;
    let mut commercial_count = 0usize;
    let mut unknown_count = 0usize;
    let mut redistribution_safe = true;

    for face in &doc.doc_info.fonts {
        let is_used = used_font_ids.contains(&face.id);
        let classification = classify_font_license(&face.name);

        match classification.tier {
            FontLicenseTier::OpenSource => open_source_count += 1,
            FontLicenseTier::FreeRedistributable => free_redistributable_count += 1,
            FontLicenseTier::OsBundledRestricted => os_restricted_count += 1,
            FontLicenseTier::CommercialProprietary => commercial_count += 1,
            FontLicenseTier::Unknown => unknown_count += 1,
        }

        let replacement = if !classification.tier.is_open_or_free() {
            Some(recommend_open_replacement_with_matcher(
                &face.name,
                face.panose,
                &matcher,
            ))
        } else {
            None
        };

        let loc = format!("docinfo:font={}", face.id);
        match classification.tier {
            FontLicenseTier::CommercialProprietary => {
                if is_used {
                    redistribution_safe = false;
                }
                let hint = replacement.as_ref().map(|rec| {
                    format!(
                        "Replace with open-license '{}' (width compensation ratio {:.3}x)",
                        rec.recommended_open_font, rec.width_compensation_ratio
                    )
                });
                findings.push(ValidationFinding::new(
                    "LIC-001",
                    if is_used {
                        Severity::Error
                    } else {
                        Severity::Warning
                    },
                    &loc,
                    format!(
                        "Commercial proprietary font '{}' ({}; {}) is {}not freely redistributable",
                        face.name,
                        classification.foundry,
                        classification.license_name,
                        if is_used {
                            "actively used and "
                        } else {
                            "declared (unused) and "
                        }
                    ),
                    hint,
                ));
            }
            FontLicenseTier::OsBundledRestricted => {
                if is_used {
                    redistribution_safe = false;
                }
                let hint = replacement.as_ref().map(|rec| {
                    format!(
                        "Substitute with open-license '{}' (width compensation ratio {:.3}x)",
                        rec.recommended_open_font, rec.width_compensation_ratio
                    )
                });
                findings.push(ValidationFinding::new(
                    "LIC-002",
                    Severity::Warning,
                    &loc,
                    format!(
                        "OS-bundled restricted font '{}' ({}) cannot be redistributed/embedded across platforms",
                        face.name, classification.license_name
                    ),
                    hint,
                ));
            }
            FontLicenseTier::Unknown => {
                let hint = replacement.as_ref().map(|rec| {
                    format!(
                        "Verify font license or substitute with open-license '{}' (width ratio {:.3}x)",
                        rec.recommended_open_font, rec.width_compensation_ratio
                    )
                });
                findings.push(ValidationFinding::new(
                    "LIC-003",
                    Severity::Info,
                    &loc,
                    format!(
                        "Unclassified font '{}' requires manual license verification before external distribution",
                        face.name
                    ),
                    hint,
                ));
            }
            FontLicenseTier::OpenSource | FontLicenseTier::FreeRedistributable => {}
        }

        records.push(FontAuditRecord {
            font_id: face.id,
            font_name: face.name.clone(),
            is_used_in_body: is_used,
            is_embedded: face.is_embedded,
            classification,
            replacement,
        });
    }

    FontLicenseAuditReport {
        redistribution_safe,
        total_fonts: doc.doc_info.fonts.len(),
        open_source_count,
        free_redistributable_count,
        os_restricted_count,
        commercial_count,
        unknown_count,
        records,
        findings,
    }
}
