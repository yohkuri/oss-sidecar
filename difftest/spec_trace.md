# Design rules for the Rust port

Each row names a proposed Rust test. All are pending. When a test lands,
replace its name with the Cargo target and full test path used by
`trace.toml`. That ledger tracks Python tests separately. A row here gives
no coverage credit. The rows predate some decisions about the port: where one
differs from [Implementation](../docs/design.md#implementation) or the rest of
the design, the design wins, and a limit found only in a Python source file is
not a requirement. Check both sides of each boundary.

## Repository and manifest

| Design section | Rule to preserve | Proposed Rust test |
| --- | --- | --- |
| [Goal](../docs/design.md#goal) | Keep personal files in a separate repository outside the checkout. | `private_files_stay_outside` |
| [Invariants](../docs/design.md#invariants) | Write no tracked public file or global agent config. Never derive extra permissions from mutable instructions. | `link_invariants` |
| [Overview](../docs/design.md#overview) | Share the link across worktrees and keep machine paths out of the manifest. | `clone_scope` |
| [Lessons from hand-built sidecars](../docs/design.md#lessons-from-hand-built-sidecars) | Leave project instructions intact. Create neither `CLAUDE.local.md` nor `AGENTS.override.md`. | `project_rules_survive` |
| [Manifest](../docs/design.md#manifest) | Require `version` (supported value 1) and `public`. Tables enable modules. The guard always runs. | `manifest_schema` |
| [Manifest](../docs/design.md#manifest) | Require three distinct nonempty single-line handoff headings without outer whitespace or closing hashes, optional positive `max_section_lines`, BCP 47 `lang`, nonempty `suffix` without separators or controls, and literal nonempty single-line `forbid` entries. | `module_values` |
| [Manifest](../docs/design.md#manifest) | Hooks skip invalid modules and ignore unknown keys. For the supported version, `doctor` reports unknown keys. Invalid values prevent linking and invalid guard rules stop Git. | `invalid_modules` |
| [Manifest](../docs/design.md#manifest) | Keep link checks, guard, config context and any handoff table with unknown freshness. Skip other modules and repairs. Refuse `link` and the Codex wrapper. For a newer version, `doctor` recommends upgrading and omits unknown-key findings. | `future_manifest` |
| [Matching `public`](../docs/design.md#matching-public) | Match any first fetch URL after rewriting. Normalize HTTPS, SSH, scp-like and Git URLs, default ports, trailing slash then `.git`. Compare full paths, folding host case everywhere and path case only on `github.com`. | `public_identity` |
| [Matching `public`](../docs/design.md#matching-public) | Reject helpers, local paths and nondefault ports. Try `ssh -G` for unmatched SSH hosts (`git.py` gives it 5 s). Only explicit linking without remotes can establish a provisional binding. Any remote ends that fallback. | `remote_fallback` |

## Connection lifecycle

| Design section | Rule to preserve | Proposed Rust test |
| --- | --- | --- |
| [Linking](../docs/design.md#linking) | Connect all three agents together. | `connect_all` |
| [The link lives in `.git/config`](../docs/design.md#the-link-lives-in-gitconfig) | Read clone-local `oss-sidecar.store`. Check owner, public identity and real paths. Reject home or its ancestors and overlap with any worktree. A failed check prevents injection and repair. | `verified_store` |
| [Connection per agent](../docs/design.md#connection-per-agent) | Use SessionStart for Claude Code and Codex and an absolute `GEMINI.md` symlink for Antigravity. Warn above 24,000 bytes and reject oversized templates. | `agent_connections` |
| [Injected context](../docs/design.md#injected-context) | Codex wraps regular UTF-8 config up to 9,000 bytes if the whole context fits 10,000 bytes with the unknown verdict. Fall back to a pointer on overflow, symlink, read failure, invalid checkout UTF-8 or `</INSTRUCTIONS>`. | `inline_boundary` |
| [Injected context](../docs/design.md#injected-context) | Invalid UTF-8 in the store path suppresses all context. Include Codex grant advice. Give Antigravity the config pointer only without the expected link at launch. | `context_routes` |
| [Ignore checks](../docs/design.md#ignore-checks) | Before each mutation require absence from both the worktree index and `HEAD` plus exit 0 from `git check-ignore -q`. Reject a staged deletion still in `HEAD` even if ignored. Check directory slashes and negations. Add missing root patterns in a marked shared exclude block. | `ignore_before_change` |
| [Ownership](../docs/design.md#ownership) | Require a record plus symlink target, file SHA-256 or directory device, inode and available birth time. Keep shared entries and verified path in the common record. | `owned_identity` |
| [Ownership](../docs/design.md#ownership) | Record pending before exclusive creation and completion afterwards. Avoid symlink parents. Recheck before replacing, moving or deleting. Leave identical unrecorded items unowned. | `interrupted_creation` |
| [Ownership](../docs/design.md#ownership) | Move changed config aside in safe ignored, untracked state. Hooks report extras. `link` preserves them even across filesystems. | `preserve_foreign` |
| [`settings.local.json`](../docs/design.md#settingslocaljson) | Only `link` and `unlink` edit the effective Claude settings. Merge owned `additionalDirectories` and `Edit(/.codex/**)` deny entries only. Avoid symlinks, retry changed bytes and rename atomically. | `merge_settings` |
| [Unlinking](../docs/design.md#unlinking) | Lock the common file with `flock` and reread the link. Never delete the lock. Hook repair waits at most 1 s and reserves 1 s (`repair.py`). | `clone_lock` |
| [Unlinking](../docs/design.md#unlinking) | Read all records before removing local keys, then clean verified worktrees, shared settings and finally excludes. Keep Claude's deny while any `.codex/` it protects remains. Retain patterns hiding leftover untracked files regardless of ownership. Preserve unresolved entries for retry without the store. Report stashed connections. | `partial_unlink` |
| [Permissions](../docs/design.md#permissions) | Add no command grants or trust. Report uncommitted config or manifest changes through available notice channels. | `permission_scope` |
| [Worktree self-repair](../docs/design.md#worktree-self-repair) | Repair only toward the recorded store. Report missing recorded items. Create free unrecorded links, requiring the effective Claude deny before creating or completing the Codex directory. | `safe_repair` |

## Dispatcher and sessions

| Design section | Rule to preserve | Proposed Rust test |
| --- | --- | --- |
| [Hooks: one global dispatcher](../docs/design.md#hooks-one-global-dispatcher) | Clear repository selectors. Check local config in cwd and Claude's fallback `CLAUDE_PROJECT_DIR`. Exit 0 without dispatch if unlinked. Antigravity always dispatches using payload `cwd` and `workspacePaths`. | `prelude_scope` |
| [Deadlines and failures](../docs/design.md#deadlines-and-failures) | Share one monotonic budget including startup and children. SessionStart and Stop get 5 s, other events 2 s. Round up and add 2 s for setup. Terminate descendant groups then kill after 0.2 s (`deadline.py`). | `event_deadlines` |
| [Deadlines and failures](../docs/design.md#deadlines-and-failures) | Disable optional locks, fsmonitor and lazy fetch. Start no background work. | `hook_git` |
| [Deadlines and failures](../docs/design.md#deadlines-and-failures) | Exit 0 without continuing Stop. Return `{}` on malformed input. After finding a link, report check or call failures including timeouts to Claude Code and Codex users via `systemMessage` naming `sidecar doctor`. A failed link check gives no model context and returns `{}` at Antigravity SessionStart. Preserve prepared start context on later failure. Suppress child output. Log only with verified safe state and time left. | `neutral_failure` |
| [Deadlines and failures](../docs/design.md#deadlines-and-failures) | Use ignored untracked state per agent and session with IDs matching `[A-Za-z0-9_-]{1,128}`. Lock and rename. Prepare delivery before clearing notices. `session.py` resets reads over 1 MiB and rejects oversized writes. | `session_storage` |
| [Event mapping](../docs/design.md#event-mapping) | Use `session_id` with Claude `prompt_id` or Codex `turn_id`, and Antigravity `conversationId` with `invocationNum` 0 for a new turn. | `event_fields` |
| [Event mapping](../docs/design.md#event-mapping) | Extract Claude Write/Edit paths, Codex patch add/update/delete/move paths except nonzero exits, and successful Antigravity write/edit paths. Deliver Antigravity notices at PreInvocation. | `file_events` |
| [Event mapping](../docs/design.md#event-mapping) | Continue only once after complete checks with `stop_hook_active` false or Antigravity `executionNum` 0 and `NO_TOOL_CALL`. Missing or unexpected control fields prevent blocking. | `stop_once` |
| [Event mapping](../docs/design.md#event-mapping) | Notify on changed dirty path/status sets, resetting on clean. `events.py` shows `SHOWN = 5` paths and retains the newest `HELD_MAX = 20` notices per list. | `notice_limits` |
| [Event mapping](../docs/design.md#event-mapping) | Deliver held notices and changed branch or note context at UserPromptSubmit or the first PreInvocation. | `next_turn` |

## Codex

| Design section | Rule to preserve | Proposed Rust test |
| --- | --- | --- |
| [Codex write access](../docs/design.md#codex-write-access) | Scope the generated writable root to the verified store. | `project_grant` |
| [Options](../docs/design.md#options) | For new sessions the wrapper passes `--add-dir` even with project config inactive. In trusted checkouts verify the generated project grant both without the wrapper and alongside it. Never glob user roots. | `grant_modes` |
| [Trust is a permission of its own](../docs/design.md#trust-is-a-permission-of-its-own) | Never grant or request checkout trust. Warn about tracked project configuration before launch. | `trust_boundary` |
| [What option 3 depends on](../docs/design.md#what-option-3-depends-on) | Report user roots displaced by project `writable_roots`. | `replaced_roots` |
| [Keeping `.codex/` the tool's own](../docs/design.md#keeping-codex-the-tools-own) | Check every layer from root to cwd and main checkout counterparts. Refuse symlinks and untracked foreign content, including empty directories. Only the exact generated root config is allowed untracked. | `layer_walk` |
| [Keeping `.codex/` the tool's own](../docs/design.md#keeping-codex-the-tools-own) | Reject `project_root_markers` in user config, overrides or any selected profile and unreadable required configs. Include ignored directories in doctor scans but stop at nested project roots. | `root_markers` |
| [Operation](../docs/design.md#operation) | Add `--add-dir` for new sessions including `exec review`. Withhold for any `resume` or `fork` token before `--`. Reject directory changes, `--worktree`, `--remote` and unsupported subcommands. | `launch_grant` |
| [Operation](../docs/design.md#operation) | Parse options even around prompts. `-i` consumes values until an option. Allow unknown long options only as `--name=value`. Warn on version drift from 0.173.0 once per remembered version, otherwise every time (`codex_launch.py` allows 10 s for `--version`). | `argument_values` |
| [Codex instructions](../docs/design.md#codex-instructions) | Use only global SessionStart for Codex instructions. | `instruction_route` |
| [Mechanism](../docs/design.md#mechanism) | Register without a matcher. Repeat idempotent `additionalContext` on startup, resume, clear, compact and fork. | `repeated_start` |
| [Rejected alternatives](../docs/design.md#rejected-alternatives) | Leave user base instructions and project instruction files alone. | `no_overrides` |
| [Weak points](../docs/design.md#weak-points) | Prefer nonempty UTF-8 `CODEX_HOME`, else `.codex` under `HOME` or account home. Distinguish canonical explicit and lexical default hook paths. | `codex_home` |
| [Weak points](../docs/design.md#weak-points) | Query `hooks/list` with plugins disabled in a temporary directory. Report missing, failed or timed-out checks as unchecked. `codex_live.py` shares 10 s and caps lines at 16 MiB. `doctor.py` allows 20 s for features and 10 s for the shell. | `live_doctor` |

## Modules

| Design section | Rule to preserve | Proposed Rust test |
| --- | --- | --- |
| [Modules](../docs/design.md#modules) | Run enabled modules through the shared dispatcher. Keep full translation scans out of hooks. | `module_dispatch` |
| [handoff](../docs/design.md#handoff) | Strip `refs/heads/` before testing, encoding or shortening. Encode `/` as `%2F` for `[a-z0-9._/-]+` up to 100 encoded bytes. Otherwise collapse runs outside `[a-z0-9._-]` to underscores, take 40 bytes, append `+` and the first 16 lowercase hex digits of SHA-256 over the full ref. Check `refs/heads/feature/login` against `feature%2Flogin.md`. | `branch_name` |
| [handoff](../docs/design.md#handoff) | Use symbolic HEAD, the recorded rebase branch or branch-valued `BISECT_START`. Other detached heads have no note or writable translation set. | `effective_branch` |
| [handoff](../docs/design.md#handoff) | Compare full `branch:` and `head:`. Report missing separately, mismatch stale, both unborn or timeout unknown, otherwise fresh. Refuse cross-ref writes. | `note_verdict` |
| [handoff](../docs/design.md#handoff) | Check header order, derived name, blank preamble, allowed unique sections outside fences, closed fences and optional line cap excluding heading and trailing blanks. `modules/handoff.py` bounds header reads at 16 KiB per line. | `note_lint` |
| [handoff](../docs/design.md#handoff) | Never block for notes. Report other-branch writes immediately. At Stop report external edits and missing or stale notes after branch or HEAD changes. Derive live names from local branches, mapped remote refs excluding symbolic HEAD and worktrees. Never delete orphan notes. | `note_notices` |
| [translations](../docs/design.md#translations) | Include cached and nonignored untracked `.md` files except symlinks and `.untranslated` paths. Mirror suffixes per branch. Report collisions, file conflicts and `NAME_MAX` overflow without blocking. | `document_set` |
| [translations](../docs/design.md#translations) | Require the supplied source SHA-256, matching ATX levels and byte-identical fenced blocks. Store full ref, both digests, `lang` and `suffix`. Refuse foreign refs. Lock mutations and rename records only in safe ignored untracked directories. | `record_translation` |
| [translations](../docs/design.md#translations) | Require matching path, both digests and settings. Prefer the current set, then byte order. Distinguish matching, missing, stale, modified, excluded and unplaceable. | `matching_set` |
| [translations](../docs/design.md#translations) | Copy matching translations. Preserve edited or unrecorded destinations. | `promote_copy` |
| [translations](../docs/design.md#translations) | Prune only orphan sets. Keep live duplicates or the bytewise first orphan. Delete a translation only when an identical retained copy checks out; an edit meanwhile may be lost. | `prune_last_copy` |
| [translations](../docs/design.md#translations) | Skip unmerged files. Compare changed Markdown digests against the base. For paths absent from its list, compare with the saved `HEAD` at turn start or the last Stop. Count new or changed bytes, skip mode-only changes. Keep the base across repeated turn IDs and refresh after Stop. Skip detached, failed or oversized scans (`MAX_BASE = 200`). | `turn_base` |
| [translations](../docs/design.md#translations) | `translation_hooks.py` limits turn start, Stop scan and HEAD lookup to 1, 1.5 and 1 s respectively, reserving 0.5 s at start and 2 s at Stop. | `scan_budget` |
| [translations](../docs/design.md#translations) | Count file-tool writes including rename destinations and in-turn changes. Block once per write only for unchanged written bytes with a completed check and no matching translation. Never block on excluded or detached documents. | `block_once` |
| [translations](../docs/design.md#translations) | Hold facts for documents Stop could not continue for. Never hold a repeated request after continuation. Deduplicate file notices per document per turn or per session without turn IDs. | `deferred_notice` |
| [guard](../docs/design.md#guard) | A link or remaining owned entries activate the guard. Require an absolute `oss-sidecar.store` when linked. Its real path must match the last explicit `link` in the common ownership record. Reject even an otherwise valid different store. Fail closed on unverifiable links or invalid rules. An unreadable manifest omits forbidden words. Without a link check paths and names only. | `guard_activation` |
| [guard](../docs/design.md#guard) | Register pre-commit, pre-merge-commit, commit-msg and pre-push via config from Git 2.54, otherwise chain scripts preserving failure and push stdin. Skip unlinked clones without records. | `guard_registration` |
| [guard](../docs/design.md#guard) | Check absolute, home-relative and escaped paths, directory name and case-sensitive forbidden words. Only explicit linking can change the name exception. Preserve it on missing objects. | `match_literals` |
| [guard](../docs/design.md#guard) | Honor `GIT_INDEX_FILE`. Check added lines, new paths, symlink targets and owned copies by mode and content. Distinguish renames from copies. Recheck at commit-msg. | `staged_delta` |
| [guard](../docs/design.md#guard) | Treat NUL in the first 8,000 bytes as binary regardless of attributes. Re-read forced binary diffs as text when needed. | `binary_boundary` |
| [guard](../docs/design.md#guard) | Exempt changes already present in published merge parents using matching fetch URLs and refspecs under `refs/remotes/`. Use `MERGE_HEAD` or pre-merge `GITHEAD_` variables only at the appropriate stage. | `public_merges` |
| [guard](../docs/design.md#guard) | Check paths only in comments, no comments under `auto`. Stop at the exact scissors line. Check UTF-8 and configured text encoding. Scan saved messages in full. | `message_cut` |
| [guard](../docs/design.md#guard) | Allow deletion-only pushes before link checks. For updates reject a shallow boundary reached, an incomplete walk or a pushed ref that cannot resolve to a commit. Check destination names, tag chains, mergetags and commits against first parent or empty tree. Exclude available destination tips, destination tracking history only on exact fetch URL match, and public tracking history. | `push_walk` |
| [guard](../docs/design.md#guard) | Disable replacements, grafts, textconv and external diffs. Permit lazy fetch here. Batch 256 commits and 1,024 blobs, limiting owned-copy candidates to 4,096 bytes (`modules/guard.py`). | `stored_objects` |

## Commands and environment

| Design section | Rule to preserve | Proposed Rust test |
| --- | --- | --- |
| [CLI](../docs/design.md#cli) | Report all findings. Return 0 for clean, 1 for attention, 2 for failure even with findings or broken pipes, 130 for interruption. Guard blocks with 1, hooks return 0, Codex propagates its exit or returns 2 on launch failure. | `exit_status` |
| [CLI](../docs/design.md#cli) | Check sibling and all `ghq` roots, deduplicate verified roots with remotes. Select a single match. With zero or multiple matches, interactive `link` asks for a path. Noninteractive `link` and `where public` fail without prompting. `locate.py` allows 10 s per `ghq` call. | `discover_checkout` |
| [CLI](../docs/design.md#cli) | Only print snippets. Honor `--exe` or PATH and express home paths via `$HOME`. Dry runs describe actions without mutation. | `setup_output` |
| [CLI](../docs/design.md#cli) | Default to a main-checkout sibling ending in `-local`. Require a single-component name, regular config and manifest, valid known keys and no symlinks, special files, Git metadata or reserved root directories. | `new_template` |
| [CLI](../docs/design.md#cli) | Preflight before writes. Initialize without Git templates. Verify committed files, critical bytes and ignores. Remove only the new directory on initialization failure. Keep it on link failure. | `new_recovery` |
| [CLI](../docs/design.md#cli) | Before writes confirm host, owner and name at a terminal. Require 1–100 ASCII letters, digits or `-_.`, excluding `.`, `..` and case-insensitive `.git` or `.wiki` endings. Accept only HTTPS or SSH. | `remote_confirmation` |
| [CLI](../docs/design.md#cli) | Allow only `git init` keys locally before private creation. An extra key from a commit hook prevents creation and push. Recheck integer ID, full name, private flag, visibility and exact HTTPS URL. Before push allow only the same keys. Any extra key means zero push calls. Push only the recorded commit and branch before linking with isolated config, no redirects, hooks or extra tags. Add `origin` only after the push, over SSH only at the exact expected URL, and set the upstream. | `private_push` |
| [CLI](../docs/design.md#cli) | Distinguish HTTP 4xx rejection from unknown creation outcome. Preserve local work. Tell each stage on stderr as it comes. Allow 60 s per gh call and 300 s for push. | `publication_failure` |
| [CLI](../docs/design.md#cli) | Check push targets only on github.com or hosts with stored credentials. Isolate other hosts from token variables and redact credentials. `visibility.py` limits gh to 15 s and the check to 45 s. | `visibility_scope` |
| [CLI](../docs/design.md#cli) | Public or internal blocks adoption and needs attention in doctor. Unchecked permits adoption with notice and gives doctor 2. Skip lookup when there are no targets. | `visibility_result` |
| [Adopting a hand-built sidecar](../docs/design.md#adopting-a-hand-built-sidecar) | Require existing config, absent manifest and untracked state and translations. Add missing ignores, verify, then write manifest last without committing. Import only template module tables. Leave preexisting connections unowned. | `adopt_last` |
| [Implementation](../docs/design.md#implementation) | Require Git 2.45 or later. Exclude bare repositories with worktrees. Keep gh optional except for publication. | `platform_floor` |

## Evidence outside the test table

[What was measured][runs] records version-specific observations.
[Not measured yet][open] lists open questions. Follow
[Running the probes][guide] and `probes.tsv` for live checks. A Rust test
can check a hook response. Only a live probe can show how an agent used it.

[runs]: ../docs/design.md#what-was-measured-codex-cli-01720-unless-noted
[open]: ../docs/design.md#not-measured-yet
[guide]: ../docs/design.md#running-the-probes
