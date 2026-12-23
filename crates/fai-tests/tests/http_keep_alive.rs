//! Persistent server connections, ordered requests, and response lifetime.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use fai_db::Db;

static SERIAL: Mutex<()> = Mutex::new(());

#[path = "support/certificate.rs"]
mod certificate;
#[path = "support/loopback.rs"]
mod loopback;

const HANDLER: &str = r#"
handle : Runtime -> Http.Request {} -> Result (Http.Response {}) String
let handle r request =
  let path = Url.path request.url
  let response =
    if path = "/chunked" then
      Http.chunkedResponse 200 Headers.empty (Stream.fromList [Bytes.fromString "one", Bytes.fromString "two"])
    else if path = "/head" then
      Http.response 200 (Stream.failed "body must not run")
    else if path = "/204" then
      Http.response 204 (Stream.failed "body must not run")
    else if path = "/304" then
      Http.response 304 (Stream.failed "body must not run")
    else
      Http.textResponse 200 (path ++ ":" ++ Result.withDefault "bad body" (Http.bodyText request.body))
  if path = "/close" then
    Ok { response with headers = Headers.fromList [("Connection", "keep-alive, ClOsE")] }
  else if path = "/error" then
    Err "handler failure"
  else
    Ok response
"#;

#[track_caller]
fn server(
    handler: &str,
    managed: bool,
    peer: impl FnOnce(&mut BufReader<TcpStream>) + Send + 'static,
) {
    server_with(handler, "  let app = handle r", managed, peer);
}

#[track_caller]
fn server_with(
    handler: &str,
    setup: &str,
    managed: bool,
    peer: impl FnOnce(&mut BufReader<TcpStream>) + Send + 'static,
) {
    server_config(handler, setup, managed, None, false, peer);
}

#[track_caller]
fn server_config(
    handler: &str,
    setup: &str,
    managed: bool,
    tls: Option<(String, String)>,
    aot: bool,
    peer: impl FnOnce(&mut BufReader<TcpStream>) + Send + 'static,
) {
    let _guard = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let coordinator = loopback::listener(1);
    coordinator.set_nonblocking(true).unwrap();
    let port = coordinator.local_addr().unwrap().port();
    let client = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(120);
        let mut control = loop {
            match coordinator.accept() {
                Ok((socket, _)) => {
                    // Accepted sockets may inherit the listener's nonblocking mode.
                    socket.set_nonblocking(false).unwrap();
                    break BufReader::new(socket);
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(Instant::now() < deadline, "server did not announce its port");
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(error) => panic!("coordinator: {error}"),
            }
        };
        control.get_mut().set_read_timeout(Some(Duration::from_secs(15))).unwrap();
        let mut line = String::new();
        control.read_line(&mut line).unwrap();
        let server_port: u16 = line.trim().parse().unwrap();
        let socket = TcpStream::connect(("127.0.0.1", server_port)).unwrap();
        socket.set_read_timeout(Some(Duration::from_secs(15))).unwrap();
        socket.set_write_timeout(Some(Duration::from_secs(15))).unwrap();
        socket.set_nodelay(true).unwrap();
        let mut socket = BufReader::new(socket);
        peer(&mut socket);
        // Keep the HTTP socket open until cancellation has joined the server.
        control.get_mut().write_all(b"done").unwrap();
        let mut finished = Vec::new();
        control.read_to_end(&mut finished).unwrap();
    });
    let serve = if managed { "serveManagedListener" } else { "serveListener" };
    let (serve, certificates) = tls.map_or_else(
        || (serve.to_owned(), String::new()),
        |(cert, key)| {
            (
                format!("{serve}Tls"),
                format!("(Bytes.fromString {cert:?}) (Bytes.fromString {key:?})"),
            )
        },
    );
    let source = format!(
        r#"module Persistent
{handler}
session : Runtime -> Connection -> Listener -> Nursery -> Unit / {{ Concurrency, Net, Tls }}
let session r control listener nursery =
{setup}
  let task = r.concurrency.spawn nursery (fun _ -> Http.{serve} r listener {certificates} app)
  let announced = r.net.send control (Bytes.fromString (Int.toString (r.net.localPort listener) ++ "\n"))
  let finished = r.net.recv control 16
  let stopped = r.concurrency.cancel task
  ()
public main : Runtime -> Unit / {{ Console, Concurrency, Net, Tls }}
let main r =
  match r.net.connect "127.0.0.1" {port} with
  | Err e -> r.console.writeLine e
  | Ok control ->
    match r.net.listen 0 with
    | Err e -> r.console.writeLine e
    | Ok listener ->
      let finished = r.concurrency.scope (session r control listener)
      r.net.close control
"#
    );
    let mut db = fai_db::FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    let id = db.add_source("Persistent.fai".into(), source);
    if aot {
        use wait_timeout::ChildExt;

        let temp = tempfile::tempdir().unwrap();
        let path = camino::Utf8PathBuf::from_path_buf(temp.path().join("persistent")).unwrap();
        let built = fai_driver::build_native(&db, db.source_file(id).unwrap(), &path);
        assert!(built.ok, "{:?}", built.diagnostics);
        let mut child = std::process::Command::new(built.artifact.unwrap())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let status = child.wait_timeout(Duration::from_secs(60)).unwrap();
        if status.is_none() {
            child.kill().unwrap();
        }
        let output = child.wait_with_output().unwrap();
        assert!(status.is_some(), "native server timed out: {output:?}");
        assert!(output.status.success(), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
    } else {
        fai_runtime::capture_start();
        let result = fai_driver::jit_run_program(&db, db.source_file(id).unwrap());
        let output = fai_runtime::capture_take();
        assert_eq!(result.exit_code, 0, "{output}\n{:?}", result.diagnostics);
        assert!(output.is_empty(), "{output}");
    }
    client.join().unwrap();
}

#[track_caller]
fn send<T: Read + Write>(socket: &mut BufReader<T>, bytes: &[u8]) {
    socket.get_mut().write_all(bytes).unwrap();
}

#[derive(Debug)]
struct Response {
    status: u16,
    headers: String,
    body: Vec<u8>,
}

