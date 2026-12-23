//! A Language Server for Fai, speaking standard LSP (JSON-RPC over stdio).
//!
//! Editors use this; agents use `fai query` instead. It reuses the warm query
//! database via [`fai_driver::Session`] and the [`fai_ide`] engine, so hover,
//! go-to-definition, and formatting share the same answers as `fai query`, and
//! diagnostics share `fai check`'s. Open buffers are overlaid into the database as
//! in-memory edits, so analysis tracks unsaved changes.
//!
//! The protocol surface is intentionally small (LSP v1): `textDocument` sync,
//! `publishDiagnostics`, `hover`, `definition`, and `formatting`.

use std::collections::HashMap;
use std::error::Error;

use camino::Utf8PathBuf;
use fai_db::SourceFile;
use fai_driver::{Session, candidate};
use lsp_server::{Connection, ErrorCode, Message, Notification, Request, RequestId, Response};
use lsp_types::{
    CodeAction as LspCodeAction, CodeActionKind, CodeActionOrCommand, CodeActionParams,
    CodeActionProviderCapability, CodeActionResponse, CompletionItem, CompletionItemKind,
    CompletionOptions, CompletionParams, CompletionResponse, Diagnostic as LspDiagnostic,
    DiagnosticSeverity, DidChangeTextDocumentParams, DidChangeWatchedFilesParams,
    DidCloseTextDocumentParams, DidOpenTextDocumentParams, DidSaveTextDocumentParams,
    DocumentFormattingParams, DocumentOnTypeFormattingOptions, DocumentOnTypeFormattingParams,
    DocumentRangeFormattingParams, DocumentSymbol, DocumentSymbolParams, DocumentSymbolResponse,
    Documentation, GotoDefinitionParams, GotoDefinitionResponse, Hover, HoverContents, HoverParams,
    HoverProviderCapability, InlayHint as LspInlayHint, InlayHintKind, InlayHintLabel,
    InlayHintParams, Location as LspLocation, MarkupContent, MarkupKind, NumberOrString, OneOf,
    ParameterInformation, ParameterLabel, Position, PositionEncodingKind, PrepareRenameResponse,
    PublishDiagnosticsParams, Range, ReferenceParams, RenameOptions, RenameParams, SemanticToken,
    SemanticTokenType, SemanticTokens, SemanticTokensFullOptions, SemanticTokensLegend,
    SemanticTokensOptions, SemanticTokensParams, SemanticTokensResult,
    SemanticTokensServerCapabilities, ServerCapabilities, SignatureHelp as LspSignatureHelp,
    SignatureHelpOptions, SignatureHelpParams, SignatureInformation, SymbolInformation,
    SymbolKind as LspSymbolKind, TextDocumentPositionParams, TextDocumentSyncCapability,
    TextDocumentSyncKind, TextEdit, Url, WorkspaceEdit, WorkspaceSymbolParams,
};

mod documents;
mod position;
use documents::StandardDocuments;
use position::{Encoding, LineMap};

/// Runs the language server over real stdio until the client shuts it down.
/// Returns the process exit code.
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

/// Serves LSP over `connection` until shutdown. Exposed (taking a [`Connection`])
/// so tests can drive an in-memory client/server pair.
///
/// # Errors
/// Returns an error if the initialize handshake or workspace setup fails.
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
    // Split handshake: read the client's capabilities first so the advertised
    // position encoding can match what the client supports.
    let (id, init_params) = connection.initialize_start()?;
    let encoding = negotiate_encoding(&init_params);
    let examples_enabled = examples_enabled(&init_params);
    let capabilities = serde_json::to_value(server_capabilities(encoding))?;
    connection.initialize_finish(id, serde_json::json!({ "capabilities": capabilities }))?;
    let mut server = Server::new(root, encoding, examples_enabled, options)?;
    if server.session.has_local_overrides() {
        connection.sender.send(Message::Notification(Notification::new(
            "window/logMessage".to_owned(),
            serde_json::json!({
                "type": 3, "message": fai_driver::LOCAL_CONTEXT_NOTICE.trim_end()
            }),
        )))?;
    }
    if init_params
        .pointer("/capabilities/workspace/didChangeWatchedFiles/dynamicRegistration")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
    {
        connection.sender.send(Message::Request(Request::new(
            "fai/watch-files".to_owned().into(),
            "client/registerCapability".to_owned(),
            serde_json::json!({"registrations": [{
                "id": "fai/source-files",
                "method": "workspace/didChangeWatchedFiles",
                "registerOptions": {"watchers": [{"globPattern": "**/*.fai", "kind": 7}, {"globPattern": "**/fai.toml", "kind": 7}, {"globPattern": "**/fai.local.toml", "kind": 7}, {"globPattern": "**/fai.lock", "kind": 7}, {"globPattern": "**/fai.local.lock", "kind": 7}]}
            }]}),
        )))?;
    }
    if server.manifest_project {
        server.schedule_restore(connection);
    }
    let restored = server.restored.clone();
    loop {
        let msg = crossbeam_channel::select! {
            recv(connection.receiver) -> message => match message { Ok(message) => message, Err(_) => break },
            recv(restored) -> message => {
                if let Ok(message) = message { server.finish_restore(connection, message); }
                continue;
            }
        };
        match msg {
            Message::Request(req) => {
                if req.method == "shutdown" && !req.params.is_null() {
                    respond_error(
                        connection,
                        req.id,
                        ErrorCode::InvalidParams,
                        "invalid parameters for shutdown: expected null".to_owned(),
                    );
                    continue;
                }
                if connection.handle_shutdown(&req)? {
                    break;
                }
                server.on_request(connection, req);
            }
            Message::Notification(note) => server.on_notification(connection, note),
            Message::Response(_) => {}
        }
    }
    Ok(())
}

/// The encoding's LSP wire kind, for the advertised `position_encoding`.
fn encoding_kind(encoding: Encoding) -> PositionEncodingKind {
    match encoding {
        Encoding::Utf8 => PositionEncodingKind::UTF8,
        Encoding::Utf16 => PositionEncodingKind::UTF16,
    }
}

/// Picks the position encoding: UTF-8 when the client lists it (Fai's native byte
/// offsets, so no re-encoding), else the LSP default of UTF-16.
fn negotiate_encoding(init_params: &serde_json::Value) -> Encoding {
    let offered = init_params
        .get("capabilities")
        .and_then(|c| c.get("general"))
        .and_then(|g| g.get("positionEncodings"))
        .and_then(serde_json::Value::as_array);
    match offered {
        Some(encodings) if encodings.iter().any(|e| e.as_str() == Some("utf-8")) => Encoding::Utf8,
        _ => Encoding::Utf16,
    }
}

/// Whether to evaluate closed `example` contracts on save, read from the
/// client's `initializationOptions.examples` (default `true` when absent).
fn examples_enabled(init_params: &serde_json::Value) -> bool {
    init_params
        .get("initializationOptions")
        .and_then(|o| o.get("examples"))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(true)
}

