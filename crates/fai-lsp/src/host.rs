//! File identity, workspace updates and background restoration for the editor.

use std::collections::BTreeMap;
use std::error::Error;

use camino::Utf8PathBuf;
use fai_db::SourceFile;
use fai_diagnostics::Diagnostic;
use fai_driver::{DriverError, PreparedProjectUpdate, ProjectOptions, Session, candidate};
use lsp_server::{Connection, Message, Notification, Request};
use lsp_types::Url;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::documents::StandardDocuments;
use crate::inspect::Query;

#[derive(Deserialize)]
#[serde(tag = "op")]
pub(super) enum Service {
    Notify { method: String, params: Value },
    Register { params: Value },
    Restore { generation: u64, overlays: Vec<(String, String)> },
    Apply { generation: u64 },
    Describe { uri: String },
    Standard { uri: String },
    Manifest { uri: String, text: String },
    Overlay { uri: String, text: String, project: bool },
    Close { uri: String, project: bool },
    Watched { uris: Vec<String>, project: bool },
    Diagnostics { uris: Vec<String> },
    Examples { uri: String },
    Symbols { search: String },
    CompletionDocs { data: Value },
    Inspect { uri: String, query: Query },
}

pub(super) struct Host {
    pub session: Session,
    pub root: Utf8PathBuf,
    pub standard: StandardDocuments,
    options: ProjectOptions,
    restore: crossbeam_channel::Sender<Restored>,
    pub restored: crossbeam_channel::Receiver<Restored>,
    pub pending: Option<Restored>,
}

pub(super) struct Restored {
    pub generation: u64,
    result: Result<PreparedProjectUpdate, DriverError>,
}

fn diagnostic(d: &Diagnostic) -> Value {
    json!({
        "byteStart": d.primary.start().raw(), "byteEnd": d.primary.end().raw(),
        "severity": d.severity.as_str(), "code": d.code.as_str(),
        "message": d.message, "help": d.help,
    })
}

fn local_notice() -> &'static str {
    fai_driver::LOCAL_CONTEXT_NOTICE.trim_end()
}

impl Host {
    pub fn new(root: Utf8PathBuf, options: ProjectOptions) -> Result<Self, Box<dyn Error>> {
        let root = Utf8PathBuf::from_path_buf(std::path::absolute(root)?)
            .map_err(|_| std::io::Error::other("workspace path is not UTF-8"))?;
        let session = if root.join("fai.toml").is_file() {
            Session::open_unresolved(root.clone(), options.clone())?
        } else {
            Session::open_with_options(root.clone(), options.clone())?
        };
        let standard = StandardDocuments::new(session.db())?;
        let (restore, restored) = crossbeam_channel::unbounded();
        Ok(Self { session, root, standard, options, restore, restored, pending: None })
    }

    fn notices(&self) -> Vec<&str> {
        self.session
            .has_local_overrides()
            .then(local_notice)
            .into_iter()
            .chain(self.session.package_notices().iter().map(String::as_str))
            .collect()
    }

    pub fn ready(&self) -> Value {
        json!({"event":"ready", "project":self.root.join("fai.toml").is_file(), "notices":self.notices()})
    }

