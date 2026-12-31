//! 知覚ハッシュによる類似画像検出・安全整理（M30。ADR-285）。
//!
//! - [`job`]：`JobKind::Phash` バックグラウンドジョブ（正規 `_s` サムネイルのみを入力）。
//! - [`mih`]：10 万件規模対応・再現率 100% の 4×16 ビット CSR MIH 索引（`Entry` = 32 B）。
//! - [`status`]・[`find_groups`]・[`dismiss`]・[`keep_best_trash_rest`]：IPC から呼ぶドメイン操作。

pub mod job;
pub mod mih;

use std::collections::{HashMap, HashSet};

use kura_engine::analysis::image::perceptual::PERCEPTUAL_HASH_ALGO_VER;
use rusqlite::{Connection, OptionalExtension, params};

use crate::asset::{Alpha, effective_pixel_art};
use crate::credits::item::ItemCredit;
use crate::db::Db;
use crate::error::{CoreError, Result};
use crate::jobs::{JobKind, JobState};
use crate::library::hex;
use crate::project::sync_status::linked_project_counts;
use mih::{BlobCluster, Entry, MAX_THRESHOLD, MihIndex, pair_key};

pub use job::{PHASH_BATCH, PhashHandler};

/// 既定の返却グループ上限。
pub const DEFAULT_GROUP_LIMIT: usize = 100;
/// 返却グループ上限の最大値。
pub const MAX_GROUP_LIMIT: usize = 500;
/// 1 グループにまとめる blob 数上限。
pub const MAX_CLUSTER_BLOBS: usize = 50;
/// 1 回の却下操作で受け付ける blob 数上限（ペア数最大 `50 * 49 / 2 = 1225`）。
pub const MAX_DISMISS_BLOBS: usize = 50;
/// 1 回の整理操作でゴミ箱へ移せる件数上限。
pub const MAX_TRASH_ITEMS: usize = 100;

/// 64 ビット符号なしハッシュを SQLite `INTEGER`（`i64`）へビット透過変換する。
#[inline]
pub(crate) fn hash_bits_to_i64(bits: u64) -> i64 {
    i64::from_ne_bytes(bits.to_ne_bytes())
}

/// SQLite `INTEGER`（`i64`）を 64 ビット符号なしハッシュへビット透過復元する。
#[inline]
pub(crate) fn i64_to_hash_bits(raw: i64) -> u64 {
    u64::from_ne_bytes(raw.to_ne_bytes())
}

/// バックフィル状況。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NearDupStatus {
    /// 対象となる非ゴミ箱画像 blob の総数（`thumb_state IN ('ready', 'stale')`）。
    pub total_eligible: u64,
    /// 最新 `algo_ver` かつ現行 `thumb_rev` で解析済みの blob 数。
    pub hashed_count: u64,
    /// `algo_ver` または `thumb_rev` が古くなり再計算が必要な blob 数。
    pub stale_count: u64,
    /// 未解析（または古い）blob 数。
    pub pending_count: u64,
    /// `JobKind::Phash` が `queued` または `running` の状態にあるか。
    pub job_running: bool,
}

/// アイテム単位のクレジット要約（競合選択 UI 用）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NearDupCredit {
    pub license_id: Option<i64>,
    pub license_name: Option<String>,
    pub author: Option<String>,
    pub work: Option<String>,
    pub url: Option<String>,
    pub credit: Option<String>,
}

impl NearDupCredit {
    fn from_row(
        credit: &ItemCredit,
        source_url: Option<&str>,
        license_name: Option<String>,
    ) -> Option<Self> {
        if credit.is_empty() {
            return None;
        }
        let effective_url = credit.url.clone().or_else(|| {
            source_url
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        });
        Some(Self {
            license_id: credit.license_id,
            license_name,
            author: credit.author.clone(),
            work: credit.work.clone(),
            url: effective_url,
            credit: credit.credit.clone(),
        })
    }
}

/// 類似グループ内の 1 アイテム。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NearDupItem {
    pub item_id: i64,
    pub blob_id: i64,
    pub hash: String,
    pub title: String,
    pub original_name: String,
    pub ext: String,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub size_bytes: i64,
    pub rating: i64,
    pub thumb_state: String,
    pub thumb_rev: i64,
    pub alpha: Option<Alpha>,
    pub pixel_art: bool,
    pub imported_at: i64,
    pub unit_id: Option<i64>,
    pub unit_ids: Vec<i64>,
    pub project_link_count: u32,
    pub credit: Option<NearDupCredit>,
}

/// 類似／完全一致グループ 1 件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NearDupGroup {
    pub group_key: String,
    pub items: Vec<NearDupItem>,
    pub blob_ids: Vec<i64>,
    pub total_blob_count: u32,
    pub truncated_blobs: bool,
    pub distance: u32,
    pub exact_duplicate: bool,
    pub suggested_best: i64,
    pub has_credit_conflict: bool,
}

/// 類似グループ一覧の応答。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NearDupGroupsResult {
    pub threshold: u32,
    pub include_low_var: bool,
    pub total_groups: u32,
    pub truncated: bool,
    pub groups: Vec<NearDupGroup>,
}

/// 「最良を残してゴミ箱へ」の結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NearDupCleanupResult {
    pub kept_item_id: i64,
    pub trashed_ids: Vec<i64>,
    pub merged_tags: u32,
    pub merged_folders: u32,
    pub project_linked_trashed_count: u32,
}

/// `thumb_gen` 文字列（`"rev{N}:..."`）が指定 `thumb_rev` と一致するか（高速 DB 判定）。
fn thumb_gen_matches_rev(thumb_gen: &str, expected_rev: i64) -> bool {
    let prefix = format!("rev{expected_rev}:");
    thumb_gen.starts_with(&prefix)
}

/// `status()`・`find_groups()`・`job.rs` で共有する知覚ハッシュ鮮度判定。
#[inline]
pub(crate) fn is_fresh_phash(
    algo_ver: Option<i64>,
    thumb_gen: Option<&str>,
    expected_thumb_rev: i64,
) -> bool {
    algo_ver == Some(i64::from(PERCEPTUAL_HASH_ALGO_VER))
        && thumb_gen.is_some_and(|tgen| thumb_gen_matches_rev(tgen, expected_thumb_rev))
}

/// 現在の類似解析バックフィル状況を返す（ディスク走査なし、SQL のみ）。
pub fn status(conn: &Connection) -> Result<NearDupStatus> {
    let mut stmt = conn.prepare_cached(
        "SELECT MAX(i.thumb_rev), bp.algo_ver, bp.thumb_gen
           FROM items i
           LEFT JOIN blob_phashes bp ON bp.blob_id = i.blob_id
          WHERE i.trashed_at IS NULL
            AND i.kind = 'image'
            AND i.blob_id IS NOT NULL
            AND i.thumb_state IN ('ready', 'stale')
          GROUP BY i.blob_id",
    )?;
    let mut total_eligible = 0u64;
    let mut hashed_count = 0u64;
    let mut stale_count = 0u64;

    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, Option<i64>>(1)?,
            r.get::<_, Option<String>>(2)?,
        ))
    })?;
    for row in rows {
        let (thumb_rev, algo_ver, thumb_gen) = row?;
        total_eligible += 1;
        match (algo_ver, thumb_gen) {
            (ver, Some(tgen)) if is_fresh_phash(ver, Some(&tgen), thumb_rev) => {
                hashed_count += 1;
            }
            (Some(_), Some(_)) => {
                stale_count += 1;
            }
            _ => {}
        }
    }

    let job_running: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM jobs WHERE kind = ?1 AND state IN (?2, ?3))",
        params![
            JobKind::Phash.as_str(),
            JobState::Queued.as_str(),
            JobState::Running.as_str()
        ],
        |r| r.get(0),
    )?;

    Ok(NearDupStatus {
        total_eligible,
        hashed_count,
        stale_count,
        pending_count: total_eligible.saturating_sub(hashed_count),
        job_running,
    })
}

