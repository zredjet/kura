//! `kura-editor-runtime` 向けの粗粒度ストレージ境界 `EditorStorage`（ADR-305）。
//!
//! エディタ実行層から生の `Library` / `Db` / `rusqlite::Connection` を完全に隠蔽しつつ、
//! 既存の単一 Tx 契約・2-Tx クラッシュ安全 CAS＋台帳プロトコル（`place_ephemeral_bytes` /
//! `release_ephemeral_blobs`）・単方向ロック順（`ingest_* -> BlobPin -> Db::write`）を
//! 1 段階も崩さずにカプセル化する。

use std::collections::BTreeMap;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use kura_engine::recipe::Facts;
use kura_engine::{Digest, Graph};
use rusqlite::OptionalExtension;

use crate::Result;
use crate::db::trace::SideEffectEvent;
use crate::edit::anchors::{self, Anchor};
use crate::edit::audio_source::{self, FactsStamp};
use crate::edit::batch;
use crate::edit::drafts::{self, Draft, OpenedDraft};
use crate::edit::error::EditorError;
use crate::edit::export_psd;
use crate::edit::ml_assets::{
    self, MlAssetFormat, MlAssetHit, MlSweepReport, NewMlAsset, UniqueParamsLookup,
};
use crate::edit::recipes::{self, StoredRecipe};
use crate::edit::runtime::EngineRuntime;
use crate::edit::save::{self, Base, SaveRequest};
use crate::edit::store;
use crate::edit::versions::{self, Head, OriginalFile, Version};
use crate::import::place::{Staged, place};
use crate::jobs::{JobId, JobManager};
use crate::library::{BlobPin, Layout, Library, hex, ledger};
use crate::time::now_ms;

/// エディタ実行層が `kura-core` の永続層・CAS・台帳・ピン表へアクセスするための不透明境界ハンドル。
#[derive(Clone)]
pub struct EditorStorage {
    library: Arc<Library>,
}

impl EditorStorage {
    pub(crate) fn from_library(library: Arc<Library>) -> Self {
        Self { library }
    }

    /// テスト検証用の順序付き副作用・ロック順序トレースを開始する。
    pub fn enable_side_effect_trace(&self) {
        self.library.enable_side_effect_trace();
    }

    /// テスト検証用の順序付き副作用・ロック順序トレースを停止して取り出す。
    pub fn take_side_effect_trace(&self) -> Vec<SideEffectEvent> {
        self.library.take_side_effect_trace()
    }

    // ===== パス・書き出し安全検査 =====

    pub fn staging_dir(&self) -> PathBuf {
        self.library.layout().staging_dir()
    }

    pub fn content_path(&self, hash: &[u8; 32], ext: &str) -> PathBuf {
        self.library.layout().content_path(hash, ext)
    }

    pub fn peaks_path(&self, hash_hex: &str) -> PathBuf {
        self.library.layout().peaks_path(hash_hex)
    }

    pub fn check_export_path(&self, path: &Path) -> std::result::Result<PathBuf, EditorError> {
        export_psd::check_export_path(&self.library, path)
    }

    // ===== バージョン・文書・保存読み取り =====

    pub fn version_head(&self, item_id: i64) -> Result<Option<Head>> {
        self.library.db().read(|c| versions::head(c, item_id))
    }

    pub fn version_original(&self, item_id: i64) -> Result<Option<OriginalFile>> {
        self.library.db().read(|c| versions::original(c, item_id))
    }

    pub fn version_get(&self, item_id: i64, version: i64) -> Result<Option<Version>> {
        self.library
            .db()
            .read(|c| versions::get(c, item_id, version))
    }

    pub fn version_list(&self, item_id: i64) -> Result<Vec<Version>> {
        self.library.db().read(|c| versions::list(c, item_id))
    }

    pub fn load_doc_bytes(&self, doc_id: i64) -> Result<Vec<u8>> {
        self.library.db().read(|c| store::load_doc_bytes(c, doc_id))
    }

