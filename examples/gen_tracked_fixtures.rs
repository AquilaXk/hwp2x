// SPDX-License-Identifier: Apache-2.0
// Deterministic tracked sample corpus generator for hwp2x.
//
// Produces 20 self-authored, copyright-clean (Apache-2.0) documents under
// `fixtures/samples/` plus `fixtures/samples/MANIFEST.sha256.tsv`.
// Run with: `cargo run --example gen_tracked_fixtures`

use aes::cipher::{BlockCipherEncrypt, KeyInit};
use aes::{Aes128, Aes256};
use base64::Engine as _;
use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use flate2::{Compression, Crc};
use hwp2x::model::{
    Alignment, ApplyPageTarget, CharShape, ChartKind, ChartObject, ChartSeries, Document,
    DocumentLossless, EquationObject, FootnoteObject, HeaderFooter, InlineControl, ParaShape,
    Paragraph, Run, Section, ShapeKind, ShapeObject, Table, VerticalTextMode,
};
use hwp2x::{
    ColorRef, HwpUnit, PdfRenderOptions, RenderProfile, SerializeFormat, SerializeOptions,
    layout_document_to_paint_document, parse_bytes, render_paint_document_to_pdf,
    serialize_document, serialize_document_lossless,
};
use std::collections::BTreeMap;
use std::error::Error;
use std::fs;
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};
use zip::{CompressionMethod, ZipArchive};

const FIXTURE_PASSWORD: &str = "123456";
const SOURCE_TAG: &str = "self-authored:examples/gen_tracked_fixtures.rs";
const LICENSE_SPDX: &str = "Apache-2.0";
const HWP5_FLAG_ENCRYPTED: u32 = 0x02;
const HWP3_SIGNATURE: &[u8; 30] = b"HWP Document File V3.00 \x1a\x01\x02\x03\x04\x05";

struct GeneratedFixture {
    rel_path: &'static str,
    category: &'static str,
    bytes: Vec<u8>,
}

fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = data.to_vec();
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in padded.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }
    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut block = [0u8; 64];
    if key.len() > 64 {
        let digest = sha256(key);
        block[..32].copy_from_slice(&digest);
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let mut inner = Vec::with_capacity(64 + data.len());
    for b in block {
        inner.push(b ^ 0x36);
    }
    inner.extend_from_slice(data);
    let inner_hash = sha256(&inner);
    let mut outer = Vec::with_capacity(64 + 32);
    for b in block {
        outer.push(b ^ 0x5c);
    }
    outer.extend_from_slice(&inner_hash);
    sha256(&outer)
}

fn pbkdf2_hmac_sha256(password: &[u8], salt: &[u8], iterations: u32, dk_len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(dk_len);
    let mut block_idx = 1u32;
    while out.len() < dk_len {
        let mut msg = Vec::with_capacity(salt.len() + 4);
        msg.extend_from_slice(salt);
        msg.extend_from_slice(&block_idx.to_be_bytes());
        let mut u = hmac_sha256(password, &msg);
        let mut acc = u;
        for _ in 1..iterations {
            u = hmac_sha256(password, &u);
            for (dst, src) in acc.iter_mut().zip(u.iter()) {
                *dst ^= *src;
            }
        }
        let take = (dk_len - out.len()).min(32);
        out.extend_from_slice(&acc[..take]);
        block_idx += 1;
    }
    out
}

fn encrypt_aes256_cbc_pkcs7(plaintext: &[u8], key: &[u8; 32], iv: &[u8; 16]) -> Vec<u8> {
    let cipher = Aes256::new_from_slice(key).expect("valid 32-byte AES-256 key");
    let pad = 16 - (plaintext.len() % 16);
    let mut buf = Vec::with_capacity(plaintext.len() + pad);
    buf.extend_from_slice(plaintext);
    buf.resize(plaintext.len() + pad, pad as u8);
    let mut prev = *iv;
    for chunk in buf.as_chunks_mut::<16>().0 {
        for (dst, p) in chunk.iter_mut().zip(prev.iter()) {
            *dst ^= *p;
        }
        let mut block = aes::Block::from(*chunk);
        cipher.encrypt_block(&mut block);
        chunk.copy_from_slice(&block);
        prev.copy_from_slice(chunk);
    }
    buf
}

