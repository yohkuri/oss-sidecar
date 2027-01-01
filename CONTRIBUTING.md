# Contributing

This guide is for working on oss-sidecar itself. To use the tool, see the
[README](README.md); for how it works and why, see
[docs/design.md](docs/design.md).

## Setup

- [rustup](https://rustup.rs/). `rust-toolchain.toml` pins the toolchain, with
  rustfmt and clippy; `rustup toolchain install` installs it.
- Git, as in the README's [Requirements](README.md#requirements).
- Python 3.14 or later, for the probes and their tests.
- [uv](https://docs.astral.sh/uv/), whose `uvx` runs the ruff and ty that check
  the probes.
- Node 22 or later, for the Markdown check, which runs markdownlint-cli2
  through `npx`.

See [Implementation](docs/design.md#implementation) for how tests and reviews
weigh ease of use, simplicity and compatibility.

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

The tests write scripts to the temporary directory (`TMPDIR`) and run them, so
it must not be on a file system mounted `noexec`.

The probes have tests of their own, which start no agent:

```sh
python3 -m unittest discover -b -s probes             # all of them
python3 -m unittest discover -b -s probes -k <name>   # those whose name has it
```

## Checks

```sh
scripts/check            # the working tree
scripts/check --staged   # what the index holds, as a commit would get it
```

`scripts/check` runs `cargo fmt --check` and `cargo clippy` with warnings as
errors, then `ruff format --check`, `ruff check` and `ty check` on the probes,
then markdownlint-cli2, and only reports. To fix what can be fixed:

```sh
cargo fmt
uvx ruff@0.17.6 format probes
uvx ruff@0.17.6 check --fix probes
npx --yes markdownlint-cli2@0.24.2 --fix <file>
```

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
- `rust`: on Ubuntu, `cargo deny check` and a release build.
- `rust-test (ubuntu-latest, …)` and `rust-test (macos-latest, …)`:
  `cargo test --locked` for two of the three targets that releases ship,
  x86-64 Linux with musl and macOS on Apple silicon. The third, Linux on arm64,
  is only built and started, by `release.yml`.
- `git-oldest`: on Ubuntu, `cargo test --locked` with glibc and with Git 2.54.1,
  built from source. 2.54 is the oldest Git that the tool supports.

A pull request that changes how releases are built, or `Cargo.toml` or
`Cargo.lock`, also runs the `build` jobs of `release.yml`; see
[Releases](#releases).

When GitHub has no macOS runner free, it cancels the job after about 15 minutes
without starting it, and the run counts as failed. Run only those jobs again
with `gh run rerun <run id> --failed`. If they still get no runner, the
maintainer may run these on a Mac instead, with the pull request's head checked
out and nothing changed: `cargo test --locked` and, for a `build` job,
`scripts/package`, then the packed executable with `--version`.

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
