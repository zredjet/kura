//! 10 万件規模向け Multi-Index Hashing（MIH）検索索引（M30。ADR-285）。
//!
//! - 比較に使うホット構造体 [`Entry`] は厳密に 32 バイト（64 B キャッシュラインに 2 件収まる）。
//!   `blob_id: i64` は並列配列 `blob_ids: Vec<i64>` に保持することで、6 項目すべてで 40 B に膨らむのを防ぎつつ
//!   `i64` の精度を一切失わない。
//! - 64 ビット `phash64` を 4 つの 16 ビットバンド（`0..16`・`16..32`・`32..48`・`48..64`）に分割し、
//!   フラット CSR 配列（`offsets: [u32; 65_537]` ＋ `indices: Vec<u32>`）に格納する。
//! - 一般化鳩の巣原理：しきい値 `r ∈ 0..=10` に対し、4 バンドの探索半径 `(d_0, d_1, d_2, d_3)` を
//!   `∑ (d_k + 1) > r` を満たす最小構成に選ぶ（例：`r=4 → (1,0,0,0)`、`r=6 → (1,1,1,0)`、`r=8 → (2,1,1,1)`、
//!   `r=10 → (2,2,2,1)`）。`hamming(a.phash64, b.phash64) <= r` となる任意のペアは必ず少なくとも 1 バンドで
//!   距離 `<= d_k` に落ちるため、総当たり `O(N²)` に対して再現率 100%（取りこぼしゼロ）が数学的に保証される。
//! - ペア検証条件：
//!   - `hamming(a.phash64, b.phash64) <= threshold`
//!   - `hamming(a.dhash64, b.dhash64) <= dhash_limit(threshold)`（既定 `threshold + 4`）
//!   - `(a.flags | b.flags) & FLAG_HAS_ALPHA != 0` のとき
//!     `hamming(a.alpha_hash64, b.alpha_hash64) <= alpha_limit(threshold)`（既定 `threshold + 4`）
//!     → RGB が同じ `#FFFFFF` の透過 UI アイコンでも別シルエットを誤統合しない。
//!   - `include_low_var == false` のときは `FLAG_LOW_VAR` エントリを除外。
//!   - `dismissed` に登録済みの `(min(blob_a, blob_b), max(blob_a, blob_b))` ペアを除外。

use std::collections::{HashMap, HashSet};

use kura_engine::analysis::image::perceptual::{FLAG_HAS_ALPHA, FLAG_LOW_VAR, hamming};

/// 探索しきい値の最大値（`0..=10`）。
pub const MAX_THRESHOLD: u32 = 10;
/// 既定しきい値（標準）。
pub const DEFAULT_THRESHOLD: u32 = 6;

const BANDS: usize = 4;
const BAND_BUCKETS: usize = 1 << 16;

/// 比較用のコンパクトエントリ（厳密に 32 バイト）。
#[derive(Debug, Clone, Copy, PartialEq)]
#[repr(C)]
pub struct Entry {
    pub dhash64: u64,
    pub phash64: u64,
    pub alpha_hash64: u64,
    pub luma_var: f32,
    pub flags: u32,
}

/// `dhash64` の補助しきい値（切り抜き・再圧縮を許容しつつ誤検出を抑える）。
#[inline]
pub fn dhash_limit(threshold: u32) -> u32 {
    threshold.saturating_add(4)
}

/// `alpha_hash64` の補助しきい値（透過アイコンの別シルエット誤統合を遮断）。
#[inline]
pub fn alpha_limit(threshold: u32) -> u32 {
    threshold.saturating_add(4)
}

