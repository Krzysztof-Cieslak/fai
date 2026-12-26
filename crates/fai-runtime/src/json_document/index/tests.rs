//! Native checks of the owned index, syntax and text storage.

use super::*;

fn render(doc: &Document) -> Vec<u8> {
    let mut bytes = Vec::new();
    write(&doc.nodes, &doc.text, *doc.nodes.last().unwrap(), &mut bytes);
    bytes
}

#[track_caller]
fn rejected(source: &[u8], offset: usize, message: &'static str) {
    assert_eq!(parse(source, 256).err(), Some((offset, message)));
}

#[test]
fn owned_text_has_decoded_bytes_without_delimiters() {
    let mut input = br#"{"\u0061":["a\u0000b",-3.2e+7,true,null]}"#.to_vec();
    let doc = parse(&input, 256).unwrap();
    input.fill(0);
    assert_eq!(doc.text, b"aa\0b-3.2e+7");
    assert_eq!(render(&doc), br#"{"a":["a\u0000b",-3.2e+7,true,null]}"#);
}

#[test]
fn node_capacity_is_inside_the_tagged_range() {
    let token = Node::new(OBJECT, LIMIT, LIMIT);
    assert_eq!(token.0 & 1, 1);
    assert_eq!(token.0, crate::imm_int(token.0 >> 1));
    assert_eq!((token.tag(), token.start(), token.len()), (OBJECT, LIMIT, LIMIT));
    assert!(token.0 > 0);
}

#[test]
fn escapes_share_a_decoded_representation() {
    let raw = parse(r#"{"🙃":"a/b"}"#.as_bytes(), 1).unwrap();
    let escaped = parse(br#"{"\uD83D\uDE43":"\u0061\/b"}"#, 1).unwrap();
    assert_eq!(raw.text, escaped.text);
    assert_eq!(raw.nodes, escaped.nodes);
}

#[test]
fn all_short_escapes_round_trip() {
    let doc = parse(br#"["\"\\\/\b\f\n\r\t\u0000\u001f"]"#, 1).unwrap();
    assert_eq!(doc.text, b"\"\\/\x08\x0c\n\r\t\0\x1f");
    assert_eq!(render(&doc), br#"["\"\\/\b\f\n\r\t\u0000\u001f"]"#);
}

#[test]
fn every_ascii_control_is_escaped() {
    let control: Vec<u8> = (0..32).collect();
    let mut out = vec![b'"'];
    escape(&mut out, &control);
    out.push(b'"');
    let decoded: String = serde_json::from_slice(&out).unwrap();
    assert_eq!(decoded.as_bytes(), control);
    assert_eq!(parse(&out, 0).unwrap().text, control);
}

#[test]
fn large_exponents_and_negative_zero_do_not_narrow() {
    let text = br#"[-0,1.00e+00023,1.2E-999999999999999999999,99999999999999999999999]"#;
    assert_eq!(render(&parse(text, 1).unwrap()), text);
}

#[test]
fn empty_objects_contribute_no_fields() {
    let doc = parse(b"{}", 1).unwrap();
    let mut out = b"prefix".to_vec();
    members(&doc.nodes, &doc.text, doc.nodes[0], &mut out);
    assert_eq!(out, b"prefix");
}

#[test]
fn included_fields_preserve_nested_container_markers() {
    let doc = parse(br#"{"a":{"b":[{},[],13]},"c":[[]],"d":{}}"#, 4).unwrap();
    let mut out = b"prefix:".to_vec();
    members(&doc.nodes, &doc.text, *doc.nodes.last().unwrap(), &mut out);
    assert_eq!(out, br#"prefix:"a":{"b":[{},[],13]},"c":[[]],"d":{}"#);
}

#[test]
fn an_included_pair_can_fill_both_windows() {
    let input = br#"{"1234567890abcdef":"0123456789ABCDEF"}"#;
    let doc = parse(input, 1).unwrap();
    let mut out = b"start:".to_vec();
    assert!(short_field(&mut out, doc.nodes[0], doc.nodes[1], &doc.text));
    assert_eq!(out, br#"start:"1234567890abcdef":"0123456789ABCDEF""#);
}

#[test]
fn short_fields_do_not_copy_adjacent_text_or_quote_numbers() {
    let input = br#"{"":"","n":-1.300e-2,"quoted\"":"\u0001","long":"abcdefghijklmnopq","tail":2}"#;
    let doc = parse(input, 1).unwrap();
    let mut out = Vec::new();
    members(&doc.nodes, &doc.text, *doc.nodes.last().unwrap(), &mut out);
    assert_eq!(out, &input[1..input.len() - 1]);
}

#[test]
fn a_partial_final_window_leaves_output_unchanged() {
    let input = br#"{"key":"val"}"#;
    let doc = parse(input, 1).unwrap();
    let mut out = b"start:".to_vec();
    assert!(!short_field(&mut out, doc.nodes[0], doc.nodes[1], &doc.text));
    assert_eq!(out, b"start:");
}

#[test]
fn duplicate_detection_compares_decoded_keys_in_small_objects() {
    let doc = parse(br#"[{"ab":1,"a\u0062":2}]"#, 2).unwrap();
    assert!(!unique(&doc.nodes, &doc.text));
}

#[test]
fn duplicate_detection_includes_unused_large_objects() {
    let names = (0..10000).map(|i| format!("\"key{i}\":0")).collect::<Vec<_>>().join(",");
    let doc = parse(format!("{{{names},\"key99\\u0039\\u0039\":1}}").as_bytes(), 1).unwrap();
    assert!(!unique(&doc.nodes, &doc.text));
}

#[test]
fn keys_in_distinct_scopes_are_independent() {
    let doc = parse(br#"{"key":[{"key":1},{"key":2,"KEY":3}]}"#, 3).unwrap();
    assert!(unique(&doc.nodes, &doc.text));
}

#[test]
fn a_name_filter_collision_needs_exact_equality() {
    let doc = parse(br#"{"a1z":0,"a2z":1,"a3z":2,"a4z":3,"a5z":4}"#, 1).unwrap();
    assert!(unique(&doc.nodes, &doc.text));
}

#[test]
fn empty_names_still_match_in_a_filtered_object() {
    let doc = parse(br#"{"":0,"a":1,"b":2,"c":3,"":4}"#, 1).unwrap();
    assert!(!unique(&doc.nodes, &doc.text));
}

fn duplicate_at_end(count: usize) {
    let pairs = (1..count).map(|i| format!("\"key{i}\":0")).collect::<Vec<_>>().join(",");
    let doc = parse(format!("{{{pairs},\"key\\u0031\":1}}").as_bytes(), 1).unwrap();
    assert!(!unique(&doc.nodes, &doc.text));
}

#[test]
fn the_last_filtered_name_matches_an_escaped_duplicate() {
    duplicate_at_end(64);
}

#[test]
fn the_first_wide_object_checks_escaped_names() {
    duplicate_at_end(65);
}

#[test]
fn deep_parsing_and_emission_are_iterative() {
    let text = format!("{}42{}", "[{\"a\":".repeat(25000), "}]".repeat(25000));
    let doc = parse(text.as_bytes(), 50000).unwrap();
    assert!(unique(&doc.nodes, &doc.text));
    assert_eq!(render(&doc), text.as_bytes());
}

fn independent(text: &[u8]) -> Vec<u8> {
    let doc = parse(text, 100_000).unwrap();
    detached::copy(&doc.nodes, &doc.text, *doc.nodes.last().unwrap())
}

fn detached_text(text: &[u8]) -> Vec<u8> {
    let selected = independent(text);
    let mut out = vec![b'{'];
    detached::write(&selected, &mut out);
    out.push(b'}');
    out
}

#[test]
fn no_tokens_for_an_empty_member_list() {
    assert!(independent(b"{}").is_empty());
    assert_eq!(detached_text(b"{ }"), b"{}");
}

#[test]
fn detached_strings_keep_their_decoded_data() {
    let decoded = independent(br#"{"\u00e9":"a\/b"}"#);
    let other = independent("{\"é\":\"a/b\"}".as_bytes());
    assert_eq!(decoded, other);
    assert_eq!(&decoded[..4], &4_u32.to_le_bytes());
    assert_eq!(&decoded[6..decoded.len() - 16], "éa/b".as_bytes());
}

#[test]
fn detached_empty_names_and_values_cost_one_code_each() {
    let fields = independent(br#"{"":"","":false,"":null}"#);
    assert_eq!(fields.len(), 4 + 6 + 16);
    assert_eq!(&fields[..4], &12_u32.to_le_bytes());
}

#[test]
fn detached_escape_codes_cover_every_control_quote_and_backslash() {
    let escaped: String = (0..=31_u8).chain([b'"', b'\\']).map(char::from).collect();
    let quoted = serde_json::to_string(&escaped).unwrap();
    let text = format!("{{{quoted}:[{quoted},{quoted}],{quoted}:{quoted}}}");
    assert_eq!(detached_text(text.as_bytes()), text.as_bytes());
}

#[test]
fn detached_code_order_still_compares_kind_and_length_before_payload() {
    // Identical count prefixes. Number precedes text, and a shorter
    // decoded name precedes a longer name even if its first byte is larger.
    assert!(independent(br#"{"x":0}"#) < independent(br#"{"x":""}"#));
    assert!(independent(br#"{"z":0}"#) < independent(br#"{"aa":0}"#));
    assert!(independent(br#"{"x":"\""}"#) < independent(br#"{"x":"\\"}"#));
}

#[test]
fn detached_length_order_preserves_the_low_byte_boundary() {
    // A name, array opening, 125 booleans and array closing give 128
    // tokens, or 256 logical components in the little-endian prefix.
    let members = |n| {
        let text = format!("{{\"a\":[{}]}}", vec!["false"; n].join(","));
        independent(text.as_bytes())
    };
    let last = members(124);
    let next = members(125);
    assert_eq!(&last[..4], &[254, 0, 0, 0]);
    assert_eq!(&next[..4], &[0, 1, 0, 0]);
    assert!(next < last);
}

#[test]
fn detached_maximum_delimiters_fit_the_last_slot_of_a_full_group() {
    let text = format!("{{\"a\":[{}]}}", vec!["false"; 254].join(","));
    let fields = independent(text.as_bytes());
    let mut out = b"prefix:{".to_vec();
    detached::write(&fields, &mut out);
    out.push(b'}');
    assert_eq!(out, format!("prefix:{text}").as_bytes());
}

#[test]
fn detached_delimiters_cover_first_and_later_values_of_every_kind() {
    let text = br#"{"a":[null,false,true,7,"x",[],{}],"b":[false,null],"c":[true],"d":[1],"e":[""],"f":[[[]]],"g":[{},{"":[]}]}"#;
    assert_eq!(detached_text(text), text);
}

#[test]
fn detached_fields_preserve_exact_duplicate_and_numeric_order() {
    let text = br#"{"long number":-123456789012345678901234567890.000e-50000,"long number":-0,"a":[0,1.2345678901234567890123456789e308]}"#;
    assert_eq!(detached_text(text), text);
}

#[test]
fn detached_chunks_can_divide_a_scalar_and_start_and_end_with_escapes() {
    let text = r#"{"0123456789abcde🎉":"0123456789abcde🎉","\"a\\":"\u0000\b\f\n\r\t\u001f","𐀀":["\n","é🙂0123456789abcde✨\"\\"]}"#;
    assert_eq!(detached_text(text.as_bytes()), text.as_bytes());
}

#[test]
fn detached_fields_grow_across_multiple_output_windows() {
    let long = "a".repeat(16384);
    let text = format!(r#"{{"{long}":"{long}","next{long}":["{long}","{long}"]}}"#);
    assert_eq!(detached_text(text.as_bytes()), text.as_bytes());
}

#[test]
fn a_deep_object_detaches_and_renders_on_a_bounded_stack() {
    let text = format!(r#"{{"v":{}42{}}}"#, "[{\"a\":".repeat(25000), "}]".repeat(25000));
    assert_eq!(detached_text(text.as_bytes()), text.as_bytes());
}

mod detached_proptests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn short_names_and_values_match_the_document_writer(
            left in 0..=17usize,
            right in 0..=17usize,
            digits in 1..=18usize,
            rows in 0..=128usize,
        ) {
            let name = "k".repeat(left);
            let value = "v".repeat(right);
            let number = "8".repeat(digits);
            let pair = format!(r#""{name}":["{value}",{number},{number},"{value}"]"#);
            let text = format!("{{{}}}", vec![pair; rows].join(","));
            let reference = render(&parse(text.as_bytes(), 8).unwrap());
            prop_assert_eq!(detached_text(text.as_bytes()), reference);
        }

        #[test]
        fn escaped_strings_match_the_document_writer(
            names in prop::collection::vec((any::<String>(), any::<String>()), 0..12)
        ) {
            let pairs = names.iter().map(|(key, value)| {
                let k = serde_json::to_string(key).unwrap();
                let v = serde_json::to_string(value).unwrap();
                format!(r#"{k}:[{v},{{{k}:{v}}},null,true,{v}]"#)
            }).collect::<Vec<_>>();
            let input = format!("{{{}}}", pairs.join(","));
            let reference = render(&parse(input.as_bytes(), 8).unwrap());
            prop_assert_eq!(detached_text(input.as_bytes()), reference);
        }
    }
}

#[test]
fn excessive_nesting_stops_at_the_opening_delimiter() {
    let input = vec![b'['; 100_000];
    assert_eq!(parse(&input, 256).err(), Some((256, "maximum JSON nesting exceeded")));
}

#[test]
fn invalid_utf8_is_rejected_before_json_syntax() {
    rejected(b" \x00\xed\xa0\x80", 2, "invalid UTF-8");
}

#[test]
fn bom_is_not_json_whitespace() {
    rejected(b"\xef\xbb\xbf{}", 0, "expected JSON value");
}

#[test]
fn literal_outside_an_object_cannot_follow_the_root() {
    rejected(b"{} \ttrue", 4, "unexpected text after JSON value");
}

#[test]
fn trailing_array_comma_requires_a_value() {
    rejected(b"[1, ]", 4, "expected JSON value");
}

#[test]
fn trailing_object_comma_requires_a_name() {
    rejected(br#"{"n":12,}"#, 8, "expected object member name");
}

#[test]
fn closing_delimiters_have_to_match() {
    rejected(br#"[{"a":false]}"#, 11, "expected comma or closing brace");
}

#[test]
fn missing_comma_is_located_at_the_next_value() {
    rejected(br#"[2 3]"#, 3, "expected comma or closing bracket");
}

#[test]
fn literal_mismatch_reports_first_difference() {
    rejected(b"[fals]", 5, "invalid JSON literal");
}

#[test]
fn lookahead_retains_value_bytes_across_names_and_nested_containers() {
    let text = b" \r[ \ttrue, null, { \"a\" :\n [  ], \"b\" : { }, \"c\" : -7.00e+3 },false ]\n";
    let expected = br#"[true,null,{"a":[],"b":{},"c":-7.00e+3},false]"#;
    assert_eq!(render(&parse(text, 3).unwrap()), expected);
}

#[test]
fn missing_value_after_a_spaced_colon_reports_eof() {
    rejected(b"{\"a\" : \r\n  ", 11, "expected JSON value");
}

#[test]
fn a_nul_at_an_array_value_is_not_ignored() {
    rejected(b"[1,\0]", 3, "expected JSON value");
}

#[test]
fn form_feed_between_tokens_is_not_whitespace() {
    rejected(b"[false,  \x0cnull]", 9, "expected JSON value");
}

#[test]
fn truncated_literal_only_counts_matching_input_bytes() {
    rejected(b"  \t[ f", 6, "invalid JSON literal");
}

#[test]
fn literal_mismatch_after_a_multibyte_name_has_a_byte_offset() {
    rejected(r#"{"猫": nulX}"#.as_bytes(), 11, "invalid JSON literal");
}

#[test]
fn minus_requires_an_integer() {
    rejected(b"[-]", 2, "expected digit");
}

#[test]
fn reject_leading_zero_before_fraction() {
    rejected(b"-01.2", 2, "leading zero in number");
}

#[test]
fn fraction_requires_digits() {
    rejected(b"1.e2", 2, "expected fractional digit");
}

#[test]
fn signed_exponent_requires_digits() {
    rejected(b"10e-", 4, "expected exponent digit");
}

#[test]
fn complete_digit_windows_stop_at_the_next_delimiter() {
    let input = b"[-12345678.9876543210123456e+0000000012345678,4]";
    assert_eq!(render(&parse(input, 1).unwrap()), input);
}

#[test]
fn missing_fraction_precedes_a_full_window_of_text() {
    rejected(b"[12345678. 12345678]", 10, "expected fractional digit");
}

#[test]
fn nul_is_not_an_end_of_input_marker() {
    rejected(b"\"a\0b\"", 2, "unescaped control character");
}

#[test]
fn incomplete_text_reports_eof() {
    rejected(b"\"unfinished", 11, "unterminated string");
}

#[test]
fn incomplete_escape_reports_eof() {
    rejected(b"\"\\", 2, "invalid string escape");
}

#[test]
fn malformed_escape_reports_non_hex_digit() {
    rejected(br#""\u00zz""#, 5, "expected hexadecimal escape digit");
}

#[test]
fn a_truncated_escape_locates_the_first_missing_digit() {
    rejected(br#""\uAaF"#, 6, "expected hexadecimal escape digit");
}

#[test]
fn a_bad_digit_in_the_second_surrogate_uses_its_own_offset() {
    rejected(br#""\uD83D\uDcx0""#, 11, "expected hexadecimal escape digit");
}

#[test]
fn adjacent_mixed_case_escapes_emit_the_exact_scalars() {
    let doc = parse(br#""\uaBcD\u00eF\uFfFf""#, 0).unwrap();
    assert_eq!(doc.text, "\u{abcd}ï\u{ffff}".as_bytes());
}

#[test]
fn lone_low_surrogate_is_not_a_scalar() {
    rejected(br#""\udc00""#, 3, "unpaired low surrogate");
}

#[test]
fn high_surrogate_needs_a_second_escape() {
    rejected(br#""\uD800x""#, 7, "expected low-surrogate escape");
}

#[test]
fn high_surrogate_cannot_be_followed_by_a_bmp_escape() {
    rejected(br#""\ud800\u0041""#, 9, "expected low surrogate");
}

#[test]
fn surrogate_boundaries_decode_to_scalars() {
    let doc = parse(br#""\ud800\udc00\udbff\udfff""#, 0).unwrap();
    assert_eq!(doc.text, "\u{10000}\u{10ffff}".as_bytes());
}

mod proptests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn a_hex_window_agrees_with_individual_ascii_digits(
            prefix in proptest::collection::vec(any::<u8>(), 0..16),
            digits in proptest::collection::vec(prop_oneof![b'0'..=b'9', b'a'..=b'f', b'A'..=b'F'], 0..=4),
            rest in proptest::collection::vec(any::<u8>(), 0..12)
        ) {
            let at = prefix.len();
            let input = [prefix, digits, rest].concat();
            let mut reader = Reader {
                input: &input,
                at,
                text: Vec::new(),
                nodes: Vec::new(),
                pending: Vec::new(),
            };
            let n = input[at..].iter().take(4).take_while(|b| b.is_ascii_hexdigit()).count();
            if n == 4 {
                let value = std::str::from_utf8(&input[at..at+4]).unwrap();
                prop_assert_eq!(reader.hex(), Ok(u32::from_str_radix(value, 16).unwrap()));
                prop_assert_eq!(reader.at, at + 4);
            } else {
                prop_assert_eq!(reader.hex(), Err((at + n, "expected hexadecimal escape digit")));
            }
        }

        #[test]
        fn including_members_matches_the_contents_of_full_output(
            key in any::<String>(), value in any::<String>(), number in any::<i64>()
        ) {
            let name = serde_json::to_string(&key).unwrap();
            let string = serde_json::to_string(&value).unwrap();
            let input = format!(r#"{{{name}:{string},"n":{number},"more":[{name},0]}}"#);
            let doc = parse(input.as_bytes(), 2).unwrap();
            let full = render(&doc);
            let mut part = vec![b'!'];
            members(&doc.nodes, &doc.text, *doc.nodes.last().unwrap(), &mut part);
            prop_assert_eq!(part[0], b'!');
            prop_assert_eq!(&part[1..], &full[1..full.len()-1]);
        }

        #[test]
        fn digit_windows_stop_at_the_first_nondigit(
            digits in proptest::collection::vec(b'0'..=b'9', 0..100),
            tail in proptest::collection::vec(any::<u8>(), 0..32)
        ) {
            let input = [digits, tail].concat();
            let mut reader = Reader {
                input: &input,
                at: 0,
                text: Vec::new(),
                nodes: Vec::new(),
                pending: Vec::new(),
            };
            let n = input.iter().take_while(|b| b.is_ascii_digit()).count();
            let result = reader.digits("digit");
            prop_assert_eq!(reader.at, n);
            prop_assert_eq!(result, if n == 0 { Err((0, "digit")) } else { Ok(()) });
        }

        #[test]
        fn name_checks_agree_with_an_ordered_set(
            keys in proptest::collection::vec("[a-d]{0,6}", 0..85)
        ) {
            let distinct = keys.iter().collect::<std::collections::BTreeSet<_>>().len();
            let pairs = keys.iter().map(|s| format!("\"{s}\":0")).collect::<Vec<_>>();
            let input = format!("{{{}}}", pairs.join(","));
            let doc = parse(input.as_bytes(), 1).unwrap();
            prop_assert_eq!(unique(&doc.nodes, &doc.text), distinct == keys.len());
        }

        #[test]
        fn scan_stops_at_the_first_special_byte(
            prefix in proptest::collection::vec(0x20u8..=255, 0..300),
            suffix in proptest::collection::vec(any::<u8>(), 0..128)
        ) {
            let bytes = [prefix, suffix].concat();
            let expected = bytes.iter().position(|&b| special(b)).unwrap_or(bytes.len());
            prop_assert_eq!(scan(&bytes), expected);
        }

        #[test]
        fn strings_round_trip_through_an_independent_parser(text in any::<String>()) {
            let wire = serde_json::to_vec(&text).unwrap();
            let doc = parse(&wire, 0).unwrap();
            let output = render(&doc);
            prop_assert_eq!(serde_json::from_slice::<String>(&output).unwrap(), text);
        }

        #[test]
        fn arbitrary_input_reports_an_in_bounds_error_or_round_trips(
            bytes in proptest::collection::vec(any::<u8>(), 0..1024)
        ) {
            match parse(&bytes, 30) {
                Err((offset, _)) => prop_assert!(offset <= bytes.len()),
                Ok(doc) => {
                    let next = parse(&render(&doc), 30).unwrap();
                    prop_assert_eq!(doc.text, next.text);
                    prop_assert_eq!(doc.nodes, next.nodes);
                }
            }
        }
    }
}
