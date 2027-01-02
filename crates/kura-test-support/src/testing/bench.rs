//! ベンチの部品（E30。docs/editing.md §16・requirements.md の NFR-11〜17）。`tests/bench_edit.rs` と
//! `kura-devtools bench edit` が同じものを使う。
//!
//! - 時計は呼び出し側が渡す（kura-engine は時刻を読めない。clippy.toml）。`Instant` からナノ秒の時計を作って [`measure`] に渡す。
//! - 統計は最近順位法（昇順に並べた ⌈p·n/100⌉ 番目）。n < 20 は p95 を出さず、最大で判定する（[`Stats::judged`]）。
//!   慣らしは [`WARMUP`] 回で、測った値に入れない。
//! - 入力は ChaCha8 と整数だけで作る（`InputGen::Photo`・`InputGen::PixelSprite`・[`walk_stroke`]）ので、機械によらず同じ。
//!   [`program_audio`] は `kura_engine::math` の超越関数を使う（OS の libm に頼らないので、これも機械によらず同じ）。
//!
//! - 経路（[`path`]：エディタの経路と一括の経路）とケース（[`cases`]：NFR ごとの文書と入力）も同じものを使う。
//!
//! テスト用の補助だが本番のビルドにも入る（`pub mod testing`）ので、ここでも panic しない。

pub mod cases;
pub mod path;

use std::sync::Arc;

use rand_chacha::rand_core::Rng;

use kura_engine::determinism;
use kura_engine::error::EngineError;
use kura_engine::geom::IPoint;
use kura_engine::math;
use kura_engine::paint::{Blend, Brush, BrushShape, PaintAction, PaintColor, PointList, Tool};
use kura_engine::testgen::InputGen;
use kura_engine::value::{Audio, AudioMeta, PixelFormat, Value};

/// 慣らしの回数（測った値に入れない）。
pub const WARMUP: usize = 10;

/// p95 を出す最小の回数（これより少なければ最大で判定する）。
pub const MIN_FOR_P95: usize = 20;

/// 写真のベンチの大きさ（24MP）。
pub const PHOTO_W: u32 = 6000;
/// 写真のベンチの大きさ（24MP）。
pub const PHOTO_H: u32 = 4000;

/// 最近順位法の百分位：昇順に並べた `sorted` の ⌈pct·n/100⌉ 番目（1 始まり。少なくとも 1 番目）。空なら `None`。
pub fn nearest_rank(sorted: &[u64], pct: u64) -> Option<u64> {
    let n = sorted.len() as u64;
    if n == 0 {
        return None;
    }
    let rank = pct.saturating_mul(n).div_ceil(100).clamp(1, n);
    sorted.get(rank as usize - 1).copied()
}

/// 測った値の統計（単位は時計の単位のまま。ナノ秒の時計ならナノ秒）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stats {
    /// 測った回数（慣らしを除く）。
    pub n: usize,
    pub min: u64,
    /// 中央値（最近順位法の 50 番目の百分位）。
    pub p50: u64,
    /// 95 番目の百分位（最近順位法）。`n` が [`MIN_FOR_P95`] より少なければ `None`。
    pub p95: Option<u64>,
    pub max: u64,
    /// 平均（切り捨て）。
    pub mean: u64,
    /// 測った値（測った順）。
    pub samples: Vec<u64>,
}

impl Stats {
    /// 測った値から作る。空なら `None`。
    pub fn from_samples(samples: Vec<u64>) -> Option<Self> {
        let mut sorted = samples.clone();
        sorted.sort();
        let n = sorted.len();
        let p50 = nearest_rank(&sorted, 50)?;
        let p95 = if n >= MIN_FOR_P95 {
            nearest_rank(&sorted, 95)
        } else {
            None
        };
        let sum = sorted
            .iter()
            .fold(0u128, |acc, v| acc.saturating_add(u128::from(*v)));
        Some(Self {
            n,
            min: *sorted.first()?,
            p50,
            p95,
            max: *sorted.last()?,
            mean: u64::try_from(sum / n as u128).unwrap_or(u64::MAX),
            samples,
        })
    }

    /// 判定に使う値：p95（`n` が [`MIN_FOR_P95`] 以上）か、少なければ最大。
    pub fn judged(&self) -> u64 {
        self.p95.unwrap_or(self.max)
    }

    /// `limit` を超えた回数。
    pub fn over(&self, limit: u64) -> usize {
        self.samples.iter().filter(|v| **v > limit).count()
    }
}

/// `warmup` 回（測らない）のあと `n` 回 `f` を呼び、1 回ごとの時間を `clock`（単調に増える時刻）の差で測る。`f` には
/// 慣らしを含めた通しの回の番号（0 から）を渡す（スライダーの値を毎回変えるなど）。`f` の結果は時計を読んだあとに捨てる
/// （大きな値を落とす時間を入れない）。`f` のエラーはそのまま返す。`n` が 0 なら `Internal`。
pub fn measure<T>(
    clock: &dyn Fn() -> u64,
    warmup: usize,
    n: usize,
    mut f: impl FnMut(usize) -> Result<T, EngineError>,
) -> Result<Stats, EngineError> {
    if n == 0 {
        return Err(EngineError::Internal("測る回数が 0 です".into()));
    }
    for i in 0..warmup {
        drop(f(i)?);
    }
    let mut samples = Vec::with_capacity(n);
    for i in warmup..warmup + n {
        let start = clock();
        let out = f(i)?;
        let end = clock();
        drop(out);
        samples.push(end.saturating_sub(start));
    }
    Stats::from_samples(samples).ok_or_else(|| EngineError::Internal("測った値がありません".into()))
}

