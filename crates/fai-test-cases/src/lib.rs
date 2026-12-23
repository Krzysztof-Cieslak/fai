//! Export the actual programs and observations exercised by Rust tests.
//! Linked by the test harness and compiler dev dependencies only. An ordinary
//! test run does no file I/O here.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::OpenOptions;
use std::io::Write;
use std::panic::Location;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use fai_db::{Db, SourceFile};
use fai_diagnostics::Diagnostic;
use serde::Serialize;
use serde::de::DeserializeOwned;

const OUTPUT: &str = "FAI_BOOTSTRAP_CASES";

fn output() -> Option<&'static Mutex<std::fs::File>> {
    static FILE: OnceLock<Option<Mutex<std::fs::File>>> = OnceLock::new();
    FILE.get_or_init(|| {
        let root = PathBuf::from(std::env::var_os(OUTPUT)?);
        assert!(
            root.is_absolute() && root.is_dir(),
            "{OUTPUT} needs an existing absolute directory"
        );
        let path = root.join(format!("{}.jsonl", std::process::id()));
        Some(Mutex::new(OpenOptions::new().create(true).append(true).open(path).unwrap()))
    })
    .as_ref()
}

/// Whether optional observations which require extra queries are requested.
#[must_use]
pub fn enabled() -> bool {
    output().is_some()
}

#[derive(Serialize)]
struct Case<'a, T> {
    origin: &'a str,
    test: &'a str,
    kind: &'a str,
    files: &'a [(&'a str, &'a str)],
    library: &'a str,
    focus: &'a str,
    name: &'a str,
    expected: T,
}

#[track_caller]
fn save(
    kind: &str,
    files: &[(&str, &str)],
    library: &str,
    focus: &str,
    name: &str,
    expected: impl Serialize,
) {
    let Some(file) = output() else { return };
    let thread = std::thread::current();
    let test = thread.name().expect("the test runner must identify its case");
    assert_ne!(test, "main", "run each test on its named thread");
    let origin = Location::caller().file().replace('\\', "/");
    let row = Case { origin: &origin, test, kind, files, library, focus, name, expected };
    let mut line = serde_json::to_vec(&row).unwrap();
    line.push(b'\n');
    file.lock().unwrap().write_all(&line).unwrap();
}

/// Record an observation with the current user sources, including any dependencies.
/// The other compiler loads its own authenticated standard library.
#[track_caller]
pub fn checked(db: &dyn Db, file: SourceFile, kind: &str, name: &str, expected: impl Serialize) {
    if output().is_none() || file.is_std(db) {
        return;
    }
    let sources = db.all_source_files();
    let library = if sources.iter().any(|f| f.is_std(db) && f.path(db).ends_with("/Prelude.fai")) {
        "sdk"
    } else if sources.iter().any(|f| f.is_std(db)) {
        "synthetic"
    } else {
        "bare"
    };
    let mut files: Vec<_> = sources
        .into_iter()
        .filter(|file| !file.is_std(db))
        .map(|file| (file.path(db).as_str(), file.text(db).as_str()))
        .collect();
    files.sort_unstable();
    save(kind, &files, library, file.path(db).as_str(), name, expected);
}

/// Capture a located diagnostic assertion in the file's original UTF-8 coordinates.
#[track_caller]
pub fn diagnostics(db: &dyn Db, file: SourceFile, errors: &[Diagnostic]) {
    located(db, file, "diagnostics", errors);
}

/// Type-query errors, independently of resolution warnings collected by the driver.
#[track_caller]
pub fn type_errors(db: &dyn Db, file: SourceFile, errors: &[Diagnostic]) {
    located(db, file, "typeErrors", errors);
}

