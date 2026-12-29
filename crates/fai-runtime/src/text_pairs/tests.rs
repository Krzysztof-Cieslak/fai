//! Storage-independent text values, checked ranges, and reference ownership.
use super::*;
use crate::tests::lock;
use crate::*;
use std::cmp::Ordering;

fn list(fields: &[(String, String)]) -> Value {
    let pairs: Vec<_> = fields.iter().map(|(a, b)| data(0, &[make_str(a), make_str(b)])).collect();
    fai_text_pairs_from_list(cons_list(&pairs))
}

fn indexes(values: &[i64]) -> Value {
    with_capacity(values, values.len())
}

fn with_capacity(values: &[i64], capacity: usize) -> Value {
    values.iter().fold(fai_array_with_capacity(make_int(capacity as i64)), |array, &n| {
        fai_array_push(array, make_int(n))
    })
}

fn range_parts(text: Value, offsets: Value) -> (i64, Value) {
    let mut result = FAI_UNIT;
    // SAFETY: result is one initialized, writable slot without any owned data.
    let tag = unsafe { fai_text_pairs_from_ranges_parts(text, offsets, &mut result) };
    (tag, result)
}

#[test]
fn the_native_range_result_owns_just_its_table() {
    balanced(|| {
        let text = make_str("é:🙂");
        let ranges = indexes(&[0, 2, 3, 7]);
        reset_allocations();
        let (tag, table) = range_parts(text, ranges);
        assert_eq!((tag, allocations()), (0, 1));
        assert_eq!(children(table), (text, ranges));
        let expected = list(&[("é".into(), "🙂".into())]);
        assert!(values_equal(table, expected));
        fai_drop(expected);
        fai_drop(table);
    });
}

#[test]
fn one_spare_slot_allows_an_index_to_become_its_table() {
    balanced(|| {
        let text = make_str("é:🙂");
        let index = with_capacity(&[0, 2, 3, 7], 5);
        reset_allocations();
        let (tag, table) = range_parts(text, index);
        assert_eq!((tag, table, allocations()), (0, index, 0));
        assert_eq!(children(table), (text, imm_int(4)));
        assert_eq!(fai_text_pairs_is_empty_borrowed(table), from_bool(false));
        let original = list(&[("é".into(), "🙂".into())]);
        assert_eq!(values_compare(table, original), Ordering::Equal);
        assert_eq!(values_hash(table), values_hash(original));
        let materialized = fai_text_pairs_to_list(table);
        let expected = fai_text_pairs_to_list(original);
        assert!(values_equal(materialized, expected));
        fai_drop(materialized);
        fai_drop(expected);
    });
}

#[test]
fn spare_capacity_does_not_allow_repurposing_a_retained_index() {
    balanced(|| {
        let index = with_capacity(&[0, 1, 2, 3], 16);
        let (tag, table) = range_parts(make_str("X:a"), fai_dup(index));
        assert_eq!(tag, 0);
        assert_ne!(table, index);
        assert_eq!(children(table).1, index);
        let changed = fai_array_set(index, make_int(2), make_int(0));
        assert_eq!(pairs(&table).next().unwrap().1.text, "a");
        fai_drop(changed);
        fai_drop(table);
    });
}

#[test]
fn an_atomic_index_with_one_owner_keeps_its_array_representation() {
    balanced(|| {
        let index = fai_mark_shared(with_capacity(&[0, 1, 2, 3], 5));
        let (tag, table) = range_parts(make_str("K:v"), index);
        assert_eq!(tag, 0);
        assert_ne!(table, index);
        assert_eq!(children(table).1, index);
        fai_drop(table);
    });
}

#[test]
fn inline_limit_preserves_duplicate_order_and_empty_ranges() {
    balanced(|| {
        let index = with_capacity(&[0, 1, 2, 3, 0, 1, 3, 3, 0, 1, 2, 3, 0, 1, 0, 0], 17);
        let (tag, table) = range_parts(make_str("X:a"), index);
        assert_eq!((tag, table), (0, index));
        let got = fai_text_pairs_get_all(table, make_str("x"));
        let expected = cons_list(&[make_str("a"), make_str(""), make_str("a"), make_str("")]);
        assert!(values_equal(got, expected));
        fai_drop(got);
        fai_drop(expected);
    });
}

