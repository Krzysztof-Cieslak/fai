//! Give replayed programs identical input text in separate private directories.

pub(super) fn file() -> (tempfile::TempDir, std::path::PathBuf) {
    if cfg!(feature = "bootstrap-images") && std::env::var_os("FAI_RETAINED_TEST").is_some() {
        // Each libtest invocation owns a fresh working directory. Refuse
        // any pre-existing child instead of reusing another fixture's file.
        let dir = tempfile::Builder::new().prefix("files").rand_bytes(0).tempdir_in(".").unwrap();
        (dir, std::path::PathBuf::from("files/data"))
    } else {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data");
        (dir, path)
    }
}
