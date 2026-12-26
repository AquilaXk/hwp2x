import type { HwpDocument } from '../../pkg/hwp2x.js';
import type { HwpCtlBridge } from '../../hwp2x-shared/src/index.js';

export interface HostFontPayload {
  family: string;
  bold?: boolean;
  italic?: boolean;
  bytes: Uint8Array | ArrayBuffer | number[];
}

export interface CopilotEditOp {
  kind: 'insert' | 'replace' | 'delete' | 'convertChars';
  section?: number;
  paragraph: number;
  charOffset?: number;
  charLen?: number;
  text?: string;
}

export interface ChromeState {
  toolbar?: boolean;
  inspector?: boolean;
  statusBar?: boolean;
  ruler?: boolean;
  zoom?: number;
  renderer?: 'canvas2d' | 'svg';
}

export interface ShellContext {
  fileName?: string;
  readOnly?: boolean;
  locale?: string;
  theme?: string;
}

export interface EmbedHostCallbacks {
  getDoc: () => HwpDocument;
  getHwpCtl: () => HwpCtlBridge;
  openBytes: (bytes: Uint8Array, fileName: string, password?: string) => void;
  renderAll: (label?: string) => void;
  applyChrome: (chrome: ChromeState) => void;
  getDebugOverlay: () => boolean;
}

interface PortRpcRequest {
  id?: string | number;
  reqId?: string | number;
  type: string;
  payload?: Record<string, unknown>;
  [key: string]: unknown;
}

function toUint8Array(data: unknown): Uint8Array {
  if (data instanceof Uint8Array) return data;
  if (data instanceof ArrayBuffer) return new Uint8Array(data);
  if (Array.isArray(data)) return Uint8Array.from(data as number[]);
  throw new Error('Expected binary byte buffer');
}

function parseOrigin(allowedParentOrigin: string): string {
  return allowedParentOrigin;
}

/**
 * Installs the standard `MessagePort` embed protocol (`hwp2x-connect`) alongside
 * structured RPC handlers (`host-fonts-v1`, `applyCopilotEdits`, `getCaretRect`,
 * `readParagraphRange`, `automation.execute`, `getPrintPages`, `chrome.set`,
 * `setShellContext`).
 */
