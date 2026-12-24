//! A private workspace process and its file-based snapshot protocol. The
//! producer sees a coherent set of source bytes from the session, including
//! unsaved buffers. Sending an unchanged file requires no disk access.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use fai_db::{Db, SourceFile, SourceOrigin, SourceRole};
use fai_span::{SourceId, SourceMap};
use serde_json::Value;

use super::installation::Installation;
use crate::{NativeDeps, Session};

#[derive(Clone)]
pub(crate) struct Connection(Option<Arc<Mutex<Option<Worker>>>>);

impl Connection {
    pub(crate) fn open() -> Self {
        Self(super::current().map(|_| Arc::default()))
    }

    fn worker(&self) -> Result<&Mutex<Option<Worker>>, String> {
        self.0.as_deref().ok_or_else(|| "no compiler workspace".into())
    }
}

/// Reap a session's idle native process before the daemon exits. Busy
/// operations remain owned by their supervisor until they complete.
pub fn close_idle(session: &Session) {
    if let Ok(slot) = session.candidate.worker()
        && let Ok(mut held) = slot.try_lock()
    {
        held.take();
    }
}

pub(crate) struct Request<'a> {
    pub kind: &'static str,
    pub selection: &'a [SourceFile],
    pub entry: Option<SourceFile>,
    pub args: &'a [String],
    pub native: Option<&'a NativeDeps>,
    pub events: bool,
}

impl<'a> Request<'a> {
    pub fn new(kind: &'static str, selection: &'a [SourceFile]) -> Self {
        Self { kind, selection, entry: None, args: &[], native: None, events: false }
    }
}

pub(super) struct Response {
    pub data: Value,
    pub sources: BTreeMap<String, SourceFile>,
    pub product: Option<Vec<u8>>,
}

struct Input<'a> {
    key: String,
    label: String,
    prefix: String,
    file: SourceFile,
    text: &'a str,
    selected: bool,
    package: String,
    role: String,
    dependencies: BTreeMap<String, String>,
}

fn key(value: &str) -> String {
    blake3::hash(value.as_bytes()).to_hex().to_string()
}

fn package_key(db: &dyn Db, id: fai_db::PackageId) -> Result<String, String> {
    fai_db::package_environment(db, id)
        .map(|package| key(package.key(db)))
        .ok_or_else(|| "missing source package".into())
}

fn input(db: &dyn Db, file: SourceFile, selected: bool) -> Result<Input<'_>, String> {
    let mut dependencies = BTreeMap::new();
    let (package, role) = match file.origin(db) {
        SourceOrigin::User => (String::new(), String::new()),
        SourceOrigin::StandardLibrary => {
            return Err("user selection contains a standard input".into());
        }
        SourceOrigin::Package(id) => {
            let package = fai_db::package_environment(db, id).ok_or("missing package metadata")?;
            for (alias, &other) in package.dependencies(db) {
                dependencies.insert(alias.clone(), package_key(db, other)?);
            }
            let role = match file.role(db) {
                SourceRole::Library => "L".into(),
                SourceRole::Executable(name) => format!("E{}", key(name)),
                SourceRole::Test => {
                    for (alias, &other) in package.development(db) {
                        dependencies.entry(alias.clone()).or_insert(package_key(db, other)?);
                    }
                    "T".into()
                }
            };
            (key(package.key(db)), role)
        }
    };
    let key = key(&format!("{package}\0{role}\0{}", file.path(db)));
    Ok(Input {
        key,
        file,
        text: file.text(db),
        selected,
        package,
        role,
        dependencies,
        label: file.path(db).replace(std::path::MAIN_SEPARATOR, "/"),
        prefix: crate::host::module_prefix(db, file),
    })
}

fn sources<'a>(session: &'a Session, request: &Request<'_>) -> Result<Vec<Input<'a>>, String> {
    let db = session.db();
    let files = if session.is_package_project() {
        let mut selected = request.selection.to_vec();
        // Sibling sources in a selected test or executable scope are visible to
        // that scope, without giving production modules development dependencies.
        for file in session.user_files() {
            if !matches!(file.role(db), SourceRole::Library)
                && request
                    .selection
                    .iter()
                    .any(|f| f.origin(db) == file.origin(db) && f.role(db) == file.role(db))
                && !selected.contains(&file)
            {
                selected.push(file);
            }
        }
        session.validation_files(&selected)
    } else {
        session.user_files()
    };
    files.into_iter().map(|file| input(db, file, request.selection.contains(&file))).collect()
}

