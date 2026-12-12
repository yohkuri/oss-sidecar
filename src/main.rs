use std::io::Write;
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    match args.as_slice() {
        [arg] if arg == "--version" || arg == "-V" => {
            println!("{}", oss_sidecar::version_line());
            ExitCode::SUCCESS
        }
        _ => {
            let _ = writeln!(
                std::io::stderr(),
                "{}: no commands yet; only --version works",
                oss_sidecar::NAME
            );
            ExitCode::from(2)
        }
    }
}