    pub fn pending_save(&self, item_id: i64) -> Result<Option<JobId>> {
        self.library.db().read(|c| save::pending_save(c, item_id))
    }

    /// エディタを開く際のヘッド状態と進行中保存ジョブ有無を単一の読み取りスナップショットで取得する。
    pub fn open_head_and_pending_save(
        &self,
        item_id: i64,
    ) -> Result<(Option<Head>, Option<JobId>)> {
        self.library.db().read_snapshot(|tx| {
            let head = versions::head(tx, item_id)?;
            let pending = save::pending_save(tx, item_id)?;
            Ok((head, pending))
        })
    }

    // ===== 台帳・アンカー・アイテム属性・レシピ =====

    pub fn blob_of(&self, hash: &[u8; 32]) -> Result<Option<(i64, String, i64)>> {
        self.library.db().read(|c| ledger::blob_of(c, hash))
    }

    pub fn blob_exists(&self, hash: &[u8; 32]) -> Result<bool> {
        self.library
            .db()
            .read(|c| Ok(ledger::id_of(c, hash)?.is_some()))
    }

    pub fn find_anchor(
        &self,
        source_hash: &[u8; 32],
        options_digest: &[u8; 32],
    ) -> Result<Option<(Anchor, PathBuf)>> {
        let layout = self.library.layout();
        self.library.db().read(|c| {
            Ok(anchors::find(c, source_hash, options_digest)?.map(|a| {
                let path = layout.content_path(&a.hash, &a.ext);
                (a, path)
            }))
        })
    }

    pub fn item_title(&self, item_id: i64) -> Result<Option<String>> {
        self.library.db().read(|c| {
            let mut stmt = c.prepare_cached("SELECT title FROM items WHERE id = ?1")?;
            Ok(stmt.query_row([item_id], |r| r.get(0)).optional()?)
        })
    }

    /// ブロブが `edit_draft_blobs` 以外の永続・ジョブ参照元を 1 件も持たないか判定する。
    pub fn is_draft_only_blob(&self, blob_id: i64, hash: &[u8; 32]) -> Result<bool> {
        self.library.db().read(|conn| {
            let other_refs: i64 = conn.query_row(
                "SELECT
                    (SELECT EXISTS(SELECT 1 FROM items WHERE hash = ?1))
                  + (SELECT EXISTS(SELECT 1 FROM item_versions WHERE file_blob_id = ?2))
                  + (SELECT EXISTS(SELECT 1 FROM item_version_inputs WHERE blob_id = ?2))
                  + (SELECT EXISTS(SELECT 1 FROM edit_anchors WHERE blob_id = ?2))
                  + (SELECT EXISTS(SELECT 1 FROM edit_job_blobs WHERE blob_id = ?2))",
                rusqlite::params![hash.as_slice(), blob_id],
                |r| r.get(0),
            )?;
            Ok(other_refs == 0)
        })
    }

    pub fn is_pixel_art(&self, item_id: i64) -> Result<bool> {
        self.library
            .db()
            .read(|c| Ok(crate::asset::get(c, item_id)?.effective.pixel_art))
    }

    pub fn read_audio_facts_stamp(&self, hash: &[u8; 32]) -> Result<Option<FactsStamp>> {
        self.library
            .db()
            .read(|c| Ok(audio_source::read_facts_stamp(c, hash)?))
    }

    pub fn item_facts(&self, item_id: i64) -> Result<Facts> {
        self.library.db().read(|c| batch::facts_of(c, item_id))
    }

    pub fn get_recipe(&self, runtime: &EngineRuntime, recipe_id: i64) -> Result<StoredRecipe> {
        recipes::get(self.library.db(), runtime, recipe_id)
    }

    // ===== 下書き・保存ジョブ =====

    /// 下書きの存在と鮮度（`is_fresh`）を単一読み取りトランザクション（一貫スナップショット）で取得する。
    pub fn draft_status(&self, item_id: i64) -> Result<Option<(Draft, bool)>> {
        self.library.db().read_snapshot(|tx| {
            let Some(d) = drafts::get(tx, item_id)? else {
                return Ok(None);
            };
            let fresh = drafts::is_fresh(tx, &d)?;
            Ok(Some((d, fresh)))
        })
    }

