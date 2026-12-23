//! Read-only projection of the Fai engine's document indexes. Keep the stable
//! symbol identities separate from human-readable paths and late coordinates.

mod editor;
mod queries;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use fai_db::SourceFile;
use fai_ide::repr::{Contract, Doc, Location, SpanJson, SymbolKind, SymbolRef, Visibility};
use fai_span::{ByteOffset, LineCol, LineIndex, SourceId, Span, TextRange};
use serde::Deserialize;
use serde_json::Value;

use super::operations::display;
use super::transport::{Request, Response, fingerprint, request, with_overlays};
use crate::{QueryRequest, QueryResult, Session};

const VERSION: u32 = fai_ide::repr::SCHEMA_VERSION;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
struct Range(u32, u32);

impl Range {
    fn contains(self, position: u32) -> bool {
        self.0 <= position && position < self.1
    }

    fn len(self) -> u32 {
        self.1.saturating_sub(self.0)
    }

    fn text(self, source: &str) -> Option<&str> {
        source.get(self.0 as usize..self.1 as usize)
    }
}

#[derive(Deserialize)]
struct Local(Range, String, String, Option<String>, Range, bool);

#[derive(Deserialize)]
struct Constructor(String, Range, Range, String, Option<String>);

#[derive(Deserialize)]
struct Import(Range, String, String, Vec<Range>);

#[derive(Deserialize)]
struct Use(Range, Range, String, String);

#[derive(Deserialize)]
struct Call(Range, Range, String, String, String, Vec<String>, Vec<Range>);

#[derive(Deserialize)]
struct Expression(Range, String, Vec<(String, String)>);

#[derive(Deserialize)]
struct Definition {
    key: String,
    name: Range,
    span: Range,
    signature: Range,
    annotation: Range,
    foreign: bool,
    function: bool,
    visibility: String,
    #[serde(rename = "type")]
    ty: Option<String>,
    doc: String,
    locals: Vec<Local>,
    dependencies: Vec<String>,
    references: Vec<Use>,
    calls: Vec<Call>,
    expressions: Vec<Expression>,
    contracts: Vec<(String, Vec<String>, Range)>,
    capabilities: Vec<(String, String)>,
}

impl Definition {
    fn contract(&self) -> Option<&'static str> {
        let (_, name) = self.key.rsplit_once('.')?;
        if name.starts_with("$example") {
            Some("example")
        } else if name.starts_with("$forall") {
            Some("forall")
        } else {
            None
        }
    }

    fn name_in<'a>(&'a self, root: &str) -> &'a str {
        self.key.strip_prefix(root).and_then(|name| name.strip_prefix('.')).unwrap_or(&self.key)
    }

    fn ty(&self) -> String {
        self.ty.as_deref().map(display).unwrap_or_else(|| "{unknown}".into())
    }
}

#[derive(Deserialize)]
struct Document {
    #[serde(skip)]
    digest: String,
    path: String,
    root: String,
    header: Range,
    definitions: Vec<Definition>,
    constructors: Vec<Constructor>,
    imports: Vec<Import>,
    tokens: Vec<(Range, String)>,
    nested: Vec<(String, Range)>,
    #[serde(deserialize_with = "pairs")]
    modules: BTreeMap<String, String>,
    #[serde(deserialize_with = "pairs")]
    exports: BTreeMap<String, String>,
}

impl Document {
    fn check_ranges(&self, text: &str) -> Result<(), String> {
        let valid = |range: Range| range.text(text).is_some();
        let valid = valid(self.header)
            && self.tokens.iter().all(|token| valid(token.0))
            && self.nested.iter().all(|item| valid(item.1))
            && self.imports.iter().all(|item| valid(item.0) && item.3.iter().all(|r| valid(*r)))
            && self.constructors.iter().all(|item| valid(item.1) && valid(item.2))
            && self.definitions.iter().all(|item| {
                valid(item.span)
                    && valid(item.name)
                    && valid(item.signature)
                    && valid(item.annotation)
                    && item.locals.iter().all(|site| valid(site.0) && valid(site.4))
                    && item.references.iter().all(|site| valid(site.0) && valid(site.1))
                    && item.expressions.iter().all(|site| valid(site.0))
                    && item.calls.iter().all(|site| {
                        valid(site.0) && valid(site.1) && site.6.iter().all(|r| valid(*r))
                    })
                    && item.contracts.iter().all(|item| valid(item.2))
            });
        if valid { Ok(()) } else { Err(format!("invalid byte range in document {}", self.path)) }
    }
}

