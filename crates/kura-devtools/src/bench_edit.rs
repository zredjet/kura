//! 編集のベンチ（`kura-devtools bench edit`。E30・requirements.md の NFR-11〜17・20〜25・27〜28・docs/editing.md §16・§18.9・§19.9・§20.8・§21.8・§22.7・§23.7・§24.7・§25.7・§26.7）。
//!
//! ```text
//! kura-devtools bench edit [--preview-threads 3] [--bulk-threads 3] [--threads 3,4,16] [--budget 4GiB]
//!                          [--photo <file>] [--quick] [--only 11,12] [--runs 3] [--json <file>] [--markdown <file|->]
//!                          [--audio-minutes 60]
//! ```
//!
//! - 判定の条件（ADR-154 (1)(c)）：プレビューのプールを `--preview-threads`（既定 3）、一括のプールを `--bulk-threads`
//!   （既定 3）にして判定する。`--threads` に並べた数でも回し、記録する（判定はしない）。プールと予算は kura-core の
//!   `EngineRuntime`（アプリと同じ構成）。コーデックはアプリと同じ組（`crate::app_codecs`）。
//! - 「エンジンの中」（NFR-11・12）：編集を受けてから、プレビューの値と変わったタイルの一覧ができるまで（セッションの編集操作・
//!   差分の計画・レベルの計画・予算の確保・表示の経路（`Engine::render_view`：前回の表示から変わったタイルだけを描き直す）。
//!   ダイジェスト・エンコード・IPC・WebKit を含めない）。
//! - 回数：NFR-11・12 は慣らし 10 回のあと 30 回（p50・p95。最近順位法）、NFR-13 は慣らし 2 回のあと 10 回・NFR-14 は
//!   慣らし 1 回のあと通し 3 回・NFR-15 は慣らし 1 回のあと 5 回（中央値・最大）。`--quick` は極小の大きさで 2 回ずつ
//!   （煙のテスト。debug でも回る）。`--runs` で全体を繰り返し、表・Markdown は回をまたいだ幅を出す。回の前後とケース
//!   ごとにロードアベレージ（`sysctl -n vm.loadavg`）を記録する。
//! - NFR-16：NFR-11・12・13・14・15 の判定の条件の最後の文書・結果を、別のエンジン・キャッシュなしの一括の経路（1・一括の数・
//!   16 スレッド）で作り直し、値のダイジェストと書き出しのバイト列が同じかを照合する。
//! - NFR-17：自分を子プロセスとして `/usr/bin/time -l` で起動し（`--child mem:<ケース>`）、peak memory footprint から基準
//!   （実行コンテキストを作るだけの子。保存はアプリのコーデックセットも作る子）を引いた量を予算・見積もりと比べる。小さい予算では
//!   落ちずに Limit になること。
//! - 写真のプレビュー（NFR-11 の 24MP）は縮小のレベルの計画（`Engine::plan_level`）で描き、レベル 2 で判定してレベル 1 も記録する
//!   （ケースの名前に `-level1`）。レベルの計画にできなければ等倍で描いて記録だけにする。実写真は `--photo` で渡す（なければ
//!   合成）。
//! - 音声のエディタ（NFR-11 の記録。M13 段 4C の F15。[`audio`]）：kura-core の `edit::editor` で n 分の WAV を開き、gain・
//!   フェードインの終わり・trim の終わり・ループ点の 1 操作の往復（編集操作 → 表示の区間の値）の p50／p95、開く時間、全体に効く編集操作の
//!   あとに波形のレベル・ラウドネスがバックグラウンド処理で揃うまでの時間を記録する（末尾にレート変換を足した gain の編集操作は範囲外の記録）。長さは `--audio-minutes`（1〜180 分。なければ NFR-11 の音声と同じ
//!   5 分。`--quick` は 2 秒）。入力は一時の場所の新しいライブラリにアプリの取り込みのジョブで入れる。
//! - ダイナミクス（M18 段 6。[`dynamics`]）：NFR-11 の短い音声のコンプ・リミッター・ダイナミック EQ の編集操作、NFR-23 の長い音声
//!   （5 分・60 分）の編集操作からストリーミング求解を終えるまで、NFR-24 の 60 分の FLAC の保存の差、NFR-25 の圧縮量のレベル（メーター・曲の全体・
//!   区切り）。`--only 23`・`24`・`25` で選ぶ（NFR-26 の画面の部分は自己点検 `edit-dynamics` で測る）。
//! - 画像の調整・効果・回転・自動補正（M19 段 8。[`adjust`]）：NFR-11 の 24MP レベル 2 プレビュー（典型 6 操作チェーン・16 ビット 65,536 × 3 LUT・
//!   ぼかし σ = 50/250・任意角度回転 `crop`/`expand`・自動補正引数変更、上流変更は範囲外の記録）と、NFR-27 の 24MP 等倍保存増分
//!   （JPEG q90 基準との差の中央値：`blur σ=50`・`blur σ=250`・`rotate 12.5° crop Lanczos3`、参考 2 件）。`--only 27` で選ぶ。
//! - 分岐多レイヤー・固定素材・色管理（M20 段 8。[`layers`]）：NFR-11 の 24MP レベル 2 プレビュー（10 レイヤー最上段・
//!   Display P3 作業色空間 10 レイヤー最上段・中段編集・20 レイヤー最上段）と、NFR-28 の 24MP 等倍保存増分（10 レイヤー・
//!   Display P3 10 レイヤー・20 レイヤー）。`--only 28` で選ぶ。
//! - 選択範囲とマスク（M21 段 7。[`masks`]）：NFR-11 の 24MP レベル 2 プレビュー（選択の編集操作 7 種＋整え、マスク付き調整・マスク整え・
//!   上流メインチェーンドラッグ）と NFR-16 決定性照合・参考保存記録。`--group masks` で絞れる。
//! - 変形 4 操作（M24 段 7。[`transform`]）：NFR-11 の 24MP レベル 2 プレビュー（自由変形単一＆10 層最上段 `SetMultiParams`、
//!   遠近の補正 `sliders`/`quad`、ワープ `3×3`/`8×8`、ゆがみ 64px 16 点チャンク追記 `push`/`twirlCw`/`reconstruct`）と
//!   NFR-16 決定性照合。`--group transform` で絞れる。
//! - 文字・図形・レイヤー効果（M25 段 7。[`text_shapes`]）：NFR-11 の 24MP レベル 2 プレビュー（横書き 40 文字ボックス・縦書き
//!   `vrt2`/`vert`・10 層最上段文字・大判角丸グラデ＋`outside` ストローク・16 頂点 3 次ベジェ複合パス破線・4 効果同時
//!   `effects_pad` 同期・文字＋効果連結ブランチ）と NFR-16 決定性照合。`--group text_shapes` で絞れる。
//! - 機械学習マスク編集（M26 段 5。[`ml`]）：NFR-11 の 24MP レベル 2 プレビュー（ML 固定 `Gray8` マスク＋非破壊背景削除の整え・
//!   ブラシ修正・被写体移動・差し替え背景調整・被写体カーブ調整・10 層最上段編集）と NFR-16 決定性照合。`--group ml` で絞れる。
//! - 出力：表（標準出力に 1 行ずつ）、`--json`（環境・回・レコード）、`--markdown`（architecture.md §13 の M9 の表の形）。

