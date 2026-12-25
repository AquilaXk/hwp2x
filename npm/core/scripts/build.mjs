#!/usr/bin/env node
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const pkgRoot = path.resolve(__dirname, '..');
const repoRoot = path.resolve(pkgRoot, '..', '..');
const distDir = path.join(pkgRoot, 'dist');
const pkgWasmDir = path.join(pkgRoot, 'pkg');

function resolveTsc() {
  const candidates = [
    process.env.TSC_BIN,
    path.join(pkgRoot, 'node_modules', '.bin', 'tsc'),
    path.join(repoRoot, 'hwp2x-studio', 'node_modules', '.bin', 'tsc'),
  ].filter(Boolean);

  for (const candidate of candidates) {
    if (fs.existsSync(candidate)) {
      return candidate;
    }
  }
  return 'tsc';
}

function assertExists(filePath, label) {
  if (!fs.existsSync(filePath)) {
    throw new Error(`@hwp2x/core build failed: missing ${label} at ${filePath}`);
  }
}

assertExists(path.join(pkgWasmDir, 'hwp2x.js'), 'WASM JS glue (pkg/hwp2x.js)');
assertExists(path.join(pkgWasmDir, 'hwp2x.d.ts'), 'WASM TypeScript definitions (pkg/hwp2x.d.ts)');
assertExists(path.join(pkgWasmDir, 'hwp2x_bg.wasm'), 'WASM binary (pkg/hwp2x_bg.wasm)');

fs.rmSync(distDir, { recursive: true, force: true });

const tscBin = resolveTsc();
execFileSync(tscBin, ['-p', path.join(pkgRoot, 'tsconfig.json')], {
  cwd: pkgRoot,
  stdio: 'inherit',
});

// Because src/index.ts imports ../../../hwp2x-shared/src/index.js, tsc emits
// dist/npm/core/src/index.{js,d.ts} and dist/hwp2x-shared/src/*.{js,d.ts}.
// Flatten into standalone dist/index.{js,d.ts} + dist/shared/*.{js,d.ts} so the
// published npm package has zero external path dependencies and ../pkg/hwp2x.js
// resolves cleanly from dist/index.js.
const nestedEntryDir = path.join(distDir, 'npm', 'core', 'src');
const nestedSharedDir = path.join(distDir, 'hwp2x-shared', 'src');
const flatSharedDir = path.join(distDir, 'shared');

assertExists(path.join(nestedEntryDir, 'index.js'), 'compiled entry index.js');
assertExists(path.join(nestedEntryDir, 'index.d.ts'), 'compiled entry index.d.ts');
assertExists(nestedSharedDir, 'compiled hwp2x-shared output');

fs.mkdirSync(flatSharedDir, { recursive: true });
for (const entry of fs.readdirSync(nestedSharedDir)) {
  fs.renameSync(path.join(nestedSharedDir, entry), path.join(flatSharedDir, entry));
}

for (const filename of ['index.js', 'index.d.ts']) {
  const srcPath = path.join(nestedEntryDir, filename);
  const dstPath = path.join(distDir, filename);
  const raw = fs.readFileSync(srcPath, 'utf8');
  const rewritten = raw.replace(
    /(['"])\.\.\/\.\.\/\.\.\/hwp2x-shared\/src\/index\.js\1/g,
    '$1./shared/index.js$1'
  );
  if (rewritten.includes('hwp2x-shared/src')) {
    throw new Error(`@hwp2x/core build failed: unresolved hwp2x-shared import in ${filename}`);
  }
  fs.writeFileSync(dstPath, rewritten, 'utf8');
}

fs.rmSync(path.join(distDir, 'npm'), { recursive: true, force: true });
fs.rmSync(path.join(distDir, 'hwp2x-shared'), { recursive: true, force: true });

assertExists(path.join(distDir, 'index.js'), 'flattened dist/index.js');
assertExists(path.join(distDir, 'index.d.ts'), 'flattened dist/index.d.ts');
assertExists(path.join(flatSharedDir, 'index.js'), 'flattened dist/shared/index.js');
assertExists(path.join(flatSharedDir, 'index.d.ts'), 'flattened dist/shared/index.d.ts');

console.log('@hwp2x/core build complete: standalone dist/ + pkg/ ready.');
