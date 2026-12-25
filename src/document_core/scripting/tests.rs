use super::*;
use crate::document_core::{DocumentBuilder, DocumentCore, EditCommand};
use std::collections::BTreeMap;

fn eval(src: &str) -> Value {
    run_script_standalone(src, VmLimits::default())
        .unwrap_or_else(|e| panic!("script failed: {e}\nsource:\n{src}"))
        .value
}

#[test]
fn expressions_precedence_arithmetic_logic_and_unicode_idents() {
    assert_eq!(eval("1 + 2 * 3 - 4 / 2"), Value::Int(5));
    assert_eq!(eval("(1 + 2) * (3 + 4) % 5"), Value::Int(1));
    assert_eq!(eval("-5 + +8"), Value::Int(3));
    assert_eq!(eval("0x10 + 0b1010 + 1_000"), Value::Int(1026));
    assert_eq!(eval("2.5 * 4"), Value::Float(10.0));
    assert_eq!(eval("10 == 10.0 && 3 < 4 && !(5 <= 2)"), Value::Bool(true));

    // Short-circuit evaluation prevents division by zero on RHS
    assert_eq!(eval("false && (1 / 0 == 0)"), Value::Bool(false));
    assert_eq!(eval("true || (1 / 0 == 0)"), Value::Bool(true));

    // Unicode / Korean identifiers + comments + compound assignment
    let res = eval(
        r#"
        // Line comment
        /* Nested /* block */ comment */
        let 합계 = 10;
        합계 += 25;
        합계 -= 5;
        합계 *= 2;
        합계 /= 3;
        합계
        "#,
    );
    assert_eq!(res, Value::Int(20));
}

#[test]
fn string_interpolation_nested_and_raw_single_quotes() {
    let res = eval(
        r#"
        let name = "한글";
        let n = 3;
        let nested = "outer: ${"inner=${n * 2}"}";
        let map_in_interp = "val=${{a: 42}["a"]}";
        let escaped = "\$not_interp";
        let raw = '\d{3}-\d{4}';
        "${name}(${n}) | ${nested} | ${map_in_interp} | ${escaped} | ${raw}"
        "#,
    );
    assert_eq!(
        res,
        Value::str_val(r"한글(3) | outer: inner=6 | val=42 | $not_interp | \d{3}-\d{4}")
    );
}

#[test]
fn functions_recursion_and_closures_with_upvalues() {
    // Classic recursion + local recursive function
    let res = eval(
        r#"
        fn fib(n) {
            if n <= 1 { return n; }
            return fib(n - 1) + fib(n - 2);
        }
        fn outer_fact(k) {
            fn fact(n) {
                if n <= 1 { return 1; }
                return n * fact(n - 1);
            }
            return fact(k);
        }
        [fib(10), outer_fact(6)]
        "#,
    );
    assert_eq!(res, Value::array(vec![Value::Int(55), Value::Int(720)]));

    // Closures with mutable upvalues + 3-level nested currying
    let res = eval(
        r#"
        fn make_counter(start) {
            let count = start;
            return fn(step) {
                count += step;
                return count;
            };
        }
        let c1 = make_counter(10);
        let c2 = make_counter(100);
        let a = c1(1);
        let b = c1(5);
        let c = c2(20);

        fn curry(x) {
            return fn(y) {
                return fn(z) { x + y * z };
            };
        }
        let d = curry(2)(3)(4);
        [a, b, c, d]
        "#,
    );
    assert_eq!(
        res,
        Value::array(vec![
            Value::Int(11),
            Value::Int(16),
            Value::Int(120),
            Value::Int(14),
        ])
    );

    // Closures capturing `for x in arr` loop variable get fresh upvalues per iteration
    let res = eval(
        r#"
        let fns = [];
        for x in [10, 20, 30] {
            push(fns, fn() { return x; });
        }
        [fns[0](), fns[1](), fns[2]()]
        "#,
    );
    assert_eq!(
        res,
        Value::array(vec![Value::Int(10), Value::Int(20), Value::Int(30)])
    );
}

