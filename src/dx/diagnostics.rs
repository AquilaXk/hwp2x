//! Actionable, compiler-grade bilingual (EN/KO) diagnostics for `hwp2x`.
//!
//! Provides:
//! - Strongly typed [`DiagnosticCode`] catalog (`HWP2X-E001..E599`, `HWP2X-W001..W199`, `HWP2X-I001..`)
//! - Structured [`HwpDiagnostic`] with [`DiagnosticSpan`], [`RelatedSpan`], bilingual messages & hints
//! - Damerau-Levenshtein + Hangul Jamo similarity [`did_you_mean`] fuzzy suggestions
//! - ANSI terminal pretty-printer (honoring `NO_COLOR`) and versioned JSON serializer
//! - Lossless [`From<&Hwp2xError>`] conversion mapping every engine error cleanly

use crate::document_core::SUPPORTED_HWPCTL_ACTIONS;
use crate::error::Hwp2xError;
use serde::{Deserialize, Serialize};
use std::fmt;

/// Canonical formula function registry used for `did_you_mean` suggestions on `HWP2X-E302`.
pub(crate) const KNOWN_FORMULA_FUNCTIONS: &[&str] = &[
    "ABS",
    "ACOS",
    "AND",
    "ASIN",
    "ATAN",
    "ATAN2",
    "AVERAGE",
    "AVG",
    "CEILING",
    "CHAR",
    "CODE",
    "CONCAT",
    "CONCATENATE",
    "COS",
    "COUNT",
    "COUNTA",
    "COUNTBLANK",
    "COUNTIF",
    "DATE",
    "DAY",
    "EVEN",
    "EXP",
    "FACT",
    "FIND",
    "FLOOR",
    "HOUR",
    "IF",
    "IFERROR",
    "INT",
    "ISBLANK",
    "ISERR",
    "ISERROR",
    "ISLOGICAL",
    "ISNA",
    "ISNUMBER",
    "ISTEXT",
    "LEFT",
    "LEN",
    "LN",
    "LOG",
    "LOG10",
    "LOWER",
    "MAX",
    "MEDIAN",
    "MID",
    "MIN",
    "MINUTE",
    "MOD",
    "MONTH",
    "NOT",
    "NOW",
    "ODD",
    "OR",
    "PI",
    "POWER",
    "PRODUCT",
    "PROPER",
    "RADIANS",
    "REPLACE",
    "REPT",
    "RIGHT",
    "ROUND",
    "ROUNDDOWN",
    "ROUNDUP",
    "SEARCH",
    "SECOND",
    "SIGN",
    "SIN",
    "SQRT",
    "STDEV",
    "SUBSTITUTE",
    "SUM",
    "SUMIF",
    "SUMPRODUCT",
    "TAN",
    "TEXT",
    "TODAY",
    "TRIM",
    "TRUNC",
    "UPPER",
    "VALUE",
    "VAR",
    "YEAR",
];

/// Canonical template filter registry used for `did_you_mean` suggestions on `HWP2X-E403`.
pub(crate) const KNOWN_TEMPLATE_FILTERS: &[&str] = &[
    "comma", "currency", "date", "default", "fixed", "join", "len", "length", "lower", "number",
    "pad_left", "percent", "trim", "upper",
];

/// Common `hwp2x` CLI flags used for `did_you_mean` suggestions.
pub(crate) const KNOWN_CLI_FLAGS: &[&str] = &[
    "--allow-lossy",
    "--dpi",
    "--explain",
    "--explain-analyze",
    "--format",
    "--help",
    "--json",
    "--locale",
    "--no-color",
    "--output",
    "--pages",
    "--password",
    "--profile",
    "--strict",
    "--text-as-paths",
    "--vars",
    "--version",
];

/// Severity level of an [`HwpDiagnostic`].
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DiagnosticSeverity {
    Error,
    Warning,
    Info,
}

impl DiagnosticSeverity {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warning => "warning",
            Self::Info => "info",
        }
    }

    pub const fn as_ko(self) -> &'static str {
        match self {
            Self::Error => "오류",
            Self::Warning => "경고",
            Self::Info => "정보",
        }
    }
}

impl fmt::Display for DiagnosticSeverity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Output language for rendered diagnostics.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DiagnosticLocale {
    #[default]
    En,
    Ko,
}

/// Canonical diagnostic code (`HWP2X-E001..E599`, `HWP2X-W001..W199`, `HWP2X-I001..`).
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DiagnosticCode {
    // Container, I/O & Crypto (E001..E099)
    IoError,
    InvalidFormat,
    CorruptCfb,
    CorruptZip,
    PasswordRequired,
    WrongPassword,
    UnsupportedEncryption,
    ResourceLimitExceeded,
    ZipSlipRejected,
    UnsupportedFeature,
    JsonError,

    // Binary/XML Parse & IR (E100..E199)
    TruncatedRecord,
    MalformedXml,
    InvalidEncoding,
    DanglingReference,
    UnbalancedField,

    // Editor, Commands & Addressing (E200..E299)
    OutOfBounds,
    InvalidCellPath,
    UnknownHwpCtlAction,
    InvalidParameterType,
    InvalidCellMerge,
    CommandError,

    // Formulas & Query Engine (E300..E399)
    FormulaSyntax,
    UnknownFormulaFunction,
    FormulaCycle,
    InvalidCellRef,
    QueryError,

    // Template Engine & doclang (E400..E499)
    MissingTemplateVar,
    UnclosedTemplateBlock,
    UnknownTemplateFilter,
    TemplateImageError,
    TemplateSyntaxError,

    // Serializer & Surgical Patching (E500..E599)
    LossySaveBlocked,
    SurgicalPatchMismatch,
    PackageIntegrityError,
    EncryptionWriteError,

    // Warnings (W001..W199)
    FontSubstituted,
    OrphanBinDataPruned,
    SurgicalPatchFallback,
    LossyLowering,
    SecurityFinding,
    UnresolvedTemplateVar,

    // Info (I001..I099)
    InfoNote,
}

impl DiagnosticCode {
    /// Returns the canonical `HWP2X-*` code string.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::IoError => "HWP2X-E001",
            Self::InvalidFormat => "HWP2X-E002",
            Self::CorruptCfb => "HWP2X-E003",
            Self::CorruptZip => "HWP2X-E004",
            Self::PasswordRequired => "HWP2X-E005",
            Self::WrongPassword => "HWP2X-E006",
            Self::UnsupportedEncryption => "HWP2X-E007",
            Self::ResourceLimitExceeded => "HWP2X-E008",
            Self::ZipSlipRejected => "HWP2X-E009",
            Self::UnsupportedFeature => "HWP2X-E010",
            Self::JsonError => "HWP2X-E011",

            Self::TruncatedRecord => "HWP2X-E101",
            Self::MalformedXml => "HWP2X-E102",
            Self::InvalidEncoding => "HWP2X-E103",
            Self::DanglingReference => "HWP2X-E104",
            Self::UnbalancedField => "HWP2X-E105",

