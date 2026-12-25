# `@hwp2x/editor`

3-line embeddable clean-room **HWP / HWPX / HML** web editor component backed by [`hwp2x`](https://github.com/AquilaXk/hwp2x) and [`@hwp2x/core`](https://www.npmjs.com/package/@hwp2x/core), with `hwpctl` action dispatch and typed `postMessage` bridge.

Licensed under **Apache-2.0**.

## Installation

```bash
npm install @hwp2x/editor @hwp2x/core
```

## 3-Line Quick Start

```ts
import { createEditor } from '@hwp2x/editor';

const editor = await createEditor('#editor', {
  studioUrl: '/hwp2x-studio/index.html',
  renderer: 'canvas2d',
  height: '720px',
});

// Load an .hwp / .hwpx / .hml file
editor.openBytes(fileBytes, 'proposal.hwp');

// Export to PDF, HWPX, SVG, Markdown, EPUB 3.3, or H2GPU1 binary wire
const pdfBytes = await editor.requestExport('pdf');
const hqlJson = await editor.requestHqlQuery('SELECT text FROM paragraphs LIMIT 10');
const ragJsonl = await editor.requestRagJsonl(512);
```

## API Overview

- `createEditor(target, options?)` — Mounts the iframe editor into a CSS selector or `HTMLElement` and resolves to an `EmbeddedHwp2xEditor`.
- **Document & Editing**: `openBytes`, `loadDoclang`, `putFieldText`, `runAction`, `undo`, `redo`.
- **Export & Pipelines**: `requestExport(format)` (`'hwp' | 'hwpx' | 'pdf' | 'svg' | 'html-fixed' | 'html-semantic' | 'markdown' | 'doclang' | 'epub3' | 'gpu-wire'`), `requestThreatScan`, `requestValidation`, `requestHqlQuery`, `requestRagJsonl`, `requestKoreanLint`, `requestForensicsAudit`, `requestAutoFix`, `requestFillTemplate`.
- **Lifecycle**: `destroy()` cleanly removes the `message` listener and iframe.

## Links

- Repository: [https://github.com/AquilaXk/hwp2x](https://github.com/AquilaXk/hwp2x)
- Bug Reports: [https://github.com/AquilaXk/hwp2x/issues](https://github.com/AquilaXk/hwp2x/issues)
- License: [Apache-2.0](LICENSE)