// Standard sources are already present in the verified SDK. The host keeps
// their display locations for any diagnostic emitted by the compiler.
fn standard_inputs(db: &dyn Db) -> impl Iterator<Item = (String, SourceFile)> {
    db.all_source_files().into_iter().filter_map(|file| {
        if !file.is_std(db) {
            return None;
        }
        let name = camino::Utf8Path::new(file.path(db)).file_stem()?;
        Some((format!("\0standard:{name}"), file))
    })
}

#[cfg(test)]
pub(super) fn fingerprint(
    session: &Session,
    request: &Request<'_>,
) -> Result<blake3::Hash, String> {
    let mut digest = blake3::Hasher::new();
    for source in sources(session, request)? {
        digest.update(source.key.as_bytes());
        digest.update(&source.file.source(session.db()).raw().to_le_bytes());
        digest.update(blake3::hash(source.text.as_bytes()).as_bytes());
        digest.update(&[u8::from(source.selected)]);
        for (alias, provider) in source.dependencies {
            digest.update(&[1]);
            digest.update(alias.as_bytes());
            digest.update(&[0]);
            digest.update(provider.as_bytes());
        }
        digest.update(&[0]);
    }
    Ok(digest.finalize())
}

fn field(frame: &mut Vec<u8>, value: &str) -> Result<(), String> {
    if value.contains('\0') {
        return Err("embedded NUL in workspace metadata".into());
    }
    frame.extend_from_slice(value.as_bytes());
    frame.push(0);
    Ok(())
}

fn native_args(request: &Request<'_>, frame: &mut Vec<u8>) -> Result<(), String> {
    let Some(native) = request.native else { return Ok(()) };
    if request.kind == "build" {
        let mut flags = Vec::new();
        for object in &native.objects {
            flags.push(object.to_str().ok_or("non-UTF-8 object path")?.to_owned());
        }
        if cfg!(target_env = "msvc") {
            flags.extend(native.lib_dirs.iter().map(|dir| format!("/LIBPATH:{}", dir.display())));
            flags.extend(native.libs.iter().map(|lib| format!("{lib}.lib")));
        } else {
            flags.extend(crate::host::native_lib_flags(native));
        }
        for flag in flags {
            field(frame, "flag")?;
            field(frame, &flag)?;
        }
    } else {
        for path in native.dynamic_library_paths() {
            field(frame, "library")?;
            field(frame, &path)?;
        }
    }
    Ok(())
}

struct Worker {
    process: Child,
    stdin: ChildStdin,
    responses: mpsc::Receiver<io::Result<Vec<u8>>>,
    _dir: tempfile::TempDir,
    work: PathBuf,
    retained: BTreeMap<String, blake3::Hash>,
    inspection: Option<blake3::Hash>,
    objects: BTreeSet<PathBuf>,
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

pub(super) const RESPONSE_LIMIT: u64 = 128 << 20;

type Progress<'a> = &'a mut dyn FnMut(Value) -> Result<(), String>;

pub(super) fn pump(stream: impl Read, results: mpsc::SyncSender<io::Result<Vec<u8>>>, limit: u64) {
    let mut reader = BufReader::new(stream);
    loop {
        let mut line = Vec::new();
        match reader.by_ref().take(limit + 1).read_until(b'\n', &mut line) {
            Ok(0) => break,
            Ok(n) if n as u64 > limit => {
                let _ = results.send(Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("compiler response exceeds {limit} bytes"),
                )));
                break;
            }
            Ok(_) if !line.ends_with(b"\n") => {
                let _ = results.send(Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "compiler stopped during a response",
                )));
                break;
            }
            Err(error) => {
                let _ = results.send(Err(error));
                break;
            }
            Ok(_) if results.send(Ok(line)).is_err() => break,
            Ok(_) => {}
        }
    }
}

fn progress_event(data: &mut Value) -> io::Result<Option<Value>> {
    if data.get("progress").is_none() {
        return Ok(None);
    }
    if data.as_object().is_none_or(|fields| fields.len() != 2) || data["schemaVersion"] != 1 {
        return Err(io::Error::other("invalid compiler event envelope"));
    }
    Ok(Some(data["progress"].take()))
}

