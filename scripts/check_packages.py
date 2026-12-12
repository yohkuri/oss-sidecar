"""Check that the Python and Rust packages keep out each other's files.

The Rust sources live beside the Python package in src/ while the port is in
progress. Build the wheel and sdist with uv and list what `cargo package`
would ship, and fail if the Python packages hold a Rust or Cargo file or the
Cargo package holds a Python one. Metadata both share, such as LICENSE, is
allowed in both.
"""

import subprocess
import sys
import tarfile
import tempfile
import zipfile
from pathlib import Path, PurePosixPath

ROOT = Path(__file__).resolve().parents[1]
CARGO_FILES = {"Cargo.toml", "Cargo.lock", "rust-toolchain.toml", "deny.toml"}
PYTHON_FILES = {"pyproject.toml", "uv.lock"}


def rust_files(names):
    """The names in a Python package that belong to the Rust one."""
    found = []
    for name in names:
        path = PurePosixPath(name)
        if path.suffix == ".rs" or path.name in CARGO_FILES or "target" in path.parts:
            found.append(name)
    return found


def python_files(names):
    """The names in the Cargo package that belong to the Python one."""
    found = []
    for name in names:
        path = PurePosixPath(name)
        if (
            path.suffix in {".py", ".pyi"}
            or path.name in PYTHON_FILES
            or "oss_sidecar" in path.parts
        ):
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
    with tempfile.TemporaryDirectory() as tmp:
        packages = python_packages(Path(tmp))
    for package, names in packages.items():
        if "oss_sidecar/entry.py" not in {n.removeprefix("src/") for n in names}:
            print(f"{package}: oss_sidecar/entry.py is missing", file=sys.stderr)
            failed = True
        for name in rust_files(names):
            print(f"{package}: Rust file {name}", file=sys.stderr)
            failed = True
    names = cargo_package()
    if "src/main.rs" not in names:
        print("cargo package: src/main.rs is missing", file=sys.stderr)
        failed = True
    for name in python_files(names):
        print(f"cargo package: Python file {name}", file=sys.stderr)
        failed = True
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
