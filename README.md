# oss-sidecar

When you work on an open source project with coding agents, you collect things
that belong to you rather than to the project: instructions for the agents,
notes that carry one session's work to the next, translations of the docs.
oss-sidecar keeps them in a private repository beside the public checkout, the
*sidecar*, and links the two so that every agent finds them, while nothing of
the sidecar enters the public repository.

- 🔗 **One link, every agent** — Claude Code, Codex and Antigravity read your
  instructions from the sidecar, in the main checkout and in every worktree.
- 📝 **A handoff note per branch** — a memo agents share between sessions,
  with a header that tells whether it was written for the current commit.
- 🌐 **Translations that keep up, if you turn them on** — when a turn changes
  a public Markdown file, the agent is asked to update its translation before
  the turn ends.
- 🪝 **Your own formatter and check, if you add them** — two scripts in the
  sidecar run in this project alone: one formats each file an agent writes, one
  checks the work before a turn ends.
- 🛡️ **A guard on commit and push** — Git hooks stop a commit or push that
  would carry the sidecar's path, its name or words you forbid into the public
  repository.
- 🧹 **Nothing tracked in the public checkout** — the link lives in
  `.git/config`, and every file the tool places is ignored and recorded, so
  `oss-sidecar unlink` can take it away again.

> [!NOTE]
> oss-sidecar is in early development. Commands and file formats may still
> change.

## How it works

```text
~/src/foo  (public checkout)                    ~/src/foo-local  (sidecar, private)
 ├ .git/config      oss-sidecar.store = …       ├ .sidecar/manifest.toml
 ├ GEMINI.md        symlink ──────────────────▶ ├ config.md          your instructions
 ├ .codex/config.toml                           ├ handoff
 └ .claude/settings.local.json                  │  └ <name>.md       one note per branch
                                                └ translations       (not in Git)
                                                   └ <name>          one set per branch

once per machine: each agent's global hooks run oss-sidecar hook <agent> <event>
```

- **The sidecar is a sibling directory**, a Git repository of its own that you
  push to a private remote. Its manifest names the public repository it
  belongs to, as `github.com/owner/name`, in its `public` key.
- **The link is one line in the checkout's `.git/config`.** Git never pushes
  it, and every worktree of the clone shares it.
- **Global hooks connect the agents.** You register them once per machine. Where
  neither the session nor a file it writes is in a linked repository, they exit
  at once. In a linked one they tell the agent where `config.md` and the
  branch's handoff note are, keep the handoff and the translations in view, and
  run the scripts you approved.
- **The tool never edits your global configuration.** `oss-sidecar setup` prints
  what to add, and you add it, for example with your dotfiles manager.

*Public documents*, below, are the Markdown files, those named `*.md`, that the
public checkout tracks, or has not added yet and does not ignore.

## Requirements

- macOS or Linux. CI tests the tool on GitHub's current macOS and Ubuntu
  runners; older systems are untested, and Linux on arm64 is only built and
  started there.
- Git 2.54 or later, the first to run the guard's hooks from your global Git
  config
- One or more of Claude Code, Codex and Antigravity. What the tool relies on
  was measured with Claude Code up to 2.1.358, codex-cli up to 0.180.0 and the
  Codex desktop app 26.1201.41126, and the Antigravity CLI up to 1.6.7, mostly
  in its print mode; the Antigravity IDE, Antigravity 2.0 and other versions are
  untested.
- Optional: the GitHub CLI (`gh`), logged in, for `new --remote` and for
  checking that the sidecar's remote is private. Without it, or for a remote
  on a host `gh` has no login for, `doctor` cannot check that and exits 2.

## Installation

Releases have an executable for macOS on Apple silicon and for Linux on x86-64
and arm64. This installs the latest one as `~/.local/bin/oss-sidecar`;
`~/.local/bin` needs to be on your `PATH`:

```sh
(
  set -e
  url=https://github.com/yohkuri/oss-sidecar/releases/latest/download
  mkdir -p ~/.local/bin ~/.local/share/oss-sidecar
  cd ~/.local/share/oss-sidecar
  curl -fsSL -o new.tar.gz "$url/oss-sidecar-$(uname -s)-$(uname -m).tar.gz"
  tar -xzf new.tar.gz oss-sidecar
  ./oss-sidecar --version
  if [ -e ~/.local/bin/oss-sidecar ] &&
    ! cmp -s oss-sidecar ~/.local/bin/oss-sidecar; then
    ln -f ~/.local/bin/oss-sidecar oss-sidecar.old
  fi
  mv -f oss-sidecar ~/.local/bin/
)
```

