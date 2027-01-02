//! 開いているライブラリとそのジョブ。開くときの手順（staging の掃除 → 台帳の予告の照合 → 整合性チェック → ジョブの再開）を
//! まとめる。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use super::backup;
use super::integrity::{self, IntegrityReport, clean_staging};
use super::ledger;
use super::upgrade::UpgradeHooks;
use super::{Library, LibraryLock};
use crate::Result;
use crate::analysis::plan::{DecoderFingerprint, PlanFingerprint};
use crate::analysis::{AnalyzeHandler, AnalyzeShared, store as analysis_store};
use crate::capture::CaptureHandler;
use crate::download::{DownloadHandler, work_dir_name};
use crate::edit::gc::{self, GcClock, GcHandler};
use crate::edit::storage::EditorStorage;
use crate::edit::{ENGINE_WORK_DIR, EditHandler, EngineFactory, EngineServices};
use crate::export::{DragOuts, ExportHandler};
use crate::import::ImportHandler;
use crate::jobs::{JobKind, JobManager};
use crate::media::{MediaBackend, ThumbnailHandler};
use crate::playback::{PlaybackSupport, ProxyHandler, ProxyShared, ProxyTools, proxy};

pub use crate::jobs::EventSink;

/// ライブラリを開くときにアプリから渡す、OS に依る実装（kura-core は OS を知らない。macOS は kura-mac で作る）。
#[derive(Clone)]
pub struct Services {
    /// メディア情報とサムネイル。
    pub media: Arc<dyn MediaBackend>,
    /// エンジンの部品（解析・エンジンのサムネイル・試聴の PCM・アニメのストリップが使う実行コンテキストとコーデックセット）を作る API。部品は
    /// 開いたライブラリごとに作り（[`LibrarySession::engine`]）、最初に使うときまで作らない。None ならエンジンを使わない。
    pub engine: Option<Arc<dyn EngineFactory>>,
    /// DB を新しいバージョンにするときの、空き容量の確認と始まり・終わり・失敗の通知。
    pub upgrade: UpgradeHooks,
    /// GC（M12 の段 3）の時計とバックアップの一覧。アプリはいつも本物（[`GcClock::system`]）。`kura-devtools edit crash-loop`
    /// の子だけが進めた時計を渡す。
    pub gc_clock: GcClock,
    /// バックアップの定期処理が確認する時（最初の待ちと間隔）。アプリはいつも既定（20 秒・1 時間）。テストが短くする。
    pub(crate) backup_checks: backup::Checks,
}

impl Services {
    /// メディアの実装だけ（エンジンなし、空きを確認せず、通知しない）。
    pub fn new(media: Arc<dyn MediaBackend>) -> Self {
        Self {
            media,
            engine: None,
            upgrade: UpgradeHooks::default(),
            gc_clock: GcClock::system(),
            backup_checks: backup::Checks::default(),
        }
    }

    /// バックアップの定期処理が確認する時を短くする（テスト：1 時間ごとの確認のあとに GC が投入されるのを見る）。
    #[cfg(test)]
    pub(crate) fn with_backup_checks(mut self, checks: backup::Checks) -> Self {
        self.backup_checks = checks;
        self
    }

    /// GC の時計を差し替える（`kura-devtools edit crash-loop` の子・テスト）。
    pub fn with_gc_clock(mut self, clock: GcClock) -> Self {
        self.gc_clock = clock;
        self
    }

    /// エンジンの部品を作る API を付ける。
    pub fn with_engine(mut self, factory: Arc<dyn EngineFactory>) -> Self {
        self.engine = Some(factory);
        self
    }

    /// DB を新しいバージョンにするときの確認と通知を付ける。
    pub fn with_upgrade(mut self, hooks: UpgradeHooks) -> Self {
        self.upgrade = hooks;
        self
    }
}

/// ライブラリの概要。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryInfo {
    pub name: String,
    pub path: PathBuf,
    /// ゴミ箱を除いたアイテム数。
    pub item_count: u64,
    /// 整合性チェックの結果（終わるまでは None）。
    pub integrity: Option<IntegrityReport>,
}

/// 開いているライブラリ。閉じる（drop する）と実行中のジョブを止め、次回の起動で再開する。
pub struct LibrarySession {
    library: Arc<Library>,
    editor_storage: EditorStorage,
    jobs: Arc<JobManager>,
    proxy: Arc<ProxyShared>,
    /// 解析のジョブと共有する、先に解くアイテム。
    analysis: Arc<AnalyzeShared>,
    /// このライブラリのエンジンの部品（内容は最初に使うときに作る）。
    engine: Option<Arc<EngineServices>>,
    integrity: Arc<Mutex<Option<IntegrityReport>>>,
    /// DB の定期バックアップ（閉じると止める）。
    backup: Mutex<backup::Scheduler>,
    startup: Mutex<Option<JoinHandle<()>>>,
    /// ドラッグアウトの管理（M15 段 5。閉じると作るのをやめ、一時フォルダを消す）。
    dragout: DragOuts,
    /// セッションを閉じ始めたフラグ（M31a：オンデマンド同期・未使用スキャン等を即座に中断する）。
    closing: Arc<AtomicBool>,
}

impl LibrarySession {
    /// 既存のライブラリを開く（新しいバージョンにするときは `services.upgrade` で空きを確認して通知する）。ほかのアプリが開いていれば
    /// `CoreError::LibraryInUse` で、何もせずに拒否する。
    pub fn open(path: &Path, sink: EventSink, services: Services) -> Result<Self> {
        let library = Library::open_with(path, &services.upgrade)?;
        Self::start(library, sink, services)
    }

    /// 先に取ったロックで、そのライブラリを開く（[`Library::open_locked`]。別のライブラリから切り替えるとき）。
    pub fn open_locked(lock: LibraryLock, sink: EventSink, services: Services) -> Result<Self> {
        let library = Library::open_locked(lock, &services.upgrade)?;
        Self::start(library, sink, services)
    }

    /// 新しいライブラリを作って開く。
    pub fn create(path: &Path, sink: EventSink, services: Services) -> Result<Self> {
        Self::start(Library::create(path)?, sink, services)
    }

