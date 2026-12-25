//! Comprehensive unit & integration tests for `document_core::forms` (Wave 17).

use super::*;
use crate::model::{
    CheckState, ContainerShape, Document, DocumentLossless, DrawingGeometry, FieldControl,
    FieldKind, FormControlKind, FormObject, InlineControl, Paragraph, ParagraphExt,
    RichInlineControl, RichShapeObject, Run, ScrollBarOrientation,
};
use std::collections::BTreeMap;

fn make_form(kind: FormControlKind, name: &str) -> FormObject {
    FormObject {
        kind,
        name: name.to_string(),
        ..FormObject::default()
    }
}

fn make_radio(name: &str, group: &str, caption: &str, value: &str, checked: bool) -> FormObject {
    let mut props = BTreeMap::new();
    props.insert("groupName".to_string(), group.to_string());
    FormObject {
        kind: FormControlKind::RadioButton,
        name: name.to_string(),
        caption: caption.to_string(),
        value: value.to_string(),
        check_state: if checked {
            CheckState::Checked
        } else {
            CheckState::Unchecked
        },
        properties: props,
        ..FormObject::default()
    }
}

fn wrap_form_shape(form: FormObject) -> RichInlineControl {
    RichInlineControl::Shape(Box::new(RichShapeObject {
        geometry: DrawingGeometry::Form(form),
        ..RichShapeObject::default()
    }))
}

#[test]
fn test_all_7_hancom_form_controls_in_runtime() {
    let mut rt = FormRuntime::new();

    // 1. Button
    let mut btn = make_form(FormControlKind::Button, "submit_btn");
    btn.caption = "제출".to_string();
    rt.register_form_object(&btn, None);

    // 2. CheckBox (tri-state)
    let mut chk = make_form(FormControlKind::CheckBox, "agree_terms");
    chk.caption = "약관 동의".to_string();
    chk.properties
        .insert("triState".to_string(), "true".to_string());
    rt.register_form_object(&chk, None);

    // 3. RadioButton
    let rb = make_radio("pay_card", "payment", "신용카드", "card", false);
    rt.register_form_object(&rb, None);

    // 4. ComboBox
    let mut combo = make_form(FormControlKind::ComboBox, "dept");
    combo.items = vec![
        "개발팀".to_string(),
        "기획팀".to_string(),
        "재무팀".to_string(),
    ];
    rt.register_form_object(&combo, None);

    // 5. ListBox (multi-select)
    let mut list = make_form(FormControlKind::ListBox, "skills");
    list.items = vec!["Rust".to_string(), "WASM".to_string(), "HWPX".to_string()];
    list.properties
        .insert("multiSelect".to_string(), "true".to_string());
    rt.register_form_object(&list, None);

    // 6. Edit
    let mut edit = make_form(FormControlKind::Edit, "applicant");
    edit.text = "초기값".to_string();
    rt.register_form_object(&edit, None);

    // 7. ScrollBar
    let mut scroll = make_form(FormControlKind::ScrollBar, "volume");
    scroll.scroll_orientation = ScrollBarOrientation::Horizontal;
    scroll.scroll_min = 0;
    scroll.scroll_max = 100;
    scroll.scroll_value = 20;
    scroll.scroll_page_step = 15;
    rt.register_form_object(&scroll, None);

    assert_eq!(rt.len(), 7);
    assert!(!rt.is_dirty());

    // Exercise all 7 controls
    assert_eq!(rt.press_button("submit_btn").unwrap(), 1);
    assert_eq!(rt.press_button("submit_btn").unwrap(), 2);

    assert_eq!(
        rt.toggle_checkbox("agree_terms").unwrap(),
        CheckState::Checked
    );
    assert_eq!(
        rt.toggle_checkbox("agree_terms").unwrap(),
        CheckState::Indeterminate
    );
    assert_eq!(
        rt.toggle_checkbox("agree_terms").unwrap(),
        CheckState::Unchecked
    );
    rt.set_checked("agree_terms", CheckState::Checked).unwrap();

    rt.select_radio("pay_card").unwrap();
    assert_eq!(rt.radio_group_selected("payment"), Some("pay_card"));
    assert_eq!(rt.radio_group_value("payment").as_deref(), Some("card"));

    assert_eq!(rt.select_combo_index("dept", 2).unwrap(), "재무팀");
    assert_eq!(rt.get_text_value("dept").as_deref(), Some("재무팀"));

    assert_eq!(rt.toggle_list_index("skills", 0).unwrap(), vec![0]);
    assert_eq!(rt.toggle_list_index("skills", 2).unwrap(), vec![0, 2]);
    assert_eq!(
        rt.field("skills").unwrap().selected_items(),
        vec!["Rust".to_string(), "HWPX".to_string()]
    );

    rt.set_text("applicant", "홍길동\n줄바꿈").unwrap();
    // Single-line edit sanitizes newlines to spaces
    assert_eq!(
        rt.get_text_value("applicant").as_deref(),
        Some("홍길동 줄바꿈")
    );

    assert_eq!(rt.scroll_by_page("volume", 2).unwrap(), 50);
    assert_eq!(rt.set_scroll("volume", 999).unwrap(), 100); // clamped to max
    assert_eq!(rt.set_scroll("volume", -50).unwrap(), 0); // clamped to min

    assert!(rt.is_dirty());
    assert!(rt.events().len() >= 10);
    // Verify monotonic event sequence numbers
    for pair in rt.events().windows(2) {
        assert!(pair[1].seq > pair[0].seq);
    }
}