impl Worker {
    fn spawn(kit: &Installation, session: &Session) -> io::Result<Self> {
        let dir = tempfile::Builder::new().prefix("fai-workspace-").tempdir()?;
        let work = dir.path().join("work");
        let cache = crate::storage::cache_dir()
            .unwrap_or_else(|| dir.path().to_owned())
            .join("candidate")
            .join(&kit.identity);
        let mut process = Command::new(&kit.compiler)
            .current_dir(session.root())
            .args(["program", "--target", &kit.target, "workspace", "default"])
            .arg(&kit.adapter)
            .arg(&kit.identity)
            .arg(cache)
            .arg(&work)
            .arg(crate::host::host_linker())
            .arg(&kit.sdk)
            .args(&kit.flags)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let stdin = process.stdin.take().expect("piped compiler input");
        let stdout = process.stdout.take().expect("piped compiler output");
        let (sender, responses) = mpsc::sync_channel(1);
        let mut worker = Self {
            process,
            stdin,
            responses,
            _dir: dir,
            work,
            retained: BTreeMap::new(),
            inspection: None,
            objects: BTreeSet::new(),
        };
        std::thread::Builder::new()
            .name("fai-compiler-output".into())
            .spawn(move || pump(stdout, sender, RESPONSE_LIMIT))?;
        // The worker creates the directory as part of its session. A harmless
        // round trip also distinguishes failed SDK loading from a live server.
        let ready = worker.exchange("cancel", Duration::from_secs(60), None)?;
        if ready["ok"] != true || ready["cancelled"] != false {
            return Err(io::Error::other("compiler did not initialize the workspace"));
        }
        Ok(worker)
    }

    fn exchange(
        &mut self,
        command: &str,
        timeout: Duration,
        mut progress: Option<Progress<'_>>,
    ) -> io::Result<Value> {
        let started = Instant::now();
        writeln!(self.stdin, "{command}")?;
        self.stdin.flush()?;
        loop {
            let remaining = timeout
                .checked_sub(started.elapsed())
                .ok_or_else(|| io::Error::other("compiler deadline expired"))?;
            let line = self
                .responses
                .recv_timeout(remaining)
                .map_err(|error| io::Error::other(format!("compiler session: {error}")))??;
            let mut data: Value = serde_json::from_slice(&line)?;
            if data["schemaVersion"] != 1 {
                return Err(io::Error::other("incompatible compiler reply"));
            }
            if let Some(error) = data.get("error").and_then(Value::as_str) {
                return Err(io::Error::other(error.to_owned()));
            }
            if let Some(event) = progress_event(&mut data)? {
                let callback = progress
                    .as_mut()
                    .ok_or_else(|| io::Error::other("unexpected compiler event"))?;
                callback(event).map_err(io::Error::other)?;
                continue;
            }
            if !data["ok"].is_boolean() {
                return Err(io::Error::other("missing compiler status"));
            }
            return Ok(data);
        }
    }

    fn output(&self, value: &Value) -> Result<PathBuf, String> {
        let path = PathBuf::from(value.as_str().ok_or("missing compiler output path")?);
        if !path.starts_with(&self.work)
            || path.components().any(|part| part == std::path::Component::ParentDir)
            || !path.symlink_metadata().is_ok_and(|m| m.is_file())
        {
            return Err("invalid compiler output path".into());
        }
        Ok(path)
    }

    fn collect(&mut self, data: &Value) -> Result<Option<Vec<u8>>, String> {
        if let Some(files) =
            data.get("objects").and_then(Value::as_array).filter(|row| !row.is_empty())
        {
            let mut live = BTreeSet::new();
            for record in files {
                let path = self.output(&record["file"])?;
                if record["memory"] == false {
                    let _ = fs::remove_file(path.with_file_name("batch.json"));
                }
                live.insert(path);
            }
            for previous in self.objects.difference(&live) {
                let _ = fs::remove_file(previous);
                if let Some(parent) = previous.parent() {
                    let _ = fs::remove_dir(parent);
                    if let Some(request) = parent.parent() {
                        let _ = fs::remove_dir(request);
                    }
                }
            }
            self.objects = live;
        }
        let product = data.get("program").or_else(|| data.get("image"));
        if let Some(value) = product.filter(|v| !v.is_null()) {
            let path = self.output(value)?;
            let bytes = fs::read(&path).map_err(|e| e.to_string())?;
            fs::remove_file(&path).map_err(|e| e.to_string())?;
            if let Some(directory) = path.parent().filter(|p| *p != self.work) {
                let _ = fs::remove_file(directory.join("link.rsp"));
                let _ = fs::remove_dir(directory);
            }
            return Ok(Some(bytes));
        }
        Ok(None)
    }

