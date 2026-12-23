//! Lowering tests: surface programs to compact Core renderings.

use fai_db::{Db, Diag, FaiDatabase, SourceFile};
use fai_syntax::Symbol;
use indoc::indoc;

use crate::{core, pretty_def};

fn db_with(src: &str) -> (FaiDatabase, SourceFile) {
    let mut db = FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    let id = db.add_source("M.fai".into(), src.to_owned());
    let file = db.source_file(id).unwrap();
    (db, file)
}

fn lower(src: &str, name: &str) -> String {
    let (db, file) = db_with(src);
    let def = core(&db, file, Symbol::intern(name));
    if fai_test_cases::enabled() {
        let invalid = fai_syntax::parse(&db, file).has_errors;
        if invalid {
            let errors = fai_syntax::parse::accumulated::<Diag>(&db, file);
            fai_test_cases::rejection(&db, file, name, errors.iter().map(|d| &d.0));
        }
        let wire = crate::wire::def_to_wire(
            &def,
            &|id| {
                let source = db.source_file(id.file).expect("registered module");
                fai_resolve::module_name(&db, source).unwrap().0.as_str().to_owned()
            },
            def.entry().params.len(),
            (*crate::abi_of(&db, def.def)).clone(),
            Vec::new(),
            Default::default(),
            Default::default(),
        );
        let kind = if invalid { "invalidCore" } else { "expression" };
        fai_test_cases::program(kind, src, name, wire.fns);
    }
    pretty_def(&def)
}

/// The same-file dependencies left by optimization, including any inside
/// lifted functions. Self-calls may subsequently become native back-edges.
pub(crate) fn record_references(src: &str, name: &str, def: &crate::ir::LoweredDef) {
    if fai_test_cases::enabled() {
        let mut references: Vec<_> = def
            .referenced_globals()
            .into_iter()
            .filter(|id| id.file == def.def.file && id.name.as_str() != name)
            .map(|id| id.name.as_str())
            .collect();
        references.sort_unstable();
        references.dedup();
        fai_test_cases::program("references", src, name, references);
    }
}

fn codes(src: &str, name: &str) -> Vec<String> {
    let (db, file) = db_with(src);
    let result = core::accumulated::<Diag>(&db, file, Symbol::intern(name))
        .into_iter()
        .map(|d| d.0.code.as_str().to_owned())
        .collect();
    fai_test_cases::value("lowerDiagnostics", src, name, result)
}

fn contract_lowering(source: &str) -> (bool, Vec<(usize, usize)>) {
    let (db, file) = db_with(source);
    let parsed = fai_syntax::parse(&db, file);
    let contract = parsed.module.contract(0).unwrap();
    let (name, params, body) = match &contract.kind {
        fai_syntax::ast::ItemKind::Example { body } => ("$example0", &[][..], *body),
        fai_syntax::ast::ItemKind::Forall { binders, body } => {
            ("$forall0", binders.as_slice(), *body)
        }
        _ => unreachable!(),
    };
    let types = fai_types::contract_body_types(&db, file, 0);
    let lowered = crate::lower_params_body(&db, file, params, body, &types);
    let shapes = if lowered.has_errors {
        Vec::new()
    } else {
        lowered.lifted.iter().map(|f| (f.params.len(), f.captures.len())).collect()
    };
    fai_test_cases::value("contractLower", source, name, (lowered.has_errors, shapes))
}

#[test]
fn a_contract_match_fallthrough_is_not_a_lowering_failure() {
    let (has_errors, _) = contract_lowering(
        "module M\nforall x: (match Some x with\n| None -> false\n| Some value -> value = x)\n",
    );
    assert!(!has_errors);
}

#[test]
fn parameter_pattern_binds_tuple_fields_in_a_contract_lambda() {
    let (has_errors, lifted) =
        contract_lowering("module M\nexample: (fun (x, y) -> x = y) (1, 1)\n");
    assert!(!has_errors);
    assert_eq!(lifted, [(1, 0)]);
}

#[test]
fn an_open_projection_without_offset_evidence_records_a_lowering_failure() {
    let (has_errors, _) = contract_lowering("module M\nexample: const true (fun r -> r.value)\n");
    assert!(has_errors);
}

#[test]
fn unresolved_contract_names_record_a_lowering_failure() {
    let (has_errors, _) = contract_lowering("module M\nexample: missing\n");
    assert!(has_errors);
}

#[test]
fn malformed_contract_expressions_record_a_lowering_failure() {
    let (has_errors, _) = contract_lowering("module M\nexample: )\n");
    assert!(has_errors);
}

