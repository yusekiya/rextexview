# Documentation policy

## Language

All documentation is written in English. This covers `README.md`, every file in `docs/`, new
documents, and new sections added to existing documents. Commit messages, issues and pull requests
are in English too (see [git_conventions.md](git_conventions.md#2-commit-messages)).

## What goes where

| Place | Content |
| --- | --- |
| `README.md` | What rextexview is, how to install it, and basic usage |
| `docs/` | Design decisions and their reasons, user-facing reference, and project conventions |
| Source code and doc comments | How things work: algorithms, exact values, message formats, edge cases |
| Commit messages | Why each change was made |
| Issues and pull requests | Progress of each change: plans, check procedures and their results |

## Avoid duplicating the code

Documentation that repeats the code drifts when the code changes. So:

- Explain why, and point to the module for how (for example "defined in `src/ipc.rs`") instead of
  copying constants, argument lists or algorithms.
- User-facing references are the exception: key bindings, command-line usage
  ([README](../README.md)) and configuration keys and defaults ([configuration.md](configuration.md)).
  Update them in the same commit as the code that changes them.
- Keep each fact in one document and link to it from the others.

## Documents

| Document | Topic |
| --- | --- |
| [architecture.md](architecture.md) | Design principles, modules, rendering, socket API |
| [synctex.md](synctex.md) | Forward and inverse search, coordinate systems, limitations |
| [rex-integration.md](rex-integration.md) | Rex features, restore after restart, remote hosts |
| [configuration.md](configuration.md) | `config.toml` reference |
| [testing.md](testing.md) | Running checks and tests, fixtures, manual checks, dependency verification |
| [git_conventions.md](git_conventions.md) | Branches, commits, pull requests, dependencies |
