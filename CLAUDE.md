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
  3. 「コマンド」の 4 つを通してからコミットする。
  4. 完了報告を書き、画面表示の確認を人間に頼む。確認で見つかった直しは別のコミットにする。
- 各フェーズの最後に、PLAN.md に書かれた完了条件を満たしたかを、確認手順と一緒に報告する。
- 画面表示の成否（画像が出るか、位置が合うか、クリック位置が正しいか）は、あなたには見えない。
  確認用の手順と「何が見えたら成功か」を書き、判定は人間に任せる。見えていないものを成功と報告しないこと。
- 実測で分かった事実、決めたこと、PLAN.md と違った点は `NOTES.md` に追記する。
- PLAN.md 自体の書き換えは提案にとどめ、承認を得てから行う。

## 設計上の約束

- TUI フレームワーク（ratatui 等）は使わない。描画は Kitty graphics の APC と ANSI エスケープを直接書く。
  raw モードと画素サイズの取得だけ `crossterm` に任せる。キー・マウス・フォーカスの入力は stdin のバイト列を自前で解釈する
  （crossterm 0.29 の SGR マウスのパーサは、Rex の 0 始まりの画素座標で異常終了するため）。
- 非同期ランタイム（tokio 等）は使わない。入力・ソケット・ファイル監視はスレッドに分け、`std::sync::mpsc` でメインループに集める。
- 依存クレートは `mupdf`、`crossterm`、`clap`、`serde` / `serde_json`、`toml`、`base64`、`sha2`、`anyhow` に限る。
  これ以外を追加したいときは、理由と代替案（自前で書く場合の行数）を示して相談すること。
- SyncTeX のパーサは書かない。`synctex view` / `synctex edit` を子プロセスで呼び、出力をパースする。
- Rex 固有の処理は `src/rex.rs` に閉じ込める。`REX_BLOCK` がなければ Rex 連携を無効にし、Ghostty や Kitty でもビューワとして動くこと。
- Rex への依存は、CLI の `rex split` / `rex block focus` / `rex block rename` と、OSC 7501 / 7577 だけにする。
  `rex api call` の内部メソッドには依存しない。
- ソケット API は `{"method": ..., "args": {...}}` の 1 行 JSON で、Rex の block method と同じ形を保つ。
- ソケットパスは PDF の実パスから作る。ハッシュは Rust のバージョンに依存しないもの（FNV-1a などを自前で十数行）を使い、
  `std::collections::hash_map::DefaultHasher` は使わない。`XDG_RUNTIME_DIR` は使わない（macOS で未定義のことがあるため）。
- 目標規模は、Rust の実コード（テスト、空行、コメントを除く）で 2,300 行以内（任意の Lua モジュールを除く）。数え方は `NOTES.md` の Phase 1 の「相談の結果」にある。大きく超えそうなら、その前に相談すること。
- ローカルとリモート（Linux の Rex サーバー上）で同じコードが動くこと。OS 固有の分岐は最小限にする。

## モジュール

| ファイル | 責務 |
| --- | --- |
| `src/main.rs` | `clap` のサブコマンド `open` / `forward` / `call` |
| `src/config.rs` | `config.toml` と既定値 |
| `src/doc.rs` | MuPDF（ラスタライズ、強調、色反転、検索） |
| `src/layout.rs` | 連続レイアウトと座標変換（純粋関数） |
| `src/kitty.rs` | Kitty graphics の APC 生成（純粋関数） |
| `src/term.rs` | 端末の入出力 |
| `src/app.rs` | 状態、キーマップ、メインループ |
| `src/synctex.rs` | `synctex` の呼び出しとパース |
| `src/ipc.rs` | Unix ソケットと JSON の振り分け |
| `src/rex.rs` | Rex 連携 |
| `lua/rextexview/init.lua` | 任意。Rex のコマンドパレット用アクション |

## コマンド

```sh
cargo build --locked
cargo test --locked
cargo clippy --all-targets --locked -- -D warnings
cargo fmt --check
```

`git commit` の前に上の 4 つがすべて通ること。

## 依存のロック

上流のクレートが汚染されても紛れ込まないよう、依存は `Cargo.lock`（バージョンと SHA-256 のチェックサム）で固定する。

- `cargo` でビルド・テスト・実行・インストールするときは、必ず `--locked` を付ける（`cargo run --locked`、`cargo install --locked` も）。
  Cargo には `--locked` を既定にする設定がないので、コマンドに明示する。特に `cargo install` は、付けないと `Cargo.lock` を無視して最新のバージョンを解決し直す。
- `cargo update`、`Cargo.toml` の依存のバージョンや feature の変更、`Cargo.lock` が変わる操作は、指示があるときだけ行う。
  行ったら、変わったクレートとバージョンを示し、`NOTES.md` の「依存のロックとセキュリティチェック」の確認手順を通してからコミットする。
- 公開されてから日の浅いバージョン（目安 14 日未満）は、セキュリティ修正でない限り取り込まない（汚染されたバージョンは数日のうちに見つかり、取り下げられることが多いため）。

## テスト

- `cargo test` で検証するのは純粋関数（`synctex` の出力パース、`layout.rs` の座標変換、`kitty.rs` の APC 生成、
  OSC 7577 の `mac` 計算、キー入力の変換、ソケット API の振り分け）。
- 端末や Rex を必要とするテストは書かない。手動で確認する手順を `NOTES.md` に書く。
- テスト用の .tex は `tests/fixtures/` に置く（和文と英文を含む 2〜3 ページ）。

## 環境

- macOS（Apple Silicon）と Linux（x86_64）の両方で動かす。
- 必要なもの: Rust のツールチェーン、`mupdf` クレートのビルドに必要な C コンパイラと libclang、TeX Live（`synctex`）、Rex。
- エディタ側は Neovim + VimTeX（`g:vimtex_view_method = 'general'`）。逆方向検索は `nvim --headless -c "VimtexInverseSearch …"`。