/// Some internal tests deliberately bypass the front end. The normal driver
/// must reject those programs, so compare its refusal separately from the
/// compiler-specific recovery nodes asserted by the original tests.
#[track_caller]
pub fn rejection<'a>(
    db: &dyn Db,
    file: SourceFile,
    name: &str,
    diagnostics: impl IntoIterator<Item = &'a Diagnostic>,
) {
    let errors: BTreeSet<_> = diagnostics
        .into_iter()
        .filter(|d| {
            d.primary.source() == file.source(db) && d.severity == fai_diagnostics::Severity::Error
        })
        .map(|d| (d.code.as_str(), d.primary.start().raw(), d.primary.end().raw()))
        .collect();
    assert!(!errors.is_empty(), "an invalid compiler fixture needs an error");
    checked(db, file, "rejection", name, errors);
}

#[track_caller]
fn located(db: &dyn Db, file: SourceFile, kind: &str, errors: &[Diagnostic]) {
    if output().is_none() {
        return;
    }
    let rows: Vec<_> = errors
        .iter()
        .filter(|d| d.primary.source() == file.source(db))
        .map(|d| (d.code.as_str(), d.primary.start().raw(), d.primary.end().raw(), &d.message))
        .collect();
    checked(db, file, kind, "", rows);
}

/// Driver-visible codes in the selected file. Multiple query paths can
/// accumulate the same diagnostic; independent occurrences keep their counts.
#[track_caller]
pub fn codes<'a>(
    db: &dyn Db,
    file: SourceFile,
    kind: &str,
    diagnostics: impl IntoIterator<Item = &'a Diagnostic>,
) {
    if !enabled() {
        return;
    }
    let mut seen = BTreeSet::new();
    let mut codes = Vec::new();
    for d in diagnostics {
        let key = (d.code.as_str(), d.primary.start().raw(), d.primary.end().raw(), &d.message);
        if d.primary.source() == file.source(db) && seen.insert(key) {
            codes.push(d.code.as_str());
        }
    }
    checked(db, file, kind, "", codes);
}

/// Record a single-source observation before its Rust test fixture goes out of scope.
#[track_caller]
pub fn program(kind: &str, source: &str, name: &str, expected: impl Serialize) {
    save(kind, &[("M.fai", source)], "sdk", "M.fai", name, expected);
}

/// Replay the original object reader against a test-only native batch.
/// Its input is a target triple, with no source file or library privileges.
#[track_caller]
#[must_use]
pub fn object(target: &str, name: &str, bytes: Vec<u8>) -> Vec<u8> {
    if !enabled() {
        return bytes;
    }
    save("query:nativeObject", &[("target", target)], "object", "target", name, &bytes);
    answer(target, "nativeObject", name, bytes)
}

/// A native test can be a user program or an in-memory intrinsic fixture.
/// The latter only matches a reviewed literal in the separate test driver.
#[track_caller]
pub fn native_case(kind: &str, source: &str, name: &str, fixture: bool, expected: impl Serialize) {
    if fixture {
        save(kind, &[("M.fai", source)], "fixture", "M.fai", name, expected);
    } else {
        program(kind, source, name, expected);
    }
}