#[test]
fn more_than_four_pairs_retain_their_original_storage() {
    balanced(|| {
        let index = with_capacity(&[0; 20], 21);
        let (tag, table) = range_parts(make_str(""), index);
        assert_eq!(tag, 0);
        assert_eq!(children(table).1, index);
        assert_eq!(pairs(&table).count(), 5);
        fai_drop(table);
    });
}

#[test]
fn an_empty_index_with_capacity_is_distinct_from_a_list() {
    balanced(|| {
        let index = with_capacity(&[], 5);
        let (tag, table) = range_parts(make_str("unused"), index);
        assert_eq!(tag, 0);
        assert_eq!(children(table).1, index);
        assert_eq!(fai_text_pairs_is_empty_borrowed(table), from_bool(true));
        assert_eq!(fai_text_pairs_to_list(table), imm_int(NIL_TAG));
    });
}

#[test]
fn inline_offsets_retain_the_source_across_threads() {
    balanced(|| {
        let index = with_capacity(&[0, 1, 2, 6], 8);
        let (tag, table) = range_parts(make_str("Y:🙂"), index);
        assert_eq!((tag, table), (0, index));
        let sent = fai_dup(fai_mark_shared(table));
        std::thread::spawn(move || {
            let result = fai_text_pairs_get(sent, make_str("y"));
            let value = fai_data_field(result, 0);
            assert_eq!(read_string(value), "🙂".as_bytes());
            fai_drop(value);
            fai_drop(result);
        })
        .join()
        .unwrap();
        assert_eq!(pairs(&table).next().unwrap().0.text, "Y");
        fai_drop(table);
    });
}

#[test]
fn a_bad_boundary_releases_an_index_with_spare_capacity() {
    balanced(|| {
        let index = with_capacity(&[0, 1, 3, 4], 5);
        let (tag, error) = range_parts(make_str("é:a"), index);
        assert_eq!(tag, 1);
        assert_eq!(read_string(error), b"invalid text-pair ranges");
        fai_drop(error);
    });
}

#[test]
fn invalid_range_parts_release_full_width_indices_and_return_only_the_error() {
    balanced(|| {
        let offsets = indexes(&[0, 1, 2, i64::MAX]);
        let input = make_str("x:y");
        reset_allocations();
        let (tag, error) = range_parts(input, offsets);
        assert_eq!((tag, allocations()), (1, 1));
        assert_eq!(read_string(error), b"invalid text-pair ranges");
        fai_drop(error);
    });
}

#[test]
fn a_rejected_utf8_boundary_leaves_shared_arguments_unchanged() {
    balanced(|| {
        let text = make_str("é:x");
        let offsets = indexes(&[0, 1, 3, 4]);
        let (tag, error) = range_parts(fai_dup(text), fai_dup(offsets));
        assert_eq!(tag, 1);
        assert_eq!(read_string(error), b"invalid text-pair ranges");
        assert_eq!(read_string(text), "é:x".as_bytes());
        // SAFETY: the retained Array Int owns all four immediate slots.
        assert_eq!(unsafe { ranges(offsets) }, &[imm_int(0), imm_int(1), imm_int(3), imm_int(4)]);
        fai_drop(error);
        fai_drop(text);
        fai_drop(offsets);
    });
}

fn render_fields(fields: &[(&str, &str)]) -> Value {
    cons_list(&fields.iter().map(|(a, b)| data(0, &[make_str(a), make_str(b)])).collect::<Vec<_>>())
}

fn labelled_fields(fields: &[(i64, &str, &str)]) -> Value {
    cons_list(
        &fields
            .iter()
            .map(|(label, a, b)| data(0, &[make_int(*label), make_str(a), make_str(b)]))
            .collect::<Vec<_>>(),
    )
}

#[test]
fn selected_rows_reverse_whole_rows_without_reversing_fields() {
    balanced(|| {
        let fields =
            labelled_fields(&[(0, "a", "é"), (1, "skip", "unused"), (2, "b", "🙂"), (0, "", "")]);
        let output = fai_text_pairs_render_rows(
            make_str("["),
            make_str("="),
            make_str(";"),
            make_str("]"),
            make_int(5),
            from_bool(true),
            fields,
        );
        // SAFETY: output owns the selected rows' copied byte contents.
        assert_eq!(unsafe { bytes_bytes(output) }, "[=;b=🙂;a=é;]".as_bytes());
        fai_drop(output);
    });
}