/// 可逆形式（ロスレス）か。推奨「最良」判定で不可逆形式より優先する。
fn is_lossless_ext(ext: &str) -> bool {
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "png"
            | "apng"
            | "tiff"
            | "tif"
            | "bmp"
            | "psd"
            | "psb"
            | "aseprite"
            | "ase"
            | "svg"
            | "tga"
    )
}

/// グループ内の推奨「最良」アイテム ID を決定的に選ぶ。
///
/// 優先順：プロジェクト連携中 > 高解像度（幅×高さ）> 可逆形式 > 大ファイルサイズ > 高評価 > 小 `item_id`。
fn pick_suggested_best(items: &[NearDupItem]) -> i64 {
    items
        .iter()
        .max_by(|a, b| {
            let area_a = a
                .width
                .unwrap_or(0)
                .max(0)
                .saturating_mul(a.height.unwrap_or(0).max(0));
            let area_b = b
                .width
                .unwrap_or(0)
                .max(0)
                .saturating_mul(b.height.unwrap_or(0).max(0));
            (a.project_link_count > 0)
                .cmp(&(b.project_link_count > 0))
                .then(a.project_link_count.cmp(&b.project_link_count))
                .then(area_a.cmp(&area_b))
                .then(is_lossless_ext(&a.ext).cmp(&is_lossless_ext(&b.ext)))
                .then(a.size_bytes.cmp(&b.size_bytes))
                .then(a.rating.cmp(&b.rating))
                // 小さい item_id を優先（max_by のため反転）
                .then(b.item_id.cmp(&a.item_id))
        })
        .map(|i| i.item_id)
        .unwrap_or(0)
}

type CreditSig<'a> = (
    Option<i64>,
    &'a Option<String>,
    &'a Option<String>,
    &'a Option<String>,
    &'a Option<String>,
);

/// アイテムの `ItemCredit` 比較キー（`license_name` を含めずデータそのものを比較）。
fn credit_signature(credit: &Option<NearDupCredit>) -> Option<CreditSig<'_>> {
    credit
        .as_ref()
        .map(|c| (c.license_id, &c.author, &c.work, &c.url, &c.credit))
}

fn has_credit_conflict(items: &[NearDupItem]) -> bool {
    let mut first: Option<CreditSig<'_>> = None;
    for item in items {
        let Some(sig) = credit_signature(&item.credit) else {
            continue;
        };
        match first {
            None => first = Some(sig),
            Some(prev) if prev != sig => return true,
            Some(_) => {}
        }
    }
    false
}

/// 非ゴミ箱の画像アイテム基本行（`blob_id` でグルーピング用）。
struct RawItem {
    item_id: i64,
    blob_id: i64,
    hash: [u8; 32],
    title: String,
    original_name: String,
    ext: String,
    width: Option<i64>,
    height: Option<i64>,
    size_bytes: i64,
    rating: i64,
    thumb_state: String,
    thumb_rev: i64,
    alpha: Option<Alpha>,
    pixel_art: bool,
    imported_at: i64,
    unit_ids: Vec<i64>,
    credit: Option<NearDupCredit>,
}

fn load_items_for_blobs(conn: &Connection, blob_ids: &[i64]) -> Result<Vec<RawItem>> {
    if blob_ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    let mut stmt = conn.prepare_cached(
        "SELECT i.id, i.blob_id, b.hash, i.title, i.original_name, i.ext,
                i.width, i.height, i.size_bytes, i.rating, i.thumb_state, i.thumb_rev,
                mf.alpha, mf.pixel_art, s.pixel_art, i.imported_at, i.source_url,
                ic.license_id, l.name, ic.author, ic.work, ic.url, ic.credit
           FROM items i
           JOIN blobs b ON b.id = i.blob_id
           LEFT JOIN media_facts mf ON mf.blob_id = i.blob_id
           LEFT JOIN asset_settings s ON s.item_id = i.id
           LEFT JOIN item_credits ic ON ic.item_id = i.id
           LEFT JOIN licenses l ON l.id = ic.license_id
          WHERE i.trashed_at IS NULL
            AND i.kind = 'image'
            AND i.blob_id = ?1
          ORDER BY i.id ASC",
    )?;
    let mut unit_stmt = conn.prepare_cached(
        "SELECT ui.unit_id
           FROM unit_items ui
           JOIN units u ON u.id = ui.unit_id
          WHERE ui.item_id = ?1 AND u.kind = 'set'
          ORDER BY ui.unit_id ASC",
    )?;
    for &blob_id in blob_ids {
        let rows = stmt.query_map([blob_id], |r| {
            let hash_vec: Vec<u8> = r.get(2)?;
            let hash: [u8; 32] = hash_vec.try_into().map_err(|_| {
                rusqlite::Error::InvalidColumnType(2, "hash".into(), rusqlite::types::Type::Blob)
            })?;
            let alpha = r.get::<_, Option<i64>>(12)?.and_then(Alpha::from_code);
            let auto_pixel = r.get::<_, Option<i64>>(13)?.map(|v| v != 0);
            let setting_pixel = r.get::<_, Option<i64>>(14)?.map(|v| v != 0);
            let source_url: Option<String> = r.get(16)?;
            let credit = ItemCredit {
                license_id: r.get(17)?,
                author: r.get(19)?,
                work: r.get(20)?,
                url: r.get(21)?,
                credit: r.get(22)?,
            };
            let license_name: Option<String> = r.get(18)?;
            Ok(RawItem {
                item_id: r.get(0)?,
                blob_id: r.get(1)?,
                hash,
                title: r.get(3)?,
                original_name: r.get(4)?,
                ext: r.get(5)?,
                width: r.get(6)?,
                height: r.get(7)?,
                size_bytes: r.get(8)?,
                rating: r.get(9)?,
                thumb_state: r.get(10)?,
                thumb_rev: r.get(11)?,
                alpha,
                pixel_art: effective_pixel_art(setting_pixel, auto_pixel),
                imported_at: r.get(15)?,
                unit_ids: Vec::new(),
                credit: NearDupCredit::from_row(&credit, source_url.as_deref(), license_name),
            })
        })?;
        for row in rows {
            let mut item = row?;
            let unit_rows = unit_stmt.query_map([item.item_id], |r| r.get::<_, i64>(0))?;
            item.unit_ids = unit_rows.collect::<std::result::Result<Vec<_>, _>>()?;
            out.push(item);
        }
    }
    Ok(out)
}

/// MIH 探索の入力（DB リーダを解放した状態で CPU 計算するためのスナップショット）。
struct GroupSearchInput {
    hash_rows: Vec<(i64, Entry)>,
    dismissed: HashSet<(i64, i64)>,
    exact_only_blobs: Vec<i64>,
}