export function installMessagePortEmbedProtocol(
  allowedParentOrigin: string,
  callbacks: EmbedHostCallbacks
): void {
  const origin = parseOrigin(allowedParentOrigin);
  let activePort: MessagePort | null = null;
  let shellContext: ShellContext = {};
  const loadedHostFonts: Array<{ family: string; bold: boolean; italic: boolean; bytes: Uint8Array }> = [];

  const registerHostFontIntoDoc = async (font: HostFontPayload): Promise<void> => {
    const bytes = toUint8Array(font.bytes);
    const bold = Boolean(font.bold);
    const italic = Boolean(font.italic);
    const doc = callbacks.getDoc();
    doc.registerHostFont(font.family, bold, italic, bytes);
    loadedHostFonts.push({ family: font.family, bold, italic, bytes });

    if (typeof FontFace !== 'undefined' && typeof document !== 'undefined' && document.fonts) {
      try {
        const copy = new Uint8Array(bytes.byteLength);
        copy.set(bytes);
        const face = new FontFace(font.family, copy.buffer, {
          weight: bold ? '700' : '400',
          style: italic ? 'italic' : 'normal',
        });
        await face.load();
        document.fonts.add(face);
      } catch {
        // Keep core Rust registration even if browser FontFace parsing rejects a collection.
      }
    }
  };

  const reapplyHostFonts = (): void => {
    const doc = callbacks.getDoc();
    for (const f of loadedHostFonts) {
      try {
        doc.registerHostFont(f.family, f.bold, f.italic, f.bytes);
      } catch {
        // Ignore individual font errors during document reload.
      }
    }
  };

  const refreshFileNameFieldsIfKnown = (): void => {
    if (!shellContext.fileName) return;
    const doc = callbacks.getDoc();
    try {
      const fields = JSON.parse(doc.fieldListJson()) as Array<{ name: string; command?: string }>;
      const pairs: Array<[number, string]> = [];
      fields.forEach((f, idx) => {
        if (f.name === '%pat' || f.command === '$F') {
          pairs.push([idx, shellContext.fileName as string]);
        }
      });
      if (pairs.length > 0) {
        doc.setCodeFieldTexts(JSON.stringify(pairs));
      }
    } catch {
      // Non-fatal if document has no %pat code fields.
    }
  };

  const handleRequest = async (msg: PortRpcRequest): Promise<unknown> => {
    const payload = (msg.payload && typeof msg.payload === 'object' ? msg.payload : msg) as Record<
      string,
      unknown
    >;
    const doc = callbacks.getDoc();
    const hwpctl = callbacks.getHwpCtl();

    switch (msg.type) {
      case 'host-fonts-v1': {
        const fonts = Array.isArray(payload.fonts)
          ? (payload.fonts as HostFontPayload[])
          : payload.family && payload.bytes
            ? [payload as unknown as HostFontPayload]
            : [];
        let registered = 0;
        for (const f of fonts) {
          await registerHostFontIntoDoc(f);
          registered += 1;
        }
        callbacks.renderAll();
        return { ok: true, registered };
      }

      case 'applyCopilotEdits': {
        if (shellContext.readOnly) {
          throw new Error('Document is read-only');
        }
        const edits = Array.isArray(payload.edits) ? (payload.edits as CopilotEditOp[]) : [];
        let applied = 0;
        for (const edit of edits) {
          const section = typeof edit.section === 'number' ? edit.section : 0;
          if (edit.kind === 'convertChars' && typeof edit.text === 'string') {
            doc.convertParagraphChars(section, edit.paragraph, edit.text);
            applied += 1;
          } else if (edit.kind === 'insert' && typeof edit.text === 'string') {
            doc.executeCommandJson(
              JSON.stringify({
                InsertText: {
                  section,
                  paragraph: edit.paragraph,
                  char_offset: edit.charOffset ?? 0,
                  text: edit.text,
                },
              })
            );
            applied += 1;
          } else if (edit.kind === 'delete') {
            doc.executeCommandJson(
              JSON.stringify({
                DeleteText: {
                  section,
                  paragraph: edit.paragraph,
                  char_offset: edit.charOffset ?? 0,
                  char_len: edit.charLen ?? 0,
                },
              })
            );
            applied += 1;
          } else if (edit.kind === 'replace' && typeof edit.text === 'string') {
            if ((edit.charLen ?? 0) > 0) {
              doc.executeCommandJson(
                JSON.stringify({
                  DeleteText: {
                    section,
                    paragraph: edit.paragraph,
                    char_offset: edit.charOffset ?? 0,
                    char_len: edit.charLen ?? 0,
                  },
                })
              );
            }
            doc.executeCommandJson(
              JSON.stringify({
                InsertText: {
                  section,
                  paragraph: edit.paragraph,
                  char_offset: edit.charOffset ?? 0,
                  text: edit.text,
                },
              })
            );
            applied += 1;
          }
        }
        callbacks.renderAll();
        return { ok: true, applied, revision: Number(doc.revision()) };
      }

      case 'getCaretRect': {
        const section = typeof payload.section === 'number' ? payload.section : 0;
        const paragraph = typeof payload.paragraph === 'number' ? payload.paragraph : 0;
        const charOffset = typeof payload.charOffset === 'number' ? payload.charOffset : 0;
        return JSON.parse(doc.getCaretRect(section, paragraph, charOffset));
      }

      case 'readParagraphRange': {
        const section = typeof payload.section === 'number' ? payload.section : 0;
        const start = typeof payload.start === 'number' ? payload.start : 0;
        const count = typeof payload.count === 'number' ? payload.count : 100;
        return JSON.parse(doc.readParagraphRange(section, start, count));
      }

      case 'getPrintPages': {
        return JSON.parse(doc.getPrintPages());
      }

      case 'chrome.set': {
        const chrome: ChromeState = {
          toolbar: typeof payload.toolbar === 'boolean' ? payload.toolbar : undefined,
          inspector: typeof payload.inspector === 'boolean' ? payload.inspector : undefined,
          statusBar: typeof payload.statusBar === 'boolean' ? payload.statusBar : undefined,
          ruler: typeof payload.ruler === 'boolean' ? payload.ruler : undefined,
          zoom: typeof payload.zoom === 'number' ? payload.zoom : undefined,
          renderer:
            payload.renderer === 'canvas2d' || payload.renderer === 'svg'
              ? payload.renderer
              : undefined,
        };
        callbacks.applyChrome(chrome);
        return { ok: true };
      }

      case 'setShellContext': {
        shellContext = {
          ...shellContext,
          fileName: typeof payload.fileName === 'string' ? payload.fileName : shellContext.fileName,
          readOnly: typeof payload.readOnly === 'boolean' ? payload.readOnly : shellContext.readOnly,
          locale: typeof payload.locale === 'string' ? payload.locale : shellContext.locale,
          theme: typeof payload.theme === 'string' ? payload.theme : shellContext.theme,
        };
        refreshFileNameFieldsIfKnown();
        callbacks.renderAll(shellContext.fileName);
        return { ok: true, context: shellContext };
      }

      case 'automation.execute': {
        const command = String(payload.command ?? payload.action ?? '');
        const args = (payload.args && typeof payload.args === 'object'
          ? payload.args
          : payload) as Record<string, unknown>;
        return executeAutomationCommand(
          command,
          args,
          callbacks,
          hwpctl,
          reapplyHostFonts,
          refreshFileNameFieldsIfKnown
        );
      }

      default:
        throw new Error(`Unsupported embed protocol message type: ${msg.type}`);
    }
  };

  // nosemgrep: javascript.browser.security.insufficient-postmessage-origin-validation.insufficient-postmessage-origin-validation ev.origin is strictly checked against expectedOrigin/window.location.origin on the first statement
  window.addEventListener('message', (ev: MessageEvent) => {
    if (ev.origin !== origin) return;
    const data = ev.data as { type?: string; target?: string } | null;
    if (!data || data.type !== 'hwp2x-connect') return;
    const port = ev.ports?.[0];
    if (!port) return;

    if (activePort) {
      activePort.close();
    }
    activePort = port;
    port.onmessage = async (portEv: MessageEvent) => {
      const req = portEv.data as PortRpcRequest | null;
      if (!req || typeof req.type !== 'string') return;
      const reqId = req.id ?? req.reqId;
      try {
        const result = await handleRequest(req);
        port.postMessage({ id: reqId, reqId, ok: true, result });
      } catch (err) {
        port.postMessage({
          id: reqId,
          reqId,
          ok: false,
          error: err instanceof Error ? err.message : String(err),
        });
      }
    };
    port.start();
    port.postMessage({
      type: 'hwp2x-ready',
      protocol: 'hwp2x-embed-v1',
      capabilities: [
        'host-fonts-v1',
        'applyCopilotEdits',
        'getCaretRect',
        'readParagraphRange',
        'automation.execute',
        'getPrintPages',
        'chrome.set',
        'setShellContext',
      ],
    });
  });
}

