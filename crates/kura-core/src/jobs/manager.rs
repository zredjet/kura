//! ジョブの待ち行列と実行。スケジューラのスレッドが種類ごとの空きに合わせてジョブを取り出し、ジョブごとにスレッドで動かす。

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::sync::atomic::{AtomicI64, AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::store::{self, JobFilter, JobRecord};
use super::{JobEvent, JobId, JobKind, JobState, Throttle};
use crate::library::Library;
use crate::time::{format_utc, now_ms};
use crate::{CoreError, Result};

/// 進捗イベントの送り先。
pub type EventSink = Arc<dyn Fn(JobEvent) + Send + Sync>;

/// 進捗イベントの最小間隔。
const PROGRESS_INTERVAL_MS: i64 = 200;

/// スケジューラが待ち行列を見直す間隔（通知がなくても見直す）。
const RESCAN_INTERVAL: Duration = Duration::from_secs(2);

const RUN: u8 = 0;
const PAUSE: u8 = 1;
const CANCEL: u8 = 2;
const SHUTDOWN: u8 = 3;

/// ジョブの種類ごとの処理。
pub trait JobHandler: Send + Sync {
    /// ジョブを実行する。`ctx.control()` を区切りごとに確認し、一時停止・中止に応じる。
    fn run(&self, ctx: &JobContext) -> Result<JobEnd>;

    /// 待ち・一時停止のまま中止された（`run` を通らずに終わった）ジョブの後始末。状態を canceled にするのと同じ
    /// トランザクションで呼ぶ（`job` はそのジョブ、`input_json` はその入力）。既定は何もしない（保存のジョブは、投入前に
    /// 置いた文書の部品のフラグを置く。M12。一括は残りの対象の行を canceled にする。M14）。
    fn canceled_while_idle(
        &self,
        _tx: &rusqlite::Connection,
        _job: JobId,
        _input_json: &str,
    ) -> Result<()> {
        Ok(())
    }

    /// 失敗・中止したジョブをもう一度動かす（[`JobManager::retry`]）前の確認。状態を queued に戻すのと同じトランザクションで
    /// 呼び、エラーを返すと戻さない（`job` はそのジョブ、`input_json` はその入力）。既定は何もしない（一括は、同じ一括を戻す
    /// 一括と重ならないように確認する。M14 段 5）。
    fn check_retry(
        &self,
        _tx: &rusqlite::Connection,
        _job: JobId,
        _input_json: &str,
    ) -> Result<()> {
        Ok(())
    }
}

/// ジョブの終わり方。
#[derive(Debug, Clone, PartialEq)]
pub enum JobEnd {
    /// 完了。
    Done {
        result_json: String,
        message: Option<String>,
    },
    /// 一時停止（途中経過はジョブ側が保存済み）。
    Paused,
    /// 中止。
    Canceled { result_json: Option<String> },
    /// 譲る（`JobContext::should_yield` が真のとき）。queued に戻り、譲る相手が終わったら続きから動く（一時停止にはしない）。
    Yield,
}

/// 実行中のジョブへの指示。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Control {
    Continue,
    /// 区切りのよいところで止めて `JobEnd::Paused` を返す。
    Pause,
    /// 区切りのよいところで止めて `JobEnd::Canceled` を返す。
    Cancel,
}

/// ジョブの実行に必要なもの。
pub struct JobContext {
    record: JobRecord,
    inner: Arc<Inner>,
    library: Arc<Library>,
    control: Arc<AtomicU8>,
    sink: EventSink,
    throttle: Mutex<Throttle>,
    log: Mutex<Option<File>>,
}

impl JobContext {
    /// ジョブの ID。
    pub fn id(&self) -> JobId {
        self.record.id
    }

    /// 入力（jobs.input_json）。
    pub fn input(&self) -> &str {
        &self.record.input_json
    }

    /// 前回までの途中経過（jobs.result_json）。再開に使う。
    pub fn partial(&self) -> Option<&str> {
        self.record.result_json.as_deref()
    }

    /// ライブラリ。
    pub fn library(&self) -> &Library {
        &self.library
    }

    /// 一時停止・中止の指示を確認する。
    pub fn control(&self) -> Control {
        match self.control.load(Ordering::Acquire) {
            CANCEL => Control::Cancel,
            PAUSE | SHUTDOWN => Control::Pause,
            _ => Control::Continue,
        }
    }

    /// 譲る相手（[`JobKind::yields_to`]。登録されているものだけ）が動いている・待っているか。真なら区切りで
    /// `JobEnd::Yield` を返す（queued に戻り、譲る相手が終わってから続きから動く）。
    pub fn should_yield(&self) -> bool {
        let Ok(sched) = self.inner.sched.lock() else {
            return false;
        };
        self.inner.blocked(self.record.kind, &sched)
    }

    /// 進捗を送る（200ms より短い間隔の呼び出しは間引く）。
    pub fn progress(&self, progress: f64, message: &str) {
        let ready = self
            .throttle
            .lock()
            .map(|mut t| t.ready(now_ms()))
            .unwrap_or(true);
        if ready {
            (self.sink)(JobEvent {
                id: self.record.id,
                kind: self.record.kind,
                state: JobState::Running,
                progress: Some(progress.clamp(0.0, 1.0)),
                message: Some(message.to_string()),
                result_json: None,
            });
        }
    }

    /// 途中経過を保存し、結果ごと画面へ送る（題名がわかったときなど。間引かない）。
    pub fn checkpoint(&self, result_json: &str, progress: f64, message: &str) -> Result<()> {
        let (id, json, text) = (self.record.id, result_json.to_string(), message.to_string());
        let progress = progress.clamp(0.0, 1.0);
        self.library
            .db()
            .write(move |tx| store::save_partial(tx, id, &json, progress, &text))?;
        (self.sink)(JobEvent {
            id,
            kind: self.record.kind,
            state: JobState::Running,
            progress: Some(progress),
            message: Some(message.to_string()),
            result_json: Some(result_json.to_string()),
        });
        Ok(())
    }

    /// 途中経過のフラグだけを保存し、結果ごと画面へ送る（間引かない。進捗と一言は画面へ送るだけで DB に書かない：再開すると初めから
    /// 書き直すジョブでは、DB の進捗が一時停止・再開のイベントで前の回の値に戻してしまう）。
    pub fn mark(&self, result_json: &str, progress: f64, message: &str) -> Result<()> {
        let (id, json) = (self.record.id, result_json.to_string());
        self.library
            .db()
            .write(move |tx| store::save_mark(tx, id, &json))?;
        (self.sink)(JobEvent {
            id,
            kind: self.record.kind,
            state: JobState::Running,
            progress: Some(progress.clamp(0.0, 1.0)),
            message: Some(message.to_string()),
            result_json: Some(result_json.to_string()),
        });
        Ok(())
    }

    /// `kind` のジョブが待ち行列になければ投入する（取り込みのあとにサムネイルを作る、など）。
    pub fn ensure_queued(&self, kind: JobKind, input_json: &str) -> Result<Option<JobId>> {
        self.inner.ensure_queued(kind, input_json)
    }

    /// `should_skip(tx)` が偽のときだけ `kind` のジョブを投入する（同一 `JobKind` 上で複数ペイロード種別を識別する重複抑止用）。
    pub fn ensure_queued_unless(
        &self,
        kind: JobKind,
        input_json: &str,
        should_skip: impl FnOnce(&rusqlite::Connection) -> Result<bool> + Send + 'static,
    ) -> Result<Option<JobId>> {
        self.inner
            .ensure_queued_unless(kind, input_json, should_skip)
    }

