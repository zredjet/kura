//! 知覚ハッシュ計算のバックグラウンドジョブ（`JobKind::Phash`。M30。ADR-285）。
//!
//! - **単一正規入力（`_s` サムネイルのみ）**：元画像やメモリ上のデコード済み RGBA を混ぜず、
//!   ディスク上の `thumbs/ab/<hash>_s.{png,jpg}` のみを `CodecSet::pinned()`（OS 非依存・決定的な整数経路）
//!   でデコードして `compute_perceptual_hash` へ渡す。
//! - **`thumb_gen` 世代指紋**：`rev{max_thumb_rev}:{ext}:{file_len}:{mtime_ns}` を保存する。
//!   `_s` サムネイルが再生成されたり（`thumb_rev` 増加またはファイルサイズ・更新時刻・拡張子変更）、
//!   `algo_ver` が上がった場合は自動的に再計算する。
//! - **欠落・失敗スキップ**：`_s` が未作成または破損で読めない blob はジョブを落とさずスキップする
//!   （次回のバックフィル実行時に再試行される）。
//! - **メモリ予算・協調制御**：エンジンの `MemoryBudget`（`Class::Bulk`）が利用できる場合は
//!   各 `_s` デコード前に確保し、有界バッチ（64 件）ごとに DB へ永続化して `yield` / `cancel` に応じる。

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use kura_engine::analysis::image::perceptual::{
    PERCEPTUAL_HASH_ALGO_VER, PerceptualHash, compute_perceptual_hash,
};
use kura_engine::budget::{Class, Lease};
use kura_engine::codec::CodecSet;
use kura_engine::doc::DecodeOptions;
use kura_engine::{Limits, Monitor, Shape, Value};
use rusqlite::{Connection, params};

use super::{hash_bits_to_i64, is_fresh_phash};
use crate::db::Db;
use crate::edit::EngineServices;
use crate::jobs::{Control, JobContext, JobEnd, JobHandler};
use crate::library::{Layout, ThumbFormat, ThumbSize, hex};
use crate::time::now_ms;
use crate::{CoreError, Result};

/// 1 バッチで走査・書き込みする blob 数。
pub const PHASH_BATCH: usize = 64;
/// `_s` サムネイル 1 ファイルの読み込み上限（16 MiB。通常の 512px サムネイルは 1 MiB 未満）。
const MAX_THUMB_BYTES: u64 = 16 * 1024 * 1024;
/// `_s` サムネイルの想定最大辺長（破損ヘッダによる過大確保を防ぐ）。
const MAX_THUMB_SIDE: u32 = 2048;

struct PhashMonitor<'a>(&'a JobContext);

impl Monitor for PhashMonitor<'_> {
    fn canceled(&self) -> bool {
        self.0.control() != Control::Continue
    }
}

/// 候補 blob 1 件（DB から読んだメタ情報）。
#[derive(Debug, Clone)]
struct Candidate {
    blob_id: i64,
    hash: [u8; 32],
    source_w: u32,
    source_h: u32,
    thumb_rev: i64,
    animated: bool,
    existing_algo_ver: Option<u32>,
    existing_thumb_gen: Option<String>,
}

/// `_s` サムネイルの場所と現在の `thumb_gen` 指紋。
#[derive(Debug, Clone)]
pub(crate) struct SmallThumb {
    pub path: std::path::PathBuf,
    pub format: ThumbFormat,
    pub thumb_gen: String,
}

/// ディスク上の正規 `_s` サムネイル（PNG 優先・なければ JPEG）と `thumb_gen` を取得する。
pub(crate) fn locate_small_thumb(
    layout: &Layout,
    hash_hex: &str,
    thumb_rev: i64,
) -> Option<SmallThumb> {
    for format in [ThumbFormat::Png, ThumbFormat::Jpeg] {
        let path = layout.thumb_path_as(hash_hex, ThumbSize::Small, format);
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let mtime_ns = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let thumb_gen = format!("rev{thumb_rev}:{}:{}:{mtime_ns}", format.ext(), meta.len());
        return Some(SmallThumb {
            path,
            format,
            thumb_gen,
        });
    }
    None
}

