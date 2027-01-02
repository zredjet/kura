#![no_main]
//! M22 段 7 の構造化引数ファズ：`layer.blend` v2 全 20 合成モード × 3 `composite`（`over`/`atop`/`mix`）
//! × 全 9 画素形式 × マスク × `Op::migrate(1)`（v1 移行／v2 専用キー `UnknownVersion` 拒否）、スキーマ 5
//! 非描画 `NodeMeta`・`Edit::SetNodeMeta`（`Engine::delta == Area::Empty`）、`Edit::SetMultiParams`
//! （原子的複数更新・重複拒否・無汚染ロールバック）を検証する（`kura_test_support::testing::m22_args`）。

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Err(e) = kura_test_support::testing::fuzz_m22_args(data) {
        panic!("{e}");
    }
});