    /// ジョブのログ（`logs/job-<id>.log`）に 1 行書く。
    pub fn log(&self, line: &str) {
        let Ok(mut file) = self.log.lock() else {
            return;
        };
        if file.is_none() {
            let path = self.library.layout().job_log_path(self.record.id);
            *file = OpenOptions::new().create(true).append(true).open(path).ok();
        }
        if let Some(file) = file.as_mut() {
            let _ = writeln!(file, "{} {line}", format_utc(now_ms()));
        }
    }
}

struct Sched {
    started: bool,
    shutdown: bool,
    running: HashMap<JobKind, usize>,
    controls: HashMap<JobId, Arc<AtomicU8>>,
    workers: Vec<JoinHandle<()>>,
}

struct Inner {
    library: Arc<Library>,
    handlers: HashMap<JobKind, Arc<dyn JobHandler>>,
    sink: EventSink,
    sched: Mutex<Sched>,
    wake: Condvar,
    /// 進捗イベントの最小間隔（ミリ秒。既定は [`PROGRESS_INTERVAL_MS`]。テストは 0 にして進捗の列をすべて見る）。
    progress_interval_ms: AtomicI64,
}

impl Inner {
    /// `kind` のジョブが待ち行列になければ投入して、スケジューラを起こす。投入したら ID を返す。登録されていない種類は投入しない
    /// （誰も動かさない行を残さない）。一時停止を守る種類（[`JobKind::keeps_pause`]）は、一時停止中のものがあれば投入しない。
    fn ensure_queued(&self, kind: JobKind, input_json: &str) -> Result<Option<JobId>> {
        self.ensure_queued_unless(kind, input_json, move |tx| {
            Ok(store::has_state(tx, kind, JobState::Queued)?
                || (kind.keeps_pause() && store::has_state(tx, kind, JobState::Paused)?))
        })
    }

    fn ensure_queued_unless(
        &self,
        kind: JobKind,
        input_json: &str,
        should_skip: impl FnOnce(&rusqlite::Connection) -> Result<bool> + Send + 'static,
    ) -> Result<Option<JobId>> {
        if !self.handlers.contains_key(&kind) {
            return Ok(None);
        }
        let input = input_json.to_string();
        let id = self.library.db().write(move |tx| {
            if should_skip(tx)? {
                return Ok(None);
            }
            store::insert(tx, kind, &input, now_ms()).map(Some)
        })?;
        if let Some(id) = id {
            (self.sink)(JobEvent {
                id,
                kind,
                state: JobState::Queued,
                progress: None,
                message: None,
                result_json: None,
            });
            self.wake.notify_all();
        }
        Ok(id)
    }

    fn ensure_queued_if_idle(&self, kind: JobKind, input_json: &str) -> Result<Option<JobId>> {
        if !self.handlers.contains_key(&kind) {
            return Ok(None);
        }
        let input = input_json.to_string();
        let id = self.library.db().write(move |tx| {
            if store::has_state(tx, kind, JobState::Queued)?
                || store::has_state(tx, kind, JobState::Running)?
                || (kind.keeps_pause() && store::has_state(tx, kind, JobState::Paused)?)
            {
                return Ok(None);
            }
            store::insert(tx, kind, &input, now_ms()).map(Some)
        })?;
        if let Some(id) = id {
            (self.sink)(JobEvent {
                id,
                kind,
                state: JobState::Queued,
                progress: None,
                message: None,
                result_json: None,
            });
            self.wake.notify_all();
        }
        Ok(id)
    }

    /// `kind` が譲る相手（登録されているものだけ）が、動いているか待ち行列にあるか。スケジューラは真の間 `kind` を取り出さず、
    /// 動いているジョブは `should_yield` で知る。待ち行列を読めなければ譲らない（止めない）。
    fn blocked(&self, kind: JobKind, sched: &Sched) -> bool {
        let others: Vec<JobKind> = kind
            .yields_to()
            .iter()
            .copied()
            .filter(|k| self.handlers.contains_key(k))
            .collect();
        if others.is_empty() {
            return false;
        }
        if others
            .iter()
            .any(|k| sched.running.get(k).copied().unwrap_or(0) > 0)
        {
            return true;
        }
        self.library
            .db()
            .read(|conn| {
                for k in &others {
                    if store::has_state(conn, *k, JobState::Queued)? {
                        return Ok(true);
                    }
                }
                Ok(false)
            })
            .unwrap_or_else(|err| {
                tracing::warn!(%err, "待ち行列を読めませんでした");
                false
            })
    }
}

/// ジョブの待ち行列。
pub struct JobManager {
    inner: Arc<Inner>,
    scheduler: Mutex<Option<JoinHandle<()>>>,
}

impl JobManager {
    /// 作る（`start` までジョブは動かさない）。前回 `running` のまま終わったジョブは `queued` に戻す。
    pub fn new(
        library: Arc<Library>,
        handlers: Vec<(JobKind, Arc<dyn JobHandler>)>,
        sink: EventSink,
    ) -> Result<Self> {
        let recovered = library.db().write(|tx| store::recover_running(tx))?;
        if recovered > 0 {
            tracing::info!(recovered, "中断していたジョブを待ち行列に戻しました");
        }
        Ok(Self {
            inner: Arc::new(Inner {
                library,
                handlers: handlers.into_iter().collect(),
                sink,
                sched: Mutex::new(Sched {
                    started: false,
                    shutdown: false,
                    running: HashMap::new(),
                    controls: HashMap::new(),
                    workers: Vec::new(),
                }),
                wake: Condvar::new(),
                progress_interval_ms: AtomicI64::new(PROGRESS_INTERVAL_MS),
            }),
            scheduler: Mutex::new(None),
        })
    }

    /// 進捗イベントの最小間隔を変える（テストが進捗の列をすべて見るとき。これから動くジョブに効く）。
    #[cfg(test)]
    pub(crate) fn set_progress_interval(&self, ms: i64) {
        self.inner.progress_interval_ms.store(ms, Ordering::Relaxed);
    }

    /// 待ち行列の処理を始める。
    pub fn start(&self) -> Result<()> {
        {
            let mut sched = self.lock()?;
            if sched.started || sched.shutdown {
                return Ok(());
            }
            sched.started = true;
        }
        let inner = self.inner.clone();
        let handle = std::thread::Builder::new()
            .name("kura-jobs".into())
            .spawn(move || scheduler_loop(&inner))?;
        if let Ok(mut slot) = self.scheduler.lock() {
            *slot = Some(handle);
        }
        Ok(())
    }

    /// ジョブを追加する。
    pub fn enqueue(&self, kind: JobKind, input_json: String) -> Result<JobId> {
        self.enqueue_with(kind, input_json, |_| Ok(()))
    }

    /// `before` とジョブの追加を 1 つのトランザクションで行う（保存のジョブは、入力が指す文書の部品を置くのと同じトランザクションで
    /// 投入する。間に GC の部品の片付けが入って、投入前の部品を消さないように。M12 の段 3）。
    pub fn enqueue_with(
        &self,
        kind: JobKind,
        input_json: String,
        before: impl FnOnce(&rusqlite::Connection) -> Result<()> + Send + 'static,
    ) -> Result<JobId> {
        let id = self.inner.library.db().write(move |tx| {
            before(tx)?;
            store::insert(tx, kind, &input_json, now_ms())
        })?;
        self.queued(id, kind);
        Ok(id)
    }