fn format_id(format: ThumbFormat) -> &'static str {
    match format {
        ThumbFormat::Png => "png",
        ThumbFormat::Jpeg => "jpeg",
    }
}

/// `_s` サムネイル 1 枚を 1 回だけ開き、サイズ検証・事前予算確保・デコードを経て知覚ハッシュを求める。
fn compute_for_thumb(
    thumb: &SmallThumb,
    candidate: &Candidate,
    codecs: &CodecSet,
    engine: Option<&EngineServices>,
    ctx: &JobContext,
) -> std::result::Result<Option<PerceptualHash>, CoreError> {
    let file = File::open(&thumb.path)?;
    let len = file.metadata()?.len();
    if len == 0 || len > MAX_THUMB_BYTES {
        return Err(CoreError::TooLarge(format!(
            "サムネイルの大きさが範囲外です（{len} バイト）"
        )));
    }
    let fmt = format_id(thumb.format);
    let limits = Limits::default();
    let mon = PhashMonitor(ctx);

    // 読込前にも圧縮バイト分の予算を確保（エンジン利用時）
    let read_lease: Option<Lease> = if let Some(services) = engine {
        let runtime = services.runtime()?;
        match runtime
            .budget()
            .acquire(len.max(1 << 20), Class::Bulk, &mon)
        {
            Ok(lease) => Some(lease),
            Err(kura_engine::EngineError::Canceled) => return Ok(None),
            Err(err) => return Err(CoreError::TooLarge(err.to_string())),
        }
    } else {
        None
    };

    let mut bytes = Vec::with_capacity(usize::try_from(len).unwrap_or(0));
    file.take(MAX_THUMB_BYTES + 1).read_to_end(&mut bytes)?;
    if (bytes.len() as u64) > MAX_THUMB_BYTES {
        return Err(CoreError::TooLarge(
            "サムネイルの大きさが上限を超えました".into(),
        ));
    }

    let mut cursor = std::io::Cursor::new(&bytes);
    let (shape, _) = codecs
        .shape(&mut cursor, fmt, &DecodeOptions::default(), &limits)
        .map_err(|e| CoreError::Unsupported(e.to_string()))?;
    let codec_work = codecs.decode_work_bytes(fmt, &shape);
    let (w, h) = match shape {
        Shape::Image { w, h, .. } | Shape::Frames { w, h, .. } => (
            u32::try_from(w.max()).unwrap_or(u32::MAX),
            u32::try_from(h.max()).unwrap_or(u32::MAX),
        ),
        Shape::Audio { .. } | Shape::Font { .. } | Shape::Lut { .. } => return Ok(None),
    };
    let est_bytes = shape
        .value_bytes()
        .saturating_add(codec_work)
        .saturating_add(bytes.len() as u64);
    if w == 0 || h == 0 || w > MAX_THUMB_SIDE || h > MAX_THUMB_SIDE {
        return Err(CoreError::TooLarge(format!(
            "サムネイル寸法が範囲外です（{w}×{h}）"
        )));
    }

    // 展開後の必要量で予算を確保し直す（デコード中の OOM を防ぐ）
    drop(read_lease);
    let _decode_lease: Option<Lease> = if let Some(services) = engine {
        let runtime = services.runtime()?;
        match runtime
            .budget()
            .acquire(est_bytes.max(1 << 20), Class::Bulk, &mon)
        {
            Ok(lease) => Some(lease),
            Err(kura_engine::EngineError::Canceled) => return Ok(None),
            Err(err) => return Err(CoreError::TooLarge(err.to_string())),
        }
    } else {
        None
    };

    if ctx.control() != Control::Continue {
        return Ok(None);
    }

    cursor
        .seek(SeekFrom::Start(0))
        .map_err(|e| CoreError::Invalid(e.to_string()))?;
    let (value, _) = codecs
        .decode(&mut cursor, fmt, &DecodeOptions::default(), &limits, &mon)
        .map_err(|e| CoreError::Invalid(e.to_string()))?;
    let raster = match &value {
        Value::Image(img) => &img.px,
        Value::Frames(fr) => {
            let Some(first) = fr.frames().first() else {
                return Ok(None);
            };
            &first.px
        }
        Value::Audio(_) | Value::Font(_) | Value::Lut(_) => return Ok(None),
    };

    let source_w = if candidate.source_w > 0 {
        candidate.source_w
    } else {
        raster.width()
    };
    let source_h = if candidate.source_h > 0 {
        candidate.source_h
    } else {
        raster.height()
    };

    let ph = compute_perceptual_hash(raster, source_w, source_h, candidate.animated)
        .map_err(|e| CoreError::Invalid(e.to_string()))?;
    Ok(Some(ph))
}

