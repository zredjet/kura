#![no_main]
//! M20 で新設した全 3 操作（`image.blank`・`layer.blend`・`color.convert`）の引数・形式組・任意マスク・
//! ICC プロファイル・作業色空間を変異させて小サイズ画像に適用する（M20 段 8。`kura_test_support::testing::m20_args`）。
//! 自前のコードの panic・範囲の外を受け付けること・2 回で値が違うこと・範囲の描画やキャッシュの経路との食い違い・
//! プレビューレベル 1/2 の失敗を見つける。

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Err(e) = kura_test_support::testing::fuzz_m20_args(data) {
        panic!("{e}");
    }
});
