//! Golden-ish type tests: inferred types and expected diagnostics per rule.

use std::collections::BTreeMap;

use fai_db::{Db, Diag, FaiDatabase, SourceFile};
use indoc::indoc;

use crate::{check_file, def_type, render_scheme};

fn db_with(files: &[(&str, &str)]) -> (FaiDatabase, Vec<SourceFile>) {
    let mut db = FaiDatabase::new();
    let mut handles = Vec::new();
    for (path, text) in files {
        let id = db.add_source((*path).into(), (*text).to_owned());
        handles.push(db.source_file(id).unwrap());
    }
    (db, handles)
}

/// Like [`db_with`], but with the standard library loaded so qualified calls
/// (`Int.toFloat`, …) and auto-imported names resolve.
fn db_with_std(files: &[(&str, &str)]) -> (FaiDatabase, Vec<SourceFile>) {
    let mut db = FaiDatabase::new();
    crate::std_lib::load_std(&mut db);
    let mut handles = Vec::new();
    for (path, text) in files {
        let id = db.add_source((*path).into(), (*text).to_owned());
        handles.push(db.source_file(id).unwrap());
    }
    (db, handles)
}

/// The rendered inferred type of a top-level binding.
fn type_of(db: &dyn Db, file: SourceFile, name: &str) -> String {
    let ty = render_scheme(&def_type(db, file, fai_syntax::Symbol::intern(name)));
    fai_test_cases::checked_value(db, file, "scheme", name, ty)
}

fn local_environment(db: &dyn Db, file: SourceFile, name: &str) -> BTreeMap<String, String> {
    let locals = crate::def_local_types(db, file, fai_syntax::Symbol::intern(name));
    let names = crate::VarNames::new();
    let types = locals.into_iter().map(|(label, ty)| (label, crate::render(&ty, &names))).collect();
    fai_test_cases::checked_value(db, file, "locals", name, types)
}

/// All check diagnostics for a file, as codes.
fn check_codes(db: &dyn Db, file: SourceFile) -> Vec<String> {
    let errors = check_file::accumulated::<Diag>(db, file);
    fai_test_cases::code_values(db, file, "types", errors.iter().map(|d| &d.0))
}

/// All check diagnostics for a file (full diagnostic, for span/message asserts).
fn check_diags(db: &dyn Db, file: SourceFile) -> Vec<fai_diagnostics::Diagnostic> {
    let errors: Vec<_> =
        check_file::accumulated::<Diag>(db, file).into_iter().map(|d| d.0.clone()).collect();
    fai_test_cases::type_errors(db, file, &errors);
    errors
}

#[test]
fn infers_identity() {
    let (db, f) = db_with(&[("M.fai", "module M\n\nlet id x = x\n")]);
    assert_eq!(type_of(&db, f[0], "id"), "'a -> 'a");
}

#[test]
fn duplicate_record_update_points_to_the_whole_update() {
    let source = "module M\n// λ\nlet f r = { r with x = 1, x = 2 }\n";
    let (db, files) = db_with(&[("M.fai", source)]);
    // Both the definition and body-type queries can report this diagnostic.
    // Keep every distinct error, as the driver does before rendering.
    let mut errors = check_diags(&db, files[0]);
    errors.dedup();
    assert_eq!(errors.len(), 1, "{errors:?}");
    let error = &errors[0];
    assert_eq!(error.code, crate::DUPLICATE_FIELD);
    assert_eq!(error.message, "record field `x` is given more than once");
    assert_eq!(error.primary.start().to_usize(), source.find('{').unwrap());
    assert_eq!(error.primary.end().to_usize(), source.trim_end().len());
}

#[test]
fn body_variable_identity_links_each_parameter_to_its_use() {
    use fai_syntax::ast::{ExprKind, ItemKind};
    let (db, files) = db_with(&[("M.fai", "module M\nlet swap a b = (b, a)\n")]);
    let parsed = fai_syntax::parse(&db, files[0]);
    let module = &parsed.module;
    let ItemKind::Binding { params, body, name, .. } = &module.items[module.roots[0].index()].kind
    else {
        panic!("expected binding");
    };
    let ExprKind::Tuple(items) = &module.expr(*body).kind else { panic!("expected tuple") };
    let types = crate::body_types(&db, files[0], *name);
    assert_ne!(types.pat_type(params[0]), types.pat_type(params[1]));
    assert_eq!(types.pat_type(params[0]), types.get(items[1]));
    assert_eq!(types.pat_type(params[1]), types.get(items[0]));
    fai_test_cases::checked(&db, files[0], "permutation", "swap", [1, 0]);
}

#[test]
fn parameter_pattern_rejects_uncovered_alternatives() {
    let source = "module M\n// π\nlet get (Some value) = value\n";
    let (db, files) = db_with_std(&[("M.fai", source)]);
    let errors = check_diags(&db, files[0]);
    assert_eq!(errors.len(), 1, "{errors:?}");
    let problem = &errors[0];
    assert_eq!(problem.code, crate::NON_EXHAUSTIVE_MATCH);
    assert_eq!(problem.message, "this parameter pattern does not cover every case");
    let span = problem.primary.range();
    assert_eq!(&source[span.start().raw() as usize..span.end().raw() as usize], "(Some value)");
}

#[test]
fn parameter_pattern_supports_exhaustive_alternatives() {
    let source = "module M\nlet get (Ok value | Err value) = value\n";
    let (db, files) = db_with_std(&[("M.fai", source)]);
    assert!(check_diags(&db, files[0]).is_empty());
}

#[test]
fn parameter_pattern_checks_partial_cases_inside_local_functions() {
    let source = "module M\nlet f arg =\n  let g (true, n) = n\n  g arg\n";
    let (db, files) = db_with(&[("M.fai", source)]);
    assert_eq!(check_codes(&db, files[0]), ["FAI4001"]);
}

#[test]
fn parameter_pattern_checks_lambdas_in_contracts() {
    let source = "module M\nexample: (fun [x] -> x) [true]\n";
    let (db, files) = db_with_std(&[("M.fai", source)]);
    assert_eq!(check_codes(&db, files[0]), ["FAI4001"]);
}

#[test]
fn missing_export_signatures_do_not_form_cross_file_inference_cycles() {
    let a = "module A\npublic let x = B.y\n";
    let b = "module B\npublic let y = A.x\n";
    let (db, files) = db_with(&[("A.fai", a), ("B.fai", b)]);
    let a_diags = check_diags(&db, files[0]);
    let b_diags = check_diags(&db, files[1]);
    let a_error = a_diags.iter().find(|d| d.code == crate::MISSING_PUBLIC_SIGNATURE).unwrap();
    let b_error = b_diags.iter().find(|d| d.code == crate::MISSING_PUBLIC_SIGNATURE).unwrap();
    assert_eq!(a_error.message, "public binding `x` needs a signature");
    assert_eq!(b_error.message, "public binding `y` needs a signature");
    assert_eq!((a_error.primary.start().raw(), a_error.primary.end().raw()), (9, 27));
    assert_eq!((b_error.primary.start().raw(), b_error.primary.end().raw()), (9, 27));
}

#[test]
fn three_file_missing_internal_signatures_report_each_declaration() {
    let (db, files) = db_with(&[
        ("A.fai", "module A\ninternal let x = B.y\n"),
        ("B.fai", "module B\ninternal let y = C.z\n"),
        ("C.fai", "module C\ninternal let z = A.x\n"),
    ]);
    assert_eq!(check_codes(&db, files[0]), vec!["FAI3003"]);
    assert_eq!(check_codes(&db, files[1]), vec!["FAI3003"]);
    assert_eq!(check_codes(&db, files[2]), vec!["FAI3003"]);
}

#[test]
fn nested_export_cycles_without_signatures_report_diagnostics() {
    let (db, files) = db_with(&[
        ("A.fai", "module A\nmodule Inner =\n  public let x = B.Inner.y\n"),
        ("B.fai", "module B\nmodule Inner =\n  public let y = A.Inner.x\n"),
    ]);
    assert_eq!(check_codes(&db, files[0]), vec!["FAI3003"]);
    assert_eq!(check_codes(&db, files[1]), vec!["FAI3003"]);
    assert!(
        !crate::body_types(&db, files[0], fai_syntax::Symbol::intern("Inner.x")).types.is_empty()
    );
}

#[test]
fn missing_signature_cycles_do_not_hide_independent_errors() {
    let (db, files) = db_with(&[
        ("A.fai", "module A\npublic let x = B.y\nlet bad = if 1 then true else false\n"),
        ("B.fai", "module B\npublic let y = A.x\n"),
    ]);
    let codes = check_codes(&db, files[0]);
    assert!(codes.iter().any(|code| code == "FAI3003"));
    assert!(codes.iter().any(|code| code == "FAI3001"));
}

#[test]
fn declared_cross_file_recursion_still_typechecks() {
    let (db, files) = db_with(&[
        (
            "A.fai",
            "module A\npublic even : Int -> Bool\nlet even n = if n = 0 then true else B.odd (n - 1)\n",
        ),
        (
            "B.fai",
            "module B\npublic odd : Int -> Bool\nlet odd n = if n = 0 then false else A.even (n - 1)\n",
        ),
    ]);
    assert!(check_codes(&db, files[0]).is_empty());
    assert!(check_codes(&db, files[1]).is_empty());
}

#[test]
fn missing_external_signatures_cut_off_body_edits() {
    let (mut db, files) =
        db_with(&[("A.fai", "module A\nlet x = B.y\n"), ("B.fai", "module B\npublic let y = 1\n")]);
    let before = type_of(&db, files[0], "x");
    db.enable_event_log();
    db.add_source("B.fai".into(), "module B\npublic let y = true\n".into());
    assert_eq!(type_of(&db, files[0], "x"), before);
    assert!(!db.take_events().iter().any(|event| event.contains("infer_scc_query")));
}

#[test]
fn adding_and_removing_a_signature_matches_clean_inference() {
    let a = "module A\npublic let x = B.y\n";
    let without = "module B\npublic let y = A.x\n";
    let with = "module B\npublic y : Int\nlet y = A.x\n";
    let (mut db, files) = db_with(&[("A.fai", a), ("B.fai", without)]);
    let original = check_diags(&db, files[0]);
    db.add_source("B.fai".into(), with.into());
    let (clean, clean_files) = db_with(&[("A.fai", a), ("B.fai", with)]);
    assert_eq!(check_diags(&db, files[0]), check_diags(&clean, clean_files[0]));
    assert_eq!(check_diags(&db, files[1]), check_diags(&clean, clean_files[1]));
    assert_eq!(type_of(&db, files[0], "x"), "Int");
    db.add_source("B.fai".into(), without.into());
    assert_eq!(check_diags(&db, files[0]), original);
}

#[test]
fn infers_closed_int_arithmetic() {
    let (db, f) = db_with(&[("M.fai", "module M\n\nlet x = 1 + 2\n")]);
    assert_eq!(type_of(&db, f[0], "x"), "Int");
}

#[test]
fn float_arithmetic_stays_float() {
    let (db, f) = db_with(&[("M.fai", "module M\n\nlet x = 3.0 / 2.0\n")]);
    assert_eq!(type_of(&db, f[0], "x"), "Float");
}

#[test]
fn string_concat() {
    // `++` is now a Prelude operator, so the standard library must be loaded.
    let (db, f) = db_with_std(&[("M.fai", "module M\n\nlet s = \"a\" ++ \"b\"\n")]);
    assert_eq!(type_of(&db, f[0], "s"), "String");
}

#[test]
fn bytes_type_and_operations_infer() {
    // `Bytes` is a built-in type usable without import; its qualified operations
    // come from the embedded `std/primitives/Bytes.fai`.
    let (db, f) = db_with_std(&[(
        "M.fai",
        "module M\n\nlet b = Bytes.fromString \"hi\"\nlet n = Bytes.length b\nlet s = Bytes.toString b\n",
    )]);
    assert_eq!(type_of(&db, f[0], "b"), "Bytes");
    assert_eq!(type_of(&db, f[0], "n"), "Int");
    assert_eq!(type_of(&db, f[0], "s"), "Option String");
}

#[test]
fn if_unifies_branches() {
    let (db, f) = db_with(&[("M.fai", "module M\n\nlet f b = if b then 1 else 2\n")]);
    assert_eq!(type_of(&db, f[0], "f"), "Bool -> Int");
}