    fn start(library: Library, sink: EventSink, services: Services) -> Result<Self> {
        let Services {
            media: backend,
            engine,
            gc_clock,
            backup_checks,
            upgrade,
        } = services;
        let library = Arc::new(library);
        // エンジンの部品はこのライブラリのもの（ffmpeg の一時ファイルは staging/engine。下の掃除で前回の残りが消える）。
        // 実行コンテキストとコーデックセットは、ジョブ・IPC が最初に使うときに作る（起動の経路に載せない）
        let engine = engine.map(|factory| {
            let e = Arc::new(EngineServices::new(
                factory,
                library.layout().staging_dir().join(ENGINE_WORK_DIR),
            ));
            // 作業用の PCM（staging/pcm）を書く前に空きを確認する（M13 段 2）
            e.set_free_space(upgrade.free_space.clone());
            e
        });
        // ジョブを動かす前に書きかけを消す（再開する取り込みは最初からコピーし直す）。
        // 待機中・一時停止中のダウンロードの作業フォルダは、続きから取るので残す
        let keep: Vec<String> = library.db().read(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT id FROM jobs WHERE kind = 'download' AND state IN ('queued', 'running', 'paused')",
            )?;
            let ids = stmt.query_map([], |row| row.get::<_, i64>(0))?;
            Ok(ids
                .map(|id| id.map(work_dir_name))
                .collect::<std::result::Result<_, _>>()?)
        })?;
        let staging_removed = clean_staging(library.layout(), &keep)?;
        // 台帳の予告の照合（M12 の保存・段 3 の GC が途中で落ちたもの）：台帳にないファイルを片付けてから、整合性チェックと
        // ジョブを動かす（チェックが置きかけのファイルを「DB にないファイル」と数えないように。docs/data-model.md §4）
        let settled = ledger::settle_pending(library.db(), library.layout())?;
        if settled > 0 {
            tracing::info!(settled, "台帳の予告を片付けました");
        }
        // プロジェクト原子的再同期の未完了インテント復旧（M31b。外付けドライブ未接続等は非致命で保留）
        match crate::project::sync_apply::reconcile_sync_intents(library.db()) {
            Ok(report) if report.touched_any() => {
                tracing::info!(
                    ?report,
                    "プロジェクト再同期の未完了インテントを復旧しました"
                );
            }
            Ok(_) => {}
            Err(err) => {
                tracing::warn!(%err, "プロジェクト再同期の未完了インテント復旧に失敗しました");
            }
        }
        let proxy = Arc::new(ProxyShared::default());
        let analysis = Arc::new(AnalyzeShared::default());
        let mut handlers: Vec<(JobKind, Arc<dyn crate::jobs::JobHandler>)> = vec![
            (
                JobKind::Import,
                Arc::new(ImportHandler::new(backend.clone())),
            ),
            (
                JobKind::Download,
                Arc::new(DownloadHandler::new(backend.clone())),
            ),
            (
                JobKind::Capture,
                Arc::new(CaptureHandler::new(backend.clone())),
            ),
            (
                JobKind::Thumbnail,
                Arc::new(ThumbnailHandler::new(backend).with_engine(engine.clone())),
            ),
            (
                JobKind::Export,
                Arc::new(ExportHandler::new(engine.clone())),
            ),
            // 登録したプロジェクトの再照合・原子的再同期（M15 段 2・M31b。変換再同期用にエンジンを渡す）
            (
                JobKind::Project,
                Arc::new(crate::project::scan::ProjectHandler::new(engine.clone())),
            ),
            // 知覚ハッシュ計算のバックフィル（M30。エンジンがあれば予算を確保してデコードする）
            (
                JobKind::Phash,
                Arc::new(crate::near_dup::PhashHandler::new(engine.clone())),
            ),
            (
                JobKind::Proxy,
                Arc::new(ProxyHandler::new(ProxyTools::detect(), proxy.clone())),
            ),
        ];
        // 解析・保存・GC はエンジンの部品があるときだけ（ないときは投入しない。JobManager::ensure_queued が登録のない種類を
        // 無視する）。保存は GC と同じ時計で、コミットのあとに GC の候補を数える
        if let Some(engine) = &engine {
            handlers.push((
                JobKind::Analyze,
                Arc::new(AnalyzeHandler::new(engine.clone(), analysis.clone())),
            ));
            handlers.push((
                JobKind::Edit,
                Arc::new(EditHandler::new(engine.clone()).with_gc(gc_clock.clone())),
            ));
            handlers.push((
                JobKind::Gc,
                Arc::new(GcHandler::new(engine.clone(), gc_clock.clone())),
            ));
            handlers.push((
                JobKind::Batch,
                Arc::new(
                    crate::edit::batch::BatchHandler::new(engine.clone()).with_gc(gc_clock.clone()),
                ),
            ));
            // 退役する読み取り側の記録をアンカーへ移す（M16 段 5）
            handlers.push((
                JobKind::Retire,
                Arc::new(crate::edit::retire::RetireHandler::new(engine.clone())),
            ));
        }
        let jobs = Arc::new(JobManager::new(library.clone(), handlers, sink)?);
        let integrity = Arc::new(Mutex::new(None));

        // 整合性チェックが終わってからジョブを動かす（チェック中に取り込みが進むと食い違いを誤って数えるため）
        let (lib, jobs2, slot) = (library.clone(), jobs.clone(), integrity.clone());
        let analyze = engine.is_some();
        let clock = gc_clock.clone();
        let startup = std::thread::Builder::new()
            .name("kura-startup".into())
            .spawn(move || {
                // サムネイル：前回落ちたときのフラグを片付け、作り方の指紋を照合する（ジョブを動かす前に。media::prepare_on_open）
                let thumbs_todo = crate::media::prepare_on_open(lib.db());
                let report = match integrity::check(
                    lib.db(),
                    lib.layout(),
                    staging_removed,
                    integrity::Depth::Startup,
                ) {
                    Ok(report) => report,
                    Err(err) => {
                        tracing::warn!(%err, "整合性チェックに失敗しました");
                        IntegrityReport {
                            staging_removed,
                            ..IntegrityReport::default()
                        }
                    }
                };
                if report.missing_files > 0
                    || report.orphan_files > 0
                    || report.unreferenced_blobs > 0
                {
                    tracing::warn!(?report, "DB とファイルに食い違いがあります");
                } else {
                    tracing::info!(?report, "整合性チェックが終わりました");
                }
                if let Ok(mut slot) = slot.lock() {
                    *slot = Some(report);
                }
                if let Err(err) = jobs2.start() {
                    tracing::error!(%err, "ジョブを開始できませんでした");
                }
                // サムネイルが未作成・作り直しのもの（前回の続き・M1 で取り込んだもの・作り方が変わったもの）があれば作る
                if thumbs_todo && let Err(err) = jobs2.ensure_queued(JobKind::Thumbnail, "{}") {
                    tracing::error!(%err, "サムネイルのジョブを投入できませんでした");
                }
                if analyze {
                    sync_analysis(&lib, &jobs2);
                    // 置き換えたバージョンの片付け（7 日とバックアップの条件を満たす候補・孤立した部品があるときだけ）
                    queue_gc(&lib, &jobs2, &clock);
                    // 退役する読み取り側の記録をアンカーへ移す（固定のセットに退役する読み取り側があり、移し終えたフラグと一覧が違うときだけ。
                    // M16 段 5。段 10 のあとは退役する読み取り側がないので投入しない）
                    let retiring = kura_engine::codec::CodecSet::pinned().retiring_ids();
                    if let Err(err) =
                        crate::edit::retire::queue_on_open(lib.db(), &jobs2, &retiring)
                    {
                        tracing::error!(%err, "旧バージョンの読み取りを残すジョブを投入できませんでした");
                    }
                }
                // 登録したプロジェクトがあれば再照合する（バックグラウンドで。変わったファイルだけハッシュする。M15 段 2 の決定 2）
                if let Err(err) = crate::project::queue_on_open(lib.db(), &jobs2) {
                    tracing::error!(%err, "プロジェクトの再照合を投入できませんでした");
                }
            })?;

        // バックアップの 1 時間ごとの確認のあとにも GC の候補を数える（エンジンの部品があるときだけ。閉じると定期処理が止まる）
        let on_check: backup::OnCheck = if engine.is_some() {
            gc_on_check(&library, &jobs, gc_clock)
        } else {
            Box::new(|| {})
        };
        let backup = Mutex::new(backup::Scheduler::start(
            library.layout().clone(),
            on_check,
            backup_checks,
        ));
        let dragout = DragOuts::new(
            library.clone(),
            engine.clone(),
            jobs.clone(),
            upgrade.free_space.clone(),
        );
        let editor_storage = library.editor_storage();
        Ok(Self {
            library,
            editor_storage,
            jobs,
            proxy,
            analysis,
            engine,
            integrity,
            backup,
            startup: Mutex::new(Some(startup)),
            dragout,
            closing: Arc::new(AtomicBool::new(false)),
        })
    }

    /// ライブラリ。
    pub fn library(&self) -> &Arc<Library> {
        &self.library
    }

    /// エディタ実行層（`kura-editor-runtime`）向けの不透明ストレージ境界ハンドル（ADR-305）。
    pub fn editor_storage(&self) -> &EditorStorage {
        &self.editor_storage
    }

    /// ジョブ。
    pub fn jobs(&self) -> &JobManager {
        &self.jobs
    }

    /// このライブラリのエンジンの部品（エンジンを使わないときは None）。ライブラリを開き直すと別物になる。
    pub fn engine(&self) -> Option<&Arc<EngineServices>> {
        self.engine.as_ref()
    }

    /// ドラッグアウトの管理（M15 段 5）。
    pub fn dragout(&self) -> &DragOuts {
        &self.dragout
    }

    /// このセッションが閉じ始めたかを伝えるフラグ（`close` の最初に true になる）。
    pub fn closing_flag(&self) -> Arc<AtomicBool> {
        self.closing.clone()
    }

    /// 外部ツールの場所が変わった：エンジンのコーデックセットを、次に使うときに作り直す（ffmpeg を探し直す）。解析のジョブを
    /// 投入し、作り直した組でデコーダの指紋を比べ直させる（読めるようになった形式の失敗を解き直す）。
    pub fn reload_tools(&self) {
        if let Some(engine) = &self.engine {
            engine.reload_codecs();
            if let Err(err) = self.jobs.ensure_queued(JobKind::Analyze, "{}") {
                tracing::warn!(%err, "解析のジョブを投入できませんでした");
            }
        }
    }

    /// インスペクタで選んだものを先に解析する（まだ解析していなければ解析のジョブを投入する）。解析を待っていれば true。
    /// 取り込み・サムネイルが動いている間は、それが終わるまで待つ（解析は譲る）。
    pub fn request_analysis(&self, ids: Vec<i64>) -> Result<bool> {
        let todo = self
            .library
            .db()
            .read(|conn| analysis_store::any_pending(conn, &ids))?;
        self.analysis.prioritize(ids);
        if todo {
            self.jobs.ensure_queued(JobKind::Analyze, "{}")?;
        }
        Ok(todo)
    }

    /// 解析できなかったものを、もう一度解析する（failed を pending に戻し、先に解く）。戻した数を返す。
    pub fn retry_analysis(&self, ids: Vec<i64>) -> Result<usize> {
        let retry = ids.clone();
        let n = self
            .library
            .db()
            .write(move |tx| analysis_store::retry_failed(tx, &retry))?;
        if n > 0 {
            self.analysis.prioritize(ids);
            self.jobs.ensure_queued(JobKind::Analyze, "{}")?;
        }
        Ok(n)
    }

    /// 知覚ハッシュのバックフィルジョブを投入する（すでに待機中・実行中なら false）。
    pub fn start_phash_backfill(&self) -> Result<bool> {
        Ok(self
            .jobs
            .ensure_queued_if_idle(JobKind::Phash, "{}")?
            .is_some())
    }

    /// 再生可否の表を受け取る。前回と変わっていれば判定をやり直し、判定・作成を待つものがあればプロキシのジョブを投入する。
    pub fn set_playback_support(&self, support: PlaybackSupport) -> Result<()> {
        let fingerprint = support.fingerprint();
        self.proxy.set_support(support);
        let todo = self
            .library
            .db()
            .write(move |tx| proxy::sync_support(tx, &fingerprint))?;
        if todo {
            self.jobs.ensure_queued(JobKind::Proxy, "{}")?;
        }
        Ok(())
    }

    /// 再生キューの今と次のアイテムのプロキシを先に作る。`force` なら、元のまま再生できなかったものを作成待ちに戻す。
    pub fn request_proxies(&self, ids: Vec<i64>, force: bool) -> Result<()> {
        self.proxy.prioritize(ids.clone());
        let todo = if force {
            self.library
                .db()
                .write(move |tx| proxy::force_pending(tx, &ids))?
        } else {
            self.library.db().read(|conn| proxy::any_todo(conn, &ids))?
        };
        if todo {
            self.jobs.ensure_queued(JobKind::Proxy, "{}")?;
        }
        Ok(())
    }

    /// 整合性チェックの結果（終わるまでは None）。
    pub fn integrity(&self) -> Option<IntegrityReport> {
        self.integrity.lock().ok().and_then(|r| r.clone())
    }

    /// 概要。
    pub fn info(&self) -> Result<LibraryInfo> {
        Ok(LibraryInfo {
            name: self.library.name(),
            path: self.library.layout().root().to_path_buf(),
            item_count: self.library.item_count()?,
            integrity: self.integrity(),
        })
    }

    /// 開く手順（整合性チェックとジョブの開始）が終わるまで待つ。
    pub fn wait_ready(&self) {
        if let Ok(mut slot) = self.startup.lock()
            && let Some(handle) = slot.take()
            && handle.join().is_err()
        {
            tracing::error!("起動時の処理が異常終了しました");
        }
    }

    /// 閉じる。実行中のジョブは次回の起動で再開する。最後に DB を閉じてライブラリのロックを放す（`Arc` で保持された
    /// ライブラリが残っても、開き直し・ほかのアプリが該当しない）。
    pub fn close(&self) {
        self.closing.store(true, Ordering::Release);
        // ドラッグアウトの用意をやめ、一時フォルダ（staging/dragout）を消す（描いている途中ならエンジンを止める前に。M15 段 5）
        self.dragout.close();
        // ライブラリの開いている間だけ有効な中止のフラグを立てる（試聴の /pcm の作業用のファイル作りを止める。M13 段 7）。
        // エディタを閉じる（中止 → キャッシュを空に → 確保を落とす → 予約枠を 0。待っている下書きは DB を閉じる前に置く）
        if let Some(engine) = &self.engine {
            engine.begin_close();
            engine.close_editor();
        }
        self.wait_ready();
        self.jobs.shutdown();
        if let Ok(mut backup) = self.backup.lock() {
            backup.stop();
        }
        // 作業用の PCM（staging/pcm）は全部消す（DB に記録しないので、残す理由がない。M13 段 2）
        if let Some(engine) = &self.engine {
            engine.work_pcm().clear();
        }
        // ffmpeg の一時ファイルの保存場所が空なら消す（次に開くときの掃除で「書きかけ」に数えないように）。内容が残っていれば
        // 次に開くときの掃除で消す
        if let Some(engine) = &self.engine {
            match std::fs::remove_dir(engine.work_dir()) {
                Ok(()) => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => {
                    tracing::debug!(%err, "エンジンの一時ファイルの保存場所を残しました");
                }
            }
        }
        // DB を閉じてからロックを放す（drop 任せだと、IPC が保持した Arc で遅れ、開き直しが自分のロックと競合する）
        self.library.close();
    }

    /// いまのバックアップを作る（設定画面の「今すぐバックアップ」）。
    pub fn backup_now(&self) -> Result<backup::BackupInfo> {
        backup::create(self.library.layout(), crate::time::now_ms())
    }
}

