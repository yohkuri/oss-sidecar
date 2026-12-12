"""Benchmark synthetic hook and guard calls. Emit one JSON object per line.

Run python3.14 difftest/bench.py --smoke for a quick offline check, or use
--impl python,rust --rust PATH for paired measurements. The full run includes
50,000 files and a 3,800-commit push simulation. No agent or push is started.

The first JSON line describes the environment. Each subsequent line includes
raw samples in acquisition order, median wall and CPU times, nearest-rank
p95 (null below 20 samples), maximum elapsed time and separate Git and RSS
observations. Use --python for an installed launcher when measuring startup.
Fixture setup always uses the reference source, even for Rust-only runs.
"""

import argparse
import json
import math
import os
import platform
import re
import resource
import shlex
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from difftest.bench_cases import Case, Workloads, require
from difftest.harness import HERE, Fixture, helpers


def peak_bytes(stderr, linux):
    match = re.search(
        rb"Maximum resident set size \(kbytes\):\s+(\d+)"
        if linux
        else rb"(\d+) +maximum resident set size",
        stderr,
    )
    if not match:
        raise ValueError(f"missing RSS from /usr/bin/time: {stderr[:500]!r}")
    return int(match[1]) * (1024 if linux else 1)


def summary(samples):
    elapsed, user, system = zip(*samples)
    return {
        "n": len(samples),
        "p50_ms": statistics.median(elapsed),
        "p95_ms": sorted(elapsed)[math.ceil(0.95 * len(elapsed)) - 1]
        if len(samples) >= 20
        else None,
        "max_ms": max(elapsed),
        "user_ms": statistics.median(user),
        "sys_ms": statistics.median(system),
        "samples_ms": samples,
    }


def check_guard(f, case: Case, impl):
    # Run the same command and input with a rule that must catch this workload.
    # A generic failure (bad config, missing object, etc.) is not a detection.
    manifest = f.store / ".sidecar/manifest.toml"
    original = manifest.read_bytes()
    rule = f"\n[guard]\nforbid = {json.dumps([case.forbidden])}\n"
    try:
        manifest.write_bytes(original + rule.encode())
        invoke(f, case, impl, "control")
    finally:
        manifest.write_bytes(original)


def invoke(f, case: Case, impl, mode):
    if case.reset:
        case.reset()
    env = f.env.copy()
    if case.merge:
        env["GITHEAD_" + case.merge] = "topic"
    command = case.commands[impl]
    log = f.root / "calls"
    linux = sys.platform.startswith("linux")
    if mode == "trace":
        log.write_bytes(b"")
        env["PATH"] = str(f.root / "trace") + ":" + env["PATH"]
    elif mode == "rss":
        command = ["/usr/bin/time", "-v" if linux else "-l", *command]
    before = resource.getrusage(resource.RUSAGE_CHILDREN)
    start = time.perf_counter_ns()
    result = subprocess.run(
        command,
        cwd=case.cwd,
        env=env,
        input=case.data,
        capture_output=True,
        timeout=900,
        check=False,
    )
    elapsed = (time.perf_counter_ns() - start) / 1e6
    after = resource.getrusage(resource.RUSAGE_CHILDREN)
    if mode == "control":
        require(
            result.returncode == 1 and case.forbidden.encode() in result.stderr,
            (case.name, impl, "guard missed control", result.stderr[:500]),
        )
        return
    require(
        result.returncode == case.code,
        (case.name, impl, result.returncode, result.stdout[:300], result.stderr[:500]),
    )
    if case.check:
        case.check(result.stdout)
    if mode == "trace":
        count = log.stat().st_size
        if case.name.endswith("-empty"):
            require(count == 0, case.name)
        elif not case.forbidden and not case.name.startswith("B1/outside/antigravity/"):
            require(count > 0, (case.name, "no Git lookup"))
        return count
    if mode == "rss":
        return peak_bytes(result.stderr, linux)
    return [
        elapsed,
        (after.ru_utime - before.ru_utime) * 1000,
        (after.ru_stime - before.ru_stime) * 1000,
    ]


def report(**fields):
    print(json.dumps(fields, allow_nan=False), flush=True)


def batch(f, cases, warmup, runs):
    # Keep pairs adjacent and reverse their order independently of case rotation.
    samples = {}
    metadata = {}
    for case in cases:
        for impl in case.commands:
            key = case.name, impl
            samples[key] = []
            if case.forbidden:
                check_guard(f, case, impl)
            metadata[key] = {
                "git_count": invoke(f, case, impl, "trace"),
                "rss_bytes": invoke(f, case, impl, "rss"),
            }
    for i in range(warmup + runs):
        first = i % len(cases)
        for case in cases[first:] + cases[:first]:
            order = list(case.commands)
            if (i - warmup) % 2:
                order.reverse()
            for impl in order:
                row = invoke(f, case, impl, "time")
                if i >= warmup:
                    samples[case.name, impl].append(row)
    for (name, impl), data in samples.items():
        report(
            case=name, impl=impl, warmup=warmup, **metadata[name, impl], **summary(data)
        )


