//! 下書きを置くスレッド（docs/editing.md §12.12「下書き」。エディタごとに 1 つ）。
//!
//! - エディタはヘッドが変わるたび（確定・取り消し・やり直し）に、置く内容（ヘッドの文書のスナップショット・土台・待っている保存の
//!   ジョブ）か「捨てる」を要求する。要求は最新の 1 つだけを持つ（古いものは置かない）。
//! - 置くのは前に置いてから [`INTERVAL`] たってから（間引き）。文書を保存の形にして部品に分けて DB に書く（`drafts::save`）
//!   のはこのスレッドで、1 操作の往復に載せない（5 万本のブラシの文書の `to_graph` は約 24 ms）。
//! - エディタを閉じるときは、待っている要求をすぐ置いてから止める（[`Autosave::close`]）。アプリが落ちても、最後に置いた
//!   下書きから開き直せる（S17）。

use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use kura_engine::session::Snapshot;

use kura_core::edit::save::Base;
use kura_core::edit::storage::EditorStorage;

/// 下書きを置く間隔の下限。
pub const INTERVAL: Duration = Duration::from_secs(3);

/// 置く要求。
pub(super) enum DraftJob {
    /// ヘッドの文書（`snapshot`）と土台を置く。`after_job` はエディタが投入した保存のジョブ（`base` はその土台）。
    Put {
        snapshot: Snapshot,
        base: Base,
        after_job: Option<i64>,
    },
    /// 下書きを捨てる（保存したヘッドに戻った）。
    Discard,
}

#[derive(Default)]
struct Queue {
    pending: Option<DraftJob>,
    /// 書いている途中。
    busy: bool,
    /// 待たずにすぐ書く（閉じる・捨てる前）。
    flush: bool,
    stop: bool,
    /// ワーカースレッドが終了したか（並行 `close()` が全員終了を待つため）。
    exited: bool,
    last: Option<Instant>,
    /// 完了した書き込みの通し番号。
    write_gen: u64,
    /// 直近の書き込みが成功したか。
    last_write_ok: bool,
}

type Shared = Arc<(Mutex<Queue>, Condvar)>;

/// 下書きを置くスレッド。
pub(super) struct Autosave {
    shared: Shared,
    thread: Mutex<Option<JoinHandle<()>>>,
    /// スレッドを起動できなかったときに、その場で書くためのもの。
    storage: EditorStorage,
    item_id: i64,
    threaded: bool,
    /// 下書きを置かない（レシピの見本のモード。M14 段 7）。
    off: bool,
}

impl Autosave {
    /// アイテム `item_id` の下書きを置くスレッドを起動する（間隔は `interval`）。スレッドを起動できなければ、要求したときにその場で
    /// 書く。
    pub(super) fn start(storage: EditorStorage, item_id: i64, interval: Duration) -> Self {
        let shared: Shared = Arc::new((Mutex::new(Queue::default()), Condvar::new()));
        let (worker, st) = (shared.clone(), storage.clone());
        let thread = std::thread::Builder::new()
            .name("kura-edit-draft".into())
            .spawn(move || run(&worker, &st, item_id, interval))
            .map_err(
                |err| tracing::warn!(%err, "下書きのスレッドを起動できません（その場で書きます）"),
            )
            .ok();
        Self {
            shared,
            threaded: thread.is_some(),
            thread: Mutex::new(thread),
            storage,
            item_id,
            off: false,
        }
    }

    /// 下書きを置かないもの（レシピの見本のモード：見本のアイテムの下書きに触れない。スレッドは起動しない）。
    pub(super) fn off(storage: EditorStorage, item_id: i64) -> Self {
        Self {
            shared: Arc::new((Mutex::new(Queue::default()), Condvar::new())),
            thread: Mutex::new(None),
            storage,
            item_id,
            threaded: false,
            off: true,
        }
    }

