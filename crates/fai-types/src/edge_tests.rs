//! Edge-case and negative unit tests for inference, organized by rule.
//!
//! These complement the broad cases in `tests.rs` and the `.fai` fixture corpus
//! in `fai-tests`. They poke specific corners: nesting, shadowing, operator
//! interactions, defaulting, generalization, patterns, and each diagnostic code.

use fai_db::{Db, Diag, FaiDatabase, SourceFile};
use indoc::indoc;

use crate::{check_file, def_effect, def_type, render_scheme};

fn db1(src: &str) -> (FaiDatabase, SourceFile) {
    let mut db = FaiDatabase::new();
    crate::std_lib::load_std(&mut db);
    let id = db.add_source("M.fai".into(), format!("module M\n\n{src}\n"));
    let file = db.source_file(id).unwrap();
    (db, file)
}

fn ty(src: &str, name: &str) -> String {
    let (db, file) = db1(src);
    let ty = render_scheme(&def_type(&db, file, fai_syntax::Symbol::intern(name)));
    fai_test_cases::checked_value(&db, file, "scheme", name, ty)
}

/// The inferred capability atoms (interface names, sorted) of `name`'s body.
fn effect_atoms(src: &str, name: &str) -> Vec<String> {
    let (db, file) = db1(src);
    let eff = def_effect(&db, file, fai_syntax::Symbol::intern(name));
    let labels = eff.labels.iter().map(|i| i.name.as_str().to_owned()).collect();
    fai_test_cases::checked_value(&db, file, "effects", name, labels)
}

fn codes(src: &str) -> Vec<String> {
    let (db, file) = db1(src);
    let source = file.source(&db);
    let errors = fai_resolve::resolve::accumulated::<Diag>(&db, file)
        .into_iter()
        .chain(check_file::accumulated::<Diag>(&db, file))
        .filter(|d| d.0.primary.source() == source);
    fai_test_cases::code_values(&db, file, "check", errors.map(|d| &d.0))
}

fn clean(src: &str) {
    let cs = codes(src);
    assert!(
        !cs.iter().any(|c| c.starts_with("FAI3") || c == "FAI2001" || c == "FAI2003"),
        "expected clean, got {cs:?}"
    );
}

/// The exact source text the first diagnostic with `code` points at (its primary
/// span). Pins diagnostic locations, which assert only codes elsewhere.
fn span_text(src: &str, code: &str) -> String {
    let (db, file) = db1(src);
    let source = file.source(&db);
    let full = file.text(&db);
    let diag = fai_resolve::resolve::accumulated::<Diag>(&db, file)
        .into_iter()
        .chain(check_file::accumulated::<Diag>(&db, file))
        .find(|d| d.0.primary.source() == source && d.0.code.as_str() == code)
        .unwrap_or_else(|| panic!("no {code} diagnostic; got {:?}", codes(src)));
    let range = diag.0.primary.range();
    fai_test_cases::checked(&db, file, "span", code, (range.start().raw(), range.end().raw()));
    full[range.start().raw() as usize..range.end().raw() as usize].to_owned()
}

// ---- literals --------------------------------------------------------------

#[test]
fn literal_int() {
    assert_eq!(ty("let x = 42", "x"), "Int");
}

#[test]
fn literal_float() {
    assert_eq!(ty("let x = 3.14", "x"), "Float");
}

#[test]
fn literal_string() {
    assert_eq!(ty("let x = \"hi\"", "x"), "String");
}

#[test]
fn literal_char() {
    assert_eq!(ty("let x = 'a'", "x"), "Char");
}

#[test]
fn literal_unit() {
    assert_eq!(ty("let x = ()", "x"), "()");
}

#[test]
fn literal_bool() {
    assert_eq!(ty("let x = true", "x"), "Bool");
    assert_eq!(ty("let y = false", "y"), "Bool");
}

// ---- arithmetic & numeric defaulting ---------------------------------------

