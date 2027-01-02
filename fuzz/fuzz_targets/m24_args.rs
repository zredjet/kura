#![no_main]
//! M24 段 7 の構造化引数ファズ：`image.transform` v1・`image.perspective` v1・`image.warp` v1・`image.liquify` v1
//! （全 9 形式・`260×260` 複数タイル境界・無効化ノード・浮動小数整数・隠し引数・0 ダブ微小チャンク分割 E21・
//! 小容量／0 容量 `NodeCache` での `OpState` 退避フォールバック）および `SelectionTransform` 外殻 `mix` ダイヤモンド・
//! `SpaceMap::Reset` メタデータ破棄を検証する（`kura_test_support::testing::m24_args`）。

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Err(e) = kura_test_support::testing::fuzz_m24_args(data) {
        panic!("{e}");
    }
});
