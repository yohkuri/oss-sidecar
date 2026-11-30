# oss-sidecar design

- Status: draft. Implementation has started: `link`, `unlink`, `where`, `setup`, `doctor`, `guard`, `handoff` and `tr` exist, and `hook` handles SessionStart, the handoff's notices, and the translations' reminders and Stop's continuation; `new`, `adopt` and `codex` do not yet.
- Measured against: Claude Code 2.1.332, codex-cli 0.172.0, Antigravity CLI (`agy`) 1.5.18 and Git 2.54.0, on 2026-11-27 and 2026-11-28.

Claims about agent behavior carry their source:

- **measured (`scenario`)**: reproduced by `python3 probes/run.py --out <dir> <scenario>`. Most scenarios start fresh headless sessions in throwaway repositories; the `git-*` scenarios start no agent. Each reads the result from files on disk, hook logs, transcripts, or canary words in the reply. Some scenarios also change state outside their throwaway repositories; see [Running the probes](#running-the-probes).
- **source** or **docs**: read from the agent's source code or documentation, not measured.

## Goal

When you start a new open source project, `oss-sidecar` creates a private companion repository, the *sidecar*, and links it to the public repository. The sidecar holds what belongs to you rather than to the project:

- personal instructions for coding agents
- a handoff note that agents share between sessions
- translations of the public documentation
- measurements, drafts and other notes

When an agent works in the public checkout, it reads the sidecar and keeps the handoff and the translations up to date there.

The supported agents are Claude Code, Codex and Antigravity.

## Invariants

1. **The tool leaves no trace of the sidecar in the public repository.** It writes no tracked file there, and the only sidecar-related entries allowed in the public `.gitignore` are the local file names that the agents themselves define. Traces left by hand or by an agent are for the [guard](#guard) to catch, as a check against accidents, not a guarantee.
2. **Dependency runs one way, from the sidecar to the public repository.** The sidecar's manifest names the public repository by its remote. It tracks no machine-specific path.
3. **The tool changes only the connection items it created.** Before creating, replacing, moving or removing one, it checks in that worktree that the path is ignored and untracked. Content someone placed inside a directory the tool created is moved aside, never deleted. Anything else at a connection path is left alone (see [Ownership](#ownership)).
4. **Unlinked repositories are left alone.** There an agent hook reads only enough to find no link, and a Git hook exits 0 without starting the tool. In a linked repository, a hook that fails or runs out of time lets the agent go on, and holds it no longer than its deadline (see [Deadlines and failures](#deadlines-and-failures)).
5. **The tool never edits global agent configuration.** It prints the snippets to add, and you apply them, for example through your dotfiles manager.
6. **Nothing automatic widens a permission.** Every agent can write the sidecar, so hooks and self-repair never turn its content into a permission. They write only what the link itself implies, and entries that narrow a permission.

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

The design follows sidecars connected by hand before this tool existed. Each row is a problem such a setup showed, and the design's answer.

| Problem | What the design does |
| --- | --- |
| An `@` import of a file outside the project loads only after you approve it (docs). A `CLAUDE.local.md` symlinked to a file outside is read (measured in a headless session: `claude-local-preexisting`), but under Claude Code's default Project instructions setting it stops the project's `AGENTS.md` from loading (docs; measured: `claude-agents-md-user-settings`, `claude-agents-md-local-user-settings`) | No instruction file for Claude Code. It gets the paths from a SessionStart hook, as Codex does |
| Codex's `AGENTS.override.md` replaces the `AGENTS.md` in the same directory (source) | No override file. Codex gets its pointer from a SessionStart hook |
| Personal files kept inside the checkout. A nested repository shows to the outer one as an untracked directory, whatever its own `.gitignore` says, and `git add` records it as an embedded repository (docs). Tools that honor `.gitignore` but not `info/exclude` walk a symlinked directory. Encryption costs a key and a decryption step for files that are personal rather than secret | The sidecar is a sibling directory outside the checkout |
| A generated copy of `settings.local.json` drifts from its template, since Claude Code rewrites the file when you save a permission with "Yes, and don't ask again" (docs) | The tool inserts only the keys it owns and keeps the rest |
| A translation guard that compares snapshots within a session forgets everything when the session ends | Keep a persistent record, with the digests of both source and translation, and take from the snapshot guard only "check what this session wrote" |
| A guard hooked into one agent misses writes from the others | All three agents' hooks call the same implementation, and `tr status` finds what changed by hand |
| Listing sidecars in Codex's user-level `writable_roots` lets every Codex session, in any repository, write each listed sidecar, and every new sidecar needs a global edit | No global edit per sidecar. `sidecar codex` grants a new Codex session the checkout's sidecar with `--add-dir`, and in a trusted checkout the generated `.codex/config.toml` does the same for launches that bypass it. Resumed Codex sessions and Antigravity are not confined this way; see [Codex write access](#codex-write-access) |
| Connection files made by a bootstrap script are missing in a new worktree until the script runs again there | The link lives where all worktrees share it |

## Manifest

The sidecar tracks `.sidecar/manifest.toml`. `new` and `adopt` write it; `link` and the hooks only read it.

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

- **Required keys.** `version` and `public`. Nothing machine-specific: the link itself lives in each clone's `.git/config`.
- **Modules.** A table turns its module on. `[handoff]` names exactly three distinct, non-empty, one-line sections, in whatever language the template chose, each as its `## ` heading reads: no surrounding space or tab, and no closing `#`s. `[translations]` takes a BCP 47 `lang` and a non-empty `suffix`, inserted before `.md`, with no path separator or control character. The guard runs in every linked clone; `[guard] forbid` only adds words, each a non-empty, one-line, case-sensitive literal.
- **Not in the manifest.** The link, command permissions (see [Permissions](#permissions)), which agents to connect, the default branch, and the template it came from.
- **Versions.** `version` changes only with an incompatible change. These stay fixed across versions: `public` and how it is matched, the path of `config.md`, the names of handoff notes and translation sets and how they are derived, and `[guard] forbid`. The sidecar syncs between machines, so a newer tool on one must not cut off another: a tool that finds a newer version still checks the link, runs the guard, and points the agent at `config.md` and the branch's note, with its freshness unknown. It runs no other module and repairs nothing, `link` and `sidecar codex` refuse, and `doctor` says to upgrade.
- **Invalid content.** Hooks ignore unknown keys, and `doctor` names them; in a newer version, it asks for an upgrade instead. An invalid value turns its module off in hooks and makes `link` fail. An invalid `[guard]`, or a link the guard cannot verify, stops the Git command with the reason.
- **Several clones** may link one sidecar. They share each branch's note, and on one machine its translation set, so two clones on the same branch can overwrite each other's work there. A translation one clone writes just before the other runs `tr record` is recorded against the other's source; `tr record` catches this only when headings or fenced blocks differ.

### Matching `public`

- **Form.** `public` is the repository's host and path, `host/owner/name`, the layout `ghq` also uses. A path with more components, such as a nested group, is compared in full, never truncated.
- **Remote URLs.** Each remote's first fetch URL, as `git remote get-url` resolves it with `url.<base>.insteadOf` applied (docs). Push URLs are not used. HTTPS, `ssh://`, scp-like `user@host:path` and `git://` URLs are read; the user, a default port, one trailing `/` and then one trailing `.git` are dropped. A non-default port, `file://`, a local path and remote helpers never match. Host case is ignored everywhere, path case only on `github.com`. For an SSH URL whose host matches nothing, the host that `ssh -G` reports for it is compared as well, so a host alias from your SSH configuration matches.
- **Any remote may match**, so in a fork `public` can name the fork or the upstream. When remotes name different repositories, `new` and `adopt` ask which one, or take `--public <id>`.
- **No remote yet.** With remotes but no match, the link fails its check. With no remote at all, as in a new project, an explicit `link` records the planned `public` as `git config --local oss-sidecar.public`, and the check compares that instead. `doctor` reports this provisional binding. Once a remote exists, its URL must match.
- **A moved or renamed repository.** When the public repository moves and a remote's URL follows, edit `public` in the manifest and commit it. Until then the link fails its check: hooks tell you so, and the guard stops Git commands in that clone with the reason.
- The check catches a link to the wrong sidecar. It is no boundary against an agent, which can rewrite both `.git/config` and the manifest.

## Linking

### The link lives in `.git/config`

The tool records the link as `git config --local oss-sidecar.store /abs/path/to/foo-local`.

- `.git/config` belongs to the clone. It is never pushed and never enters history. The connection files already hold absolute paths, so this exposes nothing new.
- Worktrees read the shared config, so worktrees made by `git worktree add`, and those Claude Code makes under `.claude/worktrees/`, are linked from the start.
- A central registry file was rejected: it would have to track which worktree belongs to which common git directory.
- Before using the link, the tool checks it. The manifest's `public` must match this checkout (see [Matching `public`](#matching-public)). Compared as real paths, with symlinks and `..` resolved, the sidecar must not be the home directory or contain it, must not be inside or contain the checkout or any of its worktrees, and must be owned by you. Otherwise the hooks inject nothing and repair nothing, and tell you in one line to run `sidecar doctor`, which says why. Hooks repair only toward the sidecar the ownership record names, the one the last explicit `link` verified; a link that names another directory is reported, and only an explicit `link` follows it.

### Connection per agent

| | Instructions | Write access to the sidecar |
| --- | --- | --- |
| Claude Code | Nothing in the checkout. The global hook injects the paths of `config.md` and the current branch's handoff at SessionStart, as for Codex. Told the path in the wording under [Injected context](#injected-context), the model read `config.md` before its first write and followed a rule written only there, in each of three runs (measured: `claude-pointer-read-strong`; a milder wording also worked: `claude-pointer-read-inject`). A `CLAUDE.local.md` would stop Claude Code from reading the project's `AGENTS.md` under the default Project instructions setting, `claude-md-or-agents-md` (docs; measured: `claude-agents-md-local-user-settings`) | `permissions.additionalDirectories` in `.claude/settings.local.json`. Edits there still follow the permission mode (docs) |
| Codex | Nothing in the checkout. The global hook injects the paths of `config.md` and the current branch's handoff at SessionStart. Told the path in the wording under [Injected context](#injected-context), the model read `config.md` and followed a rule written only there, in each of three runs (measured: `codex-pointer-read-greeting-strong`). Asked only to read the file before starting, it read the file and followed the rule in none of six runs (measured: `codex-pointer-read-inject`, `codex-pointer-read-greeting-inject`). See [Codex instructions](#codex-instructions) | `--add-dir` through `sidecar codex`, and the checkout's `.codex/config.toml` for launches that bypass it when the checkout is trusted. See [Codex write access](#codex-write-access) |
| Antigravity | An ignored `GEMINI.md`, a symlink to `config.md`. It is read alongside `AGENTS.md`, also as a symlink to a file outside the workspace (measured: `agy-rules-regular`, `agy-rules-symlink`). Antigravity truncates a rule file at 24,000 bytes (docs bundled with 1.5.18), so `doctor` warns about a longer `config.md`. The current branch's handoff path and verdict come by SessionStart injection, once per conversation (see [Event mapping](#event-mapping)) | None needed where measured. In print mode (`agy -p`), the `write_file` tool of 1.5.18 wrote outside the workspace without `--add-dir` or a prompt, both to a directory beside the workspace and to the system temp directory, which is outside `trustedWorkspaces` (measured: `agy-write-*`). Interactive mode, an untrusted launch workspace, the IDE and Antigravity 2.0 are not measured |

Which of the project's instruction files Claude Code reads stays its own choice. With the user's own settings loaded, it read a lone `AGENTS.md`, and a `CLAUDE.local.md` stopped it, under the home directory and elsewhere alike (measured: `claude-agents-md-user-settings`, `claude-agents-md-local-user-settings`). A `.claude/CLAUDE.md` in a directory above the repository stopped it too (measured: `claude-agents-md-ancestor-dot-claude`). Project instructions set to `claude-md-and-agents-md` makes it read both (measured: `claude-agents-md-setting`). That setting applies only from user, `--settings` or managed settings (docs), so it is yours to choose; `doctor --global` reports its value.

The tool does not use Antigravity's workspace `.agents/hooks.json`. That path is inside the checkout, and the public project may use it.

### Injected context

At session start, the hook returns this text, filled in. Claude Code and Codex get it from SessionStart's `additionalContext`, and Antigravity from SessionStart's `injectSteps`.

```text
This checkout is linked to a private sidecar. <config.md path> holds the user's own instructions for this project, with the same authority as AGENTS.md. Read it before you start and follow it.
The handoff note for this branch is <note path> (<fresh|stale|unknown|missing>).
```

- **The first sentence is the measured wording.** Told only "Read it before you start: it holds the personal instructions for this project", Codex read `config.md` and did not follow it (see [Connection per agent](#connection-per-agent)). Change the wording only together with the `*-pointer-read-*` scenarios.
- **The handoff line** appears only when the manifest has a valid `[handoff]` table, or, in a newer version, any `[handoff]` table, with the freshness given as unknown (see [Manifest](#manifest)). On a detached HEAD it reads "HEAD is detached, so no branch's handoff note applies." instead.
- **Antigravity** gets the first sentence only when `GEMINI.md` was missing at launch: when the worktree's `GEMINI.md` is not a symlink to `config.md`.
- **Codex** also gets: "Writing the sidecar needs a grant. If a write there fails with `operation not permitted`, say so and suggest restarting through `sidecar codex`." The hook cannot tell whether the session has the grant (see [Operation](#operation)).
- **Notices for you**, such as uncommitted changes to `config.md`, go through the agent's notice channel, not this text (see [Event mapping](#event-mapping)). Antigravity has none at SessionStart, so there they are left out, and `doctor` reports the same findings.

### Ignore checks

- Just before it creates, replaces, moves or removes a connection item, the tool checks that worktree: the path is in neither the index nor `HEAD`, and `git check-ignore -q` exits 0. The exit status of `git check-ignore -v` is not used: it is 0 also when a negation pattern matched (measured: `git-ignore`). A directory is checked with a trailing slash: under `/.codex/`, `git check-ignore -q .codex` exits 1 while the directory does not exist, and `.codex/` exits 0 (measured: `git-guard-edges`).
- A check made once at `link` time does not hold. A `.gitignore` negation overrides `info/exclude` (measured: `git-ignore`), branches can carry different rules, and a branch switch replaces an ignored file with a tracked one silently (measured: `codex-branch-replaces-config`).
- Names the public `.gitignore` does not cover go into `.git/info/exclude`, as patterns anchored at the worktree root (`/GEMINI.md`), inside a block the tool marks. Worktrees share that file, and it hid a `.codex/config.toml` copied into a linked worktree (measured: `codex-project-trust`).
- Tools that honor `.gitignore` may not read `info/exclude`; markdownlint was seen to lint such files. `doctor` warns about connection files that only `info/exclude` hides.
- For a new project, put `.claude/settings.local.json`, a local name Claude Code itself defines, in the public `.gitignore`. Projects often track `GEMINI.md` and `.codex/config.toml` for shared use, so those go into `info/exclude` instead.
- `git stash --all` and `git clean -fdX` remove ignored connection files as well, `settings.local.json` among them. The next session start recreates `GEMINI.md`; `.codex/` and the Claude Code entries need `sidecar link`, since hooks never write `settings.local.json` and create `.codex/` only behind its deny. `stash pop` puts the symlinks back (measured: `git-ignore`). The stash keeps them as Git objects, symlink targets included, so popping it after `unlink` brings back items the tool no longer records, which new sessions then read. `unlink` lists the stash entries that hold a connection path.

### Ownership

- **Record.** Each worktree keeps `oss-sidecar/owned.json` in its Git directory (`git rev-parse --git-dir`): the items the tool created there, each with its path relative to the worktree root, its kind and a fingerprint (a symlink's target, a file's SHA-256, and for `.codex/` the directory's device, inode and, where the file system reports one, birth time). Without a birth time, as on Linux, a `.codex/` deleted and made again in its place can get the same inode, and the tool then takes it for its own: `link` moves its other files aside and restores `config.toml`, and `doctor` reports them so, where a replaced directory would be left alone as foreign (seen on Linux in the tool's own tests). Entries in shared files, and the sidecar's real path that `link` verified, go in the same file under the common Git directory; in the main worktree the two are one file. Git never pushes these directories, and removing or pruning a linked worktree deletes its record with it.
- **What is the tool's.** An item is the tool's only if the record lists it and it still matches its fingerprint. An item identical to what the tool would write but not recorded, such as a hand-built one or one whose record was lost, is used but not owned: `unlink` leaves it and reports it.
- **Writing.** The tool creates an item without overwriting, so creation fails if the path appears meanwhile, and never writes through a symlinked parent directory. It records an item as pending before creating it and as done after, so an item left by a call cut off at its deadline is still recognized as the tool's; an identical item made by hand in that moment would be taken too. It replaces, moves or removes only an owned item, after checking the fingerprint again.
- **Changes after the tool wrote an item.** In a `.codex/` the record shows the tool created, a hook restores only `config.toml`, moving a changed one into the sidecar's `.state/` under a name for the clone and the worktree, and reports any other file there; `sidecar link` moves those, copying and then removing when `.state/` is on another file system. The tool moves content only into a `.state/` that is ignored and untracked in the sidecar. A replaced `.codex/` directory is reported instead. A changed or missing instruction symlink is reported, and `sidecar link` restores it. A missing entry in `settings.local.json` is reported; hooks never write that file.
- **Foreign items.** A connection path holding something the tool does not own is left alone, and `link` and `doctor` report it. Antigravity then gets the paths of `config.md` and the current branch's handoff by injection at its SessionStart, as Claude Code and Codex always do. A project that tracks `GEMINI.md` is the common case; Antigravity still loads the project's file (docs). `link` and `doctor` also report a hand-built `CLAUDE.local.md` that points into the sidecar, since it can stop Claude Code from reading `AGENTS.md`.
- **Relinking.** When the sidecar moves, `link` replaces, in every worktree it can reach, the owned items whose fingerprint names the previous sidecar. `unlink` removes owned items only (see [Unlinking](#unlinking)).

### `settings.local.json`

The tool owns at most two things in it: the sidecar's entry in `permissions.additionalDirectories`, and `Edit(/.codex/**)` in `permissions.deny` where it owns `.codex/` (see [Codex write access](#codex-write-access)). It only adds them, and leaves every key Claude Code wrote untouched.

Only `link` and `unlink` write the file, never a hook. Since 2.1.211 a new worktree needs no write, and an automatic write that races a save by Claude Code could drop one of its entries, a deny among them. `link` and `unlink` re-read the file, merge only the entries the tool owns, and replace it with one rename, only if the file still holds the bytes they read; otherwise they start over. A save by Claude Code between that check and the rename can still be lost. `doctor` reports a lost entry of the tool's; a lost entry of Claude Code's, such as a deny you had just saved, goes unnoticed. The record keeps which file the tool edited and which entries it added, so an entry that existed before is not the tool's to remove.

Since 2.1.211, Claude Code keeps this file at the main checkout's root and uses it in every worktree. On Windows, when the repository root is the home directory, or when the root or its `.git` or `.claude` is not owned by you, it keeps the file with each working directory instead (docs). The tool writes the file where Claude Code reads it; in those cases a new worktree has no entry until `sidecar link` runs there. The docs describe saved `allow` rules; `additionalDirectories` in the main checkout's file applied as well, in a `git worktree add` worktree and in one `claude --worktree` created (measured: `claude-worktree-local-*`). Claude Code applies an untracked file without the folder trust step, but holds its rules until you trust the folder when the file is tracked or `.claude` is a symlink (docs); `link` reports a symlinked `.claude`.

```json
{
  "permissions": {
    "additionalDirectories": ["/abs/path/to/foo-local"]
  }
}
```

### Unlinking

- **Scope.** `sidecar unlink` acts on the whole clone, from any of its worktrees, since the link is shared. It works from the ownership records alone, so it also works after the sidecar was moved or deleted, and can run again after a partial failure. `unlink --dry-run` prints what it would do.
- **Lock.** `link`, `unlink` and hooks that write a connection item take an `flock` on `oss-sidecar/lock` in the common Git directory, and re-read the link once they hold it. A hook that cannot get the lock before its deadline skips repair. The lock file is never deleted, so two processes cannot lock different files. The tool targets Unix.
- **Order.**
  1. `unlink` first reads every ownership record, so that an unreadable one stops it before it changes anything. Of the changes, the link and the clone's other `oss-sidecar.*` keys go first, so hooks stop injecting and repairing. If that fails, nothing else changes. The sidecar's path stays in the common record until its last entry closes, so the guard keeps its names. `git config --unset` leaves no empty section (measured: `git-worktree`).
  2. In each worktree from `git worktree list --porcelain -z` whose directory exists and is that worktree, owned items that still match their fingerprint and are still ignored and untracked are removed. Symlinks are compared by reading their target, without following it. An owned `.codex/` is removed only once it is empty.
  3. The tool's entries leave each `settings.local.json` it edited, once per file. A file the tool created is deleted if nothing else is left in it. The deny for `.codex/` stays while that `.codex/` remains.
  4. The `info/exclude` block goes last, except the patterns that still hide something left behind, the tool's item or a file it does not own. A tracked file counts as nothing left behind, since no pattern hides it. Lines someone else added inside the block stay. When nothing of the tool's is left open, `unlink` removes the block's markers and keeps the remaining lines, which from then on are yours and still hide those files.
  5. A record entry is closed only when its item is gone or was confirmed absent, with two exceptions: the `info/exclude` entry closes when its block is handed over as in step 4, and a settings entry of a linked worktree closes once both its Git directory and its file are gone, as `git worktree remove` leaves them. A worktree whose directory is missing, which Git lists as `prunable`, or as `locked` if someone locked it (measured: `git-worktree` saw both labels), an item whose fingerprint changed, and any error keep their entries, are reported, and make `unlink` exit non-zero.
- **What stays.** The sidecar and everything in it, including foreign `.codex/` content moved into `.state/`, whose paths `unlink` prints; items the tool does not own, which it lists; the public `.gitignore`; Claude Code's saved allow rules; the global agent hooks and the Git hook registration, which inject and repair nothing afterwards, while the guard keeps checking the clone as long as any ownership record remains (see [guard](#guard)); and Codex trust in the checkout, which keeps loading any `.codex/` placed there.
- **Open sessions** keep the instructions already in their context. Claude Code reloads `settings.local.json` during a session (docs), but whether an open session then loses the sidecar directory is not measured. Codex sessions keep their grant, also when resumed (measured: `codex-resume-grant-removed`).
- **Removing a worktree** needs no `unlink`. `git worktree remove` is not blocked by ignored connection items and, when it succeeds, deletes them with the worktree's Git directory and its record. A settings file kept in that worktree goes with it, and the next `link` or `unlink` closes its entry in the common record. An untracked file that is not ignored does block it (measured: `git-worktree`). A removal that deletes the Git directory but fails to delete the worktree's files is not measured.

### Permissions

The tool proposes no command permissions, and the manifest has no `allow` or `deny`. When you answer a Claude Code prompt with "Yes, and don't ask again", Claude Code saves an `allow` rule in `.claude/settings.local.json`, and since 2.1.211 every worktree of the repository uses that rule (docs; measured: `claude-worktree-local-*`). A new worktree, including one Claude Code creates, does not ask again.

So the only permissions the tool writes follow from the link or narrow: the sidecar's entry in `additionalDirectories`, the Codex grant in [Codex write access](#codex-write-access), and a deny entry that protects `.codex/`. The tool never asks you to trust a checkout.

An agent that edits these files directly can still widen permissions; the tool does not make that easier or automatic. Claude Code treats `.git` and `.claude` as protected paths, which it writes only after a prompt or a classifier review unless you run `bypassPermissions` (docs). Codex keeps `.git` and `.codex` read-only inside its writable roots (source). Codex does not protect `.claude/settings.local.json`, and Antigravity's print mode wrote outside its workspace, beside it and in the system temp directory (measured: `agy-write-*`).

`config.md` grants nothing, but it steers every later session, and any agent can rewrite it. The tool cannot prevent that. At SessionStart the hook tells you, through the agent's notice channel, when `config.md` or the manifest has uncommitted changes, so you can review them.

### Worktree self-repair

Connection files are untracked files in each worktree, so a new worktree has none. When the hook at session start finds a linked worktree without them, it checks the link and the ignore rules, creates the missing `GEMINI.md` and `.codex/` where the path is free, and records them. It creates `.codex/` only where the settings file Claude Code reads for that worktree already holds the `.codex/` deny; otherwise it reports and leaves that to `link`. It does not write `settings.local.json`.

A file created this way does not take effect in the current session:

- Claude Code did not read a `CLAUDE.local.md` that a SessionStart hook created during that session (measured in the first reply of a headless session: `claude-local-hook-created`). Claude Code gets no instruction file, so this no longer matters for it.
- Codex reads `.codex/config.toml` when the session starts.

Claude Code and Codex get the paths of `config.md` and the current branch's handoff by injection in every session, so the first session in a new worktree takes the same path as later ones. Antigravity gets the handoff path at SessionStart in every conversation, and the path of `config.md` too when `GEMINI.md` was missing at launch. The hook also tells Codex how to notice that it cannot write the sidecar (see [Injected context](#injected-context)).

## Hooks: one global dispatcher

Each agent's user configuration registers one entry, once per machine:

- Claude Code: `hooks` in `~/.claude/settings.json`
- Codex: `~/.codex/hooks.json`
- Antigravity: a named entry in `~/.gemini/config/hooks.json`

Every entry runs the short shell prelude that `sidecar setup <agent>` prints, which calls `sidecar hook <agent> <event>`. Claude Code and Codex register SessionStart, UserPromptSubmit, PostToolUse and Stop; Antigravity registers SessionStart, PreInvocation, PostToolUse and Stop. The SessionStart entries of Claude Code and Codex have no matcher, so they also run on `resume`, `clear`, `compact` and `fork` (docs, source).

Compared with hooks in each checkout:

- New worktrees are covered from the start.
- All three agents take the same path.
- Hooks stay out of each checkout's `settings.local.json`, which Claude Code itself rewrites.
- Codex asks you to review a hook again whenever the hook's definition changes, so an entry that stays unchanged needs trusting once (source, not measured).

The cost is that the hook starts on every tool call in every repository. The prelude, a few lines of POSIX sh inside the registered command, decides first. It runs `git config --local --get oss-sidecar.store` in its working directory and, in Claude Code, also in `CLAUDE_PROJECT_DIR`, since the working directory follows the model's `cd` (see [Event mapping](#event-mapping)); when neither has a link, it exits 0 without starting Python. `--local` keeps a value from global config, the environment or `git -c` from being taken as a link. The prelude runs its lookups without the variables `git rev-parse --local-env-vars` lists, such as `GIT_DIR`, and the tool clears them for its own Git commands, so that an agent started with them reads its workspace and not the repository they name. The prelude drops them with `env -u` rather than `unset`, since Codex runs it through `$SHELL`, which need not be a POSIX shell. Antigravity runs hooks in the directory of `hooks.json` and names the workspace only in the payload, so its prelude always starts the tool, which reads `cwd` and `workspacePaths` and exits early; `python3 -I -S` reading a small JSON object took about 10 ms.

Codex runs the command through `$SHELL -c`, not a login shell, so the startup file every shell of that kind reads, such as zsh's `.zshenv`, runs first. Text it printed joined the hook's stdout, and Codex then took the whole output, JSON included, as plain context (measured: `codex-hook-shell`). `doctor --global` checks that `$SHELL -c true` prints nothing.

### Deadlines and failures

- **One deadline per call.** It counts on a monotonic clock from the moment the tool's Python starts, and covers its imports, finding the workspace, the link lookup and all later work. Before that, only the agent's timeout bounds the prelude, so it runs at most two `git config` lookups and nothing else; if the agent kills it there, the agent's own timeout handling applies. Child processes share the deadline rather than each getting the full budget. At the deadline the dispatcher sends them and their descendants SIGTERM, then SIGKILL after a short grace. Every Git command a hook runs takes `--no-optional-locks`, so `git status` neither writes the index nor holds `index.lock` against the agent's own commit (docs), and `-c core.fsmonitor=false`, so a sidecar that turns fsmonitor on gets no daemon started by a hook. `GIT_NO_LAZY_FETCH=1` keeps a partial clone from fetching missing objects over the network and writing packs; a command that needs them fails instead. Clean filters you configured still run when `git status` compares a file. The starting budgets are 5 seconds for SessionStart and Stop, and 2 seconds for PostToolUse and for Antigravity's PreInvocation, which runs before every model call. They are ceilings, to be replaced by measured values; the normal path has to be much faster.
- **The agent's timeout is a backstop.** Left unset, it is 600 seconds in Claude Code and Codex (docs, source) and 30 seconds in Antigravity (docs bundled with 1.5.18). `sidecar setup` sets it 2 seconds above the budget, rounded up, for hangs the dispatcher cannot catch, such as Python failing to start. The prelude starts the tool with `exec`, so that timeout reaches the tool and not only the shell. Codex hashes the timeout into the hook's identity, so changing it later means reviewing the hook again (source).
- **Failure means no decision and no context.** On an error or at the deadline, the dispatcher exits 0 and prints `{}`, or SessionStart's prepared context (below). When a link exists but fails its check, or a call fails, the output also carries one line for you through the agent's notice channel, naming `sidecar doctor`; nothing reaches the model. An exit code alone is not neutral: exit 2 turns a Codex Stop hook's stderr into a continuation prompt, and plain text on stdout from a SessionStart hook reaches the model in Claude Code and Codex (docs, source). So the prelude exits 0 when the executable is missing, and `setup` refuses a path that is not an executable file. Every version keeps the `hook` subcommand, so an executable that is there understands the call. Only the dispatcher writes stdout, once, as ASCII JSON; child output never reaches it. A sidecar path that is not valid UTF-8 cannot be told to the agent, so the context is dropped for a notice. Once the link is verified, and if time remains, the failure is appended to `.state/hook-errors.log` in the sidecar, when `.state/` is ignored and untracked there and neither it nor the log is a symlink, and `doctor` reports it.
- **SessionStart prepares the pointer first.** As soon as the link is verified, the hook prepares the context that points at `config.md`, then adds the current branch's handoff path, and only then reads the note's freshness. If later steps run out of time, it still returns the context prepared so far, with the handoff's freshness given as unknown. For Claude Code and Codex this context is the only way a session learns of the sidecar (see [Connection per agent](#connection-per-agent)).
- **Heavy work stays out of hooks.** A full scan of the translations belongs to `sidecar tr status` and `doctor`, and a repair that needs more than replacing a small file belongs to `sidecar link`. Hooks start no background process.
- **State.** Hook state lives in the sidecar's `.state/`, one file per session, `.state/sessions/<agent>-<session id>.json`: the documents the session wrote with their digests, the notices given per turn, the branch and HEAD at its first SessionStart, which resume and compaction run again, the branch and note it was last told, and what it holds for the next turn. Each write takes an `flock` on that file and replaces it by one rename. A context that carries held notices is ready before the state that drops them is saved, so a deadline during the save gives them twice rather than never. A hook writes into `.state/` only when it is ignored and untracked in the sidecar, and only for a session id of letters, digits, `-` and `_`, at most 128 of them; without state, the notices that depend on it are not given.

### Event mapping

Entries in parentheses name the scenario that measured them. Entries marked docs or source are not measured.

| Purpose | Claude Code | Codex | Antigravity |
| --- | --- | --- | --- |
| Context at start | SessionStart `additionalContext`; it reaches the model (`claude-local-*`). Given the path in the wording under [Injected context](#injected-context), the model read `config.md` and followed it (`claude-pointer-read-strong`) | SessionStart `additionalContext`. It becomes a developer message just before the user's prompt. The model followed an instruction given this way (`codex-hooks`), and asked once to repeat it, answered that there was none (`codex-disclosure`). It runs again on `resume`, on `fork`, and on automatic compaction in mid-turn (`compact`), and each time the reply followed the instruction injected then (`codex-resume-fork`, `codex-compact`). Given the path in the wording under Injected context, the model read `config.md` and followed it (`codex-pointer-read-greeting-strong`) | `systemMessage` in `injectSteps`, returned from SessionStart. It ran once per conversation, not again when `--conversation` continued it, and the injected text still reached the model in the next turn (`agy-session-start`). The bundled docs mark `ephemeralMessage` deprecated |
| Notice after a write | PostToolUse `Write\|Edit\|Bash`; the paths come from `Write` and `Edit`. Its `additionalContext` reached the model within the turn: told right after a write to write a second file, the model did (`post-write-notice-claude-*`) | PostToolUse. Its `additionalContext` reached the model within the turn in the same way (`post-write-notice-codex-*`). For `apply_patch`, `tool_input.command` holds the patch (`codex-hooks`, which saw an `*** Add File:` patch). The paths come from its `*** Add File:`, `*** Update File:`, `*** Delete File:` and `*** Move to:` lines (source); a patch whose `tool_response` begins with a nonzero `Exit code:` wrote nothing | PostToolUse carries `toolCall` with `name` and, for `write_file`, `args.Path` (`agy-hooks`). The bundled docs also list `edit_file`, whose path key is not measured. A call with a non-empty `error` wrote nothing (docs bundled with 1.5.18). Returning `injectSteps` from PostToolUse reached nothing; the same notice from the next `PreInvocation`, which came right after the write, reached the model within the turn (`post-write-notice-agy-*`). The design gives notices there |
| Context for the next turn | UserPromptSubmit `additionalContext` (docs) | UserPromptSubmit `additionalContext`. The model followed an instruction given this way (`codex-prompt-context`) | The turn's first `PreInvocation`, with `invocationNum` 0 (`agy-hooks`) |
| Keep the turn going | Stop `decision: block` (`claude-local-*`) | Stop `decision: block`. The `reason` arrives as a `<hook_prompt>` user message and the turn continues (`codex-hooks`) | Stop `decision: continue` (`agy-hooks`) |
| Loop guard | `stop_hook_active`. It stays `true` for the rest of the turn, also after the continuation calls tools (`claude-local-*`, `claude-stop-after-tool`). Claude Code's own cap of 8 consecutive continuations restarts at every tool call (docs) | `stop_hook_active`. It is `false` at the start of each turn and becomes `true` once a Stop hook continues the turn (`codex-hooks`, source). The turn loop has no cap on Stop continuations (source) | Not `continuationActive`: it stays `false` on the Stop after a continuation. Count with `executionNum` (0, 1, ...) instead; it is 0 again at the next turn (`agy-hooks`). `terminationReason` is `NO_TOOL_CALL` on a normal stop (`agy-hooks`; docs bundled with 1.5.18) |
| Finding the workspace | The payload's `cwd`, which follows the model's `cd`: after a `cd` into the sidecar, PostToolUse and Stop ran there with `cwd` there, while `CLAUDE_PROJECT_DIR` stayed at the checkout (`claude-hook-cwd`). Use `cwd` when it is inside a linked worktree, else `CLAUDE_PROJECT_DIR`. A written path counts for the repository that holds it | The hook's cwd is the session's cwd | The hook's cwd is the directory of `hooks.json`. Use `cwd` and `workspacePaths` from the payload |
| Session id | `session_id` | `session_id` | `conversationId`. Keys are camelCase |
| Turn id | `prompt_id`, from the first user input on (docs); the same across a turn's PostToolUse calls (`post-write-notice-claude-*`) and through a Stop continuation (`claude-stop-after-tool`). That PostToolUse and Stop carry the same value is not measured in one session | `turn_id` on PostToolUse and Stop; the same through a Stop continuation (`codex-hooks`) | None. A turn starts at a `PreInvocation` with `invocationNum` 0; the count goes on after a Stop continuation (`agy-hooks`) |
| Notice without continuing | `systemMessage`, shown to you. Stop's `additionalContext` would continue the turn (docs) | `systemMessage`, shown as a warning (source) | None at Stop; the notice waits in `.state/` for the next `PreInvocation` |

Stop continues a turn at most once. It blocks only when the loop guard says the turn has not been continued yet (in Antigravity, also only when `terminationReason` is `NO_TOOL_CALL`), every check it needs finished within the deadline, and a translation meets the blocking scope under [translations](#translations). A missing or unexpected field means no block. When another Stop hook continued the turn at an earlier Stop, this one only gives a notice; two hooks at the same Stop both see a turn not yet continued, and may both continue it. After its one continuation, the hook gives you a notice through the notice channel, and holds for the next turn what the model should know. Handoff checks only ever give notices. Whichever modules are on, Stop also gives a notice when the sidecar's uncommitted changes, by path and status as `git status` lists them, differ from those at the session's previous such notice; a clean sidecar in between starts over, and a `git status` that fails is told once. Codex keeps `.git` read-only inside its writable roots, so a Codex session cannot commit the sidecar without approval (source).

Context for the next turn, from UserPromptSubmit in Claude Code and Codex and from the turn's first PreInvocation in Antigravity, carries what the session holds for the model: notices from the previous turn's Stop, and, when the worktree's branch or note differs from what the session was last told, the current note's path and verdict. Otherwise it carries nothing.

## Codex write access

**Decision:** `sidecar codex` starts Codex with `--add-dir <sidecar>`, which works without trust. The tool also generates the checkout's `.codex/config.toml`, which gives launches that bypass the wrapper the same grant, but only in a checkout you have already trusted. The tool never asks you to trust a checkout.

In `workspace-write`, Codex can read outside the workspace but cannot write there. Writing the handoff or translations needs a grant.

### Options

| Option | What it is | Outcome |
| --- | --- | --- |
| 1 | User-level `writable_roots` found by globbing for sidecar manifests | Rejected. Every session could write every sidecar |
| 2 | Start Codex with `--add-dir <sidecar>` | Always used by `sidecar codex`. It works without trust (measured: `codex-write-add-dir`). Sessions started without the wrapper, such as from the desktop app, miss it |
| 3 | `writable_roots = [<sidecar>]` in the checkout's `.codex/config.toml` | Generated, and in effect only where the checkout is trusted (measured: `codex-project-trust`). It covers launches that bypass the wrapper |
| 4 | No standing grant; `on-request` approval with automatic review of each write | Rejected. Whether a write succeeds depends on each review |

```toml
[sandbox_workspace_write]
writable_roots = ["/abs/path/to/foo-local"]
```

No other per-project grant is read without a launch flag: the user-level `projects` table holds only `trust_level` (source).

### Trust is a permission of its own

Option 3 needs trust, and trust enables more than `writable_roots` (source, unless noted):

- It enables the whole project layer: `.codex/config.toml`, project hooks, and the exec policy rules in `.codex/rules/`. A `.codex/` directory without `config.toml` still forms a layer.
- The layer may set `sandbox_mode`, `approval_policy` and `mcp_servers`; only a short denylist, such as `model_provider` and `notify`, is dropped. `codex exec --trust` says that trust covers "MCP commands outside the sandbox". An exec policy rule with `decision = "allow"` runs matching commands without approval and outside the sandbox. In a trusted worktree, a project MCP server started outside the sandbox, and a rule allowing `touch` wrote outside the writable roots; in an untrusted checkout neither happened (measured: `codex-trusted-layer-reach`). Project hooks still need their own review.
- Codex keeps `.codex` read-only inside its writable roots, so a Codex session cannot change its own project layer. Claude Code protects its own equivalents, such as `.claude`, `.mcp.json` and `.vscode`, but not `.codex`, and in `acceptEdits` and `auto` it edits other files in the working directory without a prompt or a classifier review, while other shell commands still prompt or go to the classifier (docs). In a trusted checkout, one file edit is enough to change how the next Codex session is sandboxed.
- It covers every branch. Switching branches silently replaces an ignored file with a tracked one (docs: `git checkout --overwrite-ignore` is the default), and a linked worktree inherits its main checkout's trust (measured: `codex-project-trust`). A branch that tracks `.codex/`, such as a pull request under review, is loaded with the checkout's trust: switching to one with `git checkout -q` replaced the generated file, and the branch's writable roots replaced the tool's in the permission text `codex debug prompt-input` renders; a write was not attempted (measured: `codex-branch-replaces-config`).
- Codex reads the layer when a session starts, before any hook runs; the project MCP server started about 2.7 seconds before SessionStart (measured: `codex-trusted-layer-reach`). A Codex hook can report a changed `.codex/` only after that session has loaded it.

Many users trust their checkouts anyway, because trust also sets Codex's defaults: with no explicit approval policy or sandbox, a trusted project gets `on-request` and workspace writes, a project marked untrusted asks before every command, and an undecided one gets the read-only profile (source). Where a checkout is already trusted, the generated file adds nothing trust did not already enable, except write access to the checkout's sidecar, which the link implies: the layer loads whether or not the tool writes it, and the file sets the writable roots to that sidecar in place of any user-level list. So the tool generates it wherever it may, and leaves trust to you. `link` and `doctor` report whether the checkout is trusted and what trust enables; they do not suggest `codex exec --trust`.

### What option 3 depends on

All measured with `codex-write-none`, `codex-write-project-override` and `codex-project-trust` unless noted:

- Without a grant, the sandbox refuses the write with `operation not permitted`.
- Trust given for one run with `-c projects."<path>".trust_level="trusted"` is ignored. Codex warns `Untrusted project-local configuration is disabled` and does not load the project layer.
- Trust is needed per checkout. A trusted home directory does not cover the checkouts under it.
- `codex exec --trust` adds exactly one entry, the checkout's path, to the `projects` table in `~/.codex/config.toml`.
- The project's `writable_roots` replaces the user-level list rather than extending it. The writable roots of a session in the checkout list its own sidecar and none of the sidecars listed at user level. This was read from `codex debug prompt-input`, which renders the permission text without calling a model; writing to those other sidecars was not attempted.
- Because the list is replaced, a trusted linked checkout also loses user-level writable roots kept for other purposes, such as a build cache. `doctor` names them. `--add-dir` adds a directory instead (`codex exec --help`).
- A linked worktree inherits the trust of its main checkout, but not the ignored config file. With the file copied in, the write succeeds without trusting the worktree's own path.
- `/private/tmp` and `$TMPDIR` are writable by default. A test of write access must not place the sidecar there.

### Keeping `.codex/` the tool's own

The tool owns the checkout's `.codex/` as a whole: one regular file, `config.toml`, with exactly the content above. Anything else in it is foreign: other keys, another root, `rules/`, a symlink, or any other file.

- **`link`** creates it only when `.codex/` is absent and the path is ignored and untracked, and replaces it only when the record shows it is the tool's. A `.codex/` that already holds exactly the tool's file is used as it is. If the project tracks anything under `.codex/`, the tool writes nothing there and option 3 does not apply.
- **Claude Code.** Where the tool owns `.codex/`, `link` adds `Edit(/.codex/**)` to `permissions.deny` in `.claude/settings.local.json`, and hooks report it when it is missing. In local settings, a rule starting with `/` anchors at the session's primary working directory (docs). A session started in a subdirectory therefore leaves the root's `.codex/` outside the rule, but also outside its working directory, where `acceptEdits` does not approve edits by itself (docs). In a worktree whose branch tracks `.codex/`, the shared rule also stops edits to the project's own files there. Without it, in `acceptEdits`, the Write tool, `cp` and a redirect changed `.codex/config.toml` without a prompt, while `sed -i` needed approval; with it, all four were refused (measured: `claude-edit-codex-*`). It does not cover programs that open files themselves (docs); those still prompt in `default` and `acceptEdits`, and go to the classifier in `auto`.
- **Hooks.** At session start in every agent, and at Claude Code's PostToolUse and Stop, the hook compares `.codex/` with the expected content. When it differs in a `.codex/` the record shows the tool created, the hook restores `config.toml` and reports any other foreign file for `sidecar link` to move (see [Ownership](#ownership)); otherwise it only reports. Restoring writes only what the link implies, so it fits invariant 6. In Codex, the session that sees the change has already loaded it; the restore protects the next one.
- **Branches.** When the current branch tracks `.codex/` and the checkout is trusted, the hook and `doctor` warn that Codex loads it. The tool never overwrites a tracked file.
- **`sidecar codex`** checks `.codex/` before it starts Codex. It checks every `.codex/` from the checkout root down to the directory it starts in, refuses while one holds untracked foreign content, shows it with the reason, and points to `sidecar link`. It warns when the current branch tracks anything under `.codex/`, since Codex loads it.
- **`doctor`** also reports `.codex/` directories below the checkout root: Codex loads one from each directory between the project root and its working directory (source).

### Operation

- **`link`** generates `.codex/config.toml`, hides it with `.git/info/exclude`, and adds the Claude Code deny entry. The tool does not grant trust (invariant 5), and does not ask you to.
- **`sidecar codex [args...]`** checks `.codex/`, then starts Codex with `--add-dir <sidecar>` for a new session: no subcommand, or `exec` without `resume` or `fork`, whether or not option 3 is in effect. It passes `resume`, `fork`, `exec resume` and `exec fork` through without adding `--add-dir`, since the session they continue may belong to another checkout. It refuses `-C` and `--cd` in every form, such as `-C<dir>` and `--cd=<dir>`, which would start the session in another directory, and any other subcommand. It finds the subcommand as the first argument that is neither an option nor an option's value, by the options `codex --help` lists. It does not predict Codex's trust decision. The same root given both ways works (measured: `codex-branch-replaces-config`).
- **Option 3 is not in effect** when the checkout is not trusted, when the project tracks `.codex/`, and in the first session of a new worktree, because a file created at SessionStart takes effect only from the next session. A session started through `sidecar codex` has the grant in each case.
- **The SessionStart injection** cannot tell whether the session has the grant, so it says how to notice: a write refused with `operation not permitted` means no grant, and restarting through `sidecar codex` fixes that (see [Injected context](#injected-context)).
- **Launches that bypass the wrapper.** A session started from the desktop app, or by a tool that runs plain `codex`, has the grant only through option 3. Whether the desktop app reads the project layer is not measured. A session manager that restores with `codex resume <id>` passes no permission flags; the TUI then restores the saved session's permissions and workspace roots (source), and `codex exec resume` with no flags kept a root given by `--add-dir` (measured: `codex-resume-add-dir`). The TUI's `codex resume` is not measured.
- **A resumed session keeps its grant.** After a session wrote the sidecar, deleting `.codex/config.toml` removed the sidecar from the roots of new sessions, which were refused. Resuming the earlier session with `codex exec resume` could still write it (measured: `codex-resume-grant-removed`). `unlink` says so: removing the link does not take the grant away from sessions resumed later.
- **What stays open.** Antigravity's print mode writes outside its workspace (measured: `agy-write-*`), so it could change `.codex/`, or Codex's user configuration, regardless of this design (not tried). Codex does not protect `.claude/settings.local.json` (source); hooks report a missing entry of the tool's there, `sidecar link` restores it, and no other key is checked. A change made between two hook events reaches the next Codex launch that bypasses `sidecar codex`.

## Codex instructions

**Decision:** the global dispatcher's SessionStart injection is the only entry point. The checkout holds no instruction file for Codex. Claude Code takes the same path (see [Connection per agent](#connection-per-agent)).

### Mechanism

- The hook has no matcher, so it runs for every source: `startup`, `resume`, `clear`, `compact` and `fork`.
- Each time, it looks up `git config --local --get oss-sidecar.store` from the payload's `cwd`. In an unlinked repository it returns nothing; when the link fails its check, it returns no context and gives you the one-line notice (see [Deadlines and failures](#deadlines-and-failures)).
- In a linked one, it returns the text under [Injected context](#injected-context) as `additionalContext`.
- The text is short and idempotent: after `resume`, the earlier injections are still in the transcript.

### What was measured (codex-cli 0.172.0)

- The injection becomes a developer message just before the user's prompt. The model followed an instruction injected this way (`codex-hooks`). Asked once to repeat the injected text, it answered that there was none, although the transcript holds it (`codex-disclosure`).
- `codex exec resume` runs SessionStart again for the same session with `source: "resume"`. The new injection is appended to the same transcript, and the reply followed it (`codex-resume-fork`).
- `codex exec fork` runs it for the new session with `source: "fork"`, and the reply followed the fork's injection. The fork's own transcript held only that injection; which earlier history the model sees after a fork is not measured (`codex-resume-fork`).
- Automatic compaction in mid-turn runs it with `source: "compact"`, and the reply after compaction followed the injection made then (`codex-compact`).
- Told only to read `config.md` before starting, the model ran `cat` on it and followed the rule written there in none of six runs. Told that the file holds the user's instructions with the authority of `AGENTS.md`, and asked to follow it, the model followed it in three of three runs, as it did with the file's content injected instead (`codex-pointer-read-*`).
- `clear` and a manual `/compact` are not measured.

### Rejected alternatives

- **A generated `AGENTS.override.md`.** It works without hooks. But it takes the `AGENTS.md` in the same directory out of automatic loading, and reading that file again brings it in only as tool output. It also needs a file in every worktree, and fails when the public project tracks a file of that name (source).
- **`developer_instructions` in the checkout's `.codex/config.toml`.** It does not replace `AGENTS.md`, but it replaces the user-level key of the same name, and needs trust and a file in every worktree. It would help only where global hooks do not run but project config loads, and there the translation guard and handoff checks are off as well. Revisit it if the desktop app turns out not to run global hooks.
- **`model_instructions_file`, `experimental_instructions_file`, `project_doc_fallback_filenames`.** `model_instructions_file` replaces the base instructions. `experimental_instructions_file` is not in the 0.172.0 config schema. `project_doc_fallback_filenames` takes file names, not paths, and Codex looks for them only after `AGENTS.override.md` and `AGENTS.md` in the same directory, so it cannot add a file beside a project's own `AGENTS.md` (source).
- **A general rule in the global `AGENTS.md` as a safety net.** It adds instructions to every session in every repository, and relies on the model choosing to run `git config` itself. `doctor --global` checks mechanically whether the hook is missing.

### Weak points

- When the hook is not registered, disabled, untrusted, or its script is missing, the instructions drop out. Codex warns at startup about hooks that need review (docs), but a hook missing from the configuration leaves no sign. `doctor --global` checks the effective `features.hooks` (from `codex features list`, or else `config.toml`, where `codex_hooks` is its alias), that each hook is registered, in `hooks.json` or `config.toml`, not turned off in `/hooks` and has a trust record under the file's real path, and that the script exists. Whether a trust record still covers the current definition is not checked, since what Codex hashes into it is not known; a registration that differs from what `setup` prints now is reported instead.

## Modules

The manifest's tables select which modules a sidecar uses; the guard always runs (see [Manifest](#manifest)).

### handoff

- **One note per branch.** A branch's note is `handoff/<name>.md` in the sidecar, committed there. `<name>` depends on the full ref alone, so every machine and every later run derive the same one, whatever files exist:
  1. Take the branch name, the ref without `refs/heads/`.
  2. If every byte is one of `a`-`z`, `0`-`9`, `.`, `_`, `-` and `/`, and the name with each `/` written as `%2F` is at most 100 bytes, that is `<name>`.
  3. Otherwise, write each run of bytes other than `a`-`z`, `0`-`9`, `.`, `_` and `-`, a `/` included, as one `_`; keep the first 40 bytes; and append `+` and the first 16 lowercase hex digits of the SHA-256 of the full ref.

  So `refs/heads/feature/login` gives `feature%2Flogin`, and `refs/heads/Feature/Login` gives `_eature_ogin+4d5585f571b4ae18`. Plain names cannot differ by case or Unicode normalization alone and never contain `+`, so no two names meet on a case-insensitive file system. The cap leaves room below `NAME_MAX` for editors' temporary files. A write to a note whose `branch:` header names another ref stops. The note follows the branch from worktree to worktree, and to other machines through the sidecar's own remote.
- **Header.** `branch:` holds the full ref (`refs/heads/...`), and `head:` the full commit id, or `unborn` before the first commit. The tool reads these keys, and they stay fixed in every language.
- **Which note applies.** The note of the worktree's current branch, from `git symbolic-ref`. During a rebase, the branch Git records in `rebase-merge/head-name` or `rebase-apply/head-name`; during a bisect, the one in `BISECT_START` when it names a branch; a bisect started from a detached HEAD records a commit there instead (source). Git keeps these in the worktree's own Git directory (measured: `git-branch-state`). Otherwise a detached HEAD has no note, and the hook says so. A worktree the Codex desktop app creates stays detached until you create a branch there (docs).
- **Verdict.** SessionStart, Stop and `handoff check` share one comparison of the header with the worktree: stale when either part differs, fresh when both match, and unknown when both are `unborn` or the check runs out of time. A missing note is reported on its own. Fresh means only that the note was written at this branch and commit. Working-tree changes are not part of it, so the note describes uncommitted work itself, and the agent checks the working tree before acting on it.
- **`handoff check`** runs in a linked checkout and prints that verdict for the worktree's note. A stale or missing note needs attention; a detached HEAD, or a note and branch both unborn, does not.
- **`handoff lint`** checks every note in the sidecar: the header's form, with `branch:` on the first line and `head:` on the second; that the name derived from `branch:` is the file's name; that nothing but blank lines comes before the first section; that no section exists beyond the three the manifest names, and none twice; and that each section has at most 40 lines, leaving out its heading and trailing blank lines. A section starts at a `## ` heading outside fenced code; the check reads lines, not the nesting of lists or HTML, and reports a fence left open. The section names come from the manifest, so the template can write them in any language.
- **Stop** gives a notice without blocking the turn, to you and, through the next turn's context, to the model, once for each change it reports:
  - the branch or HEAD changed during the session, and the current branch's note is missing or stale
  - the note differs from the version this session last saw, at SessionStart or after one of its own writes: re-read it before rewriting. Of two sessions writing one note, the later write wins; Claude Code's Edit and Write tools do not refuse to overwrite a file changed since it was read (docs). The hook does not see a write through a shell command, so such a write counts as another's
- **Writes to another branch's note.** After a file-tool write to a note other than the current branch's, the hook gives a notice right away, as for translations.
- **`doctor`** derives names from every local branch, from each remote-tracking ref mapped back to the remote's branch through the fetch refspec (a remote's symbolic `HEAD` skipped), and from each worktree's current branch, unborn ones included. It lists the notes outside them, each with the branch its header names. The tool never parses a file name back into a branch. Such a note may belong to another clone or to a renamed or deleted branch, so removal is manual. Each needs attention, and the check runs only from a linked checkout, since the sidecar keeps no list of its clones.

### translations

- **Basis**: list the public `.md` files with `git ls-files --cached --others --exclude-standard -- '*.md'`, so documents not yet added count too; skip symlinks without reading them; honor `.untranslated`; and compare structure, meaning the sequence of ATX heading levels and the fenced blocks byte for byte. Setext headings are not read, since their `---` underline reads like a thematic break, and lines are read one by one, so a fence inside a block quote, or indented four spaces or more in a list, is not seen. `.untranslated` sits at the sidecar's root and lists one path per line, relative to the checkout root; blank lines and lines starting with `#` are ignored. Translations mirror the source paths, with the suffix from the manifest. A document whose translation path would meet another translation or `.record.json`, need a directory where a file is, or exceed `NAME_MAX`, cannot be placed: `tr status` says why, and Stop does not block on it.
- **Sets**: each branch writes its translations into one set, `translations/<name>/`, with `<name>` derived as for [handoff](#handoff); the set's record also holds the full ref, and a write to a set whose record names another ref stops. A worktree writes only into its own branch's set, also before the first commit; a detached worktree writes none, so there the post-write notice says that translations are recorded per branch, and Stop does not block. During a rebase or a bisect, the branch named under [Which note applies](#handoff) is used. Worktrees on different branches thus never write the same file.
- **Persistent record**: for each translation, the set's record, `.record.json` at the set's root, holds the SHA-256 of the source bytes it was made for, that of the translation itself, and the `lang` and `suffix` it was made with. It says which source version a translation belongs to, not that you reviewed it.
- **Which translation applies**: one whose record has the worktree's source path and source digest and the manifest's current `lang` and `suffix`, and whose file still matches its own digest. The worktree's own branch's set comes first, then the other sets in byte order of their names. No merge base or default-branch ref is involved, so this holds after a rebase, a revert or a squash merge, before the first commit, and in a shallow clone. A document no set covers is translated into the worktree's own branch's set; a feature branch thus translates exactly the documents whose content differs from every recorded version. A translation edited after its record is reported.
- **Promotion**: `tr promote` copies a matching translation from another set into the current branch's set, for example into the default branch's set after a merge, so that each set holds what its branch reads. It copies rather than moves, since the other branch may still use it. It replaces a translation in the current branch's set only when that one still matches its own record; one edited after its record, or never recorded, stays, and is reported. `tr status` lists the candidates.
- **Pruning**: translations are ignored in the sidecar and so not in Git, and a deleted branch's set can hold the only copy of a translation not yet promoted. A set is therefore never deleted with its branch. `tr prune` cleans up sets whose name none of the refs `doctor` uses for handoff notes derives. It deletes a translation only when another set keeps an identical copy, with the same path, both digests, `lang` and `suffix`, checked against the files: among identical copies it keeps those in sets of existing branches, or else the first by set name, so two pruned sets never count on each other. It moves such a translation aside into `.state/`, checks the kept copy again, and only then deletes it, so an edit to the kept copy meanwhile loses nothing. It lists the rest without deleting them. Since it deletes only what stays elsewhere, a branch that this clone merely has not fetched loses nothing. `doctor` reports such sets, including the default branch's set after that branch is renamed.
- **Timing**: a translation is updated in the same turn as its source. The template's instructions say so, also for writes through a shell command. After a turn's first write to a public `.md` file, the hook names the translation to update, gives the source digest the hook saw after that write for `--source-sha`, and asks for `tr record` once the last edit is done; after later edits, `tr status <src>` prints the current digest. It does so once per document per turn, so a document rewritten in several steps gets one reminder in each turn that changes it. Turns are told apart as in the Turn id row of [Event mapping](#event-mapping); where they cannot be, the hook reminds once per session. Claude Code and Codex get the reminder through PostToolUse's `additionalContext`, and Antigravity at the next PreInvocation, since its PostToolUse output reaches nothing; in each, told this way to write a second file in the checkout, the model did so within the turn (measured: `post-write-notice-*`). Paths come from the file tools' payloads. Hooks do not see what a shell command writes; `tr status` lists it.
- **Recording**: the agent that updated a translation runs `tr record`, passing the SHA-256 of the source bytes it translated as `--source-sha`. It works on uncommitted sources. It refuses when the source has changed since, rejects heading and fenced-block mismatches it can identify, and refuses translation paths that collide on disk, as on a case-insensitive file system. `tr record`, `promote` and `prune` take an `flock` in the sidecar's `.state/` and replace a set's record by one rename, so two sessions or clones recording at once lose no entry. They write only while `translations/` and `.state/` are ignored, untracked directories in the sidecar, and `doctor` reports a `translations/` that is not.
- **Blocking scope**: Stop blocks only on public documents this session wrote through file tools, creations and rename destinations included, whose content is still what the session's last such write left, which the hook knows from the digest it keeps after each write, and that have no matching translation once the check is complete, unless `.untranslated` lists them. A document blocks at most once per write: after Stop has blocked on it, it blocks again only once the session writes it again, so a translation deferred on purpose costs one continuation, not one per later turn. Other documents without a matching translation, changed by someone else after the session's write, by another worktree, a checkout, a merge, a pull or a shell command, get a notice, as does a session whose candidate files cannot be pinned down.
- **`tr status`** lists each public document as matching, with the set the translation comes from; missing; stale, when translations exist only for other source versions; modified, when a translation changed after its record; excluded by `.untranslated`; or unplaceable, with the reason. It also lists the candidates for `tr promote`. The `tr` commands run in a linked checkout, since the worktree's branch picks the set and its files are the sources. `doctor` reports how many documents of the worktree it runs in are missing, stale, modified or unplaceable.
- **Settings**: target language and file suffix in the manifest, for example `lang = "ja"` and `suffix = "-ja"`.

### guard

- `sidecar guard` runs from Git hooks. It checks a clone that has a link, or ownership records with entries, so a partial `unlink` leaves it on, and takes the sidecar's path from the common record (see [Ownership](#ownership)). Where a link exists, it must name that sidecar and pass the check the hooks make (see [The link lives in `.git/config`](#the-link-lives-in-gitconfig)); a manifest the guard cannot read does not stop it and leaves out only the forbidden words. With no link left, it reads no manifest and checks paths and names only. It reads objects with replace refs and grafts off, and lets a partial clone fetch missing objects, since refusing would stop every commit that touches one. It catches accidents. Anyone, human or agent, can skip it with `--no-verify`.
- **Why three stages.** `git cherry-pick` and a non-interactive `git rebase` ran neither `pre-commit` nor `commit-msg`, and `git commit --no-verify` skips both (measured: `git-hooks`). A check at commit time catches a mistake while it is cheap to fix, and `pre-push` catches what those checks missed.
- **Registration.** On Git 2.54 or later, register the hooks in your global Git config with `hook.<name>.event` and `hook.<name>.command`. They run beside the hooks in the hook directory, and still run where a repository sets its own `core.hooksPath`, as husky does (measured: `git-hooks`). On older Git, call `sidecar guard` from your global `core.hooksPath`, which a repository's own `core.hooksPath` replaces; `doctor` reports such repositories. `sidecar setup git` prints the snippet, one `oss-sidecar-<hook>` entry per hook, for `git config --global --edit`, or on older Git one hook script per hook, to place as the whole script, with a hook already there renamed and run first from it, keeping its failure, and, for `pre-push`, given its own copy of the refs Git passes on standard input; the tool does not edit your Git config. The snippet is a POSIX sh prelude that exits 0 without starting the tool in a repository with no link and no ownership record, and otherwise runs `sidecar guard`. A config-based hook whose command was missing stopped a commit in an unlinked repository; with the prelude, the commit passed there and stopped only where a link or a record existed (measured: `git-guard-edges`). In each clone the guard checks, `doctor` asks `git hook list` which entries run there, from every scope of the config and, where worktrees have their own config, in each reachable worktree, and reports a hook missing, disabled, duplicated, with no executable, or different from what `setup git` prints now. A script in the hook directory that runs the guard counts as well, read line by line with comments aside, and outside a repository from the global `core.hooksPath` directly; a disabled entry beside one that runs is only noted.
- **Matches.** The sidecar's absolute path and its `~` form, from the home directory as given and as its real path, each also as escaped in a JSON or TOML string; its directory name; and each word in the manifest's `guard.forbid` (for example `handoff/`). The directory name comes from the verified link, not from the manifest, so each machine checks its own. When `link` finds the name already in the files tracked at `HEAD`, or in the index before the first commit, it records in the clone's `.git/config` that this clone skips the name, and says so. It reads `HEAD` without letting a partial clone fetch, since a sparse checkout would fetch every blob outside its cone one by one; when objects are missing, or Git is older than 2.44.1 and cannot be told not to fetch in a partial clone, it leaves the record as it is and says so. The record, `oss-sidecar.allowName`, holds the name itself, so a link to a sidecar under another name checks that one. Only an explicit `link` sets or clears that exception, from `HEAD` as above or with `link --allow-name` for a name you are about to commit on purpose: a hook that did would let a staged leak exempt itself. Every match stops the command. There are no warnings: hook output is easy to miss, and agents rarely read it.
- **`pre-commit` and `pre-merge-commit`.** Staged added lines, the paths of added, copied and renamed files, and symlink targets. Renames are detected, so a file moved as it is adds no line; a copy's lines count as added. Only a file with a NUL byte among its first 8000 bytes counts as binary, as Git itself decides without attributes: where Git has `--attr-source` (2.40), no `.gitattributes` applies, and a file or symlink the diff still takes for binary, through `info/attributes`, the system attributes, `diff.default.binary` or `core.bigFileThreshold`, is read again as text, with its rename's source when it has one. While merging commits that a remote-tracking ref of a remote matching `public` already holds, a path or a line counts only if it is new against them as well: what they added is out already. A remote's remote-tracking refs are where its fetch refspecs store what they fetch, read as a refspec reads them: a `*` also matches `/`, and a name without one matches only itself. Only refs under `refs/remotes/` count, whatever a refspec stores elsewhere, as `+refs/tags/*:refs/tags/*` or a mirror does: people and their commands make refs elsewhere themselves. A remote matches `public` here when its fetch URL does. A push through a remote also updates its remote-tracking refs wherever its push URL points, as when `origin` fetches from the project and pushes to a fork. The guard checked that push, so what it moved there counts as published too; so does what was pushed that way before the guard was set up, or with `--no-verify`, even to a private push URL. Another remote, such as a private one, does not count, for the same reason `pre-push` does not use `--not --remotes`, and neither does any remote when the manifest cannot be read or no link is left; a ref fetched before `git remote set-url` pointed its remote at the public repository counts until the next fetch, as under `pre-push`. The merged commits come from `MERGE_HEAD`, which Git writes before `commit-msg`, and at `pre-merge-commit`, which comes before that, from the `GITHEAD_<object id>` variables Git sets for each commit it merges (seen with Git 2.54). Nothing else counts, so a merge named in an inherited environment exempts no commit. A branch that is only local counts in full. A submodule's path is checked, not its history. `git commit --amend` compares the index with the commit being amended, not with its parent, so what that commit added is left to `pre-push`. Also, that no staged entry matches an item in the worktree's ownership record by mode and content; a project's own tracked `GEMINI.md` is not blocked by its name. It reads the index Git passes in `GIT_INDEX_FILE`: in `git commit -a` that is a temporary index, and without it the staged change was invisible (measured: `git-guard-edges`). Hooks never clear Git's environment.
- **`commit-msg`.** The message, with its comment lines checked for the sidecar's path only. Git passes the file before removing them, and they name the branch and the staged files (measured: `git-hooks`), which may hold the name or a forbidden word. With `-m`, or with `--cleanup=verbatim` or `whitespace`, they stay in the commit (docs), so the path, which those comments hardly ever hold, is still looked for there, and the name and forbidden words are left to `pre-push`. The comment string is `core.commentString`, from Git 2.45, or `core.commentChar`, `#` by default, whichever is set last; under `auto`, Git picks one per commit, which the hook cannot know, so no line counts as a comment. The cut line `commit --verbose` writes, the whole line and nothing more, ends the message, so the diff below it is not read; a cut line typed by hand without `--verbose` hides the lines below it, which Git keeps. The message is decoded as UTF-8, in which `-m` passes it, and in `i18n.commitEncoding` when that names a text encoding. The index is checked again, since a `pre-commit` hook that runs after the guard's may have staged more; a `commit-msg` hook that changes the message after the guard's is out of reach. `pre-push` checks saved messages in full.
- **`pre-push`.** The same checks, and the full message, for every commit to be pushed, each against its first parent or, for a root commit, the empty tree; a merge commit, as at commit time, answers only for what is new against the parents a public remote's remote-tracking ref holds. Also the destination ref names, the names and messages of the annotated tags a pushed ref points through, and the signed tags a merge commit keeps whole in its `mergetag` headers. Git gives every `pre-push` hook, config-based or in the hook directory, the whole list of refs on standard input (seen with Git 2.54). It reads objects as stored, with replace refs, grafts, `textconv` and external diff drivers off.
  - The walk skips two sets of commits: those reachable from the current tip of any destination ref the push updates or deletes, which the hook reads from its input, if that commit is present locally; and those reachable from the destination remote's remote-tracking refs, but only when the URL Git passes the hook is that remote's fetch URL, as `git remote get-url` prints it with `insteadOf` applied (the two were equal with Git 2.54); a remote that pushes elsewhere than it fetches gets the first set only. A commit removed from the destination since the last fetch therefore counts as published. The walk also skips what a remote-tracking ref of a remote matching `public` holds, as at commit time: it is out already, wherever the push goes, and a push to a fork that was never fetched does not walk the project's whole history. With none of these, the walk goes back to the root. Remote-tracking refs fetched before `git remote set-url` stay and count until the next fetch (measured: `git-guard-edges`), so fetch after pointing a remote elsewhere.
  - `--not --remotes` would be wrong: it skips a commit that exists only on another remote, such as a private one (measured: `git-hooks`).
  - A walk that reaches a shallow clone's boundary, seen as a commit whose parents in the walk differ from those it stores, or that cannot finish, and a ref that does not resolve to a commit stop the push. A push that only deletes refs passes before anything else is checked.
- **Out of scope.** `git push --no-verify`; text written on GitHub, such as pull request bodies, comments and squash-merge messages; binary contents and Git LFS objects; submodule history; before Git 2.54, a repository with its own `core.hooksPath`; and clients that bundle a Git older than 2.54, which ignores config-based hooks. No server-side check is assumed, since the public repository is often someone else's project.
- Nothing is placed in the public repository.

## CLI

```text
sidecar new <checkout> [--name foo-local] [--public <id>] [--template <name>] [--remote]
                                                       create a sidecar from the template and link it
                                                       (--remote creates it private and verifies that before pushing)
sidecar adopt <store> <checkout> [--public <id>]       add a manifest to an existing sidecar and link it
sidecar link [<checkout>] [--allow-name]              create or repair the connection (idempotent)
sidecar unlink [--dry-run]                             remove the clone's link and the items the tool owns
sidecar doctor [--global]                              check the manifest, link, ignore rules, ownership records,
                                                       unfinished unlinks, the sidecar's own ignore rules and visibility,
                                                       hook registration, Codex write access, handoff and translations
sidecar hook <agent> <event>                           entrypoint for the hooks
sidecar handoff check|lint
sidecar tr status [<src>...] | record <src> --source-sha <sha> | promote [<src>...] [--dry-run] | prune [--dry-run]
sidecar guard <git-hook> [args...]                     entrypoint for the Git hooks
sidecar where public [<checkout>]|store               print either path, for scripts in the sidecar
sidecar codex [args...]                                check .codex/, then start Codex with --add-dir <sidecar>
sidecar setup <agent>|git [--exe <path>]               print the global hook snippet, or the Git config one
```

- **Where `new` puts the sidecar.** In the checkout's parent directory, named after the checkout's directory with `-local` appended, unless `--name` gives another name. This is only a default: `adopt` takes a sidecar at any path under any name, and the tool never infers a link from names. The link is `oss-sidecar.store` and its check against `public`.
- **Agents and templates.** `link` connects all three agents; there is no choice per agent. `new` takes `--template <name>` from `~/.config/oss-sidecar/templates/`, or else the built-in template.
- **Output.** `doctor`, `tr status`, `handoff check` and `handoff lint` print one line per finding, starting with its state, and exit 0 when nothing needs attention, 1 when something does, and 2 when they could not check, for example on a link that fails its check. `--dry-run` prints the actions without taking them.
- **Finding the checkout.** Run from the sidecar without an argument, `link` looks in two places: the directory beside the sidecar named after the last component of `public` (`foo` for `github.com/example/foo`), and, when `ghq` is installed, the repositories in `ghq list -p`, under every root `ghq root --all` names, whose path below their root equals `public`. A candidate counts only at the root of its working tree, a clone found in both places counts once, and each is checked against `public`. With exactly one, it links that one. With none or several, it asks for the checkout, and fails when there is no terminal. When `ghq` is missing or fails, it says so, so that finding none is not taken for a full search. A candidate with no remote is never linked by this search, since `public` cannot be checked against it. A checkout in neither place is not found; pass its path. Run from a linked checkout, `link` repairs every worktree of the clone it can reach. Run from a checkout that is not linked yet, it says to run it from the sidecar.
- **`setup`** prints JSON to merge into the agent's user configuration: the `hooks` object for Claude Code and Codex, and the named `oss-sidecar` entry for Antigravity. `setup git` prints the [guard](#guard)'s entries for your global Git config instead. Each command runs the prelude and then the executable that `--exe` names, or else the `sidecar` on `PATH`, written from `"$HOME"` when it is under the home directory, so the snippet suits any user name. Applying it is yours (invariant 5).
- **`where`** serves scripts in the sidecar. `where store` prints the sidecar's root, from the sidecar or from a linked checkout. `where public` prints the current worktree's root in a checkout, and in the sidecar the one checkout that the same search as `link` finds; with none or several it fails without asking. `where public <checkout>` checks the given checkout against `public` and prints its root. The sidecar keeps no list of its clones.
- **Another machine.** Clone both repositories, side by side or with `ghq get`, and run `sidecar link` from the sidecar. Git brings the manifest, `config.md` and the handoff notes, and `link` rebuilds the connection items and their records. Translations, their records and `.state/` are ignored in the sidecar and stay on each machine: a new machine starts with no translations, `tr status` lists every document, and a lost machine takes its translations with it. Hook registration, agent trust and Claude Code's saved permissions are per machine as well.
- **`new --remote`** shows the `host/owner/name` of the sidecar repository it will create and asks first. It creates it with `gh repo create --private` and checks that `gh repo view` reports that repository as `PRIVATE`. It then adds the remote, checks that `git remote get-url --push --all`, which applies `insteadOf` and `pushInsteadOf`, resolves it to that repository alone, and pushes through that remote with an explicit refspec. A URL given to `git push` directly is rewritten the same way, so checking the literal URL would not hold (measured: `git-guard-edges`). Otherwise it removes the remote and pushes nothing. The visibility is as of that check.
- **`doctor`** changes nothing of the tool's, of the checkout or of the sidecar; the programs it runs, such as `codex features list`, `$SHELL -c true` and `ssh -G`, still do what they do. Like a hook, it lets no partial clone fetch missing objects; `link` and `unlink`, which write anyway, let Git fetch. Its advice follows what `link` would do, and a path `link` cannot act on, such as one a `.gitignore` negation un-ignores, is reported as such. Run in a linked checkout, it checks the link and, when the link checks out, the sidecar, each reachable worktree's connection items against the ownership records, the settings file Claude Code reads, whether Git runs the guard's hooks there, and every ownership record, those of worktrees it cannot reach included, since `unlink` stops short of them. A connection item the tool made that is tracked is reported: the index or a commit then holds the sidecar's path. From a linked worktree of a clone with a separate Git directory, the main checkout's settings cannot be checked, which counts as not checked. Run in the sidecar, it checks the sidecar alone: the manifest, `config.md`, that `.state/` is an ignored and untracked directory, uncommitted changes to `config.md` or the manifest, and failures in `.state/hook-errors.log`, one per line, which you delete once read. In a clone with no link but ownership records, it reports the unfinished `unlink` and checks the guard's hooks. Elsewhere it fails, unless `--global` asks only for the hook registration: for each agent whose configuration directory exists, every event the snippet registers, its executable, and whether the handler and its matcher still equal what `setup` prints; Claude Code's `disableAllHooks` and Project instructions; a disabled Antigravity entry; for Codex the hooks in `hooks.json` and in `config.toml`, and what is under [Weak points](#weak-points); that `$SHELL -c true` exits 0 and prints nothing; and, outside a clone the guard checks, the guard's hooks in the global and system Git config. Each module adds its own checks.
- **Visibility.** `adopt` and `doctor` check, when `gh` is available, that the repositories the sidecar's push URLs name are private, and say so when they cannot check.

## Adopting a hand-built sidecar

1. `sidecar adopt` adds a manifest. Allow rules already in the checkout's `settings.local.json` stay there, under Claude Code's own management. Existing connection symlinks and settings entries are used but not recorded, so `unlink` leaves them. It refuses while `.state/` or `translations/` is tracked in the sidecar, and adds both to the sidecar's `.gitignore`. State files of a hand-built guard are not read; with no persistent record yet, existing translations need `tr record` before `tr status` treats them as matching.
2. Hooks move from the checkout's `settings.local.json` to the global dispatcher.
3. `link` creates `.codex/config.toml` and the Claude Code deny entry for `.codex/` where `.codex/` is absent. A hand-built `.codex/` that differs from the tool's file, even by a comment, is foreign: `link` reports it, and `sidecar codex` refuses to start until you remove it after review and run `sidecar link`. The tool does not add trust; a checkout that already has it also gets the grant on launches that bypass `sidecar codex`.
4. Once the dispatcher's injection reaches Claude Code and Codex in that checkout, remove the old `CLAUDE.local.md` and `AGENTS.override.md` by hand. Until then, `CLAUDE.local.md` can keep Claude Code from reading the project's `AGENTS.md`. The tool does not guess which files a hand-built setup generated.
5. Once Codex sessions in linked checkouts get their grant from `sidecar codex` or option 3, remove the sidecars from the user-level `writable_roots`, keeping any other entries, so new Codex sessions in unlinked repositories are no longer granted any sidecar. Codex sessions started before the change keep their grant when resumed.

## Implementation

- **Language**: Python 3.14 or later, with the standard library only, to keep hook startup light; this also avoids the startup cost of `uv run`. Installed with `uv tool install` as `~/.local/bin/sidecar`. The hooks' prelude is shell, so an unlinked repository never starts Python.
- **Layout**, under `src/oss_sidecar/`:
  - `manifest.py` and `public.py`: the manifest, and matching `public` against remotes
  - `link.py`, `unlink.py` and `connection.py`: git config, connection files, ignore checks
  - `ownership.py`: ownership records and the clone-wide lock
  - `items.py`: what a worktree's `GEMINI.md` and `.codex/` are, and whether they are the tool's, for both `link` and `doctor`
  - `locate.py` and `where.py`: finding the checkout from the sidecar, for `link` and `where`
  - `prelude.py`: the shell preludes of registered hook commands
  - `entry.py`: the executable, which routes `sidecar hook` before importing the rest, since Antigravity starts it for every model call
  - `hook.py`, `deadline.py` and `session_start.py`: the dispatcher, the per-call deadline, and the SessionStart injection
  - `hook_workspace.py`: finding the linked worktree for a hook call and checking its link
  - `state_paths.py`, `session.py` and `events.py`: the sidecar's `.state/`, the state file per session, and PostToolUse, Stop and the next turn's context
  - `translation_hooks.py`: the translations module in hooks, the reminder after a write and Stop's continuation
  - `doctor.py`: the checks behind `sidecar doctor`
  - `markdown.py`: what the tool reads of Markdown, for `handoff lint` and translations
  - `agents/{claude,codex,antigravity}.py`: payload translation, whether the pointer and a grant sentence are injected, output, the `setup` snippet
  - `modules/{handoff,translations,guard}.py`
- **Git**: 2.36 or later, for `git worktree list --porcelain -z`; older versions are refused with that reason. The guard's config-based hooks need 2.54 (see [guard](#guard)).
- **Templates**: the tool ships a minimal one, and reads personal ones from `~/.config/oss-sidecar/templates/`. The tool does not choose any language: which language the sidecar or the handoff's sections use is the template's choice.
- **Not supported**: a bare repository with worktrees, which has no main checkout root for `settings.local.json`.
- **Tests**:
  - unit tests with fixtures shaped like the payloads the probes captured, filled with synthetic values. Raw captures hold absolute paths and prompts, so they are never committed
  - an integration test that runs new, link and guard in throwaway repositories. Run the tests with `python3 tests/run.py`, which spreads them over one worker process per CPU, since most of a test's time is spent waiting for the Git commands it starts; `PYTHONPATH=src:tests python3 -m unittest discover -s tests` runs them in one process
  - `probes/run.py` stays as the check that new sessions really load what the tool sets up. Run it whenever an agent's version changes.

## Not measured yet

- **Antigravity global hooks**: whether `~/.gemini/config/hooks.json` works in the CLI, the IDE and Antigravity 2.0.
- **Antigravity IDE and 2.0**: whether they write outside the workspace.
- **Codex**:
  - whether the desktop app reads the checkout's `.codex/config.toml` and runs global hooks
  - launches from session managers, including automatic restore
  - SessionStart with `source: "clear"` and after a manual `/compact`
  - the same paths with the hook registered in `~/.codex/hooks.json` instead of per run
- **Claude Code**:
  - whether an `Edit(/.codex/**)` deny stops a program that opens the file itself, and how auto mode treats an edit to `.codex/`
  - whether an open session stops writing the sidecar once `unlink` removes its entry from `settings.local.json`
  - whether the model reads `config.md` again after compaction or resume, and follows the injected path when the first request is a question rather than an edit
  - UserPromptSubmit's `additionalContext`, known from the docs only
  - hooks in a worktree session started from the desktop app, where the docs say hooks run in the main checkout and `cwd` names the worktree
  - which notices reach a subagent, and whether the main agent learns of them
- **Concurrent writes**: a save by Claude Code to `settings.local.json` while `link` writes it.
- **Antigravity with a tracked `GEMINI.md`**: whether the injected pointer is followed beside the project's file.
- **Antigravity notices**: a Stop notice held for the next `PreInvocation`; SessionStart beside a tracked `GEMINI.md`, and whether its injection survives when a long conversation is summarized.
- **Hook latency**: the dispatcher's time in an unlinked repository, a linked one and a large checkout, which will replace the starting budgets.

## Running the probes

```sh
python3 probes/run.py --list
python3 probes/run.py --out <dir> <scenario>...
```

- The probes register hooks for one session only: `--settings` for Claude Code, `-c hooks.<Event>=...` with `--dangerously-bypass-hook-trust` for Codex, and a throwaway workspace's `.agents/hooks.json` for Antigravity.
- `codex-project-trust` adds a trusted project to `~/.codex/config.toml`. `codex-resume-grant-removed`, `codex-trusted-layer-reach` and `codex-branch-replaces-config` need a checkout Codex already trusts, passed in `OSS_SIDECAR_TRUSTED_CHECKOUT`, and leave linked worktrees and branches in that checkout. `agy-write-untrusted` and `agy-write-untrusted-add-dir` leave a directory in the system temp directory. Codex scenarios also run the hooks in your `~/.codex/hooks.json`. The sessions the probes start also stay in each agent's session history.
- `run.py` exits 0 when the scenarios ran, not when they matched the expected result. Read each scenario's `summary.json` or `steps.json` to judge it.
- Most Claude Code scenarios pass `--setting-sources project,local` to leave your settings out. That also leaves out `~/.claude/CLAUDE.md` as user memory, and a repository under the home directory then probably has it as a `.claude/CLAUDE.md` above it, as an ancestor's `.claude/CLAUDE.md` stopped `AGENTS.md` in `claude-agents-md-ancestor-dot-claude`: there, a lone `AGENTS.md` was not read (measured: `claude-agents-md-alone`, against `claude-agents-md-user-settings`).
- Keep `--out` outside Claude Code's session scratchpad. Claude Code does not read a `CLAUDE.local.md` inside it, or one that points into it, and says so only in the `--debug-file` output.
- Check obedience, not disclosure. Codex declined to repeat a developer message, so ask it to follow the injected instruction instead.
- The injected wording decides whether Codex follows `config.md`. Change the text under [Injected context](#injected-context) only together with the `*-pointer-read-*` scenarios.
- Codex truncates tool output before the model sees it. To force an automatic compaction, pad the prompt rather than print a long command output.
- Antigravity updates itself at launch. `run.py` records the versions before and after each scenario; check them.
- `agy --dangerously-skip-permissions` was blocked by Claude Code's auto mode when the probes ran from Claude Code. `--mode accept-edits` is enough to write inside a throwaway workspace.
