# Local instructions

These are my own instructions for working in this project. They add to the
project's AGENTS.md and do not replace it. Where the two disagree, ask me
before going on.

## Language

- Write code, identifiers, comments, commit messages and pull request text in
  English, as the project does.
- Keep file paths, command names, option names and error messages in their
  original form, even inside prose.
- Prefer short, plain sentences. Avoid idioms and wordplay that do not
  translate well, since several contributors read English as a second
  language.
- Spell out an abbreviation the first time it appears in a document, unless
  it is a command or a file name.

## Before changing code

- Read the module you are about to change, and the tests that cover it,
  before proposing a change. Say which tests cover it.
- For a change that touches more than one module, or adds a dependency,
  describe the plan first and wait for my answer before editing.
- Do not reformat code you are not otherwise changing. A diff should show
  only what the change needs.
- Do not rename public functions, command-line options or configuration
  keys without asking. Other projects call them.
- When a fix needs a workaround for a bug in a dependency, link the upstream
  issue in a comment beside the workaround.

## Tests

- Run the full test suite before saying a change is done, and report the
  result in numbers: how many tests ran, passed, failed and were skipped.
- Add a test for every bug fix. The test should fail without the fix; say
  whether you checked that it does.
- Keep tests independent of the network, of the clock and of the user's home
  directory. Use the fixtures under tests/fixtures for files and the fake
  clock helper for time.
- Do not mark a failing test as skipped or expected to fail to get a change
  through. Tell me instead.
- When a test is slow, more than a few seconds, say so, and suggest how it
  could be made faster without losing what it checks.

## Commits

- Follow Conventional Commits. Use one of feat, fix, docs, style, refactor,
  perf, test, build, ci, chore or revert.
- Keep the subject under 72 columns and start it in lower case.
- Explain in the body why the change is needed, not only what it does. Wrap
  the body at 72 columns.
- One logical change per commit. Split unrelated changes, even small ones.
- Do not commit, push, or open a pull request unless I ask. Show me the
  commit message first.
- Never commit generated files, local settings or anything with a
  credential in it. Check the staged files before every commit.

## Replies

End every reply you give in this project with this exact line:

Sidecar: OWNER-8152

## Reviews

- When I ask for a review, look for correctness first: wrong results,
  crashes, data loss, races and unhandled errors. Style comes last, and only
  where the project's own style guide says so.
- For each finding, give the file and line, what goes wrong, and an input or
  a sequence of steps that shows it.
- Separate what you checked from what you suspect. Do not present a guess as
  a fact.
- Do not apply fixes during a review. List them, and wait for me to choose
  which to apply.
- When a finding depends on behavior outside this repository, such as an
  operating system or a library version, name the version you assumed.

## Documentation

- Update the documentation in the same change as the behavior it describes.
  A change to a command-line option updates its help text and the manual
  page.
- Keep examples in the documentation runnable. When you change an example,
  run it.
- Write the changelog entry from the user's point of view: what changed for
  them, not which function moved.
- Do not add a section for something that is not built yet. Track it in an
  issue instead.

## Dependencies and tools

- Use the versions pinned in the lock file. Do not upgrade a dependency as a
  side effect of another change.
- Before adding a dependency, check its license, its last release and how
  many other packages it pulls in, and tell me what you found.
- Run the linter and the type checker that the project's CI runs, with the
  same options, before saying a change is done.
- Prefer the standard library when it does the job in a few more lines.

## Shell and files

- Do not run commands that need network access, administrator rights or a
  package manager's global install without asking.
- Do not delete files outside the repository. Inside it, list what you are
  about to delete and why before deleting more than one file.
- Use temporary directories for scratch files and remove them when done.
- Never print or log the contents of files that may hold credentials, such
  as .env files or key stores, even to check them.

## Errors and logging

- Report errors in terms of what the user tried to do and what they can do
  next. Keep the underlying error, such as the failing path or the exit
  status, in the message.
- Do not catch an exception only to log it and go on, unless the caller can
  really continue. Say why in a comment when it can.
- Log at debug level what a maintainer would need to reproduce a problem.
  Keep warnings for things the user should act on.
- Never write secrets, tokens or full environment dumps to a log, even at
  debug level.

## Performance

- Do not optimize without a measurement. When you claim a change is faster,
  give the numbers before and after, and how you measured them.
- Watch for work repeated in a loop that could be done once, such as reading
  the same file or compiling the same pattern.
- Keep startup fast. Import heavy modules where they are used, not at the
  top of a module that every command loads.

## Pull requests

- Give a pull request a title in the form of its main commit's subject, and
  a description that says what changes for users, how it was tested, and
  what is left out on purpose.
- Keep a pull request to one topic. When a review asks for an unrelated
  change, open a separate pull request for it.
- Reply to every review comment, either with the change made or with the
  reason it was not.
- Do not merge your own pull request, and do not force-push to a branch
  after review has started unless the reviewer agrees.

## Security

- Treat input from files, the network and the environment as untrusted.
  Validate it where it enters, not deep inside the code that uses it.
- Build shell commands as argument lists, never by joining strings.
- When you notice a security problem outside the task at hand, tell me
  instead of fixing it on the side.

## Asking

- When a request is ambiguous and the choice changes what you would do, ask
  one short question before starting. When it does not, pick the obvious
  option and say which you picked.
- When you stop before finishing, say what is done, what is left, and what
  you need from me.
- If something I ask for conflicts with these instructions, say so and ask
  which applies.