/// `idx_items_blob` 索引を順走査して `TEMP B-TREE FOR GROUP BY` を回避し、Rust 側で連続する `blob_id` を畳み込む。
pub(crate) const CANDIDATE_QUERY: &str = "SELECT i.blob_id, b.hash, i.width, i.height, i.thumb_rev,
            COALESCE(mf.frame_count, 1), bp.algo_ver, bp.thumb_gen
       FROM items i INDEXED BY idx_items_blob
       JOIN blobs b ON b.id = i.blob_id
       LEFT JOIN media_facts mf ON mf.blob_id = i.blob_id
       LEFT JOIN blob_phashes bp ON bp.blob_id = i.blob_id
      WHERE i.blob_id > ?1
        AND i.trashed_at IS NULL
        AND i.kind = 'image'
        AND i.thumb_state IN ('ready', 'stale')
      ORDER BY i.blob_id ASC
      LIMIT ?2";

pub(crate) const SINGLE_BLOB_CANDIDATE_QUERY: &str =
    "SELECT i.blob_id, b.hash, MAX(i.width), MAX(i.height), MAX(i.thumb_rev),
            COALESCE(MAX(mf.frame_count), 1), MAX(bp.algo_ver), MAX(bp.thumb_gen)
       FROM items i INDEXED BY idx_items_blob
       JOIN blobs b ON b.id = i.blob_id
       LEFT JOIN media_facts mf ON mf.blob_id = i.blob_id
       LEFT JOIN blob_phashes bp ON bp.blob_id = i.blob_id
      WHERE i.blob_id = ?1
        AND i.trashed_at IS NULL
        AND i.kind = 'image'
        AND i.thumb_state IN ('ready', 'stale')";

#[cfg(test)]
pub(crate) fn load_candidates_count(
    conn: &Connection,
    after_blob_id: i64,
    limit: usize,
) -> Result<usize> {
    Ok(load_candidates(conn, after_blob_id, limit)?.len())
}

fn row_to_candidate(r: &rusqlite::Row<'_>) -> rusqlite::Result<Candidate> {
    let hash_vec: Vec<u8> = r.get(1)?;
    let hash: [u8; 32] = hash_vec.try_into().map_err(|_| {
        rusqlite::Error::InvalidColumnType(1, "hash".into(), rusqlite::types::Type::Blob)
    })?;
    let w: Option<i64> = r.get(2)?;
    let h: Option<i64> = r.get(3)?;
    let algo_ver: Option<i64> = r.get(6)?;
    Ok(Candidate {
        blob_id: r.get(0)?,
        hash,
        source_w: u32::try_from(w.unwrap_or(0).max(0)).unwrap_or(0),
        source_h: u32::try_from(h.unwrap_or(0).max(0)).unwrap_or(0),
        thumb_rev: r.get(4)?,
        animated: r.get::<_, i64>(5)? > 1,
        existing_algo_ver: algo_ver.and_then(|v| u32::try_from(v).ok()),
        existing_thumb_gen: r.get(7)?,
    })
}

