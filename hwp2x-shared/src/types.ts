export type ReplayPlane = 'background' | 'behindText' | 'body' | 'inFrontOfText';

export interface ColorRef {
  r: number;
  g: number;
  b: number;
}

export type PathCmd =
  | { c: 'moveTo'; x: number; y: number }
  | { c: 'lineTo'; x: number; y: number }
  | { c: 'quadTo'; x1: number; y1: number; x: number; y: number }
  | { c: 'curveTo'; x1: number; y1: number; x2: number; y2: number; x: number; y: number }
  | { c: 'close' };

export type PaintOp =
  | { op: 'fillRect'; x: number; y: number; width: number; height: number; color: ColorRef }
  | {
      op: 'strokeLine';
      x1: number;
      y1: number;
      x2: number;
      y2: number;
      width: number;
      color: ColorRef;
      style: string;
    }
  | {
      op: 'drawEllipse';
      cx: number;
      cy: number;
      rx: number;
      ry: number;
      fill?: ColorRef | null;
      stroke?: ColorRef | null;
      stroke_width: number;
    }
  | { op: 'fillPath'; cmds: PathCmd[]; color: ColorRef }
  | { op: 'strokePath'; cmds: PathCmd[]; width: number; color: ColorRef }
  | {
      op: 'drawImage';
      x: number;
      y: number;
      width: number;
      height: number;
      mime: string;
      data_base64: string;
    }
  | {
      op: 'textRun';
      x: number;
      y: number;
      text: string;
      font_family: string;
      font_size_px: number;
      bold: boolean;
      italic: boolean;
      underline: boolean;
      strikeout: boolean;
      color: ColorRef;
      width_px: number;
    }
  | {
      op: 'debugBox';
      x: number;
      y: number;
      width: number;
      height: number;
      label: string;
      is_table: boolean;
    };

export interface PaintLayer {
  plane: ReplayPlane;
  ops: PaintOp[];
}

export interface PageLayerTree {
  schemaVersion: number;
  revision: number;
  pageIndex: number;
  widthPx: number;
  heightPx: number;
  layers: PaintLayer[];
  debugOps: PaintOp[];
}

export interface DocumentInfo {
  format: string;
  version: string;
  title: string;
  author: string;
  section_count: number;
  paragraph_count: number;
  table_count: number;
  equation_count: number;
  field_count: number;
  font_names: string[];
  page_width_mm: number;
  page_height_mm: number;
  unsupported_elements: string[];
}

export interface SearchHit {
  section: number;
  paragraph: number;
  location: string;
  table_cell: [number, number, number] | null;
  char_offset: number;
  snippet: string;
}

export interface ScoredSearchHit {
  hit: SearchHit;
  score: number;
}

export type ValidationProfileName =
  | 'default'
  | 'structural'
  | 'public-official'
  | 'accessibility'
  | 'comprehensive';

export interface ValidationFinding {
  rule_id: string;
  severity: 'error' | 'warning' | 'info';
  location: string;
  message: string;
  suggestion?: string | null;
}

export interface ValidationReport {
  profile: string;
  valid: boolean;
  error_count: number;
  warning_count: number;
  info_count: number;
  findings: ValidationFinding[];
}

export interface CaretPos {
  section: number;
  paragraph: number;
  charOffset: number;
}

export interface CaretRect {
  pageIdx: number;
  x: number;
  y: number;
  width: number;
  height: number;
  baselineY: number;
}

