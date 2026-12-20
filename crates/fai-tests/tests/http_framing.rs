//! Strict HTTP framing and segmentation-independent chunk decoding.

use std::sync::Mutex;

use fai_db::{Db, Setter};

static SERIAL: Mutex<()> = Mutex::new(());

const MOCK: &str = r#"
testRead : Runtime -> Channel Bytes -> Result Bytes String / { Concurrency }
let testRead env channel =
  match env.concurrency.recv channel with
  | None -> Ok Bytes.empty
  | Some bytes -> Ok bytes

testTransport : Runtime -> Channel Bytes -> Transport { Concurrency }
let testTransport env channel = { Transport with close u = env.concurrency.close channel, recv max = testRead env channel, send bytes = Ok () }

testLoad : Runtime -> Channel Bytes -> List Bytes -> Unit / { Concurrency }
let testLoad env channel chunks =
  match chunks with
  | [] -> env.concurrency.close channel
  | chunk :: rest ->
    let _ = env.concurrency.send channel chunk
    testLoad env channel rest

testChannel : Runtime -> List Bytes -> Channel Bytes / { Concurrency }
let testChannel env chunks =
  let channel = env.concurrency.channel (List.length chunks + 1)
  let _ = testLoad env channel chunks
  channel

testStrictRead : Runtime -> Channel Bytes -> Result Bytes String / { Concurrency }
let testStrictRead env channel =
  match env.concurrency.recv channel with
  | None -> Err "unexpected body read"
  | Some bytes -> Ok bytes

testStrictTransport : Runtime -> Channel Bytes -> Transport { Concurrency }
let testStrictTransport env channel = { Transport with close u = env.concurrency.close channel, recv max = testStrictRead env channel, send bytes = Ok () }

referenceMethod : String -> Method
let referenceMethod s =
  match s with
  | "GET" -> GET
  | "POST" -> POST
  | "PUT" -> PUT
  | "DELETE" -> DELETE
  | "PATCH" -> PATCH
  | "HEAD" -> HEAD
  | "OPTIONS" -> OPTIONS
  | _ -> Custom s

referenceRequestLine : String -> Result (Method * Url * String) String
let referenceRequestLine line =
  match String.split " " line with
  | [method, target, version] ->
    if version <> "HTTP/1.0" && version <> "HTTP/1.1" then
      Err ("unsupported HTTP version: " ++ version)
    else
      match Url.parse target with
      | Err error -> Err error
      | Ok url -> Ok (referenceMethod method, url, version)
  | _ -> Err ("bad request line: " ++ line)

referenceRequestHead : String -> Result (Method * Url * Headers * String) String
let referenceRequestHead text =
  match String.split "\r\n" text with
  | [] -> Err "empty request"
  | requestLine :: headerLines ->
    match referenceRequestLine requestLine with
    | Err error -> Err error
    | Ok (method, url, version) ->
      match parseHeaderLines headerLines Headers.empty with
      | Err error -> Err error
      | Ok headers -> Ok (method, url, headers, version)

parseRequestHeadBytes : Bytes -> String -> Result (Method * Url * Headers * String) String
let parseRequestHeadBytes bytes _ =
  match parseRequestHeadMeta bytes with
  | Err error -> Err error
  | Ok (method, url, headers, version, _) -> Ok (method, url, headers, version)
"#;

#[track_caller]
fn empty_response(method: &str, wire: &str) {
    check(
        &format!(
            "let channel = testChannel env {}\nmatch parseResponse {method} (testStrictTransport env channel) with\n| Err e -> false\n| Ok response -> bodyBytes response.body = Ok Bytes.empty",
            chunks(&[wire])
        ),
        true,
    );
}

#[test]
fn head_ignores_content_length_metadata() {
    empty_response("HEAD", "HTTP/1.1 200 OK\r\nContent-Length: 900\r\n\r\n");
}

#[test]
fn absent_framing_fields_preserve_the_selected_default() {
    check(
        "framingFrom [] [] NoBody = Ok NoBody && framingFrom [] [] UntilEof = Ok UntilEof && framingFrom [] [] (SizedBody 9223372036854775807) = Ok (SizedBody 9223372036854775807)",
        false,
    );
}

#[test]
fn absent_expectations_never_touch_the_transport() {
    check(
        r#"let transport = { Transport with close _ = (), recv _ = Err "unexpected read", send _ = Err "unexpected write" }
honorExpectations transport "HTTP/1.0" [] (SizedBody 42) = Ok ()"#,
        false,
    );
}

#[test]
fn an_empty_expectation_field_is_still_rejected() {
    check(
        r#"let expected = Bytes.fromString "HTTP/1.1 417 Expectation Failed\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
let transport = { Transport with close _ = (), recv _ = Err "unexpected read", send bytes = if bytes = expected then Ok () else Err "unexpected response" }
honorExpectations transport "HTTP/1.1" [""] NoBody = Err "unsupported HTTP expectation""#,
        false,
    );
}

#[test]
fn header_search_preserves_single_byte_fragments() {
    check(
        r#"let wire = Bytes.fromString ("GET / HTTP/1.1\r\nX-Long: " ++ String.join "" (List.map (fun _ -> "x") (List.range 0 1000)) ++ "\r\n\r\n")
let pieces = List.map (fun byte -> Bytes.fromList [byte]) (Bytes.toList wire)
let input = testChannel env pieces
readHeaderProgress (testTransport env input) Bytes.empty = Ok (wire, Bytes.empty)"#,
        true,
    );
}

#[test]
fn resumed_header_search_keeps_the_first_terminator_and_surplus() {
    check(
        r#"let input = testChannel env [Bytes.fromString "GET / HTTP/1.1\r\nX: a\r", Bytes.fromString "\n\r", Bytes.fromString "\nnext\r\n\r\n"]
readHeaderProgress (testTransport env input) Bytes.empty = Ok (Bytes.fromString "GET / HTTP/1.1\r\nX: a\r\n\r\n", Bytes.fromString "next\r\n\r\n")"#,
        true,
    );
}

#[test]
fn framing_line_search_preserves_split_crlf() {
    check(
        r#"let input = testChannel env [Bytes.fromString "a", Bytes.fromString "b", Bytes.fromString "\r", Bytes.fromString "\nrest"]
readLineFrom (testTransport env input) Bytes.empty 0 0 = Ok (Bytes.fromString "ab\r\nrest", 0, 2)"#,
        true,
    );
}

