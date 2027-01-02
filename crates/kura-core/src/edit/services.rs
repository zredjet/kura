//! エンジンの部品（実行コンテキストとコーデックセット）を、開いているライブラリごとに 1 つ持つ（M11。docs/editing.md §12）。
//!
//! - 解析・エンジンのサムネイル（ジョブ）・試聴の PCM・アニメのストリップ（その場の読み取り）が、同じ実行コンテキスト（プレビューと一括の
//!   2 つのプールとメモリの予算。[`EngineRuntime`]）と、同じコーデックセット（[`CodecSet`]）を使う。
//! - どちらも最初に使うときに、使うスレッド（ジョブ・IPC の `spawn_blocking`）で作る。ライブラリを開くだけでは作らない
//!   （NFR-01 の起動の経路に載せない。プールのスレッドと ffmpeg の問い合わせは、使うまで起こさない）。
//! - 作る関数（[`EngineFactory`]）はアプリが外から渡す。kura-core は OS を知らない（物理メモリ・ImageIO・AudioToolbox・
//!   システムのフォントは kura-mac）。テストはダミーのファクトリで Linux でも回る。
//! - ライブラリごとに作る（ライブラリを切り替えたら別物）。コーデックセットの ffmpeg の一時ファイルの保存場所は、そのライブラリの
//!   `staging/engine`（開くときの掃除で消える）。
//! - 外部ツールの場所を変えたら（`tools_set_path`）コーデックセットを作り直す（[`EngineServices::reload_codecs`]。ffmpeg を
//!   探し直す）。使っている途中の組（`Arc`）は使い終わるまで生きる。実行コンテキストは作り直さない（予算を 2 つにしない。プールも
//!   ツールに依らない）。そのため、実行コンテキストは `OnceLock`、コーデックセットは作り直せるストアに持つ。
//! - 試聴の PCM の読んだ結果のストア（[`PcmCache`]。保持している間はこの実行コンテキストの予算を持つ）もライブラリごとに持ち、閉じる
//!   （部品を捨てる）ときにすぐ手放す（M11 の検証 E2：アプリに 1 つだと、前のライブラリの音声と予算の確保を TTL まで持ち続け、
//!   新しいライブラリの予算はそれを数えなかった）。
//! - ライブラリの開いている間だけ有効な中止のフラグ（[`EngineServices::closing`]。M13 段 7）：閉じる・切り替えるときに
//!   [`EngineServices::begin_close`] で立て（`LibrarySession::close` の最初。部品を捨てるときも）、戻さない（部品はライブラリ
//!   ごとに作り直す）。試聴の `/pcm` の作業用のファイル作りなど、ジョブでないその場の用意が監視に使い、閉じたら止まる
//!   （作りかけの `.part` は消える）。エディタの開く途中の中止（`editor::cancel_open`・`close_editor`）とは別の経路。

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use kura_edit_contract::{ActiveEditor, Reservation};
use kura_engine::codec::DecodeStamp;
use kura_engine::monitor::CancelFlag;
use kura_engine::{Digest, Monitor, Value};

pub use kura_engine::codec::CodecSet;

use super::anchors::Anchor;
use super::runtime::{EngineRuntime, RuntimeConfig};
use super::work_pcm::{WORK_PCM_DIR, WorkHandle, WorkPcmStore};
use crate::Result;
use crate::asset::pcm::{CACHE_TTL, PcmCache};
use crate::library::upgrade::FreeSpaceFn;

/// ffmpeg の段の一時ファイルの保存場所（ライブラリの `staging/` の下の名前）。
pub const ENGINE_WORK_DIR: &str = "engine";

/// エンジンの部品を作る API。アプリ（src-tauri・kura-devtools）が kura-mac で実装して渡す。どちらも最初に使うときに 1 回だけ
/// 呼ばれる（コーデックセットは、ツールの場所を変えたあとにもう一度）。
pub trait EngineFactory: Send + Sync {
    /// 実行コンテキストの設定（物理メモリなど）。
    fn runtime_config(&self) -> RuntimeConfig;
    /// コーデックセット（固定の段 → Platform → ffmpeg）。`work_dir` は ffmpeg の一時ファイルの保存場所。呼ぶたびに外部ツールを
    /// 探し直す（設定で指定した場所を含む）。
    fn codecs(&self, work_dir: &Path) -> CodecSet;
    /// 一括加工のファイルの耐久の取り方（M14 段 4。ADR-190 (2)・ADR-193）。既定は 1 件ずつ `sync_all` で区切りは何もしない
    /// （[`FullSync`]。保存のジョブと同じ耐久）。kura-mac は 1 件ずつ fsync・区切りで F_FULLFSYNC。
    fn durability(&self) -> Arc<dyn Durability> {
        Arc::new(FullSync)
    }
    /// 画像（不透明 RGBX8）から水平線の補正角（時計回り正の度）を提案する検出器（M19 段 7。kura-mac は Vision）。
    /// 既定は `None`（OS 非依存テスト・非 macOS ビルド用）。
    fn horizon_detector(&self) -> Option<Arc<dyn HorizonDetector>> {
        None
    }
    /// 別プロセスワーカー `--kura-ml-worker` を駆動する ML マスク生成器（M26 段 3。`src-tauri` は `ProcessMlMaskProvider::own_exe`）。
    /// 既定は `None`（OS 非依存テスト・既定ファクトリ用）。
    fn ml_mask_provider(&self) -> Option<Arc<dyn crate::ml_worker::MlMaskProvider>> {
        None
    }
    /// Core ML モデル管理主体（M32b-1。`src-tauri` は `<app_support>/models` を指す `MlModelManager`）。
    /// 既定は `None`（OS 非依存テスト・既定ファクトリ用）。
    fn ml_model_manager(&self) -> Option<Arc<crate::ml_models::MlModelManager>> {
        None
    }
}