    pub fn open_draft(&self, runtime: &EngineRuntime, item_id: i64) -> Result<Option<OpenedDraft>> {
        drafts::open(self.library.db(), runtime, item_id)
    }

    pub fn save_draft(
        &self,
        item_id: i64,
        graph: &Graph,
        base: Base,
        after_job: Option<i64>,
    ) -> Result<()> {
        drafts::save_in(&self.library, item_id, graph, base, after_job).map(|_| ())
    }

    pub fn discard_draft(&self, item_id: i64) -> Result<bool> {
        drafts::discard_in(&self.library, item_id)
    }

    pub fn start_save(&self, jobs: &JobManager, req: &SaveRequest) -> Result<JobId> {
        save::start_save(self.library.db(), jobs, req)
    }

    // ===== 2-Tx クラッシュ安全 一時固定ブロブ CAS＋台帳プロトコル =====

    /// 一時固定ブロブ（`"png"` / `"cube"`）のバイト列をクラッシュ安全な 2-Tx プロトコル
    /// （`ingest_exclusive` → `Tx1: announce(Place)` → staging 同期書込・原子 rename →
    /// `Tx2: register + clear_pending`）で CAS＋`blobs` 台帳へ登録する。
    /// 戻り値 `(hash, blob_id, created_new_blob)`。
    pub fn place_ephemeral_bytes(&self, ext: &str, bytes: &[u8]) -> Result<(Digest, i64, bool)> {
        let hash_arr = *blake3::hash(bytes).as_bytes();
        let hash = Digest(hash_arr);
        let size = bytes.len() as u64;
        let db = self.library.db();
        let layout = self.library.layout();
        let _gate = self.library.ingest_exclusive();

        // 既に同じ内容が台帳にあればそのまま再利用（実ファイル欠落時だけ補う）
        if let Some((blob_id, existing_ext, _)) = db.read(|c| ledger::blob_of(c, &hash_arr))? {
            let final_path = layout.content_path(&hash_arr, &existing_ext);
            if !final_path.exists() {
                stage_and_place(layout, &hash_arr, &existing_ext, bytes)?;
            }
            return Ok((hash, blob_id, false));
        }

        let ext_owned = ext.to_string();
        let trace1 = self.library.side_effect_recorder();
        let pending_id = db.write(move |tx| {
            let pid = ledger::announce(
                tx,
                &hash_arr,
                &ext_owned,
                ledger::PendingKind::Place,
                None,
                now_ms(),
            )?;
            trace1.record(SideEffectEvent::LedgerAnnouncePlace(hash_arr));
            Ok(pid)
        })?;

        let final_path = layout.content_path(&hash_arr, ext);
        if let Err(err) = stage_and_place(layout, &hash_arr, ext, bytes) {
            let can_clear = match std::fs::remove_file(&final_path) {
                Ok(()) => true,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
                // 削除不能な I/O エラー時は pending を残して次回 settle_pending へ委ねる
                Err(_) => false,
            };
            if can_clear {
                let trace_c = self.library.side_effect_recorder();
                let _ = db.write(move |tx| {
                    ledger::clear_pending(tx, &[pending_id])?;
                    trace_c.record(SideEffectEvent::LedgerClearPending);
                    Ok(())
                });
            }
            return Err(err);
        }
        self.library
            .record_side_effect(SideEffectEvent::CasFilePlaced(hash_arr));

        let ext_owned = ext.to_string();
        let trace2 = self.library.side_effect_recorder();
        let registered = db.write(move |tx| {
            let id = ledger::register(tx, &hash_arr, &ext_owned, size, now_ms())?;
            trace2.record(SideEffectEvent::LedgerRegister(hash_arr));
            ledger::clear_pending(tx, &[pending_id])?;
            trace2.record(SideEffectEvent::LedgerClearPending);
            Ok(id)
        });
        match registered {
            Ok(blob_id) => Ok((hash, blob_id, true)),
            Err(err) => {
                // `ml_assets::cleanup_unlisted_placed_file` と同一規則：
                // DB 読み取り失敗やファイル削除不能時は pending を残して次回 settle_pending へ委ねる
                let matches_ledger = match db.read(|c| ledger::ext_of(c, &hash_arr)) {
                    Ok(Some(ref kept)) if kept == ext => true,
                    Ok(_) => false,
                    Err(_) => return Err(err),
                };
                let can_clear = if matches_ledger {
                    true
                } else {
                    match std::fs::remove_file(&final_path) {
                        Ok(()) => true,
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
                        Err(_) => false,
                    }
                };
                if can_clear {
                    let trace_c = self.library.side_effect_recorder();
                    let _ = db.write(move |tx| {
                        ledger::clear_pending(tx, &[pending_id])?;
                        trace_c.record(SideEffectEvent::LedgerClearPending);
                        Ok(())
                    });
                }
                Err(err)
            }
        }
    }

