//! Builds the Fai runtime as a static archive and records its path so the driver
//! can embed it (via `include_bytes!`) and link it into AOT executables.
//!
//! `fai-runtime` has a few native dependencies (the M:N scheduler's stackful
//! coroutines, work-stealing deques, and IO reactor), so a single `$RUSTC`
//! invocation can no longer produce the archive. Instead a **nested `cargo`**
//! build compiles the crate as a `staticlib` (which bundles its Rust
//! dependencies into the one archive) into a **private target directory** under
//! `OUT_DIR` — a directory distinct from the outer build's, so its build lock
//! never deadlocks against the `cargo` invocation running this script. The same
//! `cargo rustc` invocation reports, via `--print native-static-libs`, the system
//! libraries the archive must be linked against on this host; the driver passes
//! those to the platform linker instead of hard-coding a set.
//!
//! The archive is always optimized (the release profile), but its
//! `debug_assertions` is set to match the profile building the driver: the
//! runtime's leak counters are compiled in only under `debug_assertions`, so
//! mirroring it keeps the native executables' end-of-run leak check working under
//! `cargo test` while a release/bench build links a counter-free (faster)
//! runtime. Cargo exposes the driver's setting as `CARGO_CFG_DEBUG_ASSERTIONS`.
//! The optional `allocation-stats` feature is forwarded independently, so an
//! optimized diagnostic build can account for allocations without debug assertions.

use std::path::{Path, PathBuf};
use std::process::Command;

mod build_identity;
mod tool_identity;