/// 水平線検出の提案結果（`image.rotate` の時計回り正の補正角［度］と信頼度 `0.0..=1.0`）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HorizonSuggestion {
    /// ノード入力を水平に戻すための回転角（度、`[-180, 180]`、時計回り正）。
    pub angle_deg: f64,
    /// 検出器の信頼度（`0.0..=1.0`）。
    pub confidence: f32,
}

/// 8 ビット不透明 RGBX8 画素列から水平線の傾き補正角を提案する OS 非依存トレイト（M19 段 7）。
pub trait HorizonDetector: Send + Sync {
    /// 行を詰めた `width × height × 4` バイトの RGBX8 から水平線を検出し、見つかれば補正角を返す。
    fn detect_horizon(
        &self,
        rgba: &[u8],
        width: u32,
        height: u32,
    ) -> std::result::Result<Option<HorizonSuggestion>, String>;
}

/// ファイルの耐久の取り方（一括加工。M14 段 4）：1 件ずつは安い同期で置き、まとまりのコミットの前に 1 回だけ区切りの同期を
/// 取る。区切りの同期のあとにコミットするので、DB が内容の永続になっていないファイルを指すことはない。
pub trait Durability: Send + Sync {
    /// 1 つのファイルを同期する（1 件ずつ。ドライブのキャッシュまで流さなくてよい）。
    fn sync_file(&self, file: &std::fs::File) -> std::io::Result<()>;
    /// それまでに同期したファイルを永続にする区切り（ドライブのキャッシュを流す。`file` は同じボリュームのファイル）。
    fn barrier(&self, file: &std::fs::File) -> std::io::Result<()>;
}

/// 既定の耐久：1 件ずつ `sync_all`（macOS では F_FULLFSYNC）。区切りは何もしない（もう永続になっている）。
pub struct FullSync;

impl Durability for FullSync {
    fn sync_file(&self, file: &std::fs::File) -> std::io::Result<()> {
        file.sync_all()
    }

    fn barrier(&self, _file: &std::fs::File) -> std::io::Result<()> {
        Ok(())
    }
}

/// 開いているライブラリのエンジンの部品。[`crate::library::LibrarySession`] が開くときに作り、閉じると捨てる。
pub struct EngineServices {
    factory: Arc<dyn EngineFactory>,
    work_dir: PathBuf,
    runtime: OnceLock<Arc<EngineRuntime>>,
    /// 実行コンテキストを作るのを 1 つにする（同時に使い始めても、プールを 2 回作らない）。
    runtime_init: Mutex<()>,
    /// コーデックセット（作り直せるように `OnceLock` ではなくストアにする。作る間はロックを持ち、2 回作らない）。
    codecs: Mutex<Option<Arc<CodecSet>>>,
    /// 試聴の PCM の読んだ結果のストア（このライブラリのもの。監視のスレッドは保持したときだけ起きる）。
    pcm: Arc<PcmCache>,
    /// 開いているエディタ（ライブラリに 1 つ。M12。kura:// の `/edit` もここから引く）。
    editor: Mutex<Option<Arc<dyn ActiveEditor>>>,
    /// エディタの予約枠の持ち主（エディタどうしで共有し、外すのは持ち主だけ）。
    reservation: Arc<Reservation>,
    /// 作業用の PCM のストア（`staging/pcm`。M13 段 2）。
    work_pcm: Arc<WorkPcmStore>,
    /// エディタが保存に貸している入力（エディタのセッションごと。M13 段 3）。
    lent: Mutex<BTreeMap<String, LentInput>>,
    /// ライブラリの開いている間だけ有効な中止のフラグ（閉じる・切り替えるときに立てる。M13 段 7）。
    closing: CancelFlag,
    /// 水平線検出器（ファクトリから遅延取得。M19 段 7）。
    horizon: OnceLock<Option<Arc<dyn HorizonDetector>>>,
    /// ML マスク生成プロバイダ（ファクトリから遅延取得。M26 段 3）。
    ml_provider: OnceLock<Option<Arc<dyn crate::ml_worker::MlMaskProvider>>>,
    /// Core ML モデル管理主体（ファクトリから遅延取得。M32b-1）。
    ml_models: OnceLock<Option<Arc<crate::ml_models::MlModelManager>>>,
    /// アプリ全体で ML 推論の実行枠（同時 1 本）を優先度付きで調停するキュー（M32a）。
    ml_arbiter: Arc<MlArbiter>,
    /// `staging/sam2-emb/` 埋め込みキャッシュのライフサイクル調停（H3：最後のエディタ終了かつ進行中 SAM 操作 0 のときだけ片付ける）。
    sam2_cache_gate: Mutex<Sam2CacheGate>,
    /// テストの割り込み（保存のストリームの途中の段。保存のジョブの割り込みと同じもの。M13 段 3 の検証後の修正）。
    #[cfg(test)]
    hook: Mutex<Option<crate::edit::save::Hook>>,
}

/// `staging/sam2-emb/` 埋め込みキャッシュの活性エディタ集合と進行中 SAM 推論数（H3）。
#[derive(Default)]
struct Sam2CacheGate {
    editors: BTreeSet<String>,
    in_flight_ops: usize,
    clear_pending: bool,
}

/// SAM 2.1 埋め込みキャッシュ利用中であることを示す RAII ガード（H3）。
/// 保持中は `Editor::shutdown()` からのキャッシュ全体削除を遅延させ、最後のエディタ終了かつ
/// 進行中 SAM 操作が 0 になった時点で安全に片付ける。
pub struct Sam2CacheUseGuard {
    services: Arc<EngineServices>,
    staging_dir: PathBuf,
}

impl Drop for Sam2CacheUseGuard {
    fn drop(&mut self) {
        let mut gate = self
            .services
            .sam2_cache_gate
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        gate.in_flight_ops = gate.in_flight_ops.saturating_sub(1);
        if gate.in_flight_ops == 0 && gate.editors.is_empty() && gate.clear_pending {
            gate.clear_pending = false;
            // M-R1: リーフロック `sam2_cache_gate` を保持したまま掃除し、
            //       新セッション登録・キャッシュ利用との TOCTOU 競合を塞ぐ。
            crate::ml_worker::sam2::clear_embedding_cache(&self.staging_dir);
        }
    }
}

