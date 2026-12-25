import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import path from 'node:path';
import init, {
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

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const wasmBytes = readFileSync(path.resolve(__dirname, '../pkg/hwp2x_bg.wasm'));

await init({ module_or_path: wasmBytes });

// 1. Create sample document in WASM
const doc = HwpDocument.createSample();
assert.equal(doc.pageCount(), 1);
const info = JSON.parse(doc.infoJson());
assert.equal(info.table_count, 1);
assert.equal(info.equation_count, 1);
assert.equal(info.field_count, 2);

// 2. Field API & hwpctl actions in WASM
assert.equal(doc.getFieldText('성명'), '홍길동');
doc.putFieldText('성명', '박와즘');
assert.equal(doc.getFieldText('성명'), '박와즘');

const ok = doc.runHwpCtlAction('MoveDocEnd');
assert.equal(ok, true);
assert.equal(doc.runHwpCtlAction('BreakPara'), true);
assert.equal(
  doc.runHwpCtlAction(
    'InsertText',
    JSON.stringify({ set_id: 'InsertText', items: { Text: 'WASM에서 추가된 본문' } })
  ),
  true
);
assert.ok(doc.toMarkdown().includes('WASM에서 추가된 본문'));

// 3. Undo / Redo in WASM
assert.equal(doc.undo(), true);
assert.ok(!doc.toMarkdown().includes('WASM에서 추가된 본문'));
assert.equal(doc.redo(), true);
assert.ok(doc.toMarkdown().includes('WASM에서 추가된 본문'));

// 4. Paint IR v1 + SVG + PDF exports in WASM
const tree = JSON.parse(doc.getPageLayerTree(0));
assert.equal(tree.schemaVersion, 1);
assert.equal(tree.layers.length, 4);

const svg = doc.renderPageSvg(0, true);
assert.ok(svg.includes('<svg '));
assert.ok(svg.includes('data-plane="debug-overlay"'));

const pdfBytes = doc.exportPdf(false);
assert.ok(Buffer.from(pdfBytes).subarray(0, 8).toString('ascii') === '%PDF-1.4');

// 5. Binary HWP 5.0 & HWPX roundtrip inside WASM
const hwpBytes = doc.exportHwp();
const reparsedHwp = new HwpDocument(hwpBytes);
assert.equal(reparsedHwp.getFieldText('성명'), '박와즘');

const hwpxBytes = doc.exportHwpx();
const reparsedHwpx = new HwpDocument(hwpxBytes);
assert.equal(reparsedHwpx.getFieldText('성명'), '박와즘');

// 6. DVC validation in WASM
const valReport = JSON.parse(doc.validateJson('public-official'));
assert.equal(valReport.valid, true);

// 7. DocLang compile / export & OTSL table export in WASM
const dlSrc = [
  '---',
  'title: WASM DocLang Report',
  'author: CleanRoom',
  '---',
  '# Quarterly Summary',
  '',
  'Contact security@example.com for budget review.',
  '',
  '| Dept | Budget |',
  '| --- | --- |',
  '| Core | 120 |',
  '| Render | 80 |',
].join('\n');
const dlDoc = HwpDocument.compileDoclang(dlSrc);
assert.ok(dlDoc.pageCount() >= 1);
const exportedDl = dlDoc.exportDoclang();
assert.ok(exportedDl.includes('Quarterly Summary'));
const otslTables = JSON.parse(dlDoc.exportOtsl());
assert.equal(otslTables.length, 1);
assert.ok(otslTables[0].includes('<fcel>'));

// 8. HTML5 Fixed/Semantic & GFM Markdown exports in WASM
const htmlFixed = dlDoc.exportHtmlFixed();
assert.ok(htmlFixed.includes('<!DOCTYPE html>'));
assert.ok(htmlFixed.includes('<svg'));

const htmlSemantic = dlDoc.exportHtmlSemantic();
assert.ok(htmlSemantic.includes('<!DOCTYPE html>'));
assert.ok(htmlSemantic.includes('<table'));

const gfmMd = dlDoc.exportMarkdown();
assert.ok(gfmMd.includes('Quarterly Summary'));
assert.ok(gfmMd.includes('|'));

// 9. Security Threat / PII Scan & Accessibility / Comprehensive Validation in WASM
const threats = JSON.parse(dlDoc.scanThreats());
assert.ok(Array.isArray(threats.piiMatches));
assert.ok(threats.piiMatches.length >= 1, 'expected email PII match');

const a11yReport = JSON.parse(dlDoc.validateWithProfile('accessibility'));
assert.equal(a11yReport.profile, 'accessibility');
assert.ok(typeof a11yReport.valid === 'boolean');

const compReport = JSON.parse(dlDoc.validateWithProfile('comprehensive'));
assert.equal(compReport.profile, 'comprehensive');

// 10. Interactive Hit-Testing, Caret Geometry, Selection Rects & Dirty Pages in WASM
const caretJson = dlDoc.caretGeometry(0, 0, 0);
assert.ok(caretJson, 'expected caret geometry for (0,0,0)');
const caretRect = JSON.parse(caretJson);
assert.equal(caretRect.pageIdx, 0);
assert.ok(caretRect.height > 0);

const hitJson = dlDoc.hitTestPoint(0, caretRect.x + 1, caretRect.y + caretRect.height * 0.5);
assert.ok(hitJson, 'expected hitTestPoint to resolve near caret');
const hitPos = JSON.parse(hitJson);
assert.equal(hitPos.section, 0);

const selRects = JSON.parse(dlDoc.selectionRects(0, 0, 0, 0, 0, 5));
assert.ok(Array.isArray(selRects));
assert.ok(selRects.length >= 1);

const dirtyBefore = Array.from(dlDoc.dirtyPages());
assert.ok(Array.isArray(dirtyBefore));

// 11. Transactions (begin / commit / rollback) & Undo Stack Summary in WASM
const revBeforeTx = dlDoc.revision();
dlDoc.beginTransaction('batch-edit');
dlDoc.executeCommandJson(
  JSON.stringify({
    InsertParagraph: { section: 0, index: 1, text: 'Transaction paragraph A' },
  })
);
dlDoc.executeCommandJson(
  JSON.stringify({
    InsertParagraph: { section: 0, index: 2, text: 'Transaction paragraph B' },
  })
);
assert.equal(dlDoc.commitTransaction(), true);
assert.ok(dlDoc.revision() > revBeforeTx);
assert.ok(dlDoc.exportMarkdown().includes('Transaction paragraph A'));

const undoFrames = JSON.parse(dlDoc.undoStackSummary());
assert.ok(undoFrames.length >= 1);
assert.equal(undoFrames[undoFrames.length - 1].label, 'batch-edit');
assert.equal(undoFrames[undoFrames.length - 1].commandCount, 2);

const revBeforeRollback = dlDoc.revision();
dlDoc.beginTransaction('rolled-back-edit');
dlDoc.executeCommandJson(
  JSON.stringify({
    InsertParagraph: { section: 0, index: 0, text: 'SHOULD_NOT_PERSIST' },
  })
);
assert.equal(dlDoc.rollbackTransaction(), true);
assert.equal(dlDoc.revision(), revBeforeRollback);
assert.ok(!dlDoc.exportMarkdown().includes('SHOULD_NOT_PERSIST'));

// 12. Query Optimizer v3 (queryAdvanced & explainQuery) in WASM
const qRes = JSON.parse(
  dlDoc.queryAdvanced(
    JSON.stringify({ regex: 'budget|Quarterly', bm25: true, limit: 10 })
  )
);
assert.ok(qRes.hits.length >= 2, 'expected regex query hits');
assert.ok(qRes.scored_hits.length >= 2);

const explainPlan = JSON.parse(
  dlDoc.explainQuery(JSON.stringify({ contains: 'Quarterly' }))
);
assert.ok(explainPlan.total_entries > 0);
assert.ok(explainPlan.root && typeof explainPlan.root.operator === 'string');

// 13. Query Optimizer v4 HQL (`query_hql_json` + session `queryHqlJson`) in WASM
const dlHwpxBytes = dlDoc.exportHwpx();
const hqlExec = JSON.parse(
  query_hql_json(dlHwpxBytes, 'text ~ "Quarterly|budget" LIMIT 10')
);
assert.ok(hqlExec.result, 'expected HQL result object');
assert.ok(hqlExec.result.total_matched >= 2, 'expected >= 2 HQL matches');
assert.ok(hqlExec.result.hits.length >= 2);

const hqlExplain = JSON.parse(dlDoc.queryHqlJson('EXPLAIN text ~ "Quarterly"'));
assert.ok(hqlExplain.explain, 'expected HQL EXPLAIN plan');

// 14. Layout-Aware Hierarchical RAG JSONL (`extract_rag_jsonl` + session `extractRagJsonl`)
const ragJsonl = extract_rag_jsonl(dlHwpxBytes, 256);
const ragChunks = ragJsonl
  .split(/\r?\n/)
  .filter((line) => line.trim().length > 0)
  .map((line) => JSON.parse(line));
assert.ok(ragChunks.length >= 1, 'expected at least 1 RAG chunk');
assert.ok(typeof ragChunks[0].id === 'string' && ragChunks[0].id.length > 0);
assert.ok(
  ragChunks.some((c) => c.text.includes('Quarterly Summary')),
  'expected RAG chunk containing document heading'
);
assert.equal(dlDoc.extractRagJsonl(256), ragJsonl);

// 15. Korean Orthography & Spacing Linter (`korean_lint_json` + session `koreanLintJson`)
const lintDoc = HwpDocument.compileDoclang(
  '우리는 할수있다. 이것이 할것이다. 필요할때 연락하고 할뿐이다.'
);
const lintBytes = lintDoc.exportHwpx();
const lintDiags = JSON.parse(korean_lint_json(lintBytes));
assert.ok(Array.isArray(lintDiags));
assert.ok(lintDiags.length >= 2, `expected >= 2 Korean lint diagnostics, got ${lintDiags.length}`);
assert.ok(
  lintDiags.some((d) => d.originalText === '할수있다'),
  'expected dependent noun spacing diagnostic for 할수있다'
);
assert.ok(Array.isArray(lintDiags[0].quickFixes) && lintDiags[0].quickFixes.length >= 1);
const sessionLintDiags = JSON.parse(lintDoc.koreanLintJson());
assert.equal(sessionLintDiags.length, lintDiags.length);

// 16. Deep Binary Forensics & Security Auditor (`forensics_audit_json` + session `forensicsAuditJson`)
const hwpForensics = JSON.parse(forensics_audit_json(hwpBytes));
assert.equal(hwpForensics.container_kind, 'Hwp5Ole2');
assert.equal(hwpForensics.input_size, hwpBytes.length);
assert.equal(hwpForensics.sha256_hex.length, 64);
assert.ok(hwpForensics.risk_summary && typeof hwpForensics.risk_summary.risk_index === 'number');

const hwpxForensics = JSON.parse(forensics_audit_json(hwpxBytes));
assert.equal(hwpxForensics.container_kind, 'HwpxZip');
const sessionForensics = JSON.parse(doc.forensicsAuditJson());
assert.equal(sessionForensics.container_kind, 'HwpxZip');

// 17. Multi-Syntax Equation Bridge (`convert_equation_syntax`: EqEdit / LaTeX / Typst / AsciiMath / SymPy / MathML)
const latexEq = convert_equation_syntax('{a+b} over {c}', 'eqedit', 'latex');
assert.ok(latexEq.includes('\\frac'), `expected \\frac in LaTeX output, got: ${latexEq}`);

const typstEq = convert_equation_syntax('\\frac{a+b}{c}', 'latex', 'typst');
assert.ok(typstEq.includes('/') && typstEq.includes('a') && typstEq.includes('c'), `unexpected Typst: ${typstEq}`);

const asciiEq = convert_equation_syntax('sqrt{x}', 'eqedit', 'asciimath');
assert.ok(asciiEq.includes('sqrt') && asciiEq.includes('x'), `unexpected AsciiMath: ${asciiEq}`);

const sympyEq = convert_equation_syntax('sqrt{x}', 'eqedit', 'sympy');
assert.ok(sympyEq.includes('sqrt') && sympyEq.includes('x'), `unexpected SymPy: ${sympyEq}`);

const mathmlEq = convert_equation_syntax('{a+b} over {c}', 'eqedit', 'mathml');
assert.ok(mathmlEq.includes('<math') && mathmlEq.includes('<mfrac>'), `unexpected MathML: ${mathmlEq}`);

const roundtripEqEdit = convert_equation_syntax(mathmlEq, 'mathml', 'eqedit');
assert.ok(
  roundtripEqEdit.toLowerCase().includes('over'),
  `expected OVER in MathML->EqEdit roundtrip, got: ${roundtripEqEdit}`
);

// 18. Zero-Copy GPU Wire Buffer (`render_page_gpu_wire` + session `renderPageGpuWire`)
const gpuWire = render_page_gpu_wire(hwpxBytes, 0);
assert.ok(gpuWire.length >= 192, `expected >= 192 bytes for H2GPU1 buffer, got ${gpuWire.length}`);
assert.equal(Buffer.from(gpuWire).subarray(0, 6).toString('ascii'), 'H2GPU1');
assert.equal(gpuWire.length % 4, 0, 'H2GPU1 buffer must be 4-byte aligned');
const gpuView = new DataView(gpuWire.buffer, gpuWire.byteOffset, gpuWire.byteLength);
assert.equal(gpuView.getUint16(6, true), 1, 'expected H2GPU1 version 1');
assert.equal(gpuView.getUint32(24, true), 8, 'expected 8 H2GPU1 sections');

const sessionGpuWire = doc.renderPageGpuWire(0);
assert.equal(Buffer.from(sessionGpuWire).subarray(0, 6).toString('ascii'), 'H2GPU1');

// 19. W3C EPUB 3.3 Export, Auto-Fix HWPX & Split-Run-Safe Template Fill
const epubBytes = export_epub3_bytes(dlHwpxBytes);
assert.ok(epubBytes.length > 100, 'expected non-empty EPUB3 ZIP package');
assert.equal(Buffer.from(epubBytes).subarray(0, 4).toString('binary'), 'PK\x03\x04');
assert.ok(
  Buffer.from(epubBytes).includes('application/epub+zip'),
  'expected uncompressed EPUB mimetype entry'
);
const sessionEpubBytes = dlDoc.exportEpub3();
assert.equal(Buffer.from(sessionEpubBytes).subarray(0, 4).toString('binary'), 'PK\x03\x04');

const fixedHwpx = auto_fix_hwpx(dlHwpxBytes);
assert.equal(Buffer.from(fixedHwpx).subarray(0, 4).toString('binary'), 'PK\x03\x04');
const fixedReparsed = new HwpDocument(fixedHwpx);
assert.ok(fixedReparsed.exportMarkdown().includes('Quarterly Summary'));

const tplDoc = HwpDocument.compileDoclang(
  '# 계약서\n\n수신: {{customer}} / 금액: {{amount | comma}}원'
);
const tplBytes = tplDoc.exportHwpx();
const filledHwpx = fill_template_hwpx(
  tplBytes,
  JSON.stringify({ customer: '홍길동', amount: 1250000 })
);
const filledDoc = new HwpDocument(filledHwpx);
const filledMd = filledDoc.toMarkdown();
assert.ok(filledMd.includes('홍길동'), `expected filled customer in markdown: ${filledMd}`);
assert.ok(filledMd.includes('1,250,000'), `expected formatted amount in markdown: ${filledMd}`);

// 20. Structural Operational Semantic Diff (`diff_documents_json` + session `diffWithBytesJson`)
const diffDocA = HwpDocument.compileDoclang('# Release Notes\n\nInitial draft paragraph.');
const diffDocB = HwpDocument.compileDoclang(
  '# Release Notes\n\nUpdated final paragraph.\n\nSecond added paragraph.'
);
const bytesA = diffDocA.exportHwpx();
const bytesB = diffDocB.exportHwpx();
const patch = JSON.parse(diff_documents_json(bytesA, bytesB));
assert.equal(patch.schema_version, 1);
assert.ok(Array.isArray(patch.ops) && patch.ops.length > 0, 'expected non-empty structural diff ops');
assert.equal(patch.stats.total_ops, patch.ops.length);

const emptyPatch = JSON.parse(diff_documents_json(bytesA, bytesA));
assert.equal(emptyPatch.ops.length, 0);
assert.equal(emptyPatch.stats.total_ops, 0);

const sessionDocA = new HwpDocument(bytesA);
const sessionPatch = JSON.parse(sessionDocA.diffWithBytesJson(bytesB));
assert.equal(sessionPatch.stats.total_ops, patch.stats.total_ops);
assert.equal(sessionPatch.ops.length, patch.ops.length);

console.log('WASM_NODE_E2E_PASSED (20/20 groups)');
