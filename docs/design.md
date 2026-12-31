# oss-sidecar design

- Status: implemented. Commands and file formats may still change.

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

The sessions and pushes measured with the tool itself ran the Python version,
whose command was `sidecar` (see [Implementation](#implementation)), except
where the claim names the Rust one.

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
   writes no tracked file there, except that it formats what an agent wrote with
   a script you approved (see [Project hooks](#project-hooks)), and the only
   sidecar-related entries allowed in the public `.gitignore` are the local file
   names that the agents themselves define. Traces left by hand or by an agent
   are for the [guard](#guard) to catch, as a check against accidents, not a
   guarantee.
2. **Dependency runs one way, from the sidecar to the public repository.** The
   sidecar's manifest names the public repository by its remote. It tracks no
   machine-specific path.
3. **The tool changes only the connection items it created.** Before creating,
   replacing or moving one, it checks in that worktree that the path is ignored
   and untracked, and before removing one, that it is untracked. Content someone
   placed inside a directory the tool created is moved aside, never deleted.
   Anything else at a connection path is left alone (see
   [Ownership](#ownership)).
4. **Unlinked repositories are left alone.** There an agent hook reads only
   enough to find no link, and a Git hook exits 0 without starting the tool. In
   a linked repository, an agent hook that fails or runs out of time lets the
   agent go on, and holds it no longer than its deadline (see [Deadlines and
   failures](#deadlines-and-failures)). Scripts of your own run only in a clone
   where you approved them (see [Project hooks](#project-hooks)). The
   [guard](#guard) has no deadline, and stops a Git command that it cannot
   check.
5. **The tool never edits global agent configuration.** It prints the snippets
   to add, and you apply them, for example through your dotfiles manager.
6. **Nothing automatic widens a permission.** Every agent can write the sidecar,
   so hooks and self-repair never turn its content into a permission. They write
   only what the link itself implies. A script in the sidecar runs from a hook
   only as you last approved it, at a terminal, and a change to it waits for the
   next approval.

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
 once per machine: a global hook in each agent → oss-sidecar hook <agent> <event>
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
| Listing sidecars in Codex's user-level `writable_roots` lets every Codex session, in any repository, write each listed sidecar, and every new sidecar needs a global edit | No global edit per sidecar. `oss-sidecar codex` grants a new Codex session the checkout's sidecar with `--add-dir`, and in a trusted checkout the generated `.codex/config.toml` does the same for launches that bypass it. Resumed Codex sessions and Antigravity are not confined this way; see [Codex write access](#codex-write-access) |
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
  limit, and the built-in template sets none. `[translations]` takes `lang`, the
  language of the translations as a non-empty, one-line string, and a non-empty
  `suffix`, inserted before `.md`, with no path separator or control character.
  The guard runs in every linked clone; `[guard] forbid` only adds words, each a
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
  module and repairs nothing, `link` and `oss-sidecar codex` refuse, and
  `doctor` says to upgrade.
- **Invalid content.** Hooks ignore unknown keys, and `doctor` names them; in a
  newer version, it asks for an upgrade instead. An invalid value turns its
  module off in hooks and makes `link` fail. An invalid `[guard]`, or a link the
  guard cannot verify, stops the Git command with the reason; a manifest that it
  cannot open does not (see [guard](#guard)).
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
  used. A remote counts only with a URL in the config: `git remote` also lists
  an `origin` that has no more than another key, such as a `remote.origin.prune`
  in your own config (seen with Git 2.54). HTTPS, `ssh://`, scp-like
  `user@host:path` and `git://` URLs are read; the user, a default port, one
  trailing `/` and then one trailing `.git` are dropped. A non-default port,
  `file://`, a local path and remote helpers never match. Host case is ignored
  everywhere, path case only on `github.com`. For an SSH URL whose host matches
  nothing, the host that `ssh -G` reports for it is compared as well, so a host
  alias from your SSH configuration matches. It has to resolve to port 22, or to
  `ssh.github.com` on port 443, GitHub's SSH route over the HTTPS port, which
  counts as `github.com`.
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
  the link fails its check: hooks tell you so in Claude Code and Codex, and the
  guard stops Git commands in that clone with the reason.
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
  and repair nothing, and tell you in one line to run `oss-sidecar doctor`,
  which says why. Antigravity has no channel for that line, so there only
  `doctor` tells you. Hooks repair only toward the sidecar the ownership record
  names, the one the last explicit `link` verified; a link that names another
  directory is reported, and only an explicit `link` follows it.

### Connection per agent

| | Instructions | Write access to the sidecar |
| --- | --- | --- |
| Claude Code | Nothing in the checkout. The global hook injects the paths of `config.md` and the current branch's handoff at SessionStart. Told the path in the wording under [Injected context](#injected-context), the model read `config.md` before its first write and followed a rule written only there, in each of three runs (measured: `claude-pointer-read-strong`; a milder wording also worked: `claude-pointer-read-inject`). It also followed a rule on how each reply ends, in the final reply of the first turn after a request to write a file, in each of three runs (measured: `claude-pointer-read-reply-strong`). A `CLAUDE.local.md` would stop Claude Code from reading the project's `AGENTS.md` under the default Project instructions setting, `claude-md-or-agents-md` (docs; measured: `claude-agents-md-local-user-settings`) | `permissions.additionalDirectories` in `.claude/settings.local.json`. Edits there still follow the permission mode (docs) |
| Codex | Nothing in the checkout. At SessionStart the global hook injects the branch's handoff path and `config.md` wrapped as Codex wraps `AGENTS.md`. It gives the file's path when the content cannot go inline (see [Injected context](#injected-context)). See [What was measured](#what-was-measured-codex-cli-01720-unless-noted) for the comparison of injection methods | `--add-dir` through `oss-sidecar codex`, and the checkout's `.codex/config.toml` for launches that bypass it when the checkout is trusted. See [Codex write access](#codex-write-access) |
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
  fails with `operation not permitted`, say so and suggest a new session with
  `oss-sidecar codex`." The hook cannot tell whether the session has the grant
  (see [Operation](#operation)).
- **Notices for you**, such as uncommitted changes to `config.md`, go through
  the agent's notice channel, not this text (see
  [Event mapping](#event-mapping)). Antigravity has none at SessionStart, so
  there they are left out, and `doctor` reports the same findings.

### Ignore checks

- Just before it creates, replaces or moves a connection item, the tool checks
  that worktree: the path is in neither the index nor `HEAD`, and
  `git check-ignore -q` exits 0. Before it removes one, only the first counts:
  an item that Git no longer ignores is the likeliest to be committed. The exit
  status of `git check-ignore -v` is not used: it is 0 also when a negation
  pattern matched (measured: `git-ignore`). A directory is checked with a
  trailing slash: under `/.codex/`, `git check-ignore -q .codex` exits 1 while
  the directory does not exist, and `.codex/` exits 0 (measured:
  `git-guard-edges`). For `.codex/`, the question whether the project has it is
  asked of the whole directory, but whether Git ignores it only of its
  `config.toml`, the one file that the tool writes there: under `/.codex/*` with
  `!/.codex/config.toml`, Git ignores the directory and shows the file.
- A check made once at `link` time does not hold. A `.gitignore` negation
  overrides `info/exclude` (measured: `git-ignore`), branches can carry
  different rules, and a branch switch replaces an ignored file with a tracked
  one silently (measured: `codex-branch-replaces-config`).
- Names the public `.gitignore` does not cover go into `.git/info/exclude`, as
  patterns anchored at the worktree root (`/GEMINI.md`), inside a block the tool
  marks. Worktrees share that file, and it hid a `.codex/config.toml` copied
  into a linked worktree (measured: `codex-project-trust`). Git overwrites a
  file that it ignores without asking: a pull that brought a `GEMINI.md`
  replaced a draft hidden so (seen with Git 2.54). So a pattern names no more
  than what the tool writes, for `.codex/` its `config.toml` alone. Earlier
  versions hid the whole directory, and with it a draft beside files of the
  project's there, which a pull then replaced; now Git shows the draft, and
  refuses the pull (seen with Git 2.54).
- A pattern would still hide a `GEMINI.md` or `.codex/config.toml` of yours that
  is not tracked yet. While Git shows someone else's at one of these two paths,
  in any worktree that `link` can reach, `link` therefore adds no pattern for
  that path, also where the project tracks other files in that `.codex/`. It
  makes the item only where the worktree's or your own rules ignore it; `link`
  and `doctor` say why. Once the other one is gone, or committed, `link` makes
  the item. Two things are hidden all the same: one made by hand that leads to
  the sidecar, as Git must not get that either, which also keeps the pattern at
  `unlink` (beside files of the project's in `.codex/`, `link` adds none for it,
  so it is hidden only once another worktree needs the pattern, and told of
  either way); and `.claude/settings.local.json` with your own entries in it,
  since it is for this machine alone. A pattern stays once it is there. So what
  you put in place of the tool's item later is hidden, as `link` and `doctor`
  say except beside files of the project's in `.codex/`, and so is yours in one
  worktree when the rules of another stopped ignoring the tool's item first.
- Where Git shows a `GEMINI.md` or `.codex/config.toml` that the tool made, and
  `link` cannot hide it, `link` takes it away, since `git add` would take it.
  That is so after a rule that ignored it went, if the pattern would hide yours,
  and after one like `!/.codex/config.toml` came, which outranks the pattern;
  with such a rule there from the start, `link` makes none. `oss-sidecar codex`
  gives Codex the sidecar without it. Until that `link`, and after one that
  moved a `.codex/.gitignore` of yours that alone ignored the file, only the
  [guard](#guard) keeps the tool's item out of a commit. The guard is also what
  stops a copy of the file, such as a `.codex/config.toml.bak` of an editor's,
  which no pattern hides.
- Tools that honor `.gitignore` may not read `info/exclude`; markdownlint was
  seen to lint such files. That is how `link` hides the connection files, so
  `doctor` says nothing of it; such a tool needs a rule of its own. `npm pack`
  is one: with no `files` in `package.json`, it packed `.codex/config.toml` and
  `.claude/settings.local.json`, which hold the sidecar's path, and left out
  both when `files` did not name them, or when `.npmignore` listed them. But
  beside an `.npmignore`, npm does not read `.gitignore`: a new one with only
  those two paths let in a `.env` that `.gitignore` had kept out, while adding
  them to `.gitignore` did not (measured by hand, npm 11.21.3). A symlink such
  as `GEMINI.md` was not packed.
- For a new project, put `.claude/settings.local.json`, a local name Claude Code
  itself defines, in the public `.gitignore`. Projects often track `GEMINI.md`
  and `.codex/config.toml` for shared use, so those go into `info/exclude`
  instead.
- `git stash --all` and `git clean -fdX` remove ignored connection files as
  well, `settings.local.json` among them. The next session start reports the
  items the tool had made there, and `oss-sidecar link` makes them again with
  the Claude Code entries, since hooks never write `settings.local.json` and
  make again only what the record does not list. `stash pop` puts the symlinks
  back (measured: `git-ignore`). The stash keeps them as Git objects, symlink
  targets included, so popping it after `unlink` brings back items the tool no
  longer records, which new sessions then read. `unlink` lists the stash entries
  that add a connection path to the commit they were made at; one that changes
  the project's own file is none of them.

### Ownership

- **Record.** Each worktree keeps `oss-sidecar/owned.json` in its Git directory
  (`git rev-parse --git-dir`) of what the tool made there: where its `GEMINI.md`
  points, the SHA-256 of the `config.toml` in its `.codex/`, with that
  directory's inode and, where the file system reports one, birth time, and its
  entries in the `settings.local.json` of the worktree; and whether an `unlink`
  that is not over left something else there that leads to the sidecar, or may.
  The birth time tells a `.codex/` deleted and made again in its place, which
  can get the same inode, as on Linux. The device's number is left out, since it
  can change when a volume is mounted again. The sidecar's real path that `link`
  verified, and those of the sidecars linked before it, go in the same file
  under the common Git directory; in the main worktree the two are one file. The
  common record also lists the patterns that the tool put in its block in
  `info/exclude`, as long as the block's markers are there. A command that finds
  a record it cannot read as one, or that an earlier version wrote, stops, and
  says how to start over: with that file moved away, `link` runs again and takes
  what it listed for someone else's, so what the tool made in that worktree
  before is yours to remove, the entries in `settings.local.json` included.
  Before `link` or `unlink` changes the link, it lists the sidecar that the link
  named in the common record, unless that has it or it is no absolute path below
  the root, so that the guard still knows its path where the record was lost.
  But nothing then says all that the block in `info/exclude` hides, such as an
  item that could not follow a sidecar that moved. So `unlink` leaves the
  patterns there that the record does not list, for you to remove, also after
  another `link`. Git never pushes these directories, and removing or pruning a
  linked worktree deletes its record with it.
- **What is the tool's.** An item is the tool's only if the record lists it and
  it still matches its fingerprint. A `.codex/` that the record lists is the
  tool's in another directory, too, while it holds the `config.toml` that the
  tool wrote: a checkout that was copied, moved to another volume or brought
  back from a backup has new inodes, and `link` then records the new one and
  moves other files there aside, as it does in its own. An item identical to
  what the tool would write but not recorded, such as a hand-built one or one
  whose record was lost, is used but not owned: `unlink` leaves it and reports
  it.
- **Writing.** The tool creates an item without overwriting, so creation fails
  if the path appears meanwhile, and never writes through a symlinked parent
  directory. It records an item before creating it, so an item left by a call
  cut off at its deadline is still recognized as the tool's; an identical item
  made by hand in that moment would be taken too. The fingerprint of a `.codex/`
  is recorded once the directory is there, before its `config.toml` is written,
  so a file written in part is moved aside, as one that was changed, and made
  again. When the sidecar moves before the record says that the file is done,
  `link` does the same. Entries in `settings.local.json` that could not be
  written leave the record as it was before. The new content of that file is
  first written in the tool's directory in the common Git directory, which is
  closed to others then, unless it is a symlink of yours, so that a call cut off
  there leaves nothing with the sidecar's path in the checkout, or beside the
  file where no rename gets there from that directory, as on another file
  system. It replaces, moves or removes only an owned item, after checking the
  fingerprint again. To replace one, it removes the old item and creates the new
  one without overwriting, so what someone puts there in between stays.
- **Changes after the tool wrote an item.** In a `.codex/` the record shows the
  tool created, a hook restores only `config.toml`, moving a changed one, or
  whatever else is there, into the sidecar's `.state/moved/`, and reports any
  other file there; `oss-sidecar link` moves those. Each goes by one rename into
  a new directory of its own, numbered from the time, so that a path that the
  tool named is not used again. When `.state/` is on another file system, the
  file stays and the tool says so: a copy removed afterwards would lose what was
  written to the original meanwhile. A `.codex/` that became a repository of its
  own is not the tool's any more, `config.toml` included: it would come apart,
  and may track that file. Its record goes only once that file can be read. The
  tool moves content only into a `.state/` that is ignored and untracked in the
  sidecar. A replaced `.codex/` directory is reported instead. A missing
  instruction symlink is reported, and `oss-sidecar link` makes it again; one
  that leads elsewhere than the record says is foreign. Of the tool's entries in
  `settings.local.json`, session start reports a missing deny, and `doctor`
  either one; hooks never write that file.
- **What the project takes over.** When the project starts to track `GEMINI.md`
  or something in `.codex/`, a pull puts its files where the tool's were,
  without asking. The item is no longer the tool's once no symlink into the
  sidecar is there or no `config.toml` as the tool writes it; that `.codex/` is
  still the directory the tool made says nothing then, since Git writes into it.
  Where the project tracks other files in `.codex/` but no `config.toml`, `link`
  and `unlink` remove the tool's from beside them; to write the sidecar there,
  start Codex with `oss-sidecar codex`. Then they drop the item from the record.
  A hook that finds this in `.codex/` drops it too where nothing of the tool's
  is left there, so that it does not look into it again after every tool call,
  and otherwise asks for `link`. A `config.toml` there that holds the sidecar's
  path, but was changed or is not the tool's, stays, and `link` and `doctor`
  report it; if the record lists the `.codex/`, it goes on doing so, and the
  pattern that hides it stays too. They say nothing where the project tracks
  that `config.toml` itself, or `.codex` as a symlink: the guard and `unlink`
  stop at the path once it is staged, and `unlink` tells of it before. `link`
  and `unlink` also drop an item whose place a file, a symlink or a directory of
  someone else's took. When no worktree has a `.codex/` of the tool's any more,
  `link` also takes out the deny for it, if the tool added it, but not while a
  worktree is out of reach. Until one of them runs, `doctor` reports the record
  where the project tracks what is there; anything else it only reports as
  foreign. While a tracked path in the index or at HEAD holds the path of the
  sidecar or of an earlier one, or a copy of its `config.md`, as after a
  `git add -f`, the item stays in the record, whatever is in the worktree, and
  both report it, `unlink` without a change to anything: the guard goes on
  checking the clone, and stops a push of that commit. So does an item that the
  tool wrote and that is in the worktree in place of the project's own. A later
  commit that takes the path out leaves it in the history, which `unlink` does
  not look into, so the commit that holds it has to be amended or rebased first.
- **Foreign items.** A connection path holding something the tool does not own
  is left alone, and `link` and `doctor` report it. Antigravity then gets the
  paths of `config.md` and the current branch's handoff by injection at its
  SessionStart, as Claude Code always does. A project that tracks `GEMINI.md` is
  the common case, so `link` and `doctor` only note a `GEMINI.md` or `.codex/`
  of the project's; Antigravity still loads the project's file (docs). Beside a
  tracked `GEMINI.md`, the model read `config.md` from the injected path and
  followed a rule written there, in each of three runs, with the sidecar added
  through `--add-dir`. Without it, in print mode with `--mode accept-edits` and
  no rule allowing the read, Antigravity denied the read outside the workspace
  without asking, and the turn ended with no reply (measured:
  `agy-pointer-read-greeting-strong`,
  `agy-pointer-read-greeting-strong-no-add-dir`). `link` and `doctor` also
  report a hand-built `CLAUDE.local.md` or `AGENTS.override.md` that points into
  the sidecar; the first can stop Claude Code from reading `AGENTS.md`.
- **Relinking.** When the sidecar moves, `link` replaces, in every worktree it
  can reach, the owned items whose fingerprint names the previous sidecar. It
  puts the new path into the common record last. Until then the record names the
  previous sidecar, whose path the items still hold, so after a `link` that was
  cut off the guard stops commits until `link` runs again. An item that could
  not follow, as under a `.gitignore` rule that shows it or in a worktree that
  is not there, keeps the previous path beyond that. So the common record also
  lists the sidecars linked before, and the guard looks for their paths until
  `unlink` closes the record. A sidecar that a `link` writes for is listed so as
  well until that `link` ends, also on the first `link`, in case it is cut off
  and the clone is linked to another sidecar before an `unlink` could take what
  it left. `unlink` removes owned items only (see [Unlinking](#unlinking)).

### `settings.local.json`

The tool owns at most two things in it: the sidecar's entry in
`permissions.additionalDirectories`, and `Edit(/.codex/**)` in
`permissions.deny` where it owns `.codex/` (see
[Codex write access](#codex-write-access)). `link` adds them, takes out its own
that nothing needs any more, a previous sidecar's entry and the deny (see
[Ownership](#ownership)), and leaves every key Claude Code wrote untouched.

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
as a deny you had just saved, goes unnoticed. The record keeps which entries the
tool added, so an entry that existed before is not the tool's to remove.

Since 2.1.211, Claude Code keeps this file at the main checkout's root and uses
it in every worktree. On Windows, when the repository root is the home
directory, or when the root or its `.git` or `.claude` is not owned by you, it
keeps the file with each working directory instead (docs). The tool writes the
file where Claude Code reads it; in those cases a new worktree has no entry
until the next `oss-sidecar link`, from any worktree. The docs describe saved
`allow` rules; `additionalDirectories` in the main checkout's file applied as
well, in a `git worktree add` worktree and in one `claude --worktree` created
(measured: `claude-worktree-local-*`). Claude Code applies an untracked file
without the folder trust step, but holds its rules until you trust the folder
when the file is tracked or `.claude` is a symlink (docs); `link` reports a
symlinked `.claude`.

Where `.claude` is a repository of its own, such as a submodule, the clone's
ignore rules do not count in it, and a `git add` there would take the file with
the sidecar's path. `link` then writes no settings and says so, as `doctor`
does; a hook asks for no rule there either. Where the submodule is not
initialized, as in each worktree that `git worktree add` makes, Git does not
answer what it ignores there, and `link` fails for the whole clone (seen with
Git 2.54).

```json
{
  "permissions": {
    "additionalDirectories": ["/abs/path/to/foo-local"]
  }
}
```

### Unlinking

- **Scope.** `oss-sidecar unlink` acts on the whole clone, from any of its
  worktrees, since the link is shared. It works from the ownership records and
  the marks in `info/exclude`, so it also works after the sidecar was moved or
  deleted, and can run again after a partial failure. `unlink --dry-run` prints
  what it would do. In a clone with no link and no records, it says so, or names
  the tool's block in `info/exclude` if one is left there, writes nothing and
  exits 0; in a sidecar, it exits 2, since the link is in the checkout.
- **Lock.** `link`, `unlink` and hooks that write a connection item take an
  `flock` on `oss-sidecar/lock` in the common Git directory, and re-read the
  link once they hold it. A hook waits at most one second for the lock, and less
  when its deadline is nearer; if it still cannot get it, it skips repair, and a
  later call tries again. The lock file is never deleted, so two processes
  cannot lock different files. The tool targets Unix.
- **Order.**
  1. `unlink` first reads every ownership record and looks for every worktree,
     so that an unreadable record, or running in a worktree that Git has
     elsewhere (see [CLI](#cli)), stops it before it changes anything. So does
     the sidecar's path or a copy of `config.md`, as the guard finds one, in the
     index or at HEAD of a worktree, in its `GEMINI.md`, `.codex/` or
     `.claude/settings.local.json`, since the guard has to go on until it is out
     of there. No record needs to list the item: it may have let go of it on
     another branch than the one that holds the path. Of what `unlink` takes
     away, the link and the clone's other `oss-sidecar.*` keys go first, so
     hooks stop injecting and repairing, and then the scripts approved for the
     clone and the records of their checks. If the link cannot be taken away,
     everything else stays; only the common record may list the sidecar by then
     (see [Ownership](#ownership)). The sidecar's path stays in the common
     record until nothing of the tool's is left, so the guard keeps its names.
     `git config --unset` leaves no empty section (measured: `git-worktree`).
  2. In each worktree from `git worktree list --porcelain -z` whose directory
     exists and is that worktree, owned items that still match their fingerprint
     are removed, once Git, asked again right before each, says that the project
     does not track them, whether or not it still ignores them. Symlinks are
     compared by reading their target, without following it. The tool's
     `config.toml` leaves an owned `.codex/` also when others put files beside
     it, so that new Codex sessions lose the grant; the directory is removed
     only once it is empty, and until then keeps its entry and its deny.
  3. The tool's entries leave each `settings.local.json` it edited, once per
     file. A file the tool created is deleted if nothing else is left in it, and
     `.claude` with it if that is then empty. One that the project tracks is
     left as it is, and its entry closes, unless it holds the sidecar's path.
     The deny for `.codex/` stays while that `.codex/` remains.
  4. The patterns in the `info/exclude` block that the common record lists go
     last, except those that still hide an item of the tool's that stays,
     something that leads to the sidecar, by a symlink or by holding its path,
     also once the sidecar is gone, what cannot be read and so may do that, a
     `GEMINI.md` that is a copy of `config.md`, as `doctor` finds one (see
     [CLI](#cli)), or may be one when that cannot be read, as in a copy of the
     checkout that followed the symlink, or a `settings.local.json`. That of any
     other `GEMINI.md` or `config.toml` goes, so that Git shows the file: it
     overwrites one that it ignores without asking, as on a pull. A tracked file
     counts as nothing left behind, since no pattern hides it, but one that
     leads to the sidecar in the worktree is reported. So is a symlink in place
     of `.codex/`, which the pattern does not hide. Lines someone else added
     inside the block stay, but for one that is a pattern the record lists. When
     nothing of the tool's is left open, `unlink` removes the block's markers
     and keeps the remaining lines, which from then on are yours and still hide
     those files; it names those that are patterns of the tool's. Until then the
     markers stay while there is a line between them, also when the list in the
     record is empty by now. Where the record has no list at all, as after it
     was lost, `unlink` writes nothing there: it only names a block that has
     lines, which stays, markers and all, for you to remove (see
     [Ownership](#ownership)).
  5. A record entry is closed only when its item is gone, was confirmed absent,
     or gave way to something that is not the tool's. A worktree whose directory
     is missing, which Git lists as `prunable`, or as `locked` if someone locked
     it (measured: `git-worktree` saw both labels), a `.codex/` of the tool's
     with other files in it or a `config.toml` that someone changed, what the
     tool wrote in place of the project's own file, and any error keep their
     entries, with the deny and the patterns that guard and hide what they list.
     In a worktree that cannot be reached, a `GEMINI.md` or `.codex/` that is
     not the tool's may lead to the sidecar too, so if the record lists either,
     or says that an earlier `unlink` left something there that leads to it or
     that it could not read, all the patterns stay. All of these are reported,
     and make `unlink` exit 1, or 2 after an error. For a worktree that moved,
     `git worktree repair` run there lets the next `unlink` reach it; for one
     that is gone for good, `git worktree prune` deletes its Git directory and
     its record, after which `unlink` closes the rest.
- **What stays.** The sidecar and everything in it, including foreign `.codex/`
  content moved into `.state/`, whose paths `unlink` prints while something is
  there, whichever clone it is from; items the tool does not own, which it
  lists, and also a `settings.local.json` that still holds the sidecar's path,
  though not in a dry run, which finds the tool's own entry there; the public
  `.gitignore`; Claude Code's saved allow rules; the global agent hooks and the
  Git hook registration, which inject and repair nothing afterwards, while the
  guard keeps checking the clone as long as any ownership record remains (see
  [guard](#guard)); and Codex trust in the checkout, which keeps loading any
  `.codex/` placed there.
- **Open sessions** keep the instructions already in their context. Claude Code
  reloads `settings.local.json` during a session (docs), but whether an open
  session then loses the sidecar directory is not measured. Codex sessions keep
  their grant, also when resumed (measured: `codex-resume-grant-removed`).
- **Removing a worktree** needs no `unlink`. `git worktree remove` is not
  blocked by ignored connection items and, when it succeeds, deletes them with
  the worktree's Git directory and its record. A settings file kept in that
  worktree goes with it. An untracked file that is not ignored does block it
  (measured: `git-worktree`). A removal that deletes the Git directory but fails
  to delete the worktree's files is not measured.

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

Each agent's user configuration registers these entries, once per machine:

- Claude Code: `hooks` in `~/.claude/settings.json`
- Codex: `~/.codex/hooks.json`
- Antigravity: a named entry in `~/.gemini/config/hooks.json`

Every entry runs the short shell prelude that `oss-sidecar setup <agent>`
prints, which calls `oss-sidecar hook <agent> <event>`. Claude Code and Codex
register SessionStart, UserPromptSubmit, PostToolUse and Stop; Antigravity
registers SessionStart, PreInvocation, PostToolUse and Stop. The SessionStart
entries of Claude Code and Codex have no matcher, so they also run on `resume`,
`clear`, `compact` and `fork` (docs, source). Two more entries, beside those at
PostToolUse and at Stop, call the tool with event names of its own, AfterWrite
and BeforeStop, and run your scripts (see [Project hooks](#project-hooks)). They
are entries of their own because a script needs far more time than the tool's
own work. AfterWrite's matcher names the file tools alone.

Compared with hooks in each checkout:

- New worktrees are covered from the start.
- All three agents take the same path.
- Hooks stay out of each checkout's `settings.local.json`, which Claude Code
  itself rewrites.
- Codex asks you to review a hook again whenever the hook's definition changes,
  so an entry that stays unchanged needs trusting once (source, not measured).

The cost is that the hook starts on every tool call, in Claude Code on every
`Write`, `Edit` and `Bash`, in every repository. The prelude only looks for the
executable, and starts it: about 5 ms for a call that ends before the tool runs
Git, and about 13 ms where one lookup finds no link (measured by hand on an
Apple M4, macOS). The tool then asks Git for the link with
`git config --local --get oss-sidecar.store` where the agent works, as under
[Event mapping](#event-mapping), or, for AfterWrite, where the written file is,
and ends when there is none. `--local` keeps a value from global config, the
environment or `git -c` from being taken as a link. The tool clears the
variables `git rev-parse --local-env-vars` lists, such as `GIT_DIR`, for its own
Git commands, so that an agent started with them reads its workspace and not the
repository they name.

An earlier prelude asked Git for the link itself in Claude Code and Codex, and
did not start the tool without one. It could only look where the session was, so
a session started elsewhere would not have formatted what it wrote in a linked
worktree, and it cost the linked repositories one more Git command a call. What
it did better is that a broken executable, one that is there but fails or is
killed, now fails the hooks of unlinked repositories too.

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
  and all later work. Before that, only the agent's timeout bounds the prelude,
  so it runs no command but the tool. Child processes share the deadline rather
  than each getting the full budget. At the deadline the dispatcher sends them
  and their descendants SIGTERM, then SIGKILL after a short grace, or as soon as
  the child itself has ended; a script of yours it stops earlier and otherwise
  (see [Project hooks](#project-hooks)). It answers then wherever the work is,
  even in a system call that does not return, and exits at most 1.5 seconds
  after the deadline, also when the agent does not read what it writes. A save
  of the session's state that has begun its last step, the rename, is let finish
  for up to a second. A signal that ends the tool itself, such as SIGINT, does
  not reach the Git command it waits for, which ends by itself. Every Git
  command a hook runs takes `--no-optional-locks`, so `git status` neither
  writes the index nor holds `index.lock` against the agent's own commit (docs),
  and `-c core.fsmonitor=false`, so a sidecar that turns fsmonitor on gets no
  daemon started by a hook. `GIT_NO_LAZY_FETCH=1` keeps a partial clone from
  fetching missing objects over the network and writing packs; a command that
  needs them fails instead. Clean filters you configured still run when `git
  status` compares a file. The starting budgets are 5 seconds for SessionStart
  and Stop, and 2 seconds for UserPromptSubmit, PostToolUse and Antigravity's
  PreInvocation, which runs before every model call. They are ceilings, to be
  replaced by measured values; the normal path has to be much faster. AfterWrite
  has 60 seconds and BeforeStop 600, most of them for your own script (see
  [Project hooks](#project-hooks)).
- **The agent's timeout is a backstop.** Left unset, it is 600 seconds in Claude
  Code and Codex (docs, source) and 30 seconds in Antigravity (docs bundled with
  1.5.18). `oss-sidecar setup` sets it 2 seconds above the budget, for hangs the
  dispatcher cannot catch, such as the tool failing to start. The prelude starts
  the tool with `exec`, so that timeout reaches the tool and not only the shell.
  Codex hashes the timeout into the hook's identity, so changing it later means
  reviewing the hook again (source).
- **Failure means no decision.** On an error or at the deadline, the dispatcher
  exits 0 and prints `{}`, or the context prepared so far, such as
  SessionStart's or the notices held for the call (below). When the hook found a
  link, and the link fails its check or the call fails, the output also carries
  one line for you through the agent's notice channel, naming
  `oss-sidecar doctor`, after one on a failed `before-stop` if the turn was to
  go on for that; Antigravity has no such channel, and nothing about the failure
  reaches the model. A call that fails before it found a link, as when Git does
  not answer in time, says nothing, since there may be none. An exit code alone
  is not neutral: exit 2 turns a Codex Stop hook's stderr into a continuation
  prompt, and plain text on stdout from a SessionStart hook reaches the model in
  Claude Code and Codex (docs, source). So the prelude exits 0 when the
  executable is missing, and `setup` refuses a path that is not an executable
  file. Every released version keeps the `hook` subcommand, so an executable
  that is there understands the call. Only the dispatcher writes stdout, once,
  as one JSON object in UTF-8; its fields and values count, not its spacing, key
  order or escapes. Child output never reaches it. A checkout or sidecar path
  that is not valid UTF-8 cannot be told to the agent, so the context is
  dropped. Once the link is verified, and if time remains, the failure is
  appended to `.state/hook-errors.log` in the sidecar, when `.state/` is ignored
  and untracked there and neither it nor the log is a symlink, and `doctor`
  reports it. A call that ran out of time has none left for that, so only its
  line for you tells of it, and in Antigravity nothing does.
- **SessionStart prepares the pointer first.** As soon as the link is verified,
  the hook prepares the context that points at `config.md`, adds the current
  branch's handoff path, replaces the pointer with the file's content for Codex
  when it fits, then checks the note's freshness. The size check uses the
  longest verdict, unknown. If the deadline interrupts the freshness check, it
  returns the prepared context with that verdict. For Claude Code and Codex this
  context is the only way a session learns of the sidecar (see
  [Connection per agent](#connection-per-agent)).
- **Heavy work stays out of hooks.** A full scan of the translations belongs to
  `oss-sidecar tr status` and `doctor`, and a repair that needs more than
  making, restoring or moving aside a small file of the tool's belongs to
  `oss-sidecar link`. Hooks start no background process.
- **State.** Hook state lives in the sidecar's `.state/`, one file per session,
  `.state/sessions/<agent>-<session id>.json`: the documents the session wrote
  with their digests, the notices given per turn, the changed Markdown files as
  the turn began, the branch and HEAD at its first SessionStart, which resume
  and compaction run again, or neither once Stop found the note fresh elsewhere,
  the version of each note it last saw, those that Stop told you of and that the
  start of the turn told the model of, the branch and note it was last told, and
  what it holds for the next turn. Each write takes an `flock` on that file and
  replaces it by one rename. A context that carries held notices is ready before
  the state that drops them is saved, so a deadline during the save gives them
  twice rather than never. A hook writes into `.state/` only when it is ignored
  and untracked in the sidecar, and a session's file only for a session id of
  letters, digits, `-` and `_`, at most 128 of them; without that file, the
  notices that depend on it are not given. Where the sidecar does not ignore
  `.state/`, SessionStart says so in Claude Code and Codex, and so do `link` and
  `doctor`. No session's file is ever deleted by the tool. With no session open,
  you can delete all of `sessions/`; a session resumed later then starts without
  what it knew. Beside it are `hook-errors.log`, for you to delete once you read
  it, and `moved/`, which holds files of yours that were in `.codex/`.

### Event mapping

Entries in parentheses name the scenario that measured them. Entries marked docs
or source are not measured.

| Purpose | Claude Code | Codex | Antigravity |
| --- | --- | --- | --- |
| Context at start | SessionStart `additionalContext`; it reaches the model (`claude-local-*`). Given the path in the wording under [Injected context](#injected-context), the model read `config.md` and followed it (`claude-pointer-read-strong`) | SessionStart `additionalContext` becomes a developer message just before the user's prompt. It runs again on `resume`, `fork`, `clear`, and automatic or manual compaction (`compact`). See [What was measured](#what-was-measured-codex-cli-01720-unless-noted) for the runs in which it reached the model, and those in which the model followed `config.md` | `systemMessage` in `injectSteps`, returned from SessionStart. It ran once per conversation, not again when `--conversation` continued it, and the injected text still reached the model in the next turn (`agy-session-start`). The bundled docs mark `ephemeralMessage` deprecated |
| Notice after a write | PostToolUse `Write\|Edit\|Bash`; the paths come from `Write` and `Edit`. Its `additionalContext` reached the model within the turn: told right after a write to write a second file, the model did (`post-write-notice-claude-*`) | PostToolUse. Its `additionalContext` reached the model within the turn in the same way, in the one run at each of codex-cli 0.172.0 and 0.174.0 and in three of three runs with 0.175.0, all with gpt-6.2-sol at low effort (`post-write-notice-codex-*`). For `apply_patch`, `tool_input.command` holds the patch (`codex-hooks`, which saw an `*** Add File:` patch). The paths come from its `*** Add File:`, `*** Update File:`, `*** Delete File:` and `*** Move to:` lines (source); codex-cli 0.173.0 sent no PostToolUse for a patch that failed verification (measured), and a payload whose `tool_response` begins with a nonzero `Exit code:` is not counted as a write | PostToolUse carries `toolCall` with `name` and, for `write_file`, `args.Path` (`agy-hooks`). `edit_file` names its file in `args.Path` too, alongside the keys `Replacement` and `Target` (1.5.25, measured by hand). A call with a non-empty `error` wrote nothing (docs bundled with 1.5.18). Returning `injectSteps` from PostToolUse reached nothing; the same notice from the next `PreInvocation`, which came right after the write, reached the model within the turn (`post-write-notice-agy-*`). With 1.5.25, in the `systemMessage` shape the tool returns, the notice from `PreInvocation` again reached the model; from PostToolUse, the canary was in neither the transcript nor the reply and the second file was not written, in one run each (measured). The design gives notices from `PreInvocation` |
| Context for the next turn | UserPromptSubmit `additionalContext`. A notice Stop held reached the model this way in `claude -p` and the TUI of Claude Code 2.1.339 (measured by hand) | UserPromptSubmit `additionalContext`. It reaches the model: told this way to end every reply with a given line, the reply did, in the one run at each of codex-cli 0.172.0 and 0.174.0 with gpt-6.2-sol at low effort, and in three of three runs each with gpt-6.2-sol and gpt-6.1-terra at low effort with 0.175.0 (`codex-prompt-context`). A notice Stop held reached the model this way in `codex exec` and the TUI 0.174.0 (measured by hand) | The turn's first `PreInvocation`, with `invocationNum` 0 (`agy-hooks`) |
| Keep the turn going | Stop `decision: block` (`claude-local-*`). The TUI 2.1.339 showed it as `Ran 1 stop hook` with `Stop hook reported a problem`, which reads like an error, followed by the model's reply (measured by hand) | Stop `decision: block`. The `reason` arrives as a `<hook_prompt>` user message and the turn continues (`codex-hooks`). The TUI 0.174.0 showed it as `Blocked by hook` with the reason (measured by hand) | Stop `decision: continue` (`agy-hooks`) |
| Two Stop hooks at once | Both ran, the turn went on once, and the model got both reasons, each as a message of its own (2.1.358, one run, measured by hand) | Both ran, the turn went on once, and one message held both reasons (0.180.0, measured by hand) | They run in order, and after one that continued the turn a later one did not run at that Stop (1.6.4, one run, measured by hand) |
| Loop guard | `stop_hook_active`. It stays `true` for the rest of the turn, also after the continuation calls tools (`claude-local-*`, `claude-stop-after-tool`). Claude Code's own cap of 8 consecutive continuations restarts at every tool call (docs) | `stop_hook_active`. It is `false` at the start of each turn and becomes `true` once a Stop hook continues the turn (`codex-hooks`, source). The turn loop has no cap on Stop continuations (source) | Not `continuationActive`: it stayed `false` on the Stop after a continuation in 1.5.18, and was `true` there in 1.6.4 (measured by hand). Count with `executionNum` (0, 1, ...) instead; it is 0 again at the next turn (`agy-hooks`). `terminationReason` is `NO_TOOL_CALL` on a normal stop (`agy-hooks`; docs bundled with 1.5.18) |
| Finding the workspace | The payload's `cwd`, which follows the model's `cd`: after a `cd` into the sidecar, PostToolUse and Stop ran there with `cwd` there, while `CLAUDE_PROJECT_DIR` stayed at the checkout (`claude-hook-cwd`). Use `cwd` when it is inside a linked worktree, else `CLAUDE_PROJECT_DIR`. A written path counts only inside that worktree or its sidecar (see Timing under [translations](#translations)) | The hook's cwd is the session's cwd | The hook's cwd is the directory of `hooks.json`. Use `cwd` and `workspacePaths` from the payload |
| Session id | `session_id` | `session_id` | `conversationId`. Keys are camelCase |
| Turn id | `prompt_id`, from the first user input on (docs); that the next user input brings a new value is not measured. In a headless session with one user input, the `Write` PostToolUse before a Stop continuation, that Stop, and the `Write` PostToolUse and Stop after it carried the same value (`claude-turn-id`). So did a turn's PostToolUse calls (`post-write-notice-claude-*`), and its Stops through three continuations (`claude-stop-after-tool`). UserPromptSubmit carried the value of the turn's Stops too, in `claude -p` (Claude Code 2.1.340, measured by hand) | `turn_id` on PostToolUse and Stop; the same through a Stop continuation (`codex-hooks`). UserPromptSubmit carried it too (`codex-config-route-prompt`), the value of the turn's Stops in `codex exec` (0.174.0, measured by hand) | None. A turn starts at a `PreInvocation` with `invocationNum` 0; the count goes on after a Stop continuation (`agy-hooks`) |
| Notice without continuing | `systemMessage`, shown to you. Stop's `additionalContext` would continue the turn (docs) | `systemMessage`, shown as a warning (source). The TUI 0.174.0 showed Stop's notice as a `Hook` line after the reply (measured by hand) | None at Stop; a notice held for the next turn waits in `.state/` for the next `PreInvocation`, where it reached the model (1.6.4, one run, measured by hand), and the one after a continuation, which is not held, reaches no one |

Stop continues a turn at most once. It blocks only when the loop guard says the
turn has not been continued yet (in Antigravity, also only when
`terminationReason` is `NO_TOOL_CALL`), every check it needs finished within the
deadline, and a translation meets the blocking scope under
[translations](#translations). A missing or unexpected field means no block.
When another Stop hook continued the turn at an earlier Stop, this one only
gives a notice; two hooks at the same Stop both see a turn not yet continued,
and may both continue it. BeforeStop follows the same rules for its own reason,
the failure of your script (see [Project hooks](#project-hooks)). After its one
continuation, the hook gives you a notice through the notice channel; which Stop
notices are also held for the next turn is under Blocking scope in
[translations](#translations). Handoff checks only ever give notices. Whichever
modules are on, Stop also gives a notice when the sidecar's uncommitted changes,
by path and status as `git status` lists them, differ from those at the
session's previous such notice; a clean sidecar in between starts over, and a
`git status` that fails is told once. The notice says that they were there when
a turn was about to end, since the turn may go on after it, and they may be
committed by the model's next one. One that no time is left for waits for the
next Stop. Codex keeps `.git` read-only inside its writable roots, so a Codex
session cannot commit the sidecar without approval (source).

Context for the next turn, from UserPromptSubmit in Claude Code and Codex and
from the turn's first PreInvocation in Antigravity, carries what the session
holds for the model: notices from the previous turn's Stop; that the current
note changed since the session last read or wrote it; and, when the worktree's
branch or note differs from what the session was last told, the current note's
path and verdict. Otherwise it carries nothing. Stop's notices and the note's
path are given once, so a prompt taken back with Esc while the hooks run loses
them for the model; Stop told you of its notices. Where `[translations]` is set,
the turn's start also keeps the base Stop compares with (see Blocking scope in
[translations](#translations)); its `git status` and the digests run before the
state's lock, only when the state can be used, and within a second and the
call's budget, so a slow one costs the turn no other context. In a checkout of
50,000 tracked files, 5,000 of them Markdown, with four changed, it took about
50 ms with warm caches (measured by hand).

### Project hooks

A sidecar can bring scripts of yours that run in its project alone, whichever of
the three agents works there. They are executable files with fixed names in the
sidecar's `.sidecar/hooks/`; the manifest does not list them. `after-write`
formats what an agent wrote, and `before-stop` checks the worktree before a turn
ends.

- **Approval.** `oss-sidecar approve`, run in a linked checkout at a terminal,
  shows the scripts and what agreeing to them means, asks, and copies the bytes
  it showed to `oss-sidecar/hooks/` in the common Git directory. Hooks run only
  those copies, so a changed script goes on running as it was approved until the
  next approval. One that is gone from the sidecar no longer runs, approved or
  not. An approval replaces both copies, so one that finds no script takes the
  approval back. It asks only when a script differs from its copy, and refuses a
  symlink, a file that is not executable, and one that is not UTF-8 text, which
  it could not show. The text is shown with its line ends and tabs, and any
  other control character escaped. A failure on the way tells which copies were
  made or removed until then. A `link` to another path, also that of the same
  sidecar after a move, and `unlink` remove the copies. `doctor` reports a
  script that is not approved as it is, or that `approve` would refuse.
- **What you agree to.** Code in the checkout then runs by itself, without the
  agent's permission checks, in all worktrees of the clone and for every session
  that works or writes there, one started only to read included. The scripts
  call what an agent or a pulled branch can change, such as a check script,
  `build.rs` or a tool in `target/`; `rustfmt` too can be a program of the
  checkout's, by `path` in `rust-toolchain.toml` (measured). They run outside
  Codex's sandbox and can write the home directory and `.git/` (measured). A
  script that starts itself again under `codex sandbox` writes only in the
  checkout and the temporary directories and has no network, but reads files
  anywhere (measured with codex-cli 0.180.0). The approval keeps an ordinary
  edit of the sidecar from changing what runs. It is no protection from the code
  in the checkout: look at other people's branches in a clone where nothing is
  approved.
- **Why `.git/`.** Codex's sandbox stops writes there (measured), and Claude
  Code asks or has a classifier decide, unless it runs `bypassPermissions`
  (docs). Antigravity can write it, but whoever can already runs commands
  through `core.fsmonitor` or a Git hook.
- **`after-write`** runs once for each regular file that a file tool wrote, at
  the root of the worktree that the file is in, wherever the session is. A file
  in another repository inside the checkout goes by that repository's link, and
  so usually by none. The script gets the file's absolute path as its argument,
  its content on stdin, and `OSS_SIDECAR_AGENT` as `claude`, `codex` or
  `antigravity`; it prints the content that the file should have. It runs with
  the hook's environment, without the variables that choose a Git repository.
  What a shell command wrote is not formatted, since the payloads do not name
  it. Nor are `.codex/config.toml`, of which the tool keeps a digest, and
  `.claude/settings.local.json`, which Claude Code saves whenever it likes, both
  in upper or lower case.
- **The tool writes the file, not the script.** It writes the output to a new
  file in the common Git directory, so that a hook cut off there leaves nothing
  in the checkout, and then puts it in place by one rename, only if the file
  still holds what the script got; otherwise it runs the script again with the
  new content, up to five times. A save between that comparison and the rename
  right after it is still lost, and so is one that size and times do not show:
  of the same length, within the same tick of the file system's clock. A
  worktree on another file system than the Git directory is not formatted, which
  is logged. A symlink that took the place of the file, or of a directory on the
  way to it, meanwhile is not followed. A formatter that writes for itself can
  lose what another writer put there meanwhile: in 150 runs timed for that, it
  did in 23, and one that compares first in none (measured with a prototype).
  `rustfmt`, given a `mod.rs`, also rewrites the files of its child modules
  (measured).
- **What a rename does not keep.** The file is a new one with the old
  permissions: a hard link to it keeps the old content, and extended attributes,
  such as Finder tags, and access control lists are gone. An edit by Claude Code
  2.1.358 lost the hard link and an extended attribute too, while Codex's
  `apply_patch` (0.180.0) kept both (measured on macOS).
- **The output counts once the script exits.** What a process it left behind
  prints later is not waited for, so the script has to wait for all that writes
  its output.
- **A failure is quiet.** A script that fails or prints nothing leaves the file
  as it is, and nobody is told: a file half written fails again and again. One
  that cannot start, that exits with 126 or 127, as a shell does for a command
  it cannot run, or that runs out of time is logged for `doctor`. That a file
  was formatted is not told to the model either, so its next edit can fail once
  on the old text.
- **Time.** The files of one tool call share the 60 seconds, less 5 that the
  hook keeps to stop a script and to tell of it. `before-stop` has 600 less 5,
  of which a wait for another session's takes its part. All three agents waited
  for one that took 580 seconds (measured by hand). A script stays in the hook's
  process group, unlike the Git commands, since Codex ends a hook by killing
  that group (measured), and a script in a session of its own would go on. At
  its limit the hook ignores SIGTERM, sends that to the group, and then SIGKILL
  to the script. What the script started and ignores SIGTERM goes on: SIGKILL to
  the group would end the hook before it answered. Where the hook does not lead
  its group, only the script is stopped.
- **`before-stop`** runs at the root of the session's worktree when a turn ends,
  with nothing on stdin, no argument and the environment that `after-write`
  gets. Exit 0 passes. Any other exit but 126 and 127, which tell that the script
  could not run, makes the turn go on once, with the last 4,000 bytes of what the
  script printed, on stdout and stderr, as the reason, without colors and other
  terminal sequences. The text calls it output rather than instructions, since
  Codex hands the reason on as a message of the user's, and asks the model to
  leave alone what its changes did not break, since another session may be at
  work in the same worktree.
- **When it runs.** Only when the worktree is not as it was before the script
  last ran: HEAD and what `git status` prints, the content, permissions and
  target of each changed or untracked file, and the approved script. So a turn
  that changed nothing costs no check, whichever agent the last one passed for.
  A commit, a pull and an edit of yours count as changes. A submodule at another
  commit than the index has counts by that commit, for which Git is asked once
  more. What Git ignores and what else changes inside a submodule, or in another
  repository that lies untracked in the worktree, do not. When asking Git and
  reading the changed files take more than 5 seconds, or Git fails, the script
  runs and nothing is recorded, so in a worktree where that is always so, it
  runs at every Stop. A failure is not repeated either until something changes,
  unless another agent met it: a script that wraps itself in `codex sandbox` can
  fail there alone. So once you mended what is outside the worktree, such as a
  missing tool, the next change runs it again.
- **The record** of the last run is `oss-sidecar/before-stop.json` in the
  worktree's own Git directory: a digest of that state, taken before the script
  started, so that what changed meanwhile is checked at the next Stop, the
  agent, whether it passed, failed or ran out of time, and when. A script that
  ran out of time after it waited more than a second for another session's, and
  so had less than its own, leaves it empty. It is locked from the comparison to
  the end of the run. Sessions that end at once so run the script one after the
  other, and the later one finds the worktree checked. Right before the script
  starts, the approval has to hold still, and the worktree has to be the one
  that the hook found: another repository may have taken its place meanwhile. A
  hook that is killed while the script runs leaves the record as it was, and
  `unlink` removes it. A result that cannot be saved is told to you and logged
  for `doctor`, and the turn goes on for a failure all the same.
- **What is told.** A failure in a turn that already went on, or of which that
  is not known, and a script that ran out of time are told to you at once and to
  the model at its next turn, without the output: by then it may be mended. So
  is, once per session while it stays so, a script that is not approved as it is
  or whose approved copy cannot be read (a `before-stop` does not run then), or
  that cannot be looked for, `after-write` included, a `before-stop` that could
  not start, exited with 126 or 127 or was ended by a signal, which is tried
  again at each Stop, one that failed before on the same worktree, by the time
  of that failure, and one that found another session's still running until its
  time was over. With 126 and 127 you also get the last line that the script
  printed, up to 200 characters, and are told again when it changes, but the
  model does not get it. Antigravity shows you none of it. A link that does not
  check out is left to the tool's other hook at Stop, which tells it.
- **Which Stops count.** Not one that Antigravity gives for a turn that was cut
  off or while it is not idle, nor one of Claude Code while a subagent or a
  workflow of the turn runs in the background, which brings another Stop once it
  ends (measured with a subagent and Claude Code 2.1.358). A shell command left
  in the background does not hold the check back: a development server would for
  good. What a subagent wrote in a worktree of its own is checked once it is
  merged into the session's.
- **An interrupt ends the script too.** With Esc in the TUIs of Codex 0.180.0
  and Antigravity 1.6.4, and an interrupt request to a headless Claude Code
  2.1.358, the script and what it had started were gone within half a second
  (measured by hand).
- **In Antigravity, a translation comes first.** When Stop goes on for a missing
  translation, BeforeStop does not run at that Stop but at the next, where a
  failure can only be told.
- **Off for one session.** Started with `OSS_SIDECAR_PROJECT_HOOKS=off`, a
  session runs none of these scripts, and the tool's other hooks go on, for work
  such as a review that should change nothing. The variable reached the hooks of
  Codex and Antigravity (measured); for Claude Code that is from its docs. When
  Antigravity connects to a shared server, the value is that of the server's
  start (measured).

Not chosen:

- Running `before-stop` only for what the turn changed: a change made just
  before an interrupt, or by a subagent in the background, would pass for
  checked.
- Putting the last result into `doctor`: running the script by hand tells more.
- Hooks written into each checkout: every worktree would need them, Codex would
  need the checkout's trust, and `.agents/hooks.json` may be the project's own.
- A command in `.git/config`: smaller, but the script would not reach another
  machine or a new clone.
- A digest of the approved script instead of a copy: the file could change
  between the comparison and the run, and any edit would stop the hook.
- Wrapping each script in `codex sandbox` by the tool: where caches have to go
  differs by project, so a script does that for itself.

## Codex write access

**Decision:** `oss-sidecar codex` starts Codex with `--add-dir <sidecar>`, which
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
| 2 | Start Codex with `--add-dir <sidecar>` | Always used by `oss-sidecar codex`. It works without trust (measured: `codex-write-add-dir`). Sessions started without the wrapper, such as from the desktop app, miss it |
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
model). The canonical spelling resolves symlinks and, on macOS, letter case
(measured). Keys match exactly on macOS and Linux, so a key with a trailing
slash matches nothing (measured on macOS); on Windows, Codex also tries the key
in lowercase (source). The project root is the nearest directory with a `.git`
file, such as a linked worktree's, or a `.git` directory holding `HEAD`; Codex
passes over a `.git` directory without one (measured). Where a `.git` directory
holds `HEAD` but Git does not accept it as a repository, as in a broken nested
repository, Codex loaded neither the `.codex/` in that directory nor the one in
the enclosing repository's root, though the enclosing one was trusted
(measured); from the source, Codex takes that directory as the project root,
while Git takes the enclosing one. `doctor` and `oss-sidecar codex` go by Git
there. So `doctor` lists that directory's `.codex/` by the trust of the
enclosing repository, and `oss-sidecar codex` counts from Git's top level: with
the default markers, started below such a directory, it checks every `.codex/`
Codex would load there and more (source). A linked worktree has a main
checkout's root only while its Git metadata leads there and back. The tool tries
the same keys in the same order and matches them exactly, as on macOS and Linux,
without the lowercase try on Windows (source). It reads only the user's
`config.toml`, not `/etc/codex/config.toml`, a profile or managed settings, and
when `project_root_markers` is set there, `doctor` says it cannot tell and the
hooks do not warn.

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
Where Codex has no home directory yet, as before its first run, neither says
anything of trust, nor of a `.codex/` below the root.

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
  when it is missing. Where `.claude` is a repository of its own, `link` and
  `doctor` ask you to add it by hand instead. In local settings, a rule starting
  with `/` anchors at the session's primary working directory (docs). A session
  started in a subdirectory therefore leaves the root's `.codex/` outside the
  rule, but also outside its working directory, where `acceptEdits` does not
  approve edits by itself (docs). In a worktree whose branch tracks `.codex/`,
  the shared rule also stops edits to the project's own files there. Without it,
  in `acceptEdits`, the Write tool, `cp` and a redirect changed
  `.codex/config.toml` without a prompt, while `sed -i` needed approval; with
  it, all four were refused (measured: `claude-edit-codex-*`, from the file and
  the denied calls in the session's output). It does not cover programs that
  open files themselves (docs): with `Bash` allowed, `python3 -c` writing
  `.codex/config.toml` went through, and the hook's PostToolUse for that call
  restored the file (measured with Claude Code 2.1.335). Without such an allow
  they still prompt in `default` and `acceptEdits`, and go to the classifier in
  `auto` (docs).
- **Hooks.** At session start in every agent, and at Claude Code's PostToolUse
  and Stop, the hook compares `.codex/` with the expected content. When it
  differs in a `.codex/` the record shows the tool created, the hook restores
  `config.toml` and reports any other foreign file for `oss-sidecar link` to
  move (see [Ownership](#ownership)); otherwise it only reports. Restoring
  writes only what the link implies, so it fits invariant 6. In Codex, the
  session that sees the change has already loaded it; the restore protects the
  next one, and the hook tells you to start Codex again. A shell command can
  change `.codex/` too, so Claude Code's PostToolUse looks after every call of
  the tools it is registered for, `Write`, `Edit` and `Bash`, not only after a
  file tool's write; a change through another tool, such as an MCP tool, is
  restored at Stop. It finds the worktree by looking for `.git` upward, as Git
  does, and compares the recorded fingerprint and digest with the directory,
  starting Git and checking the link only when they differ. A problem the hook
  cannot fix, such as another file in `.codex/`, is told when it first appears,
  and again only after it cleared; each session start tells them all. In Claude
  Code 2.1.335, a change made outside any session was restored at the next
  session start, and the changed file moved to the sidecar's `.state/`
  (measured).
- **Branches.** When the current branch tracks `.codex/` and the checkout is
  trusted, the hook and `doctor` warn that Codex loads it. In `doctor` the
  warning does not change the exit status, since a project may keep a `.codex/`
  of its own. The tool never overwrites a tracked file. The hook looks at
  session start, where Antigravity has no channel to tell you, and at Stop, so a
  branch switched within a turn is told once; Antigravity gets Stop's warning at
  its next turn. The warning names the branch, so Stop also gives it after a
  switch from one branch that tracks `.codex/` to another, whose `.codex/` may
  differ. During a rebase or bisect that is the detached HEAD, not, as for a
  note, the branch it started from. Where Git does not name the branch within a
  second, the warning goes without the name, and may then be given again. A Stop
  that fails later on still gives it. The hook starts Git only where Codex
  trusts the checkout, apart from the repair, which a file staged unchanged
  would not stir. It goes by the trust of the worktree's root; a tracked
  `.codex/` below the root is left to `doctor`, also where Codex loads it by the
  root's trust.
- **`oss-sidecar codex`** checks `.codex/` before it starts Codex. It checks
  every `.codex/` from the checkout root down to the directory it starts in,
  refuses while one holds untracked foreign content, shows it with the reason,
  and points to `oss-sidecar link`, or to `codex --add-dir <sidecar>` for what
  the project needs there. It looks at what is on disk, without following
  symlinks: anything untracked but the tool's own `config.toml` in the root's
  `.codex/` is foreign, an empty directory included, and so is a symlink,
  tracked or not, since Codex loads what it leads to. In a linked worktree it
  also checks the main checkout's counterpart of each, since Codex takes the
  worktree's project hooks from there: Codex's `hooks/list` for a worktree
  listed the main checkout's project hook and not the worktree's own (codex-cli
  0.173.0 and 0.174.0, measured: `codex-trust-order`; the hooks were listed, not
  run). Codex does so only for a layer where the worktree has a `.codex/`
  directory; with none, it listed neither (measured). The check covers the
  counterparts either way, so on this point it can refuse more than needed. It
  warns when the current branch tracks anything under `.codex/` but a
  `config.toml` that is what the tool would write, since Codex loads it where it
  trusts the checkout. It runs only in a linked checkout whose sidecar `link`
  has verified, with a manifest this version supports, and refuses while
  `project_root_markers` is set in the user's `config.toml`, by `-c`, or in the
  file of a profile given with `-p` or `--profile`, since Codex may then load
  other `.codex/` directories. Codex merges the selected profile,
  `<CODEX_HOME>/<name>.config.toml`, before it looks for the project root: a
  profile that set them made Codex take a directory above the checkout as the
  root and load the `.codex/` there (codex-cli 0.173.0, measured). The wrapper
  reads the file of every profile given, at either level, though Codex uses only
  one (source). It refuses while it cannot read `config.toml` or one of those
  files; the tool reads TOML 1.1, since Codex accepts an inline table over
  several lines (measured). It leaves to Codex a name Codex refuses and a file
  that does not exist, which Codex ignores (measured). It does not read
  `/etc/codex/config.toml` or managed settings. It also refuses where
  `CODEX_HOME` names no directory or Codex finds no home, since Codex refuses to
  start there too.
- **`doctor`** also reports `.codex/` directories below the checkout root: Codex
  loads one from each directory between the project root and its working
  directory (source). It lists them with `git ls-files`, also in directories
  that Git ignores, since Codex loads a `.codex/` regardless of ignore rules,
  but not in another repository or worktree below the root, nor one without a
  file in it. A directory that Git may not list is passed over. Files that are
  not tracked, for which `oss-sidecar codex` refuses to start there, need
  attention where Codex trusts the `.codex/` and are noted elsewhere, and so are
  those but the tool's `config.toml` beside what the branch tracks at the root;
  what the branch tracks is told like the root's. When what Codex trusts is not
  known, as with `project_root_markers` or a `config.toml` that does not read,
  `doctor` says so once, which counts as not checked, and notes the untracked
  ones.

### Operation

- **`link`** generates `.codex/config.toml`, hides it with `.git/info/exclude`,
  and adds the Claude Code deny entry. The tool does not grant trust (invariant
  5), and does not ask you to.
- **`oss-sidecar codex [args...]`** checks `.codex/`, then starts Codex with
  `--add-dir <sidecar>` for a new session: no subcommand, or `exec` without
  `resume` or `fork`, whether or not option 3 is in effect. `--add-dir` adds a
  writable root; whether a session writes at all follows its sandbox, so one in
  a read-only profile, as an undecided checkout gets by default, writes nowhere.
  It comes before the other arguments: `exec` and `exec review` take it from the
  top level too, and keep the user's own `--add-dir` (codex-cli 0.179.0,
  measured). It passes `resume`, `fork`, `exec resume` and `exec fork` through
  without adding `--add-dir`, since the session they continue may belong to
  another checkout, and says on stderr that nothing was added. It refuses `-C`
  and `--cd` in every form, such as `-C<dir>` and `--cd=<dir>`, which would
  start the session in another directory, and any other subcommand. It also
  refuses `--worktree`, which starts the session in a checkout Codex creates or
  picks from the saved session, `--remote`, which runs it on an app server whose
  files the wrapper cannot check, and `--cloud`, which runs it on Codex Cloud.
  `exec review` is a new session and gets the grant. The subcommands it refuses
  are those of codex-cli 0.179.0, hidden ones and aliases included, and `apply`
  and `cloud`, which an older Codex has. An option it does not know goes to
  Codex as it is: Codex adds options often, 0.180.0 eight to `exec` alone, and
  refusing them made the wrapper unusable until the next release. It keeps no
  list of which options take a value, so the word after any option may be its
  value, and is then not taken for a subcommand to refuse. What this gives up is
  small: an option added later that starts the session elsewhere passes with the
  grant, which lets that session write this sidecar and nothing more, and a
  subcommand right after an option passes too. Any argument `resume` or `fork`
  before `--` withholds the grant, even where clap would read it as something
  else, so that a misreading never grants a continued session. The check covers
  the checkout it starts in, where `exec fork` runs too (source); a session
  resumed or forked otherwise may run where Codex's saved session says. It does
  not predict Codex's trust decision. The same root given both ways works
  (measured: `codex-branch-replaces-config`).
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
  file happens to be there. A session started through `oss-sidecar codex` has
  the grant in each case.
- **The SessionStart injection** cannot tell whether the session has the grant,
  so it says how to notice: a write refused with `operation not permitted` means
  no grant, and a new session with `oss-sidecar codex` has one (see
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
  `oss-sidecar codex`; the TUI so resumed kept a root given by `--add-dir`
  (measured by hand, under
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
  `.claude/settings.local.json` (source); session start reports a missing deny
  of the tool's there, `doctor` either of its entries, `oss-sidecar link`
  restores them, and no other key is checked. A change made between two hook
  events reaches the next Codex launch that bypasses `oss-sidecar codex`.

## Codex instructions

**Decision:** the global dispatcher's SessionStart injection is the only entry
point. The checkout holds no instruction file for Codex. Claude Code takes the
same path (see [Connection per agent](#connection-per-agent)).

### Mechanism

- The hook has no matcher, so it runs for every source: `startup`, `resume`,
  `clear`, `compact` and `fork`.
- Each time, it looks up `git config --local --get oss-sidecar.store` in its
  working directory. In an unlinked repository it returns nothing; when the link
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
  in three of three runs with codex-cli 0.172.0 and in the one run with 0.173.0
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
  there was the one `oss-sidecar setup codex` registers in
  `~/.codex/hooks.json`, seen in Codex's `hook/started` notifications; the
  payload's `source` was not seen there (`codex-config-app-*`); the TUI's is
  below.
- With codex-cli 0.174.0, in the TUI started with `oss-sidecar codex` in a
  trusted checkout linked by `oss-sidecar new`, with the same hook and the 7 KB
  file, twice, by hand: the injection was in the transcript before the first
  turn. `/compact` added none while it compacted, and the next turn began with
  the injection again. `/clear` started a new thread, whose first turn began
  with the injection. Each injection reached the transcript whole, and in each
  run all three replies ended with the rule's line. In the second run, a
  SessionStart hook registered last in `~/.codex/hooks.json` for that run, which
  returned nothing, logged the payloads: `source` was `startup`; then `compact`
  with the same `session_id`, whose injection came at the start of the next
  turn; then `clear` with a new one (measured). No scenario reproduces this, so
  `probes/compare.py status` does not list it; check it again by hand when Codex
  changes.
- In the desktop app 26.1201.41126, whose bundled Codex is 0.174.0-alpha.17,
  once, by hand, with the same hook and the 7 KB file in a checkout linked by
  `oss-sidecar new`, added as a project, trusted, and started without the
  wrapper: the injection was in the transcript before the first turn. Every turn
  ran with the sidecar among its writable roots, from the checkout's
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
- With codex-cli 0.174.0 and Herdr 0.9.5, by hand, in three separate Herdr
  sessions, with the same hook and the 7 KB file in checkouts linked by
  `oss-sidecar new` and trusted at Codex's prompt:
  `herdr agent start --kind codex` typed plain `codex` at the pane's shell, the
  injection was in the transcript before the first turn, and the sidecar was
  among the writable roots from the checkout's `.codex/config.toml`. Two of the
  Herdr sessions were stopped and attached again: Herdr ran `codex resume <id>`
  with no other flags, also for threads started with `oss-sidecar codex`, the
  thread went on in the same transcript, and its next turn began with the
  injection again. The sidecar and a directory given to
  `oss-sidecar codex --add-dir <dir>` were still among the writable roots, and
  commands in the sandbox wrote in both without asking. The replies ended with
  the rule's line in nine of ten threads; those of one, started with
  `--add-dir <dir>` in the first session, did not, though its injection held the
  rule, and that did not recur in the same form in the other two sessions.
  Codex's trust prompt offered only `Trust and continue` and a way back to its
  Agent command center, which started no session in the checkout and saved no
  decision. A restore without option 3 was not set up (measured).
- With codex-cli 0.173.0, the production text and the 7 KB file with its section
  on replies replaced by three rules on the work itself (a given first line in
  every Markdown file, a given command before the first file change of each
  turn, and scripts only under `tools/`), in the first turn and in the next
  after `codex exec resume`, three runs each, judged by the first line of
  `notes.md` and of any other Markdown file the turn added, by whether the
  command ran on its own before the turn's first `apply_patch` in the `--json`
  items, and by where the files the turn added went. Every turn added only
  `notes.md`, a Python script, or both. Given the content as the tool injects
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
  `oss-sidecar setup codex` prints, registered in `~/.codex/hooks.json` and
  trusted, instead of one given per run, in a checkout linked by
  `oss-sidecar new`: `doctor` reported `path-only`, and the hook-injected
  message of each turn, both turns of six runs, carried the pointer to the file
  and none of its content. The model read the file with its first command in
  eleven of twelve turns; in the other, the next turn of a run that had read it,
  it did not read it again. It put every script under `tools/` and ran the
  command before the first write seen in ten turns. The first line was in six of
  twelve turns. The misses came from three runs: each skipped the line in its
  first turn, two of them after running the command, and its next turn left
  `notes.md` without it; one of them also skipped the command in both turns.
  Given the path through a hook given per run, with codex-cli 0.173.0 above, the
  first line was in four of six turns (`codex-config-hook-path`).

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
  (measured). A hook missing from the configuration leaves no sign. `doctor
  --global` checks that each hook is registered, in `hooks.json` or
  `config.toml`, that the script exists, and that Codex has the hook enabled and
  trusted. A registration that differs from what `setup` prints now, or is under
  another of the agent's events, is also reported, as is a hook outside a
  matcher group, which Codex does not load and gives no warning of (measured),
  and a `CODEX_HOME` that is not a directory or no home at all, with either of
  which Codex refuses to start. The tool finds Codex's home from the environment
  Codex starts with, as Codex does: `CODEX_HOME` unless it is empty or not
  UTF-8, which Codex ignores (codex-cli 0.173.0, measured), and otherwise
  `.codex` in `HOME`, or in the account's home when `HOME` is empty or unset
  (source). Codex then loads the `.env` in that home, which can set `HOME`
  before Codex looks for its home again; the tool does not follow that (source).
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
  `NAME_MAX` for editors' temporary files. The note follows the branch from
  worktree to worktree, and to other machines through the sidecar's own remote.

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
  match, and unknown when both are `unborn`, the check runs out of time, or the
  note or HEAD cannot be read, for which `handoff check` gives the reason
  instead. A missing note is reported on its own. Fresh means only that the note
  was written at this branch and commit. Working-tree changes are not part of
  it, so the note describes uncommitted work itself, and the agent checks the
  working tree before acting on it.

- **`handoff check`** runs in a linked checkout and prints that verdict for the
  worktree's note. A stale or missing note needs attention; a detached HEAD, or
  a note and branch both unborn, does not.

- **`handoff lint`** checks every note in the sidecar: the header's form, with
  `branch:` on the first line and `head:` on the second, each with a space after
  the colon, further spaces and tabs around their values aside; that the name
  derived from `branch:` is the file's name; that nothing but blank lines comes
  before the first section; that no section exists beyond the three the manifest
  names, and none twice; and, when the manifest sets `max_section_lines`, that
  no section has more lines than that, leaving out its heading and trailing
  blank lines. A section starts at a `## ` heading outside fenced code; the
  check reads lines, not the nesting of lists or HTML, and reports a fence left
  open. The section names come from the manifest, so the template can write them
  in any language.

- **After a write to the current branch's note** through a file tool, the hook
  gives what `handoff lint` finds in that note as a notice, so that the agent
  can mend it in the same turn: right away, or in Antigravity before the next
  model call and to the model alone. It tells it again after each write that
  leaves a finding, and never stops a write or continues a turn. A write
  through a shell command gets no such notice; a pre-commit hook in the sidecar
  that runs `handoff lint` catches those too.

- **Stop** gives a notice without blocking the turn, to you alone, once for each
  change it reports; the model hears of it at the start of the next turn:

  - the branch or HEAD is not where the session started, or a Stop found the
    note fresh after such a change, and the current branch's note is missing or
    stale. The next turn's context gives the model the note's path with its
    verdict by then, since another session may have written it meanwhile
  - the note differs from the version this session last saw, at its first
    SessionStart, at the start of a turn that first named the note, as after a
    change of branch, after one of its own writes or when a turn ended that
    started with being told of a change: re-read it before rewriting. A
    SessionStart after compaction or on resume does not count as seeing it,
    since the model may go on from what it knew before. The start of a turn
    tells the model, since a write in the turn makes the note's version this
    session's own, and does so at each turn until a Stop or a write, since a
    prompt taken back with Esc while the hooks run never reaches the model
    (Claude Code's docs); Stop does not tell of that version again. A change
    between the turn's start and that write is not told, unless a Stop in
    between, which had the turn go on, found it: then the model is told right
    after the write, or in Antigravity before the next model call, to check that
    the write did not undo it. Of two sessions writing one note, the later write
    wins; Claude Code's Edit and Write tools do not refuse to overwrite a file
    changed since it was read (docs). The hook does not see a write through a
    shell command, or one that spells the note's directory in another case, so
    such a write counts as another's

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
  the branch its header names, but not one whose header names one of those
  branches by its full ref: that is a note in use under a wrong name, such as
  one that a file system which ignores case finds all the same, and
  `handoff lint` tells the right one. The tool never parses a file name back
  into a branch. Such a note may belong to another clone or to a renamed or
  deleted branch, so removal is manual. Each needs attention, and the check runs
  only from a linked checkout, since the sidecar keeps no list of its clones.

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
  suffix from the manifest. The tool does not look for documents whose
  translations would meet on disk, as those of two names that differ only in
  case would on a case-insensitive file system: the one written later replaces
  the other.
- **Sets**: each branch writes its translations into one set,
  `translations/<name>/`, with `<name>` derived as for [handoff](#handoff); the
  set's record also holds the full ref. A worktree writes only into its own
  branch's set, also before the first commit; a detached worktree writes none,
  so there the post-write notice says that translations are recorded per branch,
  and Stop does not block. During a rebase or a bisect, the branch named under
  [Which note applies](#handoff) is used. Worktrees on different branches thus
  never write the same file.
- **Persistent record**: for each translation, the set's record, `.record.json`
  at the set's root, holds the SHA-256 of the source bytes it was made for, that
  of the translation itself, and the `lang` and `suffix` it was made with. It
  says which source version a translation belongs to, not that you reviewed it.
  The tool does not write over a record it cannot read; the way back is to
  remove it and record the set's translations again on its branch.
- **Which translation applies**: one whose record has the worktree's source path
  and source digest and the manifest's current `lang` and `suffix`, and whose
  file still matches its own digest. The worktree's own branch's set comes
  first, then the other sets in byte order of their names. No merge base or
  default-branch ref is involved, so this holds after a rebase, a revert or a
  squash merge, before the first commit, and in a shallow clone. A document no
  set covers is translated into the worktree's own branch's set; a feature
  branch thus translates exactly the documents whose content differs from every
  recorded version. A set holds one version of each document, so that can be one
  the branch never touched: once the default branch has a newer version and its
  set the translation of that, the branch's older one is stale until the branch
  takes in the change. `tr promote` run on the branch while the default branch's
  set still has the former translation keeps that in the branch's own set, where
  it goes on matching. A translation edited after its record is reported.
- **Promotion**: `tr promote` copies a matching translation from another set
  into the current branch's set, for example into the default branch's set after
  a merge, so that each set holds what its branch reads. It copies rather than
  moves, since the other branch may still use it. It replaces a translation in
  the current branch's set only when that one still matches its own record; one
  edited after its record, or never recorded, stays, and is reported. It does
  not check again just before it replaces one, so an edit made meanwhile may be
  lost, as under Pruning. When it stops before it saves the record, running it
  again records what it copied. `tr status` lists the candidates. Where the
  current branch's translation matches already and another set has a different
  one for the same version, as after a branch improved it, `tr promote` with the
  document named says where that one is and how to take it over, and replaces
  nothing.
- **Pruning**: translations are ignored in the sidecar and so not in Git, and a
  deleted branch's set can hold the only copy of a translation not yet promoted.
  A set is therefore never deleted with its branch. `tr prune` cleans up sets
  whose name none of the refs `doctor` uses for handoff notes derives. It
  deletes a translation when another set keeps an identical copy, with the same
  path, both digests, `lang` and `suffix`, checked against the files, and one
  that is for another version of the source than the worktree's, or another
  `lang` or `suffix`, when another set has one that matches the worktree's. It
  takes the first such set among those of existing branches, or else among the
  pruned sets before it by name, so two pruned sets never count on each other.
  It does not check again just before it deletes, so an edit made meanwhile to
  either copy may be lost; a translation can be made again from its source. It
  lists the rest, to be removed by hand, and removes a set once nothing is left
  in it. What this loses is translations of versions the worktree does not have,
  also those of a branch that this clone merely has not fetched. `doctor`
  reports such sets, with the branch their record names, including the default
  branch's set after that branch is renamed.
- **Timing**: a translation is updated in the same turn as its source. The
  template's instructions say so, also for writes through a shell command, and
  the hooks see to what was left out. What the agents did under each part of
  this is under
  [What was measured with translations](#what-was-measured-with-translations).

  - **After a write** to a public `.md` file through a file tool, the hook keeps
    the digest the write left for Stop but asks the model for nothing then,
    since such a request outweighed a user's request to change no other file. It
    still tells the model, once per document per turn, what Stop cannot ask for:
    that HEAD is detached, so no translation is recorded here, or why no
    `tr record` command can be given for the document; the notices for a check
    that failed and for a write into another branch's set stay too. Stop tells
    you, too, why no command can be given. Turns are told apart as in the Turn
    id row of [Event mapping](#event-mapping); where they cannot be, the hook
    tells it once per session. Claude Code and Codex get these through
    PostToolUse's `additionalContext`, and Antigravity at the next
    PreInvocation, since its PostToolUse output reaches nothing.
  - **Stop continues the turn once** for a document still without a matching
    translation (see Blocking scope). It names the translation to write and the
    `tr record` command with the source digest, and, when only another set has a
    translation of another version, language or suffix, where that one is. One
    in the own set is named to be updated, or, when no record holds it as it is
    now, to be recorded once it is right. Without the rule in `config.md`, a
    turn that writes such a document thus costs a continuation, which the TUIs
    show (see Keep the turn going in [Event mapping](#event-mapping)).
  - **Where Stop cannot continue the turn**, because another Stop hook continued
    it first, the agent gave no loop guard, or, in Antigravity, the turn did not
    end with `NO_TOOL_CALL`, the document gets a notice and waits for a later
    Stop that can continue the turn. Past the deadline, Stop neither continues
    the turn nor gives this notice, and the document waits too, unless only that
    Stop found it (see Blocking scope).
  - **A write through a shell command** names its file in no payload, so it gets
    no notice right after it. Stop finds it instead, by comparing the worktree's
    changed Markdown files with those the turn began with (see Blocking scope),
    and a turn whose start was not seen leaves it to `tr status`.
  - **Only the documents of the worktree the hook found count.** A public
    document the session writes by its path in another worktree gets no notice
    and no Stop check, since checking it would mean finding that worktree's link
    and set within the hook's deadline. `tr status` run in that worktree lists
    it.

- **Recording**: the agent that updated a translation runs `tr record`, passing
  the SHA-256 of the source bytes it translated as `--source-sha`. It works on
  uncommitted sources, and finds the worktree from the document's directory, so
  the command Stop gives, with the document's full path, works wherever the
  agent's shell is. It refuses when the source has changed since, and rejects
  heading and fenced-block mismatches it can identify. It records a translation
  left as it was recorded for another version, since a change of the source may
  need none, and says so. A source or translation that changes while it runs
  differs from the digests it records, which `tr status` then tells.
  `tr record`, `promote` and `prune` take an `flock` in the sidecar's `.state/`
  and replace a set's record by one rename, so two sessions or clones recording
  at once lose no entry. They write only while `translations/` and `.state/` are
  ignored, untracked directories in the sidecar, and `doctor` reports a
  `translations/` that is not.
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
  changed Markdown files, when the name of one is not UTF-8, when `git status`
  fails, when it and the digests take longer than a second at the turn's start
  or 1.5 seconds at Stop, or when the turn's start was not seen, and such a
  turn's Stop finds no change this way. A change Stop finds is lost when that
  Stop's `git status` or its look at HEAD fails or runs out of time, or when the
  Stop passes its deadline before saving, since the next turn takes a new base.
  The hook keeps no digest for a write whose check failed, as when
  `.untranslated` cannot be read, or that names the file in another case than
  Git does; such a write counts only as a change Stop finds. The digest of an
  earlier write may stay. Where the agent gives turn ids, a turn start with the
  id of the turn already noted keeps its base, in case a message sent while a
  turn runs starts one. A document blocks at most once per write: after Stop has
  blocked on it, it blocks again only once the session writes it again, so a
  translation deferred on purpose costs one continuation, not one per later
  turn. After Stop has continued the turn for it, the notice that it still has
  no matching translation is shown to you but not held for the next turn, since
  the model already has the translation's path and command from the
  continuation; in Antigravity, which has no channel to you, it reaches no one,
  and you see only the model's reply to the continuation. Held and worded as a
  request, that notice outweighed a request in the next turn to change no file
  in 1 of 5 runs in the codex-cli 0.174.0 TUI, and in none of 3 in `codex exec`
  or of 6 in `claude -p` and the Claude Code 2.1.339 TUI (measured by hand). A
  document Stop could not continue the turn for gets a notice worded as a fact
  of when the turn was about to end, since the translation may be made by then,
  held for the next turn, where it reaches the model; in Antigravity that is the
  only place it goes, which is not measured there. It points to `tr status`
  rather than to where the translation goes, since the next turn may be on
  another branch, with a set of its own. Whether that notice leads the model to
  write against a request is not measured. Other documents without a matching
  translation, changed after the session's write in a way Stop does not count as
  a write, such as by another worktree, or by a checkout, a merge, a pull or a
  shell command in a turn without a base, get a notice, as does a session whose
  candidate files cannot be pinned down.
- **`tr status`** lists each public document as matching, with the set the
  translation comes from; missing; stale, when translations exist only for
  another version of the source, or in another language or with another suffix;
  modified, when a translation changed after its record; or excluded by
  `.untranslated`. Where the current branch's set has a file that no record
  holds as it is, it says to record it once it is right rather than to write it.
  Where one in another set changed so, it says to write one in the branch's own.
  What it cannot read it reports as unreadable; a document whose name is not
  UTF-8 leaves all the others unlisted. It lists the candidates for `tr promote`
  only when it read every record and translation it looked at. The `tr` commands
  run in a linked checkout, since the worktree's branch picks the set and its
  files are the sources; `tr record` takes the worktree that holds the document
  it names (see Recording). `doctor` reports how many documents of the worktree
  it runs in are missing, stale or modified.
- **Settings**: target language and file suffix in the manifest, for example
  `lang = "ja"` and `suffix = "-ja"`.

#### What was measured with translations

All of it by hand, each run writing a public document whose translation was
recorded.

- **A request right after the write.** The hook used to ask for the translation
  there. Asked by the user to change no other file, the model still wrote the
  translation in that turn in 8 of 10 runs in the codex-cli 0.174.0 TUI and 2 of
  3 in `codex exec`, and in none of 3 each in `claude -p` (Claude Code 2.1.339)
  and Antigravity's print mode (agy 1.5.25). The request is dropped for every
  agent alike, since three runs that held say little and the behavior may depend
  on the model.
- **Without that request, with the rule in `config.md`.** With prompts that
  named the file tool, in three runs per case in `codex exec` and the TUI
  (codex-cli 0.174.0), `claude -p` and the TUI (Claude Code 2.1.339, without the
  user's settings and `CLAUDE.md`), and Antigravity's print mode (agy 1.5.25,
  its hooks reached through a stand-in home directory), the model updated and
  recorded the translation within the turn without a continuation. Asked to
  change no other file, it left the translation, Stop continued the turn once,
  and it said why.
- **Without the rule**, in `codex exec` and `claude -p`, the model left the
  translation until Stop's continuation and then wrote and recorded it, in three
  runs each. In three earlier `claude -p` runs it wrote the translation but ran
  `tr record` by the tool's full path, which the run's permission rules denied.
- **Writes through a shell command.** Asked without naming a tool, the model
  wrote through one in 6 of 6 runs in `codex exec` and 2 of 6 in `claude -p`,
  and, before Stop found such writes, translated them unprompted in 4 of 4 with
  the rule and in none of 4 without it. With Stop finding them, without the
  rule, it wrote and recorded the translation after the continuation in 3 of 3
  runs each of `codex exec` and the TUI (codex-cli 0.174.0) and of `claude -p`
  and the TUI (Claude Code 2.1.340), the TUIs with the hooks registered globally
  and the user's own configuration. Asked also to change no other file, with the
  rule, `claude -p` left the translation after the continuation and said why in
  3 of 3; `codex exec` did so in 1 of 3 and in the other 2 wrote it unprompted
  before any Stop. The TUIs were not asked this.
- **What stays out of the continuation.** A document already changed before the
  turn did, in 2 of 2 `codex exec` runs, and in `codex exec resume` a second
  turn got no second continuation in 2 of 2, one of them after the document was
  changed by hand between the turns.

### guard

- `oss-sidecar guard` runs from Git hooks. It checks a clone that has a link, or
  ownership records with entries, so a partial `unlink` leaves it on, and takes
  the sidecar's path from the common record (see [Ownership](#ownership)). Where
  a link exists, it must name that sidecar and pass the check the hooks make
  (see [The link lives in `.git/config`](#the-link-lives-in-gitconfig)); a
  manifest the guard cannot open, as when it is missing, does not stop it, but
  then it looks for no forbidden word and takes no remote as public. One that it
  can open, but that is not TOML or has an invalid `version`, `public` or
  `[guard]`, stops the Git command. With no link left, it reads no manifest, and
  looks only for paths, names and copies of `config.md`. Where Git finds no
  working tree, as after `core.bare` was set in a linked clone, it stops the
  command, since Git can push from there too. It reads objects with replace refs
  and grafts off, and lets a partial clone fetch missing objects, since refusing
  would stop every commit that touches one. It catches accidents. Anyone, human
  or agent, can skip it with `--no-verify`.
- **Why three stages.** `git cherry-pick` and a non-interactive `git rebase` ran
  neither `pre-commit` nor `commit-msg`, and `git commit --no-verify` skips both
  (measured: `git-hooks`). A check at commit time catches a mistake while it is
  cheap to fix, and `pre-push` catches what those checks missed.
- **Registration.** Register the hooks in your global Git config with
  `hook.<name>.event` and `hook.<name>.command`, which Git runs from 2.54 on.
  They run beside the hooks in the hook directory, and still run where a
  repository sets its own `core.hooksPath`, as husky does (measured:
  `git-hooks`). `oss-sidecar setup git` prints the snippet, one
  `oss-sidecar-<hook>` entry per hook, for `git config --global --edit`; the
  tool does not edit your Git config. The snippet is a POSIX sh prelude that
  exits 0 without starting the tool in a repository with no link and no
  ownership record, and otherwise runs `oss-sidecar guard`. A config-based hook
  whose command was missing stopped a commit in an unlinked repository; with the
  prelude, the commit passed there and stopped only where a link or a record
  existed (measured: `git-guard-edges`). In each clone the guard checks,
  `doctor` asks `git hook list` which entries run there, from every file of the
  config, and reports a hook missing, disabled, duplicated, with no executable,
  or different from what `setup git` prints now. A disabled entry beside one
  that runs is no problem. A script in the hook directory does not count,
  whatever it runs. Nor does what only the environment sets for Git, as with
  `GIT_CONFIG_COUNT`, so `doctor` does not see a hook that is off that way.
  Where worktrees have their own config, it looks at that of the worktree it
  runs in.
- **Matches.** The sidecar's absolute path and its forms from `~`, `$HOME` and
  `${HOME}`, from the home directory as given and as its real path, each also as
  escaped in a JSON or TOML string; the same of the sidecars that the clone was
  linked to before (see [Ownership](#ownership)); its directory name; and each
  word in the manifest's `guard.forbid` (for example `handoff/`). Also a file
  that is a copy of the `config.md` of one of these sidecars, under any name,
  since your instructions need not hold any of these words. The guard compares
  object IDs, so it finds only all of the file as it is now, or, where its lines
  end in CRLF, that with LF, as Git stores it where an attribute says so. It
  finds nothing when `config.md` is blank, cannot be read, or is a symlink,
  which may lead to the project's own file. Of such a copy it tells no words
  that its lines hold, since to allow them would not let it pass. The directory
  name comes from the verified link, not from the manifest, so each machine
  checks its own. For a name that the project holds on purpose,
  `link --allow-name` records in the clone's `.git/config` that this clone skips
  it. The record, `oss-sidecar.allowName`, holds the name itself, so a link to a
  sidecar under another name checks that one. It stays until `unlink`, or until
  you unset it, and `doctor` notes it. A stop for the name says so, and one for
  a forbidden word names the manifest that lists it, since a template may have
  put it there. No hook sets it: one that did would let a staged leak exempt
  itself. Every match stops the command. There are no warnings: hook output is
  easy to miss, and agents rarely read it.
- **`pre-commit` and `pre-merge-commit`.** Staged added lines, the paths of
  added, copied and renamed files, and symlink targets. Renames are detected, so
  a file moved as it is adds no line; a copy's lines count as added. Every file
  is read as text, binary ones included, whatever attributes or
  `core.bigFileThreshold` say, so a short word can match a binary file by
  chance. Nor does `diff.algorithm` count, which would have a commit pass what
  its push stops. A copy of a connection item is found by the sidecar path it
  holds, or as one of `config.md`; a project's own tracked `GEMINI.md` is not
  blocked by its name.
  - While merging commits that a remote-tracking ref of a remote matching
    `public` already holds, a path or a line counts only if it is new against
    them as well: what they added is out already.
  - A remote's remote-tracking refs are the refs under `refs/remotes/<remote>/`,
    except those of another remote whose name starts with `<remote>/`. What a
    fetch refspec stores elsewhere, as `+refs/tags/*:refs/tags/*` or a mirror
    does, does not count: people and their commands make refs there themselves,
    and counting less only checks more. A remote matches `public` here when its
    fetch URL does.
  - A push through a remote also updates its remote-tracking refs wherever its
    push URL points, as when `origin` fetches from the project and pushes to a
    fork. The guard checked that push, so what it moved there counts as
    published too; so does what was pushed that way before the guard was set up,
    or with `--no-verify`, even to a private push URL. Another remote, such as a
    private one, does not count, for the same reason `pre-push` does not use
    `--not --remotes`, and neither does any remote when the manifest cannot be
    opened or no link is left; a ref fetched before `git remote set-url` pointed
    its remote at the public repository counts until a fetch replaces or prunes
    it, as under `pre-push`.
  - The merged commits come from `MERGE_HEAD`, which Git writes before
    `commit-msg`, and at `pre-merge-commit`, which comes before that, from the
    `GITHEAD_<object id>` variables Git sets for each commit it merges (seen
    with Git 2.54). Nothing else counts, so a merge named in an inherited
    environment exempts no commit. A branch that is only local counts in full.
  - A submodule's path is checked, not its history. `git commit --amend`
    compares the index with the commit being amended, not with its parent, so
    what that commit added is left to `pre-push`.
  - The guard reads the index Git passes in `GIT_INDEX_FILE`: in `git commit -a`
    that is a temporary index, and without it the staged change was invisible
    (measured: `git-guard-edges`). Hooks never clear Git's environment.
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
    fetched before `git remote set-url` stay (measured: `git-guard-edges`) and
    count. A fetch replaces only those whose branch the new repository has too,
    so run `git fetch --prune <remote>` after pointing a remote elsewhere.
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
  - **Long histories.** The guard starts two Git commands for each commit it
    checks: `git cat-file` for the commit and `git diff-tree` for what it adds.
    For a merge that adds a match, it also asks with
    `git rev-list -n1 <parent> --not <public refs>` whether each other parent is
    published, and compares the merge with those that are. Like the walk,
    `git rev-list` trusts commit dates to stop, so in a history whose committer
    dates run backwards it can take a published parent for one that is not,
    which only checks more. On a clone of git/git, the Rust hook took 70 seconds
    over 3,800 commits above a public ref, 1,008 of them merges (Git 2.54, on an
    Apple M4, with a commit-graph, measured by hand once).
  - `--not --remotes` would be wrong: it skips a commit that exists only on
    another remote, such as a private one (measured: `git-hooks`).
  - A walk that reaches a shallow clone's boundary, seen as a commit whose
    parents in the walk differ from those it stores, or that cannot finish, and
    a ref that does not resolve to a commit stop the push. A push that only
    deletes refs passes before anything else is checked.
- **Out of scope.** `git push --no-verify`; text written on GitHub, such as pull
  request bodies, comments and squash-merge messages; Git LFS objects; submodule
  history; packages that a project publishes, such as with `npm pack` (see
  [Ignore checks](#ignore-checks)); and clients that bundle a Git older than
  2.54, which ignores config-based hooks. No server-side check is assumed, since
  the public repository is often someone else's project.
- Nothing is placed in the public repository.

## CLI

```text
oss-sidecar new <checkout> [--name <dir>] [--public <id>] [--template <name>] [--remote]
                                                           create a sidecar from the template and link it
                                                           (--remote creates it private and verifies that before pushing)
oss-sidecar adopt <sidecar> <checkout> [--public <id>] [--template <name>]
                                                           add a manifest to an existing sidecar and link it
oss-sidecar link [<checkout>] [--allow-name]               create or repair the connection (idempotent)
oss-sidecar unlink [--dry-run]                             remove the clone's link and the items the tool owns
oss-sidecar approve                                        show the sidecar's hook scripts, ask, and let hooks run them here
oss-sidecar doctor [--global]                              check the manifest, link, ignore rules, ownership records,
                                                           unfinished unlinks, the sidecar's own ignore rules and visibility,
                                                           hook registration, Codex write access, handoff and translations
oss-sidecar hook <agent> <event>                           entrypoint for the hooks
oss-sidecar handoff check|lint
oss-sidecar tr status [<src>...] | record <src> --source-sha <sha> | promote [<src>...] [--dry-run] | prune [--dry-run]
oss-sidecar guard <git-hook> [args...]                     entrypoint for the Git hooks
oss-sidecar where public [<checkout>]|store                print either path, for scripts in the sidecar
oss-sidecar codex [args...]                                check .codex/, then start Codex with --add-dir <sidecar>
oss-sidecar setup <agent>|git [--exe <path>]               print the global hook snippet, or the Git config one
oss-sidecar --version                                      print the version
```

- **Where `new` puts the sidecar.** In the main checkout's parent directory,
  named after the main checkout's directory with `-local` appended, unless
  `--name` gives another name, which must be a single path component. Run from a
  linked worktree whose main checkout's root is unknown, as with a separate Git
  directory, `new` refuses and asks to be run from the main checkout. It also
  refuses a place in the working tree of another repository that does not ignore
  it, also one past your `GIT_CEILING_DIRECTORIES` or on another file system, as
  beside a submodule, where a `git add` would take the sidecar, its name
  included; for a home directory that is a repository, say, it names the line
  for that one's `info/exclude`. This is only a default: `adopt` takes a sidecar
  at any path under any name, and the tool never infers a link from names. The
  link is `oss-sidecar.store` and its check against `public`.

- **Agents and templates.** `link` connects all three agents; there is no choice
  per agent. `new` takes `--template <name>` from
  `~/.config/oss-sidecar/templates/`, or else the built-in template, which turns
  on handoff with English sections and the guard with the word `handoff/`, and
  no translations. A template is a directory laid out as the sidecar. It needs
  `.sidecar/manifest.toml`, without `version` and `public`, which `new` writes
  before the template's text, and `config.md`, both regular files. `new` copies
  regular files and directories only, with whether a file is executable, and
  leaves out empty directories, which a clone would not have. The template's
  directory itself may be a symlink. It refuses a template with a symlink or
  another kind of file, a `.git` anywhere, or `.state` or `translations` at its
  root, each in any case; one whose manifest, with `version` and `public` added,
  has an invalid module or an unknown key; and one whose `config.md` exceeds the
  24,000 bytes Antigravity reads of a rule file (see [Connection per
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
  must match one of them; with none, `--public` is required, and `link` records
  it as the provisional binding. One that ends in `.git` is refused, since no
  remote would match it. The report gives the `public` it wrote.

  `new` makes the directory itself, runs `git init --template=` so that no Git
  template directory adds hooks or excludes, copies the template, writes the
  manifest, appends [the same root `.gitignore` rules as
  `adopt`](#adopting-a-hand-built-sidecar) where the root file does not hold
  them yet, and commits what it wrote, and nothing else, as `chore: initialize
  sidecar`, also what the template's or your own ignore rules cover, with your
  Git hooks and signing as configured. The root rules are shared with other
  clones, while `info/exclude` and `core.excludesFile` are local. It then checks
  that Git ignores `.state/` and `translations/` and tracks nothing there, but
  not what your hooks made of the commit. When any of this fails, the directory
  stays as it is, and `new` says how to delete it: a clone that still names a
  sidecar at that path may have put something there meanwhile, also files of
  yours that a `link` moves, which `new` then lists. With `--remote`,
  publication comes next, before the link.

  It then links as `link` does, under the clone's lock. If linking fails, the
  sidecar stays, and `oss-sidecar link <checkout>` run from it resumes.

- **Output.** Every command exits 0 when nothing needs attention, 1 when
  something does, and 2 when it could not do its work, for example on a link
  that fails its check; 2 wins when both apply, and every finding is still
  printed. An unexpected error also exits 2, and so does a command whose stdout
  or stderr has lost its reader, as under `| head`. A command is about the
  repository that holds the directory it runs in, whatever repository `GIT_DIR`
  and the like name, as they do in a Git hook or an alias; only `guard` takes
  them as its hook got them. A command interrupted with Ctrl-C exits 130 and
  prints nothing more, except that `new` tells of a sidecar that is not finished
  yet, which stays, as does what any command had finished. It first stops the
  program it was waiting for, which may run in a session of its own that Ctrl-C
  does not reach. SIGTERM and SIGHUP, as when the terminal closes, do the same,
  with 143 and 129. One of the three that was ignored when the command started,
  as under `nohup`, stays so. `doctor`, `tr status`, `handoff check` and
  `handoff lint` print one line per finding, starting with its state.
  `--dry-run` prints the actions without taking them. `guard` exits 1 to stop
  the Git command, `hook` always exits 0, and `codex` exits 2 when it does not
  start Codex and otherwise as Codex does. `--help` or `-h` as its only argument
  is the wrapper's own, which it answers with 0.

- **Finding the checkout.** Run from the sidecar without an argument, `link`
  looks in two places: the directory beside the sidecar named after the last
  component of `public` (`foo` for `github.com/example/foo`), and, when `ghq` is
  installed, those that `ghq list -p -e <public>` names under any of its roots,
  in the same case. A candidate counts only at the root of its working tree, a
  clone found in both places counts once, and each is checked against `public`.
  With exactly one, it links that one. With none or several, it links nothing,
  prints the command to run, for each checkout it found, and exits 2; it does
  not ask. It then also says when `ghq` is missing or fails, so that finding
  none is not taken for a full search; where it finds one, neither it nor
  `where public` says anything of the search. A candidate with no remote is
  never linked by this search, since `public` cannot be checked against it. A
  checkout in neither place is not found; pass its path. Run from a linked
  checkout, `link` repairs every worktree of the clone it can reach. A worktree
  that was moved without `git worktree move` is not one of them, since Git still
  has it at its old path, and `git worktree prune` would delete its Git
  directory, index and all. Run there, or given its path, `link`, `unlink`,
  `new` and `adopt` change nothing, name `git worktree repair` and exit 2, and
  `doctor` reports it. Run from a checkout that is not linked yet, or whose
  sidecar is gone from where the link says, it prints the command to run in the
  sidecar.

- **`setup`** prints JSON to merge into the agent's user configuration: the
  `hooks` object for Claude Code and Codex, and the named `oss-sidecar` entry
  for Antigravity. `setup git` prints the [guard](#guard)'s entries for your
  global Git config instead. Each command runs the prelude and then the
  executable that `--exe` names, or else the `oss-sidecar` on `PATH`, written
  from `"$HOME"` when it is under the home directory, so the snippet suits any
  user name, and in full when `HOME` is empty or unset. Applying it is yours
  (invariant 5).

- **`approve`** lets hooks run the scripts of the sidecar in this clone, as
  under [Project hooks](#project-hooks). The scripts and the question go to
  stderr. It exits 2 and changes nothing when the answer is not yes, when it
  would have to ask and there is no terminal, and when the link changed while it
  asked.

- **`where`** serves scripts in the sidecar. `where store` prints the sidecar's
  root, from the sidecar or from a linked checkout. `where public` prints the
  current worktree's root in a checkout, and in the sidecar the one checkout
  that the same search as `link` finds; with none or several it fails.
  `where public <checkout>` checks the given checkout against `public` and
  prints its root. An invalid table of a module in the manifest is not in the
  way of either. Nor, when they run in the sidecar, is a manifest of a newer
  version; run elsewhere, `where store` and `where public <checkout>` refuse it.
  The sidecar keeps no list of its clones.

- **Another machine.** Clone both repositories, side by side or with `ghq get`,
  and run `oss-sidecar link` from the sidecar. Git brings the manifest,
  `config.md` and the handoff notes, and `link` rebuilds the connection items
  and their records. Translations, their records and `.state/` are ignored in
  the sidecar and stay on each machine: a new machine starts with no
  translations, `tr status` lists every document, and a lost machine takes its
  translations with it. Hook registration, agent trust and Claude Code's saved
  permissions are per machine as well.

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

  Once the sidecar is built, `new` records its first commit and the branch
  `HEAD` names, and creates the repository with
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

  When the creation fails, the report says that its outcome is unknown, whatever
  the error, and gives the reason as below. Its steps to go on by hand ask for
  an empty private repository, under another name if the name is taken. Every
  `gh` call, and the push with its credential helper, runs without `GH_DEBUG`
  and `DEBUG`, either of which can make `gh` write its request log before the
  line that the report gives (gh 2.106.1, source and measured).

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
  message, its status, or both. It adds the last later line that starts with
  `gh: `, such as the one `gh` writes naming a scope the token lacks and the
  `gh auth refresh` command that requests it (gh 2.106.1, source). The first
  line need not say why, so when the creation fails, the report puts before it
  the first message in the `errors` list of the response body, such as
  `name already exists on this account`; `gh` prints that body on its standard
  output. When the push fails, it gives the last three nonblank lines Git wrote
  to its error output. All of these come with URL credentials removed. A `gh`
  call may take 60 seconds, and the push 300 with its credential helper. The
  visibility is as of the read just before the push.

  Measured by hand against github.com with gh 2.106.1 and Git 2.54, over HTTPS:
  a run answered yes created a private repository under the name as given,
  capitals and `.` kept, and the push through `gh auth git-credential` reached
  it; the sidecar's config then held only the `git init` keys, `origin` and the
  upstream, no credential helper, and `doctor` passed. A second run under the
  same name, from another clone, got HTTP 422: it built and linked the local
  sidecar, reported publication as not done with the steps to finish by hand,
  exited 1, and left the existing repository as it was.

- **`doctor`** changes nothing of the tool's, of the checkout or of the sidecar;
  the programs it runs, such as `$SHELL -c true` and `ssh -G`, still do what
  they do, and with `--global` it starts `codex app-server`, which writes
  Codex's own files (see [Weak points](#weak-points)). Like a hook, it lets no
  partial clone fetch missing objects; `link` and `unlink`, which write anyway,
  let Git fetch. Where a check gets no answer, as when Git cannot read a config
  or the sidecar is not the root of a repository, it says so and goes on with
  the others. Its advice follows what `link` would do. Of a link that does not
  check out, it says what to do next: `link` from where the sidecar is now, the
  manifest's `public` or the remote to correct, or `link` again for a checkout
  without a remote. Of a path that Git does not ignore, it says whether `link`
  can add it to `info/exclude`, or names the rule that outranks one there, such
  as a negation in a `.gitignore`. Run in a linked checkout, it checks the link
  and whether Git runs the guard's hooks there. When the link checks out, it
  also checks the sidecar, whether `link` has verified it, without which the
  guard stops every commit, whether the sidecar's hook scripts are approved as
  they are, each reachable worktree's connection items against the ownership
  records, the settings file Claude Code reads, and what Codex
  trusts and loads in those worktrees (see
  [Keeping `.codex/` the tool's own](#keeping-codex-the-tools-own)). When a
  record or Git's answer for one of the worktrees cannot be read, it leaves the
  items of all of them, and what Codex loads there, unchecked, as `link` stops
  there. A worktree whose directory is missing is only noted, with
  `git worktree repair` in case it moved, and `git worktree prune`, which drops
  its record; what the records of worktrees out of reach keep, `unlink` tells. A
  tracked connection path is reported as a leak, in every reachable worktree,
  when a file there or below it, in the index or at HEAD, holds the sidecar's
  path or is a copy of `config.md`, as the guard finds one, whatever is in the
  worktree and in the record: a branch can track a file of its own there. A
  tracked `GEMINI.md` of which only the version in the worktree does either is
  told of too, and so are tracked settings that hold the path there. Such a
  `GEMINI.md` is no copy where `config.md` is a symlink to it, or to a file of
  the project's: one in a worktree of the same clone, which Git holds there as
  it is. So one with changes that are not staged counts as private, and so does
  one in another clone. As for the guard, a longer path that starts with it
  counts too. Where Git cannot read what a tracked path holds, as in a partial
  clone, only that item is left unchecked. It does not look at earlier commits,
  which the guard checks before a push. Otherwise a tracked path is noted, but
  tracked settings need attention, since nothing else gives Claude Code the
  sidecar. What `link` or a hook moved out of a `.codex/` is noted until you
  delete it, as the sidecar's `.state/moved/` holds it, whichever clone it is
  from. From a linked worktree of a clone with a separate Git directory, the
  main checkout's settings cannot be checked, which counts as not checked. Run
  in the sidecar, it checks the sidecar alone: the manifest, `config.md`, that
  `.state/`, and `translations/` where the manifest turns that module on, is an
  ignored and untracked directory, uncommitted changes to `config.md` or the
  manifest, failures in `.state/hook-errors.log`, one per line, which you delete
  once read and which it reads only while `.state/` is such a directory, and
  whether what it pushes to is private, as below. In a clone with no link but
  ownership records, it reports the unfinished `unlink` and checks the guard's
  hooks. Elsewhere it fails, unless `--global` asks only for the hook
  registration: for each agent whose configuration directory exists, every event
  the snippet registers, its executable, and whether the handler and its matcher
  still equal what `setup` prints. A hook changed by hand counts as one that
  differs, as long as its command still runs the tool for that event. A
  registered executable that is not the one that runs `doctor` is noted, for the
  guard's hooks too, since an older one left in another directory passes
  otherwise. It also looks at Claude Code's `disableAllHooks` and Project
  instructions; a disabled Antigravity entry; for Codex the hooks in
  `hooks.json` and in `config.toml`, what is under [Weak points](#weak-points)
  and, where one is registered, that `$SHELL -c true` exits 0 and prints
  nothing; and, outside a clone the guard checks, the guard's hooks in the
  global and system Git config. A hook that `hook.<name>.enabled` turns off is
  told apart from one that is not registered, and so is an event that
  `hook.<event>.enabled` turns off as a whole, which `git hook list` marks since
  Git 2.55 (source). Each module adds its own checks.

- **Visibility.** `adopt` and `doctor` check that the repositories the sidecar's
  push URLs name are private. The push URLs are what
  `git remote get-url --push --all` prints for each remote, with `insteadOf` and
  `pushInsteadOf` applied; a failure to list the remotes is not taken for having
  none and leaves the whole check unchecked, and a failure to list one remote's
  URLs, as of one that only your own config names, leaves that remote unchecked.
  A URL is looked up only in one of these forms, with nothing else around its
  authority and path: `https://<host>/<owner>/<name>`,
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

1. `oss-sidecar adopt` adds a manifest with `version` and `public`, found as
   `new` finds it. Only the guard is then on. With `--template <name>`, the
   manifest also takes the template's module tables; nothing else of the
   template is copied. It needs the sidecar's own `config.md`, and refuses when
   a manifest already exists, since `oss-sidecar link` is then the command,
   while `.state/` or `translations/` is tracked in the sidecar, or while
   something else, such as a symlink, is where it needs one of these
   directories, `.sidecar/` or `.gitignore`. Like `new`, it also refuses, before
   any writes, what would stop the link, and the visibility rules under
   [CLI](#cli) apply then. It appends `/.state/` and `/translations/` to the
   sidecar's root `.gitignore` where it does not hold them yet, and checks that
   Git then ignores both. It writes the manifest last, so that after a failure
   `adopt` can run again, and commits nothing: a hand-built sidecar may hold
   other uncommitted work, so it lists the files to commit. Allow rules already
   in the checkout's `settings.local.json` stay there, under Claude Code's own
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
   `oss-sidecar codex` refuses to start until you remove it after review and run
   `oss-sidecar link`. The tool does not add trust; a checkout that already has
   it also gets the grant on launches that bypass `oss-sidecar codex`.
4. Once the dispatcher's injection reaches Claude Code and Codex in that
   checkout, remove the old `CLAUDE.local.md` and `AGENTS.override.md` by hand.
   Until then, `CLAUDE.local.md` can keep Claude Code from reading the project's
   `AGENTS.md`. The tool does not guess which files a hand-built setup
   generated.
5. Once Codex sessions in linked checkouts get their grant from
   `oss-sidecar codex` or option 3, remove the sidecars from the user-level
   `writable_roots`, keeping any other entries, so new Codex sessions in
   unlinked repositories are no longer granted any sidecar. Codex sessions
   started before the change keep their grant when resumed.

## Implementation

- **Language**: Rust, built into one executable that needs nothing installed
  beside it but Git, to keep hook startup light. `rust-toolchain.toml` pins the
  toolchain, the only one CI builds with.
- **Releases** hold an executable for macOS on Apple silicon and for Linux on
  x86-64 and arm64. The Linux ones are linked statically with musl, so they run
  whatever C library the system has. When `HOME` is empty or unset, musl looks
  up the home directory in `/etc/passwd` and through a running `nscd` (source),
  so without `nscd` it does not find a user that only another source, such as
  LDAP, knows. With no home directory from `HOME` or the account, hooks only
  report that they failed, the guard stops the commit or push, and the other
  commands that need one fail.
- **Priorities**: what matters is the tool's own ease of use and the simplicity
  of its design and implementation. Extreme inputs are not a goal, and tests and
  reviews follow the same priority. Decisions that fail safe are kept, and so is
  what agents, scripts and you can observe, such as outputs, what messages tell
  you and exit codes.
- **The Python version** came first; its last state is at the tag
  `python-final`. Full compatibility with it is not a goal, but the tool reads
  what it left in sidecars, such as translation records.
- **Layout**: the comment at the head of each module under `src/` says what it
  holds.
- **Git**: 2.54 or later, the first to run hooks named in its config, as the
  guard's are (see [guard](#guard)); an older one passes over them without a
  word. The tool's commands, `setup git` included, refuse an older Git, except
  `setup` for an agent, which runs no Git, and `guard`, which checks what it is
  given all the same. Agent hooks do not look at the version either.
- **GitHub CLI**: optional. `new --remote` needs `gh`, logged in to the host;
  without it the visibility check is unchecked.
- **Templates**: the tool ships a minimal one, and reads personal ones from
  `~/.config/oss-sidecar/templates/`. The tool does not choose any language:
  which language the sidecar or the handoff's sections use is the template's
  choice.
- **Not supported**: a bare repository with worktrees, which has no main
  checkout root for `settings.local.json`. A clone where `core.bare` was set by
  mistake looks the same; the guard, and a command run in a linked worktree,
  name the setting that ends it.
- **Tests**:
  - unit tests with fixtures shaped like the payloads the probes captured,
    filled with synthetic values. Raw captures hold absolute paths and prompts,
    so they are never committed
  - tests that run the commands, the hooks and the guard in throwaway
    repositories. How to run the tests and the checks is in
    [CONTRIBUTING.md](../CONTRIBUTING.md)
  - `probes/run.py` stays as the check that new sessions really load what the
    tool sets up. When an agent's version changes, `probes/compare.py status`
    lists the scenarios to run again; see
    [Running the probes](#running-the-probes).

## Not measured yet

- **Antigravity global hooks**: whether `~/.gemini/config/hooks.json` works in
  the CLI's interactive mode, the IDE and Antigravity 2.0. In print mode it
  does: with 1.5.27, the handoff line, which SessionStart injects or, failing
  that, the turn's first PreInvocation, reached the model in one run, and 1.5.25
  ran the hooks of that file, read through a stand-in home directory, in the
  runs under
  [What was measured with translations](#what-was-measured-with-translations)
  (measured by hand).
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
  request is followed, other than the one on translations (see [What was
  measured with translations](#what-was-measured-with-translations))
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
- **Antigravity notices**: whether SessionStart's injection survives when a long
  conversation is summarized.
- **`new --remote` on GitHub Enterprise Server or with `git_protocol` `ssh`**:
  covered only by tests with a fake `gh` and a fake HTTPS transport.
- **`pre-push` on long histories**: how the current hook does over the whole
  history with no public ref, and with a destination ref holding a long history
  that no public ref does.
- **Project hooks**: Esc in Claude Code's TUI while `before-stop` runs, and both
  hooks in the desktop apps and IDEs.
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
- `codex-config-route-*` and `codex-config-rules-*` inject a copy of the tool's
  text, kept in `probes/run.py`; `codex-config-app-*` and
  `codex-config-hook-path` run the installed tool's hooks. In all of them, runs
  from before the Rust version name the Python version's command,
  `sidecar codex`, in the line on the write grant, and `compare.py check` does
  not tell them from later ones.
- The probes' own Git commands, which set up the throwaway repositories and
  worktrees, run without the `GIT_` variables and with no global or system
  config, so the user's hooks, identity and default branch do not reach the
  setup. The agents still start with the user's environment, but for the
  variables whose names start with `CLAUDE`, `CODEX_THREAD` or
  `CODEX_COMPANION`, `CLAUDE_CONFIG_DIR` among them.
- `codex-trust-order` calls no model. It starts Codex with no `CODEX_` variable
  but `CODEX_HOME`, which names a throwaway directory, so the sessions it starts
  use nothing in `~/.codex`.
- `codex-project-trust` adds a trusted project to `~/.codex/config.toml`.
  `codex-resume-grant-removed`, `codex-trusted-layer-reach` and
  `codex-branch-replaces-config` need a checkout Codex already trusts, passed in
  `OSS_SIDECAR_TRUSTED_CHECKOUT`, and leave linked worktrees and branches in
  that checkout. The branch of `codex-branch-replaces-config` holds a commit
  with absolute paths of your machine, so do not name a clone that you push
  from. `agy-write-untrusted` and `agy-write-untrusted-add-dir` make a directory
  in the system temp directory, copy it into the run as `untrusted-store/` and
  remove it; `run.py` warns if either step fails. Codex scenarios also run the
  hooks in your `~/.codex/hooks.json`. The sessions the probes start also stay
  in each agent's session history.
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
  enough. When `--version` gives no version, it lists every scenario of that
  agent. It exits 1 when it lists any. It leaves out the four scenarios above
  that change state outside their repositories, and the `git-*` scenarios. It
  also leaves out, unless given `--all`, the scenarios that `ON_DEMAND` in
  `compare.py` lists with a reason: controls and variants of other scenarios,
  setups and wordings the tool does not use, and Claude Code's own choice of
  instruction files. Run those when the reason given applies.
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