#[test]
fn test_radio_group_mutual_exclusion_and_independent_groups() {
    let mut rt = FormRuntime::new();
    rt.register_form_object(
        &make_radio("pay_card", "payment", "카드", "card", true),
        None,
    );
    rt.register_form_object(
        &make_radio("pay_bank", "payment", "계좌이체", "bank", false),
        None,
    );
    rt.register_form_object(
        &make_radio("pay_cash", "payment", "현금", "cash", false),
        None,
    );
    rt.register_form_object(
        &make_radio("ship_std", "shipping", "일반배송", "standard", true),
        None,
    );
    rt.register_form_object(
        &make_radio("ship_exp", "shipping", "빠른배송", "express", false),
        None,
    );

    assert_eq!(rt.radio_group_selected("payment"), Some("pay_card"));
    assert_eq!(rt.radio_group_selected("shipping"), Some("ship_std"));

    // Selecting pay_bank must automatically uncheck pay_card while leaving shipping untouched!
    let deselected = rt.select_radio("pay_bank").unwrap();
    assert_eq!(deselected, vec!["pay_card".to_string()]);
    assert_eq!(
        rt.get_value("pay_card"),
        Some(&FormValue::Check(CheckState::Unchecked))
    );
    assert_eq!(
        rt.get_value("pay_bank"),
        Some(&FormValue::Check(CheckState::Checked))
    );
    assert_eq!(
        rt.get_value("pay_cash"),
        Some(&FormValue::Check(CheckState::Unchecked))
    );
    assert_eq!(rt.radio_group_selected("payment"), Some("pay_bank"));
    assert_eq!(rt.radio_group_selected("shipping"), Some("ship_std"));

    // Verify RadioGroupChanged event was logged
    assert!(rt.events().iter().any(|ev| {
        matches!(
            &ev.kind,
            FormEventKind::RadioGroupChanged {
                group_name,
                selected_id,
                deselected_ids,
            } if group_name == "payment"
                && selected_id == "pay_bank"
                && deselected_ids == &vec!["pay_card".to_string()]
        )
    }));

    // Selecting by group value also maintains mutual exclusion
    rt.select_radio_by_value("payment", "cash").unwrap();
    assert_eq!(rt.radio_group_selected("payment"), Some("pay_cash"));
    assert_eq!(
        rt.get_value("pay_bank"),
        Some(&FormValue::Check(CheckState::Unchecked))
    );
}

#[test]
fn test_tab_order_focus_navigation_and_disabled_skip() {
    let mut rt = FormRuntime::new();

    let mut f_third = make_form(FormControlKind::Edit, "third");
    f_third
        .properties
        .insert("tabOrder".to_string(), "30".to_string());

    let mut f_first = make_form(FormControlKind::Edit, "first");
    f_first
        .properties
        .insert("tabOrder".to_string(), "10".to_string());

    let mut f_disabled = make_form(FormControlKind::Edit, "disabled_mid");
    f_disabled
        .properties
        .insert("tabOrder".to_string(), "20".to_string());
    f_disabled.enabled = false;

    let mut f_no_tab = make_form(FormControlKind::Edit, "no_tabstop");
    f_no_tab
        .properties
        .insert("tabOrder".to_string(), "15".to_string());
    f_no_tab
        .properties
        .insert("tabStop".to_string(), "false".to_string());

    let mut f_second = make_form(FormControlKind::Edit, "second");
    f_second
        .properties
        .insert("tabOrder".to_string(), "25".to_string());

    rt.register_form_object(&f_third, None);
    rt.register_form_object(&f_first, None);
    rt.register_form_object(&f_disabled, None);
    rt.register_form_object(&f_no_tab, None);
    rt.register_form_object(&f_second, None);

    assert_eq!(rt.tab_order_ids(), vec!["first", "second", "third"]);
    assert!(rt.focus("disabled_mid").is_err());
    assert!(rt.focus("no_tabstop").is_err());

    // Forward wrap-around navigation
    assert_eq!(rt.next_field().as_deref(), Some("first"));
    assert_eq!(rt.next_field().as_deref(), Some("second"));
    assert_eq!(rt.next_field().as_deref(), Some("third"));
    assert_eq!(rt.next_field().as_deref(), Some("first"));

    // Backward wrap-around navigation
    assert_eq!(rt.prev_field().as_deref(), Some("third"));
    assert_eq!(rt.prev_field().as_deref(), Some("second"));

    rt.blur();
    assert_eq!(rt.focused_field(), None);
}

