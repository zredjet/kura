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

use crate::credits::item::ItemCredit;
use crate::error::{CoreError, Result};
use crate::jobs::{JobKind, JobState};
use crate::library::hex;
use crate::project::sync_status::linked_project_counts;
use mih::{Entry, MAX_THRESHOLD, MihIndex, pair_key};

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
    fn from_row(credit: &ItemCredit, license_name: Option<String>) -> Option<Self> {
        if credit.is_empty() {
            return None;
        }
        Some(Self {
            license_id: credit.license_id,
            license_name,
            author: credit.author.clone(),
            work: credit.work.clone(),
            url: credit.url.clone(),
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
    pub thumb_rev: i64,
    pub imported_at: i64,
    pub unit_id: Option<i64>,
    pub project_link_count: u32,
    pub credit: Option<NearDupCredit>,
}

/// 類似／完全一致グループ 1 件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NearDupGroup {
    pub group_key: String,
    pub items: Vec<NearDupItem>,
    pub blob_ids: Vec<i64>,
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
            (Some(ver), Some(tgen))
                if ver == i64::from(PERCEPTUAL_HASH_ALGO_VER)
                    && thumb_gen_matches_rev(&tgen, thumb_rev) =>
            {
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
    thumb_rev: i64,
    imported_at: i64,
    unit_id: Option<i64>,
    credit: Option<NearDupCredit>,
}

fn load_items_for_blobs(conn: &Connection, blob_ids: &[i64]) -> Result<Vec<RawItem>> {
    if blob_ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    let mut stmt = conn.prepare_cached(
        "SELECT i.id, i.blob_id, b.hash, i.title, i.original_name, i.ext,
                i.width, i.height, i.size_bytes, i.rating, i.thumb_rev, i.imported_at,
                (SELECT ui.unit_id FROM unit_items ui
                   JOIN units u ON u.id = ui.unit_id
                  WHERE ui.item_id = i.id AND u.kind = 'set'
                  ORDER BY ui.unit_id ASC LIMIT 1),
                ic.license_id, l.name, ic.author, ic.work, ic.url, ic.credit
           FROM items i
           JOIN blobs b ON b.id = i.blob_id
           LEFT JOIN item_credits ic ON ic.item_id = i.id
           LEFT JOIN licenses l ON l.id = ic.license_id
          WHERE i.trashed_at IS NULL
            AND i.kind = 'image'
            AND i.blob_id = ?1
          ORDER BY i.id ASC",
    )?;
    for &blob_id in blob_ids {
        let rows = stmt.query_map([blob_id], |r| {
            let hash_vec: Vec<u8> = r.get(2)?;
            let hash: [u8; 32] = hash_vec.try_into().map_err(|_| {
                rusqlite::Error::InvalidColumnType(2, "hash".into(), rusqlite::types::Type::Blob)
            })?;
            let credit = ItemCredit {
                license_id: r.get(13)?,
                author: r.get(15)?,
                work: r.get(16)?,
                url: r.get(17)?,
                credit: r.get(18)?,
            };
            let license_name: Option<String> = r.get(14)?;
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
                thumb_rev: r.get(10)?,
                imported_at: r.get(11)?,
                unit_id: r.get(12)?,
                credit: NearDupCredit::from_row(&credit, license_name),
            })
        })?;
        for row in rows {
            out.push(row?);
        }
    }
    Ok(out)
}

