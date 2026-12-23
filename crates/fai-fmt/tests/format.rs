//! Formatter golden snapshots, idempotence, and property tests.

use fai_span::SourceId;
use fai_syntax::ast::{
    ExprId, ExprKind, Item, ItemKind, LetStmt, Module, PatId, PatKind, RowTail, TypeId, TypeKind,
};
use fai_syntax::{ItemTree, TokenKind, build_item_tree, parse_module};
use indoc::indoc;
use proptest::prelude::*;
use proptest::test_runner::FileFailurePersistence;

fn fmt(src: &str) -> String {
    let parsed = parse_module(SourceId::new(0), src);
    formatted(&parsed, src)
}

fn formatted(parsed: &fai_syntax::Parsed, src: &str) -> String {
    let text = fai_fmt::format(&parsed.module, &parsed.comments, src);
    fai_test_cases::value("format", src, "", text)
}

#[test]
fn imports_preserve_aliases_comments_and_public_reexports() {
    let source = "module App\n// chosen\npublic import json.Json as J // tail\n(* next *)\nimport tools.Tool\nlet value=1\n";
    let formatted = comments_roundtrip(source);
    assert!(formatted.contains("public import json.Json as J // tail"), "{formatted}");
    assert_eq!(
        build_item_tree(&parse_module(SourceId::new(0), source).module),
        build_item_tree(&parse_module(SourceId::new(0), &formatted).module)
    );
}

#[test]
fn comments_inside_import_paths_are_retained() {
    comments_roundtrip("module App\nimport json.(* keep *) Json\nlet value = 1\n");
}

#[track_caller]
fn comments_roundtrip(src: &str) -> String {
    let before = parse_module(SourceId::new(0), src);
    assert!(before.diagnostics.is_empty(), "{:?}", before.diagnostics);
    let out = fmt(src);
    let after = parse_module(SourceId::new(0), &out);
    assert!(after.diagnostics.is_empty(), "{out}\n{:?}", after.diagnostics);
    let contents = |parsed: &fai_syntax::Parsed, source: &str| {
        let mut texts: Vec<_> = parsed
            .comments
            .iter()
            .map(|c| {
                source[c.range.start().to_usize()..c.range.end().to_usize()].trim_end().to_owned()
            })
            .collect();
        texts.sort();
        texts
    };
    assert_eq!(contents(&before, src), contents(&after, &out), "{out}");
    assert_eq!(shape(&before.module), shape(&after.module), "{out}");
    assert_eq!(fmt(&out), out, "formatting must be idempotent");
    out
}

#[test]
fn leading_list_element_comment_survives() {
    let out = comments_roundtrip("module M\nlet xs = [\n  // first🌍\n  1, 2\n]\n");
    assert!(out.contains("// first🌍\n"));
}

#[test]
fn trailing_list_comment_does_not_swallow_the_comma() {
    let out = comments_roundtrip("module M\nlet xs = [1, // first\n  2]\n");
    assert!(out.contains("1, // first\n"), "{out}");
}

#[test]
fn final_array_comment_does_not_swallow_the_delimiter() {
    comments_roundtrip("module M\nlet xs = [| 1, 2 // last\n|]\n");
}

#[test]
fn tuple_element_comments_roundtrip() {
    comments_roundtrip("module M\nlet pair = (1, // left\n  (* right *) 2)\n");
}

#[test]
fn comments_follow_sorted_record_fields() {
    comments_roundtrip("module M\nlet record = { z = 1, // z\n  // a\n  a = 2 }\n");
}

#[test]
fn comments_survive_local_bindings_and_tail_blocks() {
    comments_roundtrip(
        "module M\nlet run u =\n  // local\n  let value = 1 // initializer\n  // tail\n  value\n",
    );
}

#[test]
fn comments_survive_both_conditional_branches() {
    comments_roundtrip(
        "module M\nlet value =\n  if true then\n    // yes\n    1\n  else\n    // no\n    2\n",
    );
}

#[test]
fn multiple_trailing_comments_remain_distinct() {
    comments_roundtrip("module M\nlet value = 1 // first\n// second\n// third\n");
}

#[test]
fn multiline_block_comment_contents_survive() {
    comments_roundtrip("module M\nlet xs = [\n  (* 🌍\n  nested (* inner *) *)\n  1, 2]\n");
}

#[test]
fn an_operator_trailing_comment_survives() {
    comments_roundtrip("module M\nlet value = (1 + // sum\n  2)\n");
}

#[test]
fn an_instance_method_body_keeps_its_comments() {
    comments_roundtrip(
        "module M\ninterface I = run : Int -> Int\nlet instance = { I with run x =\n  // body\n  x }\n",
    );
}

#[test]
fn parenthesized_comments_keep_their_attachments() {
    comments_roundtrip("module M\nlet value = (\n  (* first *)\n  1 // last\n)\n");
}

mod comment_proptests {
    use super::*;

    proptest! {
        #[test]
        fn list_comments_preserve_syntax_and_contents(values in prop::collection::vec(-999i32..1000, 1..20)) {
            let mut source = "module M\nlet xs = [\n".to_owned();
            for (i, value) in values.iter().enumerate() {
                source.push_str(&format!("  // before {i}🌍\n  {value}{} // after {i}\n", if i + 1 == values.len() { "" } else { "," }));
            }
            source.push_str("]\n");
            comments_roundtrip(&source);
        }
    }
}

/// Persist proptest counterexamples in a committed, crate-local
/// `proptest-regressions/` directory. proptest's source-parallel default cannot
/// locate a crate root for integration tests, so it would otherwise drop the
/// seeds beside the source file under an awkward name; pinning the path keeps the
/// saved cases tidy and in source control (cargo runs the test with the package
/// root as the working directory).
fn regression_config() -> ProptestConfig {
    if fai_test_cases::enabled() {
        return ProptestConfig { failure_persistence: None, ..ProptestConfig::default() };
    }
    ProptestConfig {
        failure_persistence: Some(Box::new(FileFailurePersistence::Direct(
            "proptest-regressions/format.txt",
        ))),
        ..ProptestConfig::default()
    }
}

/// Formatting an already-formatted program is a no-op.
fn assert_idempotent(src: &str) {
    let once = fmt(src);
    let twice = fmt(&once);
    assert_eq!(once, twice, "fmt is not idempotent\n=== once ===\n{once}\n=== twice ===\n{twice}");
}