On another machine, such as an Intel Mac, build it with Rust 1.93 or later. This
takes the latest commit on `main`; for a release, add `--tag v<version>`:

```sh
cargo install --locked --git https://github.com/yohkuri/oss-sidecar --root ~/.local
```

Then register the hooks, once per machine. Each `setup` command prints a
snippet; merge it into the file named below, and keep the other hooks of an
event that is there already.

| Command | Merge its output into |
| --- | --- |
| `oss-sidecar setup claude` | `~/.claude/settings.json` |
| `oss-sidecar setup codex` | `~/.codex/hooks.json`, then trust the hooks with `/hooks` in the Codex TUI |
| `oss-sidecar setup antigravity` | `~/.gemini/config/hooks.json` |
| `oss-sidecar setup git` | your global Git config (`git config --global --edit`), or a file it includes |

Where you set `CLAUDE_CONFIG_DIR` or `CODEX_HOME`, use the file of that name in
that directory instead of the one in `~/.claude` or `~/.codex`.

Codex runs a hook only once you trust it, and asks again when its definition
or its place in the file changes: after you copy a changed snippet, or add or
remove a hook before it under the same event. The desktop app does not ask;
it skips such a hook until you trust it with `/hooks` in the TUI. Check the
result with:

```sh
oss-sidecar doctor --global
```

### Upgrading

From 0.2.0 or an earlier version, first run `oss-sidecar unlink` in each linked
checkout, settling what it reports, until it exits 0. Only then install the new
version, and run `oss-sidecar link <checkout>` in each sidecar. The versions do
not read each other's records: `link`, `unlink` and the guard stop there. The
new version's error says how to start over; the old one's only asks you to
upgrade.

Run the same commands as for the installation. Then run the `setup` commands
again and merge what changed: `doctor --global` reports a registered hook that
differs from what `setup` prints now, and notes one that runs another
`oss-sidecar` than the one you call.

The commands that install a release keep the executable they replace with
another version. To go back to it, to 0.2.0 only once `oss-sidecar unlink` exits
0 in each linked checkout:

```sh
mv -f ~/.local/share/oss-sidecar/oss-sidecar.old ~/.local/bin/oss-sidecar
```

### Uninstalling

1. Run `oss-sidecar unlink` in every clone you linked, settling what it reports,
   until it exits 0. There the Git hooks run the tool without checking that it
   is installed, so a missing tool would stop every commit.
2. Remove what `oss-sidecar setup` printed from each agent's configuration and
   from your Git config.
3. Delete `~/.local/bin/oss-sidecar` and `~/.local/share/oss-sidecar`. The
   sidecars stay, as repositories of their own.

## Quick start

```sh
oss-sidecar new ~/src/foo
```

This creates `~/src/foo-local` from the built-in template, commits it, and links
it to `~/src/foo`. The public repository is the one the checkout's remote names;
with no remote, or with remotes that name several repositories, as a fork's
`origin` and `upstream` do, pass `--public github.com/owner/name`.