            Self::OutOfBounds => "HWP2X-E201",
            Self::InvalidCellPath => "HWP2X-E202",
            Self::UnknownHwpCtlAction => "HWP2X-E203",
            Self::InvalidParameterType => "HWP2X-E204",
            Self::InvalidCellMerge => "HWP2X-E205",
            Self::CommandError => "HWP2X-E206",

            Self::FormulaSyntax => "HWP2X-E301",
            Self::UnknownFormulaFunction => "HWP2X-E302",
            Self::FormulaCycle => "HWP2X-E303",
            Self::InvalidCellRef => "HWP2X-E304",
            Self::QueryError => "HWP2X-E305",

            Self::MissingTemplateVar => "HWP2X-E401",
            Self::UnclosedTemplateBlock => "HWP2X-E402",
            Self::UnknownTemplateFilter => "HWP2X-E403",
            Self::TemplateImageError => "HWP2X-E404",
            Self::TemplateSyntaxError => "HWP2X-E405",

            Self::LossySaveBlocked => "HWP2X-E501",
            Self::SurgicalPatchMismatch => "HWP2X-E502",
            Self::PackageIntegrityError => "HWP2X-E503",
            Self::EncryptionWriteError => "HWP2X-E504",

            Self::FontSubstituted => "HWP2X-W001",
            Self::OrphanBinDataPruned => "HWP2X-W002",
            Self::SurgicalPatchFallback => "HWP2X-W003",
            Self::LossyLowering => "HWP2X-W004",
            Self::SecurityFinding => "HWP2X-W005",
            Self::UnresolvedTemplateVar => "HWP2X-W006",

