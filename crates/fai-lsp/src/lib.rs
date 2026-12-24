//! Standard I/O and workspace services for the Fai language server. The
//! editor session in the installed compiler owns protocol state, requests,
//! incremental editing, diagnostics and restoration decisions.

use std::error::Error;
use std::io;

use camino::Utf8PathBuf;
use fai_driver::candidate::Tool;
use lsp_server::{Connection, ErrorCode, Message, RequestId, Response};
use serde::Deserialize;
use serde_json::{Value, json};

mod documents;
mod host;
mod inspect;
#[cfg(test)]
mod position;

use host::{Host, Service};

/// Runs the language server over real stdio until the client shuts it down.
#[must_use]
pub fn run_stdio(root: Utf8PathBuf) -> i32 {
    run_stdio_with_local(root, true)
}

/// Runs stdio LSP with explicit selection of personal or shared project context.
#[must_use]
pub fn run_stdio_with_local(root: Utf8PathBuf, use_local: bool) -> i32 {
    run_stdio_with_options(
        root,
        fai_driver::ProjectOptions { no_local: !use_local, ..Default::default() },
    )
}

/// Runs stdio LSP with explicit lock, network, and override policy.
#[must_use]
pub fn run_stdio_with_options(root: Utf8PathBuf, options: fai_driver::ProjectOptions) -> i32 {
    let (connection, io_threads) = Connection::stdio();
    let result = serve_with_options(&connection, root, options);
    drop(connection);
    let _ = io_threads.join();
    match result {
        Ok(()) => 0,
        Err(err) => {
            tracing::error!("fai lsp: {err}");
            1
        }
    }
}

/// Serves LSP over an existing transport using the active installation.
pub fn serve(connection: &Connection, root: Utf8PathBuf) -> Result<(), Box<dyn Error>> {
    serve_with_local(connection, root, true)
}

/// Serves LSP in a selected project context; callers can opt out of personal overrides.
pub fn serve_with_local(
    connection: &Connection,
    root: Utf8PathBuf,
    use_local: bool,
) -> Result<(), Box<dyn Error>> {
    serve_with_options(
        connection,
        root,
        fai_driver::ProjectOptions { no_local: !use_local, ..Default::default() },
    )
}

/// Serves a project with the same dependency policy as the CLI.
pub fn serve_with_options(
    connection: &Connection,
    root: Utf8PathBuf,
    options: fai_driver::ProjectOptions,
) -> Result<(), Box<dyn Error>> {
    let (id, params) = connection.initialize_start()?;
    let mut tool = Tool::start("lsp")?;
    let init: Value = tool.exchange(&json!({
        "params": params, "legend": fai_ide::SEMANTIC_TOKEN_TYPES,
    }))?;
    connection.initialize_finish(id, init)?;
    let mut host = Host::new(root, options)?;
    let start = host.ready();
    turn(&mut tool, &mut host, connection, None, start)?;
    let restored = host.restored.clone();
    loop {
        let (id, event) = crossbeam_channel::select! {
            recv(connection.receiver) -> message => match message {
                Ok(Message::Request(request)) => {
                    if request.params.is_null() && connection.handle_shutdown(&request)? {
                        break;
                    }
                    (Some(request.id), json!({
                        "event": "request", "method": request.method, "params": request.params,
                    }))
                }
                Ok(Message::Notification(note)) => (None, json!({
                    "event": "notification", "method": note.method, "params": note.params,
                })),
                Ok(Message::Response(_)) => continue,
                Err(_) => break,
            },
            recv(restored) -> message => {
                let completed = message?;
                let generation = completed.generation;
                host.pending = Some(completed);
                (None, json!({"event": "restored", "generation": generation}))
            }
        };
        turn(&mut tool, &mut host, connection, id, event)?;
        host.pending = None;
    }
    tool.finish()?;
    Ok(())
}

#[derive(Deserialize)]
enum Step {
    Done,
    Call(Service),
    Answer(Value),
    Reject { code: i32, message: String },
}

// Service calls are synchronous within one turn. Background completions
// return through the outer select loop and cannot interleave those calls.
fn turn(
    tool: &mut Tool,
    host: &mut Host,
    conn: &Connection,
    id: Option<RequestId>,
    mut input: Value,
) -> io::Result<()> {
    loop {
        let step = match tool.exchange::<Step>(&input) {
            Ok(step) => step,
            Err(error) => {
                if let Some(id) = id {
                    respond_error(conn, id, ErrorCode::InternalError as i32, error.to_string());
                }
                return Err(error);
            }
        };
        match (step, &id) {
            (Step::Call(service), _) => input = host.perform(conn, service),
            (Step::Done, None) => return Ok(()),
            (Step::Answer(value), Some(id)) => {
                respond(conn, id.clone(), &value);
                return Ok(());
            }
            (Step::Reject { code, message }, Some(id)) => {
                respond_error(conn, id.clone(), code, message);
                return Ok(());
            }
            _ => return Err(io::Error::other("invalid editor response for this message")),
        }
    }
}

fn respond_error(conn: &Connection, id: RequestId, code: i32, message: String) {
    let _ = conn.sender.send(Message::Response(Response::new_err(id, code, message)));
}

/// Sends a successful response for `id`, or an error if serialization fails.
fn respond<T: serde::Serialize>(conn: &Connection, id: RequestId, result: &T) {
    match serde_json::to_value(result) {
        Ok(value) => {
            let _ = conn.sender.send(Message::Response(Response {
                id,
                result: Some(value),
                error: None,
            }));
        }
        Err(error) => respond_error(
            conn,
            id,
            ErrorCode::InternalError as i32,
            format!("serializing response: {error}"),
        ),
    }
}

#[cfg(test)]
mod response_tests {
    use super::*;

    #[test]
    fn serialization_failure_returns_one_internal_error_response() {
        let (server, client) = Connection::memory();
        let result = std::collections::BTreeMap::from([(vec![1, 2], 3)]);
        respond(&server, 7.into(), &result);
        let Message::Response(response) = client.receiver.try_recv().unwrap() else {
            panic!("response expected");
        };
        assert_eq!(response.id, 7.into());
        assert!(response.result.is_none());
        assert_eq!(response.error.unwrap().code, ErrorCode::InternalError as i32);
        assert!(client.receiver.try_recv().is_err());
    }
}
