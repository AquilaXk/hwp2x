<p align="center">
  <img src="assets/hwp2x-logo.svg" width="84" alt="hwp2x 로고">
</p>

<h1 align="center">hwp2x</h1>

<p align="center">
  <strong>순수 Rust &amp; WebAssembly 기반 HWP 5.0 · HWP 3.x · HWPX · HML · PDF 문서 엔진</strong>
</p>

<p align="center">
  무손실 파서·직렬화 · 결정론적 렌더러 · 검증기 · 쿼리 엔진 · CLI · MCP 서버 · WASM
</p>

<p align="center">
  <a href="https://github.com/AquilaXk/hwp2x/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/AquilaXk/hwp2x/actions/workflows/ci.yml/badge.svg?branch=main"></a>
  <a href="https://github.com/AquilaXk/hwp2x/actions/workflows/regression.yml"><img alt="Regression" src="https://github.com/AquilaXk/hwp2x/actions/workflows/regression.yml/badge.svg?branch=main"></a>
  <a href="https://github.com/AquilaXk/hwp2x/actions/workflows/security.yml"><img alt="Security" src="https://github.com/AquilaXk/hwp2x/actions/workflows/security.yml/badge.svg?branch=main"></a>
  <a href="Cargo.toml"><img alt="MSRV" src="https://img.shields.io/badge/MSRV-Rust%201.88%2B-orange?style=flat-square&logo=rust"></a>
  <a href="src/lib.rs"><img alt="Zero Unsafe" src="https://img.shields.io/badge/unsafe-0%20in%20core-brightgreen?style=flat-square"></a>
  <a href="LICENSE"><img alt="License: Apache-2.0" src="https://img.shields.io/badge/license-Apache--2.0-blue?style=flat-square"></a>
</p>

<p align="center">
  <a href="#빠른-시작"><b>빠른 시작</b></a> ·
  <a href="#지원-포맷-및-출력"><b>지원 포맷</b></a> ·
  <a href="#api-및-cli-개요"><b>API &amp; CLI</b></a> ·
  <a href="#벤치마크-및-시각-정합성"><b>벤치마크</b></a> ·
  <a href="#아키텍처"><b>아키텍처</b></a> ·
  <a href="#버그-제보-및-수정-프로세스"><b>버그 제보</b></a> ·
  <a href="README.md">English</a> | <b>한국어</b>
</p>

---

`hwp2x`는 C/C++ 외부 의존성 없이 `#![forbid(unsafe_code)]`와 프로덕션 `unwrap()`/`expect()`/`panic!` 0건을 지키는 순수 Rust(Edition 2024) 및 WebAssembly 단일 엔진입니다. **HWP 5.0**, **HWP 3.x**, **HWPX (KS X 6101)**, **HML**, **PDF** 문서의 파싱, 변환, 편집, 검증, 병합, 포렌식, 고속 검색, 렌더링을 일괄 처리합니다.

## 주요 특징

