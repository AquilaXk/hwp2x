//! WebAssembly (`wasm-bindgen`) bindings for browser and WASI/Node.js hosts.

#[cfg(feature = "wasm")]
use crate::document_core::editor::pro::korean_linter::KoreanLinter;
#[cfg(feature = "wasm")]
use crate::document_core::query_opt::DocumentIndexV4;
#[cfg(feature = "wasm")]
use crate::document_core::query_opt::ext::execute_hql;
#[cfg(feature = "wasm")]
use crate::document_core::query_optimizer::StyleFilter;
#[cfg(feature = "wasm")]
use crate::document_core::rag::{ChunkOptions, chunk_document_to_jsonl};
#[cfg(feature = "wasm")]
use crate::document_core::{
    CaretPos, DocumentCore, EditCommand, KoreanSortOrder, ParameterSet, QueryExpr, QueryOptions,
    QueryPlanner, export_doclang, export_otsl_tables, parse_doclang,
};
#[cfg(feature = "wasm")]
use crate::dx::template::{TemplateContext, TemplateEngine};
#[cfg(feature = "wasm")]
use crate::mcp::parse_validation_profile;
#[cfg(feature = "wasm")]
use crate::model::Document;
#[cfg(feature = "wasm")]
use crate::model::diff_patch::diff_documents;
#[cfg(feature = "wasm")]
use crate::parser::forensics_pro::ParserForensicsEngine;
#[cfg(feature = "wasm")]
use crate::parser::{parse_bytes, parse_bytes_with_password};
#[cfg(feature = "wasm")]
use crate::renderer::canvas_bridge::GpuFrameCompiler;
#[cfg(feature = "wasm")]
use crate::renderer::equation::bridge::{
    MathDisplayMode, ast_to_eqedit, ast_to_latex, ast_to_mathml, latex_to_ast, mathml_to_ast,
    omml_to_ast,
};
#[cfg(feature = "wasm")]
use crate::renderer::equation::parse_equation;
#[cfg(feature = "wasm")]
use crate::renderer::equation::render_pro2::multi_syntax_bridge::{
    asciimath_to_ast, ast_to_asciimath, ast_to_sympy, ast_to_typst, normalize_eq_ast, sympy_to_ast,
    typst_to_ast,
};
#[cfg(feature = "wasm")]
use crate::renderer::font_env::FontEnvironment;
#[cfg(feature = "wasm")]
use crate::renderer::html_export::epub_pro::WebPublisherPro;
#[cfg(feature = "wasm")]
use crate::renderer::html_export::{
    FixedHtmlOptions, SemanticHtmlOptions, render_document_to_fixed_html,
    render_document_to_semantic_html,
};
#[cfg(feature = "wasm")]
use crate::renderer::layout::RenderProfile;
#[cfg(feature = "wasm")]
use crate::renderer::layout::layout_document_to_paint_document;
#[cfg(feature = "wasm")]
use crate::renderer::pdf::{
    PdfRenderOptions, PdfTextMode, render_paint_document_to_pdf_with_fonts,
};
#[cfg(feature = "wasm")]
use crate::renderer::{pdf, svg};
#[cfg(feature = "wasm")]
use crate::serializer;
#[cfg(feature = "wasm")]
use crate::validator::pro::{AutoFixOptions, auto_fix_document};
#[cfg(feature = "wasm")]
use serde_json::Value;
#[cfg(feature = "wasm")]
use wasm_bindgen::prelude::*;

#[cfg(feature = "wasm")]
#[wasm_bindgen]
pub struct HwpDocument {
    core: DocumentCore,
    font_env: FontEnvironment,
}

#[cfg(feature = "wasm")]
#[wasm_bindgen]
impl HwpDocument {
    #[wasm_bindgen(constructor)]
    pub fn new(bytes: &[u8]) -> std::result::Result<HwpDocument, JsValue> {
        let core =
            DocumentCore::from_bytes(bytes).map_err(|e| JsValue::from_str(&e.to_string()))?;
        Ok(Self {
            core,
            font_env: FontEnvironment::isolated(),
        })
    }

    #[wasm_bindgen(js_name = newWithPassword)]
    pub fn new_with_password(
        bytes: &[u8],
        password: &str,
    ) -> std::result::Result<HwpDocument, JsValue> {
        let doc = parse_bytes_with_password(bytes, Some(password))
            .map_err(|e| JsValue::from_str(&e.to_string()))?;
        Ok(Self {
            core: DocumentCore::new(doc),
            font_env: FontEnvironment::isolated(),
        })
    }

    #[wasm_bindgen(js_name = createBlank)]
    pub fn create_blank() -> HwpDocument {
        Self {
            core: DocumentCore::new(Document::new_blank()),
            font_env: FontEnvironment::isolated(),
        }
    }

    #[wasm_bindgen(js_name = createSample)]
    pub fn create_sample() -> HwpDocument {
        Self {
            core: DocumentCore::new(Document::sample_demo()),
            font_env: FontEnvironment::isolated(),
        }
    }

    #[wasm_bindgen(js_name = compileDoclang)]
    pub fn compile_doclang(src: &str) -> std::result::Result<HwpDocument, JsValue> {
        let doc = parse_doclang(src).map_err(|e| JsValue::from_str(&e.to_string()))?;
        Ok(Self {
            core: DocumentCore::new(doc),
            font_env: FontEnvironment::isolated(),
        })
    }

