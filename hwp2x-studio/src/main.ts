import init, { HwpDocument } from '../../pkg/hwp2x.js';
import { installMessagePortEmbedProtocol, type ChromeState } from './embed-protocol.js';
import {
  createHwpCtl,
  parseGpuWireHeader,
  replayPageLayerTree,
  type DocumentInfo,
  type HwpCtlBridge,
  type PageLayerTree,
  type SearchHit,
  type ValidationReport,
} from '../../hwp2x-shared/src/index.js';

declare global {
  interface Window {
    hwpctl?: HwpCtlBridge;
    hwp2xDoc?: HwpDocument;
  }
}

let doc: HwpDocument;
let hwpctl: HwpCtlBridge;
let rendererMode: 'canvas2d' | 'svg' = 'canvas2d';
let zoom = 1.0;
let debugOverlay = false;

const pagesEl = document.getElementById('pages-container') as HTMLDivElement;
const fieldsEl = document.getElementById('fields-list') as HTMLDivElement;
const searchResultsEl = document.getElementById('search-results') as HTMLDivElement;
const validateOutEl = document.getElementById('validate-output') as HTMLDivElement;
const viewOutEl = document.getElementById('view-output') as HTMLPreElement;
const statusDocEl = document.getElementById('status-doc') as HTMLSpanElement;
const statusRevEl = document.getElementById('status-rev') as HTMLSpanElement;
const rulerEl = document.getElementById('ruler') as HTMLDivElement;

function downloadBlob(data: BlobPart, fileName: string, mime: string): void {
  const blob = new Blob([data], { type: mime });
  const url = URL.createObjectURL(blob);
  const a = document.createElement('a');
  a.href = url;
  a.download = fileName;
  a.click();
  URL.revokeObjectURL(url);
}

function attachDocument(nextDoc: HwpDocument, label: string): void {
  doc = nextDoc;
  window.hwp2xDoc = doc;
  hwpctl = createHwpCtl(doc, () => renderAll(label));
  window.hwpctl = hwpctl;
  renderAll(label);
}

function renderAll(label?: string): void {
  const info = JSON.parse(doc.infoJson()) as DocumentInfo;
  const pageCount = doc.pageCount();

  statusDocEl.textContent = `${label ?? info.format} · ${pageCount}쪽 · 문단 ${info.paragraph_count} · 표 ${info.table_count} · 수식 ${info.equation_count} · A4 (${info.page_width_mm}×${info.page_height_mm}mm)`;
  statusRevEl.textContent = `rev ${doc.revision()}`;
  rulerEl.textContent = '0mm ── 30mm ── 60mm ── 90mm ── 120mm ── 150mm ── 180mm ── 210mm';

  pagesEl.innerHTML = '';
  for (let i = 0; i < pageCount; i++) {
    const card = document.createElement('div');
    card.className = 'page-card';
    if (rendererMode === 'svg') {
      const svgMarkup = doc.renderPageSvg(i, debugOverlay);
      card.innerHTML = svgMarkup;
      const svgEl = card.querySelector('svg');
      if (svgEl) {
        const w = parseFloat(svgEl.getAttribute('width') || '794');
        const h = parseFloat(svgEl.getAttribute('height') || '1122');
        svgEl.style.width = `${w * zoom}px`;
        svgEl.style.height = `${h * zoom}px`;
      }
    } else {
      const tree = JSON.parse(doc.getPageLayerTree(i)) as PageLayerTree;
      const canvas = document.createElement('canvas');
      replayPageLayerTree(canvas, tree, { scale: zoom, debugOverlay });
      card.appendChild(canvas);
    }
    pagesEl.appendChild(card);
  }

  renderFieldsPanel();
  refreshExportView();
}

