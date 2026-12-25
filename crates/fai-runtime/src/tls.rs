//! The TLS engine backing the `Tls` capability (HTTPS), a thin sans-I/O wrapper
//! over [`rustls`] with the `ring` crypto provider.
//!
//! rustls does **no** socket I/O: it is a pure state machine fed ciphertext and
//! producing ciphertext/plaintext through in-memory buffers. So all the networking
//! stays in Fai over the existing `Net` capability — Fai drives the handshake and
//! shuttles bytes between the socket and this engine. These operations are
//! pure-CPU (no blocking, no parking); the only effect is the secure randomness the
//! handshake consumes, which is why they sit behind a capability.
//!
//! A `Tls` Fai value is a reference-counted heap cell (`KIND_TLS`) whose slot owns a
//! raw `Arc<TlsObject>` (a rustls connection behind a `Mutex`, so a value shared
//! across worker threads is safe); the free path drops that `Arc`. The handshake
//! and record layer, certificate parsing, and chain/hostname verification all live
//! inside rustls (audited), never reimplemented in Fai.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::mem::ManuallyDrop;
use std::sync::{Arc, Mutex, Once};

use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use rustls::{
    ClientConfig, ClientConnection, Connection, RootCertStore, ServerConfig, ServerConnection,
};

use crate::{Value, err_result, ok_result};

/// State-flag bits returned by [`fai_tls_state`], read by the Fai pump loop.
const STATE_HANDSHAKING: i64 = 1;
const STATE_WANTS_WRITE: i64 = 2;
const STATE_WANTS_READ: i64 = 4;

// A single transport read can complete a partial record as well as the
// following records. Their combined plaintext can exceed rustls's watermark
// before it has accepted the entire read.
const INPUT_WINDOW: usize = 16_384;

/// The rustls connection owned by a `Tls` handle cell. Behind a `Mutex` so a handle
/// shared across tasks/workers (biased reference counting) is safe to step.
struct TlsObject {
    conn: Mutex<TlsState>,
}

struct TlsState {
    connection: Connection,
    input_closed: bool,
    // The oldest plaintext, drained before the engine's own receive queue.
    prefix: VecDeque<u8>,
}

impl TlsObject {
    fn new(connection: Connection) -> Self {
        Self {
            conn: Mutex::new(TlsState { connection, input_closed: false, prefix: VecDeque::new() }),
        }
    }
}

/// Installs the `ring` crypto provider as the process default once, so the rustls
/// config builders (which read the default provider) work without aws-lc-rs.
fn ensure_provider() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        // Ignore the result: a duplicate install (e.g. another caller raced) is fine.
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

/// Builds the client trust store: the bundled Mozilla roots, plus any extra PEM
/// certificate authorities (for a private CA or a test's self-signed cert).
fn client_roots(extra_pem: Option<&[u8]>) -> Result<RootCertStore, String> {
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    if let Some(pem) = extra_pem {
        let mut reader = pem;
        for cert in rustls_pemfile::certs(&mut reader) {
            let cert = cert.map_err(|e| format!("reading a root certificate: {e}"))?;
            roots.add(cert).map_err(|e| format!("adding a root certificate: {e}"))?;
        }
    }
    Ok(roots)
}

/// Builds a client TLS session for `hostname`, verifying the server against the
/// bundled roots plus any `extra_roots_pem`.
fn new_client(hostname: &str, extra_roots_pem: Option<&[u8]>) -> Result<TlsObject, String> {
    ensure_provider();
    let roots = client_roots(extra_roots_pem)?;
    let config = ClientConfig::builder().with_root_certificates(roots).with_no_client_auth();
    let server_name = ServerName::try_from(hostname.to_owned())
        .map_err(|e| format!("invalid server name: {e}"))?;
    let conn = ClientConnection::new(Arc::new(config), server_name)
        .map_err(|e| format!("starting the TLS client: {e}"))?;
    Ok(TlsObject::new(Connection::Client(conn)))
}

/// Builds a server TLS session presenting `cert_pem` (a certificate chain) with
/// `key_pem` (a PKCS#8/PKCS#1/SEC1 private key).
fn new_server(cert_pem: &[u8], key_pem: &[u8]) -> Result<TlsObject, String> {
    ensure_provider();
    let mut cert_reader = cert_pem;
    let certs: Vec<CertificateDer<'static>> = rustls_pemfile::certs(&mut cert_reader)
        .collect::<Result<_, _>>()
        .map_err(|e| format!("reading the certificate chain: {e}"))?;
    if certs.is_empty() {
        return Err("no certificate found in the certificate PEM".to_owned());
    }
    let mut key_reader = key_pem;
    let key: PrivateKeyDer<'static> = rustls_pemfile::private_key(&mut key_reader)
        .map_err(|e| format!("reading the private key: {e}"))?
        .ok_or_else(|| "no private key found in the key PEM".to_owned())?;
    let config = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|e| format!("building the TLS server config: {e}"))?;
    let conn = ServerConnection::new(Arc::new(config))
        .map_err(|e| format!("starting the TLS server: {e}"))?;
    Ok(TlsObject::new(Connection::Server(conn)))
}

