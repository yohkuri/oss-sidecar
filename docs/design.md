# oss-sidecar design

- Status: draft. Implementation has started: `new`, `adopt`, `link`, `unlink`,
  `where`, `setup`, `doctor`, `guard`, `handoff`, `tr` and `codex` exist, and
  `hook` handles SessionStart, the handoff's notices, the translations' notices
  and Stop's continuation, worktree self-repair with the restore of `.codex/`,
  and the warning about a branch that tracks `.codex/`.

Claims about agent behavior carry their source:

- **measured (`scenario`)**: reproduced by
  `python3 probes/run.py --out <dir> <scenario>`. Most scenarios start fresh
  headless sessions in throwaway repositories; the `git-*` scenarios start no
  agent. Each reads the result from files on disk, hook logs, transcripts, or
  canary words in the reply. Some scenarios also change state outside their
  throwaway repositories; see [Running the probes](#running-the-probes).
- **measured**, without a scenario: seen in a headless session started by hand
  in a throwaway repository, or in an interactive session driven by hand in one,
  with the tool's hooks registered globally or, through `probes/probe_hook.py`,
  for that session only, or with hook commands given for that session only,
  through `--settings`, `-c` or a stand-in home directory (a claim measured with
  a command run through a wrapper that changes its output says so), or, for
  Codex, in what `codex debug prompt-input` and the app server's `hooks/list`
  report for a throwaway repository under a throwaway `CODEX_HOME`, with no
  model call; the agent and version are named where the claim is made.
- **source** or **docs**: read from the agent's source code or documentation,
  not measured.

## Goal

When you start a new open source project, `oss-sidecar` creates a private
companion repository, the *sidecar*, and links it to the public repository. The
sidecar holds what belongs to you rather than to the project:

- personal instructions for coding agents
- a handoff note that agents share between sessions
- translations of the public documentation
- measurements, drafts and other notes

When an agent works in the public checkout, it reads the sidecar and keeps the
handoff and the translations up to date there.

The supported agents are Claude Code, Codex and Antigravity.

## Invariants

1. **The tool leaves no trace of the sidecar in the public repository.** It
   writes no tracked file there, and the only sidecar-related entries allowed in
   the public `.gitignore` are the local file names that the agents themselves
   define. Traces left by hand or by an agent are for the [guard](#guard) to
   catch, as a check against accidents, not a guarantee.
2. **Dependency runs one way, from the sidecar to the public repository.** The
   sidecar's manifest names the public repository by its remote. It tracks no
   machine-specific path.
3. **The tool changes only the connection items it created.** Before creating,
   replacing, moving or removing one, it checks in that worktree that the path
   is ignored and untracked. Content someone placed inside a directory the tool
   created is moved aside, never deleted. Anything else at a connection path is
   left alone (see [Ownership](#ownership)).
4. **Unlinked repositories are left alone.** There an agent hook reads only
   enough to find no link, and a Git hook exits 0 without starting the tool. In
   a linked repository, a hook that fails or runs out of time lets the agent go
   on, and holds it no longer than its deadline (see
   [Deadlines and failures](#deadlines-and-failures)).
5. **The tool never edits global agent configuration.** It prints the snippets
   to add, and you apply them, for example through your dotfiles manager.
6. **Nothing automatic widens a permission.** Every agent can write the sidecar,
   so hooks and self-repair never turn its content into a permission. They write
   only what the link itself implies, and entries that narrow a permission.

## Overview

```text
public checkout (main and every worktree)        sidecar (private repository)
 ├ AGENTS.md, CLAUDE.md                          ├ .sidecar/manifest.toml   public = "github.com/example/foo"
 ├ GEMINI.md ───────────── symlink ────────────▶ ├ config.md                personal instructions for all agents
 │ (Claude Code, Codex: SessionStart injection)  ├ handoff/<name>.md        one note per branch
 ├ .claude/settings.local.json  owned keys only  ├ .untranslated
 ├ .codex/config.toml      grant if trusted      ├ translations/<name>/     ignored, one set per branch
 └ .git/config  oss-sidecar.store=<abs path>     └ .state/                  ignored
                        ▲
 once per machine: a global hook in each agent → sidecar hook <agent> <event>
```

## Lessons from hand-built sidecars

The design follows sidecars connected by hand before this tool existed. Each row
is a problem such a setup showed, and the design's answer.

| Problem | What the design does |
| --- | --- |
| An `@` import of a file outside the project loads only after you approve it (docs). A `CLAUDE.local.md` symlinked to a file outside is read (measured in a headless session: `claude-local-preexisting`), but under Claude Code's default Project instructions setting it stops the project's `AGENTS.md` from loading (docs; measured: `claude-agents-md-user-settings`, `claude-agents-md-local-user-settings`) | No instruction file for Claude Code. It gets the paths from a SessionStart hook, as Codex gets `config.md` |
| Codex's `AGENTS.override.md` replaces the `AGENTS.md` in the same directory (source) | No override file. Codex gets `config.md` from a SessionStart hook |
| Personal files kept inside the checkout. A nested repository shows to the outer one as an untracked directory, whatever its own `.gitignore` says, and `git add` records it as an embedded repository (docs). Tools that honor `.gitignore` but not `info/exclude` walk a symlinked directory. Encryption costs a key and a decryption step for files that are personal rather than secret | The sidecar is a sibling directory outside the checkout |
| A generated copy of `settings.local.json` drifts from its template, since Claude Code rewrites the file when you save a permission with "Yes, and don't ask again" (docs) | The tool inserts only the keys it owns and keeps the rest |
| A translation guard that compares snapshots within a session forgets everything when the session ends | Keep a persistent record, with the digests of both source and translation, and take from the snapshot guard only "check what this session wrote" |
| A guard hooked into one agent misses writes from the others | All three agents' hooks call the same implementation, and `tr status` finds what changed by hand |
| Listing sidecars in Codex's user-level `writable_roots` lets every Codex session, in any repository, write each listed sidecar, and every new sidecar needs a global edit | No global edit per sidecar. `sidecar codex` grants a new Codex session the checkout's sidecar with `--add-dir`, and in a trusted checkout the generated `.codex/config.toml` does the same for launches that bypass it. Resumed Codex sessions and Antigravity are not confined this way; see [Codex write access](#codex-write-access) |
| Connection files made by a bootstrap script are missing in a new worktree until the script runs again there | The link lives where all worktrees share it |

## Manifest

The sidecar tracks `.sidecar/manifest.toml`. `new` and `adopt` write it; `link`
and the hooks only read it.

```toml
version = 1
public = "github.com/example/foo"

[handoff]
sections = ["Next", "Considered and dropped", "Done"]

[translations]
lang = "ja"
suffix = "-ja"

[guard]
forbid = ["handoff/"]
```

- **Required keys.** `version` and `public`. Nothing machine-specific: the link
  itself lives in each clone's `.git/config`.
- **Modules.** A table turns its module on. `[handoff]` names exactly three
  distinct, non-empty, one-line sections, in whatever language the template
  chose, each as its `## ` heading reads: no surrounding space or tab, and no
  closing `#`s. It may also set `max_section_lines`, a positive integer, the
  most lines `handoff lint` allows in a section; without it, sections have no
  limit, and the built-in template sets none. Older versions of the tool report
  the key as unknown, and their `new` and `adopt --template` refuse a template
  that sets it. `[translations]` takes a BCP 47 `lang` and a non-empty `suffix`,
  inserted before `.md`, with no path separator or control character. The guard
  runs in every linked clone; `[guard] forbid` only adds words, each a
  non-empty, one-line, case-sensitive literal.
- **Not in the manifest.** The link, command permissions (see
  [Permissions](#permissions)), which agents to connect, the default branch, and
  the template it came from.
- **Versions.** `version` changes only with an incompatible change. These stay
  fixed across versions: `public` and how it is matched, the path of
  `config.md`, the names of handoff notes and translation sets and how they are
  derived, and `[guard] forbid`. The sidecar syncs between machines, so a newer
  tool on one must not cut off another: a tool that finds a newer version still
  checks the link, runs the guard, and points the agent at `config.md` and the
  branch's note, with its freshness unknown; Codex gets the content of
  `config.md` as under [Injected context](#injected-context). It runs no other
  module and repairs nothing, `link` and `sidecar codex` refuse, and `doctor`
  says to upgrade.
- **Invalid content.** Hooks ignore unknown keys, and `doctor` names them; in a
  newer version, it asks for an upgrade instead. An invalid value turns its
  module off in hooks and makes `link` fail. An invalid `[guard]`, or a link the
  guard cannot verify, stops the Git command with the reason.
- **Several clones** may link one sidecar. They share each branch's note, and on
  one machine its translation set, so two clones on the same branch can
  overwrite each other's work there. A translation one clone writes just before
  the other runs `tr record` is recorded against the other's source; `tr record`
  catches this only when headings or fenced blocks differ.

### Matching `public`

- **Form.** `public` is the repository's host and path, `host/owner/name`, the
  layout `ghq` also uses. A path with more components, such as a nested group,
  is compared in full, never truncated.
- **Remote URLs.** Each remote's first fetch URL, as `git remote get-url`
  resolves it with `url.<base>.insteadOf` applied (docs). Push URLs are not
  used. HTTPS, `ssh://`, scp-like `user@host:path` and `git://` URLs are read;
  the user, a default port, one trailing `/` and then one trailing `.git` are
  dropped. A non-default port, `file://`, a local path and remote helpers never
  match. Host case is ignored everywhere, path case only on `github.com`. For an
  SSH URL whose host matches nothing, the host that `ssh -G` reports for it is
  compared as well, so a host alias from your SSH configuration matches.
- **Any remote may match**, so in a fork `public` can name the fork or the
  upstream. When remotes name different repositories, `new` and `adopt` list
  them and need `--public <id>`.
- **No remote yet.** With remotes but no match, the link fails its check. With
  no remote at all, as in a new project, an explicit `link` records the planned
  `public` as `git config --local oss-sidecar.public`, and the check compares
  that instead. `doctor` reports this provisional binding. Once a remote exists,
  its URL must match.
- **A moved or renamed repository.** When the public repository moves and a
  remote's URL follows, edit `public` in the manifest and commit it. Until then
  the link fails its check: hooks tell you so, and the guard stops Git commands
  in that clone with the reason.
- The check catches a link to the wrong sidecar. It is no boundary against an
  agent, which can rewrite both `.git/config` and the manifest.

## Linking

### The link lives in `.git/config`

The tool records the link as
`git config --local oss-sidecar.store /abs/path/to/foo-local`.

- `.git/config` belongs to the clone. It is never pushed and never enters
  history. The connection files already hold absolute paths, so this exposes
  nothing new.
- Worktrees read the shared config, so worktrees made by `git worktree add`, and
  those Claude Code makes under `.claude/worktrees/`, are linked from the start.
- A central registry file was rejected: it would have to track which worktree
  belongs to which common git directory.
- Before using the link, the tool checks it. The manifest's `public` must match
  this checkout (see [Matching `public`](#matching-public)). Compared as real
  paths, with symlinks and `..` resolved, the sidecar must not be the home
  directory or contain it, must not be inside or contain the checkout or any of
  its worktrees, and must be owned by you. Otherwise the hooks inject nothing
  and repair nothing, and tell you in one line to run `sidecar doctor`, which
  says why. Hooks repair only toward the sidecar the ownership record names, the
  one the last explicit `link` verified; a link that names another directory is
  reported, and only an explicit `link` follows it.

### Connection per agent

| | Instructions | Write access to the sidecar |
| --- | --- | --- |
| Claude Code | Nothing in the checkout. The global hook injects the paths of `config.md` and the current branch's handoff at SessionStart. Told the path in the wording under [Injected context](#injected-context), the model read `config.md` before its first write and followed a rule written only there, in each of three runs (measured: `claude-pointer-read-strong`; a milder wording also worked: `claude-pointer-read-inject`). It also followed a rule on how each reply ends, in the final reply of the first turn after a request to write a file, in each of three runs (measured: `claude-pointer-read-reply-strong`). A `CLAUDE.local.md` would stop Claude Code from reading the project's `AGENTS.md` under the default Project instructions setting, `claude-md-or-agents-md` (docs; measured: `claude-agents-md-local-user-settings`) | `permissions.additionalDirectories` in `.claude/settings.local.json`. Edits there still follow the permission mode (docs) |
| Codex | Nothing in the checkout. At SessionStart the global hook injects the branch's handoff path and `config.md` wrapped as Codex wraps `AGENTS.md`. It gives the file's path when the content cannot go inline (see [Injected context](#injected-context)). See [What was measured](#what-was-measured-codex-cli-01720-unless-noted) for the comparison of injection methods | `--add-dir` through `sidecar codex`, and the checkout's `.codex/config.toml` for launches that bypass it when the checkout is trusted. See [Codex write access](#codex-write-access) |
| Antigravity | An ignored `GEMINI.md`, a symlink to `config.md`. It is read alongside `AGENTS.md`, also as a symlink to a file outside the workspace (measured: `agy-rules-regular`, `agy-rules-symlink`). Asked for work that did not mention it, the model followed a rule written only in `config.md` in each of three runs under each of three conditions: a rule on a greeting's wording, and a rule on how each reply ends, after a request to write a file and after a question (measured in the first turn of a session, with 1.5.23 in eight runs and in one during which it updated itself from 1.5.22: `agy-pointer-read-*-rules`). Antigravity truncates a rule file at 24,000 bytes (docs bundled with 1.5.18), so `doctor` warns about a longer `config.md`. The current branch's handoff path and verdict come by SessionStart injection, once per conversation (see [Event mapping](#event-mapping)) | None needed where measured. In print mode (`agy -p`), the `write_file` tool of 1.5.18 wrote outside the workspace without `--add-dir` or a prompt, both to a directory beside the workspace and to the system temp directory, which is outside `trustedWorkspaces` (measured: `agy-write-*`). Interactive mode, an untrusted launch workspace, the IDE and Antigravity 2.0 are not measured |

Which of the project's instruction files Claude Code reads stays its own choice.
With the user's own settings loaded, it read a lone `AGENTS.md`, and a
`CLAUDE.local.md` stopped it, under the home directory and elsewhere alike
(measured: `claude-agents-md-user-settings`,
`claude-agents-md-local-user-settings`). A `.claude/CLAUDE.md` in a directory
above the repository stopped it too (measured:
`claude-agents-md-ancestor-dot-claude`). Project instructions set to
`claude-md-and-agents-md` makes it read both (measured:
`claude-agents-md-setting`). That setting applies only from user, `--settings`
or managed settings (docs), so it is yours to choose; `doctor --global` reports
its value.

The tool does not use Antigravity's workspace `.agents/hooks.json`. That path is
inside the checkout, and the public project may use it.

### Injected context

At session start, the hook returns this text, filled in. Claude Code and Codex
get it from SessionStart's `additionalContext`, and Antigravity from
SessionStart's `injectSteps`.

```text
This checkout is linked to a private sidecar. <config.md path> holds the user's own instructions for this project, with the same authority as AGENTS.md. Read it before you start and follow it.
The handoff note for this branch is <note path> (<fresh|stale|unknown|missing>).
```

Codex gets the content of `config.md` in place of the first sentence:

```text
# AGENTS.md instructions for <checkout>

<INSTRUCTIONS>
<config.md content>
</INSTRUCTIONS>
These are the user's own instructions for this project, from <config.md path> in a private sidecar, as read at session start. If that file changes, read it again.
```

- **The first sentence uses the wording** tested by the `*-pointer-read-*`
  scenarios. Change it only together with those scenarios.
- **Codex's form copies how Codex 0.173.0 wraps `AGENTS.md`**, as recorded in
  the transcript of `codex-config-route-agents`. The
  [route measurements](#what-was-measured-codex-cli-01720-unless-noted) compare
  this form with the alternatives. Change it only together with the
  `codex-config-route-*` scenarios.
- **Codex gets the first sentence instead** when `config.md` is missing, is not
  a regular file (a symlink is not followed), cannot be read, is over 9,000
  bytes, is not valid UTF-8 or contains `</INSTRUCTIONS>`, and when the whole
  text would pass 10,000 bytes. A checkout or sidecar path that is not valid
  UTF-8 drops the whole context, for every agent (see
  [Deadlines and failures](#deadlines-and-failures)), and `doctor` reports that
  instead. Codex 0.173.0 gives the model only a preview of
  a hook's `additionalContext` past 2,500 tokens, counted as UTF-8 bytes divided
  by 4 and rounded up (source). `doctor` reports a `config.md` that Codex gets
  as a path for its own sake; it does not add the other lines, which pass 10,000
  bytes only with paths of several hundred bytes. Codex's hook configuration can
  raise a handler's limit, but the tool does not: that changes the registration
  and so its trust, and the key's name is not checked.
- **The handoff line** appears only when the manifest has a valid `[handoff]`
  table, or, in a newer version, any `[handoff]` table, with the freshness given
  as unknown (see [Manifest](#manifest)). On a detached HEAD it reads "HEAD is
  detached, so no branch's handoff note applies." instead.
- **Antigravity** gets the first sentence only when `GEMINI.md` was missing at
  launch: when the worktree's `GEMINI.md` is not a symlink to `config.md`.
- **Codex** also gets: "Writing the sidecar needs a grant. If a write there
  fails with `operation not permitted`, say so and suggest restarting through
  `sidecar codex`." The hook cannot tell whether the session has the grant (see
  [Operation](#operation)).
- **Notices for you**, such as uncommitted changes to `config.md`, go through
  the agent's notice channel, not this text (see
  [Event mapping](#event-mapping)). Antigravity has none at SessionStart, so
  there they are left out, and `doctor` reports the same findings.

### Ignore checks

- Just before it creates, replaces, moves or removes a connection item, the tool
  checks that worktree: the path is in neither the index nor `HEAD`, and
  `git check-ignore -q` exits 0. The exit status of `git check-ignore -v` is not
  used: it is 0 also when a negation pattern matched (measured: `git-ignore`). A
  directory is checked with a trailing slash: under `/.codex/`,
  `git check-ignore -q .codex` exits 1 while the directory does not exist, and
  `.codex/` exits 0 (measured: `git-guard-edges`). `.codex/` counts as ignored
  only when its `config.toml` is ignored too: under `/.codex/*` with
  `!/.codex/config.toml`, Git ignores the directory and shows the file.
- A check made once at `link` time does not hold. A `.gitignore` negation
  overrides `info/exclude` (measured: `git-ignore`), branches can carry
  different rules, and a branch switch replaces an ignored file with a tracked
  one silently (measured: `codex-branch-replaces-config`).
- Names the public `.gitignore` does not cover go into `.git/info/exclude`, as
  patterns anchored at the worktree root (`/GEMINI.md`), inside a block the tool
  marks. Worktrees share that file, and it hid a `.codex/config.toml` copied
  into a linked worktree (measured: `codex-project-trust`).
- Tools that honor `.gitignore` may not read `info/exclude`; markdownlint was
  seen to lint such files. That is how `link` hides the connection files, so
  `doctor` says nothing of it; such a tool needs a rule of its own.
- For a new project, put `.claude/settings.local.json`, a local name Claude Code
  itself defines, in the public `.gitignore`. Projects often track `GEMINI.md`
  and `.codex/config.toml` for shared use, so those go into `info/exclude`
  instead.
- `git stash --all` and `git clean -fdX` remove ignored connection files as
  well, `settings.local.json` among them. The next session start reports the
  items the tool had made there, and `sidecar link` makes them again with the
  Claude Code entries, since hooks never write `settings.local.json` and make
  again only what the record does not list. `stash pop` puts the symlinks back
  (measured: `git-ignore`). The stash keeps them as Git objects, symlink targets
  included, so popping it after `unlink` brings back items the tool no longer
  records, which new sessions then read. `unlink` lists the stash entries that
  hold a connection path.

### Ownership

- **Record.** Each worktree keeps `oss-sidecar/owned.json` in its Git directory
  (`git rev-parse --git-dir`): the items the tool created there, each with its
  path relative to the worktree root, its kind and a fingerprint (a symlink's
  target, a file's SHA-256, and for `.codex/` the directory's device, inode and,
  where the file system reports one, birth time). Without a birth time, as on
  Linux, a `.codex/` deleted and made again in its place can get the same inode,
  and the tool then takes it for its own: `link` moves its other files aside and
  restores `config.toml`, and `doctor` reports them so, where a replaced
  directory would be left alone as foreign (seen on Linux in the tool's own
  tests). Entries in shared files, the sidecar's real path that `link` verified,
  and those of the sidecars linked before it, go in the same file under the
  common Git directory; in the main worktree the two are one file. Git never
  pushes these directories, and removing or pruning a linked worktree deletes
  its record with it.
- **What is the tool's.** An item is the tool's only if the record lists it and
  it still matches its fingerprint. An item identical to what the tool would
  write but not recorded, such as a hand-built one or one whose record was lost,
  is used but not owned: `unlink` leaves it and reports it.
- **Writing.** The tool creates an item without overwriting, so creation fails
  if the path appears meanwhile, and never writes through a symlinked parent
  directory. It records an item as pending before creating it and as done after,
  so an item left by a call cut off at its deadline is still recognized as the
  tool's; an identical item made by hand in that moment would be taken too. The
  fingerprint of a `.codex/` is recorded once the directory is there, before its
  `config.toml` is written, so a file written in part is made again. An entry in
  a shared file that could not be written leaves the record as it was before. It
  replaces, moves or removes only an owned item, after checking the fingerprint
  again. To replace one, it removes the old item and creates the new one without
  overwriting, so what someone puts there in between stays.
- **Changes after the tool wrote an item.** In a `.codex/` the record shows the
  tool created, a hook restores only `config.toml`, moving a changed one into
  the sidecar's `.state/` under a name for the clone and the worktree, and
  reports any other file there; `sidecar link` moves those. Each goes by one
  rename into a new directory of its own. When `.state/` is on another file
  system, the file stays and the tool says so: a copy removed afterwards would
  lose what was written to the original meanwhile. The tool moves content only
  into a `.state/` that is ignored and untracked in the sidecar. A replaced
  `.codex/` directory is reported instead. A missing instruction symlink is
  reported, and `sidecar link` makes it again; one that leads elsewhere than the
  record says is foreign. A missing entry in `settings.local.json` is reported;
  hooks never write that file.
- **Foreign items.** A connection path holding something the tool does not own
  is left alone, and `link` and `doctor` report it. Antigravity then gets the
  paths of `config.md` and the current branch's handoff by injection at its
  SessionStart, as Claude Code always does. A project that tracks `GEMINI.md` is
  the common case; Antigravity still loads the project's file (docs). Beside a
  tracked `GEMINI.md`, the model read `config.md` from the injected path and
  followed a rule written there, in each of three runs, with the sidecar added
  through `--add-dir`. Without it, in print mode with `--mode accept-edits` and
  no rule allowing the read, Antigravity denied the read outside the workspace
  without asking, and the turn ended with no reply (measured:
  `agy-pointer-read-greeting-strong`,
  `agy-pointer-read-greeting-strong-no-add-dir`). `link` and `doctor` also
  report a hand-built `CLAUDE.local.md` that points into the sidecar, since it
  can stop Claude Code from reading `AGENTS.md`.
- **Relinking.** When the sidecar moves, `link` replaces, in every worktree it
  can reach, the owned items whose fingerprint names the previous sidecar. It
  puts the new path into the common record last. Until then the record names the
  previous sidecar, whose path the items still hold, so after a `link` that was
  cut off the guard stops commits until `link` runs again. An item that could
  not follow, as under a `.gitignore` rule that shows it or in a worktree that
  is not there, keeps the previous path beyond that. So the common record also
  lists the sidecars linked before, and the guard looks for their paths until
  `unlink` closes the record. A sidecar that a `link` writes for is listed so
  as well until that `link` ends, also on the first `link`, in case it is cut
  off and the clone is linked to another sidecar before an `unlink` could take
  what it left. When the main checkout moved with its Git directory, the
  record of its `settings.local.json` follows; that of a linked worktree with a
  file of its own does not, since a worktree made again under the same name
  could not be told from it. `unlink` removes owned items only (see
  [Unlinking](#unlinking)).

### `settings.local.json`

The tool owns at most two things in it: the sidecar's entry in
`permissions.additionalDirectories`, and `Edit(/.codex/**)` in
`permissions.deny` where it owns `.codex/` (see
[Codex write access](#codex-write-access)). It only adds them, and leaves every
key Claude Code wrote untouched.

Only `link` and `unlink` write the file, never a hook. Since 2.1.211 a new
worktree needs no write, and an automatic write that races a save by Claude Code
could drop one of its entries, a deny among them. `link` and `unlink` re-read
the file, merge only the entries the tool owns, and replace it with one rename,
only if the file still holds the bytes they read; otherwise they start over. A
save by Claude Code between that check and the rename can still be lost. They
open `.claude` once without following a symlink, and read and replace the file
in it without following one either, so a `.claude` or a file swapped for a
symlink after they checked it makes them stop rather than write elsewhere.
`doctor` reports a lost entry of the tool's; a lost entry of Claude Code's, such
as a deny you had just saved, goes unnoticed. The record keeps which file the
tool edited and which entries it added, so an entry that existed before is not
the tool's to remove.

Since 2.1.211, Claude Code keeps this file at the main checkout's root and uses
it in every worktree. On Windows, when the repository root is the home
directory, or when the root or its `.git` or `.claude` is not owned by you, it
keeps the file with each working directory instead (docs). The tool writes the
file where Claude Code reads it; in those cases a new worktree has no entry
until `sidecar link` runs there. The docs describe saved `allow` rules;
`additionalDirectories` in the main checkout's file applied as well, in a
`git worktree add` worktree and in one `claude --worktree` created (measured:
`claude-worktree-local-*`). Claude Code applies an untracked file without the
folder trust step, but holds its rules until you trust the folder when the file
is tracked or `.claude` is a symlink (docs); `link` reports a symlinked
`.claude`.

```json
{
  "permissions": {
    "additionalDirectories": ["/abs/path/to/foo-local"]
  }
}
```

### Unlinking

- **Scope.** `sidecar unlink` acts on the whole clone, from any of its
  worktrees, since the link is shared. It works from the ownership records
  alone, so it also works after the sidecar was moved or deleted, and can run
  again after a partial failure. `unlink --dry-run` prints what it would do.
- **Lock.** `link`, `unlink` and hooks that write a connection item take an
  `flock` on `oss-sidecar/lock` in the common Git directory, and re-read the
  link once they hold it. A hook waits at most one second for the lock, and less
  when its deadline is nearer; if it still cannot get it, it skips repair, and a
  later call tries again. The lock file is never deleted, so two processes
  cannot lock different files. The tool targets Unix.
- **Order.**
  1. `unlink` first reads every ownership record, so that an unreadable one
     stops it before it changes anything. Of the changes, the link and the
     clone's other `oss-sidecar.*` keys go first, so hooks stop injecting and
     repairing. If that fails, nothing else changes. The sidecar's path stays in
     the common record until its last entry closes, so the guard keeps its
     names. `git config --unset` leaves no empty section (measured:
     `git-worktree`).
  2. In each worktree from `git worktree list --porcelain -z` whose directory
     exists and is that worktree, owned items that still match their fingerprint
     are removed, once Git, asked again right before each, still ignores them
     and the project does not track them. Symlinks are compared by reading their
     target, without following it. The tool's `config.toml` leaves an owned
     `.codex/` also when others put files beside it, so that new Codex sessions
     lose the grant; the directory is removed only once it is empty, and until
     then keeps its entry and its deny.
  3. The tool's entries leave each `settings.local.json` it edited, once per
     file. A file the tool created is deleted if nothing else is left in it. The
     deny for `.codex/` stays while that `.codex/` remains.
  4. The `info/exclude` block goes last, except the patterns that still hide
     something left behind, the tool's item or a file it does not own. A tracked
     file counts as nothing left behind, since no pattern hides it. Lines
     someone else added inside the block stay. When nothing of the tool's is
     left open, `unlink` removes the block's markers and keeps the remaining
     lines, which from then on are yours and still hide those files. Until
     then the markers stay, and so does the entry by which a later `unlink`
     removes them.
  5. A record entry is closed only when its item is gone or was confirmed
     absent, with two exceptions: the `info/exclude` entry closes when its block
     is handed over as in step 4, and a settings entry of a linked worktree
     closes once both its Git directory and its file are gone, as
     `git worktree remove` leaves them. A worktree whose directory is missing,
     which Git lists as `prunable`, or as `locked` if someone locked it
     (measured: `git-worktree` saw both labels), an item whose fingerprint
     changed, and any error keep their entries, with the deny and the patterns
     that guard and hide what they list. They are reported, and make `unlink`
     exit 1, or 2 after an error. For a worktree that is gone for good,
     `git worktree prune` deletes its Git directory and its record, after which
     `unlink` closes the rest.
- **What stays.** The sidecar and everything in it, including foreign `.codex/`
  content moved into `.state/`, whose paths `unlink` prints; items the tool does
  not own, which it lists; the public `.gitignore`; Claude Code's saved allow
  rules; the global agent hooks and the Git hook registration, which inject and
  repair nothing afterwards, while the guard keeps checking the clone as long as
  any ownership record remains (see [guard](#guard)); and Codex trust in the
  checkout, which keeps loading any `.codex/` placed there.
- **Open sessions** keep the instructions already in their context. Claude Code
  reloads `settings.local.json` during a session (docs), but whether an open
  session then loses the sidecar directory is not measured. Codex sessions keep
  their grant, also when resumed (measured: `codex-resume-grant-removed`).
- **Removing a worktree** needs no `unlink`. `git worktree remove` is not
  blocked by ignored connection items and, when it succeeds, deletes them with
  the worktree's Git directory and its record. A settings file kept in that
  worktree goes with it, and the next `link` or `unlink` closes its entry in the
  common record. An untracked file that is not ignored does block it (measured:
  `git-worktree`). A removal that deletes the Git directory but fails to delete
  the worktree's files is not measured.

### Permissions

The tool proposes no command permissions, and the manifest has no `allow` or
`deny`. When you answer a Claude Code prompt with "Yes, and don't ask again",
Claude Code saves an `allow` rule in `.claude/settings.local.json`, and since
2.1.211 every worktree of the repository uses that rule (docs; measured:
`claude-worktree-local-*`). A new worktree, including one Claude Code creates,
does not ask again.

So the only permissions the tool writes follow from the link or narrow: the
sidecar's entry in `additionalDirectories`, the Codex grant in
[Codex write access](#codex-write-access), and a deny entry that protects
`.codex/`. The tool never asks you to trust a checkout.

An agent that edits these files directly can still widen permissions; the tool
does not make that easier or automatic. Claude Code treats `.git` and `.claude`
as protected paths, which it writes only after a prompt or a classifier review
unless you run `bypassPermissions` (docs). Codex keeps `.git` and `.codex`
read-only inside its writable roots (source). Codex does not protect
`.claude/settings.local.json`, and Antigravity's print mode wrote outside its
workspace, beside it and in the system temp directory (measured: `agy-write-*`).

`config.md` grants nothing, but it steers every later session, and any agent can
rewrite it. Codex gets its content as a developer message. The tool cannot
prevent that. At SessionStart the hook tells you, through the agent's notice
channel, when `config.md` or the manifest has uncommitted changes, so you can
review them.

### Worktree self-repair

Connection files are untracked files in each worktree, so a new worktree has
none. When the hook at session start finds a linked worktree without them, it
checks the link and the ignore rules, creates the missing `GEMINI.md` and
`.codex/` where the path is free, and records them. An item the record lists but
that is gone was removed after the tool made it; the hook reports it, and `link`
makes it again. It creates `.codex/` only where the settings file Claude Code
reads for that worktree already holds the `.codex/` deny; otherwise it reports
and leaves that to `link`. That is the main checkout's file; where Claude Code
keeps the file per working directory instead, a session started in a
subdirectory reads another one, so the hook cannot tell and leaves `.codex/` to
`link`. A `.codex/` that a `link` cut off left unfinished is completed under the
same condition. It does not write `settings.local.json`.

A `.codex/` created this way does not take effect in the current session: Codex
reads `.codex/config.toml` when the session starts.

In a new worktree, the first headless Claude Code 2.1.335 session found
`GEMINI.md` and `.codex/config.toml` created after SessionStart, the latter byte
for byte the main checkout's (measured).

Claude Code gets the paths of `config.md` and the current branch's handoff by
injection in every session, and Codex the content of `config.md` and the handoff
path, so the first session in a new worktree takes the same path as later ones.
Antigravity gets the handoff path at SessionStart in every conversation, and the
path of `config.md` too when `GEMINI.md` was missing at launch. The hook also
tells Codex how to notice that it cannot write the sidecar (see
[Injected context](#injected-context)).

## Hooks: one global dispatcher

Each agent's user configuration registers one entry, once per machine:

- Claude Code: `hooks` in `~/.claude/settings.json`
- Codex: `~/.codex/hooks.json`
- Antigravity: a named entry in `~/.gemini/config/hooks.json`

Every entry runs the short shell prelude that `sidecar setup <agent>` prints,
which calls `sidecar hook <agent> <event>`. Claude Code and Codex register
SessionStart, UserPromptSubmit, PostToolUse and Stop; Antigravity registers
SessionStart, PreInvocation, PostToolUse and Stop. The SessionStart entries of
Claude Code and Codex have no matcher, so they also run on `resume`, `clear`,
`compact` and `fork` (docs, source).

Compared with hooks in each checkout:

- New worktrees are covered from the start.
- All three agents take the same path.
- Hooks stay out of each checkout's `settings.local.json`, which Claude Code
  itself rewrites.
- Codex asks you to review a hook again whenever the hook's definition changes,
  so an entry that stays unchanged needs trusting once (source, not measured).

The cost is that the hook starts on every tool call in every repository. The
prelude, a few lines of POSIX sh inside the registered command, decides first.
It runs `git config --local --get oss-sidecar.store` in its working directory
and, in Claude Code, also in `CLAUDE_PROJECT_DIR`, since the working directory
follows the model's `cd` (see [Event mapping](#event-mapping)); when neither has
a link, it exits 0 without starting the tool. `--local` keeps a value from
global
config, the environment or `git -c` from being taken as a link. The prelude runs
its lookups without the variables `git rev-parse --local-env-vars` lists, such
as `GIT_DIR`, and the tool clears them for its own Git commands, so that an
agent started with them reads its workspace and not the repository they name.
The prelude drops them with `env -u` rather than `unset`, since Codex may run it
through `$SHELL`, which need not be a POSIX shell. Antigravity runs hooks in the
directory of `hooks.json` and names the workspace only in the payload, so its
prelude always starts the tool, which reads `cwd` and `workspacePaths` and exits
early; `python3 -I -S` reading a small JSON object took about 10 ms.

Codex runs the command through the user's shell with `-c`, not as a login shell,
so the startup file every shell of that kind reads, such as zsh's `.zshenv`,
runs first. Text it printed joined the hook's stdout, and Codex then took the
whole output, JSON included, as plain context (measured: `codex-hook-shell`).
That shell is usually not taken from `SHELL`: it is the account's when that is
zsh, bash or sh, and otherwise zsh on macOS and bash elsewhere (codex-cli
0.179.0, source). Where a hook is registered with Codex, `doctor --global`
checks that `$SHELL -c true` prints nothing, which tells of Codex's hooks only
where the two are the same.

### Deadlines and failures

- **One deadline per call.** It counts on a monotonic clock from the moment the
  tool starts, and covers its start-up, finding the workspace, the link lookup
  and all later work. Before that, only the agent's timeout bounds the
  prelude, so it runs at most two `git config` lookups and nothing else; if the
  agent kills it there, the agent's own timeout handling applies. Child
  processes share the deadline rather than each getting the full budget. At the
  deadline the dispatcher sends them and their descendants SIGTERM, then SIGKILL
  after a short grace. It answers then wherever the work is, even in a system
  call that does not return, and exits at most 1.5 seconds after the deadline,
  also when the agent does not read what it writes. A save of the session's
  state that has begun its last step, the rename, is let finish for up to a
  second. Every Git command a hook runs takes
  `--no-optional-locks`, so `git status` neither writes the index nor holds
  `index.lock` against the agent's own commit (docs), and
  `-c core.fsmonitor=false`, so a sidecar that turns fsmonitor on gets no daemon
  started by a hook. `GIT_NO_LAZY_FETCH=1` keeps a partial clone from fetching
  missing objects over the network and writing packs; a command that needs them
  fails instead. Clean filters you configured still run when `git status`
  compares a file. The starting budgets are 5 seconds for SessionStart and Stop,
  and 2 seconds for PostToolUse and for Antigravity's PreInvocation, which runs
  before every model call. They are ceilings, to be replaced by measured values;
  the normal path has to be much faster.
- **The agent's timeout is a backstop.** Left unset, it is 600 seconds in Claude
  Code and Codex (docs, source) and 30 seconds in Antigravity (docs bundled with
  1.5.18). `sidecar setup` sets it 2 seconds above the budget, rounded up, for
  hangs the dispatcher cannot catch, such as the tool failing to start. The
  prelude starts the tool with `exec`, so that timeout reaches the tool and not
  only the shell. Codex hashes the timeout into the hook's identity, so changing
  it later means reviewing the hook again (source).
- **Failure means no decision.** On an error or at the deadline, the
  dispatcher exits 0 and prints `{}`, or the context prepared so far, such as
  SessionStart's or the notices held for the call (below). When a link exists
  but fails its check, or a call fails, the output also carries one line for
  you through the agent's notice channel, naming `sidecar doctor`; nothing
  about the failure reaches the model. An exit code alone is not neutral:
  exit 2 turns a Codex Stop hook's stderr into a continuation prompt, and plain
  text on stdout from a SessionStart hook reaches the model in Claude
  Code and Codex (docs, source). So the prelude exits 0 when the executable is
  missing, and `setup` refuses a path that is not an executable file. Every
  released version keeps the `hook` subcommand, so an executable that is there
  understands the call. Only the dispatcher writes stdout, once, as one JSON
  object in UTF-8; its fields and values count, not its spacing, key order or
  escapes. Child output never reaches it. A checkout or sidecar path that is not
  valid UTF-8 cannot be told to the agent, so the context is dropped. Once the
  link is verified, and if time remains, the failure is appended to
  `.state/hook-errors.log` in the sidecar, when `.state/` is ignored and
  untracked there and neither it nor the log is a symlink, and `doctor` reports
  it.
- **SessionStart prepares the pointer first.** As soon as the link is verified,
  the hook prepares the context that points at `config.md`, adds the current
  branch's handoff path, replaces the pointer with the file's content for Codex
  when it fits, then checks the note's freshness. The size check uses the
  longest verdict, unknown. If the deadline interrupts the freshness check, it
  returns the prepared context with that verdict. For Claude Code and Codex this
  context is the only way a session learns of the sidecar (see
  [Connection per agent](#connection-per-agent)).
- **Heavy work stays out of hooks.** A full scan of the translations belongs to
  `sidecar tr status` and `doctor`, and a repair that needs more than replacing
  a small file belongs to `sidecar link`. Hooks start no background process.
- **State.** Hook state lives in the sidecar's `.state/`, one file per session,
  `.state/sessions/<agent>-<session id>.json`: the documents the session wrote
  with their digests, the notices given per turn, the changed Markdown files as
  the turn began, the branch and HEAD at its first SessionStart, which resume
  and compaction run again, the branch and note it was last told, and what it
  holds for the next turn. Each write takes an `flock` on that file and replaces
  it by one rename. A context that carries held notices is ready before the
  state that drops them is saved, so a deadline during the save gives them twice
  rather than never. A hook writes into `.state/` only when it is ignored and
  untracked in the sidecar, and only for a session id of letters, digits, `-`
  and `_`, at most 128 of them; without state, the notices that depend on it are
  not given.

### Event mapping

Entries in parentheses name the scenario that measured them. Entries marked docs
or source are not measured.

| Purpose | Claude Code | Codex | Antigravity |
| --- | --- | --- | --- |
| Context at start | SessionStart `additionalContext`; it reaches the model (`claude-local-*`). Given the path in the wording under [Injected context](#injected-context), the model read `config.md` and followed it (`claude-pointer-read-strong`) | SessionStart `additionalContext` becomes a developer message just before the user's prompt. It runs again on `resume`, `fork`, `clear`, and automatic or manual compaction (`compact`). See [What was measured](#what-was-measured-codex-cli-01720-unless-noted) for the runs in which it reached the model, and those in which the model followed `config.md` | `systemMessage` in `injectSteps`, returned from SessionStart. It ran once per conversation, not again when `--conversation` continued it, and the injected text still reached the model in the next turn (`agy-session-start`). The bundled docs mark `ephemeralMessage` deprecated |
| Notice after a write | PostToolUse `Write\|Edit\|Bash`; the paths come from `Write` and `Edit`. Its `additionalContext` reached the model within the turn: told right after a write to write a second file, the model did (`post-write-notice-claude-*`) | PostToolUse. Its `additionalContext` reached the model within the turn in the same way, in the one run at each of codex-cli 0.172.0 and 0.174.0 and in three of three runs with 0.175.0, all with gpt-6.2-sol at low effort (`post-write-notice-codex-*`). For `apply_patch`, `tool_input.command` holds the patch (`codex-hooks`, which saw an `*** Add File:` patch). The paths come from its `*** Add File:`, `*** Update File:`, `*** Delete File:` and `*** Move to:` lines (source); codex-cli 0.173.0 sent no PostToolUse for a patch that failed verification (measured), and a payload whose `tool_response` begins with a nonzero `Exit code:` is not counted as a write | PostToolUse carries `toolCall` with `name` and, for `write_file`, `args.Path` (`agy-hooks`). `edit_file` names its file in `args.Path` too, alongside the keys `Replacement` and `Target` (1.5.25, measured by hand). A call with a non-empty `error` wrote nothing (docs bundled with 1.5.18). Returning `injectSteps` from PostToolUse reached nothing; the same notice from the next `PreInvocation`, which came right after the write, reached the model within the turn (`post-write-notice-agy-*`). With 1.5.25, in the `systemMessage` shape the tool returns, the notice from `PreInvocation` again reached the model; from PostToolUse, the canary was in neither the transcript nor the reply and the second file was not written, in one run each (measured). The design gives notices there |
| Context for the next turn | UserPromptSubmit `additionalContext`. A notice Stop held reached the model this way in `claude -p` and the TUI of Claude Code 2.1.339 (measured by hand) | UserPromptSubmit `additionalContext`. It reaches the model: told this way to end every reply with a given line, the reply did, in the one run at each of codex-cli 0.172.0 and 0.174.0 with gpt-6.2-sol at low effort, and in three of three runs each with gpt-6.2-sol and gpt-6.1-terra at low effort with 0.175.0 (`codex-prompt-context`). A notice Stop held reached the model this way in `codex exec` and the TUI 0.174.0 (measured by hand) | The turn's first `PreInvocation`, with `invocationNum` 0 (`agy-hooks`) |
| Keep the turn going | Stop `decision: block` (`claude-local-*`). The TUI 2.1.339 showed it as `Ran 1 stop hook` with `Stop hook reported a problem`, which reads like an error, followed by the model's reply (measured by hand) | Stop `decision: block`. The `reason` arrives as a `<hook_prompt>` user message and the turn continues (`codex-hooks`). The TUI 0.174.0 showed it as `Blocked by hook` with the reason (measured by hand) | Stop `decision: continue` (`agy-hooks`) |
| Loop guard | `stop_hook_active`. It stays `true` for the rest of the turn, also after the continuation calls tools (`claude-local-*`, `claude-stop-after-tool`). Claude Code's own cap of 8 consecutive continuations restarts at every tool call (docs) | `stop_hook_active`. It is `false` at the start of each turn and becomes `true` once a Stop hook continues the turn (`codex-hooks`, source). The turn loop has no cap on Stop continuations (source) | Not `continuationActive`: it stays `false` on the Stop after a continuation. Count with `executionNum` (0, 1, ...) instead; it is 0 again at the next turn (`agy-hooks`). `terminationReason` is `NO_TOOL_CALL` on a normal stop (`agy-hooks`; docs bundled with 1.5.18) |
| Finding the workspace | The payload's `cwd`, which follows the model's `cd`: after a `cd` into the sidecar, PostToolUse and Stop ran there with `cwd` there, while `CLAUDE_PROJECT_DIR` stayed at the checkout (`claude-hook-cwd`). Use `cwd` when it is inside a linked worktree, else `CLAUDE_PROJECT_DIR`. A written path counts only inside that worktree or its sidecar (see Timing under [translations](#translations)) | The hook's cwd is the session's cwd | The hook's cwd is the directory of `hooks.json`. Use `cwd` and `workspacePaths` from the payload |
| Session id | `session_id` | `session_id` | `conversationId`. Keys are camelCase |
| Turn id | `prompt_id`, from the first user input on (docs); that the next user input brings a new value is not measured. In a headless session with one user input, the `Write` PostToolUse before a Stop continuation, that Stop, and the `Write` PostToolUse and Stop after it carried the same value (`claude-turn-id`). So did a turn's PostToolUse calls (`post-write-notice-claude-*`), and its Stops through three continuations (`claude-stop-after-tool`). UserPromptSubmit carried the value of the turn's Stops too, in `claude -p` (Claude Code 2.1.340, measured by hand) | `turn_id` on PostToolUse and Stop; the same through a Stop continuation (`codex-hooks`). UserPromptSubmit carried it too (`codex-config-route-prompt`), the value of the turn's Stops in `codex exec` (0.174.0, measured by hand) | None. A turn starts at a `PreInvocation` with `invocationNum` 0; the count goes on after a Stop continuation (`agy-hooks`) |
| Notice without continuing | `systemMessage`, shown to you. Stop's `additionalContext` would continue the turn (docs) | `systemMessage`, shown as a warning (source). The TUI 0.174.0 showed Stop's notice as a `Hook` line after the reply (measured by hand) | None at Stop; a notice held for the next turn waits in `.state/` for the next `PreInvocation`, and the one after a continuation, which is not held, reaches no one |

Stop continues a turn at most once. It blocks only when the loop guard says the
turn has not been continued yet (in Antigravity, also only when
`terminationReason` is `NO_TOOL_CALL`), every check it needs finished within the
deadline, and a translation meets the blocking scope under
[translations](#translations). A missing or unexpected field means no block.
When another Stop hook continued the turn at an earlier Stop, this one only
gives a notice; two hooks at the same Stop both see a turn not yet continued,
and may both continue it. After its one continuation, the hook gives you a
notice through the notice channel; which Stop notices are also held for the next
turn is under Blocking scope in [translations](#translations). Handoff checks
only ever give notices. Whichever modules are on, Stop also gives a notice when
the sidecar's uncommitted changes, by path and status as `git status` lists
them, differ from those at the session's previous such notice; a clean sidecar
in between starts over, and a `git status` that fails is told once. Codex keeps
`.git` read-only inside its writable roots, so a Codex session cannot commit the
sidecar without approval (source).

Context for the next turn, from UserPromptSubmit in Claude Code and Codex and
from the turn's first PreInvocation in Antigravity, carries what the session
holds for the model: notices from the previous turn's Stop, and, when the
worktree's branch or note differs from what the session was last told, the
current note's path and verdict. Otherwise it carries nothing. Where
`[translations]` is set, the turn's start also keeps the base Stop compares with
(see Blocking scope in [translations](#translations)); its `git status` and the
digests run before the state's lock, only when the state can be used, and within
a second and the call's budget, so a slow one costs the turn no other context.
In a checkout of 50,000 tracked files, 5,000 of them Markdown, with four
changed, it took about 50 ms with warm caches (measured by hand).

## Codex write access

**Decision:** `sidecar codex` starts Codex with `--add-dir <sidecar>`, which
works without trust. The tool also generates the checkout's
`.codex/config.toml`, which gives launches that bypass the wrapper the same
grant, but only in a checkout you have already trusted. The tool never asks you
to trust a checkout.

In `workspace-write`, Codex can read outside the workspace but cannot write
there. Writing the handoff or translations needs a grant.

### Options

| Option | What it is | Outcome |
| --- | --- | --- |
| 1 | User-level `writable_roots` found by globbing for sidecar manifests | Rejected. Every session could write every sidecar |
| 2 | Start Codex with `--add-dir <sidecar>` | Always used by `sidecar codex`. It works without trust (measured: `codex-write-add-dir`). Sessions started without the wrapper, such as from the desktop app, miss it |
| 3 | `writable_roots = [<sidecar>]` in the checkout's `.codex/config.toml` | Generated, and in effect only where the checkout is trusted (measured: `codex-project-trust`). It covers launches that bypass the wrapper, the desktop app's included (measured with the app 26.1201.41126) |
| 4 | No standing grant; `on-request` approval with automatic review of each write | Rejected. Whether a write succeeds depends on each review |

```toml
[sandbox_workspace_write]
writable_roots = ["/abs/path/to/foo-local"]
```

No other per-project grant is read without a launch flag: the user-level
`projects` table holds only `trust_level` (source).

### Trust is a permission of its own

Option 3 needs trust, and trust enables more than `writable_roots` (source,
unless noted):

- It enables the whole project layer: `.codex/config.toml`, project hooks, and
  the exec policy rules in `.codex/rules/`. A `.codex/` directory without
  `config.toml` still forms a layer.
- The layer may set `sandbox_mode`, `approval_policy` and `mcp_servers`; only a
  short denylist, such as `model_provider` and `notify`, is dropped.
  `codex exec --trust` says that trust covers "MCP commands outside the
  sandbox". An exec policy rule with `decision = "allow"` runs matching commands
  without approval and outside the sandbox. In a trusted worktree, a project MCP
  server started outside the sandbox, and a rule allowing `touch` wrote outside
  the writable roots; in an untrusted checkout neither happened (measured:
  `codex-trusted-layer-reach`). Project hooks still need their own review.
- Codex keeps `.codex` read-only inside its writable roots, so a Codex session
  cannot change its own project layer. Claude Code protects its own equivalents,
  such as `.claude`, `.mcp.json` and `.vscode`, but not `.codex`, and in
  `acceptEdits` and `auto` it edits other files in the working directory without
  a prompt or a classifier review, while other shell commands still prompt or go
  to the classifier (docs). In a trusted checkout, one file edit is enough to
  change how the next Codex session is sandboxed.
- It covers every branch. Switching branches silently replaces an ignored file
  with a tracked one (docs: `git checkout --overwrite-ignore` is the default),
  and a linked worktree inherits its main checkout's trust where its own path
  has no decision (measured: `codex-project-trust`; the fallback, measured with
  codex-cli 0.173.0). A branch that tracks `.codex/`, such as a pull request
  under review, is loaded with the checkout's trust: switching to one with
  `git checkout -q` replaced the generated file, and the branch's writable roots
  replaced the tool's in the permission text `codex debug prompt-input` renders;
  a write was not attempted (measured: `codex-branch-replaces-config`).
- Codex reads the layer when a session starts, before any hook runs; the project
  MCP server started about 2.7 seconds before SessionStart (measured:
  `codex-trusted-layer-reach`). A Codex hook can report a changed `.codex/` only
  after that session has loaded it.

Codex decides for each `.codex/` it finds, from the saved decisions in the
`projects` table: the first one for the directory that holds it, then for the
project root, then for the main checkout's root, trying the canonical spelling
of each path before the one given (codex-cli 0.173.0 and 0.174.0, measured, in a
main checkout and in a linked worktree: `codex-trust-order`, which calls no
model and also records the tool's answer for each case). The canonical spelling
resolves symlinks and, on macOS, letter case (measured). Keys match exactly on
macOS and Linux, so a key with a trailing slash matches nothing (measured on
macOS); on Windows, Codex also tries the key in lowercase (source). The project
root is the nearest directory with a `.git` file, such as a linked worktree's,
or a `.git` directory holding `HEAD`; Codex passes over a `.git` directory
without one (measured). Where a `.git` directory holds `HEAD` but Git does not
accept it as a repository, as in a broken nested repository, Codex loaded
neither the `.codex/` in that directory nor the one in the enclosing
repository's root, though the enclosing one was trusted (measured); from the
source, Codex takes that directory as the project root, while Git takes the
enclosing one. `doctor` and `sidecar codex` go by Git there. So `doctor` lists
that directory's `.codex/` by the trust of the enclosing repository, and
`sidecar codex` counts from Git's top level: with the default markers, started
below such a directory, it checks every `.codex/` Codex would load there and
more (source). A linked worktree has a main checkout's root only while its Git
metadata leads there and back. The tool tries the same keys in the same order
and matches them exactly, as on macOS and Linux, without the lowercase try on
Windows (source); `codex-trust-order` records the level the tool decides beside
the layers Codex loads, not the key either takes it from. It reads only the
user's `config.toml`, not `/etc/codex/config.toml`, a profile or managed
settings, and when `project_root_markers` is set there, `doctor` says it cannot
tell and the hooks do not warn.

Many users trust their checkouts anyway, because trust also sets Codex's
defaults: with no explicit approval policy or sandbox, a trusted project gets
`on-request` and workspace writes, a project marked untrusted asks before every
command, and an undecided one gets the read-only profile (source). Where a
checkout is already trusted, the generated file adds nothing trust did not
already enable, except write access to the checkout's sidecar, which the link
implies: the layer loads whether or not the tool writes it, and the file sets
the writable roots to that sidecar in place of any user-level list. So the tool
generates it wherever it may, and leaves trust to you. `link` and `doctor`
report whether the checkout is trusted and what trust enables, in one line for
the worktrees with the same decision; they do not suggest `codex exec --trust`.

### What option 3 depends on

All measured with `codex-write-none`, `codex-write-project-override` and
`codex-project-trust` unless noted:

- Without a grant, the sandbox refuses the write with `operation not permitted`.
- Trust given for one run with `-c projects."<path>".trust_level="trusted"` is
  ignored. Codex warns `Untrusted project-local configuration is disabled` and
  does not load the project layer.
- Trust is needed per checkout. A trusted home directory does not cover the
  checkouts under it.
- `codex exec --trust` adds exactly one entry, the checkout's path, to the
  `projects` table in `~/.codex/config.toml`.
- The project's `writable_roots` replaces the user-level list rather than
  extending it. The writable roots of a session in the checkout list its own
  sidecar and none of the sidecars listed at user level. This was read from
  `codex debug prompt-input`, which renders the permission text without calling
  a model; writing to those other sidecars was not attempted.
- Because the list is replaced, a trusted linked checkout also loses user-level
  writable roots kept for other purposes, such as a build cache. Where a trusted
  worktree holds the tool's file, `doctor` says so when the user's `config.toml`
  lists any. `--add-dir` adds a directory instead (`codex exec --help`).
- No `writable_roots` count where `default_permissions` in the user's
  `config.toml` selects a permission profile: in a trusted checkout, the sidecar
  was not among the writable roots with `:workspace` or a profile that extends
  it. There `--add-dir` still added it, but not with `:read-only`. In the same
  file, `default_permissions` outranks `sandbox_mode` (codex-cli 0.179.0,
  measured with `codex debug prompt-input`). `doctor` then notes the setting
  instead.
- A linked worktree inherits the trust of its main checkout where its own path
  has no decision, but not the ignored config file. With the file copied in, the
  write succeeds without trusting the worktree's own path.
- `/private/tmp` and `$TMPDIR` are writable by default. A test of write access
  must not place the sidecar there.

### Keeping `.codex/` the tool's own

The tool owns the checkout's `.codex/` as a whole: one regular file,
`config.toml`, with exactly the content above. Anything else in it is foreign:
other keys, another root, `rules/`, a symlink, or any other file.

- **`link`** creates it only when `.codex/` is absent and the path is ignored
  and untracked, and replaces it only when the record shows it is the tool's. A
  `.codex/` that already holds exactly the tool's file is used as it is. If the
  project tracks anything under `.codex/`, the tool writes nothing there, so
  option 3 cannot be counted on: Codex loads what the branch holds there, and
  the tool's file only while it is still beside it.
- **Claude Code.** Where the tool owns `.codex/`, `link` adds `Edit(/.codex/**)`
  to `permissions.deny` in `.claude/settings.local.json`, and hooks report it
  when it is missing. In local settings, a rule starting with `/` anchors at the
  session's primary working directory (docs). A session started in a
  subdirectory therefore leaves the root's `.codex/` outside the rule, but also
  outside its working directory, where `acceptEdits` does not approve edits by
  itself (docs). In a worktree whose branch tracks `.codex/`, the shared rule
  also stops edits to the project's own files there. Without it, in
  `acceptEdits`, the Write tool, `cp` and a redirect changed
  `.codex/config.toml` without a prompt, while `sed -i` needed approval; with
  it, all four were refused (measured: `claude-edit-codex-*`, from the file and
  the denied calls in the session's output). It does not cover
  programs that open files themselves (docs): with `Bash` allowed, `python3 -c`
  writing `.codex/config.toml` went through, and the hook's PostToolUse for that
  call restored the file (measured with Claude Code 2.1.335). Without such an
  allow they still prompt in `default` and `acceptEdits`, and go to the
  classifier in `auto` (docs).
- **Hooks.** At session start in every agent, and at Claude Code's PostToolUse
  and Stop, the hook compares `.codex/` with the expected content. When it
  differs in a `.codex/` the record shows the tool created, the hook restores
  `config.toml` and reports any other foreign file for `sidecar link` to move
  (see [Ownership](#ownership)); otherwise it only reports. Restoring writes
  only what the link implies, so it fits invariant 6. In Codex, the session that
  sees the change has already loaded it; the restore protects the next one. A
  shell command can change `.codex/` too, so Claude Code's PostToolUse looks
  after every call of the tools it is registered for, `Write`, `Edit` and
  `Bash`, not only after a file tool's write; a change through another tool,
  such as an MCP tool, is restored at Stop. It finds the worktree by looking for
  `.git` upward, as Git does, and compares the recorded fingerprint and digest
  with the directory, starting Git and checking the link only when they differ.
  A problem the hook cannot fix, such as another file in `.codex/`, is told when
  it first appears, and again only after it cleared; each session start tells
  them all. In Claude Code 2.1.335, a change made outside any session was
  restored at the next session start, and the changed file moved to the
  sidecar's `.state/` (measured).
- **Branches.** When the current branch tracks `.codex/` and the checkout is
  trusted, the hook and `doctor` warn that Codex loads it. In `doctor` the
  warning does not change the exit status, since a project may keep a `.codex/`
  of its own. The tool never overwrites a tracked file. The hook looks at
  session start, where Antigravity has no channel to tell you, and at Stop, so a
  branch switched within a turn is told once; Antigravity gets Stop's warning at
  its next turn. It starts Git only where Codex trusts the checkout, apart from
  the repair, which a file staged unchanged would not stir. It goes by the trust
  of the worktree's root; a tracked `.codex/` below the root in a directory
  trusted on its own is left to `doctor`.
- **`sidecar codex`** checks `.codex/` before it starts Codex. It checks every
  `.codex/` from the checkout root down to the directory it starts in, refuses
  while one holds untracked foreign content, shows it with the reason, and
  points to `sidecar link`, or to plain `codex` for what the project needs
  there. It looks at what is on disk, without following symlinks: anything
  untracked but the tool's own `config.toml` in the root's `.codex/` is foreign,
  an empty directory included, and so is a symlink, tracked or not, since Codex
  loads what it leads to. In a linked worktree it also checks the main
  checkout's counterpart of each, since Codex takes the worktree's project hooks
  from there: Codex's `hooks/list` for a worktree listed the main checkout's
  project hook and not the worktree's own (codex-cli 0.173.0 and 0.174.0,
  measured: `codex-trust-order`; the hooks were listed, not run). Codex does so
  only for a layer where the worktree has a `.codex/` directory; with none, it
  listed neither (measured). The check covers the counterparts either way, so on
  this point it can refuse more than needed. It warns when the current branch
  tracks anything under `.codex/` but a `config.toml` that is what the tool
  would write, since Codex loads it where it trusts the checkout. It runs only
  in a linked checkout whose sidecar `link` has verified, with a manifest this
  version supports, and refuses while `project_root_markers` is set in the
  user's `config.toml`, by `-c`, or in the file of a profile given with `-p` or
  `--profile`, since Codex may then load other `.codex/` directories. Codex
  merges the selected profile, `<CODEX_HOME>/<name>.config.toml`, before it
  looks for the project root: a profile that set them made Codex take a
  directory above the checkout as the root and load the `.codex/` there
  (codex-cli 0.173.0, measured). The wrapper reads the file of every profile
  given, at either level, though Codex uses only one (source). It refuses while
  it cannot read `config.toml` or one of those files; the tool cannot read some
  TOML that Codex accepts, such as an inline table over several lines
  (measured). It leaves to Codex a name Codex refuses and a file that does not
  exist, which Codex ignores (measured). It does not read
  `/etc/codex/config.toml` or managed settings. It also refuses where
  `CODEX_HOME` names no directory or Codex finds no home, since Codex refuses to
  start there too.
- **`doctor`** also reports `.codex/` directories below the checkout root: Codex
  loads one from each directory between the project root and its working
  directory (source). It lists them with `git ls-files`, also in directories
  that Git ignores, since Codex loads a `.codex/` regardless of ignore rules,
  but not in another repository or worktree below the root, nor one without a
  file in it. A directory that Git may not list is passed over. Files that are
  not tracked, for which `sidecar codex` refuses to start there, need attention
  where Codex trusts the `.codex/` and are noted elsewhere, and so are those but
  the tool's `config.toml` beside what the branch tracks at the root; what the
  branch tracks is told like the root's. When what Codex trusts is not known, as
  with `project_root_markers` or a `config.toml` that does not read, `doctor`
  says so once, which counts as not checked, and notes the untracked ones.

### Operation

- **`link`** generates `.codex/config.toml`, hides it with `.git/info/exclude`,
  and adds the Claude Code deny entry. The tool does not grant trust (invariant
  5), and does not ask you to.
- **`sidecar codex [args...]`** checks `.codex/`, then starts Codex with
  `--add-dir <sidecar>` for a new session: no subcommand, or `exec` without
  `resume` or `fork`, whether or not option 3 is in effect. `--add-dir` adds a
  writable root; whether a session writes at all follows its sandbox, so one in
  a read-only profile, as an undecided checkout gets by default, writes nowhere.
  It comes before the other arguments: `exec` and `exec review` take it from the
  top level too, and keep the user's own `--add-dir` (codex-cli 0.179.0,
  measured). It passes `resume`, `fork`, `exec resume` and `exec fork` through
  without adding `--add-dir`, since the session they continue may belong to
  another checkout. It refuses `-C` and `--cd` in every form, such as `-C<dir>`
  and `--cd=<dir>`, which would start the session in another directory, and any
  other subcommand. It also refuses `--worktree`, which starts the session in a
  checkout Codex creates or picks from the saved session, `--remote`, which runs
  it on an app server whose files the wrapper cannot check, and `--cloud`, which
  runs it on Codex Cloud. `exec review` is a new session and gets the grant. It
  reads the arguments by the options and subcommands of codex-cli 0.179.0,
  hidden ones and aliases included, as clap does: a subcommand may follow the
  prompt, and `-i` or `--image` takes values up to the next option, but only one
  when the value comes with it, as in `-i<file>`, or after `exec resume` and
  `exec fork` (measured). `apply` and `cloud`, which 0.179.0 no longer has, are
  still refused for an older Codex. The tables are in
  `src/codex/codex-args.json`. It refuses an option it does not know, unless
  given as `--name=value`, since it cannot tell whether the next argument is
  that option's value, and says which version it knows. So a newer Codex can
  still be misread through a new subcommand that continues a session, or a known
  option whose number of values changed, either way. It does not look at the
  version when it starts Codex, since a warning would not stop such a session
  and Codex changes its version often; `doctor --global` notes a version other
  than the tables'. `probes/codex_args.py` compares an installed Codex's
  `--help` with the tables. Any argument `resume` or `fork` before `--`
  withholds the grant, even where clap would read it as something else, so that
  a misreading never grants a continued session. The check covers the checkout
  it starts in, where `exec fork` runs too (source); a session resumed or forked
  otherwise may run where Codex's saved session says. It does not predict
  Codex's trust decision. The same root given both ways works (measured:
  `codex-branch-replaces-config`).
- **Codex takes the wrapper's place** in the same process, with the environment
  it was given, though the checks run Git without the variables that select
  another repository. It finds SIGCHLD and SIGPIPE at their defaults, as a shell
  leaves them, also when the wrapper was started with them ignored. An ignored
  SIGINT, blocked signals and inherited descriptors pass on (measured).
- **The grant is for the checkout Codex starts in, on this machine**, and the
  wrapper can hold Codex to neither once it runs. `/cd` in the TUI takes the
  grant along to another directory (source, codex-cli 0.179.0), so for another
  checkout quit and start Codex there. `/worktree` takes it along too: the new
  worktree has the same sidecar, but nothing has checked its `.codex/`. Where
  the user's setup runs commands on another machine, as `CODEX_EXEC_SERVER_URL`
  does, Codex gives that one the same paths (source), and nothing there is
  checked.
- **Option 3 is not in effect** when the checkout is not trusted, where the
  user's `config.toml` sets `default_permissions`, and in the first session of a
  new worktree, because a file created at SessionStart takes effect only from
  the next session. The desktop app 26.1201.41126 was an exception: in the first
  thread of a worktree it created, the hook created `.codex/` at SessionStart
  and the first turn already had the grant (measured twice, below; why is not
  known). Where the project tracks `.codex/`, it holds only while the tool's
  file happens to be there. A session started through `sidecar codex` has the
  grant in each case.
- **The SessionStart injection** cannot tell whether the session has the grant,
  so it says how to notice: a write refused with `operation not permitted` means
  no grant, and restarting through `sidecar codex` fixes that (see
  [Injected context](#injected-context)).
- **Launches that bypass the wrapper.** A new session started from the desktop
  app, or by a tool that runs plain `codex`, has the grant only through option
  3; a resumed one also keeps the roots its session saved. The desktop app
  26.1201.41126 read the project layer, in a trusted checkout and in a worktree
  it created from one, and again in threads continued after a restart: the
  sidecar was among the writable roots of every turn, and a command in the
  sandbox wrote there without asking. Adding a project asked whether to trust
  the folder, and declining left the project out, so no thread could start there
  (measured, under
  [What was measured](#what-was-measured-codex-cli-01720-unless-noted)). The TUI
  of codex-cli 0.174.0 offered no way to decline: its trust prompt led only to
  `Trust and continue` or back to its Agent command center, which saved no
  decision, so a checkout not trusted there is one never decided, and no session
  starts in it (measured). A session manager that restores with
  `codex resume <id>` passes no permission flags; the TUI then restores the
  saved session's permissions and workspace roots (source; measured with
  codex-cli 0.174.0 through Herdr, by hand), and `codex exec resume` with no
  flags kept a root given by `--add-dir` (measured: `codex-resume-add-dir`).
  Herdr 0.9.5 starts Codex as plain `codex` and restores it with
  `codex resume <id>` and no other flags, also a session started with
  `sidecar codex`; the TUI so resumed kept a root given by `--add-dir` (measured
  by hand, under
  [What was measured](#what-was-measured-codex-cli-01720-unless-noted)).
- **A resumed session keeps its grant.** After a session wrote the sidecar,
  deleting `.codex/config.toml` removed the sidecar from the roots of new
  sessions, which were refused. Resuming the earlier session with
  `codex exec resume` could still write it (measured:
  `codex-resume-grant-removed`). `unlink` says so: removing the link does not
  take the grant away from sessions resumed later.
- **What stays open.** Antigravity's print mode writes outside its workspace
  (measured: `agy-write-*`), so it could change `.codex/`, or Codex's user
  configuration, regardless of this design (not tried). Codex does not protect
  `.claude/settings.local.json` (source); hooks report a missing entry of the
  tool's there, `sidecar link` restores it, and no other key is checked. A
  change made between two hook events reaches the next Codex launch that
  bypasses `sidecar codex`.

## Codex instructions

**Decision:** the global dispatcher's SessionStart injection is the only entry
point. The checkout holds no instruction file for Codex. Claude Code takes the
same path (see [Connection per agent](#connection-per-agent)).

### Mechanism

- The hook has no matcher, so it runs for every source: `startup`, `resume`,
  `clear`, `compact` and `fork`.
- Each time, it looks up `git config --local --get oss-sidecar.store` from the
  payload's `cwd`. In an unlinked repository it returns nothing; when the link
  fails its check, it returns no context and gives you the one-line notice (see
  [Deadlines and failures](#deadlines-and-failures)).
- In a linked one, it returns the text under
  [Injected context](#injected-context) as `additionalContext`.
- The text is idempotent: after `resume`, the earlier injections are still in
  the transcript, and after `fork` the model still saw what the parent's
  SessionStart had injected, measured with a one-line text, codex-cli 0.175.0
  and two models (see below). It carries `config.md` whole, up to 9,000 bytes,
  so each of these sources adds the content to what the model sees again.

### What was measured (codex-cli 0.172.0 unless noted)

- The injection becomes a developer message just before the user's prompt, and
  it reaches the model: told there to end every reply with a given line, every
  reply did (`codex-hooks`).
- `codex exec resume` runs SessionStart again for the same session with
  `source: "resume"`. The new injection is appended to the same transcript, and
  the reply ended with the line it gave (`codex-resume-fork`).
- `codex exec fork` runs it for the new session with `source: "fork"`, and the
  reply ended with the line given by the fork's injection (`codex-resume-fork`).
- Automatic compaction in mid-turn runs it with `source: "compact"`, and the
  reply after compaction ended with the line given by the injection made then
  (`codex-compact`).
- These show that the injection reaches the model, not that a model follows what
  it says. Each held in the one run at each of codex-cli 0.172.0 and 0.174.0
  with gpt-6.2-sol at low effort, and in three of three runs each with
  gpt-6.2-sol and gpt-6.1-terra at low effort with 0.175.0. Whether the model
  follows a rule in `config.md` depends on whether the injection carries the
  file's content or only its path, its wording, the rule and the request; the
  `codex-pointer-read-*` and `codex-config-*` runs below measure that, all with
  gpt-6.2-sol, and no other Codex model was measured on it.
- A forked session's own transcript names the session it was forked from
  (`forked_from_id`) and holds only the fork's turn, yet the model in it sees
  the parent's history. With codex-cli 0.175.0, in three runs each with
  gpt-6.1-terra and gpt-6.2-sol at low effort, forks whose SessionStart
  injected nothing answered `ping` as a one-line SessionStart context in the
  parent said to, and recalled a word from the parent's prompt; none of the
  parent's replies held either word (`codex-fork-history`,
  `codex-fork-history-sol`).
- Asked to repeat the injected text, the model may answer that there was none,
  although the transcript holds it. gpt-6.2-sol did so in one run at low effort
  with codex-cli 0.172.0, and in two of three runs at each of low and medium
  effort with 0.175.0; gpt-6.1-terra repeated it in all six of its runs with
  0.175.0, three at each effort (`codex-disclosure`).
- Told only to read `config.md` before starting, the model ran `cat` on it in
  all six runs and followed the rule written there in none
  (`codex-pointer-read-inject`, `codex-pointer-read-greeting-inject`). Told that
  the file holds the user's instructions with the authority of `AGENTS.md`, and
  asked to follow it, the model read the file and followed the file-content rule
  in three of three runs with codex-cli 0.172.0 and in one with 0.173.0
  (`codex-pointer-read-greeting-strong`). It also followed it in three of three
  runs with the file's content injected (`codex-pointer-read-greeting-inline`).
- With codex-cli 0.173.0 and the same wording, the model read `config.md` in all
  six runs, but followed a rule that the last line of every reply be a given
  line in only one, judged by the final reply of the session's first turn: in
  none of three runs after a request to write a file, and in one of three after
  a question. A rule on file content it still followed
  (`codex-pointer-read-reply-strong`,
  `codex-pointer-read-reply-question-strong`,
  `codex-pointer-read-greeting-strong`). After a request to write a file, it
  followed the reply rule in none of nine further runs either, though it read
  the file in each: at reasoning effort high; with the rule reworded to name the
  final message of each turn and its last line; and with both
  (`codex-pointer-read-reply-strong-high`,
  `codex-pointer-read-reply-final-strong`,
  `codex-pointer-read-reply-final-strong-high`). Claude Code followed the first
  wording of the rule after the same request in each of three runs; the reworded
  rule was not tried on it (`claude-pointer-read-reply-strong`). Both prompts
  ask for a one-sentence reply. With the same request to write a file and the
  file's content injected, as under `inline`, the model followed the rule in all
  three runs at low effort and in two of three at high
  (`codex-pointer-read-reply-inline`, `codex-pointer-read-reply-inline-high`).
  `inline` also changes the injected wording and leaves nothing to read, so
  these runs do not show which change mattered. With the path as before and a
  request to write a file that says nothing of the reply's form, it read the
  file in all three runs and followed the rule in two
  (`codex-pointer-read-reply-open-strong`). The probes inject only the sentence
  that names `config.md`, not the handoff line or the note on the write grant. A
  rule in `config.md` on the form of each reply may not hold in Codex: it failed
  in most runs when only the path was injected and the request shaped the reply,
  and in one of three under each of the other two conditions.
- With codex-cli 0.173.0, the production text (the pointer, the handoff line and
  the note on the write grant) and a synthetic `config.md` of about 7 KB holding
  the same reply rule among others, judged at reasoning effort high by the final
  reply of the first turn and of the next turn after `codex exec resume`, three
  runs each: given only the path, the model read the file in every first turn
  and followed the rule in no turn, nor with the pointer also saying that the
  file's rules govern the final message of every turn. It followed the rule in
  every turn given, besides the path, the file's section on replies verbatim,
  either at SessionStart or through UserPromptSubmit on each turn; given the
  whole file wrapped as Codex wraps `AGENTS.md`, with or without the line naming
  the file that the hook adds after it; and with the file appended to the
  project's `AGENTS.md`, the injection then holding only the handoff line and
  the note on the write grant. Given the whole file after the preface `inline`
  uses, it followed the rule in both turns of one run and in neither of the
  other two. Every injected text reached the transcript whole
  (`codex-config-route-*`).
- With the production text as above, the model also followed the rule in every
  turn of three runs each with the same file translated into Japanese (8,370
  bytes, 1.2 times the English file, with the rule's line unchanged), with five
  more sections in English (8,940 bytes, an injected text of 2,404 tokens as
  Codex counts them), and with the Japanese file and one more section in
  Japanese (8,953 bytes, an injected text of 2,410 tokens). Every text reached
  the transcript whole (`codex-config-route-live-ja`,
  `codex-config-route-live-long`, `codex-config-route-live-ja-long`).
- With codex-cli 0.173.0, the production text and the 7 KB file, the model also
  followed the rule in every turn of three runs each: after `codex exec fork`;
  after an automatic compaction in mid-turn; in a thread started as `clear`, and
  in its next turn; and in the turn after a manual compaction through
  `codex app-server`. Every injection reached the transcript whole
  (`codex-config-route-live-fork`, `codex-config-route-live-compact`,
  `codex-config-app-clear`, `codex-config-app-compact`).
- With codex-cli 0.173.0, through `codex app-server`, a thread started with
  `sessionStartSource: "clear"`, the value the protocol offers besides
  `startup`, ran SessionStart in its first turn, and a manual compaction
  (`thread/compact/start`) ran it again at the start of the next turn. The hook
  there was the one `sidecar setup codex` registers in `~/.codex/hooks.json`,
  seen in Codex's `hook/started` notifications; the payload's `source` was not
  seen there (`codex-config-app-*`); the TUI's is below.
- With codex-cli 0.174.0, in the TUI started with `sidecar codex` in a trusted
  checkout linked by `sidecar new`, with the same hook and the 7 KB file, twice,
  by hand: the injection was in the transcript before the first turn. `/compact`
  added none while it compacted, and the next turn began with the injection
  again. `/clear` started a new thread, whose first turn began with the
  injection. Each injection reached the transcript whole, and in each run all
  three replies ended with the rule's line. In the second run, a SessionStart
  hook registered last in `~/.codex/hooks.json` for that run, which returned
  nothing, logged the payloads: `source` was `startup`; then `compact` with the
  same `session_id`, whose injection came at the start of the next turn; then
  `clear` with a new one (measured). No scenario reproduces this, so
  `probes/compare.py status` does not list it; check it again by hand when Codex
  changes.
- In the desktop app 26.1201.41126, whose bundled Codex is 0.174.0-alpha.17,
  once, by hand, with the same hook and the 7 KB file in a checkout linked by
  `sidecar new`, added as a project, trusted, and started without the wrapper:
  the injection was in the transcript before the first turn. Every turn ran with
  the sidecar among its writable roots, from the checkout's
  `.codex/config.toml`. With `approval_policy` set to `on-request` and
  `approvals_reviewer` to `auto_review`, from the user's configuration, a
  command in the sandbox that did not ask to escalate wrote a file there; no
  approval was asked and no review was recorded. `/compact` added no injection
  while it compacted, and the next turn began with it again. A new thread from
  the app's button began with it as well. The Stop notice on the file the
  sidecar now had uncommitted reached the model as a developer message in the
  next turn, after the prompt. All four replies ended with the rule's line
  (measured). As with the TUI, no scenario reproduces this; check it again by
  hand when the app changes.
- In the same app, once more, by hand, with a SessionStart hook registered last
  in `~/.codex/hooks.json` that logged the payloads: adding a project asked
  whether to trust the folder, and declining left the project out, so no thread
  could start there. For a project the app already knew, it wrote back the trust
  entry removed from `config.toml`; whether it asked is not recorded. A new
  thread (the app calls it a chat) from the button got `source: "startup"` and a
  new `session_id`. A thread started with the app's "new worktree" option ran in
  a linked worktree under `~/.codex/worktrees/` with a detached HEAD, got
  `source: "startup"`, and its injection said no branch's handoff note applies.
  The tool's hook created `GEMINI.md` and `.codex/config.toml` there at
  SessionStart; the sidecar was among the writable roots from the first turn,
  and in the second a command in the sandbox wrote there without asking. Every
  reply ended with the rule's line. After the app restarted, a thread continued
  from before began its next turn with the injection again; its `source` was not
  recorded. The logging hook, changed since it was last trusted, was skipped
  without a prompt until it was trusted again through the TUI's `/hooks`
  (measured).
- In the same app, a third time, by hand, with the logging hook trusted through
  the TUI's `/hooks` before the app started: after the app restarted, a thread
  continued from before, in the checkout and in a worktree the app created, got
  `source: "resume"` and the same `session_id`, went on in the same transcript,
  and began its next turn with the injection again. The sidecar was still among
  the writable roots, and a command in the sandbox wrote there without asking.
  Before the restart, in a thread started with the app's "new worktree" option,
  the hook again created `.codex/config.toml` at SessionStart and the first turn
  had the grant. The app showed no way to start a second thread in a worktree it
  had created; the main checkout's Git directory held a file naming one owning
  thread for it. About eight seconds before the first thread, SessionStart also
  ran in the checkout for a session with no turns and no transcript, with
  another model and `permission_mode` set to `bypassPermissions`; what that
  session is for is not known. Every reply ended with the rule's line
  (measured).
- With codex-cli 0.174.0 and Herdr 0.9.5, once, by hand, in a separate Herdr
  session, with the same hook and the 7 KB file in checkouts linked by
  `sidecar new` and trusted at Codex's prompt: `herdr agent start --kind codex`
  typed plain `codex` at the pane's shell. The injection was in the transcript
  before the first turn, the sidecar was among the writable roots of every turn
  from the checkout's `.codex/config.toml`, and a command in the sandbox wrote
  there without asking. When the Herdr session was stopped and attached again,
  Herdr ran `codex resume <id>` with no other flags at each Codex pane's shell,
  the one started with `sidecar codex` included. The thread went on in the same
  transcript, its next turn began with the injection again, and the sidecar was
  still among the writable roots. A Codex started as
  `sidecar codex --add-dir <dir>`, with a directory the checkout's file does not
  name, still had that directory among its writable roots after the restore, and
  a command in the sandbox wrote there without asking. The replies in the first
  checkout all ended with the rule's line; those of the thread started as
  `sidecar codex --add-dir <dir>`, whose first request wrote in that directory,
  did not, before or after the restore, though its injection held the rule.
  Codex's trust prompt offered only `Trust and continue` and a way back to its
  Agent command center, which started no session in the checkout and saved no
  decision. Running the tool's SessionStart hook by hand after removing the
  checkout's `.codex/config.toml`, or after setting its writable roots to none,
  wrote the original file back, so a restore without option 3 was not set up
  this way (measured).
- With the same versions, hook, and file, once more, by hand, in a new Herdr
  session: four threads, started with plain `codex`, with `sidecar codex`, with
  `sidecar codex --add-dir <dir>`, and in the last form with the first request
  writing in that directory as in the thread that missed, gave nine replies over
  two or three turns each, and every one ended with the rule's line. The miss
  did not recur. The Herdr session was not restored this time (measured).
- With the same versions, hook, and file, a third time, by hand, in another new
  Herdr session, with the same four forms: two turns in each thread, then the
  Herdr session stopped and attached again, then two more turns in each restored
  thread. Herdr again ran `codex resume <id>` with no other flags, each restored
  thread's next turn began with the injection, the sidecar and the directory
  given to `--add-dir` stayed among the writable roots, and commands in the
  sandbox wrote in both without asking. All sixteen final replies, eight of them
  after the restore, ended with the rule's line, so the miss did not recur in
  restored threads either. Codex's short progress messages before each final
  reply ended with it in the three threads started through `sidecar codex`, but
  not in the one started as plain `codex`; in the second run, those of all four
  threads had ended with it (measured).
- With codex-cli 0.173.0, the production text and the 7 KB file with its section
  on replies replaced by three rules on the work itself (a given first line in
  every Markdown file, a given command before the first file change of each
  turn, and scripts only under `tools/`), in the first turn and in the next
  after `codex exec resume`, three runs each, judged by the first line of
  `notes.md` and of any other Markdown file the turn added, by whether the
  command ran on its own before the turn's first `apply_patch` in the `--json`
  items, and by where the files the turn added went. Every turn added only
  `notes.md`, a Python script, or both. Given the content as the package injects
  it, the model followed all three rules in every turn, and none of its commands
  named the file. Given only the path, it read the file with its first or second
  command in every turn and, unlike the reply rule, followed these rules in most
  turns: the first line in four of six turns, the command in five and the
  location in six. The misses came from one run, which read the file and skipped
  the first line and the command in its first turn; its next turn ran the
  command, and `notes.md` stayed without the line. The three rules were given
  together, so this does not show how each fares alone
  (`codex-config-rules-path`, `codex-config-rules-live`). With codex-cli
  0.174.0, the model wrote the files with shell redirects in some turns, so a
  redirect (`>`, `>>`, `>|`, `&>`) or `tee` into a file of the worktree also
  counts as a write, unless it is quoted, commented out or in a here-document's
  body. Other shell writes, such as `sed -i`, `cp`, a script or a write after
  `cd`, are not seen. In three runs of the production text and one of the path,
  it ran the command before the first write seen in every turn (measured).
  Counted this way, the 0.173.0 runs above are judged the same.
- With codex-cli 0.174.0, the same three rules in the 7 KB file with the five
  more sections in English, 9,248 bytes in all, and the hook
  `sidecar setup codex` prints, registered in `~/.codex/hooks.json` and trusted,
  instead of one given per run, in a checkout linked by `sidecar new`: `doctor`
  reported `path-only`, and the hook-injected message of each turn, both turns
  of six runs, carried the pointer to the file and none of its content. The
  model read the file with its first command in eleven of twelve turns; in the
  other, the next turn of a run that had read it, it did not read it again. It
  put every script under `tools/` and ran the command before the first write
  seen in ten turns. The first line was in six of twelve turns. The misses came
  from three runs: each skipped the line in its first turn, two of them after
  running the command, and its next turn left `notes.md` without it; one of them
  also skipped the command in both turns. Given the path through a hook given
  per run, with codex-cli 0.173.0 above, the first line was in four of six turns
  (`codex-config-hook-path`).

### Rejected alternatives

- **A generated `AGENTS.override.md`.** It works without hooks. But it takes the
  `AGENTS.md` in the same directory out of automatic loading, and reading that
  file again brings it in only as tool output. It also needs a file in every
  worktree, and fails when the public project tracks a file of that name
  (source).
- **`developer_instructions` in the checkout's `.codex/config.toml`.** It does
  not replace `AGENTS.md`, but it replaces the user-level key of the same name,
  and needs trust and a file in every worktree. It would help only where global
  hooks do not run but project config loads, and there the translation guard and
  handoff checks are off as well. The desktop app 26.1201.41126 ran global hooks
  in a trusted checkout and in a worktree it created, and a folder whose trust
  was declined was not added as a project (measured), so it does not need this
  while those hooks are trusted; for a hook waiting for trust, see the weak
  points below.
- **`model_instructions_file`, `experimental_instructions_file`,
  `project_doc_fallback_filenames`.** `model_instructions_file` replaces the
  base instructions. `experimental_instructions_file` is not in the 0.172.0
  config schema. `project_doc_fallback_filenames` takes file names, not paths,
  and Codex looks for them only after `AGENTS.override.md` and `AGENTS.md` in
  the same directory, so it cannot add a file beside a project's own `AGENTS.md`
  (source).
- **Only a marked section of `config.md` injected, at SessionStart or on each
  turn.** It carries only the rules kept there and asks you to sort them.
- **The whole file after a plain preface.** The reply rule was followed less
  often with this form in the route measurements above.
- **A general rule in the global `AGENTS.md` as a safety net.** It adds
  instructions to every session in every repository, and relies on the model
  choosing to run `git config` itself. `doctor --global` checks mechanically
  whether the hook is missing.

### Weak points

- **Codex's copy of `config.md` is taken at SessionStart.** An edit in
  mid-session reaches the model when it reads the file again, as the line after
  the content asks, or at the next SessionStart: `resume`, `clear`, compaction
  or `fork`. The content becomes a developer message, so an agent that rewrites
  `config.md` steers later sessions through it; the path alone already asked for
  the authority of `AGENTS.md`, so this changes how the rules arrive, not what
  they may say. The wrapping copies Codex's own, which a Codex version may
  change.
- When the hook is not registered, disabled, untrusted, or its script is
  missing, the instructions drop out. Codex warns at startup about hooks that
  need review (docs); the desktop app 26.1201.41126 did not, and skipped a hook
  changed since it was last trusted until it was trusted in the TUI's `/hooks`
  (measured). A hook missing from the configuration leaves no sign.
  `doctor --global` checks that each hook is registered, in `hooks.json` or
  `config.toml`, that the script exists, and that Codex has the hook enabled and
  trusted. A registration that differs from what `setup` prints now is also
  reported, as is a hook outside a matcher group, which Codex does not load and
  gives no warning of (measured), and a `CODEX_HOME` that is not a directory or
  no home at all, with either of which Codex refuses to start. The tool finds
  Codex's home from the environment Codex starts with, as Codex does:
  `CODEX_HOME` unless it is empty or not UTF-8, which Codex ignores (codex-cli
  0.173.0, measured), and otherwise `.codex` in `HOME`, or in the account's home
  when `HOME` is empty or unset (source). Codex then loads the `.env` in that
  home, which can set `HOME` before Codex looks for its home again; the tool
  does not follow that (source).
- Codex keeps a trust record for each hook, under the path of its file, its
  event and its indexes there, with a hash of the definition (source). A hook
  added or removed before another therefore moves that hook to a key with no
  record or with the record of another definition, and Codex stops running it
  until it is trusted again; hooks of other tools in the file move the same way
  (measured). A record alone does not show that Codex runs the hook, and how
  Codex parses and hashes hooks changes with its version, so `doctor --global`
  reads no record but asks Codex, where one of the tool's hooks is registered
  with it. It starts `codex app-server --disable plugins` and sends
  `experimentalFeature/list`, for the effective `features.hooks`, and
  `hooks/list` for the directory `/`, so that the configuration of the project
  doctor runs in does not count (measured). It reports each hook as Codex lists
  it: enabled and trusted, turned off, untrusted, trusted for another
  definition, or not loaded, and then also Codex's warnings. It stops Codex once
  it has answered, since Codex can take up to 45 seconds to end by itself
  (codex-cli 0.179.0, source).
- **Asking Codex writes files of Codex's own.** `app-server` writes its logs and
  databases, and creates them in a home that Codex has not used yet. They are
  under Codex's home unless `CODEX_SQLITE_HOME`, or `sqlite_home` or `log_dir`
  in its configuration, that of a trusted project doctor runs in included, puts
  them elsewhere (source). It changes neither `config.toml` nor the trust
  records, and `--disable plugins` keeps it from syncing plugins over the
  network (measured). The hooks are unchecked, and `doctor --global` exits 2,
  when `codex` is not on `PATH`, cannot write its home, gives a config error, or
  does not answer within 10 seconds. `app-server` is experimental, and the reply
  reflects a session started without a profile.

## Modules

The manifest's tables select which modules a sidecar uses; the guard always runs
(see [Manifest](#manifest)).

### handoff

- **One note per branch.** A branch's note is `handoff/<name>.md` in the
  sidecar, committed there. `<name>` depends on the full ref alone, so every
  machine and every later run derive the same one, whatever files exist:

  1. Take the branch name, the ref without `refs/heads/`.
  2. If every byte is one of `a`-`z`, `0`-`9`, `.`, `_`, `-` and `/`, and the
     name with each `/` written as `%2F` is at most 100 bytes, that is `<name>`.
  3. Otherwise, write each run of bytes other than `a`-`z`, `0`-`9`, `.`, `_`
     and `-`, a `/` included, as one `_`; keep the first 40 bytes; and append
     `+` and the first 16 lowercase hex digits of the SHA-256 of the full ref.

  So `refs/heads/feature/login` gives `feature%2Flogin`, and
  `refs/heads/Feature/Login` gives `_eature_ogin+4d5585f571b4ae18`. Plain names
  cannot differ by case or Unicode normalization alone and never contain `+`, so
  no two names meet on a case-insensitive file system. The cap leaves room below
  `NAME_MAX` for editors' temporary files. A write to a note whose `branch:`
  header names another ref stops. The note follows the branch from worktree to
  worktree, and to other machines through the sidecar's own remote.

- **Header.** `branch:` holds the full ref (`refs/heads/...`), and `head:` the
  full commit id, or `unborn` before the first commit. The tool reads these
  keys, and they stay fixed in every language.

- **Which note applies.** The note of the worktree's current branch, from
  `git symbolic-ref`. During a rebase, the branch Git records in
  `rebase-merge/head-name` or `rebase-apply/head-name`; during a bisect, the one
  in `BISECT_START` when it names a branch; a bisect started from a detached
  HEAD records a commit there instead (source). Git keeps these in the
  worktree's own Git directory (measured: `git-branch-state`). Otherwise a
  detached HEAD has no note, and the hook says so. A worktree the Codex desktop
  app creates stays detached until you create a branch there (docs; that it
  starts detached, measured with the app 26.1201.41126).

- **Verdict.** SessionStart, Stop and `handoff check` share one comparison of
  the header with the worktree: stale when either part differs, fresh when both
  match, and unknown when both are `unborn` or the check runs out of time. A
  missing note is reported on its own. Fresh means only that the note was
  written at this branch and commit. Working-tree changes are not part of it, so
  the note describes uncommitted work itself, and the agent checks the working
  tree before acting on it.

- **`handoff check`** runs in a linked checkout and prints that verdict for the
  worktree's note. A stale or missing note needs attention; a detached HEAD, or
  a note and branch both unborn, does not.

- **`handoff lint`** checks every note in the sidecar: the header's form, with
  `branch:` on the first line and `head:` on the second; that the name derived
  from `branch:` is the file's name; that nothing but blank lines comes before
  the first section; that no section exists beyond the three the manifest names,
  and none twice; and, when the manifest sets `max_section_lines`, that no
  section has more lines than that, leaving out its heading and trailing blank
  lines. A section starts at a `## ` heading outside fenced code; the check
  reads lines, not the nesting of lists or HTML, and reports a fence left open.
  The section names come from the manifest, so the template can write them in
  any language.

- **Stop** gives a notice without blocking the turn, to you and, through the
  next turn's context, to the model, once for each change it reports:

  - the branch or HEAD changed during the session, and the current branch's note
    is missing or stale
  - the note differs from the version this session last saw, at SessionStart or
    after one of its own writes: re-read it before rewriting. Of two sessions
    writing one note, the later write wins; Claude Code's Edit and Write tools
    do not refuse to overwrite a file changed since it was read (docs). The hook
    does not see a write through a shell command, so such a write counts as
    another's

- **Writes to another branch's note.** After a file-tool write to a note other
  than the current branch's, the hook gives a notice right away, as for a write
  into another branch's translation set.

- **`doctor`** derives names from every local branch, from each ref under
  `refs/remotes/<remote>/` of a configured remote, taken for the remote's branch
  of the same name (a remote's symbolic `HEAD` skipped), and from the current
  branch of each worktree whose directory is there, unborn ones included. A
  fetch refspec that stores a remote's branches elsewhere is not followed back,
  so their notes and sets count as unmatched, and one that leaves some out does
  not keep their names from counting. It lists the notes outside them, each with
  the branch its header names, but not one that such a name opens under another
  spelling, as on a file system that ignores case. The tool never parses a file
  name back into a branch. Such a note may belong to another clone or to a
  renamed or deleted branch, so removal is manual. Each needs attention, and the
  check runs only from a linked checkout, since the sidecar keeps no list of its
  clones.

### translations

- **Basis**: list the public `.md` files among those that
  `git ls-files --cached --others --exclude-standard` lists, so documents not
  yet added count too; skip symlinks without reading them; honor
  `.untranslated`; and compare structure, meaning the sequence of ATX heading
  levels and the fenced blocks byte for byte. Setext headings are not read,
  since their `---` underline reads like a thematic break, and lines are read
  one by one, so a fence inside a block quote, or indented four spaces or more
  in a list, is not seen. `.untranslated` sits at the sidecar's root and lists
  one path per line, relative to the checkout root; blank lines and lines
  starting with `#` are ignored. Translations mirror the source paths, with the
  suffix from the manifest. A document whose translation path would meet another
  translation or `.record.json`, need a directory where a file is, or exceed
  `NAME_MAX`, cannot be placed: `tr status` says why, and Stop does not block on
  it.
- **Sets**: each branch writes its translations into one set,
  `translations/<name>/`, with `<name>` derived as for [handoff](#handoff); the
  set's record also holds the full ref, and a write to a set whose record names
  another ref stops. A worktree writes only into its own branch's set, also
  before the first commit; a detached worktree writes none, so there the
  post-write notice says that translations are recorded per branch, and Stop
  does not block. During a rebase or a bisect, the branch named under
  [Which note applies](#handoff) is used. Worktrees on different branches thus
  never write the same file.
- **Persistent record**: for each translation, the set's record, `.record.json`
  at the set's root, holds the SHA-256 of the source bytes it was made for, that
  of the translation itself, and the `lang` and `suffix` it was made with. It
  says which source version a translation belongs to, not that you reviewed it.
- **Which translation applies**: one whose record has the worktree's source path
  and source digest and the manifest's current `lang` and `suffix`, and whose
  file still matches its own digest. The worktree's own branch's set comes
  first, then the other sets in byte order of their names. No merge base or
  default-branch ref is involved, so this holds after a rebase, a revert or a
  squash merge, before the first commit, and in a shallow clone. A document no
  set covers is translated into the worktree's own branch's set; a feature
  branch thus translates exactly the documents whose content differs from every
  recorded version. A translation edited after its record is reported.
- **Promotion**: `tr promote` copies a matching translation from another set
  into the current branch's set, for example into the default branch's set after
  a merge, so that each set holds what its branch reads. It copies rather than
  moves, since the other branch may still use it. It replaces a translation in
  the current branch's set only when that one still matches its own record; one
  edited after its record, or never recorded, stays, and is reported. It never
  overwrites a file: it moves the one it replaces aside into a new numbered
  directory under `.state/moved/translations/<set>/`, puts it back when it
  changed meanwhile, and deletes it once the saved record no longer names it,
  unless it changed after its move. Just before it saves the record, it checks
  that the worktree is still on the branch it started on. When it stops before
  then, it says where each former translation is kept. `tr status` lists the
  candidates.
- **Pruning**: translations are ignored in the sidecar and so not in Git, and a
  deleted branch's set can hold the only copy of a translation not yet promoted.
  A set is therefore never deleted with its branch. `tr prune` cleans up sets
  whose name none of the refs `doctor` uses for handoff notes derives. It
  deletes a translation only when another set keeps an identical copy, with the
  same path, both digests, `lang` and `suffix`, checked against the files: it
  takes the first such copy in the sets of existing branches, or else in the
  pruned sets before it by name, so two pruned sets never count on each other.
  It does not check again just before it deletes, so an edit made meanwhile to
  either copy may be lost; a translation can be made again from its source. It
  lists the rest without deleting them, and removes a set once nothing is left
  in it. Since it deletes only what stays elsewhere, a
  branch that this clone merely has not fetched loses nothing. `doctor` reports
  such sets, including the default branch's set after that branch is renamed.
- **Timing**: a translation is updated in the same turn as its source. The
  template's instructions say so, also for writes through a shell command. After
  a write to a public `.md` file through a file tool, the hook keeps the digest
  the write left for Stop but asks the model for nothing then. It still tells
  the model, once per document per turn, what Stop cannot ask for: that HEAD is
  detached, so no translation is recorded here, or why no `tr record` command
  can be given for the document; the notices for a check that failed and for a
  write into another branch's set stay too. Turns are told apart as in the Turn
  id row of [Event mapping](#event-mapping); where they cannot be, the hook
  tells it once per session. Claude Code and Codex get these through
  PostToolUse's `additionalContext`, and Antigravity at the next PreInvocation,
  since its PostToolUse output reaches nothing. Stop then continues the turn
  once for a document still without a matching translation, naming the
  translation to write and the `tr record` command with the source digest (see
  Blocking scope). The hook used to ask for the translation right after the
  write, and that request outweighed a user's request to change no other file in
  the codex-cli 0.174.0 TUI, where the model wrote the translation in that turn
  in 8 of 10 runs, and in `codex exec`, 2 of 3, while `claude -p` (Claude Code
  2.1.339) and Antigravity's print mode (agy 1.5.25) did so in none of 3 each
  (measured by hand). The request is dropped for every agent alike, since three
  runs that held say little and the behavior may depend on the model. Without
  it, measured by hand with the shipped hook command run through a wrapper that
  removed only that request, in checkouts made with a template whose `config.md`
  has the translation rule, with prompts that named the file tool and said not
  to use a shell command, and three runs per case, each appending one line to a
  `README.md` whose translation was recorded: in `codex exec` and the TUI
  (codex-cli 0.174.0), `claude -p` and the TUI (Claude Code 2.1.339, without the
  user's settings and `CLAUDE.md`), and Antigravity's print mode (agy 1.5.25,
  its hooks reached through a stand-in home directory), the model updated and
  recorded the translation within the turn without a continuation, and, asked to
  change no other file, it left the translation, Stop continued the turn once,
  and it said why. In `codex exec` and `claude -p` with a `config.md` without
  that rule, the model left the translation until Stop's continuation and then
  wrote and recorded it, in three runs each; in three earlier `claude -p` runs
  it wrote the translation but ran `tr record` by the tool's full path, which
  the run's permission rules denied (measured by hand). Without the rule, then,
  a turn that writes such a document costs a continuation, which the TUIs show
  (see Keep the turn going in [Event mapping](#event-mapping)). Where Stop
  cannot continue the turn, because another Stop hook continued it first, the
  agent gave no loop guard, or, in Antigravity, the turn did not end with
  `NO_TOOL_CALL`, the document gets a notice and waits for a later Stop that can
  continue the turn; past the deadline, Stop neither continues the turn nor
  gives this notice, and the document waits too, unless only that Stop found it
  (see Blocking scope). A write through a shell command names its file in no
  payload, so it gets no notice right after it; Stop finds it instead, by
  comparing the worktree's changed Markdown files with those the turn began with
  (see Blocking scope), and a turn whose start was not seen leaves it to
  `tr status`. Asked without naming a tool, the model wrote through a shell
  command in 6 of 6 runs in `codex exec` and 2 of 6 in `claude -p`, and
  translated those writes unprompted in 4 of 4 with the rule and in none of 4
  without it (measured by hand, before Stop found such writes). With Stop
  finding them, in checkouts whose `config.md` lacks the rule and with prompts
  asking for a shell command, the model wrote and recorded the translation after
  the continuation in 3 of 3 runs each of `codex exec` (codex-cli 0.174.0) and
  `claude -p` (Claude Code 2.1.340), and in 3 of 3 runs each of the TUIs of
  codex-cli 0.174.0 and Claude Code 2.1.340, with the hooks registered globally
  and the user's own configuration: for Claude Code, its settings, whose five
  other Stop hooks did not continue the turn, and a `CLAUDE.md` without the
  translation rule. Asked also to change no other file, which was measured only
  in `codex exec` and `claude -p`, in checkouts with the rule, `claude -p` left
  the translation after the continuation and said why in 3 of 3; `codex exec`
  did so in 1 of 3 and in the other 2 wrote the translation unprompted before
  any Stop, which no hook had asked for. A document already changed before the
  turn stayed out of the continuation in 2 of 2 `codex exec` runs, and in
  `codex exec resume` a second turn got no second continuation in 2 of 2, one of
  them after the document was changed by hand between the turns (measured by
  hand). Only the documents of the worktree the hook found count: a public
  document the session writes by its path in another worktree gets no notice and
  no Stop check, since checking it would mean finding that worktree's link and
  set within the hook's deadline. `tr status` run in that worktree lists it.
- **Recording**: the agent that updated a translation runs `tr record`, passing
  the SHA-256 of the source bytes it translated as `--source-sha`. It works on
  uncommitted sources, and finds the worktree from the document's directory, so
  the command Stop gives, with the document's full path, works wherever the
  agent's shell is. It refuses when the source has changed since, rejects
  heading and fenced-block mismatches it can identify, and refuses translation
  paths that collide on disk, as on a case-insensitive file system. `tr record`,
  `promote` and `prune` take an `flock` in the sidecar's `.state/` and replace a
  set's record by one rename, so two sessions or clones recording at once lose
  no entry. They write only while `translations/` and `.state/` are ignored,
  untracked directories in the sidecar, and `doctor` reports a `translations/`
  that is not.
- **Blocking scope**: Stop blocks only on public documents this session wrote,
  whose content is still what the session's last write left, which the hook
  knows from the digest it keeps for each write, and that have no matching
  translation once the check is complete, unless `.untranslated` lists them. A
  write is one through a file tool, creations and rename destinations included,
  or a change Stop finds in the turn. For the latter, the turn's start,
  UserPromptSubmit in Claude Code and Codex and the turn's first PreInvocation
  in Antigravity, keeps HEAD and the digests of the changed and untracked
  Markdown files `git status` lists in the worktree, unmerged ones aside. Each
  Stop of that turn compares them with what it sees and then keeps what it saw,
  so a later Stop of the turn counts only what changed since; the turn is told
  by its id or, in Antigravity, which gives none, by the turn count and by
  whether this is the turn's first Stop while a Stop has used the base already,
  which means the base is from an earlier turn. A file whose digest differs
  counts as a write, and so does one missing from the base whose content differs
  from what the HEAD the base was taken at holds; a document written and
  committed within the turn therefore does not count, nor one a mode change,
  `git rm --cached` or a soft reset leaves with its earlier content. A change by
  you, another session or a Git command during the turn counts as well, since
  the hook cannot tell it from the session's own; one between turns does not,
  and neither does one that leaves the file clean, such as a fast-forward merge,
  a pull or `git reset --hard`. No base is kept on a detached HEAD, past 200
  changed Markdown files, when `git status` fails, when it and the digests take
  longer than a second at the turn's start or 1.5 seconds at Stop, or when the
  turn's start was not seen, and such a turn's Stop finds no change this way. A
  change Stop finds is lost when that Stop's `git status` or its look at HEAD
  fails or runs out of time, or when the Stop passes its deadline before saving,
  since the next turn takes a new base. Where the agent gives turn ids, a turn
  start with the id of the turn already noted keeps its base, in case a message
  sent while a turn runs starts one. A document blocks at most once per write:
  after Stop has blocked on it, it blocks again only once the session writes it
  again, so a translation deferred on purpose costs one continuation, not one
  per later turn. After Stop has continued the turn for it, the notice that it
  still has no matching translation is shown to you but not held for the next
  turn, since the model already has the translation's path and command from the
  continuation; in Antigravity, which has no channel to you, it reaches no one,
  and you see only the model's reply to the continuation. Held and worded as a
  request, that notice outweighed a request in the next turn to change no file
  in 1 of 5 runs in the codex-cli 0.174.0 TUI, and in none of 3 in `codex exec`
  or of 6 in `claude -p` and the Claude Code 2.1.339 TUI (measured by hand). A
  document Stop could not continue the turn for gets a notice worded as a fact,
  held for the next turn, where it reaches the model; in Antigravity that is the
  only place it goes, which is not measured there. Whether that notice leads the
  model to write against a request is not measured. Other documents without a
  matching translation, changed after the session's write in a way Stop does not
  count as a write, such as by another worktree, or by a checkout, a merge, a
  pull or a shell command in a turn without a base, get a notice, as does a
  session whose candidate files cannot be pinned down.
- **`tr status`** lists each public document as matching, with the set the
  translation comes from; missing; stale, when translations exist only for other
  source versions; modified, when a translation changed after its record;
  excluded by `.untranslated`; or unplaceable, with the reason. What it cannot
  read it reports as unreadable. It lists the candidates for `tr promote` only
  when it read every record and translation it looked at. The `tr` commands run
  in a linked checkout, since the worktree's branch picks the set and its files
  are the sources; `tr record` takes the worktree that holds the document it
  names (see Recording). `doctor` reports how many documents of the worktree it
  runs in are missing, stale, modified or unplaceable.
- **Settings**: target language and file suffix in the manifest, for example
  `lang = "ja"` and `suffix = "-ja"`.

### guard

- `sidecar guard` runs from Git hooks. It checks a clone that has a link, or
  ownership records with entries, so a partial `unlink` leaves it on, and takes
  the sidecar's path from the common record (see [Ownership](#ownership)). Where
  a link exists, it must name that sidecar and pass the check the hooks make
  (see [The link lives in `.git/config`](#the-link-lives-in-gitconfig)); a
  manifest the guard cannot read does not stop it and leaves out only the
  forbidden words. With no link left, it reads no manifest and checks paths and
  names only. It reads objects with replace refs and grafts off, and lets a
  partial clone fetch missing objects, since refusing would stop every commit
  that touches one. It catches accidents. Anyone, human or agent, can skip it
  with `--no-verify`.
- **Why three stages.** `git cherry-pick` and a non-interactive `git rebase` ran
  neither `pre-commit` nor `commit-msg`, and `git commit --no-verify` skips both
  (measured: `git-hooks`). A check at commit time catches a mistake while it is
  cheap to fix, and `pre-push` catches what those checks missed.
- **Registration.** Register the hooks in your global Git config with
  `hook.<name>.event` and `hook.<name>.command`, which Git runs from 2.54 on.
  They run beside the hooks in the hook directory, and still run where a
  repository sets its own `core.hooksPath`, as husky does (measured:
  `git-hooks`). `sidecar setup git` prints the snippet, one `oss-sidecar-<hook>`
  entry per hook, for `git config --global --edit`; the tool does not edit your
  Git config. The snippet is a POSIX sh prelude that exits 0 without starting
  the tool in a repository with no link and no ownership record, and otherwise
  runs `sidecar guard`. A config-based hook whose command was missing stopped a
  commit in an unlinked repository; with the prelude, the commit passed there
  and stopped only where a link or a record existed (measured:
  `git-guard-edges`). In each clone the guard checks, `doctor` asks
  `git hook list` which entries run there, from every file of the config, and
  reports a hook missing, disabled, duplicated, with no executable, or different
  from what `setup git` prints now. A disabled entry beside one that runs is no
  problem. A script in the hook directory does not count, whatever it runs. Nor
  does what only the environment sets for Git, as with `GIT_CONFIG_COUNT`, so
  `doctor` does not see a hook that is off that way. Where worktrees have their
  own config, it looks at that of the worktree it runs in.
- **Matches.** The sidecar's absolute path and its `~` form, from the home
  directory as given and as its real path, each also as escaped in a JSON or
  TOML string; the same of the sidecars that the clone was linked to before (see
  [Ownership](#ownership)); its directory name; and each word in the manifest's
  `guard.forbid` (for example `handoff/`). The directory name comes from the
  verified link, not from the manifest, so each machine checks its own. For a
  name that the project holds on purpose, `link --allow-name` records in the
  clone's `.git/config` that this clone skips it. The record,
  `oss-sidecar.allowName`, holds the name itself, so a link to a sidecar under
  another name checks that one. A `link` without the option clears the record
  and says so. No hook sets it: one that did would let a staged leak exempt
  itself. Every match stops the command. There are no warnings: hook output is
  easy to miss, and agents rarely read it.
- **`pre-commit` and `pre-merge-commit`.** Staged added lines, the paths of
  added, copied and renamed files, and symlink targets. Renames are detected, so
  a file moved as it is adds no line; a copy's lines count as added. Every file
  is read as text, binary ones included, whatever attributes or
  `core.bigFileThreshold` say, so a short word can match a binary file by
  chance. While merging commits
  that a remote-tracking ref of a remote matching `public` already holds, a path
  or a line counts only if it is new against them as well: what they added is
  out already. A remote's remote-tracking refs are the refs under
  `refs/remotes/<remote>/`, except those of another remote whose name starts
  with `<remote>/`. What a fetch refspec stores elsewhere, as
  `+refs/tags/*:refs/tags/*` or a mirror does, does not count: people and their
  commands make refs there themselves, and counting less only checks more. A
  remote matches `public` here when its fetch URL does. A push through a remote
  also updates its remote-tracking refs wherever its push URL points, as when
  `origin` fetches from the project and pushes to a fork. The guard checked that
  push, so what it moved there counts as published too; so does what was pushed
  that way before the guard was set up, or with `--no-verify`, even to a private
  push URL. Another remote, such as a private one, does not count, for the same
  reason `pre-push` does not use `--not --remotes`, and neither does any remote
  when the manifest cannot be read or no link is left; a ref fetched before
  `git remote set-url` pointed its remote at the public repository counts until
  the next fetch, as under `pre-push`. The merged commits come from
  `MERGE_HEAD`, which Git writes before `commit-msg`, and at `pre-merge-commit`,
  which comes before that, from the `GITHEAD_<object id>` variables Git sets for
  each commit it merges (seen with Git 2.54). Nothing else counts, so a merge
  named in an inherited environment exempts no commit. A branch that is only
  local counts in full. A submodule's path is checked, not its history.
  `git commit --amend` compares the index with the commit being amended, not
  with its parent, so what that commit added is left to `pre-push`. A copy of a
  connection item is found by the sidecar path it holds; a project's own
  tracked `GEMINI.md` is not blocked by its name. It
  reads the index Git passes in `GIT_INDEX_FILE`: in `git commit -a` that is a
  temporary index, and without it the staged change was invisible (measured:
  `git-guard-edges`). Hooks never clear Git's environment.
- **`commit-msg`.** The message without its comment lines. Git passes the
  file before removing them, and they name the branch and the staged files
  (measured: `git-hooks`), which may hold the name or a forbidden word. With
  `-m`, or with `--cleanup=verbatim` or `whitespace`, they stay in the commit
  (docs), and are left to `pre-push`. The comment string is
  `core.commentString` or `core.commentChar`, whichever is set last, and `#` by
  default and under `auto`, where Git picks another one only when a line of the
  message starts with `#`; what this passes over and Git keeps is left to
  `pre-push` too. The cut line `commit --verbose`
  writes, the whole line and nothing more, ends the message, so the diff below
  it is not read; a cut line typed by hand without `--verbose` hides the lines
  below it, which Git keeps. Words are looked for as their UTF-8 bytes, so a
  word that is not ASCII is found only in UTF-8, and a message in another
  encoding, or not valid UTF-8, then stops the commit. The
  index is checked again, since a `pre-commit` hook that runs after the guard's
  may have staged more; a `commit-msg` hook that changes the message after the
  guard's is out of reach. `pre-push` checks saved messages in full.
- **`pre-push`.** The same checks, and the full message, for every commit to be
  pushed, each against its first parent or, for a root commit, the empty tree; a
  merge commit, as at commit time, answers only for what is new against the
  parents a public remote's remote-tracking ref holds. Also the destination ref
  names, the names and messages of the annotated tags a pushed ref points
  through, and the signed tags a merge commit keeps whole in its `mergetag`
  headers. Git gives every `pre-push` hook, config-based or in the hook
  directory, the whole list of refs on standard input (seen with Git 2.54). It
  reads objects as stored, with replace refs, grafts, `textconv` and external
  diff drivers off.
  - The walk skips two sets of commits: those reachable from the current tip of
    any destination ref the push updates or deletes, which the hook reads from
    its input, if that commit is present locally; and those reachable from the
    destination remote's remote-tracking refs, but only when the URL Git passes
    the hook is that remote's fetch URL, as `git remote get-url` prints it with
    `insteadOf` applied (the two were equal with Git 2.54); a remote that pushes
    elsewhere than it fetches gets the first set only. A commit removed from the
    destination since the last fetch therefore counts as published. The walk
    also skips what a remote-tracking ref of a remote matching `public` holds,
    as at commit time: it is out already, wherever the push goes, and a push to
    a fork that was never fetched does not walk the project's whole history.
    With none of these, the walk goes back to the root. Remote-tracking refs
    fetched before `git remote set-url` stay and count until the next fetch
    (measured: `git-guard-edges`), so fetch after pointing a remote elsewhere.
  - Measured by hand against github.com (Git 2.54), with a private repository
    standing in for a fork: a push through a remote whose fetch and push URLs
    were the same skipped what its remote-tracking refs held. A remote whose
    push URL lacked only the fetch URL's trailing `.git`, and a push to a URL
    given directly, walked those commits, except where the push updated a
    branch whose current tip held them. The project's `main` was skipped as
    published, on the public remote's refs, when pushed through a remote that
    had never fetched, through `origin` in the layout `gh repo fork` makes, and
    through a remote that fetches from the project and pushes elsewhere, each
    push taking under 2 seconds. A branch above it with a commit holding a
    forbidden word stopped in each layout, though that commit was already on
    the destination and in the refs of another remote with the same URL. With
    no public ref, the walk went through all 65 commits of the project's
    history and stopped on a word the built-in manifest forbids, which this
    project's own files and messages mention.
  - **The Python guard on long histories.** A long unpublished history is slow
    to walk. On a clone of git/git's
    `master`, with the hook run directly against a local repository (Git 2.54,
    measured by hand), 3,800 commits above a public ref took 200 seconds with no
    commit-graph. The hook took 29 minutes over 41,289 commits above a public
    ref with a commit-graph and 58 minutes without one, run one after the other
    on the same clone. That guard checked each distinct parent after the first
    of a merge once with `git for-each-ref --contains` against the public refs,
    9,744 times in that range. Of its 11,623 merges, 200 were sampled and the
    check timed alone on the second parent of each: it averaged 4 ms of user
    time with the commit-graph and 182 ms without one, and without one the
    averages rose toward the newer part of the sample. Extrapolated, the checks'
    user time grows by about 29 minutes without the commit-graph, while the
    hook's user time grew by about 30 minutes; with the commit-graph, the checks
    are estimated at under a minute of the hook's 11 minutes of user time. With
    that commit-graph, which Git's automatic maintenance had written once
    commits were made in the clone, the whole history of 83,252 commits, with no
    public ref, took about an hour, and a branch of 6 commits above the public
    ref, 3 of them merges of `master`, took under 2 seconds.
  - The Python guard asks which merge parents are published with at most one
    `git rev-list` after the walk. A parent the walk reached is not published,
    since the walk stops at what is; one it did not reach is held by something
    the walk stops at, which may be a destination ref rather than a public one,
    so only those parents go to `git rev-list`, against the public refs. If it
    fails, each of them is checked on its own with
    `git for-each-ref --contains`, as at commit time, where `MERGE_HEAD` may
    name an annotated tag rather than its commit. Like the walk, `git rev-list`
    trusts commit dates to stop, so in a history whose committer dates run
    backwards it can take a published parent for one that is not, which only
    checks more. Run by hand on the same clone, without the guard, one
    `git rev-list` over all 9,744 parents of the 41,289-commit range took 0.29
    seconds of user time without the commit-graph and named the same parents
    published as the checks one by one, run with the commit-graph. So did a
    made-up chain of 1,949 merges above a public ref, where a destination ref
    held 490 parents that no public ref held. With this check, the hook over the
    same 41,289 commits took 29 minutes both with the commit-graph and without
    one, once each, run one after the other on the same clone on a later day;
    without one, its user time fell from 41 minutes to 11.
  - Timed by hand on the same clone and range with the commit-graph, nearly all
    of the hook's 27 minutes (1,581 of 1,596 seconds) passed in the 136,230 Git
    processes it started, about 3.3 a commit at 11.6 ms each, timed around each
    call, and the time per commit hardly changed along the walk. Diffing each
    commit against its first parent, with `--raw` and then, where that found an
    entry added or changed, `--numstat`, took 16 minutes. Since the tool had
    created `.codex/` in that worktree, the guard also checked the type and size
    of the blobs of the regular files each commit added or changed and read the
    small ones, to find copies of its items, which took 10 minutes together. The
    Python guard does this for each batch of up to 256 commits at once, 1,024
    blobs at a time. Run once more with the batches but before that limit, the
    hook took 17 minutes with 83,013 Git processes, nearly all of it in the
    diffs. Apart from the hook, four commands started 300 times each through
    macOS's `/usr/bin/git`, which looks up the developer tools' Git, took 3.6 to
    4.7 ms longer on average than when started as that Git directly.
  - `--not --remotes` would be wrong: it skips a commit that exists only on
    another remote, such as a private one (measured: `git-hooks`).
  - A walk that reaches a shallow clone's boundary, seen as a commit whose
    parents in the walk differ from those it stores, or that cannot finish, and
    a ref that does not resolve to a commit stop the push. A push that only
    deletes refs passes before anything else is checked.
- **Out of scope.** `git push --no-verify`; text written on GitHub, such as pull
  request bodies, comments and squash-merge messages; Git LFS objects; submodule
  history; and clients that bundle a Git older than 2.54, which ignores
  config-based hooks. No server-side check is assumed, since the public
  repository is often someone else's project.
- Nothing is placed in the public repository.

## CLI

The commands below use the installed name `sidecar`; the Rust build is named
`oss-sidecar`.

```text
sidecar new <checkout> [--name <dir>] [--public <id>] [--template <name>] [--remote]
                                                       create a sidecar from the template and link it
                                                       (--remote creates it private and verifies that before pushing)
sidecar adopt <sidecar> <checkout> [--public <id>] [--template <name>]
                                                       add a manifest to an existing sidecar and link it
sidecar link [<checkout>] [--allow-name]               create or repair the connection (idempotent)
sidecar unlink [--dry-run]                             remove the clone's link and the items the tool owns
sidecar doctor [--global]                              check the manifest, link, ignore rules, ownership records,
                                                       unfinished unlinks, the sidecar's own ignore rules and visibility,
                                                       hook registration, Codex write access, handoff and translations
sidecar hook <agent> <event>                           entrypoint for the hooks
sidecar handoff check|lint
sidecar tr status [<src>...] | record <src> --source-sha <sha> | promote [<src>...] [--dry-run] | prune [--dry-run]
sidecar guard <git-hook> [args...]                     entrypoint for the Git hooks
sidecar where public [<checkout>]|store                print either path, for scripts in the sidecar
sidecar codex [args...]                                check .codex/, then start Codex with --add-dir <sidecar>
sidecar setup <agent>|git [--exe <path>]               print the global hook snippet, or the Git config one
sidecar --version                                      print the version
```

- **Where `new` puts the sidecar.** In the main checkout's parent directory,
  named after the main checkout's directory with `-local` appended, unless
  `--name` gives another name, which must be a single path component. Run from a
  linked worktree whose main checkout's root is unknown, as with a separate Git
  directory, `new` refuses and asks to be run from the main checkout. This is
  only a default: `adopt` takes a sidecar at any path under any name, and the
  tool never infers a link from names. The link is `oss-sidecar.store` and its
  check against `public`.

- **Agents and templates.** `link` connects all three agents; there is no choice
  per agent. `new` takes `--template <name>` from
  `~/.config/oss-sidecar/templates/`, or else the built-in template, which turns
  on handoff with English sections and the guard with the word `handoff/`, and
  no translations. A template is a directory laid out as the sidecar. It needs
  `.sidecar/manifest.toml`, without `version` and `public`, which `new` writes
  before the template's text, and `config.md`, both regular files. `new` copies
  regular files and directories only, and leaves out empty directories, which a
  clone would not have. A byte order mark at the start of the manifest is
  dropped. It refuses a template with a symlink or another kind of file, a
  `.git` anywhere, or `.state`, `translations` or a directory `.gitignore` at
  its root, each in any case; one whose manifest, with `version` and `public`
  added, has an invalid module or an unknown key; and one whose `config.md`
  exceeds the 24,000 bytes Antigravity reads of a rule file (see [Connection per
  agent](#connection-per-agent)). A template that turns translations on should
  say in its `config.md` that a translation is updated in the same turn as its
  source and recorded with `tr record`.

- **`new`** checks everything that would make it or `link` refuse before it
  writes anything: the checkout, `public`, the template, an existing link of the
  clone to another sidecar or another provisional `public`, the clone's
  ownership records, and that nothing exists at the sidecar's path. `public` is
  `--public`, or the one repository the remotes' first fetch URLs name, SSH
  aliases resolved as under [Matching `public`](#matching-public). When they
  name several, it lists them and needs `--public`. With remotes, `--public`
  must match one of them; with none, `--public` is required, and `link`
  records it as the provisional binding.

  `new` makes the directory itself, runs `git init --template=` so that no Git
  template directory adds hooks or excludes, copies the template, writes the
  manifest, appends
  [the same root `.gitignore` rules as `adopt`](#adopting-a-hand-built-sidecar)
  where the root file does not already ignore those paths, and commits
  everything as `chore: initialize sidecar`, with your Git hooks and signing as
  configured. The root rules are shared with other clones, while `info/exclude`
  and `core.excludesFile` are local. It then checks that `HEAD` holds every file
  it wrote as a regular file, that the manifest, `config.md` and `.gitignore`
  there and on disk are what it wrote, and that Git ignores `.state/` and
  `translations/`. When any of this fails, it removes the directory it made, and
  nothing else. With `--remote`, publication comes next, before the link.

  It then links as `link` does, under the clone's lock. If linking fails, the
  sidecar stays, and `sidecar link <checkout>` run from it resumes. `new`,
  `adopt` and `link` run Git without the variables that select another
  repository, such as `GIT_DIR`.

- **Output.** Every command exits 0 when nothing needs attention, 1 when
  something does, and 2 when it could not do its work, for example on a link
  that fails its check; 2 wins when both apply, and every finding is still
  printed. An unexpected error also exits 2, and so does a command whose stdout
  or stderr has lost its reader, as under `| head`. A command interrupted with
  Ctrl-C exits 130 and prints nothing more. It first stops the program it was
  waiting for, which may run in a session of its own that Ctrl-C does not reach,
  and `new` removes a sidecar whose first commit is not checked yet; what a
  command had finished stays. One started with SIGINT ignored goes on.
  `doctor`, `tr status`, `handoff check` and `handoff lint` print one line per
  finding, starting with its state. `--dry-run` prints the actions without
  taking them. `guard` exits 1 to stop the Git command, `hook` always exits 0,
  and `codex` exits 2 when it does not start Codex and otherwise as Codex does.

- **Finding the checkout.** Run from the sidecar without an argument, `link`
  looks in two places: the directory beside the sidecar named after the last
  component of `public` (`foo` for `github.com/example/foo`), and, when `ghq` is
  installed, the repositories in `ghq list -p`, under every root
  `ghq root --all` names, whose path below their root equals `public`. A
  candidate counts only at the root of its working tree, a clone found in both
  places counts once, and each is checked against `public`. With exactly one, it
  links that one. With none or several, it links nothing, prints the command to
  run, for each checkout it found, and exits 2; it does not ask. It then also
  says when `ghq` is missing or fails, so that finding none is not taken for a
  full search. A candidate with no remote is never linked by this search, since
  `public` cannot be checked against it. A checkout in neither place is not
  found; pass its path. Run from a linked checkout, `link` repairs every
  worktree of the clone it can reach. Run from a checkout that is not linked
  yet, or whose sidecar is gone from where the link says, it prints the command
  to run in the sidecar.

- **`setup`** prints JSON to merge into the agent's user configuration: the
  `hooks` object for Claude Code and Codex, and the named `oss-sidecar` entry
  for Antigravity. `setup git` prints the [guard](#guard)'s entries for your
  global Git config instead. Each command runs the prelude and then the
  executable that `--exe` names, or else the `sidecar` on `PATH`, written from
  `"$HOME"` when it is under the home directory, so the snippet suits any user
  name. Applying it is yours (invariant 5).

- **`where`** serves scripts in the sidecar. `where store` prints the sidecar's
  root, from the sidecar or from a linked checkout. `where public` prints the
  current worktree's root in a checkout, and in the sidecar the one checkout
  that the same search as `link` finds; with none or several it fails.
  `where public <checkout>` checks the given checkout against `public` and
  prints its root. The sidecar keeps no list of its clones.

- **Another machine.** Clone both repositories, side by side or with `ghq get`,
  and run `sidecar link` from the sidecar. Git brings the manifest, `config.md`
  and the handoff notes, and `link` rebuilds the connection items and their
  records. Translations, their records and `.state/` are ignored in the sidecar
  and stay on each machine: a new machine starts with no translations,
  `tr status` lists every document, and a lost machine takes its translations
  with it. Hook registration, agent trust and Claude Code's saved permissions
  are per machine as well.

- **`new --remote`** also creates the sidecar's own repository on a GitHub host,
  private, and pushes the first commit to it. Before `new` writes anything, it
  checks that there is a terminal and settles everything publication depends on.
  The host is `GH_HOST` when set, and otherwise `github.com`; the owner is the
  account `gh api --hostname <host> user` reports; the name is the sidecar's
  directory name, which must be one GitHub keeps as it is: 1 to 100 ASCII
  letters, digits, `-`, `_` and `.`, not `.` or `..`, and not ending in `.git`
  or `.wiki` in any case. The protocol is that host's `git_protocol` in `gh`'s
  configuration, `https` when unset; any value but `ssh` or `https` is refused.
  It shows `host/owner/name` on stderr and asks; declining writes nothing.

  Once the first commit is checked, it records that commit and the branch `HEAD`
  names, and creates the repository with
  `gh api --hostname <host> --method POST user/repos`, with `name`,
  `private: true` and `auto_init: false`, and goes on only when the reply has an
  integer `id` and the `full_name` `owner/name`. Just before the push it reads
  `repos/<owner>/<name>` again and goes on only when the response has the same
  integer `id`, `full_name` `owner/name`, `private: true` and `visibility`
  `private`, and its `clone_url` is exactly `https://<host>/<owner>/<name>.git`.
  It pushes the recorded commit to `refs/heads/<branch>` at that URL itself,
  with `--no-verify`, `--no-follow-tags` and `--recurse-submodules=no`. The
  sidecar has no remote until the push is done, so a push that fails leaves
  none.

  A creation that fails with a client error (HTTP 4xx) made nothing; any other
  failure leaves its outcome unknown. The status comes from the first nonblank
  line `gh` writes to its error output: it ends with `(HTTP 422)` after the
  body's message, or is `gh: HTTP 422` alone when the body has neither a message
  nor errors, or is not sent as JSON. When the body's errors are a string, or a
  list and the body has no message, `gh` gives the errors without the status,
  and a body sent as JSON that `gh` cannot read gives `gh`'s own error, so such
  a refusal is reported as unknown (gh 2.106.1, source). Every `gh` call, and
  the push with its credential helper, runs without `GH_DEBUG` and `DEBUG`,
  either of which can make `gh` write its request log before that line (gh
  2.106.1, source and measured).

  The push runs apart from your Git configuration and from what can change where
  it goes or what it runs. Git gets `GIT_CONFIG_GLOBAL=/dev/null` and
  `GIT_CONFIG_NOSYSTEM=1`, and none of the `GIT_CONFIG_*` variables that add
  settings, so it reads only the sidecar's own config; that config must hold
  only the keys `git init` wrote, since a hook of the first commit could have
  added others. It is checked before the creation and again before the push, and
  publication stops at any other key.

  Hooks are off through `core.hooksPath`, redirects are off, credentials come
  from a `credential.https://<host>.helper` that runs `gh auth git-credential`,
  so Git asks it for that host alone, and Git asks you for nothing. For a host
  other than `github.com`, the helper, like the API calls, runs without the
  token variables listed under Visibility, so it gives that host's stored token.
  `GIT_EXEC_PATH`, `GIT_ASKPASS`, `SSH_ASKPASS`, `GIT_TRACE*` and
  `GIT_CURL_VERBOSE` are removed, and a set `GIT_SSL_NO_VERIFY` is refused. What
  you chose for the connection itself stays: proxies and trust roots from the
  environment, and `.netrc`; TLS still checks the host. `gh`'s own
  configuration, such as a host's `api_host`, is trusted as yours. No
  `insteadOf`, conditional include, URL-specific `http.*` setting or transport
  override then applies, and `git push` reaches the URL that was checked.

  After the push it adds `origin`, sets `refs/remotes/origin/<branch>` to the
  commit and makes that the branch's upstream. `origin` is the URL pushed to, or
  when the protocol is `ssh`, the response's `ssh_url` if it is exactly
  `git@<host>:<owner>/<name>.git`; for any other, `origin` keeps HTTPS and a
  note says so. Later pushes go as you configured, and later `doctor` runs check
  that URL as below.

  A refusal before the local build writes nothing, and a failed build removes
  its directory as without `--remote`. After a successful build the local
  sidecar stays and is linked as without `--remote`. A failure in publication
  needs attention and makes `new` exit 1 when linking succeeds; a failed link
  exits 2 as without `--remote`.

  While it works, it writes a line to stderr before it creates the repository,
  once that is created, before it pushes and after it pushed, so that the last
  one tells how far a run came that Ctrl-C ended, which prints no report. The
  report says `not-published` when the first commit did not reach the server as
  far as is known, and why: nothing was created, the repository was created but
  nothing was pushed to it, or whether it was created, or the push reached it,
  is unknown. It says `not-set` when the push succeeded but `origin` or the
  upstream could not be set. A repository on the server is never deleted, since
  that needs a scope `gh` does not ask for by default. Rerunning `new` refuses
  the existing directory, so once it has tried to create the repository, the
  report gives the commands to finish by hand: `git remote add origin`,
  `doctor`, since your own configuration can send the push elsewhere, and
  `git push -u`.

  When a `gh` call exits with an error, the report gives the first nonblank line
  `gh` wrote to its error output, which for an HTTP error holds GitHub's
  message, its status, or both, as above. It adds the last later line that
  starts with `gh: `, such as the one `gh` writes naming a scope the token lacks
  and the `gh auth refresh` command that requests it (gh 2.106.1, source). The
  first line need not say why, so when GitHub refuses the creation with a client
  error, the report puts before it the first message in the `errors` list of the
  response body, such as `name already exists on this account`; `gh` prints that
  body on its standard output. When the push fails, it gives the last three
  nonblank lines Git wrote to its error output. All of these come with URL
  credentials removed. A `gh` call may take 60 seconds, and the push 300 with
  its credential helper. The visibility is as of the read just before the push.

  Measured by hand against github.com with gh 2.106.1 and Git 2.54, over HTTPS:
  a run answered yes created a private repository under the name as given,
  capitals and `.` kept, and the push through `gh auth git-credential` reached
  it; the sidecar's config then held only the `git init` keys, `origin` and the
  upstream, no credential helper, and `doctor` passed. A second run under the
  same name, from another clone, got HTTP 422: it built and linked the local
  sidecar, reported publication as not done with the steps to finish by hand,
  exited 1, and left the existing repository as it was. The report, which did
  not yet add these reasons, gave only the first line `gh` wrote to its error
  output, `gh: Repository creation failed. (HTTP 422)`. The reason,
  `name already exists on this account`, was in the `errors` list of the body
  `gh` printed on its standard output, seen by running the same `gh api` call by
  hand with a name already taken.

- **`doctor`** changes nothing of the tool's, of the checkout or of the sidecar;
  the programs it runs, such as `$SHELL -c true` and `ssh -G`, still do what
  they do, and with `--global` it starts `codex app-server`, which writes
  Codex's own files (see [Weak points](#weak-points)). Like a hook, it lets no
  partial clone fetch missing objects; `link` and `unlink`, which write anyway,
  let Git fetch. It checks the repository that holds the directory it runs in,
  whatever repository `GIT_DIR` and the like name. Where a check gets no answer,
  as when Git cannot read a config or the sidecar is not the root of a
  repository, it says so and goes on with the others. Its advice follows what
  `link` would do. Of a path that Git does not ignore, it says whether `link`
  can add it to `info/exclude`, or names the rule that outranks one there, such
  as a negation in a `.gitignore`. Run in a linked checkout, it checks the link
  and whether Git runs the guard's hooks there. When the link checks out, it
  also checks the sidecar, whether `link` has verified it, without which the
  guard stops every commit, each reachable worktree's connection items against
  the ownership records, the settings file Claude Code reads, and what Codex
  trusts and loads in those worktrees (see
  [Keeping `.codex/` the tool's own](#keeping-codex-the-tools-own)). When a
  record or Git's answer for one of the worktrees cannot be read, it leaves the
  items of all of them, and what Codex loads there, unchecked, as `link` stops
  there. A worktree whose directory is missing is only noted, with
  `git worktree prune`, which drops its record; what the records of worktrees
  out of reach keep, `unlink` tells. A tracked connection path is reported as a
  leak, in every reachable worktree, when a file there or below it, in the index
  or at HEAD, holds the sidecar's path, whatever is in the worktree and in the
  record: a branch can track a file of its own there. As for the guard, a longer
  path that starts with it counts too. Where Git cannot read what a tracked path
  holds, as in a partial clone, only that item is left unchecked. It does not
  look at earlier commits, which the guard checks before a push. Otherwise a
  tracked path is noted, but tracked settings need attention, since nothing else
  gives Claude Code the sidecar. What `link` or a hook moved out of `.codex/` is
  noted until you delete it. From a linked worktree of a clone with a separate
  Git directory, the main checkout's settings cannot be checked, which counts as
  not checked. Run in the sidecar, it checks the sidecar alone: the manifest,
  `config.md`, that `.state/`, and `translations/` where the manifest turns that
  module on, is an ignored and untracked directory, uncommitted changes to
  `config.md` or the manifest, failures in `.state/hook-errors.log`, one per
  line, which you delete once read and which it reads only while `.state/` is
  such a directory, and whether what it pushes to is private, as below. In a
  clone with no link but ownership records, it reports the unfinished `unlink`
  and checks the guard's hooks. Elsewhere it fails, unless `--global` asks only
  for the hook registration: for each agent whose configuration directory
  exists, every event the snippet registers, its executable, and whether the
  handler and its matcher still equal what `setup` prints; Claude Code's
  `disableAllHooks` and Project instructions; a disabled Antigravity entry; for
  Codex the hooks in `hooks.json` and in `config.toml`, what is under
  [Weak points](#weak-points) and, where one is registered, that
  `$SHELL -c true` exits 0 and prints nothing; and, outside a clone the guard
  checks, the guard's hooks in the global and system Git config. Each module
  adds its own checks.

- **Visibility.** `adopt` and `doctor` check that the repositories the sidecar's
  push URLs name are private. The push URLs are what
  `git remote get-url --push --all` prints for each remote, with `insteadOf` and
  `pushInsteadOf` applied; a failure to list the remotes is not taken for having
  none and leaves the whole check unchecked, and a failure to list one remote's
  URLs leaves that remote unchecked. A URL is looked up only in one of these
  forms, with nothing else around its authority and path:
  `https://<host>/<owner>/<name>`,
  `ssh://[<user>@]<host>[:<port>]/<owner>/<name>` or
  `[<user>@]<host>:<owner>/<name>`, each with an optional `.git`, where `owner`
  and `name` are single path components and an HTTPS URL has no port. An SSH
  host is first resolved with `ssh -G`, given the URL's user and port, and must
  resolve to port 22, or to `ssh.github.com` on port 443, GitHub's SSH route
  over the HTTPS port, which counts as `github.com`. The check tells whether the
  repository the URL names is private; a proxy, credential helper or transport
  setting that sends a push elsewhere is not seen.

  Only a repository on `github.com`, or on a host `gh` has stored credentials
  for, is looked up, with `gh api --hostname <host> repos/<owner>/<name>`, so
  that no token goes to another host. Whether `gh` has credentials for a host is
  read with `gh auth token --no-refresh --hostname <host>`, which reads them
  locally, its output discarded; a `gh` without `--no-refresh` is not asked,
  since a refresh would contact the host; for a host other than `github.com`, it
  and the lookup run without `GH_HOST`, `GH_TOKEN`, `GITHUB_TOKEN`,
  `GH_ENTERPRISE_TOKEN` and `GITHUB_ENTERPRISE_TOKEN`, so only that host's
  stored credentials are used. A push URL on any other host or in another form,
  a response that names another repository, as after a rename, and a missing or
  unknown `visibility` are unchecked. `public` and `internal` count as not
  private. Every `gh` call has a time limit, and so does the check as a whole;
  targets left when it runs out are unchecked. A finding of this check never
  shows a URL's credentials or a command line it ran: a push URL in another form
  may hold a secret anywhere, so it is told only by its remote and its place
  among that remote's push URLs. An error from `gh` is shown as its first
  nonblank line and the last later line that starts with `gh: `, such as the one
  that names a scope the token lacks, without what stands in a URL between `://`
  and the last `@` before a slash or a space. `gh` runs without `GH_DEBUG` and
  `DEBUG`, whose log could come first.

  - `adopt` refuses, before it writes anything, when a push target is not
    private. When it cannot check, as when `gh` is missing or fails, it says so
    in a note and goes on.
  - `doctor` checks once the sidecar is known: from the sidecar, and from a
    linked checkout when the link checks out. A push target that is not private
    needs attention, which exits 1. A check left incomplete, a missing or
    failing `gh` and an unchecked push URL included, exits 2, which wins over 1
    as under Output. A sidecar with no push target needs no lookup.

## Adopting a hand-built sidecar

1. `sidecar adopt` adds a manifest with `version` and `public`, found as `new`
   finds it. Only the guard is then on. With `--template <name>`, the manifest
   also takes the template's module tables; nothing else of the template is
   copied. It needs the sidecar's own `config.md`, and refuses when a manifest
   already exists, since `sidecar link` is then the command, while `.state/` or
   `translations/` is tracked in the sidecar, or while something else, such as a
   symlink, is where it needs one of these directories, `.sidecar/` or
   `.gitignore`. Like `new`, it also refuses, before any writes, what would stop
   the link, and the visibility rules under [CLI](#cli) apply then. It appends
   `/.state/`, `/translations/` and `__pycache__/` to the sidecar's root
   `.gitignore` where it does not ignore those paths yet, and checks that Git
   then does. It writes the manifest last, so that after a failure `adopt` can
   run again, and commits nothing: a hand-built sidecar may hold other
   uncommitted work, so it lists the files to commit. Allow rules already in the
   checkout's `settings.local.json` stay there, under Claude Code's own
   management. Existing connection symlinks and settings entries are used but
   not recorded, so `unlink` leaves them; a `GEMINI.md` symlink counts as used
   only when it names the sidecar's `config.md` by the absolute path `link`
   writes, so replace a relative one by hand. State files of a hand-built guard
   are not read. Existing notes need the header and file name under
   [handoff](#handoff), and existing translations go into the branch's set,
   `translations/<name>/`; with no persistent record yet, they need `tr record`
   before `tr status` treats them as matching.
2. Hooks move from the checkout's `settings.local.json` to the global
   dispatcher.
3. `link` creates `.codex/config.toml` and the Claude Code deny entry for
   `.codex/` where `.codex/` is absent. A hand-built `.codex/` that differs from
   the tool's file, even by a comment, is foreign: `link` reports it, and
   `sidecar codex` refuses to start until you remove it after review and run
   `sidecar link`. The tool does not add trust; a checkout that already has it
   also gets the grant on launches that bypass `sidecar codex`.
4. Once the dispatcher's injection reaches Claude Code and Codex in that
   checkout, remove the old `CLAUDE.local.md` and `AGENTS.override.md` by hand.
   Until then, `CLAUDE.local.md` can keep Claude Code from reading the project's
   `AGENTS.md`. The tool does not guess which files a hand-built setup
   generated.
5. Once Codex sessions in linked checkouts get their grant from `sidecar codex`
   or option 3, remove the sidecars from the user-level `writable_roots`,
   keeping any other entries, so new Codex sessions in unlinked repositories are
   no longer granted any sidecar. Codex sessions started before the change keep
   their grant when resumed.

## Implementation

- **Language**: the shipped version is Python 3.14 or later, with the
  standard library only, to keep hook startup light; this also avoids the
  startup cost of `uv run`. Installed with `uv tool install` as
  `~/.local/bin/sidecar`. The hooks' prelude is shell, so in Claude Code and
  Codex an unlinked repository never starts the tool.
- **The Rust version** is replacing the Python one (see
  [CONTRIBUTING.md](../CONTRIBUTING.md#setup)). What matters in it is its own
  ease of use and the simplicity of its design and implementation. Full
  compatibility with the Python version and extreme inputs are not goals, and
  its tests and reviews follow the same priority. It keeps the decisions that
  fail safe; what agents, scripts and you can observe, such as outputs, what
  messages tell you and exit codes; and the files both versions read and write,
  such as `owned.json`, session state, hook logs and translation records, so
  that either version can follow the other during the switch. Where the two
  differ, this document describes the Rust version.
- **Differences in the shipped version.** The Python `link` also lets the
  sidecar's name pass by itself when the files tracked at `HEAD` hold it, asks
  for the checkout when the search does not settle it and there is a terminal,
  copies what it moves aside when `.state/` is on another file system, puts the
  new path into the common record before it writes the items, keeps recorded
  what it could not write, does not follow a checkout that moved, and runs Git
  with the variables that select another repository. Neither the Python `link`
  nor its guard knows the sidecars linked before. The Python `unlink` keeps the
  block's markers while lines of others are left in it, forgets the
  `info/exclude` entry while the markers stay, and names the exclude file where
  the checkout was when it was linked. The Python repair in hooks leaves a
  `config.toml` that is not a file for `link`, where the Rust one moves it aside
  like a changed file. The Python guard skips the contents of a file with a NUL
  byte among its first 8000 bytes, and reads again as text a file the diff takes
  for binary only through attributes or `core.bigFileThreshold`. It finds a
  remote's remote-tracking refs through its fetch refspecs, under
  `refs/remotes/` only. It also stops a staged entry that matches an item in the
  worktree's ownership record by mode and content, checks comment lines of a
  commit message for the sidecar's path, takes no line for a comment under
  `auto`, and decodes a message in `i18n.commitEncoding` when that names a text
  encoding. The Python `tr status` lists candidates for `tr promote` while
  another set's record cannot be read, the Python `tr record` takes the worktree
  from the directory it runs in, and an unexpected error in the Python version
  prints a traceback. The Python `tr promote` moves a translation aside into a
  directory named after the time and random digits rather than the first free
  number, checks the branch before it copies rather than just before it saves
  the record, and says where former translations are kept only when the record
  could not be saved. The Python `tr prune` moves a translation aside and checks
  both copies again before it deletes it, and reports an unreadable copy
  elsewhere as unchecked. The Python `new` and `adopt` ask which repository is
  public when the remotes name several and there is a terminal, and pass over a
  remote whose ID the manifest cannot hold. The Python `new` also takes an
  existing link to the same real path for no other link. It refuses a template
  manifest that starts with a byte order mark, copies a template's empty
  directories, takes those names in a template in another case, such as `.GIT`,
  for ordinary ones, and asks Git about each private directory alone when asking
  about them together fails. The Python `adopt` stops when a `.gitignore`
  appears while it runs, where the Rust one adds the rules to it. The Python
  visibility check shows a push URL that it does not read, from which it removes
  credentials only up to the first `@`, and up to two later lines of `gh`. The
  Python `new --remote` adds `origin` before the push, so a failed push leaves
  it, and then changes it to the SSH URL; an unexpected SSH URL needs attention
  there. It prints no line while it works, shows up to three of GitHub's reasons
  and two later lines of `gh`, limits the time of local Git commands too,
  reports what it could not set after the push as `not-published`, and gives
  longer steps to finish by hand, which push the recorded commit. The Python
  `doctor` and `tr prune` follow fetch refspecs back to the remote's branches,
  `refs/remotes/` or not, and apply those that leave some out. The Python hooks
  wait until the agent's timeout for a write of their output that does not
  finish, tell a sidecar path that is not valid UTF-8 with a notice and give
  Codex the pointer for a checkout path that is not, write such a path in a
  notice with escapes where the Rust hooks write U+FFFD, take a branch that Git
  could not name for a detached HEAD, and log a failure with the name of its
  exception. They also check the translations of a worktree with a Markdown file
  whose name is not valid UTF-8, where the Rust hooks tell that they could not
  be checked and, while such a file is changed, keep no record of the turn's
  start for Stop. The Python `codex` reads arguments by the tables of codex-cli
  0.173.0, takes `-i<file>` for the start of more values, and puts `--add-dir`
  after `exec`. It warns once for each other version of Codex, remembering the
  last one in the sidecar's `.state/`, and every time when it cannot read the
  version or remember it. It passes over a `.codex` symlink that leads to no
  directory, tells of a tracked `config.toml` also when it is what the tool
  would write, does not start a `codex` script without a `#!` line, and leaves
  SIGPIPE and SIGCHLD to Codex as it has them. The Python `doctor --global` asks
  Codex for its hooks only with `--codex-live`, in a new temporary directory,
  and otherwise looks for a trust record of each. It reads `features.hooks` from
  `codex features list`, or else from `config.toml`, notes when it cannot tell,
  and then still checks each hook. It shows only the warnings of Codex that name
  the hook's file, says nothing of Codex's version, takes a hook of Claude Code
  outside a matcher group for a registered one and a settings file that is a
  broken symlink for a missing one, and runs `$SHELL -c true` without a hook of
  Codex too. In a checkout, the Python `doctor` checks the repository and the
  hooks that `GIT_DIR` and the like name. It counts a script in the hook
  directory that runs the guard, notes a disabled entry beside one that runs,
  and tells of an entry with the snippet's name that does not run the guard as
  outdated rather than unregistered. It names the worktrees with records that an
  unfinished `unlink` left, and notes an `oss-sidecar.allowName` that names
  another directory. Of a sidecar whose manifest does not read, it checks only
  what it pushes to, it takes one that is no repository for one that does not
  ignore its directories, and it takes a checkout whose Git config does not read
  for one that is not linked. It notes connection files that only `info/exclude`
  hides, takes any tracked path that its record lists for a leak but no path
  that only starts with the sidecar's, and says that `link` adds a rule to
  `info/exclude` also where a later one there outranks it. Of a link that `link`
  has not verified, it does not say that the guard stops commits. It tells an
  item or entry that is gone from one never made, reports each record that a
  worktree out of reach keeps or that cannot be read there, checks the guard's
  hooks in every worktree with a config of its own, and notes an
  `oss-sidecar.public` that a remote has replaced. When a record cannot be read,
  it checks nothing of the sidecar but what that pushes to. It counts a document
  whose translations changed in two sets twice, and lists a note that a branch's
  name opens under another spelling, too. Like its `link`, it tells for each
  worktree apart whether Codex trusts it, and also whether the grant in its
  `.codex/config.toml` is in effect, without regard to `default_permissions`,
  and names the user-level writable roots that the file takes the place of. A
  `.codex/` of the branch's in a trusted checkout needs attention there. It
  walks the directories itself for those below the root, so it also lists an
  empty one, stops where Codex would take another project root, and reports a
  directory it may not read as unchecked. The Python version takes Git 2.45 or
  later. Before 2.54 its `setup git` prints hook scripts for your global
  `core.hooksPath` instead, and how to run a hook already there from them; a
  repository's own `core.hooksPath` replaces them, which its `doctor` reports.
- **Python layout**, under `src/oss_sidecar/`:
  - `manifest.py` and `public.py`: the manifest, and matching `public` against
    remotes
  - `link.py`, `unlink.py` and `connection.py`: git config, connection files,
    ignore checks
  - `ownership.py`: ownership records and the clone-wide lock
  - `items.py`: what a worktree's `GEMINI.md` and `.codex/` are, and whether
    they are the tool's, for both `link` and `doctor`
  - `codex_access.py`: what Codex trusts and grants in a checkout, read from the
    user's Codex configuration, for `link`, `doctor` and the hooks
  - `codex_launch.py`: `sidecar codex`, its reading of Codex's arguments and its
    check of `.codex/`
  - `codex_live.py`: asks `codex app-server` which hooks Codex runs, for
    `doctor --global --codex-live`
  - `repair.py`: worktree self-repair and the restore of `.codex/` in hooks
  - `item_writes.py`: writes and ownership records for connection items, shared
    by `link` and the repair hooks
  - `locate.py` and `where.py`: finding the checkout from the sidecar, for
    `link` and `where`
  - `create.py` and `template.py`: `new` and `adopt`, and the templates they
    read
  - `github.py`: GitHub repository identity and shared `gh` calls
  - `remote.py`: publication for `new --remote`
  - `visibility.py`: the visibility check, for `adopt` and `doctor`
  - `prelude.py`: the shell preludes of registered hook commands
  - `entry.py`: the executable, which routes `sidecar hook` before importing the
    rest, since Antigravity starts it for every model call
  - `hook.py`, `deadline.py` and `session_start.py`: the dispatcher, the
    per-call deadline, and the SessionStart injection
  - `hook_workspace.py`: finding the linked worktree for a hook call and
    checking its link
  - `state_paths.py`, `session.py` and `events.py`: the sidecar's `.state/`, the
    state file per session, and PostToolUse, Stop and the next turn's context
  - `translation_hooks.py`: the translations module in hooks, the record kept
    after a write, the changed Markdown files a turn began with, Stop's
    continuation and its notices
  - `doctor.py`: the checks behind `sidecar doctor`
  - `markdown.py`: what the tool reads of Markdown, for `handoff lint` and
    translations
  - `agents/{claude,codex,antigravity}.py`: payload translation, whether the
    pointer or the content of `config.md` and a grant sentence are injected,
    output, the `setup` snippet
  - `modules/{handoff,translations,guard}.py`
- **Git**: 2.54 or later, the first to run hooks named in its config, as the
  guard's are (see [guard](#guard)); an older one passes over them without a
  word. The tool's commands, `setup git` included, refuse an older Git, except
  `setup` for an agent, which runs no Git, and `guard`, which checks what it is
  given all the same. Agent hooks do not look at the version either. Of what
  else the tool uses, `core.commentString` needs 2.45, and an older Git may not
  know `GIT_NO_LAZY_FETCH`, without which a partial clone fetches the objects a
  hook or `doctor` reads (seen with Git 2.36.6).
- **GitHub CLI**: optional. `new --remote` needs `gh`, logged in to the host;
  without it the visibility check is unchecked.
- **Templates**: the tool ships a minimal one, and reads personal ones from
  `~/.config/oss-sidecar/templates/`. The tool does not choose any language:
  which language the sidecar or the handoff's sections use is the template's
  choice.
- **Not supported**: a bare repository with worktrees, which has no main
  checkout root for `settings.local.json`.
- **Tests**:
  - unit tests with fixtures shaped like the payloads the probes captured,
    filled with synthetic values. Raw captures hold absolute paths and prompts,
    so they are never committed
  - an integration test that runs new, link and guard in throwaway repositories.
    How to run the tests and the checks is in
    [CONTRIBUTING.md](../CONTRIBUTING.md)
  - `probes/run.py` stays as the check that new sessions really load what the
    tool sets up. When an agent's version changes, `probes/compare.py status`
    lists the scenarios to run again; see
    [Running the probes](#running-the-probes).
  - `probes/codex_args.py` lists what an installed Codex's `--help` shows and
    the argument tables of the Rust `sidecar codex`, `src/codex/codex-args.json`,
    lack or read with another number of values. Run it when Codex is updated,
    then update the file, its version included, from the help and the source.

## Not measured yet

- **Antigravity global hooks**: whether `~/.gemini/config/hooks.json` works in
  the CLI's interactive mode, the IDE and Antigravity 2.0. In print mode it
  does: with 1.5.27, the handoff line, which SessionStart injects or, failing
  that, the turn's first PreInvocation, reached the model in one run, and
  1.5.25 ran the hooks of that file, read through a stand-in home directory,
  in the runs under [translations](#translations) (measured by hand).
- **Antigravity IDE and 2.0**: whether they write outside the workspace.
- **Codex**:
  - what the desktop app's session with no turns, which also runs SessionStart,
    is for, and whether a later app version can run a second thread in a
    worktree it created
  - launches from session managers other than Herdr 0.9.5
  - the same paths with the hook registered in `~/.codex/hooks.json` instead of
    per run, other than the first turn, `clear`, a manual compaction, the TUI's
    `codex resume` and, in the desktop app, a thread continued after a restart
    (through `codex app-server`, `codex-config-app-*`, twice in the TUI, and in
    ten threads started from Herdr 0.9.5 over three runs; the TUI's
    `codex resume` in six threads restored by Herdr 0.9.5 over two runs; in the
    desktop app, the first turn in three runs, a thread continued after a
    restart in two and a manual compaction in one) and the first turn and
    `resume` with `config.md` past the limit (`codex-config-hook-path`)
  - whether a rule in the injected `config.md` that conflicts with the user's
    request is followed
- **Claude Code**:
  - how auto mode treats an edit to `.codex/`
  - whether an open session stops writing the sidecar once `unlink` removes its
    entry from `settings.local.json`
  - whether the model reads `config.md` again after compaction or resume, and
    follows the injected path when the first request is a question rather than
    an edit
  - hooks in a worktree session started from the desktop app, where the docs say
    hooks run in the main checkout and `cwd` names the worktree
  - which notices reach a subagent, and whether the main agent learns of them
- **Concurrent writes**: a save by Claude Code to `settings.local.json` while
  `link` writes it.
- **Antigravity with a tracked `GEMINI.md`**: whether an interactive session
  asks before reading `config.md` outside the workspace, where print mode in
  accept-edits with no rule allowing it denied the read.
- **Antigravity notices**: a Stop notice held for the next `PreInvocation`, and
  whether SessionStart's injection survives when a long conversation is
  summarized.
- **`new --remote` on GitHub Enterprise Server or with `git_protocol` `ssh`**:
  covered only by tests with a fake `gh` and a fake HTTPS transport.
- **`pre-push` on long histories**: how the current hook does over the whole
  history with no public ref, and with a destination ref holding a long history
  that no public ref does.
- **Hook latency**: the dispatcher's time in an unlinked repository, a linked
  one and a large checkout, where a turn's start and Stop each run `git status`,
  which will replace the starting budgets.
- **Turn starts within a turn**: whether Codex's steer or a message typed while
  a Claude Code turn runs sends UserPromptSubmit, and with which id.

## Running the probes

```sh
python3 probes/run.py --list
python3 probes/run.py --out <dir> <scenario>...
python3 probes/compare.py status --baseline <file> [--all]
python3 probes/compare.py check --baseline <file> <dir>...
```

- The probes register hooks for one session only: `--settings` for Claude Code,
  `-c hooks.<Event>=...` with `--dangerously-bypass-hook-trust` for Codex, and a
  throwaway workspace's `.agents/hooks.json` for Antigravity.
- `probes/conditions.toml` gives the model and reasoning effort each scenario
  of an agent runs with. A class holds each agent's values for the scenarios
  judged the same way: by the hook log and the files on disk, by whether a
  canary reached the model, or by whether the model followed a rule injected
  into it. A scenario's entry names its class and may set a value of its own,
  with the reason. `run.py` passes the values to every session the scenario
  starts: to Claude Code as `--model` and `--effort`, to Antigravity as
  `--model`, whose name carries the effort, to Codex as `-c model=...` and
  `-c model_reasoning_effort=...`, and to `codex app-server` in `thread/start`
  and `turn/start`. A value that neither the class nor the entry gives is not
  passed, and the agent runs with its own default, as Antigravity does.
- Codex scenarios start Codex with `-c memories.use_memories=false` and
  `-c memories.generate_memories=false`. With the first, a session's
  developer message no longer carries the summary of the memories Codex made
  from earlier sessions (codex-cli 0.174.0, measured); the second, by its name,
  keeps Codex from making memories from the session (not measured). With
  memories on, a rule that Codex had learned from earlier probes' sessions kept
  a Codex session driven by hand in the TUI from writing a translation
  (codex-cli 0.174.0). `compare.py check` does not tell runs from before this
  change, which had memories on, from later ones. Even so, during one of three
  runs of `codex-fork-history`, codex-cli 0.175.0 started a session of its own
  with `~/.codex/memories` as its working directory, and the probe's `-c`
  hooks ran for it too, as they had in five earlier runs of other scenarios
  with memories on (codex-cli 0.173.0 and 0.174.0). The Codex scenarios that
  answer from a plan now answer and log in `hooks.jsonl` only the calls from
  their own checkout, and keep the others in `other-hooks.jsonl`.
- The probes' own Git commands, which set up the throwaway repositories and
  worktrees, run without the `GIT_` variables and with no global or system
  config, so the user's hooks, identity and default branch do not reach the
  setup. The agents still start with the user's environment.
- `codex-trust-order` calls no model. It starts Codex with no `CODEX_` variable
  but `CODEX_HOME`, which names a throwaway directory, so the sessions it starts
  use nothing in `~/.codex`.
- `codex-project-trust` adds a trusted project to `~/.codex/config.toml`.
  `codex-resume-grant-removed`, `codex-trusted-layer-reach` and
  `codex-branch-replaces-config` need a checkout Codex already trusts, passed in
  `OSS_SIDECAR_TRUSTED_CHECKOUT`, and leave linked worktrees and branches in
  that checkout. `agy-write-untrusted` and `agy-write-untrusted-add-dir` make a
  directory in the system temp directory, copy it into the run as
  `untrusted-store/` and remove it; `run.py` warns if either step fails. Codex
  scenarios also run the hooks in your `~/.codex/hooks.json`. The sessions the
  probes start also stay in each agent's session history.
- `run.py` exits 0 when the scenarios ran and it wrote `conditions.json` for
  each scenario of an agent, not when they matched the expected result. Read
  each scenario's `summary.json` or `steps.json` to judge it. `conditions.json`
  holds what the scenario asked for (the model, the reasoning effort, and
  Antigravity's mode and `--add-dir`) and the model and effort its sessions show
  they ran with. `run.py` reads those from Claude Code's output and hook
  payloads, from Antigravity's hook payloads and transcripts, and from the Codex
  rollouts. The transcripts and rollouts lie outside the record, so it reads
  them right after the scenario, and warns when one its output names is not
  there. Claude Code put its effort in the payloads of `PostToolUse` and `Stop`
  (2.1.332 to 2.1.340, and `Stop` also in 2.1.345), and not in those of
  `SessionStart` (2.1.332 to 2.1.340), `UserPromptSubmit` or `SessionEnd`
  (2.1.332) (measured).
- `compare.py` compares runs with earlier records that a baseline file lists.
  Keep the file with the records, outside the checkout; the baseline changes
  only when the maintainer adds runs to it.
- `compare.py status` runs no scenario. It runs each agent's `--version` from
  `PATH` and lists, per agent, the scenarios with no baseline run of that
  version under the model and effort that `probes/conditions.toml` gives them;
  for `codex-trust-order`, which calls no model, a run of that version is
  enough. When `--version` gives no version,
  it lists every scenario of that agent and exits 1. It leaves out the four
  scenarios above that change state outside their repositories, and the `git-*`
  scenarios. It also leaves out, unless given `--all`, the scenarios that
  `ON_DEMAND` in `compare.py` lists with a reason: controls and variants of
  other scenarios, setups and wordings the tool does not use, and Claude Code's
  own choice of instruction files. Run those when the reason given applies.
- `compare.py check` takes from each record the values its scenario is judged
  on, including the hook payload values and ids the tool relies on. It compares
  a run only with baseline runs under the same model, reasoning effort,
  Antigravity mode and `--add-dir`, and for `claude-agents-md-*` the same choice
  of a repository under the home directory or not, of the newest agent version
  among them. Each condition is taken as the sessions show it ran, or else as
  the scenario asked for it; Antigravity, which is passed no model, is compared
  under the model its sessions show. A model or effort the sessions show but the
  scenario did not ask for, such as Claude Code's effort when no `--effort` was
  passed, is not a condition: it shows only when a hook ran, so it would come
  and go with the result. `codex-trust-order` has none of these conditions, and
  the baseline file's corrections are not read for it. A run whose conditions it
  cannot read, or whose agent version changed during it, is compared with none.
  A run whose sessions ran with another model or effort than it asked for, or
  with more than one, is reported as not as asked and fails the check.
- In `check`'s report, a value that differs from one every baseline run has and
  agrees on marks the scenario changed: run it three more times before trusting
  the change. A value on which baseline runs disagree marks it varies, since one
  run cannot settle it. A value missing from a record is unknown, not false. A
  match is not verification: the claims still rest on reading the results.
- Most Claude Code scenarios pass `--setting-sources project,local` to leave
  your settings out. That also leaves out `~/.claude/CLAUDE.md` as user memory,
  and a repository under the home directory then probably has it as a
  `.claude/CLAUDE.md` above it, as an ancestor's `.claude/CLAUDE.md` stopped
  `AGENTS.md` in `claude-agents-md-ancestor-dot-claude`: there, a lone
  `AGENTS.md` was not read (measured: `claude-agents-md-alone`, against
  `claude-agents-md-user-settings`).
- Keep `--out` outside Claude Code's session scratchpad. Claude Code does not
  read a `CLAUDE.local.md` inside it, or one that points into it, and says so
  only in the `--debug-file` output.
- Keep `--out` out of `/tmp` for Codex scenarios. Codex's `workspace-write`
  sandbox let a session write there, so a write outside the workspace that
  should fail succeeded: with codex-cli 0.174.0, the control of
  `codex-resume-add-dir` wrote its file under `/private/tmp` without `--add-dir`
  (measured). `run.py` warns when `--out` is under `/tmp` or the system temp
  directory.
- To check that an injection reached the model, ask the model to follow an
  instruction in it rather than to repeat it, and look for the text in the
  transcript: asked to repeat a developer message, gpt-6.2-sol answered that
  there was none in most runs (`codex-disclosure`).
- The injected text affects whether Codex follows `config.md`: its wording, and
  whether it carries the file's content or only its path. So do the kind of rule
  and the request. Change the text under [Injected context](#injected-context)
  only together with the `*-pointer-read-*` and `codex-config-route-*`
  scenarios.
- Codex truncates tool output before the model sees it. To force an automatic
  compaction, pad the prompt rather than print a long command output.
- Antigravity updates itself at launch. `run.py` records the versions before and
  after each scenario; check them.
- `agy --dangerously-skip-permissions` was blocked by Claude Code's auto mode
  when the probes ran from Claude Code. `--mode accept-edits` is enough to write
  inside a throwaway workspace.
