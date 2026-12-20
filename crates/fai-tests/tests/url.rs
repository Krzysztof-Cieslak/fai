//! URL component decoding over Unicode and malformed percent escapes.

use std::sync::{Mutex, MutexGuard};

use fai_db::{Db, FaiDatabase};
use fai_driver::{CompiledProgram, jit_compile};
use fai_runtime as rt;
use fai_syntax::Symbol;

static LOCK: Mutex<()> = Mutex::new(());

fn lock() -> MutexGuard<'static, ()> {
    LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn compile() -> CompiledProgram {
    let mut db = FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    let id = db.add_source("Main.fai".into(), "module Main\npublic encode : String -> String\nlet encode s = Url.encodeComponent s\npublic decode : String -> String\nlet decode s = Url.decodeComponent s\npublic main : Runtime -> Unit\nlet main r = ()\n".into());
    let file = db.source_file(id).unwrap();
    jit_compile(&db, file).unwrap_or_else(|diagnostics| panic!("{diagnostics:?}"))
}

fn call(program: &mut CompiledProgram, name: &str, text: &str) -> String {
    let baseline = rt::live_count();
    let function = program.function(Symbol::intern(name)).unwrap();
    let result = rt::apply(rt::fai_dup(function), &[rt::make_str(text)]);
    let text = String::from_utf8(rt::read_string(result)).unwrap();
    rt::fai_drop(result);
    assert_eq!(rt::live_count(), baseline);
    text
}

fn query_program() -> CompiledProgram {
    let mut db = FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    let source = r#"module Main
public parse : String -> Result Url String
let parse raw = Url.parse ("/?" ++ raw)
public lookup : String -> Url -> String
let lookup key url = match Url.queryValue key url with | None -> "absent" | Some value -> value
let first key pairs =
  match pairs with
  | [] -> None
  | (name, value) :: rest -> if name = key then Some value else first key rest
public agrees : String -> String -> Bool
let agrees key raw =
  match parse raw with
  | Err _ -> false
  | Ok url -> Url.queryValue key url = first key (Url.queryPairs url)
public main : Runtime -> Unit
let main _ = ()
"#;
    let id = db.add_source("Main.fai".into(), source.into());
    let file = db.source_file(id).unwrap();
    jit_compile(&db, file).unwrap_or_else(|diagnostics| panic!("{diagnostics:?}"))
}

#[track_caller]
fn query_result(raw: &str, key: &str, expected: &str, allocations: Option<i64>) {
    let _guard = lock();
    let mut program = query_program();
    let parse = program.function(Symbol::intern("parse")).unwrap();
    let lookup = program.function(Symbol::intern("lookup")).unwrap();
    let base = (rt::live_count(), rt::live_bytes());
    let parsed = rt::apply(parse, &[rt::make_str(raw)]);
    assert_eq!(rt::read_int(rt::fai_data_tag(parsed)), 0);
    let url = rt::fai_data_field(parsed, 0);
    rt::fai_drop(parsed);
    let name = rt::make_str(key);
    rt::reset_allocations();
    let value = rt::apply(lookup, &[rt::fai_dup(name), rt::fai_dup(url)]);
    if let Some(count) = allocations {
        assert_eq!(rt::allocations(), count, "{raw:?}");
    }
    assert_eq!(rt::read_string(value), expected.as_bytes());
    assert_eq!(rt::read_string(name), key.as_bytes());
    let again = rt::apply(lookup, &[name, url]);
    assert_eq!(rt::read_string(again), expected.as_bytes());
    rt::fai_drop(value);
    rt::fai_drop(again);
    assert_eq!((rt::live_count(), rt::live_bytes()), base);
}

#[test]
fn a_missing_plain_query_key_needs_no_byte_buffers() {
    query_result("a=1&b=2", "c", "absent", Some(0));
}

#[test]
fn a_plain_query_lookup_only_allocates_the_returned_text() {
    query_result("a=1&b=two&b=last", "b", "two", Some(1));
}

#[test]
fn percent_escapes_do_not_consume_literal_separators() {
    query_result("a%2&x%3Dy=é%26=🙂", "x=y", "é&=🙂", None);
}

#[test]
fn invalid_decoded_bytes_preserve_the_whole_key_and_value() {
    query_result("é=a&x%41%FF=%42%FF&x%41%FF=last", "x%41%FF", "%42%FF", None);
}