    #[wasm_bindgen(js_name = importPdf)]
    pub fn import_pdf(bytes: &[u8], editable: bool) -> std::result::Result<HwpDocument, JsValue> {
        let opts = crate::pdf_import::PdfImportOptions {
            profile: if editable {
                crate::pdf_import::ImportProfile::Editable
            } else {
                crate::pdf_import::ImportProfile::Fidelity
            },
            ..crate::pdf_import::PdfImportOptions::default()
        };
        let res = crate::pdf_import::import_pdf_bytes(bytes, &opts)
            .map_err(|e| JsValue::from_str(&e.to_string()))?;
        Ok(Self {
            core: DocumentCore::new(res.document),
            font_env: FontEnvironment::isolated(),
        })
    }

    #[wasm_bindgen(js_name = registerHostFont)]
    pub fn register_host_font(
        &mut self,
        family: &str,
        bold: bool,
        italic: bool,
        bytes: &[u8],
    ) -> std::result::Result<(), JsValue> {
        self.font_env
            .register_host_font_bytes(family, bold, italic, bytes.to_vec())
            .map(|_| ())
            .map_err(|e| JsValue::from_str(&e.to_string()))
    }

    #[wasm_bindgen(js_name = revision)]
    pub fn revision(&self) -> u64 {
        self.core.revision()
    }

    #[wasm_bindgen(js_name = pageCount)]
    pub fn page_count(&self) -> usize {
        self.core.page_count()
    }

    #[wasm_bindgen(js_name = dirtyPages)]
    pub fn dirty_pages(&self) -> Vec<u32> {
        self.core
            .dirty_pages()
            .into_iter()
            .map(|p| p as u32)
            .collect()
    }

    #[wasm_bindgen(js_name = infoJson)]
    pub fn info_json(&self) -> std::result::Result<String, JsValue> {
        serde_json::to_string(&self.core.info()).map_err(|e| JsValue::from_str(&e.to_string()))
    }

    #[wasm_bindgen(js_name = searchJson)]
    pub fn search_json(&self, query: &str) -> std::result::Result<String, JsValue> {
        serde_json::to_string(&self.core.search(query))
            .map_err(|e| JsValue::from_str(&e.to_string()))
    }

    #[wasm_bindgen(js_name = fieldListJson)]
    pub fn field_list_json(&self) -> std::result::Result<String, JsValue> {
        serde_json::to_string(&self.core.field_list())
            .map_err(|e| JsValue::from_str(&e.to_string()))
    }

    #[wasm_bindgen(js_name = getFieldText)]
    pub fn get_field_text(&self, name: &str) -> Option<String> {
        self.core.get_field_text(name)
    }

    #[wasm_bindgen(js_name = putFieldText)]
    pub fn put_field_text(&mut self, name: &str, text: &str) -> std::result::Result<(), JsValue> {
        self.core
            .execute(EditCommand::PutFieldText {
                name: name.to_string(),
                text: text.to_string(),
            })
            .map_err(|e| JsValue::from_str(&e.to_string()))
    }

    #[wasm_bindgen(js_name = executeCommandJson)]
    pub fn execute_command_json(&mut self, cmd_json: &str) -> std::result::Result<(), JsValue> {
        let cmd: EditCommand =
            serde_json::from_str(cmd_json).map_err(|e| JsValue::from_str(&e.to_string()))?;
        self.core
            .execute(cmd)
            .map_err(|e| JsValue::from_str(&e.to_string()))
    }

    #[wasm_bindgen(js_name = runHwpCtlAction)]
    pub fn run_hwpctl_action(
        &mut self,
        action: &str,
        params_json: Option<String>,
    ) -> std::result::Result<bool, JsValue> {
        let pset: ParameterSet = match params_json {
            Some(s) if !s.trim().is_empty() => {
                serde_json::from_str(&s).map_err(|e| JsValue::from_str(&e.to_string()))?
            }
            _ => ParameterSet::default(),
        };
        self.core
            .hwpctl()
            .execute(action, &pset)
            .map_err(|e| JsValue::from_str(&e.to_string()))
    }

    #[wasm_bindgen(js_name = beginTransaction)]
    pub fn begin_transaction(&mut self, label: &str) {
        self.core.begin_transaction(label);
    }

    #[wasm_bindgen(js_name = commitTransaction)]
    pub fn commit_transaction(&mut self) -> std::result::Result<bool, JsValue> {
        self.core
            .commit_transaction()
            .map_err(|e| JsValue::from_str(&e.to_string()))
    }

    #[wasm_bindgen(js_name = rollbackTransaction)]
    pub fn rollback_transaction(&mut self) -> std::result::Result<bool, JsValue> {
        self.core
            .rollback_transaction()
            .map_err(|e| JsValue::from_str(&e.to_string()))
    }

    #[wasm_bindgen(js_name = undoStackSummary)]
    pub fn undo_stack_summary(&self) -> std::result::Result<String, JsValue> {
        serde_json::to_string(&self.core.undo_stack_summary())
            .map_err(|e| JsValue::from_str(&e.to_string()))
    }

    #[wasm_bindgen(js_name = canUndo)]
    pub fn can_undo(&self) -> bool {
        self.core.can_undo()
    }

    #[wasm_bindgen(js_name = canRedo)]
    pub fn can_redo(&self) -> bool {
        self.core.can_redo()
    }

    #[wasm_bindgen(js_name = undo)]
    pub fn undo(&mut self) -> bool {
        self.core.undo()
    }