/// Feeds ciphertext (read from the socket) into the session and advances the state
/// machine. Reports the consumed prefix; plaintext backpressure leaves the suffix
/// with the caller. Empty input records transport EOF, distinct from close-notify.
fn feed_incoming(obj: &TlsObject, data: &[u8]) -> Result<usize, String> {
    let mut state = obj.conn.lock().expect("tls lock");
    if data.is_empty() {
        state.input_closed = true;
        return Ok(0);
    }
    if state.input_closed {
        return Err("TLS ciphertext received after transport EOF".into());
    }
    let TlsState { connection: conn, prefix, .. } = &mut *state;
    if !prefix.is_empty() {
        return Ok(0);
    }
    let mut cursor = data;
    while !cursor.is_empty() {
        let n = match conn.read_tls(&mut cursor) {
            Ok(n) => n,
            // A byte slice cannot fail at I/O. rustls documents Other here
            // as backpressure. Make room once for the rest of a bounded
            // read, never for an oversized batch or an already full session.
            Err(e) if e.kind() == std::io::ErrorKind::Other => {
                if data.len() > INPUT_WINDOW || cursor.len() == data.len() || !prefix.is_empty() {
                    break;
                }
                let mut plain = vec![0; INPUT_WINDOW];
                let n = conn.reader().read(&mut plain).map_err(|e| format!("TLS read: {e}"))?;
                if n == 0 {
                    break;
                }
                plain.truncate(n);
                *prefix = plain.into();
                continue;
            }
            Err(e) => return Err(format!("TLS read_tls: {e}")),
        };
        if n == 0 {
            break;
        }
        conn.process_new_packets().map_err(|e| format!("TLS protocol error: {e}"))?;
    }
    Ok(data.len() - cursor.len())
}

/// Drains the ciphertext the session wants to send (to be written to the socket).
fn take_outgoing(obj: &TlsObject) -> Result<Vec<u8>, String> {
    let mut state = obj.conn.lock().expect("tls lock");
    let conn = &mut state.connection;
    let mut out = Vec::new();
    while conn.wants_write() {
        conn.write_tls(&mut out).map_err(|e| format!("TLS write_tls: {e}"))?;
    }
    Ok(out)
}

/// Reads plaintext: None means pending, Some(empty) is authenticated close-notify,
/// and unclean transport EOF is an error after any buffered plaintext is drained.
fn read_plaintext(obj: &TlsObject, cap: usize) -> Result<Option<Vec<u8>>, String> {
    if cap == 0 {
        return Ok(None);
    }
    let mut state = obj.conn.lock().expect("tls lock");
    if !state.prefix.is_empty() {
        let bytes = if cap >= state.prefix.len() {
            Vec::from(std::mem::take(&mut state.prefix))
        } else {
            state.prefix.drain(..cap).collect()
        };
        return Ok(Some(bytes));
    }
    if state.input_closed {
        match state.connection.read_tls(&mut &[][..]) {
            Ok(_) => {}
            // A full plaintext buffer is drained below; EOF will be registered
            // on the next read after that backpressure is relieved.
            Err(e) if e.kind() == std::io::ErrorKind::Other => {}
            Err(e) => return Err(format!("TLS transport EOF: {e}")),
        }
    }
    let mut buf = vec![0u8; cap.min(65_536)];
    match state.connection.reader().read(&mut buf) {
        Ok(n) => {
            buf.truncate(n);
            Ok(Some(buf))
        }
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Ok(None),
        Err(e) => Err(format!("TLS read: {e}")),
    }
}

/// Queues as much plaintext as the bounded output buffer accepts. Drain
/// [`take_outgoing`] before retrying the unaccepted suffix, including on zero.
fn write_plaintext(obj: &TlsObject, data: &[u8]) -> Result<usize, String> {
    let mut state = obj.conn.lock().expect("tls lock");
    state.connection.writer().write(data).map_err(|e| format!("TLS write: {e}"))
}

