#![no_main]
//! M22 段 7 の PSD レイヤー読み書き構造化ファズ：PSD v1 / PSB v2・圧縮 0/1/2/3・8/16bit `Lr16`・
//! 負／極端外接矩形・20B/28B/36B/38B マスク `-2`/`-3`・深い／不均衡 `lsct`/`lsdk`・不正 `luni`・
//! 未対応要素の無パニック／無 OOM 耐性、1 パス `shapes_batch`/`decode_batch` と個別 `shape`/`decode` の
//! 1 ビット完全一致、および `psd-kura-enc/1 → psd-kura-dec/1` 往復整合を検証する
//! （`kura_test_support::testing::psd_layers_fuzz`）。

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Err(e) = kura_test_support::testing::fuzz_psd_layers(data) {
        panic!("{e}");
    }
});