    fn stage(&mut self, request: &Request<'_>, inputs: Vec<Input<'_>>) -> Result<Staged, String> {
        let inspection = inspection_id(request, &inputs);
        let repeat = inspection.is_some() && self.inspection.take() == inspection;
        let mut command =
            if repeat { format!("navigate\t{}", request.args[0]) } else { "request".to_owned() };
        let mut frame = Vec::new();
        field(&mut frame, "fai-workspace-1")?;
        field(&mut frame, request.kind)?;
        let entry = match request.entry {
            Some(file) => inputs
                .iter()
                .find(|input| input.file == file)
                .ok_or("entry missing from source graph")?
                .key
                .as_str(),
            None => "",
        };
        field(&mut frame, entry)?;
        let mut sources = BTreeMap::new();
        let mut retained = BTreeMap::new();
        let mut staged = Vec::new();
        for input in inputs {
            let hash = blake3::hash(input.text.as_bytes());
            let changed = self.retained.get(&input.key) != Some(&hash);
            if changed {
                let path = self.work.join(format!("{}.fai", input.key));
                fs::write(&path, input.text).map_err(|error| error.to_string())?;
                staged.push(path);
            }
            if repeat {
                if changed {
                    command.push('\t');
                    command.push_str(&input.key);
                }
                retained.insert(input.key.clone(), hash);
                sources.insert(input.key, input.file);
                continue;
            }
            for value in [
                "source",
                &input.key,
                if changed { "read" } else { "keep" },
                &input.package,
                &input.role,
                if input.selected { "selected" } else { "dependency" },
            ] {
                field(&mut frame, value)?;
            }
            for (alias, target) in input.dependencies {
                for value in ["use", &input.key, &alias, &target] {
                    field(&mut frame, value)?;
                }
            }
            field(&mut frame, "name")?;
            field(&mut frame, &input.key)?;
            field(&mut frame, &input.label)?;
            field(&mut frame, &input.prefix)?;
            retained.insert(input.key.clone(), hash);
            sources.insert(input.key, input.file);
        }
        if !repeat {
            native_args(request, &mut frame)?;
            if request.events {
                field(&mut frame, "events")?;
            }
            for arg in request.args {
                field(&mut frame, "argument")?;
                field(&mut frame, arg)?;
            }
            frame.extend_from_slice(b"end");
            fs::write(self.work.join("request"), frame).map_err(|error| error.to_string())?;
        }
        let seconds = if request.kind == "tests" { 5400 } else { 900 };
        Ok(Staged {
            command,
            inspection,
            sources,
            retained,
            files: staged,
            timeout: Duration::from_secs(seconds),
        })
    }

    fn perform(&mut self, job: Staged, progress: Option<Progress<'_>>) -> Result<Response, String> {
        let data = self.exchange(&job.command, job.timeout, progress).map_err(|e| e.to_string())?;
        for file in job.files {
            fs::remove_file(file).map_err(|e| e.to_string())?;
        }
        let product = self.collect(&data)?;
        self.retained = job.retained;
        self.inspection = job.inspection;
        Ok(Response { data, sources: job.sources, product })
    }
}

struct Staged {
    command: String,
    inspection: Option<blake3::Hash>,
    sources: BTreeMap<String, SourceFile>,
    retained: BTreeMap<String, blake3::Hash>,
    files: Vec<PathBuf>,
    timeout: Duration,
}