#[test]
fn selected_rows_consume_a_full_width_mask_but_borrow_their_fields() {
    balanced(|| {
        let empty = make_str("");
        let fields = labelled_fields(&[(0, "skip", ""), (63, "keep", "this")]);
        let before = (live_count(), live_bytes());
        let mask = make_int(i64::MIN);
        reset_allocations();
        let output = fai_text_pairs_render_rows_borrowed(
            empty,
            empty,
            empty,
            empty,
            mask,
            from_bool(false),
            fields,
        );
        assert_eq!(allocations(), 1);
        // SAFETY: output owns its bytes independently of the retained fields.
        assert_eq!(unsafe { bytes_bytes(output) }, b"keepthis");
        fai_drop(output);
        assert_eq!((live_count(), live_bytes()), before);
        fai_drop(fields);
        fai_drop(empty);
    });
}

#[test]
fn selected_rows_omit_out_of_range_labels_even_with_every_bit_selected() {
    balanced(|| {
        let fields = labelled_fields(&[
            (-1, "negative", ""),
            (64, "too high", ""),
            (i64::MAX, "full width", ""),
        ]);
        let output = fai_text_pairs_render_rows(
            make_str("["),
            make_str("="),
            make_str(";"),
            make_str("]"),
            make_int(-1),
            from_bool(true),
            fields,
        );
        // SAFETY: output is a live encoded Bytes buffer.
        assert_eq!(unsafe { bytes_bytes(output) }, b"[]");
        fai_drop(output);
    });
}

#[test]
fn selected_empty_rows_need_no_output_allocation() {
    balanced(|| {
        let empty = make_str("");
        let fields = labelled_fields(&[(0, "", ""), (1, "", "")]);
        reset_allocations();
        let output = fai_text_pairs_render_rows_borrowed(
            empty,
            empty,
            empty,
            empty,
            make_int(3),
            from_bool(true),
            fields,
        );
        assert_eq!(allocations(), 0);
        // SAFETY: output is the shared empty Bytes buffer.
        assert!(unsafe { bytes_bytes(output) }.is_empty());
        fai_drop(output);
        fai_drop(fields);
        fai_drop(empty);
    });
}

#[test]
fn row_encoding_preserves_order_unicode_empty_fields_and_separators() {
    balanced(|| {
        let fields = render_fields(&[("é", "🙂"), ("", ""), ("é", "a\0b")]);
        let encoded = fai_text_pairs_render_list(
            make_str("["),
            make_str("="),
            make_str(";"),
            make_str("]"),
            fields,
        );
        // SAFETY: the encoder returns an owned Bytes buffer.
        assert_eq!(unsafe { bytes_bytes(encoded) }, "[é=🙂;=;é=a\0b;]".as_bytes());
        fai_drop(encoded);
    });
}

#[test]
fn rendering_repeated_list_fields_leaves_their_shared_strings_alive() {
    balanced(|| {
        let text = make_str("λ\0雪");
        let pair = data(0, &[fai_dup(text), fai_dup(text)]);
        let rows = fai_mark_shared(cons_list(&[fai_dup(pair), pair]));
        let separator = make_str("=");
        let ending = make_str(";");
        let empty = make_str("");
        reset_allocations();
        let bytes = fai_text_pairs_render_list_borrowed(empty, separator, ending, empty, rows);
        assert_eq!(allocations(), 1);
        fai_drop(rows);
        fai_drop(separator);
        fai_drop(ending);
        fai_drop(empty);
        assert_eq!(read_string(text), "λ\0雪".as_bytes());
        fai_drop(text);
        // SAFETY: the result is an owned Bytes value independent of the inputs.
        assert_eq!(unsafe { bytes_bytes(bytes) }, "λ\0雪=λ\0雪;λ\0雪=λ\0雪;".as_bytes());
        fai_drop(bytes);
    });
}