    #[wasm_bindgen(js_name = redo)]
    pub fn redo(&mut self) -> bool {
        self.core.redo()
    }

    #[wasm_bindgen(js_name = hitTestPoint)]
    pub fn hit_test_point(&self, page: usize, x: f64, y: f64) -> Option<String> {
        self.core
            .hit_test_point(page, x, y)
            .and_then(|pos| serde_json::to_string(&pos).ok())
    }

    #[wasm_bindgen(js_name = caretGeometry)]
    pub fn caret_geometry(&self, section: usize, para: usize, offset: usize) -> Option<String> {
        self.core
            .caret_geometry(CaretPos::new(section, para, offset))
            .and_then(|rect| serde_json::to_string(&rect).ok())
    }

    #[wasm_bindgen(js_name = selectionRects)]
    pub fn selection_rects(
        &self,
        s1: usize,
        p1: usize,
        o1: usize,
        s2: usize,
        p2: usize,
        o2: usize,
    ) -> std::result::Result<String, JsValue> {
        let rects = self
            .core
            .selection_rects(CaretPos::new(s1, p1, o1), CaretPos::new(s2, p2, o2));
        serde_json::to_string(&rects).map_err(|e| JsValue::from_str(&e.to_string()))
    }

    #[wasm_bindgen(js_name = exportDoclang)]
    pub fn export_doclang(&self) -> String {
        export_doclang(self.core.document())
    }

    #[wasm_bindgen(js_name = exportOtsl)]
    pub fn export_otsl(&self) -> std::result::Result<String, JsValue> {
        serde_json::to_string(&export_otsl_tables(self.core.document()))
            .map_err(|e| JsValue::from_str(&e.to_string()))
    }

    #[wasm_bindgen(js_name = exportHtmlFixed)]
    pub fn export_html_fixed(&self) -> String {
        render_document_to_fixed_html(self.core.document(), &FixedHtmlOptions::default())
    }

    #[wasm_bindgen(js_name = exportHtmlSemantic)]
    pub fn export_html_semantic(&self) -> std::result::Result<String, JsValue> {
        render_document_to_semantic_html(self.core.document(), &SemanticHtmlOptions::default())
            .map_err(|e| JsValue::from_str(&e.to_string()))
    }

    #[wasm_bindgen(js_name = exportMarkdown)]
    pub fn export_markdown(&self) -> std::result::Result<String, JsValue> {
        serializer::serialize_markdown(self.core.document())
            .map_err(|e| JsValue::from_str(&e.to_string()))
    }

    #[wasm_bindgen(js_name = toMarkdown)]
    pub fn to_markdown(&self) -> String {
        self.core.to_markdown()
    }

    #[wasm_bindgen(js_name = toHtml)]
    pub fn to_html(&self, include_css: bool) -> String {
        self.core.to_html(include_css)
    }

    #[wasm_bindgen(js_name = scanThreats)]
    pub fn scan_threats(&self) -> std::result::Result<String, JsValue> {
        serde_json::to_string(&self.core.scan_threats())
            .map_err(|e| JsValue::from_str(&e.to_string()))
    }

    #[wasm_bindgen(js_name = validateJson)]
    pub fn validate_json(&self, profile_name: &str) -> std::result::Result<String, JsValue> {
        let prof = parse_validation_profile(profile_name);
        serde_json::to_string(&self.core.validate(&prof))
            .map_err(|e| JsValue::from_str(&e.to_string()))
    }

    #[wasm_bindgen(js_name = validateWithProfile)]
    pub fn validate_with_profile(&self, profile: &str) -> std::result::Result<String, JsValue> {
        self.validate_json(profile)
    }

    #[wasm_bindgen(js_name = queryAdvanced)]
    pub fn query_advanced(&self, query_json: &str) -> std::result::Result<String, JsValue> {
        let (expr, opts) = parse_wasm_query(query_json)?;
        let result = self.core.run_query_with_options(&expr, &opts);
        serde_json::to_string(&result).map_err(|e| JsValue::from_str(&e.to_string()))
    }

    #[wasm_bindgen(js_name = explainQuery)]
    pub fn explain_query(&self, query_json: &str) -> std::result::Result<String, JsValue> {
        let (expr, _) = parse_wasm_query(query_json)?;
        let idx = self.core.document_index();
        let plan = QueryPlanner::new(&idx).explain(&expr);
        serde_json::to_string(&plan).map_err(|e| JsValue::from_str(&e.to_string()))
    }

    #[wasm_bindgen(js_name = renderPageSvg)]
    pub fn render_page_svg(
        &self,
        page_index: usize,
        debug_overlay: bool,
    ) -> std::result::Result<String, JsValue> {
        let tree = self
            .core
            .build_page_layer_tree(page_index)
            .ok_or_else(|| JsValue::from_str("Page index out of range"))?;
        Ok(svg::render_page_svg(&tree, debug_overlay))
    }

    #[wasm_bindgen(js_name = getPageLayerTree)]
    pub fn get_page_layer_tree(&self, page_index: usize) -> std::result::Result<String, JsValue> {
        let tree = self
            .core
            .build_page_layer_tree(page_index)
            .ok_or_else(|| JsValue::from_str("Page index out of range"))?;
        serde_json::to_string(&tree).map_err(|e| JsValue::from_str(&e.to_string()))
    }