#[test]
fn loops_break_continue_if_expr_arrays_and_maps() {
    let res = eval(
        r#"
        let sum = 0;
        let i = 0;
        while i < 20 {
            i += 1;
            if i % 2 == 0 { continue; }
            if i > 11 { break; }
            sum += i;
        }
        // Odd numbers 1 + 3 + 5 + 7 + 9 + 11 = 36

        let arr = [1, 2, 3, 4];
        arr[1] = 20;
        arr[-1] += 6; // 4 + 6 = 10

        let m = { name: "보고서", "score": 80 };
        m.score += 15;
        m["grade"] = if m.score >= 90 { "A" } else if m.score >= 80 { "B" } else { "C" };

        let key_concat = "";
        for k in m {
            key_concat = key_concat + k + ",";
        }

        let char_count = 0;
        for ch in "한글VM" {
            char_count += 1;
        }

        {
            sum: sum,
            arr_total: math_sum(arr),
            grade: m.grade,
            score: m["score"],
            keys: key_concat,
            chars: char_count,
            has_name: has_key(m, "name"),
        }
        "#,
    );
    let json = res.to_json();
    assert_eq!(json["sum"], 36);
    assert_eq!(json["arr_total"], 34); // 1 + 20 + 3 + 10
    assert_eq!(json["grade"], "A");
    assert_eq!(json["score"], 95);
    assert_eq!(json["keys"], "grade,name,score,");
    assert_eq!(json["chars"], 4);
    assert_eq!(json["has_name"], true);
}

#[test]
fn sandbox_infinite_loop_out_of_fuel_and_limits() {
    // 1. Infinite loop must deterministically halt with OutOfFuel
    let limits = VmLimits {
        max_fuel: 250,
        ..VmLimits::default()
    };
    let err = run_script_standalone("let x = 0;\nwhile true {\n  x += 1;\n}", limits)
        .expect_err("infinite loop must hit OutOfFuel");
    match err {
        ScriptError::OutOfFuel {
            executed,
            limit,
            span,
        } => {
            assert_eq!(limit, 250);
            assert!(executed > 250);
            assert!(span.line >= 2 && span.line <= 4);
        }
        other => panic!("expected OutOfFuel, got {other:?}"),
    }

    // 2. Infinite recursion must hit CallDepthExceeded
    let call_limits = VmLimits {
        max_call_depth: 16,
        max_fuel: 100_000,
        ..VmLimits::default()
    };
    let err = run_script_standalone("fn inf(n) { return inf(n + 1); }\ninf(0)", call_limits)
        .expect_err("infinite recursion must hit CallDepthExceeded");
    assert!(
        matches!(err, ScriptError::CallDepthExceeded { limit: 16, .. }),
        "expected CallDepthExceeded, got {err:?}"
    );

    // 3. String doubling memory bomb must hit MemoryLimitExceeded
    let mem_limits = VmLimits {
        max_memory_bytes: 4096,
        max_fuel: 100_000,
        ..VmLimits::default()
    };
    let err = run_script_standalone(
        r#"
        let s = "0123456789abcdef";
        while true {
            s = s + s;
        }
        "#,
        mem_limits,
    )
    .expect_err("memory bomb must hit MemoryLimitExceeded");
    assert!(
        matches!(err, ScriptError::MemoryLimitExceeded { limit: 4096, .. }),
        "expected MemoryLimitExceeded, got {err:?}"
    );

    // 4. Tight stack depth limit must hit StackOverflow
    let stack_limits = VmLimits {
        max_stack_depth: 8,
        ..VmLimits::default()
    };
    let err = run_script_standalone("[1, 2, 3, 4, 5, 6, 7, 8, 9, 10]", stack_limits)
        .expect_err("deep stack must hit StackOverflow");
    assert!(
        matches!(err, ScriptError::StackOverflow { limit: 8, .. }),
        "expected StackOverflow, got {err:?}"
    );

    // 5. Adversarially deeply nested parentheses must return Syntax error (no Rust stack overflow)
    let deep = format!("{}1{}", "(".repeat(200), ")".repeat(200));
    let err = compile(&deep).expect_err("deep nesting must fail cleanly");
    assert!(matches!(err, ScriptError::Syntax { .. }));

    // 6. Cyclic array must never stack-overflow display_string, to_json, or equality
    let cyc = eval("let a = [1]; push(a, a); a");
    let s = cyc.display_string();
    assert!(s.contains("<...>"));
    let _ = cyc.to_json();
    assert_eq!(cyc, cyc);
}