#[test]
fn test_dirty_tracking_reset_to_defaults_and_readonly_guard() {
    let mut rt = FormRuntime::new();

    let mut name = make_form(FormControlKind::Edit, "name");
    name.text = "김철수".to_string();
    let mut locked = make_form(FormControlKind::Edit, "doc_no");
    locked.text = "DOC-2026-001".to_string();
    locked.read_only = true;
    let mut flag = make_form(FormControlKind::CheckBox, "urgent");
    flag.check_state = CheckState::Unchecked;

    rt.register_form_object(&name, None);
    rt.register_form_object(&locked, None);
    rt.register_form_object(&flag, None);

    // Read-only field blocks direct user edits
    assert!(rt.set_text("doc_no", "HACKED").is_err());
    assert_eq!(rt.get_text_value("doc_no").as_deref(), Some("DOC-2026-001"));

    rt.set_text("name", "이영희").unwrap();
    rt.set_checked("urgent", CheckState::Checked).unwrap();
    assert!(rt.is_dirty());
    assert_eq!(rt.dirty_fields(), vec!["name", "urgent"]);

    // Reset single field
    rt.reset_field("name").unwrap();
    assert_eq!(rt.get_text_value("name").as_deref(), Some("김철수"));
    assert!(!rt.is_field_dirty("name"));
    assert!(rt.is_field_dirty("urgent"));

    // Reset all fields
    rt.set_text("name", "박민수").unwrap();
    rt.reset_all();
    assert!(!rt.is_dirty());
    assert_eq!(rt.get_text_value("name").as_deref(), Some("김철수"));
    assert_eq!(
        rt.get_value("urgent"),
        Some(&FormValue::Check(CheckState::Unchecked))
    );
}

#[test]
fn test_validation_core_rules_required_len_numeric_date() {
    let mut rt = FormRuntime::new();
    for id in ["title", "age", "start_date"] {
        rt.register_form_object(&make_form(FormControlKind::Edit, id), None);
    }

    let schema = FormSchema::new()
        .required("title")
        .field_rule("title", ValidationRule::MinLen(2))
        .field_rule("title", ValidationRule::MaxLen(10))
        .required("age")
        .field_rule(
            "age",
            ValidationRule::NumericRange {
                min: Some(18.0),
                max: Some(120.0),
            },
        )
        .required("start_date")
        .field_rule(
            "start_date",
            ValidationRule::DateRange {
                min: SimpleDate::new(2024, 1, 1),
                max: SimpleDate::new(2026, 12, 31),
            },
        );

    // All empty -> 3 required failures
    let rep_empty = schema.validate(&rt);
    assert!(!rep_empty.is_valid());
    assert_eq!(rep_empty.error_count(), 3);

    // Invalid values (too short, below min, invalid non-leap Feb 29 2025)
    rt.set_text("title", "가").unwrap();
    rt.set_text("age", "15").unwrap();
    rt.set_text("start_date", "2025-02-29").unwrap();
    let rep_bad = schema.validate(&rt);
    assert!(!rep_bad.is_valid());
    assert_eq!(rep_bad.error_count(), 3);

    // Valid values (including valid leap day 2024-02-29 and comma-formatted number)
    rt.set_text("title", "사업계획서").unwrap();
    rt.set_text("age", "35").unwrap();
    rt.set_text("start_date", "2024-02-29").unwrap();
    let rep_ok = schema.validate(&rt);
    assert!(rep_ok.is_valid(), "unexpected issues: {:?}", rep_ok.issues);
}

#[test]
fn test_validation_korean_brn_rrn_phone_email_postal() {
    // Korean Business Registration Number (사업자등록번호)
    assert!(validate_korean_brn("124-81-00998"));
    assert!(validate_korean_brn("1248100998"));
    assert!(validate_korean_brn("220-81-62517"));
    assert!(!validate_korean_brn("124-81-00999")); // bad check digit
    assert!(!validate_korean_brn("000-00-00000")); // all zeros
    assert!(!validate_korean_brn("12-345-67890")); // wrong dash grouping

    // Korean Resident Registration Number (주민등록번호) & Foreigner Registration Number
    assert!(validate_korean_rrn("900101-1234568"));
    assert!(validate_korean_rrn("9001011234568"));
    assert!(validate_korean_rrn("950515-5123459")); // foreigner gender digit 5
    assert!(!validate_korean_rrn("900101-1234567")); // bad check digit
    assert!(!validate_korean_rrn("901332-1234568")); // invalid calendar date

    // Korean Phone
    assert!(validate_korean_phone("010-1234-5678"));
    assert!(validate_korean_phone("02-777-8888"));
    assert!(validate_korean_phone("031-123-4567"));
    assert!(validate_korean_phone("070-5555-6666"));
    assert!(validate_korean_phone("1588-0000"));
    assert!(!validate_korean_phone("010-123-456")); // too short
    assert!(!validate_korean_phone("099-1234-5678")); // unknown prefix

    // Email
    assert!(validate_email("hong.gildong+work@example.co.kr"));
    assert!(!validate_email(".bad@example.com"));
    assert!(!validate_email("bad@localhost"));
    assert!(!validate_email("no-at-sign.com"));

    // Korean 5-digit Postal Code
    assert!(validate_postal_code5("06236")); // Seoul Gangnam
    assert!(validate_postal_code5("63122")); // Jeju
    assert!(!validate_postal_code5("00000")); // out of 01..=63
    assert!(!validate_postal_code5("99999")); // out of 01..=63
    assert!(!validate_postal_code5("1234")); // 4 digits

    // End-to-end schema check
    let mut rt = FormRuntime::new();
    for id in ["rrn", "brn", "phone", "email", "zip"] {
        rt.register_form_object(&make_form(FormControlKind::Edit, id), None);
    }
    rt.set_text("rrn", "900101-1234568").unwrap();
    rt.set_text("brn", "124-81-00998").unwrap();
    rt.set_text("phone", "010-9876-5432").unwrap();
    rt.set_text("email", "contact@hancom-test.kr").unwrap();
    rt.set_text("zip", "06236").unwrap();

    let schema = FormSchema::new()
        .field_rule("rrn", ValidationRule::KoreanRrn)
        .field_rule("brn", ValidationRule::KoreanBrn)
        .field_rule("phone", ValidationRule::KoreanPhone)
        .field_rule("email", ValidationRule::Email)
        .field_rule("zip", ValidationRule::PostalCode5);

    let report = schema.validate(&rt);
    assert!(
        report.is_valid(),
        "expected valid Korean fields: {:?}",
        report.issues
    );
}