    #[wasm_bindgen(js_name = exportHwp)]
    pub fn export_hwp(&self) -> std::result::Result<Vec<u8>, JsValue> {
        self.core
            .export_hwp5()
            .map_err(|e| JsValue::from_str(&e.to_string()))
    }

    #[wasm_bindgen(js_name = exportHwpWithPassword)]
    pub fn export_hwp_with_password(
        &self,
        password: &str,
    ) -> std::result::Result<Vec<u8>, JsValue> {
        if password.is_empty() {
            return Err(JsValue::from_str("Password must not be empty"));
        }
        serializer::serialize_hwp5_encrypted(
            self.core.document(),
            password,
            &serializer::EncryptOptions::default(),
        )
        .map_err(|e| JsValue::from_str(&e.to_string()))
    }

    #[wasm_bindgen(js_name = exportHwpx)]
    pub fn export_hwpx(&self) -> std::result::Result<Vec<u8>, JsValue> {
        self.core
            .export_hwpx()
            .map_err(|e| JsValue::from_str(&e.to_string()))
    }

    #[wasm_bindgen(js_name = exportHwpxWithPassword)]
    pub fn export_hwpx_with_password(
        &self,
        password: &str,
    ) -> std::result::Result<Vec<u8>, JsValue> {
        if password.is_empty() {
            return Err(JsValue::from_str("Password must not be empty"));
        }
        serializer::serialize_hwpx_encrypted(
            self.core.document(),
            password,
            &serializer::EncryptOptions::default(),
        )
        .map_err(|e| JsValue::from_str(&e.to_string()))
    }

    #[wasm_bindgen(js_name = exportPdf)]
    pub fn export_pdf(&self, text_as_paths: bool) -> Vec<u8> {
        let paint_doc =
            layout_document_to_paint_document(self.core.document(), RenderProfile::default());
        let opts = PdfRenderOptions {
            text_as_paths,
            text_mode: if text_as_paths {
                PdfTextMode::TextAsPaths
            } else {
                PdfTextMode::EmbeddedSubset
            },
            compress_streams: true,
            ..PdfRenderOptions::default()
        };
        render_paint_document_to_pdf_with_fonts(&paint_doc, &opts, &self.font_env).unwrap_or_else(
            |_| {
                let total = self.core.layout_pages().len();
                let trees: Vec<_> = (0..total)
                    .filter_map(|i| self.core.build_page_layer_tree(i))
                    .collect();
                pdf::render_pdf_bytes_with_options(&trees, text_as_paths)
            },
        )
    }

    // -----------------------------------------------------------------------
    // Interactive Editing, Layout Query & Distribution/Embed Primitives
    // -----------------------------------------------------------------------

    #[wasm_bindgen(js_name = permuteParagraphs)]
    pub fn permute_paragraphs(
        &mut self,
        section_idx: u32,
        start: u32,
        order: Vec<u32>,
    ) -> std::result::Result<String, JsValue> {
        let count = self
            .core
            .permute_paragraphs(section_idx as usize, start as usize, &order)
            .map_err(js_err)?;
        Ok(format!("{{\"ok\":true,\"count\":{count}}}"))
    }

    #[wasm_bindgen(js_name = sortParagraphsKorean)]
    pub fn sort_paragraphs_korean(
        &mut self,
        section_idx: u32,
        start: u32,
        end: u32,
        order_kind: &str,
        descending: bool,
        reverse_chars: bool,
    ) -> std::result::Result<String, JsValue> {
        let kind = match order_kind {
            "jamo" | "jamo_final_first" => KoreanSortOrder::JamoFinalFirst,
            "code" | "codepoint" => KoreanSortOrder::CodePoint,
            _ => KoreanSortOrder::SyllableStandard,
        };
        let perm = self
            .core
            .sort_paragraphs_korean(
                section_idx as usize,
                start as usize,
                end as usize,
                kind,
                descending,
                reverse_chars,
            )
            .map_err(js_err)?;
        serde_json::to_string(&serde_json::json!({ "ok": true, "order": perm })).map_err(js_err)
    }

    #[wasm_bindgen(js_name = permuteCellParagraphs)]
    pub fn permute_cell_paragraphs(
        &mut self,
        section_idx: u32,
        para_idx: u32,
        cells_json: &str,
        order: Vec<u32>,
    ) -> std::result::Result<String, JsValue> {
        let cells: Vec<(usize, usize)> = serde_json::from_str(cells_json).map_err(js_err)?;
        let count = self
            .core
            .permute_cell_paragraphs(section_idx as usize, para_idx as usize, &cells, &order)
            .map_err(js_err)?;
        Ok(format!("{{\"ok\":true,\"count\":{count}}}"))
    }

    #[wasm_bindgen(js_name = insertCharOverlap)]
    #[allow(clippy::too_many_arguments)]
    pub fn insert_char_overlap(
        &mut self,
        section_idx: u32,
        para_idx: u32,
        char_offset: u32,
        chars: &str,
        border_shape: u8,
        inner_size_step: i8,
        overlap_inside_shape: bool,
    ) -> std::result::Result<String, JsValue> {
        let pos = self
            .core
            .insert_char_overlap(
                section_idx as usize,
                para_idx as usize,
                char_offset as usize,
                chars,
                border_shape,
                inner_size_step,
                overlap_inside_shape,
            )
            .map_err(js_err)?;
        Ok(format!("{{\"ok\":true,\"charOffset\":{pos}}}"))
    }