/// The capabilities Fai's language server advertises (with the negotiated
/// position `encoding`).
fn server_capabilities(encoding: Encoding) -> ServerCapabilities {
    ServerCapabilities {
        position_encoding: Some(encoding_kind(encoding)),
        // Incremental sync: the client sends only the changed ranges.
        text_document_sync: Some(TextDocumentSyncCapability::Kind(
            TextDocumentSyncKind::INCREMENTAL,
        )),
        hover_provider: Some(HoverProviderCapability::Simple(true)),
        definition_provider: Some(OneOf::Left(true)),
        document_formatting_provider: Some(OneOf::Left(true)),
        document_range_formatting_provider: Some(OneOf::Left(true)),
        // Reformat as the user types: a newline reformats the construct just
        // completed, reusing the whole-file formatter scoped to that line.
        document_on_type_formatting_provider: Some(DocumentOnTypeFormattingOptions {
            first_trigger_character: "\n".to_owned(),
            more_trigger_character: None,
        }),
        document_symbol_provider: Some(OneOf::Left(true)),
        workspace_symbol_provider: Some(OneOf::Left(true)),
        references_provider: Some(OneOf::Left(true)),
        rename_provider: Some(OneOf::Right(RenameOptions {
            prepare_provider: Some(true),
            work_done_progress_options: Default::default(),
        })),
        completion_provider: Some(CompletionOptions {
            // `.` triggers member completion; identifier characters trigger
            // automatically without being listed.
            trigger_characters: Some(vec![".".to_owned()]),
            // Items are returned with a kind and rendered type eagerly; the `///`
            // docs and contracts are filled in on `completionItem/resolve`.
            resolve_provider: Some(true),
            ..CompletionOptions::default()
        }),
        signature_help_provider: Some(SignatureHelpOptions {
            // Fai calls are juxtaposition, so a space moves between arguments.
            trigger_characters: Some(vec![" ".to_owned()]),
            ..SignatureHelpOptions::default()
        }),
        code_action_provider: Some(CodeActionProviderCapability::Simple(true)),
        inlay_hint_provider: Some(OneOf::Left(true)),
        semantic_tokens_provider: Some(SemanticTokensServerCapabilities::SemanticTokensOptions(
            SemanticTokensOptions {
                legend: SemanticTokensLegend {
                    token_types: fai_ide::SEMANTIC_TOKEN_TYPES
                        .iter()
                        .map(|&t| SemanticTokenType::new(t))
                        .collect(),
                    token_modifiers: vec![],
                },
                full: Some(SemanticTokensFullOptions::Bool(true)),
                ..SemanticTokensOptions::default()
            },
        )),
        ..ServerCapabilities::default()
    }
}

/// The document index for the active compiler.
enum Index<'a> {
    Workspace(candidate::Analysis<'a>),
    #[cfg(feature = "rust-reference")]
    Reference,
}

/// The server's mutable state: the warm session plus the open buffers.
struct Server {
    session: Session,
    root: Utf8PathBuf,
    standard_documents: StandardDocuments,
    /// Open documents' current text, by URI.
    open: HashMap<Url, String>,
    /// The negotiated position encoding for all conversions.
    encoding: Encoding,
    /// Whether to evaluate closed `example` contracts on save
    /// (`initializationOptions.examples`, default on).
    examples_enabled: bool,
    /// Each open file's example failures (`FAI6001`) from its last save. Held
    /// here until an effective input change invalidates their dependency revision.
    saved_examples: HashMap<Url, Vec<fai_diagnostics::Diagnostic>>,
    manifest_project: bool,
    project_options: fai_driver::ProjectOptions,
    restore_sender: crossbeam_channel::Sender<RestoreResult>,
    restored: crossbeam_channel::Receiver<RestoreResult>,
    restore_generation: u64,
    restoring: bool,
    project_errors: Vec<Url>,
}

struct RestoreResult {
    generation: u64,
    result: Result<fai_driver::PreparedProjectUpdate, fai_driver::DriverError>,
}

impl Server {
    fn new(
        root: Utf8PathBuf,
        encoding: Encoding,
        examples_enabled: bool,
        options: fai_driver::ProjectOptions,
    ) -> Result<Self, Box<dyn Error>> {
        let root = Utf8PathBuf::from_path_buf(std::path::absolute(root)?)
            .map_err(|_| std::io::Error::other("workspace path is not UTF-8"))?;
        let manifest_project = root.join("fai.toml").is_file();
        let session = if manifest_project {
            Session::open_unresolved(root.clone(), options.clone())?
        } else {
            Session::open_with_options(root.clone(), options.clone())?
        };
        let standard_documents = StandardDocuments::new(session.db())?;
        let (restore_sender, restored) = crossbeam_channel::unbounded();
        Ok(Self {
            session,
            root,
            standard_documents,
            open: HashMap::new(),
            encoding,
            examples_enabled,
            saved_examples: HashMap::new(),
            manifest_project,
            project_options: options,
            restore_sender,
            restored,
            restore_generation: 0,
            restoring: false,
            project_errors: Vec::new(),
        })
    }