#[test]
fn chunk_line_compaction_preserves_trailing_bytes_and_rebases_the_cursor() {
    check(
        r#"let input = testChannel env [Bytes.fromString "\nwire"]
readLineFrom (testStrictTransport env input) (Bytes.fromString "skippedab\r") 7 7 = Ok (Bytes.fromString "ab\r\nwire", 0, 2)"#,
        true,
    );
}

#[test]
fn framing_line_limit_is_relative_to_the_chunk_cursor() {
    check(
        r#"let t = { Transport with close _ = (), recv _ = Err "unexpected read", send _ = Ok () }
let buf = Bytes.fromString (String.padStart 8198 "a" "\r\n")
readLineFrom t buf 4 4 = Ok (buf, 4, 8196) && readLineFrom t buf 3 3 = Err "framing line too large""#,
        false,
    );
}

#[test]
fn chunk_size_overflow_does_not_hide_invalid_utf8() {
    check(
        r#"let input = Bytes.concat (Bytes.fromString "skip8000000000000000") (Bytes.fromList [255])
chunkSizeAt input 4 (Bytes.length input) = Err "invalid chunk-size line""#,
        false,
    );
}

#[test]
fn chunk_size_extension_failure_precedes_overflow() {
    check(
        r#"let input = Bytes.fromString "skip8000000000000000;bad\u{0}"
chunkSizeAt input 4 (Bytes.length input) = Err "invalid chunk extension""#,
        false,
    );
}

#[test]
fn chunked_request_keeps_original_input_and_cursor_behind_trailers() {
    check(
        r#"let t = { Transport with close _ = (), recv _ = Err "unexpected read", send _ = Ok () }
let prefix = "skipPOST /one HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n1\r\na\r\n2;test\r\nbc\r\n0\r\nX: café\r\n\r\n"
let wire = Bytes.fromString (prefix ++ "GET /two HTTP/1.1\r\n\r\n")
match parseRequestAfter t wire 4 with
| Ok { chunks, close = false, headers, method, next, rest, url } ->
  let first = receivedRequest method url headers chunks
  match parseRequestAfter t rest next with
  | Ok { close = false, next = 0, rest = tail, url = second | _ } -> rest = wire && next = Bytes.length (Bytes.fromString prefix) && bodyText first.body = Ok "abc" && Url.path second = "/two" && Bytes.isEmpty tail
  | _ -> false
| _ -> false"#,
        false,
    );
}

#[test]
fn a_lazy_chunk_pull_does_not_validate_the_next_terminator_early() {
    check(
        r#"let t = { Transport with close _ = (), recv _ = Err "unexpected read", send _ = Ok () }
let wire = Bytes.fromString "2\r\nabXY0\r\n\r\n"
match Stream.uncons (chunkedBody t wire) with
| Ok (Some (first, rest)) -> first = Bytes.fromString "ab" && Stream.toList rest = Err "invalid chunk data terminator"
| _ -> false"#,
        false,
    );
}

#[test]
fn native_header_search_matches_checked_search_over_every_subrange() {
    check(
        r#"let bytes = Bytes.fromList [0, 255, 13, 10, 13, 10, 7, 13, 10, 13, 10]
let bounds = List.range 0 (Bytes.length bytes + 1)
List.all (fun start -> List.all (fun finish -> findBoundary bytes start finish = findBoundaryChecked bytes start finish) bounds) bounds"#,
        false,
    );
}

#[test]
fn native_line_search_matches_checked_search_over_every_subrange() {
    check(
        r#"let bytes = Bytes.fromList [0, 255, 13, 10, 13, 7, 13, 10]
let bounds = List.range 0 (Bytes.length bytes + 1)
List.all (fun start -> List.all (fun finish -> findCrlf bytes start finish = findCrlfChecked bytes start finish) bounds) bounds"#,
        false,
    );
}

#[test]
fn invalid_search_bounds_keep_the_checked_first_match_behavior() {
    check(
        r#"let bytes = Bytes.fromString "\r\n\r\n"
findBoundary bytes 0 100 = Some 4 && findCrlf bytes 0 100 = Some 0 && findBoundary bytes 0 (-1) = None && findCrlf bytes 0 (-1) = None"#,
        false,
    );
}

#[test]
fn custom_head_has_the_same_body_semantics() {
    empty_response("(Custom \"HEAD\")", "HTTP/1.1 200 OK\r\nContent-Length: 900\r\n\r\n");
}

#[test]
fn no_content_does_not_wait_for_connection_eof() {
    empty_response("GET", "HTTP/1.1 204 No Content\r\n\r\n");
}

#[test]
fn not_modified_ignores_content_length_metadata() {
    empty_response("GET", "HTTP/1.1 304 Not Modified\r\nContent-Length: 900\r\n\r\n");
}

#[test]
fn informational_responses_are_skipped_across_transport_chunks() {
    check(
        &format!(
            "let channel = testChannel env {}\nmatch parseResponse GET (testStrictTransport env channel) with\n| Err e -> false\n| Ok response -> response.status = 200 && bodyText response.body = Ok \"ok\"",
            chunks(&[
                "HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 103 Early Hints\r\n",
                "Link: </asset>\r\n\r\nHTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok"
            ])
        ),
        true,
    );
}

#[test]
fn switching_protocols_is_explicitly_unsupported() {
    check(
        "let t = { Transport with close u = (), recv n = Err \"unexpected read\", send b = Ok () }\nreadHead t (Bytes.fromString \"HTTP/1.1 101 Switching Protocols\\r\\n\\r\\n\") = Err \"HTTP protocol upgrades are not supported\"",
        false,
    );
}

#[test]
fn informational_response_count_is_bounded() {
    let wire = "HTTP/1.1 100 Continue\r\n\r\n".repeat(33);
    check(
        &format!(
            "let t = {{ Transport with close u = (), recv n = Err \"unexpected read\", send b = Ok () }}\nreadHead t (Bytes.fromString {wire:?}) = Err \"too many informational HTTP responses\""
        ),
        false,
    );
}

#[test]
fn successful_connect_tunnels_are_explicitly_unsupported() {
    check(
        "responseFraming (Custom \"CONNECT\") 200 Headers.empty = Err \"CONNECT tunnels are not supported\"",
        false,
    );
}

#[test]
fn http_10_requires_explicit_keep_alive_for_pool_reuse() {
    check(
        "not (isReusable \"HTTP/1.0\" Headers.empty NoBody) && isReusable \"HTTP/1.0\" (Headers.fromList [(\"Connection\", \"keep-alive\")]) NoBody",
        false,
    );
}

