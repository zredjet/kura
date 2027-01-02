#![no_main]
//! レシピのファイル（`.kurarecipe`。M14 段 1）を読み、書いて読み直し、決まったヘッドの文書と入力の形と素材の設定で適用する。
//! 自前のコードの panic と `Internal` を見つける。

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Err(e) = kura_test_support::testing::fuzz_recipe(data) {
        panic!("{e}");
    }
});