#[test]
fn nested_int_arithmetic_defaults_int() {
    assert_eq!(ty("let x = (1 + 2) * 3 - 4 / 2", "x"), "Int");
}

#[test]
fn float_chain_stays_float() {
    assert_eq!(ty("let x = 1.0 + 2.0 * 3.0", "x"), "Float");
}

#[test]
fn remainder_is_numeric() {
    assert_eq!(ty("let x = 7 % 3", "x"), "Int");
}

#[test]
fn negation_is_numeric() {
    assert_eq!(ty("let x = 0 - 5", "x"), "Int");
}

#[test]
fn mixing_known_int_and_float_is_an_error() {
    // A value pinned to Int by a signature cannot be added to a Float: no
    // implicit coercion. (A bare integer literal is numeric-polymorphic, so
    // `1 + 2.0` legitimately unifies at Float — that is not a coercion.)
    assert!(codes("public n : Int\nlet n = 1\nlet x = n + 2.0").contains(&"FAI3001".to_owned()));
}

#[test]
fn arithmetic_on_bool_is_an_error() {
    assert!(codes("let x = true + 1").contains(&"FAI3001".to_owned()));
}

#[test]
fn arithmetic_on_string_is_an_error() {
    assert!(codes("let x = \"a\" - 1").contains(&"FAI3001".to_owned()));
}

// ---- comparison & equality -------------------------------------------------

#[test]
fn comparison_yields_bool() {
    assert_eq!(ty("let x = 1 < 2", "x"), "Bool");
}

#[test]
fn comparison_on_string_ok() {
    // Ord admits String.
    clean("public f : String -> String -> Bool\nlet f a b = a < b");
}

#[test]
fn equality_yields_bool() {
    assert_eq!(ty("let x = 1 = 1", "x"), "Bool");
}

#[test]
fn equality_generalizes() {
    assert_eq!(ty("let eq a b = a = b", "eq"), "'a -> 'a -> Bool");
}

#[test]
fn equality_on_function_errors() {
    assert!(
        codes("public f : Int -> Int\nlet f x = x\nlet bad = f = f")
            .contains(&"FAI3006".to_owned())
    );
}

// ---- chars -----------------------------------------------------------------

#[test]
fn char_comparison_yields_bool() {
    // Ord admits Char (structural over any non-function type).
    assert_eq!(ty("let x = 'a' < 'b'", "x"), "Bool");
}

#[test]
fn char_equality_yields_bool() {
    assert_eq!(ty("let x = 'a' = 'b'", "x"), "Bool");
}

#[test]
fn char_structural_compare_is_int() {
    assert_eq!(ty("let x = compare 'a' 'b'", "x"), "Int");
}

#[test]
fn char_is_not_numeric() {
    // Char does not satisfy the Num constraint, so arithmetic on it is rejected.
    assert!(codes("let x = 'a' + 'b'").contains(&"FAI3001".to_owned()));
    assert!(codes("let x = 'a' + 1").contains(&"FAI3001".to_owned()));
}

#[test]
fn char_list_is_homogeneous() {
    assert_eq!(ty("let xs = ['a', 'b', 'c']", "xs"), "List Char");
    assert!(codes("let xs = ['a', 1]").contains(&"FAI3001".to_owned()));
}

#[test]
fn char_in_tuple_and_option() {
    assert_eq!(ty("let p = ('a', 1)", "p"), "Char * Int");
    assert_eq!(ty("let o = Some 'a'", "o"), "Option Char");
}

#[test]
fn char_type_annotation_resolves() {
    assert_eq!(ty("public f : Char -> Char\nlet f c = c", "f"), "Char -> Char");
    clean("public f : Char -> Char\nlet f c = c");
}

#[test]
fn char_module_signatures() {
    assert_eq!(ty("let f = Char.toString", "f"), "Char -> String");
    assert_eq!(ty("let f = Char.toCode", "f"), "Char -> Int");
    assert_eq!(ty("let f = Char.fromCode", "f"), "Int -> Option Char");
}