#[derive(Deserialize)]
struct Update(String, String, Option<Document>);

/// Decode one source at a time. The worker can fail after sending a prefix;
/// no document is published until the final response confirms the whole set.
#[derive(Default)]
struct Updates(BTreeMap<String, Update>);

impl Updates {
    fn receive(&mut self, event: Value, limit: usize) -> Result<(), String> {
        if self.0.len() >= limit {
            return Err("too many compiler documents".into());
        }
        let update: Update =
            serde_json::from_value(event).map_err(|e| format!("invalid compiler document: {e}"))?;
        if self.0.insert(update.0.clone(), update).is_some() {
            return Err("repeated compiler document".into());
        }
        Ok(())
    }

    fn finish<T>(
        self,
        footer: &Value,
        sources: &BTreeMap<String, T>,
    ) -> Result<Vec<Update>, String> {
        if footer.get("documents").is_some()
            || footer["documentCount"].as_u64() != Some(self.0.len() as u64)
            || !self.0.keys().eq(sources.keys())
        {
            return Err("incomplete compiler document index".into());
        }
        Ok(self.0.into_values().collect())
    }
}

fn describe(
    session: &Session,
    mut job: Request<'_>,
    edits: &BTreeMap<SourceId, String>,
) -> Result<(Response, Vec<Update>), String> {
    let limit = session.db().all_source_files().len();
    let mut documents = Updates::default();
    job.events = true;
    let response =
        with_overlays(session, job, edits, Some(&mut |value| documents.receive(value, limit)))?;
    let updates = documents.finish(&response.data, &response.sources)?;
    Ok((response, updates))
}

impl Update {
    fn resolve(self, prior: Option<&Arc<Document>>) -> Result<Arc<Document>, String> {
        let Self(path, digest, value) = self;
        if digest.len() != 64 || !digest.bytes().all(|c| c.is_ascii_hexdigit()) {
            return Err("invalid indexed document identity".into());
        }
        match value {
            None => prior
                .filter(|doc| doc.digest == digest && doc.path == path)
                .cloned()
                .ok_or_else(|| "unknown retained document".to_owned()),
            Some(mut doc) if doc.path == path => {
                doc.digest = digest;
                doc.definitions.sort_by_key(|entry| entry.span);
                doc.tokens.sort_by_key(|token| token.0);
                Ok(Arc::new(doc))
            }
            Some(_) => Err("inconsistent source identity in document index".into()),
        }
    }
}

// Module maps are emitted as ordered key/value pairs. Decode them without
// losing duplicate-key errors to a JSON object's last-write behavior.
fn pairs<'de, D: serde::Deserializer<'de>>(de: D) -> Result<BTreeMap<String, String>, D::Error> {
    let pairs = Vec::<(String, String)>::deserialize(de)?;
    let count = pairs.len();
    let entries: BTreeMap<_, _> = pairs.into_iter().collect();
    if entries.len() != count {
        return Err(serde::de::Error::custom("duplicate module alias"));
    }
    Ok(entries)
}

type Position = (SourceId, usize);

pub(super) struct Catalog {
    files: BTreeMap<SourceId, Arc<Document>>,
    detail: Option<String>,
    selected: BTreeSet<SourceId>,
    definitions: BTreeMap<String, Position>,
    constructors: BTreeMap<String, Position>,
    diagnostics: Vec<fai_diagnostics::Diagnostic>,
}

pub(super) type Cache = Mutex<Option<(blake3::Hash, Arc<Catalog>)>>;