/// 貸す入力のアンカーの使い方（保存の `AnchorUse` の、作ったものを除いた形）。
#[derive(Debug, Clone)]
pub enum LentAnchor {
    /// アンカーなし（再現できるデコーダで読んだ・作業用の PCM から読んだ）。
    None,
    /// あったアンカーから読んだ。
    Existing(Anchor),
    /// あったアンカーが使えず、元を記録のデコーダで読み直した（値は記録と同じ）。
    Fallback(Anchor),
}

/// エディタが保存に貸す入力（M13 段 3。docs/editing.md §14）：同じ元・同じ読み方なら、エディタの遅延の値と保存が読む値は同じ
/// なので、保存は元を読み直さずにこれを使う。`verified` が偽（遅延のアンカーで、まだ値を照合していない）なら、保存が照合の
/// 回を回す（違えば元を読み直す）。作業用の PCM の参照を持つ（貸している間は消えない）。
#[derive(Clone)]
pub struct LentInput {
    pub item_id: i64,
    /// 元の内容。
    pub source: [u8; 32],
    /// 読み方の設定のダイジェスト（`anchors::options_digest`）。
    pub options_digest: Digest,
    /// 元の形式。
    pub format: String,
    /// 遅延の値（チャンクはソースの参照）。
    pub value: Value,
    /// 元を読んだ記録（アンカーから読んだときはアンカーの元の読み取りの記録）。
    pub decoded: DecodeStamp,
    pub anchor: LentAnchor,
    /// 作業用の PCM（Platform・External などで読んだとき。保存がアンカーに昇格するときにコピーする）。
    pub work: Option<WorkHandle>,
    /// 値を記録と照合済みか。
    pub verified: bool,
}

impl EngineServices {
    /// ファクトリと一時ファイルの保存場所から作る（まだ何も作らない）。
    pub fn new(factory: Arc<dyn EngineFactory>, work_dir: PathBuf) -> Self {
        // 作業用の PCM は staging/engine の隣（staging/pcm）
        let pcm_dir = work_dir
            .parent()
            .map_or_else(|| work_dir.join(WORK_PCM_DIR), |p| p.join(WORK_PCM_DIR));
        Self {
            work_pcm: Arc::new(WorkPcmStore::new(pcm_dir, None)),
            factory,
            work_dir,
            runtime: OnceLock::new(),
            runtime_init: Mutex::new(()),
            codecs: Mutex::new(None),
            pcm: PcmCache::new(CACHE_TTL),
            editor: Mutex::new(None),
            reservation: Arc::new(Reservation::default()),
            lent: Mutex::new(BTreeMap::new()),
            closing: CancelFlag::default(),
            horizon: OnceLock::new(),
            ml_provider: OnceLock::new(),
            ml_models: OnceLock::new(),
            ml_arbiter: Arc::new(MlArbiter::new()),
            sam2_cache_gate: Mutex::new(Sam2CacheGate::default()),
            #[cfg(test)]
            hook: Mutex::new(None),
        }
    }

    /// 水平線検出器（環境が提供していなければ `None`）。
    pub fn horizon_detector(&self) -> Option<Arc<dyn HorizonDetector>> {
        self.horizon
            .get_or_init(|| self.factory.horizon_detector())
            .clone()
    }

    /// ML マスク生成プロバイダ（環境が提供していなければ `None`。M26 段 3）。
    pub fn ml_mask_provider(&self) -> Option<Arc<dyn crate::ml_worker::MlMaskProvider>> {
        self.ml_provider
            .get_or_init(|| self.factory.ml_mask_provider())
            .clone()
    }

    /// Core ML モデル管理主体（環境が提供していなければ `None`。M32b-1）。
    pub fn ml_models(&self) -> Option<Arc<crate::ml_models::MlModelManager>> {
        self.ml_models
            .get_or_init(|| self.factory.ml_model_manager())
            .clone()
    }

    /// アプリ全体の ML 推論優先度調停キュー（Editor = `Interactive`、Batch = `Bulk`。M32a）。
    pub fn ml_arbiter(&self) -> &Arc<MlArbiter> {
        &self.ml_arbiter
    }

    /// 開設中のエディタセッションを SAM 2.1 埋め込みキャッシュの活性集合へ登録する（H3）。
    pub fn register_editor_session(&self, session_id: &str) {
        let mut gate = self
            .sam2_cache_gate
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        gate.editors.insert(session_id.to_string());
        gate.clear_pending = false;
    }

    /// 終了するエディタセッションを SAM 2.1 埋め込みキャッシュの活性集合から外し、
    /// 最後のエディタ終了かつ進行中 SAM 操作 0 のときだけ `staging/sam2-emb/` を掃除する（H3・M-R1）。
    pub fn unregister_editor_session(&self, session_id: &str, staging_dir: &Path) {
        let mut gate = self
            .sam2_cache_gate
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if !gate.editors.remove(session_id) {
            return;
        }
        if gate.editors.is_empty() {
            if gate.in_flight_ops == 0 {
                gate.clear_pending = false;
                // M-R1: リーフロック `sam2_cache_gate` を保持したまま掃除し、
                //       新セッション登録・キャッシュ利用との TOCTOU 競合を塞ぐ。
                crate::ml_worker::sam2::clear_embedding_cache(staging_dir);
            } else {
                gate.clear_pending = true;
            }
        }
    }

    /// SAM 2.1 の埋め込みキャッシュ参照・生成・復号の実行期間を守る RAII ガードを取得する（H3）。
    pub fn acquire_sam2_cache_use(self: &Arc<Self>, staging_dir: PathBuf) -> Sam2CacheUseGuard {
        let mut gate = self
            .sam2_cache_gate
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        gate.in_flight_ops = gate.in_flight_ops.saturating_add(1);
        drop(gate);
        Sam2CacheUseGuard {
            services: Arc::clone(self),
            staging_dir,
        }
    }

