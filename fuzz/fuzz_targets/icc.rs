#![no_main]
//! ICC プロファイル読み取り・分類（M19 段 6。`imaging::icc`）に任意のバイト列を流し、
//! panic・分類の不整合・説明文の長さ上限超えを見つける。

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Err(e) = kura_test_support::testing::fuzz_icc(data) {
        panic!("{e}");
    }
});