fn replies<T: DeserializeOwned>(variable: &str) -> Option<T> {
    let path = PathBuf::from(std::env::var_os(variable)?);
    assert!(
        path.is_absolute() && output().is_some(),
        "replay requires a separate observation directory"
    );
    Some(serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap())
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Answer {
    source: String,
    name: String,
    kind: String,
    value: serde_json::Value,
}

type Answers = BTreeMap<String, VecDeque<Answer>>;

/// The recording run always uses the actual Rust query. On replay, the test
/// receives the corresponding Fai value in the helper's original return type.
/// Multiple calls in one test are consumed in order, even across edits.
#[track_caller]
fn answer<T: Serialize + DeserializeOwned>(source: &str, kind: &str, name: &str, actual: T) -> T {
    static ANSWERS: OnceLock<Option<Mutex<Answers>>> = OnceLock::new();
    let Some(answers) =
        ANSWERS.get_or_init(|| replies("FAI_BOOTSTRAP_REPLAY_QUERIES").map(Mutex::new))
    else {
        return actual;
    };
    let thread = std::thread::current();
    let test = thread.name().expect("the test runner must identify its case");
    let reply = answers.lock().unwrap().get_mut(test).and_then(VecDeque::pop_front);
    let reply = reply.expect("missing compiler observation");
    assert_eq!(source, reply.source);
    assert_eq!(name, reply.name);
    assert_eq!(kind, reply.kind);
    let measured: T = serde_json::from_value(reply.value).unwrap();
    program("replayedQuery", source, name, (kind, &measured));
    measured
}

/// Observe a typed result produced by a single-source test helper.
#[track_caller]
#[must_use]
pub fn value<T: Serialize + DeserializeOwned>(
    kind: &str,
    source: &str,
    name: &str,
    actual: T,
) -> T {
    if !enabled() {
        return actual;
    }
    program(&format!("query:{kind}"), source, name, &actual);
    answer(source, kind, name, actual)
}

/// Supply an ownership diagnostic with the actual worker IR from a Rust
/// test. Synthetic graphs never enter a source loader or native emitter.
#[track_caller]
#[must_use]
pub fn ownership<T: Serialize + DeserializeOwned>(
    kind: &str,
    definitions: impl Serialize,
    name: &str,
    actual: T,
) -> T {
    if !enabled() {
        return actual;
    }
    let source = serde_json::to_string(&definitions).unwrap();
    save(
        &format!("query:{kind}"),
        &[("definitions.json", &source)],
        "ownership",
        "definitions.json",
        name,
        &actual,
    );
    answer(&source, kind, name, actual)
}

/// Replay a bounds query after its ordered transfers and refinements.
/// A property may also supply a concrete witness used by its assertion.
#[track_caller]
#[must_use]
pub fn bounds<T: Serialize + DeserializeOwned>(
    events: &[String],
    witness: Option<i64>,
    question: &str,
    actual: T,
) -> T {
    if !enabled() {
        return actual;
    }
    let source = serde_json::to_string(&(events, witness)).unwrap();
    save(
        "query:boundsProof",
        &[("bounds.json", &source)],
        "bounds",
        "bounds.json",
        question,
        &actual,
    );
    answer(&source, "boundsProof", question, actual)
}

/// Ask the other compiler to classify the unprojected type, preserving
/// constructor applications, structural field order and the actual budget.
#[track_caller]
#[must_use]
pub fn classification<T: Serialize + DeserializeOwned>(
    kind: &str,
    ty: &[String],
    budget: usize,
    actual: T,
) -> T {
    if !enabled() {
        return actual;
    }
    type_query(kind, ty, &budget.to_string(), actual)
}

/// Observe an operation on a complete type, including the original variable
/// IDs and the input field order. The answer stays outside the fixture.
#[track_caller]
#[must_use]
pub fn type_query<T: Serialize + DeserializeOwned>(
    kind: &str,
    ty: &[String],
    operation: &str,
    actual: T,
) -> T {
    if !enabled() {
        return actual;
    }
    let source = serde_json::to_string(ty).unwrap();
    save(
        &format!("query:{kind}"),
        &[("type.json", &source)],
        "type",
        "type.json",
        operation,
        &actual,
    );
    answer(&source, kind, operation, actual)
}

/// Keep a generated lexeme intact, even when it cannot be parsed as source.
#[track_caller]
#[must_use]
pub fn literal_query<T: Serialize + DeserializeOwned>(kind: &str, raw: &str, actual: T) -> T {
    if !enabled() {
        return actual;
    }
    save(&format!("query:{kind}"), &[("lexeme", raw)], "literal", "lexeme", "", &actual);
    answer(raw, kind, "", actual)
}

#[derive(serde::Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Revision {
    files: Vec<(String, String)>,
    warm: serde_json::Value,
    clean: serde_json::Value,
}