#[track_caller]
fn response<T: Read>(socket: &mut BufReader<T>, bodyless: bool) -> Response {
    let mut status = String::new();
    assert!(socket.read_line(&mut status).unwrap() > 0, "connection closed before response");
    let status = status.split_whitespace().nth(1).unwrap().parse().unwrap();
    let mut headers = String::new();
    loop {
        let mut line = String::new();
        assert!(socket.read_line(&mut line).unwrap() > 0, "truncated headers");
        if line == "\r\n" {
            break;
        }
        headers.push_str(&line.to_ascii_lowercase());
    }
    let mut body = Vec::new();
    if !bodyless {
        if headers.contains("transfer-encoding: chunked") {
            loop {
                let mut size = String::new();
                socket.read_line(&mut size).unwrap();
                let size = usize::from_str_radix(size.trim(), 16).unwrap();
                if size == 0 {
                    let mut end = String::new();
                    socket.read_line(&mut end).unwrap();
                    assert_eq!(end, "\r\n");
                    break;
                }
                let start = body.len();
                body.resize(start + size, 0);
                socket.read_exact(&mut body[start..]).unwrap();
                let mut crlf = [0; 2];
                socket.read_exact(&mut crlf).unwrap();
                assert_eq!(&crlf, b"\r\n");
            }
        } else {
            let length = headers.lines().find_map(|line| line.strip_prefix("content-length: "));
            body.resize(length.expect("response must be framed").parse().unwrap(), 0);
            socket.read_exact(&mut body).unwrap();
        }
    }
    Response { status, headers, body }
}

#[track_caller]
fn closed<T: Read>(socket: &mut BufReader<T>) {
    match socket.read(&mut [0]) {
        Ok(0) => (),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted
            ) => {}
        result => panic!("connection must close: {result:?}"),
    }
}