/// A read-only, revision-specific view shared by CLI, daemon and editor queries.
pub struct Analysis<'a> {
    session: &'a Session,
    index: Arc<Catalog>,
}

/// Fetch document summaries without repeating semantic work for identical inputs.
pub fn analysis(session: &Session) -> Result<Analysis<'_>, String> {
    analyze(session, None)
}

/// Fetch detailed occurrences in an embedded module only when a client
/// actually opens it. Other modules retain their compact API descriptions.
pub fn document(session: &Session, file: SourceFile) -> Result<Analysis<'_>, String> {
    let db = session.db();
    let detail = file
        .is_std(db)
        .then(|| camino::Utf8Path::new(file.path(db)).file_stem().map(str::to_owned))
        .flatten();
    analyze(session, detail)
}

fn analyze(session: &Session, detail: Option<String>) -> Result<Analysis<'_>, String> {
    let files = session.user_files();
    let mut job = Request::new("describe", &files);
    let hash = fingerprint(session, &job)?;
    let cache = session.candidate.index()?;
    let prior = cache.lock().map_err(|_| "analysis was interrupted")?.clone();
    if let Some((saved, index)) = &prior
        && *saved == hash
        && (detail.is_none() || detail == index.detail)
    {
        return Ok(Analysis { session, index: index.clone() });
    }
    let prior: BTreeMap<_, _> = prior
        .iter()
        .flat_map(|(_, index)| index.files.values())
        .map(|doc| (doc.path.as_str(), doc))
        .collect();
    job.known = prior.values().map(|doc| doc.digest.as_str()).collect();
    job.args = detail.as_slice();
    let (reply, documents) = describe(session, job, &BTreeMap::new())?;
    let db = session.db();
    let mut index = Catalog {
        files: BTreeMap::new(),
        detail,
        definitions: BTreeMap::new(),
        constructors: BTreeMap::new(),
        selected: files.iter().map(|file| file.source(db)).collect(),
        diagnostics: reply.diagnostics(db)?,
    };
    for update in documents {
        let file = reply.file(&update.0)?;
        let source = file.source(db);
        let previous = prior.get(update.0.as_str()).copied();
        let doc = update.resolve(previous)?;
        doc.check_ranges(file.text(db))?;
        for (i, entry) in doc.definitions.iter().enumerate() {
            if index.definitions.insert(entry.key.clone(), (source, i)).is_some() {
                return Err(format!("ambiguous indexed definition {}", display(&entry.key)));
            }
        }
        for (i, variant) in doc.constructors.iter().enumerate() {
            if index.constructors.insert(variant.0.clone(), (source, i)).is_some() {
                return Err(format!("ambiguous indexed constructor {}", display(&variant.0)));
            }
        }
        if index.files.insert(source, doc).is_some() {
            return Err("repeated compiler document".into());
        }
    }
    let index = Arc::new(index);
    *cache.lock().map_err(|_| "analysis was interrupted")? = Some((hash, index.clone()));
    Ok(Analysis { session, index })
}

