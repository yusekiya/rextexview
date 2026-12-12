//! Rex 連携。Rex 外（`TERM_PROGRAM=rex` と `REX_BLOCK` がない）では何もしない。
//! Phase 1 では、画像の渡し方（`graphics.transfer = "auto"`）を決める判定だけを置く。
//! ラベル、OSC 7501 / 7577、`rex` CLI の呼び出しは Phase 4 で足す。

/// Rex のブロックの中で動いていれば、そのブロックの ID（`REX_BLOCK`）。
pub fn block() -> Option<String> {
    if std::env::var("TERM_PROGRAM").ok()? != "rex" {
        return None;
    }
    std::env::var("REX_BLOCK").ok().filter(|b| !b.is_empty())
}