/// Capture a verifier's full ordered source groups, including empty workspaces.
/// A replay supplies one pair of independent observations per original revision.
#[track_caller]
#[must_use]
pub fn revisions(
    groups: &[&[(&str, &str)]],
    with_std: bool,
) -> Option<Vec<(serde_json::Value, serde_json::Value)>> {
    if !enabled() {
        return None;
    }
    let file = std::path::Path::new(Location::caller().file());
    let kind = match file.file_stem()?.to_str()? {
        "incremental" | "source_origin" => "sourceEdits",
        "parse_queries" | "syntax_nesting" => "parseEdits",
        "resolve_queries" => "resolveEdits",
        "type_queries"
        | "forcing_effects"
        | "exported_reachability"
        | "interface_instances"
        | "literal_patterns" => "typeEdits",
        _ => "backendEdits",
    };
    let (initial, following) = groups.split_first().expect("expected a revision sequence");
    let (path, text) = initial.first().expect("expected an initial input");
    let library = if with_std { "sdk" } else { "bare" };
    save(&format!("query:{kind}"), initial, library, path, "", following);
    let rows = answer(text, kind, "", None::<Vec<Revision>>)?;
    assert_eq!(rows.len(), groups.len(), "missing or additional revisions");
    Some(
        rows.into_iter()
            .zip(groups)
            .map(|(row, sources)| {
                assert!(
                    row.files
                        .iter()
                        .map(|(p, s)| (p.as_str(), s.as_str()))
                        .eq(sources.iter().copied()),
                    "a measured revision belongs to different sources"
                );
                assert!(row.warm.is_object() && row.clean.is_object());
                (row.warm, row.clean)
            })
            .collect(),
    )
}

/// Compare one definition across the same revisions on each compiler. The
/// Fai observations include the generated loops that belong to that caller.
#[track_caller]
pub fn definition_edits(groups: &[&[(&str, &str)]], name: &str, changes: &[bool]) {
    let Some(rows) = revisions(groups, true) else { return };
    assert_eq!(changes.len() + 1, rows.len());
    let mut bodies = Vec::new();
    for (warm, clean) in &rows {
        assert_eq!(warm, clean, "incremental result for {name} differs from a clean build");
        let entry = &warm["definitions"][name];
        let body = entry["owned"].as_str().expect("missing caller ownership");
        let loops = entry["generated"].as_object().expect("missing generated definitions");
        bodies.push((body, loops));
    }
    assert_eq!(bodies.windows(2).map(|pair| pair[0] != pair[1]).collect::<Vec<_>>(), changes);
}

/// A test of a property printed by the Rust compiler. The other compiler
/// answers the predicate from its own IR. It never needs to generate Rust
/// pretty-printer output, and every requested predicate has its own receipt.
pub struct Printed<'a> {
    source: Cow<'a, str>,
    name: &'a str,
    kind: &'static str,
    text: String,
}

impl<'a> Printed<'a> {
    /// Bind the printed definition and the source program that produced it.
    #[must_use]
    pub fn new(
        kind: &'static str,
        source: impl Into<Cow<'a, str>>,
        name: &'a str,
        text: String,
    ) -> Self {
        Self { source: source.into(), name, kind, text }
    }

    /// Has the Rust rendering exposed this property?
    #[must_use]
    #[track_caller]
    pub fn contains(&self, needle: &str) -> bool {
        let (requested, found) = value(
            self.kind,
            &self.source,
            self.name,
            (needle.to_owned(), self.text.contains(needle)),
        );
        assert_eq!(requested, needle);
        found
    }

    /// Count the non-overlapping occurrences used by a cardinality assertion.
    #[must_use]
    #[track_caller]
    pub fn occurrences(&self, needle: &str) -> usize {
        let (requested, count) = value(
            &format!("{}Count", self.kind),
            &self.source,
            self.name,
            (needle.to_owned(), self.text.matches(needle).count()),
        );
        assert_eq!(requested, needle);
        count
    }

    /// Preserve the ordering of the first occurrences, including a missing needle.
    #[must_use]
    #[track_caller]
    pub fn precedes(&self, left: &str, right: &str) -> bool {
        let (a, b, before) = value(
            &format!("{}Order", self.kind),
            &self.source,
            self.name,
            (left.to_owned(), right.to_owned(), self.text.find(left) < self.text.find(right)),
        );
        assert_eq!((a.as_str(), b.as_str()), (left, right));
        before
    }
}