#[test]
fn unsupported_http_versions_are_rejected() {
    check(
        "match parseStatusLine \"HTTP/2 200 OK\" with\n| Err e -> true\n| Ok head -> false",
        false,
    );
}

#[track_caller]
fn header_retry_hint(buffered: &str, expected: bool) {
    check(
        &format!(
            "let t = {{ Transport with close u = (), recv n = Ok Bytes.empty, send b = Ok () }}\nmatch readHeadAfter t (Bytes.fromString {buffered:?}) 0 with\n| Ok head -> false\n| Err (retry, message) -> retry = {}",
            if expected { "true" } else { "false" }
        ),
        false,
    );
}

#[test]
fn only_an_empty_response_eof_can_hint_at_a_stale_connection() {
    header_retry_hint("", true);
}

#[test]
fn a_partial_response_head_is_never_a_stale_connection_hint() {
    header_retry_hint("HTTP/1.1 200 OK\r\nContent-", false);
}

#[test]
fn a_malformed_response_head_is_not_replayable() {
    header_retry_hint("invalid\r\n\r\n", false);
}

#[test]
fn an_interim_response_prevents_a_later_eof_from_requesting_replay() {
    header_retry_hint("HTTP/1.1 100 Continue\r\n\r\n", false);
}

#[test]
fn cancellation_never_hints_at_replay() {
    check(
        "let t = { Transport with close u = (), recv n = Err \"operation cancelled\", send b = Ok () }\nreadHeadAfter t Bytes.empty 0 = Err (false, \"operation cancelled\")",
        false,
    );
}

#[test]
fn origin_form_preserves_unicode_colons_and_repeated_query_delimiters() {
    request_line_matches_reference("PATCH /café:x/😀?a=?β? HTTP/1.1");
}

#[test]
fn origin_form_preserves_an_empty_query() {
    request_line_matches_reference("HEAD /? HTTP/1.0");
}

#[test]
fn network_path_keeps_authority_parsing() {
    request_line_matches_reference("DELETE //example.org:80/a?b HTTP/1.1");
}

#[test]
fn fragment_before_question_mark_keeps_reference_semantics() {
    request_line_matches_reference("PUT /a#b?c HTTP/1.1");
}

#[test]
fn absolute_form_keeps_custom_method_spelling() {
    request_line_matches_reference("get https://example.org/café HTTP/1.1");
}

#[test]
fn extra_spaces_precede_version_and_url_errors() {
    request_line_matches_reference("GET //:bad HTTP/1.2 extra");
}

#[test]
fn unsupported_version_precedes_empty_target() {
    request_line_matches_reference("OPTIONS  HTTP/2");
}

#[test]
fn missing_separator_cannot_use_a_space_in_a_header() {
    request_line_matches_reference("POST /");
}

#[track_caller]
fn request_line_matches_reference(line: &str) {
    let text = format!("{line}\r\nX: a?b#c\r\n\r\n");
    check(
        &format!(
            "let text = {text:?}\nparseRequestHeadBytes (Bytes.fromString text) text = referenceRequestHead text"
        ),
        false,
    );
}

#[test]
fn request_body_survives_after_the_next_request_is_parsed() {
    check(
        &format!(
            r#"let channel = testChannel env {}
let t = testTransport env channel
match parseRequestAfter t Bytes.empty 0 with
| Ok {{ chunks, close = false, headers, method, next, rest, url }} ->
  let first = receivedRequest method url headers chunks
  match parseRequestAfter t rest next with
  | Ok {{ close = false, next = 0, rest = tail, url = second | _ }} -> bodyText first.body = Ok "abc" && Url.path second = "/two" && Bytes.isEmpty tail && next > 0
  | _ -> false
| _ -> false"#,
            chunks(&[
                "POST /one HTTP/1.1\r\nContent-Length: 3\r\n\r\nabcGET /two HTTP/1.1\r\n\r\n"
            ])
        ),
        true,
    );
}

#[test]
fn cursor_compaction_preserves_a_split_terminator_and_following_request() {
    check(
        r#"let input = Bytes.fromString "consumedGET /café HTTP/1.1\r\nX: α\r\n\r"
let channel = testChannel env [Bytes.fromString "\nGET /next HTTP/1.1\r\n\r\n"]
let t = testStrictTransport env channel
match parseRequestAfter t input 8 with
| Ok { chunks, close = false, headers, method, next, rest = buf, url } ->
  let first = receivedRequest method url headers chunks
  match parseRequestAfter t buf next with
  | Ok { close = false, next = 0, rest = tail, url = second | _ } -> Url.path first.url = "/café" && Headers.get "X" first.headers = Some "α" && Url.path second = "/next" && Bytes.isEmpty tail
  | _ -> false
| _ -> false"#,
        true,
    );
}

#[test]
fn cursor_header_limit_excludes_the_consumed_prefix() {
    check(
        r#"let t = { Transport with close _ = (), recv _ = Err "unexpected read", send _ = Ok () }
let input = Bytes.fromString (String.padStart 65540 "x" "\r\n\r\n")
match readHeaderFrom t input 4 4 with
| Ok (head, rest, 0) -> Bytes.length head = 65536 && Bytes.isEmpty rest && readHeaderFrom t input 3 3 = Err (false, "header block too large")
| _ -> false"#,
        false,
    );
}

#[test]
fn cursor_counts_only_the_unread_bytes_of_an_incomplete_head() {
    check(
        r#"let t = { Transport with close _ = (), recv _ = Ok Bytes.empty, send _ = Ok () }
let input = Bytes.fromString (String.padStart 65540 "x" "")
readHeaderFrom t input 4 4 = Err (false, "connection closed before end of headers") && readHeaderFrom t input 3 3 = Err (false, "header block too large")"#,
        false,
    );
}

#[test]
fn full_width_content_length_with_a_nonzero_cursor_waits_for_more_data() {
    check(
        r#"let t = { Transport with close _ = (), recv _ = Ok Bytes.empty, send _ = Ok () }
let input = Bytes.fromString "prevPOST / HTTP/1.1\r\nContent-Length: 9223372036854775807\r\n\r\nx"
match parseRequestAfter t input 4 with
| Err (ReadFailed message) -> message = "connection closed before end of body"
| _ -> false"#,
        false,
    );
}

