//! Run the original integration assertions on the bytes transported by each compiler.

use camino::Utf8Path;
use fai_core::wire::WireDefId;
use fai_db::{Db, SourceFile};
use fai_diagnostics::Diagnostic;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::bundle::WorkerEvidence;
use super::data_searches::SearchEvidence;
use super::{TestImage, digest, fs, inputs, replay_file, test_name};

fn request(db: &dyn Db, file: SourceFile, transport: &str) -> (Value, String) {
    let mut input = inputs(db, file);
    input["transport"] = json!(transport);
    let scope = fai_resolve::module_name(db, file).unwrap().0.as_str().to_owned();
    (input, scope)
}

/// Give the test its own native file at the requested output path. The test
/// still chooses the arguments, worker count, timeouts and output checks.
pub(crate) fn build_native(
    db: &dyn Db,
    file: SourceFile,
    out: &Utf8Path,
) -> reference::BuildOutcome {
    let (input, scope) = request(db, file, "native");
    let (result, image) = match replay_file(&input, "native") {
        None => (reference::build_native(db, file, out), None),
        Some(path) => {
            assert!(!out.exists());
            let bytes = fs::read(&path).unwrap();
            assert!(bytes.starts_with(b"\x7fELF"));
            fs::copy(path, out).unwrap();
            assert_eq!(bytes, fs::read(out).unwrap());
            let result = reference::BuildOutcome {
                artifact: Some(out.to_owned()),
                diagnostics: Vec::new(),
                ok: true,
            };
            (result, Some(digest(&bytes)))
        }
    };
    let record = json!({
        "test": test_name(), "input": input, "scope": scope, "image": image,
        "built": result.ok && result.artifact.as_ref().is_some_and(|path| path.is_file()),
    });
    super::receipt(record);
    result
}

// Keep the original wire bytes intact across the test's serialization step.
// Rust's bundle stores lowered trees, while Fai transports the emitted units.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Entry {
    pub(crate) id: WireDefId,
    pub(crate) entry_borrowed: Vec<bool>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Bundle {
    input: Value,
    scope: String,
    bytes: String,
    candidate: bool,
    pub(crate) defs: Vec<Entry>,
}

// Only project the fields read by these assertions. The definitions in
// both cases come from the actual bytes passed to the worker.
const MEMBER: &str = "mutual_reuse::a_serialized_member_preserves_the_borrow_its_caller_expects";
const PACKAGES: &str = "package_imports::worker_bundle_preserves_same_named_dependency_identities";

fn readers(test: &str) -> &'static [&'static str] {
    match test {
        "bytes::worker_transport_retains_byte_reader_borrowing" => &["Main.scan"],
        "text_slicing::slice_borrowing_survives_worker_serialization" => &["Cut.cut"],
        "byte_spans::byte_span_borrowing_survives_worker_serialization" => {
            &["Bytes.testSpan", "Bytes.testAll"]
        }
        "text_pair_encoding::encoding_preserves_per_argument_borrows_across_worker_serialization" => {
            &["String.testRenderPairs", "String.testRenderRows"]
        }
        MEMBER => &["MutualReuse.even"],
        _ => &[],
    }
}

fn direct<'a>(image: &'a Value, name: &str) -> (&'a Value, &'a str) {
    let prefix = format!("ff_{}_", digest(name.as_bytes()));
    let mut entries = image["units"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|unit| unit["functions"].as_array().unwrap())
        .filter(|item| item["export"] == true)
        .filter_map(|item| {
            Some((item, item["signature"]["name"].as_str()?.strip_prefix(&prefix)?))
        });
    let entry = entries.next().expect("worker is missing the inspected native entry");
    assert!(entries.next().is_none(), "ambiguous worker entry {name}");
    entry
}