            Self::InfoNote => "HWP2X-I001",
        }
    }

    /// Parses a canonical `HWP2X-*` string back into a [`DiagnosticCode`].
    pub fn from_code_str(code: &str) -> Option<Self> {
        match code {
            "HWP2X-E001" => Some(Self::IoError),
            "HWP2X-E002" => Some(Self::InvalidFormat),
            "HWP2X-E003" => Some(Self::CorruptCfb),
            "HWP2X-E004" => Some(Self::CorruptZip),
            "HWP2X-E005" => Some(Self::PasswordRequired),
            "HWP2X-E006" => Some(Self::WrongPassword),
            "HWP2X-E007" => Some(Self::UnsupportedEncryption),
            "HWP2X-E008" => Some(Self::ResourceLimitExceeded),
            "HWP2X-E009" => Some(Self::ZipSlipRejected),
            "HWP2X-E010" => Some(Self::UnsupportedFeature),
            "HWP2X-E011" => Some(Self::JsonError),
            "HWP2X-E101" => Some(Self::TruncatedRecord),
            "HWP2X-E102" => Some(Self::MalformedXml),
            "HWP2X-E103" => Some(Self::InvalidEncoding),
            "HWP2X-E104" => Some(Self::DanglingReference),
            "HWP2X-E105" => Some(Self::UnbalancedField),
            "HWP2X-E201" => Some(Self::OutOfBounds),
            "HWP2X-E202" => Some(Self::InvalidCellPath),
            "HWP2X-E203" => Some(Self::UnknownHwpCtlAction),
            "HWP2X-E204" => Some(Self::InvalidParameterType),
            "HWP2X-E205" => Some(Self::InvalidCellMerge),
            "HWP2X-E206" => Some(Self::CommandError),
            "HWP2X-E301" => Some(Self::FormulaSyntax),
            "HWP2X-E302" => Some(Self::UnknownFormulaFunction),
            "HWP2X-E303" => Some(Self::FormulaCycle),
            "HWP2X-E304" => Some(Self::InvalidCellRef),
            "HWP2X-E305" => Some(Self::QueryError),
            "HWP2X-E401" => Some(Self::MissingTemplateVar),
            "HWP2X-E402" => Some(Self::UnclosedTemplateBlock),
            "HWP2X-E403" => Some(Self::UnknownTemplateFilter),
            "HWP2X-E404" => Some(Self::TemplateImageError),
            "HWP2X-E405" => Some(Self::TemplateSyntaxError),
            "HWP2X-E501" => Some(Self::LossySaveBlocked),
            "HWP2X-E502" => Some(Self::SurgicalPatchMismatch),
            "HWP2X-E503" => Some(Self::PackageIntegrityError),
            "HWP2X-E504" => Some(Self::EncryptionWriteError),
            "HWP2X-W001" => Some(Self::FontSubstituted),
            "HWP2X-W002" => Some(Self::OrphanBinDataPruned),
            "HWP2X-W003" => Some(Self::SurgicalPatchFallback),
            "HWP2X-W004" => Some(Self::LossyLowering),
            "HWP2X-W005" => Some(Self::SecurityFinding),
            "HWP2X-W006" => Some(Self::UnresolvedTemplateVar),
            "HWP2X-I001" => Some(Self::InfoNote),
            _ => None,
        }
    }

    /// Default severity associated with this diagnostic code.
    pub const fn default_severity(self) -> DiagnosticSeverity {
        match self {
            Self::FontSubstituted
            | Self::OrphanBinDataPruned
            | Self::SurgicalPatchFallback
            | Self::LossyLowering
            | Self::SecurityFinding
            | Self::UnresolvedTemplateVar => DiagnosticSeverity::Warning,
            Self::InfoNote => DiagnosticSeverity::Info,
            _ => DiagnosticSeverity::Error,
        }
    }

    /// Canonical bilingual `(en, ko)` default messages for this diagnostic code.
    pub const fn default_messages(self) -> (&'static str, &'static str) {
        match self {
            Self::IoError => (
                "File or I/O operation failed",
                "파일 입출력(I/O) 작업에 실패했습니다",
            ),
            Self::InvalidFormat => (
                "Unrecognized or invalid document format",
                "지원하지 않거나 손상된 문서 형식입니다",
            ),
            Self::CorruptCfb => (
                "Corrupt OLE2/CFB compound file container",
                "OLE2/CFB 복합 파일 컨테이너가 손상되었습니다",
            ),
            Self::CorruptZip => (
                "Corrupt ZIP archive or invalid HWPX mimetype",
                "ZIP 아카이브가 손상되었거나 HWPX mimetype이 올바르지 않습니다",
            ),
            Self::PasswordRequired => {
                ("Document is password-protected", "암호로 보호된 문서입니다")
            }
            Self::WrongPassword => (
                "Incorrect document decryption password",
                "문서 복호화 암호가 일치하지 않습니다",
            ),
            Self::UnsupportedEncryption => (
                "Unsupported DRM or certificate-based encryption",
                "지원하지 않는 DRM 또는 인증서 기반 암호화입니다",
            ),
            Self::ResourceLimitExceeded => (
                "Resource or decompression budget exceeded",
                "허용된 리소스 또는 압축 해제 한도를 초과했습니다",
            ),
            Self::ZipSlipRejected => (
                "Unsafe archive path traversal (zip-slip) rejected",
                "안전하지 않은 아카이브 경로 순회(zip-slip)가 차단되었습니다",
            ),
            Self::UnsupportedFeature => (
                "Unsupported document feature or structure",
                "아직 지원하지 않는 문서 기능 또는 구조입니다",
            ),
            Self::JsonError => (
                "JSON serialization or deserialization failed",
                "JSON 직렬화 또는 역직렬화에 실패했습니다",
            ),
            Self::TruncatedRecord => (
                "Truncated HWP 5.0 binary record header or payload",
                "HWP 5.0 바이너리 레코드 헤더 또는 페이로드가 잘렸습니다",
            ),
            Self::MalformedXml => (
                "Malformed XML syntax in HWPX or HML payload",
                "HWPX 또는 HML XML 구문이 올바르지 않습니다",
            ),
            Self::InvalidEncoding => (
                "Invalid UTF-8, UTF-16, or Johab text encoding",
                "올바르지 않은 UTF-8, UTF-16 또는 조합형 인코딩입니다",
            ),
            Self::DanglingReference => (
                "Dangling style, font, or BinData ID reference",
                "존재하지 않는 스타일, 글꼴 또는 BinData ID를 참조하고 있습니다",
            ),
            Self::UnbalancedField => (
                "Unbalanced FieldBegin / FieldEnd markers",
                "필드 시작(FieldBegin)과 끝(FieldEnd) 마커의 짝이 맞지 않습니다",
            ),
            Self::OutOfBounds => (
                "Section, paragraph, or character offset out of bounds",
                "구역(Section), 문단(Paragraph) 또는 문자 오프셋이 범위를 벗어났습니다",
            ),
            Self::InvalidCellPath => (
                "Invalid table cell coordinates or covered merged-cell target",
                "잘못된 표 셀 좌표이거나 병합되어 가려진 셀을 가리키고 있습니다",
            ),
            Self::UnknownHwpCtlAction => (
                "Unknown hwpctl action name",
                "알 수 없는 hwpctl 액션 이름입니다",
            ),
            Self::InvalidParameterType => (
                "Invalid ParameterSet value type",
                "ParameterSet 매개변수 타입이 올바르지 않습니다",
            ),
            Self::InvalidCellMerge => (
                "Cannot merge non-rectangular or protected table cells",
                "직사각형이 아니거나 보호된 표 셀은 병합할 수 없습니다",
            ),
            Self::CommandError => (
                "Document edit command execution failed",
                "문서 편집 명령 실행에 실패했습니다",
            ),
            Self::FormulaSyntax => (
                "Table formula syntax error",
                "표 수식 구문 오류가 발생했습니다",
            ),
            Self::UnknownFormulaFunction => (
                "Unknown table formula function",
                "알 수 없는 표 수식 함수입니다",
            ),
            Self::FormulaCycle => (
                "Circular dependency detected in table formulas (#CYCLE!)",
                "표 수식에서 순환 참조가 감지되었습니다 (#CYCLE!)",
            ),
            Self::InvalidCellRef => (
                "Invalid table cell reference (#REF!)",
                "올바르지 않은 표 셀 참조입니다 (#REF!)",
            ),
            Self::QueryError => (
                "Query or regular expression error",
                "검색 쿼리 또는 정규표현식 오류입니다",
            ),
            Self::MissingTemplateVar => (
                "Missing required template variable",
                "필수 템플릿 변수가 컨텍스트에 존재하지 않습니다",
            ),
            Self::UnclosedTemplateBlock => (
                "Unclosed template block directive ({{#if}} / {{#each}})",
                "닫히지 않은 템플릿 블록 지시문({{#if}} / {{#each}})입니다",
            ),
            Self::UnknownTemplateFilter => (
                "Unknown template pipe filter",
                "알 수 없는 템플릿 파이프 필터입니다",
            ),
            Self::TemplateImageError => (
                "Template image slot binding failed",
                "템플릿 이미지 슬롯 바인딩에 실패했습니다",
            ),
            Self::TemplateSyntaxError => (
                "Template or doclang syntax error",
                "템플릿 또는 doclang 구문 오류입니다",
            ),
            Self::LossySaveBlocked => (
                "Loss-safe save blocked due to unsupported target format elements",
                "대상 형식이 지원하지 않는 요소로 인해 무손실 저장이 차단되었습니다",
            ),
            Self::SurgicalPatchMismatch => (
                "Surgical patch base container mismatch or corrupted seal",
                "부분 패치(Surgical Patch) 원본 컨테이너가 일치하지 않거나 봉인이 손상되었습니다",
            ),
            Self::PackageIntegrityError => (
                "Output package integrity verification failed",
                "출력 패키지 무결성 검증에 실패했습니다",
            ),
            Self::EncryptionWriteError => (
                "Failed to encrypt output document",
                "출력 문서 암호화에 실패했습니다",
            ),
            Self::FontSubstituted => (
                "Missing font family substituted with fallback font",
                "누락된 글꼴이 대체 글꼴로 치환되었습니다",
            ),
            Self::OrphanBinDataPruned => (
                "Unreferenced orphan BinData asset pruned",
                "참조되지 않는 고아 BinData 리소스가 정리되었습니다",
            ),
            Self::SurgicalPatchFallback => (
                "Surgical patch fell back to full re-encode for mutated stream",
                "변경된 스트림에 대해 부분 패치 대신 전체 재인코딩으로 전환되었습니다",
            ),
            Self::LossyLowering => (
                "Cross-format lossy lowering recorded",
                "형식 간 변환 과정에서 손실 하향 변환(lowering)이 기록되었습니다",
            ),
            Self::SecurityFinding => (
                "Potential security or privacy finding detected",
                "잠재적인 보안 또는 개인정보(PII) 항목이 감지되었습니다",
            ),
            Self::UnresolvedTemplateVar => (
                "Template placeholder was not resolved in lenient mode",
                "완화(lenient) 모드에서 템플릿 치환 변수를 찾지 못했습니다",
            ),
            Self::InfoNote => ("Diagnostic note", "진단 참고 사항"),
        }
    }

    /// Canonical bilingual `(en, ko)` remediation hints.
    pub const fn default_hints(self) -> (&'static str, &'static str) {
        match self {
            Self::IoError => (
                "Verify that the file path exists and has read/write permissions.",
                "파일 경로가 존재하고 읽기/쓰기 권한이 있는지 확인하세요.",
            ),
            Self::InvalidFormat => (
                "Confirm the input is a valid HWP 5.0, HWP 3.x, HWPX, HML, or PDF file.",
                "입력이 올바른 HWP 5.0, HWP 3.x, HWPX, HML 또는 PDF 파일인지 확인하세요.",
            ),
            Self::CorruptCfb => (
                "Re-save the .hwp file in Hancom Office or inspect streams with `hwp2x inspect`.",
                "한컴오피스에서 .hwp 파일을 다시 저장하거나 `hwp2x inspect`로 스트림을 점검하세요.",
            ),
            Self::CorruptZip => (
                "Ensure the .hwpx archive is a valid, non-corrupted ZIP container with `mimetype`.",
                ".hwpx 파일이 손상되지 않은 ZIP 컨테이너이며 `mimetype` 항목을 포함하는지 확인하세요.",
            ),
            Self::PasswordRequired => (
                "Pass the decryption password via `HwpDoc::open_with_password(path, pwd)` or `--password`.",
                "`HwpDoc::open_with_password(path, pwd)` 또는 `--password` 옵션으로 암호를 전달하세요.",
            ),
            Self::WrongPassword => (
                "Check the password (including case sensitivity and Korean/English IME layout).",
                "암호의 대소문자 및 한/영 입력 상태를 다시 확인하세요.",
            ),
            Self::UnsupportedEncryption => (
                "Decrypt or remove DRM protection in Hancom Office before processing.",
                "처리하기 전에 한컴오피스에서 DRM 또는 인증서 암호화를 해제하세요.",
            ),
            Self::ResourceLimitExceeded => (
                "Check the document for zip bombs or raise parser/render limits if the file is trusted.",
                "문서에 압축 폭탄이 없는지 확인하거나, 신뢰할 수 있는 파일이라면 리소스 한도를 상향하세요.",
            ),
            Self::ZipSlipRejected => (
                "Remove parent-directory (`..`) or absolute paths from the ZIP archive.",
                "ZIP 아카이브 내부의 상위 경로(`..`) 또는 절대 경로 항목을 제거하세요.",
            ),
            Self::UnsupportedFeature => (
                "Inspect unsupported elements via `doc.inspect()` or `hwp2x info`.",
                "`doc.inspect()` 또는 `hwp2x info`로 미지원 요소를 확인하세요.",
            ),
            Self::JsonError => (
                "Validate the JSON syntax and ensure field types match the schema.",
                "JSON 구문과 필드 타입이 스키마와 일치하는지 확인하세요.",
            ),
            Self::TruncatedRecord => (
                "The HWP 5.0 binary stream ended unexpectedly; verify the file was not truncated during transfer.",
                "HWP 5.0 바이너리 스트림이 예상보다 일찍 끝났습니다. 전송 중 파일이 잘리지 않았는지 확인하세요.",
            ),
            Self::MalformedXml => (
                "Inspect the XML payload for unclosed tags, unescaped `&`/`<`, or invalid UTF-8.",
                "닫히지 않은 태그, 이스케이프되지 않은 `&`/`<` 문자 또는 잘못된 UTF-8 시퀀스를 확인하세요.",
            ),
            Self::InvalidEncoding => (
                "Verify the source stream encoding is valid UTF-8, UTF-16LE, or KSSM Johab.",
                "원본 스트림이 올바른 UTF-8, UTF-16LE 또는 조합형 인코딩인지 확인하세요.",
            ),
            Self::DanglingReference => (
                "Run `doc.validate(&ValidationProfile::default_structural())` to list broken IDs.",
                "`doc.validate(&ValidationProfile::default_structural())`로 깨진 ID 참조를 확인하세요.",
            ),
            Self::UnbalancedField => (
                "Ensure every FieldBegin control has a matching FieldEnd control in the same paragraph.",
                "모든 FieldBegin 컨트롤에 대응하는 FieldEnd 컨트롤이 같은 문단에 있는지 확인하세요.",
            ),
            Self::OutOfBounds => (
                "Check section, paragraph, and table bounds via `doc.info()` before indexing.",
                "인덱싱 전에 `doc.info()`로 구역, 문단 및 표 크기를 확인하세요.",
            ),
            Self::InvalidCellPath => (
                "Target the top-left anchor `(row, col)` of merged cells rather than covered shadow slots.",
                "병합된 셀의 가려진 슬롯 대신 좌상단 앵커 `(row, col)` 좌표를 지정하세요.",
            ),
            Self::UnknownHwpCtlAction => (
                "Check `SUPPORTED_HWPCTL_ACTIONS` or run `hwp2x capabilities` for valid action names.",
                "`SUPPORTED_HWPCTL_ACTIONS` 또는 `hwp2x capabilities`에서 유효한 액션 이름을 확인하세요.",
            ),
            Self::InvalidParameterType => (
                "Match parameter value types (`Int`, `Float`, `Bool`, `Str`) to the target action schema.",
                "대상 액션이 요구하는 매개변수 타입(`Int`, `Float`, `Bool`, `Str`)에 맞게 전달하세요.",
            ),
            Self::InvalidCellMerge => (
                "Select a valid contiguous rectangular cell range before merging.",
                "병합하기 전에 유효한 연속 직사각형 셀 범위를 선택하세요.",
            ),
            Self::CommandError => (
                "Verify command arguments and active document state.",
                "명령 인수와 현재 문서 상태를 확인하세요.",
            ),
            Self::FormulaSyntax => (
                "Check formula syntax such as `=SUM(ABOVE)`, `=AVERAGE(B2:B5)`, or `=B2*C2`.",
                "`=SUM(ABOVE)`, `=AVERAGE(B2:B5)`, `=B2*C2`와 같은 수식 구문을 확인하세요.",
            ),
            Self::UnknownFormulaFunction => (
                "Use a supported spreadsheet/Hancom function name (case-insensitive).",
                "지원되는 스프레드시트/한글 수식 함수 이름을 사용하세요(대소문자 무시).",
            ),
            Self::FormulaCycle => (
                "Break the circular reference chain so formula cells form an acyclic DAG.",
                "수식 셀들이 순환하지 않는 비순환 그래프(DAG)가 되도록 참조 고리를 끊으세요.",
            ),
            Self::InvalidCellRef => (
                "Check column letters and 1-based row numbers against the table dimensions.",
                "열 문자와 1-기반 행 번호가 표 크기 안에 있는지 확인하세요.",
            ),
            Self::QueryError => (
                "Simplify the regular expression or verify query predicates.",
                "정규표현식을 단순화하거나 검색 조건식을 확인하세요.",
            ),
            Self::MissingTemplateVar => (
                "Supply the key in `TemplateContext`, add a `| default:\"fallback\"` filter, or disable `strict_mode`.",
                "`TemplateContext`에 키를 추가하거나 `| default:\"기본값\"` 필터를 사용하거나 `strict_mode`를 비활성화하세요.",
            ),
            Self::UnclosedTemplateBlock => (
                "Add the matching closing tag (`{{/if}}`, `{{/unless}}`, or `{{/each}}`).",
                "짝이 맞는 닫는 태그(`{{/if}}`, `{{/unless}}`, `{{/each}}`)를 추가하세요.",
            ),
            Self::UnknownTemplateFilter => (
                "Use a built-in filter such as `comma`, `fixed:2`, `upper`, `lower`, `default:\"N/A\"`, or `currency:\"₩\"`.",
                "`comma`, `fixed:2`, `upper`, `lower`, `default:\"N/A\"`, `currency:\"₩\"` 같은 내장 필터를 사용하세요.",
            ),
            Self::TemplateImageError => (
                "Provide valid PNG/JPEG/GIF/BMP bytes via `TemplateValue::Image` in `TemplateContext`.",
                "`TemplateContext`에 유효한 PNG/JPEG/GIF/BMP 바이트를 `TemplateValue::Image`로 전달하세요.",
            ),
            Self::TemplateSyntaxError => (
                "Verify balanced `{{ ... }}` delimiters and valid directive syntax.",
                "`{{ ... }}` 구분자의 짝과 지시문 구문이 올바른지 확인하세요.",
            ),
            Self::LossySaveBlocked => (
                "Pass `allow_lossy: true` / `--allow-lossy`, or save as `.hwp`/`.hwpx` for full fidelity.",
                "`allow_lossy: true` / `--allow-lossy`를 지정하거나 완전 보존을 위해 `.hwp`/`.hwpx`로 저장하세요.",
            ),
            Self::SurgicalPatchMismatch => (
                "Save using full re-encode mode or re-open from the original container bytes.",
                "전체 재인코딩 모드로 저장하거나 원본 컨테이너 바이트에서 다시 여세요.",
            ),
            Self::PackageIntegrityError => (
                "Re-validate `BinData` references and `content.hpf` manifest entries.",
                "`BinData` 참조와 `content.hpf` 매니페스트 항목을 다시 점검하세요.",
            ),
            Self::EncryptionWriteError => (
                "Ensure a non-empty password is provided and try saving again.",
                "비어 있지 않은 암호를 지정하고 다시 저장해 보세요.",
            ),
            Self::FontSubstituted => (
                "Install the referenced font family locally or embed a fallback font for exact layout.",
                "정확한 레이아웃을 위해 해당 글꼴을 설치하거나 대체 글꼴을 지정하세요.",
            ),
            Self::OrphanBinDataPruned => (
                "No action required; unused binary payloads were removed cleanly.",
                "별도 조치가 필요하지 않습니다. 사용되지 않는 바이너리 리소스가 정리되었습니다.",
            ),
            Self::SurgicalPatchFallback => (
                "Structural edits triggered a clean full re-encode for the affected stream.",
                "구조적 변경으로 인해 해당 스트림이 안전하게 전체 재인코딩되었습니다.",
            ),
            Self::LossyLowering => (
                "Review the content loss report if strict cross-format fidelity is required.",
                "엄격한 형식 호환성이 필요하다면 손실 보고서를 확인하세요.",
            ),
            Self::SecurityFinding => (
                "Inspect findings via `doc.scan_threats()` and run `doc.sanitize()` or `doc.redact_pii()`.",
                "`doc.scan_threats()`로 상세 항목을 확인하고 `doc.sanitize()` 또는 `doc.redact_pii()`를 실행하세요.",
            ),
            Self::UnresolvedTemplateVar => (
                "Provide the variable in `TemplateContext` or enable `strict_mode` to fail fast.",
                "`TemplateContext`에 변수를 전달하거나 빠른 실패를 원하면 `strict_mode`를 켜세요.",
            ),
            Self::InfoNote => ("", ""),
        }
    }
}