// The registry includes each stable key (package, role and path), source id,
// display label, selection, read-only state and origin. Import bindings can
// change independently of those fields. File contents use the separate
// retained-byte checks and are staged even when the registry is unchanged.
fn inspection_id(job: &Request<'_>, inputs: &[Input<'_>]) -> Option<blake3::Hash> {
    let [operation, registry] = job.args else { return None };
    if job.kind != "inspect"
        || operation.contains(['\0', '\r', '\n', '\t'])
        || operation.len().saturating_add(inputs.len().saturating_mul(65)) > 256 * 1024
    {
        return None;
    }
    let mut key = blake3::Hasher::new();
    key.update(blake3::hash(registry.as_bytes()).as_bytes());
    for input in inputs {
        if !input.dependencies.is_empty() {
            key.update(input.key.as_bytes());
            key.update(&(input.dependencies.len() as u64).to_le_bytes());
            for (alias, target) in &input.dependencies {
                key.update(&(alias.len() as u64).to_le_bytes());
                key.update(alias.as_bytes());
                key.update(target.as_bytes());
            }
        }
    }
    Some(key.finalize())
}

/// A test invocation detached before executing any user code. An edit can
/// immediately acquire another process while this one runs its workers.
pub(crate) struct Detached {
    connection: Connection,
    worker: Worker,
    job: Staged,
}

pub(crate) struct Locations {
    pub map: SourceMap,
    pub keys: BTreeMap<String, SourceId>,
}

pub(crate) fn detach(
    session: &Session,
    request: Request<'_>,
) -> Result<(Detached, Locations), String> {
    let kit = super::current().ok_or("no active Fai compiler")?;
    let connection = session.candidate.clone();
    let inputs = sources(session, &request)?;
    let mut map = SourceMap::new();
    let mut keys = BTreeMap::new();
    for input in &inputs {
        let path = input.file.path(session.db()).to_owned();
        let id = map.add(path.into(), input.text.to_owned());
        keys.insert(input.key.clone(), id);
    }
    for (key, file) in standard_inputs(session.db()) {
        let id = map.add(file.path(session.db()).clone().into(), file.text(session.db()).clone());
        keys.insert(key, id);
    }
    let held =
        connection.worker()?.lock().map_err(|_| "compiler workspace was interrupted")?.take();
    let mut worker = match held {
        Some(worker) => worker,
        None => Worker::spawn(kit, session).map_err(|e| e.to_string())?,
    };
    let job = worker.stage(&request, inputs)?;
    Ok((Detached { connection, worker, job }, Locations { map, keys }))
}

impl Detached {
    pub fn execute(mut self, progress: Progress<'_>) -> Result<Value, String> {
        let result = self.worker.perform(self.job, Some(progress))?;
        if let Ok(channel) = self.connection.worker()
            && let Ok(mut slot) = channel.lock()
            && slot.is_none()
        {
            *slot = Some(self.worker);
        }
        Ok(result.data)
    }
}

pub(super) fn request(session: &Session, request: Request<'_>) -> Result<Response, String> {
    // Snapshot collection can be cancelled. Finish it before locking the process.
    let inputs = sources(session, &request)?;
    send_request(session, request, inputs)
}

// A completed command owns its resolved source coordinates. Formatting
// those facts cannot access a later revision or execute user code. Reuse an
// idle workspace image when available, keeping concurrent reads independent.
pub(crate) fn display(
    session: &Session,
    facts: &impl serde::Serialize,
) -> io::Result<crate::Rendered> {
    if let Ok(channel) = session.candidate.worker()
        && let Ok(mut slot) = channel.try_lock()
        && let Some(worker) = slot.as_mut()
    {
        let command = format!("display\t{}", serde_json::to_string(facts)?);
        let result = worker.exchange(&command, Duration::from_secs(60), None);
        if result.is_err() {
            *slot = None;
        }
        let mut reply = result?;
        return Ok(serde_json::from_value(reply["display"].take())?);
    }
    super::Tool::once("display", facts)
}

/// Attach client-local source ids and display paths to the compiler's stable
/// input keys. This registry is specific to the same snapshot as the bytes.
pub(super) fn inspect(
    session: &Session,
    operation: &impl serde::Serialize,
) -> Result<Response, String> {
    let files = session.user_files();
    let mut job = Request::new("inspect", &files);
    let inputs = sources(session, &job)?;
    let db = session.db();
    #[derive(serde::Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Registration<'a> {
        path: &'a str,
        id: u32,
        label: &'a str,
        origin: &'a str,
        read_only: bool,
        selected: bool,
        standard: bool,
    }
    let standard = standard_inputs(db).collect::<Vec<_>>();
    let metadata = |path, file: SourceFile, origin, selected| Registration {
        path,
        id: file.source(db).raw(),
        label: file.path(db),
        origin,
        read_only: session.is_read_only(file),
        selected,
        standard: file.is_std(db),
    };
    let mut registry = inputs
        .iter()
        .map(|input| {
            metadata(input.key.as_str(), input.file, input.package.as_str(), input.selected)
        })
        .collect::<Vec<_>>();
    registry.extend(standard.iter().map(|(key, file)| metadata(key.as_str(), *file, "std", false)));
    let args = [
        serde_json::to_string(operation).map_err(|error| error.to_string())?,
        serde_json::to_string(&registry).map_err(|error| error.to_string())?,
    ];
    job.args = &args;
    send_request(session, job, inputs)
}

