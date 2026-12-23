//! Entry used for historical comparisons with a second client from the same checkout.

use std::process::ExitCode;

fn main() -> ExitCode {
    if let Err(reason) = fai_driver::candidate::activate() {
        eprintln!("fai: invalid candidate installation: {reason}");
        return ExitCode::from(3);
    }
    let code =
        fai_cli::run_process(std::env::args_os(), &mut std::io::stdout(), &mut std::io::stderr());
    ExitCode::from(u8::try_from(code).unwrap_or(1))
}
