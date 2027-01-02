#![no_main]
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Err(e) = kura_test_support::testing::fuzz_m25_args(data) {
        panic!("m25_args: {e}");
    }
});