pub(crate) mod adjust;
pub(crate) mod audio;
pub(crate) mod batch;
pub(crate) mod dynamics;
mod editor;
pub(crate) mod eq;
pub(crate) mod layers;
pub(crate) mod masks;
mod mem;
pub(crate) mod ml;
mod report;
pub(crate) mod text_shapes;
pub(crate) mod transform;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use kura_core::edit::{EngineRuntime, RuntimeConfig};
use kura_engine::budget::{default_reserved, default_total};
use kura_engine::codec::{CodecSet, format_by_ext};
use kura_engine::doc::DecodeOptions;
use kura_engine::testgen::InputGen;
use kura_engine::{Limits, NoMonitor, Value};
use kura_test_support::testing::bench::cases::save_jpeg;
use serde_json::{Value as J, json};

use report::{Record, Report, emit};

const USAGE: &str = "使い方: kura-devtools bench edit [--preview-threads N] [--bulk-threads N] [--threads 3,4,16] \
                     [--budget <バイト|MiB|GiB>] [--photo <file>] [--quick] [--only 11,12,…] [--group editor,brush,adjust,layers,masks,transform,text_shapes,ml,…] \
                     [--runs N] [--json <file>] [--markdown <file|->] [--audio-minutes N]";

const MIB: u64 = 1 << 20;

/// `--audio-minutes` の上限（音声の長さの範囲の 3 時間）。
const MAX_AUDIO_MINUTES: u64 = 180;

/// 引数。
#[derive(Debug, Clone)]
pub(crate) struct Opts {
    pub preview_threads: usize,
    pub bulk_threads: usize,
    /// 記録のために回すスレッドの数（判定の数は別に足す）。
    pub threads: Vec<usize>,
    pub budget: Option<u64>,
    pub photo: Option<PathBuf>,
    pub quick: bool,
    /// 回す NFR（空ならすべて）。
    pub only: BTreeSet<u8>,
    /// 回すグループ（空ならすべて：`editor`・`brush`・`adjust`・`layers`・`masks`・`transform`・`text_shapes`・`ml`・`audio`・`eq`・`dynamics`・`batch`・`mem`）。
    pub groups: BTreeSet<String>,
    pub json: Option<PathBuf>,
    pub markdown: Option<PathBuf>,
    pub runs: usize,
    /// 子プロセスのケース（`mem:<ケース>`）。
    pub child: Option<String>,
    /// 子プロセスの入力のファイルと形式。
    pub input: Option<PathBuf>,
    pub format: Option<String>,
    /// 音声のエディタの長さ（分。なければ NFR-11 の音声と同じ長さ）。
    pub audio_minutes: Option<u64>,
}

