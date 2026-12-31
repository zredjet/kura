//! アプリの状態（開いているライブラリとアプリ全体の設定）。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};

use kura_core::capture::LoginBrowser;
use kura_core::edit::EngineFactory;
use kura_core::library::{
    EventSink, LibraryLock, LibrarySession, Services, UpgradeEvent, UpgradeHooks, is_library,
    upgrade::UpgradeNotifyFn,
};
use kura_core::ml_models::MlModelManager;
use kura_core::playback::PlaybackSupport;

use crate::config::{self, AppConfig, DownloadPrefs, PlayerPrefs, RecentLibrary, ThemePreference};
use crate::dto::RecentLibraryDto;
use crate::error::{AppError, AppErrorCode};

/// 開く・作るライブラリ（[`AppState::replace_session`]）。
#[derive(Debug, Clone, Copy)]
pub enum LibraryTarget<'a> {
    /// 既存のライブラリを開く。
    Open(&'a Path),
    /// 新しいライブラリを作って開く。
    Create(&'a Path),
}

#[derive(Clone)]
struct ActiveSession {
    id: u64,
    session: Arc<LibrarySession>,
}

/// Tauri の状態として持つもの。
pub struct AppState {
    session: RwLock<Option<ActiveSession>>,
    /// セッションを開くたびに単調増加する ID（1 始まり。切替直後の遅着イベント識別用）。
    next_session_id: AtomicU64,
    config_path: PathBuf,
    config: Mutex<AppConfig>,
    /// フロントが起動時に作る再生可否の表（ライブラリを開き直したら渡し直す）。
    support: RwLock<Option<PlaybackSupport>>,
    /// アプリが開いたログイン用の Chrome（DevTools でつないでいる。ADR-111）。
    login: Arc<Mutex<Option<LoginBrowser>>>,
    /// エンジンの部品を作る API。ライブラリを開くたびに渡し、ライブラリごとの部品を作らせる。
    engine: Arc<dyn EngineFactory>,
    /// Core ML モデルの管理主体（`<app_support>/models`、M32b-1）。
    ml_models: Arc<MlModelManager>,
    /// ライブラリを開く・作る・戻すのを 1 つずつにするロック（同じライブラリを並んで開くと、新しいバージョンにする前のバックアップが
    /// ぶつかって両方失敗する。起動の restore と開く操作が重なっても、2 回目は適用し終えたバージョンを開く）。
    opening: Mutex<()>,
}

impl AppState {
    /// 設定ファイルの場所を受け取って作る（エンジンの部品は macOS の実装で作る）。
    pub fn new(config_path: PathBuf) -> Self {
        let ml_models = Self::build_ml_models(&config_path);
        let engine = Arc::new(crate::engine::MacEngineFactory::with_ml_models(Arc::clone(
            &ml_models,
        )));
        Self::with_engine_and_models(config_path, engine, ml_models)
    }

    /// 設定ファイルの場所と、エンジンの部品を作る API から作る（テスト用）。
    #[cfg(test)]
    pub fn with_engine(config_path: PathBuf, engine: Arc<dyn EngineFactory>) -> Self {
        let ml_models = Self::build_ml_models(&config_path);
        Self::with_engine_and_models(config_path, engine, ml_models)
    }

    fn build_ml_models(config_path: &Path) -> Arc<MlModelManager> {
        let base_dir = config_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/tmp")));
        let raw_models_dir = base_dir.join("models");
        let models_dir = std::path::absolute(&raw_models_dir).unwrap_or(raw_models_dir);
        let manager = Arc::new(MlModelManager::new(
            models_dir,
            Arc::new(kura_mac::MacModelDownloader),
            Arc::new(kura_mac::MacModelCompiler),
        ));
        let cleaned = manager.cleanup_stale_staging();
        if cleaned > 0 {
            tracing::info!(
                cleaned,
                "中断された AI モデルの一時作業フォルダを掃除しました"
            );
        }
        manager
    }

    fn with_engine_and_models(
        config_path: PathBuf,
        engine: Arc<dyn EngineFactory>,
        ml_models: Arc<MlModelManager>,
    ) -> Self {
        let config = config::load(&config_path);
        kura_core::tools::set_overrides(config.tools.clone());
        Self {
            session: RwLock::new(None),
            next_session_id: AtomicU64::new(1),
            config_path,
            config: Mutex::new(config),
            support: RwLock::new(None),
            login: Arc::new(Mutex::new(None)),
            engine,
            ml_models,
            opening: Mutex::new(()),
        }
    }

    /// Core ML モデルの管理主体（M32b-1）。
    pub fn ml_models(&self) -> &Arc<MlModelManager> {
        &self.ml_models
    }

    /// 進行中の AI モデルダウンロードをすべて中止する（アプリ終了時用）。
    pub fn cancel_ml_downloads(&self) {
        self.ml_models.cancel_all();
    }

    /// ライブラリを開く・作る・戻す間持つロック（[`AppState::replace_session`] は自分で取る。restore のように「開いているか」を
    /// 確認してから開くときは、これを持ったまま [`AppState::replace_session_locked`] を呼ぶ）。
    pub fn opening(&self) -> MutexGuard<'_, ()> {
        self.opening.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// ライブラリを開く・作るときに渡すもの：メディアの実装（macOS と ffmpeg）、エンジンの部品を作る API、DB を新しいバージョンに
    /// するときの空きの確認（kura-mac の `volume_capacity`）とイベント `library://upgrade`。
    pub fn services(&self, app: &tauri::AppHandle) -> Services {
        Services::new(kura_mac::media_backend())
            .with_engine(self.engine.clone())
            .with_upgrade(UpgradeHooks {
                free_space: Some(Arc::new(|path: &Path| {
                    kura_mac::volume_capacity(path).map(|v| v.available_bytes)
                })),
                notify: Some(upgrade_notify(app.clone())),
            })
    }

    /// ログイン用の Chrome の置き場所。
    pub fn login_slot(&self) -> Arc<Mutex<Option<LoginBrowser>>> {
        self.login.clone()
    }

    /// ログイン用の Chrome を閉じる（アプリを終えるとき。DevTools のポートを開いたままにしない）。
    pub fn close_login(&self) {
        let browser = self.login.lock().ok().and_then(|mut slot| slot.take());
        drop(browser);
    }

    /// 開いているライブラリ。なければ NotFound。
    pub fn session(&self) -> Result<Arc<LibrarySession>, AppError> {
        self.session_with_id().map(|(_, session)| session)
    }

    /// 開いているライブラリとセッション ID。なければ NotFound。
    pub fn session_with_id(&self) -> Result<(u64, Arc<LibrarySession>), AppError> {
        self.session
            .read()
            .map_err(|_| AppError::internal("状態を読めません"))?
            .as_ref()
            .map(|entry| (entry.id, entry.session.clone()))
            .ok_or_else(|| AppError::new(AppErrorCode::NotFound, "ライブラリが開かれていません"))
    }

    /// 開いているライブラリ（なければ None）。
    pub fn current(&self) -> Option<Arc<LibrarySession>> {
        self.current_with_id().map(|(_, session)| session)
    }

    /// 開いているライブラリとセッション ID（なければ None）。
    pub fn current_with_id(&self) -> Option<(u64, Arc<LibrarySession>)> {
        self.session
            .read()
            .ok()
            .and_then(|s| s.as_ref().map(|entry| (entry.id, entry.session.clone())))
    }

    /// 前回開いたライブラリ。
    pub fn last_library(&self) -> Option<PathBuf> {
        self.config.lock().ok().and_then(|c| c.last_library.clone())
    }

    /// アプリのテーマ設定。
    pub fn theme(&self) -> ThemePreference {
        self.config.lock().map(|c| c.theme).unwrap_or_default()
    }

    /// アプリのテーマ設定を変えて保存する（変化がなければ `config::save` を呼ばない）。
    pub fn set_theme(&self, theme: ThemePreference) -> Result<ThemePreference, AppError> {
        self.update_config_if_changed(|c| {
            let changed = c.theme != theme;
            c.theme = theme;
            (changed, c.theme)
        })
    }

    /// 最近開いたライブラリの一覧（存在確認と現在のアクティブ判定を付与）。
    pub fn recent_libraries_dto(&self) -> Vec<RecentLibraryDto> {
        let entries: Vec<RecentLibrary> = self
            .config
            .lock()
            .map(|c| c.recent_libraries.clone())
            .unwrap_or_default();
        self.build_recent_dtos(entries)
    }

    /// 指定ライブラリのピン留め状態を変えて保存し、更新後の一覧を返す（変化がなければ `config::save` を呼ばない）。
    pub fn set_recent_library_pinned(
        &self,
        path: &Path,
        pinned: bool,
    ) -> Result<Vec<RecentLibraryDto>, AppError> {
        let normalized = config::normalize_recent_path(path);
        let entries = self.update_config_if_changed(|c| {
            let changed = c.set_recent_library_pinned_normalized(&normalized, path, pinned);
            (changed, c.recent_libraries.clone())
        })?;
        Ok(self.build_recent_dtos(entries))
    }

    /// 指定ライブラリを最近開いた一覧から外して保存し、更新後の一覧を返す。
    /// 不在パスを削除する場合はアクティブ判定にかかわらず `last_library` もクリアし、変化がなければ保存をスキップする。
    pub fn remove_recent_library(&self, path: &Path) -> Result<Vec<RecentLibraryDto>, AppError> {
        let normalized = config::normalize_recent_path(path);
        let exists = is_library(path) || is_library(&normalized);
        let is_active = self.current().is_some_and(|s| {
            let active_norm = config::normalize_recent_path(s.library().layout().root());
            config::same_library_path_lexical(&active_norm, &normalized)
                || config::same_library_path_lexical(s.library().layout().root(), path)
        });
        let clear_last = !is_active || !exists;
        let last_snapshot = self.last_library();
        let last_matches = clear_last
            && last_snapshot
                .as_deref()
                .is_some_and(|last| config::same_library_path(last, &normalized));
        let entries = self.update_config_if_changed(|c| {
            let effective_last_matches =
                last_matches && c.last_library.as_deref() == last_snapshot.as_deref();
            let changed = c.remove_recent_library_normalized(
                &normalized,
                path,
                clear_last,
                effective_last_matches,
            );
            (changed, c.recent_libraries.clone())
        })?;
        Ok(self.build_recent_dtos(entries))
    }

    fn build_recent_dtos(&self, entries: Vec<RecentLibrary>) -> Vec<RecentLibraryDto> {
        let active_root = self
            .current()
            .map(|s| s.library().layout().root().to_path_buf());
        let active_norm = active_root.as_deref().map(config::normalize_recent_path);
        entries
            .into_iter()
            .map(|entry| {
                let exists = is_library(&entry.path);
                let active = match (active_root.as_deref(), active_norm.as_deref()) {
                    (Some(raw_root), Some(norm_root)) => {
                        config::same_library_path_lexical(raw_root, &entry.path)
                            || config::same_library_path_lexical(norm_root, &entry.path)
                            || config::same_library_path(norm_root, &entry.path)
                    }
                    _ => false,
                };
                RecentLibraryDto {
                    path: entry.path.to_string_lossy().into_owned(),
                    name: entry.name,
                    last_opened_at: entry.last_opened_at,
                    pinned: entry.pinned,
                    exists,
                    active,
                }
            })
            .collect()
    }

    /// ライブラリを開く（作る）。前のライブラリは閉じ、`remember` なら場所を「前回のライブラリ」として保存する。開く・作る・
    /// 戻すは 1 つずつ（[`AppState::opening`] のロック）。別のライブラリへ切り替えるときは、前のライブラリを閉じる前に開く先の
    /// ロックを取り、ほかのアプリが開いていれば前のライブラリを残したまま `LibraryInUse` を返す（M12）。
    pub fn replace_session(
        &self,
        target: LibraryTarget<'_>,
        make_sink: impl FnOnce(u64) -> EventSink,
        services: Services,
        remember: bool,
    ) -> Result<(u64, Arc<LibrarySession>), AppError> {
        let _opening = self.opening();
        self.replace_session_locked(target, make_sink, services, remember)
    }

    /// [`AppState::replace_session`] の、ロック（[`AppState::opening`]）を持っている呼び出し側のためのもの。
    pub fn replace_session_locked(
        &self,
        target: LibraryTarget<'_>,
        make_sink: impl FnOnce(u64) -> EventSink,
        services: Services,
        remember: bool,
    ) -> Result<(u64, Arc<LibrarySession>), AppError> {
        let (session_id, session) = match target {
            LibraryTarget::Open(path) => {
                // 閉じる前に取る（取れなければ、前のライブラリを閉じずに拒否する）
                let lock = self.lock_before_switching(path)?;
                self.close();
                let session_id = self.next_session_id.fetch_add(1, Ordering::Relaxed);
                let sink = make_sink(session_id);
                let session = match lock {
                    Some(lock) => LibrarySession::open_locked(lock, sink, services)?,
                    None => LibrarySession::open(path, sink, services)?,
                };
                (session_id, session)
            }
            // 作るのはまだない場所なので、ほかのアプリが開いていることはない（作るのに失敗すれば前のライブラリは閉じている。
            // フロントは初回の画面に戻って理由を出す）
            LibraryTarget::Create(path) => {
                self.close();
                let session_id = self.next_session_id.fetch_add(1, Ordering::Relaxed);
                let sink = make_sink(session_id);
                (session_id, LibrarySession::create(path, sink, services)?)
            }
        };
        let session = Arc::new(session);
        let root = session.library().layout().root().to_path_buf();
        if let Ok(mut slot) = self.session.write() {
            *slot = Some(ActiveSession {
                id: session_id,
                session: session.clone(),
            });
        }
        if remember {
            self.remember(&root);
        }
        if let Some(support) = self.support.read().ok().and_then(|s| s.clone())
            && let Err(err) = session.set_playback_support(support)
        {
            tracing::warn!(%err, "再生可否の表をライブラリに渡せませんでした");
        }
        Ok((session_id, session))
    }

    /// 再生可否の表を受け取り、開いているライブラリにも渡す。
    pub fn set_playback_support(&self, support: PlaybackSupport) -> Result<(), AppError> {
        if let Ok(mut slot) = self.support.write() {
            *slot = Some(support.clone());
        }
        if let Some(session) = self.current() {
            session.set_playback_support(support)?;
        }
        Ok(())
    }

    /// 再生の設定。
    pub fn player_prefs(&self) -> PlayerPrefs {
        self.config
            .lock()
            .map(|c| c.player.clone())
            .unwrap_or_default()
    }

    /// 再生の設定を変えて保存する（保存成功時のみメモリへ確定）。
    pub fn set_player_prefs(&self, prefs: PlayerPrefs) -> Result<PlayerPrefs, AppError> {
        let prefs = prefs.clamped();
        self.update_config(|c| {
            c.player = prefs.clone();
            prefs.clone()
        })
    }

    /// ダウンロードの設定。
    pub fn download_prefs(&self) -> DownloadPrefs {
        self.config
            .lock()
            .map(|c| c.download.clone())
            .unwrap_or_default()
    }

    /// ダウンロードの設定を変えて保存する（規則は確認してから）。
    pub fn set_download_prefs(&self, prefs: DownloadPrefs) -> Result<DownloadPrefs, AppError> {
        for rule in &prefs.rules {
            kura_core::download::validate_rule(rule)?;
        }
        self.update_config(|c| c.download = prefs.clone())?;
        Ok(prefs)
    }

    /// キャプチャ用の Chrome のプロファイル（アプリの設定のフォルダの中。docs/architecture.md §10）。
    pub fn capture_profile_dir(&self) -> PathBuf {
        let base = self
            .config_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default();
        kura_core::capture::profile_dir(&base)
    }

    /// 外部ツールの場所を指定する（None で指定をやめる）。
    pub fn set_tool_path(&self, tool: &str, path: Option<PathBuf>) -> Result<(), AppError> {
        let tools = self.update_config(|c| {
            match &path {
                Some(path) => c.tools.insert(tool.to_string(), path.clone()),
                None => c.tools.remove(tool),
            };
            c.tools.clone()
        })?;
        kura_core::tools::set_overrides(tools);
        // 開いているライブラリのエンジンのコーデックセットを、次に使うときに作り直す（ffmpeg を探し直す）
        if let Some(session) = self.current() {
            session.reload_tools();
        }
        Ok(())
    }

    /// 設定を変えて保存する（ディスク保存に成功したときのみメモリ上の `AppConfig` へ確定する）。
    fn update_config<T>(&self, change: impl FnOnce(&mut AppConfig) -> T) -> Result<T, AppError> {
        self.update_config_if_changed(|c| (true, change(c)))
    }

    /// 変更があったときだけディスクへ保存し、成功時のみメモリへ確定する（no-op 時は保存をスキップする）。
    fn update_config_if_changed<T>(
        &self,
        change: impl FnOnce(&mut AppConfig) -> (bool, T),
    ) -> Result<T, AppError> {
        let mut config = self
            .config
            .lock()
            .map_err(|_| AppError::internal("設定を読めません"))?;
        let mut next = config.clone();
        let (changed, out) = change(&mut next);
        if changed {
            config::save(&self.config_path, &next)
                .map_err(|err| AppError::internal(format!("設定を保存できませんでした: {err}")))?;
            *config = next;
        }
        Ok(out)
    }

    /// 別のライブラリへ切り替える前に、開く先 `path` のライブラリのロックを取る（取れなければ `LibraryInUse` などで、前の
    /// ライブラリはそのまま）。何も開いていないとき（開く処理が取る）、開いているのと同じライブラリのとき（場所の書き方が
    /// 違っても。閉じれば自分のロックが外れる）、ライブラリでない場所（開く処理が NotFound で拒否する。ロックファイルを作らない）は
    /// 取らずに None。
    fn lock_before_switching(&self, path: &Path) -> Result<Option<LibraryLock>, AppError> {
        let Some(current) = self.current() else {
            return Ok(None);
        };
        if !is_library(path) || current.library().lock().is_for(path) {
            return Ok(None);
        }
        Ok(Some(LibraryLock::acquire(path)?))
    }

    /// 開いているライブラリを閉じる（実行中のジョブは次回の起動で再開する）。
    pub fn close(&self) {
        let previous = self.session.write().ok().and_then(|mut s| s.take());
        if let Some(previous) = previous {
            previous.session.close();
        }
    }

    fn remember(&self, root: &Path) {
        let normalized = config::normalize_recent_path(root);
        let now = config::unix_now_ms();
        let Ok(mut config) = self.config.lock() else {
            return;
        };
        let mut next = config.clone();
        next.last_library = Some(root.to_path_buf());
        next.upsert_recent_library_normalized(&normalized, root, now);
        if let Err(err) = config::save(&self.config_path, &next) {
            tracing::warn!(%err, "アプリの設定を保存できませんでした");
        } else {
            *config = next;
        }
    }
}

/// DB を新しいバージョンにする通知を、イベント `library://upgrade` にしてフロントへ送る。
pub fn upgrade_notify(app: tauri::AppHandle) -> Arc<UpgradeNotifyFn> {
    Arc::new(move |event: &UpgradeEvent| {
        let payload = crate::dto::LibraryUpgradeEvent::from(event);
        if let Err(err) = tauri_specta::Event::emit(&payload, &app) {
            tracing::warn!(%err, "ライブラリの更新の通知を送れませんでした");
        }
    })
}

/// 進捗イベントの送り先を作る（セッション ID を付与して切替直後の遅着イベントを識別する）。
pub fn event_sink(app: tauri::AppHandle, session_id: u64) -> EventSink {
    Arc::new(move |event| {
        let payload = crate::dto::JobProgress::from_event(event, session_id);
        if let Err(err) = tauri_specta::Event::emit(&payload, &app) {
            tracing::warn!(%err, "進捗イベントを送れませんでした");
        }
    })
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use kura_core::edit::{CodecSet, RuntimeConfig};
    use kura_core::media::NoBackend;

    use super::*;

    /// コーデックセットを作った回数を数えるダミーのファクトリ。
    #[derive(Default)]
    struct Counting(AtomicUsize);

    impl EngineFactory for Counting {
        fn runtime_config(&self) -> RuntimeConfig {
            RuntimeConfig {
                cores: Some(2),
                ..RuntimeConfig::default()
            }
        }

        fn codecs(&self, _work_dir: &Path) -> CodecSet {
            self.0.fetch_add(1, Ordering::SeqCst);
            CodecSet::default()
        }
    }

    /// 1 つ前のバージョン（最後のマイグレーション 0023 を適用する前）のライブラリを作る（マイグレーションを足したら、ここで取り消すものも
    /// 最後のものに替える）。
    fn library_before_last_migration(root: &Path) {
        let library = kura_core::library::Library::create(root).unwrap();
        let before = kura_core::db::MIGRATIONS.len() - 1;
        assert_eq!(
            kura_core::db::MIGRATIONS[before].name,
            "0023_recipe_ml_inputs",
            "取り消すマイグレーションを最後のものに替える"
        );
        library
            .db()
            .write(move |tx| {
                // 0023 を取り消す：edit_recipes の列を落とし、edit_job_blobs を (job_id, blob_id) の形へ戻す
                tx.execute_batch(&format!(
                    "ALTER TABLE edit_recipes DROP COLUMN pre_steps;
                     ALTER TABLE edit_recipes DROP COLUMN ml_inputs;
                     CREATE TABLE edit_job_blobs_old (
                       job_id  INTEGER NOT NULL,
                       blob_id INTEGER NOT NULL REFERENCES blobs(id),
                       PRIMARY KEY (job_id, blob_id)
                     ) WITHOUT ROWID;
                     INSERT OR IGNORE INTO edit_job_blobs_old (job_id, blob_id)
                       SELECT job_id, blob_id FROM edit_job_blobs;
                     DROP TABLE edit_job_blobs;
                     ALTER TABLE edit_job_blobs_old RENAME TO edit_job_blobs;
                     CREATE INDEX idx_edit_job_blobs_blob ON edit_job_blobs(blob_id);
                     PRAGMA user_version = {before};"
                ))?;
                Ok(())
            })
            .unwrap();
    }

    /// 同じライブラリを並んで開いても（起動の restore と開く操作が重なるなど）、開く・作る・戻すは 1 つのロックで順に行うので、
    /// 新しいバージョンにするのと、その前のバックアップは 1 回だけ（2 回目は適用し終えたバージョンを開く）。
    #[test]
    fn opening_the_same_library_in_parallel_upgrades_once() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("L.kuralib");
        library_before_last_migration(&root);
        let state =
            AppState::with_engine(dir.path().join("app.json"), Arc::new(Counting::default()));
        let events: Arc<Mutex<Vec<String>>> = Arc::default();
        let seen = events.clone();
        let notify: Arc<UpgradeNotifyFn> = Arc::new(move |e: &UpgradeEvent| {
            let name = match e {
                UpgradeEvent::Started { .. } => "started",
                UpgradeEvent::Finished { .. } => "finished",
                UpgradeEvent::Failed { .. } => "failed",
            };
            seen.lock().unwrap().push(name.to_string());
        });
        let services = || {
            Services::new(Arc::new(NoBackend)).with_upgrade(UpgradeHooks {
                free_space: None,
                notify: Some(notify.clone()),
            })
        };
        let barrier = std::sync::Barrier::new(2);
        let upgraded: Vec<bool> = std::thread::scope(|s| {
            let handles: Vec<_> = (0..2)
                .map(|_| {
                    s.spawn(|| {
                        barrier.wait();
                        let (_, session) = state
                            .replace_session(
                                LibraryTarget::Open(&root),
                                |_| Arc::new(|_| {}),
                                services(),
                                false,
                            )
                            .unwrap();
                        session.library().migration().upgraded()
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        assert_eq!(
            events.lock().unwrap().as_slice(),
            ["started", "finished"],
            "新しいバージョンにするのは 1 回だけ"
        );
        assert_eq!(upgraded.iter().filter(|u| **u).count(), 1);
        state.close();
    }

    /// 外部ツールの場所を変えると（tools_set_path）、開いているライブラリのエンジンのコーデックセットを作り直す。
    #[test]
    fn setting_a_tool_path_rebuilds_the_engine_codecs() {
        let dir = tempfile::tempdir().unwrap();
        let factory = Arc::new(Counting::default());
        let state = AppState::with_engine(dir.path().join("app.json"), factory.clone());
        let (_, session) = state
            .replace_session(
                LibraryTarget::Create(&dir.path().join("L")),
                |_| Arc::new(|_| {}),
                Services::new(Arc::new(NoBackend)).with_engine(factory.clone()),
                false,
            )
            .unwrap();
        let engine = session.engine().unwrap().clone();
        let before = engine.codecs();
        assert_eq!(factory.0.load(Ordering::SeqCst), 1);

        let tool = dir.path().join("mpv");
        std::fs::write(&tool, "").unwrap();
        state.set_tool_path("mpv", Some(tool)).unwrap();
        let after = engine.codecs();
        assert!(!Arc::ptr_eq(&before, &after));
        assert_eq!(factory.0.load(Ordering::SeqCst), 2);
        state.set_tool_path("mpv", None).unwrap();
        state.close();
    }

    /// 別のライブラリへ切り替えるとき、ほかのアプリが開いていれば（ロックを持っていれば）`LibraryInUse` で拒否し、今の
    /// ライブラリは開いたまま使える。放されれば切り替えられ、前のライブラリのロックは閉じたときに外れる（保持した Arc が残って
    /// いても）。開いているのと同じライブラリは、場所の書き方が違っても開き直せる。
    #[test]
    fn switching_to_a_library_held_elsewhere_keeps_the_current_one() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("A.kuralib"), dir.path().join("B.kuralib"));
        drop(kura_core::library::Library::create(&b).unwrap());
        let state =
            AppState::with_engine(dir.path().join("app.json"), Arc::new(Counting::default()));
        let services = || Services::new(Arc::new(NoBackend));
        let open = |target| state.replace_session(target, |_| Arc::new(|_| {}), services(), true);
        let (first_id, first) = open(LibraryTarget::Create(&a)).unwrap();
        first.wait_ready();

        // ほかのアプリの代わりに、同じプロセスで B を開いておく
        let other = kura_core::library::Library::open(&b).unwrap();
        let err = open(LibraryTarget::Open(&b)).err().unwrap();
        assert_eq!(err.code, AppErrorCode::LibraryInUse);
        let (current_id, current) = state.session_with_id().unwrap();
        assert_eq!(
            current_id, first_id,
            "切り替わっていなければセッション ID もそのまま"
        );
        assert!(Arc::ptr_eq(&current, &first), "今のライブラリが残る");
        assert_eq!(current.info().unwrap().item_count, 0, "DB も開いたまま");
        assert_eq!(state.last_library().as_deref(), Some(a.as_path()));

        // 同じライブラリを別の書き方（シンボリックリンク）で開き直すのは、自分のロックと競合しない
        let link = dir.path().join("link.kuralib");
        std::os::unix::fs::symlink(&a, &link).unwrap();
        let (reopened_id, reopened) = open(LibraryTarget::Open(&link)).unwrap();
        assert!(
            reopened_id > first_id,
            "同じライブラリの開き直しでもセッション ID は単調増加する"
        );
        assert!(!Arc::ptr_eq(&reopened, &first));
        reopened.wait_ready();

        drop(other);
        let (switched_id, switched) = open(LibraryTarget::Open(&b)).unwrap();
        assert!(
            switched_id > reopened_id,
            "別ライブラリ切替でもセッション ID は単調増加する"
        );
        switched.wait_ready();
        assert_eq!(state.last_library().as_deref(), Some(b.as_path()));
        // 前のライブラリ（A）は閉じてロックが外れている（Arc を保持していても）
        drop(kura_core::library::Library::open(&a).unwrap());
        drop((first, reopened));
        state.close();
    }

    #[test]
    fn tracks_recent_libraries_pin_remove_exists_active_and_theme_preference() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("app.json");
        let a = dir.path().join("Alpha.kuralib");
        let b = dir.path().join("Beta.kuralib");
        let state = AppState::with_engine(cfg_path.clone(), Arc::new(Counting::default()));
        let services = || Services::new(Arc::new(NoBackend));

        // 既定テーマは Dark、変更すると app.json へ永続化される
        assert_eq!(state.theme(), ThemePreference::Dark);
        assert_eq!(
            state.set_theme(ThemePreference::Light).unwrap(),
            ThemePreference::Light
        );
        assert_eq!(config::load(&cfg_path).theme, ThemePreference::Light);
        assert_eq!(
            state.set_theme(ThemePreference::System).unwrap(),
            ThemePreference::System
        );
        assert_eq!(config::load(&cfg_path).theme, ThemePreference::System);

        // Alpha 作成 → Beta 作成で履歴が自動更新され、active/exists が正確に付く
        let (_, s_a) = state
            .replace_session(
                LibraryTarget::Create(&a),
                |_| Arc::new(|_| {}),
                services(),
                true,
            )
            .unwrap();
        s_a.wait_ready();
        let list = state.recent_libraries_dto();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "Alpha");
        assert!(list[0].active);
        assert!(list[0].exists);
        assert!(!list[0].pinned);

        let (_, s_b) = state
            .replace_session(
                LibraryTarget::Create(&b),
                |_| Arc::new(|_| {}),
                services(),
                true,
            )
            .unwrap();
        s_b.wait_ready();
        let list = state.recent_libraries_dto();
        assert_eq!(list.len(), 2);
        assert!(
            list.iter()
                .any(|e| e.name == "Beta" && e.active && e.exists)
        );
        assert!(
            list.iter()
                .any(|e| e.name == "Alpha" && !e.active && e.exists)
        );

        // ピン留めで Alpha が先頭へ移動し永続化される
        let pinned = state.set_recent_library_pinned(&a, true).unwrap();
        assert_eq!(pinned[0].name, "Alpha");
        assert!(pinned[0].pinned);
        assert!(config::load(&cfg_path).recent_libraries[0].pinned);

        // Alpha のフォルダを消すと exists = false になり、削除で一覧から消える
        std::fs::remove_dir_all(&a).unwrap();
        let after_missing = state.recent_libraries_dto();
        let alpha_missing = after_missing.iter().find(|e| e.name == "Alpha").unwrap();
        assert!(!alpha_missing.exists);
        assert!(!alpha_missing.active);

        let after_remove = state.remove_recent_library(&a).unwrap();
        assert_eq!(after_remove.len(), 1);
        assert_eq!(after_remove[0].name, "Beta");
        assert!(after_remove[0].active);
        // Beta がアクティブなまま last_library も残っている
        assert!(state.last_library().is_some());

        // 不在パス削除時は is_active でも last_library が必ずクリアされる
        std::fs::remove_dir_all(&b).unwrap();
        let after_missing_active = state.remove_recent_library(&b).unwrap();
        assert!(after_missing_active.is_empty());
        assert!(state.last_library().is_none());

        state.close();
    }

    #[test]
    fn config_save_failure_preserves_in_memory_state_and_noop_skips_save() {
        // 1. config_path がディレクトリで save が必ず失敗するとき、メモリ上の theme 等は書き換わらない
        let dir = tempfile::tempdir().unwrap();
        let bad_cfg_path = dir.path().join("unwritable-dir");
        std::fs::create_dir(&bad_cfg_path).unwrap();
        let broken_state = AppState::with_engine(bad_cfg_path, Arc::new(Counting::default()));
        assert_eq!(broken_state.theme(), ThemePreference::Dark);
        assert!(broken_state.set_theme(ThemePreference::Light).is_err());
        assert_eq!(
            broken_state.theme(),
            ThemePreference::Dark,
            "ディスク保存に失敗したらメモリ状態も巻き戻ったまま"
        );

        // 2. 変更なしの set_theme / pin / remove（no-op）では app.json を書き出さない
        let cfg_path = dir.path().join("noop-app.json");
        let state = AppState::with_engine(cfg_path.clone(), Arc::new(Counting::default()));
        assert!(!cfg_path.exists());
        assert_eq!(
            state.set_theme(ThemePreference::Dark).unwrap(),
            ThemePreference::Dark
        );
        assert!(
            !cfg_path.exists(),
            "同一テーマ設定は no-op で保存をスキップする"
        );
        assert!(
            state
                .set_recent_library_pinned(Path::new("/nope.kuralib"), true)
                .unwrap()
                .is_empty()
        );
        assert!(
            state
                .remove_recent_library(Path::new("/nope.kuralib"))
                .unwrap()
                .is_empty()
        );
        assert!(
            !cfg_path.exists(),
            "no-op な pin / remove では config::save を呼ばない"
        );
    }
}