/// [`measure`] と同じだが、1 回ごとに測らない準備 `prepare` を先に呼ぶ（塗りつぶしを取り消して足し直すなど、測る区間に
/// 入れない手順）。準備と測る手順は同じ状態 `state`（エディタの経路など）を受ける。どちらにも通しの回の番号を渡す。
pub fn measure_prepared<C, T>(
    clock: &dyn Fn() -> u64,
    warmup: usize,
    n: usize,
    state: &mut C,
    mut prepare: impl FnMut(&mut C, usize) -> Result<(), EngineError>,
    mut f: impl FnMut(&mut C, usize) -> Result<T, EngineError>,
) -> Result<Stats, EngineError> {
    if n == 0 {
        return Err(EngineError::Internal("測る回数が 0 です".into()));
    }
    for i in 0..warmup {
        prepare(state, i)?;
        drop(f(state, i)?);
    }
    let mut samples = Vec::with_capacity(n);
    for i in warmup..warmup + n {
        prepare(state, i)?;
        let start = clock();
        let out = f(state, i)?;
        let end = clock();
        drop(out);
        samples.push(end.saturating_sub(start));
    }
    Stats::from_samples(samples).ok_or_else(|| EngineError::Internal("測った値がありません".into()))
}

/// 写真のプレビューを縮小のレベルの計画にできず、等倍（レベル 0）で描いたときに表に出す注（記録だけにする）。
pub const PHOTO_FALLBACK: &str = "縮小のレベルの計画にできず、等倍で描いた（記録だけ）";

/// NFR-12 の目標の範囲のブラシの太さの上限（px。requirements.md の NFR-12・ADR-154）。これより太いブラシは測っても判定しない
/// （範囲外の記録）。
pub const STROKE_SIZE_LIMIT: u8 = 32;

/// 範囲外のブラシ（[`STROKE_SIZE_LIMIT`] より太い）の注。
pub const OUT_OF_SCOPE_STROKE: &str = "範囲外（NFR-12 は太さ 32px まで。ADR-154）";

/// 範囲外の減色のプレビュー（NFR-11）の注。
pub const OUT_OF_SCOPE_REDUCE: &str = "範囲外（NFR-11 の対象外。減色のプレビューは古い結果を出したまま、描けたら差し替える。ADR-154）";

/// レート変換のケースの注（NFR-11 の対象外。M13 段 7。ADR-187）。
pub const OUT_OF_SCOPE_RESAMPLE: &str = "範囲外（NFR-11 の対象外。レート変換があるプレビューは古い結果を出したまま、描けたら差し替える。ADR-187）";

/// 自動補正の上流変更のケースの注（NFR-11 の対象外。M19 段 8。docs/editing.md §19.9）。
pub const OUT_OF_SCOPE_AUTO_UPSTREAM: &str = "範囲外（NFR-11 の対象外。自動補正の上流変更は等倍ヒストグラムを再計算するため記録のみ。docs/editing.md §19.9）";

/// ブラシの太さ `size`（px）が NFR-12 の目標の範囲か。
pub fn stroke_in_scope(size: u8) -> bool {
    size <= STROKE_SIZE_LIMIT
}

/// 何で判定するか。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Judge {
    /// p95（少なければ最大。[`Stats::judged`]）が上限以下。
    P95,
    /// 中央値が上限以下。
    Median,
    /// 通しの時間（何回か通したものの最大）が上限以下。
    Total,
    /// 経路・スレッドによらず値が一致する（時間では判定しない）。
    Match,
    /// ピークのメモリが予算以下で、超える入力は落ちずに Limit（時間では判定しない）。
    Budget,
}

/// 目標（NFR-11〜17・19〜28。requirements.md と editing.md §16・§18.9・§19.9・§20.8・§21.7〜§21.8）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Target {
    /// NFR の番号（11〜17・19〜28）。
    pub nfr: u8,
    /// ケースの名前（JSON のレコードの `case`）。
    pub case: &'static str,
    /// 何を測るか。
    pub item: &'static str,
    pub judge: Judge,
    /// 時間の上限（ナノ秒）。時間で判定しないものは `None`。
    pub limit_ns: Option<u64>,
}

const MS: u64 = 1_000_000;