/// 4 バンドの探索半径 `(d_0, d_1, d_2, d_3)`。`∑(d_k + 1) > r` を満たす最小値。
fn band_radii(threshold: u32) -> [u8; BANDS] {
    let r = threshold.min(MAX_THRESHOLD);
    let base = r / (BANDS as u32);
    let rem = r % (BANDS as u32);
    // sum(d_k) = r - (BANDS - 1) になるまで最小値に配ると sum(d_k + 1) = r + 1 > r
    let mut out = [0u8; BANDS];
    let needed = r.saturating_sub(BANDS as u32 - 1);
    let _ = (base, rem);
    let mut left = needed;
    while left > 0 {
        // 小さいバンドへ均等に配る
        let mut min_idx = 0;
        for i in 1..BANDS {
            if out[i] < out[min_idx] {
                min_idx = i;
            }
        }
        out[min_idx] += 1;
        left -= 1;
    }
    out
}

#[inline]
fn band_slice(phash: u64, band: usize) -> u16 {
    ((phash >> (band * 16)) & 0xFFFF) as u16
}

/// 16 ビット値に対し、ハミング距離 `<= max_dist`（`0..=2`）の全近傍値を `f` に渡す。
#[inline]
fn for_each_neighbor(key: u16, max_dist: u8, mut f: impl FnMut(u16)) {
    f(key);
    if max_dist >= 1 {
        for b1 in 0..16 {
            f(key ^ (1u16 << b1));
        }
    }
    if max_dist >= 2 {
        for b1 in 0..16 {
            let k1 = key ^ (1u16 << b1);
            for b2 in (b1 + 1)..16 {
                f(k1 ^ (1u16 << b2));
            }
        }
    }
}

/// Union-Find（経路圧縮＋ランク統合）。
struct DisjointSet {
    parent: Vec<u32>,
    rank: Vec<u8>,
}

impl DisjointSet {
    fn new(len: usize) -> Self {
        Self {
            parent: (0..len as u32).collect(),
            rank: vec![0; len],
        }
    }

    fn find(&mut self, mut x: u32) -> u32 {
        let mut root = x;
        while self.parent[root as usize] != root {
            root = self.parent[root as usize];
        }
        while self.parent[x as usize] != root {
            let next = self.parent[x as usize];
            self.parent[x as usize] = root;
            x = next;
        }
        root
    }

    fn union(&mut self, a: u32, b: u32) {
        let ra = self.find(a);
        let rb = self.find(b);
        if ra == rb {
            return;
        }
        if self.rank[ra as usize] < self.rank[rb as usize] {
            self.parent[ra as usize] = rb;
        } else if self.rank[ra as usize] > self.rank[rb as usize] {
            self.parent[rb as usize] = ra;
        } else {
            self.parent[rb as usize] = ra;
            self.rank[ra as usize] += 1;
        }
    }
}

/// 1 バンド分のフラット CSR バケット表。
struct CsrBand {
    offsets: Vec<u32>,
    indices: Vec<u32>,
}

impl CsrBand {
    fn build(entries: &[Entry], band: usize) -> Self {
        let mut counts = vec![0u32; BAND_BUCKETS];
        for e in entries {
            let bucket = usize::from(band_slice(e.phash64, band));
            counts[bucket] += 1;
        }
        let mut offsets = vec![0u32; BAND_BUCKETS + 1];
        let mut acc = 0u32;
        for b in 0..BAND_BUCKETS {
            offsets[b] = acc;
            acc += counts[b];
        }
        offsets[BAND_BUCKETS] = acc;
        let mut cursor = offsets[..BAND_BUCKETS].to_vec();
        let mut indices = vec![0u32; entries.len()];
        for (i, e) in entries.iter().enumerate() {
            let bucket = usize::from(band_slice(e.phash64, band));
            let pos = cursor[bucket] as usize;
            indices[pos] = i as u32;
            cursor[bucket] += 1;
        }
        Self { offsets, indices }
    }

    #[inline]
    fn bucket(&self, key: u16) -> &[u32] {
        let b = usize::from(key);
        let start = self.offsets[b] as usize;
        let end = self.offsets[b + 1] as usize;
        &self.indices[start..end]
    }
}

/// `blob_id` 並列配列＋コンパクト `Entry` 配列の MIH 検索索引。
pub struct MihIndex {
    pub blob_ids: Vec<i64>,
    pub entries: Vec<Entry>,
    bands: [CsrBand; BANDS],
}