fn number<T: std::str::FromStr>(name: &str, v: Option<&String>) -> Result<T, String> {
    v.and_then(|s| s.parse().ok())
        .ok_or_else(|| format!("{name} の値が読めません。{USAGE}"))
}

/// バイト数（`4GiB`・`512MiB`・`64KiB`・数字だけ）。
fn bytes(v: Option<&String>) -> Result<u64, String> {
    let s = v.ok_or_else(|| format!("--budget の値がありません。{USAGE}"))?;
    let (num, unit) = match s.find(|c: char| !c.is_ascii_digit()) {
        Some(i) => s.split_at(i),
        None => (s.as_str(), ""),
    };
    let n: u64 = num
        .parse()
        .map_err(|_| format!("--budget の値が読めません: {s}"))?;
    let scale = match unit.to_ascii_lowercase().as_str() {
        "" | "b" => 1,
        "k" | "kib" => 1 << 10,
        "m" | "mib" => MIB,
        "g" | "gib" => 1 << 30,
        _ => return Err(format!("--budget の単位が読めません: {s}")),
    };
    n.checked_mul(scale)
        .filter(|b| *b > 0)
        .ok_or_else(|| format!("--budget の値が大きすぎるか 0 です: {s}"))
}

fn parse(args: &[String]) -> Result<Opts, String> {
    let mut o = Opts {
        preview_threads: 3,
        bulk_threads: 3,
        threads: Vec::new(),
        budget: None,
        photo: None,
        quick: false,
        only: BTreeSet::new(),
        groups: BTreeSet::new(),
        json: None,
        markdown: None,
        runs: 1,
        child: None,
        input: None,
        format: None,
        audio_minutes: None,
    };
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--preview-threads" => o.preview_threads = number(arg, it.next())?,
            "--bulk-threads" => o.bulk_threads = number(arg, it.next())?,
            "--threads" => {
                let list = it
                    .next()
                    .ok_or_else(|| format!("--threads の値がありません。{USAGE}"))?;
                o.threads = list
                    .split(',')
                    .map(|n| n.trim().parse::<usize>().ok().filter(|n| *n > 0))
                    .collect::<Option<Vec<_>>>()
                    .ok_or_else(|| format!("--threads の値が読めません: {list}"))?;
            }
            "--budget" => o.budget = Some(bytes(it.next())?),
            "--photo" => o.photo = it.next().map(PathBuf::from),
            "--quick" => o.quick = true,
            "--only" => {
                let list = it
                    .next()
                    .ok_or_else(|| format!("--only の値がありません。{USAGE}"))?;
                for n in list.split(',') {
                    let nfr = n
                        .trim()
                        .trim_start_matches("NFR-")
                        .parse::<u8>()
                        .ok()
                        .filter(|n| {
                            (11..=17).contains(n)
                                || (20..=22).contains(n)
                                || (23..=25).contains(n)
                                || *n == 27
                                || *n == 28
                        })
                        .ok_or_else(|| {
                            format!(
                                "--only は 11〜17・20〜25・27〜28 です（19・21 の画面の項目と 26 は画面で測る）: {list}"
                            )
                        })?;
                    o.only.insert(nfr);
                }
            }
            "--group" => {
                const VALID: &[&str] = &[
                    "editor",
                    "brush",
                    "adjust",
                    "layers",
                    "masks",
                    "transform",
                    "text_shapes",
                    "ml",
                    "audio",
                    "eq",
                    "dynamics",
                    "batch",
                    "mem",
                ];
                let list = it
                    .next()
                    .ok_or_else(|| format!("--group の値がありません。{USAGE}"))?;
                for g in list.split(',') {
                    let name = g.trim();
                    if !VALID.contains(&name) {
                        return Err(format!("--group は {} です: {list}", VALID.join("・")));
                    }
                    o.groups.insert(name.to_string());
                }
            }
            "--json" => o.json = it.next().map(PathBuf::from),
            "--markdown" => o.markdown = it.next().map(PathBuf::from),
            "--runs" => o.runs = number::<usize>(arg, it.next())?.max(1),
            "--child" => o.child = it.next().cloned(),
            "--in" => o.input = it.next().map(PathBuf::from),
            "--format" => o.format = it.next().cloned(),
            "--audio-minutes" => {
                // 音声の長さの範囲（3 時間。ADR-175）。48 kHz で WAV に書ける 372 分より小さい
                let m = number::<u64>(arg, it.next())?;
                if !(1..=MAX_AUDIO_MINUTES).contains(&m) {
                    return Err(format!(
                        "--audio-minutes は 1〜{MAX_AUDIO_MINUTES} です。{USAGE}"
                    ));
                }
                o.audio_minutes = Some(m);
            }
            other => return Err(format!("未知の引数です: {other}。{USAGE}")),
        }
    }
    if o.preview_threads == 0 || o.bulk_threads == 0 {
        return Err(format!("スレッドの数は 1 以上です。{USAGE}"));
    }
    Ok(o)
}

