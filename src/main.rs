use std::io::{ErrorKind, Write};
use std::process::ExitCode;

use clap::Parser;

#[cfg(target_env = "musl")]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn main() -> ExitCode {
    let cli = bigsister::cli::Cli::parse();
    let (out, breaches) = match bigsister::run_gated(&cli) {
        Ok(done) => done,
        Err(e) => {
            eprintln!("bigsister: {e}");
            return ExitCode::FAILURE;
        }
    };
    match std::io::stdout().lock().write_all(out.as_bytes()) {
        Ok(()) if breaches.is_empty() => ExitCode::SUCCESS,
        Ok(()) => {
            for b in &breaches {
                eprintln!("bigsister: {b}");
            }
            ExitCode::from(3)
        }
        Err(e) if e.kind() == ErrorKind::BrokenPipe && breaches.is_empty() => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("bigsister: cannot write output: {e}");
            ExitCode::FAILURE
        }
    }
}