/// 類似画像および完全一致（同一 `blob_id`）グループを検索してメタ情報付きで返す。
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

    // 1. 解析済みの非ゴミ箱画像 blob を取得
    let mut hash_rows = Vec::new();
    {
        let mut stmt = conn.prepare_cached(
            "SELECT bp.blob_id, bp.dhash64, bp.phash64, bp.alpha_hash64, bp.luma_var, bp.flags
               FROM blob_phashes bp
              WHERE bp.algo_ver = ?1
                AND EXISTS (
                  SELECT 1 FROM items i
                   WHERE i.blob_id = bp.blob_id
                     AND i.trashed_at IS NULL
                     AND i.kind = 'image'
                )
              ORDER BY bp.blob_id ASC",
        )?;
        let rows = stmt.query_map([i64::from(PERCEPTUAL_HASH_ALGO_VER)], |r| {
            let blob_id: i64 = r.get(0)?;
            let dhash64 = i64_to_hash_bits(r.get::<_, i64>(1)?);
            let phash64 = i64_to_hash_bits(r.get::<_, i64>(2)?);
            let alpha_hash64 = i64_to_hash_bits(r.get::<_, i64>(3)?);
            let luma_var = r.get::<_, f64>(4)? as f32;
            let flags = u32::try_from(r.get::<_, i64>(5)?.max(0)).unwrap_or(0);
            Ok((
                blob_id,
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
            hash_rows.push(row?);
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

    // 3. MIH クラスタリング（再現率 100%）
    let index = MihIndex::build(hash_rows, include_low_var);
    let mut clusters = index.clusters(threshold, &dismissed, MAX_CLUSTER_BLOBS);

    // 4. 同一 blob_id を共有する完全一致アイテム群も必ず表示する（phash 未計算でも拾う）
    let mut clustered_blobs = HashSet::new();
    for c in &clusters {
        for &bid in &c.blob_ids {
            clustered_blobs.insert(bid);
        }
    }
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
            let bid = row?;
            if !clustered_blobs.contains(&bid) {
                exact_only_blobs.push(bid);
            }
        }
    }
    for bid in exact_only_blobs {
        clusters.push(mih::BlobCluster {
            blob_ids: vec![bid],
            max_distance: 0,
        });
    }

    // 完全一致（distance == 0, 1 blob）を先頭、続いて距離の小さい順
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

    // 5. 表示対象グループ分のみ詳細アイテム・M31a プロジェクト連携数を取得
    let mut all_blob_ids = Vec::new();
    for c in &clusters {
        all_blob_ids.extend_from_slice(&c.blob_ids);
    }
    all_blob_ids.sort_unstable();
    all_blob_ids.dedup();
    let raw_items = load_items_for_blobs(conn, &all_blob_ids)?;
    let all_item_ids: Vec<i64> = raw_items.iter().map(|r| r.item_id).collect();
    let link_counts = linked_project_counts(conn, &all_item_ids)?;

    let mut by_blob: HashMap<i64, Vec<NearDupItem>> = HashMap::new();
    for r in raw_items {
        let project_link_count = link_counts.get(&r.item_id).copied().unwrap_or(0);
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
            thumb_rev: r.thumb_rev,
            imported_at: r.imported_at,
            unit_id: r.unit_id,
            project_link_count,
            credit: r.credit,
        });
    }

    let mut groups = Vec::with_capacity(clusters.len());
    for cluster in clusters {
        let mut items = Vec::new();
        for &bid in &cluster.blob_ids {
            if let Some(list) = by_blob.get(&bid) {
                items.extend(list.iter().cloned());
            }
        }
        if items.len() < 2 {
            continue;
        }
        let suggested_best = pick_suggested_best(&items);
        // 推奨アイテムを先頭に置き、残りは item_id 昇順
        items.sort_by(|a, b| {
            (b.item_id == suggested_best)
                .cmp(&(a.item_id == suggested_best))
                .then(a.item_id.cmp(&b.item_id))
        });
        let exact_duplicate = cluster.blob_ids.len() == 1;
        let group_key = if exact_duplicate {
            format!("blob:{}", cluster.blob_ids[0])
        } else {
            format!(
                "phash:{}",
                cluster
                    .blob_ids
                    .iter()
                    .map(i64::to_string)
                    .collect::<Vec<_>>()
                    .join(",")
            )
        };
        let conflict = has_credit_conflict(&items);
        groups.push(NearDupGroup {
            group_key,
            items,
            blob_ids: cluster.blob_ids,
            distance: cluster.max_distance,
            exact_duplicate,
            suggested_best,
            has_credit_conflict: conflict,
        });
    }

    Ok(NearDupGroupsResult {
        threshold,
        include_low_var,
        total_groups,
        truncated,
        groups,
    })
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
/// - **クレジット競合ガード**：異なる非空 `item_credits` が 2 種類以上あるのに `credit_source_item_id` が
///   未指定（またはグループ外）の場合は `Conflict` で拒否し、暗黙の上書き・損失を絶対に許さない。
/// - タグとフォルダは `INSERT OR IGNORE` で `keep_item_id` へ非破壊マージする。
/// - ゴミ箱へ移すアイテムの M31a プロジェクト連携件数を返却値に記録する。
pub fn keep_best_trash_rest(
    conn: &Connection,
    keep_item_id: i64,
    trash_item_ids: &[i64],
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

    // 1. 全アイテムが存在し非ゴミ箱であることを確認
    let mut check_item = conn.prepare_cached("SELECT trashed_at FROM items WHERE id = ?1")?;
    for &id in &all_ids {
        let row: Option<Option<i64>> = check_item.query_row([id], |r| r.get(0)).optional()?;
        match row {
            None => {
                return Err(CoreError::Conflict(format!(
                    "アイテム {id} が見つかりません"
                )));
            }
            Some(Some(_)) => {
                return Err(CoreError::Conflict(format!(
                    "アイテム {id} はすでにゴミ箱に入っています"
                )));
            }
            Some(None) => {}
        }
    }
    drop(check_item);

    // 2. クレジット競合検査と確定適用
    if let Some(src) = credit_source_item_id
        && !all_ids.contains(&src)
    {
        return Err(CoreError::Conflict(
            "指定されたクレジット元のアイテムがグループに含まれていません".into(),
        ));
    }

    let mut credits_by_item: HashMap<i64, ItemCredit> = HashMap::new();
    let mut distinct_non_empty: Vec<ItemCredit> = Vec::new();
    for &id in &all_ids {
        let c = read_item_credit(conn, id)?;
        if !c.is_empty() && !distinct_non_empty.contains(&c) {
            distinct_non_empty.push(c.clone());
        }
        credits_by_item.insert(id, c);
    }

    let mut credit_changed = false;
    if distinct_non_empty.len() >= 2 {
        let Some(src) = credit_source_item_id else {
            return Err(CoreError::Conflict(
                "異なるクレジット情報を持つアイテムが含まれています。残すクレジット元を選択してください"
                    .into(),
            ));
        };
        let chosen = credits_by_item.get(&src).cloned().unwrap_or_default();
        let current = credits_by_item
            .get(&keep_item_id)
            .cloned()
            .unwrap_or_default();
        if chosen != current {
            write_item_credit(conn, keep_item_id, &chosen, now)?;
            credit_changed = true;
        }
    } else if distinct_non_empty.len() == 1 {
        let chosen = if let Some(src) = credit_source_item_id {
            credits_by_item.get(&src).cloned().unwrap_or_default()
        } else {
            distinct_non_empty[0].clone()
        };
        let current = credits_by_item
            .get(&keep_item_id)
            .cloned()
            .unwrap_or_default();
        if chosen != current {
            write_item_credit(conn, keep_item_id, &chosen, now)?;
            credit_changed = true;
        }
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
        let (item_a, _, _) = insert_blob_and_item(&conn, 1, "png", 1024, 1024, 5000, 3);
        let (item_b, _, _) = insert_blob_and_item(&conn, 2, "jpg", 512, 512, 1000, 5);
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

        // プロジェクト連携を item_b に追加
        let proj = add_project(&conn, "/tmp/m30-proj", ProjectEngine::Godot, Some("G"), 1).unwrap();
        conn.execute(
            "INSERT INTO project_sync_links
               (project_id, rel_path, item_id, ownership, expected_dest_hash, dest_ext, source_hash_at_sync, created_at, updated_at)
             VALUES (?1, 'art/icon.png', ?2, 'export', ?3, 'png', ?3, 1, 1)",
            params![proj, item_b, vec![2u8; 32]],
        )
        .unwrap();

        // 競合があるのに credit_source_item_id = None なら必ず Conflict
        let err = keep_best_trash_rest(&conn, item_a, &[item_b], None, 10).unwrap_err();
        assert!(matches!(err, CoreError::Conflict(_)), "{err:?}");
        // グループ外 ID も拒否
        let err2 = keep_best_trash_rest(&conn, item_a, &[item_b], Some(999), 10).unwrap_err();
        assert!(matches!(err2, CoreError::Conflict(_)), "{err2:?}");

        // ゴミ箱移動はまだ起きていない
        let trashed_b: Option<i64> = conn
            .query_row(
                "SELECT trashed_at FROM items WHERE id = ?1",
                [item_b],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(trashed_b, None);

        // 明示的に item_b のクレジットを選択して実行
        let res = keep_best_trash_rest(&conn, item_a, &[item_b], Some(item_b), 20).unwrap();
        assert_eq!(res.kept_item_id, item_a);
        assert_eq!(res.trashed_ids, vec![item_b]);
        assert_eq!(res.merged_tags, 1);
        assert_eq!(res.merged_folders, 1);
        assert_eq!(res.project_linked_trashed_count, 1);

        let kept_credit = get_credit(&conn, item_a).unwrap();
        assert_eq!(kept_credit.author.as_deref(), Some("Bob"));
        assert_eq!(kept_credit.license_id, Some(mit));

        // すでにゴミ箱にあるアイテムの再指定は Conflict
        let err3 = keep_best_trash_rest(&conn, item_a, &[item_b], Some(item_a), 30).unwrap_err();
        assert!(matches!(err3, CoreError::Conflict(_)));
    }

    #[test]
    fn dismiss_and_exact_duplicate_grouping_work() {
        let conn = test_conn();
        let (a1, b1, _) = insert_blob_and_item(&conn, 10, "png", 800, 600, 2000, 1);
        // items_blob_id_ai トリガは INSERT 時に hash から blob_id を引くため、
        // 既存データの共有 blob_id ケースは INSERT 後の UPDATE で再現する
        let (a2, _, _) = insert_blob_and_item(&conn, 11, "png", 800, 600, 2000, 4);
        conn.execute(
            "UPDATE items SET blob_id = ?1 WHERE id = ?2",
            params![b1, a2],
        )
        .unwrap();
        let (_, b2, _) = insert_blob_and_item(&conn, 20, "jpg", 400, 300, 500, 2);

        conn.execute(
            "INSERT INTO blob_phashes (blob_id, algo_ver, thumb_gen, dhash64, phash64, alpha_hash64, luma_var, flags, computed_at)
             VALUES (?1, 1, 'rev1:png:1:1', 123, 456, 0, 0.2, 0, 1),
                    (?2, 1, 'rev1:jpg:1:1', 123, 456, 0, 0.2, 0, 1)",
            params![b1, b2],
        )
        .unwrap();

        let res = find_groups(&conn, 6, false, 100).unwrap();
        assert_eq!(res.groups.len(), 1);
        assert_eq!(res.groups[0].items.len(), 3);
        assert_eq!(
            res.groups[0].suggested_best, a2,
            "同解像度・同形式では高評価を優先"
        );
        assert!(!res.groups[0].exact_duplicate);

        // 却下すると別 blob 同士は分離し、同一 blob の完全一致ペアだけ残る
        assert_eq!(dismiss(&conn, &[b2, b1], 5).unwrap(), 1);
        let res2 = find_groups(&conn, 6, false, 100).unwrap();
        assert_eq!(res2.groups.len(), 1);
        assert!(res2.groups[0].exact_duplicate);
        assert_eq!(res2.groups[0].items.len(), 2);
        let ids: Vec<i64> = res2.groups[0].items.iter().map(|i| i.item_id).collect();
        assert!(ids.contains(&a1) && ids.contains(&a2));
    }

    #[test]
    fn phash_job_hashes_s_thumb_skips_missing_and_recomputes_on_thumb_gen_change() {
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

        let (gen1, ph1): (String, i64) = lib
            .db()
            .read(|c| {
                Ok(c.query_row(
                    "SELECT thumb_gen, phash64 FROM blob_phashes WHERE blob_id = ?1",
                    [blob1],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?)
            })
            .unwrap();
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

        // thumb_rev と中身を変えて再実行すると再計算される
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