fn main() {
    let manifest = std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR");
    let runtime_dir = Path::new(&manifest).join("../fai-runtime");
    let runtime_manifest = runtime_dir.join("Cargo.toml");
    let out_dir = std::env::var("OUT_DIR").expect("OUT_DIR");
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let target = std::env::var("TARGET").expect("Cargo target");
    if std::env::var_os("CARGO_FEATURE_RUST_REFERENCE").is_some() {
        let build_id = compiler_build_id(&Path::new(&manifest).join("../.."));
        println!("cargo:rustc-env=FAI_COMPILER_BUILD_ID={build_id}");
    }
    tool_metadata(&Path::new(&manifest).join("../.."));

    // A private target directory for the nested build, so its lock is independent
    // of the outer `cargo`'s lock on the shared target dir (a nested build into the
    // same directory would deadlock).
    let nested_target = Path::new(&out_dir).join("runtime-archive");

    // Match the archive's debug assertions to the driver's. Cargo sets
    // CARGO_CFG_DEBUG_ASSERTIONS iff the crate being built (the driver) has them on
    // (debug/test); it is absent for a release/bench build. The archive is always
    // built with the optimized release profile; only `debug-assertions` flips.
    let debug_assertions = std::env::var_os("CARGO_CFG_DEBUG_ASSERTIONS").is_some();

    let mut cmd = Command::new(&cargo);
    cmd.arg("rustc").arg("--locked").arg("--target").arg(&target);
    if std::env::var_os("CARGO_FEATURE_ALLOCATION_STATS").is_some() {
        cmd.args(["--features", "allocation-stats"]);
    }
    cmd.arg("--manifest-path")
        .arg(&runtime_manifest)
        .arg("--lib")
        .arg("--crate-type")
        .arg("staticlib")
        .arg("--release")
        .arg("--target-dir")
        .arg(&nested_target)
        // Optimized, with debug-assertions mirroring the driver's profile.
        .env(
            "CARGO_PROFILE_RELEASE_DEBUG_ASSERTIONS",
            if debug_assertions { "true" } else { "false" },
        )
        // Force color off for the nested build: we parse the `native-static-libs`
        // note out of stderr, and a CI that sets `CARGO_TERM_COLOR=always` would
        // otherwise embed ANSI escapes in the library names, breaking the link.
        .env("CARGO_TERM_COLOR", "never")
        // Pass `--print native-static-libs` through to the final rustc so we learn
        // exactly which system libraries the archive needs on this host.
        .arg("--")
        .arg("--print")
        .arg("native-static-libs");

    let output = cmd.output().expect("failed to invoke cargo for the runtime archive");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "building the fai-runtime static archive failed:\n{stderr}");

    // Name the archive for the host linker's convention: MSVC's `link.exe`
    // consumes `.lib`, every other linker consumes `.a`. Cargo writes the staticlib
    // under `<target-dir>/release/`.
    let target = std::env::var("TARGET").unwrap_or_default();
    let archive_name = if target.contains("windows") && target.contains("msvc") {
        "fai_runtime.lib"
    } else {
        "libfai_runtime.a"
    };
    let archive = nested_target.join(&target).join("release").join(archive_name);
    assert!(
        archive.exists(),
        "the runtime archive was not produced at {}\n{stderr}",
        archive.display()
    );

    // rustc prints `note: native-static-libs: <libs>` to stderr. Capture the list
    // so the driver links the runtime with exactly what it needs on this platform
    // (e.g. `-lpthread -ldl -lm` on Linux, `-lSystem` on macOS, the CRT + Win32
    // import libs on Windows).
    let native_libs = stderr
        .lines()
        .find_map(|line| line.split_once("native-static-libs:"))
        .map(|(_, libs)| strip_ansi(libs.trim()))
        .unwrap_or_default();

    // The `native-static-libs` note lists library *names* but not their search
    // directories. A dependency that ships bundled import libraries — notably
    // `windows-targets` (pulled in on Windows by the scheduler's coroutine crate),
    // whose `windows.<ver>.lib` lives in the crate, not a system path — makes those
    // names unresolvable to the driver's own link step. Collect the
    // `rustc-link-search=native=` directories the dependency build scripts emitted
    // (recorded in cargo's per-crate `output` files) so the driver can pass them.
    let lib_dirs = collect_native_link_dirs(&nested_target.join(&target));
    let libraries = tool_identity::native_libraries(&native_libs, &lib_dirs);
    let mut embedded = String::from("const RUNTIME_LIBRARIES: &[(&str, &[u8])] = &[\n");
    for (name, path) in libraries {
        println!("cargo:rerun-if-changed={}", path.display());
        embedded.push_str(&format!(
            "({name:?}, include_bytes!({:?})),\n",
            path.to_str().expect("UTF-8 native library path")
        ));
    }
    embedded.push_str("];\n");
    std::fs::write(Path::new(&out_dir).join("runtime_libraries.rs"), embedded)
        .expect("write embedded native libraries");

    // Re-run when any runtime source, its manifest, or the lockfile changes (a
    // dependency bump or a new module must rebuild the archive).
    rerun_if_changed_recursively(&runtime_dir.join("src"));
    println!("cargo:rerun-if-changed={}", runtime_manifest.display());
    println!("cargo:rerun-if-changed={}", Path::new(&manifest).join("../../Cargo.lock").display());
    // Rebuild the archive if the driver's debug-assertions setting flips within a
    // profile (separate profiles already get separate out dirs).
    println!("cargo:rerun-if-env-changed=CARGO_CFG_DEBUG_ASSERTIONS");
    println!("cargo:rustc-env=FAI_RUNTIME_ARCHIVE={}", archive.display());
    println!("cargo:rustc-env=FAI_RUNTIME_NATIVE_LIBS={native_libs}");
}

