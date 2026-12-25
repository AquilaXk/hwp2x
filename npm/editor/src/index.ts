export type ExportFormat =
  | 'hwp'
  | 'hwpx'
  | 'pdf'
  | 'svg'
  | 'html-fixed'
  | 'html-semantic'
  | 'markdown'
  | 'doclang'
  | 'epub3'
  | 'gpu-wire';

export interface CreateEditorOptions {
  /** URL of the hosted hwp2x-studio page to embed inside an iframe. */
  studioUrl?: string;
  /** Renderer preference: 'canvas2d' | 'svg' | 'auto'. */
  renderer?: 'canvas2d' | 'svg' | 'auto';
  /** Optional initial document bytes (.hwp / .hwpx / .hml). */
  initialBytes?: Uint8Array;
  /** Optional initial doclang markup to compile on startup. */
  initialDoclang?: string;
  /** Optional width/height CSS overrides. */
  height?: string;
  /** Optional targetOrigin for postMessage security (defaults to the resolved studioUrl origin). */
  targetOrigin?: string;
}

export interface EmbeddedHwp2xEditor {
  iframe: HTMLIFrameElement;
  openBytes(bytes: Uint8Array, fileName?: string): void;
  loadDoclang(source: string, label?: string): void;
  putFieldText(name: string, text: string): void;
  runAction(actionId: string, params?: Record<string, string | number | boolean>): void;
  undo(): void;
  redo(): void;
  requestExport(format: ExportFormat): Promise<Uint8Array | string>;
  requestThreatScan(): Promise<string>;
  requestValidation(profile?: string): Promise<string>;
  requestHqlQuery(hql: string): Promise<string>;
  requestRagJsonl(maxTokens?: number): Promise<string>;
  requestKoreanLint(): Promise<string>;
  requestForensicsAudit(): Promise<string>;
  requestAutoFix(): Promise<string>;
  requestFillTemplate(vars: Record<string, unknown>): Promise<string>;
  destroy(): void;
}

/**
 * 3-line embeddable HWP/HWPX editor matching the `@hwp2x/editor` public contract:
 *
 * ```ts
 * import { createEditor } from '@hwp2x/editor';
 * const editor = await createEditor('#editor');
 * ```
 */