fn load_group_search_input(conn: &Connection) -> Result<GroupSearchInput> {
    // 1. 解析済みの非ゴミ箱画像 blob を取得し、status()・job.rs と共通の鮮度判定で陳腐化ハッシュを除外
    let mut hash_rows = Vec::new();
    {
        let mut stmt = conn.prepare_cached(
            "SELECT i.blob_id, MAX(i.thumb_rev), bp.algo_ver, bp.thumb_gen,
                    bp.dhash64, bp.phash64, bp.alpha_hash64, bp.luma_var, bp.flags
               FROM items i
               JOIN blob_phashes bp ON bp.blob_id = i.blob_id
              WHERE i.trashed_at IS NULL
                AND i.kind = 'image'
                AND i.blob_id IS NOT NULL
                AND i.thumb_state IN ('ready', 'stale')
              GROUP BY i.blob_id
              ORDER BY i.blob_id ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            let blob_id: i64 = r.get(0)?;
            let thumb_rev: i64 = r.get(1)?;
            let algo_ver: Option<i64> = r.get(2)?;
            let thumb_gen: Option<String> = r.get(3)?;
            let dhash64 = i64_to_hash_bits(r.get::<_, i64>(4)?);
            let phash64 = i64_to_hash_bits(r.get::<_, i64>(5)?);
            let alpha_hash64 = i64_to_hash_bits(r.get::<_, i64>(6)?);
            let luma_var = r.get::<_, f64>(7)? as f32;
            let flags = u32::try_from(r.get::<_, i64>(8)?.max(0)).unwrap_or(0);
            Ok((
                blob_id,
                thumb_rev,
                algo_ver,
                thumb_gen,
                Entry {
                    dhash64,
                    phash64,
                    alpha_hash64,
                    luma_var,
                    flags,
                },
            ))
        })?;
        for row in rows {
            let (blob_id, thumb_rev, algo_ver, thumb_gen, entry) = row?;
            if is_fresh_phash(algo_ver, thumb_gen.as_deref(), thumb_rev) {
                hash_rows.push((blob_id, entry));
            }
        }
    }

    // 2. 却下済みペア
    let mut dismissed = HashSet::new();
    {
        let mut stmt = conn.prepare_cached("SELECT blob_a, blob_b FROM near_dup_dismissed")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))?;
        for row in rows {
            let (a, b) = row?;
            dismissed.insert(pair_key(a, b));
        }
    }

    // 3. 同一 blob_id を共有する完全一致アイテム群（万一存在すれば必ず提示）
    let mut exact_only_blobs = Vec::new();
    {
        let mut stmt = conn.prepare_cached(
            "SELECT blob_id
               FROM items
              WHERE trashed_at IS NULL
                AND kind = 'image'
                AND blob_id IS NOT NULL
              GROUP BY blob_id
             HAVING COUNT(*) >= 2
              ORDER BY blob_id ASC",
        )?;
        let rows = stmt.query_map([], |r| r.get::<_, i64>(0))?;
        for row in rows {
            exact_only_blobs.push(row?);
        }
    }

    Ok(GroupSearchInput {
        hash_rows,
        dismissed,
        exact_only_blobs,
    })
}

fn compute_clusters(
    input: GroupSearchInput,
    threshold: u32,
    include_low_var: bool,
    limit: usize,
) -> (Vec<BlobCluster>, u32, bool, Vec<i64>) {
    let index = MihIndex::build(input.hash_rows, include_low_var);
    let mut clusters = index.clusters(threshold, &input.dismissed, MAX_CLUSTER_BLOBS);

    let mut clustered_blobs = HashSet::new();
    for c in &clusters {
        for &bid in &c.blob_ids {
            clustered_blobs.insert(bid);
        }
    }
    for bid in input.exact_only_blobs {
        if !clustered_blobs.contains(&bid) {
            clusters.push(BlobCluster {
                blob_ids: vec![bid],
                max_distance: 0,
                total_blob_count: 1,
                truncated_blobs: false,
            });
        }
    }

    clusters.sort_by(|a, b| {
        let a_exact = a.blob_ids.len() == 1;
        let b_exact = b.blob_ids.len() == 1;
        b_exact
            .cmp(&a_exact)
            .then(a.max_distance.cmp(&b.max_distance))
            .then(a.blob_ids[0].cmp(&b.blob_ids[0]))
    });

    let total_groups = u32::try_from(clusters.len()).unwrap_or(u32::MAX);
    let truncated = clusters.len() > limit;
    clusters.truncate(limit);

    let mut all_blob_ids = Vec::new();
    for c in &clusters {
        all_blob_ids.extend_from_slice(&c.blob_ids);
    }
    all_blob_ids.sort_unstable();
    all_blob_ids.dedup();
    (clusters, total_groups, truncated, all_blob_ids)
}

fn build_groups_result(
    conn: &Connection,
    clusters: Vec<BlobCluster>,
    all_blob_ids: &[i64],
    threshold: u32,
    include_low_var: bool,
    total_groups: u32,
    truncated: bool,
) -> Result<NearDupGroupsResult> {
    let raw_items = load_items_for_blobs(conn, all_blob_ids)?;
    let all_item_ids: Vec<i64> = raw_items.iter().map(|r| r.item_id).collect();
    let link_counts = linked_project_counts(conn, &all_item_ids)?;

    let mut by_blob: HashMap<i64, Vec<NearDupItem>> = HashMap::new();
    for r in raw_items {
        let project_link_count = link_counts.get(&r.item_id).copied().unwrap_or(0);
        let unit_id = r.unit_ids.first().copied();
        by_blob.entry(r.blob_id).or_default().push(NearDupItem {
            item_id: r.item_id,
            blob_id: r.blob_id,
            hash: hex(&r.hash),
            title: r.title,
            original_name: r.original_name,
            ext: r.ext,
            width: r.width,
            height: r.height,
            size_bytes: r.size_bytes,
            rating: r.rating,
            thumb_state: r.thumb_state,
            thumb_rev: r.thumb_rev,
            alpha: r.alpha,
            pixel_art: r.pixel_art,
            imported_at: r.imported_at,
            unit_id,
            unit_ids: r.unit_ids,
            project_link_count,
            credit: r.credit,
        });
    }

    let mut groups = Vec::with_capacity(clusters.len());
    let mut dropped_groups = 0u32;
    for cluster in clusters {
        let orig_len = cluster.blob_ids.len();
        // 2 回の短い read のあいだに消えた／ゴミ箱へ移った blob_id を除外して整合を保つ
        let live_blob_ids: Vec<i64> = cluster
            .blob_ids
            .into_iter()
            .filter(|bid| by_blob.contains_key(bid))
            .collect();
        let vanished = orig_len.saturating_sub(live_blob_ids.len());
        let mut items = Vec::new();
        for &bid in &live_blob_ids {
            if let Some(list) = by_blob.get(&bid) {
                items.extend(list.iter().cloned());
            }
        }
        if items.len() < 2 {
            dropped_groups = dropped_groups.saturating_add(1);
            continue;
        }
        let suggested_best = pick_suggested_best(&items);
        items.sort_by(|a, b| {
            (b.item_id == suggested_best)
                .cmp(&(a.item_id == suggested_best))
                .then(a.item_id.cmp(&b.item_id))
        });
        let exact_duplicate = live_blob_ids.len() == 1;
        let group_key = if exact_duplicate {
            format!("blob:{}", live_blob_ids[0])
        } else {
            format!(
                "phash:{}",
                live_blob_ids
                    .iter()
                    .map(i64::to_string)
                    .collect::<Vec<_>>()
                    .join(",")
            )
        };
        let total_blob_count = cluster.total_blob_count.saturating_sub(vanished);
        let conflict = has_credit_conflict(&items);
        groups.push(NearDupGroup {
            group_key,
            items,
            blob_ids: live_blob_ids,
            total_blob_count: u32::try_from(total_blob_count).unwrap_or(u32::MAX),
            truncated_blobs: cluster.truncated_blobs,
            distance: cluster.max_distance,
            exact_duplicate,
            suggested_best,
            has_credit_conflict: conflict,
        });
    }

    Ok(NearDupGroupsResult {
        threshold,
        include_low_var,
        total_groups: total_groups.saturating_sub(dropped_groups),
        truncated,
        groups,
    })
}