    /// A line map over `text` under the negotiated position encoding.
    fn line_map<'t>(&self, text: &'t str) -> LineMap<'t> {
        LineMap::with_encoding(text, self.encoding)
    }

    fn schedule_restore(&mut self, conn: &Connection) {
        self.restore_generation += 1;
        if !self.restoring {
            self.start_restore(conn);
        }
    }

    fn start_restore(&mut self, conn: &Connection) {
        self.restoring = true;
        let generation = self.restore_generation;
        let dirty: Vec<_> = self
            .open
            .iter()
            .filter_map(|(uri, text)| {
                let path = self.relative(uri)?;
                (path.extension() == Some("fai")).then(|| fai_driver::DirtyFile {
                    path: path.to_string(),
                    hash: None,
                    content: Some(text.clone()),
                })
            })
            .collect();
        let root = self.root.clone();
        let options = self.project_options.clone();
        let sender = self.restore_sender.clone();
        self.project_status(conn, "restoring");
        self.log_project(conn, 3, "restoring package dependencies");
        let spawned = std::thread::Builder::new()
            .name("fai-package-restore".into())
            .stack_size(64 * 1024 * 1024)
            .spawn(move || {
                let result = Session::prepare_update(root, &dirty, options);
                let _ = sender.send(RestoreResult { generation, result });
            });
        if let Err(error) = spawned {
            self.restoring = false;
            self.log_project(conn, 1, &format!("cannot start dependency restoration: {error}"));
            self.project_status(conn, "failed");
        }
    }

    fn finish_restore(&mut self, conn: &Connection, restored: RestoreResult) {
        self.restoring = false;
        if restored.generation != self.restore_generation {
            self.start_restore(conn);
            return;
        }
        let result = restored.result.and_then(|update| self.session.apply_prepared(update));
        match result {
            Ok(()) => {
                for uri in self.project_errors.drain(..).collect::<Vec<_>>() {
                    self.publish(conn, &uri, Vec::new());
                }
                self.saved_examples.clear();
                if self.session.has_local_overrides() {
                    self.log_project(conn, 3, fai_driver::LOCAL_CONTEXT_NOTICE.trim_end());
                }
                for notice in self.session.package_notices() {
                    self.log_project(conn, 3, notice);
                }
                self.project_status(conn, "ready");
                self.publish_all_open(conn);
            }
            Err(fai_driver::DriverError::Project(error))
                if error.diagnostics.iter().any(|diagnostic| diagnostic.code == "FAI0825") =>
            {
                self.schedule_restore(conn)
            }
            Err(error) => {
                self.log_project(conn, 1, &error.to_string());
                if let fai_driver::DriverError::Project(error) = error {
                    let mut diagnostics: std::collections::BTreeMap<String, Vec<LspDiagnostic>> =
                        std::collections::BTreeMap::new();
                    for diagnostic in error.diagnostics {
                        if diagnostic.primary.file.starts_with('<') {
                            continue;
                        }
                        let path = self.root.join(&diagnostic.primary.file);
                        let text = Url::from_file_path(&path)
                            .ok()
                            .and_then(|uri| self.open.get(&uri).cloned())
                            .or_else(|| std::fs::read_to_string(&path).ok());
                        let range = text
                            .as_ref()
                            .map(|text| {
                                let lines = self.line_map(text);
                                Range {
                                    start: lines.position(diagnostic.primary.byte_start as usize),
                                    end: lines.position(diagnostic.primary.byte_end as usize),
                                }
                            })
                            .unwrap_or(Range {
                                start: Position {
                                    line: diagnostic.primary.start.line.saturating_sub(1),
                                    character: diagnostic.primary.start.column.saturating_sub(1),
                                },
                                end: Position {
                                    line: diagnostic.primary.end.line.saturating_sub(1),
                                    character: diagnostic.primary.end.column.saturating_sub(1),
                                },
                            });
                        diagnostics.entry(diagnostic.primary.file.clone()).or_default().push(
                            LspDiagnostic {
                                range,
                                severity: Some(DiagnosticSeverity::ERROR),
                                code: Some(lsp_types::NumberOrString::String(diagnostic.code)),
                                source: Some("fai".into()),
                                message: diagnostic.message,
                                ..Default::default()
                            },
                        );
                    }
                    for (path, diagnostics) in diagnostics {
                        if let Ok(uri) = Url::from_file_path(self.root.join(path)) {
                            self.publish(conn, &uri, diagnostics);
                            self.project_errors.push(uri);
                        }
                    }
                }
                self.project_status(conn, "failed");
            }
        }
    }

    fn project_status(&self, conn: &Connection, state: &str) {
        let _ = conn.sender.send(Message::Notification(Notification::new("$/fai/projectStatus".into(), serde_json::json!({"schemaVersion": 1, "state": state, "generation": self.restore_generation}))));
    }

    fn log_project(&self, conn: &Connection, level: u32, message: &str) {
        let _ = conn.sender.send(Message::Notification(Notification::new(
            "window/logMessage".into(),
            serde_json::json!({"type": level, "message": message}),
        )));
    }

    fn manifest_document(&self, uri: &Url) -> bool {
        self.relative(uri)
            .is_some_and(|path| matches!(path.file_name(), Some("fai.toml" | "fai.local.toml")))
    }

    fn publish_manifest(&self, conn: &Connection, uri: &Url) {
        let Some(text) = self.open.get(uri) else {
            return;
        };
        let local =
            self.relative(uri).is_some_and(|path| path.file_name() == Some("fai.local.toml"));
        let parsed = if local {
            fai_package::ManifestDocument::parse_local(fai_span::SourceId::new(0), text)
        } else {
            fai_package::ManifestDocument::parse(fai_span::SourceId::new(0), text)
        };
        let lines = self.line_map(text);
        self.publish(
            conn,
            uri,
            parsed
                .err()
                .unwrap_or_default()
                .iter()
                .map(|diagnostic| to_lsp_diagnostic(diagnostic, &lines))
                .collect(),
        );
    }

    // --- notifications ----------------------------------------------------

    fn on_notification(&mut self, conn: &Connection, note: Notification) {
        match note.method.as_str() {
            "textDocument/didOpen" => {
                if let Ok(p) = note.extract::<DidOpenTextDocumentParams>("textDocument/didOpen") {
                    if self.standard_documents.file(&p.text_document.uri).is_some() {
                        self.publish(conn, &p.text_document.uri, vec![]);
                        return;
                    }
                    self.open.insert(p.text_document.uri.clone(), p.text_document.text);
                    self.refresh(conn, &p.text_document.uri);
                }
            }
            "textDocument/didChange" => {
                if let Ok(p) = note.extract::<DidChangeTextDocumentParams>("textDocument/didChange")
                {
                    let uri = p.text_document.uri;
                    if self.standard_documents.file(&uri).is_some() {
                        return;
                    }
                    self.apply_changes(&uri, p.content_changes);
                    self.refresh(conn, &uri);
                }
            }
            "textDocument/didSave" => {
                if let Ok(p) = note.extract::<DidSaveTextDocumentParams>("textDocument/didSave") {
                    if self.standard_documents.file(&p.text_document.uri).is_some() {
                        return;
                    }
                    // The buffer is already authoritative; just re-run diagnostics
                    // (also picking up the included text when the client sends it).
                    if let Some(text) = p.text {
                        self.open.insert(p.text_document.uri.clone(), text);
                    }
                    if self.manifest_document(&p.text_document.uri) {
                        self.publish_manifest(conn, &p.text_document.uri);
                        self.manifest_project = self.root.join("fai.toml").is_file();
                        self.schedule_restore(conn);
                        return;
                    }
                    self.refresh_saved(conn, &p.text_document.uri);
                }
            }
            "textDocument/didClose" => {
                if let Ok(p) = note.extract::<DidCloseTextDocumentParams>("textDocument/didClose") {
                    let uri = &p.text_document.uri;
                    if self.standard_documents.file(uri).is_some() {
                        return;
                    }
                    self.open.remove(uri);
                    self.saved_examples.remove(uri);
                    if self.manifest_project {
                        if let Some(path) = self.relative(uri) {
                            self.session.clear_overlay_pending(&path);
                        }
                        self.publish(conn, uri, vec![]);
                        self.schedule_restore(conn);
                        return;
                    }
                    // On close the buffer is no longer authoritative — ownership
                    // returns to the filesystem — so drop the in-memory overlay and
                    // restore the database to the on-disk content. Otherwise a file
                    // closed without saving would leave its unsaved edits in the
                    // warm session for any module that references it.
                    if self.revert_to_disk(uri) {
                        self.saved_examples.clear();
                    }
                    // Clear the closed file's diagnostics, then refresh the rest:
                    // reverting may have changed what other open files see.
                    self.publish(conn, uri, vec![]);
                    self.publish_all_open(conn);
                }
            }
            "workspace/didChangeWatchedFiles" => {
                if let Ok(params) =
                    note.extract::<DidChangeWatchedFilesParams>("workspace/didChangeWatchedFiles")
                {
                    let paths: Vec<_> = params
                        .changes
                        .iter()
                        .filter_map(|event| self.relative(&event.uri))
                        .filter(|path| {
                            path.extension() == Some("fai")
                                || matches!(
                                    path.file_name(),
                                    Some(
                                        "fai.toml"
                                            | "fai.local.toml"
                                            | "fai.lock"
                                            | "fai.local.lock"
                                    )
                                )
                        })
                        .collect();
                    if paths.is_empty() {
                        return;
                    }
                    self.manifest_project |= self.root.join("fai.toml").is_file();
                    if self.manifest_project {
                        self.session.invalidate_disk_paths(&paths);
                        self.schedule_restore(conn);
                        return;
                    }
                    let was_local = self.session.has_local_overrides();
                    match self.session.refresh_disk_paths(&paths) {
                        Ok(true) => {
                            if !was_local && self.session.has_local_overrides() {
                                let _ = conn.sender.send(Message::Notification(Notification::new("window/logMessage".to_owned(), serde_json::json!({
                                    "type": 3, "message": fai_driver::LOCAL_CONTEXT_NOTICE.trim_end()
                                }))));
                            }
                            // Saved examples may depend on any changed module.
                            self.saved_examples.clear();
                            self.publish_all_open(conn);
                        }
                        Ok(false) => {}
                        Err(error) => tracing::warn!("cannot refresh watched files: {error}"),
                    }
                }
            }
            _ => {}
        }
    }

    // --- requests ---------------------------------------------------------

    fn on_request(&mut self, conn: &Connection, req: Request) {
        match req.method.as_str() {
            "textDocument/hover" => dispatch(conn, req, |params| self.hover(&params)),
            "textDocument/definition" => {
                dispatch(conn, req, |params| self.definition(&params));
            }
            "textDocument/formatting" => {
                dispatch(conn, req, |params| self.formatting(&params));
            }
            "textDocument/rangeFormatting" => {
                dispatch(conn, req, |params| self.range_formatting(&params));
            }
            "textDocument/onTypeFormatting" => {
                dispatch(conn, req, |params| self.on_type_formatting(&params));
            }
            "textDocument/documentSymbol" => {
                dispatch(conn, req, |params| self.document_symbols(&params));
            }
            "workspace/symbol" => {
                dispatch(conn, req, |params| self.workspace_symbols(&params));
            }
            "textDocument/references" => {
                dispatch(conn, req, |params| self.references(&params));
            }
            "textDocument/prepareRename" => {
                dispatch(conn, req, |params| self.prepare_rename(&params));
            }
            "textDocument/rename" => {
                dispatch_fallible(conn, req, |params| self.rename(&params));
            }
            "textDocument/completion" => {
                dispatch(conn, req, |params| self.completion(&params));
            }
            "completionItem/resolve" => {
                dispatch(conn, req, |item| self.resolve_completion(item));
            }
            "textDocument/signatureHelp" => {
                dispatch(conn, req, |params| self.signature_help(&params));
            }
            "textDocument/codeAction" => {
                dispatch(conn, req, |params| self.code_actions(&params));
            }
            "textDocument/inlayHint" => {
                dispatch(conn, req, |params| self.inlay_hints(&params));
            }
            "textDocument/semanticTokens/full" => {
                dispatch(conn, req, |params| self.semantic_tokens(&params));
            }
            _ => respond_error(
                conn,
                req.id,
                ErrorCode::MethodNotFound,
                format!("unsupported method: {}", req.method),
            ),
        }
    }

    fn index(&self) -> Result<Index<'_>, String> {
        #[cfg(feature = "rust-reference")]
        if !candidate::active() {
            return Ok(Index::Reference);
        }
        candidate::analysis(&self.session).map(Index::Workspace)
    }

    fn index_at(&self, file: SourceFile) -> Result<Index<'_>, String> {
        #[cfg(feature = "rust-reference")]
        if !candidate::active() {
            return Ok(Index::Reference);
        }
        candidate::document(&self.session, file).map(Index::Workspace)
    }

    fn format_buffer(&self, file: SourceFile) -> fai_driver::FmtResult {
        self.session.format(&[file])
    }

    fn hover(&self, params: &HoverParams) -> Option<Hover> {
        let pos = &params.text_document_position_params;
        let (file, offset) = self.locate(&pos.text_document.uri, pos.position)?;
        let result = match self.index_at(file).ok()? {
            Index::Workspace(index) => index.hover(file, offset)?,
            #[cfg(feature = "rust-reference")]
            Index::Reference => {
                fai_ide::hover_at(self.session.db(), file, offset, &self.session.resolver())
            }
        };
        let ty = result.ty?;
        // The type, labelled with the referenced name when there is one, …
        let signature = match &result.name {
            Some(name) => format!("{name} : {}", ty.display),
            None => ty.display.clone(),
        };
        let mut value = format!("```fai\n{signature}\n```");
        // … then the definition's doc prose, …
        if let Some(doc) = &result.doc {
            value.push_str("\n\n");
            value.push_str(&doc.markdown);
        }
        // … then its attached contracts as a fenced block.
        if !result.contracts.is_empty() {
            value.push_str("\n\n```fai\n");
            for contract in &result.contracts {
                value.push_str(contract.source.trim_end());
                value.push('\n');
            }
            value.push_str("```");
        }
        let range = result.span.and_then(|span| self.span_range(&pos.text_document.uri, &span));
        Some(Hover {
            contents: HoverContents::Markup(MarkupContent { kind: MarkupKind::Markdown, value }),
            range,
        })
    }

    fn definition(&self, params: &GotoDefinitionParams) -> Option<GotoDefinitionResponse> {
        let pos = &params.text_document_position_params;
        let (file, offset) = self.locate(&pos.text_document.uri, pos.position)?;
        let result = match self.index_at(file).ok()? {
            Index::Workspace(index) => index.definition(file, offset)?,
            #[cfg(feature = "rust-reference")]
            Index::Reference => {
                fai_ide::definition_at(self.session.db(), file, offset, &self.session.resolver())
            }
        };
        let locations: Vec<LspLocation> =
            result.definitions.iter().filter_map(|d| self.to_lsp_location(&d.span)).collect();
        (!locations.is_empty()).then_some(GotoDefinitionResponse::Array(locations))
    }

    fn formatting(&self, params: &DocumentFormattingParams) -> Option<Vec<TextEdit>> {
        let uri = &params.text_document.uri;
        let rel = self.relative(uri)?;
        let text = self.open.get(uri)?;
        let files = self.session.analysis_files(Some(&rel));
        let file = files.first()?;
        if self.session.is_read_only(*file) {
            return None;
        }
        // The open buffer is already overlaid into the database, so the warm
        // formatter sees the unsaved text.
        let result = self.format_buffer(*file);
        let formatted = result.files.first()?.formatted.clone();
        let lines = self.line_map(text);
        let range = Range { start: Position { line: 0, character: 0 }, end: lines.end() };
        Some(vec![TextEdit { range, new_text: formatted }])
    }

    fn range_formatting(&self, params: &DocumentRangeFormattingParams) -> Option<Vec<TextEdit>> {
        self.formatting_edits_in_range(&params.text_document.uri, params.range)
    }

    fn on_type_formatting(&self, params: &DocumentOnTypeFormattingParams) -> Option<Vec<TextEdit>> {
        let pos = &params.text_document_position;
        // On a newline trigger the editor's cursor sits on the new line, so the
        // construct just completed is the line above it. Scope formatting to that
        // line and the current one, leaving the rest of the document untouched.
        let line = pos.position.line;
        let window = Range {
            start: Position { line: line.saturating_sub(1), character: 0 },
            end: Position { line: line + 1, character: 0 },
        };
        self.formatting_edits_in_range(&pos.text_document.uri, window)
    }

    /// The whole-file formatter's edits restricted to `range`'s lines (shared by
    /// range and on-type formatting). The formatter is whole-file; restricting its
    /// edits to the requested lines means "format selection" only touches the
    /// selection and an on-type trigger only touches the line being edited.
    /// `None` when the file does not parse, so a mid-edit buffer is left as-is.
    fn formatting_edits_in_range(&self, uri: &Url, range: Range) -> Option<Vec<TextEdit>> {
        let rel = self.relative(uri)?;
        let original = self.open.get(uri)?;
        let file = *self.session.analysis_files(Some(&rel)).first()?;
        if self.session.is_read_only(file) {
            return None;
        }
        let result = self.format_buffer(file);
        let formatted = &result.files.first()?.formatted;
        Some(range_formatting_edits(original, formatted, range))
    }

    fn document_symbols(&self, params: &DocumentSymbolParams) -> Option<DocumentSymbolResponse> {
        let uri = &params.text_document.uri;
        let rel = self.relative(uri)?;
        let file = *self.session.analysis_files(Some(&rel)).first()?;
        let result = match self.index().ok()? {
            Index::Workspace(index) => index.outline(file),
            #[cfg(feature = "rust-reference")]
            Index::Reference => {
                fai_ide::document_symbols(self.session.db(), file, &self.session.resolver())
            }
        };
        let symbols: Vec<DocumentSymbol> =
            result.outline.iter().filter_map(|n| self.to_document_symbol(n)).collect();
        Some(DocumentSymbolResponse::Nested(symbols))
    }

    fn workspace_symbols(&self, params: &WorkspaceSymbolParams) -> Option<Vec<SymbolInformation>> {
        let result = match self.index().ok()? {
            Index::Workspace(index) => index.symbols(None, &params.query, None),
            #[cfg(feature = "rust-reference")]
            Index::Reference => fai_ide::workspace_symbols(
                self.session.db(),
                &self.session.user_files(),
                &params.query,
                &self.session.resolver(),
                fai_ide::ListOpts::default(),
            ),
        };
        Some(result.symbols.iter().filter_map(|s| self.to_symbol_information(s)).collect())
    }

    fn references(&self, params: &ReferenceParams) -> Option<Vec<LspLocation>> {
        let pos = &params.text_document_position;
        let (file, offset) = self.locate(&pos.text_document.uri, pos.position)?;
        let locations = match self.index_at(file).ok()? {
            Index::Workspace(index) => {
                index.references(file, offset, params.context.include_declaration)
            }
            #[cfg(feature = "rust-reference")]
            Index::Reference => fai_ide::references_at(
                self.session.db(),
                &self.session.analysis_files(None),
                file,
                offset,
                &self.session.resolver(),
                params.context.include_declaration,
            ),
        };
        Some(locations.iter().filter_map(|l| self.to_lsp_location(&l.span)).collect())
    }

    fn prepare_rename(&self, params: &TextDocumentPositionParams) -> Option<PrepareRenameResponse> {
        let (file, offset) = self.locate(&params.text_document.uri, params.position)?;
        let target = match self.index_at(file).ok()? {
            Index::Workspace(index) => index.prepare_rename(file, offset),
            #[cfg(feature = "rust-reference")]
            Index::Reference => fai_ide::prepare_rename_at(
                self.session.db(),
                file,
                offset,
                &self.session.resolver(),
            ),
        }?;
        if self
            .session
            .db()
            .source_file(target.span.source)
            .is_some_and(|file| self.session.is_read_only(file))
        {
            return None;
        }
        let range = self.range_in_file(&target.span)?;
        Some(PrepareRenameResponse::RangeWithPlaceholder { range, placeholder: target.name })
    }

    fn rename(&self, params: &RenameParams) -> Result<WorkspaceEdit, String> {
        let pos = &params.text_document_position;
        let (file, offset) = self
            .locate(&pos.text_document.uri, pos.position)
            .ok_or_else(|| "no renameable symbol at this position".to_owned())?;
        let locations = match self.index_at(file)? {
            Index::Workspace(index) => index.rename(file, offset, &params.new_name),
            #[cfg(feature = "rust-reference")]
            Index::Reference => fai_ide::checked_rename_at(
                self.session.db(),
                &self.session.analysis_files(None),
                file,
                offset,
                &params.new_name,
                &self.session.resolver(),
            ),
        }
        .map_err(|error| error.to_string())?;
        // Group the per-occurrence replacements by file into a workspace edit.
        let mut changes: HashMap<Url, Vec<TextEdit>> = HashMap::new();
        for loc in locations {
            if self
                .session
                .db()
                .source_file(loc.span.source)
                .is_some_and(|file| self.session.is_read_only(file))
            {
                return Err(
                    "immutable dependency sources require a local override before renaming".into(),
                );
            }
            let uri = self
                .uri_for_span(&loc.span)
                .ok_or_else(|| "cannot locate a rename occurrence".to_owned())?;
            let range = self
                .range_in_file(&loc.span)
                .ok_or_else(|| "cannot locate a rename occurrence".to_owned())?;
            changes
                .entry(uri)
                .or_default()
                .push(TextEdit { range, new_text: params.new_name.clone() });
        }
        Ok(WorkspaceEdit { changes: Some(changes), ..WorkspaceEdit::default() })
    }

    fn completion(&self, params: &CompletionParams) -> Option<CompletionResponse> {
        let pos = &params.text_document_position;
        let (file, offset) = self.locate(&pos.text_document.uri, pos.position)?;
        let result = match self.index_at(file).ok()? {
            Index::Workspace(index) => index.completions(file, offset)?,
            #[cfg(feature = "rust-reference")]
            Index::Reference => fai_ide::completions_at(self.session.db(), file, offset),
        };
        let items: Vec<CompletionItem> = result
            .items
            .into_iter()
            .map(|i| CompletionItem {
                label: i.label,
                kind: Some(lsp_completion_kind(i.kind)),
                detail: i.detail,
                // The symbol identity for a later `completionItem/resolve`; absent
                // for items without an addressable definition (fields, locals).
                data: i.data.and_then(|d| serde_json::to_value(d).ok()),
                ..CompletionItem::default()
            })
            .collect();
        Some(CompletionResponse::Array(items))
    }

    /// Fills a chosen completion item's documentation lazily: the definition's
    /// `///` doc prose and attached contracts, prefixed with its type signature
    /// (mirroring hover). Items without a `data` identity are returned unchanged.
    fn resolve_completion(&self, mut item: CompletionItem) -> CompletionItem {
        let Some(raw) = item.data.clone() else { return item };
        let Ok(data) = serde_json::from_value::<fai_ide::CompletionData>(raw) else { return item };
        let resolved = match self.index() {
            Ok(Index::Workspace(index)) => match index.completion_docs(&data) {
                Some(result) => result,
                None => return item,
            },
            #[cfg(feature = "rust-reference")]
            Ok(Index::Reference) => fai_ide::completion_docs(
                self.session.db(),
                data.file,
                &data.name,
                &self.session.resolver(),
            ),
            Err(_) => return item,
        };
        // The type signature, then the doc prose, then the contracts — the same
        // composition as hover, except the type comes from the item's own detail
        // (its general scheme) since completion has no use-site instantiation.
        let mut value = String::new();
        if let Some(detail) = &item.detail {
            value.push_str(&format!("```fai\n{} : {detail}\n```", item.label));
        }
        if let Some(doc) = &resolved.doc {
            if !value.is_empty() {
                value.push_str("\n\n");
            }
            value.push_str(&doc.markdown);
        }
        if !resolved.contracts.is_empty() {
            if !value.is_empty() {
                value.push_str("\n\n");
            }
            value.push_str("```fai\n");
            for contract in &resolved.contracts {
                value.push_str(contract.source.trim_end());
                value.push('\n');
            }
            value.push_str("```");
        }
        if !value.is_empty() {
            item.documentation = Some(Documentation::MarkupContent(MarkupContent {
                kind: MarkupKind::Markdown,
                value,
            }));
        }
        item
    }

    fn signature_help(&self, params: &SignatureHelpParams) -> Option<LspSignatureHelp> {
        let pos = &params.text_document_position_params;
        let (file, offset) = self.locate(&pos.text_document.uri, pos.position)?;
        let help = match self.index_at(file).ok()? {
            Index::Workspace(index) => index.signature_help(file, offset),
            #[cfg(feature = "rust-reference")]
            Index::Reference => fai_ide::signature_help_at(self.session.db(), file, offset),
        }?;
        let parameters = help
            .parameters
            .iter()
            .map(|p| ParameterInformation {
                label: ParameterLabel::LabelOffsets([p.start, p.end]),
                documentation: None,
            })
            .collect();
        let info = SignatureInformation {
            label: help.label,
            documentation: None,
            parameters: Some(parameters),
            active_parameter: Some(help.active_parameter),
        };
        Some(LspSignatureHelp {
            signatures: vec![info],
            active_signature: Some(0),
            active_parameter: Some(help.active_parameter),
        })
    }

    fn code_actions(&self, params: &CodeActionParams) -> Option<CodeActionResponse> {
        let uri = &params.text_document.uri;
        let rel = self.relative(uri)?;
        let file = *self.session.analysis_files(Some(&rel)).first()?;
        let text = self.open.get(uri)?;
        let lines = self.line_map(text);
        let start = lines.offset(params.range.start) as u32;
        let end = lines.offset(params.range.end) as u32;
        let actions = match self.index_at(file).ok()? {
            Index::Workspace(index) => index.code_actions(file, start, end),
            #[cfg(feature = "rust-reference")]
            Index::Reference => fai_ide::code_actions_at(
                self.session.db(),
                &self.session.user_files(),
                file,
                start,
                end,
                &self.session.resolver(),
            ),
        };
        let response: CodeActionResponse = actions
            .into_iter()
            .map(|action| {
                // Group the action's edits into a workspace edit keyed by file URI.
                let mut changes: HashMap<Url, Vec<TextEdit>> = HashMap::new();
                for edit in action.edits {
                    if let Some(euri) = self.uri_for_span(&edit.span)
                        && let Some(range) = self.range_in_file(&edit.span)
                    {
                        changes
                            .entry(euri)
                            .or_default()
                            .push(TextEdit { range, new_text: edit.new_text });
                    }
                }
                CodeActionOrCommand::CodeAction(LspCodeAction {
                    title: action.title,
                    kind: Some(CodeActionKind::QUICKFIX),
                    edit: Some(WorkspaceEdit {
                        changes: Some(changes),
                        ..WorkspaceEdit::default()
                    }),
                    ..LspCodeAction::default()
                })
            })
            .collect();
        Some(response)
    }

    fn inlay_hints(&self, params: &InlayHintParams) -> Option<Vec<LspInlayHint>> {
        let uri = &params.text_document.uri;
        let rel = self.relative(uri)?;
        let file = *self.session.analysis_files(Some(&rel)).first()?;
        let text = self.open.get(uri)?;
        let lines = self.line_map(text);
        let start = lines.offset(params.range.start) as u32;
        let end = lines.offset(params.range.end) as u32;
        let hints = match self.index_at(file).ok()? {
            Index::Workspace(index) => index.inlay_hints(file, start, end),
            #[cfg(feature = "rust-reference")]
            Index::Reference => fai_ide::inlay_hints(self.session.db(), file, start, end),
        };
        Some(
            hints
                .into_iter()
                .map(|h| LspInlayHint {
                    position: lines.position(h.offset as usize),
                    label: InlayHintLabel::String(h.label),
                    kind: Some(InlayHintKind::TYPE),
                    text_edits: None,
                    tooltip: None,
                    padding_left: Some(true),
                    padding_right: None,
                    data: None,
                })
                .collect(),
        )
    }

    fn semantic_tokens(&self, params: &SemanticTokensParams) -> Option<SemanticTokensResult> {
        let uri = &params.text_document.uri;
        let rel = self.relative(uri)?;
        let file = *self.session.analysis_files(Some(&rel)).first()?;
        let text = self.open.get(uri)?;
        let lines = self.line_map(text);
        let tokens = match self.index_at(file).ok()? {
            Index::Workspace(index) => index.tokens(file),
            #[cfg(feature = "rust-reference")]
            Index::Reference => fai_ide::semantic_tokens(self.session.db(), file),
        };
        let data = encode_semantic_tokens(text, &lines, &tokens);
        Some(SemanticTokensResult::Tokens(SemanticTokens { result_id: None, data }))
    }

    // --- helpers ----------------------------------------------------------

    /// Converts an IDE outline node into an LSP [`DocumentSymbol`] (recursively
    /// nesting children under nested modules).
    #[allow(deprecated)] // the `deprecated` field is required by the struct literal.
    fn to_document_symbol(&self, node: &fai_ide::OutlineNode) -> Option<DocumentSymbol> {
        let range = self.range_in_file(&node.symbol.span)?;
        let children: Vec<DocumentSymbol> =
            node.children.iter().filter_map(|c| self.to_document_symbol(c)).collect();
        Some(DocumentSymbol {
            // The hierarchy conveys nesting, so a nested member shows its bare
            // name (`deep`), not its module-qualified one (`Inner.deep`).
            name: node.symbol.name.rsplit('.').next().unwrap_or(&node.symbol.name).to_owned(),
            detail: node.symbol.signature.clone(),
            kind: lsp_symbol_kind(node.symbol.kind),
            tags: None,
            deprecated: None,
            range,
            // No separate name span is tracked, so the selection range is the
            // whole declaration; it is trivially contained by `range`.
            selection_range: range,
            children: (!children.is_empty()).then_some(children),
        })
    }

    /// Converts an IDE symbol reference into an LSP [`SymbolInformation`].
    #[allow(deprecated)] // the `deprecated` field is required by the struct literal.
    fn to_symbol_information(
        &self,
        symbol: &fai_ide::repr::SymbolRef,
    ) -> Option<SymbolInformation> {
        Some(SymbolInformation {
            name: symbol.name.clone(),
            kind: lsp_symbol_kind(symbol.kind),
            tags: None,
            deprecated: None,
            location: self.to_lsp_location(&symbol.span)?,
            container_name: Some(symbol.module.clone()),
        })
    }

    /// Converts an IDE span into a range, reading the span's own file (the open
    /// buffer when present, else the database copy).
    fn range_in_file(&self, span: &fai_ide::repr::SpanJson) -> Option<Range> {
        let file = self.session.db().source_file(span.source)?;
        let lines = self.line_map(file.text(self.session.db()));
        Some(Range {
            start: lines.position(span.byte_start as usize),
            end: lines.position(span.byte_end as usize),
        })
    }

    /// Applies a document's content changes (incremental ranges, or a full-text
    /// replacement when a change carries no range) to its open buffer, in order.
    fn apply_changes(
        &mut self,
        uri: &Url,
        changes: Vec<lsp_types::TextDocumentContentChangeEvent>,
    ) {
        let mut text = self.open.get(uri).cloned().unwrap_or_default();
        for change in changes {
            match change.range {
                Some(range) => {
                    let lines = self.line_map(&text);
                    let start = lines.offset(range.start);
                    let end = lines.offset(range.end).max(start);
                    text.replace_range(start..end, &change.text);
                }
                None => text = change.text,
            }
        }
        self.open.insert(uri.clone(), text);
    }

    /// Overlays a document's current text into the session, then republishes
    /// diagnostics for every open document — a cross-module edit can invalidate
    /// another open file, so all of them are refreshed.
    fn refresh(&mut self, conn: &Connection, uri: &Url) {
        if self.manifest_document(uri) {
            self.publish_manifest(conn, uri);
            return;
        }
        let known = self
            .relative(uri)
            .is_some_and(|path| !self.session.analysis_files(Some(&path)).is_empty());
        if !self.sync_open_document(uri) {
            return;
        }
        if self.manifest_project && !known {
            self.schedule_restore(conn);
            return;
        }
        self.publish_all_open(conn);
    }

    fn sync_open_document(&mut self, uri: &Url) -> bool {
        let Some(rel) = self.relative(uri) else { return false };
        let Some(text) = self.open.get(uri).cloned() else { return false };
        let unchanged = self
            .session
            .analysis_files(Some(&rel))
            .first()
            .is_some_and(|file| file.text(self.session.db()) == &text);
        let updated = if self.manifest_project {
            self.session.set_overlay_text(&rel, text).map(|_| ())
        } else {
            self.session.set_overlay(&rel, text)
        };
        if updated.is_err() {
            return false;
        }
        if !unchanged {
            // A saved contract can depend on any open module. Invalidate the
            // detached results, while keeping expensive execution save-driven.
            self.saved_examples.clear();
        }
        true
    }

    /// Like [`refresh`](Self::refresh), but additionally re-evaluates the saved
    /// file's closed `example` contracts and caches their failures. Used on save,
    /// so a wrong example surfaces in the editor without running `fai test` — and
    /// without re-running on every keystroke.
    fn refresh_saved(&mut self, conn: &Connection, uri: &Url) {
        if !self.sync_open_document(uri) {
            return;
        }
        self.refresh_saved_examples(uri);
        self.publish_all_open(conn);
    }

    /// Re-evaluates `uri`'s closed `example` contracts (in an isolated worker) and
    /// caches the located failures, replacing any prior set. A type error, a
    /// disabled `examples` option, or no example yields an empty (removed) set.
    fn refresh_saved_examples(&mut self, uri: &Url) {
        if !self.examples_enabled {
            return;
        }
        let failures = match self.relative(uri) {
            Some(rel) => match self.session.analysis_files(Some(&rel)).first() {
                #[cfg(feature = "rust-reference")]
                Some(&file) if !candidate::active() => {
                    fai_driver::check_examples(self.session.db(), &[file])
                }
                Some(&file) => self
                    .session
                    .check(&[file], true)
                    .diagnostics
                    .into_iter()
                    .filter(|d| {
                        d.primary.source() == file.source(self.session.db())
                            && d.code.as_str().starts_with("FAI6")
                    })
                    .collect(),
                None => Vec::new(),
            },
            None => Vec::new(),
        };
        if failures.is_empty() {
            self.saved_examples.remove(uri);
        } else {
            self.saved_examples.insert(uri.clone(), failures);
        }
    }

    /// Recomputes and publishes diagnostics for every open document: each file's
    /// front-end diagnostics, plus its cached example failures from the last save.
    fn publish_all_open(&self, conn: &Connection) {
        if self.restoring {
            return;
        }
        let index = self.index();
        for (uri, text) in &self.open {
            if self.manifest_document(uri) {
                self.publish_manifest(conn, uri);
                continue;
            }
            let diagnostics = match self.relative(uri) {
                Some(rel) => match self.session.analysis_files(Some(&rel)).first() {
                    Some(&file) => {
                        #[cfg(feature = "rust-reference")]
                        let result;
                        let diagnostics = match &index {
                            Ok(Index::Workspace(index)) => index.diagnostics(),
                            #[cfg(feature = "rust-reference")]
                            Ok(Index::Reference) => {
                                result = self.session.check(&[file], false);
                                &result.diagnostics
                            }
                            Err(problem) => {
                                self.publish(
                                    conn,
                                    uri,
                                    vec![LspDiagnostic {
                                        message: problem.clone(),
                                        severity: Some(DiagnosticSeverity::ERROR),
                                        source: Some("fai".into()),
                                        ..LspDiagnostic::default()
                                    }],
                                );
                                continue;
                            }
                        };
                        let lines = self.line_map(text);
                        let mut diags: Vec<LspDiagnostic> = diagnostics
                            .iter()
                            .filter(|diagnostic| {
                                diagnostic.primary.source() == file.source(self.session.db())
                            })
                            .map(|d| to_lsp_diagnostic(d, &lines))
                            .collect();
                        if let Some(examples) = self.saved_examples.get(uri) {
                            diags.extend(examples.iter().map(|d| to_lsp_diagnostic(d, &lines)));
                        }
                        diags
                    }
                    None => vec![],
                },
                None => vec![],
            };
            self.publish(conn, uri, diagnostics);
        }
    }

    /// Restores a closed document's database entry to the on-disk file, dropping
    /// any unsaved overlay. A document with no disk copy is deactivated.
    fn revert_to_disk(&mut self, uri: &Url) -> bool {
        let Some(rel) = self.relative(uri) else {
            return false;
        };
        self.session.clear_overlay(&rel).unwrap_or(false)
    }

    fn publish(&self, conn: &Connection, uri: &Url, diagnostics: Vec<LspDiagnostic>) {
        let params = PublishDiagnosticsParams { uri: uri.clone(), diagnostics, version: None };
        let note = Notification::new("textDocument/publishDiagnostics".to_owned(), params);
        let _ = conn.sender.send(Message::Notification(note));
    }

    /// The workspace-relative path for a document URI (the form the database and
    /// the IDE engine key on).
    fn relative(&self, uri: &Url) -> Option<Utf8PathBuf> {
        if let Some(file) = self.standard_documents.file(uri) {
            return Some(file.path(self.session.db()).as_str().into());
        }
        let path = uri.to_file_path().ok()?;
        let path = Utf8PathBuf::from_path_buf(path).ok()?;
        if let Ok(relative) = path.strip_prefix(&self.root) {
            return Some(relative.to_owned());
        }
        let path = path.canonicalize_utf8().unwrap_or(path);
        if let Ok(relative) = path.strip_prefix(self.session.root()) {
            return Some(relative.to_owned());
        }
        if self.session.is_project_metadata(&path) {
            return Some(path);
        }
        (!self.session.analysis_files(Some(&path)).is_empty()).then_some(path)
    }

    /// Resolves a document by source identity, so an embedded display path and
    /// a same-named workspace file cannot be mistaken for one another.
    fn uri_for_span(&self, span: &fai_ide::repr::SpanJson) -> Option<Url> {
        let db = self.session.db();
        let file = db.source_file(span.source)?;
        if file.is_std(db) {
            return self.standard_documents.uri(file.path(db)).cloned();
        }
        Url::from_file_path(self.root.join(file.path(db)).as_std_path()).ok()
    }

    /// Resolves an LSP position in a document to the database file and the byte
    /// offset the IDE engine's position queries accept.
    fn locate(&self, uri: &Url, position: Position) -> Option<(SourceFile, u32)> {
        if let Some(file) = self.standard_documents.file(uri) {
            return Some((
                file,
                self.line_map(file.text(self.session.db())).offset(position) as u32,
            ));
        }
        let rel = self.relative(uri)?;
        let text = self.open.get(uri)?;
        let file = *self.session.analysis_files(Some(&rel)).first()?;
        let offset = self.line_map(text).offset(position) as u32;
        Some((file, offset))
    }

    /// Converts an IDE span (byte offsets) into a range within an open document.
    fn span_range(&self, uri: &Url, span: &fai_ide::repr::SpanJson) -> Option<Range> {
        let text = match self.standard_documents.file(uri) {
            Some(file) => file.text(self.session.db()),
            None => self.open.get(uri)?,
        };
        let lines = self.line_map(text);
        Some(Range {
            start: lines.position(span.byte_start as usize),
            end: lines.position(span.byte_end as usize),
        })
    }

    /// Converts an IDE span (workspace-relative path + byte offsets) to an LSP
    /// location.
    fn to_lsp_location(&self, span: &fai_ide::repr::SpanJson) -> Option<LspLocation> {
        let uri = self.uri_for_span(span)?;
        let file = self.session.db().source_file(span.source)?;
        let lines = self.line_map(file.text(self.session.db()));
        let range = Range {
            start: lines.position(span.byte_start as usize),
            end: lines.position(span.byte_end as usize),
        };
        Some(LspLocation { uri, range })
    }
}