#[test]
fn a_raw_key_can_follow_multibyte_text_in_a_substring_view() {
    query_result(&format!("{}&雪=A+é", "🦀=été&".repeat(300)), "雪", "A+é", Some(1));
}

#[test]
fn a_late_match_uses_bounded_stack_across_empty_fields() {
    query_result(&format!("{}b=ok", "&".repeat(120_000)), "b", "ok", Some(1));
}

const QUERY_FIXTURE: &str = r#"module Main
public main : Runtime -> Unit / { Console, Concurrency }
let main rt =
  match Url.parse "/?é=first&%E9%9B%AA=two%26three&key=%FF&é=later#fragment" with
  | Err e -> rt.console.writeLine e
  | Ok url ->
    let get = Url.queryValue
    let (first, second) = Async.parallel2 rt.concurrency (fun _ -> get "é" url) (fun _ -> get "雪" url)
    let valid = first = Some "first" && second = Some "two&three" && get "key" url = Some "%FF" && get "missing" url = None
    rt.console.writeLine (if valid then "ok" else "bad")
"#;

fn fixture() -> (FaiDatabase, fai_db::SourceFile) {
    let mut db = FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    let id = db.add_source("Main.fai".into(), QUERY_FIXTURE.into());
    let file = db.source_file(id).unwrap();
    (db, file)
}

#[test]
fn shared_query_lookup_survives_a_worker_round_trip() {
    let _guard = lock();
    let (db, file) = fixture();
    let bundle = fai_driver::build_run_bundle(&db, file).bundle.unwrap();
    let bundle = fai_driver::bundle_from_slice(&serde_json::to_vec(&bundle).unwrap()).unwrap();
    rt::capture_start();
    let status = fai_driver::jit_run_bundle(&bundle);
    assert_eq!((status, rt::capture_take()), (0, "ok\n".into()));
}

#[test]
fn shared_query_lookup_links_natively() {
    let (db, file) = fixture();
    let dir = tempfile::tempdir().unwrap();
    let exe = camino::Utf8PathBuf::from_path_buf(dir.path().join("query")).unwrap();
    let built = fai_driver::build_native(&db, file, &exe);
    assert!(built.ok, "{:?}", built.diagnostics);
    let output = std::process::Command::new(built.artifact.unwrap()).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(output.stdout, b"ok\n");
}

#[track_caller]
fn decoded(input: &str, expected: &str) {
    let _guard = lock();
    assert_eq!(call(&mut compile(), "decode", input), expected);
}

#[test]
fn unescaped_unicode_is_preserved() {
    decoded("café 😀", "café 😀");
}

#[test]
fn empty_component_is_preserved() {
    decoded("", "");
}

#[test]
fn encoding_an_unreserved_view_retains_its_bytes_without_allocation() {
    let _guard = lock();
    let mut program = compile();
    let encode = program.function(Symbol::intern("encode")).unwrap();
    let before = (rt::live_count(), rt::live_bytes());
    let plain = "A9az-_.~".repeat(20);
    let input = rt::make_str(&format!("λ{plain}%"));
    let view = rt::fai_string_substring(rt::make_int(1), rt::make_int(160), input);
    rt::reset_allocations();
    let result = rt::apply(encode, &[rt::fai_dup(view)]);
    assert_eq!(rt::allocations(), 0);
    assert_eq!(rt::read_string(result), plain.as_bytes());
    rt::fai_drop(result);
    rt::fai_drop(view);
    assert_eq!((rt::live_count(), rt::live_bytes()), before);
}

#[test]
fn encoding_after_a_long_ascii_prefix_uses_uppercase_hex_for_every_utf8_byte() {
    let _guard = lock();
    let prefix = "x".repeat(4096);
    let source = format!("{prefix}é/🦀\0%+z");
    let encoded = call(&mut compile(), "encode", &source);
    assert_eq!(encoded, format!("{prefix}%C3%A9%2F%F0%9F%A6%80%00%25%2Bz"));
}

