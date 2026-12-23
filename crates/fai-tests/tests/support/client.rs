//! Run the same CLI assertions in process or against a relocated compiler.

use std::io::Write;
use std::path::Path;
use std::process::Command;

/// Ordinary Cargo tests use the in-process driver. The private compatibility
/// runner supplies an explicit installation and verifies each invocation.
pub(super) fn run<'a>(
    args: impl IntoIterator<Item = &'a str>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let Some(executable) = std::env::var_os("FAI_BOOTSTRAP_TEST_CLIENT") else {
        return fai_cli::run(args, out, err);
    };
    assert!(Path::new(&executable).is_absolute());
    let mut args = args.into_iter();
    assert_eq!(args.next(), Some("fai"));
    let result = Command::new(executable).args(args).output().expect("start installed compiler");
    out.write_all(&result.stdout).expect("capture compiler stdout");
    err.write_all(&result.stderr).expect("capture compiler stderr");
    eprintln!("FAI_BOOTSTRAP_TEST_CLIENT: completed");
    result.status.code().expect("compiler terminated by signal")
}