#[test]
fn request_chunked_trailer_terminator_can_cross_transport_reads() {
    check(
        &format!(
            r#"let channel = testChannel env {}
let t = testTransport env channel
match parseRequestAfter t Bytes.empty 0 with
| Ok {{ chunks, close = false, headers, method, next, rest, url }} ->
  let first = receivedRequest method url headers chunks
  match parseRequestAfter t rest next with
  | Ok {{ close = false, next = 0, url = second | _ }} -> bodyText first.body = Ok "ab" && Url.path second = "/two"
  | _ -> false
| _ -> false"#,
            chunks(&[
                "POST /one HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n1\r",
                "\na\r\n1\r\nb\r\n0\r\nX-End: yes\r",
                "\n\r",
                "\nGET /two HTTP/1.1\r\n\r\n"
            ])
        ),
        true,
    );
}

#[test]
fn materialized_body_and_duplicate_headers_survive_the_next_request() {
    check(
        r#"let t = { Transport with close _ = (), recv _ = Err "unexpected read", send _ = Ok () }
let head = Bytes.fromString "REPORT /a?x=y HTTP/1.1\r\nX: first\r\nx: second\r\nContent-Length: 3\r\n\r\n"
let bytes = Bytes.fromList [0, 255, 128]
let tail = Bytes.fromString "GET /b HTTP/1.1\r\nConnection: close\r\n\r\n"
let input = Bytes.concatMany [head, bytes, tail]
match parseRequestAfter t input 0 with
| Ok { chunks, close = false, headers, method, next, rest, url } ->
  let request = receivedRequest method url headers chunks
  match parseRequestAfter t rest next with
  | Ok { chunks = [], close = true, method = GET, next = 0, rest = after, url = other | _ } ->
    let retained = receivedRequest method url headers chunks
    Bytes.isEmpty after && Url.path other = "/b" && request.method = Custom "REPORT" && Url.query request.url = Some "x=y" && Headers.getAll "X" request.headers = ["first", "second"] && bodyBytes request.body = Ok bytes && bodyBytes retained.body = Ok bytes
  | _ -> false
| _ -> false"#,
        false,
    );
}

#[test]
fn request_clean_eof_is_not_a_parse_failure() {
    check(
        "let t = { Transport with close u = (), recv n = Ok Bytes.empty, send b = Ok () }\nmatch parseRequestAfter t Bytes.empty 0 with\n| Err EndOfRequests -> true\n| _ -> false",
        false,
    );
}

#[test]
fn a_transport_error_between_complete_requests_is_not_clean_eof() {
    check(
        r#"let t = { Transport with close _ = (), recv _ = Err "read failure", send _ = Ok () }
match parseRequestAfter t (Bytes.fromString "GET /a HTTP/1.1\r\n\r\n") 0 with
| Ok { close = false, next, rest, url | _ } ->
  match parseRequestAfter t rest next with
  | Err (ReadFailed error) -> error = "read failure" && Url.path url = "/a"
  | _ -> false
| _ -> false"#,
        false,
    );
}

#[test]
fn a_close_decision_and_a_surplus_cursor_can_coexist() {
    check(
        r#"let t = { Transport with close _ = (), recv _ = Err "unexpected read", send _ = Ok () }
let head = Bytes.fromString "GET /last HTTP/1.0\r\nConnection: keep-alive\r\n\r\n"
let input = Bytes.concat head (Bytes.fromString "surplus")
match parseRequestAfter t input 0 with
| Ok { close = true, next, rest, url | _ } ->
  Url.path url = "/last" && rest = input && next = Bytes.length head && unread rest next = Bytes.fromString "surplus"
| _ -> false"#,
        false,
    );
}

#[test]
fn request_partial_head_eof_remains_a_parse_failure() {
    check(
        "let t = { Transport with close u = (), recv n = Ok Bytes.empty, send b = Ok () }\nmatch parseRequestAfter t (Bytes.fromString \"GET /\") 0 with\n| Err (ReadFailed message) -> message = \"connection closed before end of headers\"\n| _ -> false",
        false,
    );
}

mod proptests {
    use proptest::prelude::*;

    use super::{check, chunks, request_line_matches_reference};

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(8))]

        #[test]
        fn chunk_size_span_matches_complete_line_parser(
            raw in prop::collection::vec(any::<u8>(),0..64),
        ) {
            let bytes = raw.iter().map(u8::to_string).collect::<Vec<_>>().join(", ");
            check(&format!(
                "let line = Bytes.fromList [{bytes}]\nlet buf = Bytes.concatMany [Bytes.fromString \"prefix\", line, Bytes.fromString \"\\r\\nrest\"]\nchunkSizeAt buf 6 (6 + Bytes.length line) = parseChunkSize line"
            ), false);
        }

        #[test]
        fn request_targets_match_general_url_parsing(target in "[a-zA-Z0-9/?:#% β😀]{0,80}") {
            request_line_matches_reference(&format!("GET /{target} HTTP/1.1"));
        }

        #[test]
        fn byte_head_parser_matches_text_parser(value in ".{0,80}") {
            let text = format!("GET /path?x=1 HTTP/1.1\r\nX-Value: {value}\r\n\r\n");
            check(&format!("let text = {text:?}\nparseRequestHeadBytes (Bytes.fromString text) text = referenceRequestHead text"), false);
        }

        #[test]
        fn value_spans_match_text_parsing_for_long_unicode_and_control_values(
            chars in prop::collection::vec(any::<char>(), 0..2048),
        ) {
            let value: String = chars.into_iter().collect();
            let text = format!("GET / HTTP/1.1\r\nX: \t{value}\t \r\nY: later\r\n\r\n");
            let literal: String = text.chars().flat_map(char::escape_default).collect();
            check(&format!("let text = \"{literal}\"\nparseRequestHeadBytes (Bytes.fromString text) text = referenceRequestHead text"), false);
        }

        #[test]
        fn persistent_request_parsing_is_independent_of_fragment_boundaries(split in 0usize..127) {
            let wire = "POST /one HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nab\r\n0\r\nX-End: yes\r\n\r\nGET /two HTTP/1.1\r\n\r\n";
            let split = 1 + split % (wire.len() - 1);
            check(
                &format!(
                    r#"let channel = testChannel env {}
let t = testTransport env channel
match parseRequestAfter t Bytes.empty 0 with
| Ok {{ chunks, close = false, headers, method, next, rest, url }} ->
  let first = receivedRequest method url headers chunks
  match parseRequestAfter t rest next with
  | Ok {{ close = false, next = 0, rest = tail, url = second | _ }} -> bodyText first.body = Ok "ab" && Url.path second = "/two" && Bytes.isEmpty tail
  | _ -> false
| _ -> false"#,
                    chunks(&[&wire[..split], &wire[split..]])
                ),
                true,
            );
        }
    }
}