#[test]
fn test_bounded_regex_validation_and_redos_safety() {
    let mut rt = FormRuntime::new();
    rt.register_form_object(&make_form(FormControlKind::Edit, "doc_code"), None);
    rt.register_form_object(&make_form(FormControlKind::Edit, "evil_input"), None);

    let schema = FormSchema::new()
        .field_rule(
            "doc_code",
            ValidationRule::Regex {
                pattern: r"^HWP-\d{4}-[A-Z]{2,4}$".to_string(),
                message: Some("문서 코드 형식(HWP-YYYY-CODE)이 올바르지 않습니다".to_string()),
            },
        )
        .field_rule(
            "evil_input",
            ValidationRule::Regex {
                // Classic catastrophic backtracking pattern in naive engines; O(N*M) in BoundedRegex!
                pattern: r"^(a+)+b$".to_string(),
                message: None,
            },
        );

    rt.set_text("doc_code", "HWP-2026-KR").unwrap();
    rt.set_text("evil_input", format!("{}c", "a".repeat(80)))
        .unwrap();

    let report = schema.validate(&rt);
    assert!(!report.is_valid());
    assert!(report.errors_for("doc_code").is_empty());
    assert_eq!(report.errors_for("evil_input").len(), 1);

    // Invalid doc_code triggers custom Korean message
    rt.set_text("doc_code", "BAD-CODE").unwrap();
    let report2 = schema.validate(&rt);
    assert_eq!(
        report2.errors_for("doc_code")[0].message,
        "문서 코드 형식(HWP-YYYY-CODE)이 올바르지 않습니다"
    );
}

#[test]
fn test_cross_field_conditional_required_if_rules() {
    let mut rt = FormRuntime::new();
    rt.register_form_object(
        &make_radio("type_personal", "applicant_type", "개인", "personal", true),
        None,
    );
    rt.register_form_object(
        &make_radio("type_corp", "applicant_type", "법인", "corporate", false),
        None,
    );
    rt.register_form_object(&make_form(FormControlKind::Edit, "company_brn"), None);
    rt.register_form_object(
        &make_form(FormControlKind::CheckBox, "needs_tax_invoice"),
        None,
    );
    rt.register_form_object(&make_form(FormControlKind::Edit, "invoice_email"), None);

    let schema = FormSchema::new()
        .required_if(
            "company_brn",
            FieldCondition::Equals {
                field: "applicant_type".to_string(),
                value: "corporate".to_string(),
            },
        )
        .rule_if(
            "company_brn",
            FieldCondition::Equals {
                field: "applicant_type".to_string(),
                value: "corporate".to_string(),
            },
            ValidationRule::KoreanBrn,
        )
        .required_if(
            "invoice_email",
            FieldCondition::Checked {
                field: "needs_tax_invoice".to_string(),
            },
        );

    // Personal + unchecked -> neither conditional field is required
    assert!(schema.validate(&rt).is_valid());

    // Switch to corporate & check tax invoice -> both become required
    rt.select_radio("type_corp").unwrap();
    rt.set_checked("needs_tax_invoice", CheckState::Checked)
        .unwrap();
    let rep = schema.validate(&rt);
    assert!(!rep.is_valid());
    assert_eq!(rep.errors_for("company_brn").len(), 1);
    assert_eq!(rep.errors_for("invoice_email").len(), 1);

    // Fill valid BRN + email -> valid!
    rt.set_text("company_brn", "220-81-62517").unwrap();
    rt.set_text("invoice_email", "tax@corp.co.kr").unwrap();
    assert!(schema.validate(&rt).is_valid());
}