/// Decodes a known request and sends exactly one result or parameter error.
fn dispatch<P: serde::de::DeserializeOwned, R: serde::Serialize>(
    conn: &Connection,
    req: Request,
    handler: impl FnOnce(P) -> R,
) {
    dispatch_fallible(conn, req, |params| Ok(handler(params)));
}

/// Also reports semantic parameter errors produced by a request handler.
fn dispatch_fallible<P: serde::de::DeserializeOwned, R: serde::Serialize>(
    conn: &Connection,
    req: Request,
    handler: impl FnOnce(P) -> Result<R, String>,
) {
    match serde_json::from_value(req.params) {
        Ok(params) => match handler(params) {
            Ok(result) => respond(conn, req.id, &result),
            Err(message) => respond_error(conn, req.id, ErrorCode::InvalidParams, message),
        },
        Err(error) => respond_error(
            conn,
            req.id,
            ErrorCode::InvalidParams,
            format!("invalid parameters for {}: {error}", req.method),
        ),
    }
}

fn respond_error(conn: &Connection, id: RequestId, code: ErrorCode, message: String) {
    let _ = conn.sender.send(Message::Response(Response::new_err(id, code as i32, message)));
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
            ErrorCode::InternalError,
            format!("serializing response: {error}"),
        ),
    }
}