    #[wasm_bindgen(js_name = getColumnDefAt)]
    pub fn get_column_def_at(
        &self,
        section_idx: u32,
        para_idx: u32,
    ) -> std::result::Result<String, JsValue> {
        let info = self
            .core
            .get_column_def_at(section_idx as usize, para_idx as usize)
            .map_err(js_err)?;
        serde_json::to_string(&info).map_err(js_err)
    }

    #[wasm_bindgen(js_name = setColumnDefAt)]
    pub fn set_column_def_at(
        &mut self,
        section_idx: u32,
        para_idx: u32,
        column_count: u16,
        column_type: u8,
        same_width: bool,
        spacing_hu: i32,
    ) -> std::result::Result<String, JsValue> {
        let def_para = self
            .core
            .set_column_def_at(
                section_idx as usize,
                para_idx as usize,
                column_count,
                column_type,
                same_width,
                spacing_hu,
            )
            .map_err(js_err)?;
        Ok(format!("{{\"ok\":true,\"defPara\":{def_para}}}"))
    }

    #[wasm_bindgen(js_name = insertColumnDefBreak)]
    pub fn insert_column_def_break(
        &mut self,
        section_idx: u32,
        para_idx: u32,
        char_offset: u32,
    ) -> std::result::Result<String, JsValue> {
        let para = self
            .core
            .insert_column_def_break(
                section_idx as usize,
                para_idx as usize,
                char_offset as usize,
            )
            .map_err(js_err)?;
        Ok(format!("{{\"ok\":true,\"para\":{para},\"charOffset\":0}}"))
    }

    #[wasm_bindgen(js_name = insertDateField)]
    pub fn insert_date_field(
        &mut self,
        section_idx: u32,
        para_idx: u32,
        char_offset: u32,
        command: &str,
        text: &str,
    ) -> std::result::Result<String, JsValue> {
        let end_off = self
            .core
            .insert_date_field(
                section_idx as usize,
                para_idx as usize,
                char_offset as usize,
                command,
                text,
            )
            .map_err(js_err)?;
        Ok(format!("{{\"ok\":true,\"charOffset\":{end_off}}}"))
    }

    #[wasm_bindgen(js_name = insertFileNameField)]
    pub fn insert_file_name_field(
        &mut self,
        section_idx: u32,
        para_idx: u32,
        char_offset: u32,
        editable: bool,
        text: &str,
    ) -> std::result::Result<String, JsValue> {
        let end_off = self
            .core
            .insert_filename_field(
                section_idx as usize,
                para_idx as usize,
                char_offset as usize,
                editable,
                text,
            )
            .map_err(js_err)?;
        Ok(format!("{{\"ok\":true,\"charOffset\":{end_off}}}"))
    }

    #[wasm_bindgen(js_name = setCodeFieldTexts)]
    pub fn set_code_field_texts(
        &mut self,
        pairs_json: &str,
    ) -> std::result::Result<String, JsValue> {
        let pairs: Vec<(usize, String)> = serde_json::from_str(pairs_json).map_err(js_err)?;
        let changed = self.core.set_code_field_texts(&pairs).map_err(js_err)?;
        Ok(format!("{{\"ok\":true,\"changed\":{changed}}}"))
    }

    #[wasm_bindgen(js_name = convertParagraphChars)]
    pub fn convert_paragraph_chars(
        &mut self,
        section_idx: u32,
        para_idx: u32,
        new_text: &str,
    ) -> std::result::Result<String, JsValue> {
        let changed = self
            .core
            .convert_paragraph_chars(section_idx as usize, para_idx as usize, new_text)
            .map_err(js_err)?;
        Ok(format!("{{\"ok\":true,\"changed\":{changed}}}"))
    }

    #[wasm_bindgen(js_name = setOutlineNumberingStyle)]
    pub fn set_outline_numbering_style(
        &mut self,
        numbering_id: u16,
        start: u16,
        formats_json: &str,
    ) -> std::result::Result<String, JsValue> {
        let formats: Vec<String> = serde_json::from_str(formats_json).map_err(js_err)?;
        self.core
            .set_outline_numbering_style(numbering_id, start, formats)
            .map_err(js_err)?;
        Ok("{\"ok\":true}".to_string())
    }

    #[wasm_bindgen(js_name = isDistribution)]
    pub fn is_distribution(&self) -> bool {
        self.core.is_distribution()
    }

    #[wasm_bindgen(js_name = convertToEditable)]
    pub fn convert_to_editable(&mut self) -> std::result::Result<bool, JsValue> {
        self.core.convert_to_editable().map_err(js_err)
    }

    #[wasm_bindgen(js_name = getCaretRect)]
    pub fn get_caret_rect(
        &self,
        section_idx: u32,
        para_idx: u32,
        char_offset: u32,
    ) -> std::result::Result<String, JsValue> {
        let rect = self.core.caret_geometry(CaretPos::new(
            section_idx as usize,
            para_idx as usize,
            char_offset as usize,
        ));
        serde_json::to_string(&rect).map_err(js_err)
    }

    #[wasm_bindgen(js_name = readParagraphRange)]
    pub fn read_paragraph_range(
        &self,
        section_idx: u32,
        start: u32,
        count: u32,
    ) -> std::result::Result<String, JsValue> {
        let total = self
            .core
            .document()
            .sections
            .get(section_idx as usize)
            .map(|s| s.paragraphs.len())
            .unwrap_or(0);
        let paragraphs = self
            .core
            .read_paragraph_range(section_idx as usize, start as usize, count as usize)
            .map_err(js_err)?;
        serde_json::to_string(&serde_json::json!({
            "paragraphs": paragraphs,
            "total": total,
        }))
        .map_err(js_err)
    }