#[test]
fn test_calculated_field_topological_dag_evaluation() {
    let mut rt = FormRuntime::new();
    for id in [
        "unit_price",
        "qty",
        "subtotal",
        "tax",
        "shipping",
        "total",
        "grand_total",
    ] {
        let mut f = make_form(FormControlKind::Edit, id);
        if matches!(
            id,
            "subtotal" | "tax" | "shipping" | "total" | "grand_total"
        ) {
            f.read_only = true; // calculated fields can be read-only for users
        }
        rt.register_form_object(&f, None);
    }
    rt.set_text("unit_price", "25,000").unwrap();
    rt.set_text("qty", "3").unwrap();

    // Deliberately register formulas out of dependency order to verify topological sorting!
    let schema = FormSchema::new()
        .calculated("grand_total", "total + shipping")
        .calculated("total", "subtotal * 1.1")
        .calculated("shipping", "IF(subtotal >= 100000, 0, 3000)")
        .calculated_rounded("tax", "ROUND(subtotal * 0.1, 0)", 0)
        .calculated("subtotal", "unit_price * qty");

    let report = schema.evaluate_calculations(&mut rt).unwrap();

    // Verify topological order: subtotal before total/tax/shipping, total & shipping before grand_total
    let pos = |name: &str| {
        report
            .evaluated_order
            .iter()
            .position(|x| x == name)
            .unwrap()
    };
    assert!(pos("subtotal") < pos("total"));
    assert!(pos("subtotal") < pos("tax"));
    assert!(pos("subtotal") < pos("shipping"));
    assert!(pos("total") < pos("grand_total"));
    assert!(pos("shipping") < pos("grand_total"));

    assert_eq!(rt.get_text_value("subtotal").as_deref(), Some("75000"));
    assert_eq!(rt.get_text_value("tax").as_deref(), Some("7500"));
    assert_eq!(rt.get_text_value("total").as_deref(), Some("82500"));
    assert_eq!(rt.get_text_value("shipping").as_deref(), Some("3000"));
    assert_eq!(rt.get_text_value("grand_total").as_deref(), Some("85500"));
}

#[test]
fn test_calculated_field_cycle_guard_direct_and_indirect() {
    let mut rt = FormRuntime::new();
    for id in ["a", "b", "c"] {
        rt.register_form_object(&make_form(FormControlKind::Edit, id), None);
    }

    // 1. Direct self-cycle: a = a + 1
    let self_cycle_schema = FormSchema::new().calculated("a", "a + 1");
    let err_self = self_cycle_schema
        .evaluate_calculations(&mut rt)
        .unwrap_err();
    assert!(matches!(err_self, CalcGraphError::CycleDetected { .. }));

    // 2. Indirect 3-node cycle: a -> b -> c -> a
    let indirect_cycle = FormSchema::new()
        .calculated("a", "b + 1")
        .calculated("b", "c * 2")
        .calculated("c", "a - 5");
    let err_indirect = indirect_cycle.evaluate_calculations(&mut rt).unwrap_err();
    match err_indirect {
        CalcGraphError::CycleDetected { cycle } => {
            assert!(
                cycle.len() >= 4,
                "expected 3-node cycle loop, got {cycle:?}"
            );
            assert_eq!(cycle.first(), cycle.last());
        }
        other => panic!("expected CycleDetected, got {other:?}"),
    }
}

#[test]
fn test_json_roundtrip_on_document_click_here_fields() {
    let mut doc = Document::sample_demo();
    let exported = export_form_json(&doc).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&exported).unwrap();
    assert_eq!(parsed["성명"], "홍길동");
    assert_eq!(parsed["부서"], "플랫폼개발팀");

    let incoming = r#"{
        "성명": "이순신",
        "부서": "해양전략팀",
        "없는필드": "무시됨"
    }"#;
    let report = import_form_json(&mut doc, incoming).unwrap();
    assert_eq!(report.total_applied, 2);
    assert_eq!(report.updated_fields, vec!["부서", "성명"]);
    assert_eq!(report.missing_fields, vec!["없는필드"]);

    let re_exported = export_form_json(&doc).unwrap();
    let reparsed: serde_json::Value = serde_json::from_str(&re_exported).unwrap();
    assert_eq!(reparsed["성명"], "이순신");
    assert_eq!(reparsed["부서"], "해양전략팀");
}