/// NFR-11〜17・19〜28 の目標の表。NFR-11 はエンジンの中（編集を受けてから、プレビューの値と変わったタイルの一覧ができるまで。
/// ダイジェスト・エンコード・IPC・WebKit を含めない）の 25 ms。全体の 50 ms は M12 で測る。NFR-19〜22 は M17 段 9 で足した
/// イコライザとスペクトルの目標（requirements.md）。19・21 は画面の自己点検（`VITE_KURA_CHECK`）で測るので、`bench edit` は
/// 記録を作らない（判定の表を 1 か所にまとめるために載せる）。NFR-21 の「アナライザと再生位置のずれ 1 hop の内」は時間でない
/// ので表に載せず、画面の `edit-spectrum` の `offsetHops` で判定する。NFR-20 の区切りは、解き終えて新しい rev の表示を描く
/// 回を除いて判定し、その回は `bench edit` が別の行（`-publish`）に記録だけする。NFR-22 は 7 秒（M17 段 9 の実測のあとの
/// 利用者の決定。ADR-241）。NFR-23〜26 は M18 段 6 で足したダイナミクスの目標（ADR-248）：23 は計算コストの大きい音声のコンプ・
/// リミッター・ダイナミック EQ・チェーンの編集操作（区切りと間の編集操作は NFR-20 と同じ。パンチとチェーンは実測のあとの利用者の決定でパンチ 5 分
/// 1.2 秒・60 分 14 秒、チェーン 5 分 3 秒・60 分 30 秒）、24 は保存で増える時間（実測 33.8〜39.4 秒のあとの利用者の決定で 40 秒）、
/// 25 は圧縮量のレベル、26 は画面の自己点検で測る（`bench edit` は記録を作らない）。NFR-27 は M19 段 8 で足した 24MP 等倍保存
/// （JPEG q90）で増える時間の目標（実測のあとの利用者の決定で σ = 50 200 ms・σ = 250 250 ms・回転 12.5° crop Lanczos3
/// 350 ms。ADR-259）。NFR-28 は M20 段 8 で足した 24MP 多レイヤー等倍保存（JPEG q90）で増える時間の目標（実測のあとの
/// 利用者の決定で 10 レイヤー標準 500 ms・10 レイヤー＋Display P3 作業色空間＋`color.convert(srgb)` 900 ms・20 レイヤー
/// 1,000 ms。ADR-261）。M23 段 7 では NFR-12 に柔らかいブラシ（4096² 32px 15 ms・24MP レベル 2 64px 25 ms）・グラデーション
/// （4096² 25 ms）・修正ストリーミング 1 チャンク（4096² 32px 25 ms・24MP レベル 2 64px 25 ms）・修復ブラシ（24MP レベル 2
/// 直径 64px 40 ms）の 6 目標を追加した（ADR-266・ADR-267）。
pub const TARGETS: [Target; 50] = [
    Target {
        nfr: 11,
        case: "preview",
        item: "引数を変えてからプレビューの値ができるまで（エンジンの中。24MP は縮小のレベル、2048² までのドット絵は等倍）",
        judge: Judge::P95,
        limit_ns: Some(25 * MS),
    },
    Target {
        nfr: 12,
        case: "stroke",
        item: "ストローク 1 本（500 点まで、太さ 32px まで、4096² まで）の確定",
        judge: Judge::P95,
        limit_ns: Some(8 * MS),
    },
    Target {
        nfr: 12,
        case: "fill",
        item: "全面の塗りつぶし（4096²）",
        judge: Judge::P95,
        limit_ns: Some(30 * MS),
    },
    // M23 段 7：柔らかいブラシ・グラデーション・修正 6 種の追加判定（requirements.md の NFR-12。ADR-266）
    Target {
        nfr: 12,
        case: "soft-stroke-4096-32px",
        item: "柔らかいストローク 1 本（500 点・太さ 32px・硬さ 50%・間隔 15%・流量 60%・不透明度 80%・4096²）の確定",
        judge: Judge::P95,
        limit_ns: Some(15 * MS),
    },
    Target {
        nfr: 12,
        case: "soft-stroke-24mp-64px",
        item: "柔らかいストローク 1 本（200 点・太さ 64px・硬さ 50%・間隔 15%・24MP レベル 2 縮小更新込み）の確定",
        judge: Judge::P95,
        limit_ns: Some(25 * MS),
    },
    Target {
        nfr: 12,
        case: "gradient-4096",
        item: "グラデーション 1 回（4096²・線形／円形／角度＋64×64 ブルーノイズ RPDF ディザ）",
        judge: Judge::P95,
        limit_ns: Some(25 * MS),
    },
    Target {
        nfr: 12,
        case: "retouch-chunk-4096-32px",
        item: "修正ブラシのストリーミング 1 チャンク（16 点・太さ 32px・4096² 等倍・apply_appended）",
        judge: Judge::P95,
        limit_ns: Some(25 * MS),
    },
    Target {
        nfr: 12,
        case: "retouch-chunk-24mp-64px",
        item: "修正ブラシのストリーミング 1 チャンク（16 点・太さ 64px・24MP レベル 2 縮小更新込み）",
        judge: Judge::P95,
        limit_ns: Some(25 * MS),
    },
    Target {
        nfr: 12,
        case: "heal-spot-24mp-64px",
        item: "修復ブラシ（スポット／ソース・直径 64px・24MP レベル 2 縮小更新込み・動的 V-cycle Poisson）",
        judge: Judge::P95,
        limit_ns: Some(40 * MS),
    },
    Target {
        nfr: 13,
        case: "save",
        item: "保存：24MP の JPEG → 線形光で 50% → JPEG",
        judge: Judge::Median,
        limit_ns: Some(500 * MS),
    },
    Target {
        nfr: 14,
        case: "bulk",
        item: "一括：ドット絵の PNG 1,000 件（トリム・4 倍）",
        judge: Judge::Total,
        limit_ns: Some(5_000 * MS),
    },
    Target {
        nfr: 15,
        case: "analysis",
        item: "5 分の曲の解析（波形・ラウドネス・トゥルーピーク）",
        judge: Judge::Median,
        limit_ns: Some(2_000 * MS),
    },
    Target {
        nfr: 16,
        case: "determinism",
        item: "スレッド数・チャンクの切り方・経路（エディタ／一括）によらず同じ結果",
        judge: Judge::Match,
        limit_ns: None,
    },
    Target {
        nfr: 17,
        case: "memory",
        item: "編集のメモリが予算（既定は物理メモリの 1/4、上限 4 GiB）を超えない。超える入力は落ちずにエラー",
        judge: Judge::Budget,
        limit_ns: None,
    },
    Target {
        nfr: 19,
        case: "eq-curve",
        item: "イコライザの点のドラッグ：曲線（512 点）の往復（画面の `edit-spectrum`）",
        judge: Judge::P95,
        limit_ns: Some(FRAME_NS),
    },
    Target {
        nfr: 19,
        case: "spectrum-draw",
        item: "イコライザの点のドラッグ：スペクトルの面の 1 回の描画（点・曲線・前＋曲線の後。画面の `edit-spectrum`）",
        judge: Judge::P95,
        limit_ns: Some(FRAME_NS),
    },
    Target {
        nfr: 20,
        case: "eq-settle-5min",
        item: "計算コストの大きい音声のイコライザの編集操作：操作を止めてから新しい音に替わるまで（5 分・8 段の最小位相）",
        judge: Judge::Total,
        limit_ns: Some(500 * MS),
    },
    Target {
        nfr: 20,
        case: "eq-settle-60min",
        item: "計算コストの大きい音声のイコライザの編集操作：操作を止めてから新しい音に替わるまで（60 分・8 段の最小位相）",
        judge: Judge::Total,
        limit_ns: Some(5_000 * MS),
    },
    Target {
        nfr: 20,
        case: "eq-step",
        item: "解き終えるまでの間の編集操作の応答（最後に公開した rev の表示）",
        judge: Judge::P95,
        limit_ns: Some(25 * MS),
    },
    Target {
        nfr: 20,
        case: "eq-slice",
        item: "解き終えるまでのバックグラウンド処理の 1 回の区切り（解き終えて新しい rev の表示を描く回は除いて記録する）",
        judge: Judge::Total,
        limit_ns: Some(50 * MS),
    },
    Target {
        nfr: 21,
        case: "spectrum-draw",
        item: "60 分の音声のスペクトルの面（アナライザ）の 1 回の描画（再生しながら。画面の `edit-spectrum`）",
        judge: Judge::P95,
        limit_ns: Some(FRAME_NS),
    },
    Target {
        nfr: 21,
        case: "spectrogram-draw",
        item: "60 分の音声のスペクトログラムのパン・ズームの 1 回の描画（画面の `edit-spectrogram`）",
        judge: Judge::P95,
        limit_ns: Some(FRAME_NS),
    },
    Target {
        nfr: 22,
        case: "eq-save",
        item: "60 分の FLAC の保存で、8 段の最小位相のイコライザを含めて増える時間（正規化の前に挟むので、ストリーミング求解 1 回と描く 2 回）",
        judge: Judge::Median,
        limit_ns: Some(7_000 * MS),
    },
    Target {
        nfr: 23,
        case: "compress-settle-5min",
        item: "計算コストの大きい音声のコンプ（クリーン・オプト）の編集操作：操作を止めてから新しい音に替わるまで（5 分）",
        judge: Judge::Total,
        limit_ns: Some(1_000 * MS),
    },
    Target {
        nfr: 23,
        case: "compress-settle-60min",
        item: "計算コストの大きい音声のコンプ（クリーン・オプト）の編集操作：操作を止めてから新しい音に替わるまで（60 分）",
        judge: Judge::Total,
        limit_ns: Some(8_000 * MS),
    },
    Target {
        nfr: 23,
        case: "punch-settle-5min",
        item: "計算コストの大きい音声のコンプ（パンチ）の編集操作：操作を止めてから新しい音に替わるまで（5 分）",
        judge: Judge::Total,
        limit_ns: Some(1_200 * MS),
    },
    Target {
        nfr: 23,
        case: "punch-settle-60min",
        item: "計算コストの大きい音声のコンプ（パンチ）の編集操作：操作を止めてから新しい音に替わるまで（60 分）",
        judge: Judge::Total,
        limit_ns: Some(14_000 * MS),
    },
    Target {
        nfr: 23,
        case: "limit-settle-5min",
        item: "計算コストの大きい音声のリミッターの編集操作：操作を止めてから新しい音に替わるまで（5 分）",
        judge: Judge::Total,
        limit_ns: Some(1_500 * MS),
    },
    Target {
        nfr: 23,
        case: "limit-settle-60min",
        item: "計算コストの大きい音声のリミッターの編集操作：操作を止めてから新しい音に替わるまで（60 分）",
        judge: Judge::Total,
        limit_ns: Some(16_000 * MS),
    },
    Target {
        nfr: 23,
        case: "eq-dynamic-settle-5min",
        item: "計算コストの大きい音声のダイナミック EQ（独立。8 バンドのうち 4 つ動く）の編集操作：操作を止めてから新しい音に替わるまで（5 分）",
        judge: Judge::Total,
        limit_ns: Some(1_000 * MS),
    },
    Target {
        nfr: 23,
        case: "eq-dynamic-settle-60min",
        item: "計算コストの大きい音声のダイナミック EQ（独立。8 バンドのうち 4 つ動く）の編集操作：操作を止めてから新しい音に替わるまで（60 分）",
        judge: Judge::Total,
        limit_ns: Some(8_000 * MS),
    },
    Target {
        nfr: 23,
        case: "eq-dynamic-ms-settle-5min",
        item: "計算コストの大きい音声のダイナミック EQ（M/S。8 バンドのうち 4 つ動く）の編集操作：操作を止めてから新しい音に替わるまで（5 分）",
        judge: Judge::Total,
        limit_ns: Some(1_500 * MS),
    },
    Target {
        nfr: 23,
        case: "eq-dynamic-ms-settle-60min",
        item: "計算コストの大きい音声のダイナミック EQ（M/S。8 バンドのうち 4 つ動く）の編集操作：操作を止めてから新しい音に替わるまで（60 分）",
        judge: Judge::Total,
        limit_ns: Some(16_000 * MS),
    },
    Target {
        nfr: 23,
        case: "chain-settle-5min",
        item: "計算コストの大きい音声のチェーン（8 段のイコライザ → コンプ → リミッター）の先頭の編集操作：操作を止めてから新しい音に替わるまで（5 分）",
        judge: Judge::Total,
        limit_ns: Some(3_000 * MS),
    },
    Target {
        nfr: 23,
        case: "chain-settle-60min",
        item: "計算コストの大きい音声のチェーン（8 段のイコライザ → コンプ → リミッター）の先頭の編集操作：操作を止めてから新しい音に替わるまで（60 分）",
        judge: Judge::Total,
        limit_ns: Some(30_000 * MS),
    },
    Target {
        nfr: 23,
        case: "dyn-step",
        item: "解き終えるまでの間の編集操作の応答（最後に公開した rev の表示）",
        judge: Judge::P95,
        limit_ns: Some(25 * MS),
    },
    Target {
        nfr: 23,
        case: "dyn-slice",
        item: "解き終えるまでのバックグラウンド処理の 1 回の区切り（解き終えて新しい rev の表示を描く回は除いて記録する）",
        judge: Judge::Total,
        limit_ns: Some(50 * MS),
    },
    Target {
        nfr: 24,
        case: "dyn-save",
        item: "60 分の FLAC の保存で、8 段のイコライザ → コンプ → 正規化 → リミッターを含めて増える時間",
        judge: Judge::Median,
        limit_ns: Some(40_000 * MS),
    },
    Target {
        nfr: 25,
        case: "dyn-meter",
        item: "圧縮量のレベル：ストリーミング求解のあと、メーターのタイル（作り始め位置のビン 256）が届くまで",
        judge: Judge::Total,
        limit_ns: Some(100 * MS),
    },
    Target {
        nfr: 25,
        case: "dyn-whole-5min",
        item: "圧縮量のレベル：ストリーミング求解のあと、曲の全体のレベルができるまで（5 分）",
        judge: Judge::Total,
        limit_ns: Some(2_000 * MS),
    },
    Target {
        nfr: 25,
        case: "dyn-whole-60min",
        item: "圧縮量のレベル：ストリーミング求解のあと、曲の全体のレベルができるまで（60 分）",
        judge: Judge::Total,
        limit_ns: Some(20_000 * MS),
    },
    Target {
        nfr: 25,
        case: "dyn-slice",
        item: "圧縮量のレベルを作るバックグラウンド処理の 1 回の区切り",
        judge: Judge::Total,
        limit_ns: Some(50 * MS),
    },
    Target {
        nfr: 26,
        case: "dyn-draw",
        item: "60 分の音声の圧縮量の重ねを含む波形・伝達の曲線・メーターの 1 回の描画（再生しながら。画面の `edit-dynamics`・`edit-wave`）",
        judge: Judge::P95,
        limit_ns: Some(FRAME_NS),
    },
    Target {
        nfr: 26,
        case: "dyn-curve",
        item: "伝達の曲線のドラッグ：引数の往復と曲線・点の描き直し（画面の `edit-dynamics`）",
        judge: Judge::P95,
        limit_ns: Some(FRAME_NS),
    },
    // M19 段 8：24MP 等倍保存（JPEG q90）で増える時間（requirements.md の NFR-27。ADR-259）
    Target {
        nfr: 27,
        case: "photo-save-blur50",
        item: "24MP の等倍保存（JPEG q90）でガウスぼかし（σ = 50）を含めて増える時間",
        judge: Judge::Median,
        limit_ns: Some(200 * MS),
    },
    Target {
        nfr: 27,
        case: "photo-save-blur250",
        item: "24MP の等倍保存（JPEG q90）でガウスぼかし（σ = 250）を含めて増える時間",
        judge: Judge::Median,
        limit_ns: Some(250 * MS),
    },
    Target {
        nfr: 27,
        case: "photo-save-rotate-crop",
        item: "24MP の等倍保存（JPEG q90）で任意角度回転（12.5°・crop・Lanczos3）を含めて増える時間",
        judge: Judge::Median,
        limit_ns: Some(350 * MS),
    },
    Target {
        nfr: 28,
        case: "photo-save-layers10",
        item: "24MP の等倍保存（JPEG q90）で 10 レイヤー構成（背景 1＋疎／固定 5＋調整 4）を含めて増える時間",
        judge: Judge::Median,
        limit_ns: Some(500 * MS),
    },
    Target {
        nfr: 28,
        case: "photo-save-layers10-p3",
        item: "24MP の等倍保存（JPEG q90）で 10 レイヤー構成＋Display P3 作業色空間＋color.convert(srgb) を含めて増える時間",
        judge: Judge::Median,
        limit_ns: Some(900 * MS),
    },
    Target {
        nfr: 28,
        case: "photo-save-layers20",
        item: "24MP の等倍保存（JPEG q90）で 20 レイヤー構成（背景 1＋疎／固定 10＋調整 9）を含めて増える時間",
        judge: Judge::Median,
        limit_ns: Some(1_000 * MS),
    },
];