#[track_caller]
fn check(body: &str, concurrent: bool) {
    let _guard = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut db = fai_db::FaiDatabase::new();
    let ids = fai_types::std_lib::load_std(&mut db);
    let file = ids
        .into_iter()
        .filter_map(|id| db.source_file(id))
        .find(|file| file.path(&db).ends_with("/Http.fai"))
        .unwrap();
    let case_effect = if concurrent { " / { Concurrency }" } else { "" };
    let main_effect = if concurrent { "Concurrency, Console" } else { "Console" };
    let body = body.lines().map(|line| format!("  {line}\n")).collect::<String>();
    let source = format!(
        "{}\n{MOCK}\ntestCase : Runtime -> Bool{case_effect}\nlet testCase env =\n{body}\npublic main : Runtime -> Unit / {{ {main_effect} }}\nlet main env = env.console.writeLine (if testCase env then \"ok\" else \"failed\")\n",
        file.text(&db)
    );
    file.set_text(&mut db).to(source);
    fai_runtime::capture_start();
    let result = fai_driver::jit_run_program(&db, file);
    let out = fai_runtime::capture_take();
    assert_eq!(result.exit_code, 0, "{:?}", result.diagnostics);
    assert_eq!(out, "ok\n");
}

#[test]
fn header_token_scanner_accepts_exactly_http_tchar_bytes() {
    check(
        "List.filter (fun c -> tokenEnd (Bytes.fromList [c]) 0 1 = 1) (List.range 0 256) = Bytes.toList (Bytes.fromString \"!#$%&'*+-.0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ^_`abcdefghijklmnopqrstuvwxyz|~\")",
        false,
    );
}

#[test]
fn header_value_scanner_accepts_exactly_field_value_bytes() {
    check(
        "List.filter (fun c -> validHeaderValue (Char.toString (Option.withDefault 'x' (Char.fromCode c)))) (List.range 0 256) = 9 :: List.append (List.range 32 127) (List.range 128 256)",
        false,
    );
}

#[test]
fn native_value_class_matches_field_validation_over_all_bytes() {
    check(
        r#"let words = (0xffffffff00000200, 0x7fffffffffffffff, -1, -1)
List.all (fun c -> (Prim.bytesSpan (Bytes.fromList [c]) 0 1 words = 1) = (c = 9 || (c >= 32 && c <> 127))) (List.range 0 256)"#,
        false,
    );
}

#[test]
fn text_tokens_agree_with_the_incoming_byte_scanner() {
    check(
        "List.all (fun c -> validToken (Char.toString (Option.withDefault 'x' (Char.fromCode c))) = (tokenEnd (Bytes.fromList [c]) 0 1 = 1)) (List.range 0 256)",
        false,
    );
}

#[test]
fn request_targets_keep_spaces_controls_and_del_out_of_the_wire() {
    check(
        "List.all (fun c -> validRequestTarget (Char.toString (Option.withDefault 'x' (Char.fromCode c))) = (c > 32 && c <> 127)) (List.range 0 256)",
        false,
    );
}

#[test]
fn value_span_rejects_a_bare_carriage_return_after_a_long_prefix() {
    check(
        r#"let prefix = String.joinArray "" (Array.repeat 4096 "x")
let text = "GET / HTTP/1.1\r\nX: " ++ prefix ++ "\rY: later\r\n"
parseRequestHeadBytes (Bytes.fromString text) text = Err "invalid header field""#,
        false,
    );
}

#[test]
fn value_span_rejects_a_bare_newline_after_a_long_prefix() {
    check(
        r#"let prefix = String.joinArray "" (Array.repeat 4096 "x")
let text = "GET / HTTP/1.1\r\nX: " ++ prefix ++ "\nY: later\r\n"
parseRequestHeadBytes (Bytes.fromString text) text = Err "invalid header field""#,
        false,
    );
}

#[test]
fn value_span_preserves_long_unicode_values_and_trims_only_optional_whitespace() {
    check(
        r#"let value = String.joinArray "" (Array.repeat 1024 "é😀 ") ++ " "
let text = "GET / HTTP/1.1\r\nX: \t" ++ value ++ "\t \r\nX: second\r\n"
match parseRequestHeadBytes (Bytes.fromString text) text with
| Err _ -> false
| Ok (_, _, headers, _) -> Headers.getAll "X" headers = [value, "second"]"#,
        false,
    );
}

#[test]
fn value_span_keeps_an_all_whitespace_value_empty_at_end_of_input() {
    check(
        r#"let text = "GET / HTTP/1.1\r\nX: \t  "
match parseRequestHeadBytes (Bytes.fromString text) text with
| Err _ -> false
| Ok (_, _, headers, _) -> Headers.toList headers = [("X", "")]"#,
        false,
    );
}

#[test]
fn header_scanners_honor_view_offsets_and_empty_suffixes() {
    check(
        r#"let text = "\r" ++ String.joinArray "" (Array.repeat 640 "a") ++ "\n"
let view = String.substring 1 640 text
validToken view && validHeaderValue view && not (validHeaderValue (String.drop 1 text)) && validHeaderValue "" && not (validToken "") && not (validRequestTarget "")"#,
        false,
    );
}

#[test]
fn byte_head_parser_preserves_field_validation_over_the_byte_domain() {
    check(
        r#"let agrees text = parseRequestHeadBytes (Bytes.fromString text) text = referenceRequestHead text
let checkCode code =
  let c = Char.toString (Option.withDefault 'a' (Char.fromCode code))
  agrees ("GET / HTTP/1.1\r\nX" ++ c ++ ": value\r\n\r\n") && agrees ("GET / HTTP/1.1\r\nX: value" ++ c ++ "\r\n\r\n")
List.all checkCode (List.range 0 256)"#,
        false,
    );
}

#[test]
fn byte_head_parser_preserves_unicode_whitespace_and_duplicate_order() {
    check(
        r#"let text = "POST /café?q=😀 HTTP/1.1\r\nX: \t café 😀\t \r\nx:\r\nX: \t \r\nX: a:b\r\n\r\n"
parseRequestHeadBytes (Bytes.fromString text) text = referenceRequestHead text"#,
        false,
    );
}