function executeAutomationCommand(
  command: string,
  args: Record<string, unknown>,
  callbacks: EmbedHostCallbacks,
  hwpctl: HwpCtlBridge,
  reapplyHostFonts: () => void,
  refreshFileNameFields: () => void
): unknown {
  const doc = callbacks.getDoc();
  switch (command) {
    case 'openBytes': {
      const bytes = toUint8Array(args.bytes);
      const fileName = typeof args.fileName === 'string' ? args.fileName : 'embedded.hwp';
      const password = typeof args.password === 'string' ? args.password : undefined;
      callbacks.openBytes(bytes, fileName, password);
      reapplyHostFonts();
      refreshFileNameFields();
      return { ok: true, revision: Number(callbacks.getDoc().revision()) };
    }
    case 'exportHwp':
      return typeof args.password === 'string' && args.password.length > 0
        ? doc.exportHwpWithPassword(args.password)
        : doc.exportHwp();
    case 'exportHwpx':
      return typeof args.password === 'string' && args.password.length > 0
        ? doc.exportHwpxWithPassword(args.password)
        : doc.exportHwpx();
    case 'exportPdf':
      return doc.exportPdf(Boolean(args.textAsPaths));
    case 'undo': {
      const changed = doc.undo();
      if (changed) callbacks.renderAll();
      return { ok: true, changed };
    }
    case 'redo': {
      const changed = doc.redo();
      if (changed) callbacks.renderAll();
      return { ok: true, changed };
    }
    case 'convertToEditable': {
      const converted = doc.convertToEditable();
      callbacks.renderAll();
      return { ok: true, converted };
    }
    case 'permuteParagraphs': {
      const res = JSON.parse(
        doc.permuteParagraphs(
          Number(args.section ?? 0),
          Number(args.start ?? 0),
          Uint32Array.from((args.order as number[]) ?? [])
        )
      );
      callbacks.renderAll();
      return res;
    }
    case 'permuteCellParagraphs': {
      const res = JSON.parse(
        doc.permuteCellParagraphs(
          Number(args.section ?? 0),
          Number(args.paragraph ?? 0),
          JSON.stringify(args.cells ?? []),
          Uint32Array.from((args.order as number[]) ?? [])
        )
      );
      callbacks.renderAll();
      return res;
    }
    case 'insertCharOverlap': {
      const res = JSON.parse(
        doc.insertCharOverlap(
          Number(args.section ?? 0),
          Number(args.paragraph ?? 0),
          Number(args.charOffset ?? 0),
          String(args.chars ?? ''),
          Number(args.shape ?? 0),
          Number(args.innerSizeStep ?? 0),
          Boolean(args.overlapInsideShape)
        )
      );
      callbacks.renderAll();
      return res;
    }
    case 'getColumnDefAt':
      return JSON.parse(doc.getColumnDefAt(Number(args.section ?? 0), Number(args.paragraph ?? 0)));
    case 'setColumnDefAt': {
      const res = JSON.parse(
        doc.setColumnDefAt(
          Number(args.section ?? 0),
          Number(args.paragraph ?? 0),
          Number(args.columnCount ?? 1),
          Number(args.columnType ?? 0),
          args.sameWidth !== false,
          Number(args.spacingHu ?? 2268)
        )
      );
      callbacks.renderAll();
      return res;
    }
    case 'insertColumnDefBreak': {
      const res = JSON.parse(
        doc.insertColumnDefBreak(
          Number(args.section ?? 0),
          Number(args.paragraph ?? 0),
          Number(args.charOffset ?? 0)
        )
      );
      callbacks.renderAll();
      return res;
    }
    case 'insertDateField': {
      const res = JSON.parse(
        doc.insertDateField(
          Number(args.section ?? 0),
          Number(args.paragraph ?? 0),
          Number(args.charOffset ?? 0),
          String(args.command ?? 'yyyy-MM-dd'),
          String(args.text ?? '')
        )
      );
      callbacks.renderAll();
      return res;
    }
    case 'insertFileNameField': {
      const res = JSON.parse(
        doc.insertFileNameField(
          Number(args.section ?? 0),
          Number(args.paragraph ?? 0),
          Number(args.charOffset ?? 0),
          Boolean(args.editable),
          String(args.text ?? '')
        )
      );
      callbacks.renderAll();
      return res;
    }
    case 'setCodeFieldTexts': {
      const res = JSON.parse(doc.setCodeFieldTexts(JSON.stringify(args.pairs ?? [])));
      callbacks.renderAll();
      return res;
    }
    case 'convertParagraphChars': {
      const res = JSON.parse(
        doc.convertParagraphChars(
          Number(args.section ?? 0),
          Number(args.paragraph ?? 0),
          String(args.text ?? '')
        )
      );
      callbacks.renderAll();
      return res;
    }
    case 'setOutlineNumberingStyle': {
      const res = JSON.parse(
        doc.setOutlineNumberingStyle(
          Number(args.numberingId ?? 0),
          Number(args.start ?? 1),
          JSON.stringify(args.formats ?? ['^1.', '^1.^2.', '^1.^2.^3.'])
        )
      );
      callbacks.renderAll();
      return res;
    }
    case 'runAction': {
      const actionId = String(args.actionId ?? '');
      if (args.params && typeof args.params === 'object') {
        const pset = hwpctl.CreateSet(actionId);
        for (const [k, v] of Object.entries(args.params as Record<string, string | number | boolean>)) {
          pset.SetItem(k, v);
        }
        hwpctl.HAction.Execute(actionId, pset);
      } else {
        hwpctl.HAction.Run(actionId);
      }
      return { ok: true };
    }
    default:
      throw new Error(`Unsupported automation.execute command: ${command}`);
  }
}