impl fmt::Display for DiagnosticCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Serialize for DiagnosticCode {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for DiagnosticCode {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let s = String::deserialize(deserializer)?;
        Self::from_code_str(&s)
            .ok_or_else(|| serde::de::Error::custom(format!("unknown diagnostic code: {s}")))
    }
}

/// Source location span attached to an [`HwpDiagnostic`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticSpan {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream_or_entry: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub xml_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub byte_offset: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub col: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub section: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub paragraph: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cell_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snippet: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub underline_start: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub underline_len: Option<usize>,
}

/// Internal alias for [`DiagnosticSpan`].
#[allow(dead_code)]
pub(crate) type SourceSpan = DiagnosticSpan;

impl DiagnosticSpan {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_file(mut self, file: impl Into<String>) -> Self {
        self.file = Some(file.into());
        self
    }

    pub fn with_stream(mut self, stream_or_entry: impl Into<String>) -> Self {
        self.stream_or_entry = Some(stream_or_entry.into());
        self
    }

    pub fn with_xml_path(mut self, xml_path: impl Into<String>) -> Self {
        self.xml_path = Some(xml_path.into());
        self
    }

    pub fn with_byte_offset(mut self, byte_offset: usize) -> Self {
        self.byte_offset = Some(byte_offset);
        self
    }