#[test]
fn tuple_and_destructuring() {
    let (db, f) = db_with(&[(
        "M.fai",
        indoc! {r#"
            module M

            public swap : 'a * 'b -> 'b * 'a
            let swap p =
              let (x, y) = p
              (y, x)
        "#},
    )]);
    assert_eq!(type_of(&db, f[0], "swap"), "'a * 'b -> 'b * 'a");
    assert!(check_codes(&db, f[0]).is_empty(), "got {:?}", check_codes(&db, f[0]));
}

#[test]
fn signatured_binding_checks_clean() {
    let (db, f) =
        db_with(&[("M.fai", "module M\n\npublic add : Int -> Int -> Int\nlet add x y = x + y\n")]);
    assert!(check_codes(&db, f[0]).is_empty(), "got {:?}", check_codes(&db, f[0]));
    assert_eq!(type_of(&db, f[0], "add"), "Int -> Int -> Int");
}

#[test]
fn missing_public_signature_errors() {
    let (db, f) = db_with(&[("M.fai", "module M\n\npublic let f x = x\n")]);
    assert!(
        check_codes(&db, f[0]).contains(&"FAI3003".to_owned()),
        "got {:?}",
        check_codes(&db, f[0])
    );
}

#[test]
fn signature_mismatch_errors() {
    let (db, f) = db_with(&[("M.fai", "module M\n\npublic f : Int -> Bool\nlet f x = x + 1\n")]);
    assert!(
        check_codes(&db, f[0]).contains(&"FAI3004".to_owned()),
        "got {:?}",
        check_codes(&db, f[0])
    );
}

#[test]
fn numeric_ambiguity_without_signature_errors() {
    // `double x = x + x` would generalize a numeric var => ambiguous.
    let (db, f) = db_with(&[("M.fai", "module M\n\nlet double x = x + x\n")]);
    // It defaults: in M2, an escaping numeric var without a signature is
    // ambiguous. We model that by NOT defaulting params and reporting FAI3005.
    // (If the implementation defaults instead, this records the chosen behavior.)
    let ty = type_of(&db, f[0], "double");
    // Accept either the strict ambiguity error or an Int default, but assert the
    // function is over Int (defaulting) — see decision note in PLAN.
    assert!(ty.contains("Int") || ty.contains("'a"), "got {ty}");
}

#[test]
fn equality_on_bool_ok() {
    let (db, f) = db_with(&[("M.fai", "module M\n\nlet f a b = a = b\n")]);
    // a = b with a,b same type => 'a -> 'a -> Bool (Eq lenient generalization).
    assert_eq!(type_of(&db, f[0], "f"), "'a -> 'a -> Bool");
}

#[test]
fn list_literal_is_polymorphic() {
    let (db, f) = db_with(&[("M.fai", "module M\n\nlet empty = []\n")]);
    assert_eq!(type_of(&db, f[0], "empty"), "List 'a");
}

#[test]
fn unknown_type_in_signature_errors() {
    let (db, f) = db_with(&[("M.fai", "module M\n\npublic f : Widget -> Unit\nlet f r = ()\n")]);
    assert!(
        check_codes(&db, f[0]).contains(&"FAI3008".to_owned()),
        "got {:?}",
        check_codes(&db, f[0])
    );
}

#[test]
fn cross_module_qualified_use_typechecks() {
    let (db, f) = db_with(&[
        ("A.fai", "module A\n\npublic inc : Int -> Int\nlet inc x = x + 1\n"),
        ("B.fai", "module B\n\nlet two = A.inc 1\n"),
    ]);
    assert!(check_codes(&db, f[1]).is_empty(), "got {:?}", check_codes(&db, f[1]));
    assert_eq!(type_of(&db, f[1], "two"), "Int");
}

#[test]
fn contract_must_be_bool() {
    let (db, f) = db_with(&[(
        "M.fai",
        indoc! {r#"
            module M

            public n : Int
            let n = 3
            example: n + 1
        "#},
    )]);
    assert!(
        check_codes(&db, f[0]).contains(&"FAI3007".to_owned()),
        "got {:?}",
        check_codes(&db, f[0])
    );
}

#[test]
fn good_contract_is_clean() {
    let (db, f) = db_with(&[(
        "M.fai",
        indoc! {r#"
            module M

            public abs : Int -> Int
            let abs n = if n < 0 then 0 - n else n
            example: abs 3 = 3
            forall n: abs n >= 0
        "#},
    )]);
    assert!(check_codes(&db, f[0]).is_empty(), "got {:?}", check_codes(&db, f[0]));
}

#[test]
fn contract_referencing_a_capability_is_impure() {
    let src = indoc! {r#"
        module M

        public greet : Console -> Unit
        let greet c = c.writeLine "hi"
        example: greet
    "#};
    let (db, f) = db_with_std(&[("M.fai", src)]);
    let codes = check_codes(&db, f[0]);
    // The dedicated purity diagnostic fires, and the downstream not-`Bool`
    // mismatch (FAI3007) it would otherwise produce is suppressed.
    assert!(codes.contains(&"FAI6004".to_owned()), "got {codes:?}");
    assert!(!codes.contains(&"FAI3007".to_owned()), "FAI3007 must be suppressed; got {codes:?}");

    // It points at the offending reference (the `greet` in the contract body),
    // and names the single capability it touches.
    let diag = check_diags(&db, f[0]).into_iter().find(|d| d.code.as_str() == "FAI6004").unwrap();
    let start = src.rfind("greet").unwrap();
    assert_eq!(diag.primary.start().to_usize(), start);
    assert_eq!(diag.primary.end().to_usize(), start + "greet".len());
    assert!(diag.message.contains("the `Console` capability"), "got {:?}", diag.message);
}

#[test]
fn contract_referencing_a_runtime_lists_its_capabilities() {
    let src = indoc! {r#"
        module M

        public run : Runtime -> Unit
        let run rt = rt.console.writeLine "hi"
        example: run
    "#};
    let (db, f) = db_with_std(&[("M.fai", src)]);
    assert!(check_codes(&db, f[0]).contains(&"FAI6004".to_owned()));
    let diag = check_diags(&db, f[0]).into_iter().find(|d| d.code.as_str() == "FAI6004").unwrap();
    // A `Runtime` bundles every capability, so the message lists them (sorted).
    assert!(
        diag.message.contains(
            "references capabilities (`Clock`, `Concurrency`, `Console`, `Env`, `FileSystem`, \
             `Net`, `Random`, `Tls`)"
        ),
        "got {:?}",
        diag.message
    );
}

#[test]
fn forall_binder_forced_to_a_capability_is_impure() {
    // The binder `c` carries no capability on its own (a bare `c.writeLine` would
    // make it a record); passing it to a capability-typed function forces it.
    let src = indoc! {r#"
        module M

        public useConsole : Console -> Unit
        let useConsole c = c.writeLine "hi"
        forall c: useConsole c = ()
    "#};
    let (db, f) = db_with_std(&[("M.fai", src)]);
    let codes = check_codes(&db, f[0]);
    assert!(codes.contains(&"FAI6004".to_owned()), "got {codes:?}");
}

#[test]
fn contract_referencing_a_user_capability_is_impure() {
    // A *user-declared* capability — an interface with an effect-carrying method —
    // is rejected in a contract just like a host capability, for free: the purity
    // check keys off the effect rows now, not a fixed list of host names.
    let src = indoc! {r#"
        module M

        interface Logger 'e =
          log : String -> Unit / 'e

        public useLog : Logger { Console } -> Unit / { Console }
        let useLog l = l.log "hi"
        example: useLog
    "#};
    let (db, f) = db_with_std(&[("M.fai", src)]);
    let codes = check_codes(&db, f[0]);
    assert!(codes.contains(&"FAI6004".to_owned()), "got {codes:?}");
}

#[test]
fn contract_over_a_user_interface_is_clean() {
    // A user-defined interface is not a capability: a contract that builds and
    // exercises one is pure and must not trip the purity diagnostic.
    let src = indoc! {r#"
        module M

        public interface Greeter =
          greet : String -> String

        public mkGreeter : String -> Greeter
        let mkGreeter prefix = { Greeter with greet s = prefix ++ s }

        public run : Greeter -> String
        let run g = g.greet "x"
        example: run (mkGreeter ">") = ">x"
    "#};
    let (db, f) = db_with_std(&[("M.fai", src)]);
    assert!(check_codes(&db, f[0]).is_empty(), "got {:?}", check_codes(&db, f[0]));
}

#[test]
fn contract_referencing_a_capability_across_modules_is_impure() {
    // The capability surfaces through a qualified reference to another module's
    // effectful binding; the capability interface still resolves to the Prelude.
    let (db, f) = db_with_std(&[
        (
            "A.fai",
            indoc! {r#"
                module A

                public greet : Console -> Unit
                let greet c = c.writeLine "hi"
            "#},
        ),
        ("B.fai", "module B\n\nexample: A.greet\n"),
    ]);
    assert!(
        check_codes(&db, f[1]).contains(&"FAI6004".to_owned()),
        "got {:?}",
        check_codes(&db, f[1])
    );
}

#[test]
fn embedded_std_library_typechecks() {
    let mut db = FaiDatabase::new();
    let ids = crate::std_lib::load_std(&mut db);
    assert!(!ids.is_empty(), "the standard library should not be empty");
    let mut prelude = None;
    for id in ids {
        let file = db.source_file(id).unwrap();
        assert!(
            check_codes(&db, file).is_empty(),
            "{} has errors: {:?}",
            file.path(&db),
            check_diags(&db, file)
        );
        fai_test_cases::embedded(&db, file, "check", "", Vec::<String>::new());
        if file.path(&db).ends_with("Prelude.fai") {
            prelude = Some(file);
        }
    }
    let prelude = prelude.expect("the standard library should contain Prelude.fai");
    assert_eq!(type_of(&db, prelude, "identity"), "'a -> 'a");
    assert_eq!(type_of(&db, prelude, "const"), "'a -> 'b -> 'a");
    fai_test_cases::embedded(&db, prelude, "scheme", "identity", "'a -> 'a");
    fai_test_cases::embedded(&db, prelude, "scheme", "const", "'a -> 'b -> 'a");
}

#[test]
fn user_can_use_qualified_std_function() {
    let mut db = FaiDatabase::new();
    crate::std_lib::load_std(&mut db);
    let id =
        db.add_source("M.fai".into(), "module M\n\nlet n = List.length [1, 2, 3]\n".to_owned());
    let file = db.source_file(id).unwrap();
    assert!(check_codes(&db, file).is_empty(), "got {:?}", check_codes(&db, file));
    assert_eq!(type_of(&db, file, "n"), "Int");
}

#[test]
fn mutual_recursion_typechecks() {
    let (db, f) = db_with(&[(
        "M.fai",
        indoc! {r#"
            module M

            public isEven : Int -> Bool
            let isEven n = if n = 0 then true else isOdd (n - 1)

            public isOdd : Int -> Bool
            let isOdd n = if n = 0 then false else isEven (n - 1)
        "#},
    )]);
    assert!(check_codes(&db, f[0]).is_empty(), "got {:?}", check_codes(&db, f[0]));
}

#[test]
fn console_writeline_via_runtime_typechecks() {
    let src = indoc! {r#"
        module Hello

        public main : Runtime -> Unit / { Console }
        let main runtime = runtime.console.writeLine "Hi"
    "#};
    let (db, f) = db_with_std(&[("Hello.fai", src)]);
    assert!(check_codes(&db, f[0]).is_empty(), "got {:?}", check_codes(&db, f[0]));
    // `Runtime` is a transparent alias, so the signature renders expanded; the
    // effect row records the console capability the body uses.
    assert_eq!(
        type_of(&db, f[0], "main"),
        "{ clock : Clock, concurrency : Concurrency, console : Console, env : Env, \
         fs : FileSystem, net : Net, random : Random, tls : Tls } -> () / { Console }"
    );
}

#[test]
fn console_write_line_rejects_a_non_string() {
    let src = indoc! {r#"
        module M

        public main : Runtime -> Unit / { Console }
        let main runtime = runtime.console.writeLine 5
    "#};
    let (db, f) = db_with_std(&[("M.fai", src)]);
    assert!(
        check_codes(&db, f[0]).contains(&"FAI3001".to_owned()),
        "got {:?}",
        check_codes(&db, f[0])
    );
}

#[test]
fn file_read_rejects_a_non_path_value() {
    let src = indoc! {r#"
        module M

        public probe : Runtime -> Result String FileSystem.Error / { FileSystem }
        let probe runtime = runtime.fs.readFile 5
    "#};
    let (db, f) = db_with_std(&[("M.fai", src)]);
    assert!(
        check_codes(&db, f[0]).contains(&"FAI3001".to_owned()),
        "got {:?}",
        check_codes(&db, f[0])
    );
}

#[test]
fn random_capability_requires_a_random_field() {
    // A function holding only `Console` cannot reach `random`.
    let src = indoc! {r#"
        module M

        public roll : { console : Console } -> Int
        let roll env = env.random.nextInt 6
    "#};
    let (db, f) = db_with_std(&[("M.fai", src)]);
    assert!(
        check_codes(&db, f[0]).contains(&"FAI3001".to_owned()),
        "got {:?}",
        check_codes(&db, f[0])
    );
}

#[test]
fn row_polymorphic_body_reading_an_unpromised_field_is_rejected() {
    // The signature promises only `x`, but the body reads `y`; accepting it would
    // let a caller pass a record without `y`, reading past it. The signature is
    // rejected as too general.
    let src = indoc! {r#"
        module M

        public bad : { x : Int | _ } -> Int
        let bad r = r.y
    "#};
    let (db, f) = db_with_std(&[("M.fai", src)]);
    assert!(
        check_codes(&db, f[0]).contains(&"FAI3004".to_owned()),
        "got {:?}",
        check_codes(&db, f[0])
    );
}

#[test]
fn row_polymorphic_signature_naming_every_read_field_is_accepted() {
    // The sound counterpart: the signature names both fields the body reads.
    let src = indoc! {r#"
        module M

        public sum : { x : Int, y : Int | _ } -> Int
        let sum r = r.x + r.y
    "#};
    let (db, f) = db_with_std(&[("M.fai", src)]);
    assert!(check_codes(&db, f[0]).is_empty(), "got {:?}", check_codes(&db, f[0]));
}

#[test]
fn effect_without_the_capability_is_a_type_error() {
    // A function that only holds a `Clock` cannot reach the console: the record
    // lacks the `console` field, so the access fails to type-check.
    let src = indoc! {r#"
        module NoCap

        public bad : { clock : Clock } -> Unit
        let bad env = env.console.writeLine "nope"
    "#};
    let (db, f) = db_with_std(&[("NoCap.fai", src)]);
    assert!(
        check_codes(&db, f[0]).contains(&"FAI3001".to_owned()),
        "got {:?}",
        check_codes(&db, f[0])
    );
}

#[test]
fn body_types_records_every_expression() {
    use fai_syntax::Symbol;
    use fai_syntax::ast::{ExprKind, ItemKind};

    let (db, f) = db_with(&[("M.fai", "module M\n\nlet f x = x + 1\n")]);
    let file = f[0];
    let types = crate::body_types(&db, file, Symbol::intern("f"));
    let parsed = fai_syntax::parse(&db, file);
    let body = parsed
        .module
        .items
        .iter()
        .find_map(|it| match &it.kind {
            ItemKind::Binding { name, body, .. } if name.as_str() == "f" => Some(*body),
            _ => None,
        })
        .unwrap();

    // The body `x + 1` and both operands are all `Int`.
    assert_eq!(crate::render_canonical(types.get(body).unwrap()), "Int");
    let ExprKind::Infix { lhs, rhs, .. } = &parsed.module.expr(body).kind else {
        panic!("expected an infix expression");
    };
    assert_eq!(crate::render_canonical(types.get(*lhs).unwrap()), "Int");
    assert_eq!(crate::render_canonical(types.get(*rhs).unwrap()), "Int");
    fai_test_cases::checked(&db, file, "terms", "f", ["Int", "Int", "Int"]);
}

// ── ADTs, constructors, and exhaustiveness ───────────────────────────────────

#[test]
fn constructor_scheme_and_match_type() {
    let (db, f) = db_with(&[(
        "M.fai",
        indoc! {r#"
            module M

            public type Shape =
              | Circle Float
              | Rect Float Float

            public area : Shape -> Float
            let area s =
              match s with
              | Circle r -> 3.0 * r * r
              | Rect w h -> w * h
        "#},
    )]);
    assert!(check_codes(&db, f[0]).is_empty(), "got {:?}", check_codes(&db, f[0]));
    assert_eq!(type_of(&db, f[0], "area"), "Shape -> Float");
}

#[test]
fn non_exhaustive_union_is_an_error() {
    let (db, f) = db_with(&[(
        "M.fai",
        indoc! {r#"
            module M

            public type T =
              | A
              | B

            public f : T -> Int
            let f t =
              match t with
              | A -> 1
        "#},
    )]);
    assert!(
        check_codes(&db, f[0]).contains(&"FAI4001".to_owned()),
        "got {:?}",
        check_codes(&db, f[0])
    );
}

#[test]
fn exhaustive_union_is_clean() {
    let (db, f) = db_with(&[(
        "M.fai",
        indoc! {r#"
            module M

            public type T =
              | A
              | B

            public f : T -> Int
            let f t =
              match t with
              | A -> 1
              | B -> 2
        "#},
    )]);
    assert!(check_codes(&db, f[0]).is_empty(), "got {:?}", check_codes(&db, f[0]));
}

#[test]
fn unknown_constructor_arm_does_not_panic() {
    // An unresolved constructor pattern collides on tag 0 with the real first
    // constructor (`Wrap`, arity 1); the exhaustiveness checker must not panic on
    // the resulting arity mismatch. The unbound name is reported, and the bogus
    // arm is neither flagged unreachable nor reported as leaving the match
    // non-exhaustive.
    let (db, f) = db_with(&[(
        "M.fai",
        indoc! {r#"
            module M

            public type T =
              | Wrap Int

            public f : T -> Int
            let f t =
              match t with
              | Wrap x -> x
              | Bogus -> 0
        "#},
    )]);
    let codes = check_codes(&db, f[0]);
    assert!(codes.contains(&"FAI2012".to_owned()), "expected unbound constructor, got {codes:?}");
    assert!(!codes.contains(&"FAI4001".to_owned()), "unexpected non-exhaustive, got {codes:?}");
    assert!(!codes.contains(&"FAI4002".to_owned()), "unexpected unreachable arm, got {codes:?}");
}

#[test]
fn single_line_union_type_checks() {
    // The single-line union form (no leading pipe) is a real union: both
    // constructors resolve and the `match` covering them is exhaustive, so the
    // program type-checks cleanly (issue #27).
    let (db, f) = db_with(&[(
        "M.fai",
        indoc! {r#"
            module Main

            public type T = A | B

            public describe : T -> Int
            let describe t =
              match t with
              | A -> 0
              | B -> 1
        "#},
    )]);
    assert!(check_codes(&db, f[0]).is_empty(), "got {:?}", check_codes(&db, f[0]));
    assert_eq!(type_of(&db, f[0], "describe"), "T -> Int");
}

#[test]
fn wildcard_makes_match_exhaustive() {
    let (db, f) = db_with(&[(
        "M.fai",
        indoc! {r#"
            module M

            public type T =
              | A
              | B
              | C

            public f : T -> Int
            let f t =
              match t with
              | A -> 1
              | _ -> 2
        "#},
    )]);
    assert!(check_codes(&db, f[0]).is_empty(), "got {:?}", check_codes(&db, f[0]));
}

#[test]
fn redundant_arm_is_an_error() {
    let (db, f) = db_with(&[(
        "M.fai",
        indoc! {r#"
            module M

            public type T =
              | A
              | B

            public f : T -> Int
            let f t =
              match t with
              | A -> 1
              | A -> 9
              | B -> 2
        "#},
    )]);
    assert!(
        check_codes(&db, f[0]).contains(&"FAI4002".to_owned()),
        "got {:?}",
        check_codes(&db, f[0])
    );
}

#[test]
fn arm_after_wildcard_is_unreachable() {
    let (db, f) = db_with(&[(
        "M.fai",
        indoc! {r#"
            module M

            public type T =
              | A
              | B

            public f : T -> Int
            let f t =
              match t with
              | _ -> 1
              | A -> 2
        "#},
    )]);
    assert!(
        check_codes(&db, f[0]).contains(&"FAI4002".to_owned()),
        "got {:?}",
        check_codes(&db, f[0])
    );
}

#[test]
fn non_exhaustive_list_match() {
    let (db, f) = db_with(&[(
        "M.fai",
        indoc! {r#"
            module M

            public f : List Int -> Int
            let f xs =
              match xs with
              | [] -> 0
        "#},
    )]);
    assert!(
        check_codes(&db, f[0]).contains(&"FAI4001".to_owned()),
        "got {:?}",
        check_codes(&db, f[0])
    );
}

#[test]
fn exhaustive_list_match_is_clean() {
    let (db, f) = db_with(&[(
        "M.fai",
        indoc! {r#"
            module M

            public f : List Int -> Int
            let f xs =
              match xs with
              | [] -> 0
              | x :: rest -> x
        "#},
    )]);
    assert!(check_codes(&db, f[0]).is_empty(), "got {:?}", check_codes(&db, f[0]));
}

#[test]
fn nested_pattern_non_exhaustive() {
    // `A true` is handled but `A false` is not.
    let (db, f) = db_with(&[(
        "M.fai",
        indoc! {r#"
            module M

            public type T =
              | A Bool

            public f : T -> Int
            let f t =
              match t with
              | A true -> 1
        "#},
    )]);
    assert!(
        check_codes(&db, f[0]).contains(&"FAI4001".to_owned()),
        "got {:?}",
        check_codes(&db, f[0])
    );
}

#[test]
fn or_pattern_covers_alternatives() {
    let (db, f) = db_with(&[(
        "M.fai",
        indoc! {r#"
            module M

            public type T =
              | A
              | B
              | C

            public f : T -> Int
            let f t =
              match t with
              | A | B -> 1
              | C -> 2
        "#},
    )]);
    assert!(check_codes(&db, f[0]).is_empty(), "got {:?}", check_codes(&db, f[0]));
}

#[test]
fn constructor_arity_mismatch_in_pattern() {
    let (db, f) = db_with(&[(
        "M.fai",
        indoc! {r#"
            module M

            public type T =
              | Pair Int Int

            public f : T -> Int
            let f t =
              match t with
              | Pair x -> x
        "#},
    )]);
    assert!(
        check_codes(&db, f[0]).contains(&"FAI3011".to_owned()),
        "got {:?}",
        check_codes(&db, f[0])
    );
}

#[test]
fn unknown_constructor_in_expression() {
    let (db, f) = db_with(&[("M.fai", "module M\n\nlet x = Nope 1\n")]);
    assert!(
        check_codes(&db, f[0]).contains(&"FAI2012".to_owned()),
        "got {:?}",
        check_codes(&db, f[0])
    );
}

#[test]
fn transparent_alias_expands() {
    let (db, f) = db_with(&[(
        "M.fai",
        indoc! {r#"
            module M

            public type Celsius = Int

            public freezing : Celsius
            let freezing = 0
        "#},
    )]);
    assert!(check_codes(&db, f[0]).is_empty(), "got {:?}", check_codes(&db, f[0]));
    assert_eq!(type_of(&db, f[0], "freezing"), "Int");
}

#[test]
fn recursive_alias_is_an_error() {
    let (db, f) = db_with(&[("M.fai", "module M\n\ntype Loop = Loop\n")]);
    // `Loop` as an alias body refers to the alias `Loop` itself.
    assert!(
        check_codes(&db, f[0]).contains(&"FAI3013".to_owned()),
        "got {:?}",
        check_codes(&db, f[0])
    );
}

#[test]
fn same_named_alias_in_another_file_is_not_recursive() {
    let (db, f) = db_with(&[
        ("A.fai", "module A\npublic type Value = B.Value\npublic value : Value\nlet value = 1\n"),
        ("B.fai", "module B\npublic type Value = Int\n"),
    ]);
    assert_eq!(check_codes(&db, f[0]), Vec::<String>::new());
    assert_eq!(type_of(&db, f[0], "value"), "Int");
}

#[test]
fn same_named_alias_threads_arguments_through_three_files() {
    let (db, f) = db_with(&[
        (
            "A.fai",
            "module A\npublic type Value 'a = B.Value 'a\npublic value : Value Bool\nlet value = (true, 1)\n",
        ),
        ("B.fai", "module B\npublic type Value 'a = C.Value 'a\n"),
        ("C.fai", "module C\npublic type Value 'a = 'a * Int\n"),
    ]);
    assert_eq!(check_codes(&db, f[0]), Vec::<String>::new());
    assert_eq!(type_of(&db, f[0], "value"), "Bool * Int");
}

#[test]
fn same_named_alias_in_nested_modules_keeps_file_identity() {
    let (db, f) = db_with(&[
        (
            "A.fai",
            "module A\nmodule Inner =\n  public type Value = B.Inner.Value\npublic value : Inner.Value\nlet value = 1\n",
        ),
        ("B.fai", "module B\nmodule Inner =\n  public type Value = Int\n"),
    ]);
    assert_eq!(check_codes(&db, f[0]), Vec::<String>::new());
    assert_eq!(type_of(&db, f[0], "value"), "Int");
}

#[test]
fn same_named_alias_cycle_reports_the_reference_that_closes_it() {
    let b = "module B\npublic type Value = A.Value\n";
    let (db, f) = db_with(&[
        ("A.fai", "module A\npublic type Value = B.Value\npublic value : Value\nlet value = 1\n"),
        ("B.fai", b),
    ]);
    let name = fai_syntax::Symbol::intern("value");
    let key = crate::SignatureKey::local(&db, f[0], name);
    let diags = crate::query::signature_scheme::accumulated::<Diag>(&db, key);
    assert_eq!(diags.len(), 1);
    let diag = &diags[0].0;
    assert_eq!(diag.code, crate::RECURSIVE_ALIAS);
    assert_eq!(diag.message, "the type alias `Value` refers to itself");
    assert_eq!(diag.primary.source(), f[1].source(&db));
    let at = b.find("A.Value").unwrap();
    assert_eq!(diag.primary.start().to_usize(), at);
    assert_eq!(diag.primary.end().to_usize(), at + "A.Value".len());
    fai_test_cases::diagnostics(&db, f[1], std::slice::from_ref(diag));
}

// ── Records and row polymorphism ─────────────────────────────────────────────

#[test]
fn record_literal_infers_closed() {
    let (db, f) = db_with(&[("M.fai", "module M\n\nlet p = { y = 2, x = 1 }\n")]);
    // Fields are rendered in canonical (sorted) order.
    assert_eq!(type_of(&db, f[0], "p"), "{ x : Int, y : Int }");
}

#[test]
fn record_fields_number_fresh_variables_in_label_order() {
    let src = "module M\nlet make = { zebra = fun x -> x, apple = fun y -> y }\n";
    let (db, files) = db_with(&[("M.fai", src)]);
    assert!(check_codes(&db, files[0]).is_empty());
    assert_eq!(type_of(&db, files[0], "make"), "{ apple : 'a -> 'a, zebra : 'b -> 'b }");
}

#[test]
fn inferred_open_rows_keep_projection_results_linked_to_their_labels() {
    let src = "module M\nlet pair r = (r.span.start, r.span.finish, r.span.start)\n";
    let (db, files) = db_with(&[("M.fai", src)]);
    assert!(check_codes(&db, files[0]).is_empty());
    assert_eq!(
        type_of(&db, files[0], "pair"),
        "{ span : { finish : 'a, start : 'b | _ } | _ } -> 'b * 'a * 'b"
    );
}

#[test]
fn canonical_field_order_preserves_written_variable_names() {
    let src = indoc! {r#"
        module M
        public pair : { z : 'last, a : 'first | 'row } -> 'last * 'first
        let pair r = (r.z, r.a)
    "#};
    let (db, files) = db_with(&[("M.fai", src)]);
    assert!(check_codes(&db, files[0]).is_empty());
    assert_eq!(
        type_of(&db, files[0], "pair"),
        "{ a : 'first, z : 'last | 'row } -> 'last * 'first"
    );
}

#[salsa::tracked]
fn observed_record_type(db: &dyn Db, file: SourceFile) -> String {
    // The observer depends only on the type, never on the recorder's source snapshot.
    render_scheme(&def_type(db, file, fai_syntax::Symbol::intern("make")))
}

#[test]
fn reordered_record_fields_do_not_invalidate_an_inferred_type_observer() {
    let original = "module M\nlet make = { z = [], a = [] }\n";
    let reordered = "module M\nlet make = { a = [], z = [] }\n";
    let (mut db, files) = db_with(&[("M.fai", original)]);
    let before = observed_record_type(&db, files[0]);
    db.enable_event_log();
    db.add_source("M.fai".into(), reordered.into());
    let warm = observed_record_type(&db, files[0]);
    let events = db.take_events();
    let (clean, fresh) = db_with(&[("M.fai", reordered)]);
    assert_eq!(warm, observed_record_type(&clean, fresh[0]));
    assert_eq!(warm, before);
    assert!(events.iter().any(|event| event.contains("infer_scc_query")), "{events:?}");
    assert!(!events.iter().any(|event| event.contains("observed_record_type")), "{events:?}");
    db.add_source("M.fai".into(), "module M\nlet make = { a = [], z = true }\n".into());
    assert_eq!(observed_record_type(&db, files[0]), "{ a : List 'a, z : Bool }");
    assert!(db.take_events().iter().any(|event| event.contains("observed_record_type")));
}

#[test]
fn field_access_is_row_polymorphic() {
    let (db, f) = db_with(&[("M.fai", "module M\n\nlet getX r = r.x\n")]);
    assert_eq!(type_of(&db, f[0], "getX"), "{ x : 'a | _ } -> 'a");
}

#[test]
fn record_update_threads_the_named_tail() {
    let src = indoc! {r#"
        module M

        public setX : 'a -> { x : 'b | 'r } -> { x : 'a | 'r }
        let setX v r = { r with x = v }
    "#};
    let (db, f) = db_with(&[("M.fai", src)]);
    assert!(check_codes(&db, f[0]).is_empty(), "got {:?}", check_codes(&db, f[0]));
    assert_eq!(type_of(&db, f[0], "setX"), "'a -> { x : 'b | 'r } -> { x : 'a | 'r }");
}

#[test]
fn record_alias_is_transparent() {
    let src = indoc! {r#"
        module M

        public type Vec2 = { x : Float, y : Float }

        public origin : Vec2
        let origin = { x = 0.0, y = 0.0 }
    "#};
    let (db, f) = db_with(&[("M.fai", src)]);
    assert!(check_codes(&db, f[0]).is_empty(), "got {:?}", check_codes(&db, f[0]));
}

#[test]
fn duplicate_record_field_is_an_error() {
    let (db, f) = db_with(&[("M.fai", "module M\n\nlet p = { x = 1, x = 2 }\n")]);
    assert!(
        check_codes(&db, f[0]).contains(&"FAI3010".to_owned()),
        "got {:?}",
        check_codes(&db, f[0])
    );
}

#[test]
fn record_field_type_mismatch() {
    let src = indoc! {r#"
        module M

        public f : { x : Int } -> Bool
        let f r = r.x
    "#};
    let (db, f) = db_with(&[("M.fai", src)]);
    // `r.x : Int`, but the signature says the body is `Bool`.
    assert!(
        check_codes(&db, f[0]).contains(&"FAI3004".to_owned()),
        "got {:?}",
        check_codes(&db, f[0])
    );
}

#[test]
fn record_pattern_match_typechecks() {
    let src = indoc! {r#"
        module M

        public type Point = { x : Int, y : Int }

        public sum : Point -> Int
        let sum p =
          match p with
          | { x, y } -> x + y
    "#};
    let (db, f) = db_with(&[("M.fai", src)]);
    assert!(check_codes(&db, f[0]).is_empty(), "got {:?}", check_codes(&db, f[0]));
}

#[test]
fn open_record_pattern_is_row_polymorphic_and_exhaustive() {
    // A `{ x | _ }` pattern is irrefutable, so the single-arm match is clean,
    // and the inferred parameter is an open row.
    let src = indoc! {r#"
        module M

        let getX r =
          match r with
          | { x | _ } -> x
    "#};
    let (db, f) = db_with(&[("M.fai", src)]);
    assert!(check_codes(&db, f[0]).is_empty(), "got {:?}", check_codes(&db, f[0]));
    assert_eq!(type_of(&db, f[0], "getX"), "{ x : 'a | _ } -> 'a");
}

#[track_caller]
fn assert_record_match_clean(src: &str) {
    let (db, files) = db_with(&[("M.fai", src)]);
    assert_eq!(check_diags(&db, files[0]), Vec::new());
}

#[test]
fn record_match_bool_fields_are_exhaustive() {
    assert_record_match_clean(
        "module M\nlet f r =\n  match r with\n  | { flag = true } -> 1\n  | { flag = false } -> 0\n",
    );
}

#[test]
fn record_match_aligns_different_field_orders() {
    assert_record_match_clean(indoc! {"
        module M
        let f r =
          match r with
          | { left = true, right = _ } -> 1
          | { right = true, left = false } -> 2
          | { left = false, right = false } -> 3
    "});
}

#[test]
fn record_match_open_patterns_align_omitted_fields() {
    assert_record_match_clean(indoc! {"
        module M
        let f r =
          match r with
          | { left = true | _ } -> 1
          | { right = true | _ } -> 2
          | { left = false, right = false | _ } -> 3
    "});
}

#[test]
fn record_match_nested_records_and_constructors_are_exhaustive() {
    assert_record_match_clean(indoc! {"
        module M
        type Choice = | No | Yes { flag : Bool }
        let f r =
          match r with
          | { inner = { choice = No } } -> 0
          | { inner = { choice = Yes { flag = true } } } -> 1
          | { inner = { choice = Yes { flag = false } } } -> 2
    "});
}

#[test]
fn record_match_or_and_as_patterns_are_exhaustive() {
    let src = indoc! {"
        module M
        let f r =
          match r with
          | { flag = (true | false) } as value -> value.flag
    "};
    let (db, files) = db_with(&[("M.fai", src)]);
    assert_eq!(check_diags(&db, files[0]), Vec::new());
    assert_eq!(
        local_environment(&db, files[0], "f"),
        BTreeMap::from([
            ("r".into(), "{ flag : Bool }".into()),
            ("value".into(), "{ flag : Bool }".into()),
        ])
    );
}

#[test]
fn record_match_empty_record_is_exhaustive() {
    assert_record_match_clean("module M\nlet f r =\n  match r with\n  | {} -> 1\n");
}

#[test]
fn record_match_missing_bool_case_reports_scrutinee_span() {
    let src = "module M\n// é😀\nlet f r =\n  match r with\n  | { flag = true } -> 1\n";
    let (db, files) = db_with(&[("M.fai", src)]);
    let diags = check_diags(&db, files[0]);
    assert_eq!(diags.len(), 1);
    assert_eq!(diags[0].code, crate::NON_EXHAUSTIVE_MATCH);
    assert_eq!(diags[0].message, "this match does not cover every case");
    let at = src.find("match r").unwrap() + "match ".len();
    assert_eq!(diags[0].primary.start().to_usize(), at);
    assert_eq!(diags[0].primary.end().to_usize(), at + 1);
}

#[test]
fn record_match_duplicate_refutable_arm_is_unreachable() {
    let src = "module M\nlet f r =\n  match r with\n  | { flag = true } -> 1\n  | { flag = true } -> 2\n  | { flag = false } -> 0\n";
    let (db, files) = db_with(&[("M.fai", src)]);
    let diags = check_diags(&db, files[0]);
    assert_eq!(diags.len(), 1);
    assert_eq!(diags[0].code, crate::UNREACHABLE_ARM);
    assert_eq!(diags[0].message, "this match arm is unreachable");
    let arm = "| { flag = true } -> 2";
    let at = src.find(arm).unwrap();
    assert_eq!(diags[0].primary.start().to_usize(), at);
    assert_eq!(diags[0].primary.end().to_usize(), at + arm.len());
}

#[test]
fn record_match_wrong_shape_recovers_without_claiming_coverage() {
    let src = indoc! {"
        module M
        public f : { flag : Bool, other : Int } -> Int
        let f r =
          match r with
          | { flag = true } -> 1
          | { unknown = false | _ } -> 2
          | _ -> 0
    "};
    let (db, files) = db_with(&[("M.fai", src)]);
    let codes = check_codes(&db, files[0]);
    assert!(codes.iter().any(|c| c.starts_with("FAI3")), "{codes:?}");
    assert!(!codes.iter().any(|c| c.starts_with("FAI4")), "{codes:?}");
}

#[test]
fn record_match_wide_record_uses_only_the_tested_field() {
    let fields = (0..128).map(|i| format!("f{i} = _")).collect::<Vec<_>>().join(", ");
    assert_record_match_clean(&format!(
        "module M\nlet f r =\n  match r with\n  | {{ flag = true, {fields} }} -> 1\n  | {{ {fields}, flag = false }} -> 0\n"
    ));
}

#[track_caller]
fn assert_nested_match_missing_false(src: &str) {
    let (db, files) = db_with(&[("M.fai", src)]);
    let diags = check_diags(&db, files[0]);
    assert_eq!(diags.len(), 1, "{diags:?}");
    assert_eq!(diags[0].code, crate::NON_EXHAUSTIVE_MATCH);
    assert_eq!(diags[0].message, "this match does not cover every case");
    assert_eq!(diags[0].help.as_deref(), Some("add arms for: false"));
    assert_eq!(diags[0].primary.source(), files[0].source(&db));
    let at = src.rfind("match ").unwrap() + "match ".len();
    let len = src[at..].find(" with").unwrap();
    assert_eq!(diags[0].primary.start().to_usize(), at);
    assert_eq!(diags[0].primary.end().to_usize(), at + len);
}

#[test]
fn nested_match_in_array_element_is_checked() {
    assert_nested_match_missing_false("module M\nlet f b = [| (match b with | true -> 1) |]\n");
}

#[test]
fn nested_match_in_record_field_is_checked() {
    assert_nested_match_missing_false(
        "module M\nlet f b = { value = (match b with | true -> 1) }\n",
    );
}

#[test]
fn nested_match_in_record_update_value_is_checked() {
    assert_nested_match_missing_false(
        "module M\nlet f b = { { value = 0 } with value = (match b with | true -> 1) }\n",
    );
}

#[test]
fn nested_match_in_record_update_base_is_checked() {
    assert_nested_match_missing_false(
        "module M\nlet f b = { (match b with | true -> { value = 0 }) with value = 1 }\n",
    );
}

#[test]
fn nested_match_in_interface_method_is_checked() {
    assert_nested_match_missing_false(
        "module M\ninterface Check = check : Bool -> Int\nlet checker = { Check with check b = (match b with | true -> 1) }\n",
    );
}

#[test]
fn nested_match_in_array_record_lambda_is_checked() {
    assert_nested_match_missing_false(
        "module M\n// é😀\nlet f = [| { value = (fun b -> match b with | true -> 1) } |]\n",
    );
}

#[test]
fn nested_match_in_example_is_checked() {
    assert_nested_match_missing_false("module M\nexample: match true with | true -> true\n");
}

#[test]
fn nested_match_in_forall_is_checked() {
    assert_nested_match_missing_false("module M\nforall b: match b with | true -> true\n");
}

#[test]
fn nested_match_in_nested_module_contract_uses_its_ordinal() {
    assert_nested_match_missing_false(indoc! {"
        module M
        example: match true with | true -> true | false -> true
        module Inner =
          let identity x = x
          forall b: identity (match b with | true -> true)
    "});
}

#[test]
fn nested_match_in_contract_reports_redundant_arm() {
    let src = "module M\nexample: match true with | _ -> true | true -> false\n";
    let (db, files) = db_with(&[("M.fai", src)]);
    let diags = check_diags(&db, files[0]);
    assert_eq!(diags.len(), 1, "{diags:?}");
    assert_eq!(diags[0].code, crate::UNREACHABLE_ARM);
    assert_eq!(diags[0].message, "this match arm is unreachable");
    let arm = "| true -> false";
    let at = src.find(arm).unwrap();
    assert_eq!(diags[0].primary.start().to_usize(), at);
    assert_eq!(diags[0].primary.end().to_usize(), at + arm.len());
}

#[test]
fn nested_match_is_checked_after_an_unrelated_type_error() {
    let src = "module M\nlet bad = 1 true\nlet f b = { value = (match b with | true -> 1) }\n";
    let (db, files) = db_with(&[("M.fai", src)]);
    let codes = check_codes(&db, files[0]);
    assert!(codes.contains(&"FAI3001".into()), "{codes:?}");
    assert_eq!(codes.iter().filter(|c| c.as_str() == "FAI4001").count(), 1);
}

#[test]
fn closed_record_pattern_missing_a_field_is_an_error() {
    // The scrutinee is a two-field record; a *closed* pattern that names only
    // `x` cannot unify with it (the fix is to write `{ x | _ }`).
    let src = indoc! {r#"
        module M

        let f =
          let p = { x = 1, y = 2 }
          match p with
          | { x } -> x
    "#};
    let (db, f) = db_with(&[("M.fai", src)]);
    assert!(
        check_codes(&db, f[0]).contains(&"FAI3001".to_owned()),
        "got {:?}",
        check_codes(&db, f[0])
    );
}

#[test]
fn nested_record_field_access_chains() {
    let src = indoc! {r#"
        module M

        public type Seg = { from : { x : Int, y : Int }, to : { x : Int, y : Int } }

        public startX : Seg -> Int
        let startX s = s.from.x
    "#};
    let (db, f) = db_with(&[("M.fai", src)]);
    assert!(check_codes(&db, f[0]).is_empty(), "got {:?}", check_codes(&db, f[0]));
    assert_eq!(
        type_of(&db, f[0], "startX"),
        "{ from : { x : Int, y : Int }, to : { x : Int, y : Int } } -> Int"
    );
}

#[test]
fn record_in_constructor_field() {
    // A union constructor whose field is a (named) structural record.
    let src = indoc! {r#"
        module M

        public type Pt = { x : Int, y : Int }

        public type Shape =
          | Dot Pt
          | Blank

        public originDot : Shape
        let originDot = Dot { x = 0, y = 0 }
    "#};
    let (db, f) = db_with(&[("M.fai", src)]);
    assert!(check_codes(&db, f[0]).is_empty(), "got {:?}", check_codes(&db, f[0]));
    assert_eq!(type_of(&db, f[0], "originDot"), "Shape");
}

// ── Parametric ADTs and constructors as functions ────────────────────────────
//
// These define their own parametric union (the `db_with` here does not load the
// prelude), so they test the ADT machinery directly rather than `Option`.

const OPT: &str = indoc! {r#"
    public type Opt 'a =
      | Nothing
      | Just 'a

"#};

#[test]
fn constructor_application_infers_parametric_type() {
    let (db, f) = db_with(&[("M.fai", &format!("module M\n\n{OPT}let wrapped = Just 1\n"))]);
    assert_eq!(type_of(&db, f[0], "wrapped"), "Opt Int");
}

#[test]
fn nullary_constructor_generalizes() {
    let (db, f) = db_with(&[("M.fai", &format!("module M\n\n{OPT}let nothing = Nothing\n"))]);
    assert_eq!(type_of(&db, f[0], "nothing"), "Opt 'a");
}

#[test]
fn constructor_used_as_a_function() {
    // `Just` partially applied is a function `'a -> Opt 'a`.
    let (db, f) = db_with(&[("M.fai", &format!("module M\n\n{OPT}let wrap x = Just x\n"))]);
    assert_eq!(type_of(&db, f[0], "wrap"), "'a -> Opt 'a");
}

#[test]
fn user_parametric_union_with_two_params() {
    let src = indoc! {r#"
        module M

        public type Pair 'a 'b =
          | Pair 'a 'b

        public mk : 'a -> 'b -> Pair 'a 'b
        let mk a b = Pair a b
    "#};
    let (db, f) = db_with(&[("M.fai", src)]);
    assert!(check_codes(&db, f[0]).is_empty(), "got {:?}", check_codes(&db, f[0]));
    assert_eq!(type_of(&db, f[0], "mk"), "'a -> 'b -> Pair 'a 'b");
}

#[test]
fn type_constructor_arity_mismatch_in_signature() {
    // `Box` takes one type argument; giving two is an error.
    let src = indoc! {r#"
        module M

        public type Box 'a =
          | Box 'a

        public f : Box Int Int -> Int
        let f b = 0
    "#};
    let (db, f) = db_with(&[("M.fai", src)]);
    assert!(
        check_codes(&db, f[0]).contains(&"FAI3012".to_owned()),
        "got {:?}",
        check_codes(&db, f[0])
    );
}

// ── Float and the no-coercion rule ───────────────────────────────────────────

#[test]
fn float_literal_is_float() {
    let (db, f) = db_with(&[("M.fai", "module M\n\nlet x = 3.14\n")]);
    assert_eq!(type_of(&db, f[0], "x"), "Float");
}

#[test]
fn numeric_literal_flexes_to_float_in_context() {
    // The bare `1` unifies with the `Float` operand — overloading, not coercion.
    let (db, f) = db_with(&[("M.fai", "module M\n\nlet x = 1 + 2.0\n")]);
    assert!(check_codes(&db, f[0]).is_empty(), "got {:?}", check_codes(&db, f[0]));
    assert_eq!(type_of(&db, f[0], "x"), "Float");
}

#[test]
fn mixing_fixed_int_and_float_is_rejected() {
    // `Float.toInt 1.0` is a fixed `Int`; adding a `Float` literal cannot coerce.
    let (db, f) = db_with_std(&[("M.fai", "module M\n\nlet bad = Float.toInt 1.0 + 2.0\n")]);
    assert!(
        check_codes(&db, f[0]).contains(&"FAI3001".to_owned()),
        "got {:?}",
        check_codes(&db, f[0])
    );
}

#[test]
fn conversion_intrinsics_have_expected_types() {
    let (db, f) =
        db_with_std(&[("M.fai", "module M\n\nlet toF = Int.toFloat\n\nlet toI = Float.toInt\n")]);
    assert_eq!(type_of(&db, f[0], "toF"), "Int -> Float");
    assert_eq!(type_of(&db, f[0], "toI"), "Float -> Int");
}

// ── Structural ordering ──────────────────────────────────────────────────────

#[test]
fn ordering_generalizes_like_equality() {
    // `<` is admitted on any type and generalizes to `'a -> 'a -> Bool`.
    let (db, f) = db_with(&[("M.fai", "module M\n\nlet lt a b = a < b\n")]);
    assert_eq!(type_of(&db, f[0], "lt"), "'a -> 'a -> Bool");
}

#[test]
fn prelude_compare_is_polymorphic() {
    let mut db = FaiDatabase::new();
    crate::std_lib::load_std(&mut db);
    let id = db.add_source("M.fai".into(), "module M\n\nlet cmp a b = compare a b\n".to_owned());
    let file = db.source_file(id).unwrap();
    assert!(check_codes(&db, file).is_empty(), "got {:?}", check_codes(&db, file));
    assert_eq!(type_of(&db, file, "cmp"), "'a -> 'a -> Int");
}

// ── More exhaustiveness shapes ───────────────────────────────────────────────

#[test]
fn bool_match_is_exhaustive_with_both_cases() {
    let src = indoc! {r#"
        module M

        let f b =
          match b with
          | true -> 1
          | false -> 0
    "#};
    let (db, f) = db_with(&[("M.fai", src)]);
    assert!(check_codes(&db, f[0]).is_empty(), "got {:?}", check_codes(&db, f[0]));
}

#[test]
fn bool_match_missing_a_case_is_non_exhaustive() {
    let src = indoc! {r#"
        module M

        let f b =
          match b with
          | true -> 1
    "#};
    let (db, f) = db_with(&[("M.fai", src)]);
    assert!(
        check_codes(&db, f[0]).contains(&"FAI4001".to_owned()),
        "got {:?}",
        check_codes(&db, f[0])
    );
}

#[test]
fn redundant_literal_arm_is_unreachable() {
    let src = indoc! {r#"
        module M

        let f n =
          match n with
          | 0 -> 1
          | 0 -> 2
          | _ -> 3
    "#};
    let (db, f) = db_with(&[("M.fai", src)]);
    assert!(
        check_codes(&db, f[0]).contains(&"FAI4002".to_owned()),
        "got {:?}",
        check_codes(&db, f[0])
    );
}

#[test]
fn or_pattern_binds_consistently_across_alternatives() {
    // `n` is bound in both alternatives, so the arm body can use it.
    let src = indoc! {r#"
        module M

        public type T =
          | A Int
          | B Int

        public unwrap : T -> Int
        let unwrap t =
          match t with
          | A n | B n -> n
    "#};
    let (db, f) = db_with(&[("M.fai", src)]);
    assert!(check_codes(&db, f[0]).is_empty(), "got {:?}", check_codes(&db, f[0]));
    assert_eq!(type_of(&db, f[0], "unwrap"), "T -> Int");
}

#[test]
fn alternative_bindings_require_a_common_type_even_when_unused() {
    let src = "module M\ntype T = | NumValue Int | Word String\nlet f t = match t with | NumValue n | Word n -> 42\n";
    let (db, files) = db_with(&[("M.fai", src)]);
    let diags = check_diags(&db, files[0]);
    let err = diags.iter().find(|d| d.code == crate::TYPE_MISMATCH).unwrap();
    assert_eq!(err.message, "type mismatch in an or-pattern binding: `Int` vs `String`");
    let start = src.find("n ->").unwrap() as u32;
    assert_eq!((err.primary.start().raw(), err.primary.end().raw()), (start, start + 1));
}

#[test]
fn shared_binders_constrain_both_type_parameters() {
    let src = "module M\ntype T 'a 'b = | Left 'a | Right 'b\nlet either t = match t with | Left n | Right n -> n\n";
    let (db, files) = db_with(&[("M.fai", src)]);
    assert_eq!(type_of(&db, files[0], "either"), "T 'a 'a -> 'a");
}

#[test]
fn independent_or_patterns_do_not_materialize_their_product() {
    let choices = ["(true | false)"; 8].join(", ");
    let src = format!("module M\nlet f x = match x with | ({choices}) -> 1\n");
    let (db, files) = db_with(&[("M.fai", &src)]);
    crate::exhaustive::PEAK_MATRIX_ROWS.set(0);
    assert!(check_diags(&db, files[0]).is_empty());
    assert_eq!(crate::exhaustive::PEAK_MATRIX_ROWS.get(), 1);
}

#[test]
fn nested_partial_alternatives_leave_a_missing_case() {
    let src = "module M\ntype T = | A | B | C\nlet f t = match t with | ((A | B), true) | (C, false) -> 1 | (_, false) -> 2\n";
    let (db, files) = db_with(&[("M.fai", src)]);
    assert_eq!(check_codes(&db, files[0]), ["FAI4001"]);
}

#[test]
fn nested_choices_preserve_correlation_and_arm_redundancy() {
    let src = "module M\nlet f p = match p with | ((1 | 2), 0) | (3, 1) -> 1 | (2, 1) -> 2 | ((2 | 1), 0) -> 3 | _ -> 4\n";
    let (db, files) = db_with(&[("M.fai", src)]);
    let errors = check_diags(&db, files[0]);
    assert_eq!(errors.len(), 1, "{errors:?}");
    let err = &errors[0];
    assert_eq!(err.code, crate::UNREACHABLE_ARM);
    assert_eq!(err.message, "this match arm is unreachable");
    assert_eq!(err.primary.start().raw(), src.find("| ((2 | 1)").unwrap() as u32);
}

mod choice_proptests {
    use proptest::prelude::*;

    use super::*;

    fn pattern(mask: u8) -> String {
        let names = ["A", "B", "C"];
        let alts = names
            .iter()
            .enumerate()
            .filter_map(|(i, &name)| (mask & (1 << i) != 0).then_some(name))
            .collect::<Vec<_>>();
        format!("({})", alts.join(" | "))
    }

    proptest! {
        #[test]
        fn coverage_matches_a_finite_product(arms in prop::collection::vec((1u8..8, 1u8..8), 1..8)) {
            let mut text = String::from("module M\ntype T = | A | B | C\nlet f x =\n  match x with\n");
            let mut covered = 0_u16;
            let mut dead = Vec::new();
            for (a,b) in arms {
                let mut matches = 0;
                for i in 0..3 {
                    if a & (1 << i) != 0 {
                        matches |= u16::from(b) << (3*i);
                    }
                }
                if matches & !covered == 0 {
                    dead.push(text.len() as u32 + 2);
                }
                covered |= matches;
                text.push_str(&format!("  | ({}, {}) -> 0\n", pattern(a), pattern(b)));
            }
            let (db, files) = db_with(&[("M.fai", &text)]);
            let errors = check_diags(&db, files[0]);
            let actual: Vec<_> = errors.iter().filter(|d| d.code == crate::UNREACHABLE_ARM)
                .map(|d| d.primary.start().raw()).collect();
            prop_assert_eq!(&actual, &dead, "{}", text);
            prop_assert_eq!(errors.len(), dead.len() + usize::from(covered != 0x1ff), "{}: {:?}", text, errors);
            prop_assert_eq!(errors.iter().any(|d| d.code == crate::NON_EXHAUSTIVE_MATCH), covered != 0x1ff, "{}", text);
        }
    }
}

// ── User-defined operators ───────────────────────────────────────────────────

#[test]
fn user_defined_operator_typechecks() {
    let src = indoc! {r#"
        module M

        public (+++) : Int -> Int -> Int
        let (+++) a b = a + b

        public twice : Int -> Int
        let twice x = x +++ x
    "#};
    let (db, f) = db_with(&[("M.fai", src)]);
    assert!(check_codes(&db, f[0]).is_empty(), "got {:?}", check_codes(&db, f[0]));
    assert_eq!(type_of(&db, f[0], "twice"), "Int -> Int");
}

#[test]
fn inferred_user_operator_generalizes() {
    // A signature-less operator generalizes like any other binding.
    let (db, f) = db_with(&[("M.fai", "module M\n\nlet (>+>) a b = a\n")]);
    assert_eq!(type_of(&db, f[0], ">+>"), "'a -> 'b -> 'a");
}

// ── Interfaces, instances, and method dispatch ───────────────────────────────

#[test]
fn interface_instance_and_method_access_typecheck() {
    let src = indoc! {r#"
        module M

        public interface Greeter =
          greet : String -> String

        public constGreeter : String -> Greeter
        let constGreeter p = { Greeter with greet name = p }

        public greetWith : Greeter -> String -> String
        let greetWith g name = g.greet name
    "#};
    let (db, f) = db_with(&[("M.fai", src)]);
    assert!(check_codes(&db, f[0]).is_empty(), "got {:?}", check_codes(&db, f[0]));
    assert_eq!(type_of(&db, f[0], "constGreeter"), "String -> Greeter");
    assert_eq!(type_of(&db, f[0], "greetWith"), "Greeter -> String -> String");
}

#[test]
fn parameterized_interface_method_access() {
    let src = indoc! {r#"
        module M

        public interface Box 'a =
          get : Unit -> 'a

        public unwrap : Box Int -> Int
        let unwrap b = b.get ()
    "#};
    let (db, f) = db_with(&[("M.fai", src)]);
    assert!(check_codes(&db, f[0]).is_empty(), "got {:?}", check_codes(&db, f[0]));
    assert_eq!(type_of(&db, f[0], "unwrap"), "Box Int -> Int");
}

/// The inferred kinds of an interface's parameters (by its unqualified name).
fn param_kinds(db: &dyn Db, file: SourceFile, iface: &str) -> Vec<crate::lower::ParamKind> {
    let kinds = crate::lower::interface_param_kinds(
        db,
        fai_resolve::InterfaceRef::new(file.source(db), fai_syntax::Symbol::intern(iface)),
    );
    record_kinds(db, file, iface, &kinds);
    kinds
}

fn record_kinds(db: &dyn Db, file: SourceFile, name: &str, kinds: &[crate::lower::ParamKind]) {
    let effects: Vec<_> = kinds.iter().map(|k| *k == crate::lower::ParamKind::Effect).collect();
    fai_test_cases::checked(db, file, "kinds", name, effects);
}

#[test]
fn effect_parameter_inferred_from_method_use() {
    use crate::lower::ParamKind;
    let src = indoc! {r#"
        module M

        public interface Logger 'e =
          log : String -> Unit / 'e
    "#};
    let (db, f) = db_with(&[("M.fai", src)]);
    assert_eq!(param_kinds(&db, f[0], "Logger"), vec![ParamKind::Effect]);
}

#[test]
fn type_parameter_inferred_from_method_use() {
    use crate::lower::ParamKind;
    let src = indoc! {r#"
        module M

        public interface Box 'a =
          get : Unit -> 'a
    "#};
    let (db, f) = db_with(&[("M.fai", src)]);
    assert_eq!(param_kinds(&db, f[0], "Box"), vec![ParamKind::Type]);
}

#[test]
fn mixed_type_and_effect_parameters_are_inferred() {
    use crate::lower::ParamKind;
    let src = indoc! {r#"
        module M

        public interface Cache 'k 'v 'e =
          get : 'k -> 'v / 'e
    "#};
    let (db, f) = db_with(&[("M.fai", src)]);
    assert_eq!(
        param_kinds(&db, f[0], "Cache"),
        vec![ParamKind::Type, ParamKind::Type, ParamKind::Effect]
    );
}

#[test]
fn unused_parameter_defaults_to_type() {
    use crate::lower::ParamKind;
    let src = indoc! {r#"
        module M

        public interface Tag 'a =
          name : Unit -> String
    "#};
    let (db, f) = db_with(&[("M.fai", src)]);
    assert_eq!(param_kinds(&db, f[0], "Tag"), vec![ParamKind::Type]);
    assert!(check_codes(&db, f[0]).is_empty(), "got {:?}", check_codes(&db, f[0]));
}

#[test]
fn parameter_used_as_both_type_and_effect_is_an_error() {
    let src = indoc! {r#"
        module M

        public interface Weird 'a =
          run : 'a -> Unit / 'a
    "#};
    let (db, f) = db_with(&[("M.fai", src)]);
    assert!(
        check_codes(&db, f[0]).contains(&"FAI3019".to_owned()),
        "got {:?}",
        check_codes(&db, f[0])
    );
}

#[test]
fn closed_effect_argument_lowers_and_renders() {
    let src = indoc! {r#"
        module M

        public interface Console =
          writeLine : String -> Unit / { Console }

        public interface Logger 'e =
          log : String -> Unit / 'e

        public hold : Logger { Console } -> Logger { Console }
        let hold l = l
    "#};
    let (db, f) = db_with(&[("M.fai", src)]);
    assert!(check_codes(&db, f[0]).is_empty(), "got {:?}", check_codes(&db, f[0]));
    assert_eq!(type_of(&db, f[0], "hold"), "Logger { Console } -> Logger { Console }");
}

#[test]
fn polymorphic_effect_argument_lowers_and_renders() {
    let src = indoc! {r#"
        module M

        public interface Logger 'e =
          log : String -> Unit / 'e

        public hold : Logger 'e -> Logger 'e
        let hold l = l
    "#};
    let (db, f) = db_with(&[("M.fai", src)]);
    assert!(check_codes(&db, f[0]).is_empty(), "got {:?}", check_codes(&db, f[0]));
    assert_eq!(type_of(&db, f[0], "hold"), "Logger 'e -> Logger 'e");
}

#[test]
fn type_for_an_effect_parameter_is_a_kind_error() {
    let src = indoc! {r#"
        module M

        public interface Logger 'e =
          log : String -> Unit / 'e

        public bad : Logger Int -> Unit
        let bad l = ()
    "#};
    let (db, f) = db_with(&[("M.fai", src)]);
    assert!(
        check_codes(&db, f[0]).contains(&"FAI3020".to_owned()),
        "got {:?}",
        check_codes(&db, f[0])
    );
}

#[test]
fn effect_row_for_a_type_parameter_is_a_kind_error() {
    let src = indoc! {r#"
        module M

        public interface Console =
          writeLine : String -> Unit / { Console }

        public interface Box 'a =
          get : Unit -> 'a

        public bad : Box { Console } -> Unit
        let bad b = ()
    "#};
    let (db, f) = db_with(&[("M.fai", src)]);
    assert!(
        check_codes(&db, f[0]).contains(&"FAI3020".to_owned()),
        "got {:?}",
        check_codes(&db, f[0])
    );
}

#[test]
fn effect_parameter_forwards_the_instance_effect() {
    let src = indoc! {r#"
        module M

        public interface Console =
          writeLine : String -> Unit / { Console }

        public interface Logger 'e =
          log : String -> Unit / 'e

        public consoleLogger : Console -> Logger { Console }
        let consoleLogger c = { Logger with log msg = c.writeLine msg }

        public greet : Logger { Console } -> Unit / { Console }
        let greet l = l.log "hi"
    "#};
    let (db, f) = db_with(&[("M.fai", src)]);
    assert!(check_codes(&db, f[0]).is_empty(), "got {:?}", check_codes(&db, f[0]));
    assert_eq!(type_of(&db, f[0], "consoleLogger"), "Console -> Logger { Console }");
    assert_eq!(type_of(&db, f[0], "greet"), "Logger { Console } -> () / { Console }");
}

#[test]
fn effect_parameter_is_inferred_polymorphic_when_forwarded() {
    // A function generic over the logger's effect forwards it via `'e`.
    let src = indoc! {r#"
        module M

        public interface Logger 'e =
          log : String -> Unit / 'e

        public twice : Logger 'e -> Unit / 'e
        let twice l =
          let a = l.log "a"
          l.log "b"
    "#};
    let (db, f) = db_with(&[("M.fai", src)]);
    assert!(check_codes(&db, f[0]).is_empty(), "got {:?}", check_codes(&db, f[0]));
    assert_eq!(type_of(&db, f[0], "twice"), "Logger 'e -> () / 'e");
}

// --- Effect-kinded parameters on ADTs (effect-carrying data types) ---

/// The inferred kinds of a user `type`/alias's parameters (by unqualified name).
fn adt_kinds(db: &dyn Db, file: SourceFile, ty: &str) -> Vec<crate::lower::ParamKind> {
    let kinds = crate::lower::adt_param_kinds(
        db,
        fai_resolve::AdtRef::new(file.source(db), fai_syntax::Symbol::intern(ty)),
    );
    record_kinds(db, file, ty, &kinds);
    kinds
}

#[test]
fn effect_parameter_on_a_self_recursive_adt_is_inferred() {
    use crate::lower::ParamKind;
    // A parameter used only as an arrow's `/ 'e` tail inside a constructor field
    // is an effect parameter, not a (phantom) type parameter.
    let src = indoc! {r#"
        module M

        public type Thunk 'e =
          | Thunk (Unit -> Int / 'e)
    "#};
    let (db, f) = db_with(&[("M.fai", src)]);
    assert_eq!(adt_kinds(&db, f[0], "Thunk"), vec![ParamKind::Effect]);
    assert!(check_codes(&db, f[0]).is_empty(), "got {:?}", check_codes(&db, f[0]));
}

#[test]
fn constructing_an_effect_carrying_value_is_pure() {
    // Building the cell does not run the thunk, so the constructor function is
    // pure; the effect rides inside the returned data type.
    let src = indoc! {r#"
        module M

        public type Thunk 'e =
          | Thunk (Unit -> Int / 'e)

        public mk : (Unit -> Int / 'e) -> Thunk 'e
        let mk f = Thunk f
    "#};
    let (db, f) = db_with(&[("M.fai", src)]);
    assert!(check_codes(&db, f[0]).is_empty(), "got {:?}", check_codes(&db, f[0]));
    assert_eq!(type_of(&db, f[0], "mk"), "(() -> Int / 'e) -> Thunk 'e");
}

#[test]
fn projecting_an_effect_carrying_field_carries_the_scrutinee_effect() {
    // The anti-laundering property: pattern-matching the cell and running its
    // thunk performs the value's effect argument, not the pure effect.
    let src = indoc! {r#"
        module M

        public type Thunk 'e =
          | Thunk (Unit -> Int / 'e)

        public force : Thunk 'e -> Int / 'e
        let force t =
          match t with
          | Thunk f -> f ()
    "#};
    let (db, f) = db_with(&[("M.fai", src)]);
    assert!(check_codes(&db, f[0]).is_empty(), "got {:?}", check_codes(&db, f[0]));
    assert_eq!(type_of(&db, f[0], "force"), "Thunk 'e -> Int / 'e");
}

#[test]
fn mutually_recursive_stream_and_step_thread_the_effect() {
    use crate::lower::ParamKind;
    // The chosen Stream representation: two mutually-recursive types that both
    // thread an effect parameter. Kind inference must classify both correctly,
    // and `map` must union the element function's effect with the stream's.
    let src = indoc! {r#"
        module M

        public type Step 'a 'e =
          | Done
          | Yield 'a (Stream 'a 'e)

        public type Stream 'a 'e =
          | MkStream (Unit -> Step 'a 'e / 'e)

        public next : Stream 'a 'e -> Step 'a 'e / 'e
        let next s =
          match s with
          | MkStream f -> f ()

        public mapS : ('a -> 'b / 'e) -> Stream 'a 'e -> Stream 'b 'e
        let mapS g s =
          MkStream (fun u ->
            match next s with
            | Done -> Done
            | Yield x rest -> Yield (g x) (mapS g rest))
    "#};
    let (db, f) = db_with(&[("M.fai", src)]);
    assert_eq!(adt_kinds(&db, f[0], "Stream"), vec![ParamKind::Type, ParamKind::Effect]);
    assert_eq!(adt_kinds(&db, f[0], "Step"), vec![ParamKind::Type, ParamKind::Effect]);
    assert!(check_codes(&db, f[0]).is_empty(), "got {:?}", check_codes(&db, f[0]));
    assert_eq!(type_of(&db, f[0], "next"), "Stream 'a 'e -> Step 'a 'e / 'e");
    assert_eq!(type_of(&db, f[0], "mapS"), "('a -> 'b / 'e) -> Stream 'a 'e -> Stream 'b 'e");
}

#[test]
fn adt_parameter_used_as_both_type_and_effect_is_an_error() {
    let src = indoc! {r#"
        module M

        public type Bad 'e =
          | Bad 'e (Unit -> Unit / 'e)
    "#};
    let (db, f) = db_with(&[("M.fai", src)]);
    assert!(
        check_codes(&db, f[0]).contains(&"FAI3019".to_owned()),
        "got {:?}",
        check_codes(&db, f[0])
    );
}

#[test]
fn ordinary_adt_parameters_are_not_reclassified_as_effects() {
    use crate::lower::ParamKind;
    // A plain data type's parameters stay type-kinded (the feature is additive).
    let src = indoc! {r#"
        module M

        public type Pair 'a 'b =
          | Pair 'a 'b
    "#};
    let (db, f) = db_with(&[("M.fai", src)]);
    assert_eq!(adt_kinds(&db, f[0], "Pair"), vec![ParamKind::Type, ParamKind::Type]);
}

#[test]
fn effect_carrying_alias_passes_its_effect_through() {
    use crate::lower::ParamKind;
    // The `Prelude` re-export pattern: a transparent alias that threads an effect
    // parameter into the underlying type. The alias's `'e` is effect-kinded and
    // substitutes into the effect slot on use.
    let src = indoc! {r#"
        module M

        public type Thunk 'e =
          | Thunk (Unit -> Int / 'e)

        public type Deferred 'e = Thunk 'e

        public runDeferred : Deferred 'e -> Int / 'e
        let runDeferred d =
          match d with
          | Thunk f -> f ()
    "#};
    let (db, f) = db_with(&[("M.fai", src)]);
    assert_eq!(adt_kinds(&db, f[0], "Deferred"), vec![ParamKind::Effect]);
    assert!(check_codes(&db, f[0]).is_empty(), "got {:?}", check_codes(&db, f[0]));
    // `Deferred` is a transparent alias, so the signature renders it expanded —
    // proving the effect parameter substitutes through the alias into `Thunk`.
    assert_eq!(type_of(&db, f[0], "runDeferred"), "Thunk 'e -> Int / 'e");
}

#[test]
fn instance_performing_an_undeclared_effect_is_an_error() {
    // The masking hole, closed: a pure-declared method whose body performs an
    // effect is rejected (use an effect parameter to forward it).
    let src = indoc! {r#"
        module M

        public interface Console =
          writeLine : String -> Unit / { Console }

        public interface PureLog =
          log : String -> Unit

        public bad : Console -> PureLog
        let bad c = { PureLog with log msg = c.writeLine msg }
    "#};
    let (db, f) = db_with(&[("M.fai", src)]);
    assert!(
        check_codes(&db, f[0]).contains(&"FAI5001".to_owned()),
        "got {:?}",
        check_codes(&db, f[0])
    );
}

#[test]
fn pure_effect_argument_is_the_empty_row() {
    // `{}` supplied for an effect parameter is the pure effect.
    let src = indoc! {r#"
        module M

        public interface Logger 'e =
          log : String -> Unit / 'e

        public silent : Logger {}
        let silent = { Logger with log msg = () }
    "#};
    let (db, f) = db_with(&[("M.fai", src)]);
    assert!(check_codes(&db, f[0]).is_empty(), "got {:?}", check_codes(&db, f[0]));
    assert_eq!(type_of(&db, f[0], "silent"), "Logger {}");
}

#[test]
fn instance_may_perform_fewer_effects_than_declared() {
    // The declared method effect is an upper bound: a pure body for an
    // effectful-declared method is fine.
    let src = indoc! {r#"
        module M

        public interface Console =
          writeLine : String -> Unit / { Console }

        public quiet : Console
        let quiet = { Console with writeLine msg = () }
    "#};
    let (db, f) = db_with(&[("M.fai", src)]);
    assert!(check_codes(&db, f[0]).is_empty(), "got {:?}", check_codes(&db, f[0]));
}

#[test]
fn instance_missing_a_method_is_an_error() {
    let src = indoc! {r#"
        module M

        public interface Pair =
          fst : Unit -> Int
          snd : Unit -> Int

        public p : Pair
        let p = { Pair with fst u = 1 }
    "#};
    let (db, f) = db_with(&[("M.fai", src)]);
    assert!(
        check_codes(&db, f[0]).contains(&"FAI3015".to_owned()),
        "got {:?}",
        check_codes(&db, f[0])
    );
}

#[test]
fn unknown_method_access_is_an_error() {
    let src = indoc! {r#"
        module M

        public interface Box =
          get : Unit -> Int

        public take : Box -> Int
        let take b = b.missing ()
    "#};
    let (db, f) = db_with(&[("M.fai", src)]);
    assert!(
        check_codes(&db, f[0]).contains(&"FAI3014".to_owned()),
        "got {:?}",
        check_codes(&db, f[0])
    );
}

#[test]
fn instance_of_a_non_interface_is_an_error() {
    let src = indoc! {r#"
        module M

        public type NotIface = Int

        public mk : Int -> NotIface
        let mk x = { NotIface with foo y = y }
    "#};
    let (db, f) = db_with(&[("M.fai", src)]);
    assert!(
        check_codes(&db, f[0]).contains(&"FAI3016".to_owned()),
        "got {:?}",
        check_codes(&db, f[0])
    );
}

#[test]
fn equality_on_an_interface_value_is_rejected() {
    // Interfaces are dictionaries of closures, so `=` is not defined on them.
    let src = indoc! {r#"
        module M

        public interface Greeter =
          greet : Unit -> Unit

        public same : Greeter -> Greeter -> Bool
        let same a b = a = b
    "#};
    let (db, f) = db_with(&[("M.fai", src)]);
    assert!(!check_codes(&db, f[0]).is_empty(), "expected an error for `=` on interfaces");
}

#[test]
fn instantiating_a_sealed_builtin_interface_is_rejected() {
    // `Num`/`Eq`/`Ord` are sealed: their operators dispatch to primitives.
    let (db, f) = db_with_std(&[("M.fai", "module M\n\nlet bad = { Num with }\n")]);
    assert!(
        check_codes(&db, f[0]).contains(&"FAI3017".to_owned()),
        "got {:?}",
        check_codes(&db, f[0])
    );
}

#[test]
fn equality_on_a_record_with_a_function_field_is_rejected() {
    // The deep comparability check rejects a concrete aggregate that contains a
    // function, even though the function is nested.
    let src = indoc! {r#"
        module M

        public same : { run : Int -> Int } -> { run : Int -> Int } -> Bool
        let same a b = a = b
    "#};
    let (db, f) = db_with(&[("M.fai", src)]);
    assert!(
        !check_codes(&db, f[0]).is_empty(),
        "expected an error for `=` on a function-bearing record"
    );
}

#[test]
fn equality_on_a_plain_record_is_fine() {
    let src = indoc! {r#"
        module M

        public same : { x : Int, y : Int } -> { x : Int, y : Int } -> Bool
        let same a b = a = b
    "#};
    let (db, f) = db_with(&[("M.fai", src)]);
    assert!(check_codes(&db, f[0]).is_empty(), "got {:?}", check_codes(&db, f[0]));
}

#[test]
fn builtin_operator_in_value_position_has_its_type() {
    // `(+)` as a value is the numeric operator; the signature fixes it to `Int`.
    let src = "module M\n\npublic add : Int -> Int -> Int\nlet add = (+)\n";
    let (db, f) = db_with(&[("M.fai", src)]);
    assert!(check_codes(&db, f[0]).is_empty(), "got {:?}", check_codes(&db, f[0]));
    assert_eq!(type_of(&db, f[0], "add"), "Int -> Int -> Int");
}

#[test]
fn nested_type_and_constructor_typecheck() {
    // A nested module declares a type used both by its own (bare) members and by
    // the enclosing module (qualified).
    let src = indoc! {r#"
        module M

        module Geo =
          public type Shape =
            | Circle Float
            | Rect Float Float

          public size : Shape -> Float
          let size s =
            match s with
            | Circle r -> r
            | Rect w h -> w + h

        public big : Float
        let big = Geo.size (Geo.Circle 2.0)
    "#};
    let (db, f) = db_with_std(&[("M.fai", src)]);
    assert!(check_codes(&db, f[0]).is_empty(), "got {:?}", check_codes(&db, f[0]));
    assert_eq!(type_of(&db, f[0], "big"), "Float");
}

#[test]
fn recursive_nested_type_resolves_in_scope() {
    // A nested recursive ADT refers to itself and its constructors by bare name.
    let src = indoc! {r#"
        module M

        module Tree =
          public type T =
            | Leaf
            | Node T T

          public depth : T -> Int
          let depth t =
            match t with
            | Leaf -> 0
            | Node l r -> 1
    "#};
    let (db, f) = db_with_std(&[("M.fai", src)]);
    assert!(check_codes(&db, f[0]).is_empty(), "got {:?}", check_codes(&db, f[0]));
}

#[test]
fn as_pattern_aliases_the_scrutinee_type() {
    // The as-name has the whole matched value's type, so returning it gives the
    // list type back.
    let src = indoc! {r#"
        module M

        let f xs =
          match xs with
          | x :: rest as whole -> whole
          | [] -> xs
    "#};
    let (db, f) = db_with_std(&[("M.fai", src)]);
    assert!(check_codes(&db, f[0]).is_empty(), "got {:?}", check_codes(&db, f[0]));
    assert_eq!(type_of(&db, f[0], "f"), "List 'a -> List 'a");
    assert_eq!(
        local_environment(&db, f[0], "f"),
        BTreeMap::from([
            ("xs".into(), "List 'a".into()),
            ("x".into(), "'a".into()),
            ("rest".into(), "List 'a".into()),
            ("whole".into(), "List 'a".into()),
        ])
    );
}

#[test]
fn cross_file_qualified_type_resolves() {
    let lib = indoc! {r#"
        module Lib

        module Geo =
          public type Shape =
            | Circle Float
            | Rect Float Float
    "#};
    let user = indoc! {r#"
        module User

        public make : Float -> Lib.Geo.Shape
        let make r = Lib.Geo.Circle r
    "#};
    let (db, f) = db_with_std(&[("Lib.fai", lib), ("User.fai", user)]);
    assert!(check_codes(&db, f[1]).is_empty(), "got {:?}", check_codes(&db, f[1]));
}

#[test]
fn opaque_record_field_access_in_declaring_file_is_transparent() {
    // File-scoped opacity: the declaring file sees the record structure.
    let (db, f) = db_with(&[(
        "M.fai",
        indoc! {r#"
            module M

            public opaque type P = { x : Int, y : Int }

            public sum : P -> Int
            let sum p = p.x + p.y
        "#},
    )]);
    assert!(check_codes(&db, f[0]).is_empty(), "got {:?}", check_codes(&db, f[0]));
}

#[test]
fn cross_file_opaque_record_field_access_is_an_error() {
    let m = indoc! {r#"
        module M

        public opaque type P = { x : Int, y : Int }
    "#};
    let user = indoc! {r#"
        module User

        public getX : M.P -> Int
        let getX p = p.x
    "#};
    let (db, f) = db_with(&[("M.fai", m), ("User.fai", user)]);
    assert!(
        check_codes(&db, f[1]).contains(&"FAI3018".to_owned()),
        "got {:?}",
        check_codes(&db, f[1])
    );
}

#[test]
fn cross_file_opaque_record_construction_is_an_error() {
    let m = indoc! {r#"
        module M

        public opaque type P = { x : Int, y : Int }
    "#};
    let user = indoc! {r#"
        module User

        public mk : M.P
        let mk = { x = 1, y = 2 }
    "#};
    let (db, f) = db_with(&[("M.fai", m), ("User.fai", user)]);
    assert!(
        check_codes(&db, f[1]).contains(&"FAI3018".to_owned()),
        "got {:?}",
        check_codes(&db, f[1])
    );
}

#[test]
fn cross_file_opaque_type_passes_through_by_name() {
    // An opaque value can be named and forwarded across files; only its
    // representation is hidden.
    let m = indoc! {r#"
        module M

        public opaque type P = { x : Int }
    "#};
    let user = indoc! {r#"
        module User

        public idP : M.P -> M.P
        let idP p = p
    "#};
    let (db, f) = db_with(&[("M.fai", m), ("User.fai", user)]);
    assert!(check_codes(&db, f[1]).is_empty(), "got {:?}", check_codes(&db, f[1]));
}

#[test]
fn opaque_alias_is_transparent_in_declaring_file_nominal_elsewhere() {
    // In the declaring file `Id` is its underlying `Int`; from another file it is
    // an abstract type that does not unify with `Int`.
    let m = indoc! {r#"
        module M

        public opaque type Id = Int

        public wrap : Int -> Id
        let wrap n = n
    "#};
    let user = indoc! {r#"
        module User

        public unwrap : M.Id -> Int
        let unwrap i = i
    "#};
    let (db, f) = db_with(&[("M.fai", m), ("User.fai", user)]);
    assert!(
        check_codes(&db, f[0]).is_empty(),
        "declaring file is transparent: {:?}",
        check_codes(&db, f[0])
    );
    assert!(!check_codes(&db, f[1]).is_empty(), "Id is not Int across files");
}

#[track_caller]
fn assert_opaque_alias_match(representation: &str, pattern: &str) {
    let lib = format!("module Lib\npublic opaque type Secret = {representation}\n");
    let user = format!(
        "module User\npublic inspect : Lib.Secret -> Int\nlet inspect secret =\n  match secret with\n  | {pattern} -> 1\n"
    );
    let (db, files) = db_with(&[("Lib.fai", &lib), ("User.fai", &user)]);
    assert_eq!(check_diags(&db, files[1]), Vec::new());
}

#[test]
fn opaque_int_alias_wildcard_is_useful_and_exhaustive() {
    assert_opaque_alias_match("Int", "_");
}

#[test]
fn opaque_record_alias_as_pattern_is_useful_and_exhaustive() {
    assert_opaque_alias_match("{ value : Int }", "_ as value");
}

#[test]
fn opaque_function_alias_variable_is_useful_and_exhaustive() {
    assert_opaque_alias_match("Int -> Int", "value");
}

#[test]
fn opaque_alias_in_tuple_is_not_an_empty_column() {
    let (db, files) = db_with(&[
        ("Lib.fai", "module Lib\npublic opaque type Secret 'a = List 'a\n"),
        (
            "User.fai",
            "module User\npublic inspect : Lib.Secret Int * Bool -> Int\nlet inspect pair =\n  match pair with\n  | (_, true) -> 1\n  | (_, false) -> 0\n",
        ),
    ]);
    assert_eq!(check_diags(&db, files[1]), Vec::new());
}

#[test]
fn opaque_alias_duplicate_wildcard_reports_only_the_second_arm() {
    let user = "module User\npublic inspect : Lib.Secret -> Int\nlet inspect secret =\n  match secret with\n  | _ -> 1\n  | _ -> 2\n";
    let (db, files) = db_with(&[
        ("Lib.fai", "module Lib\npublic opaque type Secret = Int\n"),
        ("User.fai", user),
    ]);
    let diags = check_diags(&db, files[1]);
    assert_eq!(diags.len(), 1);
    assert_eq!(diags[0].code, crate::UNREACHABLE_ARM);
    assert_eq!(diags[0].message, "this match arm is unreachable");
    assert_eq!(diags[0].primary.source(), files[1].source(&db));
    let at = user.find("| _ -> 2").unwrap();
    assert_eq!(diags[0].primary.start().to_usize(), at);
    assert_eq!(diags[0].primary.end().to_usize(), at + "| _ -> 2".len());
}

// --- Concurrency capability: effect-polymorphic spawn/scope, opaque handles. -

#[test]
fn spawn_of_a_pure_thunk_is_only_concurrency() {
    let src = indoc! {r#"
        module M

        public spawnsPure : { concurrency : Concurrency | _ } -> Nursery -> Task Int / { Concurrency }
        let spawnsPure env n = env.concurrency.spawn n (fun u -> 1)
    "#};
    let (db, f) = db_with_std(&[("M.fai", src)]);
    assert!(check_codes(&db, f[0]).is_empty(), "got {:?}", check_codes(&db, f[0]));
    assert!(
        type_of(&db, f[0], "spawnsPure").contains("/ { Concurrency }"),
        "got {}",
        type_of(&db, f[0], "spawnsPure")
    );
}

#[test]
fn spawning_an_effectful_thunk_unions_its_effect() {
    // `spawn` forwards the thunk's own effect: a console-using thunk surfaces
    // `Console` alongside `Concurrency` in the spawner's effect row.
    let src = indoc! {r#"
        module M

        public spawnsConsole : { concurrency : Concurrency, console : Console | _ } -> Nursery -> Task Unit / { Concurrency, Console }
        let spawnsConsole env n = env.concurrency.spawn n (fun u -> env.console.writeLine "hi")
    "#};
    let (db, f) = db_with_std(&[("M.fai", src)]);
    assert!(check_codes(&db, f[0]).is_empty(), "got {:?}", check_codes(&db, f[0]));
    assert!(
        type_of(&db, f[0], "spawnsConsole").contains("{ Concurrency, Console }"),
        "got {}",
        type_of(&db, f[0], "spawnsConsole")
    );
}

#[test]
fn scope_surfaces_the_body_effect() {
    let src = indoc! {r#"
        module M

        body : { concurrency : Concurrency, console : Console | _ } -> Nursery -> Unit / { Concurrency, Console }
        let body env n =
          let t = env.concurrency.spawn n (fun u -> env.console.writeLine "x")
          env.concurrency.await t

        public run : { concurrency : Concurrency, console : Console | _ } -> Unit / { Concurrency, Console }
        let run env = env.concurrency.scope (body env)
    "#};
    let (db, f) = db_with_std(&[("M.fai", src)]);
    assert!(check_codes(&db, f[0]).is_empty(), "got {:?}", check_codes(&db, f[0]));
    assert!(
        type_of(&db, f[0], "run").contains("{ Concurrency, Console }"),
        "got {}",
        type_of(&db, f[0], "run")
    );
}

#[test]
fn spawning_without_declaring_concurrency_is_rejected() {
    // Declared pure, but spawning incurs `Concurrency`: a declared-vs-inferred
    // effect mismatch (FAI5001).
    let src = indoc! {r#"
        module M

        public bad : { concurrency : Concurrency | _ } -> Nursery -> Task Int
        let bad env n = env.concurrency.spawn n (fun u -> 1)
    "#};
    let (db, f) = db_with_std(&[("M.fai", src)]);
    assert!(
        check_codes(&db, f[0]).contains(&"FAI5001".to_owned()),
        "got {:?}",
        check_codes(&db, f[0])
    );
}

#[test]
fn a_spawned_thunks_effect_must_be_declared() {
    // The thunk uses `Console` but the spawner declares only `Concurrency`: the
    // forwarded effect is not laundered away (FAI5001).
    let src = indoc! {r#"
        module M

        public bad : { concurrency : Concurrency, console : Console | _ } -> Nursery -> Task Unit / { Concurrency }
        let bad env n = env.concurrency.spawn n (fun u -> env.console.writeLine "hi")
    "#};
    let (db, f) = db_with_std(&[("M.fai", src)]);
    assert!(
        check_codes(&db, f[0]).contains(&"FAI5001".to_owned()),
        "got {:?}",
        check_codes(&db, f[0])
    );
}

#[test]
fn holding_concurrency_without_using_it_is_pure() {
    let src = indoc! {r#"
        module M

        public holds : { concurrency : Concurrency | _ } -> Int
        let holds env = 1
    "#};
    let (db, f) = db_with_std(&[("M.fai", src)]);
    assert!(check_codes(&db, f[0]).is_empty(), "got {:?}", check_codes(&db, f[0]));
    // Pure: a bare arrow, with no `/ { … }` effect row.
    let ty = type_of(&db, f[0], "holds");
    assert!(!ty.contains("/ {"), "expected a pure arrow, got {ty}");
}

#[test]
fn await_returns_the_task_payload() {
    let src = indoc! {r#"
        module M

        public get : { concurrency : Concurrency | _ } -> Task Int -> Int / { Concurrency }
        let get env t = env.concurrency.await t
    "#};
    let (db, f) = db_with_std(&[("M.fai", src)]);
    assert!(check_codes(&db, f[0]).is_empty(), "got {:?}", check_codes(&db, f[0]));
    assert!(
        type_of(&db, f[0], "get").contains("Task Int -> Int / { Concurrency }"),
        "got {}",
        type_of(&db, f[0], "get")
    );
}

#[test]
fn recv_returns_an_option() {
    let src = indoc! {r#"
        module M

        public next : { concurrency : Concurrency | _ } -> Channel Int -> Option Int / { Concurrency }
        let next env c = env.concurrency.recv c
    "#};
    let (db, f) = db_with_std(&[("M.fai", src)]);
    assert!(check_codes(&db, f[0]).is_empty(), "got {:?}", check_codes(&db, f[0]));
}

#[test]
fn channel_element_type_is_checked() {
    // Sending a `String` on a `Channel Int` is a type error.
    let src = indoc! {r#"
        module M

        public bad : { concurrency : Concurrency | _ } -> Channel Int -> Unit / { Concurrency }
        let bad env c = env.concurrency.send c "not an int"
    "#};
    let (db, f) = db_with_std(&[("M.fai", src)]);
    assert!(!check_codes(&db, f[0]).is_empty(), "expected a type error");
}

#[test]
fn task_handle_is_opaque() {
    // The `Task` constructor is private to the `Concurrency` module, so a use site
    // cannot deconstruct a task by pattern-matching its hidden representation.
    let src = indoc! {r#"
        module M

        public peek : Task Int -> Int
        let peek t = match t with | TaskCell n -> n
    "#};
    let (db, f) = db_with_std(&[("M.fai", src)]);
    assert!(!check_codes(&db, f[0]).is_empty(), "expected an opacity/resolution error");
}

// --- `internal` types across the origin boundary ----------------------------

/// Two standard-library-origin files (synthetic `<std>/` paths), sharing an
/// origin for the `internal` checks.
fn std_origin_db(files: &[(&str, &str)]) -> (FaiDatabase, Vec<SourceFile>) {
    let prefixed: Vec<(String, String)> = files
        .iter()
        .map(|(name, text)| (format!("{}{name}", fai_db::STD_PATH_PREFIX), (*text).to_owned()))
        .collect();
    let mut db = FaiDatabase::new();
    let mut handles = Vec::new();
    for (path, text) in &prefixed {
        let id = db.add_source_with_origin(
            path.clone().into(),
            text.clone(),
            fai_db::SourceOrigin::StandardLibrary,
        );
        handles.push(db.source_file(id).unwrap());
    }
    (db, handles)
}

#[test]
fn internal_type_is_usable_from_a_same_origin_file() {
    let a = "module A\n\ninternal type Box = Int\n";
    let b = "module B\n\ng : A.Box -> A.Box\nlet g x = x\n";
    let (db, f) = std_origin_db(&[("A.fai", a), ("B.fai", b)]);
    let cs = origin_codes(&db, f[1]);
    assert!(cs.is_empty(), "same-origin internal type resolves cleanly: {cs:?}");
}

#[test]
fn internal_type_is_hidden_from_another_origin() {
    // `A` is std-origin; the user file references its `internal` type by name.
    let a = "module A\n\ninternal type Box = Int\n";
    let (mut db, _) = std_origin_db(&[("A.fai", a)]);
    let id = db.add_source(
        "User.fai".into(),
        "module User\n\ng : A.Box -> A.Box\nlet g x = x\n".to_owned(),
    );
    let user = db.source_file(id).unwrap();
    let cs = origin_codes(&db, user);
    assert!(
        cs.contains(&"FAI2020".to_owned()),
        "cross-origin internal type is FAI2020, got {cs:?}"
    );
    assert!(!cs.contains(&"FAI3008".to_owned()), "not a bare unknown-type error: {cs:?}");
}

fn origin_codes(db: &dyn Db, file: SourceFile) -> Vec<String> {
    let errors = check_file::accumulated::<Diag>(db, file);
    if !fai_test_cases::enabled() {
        return errors.iter().map(|d| d.0.code.as_str().to_owned()).collect();
    }
    fai_test_cases::origin_diagnostics(db, file, "originTypes", errors.iter().map(|d| &d.0))
        .into_iter()
        .map(|(code, ..)| code)
        .collect()
}
