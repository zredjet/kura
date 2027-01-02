#![no_main]
//! ダイナミクス（audio.compress v1・audio.limit v1・audio.eq v2 の動くバンド）の引数だけを変異させて、短い音声に適用する
//! （M18 段 6。`kura_test_support::testing::dyn_args`）。自前のコードの panic・NaN・範囲の外を受け付けること・2 回で値が違うこと・
//! 区間の切り方による値の違い・圧縮量の系列の値を見つける。このバイナリの確保を数え、描く間の確保のピークが見積もりの内かも見る。

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::Once;
use std::sync::atomic::{AtomicU64, Ordering};

use kura_test_support::testing::dyn_args::{dyn_args_case, dyn_args_warm_inputs};
use kura_test_support::testing::eq_args::HeapMeter;
use libfuzzer_sys::fuzz_target;

struct Counting;
static CUR: AtomicU64 = AtomicU64::new(0);
static PEAK: AtomicU64 = AtomicU64::new(0);

fn grow(n: usize) {
    let c = CUR.fetch_add(n as u64, Ordering::Relaxed) + n as u64;
    PEAK.fetch_max(c, Ordering::Relaxed);
}

// SAFETY: System にそのまま渡し、成功した確保の大きさを数えるだけ。
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        // SAFETY: 呼び出し側の規約をそのまま System に渡す。
        let p = unsafe { System.alloc(l) };
        if !p.is_null() {
            grow(l.size());
        }
        p
    }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        // SAFETY: 呼び出し側の規約をそのまま System に渡す。
        let p = unsafe { System.alloc_zeroed(l) };
        if !p.is_null() {
            grow(l.size());
        }
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        // SAFETY: 呼び出し側の規約をそのまま System に渡す。
        unsafe { System.dealloc(p, l) };
        CUR.fetch_sub(l.size() as u64, Ordering::Relaxed);
    }
    /// 伸ばす・縮めるときは、新しい領域にコピーしてから古い領域を返すとみなす（その間は両方を持つ）。
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        // SAFETY: 呼び出し側の規約をそのまま System に渡す。
        let q = unsafe { System.realloc(p, l, n) };
        if !q.is_null() {
            grow(n);
            CUR.fetch_sub(l.size() as u64, Ordering::Relaxed);
        }
        q
    }
}

#[global_allocator]
static ALLOC: Counting = Counting;

struct Meter;

impl HeapMeter for Meter {
    fn current(&self) -> u64 {
        CUR.load(Ordering::Relaxed)
    }
    fn reset_peak(&self) {
        PEAK.store(CUR.load(Ordering::Relaxed), Ordering::Relaxed);
    }
    fn peak(&self) -> u64 {
        PEAK.load(Ordering::Relaxed)
    }
    /// 描くプール（rayon の大域のプール）のスレッドの数（`RAYON_NUM_THREADS` があればその数）。
    fn tasks(&self) -> u64 {
        std::env::var("RAYON_NUM_THREADS")
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .filter(|n| *n > 0)
            .unwrap_or_else(|| std::thread::available_parallelism().map_or(1, |n| n.get() as u64))
    }
}

static WARM: Once = Once::new();

fuzz_target!(|data: &[u8]| {
    WARM.call_once(|| {
        for input in dyn_args_warm_inputs() {
            let _ = dyn_args_case(&input, None);
        }
    });
    if let Err(e) = kura_test_support::testing::fuzz_dyn_args_with(data, Some(&Meter)) {
        panic!("{e}");
    }
});