#[test]
fn test_json_roundtrip_on_lossless_form_objects_and_radio_groups() {
    let doc = Document::sample_demo();
    let mut lossless = DocumentLossless::from_document(doc);

    let mut edit = make_form(FormControlKind::Edit, "company");
    edit.text = "초기회사".to_string();
    let mut chk = make_form(FormControlKind::CheckBox, "agree");
    chk.check_state = CheckState::Unchecked;
    let rb1 = make_radio("pay_card", "payment", "카드", "card", true);
    let rb2 = make_radio("pay_bank", "payment", "계좌", "bank", false);
    let mut list = make_form(FormControlKind::ListBox, "tags");
    list.items = vec!["A".to_string(), "B".to_string(), "C".to_string()];
    list.properties
        .insert("multiSelect".to_string(), "true".to_string());
    list.selected_indices = vec![0];
    let mut scroll = make_form(FormControlKind::ScrollBar, "level");
    scroll.scroll_value = 10;

    lossless.paragraph_exts.insert(
        (0, 0),
        ParagraphExt {
            rich_controls: vec![
                wrap_form_shape(edit),
                wrap_form_shape(chk),
                RichInlineControl::Shape(Box::new(RichShapeObject {
                    geometry: DrawingGeometry::Container(ContainerShape {
                        children: vec![
                            RichShapeObject {
                                geometry: DrawingGeometry::Form(rb1),
                                ..RichShapeObject::default()
                            },
                            RichShapeObject {
                                geometry: DrawingGeometry::Form(rb2),
                                ..RichShapeObject::default()
                            },
                        ],
                    }),
                    ..RichShapeObject::default()
                })),
                wrap_form_shape(list),
                wrap_form_shape(scroll),
            ],
            ..ParagraphExt::default()
        },
    );

    let json = export_lossless_form_json(&lossless).unwrap();
    let val: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(val["company"], "초기회사");
    assert_eq!(val["agree"], false);
    assert_eq!(val["payment"], "card");
    assert_eq!(val["level"], 10);
    assert_eq!(val["성명"], "홍길동");

    // Import updated payload switching radio group to "bank" and selecting multi-list items
    let updated_json = r#"{
        "company": "러스트문서주식회사",
        "agree": true,
        "payment": "bank",
        "tags": ["A", "C"],
        "level": 85,
        "성명": "신사임당"
    }"#;
    let report = import_lossless_form_json(&mut lossless, updated_json).unwrap();
    assert_eq!(report.total_applied, 6);
    assert!(report.missing_fields.is_empty());

    // Re-load fresh runtime from mutated lossless and verify every single control persisted!
    let rt_after = FormRuntime::from_lossless(&lossless);
    assert_eq!(
        rt_after.get_text_value("company").as_deref(),
        Some("러스트문서주식회사")
    );
    assert_eq!(
        rt_after.get_value("agree"),
        Some(&FormValue::Check(CheckState::Checked))
    );
    assert_eq!(rt_after.radio_group_selected("payment"), Some("pay_bank"));
    assert_eq!(
        rt_after.get_value("pay_card"),
        Some(&FormValue::Check(CheckState::Unchecked))
    );
    assert_eq!(
        rt_after.field("tags").unwrap().selected_items(),
        vec!["A", "C"]
    );
    assert_eq!(rt_after.get_value("level"), Some(&FormValue::Scroll(85)));
    assert_eq!(rt_after.get_text_value("성명").as_deref(), Some("신사임당"));
}

#[test]
fn test_xfdf_roundtrip_xml_escaping_korean_and_nested_fields() {
    let mut rt = FormRuntime::new();
    rt.register_form_object(&make_form(FormControlKind::Edit, "org_name"), None);
    let mut list = make_form(FormControlKind::ListBox, "certs");
    list.items = vec![
        "ISO 27001".to_string(),
        "KS X 6101".to_string(),
        "SOC 2".to_string(),
    ];
    list.properties
        .insert("multiSelect".to_string(), "true".to_string());
    rt.register_form_object(&list, None);
    rt.register_form_object(&make_form(FormControlKind::CheckBox, "certified"), None);
    rt.register_form_object(&make_form(FormControlKind::Edit, "addr.zip"), None);

    rt.set_text("org_name", "R&D <팀> \"A\" '1'").unwrap();
    rt.select_list_indices("certs", vec![0, 1]).unwrap();
    rt.set_checked("certified", CheckState::Checked).unwrap();
    rt.set_text("addr.zip", "06236").unwrap();

    let xfdf = export_runtime_xfdf(&rt).unwrap();
    assert!(xfdf.contains("<xfdf xmlns=\"http://ns.adobe.com/xfdf/\""));
    assert!(xfdf.contains("R&amp;D &lt;팀&gt; &quot;A&quot; &apos;1&apos;"));
    assert!(xfdf.contains("<value>ISO 27001</value>"));
    assert!(xfdf.contains("<value>KS X 6101</value>"));
    assert!(xfdf.contains("<value>Yes</value>"));

    // Reset and re-import via XFDF (also verify nested <field name="addr"><field name="zip"> syntax)
    rt.reset_all();
    let nested_xfdf = xfdf.replace(
        "<field name=\"addr.zip\">\n      <value>06236</value>\n    </field>",
        "<field name=\"addr\"><field name=\"zip\"><value>03187</value></field></field>",
    );
    let report = import_runtime_xfdf(&mut rt, &nested_xfdf).unwrap();
    assert_eq!(report.total_applied, 4);
    assert_eq!(
        rt.get_text_value("org_name").as_deref(),
        Some("R&D <팀> \"A\" '1'")
    );
    assert_eq!(
        rt.field("certs").unwrap().selected_items(),
        vec!["ISO 27001", "KS X 6101"]
    );
    assert_eq!(
        rt.get_value("certified"),
        Some(&FormValue::Check(CheckState::Checked))
    );
    assert_eq!(rt.get_text_value("addr.zip").as_deref(), Some("03187"));
}

