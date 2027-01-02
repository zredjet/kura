#![no_main]
//! M23 段 7 の構造化引数ファズ：`paint.actions` v2 の柔らかいブラシ／柔らかい消しゴム（全 15 合成×全 9 形式）・
//! グラデーション（線形／円形／角度＋ブルーノイズ RPDF ディザ・2〜32 点）・修正 6 種（チャンク分割 E21 1 ビット一致・
//! 0 ダブ微小区間・`Heal` 透明隣接 Neumann／狭ネック／孤立島／`MAX_HEAL_BBOX_AREA` 境界）・`Op::migrate(1)`・
//! `EditSession::preview_continue_if` ランダム編集列を検証する（`kura_test_support::testing::m23_args`）。

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Err(e) = kura_test_support::testing::fuzz_m23_args(data) {
        panic!("{e}");
    }
});
