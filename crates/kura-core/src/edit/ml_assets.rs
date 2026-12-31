//! 機械学習（ML）で生成した固定素材の由来台帳 `edit_ml_assets` および構造指紋子表 `edit_ml_asset_keys`（0019。
//! M26 段 2。docs/editing.md §26.3・docs/data-model.md §3/§4・ADR-272）。
//!
//! - 文書 JSON は `InputRole::Fixed { hash }` のみを参照し、OS 版・装置名・時刻は `edit_ml_assets` 側だけに保持する。
//! - 同一 `input_digest`（同一画素）であっても構造指紋 `input_key` が異なる複数レイヤー／別文書がキャッシュヒットした際、
//!   子表 `edit_ml_asset_keys` へ `INSERT OR IGNORE` で多対一追記することで互いを偽 `stale` 化させない。
//! - `Library::pin_blob`（Pin-before-commit）と単方向ロック階層 **`ingest_* → BlobPin ロック → Db::write()`** により、
//!   開中セッション・選択範囲が保持する ML 素材を並行 GC・`empty_trash` から安全に守る。
//! - どの永続表からも参照されず、かつピン保護もされていない行は [`sweep_unreferenced`] が 2 相 `'delete'` 手順で回収し、
//!   `missing == orphan == unreferenced == 0` かつ永続未参照 `edit_ml_assets` 行 `0` 件を維持する。

use std::collections::BTreeSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use rusqlite::{Connection, OptionalExtension, params};

use super::gc;
use crate::import::place::{Placed, Staged, place};
use crate::library::{BlobPin, Library, ledger};
use crate::time::now_ms;
use crate::{CoreError, Result};

/// ステージング一時ファイル名の一意連番。
static STAGE_SEQ: AtomicU64 = AtomicU64::new(1);

/// 台帳 `edit_ml_assets` に登録された ML 固定素材の要約。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MlAssetRecord {
    /// `edit_ml_assets.id`。
    pub id: i64,
    /// `blobs.id`。
    pub blob_id: i64,
    /// 固定素材 PNG の BLAKE3 32 バイトハッシュ（`InputRole::Fixed { hash }`）。
    pub hash: [u8; 32],
    /// 実ファイルの拡張子（既定 `"png"`。既存同内容ブロブがあればその拡張子）。
    pub ext: String,
    /// 実ファイルのバイト長。
    pub size_bytes: i64,
    /// 生成器識別子（例：`"vision.foreground/1"`、`"vision.person/1"`）。
    pub generator: String,
    /// 正規パラメータ JSON（全画面は `"{}"`、配置レイヤーは `{"canvas":[bw,bh],"offset":[ox,oy]}`）。
    pub params_json: String,
    /// 計算入力画像の正規 `Value::digest()`（32 バイト）。
    pub input_digest: [u8; 32],
    /// 計算時の OS 版（文書 JSON には一切含めない）。
    pub os_version: String,
    /// 計算装置名（同上）。
    pub compute_device: String,
    /// 登録時刻（UTC Unix ミリ秒）。
    pub created_at: i64,
}

/// 新規登録する ML 固定素材のメタデータ。
#[derive(Debug, Clone, Copy)]
pub struct NewMlAsset<'a> {
    /// 生成器識別子（例：`"vision.foreground/1"`）。
    pub generator: &'a str,
    /// 正規パラメータ JSON（例：`"{}"`）。
    pub params_json: &'a str,
    /// 計算入力画像の正規 `Value::digest()`（32 バイト）。
    pub input_digest: [u8; 32],
    /// 計算入力ポートの構造指紋＋配置の 32 バイト BLAKE3（`edit_ml_asset_keys` へ記録）。
    pub input_key: [u8; 32],
    /// 計算時の OS 版。
    pub os_version: &'a str,
    /// 計算装置名。
    pub compute_device: &'a str,
}

/// [`lookup_cached`] または [`register_png`] の戻り値。
#[derive(Debug)]
pub struct MlAssetHit {
    /// 解決された台帳レコード。
    pub record: MlAssetRecord,
    /// 開中セッション・選択範囲が保持すべき RAII 保護ピン（ドロップ時に自動解除）。
    pub pin: BlobPin,
    /// 既存キャッシュ行を再利用したか（`false` は新規登録）。
    pub cached: bool,
}

/// [`sweep_unreferenced`] による未参照 ML 固定素材の掃除結果。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MlSweepReport {
    /// 削除した `edit_ml_assets` 行数（子表 `edit_ml_asset_keys` は CASCADE 自動削除）。
    pub removed_rows: u64,
    /// 台帳 `blobs` から解放・削除した行数（他表と共有していたブロブは含まない）。
    pub released_blobs: u64,
    /// [`BlobPin`] で保護中のためスキップした永続未参照 `edit_ml_assets` 行数（0 でない間は `gc.ml_assets` を維持）。
    pub skipped_pinned: u64,
    /// 実ファイルの削除に失敗した件数（0 のときのみ `'delete'` 予告を消去）。
    pub failed_files: u64,
}

/// ステージング一時ファイルをスコープ終了時に確実に削除する RAII ガード。
struct StagingFileGuard {
    path: PathBuf,
}

impl Drop for StagingFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// 32 バイト BLOB を固定長配列へ変換する。
fn to_hash32(bytes: &[u8], label: &str) -> Result<[u8; 32]> {
    <[u8; 32]>::try_from(bytes)
        .map_err(|_| CoreError::Invalid(format!("{label} が 32 バイトではありません")))
}

/// `(input_digest, generator, params_json)` で `edit_ml_assets JOIN blobs` を一意索引検索する。
fn find_by_key(
    conn: &Connection,
    input_digest: &[u8; 32],
    generator: &str,
    params_json: &str,
) -> Result<Option<MlAssetRecord>> {
    let mut stmt = conn.prepare_cached(
        "SELECT a.id, a.blob_id, b.hash, b.ext, b.size_bytes,
                a.generator, a.params_json, a.input_digest,
                a.os_version, a.compute_device, a.created_at
           FROM edit_ml_assets a
           JOIN blobs b ON b.id = a.blob_id
          WHERE a.input_digest = ?1 AND a.generator = ?2 AND a.params_json = ?3",
    )?;
    let row = stmt
        .query_row(params![&input_digest[..], generator, params_json], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, Vec<u8>>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, Vec<u8>>(7)?,
                r.get::<_, String>(8)?,
                r.get::<_, String>(9)?,
                r.get::<_, i64>(10)?,
            ))
        })
        .optional()?;
    let Some((
        id,
        blob_id,
        hash,
        ext,
        size_bytes,
        generator,
        params_json,
        input_digest,
        os_version,
        compute_device,
        created_at,
    )) = row
    else {
        return Ok(None);
    };
    Ok(Some(MlAssetRecord {
        id,
        blob_id,
        hash: to_hash32(&hash, "blobs.hash")?,
        ext,
        size_bytes,
        generator,
        params_json,
        input_digest: to_hash32(&input_digest, "edit_ml_assets.input_digest")?,
        os_version,
        compute_device,
        created_at,
    }))
}

/// 既存のキャッシュ行を `(input_digest, generator, params_json)` で探し、見つかれば
/// RAII [`BlobPin`] を取得しつつ `edit_ml_asset_keys` へ `input_key` を追記して返す。
///
/// ロック順 `ingest_guard → BlobPin ロック → Db::write()` を厳守する。実ファイルが欠落している
/// 破損状態では `Ok(None)` を返して再計算経路へ回す。
pub fn lookup_cached(
    library: &Library,
    input_digest: &[u8; 32],
    generator: &str,
    params_json: &str,
    input_key: &[u8; 32],
) -> Result<Option<MlAssetHit>> {
    lookup_cached_verified(
        library,
        input_digest,
        generator,
        params_json,
        input_key,
        None,
    )
}

/// ML 固定素材 PNG に期待する画素形式（M32b-1）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MlAssetFormat {
    /// マスク素材（Vision・SAM 2.1・BiRefNet）。
    Gray8,
    /// 修復パッチ素材（LaMa、M32b-2）。
    Rgba8,
}

impl MlAssetFormat {
    /// 生成器識別子に対応する既定の固定素材フォーマット。
    pub fn for_generator(generator: &str) -> Self {
        match generator {
            "coreml.lama/1" => Self::Rgba8,
            _ => Self::Gray8,
        }
    }

    const fn pixel_format(self) -> kura_engine::value::PixelFormat {
        match self {
            Self::Gray8 => kura_engine::value::PixelFormat::Gray8,
            Self::Rgba8 => kura_engine::value::PixelFormat::Rgba8,
        }
    }
}