impl std::fmt::Display for Printed<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.text)
    }
}

/// Observe a typed helper with its complete user source group.
#[track_caller]
#[must_use]
pub fn checked_value<T: Serialize + DeserializeOwned>(
    db: &dyn Db,
    file: SourceFile,
    kind: &str,
    name: &str,
    actual: T,
) -> T {
    if !enabled() || file.is_std(db) {
        return actual;
    }
    checked(db, file, &format!("query:{kind}"), name, &actual);
    answer(file.text(db), kind, name, actual)
}

/// Diagnostic facts used by the visibility assertions.
pub type Located = (String, String, u32, u32, String);

/// A small resolver fixture with synthetic library origins. Record the
/// complete pair, even when both the provider and observer are embedded.
/// The separate fixture binary contains the only permitted source texts.
#[track_caller]
#[must_use]
pub fn origin_diagnostics<'a>(
    db: &dyn Db,
    file: SourceFile,
    kind: &str,
    errors: impl IntoIterator<Item = &'a Diagnostic>,
) -> Vec<Located> {
    // Definition and body queries can emit the same issue. Keep one
    // diagnostic per distinct use, as in the rendered driver output.
    let mut actual: Vec<_> = errors
        .into_iter()
        .map(|d| {
            assert_eq!(d.primary.source(), file.source(db));
            (
                d.code.as_str().to_owned(),
                d.severity.as_str().to_owned(),
                d.primary.start().raw(),
                d.primary.end().raw(),
                d.message.clone(),
            )
        })
        .collect();
    actual.sort_unstable();
    actual.dedup();
    assert!(enabled());
    let sources = db.all_source_files();
    assert!(matches!(sources.len(), 1 | 2));
    assert!(sources.iter().any(|f| f.is_std(db)));
    let mut files = Vec::new();
    for source in sources {
        assert!(source == file || source.is_std(db));
        files.push((source.path(db).as_str(), source.text(db).as_str()));
    }
    files.sort_unstable();
    let observer = if file.is_std(db) { "standard" } else { "user" };
    save(&format!("query:{kind}"), &files, "origin", file.path(db).as_str(), observer, &actual);
    answer(file.text(db), kind, observer, actual)
}

/// Return ordinary query diagnostics unchanged outside replay. Record the
/// driver's deduplicated, file-local observations independently of what
/// the assertion does with its list of codes.
#[track_caller]
#[must_use]
pub fn code_values<'a>(
    db: &dyn Db,
    file: SourceFile,
    kind: &str,
    errors: impl Iterator<Item = &'a Diagnostic> + Clone,
) -> Vec<String> {
    if enabled() {
        codes(db, file, &format!("query:{kind}"), errors.clone());
    }
    let actual = errors.map(|d| d.code.as_str().to_owned()).collect();
    if !enabled() || file.is_std(db) {
        return actual;
    }
    answer(file.text(db), kind, "", actual)
}

/// A test of an embedded module itself. The runner compares its bytes with
/// the authenticated SDK and requests that module by name, without installing
/// the recorded bytes into the compiler's database.
#[track_caller]
pub fn embedded(db: &dyn Db, file: SourceFile, kind: &str, name: &str, expected: impl Serialize) {
    if enabled() {
        assert!(file.is_std(db));
        let path = file.path(db).as_str();
        save(kind, &[(path, file.text(db).as_str())], "embedded", path, name, expected);
    }
}

/// Supply the inspected value to a library assertion while retaining the
/// authenticated module source and subject in both observation streams.
#[track_caller]
#[must_use]
pub fn embedded_value<T: Serialize + DeserializeOwned>(
    db: &dyn Db,
    file: SourceFile,
    kind: &str,
    name: &str,
    actual: T,
) -> T {
    if !enabled() {
        return actual;
    }
    embedded(db, file, &format!("query:{kind}"), name, &actual);
    answer(file.text(db), kind, name, actual)
}