/// GC の候補（7 日とバックアップの条件を満たす削除待ちのバージョン・部品のフラグ）があれば GC のジョブを投入する（開いたあと・バックアップの
/// 1 時間ごとの確認）。
/// バックアップの 1 時間ごとの確認のあとに呼ぶもの：GC の候補があれば投入する（輪にならないよう、ライブラリとジョブは弱い参照で
/// 持つ。閉じたあとは何もしない）。
fn gc_on_check(library: &Arc<Library>, jobs: &Arc<JobManager>, clock: GcClock) -> backup::OnCheck {
    let (lib, jobs) = (Arc::downgrade(library), Arc::downgrade(jobs));
    Box::new(move || {
        if let (Some(lib), Some(jobs)) = (lib.upgrade(), jobs.upgrade()) {
            queue_gc(&lib, &jobs, &clock);
        }
    })
}

fn queue_gc(lib: &Library, jobs: &JobManager, clock: &GcClock) {
    if let Err(err) = gc::queue_if_due(lib, clock, || jobs.ensure_queued(JobKind::Gc, "{}")) {
        tracing::warn!(%err, "GC のジョブを投入できませんでした");
    }
}

/// 起動のスレッドで、整合性チェックのあとに呼ぶ：解析の計画の指紋を比べ（変わった種類だけ pending に戻す）、解析を待つもの・
/// 投影の作り直しのフラグがあれば解析のジョブを投入する。デコーダの全体の指紋はジョブがコーデックセットを作ったときに比べる（起動の経路で
/// Platform・External の段の組を作らない）が、固定の段だけの指紋（`CodecSet::pinned()`。組み立ては軽い）は起動で比べ、変わって
/// いれば解析のジョブを投入する（更新で固定の段の読み取り側が替わったら、取り込みも保存もしなくても読み直す。M16 段 5）。
fn sync_analysis(lib: &Library, jobs: &JobManager) {
    let synced = kura_engine::analysis::registry()
        .map_err(|e| crate::CoreError::Invalid(format!("解析の登録表を作れません: {e}")))
        .and_then(|registry| PlanFingerprint::current(&registry))
        .and_then(|current| {
            let pinned = DecoderFingerprint::of(&kura_engine::codec::CodecSet::pinned());
            lib.db().write(move |tx| {
                let sync = analysis_store::sync_plan(tx, &current)?;
                let pinned = analysis_store::sync_pinned(tx, &pinned)?;
                Ok((sync, pinned))
            })
        });
    match synced {
        Ok((sync, pinned)) if sync.todo || pinned => {
            if let Err(err) = jobs.ensure_queued(JobKind::Analyze, "{}") {
                tracing::error!(%err, "解析のジョブを投入できませんでした");
            }
        }
        Ok(_) => {}
        Err(err) => tracing::warn!(%err, "解析の計画を確認できませんでした"),
    }
}