/// 登録時に 1 回だけ PNG バイト列を完全復号し、期待画素形式（`Gray8` / `Rgba8`）および
/// 指定時は期待寸法 `(w, h)` と整合することを検証する。
fn validate_png_bytes_for_registration(
    png_bytes: &[u8],
    expected_format: MlAssetFormat,
    expected_dims: Option<(u32, u32)>,
) -> Result<()> {
    let (value, _) = kura_engine::codec::CodecSet::pinned()
        .decode(
            &mut std::io::Cursor::new(png_bytes),
            "png",
            &kura_engine::doc::DecodeOptions::default(),
            &kura_engine::Limits::default(),
            &kura_engine::NoMonitor,
        )
        .map_err(|e| CoreError::Invalid(format!("不正な ML 固定素材 PNG は登録できません: {e}")))?;
    match value {
        kura_engine::Value::Image(img) => {
            if img.px.format() != expected_format.pixel_format() {
                return Err(CoreError::Invalid(format!(
                    "ML 固定素材 PNG の画素形式が一致しません（期待 {:?}、実測 {:?}）",
                    expected_format.pixel_format(),
                    img.px.format()
                )));
            }
            if let Some((ew, eh)) = expected_dims
                && (img.px.width() != ew || img.px.height() != eh)
            {
                return Err(CoreError::Invalid(format!(
                    "ML 固定素材 PNG の寸法が一致しません（期待 {ew}×{eh}、実測 {}×{}）",
                    img.px.width(),
                    img.px.height()
                )));
            }
            Ok(())
        }
        _ => Err(CoreError::Invalid(
            "ML 固定素材 PNG が画像として復号できません".into(),
        )),
    }
}

/// 実ファイルの存在・ストリーミング BLAKE3 ダイジェスト・ヘッダのみの PNG 形状検査（`shape_path`）で
/// 画素形式（`Gray8` / `Rgba8`）と（指定時は）寸法 `(w, h)` を検証する。
///
/// 64MP 級の全画素復号を `ingest_guard()` 内・`MemoryBudget` 外で繰り返さないよう、全復号は
/// [`register_png`] 登録時の 1 回のみとし、キャッシュヒット時はヘッダ形状検査＋BLAKE3 照合で軽量検証する。
pub(crate) fn validate_asset_file(
    path: &Path,
    expected_hash: &[u8; 32],
    expected_dims: Option<(u32, u32)>,
    expected_format: MlAssetFormat,
) -> std::result::Result<(), &'static str> {
    if !path.is_file() {
        return Err("file_missing");
    }
    let actual_hash = crate::import::place::hash_file(path).map_err(|_| "read_failed")?;
    if actual_hash != *expected_hash {
        return Err("hash_mismatch");
    }
    let shape_ok = kura_engine::codec::CodecSet::pinned()
        .shape_path(
            path,
            "png",
            &kura_engine::doc::DecodeOptions::default(),
            &kura_engine::Limits::default(),
        )
        .is_ok_and(|(shape, _)| match shape {
            kura_engine::Shape::Image {
                w: kura_engine::Dim::Exact(w),
                h: kura_engine::Dim::Exact(h),
                fmt,
            } => {
                fmt == expected_format.pixel_format()
                    && expected_dims.is_none_or(|(ew, eh)| w == u64::from(ew) && h == u64::from(eh))
            }
            _ => false,
        });
    if !shape_ok {
        return Err("shape_or_format_mismatch");
    }
    Ok(())
}

/// 破損・不一致の `edit_ml_assets` 行を排他 `ingest_exclusive()` 下で削除し、他表参照・ピン保護がなければ
/// 2 相 `PendingKind::Delete` → `ledger::release` → `ledger::remove_files` で孤児 `blobs` と実ファイルを回収する。
fn invalidate_corrupt_asset(
    library: &Library,
    asset_id: i64,
    hash: [u8; 32],
    ext: String,
    reason: &'static str,
) -> Result<()> {
    tracing::warn!(
        asset_id,
        reason,
        "破損・不一致の ML キャッシュ行を無効化します"
    );
    let _excl = library.ingest_exclusive();
    let pinned = library.pinned_blobs_snapshot();
    let db = library.db();
    let ext_for_announce = ext.clone();
    let pending_id = db.write(move |tx| {
        ledger::announce(
            tx,
            &hash,
            &ext_for_announce,
            ledger::PendingKind::Delete,
            None,
            now_ms(),
        )
    })?;
    let is_pinned = pinned.contains(&hash);
    let released = match db.write(move |tx| {
        tx.prepare_cached("DELETE FROM edit_ml_assets WHERE id = ?1")?
            .execute([asset_id])?;
        gc::mark_ml_assets(tx)?;
        let rel = if is_pinned {
            Vec::new()
        } else {
            ledger::release(tx, &[hash])?
        };
        if rel.is_empty() {
            ledger::clear_pending(tx, &[pending_id])?;
        }
        Ok(rel)
    }) {
        Ok(rel) => rel,
        Err(err) => {
            let _ = db.write(move |tx| ledger::clear_pending(tx, &[pending_id]).map(|_| ()));
            return Err(err);
        }
    };
    if !released.is_empty() && ledger::remove_files(library.layout(), &released) == 0 {
        let _ = db.write(move |tx| ledger::clear_pending(tx, &[pending_id]).map(|_| ()));
    }
    Ok(())
}

/// [`lookup_cached`] に加え、実ファイルの BLAKE3 ダイジェスト・期待画素形式（`Gray8` / `Rgba8`）・
/// （指定時は）寸法 `(w, h)` を常に検証する。
/// 欠落・破損・形式/寸法不一致を検知した場合は共有 `ingest_guard` を解放後に排他 `invalidate_corrupt_asset` で
/// 古いキャッシュ行と孤児ブロブ・破損ファイルを回収し、`Ok(None)` を返して再推論へフォールバックさせる（M32a・M32b-1）。
pub fn lookup_cached_verified(
    library: &Library,
    input_digest: &[u8; 32],
    generator: &str,
    params_json: &str,
    input_key: &[u8; 32],
    expected_dims: Option<(u32, u32)>,
) -> Result<Option<MlAssetHit>> {
    lookup_cached_verified_format(
        library,
        input_digest,
        generator,
        params_json,
        input_key,
        expected_dims,
        MlAssetFormat::for_generator(generator),
    )
}

/// 画素形式を明示指定して検証付きキャッシュ照合を行う（M32b-1）。
pub fn lookup_cached_verified_format(
    library: &Library,
    input_digest: &[u8; 32],
    generator: &str,
    params_json: &str,
    input_key: &[u8; 32],
    expected_dims: Option<(u32, u32)>,
    expected_format: MlAssetFormat,
) -> Result<Option<MlAssetHit>> {
    let ingest = library.ingest_guard();
    let Some(record) = library
        .db()
        .read(|c| find_by_key(c, input_digest, generator, params_json))?
    else {
        return Ok(None);
    };
    // Pin-before-validate: `ingest_guard` 保持中にピンを立ててから実ファイル整合性を検証する
    let pin = library.pin_blob(record.hash);
    let path = library.layout().content_path(&record.hash, &record.ext);
    if let Err(reason) = validate_asset_file(&path, &record.hash, expected_dims, expected_format) {
        drop(pin);
        drop(ingest);
        invalidate_corrupt_asset(library, record.id, record.hash, record.ext, reason)?;
        return Ok(None);
    }
    let asset_id = record.id;
    let key = *input_key;
    library.db().write(move |tx| {
        tx.prepare_cached(
            "INSERT OR IGNORE INTO edit_ml_asset_keys (asset_id, input_key) VALUES (?1, ?2)",
        )?
        .execute(params![asset_id, &key[..]])?;
        Ok(())
    })?;
    Ok(Some(MlAssetHit {
        record,
        pin,
        cached: true,
    }))
}

/// 構造指紋 `input_key`（`idx_edit_ml_asset_keys_key`）で既存キャッシュを引き、BLAKE3・`Gray8`・寸法を検証して返す（M32a）。
/// デコード前のゼロコスト・キャッシュヒット照合に使う。
pub fn lookup_cached_by_input_key(
    library: &Library,
    input_key: &[u8; 32],
    generator: &str,
    params_json: &str,
    expected_dims: Option<(u32, u32)>,
) -> Result<Option<MlAssetHit>> {
    let ingest = library.ingest_guard();
    let found = library.db().read(|c| {
        let mut stmt = c.prepare_cached(
            "SELECT a.id, a.blob_id, b.hash, b.ext, b.size_bytes,
                    a.generator, a.params_json, a.input_digest,
                    a.os_version, a.compute_device, a.created_at
               FROM edit_ml_asset_keys k
               JOIN edit_ml_assets a ON a.id = k.asset_id
               JOIN blobs b ON b.id = a.blob_id
              WHERE k.input_key = ?1 AND a.generator = ?2 AND a.params_json = ?3
              LIMIT 1",
        )?;
        let row = stmt
            .query_row(params![&input_key[..], generator, params_json], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, Vec<u8>>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, Vec<u8>>(7)?,
                    r.get::<_, String>(8)?,
                    r.get::<_, String>(9)?,
                    r.get::<_, i64>(10)?,
                ))
            })
            .optional()?;
        let Some((
            id,
            blob_id,
            hash,
            ext,
            size_bytes,
            generator,
            params_json,
            input_digest,
            os_version,
            compute_device,
            created_at,
        )) = row
        else {
            return Ok(None);
        };
        Ok(Some(MlAssetRecord {
            id,
            blob_id,
            hash: to_hash32(&hash, "blobs.hash")?,
            ext,
            size_bytes,
            generator,
            params_json,
            input_digest: to_hash32(&input_digest, "edit_ml_assets.input_digest")?,
            os_version,
            compute_device,
            created_at,
        }))
    })?;
    let Some(record) = found else {
        return Ok(None);
    };
    let pin = library.pin_blob(record.hash);
    let path = library.layout().content_path(&record.hash, &record.ext);
    if let Err(reason) = validate_asset_file(
        &path,
        &record.hash,
        expected_dims,
        MlAssetFormat::for_generator(&record.generator),
    ) {
        drop(pin);
        drop(ingest);
        invalidate_corrupt_asset(library, record.id, record.hash, record.ext, reason)?;
        return Ok(None);
    }
    Ok(Some(MlAssetHit {
        record,
        pin,
        cached: true,
    }))
}