#[test]
fn char_to_string_rejects_a_non_char() {
    assert!(codes("let s = Char.toString 5").contains(&"FAI3001".to_owned()));
}

#[test]
fn char_match_without_wildcard_is_non_exhaustive() {
    // Char has an infinite domain, so literal arms alone never cover it.
    let src = "let f c =\n  match c with\n  | 'a' -> 1\n  | 'b' -> 2";
    assert!(codes(src).contains(&"FAI4001".to_owned()));
}

#[test]
fn char_match_with_wildcard_is_exhaustive() {
    let src = "let f c =\n  match c with\n  | 'a' -> 1\n  | _ -> 0";
    let cs = codes(src);
    assert!(!cs.contains(&"FAI4001".to_owned()), "unexpected non-exhaustive: {cs:?}");
}

#[test]
fn char_pattern_pins_the_scrutinee_type() {
    // Matching char literals forces the parameter to be a Char.
    let src = "let f c =\n  match c with\n  | 'a' -> 1\n  | _ -> 0";
    assert_eq!(ty(src, "f"), "Char -> Int");
}

// ---- boolean logic ---------------------------------------------------------

#[test]
fn boolean_and_or() {
    assert_eq!(ty("let x = true && false || true", "x"), "Bool");
}

#[test]
fn boolean_operand_must_be_bool() {
    assert!(codes("let x = 1 && true").contains(&"FAI3001".to_owned()));
}

// ---- if --------------------------------------------------------------------

#[test]
fn if_branches_must_match() {
    assert!(codes("let x = if true then 1 else \"no\"").contains(&"FAI3001".to_owned()));
}

#[test]
fn if_condition_must_be_bool() {
    assert!(codes("let x = if 1 then 1 else 2").contains(&"FAI3001".to_owned()));
}

#[test]
fn nested_if_chain() {
    assert_eq!(
        ty("let classify n = if n < 0 then 0 - 1 else if n = 0 then 0 else 1", "classify"),
        "Int -> Int"
    );
}

// ---- functions, application, currying --------------------------------------

#[test]
fn curried_application() {
    assert_eq!(ty("let add x y = x + y\nlet z = add 1 2", "z"), "Int");
}

#[test]
fn partial_application() {
    assert_eq!(ty("let add x y = x + y\nlet inc = add 1", "inc"), "Int -> Int");
}

#[test]
fn higher_order_argument() {
    // Applying the parameter `f` makes `app` effect-polymorphic: it forwards
    // whatever effect `f` performs (`'e`) onto its own saturating arrow.
    assert_eq!(ty("let app f x = f x", "app"), "('a -> 'b / 'e) -> 'a -> 'b / 'e");
}

// ── Effect inference (capabilities a body uses) ──────────────────────────────

#[test]
fn pure_function_has_no_effect() {
    assert!(effect_atoms("let id x = x", "id").is_empty());
}