    /// 指定した一時固定ブロブ群のうち、台帳のどの参照元（`REFERRERS`）からも参照されていない行だけを
    /// `ingest_exclusive` のゲートの中でクラッシュ安全に予告・解放・実ファイル削除する（`unreferenced == 0` 厳守）。
    pub fn release_ephemeral_blobs(&self, hashes: &[Digest]) {
        if hashes.is_empty() {
            return;
        }
        let raw_hashes: Vec<[u8; 32]> = hashes.iter().map(|d| d.0).collect();
        let db = self.library.db();
        let layout = self.library.layout();
        let _gate = self.library.ingest_exclusive();

        let trace1 = self.library.side_effect_recorder();
        let announced: Vec<([u8; 32], i64)> = match db.write({
            let raw_hashes = raw_hashes.clone();
            move |tx| {
                let now = now_ms();
                let mut out = Vec::new();
                for h in &raw_hashes {
                    if let Some((_, ext, _)) = ledger::blob_of(tx, h)? {
                        let pid =
                            ledger::announce(tx, h, &ext, ledger::PendingKind::Delete, None, now)?;
                        trace1.record(SideEffectEvent::LedgerAnnounceDelete(*h));
                        out.push((*h, pid));
                    }
                }
                Ok(out)
            }
        }) {
            Ok(v) => v,
            Err(err) => {
                tracing::warn!(%err, "一時固定ブロブの削除予告に失敗しました");
                return;
            }
        };
        if announced.is_empty() {
            return;
        }
        let targets: Vec<[u8; 32]> = announced.iter().map(|(h, _)| *h).collect();
        let pending_ids: Vec<i64> = announced.iter().map(|(_, p)| *p).collect();
        let pending_clone = pending_ids.clone();
        let trace2 = self.library.side_effect_recorder();
        let released = match db.write(move |tx| {
            let rel = ledger::release(tx, &targets)?;
            for b in &rel {
                trace2.record(SideEffectEvent::LedgerRelease(b.hash));
            }
            Ok(rel)
        }) {
            Ok(r) => r,
            Err(err) => {
                tracing::warn!(%err, "一時固定ブロブの台帳解放に失敗しました");
                let _ = db.write(move |tx| ledger::clear_pending(tx, &pending_clone).map(|_| ()));
                return;
            }
        };
        let failed = ledger::remove_files(layout, &released);
        if failed == 0 {
            for b in &released {
                self.library
                    .record_side_effect(SideEffectEvent::CasFileRemoved(b.hash));
            }
            let trace3 = self.library.side_effect_recorder();
            if let Err(err) = db.write(move |tx| {
                ledger::clear_pending(tx, &pending_ids)?;
                trace3.record(SideEffectEvent::LedgerClearPending);
                Ok(())
            }) {
                tracing::warn!(%err, "一時固定ブロブの削除予告を消せませんでした");
            }
        }
    }

    // ===== ML 固定素材・Pin-before-commit プロトコル =====