/// 次の描画まで（60 fps の 1 フレーム。16.7 ms）。
pub const FRAME_NS: u64 = 16_700_000;

/// 目標の表から引く。
pub fn target(nfr: u8, case: &str) -> Option<&'static Target> {
    TARGETS.iter().find(|t| t.nfr == nfr && t.case == case)
}

impl Target {
    /// 時間の判定：上限以下なら真。時間で判定しないもの（一致・予算）は `None`。`stats` の単位はナノ秒。
    pub fn verdict(&self, stats: &Stats) -> Option<bool> {
        let limit = self.limit_ns?;
        let v = match self.judge {
            Judge::P95 => stats.judged(),
            Judge::Median => stats.p50,
            Judge::Total => stats.max,
            Judge::Match | Judge::Budget => return None,
        };
        Some(v <= limit)
    }
}

/// 24MP の写真らしい合成（NFR-11・13 の入力）。
pub fn photo(seed: u64) -> InputGen {
    InputGen::Photo {
        w: PHOTO_W,
        h: PHOTO_H,
        seed,
    }
}

/// 一括のドット絵（NFR-14 の入力）：`count` 件のスプライト。大きさは 16〜256 px（縦横それぞれ）、透明な余白つき、Rgba8 と
/// Indexed8 を交互に（半分ずつ）。大きさと各件のシードは `seed` の ChaCha8 で決める。
pub fn sprite_batch(count: usize, seed: u64) -> Vec<InputGen> {
    let mut r = determinism::rng_stream(seed, 0x5052);
    (0..count)
        .map(|i| {
            let w = 16 + r.next_u32() % 241;
            let h = 16 + r.next_u32() % 241;
            let item = u64::from(r.next_u32()) << 32 | u64::from(r.next_u32());
            InputGen::PixelSprite {
                w,
                h,
                fmt: if i % 2 == 0 {
                    PixelFormat::Rgba8
                } else {
                    PixelFormat::Indexed8
                },
                seed: item,
            }
        })
        .collect()
}

