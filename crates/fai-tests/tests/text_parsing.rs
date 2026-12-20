//! Public text parsing preserves separators, Unicode, wrapping and call boundaries.
use std::sync::Mutex;

use fai_db::{Db, FaiDatabase};

static SERIAL: Mutex<()> = Mutex::new(());

#[track_caller]
fn check(expression: &str) {
    let _guard = SERIAL.lock().unwrap();
    let mut db = FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    let id = db.add_source("Main.fai".into(), format!("module Main\npublic main : Runtime -> Unit / {{ Console }}\nlet main r = r.console.writeLine (if {expression} then \"ok\" else \"wrong\")\n"));
    fai_runtime::capture_start();
    let result = fai_driver::jit_run_program(&db, db.source_file(id).unwrap());
    let output = fai_runtime::capture_take();
    assert_eq!(result.exit_code, 0, "{:?}", result.diagnostics);
    assert_eq!(output, "ok\n");
}

#[test]
fn a_split_leaves_later_separators_untouched() {
    check("String.splitOnce \":\" \"a:b:c:\" = Some (\"a\", \"b:c:\")");
}

#[test]
fn a_unicode_separator_has_unicode_coordinates() {
    check("String.splitOnce \"😀\" \"é😀z😀\" = Some (\"é\", \"z😀\")");
}

#[test]
fn an_absent_separator_has_no_split() {
    check("String.splitOnce \"::\" \"é:a\" = None");
}

#[test]
fn an_empty_separator_splits_at_the_start() {
    check("String.splitOnce \"\" \"é😀\" = Some (\"\", \"é😀\")");
}

#[test]
fn splitting_only_the_separator_keeps_both_empty_pieces() {
    check("String.splitOnce \"::\" \"::\" = Some (\"\", \"\")");
}

#[test]
fn first_class_splitters_preserve_the_uniform_boundary() {
    check(
        "List.map (String.splitOnce \"=\") [\"a=1=2\", \"none\"] = [Some (\"a\", \"1=2\"), None]",
    );
}

#[test]
fn signed_minimum_parses_without_overflow() {
    check("Int.fromString \"-9223372036854775808\" = Some (0 - 9223372036854775807 - 1)");
}

#[test]
fn positive_decimal_overflow_wraps() {
    check("Int.fromString \"18446744073709551617\" = Some 1");
}

#[test]
fn negative_decimal_overflow_wraps() {
    check("Int.fromString \"-18446744073709551617\" = Some (0 - 1)");
}

#[test]
fn decimal_parsing_rejects_unicode_digits() {
    check("Int.fromString \"１２\" = None");
}

#[test]
fn decimal_parsing_rejects_a_leading_plus() {
    check("Int.fromString \"+1\" = None");
}

#[test]
fn decimal_parsing_rejects_trailing_whitespace() {
    check("Int.fromString \"1 \" = None");
}

#[test]
fn decimal_parsing_rejects_a_lone_minus() {
    check("Int.fromString \"-\" = None");
}

#[test]
fn decimal_parsing_rejects_empty_text() {
    check("Int.fromString \"\" = None");
}

#[test]
fn url_parsing_preserves_additional_query_and_fragment_delimiters() {
    check(
        "Result.map Url.toString (Url.parse \"/café?a=1=2#one#two\") = Ok \"/café?a=1=2#one#two\"",
    );
}