    /// ライブラリを閉じる・切り替える：中止のフラグ（[`EngineServices::closing`]）を立てる。試聴の `/pcm` の作業用のファイル作り
    /// などが止まる（作りかけの `.part` は消える）。立てたら戻さない。`LibrarySession::close` が最初に呼ぶ。
    pub fn begin_close(&self) {
        self.closing.cancel();
    }

    /// ライブラリの開いている間だけ有効な中止のフラグ（[`EngineServices::begin_close`] で立つ）。ジョブでないその場の用意（試聴の
    /// `/pcm`）が監視に渡す。
    pub fn closing(&self) -> &dyn Monitor {
        &self.closing
    }

    /// テストの割り込みを入れる（保存のストリームの途中の段で呼ぶ）。
    #[cfg(test)]
    pub(crate) fn set_hook(&self, hook: Option<crate::edit::save::Hook>) {
        *self.hook.lock().unwrap_or_else(PoisonError::into_inner) = hook;
    }

    /// テストの割り込み（保存のストリームの途中の段 `stage`）。
    #[cfg(test)]
    pub(crate) fn at(&self, stage: crate::edit::save::Stage) {
        let hook = self
            .hook
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(hook) = hook {
            hook(stage);
        }
    }

    fn lent_slot(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, LentInput>> {
        self.lent.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// エディタ（セッション `editor`）が入力を保存に貸す（前に貸していたものは置き換える。段 4 で音声のエディタが開いたあとに
    /// 呼ぶ）。
    pub fn lend_input(&self, editor: &str, input: LentInput) {
        self.lent_slot().insert(editor.to_string(), input);
    }

    /// エディタ（セッション `editor`）が貸していた入力を引き上げる（閉じるとき。保存が借りているコピーはそのまま使える）。
    pub fn withdraw_input(&self, editor: &str) {
        let taken = self.lent_slot().remove(editor);
        drop(taken);
    }

    /// 保存が入力を借りる：アイテム `item_id`・元 `source`・読み方 `options` が同じ貸しものがあれば、そのコピー（作業用の PCM の
    /// 参照も増える）。
    pub fn borrow_input(
        &self,
        item_id: i64,
        source: &[u8; 32],
        options: &Digest,
    ) -> Option<LentInput> {
        self.lent_slot()
            .values()
            .find(|l| l.item_id == item_id && l.source == *source && l.options_digest == *options)
            .cloned()
    }

    /// エディタの予約枠の持ち主（エディタを作るときに渡す）。
    pub fn reservation(&self) -> Arc<Reservation> {
        self.reservation.clone()
    }

    fn editor_slot(&self) -> std::sync::MutexGuard<'_, Option<Arc<dyn ActiveEditor>>> {
        self.editor.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// 開いているエディタ（なければ None）。
    pub fn current_editor(&self) -> Option<Arc<dyn ActiveEditor>> {
        self.editor_slot().clone()
    }

    /// セッション `session` のエディタ（今のエディタのセッションでなければ None）。
    pub fn editor_for(&self, session: &str) -> Option<Arc<dyn ActiveEditor>> {
        self.editor_slot()
            .as_ref()
            .filter(|e| e.id() == session)
            .cloned()
    }

    /// エディタのストアのロックを持ったまま、開いている（開く途中を含む）アイテムを渡して `f` を呼ぶ（一括を投入するとき：開いている
    /// アイテムを読んでから行を入れ終えるまで、エディタを置かせない。エディタは置いたあとに、待っている保存・一括を再確認する。
    /// M14 段 4 の検証後の修正）。
    pub(crate) fn with_open_item<T>(&self, f: impl FnOnce(Option<i64>) -> T) -> T {
        let slot = self.editor_slot();
        let open = slot.as_ref().map(|e| e.item_id());
        f(open)
    }

    /// エディタを置く（前のエディタがあれば閉じる。同一インスタンスの再設置は no-op）。
    pub fn install_editor(&self, editor: Arc<dyn ActiveEditor>) {
        let old = {
            let mut slot = self.editor_slot();
            if slot.as_ref().is_some_and(|cur| Arc::ptr_eq(cur, &editor)) {
                return;
            }
            slot.replace(editor)
        };
        if let Some(old) = old {
            old.shutdown();
        }
    }

    /// エディタをストアから外す（`session` を渡せば、そのセッションのときだけ）。閉じるのは呼び出し側（`ActiveEditor::shutdown`）。
    pub fn take_editor(&self, session: Option<&str>) -> Option<Arc<dyn ActiveEditor>> {
        let mut slot = self.editor_slot();
        match session {
            Some(id) if slot.as_ref().is_some_and(|e| e.id() != id) => None,
            _ => slot.take(),
        }
    }

    /// アイテム `item_id` を開いている途中のエディタをストアから外す（開き終えたもの・別のアイテムなら None。開く途中の
    /// 中止 `editor::cancel_open`）。閉じるのは呼び出し側。
    pub fn take_opening(&self, item_id: i64) -> Option<Arc<dyn ActiveEditor>> {
        let mut slot = self.editor_slot();
        if slot
            .as_ref()
            .is_some_and(|e| e.item_id() == item_id && e.is_opening())
        {
            slot.take()
        } else {
            None
        }
    }

    /// 開いているエディタを閉じる（エディタを閉じる・ライブラリを閉じる・切り替える・終了のどれでも同じ：中止 → キャッシュ
    /// を空に → 確保を落とす → 予約枠を 0。docs/editing.md §12.10）。
    pub fn close_editor(&self) {
        if let Some(editor) = self.take_editor(None) {
            editor.shutdown();
        }
    }

    /// 試聴の PCM の読んだ結果のストア（このライブラリのもの）。
    pub fn pcm_cache(&self) -> &Arc<PcmCache> {
        &self.pcm
    }

    /// 作業用の PCM のストア（`staging/pcm`。M13 段 2）。
    pub fn work_pcm(&self) -> &Arc<WorkPcmStore> {
        &self.work_pcm
    }

    /// 作業用の PCM のストアの空きを測る関数（ライブラリを開くとき。kura-mac の `volume_capacity`）。
    pub fn set_free_space(&self, f: Option<Arc<FreeSpaceFn>>) {
        self.work_pcm.set_free_space(f);
    }

    /// ffmpeg の段の一時ファイルの保存場所（そのライブラリの `staging/engine`）。
    pub fn work_dir(&self) -> &Path {
        &self.work_dir
    }

    /// 実行コンテキスト（2 つのプールと予算）。最初に呼んだときに作る。編集のプールの中から呼ばない。
    pub fn runtime(&self) -> Result<&Arc<EngineRuntime>> {
        if let Some(runtime) = self.runtime.get() {
            return Ok(runtime);
        }
        let _init = self
            .runtime_init
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(runtime) = self.runtime.get() {
            return Ok(runtime);
        }
        let started = Instant::now();
        let runtime = Arc::new(EngineRuntime::new(&self.factory.runtime_config())?);
        tracing::info!(
            preview_threads = runtime.preview_threads(),
            bulk_threads = runtime.bulk_threads(),
            budget_bytes = runtime.budget().total(),
            ms = started.elapsed().as_secs_f64() * 1000.0,
            "エンジンの実行コンテキストを作りました"
        );
        Ok(self.runtime.get_or_init(|| runtime))
    }

    /// 一括加工のファイルの耐久の取り方（[`EngineFactory::durability`]）。
    pub fn durability(&self) -> Arc<dyn Durability> {
        self.factory.durability()
    }

    /// コーデックセット。最初に呼んだとき（とツールの場所を変えたあと）に作る。ffmpeg を探して問い合わせるので、ジョブか
    /// `spawn_blocking` のスレッドで呼ぶ。
    pub fn codecs(&self) -> Arc<CodecSet> {
        let mut slot = self.codecs.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(set) = slot.as_ref() {
            return set.clone();
        }
        let started = Instant::now();
        let set = Arc::new(self.factory.codecs(&self.work_dir));
        tracing::info!(
            work_dir = %self.work_dir.display(),
            ms = started.elapsed().as_secs_f64() * 1000.0,
            "エンジンのコーデックセットを作りました"
        );
        *slot = Some(set.clone());
        set
    }

    /// 外部ツールの場所が変わった：コーデックセットを捨て、次に使うときに作り直す（使っている途中の組はそのまま使える）。
    pub fn reload_codecs(&self) {
        let old = self
            .codecs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if old.is_some() {
            tracing::info!(
                "外部ツールの場所が変わったので、エンジンのコーデックセットを作り直します"
            );
        }
    }

    /// 実行コンテキストを作ってあるか（作らずに見る。診断とテスト用）。
    pub fn runtime_if_built(&self) -> Option<&Arc<EngineRuntime>> {
        self.runtime.get()
    }

    /// コーデックセットを作ってあるか（作らずに見る。診断とテスト用）。
    pub fn codecs_if_built(&self) -> Option<Arc<CodecSet>> {
        self.codecs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl Drop for EngineServices {
    /// 閉じるとき：試聴の PCM で保持していた音声と予算の確保をすぐ手放す（TTL の監視はストアへの強い参照を持って待つので、
    /// ストアが捨てられるのを待たずに空にする）。
    fn drop(&mut self) {
        self.begin_close();
        self.close_editor();
        self.pcm.clear();
    }
}

/// ML 推論キューの優先レーン（M32a。ADR-287）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MlPriority {
    /// エディタ（対話操作）。待機中の `Bulk` 要求を追い越す（実行中の推論は強制中断せず完了を待つ）。
    Interactive,
    /// 一括加工（バッチ実体化）。実行中および待機中の `Interactive` の後ろでキャンセル可能に待機する。
    Bulk,
}

#[derive(Default)]
struct MlQueueState {
    active: bool,
    next_ticket: u64,
    interactive: VecDeque<u64>,
    bulk: VecDeque<u64>,
}

/// アプリ全体で ML 推論実行枠（同時 1 本）を 2 レーン優先度付きで直列化する調停キュー（M32a）。
pub struct MlArbiter {
    state: Mutex<MlQueueState>,
    cv: Condvar,
}

impl Default for MlArbiter {
    fn default() -> Self {
        Self::new()
    }
}

impl MlArbiter {
    /// 新しい調停キューを作る。
    pub fn new() -> Self {
        Self {
            state: Mutex::new(MlQueueState::default()),
            cv: Condvar::new(),
        }
    }

    /// 優先度 `priority` の実行枠を取得する。待機中に `mon.canceled()` が真になった場合は
    /// 即座に待機列から離脱して [`crate::ml_worker::MlWorkerError::Canceled`] を返す。
    pub fn acquire(
        &self,
        priority: MlPriority,
        mon: &dyn Monitor,
    ) -> std::result::Result<MlSlotGuard<'_>, crate::ml_worker::MlWorkerError> {
        struct WaiterGuard<'a> {
            arbiter: &'a MlArbiter,
            priority: MlPriority,
            ticket: u64,
            armed: bool,
        }
        impl Drop for WaiterGuard<'_> {
            fn drop(&mut self) {
                if !self.armed {
                    return;
                }
                let mut st = self
                    .arbiter
                    .state
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                let q = match self.priority {
                    MlPriority::Interactive => &mut st.interactive,
                    MlPriority::Bulk => &mut st.bulk,
                };
                if let Some(pos) = q.iter().position(|&t| t == self.ticket) {
                    q.remove(pos);
                }
                self.arbiter.cv.notify_all();
            }
        }

        if mon.canceled() {
            return Err(crate::ml_worker::MlWorkerError::Canceled);
        }
        let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let ticket = st.next_ticket;
        st.next_ticket = st.next_ticket.wrapping_add(1);
        match priority {
            MlPriority::Interactive => st.interactive.push_back(ticket),
            MlPriority::Bulk => st.bulk.push_back(ticket),
        }
        let mut waiter = WaiterGuard {
            arbiter: self,
            priority,
            ticket,
            armed: true,
        };
        loop {
            let ready = !st.active
                && match priority {
                    MlPriority::Interactive => st.interactive.front() == Some(&ticket),
                    MlPriority::Bulk => {
                        st.interactive.is_empty() && st.bulk.front() == Some(&ticket)
                    }
                };
            if ready {
                match priority {
                    MlPriority::Interactive => {
                        st.interactive.pop_front();
                    }
                    MlPriority::Bulk => {
                        st.bulk.pop_front();
                    }
                }
                st.active = true;
                waiter.armed = false;
                return Ok(MlSlotGuard { arbiter: self });
            }
            let (next_st, _) = self
                .cv
                .wait_timeout(st, Duration::from_millis(25))
                .unwrap_or_else(|e| e.into_inner());
            // `mon.canceled()` の呼び出し・パニック時に mutex を保持しない（自己デッドロック防止）
            drop(next_st);
            if mon.canceled() {
                drop(waiter);
                return Err(crate::ml_worker::MlWorkerError::Canceled);
            }
            st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        }
    }
}

