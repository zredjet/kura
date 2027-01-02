#![no_main]
//! 自作の Ogg Vorbis の書き出し：先頭のバイトで設定（品質・レート・チャンネル・長さ）とメタデータ（ループ点・タグ）、
//! 残りを f32 のサンプルとして書き、すべての ogg のデコーダで読み直して長さ・レート・チャンネルを確認する。書いたコメント
//! （範囲の中のループ点だけ・名前の重複なし）と、読み直したメタデータも確認する。自前のコードの panic・`Internal` を見つける。

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Err(e) = kura_test_support::testing::fuzz_encode("ogg", data) {
        panic!("{e}");
    }
});