#[track_caller]
fn url_allocations(input: &str, limit: i64) {
    let guard = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut db = FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    let id = db.add_source("Main.fai".into(), "module Main\npublic parse : String -> Result Url String\nlet parse s = Url.parse s\npublic main : Runtime -> Unit\nlet main _ = ()\n".into());
    let mut compiled = fai_driver::jit_compile(&db, db.source_file(id).unwrap()).unwrap();
    let parse = compiled.function(fai_syntax::Symbol::intern("parse")).unwrap();
    let before = (fai_runtime::live_count(), fai_runtime::live_bytes());
    let text = fai_runtime::make_str(input);
    fai_runtime::reset_allocations();
    let result = fai_runtime::apply(parse, &[fai_runtime::fai_dup(text)]);
    let allocated = fai_runtime::allocations();
    let tag = fai_runtime::read_int(fai_runtime::fai_data_tag(result));
    fai_runtime::fai_drop(result);
    let retained = fai_runtime::read_string(text);
    fai_runtime::fai_drop(text);
    assert_eq!((fai_runtime::live_count(), fai_runtime::live_bytes()), before);
    drop(guard);
    assert_eq!(tag, 0, "expected a successfully parsed URL");
    assert_eq!(retained, input.as_bytes());
    assert!(
        allocated <= limit,
        "parsed {input:?} in {allocated} allocations, expected at most {limit}"
    );
}

#[test]
fn an_origin_path_needs_no_query_or_fragment_pairs() {
    url_allocations("/pipeline", 3);
}

#[test]
fn a_query_keeps_the_presence_flag_in_the_url() {
    url_allocations("/items?a=23&b=32", 5);
}

#[test]
fn removing_a_fragment_resolves_to_the_same_hash_key_as_a_parsed_path() {
    check(
        r#"(match (Url.parse "/parent#old", Url.parse "/path?q") with | (Ok base, Ok expected) -> (match Url.resolve base "/path?q" with | Ok actual -> actual = expected && HashDict.get actual (HashDict.singleton expected 42) = Some 42 | Err _ -> false) | _ -> false)"#,
    );
}

#[test]
fn adding_an_empty_fragment_preserves_the_distinction_from_a_bare_path() {
    check(
        r##"(match Url.parse "/a?" with | Ok base -> Url.resolve base "#" = Url.parse "/a?#" && Url.resolve base "#" <> Ok base | Err _ -> false)"##,
    );
}

#[test]
fn scheme_without_authority_survives_a_relative_resolution() {
    check(
        r#"(match Url.parse "x:alpha/beta?q#f" with | Ok base -> Url.resolve base "gamma?" = Url.parse "x:alpha/gamma?" | Err _ -> false)"#,
    );
}

#[test]
fn a_path_with_an_empty_query_keeps_its_structural_position() {
    check(
        r#"Url.parse "/a" < Url.parse "/a?" && Url.parse "/a?" < Url.parse "/a?x" && Url.parse "/a?z" < Url.parse "/b""#,
    );
}

#[test]
fn component_order_puts_absent_fragment_and_host_first() {
    check(
        r#"Url.parse "z:last?q" < Url.parse "//a/" && Url.parse "//z/" < Url.parse "/a#" && Url.parse "a:x" < Url.parse "b:x""#,
    );
}

mod proptests {
    use super::*;
    use fai_runtime as rt;
    use proptest::prelude::*;
    use proptest::test_runner::TestRunner;