#[test]
fn byte_head_parser_preserves_missing_colon_error_precedence() {
    check(
        r#"let text = "GET / HTTP/1.1\r\nbad\u{0}\r\n: invalid\r\n\r\n"
parseRequestHeadBytes (Bytes.fromString text) text = Err "header field is missing a colon""#,
        false,
    );
}

#[test]
fn invalid_name_does_not_take_a_colon_from_the_following_line() {
    check(
        r#"let text = "GET / HTTP/1.1\r\nBad name\r\nGood: field\r\n\r\n"
parseRequestHeadBytes (Bytes.fromString text) text = Err "header field is missing a colon""#,
        false,
    );
}

#[test]
fn colon_after_an_invalid_non_ascii_name_is_a_field_error() {
    check(
        r#"let text = "GET / HTTP/1.1\r\nX-É: value\r\n\r\n"
parseRequestHeadBytes (Bytes.fromString text) text = Err "invalid header field""#,
        false,
    );
}

#[test]
fn chunk_size_at_an_offset_accepts_the_last_signed_integer() {
    check(
        r#"let input = Bytes.fromString "zz0007FFFFFFFFFFFFFFfz"
chunkSizeAt input 2 21 = Ok 9223372036854775807"#,
        false,
    );
}

#[test]
fn chunk_size_overflow_still_checks_extension_controls_first() {
    check(
        r#"let line = Bytes.fromString "8000000000000000;a\u{0}"
chunkSizeAt line 0 (Bytes.length line) = Err "invalid chunk extension""#,
        false,
    );
}

#[test]
fn decimal_header_from_a_view_rejects_trailing_unicode() {
    check(
        r#"let source = "ignored" ++ String.padStart 40 "0" "0" ++ "é"
parseNumber 10 "Content-Length" (String.drop 7 source) = Err "invalid Content-Length""#,
        false,
    );
}

#[test]
fn unframed_post_preserves_pipelined_surplus_without_an_extra_read() {
    check(
        r#"let t = { Transport with close u = (), recv n = Err "unexpected read", send b = Err "unexpected write" }
let prefix = "POST /café HTTP/1.1\r\nX-Note: 🌍\r\n\r\n"
let rest = Bytes.fromString "GET /next HTTP/1.1\r\n\r\n"
let wire = Bytes.concat (Bytes.fromString prefix) rest
match parseRequestAfter t wire 0 with
| Ok { chunks, close = false, headers, method, next, rest = buf, url } ->
  let req = receivedRequest method url headers chunks
  req.method = POST && Headers.get "x-note" req.headers = Some "🌍" && bodyBytes req.body = Ok Bytes.empty && unread buf next = rest
| _ -> false"#,
        false,
    );
}

#[test]
fn unframed_http_10_without_protocol_fields_still_closes() {
    check(
        r#"let t = { Transport with close u = (), recv n = Err "unexpected read", send b = Err "unexpected write" }
match parseRequestAfter t (Bytes.fromString "GET / HTTP/1.0\r\n\r\n") 0 with
| Ok { chunks, close = true, headers, method, next = 0, rest, url } ->
  let req = receivedRequest method url headers chunks
  Bytes.isEmpty rest && bodyBytes req.body = Ok Bytes.empty
| _ -> false"#,
        false,
    );
}

#[test]
fn byte_head_parser_handles_many_fields_in_constant_stack() {
    let text = format!("GET / HTTP/1.1\r\n{}\r\n", "X: value\r\n".repeat(4000));
    check(
        &format!(
            "let text = {text:?}\nmatch parseRequestHeadBytes (Bytes.fromString text) text with\n| Ok (_, _, headers, _) -> List.length (Headers.toList headers) = 4000\n| Err _ -> false"
        ),
        false,
    );
}

#[test]
fn invalid_utf8_still_precedes_field_errors() {
    check(
        r#"let wire = Bytes.concat (Bytes.fromString "GET / HTTP/1.1\r\nBad\r\nX: ") (Bytes.fromList [255, 13, 10, 13, 10])
let t = { Transport with close u = (), recv n = Err "unexpected read", send b = Ok () }
match parseRequestAfter t wire 0 with
| Err (ReadFailed error) -> error = "request headers are not valid UTF-8"
| _ -> false"#,
        false,
    );
}

#[test]
fn collected_protocol_fields_match_ordered_header_lookups() {
    check(
        r#"let text = "GET / HTTP/1.1\r\nHost: local\r\nExpect: 100-continue\r\nEXPECT: other\r\nContent-Length: 2\r\ncontent-length: 02\r\nTransfer-Encoding: chunked\r\nConnection: keep-alive\r\nCONNECTION: close\r\nXonnection: ignored\r\n\r\n"
match parseRequestHeadMeta (Bytes.fromString text) with
| Err _ -> false
| Ok (_, _, headers, _, metadata) -> metadata.connections = Headers.getAll "Connection" headers && metadata.expectations = Headers.getAll "Expect" headers && metadata.lengths = Headers.getAll "Content-Length" headers && metadata.transfers = Headers.getAll "Transfer-Encoding" headers"#,
        false,
    );
}

#[test]
fn rejected_metadata_names_still_preserve_headers_and_unicode_values() {
    check(
        r#"let text = "GET / HTTP/1.1\r\nXxpect: café\r\nxonnection: first\r\nXontent-Length: second\r\nxransfer-encoding: third\r\nCoNnEcTiOn: close\r\nEXPECT: 100-continue\r\nContent-Length: 0\r\nTransfer-Encoding: chunked\r\n\r\n"
match parseRequestHeadMeta (Bytes.fromString text) with
| Err _ -> false
| Ok (_, _, headers, _, metadata) -> List.length (Headers.toList headers) = 8 && Headers.get "Xxpect" headers = Some "café" && metadata.connections = ["close"] && metadata.expectations = ["100-continue"] && metadata.lengths = ["0"] && metadata.transfers = ["chunked"]"#,
        false,
    );
}

#[test]
fn rejected_metadata_names_do_not_bypass_field_validation() {
    check(
        r#"let text = "GET / HTTP/1.1\r\nXonnection: bad\u{0}value\r\n\r\n"
parseRequestHeadBytes (Bytes.fromString text) text = Err "invalid header field""#,
        false,
    );
}