/// 決定的に符号化された ML 固定素材 PNG バイト列を CAS `files/` と台帳 `blobs`・`edit_ml_assets`・
/// `edit_ml_asset_keys` へ登録し、RAII [`BlobPin`] とともに返す。
///
/// - `PendingKind::Place` 予告 → `place()` → `Db::write()` 先頭で先着重複再照合 → `ledger::register`・
///   `edit_ml_assets`・`edit_ml_asset_keys`・`gc::mark_ml_assets`・`clear_pending` を原子的に行う。
/// - `place()` 失敗時は既存 CAS `final_path` を決して削除しない（並走登録・既存ブロブ保護）。
/// - ロック順は常に **`ingest_guard → BlobPin ロック → Db::write()`**（Pin-before-commit）。
pub fn register_png(
    library: &Library,
    png_bytes: &[u8],
    meta: &NewMlAsset<'_>,
) -> Result<MlAssetHit> {
    register_png_with_dims(library, png_bytes, meta, None)
}

/// [`register_png`] に加えて期待寸法 `(w, h)` を登録前検証する（M32b-2 修復パッチ用）。
pub fn register_png_with_dims(
    library: &Library,
    png_bytes: &[u8],
    meta: &NewMlAsset<'_>,
    expected_dims: Option<(u32, u32)>,
) -> Result<MlAssetHit> {
    if png_bytes.is_empty() {
        return Err(CoreError::Invalid(
            "空の ML マスク PNG は登録できません".into(),
        ));
    }
    let expected_format = MlAssetFormat::for_generator(meta.generator);
    // 登録時に 1 回だけ完全 PNG 復号＋画素形式・寸法検証を行い、不正な素材を台帳へ入れない
    validate_png_bytes_for_registration(png_bytes, expected_format, expected_dims)?;

    let size_i64 = i64::try_from(png_bytes.len())
        .map_err(|_| CoreError::Invalid("ML マスク PNG の大きさが上限を超えています".into()))?;
    let hash = *blake3::hash(png_bytes).as_bytes();
    let size_u64 = png_bytes.len() as u64;

    // 1. staging に一時ファイルを書き出す（まだ ingest ロックは取らない）
    let staging_dir = library.layout().staging_dir();
    std::fs::create_dir_all(&staging_dir)?;
    let seq = STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
    let staged_path = staging_dir.join(format!("ml-reg-{}-{seq}.png", std::process::id()));
    let _stage_guard = StagingFileGuard {
        path: staged_path.clone(),
    };
    {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&staged_path)?;
        f.write_all(png_bytes)?;
        f.flush()?;
    }
    let staged = Staged {
        path: staged_path,
        hash,
        size: size_u64,
    };

    // 2. ingest_guard 取得 → Pin-before-commit（単方向ロック順: ingest_guard → BlobPin → Db::write）
    let db = library.db();
    let mut ingest = library.ingest_guard();
    let mut pin = library.pin_blob(hash);

    // 3. 既に同一キャッシュキーが登録済みなら検証：健全なら再利用、形式不一致／破損なら無効化してから登録へ進む
    if let Some(existing) =
        db.read(|c| find_by_key(c, &meta.input_digest, meta.generator, meta.params_json))?
    {
        let existing_path = library.layout().content_path(&existing.hash, &existing.ext);
        match validate_asset_file(
            &existing_path,
            &existing.hash,
            expected_dims,
            expected_format,
        ) {
            Ok(()) => {
                if existing.hash != hash {
                    pin = library.pin_blob(existing.hash);
                }
                let asset_id = existing.id;
                let key = meta.input_key;
                db.write(move |tx| {
                    tx.prepare_cached(
                        "INSERT OR IGNORE INTO edit_ml_asset_keys (asset_id, input_key) VALUES (?1, ?2)",
                    )?
                    .execute(params![asset_id, &key[..]])?;
                    Ok(())
                })?;
                return Ok(MlAssetHit {
                    record: existing,
                    pin,
                    cached: true,
                });
            }
            Err(reason) => {
                drop(pin);
                drop(ingest);
                invalidate_corrupt_asset(
                    library,
                    existing.id,
                    existing.hash,
                    existing.ext,
                    reason,
                )?;
                ingest = library.ingest_guard();
                pin = library.pin_blob(hash);
            }
        }
    }

    // 4. 既存同内容ブロブの拡張子を尊重（`items_blob_mismatch` 回避）し、配置前に 'place' を予告
    let kept_ext = db.read(|c| ledger::ext_of(c, &hash))?;
    let use_ext = kept_ext.unwrap_or_else(|| "png".to_string());
    let ext_for_announce = use_ext.clone();
    let pending_id = db.write(move |tx| {
        ledger::announce(
            tx,
            &hash,
            &ext_for_announce,
            ledger::PendingKind::Place,
            None,
            now_ms(),
        )
    })?;

    // 5. staging → files/ へ配置。既存 CAS ファイルが破損（BLAKE3 不一致）していれば正常 staged で原子的に自己修復する。
    let final_path = library.layout().content_path(&hash, &use_ext);
    let placed_res =
        if final_path.exists() && crate::import::place::hash_file(&final_path).ok() != Some(hash) {
            tracing::warn!(
                ?final_path,
                "破損した既存 ML CAS ファイルを再推論結果で原子的に置換します"
            );
            if let Some(parent) = final_path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::rename(&staged.path, &final_path)
                .map(|()| Placed::New)
                .map_err(Into::into)
        } else {
            place(&staged, &final_path)
        };
    let placed = match placed_res {
        Ok(p) => p,
        Err(err) => {
            let _ = db.write(move |tx| ledger::clear_pending(tx, &[pending_id]).map(|_| ()));
            return Err(err);
        }
    };

    // 6. 単一書き込みトランザクションで先着重複再照合 → blobs 登録 → edit_ml_assets・子表・gc.ml_assets・予告消去
    let generator = meta.generator.to_string();
    let params_json = meta.params_json.to_string();
    let input_digest = meta.input_digest;
    let input_key = meta.input_key;
    let os_version = meta.os_version.to_string();
    let compute_device = meta.compute_device.to_string();
    let ext_for_tx = use_ext.clone();

    let committed = db.write(move |tx| {
        let now = now_ms();
        // `ingest_guard()` は共有ロックのため、並走する同一入力登録の先着を書き込みトランザクション先頭で再照合する
        if let Some(existing) = find_by_key(tx, &input_digest, &generator, &params_json)? {
            tx.prepare_cached(
                "INSERT OR IGNORE INTO edit_ml_asset_keys (asset_id, input_key) VALUES (?1, ?2)",
            )?
            .execute(params![existing.id, &input_key[..]])?;
            // 自分が置いた `final_path` が (hash, ext_for_tx) で台帳未登録なら、共有 ingest 解放後の排他区間で後始末する
            let need_orphan_cleanup = placed == Placed::New
                && ledger::ext_of(tx, &hash)?.as_deref() != Some(ext_for_tx.as_str());
            if !need_orphan_cleanup {
                ledger::clear_pending(tx, &[pending_id])?;
            }
            return Ok((existing, true, need_orphan_cleanup));
        }

        let blob_id = ledger::register(tx, &hash, &ext_for_tx, size_u64, now)?;
        tx.prepare_cached(
            "INSERT INTO edit_ml_assets
               (blob_id, generator, params_json, input_digest, os_version, compute_device, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        )?
        .execute(params![
            blob_id,
            &generator,
            &params_json,
            &input_digest[..],
            &os_version,
            &compute_device,
            now
        ])?;
        let asset_id = tx.last_insert_rowid();
        tx.prepare_cached(
            "INSERT OR IGNORE INTO edit_ml_asset_keys (asset_id, input_key) VALUES (?1, ?2)",
        )?
        .execute(params![asset_id, &input_key[..]])?;
        gc::mark_ml_assets(tx)?;
        ledger::clear_pending(tx, &[pending_id])?;
        Ok((
            MlAssetRecord {
                id: asset_id,
                blob_id,
                hash,
                ext: ext_for_tx,
                size_bytes: size_i64,
                generator,
                params_json,
                input_digest,
                os_version,
                compute_device,
                created_at: now,
            },
            false,
            false,
        ))
    });

    match committed {
        Ok((record, cached, need_orphan_cleanup)) => {
            // Pin-before-release: 共有 ingest 解放前に必ず返却対象ハッシュのピンを確保する
            if record.hash != hash {
                pin = library.pin_blob(record.hash);
            }
            drop(ingest);
            if need_orphan_cleanup {
                // 全並走 ingest（place()〜db.write()）の完了後にのみ排他確認して孤立ファイルを削除する
                cleanup_unlisted_placed_file(library, &hash, &use_ext, &final_path, pending_id);
            }
            Ok(MlAssetHit {
                record,
                pin,
                cached,
            })
        }
        Err(err) => {
            drop(pin);
            drop(ingest);
            // 共有 ingest 解放後に排他確認し、拡張子まで一致する blobs 行がなければ削除して予告を片付ける
            cleanup_unlisted_placed_file(library, &hash, &use_ext, &final_path, pending_id);
            Err(err)
        }
    }
}