fn load_candidates(conn: &Connection, after_blob_id: i64, limit: usize) -> Result<Vec<Candidate>> {
    let mut stmt = conn.prepare_cached(CANDIDATE_QUERY)?;
    let rows = stmt.query_map(params![after_blob_id, limit as i64], row_to_candidate)?;
    let raw: Vec<Candidate> = rows.collect::<std::result::Result<Vec<_>, _>>()?;
    let hit_limit = raw.len() == limit;
    let mut grouped: Vec<Candidate> = Vec::with_capacity(raw.len());
    for row in raw {
        if let Some(last) = grouped.last_mut()
            && last.blob_id == row.blob_id
        {
            last.source_w = last.source_w.max(row.source_w);
            last.source_h = last.source_h.max(row.source_h);
            last.thumb_rev = last.thumb_rev.max(row.thumb_rev);
            last.animated |= row.animated;
            continue;
        }
        grouped.push(row);
    }
    // 同一 blob_id がページ上限いっぱいに続いた場合は単一集約クエリで全件を畳み込む（切捨てループ防止）
    if hit_limit && grouped.len() == 1 {
        let blob_id = grouped[0].blob_id;
        let mut agg = conn.prepare_cached(SINGLE_BLOB_CANDIDATE_QUERY)?;
        grouped[0] = agg.query_row([blob_id], row_to_candidate)?;
    } else if hit_limit && grouped.len() > 1 {
        // ページ境界で同一 blob_id が分断されないよう、満杯時は末尾グループを次バッチへ回す
        grouped.pop();
    }
    Ok(grouped)
}

fn count_eligible(db: &Db) -> Result<u64> {
    db.read(|conn| {
        let n: i64 = conn.query_row(
            "SELECT COUNT(DISTINCT blob_id)
               FROM items
              WHERE blob_id IS NOT NULL
                AND trashed_at IS NULL
                AND kind = 'image'
                AND thumb_state IN ('ready', 'stale')",
            [],
            |r| r.get(0),
        )?;
        Ok(u64::try_from(n.max(0)).unwrap_or(0))
    })
}

/// 書込直前に `blobs(id, hash)` の一致を条件化し、途中削除・ID 再利用された blob を安全にスキップする。
pub(crate) fn persist_batch(
    db: &Db,
    rows: Vec<(i64, [u8; 32], String, PerceptualHash)>,
    now: i64,
) -> Result<usize> {
    if rows.is_empty() {
        return Ok(0);
    }
    db.write(move |tx| {
        let mut stmt = tx.prepare_cached(
            "INSERT INTO blob_phashes
               (blob_id, algo_ver, thumb_gen, dhash64, phash64, alpha_hash64, luma_var, flags, computed_at)
             SELECT b.id, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10
               FROM blobs b
              WHERE b.id = ?1 AND b.hash = ?2
             ON CONFLICT(blob_id) DO UPDATE SET
               algo_ver = excluded.algo_ver,
               thumb_gen = excluded.thumb_gen,
               dhash64 = excluded.dhash64,
               phash64 = excluded.phash64,
               alpha_hash64 = excluded.alpha_hash64,
               luma_var = excluded.luma_var,
               flags = excluded.flags,
               computed_at = excluded.computed_at",
        )?;
        let mut written = 0usize;
        for (blob_id, expected_hash, thumb_gen, ph) in rows {
            let changed = stmt.execute(params![
                blob_id,
                &expected_hash[..],
                i64::from(PERCEPTUAL_HASH_ALGO_VER),
                thumb_gen,
                hash_bits_to_i64(ph.dhash64),
                hash_bits_to_i64(ph.phash64),
                hash_bits_to_i64(ph.alpha_hash64),
                f64::from(ph.luma_var),
                i64::from(ph.flags),
                now
            ])?;
            written += changed;
        }
        Ok(written)
    })
}