/// The state-flag bitmask read by the Fai pump (handshaking / wants-write /
/// wants-read).
fn state(obj: &TlsObject) -> i64 {
    let state = obj.conn.lock().expect("tls lock");
    let conn = &state.connection;
    let mut flags = 0;
    if conn.is_handshaking() {
        flags |= STATE_HANDSHAKING;
    }
    if conn.wants_write() {
        flags |= STATE_WANTS_WRITE;
    }
    if !state.input_closed && state.prefix.is_empty() && conn.wants_read() {
        flags |= STATE_WANTS_READ;
    }
    flags
}

// ---------------------------------------------------------------------------
// The `KIND_TLS` handle cell and the C-ABI operations.
// ---------------------------------------------------------------------------

/// Wraps a TLS session as a Fai `KIND_TLS` value owning the `Arc`.
fn tls_handle_value(obj: TlsObject) -> Value {
    let raw = Arc::into_raw(Arc::new(obj)) as usize as i64;
    let p = crate::alloc_obj(crate::HEADER_SIZE + 8, std::ptr::addr_of!(crate::FAI_TLS_DESC));
    // SAFETY: `p` has room for the header and one slot.
    unsafe { crate::write_i64(p, crate::HANDLE_PTR_OFFSET, raw) };
    crate::from_obj(p)
}

/// Releases the `Arc<TlsObject>` a dead TLS cell owned (called by `free_obj`).
pub(crate) fn drop_tls_handle(raw: i64) {
    // SAFETY: `raw` came from `Arc::into_raw` in `tls_handle_value`.
    drop(unsafe { Arc::from_raw(raw as usize as *const TlsObject) });
}

/// Borrows the `Arc<TlsObject>` from a TLS value without consuming a reference.
fn tls_of(v: Value) -> ManuallyDrop<Arc<TlsObject>> {
    // SAFETY: `v` is a live `KIND_TLS` cell whose slot holds the `Arc` pointer.
    let raw = unsafe { crate::read_i64(crate::as_obj(v), crate::HANDLE_PTR_OFFSET) };
    ManuallyDrop::new(unsafe { Arc::from_raw(raw as usize as *const TlsObject) })
}

/// `Tls.client`: start a client session verifying `hostname` against the bundled
/// roots. Returns `Result Tls String`. Consumes `hostname`.
#[unsafe(no_mangle)]
pub extern "C" fn fai_tls_client(hostname: Value) -> Value {
    // SAFETY: `hostname` is a boxed `String`.
    let h = unsafe { crate::string_str(hostname) }.to_owned();
    crate::fai_drop(hostname);
    match new_client(&h, None) {
        Ok(obj) => ok_result(tls_handle_value(obj)),
        Err(e) => err_result(&e),
    }
}

/// `Tls.clientWithRoots`: like `client`, additionally trusting the certificate
/// authorities in `roots_pem` (a private CA, or a test's self-signed cert). Returns
/// `Result Tls String`. Consumes both operands.
#[unsafe(no_mangle)]
pub extern "C" fn fai_tls_client_with_roots(hostname: Value, roots_pem: Value) -> Value {
    // SAFETY: `hostname` is a boxed `String`, `roots_pem` a boxed `Bytes`.
    let h = unsafe { crate::string_str(hostname) }.to_owned();
    let result = {
        let pem = unsafe { crate::bytes_bytes(roots_pem) };
        new_client(&h, Some(pem))
    };
    crate::fai_drop(hostname);
    crate::fai_drop(roots_pem);
    match result {
        Ok(obj) => ok_result(tls_handle_value(obj)),
        Err(e) => err_result(&e),
    }
}

/// `Tls.server`: start a server session presenting `cert_pem` (chain) with
/// `key_pem`. Returns `Result Tls String`. Consumes both operands.
#[unsafe(no_mangle)]
pub extern "C" fn fai_tls_server(cert_pem: Value, key_pem: Value) -> Value {
    let result = {
        // SAFETY: both are boxed `Bytes`, valid until dropped below.
        let cert = unsafe { crate::bytes_bytes(cert_pem) };
        let key = unsafe { crate::bytes_bytes(key_pem) };
        new_server(cert, key)
    };
    crate::fai_drop(cert_pem);
    crate::fai_drop(key_pem);
    match result {
        Ok(obj) => ok_result(tls_handle_value(obj)),
        Err(e) => err_result(&e),
    }
}