- `--name <dir>` names the sidecar's directory instead of `foo-local`.
- `--template <name>` copies your own template instead of the built-in one
  (see [Templates](#templates)).
- `--remote` also creates the sidecar's repository on GitHub, private, and
  pushes the first commit. It shows the repository, under the account `gh` uses,
  and asks first. It needs `gh`, logged in.

Then edit `config.md` in the sidecar and commit it. The built-in one already
tells agents to keep the sidecar private and how to write the handoff note;
add your own instructions to it. Without `--remote`, add a private remote to the
sidecar yourself. Run `oss-sidecar doctor` in the checkout to check the result,
and push the sidecar only once it says that the repository it pushes to is
private, or, where it cannot tell, as without `gh`, once you checked that
yourself. Then start your agents in the checkout as usual, Codex through
`oss-sidecar codex` (see [Codex](#codex)) and Antigravity's print mode with
`--add-dir <sidecar>` (see [Agents](#agents)).

## What the sidecar holds

| Path | In Git | What it is |
| --- | --- | --- |
| `.sidecar/manifest.toml` | yes | The public repository and the modules in use |
| `.sidecar/hooks/` | yes | Your own scripts for this project, `after-write` and `before-stop` (see [Project hooks](#project-hooks)) |
| `config.md` | yes | Your instructions for every agent, read with the same authority as `AGENTS.md` |
| `handoff` | yes | One handoff note per branch, `<name>.md` |
| `.untranslated` | yes | Public documents to leave untranslated, one path per line |
| `translations/<name>/` | no | Translations, one *set* per branch |
| `.state/` | no | Hook state in `sessions/`, the hook error log, and `moved/`, your own files that were in the way in `.codex/` |

The manifest turns modules on by their tables:

```toml
version = 1
public = "github.com/owner/foo"

[handoff]
sections = ["Next", "Considered and dropped", "Done"]

[translations]
lang = "ja"
suffix = "-ja"

[guard]
forbid = ["internal-notes"]
```

- `[handoff]` names the note's three sections, in any language, and may set
  `max_section_lines`, the most lines `handoff lint` allows in a section.
- `[translations]` sets the language and the suffix inserted before `.md`, so
  `docs/guide.md` is translated as `docs/guide-ja.md`. The built-in template
  leaves translations off.
- `[guard]` adds words the guard stops. The guard runs in every linked clone
  whether or not the table is there.

When the public repository moves or gets another name, `public` has to follow:
see [More situations](#more-situations).

**Keep `config.md` under 9,000 bytes.** Past that, Codex gets only its path,
and followed some rules less reliably that way. Antigravity reads at most
24,000 bytes of it.

**Do not delete all of `.state/`** to make room: `moved/` holds files of yours.
`sessions/` grows by a small file per session, and you can delete it while no
session is open.

**After `new`, the tool commits nothing in the sidecar.** Commit handoff notes
and edits to `config.md` yourself or through an agent; Codex needs your
approval for it. At the end of a turn you are told when the sidecar's
uncommitted changes differ from the last time you were told.

## What linking puts in the checkout

`new` and `link` place these items, the *connection*, none of them tracked:

| Item | What it does |
| --- | --- |
| `oss-sidecar.store` in `.git/config` | The link: the sidecar's absolute path |
| `GEMINI.md`, a symlink to `config.md` | Antigravity reads your instructions as a rule file |
| `.codex/config.toml` | Lets Codex write the sidecar, in a checkout you trust |
| Entries in `.claude/settings.local.json` | Lets Claude Code use the sidecar, and denies its edits to `.codex/` |
| A block in `.git/info/exclude` | Ignores `GEMINI.md`, `.codex/config.toml` and `.claude/settings.local.json` where the project's `.gitignore` does not |

- **Your own entries stay.** The tool adds only its two entries to
  `settings.local.json` and leaves the rest, including the permissions Claude
  Code saves there.
- **It never overwrites something it did not make.** A path already holding the
  project's own `GEMINI.md` or `.codex/` is left alone, and `link` and `doctor`
  report it. One of yours that Git shows as untracked stays shown: the tool does
  not hide it, and so has that item only in a worktree whose own rules ignore
  it, until yours is committed or gone and you run `oss-sidecar link` again. In
  `.codex/`, that is so of a `config.toml` alone: the tool hides none of your
  other files there. Without the item, Antigravity gets the path of `config.md`
  at session start instead. While yours is a `.codex/`, Codex cannot write the
  sidecar: `oss-sidecar codex` refuses to start beside it, and in any worktree
  if it is in the main checkout. It starts once yours is committed or moved out.
  Of one of yours that the tool's pattern already hides, `link` and `doctor` say
  so; if nothing in it is private, `git add -f` takes it in. In a `.codex/` that
  the tool made, `link` moves untracked files of yours to the sidecar's
  `.state/moved/`, so move them out first.
- **New worktrees fix themselves.** When a session starts in a worktree that
  lacks `GEMINI.md` or `.codex/`, the hook creates them. Run `oss-sidecar link`
  for what a hook does not repair, such as the entries in `settings.local.json`.
- **`git clean -fdX` and `git stash --all` remove these items** with the other
  ignored files. The next session start reports it, and `oss-sidecar link` makes
  them again, but of `settings.local.json` only the tool's entries: `git clean`
  deletes your own permissions there for good.
- **Tools that read only `.gitignore`**, such as some linters, still see the
  files hidden by `.git/info/exclude`. For a new project, put
  `.claude/settings.local.json` in the public `.gitignore`. **`npm pack` and
  `npm publish` are among them**: without `files` in `package.json`, the package
  gets `.codex/config.toml` and `.claude/settings.local.json`, which hold the
  sidecar's path. List the package's files there. Otherwise put both paths in
  the public `.gitignore`, or in `.npmignore` if the project has one already:
  npm does not read a `.gitignore` beside an `.npmignore`, so a new one would
  let in what the `.gitignore` keeps out, such as `.env`. The guard does not see
  packages.

## Agents

| | Your instructions | Writing the sidecar |
| --- | --- | --- |
| Claude Code | The path of `config.md`, given at session start | Allowed through `additionalDirectories`; each edit still follows your permission mode |
| Codex | The content of `config.md`, given at session start; its path when the file is over 9,000 bytes | Through `oss-sidecar codex`, or `.codex/config.toml` in a trusted checkout |
| Antigravity | `GEMINI.md`, read beside `AGENTS.md` | In print mode, start it with `--add-dir <sidecar>`; without it, 1.6.7 denied the write in `default` mode (see [Things to know](#things-to-know)) |

With `[handoff]` on, every agent also gets the path of the current branch's
note and its verdict: fresh, stale, unknown or missing (see
[Handoff notes](#handoff-notes)).

### Codex

Codex's sandbox lets it write only inside the workspace, so writing the
sidecar needs a grant.

- **`oss-sidecar codex [args...]`** starts Codex with `--add-dir <sidecar>` for
  a new session. Use it in place of `codex`. It passes `resume` and `fork`
  through without the grant, since the session they continue may belong to
  another checkout, and says so. It refuses `-C`, `--cd`, `--worktree`,
  `--remote`, `--cloud` and other subcommands such as `login`; every other
  option goes to Codex as it is, but `--help` alone, which describes this
  command. It also refuses while a `.codex/` there holds untracked files other
  than the tool's, and says why, and how to start Codex all the same.
- **To start it by typing `codex`**, add a shell function, in place of any alias
  of that name. It leaves Codex as it is where nothing is linked and
  `oss-sidecar codex` would refuse:

  ```sh
  codex() {
    if git config --local --get oss-sidecar.store >/dev/null 2>&1; then
      oss-sidecar codex "$@"
    else
      command codex "$@"
    fi
  }
  ```

  For what the command refuses in a linked checkout, such as `login`, and for
  Codex's own `--help`, type `command codex` in place of `codex`. Do not use a
  script named `codex` on your `PATH`: the command would find that script in
  place of Codex, and the two would call each other without end.
- **`/cd` in Codex takes the grant along** to another checkout. Quit and run
  `oss-sidecar codex` there instead.
- **A checkout you trust** also grants the sidecar to sessions started without
  the wrapper, such as from the desktop app, through `.codex/config.toml`. The
  tool never asks you to trust a checkout. Codex reads the file when a session
  starts, so the first session in a new worktree usually has no grant. The file
  grants nothing while your own `config.toml` for Codex sets
  `default_permissions`; `oss-sidecar codex` still adds the sidecar then, unless
  those permissions are read-only.
- **In a trusted checkout, `.codex/config.toml` replaces your user-level
  `writable_roots`** rather than adding to them, so other roots you keep there,
  such as a build cache, are not writable in linked checkouts. `doctor` tells
  you when that happens; pass them with `--add-dir` instead.
- **A resumed session keeps the grant it started with**, even after
  `oss-sidecar unlink`.
- When a write to the sidecar fails with `operation not permitted`, start a new
  session with `oss-sidecar codex`; resuming the old one keeps its permissions.
  The agent is told to say so. In a checkout you have not trusted, `codex exec`
  is read-only unless you pass a sandbox that writes, such as
  `--sandbox workspace-write`, and the grant alone does not change that.

## Handoff notes

Each branch has one note, `<name>.md` in the sidecar's `handoff` directory.
Agents write it, as `config.md` tells them; the tool never writes it. Every
worktree on the branch finds the same note, and other machines get it once you
commit and push the sidecar. `feature/login` becomes `feature%2Flogin.md`; a
name with capitals or other characters gets a short hash.

```markdown
branch: refs/heads/feature/login
head: <full commit id, or unborn before the first commit>

## Next
## Considered and dropped
## Done
```

- **The verdict.** A note is *fresh* when `branch:` and `head:` match the
  worktree's branch and commit, and *stale* otherwise; *unknown* when both are
  unborn, the note or the commit cannot be read, or the check ran out of time.
  Fresh means only that it was written at this commit; it can describe
  uncommitted work.
- **At session start** the agent gets the note's path and verdict.
- **At the end of a turn** you are told, and the agent at its next one, when the
  branch or commit moved and the note is now stale or missing, and when another
  session changed the note since this one last read it. A change made between
  two turns is told at the start of the next one, to the agent alone.
- **After a write** to the current branch's note through a file tool, the agent
  is told what `handoff lint` finds in it, such as a section that is too long.
  In Claude Code and Codex you are told too; in Antigravity the agent alone is,
  before the next model call.
- `oss-sidecar handoff check` prints the verdict for the current branch's note.
- `oss-sidecar handoff lint` checks every note's header, file name and sections.
- `oss-sidecar doctor` lists notes that no local or remote branch of this clone
  matches. One may belong to a branch that another machine has not pushed yet:
  remove by hand only those you no longer need.

## Translations

With `[translations]` in the manifest, agents keep a translation of each public
document in the sidecar. The tool does not translate: it records which
translation belongs to which version of a document, and asks the agent for the
missing ones.

To turn translations on, add the table to the manifest and commit it, add the
rule to `config.md`, and run `oss-sidecar tr status` in the checkout:

```markdown
- When you change a Markdown file of the public checkout, update its
  translation in the same turn, also when a shell command wrote the file, and
  record it with `oss-sidecar tr record`. Leave out a file that Git ignores or
  that `oss-sidecar tr status` lists as excluded.
```

- **One set per branch.** A worktree writes into its own branch's set, the
  sidecar's `translations/<name>/`. Each translation is matched to the exact
  version of the source it was made from, so it still counts after a rebase
  or a squash merge, and on any branch where the source is the same.
- **Within the turn.** When a turn changes a public document and leaves it
  without a matching translation, the Stop hook keeps the turn going once and
  gives the agent the translation's path and the `tr record` command. The TUIs
  show this continuation as a hook problem ("Stop hook reported a problem" in
  Claude Code, "Blocked by hook" in Codex); it is not an error. With a rule in
  `config.md` that asks for the translation in the same turn, the agents tested
  made it there, without that extra step, unless they were asked to change no
  other file.
- **Antigravity's print mode** cannot ask you, so besides `--add-dir <sidecar>`,
  allow `command(oss-sidecar tr)` under `permissions.allow` in
  `~/.gemini/antigravity-cli/settings.json` (a form from its docs, not tried
  here). Do not allow all of `oss-sidecar`: its `codex` command can start Codex
  without a sandbox. Without a rule for the tool, 1.5.25 was denied `tr status`,
  which ended the turn; other commands may need rules too.
- **Not in Git.** Translations stay on the machine that made them, and a new one
  starts with none.

| Command | Effect |
| --- | --- |
| `oss-sidecar tr status [<src>...]` | Lists each document as matching, missing, stale, modified or excluded, and what `promote` would copy |
| `oss-sidecar tr record <src> --source-sha <sha>` | Records a translation as made for the source with that SHA-256; the agent runs it |
| `oss-sidecar tr promote [<src>...] [--dry-run]` | Copies matching translations from other sets into this branch's set |
| `oss-sidecar tr prune [--dry-run]` | Deletes translations of deleted branches' sets that other sets make redundant |

`tr status` calls a translation *missing* when there is none, *stale* when one
exists only for another version of the source, or in another language or with
another suffix, and *modified* when it was edited after it was recorded. A file
in the branch's own set that was never recorded is listed as *unrecorded* when
another set has a match with other content. A set holds one version of each
translation, so a document can become stale on a branch that never touched it,
once the default branch has a newer version and its translation; it matches
again when the branch takes in that change.

After merging a branch, run `tr promote` on the default branch, so its set holds
the merged translations. Then delete the branch, run `git fetch --prune` so that
no remote-tracking ref keeps it, and run `tr prune`. `prune` deletes a
translation that another set still keeps, and one for another version of a
document than the checkout has, or another language or suffix than the
manifest's, when another set has the translation that matches there. That can be
the only copy of a translation, as of a version on a branch you have not
fetched; an agent can make it again from the source. `prune` lists the rest, for
you to remove by hand if you do not need it.

## Project hooks

Two scripts of yours can run in one project, whichever agent works there. Put
them, executable, in the sidecar's `.sidecar/hooks/`:

| | `after-write` | `before-stop` |
| --- | --- | --- |
| Runs | after a file tool wrote a file in a worktree of this clone, once for each, wherever the session started | when a turn ends, if the session's worktree changed since the last run |
| Gets | the file's path as `$1`, its content on stdin | nothing |
| Prints | the content the file should have | what went wrong, if anything |
| Exit 0 | the file gets that content; if there is none, it stays | the turn ends |
| Exit 126 or 127, as for a command that cannot run | the file stays as it is, and `doctor` tells it | the turn ends, you are told, and it runs again at the next end of a turn |
| Any other exit | the file stays as it is, and nobody is told | the turn goes on once, with the end of the output as the reason |
| Time | 60 seconds for all files of one tool call | 600 seconds |

Both run at the root of the worktree, with `OSS_SIDECAR_AGENT` set to `claude`,
`codex` or `antigravity`. For a Rust project they could be:

```sh
#!/bin/sh
# .sidecar/hooks/after-write
case $1 in
  *.rs) exec rustfmt --edition 2024 ;;
esac
```

```sh
#!/bin/sh
# .sidecar/hooks/before-stop
cargo clippy --quiet --locked --all-targets -- -D warnings
```

Then run `oss-sidecar approve` in the checkout, at a terminal. It shows the
scripts and asks; hooks run only what you approved, so run it again after you
change one. The approval counts for this clone, until you link it to another
sidecar or run `unlink`. A script that you remove from the sidecar no longer
runs; `approve` then takes back its approval too, which would otherwise count
again for a new script of that name.

- **Approving lets code in the checkout run by itself**, outside the agent's
  sandbox and permission checks. An agent or a branch you check out can change
  what the scripts call, such as `build.rs`. Look at other people's branches in
  another clone, where nothing is approved. In Codex, a script can start itself
  again under `codex sandbox` to write only in the checkout and the temporary
  directories.
- **A failure that is not mended is told**, to you at once and to the agent at
  its next turn; in Antigravity, only to the agent. The check does not run again
  until something changes, unless another agent ends a turn there.
- **For a session without these scripts**, such as a review, start the agent
  with `OSS_SIDECAR_PROJECT_HOOKS=off`, or the server where Antigravity connects
  to a shared one. The tool's own hooks go on, and still make `GEMINI.md` and
  `.codex/` in a new worktree; for a session that should write nothing, work
  only inside a clone that is not linked.

## The guard

The snippet from `oss-sidecar setup git` runs the guard on `pre-commit`,
`pre-merge-commit`, `commit-msg` and `pre-push`. It acts only in a clone with a
link, or with what an unfinished `unlink` left, and stops the command when what
you commit or push contains:

- the sidecar's absolute path, or its form from `~/`, `$HOME/` or `${HOME}/`,
  also where your home directory is a symlink
- the sidecar's directory name
- a word in the manifest's `[guard] forbid`
- the sidecar's `config.md`, under any name, but only all of it as it is now,
  and not when it cannot be read or is a symlink

It does not know the name of the sidecar's own repository. Where that differs
from the directory name, add it to `forbid`.

At commit time it checks the staged added lines, the names of added, copied
and renamed files, symlink targets, and the message. Before a push it checks
every commit not yet published, with its full message, the destination ref
names and tag messages. Commits that the public repository's remote-tracking
refs or the destination already hold count as published; in a clone that has
not fetched the public repository, the first push checks the whole history.

- **It catches accidents.** `git commit --no-verify` and `git push --no-verify`
  skip it, and it does not see pull request bodies or comments written on
  GitHub. An app that brings its own Git older than 2.54, as a graphical client
  may, commits and pushes without it and says nothing.
- **A name meant to be public.** When the project holds the sidecar's directory
  name on purpose, give the sidecar's directory another name, as under "The
  sidecar moved" in [More situations](#more-situations). For a forbidden word,
  take it out of `[guard] forbid`; the built-in template puts `handoff/` there.

## Commands

| Command | Effect |
| --- | --- |
| `oss-sidecar new <checkout> [--name <dir>] [--public <id>] [--template <name>] [--remote]` | Creates a sidecar beside the main checkout from a template, commits it, and links it (see [Quick start](#quick-start)) |
| `oss-sidecar link [<checkout>]` | From the sidecar, links the checkout, whose path it needs; from a linked checkout, repairs every worktree of the clone. Safe to run again |
| `oss-sidecar unlink [--dry-run]` | Removes the link and the connection; the sidecar stays. `--dry-run` prints the actions without taking them |
| `oss-sidecar doctor` | Says what is wrong with the link, the connection, the sidecar and the guard's hooks in this clone; changes nothing |
| `oss-sidecar doctor --global` | Checks the hook registration of each agent and of Git, and asks Codex whether it runs the hooks. Codex then writes logs and databases of its own, in its home unless configured otherwise |
| `oss-sidecar approve` | Shows the sidecar's hook scripts, asks, and lets hooks run them in this clone (see [Project hooks](#project-hooks)) |
| `oss-sidecar codex [args...]` | Checks `.codex/`, then starts Codex with the sidecar writable (see [Codex](#codex)) |
| `oss-sidecar handoff check` / `lint` | Checks the current branch's note, or every note (see [Handoff notes](#handoff-notes)) |
| `oss-sidecar tr status` / `record` / `promote` / `prune` | Manages translations (see [Translations](#translations)) |
| `oss-sidecar where store` / `public [<checkout>]` | Prints the sidecar's or the checkout's root, for scripts in the sidecar. Run in the sidecar, `public` needs the checkout's path, which it checks |
| `oss-sidecar setup <agent>\|git [--exe <path>]` | Prints the snippet to register the hooks. `--exe` registers an executable other than the `oss-sidecar` on `PATH` (see [Installation](#installation)) |
| `oss-sidecar --version` | Prints the version |

Every command exits 0 when nothing needs attention, 1 when something does, 2
when it could not do its work, and 130 when interrupted, or 143 or 129 when
SIGTERM or SIGHUP ended it. `doctor`, `tr status` and the `handoff` commands
print one line per finding. `oss-sidecar hook` and `oss-sidecar guard` are what
the registered hooks call; you do not run them yourself. `guard` exits 1 to stop
the Git command, and `hook` always exits 0. `codex` exits 2 when it does not
start Codex, 0 for `--help` alone, and otherwise as Codex does.

## Templates

`new` copies the built-in template, or with `--template <name>` the directory
`~/.config/oss-sidecar/templates/<name>/`, laid out as the sidecar. A template
needs:

- `.sidecar/manifest.toml`, without `version` and `public`, which `new` fills
  in
- `config.md`, at most 24,000 bytes, the most Antigravity reads of a rule file

`new` commits every file of the template, also those that its `.gitignore` or
your own ignore rules cover, so keep nothing there that should not get into the
sidecar. A script stays executable.

The built-in template turns on handoff with English sections and adds the
path of the handoff directory to the guard's words. The language of the
sidecar and of the handoff's sections is the template's choice, not the
tool's. Changing a template does not change sidecars made from it.

## More situations

- **Another machine.** Clone both repositories, and run
  `oss-sidecar link <checkout>` in the sidecar. Register the hooks there too,
  and run `oss-sidecar approve` in the checkout where the sidecar has
  [hook scripts](#project-hooks): what you approved counts for one clone.
  Translations, hook state, agent trust and Claude Code's saved permissions stay
  per machine.
- **The sidecar moved**, or got another name. Run `oss-sidecar link <checkout>`
  in it, where it is now, for each clone linked to it, and commit and push
  nothing in a clone until that succeeds for it. Until then agents get nothing
  from the sidecar there, and `doctor` says so; the guard still looks for its
  old path and name, but not for the new ones, the words in `[guard] forbid` or
  a copy of `config.md`.
  - Inside another repository's working tree, first add the new path to that
    one's `.git/info/exclude`, not to a `.gitignore`, which would publish the
    name. Move the sidecar once `git check-ignore <new path>/` there prints the
    path; else a `git add` there would take the sidecar, its name included.
  - Where it is itself a linked worktree, see "Moving a worktree" below first.
- **The public repository moved**, or got another name. Change the remote's URL
  in each clone and `public` in the manifest together, and commit `public`.
  While no remote of a clone matches `public`, the link fails its check, the
  hooks say so in Claude Code and Codex, and the guard stops every commit there,
  and every push that does more than delete. In a checkout that has no remote
  yet, run `oss-sidecar link` there after changing `public`.
- **From a private repository to the public one.** After you point a remote from
  the first to the second with `git remote set-url`, run
  `git fetch --prune <remote>`, naming that remote, before you push. Until then
  the guard takes what the private one held as published, and does not check it.
  So it does with what you pushed, before the guard was set up, through a remote
  that fetches from the public repository and pushes to a private one: give the
  private one a remote of its own, and then run that command for the public one
  too.
- **Removing a worktree** needs no `unlink`: `git worktree remove` deletes the
  connection with it.
- **Moving a worktree**, of the checkout or of the sidecar, without
  `git worktree move`: run `git worktree repair` in it before
  `oss-sidecar link`; `git worktree prune` would delete its index.
- **Unlinking.** `oss-sidecar unlink` works from any worktree and acts on the
  whole clone; run it in the checkout, not in the sidecar. It removes only items
  that still match what the tool made, and lists the rest.
  - While one of these items holds the sidecar's path or a copy of `config.md`
    in the index or at HEAD, it changes nothing and says so; it looks into no
    other file and no earlier commit, which the guard no longer checks
    afterwards. Nor does it find a copy when `config.md` is a symlink or cannot
    be read, as when the sidecar is gone: look into the index and HEAD yourself
    first.
  - **Until it exits 0, push nothing**, and commit only what takes such a path
    or copy out: once the link is gone, the guard no longer looks for the words
    in `[guard] forbid`.
  - A stash that it names brings the connection back when you pop it, also after
    a later `unlink` exits 0 and with no guard left, so take only your own files
    out of it.
  - A `GEMINI.md` or `.codex/config.toml` of yours that the tool's pattern hid
    is in sight of Git afterwards, as an untracked file, unless it leads to the
    sidecar.
  - It keeps the sidecar, the project's `.gitignore`, the global hooks and
    Codex's trust in the checkout. Open sessions keep the instructions already
    in their context.

## Things to know

- **`config.md` steers every later session, and any agent can rewrite it.**
  At session start Claude Code and Codex tell you when `config.md` or the
  manifest has uncommitted changes; for Antigravity, `doctor` reports them.
- **The link check catches a wrong sidecar, not a hostile agent.** An agent
  that can write `.git/config` and the manifest can change both.
- **Antigravity's print mode is not confined to the workspace.** Without
  `--add-dir` or a prompt, 1.6.7 wrote in the system temp directory, and 1.5.25
  also beside the workspace, where a sidecar normally is. Without `--add-dir`,
  1.6.7 was denied a write there in `default` mode, and a read there in
  `accept-edits` mode; each ended the turn with no reply, yet with exit code 0.
  In `auto` mode, the default for accounts that have it, it writes a file
  outside the workspace without asking if the file is in a Git repository, as
  the sidecar is, or the change only adds content (its changelog, not measured).
  Writes outside the workspace are not measured in `accept-edits` mode without
  `--add-dir`, in interactive mode, from an untrusted launch workspace, in the
  IDE or in Antigravity 2.0.
- **Antigravity shows you no notices.** What the hooks of the others tell you at
  the end of a turn reaches only the agent there, at its next turn, if anyone. A
  link that fails its check, or a hook's failure in the log, is told by
  `oss-sidecar doctor` alone, and a hook that ran out of time nowhere.
- **A `CLAUDE.local.md` can stop Claude Code from reading the project's
  `AGENTS.md`.** The tool does not use one, and `link` and `doctor` report one
  that points into the sidecar.
- **Hooks hold an agent only briefly**, but for your own scripts. A hook that
  fails or runs out of time lets the agent go on and names `oss-sidecar doctor`.
  Failures go to the sidecar's `.state/hook-errors.log`, but for running out of
  time, which only the notice tells; `doctor` reports them until you delete the
  file.

## Documentation

[docs/design.md](docs/design.md) gives the design in full: the reasoning behind
each choice, what was measured with each agent and version, and what is not
measured yet. [CONTRIBUTING.md](CONTRIBUTING.md) says how to work on the tool:
running the tests and checks, and making pull requests.

## License

MIT
