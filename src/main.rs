use std::ffi::OsStr;
use std::io::Write;
use std::process::ExitCode;

/// Whether `arg` is `--version` or a prefix of it that argparse accepts in
/// the Python version, whose top level has no other long option to clash.
fn is_version(arg: &OsStr) -> bool {
    let arg = arg.as_encoded_bytes();
    arg.len() >= 3 && b"--version".starts_with(arg)
}

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    match args.as_slice() {
        [arg] if is_version(arg) => {
            // Whoever reads stdout may have gone: say nothing more and exit
            // 2, as the Python version does.
            match writeln!(std::io::stdout(), "{}", oss_sidecar::version_line()) {
                Ok(()) => ExitCode::SUCCESS,
                Err(_) => ExitCode::from(2),
            }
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
