# rextexview

Superlogical Rex のターミナルブロックで動く、LaTeX 執筆用の PDF ビューワ（Rust 製 TUI）。
vim 風のキー操作、SyncTeX の順方向・逆方向検索、Rex との連携（ラベル、OSC 7501 / 7577、`rex` CLI）を持つ。

設計・仕様・実装フェーズは `docs/PLAN.md` にある。作業前に必ず読み、記述と食い違う実装をしないこと。
PLAN.md と食い違う判断が必要になったら、実装する前に理由を添えて相談すること。

## 作業の進め方

- 1 回の依頼で進めるのは 1 フェーズだけ。次のフェーズには、指示があるまで手を付けない。
- 実装を終えたら、次の順で進める。
  1. `/simplify` を実行して、整理を反映する。
  2. `/code-review high` を実行して、見つかったバグを直す。
  3. 「Checks」の 4 つを通してからコミットする。
  4. 完了報告を書き、画面表示の確認を人間に頼む。確認で見つかった直しは別のコミットにする。
- 各フェーズの最後に、PLAN.md に書かれた完了条件を満たしたかを、確認手順と一緒に報告する。
- 画面表示の成否（画像が出るか、位置が合うか、クリック位置が正しいか）は、あなたには見えない。
  確認用の手順と「何が見えたら成功か」を書き、判定は人間に任せる。見えていないものを成功と報告しないこと。
- 実測で分かった事実、決めたこと、PLAN.md と違った点は `NOTES.md` に追記する。
- PLAN.md 自体の書き換えは提案にとどめ、承認を得てから行う。

## Documentation

- Write all documentation in English: `README.md`, everything in `docs/`, new documents, new sections, and new entries in `NOTES.md`.
  Existing Japanese text (`docs/PLAN.md`, earlier `NOTES.md` entries, the Japanese sections of this file) stays as it is unless translation is requested.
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
Unit test scope, fixtures and manual checks are also in `docs/testing.md`. Write the step-by-step manual procedures for a phase in `NOTES.md`.

## Dependencies

Follow `docs/git_conventions.md#dependencies` (always pass `--locked`, the 14-day rule, the verification in `docs/testing.md#dependency-verification`).
Run `cargo update`, change dependency versions or features in `Cargo.toml`, or do anything else that changes `Cargo.lock` only when instructed.
Afterwards, list the changed crates and versions before committing.

## Environment

Build and runtime requirements are in `README.md#requirements`; the editor setup is in `README.md#neovim--vimtex`. Both macOS (Apple Silicon) and Linux (x86_64) must work.