#[test]
fn row_encoding_with_no_rows_keeps_only_prefix_and_suffix() {
    balanced(|| {
        let encoded = fai_text_pairs_render_list(
            make_str("left"),
            make_str("unused"),
            make_str("unused"),
            make_str("right"),
            imm_int(NIL_TAG),
        );
        // SAFETY: the encoder returns an owned Bytes buffer.
        assert_eq!(unsafe { bytes_bytes(encoded) }, b"leftright");
        fai_drop(encoded);
    });
}

#[test]
fn empty_row_encoding_uses_the_shared_empty_buffer() {
    balanced(|| {
        let empty = make_str("");
        reset_allocations();
        let encoded =
            fai_text_pairs_render_list_borrowed(empty, empty, empty, empty, imm_int(NIL_TAG));
        assert_eq!(allocations(), 0);
        // SAFETY: encoded is a Bytes value with an empty payload.
        assert!(unsafe { bytes_bytes(encoded) }.is_empty());
        fai_drop(encoded);
        fai_drop(empty);
    });
}

#[test]
fn row_encoding_borrows_inputs_and_allocates_only_the_final_buffer() {
    balanced(|| {
        let fields = render_fields(&[("one", "two"), ("three", "four")]);
        let prefix = make_str("<");
        let separator = make_str(":");
        let ending = make_str("\n");
        let suffix = make_str(">");
        let before = (live_count(), live_bytes());
        reset_allocations();
        let encoded =
            fai_text_pairs_render_list_borrowed(prefix, separator, ending, suffix, fields);
        assert_eq!(allocations(), 1);
        // SAFETY: the result is an independent byte buffer and inputs are retained.
        assert_eq!(unsafe { bytes_bytes(encoded) }, b"<one:two\nthree:four\n>");
        assert_eq!(read_string(prefix), b"<");
        assert_eq!(read_string(suffix), b">");
        fai_drop(encoded);
        assert_eq!((live_count(), live_bytes()), before);
        fai_drop(fields);
        fai_drop(prefix);
        fai_drop(separator);
        fai_drop(ending);
        fai_drop(suffix);
    });
}

#[test]
fn row_encoding_reads_string_views_without_retaining_their_base() {
    balanced(|| {
        let source = make_str("prefixé🙂suffix");
        // SAFETY: both ranges select whole UTF-8 scalars in the owned source.
        let (first, second) =
            unsafe { (make_string_slice(source, 6, 2), make_string_slice(source, 8, 4)) };
        let fields = cons_list(&[data(0, &[first, second])]);
        let output = fai_text_pairs_render_list(
            make_str(""),
            make_str(":"),
            make_str("!"),
            make_str(""),
            fields,
        );
        fai_drop(source);
        // SAFETY: the output owns its copied bytes after all source views have died.
        assert_eq!(unsafe { bytes_bytes(output) }, "é:🙂!".as_bytes());
        fai_drop(output);
    });
}

#[test]
fn row_encoding_handles_shared_input_on_another_thread() {
    balanced(|| {
        let fields = render_fields(&[("a", "b"), ("a", "c")]);
        fai_mark_shared(fields);
        let sent = fai_dup(fields);
        std::thread::spawn(move || {
            let output = fai_text_pairs_render_list(
                make_str(""),
                make_str("="),
                make_str(";"),
                make_str(""),
                sent,
            );
            // SAFETY: output is a live Bytes value owned by this thread.
            assert_eq!(unsafe { bytes_bytes(output) }, b"a=b;a=c;");
            fai_drop(output);
        })
        .join()
        .unwrap();
        let expected = render_fields(&[("a", "b"), ("a", "c")]);
        assert!(values_equal(fields, expected));
        fai_drop(expected);
        fai_drop(fields);
    });
}

#[test]
fn row_size_checks_every_component_before_wrapping() {
    assert_eq!(row_size(usize::MAX - 2, 1, 1, 1), None);
}

#[test]
fn row_size_accepts_an_exact_machine_word_sum() {
    assert_eq!(row_size(usize::MAX - 3, 1, 1, 1), Some(usize::MAX));
}