fn encrypt_aes128_cbc_pkcs7(plaintext: &[u8], key: &[u8; 16], iv: &[u8; 16]) -> Vec<u8> {
    let cipher = Aes128::new_from_slice(key).expect("valid 16-byte AES-128 key");
    let pad = 16 - (plaintext.len() % 16);
    let mut buf = Vec::with_capacity(plaintext.len() + pad);
    buf.extend_from_slice(plaintext);
    buf.resize(plaintext.len() + pad, pad as u8);
    let mut prev = *iv;
    for chunk in buf.as_chunks_mut::<16>().0 {
        for (dst, p) in chunk.iter_mut().zip(prev.iter()) {
            *dst ^= *p;
        }
        let mut block = aes::Block::from(*chunk);
        cipher.encrypt_block(&mut block);
        chunk.copy_from_slice(&block);
        prev.copy_from_slice(chunk);
    }
    buf
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = sha256(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

type ZipCdEntry = (Vec<u8>, u16, u32, u32, u32, u32);

struct SimpleZipBuilder {
    buf: Vec<u8>,
    cd: Vec<ZipCdEntry>,
}

impl SimpleZipBuilder {
    fn new() -> Self {
        Self {
            buf: Vec::new(),
            cd: Vec::new(),
        }
    }

    fn add_entry(
        &mut self,
        name: &str,
        data: &[u8],
        deflate_level: Option<u32>,
    ) -> Result<(), Box<dyn Error>> {
        let mut crc_h = Crc::new();
        crc_h.update(data);
        let crc = crc_h.sum();
        let (method, payload) = match deflate_level {
            None => (0u16, data.to_vec()),
            Some(lvl) => {
                let mut enc = DeflateEncoder::new(Vec::new(), Compression::new(lvl));
                enc.write_all(data)?;
                (8u16, enc.finish()?)
            }
        };
        let off = self.buf.len() as u32;
        let nb = name.as_bytes();
        self.buf.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
        self.buf.extend_from_slice(&20u16.to_le_bytes());
        self.buf.extend_from_slice(&0x0800u16.to_le_bytes());
        self.buf.extend_from_slice(&method.to_le_bytes());
        self.buf.extend_from_slice(&0u16.to_le_bytes());
        self.buf.extend_from_slice(&0x0021u16.to_le_bytes());
        self.buf.extend_from_slice(&crc.to_le_bytes());
        self.buf
            .extend_from_slice(&(payload.len() as u32).to_le_bytes());
        self.buf
            .extend_from_slice(&(data.len() as u32).to_le_bytes());
        self.buf.extend_from_slice(&(nb.len() as u16).to_le_bytes());
        self.buf.extend_from_slice(&0u16.to_le_bytes());
        self.buf.extend_from_slice(nb);
        self.buf.extend_from_slice(&payload);
        self.cd.push((
            nb.to_vec(),
            method,
            crc,
            payload.len() as u32,
            data.len() as u32,
            off,
        ));
        Ok(())
    }

    fn finish(mut self) -> Vec<u8> {
        let cd_off = self.buf.len() as u32;
        for (nb, method, crc, comp, uncomp, off) in &self.cd {
            self.buf.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
            self.buf
                .extend_from_slice(&((3u16 << 8) | 20).to_le_bytes());
            self.buf.extend_from_slice(&20u16.to_le_bytes());
            self.buf.extend_from_slice(&0x0800u16.to_le_bytes());
            self.buf.extend_from_slice(&method.to_le_bytes());
            self.buf.extend_from_slice(&0u16.to_le_bytes());
            self.buf.extend_from_slice(&0x0021u16.to_le_bytes());
            self.buf.extend_from_slice(&crc.to_le_bytes());
            self.buf.extend_from_slice(&comp.to_le_bytes());
            self.buf.extend_from_slice(&uncomp.to_le_bytes());
            self.buf.extend_from_slice(&(nb.len() as u16).to_le_bytes());
            self.buf.extend_from_slice(&0u16.to_le_bytes());
            self.buf.extend_from_slice(&0u16.to_le_bytes());
            self.buf.extend_from_slice(&0u16.to_le_bytes());
            self.buf.extend_from_slice(&0u16.to_le_bytes());
            self.buf
                .extend_from_slice(&(0o100_644u32 << 16).to_le_bytes());
            self.buf.extend_from_slice(&off.to_le_bytes());
            self.buf.extend_from_slice(nb);
        }
        let cd_sz = (self.buf.len() as u32) - cd_off;
        let cnt = self.cd.len() as u16;
        self.buf.extend_from_slice(&0x0605_4B50u32.to_le_bytes());
        self.buf.extend_from_slice(&0u16.to_le_bytes());
        self.buf.extend_from_slice(&0u16.to_le_bytes());
        self.buf.extend_from_slice(&cnt.to_le_bytes());
        self.buf.extend_from_slice(&cnt.to_le_bytes());
        self.buf.extend_from_slice(&cd_sz.to_le_bytes());
        self.buf.extend_from_slice(&cd_off.to_le_bytes());
        self.buf.extend_from_slice(&0u16.to_le_bytes());
        self.buf
    }
}

fn build_multipage_report() -> Document {
    let mut doc = Document::new_blank();
    doc.summary.title = "hwp2x Multi-Page Synthetic Report".to_string();
    doc.summary.author = "hwp2x".to_string();
    doc.summary.subject = "Tracked multi-page layout and benchmark fixture".to_string();

    let h1_cs = doc.doc_info.push_char_shape(CharShape {
        base_size: HwpUnit::from_pt(16.0),
        bold: true,
        text_color: ColorRef::rgb(20, 46, 88),
        ..CharShape::default()
    });
    let h2_cs = doc.doc_info.push_char_shape(CharShape {
        base_size: HwpUnit::from_pt(13.0),
        bold: true,
        text_color: ColorRef::rgb(38, 72, 120),
        ..CharShape::default()
    });
    let body_cs = doc.doc_info.push_char_shape(CharShape {
        base_size: HwpUnit::from_pt(10.5),
        ..CharShape::default()
    });

    let h1_ps = doc.doc_info.push_para_shape(ParaShape {
        alignment: Alignment::Left,
        space_before: HwpUnit::from_pt(10.0),
        space_after: HwpUnit::from_pt(6.0),
        line_spacing_value: 150,
        ..ParaShape::default()
    });
    let h2_ps = doc.doc_info.push_para_shape(ParaShape {
        alignment: Alignment::Left,
        space_before: HwpUnit::from_pt(8.0),
        space_after: HwpUnit::from_pt(4.0),
        line_spacing_value: 150,
        ..ParaShape::default()
    });
    let body_ps = doc.doc_info.push_para_shape(ParaShape {
        alignment: Alignment::Justify,
        space_after: HwpUnit::from_pt(6.0),
        line_spacing_value: 165,
        ..ParaShape::default()
    });

    let sec = &mut doc.sections[0];
    sec.headers.push(HeaderFooter {
        is_footer: false,
        target: ApplyPageTarget::Both,
        paragraphs: vec![Paragraph::from_text(
            "hwp2x Tracked Multi-Page Benchmark Report (Apache-2.0)",
        )],
    });
    sec.footers.push(HeaderFooter {
        is_footer: true,
        target: ApplyPageTarget::Both,
        paragraphs: vec![Paragraph::from_text(
            "Deterministic Layout & Round-Trip Verification Corpus",
        )],
    });

    let content_w = sec.page_def.content_width();
    sec.paragraphs.clear();

    sec.paragraphs.push(Paragraph::styled_text(
        h1_ps,
        h1_cs,
        "2026 플랫폼 문서 처리 성능 및 품질 보고서 (Multi-Page Report)",
    ));

    let chapters = [
        (
            "1. 개요 및 설계 목표 (Executive Summary)",
            "본 문서는 순수 Rust 문서 엔진의 다중 페이지 분할, 한글과 영문 혼용 줄바꿈, 표 행 분할, 각주 배치 및 결정적 PDF/SVG/PNG 렌더링 회귀를 검증하기 위해 작성된 합성 보고서입니다. Every paragraph combines Korean prose and Latin identifiers such as HWP 5.0, HWPX, HML 2.91, and ISO 32000-1 PDF to exercise mixed-script line breaking and pagination.",
            "각주 1: 모든 수치는 추적 가능한 결정적 픽스처에서 재현됩니다.",
        ),
        (
            "2. 컨테이너 및 스트림 무결성 (Container Integrity)",
            "MS-CFB v3 복합 파일 구조와 PKWARE ZIP 기반 OWPML 패키지는 비신뢰 입력 경로에서 바이트 상한, 엔트리 수 상한, 누적 압축 해제 상한을 엄격히 강제합니다. Deterministic serialization omits wall-clock timestamps so repeated exports yield identical SHA-256 digests across macOS, Linux, and Windows toolchains.",
            "각주 2: ParseLimits::standard()는 단일 엔트리 64 MiB와 누적 256 MiB 상한을 적용합니다.",
        ),
        (
            "3. 다중 행 표 분할 및 수식 재계산 (Table Pagination & Formulas)",
            "대형 업무 보고서에는 다수의 항목과 금액이 포함된 요약표가 포함되며, 페이지 하단 경계에서 행 단위 분할과 헤더 유지가 일관되게 동작해야 합니다. Cell formulas use topological DAG evaluation so dependent totals remain deterministic after edits and cross-format serialization.",
            "각주 3: 표 수식은 순환 참조를 탐지하고 오류를 안전하게 보고합니다.",
        ),
        (
            "4. 타이포그래피 및 벡터 렌더링 (Typography & Vector Rendering)",
            "문단 정렬(왼쪽, 가운데, 오른쪽, 양쪽 맞춤), 줄 간격 비율, 자간, 문단 앞뒤 여백, 그리고 벡터 도형 및 수식 배치는 중간 페인트 명령열(PaintDocument)로 정규화된 뒤 SVG, PNG, PDF 백엔드로 출력됩니다. Fixed coordinate snapping keeps cross-format pixel mismatch well below the 2.0% threshold.",
            "각주 4: 시각 회귀 테스트는 HWP 5.0과 HWPX 쌍의 페이지 0 픽셀 차이를 검증합니다.",
        ),
        (
            "5. 검증 결과 및 결론 (Verification Summary)",
            "정적 위생 검사, 공개 API 스냅샷, SemVer 호환성 점검, 그리고 추적 코퍼스 통합 테스트는 매 커밋마다 동일 환경에서 자동 실행됩니다. By keeping all tracked fixtures under 1 MiB and licensed under Apache-2.0, CI remains fast, reproducible, and completely free of external proprietary files.",
            "각주 5: 이 보고서는 fixtures/samples/valid/multipage_report.{hwp,hwpx}로 추적됩니다.",
        ),
    ];

    for (idx, (heading, body, note_text)) in chapters.iter().enumerate() {
        sec.paragraphs
            .push(Paragraph::styled_text(h2_ps, h2_cs, *heading));

        for rep in 0..4 {
            let mut p = Paragraph {
                para_shape_id: body_ps,
                ..Paragraph::default()
            };
            p.runs.push(Run::text(
                body_cs,
                format!("[{}.{}] {body}", idx + 1, rep + 1),
            ));
            if rep == 0 {
                p.runs.push(Run::control(
                    body_cs,
                    InlineControl::Footnote(Box::new(FootnoteObject {
                        number: (idx + 1) as u16,
                        is_endnote: false,
                        paragraphs: vec![Paragraph::from_text(*note_text)],
                    })),
                ));
            }
            sec.paragraphs.push(p);
        }

        let mut table = Table::new_grid((idx + 10) as u32, 7, 4, content_w);
        let headers = ["구분", "항목 코드", "측정값(ms)", "비고"];
        for (c_idx, label) in headers.iter().enumerate() {
            if let Some(cell) = table.cell_mut(0, c_idx) {
                cell.paragraphs = vec![Paragraph::from_text(*label)];
            }
        }
        for row in 1..7 {
            let code = format!("MOD-{:02}-{:02}", idx + 1, row);
            let ms = ((idx + 1) * 10 + row * 3).to_string();
            let note = format!("검증 통과 #{row}");
            if let Some(cell) = table.cell_mut(row, 0) {
                cell.paragraphs = vec![Paragraph::from_text(format!("단계 {row}"))];
            }
            if let Some(cell) = table.cell_mut(row, 1) {
                cell.paragraphs = vec![Paragraph::from_text(code)];
            }
            if let Some(cell) = table.cell_mut(row, 2) {
                cell.paragraphs = vec![Paragraph::from_text(ms)];
            }
            if let Some(cell) = table.cell_mut(row, 3) {
                cell.paragraphs = vec![Paragraph::from_text(note)];
            }
        }
        sec.paragraphs.push(Paragraph::with_table(table));
    }

    doc
}

fn build_typography_math() -> DocumentLossless {
    let mut doc = Document::new_blank();
    doc.summary.title = "Typography, Vertical Writing, Ruby & Equations".to_string();
    doc.summary.author = "hwp2x".to_string();

    let title_cs = doc.doc_info.push_char_shape(CharShape {
        base_size: HwpUnit::from_pt(15.0),
        bold: true,
        text_color: ColorRef::rgb(24, 52, 96),
        ..CharShape::default()
    });
    let italic_cs = doc.doc_info.push_char_shape(CharShape {
        base_size: HwpUnit::from_pt(11.0),
        italic: true,
        ..CharShape::default()
    });

    let left_ps = doc.doc_info.push_para_shape(ParaShape {
        alignment: Alignment::Left,
        space_after: HwpUnit::from_pt(5.0),
        ..ParaShape::default()
    });
    let center_ps = doc.doc_info.push_para_shape(ParaShape {
        alignment: Alignment::Center,
        space_after: HwpUnit::from_pt(5.0),
        ..ParaShape::default()
    });
    let right_ps = doc.doc_info.push_para_shape(ParaShape {
        alignment: Alignment::Right,
        space_after: HwpUnit::from_pt(5.0),
        ..ParaShape::default()
    });
    let justify_ps = doc.doc_info.push_para_shape(ParaShape {
        alignment: Alignment::Justify,
        space_after: HwpUnit::from_pt(6.0),
        line_spacing_value: 160,
        ..ParaShape::default()
    });

    let sec0 = &mut doc.sections[0];
    sec0.paragraphs.clear();
    sec0.paragraphs.push(Paragraph::styled_text(
        center_ps,
        title_cs,
        "조판·덧말·세로쓰기·수식 회귀 문서 (Typography & Math)",
    ));
    sec0.paragraphs.push(Paragraph::styled_text(
        left_ps,
        0,
        "왼쪽 정렬 문단: 한글과 영문(Left aligned mixed Korean and Latin text) 조판 검증.",
    ));
    sec0.paragraphs.push(Paragraph::styled_text(
        right_ps,
        italic_cs,
        "오른쪽 정렬 문단: Right-aligned italic metadata line — 2026-01-01",
    ));
    sec0.paragraphs.push(Paragraph::styled_text(
        justify_ps,
        0,
        "양쪽 맞춤 문단: 본 문단은 양쪽 정렬과 금칙 처리(Kinsoku), 공백 분배 및 덧말(Ruby) 표기가 HWP 5.0, HWPX, HML 간에 일관되게 보존되는지 확인합니다.",
    ));

    // Paragraph carrying a lossless Ruby/Dutmal annotation attached via ParagraphExt below.
    sec0.paragraphs.push(Paragraph::styled_text(
        left_ps,
        0,
        "덧말 표기 예시: 대한민국 (大韓民國) 표준 문서 형식",
    ));

    // Multiple Equation v6.0 scripts
    sec0.paragraphs
        .push(Paragraph::with_equation(EquationObject::new(
            "int _{0} ^{inf} e^{-x^2} dx = {sqrt{pi}} over {2}",
        )));
    sec0.paragraphs
        .push(Paragraph::with_equation(EquationObject::new(
            "sum _{k=1} ^{n} k^2 = {n(n+1)(2n+1)} over {6}",
        )));

    // Second section: vertical writing mode (tategaki)
    let sec1 = Section {
        vertical_mode: VerticalTextMode::VerticalRotateLatin,
        paragraphs: vec![
            Paragraph::styled_text(
                left_ps,
                title_cs,
                "세로쓰기 구역 (Vertical Writing Section)",
            ),
            Paragraph::styled_text(
                left_ps,
                0,
                "세로 방향 문단 배치와 영문 90도 회전 처리 동작을 검증합니다. Vertical 2026.",
            ),
        ],
        ..Section::default()
    };
    doc.sections.push(sec1);

    let mut lossless = DocumentLossless::from_document(doc);
    lossless.attach_ruby_annotation(0, 4, "大韓民國", "대한민국");
    lossless
}

fn build_legacy_johab_doc() -> Document {
    let mut doc = Document::new_blank();
    doc.summary.title = "Legacy HWP 3.x Johab Fixture".to_string();
    doc.summary.author = "hwp2x".to_string();

    let sec = &mut doc.sections[0];
    sec.headers.push(HeaderFooter {
        is_footer: false,
        target: ApplyPageTarget::Both,
        paragraphs: vec![Paragraph::from_text("HWP 3.x 머리말 테스트")],
    });
    sec.footers.push(HeaderFooter {
        is_footer: true,
        target: ApplyPageTarget::Both,
        paragraphs: vec![Paragraph::from_text("HWP 3.x 꼬리말 테스트")],
    });
    let content_w = sec.page_def.content_width();
    sec.paragraphs = vec![
        Paragraph::from_text("레거시 HWP 3.x 조합형 한글 및 표 검증 문서"),
        Paragraph::from_text(
            "가나다라마바사아자차카타파하 0123456789 ABCDEFGHIJKLMNOPQRSTUVWXYZ abcdefghijklmnopqrstuvwxyz",
        ),
    ];

    let mut table = Table::new_grid(1, 3, 2, content_w);
    if let Some(c) = table.cell_mut(0, 0) {
        c.paragraphs = vec![Paragraph::from_text("구분")];
    }
    if let Some(c) = table.cell_mut(0, 1) {
        c.paragraphs = vec![Paragraph::from_text("내용")];
    }
    if let Some(c) = table.cell_mut(1, 0) {
        c.paragraphs = vec![Paragraph::from_text("인코딩")];
    }
    if let Some(c) = table.cell_mut(1, 1) {
        c.paragraphs = vec![Paragraph::from_text("KSSM 조합형 한글")];
    }
    if let Some(c) = table.cell_mut(2, 0) {
        c.paragraphs = vec![Paragraph::from_text("컨테이너")];
    }
    if let Some(c) = table.cell_mut(2, 1) {
        c.paragraphs = vec![Paragraph::from_text("HWP V3.00 압축 본문")];
    }
    sec.paragraphs.push(Paragraph::with_table(table));
    doc
}

fn build_encrypted_hwp5_bytes() -> Result<Vec<u8>, Box<dyn Error>> {
    let mut doc = Document::new_blank();
    doc.summary.title = "Encrypted HWP 5.0 Fixture".to_string();
    doc.summary.author = "hwp2x".to_string();
    doc.sections[0].paragraphs = vec![
        Paragraph::from_text("암호화된 HWP 5.0 문서 (EncryptVersion=4 AES-256-CBC)"),
        Paragraph::from_text("Password decryption fixture verified with 123456."),
    ];
    let plain_bytes =
        serialize_document(&doc, &SerializeOptions::for_format(SerializeFormat::Hwp5))?;

    let mut src = cfb::CompoundFile::open(Cursor::new(&plain_bytes))?;
    let mut hdr = Vec::new();
    src.open_stream("/FileHeader")?.read_to_end(&mut hdr)?;
    let mut docinfo = Vec::new();
    src.open_stream("/DocInfo")?.read_to_end(&mut docinfo)?;
    let mut sec0 = Vec::new();
    src.open_stream("/BodyText/Section0")?
        .read_to_end(&mut sec0)?;

    let salt = *b"hwp2x-v4-salt-16";
    let iv = *b"hwp2x-v4-iv-16!!";
    let iterations = 1024u32;
    let pw_utf16: Vec<u8> = FIXTURE_PASSWORD
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    let dk = pbkdf2_hmac_sha256(&pw_utf16, &salt, iterations, 32);
    let mut key = [0u8; 32];
    key.copy_from_slice(&dk);
    let mut verifier_input = Vec::with_capacity(32 + 16);
    verifier_input.extend_from_slice(&dk);
    verifier_input.extend_from_slice(&salt);
    let verifier = sha256(&verifier_input);

    let mut v4_bytes = Vec::with_capacity(76);
    v4_bytes.extend_from_slice(&iterations.to_le_bytes());
    v4_bytes.extend_from_slice(&256u32.to_le_bytes());
    v4_bytes.extend_from_slice(&0u32.to_le_bytes()); // SHA-256
    v4_bytes.extend_from_slice(&salt);
    v4_bytes.extend_from_slice(&iv);
    v4_bytes.extend_from_slice(&verifier);

    let old_flags = u32::from_le_bytes([hdr[36], hdr[37], hdr[38], hdr[39]]);
    let new_flags = old_flags | HWP5_FLAG_ENCRYPTED;
    hdr[36..40].copy_from_slice(&new_flags.to_le_bytes());
    hdr[44..48].copy_from_slice(&4u32.to_le_bytes());
    hdr[48..48 + v4_bytes.len()].copy_from_slice(&v4_bytes);

    let enc_docinfo = encrypt_aes256_cbc_pkcs7(&docinfo, &key, &iv);
    let enc_sec0 = encrypt_aes256_cbc_pkcs7(&sec0, &key, &iv);

    let mut out = Cursor::new(Vec::new());
    {
        let mut writer = cfb::CompoundFile::create(&mut out)?;
        writer.create_stream("/FileHeader")?.write_all(&hdr)?;
        writer.create_stream("/DocInfo")?.write_all(&enc_docinfo)?;
        writer.create_storage("/BodyText")?;
        writer
            .create_stream("/BodyText/Section0")?
            .write_all(&enc_sec0)?;
        writer.flush()?;
    }
    Ok(out.into_inner())
}

struct OdfManifestEntry {
    full_path: String,
    unencrypted_size: u64,
    checksum: [u8; 32],
    iv: [u8; 16],
    salt: [u8; 16],
    iteration_count: u32,
}

fn build_manifest_encryption_xml_local(entries: &[OdfManifestEntry]) -> String {
    let b64 = base64::engine::general_purpose::STANDARD;
    let mut xml = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <odf:manifest xmlns:odf=\"urn:oasis:names:tc:opendocument:xmlns:manifest:1.0\">\n",
    );
    for info in entries {
        xml.push_str(&format!(
            "  <odf:file-entry odf:full-path=\"{}\" odf:media-type=\"application/xml\" odf:size=\"{}\">\n",
            info.full_path, info.unencrypted_size
        ));
        xml.push_str(&format!(
            "    <odf:encryption-data odf:checksum-type=\"urn:oasis:names:tc:opendocument:xmlns:manifest:1.0#sha256-1k\" odf:checksum=\"{}\" odf:compressed=\"true\">\n",
            b64.encode(info.checksum)
        ));
        xml.push_str(&format!(
            "      <odf:algorithm odf:algorithm-name=\"http://www.w3.org/2001/04/xmlenc#aes128-cbc\" odf:initialisation-vector=\"{}\"/>\n",
            b64.encode(info.iv)
        ));
        xml.push_str(
            "      <odf:start-key-generation odf:start-key-generation-name=\"http://www.w3.org/2000/09/xmldsig#sha256\" odf:key-size=\"32\"/>\n",
        );
        xml.push_str(&format!(
            "      <odf:key-derivation odf:key-derivation-name=\"PBKDF2\" odf:prf=\"http://www.w3.org/2001/04/xmldsig-more#hmac-sha256\" odf:iteration-count=\"{}\" odf:salt=\"{}\" odf:key-size=\"16\"/>\n",
            info.iteration_count,
            b64.encode(info.salt)
        ));
        xml.push_str("    </odf:encryption-data>\n");
        xml.push_str("  </odf:file-entry>\n");
    }
    xml.push_str("</odf:manifest>\n");
    xml
}

fn build_encrypted_hwpx_bytes() -> Result<Vec<u8>, Box<dyn Error>> {
    let mut doc = Document::new_blank();
    doc.summary.title = "Encrypted HWPX Fixture".to_string();
    doc.summary.author = "hwp2x".to_string();
    doc.sections[0].paragraphs = vec![
        Paragraph::from_text("암호화된 HWPX 문서 (ODF 1.2 PBKDF2-SHA256 AES-128-CBC)"),
        Paragraph::from_text("Encrypted HWPX fixture verified with password 123456."),
    ];
    let plain_hwpx =
        serialize_document(&doc, &SerializeOptions::for_format(SerializeFormat::Hwpx))?;

    let mut archive = ZipArchive::new(Cursor::new(&plain_hwpx))?;
    let mut entries: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    for i in 0..archive.len() {
        let mut f = archive.by_index_raw(i)?;
        if f.is_dir() {
            continue;
        }
        let name = f.name()?.into_owned();
        let method = f.compression();
        let mut raw = Vec::new();
        f.read_to_end(&mut raw)?;
        let data = match method {
            CompressionMethod::Stored => raw,
            CompressionMethod::DEFLATE => {
                let mut dec = DeflateDecoder::new(Cursor::new(&raw));
                let mut out = Vec::new();
                dec.read_to_end(&mut out)?;
                out
            }
            other => return Err(format!("unsupported zip method: {other:?}").into()),
        };
        entries.insert(name, data);
    }

    let encrypted_targets = ["Contents/header.xml", "Contents/section0.xml"];
    let mut enc_infos = Vec::new();
    let mut zw = SimpleZipBuilder::new();
    if let Some(mime) = entries.get("mimetype") {
        zw.add_entry("mimetype", mime, None)?;
    }

    let start_key = sha256(FIXTURE_PASSWORD.as_bytes());
    for (name, data) in &entries {
        if name == "mimetype" || name == "META-INF/manifest.xml" {
            continue;
        }
        if encrypted_targets.contains(&name.as_str()) {
            let mut salt = *b"hwp2x-hwpx-salt0";
            let mut iv = *b"hwp2x-hwpx-iv-00";
            if name.ends_with("section0.xml") {
                salt[15] = b'1';
                iv[15] = b'1';
            }
            let iteration_count = 1024u32;
            let dk = pbkdf2_hmac_sha256(&start_key, &salt, iteration_count, 16);
            let mut key = [0u8; 16];
            key.copy_from_slice(&dk);
            let mut encoder = DeflateEncoder::new(Vec::new(), Compression::default());
            encoder.write_all(data)?;
            let pre_encrypt = encoder.finish()?;
            let checksum = sha256(&pre_encrypt[..pre_encrypt.len().min(1024)]);
            let cipher = encrypt_aes128_cbc_pkcs7(&pre_encrypt, &key, &iv);
            enc_infos.push(OdfManifestEntry {
                full_path: name.clone(),
                unencrypted_size: data.len() as u64,
                checksum,
                iv,
                salt,
                iteration_count,
            });
            zw.add_entry(name, &cipher, None)?;
        } else {
            zw.add_entry(name, data, Some(6))?;
        }
    }

    let manifest_xml = build_manifest_encryption_xml_local(&enc_infos);
    zw.add_entry("META-INF/manifest.xml", manifest_xml.as_bytes(), Some(6))?;
    Ok(zw.finish())
}

fn build_ruled_table_pdf_bytes() -> Result<Vec<u8>, Box<dyn Error>> {
    let mut doc = Document::new_blank();
    doc.summary.title = "Ruled Table PDF Round-Trip Fixture".to_string();
    doc.summary.author = "hwp2x".to_string();

    let title_cs = doc.doc_info.push_char_shape(CharShape {
        base_size: HwpUnit::from_pt(16.0),
        bold: true,
        text_color: ColorRef::rgb(25, 48, 86),
        ..CharShape::default()
    });
    let title_ps = doc.doc_info.push_para_shape(ParaShape {
        alignment: Alignment::Center,
        space_after: HwpUnit::from_pt(8.0),
        ..ParaShape::default()
    });

    let sec = &mut doc.sections[0];
    let content_w = sec.page_def.content_width();
    sec.paragraphs.clear();
    sec.paragraphs.push(Paragraph::styled_text(
        title_ps,
        title_cs,
        "Ruled Table Import Round-Trip Document",
    ));
    sec.paragraphs.push(Paragraph::from_text(
        "Deterministic PDF 1.4 fixture generated by hwp2x for import-pdf editable and fidelity verification.",
    ));

    let mut table = Table::new_grid(1, 4, 3, content_w);
    let rows = [
        ["Category", "Quantity", "Status"],
        ["Parser", "4", "PASS"],
        ["Renderer", "5", "PASS"],
        ["RoundTrip", "3", "PASS"],
    ];
    for (r, vals) in rows.iter().enumerate() {
        for (c, val) in vals.iter().enumerate() {
            if let Some(cell) = table.cell_mut(r, c) {
                cell.paragraphs = vec![Paragraph::from_text(*val)];
            }
        }
    }
    sec.paragraphs.push(Paragraph::with_table(table));

    let paint = layout_document_to_paint_document(&doc, RenderProfile::Print);
    Ok(render_paint_document_to_pdf(
        &paint,
        &PdfRenderOptions::default(),
    )?)
}

fn build_chart_shape_doc() -> Document {
    let mut doc = Document::new_blank();
    doc.summary.title = "Chart & Vector Shapes Fixture".to_string();
    doc.summary.author = "hwp2x".to_string();

    let title_cs = doc.doc_info.push_char_shape(CharShape {
        base_size: HwpUnit::from_pt(15.0),
        bold: true,
        text_color: ColorRef::rgb(18, 56, 102),
        ..CharShape::default()
    });
    let sec = &mut doc.sections[0];
    let content_w = sec.page_def.content_width();
    sec.paragraphs.clear();
    sec.paragraphs.push(Paragraph::styled_text(
        0,
        title_cs,
        "차트·도형·표 통합 검증 문서 (Chart & Shape Fixture)",
    ));

    let chart = ChartObject {
        title: "분기별 처리량 (Throughput)".to_string(),
        kind: ChartKind::Column,
        categories: vec![
            "Q1".to_string(),
            "Q2".to_string(),
            "Q3".to_string(),
            "Q4".to_string(),
        ],
        series: vec![
            ChartSeries {
                name: "HWP5".to_string(),
                values: vec![120.0, 145.0, 168.0, 195.0],
                color: Some(ColorRef::rgb(37, 99, 235)),
            },
            ChartSeries {
                name: "HWPX".to_string(),
                values: vec![135.0, 160.0, 182.0, 210.0],
                color: Some(ColorRef::rgb(16, 185, 129)),
            },
        ],
        width: HwpUnit::from_mm(120.0),
        height: HwpUnit::from_mm(65.0),
    };
    let mut chart_p = Paragraph::default();
    chart_p
        .runs
        .push(Run::control(0, InlineControl::Chart(Box::new(chart))));
    sec.paragraphs.push(chart_p);

    let rect = ShapeObject {
        kind: ShapeKind::Rectangle,
        width: HwpUnit::from_mm(55.0),
        height: HwpUnit::from_mm(18.0),
        stroke_color: ColorRef::rgb(30, 64, 175),
        stroke_width: HwpUnit::from_mm(0.5),
        fill_color: Some(ColorRef::rgb(219, 234, 254)),
        treat_as_char: true,
        paragraphs: vec![Paragraph::from_text("사각형 도형 (Rectangle)")],
        ..ShapeObject::default()
    };
    let ellipse = ShapeObject {
        kind: ShapeKind::Ellipse,
        width: HwpUnit::from_mm(45.0),
        height: HwpUnit::from_mm(18.0),
        stroke_color: ColorRef::rgb(6, 95, 70),
        stroke_width: HwpUnit::from_mm(0.5),
        fill_color: Some(ColorRef::rgb(209, 250, 229)),
        treat_as_char: true,
        paragraphs: vec![Paragraph::from_text("타원 (Ellipse)")],
        ..ShapeObject::default()
    };
    let mut shapes_p = Paragraph::default();
    shapes_p
        .runs
        .push(Run::control(0, InlineControl::Shape(Box::new(rect))));
    shapes_p.runs.push(Run::text(0, "  "));
    shapes_p
        .runs
        .push(Run::control(0, InlineControl::Shape(Box::new(ellipse))));
    sec.paragraphs.push(shapes_p);

    let mut table = Table::new_grid(1, 3, 3, content_w);
    let cells = [
        ["분기", "HWP5", "HWPX"],
        ["Q1-Q2", "265", "295"],
        ["Q3-Q4", "363", "392"],
    ];
    for (r, row) in cells.iter().enumerate() {
        for (c, text) in row.iter().enumerate() {
            if let Some(cell) = table.cell_mut(r, c) {
                cell.paragraphs = vec![Paragraph::from_text(*text)];
            }
        }
    }
    sec.paragraphs.push(Paragraph::with_table(table));
    doc
}

fn build_deflate_bomb_tiny_hwpx() -> Result<Vec<u8>, Box<dyn Error>> {
    // 65 MiB of ASCII 'A' compresses via DEFLATE level 9 to ~65 KiB on disk,
    // immediately exceeding ParseLimits::standard().max_entry_bytes (64 MiB).
    let uncompressed = vec![b'A'; 65 * 1024 * 1024];
    let mut zw = SimpleZipBuilder::new();
    zw.add_entry("mimetype", b"application/hwp+zip", None)?;
    zw.add_entry(
        "Contents/header.xml",
        b"<hh:head version=\"1.4\"/>",
        Some(9),
    )?;
    zw.add_entry("Contents/section0.xml", &uncompressed, Some(9))?;
    Ok(zw.finish())
}

fn build_all_fixtures() -> Result<Vec<GeneratedFixture>, Box<dyn Error>> {
    let demo = Document::sample_demo();
    let report = build_multipage_report();
    let typo_lossless = build_typography_math();
    let legacy = build_legacy_johab_doc();
    let chart_shape = build_chart_shape_doc();

    let mut dist_doc = Document::new_blank();
    dist_doc.summary.title = "Distribution ViewText Fixture".to_string();
    dist_doc.summary.author = "hwp2x".to_string();
    dist_doc.sections[0].paragraphs = vec![
        Paragraph::from_text("배포용 문서 (ViewText AES-128-ECB) 자동 복호화 테스트"),
        Paragraph::from_text("Distribution stream fixture verified without user password."),
    ];

    let xxe_hml = concat!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
        "<!DOCTYPE hwpml [<!ENTITY xxe SYSTEM \"file:///etc/passwd\">]>\n",
        "<HWPML Version=\"2.91\"><HEAD/><BODY><SECTION><P><TEXT><CHAR>&xxe;</CHAR></TEXT></P></SECTION></BODY></HWPML>\n"
    )
    .as_bytes()
    .to_vec();

    let truncated_cfb = vec![
        0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x3E, 0x00, 0x03, 0x00, 0xFE, 0xFF, 0x09, 0x00,
    ];

    let corrupt_zip =
        b"PK\x03\x04\x14\x00\x00\x00\x08\x00\x00\x00!\x00CORRUPT_CENTRAL_DIR".to_vec();

    let mut truncated_hwp3 = HWP3_SIGNATURE.to_vec();
    truncated_hwp3.extend_from_slice(&[0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07]);

    let corrupt_xref_pdf = concat!(
        "%PDF-1.4\n",
        "% malformed xref and truncated catalog object\n",
        "1 0 obj\n<< /Type /Catalog /Pages\n",
        "xref\n0 999999\n0000000000 65535 f \nCORRUPT_XREF_ENTRY\n",
        "trailer\n<< /Size 999999 /Root 99 0 R >>\n",
        "startxref\n999999999\n%%EOF\n"
    )
    .as_bytes()
    .to_vec();

    let hwp5_opts = SerializeOptions::for_format(SerializeFormat::Hwp5);
    let hwpx_opts = SerializeOptions::for_format(SerializeFormat::Hwpx);
    let hml_opts = SerializeOptions::for_format(SerializeFormat::Hml).with_allow_lossy(true);
    let hwp3_opts = SerializeOptions::for_format(SerializeFormat::Hwp3);
    let dist_opts = SerializeOptions::for_format(SerializeFormat::Hwp5Distribution);

    let sample_demo_hwp = serialize_document(&demo, &hwp5_opts)?;
    let sample_demo_hwpx = serialize_document(&parse_bytes(&sample_demo_hwp)?, &hwpx_opts)?;
    let multipage_report_hwp = serialize_document(&report, &hwp5_opts)?;
    let multipage_report_hwpx =
        serialize_document(&parse_bytes(&multipage_report_hwp)?, &hwpx_opts)?;
    let typography_math_hwp = serialize_document_lossless(&typo_lossless, &hwp5_opts)?;
    let typography_math_hwpx = serialize_document(&parse_bytes(&typography_math_hwp)?, &hwpx_opts)?;

    let mut fixtures = vec![
        // Valid fixtures (14)
        GeneratedFixture {
            rel_path: "valid/sample_demo.hwp",
            category: "hwp5",
            bytes: sample_demo_hwp,
        },
        GeneratedFixture {
            rel_path: "valid/sample_demo.hwpx",
            category: "hwpx",
            bytes: sample_demo_hwpx,
        },
        GeneratedFixture {
            rel_path: "valid/sample_demo.hml",
            category: "hml",
            bytes: serialize_document(&demo, &hml_opts)?,
        },
        GeneratedFixture {
            rel_path: "valid/multipage_report.hwp",
            category: "hwp5",
            bytes: multipage_report_hwp,
        },
        GeneratedFixture {
            rel_path: "valid/multipage_report.hwpx",
            category: "hwpx",
            bytes: multipage_report_hwpx,
        },
        GeneratedFixture {
            rel_path: "valid/typography_math.hwp",
            category: "hwp5",
            bytes: typography_math_hwp,
        },
        GeneratedFixture {
            rel_path: "valid/typography_math.hwpx",
            category: "hwpx",
            bytes: typography_math_hwpx,
        },
        GeneratedFixture {
            rel_path: "valid/typography_math.hml",
            category: "hml",
            bytes: serialize_document_lossless(&typo_lossless, &hml_opts)?,
        },
        GeneratedFixture {
            rel_path: "valid/legacy_johab.hwp",
            category: "hwp3",
            bytes: serialize_document(&legacy, &hwp3_opts)?,
        },
        GeneratedFixture {
            rel_path: "valid/encrypted_hwp5.hwp",
            category: "hwp5",
            bytes: build_encrypted_hwp5_bytes()?,
        },
        GeneratedFixture {
            rel_path: "valid/encrypted_hwpx.hwpx",
            category: "hwpx",
            bytes: build_encrypted_hwpx_bytes()?,
        },
        GeneratedFixture {
            rel_path: "valid/distribution_viewtext.hwp",
            category: "hwp5",
            bytes: serialize_document(&dist_doc, &dist_opts)?,
        },
        GeneratedFixture {
            rel_path: "valid/ruled_table_doc.pdf",
            category: "pdf",
            bytes: build_ruled_table_pdf_bytes()?,
        },
        GeneratedFixture {
            rel_path: "valid/chart_shape.hwpx",
            category: "hwpx",
            bytes: serialize_document(&chart_shape, &hwpx_opts)?,
        },
        // Malformed / adversarial fixtures (6)
        GeneratedFixture {
            rel_path: "malformed/truncated_cfb.hwp",
            category: "adversarial",
            bytes: truncated_cfb,
        },
        GeneratedFixture {
            rel_path: "malformed/corrupt_zip.hwpx",
            category: "adversarial",
            bytes: corrupt_zip,
        },
        GeneratedFixture {
            rel_path: "malformed/xxe_doctype.hml",
            category: "adversarial",
            bytes: xxe_hml,
        },
        GeneratedFixture {
            rel_path: "malformed/deflate_bomb_tiny.hwpx",
            category: "adversarial",
            bytes: build_deflate_bomb_tiny_hwpx()?,
        },
        GeneratedFixture {
            rel_path: "malformed/truncated_hwp3.hwp",
            category: "adversarial",
            bytes: truncated_hwp3,
        },
        GeneratedFixture {
            rel_path: "malformed/corrupt_xref.pdf",
            category: "adversarial",
            bytes: corrupt_xref_pdf,
        },
    ];

    fixtures.sort_by(|a, b| a.rel_path.cmp(b.rel_path));
    Ok(fixtures)
}