/// [`MlArbiter::acquire`] で取得した排他実行枠（ドロップ時に待機スレッドを起動する）。
pub struct MlSlotGuard<'a> {
    arbiter: &'a MlArbiter,
}

impl Drop for MlSlotGuard<'_> {
    fn drop(&mut self) {
        let mut st = self
            .arbiter
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        st.active = false;
        self.arbiter.cv.notify_all();
    }
}

/// テスト用のダミーのファクトリ（Linux でも回る：固定の段だけの組と、小さな実行コンテキスト）。
#[cfg(test)]
pub(crate) mod fake {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    /// 呼ばれた回数と、渡された一時ファイルの保存場所を保持する。コーデックセットは既定で固定の段だけ、[`FakeEngineFactory::with_codecs`]
    /// で作ったものはストアの組のコピー（テストが内容を入れ替え、`EngineServices::reload_codecs` で作り直させる）。
    #[derive(Default)]
    pub struct FakeEngineFactory {
        runtimes: AtomicUsize,
        work_dirs: Mutex<Vec<PathBuf>>,
        codecs: Option<Arc<Mutex<CodecSet>>>,
        /// 予算（None は 64 MiB）。
        budget: Option<u64>,
        /// テスト用 ML マスクプロバイダ（M26 段 3）。
        ml_provider: Option<Arc<dyn crate::ml_worker::MlMaskProvider>>,
    }