impl Analysis<'_> {
    fn source(&self, file: SourceFile) -> SourceId {
        file.source(self.session.db())
    }

    fn text(&self, id: SourceId) -> Option<&str> {
        let db = self.session.db();
        db.source_file(id).map(|file| file.text(db).as_str())
    }

    fn span(&self, id: SourceId, range: Range) -> Option<SpanJson> {
        range.text(self.text(id)?)?;
        let bounds = TextRange::new(ByteOffset::new(range.0), ByteOffset::new(range.1));
        SpanJson::resolve(Span::new(id, bounds), &self.session.resolver())
    }

    fn location(&self, id: SourceId, range: Range) -> Option<Location> {
        self.span(id, range).map(|span| Location { span, preview: None })
    }

    fn file(&self, id: SourceId) -> &Document {
        &self.index.files[&id]
    }

    fn entry(&self, (id, i): Position) -> &Definition {
        &self.file(id).definitions[i]
    }

    fn entries(&self) -> impl Iterator<Item = (Position, &Definition)> {
        self.index.definitions.values().map(|&position| (position, self.entry(position)))
    }

    fn symbol(&self, pos: Position) -> Option<SymbolRef> {
        let entry = self.entry(pos);
        if entry.contract().is_some() {
            return None;
        }
        let root = &self.file(pos.0).root;
        let visibility = match entry.visibility.as_str() {
            "public" => Visibility::Public,
            "internal" => Visibility::Internal,
            _ => Visibility::Private,
        };
        Some(SymbolRef {
            path: display(&entry.key),
            name: entry.name_in(root).to_owned(),
            module: display(root),
            visibility,
            span: self.span(pos.0, entry.span)?,
            signature: Some(entry.ty()),
            kind: if entry.function { SymbolKind::Function } else { SymbolKind::Value },
        })
    }

    fn by_path(&self, path: &str) -> Option<SourceId> {
        let db = self.session.db();
        self.index
            .files
            .keys()
            .copied()
            .find(|&id| db.source_file(id).is_some_and(|file| file.path(db) == path))
    }

    fn selected_module(&self, module: &str) -> Option<SourceId> {
        let db = self.session.db();
        self.index
            .selected
            .iter()
            .copied()
            .filter(|id| self.index.files.get(id).is_some_and(|doc| display(&doc.root) == module))
            .min_by_key(|&id| db.source_file(id).map(|file| file.path(db)))
    }

    fn resolve(&self, name: &str) -> Option<Position> {
        let mut parts = name.rsplitn(3, ':');
        if let (Some(column), Some(line), Some(file)) = (parts.next(), parts.next(), parts.next())
            && let (Ok(column), Ok(line)) = (column.parse(), line.parse())
        {
            let id = self.by_path(file)?;
            let text = self.text(id)?;
            let at = LineIndex::new(text).offset(text, LineCol { line, column })?.raw();
            return self
                .file(id)
                .definitions
                .iter()
                .enumerate()
                .filter(|(_, entry)| entry.contract().is_none())
                .flat_map(|(i, entry)| [entry.span, entry.signature].map(|range| (i, range)))
                .filter(|(_, range)| range.contains(at))
                .min_by_key(|(_, range)| range.len())
                .map(|(i, _)| (id, i));
        }
        let mut exact = self.entries().filter_map(|(pos, item)| {
            (item.contract().is_none() && display(&item.key) == name).then_some(pos)
        });
        if let Some(first) = exact.next() {
            return exact.next().is_none().then_some(first);
        }
        let mut matches = self.entries().filter_map(|(pos, item)| {
            (item.contract().is_none() && item.name_in(&self.file(pos.0).root) == name)
                .then_some(pos)
        });
        let first = matches.next()?;
        matches.next().is_none().then_some(first)
    }

    fn docs(&self, (source, i): Position) -> (Option<Doc>, Vec<Contract>) {
        let entry = self.entry((source, i));
        let raw = &entry.doc;
        let doc = (!raw.is_empty()).then(|| Doc { markdown: raw.clone() });
        let contracts = entry
            .contracts
            .iter()
            .filter_map(|(kind, binders, site)| {
                Some(Contract {
                    kind: kind.clone(),
                    binders: binders.clone(),
                    source: site.text(self.text(source)?)?.to_owned(),
                    span: self.span(source, *site)?,
                })
            })
            .collect();
        (doc, contracts)
    }
}