fn entries(test: &str, bytes: &str, candidate: bool) -> Vec<Entry> {
    if test == PACKAGES {
        if !candidate {
            return reference::bundle_from_slice(bytes.as_bytes())
                .unwrap()
                .defs
                .into_iter()
                .filter(|d| d.id.name == "value" && d.id.module.ends_with(":Math"))
                .map(|d| Entry { id: d.id, entry_borrowed: d.entry_borrowed })
                .collect();
        }
        // Each source has one nullary `Math.value`. Decode the two exported
        // symbols using the same package keys as the project request.
        let image = serde_json::from_str::<Value>(bytes).unwrap();
        return ["left", "right"]
            .into_iter()
            .map(|key| {
                let package = digest(key.as_bytes());
                let (item, _) = direct(&image, &format!("P{package}$L$Math.value"));
                assert_eq!(item["signature"]["params"], json!([]));
                let id =
                    WireDefId { module: format!("package:{package}:Math"), name: "value".into() };
                Entry { id, entry_borrowed: Vec::new() }
            })
            .collect();
    }
    let names = readers(test);
    if names.is_empty() {
        return Vec::new();
    }
    let image = candidate.then(|| serde_json::from_str::<Value>(bytes).unwrap());
    let wire = (!candidate).then(|| reference::bundle_from_slice(bytes.as_bytes()).unwrap());
    names
        .iter()
        .map(|name| {
            let (module, binding) = name.split_once('.').unwrap();
            let id = WireDefId { module: module.into(), name: binding.into() };
            let entry_borrowed = if let Some(image) = &image {
                let (item, abi) = direct(image, name);
                let (args, _) = abi.split_once('_').unwrap();
                assert_eq!(item["signature"]["params"], json!(vec!["i64"; args.len()]));
                // These particular entries have only word and raw integer parameters.
                args.bytes()
                    .map(|byte| match byte {
                        b'b' => true,
                        b'v' | b'i' => false,
                        _ => panic!("unexpected worker argument convention: {abi}"),
                    })
                    .collect()
            } else {
                let mut matches = wire.as_ref().unwrap().defs.iter().filter(|d| d.id == id);
                let def = matches.next().expect("missing wire definition");
                assert!(matches.next().is_none());
                def.entry_borrowed.clone()
            };
            Entry { id, entry_borrowed }
        })
        .collect()
}

impl SearchEvidence for Bundle {
    fn assert_search(&self, json: &str) {
        let packet: Bundle = serde_json::from_str(json).unwrap();
        assert_eq!(packet.bytes, self.bytes);
        assert_eq!(packet.candidate, self.candidate);
        if !self.candidate {
            let wire = reference::bundle_from_slice(packet.bytes.as_bytes()).unwrap();
            wire.assert_search(&packet.bytes);
            return;
        }
        let image = serde_json::from_str(&packet.bytes).unwrap();
        let (entry, abi) = direct(&image, "Main.find");
        assert_eq!(abi, "ib_n", "the second argument must retain the tree loan");
        let mut peeks = 0;
        for block in entry["blocks"].as_array().unwrap() {
            for op in block["ops"].as_array().unwrap() {
                assert!(op.get("store").is_none());
                if op["call"][0] == "fai_data_peek" {
                    peeks += 1;
                }
            }
        }
        assert_eq!(peeks, 2, "both subtree cursors must be borrowed");
    }
}

impl WorkerEvidence for Bundle {
    fn assert_leaf_arrays(&self, encoded: &str) {
        let packet: Bundle = serde_json::from_str(encoded).unwrap();
        assert_eq!(packet.bytes, self.bytes);
        assert_eq!(packet.candidate, self.candidate);
        if !self.candidate {
            let wire = reference::bundle_from_slice(packet.bytes.as_bytes()).unwrap();
            wire.assert_leaf_arrays(&packet.bytes);
            return;
        }
        let image = serde_json::from_str(&packet.bytes).unwrap();
        let has_free =
            |name| {
                let (entry, _) = direct(&image, name);
                entry["blocks"].as_array().unwrap().iter().any(|b| {
                    b["ops"].as_array().unwrap().iter().any(|op| op["call"][0] == "fai_free")
                })
            };
        assert!(has_free("Main.units"));
        assert!(has_free("Main.characters"));
        assert!(has_free("Main.floats"));
        assert!(!has_free("Main.integers"));
    }

