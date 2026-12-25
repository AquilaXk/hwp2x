import {
  parseRagJsonl,
  type DocPatch,
  type EquationSourceSyntaxFormat,
  type EquationSyntaxFormat,
  type ForensicsReport,
  type HqlExecutionResult,
  type LintDiagnostic,
  type RagChunk,
  type TemplateVars,
} from '../../../hwp2x-shared/src/index.js';

import {
  auto_fix_hwpx,
  convert_equation_syntax,
  diff_documents_json,
  export_epub3_bytes,
  extract_rag_jsonl,
  fill_template_hwpx,
  forensics_audit_json,
  korean_lint_json,
  query_hql_json,
  render_page_gpu_wire,
} from '../pkg/hwp2x.js';

export {
  replayPageLayerTree,
  createHwpCtl,
  parseGpuWireHeader,
  parseRagJsonl,
  H2GPU1_MAGIC,
  H2GPU1_HEADER_SIZE,
  H2GPU1_META_SIZE,
  H2GPU1_SECTION_ENTRY_SIZE,
} from '../../../hwp2x-shared/src/index.js';

export type {
  AdvancedQueryInput,
  AppliedFix,
  AutoFixReport,
  CaretPos,
  CaretRect,
  ColorRef,
  DiffStats,
  DocPatch,
  DocumentInfo,
  EquationSourceSyntaxFormat,
  EquationSyntaxFormat,
  ExplainNode,
  ExplainPlan,
  ForensicFinding,
  ForensicsFindingCategory,
  ForensicsReport,
  ForensicsRiskSeverity,
  ForensicsVerdict,
  GpuWireHeader,
  GpuWireSectionEntry,
  HqlExecutionResult,
  HwpCtlBridge,
  JsParameterSet,
  LintCategory,
  LintDiagnostic,
  LintSeverity,
  PageLayerTree,
  PaintLayer,
  PaintOp,
  PathCmd,
  PiiKind,
  PiiMatch,
  QueryResult,
  QueryResultV4,
  QuickFix,
  RagChunk,
  RagChunkKind,
  RagSourceSpan,
  ReplayPlane,
  ScoredSearchHit,
  SearchHit,
  SelectionRect,
  TemplateReport,
  TemplateVars,
  ThreatCategory,
  ThreatFinding,
  ThreatReport,
  ThreatScoreSummary,
  ThreatSeverity,
  UndoFrameSummary,
  ValidationFinding,
  ValidationProfileName,
  ValidationReport,
  WasmHwpDocumentLike,
} from '../../../hwp2x-shared/src/index.js';

export {
  default as init,
  HwpDocument,
  query_hql_json,
  extract_rag_jsonl,
  korean_lint_json,
  forensics_audit_json,
  auto_fix_hwpx,
  export_epub3_bytes,
  convert_equation_syntax,
  render_page_gpu_wire,
  fill_template_hwpx,
  diff_documents_json,
} from '../pkg/hwp2x.js';

/** Execute a declarative HQL query against raw HWP/HWPX/HML document bytes. */
export function queryHql(bytes: Uint8Array, hql: string): HqlExecutionResult {
  return JSON.parse(query_hql_json(bytes, hql)) as HqlExecutionResult;
}

/** Extract layout-aware hierarchical RAG chunks as raw newline-delimited JSON (JSONL). */
export function extractRagJsonl(bytes: Uint8Array, maxTokens = 512): string {
  return extract_rag_jsonl(bytes, maxTokens);
}

/** Extract layout-aware hierarchical RAG chunks as typed `RagChunk[]`. */
export function extractRagChunks(bytes: Uint8Array, maxTokens = 512): RagChunk[] {
  return parseRagJsonl(extract_rag_jsonl(bytes, maxTokens));
}

/** Run the Korean orthography & spacing linter on raw document bytes. */
export function koreanLint(bytes: Uint8Array): LintDiagnostic[] {
  return JSON.parse(korean_lint_json(bytes)) as LintDiagnostic[];
}

/** Run binary forensics, polyglot security, DRM, and privacy audit on raw bytes. */
export function forensicsAudit(bytes: Uint8Array): ForensicsReport {
  return JSON.parse(forensics_audit_json(bytes)) as ForensicsReport;
}

/** Auto-fix structural, geometric, security, and style issues and return HWPX bytes. */
export function autoFixHwpx(bytes: Uint8Array): Uint8Array {
  return auto_fix_hwpx(bytes);
}

/** Export a document directly into a W3C EPUB 3.3 OCF ZIP package. */
export function exportEpub3(bytes: Uint8Array): Uint8Array {
  return export_epub3_bytes(bytes);
}

/** Convert an equation expression between Hancom EqEdit, LaTeX, Typst, AsciiMath, SymPy, and MathML. */
export function convertEquationSyntax(
  input: string,
  from: EquationSourceSyntaxFormat,
  to: EquationSyntaxFormat
): string {
  return convert_equation_syntax(input, from, to);
}

/** Compile a page scene tree into a zero-copy `H2GPU1` binary wire buffer for WebGPU/WebGL2. */
export function renderPageGpuWire(bytes: Uint8Array, pageIndex = 0): Uint8Array {
  return render_page_gpu_wire(bytes, pageIndex);
}

/** Fill a split-run-safe HWP/HWPX/HML template with variables and return rendered HWPX bytes. */
export function fillTemplateHwpx(templateBytes: Uint8Array, vars: TemplateVars): Uint8Array {
  return fill_template_hwpx(templateBytes, JSON.stringify(vars));
}

/** Compute a structural operational semantic diff (`DocPatch` / `H2MP`) between two documents. */
export function diffDocuments(bytesA: Uint8Array, bytesB: Uint8Array): DocPatch {
  return JSON.parse(diff_documents_json(bytesA, bytesB)) as DocPatch;
}