#[test]
fn large_row_encoding_allocates_and_releases_one_final_mapping() {
    balanced(|| {
        let field = make_str(&"x".repeat(4096));
        let rows: Vec<_> = (0..256).map(|_| data(0, &[fai_dup(field), fai_dup(field)])).collect();
        let fields = cons_list(&rows);
        let empty = make_str("");
        let before = allocation_stats::current();
        reset_allocations();
        let output = fai_text_pairs_render_list_borrowed(empty, empty, empty, empty, fields);
        assert_eq!(allocations(), 1);
        // SAFETY: output owns the encoded byte buffer.
        let bytes = unsafe { bytes_bytes(output) };
        assert_eq!(bytes.len(), 256 * 2 * 4096);
        assert!(bytes.iter().all(|&byte| byte == b'x'));
        fai_drop(output);
        assert_eq!(allocation_stats::current().mapped_bytes, before.mapped_bytes);
        fai_drop(fields);
        fai_drop(field);
        fai_drop(empty);
    });
}

fn view(fields: &[(String, String)], padding: &str) -> Value {
    view_with_spare(fields, padding, 0)
}

fn view_with_spare(fields: &[(String, String)], padding: &str, spare: usize) -> Value {
    let mut text = padding.to_owned();
    let mut offsets = Vec::new();
    for (first, second) in fields {
        for value in [first, second] {
            text.push('|');
            offsets.push(text.len() as i64);
            text.push_str(value);
            offsets.push(text.len() as i64);
        }
    }
    text.push_str(padding);
    let index = with_capacity(&offsets, offsets.len() + spare);
    let result = fai_text_pairs_from_ranges(make_str(&text), index);
    assert_eq!(read_int(fai_data_tag(result)), 0);
    let table = fai_data_field(result, 0);
    fai_drop(result);
    table
}

#[track_caller]
fn balanced(f: impl FnOnce()) {
    let _guard = lock();
    let before = (live_count(), live_bytes());
    f();
    assert_eq!((live_count(), live_bytes()), before);
}

#[track_caller]
fn invalid(text: &str, offsets: &[i64]) {
    balanced(|| {
        let result = fai_text_pairs_from_ranges(make_str(text), indexes(offsets));
        assert_eq!(read_int(fai_data_tag(result)), 1);
        let message = fai_data_field(result, 0);
        assert_eq!(read_string(message), b"invalid text-pair ranges");
        fai_drop(message);
        fai_drop(result);
    });
}

#[test]
fn empty_representations_compare_and_hash_equally() {
    balanced(|| {
        let a = list(&[]);
        let b = view(&[], "unused");
        assert_eq!(fai_text_pairs_is_empty_borrowed(a), from_bool(true));
        assert_eq!(fai_text_pairs_is_empty_borrowed(b), from_bool(true));
        assert!(values_equal(a, b));
        assert_eq!(values_compare(a, b), Ordering::Equal);
        assert_eq!(values_hash(a), values_hash(b));
        fai_drop(a);
        fai_drop(b);
    });
}

#[test]
fn full_enumeration_transfers_an_existing_list() {
    balanced(|| {
        let original = cons_list(&[data(0, &[make_str("X"), make_str("v")])]);
        let table = fai_text_pairs_from_list(original);
        reset_allocations();
        let output = fai_text_pairs_to_list(table);
        assert_eq!(output, original);
        assert_eq!(allocations(), 0);
        fai_drop(output);
    });
}

#[test]
fn materialized_fields_do_not_retain_the_source_buffer() {
    balanced(|| {
        let before = live_bytes();
        let table = view(&[("X".into(), "é🙂".into())], &"ignored".repeat(10000));
        let output = fai_text_pairs_to_list(table);
        assert!(live_bytes() - before < 512);
        let expected = list(&[("X".into(), "é🙂".into())]);
        let expected = fai_text_pairs_to_list(expected);
        assert!(values_equal(output, expected));
        fai_drop(output);
        fai_drop(expected);
    });
}

