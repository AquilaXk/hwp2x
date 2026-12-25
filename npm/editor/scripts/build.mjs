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

fs.rmSync(distDir, { recursive: true, force: true });

const tscBin = resolveTsc();
execFileSync(tscBin, ['-p', path.join(pkgRoot, 'tsconfig.json')], {
  cwd: pkgRoot,
  stdio: 'inherit',
});

for (const filename of ['index.js', 'index.d.ts']) {
  const filePath = path.join(distDir, filename);
  if (!fs.existsSync(filePath)) {
    throw new Error(`@hwp2x/editor build failed: missing dist/${filename}`);
  }
}

console.log('@hwp2x/editor build complete: dist/ ready.');