#[test]
fn real_document_core_batch_table_and_paragraph_automation() {
    let mut core = DocumentBuilder::new()
        .title("2026년 1분기 예산안")
        .author("기획팀")
        .paragraph("문서 상태: DRAFT")
        .paragraph("담당 부서: DRAFT 예산 검토")
        .table_from_rows(
            ["품목", "수량", "단가", "금액"],
            [
                ["노트북", "3", "1500000", "0"],
                ["모니터", "5", "400000", "0"],
                ["키보드", "10", "120000", "0"],
                ["합계", "", "", "0"],
            ],
        )
        .build_core();

    // Attach Hancom formula `=SUM(ABOVE)` to the total cell (row 4, col 3).
    core.execute(EditCommand::SetTableCellFormula {
        section: 0,
        paragraph: 2,
        table_index: 0,
        row: 4,
        col: 3,
        formula: Some("=SUM(ABOVE)".to_string()),
    })
    .unwrap();

    let script = r#"
        // 1. Replace DRAFT markers across the entire document
        let replaced = doc_replace_all("DRAFT", "FINAL");

        // 2. Batch-compute 금액 = 수량 * 단가 for every data row in table 0
        let tbl_count = doc_table_count();
        let rows = doc_table_rows(0);
        let items = [];
        for r in range(1, rows - 1) {
            let item = doc_table_get_cell(0, r, 0);
            let qty = int(doc_table_get_cell(0, r, 1));
            let price = int(doc_table_get_cell(0, r, 2));
            let subtotal = qty * price;
            doc_table_set_cell(0, r, 3, subtotal);
            push(items, ko_josa(item, "을/를"));
        }

        // 3. Recalculate =SUM(ABOVE) in the table
        let recalc_count = doc_recalc_tables();
        let total = int(doc_table_get_cell(0, rows - 1, 3));
        let total_ko = ko_number(total);

        // 4. Rewrite header paragraph and append Korean NLP summary paragraph
        doc_set_text(0, 0, "문서 상태: FINAL (자동 검증 완료)");
        let summary = "품목 " + str_join(items, ", ") + " 포함 총액은 금 " + total_ko + "원입니다.";
        let new_para_idx = doc_append_paragraph(summary);

        // 5. Audit with regex doc_find
        let final_hits = doc_find("FINAL");

        {
            title: doc_title(),
            replaced: replaced,
            tbl_count: tbl_count,
            recalc_count: recalc_count,
            total: total,
            total_ko: total_ko,
            new_para_idx: new_para_idx,
            final_hit_count: len(final_hits),
            para_count: doc_paragraph_count(),
        }
    "#;

    let exec = run_script_transaction(script, &mut core, "BudgetAutomation", VmLimits::default())
        .expect("batch document script should succeed");

    let json = exec.value.to_json();
    // 3*1,500,000 + 5*400,000 + 10*120,000 = 4,500,000 + 2,000,000 + 1,200,000 = 7,700,000
    assert_eq!(json["title"], "2026년 1분기 예산안");
    assert_eq!(json["replaced"], 2);
    assert_eq!(json["tbl_count"], 1);
    assert_eq!(json["recalc_count"], 1);
    assert_eq!(json["total"], 7_700_000);
    assert_eq!(json["total_ko"], "칠백칠십만");
    assert_eq!(json["final_hit_count"], 2);
    assert_eq!(json["para_count"], 4); // 2 text paras + 1 table para + 1 appended summary

    // Verify actual mutated DocumentCore contents
    assert_eq!(
        core.document().sections[0].paragraphs[0].plain_text(),
        "문서 상태: FINAL (자동 검증 완료)"
    );
    assert_eq!(
        core.document().sections[0].paragraphs[1].plain_text(),
        "담당 부서: FINAL 예산 검토"
    );
    let summary_text = core.document().sections[0].paragraphs[3].plain_text();
    assert_eq!(
        summary_text,
        "품목 노트북을, 모니터를, 키보드를 포함 총액은 금 칠백칠십만원입니다."
    );

    // Because we ran inside run_script_transaction, a single undo reverts the entire batch!
    assert!(core.undo());
    assert_eq!(
        core.document().sections[0].paragraphs[0].plain_text(),
        "문서 상태: DRAFT"
    );
    assert_eq!(core.document().sections[0].paragraphs.len(), 3);
}