fn send_request(
    session: &Session,
    request: Request<'_>,
    inputs: Vec<Input<'_>>,
) -> Result<Response, String> {
    let kit = super::current().ok_or("no active Fai compiler")?;
    let slot = session.candidate.worker()?;
    let mut slot = slot.lock().map_err(|_| "compiler workspace was interrupted")?;
    if slot.is_none() {
        *slot = Some(Worker::spawn(kit, session).map_err(|e| e.to_string())?);
    }
    let worker = slot.as_mut().ok_or("compiler failed to start")?;
    let result = worker.stage(&request, inputs).and_then(|job| worker.perform(job, None));
    if result.is_err() {
        // Never retry a request that could already have executed user code.
        // Reconstructing the next revision from its full snapshot is safe.
        *slot = None;
    }
    drop(slot);
    let mut reply = result?;
    reply.sources.extend(standard_inputs(session.db()));
    Ok(reply)
}

#[cfg(test)]
mod tests {
    use super::*;
    use camino::Utf8Path;

    fn setup() -> (tempfile::TempDir, Session) {
        let directory = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(directory.path()).unwrap();
        fs::write(root.join("Main.fai"), "module Main\nlet n = 1\n").unwrap();
        let session = Session::open(root.to_owned()).unwrap();
        (directory, session)
    }

    #[test]
    fn repeated_editor_reads_stage_edits_without_resending_the_registry() {
        crate::candidate::activate_for_tests();
        let (_dir, mut session) = setup();
        let query = serde_json::json!({"Type":{"target":"Main.n"}});
        let read = |session: &Session| {
            let response = inspect(session, &query).unwrap();
            let result: Value =
                serde_json::from_str(response.data["rendered"].as_str().unwrap()).unwrap();
            result["type"]["display"].as_str().unwrap().to_owned()
        };
        assert_eq!(read(&session), "Int");
        let frame = {
            let worker = session.candidate.worker().unwrap().lock().unwrap();
            worker.as_ref().unwrap().work.join("request")
        };
        fs::remove_file(&frame).unwrap();
        assert_eq!(read(&session), "Int");
        session
            .set_overlay(Utf8Path::new("Main.fai"), "module Main\nlet n = true\n".into())
            .unwrap();
        assert_eq!(read(&session), "Bool");
        assert!(!frame.exists());
        session
            .set_overlay(Utf8Path::new("Extra.fai"), "module Extra\nlet value = Main.n\n".into())
            .unwrap();
        assert_eq!(read(&session), "Bool");
        assert!(frame.exists());
    }

    #[test]
    fn concurrent_reporting_uses_the_completed_commands_own_locations() {
        crate::candidate::activate_for_tests();
        let (_dir, mut session) = setup();
        let source = Utf8Path::new("Main.fai");
        session.set_overlay(source, "module Main\nlet n = missing\n".into()).unwrap();
        let checked = session.check(&session.user_files(), false).to_output(&session.resolver());
        assert!(!checked.ok);
        let facts = serde_json::json!({"opts":{"format":"Human","color":false},"command":"check","output":checked});
        session.set_overlay(source, "module Main\n\nlet n = 1\n".into()).unwrap();
        let connection = session.candidate.clone();
        let (ready, held) = mpsc::channel();
        let (release, done) = mpsc::channel();
        let busy = std::thread::spawn(move || {
            let _guard = connection.worker().unwrap().lock().unwrap();
            ready.send(()).unwrap();
            done.recv_timeout(Duration::from_secs(15))
        });
        held.recv_timeout(Duration::from_secs(15)).unwrap();
        let result = display(&session, &facts);
        release.send(()).unwrap();
        busy.join().unwrap().unwrap();
        let report = result.unwrap();
        assert_eq!(report.exit, crate::EXIT_FAILURES);
        assert!(report.stdout.contains("Main.fai:2:9"), "{report:?}");
        assert!(report.stdout.contains("missing"), "{report:?}");
        assert!(report.stderr.is_empty());
    }