/// ブラシの点の列（NFR-12）：`w × h` の画像の中で、シードから決めた点から始めて、1 歩ごとに縦横それぞれ −`step`〜`step` 画素動く
/// ランダムウォーク（ChaCha8。画像の外に出たら縁で止める）。点は `points` 個（0 なら空）。
pub fn walk_stroke(seed: u64, points: usize, w: u32, h: u32, step: u32) -> Vec<IPoint> {
    let mut r = determinism::rng_stream(seed, 0x5354);
    let (w, h) = (i64::from(w.max(1)), i64::from(h.max(1)));
    let span = u64::from(step) * 2 + 1;
    let mut at = IPoint {
        x: i64::from(r.next_u32()) % w,
        y: i64::from(r.next_u32()) % h,
    };
    let mut out = Vec::with_capacity(points);
    for i in 0..points {
        if i > 0 {
            let dx = (u64::from(r.next_u32()) % span) as i64 - i64::from(step);
            let dy = (u64::from(r.next_u32()) % span) as i64 - i64::from(step);
            at = IPoint {
                x: (at.x + dx).clamp(0, w - 1),
                y: (at.y + dy).clamp(0, h - 1),
            };
        }
        out.push(at);
    }
    out
}

/// ペンのストローク 1 本（RGBA の画像に重ねる。ブラシは円、大きさ `size` 画素）。
pub fn pen(points: Vec<IPoint>, size: u8, pixel_perfect: bool, color: [u8; 4]) -> PaintAction {
    PaintAction::Stroke {
        tool: Tool::Pen,
        color: Some(PaintColor::Rgba(color)),
        blend: Blend::Over,
        brush: Brush {
            shape: BrushShape::Circle,
            size,
        },
        pixel_perfect,
        frame: 0,
        points: PointList(points),
    }
}