/// 類似画像グループを検索する（2 回の短い DB 読込に分割し、MIH 構築・探索中は DB リーダを保持しない）。
pub fn find_groups_db(
    db: &Db,
    threshold: u32,
    include_low_var: bool,
    limit: u32,
) -> Result<NearDupGroupsResult> {
    let threshold = threshold.min(MAX_THRESHOLD);
    let limit = if limit == 0 {
        DEFAULT_GROUP_LIMIT
    } else {
        (limit as usize).min(MAX_GROUP_LIMIT)
    };
    let input = db.read(load_group_search_input)?;
    let (clusters, total_groups, truncated, all_blob_ids) =
        compute_clusters(input, threshold, include_low_var, limit);
    db.read(|conn| {
        build_groups_result(
            conn,
            clusters,
            &all_blob_ids,
            threshold,
            include_low_var,
            total_groups,
            truncated,
        )
    })
}

/// 単一接続向けラッパー（主にテスト用）。
pub fn find_groups(
    conn: &Connection,
    threshold: u32,
    include_low_var: bool,
    limit: u32,
) -> Result<NearDupGroupsResult> {
    let threshold = threshold.min(MAX_THRESHOLD);
    let limit = if limit == 0 {
        DEFAULT_GROUP_LIMIT
    } else {
        (limit as usize).min(MAX_GROUP_LIMIT)
    };
    let input = load_group_search_input(conn)?;
    let (clusters, total_groups, truncated, all_blob_ids) =
        compute_clusters(input, threshold, include_low_var, limit);
    build_groups_result(
        conn,
        clusters,
        &all_blob_ids,
        threshold,
        include_low_var,
        total_groups,
        truncated,
    )
}

/// グループ内の全 blob ペア `(a < b)` を「類似ではない」として永続記録する。
pub fn dismiss(conn: &Connection, blob_ids: &[i64], now: i64) -> Result<u32> {
    let mut ids = blob_ids.to_vec();
    ids.sort_unstable();
    ids.dedup();
    if ids.len() < 2 {
        return Err(CoreError::Invalid(
            "類似ではないと記録するには 2 件以上の画像が必要です".into(),
        ));
    }
    if ids.len() > MAX_DISMISS_BLOBS {
        return Err(CoreError::Invalid(format!(
            "一度に却下できる画像は {MAX_DISMISS_BLOBS} 件までです"
        )));
    }
    let mut check = conn
        .prepare_cached("SELECT 1 FROM items WHERE blob_id = ?1 AND trashed_at IS NULL LIMIT 1")?;
    for &bid in &ids {
        let exists = check.query_row([bid], |_| Ok(())).optional()?.is_some();
        if !exists {
            return Err(CoreError::Conflict(format!(
                "対象の画像（blob {bid}）が見つからないかゴミ箱に移動されています"
            )));
        }
    }
    drop(check);

    let mut insert = conn.prepare_cached(
        "INSERT OR IGNORE INTO near_dup_dismissed (blob_a, blob_b, dismissed_at)
         VALUES (?1, ?2, ?3)",
    )?;
    let mut inserted = 0u32;
    for i in 0..ids.len() {
        for j in (i + 1)..ids.len() {
            let changed = insert.execute(params![ids[i], ids[j], now])?;
            inserted = inserted.saturating_add(u32::try_from(changed).unwrap_or(0));
        }
    }
    Ok(inserted)
}

fn read_item_credit(conn: &Connection, item_id: i64) -> Result<ItemCredit> {
    let mut stmt = conn.prepare_cached(
        "SELECT license_id, author, work, url, credit FROM item_credits WHERE item_id = ?1",
    )?;
    Ok(stmt
        .query_row([item_id], |r| {
            Ok(ItemCredit {
                license_id: r.get(0)?,
                author: r.get(1)?,
                work: r.get(2)?,
                url: r.get(3)?,
                credit: r.get(4)?,
            })
        })
        .optional()?
        .unwrap_or_default())
}

fn write_item_credit(conn: &Connection, item_id: i64, credit: &ItemCredit, now: i64) -> Result<()> {
    if credit.is_empty() {
        conn.prepare_cached("DELETE FROM item_credits WHERE item_id = ?1")?
            .execute([item_id])?;
        return Ok(());
    }
    conn.prepare_cached(
        "INSERT INTO item_credits (item_id, license_id, author, work, url, credit, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT(item_id) DO UPDATE SET
           license_id = excluded.license_id,
           author = excluded.author,
           work = excluded.work,
           url = excluded.url,
           credit = excluded.credit,
           updated_at = excluded.updated_at",
    )?
    .execute(params![
        item_id,
        credit.license_id,
        credit.author,
        credit.work,
        credit.url,
        credit.credit,
        now
    ])?;
    Ok(())
}

