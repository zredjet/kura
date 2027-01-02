#![no_main]
//! M21 で新設した全 8 マスク操作（`mask.shape`・`mask.paint`・`mask.combine`・`mask.refine`・`mask.wand`・
//! `mask.color_range`・`mask.fill`・`mask.erase`）の引数・形式組・`FixedRect`・`FixedPath`・`MaskStrokes`・
//! `Indexed8` 制約・角タイル範囲一致・`plan_level` ダミーキャリア・`apply_appended` を変異させて検証する
//! （M21 段 7。`kura_test_support::testing::m21_args`）。

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Err(e) = kura_test_support::testing::fuzz_m21_args(data) {
        panic!("{e}");
    }
});