    /// ジョブを追加し、同じトランザクションでその ID を使って `after` を行う（一括のジョブは、対象の行をジョブの ID で入れる。
    /// M14 段 4）。`after` がエラーを返せば、ジョブも投入しない。
    pub fn enqueue_then(
        &self,
        kind: JobKind,
        input_json: String,
        after: impl FnOnce(&rusqlite::Connection, JobId) -> Result<()> + Send + 'static,
    ) -> Result<JobId> {
        let id = self.inner.library.db().write(move |tx| {
            let id = store::insert(tx, kind, &input_json, now_ms())?;
            after(tx, id)?;
            Ok(id)
        })?;
        self.queued(id, kind);
        Ok(id)
    }

    /// 投入したジョブを通知して、取り出す側を起こす。
    fn queued(&self, id: JobId, kind: JobKind) {
        self.emit(JobEvent {
            id,
            kind,
            state: JobState::Queued,
            progress: None,
            message: None,
            result_json: None,
        });
        self.inner.wake.notify_all();
    }

    /// `kind` のジョブが待ち行列にも実行中にもなければ投入する（二重起動防止）。投入したら ID を返す。
    pub fn ensure_queued_if_idle(&self, kind: JobKind, input_json: &str) -> Result<Option<JobId>> {
        self.inner.ensure_queued_if_idle(kind, input_json)
    }

    /// `kind` のジョブが待ち行列になければ投入する。投入したら ID を返す。
    pub fn ensure_queued(&self, kind: JobKind, input_json: &str) -> Result<Option<JobId>> {
        self.inner.ensure_queued(kind, input_json)
    }

    /// `should_skip(tx)` が偽のときだけ `kind` のジョブを投入する（`JobKind::Project` の `Scan` 重複判定など）。
    pub fn ensure_queued_unless(
        &self,
        kind: JobKind,
        input_json: &str,
        should_skip: impl FnOnce(&rusqlite::Connection) -> Result<bool> + Send + 'static,
    ) -> Result<Option<JobId>> {
        self.inner
            .ensure_queued_unless(kind, input_json, should_skip)
    }

    /// 1 件読む。
    pub fn get(&self, id: JobId) -> Result<JobRecord> {
        self.inner
            .library
            .db()
            .read(|conn| store::get(conn, id))?
            .ok_or_else(|| CoreError::NotFound(format!("ジョブ {id}")))
    }

    /// 新しい順に一覧する。
    pub fn list(&self, filter: &JobFilter) -> Result<Vec<JobRecord>> {
        self.inner
            .library
            .db()
            .read(|conn| store::list(conn, filter))
    }

    /// 中止する。実行中なら区切りで止まる。
    pub fn cancel(&self, id: JobId) -> Result<()> {
        self.signal_or_transition(
            id,
            CANCEL,
            &[JobState::Queued, JobState::Paused],
            JobState::Canceled,
        )
    }

    /// 一時停止する。実行中なら区切りで止まる。
    pub fn pause(&self, id: JobId) -> Result<()> {
        self.signal_or_transition(id, PAUSE, &[JobState::Queued], JobState::Paused)
    }

    /// 一時停止したジョブを待ち行列に戻す。
    pub fn resume(&self, id: JobId) -> Result<()> {
        let event = {
            let _sched = self.lock()?;
            let changed = self.inner.library.db().write(move |tx| {
                store::transition(tx, id, &[JobState::Paused], JobState::Queued)
            })?;
            if changed { Some(self.get(id)?) } else { None }
        };
        if let Some(record) = event {
            self.emit(event_from(&record));
            self.inner.wake.notify_all();
        }
        Ok(())
    }

    /// 失敗・中止したジョブを待ち行列に戻す（再試行）。途中経過（result_json）は残し、続きから動かす。
    pub fn retry(&self, id: JobId) -> Result<()> {
        let event = {
            let _sched = self.lock()?;
            // 種類の処理の確認（同じトランザクションで。拒否されたら戻さない）
            let gate = self
                .inner
                .library
                .db()
                .read(|conn| store::get(conn, id))?
                .and_then(|r| {
                    self.inner
                        .handlers
                        .get(&r.kind)
                        .cloned()
                        .map(|h| (h, r.input_json))
                });
            let changed = self.inner.library.db().write(move |tx| {
                let changed = store::requeue(tx, id)?;
                if changed && let Some((handler, input)) = &gate {
                    handler.check_retry(tx, id, input)?;
                }
                Ok(changed)
            })?;
            if changed { Some(self.get(id)?) } else { None }
        };
        if let Some(record) = event {
            self.emit(event_from(&record));
            self.inner.wake.notify_all();
        }
        Ok(())
    }

    /// 待っているジョブを、同じ種類の中でいちばん先に動かす。
    pub fn prioritize(&self, id: JobId) -> Result<()> {
        let changed = self
            .inner
            .library
            .db()
            .write(move |tx| store::raise_priority(tx, id))?;
        if changed {
            self.emit(event_from(&self.get(id)?));
            self.inner.wake.notify_all();
        }
        Ok(())
    }

    /// ジョブのログ（`logs/job-<id>.log`）の末尾 `max_bytes` バイト。まだなければ空。
    pub fn log_text(&self, id: JobId, max_bytes: u64) -> Result<String> {
        use std::io::{Read, Seek, SeekFrom};
        let path = self.inner.library.layout().job_log_path(id);
        let mut file = match File::open(&path) {
            Ok(file) => file,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(String::new()),
            Err(err) => return Err(err.into()),
        };
        let len = file.metadata()?.len();
        let start = len.saturating_sub(max_bytes);
        file.seek(SeekFrom::Start(start))?;
        let mut buf = Vec::new();
        file.read_to_end(&mut buf)?;
        let text = String::from_utf8_lossy(&buf).into_owned();
        // 途中から読んだときは、最初の欠けた行を除く
        Ok(if start > 0 {
            text.split_once('\n')
                .map_or(text.clone(), |(_, rest)| rest.to_string())
        } else {
            text
        })
    }

    /// 止める。実行中のジョブには一時停止を指示し（次回 `queued` から再開）、終わるのを待つ。
    pub fn shutdown(&self) {
        let workers = match self.inner.sched.lock() {
            Ok(mut sched) => {
                sched.shutdown = true;
                for control in sched.controls.values() {
                    control.store(SHUTDOWN, Ordering::Release);
                }
                std::mem::take(&mut sched.workers)
            }
            Err(_) => Vec::new(),
        };
        self.inner.wake.notify_all();
        if let Ok(mut slot) = self.scheduler.lock()
            && let Some(handle) = slot.take()
        {
            let _ = handle.join();
        }
        for worker in workers {
            let _ = worker.join();
        }
    }

