//! Tie each reported compiler, runtime and guard to its retained bytes.

use std::collections::BTreeSet;

use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{Error, Files, Step, hex, require};

const HOST: &str = "x86_64-unknown-linux-gnu";
const RUNTIME: &str = "lib/libfai_runtime.a";

fn digest<'a>(files: &'a Files<'_>, name: &str) -> Result<&'a str, Error> {
    let file = files.artifact(name)?;
    require(!file.gzip && file.bytes > 0, format!("invalid retained tool {name}"))?;
    Ok(&file.sha256)
}

fn sdk(files: &Files<'_>, root: &str, sha: &Value, counters: bool) -> Result<Value, Error> {
    let path = format!("{root}/manifest.json");
    let sdk = files.json(&path)?;
    require(
        *sha == digest(files, &path)?
            && sdk["schemaVersion"] == 1
            && sdk["runtimeAbiVersion"] == 1
            && sdk["compiler"]["target"] == HOST
            && sdk["allocationCounters"] == counters,
        "incompatible benchmark SDK",
    )?;
    let inventory =
        sdk["files"].as_object().ok_or_else(|| Error("missing SDK inventory".into()))?;
    for name in [RUNTIME, "std/core/Prelude.fai", "runtime-abi.json"] {
        require(inventory.contains_key(name), format!("missing SDK component {name}"))?;
    }
    for (name, hash) in inventory {
        require(
            *hash == digest(files, &format!("{root}/{name}"))?,
            format!("SDK digest mismatch: {name}"),
        )?;
    }
    Ok(sdk)
}

pub(super) fn kit(files: &Files<'_>, role: &str) -> Result<Value, Error> {
    let guarded = role == "guards";
    let root = format!("tools/{role}/kit");
    let receipt = files.json(&format!("tools/{role}/build.json"))?;
    let info = &receipt["compiler"];
    let proof = &receipt["proof"];
    let manifest = format!("{root}/candidate.json");
    let kit = files.json(&manifest)?;
    let components = &info["selfHosted"];
    let sdk = sdk(files, &format!("{root}/sdk"), &kit["sdk"], guarded)?;
    let issuer = &sdk["compiler"];
    require(
        info["schemaVersion"] == 1
            && kit["schemaVersion"] == 1
            && info["target"] == HOST
            && kit["target"] == HOST
            && info["version"].is_string()
            && info["profile"] == if guarded { "ci" } else { "release" }
            && info["debugAssertions"] == guarded
            && ["profile", "version", "debugAssertions"].iter().all(|k| info[k] == issuer[k])
            && info["sourceId"].as_str().is_some_and(|s| hex(s, &[64]))
            && info["sourceId"] == kit["sources"]
            && info["toolBuildId"] == digest(files, &manifest)?
            && info["backendBuildId"] == info["toolBuildId"]
            && issuer["toolBuildId"].is_string()
            && issuer["toolBuildId"] == kit["hostToolBuildId"]
            && kit["client"] == digest(files, &format!("{root}/bin/fai"))?
            && kit["adapter"] == digest(files, &format!("{root}/libexec/fai-clif-adapter"))?
            && kit["compiler"] == digest(files, &format!("{root}/libexec/fai-compiler"))?
            && kit["sdk"] == components["sdkSha256"]
            && kit["adapter"] == components["adapterSha256"]
            && kit["compiler"] == components["compilerSha256"]
            && proof["second"] == kit["compiler"]
            && (guarded || proof["third"] == kit["compiler"]),
        format!("inconsistent self-hosted {role} installation"),
    )?;
    Ok(info.clone())
}

/// The compiler is identical to the timing kit, but the measured binaries
/// link to an independently fingerprinted runtime with allocation accounting.
pub(super) fn allocation_id(files: &Files<'_>, metadata: &Value) -> Result<String, Error> {
    let receipt = files.json("tools/allocation/build.json")?;
    let id = &receipt["sdk"];
    let mut measured = sdk(files, "tools/allocation/sdk", id, true)?;
    let mut normal = files.json("tools/timing/kit/sdk/manifest.json")?;
    require(
        receipt["compiler"] == metadata["compiler"]
            && *id == metadata["sdk"]
            && normal["files"][RUNTIME] != measured["files"][RUNTIME],
        "incorrect allocation SDK identity",
    )?;
    for data in [&mut normal, &mut measured] {
        data["allocationCounters"] = Value::Null;
        data["files"][RUNTIME] = Value::Null;
        data["compiler"]["toolBuildId"] = Value::Null;
        data["compiler"]["backendBuildId"] = Value::Null;
    }
    require(normal == measured, "allocation SDK changed other inputs")?;
    let compiler = &receipt["compiler"]["toolBuildId"];
    let key =
        format!("{}:{}", compiler.as_str().unwrap_or_default(), id.as_str().unwrap_or_default());
    Ok(format!("{:x}", Sha256::digest(key.as_bytes())))
}

pub(super) fn ownership(files: &Files<'_>, step: &Step) -> Result<(), Error> {
    let row = files.json(&step.stdout)?;
    let events = row["events"].as_array().ok_or_else(|| Error("missing ownership cases".into()))?;
    let total = events.len() as u64;
    let root = &step.artifacts;
    require(
        total > 0
            && step.passed == Some(total)
            && row["schemaVersion"] == 2
            && row["ok"] == true
            && row["focused"] == false
            && row["summary"]["filteredOut"] == 0
            && row["summary"]["named"] == total
            && row["total"] == total
            && row["passed"] == total
            && row["config"] == serde_json::json!({"seed":42,"trials":128,"maxSize":100})
            && files.artifact(&format!("{root}/measure"))?.bytes > 0
            && files.artifact(&step.stdout)?.blake3
                == files.artifact(&format!("{root}/tests.json"))?.blake3,
        "ownership guard result does not match its log",
    )?;
    // A complete run accounts for every named declaration, including generated
    // properties. Match the same file, line, column and title as the test runner.
    let mut expected = BTreeSet::new();
    let prefix = format!("{root}/tests/");
    for path in files.index.keys().filter(|p| p.starts_with(&prefix) && p.ends_with(".fai")) {
        let source = path.strip_prefix(&format!("{root}/")).unwrap();
        for (i, line) in files.text(path)?.lines().enumerate() {
            let text = line.trim_start();
            if let Some(rest) =
                text.strip_prefix("Test.test ").or_else(|| text.strip_prefix("Test.property "))
            {
                let title = serde_json::Deserializer::from_str(rest)
                    .into_iter::<String>()
                    .next()
                    .ok_or_else(|| Error("missing Fai test name".into()))??;
                expected.insert((
                    source,
                    (i + 1) as u64,
                    (line.len() - text.len() + 1) as u64,
                    title,
                ));
            }
        }
    }
    for case in events {
        let title = case["path"].as_array().and_then(|p| p.last()).and_then(Value::as_str);
        require(
            case["status"] == "passed"
                && case["kind"] == "test"
                && case["source"]["origin"] == "user"
                && expected.remove(&(
                    case["source"]["file"].as_str().unwrap_or_default(),
                    case["location"]["line"].as_u64().unwrap_or_default(),
                    case["location"]["column"].as_u64().unwrap_or_default(),
                    title.unwrap_or_default().to_owned(),
                )),
            "invalid, missing or duplicate ownership guard result",
        )?;
    }
    require(expected.is_empty(), "unexecuted ownership guard declarations")
}