impl Drop for LibrarySession {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edit::services::fake::FakeEngineFactory;
    use crate::import::{ImportInput, ImportOptions, start_import};
    use crate::library::UpgradeEvent;
    use crate::media::fake::FakeBackend;
    use std::time::Duration;

    fn sink() -> EventSink {
        Arc::new(|_| {})
    }

    fn services() -> Services {
        Services::new(Arc::new(FakeBackend))
    }

    /// GC はライブラリを開いたあと、7 日を過ぎた削除待ちのバージョン（か部品のフラグ）があるときだけ投入する（候補がなければジョブを作らない）。
    #[test]
    fn gc_is_queued_on_open_only_when_due() {
        use crate::edit::testing::{insert_item, insert_version};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("L.kuralib");
        let gc_jobs = |session: &LibrarySession| -> i64 {
            session
                .library()
                .db()
                .read(|c| {
                    Ok(
                        c.query_row("SELECT count(*) FROM jobs WHERE kind = 'gc'", [], |r| {
                            r.get(0)
                        })?,
                    )
                })
                .unwrap()
        };
        let engine = || {
            Services::new(Arc::new(FakeBackend)).with_engine(Arc::new(FakeEngineFactory::default()))
        };
        {
            let session = LibrarySession::create(&path, sink(), engine()).unwrap();
            session.wait_ready();
            assert!(session.jobs().wait_idle(Duration::from_secs(30)));
            assert_eq!(gc_jobs(&session), 0, "候補がなければ投入しない");
            session
                .library()
                .db()
                .write(|tx| {
                    let a = insert_item(tx, 1, [1; 32]);
                    insert_version(tx, a, 0, [10; 32], "hold", None);
                    insert_version(tx, a, 1, [11; 32], "waiting", None);
                    insert_version(tx, a, 2, [1; 32], "hold", None);
                    Ok(())
                })
                .unwrap();
            for hash in [[1u8; 32], [10; 32], [11; 32]] {
                let file = session.library().layout().content_path(&hash, "png");
                std::fs::create_dir_all(file.parent().unwrap()).unwrap();
                std::fs::write(&file, "x").unwrap();
            }
        }
        // バージョン 1 はずっと前（テストの補助の時刻）に置き換えた：開くと GC が投入される（照合できない記録なので次回へ回す）
        let session = LibrarySession::open(&path, sink(), engine()).unwrap();
        session.wait_ready();
        assert!(session.jobs().wait_idle(Duration::from_secs(30)));
        assert_eq!(gc_jobs(&session), 1);
        let record = session
            .jobs()
            .list(&crate::jobs::JobFilter {
                kinds: vec![JobKind::Gc],
                ..Default::default()
            })
            .unwrap()
            .remove(0);
        assert_eq!(record.state, crate::jobs::JobState::Done);
        let result: serde_json::Value =
            serde_json::from_str(record.result_json.as_deref().unwrap()).unwrap();
        assert_eq!(result["deferred"], 1, "{result}");
        // エンジンの部品がなければ GC は登録されず、投入しない
        drop(session);
        let session = LibrarySession::open(&path, sink(), services()).unwrap();
        session.wait_ready();
        assert_eq!(gc_jobs(&session), 1);
    }