/// ペア 1 組の一致結果（`blob_a < blob_b`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct MatchedPair {
    pub blob_a: i64,
    pub blob_b: i64,
    pub distance: u32,
}

/// `a` と `b` が知覚一致条件を満たすか判定し、満たせば `phash` ハミング距離を返す。
#[inline]
pub fn match_entries(a: &Entry, b: &Entry, threshold: u32) -> Option<u32> {
    let pd = hamming(a.phash64, b.phash64);
    if pd > threshold {
        return None;
    }
    if hamming(a.dhash64, b.dhash64) > dhash_limit(threshold) {
        return None;
    }
    if (a.flags | b.flags) & FLAG_HAS_ALPHA != 0
        && hamming(a.alpha_hash64, b.alpha_hash64) > alpha_limit(threshold)
    {
        return None;
    }
    Some(pd)
}

/// 正規化した却下ペアキー `(min, max)`。
#[inline]
pub fn pair_key(a: i64, b: i64) -> (i64, i64) {
    if a < b { (a, b) } else { (b, a) }
}

/// 連結成分クラスタ（`blob_ids` は昇順、`max_distance` は成分内ペアの最大 `phash` 距離）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlobCluster {
    pub blob_ids: Vec<i64>,
    pub max_distance: u32,
    /// 切詰め前の実クラスタ件数。
    pub total_blob_count: usize,
    /// `max_cluster_blobs` により切詰められたか。
    pub truncated_blobs: bool,
}