/// 共有 `ingest_guard()` を手放したあとで排他 `ingest_exclusive()` を取得し、すべての並走 ingest
/// （`place()`〜`db.write()`）の完了を待ってから、`blobs` に `(hash, use_ext)` が存在しないときだけ
/// `final_path` を削除し、安全に完了した場合にのみ `pending_id` を消去する。
///
/// ロック順：`BlobPin` は内部 Mutex を保持し続けないため、呼び出し側が `BlobPin` を所有したまま本関数を呼んでも
/// 単方向ロック順 `ingest_* → BlobPin ロック → Db::write()` に違反しない。
fn cleanup_unlisted_placed_file(
    library: &Library,
    hash: &[u8; 32],
    use_ext: &str,
    final_path: &Path,
    pending_id: i64,
) {
    let _excl = library.ingest_exclusive();
    let db = library.db();
    let matches_ledger = match db.read(|c| ledger::ext_of(c, hash)) {
        Ok(Some(ref kept)) if kept == use_ext => true,
        Ok(_) => false,
        // DB 読み取り失敗時は pending を残して次回 settle_pending へ委ねる
        Err(_) => return,
    };
    let can_clear = if matches_ledger {
        true
    } else {
        match std::fs::remove_file(final_path) {
            Ok(()) => true,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
            // 削除不能な I/O エラー時は pending を残して次回 settle_pending へ委ねる
            Err(_) => false,
        }
    };
    if can_clear {
        let _ = db.write(move |tx| ledger::clear_pending(tx, &[pending_id]).map(|_| ()));
    }
}

/// `blob_id` に紐づく ML 素材が現在の構造指紋 `input_key` と一致（新鮮）か O(1) で照合する。
///
/// 覆う索引 `idx_edit_ml_asset_keys_key(input_key, asset_id)` と主キー `edit_ml_assets(id)` のみで引く。
pub fn is_fresh(conn: &Connection, blob_id: i64, input_key: &[u8; 32]) -> Result<bool> {
    let mut stmt = conn.prepare_cached(
        "SELECT EXISTS (
            SELECT 1
              FROM edit_ml_asset_keys k
              JOIN edit_ml_assets a ON a.id = k.asset_id
             WHERE k.input_key = ?1 AND a.blob_id = ?2
         )",
    )?;
    Ok(stmt.query_row(params![&input_key[..], blob_id], |r| r.get(0))?)
}

/// `blob_id` が `edit_ml_assets` 由来のマスクであれば `(generator, stale)` を決定的に解決する。
///
/// 同一 `blob_id` に対して異なる `generator` 行が複数存在する場合の解決規則（docs/editing.md §26.3）：
/// 1. 新鮮一致行 `(a.blob_id = ?1 AND k.input_key = ?2)` があれば `stale = false`。複数一致時は
///    `remembered` 一致を優先し、なければ `created_at DESC, id DESC LIMIT 1`。
/// 2. 新鮮一致行がなく `edit_ml_assets` に行があれば `stale = true`。`remembered` がその `blob_id`
///    の生成器群に含まれていればそれを優先し、なければ `created_at DESC, id DESC LIMIT 1`。
/// 3. `edit_ml_assets` に 1 行もなければ `Ok(None)`（手描き・通常マスク等）。
pub fn resolve_generator(
    conn: &Connection,
    blob_id: i64,
    current_input_key: &[u8; 32],
    remembered: Option<&str>,
) -> Result<Option<(String, bool)>> {
    // 1. 新鮮一致行を確認（覆う索引 idx_edit_ml_asset_keys_key + 主キー）
    let mut fresh_stmt = conn.prepare_cached(
        "SELECT a.generator
           FROM edit_ml_asset_keys k
           JOIN edit_ml_assets a ON a.id = k.asset_id
          WHERE k.input_key = ?1 AND a.blob_id = ?2
          ORDER BY a.created_at DESC, a.id DESC",
    )?;
    let fresh_rows: Vec<String> = fresh_stmt
        .query_map(params![&current_input_key[..], blob_id], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    if let Some(first) = fresh_rows.first() {
        if let Some(mem) = remembered
            && fresh_rows.iter().any(|g| g == mem)
        {
            return Ok(Some((mem.to_string(), false)));
        }
        return Ok(Some((first.clone(), false)));
    }

    // 2. 新鮮一致なし → idx_edit_ml_assets_blob で由来行を確認
    let mut all_stmt = conn.prepare_cached(
        "SELECT generator
           FROM edit_ml_assets
          WHERE blob_id = ?1
          ORDER BY created_at DESC, id DESC",
    )?;
    let all_rows: Vec<String> = all_stmt
        .query_map([blob_id], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let Some(first) = all_rows.first() else {
        return Ok(None);
    };
    if let Some(mem) = remembered
        && all_rows.iter().any(|g| g == mem)
    {
        return Ok(Some((mem.to_string(), true)));
    }
    Ok(Some((first.clone(), true)))
}

/// ブロブの BLAKE3 ハッシュから `blob_id` を引き、[`resolve_generator`] で `(generator, stale)` を解決する。
pub fn resolve_generator_by_hash(
    conn: &Connection,
    hash: &[u8; 32],
    current_input_key: &[u8; 32],
    remembered: Option<&str>,
) -> Result<Option<(String, bool)>> {
    let mut stmt = conn.prepare_cached("SELECT id FROM blobs WHERE hash = ?1")?;
    let blob_id: Option<i64> = stmt.query_row([&hash[..]], |r| r.get(0)).optional()?;
    let Some(blob_id) = blob_id else {
        return Ok(None);
    };
    resolve_generator(conn, blob_id, current_input_key, remembered)
}

/// 指定ハッシュのブロブが `edit_ml_assets` に由来行を持つか（セッション開始時の `BlobPin` 取得判定用）。
pub fn has_asset_for_hash(conn: &Connection, hash: &[u8; 32]) -> Result<bool> {
    let mut stmt = conn.prepare_cached(
        "SELECT EXISTS(
            SELECT 1
              FROM blobs b
              JOIN edit_ml_assets a ON a.blob_id = b.id
             WHERE b.hash = ?1
         )",
    )?;
    Ok(stmt.query_row([&hash[..]], |r| r.get(0))?)
}

/// 指定ハッシュ＋生成器に紐づく `params_json` の一意照合結果（`coreml.sam2/1` 再生成用・M32b-3 H4）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UniqueParamsLookup {
    /// 該当行なし。
    Missing,
    /// 一意の `params_json` が見つかった。
    Unique(String),
    /// 同一 `(blob_hash, generator)` に異なる `params_json` が複数紐づき曖昧。
    Ambiguous,
}