#[test]
fn test_document_xfdf_roundtrip() {
    let mut doc = Document::sample_demo();
    let xfdf = export_xfdf(&doc).unwrap();
    assert!(xfdf.contains("홍길동"));
    assert!(xfdf.contains("플랫폼개발팀"));

    let edited = xfdf.replace("홍길동", "강감찬 & 부하");
    // XML-escape ampersand before import
    let edited = edited.replace("강감찬 & 부하", "강감찬 &amp; 부하");
    let report = import_xfdf(&mut doc, &edited).unwrap();
    assert_eq!(report.total_applied, 2);

    let re_export = export_form_json(&doc).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&re_export).unwrap();
    assert_eq!(parsed["성명"], "강감찬 & 부하");
}

#[test]
fn test_flatten_forms_on_document_with_checkbox_radio_edit_password() {
    let mut doc = Document::sample_demo();
    let mut rt = FormRuntime::from_document(&doc);
    rt.set_text("성명", "유관순").unwrap();

    let mut chk_yes = make_form(FormControlKind::CheckBox, "agree_yes");
    chk_yes.caption = "동의함".to_string();
    chk_yes.check_state = CheckState::Checked;

    let mut chk_no = make_form(FormControlKind::CheckBox, "agree_opt");
    chk_no.caption = "마케팅 수신".to_string();
    chk_no.check_state = CheckState::Unchecked;

    let rb_a = make_radio("plan_a", "plan", "기본형", "basic", true);
    let rb_b = make_radio("plan_b", "plan", "고급형", "pro", false);

    let mut pw = make_form(FormControlKind::Edit, "pin_code");
    pw.password = true;
    pw.text = "1234".to_string();

    let mut combo = make_form(FormControlKind::ComboBox, "region");
    combo.items = vec!["서울".to_string(), "부산".to_string()];
    combo.selected_indices = vec![0];

    rt.register_form_object(&chk_yes, None);
    rt.register_form_object(&chk_no, None);
    rt.register_form_object(&rb_a, None);
    rt.register_form_object(&rb_b, None);
    rt.register_form_object(&pw, None);
    rt.register_form_object(&combo, None);

    let report = flatten_forms(&mut doc, &rt, &FlattenOptions::default());
    assert_eq!(report.flattened_click_here, 2);
    assert_eq!(report.flattened_form_objects, 6);
    assert_eq!(report.appended_paragraphs, 6);

    // Zero ClickHere controls remain in Document!
    for sec in &doc.sections {
        for para in &sec.paragraphs {
            for run in &para.runs {
                assert!(
                    !matches!(
                        &run.control,
                        Some(InlineControl::Field(f)) if f.kind == FieldKind::ClickHere
                    ),
                    "ClickHere control should have been flattened"
                );
            }
        }
    }

    let full_text: String = doc.sections[0]
        .paragraphs
        .iter()
        .map(Paragraph::plain_text)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(full_text.contains("유관순"));
    assert!(full_text.contains("☑ 동의함"));
    assert!(full_text.contains("☐ 마케팅 수신"));
    assert!(full_text.contains("◉ 기본형"));
    assert!(full_text.contains("○ 고급형"));
    assert!(full_text.contains("••••"));
    assert!(!full_text.contains("1234"));
    assert!(full_text.contains("서울"));
}

