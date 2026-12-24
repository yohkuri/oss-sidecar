# Contributing

This guide is for working on oss-sidecar itself. To use the tool, see the
[README](README.md); for how it works and why, see
[docs/design.md](docs/design.md).

## Setup

- [rustup](https://rustup.rs/). `rust-toolchain.toml` pins the toolchain, with
  rustfmt and clippy; `rustup toolchain install` installs it.
- Git, as in the README's [Requirements](README.md#requirements).
- Python 3.14 or later, for the probes, the scripts and the Python tests.
- [uv](https://docs.astral.sh/uv/) for the checks. `scripts/check` installs the
  versions of ruff and ty that `uv.lock` pins.
- Node 22 or later, for the Markdown check, which runs markdownlint-cli2
  through `npx`.

The tool is the Rust package in `src/`. `src/oss_sidecar` holds the Python
version it was ported from. That one is no longer released, and stays with its
tests only until it is removed. See
[Implementation](docs/design.md#implementation) for how tests and reviews weigh
ease of use, simplicity and compatibility.

To try a command from your checkout without installing it:

```sh
cargo run --locked -- <command> [args...]
```

To install your checkout as the `oss-sidecar` on `PATH`:

```sh
cargo install --locked --force --path . --root ~/.local
```

The global hooks of every linked repository then run it, so install it only when
you mean those hooks to run your version.

## Tests

```sh
cargo test --locked
```

The probes have tests of their own, which start no agent:

```sh
python3 -m unittest discover -b -s probes             # all of them
python3 -m unittest discover -b -s probes -k <name>   # those whose name has it
```

The tests of the Python version:

```sh
python3 tests/run.py               # the whole Python suite, in parallel
python3 tests/run.py test_remote   # one module, class or test
python3 tests/run.py -v -j 4       # each test's result, with 4 workers
python3 tests/run.py -j 1          # the suite as loaded, in one process
```

`tests/run.py` runs one worker process per available CPU, since most of a
test's time is spent waiting for the Git commands it starts. The whole suite
takes about two minutes this way on a 10-core Mac, and several times longer in
one process.

A Python test that runs Git, the CLI or `gh` should derive from `RepoTestCase`
in `tests/helpers.py`. It gives each test a throwaway directory, `HOME` and
global Git config, so your own Git and agent configuration stays out, and puts a
stub `gh` first on `PATH`; `FakeGh` answers the calls a test expects, so the
test needs no network or login. A test that derives from `unittest.TestCase`
gets none of this.

## Checks

```sh
scripts/check            # the working tree
scripts/check --staged   # what the index holds, as a commit would get it
```

`scripts/check` runs `ruff format --check`, `ruff check`, `ty check`,
`cargo fmt --check`, `cargo clippy` with warnings as errors and
markdownlint-cli2, and only reports. To fix what can be fixed:

```sh
uv run --only-group dev ruff format .
uv run --only-group dev ruff check --fix .
cargo fmt
npx --yes markdownlint-cli2@0.24.2 --fix <file>
```

`python3 scripts/check_packages.py` builds the wheel and the sdist and lists
what `cargo package` would ship, and fails if the Python packages hold a Rust
or Cargo file or the Cargo package holds anything but its Rust sources and
metadata.

Markdown is wrapped at 80 columns; tables and fenced blocks are not.

To run the checks before each commit, call `scripts/check --staged` from a
pre-commit hook, for example `.git/hooks/pre-commit`:

```sh
#!/bin/sh
[ -x scripts/check ] || exit 0
exec scripts/check --staged
```

## CI

Every pull request runs these jobs. A push to `main` does not run them again:
the pull request held the same tree. To run them on `main` by hand, use
`gh workflow run test.yml`.

- `check`: `scripts/check` and the tests of the probes, on Ubuntu.
- `rust`: on Ubuntu, `cargo deny check`, a release build and
  `scripts/check_packages.py`.
- `rust-test (ubuntu-latest, …)` and `rust-test (macos-latest, …)`:
  `cargo test --locked` for two of the three targets that releases ship,
  x86-64 Linux with musl and macOS on Apple silicon. The third, Linux on arm64,
  is only built and started, by `release.yml`.
- `test (ubuntu-latest)` and `test (macos-latest)`: `python tests/run.py -v`
  with Python 3.14.
- `git-versions (2.45.4, …)` and `git-versions (2.54.1, …)`: on Ubuntu, the
  Python tests with Git built from source, at the oldest version the Python
  version supports and at the first that runs config-based hooks, the oldest
  that the Rust version supports. With 2.54.1, the Rust tests run too, and
  `REQUIRE_CONFIG_HOOKS` makes the Python tests of config-based hooks fail
  instead of skipping.

A pull request that changes how releases are built, or `Cargo.toml` or
`Cargo.lock`, also runs the `build` jobs of `release.yml`; see
[Releases](#releases).

When GitHub has no macOS runner free, it cancels the job after about 15 minutes
without starting it, and the run counts as failed. Run only those jobs again
with `gh run rerun <run id> --failed`. If they still get no runner, the
maintainer may run these on a Mac instead, with the pull request's head checked
out and nothing changed: `python3 tests/run.py`, `cargo test --locked` and, for
a `build` job, `scripts/package`, then the packed executable with `--version`.

## Pull requests

- Work on a branch and open a pull request; nothing is committed to `main`
  directly.
- Commit messages follow
  [Conventional Commits](https://www.conventionalcommits.org/): a type such as
  `feat`, `fix` or `docs`, a subject that starts in lower case, and a header of
  72 columns or fewer.
- The pull request's title takes the same form: a squash merge of more than
  one commit uses it as the subject, followed by ` (#<number>)`.
- When a change alters what the tool does, update `docs/design.md` and, where
  users see it, `README.md`, in the same pull request.
- The maintainer squash-merges a pull request once its branch holds the latest
  `main` and CI, or what may replace a macOS job (see [CI](#ci)), passes on its
  head commit, with
  `gh pr merge <number> --squash --delete-branch --match-head-commit <sha>`, so
  that `main` gets the tree that passed.

## Releases

A release holds one archive each for macOS on Apple silicon and for Linux on
x86-64 and arm64. `scripts/package` builds the one for the machine it runs on,
`dist/oss-sidecar-<uname -s>-<uname -m>.tar.gz`: the executable, the license
and the notices of what is linked into it. It needs `jq`.

The maintainer makes a release:

1. Set `version` in `Cargo.toml`, run `cargo check` to update `Cargo.lock`, and
   merge that as a pull request.
2. Tag the merged commit with `v` and that version, and push the tag:

   ```sh
   git tag v<version> <commit>
   git push origin v<version>
   ```

   `release.yml` builds the archives, checks that each executable reports that
   version, and drafts a release with them, a prerelease if the version has a
   `-`.
3. Edit the draft's notes, check that it has the three archives, and publish it
   on GitHub.

If a job fails for a passing reason, run it again with
`gh run rerun <run id> --failed`. A `release` job that fails can leave a draft
without all its archives, and running it again makes another: first delete each
draft of that version with `gh release delete v<version>`.

If the commit has to change, delete those drafts too, then the tag, with
`git push --delete origin v<version>` and `git tag -d v<version>`, and start
again.

A published release is not replaced: the repository's setting for immutable
releases, which must be on before publishing, keeps its tag and archives as they
are. Fix it with a new version.

## Probes

The tests check the tool against payloads shaped like what the agents sent. The
probes in `probes/` start real agent sessions to check that the agents still
send such payloads and load what the tool sets up. They spend those agents'
usage, and some change state outside their throwaway repositories, such as your
Codex configuration: read [Running the probes](docs/design.md#running-the-probes)
before running one. When an agent's version changes,
`python3 probes/compare.py status --baseline <file>` lists the scenarios to run
again; the baseline file it reads is kept by the maintainer, outside the
checkout.