pub(crate) fn query(session: &Session, request: &QueryRequest) -> QueryResult {
    let selected = analysis(session).and_then(|index| {
        if let QueryRequest::Callees { target } = request
            && let Some(pos) = index.resolve(target)
            && let Some(file) = session.db().source_file(pos.0)
            && file.is_std(session.db())
        {
            document(session, file)
        } else {
            Ok(index)
        }
    });
    match selected {
        Ok(index) => index.query(request),
        Err(problem) => QueryResult::from_serializable(
            &serde_json::json!({
                "schemaVersion": VERSION, "error": problem
            }),
            false,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn empty() -> serde_json::Value {
        json!({"path":"one","root":"A","header":[0,0],"definitions":[],"imports":[],
            "constructors":[],"tokens":[],"modules":[],"exports":[],"nested":[]})
    }

    fn first() -> Arc<Document> {
        let doc = serde_json::from_value(empty()).unwrap();
        Update("one".into(), "a".repeat(64), Some(doc)).resolve(None).unwrap()
    }

    #[test]
    fn complete_stream_combines_changed_and_retained_sources() {
        let mut docs = Updates::default();
        docs.receive(json!(["two", "b".repeat(64), null]), 2).unwrap();
        docs.receive(json!(["one", "a".repeat(64), empty()]), 2).unwrap();
        let expected = BTreeMap::from([("one".into(), ()), ("two".into(), ())]);
        let complete = docs.finish(&json!({"documentCount": 2}), &expected).unwrap();
        assert!(complete[0].2.is_some());
        assert!(complete[1].2.is_none());
    }

    #[test]
    fn no_source_can_supply_two_progress_frames() {
        let mut docs = Updates::default();
        let event = json!(["one", "a".repeat(64), empty()]);
        docs.receive(event.clone(), 2).unwrap();
        assert!(docs.receive(event, 2).is_err());
    }

    #[test]
    fn document_frame_count_is_bounded_by_the_source_set() {
        let mut docs = Updates::default();
        docs.receive(json!(["one", "a".repeat(64), empty()]), 1).unwrap();
        assert!(docs.receive(json!(["two", "b".repeat(64), null]), 1).is_err());
    }

    #[test]
    fn a_test_event_is_not_a_document() {
        assert!(Updates::default().receive(json!({"event":{"status":"passed"}}), 1).is_err());
    }

    #[test]
    fn missing_document_footer_cannot_publish_a_complete_prefix() {
        let mut docs = Updates::default();
        docs.receive(json!(["one", "b".repeat(64), empty()]), 1).unwrap();
        assert!(docs.finish(&json!({"ok":true}), &BTreeMap::from([("one".into(), ())])).is_err());
    }

    #[test]
    fn a_matching_count_cannot_replace_a_source_with_a_different_one() {
        let mut docs = Updates::default();
        docs.receive(json!(["other", "b".repeat(64), null]), 1).unwrap();
        let expected = BTreeMap::from([("one".into(), ())]);
        assert!(docs.finish(&json!({"documentCount":1}), &expected).is_err());
    }

    #[test]
    fn mixed_document_framing_is_an_error() {
        let expected = BTreeMap::<String, ()>::new();
        let result =
            Updates::default().finish(&json!({"documentCount":0,"documents":[]}), &expected);
        assert!(result.is_err());
    }

    #[test]
    fn document_footer_must_count_delivered_frames() {
        let expected = BTreeMap::<String, ()>::new();
        assert!(Updates::default().finish(&json!({"documentCount":1}), &expected).is_err());
    }

    #[test]
    fn matching_document_is_shared_with_the_previous_revision() {
        let doc = first();
        let update = Update("one".into(), doc.digest.clone(), None);
        assert!(Arc::ptr_eq(&doc, &update.resolve(Some(&doc)).unwrap()));
    }

    #[test]
    fn changed_digest_requires_the_document_body() {
        let update = Update("one".into(), "b".repeat(64), None);
        assert!(update.resolve(Some(&first())).is_err());
    }

    #[test]
    fn a_matching_digest_cannot_change_the_source() {
        let doc = first();
        let update = Update("two".into(), doc.digest.clone(), None);
        assert!(update.resolve(Some(&doc)).is_err());
    }

    #[test]
    fn rejects_duplicate_aliases() {
        let mut raw = empty();
        raw["modules"] = json!([["x", "A"], ["x", "B"]]);
        assert!(serde_json::from_value::<Document>(raw).is_err());
    }

    #[test]
    fn rejects_highlight_inside_a_multibyte_scalar() {
        let mut raw = empty();
        raw["tokens"] = json!([[[0, 1], "String"]]);
        let doc: Document = serde_json::from_value(raw).unwrap();
        assert!(doc.check_ranges("λ").is_err());
    }
}