#[test]
fn test_flatten_lossless_forms_bakes_inline_and_removes_interactive_controls() {
    let mut doc = Document::new_blank();
    doc.sections[0].paragraphs = vec![
        Paragraph::from_text("동의 여부:"),
        Paragraph::from_text("결제 방식:"),
        {
            let mut p = Paragraph::default();
            p.runs.push(Run::text(0, "신청인: "));
            p.runs.push(Run::control(
                2,
                InlineControl::Field(FieldControl {
                    kind: FieldKind::ClickHere,
                    name: "applicant_name".to_string(),
                    command: "clickhere".to_string(),
                    instruction: "성명을 입력".to_string(),
                    text: String::new(),
                }),
            ));
            p
        },
    ];

    let mut lossless = DocumentLossless::from_document(doc);
    let mut chk = make_form(FormControlKind::CheckBox, "consent");
    chk.caption = "개인정보 수집 동의".to_string();
    chk.char_shape_id = Some(3);
    lossless.paragraph_exts.insert(
        (0, 0),
        ParagraphExt {
            rich_controls: vec![wrap_form_shape(chk)],
            ..ParagraphExt::default()
        },
    );

    let rb1 = make_radio("pay_card", "payment", "카드", "card", false);
    let rb2 = make_radio("pay_wire", "payment", "무통장", "wire", false);
    lossless.paragraph_exts.insert(
        (0, 1),
        ParagraphExt {
            rich_controls: vec![RichInlineControl::Shape(Box::new(RichShapeObject {
                geometry: DrawingGeometry::Container(ContainerShape {
                    children: vec![
                        RichShapeObject {
                            geometry: DrawingGeometry::Form(rb1),
                            ..RichShapeObject::default()
                        },
                        RichShapeObject {
                            geometry: DrawingGeometry::Form(rb2),
                            ..RichShapeObject::default()
                        },
                    ],
                }),
                ..RichShapeObject::default()
            }))],
            ..ParagraphExt::default()
        },
    );

    // Fill via FormRuntime
    let mut rt = FormRuntime::from_lossless(&lossless);
    rt.set_checked("consent", CheckState::Checked).unwrap();
    rt.select_radio("pay_wire").unwrap();
    rt.set_text("applicant_name", "세종대왕").unwrap();

    // Flatten into static archival paragraphs
    let report = flatten_lossless_forms(&mut lossless, &rt, &FlattenOptions::default());
    assert_eq!(report.flattened_form_objects, 3);
    assert_eq!(report.flattened_click_here, 1);
    assert_eq!(report.removed_interactive_controls, 4);

    // All interactive FormObject controls removed from paragraph_exts
    for ext in lossless.paragraph_exts.values() {
        assert!(ext.rich_controls.is_empty());
    }

    assert_eq!(
        lossless.document.sections[0].paragraphs[0].plain_text(),
        "동의 여부: ☑ 개인정보 수집 동의"
    );
    // Preserved form.char_shape_id == 3 on flattened run!
    assert_eq!(
        lossless.document.sections[0].paragraphs[0]
            .runs
            .last()
            .unwrap()
            .char_shape_id,
        3
    );
    assert_eq!(
        lossless.document.sections[0].paragraphs[1].plain_text(),
        "결제 방식: ○ 카드 ◉ 무통장"
    );
    assert_eq!(
        lossless.document.sections[0].paragraphs[2].plain_text(),
        "신청인: 세종대왕"
    );
    // Preserved ClickHere run.char_shape_id == 2!
    assert_eq!(
        lossless.document.sections[0].paragraphs[2].runs[1].char_shape_id,
        2
    );
}

#[test]
fn test_end_to_end_korean_invoice_form_workflow() {
    // 1. Create a DocumentLossless invoice form
    let mut doc = Document::new_blank();
    doc.sections[0].paragraphs = vec![
        Paragraph::from_text("사업자등록번호:"),
        Paragraph::from_text("공급가액:"),
        Paragraph::from_text("합계금액(VAT포함):"),
    ];
    let mut lossless = DocumentLossless::from_document(doc);
    lossless.paragraph_exts.insert(
        (0, 0),
        ParagraphExt {
            rich_controls: vec![wrap_form_shape(make_form(FormControlKind::Edit, "brn"))],
            ..ParagraphExt::default()
        },
    );
    lossless.paragraph_exts.insert(
        (0, 1),
        ParagraphExt {
            rich_controls: vec![wrap_form_shape(make_form(
                FormControlKind::Edit,
                "subtotal",
            ))],
            ..ParagraphExt::default()
        },
    );
    let mut total_form = make_form(FormControlKind::Edit, "total");
    total_form.read_only = true;
    lossless.paragraph_exts.insert(
        (0, 2),
        ParagraphExt {
            rich_controls: vec![wrap_form_shape(total_form)],
            ..ParagraphExt::default()
        },
    );

    // 2. Load runtime, fill inputs, run DAG calculation + schema validation
    let mut rt = FormRuntime::from_lossless(&lossless);
    rt.set_text("brn", "124-81-00998").unwrap();
    rt.set_text("subtotal", "100000").unwrap();

    let schema = FormSchema::new()
        .required("brn")
        .field_rule("brn", ValidationRule::KoreanBrn)
        .required("subtotal")
        .field_rule(
            "subtotal",
            ValidationRule::NumericRange {
                min: Some(1.0),
                max: None,
            },
        )
        .calculated("total", "subtotal * 1.1");

    let (calc, validation) = schema.evaluate_and_validate(&mut rt).unwrap();
    assert!(validation.is_valid());
    assert!((calc.values["total"] - 110000.0).abs() < 1e-6);
    assert_eq!(rt.get_text_value("total").as_deref(), Some("110000"));

    // 3. Export XFDF + JSON and sync back to DocumentLossless
    let _ = rt.sync_to_lossless(&mut lossless);
    let xfdf = export_lossless_xfdf(&lossless).unwrap();
    assert!(xfdf.contains("124-81-00998"));
    assert!(xfdf.contains("110000"));

    // 4. Flatten for archival print
    let flat = flatten_lossless_forms(&mut lossless, &rt, &FlattenOptions::default());
    assert_eq!(flat.flattened_form_objects, 3);
    assert_eq!(
        lossless.document.sections[0].paragraphs[0].plain_text(),
        "사업자등록번호: 124-81-00998"
    );
    assert_eq!(
        lossless.document.sections[0].paragraphs[1].plain_text(),
        "공급가액: 100000"
    );
    assert_eq!(
        lossless.document.sections[0].paragraphs[2].plain_text(),
        "합계금액(VAT포함): 110000"
    );
}