    /// 開いたとき（M16 段 5・10）：退役する読み取り側の移し替えは、固定のセットに退役する読み取り側があり、その一覧が移し終えたフラグと違う
    /// ときだけ投入する（`edit::retire::queue_on_open`。投入方法は retire_tests が確認する）。段 10 で symphonia の Vorbis・AAC を
    /// 外したので、今の固定のセットには退役する読み取り側がなく、外した識別子の記録の入力があっても投入しない（読み取り側がないので移せない。
    /// アンカーのないものは作り直すと `DecoderGone`）。固定の段のデコーダの指紋が前と違えば解析のジョブを投入する（最初は置くだけ）。
    /// 同じなら、開き直しても投入しない。
    #[test]
    fn retire_and_pinned_decoders_are_checked_on_open() {
        use crate::analysis::plan::{DECODERS_KEY, PINNED_KEY};
        use crate::edit::retire::DONE_KEY;
        use crate::edit::testing::{insert_item, insert_version};
        use crate::settings;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("L.kuralib");
        let jobs_of = |session: &LibrarySession, kind: &str| -> i64 {
            let kind = kind.to_string();
            session
                .library()
                .db()
                .read(|c| {
                    Ok(
                        c.query_row("SELECT count(*) FROM jobs WHERE kind = ?1", [&kind], |r| {
                            r.get(0)
                        })?,
                    )
                })
                .unwrap()
        };
        let engine = || {
            Services::new(Arc::new(FakeBackend)).with_engine(Arc::new(FakeEngineFactory::default()))
        };
        assert!(
            kura_engine::codec::CodecSet::pinned()
                .retiring_ids()
                .is_empty()
        );
        let open = || {
            let session = LibrarySession::open(&path, sink(), engine()).unwrap();
            session.wait_ready();
            assert!(session.jobs().wait_idle(Duration::from_secs(30)));
            session
        };
        let mark = |session: &LibrarySession| -> Option<Vec<String>> {
            session
                .library()
                .db()
                .read(|c| settings::get(c, DONE_KEY))
                .unwrap()
        };
        {
            let session = LibrarySession::create(&path, sink(), engine()).unwrap();
            session.wait_ready();
            assert!(session.jobs().wait_idle(Duration::from_secs(30)));
            assert_eq!(jobs_of(&session, "retire"), 0);
            assert_eq!(jobs_of(&session, "analyze"), 0, "指紋は置くだけ");
            assert_eq!(
                mark(&session),
                None,
                "退役する読み取り側がなければフラグも置かない"
            );
            let pinned: Option<DecoderFingerprint> = session
                .library()
                .db()
                .read(|c| settings::get(c, PINNED_KEY))
                .unwrap();
            assert_eq!(
                pinned,
                Some(DecoderFingerprint::of(
                    &kura_engine::codec::CodecSet::pinned()
                ))
            );
            // 外した読み取り側の記録の入力（段 5 のジョブを回す前のライブラリ）と、前のバージョンのアプリのフラグ・指紋
            let mut older = DecoderFingerprint::of(&kura_engine::codec::CodecSet::pinned());
            older
                .0
                .insert("ogg".into(), vec!["ogg-vorbis-symphonia-dec/3".into()]);
            session
                .library()
                .db()
                .write(move |tx| {
                    let a = insert_item(tx, 1, [1; 32]);
                    insert_version(tx, a, 0, [10; 32], "hold", None);
                    insert_version(tx, a, 1, [1; 32], "hold", None);
                    tx.execute(
                        r#"UPDATE item_version_inputs
                              SET recorded = '{"decoded":{"codec":"ogg-vorbis-symphonia-dec/3"}}'"#,
                        [],
                    )?;
                    // 解析を待つものはない（解析のジョブを投入するのは指紋が変わったときだけ）
                    tx.execute("UPDATE items SET analysis_state = 'ready'", [])?;
                    settings::set(
                        tx,
                        DONE_KEY,
                        &vec!["ogg-vorbis-symphonia-dec/3".to_string()],
                    )?;
                    settings::set(tx, PINNED_KEY, &older)?;
                    settings::set(tx, DECODERS_KEY, &older)?;
                    Ok(())
                })
                .unwrap();
        }
        let session = open();
        assert_eq!(
            jobs_of(&session, "retire"),
            0,
            "退役する読み取り側がないので投入しない"
        );
        assert_eq!(jobs_of(&session, "analyze"), 1, "固定の段の指紋が変わった");
        assert_eq!(
            mark(&session),
            Some(vec!["ogg-vorbis-symphonia-dec/3".to_string()]),
            "前のフラグはそのまま"
        );
        drop(session);
        let session = open();
        assert_eq!(jobs_of(&session, "retire"), 0);
        assert_eq!(jobs_of(&session, "analyze"), 1, "指紋が同じなら投入しない");
    }

