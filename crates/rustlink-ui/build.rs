use std::io::{self, Write};
use std::process::ExitCode;

fn main() -> ExitCode {
    if let Err(err) = slint_build::compile("ui/main.slint") {
        let _ = writeln!(io::stderr().lock(), "failed to compile Slint UI: {err}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