    pub fn with_line_col(mut self, line: usize, col: usize) -> Self {
        self.line = Some(line);
        self.col = Some(col);
        self
    }

    pub fn with_section(mut self, section: usize) -> Self {
        self.section = Some(section);
        self
    }

    pub fn with_paragraph(mut self, paragraph: usize) -> Self {
        self.paragraph = Some(paragraph);
        self
    }

    pub fn with_cell(mut self, row: usize, col: usize) -> Self {
        self.cell_path = Some(format!("r={row}, c={col}"));
        self
    }

    pub fn with_snippet(
        mut self,
        snippet: impl Into<String>,
        underline_start: usize,
        underline_len: usize,
    ) -> Self {
        self.snippet = Some(snippet.into());
        self.underline_start = Some(underline_start);
        self.underline_len = Some(underline_len.max(1));
        self
    }

    pub fn is_empty(&self) -> bool {
        self.file.is_none()
            && self.stream_or_entry.is_none()
            && self.xml_path.is_none()
            && self.byte_offset.is_none()
            && self.line.is_none()
            && self.col.is_none()
            && self.section.is_none()
            && self.paragraph.is_none()
            && self.cell_path.is_none()
            && self.snippet.is_none()
    }

    /// Formats a compact human-readable location string (e.g. `report.hwpx:Contents/section0.xml (section 0, para 2)`).
    pub fn format_location(&self) -> String {
        let mut head = String::new();
        if let Some(f) = &self.file {
            head.push_str(f);
        }
        if let Some(stream) = &self.stream_or_entry {
            if !head.is_empty() {
                head.push(':');
            }
            head.push_str(stream);
        }
        if let (Some(line), Some(col)) = (self.line, self.col) {
            if !head.is_empty() {
                head.push(':');
            }
            head.push_str(&format!("{line}:{col}"));
        } else if let Some(line) = self.line {
            if !head.is_empty() {
                head.push(':');
            }
            head.push_str(&format!("line {line}"));
        }

        let mut details = Vec::new();
        if let Some(sec) = self.section {
            details.push(format!("section {sec}"));
        }
        if let Some(para) = self.paragraph {
            details.push(format!("para {para}"));
        }
        if let Some(cell) = &self.cell_path {
            details.push(format!("cell [{cell}]"));
        }
        if let Some(xml) = &self.xml_path {
            details.push(format!("path {xml}"));
        }
        if let Some(off) = self.byte_offset {
            details.push(format!("offset 0x{off:x}"));
        }

        match (head.is_empty(), details.is_empty()) {
            (false, false) => format!("{head} ({})", details.join(", ")),
            (false, true) => head,
            (true, false) => details.join(", "),
            (true, true) => "<unknown>".to_string(),
        }
    }
}

/// Secondary location annotation attached to an [`HwpDiagnostic`] (e.g. opening tag or cycle node).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelatedSpan {
    pub label_en: String,
    pub label_ko: String,
    pub span: DiagnosticSpan,
}

impl RelatedSpan {
    pub fn new(
        label_en: impl Into<String>,
        label_ko: impl Into<String>,
        span: DiagnosticSpan,
    ) -> Self {
        Self {
            label_en: label_en.into(),
            label_ko: label_ko.into(),
            span,
        }
    }
}

/// Structured, actionable, bilingual (EN/KO) diagnostic record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HwpDiagnostic {
    pub schema_version: String,
    pub code: DiagnosticCode,
    pub severity: DiagnosticSeverity,
    pub message_en: String,
    pub message_ko: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub span: Option<DiagnosticSpan>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint_en: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint_ko: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub did_you_mean: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub related: Vec<RelatedSpan>,
}