    /// バックアップの 1 時間ごとの確認のあとにも GC の候補を数え、候補があれば GC を 1 件投入する（開いたときは候補がなく、開いた
    /// まま 7 日が過ぎた場合。ADR-170 (5)）。確認の間隔はテストで短くする。
    #[test]
    fn gc_is_queued_after_the_hourly_backup_check() {
        use crate::edit::testing::{insert_item, insert_version};
        use std::sync::atomic::{AtomicI64, Ordering};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("L");
        let now = Arc::new(AtomicI64::new(1_000));
        let clock = {
            let now = now.clone();
            GcClock::new(
                Arc::new(move || now.load(Ordering::SeqCst)),
                Arc::new(|_| Ok(Vec::new())),
            )
        };
        let services = Services::new(Arc::new(FakeBackend))
            .with_engine(Arc::new(FakeEngineFactory::default()))
            .with_gc_clock(clock)
            .with_backup_checks(backup::Checks {
                first: Duration::from_millis(50),
                every: Duration::from_millis(50),
            });
        let session = LibrarySession::create(&path, sink(), services).unwrap();
        session.wait_ready();
        // バージョン 1 はテストの補助の時刻（5）に置き換えた：今（1,000）からは 7 日たっていないので、候補はない
        session
            .library()
            .db()
            .write(|tx| {
                let a = insert_item(tx, 1, [1; 32]);
                insert_version(tx, a, 0, [10; 32], "hold", None);
                insert_version(tx, a, 1, [11; 32], "waiting", None);
                insert_version(tx, a, 2, [1; 32], "hold", None);
                Ok(())
            })
            .unwrap();
        for hash in [[1u8; 32], [10; 32], [11; 32]] {
            let file = session.library().layout().content_path(&hash, "png");
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(&file, "x").unwrap();
        }
        let gc_jobs = || -> i64 {
            session
                .library()
                .db()
                .read(|c| {
                    Ok(
                        c.query_row("SELECT count(*) FROM jobs WHERE kind = 'gc'", [], |r| {
                            r.get(0)
                        })?,
                    )
                })
                .unwrap()
        };
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(gc_jobs(), 0, "候補がなければ確認しても投入しない");
        // 開いたまま 8 日たった：次の確認のあとに GC が投入される
        now.store(5 + 8 * 24 * 60 * 60 * 1000, Ordering::SeqCst);
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while gc_jobs() == 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "確認のあとに GC が投入されません"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        // 確認するたびに候補を数え直すが、待っている GC は 1 本まで（`ensure_queued`）
        let waiting: i64 = session
            .library()
            .db()
            .read(|c| {
                Ok(c.query_row(
                    "SELECT count(*) FROM jobs WHERE kind = 'gc' AND state = 'queued'",
                    [],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert!(waiting <= 1);
        session.close();
    }

    #[test]
    fn create_then_reopen_reports_integrity() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Kura Library");
        {
            let session = LibrarySession::create(&path, sink(), services()).unwrap();
            session.wait_ready();
            let info = session.info().unwrap();
            assert_eq!(info.name, "Kura Library");
            assert_eq!(info.item_count, 0);
            assert_eq!(info.integrity, Some(IntegrityReport::default()));
        }
        let path = dir.path().join("Kura Library.kuralib");
        std::fs::write(path.join("staging/leftover"), "x").unwrap();
        let session = LibrarySession::open(&path, sink(), services()).unwrap();
        session.wait_ready();
        assert_eq!(session.integrity().unwrap().staging_removed, 1);
    }

    /// 保存が予告のあと・台帳に載せる前に落ちた（置いたファイルが台帳にない）ライブラリを開くと、整合性チェックの前に予告を
    /// 照合してファイルを片付けるので、「DB にないファイル」が数えられない。
    #[test]
    fn opening_settles_announcements_before_the_integrity_check() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("L.kuralib");
        let placed = [7u8; 32];
        {
            let session = LibrarySession::create(&path, sink(), services()).unwrap();
            session.wait_ready();
            let lib = session.library();
            lib.db()
                .write(move |tx| {
                    ledger::announce(tx, &placed, "png", ledger::PendingKind::Place, Some(1), 1)
                })
                .unwrap();
            let file = lib.layout().content_path(&placed, "png");
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(&file, "x").unwrap();
        }
        let session = LibrarySession::open(&path, sink(), services()).unwrap();
        session.wait_ready();
        let report = session.integrity().unwrap();
        assert_eq!((report.orphan_files, report.missing_files), (0, 0));
        assert!(
            !session
                .library()
                .layout()
                .content_path(&placed, "png")
                .exists()
        );
        let left: i64 = session
            .library()
            .db()
            .read(|c| Ok(c.query_row("SELECT count(*) FROM ledger_pending", [], |r| r.get(0))?))
            .unwrap();
        assert_eq!(left, 0);
    }

    #[test]
    fn imports_through_the_session() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("a.jpg"), "a").unwrap();
        let session = LibrarySession::create(&dir.path().join("L"), sink(), services()).unwrap();
        start_import(
            session.jobs(),
            &ImportInput {
                paths: vec![src],
                options: ImportOptions::default(),
            },
        )
        .unwrap();
        session.wait_ready();
        assert!(session.jobs().wait_idle(Duration::from_secs(10)));
        assert_eq!(session.info().unwrap().item_count, 1);
        // 取り込みのあとサムネイルまで作られる
        let state: String = session
            .library()
            .db()
            .read(|c| Ok(c.query_row("SELECT thumb_state FROM items", [], |r| r.get(0))?))
            .unwrap();
        assert_eq!(state, "ready");
    }

    /// エンジンの部品はライブラリごとに作り、開いただけ（整合性チェック・ジョブの開始まで）では内容を作らない。
    /// ライブラリを切り替えると別物になり、ffmpeg の一時ファイルはそのライブラリの staging/engine に置く。
    #[test]
    fn the_engine_is_per_library_and_built_on_first_use() {
        let dir = tempfile::tempdir().unwrap();
        let factory = Arc::new(FakeEngineFactory::default());
        let a = LibrarySession::create(
            &dir.path().join("A"),
            sink(),
            services().with_engine(factory.clone()),
        )
        .unwrap();
        a.wait_ready();
        assert!(a.jobs().wait_idle(Duration::from_secs(10)));
        let engine_a = a.engine().unwrap().clone();
        assert_eq!((factory.runtimes(), factory.codec_builds()), (0, 0));
        assert!(engine_a.runtime_if_built().is_none());
        assert!(engine_a.codecs_if_built().is_none());
        let staging_a = dir.path().join("A.kuralib/staging/engine");
        assert_eq!(engine_a.work_dir(), staging_a);

        engine_a.runtime().unwrap();
        engine_a.codecs();
        assert_eq!((factory.runtimes(), factory.codec_builds()), (1, 1));
        drop(a);

        let b = LibrarySession::create(
            &dir.path().join("B"),
            sink(),
            services().with_engine(factory.clone()),
        )
        .unwrap();
        b.wait_ready();
        let engine_b = b.engine().unwrap();
        assert!(!Arc::ptr_eq(&engine_a, engine_b));
        assert!(engine_b.runtime_if_built().is_none());
        assert!(engine_b.codecs_if_built().is_none());
        engine_b.codecs();
        assert_eq!(
            factory.work_dirs(),
            [staging_a, dir.path().join("B.kuralib/staging/engine")]
        );
        drop(b);

        // 同じライブラリを開き直しても、前の部品は使わない
        let again = LibrarySession::open(
            &dir.path().join("A.kuralib"),
            sink(),
            services().with_engine(factory.clone()),
        )
        .unwrap();
        assert!(!Arc::ptr_eq(&engine_a, again.engine().unwrap()));
        assert!(again.engine().unwrap().runtime_if_built().is_none());
    }

