//! Installation selection is process-wide. Exercise the unselected path
//! independently of tests that activate the installed tools in the same run.

#[cfg(not(feature = "rust-reference"))]
#[test]
fn a_missing_installation_cannot_launch_a_different_worker() {
    let result = fai_driver::candidate::worker_command(std::path::Path::new("image"), &[]);
    assert_eq!(result.unwrap_err().to_string(), "no active Fai compiler");
}
