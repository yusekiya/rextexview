# Git conventions

## 1. Branch names

```
<type>/#<issue number>_<title>
```

- Write the title in kebab case (lower case, words separated by hyphens).
- Small changes that have no issue may be committed directly to `main` (see §4).

### Types

| Type | Use |
| --- | --- |
| `feature` | New functionality |
| `fix` | Bug fixes |
| `docs` | Documentation only |
| `refactor` | Code improvements without behavior changes |
| `test` | Adding or changing tests |
| `deps` | Dependency updates (`Cargo.toml` / `Cargo.lock`) |
| `release` | Preparing a release (title: the version, for example `v0.2.0`) |

### Examples

```
feature/#12_outline-view
fix/#15_selection-lost-after-reload
docs/#8_remote-setup-guide
deps/#20_update-mupdf
release/#7_v0.1.0
```

### Releases and tags

Releases are source-only: a tag and a GitHub Release with notes, without prebuilt binaries. Users
build a release with `cargo install --tag` (see the [README](../README.md#install)); the tagged
`Cargo.lock` fixes every dependency, MuPDF included, so a tag always builds the same code.

- Versions follow [Semantic Versioning](https://semver.org/). While the version is 0.x, a minor
  release may change the command line, `config.toml` or the socket API; say so in the release notes.
- Tags are `v<version>` (for example `v0.1.0`) and point to the merge commit of the release pull
  request on `main`.
- A release is prepared on a `release` branch with an issue: bump `version` in `Cargo.toml` (this
  changes only rextexview's own entry in `Cargo.lock`) and update the tag in the README install
  example. After the merge, the maintainer creates the tag and the GitHub Release.

Prebuilt binaries are planned after v1 and will be distributed under the AGPL v3 (see the
[README](../README.md#license)). Each such release must include the AGPL v3 text and the MIT
`LICENSE`, and must point to the exact source used for the build (the tagged commit, whose
`Cargo.lock` fixes the MuPDF version).

## 2. Commit messages

### Format

```
<title line>

<body (optional)>

Co-Authored-By: <model name> <noreply@anthropic.com>
```

- Write the whole commit message in English, both the title line and the body.
- Start the title line with an imperative verb (Add / Fix / Update / Implement / Remove, …).
- Append `(#<issue number>)` to the title when the commit belongs to an issue.
- In the body, explain why the change was made.
- Commits created by Claude end with a `Co-Authored-By` line naming the model that made them (for
  example `Claude Opus 5.5`).
- Commits made before the switch to English have Japanese messages. Do not rewrite them.

### Verbs

| Verb | Use |
| --- | --- |
| Add | New files, features or tests |
| Implement | Implementing a feature that is already designed |
| Update | Changing existing features or documentation |
| Fix | Bug fixes, and fixing code that disagrees with the design |
| Remove | Removing files or features |
| Bump | Changing version numbers or dependency versions |

### Examples

```
Add outline view (#12)

Show the PDF outline in a side list so long papers can be navigated
by section.

Co-Authored-By: <model name> <noreply@anthropic.com>
```

```
Fix selection lost after reload (#15)

The selection kept page-local coordinates from the old document.

Co-Authored-By: <model name> <noreply@anthropic.com>
```

### Before committing

- The four checks in [testing.md](testing.md#run-all-checks) must pass.
- Do not commit generated files (`target/`, PDFs and SyncTeX files under `tests/fixtures/`).
- Record measured facts and design decisions that the code cannot show in the relevant document in
  `docs/`, and how the change was checked in its issue or pull request.

## 3. Pull requests

- Keep the title short (70 characters or less).
- Include `## Summary` (bullet points) and `## Test plan` (a checklist) in the body. Name the manual
  checks from [testing.md](testing.md#manual-checks) that were done; screen output cannot be verified by
  unit tests.
- Add a `## Post-apply actions` section when something must be done by hand after merging (for example,
  updating the Rex trust rule).
- Write `Closes #<issue number>` in the body to close an issue.
- Contributions are accepted under the MIT License, the same as the rest of the source.

## 4. Direct commits to `main`

These may be committed to `main` without an issue, branch or pull request:

- Small documentation fixes (typos, restructuring without design changes)
- New tests that do not change behavior
- Adjustments of default values

## Dependencies

`Cargo.lock` pins every dependency by version and SHA-256 checksum, so that a compromised upstream
release cannot slip in.

- Pass `--locked` to every `cargo build`, `test`, `run` and `install`. Cargo has no setting that makes it
  the default, and `cargo install` ignores `Cargo.lock` without it.
- Change dependencies (`cargo update`, versions or features in `Cargo.toml`) only on a `deps` branch with
  an issue. List the changed crates and versions in the pull request, and run the
  [dependency verification](testing.md#dependency-verification).
- Do not take versions published less than 14 days ago unless they fix a security issue. Compromised
  releases are usually found and yanked within days.
- New dependency crates need a discussion in the issue first: give the reason and the alternative of
  writing the code in place, with its size.
- A new dependency must have a license that is compatible with the AGPL v3, because binaries combine
  it with MuPDF (MIT, Apache-2.0, BSD, ISC, MPL-2.0, LGPL-3.0, GPL-3.0 and AGPL-3.0 are fine; GPL-2.0-only
  is not).
