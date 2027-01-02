//! プロジェクト同期の取り込み元ファイル保護ガード（`items.original_path` の純文字列＋`(dev, ino)` 別名照合）。
//!
//! 書き込みトランザクション内で FS syscall を一切呼ばずに保護を成立させるため、
//! ウォーターマーク照合・NFC＋ボリューム大小文字方針の純インメモリインデックス・サイズ/ID 絞り込み候補 `stat` を分離する。

use std::collections::{HashMap, HashSet};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use kura_fs_os::dirfd::is_case_insensitive_path;
use kura_fs_os::path_alias::{PathAliasIndex, clean_abs_path, paths_equal_with_case};
use rusqlite::{Connection, OptionalExtension};

use crate::db::Db;
use crate::error::{CoreError, Result};

fn nfc_path(path: &Path) -> PathBuf {
    path.to_str()
        .map(|s| PathBuf::from(crate::text::nfc(s)))
        .unwrap_or_else(|| path.to_path_buf())
}

/// `items` テーブルの変更検知用ウォーターマーク（書込トランザクション内は FS syscall なしで一致確認する）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ItemsWatermark {
    pub count: i64,
    pub max_id: i64,
    pub max_imported_at: i64,
}

/// `items` の件数・最大 ID・最新取込時刻をインデックス利用の純 SQL で取得する（FS syscall ゼロ）。
pub(crate) fn load_items_watermark(conn: &Connection) -> Result<ItemsWatermark> {
    let (count, max_id, max_imported_at): (i64, i64, i64) = conn
        .prepare_cached(
            "SELECT
               (SELECT COUNT(*) FROM items),
               COALESCE((SELECT MAX(id) FROM items), 0),
               COALESCE((SELECT MAX(imported_at) FROM items WHERE trashed_at IS NULL), 0)",
        )?
        .query_row([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
    Ok(ItemsWatermark {
        count,
        max_id,
        max_imported_at,
    })
}

/// 4,096 件バッチの内側ループ向け O(log N) ウォーターマーク（全件カウントせず PK・index 末尾のみ確認）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FastItemsWatermark {
    pub max_id: i64,
    pub max_imported_at: i64,
    pub tail_orig: Option<String>,
}

pub(crate) fn load_fast_items_watermark(conn: &Connection) -> Result<FastItemsWatermark> {
    let (max_id, max_imported_at, tail_orig): (i64, i64, Option<String>) = conn
        .prepare_cached(
            "SELECT
               COALESCE((SELECT MAX(id) FROM items), 0),
               COALESCE((SELECT MAX(imported_at) FROM items WHERE trashed_at IS NULL), 0),
               (SELECT original_path FROM items ORDER BY id DESC LIMIT 1)",
        )?
        .query_row([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
    Ok(FastItemsWatermark {
        max_id,
        max_imported_at,
        tail_orig,
    })
}

#[cfg(test)]
thread_local! {
    static IMPORT_GUARD_STAT_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn reset_import_guard_stat_calls() {
    IMPORT_GUARD_STAT_CALLS.with(|c| c.set(0));
}

#[cfg(test)]
pub(crate) fn import_guard_stat_calls() -> usize {
    IMPORT_GUARD_STAT_CALLS.with(|c| c.get())
}

/// 対象プロジェクト配下の `items.original_path` のみを純インメモリ文字列照合する O(1) インデックス。
/// 構築・照合ともに **FS syscall を一切呼ばない**（OS 別名規則は `kura_fs_os::path_alias::PathAliasIndex` へ委譲）。
pub(crate) struct ImportSourcePathIndex(PathAliasIndex);

impl ImportSourcePathIndex {
    pub(crate) fn load_for_root(conn: &Connection, root: &Path) -> Result<Self> {
        Self::load_for_root_with_case(conn, root, is_case_insensitive_path(root))
    }

    /// `items.original_path` から `root` 配下に該当する文字列だけを O(1) 照合セットへ読み込む（FS syscall ゼロ・NFC 正規化済）。
    pub(crate) fn load_for_root_with_case(
        conn: &Connection,
        root: &Path,
        case_insensitive: bool,
    ) -> Result<Self> {
        let mut idx = PathAliasIndex::new_with_case(&nfc_path(root), case_insensitive);
        let mut stmt = conn.prepare_cached(
            "SELECT original_path
               FROM items
              WHERE original_path IS NOT NULL AND original_path != ''",
        )?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        for row in rows {
            idx.insert_if_relevant(&crate::text::nfc(&row?));
        }
        Ok(Self(idx))
    }

    /// プロジェクト相対パス `rel_path` が純文字列照合で取り込み元と一致するか（O(1)、FS syscall ゼロ・NFC 正規化済）。
    pub(crate) fn matches_rel(&self, rel_path: &str) -> bool {
        self.0.matches_rel(&crate::text::nfc(rel_path))
    }

    fn insert_if_relevant(&mut self, raw: &str) {
        self.0.insert_if_relevant(&crate::text::nfc(raw));
    }
}

/// 対象ファイルの `size_bytes`（`idx_items_size` インデックス利用）および対象 `item_id`（主キー利用）で
/// `(dev, ino)` / シンボリックリンク別名照合が必要な少数の `items.original_path` 候補だけを SQL で抽出する。
pub(crate) fn load_alias_candidates(
    conn: &Connection,
    sizes: &[i64],
    item_ids: &[i64],
) -> Result<Vec<String>> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    if !sizes.is_empty() {
        let mut seen_sizes = HashSet::with_capacity(sizes.len());
        let mut stmt = conn.prepare_cached(
            "SELECT DISTINCT original_path
               FROM items
              WHERE size_bytes = ?1
                AND original_path IS NOT NULL
                AND original_path != ''",
        )?;
        for &size in sizes {
            if !seen_sizes.insert(size) {
                continue;
            }
            let rows = stmt.query_map([size], |r| r.get::<_, String>(0))?;
            for row in rows {
                let p = row?;
                if seen.insert(p.clone()) {
                    out.push(p);
                }
            }
        }
    }

    if !item_ids.is_empty() {
        let mut seen_ids = HashSet::with_capacity(item_ids.len());
        let mut stmt = conn.prepare_cached(
            "SELECT original_path
               FROM items
              WHERE id = ?1
                AND original_path IS NOT NULL
                AND original_path != ''",
        )?;
        for &id in item_ids {
            if !seen_ids.insert(id) {
                continue;
            }
            if let Some(p) = stmt.query_row([id], |r| r.get::<_, String>(0)).optional()?
                && seen.insert(p.clone())
            {
                out.push(p);
            }
        }
    }

    Ok(out)
}

/// 候補 `original_path` 1 件の実体 `(dev, ino)` と正規化パス（DB 書込ロック外でのみ取得する）。
#[derive(Debug, Clone, Default)]
pub(crate) struct CandidateStat {
    dev_inos: Vec<(u64, u64)>,
    canon_paths: Vec<PathBuf>,
}

impl CandidateStat {
    pub(crate) fn matches(
        &self,
        root: &Path,
        rel_path: &str,
        target_dev_ino: Option<(u64, u64)>,
        case_insensitive: bool,
    ) -> bool {
        if let Some(id) = target_dev_ino
            && self.dev_inos.contains(&id)
        {
            return true;
        }
        let target_abs = nfc_path(
            &rel_path
                .split('/')
                .fold(clean_abs_path(root), |p, seg| p.join(seg)),
        );
        self.canon_paths
            .iter()
            .any(|cp| paths_equal_with_case(&nfc_path(cp), &target_abs, case_insensitive))
    }
}

/// DB 書込ロックの**外**で、SQL で絞り込んだ少数の `original_path` 候補だけを `stat` する。
pub(crate) fn stat_candidate_path(raw: &str) -> CandidateStat {
    #[cfg(test)]
    IMPORT_GUARD_STAT_CALLS.with(|c| c.set(c.get().saturating_add(1)));

    let mut out = CandidateStat::default();
    if raw.is_empty() {
        return out;
    }
    let p = Path::new(raw);
    if let Ok(meta) = std::fs::metadata(p) {
        out.dev_inos.push((meta.dev(), meta.ino()));
        if let Ok(canon) = std::fs::canonicalize(p) {
            out.canon_paths.push(canon);
        }
    }
    if let Ok(smeta) = std::fs::symlink_metadata(p) {
        let id = (smeta.dev(), smeta.ino());
        if !out.dev_inos.contains(&id) {
            out.dev_inos.push(id);
        }
    }
    if let (Some(parent), Some(name)) = (p.parent(), p.file_name())
        && let Ok(canon_parent) = std::fs::canonicalize(parent)
    {
        let joined = canon_parent.join(name);
        if !out.canon_paths.contains(&joined) {
            out.canon_paths.push(joined);
        }
    }
    out
}

/// 絞り込んだ候補群（`candidates`）のうち、いずれかが対象ファイルの実体 `(dev, ino)` または正規化パスと一致するか。
/// 必ず DB 書込ロック外で呼び出すこと。
pub(crate) fn candidates_match_target(
    candidates: &[String],
    root: &Path,
    rel_path: &str,
    target_dev_ino: Option<(u64, u64)>,
    stat_cache: &mut HashMap<String, CandidateStat>,
    is_canceled: &dyn Fn() -> bool,
) -> Result<bool> {
    let case_insensitive = is_case_insensitive_path(root);
    for (idx, cand) in candidates.iter().enumerate() {
        if idx % 64 == 0 && is_canceled() {
            return Err(CoreError::Canceled);
        }
        let st = stat_cache
            .entry(cand.clone())
            .or_insert_with(|| stat_candidate_path(cand));
        if st.matches(root, rel_path, target_dev_ino, case_insensitive) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// 4,096 件規模の再同期バッチ全体で使い回す取り込み元保護ガード（必ず DB 書込ロック外で使う）。
pub(crate) struct BatchImportSourceGuard {
    root: PathBuf,
    case_insensitive: bool,
    watermark: FastItemsWatermark,
    path_index: ImportSourcePathIndex,
    size_candidates: HashMap<i64, Vec<String>>,
    item_candidates: HashMap<i64, Option<String>>,
    stat_cache: HashMap<String, CandidateStat>,
}

impl BatchImportSourceGuard {
    pub(crate) fn load(db: &Db, root: &Path) -> Result<Self> {
        let root_buf = clean_abs_path(root);
        let case_insensitive = is_case_insensitive_path(&root_buf);
        let root_for_read = root_buf.clone();
        let (watermark, path_index) = db.read(move |conn| {
            let wm = load_fast_items_watermark(conn)?;
            let idx = ImportSourcePathIndex::load_for_root_with_case(
                conn,
                &root_for_read,
                case_insensitive,
            )?;
            Ok((wm, idx))
        })?;
        Ok(Self {
            root: root_buf,
            case_insensitive,
            watermark,
            path_index,
            size_candidates: HashMap::new(),
            item_candidates: HashMap::new(),
            stat_cache: HashMap::new(),
        })
    }

    fn refresh_if_changed(&mut self, db: &Db) -> Result<()> {
        let now_wm = db.read(load_fast_items_watermark)?;
        if now_wm == self.watermark {
            return Ok(());
        }
        if now_wm.max_id > self.watermark.max_id
            && now_wm.max_imported_at >= self.watermark.max_imported_at
        {
            let prev_max = self.watermark.max_id;
            let new_paths = db.read(move |conn| {
                let mut stmt = conn.prepare_cached(
                    "SELECT original_path
                       FROM items
                      WHERE id > ?1
                        AND original_path IS NOT NULL
                        AND original_path != ''",
                )?;
                let rows = stmt.query_map([prev_max], |r| r.get::<_, String>(0))?;
                let mut out = Vec::new();
                for row in rows {
                    out.push(row?);
                }
                Ok(out)
            })?;
            for p in &new_paths {
                self.path_index.insert_if_relevant(p);
            }
            self.size_candidates.clear();
            self.item_candidates.clear();
            self.watermark = now_wm;
        } else {
            let root_for_read = self.root.clone();
            let ci = self.case_insensitive;
            let idx = db.read(move |conn| {
                ImportSourcePathIndex::load_for_root_with_case(conn, &root_for_read, ci)
            })?;
            self.path_index = idx;
            self.size_candidates.clear();
            self.item_candidates.clear();
            self.stat_cache.clear();
            self.watermark = now_wm;
        }
        Ok(())
    }

    /// 対象 1 件が取り込み元（`items.original_path` の文字列一致または `(dev, ino)`・symlink 別名）に該当するか判定する。
    pub(crate) fn matches_target(
        &mut self,
        db: &Db,
        rel_path: &str,
        item_id: i64,
        target_disk: Option<((u64, u64), u64)>,
        extra_size_hint: Option<u64>,
        fresh_stat: bool,
    ) -> Result<bool> {
        self.refresh_if_changed(db)?;
        if self.path_index.matches_rel(rel_path) {
            return Ok(true);
        }

        let mut needed_sizes = Vec::new();
        if let Some((_, sz)) = target_disk {
            let sz_i = i64::try_from(sz).unwrap_or(i64::MAX);
            if !self.size_candidates.contains_key(&sz_i) {
                needed_sizes.push(sz_i);
            }
        }
        if let Some(hint) = extra_size_hint {
            let hint_i = i64::try_from(hint).unwrap_or(i64::MAX);
            if !self.size_candidates.contains_key(&hint_i) && !needed_sizes.contains(&hint_i) {
                needed_sizes.push(hint_i);
            }
        }
        let need_item = !self.item_candidates.contains_key(&item_id);

        if !needed_sizes.is_empty() || need_item {
            let sizes_q = needed_sizes.clone();
            let (fetched_sizes, fetched_item) = db.read(move |conn| {
                let mut by_size = Vec::with_capacity(sizes_q.len());
                if !sizes_q.is_empty() {
                    let mut stmt = conn.prepare_cached(
                        "SELECT DISTINCT original_path
                           FROM items
                          WHERE size_bytes = ?1
                            AND original_path IS NOT NULL
                            AND original_path != ''",
                    )?;
                    for s in sizes_q {
                        let rows = stmt.query_map([s], |r| r.get::<_, String>(0))?;
                        let mut paths = Vec::new();
                        for r in rows {
                            paths.push(r?);
                        }
                        by_size.push((s, paths));
                    }
                }
                let item_orig = if need_item {
                    conn.prepare_cached(
                        "SELECT original_path
                           FROM items
                          WHERE id = ?1
                            AND original_path IS NOT NULL
                            AND original_path != ''",
                    )?
                    .query_row([item_id], |r| r.get::<_, String>(0))
                    .optional()?
                } else {
                    None
                };
                Ok((by_size, item_orig))
            })?;
            for (s, paths) in fetched_sizes {
                self.size_candidates.insert(s, paths);
            }
            if need_item {
                self.item_candidates.insert(item_id, fetched_item);
            }
        }

        let mut candidates: Vec<String> = Vec::new();
        let mut seen = HashSet::new();
        if let Some(Some(p)) = self.item_candidates.get(&item_id)
            && seen.insert(p.clone())
        {
            candidates.push(p.clone());
        }
        if let Some((_, sz)) = target_disk {
            let sz_i = i64::try_from(sz).unwrap_or(i64::MAX);
            if let Some(paths) = self.size_candidates.get(&sz_i) {
                for p in paths {
                    if seen.insert(p.clone()) {
                        candidates.push(p.clone());
                    }
                }
            }
        }
        if let Some(hint) = extra_size_hint {
            let hint_i = i64::try_from(hint).unwrap_or(i64::MAX);
            if let Some(paths) = self.size_candidates.get(&hint_i) {
                for p in paths {
                    if seen.insert(p.clone()) {
                        candidates.push(p.clone());
                    }
                }
            }
        }

        let target_dev_ino = target_disk.map(|(di, _)| di);
        for cand in &candidates {
            let matched = if fresh_stat {
                let s = stat_candidate_path(cand);
                let hit = s.matches(&self.root, rel_path, target_dev_ino, self.case_insensitive);
                self.stat_cache.insert(cand.clone(), s);
                hit
            } else {
                self.stat_cache
                    .entry(cand.clone())
                    .or_insert_with(|| stat_candidate_path(cand))
                    .matches(&self.root, rel_path, target_dev_ino, self.case_insensitive)
            };
            if matched {
                return Ok(true);
            }
        }

        Ok(false)
    }
}
