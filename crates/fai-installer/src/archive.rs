//! Extract verified launcher and compiler archives into a fresh staging directory.

use std::{
    collections::BTreeSet,
    io::{Read, Write},
    path::Path,
};

use fai_toolchain::{Result, TargetRelease, file_digest, invalid};
use serde_json::Value;

const MAX_FILES: usize = 1024;
const MAX_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// Select the archive layout from the verified release, including legacy toolchains.
pub fn extract_compiler(archive: &Path, destination: &Path, target: &TargetRelease) -> Result<()> {
    let info = target.build_info.get("selfHosted").map(|_| &target.build_info);
    unpack(archive, destination, cfg!(windows), &target.compiler.executable_sha256, info)
}

/// Unpack a stand-alone native launcher.
pub fn extract(archive: &Path, destination: &Path, windows: bool, expected: &str) -> Result<()> {
    unpack(archive, destination, windows, expected, None)
}

// Only ordinary ASCII library names and standard module paths occur in an
// SDK. Forbid drive names, separators within a segment, special components,
// and the Windows device aliases even on a Unix extraction host.
fn sdk_member(name: &str) -> bool {
    fn component(part: &str) -> bool {
        if !part.starts_with(|ch: char| ch.is_ascii_alphanumeric())
            || part.ends_with('.')
            || !part.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        {
            return false;
        }
        let stem = part.split('.').next().unwrap_or_default().to_ascii_uppercase();
        !matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
            && !(stem.len() == 4
                && (stem.starts_with("COM") || stem.starts_with("LPT"))
                && stem.as_bytes()[3].is_ascii_digit())
    }
    if matches!(name, "sdk/manifest.json" | "sdk/runtime-abi.json") {
        return true;
    }
    if let Some(lib) = name.strip_prefix("sdk/lib/") {
        return component(lib) && (lib.ends_with(".lib") || lib.ends_with(".a"));
    }
    name.strip_prefix("sdk/std/")
        .is_some_and(|path| path.ends_with(".fai") && path.split('/').all(component))
}