/// Maps a Fai diagnostic to its LSP form, using `lines` (the file's text) to
/// turn byte offsets into ranges.
fn to_lsp_diagnostic(d: &fai_diagnostics::Diagnostic, lines: &LineMap) -> LspDiagnostic {
    let range = Range {
        start: lines.position(d.primary.start().raw() as usize),
        end: lines.position(d.primary.end().raw() as usize),
    };
    let message = match &d.help {
        Some(help) => format!("{}\n{help}", d.message),
        None => d.message.clone(),
    };
    LspDiagnostic {
        range,
        severity: Some(severity(d.severity)),
        code: Some(NumberOrString::String(d.code.as_str().to_owned())),
        source: Some("fai".to_owned()),
        message,
        ..LspDiagnostic::default()
    }
}

fn severity(severity: fai_diagnostics::Severity) -> DiagnosticSeverity {
    match severity {
        fai_diagnostics::Severity::Error => DiagnosticSeverity::ERROR,
        fai_diagnostics::Severity::Warning => DiagnosticSeverity::WARNING,
        fai_diagnostics::Severity::Info => DiagnosticSeverity::INFORMATION,
    }
}

/// Maps an IDE symbol kind to its LSP counterpart.
fn lsp_symbol_kind(kind: fai_ide::repr::SymbolKind) -> LspSymbolKind {
    match kind {
        fai_ide::repr::SymbolKind::Function => LspSymbolKind::FUNCTION,
        fai_ide::repr::SymbolKind::Value => LspSymbolKind::VARIABLE,
        fai_ide::repr::SymbolKind::Module => LspSymbolKind::MODULE,
    }
}