    impl FakeEngineFactory {
        /// コーデックセットを `codecs` のコピーにする（ダミーの Platform のデコーダを足した組など）。
        pub fn with_codecs(codecs: Arc<Mutex<CodecSet>>) -> Self {
            Self {
                codecs: Some(codecs),
                ..Self::default()
            }
        }

        /// 予算を `bytes` にする（既定は 64 MiB。長い ogg の保存など）。
        pub fn with_budget(mut self, bytes: u64) -> Self {
            self.budget = Some(bytes);
            self
        }

        /// テスト用 ML マスクプロバイダを注入する（M26 段 3）。
        pub fn with_ml_provider(
            mut self,
            provider: Arc<dyn crate::ml_worker::MlMaskProvider>,
        ) -> Self {
            self.ml_provider = Some(provider);
            self
        }

        /// 実行コンテキストの設定を作った回数。
        pub fn runtimes(&self) -> usize {
            self.runtimes.load(Ordering::SeqCst)
        }

        /// コーデックセットを作った回数。
        pub fn codec_builds(&self) -> usize {
            self.work_dirs().len()
        }

        /// コーデックセットを作るときに渡されたストア（順に）。
        pub fn work_dirs(&self) -> Vec<PathBuf> {
            self.work_dirs.lock().unwrap().clone()
        }
    }

    impl EngineFactory for FakeEngineFactory {
        fn runtime_config(&self) -> RuntimeConfig {
            self.runtimes.fetch_add(1, Ordering::SeqCst);
            RuntimeConfig {
                cores: Some(2),
                budget: Some(self.budget.unwrap_or(64 << 20)),
                ..RuntimeConfig::default()
            }
        }

        fn codecs(&self, work_dir: &Path) -> CodecSet {
            self.work_dirs.lock().unwrap().push(work_dir.to_path_buf());
            match &self.codecs {
                Some(set) => set.lock().unwrap().clone(),
                None => CodecSet::pinned(),
            }
        }