/// 1 アイテムを残して残りをゴミ箱へ移す（単一トランザクション内で呼ぶ）。
///
/// - `keep_item_id` および `trash_item_ids` がすべて存在・相異・非ゴミ箱であることを検証（不整合は `Conflict`）。
/// - **TOCTOU 検証**：`expected_blobs`（レビュー時点の `(item_id, blob_id)` 群）が現在の DB 状態と完全一致すること、
///   および `keep` と `trash` 間に却下済みペア（`near_dup_dismissed`）がないことを検証する。
/// - **実効クレジット競合ガード**：`coalesce(ic.url, i.source_url)` を含む実効クレジットで比較し、
///   異なる非空クレジットが 2 種類以上あるのに `credit_source_item_id` が未指定（またはグループ外／空クレジット）の場合は
///   `Conflict` で拒否する。他アイテムのクレジットを転写する際はドナーの実効 URL を `item_credits.url` へ明示記録し、
///   `keep_item_id` の別 `source_url` への誤帰属を防ぐ。
/// - タグとフォルダは `INSERT OR IGNORE` で `keep_item_id` へ非破壊マージする。
/// - ゴミ箱へ移すアイテムの M31a プロジェクト連携件数を返却値に記録する。
pub fn keep_best_trash_rest(
    conn: &Connection,
    keep_item_id: i64,
    trash_item_ids: &[i64],
    expected_blobs: &[(i64, i64)],
    credit_source_item_id: Option<i64>,
    now: i64,
) -> Result<NearDupCleanupResult> {
    if trash_item_ids.is_empty() {
        return Err(CoreError::Invalid(
            "ゴミ箱へ移すアイテムを 1 件以上指定してください".into(),
        ));
    }
    if trash_item_ids.len() > MAX_TRASH_ITEMS {
        return Err(CoreError::Invalid(format!(
            "一度に整理できるアイテムは {MAX_TRASH_ITEMS} 件までです"
        )));
    }
    let mut seen = HashSet::with_capacity(trash_item_ids.len() + 1);
    seen.insert(keep_item_id);
    for &tid in trash_item_ids {
        if !seen.insert(tid) {
            return Err(CoreError::Conflict(
                "残すアイテムとゴミ箱へ移すアイテムに重複があります".into(),
            ));
        }
    }

    let mut all_ids = Vec::with_capacity(trash_item_ids.len() + 1);
    all_ids.push(keep_item_id);
    all_ids.extend_from_slice(trash_item_ids);

    // expected_blobs の完全一致（重複・過不足なし）を先に検証
    if expected_blobs.len() != all_ids.len() {
        return Err(CoreError::Conflict(
            "整理対象の状態が変化しました。一覧を再読込してからもう一度試してください".into(),
        ));
    }
    let mut expected_map = HashMap::with_capacity(expected_blobs.len());
    for &(item_id, blob_id) in expected_blobs {
        if !seen.contains(&item_id) || expected_map.insert(item_id, blob_id).is_some() {
            return Err(CoreError::Conflict(
                "整理対象の状態が変化しました。一覧を再読込してからもう一度試してください".into(),
            ));
        }
    }

    // 1. 全アイテムが存在・非ゴミ箱・blob_id 一致であることを確認し、実効 source_url も読む
    let mut actual_blobs: HashMap<i64, i64> = HashMap::with_capacity(all_ids.len());
    let mut source_urls: HashMap<i64, Option<String>> = HashMap::with_capacity(all_ids.len());
    let mut check_item =
        conn.prepare_cached("SELECT trashed_at, blob_id, source_url FROM items WHERE id = ?1")?;
    for &id in &all_ids {
        let row: Option<(Option<i64>, Option<i64>, Option<String>)> = check_item
            .query_row([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .optional()?;
        match row {
            None => {
                return Err(CoreError::Conflict(format!(
                    "アイテム {id} が見つかりません"
                )));
            }
            Some((Some(_), _, _)) => {
                return Err(CoreError::Conflict(format!(
                    "アイテム {id} はすでにゴミ箱に入っています"
                )));
            }
            Some((None, blob_id_opt, src_url)) => {
                let actual = blob_id_opt.ok_or_else(|| {
                    CoreError::Conflict(format!("アイテム {id} の台帳参照が見つかりません"))
                })?;
                if expected_map.get(&id).copied() != Some(actual) {
                    return Err(CoreError::Conflict(format!(
                        "アイテム {id} の内容が更新されています。再読込してからやり直してください"
                    )));
                }
                actual_blobs.insert(id, actual);
                source_urls.insert(id, src_url);
            }
        }
    }
    drop(check_item);

    // 却下済みペア（keep_blob, trash_blob）が混入していないか確認
    let keep_blob = actual_blobs[&keep_item_id];
    let mut dismissed_stmt = conn.prepare_cached(
        "SELECT 1 FROM near_dup_dismissed WHERE blob_a = ?1 AND blob_b = ?2 LIMIT 1",
    )?;
    for &tid in trash_item_ids {
        let trash_blob = actual_blobs[&tid];
        if keep_blob == trash_blob {
            continue;
        }
        let (ba, bb) = pair_key(keep_blob, trash_blob);
        if dismissed_stmt
            .query_row(params![ba, bb], |_| Ok(()))
            .optional()?
            .is_some()
        {
            return Err(CoreError::Conflict(
                "「類似ではない」に記録されたペアが含まれています。一覧を再読込してください".into(),
            ));
        }
    }
    drop(dismissed_stmt);

    // 2. 実効クレジット（coalesce(ic.url, i.source_url)）競合検査と確定適用
    if let Some(src) = credit_source_item_id
        && !all_ids.contains(&src)
    {
        return Err(CoreError::Conflict(
            "指定されたクレジット元のアイテムがグループに含まれていません".into(),
        ));
    }

    let mut effective_by_item: HashMap<i64, ItemCredit> = HashMap::new();
    let mut distinct_non_empty: Vec<ItemCredit> = Vec::new();
    for &id in &all_ids {
        let mut c = read_item_credit(conn, id)?;
        if !c.is_empty() && c.url.is_none() {
            c.url = source_urls
                .get(&id)
                .and_then(|u| u.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
        }
        if !c.is_empty() && !distinct_non_empty.contains(&c) {
            distinct_non_empty.push(c.clone());
        }
        effective_by_item.insert(id, c);
    }

    if !distinct_non_empty.is_empty()
        && let Some(src) = credit_source_item_id
        && effective_by_item.get(&src).is_none_or(ItemCredit::is_empty)
    {
        return Err(CoreError::Conflict(
            "クレジット未設定のアイテムはクレジット元として選択できません".into(),
        ));
    }

    let keep_has_source_url = source_urls
        .get(&keep_item_id)
        .and_then(|u| u.as_deref())
        .is_some_and(|s| !s.trim().is_empty());
    let mut credit_changed = false;
    let mut clear_keep_source_url = false;
    if distinct_non_empty.len() >= 2 {
        let Some(src) = credit_source_item_id else {
            return Err(CoreError::Conflict(
                "異なるクレジット情報を持つアイテムが含まれています。残すクレジット元を選択してください"
                    .into(),
            ));
        };
        if src != keep_item_id {
            let chosen = effective_by_item.get(&src).cloned().unwrap_or_default();
            let current = read_item_credit(conn, keep_item_id)?;
            let needs_clear = chosen.url.is_none() && keep_has_source_url;
            if chosen != current {
                write_item_credit(conn, keep_item_id, &chosen, now)?;
                credit_changed = true;
            }
            if needs_clear {
                clear_keep_source_url = true;
                credit_changed = true;
            }
        }
    } else if distinct_non_empty.len() == 1 {
        let chosen_src = credit_source_item_id;
        if chosen_src != Some(keep_item_id) {
            let chosen = if let Some(src) = chosen_src {
                effective_by_item.get(&src).cloned().unwrap_or_default()
            } else {
                distinct_non_empty[0].clone()
            };
            let current = read_item_credit(conn, keep_item_id)?;
            let current_eff = effective_by_item
                .get(&keep_item_id)
                .cloned()
                .unwrap_or_default();
            let needs_clear = chosen.url.is_none() && keep_has_source_url;
            // keep 自体が既に同じ実効クレジットを持っているなら上書き不要（ドナー転送時のみ明示 URL 書き込み／誤融合クリア）
            if chosen != current_eff || (current.is_empty() && !chosen.is_empty()) {
                write_item_credit(conn, keep_item_id, &chosen, now)?;
                credit_changed = true;
                if needs_clear {
                    clear_keep_source_url = true;
                }
            }
        }
    }
    if clear_keep_source_url {
        conn.prepare_cached("UPDATE items SET source_url = NULL, updated_at = ?2 WHERE id = ?1")?
            .execute(params![keep_item_id, now])?;
    }

    // 3. タグ・フォルダの非破壊マージ（INSERT OR IGNORE）
    let mut merge_tags = conn.prepare_cached(
        "INSERT OR IGNORE INTO item_tags (tag_id, item_id, source)
         SELECT tag_id, ?1, source FROM item_tags WHERE item_id = ?2",
    )?;
    let mut merge_folders = conn.prepare_cached(
        "INSERT OR IGNORE INTO item_folders (folder_id, item_id, pos)
         SELECT folder_id, ?1, pos FROM item_folders WHERE item_id = ?2",
    )?;
    let mut merged_tags = 0u32;
    let mut merged_folders = 0u32;
    for &tid in trash_item_ids {
        let nt = merge_tags.execute(params![keep_item_id, tid])?;
        merged_tags = merged_tags.saturating_add(u32::try_from(nt).unwrap_or(0));
        let nf = merge_folders.execute(params![keep_item_id, tid])?;
        merged_folders = merged_folders.saturating_add(u32::try_from(nf).unwrap_or(0));
    }
    drop(merge_tags);
    drop(merge_folders);

    if merged_tags > 0 || merged_folders > 0 || credit_changed {
        conn.prepare_cached("UPDATE items SET updated_at = ?2 WHERE id = ?1")?
            .execute(params![keep_item_id, now])?;
    }

    // 4. プロジェクト連携件数の集計（M31a）とゴミ箱移動
    let link_counts = linked_project_counts(conn, trash_item_ids)?;
    let project_linked_trashed_count = u32::try_from(link_counts.len()).unwrap_or(u32::MAX);

    let mut trash_stmt = conn.prepare_cached(
        "UPDATE items SET trashed_at = ?2, updated_at = ?2 WHERE id = ?1 AND trashed_at IS NULL",
    )?;
    for &tid in trash_item_ids {
        let changed = trash_stmt.execute(params![tid, now])?;
        if changed != 1 {
            return Err(CoreError::Conflict(format!(
                "アイテム {tid} のゴミ箱移動が競合しました"
            )));
        }
    }

    Ok(NearDupCleanupResult {
        kept_item_id: keep_item_id,
        trashed_ids: trash_item_ids.to_vec(),
        merged_tags,
        merged_folders,
        project_linked_trashed_count,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::credits::item::{CreditPatch, get as get_credit, set as set_credit};
    use crate::db::test_conn;
    use crate::jobs::JobManager;
    use crate::library::{Library, ThumbFormat, ThumbSize};
    use crate::project::{Engine as ProjectEngine, add as add_project};
    use kura_engine::NoMonitor;
    use kura_engine::Value;
    use kura_engine::codec::CodecSet;
    use kura_engine::value::{Image, ImageMeta, PixelFormat, Raster};
    use std::sync::Arc;

    fn insert_blob_and_item(
        conn: &Connection,
        seed: u8,
        ext: &str,
        w: i64,
        h: i64,
        size: i64,
        rating: i64,
    ) -> (i64, i64, [u8; 32]) {
        let hash = [seed; 32];
        conn.execute(
            "INSERT OR IGNORE INTO blobs (hash, ext, size_bytes, created_at) VALUES (?1, ?2, ?3, 1)",
            params![&hash[..], ext, size],
        )
        .unwrap();
        let blob_id: i64 = conn
            .query_row("SELECT id FROM blobs WHERE hash = ?1", [&hash[..]], |r| {
                r.get(0)
            })
            .unwrap();
        conn.execute(
            "INSERT INTO items (hash, blob_id, ext, kind, width, height, size_bytes, rating, title, original_name, imported_at, updated_at, thumb_state, thumb_rev)
             VALUES (?1, ?2, ?3, 'image', ?4, ?5, ?6, ?7, ?8, ?9, 1, 1, 'ready', 1)",
            params![
                &hash[..],
                blob_id,
                ext,
                w,
                h,
                size,
                rating,
                format!("img-{seed}"),
                format!("img-{seed}.{ext}")
            ],
        )
        .unwrap();
        (conn.last_insert_rowid(), blob_id, hash)
    }

    fn license_id(conn: &Connection, key: &str) -> i64 {
        conn.query_row("SELECT id FROM licenses WHERE builtin = ?1", [key], |r| {
            r.get(0)
        })
        .unwrap()
    }

    fn write_test_png(path: &std::path::Path, seed: u8) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let w = 64u32;
        let h = 64u32;
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let idx = ((y * w + x) as usize) * 4;
                let block = ((x / 8) + (y / 8) + u32::from(seed)) % 2 == 0;
                let base = if block { 220u8 } else { 30u8 };
                rgba[idx] = base.wrapping_add((x as u8).wrapping_mul(2));
                rgba[idx + 1] = base.wrapping_add((y as u8).wrapping_mul(2));
                rgba[idx + 2] = base.wrapping_add(seed);
                rgba[idx + 3] = 255;
            }
        }
        let raster = Raster::from_rows(w, h, PixelFormat::Rgba8, None, &rgba).unwrap();
        let val = Value::Image(Arc::new(Image {
            px: raster,
            meta: ImageMeta::default(),
        }));
        let (bytes, _) = CodecSet::pinned()
            .encode_bytes(&val, "png", &serde_json::json!({}), &NoMonitor)
            .unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    #[test]
    fn keep_best_trash_rest_merges_tags_folders_and_enforces_credit_choice() {
        let conn = test_conn();
        let (item_a, blob_a, _) = insert_blob_and_item(&conn, 1, "png", 1024, 1024, 5000, 3);
        let (item_b, blob_b, _) = insert_blob_and_item(&conn, 2, "jpg", 512, 512, 1000, 5);
        conn.execute(
            "UPDATE items SET source_url = 'https://a.example/item' WHERE id = ?1",
            [item_a],
        )
        .unwrap();
        conn.execute(
            "UPDATE items SET source_url = 'https://b.example/item' WHERE id = ?1",
            [item_b],
        )
        .unwrap();
        conn.execute_batch(
            "INSERT INTO tags (id, namespace, name, created_at) VALUES (1, '', 'ui', 1), (2, '', 'icon', 1);
             INSERT INTO folders (id, parent_id, name, pos, created_at) VALUES (1, NULL, 'A', 1, 1), (2, NULL, 'B', 2, 1);
             INSERT INTO item_tags (tag_id, item_id, source) VALUES (1, 1, 'user'), (2, 2, 'user');
             INSERT INTO item_folders (folder_id, item_id, pos) VALUES (1, 1, 1), (2, 2, 1);",
        )
        .unwrap();

        let by = license_id(&conn, "cc-by-4.0");
        let mit = license_id(&conn, "mit");
        set_credit(
            &conn,
            &[item_a],
            &CreditPatch {
                license: Some(Some(by)),
                author: Some(Some("Alice".into())),
                ..CreditPatch::default()
            },
            1,
        )
        .unwrap();
        set_credit(
            &conn,
            &[item_b],
            &CreditPatch {
                license: Some(Some(mit)),
                author: Some(Some("Bob".into())),
                ..CreditPatch::default()
            },
            1,
        )
        .unwrap();

        let proj = add_project(&conn, "/tmp/m30-proj", ProjectEngine::Godot, Some("G"), 1).unwrap();
        conn.execute(
            "INSERT INTO project_sync_links
               (project_id, rel_path, item_id, ownership, expected_dest_hash, dest_ext, source_hash_at_sync, created_at, updated_at)
             VALUES (?1, 'art/icon.png', ?2, 'export', ?3, 'png', ?3, 1, 1)",
            params![proj, item_b, vec![2u8; 32]],
        )
        .unwrap();

        let expected = [(item_a, blob_a), (item_b, blob_b)];

        // TOCTOU: blob_id 不一致は必ず Conflict
        let err_toctou = keep_best_trash_rest(
            &conn,
            item_a,
            &[item_b],
            &[(item_a, blob_a + 99), (item_b, blob_b)],
            Some(item_b),
            10,
        )
        .unwrap_err();
        assert!(matches!(err_toctou, CoreError::Conflict(_)));

        // 競合があるのに credit_source_item_id = None なら必ず Conflict
        let err = keep_best_trash_rest(&conn, item_a, &[item_b], &expected, None, 10).unwrap_err();
        assert!(matches!(err, CoreError::Conflict(_)), "{err:?}");
        // グループ外 ID も拒否
        let err2 =
            keep_best_trash_rest(&conn, item_a, &[item_b], &expected, Some(999), 10).unwrap_err();
        assert!(matches!(err2, CoreError::Conflict(_)), "{err2:?}");

        // 却下済みペアを含む cleanup は Conflict
        dismiss(&conn, &[blob_a, blob_b], 11).unwrap();
        let err_dismissed =
            keep_best_trash_rest(&conn, item_a, &[item_b], &expected, Some(item_b), 12)
                .unwrap_err();
        assert!(matches!(err_dismissed, CoreError::Conflict(_)));
        conn.execute("DELETE FROM near_dup_dismissed", []).unwrap();

        // 明示的に item_b のクレジットを選択して実行 → ドナーの実効 source_url が item_credits.url に明示転写される
        let res =
            keep_best_trash_rest(&conn, item_a, &[item_b], &expected, Some(item_b), 20).unwrap();
        assert_eq!(res.kept_item_id, item_a);
        assert_eq!(res.trashed_ids, vec![item_b]);
        assert_eq!(res.merged_tags, 1);
        assert_eq!(res.merged_folders, 1);
        assert_eq!(res.project_linked_trashed_count, 1);

        let kept_credit = get_credit(&conn, item_a).unwrap();
        assert_eq!(kept_credit.author.as_deref(), Some("Bob"));
        assert_eq!(kept_credit.license_id, Some(mit));
        assert_eq!(kept_credit.url.as_deref(), Some("https://b.example/item"));

        // すでにゴミ箱にあるアイテムの再指定は Conflict
        let err3 = keep_best_trash_rest(&conn, item_a, &[item_b], &expected, Some(item_a), 30)
            .unwrap_err();
        assert!(matches!(err3, CoreError::Conflict(_)));
    }

    #[test]
    fn effective_source_url_conflict_and_empty_credit_selection_are_enforced() {
        let conn = test_conn();
        let (a, ba, _) = insert_blob_and_item(&conn, 41, "png", 512, 512, 1000, 1);
        let (b, bb, _) = insert_blob_and_item(&conn, 42, "png", 512, 512, 1000, 1);
        let (c, bc, _) = insert_blob_and_item(&conn, 43, "png", 512, 512, 1000, 1);
        let by = license_id(&conn, "cc-by-4.0");
        conn.execute(
            "UPDATE items SET source_url = 'https://one.example' WHERE id = ?1",
            [a],
        )
        .unwrap();
        conn.execute(
            "UPDATE items SET source_url = 'https://two.example' WHERE id = ?1",
            [b],
        )
        .unwrap();
        // 両方とも同じ license/author だが source_url が違う → 実効 URL 競合！
        set_credit(
            &conn,
            &[a, b],
            &CreditPatch {
                license: Some(Some(by)),
                author: Some(Some("Same".into())),
                ..CreditPatch::default()
            },
            1,
        )
        .unwrap();
        let expected = [(a, ba), (b, bb), (c, bc)];
        let err_url = keep_best_trash_rest(&conn, a, &[b, c], &expected, None, 10).unwrap_err();
        assert!(matches!(err_url, CoreError::Conflict(_)));
        // クレジット未設定の c をクレジット元に選ぶことも禁止
        let err_empty =
            keep_best_trash_rest(&conn, a, &[b, c], &expected, Some(c), 10).unwrap_err();
        assert!(matches!(err_empty, CoreError::Conflict(_)));

        // ドナー実効 URL が None のクレジットを転写するとき、keep_item_id の source_url が誤融合しない
        let (k, bk, _) = insert_blob_and_item(&conn, 44, "png", 512, 512, 1000, 1);
        let (d, bd, _) = insert_blob_and_item(&conn, 45, "png", 512, 512, 1000, 1);
        conn.execute(
            "UPDATE items SET source_url = 'https://keep-only.example' WHERE id = ?1",
            [k],
        )
        .unwrap();
        set_credit(
            &conn,
            &[d],
            &CreditPatch {
                license: Some(Some(by)),
                author: Some(Some("DonorNoUrl".into())),
                ..CreditPatch::default()
            },
            1,
        )
        .unwrap();
        keep_best_trash_rest(&conn, k, &[d], &[(k, bk), (d, bd)], Some(d), 20).unwrap();
        let eff_url: Option<String> = conn
            .query_row(
                "SELECT coalesce(ic.url, i.source_url)
                   FROM items i
                   LEFT JOIN item_credits ic ON ic.item_id = i.id
                  WHERE i.id = ?1",
                [k],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            eff_url, None,
            "keep.source_url が誤ってドナーのクレジットへ融合しない"
        );
    }

    #[test]
    fn build_groups_result_filters_vanished_blobs_between_reads() {
        let conn = test_conn();
        let (a1, b1, _) = insert_blob_and_item(&conn, 61, "png", 512, 512, 1000, 1);
        let (a2, b2, _) = insert_blob_and_item(&conn, 62, "png", 512, 512, 1000, 1);
        let vanished_blob = 999_999i64;

        let clusters = vec![
            BlobCluster {
                blob_ids: vec![b1, b2, vanished_blob],
                max_distance: 2,
                total_blob_count: 3,
                truncated_blobs: false,
            },
            BlobCluster {
                blob_ids: vec![b1, vanished_blob],
                max_distance: 1,
                total_blob_count: 2,
                truncated_blobs: false,
            },
        ];
        let res = build_groups_result(
            &conn,
            clusters,
            &[b1, b2, vanished_blob],
            6,
            false,
            2,
            false,
        )
        .unwrap();
        assert_eq!(res.groups.len(), 1);
        assert_eq!(res.total_groups, 1);
        let g = &res.groups[0];
        assert_eq!(g.blob_ids, vec![b1, b2]);
        assert_eq!(g.total_blob_count, 2);
        assert!(!g.exact_duplicate);
        assert_eq!(g.group_key, format!("phash:{b1},{b2}"));
        let item_ids: HashSet<i64> = g.items.iter().map(|i| i.item_id).collect();
        assert_eq!(item_ids, HashSet::from([a1, a2]));
    }

    #[test]
    fn dismiss_and_stale_phash_exclusion_work() {
        let conn = test_conn();
        let (a1, b1, _) = insert_blob_and_item(&conn, 10, "png", 800, 600, 2000, 1);
        let (a2, b2, _) = insert_blob_and_item(&conn, 20, "jpg", 400, 300, 500, 4);
        conn.execute(
            "INSERT INTO blob_phashes (blob_id, algo_ver, thumb_gen, dhash64, phash64, alpha_hash64, luma_var, flags, computed_at)
             VALUES (?1, 1, 'rev1:png:1:1', 123, 456, 0, 0.2, 0, 1),
                    (?2, 1, 'rev1:jpg:1:1', 123, 456, 0, 0.2, 0, 1)",
            params![b1, b2],
        )
        .unwrap();
        // unit_ids・thumb_state・alpha・pixel_art の伝搬も検証
        conn.execute_batch(&format!(
            "INSERT INTO units (id, kind, name, order_mode, created_at, updated_at) VALUES (1, 'set', 'U1', 'manual', 1, 1), (2, 'set', 'U2', 'manual', 1, 1);
             INSERT INTO unit_items (unit_id, item_id, pos) VALUES (1, {a1}, 1), (2, {a1}, 1);
             INSERT INTO media_facts (blob_id, state, facts_v, alpha, pixel_art, frame_count, analyzed_at) VALUES ({b1}, 'ok', 1, 2, 1, 4, 1);"
        ))
        .unwrap();

        let res = find_groups(&conn, 6, false, 100).unwrap();
        assert_eq!(res.groups.len(), 1);
        let g = &res.groups[0];
        assert_eq!(g.total_blob_count, 2);
        assert!(!g.truncated_blobs);
        assert_eq!(g.suggested_best, a1, "同解像度では可逆形式 PNG を優先");
        let item1 = g.items.iter().find(|i| i.item_id == a1).unwrap();
        assert_eq!(item1.thumb_state, "ready");
        assert_eq!(item1.alpha, Some(Alpha::Partial));
        assert!(item1.pixel_art);
        assert_eq!(item1.unit_ids, vec![1, 2]);
        assert!(g.items.iter().any(|i| i.item_id == a2));

        // thumb_rev が上がると stale 扱いになり find_groups から除外される
        conn.execute("UPDATE items SET thumb_rev = 2 WHERE id = ?1", [a1])
            .unwrap();
        assert!(find_groups(&conn, 6, false, 100).unwrap().groups.is_empty());
        assert_eq!(status(&conn).unwrap().stale_count, 1);

        // thumb_rev を戻し却下すると別 blob 同士は分離する
        conn.execute("UPDATE items SET thumb_rev = 1 WHERE id = ?1", [a1])
            .unwrap();
        assert_eq!(dismiss(&conn, &[b2, b1], 5).unwrap(), 1);
        assert!(find_groups(&conn, 6, false, 100).unwrap().groups.is_empty());
    }

    #[test]
    fn candidate_query_uses_idx_items_blob_without_temp_group_by_and_persist_skips_vanished_blob() {
        let dir = tempfile::tempdir().unwrap();
        let lib = Arc::new(Library::create(&dir.path().join("L.kuralib")).unwrap());
        let (_id, blob_id, hash) = lib
            .db()
            .write(|tx| Ok(insert_blob_and_item(tx, 51, "png", 64, 64, 100, 0)))
            .unwrap();
        lib.db()
            .write(move |tx| {
                tx.execute(
                    "INSERT INTO media_facts (blob_id, state, facts_v, frame_count, has_loop, analyzed_at)
                     VALUES (?1, 'ok', 1, 3, 0, 1)",
                    [blob_id],
                )?;
                Ok(())
            })
            .unwrap();

        lib.db()
            .read(|conn| {
                let mut stmt =
                    conn.prepare(&format!("EXPLAIN QUERY PLAN {}", job::CANDIDATE_QUERY))?;
                let plan = stmt
                    .query_map(params![0i64, 64i64], |r| r.get::<_, String>(3))?
                    .collect::<std::result::Result<Vec<_>, _>>()?
                    .join(" / ");
                assert!(plan.contains("idx_items_blob"), "{plan}");
                assert!(!plan.contains("GROUP BY"), "{plan}");
                assert!(!plan.contains("TEMP B-TREE"), "{plan}");
                Ok(())
            })
            .unwrap();

        // 存在しない／別ハッシュの blob が混ざっても有効な blob だけ書き込む
        let sample = kura_engine::analysis::image::perceptual::PerceptualHash {
            dhash64: 1,
            phash64: 2,
            alpha_hash64: 3,
            luma_var: 0.2,
            flags: 0,
        };
        let written = job::persist_batch(
            lib.db(),
            vec![
                (blob_id, hash, "rev1:png:1:1".into(), sample),
                (blob_id, [0xFE; 32], "rev1:png:1:1".into(), sample),
                (999_999, [0xFD; 32], "rev1:png:1:1".into(), sample),
            ],
            10,
        )
        .unwrap();
        assert_eq!(written, 1);

        // find_groups_db も 2 回の短い read で正常に動く
        let res = find_groups_db(lib.db(), 6, false, 100).unwrap();
        assert!(res.groups.is_empty());

        // SINGLE_BLOB_CANDIDATE_QUERY（limit 満杯単一 blob 集約経路）も idx_items_blob で動く
        lib.db()
            .read(|conn| {
                let mut stmt = conn.prepare(&format!(
                    "EXPLAIN QUERY PLAN {}",
                    job::SINGLE_BLOB_CANDIDATE_QUERY
                ))?;
                let plan = stmt
                    .query_map(params![blob_id], |r| r.get::<_, String>(3))?
                    .collect::<std::result::Result<Vec<_>, _>>()?
                    .join(" / ");
                assert!(plan.contains("idx_items_blob"), "{plan}");
                let n = job::load_candidates_count(conn, 0, 1)?;
                assert_eq!(n, 1);
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn phash_job_hashes_s_thumb_skips_missing_and_sets_animated_from_frame_count() {
        let dir = tempfile::tempdir().unwrap();
        let lib = Arc::new(Library::create(&dir.path().join("L.kuralib")).unwrap());
        let (id1, blob1, hash1) = lib
            .db()
            .write(|tx| Ok(insert_blob_and_item(tx, 31, "png", 64, 64, 100, 0)))
            .unwrap();
        let (_id2, blob2, _hash2) = lib
            .db()
            .write(|tx| Ok(insert_blob_and_item(tx, 32, "png", 64, 64, 100, 0)))
            .unwrap();
        // has_loop = 0 でも frame_count = 3 なら FLAG_ANIMATED が立つ
        lib.db()
            .write(move |tx| {
                tx.execute(
                    "INSERT INTO media_facts (blob_id, state, facts_v, frame_count, has_loop, analyzed_at)
                     VALUES (?1, 'ok', 1, 3, 0, 1)",
                    [blob1],
                )?;
                Ok(())
            })
            .unwrap();

        let thumb1 = lib
            .layout()
            .thumb_path_as(&hex(&hash1), ThumbSize::Small, ThumbFormat::Png);
        write_test_png(&thumb1, 1);

        let handler = Arc::new(PhashHandler::new(None));
        let sink = Arc::new(|_| {});
        let jobs = JobManager::new(lib.clone(), vec![(JobKind::Phash, handler)], sink).unwrap();
        jobs.start().unwrap();
        jobs.ensure_queued(JobKind::Phash, "{}").unwrap();

        // 完了待ち
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            let st = lib.db().read(status).unwrap();
            if !st.job_running {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let st = lib.db().read(status).unwrap();
        assert_eq!(st.total_eligible, 2);
        assert_eq!(st.hashed_count, 1, "blob2 の _s 欠落はスキップされる");
        assert_eq!(st.pending_count, 1);

        let (gen1, ph1, flags1): (String, i64, i64) = lib
            .db()
            .read(|c| {
                Ok(c.query_row(
                    "SELECT thumb_gen, phash64, flags FROM blob_phashes WHERE blob_id = ?1",
                    [blob1],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )?)
            })
            .unwrap();
        assert_ne!(
            flags1 & i64::from(kura_engine::analysis::image::perceptual::FLAG_ANIMATED),
            0,
            "frame_count > 1 で FLAG_ANIMATED が立つべき"
        );
        let has_b2: i64 = lib
            .db()
            .read(|c| {
                Ok(c.query_row(
                    "SELECT count(*) FROM blob_phashes WHERE blob_id = ?1",
                    [blob2],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(has_b2, 0);

        // thumb_rev と内容を変えて再実行すると再計算される
        write_test_png(&thumb1, 2);
        lib.db()
            .write(move |tx| {
                tx.execute("UPDATE items SET thumb_rev = 2 WHERE id = ?1", [id1])?;
                Ok(())
            })
            .unwrap();
        let st_stale = lib.db().read(status).unwrap();
        assert_eq!(st_stale.stale_count, 1);

        jobs.ensure_queued(JobKind::Phash, "{}").unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            let st = lib.db().read(status).unwrap();
            if !st.job_running {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let (gen2, ph2): (String, i64) = lib
            .db()
            .read(|c| {
                Ok(c.query_row(
                    "SELECT thumb_gen, phash64 FROM blob_phashes WHERE blob_id = ?1",
                    [blob1],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?)
            })
            .unwrap();
        assert_ne!(gen1, gen2);
        assert!(gen2.starts_with("rev2:"));
        assert_ne!(ph1, ph2);
    }
}