impl MihIndex {
    /// `include_low_var == false` のときは `FLAG_LOW_VAR` を索引から除外して構築する。
    pub fn build(rows: impl IntoIterator<Item = (i64, Entry)>, include_low_var: bool) -> Self {
        let mut blob_ids = Vec::new();
        let mut entries = Vec::new();
        for (blob_id, entry) in rows {
            if !include_low_var && (entry.flags & FLAG_LOW_VAR) != 0 {
                continue;
            }
            blob_ids.push(blob_id);
            entries.push(entry);
        }
        let bands = [
            CsrBand::build(&entries, 0),
            CsrBand::build(&entries, 1),
            CsrBand::build(&entries, 2),
            CsrBand::build(&entries, 3),
        ];
        Self {
            blob_ids,
            entries,
            bands,
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 再現率 100% で全一致ペアを返す（`dismissed` は除外）。
    ///
    /// 主に厳密検証テストや小さい結果セットの確認用。クラスタリング本体は [`Self::clusters`] を使う。
    pub fn find_pairs(&self, threshold: u32, dismissed: &HashSet<(i64, i64)>) -> Vec<MatchedPair> {
        let r = threshold.min(MAX_THRESHOLD);
        let radii = band_radii(r);
        let mut seen = HashSet::<(u32, u32)>::new();
        let mut pairs = Vec::new();

        for i in 0..self.entries.len() {
            let a = &self.entries[i];
            let blob_a = self.blob_ids[i];
            for (band, &radius) in radii.iter().enumerate() {
                let key = band_slice(a.phash64, band);
                for_each_neighbor(key, radius, |probe| {
                    for &j_u32 in self.bands[band].bucket(probe) {
                        let j = j_u32 as usize;
                        if j <= i {
                            continue;
                        }
                        if let Some(dist) = match_entries(a, &self.entries[j], r) {
                            let blob_b = self.blob_ids[j];
                            let pk = pair_key(blob_a, blob_b);
                            if dismissed.contains(&pk) {
                                continue;
                            }
                            if seen.insert((i as u32, j_u32)) {
                                pairs.push(MatchedPair {
                                    blob_a: pk.0,
                                    blob_b: pk.1,
                                    distance: dist,
                                });
                            }
                        }
                    }
                });
            }
        }
        pairs.sort();
        pairs
    }

    /// 一致ペアを Union-Find で連結成分へまとめ、最小 `blob_id` 順で返す。
    ///
    /// - 却下ペアに含まれない（`dismissed_blobs` 外の）完全同一 `(phash64, dhash64, alpha_hash64, flags & FLAG_HAS_ALPHA)`
    ///   エントリは、`dismissed` が非空でも O(N) で代表要素へ統合し二乗爆発を防ぐ。
    /// - 却下ペアの端点を含む成分同士の統合前には推移的却下違反（両成分にまたがる `dismissed` ペアの有無）を検査し、
    ///   違反する統合はスキップして `{A, B, C}` のような再浮上を防ぐ。
    pub fn clusters(
        &self,
        threshold: u32,
        dismissed: &HashSet<(i64, i64)>,
        max_cluster_blobs: usize,
    ) -> Vec<BlobCluster> {
        let r = threshold.min(MAX_THRESHOLD);
        let n = self.entries.len();
        if n < 2 {
            return Vec::new();
        }
        let radii = band_radii(r);
        let mut dsu = DisjointSet::new(n);
        let mut comp_max_dist = vec![0u32; n];

        let mut dismissed_blobs = HashSet::new();
        for &(a, b) in dismissed {
            dismissed_blobs.insert(a);
            dismissed_blobs.insert(b);
        }

        // 各成分に含まれる dismissed_blobs 要素のみを保持（通常ほとんどの成分は空）
        let mut comp_dismissed: Vec<Vec<i64>> = (0..n)
            .map(|i| {
                let bid = self.blob_ids[i];
                if dismissed_blobs.contains(&bid) {
                    vec![bid]
                } else {
                    Vec::new()
                }
            })
            .collect();

        // dismissed_blobs に含まれない完全同一ハッシュは、却下ありでも常に O(N) で代表要素へ折りたたむ
        let mut exact_skip = vec![false; n];
        let mut first_exact = HashMap::<(u64, u64, u64, u32), u32>::new();
        for (i, e) in self.entries.iter().enumerate() {
            if dismissed_blobs.contains(&self.blob_ids[i]) {
                continue;
            }
            let sig = (
                e.phash64,
                e.dhash64,
                e.alpha_hash64,
                e.flags & FLAG_HAS_ALPHA,
            );
            if let Some(&rep) = first_exact.get(&sig) {
                dsu.union(rep, i as u32);
                exact_skip[i] = true;
            } else {
                first_exact.insert(sig, i as u32);
            }
        }

        let mut rejected_root_pairs = HashSet::<(usize, usize)>::new();
        for i in 0..n {
            if exact_skip[i] {
                continue;
            }
            let a = &self.entries[i];
            let blob_a = self.blob_ids[i];
            for (band, &radius) in radii.iter().enumerate() {
                let key = band_slice(a.phash64, band);
                for_each_neighbor(key, radius, |probe| {
                    for &j_u32 in self.bands[band].bucket(probe) {
                        let j = j_u32 as usize;
                        if j <= i || exact_skip[j] {
                            continue;
                        }
                        let Some(dist) = match_entries(a, &self.entries[j], r) else {
                            continue;
                        };
                        let blob_b = self.blob_ids[j];
                        if !dismissed.is_empty() && dismissed.contains(&pair_key(blob_a, blob_b)) {
                            continue;
                        }
                        let ra = dsu.find(i as u32) as usize;
                        let rb = dsu.find(j_u32) as usize;
                        if ra == rb {
                            continue;
                        }
                        // 推移的却下ペア検査：統合で両成分間に却下ペアが生じるなら合体をスキップ（拒否済みルート対をメモ化）
                        if !comp_dismissed[ra].is_empty() && !comp_dismissed[rb].is_empty() {
                            let rpair = (ra.min(rb), ra.max(rb));
                            if rejected_root_pairs.contains(&rpair) {
                                continue;
                            }
                            let conflicts = comp_dismissed[ra].iter().any(|&xa| {
                                comp_dismissed[rb]
                                    .iter()
                                    .any(|&xb| dismissed.contains(&pair_key(xa, xb)))
                            });
                            if conflicts {
                                rejected_root_pairs.insert(rpair);
                                continue;
                            }
                        }
                        let prev = comp_max_dist[ra].max(comp_max_dist[rb]).max(dist);
                        let mut da = std::mem::take(&mut comp_dismissed[ra]);
                        let mut db = std::mem::take(&mut comp_dismissed[rb]);
                        dsu.union(ra as u32, rb as u32);
                        let nr = dsu.find(ra as u32) as usize;
                        comp_max_dist[nr] = prev;
                        if !da.is_empty() || !db.is_empty() {
                            if da.len() < db.len() {
                                db.extend(da);
                                comp_dismissed[nr] = db;
                            } else {
                                da.extend(db);
                                comp_dismissed[nr] = da;
                            }
                        }
                    }
                });
            }
        }

        let mut groups = HashMap::<u32, Vec<usize>>::new();
        for i in 0..n {
            let root = dsu.find(i as u32);
            groups.entry(root).or_default().push(i);
        }

        let mut out = Vec::new();
        for (root, members) in groups {
            if members.len() < 2 {
                continue;
            }
            let mut blob_ids: Vec<i64> = members.iter().map(|&idx| self.blob_ids[idx]).collect();
            blob_ids.sort_unstable();
            let total_blob_count = blob_ids.len();
            let truncated_blobs = max_cluster_blobs > 0 && total_blob_count > max_cluster_blobs;
            if truncated_blobs {
                blob_ids.truncate(max_cluster_blobs);
            }
            out.push(BlobCluster {
                blob_ids,
                max_distance: comp_max_dist[root as usize],
                total_blob_count,
                truncated_blobs,
            });
        }
        out.sort_by(|a, b| {
            a.max_distance
                .cmp(&b.max_distance)
                .then(a.blob_ids[0].cmp(&b.blob_ids[0]))
        });
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::size_of;
    use std::time::Instant;

    #[test]
    fn entry_is_exactly_32_bytes() {
        assert_eq!(size_of::<Entry>(), 32);
    }

    #[test]
    fn mih_matches_brute_force_exactly_for_all_radii_0_to_10() {
        // 決定的な擬似乱数でベース＋近い変種＋透過アイコン＋低分散を生成
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = || {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            seed
        };

        let mut rows = Vec::new();
        let mut id = 1i64;
        for _ in 0..80 {
            let p = next();
            let d = next();
            let a = next();
            rows.push((
                id,
                Entry {
                    dhash64: d,
                    phash64: p,
                    alpha_hash64: a,
                    luma_var: 0.05,
                    flags: 0,
                },
            ));
            id += 1;
            // 0..=10 ビット反転の変種を追加
            for flips in [1u32, 3, 5, 7, 10] {
                let mut p2 = p;
                let mut d2 = d;
                for k in 0..flips {
                    p2 ^= 1u64 << ((k * 7 + (id as u32)) % 64);
                    if k < 4 {
                        d2 ^= 1u64 << ((k * 11) % 64);
                    }
                }
                rows.push((
                    id,
                    Entry {
                        dhash64: d2,
                        phash64: p2,
                        alpha_hash64: a,
                        luma_var: 0.05,
                        flags: 0,
                    },
                ));
                id += 1;
            }
        }
        // 低分散エントリ（除外されるべき）
        rows.push((
            id,
            Entry {
                dhash64: 0,
                phash64: 0,
                alpha_hash64: 0,
                luma_var: 0.0,
                flags: FLAG_LOW_VAR,
            },
        ));
        rows.push((
            id + 1,
            Entry {
                dhash64: 0,
                phash64: 0,
                alpha_hash64: 0,
                luma_var: 0.0,
                flags: FLAG_LOW_VAR,
            },
        ));

        let dismissed = HashSet::from([pair_key(1, 2)]);
        let index = MihIndex::build(rows.clone(), false);

        for threshold in 0..=MAX_THRESHOLD {
            let got = index.find_pairs(threshold, &dismissed);
            // 総当たり O(N²)
            let mut want = Vec::new();
            let active: Vec<_> = rows
                .iter()
                .filter(|(_, e)| (e.flags & FLAG_LOW_VAR) == 0)
                .collect();
            for i in 0..active.len() {
                for j in (i + 1)..active.len() {
                    if let Some(dist) = match_entries(&active[i].1, &active[j].1, threshold) {
                        let pk = pair_key(active[i].0, active[j].0);
                        if !dismissed.contains(&pk) {
                            want.push(MatchedPair {
                                blob_a: pk.0,
                                blob_b: pk.1,
                                distance: dist,
                            });
                        }
                    }
                }
            }
            want.sort();
            assert_eq!(got, want, "threshold={threshold} で総当たりと一致しない");
        }
    }

    #[test]
    fn alpha_hash_prevents_grouping_distinct_transparent_white_icons() {
        let icon_a = Entry {
            dhash64: 0,
            phash64: 0,
            alpha_hash64: 0x0000_0000_FFFF_FFFF,
            luma_var: 0.0,
            flags: FLAG_HAS_ALPHA | FLAG_LOW_VAR,
        };
        let icon_b = Entry {
            dhash64: 0,
            phash64: 0,
            alpha_hash64: 0xFFFF_FFFF_0000_0000,
            luma_var: 0.0,
            flags: FLAG_HAS_ALPHA | FLAG_LOW_VAR,
        };
        let index = MihIndex::build([(1, icon_a), (2, icon_b)], true);
        assert!(index.clusters(6, &HashSet::new(), 50).is_empty());
        // 片方だけ透過でも保護が働く
        let opaque = Entry {
            flags: FLAG_LOW_VAR,
            ..icon_b
        };
        let index2 = MihIndex::build([(1, icon_a), (2, opaque)], true);
        assert!(index2.clusters(6, &HashSet::new(), 50).is_empty());
    }

    #[test]
    fn handles_100k_entries_accurately_and_quickly() {
        const N: usize = 100_000;
        let mut seed = 0x1234_5678_9abc_def0u64;
        let mut next = || {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            seed
        };
        let mut rows = Vec::with_capacity(N);
        for i in 0..N {
            rows.push((
                (i + 1) as i64,
                Entry {
                    dhash64: next(),
                    phash64: next(),
                    alpha_hash64: 0,
                    luma_var: 0.05,
                    flags: 0,
                },
            ));
        }
        // 5 組の既知の近傍ペアを注入（ハミング距離 4・dhash 距離 3）
        for k in 0..5 {
            let base_idx = k * 1000;
            let twin_idx = 50_000 + k * 1000;
            let base = rows[base_idx].1;
            rows[twin_idx].1 = Entry {
                phash64: base.phash64 ^ 0x0001_0001_0001_0001,
                dhash64: base.dhash64 ^ 0x0000_0000_0000_0007,
                ..base
            };
        }

        let started = Instant::now();
        let index = MihIndex::build(rows, false);
        let clusters = index.clusters(6, &HashSet::new(), 50);
        let elapsed = started.elapsed();

        assert!(
            clusters.len() >= 5,
            "注入した 5 組がすべて検出されるべき: {clusters:?}"
        );
        for k in 0..5 {
            let a = (k * 1000 + 1) as i64;
            let b = (50_000 + k * 1000 + 1) as i64;
            assert!(
                clusters
                    .iter()
                    .any(|c| c.blob_ids.contains(&a) && c.blob_ids.contains(&b)),
                "ペア ({a}, {b}) が見つからない"
            );
        }
        assert!(
            elapsed.as_secs() < 15,
            "100k MIH 検索が遅すぎる: {elapsed:?}"
        );
    }

    #[test]
    fn identical_low_var_blobs_cluster_in_linear_time_with_dismissed_pair() {
        let mut rows = Vec::with_capacity(10_002);
        for i in 0..10_000 {
            rows.push((
                (i + 1) as i64,
                Entry {
                    dhash64: 0,
                    phash64: 0,
                    alpha_hash64: 0,
                    luma_var: 0.0,
                    flags: FLAG_LOW_VAR,
                },
            ));
        }
        // 無関係な 1 組だけ却下があっても 10,000 件の同一ハッシュは O(N) のまま高速統合される
        rows.push((
            20_001,
            Entry {
                dhash64: u64::MAX,
                phash64: u64::MAX,
                alpha_hash64: 0,
                luma_var: 0.0,
                flags: FLAG_LOW_VAR,
            },
        ));
        rows.push((
            20_002,
            Entry {
                dhash64: u64::MAX,
                phash64: u64::MAX,
                alpha_hash64: 0,
                luma_var: 0.0,
                flags: FLAG_LOW_VAR,
            },
        ));
        let dismissed = HashSet::from([pair_key(20_001, 20_002)]);
        let started = Instant::now();
        let index = MihIndex::build(rows, true);
        let clusters = index.clusters(6, &dismissed, 50);
        assert_eq!(clusters.len(), 1);
        assert_eq!(clusters[0].blob_ids.len(), 50);
        assert_eq!(clusters[0].total_blob_count, 10_000);
        assert!(clusters[0].truncated_blobs);
        assert!(started.elapsed().as_secs() < 2);
    }

    #[test]
    fn transitive_dismissed_pair_is_never_merged_through_bridge() {
        // A(1) と B(2) は却下済み。C(3) が A と B の両方に距離 1 で一致しても {A, B, C} は復活させない
        let a = Entry {
            dhash64: 0,
            phash64: 0b00,
            alpha_hash64: 0,
            luma_var: 0.1,
            flags: 0,
        };
        let b = Entry {
            dhash64: 0,
            phash64: 0b11,
            alpha_hash64: 0,
            luma_var: 0.1,
            flags: 0,
        };
        let c = Entry {
            dhash64: 0,
            phash64: 0b01,
            alpha_hash64: 0,
            luma_var: 0.1,
            flags: 0,
        };
        let dismissed = HashSet::from([pair_key(1, 2)]);
        let index = MihIndex::build([(1, a), (2, b), (3, c)], false);
        let clusters = index.clusters(6, &dismissed, 50);
        for cluster in &clusters {
            assert!(
                !(cluster.blob_ids.contains(&1) && cluster.blob_ids.contains(&2)),
                "却下済みペア (1, 2) が中継ノード経由で復活した: {cluster:?}"
            );
        }
    }

    #[test]
    fn solid_red_and_blue_stay_separate_even_when_low_var_included() {
        let red = Entry {
            dhash64: (1u64 << 21) - 1,
            phash64: 0,
            alpha_hash64: u64::MAX,
            luma_var: 0.0,
            flags: FLAG_LOW_VAR,
        };
        let blue = Entry {
            dhash64: ((1u64 << 21) - 1) << 42,
            phash64: 0,
            alpha_hash64: u64::MAX,
            luma_var: 0.0,
            flags: FLAG_LOW_VAR,
        };
        let index = MihIndex::build([(1, red), (2, blue)], true);
        assert!(index.clusters(6, &HashSet::new(), 50).is_empty());
    }

    #[test]
    fn thin_line_white_icons_do_not_merge_in_mih() {
        use kura_engine::analysis::image::perceptual::compute_perceptual_hash;
        use kura_engine::value::{PixelFormat, Raster};

        let make = |y0: u32, y1: u32| {
            let mut buf = vec![0u8; 64 * 64 * 4];
            for y in y0..y1 {
                for x in 0..64 {
                    let i = ((y * 64 + x) * 4) as usize;
                    buf[i..i + 4].copy_from_slice(&[255, 255, 255, 255]);
                }
            }
            let r = Raster::from_rows(64, 64, PixelFormat::Rgba8, None, &buf).unwrap();
            let ph = compute_perceptual_hash(&r, 64, 64, false).unwrap();
            Entry {
                dhash64: ph.dhash64,
                phash64: ph.phash64,
                alpha_hash64: ph.alpha_hash64,
                luma_var: ph.luma_var,
                flags: ph.flags,
            }
        };
        let index = MihIndex::build([(1, make(16, 18)), (2, make(48, 50))], false);
        assert!(index.clusters(6, &HashSet::new(), 50).is_empty());
    }
}