#[test]
fn transaction_rolls_back_document_when_script_runs_out_of_fuel() {
    let mut core = DocumentBuilder::new().paragraph("원본 내용").build_core();
    let rev_before = core.revision();

    let script = r#"
        doc_set_text(0, 0, "중간 수정됨");
        doc_append_paragraph("추가된 문단");
        while true {}
    "#;

    let limits = VmLimits {
        max_fuel: 100,
        ..VmLimits::default()
    };
    let err = run_script_transaction(script, &mut core, "UntrustedBatch", limits)
        .expect_err("infinite loop after mutation must fail");
    assert!(matches!(err, ScriptError::OutOfFuel { .. }));

    // Document must be completely rolled back with zero revision change!
    assert_eq!(core.revision(), rev_before);
    assert_eq!(core.document().sections[0].paragraphs.len(), 1);
    assert_eq!(
        core.document().sections[0].paragraphs[0].plain_text(),
        "원본 내용"
    );
}

#[test]
fn korean_nlp_stdlib_josa_and_numbers() {
    let res = eval(
        r#"
        {
            seoul: ko_josa("서울", "으로/로"),
            busan: ko_josa("부산", "으로/로"),
            apple: ko_josa("사과", "을/를"),
            book: ko_josa("책", "을/를"),
            pdf: ko_josa("PDF", "을/를"),
            num1: ko_josa("1", "을/를"),
            num2: ko_josa("2", "을/를"),
            zero: ko_number(0),
            amount: ko_number(1230000),
            natural: ko_number_natural(12345),
            hanja: ko_number_hanja(12345),
        }
        "#,
    );
    let j = res.to_json();
    assert_eq!(j["seoul"], "서울로");
    assert_eq!(j["busan"], "부산으로");
    assert_eq!(j["apple"], "사과를");
    assert_eq!(j["book"], "책을");
    assert_eq!(j["pdf"], "PDF를");
    assert_eq!(j["num1"], "1을");
    assert_eq!(j["num2"], "2를");
    assert_eq!(j["zero"], "영");
    assert_eq!(j["amount"], "일백이십삼만");
    assert_eq!(j["natural"], "만이천삼백사십오");
    assert_eq!(j["hanja"], "壹萬貳千參百四拾五");
}

#[test]
fn string_math_and_redos_safe_regex_stdlib() {
    let res = eval(
        r#"
        let parts = str_split(str_trim("  alpha, beta, gamma  "), ", ");
        let joined = str_join(parts, "|");
        let math_res = [
            math_round(3.6),
            math_round(3.14159, 2),
            math_floor(3.9),
            math_ceil(3.1),
            math_abs(-42),
            math_min(9, 2, 7, -3),
            math_max([1, 8, 4]),
            math_sum([10, 20, 30, 5]),
        ];
        // ReDoS adversarial pattern runs in linear time on BoundedRegex!
        let evil_match = regex_match('(a+)+b', "aaaaaaaaaaaaaaaaaaaaaaaaaaaaac");
        let phone_ok = regex_match('^\d{3}-\d{4}-\d{4}$', "010-1234-5678");
        let codes = regex_find_all('[A-Z]{2}-\d{3}', "Item AB-101 and XY-999.");
        let masked = regex_replace('(\d{3})-(\d{4})-(\d{4})', "연락처: 010-1234-5678", "$1-****-$3");

        {
            upper: str_upper("hwp"),
            lower: str_lower("HWPX"),
            joined: joined,
            ko_len: str_len("한글문서"),
            has_beta: str_contains(joined, "beta"),
            math: math_res,
            evil_match: evil_match,
            phone_ok: phone_ok,
            codes: codes,
            masked: masked,
        }
        "#,
    );
    let j = res.to_json();
    assert_eq!(j["upper"], "HWP");
    assert_eq!(j["lower"], "hwpx");
    assert_eq!(j["joined"], "alpha|beta|gamma");
    assert_eq!(j["ko_len"], 4);
    assert_eq!(j["has_beta"], true);
    #[allow(clippy::approx_constant)]
    let expected_math = serde_json::json!([4, 3.14, 3, 4, 42, -3, 8, 65]);
    assert_eq!(j["math"], expected_math);
    assert_eq!(j["evil_match"], false);
    assert_eq!(j["phone_ok"], true);
    assert_eq!(j["codes"], serde_json::json!(["AB-101", "XY-999"]));
    assert_eq!(j["masked"], "연락처: 010-****-5678");
}