/// 音楽らしいステレオの信号（NFR-15 の入力。段 8 の tests/bench_audio_analysis.rs から移したもの）：低域に寄せた雑音と
/// 220 Hz の正弦を混ぜ、1 秒ごとに大きさ（−40〜−6 dBFS）を変える。最初と最後の 1 秒は無音。
pub fn program_audio(rate: u32, secs: usize) -> Result<Value, EngineError> {
    let frames = (rate as usize)
        .checked_mul(secs)
        .ok_or_else(|| EngineError::Limit("音声が長すぎます".into()))?;
    let mut env = determinism::rng(1);
    let levels: Vec<f64> = (0..secs)
        .map(|_| {
            let u = f64::from(env.next_u32()) / f64::from(u32::MAX);
            math::db_to_gain(-40.0 + 34.0 * u)
        })
        .collect();
    let step = 2.0 * std::f64::consts::PI * 220.0 / f64::from(rate.max(1));
    let planes = (0..2u64)
        .map(|c| {
            let mut r = determinism::rng_stream(2, c);
            let mut lp = 0f64;
            Arc::new(
                (0..frames)
                    .map(|i| {
                        let sec = i / (rate.max(1) as usize);
                        if sec == 0 || sec + 1 == secs {
                            return 0.0;
                        }
                        let u = f64::from(r.next_u32()) / f64::from(u32::MAX) * 2.0 - 1.0;
                        lp = 0.7 * lp + 0.3 * u;
                        let level = levels.get(sec).copied().unwrap_or(0.0);
                        (level * (0.6 * lp + 0.4 * math::sin(step * i as f64))) as f32
                    })
                    .collect::<Vec<f32>>(),
            )
        })
        .collect();
    Ok(Value::Audio(Arc::new(Audio::new(
        rate,
        planes,
        AudioMeta::default(),
    )?)))
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    #[test]
    fn nearest_rank_follows_the_definition() {
        assert_eq!(nearest_rank(&[], 95), None);
        assert_eq!(nearest_rank(&[7], 95), Some(7));
        assert_eq!(nearest_rank(&[7], 50), Some(7));
        let n19: Vec<u64> = (1..=19).collect();
        // ⌈0.95·19⌉ = 19、⌈0.5·19⌉ = 10
        assert_eq!(nearest_rank(&n19, 95), Some(19));
        assert_eq!(nearest_rank(&n19, 50), Some(10));
        let n20: Vec<u64> = (1..=20).collect();
        assert_eq!(nearest_rank(&n20, 95), Some(19));
        assert_eq!(nearest_rank(&n20, 50), Some(10));
        let n200: Vec<u64> = (1..=200).collect();
        assert_eq!(nearest_rank(&n200, 95), Some(190));
        assert_eq!(nearest_rank(&n200, 50), Some(100));
        assert_eq!(nearest_rank(&n200, 100), Some(200));
        assert_eq!(nearest_rank(&n200, 0), Some(1));
    }

    #[test]
    fn stats_use_p95_only_from_twenty_samples() {
        let s = Stats::from_samples(vec![5]).unwrap();
        assert_eq!(
            (s.n, s.min, s.p50, s.p95, s.max, s.mean),
            (1, 5, 5, None, 5, 5)
        );
        assert_eq!(s.judged(), 5);
        // 19 回は最大で判定する
        let s = Stats::from_samples((1..=19).rev().collect()).unwrap();
        assert_eq!((s.p95, s.judged(), s.p50, s.mean), (None, 19, 10, 10));
        assert_eq!(s.samples[0], 19);
        let s = Stats::from_samples((1..=20).collect()).unwrap();
        assert_eq!((s.p95, s.judged()), (Some(19), 19));
        let s = Stats::from_samples((1..=200).collect()).unwrap();
        assert_eq!(
            (s.p95, s.p50, s.max, s.over(190)),
            (Some(190), 100, 200, 10)
        );
        // 同じ値が並ぶとき
        let mut same = vec![3u64; 30];
        same.extend([9, 9]);
        let s = Stats::from_samples(same).unwrap();
        assert_eq!(
            (s.min, s.p50, s.p95, s.max, s.over(3)),
            (3, 3, Some(9), 9, 2)
        );
        assert_eq!(Stats::from_samples(Vec::new()), None);
        // 平均はあふれない
        let s = Stats::from_samples(vec![u64::MAX, u64::MAX]).unwrap();
        assert_eq!(s.mean, u64::MAX);
    }

    /// 慣らしは測らず、時計の差を 1 回ずつ取る。f には通しの番号を渡す。
    #[test]
    fn measure_skips_the_warmup_and_reads_the_clock() {
        let now = Cell::new(0u64);
        let clock = || {
            let t = now.get();
            now.set(t + 1);
            t
        };
        let seen = std::cell::RefCell::new(Vec::new());
        let s = measure(&clock, 3, 5, |i| {
            seen.borrow_mut().push(i);
            // 1 回ごとに i だけ時計を進める
            now.set(now.get() + i as u64);
            Ok(i)
        })
        .unwrap();
        assert_eq!(*seen.borrow(), (0..8).collect::<Vec<_>>());
        // 測る回は、始めの読みと終わりの読みの差 = 1（読み）+ i
        assert_eq!(s.samples, vec![4, 5, 6, 7, 8]);
        assert!(matches!(
            measure(&clock, 0, 0, |_| Ok(())),
            Err(EngineError::Internal(_))
        ));
        assert!(matches!(
            measure(&clock, 0, 3, |_| -> Result<(), _> {
                Err(EngineError::Canceled)
            }),
            Err(EngineError::Canceled)
        ));
    }

    /// 準備は測らず、準備と測る手順が同じ状態を受ける。
    #[test]
    fn measure_prepared_keeps_the_preparation_out() {
        let now = Cell::new(0u64);
        let clock = || now.get();
        let mut seen: Vec<(char, usize)> = Vec::new();
        let s = measure_prepared(
            &clock,
            2,
            3,
            &mut seen,
            |seen, i| {
                // 準備は時計を大きく進める（測った値に入らない）
                now.set(now.get() + 1_000);
                seen.push(('p', i));
                Ok(())
            },
            |seen, i| {
                now.set(now.get() + i as u64);
                seen.push(('f', i));
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(s.samples, vec![2, 3, 4]);
        let want: Vec<(char, usize)> = (0..5).flat_map(|i| [('p', i), ('f', i)]).collect();
        assert_eq!(seen, want);
        assert!(matches!(
            measure_prepared(&clock, 0, 0, &mut (), |_, _| Ok(()), |_, _| Ok(())),
            Err(EngineError::Internal(_))
        ));
        assert!(matches!(
            measure_prepared(
                &clock,
                0,
                2,
                &mut (),
                |_, _| Err(EngineError::Canceled),
                |_, _| Ok(())
            ),
            Err(EngineError::Canceled)
        ));
    }

    #[test]
    fn targets_follow_the_requirements() {
        let t = target(11, "preview").unwrap();
        assert_eq!(t.limit_ns, Some(25 * MS));
        let fast = Stats::from_samples(vec![10 * MS; 20]).unwrap();
        let slow = Stats::from_samples(vec![30 * MS; 20]).unwrap();
        assert_eq!(t.verdict(&fast), Some(true));
        assert_eq!(t.verdict(&slow), Some(false));
        assert_eq!(target(12, "stroke").unwrap().limit_ns, Some(8 * MS));
        assert_eq!(target(12, "fill").unwrap().limit_ns, Some(30 * MS));
        // M23 段 7 の目標（requirements.md の NFR-12。ADR-266）
        assert_eq!(
            target(12, "soft-stroke-4096-32px").unwrap().judge,
            Judge::P95
        );
        assert_eq!(
            target(12, "soft-stroke-4096-32px").unwrap().limit_ns,
            Some(15 * MS)
        );
        assert_eq!(
            target(12, "soft-stroke-24mp-64px").unwrap().judge,
            Judge::P95
        );
        assert_eq!(
            target(12, "soft-stroke-24mp-64px").unwrap().limit_ns,
            Some(25 * MS)
        );
        assert_eq!(target(12, "gradient-4096").unwrap().judge, Judge::P95);
        assert_eq!(target(12, "gradient-4096").unwrap().limit_ns, Some(25 * MS));
        assert_eq!(
            target(12, "retouch-chunk-4096-32px").unwrap().judge,
            Judge::P95
        );
        assert_eq!(
            target(12, "retouch-chunk-4096-32px").unwrap().limit_ns,
            Some(25 * MS)
        );
        assert_eq!(
            target(12, "retouch-chunk-24mp-64px").unwrap().judge,
            Judge::P95
        );
        assert_eq!(
            target(12, "retouch-chunk-24mp-64px").unwrap().limit_ns,
            Some(25 * MS)
        );
        assert_eq!(target(12, "heal-spot-24mp-64px").unwrap().judge, Judge::P95);
        assert_eq!(
            target(12, "heal-spot-24mp-64px").unwrap().limit_ns,
            Some(40 * MS)
        );
        assert_eq!(target(13, "save").unwrap().judge, Judge::Median);
        assert_eq!(target(14, "bulk").unwrap().limit_ns, Some(5_000 * MS));
        assert_eq!(target(15, "analysis").unwrap().limit_ns, Some(2_000 * MS));
        assert_eq!(target(16, "determinism").unwrap().verdict(&fast), None);
        assert_eq!(target(17, "memory").unwrap().verdict(&fast), None);
        assert!(target(18, "x").is_none());
        let nfrs: Vec<u8> = TARGETS.iter().map(|t| t.nfr).collect();
        assert_eq!(
            nfrs,
            [
                11, 12, 12, 12, 12, 12, 12, 12, 12, 13, 14, 15, 16, 17, 19, 19, 20, 20, 20, 20, 21,
                21, 22, 23, 23, 23, 23, 23, 23, 23, 23, 23, 23, 23, 23, 23, 23, 24, 25, 25, 25, 25,
                26, 26, 27, 27, 27, 28, 28, 28
            ]
        );
        // M17 段 9 の目標（requirements.md の NFR-19〜22）
        assert_eq!(target(19, "eq-curve").unwrap().limit_ns, Some(FRAME_NS));
        assert_eq!(
            target(20, "eq-settle-5min").unwrap().limit_ns,
            Some(500 * MS)
        );
        assert_eq!(
            target(20, "eq-settle-60min").unwrap().limit_ns,
            Some(5_000 * MS)
        );
        assert_eq!(target(20, "eq-slice").unwrap().judge, Judge::Total);
        assert_eq!(target(22, "eq-save").unwrap().limit_ns, Some(7_000 * MS));
        // M18 段 6 の目標（requirements.md の NFR-23〜26。docs/editing.md §18.9 の案から、パンチ・チェーン・保存は実測のあとの
        // 利用者の決定。ADR-248）
        assert_eq!(
            target(23, "punch-settle-60min").unwrap().limit_ns,
            Some(14_000 * MS)
        );
        assert_eq!(
            target(23, "chain-settle-60min").unwrap().limit_ns,
            Some(30_000 * MS)
        );
        assert_eq!(target(24, "dyn-save").unwrap().limit_ns, Some(40_000 * MS));
        assert_eq!(target(23, "dyn-step").unwrap().limit_ns, Some(25 * MS));
        assert_eq!(target(25, "dyn-meter").unwrap().limit_ns, Some(100 * MS));
        assert_eq!(target(26, "dyn-curve").unwrap().limit_ns, Some(FRAME_NS));
        // M19 段 8 の目標（requirements.md の NFR-27。ADR-259）
        assert_eq!(
            target(27, "photo-save-blur50").unwrap().judge,
            Judge::Median
        );
        assert_eq!(
            target(27, "photo-save-blur50").unwrap().limit_ns,
            Some(200 * MS)
        );
        assert_eq!(
            target(27, "photo-save-blur250").unwrap().judge,
            Judge::Median
        );
        assert_eq!(
            target(27, "photo-save-blur250").unwrap().limit_ns,
            Some(250 * MS)
        );
        assert_eq!(
            target(27, "photo-save-rotate-crop").unwrap().judge,
            Judge::Median
        );
        assert_eq!(
            target(27, "photo-save-rotate-crop").unwrap().limit_ns,
            Some(350 * MS)
        );
        // M20 段 8 の目標（requirements.md の NFR-28。ADR-261）
        assert_eq!(
            target(28, "photo-save-layers10").unwrap().judge,
            Judge::Median
        );
        assert_eq!(
            target(28, "photo-save-layers10").unwrap().limit_ns,
            Some(500 * MS)
        );
        assert_eq!(
            target(28, "photo-save-layers10-p3").unwrap().judge,
            Judge::Median
        );
        assert_eq!(
            target(28, "photo-save-layers10-p3").unwrap().limit_ns,
            Some(900 * MS)
        );
        assert_eq!(
            target(28, "photo-save-layers20").unwrap().judge,
            Judge::Median
        );
        assert_eq!(
            target(28, "photo-save-layers20").unwrap().limit_ns,
            Some(1_000 * MS)
        );
        for (a, t) in TARGETS.iter().enumerate() {
            assert!(
                TARGETS[a + 1..]
                    .iter()
                    .all(|u| (u.nfr, u.case) != (t.nfr, t.case)),
                "{} {}",
                t.nfr,
                t.case
            );
        }
        // 決めた範囲（ADR-154）：ブラシは太さ 32px まで
        assert!(
            target(12, "stroke")
                .unwrap()
                .item
                .contains("太さ 32px まで")
        );
        assert!(stroke_in_scope(1) && stroke_in_scope(32));
        assert!(!stroke_in_scope(33) && !stroke_in_scope(64));
    }

    /// ワークロードの入力は決定的（同じシードなら同じ。スレッド数によらない）で、記述どおりの形。
    #[test]
    fn workloads_are_deterministic() {
        let a = sprite_batch(40, 3);
        assert_eq!(a, sprite_batch(40, 3));
        assert_ne!(a, sprite_batch(40, 4));
        for (i, g) in a.iter().enumerate() {
            let InputGen::PixelSprite { w, h, fmt, .. } = g else {
                panic!("{g:?}")
            };
            assert!((16..=256).contains(w) && (16..=256).contains(h));
            let want = if i % 2 == 0 {
                PixelFormat::Rgba8
            } else {
                PixelFormat::Indexed8
            };
            assert_eq!(*fmt, want);
        }
        let s = walk_stroke(5, 500, 4096, 4096, 12);
        assert_eq!(s, walk_stroke(5, 500, 4096, 4096, 12));
        assert_eq!(s.len(), 500);
        assert!(
            s.windows(2)
                .all(|p| (p[0].x - p[1].x).abs() <= 12 && (p[0].y - p[1].y).abs() <= 12)
        );
        assert!(
            s.iter()
                .all(|p| (0..4096).contains(&p.x) && (0..4096).contains(&p.y))
        );
        assert!(walk_stroke(5, 0, 10, 10, 3).is_empty());
        // 小さな画像では縁で止まる
        let tiny = walk_stroke(9, 200, 3, 2, 50);
        assert!(
            tiny.iter()
                .all(|p| (0..3).contains(&p.x) && (0..2).contains(&p.y))
        );
        let PaintAction::Stroke { points, brush, .. } = pen(s.clone(), 8, false, [1, 2, 3, 255])
        else {
            panic!()
        };
        assert_eq!((points.0.len(), brush.size), (500, 8));
        let audio = program_audio(8_000, 4).unwrap();
        // 超越関数は kura_engine::math なので、どの機械でも同じ値（凍結する）
        assert_eq!(
            audio.digest().unwrap().to_hex(),
            "e16cc7f3e2a2ab3d35484acdec20d06504c89555127608a1c1b96993b522a19e"
        );
        let Value::Audio(a) = &audio else { panic!() };
        assert_eq!((a.channels(), a.frames()), (2, 32_000));
        // 最初と最後の 1 秒は無音、途中は音がある
        assert!(a.to_planes().unwrap()[0][..8_000].iter().all(|v| *v == 0.0));
        assert!(
            a.to_planes().unwrap()[1][8_000..24_000]
                .iter()
                .any(|v| *v != 0.0)
        );
    }
}