    #[wasm_bindgen(js_name = getPrintPages)]
    pub fn get_print_pages(&self) -> std::result::Result<String, JsValue> {
        let total = self.core.layout_pages().len();
        let mut pages = Vec::with_capacity(total);
        for i in 0..total {
            if let Some(tree) = self.core.build_page_layer_tree(i) {
                pages.push(serde_json::json!({
                    "pageIndex": i,
                    "widthPx": tree.width_px,
                    "heightPx": tree.height_px,
                    "svg": svg::render_page_svg(&tree, false),
                }));
            }
        }
        serde_json::to_string(&pages).map_err(js_err)
    }

    // -----------------------------------------------------------------------
    // Campaign 2 Flagship Session Methods
    // -----------------------------------------------------------------------

    #[wasm_bindgen(js_name = queryHqlJson)]
    pub fn query_hql_json(&self, hql: &str) -> std::result::Result<String, JsValue> {
        let index = DocumentIndexV4::build(self.core.document(), self.core.revision());
        let res = execute_hql(hql, &index).map_err(js_err)?;
        serde_json::to_string(&res).map_err(js_err)
    }

    #[wasm_bindgen(js_name = extractRagJsonl)]
    pub fn extract_rag_jsonl(&self, max_tokens: usize) -> String {
        let mut opts = ChunkOptions::default();
        if max_tokens > 0 {
            opts.max_tokens = max_tokens;
        }
        chunk_document_to_jsonl(self.core.document(), &opts)
    }

    #[wasm_bindgen(js_name = koreanLintJson)]
    pub fn korean_lint_json(&self) -> std::result::Result<String, JsValue> {
        let mut linter = KoreanLinter::new();
        let diagnostics = linter.lint_document(self.core.document());
        serde_json::to_string(&diagnostics).map_err(js_err)
    }

    #[wasm_bindgen(js_name = forensicsAuditJson)]
    pub fn forensics_audit_json(&self) -> std::result::Result<String, JsValue> {
        let hwpx = self.core.export_hwpx().map_err(js_err)?;
        let report = ParserForensicsEngine::with_defaults().analyze(&hwpx);
        serde_json::to_string(&report).map_err(js_err)
    }

    #[wasm_bindgen(js_name = autoFixJson)]
    pub fn auto_fix_json(&mut self) -> std::result::Result<String, JsValue> {
        let report = auto_fix_document(self.core.document_mut(), &AutoFixOptions::default());
        serde_json::to_string(&report).map_err(js_err)
    }

    #[wasm_bindgen(js_name = autoFixHwpx)]
    pub fn auto_fix_hwpx(&self) -> std::result::Result<Vec<u8>, JsValue> {
        let mut fixed = self.core.document().clone();
        let _report = auto_fix_document(&mut fixed, &AutoFixOptions::default());
        serializer::serialize_hwpx(&fixed).map_err(js_err)
    }

    #[wasm_bindgen(js_name = exportEpub3)]
    pub fn export_epub3(&self) -> std::result::Result<Vec<u8>, JsValue> {
        WebPublisherPro::with_defaults()
            .publish_epub(self.core.document())
            .map_err(js_err)
    }

    #[wasm_bindgen(js_name = renderPageGpuWire)]
    pub fn render_page_gpu_wire(&self, page_index: usize) -> std::result::Result<Vec<u8>, JsValue> {
        compile_document_page_gpu_wire(self.core.document(), page_index)
    }

    #[wasm_bindgen(js_name = fillTemplateJson)]
    pub fn fill_template_json(&mut self, vars_json: &str) -> std::result::Result<String, JsValue> {
        let ctx = TemplateContext::from_json_str(vars_json).map_err(js_err)?;
        let report = TemplateEngine::render(self.core.document_mut(), &ctx).map_err(js_err)?;
        serde_json::to_string(&report).map_err(js_err)
    }

    #[wasm_bindgen(js_name = fillTemplateHwpx)]
    pub fn fill_template_hwpx(&self, vars_json: &str) -> std::result::Result<Vec<u8>, JsValue> {
        let ctx = TemplateContext::from_json_str(vars_json).map_err(js_err)?;
        let mut rendered = self.core.document().clone();
        let _report = TemplateEngine::render(&mut rendered, &ctx).map_err(js_err)?;
        serializer::serialize_hwpx(&rendered).map_err(js_err)
    }

    #[wasm_bindgen(js_name = diffWithBytesJson)]
    pub fn diff_with_bytes_json(&self, other_bytes: &[u8]) -> std::result::Result<String, JsValue> {
        let other = parse_bytes(other_bytes).map_err(js_err)?;
        let patch = diff_documents(self.core.document(), &other);
        serde_json::to_string(&patch).map_err(js_err)
    }
}

// ===========================================================================
// Campaign 2 Flagship Free Functions (`#[wasm_bindgen]`)
// ===========================================================================

/// Parse raw HWP / HWPX / HML bytes and execute a declarative HQL query, returning JSON.
#[cfg(feature = "wasm")]
#[wasm_bindgen]
pub fn query_hql_json(bytes: &[u8], hql: &str) -> std::result::Result<String, JsValue> {
    let doc = parse_bytes(bytes).map_err(js_err)?;
    let index = DocumentIndexV4::build(&doc, 0);
    let res = execute_hql(hql, &index).map_err(js_err)?;
    serde_json::to_string(&res).map_err(js_err)
}