    #[test]
    fn a_rejected_navigation_operation_cannot_publish_staged_bytes() {
        crate::candidate::activate_for_tests();
        let (_dir, session) = setup();
        let query = serde_json::json!({"Type":{"target":"Main.n"}});
        let before = inspect(&session, &query).unwrap();
        let mut slot = session.candidate.worker().unwrap().lock().unwrap();
        let worker = slot.as_mut().unwrap();
        let key = worker.retained.keys().next().unwrap().clone();
        fs::write(worker.work.join(format!("{key}.fai")), "module Main\nlet n = true\n").unwrap();
        let send =
            |worker: &mut Worker, line: &str| worker.exchange(line, Duration::from_secs(10), None);
        let rejected = send(worker, &format!("navigate\t{{\t{key}")).unwrap_err();
        assert!(rejected.to_string().contains("invalid inspection operation"), "{rejected}");
        let retained = send(worker, &format!("navigate\t{query}")).unwrap();
        assert_eq!(retained["rendered"], before.data["rendered"]);
        let updated = send(worker, &format!("navigate\t{query}\t{key}")).unwrap();
        let result: Value = serde_json::from_str(updated["rendered"].as_str().unwrap()).unwrap();
        assert_eq!(result["type"]["display"], "Bool");
    }

    #[test]
    fn rejecting_a_replacement_registry_retains_the_registered_sources() {
        crate::candidate::activate_for_tests();
        let (_dir, session) = setup();
        let query = serde_json::json!({"Symbols":{}});
        let before = inspect(&session, &query).unwrap();
        let mut slot = session.candidate.worker().unwrap().lock().unwrap();
        let worker = slot.as_mut().unwrap();
        // This frame proposes dropping the user files and omits the SDK entries.
        let frame = format!("fai-workspace-1\0inspect\0\0argument\0{query}\0argument\0[]\0end");
        fs::write(worker.work.join("request"), frame).unwrap();
        let error = worker.exchange("request", Duration::from_secs(10), None).unwrap_err();
        assert!(error.to_string().contains("source registry disagrees"), "{error}");
        let retained =
            worker.exchange(&format!("navigate\t{query}"), Duration::from_secs(10), None).unwrap();
        assert_eq!(retained["rendered"], before.data["rendered"]);
    }

    #[test]
    fn an_intervening_check_invalidates_the_navigation_shortcut() {
        crate::candidate::activate_for_tests();
        let (_dir, session) = setup();
        let symbols = serde_json::json!({"Symbols":{}});
        let prior = inspect(&session, &symbols).unwrap();
        let files = session.user_files();
        request(&session, Request::new("check", &files)).unwrap();
        let frame = {
            let mut slot = session.candidate.worker().unwrap().lock().unwrap();
            let worker = slot.as_mut().unwrap();
            assert!(worker.inspection.is_none());
            let error = worker
                .exchange("navigate\t{\"Symbols\":{}}", Duration::from_secs(10), None)
                .unwrap_err();
            assert!(error.to_string().contains("no navigation snapshot"), "{error}");
            worker.work.join("request")
        };
        fs::remove_file(&frame).unwrap();
        let next = inspect(&session, &symbols).unwrap();
        assert_eq!(prior.data, next.data);
        assert!(frame.is_file());
    }

    #[test]
    fn repeated_inspection_keys_include_package_bindings() {
        let (_dir, session) = setup();
        let files = session.user_files();
        let mut job = Request::new("inspect", &files);
        let args = ["{}".to_owned(), "registry".to_owned()];
        job.args = &args;
        let mut input = sources(&session, &job).unwrap();
        let first = inspection_id(&job, &input).unwrap();
        input[0].dependencies.insert("lib".into(), "b".repeat(64));
        let bound = inspection_id(&job, &input).unwrap();
        assert_ne!(first, bound);
        input[0].dependencies.insert("lib".into(), "c".repeat(64));
        assert_ne!(bound, inspection_id(&job, &input).unwrap());
    }

