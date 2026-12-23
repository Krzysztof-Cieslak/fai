//! Select the same verified installation used by the executable tests.

pub fn activate() {
    static COMPILER: std::sync::Once = std::sync::Once::new();
    COMPILER.call_once(|| {
        let client = std::env::var_os("FAI_BOOTSTRAP_TEST_CLIENT")
            .expect("set FAI_BOOTSTRAP_TEST_CLIENT to the client from scripts/compiler.py ensure");
        let root = std::path::Path::new(&client).parent().unwrap().parent().unwrap();
        fai_driver::candidate::activate_at(root).expect("matching Fai installation");
    });
}