    /// 既存文書が参照している ML 固定素材を単方向ロック順（`ingest_guard -> BlobPin -> Db::read`）で
    /// 一括ピン保護して返す。DB 参照エラーは隠蔽せず呼び出し側へ伝播する。
    pub fn pin_existing_ml_blobs(
        &self,
        hashes: &[[u8; 32]],
    ) -> Result<BTreeMap<[u8; 32], BlobPin>> {
        let mut pins = BTreeMap::new();
        if hashes.is_empty() {
            return Ok(pins);
        }
        let _ingest = self.library.ingest_guard();
        let db = self.library.db();
        for &hash in hashes {
            if pins.contains_key(&hash) {
                continue;
            }
            if db.read(|c| ml_assets::has_asset_for_hash(c, &hash))? {
                pins.insert(hash, self.library.pin_blob(hash));
            }
        }
        Ok(pins)
    }

    pub fn lookup_ml_cached_verified(
        &self,
        input_digest: &[u8; 32],
        generator: &str,
        params_json: &str,
        input_key: &[u8; 32],
        expected_dims: Option<(u32, u32)>,
    ) -> Result<Option<MlAssetHit>> {
        ml_assets::lookup_cached_verified(
            &self.library,
            input_digest,
            generator,
            params_json,
            input_key,
            expected_dims,
        )
    }

    pub fn lookup_ml_cached_verified_format(
        &self,
        input_digest: &[u8; 32],
        generator: &str,
        params_json: &str,
        input_key: &[u8; 32],
        expected_dims: Option<(u32, u32)>,
        format: MlAssetFormat,
    ) -> Result<Option<MlAssetHit>> {
        ml_assets::lookup_cached_verified_format(
            &self.library,
            input_digest,
            generator,
            params_json,
            input_key,
            expected_dims,
            format,
        )
    }

    pub fn register_ml_png(&self, png_bytes: &[u8], meta: &NewMlAsset<'_>) -> Result<MlAssetHit> {
        ml_assets::register_png(&self.library, png_bytes, meta)
    }

    pub fn register_ml_png_with_dims(
        &self,
        png_bytes: &[u8],
        meta: &NewMlAsset<'_>,
        expected_dims: Option<(u32, u32)>,
    ) -> Result<MlAssetHit> {
        ml_assets::register_png_with_dims(&self.library, png_bytes, meta, expected_dims)
    }

    pub fn sweep_unreferenced_ml(&self) -> Result<MlSweepReport> {
        ml_assets::sweep_unreferenced(&self.library)
    }

    pub fn resolve_ml_generator_by_hash(
        &self,
        hash: &[u8; 32],
        input_key: &[u8; 32],
        preferred: Option<&str>,
    ) -> Result<Option<(String, bool)>> {
        self.library
            .db()
            .read(|c| ml_assets::resolve_generator_by_hash(c, hash, input_key, preferred))
    }

    pub fn unique_ml_params_by_hash(
        &self,
        hash: &[u8; 32],
        generator: &str,
    ) -> Result<UniqueParamsLookup> {
        self.library
            .db()
            .read(|c| ml_assets::unique_params_json_by_hash(c, hash, generator))
    }
}

fn stage_and_place(layout: &Layout, hash: &[u8; 32], ext: &str, bytes: &[u8]) -> Result<()> {
    std::fs::create_dir_all(layout.staging_dir())?;
    let part = layout.staging_dir().join(format!(
        "ephemeral-{}-{}.{ext}.part",
        hex(&hash[..8]),
        std::process::id()
    ));
    let write_res = (|| -> std::io::Result<()> {
        let mut f = File::create(&part)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&part);
        return Err(err.into());
    }
    let staged = Staged {
        path: part.clone(),
        hash: *hash,
        size: bytes.len() as u64,
    };
    let final_path = layout.content_path(hash, ext);
    if let Err(err) = place(&staged, &final_path) {
        let _ = std::fs::remove_file(&part);
        return Err(err);
    }
    Ok(())
}
