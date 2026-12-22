//! Shared native symbol lookup for isolated JIT hosts.

/// A pointer returned by this resolver is valid while the resolver is alive.
pub type Lookup = Box<dyn Fn(&str) -> Option<*const u8> + Send>;

/// Load explicitly supplied native libraries in order. They have the same
/// native authority as objects linked into an executable. A missing library
/// is an error even if no symbol from it happens to be used.
pub fn load(paths: &[String]) -> Result<Option<Lookup>, String> {
    if paths.is_empty() {
        return Ok(None);
    }
    let mut libs = Vec::with_capacity(paths.len());
    for path in paths {
        // SAFETY: this is a user-authorized native link input, including its
        // native initializers. The resolver below owns each loaded handle.
        let lib = unsafe { libloading::Library::new(path) }
            .map_err(|e| format!("could not load native library `{path}`: {e}"))?;
        libs.push(lib);
    }
    Ok(Some(Box::new(move |name| {
        let symbol = std::ffi::CString::new(name).ok()?;
        for lib in &libs {
            // SAFETY: the caller requests the symbol address without
            // dereferencing it. The closure retains the containing library
            // through linking, execution and cleanup of the JIT image.
            if let Ok(address) = unsafe { lib.get::<*const u8>(symbol.as_bytes_with_nul()) } {
                return Some(*address);
            }
        }
        None
    })))
}