#[test]
fn lowers_arithmetic() {
    let src = indoc! {r#"
        module M

        public add : Int -> Int -> Int
        let add x y = x + y
    "#};
    let got = lower(src, "add");
    assert_eq!(got, "fn0(%0, %1) = (+ %0 %1)\n");
}

#[test]
fn a_match_observes_its_root_tag_once() {
    let source = "module M\ntype T = | A Int | B Int | C Int\nlet kind value = match value with | A _ -> 1 | B _ -> 2 | C _ -> 3\n";
    let lowered = lower(source, "kind");
    assert_eq!(lowered.matches("(tag ").count(), 1, "{lowered}");
    fai_test_cases::program("tags", source, "kind", 1);
}

#[test]
fn nested_matches_keep_separate_tag_observations() {
    let source = "module M\ntype T = | A Int | B Int\nlet kind left right = match left with | A _ -> (match right with | A _ -> 1 | B _ -> 2) | B _ -> 3\n";
    let lowered = lower(source, "kind");
    assert_eq!(lowered.matches("(tag ").count(), 2, "{lowered}");
    fai_test_cases::program("tags", source, "kind", 2);
}

#[test]
fn singleton_list_arms_have_linear_core_size() {
    // A singleton literal has three failure points: cons, its head and nil.
    // A small fixture already distinguishes a single suffix from triplication.
    let size = |arms: usize| {
        let mut source = String::from("module M\nlet choose xs =\n  match xs with\n");
        for i in 0..arms {
            source.push_str(&format!("  | [\"case{i}\"] -> {i}\n"));
        }
        source.push_str("  | _ -> 99\n");
        let (db, file) = db_with(&source);
        let def = core(&db, file, Symbol::intern("choose"));
        crate::helper_inline::node_count(&def.entry().body)
    };
    let short = size(3);
    let long = size(6);
    assert!(long <= short * 2 + 8, "three arms: {short}, six arms: {long}");
}

#[test]
fn nested_rejections_keep_a_single_nontrivial_fallback() {
    let source = indoc! {r#"
        module M
        let choose xs =
          match xs with
          | Some ([1, x], true) -> x
          | Some ([2, y], false) -> y
          | _ -> String.length "fallthrough"
    "#};
    let ir = lower(source, "choose");
    assert_eq!(ir.matches("\"fallthrough\"").count(), 1, "{ir}");
}

#[test]
fn nested_alternatives_share_the_selected_body_and_the_next_arm() {
    let source = indoc! {r#"
        module M
        let choose xs =
          match xs with
          | [(1 | 2), (3 | 4)] -> "selected"
          | _ -> "other"
    "#};
    let ir = lower(source, "choose");
    assert_eq!(ir.matches("\"selected\"").count(), 1, "{ir}");
    assert_eq!(ir.matches("\"other\"").count(), 1, "{ir}");
}

#[test]
fn independent_binding_choices_keep_a_single_body() {
    let size = |n| {
        let choices = (0..n).map(|i| format!("(A v{i} | B v{i})")).collect::<Vec<_>>().join(", ");
        let src = format!(
            "module M\ntype T = | A Int | B Int\nlet f x = match x with | ({choices}) -> \"chosen\"\n"
        );
        let (db, file) = db_with(&src);
        let def = core(&db, file, Symbol::intern("f"));
        assert_eq!(pretty_def(&def).matches("\"chosen\"").count(), 1);
        crate::helper_inline::node_count(&def.entry().body)
    };
    let short = size(3);
    let long = size(6);
    assert!(long <= short * 2 + 8, "{short} -> {long}");
}

#[test]
fn a_multi_test_arm_still_observes_its_root_tag_once() {
    let source = "module M\ntype T = | A Int | B Int\nlet select x = match x with | A 0 -> 10 | B 1 -> 20 | _ -> 0\n";
    let ir = lower(source, "select");
    assert_eq!(ir.matches("(tag ").count(), 1, "{ir}");
    fai_test_cases::program("tags", source, "select", 1);
}

#[test]
fn list_tag_calculations_keep_their_short_live_ranges() {
    let source = "module M\nlet empty xs = match xs with | [] -> true | _ :: _ -> false\n";
    let lowered = lower(source, "empty");
    assert_eq!(lowered.matches("(tag ").count(), 2, "{lowered}");
    fai_test_cases::program("tags", source, "empty", 2);
}

#[test]
fn lowers_if_and_negation() {
    let src = indoc! {r#"
        module M

        let f n = if n < 0 then 0 - n else n
    "#};
    let got = lower(src, "f");
    assert_eq!(got, "fn0(%0) = (if (< %0 0) (- 0 %0) %0)\n");
}

// `++`, `|>`, and `>>` are ordinary `Prelude` operator functions now, so their
// lowering is plain application of a global (covered by the application tests and
// the standard-library/e2e suites) rather than a dedicated Core form.

#[test]
fn lowers_console_capability_access() {
    // Console output goes through the `Runtime` record: `runtime.console` is a
    // constant-offset projection (`console` is field 2 of the sorted
    // `{clock, concurrency, console, env, fs, net, random}`), then `.writeLine`
    // projects method 3 of the `Console` dictionary (its methods sorted
    // `{readLine, write, writeError, writeLine}`), applied to the string.
    let src = indoc! {r#"
        module M

        public main : Runtime -> Unit / { Console }
        let main runtime = runtime.console.writeLine "Hi"
    "#};
    assert_eq!(lower(src, "main"), "fn0(%0) = (app (field 3 (field 2 %0)) \"Hi\")\n");
}

#[test]
fn lowers_foreign_decl_to_a_foreign_call() {
    // A `foreign` declaration has no Fai body: its entry is synthesized as the
    // eta-expanded native call `fn(p…) = Foreign{symbol, [p…]}`, with one parameter
    // per arrow of the declared type.
    let src = indoc! {r#"
        module M

        foreign "fai_console_write_line" consoleWriteLine : String -> Unit / { Console }
    "#};
    // A user (non-std) module's foreign uses the marshalled ABI (`foreign-m`).
    assert_eq!(
        lower(src, "consoleWriteLine"),
        "fn0(%0) = (foreign-m \"fai_console_write_line\" %0)\n"
    );
}

#[test]
fn foreign_entries_retain_their_declared_argument_and_result_types() {
    let (db, file) = db_with(
        "module M\nforeign \"typed\" typed : Int -> Float -> Bool -> String -> Unit -> String / { Console }\n",
    );
    let lowered = core(&db, file, fai_syntax::Symbol::intern("typed"));
    let body = &lowered.entry().body;
    let crate::ir::ExprKind::Foreign { args, .. } = &body.kind else { panic!("foreign entry") };
    fai_test_cases::checked(
        &db,
        file,
        "foreignTypes",
        "typed",
        (args.iter().map(|arg| arg.ty.to_string()).collect::<Vec<_>>(), body.ty.to_string()),
    );
    assert_eq!(
        args.iter().map(|arg| arg.ty.clone()).collect::<Vec<_>>(),
        vec![
            fai_types::Ty::int(),
            fai_types::Ty::Con(fai_types::Con::Float),
            fai_types::Ty::bool(),
            fai_types::Ty::Con(fai_types::Con::String),
            fai_types::Ty::Unit,
        ]
    );
    assert_eq!(body.ty, fai_types::Ty::Con(fai_types::Con::String));
}

#[test]
fn foreign_signature_alias_edits_match_clean_arity_and_lowering() {
    let before =
        "module M\ntype Native = Int -> Int / { Console }\nforeign \"native\" value : Native\n";
    let after = "module M\ntype Native = Float -> Float -> Float / { Console }\nforeign \"native\" value : Native\n";
    let (mut db, file) = db_with(before);
    let name = Symbol::intern("value");
    let arity = crate::abi::source_param_count(&db, file, name);
    assert_eq!(fai_test_cases::value("foreignArity", before, "value", arity), 1);
    let _ = core(&db, file, name);
    let _ = crate::abi::abi(&db, file, name);
    db.add_source("M.fai".into(), after.into());
    let (clean, clean_file) = db_with(after);
    let arity = crate::abi::source_param_count(&db, file, name);
    assert_eq!(fai_test_cases::value("foreignArity", after, "value", arity), 2);
    assert_eq!(core(&db, file, name), core(&clean, clean_file, name));
    assert_eq!(crate::abi::abi(&db, file, name), crate::abi::abi(&clean, clean_file, name));
}

#[test]
fn overflowing_integer_lowering_keeps_an_error_placeholder() {
    assert_eq!(
        lower("module M\nlet invalid = 18446744073709551617\n", "invalid"),
        "fn0() = <error>\n"
    );
}

#[test]
fn overflowing_integer_pattern_keeps_an_error_placeholder() {
    let source = "module M\nlet invalid n = match n with | 18446744073709551617 -> 1 | _ -> 2\n";
    assert!(lower(source, "invalid").contains("<error>"));
}

#[test]
fn lowers_float_negation_as_a_sign_bit_operation() {
    let source = "module M\npublic negate : Float -> Float\nlet negate x = -x\n";
    assert_eq!(lower(source, "negate"), "fn0(%0) = (negate. %0)\n");
}

#[test]
fn lowers_let_block() {
    let src = indoc! {r#"
        module M

        let f a =
          let b = a + 1
          b + b
    "#};
    assert_eq!(lower(src, "f"), "fn0(%0) = (let %1 = (+ %0 1); (+ %1 %1))\n");
}

#[test]
fn lowers_partial_application_as_general_app() {
    let src = indoc! {r#"
        module M

        let add x y = x + y

        let inc = add 1
    "#};
    assert_eq!(lower(src, "inc"), "fn0() = (app @add 1)\n");
}

#[test]
fn function_alias_let_is_copy_propagated() {
    // `let g = f` (f a non-row-polymorphic function) drops the binding and
    // propagates `g` to `@f`, so the call head is the global directly (a direct
    // call at code generation), not a local bound to its closure.
    let src = indoc! {r#"
        module M

        let f x = x + 1

        let caller a =
          let g = f
          g a
    "#};
    // The call head is `@f` (a direct call) and the alias binding is gone.
    let got = lower(src, "caller");
    assert!(got.contains("(app @f "), "call head is the global directly: {got}");
    assert!(!got.contains("(let "), "the alias binding is dropped: {got}");
}

#[test]
fn transitive_function_alias_is_copy_propagated() {
    // The alias composes along a chain: `let h = g` lowers `g` to `@f`, so `h`
    // aliases `f` too, and both bindings vanish.
    let src = indoc! {r#"
        module M

        let f x = x + 1

        let caller a =
          let g = f
          let h = g
          h a
    "#};
    let got = lower(src, "caller");
    assert!(got.contains("(app @f "), "call head is the global directly: {got}");
    assert!(!got.contains("(let "), "both alias bindings are dropped: {got}");
}

#[test]
fn nullary_value_alias_is_not_propagated() {
    // `let g = <nullary value>` binds a *forced* value, not a function alias
    // (its type is not an arrow), so the binding is kept — propagating it would
    // re-force the value at every use.
    let src = indoc! {r#"
        module M

        let base = 41

        let caller =
          let g = base
          g + 1
    "#};
    let got = lower(src, "caller");
    assert!(got.contains("(let "), "the nullary-value binding is kept: {got}");
    assert!(got.contains("@base"), "and still references the global: {got}");
}

#[test]
fn lowers_lambda_with_capture() {
    let src = indoc! {r#"
        module M

        let adder x = fun y -> x + y
    "#};
    let got = lower(src, "adder");
    // Lowering marks a capturing lambda `heap`; escape analysis may later restamp
    // a non-escaping one as `stack`.
    assert_eq!(got, "fn0(%0) = (closure/heap fn1 [%0])\nfn1(%1) [caps %0] = (+ %0 %1)\n");
}

#[test]
fn local_function_closure_has_the_binders_full_arrow_type() {
    use crate::ExprKind as K;
    use fai_types::Ty;
    let (db, file) = db_with(indoc! {r#"
        module M
        let make base =
          let sum x y = base + x + y
          fun n -> sum n 2
    "#});
    let lowered = core(&db, file, Symbol::intern("make"));
    let K::Let { local, value, body } = &lowered.fns[0].body.kind else { panic!("local binding") };
    let K::MakeClosure { func, .. } = value.kind else { panic!("local function") };
    fai_test_cases::checked(&db, file, "localClosure", "make", ("sum", value.ty.to_string(), true));
    assert_eq!(value.ty, Ty::arrow(Ty::int(), Ty::arrow(Ty::int(), Ty::int())));
    assert_eq!(lowered.fns[func.index()].body.ty, Ty::int());
    assert!(matches!(&body.kind, K::MakeClosure { captures, .. } if captures == &[*local]));
}

#[test]
fn local_function_closure_keeps_the_effect_on_its_last_arrow() {
    use crate::ExprKind as K;
    use fai_types::Ty;
    let (db, file) = db_with(indoc! {r#"
        module M
        make : Console -> (String -> String -> Unit / { Console })
        let make console =
          let print a b = console.writeLine (a ++ b)
          print
    "#});
    let lowered = core(&db, file, Symbol::intern("make"));
    let K::Let { value, body, .. } = &lowered.fns[0].body.kind else { panic!("local binding") };
    assert_eq!(value.ty, body.ty);
    fai_test_cases::checked(
        &db,
        file,
        "localClosure",
        "make",
        ("print", value.ty.to_string(), false),
    );
    let Ty::Arrow(_, tail, first) = &value.ty else { panic!("first argument") };
    let Ty::Arrow(_, result, second) = tail.as_ref() else { panic!("second argument") };
    assert!(first.is_pure());
    assert_eq!(second.labels.len(), 1);
    assert_eq!(second.labels[0].name, Symbol::intern("Console"));
    assert_eq!(result.as_ref(), &Ty::Unit);
}

#[test]
fn lowers_not_equal_to_not_of_eq() {
    let src = indoc! {r#"
        module M

        let f a b = a <> b
    "#};
    assert_eq!(lower(src, "f"), "fn0(%0, %1) = (not (= %0 %1))\n");
}

#[test]
fn lowers_short_circuit_booleans() {
    let src = indoc! {r#"
        module M

        let f a b = a && b
    "#};
    assert_eq!(lower(src, "f"), "fn0(%0, %1) = (if %0 %1 false)\n");
}

#[test]
fn references_prelude_helper_as_global() {
    let src = indoc! {r#"
        module M

        let f a b = compare a b
    "#};
    assert_eq!(lower(src, "f"), "fn0(%0, %1) = (app @compare %0 %1)\n");
}

#[test]
fn float_lowers_to_a_boxed_literal() {
    let src = indoc! {r#"
        module M

        let x = 3.0
    "#};
    assert_eq!(lower(src, "x"), "fn0() = 3\n");
    assert!(codes(src, "x").is_empty());
}

#[test]
fn tuples_lower_to_data() {
    let src = indoc! {r#"
        module M

        let pair a b = (a, b)
    "#};
    assert_eq!(lower(src, "pair"), "fn0(%0, %1) = (data 0 %0 %1)\n");
    assert!(codes(src, "pair").is_empty());
}

#[test]
fn integer_literals_are_decoded() {
    let src = indoc! {r#"
        module M

        let x = 0xFF + 1_000
    "#};
    assert_eq!(lower(src, "x"), "fn0() = (+ 255 1000)\n");
}

#[test]
fn char_literal_lowers_to_an_immediate() {
    let src = indoc! {r#"
        module M

        let c = 'a'
    "#};
    assert_eq!(lower(src, "c"), "fn0() = 'a'\n");
    assert!(codes(src, "c").is_empty());
}

#[test]
fn char_pattern_lowers_to_an_equality_test() {
    let src = indoc! {r#"
        module M

        let f c =
          match c with
          | 'a' -> 1
          | _ -> 0
    "#};
    assert_eq!(lower(src, "f"), "fn0(%0) = (let %2 = %0; (if (= %2 'a') 1 0))\n");
    assert!(codes(src, "f").is_empty());
}

#[test]
fn char_escape_literal_decodes_in_lowering() {
    let src = indoc! {r#"
        module M

        let c = '\n'
    "#};
    assert_eq!(lower(src, "c"), "fn0() = '\\n'\n");
    assert!(codes(src, "c").is_empty());
}

#[test]
fn multi_arm_char_match_lowers_to_chained_equality_tests() {
    let src = indoc! {r#"
        module M

        let f c =
          match c with
          | 'a' -> 1
          | 'b' -> 2
          | _ -> 0
    "#};
    assert_eq!(lower(src, "f"), "fn0(%0) = (let %2 = %0; (if (= %2 'a') 1 (if (= %2 'b') 2 0)))\n");
    assert!(codes(src, "f").is_empty());
}

#[test]
fn char_in_argument_and_list_positions_lowers_cleanly() {
    let src = indoc! {r#"
        module M

        let f g = g 'a'

        let xs = ['a', 'b', 'c']
    "#};
    assert!(codes(src, "f").is_empty());
    assert!(codes(src, "xs").is_empty());
    assert_eq!(lower(src, "xs"), "fn0() = (data 1 'a' (data 1 'b' (data 1 'c' (data 0))))\n");
}

#[test]
fn list_literal_lowers_to_cons_and_nil() {
    let src = indoc! {r#"
        module M

        let xs = [1, 2, 3]
    "#};
    assert_eq!(lower(src, "xs"), "fn0() = (data 1 1 (data 1 2 (data 1 3 (data 0))))\n");
    assert!(codes(src, "xs").is_empty());
}

#[test]
fn cons_lowers_to_data() {
    let src = indoc! {r#"
        module M

        let f x = x :: []
    "#};
    assert_eq!(lower(src, "f"), "fn0(%0) = (data 1 %0 (data 0))\n");
    assert!(codes(src, "f").is_empty());
}

#[test]
fn float_in_argument_position_lowers() {
    let src = indoc! {r#"
        module M

        let f = Float.toString 3.0
    "#};
    assert!(codes(src, "f").is_empty());
}

#[test]
fn list_prelude_helper_lowers_to_a_global() {
    // `List.length` is an ordinary standard-library definition, reached as a global.
    let src = indoc! {r#"
        module M

        let n = List.length [1]
    "#};
    assert!(codes(src, "n").is_empty());
}

#[test]
fn tuple_let_binding_destructures() {
    let src = indoc! {r#"
        module M

        let f p =
          let (x, y) = p
          x
    "#};
    assert!(codes(src, "f").is_empty());
}

#[test]
fn monomorphic_record_access_lowers_to_a_projection() {
    let src = indoc! {r#"
        module M

        public dist : { x : Int, y : Int } -> Int
        let dist v = v.x + v.y
    "#};
    // `x` is field 0, `y` is field 1 in canonical (sorted) order.
    assert_eq!(lower(src, "dist"), "fn0(%0) = (+ (field 0 %0) (field 1 %0))\n");
    assert!(codes(src, "dist").is_empty());
}

#[test]
fn row_polymorphic_field_access_uses_offset_evidence() {
    // A field access through a row variable cannot pick a constant slot; the
    // function takes a leading offset-evidence parameter (here `%1`) and the slot
    // is `base + evidence`.
    let src = indoc! {r#"
        module M

        let getX r = r.x
    "#};
    assert!(codes(src, "getX").is_empty(), "got {:?}", codes(src, "getX"));
    assert_eq!(lower(src, "getX"), "fn0(%1, %0) = (field 0+%1 %0)\n");
}

#[test]
fn lambda_projecting_a_row_polymorphic_field_captures_its_offset_evidence() {
    // A row-polymorphic field projection reads an offset-evidence local that is
    // embedded in the field descriptor (a `Dyn` index), not a child expression. A
    // lambda that projects such a field must therefore capture that evidence local
    // alongside the record, or the lifted lambda reads a stale slot at run time (a
    // wrong/garbage offset). Regression: free-variable collection once skipped the
    // evidence local buried in the `Dyn` index, so the lambda captured the record
    // but not its evidence.
    let src = indoc! {r#"
        module M

        let pick r = fun u -> r.x
    "#};
    assert!(codes(src, "pick").is_empty(), "got {:?}", codes(src, "pick"));
    let got = lower(src, "pick");
    // `pick` takes the evidence param `%2` and the record `%0`; the lifted lambda
    // captures BOTH (`[caps %0, %2]`) and projects `r.x` at the evidence slot
    // `0+%2`. Without the fix the capture list would be `[%0]` only.
    assert_eq!(
        got,
        "fn0(%2, %0) = (closure/heap fn1 [%0, %2])\nfn1(%1) [caps %0, %2] = (field 0+%2 %0)\n"
    );
}

#[test]
fn record_literal_lowers_to_sorted_data() {
    // Fields are stored in canonical (sorted-by-label) order, so `x` precedes
    // `y` regardless of how the literal is written.
    let src = indoc! {r#"
        module M

        let p = { y = 2, x = 1 }
    "#};
    assert_eq!(lower(src, "p"), "fn0() = (data 0 1 2)\n");
    assert!(codes(src, "p").is_empty());
}

#[test]
fn nullary_constructor_lowers_to_tagged_data() {
    let src = indoc! {r#"
        module M

        type T =
          | A
          | B Int

        let mkA = A
    "#};
    assert_eq!(lower(src, "mkA"), "fn0() = (data 0)\n");
    assert!(codes(src, "mkA").is_empty());
}

#[test]
fn constructor_with_field_lowers_to_tagged_data() {
    // `B` is the second constructor, so it carries tag 1 and its field.
    let src = indoc! {r#"
        module M

        type T =
          | A
          | B Int

        let mkB n = B n
    "#};
    assert_eq!(lower(src, "mkB"), "fn0(%0) = (data 1 %0)\n");
    assert!(codes(src, "mkB").is_empty());
}

#[test]
fn match_lowers_to_tag_tests_and_field_projections() {
    // The scrutinee is bound once, then a chain of tag tests selects an arm and
    // projects the matched constructor's field; the impossible final fallthrough
    // of this exhaustive match is an unreachable `<error>` leaf.
    let src = indoc! {r#"
        module M

        type T =
          | A Int
          | B Int

        let f t =
          match t with
          | A x -> x
          | B y -> y
    "#};
    assert_eq!(
        lower(src, "f"),
        "fn0(%0) = (let %3 = %0; (let %4 = (tag %3); (if (= %4 0) (let %1 = (field 0 %3); %1) (if (= %4 1) (let %2 = (field 0 %3); %2) <error>))))\n"
    );
    assert!(codes(src, "f").is_empty());
}

#[test]
fn float_comparison_selects_the_float_primitive() {
    let src = indoc! {r#"
        module M

        let lt = 1.0 < 2.0
    "#};
    assert_eq!(lower(src, "lt"), "fn0() = (<. 1 2)\n");
    assert!(codes(src, "lt").is_empty());
}

#[test]
fn structural_compare_lowers_to_the_compare_primitive() {
    // `<` on a non-numeric type (a tuple here) becomes the structural `compare`.
    let src = indoc! {r#"
        module M

        let before a b = (a, 1) < (b, 2)
    "#};
    assert!(codes(src, "before").is_empty());
    assert!(lower(src, "before").contains("compare"), "got {}", lower(src, "before"));
}

/// The lowered entry's arity matches the binding's parameter count, and every
/// global the body references resolves to a real binding somewhere.
#[track_caller]
fn assert_lowering_invariants(src: &str, name: &str) {
    use fai_syntax::ast::ItemKind;

    let (db, file) = db_with(src);
    let lowered = core(&db, file, fai_syntax::Symbol::intern(name));

    let params = fai_syntax::parse(&db, file)
        .module
        .items
        .iter()
        .find_map(|it| match &it.kind {
            ItemKind::Binding { name: n, params, .. } if n.as_str() == name => Some(params.len()),
            _ => None,
        })
        .unwrap();
    assert_eq!(lowered.entry().params.len(), params, "{name}: entry arity");
    fai_test_cases::program("resolvedCalls", src, name, params);

    for def in lowered.referenced_globals() {
        let target = db.source_file(def.file).expect("global's file is registered");
        assert!(
            fai_resolve::module_defs(&db, target).get(def.name).is_some(),
            "{name}: dangling global {}",
            def.name
        );
    }
}

#[test]
fn lowering_invariants_simple_binding() {
    assert_lowering_invariants(
        indoc! {r#"
            module M

            let add x y = x + y
        "#},
        "add",
    );
}

#[test]
fn lowering_invariants_composition() {
    assert_lowering_invariants(
        indoc! {r#"
            module M

            let twice f = f >> f
        "#},
        "twice",
    );
}

#[test]
fn lowering_invariants_returns_closure() {
    assert_lowering_invariants(
        indoc! {r#"
            module M

            let adder x = fun y -> x + y
        "#},
        "adder",
    );
}

#[test]
fn lowering_invariants_calls_helper_and_capability() {
    assert_lowering_invariants(
        indoc! {r#"
            module M

            let helper x = x + 1

            public main : Runtime -> Unit / { Console }
            let main r = r.console.writeLine (Int.toString (helper 1))
        "#},
        "main",
    );
}

// ── Intrinsic inlining ───────────────────────────────────────────────────────

mod inline {
    use fai_syntax::Symbol;

    use super::db_with;
    use crate::ir::Prim;
    use crate::{PrimWrapper, core, core_inlined, pretty_def, prim_wrapper};

    /// The recognizer's verdict on `name` in `src`.
    fn wrapper(src: &str, name: &str) -> Option<PrimWrapper> {
        let (db, file) = db_with(src);
        let rule = prim_wrapper(&db, file, Symbol::intern(name));
        if fai_test_cases::enabled() {
            let operands = rule.as_ref().map(|r| (format!("{:?}", r.op), &r.slots));
            fai_test_cases::program("wrapper", src, name, operands);
        }
        rule
    }

    /// `name`'s Core after intrinsic inlining, rendered compactly.
    fn inlined(src: &str, name: &str) -> String {
        let (db, file) = db_with(src);
        pretty_def(&core_inlined(&db, file, Symbol::intern(name)))
    }

    /// `name`'s Core before inlining, rendered compactly.
    fn raw(src: &str, name: &str) -> String {
        let (db, file) = db_with(src);
        pretty_def(&core(&db, file, Symbol::intern(name)))
    }

    // The recognizer (`prim_wrapper`). It is shape-based, so a user one-liner that
    // eta-expands an operator (which lowers to a primitive) is recognized too.

    #[test]
    fn recognizes_identity_operator_wrapper() {
        let src = "module M\n\nlet myAdd a b = a + b\n";
        assert_eq!(
            wrapper(src, "myAdd"),
            Some(PrimWrapper { op: Prim::IntAdd, slots: vec![0, 1] })
        );
    }

    #[test]
    fn recognizes_permuted_operator_wrapper() {
        // `b - a` reverses the operands, so the slots are the swapping permutation.
        let src = "module M\n\nlet rsub a b = b - a\n";
        assert_eq!(wrapper(src, "rsub"), Some(PrimWrapper { op: Prim::IntSub, slots: vec![1, 0] }));
    }

    #[test]
    fn two_swaps_restore_source_operand_order() {
        let src = "module M\nlet read xs i = Array.unsafeGet i xs\n";
        assert_eq!(
            wrapper(src, "read"),
            Some(PrimWrapper { op: Prim::ArrayGet, slots: vec![0, 1] })
        );
    }

    #[test]
    fn a_forwarded_array_read_keeps_the_inner_permutation() {
        let src = "module M\nlet read i xs = Array.unsafeGet i xs\n";
        assert_eq!(
            wrapper(src, "read"),
            Some(PrimWrapper { op: Prim::ArrayGet, slots: vec![1, 0] })
        );
    }

    #[test]
    fn a_user_wrapper_keeps_the_native_result_call_boundary() {
        let src = "module M\nlet cut text a b = RegexEngine.slice text a b\n";
        assert_eq!(wrapper(src, "cut"), None);
        assert!(inlined(src, "cut").contains("regexSlice"));
    }

    #[test]
    fn public_header_enumeration_reaches_the_underlying_primitive() {
        let src = "module M\nlet read headers = Headers.toList headers\n";
        assert_eq!(inlined(src, "read"), "fn0(%0) = (textPairsToList %0)\n");
        fai_test_cases::program("intrinsic", src, "read", "fai_text_pairs_to_list");
    }

    #[test]
    fn forwarding_does_not_follow_an_ordinary_user_body() {
        let src = "module M\nlet add x y = x + y\nlet call a b = add a b\n";
        assert_eq!(wrapper(src, "call"), None);
    }

    #[test]
    fn partial_standard_calls_keep_the_function_value() {
        assert_eq!(wrapper("module M\nlet first i = Array.unsafeGet i\n", "first"), None);
    }

    #[test]
    fn a_duplicated_forwarding_operand_does_not_replace_an_unused_input() {
        let src = "module M\nlet check x y = String.contains x x\n";
        assert_eq!(wrapper(src, "check"), None);
    }

    #[test]
    fn a_forwarder_cannot_discard_computation_inside_an_operand() {
        let src = "module M\nlet read i xs = Array.unsafeGet (i + 1) xs\n";
        assert_eq!(wrapper(src, "read"), None);
    }

    #[test]
    fn rejects_partial_arity_wrapper() {
        // One parameter, a two-operand primitive (a literal fills the other slot):
        // not an eta-expansion of the primitive over its parameters.
        let src = "module M\n\nlet inc x = x + 1\n";
        assert_eq!(wrapper(src, "inc"), None);
    }

    #[test]
    fn rejects_nested_body() {
        let src = "module M\n\nlet f a b = (a + b) + 1\n";
        assert_eq!(wrapper(src, "f"), None);
    }

    #[test]
    fn rejects_non_bijection_duplicate_parameter() {
        let src = "module M\n\nlet dbl a = a + a\n";
        assert_eq!(wrapper(src, "dbl"), None);
    }

    #[test]
    fn rejects_non_wrapper_definition() {
        let src = "module M\n\nlet f x = if x then 1 else 2\n";
        assert_eq!(wrapper(src, "f"), None);
    }

    // The inliner (`core_inlined`).

    #[test]
    fn inlines_identity_std_wrapper() {
        // `Int.toString x` is a saturated call to a re-export wrapper; it becomes
        // the primitive directly (the wrapper hop is gone).
        let src = "module M\n\nlet f x = Int.toString x\n";
        assert_eq!(raw(src, "f"), "fn0(%0) = (app @toString %0)\n");
        assert_eq!(inlined(src, "f"), "fn0(%0) = (intToString %0)\n");
        fai_test_cases::program("primitive", src, "f", "showInt");
    }

    #[test]
    fn inlines_into_nested_argument() {
        let src = "module M\n\nlet f x = Int.toString (x + 1)\n";
        assert_eq!(inlined(src, "f"), "fn0(%0) = (intToString (+ %0 1))\n");
        fai_test_cases::program("sequence", src, "f", ["+", "showInt"]);
    }

    #[test]
    fn inlines_identity_user_wrapper() {
        // `myAdd`'s parameters take locals %0/%1, so `f`'s `x` is %2.
        let src = "module M\n\nlet myAdd a b = a + b\n\nlet f x = myAdd x 1\n";
        assert_eq!(inlined(src, "f"), "fn0(%2) = (+ %2 1)\n");
        fai_test_cases::program("reduced", src, "f", ["+"]);
    }

    #[test]
    fn inlines_the_compare_prelude_wrapper() {
        // `Prelude.compare` is `let compare a b = Prim.compare a b`, so a saturated
        // `compare a b` inlines to the comparison primitive — at codegen, one
        // inline immediate compare on a known-immediate operand — not a call into
        // the wrapper.
        let src = "module M\n\nlet f a b = compare a b\n";
        assert_eq!(inlined(src, "f"), "fn0(%0, %1) = (compare %0 %1)\n");
        fai_test_cases::program("primitive", src, "f", "structural");
    }

    #[test]
    fn inlines_permuted_local_operands_without_owned_aliases() {
        let src = "module M\n\nlet f x xs = Array.push x xs\n";
        assert_eq!(inlined(src, "f"), "fn0(%0, %1) = (arrayPush %1 %0)\n");
        fai_test_cases::program("permuted", src, "f", ("push", [1, 0]));
    }

    #[test]
    fn permuted_computations_keep_order_preserving_bindings() {
        let src = "module M\nlet f x xs = Array.push (x + 1) (Array.reverse xs)\n";
        let result = inlined(src, "f");
        let first = result.find("(+ %0 1)").unwrap();
        let second = result.find("(app @reverse %1)").unwrap();
        assert!(first < second, "{result}");
        assert!(result.contains("(arrayPush %3 %2)"), "{result}");
        fai_test_cases::program("sequence", src, "f", ["+", "Array.reverse", "push"]);
    }

    #[test]
    fn permuted_global_values_are_still_forced_in_source_order() {
        let src =
            "module M\nlet item = 7\nlet values = [| 1 |]\nlet f u = Array.push item values\n";
        let result = inlined(src, "f");
        assert!(result.find("= @item").unwrap() < result.find("= @values").unwrap(), "{result}");
        fai_test_cases::program("forcingOrder", src, "f", ["M.item", "M.values", "push"]);
    }

    #[test]
    fn borrowed_array_get_keeps_its_original_local() {
        let src = "module M\nlet f i xs = Array.unsafeGet i xs\n";
        assert_eq!(inlined(src, "f"), "fn0(%0, %1) = (arrayGet %1 %0)\n");
        fai_test_cases::program("permuted", src, "f", ("get", [1, 0]));
    }

    #[test]
    fn does_not_inline_first_class_use() {
        // The wrapper is used as a value, not in a saturated call, so it keeps its
        // `Global` reference (and stays compiled for first-class use).
        let src = "module M\n\nlet f = Int.toString\n";
        assert_eq!(inlined(src, "f"), raw(src, "f"));
        fai_test_cases::program("functionValue", src, "f", ("Int", "toString", 0));
    }

    #[test]
    fn does_not_inline_partial_application() {
        let src = "module M\n\nlet myAdd a b = a + b\n\nlet f = myAdd 1\n";
        assert_eq!(inlined(src, "f"), raw(src, "f"));
        fai_test_cases::program("functionValue", src, "f", ("M", "myAdd", 1));
    }

    #[test]
    fn does_not_inline_non_wrapper_call() {
        // `g`'s parameter takes local %0, so `f`'s `x` is %1.
        let src = "module M\n\nlet g x = x + 1\n\nlet f x = g x\n";
        assert_eq!(inlined(src, "f"), "fn0(%1) = (app @g %1)\n");
        fai_test_cases::program("nonWrapper", src, "f", "M.g");
    }

    #[test]
    fn inlines_inside_a_lifted_lambda() {
        // The wrapper call lives in a lifted lambda (`fun x -> Int.toString x`),
        // which `core_inlined` rewrites just like the entry function.
        let src = "module M\n\nlet f = fun x -> Int.toString x\n";
        let out = inlined(src, "f");
        assert!(out.contains("(intToString %"), "expected inlined prim in the lambda:\n{out}");
        assert!(!out.contains("@toString"), "wrapper call should be gone:\n{out}");
        fai_test_cases::program("primitive", src, "f", "showInt");
    }

    #[test]
    fn recognizes_and_inlines_a_foreign_wrapper() {
        // A `foreign` declaration's synthesized entry is itself an
        // eta-foreign-wrapper (its body is a bare `Foreign` over its parameters), so
        // a saturated call to it folds to a bare foreign call — the foreign peer of
        // the prim wrapper — with no wrapper hop.
        use crate::{ForeignWrapper, foreign_wrapper};
        let src = "module M\n\n\
            foreign \"fai_x\" prim : Int -> Int / { Console }\n\n\
            let caller n = prim n\n";
        let (db, file) = db_with(src);
        assert_eq!(
            foreign_wrapper(&db, file, Symbol::intern("prim")),
            // A user (non-std) foreign uses the marshalled ABI.
            Some(ForeignWrapper {
                symbol: Symbol::intern("fai_x"),
                slots: vec![0],
                marshalled: true
            })
        );
        assert_eq!(inlined(src, "caller"), "fn0(%0) = (foreign-m \"fai_x\" %0)\n");
        fai_test_cases::program("foreign", src, "caller", "fai_x");
    }
}

// ── General helper inlining ──────────────────────────────────────────────────

mod helper_inline {
    use fai_syntax::Symbol;

    use super::db_with;
    use crate::{core_inlined, helper_inlined, inline_summary, pretty_def};

    /// `name`'s Core after general helper inlining, rendered compactly.
    fn folded(src: &str, name: &str) -> String {
        let (db, file) = db_with(src);
        let def = helper_inlined(&db, file, Symbol::intern(name));
        super::record_references(src, name, &def);
        pretty_def(&def)
    }

    /// `name`'s Core after only intrinsic (prim) inlining, rendered compactly.
    fn prim_only(src: &str, name: &str) -> String {
        let (db, file) = db_with(src);
        pretty_def(&core_inlined(&db, file, Symbol::intern(name)))
    }

    /// The inliner's eligibility verdict for `name` (its arity when inlinable).
    fn summary(src: &str, name: &str) -> Option<usize> {
        let (db, file) = db_with(src);
        let summary = inline_summary(&db, file, Symbol::intern(name));
        fai_test_cases::value("helper", src, name, summary)
    }

    // Eligibility (`inline_summary`).

    #[test]
    fn small_non_recursive_helper_is_eligible() {
        // `inc x = x + 1` is not a prim wrapper (the `1` operand is not a parameter),
        // so the intrinsic inliner leaves it; the helper inliner admits it (arity 1).
        let src = "module M\n\nlet inc x = x + 1\n";
        assert_eq!(summary(src, "inc"), Some(1));
    }

    #[test]
    fn self_recursive_helper_is_ineligible() {
        let src = "module M\n\nlet loop n = if n <= 0 then 0 else loop (n - 1)\n";
        assert_eq!(summary(src, "loop"), None);
    }

    #[test]
    fn mutually_recursive_helper_is_ineligible() {
        let src = "module M\n\nlet ping n = if n <= 0 then 0 else pong (n - 1)\n\n\
                   let pong n = if n <= 0 then 1 else ping (n - 1)\n";
        assert_eq!(summary(src, "ping"), None);
        assert_eq!(summary(src, "pong"), None);
    }

    #[test]
    fn nullary_binding_is_ineligible() {
        // A 0-arg constant is referenced as a bare global, not a call; out of scope.
        let src = "module M\n\nlet answer = 42\n";
        assert_eq!(summary(src, "answer"), None);
    }

    #[test]
    fn lambda_carrying_helper_is_ineligible() {
        // A nested lambda lifts to a second function; a multi-function definition is
        // not inlined (its `MakeClosure` would reference a sibling that is not copied).
        let src = "module M\n\nlet adder x = fun y -> x + y\n";
        assert_eq!(summary(src, "adder"), None);
    }

    #[test]
    fn oversized_helper_is_ineligible() {
        // A long sum chain exceeds the node budget; a short one does not.
        let big_terms = vec!["x"; 60].join(" + ");
        let big = format!("module M\n\nlet big x = {big_terms}\n");
        assert_eq!(summary(&big, "big"), None, "a >64-node body is over budget");
        let small = "module M\n\nlet small x = x + x + x\n";
        assert_eq!(summary(small, "small"), Some(1));
    }

    // The inliner (`helper_inlined`).

    #[test]
    fn inlines_a_small_helper_call() {
        // `f`'s call to `inc` becomes the bound-and-folded body; `inc`'s parameter
        // (%0) is remapped to a fresh local (%2) bound to the argument (%1).
        let src = "module M\n\nlet inc x = x + 1\n\nlet f y = inc y\n";
        assert_eq!(prim_only(src, "f"), "fn0(%1) = (app @inc %1)\n");
        assert_eq!(folded(src, "f"), "fn0(%1) = (let %2 = %1; (+ %2 1))\n");
    }

    #[test]
    fn folds_transitively_through_a_chain() {
        // `outer` calls `inner`; `f` calls `outer`. The folded `f` contains neither
        // call: `inner` was folded into `outer`, and that folded `outer` into `f`.
        let src = "module M\n\nlet inner x = x + 1\n\n\
                   let outer y = inner y + 10\n\n\
                   let f z = outer z\n";
        let out = folded(src, "f");
        assert!(!out.contains("@outer"), "outer should be folded into f:\n{out}");
        assert!(!out.contains("@inner"), "inner should be folded transitively:\n{out}");
    }

    #[test]
    fn does_not_inline_a_recursive_call() {
        // `loop` is recursive, so a caller keeps the call (the body is not unrolled).
        let src = "module M\n\nlet loop n = if n <= 0 then 0 else loop (n - 1)\n\n\
                   let f x = loop x\n";
        let out = folded(src, "f");
        assert!(out.contains("@loop"), "a recursive callee stays a call:\n{out}");
    }

    #[test]
    fn does_not_inline_a_first_class_use() {
        // `inc` is used as a value, not in a call, so it keeps its `Global` reference.
        let src = "module M\n\nlet inc x = x + 1\n\nlet f = inc\n";
        assert_eq!(folded(src, "f"), prim_only(src, "f"));
    }

    #[test]
    fn does_not_inline_a_partial_application() {
        // An under-saturated call is a closure, not a saturated direct call.
        let src = "module M\n\nlet add a b = a + b + 0\n\nlet f = add 1\n";
        assert_eq!(folded(src, "f"), prim_only(src, "f"));
    }

    #[test]
    fn inlines_the_prefix_of_an_over_application() {
        // `pick` (arity 1) returns a function; `pick true x` over-applies it. The
        // prefix is inlined and the surplus argument applied to the result, so the
        // call to `pick` is gone but the returned functions remain referenced.
        let src = "module M\n\nlet twice n = n + n\n\nlet thrice n = n + n + n\n\n\
                   let pick b = if b then twice else thrice\n\n\
                   let f x = pick true x\n";
        let out = folded(src, "f");
        assert!(!out.contains("@pick"), "pick's prefix should be inlined:\n{out}");
        assert!(out.contains("(if "), "the inlined body keeps its conditional:\n{out}");
        assert!(out.contains("@twice") && out.contains("@thrice"), "branches stay:\n{out}");
    }

    #[test]
    fn unchanged_definition_returns_the_prim_inlined_form() {
        // A definition with no inlinable calls is returned as-is (the early-cutoff
        // fast path), identical to its intrinsic-inlined form.
        let src = "module M\n\nlet f x = x + 1\n";
        assert_eq!(folded(src, "f"), prim_only(src, "f"));
    }

    /// The eligibility verdict for `name` in the standard-library module `module`.
    fn std_summary(module: &str, name: &str) -> Option<usize> {
        let (db, _m) = db_with("module M\n");
        let file = fai_resolve::module_file(&db, fai_resolve::ModuleName(Symbol::intern(module)))
            .expect("the standard library module is embedded");
        let summary = inline_summary(&db, file, Symbol::intern(name));
        fai_test_cases::embedded(&db, file, "helper", name, summary);
        summary
    }

    #[test]
    fn dict_smart_constructors_inline_but_balance_does_not() {
        // The reuse-critical smart constructors are small enough to fold in, so a
        // hot-spine `bin`/`singleton` call recycles the matched cell. The rotating
        // `balance` stays a shared call (well over the budget), so rebalancing
        // allocates fresh — exactly the cost model the acceptance pins.
        assert!(std_summary("Dict", "bin").is_some(), "Dict.bin must inline");
        assert!(std_summary("Dict", "singleton").is_some(), "Dict.singleton must inline");
        assert_eq!(std_summary("Dict", "balance"), None, "Dict.balance must stay a call");
        assert!(std_summary("Set", "bin").is_some(), "Set.bin must inline");
        assert!(std_summary("Set", "singleton").is_some(), "Set.singleton must inline");
        assert_eq!(std_summary("Set", "balance"), None, "Set.balance must stay a call");
    }
}

mod simplify {
    use std::sync::Arc;

    use fai_db::Db;
    use fai_syntax::Symbol;

    use super::db_with;
    use crate::{core_inlined, helper_inlined, pretty_def, simplified};

    /// `name`'s Core after the simplify pass, rendered compactly.
    fn simp(src: &str, name: &str) -> String {
        let (db, file) = db_with(src);
        pretty_def(&simplified(&db, file, Symbol::intern(name)))
    }

    /// `name`'s Core after simplify then helper inlining, rendered compactly.
    fn simp_helper(src: &str, name: &str) -> String {
        let (db, file) = db_with(src);
        pretty_def(&helper_inlined(&db, file, Symbol::intern(name)))
    }

    /// The `FoldPipeline` shape: a CAF composed from `>>` and a partial application,
    /// folded over a range. The headline closure-confinement case.
    const FOLD_PIPELINE: &str = "module M\n\n\
        let shift k x = x + k\n\n\
        let transform = (fun x -> x + 1) >> (fun x -> x * 2) >> shift 3\n\n\
        let run n = List.foldl (fun acc x -> acc + transform x) 0 (List.range 0 n)\n";

    #[test]
    fn caf_composition_reduces_to_arithmetic() {
        // Inlining the `transform` CAF, reducing the two `>>` compositions, and
        // beta-reducing the two lambdas leaves a saturated `shift` call over pure
        // arithmetic — no closure, no `>>`, no reference to the now-dead `transform`.
        let got = simp(FOLD_PIPELINE, "run");
        assert_eq!(
            got,
            "fn0(%4) = (app @foldl (closure/static fn1 []) 0 (app @range 0 %4))\n\
             fn1(%5, %6) = (+ %5 (app @shift 3 (let %10 = (let %9 = %6; (+ %9 1)); (* %10 2))))\n",
        );
        assert!(!got.contains("@transform"), "the CAF is inlined away: {got}");
        assert!(!got.contains("@>>"), "the compositions are reduced: {got}");
        assert!(!got.contains("closure/heap"), "no heap closure remains: {got}");
        fai_test_cases::program("reduced", FOLD_PIPELINE, "run", ["+", "*", "+", "+"]);
    }

    #[test]
    fn fold_pipeline_helper_inlines_shift_to_pure_arithmetic() {
        // After simplify, the residual same-file `shift` call is folded by helper
        // inlining, so the fold's element body is pure `+`/`*` — what fusion then
        // turns into a register loop (no closure, no call).
        let got = simp_helper(FOLD_PIPELINE, "run");
        assert!(!got.contains("@shift"), "shift is helper-inlined: {got}");
        assert!(!got.contains("@transform") && !got.contains("@>>"), "no composition: {got}");
        assert!(!got.contains("closure/heap") && !got.contains("(app stack"), "no closure: {got}");
        // The element body is the composed arithmetic `((x + 1) * 2) + 3`.
        assert!(got.contains("(+ ") && got.contains("(* "), "arithmetic body: {got}");
        fai_test_cases::program("reduced", FOLD_PIPELINE, "run", ["+", "*", "+", "+"]);
    }

    #[test]
    fn identity_application_reduces_to_its_argument() {
        let src = "module M\n\nlet f x = identity x\n";
        assert_eq!(simp(src, "f"), "fn0(%0) = %0\n");
        fai_test_cases::program("reduced", src, "f", Vec::<String>::new());
    }

    #[test]
    fn pipe_application_reduces_to_a_direct_call() {
        // `x |> g` becomes `g x` — a direct application of the same-file `g`.
        let src = "module M\n\nlet g y = y + 1\n\nlet f x = x |> g\n";
        let got = simp(src, "f");
        assert_eq!(got, "fn0(%1) = (app @g %1)\n");
        assert!(!got.contains("@|>"), "the pipe operator is reduced away: {got}");
        fai_test_cases::program("reduced", src, "f", ["+"]);
    }

    #[test]
    fn const_application_keeps_the_discarded_operand() {
        // Save `a` before evaluating the discarded `b`, preserving strict order.
        let src = "module M\n\nlet f a b = const a b\n";
        assert_eq!(simp(src, "f"), "fn0(%0, %1) = (let %2 = %0; (let %3 = %1; %2))\n");
    }

    #[test]
    fn const_argument_edit_matches_clean_reduction() {
        let source = "module M\nlet f x = const (x + 1) (x + 2)\n";
        let (mut db, file) = db_with(source);
        let name = Symbol::intern("f");
        let before = pretty_def(&simplified(&db, file, name));
        let edited = source.replace("x + 1", "x + 3");
        db.add_source("M.fai".into(), edited.clone());
        let after = pretty_def(&simplified(&db, file, name));
        assert_ne!(before, after);
        assert_eq!(after, simp(&edited, "f"));
        fai_test_cases::definition_edits(
            &[&[("M.fai", source)], &[("M.fai", &edited)]],
            "M.f",
            &[true],
        );
    }

    #[test]
    fn const_comment_edit_cuts_off_before_helper_inlining() {
        let source = "module M\nlet f x = const (x + 1) (x + 2)\n";
        let (mut db, file) = db_with(source);
        let name = Symbol::intern("f");
        let before = helper_inlined(&db, file, name);
        db.enable_event_log();
        let edited = format!("{source}// comment\n");
        db.add_source("M.fai".into(), edited.clone());
        assert_eq!(before, helper_inlined(&db, file, name));
        let events = db.take_events();
        assert!(!events.iter().any(|e| e.contains("helper_inlined")), "{events:?}");
        fai_test_cases::definition_edits(
            &[&[("M.fai", source)], &[("M.fai", &edited)]],
            "M.f",
            &[false],
        );
    }

    #[test]
    fn beta_reduces_an_applied_lambda() {
        // `(fun y -> y + 1) x` inlines the lambda, binding its parameter to a fresh
        // local; the lifted lambda is then dead and pruned (one function remains).
        let src = "module M\n\nlet f x = (fun y -> y + 1) x\n";
        let got = simp(src, "f");
        assert_eq!(got, "fn0(%0) = (let %2 = %0; (+ %2 1))\n");
        assert!(!got.contains("closure"), "the applied lambda is beta-reduced: {got}");
        fai_test_cases::program("reduced", src, "f", ["+"]);
    }

    #[test]
    fn beta_reduces_an_applied_capturing_lambda() {
        // A capturing lambda applied in place inlines too, mapping its capture slot
        // to the supplied local.
        let src = "module M\n\nlet f k x = (fun y -> y + k) x\n";
        let got = simp(src, "f");
        assert!(!got.contains("closure"), "the capturing lambda is beta-reduced: {got}");
        // The body adds the argument (bound fresh) to the captured `k` (%0).
        assert!(got.contains("(+ ") && got.contains("%0"), "captured k is used: {got}");
        fai_test_cases::program("reduced", src, "f", ["+"]);
    }

    #[test]
    fn caf_partial_application_flattens_to_a_saturated_call() {
        // A CAF bound to a partial application (`shift 3`) inlines and the curried
        // application flattens to one saturated call.
        let src = "module M\n\nlet shift k x = x + k\n\nlet add3 = shift 3\n\nlet f x = add3 x\n";
        let got = simp(src, "f");
        assert_eq!(got, "fn0(%2) = (app @shift 3 %2)\n");
        assert!(!got.contains("@add3"), "the CAF is inlined: {got}");
        fai_test_cases::program("reduced", src, "f", ["+"]);
    }

    #[test]
    fn value_position_caf_is_not_inlined() {
        // A CAF used as a value (passed to `List.map`), not applied, is left alone —
        // inlining it there only relocates allocation for no benefit.
        let src = "module M\n\n\
            let transform = (fun x -> x + 1) >> (fun x -> x * 2)\n\n\
            let f xs = List.map transform xs\n";
        let got = simp(src, "f");
        assert!(got.contains("@transform"), "a value-position CAF is kept: {got}");
    }

    #[test]
    fn impure_compose_operand_is_not_reduced() {
        // `(getf 0 >> double) x`: the first operand is an indirect call (through a
        // parameter), which the purity guard treats as impure, so the composition is
        // left intact rather than reordered.
        let src = "module M\n\n\
            let double y = y * 2\n\n\
            let f getf x = (getf 0 >> double) x\n";
        let got = simp(src, "f");
        assert!(got.contains("@>>"), "an impure-operand composition is not reduced: {got}");
        fai_test_cases::program("ordinaryCall", src, "f", "Prelude.>>");
    }

    #[test]
    fn simplify_is_skipped_in_the_standard_library() {
        // A file explicitly registered as standard-library origin is not
        // simplified, so the combinators stay exercised by their own contracts. The
        // identical construct in a user module *is* reduced.
        let user = "module U\n\nlet g y = y + 1\n\nlet f x = x |> g\n";
        let std = "module S\n\nlet g y = y + 1\n\nlet f x = x |> g\n";
        let mut db = fai_db::FaiDatabase::new();
        fai_types::std_lib::load_std(&mut db);
        let uid = db.add_source("U.fai".into(), user.to_owned());
        let sid = db.add_source_with_origin(
            "<std>/S.fai".into(),
            std.to_owned(),
            fai_db::SourceOrigin::StandardLibrary,
        );
        let ufile = db.source_file(uid).unwrap();
        let sfile = db.source_file(sid).unwrap();
        let name = Symbol::intern("f");

        // The user module reduces the pipe; the std-classified one does not.
        assert!(!pretty_def(&simplified(&db, ufile, name)).contains("@|>"), "user reduced");
        assert!(pretty_def(&simplified(&db, sfile, name)).contains("@|>"), "std kept");
        // The std skip returns the `core_inlined` input unchanged (pointer-equal).
        assert!(Arc::ptr_eq(&simplified(&db, sfile, name), &core_inlined(&db, sfile, name)));
    }

    #[test]
    fn caf_with_an_unsupported_body_is_not_inlined() {
        // `(<)` as a first-class value is outside the native subset (a lowering
        // error node with a diagnostic). Inlining such a CAF would move the error
        // into the caller and make the CAF unreachable, dropping its diagnostic — so
        // a CAF whose body contains an error is left as a call (still reachable).
        let src = "module M\n\n\
            public lt : Int -> Int -> Bool\n\
            let lt = (<)\n\n\
            public run : Int -> Bool\n\
            let run k = lt k 2\n";
        let got = simp(src, "run");
        assert!(got.contains("@lt"), "an error-bodied CAF is not inlined: {got}");
        fai_test_cases::program("ordinaryCall", src, "run", "M.lt");
    }

    #[test]
    fn row_polymorphic_call_evidence_is_not_flattened() {
        // A row-polymorphic function's call lowers to a nested application whose
        // leading argument is offset *evidence* (`(app (app @shift 0) rec)`), which
        // code generation passes as a separate partial application. Flattening must
        // leave it intact (an unsignatured record-update helper generalizes to
        // row-polymorphic, so this is the common case).
        let src = "module M\n\n\
            type P = { x : Int, y : Int }\n\n\
            let shift p = { p with x = p.x + 1 }\n\n\
            public run : Int -> Int\n\
            let run k = (shift { x = k, y = 0 }).x\n";
        let got = simp(src, "run");
        assert!(got.contains("(app (app @shift"), "evidence application is preserved: {got}");
        fai_test_cases::program("recordOffset", src, "run", ("M.shift", 0));
    }

    #[test]
    fn cross_module_caf_is_not_inlined() {
        // CAF inlining is intra-file (the cross-module firewall): a public CAF
        // applied from another module is left as a call, not spliced, so a body edit
        // never crosses a module boundary.
        let a = "module A\n\n\
            public transform : Int -> Int\n\
            let transform = (fun x -> x + 1) >> (fun x -> x * 2)\n";
        let b = "module B\n\n\
            public run : Int -> Int\n\
            let run x = A.transform x\n";
        let mut db = fai_db::FaiDatabase::new();
        fai_types::std_lib::load_std(&mut db);
        db.add_source("A.fai".into(), a.to_owned());
        let bid = db.add_source("B.fai".into(), b.to_owned());
        let bfile = db.source_file(bid).unwrap();
        let got = pretty_def(&simplified(&db, bfile, Symbol::intern("run")));
        let (module, name, retained) = fai_test_cases::checked_value(
            &db,
            bfile,
            "retainedCallee",
            "run",
            ("A".to_owned(), "transform".to_owned(), got.contains("@transform")),
        );
        assert_eq!((module.as_str(), name.as_str()), ("A", "transform"));
        assert!(retained, "a cross-module CAF is not inlined: {got}");
    }

    #[test]
    fn a_user_shadowed_compose_is_not_reduced() {
        // Recognition is by resolved identity: a module that defines its own `>>`
        // resolves the call to *its* definition, not `Prelude`'s, so the composition
        // is left intact (a user operator is an ordinary function).
        let src = "module M\n\n\
            let (>>) f g = fun x -> g (f x)\n\n\
            let inc z = z + 1\n\n\
            let double y = y * 2\n\n\
            let f x = (inc >> double) x\n";
        let got = simp(src, "f");
        let text = fai_test_cases::Printed::new("choiceAccess", src, "f", got);
        assert!(text.contains("@>>"), "a shadowed `>>` is not the recognized combinator");
    }

    #[test]
    fn caf_body_edit_resimplifies_caller_but_not_recognition() {
        // Editing the `transform` CAF's body re-runs `simplified` for `run` (the
        // inlining dependency is tracked) and changes its result, but does not re-run
        // `combinator_defs` — recognition reads only module headers, so it is
        // firewalled from any combinator/CAF body edit.
        let module = |k: i64| {
            format!(
                "module M\n\n\
                 let shift k x = x + k\n\n\
                 let transform = (fun x -> x + 1) >> (fun x -> x * 2) >> shift {k}\n\n\
                 let run n = List.foldl (fun acc x -> acc + transform x) 0 (List.range 0 n)\n"
            )
        };
        let mut db = fai_db::FaiDatabase::new();
        fai_types::std_lib::load_std(&mut db);
        let id = db.add_source("M.fai".into(), module(3));
        let file = db.source_file(id).unwrap();
        let run = Symbol::intern("run");
        let before = pretty_def(&simplified(&db, file, run));

        db.enable_event_log();
        db.add_source("M.fai".into(), module(5));
        let after = pretty_def(&simplified(&db, file, run));
        let events = db.take_events();

        assert_ne!(before, after, "a CAF body edit changes the caller's reduced body");
        assert!(after.contains("@shift 5"), "the edited constant flows into `run`: {after}");
        assert!(
            events.iter().any(|e| e.contains("simplified")),
            "`run` is re-simplified after the CAF body edit",
        );
        assert!(
            !events.iter().any(|e| e.contains("combinator_defs")),
            "recognition (combinator_defs) is firewalled from a body edit: {events:?}",
        );
        fai_test_cases::definition_edits(
            &[&[("M.fai", &module(3))], &[("M.fai", &module(5))]],
            "M.run",
            &[true],
        );
    }
}