#[test]
fn lookup_preserves_duplicate_order_and_unicode_case_rules() {
    balanced(|| {
        let fields = [
            ("K".into(), "first".into()),
            ("K".into(), "second".into()),
            ("k".into(), "third".into()),
        ];
        let table = view(&fields, "other content");
        let name = make_str("k");
        let first = fai_text_pairs_get_borrowed(table, name);
        let first_value = fai_data_field(first, 0);
        assert_eq!(read_string(first_value), b"first");
        fai_drop(first_value);
        fai_drop(first);
        let all = fai_text_pairs_get_all_borrowed(table, name);
        let expected = cons_list(&[make_str("first"), make_str("second"), make_str("third")]);
        assert!(values_equal(all, expected));
        // SAFETY: borrowed lookups retain both live operands and their sole owners.
        unsafe {
            assert_eq!(rc_load(as_obj(table)), 1);
            assert_eq!(rc_load(as_obj(name)), 1);
        }
        fai_drop(expected);
        fai_drop(all);
        fai_drop(name);
        fai_drop(table);
    });
}

#[test]
fn missing_lookup_returns_none_without_materializing_fields() {
    balanced(|| {
        let table = view(&[("X".into(), "v".into())], "padding");
        let name = make_str("missing");
        reset_allocations();
        assert_eq!(fai_text_pairs_get_borrowed(table, name), imm_int(0));
        assert_eq!(allocations(), 0);
        fai_drop(table);
        fai_drop(name);
    });
}

#[track_caller]
fn contains(table: Value, query: &str, expected: bool) {
    let name = make_str(query);
    reset_allocations();
    assert_eq!(fai_text_pairs_contains_borrowed(table, name), from_bool(expected));
    assert_eq!(allocations(), 0);
    assert_eq!(read_string(name), query.as_bytes());
    let lower = make_str(&query.to_lowercase());
    let found = fai_text_pairs_get_borrowed(table, lower);
    assert_eq!(is_boxed(found), expected);
    fai_drop(found);
    fai_drop(lower);
    fai_drop(name);
    fai_drop(table);
}

#[test]
fn contains_borrows_the_value_in_an_indexed_header() {
    balanced(|| {
        let table = view(&[("Content-Type".into(), "a".repeat(32768))], "padding");
        contains(table, "CONTENT-TYPE", true);
    });
}

#[test]
fn contains_skips_a_missing_name_in_a_list() {
    balanced(|| contains(list(&[("A".into(), "first".into())]), "B", false));
}

#[test]
fn contains_accepts_empty_values_and_duplicate_names() {
    balanced(|| {
        let table = view(&[("A".into(), String::new()), ("a".into(), "b".into())], "");
        contains(table, "a", true);
    });
}

#[test]
fn contains_matches_an_ascii_query_to_a_unicode_name() {
    balanced(|| contains(list(&[("K".into(), "v".into())]), "K", true));
}

#[test]
fn contains_matches_a_unicode_query_to_an_ascii_name() {
    balanced(|| contains(list(&[("K".into(), "v".into())]), "K", true));
}

#[test]
fn contains_preserves_context_sensitive_lowercasing() {
    balanced(|| contains(view(&[("ΟΣ".into(), "v".into())], "suffix"), "οσ", false));
}

#[test]
fn contains_preserves_expanding_lowercase_mappings() {
    balanced(|| contains(view(&[("İ".into(), "v".into())], ""), "i\u{307}", true));
}

#[test]
fn retained_range_array_updates_cannot_change_the_table() {
    balanced(|| {
        let original = indexes(&[0, 1, 2, 3]);
        let result = fai_text_pairs_from_ranges(make_str("X:v"), fai_dup(original));
        let table = fai_data_field(result, 0);
        fai_drop(result);
        let changed = fai_array_set(original, make_int(2), make_int(0));
        let expected = list(&[("X".into(), "v".into())]);
        assert!(values_equal(table, expected));
        fai_drop(changed);
        fai_drop(expected);
        fai_drop(table);
    });
}

#[test]
fn overlapping_and_reordered_ranges_keep_their_logical_order() {
    balanced(|| {
        let result =
            fai_text_pairs_from_ranges(make_str("abc"), indexes(&[1, 3, 0, 2, 0, 0, 3, 3]));
        let table = fai_data_field(result, 0);
        fai_drop(result);
        let expected = list(&[("bc".into(), "ab".into()), ("".into(), "".into())]);
        assert!(values_equal(table, expected));
        assert_eq!(values_hash(table), values_hash(expected));
        fai_drop(table);
        fai_drop(expected);
    });
}