    #[test]
    fn a_new_source_registry_requires_a_complete_request() {
        let mut job = Request::new("inspect", &[]);
        let first = ["{}".to_owned(), "registry".to_owned()];
        let replacement = ["{}".to_owned(), "updated".to_owned()];
        job.args = &first;
        let initial = inspection_id(&job, &[]).unwrap();
        job.args = &replacement;
        assert_ne!(initial, inspection_id(&job, &[]).unwrap());
    }

    #[test]
    fn a_line_delimiter_cannot_enter_a_navigation_command() {
        let mut job = Request::new("inspect", &[]);
        let args = ["{}\nnext".to_owned(), "registry".to_owned()];
        job.args = &args;
        assert_eq!(inspection_id(&job, &[]), None);
    }

    #[test]
    fn a_large_query_uses_the_file_transport() {
        let mut job = Request::new("inspect", &[]);
        let args = ["x".repeat(256 * 1024 + 1), "registry".to_owned()];
        job.args = &args;
        assert_eq!(inspection_id(&job, &[]), None);
    }

    #[test]
    fn a_source_edit_retains_its_key_and_changes_the_revision() {
        let (_root, mut session) = setup();
        let files = session.user_files();
        let job = Request::new("describe", &files);
        let before = fingerprint(&session, &job).unwrap();
        let name = sources(&session, &job).unwrap().pop().unwrap().key;
        session.set_overlay(Utf8Path::new("Main.fai"), "module Main\nlet n = 2\n".into()).unwrap();
        assert_ne!(before, fingerprint(&session, &job).unwrap());
        assert_eq!(name, sources(&session, &job).unwrap().pop().unwrap().key);
        session.clear_overlay(Utf8Path::new("Main.fai")).unwrap();
        assert_eq!(before, fingerprint(&session, &job).unwrap());
    }

    #[test]
    fn the_implicit_standard_library_cannot_be_a_client_source() {
        let (_root, session) = setup();
        let db = session.db();
        let file = db.all_source_files().into_iter().find(|file| file.is_std(db)).unwrap();
        assert!(input(db, file, true).is_err());
    }

    #[test]
    fn reject_nul_before_writing_a_field() {
        let mut encoded = vec![];
        assert!(field(&mut encoded, "body\0end").is_err());
        assert!(encoded.is_empty());
    }

    #[test]
    fn tabs_newlines_and_empty_arguments_have_distinct_frames() {
        let mut encoded = vec![];
        field(&mut encoded, "x\t\ny").unwrap();
        field(&mut encoded, "").unwrap();
        assert_eq!(encoded, b"x\t\ny\0\0");
    }

    #[test]
    fn partial_worker_reply_is_an_error() {
        let (tx, rx) = mpsc::sync_channel(1);
        pump(&b"{\"ok\":true}"[..], tx, RESPONSE_LIMIT);
        assert_eq!(rx.recv().unwrap().unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn document_payload_is_moved_out_of_the_event() {
        let row = serde_json::json!(["source", "b".repeat(64), null]);
        let mut frame = serde_json::json!({"schemaVersion":1, "progress":row});
        assert_eq!(progress_event(&mut frame).unwrap(), Some(row));
        assert_eq!(frame["progress"], Value::Null);
    }

    #[test]
    fn a_progress_frame_cannot_also_finish_a_request() {
        let mut data = serde_json::json!({"schemaVersion":1, "progress":[], "ok":true});
        assert!(progress_event(&mut data).is_err());
    }

    #[test]
    fn a_document_footer_is_not_an_event() {
        let mut data = serde_json::json!({"schemaVersion":1, "documentCount":1, "ok":true});
        assert_eq!(progress_event(&mut data).unwrap(), None);
    }

    #[test]
    fn response_limit_applies_to_each_frame() {
        let (tx, rx) = mpsc::sync_channel(3);
        pump(&b"123\n456\n789\n"[..], tx, 4);
        let lines: io::Result<Vec<_>> = rx.into_iter().collect();
        assert_eq!(lines.unwrap(), [b"123\n", b"456\n", b"789\n"]);
    }

    #[test]
    fn oversized_frame_stops_the_stream_before_the_footer() {
        let (tx, rx) = mpsc::sync_channel(3);
        pump(&b"123\n4567\n89\n"[..], tx, 4);
        assert_eq!(rx.recv().unwrap().unwrap(), b"123\n");
        assert_eq!(rx.recv().unwrap().unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert!(rx.recv().is_err());
    }
}