/// Extract layout-aware hierarchical RAG chunks as newline-delimited JSON (JSONL).
#[cfg(feature = "wasm")]
#[wasm_bindgen]
pub fn extract_rag_jsonl(bytes: &[u8], max_tokens: usize) -> std::result::Result<String, JsValue> {
    let doc = parse_bytes(bytes).map_err(js_err)?;
    let mut opts = ChunkOptions::default();
    if max_tokens > 0 {
        opts.max_tokens = max_tokens;
    }
    Ok(chunk_document_to_jsonl(&doc, &opts))
}

/// Run the real-time Korean orthography & spacing linter on document bytes, returning JSON diagnostics.
#[cfg(feature = "wasm")]
#[wasm_bindgen]
pub fn korean_lint_json(bytes: &[u8]) -> std::result::Result<String, JsValue> {
    let doc = parse_bytes(bytes).map_err(js_err)?;
    let mut linter = KoreanLinter::new();
    let diagnostics = linter.lint_document(&doc);
    serde_json::to_string(&diagnostics).map_err(js_err)
}

/// Run the deep binary format forensics, polyglot security, DRM, and privacy auditor on raw bytes.
#[cfg(feature = "wasm")]
#[wasm_bindgen]
pub fn forensics_audit_json(bytes: &[u8]) -> std::result::Result<String, JsValue> {
    let report = ParserForensicsEngine::with_defaults().analyze(bytes);
    serde_json::to_string(&report).map_err(js_err)
}

/// Auto-fix structural, geometric, security, accessibility, and style-bloat issues and serialize HWPX.
#[cfg(feature = "wasm")]
#[wasm_bindgen]
pub fn auto_fix_hwpx(bytes: &[u8]) -> std::result::Result<Vec<u8>, JsValue> {
    let mut doc = parse_bytes(bytes).map_err(js_err)?;
    let _report = auto_fix_document(&mut doc, &AutoFixOptions::default());
    serializer::serialize_hwpx(&doc).map_err(js_err)
}

/// Export a document directly into a W3C EPUB 3.3 OCF ZIP package.
#[cfg(feature = "wasm")]
#[wasm_bindgen]
pub fn export_epub3_bytes(bytes: &[u8]) -> std::result::Result<Vec<u8>, JsValue> {
    let doc = parse_bytes(bytes).map_err(js_err)?;
    WebPublisherPro::with_defaults()
        .publish_epub(&doc)
        .map_err(js_err)
}

/// Convert mathematical equation expressions across Hancom EqEdit, LaTeX, Typst, AsciiMath,
/// SymPy, and W3C Presentation MathML 3.0 (plus OOXML OMML input).
#[cfg(feature = "wasm")]
#[wasm_bindgen]
pub fn convert_equation_syntax(
    input: &str,
    from: &str,
    to: &str,
) -> std::result::Result<String, JsValue> {
    if input.len() > 262_144 {
        return Err(JsValue::from_str(
            "equation syntax input exceeds 256 KiB safety limit",
        ));
    }

    let trimmed = input.trim();
    let raw_ast = match from.trim().to_ascii_lowercase().as_str() {
        "hancom" | "eqedit" | "hwp" | "hancom-eqedit" | "hancom_eqedit" => parse_equation(trimmed),
        "latex" | "tex" => latex_to_ast(trimmed),
        "typst" => typst_to_ast(trimmed),
        "asciimath" | "ascii" => asciimath_to_ast(trimmed),
        "sympy" | "python" => sympy_to_ast(trimmed),
        "mathml" | "mml" | "mathml-block" | "mathml-inline" => {
            mathml_to_ast(trimmed).map_err(js_err)?
        }
        "omml" => omml_to_ast(trimmed).map_err(js_err)?,
        other => {
            return Err(JsValue::from_str(&format!(
                "Unsupported source equation syntax '{other}' (expected: eqedit, latex, typst, asciimath, sympy, mathml, omml)"
            )));
        }
    };

    let ast = normalize_eq_ast(&raw_ast);

    let out = match to.trim().to_ascii_lowercase().as_str() {
        "hancom" | "eqedit" | "hwp" | "hancom-eqedit" | "hancom_eqedit" => ast_to_eqedit(&ast),
        "latex" | "tex" => ast_to_latex(&ast),
        "typst" => ast_to_typst(&ast),
        "asciimath" | "ascii" => ast_to_asciimath(&ast),
        "sympy" | "python" => ast_to_sympy(&ast),
        "mathml" | "mml" | "mathml-block" => ast_to_mathml(&ast, MathDisplayMode::Block),
        "mathml-inline" => ast_to_mathml(&ast, MathDisplayMode::Inline),
        other => {
            return Err(JsValue::from_str(&format!(
                "Unsupported target equation syntax '{other}' (expected: eqedit, latex, typst, asciimath, sympy, mathml)"
            )));
        }
    };

    Ok(out)
}

/// Lay out a document page into Paint IR v2 and compile its scene tree into a zero-copy
/// `H2GPU1` binary wire buffer ready for WebGPU / WebGL2 / Canvas2D workers.
#[cfg(feature = "wasm")]
#[wasm_bindgen]
pub fn render_page_gpu_wire(
    bytes: &[u8],
    page_index: usize,
) -> std::result::Result<Vec<u8>, JsValue> {
    let doc = parse_bytes(bytes).map_err(js_err)?;
    compile_document_page_gpu_wire(&doc, page_index)
}