#[test]
fn shared_tables_mark_both_children_before_cross_thread_use() {
    balanced(|| {
        let table = view(&[("X".into(), "retained".into())], "padding");
        fai_mark_shared(table);
        let (text, index) = children(table);
        // SAFETY: these are live boxed children reached by mark_shared's graph walk.
        unsafe {
            assert_ne!(rc_load(as_obj(text)) & MT_FLAG, 0);
            assert_ne!(rc_load(as_obj(index)) & MT_FLAG, 0);
        }
        let sent = fai_dup(table);
        std::thread::spawn(move || {
            let result = fai_text_pairs_get(sent, make_str("x"));
            let value = fai_data_field(result, 0);
            assert_eq!(read_string(value), b"retained");
            fai_drop(value);
            fai_drop(result);
        })
        .join()
        .unwrap();
        assert_eq!(pairs(&table).next().unwrap().1.text, "retained");
        fai_drop(table);
    });
}

#[test]
fn rejects_an_incomplete_pair() {
    invalid("abc", &[0, 1]);
}

#[test]
fn rejects_a_full_width_negative_start() {
    invalid("abc", &[i64::MIN, 1, 1, 2]);
}

#[test]
fn rejects_a_full_width_oversized_end() {
    invalid("abc", &[0, i64::MAX, 1, 2]);
}

#[test]
fn rejects_reversed_ranges() {
    invalid("abc", &[2, 1, 1, 2]);
}

#[test]
fn rejects_split_utf8_starts() {
    invalid("éx", &[1, 2, 2, 3]);
}

#[test]
fn rejects_split_utf8_ends() {
    invalid("éx", &[0, 1, 2, 3]);
}

#[test]
fn source_string_views_are_supported() {
    balanced(|| {
        let source = make_str("prefixX:ésuffix");
        // SAFETY: [6,10) covers X:é on UTF-8 boundaries in the retained source.
        let sliced = unsafe { make_string_slice(source, 6, 4) };
        fai_drop(source);
        let result = fai_text_pairs_from_ranges(sliced, indexes(&[0, 1, 2, 4]));
        let table = fai_data_field(result, 0);
        fai_drop(result);
        let expected = list(&[("X".into(), "é".into())]);
        assert!(values_equal(table, expected));
        fai_drop(expected);
        fai_drop(table);
    });
}

#[test]
fn resetting_text_storage_releases_children_before_cell_reuse() {
    balanced(|| {
        let table = view(&[("X".into(), "value".into())], "padding");
        let token = fai_drop_reuse(table);
        let fields = [make_int(1), make_int(2), make_int(3), make_int(4)];
        // SAFETY: token owns reset storage and all four immediate fields transfer in.
        let reused = unsafe { fai_reuse(token, 0, 4, fields.as_ptr()) };
        assert_eq!(reused, table);
        fai_drop(reused);
    });
}

#[test]
fn repeated_views_have_bounded_live_and_backing_storage() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes(), allocation_stats::current());
    let observe = |rounds| {
        let result = std::thread::spawn(move || {
            let fields = [("X".to_owned(), "é🙂".to_owned())];
            let padding = "unused".repeat(6000);
            reset_allocations();
            for _ in 0..rounds {
                let table = view(&fields, &padding);
                let alias = fai_dup(table);
                let values = fai_text_pairs_to_list(table);
                assert_eq!(pairs(&alias).next().unwrap().1.text, "é🙂");
                fai_drop(values);
                fai_drop(alias);
            }
            assert_eq!((live_count(), live_bytes()), (baseline.0, baseline.1));
            let retained = allocation_stats::current();
            assert_eq!(retained.mapped_bytes, baseline.2.mapped_bytes);
            assert_eq!(retained.system_bytes, baseline.2.system_bytes);
            (peak_live_bytes(), allocation_stats::peak_bytes(), retained)
        })
        .join()
        .unwrap();
        assert_eq!(allocation_stats::current(), baseline.2);
        result
    };
    assert_eq!(observe(12), observe(1200));
}

mod proptests {
    use super::*;
    use proptest::prelude::*;

    fn fields() -> impl Strategy<Value = Vec<(String, String)>> {
        prop::collection::vec((any::<String>(), any::<String>()), 0..24)
    }