/// 指定ハッシュ＋生成器に紐づく `params_json` を一意に返す（`coreml.sam2/1` のマスク再生成用・H4）。
/// 異なる `params_json` が複数存在する場合は最新 1 件を通知なしに返さず [`UniqueParamsLookup::Ambiguous`] を返す。
pub fn unique_params_json_by_hash(
    conn: &Connection,
    hash: &[u8; 32],
    generator: &str,
) -> Result<UniqueParamsLookup> {
    let mut stmt = conn.prepare_cached(
        "SELECT DISTINCT a.params_json
           FROM blobs b
           JOIN edit_ml_assets a ON a.blob_id = b.id
          WHERE b.hash = ?1 AND a.generator = ?2
          LIMIT 2",
    )?;
    let rows: Vec<String> = stmt
        .query_map(params![&hash[..], generator], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    match rows.len() {
        0 => Ok(UniqueParamsLookup::Missing),
        1 => Ok(UniqueParamsLookup::Unique(
            rows.into_iter().next().unwrap_or_default(),
        )),
        _ => Ok(UniqueParamsLookup::Ambiguous),
    }
}

/// 永続表（`items`・`item_versions`・`edit_anchors`・`item_version_inputs`・`edit_draft_blobs`・
/// `edit_job_blobs`）のいずれからも参照されていない `edit_ml_assets` 行を列挙する問い合わせ。
const UNREFERENCED_ASSETS_SQL: &str = "SELECT a.id, b.hash, b.ext
   FROM edit_ml_assets a
   JOIN blobs b ON b.id = a.blob_id
  WHERE NOT EXISTS (SELECT 1 FROM items i WHERE i.hash = b.hash)
    AND NOT EXISTS (SELECT 1 FROM item_versions v WHERE v.file_blob_id = a.blob_id)
    AND NOT EXISTS (SELECT 1 FROM edit_anchors an WHERE an.blob_id = a.blob_id)
    AND NOT EXISTS (SELECT 1 FROM item_version_inputs ni WHERE ni.blob_id = a.blob_id)
    AND NOT EXISTS (SELECT 1 FROM edit_draft_blobs d WHERE d.blob_id = a.blob_id)
    AND NOT EXISTS (SELECT 1 FROM edit_job_blobs j WHERE j.blob_id = a.blob_id)";

/// 永続表のいずれからも参照されていない `edit_ml_assets` 行の数（E91/E92/E94 の衛生検証用）。
pub fn unreferenced_asset_count(conn: &Connection) -> Result<u64> {
    let sql = format!("SELECT count(*) FROM ({UNREFERENCED_ASSETS_SQL})");
    let mut stmt = conn.prepare_cached(&sql)?;
    let n: i64 = stmt.query_row([], |r| r.get(0))?;
    Ok(u64::try_from(n).unwrap_or(0))
}

/// 同一トランザクション内（`empty_trash`・`drafts::discard_in` など、`ingest_exclusive()` 保持下）で、
/// `candidate_hashes` に対応する `edit_ml_assets` 行のうち、6 つの永続参照表（`items`・`item_versions`・
/// `edit_anchors`・`item_version_inputs`・`edit_draft_blobs`・`edit_job_blobs`）のどれからも参照されておらず、
/// かつ `pinned`（開中セッションの `BlobPin` スナップショット）にも含まれない行を **`ledger::release` より先に**
/// 削除する（docs/editing.md §26.3・M26 段 3）。
///
/// ピン保護中のため削除をスキップした未参照候補が 1 件でもあれば `gc.ml_assets` を立てて将来の GC 回収を保証する。
pub(crate) fn delete_unreferenced_in_tx(
    tx: &Connection,
    candidate_hashes: &[[u8; 32]],
    pinned: &BTreeSet<[u8; 32]>,
) -> Result<u64> {
    if candidate_hashes.is_empty() {
        return Ok(0);
    }
    let mut find_stmt = tx.prepare_cached(
        "SELECT a.id
           FROM blobs b
           JOIN edit_ml_assets a ON a.blob_id = b.id
          WHERE b.hash = ?1
            AND NOT EXISTS (SELECT 1 FROM items i WHERE i.hash = b.hash)
            AND NOT EXISTS (SELECT 1 FROM item_versions v WHERE v.file_blob_id = a.blob_id)
            AND NOT EXISTS (SELECT 1 FROM edit_anchors an WHERE an.blob_id = a.blob_id)
            AND NOT EXISTS (SELECT 1 FROM item_version_inputs ni WHERE ni.blob_id = a.blob_id)
            AND NOT EXISTS (SELECT 1 FROM edit_draft_blobs d WHERE d.blob_id = a.blob_id)
            AND NOT EXISTS (SELECT 1 FROM edit_job_blobs j WHERE j.blob_id = a.blob_id)",
    )?;
    let mut del_stmt = tx.prepare_cached("DELETE FROM edit_ml_assets WHERE id = ?1")?;
    let mut removed = 0u64;
    let mut skipped_pinned = false;
    let mut seen = BTreeSet::new();
    for hash in candidate_hashes {
        if !seen.insert(*hash) {
            continue;
        }
        let ids: Vec<i64> = find_stmt
            .query_map([&hash[..]], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        if ids.is_empty() {
            continue;
        }
        if pinned.contains(hash) {
            skipped_pinned = true;
            continue;
        }
        for id in ids {
            removed += del_stmt.execute([id])? as u64;
        }
    }
    if skipped_pinned {
        gc::mark_ml_assets(tx)?;
    }
    Ok(removed)
}

/// どの永続表からも参照されず、かつ [`Library`] に [`BlobPin`] されていない `edit_ml_assets` 行を
/// 2 相 `'delete'` 手順で掃除し、参照ゼロとなった `blobs` 行と実ファイルを解放する。
///
/// - ロック順 **`ingest_exclusive → BlobPin ロック（スナップショット）→ Db::write()`** を厳守する。
/// - `BlobPin` 保護中のためスキップした永続未参照行、または Tx1〜Tx2 間の非 `ingest` 書込（下書き破棄等）で
///   新たに未参照となった行が 1 件でも残る間は `settings['gc.ml_assets']` を消さずに維持し、
///   セッション閉鎖後や再起動 GC で確実に 0 件まで回収できるようにする。
pub fn sweep_unreferenced(library: &Library) -> Result<MlSweepReport> {
    sweep_unreferenced_inner(library, || {})
}

/// [`sweep_unreferenced`] の本体（テストから Tx1〜Tx2 間の非 `ingest` 割り込みを決定的に検証するフック付き）。
fn sweep_unreferenced_inner(library: &Library, after_tx1: impl FnOnce()) -> Result<MlSweepReport> {
    let _gate = library.ingest_exclusive();
    let pinned = library.pinned_blobs_snapshot();
    let db = library.db();

    // Tx1: 対象抽出と 'delete' 予告（スキップ数も同時に確定）
    let (to_delete_ids, unique_hashes, pending_ids, skipped_pinned) = db.write(move |tx| {
        let mut stmt = tx.prepare_cached(UNREFERENCED_ASSETS_SQL)?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, Vec<u8>>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        let mut delete_ids = Vec::new();
        let mut blobs_to_announce: Vec<([u8; 32], String)> = Vec::new();
        let mut seen_hashes = BTreeSet::new();
        let mut skipped = 0u64;
        for row in rows {
            let (id, hash_bytes, ext) = row?;
            let hash = to_hash32(&hash_bytes, "blobs.hash")?;
            if pinned.contains(&hash) {
                skipped += 1;
                continue;
            }
            delete_ids.push(id);
            if seen_hashes.insert(hash) {
                blobs_to_announce.push((hash, ext));
            }
        }
        if delete_ids.is_empty() {
            if skipped == 0 {
                gc::clear_ml_assets_mark(tx)?;
            }
            return Ok((Vec::new(), Vec::new(), Vec::new(), skipped));
        }
        let now = now_ms();
        let mut pending = Vec::with_capacity(blobs_to_announce.len());
        let mut hashes = Vec::with_capacity(blobs_to_announce.len());
        for (hash, ext) in blobs_to_announce {
            pending.push(ledger::announce(
                tx,
                &hash,
                &ext,
                ledger::PendingKind::Delete,
                None,
                now,
            )?);
            hashes.push(hash);
        }
        Ok((delete_ids, hashes, pending, skipped))
    })?;

    if to_delete_ids.is_empty() {
        return Ok(MlSweepReport {
            removed_rows: 0,
            released_blobs: 0,
            skipped_pinned,
            failed_files: 0,
        });
    }

    after_tx1();

    // Tx2: edit_ml_assets 削除（Tx1〜Tx2 間の非 ingest 参照追加も防ぐ 6 表 NOT EXISTS 再確認付き・
    // 子表 edit_ml_asset_keys は CASCADE 削除）→ ledger::release → 残存未参照 0 件確認の上で gc.ml_assets 更新
    let (removed_rows, released) = db.write(move |tx| {
        let mut del = tx.prepare_cached(
            "DELETE FROM edit_ml_assets
              WHERE id = ?1
                AND NOT EXISTS (
                    SELECT 1 FROM items i JOIN blobs b ON b.hash = i.hash
                     WHERE b.id = edit_ml_assets.blob_id
                )
                AND NOT EXISTS (SELECT 1 FROM item_versions v WHERE v.file_blob_id = edit_ml_assets.blob_id)
                AND NOT EXISTS (SELECT 1 FROM edit_anchors an WHERE an.blob_id = edit_ml_assets.blob_id)
                AND NOT EXISTS (SELECT 1 FROM item_version_inputs ni WHERE ni.blob_id = edit_ml_assets.blob_id)
                AND NOT EXISTS (SELECT 1 FROM edit_draft_blobs d WHERE d.blob_id = edit_ml_assets.blob_id)
                AND NOT EXISTS (SELECT 1 FROM edit_job_blobs j WHERE j.blob_id = edit_ml_assets.blob_id)",
        )?;
        let mut removed = 0u64;
        for id in to_delete_ids {
            removed += del.execute([id])? as u64;
        }
        let released = ledger::release(tx, &unique_hashes)?;
        if skipped_pinned == 0 && unreferenced_asset_count(tx)? == 0 {
            gc::clear_ml_assets_mark(tx)?;
        }
        Ok((removed, released))
    })?;

    // 実ファイル削除 → 全件成功時のみ予告消去
    let failed_files = ledger::remove_files(library.layout(), &released);
    if failed_files == 0 {
        db.write(move |tx| ledger::clear_pending(tx, &pending_ids).map(|_| ()))?;
    }

    Ok(MlSweepReport {
        removed_rows,
        released_blobs: released.len() as u64,
        skipped_pinned,
        failed_files,
    })
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Barrier};

    use super::*;
    use crate::db::query_plan;
    use crate::library::check_files;

    fn test_lib() -> (tempfile::TempDir, Arc<Library>) {
        let dir = tempfile::tempdir().unwrap();
        let lib = Arc::new(Library::create(&dir.path().join("L")).unwrap());
        (dir, lib)
    }

    fn meta(
        generator: &'static str,
        params_json: &'static str,
        input_digest: [u8; 32],
        input_key: [u8; 32],
    ) -> NewMlAsset<'static> {
        NewMlAsset {
            generator,
            params_json,
            input_digest,
            input_key,
            os_version: "macOS 26.2",
            compute_device: "Apple Vision",
        }
    }

    /// E91: 台帳登録・キャッシュヒット多 `input_key` 新鮮保持・異入力同一 PNG 非衝突・
    /// 同一 `blob_id` 異 `generator` 決定的タイブレーク・`BlobPin` 保護と 2 相掃除。
    #[test]
    fn register_cache_multi_keys_pin_and_sweep_e91() {
        let (_dir, lib) = test_lib();
        let px = kura_engine::value::Raster::from_rows(
            2,
            2,
            kura_engine::value::PixelFormat::Gray8,
            None,
            &[0, 255, 255, 0],
        )
        .unwrap();
        let val = kura_engine::Value::Image(Arc::new(kura_engine::value::Image {
            px,
            meta: kura_engine::value::ImageMeta::default(),
        }));
        let png_a = kura_engine::codec::CodecSet::pinned()
            .encode_bytes(&val, "png", &serde_json::json!({}), &kura_engine::NoMonitor)
            .unwrap()
            .0;
        let digest_1 = [0x11u8; 32];
        let digest_2 = [0x22u8; 32];
        let key_layer_a = [0xA1u8; 32];
        let key_layer_b = [0xB2u8; 32];
        let key_stale = [0xCCu8; 32];

        // 1. 新規登録（Pin-before-commit、gc.ml_assets フラグが立つ）
        let hit1 = register_png(
            &lib,
            &png_a,
            &meta("vision.foreground/1", "{}", digest_1, key_layer_a),
        )
        .unwrap();
        assert!(!hit1.cached);
        assert!(lib.is_blob_pinned(&hit1.record.hash));
        assert!(
            lib.layout()
                .content_path(&hit1.record.hash, &hit1.record.ext)
                .is_file()
        );
        assert!(lib.db().read(gc::ml_assets_marked).unwrap());
        assert_eq!(lib.db().read(ledger::unreferenced).unwrap(), 0);
        assert_eq!(check_files(lib.db(), lib.layout()).unwrap(), (0, 0));

        // 2. 同一 input_digest・別 input_key でキャッシュヒット：両方とも新鮮のまま（偽 stale なし）
        let hit2 = lookup_cached(&lib, &digest_1, "vision.foreground/1", "{}", &key_layer_b)
            .unwrap()
            .expect("キャッシュヒットするはず");
        assert!(hit2.cached);
        assert_eq!(hit2.record.id, hit1.record.id);
        assert_eq!(hit2.record.blob_id, hit1.record.blob_id);
        assert_eq!(lib.pinned_blob_count(&hit1.record.hash), 2);
        lib.db()
            .read(|c| {
                assert!(is_fresh(c, hit1.record.blob_id, &key_layer_a)?);
                assert!(is_fresh(c, hit1.record.blob_id, &key_layer_b)?);
                assert!(!is_fresh(c, hit1.record.blob_id, &key_stale)?);
                Ok(())
            })
            .unwrap();

        // 3. 異入力・異 generator から同一 PNG バイト列が生成されても blob_id 非一意で衝突せず、
        //    resolve_generator が新鮮一致 → 記憶 → (created_at DESC, id DESC) の順で決定的解決する
        let hit3 = register_png(
            &lib,
            &png_a,
            &meta("vision.person/1", "{}", digest_2, key_layer_b),
        )
        .unwrap();
        assert!(!hit3.cached);
        assert_eq!(hit3.record.blob_id, hit1.record.blob_id);
        assert_ne!(hit3.record.id, hit1.record.id);
        lib.db()
            .read(|c| {
                // key_layer_a は vision.foreground/1 のみ新鮮一致
                assert_eq!(
                    resolve_generator(c, hit1.record.blob_id, &key_layer_a, None)?,
                    Some(("vision.foreground/1".into(), false))
                );
                // key_layer_b は両方新鮮一致：記憶があれば記憶優先、なければ後着 id DESC
                assert_eq!(
                    resolve_generator(
                        c,
                        hit1.record.blob_id,
                        &key_layer_b,
                        Some("vision.foreground/1")
                    )?,
                    Some(("vision.foreground/1".into(), false))
                );
                assert_eq!(
                    resolve_generator(c, hit1.record.blob_id, &key_layer_b, None)?,
                    Some(("vision.person/1".into(), false))
                );
                // stale 時：記憶優先、なければ後着 id DESC
                assert_eq!(
                    resolve_generator(
                        c,
                        hit1.record.blob_id,
                        &key_stale,
                        Some("vision.foreground/1")
                    )?,
                    Some(("vision.foreground/1".into(), true))
                );
                assert_eq!(
                    resolve_generator(c, hit1.record.blob_id, &key_stale, None)?,
                    Some(("vision.person/1".into(), true))
                );
                Ok(())
            })
            .unwrap();

        // 4. ピン保持中の sweep_unreferenced：削除されず skipped_pinned == 2、gc.ml_assets も維持
        let r_pinned = sweep_unreferenced(&lib).unwrap();
        assert_eq!(
            r_pinned,
            MlSweepReport {
                removed_rows: 0,
                released_blobs: 0,
                skipped_pinned: 2,
                failed_files: 0,
            }
        );
        assert!(lib.db().read(gc::ml_assets_marked).unwrap());
        assert!(
            lib.layout()
                .content_path(&hit1.record.hash, &hit1.record.ext)
                .is_file()
        );

        // 5. 全ピン解放後の sweep_unreferenced：edit_ml_assets・子表・blobs・実ファイルすべて回収、
        //    gc.ml_assets 消去、missing == orphan == unreferenced == unreferenced_asset_count == 0
        let hash = hit1.record.hash;
        let ext = hit1.record.ext.clone();
        drop(hit1);
        drop(hit2);
        drop(hit3);
        assert!(!lib.is_blob_pinned(&hash));
        let r_swept = sweep_unreferenced(&lib).unwrap();
        assert_eq!(
            r_swept,
            MlSweepReport {
                removed_rows: 2,
                released_blobs: 1,
                skipped_pinned: 0,
                failed_files: 0,
            }
        );
        assert!(!lib.db().read(gc::ml_assets_marked).unwrap());
        assert!(!lib.layout().content_path(&hash, &ext).exists());
        assert_eq!(lib.db().read(ledger::unreferenced).unwrap(), 0);
        assert_eq!(lib.db().read(unreferenced_asset_count).unwrap(), 0);
        assert_eq!(check_files(lib.db(), lib.layout()).unwrap(), (0, 0));
        let keys_left: i64 = lib
            .db()
            .read(|c| Ok(c.query_row("SELECT count(*) FROM edit_ml_asset_keys", [], |r| r.get(0))?))
            .unwrap();
        assert_eq!(keys_left, 0, "ON DELETE CASCADE で子表も 0 件");
    }

    fn make_test_png(
        fmt: kura_engine::value::PixelFormat,
        w: u32,
        h: u32,
        bytes: &[u8],
    ) -> Vec<u8> {
        let px = kura_engine::value::Raster::from_rows(w, h, fmt, None, bytes).unwrap();
        let val = kura_engine::Value::Image(Arc::new(kura_engine::value::Image {
            px,
            meta: kura_engine::value::ImageMeta::default(),
        }));
        kura_engine::codec::CodecSet::pinned()
            .encode_bytes(&val, "png", &serde_json::json!({}), &kura_engine::NoMonitor)
            .unwrap()
            .0
    }

    /// E91: 2 スレッドから同一 `(input_digest, generator, params_json)` を同時登録しても
    /// UNIQUE 競合や CAS ファイル誤削除を起こさず、両方の `input_key` が新鮮保持される。
    #[test]
    fn concurrent_two_thread_registration_is_safe_and_preserves_both_keys() {
        let (_dir, lib) = test_lib();
        let png = Arc::new(make_test_png(
            kura_engine::value::PixelFormat::Gray8,
            2,
            2,
            &[10, 200, 200, 10],
        ));
        let digest = [0x42u8; 32];
        let key1 = [0x01u8; 32];
        let key2 = [0x02u8; 32];
        let barrier = Arc::new(Barrier::new(2));

        let run = |key: [u8; 32]| {
            let lib = Arc::clone(&lib);
            let png = Arc::clone(&png);
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                barrier.wait();
                register_png(&lib, &png, &meta("vision.foreground/1", "{}", digest, key))
            })
        };
        let t1 = run(key1);
        let t2 = run(key2);
        let h1 = t1.join().unwrap().unwrap();
        let h2 = t2.join().unwrap().unwrap();

        assert_eq!(h1.record.id, h2.record.id);
        assert_eq!(h1.record.blob_id, h2.record.blob_id);
        assert_eq!(h1.record.hash, h2.record.hash);
        assert!(h1.cached ^ h2.cached, "片方が新規・片方が先着再利用になる");
        assert!(
            lib.layout()
                .content_path(&h1.record.hash, &h1.record.ext)
                .is_file()
        );
        lib.db()
            .read(|c| {
                assert!(is_fresh(c, h1.record.blob_id, &key1)?);
                assert!(is_fresh(c, h1.record.blob_id, &key2)?);
                Ok(())
            })
            .unwrap();
        drop(h1);
        drop(h2);
        let rep = sweep_unreferenced(&lib).unwrap();
        assert_eq!(rep.removed_rows, 1);
        assert_eq!(rep.released_blobs, 1);
        assert_eq!(lib.db().read(ledger::unreferenced).unwrap(), 0);
        assert_eq!(check_files(lib.db(), lib.layout()).unwrap(), (0, 0));
    }

    /// E91: ホットパスの全 SQL が意図どおり索引検索（SCAN なし）であることを EXPLAIN QUERY PLAN で検証。
    #[test]
    fn hot_queries_use_indexes_without_table_scans() {
        let (_dir, lib) = test_lib();
        lib.db()
            .read(|c| {
                let p_lookup = query_plan(
                    c,
                    "SELECT a.id, a.blob_id, b.hash, b.ext, b.size_bytes
                       FROM edit_ml_assets a
                       JOIN blobs b ON b.id = a.blob_id
                      WHERE a.input_digest = x'01' AND a.generator = 'vision.foreground/1' AND a.params_json = '{}'",
                );
                assert!(
                    p_lookup.contains("sqlite_autoindex_edit_ml_assets_1"),
                    "{p_lookup}"
                );
                assert!(!p_lookup.contains("SCAN"), "{p_lookup}");

                let p_fresh = query_plan(
                    c,
                    "SELECT EXISTS (
                        SELECT 1
                          FROM edit_ml_asset_keys k
                          JOIN edit_ml_assets a ON a.id = k.asset_id
                         WHERE k.input_key = x'01' AND a.blob_id = 1
                     )",
                );
                assert!(
                    p_fresh.contains("idx_edit_ml_asset_keys_key"),
                    "{p_fresh}"
                );
                assert!(
                    !p_fresh.replace("SCAN CONSTANT ROW", "").contains("SCAN"),
                    "{p_fresh}"
                );

                let p_by_blob = query_plan(
                    c,
                    "SELECT generator FROM edit_ml_assets WHERE blob_id = 1 ORDER BY created_at DESC, id DESC",
                );
                assert!(p_by_blob.contains("idx_edit_ml_assets_blob"), "{p_by_blob}");
                assert!(!p_by_blob.contains("SCAN"), "{p_by_blob}");
                Ok(())
            })
            .unwrap();
    }

    /// E91 回帰（監査 Major 1）：複数スレッドが Barrier 同期で
    /// (a) 同一キャッシュキーに対し異ハッシュ PNG を競合登録しつつ、
    /// (b) 同時に別キャッシュキーがその異ハッシュ PNG を並走登録しても、
    /// `ingest_exclusive()` 待ち合わせにより `missing == orphan == unreferenced == 0` を厳守する。
    /// さらに異拡張子競合（`blobs` は `"webp"`、配置ファイルは `"png"`）の後始末でも孤児を残さない。
    #[test]
    fn concurrent_hash_and_extension_races_keep_zero_missing_and_zero_orphan() {
        use crate::library::{IntegrityDepth, check_integrity};

        let (_dir, lib) = test_lib();

        // 複数反復してスレッド起床順を揺らしても常に missing == orphan == unreferenced == 0
        for round in 0u8..8 {
            let png_a = Arc::new(make_test_png(
                kura_engine::value::PixelFormat::Gray8,
                2,
                2,
                &[round, 255, 255, round],
            ));
            let png_b = Arc::new(make_test_png(
                kura_engine::value::PixelFormat::Gray8,
                2,
                2,
                &[255 - round, 128, 128, 255 - round],
            ));
            let digest_shared = [0x90u8.wrapping_add(round); 32];
            let digest_other = [0xC0u8.wrapping_add(round); 32];
            let barrier = Arc::new(Barrier::new(3));

            let spawn_reg = |png: Arc<Vec<u8>>, digest: [u8; 32], key: [u8; 32]| {
                let lib = Arc::clone(&lib);
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    register_png(&lib, &png, &meta("vision.foreground/1", "{}", digest, key))
                })
            };

            // T1・T2 は同一キーで異ハッシュ (png_a vs png_b)、T3 は別キーで png_b を同時登録
            let t1 = spawn_reg(
                Arc::clone(&png_a),
                digest_shared,
                [round.wrapping_add(1); 32],
            );
            let t2 = spawn_reg(
                Arc::clone(&png_b),
                digest_shared,
                [round.wrapping_add(2); 32],
            );
            let t3 = spawn_reg(
                Arc::clone(&png_b),
                digest_other,
                [round.wrapping_add(3); 32],
            );

            let h1 = t1.join().unwrap().unwrap();
            let h2 = t2.join().unwrap().unwrap();
            let h3 = t3.join().unwrap().unwrap();

            assert_eq!(h1.record.id, h2.record.id);
            assert_eq!(h1.record.hash, h2.record.hash);
            assert_eq!(h3.record.hash, *blake3::hash(&png_b).as_bytes());
            assert!(lib.is_blob_pinned(&h1.record.hash));
            assert!(lib.is_blob_pinned(&h3.record.hash));

            let report =
                check_integrity(lib.db(), lib.layout(), 0, IntegrityDepth::Startup).unwrap();
            assert_eq!(
                (
                    report.missing_files,
                    report.orphan_files,
                    report.unreferenced_blobs
                ),
                (0, 0, 0),
                "round {round}: {report:?}"
            );
            let pending_left: i64 = lib
                .db()
                .read(|c| Ok(c.query_row("SELECT count(*) FROM ledger_pending", [], |r| r.get(0))?))
                .unwrap();
            assert_eq!(pending_left, 0, "round {round}: pending が残っています");

            drop(h1);
            drop(h2);
            drop(h3);
            let swept = sweep_unreferenced(&lib).unwrap();
            assert_eq!(swept.failed_files, 0);
            let after =
                check_integrity(lib.db(), lib.layout(), 0, IntegrityDepth::Startup).unwrap();
            assert_eq!(
                (
                    after.missing_files,
                    after.orphan_files,
                    after.unreferenced_blobs
                ),
                (0, 0, 0),
                "round {round} after sweep: {after:?}"
            );
        }

        // 異拡張子競合の後始末：`blobs` に (hash, "webp") が先着登録された状況で配置された `<hash>.png` は
        // `cleanup_unlisted_placed_file` が拡張子不一致を検知して確実に削除し、`<hash>.webp` は無傷で残す。
        let dup_bytes = b"\x89PNG\r\n\x1a\next-conflict-blob";
        let dup_hash = *blake3::hash(dup_bytes).as_bytes();
        let webp_path = lib.layout().content_path(&dup_hash, "webp");
        let png_path = lib.layout().content_path(&dup_hash, "png");
        std::fs::create_dir_all(webp_path.parent().unwrap()).unwrap();
        std::fs::write(&webp_path, dup_bytes).unwrap();
        std::fs::write(&png_path, dup_bytes).unwrap();
        let pending_id = lib
            .db()
            .write(move |tx| {
                let blob_id =
                    ledger::register(tx, &dup_hash, "webp", dup_bytes.len() as u64, now_ms())?;
                tx.execute(
                    "INSERT INTO edit_ml_assets
                       (blob_id, generator, params_json, input_digest, os_version, compute_device, created_at)
                     VALUES (?1, 'vision.foreground/1', '{}', ?2, 'os', 'dev', ?3)",
                    params![blob_id, &[0xE1u8; 32][..], now_ms()],
                )?;
                ledger::announce(
                    tx,
                    &dup_hash,
                    "png",
                    ledger::PendingKind::Place,
                    None,
                    now_ms(),
                )
            })
            .unwrap();
        cleanup_unlisted_placed_file(&lib, &dup_hash, "png", &png_path, pending_id);
        assert!(!png_path.exists(), "異拡張子孤児 .png が削除されるべき");
        assert!(webp_path.is_file(), "正規登録済み .webp は残るべき");
        let rep = check_integrity(lib.db(), lib.layout(), 0, IntegrityDepth::Startup).unwrap();
        assert_eq!(
            (rep.missing_files, rep.orphan_files, rep.unreferenced_blobs),
            (0, 0, 0)
        );
        let pending_left: i64 = lib
            .db()
            .read(|c| Ok(c.query_row("SELECT count(*) FROM ledger_pending", [], |r| r.get(0))?))
            .unwrap();
        assert_eq!(pending_left, 0);
        // 逆に拡張子まで一致する `(dup_hash, "webp")` に対して呼んでも実ファイルを絶対に消さないこと
        let keep_pending = lib
            .db()
            .write(move |tx| {
                ledger::announce(
                    tx,
                    &dup_hash,
                    "webp",
                    ledger::PendingKind::Place,
                    None,
                    now_ms(),
                )
            })
            .unwrap();
        cleanup_unlisted_placed_file(&lib, &dup_hash, "webp", &webp_path, keep_pending);
        assert!(webp_path.is_file(), "台帳一致ファイルは削除してはならない");
        let keep_pending_left: i64 = lib
            .db()
            .read(|c| Ok(c.query_row("SELECT count(*) FROM ledger_pending", [], |r| r.get(0))?))
            .unwrap();
        assert_eq!(keep_pending_left, 0);
    }

    /// E91 回帰（監査 Major 2）：`sweep_unreferenced` の Tx1〜Tx2 間に非 `ingest` 書込（下書き削除等）で
    /// 別の `edit_ml_assets` 行が新たに未参照化した場合、Tx2 は `unreferenced_asset_count(tx) > 0` を検知し
    /// `gc.ml_assets` フラグを早消しせず維持する。次回の掃除で全件 0 件化してからフラグを消す。
    #[test]
    fn sweep_keeps_gc_mark_when_another_asset_becomes_unreferenced_between_tx1_and_tx2() {
        use crate::library::{IntegrityDepth, check_integrity};

        let (_dir, lib) = test_lib();
        // 行 1（最初から未参照・未ピン）と行 2（Tx1 時点では edit_job_blobs が参照）を用意する
        let png1 = make_test_png(kura_engine::value::PixelFormat::Gray8, 2, 2, &[1, 2, 3, 4]);
        let png2 = make_test_png(kura_engine::value::PixelFormat::Gray8, 2, 2, &[5, 6, 7, 8]);
        let hit1 = register_png(
            &lib,
            &png1,
            &meta("vision.foreground/1", "{}", [0x71u8; 32], [0x81u8; 32]),
        )
        .unwrap();
        let hit2 = register_png(
            &lib,
            &png2,
            &meta("vision.foreground/1", "{}", [0x72u8; 32], [0x82u8; 32]),
        )
        .unwrap();
        let blob2 = hit2.record.blob_id;
        lib.db()
            .write(move |tx| {
                tx.execute(
                    "INSERT INTO edit_job_blobs (job_id, blob_id) VALUES (999, ?1)",
                    [blob2],
                )?;
                Ok(())
            })
            .unwrap();
        drop(hit1);
        drop(hit2);

        // Tx1 時点では行 1 のみが対象（skipped_pinned == 0）。Tx1〜Tx2 間で非 ingest 書込が行 2 の参照を外す
        let db = lib.db();
        let r1 = sweep_unreferenced_inner(&lib, || {
            db.write(|tx| {
                tx.execute("DELETE FROM edit_job_blobs WHERE job_id = 999", [])?;
                Ok(())
            })
            .unwrap();
        })
        .unwrap();
        assert_eq!(r1.removed_rows, 1);
        assert_eq!(r1.skipped_pinned, 0);
        assert_eq!(lib.db().read(unreferenced_asset_count).unwrap(), 1);
        assert!(
            lib.db().read(gc::ml_assets_marked).unwrap(),
            "Tx2 時点で未参照行 2 が残っているため gc.ml_assets を早消ししてはならない"
        );

        // 2 回目の掃除で行 2 も回収され、未参照 0 件になって初めて gc.ml_assets が消える
        let r2 = sweep_unreferenced(&lib).unwrap();
        assert_eq!(r2.removed_rows, 1);
        assert_eq!(lib.db().read(unreferenced_asset_count).unwrap(), 0);
        assert!(!lib.db().read(gc::ml_assets_marked).unwrap());
        let rep = check_integrity(lib.db(), lib.layout(), 0, IntegrityDepth::Startup).unwrap();
        assert_eq!(
            (rep.missing_files, rep.orphan_files, rep.unreferenced_blobs),
            (0, 0, 0)
        );
    }

    /// M32b-1：`register_png` が登録時に 1 回だけ完全復号＋形式検証を行い、不正・形式不一致バイトを拒否すること、
    /// 既存の形式不一致キャッシュ行を再利用せず無効化して置換すること、およびキャッシュヒット時の軽量 `shape_path`
    /// ＋BLAKE3 検証が改ざん・形式不一致・寸法不一致を検知して自己修復すること（Gemini M5 / Codex M6・M7 / Claude M8）。
    #[test]
    fn validate_asset_file_distinguishes_gray8_and_rgba8_and_heals_mismatches() {
        let (_dir, lib) = test_lib();
        let gray_png = make_test_png(
            kura_engine::value::PixelFormat::Gray8,
            4,
            3,
            &[255u8; 4 * 3],
        );
        let rgba_png = make_test_png(
            kura_engine::value::PixelFormat::Rgba8,
            4,
            3,
            &[200u8; 4 * 3 * 4],
        );

        // 1. 正常登録（Rgba8 for LaMa / Gray8 for Vision）
        let hit_rgba = register_png(
            &lib,
            &rgba_png,
            &meta("coreml.lama/1", "{}", [0x31; 32], [0x41; 32]),
        )
        .unwrap();
        let ok_rgba = lookup_cached_verified(
            &lib,
            &[0x31; 32],
            "coreml.lama/1",
            "{}",
            &[0x41; 32],
            Some((4, 3)),
        )
        .unwrap();
        assert!(ok_rgba.is_some());
        drop(ok_rgba);
        drop(hit_rgba);

        // 2. register_png は形式不一致・破損 PNG の新規登録を即座に拒否する
        assert!(
            register_png(
                &lib,
                &gray_png,
                &meta("coreml.lama/1", "{}", [0x32; 32], [0x42; 32]),
            )
            .is_err(),
            "Gray8 を coreml.lama/1（Rgba8 期待）へ登録できてはならない"
        );
        assert!(
            register_png(
                &lib,
                &rgba_png,
                &meta("vision.foreground/1", "{}", [0x33; 32], [0x43; 32]),
            )
            .is_err(),
            "Rgba8 を vision.foreground/1（Gray8 期待）へ登録できてはならない"
        );
        assert!(
            register_png(
                &lib,
                b"\x89PNG\r\n\x1a\nnot-a-valid-png-body",
                &meta("coreml.birefnet/1", "{}", [0x34; 32], [0x44; 32]),
            )
            .is_err(),
            "破損 PNG は登録時に拒否されるべき"
        );

        // 3. 既存 DB 行が形式不一致（Gray8 が coreml.lama/1 キーに入っている異常状態）でも、
        //    register_png が古い不正行を再利用せず無効化してから正規 Rgba8 を新規登録すること（Codex M6 / Claude L9）
        let gray_hash = *blake3::hash(&gray_png).as_bytes();
        let gray_path = lib.layout().content_path(&gray_hash, "png");
        std::fs::create_dir_all(gray_path.parent().unwrap()).unwrap();
        std::fs::write(&gray_path, &gray_png).unwrap();
        let gray_len = gray_png.len() as u64;
        let bad_digest = [0x55u8; 32];
        lib.db()
            .write(move |tx| {
                let blob_id = ledger::register(tx, &gray_hash, "png", gray_len, now_ms())?;
                tx.execute(
                    "INSERT INTO edit_ml_assets
                       (blob_id, generator, params_json, input_digest, os_version, compute_device, created_at)
                     VALUES (?1, 'coreml.lama/1', '{}', ?2, 'os', 'dev', ?3)",
                    params![blob_id, &bad_digest[..], now_ms()],
                )?;
                Ok(())
            })
            .unwrap();
        let replaced = register_png(
            &lib,
            &rgba_png,
            &meta("coreml.lama/1", "{}", bad_digest, [0x66; 32]),
        )
        .unwrap();
        assert!(!replaced.cached, "形式不一致の既存行を再利用してはならない");
        assert_eq!(replaced.record.hash, *blake3::hash(&rgba_png).as_bytes());
        drop(replaced);

        // 4. ディスク上ファイルが破損した場合、lookup_cached_verified が BLAKE3 照合で検知し自己修復する
        let hit_valid = register_png(
            &lib,
            &gray_png,
            &meta("vision.foreground/1", "{}", [0x77; 32], [0x88; 32]),
        )
        .unwrap();
        let valid_path = lib
            .layout()
            .content_path(&hit_valid.record.hash, &hit_valid.record.ext);
        drop(hit_valid);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&valid_path, std::fs::Permissions::from_mode(0o644));
        }
        std::fs::write(&valid_path, b"corrupted-on-disk").unwrap();
        let healed = lookup_cached_verified(
            &lib,
            &[0x77; 32],
            "vision.foreground/1",
            "{}",
            &[0x88; 32],
            Some((4, 3)),
        )
        .unwrap();
        assert!(healed.is_none(), "ディスク破損は BLAKE3 で無効化されるべき");
    }
}
