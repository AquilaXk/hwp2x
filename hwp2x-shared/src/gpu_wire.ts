import type { GpuWireHeader, GpuWireSectionEntry, RagChunk } from './types.js';

export const H2GPU1_MAGIC = 'H2GPU1';
export const H2GPU1_HEADER_SIZE = 32;
export const H2GPU1_META_SIZE = 32;
export const H2GPU1_SECTION_ENTRY_SIZE = 16;

/**
 * Zero-copy parser for the `H2GPU1` binary GPU wire header, frame metadata block,
 * and 4-byte-aligned section offset table emitted by `render_page_gpu_wire`.
 */
export function parseGpuWireHeader(bytes: Uint8Array): GpuWireHeader {
  const minHeaderBytes = H2GPU1_HEADER_SIZE + H2GPU1_META_SIZE;
  if (bytes.byteLength < minHeaderBytes) {
    throw new Error(
      `Invalid H2GPU1 buffer: expected at least ${minHeaderBytes} bytes, got ${bytes.byteLength}`
    );
  }

  const magic = String.fromCharCode(
    bytes[0],
    bytes[1],
    bytes[2],
    bytes[3],
    bytes[4],
    bytes[5]
  );
  if (magic !== H2GPU1_MAGIC) {
    throw new Error(`Invalid H2GPU1 magic: expected "${H2GPU1_MAGIC}", got "${magic}"`);
  }

  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const version = view.getUint16(6, true);
  const flags = view.getUint32(8, true);
  const pageIndex = view.getUint32(12, true);
  const revision = view.getBigUint64(16, true);
  const sectionCount = view.getUint32(24, true);
  const crc32 = view.getUint32(28, true);

  const viewportWidth = view.getFloat32(32, true);
  const viewportHeight = view.getFloat32(36, true);
  const devicePixelRatio = view.getFloat32(40, true);
  const atlasPageWidth = view.getUint16(44, true);
  const atlasPageHeight = view.getUint16(46, true);
  const atlasGeneration = view.getBigUint64(48, true);
  const culledCommandCount = view.getUint32(56, true);

  const tableEnd = minHeaderBytes + sectionCount * H2GPU1_SECTION_ENTRY_SIZE;
  if (bytes.byteLength < tableEnd) {
    throw new Error(
      `Truncated H2GPU1 section table: expected ${tableEnd} bytes, got ${bytes.byteLength}`
    );
  }

  const sections: GpuWireSectionEntry[] = [];
  for (let i = 0; i < sectionCount; i++) {
    const base = minHeaderBytes + i * H2GPU1_SECTION_ENTRY_SIZE;
    sections.push({
      kind: view.getUint32(base, true),
      byteOffset: view.getUint32(base + 4, true),
      byteLen: view.getUint32(base + 8, true),
      elementCount: view.getUint32(base + 12, true),
    });
  }

  return {
    magic,
    version,
    flags,
    pageIndex,
    revision,
    sectionCount,
    crc32,
    viewportWidth,
    viewportHeight,
    devicePixelRatio,
    atlasPageWidth,
    atlasPageHeight,
    atlasGeneration,
    culledCommandCount,
    sections,
  };
}

/**
 * Parse newline-delimited RAG JSONL produced by `extract_rag_jsonl` into typed `RagChunk[]`.
 */
export function parseRagJsonl(jsonl: string): RagChunk[] {
  return jsonl
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter((line) => line.length > 0)
    .map((line) => JSON.parse(line) as RagChunk);
}