- **순수 Rust & WebAssembly, 엄격한 안전 경계.** 공개 포맷 명세(HWP 5.0 / 3.00, KS X 6101 / OWPML HWPX, HWPML 2.91, ISO 32000-1/2 PDF, PDF/A-2b/3b, PDF/UA-1, PDF/X-4, OASIS ODF 1.2 암호화, MS-WMF/EMF/EMF+, ECMA-376 OOXML DrawingML, OpenType GSUB/GPOS/USE/MATH, UAX #9/#14/#24/#29/#50/#51, W3C EPUB 3.3, WCAG 2.1)만 근거로 구현했습니다. 네이티브와 `wasm32-unknown-unknown`을 모두 지원하며, 결정론적 MS-CFB v3 작성기(`CleanCfbWriter`), 재귀 전개 기준 **2,370개 심볼**로 축소한 공개 API(`5,030` 대비 **-52.9%**, 미전개 재수출 `0`건), 비신뢰 입력 Fail-Closed 상한을 내장합니다.
- **무손실 포맷·암호화·포렌식·상호운용성.** HWP 5.0(`DocInfoSeal`/`UnknownPreservation`, `ViewText` AES-128-ECB, PBKDF2 + AES-128/256-CBC, 정밀 패처, CFB 슬랙/폴리글랏 포렌식 및 디프래그), HWPX(OASIS ODF 1.2 AES-128/256-CBC, `masterpage*.xml`, `Chart/*.xml`, 재현 가능 ZIP), HML(XXE/DTD/제어문자 손실 방지 사전 검사 및 `<BINDATASTORAGE>`), 레거시 HWP 3.x(128B DocInfo, KSSM 조합형 한글/KSC 5601 한자, 32종 제어문자)의 읽기·쓰기를 지원합니다. 순수 Rust PDF 1.4–1.7 임포트(`Editable`/`Fidelity`)와 **DOCX / ODT / RTF / XeLaTeX / EPUB 3.3** 내보내기도 함께 제공합니다.
- **한글 조판, OpenType 셰이핑, 9개 렌더링·내보내기 백엔드.** 순수 Rust OpenType GSUB/GPOS/USE/인도계/아랍어/옛한글/MATH 셰이퍼, 가변 폰트(`gvar`/`COLR`/`sbix`/WOFF/WOFF2), Knuth-Plass 및 DP 페이지네이션, Active-Set QP 표 솔버, STR R-Tree 2D 부동 배치, 마이크로 타이포그래피(`aki`/`yakumono`, 광학 돌출, 금칙처리, 세로쓰기 `tategaki` + `tate-chu-yoko`, 덧말 Ruby, UAX #9 BiDi), 수식 스크립트 v6.0 ↔ LaTeX / MathML / OMML / Typst / AsciiMath / SymPy, 80+ 프리셋 도형, MS-WMF/EMF/EMF+, 18+ OOXML/OLE 차트를 지원합니다. 12-plane Paint IR v2 위에서 **9개 백엔드**(SVG 2.0, 타일 병렬 PNG / WebP-VP8L, 결정론적 PDF/A-UA-X4, HTML5 / EPUB 3.3, `H2GPU1` WebGPU/WebGL2 와이어, Markdown, JSON, PlainText, 오피스 상호운용)를 구동합니다.
- **역색인 쿼리 엔진 및 다중 문서 코퍼스 검색.** Zero-copy `RecordCursor`, SWAR UTF-16LE 스캐닝, 리비전 키 기반 O(1) `LayoutCache`, **Query Optimizer v4**(Roaring BitSet, RadixTrie/초성 색인, W-TinyLFU 캐시, 선언형 **HQL**, Myers/BK-tree 퍼지 검색, ReDoS 안전 정규식, BM25, `EXPLAIN`), **Sharded BM25F Block-Max WAND** 코퍼스 검색을 제공합니다.
- **트랜잭션 코어, 표 수식, AI/RAG, CLI, MCP, WASM.** PieceTable/WAL과 Undo/Redo를 갖춘 CQRS `DocumentCore`, Kahn DAG 표 수식 엔진(120+ 함수), 샌드박스 `HwpScript` VM, 레이아웃 인지 RAG JSONL 청커, 분리 런 안전 템플릿, Patience+Myers 3-way AST 디프/병합(`.h2mp`), 공문서/WCAG 2.1 자동 수정 및 SARIF 진단, **42개 CLI 서브커맨드**, **57개 MCP JSON-RPC 2.0 도구**, **64개 WASM 내보내기**, 로컬 `hwp2x-studio` 플레이그라운드를 포함합니다.

## 지원 포맷 및 출력

| 포맷 / 출력 | 읽기 | 쓰기 | 렌더링 | 표준 / 비고 |
| :--- | :---: | :---: | :---: | :--- |
| **HWP 5.0** (`.hwp`) | 지원 | 지원 | 지원 | 무손실 `DocInfoSeal`/`UnknownPreservation`; `ViewText` AES-128-ECB + PBKDF2/AES-CBC; CFB 포렌식 및 디프래그 |
| **HWP 3.x** (`.hwp`) | 지원 | 지원 | 지원 | 128B DocInfo, KSSM 조합형 한글 및 KSC 5601 한자, 32종 특수 제어, 표, 머리말/꼬리말 |
| **HWPX** (`.hwpx`, KS X 6101) | 지원 | 지원 | 지원 | 무손실 XML 보존, `masterpage*.xml`, `Chart/*.xml`; ODF 1.2 PBKDF2 + AES-128/256-CBC; 재현 가능 ZIP |
| **HML** (`.hml`, HWPML 2.91) | 지원 | 지원 | 지원 | 스타일·표·수식·그림·글상자 파싱 + XXE/DTD/제어문자 손실 방지 사전 검사(`--allow-lossy`) |
| **PDF 1.4–2.0** (`.pdf`) | 지원 | 지원 | — | 순수 Rust 임포트(`Flate`/PNG/TIFF, `LZW`, `ASCII85`, `RunLength`, `XRef`/`ObjStm`, `/ToUnicode`); 폰트 서브세팅을 갖춘 결정론적 PDF/A-2b/3b, PDF/UA-1, PDF/X-4 내보내기 |
| **WMF / EMF / EMF+ / SVG / 차트** | 지원 | — | 지원 | 45+ WMF 옵코드, EMF/EMF+ 벡터 엔진, SVG 1.1/DXF 임포트; 18+ OOXML/OLE 및 통계 차트 패밀리 |
| **SVG 2.0 / PNG / WebP-VP8L** | — | 지원 | 지원 | 중복 제거 SVG 2.0(`--debug-overlay`, `--text-as-paths`), 타일 병렬 `tiny-skia` PNG / WebP-VP8L, 지각 기반 `diff-visual` (SSIM/MS-SSIM/CIEDE2000) |
| **HTML5 / EPUB 3.3 / H2GPU1** | — | 지원 | 지원 | 고정·시맨틱 HTML5, W3C EPUB 3.3 OCF + MathML, 제로카피 `H2GPU1` WebGPU/WebGL2 및 Canvas2D 와이어 스트림 |
| **DOCX / ODT / RTF / XeLaTeX** | — | 지원 | — | 표·수식·`kotex`를 지원하는 상호운용 내보내기(`interop-export` / MCP `hwp_export_{docx,odt,rtf,latex}`) |
| **Markdown / `doclang` / OTSL / RAG / JSON / Text** | `doclang` | 지원 | — | 구조화 Markdown, `doclang` DSL, OTSL 표, 계층형 RAG JSONL, Document IR, Paint IR v2, PlainText |

## 빠른 시작

요구 사양: **Rust 1.88+** (Edition 2024). WebAssembly와 `hwp2x-studio`를 함께 빌드하려면 `wasm32-unknown-unknown` 타깃, `wasm-bindgen-cli`, Node.js 22+가 필요합니다.

### CLI 바이너리

```bash
git clone https://github.com/AquilaXk/hwp2x.git
cd hwp2x
cargo build --release --bin hwp2x

./target/release/hwp2x init-sample -o sample.hwp
./target/release/hwp2x convert sample.hwp -o sample.hwpx
./target/release/hwp2x export-png sample.hwpx -o out_png --dpi 150
./target/release/hwp2x export-pdf sample.hwpx -o sample.pdf --text-as-paths
./target/release/hwp2x hql sample.hwpx "SELECT text FROM paragraphs LIMIT 10"
./target/release/hwp2x rag sample.hwpx --max-tokens 512 -o chunks.jsonl
./target/release/hwp2x interop-export sample.hwpx --format docx -o sample.docx
```

### Rust 라이브러리

CLI용 선택적 `clap` 의존성 없이 라이브러리만 링크하려면 `default-features = false`를 지정합니다.

```toml
[dependencies]
hwp2x = { git = "https://github.com/AquilaXk/hwp2x", default-features = false }
# CLI 피처 포함:
# hwp2x = { git = "https://github.com/AquilaXk/hwp2x" }
```

### WebAssembly 및 Studio 플레이그라운드

소스에서 네이티브 CLI, `wasm-bindgen` 웹 바인딩(`pkg/`), Node.js WASM E2E 테스트, 로컬 `hwp2x-studio` 플레이그라운드를 한 번에 빌드합니다.

```bash
./scripts/build_all.sh
```

생성된 `pkg/hwp2x.js` 바인딩은 브라우저와 Node.js 환경에서 바로 불러올 수 있습니다.

```js
import init, {
  HwpDocument,
  query_hql_json,
  extract_rag_jsonl,
  convert_equation_syntax,
} from './pkg/hwp2x.js';

await init();
const doc = HwpDocument.createSample();
doc.beginTransaction('fill');
doc.putFieldText('성명', '홍길동');
doc.commitTransaction();
const pdfBytes = doc.exportPdf(false);

// 무상태 WASM 파이프라인
const hql = JSON.parse(query_hql_json(doc.exportHwpx(), 'text ~ "홍길동" LIMIT 10'));
const ragJsonl = extract_rag_jsonl(doc.exportHwpx(), 512);
const latex = convert_equation_syntax('{a+b} over {c}', 'eqedit', 'latex');
```

### 내장 MCP 서버

```bash
./target/release/hwp2x mcp-serve   # stdio 기반 57개 JSON-RPC 2.0 도구
```

## API 및 CLI 개요

Rust 코드에서 문서를 만들고 조회한 뒤 내보내는 예시입니다.

```rust
use hwp2x::DocumentBuilder;

let core = DocumentBuilder::new()
    .title("분기 보고서")
    .heading(1, "요약")
    .paragraph("순수 Rust HWP 5.0 / HWPX 문서 엔진.")
    .table_from_rows(["항목", "금액"], [["합계", "1000"]])
    .build_core();

let hits = core.query().in_table().contains("합계").ranked().limit(10).execute();
let hwpx_bytes = core.export_hwpx()?;
assert_eq!(hits.hits.len(), 1);
# Ok::<(), hwp2x::Hwp2xError>(())
```

주요 CLI 서브커맨드 (**총 42개**):

| 명령어 | 설명 |
| :--- | :--- |
| `hwp2x info <file>` / `inspect <file>` / `capabilities` | 메타데이터, 구조·BinData·검증 JSON 요약, 엔진 기능 매니페스트 출력 |
| `hwp2x convert <in> -o <out>` / `import-pdf` | HWP 5.0/3.x/HWPX/HML 무손실 검사 변환 및 순수 Rust PDF 1.4–1.7 임포트 (`editable`\|`fidelity`) |
| `hwp2x export-svg` / `export-png` / `export-pdf` / `epub` | 중복 제거 SVG 2.0, 타일 병렬 PNG, 결정론적 PDF/A-UA-X4, W3C EPUB 3.3 내보내기 |
| `hwp2x interop-export <in> --format <fmt>` | `docx`, `odt`, `rtf`, `latex` (`kotex`), `epub` 상호운용 내보내기 |
| `hwp2x hql` / `query` / `explain-query` / `corpus-search` | 선언형 HQL, Query Optimizer v4(Roaring/RadixTrie/W-TinyLFU), `EXPLAIN`, BM25F 코퍼스 검색 |
| `hwp2x rag` / `template` / `script` / `doclang` | 레이아웃 인지 RAG JSONL 청킹, 분리 런 안전 템플릿 치환, 샌드박스 `HwpScript` VM, `doclang`/OTSL |
| `hwp2x render-diff` / `diff-visual` / `diff-ast` / `merge` | 정확 픽셀 디프, 지각 기반 SSIM/MS-SSIM/GMSD/CIEDE2000 히트맵, Patience+Myers AST 디프(`.h2mp`), 3-way 병합 |
| `hwp2x validate` / `auto-fix` / `forensics` / `defrag` | 구조/공문서/WCAG 2.1 검증, 자동 수정, 바이너리/폴리글랏 포렌식, CFB 슬랙 조각 모음 |
| `hwp2x scan-threats` / `redact` / `sanitize` / `fill-fields` | 위협/PII/BiDi/프롬프트 인젝션 스캔, 마스킹, 정제, 누름틀 채우기 |
| `hwp2x bench` / `corpus-test` / `mcp-serve` | 마이크로 벤치마크, 병렬 코퍼스 테스트, **57개 도구** MCP JSON-RPC 2.0 stdio 서버 |

<details>
<summary>전체 42개 CLI 서브커맨드, 57개 MCP 도구 및 64개 WASM 내보내기</summary>

- **CLI (42개):** `capabilities`, `info`, `inspect`, `validate`, `dump`, `dump-pages`, `search`, `query`, `explain-query`, `hql`, `rag`, `template`, `auto-fix`, `forensics`, `epub`, `diff`, `diff-ast`, `render-diff`, `diff-visual`, `defrag`, `merge`, `scan-threats`, `script`, `corpus-search`, `interop-export`, `bench`, `redact`, `sanitize`, `corpus-test`, `doclang`, `export-html`, `export-md`, `to-markdown`, `to-html`, `export-svg`, `export-png`, `export-pdf`, `import-pdf`, `convert`, `fill-fields`, `init-sample`, `mcp-serve`.
- **MCP JSON-RPC 2.0 도구 (57개):** `hwp_info`, `hwp_search`, `hwp_fill_fields`, `hwp_validate`, `hwp_to_markdown`, `hwp_to_html`, `hwp_export_svg`, `hwp_export_png`, `hwp_export_pdf`, `hwp_import_pdf`, `hwp_open`, `hwp_doc_info`, `hwp_doc_search`, `hwp_doc_edit`, `hwp_doc_fill_fields`, `hwp_doc_recalc`, `hwp_doc_hwpctl`, `hwp_doc_save`, `hwp_doc_close`, `hwp_doclang_compile`, `hwp_doclang_export`, `hwp_export_otsl`, `hwp_export_html`, `hwp_export_markdown`, `hwp_merge_documents`, `hwp_scan_threats`, `hwp_redact_pii`, `hwp_query_advanced`, `hwp_explain_query`, `hwp_validate_accessibility`, `hwp_hit_test`, `hwp_table_formula_eval`, `hwp_extract_charts`, `hwp_inspect_lossless`, `hwp_render_diff`, `hwp_hql_query`, `hwp_rag_chunk`, `hwp_template_fill`, `hwp_auto_fix`, `hwp_forensics_audit`, `hwp_korean_lint`, `hwp_diff_documents`, `hwp_merge_three_way`, `hwp_export_epub3`, `hwp_export_docx`, `hwp_export_odt`, `hwp_export_rtf`, `hwp_export_latex`, `hwp_equation_convert`, `hwp_run_script`, `hwp_corpus_search`, `hwp_visual_diff`, `hwp_cfb_defrag`, `hwp_canonicalize`, `hwp_pdf_preflight`, `hwp_forms_extract`, `hwp_forms_fill`.
- **WASM `HwpDocument` 메서드 (54개):** 생성/로드(`new`, `create_blank`, `create_sample`, `compile_doclang`, `import_pdf`), 상태·트랜잭션(`revision`, `page_count`, `dirty_pages`, `begin_transaction`, `commit_transaction`, `rollback_transaction`, `undo_stack_summary`, `can_undo`, `can_redo`, `undo`, `redo`), 편집·`hwpctl`(`field_list_json`, `get_field_text`, `put_field_text`, `execute_command_json`, `run_hwpctl_action`), 대화형 좌표(`hit_test_point`, `caret_geometry`, `selection_rects`), 쿼리·검증·포렌식·AI(`info_json`, `search_json`, `query_advanced`, `explain_query`, `query_hql_json`, `extract_rag_jsonl`, `korean_lint_json`, `forensics_audit_json`, `auto_fix_json`, `auto_fix_hwpx`, `fill_template_json`, `fill_template_hwpx`, `diff_with_bytes_json`, `scan_threats`, `validate_json`, `validate_with_profile`), 렌더링·내보내기(`render_page_svg`, `get_page_layer_tree`, `render_page_gpu_wire`, `export_hwp`, `export_hwpx`, `export_pdf`, `export_epub3`, `export_doclang`, `export_otsl`, `export_html_fixed`, `export_html_semantic`, `export_markdown`, `to_markdown`, `to_html`).
- **무상태 WASM 파이프라인 (10개):** `query_hql_json`, `extract_rag_jsonl`, `korean_lint_json`, `forensics_audit_json`, `auto_fix_hwpx`, `export_epub3_bytes`, `convert_equation_syntax`, `render_page_gpu_wire`, `fill_template_hwpx`, `diff_documents_json`.

</details>

## 벤치마크 및 시각 정합성

아래 수치는 모두 저장소에 추적된 샘플 코퍼스(`fixtures/samples/`, `Apache-2.0` 픽스처 **74개**, 총 `1,417,516 B` / `1.35 MiB`: `neolord0/hwplib` 25건·`neolord0/hwpxlib` 29건 외부 허용 라이선스 실문서 **54건** + 자체 생성 정상 14건 + 손상 입력 6건, `fixtures/samples/MANIFEST.sha256.tsv` SHA-256 고정)에서 `--release` 빌드로 직접 재현한 실측 결과입니다. 플랫폼별 상세 표와 남은 과제는 [docs/PIXEL_PARITY_REPORT.md](docs/PIXEL_PARITY_REPORT.md), [docs/QUALITY_QUEUE.md](docs/QUALITY_QUEUE.md), [docs/CORPUS_FEATURE_MATRIX.md](docs/CORPUS_FEATURE_MATRIX.md)에 정리되어 있습니다.

> **외부 참조 오라클 경계:** 자동 검증은 개방형 독립 참조 엔진(**Poppler `pdftoppm`/`pdftotext`** 및 **헤드리스 오피스 스위트 `soffice`**)을 사용하며 전체 시각 검증의 **91.4%**(`106 / 116`)를 차지합니다. 상용 데스크톱 뷰어는 자동 CI 오라클 범위에 포함되지 않습니다.

| 검증 스위트 | Linux CI 강제 기준 (`ubuntu-latest`) | macOS 로컬 실측 (`aarch64`) |
| :--- | :--- | :--- |
| **위생 감사·안전성·코퍼스 매니페스트** | `#![forbid(unsafe_code)]`, 프로덕션 `unwrap()`/`expect()`/`panic!` **0건**, 매니페스트 **74 / 74** 검증(외부 허용 **54** + 자체 20); Clippy 경고 **0건**(stable, MSRV 1.88.0, `wasm32`) | 동일 **74 / 74** 매니페스트 및 정적 안전성 감사 통과 |
| **재귀 공개 API & 비우회 SemVer 가드** | 재귀 전개 공개 심볼 **2,370개**(`reexport=0`) + 비우회 `scripts/check_semver.sh`(동일 커밋·동일 버전 제자리 전진 차단, 파괴적 변경 시 `### Breaking Changes` 필수) | 동일 `v0.4.0` SemVer 호환성 유지 |
| **독립 Poppler `pdftoppm` 교차 검증** | **60개 문서 / 76페이지 PASS**(Ubuntu CI 교정: SSIM **`0.9593–1.0000`**, 외부 표 문서 **SSIM `0.9963–1.0000` / FG `0.950–0.996`**) | **60개 문서 / 76페이지 PASS** — SSIM **`0.9692–1.0000`**, 외부 표 문서 **SSIM `0.9960–1.0000` / FG `0.950–0.996`** |
| **독립 헤드리스 `soffice` + `pdftotext`** | **30 / 30건** Ubuntu CI 교정(SSIM **`0.6218–0.9953`**, `22 / 30` 페이지 일치, **편집 후 재열기 4 / 4 `edit_ok=True`**, DOCX `<m:oMath>`용 `soffice` 수식 모듈 포함) | **30 / 30 PASS** — SSIM **`0.6966–0.9953`**, ODT/DOCX 29건 전체 `pdftotext` 재현율 **`0.963–1.000`**, **편집 후 재열기 4 / 4 `edit_ok=True`** |
| **추적 HWP5 ↔ HWPX 쌍 (자체 비교)** | **8 / 8페이지 PASS** — 전 페이지 **`0.000%`** 오차, **SSIM `1.00000`**, **FG `1.0000`**, **Ink IoU `1.0000`** | **8 / 8페이지 PASS** — 전 페이지 **`0.000%`** 오차 |
| **커버리지·퍼징·매트릭스·단조 래칫** | 무조건 CI 라인 커버리지 하한(`>= 55%`), 시드 포함 `libFuzzer` **5개** 타깃(`fuzz/`), 강화된 기능 매트릭스 **15 / 15** 게이트, 단조 기준선 가드(`docs/visual-baseline.json`), `<= 2.0x` 벤치 래칫(`docs/bench-baseline.json`) | 동일 단조 기준선 가드 및 품질 큐(`docs/QUALITY_QUEUE.md`) |

릴리스 중앙값 벤치마크 (`python3 scripts/check_bench_regression.py --check`, 워밍업 + 5회 중앙값 × 10반복, CI `<= 2.0x` 래칫):

| 픽스처 | Linux CI (`x86_64`) 파싱 / 레이아웃 / PNG p0 | macOS (`aarch64`) 파싱 / 레이아웃 / PNG p0 |
| :--- | ---: | ---: |
| `valid/multipage_report.hwp` (5p) | `1.191 ms` / `1.028 ms` / `10.308 ms` | **`0.834 ms`** / **`0.880 ms`** / **`9.345 ms`** |
| `valid/sample_demo.hwpx` (1p) | `0.570 ms` / `0.164 ms` / `4.125 ms` | **`0.513 ms`** / **`0.060 ms`** / **`2.586 ms`** |
| `external/hwplib_table.hwp` (1p) | `0.357 ms` / `0.090 ms` / `3.800 ms` | **`0.303 ms`** / **`0.033 ms`** / **`1.251 ms`** |
| `external/hwpxlib_simple_table.hwpx` (1p) | `0.773 ms` / `0.070 ms` / `3.110 ms` | **`0.656 ms`** / **`0.017 ms`** / **`0.982 ms`** |

## 아키텍처

```mermaid
flowchart LR
  IN["HWP 5.0 / 3.x / HWPX / HML / PDF"] --> PARSE["파서 및 Fail-Closed 상한"]
  PARSE --> IR["무손실 Document IR"]
  IR --> CORE["DocumentCore (CQRS / Query v4 / 수식 / RAG)"]
  IR --> SER["결정론적 직렬화 및 상호운용"]
  CORE --> LAYOUT["OpenType 셰이핑 및 페이지네이션"]
  LAYOUT --> PAINT["12-Plane Paint IR v2"]
  PAINT --> OUT["SVG / PNG / WebP / PDF-A-UA-X4 / HTML5 / EPUB / H2GPU1"]
```

<details>
<summary>모듈 구성 및 설정 참고</summary>

| 모듈 | 역할 |
| :--- | :--- |
| `src/parser/` | 무손실 HWP 5.0(CFB 포렌식·암호화), HWP 3.x(조합형/한자), HWPX(ODF 암호화), HML 2.x |
| `src/serializer/` | WASM 안전 MS-CFB v3 작성기(`CleanCfbWriter`), CFB 디프래그, 재현 가능 ZIP, HWP 5.0/HWPX/HML/HWP 3.x 저장 |
| `src/model/` | 통합 `Document` / `DocumentLossless` IR, `DocInfoSeal`, `UnknownPreservation`, AST 디프/패치(`.h2mp`) |
| `src/pdf_import/` | 순수 Rust PDF 1.4–1.7 파서(`Flate`/PNG/TIFF, `LZW`, `ASCII85`, `RunLength`, `XRef`/`ObjStm`) 및 재구성기 |
| `src/interop/` | 순수 Rust DOCX, ODT, RTF, XeLaTeX(`kotex`), EPUB 3.3 내보내기 |
| `src/document_core/` | CQRS 트랜잭션, PieceTable/WAL, WYSIWYG 편집기 코어, Query Optimizer v4(HQL/BM25F), 120+ 수식, `HwpScript` VM, RAG 청커, `hwpctl`, 위협·PII 마스킹/정제 |
| `src/renderer/`, `src/paint/` | OpenType GSUB/GPOS/USE/MATH 셰이핑, Knuth-Plass/DP 페이지네이션, Active-Set QP 표, STR R-Tree 부동 배치, 수식 v6.0, 12-plane Paint IR v2 및 9개 백엔드 |
| `src/emf/`, `src/ooxml_chart/` | MS-WMF/EMF/EMF+ GDI 벡터 엔진 및 18+ OOXML/OLE·통계 차트 패밀리 |
| `src/validator/`, `src/dx/` | 구조·공문서(`public-official`)·WCAG 2.1 검증, 자동 수정, SARIF 진단, DX 파사드 및 템플릿 엔진 |
| `src/main.rs`, `src/mcp/`, `src/wasm_api.rs` | 42개 서브커맨드 CLI(`--features cli`), 57개 도구 stdio MCP 서버, 64개 내보내기 `wasm-bindgen` API(`--features wasm`) |

- **결정론적 CLI 종료 코드:** `0` 성공, `1` I/O 또는 런타임 오류, `2` 검증 실패 또는 시각 차이 임계치 초과, `3` 미지원 기능 또는 비밀번호 누락, `4` 손상되거나 잘못된 문서 포맷.
- **Cargo 피처 (`rust-version = "1.88"`):** `default = ["cli"]`, `cli = ["dep:clap"]`, `wasm = ["dep:wasm-bindgen"]`. 라이브러리 전용 소비자는 `default-features = false`로 `clap`을 제외할 수 있습니다.

</details>

## 버그 제보 및 수정 프로세스

이 저장소의 **GitHub Issues는 재현 가능한 버그 제보와 수정 이력 공개 전용**으로 운영합니다. 한국어와 영어 제보 모두 환영합니다.

| 유형 | 바로가기 |
| :--- | :--- |
| 크래시, 파싱/저장 오류, CLI/WASM/MCP/API 결함 | [일반 버그 제보 (Bug Report)](https://github.com/AquilaXk/hwp2x/issues/new?template=bug_report.yml) |
| 레이아웃 깨짐, 글꼴·표·수식·차트·시각 오차 | [렌더링/시각 버그 제보 (Rendering / Visual Bug)](https://github.com/AquilaXk/hwp2x/issues/new?template=visual_regression.yml) |
| 보안 취약점 (비신뢰 입력 DoS, 경로 탈출, 암호화, 정제 우회) | [Security Advisories 비공개 제보](https://github.com/AquilaXk/hwp2x/security/advisories/new) |
| 사용 질문, 연동 문의, 아이디어 제안 | [GitHub Discussions](https://github.com/AquilaXk/hwp2x/discussions) |
| 수정 완료된 버그 목록 | [해결된 버그 이슈 보기](https://github.com/AquilaXk/hwp2x/issues?q=is%3Aissue+is%3Aclosed+label%3Abug) |

**제보된 버그 처리 흐름:**
1. **재현 및 분류:** 확인된 이슈에 `confirmed`와 영역 라벨(`area: hwp5`, `area: renderer`, `visual-parity` 등)을 붙입니다.
2. **회귀 테스트 우선 작성:** 원인을 재현하는 실패 테스트를 먼저 추가한 뒤 코드를 고칩니다.
3. **수정 및 전체 게이트 검증:** 위생 감사, 포맷, Clippy(네이티브 + `wasm32`), 전체 테스트, 공개 API / SemVer 가드, 추적 코퍼스 시각 정합성(`<= 2.0%`), 결정론적 PDF, Trivy/Semgrep 보안 스캔을 모두 통과해야 합니다.
4. **반영 및 공개 기록:** `main`에 수정 커밋을 반영하고 이슈에 원인과 검증 결과를 남긴 뒤 닫습니다.

## 문서

- [docs/PIXEL_PARITY_REPORT.md](docs/PIXEL_PARITY_REPORT.md) — Linux CI 및 macOS 양 플랫폼 시각 정합성, 독립 외부 오라클 결과 및 릴리스 벤치마크
- [docs/QUALITY_QUEUE.md](docs/QUALITY_QUEUE.md) — 최하위 시각 품질 개선 큐 및 Round 3 해결 이력
- [docs/CORPUS_FEATURE_MATRIX.md](docs/CORPUS_FEATURE_MATRIX.md) — 추적 코퍼스 기능 × 샘플 커버리지 매트릭스 (74개 픽스처, 외부 54건, 15개 차원)
- [PROVENANCE.md](PROVENANCE.md) — 공개 명세 경계 및 추적 샘플 코퍼스 출처 고지
- [CHANGELOG.md](CHANGELOG.md) — 릴리스 변경 이력
- [CONTRIBUTING.md](CONTRIBUTING.md) — 기여 규칙 및 로컬 CI 검증 체크리스트
- [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md) — Contributor Covenant 2.1 커뮤니티 행동 강령
- [SECURITY.md](SECURITY.md) — 보안 모델 및 취약점 비공개 제보 안내
- [THIRD_PARTY.md](THIRD_PARTY.md) — 서드파티 의존성 고지 및 라이선스

## 라이선스

[Apache License, Version 2.0](LICENSE)으로 배포됩니다. 서드파티 의존성 라이선스는 [THIRD_PARTY.md](THIRD_PARTY.md)를 참고하세요.