    proptest! {
        #[test]
        fn range_results_agree_with_the_uniform_entry(
            text in ".{0,48}", offsets in prop::collection::vec(prop_oneof![-2i64..100, any::<i64>()], 0..13)
        ) {
            balanced(|| {
                let input = make_str(&text);
                let positions = indexes(&offsets);
                let boxed = fai_text_pairs_from_ranges(fai_dup(input), fai_dup(positions));
                let (tag, value) = range_parts(input, positions);
                let expected = fai_data_field(boxed, 0);
                assert_eq!(tag, read_int(fai_data_tag(boxed)));
                assert!(values_equal(value, expected));
                fai_drop(expected);
                fai_drop(value);
                fai_drop(boxed);
            });
        }

        #[test]
        fn selected_row_encoding_matches_filtering_and_reversal(
            rows in prop::collection::vec((-2i64..66, any::<String>(), any::<String>()), 0..24),
            selected in any::<i64>(), reverse in any::<bool>(),
            prefix in any::<String>(), separator in any::<String>(), ending in any::<String>(), suffix in any::<String>(),
        ) {
            balanced(|| {
                let mut kept: Vec<_> = rows.iter().filter(|(label, _, _)| {
                    (0..64).contains(label) && (selected as u64) & (1u64 << *label) != 0
                }).collect();
                if reverse { kept.reverse(); }
                let mut expected = prefix.clone();
                for (_, a, b) in kept {
                    expected.push_str(a); expected.push_str(&separator);
                    expected.push_str(b); expected.push_str(&ending);
                }
                expected.push_str(&suffix);
                let refs: Vec<_> = rows.iter().map(|(label, a, b)| (*label, a.as_str(), b.as_str())).collect();
                let output = fai_text_pairs_render_rows(
                    make_str(&prefix), make_str(&separator), make_str(&ending), make_str(&suffix),
                    make_int(selected), from_bool(reverse), labelled_fields(&refs),
                );
                // SAFETY: output is retained until after its byte contents are checked.
                assert_eq!(unsafe { bytes_bytes(output) }, expected.as_bytes());
                fai_drop(output);
            });
        }

        #[test]
        fn pair_encoding_matches_plain_concatenation(
            fields in fields(), prefix in any::<String>(), separator in any::<String>(),
            ending in any::<String>(), suffix in any::<String>(),
        ) {
            balanced(|| {
                let mut expected = prefix.clone();
                for (first, second) in &fields {
                    expected.push_str(first);
                    expected.push_str(&separator);
                    expected.push_str(second);
                    expected.push_str(&ending);
                }
                expected.push_str(&suffix);
                let refs: Vec<_> = fields.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
                let output = fai_text_pairs_render_list(
                    make_str(&prefix), make_str(&separator), make_str(&ending), make_str(&suffix), render_fields(&refs),
                );
                // SAFETY: output remains owned through comparison.
                assert_eq!(unsafe { bytes_bytes(output) }, expected.as_bytes());
                fai_drop(output);
            });
        }

        #[test]
        fn storage_forms_preserve_values_and_hashes(fields in fields()) {
            balanced(|| {
                let a = list(&fields);
                let b = view(&fields, "prefix\0🙂");
                let c = view_with_spare(&fields, "different source", 1);
                assert!(values_equal(a, b) && values_equal(b, c));
                assert_eq!(values_hash(a), values_hash(b));
                assert_eq!(values_hash(b), values_hash(c));
                let materialized = fai_text_pairs_to_list(fai_dup(c));
                let original = fai_text_pairs_to_list(fai_dup(a));
                assert!(values_equal(materialized, original));
                fai_drop(materialized);
                fai_drop(original);
                fai_drop(a);
                fai_drop(b);
                fai_drop(c);
            });
        }

        #[test]
        fn ordering_matches_ordered_string_pairs(a in fields(), b in fields()) {
            balanced(|| {
                let av = view(&a, "not part of value");
                let bv = list(&b);
                assert_eq!(values_compare(av, bv), a.cmp(&b));
                assert_eq!(values_equal(av, bv), a == b);
                fai_drop(av);
                fai_drop(bv);
            });
        }
    }
}