#[test]
fn protocol_collection_keeps_framing_error_precedence() {
    check(
        r#"let text = "POST / HTTP/1.1\r\nContent-Length: -1\r\ncontent-length: 9223372036854775808\r\nExpect: unsupported\r\n\r\n"
let t = { Transport with close u = (), recv n = Err "body read", send b = Err "transport touched" }
match parseRequestAfter t (Bytes.fromString text) 0 with
| Err (ReadFailed error) -> error = "invalid Content-Length"
| _ -> false"#,
        false,
    );
}

#[test]
fn protocol_collection_keeps_trimmed_values_and_original_fields() {
    check(
        r#"let text = "GET / HTTP/1.1\r\nCoNnEcTiOn:\t keep-alive, close \t\r\ncontent-length:  0\t\r\nX: café\r\n\r\n"
match parseRequestHeadMeta (Bytes.fromString text) with
| Err _ -> false
| Ok (_, _, headers, _, metadata) -> metadata.connections = ["keep-alive, close"] && metadata.lengths = ["0"] && metadata.expectations = [] && metadata.transfers = [] && Headers.toList headers = [("CoNnEcTiOn", "keep-alive, close"), ("content-length", "0"), ("X", "café")]"#,
        false,
    );
}

#[test]
fn body_collection_keeps_shared_chunks_immutable() {
    check(
        r#"let chunk = Bytes.fromList [0, 255, 128]
let chunks = [chunk, Bytes.empty, chunk]
bodyBytes (Stream.fromList chunks) = Ok (Bytes.fromList [0, 255, 128, 0, 255, 128]) && chunks = [Bytes.fromList [0, 255, 128], Bytes.empty, Bytes.fromList [0, 255, 128]]"#,
        false,
    );
}

#[test]
fn body_collection_does_not_return_a_partial_body_after_an_error() {
    check(
        "bodyBytes (Stream.cons (Bytes.fromString \"prefix\") (Stream.failed \"tail failed\")) = Err \"tail failed\"",
        false,
    );
}

#[test]
fn body_collection_rejoins_split_utf8_before_decoding() {
    check(
        "bodyText (Stream.fromList [Bytes.fromList [240, 159], Bytes.empty, Bytes.fromList [152, 128]]) = Ok \"😀\"",
        false,
    );
}

#[test]
fn large_body_collection_has_linear_allocation_volume() {
    use fai_runtime as rt;
    use fai_syntax::Symbol;

    let _guard = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut db = fai_db::FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    let id = db.add_source(
        "Body.fai".into(),
        "module Body\npublic collect : Int -> Bytes -> Bytes\nlet collect count chunk = Result.withDefault Bytes.empty (Http.bodyBytes (Stream.fromList (List.map (fun _ -> chunk) (List.range 0 count))))\npublic main : Runtime -> Unit\nlet main _ = ()\n".into(),
    );
    let mut program = fai_driver::jit_compile(&db, db.source_file(id).unwrap()).unwrap();
    let function = program.function(Symbol::intern("collect")).unwrap();
    let baseline = (rt::live_count(), rt::live_bytes());
    let chunk = rt::fai_bytes_from_string(rt::make_str(&"x".repeat(1024)));
    rt::reset_allocations();
    let result = rt::apply(function, &[rt::make_int(1024), chunk]);
    assert!(rt::allocated_bytes() < 8 * 1024 * 1024, "body collection must not copy every prefix");
    assert_eq!(rt::read_int(rt::fai_bytes_length(rt::fai_dup(result))), 1024 * 1024);
    rt::fai_drop(result);
    assert_eq!((rt::live_count(), rt::live_bytes()), baseline);
}

#[track_caller]
fn invalid_headers(fields: &[(&str, &str)]) {
    let fields = fields
        .iter()
        .map(|(name, value)| format!("({name:?}, {value:?})"))
        .collect::<Vec<_>>()
        .join(", ");
    check(
        &format!(
            "match framingOf (Headers.fromList [{fields}]) NoBody with\n| Err e -> true\n| Ok framing -> false"
        ),
        false,
    );
}

fn chunks(parts: &[&str]) -> String {
    format!(
        "[{}]",
        parts
            .iter()
            .map(|part| format!("Bytes.fromString {part:?}"))
            .collect::<Vec<_>>()
            .join(", ")
    )
}

#[track_caller]
fn invalid_chunks(wire: &str) {
    check(
        &format!(
            "let channel = testChannel env {}\nmatch bodyBytes (chunkedBody (testTransport env channel) Bytes.empty) with\n| Err e -> true\n| Ok bytes -> false",
            chunks(&[wire])
        ),
        true,
    );
}

#[test]
fn invalid_decimal_length_is_rejected() {
    invalid_headers(&[("Content-Length", "nope")]);
}
#[test]
fn negative_length_is_rejected() {
    invalid_headers(&[("Content-Length", "-1")]);
}
#[test]
fn signed_positive_length_is_rejected() {
    invalid_headers(&[("Content-Length", "+1")]);
}
#[test]
fn overflowing_length_is_rejected() {
    invalid_headers(&[("Content-Length", "9223372036854775808")]);
}
#[test]
fn conflicting_repeated_lengths_are_rejected() {
    invalid_headers(&[("Content-Length", "1"), ("content-length", "2")]);
}
#[test]
fn conflicting_comma_lengths_are_rejected() {
    invalid_headers(&[("Content-Length", "1, 2")]);
}
#[test]
fn empty_comma_length_is_rejected() {
    invalid_headers(&[("Content-Length", "1,")]);
}
#[test]
fn transfer_coding_and_length_are_ambiguous() {
    invalid_headers(&[("Transfer-Encoding", "chunked"), ("Content-Length", "0")]);
}
#[test]
fn chunked_substring_is_not_a_transfer_coding() {
    invalid_headers(&[("Transfer-Encoding", "not-chunked")]);
}
#[test]
fn repeated_chunked_coding_is_rejected() {
    invalid_headers(&[("Transfer-Encoding", "chunked, chunked")]);
}
#[test]
fn unsupported_transfer_coding_is_rejected() {
    invalid_headers(&[("Transfer-Encoding", "gzip, chunked")]);
}

#[test]
fn non_ascii_whitespace_is_not_part_of_a_decimal_length() {
    invalid_headers(&[("Content-Length", "\u{a0}1")]);
}