    fn assert_nested(&self, json: &[u8]) {
        let packet: Bundle = serde_json::from_slice(json).unwrap();
        assert_eq!(packet.bytes, self.bytes);
        assert_eq!(packet.candidate, self.candidate);
        if !self.candidate {
            let bytes = packet.bytes.as_bytes();
            reference::bundle_from_slice(bytes).unwrap().assert_nested(bytes);
            return;
        }
        let image: Value = serde_json::from_str(&packet.bytes).unwrap();
        assert_eq!(image["concurrent"], true);
        let (main, _) = direct(&image, "Main.main");
        assert!(!main["blocks"].as_array().unwrap().is_empty());
        assert!(image["units"].as_array().unwrap().len() > 1);
    }
}

pub(crate) struct Built {
    pub(crate) bundle: Option<Bundle>,
    pub(crate) diagnostics: Vec<Diagnostic>,
}

pub(crate) fn build_run_bundle(db: &dyn Db, file: SourceFile) -> Built {
    let (input, scope) = request(db, file, "worker");
    let (bytes, candidate) = match replay_file(&input, "json") {
        Some(file) => (fs::read_to_string(file).unwrap(), true),
        None => {
            let result = reference::build_run_bundle(db, file);
            let Some(wire) = result.bundle else {
                return Built { bundle: None, diagnostics: result.diagnostics };
            };
            (serde_json::to_string(&wire).unwrap(), false)
        }
    };
    let test = test_name();
    let defs = entries(&test, &bytes, candidate);
    let bundle = Bundle { input, scope, bytes, candidate, defs };
    if matches!(test.as_str(), MEMBER | PACKAGES) {
        // These tests only inspect definitions; their siblings exercise the inputs.
        receipt(&bundle, None, false);
    }
    Built { bundle: Some(bundle), diagnostics: Vec::new() }
}

pub(crate) fn bundle_from_slice(raw: &[u8]) -> Result<Bundle, serde_json::Error> {
    serde_json::from_slice(raw)
}

fn receipt(packet: &Bundle, exit: Option<i32>, fault: bool) {
    let mut record = json!({
        "test": test_name(), "input": packet.input, "scope": packet.scope,
        "image": packet.candidate.then(|| digest(packet.bytes.as_bytes())),
    });
    if let Some(status) = exit {
        record["exit"] = json!(status);
    }
    if fault {
        record["fault"] = json!(true);
    }
    if test_name() == PACKAGES {
        let distinct =
            packet.defs.iter().map(|d| &d.id.module).collect::<std::collections::BTreeSet<_>>();
        record["dependencyModules"] = json!([packet.defs.len(), distinct.len()]);
    } else if !packet.defs.is_empty() {
        record["entries"] = json!(packet.defs);
    }
    super::receipt(record);
}

pub(crate) fn jit_run_bundle(packet: &Bundle) -> i32 {
    assert_eq!(packet.defs, entries(&test_name(), &packet.bytes, packet.candidate));
    let bytes = packet.bytes.as_bytes();
    let file = replay_file(&packet.input, "json");
    assert_eq!(packet.candidate, file.is_some());
    if let Some(path) = file {
        assert_eq!(fs::read(path).unwrap(), bytes);
    }
    if matches!(
        std::thread::current().name(),
        Some(
            "bytes_faults::byte_fault_worker"
                | "generated_loop_facts::invalid_generated_worker_child"
        )
    ) {
        receipt(packet, None, true);
    }
    let exit = if packet.candidate {
        TestImage::prepare(bytes).unwrap().run()
    } else {
        let bundle = reference::bundle_from_slice(bytes).unwrap();
        reference::jit_run_bundle(&bundle)
    };
    receipt(packet, Some(exit), false);
    exit
}
