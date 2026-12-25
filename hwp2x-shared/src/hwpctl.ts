import type { WasmHwpDocumentLike } from './types.js';

export interface JsParameterSet {
  set_id: string;
  items: Record<string, string | number | boolean>;
  SetItem(key: string, value: string | number | boolean): void;
  Item(key: string): string | number | boolean | undefined;
}

export interface HwpCtlBridge {
  CreateSet(setId: string): JsParameterSet;
  HAction: {
    Run(actionId: string): boolean;
    Execute(actionId: string, pset: JsParameterSet): boolean;
  };
  GetFieldList(): string[];
  GetFieldText(name: string): string;
  PutFieldText(name: string, text: string): void;
}

/**
 * Hancom Web Editor (`hwpctl`) compatible JavaScript API wrapper around a `HwpDocument`.
 */
export function createHwpCtl(
  doc: WasmHwpDocumentLike,
  onMutate?: () => void
): HwpCtlBridge {
  return {
    CreateSet(setId: string): JsParameterSet {
      const items: Record<string, string | number | boolean> = {};
      return {
        set_id: setId,
        items,
        SetItem(key, value) {
          items[key] = value;
        },
        Item(key) {
          return items[key];
        },
      };
    },
    HAction: {
      Run(actionId: string): boolean {
        const ok = doc.runHwpCtlAction(actionId);
        if (ok && onMutate) onMutate();
        return ok;
      },
      Execute(actionId: string, pset: JsParameterSet): boolean {
        const payload = JSON.stringify({ set_id: pset.set_id, items: pset.items });
        const ok = doc.runHwpCtlAction(actionId, payload);
        if (ok && onMutate) onMutate();
        return ok;
      },
    },
    GetFieldList(): string[] {
      return JSON.parse(doc.fieldListJson()) as string[];
    },
    GetFieldText(name: string): string {
      return doc.getFieldText(name) ?? '';
    },
    PutFieldText(name: string, text: string): void {
      doc.putFieldText(name, text);
      if (onMutate) onMutate();
    },
  };
}