impl HwpDiagnostic {
    pub const SCHEMA_VERSION: &'static str = "1.0";

    /// Constructs a new diagnostic with explicit English and Korean primary messages.
    pub fn new(
        code: DiagnosticCode,
        message_en: impl Into<String>,
        message_ko: impl Into<String>,
    ) -> Self {
        let (hint_en, hint_ko) = code.default_hints();
        Self {
            schema_version: Self::SCHEMA_VERSION.to_string(),
            code,
            severity: code.default_severity(),
            message_en: message_en.into(),
            message_ko: message_ko.into(),
            span: None,
            hint_en: (!hint_en.is_empty()).then(|| hint_en.to_string()),
            hint_ko: (!hint_ko.is_empty()).then(|| hint_ko.to_string()),
            did_you_mean: Vec::new(),
            related: Vec::new(),
        }
    }

    /// Constructs a diagnostic populated with the canonical messages & hints for `code`.
    pub fn from_code(code: DiagnosticCode) -> Self {
        let (en, ko) = code.default_messages();
        Self::new(code, en, ko)
    }

    pub fn with_severity(mut self, severity: DiagnosticSeverity) -> Self {
        self.severity = severity;
        self
    }

    pub fn with_span(mut self, span: DiagnosticSpan) -> Self {
        if !span.is_empty() {
            self.span = Some(span);
        }
        self
    }

    pub fn with_hint(mut self, hint_en: impl Into<String>, hint_ko: impl Into<String>) -> Self {
        self.hint_en = Some(hint_en.into());
        self.hint_ko = Some(hint_ko.into());
        self
    }

    pub fn with_suggestions(mut self, suggestions: Vec<String>) -> Self {
        self.did_you_mean = suggestions;
        self
    }

    pub fn with_related(mut self, related: RelatedSpan) -> Self {
        self.related.push(related);
        self
    }

    pub fn message(&self, locale: DiagnosticLocale) -> &str {
        match locale {
            DiagnosticLocale::En => &self.message_en,
            DiagnosticLocale::Ko => &self.message_ko,
        }
    }

    pub fn hint(&self, locale: DiagnosticLocale) -> Option<&str> {
        match locale {
            DiagnosticLocale::En => self.hint_en.as_deref(),
            DiagnosticLocale::Ko => self.hint_ko.as_deref(),
        }
    }

    /// Renders a compiler-style terminal diagnostic, auto-detecting `NO_COLOR`.
    pub fn format_pretty(&self, locale: DiagnosticLocale) -> String {
        let use_color = std::env::var_os("NO_COLOR").is_none();
        self.format_ansi(locale, use_color)
    }

    /// Renders a compiler-style terminal diagnostic with explicit ANSI color control.
    pub fn format_ansi(&self, locale: DiagnosticLocale, use_color: bool) -> String {
        let (sev_color, blue, green, cyan, bold, reset) = if use_color {
            let sc = match self.severity {
                DiagnosticSeverity::Error => "\x1b[1;31m",
                DiagnosticSeverity::Warning => "\x1b[1;33m",
                DiagnosticSeverity::Info => "\x1b[1;36m",
            };
            (
                sc,
                "\x1b[1;34m",
                "\x1b[1;32m",
                "\x1b[1;36m",
                "\x1b[1m",
                "\x1b[0m",
            )
        } else {
            ("", "", "", "", "", "")
        };

        let sev_label = match locale {
            DiagnosticLocale::En => self.severity.as_str(),
            DiagnosticLocale::Ko => self.severity.as_ko(),
        };

        let mut out = format!(
            "{sev_color}{sev_label}[{}]{reset}: {bold}{}{reset}",
            self.code,
            self.message(locale)
        );

        if let Some(span) = &self.span {
            let loc = span.format_location();
            out.push_str(&format!("\n  {blue}-->{reset} {loc}"));

            if let Some(snippet) = &span.snippet {
                let line_label = span
                    .line
                    .map(|l| l.to_string())
                    .unwrap_or_else(|| " ".to_string());
                let pad = " ".repeat(line_label.len());
                out.push_str(&format!("\n  {blue}{pad} |{reset}"));
                out.push_str(&format!("\n  {blue}{line_label} |{reset} {snippet}"));
                if let Some(start) = span.underline_start {
                    let len = span.underline_len.unwrap_or(1).max(1);
                    let spaces = " ".repeat(start);
                    let carets = "^".repeat(len);
                    out.push_str(&format!(
                        "\n  {blue}{pad} |{reset} {spaces}{sev_color}{carets}{reset}"
                    ));
                }
            }
        }

        for rel in &self.related {
            let label = match locale {
                DiagnosticLocale::En => &rel.label_en,
                DiagnosticLocale::Ko => &rel.label_ko,
            };
            let loc = rel.span.format_location();
            let note_tag = match locale {
                DiagnosticLocale::En => "note",
                DiagnosticLocale::Ko => "참고",
            };
            out.push_str(&format!("\n  {cyan}{note_tag}{reset}: {label} ({loc})"));
        }

        if !self.did_you_mean.is_empty() {
            let joined = self
                .did_you_mean
                .iter()
                .map(|s| format!("`{s}`"))
                .collect::<Vec<_>>()
                .join(", ");
            match locale {
                DiagnosticLocale::En => {
                    out.push_str(&format!("\n  {green}did you mean{reset}: {joined}?"));
                }
                DiagnosticLocale::Ko => {
                    out.push_str(&format!(
                        "\n  {green}혹시 다음을 의도하셨나요{reset}: {joined}?"
                    ));
                }
            }
        }

        if let Some(hint) = self.hint(locale)
            && !hint.is_empty()
        {
            let help_tag = match locale {
                DiagnosticLocale::En => "help",
                DiagnosticLocale::Ko => "도움말",
            };
            out.push_str(&format!("\n  {green}{help_tag}{reset}: {hint}"));
        }

        out
    }

    /// Serializes this diagnostic to a pretty-printed JSON string.
    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_else(|_| "{}".to_string())
    }

    /// Serializes this diagnostic to a [`serde_json::Value`].
    pub fn to_json_value(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or(serde_json::Value::Null)
    }
}

impl fmt::Display for HwpDiagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.format_ansi(DiagnosticLocale::En, false))
    }
}

