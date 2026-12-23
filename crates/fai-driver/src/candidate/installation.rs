//! Check the private compiler, adapter, host and SDK as one relocatable unit.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};

use serde::Deserialize;
use sha2::{Digest, Sha256};

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Manifest {
    schema_version: u32,
    target: String,
    host_tool_build_id: String,
    client: String,
    sources: String,
    compiler: String,
    adapter: String,
    sdk: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Sdk {
    schema_version: u32,
    runtime_abi_version: u32,
    compiler: Issuer,
    native_flags: Vec<String>,
    archive: String,
    files: BTreeMap<String, String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Issuer {
    target: String,
    tool_build_id: String,
    native_libraries: Vec<String>,
}

pub(crate) struct Installation {
    pub(crate) identity: String,
    pub(crate) sources: String,
    pub(crate) compiler_digest: String,
    pub(crate) adapter_digest: String,
    pub(crate) sdk_digest: String,
    pub(crate) compiler: PathBuf,
    pub(super) adapter: PathBuf,
    pub(super) sdk: PathBuf,
    pub(super) flags: Vec<String>,
    pub(super) target: String,
}

fn regular(path: &Path) -> Result<(), String> {
    if !path.symlink_metadata().is_ok_and(|m| m.is_file()) {
        return Err(format!("missing regular file {}", path.display()));
    }
    Ok(())
}

fn verified_file(path: &Path, digest: &str) -> Result<(), String> {
    regular(path)?;
    let mut file = fs::File::open(path).map_err(|e| e.to_string())?;
    let mut hash = Sha256::new();
    io::copy(&mut file, &mut hash).map_err(|e| e.to_string())?;
    if format!("{:x}", hash.finalize()) != digest {
        return Err(format!("checksum mismatch for {}", path.display()));
    }
    Ok(())
}

fn relative(name: &str) -> Result<&Path, String> {
    if name.is_empty()
        || name.contains('\\')
        || name.contains(':')
        || name.split('/').any(|s| s.is_empty() || s == "." || s == "..")
        || !Path::new(name).components().all(|part| matches!(part, Component::Normal(_)))
    {
        return Err("invalid relative SDK path".into());
    }
    Ok(Path::new(name))
}

fn read(path: &Path) -> Result<Vec<u8>, String> {
    regular(path)?;
    let mut data = Vec::new();
    fs::File::open(path)
        .and_then(|file| file.take((1 << 20) + 1).read_to_end(&mut data))
        .map_err(|e| format!("{}: {e}", path.display()))?;
    if data.len() > 1 << 20 {
        return Err("oversized compiler inventory".into());
    }
    Ok(data)
}

fn directory(path: &Path) -> Result<(), String> {
    if !path.symlink_metadata().is_ok_and(|meta| meta.is_dir()) {
        return Err(format!("expected a directory at {}", path.display()));
    }
    Ok(())
}

fn verify_tree(root: &Path, expected: &BTreeMap<String, String>) -> Result<(), String> {
    directory(root)?;
    let mut pending = vec![root.to_path_buf()];
    let mut found = BTreeSet::new();
    while let Some(parent) = pending.pop() {
        for item in fs::read_dir(parent).map_err(|e| e.to_string())? {
            let item = item.map_err(|e| e.to_string())?;
            let kind = item.file_type().map_err(|e| e.to_string())?;
            let path = item.path();
            if kind.is_dir() {
                pending.push(path);
                continue;
            }
            if !kind.is_file() {
                return Err(format!("unexpected SDK entry {}", path.display()));
            }
            let label = path
                .strip_prefix(root)
                .ok()
                .and_then(Path::to_str)
                .ok_or("invalid SDK filename")?
                .replace(std::path::MAIN_SEPARATOR, "/");
            if label == "manifest.json" {
                continue;
            }
            relative(&label)?;
            let digest =
                expected.get(&label).ok_or_else(|| format!("undeclared SDK input {label}"))?;
            verified_file(&path, digest)?;
            found.insert(label);
        }
    }
    if found.len() != expected.len() {
        return Err("missing SDK input".into());
    }
    Ok(())
}

impl Installation {
    pub(super) fn open(root: &Path) -> Result<Self, String> {
        directory(root)?;
        directory(&root.join("bin"))?;
        let raw = read(&root.join("candidate.json"))?;
        let manifest: Manifest = serde_json::from_slice(&raw).map_err(|e| e.to_string())?;
        if manifest.schema_version != 1
            || manifest.target != env!("FAI_TOOL_TARGET")
            || manifest.host_tool_build_id != crate::TOOL_BUILD_ID
            || manifest.sources.len() != 64
            || !manifest.sources.bytes().all(|c| c.is_ascii_hexdigit())
        {
            return Err("incompatible compiler version, target or host".into());
        }
        let tools = root.join("libexec");
        directory(&tools)?;
        let suffix = std::env::consts::EXE_SUFFIX;
        verified_file(&root.join("bin").join(format!("fai{suffix}")), &manifest.client)?;
        let compiler = tools.join(format!("fai-compiler{suffix}"));
        let adapter = tools.join(format!("fai-clif-adapter{suffix}"));
        verified_file(&compiler, &manifest.compiler)?;
        verified_file(&adapter, &manifest.adapter)?;
        let sdk = root.join("sdk");
        let metadata = read(&sdk.join("manifest.json"))?;
        if format!("{:x}", Sha256::digest(&metadata)) != manifest.sdk {
            return Err("runtime SDK identity mismatch".into());
        }
        let kit: Sdk = serde_json::from_slice(&metadata).map_err(|e| e.to_string())?;
        let archive =
            if cfg!(target_env = "msvc") { "fai_runtime.lib" } else { "libfai_runtime.a" };
        if kit.schema_version != 1
            || kit.runtime_abi_version != 1
            || kit.compiler.target != manifest.target
            || kit.compiler.tool_build_id != crate::TOOL_BUILD_ID
            || kit.archive != archive
            || !kit.files.contains_key(&format!("lib/{archive}"))
            || !kit.files.contains_key("std/core/Prelude.fai")
            || !kit.files.contains_key("runtime-abi.json")
            || kit
                .compiler
                .native_libraries
                .iter()
                .any(|n| !kit.files.contains_key(&format!("lib/{n}")))
        {
            return Err("incompatible or incomplete runtime SDK".into());
        }
        verify_tree(&sdk, &kit.files)?;
        Ok(Self {
            identity: format!("{:x}", Sha256::digest(&raw)),
            sources: manifest.sources,
            compiler_digest: manifest.compiler,
            adapter_digest: manifest.adapter,
            sdk_digest: manifest.sdk,
            compiler,
            adapter,
            sdk,
            flags: kit.native_flags,
            target: manifest.target,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_parent_components() {
        assert!(relative("lib/../runtime.a").is_err());
    }

    #[test]
    fn rejects_foreign_drive_components() {
        assert!(relative("C:\\sdk\\file").is_err());
    }

    #[test]
    fn accepts_nested_sources() {
        assert_eq!(relative("std/core/Prelude.fai").unwrap(), Path::new("std/core/Prelude.fai"));
    }

    #[test]
    fn altered_tool_is_rejected() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("adapter");
        fs::write(&path, "original").unwrap();
        let hash = format!("{:x}", Sha256::digest(b"original"));
        verified_file(&path, &hash).unwrap();
        fs::write(&path, "replaced").unwrap();
        assert!(verified_file(&path, &hash).is_err());
    }

    #[test]
    fn undeclared_sdk_file_is_rejected() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("library"), b"other").unwrap();
        assert!(verify_tree(root.path(), &BTreeMap::new()).unwrap_err().contains("undeclared"));
    }

    #[test]
    fn missing_sdk_file_is_rejected() {
        let root = tempfile::tempdir().unwrap();
        let files = BTreeMap::from([("prelude".to_owned(), "0".repeat(64))]);
        assert!(verify_tree(root.path(), &files).unwrap_err().contains("missing"));
    }

    #[cfg(unix)]
    #[test]
    fn linked_sdk_directory_is_rejected() {
        let root = tempfile::tempdir().unwrap();
        let more = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(more.path(), root.path().join("lib")).unwrap();
        assert!(verify_tree(root.path(), &BTreeMap::new()).unwrap_err().contains("unexpected"));
    }
}