function renderFieldsPanel(): void {
  const names = hwpctl.GetFieldList();
  fieldsEl.innerHTML = '';
  if (names.length === 0) {
    fieldsEl.innerHTML = '<p class="hint">문서에 누름틀(Field)이 없습니다.</p>';
    return;
  }
  for (const name of names) {
    const row = document.createElement('div');
    row.className = 'field-row';
    const lbl = document.createElement('label');
    lbl.textContent = name;
    const wrap = document.createElement('div');
    wrap.className = 'field-input-wrap';
    const inp = document.createElement('input');
    inp.value = hwpctl.GetFieldText(name);
    const btn = document.createElement('button');
    btn.textContent = '적용';
    btn.addEventListener('click', () => {
      hwpctl.PutFieldText(name, inp.value);
    });
    wrap.append(inp, btn);
    row.append(lbl, wrap);
    fieldsEl.appendChild(row);
  }
}

function refreshExportView(): void {
  const kind = (document.getElementById('view-kind') as HTMLSelectElement).value;
  if (kind === 'markdown') {
    viewOutEl.textContent = doc.exportMarkdown();
  } else if (kind === 'html') {
    viewOutEl.textContent = doc.exportHtmlSemantic();
  } else if (kind === 'html-fixed') {
    viewOutEl.textContent = doc.exportHtmlFixed();
  } else if (kind === 'doclang') {
    viewOutEl.textContent = doc.exportDoclang();
  } else if (kind === 'otsl') {
    viewOutEl.textContent = JSON.stringify(JSON.parse(doc.exportOtsl()), null, 2);
  } else if (kind === 'threats') {
    viewOutEl.textContent = JSON.stringify(JSON.parse(doc.scanThreats()), null, 2);
  } else if (kind === 'rag') {
    viewOutEl.textContent = doc.extractRagJsonl(512);
  } else if (kind === 'korean-lint') {
    viewOutEl.textContent = JSON.stringify(JSON.parse(doc.koreanLintJson()), null, 2);
  } else if (kind === 'forensics') {
    viewOutEl.textContent = JSON.stringify(JSON.parse(doc.forensicsAuditJson()), null, 2);
  } else if (kind === 'gpu-wire') {
    const wire = doc.renderPageGpuWire(0);
    const header = parseGpuWireHeader(wire);
    viewOutEl.textContent = JSON.stringify(
      { byteLength: wire.byteLength, header },
      (_key, value: unknown) => (typeof value === 'bigint' ? value.toString() : value),
      2
    );
  } else {
    const raw = doc.getPageLayerTree(0);
    viewOutEl.textContent = JSON.stringify(JSON.parse(raw), null, 2);
  }
}

function runValidation(): void {
  const profile = (document.getElementById('validate-profile') as HTMLSelectElement).value;
  const rep = JSON.parse(doc.validateWithProfile(profile)) as ValidationReport;
  validateOutEl.innerHTML = '';
  const badge = document.createElement('div');
  badge.className = `val-badge ${rep.valid ? 'ok' : 'err'}`;
  badge.textContent = rep.valid
    ? `통과 (${rep.profile}) — 오류 0, 경고 ${rep.warning_count}`
    : `실패 (${rep.profile}) — 오류 ${rep.error_count}, 경고 ${rep.warning_count}`;
  validateOutEl.appendChild(badge);
  for (const f of rep.findings) {
    const card = document.createElement('div');
    card.className = 'hit-card';
    card.innerHTML = `<div class="hit-loc">[${f.severity.toUpperCase()}] ${f.rule_id} · ${f.location}</div><div>${f.message}</div>`;
    validateOutEl.appendChild(card);
  }
}

function runSearch(): void {
  const q = (document.getElementById('search-input') as HTMLInputElement).value.trim();
  const hits = JSON.parse(doc.searchJson(q)) as SearchHit[];
  searchResultsEl.innerHTML = '';
  if (hits.length === 0) {
    searchResultsEl.innerHTML = '<p class="hint">검색 결과가 없습니다.</p>';
    return;
  }
  for (const h of hits) {
    const card = document.createElement('div');
    card.className = 'hit-card';
    card.innerHTML = `<div class="hit-loc">${h.location} (offset ${h.char_offset})</div><div>${h.snippet}</div>`;
    searchResultsEl.appendChild(card);
  }
}