    /// M13 段 2：作業用の PCM のストアは staging/pcm で、開くときに空きを測る関数を受け取る。閉じると全部消して空のストアも
    /// 消し、前回の残り（強制終了）は開くときの staging の掃除で消える。
    #[test]
    fn work_pcm_lives_in_staging_and_is_cleared_on_close() {
        use crate::edit::work_pcm::WorkKey;
        use crate::library::upgrade::FreeSpaceFn;
        let dir = tempfile::tempdir().unwrap();
        let factory = Arc::new(FakeEngineFactory::default());
        let mut svc = services().with_engine(factory.clone());
        // 本物（kura_mac::volume_capacity）と同じく、ないパスでは空きを測れない
        svc.upgrade.free_space =
            Some(Arc::new(|p: &Path| p.exists().then_some(1u64 << 20)) as Arc<FreeSpaceFn>);
        let session = LibrarySession::create(&dir.path().join("L"), sink(), svc).unwrap();
        session.wait_ready();
        let engine = session.engine().unwrap().clone();
        let pcm_dir = dir.path().join("L.kuralib/staging/pcm");
        assert_eq!(engine.work_pcm().dir(), pcm_dir);
        assert!(!pcm_dir.exists(), "開いたあとはストアがない");
        // 空きを測る関数が渡っている（1 MiB では足りない。ストアがまだなくても staging で測る）
        let key = WorkKey {
            source: [1; 32],
            format: "flac".into(),
            options: kura_engine::doc::DecodeOptions::default(),
            decoder: None,
        };
        let bound = kura_engine::Shape::Audio {
            rate: 8_000,
            channels: 1,
            frames: kura_engine::Dim::Exact(10),
        };
        let r = engine.work_pcm().ensure(
            &key,
            &bound,
            kura_engine::codec::anchor::AnchorContext::default(),
            |_| panic!("読まない"),
            &kura_engine::Limits::default(),
            &kura_engine::NoMonitor,
        );
        assert!(matches!(r, Err(crate::CoreError::NoSpace { .. })));
        // 閉じるとストアごと消える。ライブラリの開いている間だけ有効な中止のフラグも立つ（試聴の /pcm の作り途中を止める。M13
        // 段 7。`work_tests::pcm_work_file_creation_stops_when_the_library_closes`）
        std::fs::create_dir_all(&pcm_dir).unwrap();
        std::fs::write(pcm_dir.join("x.0.part"), b"x").unwrap();
        assert!(!engine.closing().canceled());
        session.close();
        assert!(!pcm_dir.exists());
        assert!(engine.closing().canceled());
        drop(session);
        // 強制終了で残ったものは、開くときの掃除で消える
        std::fs::create_dir_all(&pcm_dir).unwrap();
        std::fs::write(pcm_dir.join("y.wav"), b"y").unwrap();
        let again = LibrarySession::open(
            &dir.path().join("L.kuralib"),
            sink(),
            services().with_engine(factory),
        )
        .unwrap();
        again.wait_ready();
        assert!(!pcm_dir.exists());
    }

    /// 外部ツールの場所を変えたら、開いているライブラリのコーデックセットを作り直す（ffmpeg を探し直す）。
    #[test]
    fn reloading_tools_rebuilds_the_codec_set() {
        let dir = tempfile::tempdir().unwrap();
        let factory = Arc::new(FakeEngineFactory::default());
        let session = LibrarySession::create(
            &dir.path().join("L"),
            sink(),
            services().with_engine(factory.clone()),
        )
        .unwrap();
        let engine = session.engine().unwrap();
        let runtime = engine.runtime().unwrap().clone();
        let before = engine.codecs();
        session.reload_tools();
        let after = engine.codecs();
        assert!(!Arc::ptr_eq(&before, &after));
        assert_eq!(factory.codec_builds(), 2);
        assert!(Arc::ptr_eq(engine.runtime().unwrap(), &runtime));
    }

    #[test]
    fn without_a_factory_there_is_no_engine() {
        let dir = tempfile::tempdir().unwrap();
        let session = LibrarySession::create(&dir.path().join("L"), sink(), services()).unwrap();
        assert!(session.engine().is_none());
        session.reload_tools();
    }

    /// ffmpeg の一時ファイルの保存場所は、閉じるときに空なら消し（次に開くときに書きかけと数えない）、残っていれば次に開くときの
    /// 掃除で消す。
    #[test]
    fn the_engine_work_dir_is_removed_when_empty_and_cleaned_when_left() {
        let dir = tempfile::tempdir().unwrap();
        let factory = Arc::new(FakeEngineFactory::default());
        let services = || services().with_engine(factory.clone());
        let path = dir.path().join("L.kuralib");
        let session = LibrarySession::create(&path, sink(), services()).unwrap();
        let work = session.engine().unwrap().work_dir().to_path_buf();
        std::fs::create_dir_all(&work).unwrap();
        session.close();
        assert!(!work.exists());
        drop(session);

        let session = LibrarySession::open(&path, sink(), services()).unwrap();
        session.wait_ready();
        assert_eq!(session.integrity().unwrap().staging_removed, 0);
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(work.join("ffmpeg-1.wav"), "x").unwrap();
        drop(session);
        assert!(work.join("ffmpeg-1.wav").exists());

        let session = LibrarySession::open(&path, sink(), services()).unwrap();
        session.wait_ready();
        assert_eq!(session.integrity().unwrap().staging_removed, 1);
        assert!(!work.exists());
    }

    fn analysis_state(session: &LibrarySession) -> String {
        session
            .library()
            .db()
            .read(|c| Ok(c.query_row("SELECT analysis_state FROM items", [], |r| r.get(0))?))
            .unwrap()
    }

