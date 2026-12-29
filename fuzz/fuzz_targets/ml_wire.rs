#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    kura_core::ml_worker::fuzz::fuzz_ml_wire(data);
});