export async function createEditor(
  target: string | HTMLElement,
  options: CreateEditorOptions = {}
): Promise<EmbeddedHwp2xEditor> {
  const container =
    typeof target === 'string' ? document.querySelector<HTMLElement>(target) : target;
  if (!container) {
    throw new Error(`@hwp2x/editor: target element not found (${String(target)})`);
  }

  const renderer = options.renderer ?? 'canvas2d';
  const baseUrl = options.studioUrl ?? './index.html';
  const targetOrigin = options.targetOrigin ?? new URL(baseUrl, window.location.href).origin;
  const sep = baseUrl.includes('?') ? '&' : '?';

  const iframe = document.createElement('iframe');
  iframe.src = `${baseUrl}${sep}embed=1&renderer=${encodeURIComponent(renderer)}&parentOrigin=${encodeURIComponent(window.location.origin)}`;
  iframe.style.width = '100%';
  iframe.style.height = options.height ?? '100%';
  iframe.style.border = '0';
  iframe.setAttribute('title', 'hwp2x-studio editor');
  container.innerHTML = '';
  container.appendChild(iframe);

  await new Promise<void>((resolve) => {
    const onLoad = () => {
      iframe.removeEventListener('load', onLoad);
      resolve();
    };
    iframe.addEventListener('load', onLoad);
  });

  let reqId = 1;
  const pending = new Map<number, (payload: Uint8Array | string) => void>();

  const onMessage = (ev: MessageEvent) => {
    if (ev.origin !== targetOrigin || ev.source !== iframe.contentWindow) return;
    const msg = ev.data;
    if (msg && msg.source === 'hwp2x-studio' && typeof msg.reqId === 'number') {
      const resolver = pending.get(msg.reqId);
      if (resolver) {
        pending.delete(msg.reqId);
        resolver(msg.payload);
      }
    }
  };
  window.addEventListener('message', onMessage);

  const sendRequest = (msg: Record<string, unknown>): Promise<Uint8Array | string> => {
    const id = reqId++;
    return new Promise((resolve) => {
      pending.set(id, resolve);
      iframe.contentWindow?.postMessage(
        { target: 'hwp2x-studio', ...msg, reqId: id },
        targetOrigin
      );
    });
  };

  const api: EmbeddedHwp2xEditor = {
    iframe,
    openBytes(bytes: Uint8Array, fileName = 'document.hwp') {
      iframe.contentWindow?.postMessage(
        { target: 'hwp2x-studio', type: 'openBytes', bytes, fileName },
        targetOrigin
      );
    },
    loadDoclang(source: string, label = 'document.dl') {
      iframe.contentWindow?.postMessage(
        { target: 'hwp2x-studio', type: 'loadDoclang', source, fileName: label },
        targetOrigin
      );
    },
    putFieldText(name: string, text: string) {
      iframe.contentWindow?.postMessage(
        { target: 'hwp2x-studio', type: 'putFieldText', name, text },
        targetOrigin
      );
    },
    runAction(actionId: string, params?: Record<string, string | number | boolean>) {
      iframe.contentWindow?.postMessage(
        { target: 'hwp2x-studio', type: 'runAction', actionId, params },
        targetOrigin
      );
    },
    undo() {
      iframe.contentWindow?.postMessage({ target: 'hwp2x-studio', type: 'undo' }, targetOrigin);
    },
    redo() {
      iframe.contentWindow?.postMessage({ target: 'hwp2x-studio', type: 'redo' }, targetOrigin);
    },
    requestExport(format) {
      return sendRequest({ type: 'export', format });
    },
    async requestThreatScan(): Promise<string> {
      const res = await sendRequest({ type: 'scanThreats' });
      return typeof res === 'string' ? res : new TextDecoder().decode(res);
    },
    async requestValidation(profile = 'comprehensive'): Promise<string> {
      const res = await sendRequest({ type: 'validate', profile });
      return typeof res === 'string' ? res : new TextDecoder().decode(res);
    },
    async requestHqlQuery(hql: string): Promise<string> {
      const res = await sendRequest({ type: 'queryHql', hql });
      return typeof res === 'string' ? res : new TextDecoder().decode(res);
    },
    async requestRagJsonl(maxTokens = 512): Promise<string> {
      const res = await sendRequest({ type: 'extractRag', maxTokens });
      return typeof res === 'string' ? res : new TextDecoder().decode(res);
    },
    async requestKoreanLint(): Promise<string> {
      const res = await sendRequest({ type: 'koreanLint' });
      return typeof res === 'string' ? res : new TextDecoder().decode(res);
    },
    async requestForensicsAudit(): Promise<string> {
      const res = await sendRequest({ type: 'forensicsAudit' });
      return typeof res === 'string' ? res : new TextDecoder().decode(res);
    },
    async requestAutoFix(): Promise<string> {
      const res = await sendRequest({ type: 'autoFix' });
      return typeof res === 'string' ? res : new TextDecoder().decode(res);
    },
    async requestFillTemplate(vars: Record<string, unknown>): Promise<string> {
      const res = await sendRequest({ type: 'fillTemplate', varsJson: JSON.stringify(vars) });
      return typeof res === 'string' ? res : new TextDecoder().decode(res);
    },
    destroy() {
      window.removeEventListener('message', onMessage);
      iframe.remove();
    },
  };

  if (options.initialBytes) {
    api.openBytes(options.initialBytes);
  } else if (options.initialDoclang) {
    api.loadDoclang(options.initialDoclang);
  }

  return api;
}