        fn ml_mask_provider(&self) -> Option<Arc<dyn crate::ml_worker::MlMaskProvider>> {
            self.ml_provider.clone()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::FakeEngineFactory;
    use super::*;

    fn services() -> (Arc<FakeEngineFactory>, EngineServices) {
        let factory = Arc::new(FakeEngineFactory::default());
        let services = EngineServices::new(factory.clone(), PathBuf::from("/lib/staging/engine"));
        (factory, services)
    }

    /// 作っただけでは何も作らない。最初に使うときに 1 回だけ作り、あとは同じものを返す。
    #[test]
    fn nothing_is_built_until_first_use() {
        let (factory, services) = services();
        assert_eq!((factory.runtimes(), factory.codec_builds()), (0, 0));
        assert!(services.runtime_if_built().is_none());
        assert!(services.codecs_if_built().is_none());

        let runtime = services.runtime().unwrap().clone();
        assert_eq!((factory.runtimes(), factory.codec_builds()), (1, 0));
        assert_eq!(runtime.bulk_threads() + runtime.preview_threads(), 2);
        assert_eq!(runtime.budget().total(), 64 << 20);
        let codecs = services.codecs();
        assert_eq!(factory.work_dirs(), [PathBuf::from("/lib/staging/engine")]);

        assert!(Arc::ptr_eq(services.runtime().unwrap(), &runtime));
        assert!(Arc::ptr_eq(&services.codecs(), &codecs));
        assert_eq!((factory.runtimes(), factory.codec_builds()), (1, 1));
    }

    /// ツールの場所を変えたら、コーデックセットだけを作り直す（実行コンテキストはそのまま。使っていた組もそのまま使える）。
    #[test]
    fn reloading_rebuilds_codecs_and_keeps_the_runtime() {
        let (factory, services) = services();
        services.reload_codecs();
        assert_eq!(factory.codec_builds(), 0, "作っていなければ何もしない");
        let runtime = services.runtime().unwrap().clone();
        let before = services.codecs();

        services.reload_codecs();
        assert!(services.codecs_if_built().is_none());
        let after = services.codecs();
        assert!(!Arc::ptr_eq(&before, &after));
        assert_eq!(factory.codec_builds(), 2);
        assert!(Arc::ptr_eq(services.runtime().unwrap(), &runtime));
        assert_eq!(factory.runtimes(), 1);
        assert!(!before.capabilities().is_empty(), "前の組も使える");
    }

    /// 同時に使い始めても、実行コンテキストとコーデックセットは 1 回だけ作る。
    #[test]
    fn concurrent_first_use_builds_once() {
        let (factory, services) = services();
        let barrier = std::sync::Barrier::new(8);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    barrier.wait();
                    let _ = services.codecs();
                    services.runtime().unwrap();
                });
            }
        });
        assert_eq!((factory.runtimes(), factory.codec_builds()), (1, 1));
    }

    /// M32a：優先調停キュー `MlArbiter` は `Interactive` を待機中の `Bulk` より先に通し、
    /// `Bulk` は `Busy` で即失敗せず待機し、中止フラグが立ったら速やかに `Canceled` を返す。
    #[test]
    fn ml_arbiter_prioritizes_interactive_and_cancels_waiting_bulk() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::{Duration, Instant};

        use kura_engine::NoMonitor;

        struct FlagMon<'a>(&'a AtomicBool);
        impl Monitor for FlagMon<'_> {
            fn canceled(&self) -> bool {
                self.0.load(Ordering::Acquire)
            }
        }

        let (_, services) = services();
        let arbiter = services.ml_arbiter();
        let order = Arc::new(Mutex::new(Vec::<&'static str>::new()));
        let bulk_waiting = Arc::new(AtomicBool::new(false));
        let interactive_waiting = Arc::new(AtomicBool::new(false));

        let holder = arbiter.acquire(MlPriority::Bulk, &NoMonitor).unwrap();

        let a1 = arbiter.clone();
        let o1 = order.clone();
        let bw = bulk_waiting.clone();
        let t_bulk = std::thread::spawn(move || {
            bw.store(true, Ordering::Release);
            let _g = a1.acquire(MlPriority::Bulk, &NoMonitor).unwrap();
            o1.lock().unwrap().push("bulk");
        });
        while !bulk_waiting.load(Ordering::Acquire) {
            std::thread::yield_now();
        }
        std::thread::sleep(Duration::from_millis(20));

        let a2 = arbiter.clone();
        let o2 = order.clone();
        let iw = interactive_waiting.clone();
        let t_inter = std::thread::spawn(move || {
            iw.store(true, Ordering::Release);
            let _g = a2.acquire(MlPriority::Interactive, &NoMonitor).unwrap();
            o2.lock().unwrap().push("interactive");
        });
        while !interactive_waiting.load(Ordering::Acquire) {
            std::thread::yield_now();
        }
        std::thread::sleep(Duration::from_millis(20));

        // もう 1 つの Bulk は待機中に中止フラグを立てると即座に Canceled で抜ける
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let a3 = arbiter.clone();
        let cf = cancel_flag.clone();
        let t_cancel =
            std::thread::spawn(move || a3.acquire(MlPriority::Bulk, &FlagMon(&cf)).map(|_| ()));
        std::thread::sleep(Duration::from_millis(20));
        let cancel_start = Instant::now();
        cancel_flag.store(true, Ordering::Release);
        let cancel_res = t_cancel.join().unwrap();
        assert!(matches!(
            cancel_res,
            Err(crate::ml_worker::MlWorkerError::Canceled)
        ));
        assert!(
            cancel_start.elapsed() < Duration::from_secs(2),
            "キャンセル応答が遅すぎる"
        );

        // 保持枠を解放すると Interactive が待機中 Bulk より先に実行される
        drop(holder);
        t_inter.join().unwrap();
        t_bulk.join().unwrap();
        assert_eq!(*order.lock().unwrap(), vec!["interactive", "bulk"]);
    }

    /// M32a tri-review #9 / L1：1 回目の `mon.canceled()` は通過させ、待機ループ内の 2 回目（`WaiterGuard` 生存中）で
    /// panic しても mutex を保持していないため自己デッドロックせず待機列も正常回収される。
    #[test]
    fn ml_arbiter_canceled_panic_does_not_deadlock() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        use kura_engine::NoMonitor;

        struct SecondCallPanicMon(AtomicUsize);
        impl Monitor for SecondCallPanicMon {
            fn canceled(&self) -> bool {
                let n = self.0.fetch_add(1, Ordering::SeqCst);
                if n >= 1 {
                    panic!("boom in wait loop canceled");
                }
                false
            }
        }

        let (_, services) = services();
        let arbiter = services.ml_arbiter();
        let holder = arbiter.acquire(MlPriority::Bulk, &NoMonitor).unwrap();

        let a = arbiter.clone();
        let panicked = std::thread::spawn(move || {
            let _ = a.acquire(MlPriority::Bulk, &SecondCallPanicMon(AtomicUsize::new(0)));
        })
        .join();
        assert!(panicked.is_err());

        drop(holder);
        let next = arbiter.acquire(MlPriority::Interactive, &NoMonitor);
        assert!(next.is_ok(), "panic 後に再取得できること");
        // WaiterGuard アンワインドで残骸が消えているため、直後の Bulk も即座に取得可能
        drop(next);
        assert!(arbiter.acquire(MlPriority::Bulk, &NoMonitor).is_ok());
    }

    /// M32b-3 M-R1 回帰：`unregister_editor_session` および `Sam2CacheUseGuard::drop` のキャッシュ掃除が
    /// `sam2_cache_gate` 保持下で直列化され、並行する新規セッション登録・使用が書き込んだエントリを
    /// TOCTOU で誤削除しないこと。
    #[test]
    fn sam2_cache_gate_serializes_clear_against_concurrent_new_session() {
        use std::sync::Barrier;

        let dir = tempfile::tempdir().unwrap();
        let (_, services) = services();
        let services = Arc::new(services);
        let staging = dir.path().to_path_buf();
        let cache_root = crate::ml_worker::sam2::embedding_cache_root(&staging);

        // 1. `unregister_editor_session`（即時掃除経路）と新規セッション登録・使用の並行競合
        for round in 0..40usize {
            let old_id = format!("old-unreg-{round}");
            let new_id = format!("new-unreg-{round}");
            std::fs::create_dir_all(&cache_root).unwrap();
            std::fs::write(cache_root.join("stale.marker"), b"old").unwrap();
            services.register_editor_session(&old_id);

            let barrier = Arc::new(Barrier::new(2));
            let s1 = Arc::clone(&services);
            let st1 = staging.clone();
            let b1 = Arc::clone(&barrier);
            let t1 = std::thread::spawn(move || {
                b1.wait();
                s1.unregister_editor_session(&old_id, &st1);
            });

            barrier.wait();
            services.register_editor_session(&new_id);
            let guard = services.acquire_sam2_cache_use(staging.clone());
            std::fs::create_dir_all(&cache_root).unwrap();
            let fresh_file = cache_root.join(format!("fresh-unreg-{round}.marker"));
            std::fs::write(&fresh_file, b"new").unwrap();

            t1.join().unwrap();
            assert!(
                fresh_file.exists(),
                "round {round}: 新セッション登録後に作成したキャッシュが旧セッション終了の TOCTOU で消えてはならない"
            );

            drop(guard);
            services.unregister_editor_session(&new_id, &staging);
            assert!(
                !cache_root.exists(),
                "round {round}: 最後のセッション終了でキャッシュが片付くこと"
            );
        }

        // 2. `Sam2CacheUseGuard::drop`（遅延掃除経路）と新規セッション登録・使用の並行競合
        for round in 0..40usize {
            let old_id = format!("old-guard-{round}");
            let new_id = format!("new-guard-{round}");
            std::fs::create_dir_all(&cache_root).unwrap();
            std::fs::write(cache_root.join("stale.marker"), b"old").unwrap();
            services.register_editor_session(&old_id);
            let old_guard = services.acquire_sam2_cache_use(staging.clone());
            // 先に旧セッション終了 → clear_pending = true で掃除を遅延
            services.unregister_editor_session(&old_id, &staging);
            assert!(cache_root.exists());

            let barrier = Arc::new(Barrier::new(2));
            let b1 = Arc::clone(&barrier);
            let t1 = std::thread::spawn(move || {
                b1.wait();
                drop(old_guard);
            });

            barrier.wait();
            services.register_editor_session(&new_id);
            let new_guard = services.acquire_sam2_cache_use(staging.clone());
            std::fs::create_dir_all(&cache_root).unwrap();
            let fresh_file = cache_root.join(format!("fresh-guard-{round}.marker"));
            std::fs::write(&fresh_file, b"new").unwrap();

            t1.join().unwrap();
            assert!(
                fresh_file.exists(),
                "round {round}: 新セッション登録後に作成したキャッシュが旧ガード解放の TOCTOU で消えてはならない"
            );

            drop(new_guard);
            services.unregister_editor_session(&new_id, &staging);
            assert!(
                !cache_root.exists(),
                "round {round}: 最後のセッション終了でキャッシュが片付くこと"
            );
        }
    }

    #[test]
    fn install_editor_ignores_identical_arc_and_shuts_down_replaced_editor() {
        use std::any::Any;
        use std::sync::atomic::{AtomicUsize, Ordering};

        #[derive(Debug)]
        struct DummyEditor {
            id: String,
            item_id: i64,
            shutdowns: AtomicUsize,
        }
        impl ActiveEditor for DummyEditor {
            fn id(&self) -> &str {
                &self.id
            }
            fn item_id(&self) -> i64 {
                self.item_id
            }
            fn is_opening(&self) -> bool {
                false
            }
            fn shutdown(&self) {
                self.shutdowns.fetch_add(1, Ordering::SeqCst);
            }
            fn into_any_arc(self: Arc<Self>) -> Arc<dyn Any + Send + Sync> {
                self
            }
        }

        let (_dir, services) = services();
        let e1 = Arc::new(DummyEditor {
            id: "s1".into(),
            item_id: 1,
            shutdowns: AtomicUsize::new(0),
        });
        let e2 = Arc::new(DummyEditor {
            id: "s2".into(),
            item_id: 2,
            shutdowns: AtomicUsize::new(0),
        });

        services.install_editor(e1.clone());
        // 同一 Arc の再設置は自身を shutdown せず no-op にする
        services.install_editor(e1.clone());
        assert_eq!(e1.shutdowns.load(Ordering::SeqCst), 0);
        assert_eq!(services.current_editor().unwrap().id(), "s1");

        // 別インスタンスへ差し替えたときだけ旧エディタを shutdown する
        services.install_editor(e2.clone());
        assert_eq!(e1.shutdowns.load(Ordering::SeqCst), 1);
        assert_eq!(e2.shutdowns.load(Ordering::SeqCst), 0);
        assert_eq!(services.current_editor().unwrap().id(), "s2");

        services.close_editor();
        assert_eq!(e2.shutdowns.load(Ordering::SeqCst), 1);
        assert!(services.current_editor().is_none());
    }
}
