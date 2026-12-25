<p align="center">
  <img src="assets/hwp2x-logo.svg" width="80" alt="hwp2x">
</p>

<h1 align="center">hwp2x</h1>

<p align="center">
  순수 Rust &amp; WebAssembly로 구현한 고성능 클린룸 HWP 5.0 / HWP 3.x / HWPX / HML / PDF 문서 엔진.
</p>

<p align="center">
  <a href="https://github.com/AquilaXk/hwp2x/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/AquilaXk/hwp2x/actions/workflows/ci.yml/badge.svg?branch=main&style=flat-square"></a>
  <a href="https://github.com/AquilaXk/hwp2x/releases"><img alt="Release" src="https://img.shields.io/github/v/release/AquilaXk/hwp2x?include_prereleases&style=flat-square"></a>
  <a href="LICENSE"><img alt="License" src="https://img.shields.io/badge/license-Apache--2.0-blue?style=flat-square"></a>
</p>

<p align="center">
  <a href="#빠른-시작"><b>빠른 시작</b></a> ·
  <a href="#api-및-cli-개요"><b>API &amp; CLI</b></a> ·
  <a href="#벤치마크-및-시각적-정합성"><b>벤치마크</b></a> ·
  <a href="#아키텍처"><b>아키텍처</b></a> ·
  <a href="#문서"><b>문서</b></a> ·
  <a href="#버그-제보"><b>버그 제보</b></a> ·
  <a href="README.md">English</a> | <b>한국어</b>
</p>

`hwp2x`는 외부 C/C++ 의존성 및 코어 `unsafe` 코드 없는 단일 순수 Rust(Edition 2024) & WebAssembly 엔진으로 **HWP 5.0**, **HWP 3.x**, **HWPX (KS X 6101)**, **HML** 및 **PDF** 문서의 파싱, 변환, 편집, 검증, 병합, 포렌식, 고속 검색, 렌더링을 수행합니다 — **순수 코어 프로덕션 607,441 LOC**(**750개 `.rs` 파일, 총 921,172 LOC**, `wasm32` 안전, **2,009/2,009 자동 테스트 통과**, 네이티브 + `wasm32` **clippy 경고 0건**).

## 주요 특징

