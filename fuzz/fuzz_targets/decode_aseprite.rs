#![no_main]
//! aseprite のデコーダ（旧バージョンを含む）を、上限を絞って読む。自前のコードの panic・形と内容の食い違いを見つける。

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Err(e) = kura_test_support::testing::fuzz_decode("aseprite", data) {
        panic!("{e}");
    }
});