#[test]
fn unescaped_component_does_not_allocate_or_consume_other_owners() {
    let _guard = lock();
    let mut program = compile();
    let function = program.function(Symbol::intern("decode")).unwrap();
    let baseline = rt::live_count();
    let input = rt::make_str("café+😀\0");
    rt::reset_allocations();
    let decoded = rt::apply(rt::fai_dup(function), &[rt::fai_dup(input)]);
    assert_eq!(rt::allocations(), 0);
    let appended = rt::fai_string_concat(decoded, rt::make_str("!"));
    assert_eq!(rt::read_string(input), "café+😀\0".as_bytes());
    assert_eq!(rt::read_string(appended), "café+😀\0!".as_bytes());
    rt::fai_drop(input);
    rt::fai_drop(appended);
    assert_eq!(rt::live_count(), baseline);
}

#[test]
fn invalid_hex_is_preserved_literally() {
    decoded("%GG%2G", "%GG%2G");
}

#[test]
fn a_lone_percent_is_literal() {
    decoded("%", "%");
}
#[test]
fn a_truncated_escape_is_literal() {
    decoded("%A", "%A");
}
#[test]
fn escaped_unicode_decodes_all_bytes() {
    decoded("%C3%A9%F0%9F%98%80", "é😀");
}
#[test]
fn escaped_and_literal_unicode_mix() {
    decoded("café%20😀", "café 😀");
}
#[test]
fn invalid_decoded_utf8_preserves_the_complete_component() {
    decoded("%41%FF", "%41%FF");
}
#[test]
fn plus_is_not_reinterpreted_as_form_space() {
    decoded("a+b", "a+b");
}
#[test]
fn a_percent_encoded_nul_is_valid() {
    decoded("a%00b", "a\0b");
}
#[test]
fn lowercase_hex_is_accepted() {
    decoded("%c3%a9", "é");
}

mod proptests {
    use proptest::prelude::*;
    use proptest::test_runner::TestRunner;
    use std::fmt::Write;

    use super::*;

    #[test]
    fn first_value_agrees_with_query_pairs_on_mixed_utf8_and_malformed_escapes() {
        let _guard = lock();
        let mut program = query_program();
        let agrees = program.function(Symbol::intern("agrees")).unwrap();
        let base = (rt::live_count(), rt::live_bytes());
        let text = || {
            prop::collection::vec(
                prop_oneof![
                    Just('%'),
                    Just('&'),
                    Just('='),
                    Just('+'),
                    Just('2'),
                    Just('F'),
                    any::<char>()
                ],
                0..24,
            )
            .prop_map(|chars| chars.into_iter().collect::<String>())
        };
        TestRunner::default()
            .run(&(text(), text(), text()), |(prefix, name, value)| {
                let raw = format!("{prefix}&{name}={value}&{name}=last");
                let result = rt::apply(agrees, &[rt::make_str(&name), rt::make_str(&raw)]);
                let ok = rt::read_int(result);
                rt::fai_drop(result);
                prop_assert_eq!(ok, 1);
                prop_assert_eq!((rt::live_count(), rt::live_bytes()), base);
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn arbitrary_unicode_round_trips_through_percent_encoding() {
        let _guard = lock();
        let mut program = compile();
        let program = std::cell::RefCell::new(&mut program);
        let strings = proptest::collection::vec(any::<char>(), 0..64)
            .prop_map(|chars| chars.into_iter().collect::<String>());
        TestRunner::default()
            .run(&strings, |text| {
                let mut program = program.borrow_mut();
                let encoded = call(&mut program, "encode", &text);
                let mut expected = String::new();
                for byte in text.bytes() {
                    if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
                        expected.push(char::from(byte));
                    } else {
                        write!(&mut expected, "%{byte:02X}").unwrap();
                    }
                }
                prop_assert_eq!(&encoded, &expected);
                let decoded = call(&mut program, "decode", &encoded);
                prop_assert_eq!(decoded, text);
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn unescaped_unicode_is_an_identity() {
        let _guard = lock();
        let mut program = compile();
        let program = std::cell::RefCell::new(&mut program);
        let strings = proptest::collection::vec(any::<char>(), 0..64)
            .prop_map(|chars| chars.into_iter().filter(|c| *c != '%').collect::<String>());
        TestRunner::default()
            .run(&strings, |text| {
                prop_assert_eq!(call(&mut program.borrow_mut(), "decode", &text), text);
                Ok(())
            })
            .unwrap();
    }
}
