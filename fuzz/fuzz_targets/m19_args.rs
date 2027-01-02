#![no_main]
//! M19 の全 19 操作（調整 12・効果 4・任意角回転 1・自動補正 2）の引数だけを変異させて、
//! 全 9 形式・小サイズ画像に適用する（M19 段 8。`kura_test_support::testing::m19_args`）。
//! 自前のコードの panic・範囲の外を受け付けること・2 回で値が違うこと・
//! 範囲の描画と全体の食い違い・プレビューレベル 1 の失敗を見つける。

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Err(e) = kura_test_support::testing::fuzz_m19_args(data) {
        panic!("{e}");
    }
});
