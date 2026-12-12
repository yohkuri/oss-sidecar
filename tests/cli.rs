use std::process::{Command, Stdio};

fn oss_sidecar() -> Command {
    Command::new(env!("CARGO_BIN_EXE_oss-sidecar"))
}

#[test]
fn version_prints_the_name_and_the_package_version() {
    // argparse in the Python version takes these prefixes of --version too.
    for flag in ["--version", "--vers", "--v"] {
        let out = oss_sidecar().arg(flag).output().unwrap();
        assert!(out.status.success(), "{flag}: {:?}", out.status);
        assert_eq!(
            String::from_utf8(out.stdout).unwrap(),
            format!("oss-sidecar {}\n", env!("CARGO_PKG_VERSION")),
        );
        assert!(out.stderr.is_empty());
    }
}

#[test]
fn what_the_python_version_rejects_is_a_usage_error() {
    let rejected: [&[&str]; 7] = [
        &["-V"],
        &["--"],
        &["--x"],
        &["--version=x"],
        &["--version", "other"],
        &["--version", "where"],
        &["where"],
    ];
    for args in rejected {
        let out = oss_sidecar().args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(out.stdout.is_empty(), "{args:?}");
        assert!(!out.stderr.is_empty(), "{args:?}");
    }
}

#[test]
fn version_to_a_closed_pipe_exits_2_quietly() {
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let out = oss_sidecar()
        .arg("--version")
        .stdout(writer)
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(
        out.stderr.is_empty(),
        "{:?}",
        String::from_utf8_lossy(&out.stderr)
    );
}