impl From<&Hwp2xError> for HwpDiagnostic {
    fn from(err: &Hwp2xError) -> Self {
        let root = err.root_cause();
        let root_msg = root.to_string();
        let lower = root_msg.to_lowercase();

        let mut suggestions = Vec::new();
        let (code, msg_en, msg_ko) = match root {
            Hwp2xError::Io(io_err) => (
                DiagnosticCode::IoError,
                format!("I/O error: {io_err}"),
                format!("파일 입출력 오류: {io_err}"),
            ),
            Hwp2xError::Zip(z_err) => (
                DiagnosticCode::CorruptZip,
                format!("ZIP archive error: {z_err}"),
                format!("ZIP 아카이브 오류: {z_err}"),
            ),
            Hwp2xError::Xml(x_err) => (
                DiagnosticCode::MalformedXml,
                format!("XML parsing error: {x_err}"),
                format!("XML 파싱 오류: {x_err}"),
            ),
            Hwp2xError::Json(j_err) => (
                DiagnosticCode::JsonError,
                format!("JSON error: {j_err}"),
                format!("JSON 직렬화/역직렬화 오류: {j_err}"),
            ),
            Hwp2xError::InvalidFormat(detail) => {
                if lower.contains("zip-slip") || lower.contains("traversal") {
                    (
                        DiagnosticCode::ZipSlipRejected,
                        format!("Unsafe archive path rejected: {detail}"),
                        format!("안전하지 않은 아카이브 경로가 차단되었습니다: {detail}"),
                    )
                } else if lower.contains("limit") || lower.contains("budget") {
                    (
                        DiagnosticCode::ResourceLimitExceeded,
                        format!("Resource limit exceeded: {detail}"),
                        format!("리소스 한도를 초과했습니다: {detail}"),
                    )
                } else if lower.contains("cfb") || lower.contains("ole") {
                    (
                        DiagnosticCode::CorruptCfb,
                        format!("Corrupt OLE2/CFB container: {detail}"),
                        format!("손상된 OLE2/CFB 컨테이너: {detail}"),
                    )
                } else if lower.contains("truncated") || lower.contains("unexpected eof") {
                    (
                        DiagnosticCode::TruncatedRecord,
                        format!("Truncated binary record: {detail}"),
                        format!("잘린 바이너리 레코드: {detail}"),
                    )
                } else {
                    (
                        DiagnosticCode::InvalidFormat,
                        format!("Invalid document format: {detail}"),
                        format!("올바르지 않은 문서 형식: {detail}"),
                    )
                }
            }
            Hwp2xError::Unsupported(detail) => {
                if lower.contains("wrong password") || lower.contains("incorrect password") {
                    (
                        DiagnosticCode::WrongPassword,
                        format!("Wrong document password: {detail}"),
                        format!("문서 암호가 일치하지 않습니다: {detail}"),
                    )
                } else if lower.contains("password") || lower.contains("encrypted") {
                    (
                        DiagnosticCode::PasswordRequired,
                        format!("Encrypted document requires a password: {detail}"),
                        format!("암호화된 문서입니다. 암호가 필요합니다: {detail}"),
                    )
                } else if lower.contains("drm") || lower.contains("certificate") {
                    (
                        DiagnosticCode::UnsupportedEncryption,
                        format!("Unsupported DRM/certificate encryption: {detail}"),
                        format!("지원하지 않는 DRM/인증서 암호화: {detail}"),
                    )
                } else {
                    (
                        DiagnosticCode::UnsupportedFeature,
                        format!("Unsupported feature: {detail}"),
                        format!("지원하지 않는 기능: {detail}"),
                    )
                }
            }
            Hwp2xError::LimitExceeded(detail) => (
                DiagnosticCode::ResourceLimitExceeded,
                format!("Resource or safety limit exceeded: {detail}"),
                format!("리소스 또는 보안 제한 초과: {detail}"),
            ),
            Hwp2xError::LossySaveBlocked(detail) => (
                DiagnosticCode::LossySaveBlocked,
                format!("Loss-safe save blocked due to unsupported elements: {detail}"),
                format!("미지원 요소로 인해 무손실 저장이 차단되었습니다: {detail}"),
            ),
            Hwp2xError::InvalidIndex(detail) => {
                if lower.contains("cell") {
                    (
                        DiagnosticCode::InvalidCellPath,
                        format!("Invalid table cell index: {detail}"),
                        format!("잘못된 표 셀 좌표: {detail}"),
                    )
                } else {
                    (
                        DiagnosticCode::OutOfBounds,
                        format!("Index out of bounds: {detail}"),
                        format!("인덱스가 범위를 벗어났습니다: {detail}"),
                    )
                }
            }
            Hwp2xError::Formula(detail) => {
                if lower.contains("cycle") || lower.contains("circular") {
                    (
                        DiagnosticCode::FormulaCycle,
                        format!("Circular formula dependency: {detail}"),
                        format!("수식 순환 참조 오류: {detail}"),
                    )
                } else if lower.contains("unknown function") || lower.contains("#name?") {
                    if let Some(tok) = extract_quoted_or_tail_token(detail) {
                        suggestions = suggest_formula_function(&tok);
                    }
                    (
                        DiagnosticCode::UnknownFormulaFunction,
                        format!("Unknown formula function: {detail}"),
                        format!("알 수 없는 수식 함수: {detail}"),
                    )
                } else if lower.contains("#ref!") || lower.contains("reference") {
                    (
                        DiagnosticCode::InvalidCellRef,
                        format!("Invalid cell reference: {detail}"),
                        format!("잘못된 셀 참조: {detail}"),
                    )
                } else {
                    (
                        DiagnosticCode::FormulaSyntax,
                        format!("Formula evaluation error: {detail}"),
                        format!("수식 계산 오류: {detail}"),
                    )
                }
            }
            Hwp2xError::Command(detail) => {
                if lower.contains("unknown") && lower.contains("action") {
                    if let Some(tok) = extract_quoted_or_tail_token(detail) {
                        suggestions = suggest_hwpctl_action(&tok);
                    }
                    (
                        DiagnosticCode::UnknownHwpCtlAction,
                        format!("Unknown hwpctl action: {detail}"),
                        format!("알 수 없는 hwpctl 액션: {detail}"),
                    )
                } else if lower.contains("parameter") || lower.contains("type") {
                    (
                        DiagnosticCode::InvalidParameterType,
                        format!("Invalid command parameter: {detail}"),
                        format!("잘못된 명령 매개변수: {detail}"),
                    )
                } else {
                    (
                        DiagnosticCode::CommandError,
                        format!("Command execution failed: {detail}"),
                        format!("명령 실행 실패: {detail}"),
                    )
                }
            }
            Hwp2xError::WithContext { .. } => (
                DiagnosticCode::CommandError,
                root_msg.clone(),
                root_msg.clone(),
            ),
        };

        let mut diag = HwpDiagnostic::new(code, msg_en, msg_ko);
        if !suggestions.is_empty() {
            diag = diag.with_suggestions(suggestions);
        }

        if let Some(ctx) = err.context() {
            let mut span = DiagnosticSpan::new();
            if let Some(file) = &ctx.file {
                span = span.with_file(file.clone());
            }
            if let Some(sec) = ctx.section {
                span = span.with_section(sec);
            }
            if let Some(para) = ctx.paragraph {
                span = span.with_paragraph(para);
            }
            if let Some(off) = ctx.offset {
                span = span.with_byte_offset(off);
            }
            diag = diag.with_span(span);
            if let Some(hint) = &ctx.hint {
                diag.hint_en = Some(hint.clone());
                if diag.hint_ko.is_none() {
                    diag.hint_ko = Some(hint.clone());
                }
            }
        }

        diag
    }
}

impl From<Hwp2xError> for HwpDiagnostic {
    fn from(err: Hwp2xError) -> Self {
        Self::from(&err)
    }
}