    /// エンジンのあるセッションでは、取り込みのあとに解析のジョブが投入される（取り込み・サムネイルのあとで動く）。開き直すと、
    /// 起動のスレッドで計画の指紋を比べて、待っているものがあれば投入する。失敗したものは要求されたら解き直す。
    #[test]
    fn analysis_runs_after_import_and_when_reopened() {
        use kura_engine::NoMonitor;
        use kura_engine::testgen::InputGen;
        use kura_engine::value::PixelFormat;

        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        std::fs::create_dir_all(&src).unwrap();
        let value = InputGen::PixelSprite {
            w: 32,
            h: 32,
            fmt: PixelFormat::Rgba8,
            seed: 4,
        }
        .generate()
        .unwrap();
        let (png, _) = crate::edit::CodecSet::pinned()
            .encode_bytes(&value, "png", &serde_json::json!({}), &NoMonitor)
            .unwrap();
        std::fs::write(src.join("sprite.png"), &png).unwrap();
        let factory = Arc::new(FakeEngineFactory::default());
        let services = || services().with_engine(factory.clone());
        let path = dir.path().join("L.kuralib");
        {
            let session = LibrarySession::create(&path, sink(), services()).unwrap();
            start_import(
                session.jobs(),
                &ImportInput {
                    paths: vec![src],
                    options: ImportOptions::default(),
                },
            )
            .unwrap();
            session.wait_ready();
            assert!(session.jobs().wait_idle(Duration::from_secs(30)));
            assert_eq!(analysis_state(&session), "ready");
            let plan: Option<String> = session
                .library()
                .db()
                .read(|c| crate::settings::get(c, crate::analysis::plan::PLAN_KEY))
                .unwrap()
                .map(|v: serde_json::Value| v.to_string());
            assert!(plan.is_some(), "起動のスレッドが計画の指紋を置く");
            session
                .library()
                .db()
                .write(|tx| {
                    tx.execute("UPDATE items SET analysis_state = 'pending'", [])?;
                    Ok(())
                })
                .unwrap();
        }
        let session = LibrarySession::open(&path, sink(), services()).unwrap();
        session.wait_ready();
        assert!(session.jobs().wait_idle(Duration::from_secs(30)));
        assert_eq!(
            analysis_state(&session),
            "ready",
            "開き直すと待っているものを解く"
        );

        let id: i64 = session
            .library()
            .db()
            .read(|c| Ok(c.query_row("SELECT id FROM items", [], |r| r.get(0))?))
            .unwrap();
        assert!(!session.request_analysis(vec![id]).unwrap(), "解析済み");
        assert_eq!(
            session.retry_analysis(vec![id]).unwrap(),
            0,
            "失敗していない"
        );
        session
            .library()
            .db()
            .write(|tx| {
                tx.execute("UPDATE items SET analysis_state = 'failed'", [])?;
                Ok(())
            })
            .unwrap();
        assert_eq!(session.retry_analysis(vec![id]).unwrap(), 1);
        assert!(session.jobs().wait_idle(Duration::from_secs(30)));
        assert_eq!(analysis_state(&session), "ready");
    }

    /// エンジンのないセッションでは解析のジョブを持たず、投入しない（取り込みは今までどおり終わる）。
    #[test]
    fn without_an_engine_analysis_is_not_queued() {
        let dir = tempfile::tempdir().unwrap();
        let session = LibrarySession::create(&dir.path().join("L"), sink(), services()).unwrap();
        session.wait_ready();
        assert_eq!(
            session
                .jobs()
                .ensure_queued(JobKind::Analyze, "{}")
                .unwrap(),
            None
        );
        assert!(!session.request_analysis(vec![1]).unwrap());
    }

    /// 開くときに、新しいバージョンにするための確認と通知を Library に渡す。
    #[test]
    fn opening_passes_the_upgrade_hooks() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("L.kuralib");
        std::fs::create_dir_all(&root).unwrap();
        {
            let mut conn = rusqlite::Connection::open(root.join(crate::library::DB_FILE)).unwrap();
            crate::db::apply_pragmas(&conn).unwrap();
            crate::db::migrate_until(&mut conn, crate::db::MIGRATIONS.len() - 1).unwrap();
        }
        let events = Arc::new(Mutex::new(Vec::new()));
        let seen = events.clone();
        let hooks = UpgradeHooks {
            free_space: None,
            notify: Some(Arc::new(move |e: &UpgradeEvent| {
                seen.lock().unwrap().push(e.clone());
            })),
        };
        let session = LibrarySession::open(&root, sink(), services().with_upgrade(hooks)).unwrap();
        let events = events.lock().unwrap();
        assert!(
            matches!(
                events.as_slice(),
                [UpgradeEvent::Started { .. }, UpgradeEvent::Finished { .. }]
            ),
            "{events:?}"
        );
        assert!(session.library().migration().upgraded());
    }

    /// 同じライブラリを 2 つ目に開こうとすると（ほかのアプリの代わりに、同じプロセスで別に開く）、`LibraryInUse` で拒否し、
    /// staging の掃除などをしない。1 つ目を閉じれば開ける（掃除はそのとき）。
    #[test]
    fn a_second_open_of_the_same_library_is_refused_without_side_effects() {
        let dir = tempfile::tempdir().unwrap();
        let first = LibrarySession::create(&dir.path().join("L"), sink(), services()).unwrap();
        first.wait_ready();
        let root = first.library().layout().root().to_path_buf();
        std::fs::write(root.join("staging/leftover"), "x").unwrap();
        let err = LibrarySession::open(&root, sink(), services())
            .err()
            .unwrap();
        assert!(matches!(err, crate::CoreError::LibraryInUse), "{err}");
        assert!(root.join("staging/leftover").exists(), "staging を消さない");
        assert!(matches!(
            LibrarySession::create(&root, sink(), services()).err(),
            Some(crate::CoreError::Conflict(_))
        ));
        // 1 つ目はそのまま使える
        assert_eq!(first.info().unwrap().item_count, 0);

        first.close();
        let second = LibrarySession::open(&root, sink(), services()).unwrap();
        second.wait_ready();
        assert_eq!(second.integrity().unwrap().staging_removed, 1);
    }

    /// 閉じると、DB を閉じてからロックを明示的に外す。開いている間に子プロセスを起動していても、IPC の代わりに
    /// `Arc<Library>` を保持していても、閉じたらすぐ開き直せる。保持している側の DB は閉じている（子がロックのファイルを
    /// 継がないことは、外さずに閉じる経路の `lock::tests::children_do_not_inherit_the_lock_file` が確認する）。
    #[test]
    fn close_releases_the_lock_despite_children_and_held_arcs() {
        let dir = tempfile::tempdir().unwrap();
        let session = LibrarySession::create(&dir.path().join("L"), sink(), services()).unwrap();
        session.wait_ready();
        let root = session.library().layout().root().to_path_buf();
        let mut child = std::process::Command::new("sleep")
            .arg("5")
            .spawn()
            .unwrap();
        let held = session.library().clone();
        assert!(held.lock().is_held());

        session.close();
        assert!(!held.lock().is_held());
        assert!(matches!(
            held.db().read(|_| Ok(())),
            Err(crate::CoreError::DbClosed)
        ));
        let reopened = LibrarySession::open(&root, sink(), services());
        child.kill().unwrap();
        child.wait().unwrap();
        let reopened = reopened.unwrap();
        reopened.wait_ready();
        assert!(reopened.library().lock().is_held());
        // 閉じたほうを drop しても、開き直したほうのロックは外れない
        drop(session);
        drop(held);
        assert!(matches!(
            Library::open(&root).err(),
            Some(crate::CoreError::LibraryInUse)
        ));
    }
}