#[test]
fn hello() {
    let src = indoc! {r#"
        module Hello
        public main : Runtime -> Unit
        let main runtime =
          runtime.console.writeLine "Hello, Fai!""#};
    insta::assert_snapshot!("hello", fmt(src));
    assert_idempotent(src);
}

#[test]
fn foreign_declaration() {
    // A `foreign` declaration formats canonically — the keyword, the native-symbol
    // string (reproduced verbatim), the name, then `: type` — and is idempotent.
    let src = indoc! {r#"
        module M

        foreign "fai_clock_now" clockNow : Unit -> Int / { Clock }
    "#};
    assert_eq!(fmt(src), src);
    assert_idempotent(src);
}

#[test]
fn qualified_interface_literal_roundtrips() {
    let source = "module M\n\nlet service = { Library.Inner.Service with run x = x }\n";
    assert_eq!(fmt(source), source);
    assert_idempotent(source);
    let parsed = parse_module(SourceId::new(0), source);
    assert!(parsed.diagnostics.is_empty());
    assert!(parsed.module.exprs.iter().any(|expr| matches!(&expr.kind, ExprKind::Instance { name, .. } if name.as_str() == "Library.Inner.Service")));
}

#[test]
fn internal_visibility_formats_and_round_trips() {
    // The `internal` keyword (and `internal opaque`) is emitted like `public` and
    // survives a round trip.
    let src = indoc! {r#"
        module M

        internal helper : Int -> Int
        let helper x = x

        internal opaque type Token =
          | MkToken Int
    "#};
    let out = fmt(src);
    assert!(out.contains("internal helper :"), "keeps the internal keyword:\n{out}");
    assert!(out.contains("internal opaque type Token"), "keeps internal opaque:\n{out}");
    assert_idempotent(src);
}

#[test]
fn conformance_nested_qualified_and_as_patterns() {
    // Each snippet must format idempotently and preserve its parsed shape (so
    // formatting never drops or reshapes nested modules, qualified types, deep
    // nesting, or as-patterns).
    let corpus = [
        // Qualified type in a public signature, referencing a nested type.
        indoc! {r#"
            module M

            module Geo =
              public type Shape =
                | Circle Float
                | Rect Float Float

            public mk : Float -> Geo.Shape
            let mk r = Geo.Circle r
        "#},
        // Modules nested two deep.
        indoc! {r#"
            module M

            module A =
              module B =
                public seven : Int
                let seven = 7
        "#},
        // As-patterns over tuples, cons, and or-patterns.
        indoc! {r#"
            module M

            let f p =
              match p with
              | (a, b) as both -> both
              | other -> other

            let g xs =
              match xs with
              | x :: rest as whole -> whole
              | [] -> xs
        "#},
    ];
    for src in corpus {
        assert_idempotent(src);
        let before = parse_module(SourceId::new(0), src);
        let after = parse_module(SourceId::new(0), &fmt(src));
        assert!(after.diagnostics.is_empty(), "reformatted source must parse: {src}");
        assert_eq!(shape(&before.module), shape(&after.module), "formatting changed shape: {src}");
    }
}

#[test]
fn as_patterns() {
    let src = indoc! {r#"
        module M

        let f xs =
          match xs with
          | x :: rest as whole -> whole
          | [] -> xs"#};
    insta::assert_snapshot!("as_patterns", fmt(src));
    assert_idempotent(src);
}

#[test]
fn nested_modules() {
    let src = indoc! {r#"
        module M

        module Inner =
          let pi = 3
          let square x = x * x

        public area : Int -> Int
        let area r = Inner.pi * Inner.square r"#};
    insta::assert_snapshot!("nested_modules", fmt(src));
    assert_idempotent(src);
    // Formatting preserves the parsed shape (including the nesting).
    let before = parse_module(SourceId::new(0), src);
    let after = parse_module(SourceId::new(0), &fmt(src));
    assert_eq!(shape(&before.module), shape(&after.module));
    assert!(after.diagnostics.is_empty());
}

#[test]
fn signatures_and_operators() {
    let src = indoc! {r#"
        module Basics
        public add : Int -> Int -> Int
        let add x y = x + y
        let ratio = 3.0 / 2.0
        let isEven = count % 2 = 0"#};
    insta::assert_snapshot!("basics", fmt(src));
    assert_idempotent(src);
}

#[test]
fn pipes_collapse_when_they_fit() {
    let src = indoc! {r#"
        module Funcs
        public describe : Int -> String
        let describe n =
          n
          |> inc
          |> Int.toString"#};
    insta::assert_snapshot!("pipes", fmt(src));
    assert_idempotent(src);
}

#[test]
fn local_let_block() {
    let src = indoc! {r#"
        module Locals
        public hypotenuse : Float -> Float -> Float
        let hypotenuse a b =
          let a2 = a * a
          let b2 = b * b
          sqrt (a2 + b2)"#};
    insta::assert_snapshot!("locals", fmt(src));
    assert_idempotent(src);
}

#[test]
fn if_else_chain_collapses_when_it_fits() {
    let src = indoc! {r#"
        module Locals
        public classify : Int -> String
        let classify n =
          if n < 0 then "negative"
          else if n = 0 then "zero"
          else "positive""#};
    insta::assert_snapshot!("classify", fmt(src));
    assert_idempotent(src);
}

#[test]
fn multiline_if_when_it_does_not_fit() {
    let src = indoc! {r#"
        module M
        let f x =
          if someVeryLongCondition x then theFirstRatherLongBranchResult x else theSecondEquallyLongBranchResultValue x"#};
    insta::assert_snapshot!("multiline_if", fmt(src));
    assert_idempotent(src);
}

#[test]
fn tuples_lists_and_contracts() {
    let src = indoc! {r#"
        module Tuples
        public divMod : Int -> Int -> Int * Int
        let divMod a b = (a / b, a % b)
        example: divMod 7 3 = (2, 1)
        let xs = [1, 2, 3]
        public swap : 'a * 'b -> 'b * 'a
        let swap pair =
          let (x, y) = pair
          (y, x)"#};
    insta::assert_snapshot!("tuples", fmt(src));
    assert_idempotent(src);
}

#[test]
fn comments_doc_leading_and_trailing() {
    let src = indoc! {r#"
        module Comments
        // a standalone note
        /// Doc for answer.
        public answer : Int
        let answer = 42 // the trailing answer"#};
    insta::assert_snapshot!("comments", fmt(src));
    assert_idempotent(src);
}

#[test]
fn trailing_comment_on_local_let_survives() {
    // Exercises the expression-trailing attachment path end to end.
    let src = indoc! {r#"
        module M
        let f =
          let a = 1 // keep me
          a"#};
    let out = fmt(src);
    assert!(out.contains("let a = 1 // keep me"), "comment dropped:\n{out}");
    assert_idempotent(src);
}

#[test]
fn messy_input_is_canonicalized() {
    // Extra blank lines and odd spacing collapse to the canonical layout.
    let src = "module M\n\n\n\nlet    x=1\n\n\n\nlet y   =   2";
    insta::assert_snapshot!("messy", fmt(src));
    assert_idempotent(src);
}

mod format_proptests {
    use super::*;

    proptest! {
        #![proptest_config(regression_config())]

        /// Formatting arbitrary input never panics.
        #[test]
        fn format_never_panics(input in any::<String>()) {
            let parsed = parse_module(SourceId::new(0), &input);
            let _ = fai_fmt::format(&parsed.module, &parsed.comments, &input);
        }

        /// Formatting is idempotent on generated bindings.
        #[test]
        fn idempotent_on_generated_bindings(name in "[a-z][a-zA-Z0-9_]*", value in 0u32..100_000) {
            prop_assume!(TokenKind::keyword(&name).is_none());
            let src = format!("module M\nlet {name} = {value}");
            let once = fmt(&src);
            let twice = fmt(&once);
            prop_assert_eq!(once, twice);
        }
    }
}

// --- broader coverage -------------------------------------------------------

fn item_tree_of(src: &str) -> ItemTree {
    build_item_tree(&parse_module(SourceId::new(0), src).module)
}

/// Formatting must be idempotent, reparse cleanly, and preserve the item tree.
fn assert_canonical(src: &str) -> String {
    let once = fmt(src);
    let reparsed = parse_module(SourceId::new(0), &once);
    assert!(reparsed.diagnostics.is_empty(), "fmt output did not reparse cleanly:\n{once}");
    assert_eq!(fmt(&once), once, "fmt is not idempotent:\n{once}");
    assert_eq!(
        item_tree_of(src),
        build_item_tree(&reparsed.module),
        "fmt changed the item tree:\n{once}"
    );
    once
}

/// Formatting `src` canonically produces output containing `needle`.
#[track_caller]
fn formats_with(src: &str, needle: &str) {
    let out = assert_canonical(src);
    assert!(out.contains(needle), "missing `{needle}` in:\n{out}");
}

#[test]
fn arithmetic_operators_spaced() {
    formats_with("module M\nlet a = w - x * y / z % p", "w - x * y / z % p");
}

#[test]
fn array_literal_canonical_spacing() {
    // Inner spaces and comma-spacing are normalized to `[| a, b, c |]`.
    formats_with("module M\nlet a = [|1,2,3|]", "[| 1, 2, 3 |]");
}

#[test]
fn empty_array_literal_has_no_inner_space() {
    formats_with("module M\nlet a = Array.length [|  |]", "[||]");
}

#[test]
fn nested_array_literal_formats() {
    formats_with("module M\nlet a = [| [|1|], [|2|] |]", "[| [| 1 |], [| 2 |] |]");
}

#[test]
fn arrow_effect_closed_is_canonical() {
    formats_with(
        "module M\npublic save : String -> Unit / { Console }\nlet save x = x",
        "save : String -> Unit / { Console }",
    );
}

#[test]
fn arrow_effect_atoms_are_sorted() {
    formats_with(
        "module M\npublic f : Unit -> Unit / { FileSystem, Console }\nlet f x = x",
        "f : Unit -> Unit / { Console, FileSystem }",
    );
}

#[test]
fn arrow_effect_lone_variable_is_canonical() {
    formats_with(
        "module M\npublic compose2 : ('a -> 'b / 'e) -> ('b -> 'c / 'e) -> 'a -> 'c / 'e\nlet compose2 f g x = g (f x)",
        "compose2 : ('a -> 'b / 'e) -> ('b -> 'c / 'e) -> 'a -> 'c / 'e",
    );
}

#[test]
fn arrow_effect_empty_normalizes_to_bare() {
    // `/ {}` is the pure effect and is dropped by the canonical formatter.
    let out = assert_canonical("module M\npublic a : Int -> Int / {}\nlet a x = x");
    assert!(out.contains("a : Int -> Int\n"), "expected bare arrow in:\n{out}");
}

#[test]
fn arrow_effect_lone_named_tail_normalizes_to_sugar() {
    // `/ { | 'r }` canonicalizes to the lone-variable sugar `/ 'r`.
    let out = assert_canonical("module M\npublic c : Int -> Int / { | 'r }\nlet c x = x");
    assert!(out.contains("c : Int -> Int / 'r"), "expected `/ 'r` sugar in:\n{out}");
}

#[test]
fn interface_effect_argument_is_canonical() {
    formats_with(
        "module M\npublic run : Logger { Console } -> Unit\nlet run l = ()",
        "run : Logger { Console } -> Unit",
    );
}

#[test]
fn interface_effect_argument_atoms_are_sorted() {
    formats_with(
        "module M\npublic run : Logger { FileSystem, Console } -> Unit\nlet run l = ()",
        "run : Logger { Console, FileSystem } -> Unit",
    );
}

#[test]
fn interface_effect_argument_with_tail_is_canonical() {
    formats_with(
        "module M\npublic run : Logger { Console | 'e } -> Unit\nlet run l = ()",
        "run : Logger { Console | 'e } -> Unit",
    );
}

#[test]
fn cons_and_concat_spaced() {
    formats_with("module M\nlet b = c ++ d :: e", "c ++ d :: e");
}

#[test]
fn boolean_operators_spaced() {
    formats_with("module M\nlet c = p && q || r", "p && q || r");
}

#[test]
fn equality_spaced() {
    formats_with("module M\nlet d = a = b", "a = b");
}

#[test]
fn inequality_spaced() {
    formats_with("module M\nlet e = a <> b", "a <> b");
}

#[test]
fn less_equal_spaced() {
    formats_with("module M\nlet g = a <= b", "a <= b");
}

#[test]
fn greater_equal_spaced() {
    formats_with("module M\nlet i = a >= b", "a >= b");
}

#[test]
fn compose_spaced() {
    formats_with("module M\nlet j = f >> g", "f >> g");
}

#[test]
fn pipe_spaced() {
    formats_with("module M\nlet k = x |> f", "x |> f");
}

#[test]
fn parens_are_preserved_and_not_invented() {
    assert!(assert_canonical("module M\nlet x = a + b * c").contains("let x = a + b * c"));
    assert!(assert_canonical("module M\nlet x = (a + b) * c").contains("let x = (a + b) * c"));
    assert!(assert_canonical("module M\nlet x = a - (b - c)").contains("let x = a - (b - c)"));
    assert!(assert_canonical("module M\nlet x = ((a))").contains("let x = ((a))"));
}

#[test]
fn unary_minus_and_negatives() {
    assert!(assert_canonical("module M\nlet x = -a * b").contains("-a * b"));
    assert!(assert_canonical("module M\nlet y = f (-3)").contains("f (-3)"));
    assert!(assert_canonical("module M\nlet z = 0 - n").contains("0 - n"));
}

#[test]
fn hex_literal_verbatim() {
    formats_with("module M\nlet a = 0xFF", "= 0xFF");
}

#[test]
fn underscore_decimal_verbatim() {
    formats_with("module M\nlet b = 1_000", "= 1_000");
}

#[test]
fn char_literal_verbatim() {
    formats_with("module M\nlet c = 'a'", "= 'a'");
}

#[test]
fn char_escape_literals_are_preserved() {
    formats_with("module M\nlet c = '\\n'", "= '\\n'");
    formats_with("module M\nlet c = '\\t'", "= '\\t'");
    formats_with("module M\nlet c = '\\''", "= '\\''");
    formats_with("module M\nlet c = '\\\\'", "= '\\\\'");
}

#[test]
fn char_unicode_escape_is_preserved() {
    formats_with("module M\nlet c = '\\u{1F600}'", "= '\\u{1F600}'");
}

#[test]
fn multibyte_char_literal_is_preserved() {
    formats_with("module M\nlet c = '😀'", "= '😀'");
}

#[test]
fn char_patterns_are_preserved() {
    let src = "module M\nlet f c =\n  match c with\n  | 'a' -> 1\n  | '\\n' -> 2\n  | _ -> 0\n";
    let out = assert_canonical(src);
    assert!(out.contains("| 'a' -> 1"), "out:\n{out}");
    assert!(out.contains("| '\\n' -> 2"), "out:\n{out}");
}

#[test]
fn float_literal_verbatim() {
    formats_with("module M\nlet d = 3.0", "= 3.0");
}

#[test]
fn string_literal_verbatim() {
    formats_with("module M\nlet e = \"hi\"", "= \"hi\"");
}

#[test]
fn string_escapes_are_preserved() {
    let out = assert_canonical("module M\nlet s = \"a\\nb\"");
    assert!(out.contains("let s = \"a\\nb\""), "out:\n{out}");
}

#[test]
fn type_signatures_format() {
    assert!(
        assert_canonical("module M\npublic f : Int -> Int -> Int\nlet f a b = a")
            .contains("public f : Int -> Int -> Int")
    );
    assert!(
        assert_canonical("module M\npublic g : 'a * 'b -> 'b * 'a\nlet g p = p")
            .contains("public g : 'a * 'b -> 'b * 'a")
    );
    assert!(
        assert_canonical("module M\npublic h : ('a -> 'b) -> List 'a -> List 'b\nlet h f = f")
            .contains("public h : ('a -> 'b) -> List 'a -> List 'b")
    );
}

#[test]
fn single_line_union_is_normalized_to_canonical_form() {
    // A union written without a leading pipe reformats to the canonical
    // multi-line form, reparses cleanly, and preserves the item tree (so it is
    // semantically the same declaration as the leading-pipe spelling).
    let out = assert_canonical("module M\ntype T = A | B");
    assert!(out.contains("type T =\n  | A\n  | B"), "got:\n{out}");
}

#[test]
fn opaque_type_keyword_is_formatted_and_preserved() {
    // The `opaque` marker prints after `public` and survives a reformat (the
    // structure check in `assert_canonical` also verifies the item tree).
    let union = assert_canonical("module M\npublic opaque type T =\n  | MkT Int\n");
    assert!(union.contains("public opaque type T =\n  | MkT Int"), "got:\n{union}");
    let alias = assert_canonical("module M\npublic opaque type Id = Int\n");
    assert!(alias.contains("public opaque type Id = Int"), "got:\n{alias}");
}

#[test]
fn lambda_forms() {
    assert!(assert_canonical("module M\nlet a = fun x -> x").contains("fun x -> x"));
    assert!(
        assert_canonical("module M\nlet b = fun acc x -> acc + x").contains("fun acc x -> acc + x")
    );
    assert!(assert_canonical("module M\nlet c = fun (x, y) -> x").contains("fun (x, y) -> x"));
}

#[test]
fn field_access_and_application() {
    assert!(assert_canonical("module M\nlet a = r.x.y").contains("r.x.y"));
    assert!(assert_canonical("module M\nlet b = f (g x) y").contains("f (g x) y"));
}

#[test]
fn collections_and_unit() {
    assert!(assert_canonical("module M\nlet a = [(1, 2), (3, 4)]").contains("[(1, 2), (3, 4)]"));
    assert!(assert_canonical("module M\nlet b = ()").contains("let b = ()"));
    assert!(assert_canonical("module M\nlet c = []").contains("let c = []"));
}

#[test]
fn block_comment_leads_an_item() {
    assert!(assert_canonical("module M\n(* a note *)\nlet x = 1").contains("(* a note *)"));
}

#[test]
fn trailing_comment_on_a_signature() {
    let out = assert_canonical("module M\npublic f : Int // sig note\nlet f = 1");
    assert!(out.contains("public f : Int // sig note"), "out:\n{out}");
}

#[test]
fn aligned_trailing_comment_collapses_to_one_space() {
    let out = assert_canonical("module M\nlet x = 3        // aligned");
    assert!(out.contains("let x = 3 // aligned"), "out:\n{out}");
}

#[test]
fn comment_only_module_keeps_the_comment() {
    assert!(assert_canonical("module M\n// lonely").contains("// lonely"));
}

#[test]
fn contracts_stay_in_the_binding_group() {
    let out = assert_canonical(indoc! {r#"
        module M
        public f : Int
        let f = 1
        example: f = 1
        forall x: f = x"#});
    assert!(
        out.contains("public f : Int\nlet f = 1\nexample: f = 1\nforall x: f = x"),
        "contracts were split from the binding:\n{out}",
    );
}

#[test]
fn distinct_bindings_get_a_blank_line() {
    assert!(assert_canonical("module M\nlet a = 1\nlet b = 2").contains("let a = 1\n\nlet b = 2"));
}

#[test]
fn equivalent_inputs_format_identically() {
    assert_eq!(fmt("module M\nlet x = a + b"), fmt("module M\n\n\nlet   x   =   a+b"));
}

mod canonical_proptests {
    use super::*;

    proptest! {
        #![proptest_config(regression_config())]

        /// fmt output of a generated program reparses cleanly and is idempotent.
        #[test]
        fn generated_program_is_canonical(name in "[a-z][a-zA-Z0-9_]*", a in 0u32..1000, b in 0u32..1000) {
            prop_assume!(TokenKind::keyword(&name).is_none());
            let src = format!("module M\nlet {name} = {a} + {b} * {a}");
            let once = fmt(&src);
            let reparsed = parse_module(SourceId::new(0), &once);
            prop_assert!(reparsed.diagnostics.is_empty());
            prop_assert_eq!(fmt(&once), once);
            prop_assert_eq!(item_tree_of(&src), build_item_tree(&reparsed.module));
        }
    }
}

// --- structural round-trip (span-free shape) --------------------------------
//
// `item_tree_of` only captures top-level names/kinds; it cannot see whether a
// *body* survives formatting. `shape` renders the entire tree to a span-free
// S-expression, so comparing `shape(parse(src))` with `shape(parse(fmt(src)))`
// proves the formatter preserves every node, nesting, operator, and literal.
//
// A `Block` whose only content is its tail is semantically that tail: the
// formatter collapses `let f =\n  x` to `let f = x` and re-expands a body when
// it must break, so tail-only blocks are normalized away on both sides of the
// comparison (they are the one intended, sound shape change).

fn shape(m: &Module) -> String {
    let mut out = format!("module {:?}", m.name.map(|s| s.as_str()));
    for &id in &m.roots {
        out.push('\n');
        out.push_str(&shape_item(m, &m.items[id.index()]));
    }
    out
}

fn shape_item(m: &Module, item: &Item) -> String {
    match &item.kind {
        ItemKind::Signature { visibility, name, ty } => {
            format!("(sig {visibility:?} {} {})", name.as_str(), shape_type(m, *ty))
        }
        ItemKind::Binding { visibility, name, params, body } => format!(
            "(let {visibility:?} {} [{}] {})",
            name.as_str(),
            shape_pats(m, params),
            shape_expr(m, *body),
        ),
        ItemKind::Foreign { visibility, symbol, name, ty } => format!(
            "(foreign {visibility:?} {} {} {})",
            symbol.as_str(),
            name.as_str(),
            shape_type(m, *ty),
        ),
        ItemKind::Type { visibility, opaque, name, params, def } => {
            let ps = params.iter().map(|p| p.as_str()).collect::<Vec<_>>().join(" ");
            let op = if *opaque { " opaque" } else { "" };
            let body = match def {
                fai_syntax::ast::TypeDef::Alias(ty) => format!("(alias {})", shape_type(m, *ty)),
                fai_syntax::ast::TypeDef::Union(variants) => {
                    let vs = variants
                        .iter()
                        .map(|v| {
                            let fs = v
                                .fields
                                .iter()
                                .map(|f| shape_type(m, *f))
                                .collect::<Vec<_>>()
                                .join(" ");
                            format!("(variant {} [{}])", v.name.as_str(), fs)
                        })
                        .collect::<Vec<_>>()
                        .join(" ");
                    format!("(union {vs})")
                }
            };
            format!("(type {visibility:?}{op} {} [{}] {})", name.as_str(), ps, body)
        }
        ItemKind::Interface { visibility, name, params, methods } => {
            let ps = params.iter().map(|p| p.as_str()).collect::<Vec<_>>().join(" ");
            let ms = methods
                .iter()
                .map(|meth| format!("({} : {})", meth.name.as_str(), shape_type(m, meth.ty)))
                .collect::<Vec<_>>()
                .join(" ");
            format!("(interface {visibility:?} {} [{}] [{}])", name.as_str(), ps, ms)
        }
        ItemKind::Example { body } => format!("(example {})", shape_expr(m, *body)),
        ItemKind::Forall { binders, body } => {
            format!("(forall [{}] {})", shape_pats(m, binders), shape_expr(m, *body))
        }
        ItemKind::Module { name, body } => {
            let children = body
                .iter()
                .map(|&id| shape_item(m, &m.items[id.index()]))
                .collect::<Vec<_>>()
                .join(" ");
            format!("(module {} [{children}])", name.as_str())
        }
        ItemKind::Error => "(item-error)".to_owned(),
    }
}

fn shape_op(m: &Module, op: ExprId) -> &str {
    match &m.expr(op).kind {
        ExprKind::Var(s) => s.as_str(),
        _ => "?",
    }
}

fn shape_expr(m: &Module, id: ExprId) -> String {
    match &m.expr(id).kind {
        ExprKind::Int(s) => format!("(int {})", s.as_str()),
        ExprKind::Float(s) => format!("(float {})", s.as_str()),
        ExprKind::String(s) => format!("(string {})", s.as_str()),
        ExprKind::Char(s) => format!("(char {})", s.as_str()),
        ExprKind::Var(s) => format!("(var {})", s.as_str()),
        ExprKind::Unit => "(unit)".to_owned(),
        ExprKind::App { func, arg } => {
            format!("(app {} {})", shape_expr(m, *func), shape_expr(m, *arg))
        }
        ExprKind::Infix { op, lhs, rhs } => {
            format!("(infix {} {} {})", shape_op(m, *op), shape_expr(m, *lhs), shape_expr(m, *rhs))
        }
        ExprKind::Prefix { op, operand } => {
            format!("(prefix {} {})", shape_op(m, *op), shape_expr(m, *operand))
        }
        ExprKind::If { cond, then_branch, else_branch } => format!(
            "(if {} {} {})",
            shape_expr(m, *cond),
            shape_expr(m, *then_branch),
            shape_expr(m, *else_branch),
        ),
        ExprKind::Lambda { params, body } => {
            format!("(fun [{}] {})", shape_pats(m, params), shape_expr(m, *body))
        }
        ExprKind::Block { stmts, tail } if stmts.is_empty() => shape_expr(m, *tail),
        ExprKind::Block { stmts, tail } => format!(
            "(block [{}] {})",
            stmts.iter().map(|s| shape_stmt(m, s)).collect::<Vec<_>>().join(" "),
            shape_expr(m, *tail),
        ),
        ExprKind::Field { base, field } => {
            format!("(field {} {})", shape_expr(m, *base), field.as_str())
        }
        ExprKind::Paren(inner) => format!("(paren {})", shape_expr(m, *inner)),
        ExprKind::Tuple(xs) => format!("(tuple {})", shape_exprs(m, xs)),
        ExprKind::List(xs) => format!("(list {})", shape_exprs(m, xs)),
        ExprKind::Array(xs) => format!("(array {})", shape_exprs(m, xs)),
        ExprKind::Match { scrutinee, arms } => {
            let arms = arms
                .iter()
                .map(|a| format!("({} -> {})", shape_pat(m, a.pat), shape_expr(m, a.body)))
                .collect::<Vec<_>>()
                .join(" ");
            format!("(match {} [{}])", shape_expr(m, *scrutinee), arms)
        }
        ExprKind::Record(fields) => {
            let mut order: Vec<_> = fields.iter().collect();
            order.sort_by(|a, b| a.name.as_str().cmp(b.name.as_str()));
            let fs = order
                .iter()
                .map(|f| format!("{} = {}", f.name.as_str(), shape_expr(m, f.value)))
                .collect::<Vec<_>>()
                .join(", ");
            format!("(record [{fs}])")
        }
        ExprKind::RecordUpdate { base, fields } => {
            let mut order: Vec<_> = fields.iter().collect();
            order.sort_by(|a, b| a.name.as_str().cmp(b.name.as_str()));
            let fs = order
                .iter()
                .map(|f| format!("{} = {}", f.name.as_str(), shape_expr(m, f.value)))
                .collect::<Vec<_>>()
                .join(", ");
            format!("(update {} [{fs}])", shape_expr(m, *base))
        }
        ExprKind::Instance { name, methods } => {
            let mut order: Vec<_> = methods.iter().collect();
            order.sort_by(|a, b| a.name.as_str().cmp(b.name.as_str()));
            let ms = order
                .iter()
                .map(|meth| {
                    format!(
                        "({} [{}] {})",
                        meth.name.as_str(),
                        shape_pats(m, &meth.params),
                        shape_expr(m, meth.body)
                    )
                })
                .collect::<Vec<_>>()
                .join(", ");
            format!("(instance {} [{ms}])", name.as_str())
        }
        ExprKind::Error => "(expr-error)".to_owned(),
    }
}

fn shape_exprs(m: &Module, ids: &[ExprId]) -> String {
    ids.iter().map(|id| shape_expr(m, *id)).collect::<Vec<_>>().join(" ")
}

fn shape_stmt(m: &Module, stmt: &LetStmt) -> String {
    format!(
        "(let {} [{}] {})",
        shape_pat(m, stmt.pat),
        shape_pats(m, &stmt.params),
        shape_expr(m, stmt.value),
    )
}

fn shape_pat(m: &Module, id: PatId) -> String {
    match &m.pat(id).kind {
        PatKind::Var(s) => format!("(pvar {})", s.as_str()),
        PatKind::Wildcard => "(pwild)".to_owned(),
        PatKind::Unit => "(punit)".to_owned(),
        PatKind::Tuple(xs) => {
            format!(
                "(ptuple {})",
                xs.iter().map(|p| shape_pat(m, *p)).collect::<Vec<_>>().join(" ")
            )
        }
        PatKind::Paren(inner) => format!("(pparen {})", shape_pat(m, *inner)),
        PatKind::Constructor { name, args } => {
            format!("(pctor {} [{}])", name.as_str(), shape_pats(m, args))
        }
        PatKind::Int(s) => format!("(pint {})", s.as_str()),
        PatKind::Float(s) => format!("(pfloat {})", s.as_str()),
        PatKind::String(s) => format!("(pstring {})", s.as_str()),
        PatKind::Char(s) => format!("(pchar {})", s.as_str()),
        PatKind::Bool(b) => format!("(pbool {b})"),
        PatKind::List(xs) => format!("(plist {})", shape_pats(m, xs)),
        PatKind::Cons { head, tail } => {
            format!("(pcons {} {})", shape_pat(m, *head), shape_pat(m, *tail))
        }
        PatKind::Or(alts) => format!("(por {})", shape_pats(m, alts)),
        PatKind::As { pat, name } => format!("(pas {} {})", shape_pat(m, *pat), name.as_str()),
        PatKind::Record { fields, open } => {
            let mut order: Vec<_> = fields.iter().collect();
            order.sort_by(|a, b| a.name.as_str().cmp(b.name.as_str()));
            let fs = order
                .iter()
                .map(|f| {
                    if f.punned {
                        f.name.as_str().to_owned()
                    } else {
                        format!("{} = {}", f.name.as_str(), shape_pat(m, f.pat))
                    }
                })
                .collect::<Vec<_>>()
                .join(", ");
            format!("(precord [{fs}] open={open})")
        }
        PatKind::Error => "(pat-error)".to_owned(),
    }
}

fn shape_pats(m: &Module, ids: &[PatId]) -> String {
    ids.iter().map(|id| shape_pat(m, *id)).collect::<Vec<_>>().join(" ")
}

fn shape_type(m: &Module, id: TypeId) -> String {
    match &m.ty(id).kind {
        TypeKind::Var(s) => format!("(tvar {})", s.as_str()),
        TypeKind::Con(s) => format!("(tcon {})", s.as_str()),
        TypeKind::App { func, arg } => {
            format!("(tapp {} {})", shape_type(m, *func), shape_type(m, *arg))
        }
        TypeKind::Arrow { from, to, .. } => {
            format!("(tarrow {} {})", shape_type(m, *from), shape_type(m, *to))
        }
        TypeKind::Tuple(xs) => format!(
            "(ttuple {})",
            xs.iter().map(|t| shape_type(m, *t)).collect::<Vec<_>>().join(" "),
        ),
        TypeKind::Record { fields, tail } => {
            let mut order: Vec<_> = fields.iter().collect();
            order.sort_by(|a, b| a.name.as_str().cmp(b.name.as_str()));
            let fs = order
                .iter()
                .map(|f| format!("{} : {}", f.name.as_str(), shape_type(m, f.ty)))
                .collect::<Vec<_>>()
                .join(", ");
            let t = match tail {
                RowTail::Closed => String::new(),
                RowTail::Open => " | _".to_owned(),
                RowTail::Named(r) => format!(" | {}", r.as_str()),
            };
            format!("(trecord [{fs}]{t})")
        }
        TypeKind::EffectRow { labels, tail } => {
            let ls = labels.iter().map(|l| l.as_str()).collect::<Vec<_>>().join(", ");
            let t = match tail {
                RowTail::Closed => String::new(),
                RowTail::Open => " | _".to_owned(),
                RowTail::Named(r) => format!(" | {}", r.as_str()),
            };
            format!("(teffect [{ls}]{t})")
        }
        TypeKind::Unit => "(tunit)".to_owned(),
        TypeKind::Paren(inner) => format!("(tparen {})", shape_type(m, *inner)),
        TypeKind::Error => "(type-error)".to_owned(),
    }
}

/// Parsing, formatting, and reparsing `src` must preserve its structural shape.
/// These cases specifically exercise the block-collapse normalization and the
/// if-break path.
#[track_caller]
fn preserves_structure(src: &str) {
    let before = parse_module(SourceId::new(0), src);
    assert!(before.diagnostics.is_empty(), "sample did not parse: {src}");
    let out = fmt(src);
    let after = parse_module(SourceId::new(0), &out);
    assert!(after.diagnostics.is_empty(), "reformatted output did not parse:\n{out}");
    assert_eq!(shape(&before.module), shape(&after.module), "src: {src}\nout:\n{out}");
}

// --- expressions, blocks, and the if-break path ---

#[test]
fn preserves_bare_let_body() {
    preserves_structure("module M\nlet f =\n  x");
}

#[test]
fn preserves_inline_if() {
    preserves_structure("module M\nlet g x = if c then a else b");
}

#[test]
fn preserves_if_break() {
    preserves_structure(indoc! {r#"
        module M
        let h x =
          if someLongCondition then theFirstResult else theSecondResult"#});
}

#[test]
fn preserves_arithmetic_chain() {
    preserves_structure("module M\nlet a = w - x * y / z % p");
}

#[test]
fn preserves_nested_application() {
    preserves_structure("module M\nlet b = f (g x) (h y)");
}

#[test]
fn preserves_nested_tuples_and_lists() {
    preserves_structure("module M\nlet t = ((a, b), [c, d])");
}

#[test]
fn preserves_double_negation() {
    preserves_structure("module M\nlet n = -a - -b");
}

#[test]
fn preserves_cons_and_concat() {
    preserves_structure("module M\nlet p = a :: b :: c ++ d");
}

#[test]
fn preserves_higher_order_signature() {
    preserves_structure("module M\npublic q : ('a -> 'b) -> List 'a -> List 'b\nlet q f = f");
}

// --- data types, match, and records ---

#[test]
fn preserves_enum_type() {
    preserves_structure(indoc! {r#"
        module M
        type Color =
          | Red
          | Green
          | Blue"#});
}

#[test]
fn preserves_shape_type() {
    preserves_structure(indoc! {r#"
        module M
        type Shape =
          | Circle Float
          | Rect Float Float"#});
}

#[test]
fn preserves_option_type() {
    preserves_structure(indoc! {r#"
        module M
        type Opt 'a =
          | None
          | Some 'a"#});
}

#[test]
fn preserves_type_alias() {
    preserves_structure("module M\ntype Celsius = Int");
}

#[test]
fn preserves_record_type() {
    preserves_structure("module M\ntype Vec2 = { x : Float, y : Float }");
}

#[test]
fn preserves_open_record_getter_sig() {
    preserves_structure("module M\npublic getX : { x : 'a | _ } -> 'a\nlet getX r = r.x");
}

#[test]
fn preserves_open_record_setter_sig() {
    preserves_structure(
        "module M\npublic setX : { x : 'a | 'r } -> { x : 'a | 'r }\nlet setX r = r",
    );
}

#[test]
fn preserves_record_literal() {
    preserves_structure("module M\nlet p = { x = 1, y = 2 }");
}

#[test]
fn preserves_record_update() {
    preserves_structure("module M\nlet q = { r with x = 1, y = 2 }");
}

#[test]
fn preserves_nested_field_access() {
    preserves_structure("module M\nlet g r = r.x.y");
}

#[test]
fn preserves_option_match() {
    preserves_structure(indoc! {r#"
        module M
        let f x =
          match x with
          | Some n -> n
          | None -> 0"#});
}

#[test]
fn preserves_list_match() {
    preserves_structure(indoc! {r#"
        module M
        let f xs =
          match xs with
          | [] -> 0
          | x :: rest -> x"#});
}

#[test]
fn preserves_or_pattern() {
    preserves_structure(indoc! {r#"
        module M
        let f n =
          match n with
          | 0 | 1 -> 1
          | _ -> 2"#});
}

#[test]
fn preserves_record_pattern_match() {
    preserves_structure(indoc! {r#"
        module M
        let f r =
          match r with
          | { x = 0 | _ } -> 0
          | { x, y } -> x"#});
}

// --- interfaces, instances, and operator definitions ---

#[test]
fn preserves_interface_decl() {
    preserves_structure(indoc! {r#"
        module M
        interface Greeter =
          greet : String -> String
          shout : String -> String"#});
}

#[test]
fn preserves_instance() {
    preserves_structure("module M\nlet g = { Greeter with greet n = n, shout n = n }");
}

#[test]
fn preserves_custom_operator_def() {
    preserves_structure("module M\nlet (+-+) a b = a + b");
}

#[test]
fn preserves_spaced_operator_def() {
    preserves_structure("module M\nlet ( ** ) a b = a + b");
}

#[test]
fn preserves_eq_section() {
    preserves_structure("module M\nlet eq = (=)");
}

#[test]
fn preserves_plus_section() {
    preserves_structure("module M\nlet add = (+)");
}

#[test]
fn interface_and_instance_format() {
    let iface = assert_canonical(indoc! {r#"
        module M
        public interface Greeter =
          greet : String -> String
          shout : String -> String"#});
    assert!(
        iface.contains(
            "public interface Greeter =\n  greet : String -> String\n  shout : String -> String"
        ),
        "interface not canonical:\n{iface}"
    );

    let inst = assert_canonical("module M\nlet g = { Greeter with greet n = n, shout n = n }");
    assert!(inst.contains("{ Greeter with greet n = n, shout n = n }"), "instance:\n{inst}");
}

#[test]
fn user_operator_definitions_and_values_format() {
    // Operator names keep their `(op)` spelling; a `*`-led operator gets inner
    // spaces so `( **` is never read as the start of a block comment.
    assert!(assert_canonical("module M\nlet (+-+) a b = a + b").contains("let (+-+) a b = a + b"));
    assert!(
        assert_canonical("module M\nlet ( ** ) a b = a + b").contains("let ( ** ) a b = a + b")
    );
    assert!(assert_canonical("module M\nlet eq = (=)").contains("let eq = (=)"));
    assert!(assert_canonical("module M\nlet add = (+)").contains("let add = (+)"));
}

#[test]
fn record_expressions_format() {
    assert!(assert_canonical("module M\nlet p = { x = 1, y = 2 }").contains("{ x = 1, y = 2 }"));
    assert!(assert_canonical("module M\nlet q = { r with x = 1 }").contains("{ r with x = 1 }"));
    assert!(assert_canonical("module M\nlet v = r.x.y").contains("r.x.y"));
}

// --- wide collections wrap one item per line ---------------------------------
// A collection that does not fit the 100-column width breaks: its opening
// delimiter hugs the `=` line, each element gets its own line indented two
// spaces, and the closing delimiter dangles back at the binding's indentation.

#[test]
fn wide_list_wraps_one_item_per_line() {
    let src = "module M\nlet xs = [alphaItem, betaItem, gammaItem, deltaItem, epsilonItem, zetaItem, etaItem, thetaItem, iotaItem]";
    let out = assert_canonical(src);
    assert!(out.contains("let xs = [\n  alphaItem,\n  betaItem,\n"), "list did not wrap:\n{out}");
    assert!(out.contains("\n  iotaItem\n]"), "list close did not dangle:\n{out}");
}

#[test]
fn narrow_list_stays_flat() {
    // A list that fits is untouched (no spurious wrapping).
    assert!(assert_canonical("module M\nlet xs = [1, 2, 3]").contains("let xs = [1, 2, 3]"));
}

#[test]
fn wide_array_wraps_one_item_per_line() {
    let src = "module M\nlet ys = [| alphaItem, betaItem, gammaItem, deltaItem, epsilonItem, zetaItem, etaItem, thetaItem, iotaItem |]";
    let out = assert_canonical(src);
    assert!(out.contains("let ys = [|\n  alphaItem,\n  betaItem,\n"), "array did not wrap:\n{out}");
    assert!(out.contains("\n  iotaItem\n|]"), "array close did not dangle:\n{out}");
}

#[test]
fn wide_record_wraps_one_field_per_line() {
    let src = "module M\nlet r = { alpha = 100, beta = 200, gamma = 300, delta = 400, epsilon = 500, zeta = 600, eta = 700, theta = 800 }";
    let out = assert_canonical(src);
    assert!(
        out.contains("let r = {\n  alpha = 100,\n  beta = 200,\n"),
        "record did not wrap:\n{out}"
    );
    assert!(out.contains("\n  zeta = 600\n}"), "record close did not dangle:\n{out}");
}

#[test]
fn wide_record_update_keeps_with_on_opening_line() {
    let src = "module M\nlet upd = { base with alpha = 100, beta = 200, gamma = 300, delta = 400, epsilon = 500, zeta = 600, eta = 700 }";
    let out = assert_canonical(src);
    assert!(
        out.contains("{ base with\n  alpha = 100,\n"),
        "update did not wrap after `with`:\n{out}"
    );
    assert!(out.contains("\n  zeta = 600\n}"), "update close did not dangle:\n{out}");
}

#[test]
fn wide_instance_wraps_keeping_with_on_opening_line() {
    let src = "module M\nlet inst = { Greeter with alphaMethod x = x, betaMethod x = x, gammaMethod x = x, deltaMethod x = x }";
    let out = assert_canonical(src);
    assert!(
        out.contains("{ Greeter with\n  alphaMethod x = x,\n"),
        "instance did not wrap after `with`:\n{out}"
    );
    assert!(out.contains("\n  gammaMethod x = x\n}"), "instance close did not dangle:\n{out}");
}

#[test]
fn wide_record_type_wraps_one_field_per_line() {
    let src = "module M\npublic type Big = { alpha : Int, beta : Int, gamma : Int, delta : Int, epsilon : Int, zeta : Int, eta : Int }\nlet x = 1";
    let out = assert_canonical(src);
    assert!(
        out.contains("public type Big = {\n  alpha : Int,\n  beta : Int,\n"),
        "record type did not wrap:\n{out}"
    );
    assert!(out.contains("\n  zeta : Int\n}"), "record type close did not dangle:\n{out}");
}

#[test]
fn nested_wide_collections_wrap_independently() {
    // The outer list breaks; an element that still fits stays flat, while one that
    // does not breaks too (the routing-table shape).
    let src = "module M\nlet app = router fallback [group [routeAlpha handlerAlpha, routeBeta handlerBeta, routeGamma handlerGamma, routeDelta handlerDelta], sub \"/api\" [pingRoute]]";
    let out = assert_canonical(src);
    assert!(
        out.contains("let app = router fallback [\n  group [\n"),
        "outer/inner did not wrap:\n{out}"
    );
    // The short nested list stays on one line, and the outer close dangles.
    assert!(
        out.contains("  sub \"/api\" [pingRoute]\n]"),
        "short nested list should stay flat:\n{out}"
    );
}

#[test]
fn tuples_do_not_wrap() {
    // Tuples are kept flat even when wide (a deliberate scope choice): the body is
    // pushed to its own line but the tuple itself stays on one line.
    let src = "module M\nlet t = (alphaItem, betaItem, gammaItem, deltaItem, epsilonItem, zetaItem, etaItem, thetaItem, iotaItem)";
    let out = assert_canonical(src);
    assert!(
        out.contains(
            "(alphaItem, betaItem, gammaItem, deltaItem, epsilonItem, zetaItem, etaItem, thetaItem, iotaItem)"
        ),
        "tuple should stay on one line:\n{out}"
    );
}

#[test]
fn wide_collections_preserve_structure() {
    preserves_structure(
        "module M\nlet xs = [alphaItem, betaItem, gammaItem, deltaItem, epsilonItem, zetaItem, etaItem, thetaItem, iotaItem]",
    );
    preserves_structure(
        "module M\nlet r = { alpha = 100, beta = 200, gamma = 300, delta = 400, epsilon = 500, zeta = 600, eta = 700, theta = 800 }",
    );
    preserves_structure(
        "module M\nlet upd = { base with alpha = 100, beta = 200, gamma = 300, delta = 400, epsilon = 500, zeta = 600, eta = 700 }",
    );
}

#[test]
fn record_types_in_signatures_format() {
    assert!(
        assert_canonical("module M\npublic mk : Int -> { x : Int, y : Int }\nlet mk n = n")
            .contains("{ x : Int, y : Int }")
    );
    assert!(
        assert_canonical("module M\npublic getX : { x : 'a | _ } -> 'a\nlet getX r = r")
            .contains("{ x : 'a | _ }")
    );
    assert!(
        assert_canonical(
            "module M\npublic setX : { x : 'a | 'r } -> { x : 'a | 'r }\nlet setX r = r"
        )
        .contains("{ x : 'a | 'r }")
    );
}

#[test]
fn union_type_declaration_formats() {
    let out = assert_canonical(indoc! {r#"
        module M
        type Shape =
          | Circle Float
          | Rect Float Float"#});
    assert!(out.contains("type Shape =\n  | Circle Float\n  | Rect Float Float"), "out:\n{out}");
}

#[test]
fn alias_and_record_type_declarations_format() {
    assert!(assert_canonical("module M\ntype Celsius = Int").contains("type Celsius = Int"));
    let out = assert_canonical("module M\ntype Vec2 = { x : Float, y : Float }");
    assert!(out.contains("type Vec2 = { x : Float, y : Float }"), "out:\n{out}");
}

#[test]
fn match_expression_formats_and_round_trips() {
    let src = indoc! {r#"
        module M
        public describe : Option Int -> String
        let describe o =
          match o with
          | None -> "none"
          | Some n -> Int.toString n"#};
    let out = assert_canonical(src);
    assert!(out.contains("match o with"), "out:\n{out}");
    assert!(out.contains("| None -> \"none\""), "out:\n{out}");
    assert!(out.contains("| Some n -> Int.toString n"), "out:\n{out}");
}

#[test]
fn snapshot_union_and_match() {
    let src = indoc! {r#"
        module Shapes
        type Shape =
          | Circle Float
          | Rect Float Float
        public area : Shape -> Float
        let area s =
          match s with
          | Circle r -> 3.14 * r * r
          | Rect w h -> w * h"#};
    insta::assert_snapshot!("union_and_match", fmt(src));
    assert_idempotent(src);
}

#[test]
fn snapshot_records() {
    let src = indoc! {r#"
        module Geo
        type Vec2 = { x : Float, y : Float }
        public scale : Float -> Vec2 -> Vec2
        let scale k v = { v with x = v.x * k, y = v.y * k }"#};
    insta::assert_snapshot!("records", fmt(src));
    assert_idempotent(src);
}

fn arb_ident() -> impl Strategy<Value = String> {
    "[a-z][a-z0-9]*".prop_filter("reserved keyword", |s| TokenKind::keyword(s).is_none())
}

fn arb_atom() -> impl Strategy<Value = String> {
    prop_oneof![arb_ident(), any::<u32>().prop_map(|n| n.to_string())]
}

const OPS: &[&str] =
    &["+", "-", "*", "/", "%", "++", "::", "|>", ">>", "&&", "||", "=", "<>", "<", "<=", ">", ">="];

/// Fully self-delimiting expressions (see the parser's generator): every value
/// is a single atom, so any composition parses cleanly.
fn arb_expr() -> impl Strategy<Value = String> {
    let leaf = prop_oneof![
        arb_ident(),
        any::<u32>().prop_map(|n| n.to_string()),
        Just("()".to_owned()),
        "[a-z ]*".prop_map(|s| format!("\"{s}\"")),
    ];
    leaf.prop_recursive(4, 48, 3, |inner| {
        let op = proptest::sample::select(OPS.to_vec());
        prop_oneof![
            (inner.clone(), inner.clone()).prop_map(|(f, a)| format!("({f} {a})")),
            (inner.clone(), op, inner.clone()).prop_map(|(a, o, b)| format!("({a} {o} {b})")),
            (inner.clone(), inner.clone(), inner.clone())
                .prop_map(|(c, t, e)| format!("(if {c} then {t} else {e})")),
            inner.clone().prop_map(|e| format!("({e})")),
            (inner.clone(), inner.clone()).prop_map(|(a, b)| format!("({a}, {b})")),
            (inner.clone(), inner.clone()).prop_map(|(a, b)| format!("[{a}, {b}]")),
            inner.clone().prop_map(|e| format!("(fun x -> {e})")),
            inner.prop_map(|e| format!("(-{e})")),
        ]
    })
}

fn arb_program() -> impl Strategy<Value = String> {
    proptest::collection::vec((arb_ident(), arb_expr()), 1..5).prop_map(|binds| {
        let mut src = "module M".to_owned();
        for (name, body) in binds {
            src.push_str(&format!("\nlet {name} = {body}"));
        }
        src
    })
}

mod structure_proptests {
    use super::*;

    proptest! {
        #![proptest_config(regression_config())]

        /// Formatting preserves a program's structure: the span-free shape of the
        /// tree is identical before and after a format round-trip, the output
        /// reparses cleanly, and formatting is idempotent.
        #[test]
        fn fmt_preserves_structure(src in arb_program()) {
            let before = parse_module(SourceId::new(0), &src);
            prop_assume!(before.diagnostics.is_empty());
            let once = formatted(&before, &src);
            let after = parse_module(SourceId::new(0), &once);
            prop_assert!(after.diagnostics.is_empty(), "output did not reparse:\n{}", once);
            prop_assert_eq!(
                shape(&before.module),
                shape(&after.module),
                "fmt changed structure:\nsrc:\n{}\nout:\n{}", src, once,
            );
            let twice = formatted(&after, &once);
            prop_assert_eq!(&twice, &once, "fmt is not idempotent:\n{}", once);
        }

        /// Unparenthesized operator chains keep their parse (precedence and
        /// associativity) across a format round-trip: the formatter emits exactly
        /// the parentheses the tree carries — no more, no fewer.
        #[test]
        fn operator_chains_round_trip(
            atoms in proptest::collection::vec(arb_atom(), 2..6),
            ops in proptest::collection::vec(proptest::sample::select(OPS.to_vec()), 1..6),
        ) {
            let n = atoms.len().min(ops.len() + 1);
            let mut expr = atoms[0].clone();
            for i in 1..n {
                expr.push_str(&format!(" {} {}", ops[i - 1], atoms[i]));
            }
            let src = format!("module M\nlet it = {expr}");
            let before = parse_module(SourceId::new(0), &src);
            prop_assume!(before.diagnostics.is_empty());
            let once = formatted(&before, &src);
            let after = parse_module(SourceId::new(0), &once);
            prop_assert!(after.diagnostics.is_empty(), "output did not reparse:\n{}", once);
            prop_assert_eq!(shape(&before.module), shape(&after.module), "src: {}\nout: {}", src, once);
        }

        /// A record literal of distinct labels survives a format round-trip: it
        /// reparses cleanly, the span-free shape is preserved (the formatter sorts
        /// nothing and drops nothing), and formatting is idempotent.
        #[test]
        fn record_literals_round_trip(
            labels in proptest::collection::hash_set("[a-z][a-z0-9]{0,3}", 1..6),
        ) {
            prop_assume!(labels.iter().all(|l| TokenKind::keyword(l).is_none()));
            // A property seed repeats the set but not its randomized iteration
            // order. Exercise noncanonical field order on both recording runs.
            let mut labels: Vec<_> = labels.iter().collect();
            if fai_test_cases::enabled() {
                labels.sort_unstable_by(|a, b| b.cmp(a));
            }
            let fields = labels
                .iter()
                .enumerate()
                .map(|(i, l)| format!("{l} = {i}"))
                .collect::<Vec<_>>()
                .join(", ");
            let src = format!("module M\nlet r = {{ {fields} }}");
            let before = parse_module(SourceId::new(0), &src);
            prop_assume!(before.diagnostics.is_empty());
            let once = formatted(&before, &src);
            let after = parse_module(SourceId::new(0), &once);
            prop_assert!(after.diagnostics.is_empty(), "output did not reparse:\n{}", once);
            prop_assert_eq!(shape(&before.module), shape(&after.module), "src: {}\nout: {}", src, once);
            let twice = formatted(&after, &once);
            prop_assert_eq!(&twice, &once, "fmt is not idempotent:\n{}", once);
        }

        /// A union declaration of any width and a `match` covering its constructors
        /// round-trip through the formatter with their structure intact.
        #[test]
        fn union_and_match_round_trip(n in 1usize..6) {
            let variants = (0..n).map(|i| format!("  | C{i} Int")).collect::<Vec<_>>().join("\n");
            let arms = (0..n).map(|i| format!("  | C{i} x -> x + {i}")).collect::<Vec<_>>().join("\n");
            let src = format!(
                "module M\ntype T =\n{variants}\npublic eval : T -> Int\nlet eval t =\n  match t with\n{arms}"
            );
            let before = parse_module(SourceId::new(0), &src);
            prop_assume!(before.diagnostics.is_empty());
            let once = formatted(&before, &src);
            let after = parse_module(SourceId::new(0), &once);
            prop_assert!(after.diagnostics.is_empty(), "output did not reparse:\n{}", once);
            prop_assert_eq!(shape(&before.module), shape(&after.module), "src:\n{}\nout:\n{}", src, once);
            let twice = formatted(&after, &once);
            prop_assert_eq!(&twice, &once, "fmt is not idempotent:\n{}", once);
        }
    }
}