/// `JobKind::Phash` の実行器。
pub struct PhashHandler {
    engine: Option<Arc<EngineServices>>,
}

impl PhashHandler {
    pub fn new(engine: Option<Arc<EngineServices>>) -> Self {
        Self { engine }
    }
}

impl JobHandler for PhashHandler {
    fn run(&self, ctx: &JobContext) -> Result<JobEnd> {
        let db = ctx.library().db();
        let layout = ctx.library().layout();
        let codecs = CodecSet::pinned();

        let total = count_eligible(db)?;

        let mut cursor = 0i64;
        let mut processed = 0u64;
        let mut computed = 0u64;
        let mut reused = 0u64;
        let mut skipped = 0u64;

        loop {
            match ctx.control() {
                Control::Pause => return Ok(JobEnd::Paused),
                Control::Cancel => return Ok(JobEnd::Canceled { result_json: None }),
                Control::Continue => {}
            }
            if ctx.should_yield() {
                return Ok(JobEnd::Yield);
            }

            let batch = db.read(|conn| load_candidates(conn, cursor, PHASH_BATCH))?;
            if batch.is_empty() {
                break;
            }

            let mut to_write = Vec::new();
            let mut stopped: Option<JobEnd> = None;

            for candidate in &batch {
                cursor = candidate.blob_id;
                match ctx.control() {
                    Control::Pause => {
                        stopped = Some(JobEnd::Paused);
                        break;
                    }
                    Control::Cancel => {
                        stopped = Some(JobEnd::Canceled { result_json: None });
                        break;
                    }
                    Control::Continue => {}
                }

                let hash_hex = hex(&candidate.hash);
                let Some(thumb) = locate_small_thumb(layout, &hash_hex, candidate.thumb_rev) else {
                    // _s サムネイル未作成は失敗にせず次回バックフィルへ回す
                    skipped += 1;
                    processed += 1;
                    continue;
                };

                if is_fresh_phash(
                    candidate.existing_algo_ver.map(i64::from),
                    candidate.existing_thumb_gen.as_deref(),
                    candidate.thumb_rev,
                ) && candidate.existing_thumb_gen.as_deref() == Some(thumb.thumb_gen.as_str())
                {
                    reused += 1;
                    processed += 1;
                    continue;
                }

                match compute_for_thumb(&thumb, candidate, &codecs, self.engine.as_deref(), ctx) {
                    Ok(Some(ph)) => {
                        to_write.push((candidate.blob_id, candidate.hash, thumb.thumb_gen, ph));
                        computed += 1;
                        processed += 1;
                    }
                    Ok(None) => {
                        // 中止・一時停止要求または画像以外の値
                        match ctx.control() {
                            Control::Pause => {
                                stopped = Some(JobEnd::Paused);
                                break;
                            }
                            Control::Cancel => {
                                stopped = Some(JobEnd::Canceled { result_json: None });
                                break;
                            }
                            Control::Continue => {
                                skipped += 1;
                                processed += 1;
                            }
                        }
                    }
                    Err(err) => {
                        ctx.log(&format!(
                            "blob {} の知覚ハッシュ計算をスキップしました: {err}",
                            candidate.blob_id
                        ));
                        skipped += 1;
                        processed += 1;
                    }
                }
            }

            persist_batch(db, to_write, now_ms())?;

            if let Some(end) = stopped {
                return Ok(end);
            }

            let progress = if total == 0 {
                1.0
            } else {
                (processed as f64 / total as f64).clamp(0.0, 1.0)
            };
            ctx.progress(progress, &format!("{processed} / {total} 件"));
        }

        let result_json = serde_json::json!({
            "total": total,
            "computed": computed,
            "reused": reused,
            "skipped": skipped,
        })
        .to_string();
        Ok(JobEnd::Done {
            message: Some(format!(
                "解析完了（新規 {computed} 件・既存 {reused} 件・スキップ {skipped} 件）"
            )),
            result_json,
        })
    }
}