/// The whole-file formatter's edits restricted to `range`'s lines: the original
/// and formatted texts are line-diffed, and each changed hunk whose original
/// lines overlap the requested span becomes a `TextEdit` replacing those whole
/// lines. So "format selection" only rewrites the selection.
fn range_formatting_edits(original: &str, formatted: &str, range: Range) -> Vec<TextEdit> {
    use similar::{DiffTag, TextDiff};

    if original == formatted {
        return Vec::new();
    }
    // A selection ending at column 0 does not include that trailing line.
    let lo = range.start.line;
    let hi = if range.end.character == 0 && range.end.line > range.start.line {
        range.end.line.saturating_sub(1)
    } else {
        range.end.line
    };
    let overlaps = |o1: u32, o2: u32| {
        if o1 == o2 { o1 >= lo && o1 <= hi + 1 } else { o1 <= hi && o2 > lo }
    };

    let diff = TextDiff::from_lines(original, formatted);
    let new_lines = diff.new_slices();
    let mut edits = Vec::new();
    for op in diff.ops() {
        let (tag, old, new) = op.as_tag_tuple();
        if tag == DiffTag::Equal {
            continue;
        }
        let (o1, o2) = (old.start as u32, old.end as u32);
        if !overlaps(o1, o2) {
            continue;
        }
        edits.push(TextEdit {
            range: Range {
                start: Position { line: o1, character: 0 },
                end: Position { line: o2, character: 0 },
            },
            new_text: new_lines[new.start..new.end].concat(),
        });
    }
    edits
}