export interface SelectionRect {
  pageIndex: number;
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface UndoFrameSummary {
  index: number;
  label: string;
  revisionBefore: number;
  revisionAfter: number;
  commandCount: number;
  isDelta: boolean;
}

export type ThreatSeverity = 'info' | 'low' | 'medium' | 'high' | 'critical';

export type ThreatCategory =
  | 'hiddenText'
  | 'promptInjection'
  | 'unicodeBidi'
  | 'unicodeSteganography'
  | 'piiLeak'
  | 'embeddedScript'
  | 'macroOrOle'
  | 'suspiciousLink';

export interface ThreatFinding {
  category: ThreatCategory;
  severity: ThreatSeverity;
  location: string;
  description: string;
  evidence: string;
}

export type PiiKind =
  | 'koreanRrn'
  | 'koreanBrn'
  | 'phoneNumber'
  | 'email'
  | 'creditCard'
  | 'iban'
  | 'ipv4';

export interface PiiMatch {
  kind: PiiKind;
  location: string;
  matchedText: string;
  maskedPreview: string;
}

export interface ThreatReport {
  riskScore: number;
  threatCount: number;
  findings: ThreatFinding[];
  piiMatches: PiiMatch[];
  summary: string;
}

export interface ExplainNode {
  operator: string;
  predicate: string;
  estimated_rows: number;
  actual_rows?: number | null;
  selectivity: number;
  estimated_cost: number;
  index_hits: number;
  children: ExplainNode[];
}

export interface ExplainPlan {
  index_revision: number;
  total_entries: number;
  cache_hit: boolean;
  rewritten_predicate: string;
  estimated_total_cost: number;
  estimated_rows: number;
  actual_rows?: number | null;
  index_hits: number;
  elapsed_us?: number | null;
  root: ExplainNode;
}

export interface AdvancedQueryInput {
  query?: Record<string, unknown>;
  contains?: string;
  token?: string;
  regex?: string;
  section?: number;
  inTable?: boolean;
  hasEquation?: boolean;
  bold?: boolean;
  italic?: boolean;
  font?: string;
  onPage?: number;
  bm25?: boolean;
  limit?: number;
  offset?: number;
}

export interface QueryResult {
  hits: SearchHit[];
  scored_hits: ScoredSearchHit[];
  plan: Record<string, unknown>;
  elapsed_us: number;
  cache_hit: boolean;
}

export interface WasmHwpDocumentLike {
  revision(): number | bigint;
  pageCount(): number;
  dirtyPages?(): Uint32Array;
  infoJson(): string;
  searchJson(query: string): string;
  fieldListJson(): string;
  getFieldText(name: string): string | undefined;
  putFieldText(name: string, text: string): void;
  executeCommandJson(cmdJson: string): void;
  runHwpCtlAction(action: string, paramsJson?: string): boolean;
  beginTransaction?(label: string): void;
  commitTransaction?(): boolean;
  rollbackTransaction?(): boolean;
  undoStackSummary?(): string;
  canUndo?(): boolean;
  canRedo?(): boolean;
  undo(): boolean;
  redo(): boolean;
  hitTestPoint?(page: number, x: number, y: number): string | undefined;
  caretGeometry?(section: number, para: number, offset: number): string | undefined;
  selectionRects?(
    s1: number,
    p1: number,
    o1: number,
    s2: number,
    p2: number,
    o2: number
  ): string;
  exportDoclang?(): string;
  exportOtsl?(): string;
  exportHtmlFixed?(): string;
  exportHtmlSemantic?(): string;
  exportMarkdown?(): string;
  toMarkdown(): string;
  toHtml(includeCss: boolean): string;
  scanThreats?(): string;
  validateJson(profileName: string): string;
  validateWithProfile?(profile: string): string;
  queryAdvanced?(queryJson: string): string;
  explainQuery?(queryJson: string): string;
  renderPageSvg(pageIndex: number, debugOverlay: boolean): string;
  getPageLayerTree(pageIndex: number): string;
  exportHwp(): Uint8Array;
  exportHwpx(): Uint8Array;
  exportPdf(textAsPaths: boolean): Uint8Array;
  queryHqlJson?(hql: string): string;
  extractRagJsonl?(maxTokens: number): string;
  koreanLintJson?(): string;
  forensicsAuditJson?(): string;
  autoFixJson?(): string;
  autoFixHwpx?(): Uint8Array;
  exportEpub3?(): Uint8Array;
  renderPageGpuWire?(pageIndex: number): Uint8Array;
  fillTemplateJson?(varsJson: string): string;
  fillTemplateHwpx?(varsJson: string): Uint8Array;
  diffWithBytesJson?(otherBytes: Uint8Array): string;
}

// ===========================================================================
// Campaign 2 Flagship Type Definitions
// ===========================================================================

export interface QueryResultV4 {
  hits: SearchHit[];
  scored_hits: ScoredSearchHit[];
  total_matched: number;
  elapsed_us?: number;
  cache_hit?: boolean;
  [key: string]: unknown;
}

export interface HqlExecutionResult {
  query: Record<string, unknown>;
  compiled_expr: Record<string, unknown> | string;
  result: QueryResultV4 | null;
  explain: Record<string, unknown> | null;
  explain_analyze: Record<string, unknown> | null;
  fuzzy_expansions: Array<[string, number, string[]]>;
}

export type RagChunkKind =
  | { type: 'prose' }
  | { type: 'table' }
  | { type: 'tablePart'; part_index: number; total_parts: number }
  | { type: 'equation' }
  | { type: 'mixed' };

export interface RagSourceSpan {
  sectionIdx: number;
  paraIdx: number;
  charStart: number;
  charEnd: number;
}

export interface RagChunk {
  id: string;
  chunkIndex: number;
  kind: RagChunkKind;
  breadcrumb: string[];
  breadcrumbPath: string;
  text: string;
  rawText: string;
  tokenEstimate: number;
  sectionIdx: number;
  paraStart: number;
  paraEnd: number;
  spans: RagSourceSpan[];
  hasOverlap: boolean;
  tableHeaderRepeated: boolean;
  metadata?: Record<string, string>;
}

export type LintSeverity = 'error' | 'warning' | 'style';

export type LintCategory =
  | 'spacingDependentNoun'
  | 'spacingCounter'
  | 'spacingAuxiliaryVerb'
  | 'spellingConfusable'
  | 'punctuation';

export interface QuickFix {
  title: string;
  replacement: string;
  byteStart: number;
  byteEnd: number;
}

export interface LintDiagnostic {
  id: number;
  ruleCode: string;
  category: LintCategory;
  severity: LintSeverity;
  path: Record<string, unknown>;
  byteStart: number;
  byteEnd: number;
  charStart: number;
  charEnd: number;
  originalText: string;
  messageKo: string;
  explanationKo: string;
  quickFixes: QuickFix[];
}

export type ForensicsRiskSeverity = 'Info' | 'Low' | 'Medium' | 'High' | 'Critical';

export type ForensicsFindingCategory =
  | 'CompressionBomb'
  | 'XmlInjection'
  | 'EmbeddedExploit'
  | 'PolyglotPayload'
  | 'RecordHeaderAttack'
  | 'ContainerCorruption'
  | 'DrmProtection'
  | 'PrivacyLeak'
  | 'LegacyEncoding'
  | 'EntropyAnomaly';

export type ForensicsVerdict =
  | 'Clean'
  | 'Informational'
  | 'Suspicious'
  | 'HighRisk'
  | 'MaliciousOrExploit';

export interface ForensicFinding {
  id: string;
  severity: ForensicsRiskSeverity;
  category: ForensicsFindingCategory;
  title: string;
  detail: string;
  offset?: number;
  length?: number;
  stream_path?: string;
  recommendation: string;
  evidence_hex?: string;
  tags?: string[];
}

export interface ThreatScoreSummary {
  total_findings: number;
  raw_score: number;
  risk_index: number;
  verdict: ForensicsVerdict;
  info_count: number;
  low_count: number;
  medium_count: number;
  high_count: number;
  critical_count: number;
  by_category: Record<string, number>;
}

export interface ForensicsReport {
  container_kind: string | { PolyglotHybrid: { primary: unknown; embedded: string[] } };
  input_size: number;
  sha256_hex: string;
  overall_entropy: number;
  findings: ForensicFinding[];
  risk_summary: ThreatScoreSummary;
  security_analysis?: Record<string, unknown>;
  carve_report?: Record<string, unknown>;
  drm_report?: Record<string, unknown>;
  privacy_audit?: Record<string, unknown>;
  legacy_probe?: Record<string, unknown>;
}

export interface AppliedFix {
  rule_id: string;
  category: string;
  location: string;
  description: string;
}

export interface AutoFixReport {
  fixes: AppliedFix[];
  styles_compacted: number;
}

export type EquationSyntaxFormat =
  | 'eqedit'
  | 'hancom'
  | 'latex'
  | 'typst'
  | 'asciimath'
  | 'sympy'
  | 'mathml'
  | 'mathml-inline';

export type EquationSourceSyntaxFormat = EquationSyntaxFormat | 'omml';

export interface GpuWireSectionEntry {
  kind: number;
  byteOffset: number;
  byteLen: number;
  elementCount: number;
}

export interface GpuWireHeader {
  magic: string;
  version: number;
  flags: number;
  pageIndex: number;
  revision: bigint;
  sectionCount: number;
  crc32: number;
  viewportWidth: number;
  viewportHeight: number;
  devicePixelRatio: number;
  atlasPageWidth: number;
  atlasPageHeight: number;
  atlasGeneration: bigint;
  culledCommandCount: number;
  sections: GpuWireSectionEntry[];
}

export type TemplateVars = Record<string, unknown>;

export interface TemplateReport {
  replacedKeys: string[];
  variablesBound: number;
  clonedRows: number;
  blocksRepeated: number;
  replacedImages: number;
  recalculatedFormulas: number;
  fieldsBound: number;
  unresolvedPlaceholders: string[];
  diagnostics: Array<Record<string, unknown>>;
}

export interface DiffStats {
  sections_added: number;
  sections_removed: number;
  sections_modified: number;
  paragraphs_inserted: number;
  paragraphs_deleted: number;
  paragraphs_moved: number;
  paragraphs_replaced: number;
  paragraphs_modified: number;
  runs_inserted: number;
  runs_deleted: number;
  runs_text_edited: number;
  runs_style_changed: number;
  runs_replaced: number;
  table_rows_inserted: number;
  table_rows_deleted: number;
  table_rows_moved: number;
  table_cols_inserted: number;
  table_cols_deleted: number;
  table_cells_modified: number;
  table_merges_changed: number;
  char_shapes_upserted: number;
  para_shapes_upserted: number;
  border_fills_upserted: number;
  styles_upserted: number;
  fonts_upserted: number;
  bin_data_upserted: number;
  metadata_fields_changed: number;
  page_setups_changed: number;
  headers_footers_changed: number;
  total_ops: number;
}

export interface DocPatch {
  schema_version: number;
  base_hash: number[];
  target_hash: number[];
  base_semantic_hash: number[];
  target_semantic_hash: number[];
  description: string;
  ops: Array<Record<string, unknown>>;
  stats: DiffStats;
}