#[test]
fn sequential_requests_reuse_one_connection() {
    server(HANDLER, false, |socket| {
        send(socket, b"GET /one HTTP/1.1\r\nHost: localhost\r\n\r\n");
        let first = response(socket, false);
        assert_eq!(first.body, b"/one:");
        assert!(!first.headers.contains("connection: close"));
        send(socket, b"GET /two HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert_eq!(response(socket, false).body, b"/two:");
    });
}

const CHANGING_HEADS: &str = r#"
handle : Runtime -> Http.Request {} -> Result (Http.Response {}) String
let handle r request =
  let path = Url.path request.url
  if path = "/first" then
    Ok { status = 201, reason = "Created", headers = Headers.fromList [("X-State", "first"), ("Content-Length", "999")], body = Http.stringBody "one" }
  else if path = "/empty" then
    Ok { status = 204, reason = "No Content", headers = Headers.fromList [("X-State", "empty"), ("Content-Length", "bad"), ("Transfer-Encoding", "chunked")], body = Stream.failed "body must not run" }
  else
    Ok { status = 200, reason = "OK", headers = Headers.fromList [("X-State", "last"), ("X-State", "again"), ("content-length", "0006")], body = Http.stringBody "é😀" }
"#;

fn changing_heads_peer(socket: &mut BufReader<TcpStream>) {
    send(socket, b"GET /first HTTP/1.1\r\nHost: localhost\r\n\r\nGET /empty HTTP/1.1\r\nHost: localhost\r\n\r\nGET /last HTTP/1.1\r\nHost: localhost\r\n\r\n");
    let first = response(socket, false);
    assert_eq!(first.status, 201);
    assert_eq!(first.headers, "x-state: first\r\ncontent-length: 3\r\n");
    assert_eq!(first.body, b"one");
    let empty = response(socket, true);
    assert_eq!(empty.status, 204);
    assert_eq!(empty.headers, "x-state: empty\r\n");
    assert!(empty.body.is_empty());
    let last = response(socket, false);
    assert_eq!(last.status, 200);
    assert_eq!(last.headers, "x-state: last\r\nx-state: again\r\ncontent-length: 6\r\n");
    assert_eq!(last.body, "é😀".as_bytes());
}

#[test]
fn changing_response_heads_are_scoped_to_each_request() {
    server(CHANGING_HEADS, false, changing_heads_peer);
}

#[test]
fn native_changing_response_heads_are_scoped_to_each_request() {
    server_config(CHANGING_HEADS, "  let app = handle r", false, None, true, changing_heads_peer);
}

const SHARED_HEADERS: &str = r#"
handle : Runtime -> Http.Request {} -> Result (Http.Response { Concurrency }) String / { Concurrency }
let handle r request =
  let headers = request.headers
  let inspect nursery =
    let task = r.concurrency.spawn nursery (fun _ -> Headers.getAll "x" headers)
    let values = r.concurrency.await task
    String.join ":" values ++ "|" ++ String.join ":" (Headers.getAll "X" headers)
  Ok (Http.textResponse 200 (r.concurrency.scope inspect))
"#;

fn shared_headers_peer(socket: &mut BufReader<TcpStream>) {
    send(socket, b"GET / HTTP/1.1\r\nHost: x\r\nX: one\r\nx: two\r\n\r\n");
    assert_eq!(response(socket, false).body, b"one:two|one:two");
    send(socket, b"GET / HTTP/1.1\r\nHost: x\r\nX: three\r\nx: four\r\n\r\n");
    assert_eq!(response(socket, false).body, b"three:four|three:four");
}

#[test]
fn parsed_headers_survive_task_transfer_and_later_requests() {
    server(SHARED_HEADERS, false, shared_headers_peer);
}

#[test]
fn native_parsed_headers_survive_task_transfer_and_later_requests() {
    server_config(SHARED_HEADERS, "  let app = handle r", false, None, true, shared_headers_peer);
}

#[test]
fn pipelined_requests_preserve_order_and_buffered_bytes() {
    server(HANDLER, false, |socket| {
        send(socket, b"GET /one HTTP/1.1\r\nHost: localhost\r\n\r\nGET /two HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert_eq!(response(socket, false).body, b"/one:");
        assert_eq!(response(socket, false).body, b"/two:");
    });
}

#[test]
fn multiple_batches_preserve_distinct_replies_across_flushes() {
    server(HANDLER, false, |socket| {
        // Fill more than two credit windows, then force a read with the last
        // request incomplete. The peer must receive every earlier reply first.
        let mut requests = String::new();
        for i in 0..37 {
            requests.push_str(&format!("GET /{i} HTTP/1.1\r\nHost: x\r\n\r\n"));
        }
        requests.push_str("POST /tail HTTP/1.1\r\nHost: x\r\nContent-Length: 3\r\n\r\nab");
        send(socket, requests.as_bytes());
        for i in 0..37 {
            assert_eq!(response(socket, false).body, format!("/{i}:").as_bytes());
        }
        send(socket, b"cGET /again HTTP/1.1\r\nHost: x\r\n\r\n");
        assert_eq!(response(socket, false).body, b"/tail:abc");
        assert_eq!(response(socket, false).body, b"/again:");
    });
}

#[test]
fn large_and_streaming_responses_flush_small_batches_in_order() {
    server(HANDLER, false, |socket| {
        let body = "b".repeat(8192);
        let requests = format!(
            "GET /first HTTP/1.1\r\nHost: x\r\n\r\nPOST /large HTTP/1.1\r\nHost: x\r\nContent-Length: 8192\r\n\r\n{body}GET /small HTTP/1.1\r\nHost: x\r\n\r\nGET /chunked HTTP/1.1\r\nHost: x\r\n\r\nGET /last HTTP/1.1\r\nHost: x\r\n\r\n"
        );
        send(socket, requests.as_bytes());
        assert_eq!(response(socket, false).body, b"/first:");
        assert_eq!(response(socket, false).body, format!("/large:{body}").as_bytes());
        assert_eq!(response(socket, false).body, b"/small:");
        assert_eq!(response(socket, false).body, b"onetwo");
        assert_eq!(response(socket, false).body, b"/last:");
    });
}

#[test]
fn long_pipeline_repeatedly_releases_bounded_output_capacity() {
    server(HANDLER, false, |socket| {
        let requests = b"GET /one HTTP/1.1\r\nHost: localhost\r\n\r\n".repeat(40);
        for _ in 0..100 {
            send(socket, &requests);
            for _ in 0..40 {
                assert_eq!(response(socket, false).body, b"/one:");
            }
        }
    });
}

fn buffered_response_before_blocked_handler(aot: bool) {
    let gate = loopback::listener(2);
    gate.set_nonblocking(true).unwrap();
    let port = gate.local_addr().unwrap().port();
    let handler = format!(
        r#"
handle : Runtime -> Http.Request {{}} -> Result (Http.Response {{ Net }}) String / {{ Net }}
let handle r request =
  let path = Url.path request.url
  let waited =
    if path = "/blocked" then
      match r.net.connect "127.0.0.1" {port} with
      | Err error -> Err error
      | Ok connection ->
        let received = r.net.recv connection 1
        let closed = r.net.close connection
        Result.map (fun _ -> ()) received
    else
      Ok ()
  Result.map (fun _ -> Http.textResponse 200 path) waited
"#
    );
    server_config(&handler, "  let app = handle r", false, None, aot, move |socket| {
        send(socket, b"GET /first HTTP/1.1\r\nHost: localhost\r\n\r\nGET /blocked HTTP/1.1\r\nHost: localhost\r\n\r\n");
        // The peer cannot release the second handler until the first reply arrives.
        assert_eq!(response(socket, false).body, b"/first");
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut connection = loop {
            match gate.accept() {
                Ok((connection, _)) => break connection,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(Instant::now() < deadline, "second handler did not reach its gate");
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(error) => panic!("handler gate: {error}"),
            }
        };
        connection.set_nonblocking(false).unwrap();
        connection.write_all(b"x").unwrap();
        assert_eq!(response(socket, false).body, b"/blocked");
    });
}

#[test]
fn pending_response_drains_while_a_later_handler_blocks() {
    buffered_response_before_blocked_handler(false);
}

#[test]
fn native_pending_response_drains_while_a_later_handler_blocks() {
    buffered_response_before_blocked_handler(true);
}

#[test]
fn pending_response_precedes_continue_for_the_next_request() {
    server(HANDLER, false, |socket| {
        send(socket, b"GET /one HTTP/1.1\r\nHost: localhost\r\n\r\nPOST /two HTTP/1.1\r\nHost: localhost\r\nContent-Length: 3\r\nExpect: 100-continue\r\n\r\n");
        assert_eq!(response(socket, false).body, b"/one:");
        assert_eq!(response(socket, true).status, 100);
        send(socket, b"abc");
        assert_eq!(response(socket, false).body, b"/two:abc");
    });
}

#[test]
fn content_length_body_retains_the_following_request() {
    server(HANDLER, false, |socket| {
        send(socket, b"POST /one HTTP/1.1\r\nHost: localhost\r\nContent-Length: 3\r\n\r\nabcGET /two HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert_eq!(response(socket, false).body, b"/one:abc");
        assert_eq!(response(socket, false).body, b"/two:");
    });
}

#[test]
fn chunked_body_and_trailers_retain_the_following_request() {
    server(HANDLER, false, |socket| {
        send(socket, b"POST /one HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: chunked\r\n\r\n1\r\na\r\n2\r\nbc\r\n0\r\nX-End: yes\r\n\r\nGET /two HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert_eq!(response(socket, false).body, b"/one:abc");
        assert_eq!(response(socket, false).body, b"/two:");
    });
}

#[test]
fn empty_content_length_body_preserves_buffered_requests() {
    server(HANDLER, false, |socket| {
        send(socket, b"POST /one HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\n\r\nGET /two HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert_eq!(response(socket, false).body, b"/one:");
        assert_eq!(response(socket, false).body, b"/two:");
    });
}

#[test]
fn unicode_body_lengths_use_bytes_before_the_next_request() {
    server(HANDLER, false, |socket| {
        send(socket, "POST /one HTTP/1.1\r\nHost: localhost\r\nContent-Length: 6\r\n\r\né😀GET /two HTTP/1.1\r\nHost: localhost\r\n\r\n".as_bytes());
        assert_eq!(response(socket, false).body, "/one:é😀".as_bytes());
        assert_eq!(response(socket, false).body, b"/two:");
    });
}

#[test]
fn request_close_token_stops_before_a_pipelined_request() {
    server(HANDLER, false, |socket| {
        send(socket, b"GET /one HTTP/1.1\r\nHost: localhost\r\nConnection: keep-alive\r\nconnection: Upgrade, ClOsE\r\n\r\nGET /two HTTP/1.1\r\nHost: localhost\r\n\r\n");
        let first = response(socket, false);
        assert_eq!(first.body, b"/one:");
        assert!(first.headers.contains("connection: close"));
        closed(socket);
    });
}

#[test]
fn response_close_token_stops_before_a_pipelined_request() {
    server(HANDLER, false, |socket| {
        send(socket, b"GET /close HTTP/1.1\r\nHost: localhost\r\n\r\nGET /two HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert_eq!(response(socket, false).body, b"/close:");
        closed(socket);
    });
}

#[test]
fn http_10_remains_close_by_default() {
    server(HANDLER, false, |socket| {
        send(socket, b"GET /one HTTP/1.0\r\n\r\n");
        assert_eq!(response(socket, false).body, b"/one:");
        closed(socket);
    });
}

#[test]
fn chunked_response_finishes_before_the_next_response() {
    server(HANDLER, false, |socket| {
        send(socket, b"GET /chunked HTTP/1.1\r\nHost: localhost\r\n\r\nGET /two HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert_eq!(response(socket, false).body, b"onetwo");
        assert_eq!(response(socket, false).body, b"/two:");
    });
}

#[test]
fn head_response_does_not_force_its_body_or_consume_next_request() {
    server(HANDLER, false, |socket| {
        send(socket, b"HEAD /head HTTP/1.1\r\nHost: localhost\r\n\r\nGET /two HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert_eq!(response(socket, true).status, 200);
        assert_eq!(response(socket, false).body, b"/two:");
    });
}

#[test]
fn no_content_response_preserves_the_next_request() {
    server(HANDLER, false, |socket| {
        send(socket, b"GET /204 HTTP/1.1\r\nHost: localhost\r\n\r\nGET /two HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert_eq!(response(socket, true).status, 204);
        assert_eq!(response(socket, false).body, b"/two:");
    });
}

#[test]
fn not_modified_response_preserves_the_next_request() {
    server(HANDLER, false, |socket| {
        send(socket, b"GET /304 HTTP/1.1\r\nHost: localhost\r\n\r\nGET /two HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert_eq!(response(socket, true).status, 304);
        assert_eq!(response(socket, false).body, b"/two:");
    });
}

#[test]
fn handler_error_is_framed_and_allows_the_next_request() {
    server(HANDLER, false, |socket| {
        send(socket, b"GET /error HTTP/1.1\r\nHost: localhost\r\n\r\nGET /two HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert_eq!(response(socket, false).status, 500);
        assert_eq!(response(socket, false).body, b"/two:");
    });
}

#[test]
fn malformed_second_request_closes_without_an_extra_response() {
    server(HANDLER, false, |socket| {
        send(socket, b"GET /one HTTP/1.1\r\nHost: localhost\r\n\r\nPOST /bad HTTP/1.1\r\nContent-Length: 1\r\nTransfer-Encoding: chunked\r\n\r\n");
        assert_eq!(response(socket, false).body, b"/one:");
        closed(socket);
    });
}

#[test]
fn cancellation_joins_idle_keep_alive_connections() {
    server(HANDLER, false, |socket| {
        send(socket, b"GET /one HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert_eq!(response(socket, false).body, b"/one:");
        // The helper keeps this socket alive while it cancels and joins serving.
    });
}

#[test]
fn cancellation_joins_partially_received_requests() {
    server(HANDLER, false, |socket| {
        send(socket, b"POST /partial HTTP/1.1\r\nHost: localhost\r\nContent-Length: 50\r\n\r\nabc");
    });
}

#[test]
fn many_requests_run_with_constant_native_stack() {
    server(HANDLER, false, |socket| {
        for _ in 0..2000 {
            send(socket, b"GET /one HTTP/1.1\r\nHost: localhost\r\n\r\n");
            assert_eq!(response(socket, false).body, b"/one:");
        }
    });
}

#[test]
fn managed_response_producer_finishes_before_next_request() {
    server(
        r#"
produce : Http.BodyProducer {}
let produce write = write (Bytes.fromString "produced")
handle : Runtime -> Http.Request {} -> Result (Http.ServerResponse {}) String
let handle r request =
  if Url.path request.url = "/produce" then
    Ok (Http.produced 200 Headers.empty produce)
  else
    Ok (Http.Ready (Http.textResponse 200 "later"))
"#,
        true,
        |socket| {
            send(socket, b"GET /produce HTTP/1.1\r\nHost: localhost\r\n\r\nGET /two HTTP/1.1\r\nHost: localhost\r\n\r\n");
            assert_eq!(response(socket, false).body, b"produced");
            assert_eq!(response(socket, false).body, b"later");
        },
    );
}

#[test]
fn retained_producer_writer_cannot_write_into_the_next_response() {
    server_with(
        r#"
produce : Runtime -> Channel (Bytes -> Result Unit String / { Concurrency, Net, Tls }) -> String -> Http.BodyProducer {}
let produce r writers path write =
  if path = "/save" then
    let saved = r.concurrency.send writers write
    write (Bytes.fromString "first")
  else
    match r.concurrency.recv writers with
    | None -> Err "missing writer"
    | Some previous ->
      let result = previous (Bytes.fromString "corruption")
      write (Bytes.fromString (if result = Err "response writer scope has ended" then "safe" else "unsafe"))
handle : Runtime -> Channel (Bytes -> Result Unit String / { Concurrency, Net, Tls }) -> Http.Request {} -> Result (Http.ServerResponse {}) String
let handle r writers request =
  Ok (Http.produced 200 Headers.empty (produce r writers (Url.path request.url)))
"#,
        "  let writers = r.concurrency.channel 1\n  let app = handle r writers",
        true,
        |socket| {
            send(socket, b"GET /save HTTP/1.1\r\nHost: localhost\r\n\r\nGET /later HTTP/1.1\r\nHost: localhost\r\n\r\n");
            assert_eq!(response(socket, false).body, b"first");
            assert_eq!(response(socket, false).body, b"safe");
        },
    );
}

#[test]
fn failed_producer_closes_without_running_next_request() {
    server(
        r#"
produce : Http.BodyProducer {}
let produce write =
  let sent = write (Bytes.fromString "prefix")
  Err "failed producer"
handle : Runtime -> Http.Request {} -> Result (Http.ServerResponse {}) String
let handle r request = Ok (Http.produced 200 Headers.empty produce)
"#,
        true,
        |socket| {
            send(socket, b"GET /one HTTP/1.1\r\nHost: localhost\r\n\r\nGET /two HTTP/1.1\r\nHost: localhost\r\n\r\n");
            let mut wire = String::new();
            socket.read_to_string(&mut wire).unwrap();
            assert_eq!(wire.matches("HTTP/1.1 200").count(), 1);
            assert!(wire.ends_with("6\r\nprefix\r\n"), "{wire}");
        },
    );
}

#[test]
fn fragmented_request_line_and_body_survive_multiple_reads() {
    server(HANDLER, false, |socket| {
        send(socket, b"POST /on");
        std::thread::sleep(Duration::from_millis(30));
        send(socket, b"e HTTP/1.1\r\nhost: localhost\r\ncontent-length: 3\r\n\r\na");
        std::thread::sleep(Duration::from_millis(30));
        send(socket, b"bcGET /two HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert_eq!(response(socket, false).body, b"/one:abc");
        assert_eq!(response(socket, false).body, b"/two:");
    });
}

#[test]
fn clean_eof_after_a_response_ends_the_connection() {
    server(HANDLER, false, |socket| {
        send(socket, b"GET /one HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert_eq!(response(socket, false).body, b"/one:");
        socket.get_mut().shutdown(std::net::Shutdown::Write).unwrap();
        closed(socket);
    });
}

#[test]
fn truncated_second_body_closes_without_a_response() {
    server(HANDLER, false, |socket| {
        send(socket, b"GET /one HTTP/1.1\r\nHost: localhost\r\n\r\nPOST /two HTTP/1.1\r\nHost: localhost\r\nContent-Length: 30\r\n\r\nabc");
        assert_eq!(response(socket, false).body, b"/one:");
        socket.get_mut().shutdown(std::net::Shutdown::Write).unwrap();
        closed(socket);
    });
}

#[test]
fn continue_is_sent_before_body_and_preserves_the_next_request() {
    server(HANDLER, false, |socket| {
        send(socket, b"POST /one HTTP/1.1\r\nHost: localhost\r\nContent-Length: 3\r\nExpect: 100-continue\r\n\r\n");
        assert_eq!(response(socket, true).status, 100);
        send(socket, b"abcGET /two HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert_eq!(response(socket, false).body, b"/one:abc");
        assert_eq!(response(socket, false).body, b"/two:");
    });
}

#[test]
fn malformed_chunk_terminator_stops_the_request_sequence() {
    server(HANDLER, false, |socket| {
        send(socket, b"GET /one HTTP/1.1\r\nHost: localhost\r\n\r\nPOST /bad HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n1\r\naXXGET /two HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert_eq!(response(socket, false).body, b"/one:");
        closed(socket);
    });
}

#[test]
fn native_server_reuses_connections_and_preserves_pipelined_bodies() {
    server_config(HANDLER, "  let app = handle r", false, None, true, |socket| {
        send(socket, b"POST /one HTTP/1.1\r\nHost: localhost\r\nContent-Length: 3\r\n\r\nabcGET /two HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert_eq!(response(socket, false).body, b"/one:abc");
        assert_eq!(response(socket, false).body, b"/two:");
        send(socket, b"GET /close HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert_eq!(response(socket, false).body, b"/close:");
        closed(socket);
    });
}

#[test]
fn tls_server_reuses_one_session_for_multiple_requests() {
    use rustls::pki_types::{CertificateDer, pem::PemObject};
    let (cert, key) = certificate::pair("localhost");
    let mut roots = rustls::RootCertStore::empty();
    roots.add(CertificateDer::from_pem_slice(cert.as_bytes()).unwrap()).unwrap();
    let config = rustls::ClientConfig::builder_with_provider(std::sync::Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_root_certificates(roots)
    .with_no_client_auth();
    server_config(
        HANDLER,
        "  let app = handle r",
        false,
        Some((cert, key)),
        false,
        move |socket| {
            let session = rustls::ClientConnection::new(
                std::sync::Arc::new(config),
                rustls::pki_types::ServerName::try_from("localhost").unwrap(),
            )
            .unwrap();
            let mut tls = BufReader::new(rustls::StreamOwned::new(
                session,
                socket.get_ref().try_clone().unwrap(),
            ));
            send(&mut tls, b"GET /one HTTP/1.1\r\nHost: localhost\r\n\r\nPOST /two HTTP/1.1\r\nHost: localhost\r\nContent-Length: 3\r\n\r\nabc");
            assert_eq!(response(&mut tls, false).body, b"/one:");
            assert_eq!(response(&mut tls, false).body, b"/two:abc");
            send(&mut tls, b"GET /three HTTP/1.1\r\nHost: localhost\r\n\r\n");
            assert_eq!(response(&mut tls, false).body, b"/three:");
        },
    );
}

#[test]
fn accept_failure_cancels_an_idle_connection_before_joining() {
    let trigger = loopback::listener(3);
    trigger.set_nonblocking(true).unwrap();
    let port = trigger.local_addr().unwrap().port();
    let (stop, stopped) = std::sync::mpsc::channel();
    let controller = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut socket = loop {
            match trigger.accept() {
                Ok((socket, _)) => {
                    socket.set_nonblocking(false).unwrap();
                    break socket;
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(Instant::now() < deadline, "missing accept controller");
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(error) => panic!("accept controller: {error}"),
            }
        };
        socket.write_all(b"a").unwrap();
        stopped.recv_timeout(Duration::from_secs(30)).unwrap();
        socket.shutdown(std::net::Shutdown::Both).unwrap();
    });
    let handler = format!(
        r#"{HANDLER}
controlledNet : Runtime -> Connection -> Net
let controlledNet r trigger = {{ Net with
  accept listener =
    match r.net.recv trigger 1 with
    | Ok bytes -> if Bytes.isEmpty bytes then Err "accept stopped" else r.net.accept listener
    | Err error -> Err error,
  close connection = r.net.close connection,
  connect host port = r.net.connect host port,
  listen port = r.net.listen port,
  localPort listener = r.net.localPort listener,
  recv connection count = r.net.recv connection count,
  send connection bytes = r.net.send connection bytes,
  sendMany connection chunks = r.net.sendMany connection chunks,
  udpBind port = r.net.udpBind port,
  udpClose socket = r.net.udpClose socket,
  udpLocalPort socket = r.net.udpLocalPort socket,
  udpRecv socket count = r.net.udpRecv socket count,
  udpSend socket host port bytes = r.net.udpSend socket host port bytes
}}
"#
    );
    let setup = format!(
        "  let trigger = Result.withDefault control (r.net.connect \"127.0.0.1\" {port})\n  let r = {{ r with net = controlledNet r trigger }}\n  let app = handle r"
    );
    server_with(&handler, &setup, false, move |socket| {
        send(socket, b"GET /one HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert_eq!(response(socket, false).body, b"/one:");
        stop.send(()).unwrap();
        closed(socket);
    });
    controller.join().unwrap();
}

fn compile_http_probe(source: &str) -> fai_driver::CompiledProgram {
    use fai_db::Setter;
    let mut db = fai_db::FaiDatabase::new();
    let ids = fai_types::std_lib::load_std(&mut db);
    let file = ids
        .into_iter()
        .filter_map(|id| db.source_file(id))
        .find(|file| file.path(&db).ends_with("/Http.fai"))
        .unwrap();
    let text = format!("{}\n{source}", file.text(&db));
    file.set_text(&mut db).to(text);
    fai_driver::jit_compile(&db, file).unwrap()
}

fn run_output_probe(function: i64, argument: i64) -> i64 {
    let (cancel, cancelled) = std::sync::mpsc::channel();
    let (done, finished) = std::sync::mpsc::channel();
    let watchdog = std::thread::spawn(move || {
        if finished.recv_timeout(Duration::from_secs(15)).is_err() {
            let _ = cancel.send(());
            panic!("output probe stalled");
        }
    });
    let result = fai_runtime::block_on_cancellable(
        Box::new(move || fai_runtime::apply(function, &[argument])),
        Some(cancelled),
    );
    let _ = done.send(());
    watchdog.join().unwrap();
    result
}

#[test]
fn fixed_text_preparation_avoids_temporary_classified_rows() {
    use fai_runtime as rt;
    let _guard = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut program = compile_http_probe(
        r#"
public prepareText : String -> Bytes
let prepareText text =
  let { body, headers, reason, status } = textResponse 200 text
  match responseFields false GET status reason headers with
  | Ok (start, fields, SimpleFields) ->
    match prepareSimple start fields body with
    | Ok (_, chunks) -> Bytes.concatMany chunks
    | Err _ -> Bytes.empty
  | _ -> Bytes.empty
public main : Runtime -> Unit
let main _ = ()
"#,
    );
    let function = program.function(fai_syntax::Symbol::intern("prepareText")).unwrap();
    let before = (rt::live_count(), rt::live_bytes());
    let input = rt::make_str("é😀");
    rt::reset_allocations();
    let result = rt::apply(function, &[input]);
    let count = rt::allocations();
    assert_eq!(rt::closure_allocations(), 0);
    let expected = "HTTP/1.1 200 OK\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: 6\r\n\r\né😀";
    assert_eq!(rt::fai_equal(result, rt::fai_bytes_from_string(rt::make_str(expected))), 3);
    assert_eq!((rt::live_count(), rt::live_bytes()), before);
    assert!(count <= 19, "fixed response allocated {count} objects");
}

#[track_caller]
fn complete_delivery(size: i64, initial: &str, expected: &str) {
    use fai_runtime as rt;
    let _guard = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut program = compile_http_probe(&format!(
        r#"
public deliver : Int -> Bool / {{ Concurrency, Net, Tls }}
let deliver size =
  let c = stdConcurrency
  let queue = {{ progress = c.channel 1, ready = c.channel 1, state = c.channel 1 }}
  let _ = c.send queue.state ({initial})
  let bytes = Bytes.fromString (String.joinArray "" (Array.repeat size "a"))
  let sender = {{ ChunkSender with send chunks = if chunks = [bytes] then Err "direct" else Err "wrong data" }}
  let reply = enqueueComplete sender c queue size [bytes]
  let _ = c.close queue.ready
  let ready = c.recv queue.ready
  let state = c.recv queue.state
  {expected}
public main : Runtime -> Unit / {{ Concurrency, Net, Tls }}
let main _ =
  let _ = deliver 1
  ()
"#
    ));
    let function = program.function(fai_syntax::Symbol::intern("deliver")).unwrap();
    let before = (rt::live_count(), rt::live_bytes());
    assert_eq!(run_output_probe(function, rt::make_int(size)), 3);
    assert_eq!((rt::live_count(), rt::live_bytes()), before);
}

#[test]
fn a_complete_reply_at_the_wire_limit_stays_queued() {
    complete_delivery(
        4096,
        "PendingOutput 0 Bytes.empty false",
        "reply = Ok false && ready = Some () && state = Some (PendingOutput 1 bytes false)",
    );
}

#[test]
fn a_larger_reply_propagates_the_direct_sender_error_after_flushing() {
    complete_delivery(
        4097,
        "PendingOutput 0 Bytes.empty false",
        r#"reply = Err "direct" && ready = None && state = Some (PendingOutput 0 Bytes.empty false)"#,
    );
}

#[test]
fn an_earlier_writer_failure_prevents_a_large_direct_send() {
    complete_delivery(
        4097,
        r#"FailedOutput "earlier write""#,
        r#"reply = Err "earlier write" && ready = None && state = Some (FailedOutput "earlier write")"#,
    );
}

#[test]
fn a_negative_wire_size_cannot_reach_the_queue_or_sender() {
    complete_delivery(
        -1,
        "PendingOutput 0 Bytes.empty false",
        r#"reply = Err "HTTP body is too large" && ready = None && state = Some (PendingOutput 0 Bytes.empty false)"#,
    );
}

#[test]
fn pipelined_requests_share_one_flushing_transport() {
    use fai_runtime as rt;
    let _guard = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut program = compile_http_probe(
        r#"
probeTransport : Transport { Net, Tls }
let probeTransport = { Transport with close _ = (), recv _ = Ok Bytes.empty, send _ = Ok () }
probeHandler : Request {} -> Result (ServerResponse {}) String
let probeHandler _ = Ok (Ready (textResponse 200 "ok"))
public testBatch : String -> Bool / { Concurrency, Net, Tls }
let testBatch input =
  let t = probeTransport
  serveBatchDetect (bufferedChunkSender t) stdConcurrency t (Bytes.fromString input) probeHandler = Ok ()
public main : Runtime -> Unit / { Concurrency, Net, Tls }
let main _ =
  let _ = testBatch ""
  ()
"#,
    );
    let function = program.function(fai_syntax::Symbol::intern("testBatch")).unwrap();
    let before = (rt::live_count(), rt::live_bytes());
    let measure = |count| {
        let request = rt::make_str(&"GET / HTTP/1.1\r\nHost: x\r\n\r\n".repeat(count));
        rt::reset_allocations();
        let result = run_output_probe(function, request);
        assert_eq!(result, 3, "the complete request batch should succeed");
        assert_eq!((rt::live_count(), rt::live_bytes()), before);
        rt::closure_allocations()
    };
    let short = measure(4);
    let long = measure(68);
    // Empty requests and complete text replies need no body suspension.
    // The flushing transport's closures belong to the connection.
    assert_eq!(long, short, "per-request closures: {short} → {long}");
}

#[test]
fn queued_bytes_keep_wire_order_and_issue_one_notification_per_batch() {
    use fai_runtime as rt;
    let _guard = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut program = compile_http_probe(
        r#"
public testBatch : Unit -> Bool / { Concurrency }
let testBatch _ =
  let c = stdConcurrency
  let queue = { progress = c.channel 1, ready = c.channel 2, state = c.channel 1 }
  let _ = c.send queue.state (PendingOutput 0 Bytes.empty false)
  let first = outputPut c queue [Bytes.fromString "abc", Bytes.fromList [0, 255]]
  let before = c.recv queue.state
  match before with
  | Some (PendingOutput 1 bytes false) ->
    let _ = c.send queue.state (PendingOutput 1 bytes false)
    let second = outputPut c queue [Bytes.fromString "xy", Bytes.empty]
    let _ = c.close queue.ready
    let ready = c.recv queue.ready
    let extra = c.recv queue.ready
    let state = c.recv queue.state
    let expected = Bytes.fromList [97, 98, 99, 0, 255, 120, 121]
    first = Ok () && second = Ok () && ready = Some () && extra = None && Bytes.length bytes = 5 && state = Some (PendingOutput 2 expected false)
  | _ -> false
public main : Runtime -> Unit / { Concurrency }
let main _ =
  let _ = testBatch ()
  ()
"#,
    );
    let function = program.function(fai_syntax::Symbol::intern("testBatch")).unwrap();
    let before = (rt::live_count(), rt::live_bytes());
    assert_eq!(run_output_probe(function, rt::FAI_UNIT), 3);
    assert_eq!((rt::live_count(), rt::live_bytes()), before);
}

#[test]
fn many_empty_chunks_are_combined_before_output_admission() {
    use fai_runtime as rt;
    let _guard = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut program = compile_http_probe(
        r#"
public testMessage : Unit -> Bool / { Concurrency, Net, Tls }
let testMessage _ =
  let c = stdConcurrency
  let queue = { progress = c.channel 1, ready = c.channel 1, state = c.channel 1 }
  let _ = c.send queue.state (PendingOutput 0 Bytes.empty false)
  let sender = { ChunkSender with send _ = Err "unexpected write" }
  let middle = List.map (fun _ -> Bytes.empty) (List.range 0 20000)
  let chunks = Bytes.fromString "head" :: List.append middle [Bytes.fromList [0, 255]]
  let sent = enqueueComplete sender c queue 6 chunks
  let state = c.recv queue.state
  sent = Ok false && state = Some (PendingOutput 1 (Bytes.fromList [104, 101, 97, 100, 0, 255]) false)
public main : Runtime -> Unit / { Concurrency, Net, Tls }
let main _ =
  let _ = testMessage ()
  ()
"#,
    );
    let function = program.function(fai_syntax::Symbol::intern("testMessage")).unwrap();
    let before = (rt::live_count(), rt::live_bytes());
    assert_eq!(run_output_probe(function, rt::FAI_UNIT), 3);
    assert_eq!((rt::live_count(), rt::live_bytes()), before);
}

#[test]
fn failed_output_reports_the_flush_error_and_stops_admission() {
    use fai_runtime as rt;
    let _guard = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut program = compile_http_probe(
        r#"
failingTransport : Transport { Net, Tls }
let failingTransport = { Transport with close _ = (), recv _ = Err "unexpected read", send _ = Err "failed send" }
public testFailure : Unit -> Bool / { Concurrency, Net, Tls }
let testFailure _ =
  let c = stdConcurrency
  let queue = { progress = c.channel 1, ready = c.channel 1, state = c.channel 1 }
  let _ = c.send queue.state (PendingOutput 1 (Bytes.fromString "first") true)
  let _ = c.send queue.ready ()
  let _ = c.close queue.ready
  let _ = outputWorker c queue failingTransport
  let _ = c.close queue.progress
  let woke = c.recv queue.progress
  let reported = outputFlush c queue
  let rejected = outputPut c queue [Bytes.fromString "second"]
  woke = Some () && reported = Err "failed send" && rejected = reported
public main : Runtime -> Unit / { Concurrency, Net, Tls }
let main _ =
  let _ = testFailure ()
  ()
"#,
    );
    let function = program.function(fai_syntax::Symbol::intern("testFailure")).unwrap();
    let before = (rt::live_count(), rt::live_bytes());
    assert_eq!(run_output_probe(function, rt::FAI_UNIT), 3);
    assert_eq!((rt::live_count(), rt::live_bytes()), before);
}

#[test]
fn completion_releases_only_in_flight_messages_and_wakes_a_registered_waiter_once() {
    let _guard = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut program = compile_http_probe(
        r#"
public testComplete : Unit -> Bool / { Concurrency }
let testComplete _ =
  let c = stdConcurrency
  let queue = { progress = c.channel 2, ready = c.channel 1, state = c.channel 1 }
  let queued = Bytes.fromString "middlelast"
  let _ = c.send queue.state (PendingOutput 16 queued true)
  let _ = outputComplete c queue 14 (Ok ())
  let state = c.recv queue.state
  let _ = c.send queue.state (PendingOutput 2 Bytes.empty false)
  let _ = outputComplete c queue 2 (Ok ())
  let _ = c.close queue.progress
  let signal = c.recv queue.progress
  let second = c.recv queue.progress
  let flushed = outputFlush c queue
  state = Some (PendingOutput 2 queued false) && signal = Some () && second = None && flushed = Ok ()
public main : Runtime -> Unit / { Concurrency }
let main _ =
  let _ = testComplete ()
  ()
"#,
    );
    let function = program.function(fai_syntax::Symbol::intern("testComplete")).unwrap();
    assert_eq!(run_output_probe(function, fai_runtime::FAI_UNIT), 3);
}

#[test]
fn in_flight_messages_alone_can_exhaust_admission() {
    let _guard = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut program = compile_http_probe(
        r#"
public testFull : Unit -> Bool / { Concurrency }
let testFull _ =
  let c = stdConcurrency
  let queue = { progress = c.channel 1, ready = c.channel 1, state = c.channel 1 }
  let _ = c.send queue.state (PendingOutput 16 Bytes.empty false)
  let _ = c.close queue.progress
  let blocked = outputPut c queue [Bytes.fromString "over limit"]
  let state = c.recv queue.state
  blocked = Err "buffered response writer cancelled" && state = Some (PendingOutput 16 Bytes.empty true)
public main : Runtime -> Unit / { Concurrency }
let main _ =
  let _ = testFull ()
  ()
"#,
    );
    let function = program.function(fai_syntax::Symbol::intern("testFull")).unwrap();
    assert_eq!(run_output_probe(function, fai_runtime::FAI_UNIT), 3);
}

#[test]
fn a_failed_batch_discards_queued_bytes_and_releases_a_waiting_flush() {
    let _guard = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut program = compile_http_probe(
        r#"
public testPending : Unit -> Bool / { Concurrency }
let testPending _ =
  let c = stdConcurrency
  let queue = { progress = c.channel 1, ready = c.channel 1, state = c.channel 1 }
  let _ = c.send queue.state (PendingOutput 2 (Bytes.fromString "pending") true)
  let _ = outputComplete c queue 1 (Err "disconnected")
  let _ = c.close queue.progress
  let signal = c.recv queue.progress
  let result = outputFlush c queue
  let state = c.recv queue.state
  signal = Some () && result = Err "disconnected" && state = Some (FailedOutput "disconnected")
public main : Runtime -> Unit / { Concurrency }
let main _ =
  let _ = testPending ()
  ()
"#,
    );
    let function = program.function(fai_syntax::Symbol::intern("testPending")).unwrap();
    assert_eq!(run_output_probe(function, fai_runtime::FAI_UNIT), 3);
}

#[test]
fn fragmented_pipeline_can_return_to_single_requests_and_batch_again() {
    server(HANDLER, false, |socket| {
        for _ in 0..32 {
            send(socket, b"GET /a HTTP/1.1\r\nHost: x\r\n\r\nG");
            assert_eq!(response(socket, false).body, b"/a:");
            send(socket, b"ET /b HTTP/1.1\r\nHost: x\r\n\r\n");
            assert_eq!(response(socket, false).body, b"/b:");
            send(socket, b"GET /c HTTP/1.1\r\nHost: x\r\n\r\n");
            assert_eq!(response(socket, false).body, b"/c:");
            send(socket, b"GET /d HTTP/1.1\r\nHost: x\r\n\r\nGET /e HTTP/1.1\r\nHost: x\r\n\r\n");
            assert_eq!(response(socket, false).body, b"/d:");
            assert_eq!(response(socket, false).body, b"/e:");
        }
    });
}

#[test]
fn an_isolated_request_after_a_pipeline_uses_the_direct_sender() {
    let _guard = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut program = compile_http_probe(
        r#"
nextRequest : Transport { Net, Tls }
let nextRequest = { Transport with close _ = (), recv _ = Ok (Bytes.fromString "GET /later HTTP/1.1\r\n\r\n"), send _ = Ok () }
directSender : ChunkSender
let directSender = { ChunkSender with send _ = Err "direct" }
respondToPath : Request {} -> Result (ServerResponse {}) String
let respondToPath request = Ok (Ready (textResponse 200 (Url.path request.url)))
public testDirect : Unit -> Bool / { Concurrency, Net, Tls }
let testDirect _ =
  let wire = Bytes.fromString "GET /one HTTP/1.1\r\n\r\nGET /two HTTP/1.1\r\n\r\n"
  serveBatchDetect directSender stdConcurrency nextRequest wire respondToPath = Err "direct"
public main : Runtime -> Unit / { Concurrency, Net, Tls }
let main _ =
  let _ = testDirect ()
  ()
"#,
    );
    let function = program.function(fai_syntax::Symbol::intern("testDirect")).unwrap();
    assert_eq!(run_output_probe(function, fai_runtime::FAI_UNIT), 3);
}

#[test]
fn buffered_chunk_decoding_never_copies_each_unread_suffix() {
    use fai_runtime as rt;
    let _guard = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut program = compile_http_probe(
        r#"
public collectChunks : String -> Bytes
let collectChunks input =
  let t = { Transport with close _ = (), recv _ = Err "unexpected read", send _ = Ok () }
  match readRequestChunked t (Bytes.fromString input) 0 ChunkSize [] with
  | Ok (chunks, _, _) -> Bytes.concatMany chunks
  | _ -> Bytes.empty
public main : Runtime -> Unit
let main _ = ()
"#,
    );
    let function = program.function(fai_syntax::Symbol::intern("collectChunks")).unwrap();
    let before = (rt::live_count(), rt::live_bytes());
    let measure = |n| {
        let wire = rt::make_str(&("1\r\nx\r\n".repeat(n) + "0\r\n\r\n"));
        rt::reset_allocations();
        let result = rt::apply(function, &[wire]);
        let allocated = rt::allocated_bytes();
        let expected = rt::fai_bytes_from_string(rt::make_str(&"x".repeat(n)));
        assert_eq!(rt::fai_equal(result, expected), 3);
        assert_eq!((rt::live_count(), rt::live_bytes()), before);
        allocated
    };
    let short = measure(16);
    let long = measure(1024);
    assert!(long <= 65 * short, "copied chunk suffixes: {short} → {long}");
}

#[test]
fn buffered_request_decoding_allocates_linearly_in_the_number_of_heads() {
    use fai_runtime as rt;
    let _guard = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut program = compile_http_probe(
        r#"
countBuffered : Bytes -> Int -> Int -> Int
let countBuffered input start count =
  let t = { Transport with close _ = (), recv _ = Err "unexpected read", send _ = Ok () }
  match parseRequestAfter t input start with
  | Ok { close = false, rest = buf, next | _ } ->
    if Bytes.isEmpty buf then count + 1 else countBuffered buf next (count + 1)
  | _ -> -1
public countHeads : String -> Int
let countHeads wire = countBuffered (Bytes.fromString wire) 0 0
public main : Runtime -> Unit
let main _ = ()
"#,
    );
    let function = program.function(fai_syntax::Symbol::intern("countHeads")).unwrap();
    let before = (rt::live_count(), rt::live_bytes());
    let measure = |n| {
        let wire = rt::make_str(&"GET /items HTTP/1.1\r\nHost: local\r\n\r\n".repeat(n));
        rt::reset_allocations();
        let count = rt::apply(function, &[wire]);
        assert_eq!(rt::read_int(count), n as i64);
        rt::fai_drop(count);
        assert_eq!((rt::live_count(), rt::live_bytes()), before);
        rt::allocated_bytes()
    };
    let short = measure(16);
    let long = measure(1024);
    assert!(long <= 65 * short, "copying unread suffixes: {short} → {long}");
}

#[test]
fn repeated_request_decoding_keeps_bounded_live_storage() {
    use fai_runtime as runtime;
    use fai_syntax::Symbol;

    let _guard = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut program = compile_http_probe(
        r#"
testDecodeLoop : Int -> Int -> Int
let testDecodeLoop count total =
  if count = 0 then total else
    let transport = { Transport with close _ = (), recv _ = Err "unexpected read", send _ = Ok () }
    match parseRequestAfter transport (Bytes.fromString "POST /one HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nab\r\n0\r\nX-End: yes\r\n\r\n") 0 with
    | Ok { chunks, close = false, headers, method, next = 0, rest, url } ->
      let request = receivedRequest method url headers chunks
      match bodyText request.body with
      | Ok text -> testDecodeLoop (count - 1) (total + String.length text)
      | Err _ -> -1
    | _ -> -1
public testDecodeMany : Int -> Int
let testDecodeMany count = testDecodeLoop count 0
public main : Runtime -> Unit
let main _ = ()
"#,
    );
    let function = program.function(Symbol::intern("testDecodeMany")).unwrap();
    let baseline = (runtime::live_count(), runtime::live_bytes());
    let measure = |count| {
        runtime::reset_allocations();
        let result = runtime::apply(function, &[runtime::make_int(count)]);
        assert_eq!(runtime::read_int(result), count * 2);
        let peak = (runtime::peak_live_count(), runtime::peak_live_bytes());
        runtime::fai_drop(result);
        assert_eq!((runtime::live_count(), runtime::live_bytes()), baseline);
        peak
    };
    let short = measure(8);
    let long = measure(4096);
    assert_eq!(short, long, "request count must not increase live storage");
}