    /// 下書き自動保存が無効か（レシピ見本モードなど）。
    pub(super) fn is_off(&self) -> bool {
        self.off
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Queue> {
        self.shared.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// 要求する（前の要求は置き換える）。
    pub(super) fn request(&self, job: DraftJob) {
        if self.off {
            return;
        }
        if !self.threaded {
            let _ = write(&self.storage, self.item_id, job);
            return;
        }
        let mut q = self.lock();
        q.pending = Some(job);
        self.shared.1.notify_all();
    }

    /// 間引きを待たずに即座に書き、書き終えるまで待つ（一時固定ブロブ保護用。M22 段 2）。
    /// 実際に下書きの書き込みに成功したときだけ `true` を返す（`off`・停止済み・DB 失敗時は `false`）。
    pub(super) fn request_immediate(&self, job: DraftJob) -> bool {
        if self.off {
            return false;
        }
        if !self.threaded {
            return write(&self.storage, self.item_id, job).is_ok();
        }
        let mut q = self.lock();
        if q.stop {
            return false;
        }
        let start_gen = q.write_gen;
        q.pending = Some(job);
        q.flush = true;
        self.shared.1.notify_all();
        while q.pending.is_some() || q.busy {
            q = self
                .shared
                .1
                .wait(q)
                .unwrap_or_else(PoisonError::into_inner);
        }
        q.flush = false;
        q.write_gen > start_gen && q.last_write_ok
    }

    /// 待っている要求を取り消す（下書きを捨てる前）。
    pub(super) fn cancel_pending(&self) {
        let mut q = self.lock();
        q.pending = None;
        // 書いている途中のものは書き終えるのを待つ（そのあとに捨てる）
        while q.busy {
            q = self
                .shared
                .1
                .wait(q)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// 待っている要求をすぐ書き、書き終えるまで待つ（テスト用）。
    #[cfg(test)]
    pub(super) fn flush(&self) {
        let mut q = self.lock();
        if q.stop {
            return;
        }
        q.flush = true;
        self.shared.1.notify_all();
        while q.pending.is_some() || q.busy {
            q = self
                .shared
                .1
                .wait(q)
                .unwrap_or_else(PoisonError::into_inner);
        }
        q.flush = false;
    }

    /// 待っている要求を書いてから止める（並行に呼ばれても全員がワーカー終了を待つ）。
    pub(super) fn close(&self) {
        if !self.threaded {
            return;
        }
        {
            let mut q = self.lock();
            q.flush = true;
            q.stop = true;
            self.shared.1.notify_all();
        }
        let handle = self
            .thread
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(handle) = handle {
            if handle.join().is_err() {
                tracing::error!("下書きのスレッドが異常終了しました");
            }
            return;
        }
        let mut q = self.lock();
        while !q.exited {
            q = self
                .shared
                .1
                .wait(q)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }
}

impl Drop for Autosave {
    fn drop(&mut self) {
        self.close();
    }
}

fn run(shared: &Shared, storage: &EditorStorage, item_id: i64, interval: Duration) {
    struct ExitGuard<'a>(&'a Shared);
    impl Drop for ExitGuard<'_> {
        fn drop(&mut self) {
            let (lock, cv) = &**self.0;
            let mut q = lock.lock().unwrap_or_else(PoisonError::into_inner);
            q.busy = false;
            q.exited = true;
            cv.notify_all();
        }
    }
    let _exit_guard = ExitGuard(shared);
    let (lock, cv) = &**shared;
    loop {
        let job = {
            let mut q = lock.lock().unwrap_or_else(PoisonError::into_inner);
            loop {
                if q.pending.is_some() {
                    let due = q
                        .last
                        .map_or(Duration::ZERO, |t| interval.saturating_sub(t.elapsed()));
                    if q.flush || q.stop || due.is_zero() {
                        q.busy = true;
                        break q.pending.take();
                    }
                    q = cv
                        .wait_timeout(q, due)
                        .unwrap_or_else(PoisonError::into_inner)
                        .0;
                } else if q.stop {
                    return;
                } else {
                    q = cv.wait(q).unwrap_or_else(PoisonError::into_inner);
                }
            }
        };
        let ok = if let Some(job) = job {
            write(storage, item_id, job).is_ok()
        } else {
            false
        };
        let mut q = lock.lock().unwrap_or_else(PoisonError::into_inner);
        q.busy = false;
        q.last = Some(Instant::now());
        q.write_gen = q.write_gen.wrapping_add(1);
        q.last_write_ok = ok;
        cv.notify_all();
    }
}

fn write(storage: &EditorStorage, item_id: i64, job: DraftJob) -> kura_core::Result<()> {
    let started = Instant::now();
    let r = match job {
        DraftJob::Put {
            snapshot,
            base,
            after_job,
        } => storage.save_draft(item_id, &snapshot.to_graph(), base, after_job),
        DraftJob::Discard => storage.discard_draft(item_id).map(|_| ()),
    };
    match &r {
        Ok(()) => tracing::debug!(
            item_id,
            ms = started.elapsed().as_secs_f64() * 1000.0,
            "下書きを置きました"
        ),
        Err(err) => tracing::warn!(%err, item_id, "下書きを置けませんでした"),
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use kura_core::edit::drafts;
    use kura_core::library::Library;
    use kura_engine::session::{EditSession, HistoryLimits};
    use kura_engine::{Digest, Engine, Graph};

    /// ヘッドの文書のスナップショット（反転を `n` 個）。
    fn snapshot(engine: &Engine, n: usize) -> Snapshot {
        let mut g = Graph::new_single();
        for _ in 0..n {
            g.push_linear(
                "image.flip",
                1,
                serde_json::json!({ "axis": "vertical" }),
                0,
            )
            .unwrap();
        }
        EditSession::open(engine, &g, Digest::default(), HistoryLimits::default())
            .unwrap()
            .head()
            .clone()
    }

    fn draft_root(library: &Library, item_id: i64) -> Option<Digest> {
        library
            .db()
            .read(|c| drafts::get(c, item_id))
            .unwrap()
            .map(|d| d.doc)
    }

    /// 間引き（間隔 1 時間）：1 回目の要求はすぐ置き、間隔の中の 2 回目・3 回目は置かずに最新の 1 つだけを持つ。閉じると待っている
    /// 最新の要求を置いてから止まり（S17 の前提：閉じても最後の下書きが残る）、閉じたあとの要求は何もしない。
    #[test]
    fn requests_are_thinned_and_the_last_one_is_written_on_close() {
        let dir = tempfile::tempdir().unwrap();
        let library = Arc::new(Library::create(&dir.path().join("L")).unwrap());
        let item = library
            .db()
            .write(|tx| Ok(kura_core_test_support::insert_item(tx, 1, [1; 32])))
            .unwrap();
        let engine = Engine::new().unwrap();
        let base = Base {
            hash: [1; 32],
            version: 0,
        };
        let put = |n: usize| DraftJob::Put {
            snapshot: snapshot(&engine, n),
            base,
            after_job: None,
        };
        let root = |n: usize| {
            kura_engine::doc_parts::split(&snapshot(&engine, n).to_graph())
                .unwrap()
                .root
        };
        let autosave = Autosave::start(library.editor_storage(), item, Duration::from_secs(3600));
        assert!(autosave.threaded);
        // 1 回目はすぐ置く
        autosave.request(put(1));
        let deadline = Instant::now() + Duration::from_secs(30);
        while draft_root(&library, item) != Some(root(1)) {
            assert!(Instant::now() < deadline, "1 回目の要求が置かれません");
            std::thread::sleep(Duration::from_millis(5));
        }
        // 間隔の中の要求は置かない（最新の 1 つだけを持つ）
        autosave.request(put(2));
        autosave.request(put(3));
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(draft_root(&library, item), Some(root(1)));
        // 閉じると、待っている最新の要求を置いてから止まる
        autosave.close();
        assert_eq!(draft_root(&library, item), Some(root(3)));
        assert!(
            library
                .db()
                .read(|c| kura_core::edit::store::doc_id_by_digest(c, &root(2)))
                .unwrap()
                .is_none(),
            "置き換えた要求は書かない"
        );
        // 閉じたあとの要求は何もしない（2 回閉じても何もしない）
        autosave.request(DraftJob::Discard);
        autosave.close();
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(draft_root(&library, item), Some(root(3)));
        library.close();
    }

    /// 並行 `close()` 回帰: 2 スレッドが同時に `close()` を呼んでも、2 番目の呼び出し元が
    /// ワーカー終了（最終 `DraftJob::Put` 完了）より先に返らないこと。
    #[test]
    fn concurrent_close_waits_for_worker_flush_to_finish() {
        use std::sync::Barrier;

        let dir = tempfile::tempdir().unwrap();
        let library = Arc::new(Library::create(&dir.path().join("L")).unwrap());
        let item = library
            .db()
            .write(|tx| Ok(kura_core_test_support::insert_item(tx, 1, [2; 32])))
            .unwrap();
        let engine = Engine::new().unwrap();
        let base = Base {
            hash: [2; 32],
            version: 0,
        };
        let put = |n: usize| DraftJob::Put {
            snapshot: snapshot(&engine, n),
            base,
            after_job: None,
        };
        let expected_root = kura_engine::doc_parts::split(&snapshot(&engine, 2).to_graph())
            .unwrap()
            .root;
        let autosave = Arc::new(Autosave::start(
            library.editor_storage(),
            item,
            Duration::from_secs(3600),
        ));
        autosave.request(put(1));
        autosave.flush();
        autosave.request(put(2));

        let barrier = Arc::new(Barrier::new(2));
        let a1 = Arc::clone(&autosave);
        let b1 = Arc::clone(&barrier);
        let lib1 = Arc::clone(&library);
        let t1 = std::thread::spawn(move || {
            b1.wait();
            a1.close();
            assert_eq!(
                draft_root(&lib1, item),
                Some(expected_root),
                "スレッド 1 の close() 返却時点で最終下書きが書かれていること"
            );
        });

        barrier.wait();
        autosave.close();
        assert_eq!(
            draft_root(&library, item),
            Some(expected_root),
            "スレッド 2 の close() 返却時点で最終下書きが書かれていること"
        );
        t1.join().unwrap();
        library.close();
    }
}
