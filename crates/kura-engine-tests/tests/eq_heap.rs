//! イコライザ（`audio.eq` v1）を描く間の確保のピークが、見積もり（`Engine::estimate` の描く間：作業領域 `work_bytes`・状態の表の
//! 解析・値）＋ 小さな定数の内（M17 段 9。docs/editing.md §12.10）。数える確保器（このテストのバイナリだけの
//! `#[global_allocator]`）で、ファズの対象 `eq_args` のシードと、ランダムな引数（`random_eq_params`：24 本・48 段の上限の前後・
//! 端の周波数と Q・M/S・直線位相）を、いろいろなレート・チャンネル・長さの音声で測る。ほかの確認（値・区間の切り方）も
//! 同じ入口（`testing::fuzz_eq_args_with`）で通る。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stderr
)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicU64, Ordering};

use kura_engine::determinism;
use kura_test_support::testing::eq_args::{
    EqArgsHead, HeapMeter, eq_args_case, eq_args_input, eq_args_seeds, eq_args_warm_input,
};
use kura_test_support::testing::fuzz_eq_args_with;
use kura_test_support::testing::region::{below, random_eq_params};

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

/// カウンター（`tasks` は描くプールのスレッドの数）。
struct Meter {
    tasks: u64,
}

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
    fn tasks(&self) -> u64 {
        self.tasks
    }
}

/// シードとランダムな引数を流し、見つけたものを返す。
fn run_all(meter: &Meter) -> Vec<String> {
    // 描くプール・パニックの受け手の初めの確保をピークに入れない
    eq_args_case(&eq_args_warm_input(), None).unwrap();
    let mut found = Vec::new();
    for (i, s) in eq_args_seeds().unwrap().iter().enumerate() {
        if let Err(e) = fuzz_eq_args_with(s, Some(meter)) {
            found.push(format!("{} スレッド・シード {i}：{e}", meter.tasks));
        }
    }
    let mut r = determinism::rng(0xE0_4EA9);
    let rates = [8_000u32, 22_050, 44_100, 48_000, 96_000, 192_000, 768_000];
    for i in 0..48 {
        let params = random_eq_params(&mut r);
        let head = EqArgsHead {
            rate: rates[below(&mut r, rates.len() as u64) as usize],
            channels: below(&mut r, 3) as u8,
            frames: below(&mut r, 6_001) as u16,
            // 長い音声（格子をまたぐ）は 8 回に 1 回
            signal: below(&mut r, 0x80) as u8 | if below(&mut r, 8) == 0 { 0x80 } else { 0 },
            chunks: below(&mut r, 256) as u8,
            sub: [below(&mut r, 256) as u8, below(&mut r, 256) as u8],
            mode: 0,
        };
        let data = eq_args_input(&head, &serde_json::to_vec(&params).unwrap());
        if let Err(e) = fuzz_eq_args_with(&data, Some(meter)) {
            found.push(format!(
                "{} スレッド・ランダム {i}：{e}\n{params}",
                meter.tasks
            ));
        }
    }
    found
}

/// ピークは大域のカウンターで測るので、このバイナリのテストはこの 1 本だけにする（並ぶと、ほかのテストの確保がピークに混ざる）。
/// 大域のプール（見積もりの処理の数はそのスレッドの数）と、1 スレッドのプール（見積もりが最も締まる）で測る。
/// スレッドの数は見積もりに渡すだけで、値の分け方には使わない。
#[test]
#[allow(clippy::disallowed_methods)]
fn eq_render_heap_stays_within_the_estimate() {
    let mut found = run_all(&Meter {
        tasks: rayon::current_num_threads() as u64,
    });
    let one = rayon::ThreadPoolBuilder::new()
        .num_threads(1)
        .build()
        .unwrap();
    found.extend(one.install(|| run_all(&Meter { tasks: 1 })));
    assert!(found.is_empty(), "\n{}", found.join("\n"));
}