    #[test]
    fn ordering_agrees_with_the_component_record() {
        let _guard = SERIAL.lock().unwrap();
        let mut db = FaiDatabase::new();
        fai_types::std_lib::load_std(&mut db);
        let id = db.add_source("Main.fai".into(), r#"module Main
let components u = (Url.fragment u, Url.host u, Url.path u, Url.port u, Url.query u, Url.scheme u, Url.userinfo u)
public agrees : String -> String -> Bool
let agrees a b =
  match (Url.parse a, Url.parse b) with
  | (Ok x, Ok y) -> compare x y = compare (components x) (components y)
  | _ -> false
public main : Runtime -> Unit
let main _ = ()
"#.into());
        let mut compiled = fai_driver::jit_compile(&db, db.source_file(id).unwrap()).unwrap();
        let agrees = compiled.function(fai_syntax::Symbol::intern("agrees")).unwrap();
        let url = || {
            (
                prop::sample::select(vec!["/", "x:/", "//host/", "https://user@a:123/"]),
                "[a-zé]{0,8}",
                prop::option::of("[a-z?]{0,6}"),
                prop::option::of("[a-z]{0,6}"),
            )
                .prop_map(|(prefix, path, query, fragment)| {
                    let q = query.map(|s| format!("?{s}")).unwrap_or_default();
                    let f = fragment.map(|s| format!("#{s}")).unwrap_or_default();
                    format!("{prefix}{path}{q}{f}")
                })
        };
        let baseline = (rt::live_count(), rt::live_bytes());
        TestRunner::default()
            .run(&(url(), url()), |(x, y)| {
                let result = rt::apply(agrees, &[rt::make_str(&x), rt::make_str(&y)]);
                prop_assert_eq!(rt::read_int(result), 1);
                rt::fai_drop(result);
                prop_assert_eq!((rt::live_count(), rt::live_bytes()), baseline);
                Ok(())
            })
            .unwrap();
    }
}

#[test]
fn a_network_path_builds_one_complete_url() {
    // Include authority validation, the nonempty optional fields and all
    // component strings in the budget, in addition to the public result.
    url_allocations("//example.test/path?q#f", 15);
}

#[test]
fn an_absolute_url_preserves_all_components() {
    check(
        r#"Result.map (fun u -> (Url.scheme u, Url.userinfo u, Url.host u, Url.port u, Url.path u, Url.query u, Url.fragment u)) (Url.parse "HtTp://u:p@[::1]:65535/é//b?x=?#😀#z") = Ok (Some "http", Some "u:p", Some "[::1]", Some 65535, "/é//b", Some "x=?", Some "😀#z")"#,
    );
}

#[test]
fn an_empty_query_overrides_the_base_query_during_resolution() {
    check(
        r#"Result.map (fun base -> Result.map Url.toString (Url.resolve base "?#")) (Url.parse "https://a.test/x?q#old") = Ok (Ok "https://a.test/x?#")"#,
    );
}

#[test]
fn a_fragment_question_mark_does_not_create_a_query() {
    check(
        r#"Result.map (fun u -> (Url.path u, Url.query u, Url.fragment u)) (Url.parse "dir/a:b#x?y") = Ok ("dir/a:b", None, Some "x?y")"#,
    );
}

#[test]
fn a_network_path_without_a_slash_keeps_the_default_path() {
    check(r#"Result.map Url.toString (Url.parse "//example.org:0?#") = Ok "//example.org:0/?#""#);
}

#[test]
fn an_invalid_authority_still_reports_the_port_error() {
    check(r#"Url.parse "https://host:65536/path?x#f" = Err "invalid URL port""#);
}

const BOUNDARY_SOURCE: &str = r#"module Main
public main : Runtime -> Unit / { Console, Concurrency }
let main r =
  let split = List.map (String.splitOnce "😀") ["é😀x😀", "none"]
  let number = Int.fromString "-18446744073709551617"
  let view = String.substring 1 65 ("é" ++ String.joinArray "" (Array.repeat 64 "0") ++ "7x")
  let (parsed, encoded) = Async.parallel2 r.concurrency
    (fun _ -> List.map Int.fromString [view, "", "-", "42λ"])
    (fun _ -> Url.encodeComponent (view ++ "é+"))
  let shared = parsed = [Some 7, None, None, None] && encoded = view ++ "%C3%A9%2B"
  r.console.writeLine (if shared && split = [Some ("é", "x😀"), None] && number = Some (0 - 1) then "ok" else "wrong")
"#;

#[test]
fn worker_boundaries_preserve_text_primitives() {
    let _guard = SERIAL.lock().unwrap();
    let mut db = FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    let source = db.add_source("Main.fai".into(), BOUNDARY_SOURCE.into());
    let bundle = fai_driver::build_run_bundle(&db, db.source_file(source).unwrap()).bundle.unwrap();
    let bundle = fai_driver::bundle_from_slice(&serde_json::to_vec(&bundle).unwrap()).unwrap();
    fai_runtime::capture_start();
    let code = fai_driver::jit_run_bundle(&bundle);
    let output = fai_runtime::capture_take();
    assert_eq!((code, output.as_str()), (0, "ok\n"));
}

#[test]
fn native_boundaries_preserve_text_primitives() {
    let mut db = FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    let source = db.add_source("Main.fai".into(), BOUNDARY_SOURCE.into());
    let directory = tempfile::tempdir().unwrap();
    let path = camino::Utf8PathBuf::from_path_buf(directory.path().join("text")).unwrap();
    let built = fai_driver::build_native(&db, db.source_file(source).unwrap(), &path);
    assert!(built.ok, "{:?}", built.diagnostics);
    let output = std::process::Command::new(built.artifact.unwrap()).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(output.stdout, b"ok\n");
}

#[test]
fn a_shared_decimal_view_needs_no_temporary_binary_buffer() {
    use fai_runtime as rt;
    let _guard = SERIAL.lock().unwrap();
    let mut db = FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    let source = db.add_source("Main.fai".into(), "module Main\npublic decode : String -> Int\nlet decode text = match Int.fromString text with | None -> 0 | Some n -> n\npublic main : Runtime -> Unit\nlet main r = ()\n".into());
    let mut compiled = fai_driver::jit_compile(&db, db.source_file(source).unwrap()).unwrap();
    let decode = compiled.function(fai_syntax::Symbol::intern("decode")).unwrap();
    let before = (rt::live_count(), rt::live_bytes());
    let digits = format!("-{}42", "0".repeat(10000));
    let base = rt::make_str(&format!("λ{digits}z"));
    let view = rt::fai_string_substring(rt::make_int(1), rt::make_int(10003), base);
    rt::reset_allocations();
    let result = rt::apply(decode, &[rt::fai_dup(view)]);
    assert_eq!(rt::read_int(result), -42);
    assert_eq!(rt::allocations(), 0, "the consumer returns an immediate");
    assert_eq!(rt::read_string(view), digits.as_bytes());
    rt::fai_drop(view);
    assert_eq!((rt::live_count(), rt::live_bytes()), before);
}

#[test]
fn long_decimal_parsing_has_no_per_digit_allocations() {
    let _guard = SERIAL.lock().unwrap();
    let mut db = FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    let source = db.add_source("Main.fai".into(), "module Main\npublic decode : String -> Option Int\nlet decode text = Int.fromString text\npublic main : Runtime -> Unit\nlet main r = ()\n".into());
    let mut compiled = fai_driver::jit_compile(&db, db.source_file(source).unwrap()).unwrap();
    let decode = compiled.function(fai_syntax::Symbol::intern("decode")).unwrap();
    let input = fai_runtime::make_str(&format!("{}7", "0".repeat(100000)));
    fai_runtime::reset_allocations();
    let result = fai_runtime::apply(decode, &[input]);
    assert!(fai_runtime::allocations() <= 2, "only uniform result boxing may allocate");
    fai_runtime::fai_drop(result);
}

#[test]
fn absent_split_does_not_materialize_strings_or_lists() {
    let _guard = SERIAL.lock().unwrap();
    let mut db = FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    let source = db.add_source("Main.fai".into(), "module Main\npublic split : String -> Option (String * String)\nlet split text = String.splitOnce \":\" text\npublic main : Runtime -> Unit\nlet main r = ()\n".into());
    let mut compiled = fai_driver::jit_compile(&db, db.source_file(source).unwrap()).unwrap();
    let split = compiled.function(fai_syntax::Symbol::intern("split")).unwrap();
    let input = fai_runtime::make_str("no separator here");
    fai_runtime::reset_allocations();
    let result = fai_runtime::apply(split, &[input]);
    assert_eq!(fai_runtime::allocations(), 0);
    fai_runtime::fai_drop(result);
}