/// Exercise a decoder's exact lexeme in pattern position, including signed
/// words whose minus sign would be a separate expression in a value binding.
#[track_caller]
pub fn literal(raw: &str, tag: &str, value: Option<impl Serialize>) {
    if enabled() {
        let source = format!("module M\nlet probe x = match x with | {raw} -> 1 | _ -> 0\n");
        program("literal", &source, "probe", (tag, value));
    }
}

/// Reference execution: exit status, stdout, total, closure and partial allocations.
pub type Execution = (i32, String, i64, i64, i64);

/// Keep the Rust JIT and its output assertion active in both passes. During
/// differential replay the original test also checks the alternative backend's
/// allocation measurements, including deltas between related programs.
#[track_caller]
pub fn execution(source: &str, fixture: bool, actual: Execution) -> Execution {
    native_case("execute", source, "main", fixture, &actual);
    type Runs = BTreeMap<String, BTreeMap<String, Execution>>;
    static ANSWERS: OnceLock<Option<Runs>> = OnceLock::new();
    let Some(answers) = ANSWERS.get_or_init(|| replies("FAI_BOOTSTRAP_REPLAY")) else {
        return actual;
    };
    let thread = std::thread::current();
    let name = thread.name().expect("the test runner must identify its case");
    let observed = &answers[name][source];
    assert_eq!((observed.0, &observed.1), (actual.0, &actual.1), "native execution differs");
    assert!(observed.2 >= 0 && observed.3 >= 0 && observed.4 >= 0);
    native_case("replayedExecution", source, "main", fixture, observed);
    observed.clone()
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Inspection {
    source: String,
    name: String,
    shadow: bool,
    concurrent: bool,
    ir: Vec<String>,
}

/// Supply the unmodified Cranelift text emitted from the other compiler's
/// instructions to the original assertion. Bind each reply to the complete
/// source, definition and test options, including the concurrency setting.
#[track_caller]
#[must_use]
pub fn instructions(
    source: &str,
    name: &str,
    fixture: bool,
    shadow: bool,
    concurrent: bool,
    ordinary: Vec<String>,
) -> Vec<String> {
    static ANSWERS: OnceLock<Option<BTreeMap<String, Inspection>>> = OnceLock::new();
    let Some(answers) = ANSWERS.get_or_init(|| replies("FAI_BOOTSTRAP_REPLAY_IR")) else {
        return ordinary;
    };
    let thread = std::thread::current();
    let test = thread.name().expect("the test runner must identify its case");
    let observed = &answers[test];
    assert_eq!(source, observed.source);
    assert_eq!(name, observed.name);
    assert_eq!((shadow, concurrent), (observed.shadow, observed.concurrent));
    assert!(!observed.ir.is_empty() && observed.ir.iter().all(|body| !body.is_empty()));
    native_case("replayedIr", source, name, fixture, &observed.ir);
    observed.ir.clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn printed_predicates_use_the_rendered_text_when_run_directly() {
        let text = Printed::new("cellAccess", "module M\nlet f = 1\n", "f", "λλλ".into());
        assert!(text.contains("λλ"));
        assert!(!text.contains("λx"));
        assert_eq!(text.occurrences("λλ"), 1);
        assert!(text.precedes("λx", "λ"));
        assert!(!text.precedes("λ", "λλ"));
        assert_eq!(text.to_string(), "λλλ");
    }

    #[test]
    fn preserves_the_source_and_the_observed_bytes() {
        let original = "module M\n// 🌍\nlet a = \"\\0\"\n";
        let files = [("M.fai", original)];
        let row = Case {
            origin: "crates/fai-types/src/tests.rs",
            test: "tests::example",
            kind: "execution",
            files: &files,
            library: "sdk",
            focus: "M.fai",
            name: "a",
            expected: (0, "\0\n"),
        };
        let encoded = serde_json::to_string(&row).unwrap();
        assert!(!encoded.contains('\n'));
        let decoded: serde_json::Value = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded["files"][0][1], original);
        assert_eq!(decoded["expected"][1], "\0\n");
    }
}
