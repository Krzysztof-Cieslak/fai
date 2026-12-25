//! Thin entry point for the `fai` binary: activate the kit and call [`fai_cli::run_process`].

use std::io::Write as _;
use std::process::ExitCode;

fn main() -> ExitCode {
    // Give local workspace requests the same stack budget as daemon and editor requests.
    match std::thread::Builder::new()
        .name("fai-main".into())
        .stack_size(64 * 1024 * 1024)
        .spawn(run)
    {
        Ok(thread) => thread.join().unwrap_or_else(|_| ExitCode::from(101)),
        Err(error) => {
            eprintln!("could not start compiler thread: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> ExitCode {
    if let Err(reason) = fai_driver::candidate::activate() {
        eprintln!("fai: invalid compiler installation: {reason}");
        return ExitCode::from(3);
    }
    // Use the unlocked stream handles (each write locks briefly) rather than
    // holding the locks for the whole run: `fai lsp` hands stdio to the language
    // server, whose own writer thread must be able to lock stdout — a persistent
    // lock held here would deadlock it.
    let mut out = std::io::stdout();
    let mut err = std::io::stderr();

    let code = fai_cli::run_process(std::env::args_os(), &mut out, &mut err);

    let _ = out.flush();
    let _ = err.flush();
    // Exit codes are small, defined constants; clamp to u8 for ExitCode.
    ExitCode::from(u8::try_from(code).unwrap_or(1))
}
