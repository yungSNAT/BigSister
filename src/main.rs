use std::io::{ErrorKind, Write};
use std::process::ExitCode;

use clap::Parser;

fn main() -> ExitCode {
    let mut args = std::env::args_os();
    if let (Some(_), Some(flag), None) = (args.next(), args.next(), args.next())
        && (flag == "-V" || flag == "--version")
    {
        let _ = std::io::stdout()
            .lock()
            .write_all(concat!("bigsister ", env!("CARGO_PKG_VERSION"), "\n").as_bytes());
        return ExitCode::SUCCESS;
    }
    let cli = bigsister::cli::Cli::parse();
    let (out, code, failures) = match bigsister::run(&cli) {
        Ok(done) => done,
        Err(e) => {
            eprintln!("bigsister: {e}");
            return ExitCode::FAILURE;
        }
    };
    match std::io::stdout().lock().write_all(out.as_bytes()) {
        Ok(()) => {
            for f in &failures {
                eprintln!("bigsister: {f}");
            }
            ExitCode::from(code)
        }
        Err(e) if e.kind() == ErrorKind::BrokenPipe && code == 0 => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("bigsister: cannot write output: {e}");
            ExitCode::FAILURE
        }
    }
}