/// The executable identity includes tooling outside the backend cache firewall.
fn tool_metadata(root: &Path) {
    let root = root.canonicalize().expect("workspace root");
    let files: Vec<_> = tool_identity::inputs(&root)
        .into_iter()
        .map(|path| {
            println!("cargo:rerun-if-changed={}", path.display());
            let name =
                path.strip_prefix(&root).expect("tool source").to_string_lossy().replace('\\', "/");
            (name, std::fs::read(path).expect("tool source content"))
        })
        .collect();
    let settings: Vec<_> = std::env::vars()
        .filter(|(name, _)| {
            name.starts_with("CARGO_CFG_")
                || name.starts_with("CARGO_FEATURE_")
                || name.starts_with("CARGO_PROFILE_")
                || name.starts_with("CARGO_TARGET_")
                || ["CC_", "CFLAGS_", "CXX_", "CXXFLAGS_", "AR_"]
                    .iter()
                    .any(|prefix| name.starts_with(prefix))
                || matches!(
                    name.as_str(),
                    "CARGO_ENCODED_RUSTFLAGS"
                        | "OPT_LEVEL"
                        | "PROFILE"
                        | "DEBUG"
                        | "TARGET"
                        | "HOST"
                        | "FAI_BUILD_PROFILE"
                        | "RUSTFLAGS"
                        | "RUSTUP_TOOLCHAIN"
                        | "RUSTC"
                        | "RUSTC_WRAPPER"
                        | "RUSTC_WORKSPACE_WRAPPER"
                        | "RUSTC_BOOTSTRAP"
                        | "CC"
                        | "CFLAGS"
                        | "CXX"
                        | "CXXFLAGS"
                        | "AR"
                        | "LDFLAGS"
                        | "SDKROOT"
                        | "DEVELOPER_DIR"
                        | "MACOSX_DEPLOYMENT_TARGET"
                        | "CARGO_BUILD_TARGET"
                        | "CARGO_BUILD_RUSTFLAGS"
                )
        })
        .collect();
    for (name, _) in &settings {
        println!("cargo:rerun-if-env-changed={name}");
    }
    for name in [
        "RUSTFLAGS",
        "RUSTUP_TOOLCHAIN",
        "RUSTC",
        "RUSTC_WRAPPER",
        "RUSTC_WORKSPACE_WRAPPER",
        "RUSTC_BOOTSTRAP",
        "CC",
        "CFLAGS",
        "CXX",
        "CXXFLAGS",
        "AR",
        "LDFLAGS",
        "SDKROOT",
        "DEVELOPER_DIR",
        "MACOSX_DEPLOYMENT_TARGET",
        "CARGO_BUILD_TARGET",
        "CARGO_BUILD_RUSTFLAGS",
    ] {
        println!("cargo:rerun-if-env-changed={name}");
    }
    for target in [std::env::var("TARGET").unwrap(), std::env::var("HOST").unwrap()] {
        for prefix in ["CC", "CFLAGS", "CXX", "CXXFLAGS", "AR"] {
            println!("cargo:rerun-if-env-changed={prefix}_{target}");
            println!("cargo:rerun-if-env-changed={prefix}_{}", target.replace('-', "_"));
        }
    }
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let output = Command::new(rustc).arg("-vV").output().expect("rustc version");
    assert!(output.status.success(), "rustc -vV failed");
    let version = String::from_utf8_lossy(&output.stdout);
    println!("cargo:rustc-env=FAI_TOOL_SOURCE_ID={}", tool_identity::source_id(&files));
    println!(
        "cargo:rustc-env=FAI_TOOL_BUILD_ID={}",
        build_identity::fingerprint(&files, &settings, &version)
    );
    println!("cargo:rustc-env=FAI_TOOL_TARGET={}", std::env::var("TARGET").unwrap());
    println!(
        "cargo:rustc-env=FAI_TOOL_PROFILE={}",
        std::env::var("FAI_BUILD_PROFILE").or_else(|_| std::env::var("PROFILE")).unwrap()
    );
    println!("cargo:rustc-env=FAI_TOOL_RUSTC={}", version.lines().next().unwrap_or("unknown"));
    println!("cargo:rerun-if-env-changed=FAI_BUILD_PROFILE");
    println!("cargo:rerun-if-env-changed=FAI_TOOL_INPUT_ID");
}

