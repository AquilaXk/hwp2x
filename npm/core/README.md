# `@hwp2x/core`

Clean-room Rust + WebAssembly SDK for **HWP 5.0**, **HWP 3.x**, **HWPX (KS X 6101 / OWPML)**, **HML (HWPML 2.91)**, **PDF**, and **EPUB 3.3** document parsing, editing, layout, multi-plane rendering, HQL querying, RAG chunking, Korean linting, and binary forensics.

Part of [`hwp2x`](https://github.com/AquilaXk/hwp2x) — licensed under **Apache-2.0**.

## Installation

```bash
npm install @hwp2x/core
```

## Quick Start (Browser / ESM)

```ts
import init, {
  HwpDocument,
  replayPageLayerTree,
  queryHql,
  extractRagChunks,
  koreanLint,
  forensicsAudit,
  exportEpub3,
  fillTemplateHwpx,
  diffDocuments,
} from '@hwp2x/core';

await init();

const bytes = new Uint8Array(await (await fetch('/sample.hwp')).arrayBuffer());
const doc = new HwpDocument(bytes);

console.log(doc.getInfo());
const tree = JSON.parse(doc.renderPageLayerTree(0));
replayPageLayerTree(canvas.getContext('2d')!, tree);

// Stateless WASM pipelines
const hql = queryHql(bytes, 'SELECT text FROM paragraphs LIMIT 10');
const chunks = extractRagChunks(bytes, 512);
const diagnostics = koreanLint(bytes);
const report = forensicsAudit(bytes);
const epubBytes = exportEpub3(bytes);
```

## Quick Start (Node.js 18+)

```mjs
import { readFile } from 'node:fs/promises';
import { createRequire } from 'node:module';
import init, { HwpDocument, queryHql, extractRagChunks } from '@hwp2x/core';

const require = createRequire(import.meta.url);
const wasmBytes = await readFile(require.resolve('@hwp2x/core/pkg/hwp2x_bg.wasm'));
await init({ module_or_path: wasmBytes });

const bytes = new Uint8Array(await readFile('sample.hwp'));
const doc = new HwpDocument(bytes);
console.log(doc.pageCount(), queryHql(bytes, 'SELECT text FROM paragraphs LIMIT 5'));
```

## Key Exports

| Export | Description |
| --- | --- |
| `init` / `HwpDocument` | WebAssembly initializer and stateful CQRS document session |
| `replayPageLayerTree` | 4-plane Canvas2D Paint IR v1 replayer (`background`, `behindText`, `body`, `inFrontOfText`) |
| `createHwpCtl` | `hwpctl`-compatible action & parameter-set bridge |
| `queryHql` / `query_hql_json` | Declarative HQL query engine |
| `extractRagChunks` / `extractRagJsonl` | Layout-aware hierarchical RAG chunking |
| `koreanLint` / `forensicsAudit` / `autoFixHwpx` | Korean spacing linter, polyglot/DRM forensics, and auto-repair |
| `exportEpub3` / `fillTemplateHwpx` / `diffDocuments` | W3C EPUB 3.3 export, split-run-safe templates, and structural AST diff |
| `convertEquationSyntax` | Convert between Hancom EqEdit, LaTeX, Typst, AsciiMath, SymPy, and MathML |
| `renderPageGpuWire` / `parseGpuWireHeader` | Zero-copy `H2GPU1` binary wire format for WebGPU/WebGL2 |

## Subpath Exports

- `@hwp2x/core` — High-level TypeScript/ESM wrapper, Paint IR replayer, `hwpctl` bridge, and types
- `@hwp2x/core/wasm` — Direct `wasm-bindgen` web bindings (`pkg/hwp2x.js` + `pkg/hwp2x.d.ts`)
- `@hwp2x/core/pkg/hwp2x_bg.wasm` — Raw WebAssembly binary asset

## Links

- Repository: [https://github.com/AquilaXk/hwp2x](https://github.com/AquilaXk/hwp2x)
- Bug Reports: [https://github.com/AquilaXk/hwp2x/issues](https://github.com/AquilaXk/hwp2x/issues)
- License: [Apache-2.0](LICENSE)
