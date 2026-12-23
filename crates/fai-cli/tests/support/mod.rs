//! Execute the assembled Fai toolchain, including its worker and runtime SDK.

pub fn client() -> &'static str {
    static CLIENT: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    CLIENT.get_or_init(|| {
        let path = std::env::var("FAI_BOOTSTRAP_TEST_CLIENT")
            .unwrap_or_else(|_| env!("CARGO_BIN_EXE_fai").to_owned());
        assert!(std::path::Path::new(&path).is_absolute());
        path
    })
}
