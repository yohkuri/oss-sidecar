"""Check that the Python and Rust packages keep out each other's files.

The Rust sources live beside the Python package in src/ while the port is in
progress. Build the wheel and sdist with uv and list what `cargo package`
would ship, and fail if the Python packages hold a Rust or Cargo file or the
Cargo package holds anything but its Rust sources and metadata. Metadata
both share, such as LICENSE, is allowed in both.
"""

import subprocess
import sys
import tarfile
import tempfile
import zipfile
from pathlib import Path, PurePosixPath

ROOT = Path(__file__).resolve().parents[1]
# What the Rust sources include besides src/**/*.rs.
RUST_DATA = {"src/codex/codex-args.json"}
CARGO_FILES = {
    "Cargo.lock",
    "Cargo.toml",
    "Cargo.toml.orig",
    "deny.toml",
    "rust-toolchain.toml",
}
# What the Cargo package may hold besides src/**/*.rs: its include list and
# what `cargo package` adds.
CARGO_METADATA = {
    ".cargo_vcs_info.json",
    "Cargo.lock",
    "Cargo.toml",
    "Cargo.toml.orig",
    "LICENSE",
    "README.md",
}


def rust_files(names):
    """The names in a Python package that belong to the Rust one."""
    found = []
    for name in names:
        path = PurePosixPath(name)
        if (
            path.suffix == ".rs"
            or path.name in {PurePosixPath(data).name for data in RUST_DATA}
            or path.name in CARGO_FILES
            or ".cargo" in path.parts
            or path.parts[:1] == ("target",)
        ):
            found.append(name)
    return found


def foreign_cargo_files(names):
    """The names in the Cargo package outside its sources and metadata."""
    found = []
    for name in names:
        path = PurePosixPath(name)
        is_source = path.parts[:1] == ("src",) and path.suffix == ".rs"
        if not is_source and name not in CARGO_METADATA | RUST_DATA:
            found.append(name)
    return found


def python_packages(out):
    subprocess.run(
        ["uv", "build", "--quiet", "--out-dir", str(out)], cwd=ROOT, check=True
    )
    (wheel,) = out.glob("*.whl")
    (sdist,) = out.glob("*.tar.gz")
    with zipfile.ZipFile(wheel) as archive:
        wheel_names = archive.namelist()
    with tarfile.open(sdist) as archive:
        # Drop the top directory, oss_sidecar-<version>/, which the sdist adds.
        sdist_names = [
            PurePosixPath(*PurePosixPath(name).parts[1:]).as_posix()
            for name in archive.getnames()
        ]
    return {wheel.name: wheel_names, sdist.name: sdist_names}


def cargo_package():
    # --allow-dirty so that the check also runs on a working tree with
    # changes; it lists those files as they are.
    out = subprocess.run(
        ["cargo", "package", "--list", "--locked", "--allow-dirty"],
        cwd=ROOT,
        check=True,
        capture_output=True,
        text=True,
    ).stdout
    return out.splitlines()


def main():
    failed = False

    def fail(message):
        nonlocal failed
        print(message, file=sys.stderr)
        failed = True

    with tempfile.TemporaryDirectory() as tmp:
        packages = python_packages(Path(tmp))
    for package, names in packages.items():
        # the module the console script imports, where each format puts it
        entry = (
            "oss_sidecar/entry.py"
            if package.endswith(".whl")
            else "src/oss_sidecar/entry.py"
        )
        if entry not in names:
            fail(f"{package}: {entry} is missing")
        for name in rust_files(names):
            fail(f"{package}: Rust file {name}")
    names = cargo_package()
    for name in ("src/main.rs", "src/lib.rs", *RUST_DATA):
        if name not in names:
            fail(f"cargo package: {name} is missing")
    for name in foreign_cargo_files(names):
        fail(f"cargo package: not a Rust source or metadata: {name}")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