/// `Tls.feedIncoming`: feed ciphertext (read from the socket) into the session.
/// Returns the consumed byte count as `Result Int String`. An empty input records
/// transport EOF. Consumes both operands.
#[unsafe(no_mangle)]
pub extern "C" fn fai_tls_feed_incoming(tls: Value, bytes: Value) -> Value {
    let result = {
        let obj = tls_of(tls);
        // SAFETY: `bytes` is a boxed `Bytes`, valid until dropped below.
        let data = unsafe { crate::bytes_bytes(bytes) };
        feed_incoming(&obj, data)
    };
    crate::fai_drop(tls);
    crate::fai_drop(bytes);
    match result {
        Ok(count) => ok_result(crate::make_int(count as i64)),
        Err(e) => err_result(&e),
    }
}

/// `Tls.takeOutgoing`: drain the ciphertext the session wants to send. Returns
/// `Result Bytes String` (empty when nothing is pending). Consumes `tls`.
#[unsafe(no_mangle)]
pub extern "C" fn fai_tls_take_outgoing(tls: Value) -> Value {
    let result = {
        let obj = tls_of(tls);
        take_outgoing(&obj)
    };
    crate::fai_drop(tls);
    match result {
        Ok(buf) => ok_result(crate::make_bytes(&buf)),
        Err(e) => err_result(&e),
    }
}

/// `Tls.readPlaintext`: read up to `max` bytes of decrypted application data.
/// Returns `Result (Option Bytes) String`: None is pending, Some(empty) is clean
/// EOF, and truncation is an error. Consumes `tls`;
/// `max` is an `Int`.
#[unsafe(no_mangle)]
pub extern "C" fn fai_tls_read_plaintext(tls: Value, max: Value) -> Value {
    let cap = crate::unbox_int(max).max(0) as usize;
    let result = {
        let obj = tls_of(tls);
        read_plaintext(&obj, cap)
    };
    crate::fai_drop(tls);
    crate::fai_drop(max);
    match result {
        Ok(Some(buf)) => ok_result(crate::some_value(crate::make_bytes(&buf))),
        Ok(None) => ok_result(1),
        Err(e) => err_result(&e),
    }
}

/// `Tls.writePlaintext`: queue plaintext to be encrypted. Returns the accepted
/// byte count as `Result Int String` (zero when full). Consumes both operands.
#[unsafe(no_mangle)]
pub extern "C" fn fai_tls_write_plaintext(tls: Value, bytes: Value) -> Value {
    let result = {
        let obj = tls_of(tls);
        // SAFETY: `bytes` is a boxed `Bytes`, valid until dropped below.
        let data = unsafe { crate::bytes_bytes(bytes) };
        write_plaintext(&obj, data)
    };
    crate::fai_drop(tls);
    crate::fai_drop(bytes);
    match result {
        Ok(count) => ok_result(crate::make_int(count as i64)),
        Err(e) => err_result(&e),
    }
}

/// `Tls.state`: the state-flag bitmask (bit 0 handshaking, bit 1 wants-write, bit 2
/// wants-read) as an `Int`. Consumes `tls`.
#[unsafe(no_mangle)]
pub extern "C" fn fai_tls_state(tls: Value) -> Value {
    let flags = {
        let obj = tls_of(tls);
        state(&obj)
    };
    crate::fai_drop(tls);
    crate::fai_box_int(flags)
}

/// `Tls.close`: send a close-notify alert and release this reference. Returns
/// `Unit` (the close-notify ciphertext is produced for the caller's last
/// `takeOutgoing` if it chooses to flush it).
#[unsafe(no_mangle)]
pub extern "C" fn fai_tls_close(tls: Value) -> Value {
    {
        let obj = tls_of(tls);
        obj.conn.lock().expect("tls lock").connection.send_close_notify();
    }
    crate::fai_drop(tls);
    crate::FAI_UNIT
}

fn server_endpoint(obj: &TlsObject) -> Result<Vec<u8>, String> {
    let state = obj.conn.lock().expect("tls lock");
    let cert = state
        .connection
        .peer_certificates()
        .and_then(|chain| chain.first())
        .ok_or("TLS peer certificate is unavailable")?;
    let (_, parsed) = x509_parser::parse_x509_certificate(cert.as_ref())
        .map_err(|_| "invalid TLS peer certificate")?;
    let oid = parsed.signature_algorithm.algorithm.to_id_string();
    let algorithm = match oid.as_str() {
        "1.2.840.113549.1.1.12" | "1.2.840.10045.4.3.3" => &ring::digest::SHA384,
        "1.2.840.113549.1.1.13" | "1.2.840.10045.4.3.4" => &ring::digest::SHA512,
        "1.2.840.113549.1.1.4"
        | "1.2.840.113549.1.1.5"
        | "1.2.840.113549.1.1.11"
        | "1.2.840.10045.4.1"
        | "1.2.840.10045.4.3.2"
        | "1.3.101.112"
        | "1.3.101.113" => &ring::digest::SHA256,
        _ => return Err("unsupported certificate signature for channel binding".into()),
    };
    Ok(ring::digest::digest(algorithm, cert.as_ref()).as_ref().to_vec())
}

