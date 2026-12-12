use std::process::Command;

fn oss_sidecar() -> Command {
    Command::new(env!("CARGO_BIN_EXE_oss-sidecar"))
}

#[test]
fn version_prints_the_name_and_the_package_version() {
    for flag in ["--version", "-V"] {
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
fn anything_else_is_a_usage_error() {
    let out = oss_sidecar().arg("where").output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
    assert!(!out.stderr.is_empty());
}