/// Delta-encodes engine semantic tokens into the LSP wire form (UTF-16 columns),
/// splitting any token that crosses a line so each emitted token is single-line.
fn encode_semantic_tokens(
    text: &str,
    lines: &LineMap,
    tokens: &[fai_ide::SemToken],
) -> Vec<SemanticToken> {
    let mut out = Vec::new();
    let (mut prev_line, mut prev_char) = (0u32, 0u32);
    for token in tokens {
        let token_type = token.kind.index();
        for (line, character, length) in
            line_pieces(text, lines, token.offset as usize, token.length as usize)
        {
            if length == 0 {
                continue;
            }
            let delta_line = line - prev_line;
            let delta_start = if delta_line == 0 { character - prev_char } else { character };
            out.push(SemanticToken {
                delta_line,
                delta_start,
                length,
                token_type,
                token_modifiers_bitset: 0,
            });
            (prev_line, prev_char) = (line, character);
        }
    }
    out
}

/// Splits the byte range `[offset, offset+length)` into single-line
/// `(line, utf16 start column, utf16 length)` pieces, excluding line terminators.
fn line_pieces(text: &str, lines: &LineMap, offset: usize, length: usize) -> Vec<(u32, u32, u32)> {
    let end = (offset + length).min(text.len());
    let mut pieces = Vec::new();
    let mut cur = offset;
    while cur < end {
        let start_pos = lines.position(cur);
        let next_line_start = lines.line_start(start_pos.line as usize + 1);
        let mut content_end = next_line_start.min(end);
        // Drop a trailing CR/LF so the token covers only the line's content.
        while content_end > cur && matches!(text.as_bytes()[content_end - 1], b'\n' | b'\r') {
            content_end -= 1;
        }
        let end_pos = lines.position(content_end);
        pieces.push((start_pos.line, start_pos.character, end_pos.character - start_pos.character));
        cur = next_line_start.max(cur + 1);
    }
    pieces
}

/// Maps an IDE completion kind to its LSP counterpart.
fn lsp_completion_kind(kind: fai_ide::CompletionKind) -> CompletionItemKind {
    match kind {
        fai_ide::CompletionKind::Function => CompletionItemKind::FUNCTION,
        fai_ide::CompletionKind::Value => CompletionItemKind::VARIABLE,
        fai_ide::CompletionKind::Constructor => CompletionItemKind::CONSTRUCTOR,
        fai_ide::CompletionKind::Field => CompletionItemKind::FIELD,
        fai_ide::CompletionKind::Module => CompletionItemKind::MODULE,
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