def run_group(args, group, variant=""):
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp).resolve()
        f = Fixture(root, git=args.git, seed=None, src=args.reference_src)
        f.env["SHELL"] = args.shell
        helpers.write_executable(
            str(root / "trace/git"),
            f'#!/bin/sh\nprintf x >> {shlex.quote(str(root / "calls"))}\nexec {shlex.quote(args.git)} "$@"\n',
        )
        exes = {"python": args.python or f.exe, "rust": args.rust}
        w = Workloads(
            f,
            {name: exes[name] for name in args.impl.split(",")},
            lambda name: selected(args, name),
        )
        if group == "B1":
            available = w.unlinked()
        else:
            w.link(plain=variant == "plain", large=variant == "large")
            if variant:
                available = [w.stop(variant) if group == "B6" else w.turn(variant)]
            elif group == "B7":
                available = w.guards()
            else:
                available = w.linked(group)
        cases = list(available)
        if not cases:
            return
        regular = [c for c in cases if c.name not in ("B7/push-100", "B7/push-3800")]
        if regular:
            print("Running", group, variant, file=sys.stderr, flush=True)
            batch(f, regular, args.warmup, args.runs)
        for case in cases:
            if case not in regular:
                print("Running", case.name, file=sys.stderr, flush=True)
                long = case.name.endswith("-3800")
                batch(
                    f,
                    [case],
                    min(args.warmup, 0 if long else 1),
                    min(args.runs, 1 if long else 3),
                )
        args.completed.update(c.name for c in cases)


def selected(args, name):
    if args.smoke and name in ("B3/large", "B6/large", "B7/push-100", "B7/push-3800"):
        return False
    return not args.case or name in args.case or name.split("/")[0] in args.case


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--impl", choices=["python", "rust", "python,rust"], default="python"
    )
    parser.add_argument("--rust", type=Path, help="release executable")
    parser.add_argument(
        "--python",
        type=Path,
        help="installed sidecar executable instead of the source launcher",
    )
    parser.add_argument(
        "--reference-src",
        type=Path,
        default=HERE.parent / "src",
        help="Python source for fixture setup and default launcher",
    )
    parser.add_argument("--git", default="git")
    parser.add_argument(
        "--shell",
        default=os.environ.get("SHELL") or "/bin/sh",
        help="Codex shell under a temporary HOME",
    )
    parser.add_argument(
        "--case",
        action="append",
        help="group B1 through B7 or exact case name, repeatable",
    )
    parser.add_argument(
        "--runs",
        type=int,
        default=50,
        help="timed runs (capped at 3 for push-100 and 1 for push-3800)",
    )
    parser.add_argument("--warmup", type=int, default=5)
    parser.add_argument(
        "--smoke",
        action="store_true",
        help="one sample without warmup, large checkout or long pushes",
    )
    args = parser.parse_args()
    if (
        sys.version_info[:2] != (3, 14)
        or not (args.reference_src / "oss_sidecar/entry.py").is_file()
    ):
        parser.error("use Python 3.14 and a valid reference src directory")
    if args.runs < 1 or args.warmup < 0:
        parser.error("runs must be positive and warmup nonnegative")
    if args.smoke:
        args.runs, args.warmup = 1, 0
    if "rust" in args.impl and not args.rust:
        parser.error("--rust PATH is required for Rust")
    for key in ("git", "shell", "python", "rust"):
        value = getattr(args, key)
        if value is not None:
            path = shutil.which(
                str(value) if isinstance(value, str) else str(value.absolute())
            )
            if not path:
                parser.error(f"executable not found: {value}")
            setattr(args, key, os.path.abspath(path))
    report(
        platform=platform.platform(),
        python=sys.version.split()[0],
        reference_src=str(args.reference_src.resolve()),
        git=args.git,
        git_version=subprocess.check_output([args.git, "--version"], text=True).strip(),
        apple_shim=sys.platform == "darwin"
        and os.path.realpath(args.git) == "/usr/bin/git",
        shell=args.shell,
        python_exe=args.python or "source launcher",
        rust=args.rust,
        rust_bytes=Path(args.rust).stat().st_size if args.rust else None,
        sample_columns=["elapsed_ms", "user_ms", "sys_ms"],
    )
    args.completed = set()
    for group in ("B1", "B2", "B3", "B4", "B5", "B6", "B7"):
        if args.case and not any(s.split("/")[0] == group for s in args.case):
            continue
        variants = {"B3": ["plain", "large"], "B6": ["large"]}.get(group, [])
        special = {group + "/" + variant for variant in variants}
        if not args.case or any(
            s.split("/")[0] == group and s not in special for s in args.case
        ):
            run_group(args, group)
        for variant in variants:
            if selected(args, group + "/" + variant):
                run_group(args, group, variant)
    missing = (
        set(args.case or [])
        - args.completed
        - {s.split("/")[0] for s in args.completed}
    )
    if missing:
        parser.error(f"unknown or excluded cases: {sorted(missing)}")


if __name__ == "__main__":
    main()