#[test]
fn syntax_compile_and_runtime_error_spans_are_exact() {
    // 1. Unterminated string on line 2, col 9
    let err = compile("let a = 1;\nlet b = \"unterminated").expect_err("syntax error expected");
    assert!(matches!(err, ScriptError::Syntax { .. }));
    assert_eq!(err.span().line, 2);
    assert_eq!(err.span().col, 9);

    // 2. Missing closing paren on line 3
    let err =
        compile("let x = 1;\nlet y = 2;\nlet z = (x + y;").expect_err("syntax error expected");
    assert!(matches!(err, ScriptError::Syntax { .. }));
    assert_eq!(err.span().line, 3);
    assert_eq!(err.span().col, 15);

    // 3. `break` outside loop on line 2, col 5
    let err = compile("let x = 1;\n    break;").expect_err("compile error expected");
    assert!(matches!(err, ScriptError::Compile { .. }));
    assert_eq!(err.span().line, 2);
    assert_eq!(err.span().col, 5);

    // 4. Duplicate parameter name
    let err = compile("fn dup(a, b, a) { return a; }").expect_err("compile error expected");
    assert!(matches!(err, ScriptError::Compile { .. }));
    assert_eq!(err.span().line, 1);

    // 5. Runtime DivisionByZero carries exact line 3
    let err = run_script_standalone(
        "let a = 10;\nlet b = 0;\nlet c = a / b;",
        VmLimits::default(),
    )
    .expect_err("div by zero expected");
    assert!(matches!(err, ScriptError::DivisionByZero { .. }));
    assert_eq!(err.span().line, 3);

    // 6. Runtime UndefinedVariable carries exact line 2, col 1
    let err = run_script_standalone("let ok = 1;\nmissing_var + 1", VmLimits::default())
        .expect_err("undefined var expected");
    assert!(matches!(
        err,
        ScriptError::UndefinedVariable { ref name, .. } if name == "missing_var"
    ));
    assert_eq!(err.span().line, 2);
    assert_eq!(err.span().col, 1);
}

#[test]
fn bytecode_chunk_json_roundtrip_print_output_and_globals() {
    let chunk = compile(
        r#"
        print("Threshold:", threshold);
        let items = [10, 25, 40];
        let over = [];
        for v in items {
            if v >= threshold {
                push(over, v);
            }
        }
        over
        "#,
    )
    .unwrap();

    // Disassembly and serde_json roundtrip
    let dis = chunk.disassemble();
    assert!(dis.contains("<script>"));
    let serialized = serde_json::to_string(&chunk).unwrap();
    let deserialized: BytecodeChunk = serde_json::from_str(&serialized).unwrap();
    assert_eq!(chunk, deserialized);

    let mut core = DocumentCore::new(crate::model::Document::new_blank());
    let mut globals = BTreeMap::new();
    globals.insert("threshold".to_string(), Value::Int(20));

    let mut vm = HwpVm::new();
    for (k, v) in globals {
        vm.set_global(k, v);
    }
    let exec = vm.run(&deserialized, &mut core).unwrap();
    assert_eq!(
        exec.value,
        Value::array(vec![Value::Int(25), Value::Int(40)])
    );
    assert_eq!(exec.output, vec!["Threshold: 20"]);
    assert!(exec.stats.fuel_used > 0);
}