fn unpack(
    archive: &Path,
    destination: &Path,
    windows: bool,
    expected: &str,
    info: Option<&Value>,
) -> Result<()> {
    std::fs::create_dir_all(destination.join("bin"))?;
    let executable = if windows { "bin/fai.exe" } else { "bin/fai" };
    let programs = if windows {
        ["libexec/fai-compiler.exe", "libexec/fai-clif-adapter.exe"]
    } else {
        ["libexec/fai-compiler", "libexec/fai-clif-adapter"]
    };
    let mut seen = BTreeSet::new();
    let mut remaining = MAX_BYTES;
    let mut write = |name: &str, size: u64, reader: &mut dyn Read| -> Result<()> {
        let kit = info.is_some()
            && (name == "candidate.json" || programs.contains(&name) || sdk_member(name));
        if !kit && !matches!(name, "LICENSE" | "metadata.json") && name != executable {
            return Err(invalid(format!("unexpected archive member: {name}")));
        }
        if !seen.insert(name.to_owned()) || seen.len() > MAX_FILES || size > remaining {
            return Err(invalid("duplicate or oversized archive member"));
        }
        remaining -= size;
        let runnable = name == executable || programs.contains(&name);
        if !runnable && !name.starts_with("sdk/lib/") && size > 8 * 1024 * 1024 {
            return Err(invalid("archive metadata exceeds the size limit"));
        }
        let path = destination.join(name);
        std::fs::create_dir_all(path.parent().ok_or_else(|| invalid("missing archive parent"))?)?;
        let mut output = std::fs::OpenOptions::new().create_new(true).write(true).open(path)?;
        if std::io::copy(&mut reader.take(size + 1), &mut output)? != size {
            return Err(invalid("archive member size mismatch"));
        }
        output.flush()?;
        #[cfg(unix)]
        if runnable {
            use std::os::unix::fs::PermissionsExt;
            output.set_permissions(std::fs::Permissions::from_mode(0o755))?;
        }
        output.sync_all()?;
        Ok(())
    };
    if windows {
        let mut zip = zip::ZipArchive::new(std::fs::File::open(archive)?)
            .map_err(|error| invalid(error.to_string()))?;
        if zip.len() > MAX_FILES {
            return Err(invalid("too many archive members"));
        }
        for index in 0..zip.len() {
            let mut entry = zip.by_index(index).map_err(|error| invalid(error.to_string()))?;
            if entry.is_dir()
                || entry
                    .unix_mode()
                    .is_some_and(|mode| mode & 0o170000 != 0 && mode & 0o170000 != 0o100000)
            {
                return Err(invalid("release archive contains a non-regular file"));
            }
            let name = entry.name().to_owned();
            write(&name, entry.size(), &mut entry)?;
        }
    } else {
        let gzip = flate2::read::GzDecoder::new(std::fs::File::open(archive)?);
        let mut tar = tar::Archive::new(gzip);
        for entry in tar.entries()? {
            let mut entry = entry?;
            if !entry.header().entry_type().is_file() {
                return Err(invalid("release archive contains a non-regular file"));
            }
            let path = entry.path_bytes();
            let name = std::str::from_utf8(&path)
                .map_err(|_| invalid("archive path is not UTF-8"))?
                .to_owned();
            write(&name, entry.size(), &mut entry)?;
        }
    }
    let mut required =
        BTreeSet::from([executable.to_owned(), "LICENSE".to_owned(), "metadata.json".to_owned()]);
    if file_digest(&destination.join(executable))? != expected {
        return Err(invalid("extracted executable checksum mismatch"));
    }
    if let Some(info) = info {
        let kit = &info["selfHosted"];
        for (name, digest) in [
            ("candidate.json", &info["toolBuildId"]),
            (programs[0], &kit["compilerSha256"]),
            (programs[1], &kit["adapterSha256"]),
            ("sdk/manifest.json", &kit["sdkSha256"]),
        ] {
            required.insert(name.to_owned());
            if digest.as_str() != Some(&file_digest(&destination.join(name))?) {
                return Err(invalid(format!("compiler component checksum mismatch: {name}")));
            }
        }
        // Only the authenticated SDK inventory may extend the exact member set.
        let sdk: Value =
            serde_json::from_slice(&std::fs::read(destination.join("sdk/manifest.json"))?)?;
        let files = sdk["files"].as_object().ok_or_else(|| invalid("invalid SDK inventory"))?;
        let archive = if windows { "fai_runtime.lib" } else { "libfai_runtime.a" };
        if sdk["schemaVersion"] != 1
            || sdk["runtimeAbiVersion"] != 1
            || sdk["archive"] != archive
            || !files.contains_key(&format!("lib/{archive}"))
            || !files.contains_key("std/core/Prelude.fai")
            || !files.contains_key("runtime-abi.json")
        {
            return Err(invalid("incomplete or incompatible runtime SDK"));
        }
        for (relative, digest) in files {
            let name = format!("sdk/{relative}");
            if !seen.contains(&name)
                || !required.insert(name.clone())
                || digest.as_str() != Some(&file_digest(&destination.join(&name))?)
            {
                return Err(invalid(format!("missing or damaged SDK file: {name}")));
            }
        }
    }
    if seen != required {
        return Err(invalid("incomplete or unexpected release archive members"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use fai_toolchain::digest;
    use serde_json::json;

    fn tar_fixture(
        extra: Option<(&str, tar::EntryType)>,
    ) -> (tempfile::TempDir, std::path::PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("compiler.tar.gz");
        let gzip = flate2::write::GzEncoder::new(
            std::fs::File::create(&path).unwrap(),
            flate2::Compression::default(),
        );
        let mut archive = tar::Builder::new(gzip);
        let mut append = |name: &str, kind, bytes: &[u8]| {
            let mut header = tar::Header::new_gnu();
            header.as_mut_bytes()[..name.len()].copy_from_slice(name.as_bytes());
            header.set_entry_type(kind);
            header.set_size(bytes.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            archive.append(&header, bytes).unwrap();
        };
        append("bin/fai", tar::EntryType::Regular, b"compiler");
        append("metadata.json", tar::EntryType::Regular, b"{}");
        append("LICENSE", tar::EntryType::Regular, b"license");
        if let Some((name, kind)) = extra {
            append(name, kind, b"");
        }
        archive.into_inner().unwrap().finish().unwrap();
        (root, path)
    }

    #[test]
    fn valid_archive_extracts_only_declared_files() {
        let (root, archive) = tar_fixture(None);
        let destination = root.path().join("out");
        extract(&archive, &destination, false, &fai_toolchain::digest(b"compiler")).unwrap();
        assert_eq!(std::fs::read(destination.join("bin/fai")).unwrap(), b"compiler");
    }

    #[test]
    fn parent_paths_are_rejected_before_writing_outside_staging() {
        let (root, archive) = tar_fixture(Some(("../outside", tar::EntryType::Regular)));
        assert!(
            extract(&archive, &root.path().join("out"), false, &fai_toolchain::digest(b"compiler"))
                .is_err()
        );
        assert!(!root.path().join("outside").exists());
    }

    #[test]
    fn duplicate_executables_are_rejected() {
        let (root, archive) = tar_fixture(Some(("bin/fai", tar::EntryType::Regular)));
        assert!(
            extract(&archive, &root.path().join("out"), false, &fai_toolchain::digest(b"compiler"))
                .is_err()
        );
    }

    #[test]
    fn symbolic_links_are_rejected() {
        let (root, archive) = tar_fixture(Some(("link", tar::EntryType::Symlink)));
        assert!(
            extract(&archive, &root.path().join("out"), false, &fai_toolchain::digest(b"compiler"))
                .is_err()
        );
    }

    #[test]
    fn executable_checksum_is_checked_after_extraction() {
        let (root, archive) = tar_fixture(None);
        assert!(extract(&archive, &root.path().join("out"), false, &"0".repeat(64)).is_err());
    }

    fn zip_fixture(license_name: &str) -> (tempfile::TempDir, std::path::PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("compiler.zip");
        let mut archive = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
        let options = zip::write::SimpleFileOptions::default().unix_permissions(0o755);
        archive.start_file("bin/fai.exe", options).unwrap();
        archive.write_all(b"compiler").unwrap();
        archive.start_file("metadata.json", options).unwrap();
        archive.write_all(b"{}").unwrap();
        archive.start_file(license_name, options).unwrap();
        archive.write_all(b"license").unwrap();
        archive.finish().unwrap();
        (root, path)
    }

    #[test]
    fn windows_zip_is_extracted_with_the_executable_identity_intact() {
        let (root, archive) = zip_fixture("LICENSE");
        let destination = root.path().join("out");
        extract(&archive, &destination, true, &fai_toolchain::digest(b"compiler")).unwrap();
        assert_eq!(std::fs::read(destination.join("bin/fai.exe")).unwrap(), b"compiler");
    }

    #[test]
    fn windows_zip_paths_cannot_escape_staging() {
        let (root, archive) = zip_fixture("../outside");
        assert!(
            extract(&archive, &root.path().join("out"), true, &fai_toolchain::digest(b"compiler"))
                .is_err()
        );
        assert!(!root.path().join("outside").exists());
    }

    fn kit() -> (Value, Vec<(&'static str, Vec<u8>)>) {
        let sdk = serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "runtimeAbiVersion": 1,
            "archive": "fai_runtime.lib",
            "files": {
                "std/core/Prelude.fai": digest(b"prelude"),
                "lib/fai_runtime.lib": digest(b"runtime"),
                "runtime-abi.json": digest(b"abi"),
            }
        }))
        .unwrap();
        let info = json!({
            "toolBuildId": digest(b"manifest"),
            "selfHosted": {
                "compilerSha256": digest(b"compiler"),
                "adapterSha256": digest(b"adapter"),
                "sdkSha256": digest(&sdk),
            }
        });
        let files = vec![
            ("bin/fai.exe", b"host".to_vec()),
            ("metadata.json", b"metadata".to_vec()),
            ("LICENSE", b"license".to_vec()),
            ("candidate.json", b"manifest".to_vec()),
            ("libexec/fai-compiler.exe", b"compiler".to_vec()),
            ("libexec/fai-clif-adapter.exe", b"adapter".to_vec()),
            ("sdk/manifest.json", sdk),
            ("sdk/std/core/Prelude.fai", b"prelude".to_vec()),
            ("sdk/lib/fai_runtime.lib", b"runtime".to_vec()),
            ("sdk/runtime-abi.json", b"abi".to_vec()),
        ];
        (info, files)
    }

    fn open_kit(info: Option<&Value>, files: Vec<(&str, Vec<u8>)>) -> Result<tempfile::TempDir> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("kit.zip");
        let mut archive = zip::ZipWriter::new(std::fs::File::create(&path)?);
        for (name, bytes) in files {
            archive.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
            archive.write_all(&bytes)?;
        }
        archive.finish().unwrap();
        unpack(&path, &root.path().join("out"), true, &digest(b"host"), info)?;
        Ok(root)
    }

    #[test]
    fn complete_kit_relocates_its_worker_and_sdk() {
        let (info, files) = kit();
        let root = open_kit(Some(&info), files).unwrap();
        assert_eq!(
            std::fs::read(root.path().join("out/libexec/fai-compiler.exe")).unwrap(),
            b"compiler"
        );
        assert_eq!(
            std::fs::read(root.path().join("out/sdk/lib/fai_runtime.lib")).unwrap(),
            b"runtime"
        );
    }

    #[test]
    fn legacy_archives_cannot_install_a_worker() {
        let (_, files) = kit();
        assert!(open_kit(None, files).is_err());
    }

    #[test]
    fn adapter_is_checked_against_the_release_identity() {
        let (mut info, files) = kit();
        info["selfHosted"]["adapterSha256"] = json!(digest(b"another adapter"));
        assert!(open_kit(Some(&info), files).unwrap_err().to_string().contains("fai-clif-adapter"));
    }

    #[test]
    fn every_sdk_source_is_checked_against_its_inventory() {
        let (info, mut files) = kit();
        files.iter_mut().find(|(name, _)| name.ends_with("Prelude.fai")).unwrap().1.push(0);
        assert!(open_kit(Some(&info), files).unwrap_err().to_string().contains("Prelude.fai"));
    }

    #[test]
    fn missing_runtime_is_rejected_before_launching_the_client() {
        let (info, mut files) = kit();
        files.retain(|(name, _)| !name.ends_with("fai_runtime.lib"));
        assert!(open_kit(Some(&info), files).unwrap_err().to_string().contains("runtime.lib"));
    }

    #[test]
    fn undeclared_standard_modules_are_rejected() {
        let (info, mut files) = kit();
        files.push(("sdk/std/Extra.fai", vec![]));
        assert!(open_kit(Some(&info), files).is_err());
    }

    #[test]
    fn sdk_paths_cannot_leave_their_directory() {
        assert!(!sdk_member("sdk/std/../../Outside.fai"));
    }

    #[test]
    fn sdk_paths_cannot_use_windows_device_names() {
        assert!(!sdk_member("sdk/lib/COM1.lib"));
    }

    #[test]
    fn sdk_paths_cannot_use_windows_alternate_data_streams() {
        assert!(!sdk_member("sdk/std/Prelude.fai:other.fai"));
    }

    #[test]
    fn sdk_paths_cannot_use_backslash_components() {
        assert!(!sdk_member("sdk/std/..\\Outside.fai"));
    }
}
