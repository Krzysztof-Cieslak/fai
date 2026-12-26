//! Ownership and layout checks at the native document boundary.

use super::*;
use crate::{fai_drop, fai_dup, live_bytes, live_count, make_bytes, make_int, make_str};

fn live() -> (i64, i64) {
    (live_count(), live_bytes())
}

fn bytes(value: Value) -> Vec<u8> {
    // SAFETY: each checked result is an owned Bytes and stays live for the copy.
    unsafe { crate::bytes_bytes(value).to_vec() }
}

fn embedded(doc: Value) -> Value {
    assert_eq!(fai_data_tag(doc), imm_int(0));
    let product = field(doc, 0);
    let array = field(product, 0);
    let text = field(product, 1);
    let root = *slots(&array).last().unwrap();
    let view = data(0, &[fai_dup(array), fai_dup(text), root]);
    data(6, &[view])
}

#[test]
fn parsing_borrows_input_and_owns_the_depth_on_success() {
    let _guard = crate::tests::lock();
    let baseline = live();
    let source = br#" [ "original", 2e333 ] "#;
    let input = make_bytes(source);
    let parsed = fai_json_document_parse_borrowed(input, make_int(i64::MAX));
    assert_eq!(bytes(input), source);
    let view = embedded(parsed);
    fai_drop(input);
    fai_drop(parsed);
    let result = fai_json_document_encode_borrowed(view);
    fai_drop(view);
    assert_eq!(bytes(result), br#"["original",2e333]"#);
    fai_drop(result);
    assert_eq!(live(), baseline);
}

#[test]
fn a_negative_boxed_depth_releases_only_the_consumed_owner() {
    let _guard = crate::tests::lock();
    let baseline = live();
    let text = make_bytes(b"[1]");
    let limit = make_int(i64::MIN);
    let error = fai_json_document_parse_borrowed(text, fai_dup(limit));
    assert_eq!(fai_data_tag(error), imm_int(1));
    assert_eq!(field(field(error, 0), 0), imm_int(0));
    assert_eq!(crate::read_int(limit), i64::MIN);
    assert_eq!(bytes(text), b"[1]");
    fai_drop(error);
    fai_drop(limit);
    fai_drop(text);
    assert_eq!(live(), baseline);
}

#[test]
fn name_checks_and_rendering_leave_the_index_unchanged() {
    let _guard = crate::tests::lock();
    let baseline = live();
    let input = make_bytes(br#"{"key":{"a":true,"\u0061":false}}"#);
    let parsed = fai_json_document_parse_borrowed(input, make_int(3));
    fai_drop(input);
    let item = embedded(parsed);
    let pair = field(parsed, 0);
    let original = fai_json_document_encode_borrowed(item);
    let unique = fai_json_document_unique_borrowed(field(pair, 0), field(pair, 1));
    assert_eq!(unique, crate::from_bool(false));
    fai_drop(parsed);
    let after = fai_json_document_encode_borrowed(item);
    fai_drop(item);
    assert_eq!(bytes(original), br#"{"key":{"a":true,"a":false}}"#);
    assert_eq!(bytes(original), bytes(after));
    fai_drop(original);
    fai_drop(after);
    assert_eq!(live(), baseline);
}

#[test]
fn constructed_strings_can_borrow_a_unicode_slice() {
    let _guard = crate::tests::lock();
    let baseline = live();
    let middle = "🙂\"a\n".repeat(64);
    let source = make_str(&format!("!{middle}?"));
    let window = crate::fai_string_substring_raw(1, middle.chars().count() as i64, source);
    let string = data(3, &[window]);
    let marked = crate::fai_mark_shared(string);
    let result = fai_json_document_encode_borrowed(marked);
    fai_drop(marked);
    assert_eq!(serde_json::from_slice::<String>(&bytes(result)).unwrap(), middle);
    fai_drop(result);
    assert_eq!(live(), baseline);
}

#[test]
fn constructed_arrays_and_final_releases_use_bounded_stack() {
    let _guard = crate::tests::lock();
    let baseline = live();
    let mut root = data(2, &[make_int(i64::MIN)]);
    for _ in 0..20_000 {
        root = data(4, &[crate::fai_array_repeat(imm_int(1), root)]);
    }
    let result = fai_json_document_encode_borrowed(root);
    fai_drop(root);
    let expected = format!("{}{}{}", "[".repeat(20_000), i64::MIN, "]".repeat(20_000));
    assert_eq!(bytes(result), expected.as_bytes());
    fai_drop(result);
    assert_eq!(live(), baseline);
}

fn one_row(column: Value) -> Value {
    let columns = crate::fai_array_repeat(imm_int(1), column);
    data(7, &[data(0, &[imm_int(1), columns])])
}

#[test]
fn copied_members_survive_the_last_document_owner() {
    let _guard = crate::tests::lock();
    let baseline = live();
    let original = br#"{"a":[1,"two",true,null],"a":{"v":1e+10}}"#;
    let input = make_bytes(original);
    let parsed = fai_json_document_parse_borrowed(input, imm_int(5));
    fai_drop(input);
    let view = embedded(parsed);
    fai_drop(parsed);
    let copy = fai_json_document_copy_members_borrowed(field(view, 0));
    let check = fai_json_document_encode_borrowed(view);
    assert_eq!(bytes(check), original);
    fai_drop(view);
    fai_drop(check);
    assert_eq!(live_count(), baseline.0 + 1);
    let members = data(1, &[copy]);
    let column = data(0, &[crate::fai_array_repeat(imm_int(1), members)]);
    let shared = crate::fai_mark_shared(one_row(column));
    let result = fai_json_document_encode_borrowed(shared);
    fai_drop(shared);
    assert_eq!(bytes(result), [b"[".as_slice(), original, b"]"].concat());
    fai_drop(result);
    assert_eq!(live(), baseline);
}

#[test]
fn a_shared_column_retains_full_width_integers_after_encoding() {
    let _guard = crate::tests::lock();
    let baseline = live();
    let cells = crate::fai_array_repeat(imm_int(2), make_int(i64::MAX));
    let rows = one_row(data(1, &[make_str("a\n"), fai_dup(cells)]));
    let shared = crate::fai_mark_shared(rows);
    let result = fai_json_document_encode_borrowed(shared);
    fai_drop(shared);
    assert_eq!(bytes(result), br#"[{"a\n":9223372036854775807}]"#);
    assert_eq!(crate::read_int(slots(&cells)[1]), i64::MAX);
    fai_drop(cells);
    fai_drop(result);
    assert_eq!(live(), baseline);
}

#[test]
fn nested_value_columns_resume_without_native_recursion() {
    let _guard = crate::tests::lock();
    let baseline = live();
    let mut root = imm_int(0);
    let name = make_str("key");
    for _ in 0..10000 {
        let items = crate::fai_array_repeat(imm_int(1), root);
        root = one_row(data(4, &[fai_dup(name), items]));
    }
    fai_drop(name);
    let result = fai_json_document_encode_borrowed(root);
    fai_drop(root);
    let expected = format!("{}null{}", "[{\"key\":".repeat(10000), "}]".repeat(10000));
    assert_eq!(bytes(result), expected.as_bytes());
    fai_drop(result);
    assert_eq!(live(), baseline);
}