/// Extracts a quoted identifier (e.g. `'FOO'` or `` `BAR` ``) or the trailing word after `:`
/// from an error message so fuzzy suggestions can run automatically.
fn extract_quoted_or_tail_token(msg: &str) -> Option<String> {
    for quote in ['\'', '`', '"'] {
        if let Some(start) = msg.find(quote) {
            let rest = &msg[start + 1..];
            if let Some(end) = rest.find(quote) {
                let inner = rest[..end].trim();
                if !inner.is_empty() {
                    return Some(inner.to_string());
                }
            }
        }
    }
    if let Some((_, tail)) = msg.rsplit_once(':') {
        let tok = tail.split_whitespace().next().unwrap_or("");
        if !tok.is_empty() {
            return Some(
                tok.trim_matches(|c: char| !c.is_alphanumeric() && c != '_' && c != '-')
                    .to_string(),
            );
        }
    }
    None
}

// ===========================================================================
// Damerau-Levenshtein & Hangul Jamo Fuzzy Suggestion Engine (`did_you_mean`)
// ===========================================================================

/// Computes the Optimal String Alignment (restricted Damerau-Levenshtein) edit distance
/// between two Unicode strings (`insert`, `delete`, `substitute`, and adjacent `transpose`).
#[allow(dead_code)]
pub(crate) fn damerau_levenshtein(a: &str, b: &str) -> usize {
    let a_chars: Vec<char> = a.chars().collect();
    let b_chars: Vec<char> = b.chars().collect();
    damerau_levenshtein_slice(&a_chars, &b_chars)
}

fn damerau_levenshtein_slice<T: PartialEq>(a: &[T], b: &[T]) -> usize {
    let n = a.len();
    let m = b.len();
    if n == 0 {
        return m;
    }
    if m == 0 {
        return n;
    }

    let cols = m + 1;
    let mut dp = vec![0usize; (n + 1) * cols];
    for i in 0..=n {
        dp[i * cols] = i;
    }
    for (j, cell) in dp.iter_mut().enumerate().take(m + 1) {
        *cell = j;
    }

    for i in 1..=n {
        for j in 1..=m {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let del = dp[(i - 1) * cols + j] + 1;
            let ins = dp[i * cols + (j - 1)] + 1;
            let sub = dp[(i - 1) * cols + (j - 1)] + cost;
            let mut best = del.min(ins).min(sub);

            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                let trans = dp[(i - 2) * cols + (j - 2)] + 1;
                if trans < best {
                    best = trans;
                }
            }
            dp[i * cols + j] = best;
        }
    }

    dp[n * cols + m]
}

/// Decomposes a string into lowercase Unicode scalars, expanding modern Hangul syllables
/// (`U+AC00..=U+D7A3`) into algorithmic `(cho, jung, optional jong)` Jamo codes so single-Jamo
/// Korean typos score closer than completely unrelated syllables.
fn to_jamo_folded_tokens(s: &str) -> Vec<u32> {
    let mut out = Vec::with_capacity(s.len());
    for ch in s.chars() {
        let code = ch as u32;
        if (0xAC00..=0xD7A3).contains(&code) {
            let s_idx = code - 0xAC00;
            let cho = s_idx / 588;
            let jung = (s_idx % 588) / 28;
            let jong = s_idx % 28;
            // Use disjoint synthetic codepoints above Unicode max (0x11_0000) for Jamo slots.
            out.push(0x12_0000 + cho);
            out.push(0x12_0100 + jung);
            if jong != 0 {
                out.push(0x12_0200 + jong);
            }
        } else {
            for lc in ch.to_lowercase() {
                out.push(lc as u32);
            }
        }
    }
    out
}

fn contains_hangul(s: &str) -> bool {
    s.chars()
        .any(|c| matches!(c as u32, 0xAC00..=0xD7A3 | 0x3131..=0x318E))
}

/// Returns up to 3 closest valid identifiers from `candidates` using case-insensitive
/// Damerau-Levenshtein distance with a Hangul Jamo similarity bonus.
pub(crate) fn did_you_mean<I, S>(input: &str, candidates: I) -> Vec<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    did_you_mean_limit(input, candidates, 3)
}

/// Returns up to `max_results` closest valid identifiers from `candidates`.
pub(crate) fn did_you_mean_limit<I, S>(
    input: &str,
    candidates: I,
    max_results: usize,
) -> Vec<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    if input.is_empty() || max_results == 0 {
        return Vec::new();
    }

    let norm_in = input.to_lowercase();
    let in_chars: Vec<char> = norm_in.chars().collect();
    let in_len = in_chars.len();
    let max_dist = (in_len / 3).max(2);
    let input_has_hangul = contains_hangul(&norm_in);
    let in_jamo = if input_has_hangul {
        to_jamo_folded_tokens(&norm_in)
    } else {
        Vec::new()
    };

    let mut scored: Vec<(usize, usize, String)> = Vec::new();
    let mut seen = std::collections::BTreeSet::new();

    for cand_raw in candidates {
        let cand = cand_raw.as_ref();
        if cand.is_empty() || !seen.insert(cand.to_string()) {
            continue;
        }
        let norm_cand = cand.to_lowercase();
        let cand_chars: Vec<char> = norm_cand.chars().collect();
        let char_dist = damerau_levenshtein_slice(&in_chars, &cand_chars);

        let jamo_dist = if input_has_hangul && contains_hangul(&norm_cand) {
            let cand_jamo = to_jamo_folded_tokens(&norm_cand);
            damerau_levenshtein_slice(&in_jamo, &cand_jamo)
        } else {
            char_dist * 3
        };

        let prefix_bonus =
            usize::from(norm_cand.starts_with(&norm_in) || norm_in.starts_with(&norm_cand));
        let effective_threshold = max_dist + prefix_bonus;

        if char_dist <= effective_threshold || (input_has_hangul && jamo_dist <= 2) {
            // Primary rank: weighted score (favors low char_dist, Jamo closeness, and prefix match).
            let primary_score = char_dist * 4 + jamo_dist.min(char_dist * 3) - prefix_bonus;
            scored.push((primary_score, char_dist, cand.to_string()));
        }
    }

    scored.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
    scored.truncate(max_results);
    scored.into_iter().map(|(_, _, s)| s).collect()
}

/// Suggests closest valid `hwpctl` action names for an unknown action.
#[allow(dead_code)]
pub(crate) fn suggest_hwpctl_action(input: &str) -> Vec<String> {
    did_you_mean(input, SUPPORTED_HWPCTL_ACTIONS.iter().copied())
}

/// Suggests closest valid table formula function names for an unknown function.
#[allow(dead_code)]
pub(crate) fn suggest_formula_function(input: &str) -> Vec<String> {
    did_you_mean(input, KNOWN_FORMULA_FUNCTIONS.iter().copied())
}

/// Suggests closest valid template pipe filter names for an unknown filter.
pub(crate) fn suggest_template_filter(input: &str) -> Vec<String> {
    did_you_mean(input, KNOWN_TEMPLATE_FILTERS.iter().copied())
}

/// Suggests closest valid `hwp2x` CLI flags for an unknown flag.
#[allow(dead_code)]
pub(crate) fn suggest_cli_flag(input: &str) -> Vec<String> {
    did_you_mean(input, KNOWN_CLI_FLAGS.iter().copied())
}
