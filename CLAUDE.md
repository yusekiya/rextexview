# rextexview

A LaTeX PDF viewer (a Rust TUI) that runs in a terminal block of Superlogical Rex. It has vim-style keys,
SyncTeX forward and inverse search, and Rex integration (labels, OSC 7501 / 7577, the `rex` CLI).

Read `README.md` and the documents in `docs/` (listed in `docs/documentation.md`) before working.
If a change needs to depart from `docs/architecture.md`, consult with the reasons before implementing it.

## Workflow

- Work from a GitHub issue, one issue per request. Do not start another issue until asked.
  Branches, commits and pull requests follow `docs/git_conventions.md`.
- After implementing:
  1. Run `/simplify` and apply the cleanups.
  2. Run `/code-review high` and fix the bugs it finds.
  3. Pass the four checks (see "Checks"), then commit.
  4. Report what was done and ask the human to check the screen. Fixes found in that check go in a separate commit.
- You cannot see the screen (whether images appear, whether positions and click points are right).
  Write the check steps and what success looks like, and let the human judge. Never report something you have not seen as a success.
- Put measured facts and design decisions, with their reasons, in the relevant document in `docs/`;
  put the check procedures and results of a change in its issue or pull request.
- Changes to the design principles in `docs/architecture.md` are proposals until the human approves them.

## Documentation

- Write all documentation in English: `README.md`, everything in `docs/`, issues, pull requests and commit messages.
- Follow `docs/documentation.md` for what goes where. Explain why in the docs and leave how to the code; do not copy constants,
  argument lists or algorithms from the code into the docs. User-facing references (keys, CLI usage, `config.toml`) are updated in the same commit as the code.
- Branches, commit messages and pull requests follow `docs/git_conventions.md`.

## Design rules

The design principles and their reasons are in `docs/architecture.md` (modules: `docs/architecture.md#modules`). Do not implement against them.
In addition:

- Adding a crate beyond those listed in `docs/architecture.md#design-principles` needs a consultation first: give the reason and the alternative of writing it in place, with its line count.
- If the code is about to go well past the size budget (`docs/testing.md#size-budget`), consult before doing so.

## Checks

Run the four checks in `docs/testing.md#run-all-checks`; all must pass before every `git commit`.
Unit test scope, fixtures and manual checks are also in `docs/testing.md`. Write the step-by-step manual procedures for a change in its issue or pull request.

## Dependencies

Follow `docs/git_conventions.md#dependencies` (always pass `--locked`, the 14-day rule, the verification in `docs/testing.md#dependency-verification`).
Run `cargo update`, change dependency versions or features in `Cargo.toml`, or do anything else that changes `Cargo.lock` only when instructed.
Afterwards, list the changed crates and versions before committing.

## Environment

Build and runtime requirements are in `README.md#requirements`; the editor setup is in `README.md#vimtex-integration` and `README.md#other-editors`. Both macOS (Apple Silicon) and Linux (x86_64) must work.