#[test]
fn calling_a_capability_method_incurs_its_effect() {
    let src = indoc! {"
        interface Console = writeLine : String -> Unit / { Console }
        public save : Console -> String -> Unit
        let save c note = c.writeLine note
    "};
    assert_eq!(effect_atoms(src, "save"), vec!["Console".to_owned()]);
}

#[test]
fn a_function_using_two_capabilities_unions_their_effects() {
    // The effect accumulates by union, so distinct capabilities coexist.
    let src = indoc! {"
        interface Console = writeLine : String -> Unit / { Console }
        interface Clock = now : Unit -> Int / { Clock }
        public both : Console -> Clock -> Int
        let both c k =
          let u = c.writeLine \"hi\"
          k.now ()
    "};
    assert_eq!(effect_atoms(src, "both"), vec!["Clock".to_owned(), "Console".to_owned()]);
}

#[test]
fn a_returned_closure_carries_its_latent_effect() {
    // The returned closure `fun x -> f (f x)` carries `f`'s effect on its arrow,
    // so the latent effect is visible in the type, not laundered away.
    assert_eq!(ty("let twice f = fun x -> f (f x)", "twice"), "('a -> 'a / 'e) -> 'a -> 'a / 'e");
}

#[test]
fn correct_effect_annotation_passes() {
    let src = indoc! {"
        interface Console = writeLine : String -> Unit / { Console }
        public save : Console -> String -> Unit / { Console }
        let save c note = c.writeLine note
    "};
    assert!(!codes(src).contains(&"FAI5001".to_owned()));
}

#[test]
fn wrong_effect_annotation_is_an_error() {
    // Declares `{ Clock }` but the body uses `{ Console }`.
    let src = indoc! {"
        interface Console = writeLine : String -> Unit / { Console }
        interface Clock = now : Unit -> Int / { Clock }
        public save : Console -> String -> Unit / { Clock }
        let save c note = c.writeLine note
    "};
    assert!(codes(src).contains(&"FAI5001".to_owned()));
}

#[test]
fn subsumption_unions_effects_through_a_shared_var_combiner() {
    // `run2` shares one effect variable across both function parameters. Passing
    // a console-using and a clock-using closure makes that variable the *union*
    // of their effects (subsumption), rather than rejecting the second one.
    let src = indoc! {"
        interface Console = writeLine : String -> Unit / { Console }
        interface Clock = now : Unit -> Int / { Clock }
        public run2 : (Unit -> 'a / 'e) -> (Unit -> 'b / 'e) -> 'b / 'e
        let run2 f g =
          let a = f ()
          g ()
        public both : Console -> Clock -> Int / { Clock, Console }
        let both c k = run2 (fun u -> c.writeLine \"x\") (fun u -> k.now ())
    "};
    assert!(!codes(src).contains(&"FAI5001".to_owned()), "got {:?}", codes(src));
    assert_eq!(effect_atoms(src, "both"), vec!["Clock".to_owned(), "Console".to_owned()]);
}

#[test]
fn mixed_effect_branches_do_not_unify() {
    // Subsumption applies only at argument positions; everywhere else effects
    // unify strictly. So two closures with *different* concrete effects in the
    // branches of an `if` are a mismatch rather than silently laundered to one of
    // them. A lambda whose body performs both is the way to combine them.
    let src = indoc! {r#"
        let pick b =
          if b then (fun _ -> stdConsole.writeLine "x") else (fun _ -> const () (stdClock.now ()))
    "#};
    let errors = codes(src);
    assert!(!errors.is_empty() && errors.iter().all(|code| code == "FAI3001"), "{errors:?}");
    assert_eq!(span_text(src, "FAI3001"), "(fun _ -> const () (stdClock.now ()))");
}

#[test]
fn matching_effect_branches_share_their_latent_row() {
    let src = indoc! {r#"
        let pick b =
          if b then (fun _ -> stdConsole.writeLine "x") else (fun _ -> stdConsole.writeLine "y")
    "#};
    assert!(codes(src).is_empty());
    assert_eq!(ty(src, "pick"), "Bool -> 'a -> () / { Console }");
}

#[test]
fn malformed_local_let_is_not_a_branch_type_assertion() {
    let src = indoc! {r#"
        let pick b c k =
          if b then fun u -> c.writeLine "x" else fun u -> let t = k.now () in ()
    "#};
    let (db, file) = db1(src);
    let parsed = fai_syntax::parse_module(file.source(&db), file.text(&db));
    let invalid = parsed.diagnostics.iter().find(|d| d.code.as_str() == "FAI1020").unwrap();
    let span = invalid.primary.range();
    assert_eq!(&file.text(&db)[span.start().to_usize()..span.end().to_usize()], "let");
    fai_test_cases::program("syntax", file.text(&db), "parse", ());
}

#[test]
fn over_declared_effect_on_a_pure_body_is_an_error() {
    // Declares `{ Console }` but the body performs no effect.
    let src = indoc! {"
        interface Console = writeLine : String -> Unit / { Console }
        public f : Int -> Int / { Console }
        let f x = x
    "};
    assert!(codes(src).contains(&"FAI5001".to_owned()));
}

#[test]
fn building_a_closure_that_captures_a_capability_is_pure() {
    // The capability-laundering case: a function that only *builds* an effectful
    // closure performs no effect itself; the effect rides the closure's arrow.
    let src = indoc! {"
        interface Console = writeLine : String -> Unit / { Console }
        public makeGreeter : Console -> String -> Unit
        let makeGreeter c = fun name -> c.writeLine name
    "};
    assert!(effect_atoms(src, "makeGreeter").is_empty());
}

#[test]
fn applying_a_non_function_errors() {
    assert!(codes("let x = 1 2").contains(&"FAI3001".to_owned()));
}

#[test]
fn lambda_inference() {
    assert_eq!(ty("let id = fun x -> x", "id"), "'a -> 'a");
}

#[test]
fn lambda_multi_param() {
    assert_eq!(ty("let f = fun x y -> x + y", "f"), "Int -> Int -> Int");
}

// ---- let blocks & locals ---------------------------------------------------

#[test]
fn local_let_chain() {
    assert_eq!(
        ty(
            indoc! {r#"
                let f a =
                  let b = a + 1
                  let c = b + 1
                  c"#},
            "f"
        ),
        "Int -> Int"
    );
}

#[test]
fn local_shadowing_inner_wins() {
    // Inner `x` shadows the parameter; result type follows the inner binding.
    assert_eq!(
        ty(
            indoc! {r#"
                let f x =
                  let x = "s"
                  x"#},
            "f"
        ),
        "'a -> String"
    );
}

#[test]
fn local_let_polymorphism() {
    // A locally-bound identity used at two types.
    clean(indoc! {r#"
        public f : Int -> Bool -> Int
        let f n b =
          let id = fun x -> x
          let a = id n
          let c = id b
          if c then a else a"#});
}

// ---- tuples & patterns -----------------------------------------------------

#[test]
fn tuple_construction() {
    assert_eq!(ty("let p = (1, true, \"x\")", "p"), "Int * Bool * String");
}

#[test]
fn nested_tuple() {
    assert_eq!(ty("let p = (1, (true, \"x\"))", "p"), "Int * (Bool * String)");
}

#[test]
fn tuple_pattern_in_param() {
    assert_eq!(
        ty(
            indoc! {r#"
                public fst : 'a * 'b -> 'a
                let fst p =
                  let (a, b) = p
                  a"#},
            "fst"
        ),
        "'a * 'b -> 'a"
    );
}

#[test]
fn wildcard_pattern() {
    assert_eq!(ty("let f _ = 1", "f"), "'a -> Int");
}

#[test]
fn unit_pattern() {
    assert_eq!(ty("public f : () -> Int\nlet f () = 1", "f"), "() -> Int");
}

// ---- lists -----------------------------------------------------------------

#[test]
fn empty_list_polymorphic() {
    assert_eq!(ty("let xs = []", "xs"), "List 'a");
}

#[test]
fn list_of_ints() {
    assert_eq!(ty("let xs = [1, 2, 3]", "xs"), "List Int");
}

#[test]
fn heterogeneous_list_errors() {
    assert!(codes("let xs = [1, true]").contains(&"FAI3001".to_owned()));
}

#[test]
fn cons_builds_list() {
    assert_eq!(ty("let xs = 1 :: [2, 3]", "xs"), "List Int");
}

#[test]
fn cons_unifies_element_and_list() {
    assert!(codes("let xs = 1 :: [true]").contains(&"FAI3001".to_owned()));
}

// ---- concat (String only) --------------------------------------------------

#[test]
fn concat_is_string() {
    assert_eq!(ty("let s = \"a\" ++ \"b\"", "s"), "String");
}

#[test]
fn concat_on_int_errors() {
    assert!(codes("let s = 1 ++ 2").contains(&"FAI3001".to_owned()));
}

// ---- pipe & compose --------------------------------------------------------

#[test]
fn pipe_threads_value() {
    assert_eq!(ty("let inc x = x + 1\nlet y = 1 |> inc", "y"), "Int");
}

#[test]
fn compose_builds_function() {
    assert_eq!(ty("let inc x = x + 1\nlet f = inc >> inc", "f"), "Int -> Int");
}

// ---- deep (contravariant, under-arrow) subsumption -------------------------

#[test]
fn deep_subsumption_under_a_nested_arrow() {
    // A maker returning a pure function is accepted where one returning a
    // Console-or-less function is expected: the nested arrow's `{} ⊆ { Console }`.
    let src = indoc! {"
        public interface Console = writeLine : String -> Unit / { Console }
        public run : (Unit -> (Int -> Unit / { Console })) -> Unit
        let run maker = ()
        public pureMaker : Unit -> (Int -> Unit)
        let pureMaker u = fun n -> ()
        public useIt : Unit
        let useIt = run pureMaker
    "};
    assert!(codes(src).is_empty(), "got {:?}", codes(src));
}

#[test]
fn deep_subsumption_is_contravariant_in_a_parameter() {
    // A handler that accepts a Console callback can be used where one accepting a
    // pure callback is expected (it accepts pure callbacks too: `{} ⊆ { Console }`
    // on the contravariant callback).
    let src = indoc! {"
        public interface Console = writeLine : String -> Unit / { Console }
        public runHandler : ((Int -> Unit) -> Unit) -> Unit
        let runHandler h = ()
        public consoleHandler : (Int -> Unit / { Console }) -> Unit
        let consoleHandler cb = ()
        public useIt : Unit
        let useIt = runHandler consoleHandler
    "};
    assert!(codes(src).is_empty(), "got {:?}", codes(src));
}

#[test]
fn deep_subsumption_rejects_an_under_demanding_handler() {
    // The contravariant direction the other way: a handler that accepts only pure
    // callbacks cannot stand in for one that must accept a Console callback.
    let src = indoc! {"
        public interface Console = writeLine : String -> Unit / { Console }
        public runHandler : ((Int -> Unit / { Console }) -> Unit) -> Unit
        let runHandler h = ()
        public pureHandler : (Int -> Unit) -> Unit
        let pureHandler cb = ()
        public useIt : Unit
        let useIt = runHandler pureHandler
    "};
    assert!(codes(src).contains(&"FAI3001".to_owned()), "got {:?}", codes(src));
}

#[test]
fn deep_subsumption_still_rejects_effectful_where_pure_required() {
    // The key guarantee survives: a Console-using function is rejected where a
    // pure one is required.
    let src = indoc! {"
        public interface Console = writeLine : String -> Unit / { Console }
        public needsPure : (Int -> Unit) -> Unit
        let needsPure f = ()
        public bad : Console -> Unit
        let bad c = needsPure (fun n -> c.writeLine \"x\")
    "};
    assert!(codes(src).contains(&"FAI3001".to_owned()), "got {:?}", codes(src));
}

#[test]
fn deep_subsumption_unions_effects_inside_a_tuple() {
    // Two differently-effecting functions inside a tuple flow into one shared
    // effect variable and union (covariant tuple element).
    let src = indoc! {"
        public interface Console = writeLine : String -> Unit / { Console }
        public interface Clock = now : Unit -> Int / { Clock }
        public bothInTuple : ((Unit -> 'a / 'e) * (Unit -> 'b / 'e)) -> Unit / 'e
        let bothInTuple pair = ()
        public useIt : Console -> Clock -> Unit / { Clock, Console }
        let useIt c k = bothInTuple ((fun u -> c.writeLine \"x\"), (fun u -> k.now ()))
    "};
    assert!(codes(src).is_empty(), "got {:?}", codes(src));
    assert_eq!(effect_atoms(src, "useIt"), vec!["Clock".to_owned(), "Console".to_owned()]);
}

#[test]
fn deep_subsumption_through_a_list_element() {
    // A list of pure functions is accepted where a list of Console-or-less
    // functions is expected (covariant list element).
    let src = indoc! {"
        public interface Console = writeLine : String -> Unit / { Console }
        public runAll : List (Int -> Unit / { Console }) -> Unit
        let runAll fs = ()
        public pures : List (Int -> Unit)
        let pures = [fun n -> (), fun n -> ()]
        public useIt : Unit
        let useIt = runAll pures
    "};
    assert!(codes(src).is_empty(), "got {:?}", codes(src));
}

// ---- required signatures & mismatches --------------------------------------

#[test]
fn private_no_signature_is_fine() {
    clean("let helper x = x + 1");
}

#[test]
fn public_without_signature_errors() {
    assert!(codes("public let f x = x").contains(&"FAI3003".to_owned()));
}

#[test]
fn internal_without_signature_errors() {
    // An exported tier (`internal`, like `public`) requires an explicit signature.
    assert!(codes("internal let f x = x").contains(&"FAI3003".to_owned()));
}

#[test]
fn internal_with_signature_is_clean() {
    clean("internal f : Int -> Int\nlet f x = x + 1");
}

#[test]
fn signature_too_general_is_mismatch() {
    // Declared polymorphic but body forces Int.
    assert!(codes("public f : 'a -> 'a\nlet f x = x + 1").contains(&"FAI3004".to_owned()));
}

#[test]
fn signature_correct_is_clean() {
    clean("public f : Int -> Int\nlet f x = x + 1");
}

#[test]
fn signature_polymorphic_matches() {
    clean("public id : 'a -> 'a\nlet id x = x");
}

// ---- unknown type & field access -------------------------------------------

#[test]
fn unknown_type_constructor_errors() {
    assert!(codes("public f : Foo -> Int\nlet f x = 1").contains(&"FAI3008".to_owned()));
}

#[test]
fn record_field_access_infers_open_row() {
    assert_eq!(ty("let f r = r.field", "f"), "{ field : 'a | _ } -> 'a");
    assert!(codes("let f r = r.field").is_empty());
}

// ---- contracts -------------------------------------------------------------

#[test]
fn example_must_be_bool() {
    assert!(codes("public n : Int\nlet n = 1\nexample: n + 1").contains(&"FAI3007".to_owned()));
}

#[test]
fn forall_binders_are_typed_from_use() {
    clean("public f : Int -> Int\nlet f x = x\nforall n: f n = f n");
}

#[test]
fn duplicate_forall_binder_errors() {
    assert!(
        codes("public f : Int -> Int\nlet f x = x\nforall n n: f n = f n")
            .contains(&"FAI2011".to_owned())
    );
}

// ---- occurs ----------------------------------------------------------------

#[test]
fn self_application_occurs_check() {
    assert!(codes("let f x = x x").contains(&"FAI3002".to_owned()));
}

#[test]
fn occurs_check_span_points_at_self_application() {
    // Pins the occurs-check location so a future change to the occurs walk that
    // shifts which expression it blames fails here (the span comes from the
    // application's `unify_at` site, not the occurs internals).
    assert_eq!(span_text("let f x = x x", "FAI3002"), "x x");
}

#[test]
fn type_mismatch_span_points_at_the_expression() {
    // Pins the type-mismatch location for a representative arithmetic mismatch.
    assert_eq!(span_text("let x = 1 + true", "FAI3001"), "1 + true");
}

// ---- determinism -----------------------------------------------------------

#[test]
fn inference_is_deterministic() {
    let src = "let f g x = g (g x)\nlet h a b = if a then b else b";
    let first = ty(src, "f");
    for _ in 0..5 {
        assert_eq!(ty(src, "f"), first);
    }
}