/// RFC 5929 endpoint binding, consuming one TLS handle reference.
#[unsafe(no_mangle)]
pub extern "C" fn fai_tls_server_endpoint(value: Value) -> Value {
    let result = server_endpoint(&tls_of(value));
    crate::fai_drop(value);
    match result {
        Ok(bytes) => ok_result(crate::make_bytes(&bytes)),
        Err(error) => err_result(&error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_binding_uses_the_authenticated_peer_certificate() {
        let (client, _) = connected_pair();
        let bound = server_endpoint(&client).unwrap();
        let state = client.conn.lock().unwrap();
        let cert = &state.connection.peer_certificates().unwrap()[0];
        assert_eq!(bound, ring::digest::digest(&ring::digest::SHA256, cert.as_ref()).as_ref());
    }

    /// Generates an ephemeral self-signed cert+key (PEM) for `localhost`.
    fn self_signed() -> (Vec<u8>, Vec<u8>) {
        let cert = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()])
            .expect("generate self-signed cert");
        (cert.cert.pem().into_bytes(), cert.key_pair.serialize_pem().into_bytes())
    }

    fn connected_pair() -> (TlsObject, TlsObject) {
        let (cert_pem, key_pem) = self_signed();
        let client = new_client("localhost", Some(&cert_pem)).expect("client");
        let server = new_server(&cert_pem, &key_pem).expect("server");

        // Pump until neither side has ciphertext to send and both finished handshaking.
        for _ in 0..20 {
            let c2s = take_outgoing(&client).expect("client out");
            if !c2s.is_empty() {
                feed_incoming(&server, &c2s).expect("server feed");
            }
            let s2c = take_outgoing(&server).expect("server out");
            if !s2c.is_empty() {
                feed_incoming(&client, &s2c).expect("client feed");
            }
            if !client.conn.lock().unwrap().connection.is_handshaking()
                && !server.conn.lock().unwrap().connection.is_handshaking()
                && c2s.is_empty()
                && s2c.is_empty()
            {
                break;
            }
        }
        assert!(
            !client.conn.lock().unwrap().connection.is_handshaking(),
            "client handshake completed"
        );
        assert!(
            !server.conn.lock().unwrap().connection.is_handshaking(),
            "server handshake completed"
        );
        (client, server)
    }

    #[test]
    fn client_and_server_complete_a_handshake_and_exchange_data() {
        let (client, server) = connected_pair();

        // Client writes application data; flush its ciphertext to the server.
        assert_eq!(write_plaintext(&client, b"hello tls").expect("write"), 9);
        let app = take_outgoing(&client).expect("client app out");
        feed_incoming(&server, &app).expect("server feed app");
        let got = read_plaintext(&server, 64).expect("server read").expect("ready plaintext");
        assert_eq!(&got, b"hello tls", "the server decrypted the client's data");
    }

    fn split_download(client: &TlsObject, server: &TlsObject) -> Vec<u8> {
        // End one socket read inside a large record. The next read completes
        // it and a small record, then starts a third record. The first two
        // records together exceed the TLS engine's plaintext watermark.
        let first = vec![1; 16_384];
        let second = vec![2; 512];
        let third = vec![3; 12_000];
        let mut wire = Vec::new();
        for part in [&first, &second, &third] {
            assert_eq!(write_plaintext(server, part).unwrap(), part.len());
            wire.extend(take_outgoing(server).unwrap());
        }
        let (prefix, tail) = wire.split_at(15_500);
        assert!(tail.len() <= 16_384);
        assert_eq!(feed_incoming(client, prefix).unwrap(), prefix.len());
        assert_eq!(read_plaintext(client, 4096).unwrap(), None);
        assert_eq!(feed_incoming(client, tail).unwrap(), tail.len());
        [first, second, third].concat()
    }

    #[test]
    fn bounded_download_accepts_coalesced_records_after_a_split_record() {
        let (client, server) = connected_pair();
        let expected = split_download(&client, &server);
        let mut delivered = Vec::new();
        while let Some(chunk) = read_plaintext(&client, 417).unwrap() {
            assert!(!chunk.is_empty() && chunk.len() <= 417);
            delivered.extend(chunk);
        }
        assert_eq!(delivered, expected);
    }

    #[test]
    fn coalesced_plaintext_preserves_backpressure_until_drained() {
        let (client, server) = connected_pair();
        let expected = split_download(&client, &server);
        assert_eq!(state(&client) & STATE_WANTS_READ, 0);
        assert_eq!(read_plaintext(&client, 0).unwrap(), None);
        assert_eq!(write_plaintext(&server, b"next").unwrap(), 4);
        let next = take_outgoing(&server).unwrap();
        assert_eq!(feed_incoming(&client, &next).unwrap(), 0);
        let mut plain = Vec::new();
        while let Some(chunk) = read_plaintext(&client, 65_536).unwrap() {
            assert!(!chunk.is_empty());
            plain.extend(chunk);
        }
        assert_eq!(plain, expected);
        assert_ne!(state(&client) & STATE_WANTS_READ, 0);
        assert_eq!(feed_incoming(&client, &next).unwrap(), next.len());
        assert_eq!(read_plaintext(&client, 12).unwrap(), Some(b"next".to_vec()));
    }

    #[test]
    fn transport_eof_after_coalesced_input_reports_truncation_after_all_plaintext() {
        let (client, server) = connected_pair();
        let expected = split_download(&client, &server);
        feed_incoming(&client, &[]).unwrap();
        let mut plain = Vec::new();
        while plain.len() < expected.len() {
            let chunk = read_plaintext(&client, 4000).unwrap().expect("buffered plaintext");
            assert!(!chunk.is_empty());
            plain.extend(chunk);
        }
        assert_eq!(plain, expected);
        assert!(read_plaintext(&client, 4000).unwrap_err().contains("close_notify"));
    }

    fn transfer(client: &TlsObject, server: &TlsObject, data: &[u8]) -> Vec<u8> {
        let mut offset = 0;
        let mut received = Vec::new();
        while offset < data.len() {
            let accepted = write_plaintext(client, &data[offset..]).expect("write progress");
            assert!(accepted > 0 && accepted <= data.len() - offset);
            offset += accepted;
            let cipher = take_outgoing(client).expect("ciphertext");
            assert!(cipher.len() <= 70_000, "outgoing data stays bounded");
            received.extend(receive_cipher(server, &cipher));
        }
        received
    }

    fn receive_cipher(server: &TlsObject, cipher: &[u8]) -> Vec<u8> {
        let mut received = Vec::new();
        // Mirror bounded socket reads, draining plaintext between input chunks.
        for chunk in cipher.chunks(16_384) {
            assert_eq!(feed_incoming(server, chunk).expect("feed peer"), chunk.len());
            while let Some(plain) = read_plaintext(server, 4096).expect("read peer") {
                if plain.is_empty() {
                    break;
                }
                received.extend_from_slice(&plain);
            }
        }
        received
    }

    #[track_caller]
    fn large_roundtrip(size: usize) {
        let (client, server) = connected_pair();
        let data: Vec<u8> = (0..size).map(|i| (i % 251) as u8).collect();
        assert_eq!(transfer(&client, &server, &data), data);
    }

    #[test]
    fn writes_below_output_capacity_round_trip() {
        large_roundtrip(65_535);
    }

    #[test]
    fn writes_at_output_capacity_round_trip() {
        large_roundtrip(65_536);
    }

    #[test]
    fn writes_above_output_capacity_round_trip() {
        large_roundtrip(65_537);
    }

    #[test]
    fn megabyte_writes_round_trip_with_bounded_buffering() {
        large_roundtrip(1_048_576);
    }

    #[test]
    fn empty_write_reports_zero_without_queuing_ciphertext() {
        let (client, _) = connected_pair();
        assert_eq!(write_plaintext(&client, b"").unwrap(), 0);
        assert!(take_outgoing(&client).unwrap().is_empty());
    }

    #[test]
    fn pending_plaintext_is_distinct_from_authenticated_eof() {
        let (client, server) = connected_pair();
        assert_eq!(read_plaintext(&server, 64).unwrap(), None);
        client.conn.lock().unwrap().connection.send_close_notify();
        let close = take_outgoing(&client).unwrap();
        assert_eq!(feed_incoming(&server, &close).unwrap(), close.len());
        assert_eq!(read_plaintext(&server, 64).unwrap(), Some(Vec::new()));
        assert_eq!(read_plaintext(&server, 64).unwrap(), Some(Vec::new()));
    }

    #[test]
    fn buffered_plaintext_is_drained_before_clean_eof() {
        let (client, server) = connected_pair();
        assert_eq!(write_plaintext(&client, b"data").unwrap(), 4);
        client.conn.lock().unwrap().connection.send_close_notify();
        let cipher = take_outgoing(&client).unwrap();
        assert_eq!(feed_incoming(&server, &cipher).unwrap(), cipher.len());
        assert_eq!(read_plaintext(&server, 2).unwrap(), Some(b"da".to_vec()));
        assert_eq!(read_plaintext(&server, 2).unwrap(), Some(b"ta".to_vec()));
        assert_eq!(read_plaintext(&server, 2).unwrap(), Some(Vec::new()));
    }

    #[test]
    fn raw_transport_eof_reports_tls_truncation() {
        let (_, server) = connected_pair();
        assert_eq!(feed_incoming(&server, b"").unwrap(), 0);
        assert!(read_plaintext(&server, 64).unwrap_err().contains("close_notify"));
    }

    #[test]
    fn transport_eof_preserves_buffered_plaintext_before_reporting_truncation() {
        let (client, server) = connected_pair();
        write_plaintext(&client, b"data").unwrap();
        let cipher = take_outgoing(&client).unwrap();
        feed_incoming(&server, &cipher).unwrap();
        feed_incoming(&server, b"").unwrap();
        assert_eq!(read_plaintext(&server, 64).unwrap(), Some(b"data".to_vec()));
        assert!(read_plaintext(&server, 64).is_err());
    }

    #[test]
    fn an_incomplete_tls_record_at_eof_is_not_an_empty_stream() {
        let (client, server) = connected_pair();
        write_plaintext(&client, b"data").unwrap();
        let cipher = take_outgoing(&client).unwrap();
        feed_incoming(&server, &cipher[..cipher.len() - 1]).unwrap();
        assert_eq!(read_plaintext(&server, 64).unwrap(), None);
        feed_incoming(&server, b"").unwrap();
        assert!(read_plaintext(&server, 64).is_err());
    }

    #[test]
    fn zero_capacity_does_not_fabricate_clean_eof() {
        let (_, server) = connected_pair();
        assert_eq!(read_plaintext(&server, 0).unwrap(), None);
    }

    #[test]
    fn ciphertext_after_transport_eof_is_rejected() {
        let (client, server) = connected_pair();
        feed_incoming(&server, b"").unwrap();
        write_plaintext(&client, b"data").unwrap();
        assert!(feed_incoming(&server, &take_outgoing(&client).unwrap()).is_err());
    }

    #[test]
    fn oversized_ciphertext_batches_report_progress_and_resume_after_draining() {
        let (client, server) = connected_pair();
        let data: Vec<_> = (0..1_048_576).map(|i| (i % 251) as u8).collect();
        let mut cipher = Vec::new();
        let mut written = 0;
        while written < data.len() {
            written += write_plaintext(&client, &data[written..]).unwrap();
            cipher.extend(take_outgoing(&client).unwrap());
        }
        let mut consumed = feed_incoming(&server, &cipher).unwrap();
        assert!(consumed > 0 && consumed < cipher.len());
        assert_eq!(feed_incoming(&server, &cipher[consumed..]).unwrap(), 0);
        let mut plain = Vec::new();
        loop {
            while let Some(chunk) = read_plaintext(&server, 4096).unwrap() {
                assert!(!chunk.is_empty());
                plain.extend(chunk);
            }
            if consumed == cipher.len() {
                break;
            }
            let accepted = feed_incoming(&server, &cipher[consumed..]).unwrap();
            assert!(accepted > 0 && accepted <= cipher.len() - consumed);
            consumed += accepted;
        }
        assert_eq!(plain, data);
    }

    #[test]
    fn full_writer_reports_zero_and_resumes_after_drain() {
        let (client, server) = connected_pair();
        let data = vec![42; 1_048_576];
        let accepted = write_plaintext(&client, &data).unwrap();
        assert!(accepted > 0 && accepted < data.len());
        assert_eq!(write_plaintext(&client, &data[accepted..]).unwrap(), 0);
        let cipher = take_outgoing(&client).unwrap();
        assert_eq!(receive_cipher(&server, &cipher), data[..accepted]);
        assert_eq!(transfer(&client, &server, &data[accepted..]), data[accepted..]);
    }

    #[test]
    fn sequential_large_writes_preserve_byte_order() {
        let (client, server) = connected_pair();
        let first = vec![17; 131_072];
        let second = vec![93; 131_072];
        assert_eq!(transfer(&client, &server, &first), first);
        assert_eq!(transfer(&client, &server, &second), second);
    }

    #[test]
    fn small_output_buffer_reports_partial_progress() {
        let (client, server) = connected_pair();
        client.conn.lock().unwrap().connection.set_buffer_limit(Some(1024));
        let data = vec![123; 65_537];
        assert_eq!(transfer(&client, &server, &data), data);
    }

    mod proptests {
        use super::*;
        use proptest::prelude::*;

        proptest! {
            #![proptest_config(ProptestConfig::with_cases(32))]
            #[test]
            fn drained_sessions_accept_bounded_reads_across_record_boundaries(
                split in 1usize..=INPUT_WINDOW,
                middle in 1usize..=4096,
                batch in 256usize..=INPUT_WINDOW,
                cap in 1usize..=2 * INPUT_WINDOW,
            ) {
                let (client, server) = connected_pair();
                let mut cipher = Vec::new();
                let mut expected = Vec::new();
                for record in [vec![17; INPUT_WINDOW], vec![19; middle], vec![23; INPUT_WINDOW]] {
                    prop_assert_eq!(write_plaintext(&server, &record).unwrap(), record.len());
                    cipher.extend(take_outgoing(&server).unwrap());
                    expected.extend(record);
                }
                server.conn.lock().unwrap().connection.send_close_notify();
                cipher.extend(take_outgoing(&server).unwrap());
                let (first, rest) = cipher.split_at(split);
                let mut received = Vec::new();
                let mut closed = false;
                for chunk in std::iter::once(first).chain(rest.chunks(batch)) {
                    prop_assert!(!closed);
                    prop_assert_eq!(feed_incoming(&client, chunk).unwrap(), chunk.len());
                    while let Some(bytes) = read_plaintext(&client, cap).unwrap() {
                        if bytes.is_empty() {
                            closed = true;
                            break;
                        }
                        prop_assert!(bytes.len() <= cap);
                        received.extend(bytes);
                    }
                }
                prop_assert!(closed);
                prop_assert_eq!(received, expected);
            }

            #[test]
            fn bounded_writes_roundtrip_arbitrary_bytes(
                data in proptest::collection::vec(any::<u8>(), 0..131_073),
                capacity in 256usize..65_537,
            ) {
                let (client, server) = connected_pair();
                client.conn.lock().unwrap().connection.set_buffer_limit(Some(capacity));
                prop_assert_eq!(transfer(&client, &server, &data), data);
            }

            #[test]
            fn coalesced_ciphertext_roundtrips_with_partial_consumption(
                data in proptest::collection::vec(any::<u8>(), 0..131_073),
                batch in 1usize..131_073,
                read_size in 1usize..8193,
            ) {
                let (client, server) = connected_pair();
                let mut cipher = Vec::new();
                let mut written = 0;
                while written < data.len() {
                    written += write_plaintext(&client, &data[written..]).unwrap();
                    cipher.extend(take_outgoing(&client).unwrap());
                }
                let mut plain = Vec::new();
                for chunk in cipher.chunks(batch) {
                    let mut consumed = 0;
                    while consumed < chunk.len() {
                        let accepted = feed_incoming(&server, &chunk[consumed..]).unwrap();
                        prop_assert!(accepted <= chunk.len() - consumed);
                        consumed += accepted;
                        let before = plain.len();
                        while let Some(bytes) = read_plaintext(&server, read_size).unwrap() {
                            prop_assert!(!bytes.is_empty());
                            plain.extend(bytes);
                        }
                        prop_assert!(accepted > 0 || plain.len() > before);
                    }
                }
                prop_assert_eq!(plain, data);
            }
        }
    }

    #[test]
    fn client_rejects_an_untrusted_certificate() {
        // Without trusting the self-signed cert, the client's handshake fails when it
        // processes the server's certificate (chain verification rejects it).
        let (cert_pem, key_pem) = self_signed();
        let client = new_client("localhost", None).expect("client"); // bundled roots only
        let server = new_server(&cert_pem, &key_pem).expect("server");

        let mut rejected = false;
        for _ in 0..20 {
            let c2s = take_outgoing(&client).unwrap_or_default();
            if !c2s.is_empty() {
                let _ = feed_incoming(&server, &c2s);
            }
            let s2c = take_outgoing(&server).unwrap_or_default();
            if !s2c.is_empty() && feed_incoming(&client, &s2c).is_err() {
                rejected = true;
                break;
            }
            if c2s.is_empty() && s2c.is_empty() {
                break;
            }
        }
        assert!(rejected, "the client rejected the untrusted self-signed certificate");
    }
}