async function bootstrap(): Promise<void> {
  const params = new URLSearchParams(window.location.search);
  const reqRenderer = params.get('renderer');
  if (reqRenderer === 'svg') {
    rendererMode = 'svg';
    (document.getElementById('renderer-select') as HTMLSelectElement).value = 'svg';
  }

  await init();
  attachDocument(HwpDocument.createSample(), '샘플 문서 (demo)');

  // Wire toolbar & menu buttons
  document.getElementById('btn-new')?.addEventListener('click', () => {
    attachDocument(HwpDocument.createBlank(), '새 문서');
  });
  document.getElementById('btn-sample')?.addEventListener('click', () => {
    attachDocument(HwpDocument.createSample(), '샘플 문서 (demo)');
  });
  document.getElementById('file-input')?.addEventListener('change', async (ev) => {
    const input = ev.target as HTMLInputElement;
    const file = input.files?.[0];
    if (!file) return;
    const bytes = new Uint8Array(await file.arrayBuffer());
    attachDocument(new HwpDocument(bytes), file.name);
  });

  document.getElementById('btn-save-hwp')?.addEventListener('click', () => {
    downloadBlob(new Uint8Array(doc.exportHwp()), 'document.hwp', 'application/x-hwp');
  });
  document.getElementById('btn-save-hwpx')?.addEventListener('click', () => {
    downloadBlob(new Uint8Array(doc.exportHwpx()), 'document.hwpx', 'application/hwp+zip');
  });
  document.getElementById('btn-save-pdf')?.addEventListener('click', () => {
    downloadBlob(new Uint8Array(doc.exportPdf(false)), 'document.pdf', 'application/pdf');
  });
  document.getElementById('btn-save-svg')?.addEventListener('click', () => {
    downloadBlob(doc.renderPageSvg(0, debugOverlay), 'page_001.svg', 'image/svg+xml');
  });
  document.getElementById('btn-save-epub3')?.addEventListener('click', () => {
    downloadBlob(new Uint8Array(doc.exportEpub3()), 'document.epub', 'application/epub+zip');
  });

  document.getElementById('btn-undo')?.addEventListener('click', () => {
    if (doc.undo()) renderAll();
  });
  document.getElementById('btn-redo')?.addEventListener('click', () => {
    if (doc.redo()) renderAll();
  });

  document.getElementById('btn-add-para')?.addEventListener('click', () => {
    const inp = document.getElementById('quick-text') as HTMLInputElement;
    const text = inp.value.trim() || '새로 추가된 문단입니다.';
    hwpctl.HAction.Run('MoveDocEnd');
    hwpctl.HAction.Run('BreakPara');
    const pset = hwpctl.CreateSet('InsertText');
    pset.SetItem('Text', text);
    hwpctl.HAction.Execute('InsertText', pset);
    inp.value = '';
  });

  document.getElementById('btn-add-table')?.addEventListener('click', () => {
    hwpctl.HAction.Run('MoveDocEnd');
    const pset = hwpctl.CreateSet('TableCreate');
    pset.SetItem('Rows', 3);
    pset.SetItem('Cols', 3);
    hwpctl.HAction.Execute('TableCreate', pset);
  });

  document.getElementById('btn-add-eq')?.addEventListener('click', () => {
    hwpctl.HAction.Run('MoveDocEnd');
    const pset = hwpctl.CreateSet('EquationCreate');
    pset.SetItem('String', 'int_{0}^{inf} e^{-x^2} dx = {sqrt{pi}} over {2}');
    hwpctl.HAction.Execute('EquationCreate', pset);
  });

  document.getElementById('btn-recalc')?.addEventListener('click', () => {
    hwpctl.HAction.Run('RecalcTables');
  });

  document.getElementById('renderer-select')?.addEventListener('change', (ev) => {
    rendererMode = (ev.target as HTMLSelectElement).value as 'canvas2d' | 'svg';
    renderAll();
  });
  document.getElementById('zoom-select')?.addEventListener('change', (ev) => {
    zoom = parseFloat((ev.target as HTMLSelectElement).value);
    renderAll();
  });
  document.getElementById('debug-toggle')?.addEventListener('change', (ev) => {
    debugOverlay = (ev.target as HTMLInputElement).checked;
    renderAll();
  });

  document.getElementById('btn-search')?.addEventListener('click', runSearch);
  document.getElementById('btn-validate')?.addEventListener('click', runValidation);
  document.getElementById('btn-refresh-view')?.addEventListener('click', refreshExportView);

  // Inspector tabs
  document.querySelectorAll<HTMLButtonElement>('.tab').forEach((btn) => {
    btn.addEventListener('click', () => {
      const target = btn.dataset.tab;
      document.querySelectorAll('.tab').forEach((b) => b.classList.remove('active'));
      document.querySelectorAll('.tab-panel').forEach((p) => p.classList.remove('active'));
      btn.classList.add('active');
      document.getElementById(`panel-${target}`)?.classList.add('active');
      if (target === 'validate') runValidation();
      if (target === 'export') refreshExportView();
    });
  });

  // postMessage bridge for iframe embedding
  const allowedParentOrigin = (() => {
    const requested = new URLSearchParams(window.location.search).get('parentOrigin');
    if (requested) {
      try {
        const parsed = new URL(requested);
        if (parsed.protocol === 'http:' || parsed.protocol === 'https:') {
          return parsed.origin;
        }
      } catch {
        // Fall back to same-origin when parentOrigin is malformed.
      }
    }
    return window.location.origin;
  })();

  const applyChrome = (chrome: ChromeState): void => {
    const toggle = (selector: string, visible: boolean | undefined) => {
      if (typeof visible !== 'boolean') return;
      const el = document.querySelector<HTMLElement>(selector);
      if (el) el.style.display = visible ? '' : 'none';
    };
    toggle('header, .toolbar', chrome.toolbar);
    toggle('aside, .inspector', chrome.inspector);
    toggle('footer, .status-bar', chrome.statusBar);
    if (typeof chrome.ruler === 'boolean') {
      rulerEl.style.display = chrome.ruler ? '' : 'none';
    }
    if (typeof chrome.zoom === 'number' && chrome.zoom > 0.1 && chrome.zoom <= 5.0) {
      zoom = chrome.zoom;
    }
    if (chrome.renderer === 'canvas2d' || chrome.renderer === 'svg') {
      rendererMode = chrome.renderer;
    }
    renderAll();
  };

  installMessagePortEmbedProtocol(allowedParentOrigin, {
    getDoc: () => doc,
    getHwpCtl: () => hwpctl,
    openBytes: (bytes, fileName, password) => {
      const next =
        password && password.length > 0
          ? HwpDocument.newWithPassword(bytes, password)
          : new HwpDocument(bytes);
      attachDocument(next, fileName);
    },
    renderAll,
    applyChrome,
    getDebugOverlay: () => debugOverlay,
  });

  window.addEventListener('message', (ev) => {
    if (ev.origin !== allowedParentOrigin) return;
    const msg = ev.data;
    if (!msg || msg.target !== 'hwp2x-studio') return;
    const reply = (reqId: number, payload: Uint8Array | string) => {
      window.parent?.postMessage({ source: 'hwp2x-studio', reqId, payload }, allowedParentOrigin);
    };
    if (msg.type === 'openBytes' && msg.bytes) {
      const bytes = msg.bytes instanceof Uint8Array ? msg.bytes : Uint8Array.from(msg.bytes);
      attachDocument(new HwpDocument(bytes), msg.fileName || 'embedded.hwp');
    } else if (msg.type === 'loadDoclang' && typeof msg.source === 'string') {
      attachDocument(HwpDocument.compileDoclang(msg.source), msg.fileName || 'embedded.dl');
    } else if (msg.type === 'putFieldText') {
      hwpctl.PutFieldText(String(msg.name), String(msg.text));
    } else if (msg.type === 'runAction' && typeof msg.actionId === 'string') {
      if (msg.params && typeof msg.params === 'object') {
        const pset = hwpctl.CreateSet(msg.actionId);
        for (const [k, v] of Object.entries(msg.params as Record<string, string | number | boolean>)) {
          pset.SetItem(k, v);
        }
        hwpctl.HAction.Execute(msg.actionId, pset);
      } else {
        hwpctl.HAction.Run(msg.actionId);
      }
    } else if (msg.type === 'undo') {
      if (doc.undo()) renderAll();
    } else if (msg.type === 'redo') {
      if (doc.redo()) renderAll();
    } else if (msg.type === 'scanThreats' && typeof msg.reqId === 'number') {
      reply(msg.reqId, doc.scanThreats());
    } else if (msg.type === 'validate' && typeof msg.reqId === 'number') {
      const profile = typeof msg.profile === 'string' ? msg.profile : 'comprehensive';
      reply(msg.reqId, doc.validateWithProfile(profile));
    } else if (msg.type === 'queryHql' && typeof msg.reqId === 'number') {
      const hql = typeof msg.hql === 'string' ? msg.hql : '';
      reply(msg.reqId, doc.queryHqlJson(hql));
    } else if (msg.type === 'extractRag' && typeof msg.reqId === 'number') {
      const maxTokens = typeof msg.maxTokens === 'number' ? msg.maxTokens : 512;
      reply(msg.reqId, doc.extractRagJsonl(maxTokens));
    } else if (msg.type === 'koreanLint' && typeof msg.reqId === 'number') {
      reply(msg.reqId, doc.koreanLintJson());
    } else if (msg.type === 'forensicsAudit' && typeof msg.reqId === 'number') {
      reply(msg.reqId, doc.forensicsAuditJson());
    } else if (msg.type === 'autoFix' && typeof msg.reqId === 'number') {
      const report = doc.autoFixJson();
      renderAll();
      reply(msg.reqId, report);
    } else if (msg.type === 'fillTemplate' && typeof msg.reqId === 'number') {
      const varsJson = typeof msg.varsJson === 'string' ? msg.varsJson : '{}';
      const report = doc.fillTemplateJson(varsJson);
      renderAll();
      reply(msg.reqId, report);
    } else if (msg.type === 'export' && typeof msg.reqId === 'number') {
      let payload: Uint8Array | string = '';
      if (msg.format === 'hwp') payload = doc.exportHwp();
      else if (msg.format === 'hwpx') payload = doc.exportHwpx();
      else if (msg.format === 'pdf') payload = doc.exportPdf(false);
      else if (msg.format === 'svg') payload = doc.renderPageSvg(0, debugOverlay);
      else if (msg.format === 'html-fixed') payload = doc.exportHtmlFixed();
      else if (msg.format === 'html-semantic') payload = doc.exportHtmlSemantic();
      else if (msg.format === 'markdown') payload = doc.exportMarkdown();
      else if (msg.format === 'doclang') payload = doc.exportDoclang();
      else if (msg.format === 'epub3') payload = doc.exportEpub3();
      else if (msg.format === 'gpu-wire') payload = doc.renderPageGpuWire(0);
      reply(msg.reqId, payload);
    }
  });
}

bootstrap().catch((err) => {
  statusDocEl.textContent = `WASM 초기화 오류: ${String(err)}`;
  console.error(err);
});