    fn relative(&self, uri: &str) -> Option<Utf8PathBuf> {
        let uri = Url::parse(uri).ok()?;
        if let Some(file) = self.standard.file(&uri) {
            return Some(file.path(self.session.db()).as_str().into());
        }
        let path = Utf8PathBuf::from_path_buf(uri.to_file_path().ok()?).ok()?;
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

    fn standard_file(&self, uri: &str) -> Option<SourceFile> {
        self.standard.file(&Url::parse(uri).ok()?)
    }

    fn source(&self, uri: &str) -> Option<SourceFile> {
        self.standard_file(uri)
            .or_else(|| self.session.analysis_files(Some(&self.relative(uri)?)).first().copied())
    }

    fn begin(&self, generation: u64, overlays: Vec<(String, String)>) -> Value {
        let dirty: Vec<_> = overlays
            .into_iter()
            .filter_map(|(uri, text)| {
                let path = self.relative(&uri)?;
                (path.extension() == Some("fai")).then(|| fai_driver::DirtyFile {
                    path: path.to_string(),
                    hash: None,
                    content: Some(text),
                })
            })
            .collect();
        let root = self.root.clone();
        let options = self.options.clone();
        let sender = self.restore.clone();
        match std::thread::Builder::new()
            .name("fai-package-restore".into())
            .stack_size(64 * 1024 * 1024)
            .spawn(move || {
                let result = Session::prepare_update(root, &dirty, options);
                let _ = sender.send(Restored { generation, result });
            }) {
            Ok(_) => Value::Bool(true),
            Err(error) => Value::String(error.to_string()),
        }
    }

    fn apply(&mut self, generation: u64) -> Value {
        let Some(pending) = self.pending.take().filter(|p| p.generation == generation) else {
            return json!({"state":"retry"});
        };
        let result = pending.result.and_then(|update| self.session.apply_prepared(update));
        let Err(error) = result else {
            return json!({"state":"ready", "notices":self.notices()});
        };
        let mut files = BTreeMap::<String, Vec<Value>>::new();
        if let DriverError::Project(project) = &error {
            for d in &project.diagnostics {
                if d.code == "FAI0825" {
                    return json!({"state":"retry"});
                }
                let span = &d.primary;
                if !span.file.starts_with('<') {
                    files.entry(span.file.clone()).or_default().push(json!({
                        "byteStart":span.byte_start, "byteEnd":span.byte_end,
                        "code":d.code, "message":d.message,
                        "fallback":{
                            "start":{"line":span.start.line.saturating_sub(1),
                                     "character":span.start.column.saturating_sub(1)},
                            "end":{"line":span.end.line.saturating_sub(1),
                                   "character":span.end.column.saturating_sub(1)}
                        }
                    }));
                }
            }
        }
        let files: Vec<_> = files
            .into_iter()
            .filter_map(|(name, issues)| {
                let path = self.root.join(name);
                let uri = Url::from_file_path(&path).ok()?;
                Some(json!({"uri":uri,"issues":issues,"text":std::fs::read_to_string(path).ok()}))
            })
            .collect();
        json!({"state":"failed", "message":error.to_string(), "files":files})
    }

    fn overlay(&mut self, uri: &str, text: String, project: bool) -> Option<Value> {
        let rel = self.relative(uri)?;
        let files = self.session.analysis_files(Some(&rel));
        let unchanged = files.first().is_some_and(|file| file.text(self.session.db()) == &text);
        if project {
            self.session.set_overlay_text(&rel, text).ok()?;
        } else {
            self.session.set_overlay(&rel, text).ok()?;
        }
        Some(json!({"known":!files.is_empty(), "changed":!unchanged}))
    }

    fn watched(&mut self, uris: &[String], project: bool) -> Value {
        let paths: Vec<_> = uris
            .iter()
            .filter_map(|uri| self.relative(uri))
            .filter(|path| {
                path.extension() == Some("fai")
                    || matches!(
                        path.file_name(),
                        Some("fai.toml" | "fai.local.toml" | "fai.lock" | "fai.local.lock")
                    )
            })
            .collect();
        if paths.is_empty() {
            return Value::Null;
        }
        if project || self.root.join("fai.toml").is_file() {
            self.session.invalidate_disk_paths(&paths);
            return json!({"restore":true});
        }
        let local = self.session.has_local_overrides();
        match self.session.refresh_disk_paths(&paths) {
            Ok(changed) => {
                let notices = (!local && self.session.has_local_overrides()).then(local_notice);
                json!({"changed":changed, "notices":notices.as_slice()})
            }
            Err(error) => {
                tracing::warn!("cannot refresh watched files: {error}");
                Value::Null
            }
        }
    }

    fn diagnostics(&self, uris: &[String]) -> Value {
        let index = candidate::analysis(&self.session);
        let mut results = serde_json::Map::new();
        for uri in uris {
            let Some(file) = self.source(uri) else { continue };
            let source = file.source(self.session.db());
            let rows = match &index {
                Ok(index) => index
                    .diagnostics()
                    .iter()
                    .filter(|d| d.primary.source() == source)
                    .map(diagnostic)
                    .collect(),
                Err(message) => vec![json!({"message":message})],
            };
            results.insert(uri.clone(), Value::Array(rows));
        }
        Value::Object(results)
    }

    pub fn perform(&mut self, conn: &Connection, service: Service) -> Value {
        match service {
            Service::Notify { method, params } => {
                let _ = conn.sender.send(Message::Notification(Notification::new(method, params)));
                Value::Null
            }
            Service::Register { params } => {
                let _ = conn.sender.send(Message::Request(Request::new(
                    "fai/watch-files".to_owned().into(),
                    "client/registerCapability".to_owned(),
                    params,
                )));
                Value::Null
            }
            Service::Restore { generation, overlays } => self.begin(generation, overlays),
            Service::Apply { generation } => self.apply(generation),
            Service::Describe { uri } => {
                let manifest = self.relative(&uri).is_some_and(|path| {
                    matches!(path.file_name(), Some("fai.toml" | "fai.local.toml"))
                });
                json!({"standard":self.standard_file(&uri).is_some(), "manifest":manifest,
                    "project":manifest && self.root.join("fai.toml").is_file()})
            }
            Service::Standard { uri } => {
                json!(self.standard_file(&uri).map(|file| file.text(self.session.db())))
            }
            Service::Manifest { uri, text } => {
                let id = fai_span::SourceId::new(0);
                let local = self
                    .relative(&uri)
                    .is_some_and(|path| path.file_name() == Some("fai.local.toml"));
                let parsed = if local {
                    fai_package::ManifestDocument::parse_local(id, &text)
                } else {
                    fai_package::ManifestDocument::parse(id, &text)
                };
                Value::Array(parsed.err().unwrap_or_default().iter().map(diagnostic).collect())
            }
            Service::Overlay { uri, text, project } => {
                self.overlay(&uri, text, project).unwrap_or_default()
            }
            Service::Close { uri, project } => {
                let Some(path) = self.relative(&uri) else { return Value::Bool(false) };
                if project {
                    self.session.clear_overlay_pending(&path);
                    Value::Bool(false)
                } else {
                    Value::Bool(self.session.clear_overlay(&path).unwrap_or(false))
                }
            }
            Service::Watched { uris, project } => self.watched(&uris, project),
            Service::Diagnostics { uris } => self.diagnostics(&uris),
            Service::Examples { uri } => {
                let Some(file) = self.source(&uri) else { return Value::Null };
                let source = file.source(self.session.db());
                Value::Array(
                    self.session
                        .check(&[file], true)
                        .diagnostics
                        .iter()
                        .filter(|d| {
                            d.primary.source() == source && d.code.as_str().starts_with("FAI6")
                        })
                        .map(diagnostic)
                        .collect(),
                )
            }
            Service::Symbols { search } => self.symbols(&search),
            Service::CompletionDocs { data } => {
                let Some(data) = serde_json::from_value(data).ok() else { return Value::Null };
                json!(
                    candidate::analysis(&self.session)
                        .ok()
                        .and_then(|idx| idx.completion_docs(&data))
                )
            }
            Service::Inspect { uri, query } => {
                let Some(file) = self.source(&uri) else { return Value::Null };
                self.inspect(file, query).unwrap_or_else(|error| json!({"error":error}))
            }
        }
    }
}