fn write_corpus(samples_root: &Path) -> Result<(), Box<dyn Error>> {
    let fixtures = build_all_fixtures()?;
    fs::create_dir_all(samples_root.join("valid"))?;
    fs::create_dir_all(samples_root.join("malformed"))?;

    let manifest_path = samples_root.join("MANIFEST.sha256.tsv");
    let mut rows: Vec<(String, String)> = Vec::new();
    if let Ok(existing) = fs::read_to_string(&manifest_path) {
        for line in existing.lines().skip(1) {
            if line.starts_with("external/")
                && let Some(rel) = line.split('\t').next()
            {
                rows.push((rel.to_string(), line.to_string()));
            }
        }
    }

    let mut total_bytes: usize = 0;
    for fix in &fixtures {
        let out_path = samples_root.join(fix.rel_path);
        fs::write(&out_path, &fix.bytes)?;
        let sha = sha256_hex(&fix.bytes);
        total_bytes += fix.bytes.len();
        rows.push((
            fix.rel_path.to_string(),
            format!(
                "{}\t{}\t{}\t{}\t{}\t{}",
                fix.rel_path,
                fix.bytes.len(),
                sha,
                SOURCE_TAG,
                LICENSE_SPDX,
                fix.category
            ),
        ));
    }

    rows.sort_by(|a, b| a.0.cmp(&b.0));
    let mut manifest = String::from("rel_path\tsize_bytes\tsha256\tsource\tlicense\tcategory\n");
    for (_, line) in &rows {
        manifest.push_str(line);
        manifest.push('\n');
    }

    fs::write(&manifest_path, manifest)?;
    println!(
        "Generated {} deterministic synthetic fixtures ({} bytes) + preserved {} external entries under {}",
        fixtures.len(),
        total_bytes,
        rows.len().saturating_sub(fixtures.len()),
        samples_root.display()
    );
    Ok(())
}

fn main() -> Result<(), Box<dyn Error>> {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let samples_root = manifest_dir.join("fixtures").join("samples");
    write_corpus(&samples_root)
}