/// 大きさと回数（`--quick` は極小で 2 回ずつ）。
#[derive(Debug, Clone)]
pub(crate) struct Sizes {
    pub pixel: u32,
    pub audio_rate: u32,
    pub audio_secs: usize,
    pub photo: (u32, u32),
    pub canvas: u32,
    pub priors: Vec<usize>,
    pub stroke_sizes: Vec<u8>,
    pub nearest_sides: Vec<u32>,
    pub nearest_strokes: Vec<u8>,
    pub edit_n: usize,
    pub edit_warmup: usize,
    pub save_n: usize,
    pub save_warmup: usize,
    pub bulk_items: usize,
    pub bulk_n: usize,
    pub bulk_warmup: usize,
    pub analysis_rate: u32,
    pub analysis_secs: usize,
    pub analysis_n: usize,
    pub analysis_warmup: usize,
    pub mem_canvas: u32,
    pub mem_prior: usize,
    pub mem_strokes: usize,
    pub limit_save_budget: u64,
    pub limit_editor_budget: u64,
    /// イコライザ（M17 段 9）：編集操作ごとに正で描く短い音声の長さ（秒。8 段の境 約 18.6 秒の内）。
    pub eq_short_secs: u64,
    /// 計算コストの大きい音声の長さ（秒。quick の 8 kHz でも境の外になる長さ）と NFR-20 の目標のケース。
    pub eq_long: Vec<(u64, &'static str)>,
    /// 長い音声で引数を変えて解き終えるまでを測る回数。
    pub eq_rounds: usize,
    /// 保存（NFR-22）の長さ（秒）と回数。
    pub eq_save_secs: u64,
    pub eq_save_n: usize,
    /// ダイナミクス（M18 段 6）：`--quick` のときの、編集操作ごとに正で描く短い音声の長さ（秒。NFR-11 に含める）。`--quick` で
    /// ないときは使わず、ケースごとに編集操作の中で解く境の近くの長さ（`dynamics::short_secs`）で測る。
    pub dyn_short_secs: u64,
    /// 計算コストの大きい音声の長さ（秒）と、目標のケースの長さのラベル（`5min`・`60min`。NFR-23・25）。
    pub dyn_long: Vec<(u64, &'static str)>,
    /// 長い音声で引数を変えて解き終えるまでを測る回数（NFR-23）。
    pub dyn_rounds: usize,
    /// 保存（NFR-24）の長さ（秒）と回数。
    pub dyn_save_secs: u64,
    pub dyn_save_n: usize,
}

impl Sizes {
    fn new(quick: bool) -> Self {
        if quick {
            Self {
                pixel: 64,
                audio_rate: 8_000,
                audio_secs: 2,
                photo: (120, 80),
                canvas: 128,
                priors: vec![0, 20],
                // 64px は範囲外の記録の経路（NFR-12 は 32px まで）を通すため
                stroke_sizes: vec![1, 8, 64],
                nearest_sides: vec![32],
                nearest_strokes: vec![8],
                edit_n: 2,
                edit_warmup: 1,
                save_n: 2,
                save_warmup: 0,
                bulk_items: 20,
                bulk_n: 2,
                bulk_warmup: 0,
                analysis_rate: 8_000,
                analysis_secs: 3,
                analysis_n: 2,
                analysis_warmup: 0,
                mem_canvas: 128,
                mem_prior: 20,
                mem_strokes: 2,
                limit_save_budget: 16 << 10,
                limit_editor_budget: 8 << 10,
                eq_short_secs: 2,
                eq_long: vec![(150, "eq-settle-5min")],
                eq_rounds: 1,
                eq_save_secs: 30,
                eq_save_n: 1,
                dyn_short_secs: 2,
                dyn_long: vec![(150, "5min")],
                dyn_rounds: 1,
                dyn_save_secs: 30,
                dyn_save_n: 1,
            }
        } else {
            Self {
                pixel: 2048,
                audio_rate: 44_100,
                audio_secs: 300,
                photo: (
                    kura_test_support::testing::bench::PHOTO_W,
                    kura_test_support::testing::bench::PHOTO_H,
                ),
                canvas: 4096,
                priors: vec![0, 999, 50_000],
                stroke_sizes: vec![1, 8, 32, 64],
                nearest_sides: vec![1024, 2048],
                nearest_strokes: vec![8, 32],
                edit_n: 30,
                edit_warmup: kura_test_support::testing::bench::WARMUP,
                save_n: 10,
                save_warmup: 2,
                bulk_items: 1_000,
                bulk_n: 3,
                bulk_warmup: 1,
                analysis_rate: 44_100,
                analysis_secs: 300,
                analysis_n: 5,
                analysis_warmup: 1,
                mem_canvas: 4096,
                mem_prior: 999,
                mem_strokes: 20,
                limit_save_budget: 128 * MIB,
                limit_editor_budget: 64 * MIB,
                eq_short_secs: 15,
                eq_long: vec![(300, "eq-settle-5min"), (3600, "eq-settle-60min")],
                eq_rounds: 5,
                eq_save_secs: 3600,
                eq_save_n: 3,
                dyn_short_secs: 0,
                dyn_long: vec![(300, "5min"), (3600, "60min")],
                dyn_rounds: 3,
                dyn_save_secs: 3600,
                dyn_save_n: 3,
            }
        }
    }
}

/// 写真の入力（合成か `--photo` の実写真）。ファイルに書いたものを保存のベンチが読む。
#[derive(Clone)]
pub(crate) struct Photo {
    /// 表の注（「合成」「実写真（名前）」）。
    pub label: String,
    /// ケースの名前の後ろに付けるもの（合成は空、実写真は `-photo`）。
    pub suffix: &'static str,
    pub path: PathBuf,
    pub format: &'static str,
    pub value: Value,
}

/// ベンチの状態（回をまたいで持つもの）。
pub(crate) struct Ctx {
    pub opts: Opts,
    pub sizes: Sizes,
    pub run: usize,
    pub records: Vec<Record>,
    /// アプリと同じコーデックセット。
    pub codecs: CodecSet,
    /// 書き出しのバイト列の照合に使う固定のセット（NFR-16）。
    pub pinned: CodecSet,
    pub tmp: PathBuf,
    synthetic: Option<Photo>,
    real: Option<Photo>,
    /// 音声のエディタのライブラリ（場所・アイテム・レートと長さ。はじめの 1 回だけ作る）。
    /// 取り込んだ音声のライブラリ（レート・フレームの数ごと。回をまたいで使い回す）。
    audio_libs: Vec<(PathBuf, i64, u32, u64)>,
}

impl Ctx {
    /// レコードを足して、表の行を出す。
    pub fn push(&mut self, r: Record) {
        emit(&r.line());
        self.records.push(r);
    }

    /// 回す NFR か。
    pub fn wants(&self, nfr: u8) -> bool {
        self.opts.only.is_empty() || self.opts.only.contains(&nfr)
    }

    /// 回すグループか（`--group` 未指定ならすべて）。
    pub fn wants_group(&self, name: &str) -> bool {
        self.opts.groups.is_empty() || self.opts.groups.contains(name)
    }

    /// 予算の全体（`--budget` か、物理メモリからの既定）。
    pub fn budget_total(&self) -> u64 {
        self.opts
            .budget
            .unwrap_or_else(|| default_total(kura_mac::physical_memory()))
    }

    /// プレビュー・一括のプールをどちらも `threads` にした実行コンテキスト。
    pub fn runtime(&self, threads: usize) -> Result<EngineRuntime, String> {
        runtime(threads, threads, self.opts.budget)
    }

    /// エディタの NFR（11・12）を回すスレッドの数：判定の数と `--threads`。
    pub fn preview_set(&self) -> Vec<usize> {
        let mut s: BTreeSet<usize> = self.opts.threads.iter().copied().collect();
        s.insert(self.opts.preview_threads);
        s.into_iter().collect()
    }

    /// 一括の NFR（13〜15）を回すスレッドの数：判定の数と `--threads`。
    pub fn bulk_set(&self) -> Vec<usize> {
        let mut s: BTreeSet<usize> = self.opts.threads.iter().copied().collect();
        s.insert(self.opts.bulk_threads);
        s.into_iter().collect()
    }

    /// 一括の経路で作り直すスレッドの数（NFR-16）。
    pub fn check_threads(&self) -> Vec<usize> {
        let s: BTreeSet<usize> = [1, self.opts.bulk_threads, 16].into_iter().collect();
        s.into_iter().collect()
    }

    /// 合成の写真（24MP。`--quick` は極小）を作り、アプリの JPEG（q90）でファイルに書く（はじめの 1 回だけ）。
    pub fn synthetic(&mut self) -> Result<&Photo, String> {
        if self.synthetic.is_none() {
            let (w, h) = self.sizes.photo;
            let value = InputGen::Photo { w, h, seed: 7 }
                .generate()
                .map_err(|e| e.to_string())?;
            let (bytes, _) = self
                .codecs
                .encode_bytes(&value, "jpeg", &save_jpeg(), &NoMonitor)
                .map_err(|e| e.to_string())?;
            let path = self.tmp.join("synthetic.jpg");
            std::fs::write(&path, &bytes).map_err(|e| e.to_string())?;
            self.synthetic = Some(Photo {
                label: format!("合成の写真 {w}×{h}"),
                suffix: "",
                path,
                format: "jpeg",
                value,
            });
        }
        self.synthetic
            .as_ref()
            .ok_or_else(|| "合成の写真を作れません".to_string())
    }

    /// 音声のエディタのライブラリ（`ctx.tmp` の下。レート `rate`・長さ `frames` の WAV を書いて取り込む。はじめの 1 回だけ）。
    pub fn audio_library(&mut self, rate: u32, frames: u64) -> Result<(PathBuf, i64), String> {
        if let Some((lib, item, _, _)) = self
            .audio_libs
            .iter()
            .find(|(_, _, r, f)| (*r, *f) == (rate, frames))
        {
            return Ok((lib.clone(), *item));
        }
        let root = self.tmp.join(format!("audio-editor-{rate}-{frames}"));
        let src = root.join("src");
        std::fs::create_dir_all(&src).map_err(|e| e.to_string())?;
        let started = Instant::now();
        audio::write_wav(&src.join("long.wav"), rate, frames)?;
        let lib = root.join("bench.kuralib");
        let item = audio::prepare_library(&lib, &src)?;
        // 取り込んだら元の WAV は要らない（ライブラリがコピーを持つ）
        let _ = std::fs::remove_dir_all(&src);
        emit(&format!(
            "音声のエディタ：{frames} フレームの WAV を書いて取り込んだ（{:.1} 秒）",
            started.elapsed().as_secs_f64()
        ));
        self.audio_libs.push((lib.clone(), item, rate, frames));
        Ok((lib, item))
    }

    /// `--photo` の実写真（なければ None）。
    pub fn real(&self) -> Option<&Photo> {
        self.real.as_ref()
    }

    /// 写真のプレビュー・メモリのケースに使う写真（実写真があればそれ）。
    pub fn photo(&mut self) -> Result<&Photo, String> {
        if self.real.is_some() {
            return self
                .real
                .as_ref()
                .ok_or_else(|| "実写真がありません".to_string());
        }
        self.synthetic()
    }
}

/// プレビュー・一括のプールと予算の実行コンテキスト（予算は `budget`、なければ物理メモリからの既定）。
pub(crate) fn runtime(
    preview: usize,
    bulk: usize,
    budget: Option<u64>,
) -> Result<EngineRuntime, String> {
    EngineRuntime::new(&RuntimeConfig {
        physical_memory: kura_mac::physical_memory(),
        budget,
        preview_threads: Some(preview),
        bulk_threads: Some(bulk),
        ..RuntimeConfig::default()
    })
    .map_err(|e| e.to_string())
}

/// 単調に増えるナノ秒の時計（`testing::bench::measure` に渡す）。
pub(crate) fn clock() -> impl Fn() -> u64 {
    let start = Instant::now();
    move || u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX)
}

/// コマンドの標準出力（失敗したら None）。
fn command(cmd: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(cmd).args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// ロードアベレージ（1・5・15 分）。`sysctl -n vm.loadavg`（`{ 4.52 5.01 5.33 }`）か `uptime` から。
pub(crate) fn loadavg() -> Option<[f64; 3]> {
    let text = command("sysctl", &["-n", "vm.loadavg"]).or_else(|| {
        command("uptime", &[]).and_then(|u| {
            u.split("averages:")
                .nth(1)
                .or_else(|| u.split("average:").nth(1))
                .map(str::to_string)
        })
    })?;
    let nums: Vec<f64> = text
        .split(|c: char| c.is_whitespace() || c == ',' || c == '{' || c == '}')
        .filter_map(|s| s.parse().ok())
        .collect();
    match nums.as_slice() {
        [a, b, c, ..] => Some([*a, *b, *c]),
        _ => None,
    }
}

/// 1 分のロードアベレージ。
pub(crate) fn load1() -> Option<f64> {
    loadavg().map(|l| l[0])
}

fn env_json(opts: &Opts, budget: u64) -> J {
    let sysctl = |k: &str| command("sysctl", &["-n", k]);
    json!({
        "cpu": sysctl("machdep.cpu.brand_string").unwrap_or_else(|| "不明".into()),
        "cores": std::thread::available_parallelism().map(|n| n.get()).unwrap_or(0),
        "perf_cores": sysctl("hw.perflevel0.physicalcpu").and_then(|s| s.parse::<u64>().ok()),
        "eff_cores": sysctl("hw.perflevel1.physicalcpu").and_then(|s| s.parse::<u64>().ok()),
        "memory_bytes": kura_mac::physical_memory(),
        "os": command("sw_vers", &["-productVersion"]),
        "commit": command("git", &["rev-parse", "--short", "HEAD"]),
        "build": if cfg!(debug_assertions) { "debug" } else { "release" },
        "preview_threads": opts.preview_threads,
        "bulk_threads": opts.bulk_threads,
        "threads": opts.threads,
        "budget_bytes": budget,
        "reserved_bytes": default_reserved(budget),
        "quick": opts.quick,
        "photo": opts.photo.as_ref().map(|p| p.display().to_string()),
        "runs": opts.runs,
        "only": opts.only,
        "groups": opts.groups,
    })
}

/// `--photo` を読む（形式は拡張子から。アプリと同じコーデックセット）。
fn load_photo(codecs: &CodecSet, path: &Path) -> Result<Photo, String> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default();
    let format = format_by_ext(ext)
        .map(|f| f.id)
        .ok_or_else(|| format!("{} の形式が分かりません", path.display()))?;
    let (value, _) = codecs
        .decode_path(
            path,
            format,
            &DecodeOptions::default(),
            &Limits::default(),
            &NoMonitor,
        )
        .map_err(|e| format!("{} を読めません: {e}", path.display()))?;
    Ok(Photo {
        label: format!(
            "実写真 {}",
            path.file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default()
        ),
        suffix: "-photo",
        path: path.to_path_buf(),
        format,
        value,
    })
}

/// `bench edit` の入口。
pub fn run(args: &[String]) -> Result<(), String> {
    let opts = parse(args)?;
    if cfg!(debug_assertions) && !opts.quick {
        return Err(
            "bench edit は release で回してください（cargo run --release -p kura-devtools -- bench edit）。\
             debug では --quick だけ回せます"
                .into(),
        );
    }
    if let Some(child) = &opts.child {
        return mem::child(&opts, child);
    }
    static RUN_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = RUN_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = std::env::temp_dir().join(format!("kura-bench-edit-{}-{seq}", std::process::id()));
    std::fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
    let result = run_all(opts, &tmp);
    // 一時のファイルは計測し終えたら消す（失敗しても結果は返す）
    let _ = std::fs::remove_dir_all(&tmp);
    result
}

fn run_all(opts: Opts, tmp: &Path) -> Result<(), String> {
    // アプリと同じ組（SVG の文字はシステムのフォントで描き、SVG は別のプロセスで読む）
    let codecs = crate::app_codecs(&tmp.join("codec"));
    let real = match &opts.photo {
        Some(p) => Some(load_photo(&codecs, p)?),
        None => None,
    };
    let mut ctx = Ctx {
        sizes: Sizes::new(opts.quick),
        opts,
        run: 0,
        records: Vec::new(),
        codecs,
        pinned: CodecSet::pinned(),
        tmp: tmp.to_path_buf(),
        synthetic: None,
        real,
        audio_libs: Vec::new(),
    };
    let budget = ctx.budget_total();
    let env = env_json(&ctx.opts, budget);
    emit(&format!(
        "bench edit：{}・{} コア・{}・プレビュー {} スレッド・一括 {} スレッド・記録 {:?}・予算 {} MiB・{}={}{}",
        env["cpu"].as_str().unwrap_or("不明"),
        env["cores"],
        env["build"].as_str().unwrap_or(""),
        ctx.opts.preview_threads,
        ctx.opts.bulk_threads,
        ctx.opts.threads,
        budget / MIB,
        kura_mac::SPACE_EFFICIENT_ENV,
        std::env::var(kura_mac::SPACE_EFFICIENT_ENV).unwrap_or_else(|_| "なし".into()),
        if ctx.opts.quick { "・--quick" } else { "" }
    ));
    let mut runs = Vec::new();
    for run in 0..ctx.opts.runs {
        ctx.run = run;
        let before = loadavg();
        let started = Instant::now();
        emit(&format!(
            "== {} 回目（ロードアベレージ {:?}）==",
            run + 1,
            before
        ));
        run_once(&mut ctx)?;
        let after = loadavg();
        runs.push(json!({
            "run": run,
            "loadavg_before": before,
            "loadavg_after": after,
            "seconds": started.elapsed().as_secs_f64(),
        }));
    }
    let report = Report {
        env,
        runs,
        records: std::mem::take(&mut ctx.records),
    };
    let md = report.markdown();
    if let Some(path) = &ctx.opts.json {
        let text = serde_json::to_string_pretty(&report.to_json()).map_err(|e| e.to_string())?;
        std::fs::write(path, text).map_err(|e| format!("{} に書けません: {e}", path.display()))?;
    }
    // Markdown は表のあとに出す（`--markdown <file>` ならファイルにも書く。`-` は出すだけ）
    if let Some(p) = &ctx.opts.markdown
        && p.as_os_str() != "-"
    {
        std::fs::write(p, &md).map_err(|e| format!("{} に書けません: {e}", p.display()))?;
    }
    emit("");
    emit(&md);
    Ok(())
}

/// 全体を 1 回。NFR-16 は、照合する相手（11〜15）のケースを回しながら記録する（16 だけを選んだときは時間を記録しない）。
fn run_once(ctx: &mut Ctx) -> Result<(), String> {
    let check = ctx.wants(16);
    if ctx.wants_group("editor") && (ctx.wants(11) || check) {
        editor::preview(ctx, ctx.wants(11), check)?;
    }
    if ctx.wants_group("adjust") && (ctx.wants(11) || ctx.wants(27) || check) {
        adjust::bench(ctx, check)?;
    }
    if ctx.wants_group("layers") && (ctx.wants(11) || ctx.wants(28) || check) {
        layers::bench(ctx, check)?;
    }
    if ctx.wants_group("masks") && (ctx.wants(11) || check) {
        masks::bench(ctx, check)?;
    }
    if ctx.wants_group("transform") && (ctx.wants(11) || check) {
        transform::bench(ctx, check)?;
    }
    if ctx.wants_group("text_shapes") && (ctx.wants(11) || check) {
        text_shapes::bench(ctx, check)?;
    }
    if ctx.wants_group("ml") && (ctx.wants(11) || check) {
        ml::bench(ctx, check)?;
    }
    if ctx.wants_group("audio") && ctx.wants(11) {
        audio::bench(ctx)?;
    }
    // イコライザ（M17 段 9）：短い音声の編集操作（NFR-11）・長い音声の編集操作（NFR-20）・スペクトルの記録（NFR-21）・保存（NFR-22）
    if ctx.wants_group("eq") && (ctx.wants(11) || ctx.wants(20) || ctx.wants(21) || ctx.wants(22)) {
        eq::bench(ctx)?;
    }
    if ctx.wants_group("dynamics")
        && (ctx.wants(11) || ctx.wants(23) || ctx.wants(24) || ctx.wants(25))
    {
        dynamics::bench(ctx)?;
    }
    if ctx.wants_group("editor") && (ctx.wants(12) || check) {
        editor::paint(ctx, ctx.wants(12), check)?;
    } else if ctx.wants_group("brush") && (ctx.wants(12) || check) {
        editor::paint_m23(ctx, ctx.wants(12), check)?;
    }
    if ctx.wants_group("batch") && (ctx.wants(13) || check) {
        batch::save(ctx, ctx.wants(13), check)?;
    }
    if ctx.wants_group("batch") && (ctx.wants(14) || check) {
        batch::bulk(ctx, ctx.wants(14), check)?;
    }
    if ctx.wants_group("batch") && (ctx.wants(15) || check) {
        batch::analysis(ctx, ctx.wants(15), check)?;
    }
    if ctx.wants_group("mem") && ctx.wants(17) {
        mem::memory(ctx)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn arguments_are_parsed() {
        let o = parse(&args(
            "--preview-threads 4 --bulk-threads 12 --threads 3,4,16 --budget 2GiB --quick --only 11,NFR-17 --runs 3 --json a.json --markdown - --audio-minutes 60",
        ))
        .unwrap();
        assert_eq!(o.audio_minutes, Some(60));
        assert_eq!((o.preview_threads, o.bulk_threads), (4, 12));
        assert_eq!(o.threads, vec![3, 4, 16]);
        assert_eq!(o.budget, Some(2 << 30));
        assert!(o.quick);
        assert_eq!(o.only, BTreeSet::from([11, 17]));
        assert_eq!(
            parse(&args("--only 27,28")).unwrap().only,
            BTreeSet::from([27, 28])
        );
        assert_eq!(
            parse(&args("--group masks,layers,transform,text_shapes,ml"))
                .unwrap()
                .groups,
            BTreeSet::from([
                "masks".to_string(),
                "layers".to_string(),
                "transform".to_string(),
                "text_shapes".to_string(),
                "ml".to_string()
            ])
        );
        assert!(parse(&args("--group bogus")).is_err());
        assert_eq!(o.runs, 3);
        assert_eq!(o.markdown, Some(PathBuf::from("-")));
        let d = parse(&[]).unwrap();
        assert_eq!((d.preview_threads, d.bulk_threads, d.runs), (3, 3, 1));
        assert!(d.only.is_empty() && d.threads.is_empty());
        assert_eq!(d.audio_minutes, None);
        assert_eq!(bytes(Some(&"512MiB".into())).unwrap(), 512 * MIB);
        assert_eq!(bytes(Some(&"64k".into())).unwrap(), 64 << 10);
        assert_eq!(bytes(Some(&"1000".into())).unwrap(), 1000);
        for bad in [
            "--only 99",
            "--only 10",
            "--threads 3,0",
            "--budget 4XB",
            "--budget 0",
            "--preview-threads 0",
            "--audio-minutes 0",
            "--audio-minutes 181",
            "--audio-minutes x",
            "--what",
        ] {
            assert!(parse(&args(bad)).is_err(), "{bad}");
        }
        assert!(parse(&args("--only 99")).unwrap_err().contains("--only"));
    }

    #[test]
    fn thread_sets_include_the_judged_counts() {
        let opts = parse(&args("--threads 4,16 --bulk-threads 12")).unwrap();
        let ctx = Ctx {
            sizes: Sizes::new(true),
            opts,
            run: 0,
            records: Vec::new(),
            codecs: CodecSet::pinned(),
            pinned: CodecSet::pinned(),
            tmp: PathBuf::new(),
            synthetic: None,
            real: None,
            audio_libs: Vec::new(),
        };
        assert_eq!(ctx.preview_set(), vec![3, 4, 16]);
        assert_eq!(ctx.bulk_set(), vec![4, 12, 16]);
        assert_eq!(ctx.check_threads(), vec![1, 12, 16]);
        assert!(ctx.wants(11) && ctx.wants(17));
    }

    #[test]
    fn loadavg_reads_three_numbers() {
        // macOS では sysctl、ほかでは uptime から読める（どちらもなければ None で、表は「不明」）
        if let Some(l) = loadavg() {
            assert!(l.iter().all(|v| *v >= 0.0));
        }
    }
}