#[test]
fn transfer_coding_case_and_optional_whitespace_are_accepted() {
    check(
        "framingOf (Headers.fromList [(\"Transfer-Encoding\", \" CHUNKED \")]) NoBody = Ok Chunked",
        false,
    );
}

#[test]
fn identical_repeated_lengths_are_accepted() {
    check(
        "framingOf (Headers.fromList [(\"Content-Length\", \"5, 005\"), (\"content-length\", \" 5 \")]) NoBody = Ok (SizedBody 5)",
        false,
    );
}

#[test]
fn maximum_content_length_is_accepted_without_wrapping() {
    check(
        "framingOf (Headers.fromList [(\"Content-Length\", \"9223372036854775807\")]) NoBody = Ok (SizedBody 9223372036854775807)",
        false,
    );
}

#[test]
fn maximum_chunk_size_is_accepted_without_wrapping() {
    check("parseChunkSize (Bytes.fromString \"7fffffffffffffff\") = Ok 9223372036854775807", false);
}

#[test]
fn empty_content_length_is_rejected() {
    invalid_headers(&[("Content-Length", "")]);
}

#[test]
fn empty_chunk_size_is_rejected() {
    invalid_chunks("\r\n");
}

#[test]
fn truncated_trailers_never_invoke_connection_release() {
    check(
        &format!(
            "let channel = testChannel env {}\nlet released = env.concurrency.channel 1\nlet finish rest =\n  let _ = env.concurrency.send released 1\n  Stream.empty\nlet result = bodyBytes (chunkedWith finish (testTransport env channel) Bytes.empty)\nlet _ = env.concurrency.close released\nlet marker = env.concurrency.recv released\nResult.isErr result && marker = None",
            chunks(&["0\r\n"])
        ),
        true,
    );
}

#[test]
fn invalid_hex_chunk_size_is_rejected() {
    invalid_chunks("g\r\n\r\n");
}
#[test]
fn trailing_non_hex_chunk_digits_are_rejected() {
    invalid_chunks("1g\r\na\r\n0\r\n\r\n");
}
#[test]
fn overflowing_chunk_size_is_rejected() {
    invalid_chunks("8000000000000000\r\n\r\n");
}
#[test]
fn chunk_data_requires_crlf() {
    invalid_chunks("1\r\naXY0\r\n\r\n");
}
#[test]
fn zero_chunk_requires_a_trailer_terminator() {
    invalid_chunks("0\r\n");
}
#[test]
fn trailer_fields_require_a_final_empty_line() {
    invalid_chunks("0\r\nX-Note: ok\r\n");
}
#[test]
fn trailers_cannot_redefine_framing() {
    invalid_chunks("0\r\nContent-Length: 10\r\n\r\n");
}

#[test]
fn chunk_extensions_and_their_optional_whitespace_are_accepted() {
    check(
        &format!(
            "let channel = testChannel env {}\nbodyBytes (chunkedBody (testTransport env channel) Bytes.empty) = Ok (Bytes.fromString \"a\")",
            chunks(&["1 \t; ignored=value\r\na\r\n0\r\n\r\n"])
        ),
        true,
    );
}

#[test]
fn total_trailer_metadata_is_bounded() {
    invalid_chunks(&format!("0\r\n{}\r\n", format!("X: {}\r\n", "a".repeat(7990)).repeat(9)));
}

#[test]
fn every_chunk_delimiter_can_be_split_between_reads() {
    let wire = "2\r\nab\r\n0\r\nX-Note: yes\r\n\r\n";
    let parts: Vec<_> =
        wire.as_bytes().iter().map(|byte| String::from_utf8(vec![*byte]).unwrap()).collect();
    let parts: Vec<_> = parts.iter().map(String::as_str).collect();
    check(
        &format!(
            "let channel = testChannel env {}\nlet decoded = bodyBytes (chunkedBody (testTransport env channel) Bytes.empty)\nlet remaining = env.concurrency.recv channel\ndecoded = Ok (Bytes.fromString \"ab\") && remaining = None",
            chunks(&parts)
        ),
        true,
    );
}

#[test]
fn completion_receives_buffered_bytes_after_trailers() {
    check(
        &format!(
            "let channel = testChannel env {}\nlet finish = fun rest -> Stream.cons rest Stream.empty\nbodyBytes (chunkedWith finish (testTransport env channel) Bytes.empty) = Ok (Bytes.fromString \"aNEXT\")",
            chunks(&["1\r\na\r\n0\r\nX: y\r\n\r\nNEXT"])
        ),
        true,
    );
}

#[test]
fn chunk_size_lines_are_bounded() {
    invalid_chunks(&format!("0;{}\r\n\r\n", "x".repeat(8192)));
}

#[test]
fn large_chunks_are_yielded_in_bounded_pieces() {
    let wire = format!("c350\r\n{}\r\n0\r\n\r\n", "x".repeat(50_000));
    check(
        &format!(
            "let channel = testChannel env {}\nmatch Stream.toList (chunkedBody (testTransport env channel) Bytes.empty) with\n| Err e -> false\n| Ok pieces -> List.all (fun b -> Bytes.length b <= 16384) pieces && List.sum (List.map Bytes.length pieces) = 50000",
            chunks(&[&wire])
        ),
        true,
    );
}

#[test]
fn buffered_request_reads_bound_the_batch_and_final_remainder() {
    let first = "x".repeat(15360);
    let last = "y".repeat(4640);
    check(
        &format!(
            r#"let input = testChannel env [Bytes.fromString {first:?}, Bytes.fromString {last:?}]
let requested = env.concurrency.channel 2
let receive n =
  let _ = env.concurrency.send requested n
  testRead env input
let transport = {{ Transport with close u = (), recv n = receive n, send b = Ok () }}
let result = readRequestSized transport Bytes.empty 20000 []
let _ = env.concurrency.close requested
let first = env.concurrency.recv requested
let second = env.concurrency.recv requested
match result with
| Ok (parts, leftover) -> List.sum (List.map Bytes.length parts) = 20000 && Bytes.isEmpty leftover && first = Some 15360 && second = Some 4640
| Err _ -> false"#
        ),
        true,
    );
}

#[test]
fn enormous_advertised_request_lengths_do_not_enlarge_the_read_batch() {
    check(
        r#"let transport = { Transport with close u = (), recv n = if n = 15360 then Ok Bytes.empty else Err "wrong batch", send b = Ok () }
readRequestSized transport Bytes.empty 9223372036854775807 [] = Err "connection closed before end of body""#,
        false,
    );
}