/// Fill a split-run-safe HWP / HWPX / HML template with a JSON object of variables and serialize HWPX.
#[cfg(feature = "wasm")]
#[wasm_bindgen]
pub fn fill_template_hwpx(
    template_bytes: &[u8],
    vars_json: &str,
) -> std::result::Result<Vec<u8>, JsValue> {
    let mut doc = parse_bytes(template_bytes).map_err(js_err)?;
    let ctx = TemplateContext::from_json_str(vars_json).map_err(js_err)?;
    let _report = TemplateEngine::render(&mut doc, &ctx).map_err(js_err)?;
    serializer::serialize_hwpx(&doc).map_err(js_err)
}

/// Compute a structural operational semantic diff (`DocPatch` / `H2MP`) between two documents as JSON.
#[cfg(feature = "wasm")]
#[wasm_bindgen]
pub fn diff_documents_json(bytes_a: &[u8], bytes_b: &[u8]) -> std::result::Result<String, JsValue> {
    let doc_a = parse_bytes(bytes_a).map_err(js_err)?;
    let doc_b = parse_bytes(bytes_b).map_err(js_err)?;
    let patch = diff_documents(&doc_a, &doc_b);
    serde_json::to_string(&patch).map_err(js_err)
}

#[cfg(feature = "wasm")]
fn js_err(err: impl std::fmt::Display) -> JsValue {
    JsValue::from_str(&err.to_string())
}

#[cfg(feature = "wasm")]
fn compile_document_page_gpu_wire(
    doc: &Document,
    page_index: usize,
) -> std::result::Result<Vec<u8>, JsValue> {
    let paint_doc = layout_document_to_paint_document(doc, RenderProfile::Screen);
    let page_count = paint_doc.pages.len();
    let page = paint_doc.pages.get(page_index).ok_or_else(|| {
        JsValue::from_str(&format!(
            "Page index {page_index} out of range (page count: {page_count})"
        ))
    })?;
    Ok(GpuFrameCompiler::default().compile_scene_to_wire(&page.tree))
}

#[cfg(feature = "wasm")]
fn parse_wasm_query(query_json: &str) -> std::result::Result<(QueryExpr, QueryOptions), JsValue> {
    let val: Value =
        serde_json::from_str(query_json).map_err(|e| JsValue::from_str(&e.to_string()))?;

    // 1. Direct QueryExpr JSON (e.g., {"TextContains":"foo"} or {"And":[...]})
    if let Ok(expr) = serde_json::from_value::<QueryExpr>(val.clone()) {
        return Ok((expr, QueryOptions::default()));
    }

    // 2. Envelope `{ query: QueryExpr, options?: QueryOptions }` or ergonomic shorthand fields
    let opts = if let Some(opts_val) = val.get("options") {
        serde_json::from_value::<QueryOptions>(opts_val.clone()).unwrap_or_default()
    } else {
        QueryOptions {
            limit: val.get("limit").and_then(Value::as_u64).map(|v| v as usize),
            offset: val.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize,
            sort_by_score: val
                .get("bm25")
                .or_else(|| val.get("sortByScore"))
                .and_then(Value::as_bool)
                .unwrap_or(false),
        }
    };

    if let Some(q) = val.get("query")
        && !q.is_null()
    {
        let expr: QueryExpr =
            serde_json::from_value(q.clone()).map_err(|e| JsValue::from_str(&e.to_string()))?;
        return Ok((expr, opts));
    }

    let mut preds = Vec::new();
    if let Some(c) = val.get("contains").and_then(Value::as_str) {
        preds.push(QueryExpr::TextContains(c.to_string()));
    }
    if let Some(tok) = val.get("token").and_then(Value::as_str) {
        preds.push(QueryExpr::ExactToken(tok.to_string()));
    }
    if let Some(re) = val.get("regex").and_then(Value::as_str) {
        preds.push(QueryExpr::RegexMatch(re.to_string()));
    }
    if let Some(sec) = val.get("section").and_then(Value::as_u64) {
        preds.push(QueryExpr::InSection(sec as usize));
    }
    if val
        .get("in_table")
        .or_else(|| val.get("inTable"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        preds.push(QueryExpr::InTable);
    }
    if val
        .get("has_equation")
        .or_else(|| val.get("hasEquation"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        preds.push(QueryExpr::HasEquation);
    }
    if let Some(page) = val
        .get("on_page")
        .or_else(|| val.get("onPage"))
        .and_then(Value::as_u64)
    {
        preds.push(QueryExpr::OnPage(page as usize));
    }
    let bold = val.get("bold").and_then(Value::as_bool);
    let italic = val.get("italic").and_then(Value::as_bool);
    let font_name = val
        .get("font")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    if bold.is_some() || italic.is_some() || font_name.is_some() {
        preds.push(QueryExpr::StyleMatches(StyleFilter {
            bold,
            italic,
            font_name,
            ..StyleFilter::default()
        }));
    }

    if preds.is_empty() {
        return Err(JsValue::from_str(
            "Invalid query JSON: provide a QueryExpr or shorthand filters (contains, regex, token, bold, font, section, inTable)",
        ));
    }
    let expr = if preds.len() == 1 {
        preds.remove(0)
    } else {
        QueryExpr::And(preds)
    };
    Ok((expr, opts))
}