/// Fingerprints production compiler inputs. Relative names and contents keep
/// identical checkouts reproducible; Cargo watches directories for new modules.
fn compiler_build_id(root: &Path) -> String {
    let root = root.canonicalize().expect("workspace root");
    let mut paths =
        vec![root.join("Cargo.toml"), root.join("Cargo.lock"), root.join("rust-toolchain.toml")];
    for name in [
        "fai-span",
        "fai-diagnostics",
        "fai-db",
        "fai-syntax",
        "fai-resolve",
        "fai-types",
        "fai-core",
        "fai-rc",
        "fai-codegen",
        "fai-runtime",
        "fai-driver",
    ] {
        let directory = root.join("crates").join(name);
        paths.push(directory.join("Cargo.toml"));
        for file in ["build.rs", "build_identity.rs"] {
            let path = directory.join(file);
            if path.is_file() {
                paths.push(path);
            }
        }
        collect_sources(&directory.join("src"), "rs", &mut paths);
    }
    collect_sources(&root.join("std"), "fai", &mut paths);
    let files: Vec<_> = paths
        .iter()
        .map(|path| {
            println!("cargo:rerun-if-changed={}", path.display());
            let name = path
                .strip_prefix(&root)
                .expect("workspace source")
                .to_string_lossy()
                .replace('\\', "/");
            (name, std::fs::read(path).expect("compiler source"))
        })
        .collect();
    let settings: Vec<_> = std::env::vars()
        .filter(|(name, _)| {
            name.starts_with("CARGO_CFG_")
                || name.starts_with("CARGO_FEATURE_")
                || matches!(
                    name.as_str(),
                    "CARGO_ENCODED_RUSTFLAGS"
                        | "OPT_LEVEL"
                        | "PROFILE"
                        | "DEBUG"
                        | "TARGET"
                        | "HOST"
                )
        })
        .collect();
    for (name, _) in &settings {
        println!("cargo:rerun-if-env-changed={name}");
    }
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let version = Command::new(rustc).arg("-vV").output().expect("rustc version");
    assert!(version.status.success(), "rustc -vV failed");
    build_identity::fingerprint(&files, &settings, &String::from_utf8_lossy(&version.stdout))
}

fn collect_sources(directory: &Path, extension: &str, paths: &mut Vec<PathBuf>) {
    println!("cargo:rerun-if-changed={}", directory.display());
    for entry in std::fs::read_dir(directory).expect("compiler source directory") {
        let path = entry.expect("compiler source entry").path();
        if path.is_dir() {
            collect_sources(&path, extension, paths);
        } else if path.extension().is_some_and(|value| value == extension) {
            paths.push(path);
        }
    }
}

/// Collects the `rustc-link-search=native=`/`all=`/bare directories that the
/// nested build's dependency build scripts emitted, read from cargo's per-crate
/// `<target>/release/build/*/output` files. These are the search paths for any
/// bundled import libraries the runtime archive needs at link time (e.g.
/// `windows-targets`'s `windows.<ver>.lib`); `dependency`/`framework`/`crate`
/// kinds are not link-search dirs for system libraries and are skipped.
fn collect_native_link_dirs(nested_target: &Path) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    let build_dir = nested_target.join("release").join("build");
    let Ok(entries) = std::fs::read_dir(&build_dir) else {
        return dirs;
    };
    for entry in entries.flatten() {
        let Ok(text) = std::fs::read_to_string(entry.path().join("output")) else {
            continue;
        };
        for line in text.lines() {
            let Some(spec) = line
                .strip_prefix("cargo:rustc-link-search=")
                .or_else(|| line.strip_prefix("cargo::rustc-link-search="))
            else {
                continue;
            };
            // `[KIND=]PATH`; a bare path defaults to the `native` kind.
            let path = match spec.split_once('=') {
                Some(("native" | "all", p)) => p,
                Some(_) => continue, // dependency / framework / crate
                None => spec,
            };
            let path = PathBuf::from(path);
            if !dirs.contains(&path) {
                dirs.push(path);
            }
        }
    }
    dirs
}

/// Removes ANSI escape sequences (`ESC [ … m`) from `s`. The linker library list
/// must be plain text; a stray escape would become part of a `-l<name>` token and
/// the linker would fail to find the (garbled) library.
fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut bytes = s.bytes();
    while let Some(b) = bytes.next() {
        if b == 0x1b {
            // Skip until the terminating letter of the escape sequence.
            for c in bytes.by_ref() {
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(b as char);
        }
    }
    out
}

/// Emits `cargo:rerun-if-changed` for every file under `dir`, so editing any
/// runtime source (not just `lib.rs`) rebuilds the archive. `rerun-if-changed` on
/// a directory alone misses content edits to existing files, so each file is
/// listed individually.
fn rerun_if_changed_recursively(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        println!("cargo:rerun-if-changed={}", dir.display());
        return;
    };
    let mut stack: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    while let Some(path) = stack.pop() {
        if path.is_dir() {
            if let Ok(entries) = std::fs::read_dir(&path) {
                stack.extend(entries.flatten().map(|e| e.path()));
            }
        } else {
            println!("cargo:rerun-if-changed={}", path.display());
        }
    }
}
