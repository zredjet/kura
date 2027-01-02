//! テスト検証用の順序付き副作用・ロック順序トレース（ADR-305）。
//!
//! 本番実行時は `AtomicU64::load(Ordering::Acquire)` 1 回のゼロオーバーヘッド（ロック取得・メモリ確保なし）で
//! バイパスされ、Cargo feature を一切追加せずに `SPEC-DEV-002` の feature 統合を維持する。
//!
//! 世代番号（偶数＝無効・奇数＝有効世代 `g`）を Mutex 内で再照合するため、`disable_and_take` → `enable`
//! をまたいで遅延到着した旧区間のイベントが次区間へ混入しない。

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};

/// `Library` / `Db` / `EditorStorage` 境界で観測可能な順序付き副作用・ロック遷移イベント。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SideEffectEvent {
    IngestReadAcquire,
    IngestReadRelease,
    IngestExclusiveAcquire,
    IngestExclusiveRelease,
    BlobPinAcquire([u8; 32]),
    BlobPinRelease([u8; 32]),
    DbWriteBegin,
    DbWriteCommit,
    DbWriteRollback,
    LedgerAnnouncePlace([u8; 32]),
    LedgerAnnounceDelete([u8; 32]),
    CasFilePlaced([u8; 32]),
    LedgerRegister([u8; 32]),
    LedgerRelease([u8; 32]),
    CasFileRemoved([u8; 32]),
    LedgerClearPending,
}

/// ライブラリインスタンス単位の順序付きイベント記録器（並列テスト間で完全独立・世代分離済み）。
#[derive(Debug, Default)]
pub struct SideEffectRecorder {
    /// 偶数＝無効、奇数＝有効（単調増加する世代番号）。
    state: AtomicU64,
    events: Mutex<Vec<SideEffectEvent>>,
}

impl SideEffectRecorder {
    /// 既存イベントをクリアして新しい有効世代で記録を開始する。
    pub fn enable(&self) {
        let mut guard = self.events.lock().unwrap_or_else(PoisonError::into_inner);
        guard.clear();
        let cur = self.state.load(Ordering::Relaxed);
        let next_odd = if cur & 1 == 1 {
            cur.wrapping_add(2)
        } else {
            cur.wrapping_add(1)
        };
        self.state.store(next_odd, Ordering::Release);
    }

    /// 記録を停止（次の偶数世代へ遷移）し、記録済みイベント列を時系列順に取り出す。
    pub fn disable_and_take(&self) -> Vec<SideEffectEvent> {
        let mut guard = self.events.lock().unwrap_or_else(PoisonError::into_inner);
        let cur = self.state.load(Ordering::Relaxed);
        if cur & 1 == 1 {
            self.state.store(cur.wrapping_add(1), Ordering::Release);
        }
        std::mem::take(&mut *guard)
    }

    /// 現在の有効世代スナップショットを返す（無効時は `None`）。
    #[inline]
    pub fn active_generation(&self) -> Option<u64> {
        let epoch = self.state.load(Ordering::Acquire);
        (epoch & 1 == 1).then_some(epoch)
    }

    /// 記録が有効なときだけイベントを追記する（無効時は単一アトミック読取で即復帰）。
    #[inline]
    pub fn record(&self, event: SideEffectEvent) {
        let Some(epoch) = self.active_generation() else {
            return;
        };
        self.record_for_generation(epoch, event);
    }

    /// 取得済み世代 `expected_gen` が現在も有効な場合のみ追記する（旧区間イベントの混入を遮断）。
    pub fn record_for_generation(&self, expected_gen: u64, event: SideEffectEvent) {
        if expected_gen & 1 == 0 {
            return;
        }
        let mut guard = self.events.lock().unwrap_or_else(PoisonError::into_inner);
        if self.state.load(Ordering::Acquire) == expected_gen {
            guard.push(event);
        }
    }
}