    /// 待ち行列と実行中のジョブがなくなり、動いたジョブの終わりのイベントを送り終えるまで待つ（テスト・開発ツール用）。
    /// 時間切れなら false。
    ///
    /// DB を先に、実行中の数を後に読む。逆の順では、数を読んだ（まだ取り出す前で 0）あとに、取り出し・処理・終わりの状態の
    /// 書き込みまでが済み、DB を読んだときには待ち・実行中が 0 でも、ジョブのスレッドはまだ終わりのイベントを送っていない
    /// ことがある（負荷が高いと起きた。`runs_queued_job_to_done_with_events` の最後のイベントが Running になった）。この順なら、
    /// DB に待ち・実行中がない時点より前に取り出したジョブは、終わりのイベントを送って数を戻すまで数に入っている（取り出しと
    /// 数の足し上げは同じロックの中、数を戻すのはイベントを送ったあと）。読めないときは待ちが残っているとみなす。
    pub fn wait_idle(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            let pending = self
                .list(&JobFilter {
                    kinds: self.inner.handlers.keys().copied().collect(),
                    states: vec![JobState::Queued, JobState::Running],
                    limit: Some(1),
                })
                .map_or(true, |rows| !rows.is_empty());
            let running = self
                .inner
                .sched
                .lock()
                .map_or(true, |s| s.running.values().any(|&n| n > 0));
            if !pending && !running {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Sched>> {
        self.inner
            .sched
            .lock()
            .map_err(|_| CoreError::Invalid("ジョブの管理が止まっています".into()))
    }

    fn emit(&self, event: JobEvent) {
        (self.inner.sink)(event);
    }

    /// 実行中なら指示を出し、そうでなければ DB の状態を `from` → `to` に変える。待ち・一時停止のまま中止したときは、同じ
    /// トランザクションで種類の処理の後始末（[`JobHandler::canceled_while_idle`]）を呼ぶ。
    fn signal_or_transition(
        &self,
        id: JobId,
        signal: u8,
        from: &'static [JobState],
        to: JobState,
    ) -> Result<()> {
        let event = {
            let sched = self.lock()?;
            if let Some(control) = sched.controls.get(&id) {
                control.store(signal, Ordering::Release);
                None
            } else {
                // 中止なら、種類の処理と入力（後始末に渡す。行がなければ transition が何も変えない）
                let cleanup = if to == JobState::Canceled {
                    self.inner
                        .library
                        .db()
                        .read(|conn| store::get(conn, id))?
                        .and_then(|r| {
                            self.inner
                                .handlers
                                .get(&r.kind)
                                .cloned()
                                .map(|h| (h, r.input_json))
                        })
                } else {
                    None
                };
                let changed = self.inner.library.db().write(move |tx| {
                    let changed = store::transition(tx, id, from, to)?;
                    if changed && to.is_terminal() {
                        store::finish(tx, id, to, None, None, None, None, now_ms())?;
                        if let Some((handler, input)) = &cleanup {
                            handler.canceled_while_idle(tx, id, input)?;
                        }
                    }
                    Ok(changed)
                })?;
                if changed { Some(self.get(id)?) } else { None }
            }
        };
        if let Some(record) = event {
            self.emit(event_from(&record));
        }
        Ok(())
    }
}

impl Drop for JobManager {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn event_from(record: &JobRecord) -> JobEvent {
    JobEvent {
        id: record.id,
        kind: record.kind,
        state: record.state,
        progress: record.progress,
        message: record.message.clone(),
        result_json: record.result_json.clone(),
    }
}

fn scheduler_loop(inner: &Arc<Inner>) {
    let Ok(mut sched) = inner.sched.lock() else {
        return;
    };
    loop {
        if sched.shutdown {
            return;
        }
        sched.workers.retain(|w| !w.is_finished());
        let mut kinds: Vec<JobKind> = inner.handlers.keys().copied().collect();
        kinds.sort_by_key(|k| k.as_str());
        for kind in kinds {
            // 譲る相手が動いている・待っている間は取り出さない（終わると run_worker が起こす）
            if inner.blocked(kind, &sched) {
                continue;
            }
            while sched.running.get(&kind).copied().unwrap_or(0) < kind.concurrency() {
                let layout = inner.library.layout().clone();
                let claimed = inner.library.db().write(move |tx| {
                    store::claim_next(tx, kind, now_ms(), |id| {
                        layout.job_log_path(id).to_string_lossy().into_owned()
                    })
                });
                match claimed {
                    Ok(Some(record)) => spawn_worker(inner, &mut sched, record),
                    Ok(None) => break,
                    Err(err) => {
                        tracing::error!(%err, "ジョブを取り出せませんでした");
                        break;
                    }
                }
            }
        }
        sched = match inner.wake.wait_timeout(sched, RESCAN_INTERVAL) {
            Ok((guard, _)) => guard,
            Err(_) => return,
        };
    }
}

fn spawn_worker(inner: &Arc<Inner>, sched: &mut Sched, record: JobRecord) {
    let Some(handler) = inner.handlers.get(&record.kind).cloned() else {
        return;
    };
    let id = record.id;
    let kind = record.kind;
    let control = Arc::new(AtomicU8::new(RUN));
    let ctx = JobContext {
        record,
        inner: inner.clone(),
        library: inner.library.clone(),
        control: control.clone(),
        sink: inner.sink.clone(),
        throttle: Mutex::new(Throttle::new(
            inner.progress_interval_ms.load(Ordering::Relaxed),
        )),
        log: Mutex::new(None),
    };
    let worker_inner = inner.clone();
    match std::thread::Builder::new()
        .name(format!("kura-job-{id}"))
        .spawn(move || run_worker(&worker_inner, &handler, ctx))
    {
        Ok(handle) => {
            sched.controls.insert(id, control);
            *sched.running.entry(kind).or_insert(0) += 1;
            sched.workers.push(handle);
        }
        Err(err) => {
            tracing::error!(%err, id, "ジョブのスレッドを作れませんでした");
            let _ = inner
                .library
                .db()
                .write(move |tx| store::transition(tx, id, &[JobState::Running], JobState::Queued));
        }
    }
}

fn run_worker(inner: &Arc<Inner>, handler: &Arc<dyn JobHandler>, ctx: JobContext) {
    let id = ctx.id();
    let kind = ctx.record.kind;
    (inner.sink)(JobEvent {
        id,
        kind,
        state: JobState::Running,
        progress: ctx.record.progress,
        message: ctx.record.message.clone(),
        result_json: None,
    });
    ctx.log("開始");

    // 処理の panic はジョブの失敗にする（スレッドが通知なしに終わると、実行中の数と指示のハンドラーが戻らず、取り出しも終了も止まる。
    // M14 段 4 の検証後の修正）
    let outcome = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| handler.run(&ctx)))
    {
        Ok(outcome) => outcome,
        Err(_) => {
            tracing::error!(id, kind = kind.as_str(), "ジョブの処理が panic しました");
            Err(CoreError::Invalid(
                "ジョブの途中で内部エラーが起きました".into(),
            ))
        }
    };
    let shutting_down = ctx.control.load(Ordering::Acquire) == SHUTDOWN;
    let db = inner.library.db();
    let saved = match outcome {
        Ok(JobEnd::Done {
            result_json,
            message,
        }) => {
            ctx.log("完了");
            db.write(move |tx| {
                store::finish(
                    tx,
                    id,
                    JobState::Done,
                    Some(1.0),
                    message.as_deref(),
                    None,
                    Some(&result_json),
                    now_ms(),
                )
            })
        }
        Ok(JobEnd::Yield) => yielded(inner, handler, &ctx),
        Ok(JobEnd::Paused) => {
            // アプリの終了で止めたものは次回自動で再開する
            let to = if shutting_down {
                JobState::Queued
            } else {
                JobState::Paused
            };
            ctx.log(if shutting_down {
                "終了のため中断"
            } else {
                "一時停止"
            });
            db.write(move |tx| store::transition(tx, id, &[JobState::Running], to).map(|_| ()))
        }
        Ok(JobEnd::Canceled { result_json }) => {
            ctx.log("中止");
            db.write(move |tx| {
                store::finish(
                    tx,
                    id,
                    JobState::Canceled,
                    None,
                    None,
                    None,
                    result_json.as_deref(),
                    now_ms(),
                )
            })
        }
        Err(err) => {
            ctx.log(&format!("失敗: {err}"));
            tracing::warn!(id, %err, "ジョブが失敗しました");
            let code = err.code();
            let message = err.to_string();
            db.write(move |tx| {
                store::finish(
                    tx,
                    id,
                    JobState::Failed,
                    None,
                    Some(&message),
                    Some(code),
                    None,
                    now_ms(),
                )
            })
        }
    };
    if let Err(err) = saved {
        tracing::error!(id, %err, "ジョブの状態を保存できませんでした");
    }
    if let Ok(Some(record)) = db.read(|conn| store::get(conn, id)) {
        (inner.sink)(event_from(&record));
    }

    if let Ok(mut sched) = inner.sched.lock() {
        if let Some(n) = sched.running.get_mut(&kind) {
            *n = n.saturating_sub(1);
        }
        sched.controls.remove(&id);
    }
    inner.wake.notify_all();
}

/// 譲ったジョブ：譲る相手が終わったらスケジューラが取り出し直す（一時停止にしない。アプリの終了でも queued のまま）。ただし、
/// 譲ると決めたあとに受けた中止・一時停止は落とさない：指示のハンドラーを外して（以後の指示は DB の状態を変える経路へ行く）受けた
/// 指示を読み、同じロックの中で状態を書く（中止なら、待ちのまま中止したときと同じ後始末。M14 段 4 の検証後の修正）。
fn yielded(inner: &Arc<Inner>, handler: &Arc<dyn JobHandler>, ctx: &JobContext) -> Result<()> {
    let id = ctx.id();
    let db = inner.library.db();
    let Ok(mut sched) = inner.sched.lock() else {
        ctx.log("ほかのジョブに譲るため中断");
        return db.write(move |tx| {
            store::transition(tx, id, &[JobState::Running], JobState::Queued).map(|_| ())
        });
    };
    sched.controls.remove(&id);
    match ctx.control.load(Ordering::Acquire) {
        CANCEL => {
            ctx.log("中止");
            let (handler, input) = (handler.clone(), ctx.record.input_json.clone());
            db.write(move |tx| {
                if store::transition(tx, id, &[JobState::Running], JobState::Canceled)? {
                    store::finish(tx, id, JobState::Canceled, None, None, None, None, now_ms())?;
                    handler.canceled_while_idle(tx, id, &input)?;
                }
                Ok(())
            })
        }
        PAUSE => {
            ctx.log("一時停止");
            db.write(move |tx| {
                store::transition(tx, id, &[JobState::Running], JobState::Paused).map(|_| ())
            })
        }
        _ => {
            ctx.log("ほかのジョブに譲るため中断");
            db.write(move |tx| {
                store::transition(tx, id, &[JobState::Running], JobState::Queued).map(|_| ())
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::store::save_partial;
    use super::*;
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicBool, AtomicUsize};

    type RunFn = dyn Fn(&JobContext) -> Result<JobEnd> + Send + Sync;
    struct FnHandler(Box<RunFn>);
    impl JobHandler for FnHandler {
        fn run(&self, ctx: &JobContext) -> Result<JobEnd> {
            (self.0)(ctx)
        }
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        library: Arc<Library>,
        events: Arc<Mutex<Vec<JobEvent>>>,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let library = Arc::new(Library::create(&dir.path().join("L")).unwrap());
        Fixture {
            _dir: dir,
            library,
            events: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn sink(events: &Arc<Mutex<Vec<JobEvent>>>) -> EventSink {
        let events = events.clone();
        Arc::new(move |e| events.lock().unwrap().push(e))
    }

    fn manager(
        f: &Fixture,
        handler: impl Fn(&JobContext) -> Result<JobEnd> + Send + Sync + 'static,
    ) -> JobManager {
        JobManager::new(
            f.library.clone(),
            vec![(JobKind::Import, Arc::new(FnHandler(Box::new(handler))))],
            sink(&f.events),
        )
        .unwrap()
    }

    fn done(json: &str) -> Result<JobEnd> {
        Ok(JobEnd::Done {
            result_json: json.into(),
            message: None,
        })
    }

    #[test]
    fn runs_queued_job_to_done_with_events() {
        let f = fixture();
        let jobs = manager(&f, |ctx| {
            ctx.progress(0.5, "半分");
            ctx.log("処理中");
            done("{\"ok\":true}")
        });
        let id = jobs.enqueue(JobKind::Import, "{}".into()).unwrap();
        jobs.start().unwrap();
        assert!(jobs.wait_idle(Duration::from_secs(5)));

        let record = jobs.get(id).unwrap();
        assert_eq!(record.state, JobState::Done);
        assert_eq!(record.progress, Some(1.0));
        assert_eq!(record.result_json.as_deref(), Some("{\"ok\":true}"));
        let log = std::fs::read_to_string(f.library.layout().job_log_path(id)).unwrap();
        assert!(log.contains("処理中"));

        let states: Vec<JobState> = f.events.lock().unwrap().iter().map(|e| e.state).collect();
        assert_eq!(states.first(), Some(&JobState::Queued));
        assert!(states.contains(&JobState::Running));
        assert_eq!(states.last(), Some(&JobState::Done));
    }

    #[test]
    fn import_jobs_run_one_at_a_time() {
        let f = fixture();
        let active = Arc::new(AtomicUsize::new(0));
        let max = Arc::new(AtomicUsize::new(0));
        let (a, m) = (active.clone(), max.clone());
        let jobs = manager(&f, move |_| {
            let now = a.fetch_add(1, Ordering::SeqCst) + 1;
            m.fetch_max(now, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(30));
            a.fetch_sub(1, Ordering::SeqCst);
            done("{}")
        });
        for _ in 0..3 {
            jobs.enqueue(JobKind::Import, "{}".into()).unwrap();
        }
        jobs.start().unwrap();
        assert!(jobs.wait_idle(Duration::from_secs(5)));
        assert_eq!(max.load(Ordering::SeqCst), 1);
    }

    /// 0.1 ずつ進めて途中経過を保存し、一時停止・中止に応じるハンドラ。
    fn stepping_handler(ctx: &JobContext) -> Result<JobEnd> {
        step_through(ctx, None)
    }

    /// [`stepping_handler`] と同じだが、1 段目を保存したら指示（一時停止・中止・終了）が来るまで待つ。テストは途中経過の
    /// 保存を見てから指示を送る（[`wait_saved`]）。眠ってから指示を送っていたときは、負荷が高いと保存の前に指示が届くか、
    /// 指示の前に最後の段まで進んで、結果が時間で変わった。続きから動かした回は待たない。
    fn holds_after_first_step(ctx: &JobContext) -> Result<JobEnd> {
        step_through(ctx, Some(1))
    }

    /// 0.1 ずつ進める（`hold` の段を保存したら、指示が来るまでその段で待つ）。
    fn step_through(ctx: &JobContext, hold: Option<u32>) -> Result<JobEnd> {
        let mut step: u32 = ctx.partial().and_then(|s| s.parse().ok()).unwrap_or(0);
        while step < 10 {
            match ctx.control() {
                Control::Continue => {}
                Control::Pause => return Ok(JobEnd::Paused),
                Control::Cancel => {
                    return Ok(JobEnd::Canceled {
                        result_json: Some(step.to_string()),
                    });
                }
            }
            step += 1;
            let id = ctx.id();
            let json = step.to_string();
            ctx.library()
                .db()
                .write(move |tx| save_partial(tx, id, &json, f64::from(step) / 10.0, ""))?;
            ctx.progress(f64::from(step) / 10.0, "");
            if hold == Some(step) {
                while ctx.control() == Control::Continue {
                    std::thread::sleep(Duration::from_millis(2));
                }
            } else {
                std::thread::sleep(Duration::from_millis(15));
            }
        }
        done("10")
    }

    /// ジョブが途中経過を保存するまで待つ（30 秒は止まったときの監視）。
    fn wait_saved(jobs: &JobManager, id: JobId) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while jobs.get(id).unwrap().result_json.is_none() {
            assert!(Instant::now() < deadline, "{id} が途中経過を保存しない");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn pause_then_resume_continues_from_saved_point() {
        let f = fixture();
        let jobs = Arc::new(manager(&f, holds_after_first_step));
        let id = jobs.enqueue(JobKind::Import, "{}".into()).unwrap();
        jobs.start().unwrap();
        wait_saved(&jobs, id);
        jobs.pause(id).unwrap();
        assert!(jobs.wait_idle(Duration::from_secs(5)));

        let paused = jobs.get(id).unwrap();
        assert_eq!(paused.state, JobState::Paused);
        // 1 段目を保存したところで一時停止する（holds_after_first_step）
        assert_eq!(paused.result_json.as_deref(), Some("1"));

        jobs.resume(id).unwrap();
        std::thread::sleep(Duration::from_millis(20));
        assert!(jobs.wait_idle(Duration::from_secs(5)));
        let finished = jobs.get(id).unwrap();
        assert_eq!(finished.state, JobState::Done);
        assert_eq!(finished.result_json.as_deref(), Some("10"));
    }

    /// フラグ（`mark`）は途中経過だけを保存し、進捗と一言は画面へ送るだけ：一時停止のイベントも再開の最初のイベントも進捗を持たない。
    #[test]
    fn mark_keeps_progress_out_of_the_db() {
        let f = fixture();
        let first = Arc::new(AtomicBool::new(true));
        let jobs = manager_with(
            &f,
            vec![(
                JobKind::Edit,
                Box::new(move |ctx: &JobContext| {
                    if first.swap(false, Ordering::SeqCst) {
                        ctx.mark("フラグ", 0.36, "読みました")?;
                        return Ok(JobEnd::Paused);
                    }
                    done("終わり")
                }),
            )],
        );
        let id = jobs.enqueue(JobKind::Edit, "{}".into()).unwrap();
        jobs.start().unwrap();
        assert!(jobs.wait_idle(Duration::from_secs(5)));
        let paused = jobs.get(id).unwrap();
        assert_eq!(paused.state, JobState::Paused);
        assert_eq!(paused.result_json.as_deref(), Some("フラグ"));
        assert_eq!((paused.progress, paused.message.as_deref()), (None, None));

        jobs.resume(id).unwrap();
        std::thread::sleep(Duration::from_millis(20));
        assert!(jobs.wait_idle(Duration::from_secs(5)));
        assert_eq!(jobs.get(id).unwrap().state, JobState::Done);
        let events = f.events.lock().unwrap();
        let seen: Vec<_> = events
            .iter()
            .filter(|e| e.id == id && e.state != JobState::Done)
            .map(|e| (e.state, e.progress))
            .collect();
        assert_eq!(
            seen,
            vec![
                (JobState::Queued, None),
                (JobState::Running, None),
                (JobState::Running, Some(0.36)),
                (JobState::Paused, None),
                (JobState::Queued, None),
                (JobState::Running, None),
            ]
        );
    }

    #[test]
    fn cancel_queued_and_running_jobs() {
        let f = fixture();
        let jobs = manager(&f, holds_after_first_step);
        let queued = jobs.enqueue(JobKind::Import, "{}".into()).unwrap();
        jobs.cancel(queued).unwrap();
        assert_eq!(jobs.get(queued).unwrap().state, JobState::Canceled);

        let running = jobs.enqueue(JobKind::Import, "{}".into()).unwrap();
        jobs.start().unwrap();
        wait_saved(&jobs, running);
        jobs.cancel(running).unwrap();
        assert!(jobs.wait_idle(Duration::from_secs(5)));
        let record = jobs.get(running).unwrap();
        assert_eq!(record.state, JobState::Canceled);
        assert!(record.finished_at.is_some());
    }

    /// 動かずに中止されたジョブの後始末を保持する処理（入力を settings に書く）。
    struct Cleanup;
    impl JobHandler for Cleanup {
        fn run(&self, _ctx: &JobContext) -> Result<JobEnd> {
            Ok(JobEnd::Paused)
        }
        fn canceled_while_idle(
            &self,
            tx: &rusqlite::Connection,
            _job: JobId,
            input_json: &str,
        ) -> Result<()> {
            crate::settings::set(tx, "test.cleanup", &input_json.to_string())
        }
    }

    /// 待ち・一時停止のまま中止したジョブは、canceled にするのと同じトランザクションで種類の後始末を呼ぶ（入力つき）。一時停止
    /// にするだけ・もう終わったジョブの中止では呼ばない。
    #[test]
    fn canceling_an_idle_job_calls_its_cleanup() {
        let f = fixture();
        let jobs = JobManager::new(
            f.library.clone(),
            vec![(JobKind::Import, Arc::new(Cleanup) as Arc<dyn JobHandler>)],
            sink(&f.events),
        )
        .unwrap();
        let cleaned = || {
            f.library
                .db()
                .read(|c| crate::settings::get::<String>(c, "test.cleanup"))
                .unwrap()
        };
        let a = jobs.enqueue(JobKind::Import, r#"{"a":1}"#.into()).unwrap();
        jobs.pause(a).unwrap();
        assert_eq!(jobs.get(a).unwrap().state, JobState::Paused);
        assert_eq!(cleaned(), None, "一時停止では呼ばない");
        jobs.cancel(a).unwrap();
        assert_eq!(jobs.get(a).unwrap().state, JobState::Canceled);
        assert_eq!(cleaned().as_deref(), Some(r#"{"a":1}"#));
        let b = jobs.enqueue(JobKind::Import, r#"{"b":2}"#.into()).unwrap();
        jobs.cancel(b).unwrap();
        assert_eq!(cleaned().as_deref(), Some(r#"{"b":2}"#), "待ちから");
        // もう終わったジョブの中止は何も変えない
        f.library
            .db()
            .write(|tx| crate::settings::set(tx, "test.cleanup", &String::new()))
            .unwrap();
        jobs.cancel(b).unwrap();
        assert_eq!(cleaned().as_deref(), Some(""));
    }

    #[test]
    fn failure_is_recorded_with_code() {
        let f = fixture();
        let jobs = manager(&f, |_| Err(CoreError::Invalid("壊れた入力".into())));
        let id = jobs.enqueue(JobKind::Import, "{}".into()).unwrap();
        jobs.start().unwrap();
        assert!(jobs.wait_idle(Duration::from_secs(5)));
        let record = jobs.get(id).unwrap();
        assert_eq!(record.state, JobState::Failed);
        assert_eq!(record.error_code.as_deref(), Some("Invalid"));
        assert!(record.message.unwrap().contains("壊れた入力"));
    }

    #[test]
    fn interrupted_running_job_is_requeued_and_shutdown_requeues() {
        let f = fixture();
        // 前回のアプリが running のまま落ちた状態を作る
        let id = f
            .library
            .db()
            .write(|tx| {
                let id = store::insert(tx, JobKind::Import, "{}", 0)?;
                store::claim_next(tx, JobKind::Import, 1, |_| String::new())?;
                Ok(id)
            })
            .unwrap();

        let jobs = manager(&f, holds_after_first_step);
        assert_eq!(jobs.get(id).unwrap().state, JobState::Queued);
        jobs.start().unwrap();
        wait_saved(&jobs, id);
        jobs.shutdown();
        // 終了で止めたものは paused ではなく queued に戻る
        let record = jobs.get(id).unwrap();
        assert_eq!(record.state, JobState::Queued);
        assert!(record.result_json.is_some());
    }

    #[test]
    fn ensure_queued_adds_only_one_waiting_job() {
        let f = fixture();
        let jobs = manager(&f, |_| done("{}"));
        let first = jobs.ensure_queued(JobKind::Import, "{}").unwrap();
        assert!(first.is_some());
        assert_eq!(jobs.ensure_queued(JobKind::Import, "{}").unwrap(), None);
        jobs.start().unwrap();
        assert!(jobs.wait_idle(Duration::from_secs(5)));
        // 終わったあとならまた投入できる
        assert!(jobs.ensure_queued(JobKind::Import, "{}").unwrap().is_some());
    }

    /// 種類ごとのハンドラを渡して作る。
    fn manager_with(f: &Fixture, handlers: Vec<(JobKind, Box<RunFn>)>) -> JobManager {
        JobManager::new(
            f.library.clone(),
            handlers
                .into_iter()
                .map(|(k, h)| (k, Arc::new(FnHandler(h)) as Arc<dyn JobHandler>))
                .collect(),
            sink(&f.events),
        )
        .unwrap()
    }

    type Timeline = Arc<Mutex<Vec<String>>>;

    /// 始まりと終わりを記録して `ms` だけ動くハンドラ。
    fn timed(timeline: &Timeline, name: &'static str, ms: u64) -> Box<RunFn> {
        let timeline = timeline.clone();
        Box::new(move |_| {
            timeline.lock().unwrap().push(format!("{name}+"));
            std::thread::sleep(Duration::from_millis(ms));
            timeline.lock().unwrap().push(format!("{name}-"));
            done("{}")
        })
    }

    /// `gate` が開いている（真）間は `timed` と同じく `ms` で終わり、閉じていれば開くまで終わらないジョブ（30 秒は止まった
    /// ときの監視。5 秒だったときは、負荷が高いと確認する前に勝手に開くことがありえた）。「動いている間」を時間でなく
    /// テストが保持して確認する（CI の遅い機械で、確認する前に終わらないように）。
    fn gated(
        timeline: &Timeline,
        name: &'static str,
        ms: u64,
        gate: &Arc<AtomicBool>,
    ) -> Box<RunFn> {
        let timeline = timeline.clone();
        let gate = gate.clone();
        Box::new(move |_| {
            timeline.lock().unwrap().push(format!("{name}+"));
            std::thread::sleep(Duration::from_millis(ms));
            let deadline = Instant::now() + Duration::from_secs(30);
            while !gate.load(Ordering::SeqCst) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            timeline.lock().unwrap().push(format!("{name}-"));
            done("{}")
        })
    }

    fn position(timeline: &Timeline, mark: &str) -> usize {
        let t = timeline.lock().unwrap();
        t.iter()
            .position(|m| m == mark)
            .unwrap_or_else(|| panic!("{mark} がない: {t:?}"))
    }

    fn wait_state(jobs: &JobManager, id: JobId, state: JobState) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while jobs.get(id).unwrap().state != state {
            assert!(Instant::now() < deadline, "{id} が {state:?} にならない");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// 取り込み・サムネイルが待っている・動いている間は、解析を取り出さない（名前の順では解析が先に見られる）。
    #[test]
    fn analyze_is_not_claimed_while_import_or_thumbnail_is_active() {
        let f = fixture();
        let timeline: Timeline = Arc::default();
        let open = Arc::new(AtomicBool::new(true));
        let jobs = manager_with(
            &f,
            vec![
                (JobKind::Import, gated(&timeline, "import", 120, &open)),
                (JobKind::Thumbnail, timed(&timeline, "thumbnail", 120)),
                (JobKind::Analyze, timed(&timeline, "analyze", 0)),
            ],
        );
        jobs.enqueue(JobKind::Import, "{}".into()).unwrap();
        jobs.enqueue(JobKind::Thumbnail, "{}".into()).unwrap();
        let analyze = jobs.ensure_queued(JobKind::Analyze, "{}").unwrap().unwrap();
        jobs.start().unwrap();
        assert!(jobs.wait_idle(Duration::from_secs(5)));
        let started = position(&timeline, "analyze+");
        assert!(started > position(&timeline, "import-"), "{timeline:?}");
        assert!(started > position(&timeline, "thumbnail-"), "{timeline:?}");
        assert_eq!(jobs.get(analyze).unwrap().state, JobState::Done);

        // 動いている取り込みのあとに投入した解析も、取り込みが終わるまで待つ（取り込みはゲートを開けるまで終わらない）
        timeline.lock().unwrap().clear();
        open.store(false, Ordering::SeqCst);
        let import = jobs.enqueue(JobKind::Import, "{}".into()).unwrap();
        wait_state(&jobs, import, JobState::Running);
        let analyze = jobs.ensure_queued(JobKind::Analyze, "{}").unwrap().unwrap();
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(jobs.get(analyze).unwrap().state, JobState::Queued);
        open.store(true, Ordering::SeqCst);
        assert!(jobs.wait_idle(Duration::from_secs(5)));
        assert!(position(&timeline, "analyze+") > position(&timeline, "import-"));
    }

    /// 動いている解析は、取り込みが来たら譲って queued に戻り（一時停止にはしない）、取り込みのあとで同じジョブが続きから動く。
    #[test]
    fn running_job_yields_and_is_requeued_not_paused() {
        let f = fixture();
        let timeline: Timeline = Arc::default();
        let runs = Arc::new(AtomicUsize::new(0));
        let r = runs.clone();
        let t = timeline.clone();
        // 取り込みは、解析が譲ったのを記してからゲートを開けるまで終わらない（60 ms で終わる取り込みだったときは、解析の
        // スレッドがその間に区切りを迎えないと、譲らずに終わるか、譲る前に取り込みが終わって、負荷で結果が変わった）
        let open = Arc::new(AtomicBool::new(false));
        let o = open.clone();
        let analyze: Box<RunFn> = Box::new(move |ctx| {
            let run = r.fetch_add(1, Ordering::SeqCst) + 1;
            t.lock().unwrap().push(format!("analyze{run}+"));
            let deadline = Instant::now() + Duration::from_secs(30);
            while run == 1 && Instant::now() < deadline {
                if ctx.should_yield() {
                    t.lock().unwrap().push("analyze-yield".into());
                    o.store(true, Ordering::SeqCst);
                    return Ok(JobEnd::Yield);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            done("{}")
        });
        let jobs = manager_with(
            &f,
            vec![
                (JobKind::Import, gated(&timeline, "import", 0, &open)),
                (JobKind::Analyze, analyze),
            ],
        );
        let id = jobs.ensure_queued(JobKind::Analyze, "{}").unwrap().unwrap();
        jobs.start().unwrap();
        wait_state(&jobs, id, JobState::Running);
        jobs.enqueue(JobKind::Import, "{}".into()).unwrap();
        assert!(jobs.wait_idle(Duration::from_secs(10)));

        assert_eq!(runs.load(Ordering::SeqCst), 2, "{timeline:?}");
        // 取り込みは譲るのを待たずに始まり、解析はその間の区切りで譲る
        assert!(position(&timeline, "analyze-yield") < position(&timeline, "import-"));
        assert!(position(&timeline, "analyze2+") > position(&timeline, "import-"));
        let record = jobs.get(id).unwrap();
        assert_eq!(record.state, JobState::Done);
        let states: Vec<JobState> = f
            .events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| e.id == id)
            .map(|e| e.state)
            .collect();
        assert!(!states.contains(&JobState::Paused), "{states:?}");
        assert!(
            states
                .windows(2)
                .any(|w| w == [JobState::Running, JobState::Queued]),
            "{states:?}"
        );
        let log = jobs.log_text(id, 1 << 16).unwrap();
        assert!(log.contains("譲"), "{log}");
    }

    /// 登録されていない種類（エンジンのないセッションの解析など）は投入しない（誰も動かさない行を残さない）。
    #[test]
    fn ensure_queued_ignores_unregistered_kinds() {
        let f = fixture();
        let jobs = manager(&f, |_| done("{}"));
        assert_eq!(jobs.ensure_queued(JobKind::Analyze, "{}").unwrap(), None);
        let all = jobs.list(&JobFilter::default()).unwrap();
        assert!(all.is_empty(), "{all:?}");
        assert!(f.events.lock().unwrap().is_empty());
    }

    /// 利用者が一時停止した解析があれば、取り込みのあとの ensure_queued で新しく投入しない（ほかの種類は今のまま投入する）。
    #[test]
    fn ensure_queued_respects_a_paused_analyze() {
        let f = fixture();
        let jobs = manager_with(
            &f,
            vec![
                (JobKind::Analyze, Box::new(|_| done("{}"))),
                (JobKind::Thumbnail, Box::new(|_| done("{}"))),
            ],
        );
        let id = jobs.ensure_queued(JobKind::Analyze, "{}").unwrap().unwrap();
        jobs.pause(id).unwrap();
        assert_eq!(jobs.get(id).unwrap().state, JobState::Paused);
        assert_eq!(jobs.ensure_queued(JobKind::Analyze, "{}").unwrap(), None);
        let analyze = JobFilter {
            kinds: vec![JobKind::Analyze],
            ..JobFilter::default()
        };
        assert_eq!(jobs.list(&analyze).unwrap().len(), 1);

        let thumb = jobs
            .ensure_queued(JobKind::Thumbnail, "{}")
            .unwrap()
            .unwrap();
        jobs.pause(thumb).unwrap();
        assert!(
            jobs.ensure_queued(JobKind::Thumbnail, "{}")
                .unwrap()
                .is_some()
        );

        // 再開したら（待ち行列にあるので）新しくは投入しない
        jobs.resume(id).unwrap();
        assert_eq!(jobs.ensure_queued(JobKind::Analyze, "{}").unwrap(), None);
    }

    #[test]
    fn sink_may_call_back_into_manager() {
        let f = fixture();
        let slot: Arc<OnceLock<Arc<JobManager>>> = Arc::new(OnceLock::new());
        let events = f.events.clone();
        let slot2 = slot.clone();
        let sink: EventSink = Arc::new(move |e: JobEvent| {
            if e.state == JobState::Running
                && e.progress.is_some_and(|p| p > 0.0)
                && let Some(jobs) = slot2.get()
            {
                jobs.pause(e.id).unwrap();
            }
            events.lock().unwrap().push(e);
        });
        let jobs = Arc::new(
            JobManager::new(
                f.library.clone(),
                vec![(
                    JobKind::Import,
                    Arc::new(FnHandler(Box::new(stepping_handler))),
                )],
                sink,
            )
            .unwrap(),
        );
        let _ = slot.set(jobs.clone());
        let id = jobs.enqueue(JobKind::Import, "{}".into()).unwrap();
        jobs.start().unwrap();
        assert!(jobs.wait_idle(Duration::from_secs(5)));
        assert_eq!(jobs.get(id).unwrap().state, JobState::Paused);
    }

    /// 待ち・一時停止のまま中止されたかを数える処理（`run` は `go` が立つまで待ってから譲る）。
    struct YieldsLater {
        go: Arc<AtomicBool>,
        idle_cancels: Arc<AtomicUsize>,
    }

    impl JobHandler for YieldsLater {
        fn run(&self, _ctx: &JobContext) -> Result<JobEnd> {
            while !self.go.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(2));
            }
            Ok(JobEnd::Yield)
        }

        fn canceled_while_idle(
            &self,
            _tx: &rusqlite::Connection,
            _job: JobId,
            _input_json: &str,
        ) -> Result<()> {
            self.idle_cancels.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    /// 譲ると決めたあとに受けた中止・一時停止を落とさない（待ちに戻して、あとで勝手に再開しない。中止なら待ちのまま中止した
    /// ときと同じ後始末を呼ぶ。M14 段 4 の検証後の修正）。
    #[test]
    fn a_signal_received_while_yielding_is_kept() {
        for (signal, want) in [(CANCEL, JobState::Canceled), (PAUSE, JobState::Paused)] {
            let f = fixture();
            let go = Arc::new(AtomicBool::new(false));
            let idle_cancels = Arc::new(AtomicUsize::new(0));
            let jobs = JobManager::new(
                f.library.clone(),
                vec![(
                    JobKind::Import,
                    Arc::new(YieldsLater {
                        go: go.clone(),
                        idle_cancels: idle_cancels.clone(),
                    }) as Arc<dyn JobHandler>,
                )],
                sink(&f.events),
            )
            .unwrap();
            let id = jobs.enqueue(JobKind::Import, "{}".into()).unwrap();
            jobs.start().unwrap();
            wait_state(&jobs, id, JobState::Running);
            if signal == CANCEL {
                jobs.cancel(id).unwrap();
            } else {
                jobs.pause(id).unwrap();
            }
            go.store(true, Ordering::SeqCst);
            assert!(jobs.wait_idle(Duration::from_secs(5)));
            assert_eq!(jobs.get(id).unwrap().state, want);
            assert_eq!(
                idle_cancels.load(Ordering::SeqCst),
                usize::from(signal == CANCEL)
            );
        }
    }

    /// 処理が panic したジョブは失敗にし、実行中の数と指示のハンドラーを戻す（次のジョブが動き、終了も止まらない）。
    #[test]
    fn a_panicking_handler_fails_the_job_and_frees_the_slot() {
        let f = fixture();
        let runs = Arc::new(AtomicUsize::new(0));
        let seen = runs.clone();
        let jobs = manager(&f, move |_ctx| {
            if seen.fetch_add(1, Ordering::SeqCst) == 0 {
                panic!("試験の panic");
            }
            Ok(JobEnd::Done {
                result_json: "{}".into(),
                message: None,
            })
        });
        let first = jobs.enqueue(JobKind::Import, "{}".into()).unwrap();
        jobs.start().unwrap();
        assert!(jobs.wait_idle(Duration::from_secs(5)));
        let record = jobs.get(first).unwrap();
        assert_eq!(record.state, JobState::Failed);
        assert_eq!(record.error_code.as_deref(), Some("Invalid"));
        let second = jobs.enqueue(JobKind::Import, "{}".into()).unwrap();
        assert!(jobs.wait_idle(Duration::from_secs(5)));
        assert_eq!(jobs.get(second).unwrap().state, JobState::Done);
    }
}