- **100% 클린룸 순수 Rust & WebAssembly (코어 `unsafe` 0건).** 공개 파일 포맷 표준(한컴 HWP 5.0 / 3.00, KS X 6101 / OWPML HWPX, HWPML 2.91, ISO 32000-1/2 PDF, PDF/A-2b/3b, PDF/UA-1, PDF/X-4, OASIS ODF 1.2 암호화, MS-WMF/EMF/EMF+, ECMA-376 OOXML DrawingML, OpenType GSUB/GPOS/USE/MATH, UAX #9/#14/#24/#29/#50/#51, W3C EPUB 3.3, WCAG 2.1)만을 바탕으로 독립 설계·구현했습니다. 네이티브와 `wasm32-unknown-unknown`을 모두 지원하며, 결정론적 WASM 안전 MS-CFB v3 라이터(`CleanCfbWriter`)와 포렌식 CFB 조각 모음기를 내장합니다.
- **무손실 포맷·암호화·포렌식 및 이기종 포맷 상호운용성 전면 지원.** HWP 5.0(`DocInfoSeal`/`UnknownPreservation`, `ViewText` AES-128-ECB, PBKDF2 + AES-128/256-CBC, 정밀 패처, CFB 슬랙/폴리글랏 포렌식 및 디프래그), HWPX(OASIS ODF 1.2 AES-128/256-CBC, `masterpage*.xml`, `Chart/*.xml`, 재현 가능 ZIP), HML(XXE/DTD/제어문자 손실 방지 사전 검사 및 `<BINDATASTORAGE>`), 레거시 HWP 3.x(128B DocInfo, KSSM 조합형 한글/KSC 5601 한자, 32종 제어문자)의 읽기·쓰기를 지원합니다. 순수 Rust PDF 1.4–1.7 임포트(`Flate`+PNG/TIFF, `LZW`, `ASCII85`, `RunLength`, `/XRef`/`/ObjStm`, `Editable`/`Fidelity`) 및 **DOCX / ODT / RTF / XeLaTeX / EPUB 3.3** 상호운용 내보내기를 제공합니다.
- **심층 한컴 조판, OpenType 셰이핑, 9개 렌더링/내보내기 백엔드 및 12-plane Paint IR v2.** 순수 Rust OpenType GSUB/GPOS/USE/인도계/아랍어/옛한글/MATH 셰이퍼, 가변 폰트(`gvar`/`COLR`/`sbix`/WOFF/WOFF2), Knuth-Plass 및 DP 페이지네이션, Active-Set QP 표 솔버, STR R-Tree 2D 부동 배치, 한컴 마이크로 타이포그래피(`aki`/`yakumono`, 광학 돌출, 금칙처리, 세로쓰기 `tategaki` + `tate-chu-yoko`, 덧말 Ruby, UAX #9 BiDi), 한컴 수식 v6.0 ↔ LaTeX / MathML / OMML / Typst / AsciiMath / SymPy, 80+ 프리셋 도형, WordArt-24/3D, SmartArt/Sugiyama DAG/BPMN, MS-WMF/EMF/EMF+, **18+ OOXML/OLE 및 3D·통계 차트 패밀리**를 구현했습니다. **9개 렌더링/내보내기 백엔드**를 구동합니다: SVG 2.0 중복제거, 타일 병렬 PNG / WebP-VP8L(`tiny-skia` + 256단계 AA + 16비트 HDR 컴포지터), 결정론적 PDF/A-UA-X4(TrueType/CFF CIDFontType2 서브세팅, `/Outlines`, `/OCG`, `/Annots`, 임포지션/타일링, 프리플라이트), HTML5 / EPUB 3.3, **`H2GPU1` WebGPU/WebGL2 바이너리 와이어**, Markdown, JSON, PlainText, DOCX/ODT/RTF/XeLaTeX 상호운용.
- **Query Optimizer v4 및 샤딩 코퍼스 검색.** Zero-copy `RecordCursor`, SWAR UTF-16LE 스캐닝, 리비전 키 기반 O(1) `LayoutCache`(**49,900×** 가속), **Query Optimizer v4**(Roaring BitSet, RadixTrie/초성 색인, W-TinyLFU 캐시, 선언형 **HQL**, Myers/BK-tree 퍼지 검색, ReDoS 안전 정규식, 구문/근접 BM25, `EXPLAIN`), **Sharded BM25F Block-Max WAND** 다중 문서 코퍼스 검색을 제공합니다.
- **WYSIWYG Editor Pro, CQRS 코어, 120+ 수식, AI/RAG, 42 CLI / 57 MCP / 105 `hwpctl` & npm SDK.** PieceTable/WAL 기반 트랜잭션 CQRS 코어, **WYSIWYG Editor Pro**(한글 IME 조합, 한컴 단축키, 한국어 맞춤법/띄어쓰기 린터, YATA/RGA CRDT + OT 동시편집), Kahn DAG 표 수식 엔진(**120+ 함수**, 피벗/조건부 서식), 샌드박스 `HwpScript` VM, 레이아웃 인지 **AI/RAG JSONL 청커**, 분리 런 안전 템플릿, Patience+Myers 3-way AST 디프/병합(`.h2mp`), 공문서/WCAG 2.1 자동 수정 및 SARIF 진단, **105개 `hwpctl` 액션**, **42개 CLI 서브커맨드**, **57개 MCP JSON-RPC 2.0 도구**, **54개 WASM `HwpDocument` 메서드 + 10개 무상태 WASM 파이프라인**, `@hwp2x/core@0.3.0`, `@hwp2x/editor@0.3.0`, `hwp2x-studio`를 포함합니다.

## 지원 포맷 및 출력

| 포맷 / 출력 | 읽기 | 쓰기 | 렌더링 | 표준 / 비고 |
| :--- | :---: | :---: | :---: | :--- |
| **HWP 5.0** (`.hwp`) | 지원 | 지원 | 지원 | 무손실 `DocInfoSeal`/`UnknownPreservation`; `ViewText` AES-128-ECB + PBKDF2/AES-CBC; CFB 포렌식 및 디프래그 |
| **HWP 3.x** (`.hwp`) | 지원 | 지원 | 지원 | 128B DocInfo, KSSM 조합형 한글 및 KSC 5601 한자, 32종 특수 제어, 표, 머리말/꼬리말 |
| **HWPX** (`.hwpx`, KS X 6101) | 지원 | 지원 | 지원 | 무손실 XML 보존, `masterpage*.xml`, `Chart/*.xml`; ODF 1.2 PBKDF2 + AES-128/256-CBC; 재현 가능 ZIP |
| **HML** (`.hml`, HWPML 2.91) | 지원 | 지원 | 지원 | 스타일·표·수식·그림·글상자 전체 파싱 + XXE/DTD/제어문자 손실 방지 사전 검사(`--allow-lossy`) |
| **PDF 1.4–2.0** (`.pdf`) | 지원 | 지원 | — | 순수 Rust 임포트(`Flate`/PNG/TIFF, `LZW`, `ASCII85`, `RunLength`, `XRef`/`ObjStm`, `/ToUnicode`, `Editable`/`Fidelity`); CIDFontType2/CFF 서브세팅 및 프리플라이트를 갖춘 결정론적 PDF/A-2b/3b, PDF/UA-1, PDF/X-4 내보내기 |
| **WMF / EMF / EMF+ / SVG / 차트** | 지원 | — | 지원 | 45+ WMF 옵코드, EMF/EMF+ 변환·경로·클립·그라데이션·알파, SVG 1.1/DXF 임포트; 18+ OOXML/OLE 및 3D·통계 차트 패밀리 |
| **SVG 2.0 / PNG / WebP-VP8L** | — | 지원 | 지원 | 중복 제거 SVG 2.0(`--debug-overlay`, `--text-as-paths`), 타일 병렬 `tiny-skia` PNG / WebP-VP8L, 지각 기반 `diff-visual` (SSIM/MS-SSIM/CIEDE2000) |
| **HTML5 / EPUB 3.3 / H2GPU1** | — | 지원 | 지원 | 고정·시맨틱 HTML5, W3C EPUB 3.3 OCF + MathML, 제로카피 `H2GPU1` WebGPU/WebGL2 및 Canvas2D 와이어 스트림 |
| **DOCX / ODT / RTF / XeLaTeX** | — | 지원 | — | 표·수식·`kotex`를 지원하는 클린룸 상호운용 내보내기(`interop-export` / MCP `hwp_export_{docx,odt,rtf,latex}`) |
| **Markdown / `doclang` / OTSL / RAG / JSON / Text** | `doclang` | 지원 | — | 구조화 Markdown, `doclang` DSL, OTSL 표, 계층형 RAG JSONL, Document IR, Paint IR v2, PlainText |

## 빠른 시작

요구 사양: Rust stable (Edition 2024). WASM 및 TypeScript SDK 빌드를 위해서는 `wasm32-unknown-unknown` 타깃, `wasm-bindgen-cli`, Node.js 22+가 필요합니다.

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

### Rust 크레이트

```toml
[dependencies]
hwp2x = { git = "https://github.com/AquilaXk/hwp2x" }
```

### WebAssembly & npm SDK (`@hwp2x/core`, `@hwp2x/editor`)

npm으로 바로 설치:

```bash
npm install @hwp2x/core
# 또는 3줄 임베드 웹 에디터 포함 설치:
npm install @hwp2x/editor @hwp2x/core
```

또는 소스에서 네이티브 CLI, WASM 번들, Node E2E, Studio 플레이그라운드, npm 패키지를 일괄 빌드:

```bash
./scripts/build_all.sh   # 네이티브 CLI(22.14 MiB), pkg/hwp2x_bg.wasm(3.01 MB gz), 20/20 Node E2E, Studio, @hwp2x/core, @hwp2x/editor
```

```ts
import {
  init,
  HwpDocument,
  queryHql,
  extractRagChunks,
  koreanLint,
  forensicsAudit,
  exportEpub3,
  convertEquationSyntax,
} from '@hwp2x/core';

await init();
const doc = HwpDocument.createSample();
doc.beginTransaction('fill');
doc.putFieldText('성명', '홍길동');
doc.commitTransaction();
const pdfBytes = doc.exportPdf(true);

// 무상태 WASM 파이프라인
const hql = queryHql(doc.exportHwpx(), 'SELECT text FROM paragraphs LIMIT 10');
const chunks = extractRagChunks(doc.exportHwpx(), 512);
const latex = convertEquationSyntax('a over b', 'eqedit', 'latex'); // \frac{a}{b}
```

```ts
import { createEditor } from '@hwp2x/editor';

const editor = await createEditor('#editor', { studioUrl: './hwp2x-studio/index.html' });
editor.putFieldText('성명', '홍길동');
const ragJsonl = await editor.requestRagJsonl(512);
```

### 내장 MCP 서버

```bash
./target/release/hwp2x mcp-serve   # stdio 기반 57개 JSON-RPC 2.0 도구 제공
```

## API 및 CLI 개요

Rust 코드에서 문서를 생성·조회·내보내기하는 예시:

```rust
use hwp2x::DocumentBuilder;

let core = DocumentBuilder::new()
    .title("분기 보고서")
    .heading(1, "요약")
    .paragraph("클린룸 HWP 5.0 / HWPX 문서 엔진.")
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
| `hwp2x info <file>` / `inspect <file>` / `capabilities` | 메타데이터, 고속 구조·BinData·검증 JSON 요약, 전체 엔진 기능 매니페스트 출력 |
| `hwp2x convert <in> -o <out>` / `import-pdf` | HWP 5.0/3.x/HWPX/HML 무손실 검사 변환 및 순수 Rust PDF 1.4–1.7 임포트 (`editable`\|`fidelity`) |
| `hwp2x export-svg` / `export-png` / `export-pdf` / `epub` | 중복 제거 SVG 2.0, 타일 병렬 PNG, 결정론적 PDF/A-UA-X4, W3C EPUB 3.3 내보내기 |
| `hwp2x interop-export <in> --format <fmt>` | `docx`, `odt`, `rtf`, `latex` (`kotex`), `epub` 클린룸 상호운용 내보내기 |
| `hwp2x hql` / `query` / `explain-query` / `corpus-search` | 선언형 HQL, Query Optimizer v4(Roaring/RadixTrie/W-TinyLFU), `EXPLAIN`, Sharded BM25F Block-Max WAND 코퍼스 검색 |
| `hwp2x rag` / `template` / `script` / `doclang` | 레이아웃 인지 RAG JSONL 청킹, 분리 런 안전 템플릿 치환, 샌드박스 `HwpScript` VM, `doclang`/OTSL |
| `hwp2x render-diff` / `diff-visual` / `diff-ast` / `merge` | 정확 픽셀 디프, 지각 기반 SSIM/MS-SSIM/GMSD/CIEDE2000 히트맵, Patience+Myers AST 디프(`.h2mp`), 3-way 병합 |
| `hwp2x validate` / `auto-fix` / `forensics` / `defrag` | 구조/공문서/WCAG 2.1 검증, 자동 수정, 바이너리/폴리글랏 포렌식, CFB 슬랙 조각 모음 |
| `hwp2x scan-threats` / `redact` / `sanitize` / `fill-fields` | 위협/PII/BiDi/프롬프트 인젝션 스캔, 마스킹, 정제, 누름틀 채우기 |
| `hwp2x bench` / `corpus-test` / `mcp-serve` | 마이크로 벤치마크, 병렬 코퍼스 테스트, **57개 도구** MCP JSON-RPC 2.0 stdio 서버 |

<details>
<summary>전체 42개 CLI 서브커맨드, 57개 MCP 도구 및 64개 WASM 내보내기 (54개 HwpDocument 메서드 + 10개 무상태 함수)</summary>

- **CLI (42개):** `capabilities`, `info`, `inspect`, `validate`, `dump`, `dump-pages`, `search`, `query`, `explain-query`, `hql`, `rag`, `template`, `auto-fix`, `forensics`, `epub`, `diff`, `diff-ast`, `render-diff`, `diff-visual`, `defrag`, `merge`, `scan-threats`, `script`, `corpus-search`, `interop-export`, `bench`, `redact`, `sanitize`, `corpus-test`, `doclang`, `export-html`, `export-md`, `to-markdown`, `to-html`, `export-svg`, `export-png`, `export-pdf`, `import-pdf`, `convert`, `fill-fields`, `init-sample`, `mcp-serve`.
- **MCP JSON-RPC 2.0 도구 (57개):** `hwp_info`, `hwp_search`, `hwp_fill_fields`, `hwp_validate`, `hwp_to_markdown`, `hwp_to_html`, `hwp_export_svg`, `hwp_export_png`, `hwp_export_pdf`, `hwp_import_pdf`, `hwp_open`, `hwp_doc_info`, `hwp_doc_search`, `hwp_doc_edit`, `hwp_doc_fill_fields`, `hwp_doc_recalc`, `hwp_doc_hwpctl`, `hwp_doc_save`, `hwp_doc_close`, `hwp_doclang_compile`, `hwp_doclang_export`, `hwp_export_otsl`, `hwp_export_html`, `hwp_export_markdown`, `hwp_merge_documents`, `hwp_scan_threats`, `hwp_redact_pii`, `hwp_query_advanced`, `hwp_explain_query`, `hwp_validate_accessibility`, `hwp_hit_test`, `hwp_table_formula_eval`, `hwp_extract_charts`, `hwp_inspect_lossless`, `hwp_render_diff`, `hwp_hql_query`, `hwp_rag_chunk`, `hwp_template_fill`, `hwp_auto_fix`, `hwp_forensics_audit`, `hwp_korean_lint`, `hwp_diff_documents`, `hwp_merge_three_way`, `hwp_export_epub3`, `hwp_export_docx`, `hwp_export_odt`, `hwp_export_rtf`, `hwp_export_latex`, `hwp_equation_convert`, `hwp_run_script`, `hwp_corpus_search`, `hwp_visual_diff`, `hwp_cfb_defrag`, `hwp_canonicalize`, `hwp_pdf_preflight`, `hwp_forms_extract`, `hwp_forms_fill`.
- **WASM `HwpDocument` 메서드 (54개):** 생성/로드(`new`, `create_blank`, `create_sample`, `compile_doclang`, `import_pdf`), 상태·트랜잭션(`revision`, `page_count`, `dirty_pages`, `begin_transaction`, `commit_transaction`, `rollback_transaction`, `undo_stack_summary`, `can_undo`, `can_redo`, `undo`, `redo`), 편집·`hwpctl`(`field_list_json`, `get_field_text`, `put_field_text`, `execute_command_json`, `run_hwpctl_action`), 대화형 좌표(`hit_test_point`, `caret_geometry`, `selection_rects`), 쿼리·검증·포렌식·AI(`info_json`, `search_json`, `query_advanced`, `explain_query`, `query_hql_json`, `extract_rag_jsonl`, `korean_lint_json`, `forensics_audit_json`, `auto_fix_json`, `auto_fix_hwpx`, `fill_template_json`, `fill_template_hwpx`, `diff_with_bytes_json`, `scan_threats`, `validate_json`, `validate_with_profile`), 렌더링·내보내기(`render_page_svg`, `get_page_layer_tree`, `render_page_gpu_wire`, `export_hwp`, `export_hwpx`, `export_pdf`, `export_epub3`, `export_doclang`, `export_otsl`, `export_html_fixed`, `export_html_semantic`, `export_markdown`, `to_markdown`, `to_html`).
- **무상태 WASM 파이프라인 (10개):** `query_hql_json`, `extract_rag_jsonl`, `korean_lint_json`, `forensics_audit_json`, `auto_fix_hwpx`, `export_epub3_bytes`, `convert_equation_syntax`, `render_page_gpu_wire`, `fill_template_hwpx`, `diff_documents_json`.

</details>

## 벤치마크 및 시각적 정합성

Wave 22 (`215fe1c`, `--release`, 96 DPI 시각 오라클, 픽셀 불일치 임계치 `<= 2.0%`) 실측 결과입니다. 상세 표는 [docs/PIXEL_PARITY_REPORT.md](docs/PIXEL_PARITY_REPORT.md)를 참고하세요.

| 검증 스위트 | 검증 결과 |
| :--- | :--- |
| **자동 Rust 테스트 (`cargo test --all-targets` + `--doc`)** | **2,009 / 2,009 PASS** (라이브러리 1,775 + 10개 통합 스위트 231 + 문서 테스트 3; 네이티브 + `wasm32` **clippy 경고 0건**) |
| **WASM 및 npm 패키지 E2E (`./scripts/build_all.sh`)** | **20 / 20 Node WASM E2E PASS**; `@hwp2x/core@0.3.0`(`3.0 MB` packed, 19개 파일) & `@hwp2x/editor@0.3.0`(`6.9 kB` packed, 5개 파일) Node 22 ESM 검증 통과 |
| **실제 문서 코퍼스 (`corpus-test --render-svg`)** | 비암호화 문서 **209 / 209**건 파싱·레이아웃·SVG 렌더링 성공 (**2.51초**, 암호화 2건 안전 스킵, **실패/패닉 0건**) |
| **한컴 뷰어 PDF 오라클 (20페이지 @ 96 DPI)** | **20 / 20 PASS** (`0.142% – 0.845%`, 평균 **`0.271%`**, 평균 SSIM **`0.9890`**, 페이지 수 100% 일치) |
| **실제 한컴 HWP5 ↔ HWPX 교차 쌍 (40쌍)** | **40 / 40 PASS** (평균 불일치율 **`0.052%`**, 평균 SSIM **`0.9988`**) |
| **자체 HWP5 ↔ HWPX 및 HWP5 → PDF → HWPX 라운드트립** | 자체 HWP5↔HWPX **`0.000%`** (SSIM **`1.0000`**); HWP5→PDF→HWPX **`1.817%`** (SSIM **`0.9374`**) |

릴리스 마이크로 벤치마크 (`hwp2x bench --iterations 100 biz_plan.hwp` — 실제 6페이지 33,792 B HWP 5.0 기준):

| 단계 | 릴리스 실측 시간 | 비고 |
| :--- | ---: | :--- |
| HWP 5.0 파싱 | **`6.15 ms`** | 전체 무손실 DocInfo/SecPr/원시 레코드 캡처 포함 |
| 콜드 페이지네이션 및 레이아웃 | **`3.50 ms`** | OpenType 셰이핑, 2D 부동/표 레이아웃 및 Paint IR v2 |
| 캐시 레이아웃 (`LayoutCache` O(1) 히트) | **`0.00007 ms`** | 콜드 대비 **49,900×** 가속 |
| 쿼리 (선형 스캔 → 역색인 + 캐시) | `296.16 µs` → **`1.75 µs`** | **168.8×** 가속 (`Query Optimizer v4`) |
| SVG 내보내기 (0페이지) | **`0.005 ms`** | 중복 제거 Paint IR v2 SVG (1,949 B) |
| 순수 Rust PNG 내보내기 (96 DPI) | **`13.87 ms`** | 안티앨리어싱 `tiny-skia` 래스터화 (56,038 B) |
| 결정론적 PDF 내보내기 (6페이지) | **`5.71 ms`** | SHA-256 바이트 완전 일치 검증 (988,154 B) |

## 설정

<details>
<summary>CLI 종료 코드, 렌더 프로파일, PDF 임포트 모드, Cargo 피처 및 릴리스 패키징</summary>

- **결정론적 CLI 종료 코드:**
  - `0`: 성공
  - `1`: I/O 또는 런타임 오류
  - `2`: 문서 검증 실패(`validate`) 또는 시각적 차이 임계치 초과(`render-diff` / `diff-visual`)
  - `3`: 미지원 기능 또는 비밀번호가 없는 암호화 문서
  - `4`: 손상되거나 유효하지 않은 문서 포맷
- **렌더 프로파일 (`RenderProfile`):** `Print`(인쇄·PDF·PNG 충실도를 위해 대화형 누름틀 안내 텍스트 숨김) 및 `Screen`(편집기용 필드 안내 유지).
- **PDF 임포트 프로파일 (`import-pdf --profile`):**
  - `editable`: 편집에 적합하도록 문단 흐름, 제목, 다단, 선형 표 그리드를 재구성합니다.
  - `fidelity`: 원본 좌표 배치와 시각적 정합성을 우선 보존합니다.
  - `PdfResourceProfile`로 페이지·객체·압축 해제 메모리 상한을 강제합니다.
- **Cargo 피처 플래그:**
  - `default = []`: 순수 Rust 네이티브 라이브러리 및 CLI 바이너리(`hwp2x`).
  - `wasm`: `wasm32-unknown-unknown`용 `wasm-bindgen`(`HwpDocument` + 무상태 JS/WASM 파이프라인) 바인딩 활성화.
- **검증된 릴리스 패키징 (`v0.3.0`):**
  - 네이티브 CLI (`target/release/hwp2x`): **22.14 MiB**
  - WebAssembly (`pkg/hwp2x_bg.wasm`): **3.01 MB** gzip (`9.96 MiB` 원본)
  - npm `@hwp2x/core@0.3.0`: **3.0 MB** packed (`19`개 파일)
  - npm `@hwp2x/editor@0.3.0`: **6.9 kB** packed (`5`개 파일)

</details>

## 아키텍처

`hwp2x`는 바이너리/XML 포맷 코덱, 무손실 통합 Document IR, 트랜잭션 CQRS 및 WYSIWYG 코어(`DocumentCore`), 순수 Rust OpenType 셰이핑·한컴 페이지네이션 엔진, 그리고 9개 렌더링·내보내기 백엔드를 구동하는 12-plane **Paint IR v2**(`PaintDocument`/`LayerNode`/`PaintCommand` + `PageLayerTree` v1 호환)로 계층화되어 있습니다. 캠페인 1–2(Wave 1–22)를 거쳐 코어 `unsafe` 0건 및 완전한 `wasm32` 안전성을 유지하면서 **순수 코어 프로덕션 607,441 LOC**(**750개 `.rs` 파일, 총 921,172 LOC**) 규모로 구현되었습니다.

<details>
<summary>모듈별 아키텍처 및 저장소 구조 (750개 Rust 파일, 순수 코어 프로덕션 607,441 LOC)</summary>

| 모듈 | 순수 프로덕션 LOC | 전체 `.rs` LOC | 파일 수 | 주요 역할 |
| :--- | ---: | ---: | ---: | :--- |
| `src/renderer/` | **297,646** | 475,834 | 399 | OpenType GSUB/GPOS/USE/MATH 셰이핑, Knuth-Plass/DP 레이아웃, Active-Set QP 표, STR R-Tree 부동 배치, 수식 v6.0, 도형/WordArt/SmartArt, SVG 2.0/PNG/WebP/PDF-A-UA-X4/HTML5/EPUB 3.3, 임포지션·프리프레스 |
| `src/document_core/` | **99,726** | 134,568 | 112 | CQRS 트랜잭션, PieceTable/WAL, WYSIWYG Editor Pro(한글 IME/린터/CRDT/OT), Query Optimizer v4(Roaring/RadixTrie/W-TinyLFU/HQL/BM25F WAND), 120+ 수식, `HwpScript` VM, RAG 청커, 105 `hwpctl`, Patience+Myers 디프/병합 |
| `src/parser/` | **48,231** | 63,595 | 50 | 무손실 HWP 5.0(CFB 포렌식/복구 및 암호화), HWP 3.x(32종 제어 및 조합형/한자), HWPX(ODF 암호화), HML 2.x |
| `src/paint/` | **30,348** | 44,333 | 30 | 12-plane Paint IR v2(`PaintDocument`/`LayerNode`/`PaintCommand`), `H2GPU1` WebGPU/WebGL2 와이어, Retained Merkle Scene/SAH BVH, 256×256 TileGrid, Skyline GlyphAtlas, `PageLayerTree` v1 호환 |
| `src/serializer/` | **29,195** | 41,073 | 45 | WASM 안전 MS-CFB v3 라이터(`CleanCfbWriter`), CFB 디프래그, 정밀 HWP5/HWPX 패처, 재현 가능 ZIP/LZ4, 무손실 HWP 5.0/HWPX/HML/HWP 3.x 저장 |
| `src/model/` | **23,691** | 34,644 | 21 | 무손실 Document IR(`LosslessDocument`, `DocInfoSeal`, `UnknownPreservation`, 18종 테두리, 표·도형·구역·양식 개체) |
| `src/ooxml_chart/` | **21,194** | 28,853 | 22 | 18+ OOXML/OLE, 3D 및 통계 차트 패밀리, Wilkinson 눈금, 회귀/추세선, 테마/HSL 변환, XML 패처 |
| `src/emf/` | **20,126** | 25,807 | 23 | MS-WMF(45+ 옵코드), MS-EMF, EMF+ GDI 벡터 엔진, SVG 1.1/DXF/EPS/PDF 벡터 코덱 및 256 ROP3 블릿 |
| `src/interop/` | **10,051** | 11,863 | 7 | 클린룸 DOCX, ODT, RTF, XeLaTeX(`kotex`), EPUB 3.3 상호운용 내보내기 |
| `src/pdf_import/` | **8,214** | 10,465 | 8 | 순수 Rust PDF 1.4–1.7 파서(`Flate`/PNG/TIFF, `LZW`, `ASCII85`, `RunLength`, `XRef`/`ObjStm`), 인터프리터 및 재구성기 |
| `src/validator/` | **7,207** | 9,670 | 11 | 구조, KS X 6101 스키마, 공문서(`public-official`), WCAG 2.1 접근성(`accessibility`), 자동 수정 및 SARIF 진단 |
| `src/dx/` | **5,392** | 7,066 | 6 | 고수준 DX 파사드, 분리 런 안전 템플릿 엔진, 빌더 및 진단 헬퍼 |
| `src/*.rs` *(루트)* | **3,413** | 3,764 | 5 | 42개 서브커맨드 `main.rs` CLI, 64개 내보내기 `wasm_api.rs`, `units.rs`, `error.rs`, `lib.rs` |
| `src/mcp/` | **3,007** | 3,632 | 1 | 내장 MCP JSON-RPC 2.0 stdio 서버 (57개 도구) |
| **코어 엔진 합계 (`src/`)** | **607,441** | **895,167** | **740** | 코어 `unsafe` 0건, `wasm32` 안전, 외부 C/C++ 의존성 0건 |
| `tests/` | — | **26,005** | **10** | 10개 통합 및 캠페인 1–2 회귀 테스트 스위트 (**231개 통합 테스트**) |
| **전체 합계 (`.rs`)** | **607,441** | **921,172** | **750** | **2,009 / 2,009 테스트 통과**, 네이티브 + `wasm32` clippy 경고 0건 |

</details>

## 문서

- [docs/CLEANROOM_SPEC.md](docs/CLEANROOM_SPEC.md) — 클린룸 설계 원칙 및 서브시스템 기능 매트릭스
- [docs/PIXEL_PARITY_REPORT.md](docs/PIXEL_PARITY_REPORT.md) — Wave 22 시각적 픽셀 디프 오라클 표, 211개 코퍼스 및 릴리스 벤치마크
- [docs/CLEANROOM_AUDIT.md](docs/CLEANROOM_AUDIT.md) — 클린룸 출처 검증, 모듈별 LOC 집계, 의존성 감사 및 릴리스 승인
- [CHANGELOG.md](CHANGELOG.md) — 변경 이력 (`0.3.0` 캠페인 1–2 Wave 1–22)
- [CONTRIBUTING.md](CONTRIBUTING.md) — 클린룸 기여 규칙 및 로컬 CI 검증 체크리스트
- [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md) — Contributor Covenant 2.1 커뮤니티 행동 강령
- [SECURITY.md](SECURITY.md) — 보안 모델 및 취약점 비공개 제보 안내
- [THIRD_PARTY.md](THIRD_PARTY.md) — 서드파티 Rust 및 TypeScript 의존성 라이선스 고지

## 버그 제보

이 저장소는 개인 오픈소스 프로젝트입니다. **GitHub Issues는 재현 가능한 버그 제보 전용**으로만 운영합니다(크래시, 파싱/직렬화 오류, 렌더링 회귀, CLI/WASM/MCP 결함). 버그를 발견한 경우 [Bug Report 템플릿](https://github.com/AquilaXk/hwp2x/issues/new?template=bug_report.yml)([`.github/ISSUE_TEMPLATE/bug_report.yml`](.github/ISSUE_TEMPLATE/bug_report.yml))을 통해 제보해 주세요.

## 라이선스

[Apache License, Version 2.0](LICENSE)으로 배포됩니다. 서드파티 의존성 라이선스는 [THIRD_PARTY.md](THIRD_PARTY.md)를 참고하세요.
