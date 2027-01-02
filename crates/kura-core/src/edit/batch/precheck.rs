//! 一括の事前チェック（M14 段 5。docs/editing.md §14.2「事前チェック」、ADR-195・196）。
//!
//! 適用するシートが、投入前に「適用できるか・出力の形・失うもの・見積もり・スキップする理由」を出すための確認。描かない：アイテム
//! ごとに、一括の 1 件と同じ順に確認する（スキップする規則 → 結び付けがなければ末尾に連結して出力の形式と種類 → 保存が読むのと同じ
//! 入力の形 → 結び付けがあれば末尾に連結して結び付け → compile とライター → 保存と同じ式のメモリの見積もり）。ジョブにはしない
//! （利用者がその場で待つ確認。spawn_blocking で動かし、進捗は呼び出し側がイベントで送り、シートを閉じたら中止する。ADR-195）。
//! 見出しの読み取りに必要な量は対話の枠で待たずに確保し、今は空いていなければそのアイテムは「確認しきれなかった」（Busy）に入れる（適用する
//! 側に数え、適用するときに確認する）。終わりからの秒で長さが見出しで決まらない音声（MP3・AAC）は、見出しの上限の長さで形式・ライター・
//! 失うもの・見積もりを確認し、「確認しきれなかった」（NoLength）にも入れる（ストリーミングで数えるのは適用するとき）。
//!
//! 結果は群にまとめ、アイテムは ID の列だけを返す（10 万件でも詳細を JS に載せない）：適用する・スキップする／失敗する見込み（理由ごと。
//! 言葉は一括の行と同じ）・確認しきれなかった・出力の形式ごと（代わりの形式か・例 3 件・大きさや長さが変わる件数）・失うもの（種類と
//! 形式ごと）・編集済みの文書の末尾に連結するもの・ディスクの目安・メモリの最大・結び付けで読む値の例 3 件・レシピの旧バージョンのフラグ・ライブラリにない
//! アイテム。ディスクの新しいファイルは、元のファイルの大きさを値の大きさ（画素数・長さ × チャンネル）の比で伸ばした目安（形式による
//! 圧縮の違いは見ない）。上書きは、今のファイル（バージョン 1 以上のヘッド）が置き換わって 7 日残る分（`replaced_bytes`。元はいつも残すので
//! 数えない）も出す。

use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use kura_engine::budget::{Class, Lease, MemoryBudget};
use kura_engine::codec::anchor;
use kura_engine::codec::formats::{AlphaCaps, MetaCaps, format_by_id};
use kura_engine::doc::{FormatChoice, Graph, InputId, InputRole, OutputId};
use kura_engine::recipe::{BindError, PreAnalysisStep, Recipe, RecipeNote, bound_json};
use kura_engine::render::estimate::{EstimateSpec, Sink, Source};
use kura_engine::value::PixelFormat;
use kura_engine::{Dim, EngineError, Monitor, Shape};
use rusqlite::OptionalExtension;
use serde_json::json;

use super::super::batch_plan::decide_unwritable_fallbacks;
use super::merge::{MergeRequest, merge_skip, plan_sheet, read_piece};
use super::{
    BatchMode, BatchRequest, InputRead, ShapeHooks, Skip, bind_skip, dedup, facts_of, head_doc,
    read_input_shape, resolve, skip_rules,
};
use crate::edit::save::{Flow, lru_bytes, streams, verify_bytes};
use crate::edit::{EngineRuntime, EngineServices, versions};
use crate::import::{MediaKind, format_id};
use crate::library::Library;
use crate::{CoreError, Result};

/// 結び付けで読む値の例・出力の形の例の数。
const EXAMPLES: usize = 3;

/// 事前チェックの場（中止と進み）。
pub struct PrecheckCx<'a> {
    /// 真になったら止める（`precheck` は `Canceled` を返す）。
    pub canceled: &'a AtomicBool,
    /// 済んだ件数と全体（1 件ごとに呼ぶ。送る間隔は呼び出し側が間引く）。
    pub progress: &'a (dyn Fn(u64, u64) + Sync),
}

/// 事前チェックの結果（モジュールの説明）。
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Precheck {
    /// 確認した件数（重なりを除いた選んだアイテムのうち、ライブラリにあるもの。一括の行の数と同じ）。
    pub total: u64,
    /// ライブラリにないアイテム（選んだ順。一括は行を入れない）。
    pub missing: Vec<i64>,
    /// 適用する見込みのアイテム（選んだ順。確認できなかったものを含む）。
    pub apply: Vec<i64>,
    /// スキップする・失敗する見込み（理由ごと。最初に出た順）。
    pub skips: Vec<PrecheckGroup>,
    /// 適用する件数に含めたが、確認しきれなかったもの（理由ごと）：予算が空いていなくて形を読めなかった（Busy。出力の形・失うもの・
    /// 見積もりもない）、終わりからの秒の長さが適用するときに決まる（NoLength。形式・ライター・失うもの・見積もりは見出しの上限の
    /// 長さで確認し、`outputs`・`losses` にも入る）。
    pub unchecked: Vec<PrecheckGroup>,
    /// 適用する見込みのものの出力（形式ごと）。
    pub outputs: Vec<OutputGroup>,
    /// 失うもの（種類と形式ごと）。
    pub losses: Vec<LossGroup>,
    /// 編集済み（ヘッドがバージョン 1 以上）で、今の内容に続けて適用するもの。
    pub composed: Vec<i64>,
    pub disk: DiskEstimate,
    /// 1 件を適用する間のメモリの見積もりの最大（バイト。確認したものだけ）。
    pub memory_peak: u64,
    /// メモリの予算の全体（バイト）。
    pub memory_budget: u64,
    /// 結び付けで読む値の例（結び付けのあるレシピだけ。最初の数件）。
    pub bound: Vec<BoundExample>,
    /// レシピの今のバージョンでない操作のフラグ（docs/editing.md §8.4）。
    pub notes: Vec<RecipeNote>,
    /// N → 1 のシートの見込み（[`precheck_merge`]。1 件ずつの一括は None）。
    pub sheet: Option<SheetInfo>,
    /// レシピが必要とする Core ML モデルが未導入・破損している場合の案内文（`ApplySheet` で設定導線を表示）。
    pub model_unavailable: Option<String>,
}

/// N → 1 のシートの見込み（大きさ・フレームの数は、形を読めたものから。上限しか分からなければ上限）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SheetInfo {
    pub width: u64,
    pub height: u64,
    /// 並べるフレームの数（アニメは全フレーム）。
    pub frames: u64,
    pub columns: u32,
    /// セル（選択のキャンバス）の大きさ。
    pub cell_w: u64,
    pub cell_h: u64,
    /// 大きさ・フレームの数が上限しか分からない（読むまで決まらない）。
    pub approximate: bool,
}

/// 理由ごとの群。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrecheckGroup {
    /// `skipped`・`failed`（適用するときの行の状態）。確認できなかったものは `pending`。
    pub state: String,
    /// 理由の code（一括の行の code と同じ。docs/editing.md §14.2）。
    pub code: String,
    /// 理由の言葉（同じ code でも言葉が違えば別の群）。
    pub message: String,
    pub items: Vec<i64>,
}

/// 出力の形式ごとの群。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputGroup {
    /// 書く形式の ID。
    pub format: String,
    /// 別名で、レシピの形式に書けないので代わりの形式で作る。
    pub fallback: bool,
    pub items: Vec<i64>,
    /// 元の形 → 出力の形の例（最初の数件）。
    pub examples: Vec<ShapeChange>,
    /// 今の大きさ・長さから変わる件数。
    pub resized: u64,
}

/// 元の形 → 出力の形。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShapeChange {
    pub item_id: i64,
    pub from: ShapeInfo,
    pub to: ShapeInfo,
}

/// 形の要約（大きさ・長さが上限しか分からなければ None）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShapeInfo {
    Image {
        w: Option<u64>,
        h: Option<u64>,
        /// フレームの列の数（1 枚の画像は None）。
        frames: Option<u64>,
    },
    Audio {
        rate: u32,
        channels: u16,
        frames: Option<u64>,
    },
}

impl ShapeInfo {
    fn of(shape: &Shape) -> Self {
        match *shape {
            Shape::Image { w, h, .. } => Self::Image {
                w: exact(w),
                h: exact(h),
                frames: None,
            },
            Shape::Frames { count, w, h, .. } => Self::Image {
                w: exact(w),
                h: exact(h),
                frames: Some(count.max()),
            },
            Shape::Audio {
                rate,
                channels,
                frames,
            } => Self::Audio {
                rate,
                channels,
                frames: exact(frames),
            },
            Shape::Font { .. } | Shape::Lut { .. } => Self::Image {
                w: None,
                h: None,
                frames: None,
            },
        }
    }
}

fn exact(d: Dim) -> Option<u64> {
    match d {
        Dim::Exact(n) => Some(n),
        _ => None,
    }
}

/// 失うもの（書く形式のライターの保存できるもので決める。描かないので「ありうる」もの）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Loss {
    /// 非可逆の形式に書く（書くたびに少し劣化する）。
    Lossy,
    /// 透明を持てる出力を、透明を持てない形式に書く（描かないので内容は見ない。透明な画素があればライターが拒否し、そのアイテムは
    /// 失敗する：JPEG は「先に背景を合成してください」）。
    Alpha,
    /// 半透明を持てる出力を、透明か不透明かだけの形式（GIF）に書く。
    SemiAlpha,
    /// 16 ビットの出力を、8 ビットまでの形式に書く。
    HighBits,
    /// 色の数に上限のある形式（GIF は 256 色）に、パレットでない出力を書く（減色する）。
    Colors { max: u32 },
    /// ループ点（試聴のループの設定）のある音声を、ループ点を保存できない形式に書く。
    LoopPoints,
    /// 上書きで大きさ・長さが変わり、素材の設定（格子・ピボット・試聴のループ）が合わなくなりうる（設定は変えない）。
    Settings,
}

/// 失うものの群。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LossGroup {
    pub loss: Loss,
    /// 書く形式（素材の設定は形式によらないので空）。
    pub format: String,
    pub items: Vec<i64>,
}

/// ディスクの目安（バイト）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DiskEstimate {
    /// 新しく書くファイルの目安の合計（モジュールの説明）。
    pub new_bytes: u64,
    /// 上書きで置き換わる今のファイルの合計（7 日残してから片付ける。バージョン 1 以上のヘッドだけ）。
    pub replaced_bytes: u64,
}

/// 結び付けで読む値の例（`recipe::bound_json` の JSON。読んだ値と書いた値）。
#[derive(Debug, Clone, PartialEq)]
pub struct BoundExample {
    pub item_id: i64,
    pub bound: serde_json::Value,
}

/// 1 件の見込み。
enum Verdict {
    Skip(Skip),
    Unchecked {
        code: &'static str,
        message: String,
        composed: bool,
        estimate: Bytes,
    },
    Apply(Box<Applies>),
}

/// ディスクの目安の 1 件分。
#[derive(Debug, Clone, Copy, Default)]
struct Bytes {
    new: u64,
    replaced: u64,
}

/// 適用する見込みの 1 件。
struct Applies {
    composed: bool,
    format: String,
    fallback: bool,
    change: (ShapeInfo, ShapeInfo),
    resized: bool,
    losses: Vec<(Loss, String)>,
    bytes: Bytes,
    peak: u64,
    bound: Option<serde_json::Value>,
    /// 適用する件数に含めるが、確認しきれなかったこと（複数可：無音トリム・終わりからの秒・ML 推論）。
    notes: Vec<(&'static str, String)>,
    /// BiRefNet スロットのうちキャッシュ未ヒットの可能性がある（事前チェック警告の要否判定）。
    birefnet_uncached: bool,
}

/// 要求 `req` の事前チェック（モジュールの説明）。レシピに適用できない理由がある・N → 1 のレシピ・元に戻した一括のコピーは
/// Invalid、別名の名前の型が空なら Invalid、`cx.canceled` で止めたら Canceled。
pub fn precheck(
    library: &Library,
    engine: &EngineServices,
    req: &BatchRequest,
    cx: &PrecheckCx<'_>,
) -> Result<Precheck> {
    let db = library.db();
    let runtime = engine.runtime()?.clone();
    let resolved = resolve(db, &runtime, req.source)?;
    let save_as = match &req.mode {
        BatchMode::Overwrite => false,
        BatchMode::SaveAs { name } => {
            if name.trim().is_empty() {
                return Err(CoreError::Invalid("別名の名前の型が空です".into()));
            }
            true
        }
    };
    let drafts = if save_as {
        super::super::batch_plan::BatchSkipPolicy::for_save_as().skip_drafts
    } else {
        super::super::batch_plan::BatchSkipPolicy::for_overwrite(req.include_drafts).skip_drafts
    };
    let (items, missing) = split_missing(db, &req.items, "適用する")?;
    let total = items.len() as u64;
    let one = OneCx {
        library,
        engine,
        runtime: &runtime,
        recipe: &resolved.recipe,
        save_as,
        drafts,
        canceled: cx.canceled,
    };
    let verdicts = fan_out(
        &items,
        runtime.bulk_threads(),
        cx,
        &|item| one.check(item),
        &|| Verdict::Skip(internal()),
    )?;
    let mut any_birefnet_uncached = false;
    for verdict in &verdicts {
        match verdict {
            Verdict::Apply(a) if a.birefnet_uncached => {
                any_birefnet_uncached = true;
                break;
            }
            Verdict::Unchecked { .. } => {
                any_birefnet_uncached = true;
                break;
            }
            _ => {}
        }
    }
    let model_unavailable = if any_birefnet_uncached {
        birefnet_model_unavailable(engine, &resolved.recipe)
    } else {
        None
    };
    let mut out = Precheck {
        total,
        missing,
        memory_budget: runtime.budget().total(),
        notes: resolved.notes,
        model_unavailable,
        ..Precheck::default()
    };
    for (item, verdict) in items.iter().zip(verdicts) {
        out.add(*item, verdict);
    }
    Ok(out)
}

fn birefnet_model_unavailable(engine: &EngineServices, recipe: &Recipe) -> Option<String> {
    if !recipe
        .ml_inputs
        .iter()
        .any(|s| s.generator == "coreml.birefnet/1")
    {
        return None;
    }
    super::birefnet_unavailable_reason(engine)
}

/// N → 1 の 1 件の見込み。
enum PieceVerdict {
    Skip(Skip),
    /// 予算が空いていなくて形を読めなかった（並べる側に数える）。
    Busy,
    Go {
        shape: Shape,
        format: &'static str,
        size: u64,
    },
}

/// N → 1（スプライトシート）の事前チェック（docs/editing.md §14.2「N → 1」）：元ごとに一括と同じスキップする規則を見て今の内容の形を
/// 読み（対話の枠。空いていなければ Busy で並べる側）、形を読めたものでシートを計画する（大きさ・セル・メモリ。シートにならない・
/// 予算を超えるなら、どの元も一括と同じ理由で失敗の見込み）。名前が空・どれもライブラリにないなら Invalid、中止なら Canceled。
pub fn precheck_merge(
    library: &Library,
    engine: &EngineServices,
    req: &MergeRequest,
    cx: &PrecheckCx<'_>,
) -> Result<Precheck> {
    let db = library.db();
    let runtime = engine.runtime()?.clone();
    if req.name.trim().is_empty() {
        return Err(CoreError::Invalid("シートの名前が空です".into()));
    }
    req.sheet
        .validate()
        .map_err(|e| crate::edit::from_engine("シートの引数が正しくありません", e))?;
    let (items, missing) = split_missing(db, &req.items, "並べる")?;
    let check = |item: i64| -> Result<PieceVerdict> {
        let head = match merge_skip(engine, db, item) {
            Ok(head) => head,
            Err(skip) => return Ok(PieceVerdict::Skip(skip)),
        };
        let hooks = PrecheckShape {
            mon: CancelMon(cx.canceled),
            budget: runtime.budget(),
            denied: std::cell::Cell::new(false),
        };
        match read_piece(engine, library, 0, item, &head, &hooks) {
            Ok(Flow::Go(p)) => Ok(PieceVerdict::Go {
                shape: p.read.shape,
                format: p.read.format,
                size: p.size,
            }),
            Ok(Flow::Stop(_)) => Err(CoreError::Canceled),
            Err(_) if hooks.denied.get() => Ok(PieceVerdict::Busy),
            Err(e @ CoreError::Unfit(_)) => {
                Ok(PieceVerdict::Skip(Skip::skipped("Kind", e.to_string())))
            }
            Err(e) => Ok(PieceVerdict::Skip(Skip::failed(&e))),
        }
    };
    let verdicts = fan_out(&items, runtime.bulk_threads(), cx, &check, &|| {
        PieceVerdict::Skip(internal())
    })?;
    let mut out = Precheck {
        total: items.len() as u64,
        missing,
        memory_budget: runtime.budget().total(),
        ..Precheck::default()
    };
    let mut go: Vec<(i64, Shape, &'static str, u64)> = Vec::new();
    for (item, v) in items.iter().zip(verdicts) {
        match v {
            PieceVerdict::Skip(skip) => {
                push_group(&mut out.skips, skip.state, &skip.code, skip.message, *item)
            }
            PieceVerdict::Busy => {
                out.apply.push(*item);
                push_group(
                    &mut out.unchecked,
                    "pending",
                    "Busy",
                    "メモリが空いていないので、作るときに確認します".into(),
                    *item,
                );
            }
            PieceVerdict::Go {
                shape,
                format,
                size,
            } => {
                out.apply.push(*item);
                go.push((*item, shape, format, size));
            }
        }
    }
    if go.is_empty() {
        return Ok(out);
    }
    let pieces: Vec<(Shape, &'static str, u64)> =
        go.iter().map(|(_, s, f, z)| (*s, *f, *z)).collect();
    match plan_sheet(engine, &pieces, &req.sheet) {
        Ok(sp) => {
            let (first, first_shape) = (go[0].0, go[0].1);
            out.outputs.push(OutputGroup {
                format: "png".into(),
                fallback: false,
                items: out.apply.clone(),
                examples: vec![ShapeChange {
                    item_id: first,
                    from: ShapeInfo::of(&first_shape),
                    to: ShapeInfo::of(&sp.out),
                }],
                resized: 0,
            });
            out.memory_peak = sp.need;
            let sizes = go.iter().fold(0u64, |a, (_, _, _, z)| a.saturating_add(*z));
            let values = go
                .iter()
                .fold(0u64, |a, (_, s, _, _)| a.saturating_add(s.value_bytes()));
            out.disk.new_bytes = scaled(sizes, values, sp.out.value_bytes());
            let (cell_w, cell_h, frames, exact_sel) = match sp.selection {
                Shape::Frames { count, w, h, .. } => (
                    w.max(),
                    h.max(),
                    count.max(),
                    matches!((count, w, h), (Dim::Exact(_), Dim::Exact(_), Dim::Exact(_))),
                ),
                _ => (0, 0, 0, false),
            };
            let (width, height, exact_out) = match sp.out {
                Shape::Image { w, h, .. } => (
                    w.max(),
                    h.max(),
                    matches!((w, h), (Dim::Exact(_), Dim::Exact(_))),
                ),
                _ => (0, 0, false),
            };
            out.sheet = Some(SheetInfo {
                width,
                height,
                frames,
                columns: sp.columns,
                cell_w,
                cell_h,
                approximate: !(exact_sel && exact_out) || !out.unchecked.is_empty(),
            });
        }
        // シートにならない・予算を超える：一括と同じく、読めたどの元も同じ理由で失敗
        Err(e) => {
            for (item, ..) in &go {
                out.apply.retain(|a| a != item);
                push_group(&mut out.skips, "failed", e.code(), e.to_string(), *item);
            }
        }
    }
    Ok(out)
}

/// 選んだアイテムを、ライブラリにあるもの（重なりを除いて選んだ順）とないものに分ける（一括も行を入れない）。どれもなければ
/// 一括と同じく Invalid（`verb` は「適用する」「並べる」）。
fn split_missing(db: &crate::db::Db, req: &[i64], verb: &str) -> Result<(Vec<i64>, Vec<i64>)> {
    let mut items = Vec::new();
    let mut missing = Vec::new();
    db.read(|c| {
        let mut exists = c.prepare_cached("SELECT 1 FROM items WHERE id = ?1")?;
        for id in dedup(req) {
            if exists.query_row([id], |_| Ok(())).optional()?.is_some() {
                items.push(id);
            } else {
                missing.push(id);
            }
        }
        Ok(())
    })?;
    if items.is_empty() {
        return Err(CoreError::Invalid(if missing.is_empty() {
            format!("{verb}アイテムがありません")
        } else {
            format!("{verb}アイテムがありません（どれもライブラリにありません）")
        }));
    }
    Ok((items, missing))
}

/// 1 件の panic の見込み。
fn internal() -> Skip {
    Skip {
        state: "failed",
        code: "Internal".into(),
        message: "確認する途中で内部エラーが起きました".into(),
    }
}

/// `items` を `k` 本のワーカーで 1 件ずつ `check` し、選んだ順の結果を返す。進捗は 1 件ごと、`cx.canceled` で止め（Canceled）、
/// `check` のエラーは全体のエラー。1 件の panic は `on_panic` の結果にする（一括のワーカーと同じ。全体を落とさない）。
fn fan_out<T: Send>(
    items: &[i64],
    k: usize,
    cx: &PrecheckCx<'_>,
    check: &(dyn Fn(i64) -> Result<T> + Sync),
    on_panic: &(dyn Fn() -> T + Sync),
) -> Result<Vec<T>> {
    let total = items.len() as u64;
    let k = k.max(1).min(items.len().max(1));
    let next = AtomicUsize::new(0);
    let done = AtomicUsize::new(0);
    let results: Mutex<Vec<Option<T>>> = Mutex::new((0..items.len()).map(|_| None).collect());
    let failure: Mutex<Option<CoreError>> = Mutex::new(None);
    std::thread::scope(|s| {
        for _ in 0..k {
            s.spawn(|| {
                loop {
                    if cx.canceled.load(Ordering::Acquire) {
                        return;
                    }
                    let i = next.fetch_add(1, Ordering::AcqRel);
                    let Some(&item) = items.get(i) else { return };
                    let checked =
                        catch_unwind(AssertUnwindSafe(|| check(item))).unwrap_or_else(|_| {
                            tracing::error!(item, "事前チェックの 1 件が panic しました");
                            Ok(on_panic())
                        });
                    match checked {
                        Ok(v) => {
                            if let Ok(mut all) = results.lock()
                                && let Some(slot) = all.get_mut(i)
                            {
                                *slot = Some(v);
                            }
                        }
                        Err(e) => {
                            if let Ok(mut f) = failure.lock() {
                                f.get_or_insert(e);
                            }
                            cx.canceled.store(true, Ordering::Release);
                            return;
                        }
                    }
                    let n = done.fetch_add(1, Ordering::AcqRel) + 1;
                    (cx.progress)(n as u64, total);
                }
            });
        }
    });
    if let Some(e) = failure.into_inner().ok().flatten() {
        return Err(e);
    }
    if cx.canceled.load(Ordering::Acquire) {
        return Err(CoreError::Canceled);
    }
    results
        .into_inner()
        .map_err(|_| CoreError::Invalid("事前チェックの結果のロックが壊れました".into()))?
        .into_iter()
        .map(|v| v.ok_or(CoreError::Canceled))
        .collect()
}

impl Precheck {
    fn add(&mut self, item: i64, verdict: Verdict) {
        match verdict {
            Verdict::Skip(skip) => {
                push_group(&mut self.skips, skip.state, &skip.code, skip.message, item)
            }
            Verdict::Unchecked {
                code,
                message,
                composed,
                estimate,
            } => {
                self.apply.push(item);
                if composed {
                    self.composed.push(item);
                }
                self.disk.new_bytes = self.disk.new_bytes.saturating_add(estimate.new);
                self.disk.replaced_bytes =
                    self.disk.replaced_bytes.saturating_add(estimate.replaced);
                push_group(&mut self.unchecked, "pending", code, message, item);
            }
            Verdict::Apply(a) => {
                self.apply.push(item);
                if a.composed {
                    self.composed.push(item);
                }
                for (code, message) in &a.notes {
                    push_group(&mut self.unchecked, "pending", code, message.clone(), item);
                }
                self.disk.new_bytes = self.disk.new_bytes.saturating_add(a.bytes.new);
                self.disk.replaced_bytes =
                    self.disk.replaced_bytes.saturating_add(a.bytes.replaced);
                self.memory_peak = self.memory_peak.max(a.peak);
                if let Some(bound) = a.bound
                    && self.bound.len() < EXAMPLES
                {
                    self.bound.push(BoundExample {
                        item_id: item,
                        bound,
                    });
                }
                let group = match self
                    .outputs
                    .iter_mut()
                    .find(|g| g.format == a.format && g.fallback == a.fallback)
                {
                    Some(g) => g,
                    None => {
                        self.outputs.push(OutputGroup {
                            format: a.format.clone(),
                            fallback: a.fallback,
                            items: Vec::new(),
                            examples: Vec::new(),
                            resized: 0,
                        });
                        let last = self.outputs.len() - 1;
                        &mut self.outputs[last]
                    }
                };
                group.items.push(item);
                if group.examples.len() < EXAMPLES {
                    group.examples.push(ShapeChange {
                        item_id: item,
                        from: a.change.0,
                        to: a.change.1,
                    });
                }
                if a.resized {
                    group.resized += 1;
                }
                for (loss, format) in a.losses {
                    match self
                        .losses
                        .iter_mut()
                        .find(|g| g.loss == loss && g.format == format)
                    {
                        Some(g) => g.items.push(item),
                        None => self.losses.push(LossGroup {
                            loss,
                            format,
                            items: vec![item],
                        }),
                    }
                }
            }
        }
    }
}

fn push_group(
    groups: &mut Vec<PrecheckGroup>,
    state: &str,
    code: &str,
    message: String,
    item: i64,
) {
    match groups
        .iter_mut()
        .find(|g| g.state == state && g.code == code && g.message == message)
    {
        Some(g) => g.items.push(item),
        None => groups.push(PrecheckGroup {
            state: state.to_string(),
            code: code.to_string(),
            message,
            items: vec![item],
        }),
    }
}

/// 1 件を確認する場（ワーカーが共有する）。
struct OneCx<'a> {
    library: &'a Library,
    engine: &'a EngineServices,
    runtime: &'a EngineRuntime,
    recipe: &'a Recipe,
    save_as: bool,
    drafts: bool,
    canceled: &'a AtomicBool,
}

/// 事前チェックの見出しの読み方：止める指示はシートの中止、予算は対話の枠（待たない）、フラグは置かない。
struct PrecheckShape<'a> {
    mon: CancelMon<'a>,
    budget: &'a Arc<MemoryBudget>,
    /// 予算が空いていなくて読めなかった。
    denied: std::cell::Cell<bool>,
}

struct CancelMon<'a>(&'a AtomicBool);

impl Monitor for CancelMon<'_> {
    fn canceled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

impl ShapeHooks for PrecheckShape<'_> {
    fn monitor(&self) -> &dyn Monitor {
        &self.mon
    }

    fn acquire(&self, bytes: u64) -> std::result::Result<Lease, EngineError> {
        if self.mon.canceled() {
            return Err(EngineError::Canceled);
        }
        // 今は空いていないだけなら「確認できなかった」、予算の全体を超えるなら適用するときも失敗する（TooLarge）
        match self.budget.try_acquire(bytes, Class::Interactive)? {
            Some(lease) => Ok(lease),
            None => {
                self.denied.set(true);
                Err(EngineError::Limit("メモリが空いていません".into()))
            }
        }
    }

    fn mark(&self, _decoding: bool) -> Result<()> {
        Ok(())
    }

    fn log(&self, line: &str) {
        tracing::debug!("{line}");
    }
}

/// 入力の形の読みの結果。
enum Read {
    Go(Box<InputRead>),
    /// 予算が今は空いていない（確認できなかった）。
    Denied,
    /// 読めない（適用するときも同じエラーで失敗する）。
    Failed(CoreError),
}

impl OneCx<'_> {
    /// 1 件の見込み（エラーは事前チェックそのものの失敗。アイテムのエラーは Verdict に入れる）。一括の 1 件と同じ順に確認する：
    /// 結び付けがなければ、末尾に連結してから形を読む前に出力の形式と種類を照合し（保存の段 0）、あれば先に形を読んで結び付ける
    /// （段 2）。そのあと compile とライター（保存の段 1・2）。
    fn check(&self, item: i64) -> Result<Verdict> {
        let db = self.library.db();
        let head = match skip_rules(self.engine, db, item, self.drafts) {
            Ok(head) => head,
            Err(skip) => return Ok(Verdict::Skip(skip)),
        };
        let composed = head.version > 0;
        let (cur_size, cur_w, cur_h, cur_ms): (i64, Option<i64>, Option<i64>, Option<i64>) = db
            .read(|c| {
                Ok(c.prepare_cached(
                    "SELECT size_bytes, width, height, duration_ms FROM items WHERE id = ?1",
                )?
                .query_row([item], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
                .optional()?
                .unwrap_or((0, None, None, None)))
            })?;
        let Some(original) = db.read(|c| versions::original(c, item))? else {
            return Ok(Verdict::Skip(Skip::skipped(
                "Gone",
                "アイテムがありません".into(),
            )));
        };
        let replaced = if !self.save_as && head.version > 0 {
            u64::try_from(cur_size).unwrap_or(0)
        } else {
            0
        };
        let rough = Bytes {
            new: u64::try_from(original.size_bytes).unwrap_or(0),
            replaced,
        };
        let unchecked = |code: &'static str, message: &str| {
            Ok(Verdict::Unchecked {
                code,
                message: message.to_string(),
                composed,
                estimate: rough,
            })
        };
        let Some(source_format) = format_id(&original.ext) else {
            return Ok(Verdict::Skip(Skip::failed(&CoreError::Unsupported(
                format!("元の形式（{}）を読めません", original.ext),
            ))));
        };
        let head_doc = match head_doc(db, self.runtime, item, head.version) {
            Ok(g) => g,
            Err(e) => return Ok(Verdict::Skip(Skip::failed(&e))),
        };
        let facts = db.read(|c| facts_of(c, item))?;
        // ファイルのループ点（解析の事実。解析していなければ分からないので言わない）
        let file_loop = db
            .read(|c| crate::asset::get(c, item))
            .map(|a| a.facts.is_some_and(|f| f.audio.has_loop == Some(true)))
            .unwrap_or(false);
        let busy = "メモリが空いていないので、適用するときに確認します";
        let has_audio_trim = self
            .recipe
            .pre_steps
            .iter()
            .any(|s| matches!(s, PreAnalysisStep::AudioTrimSilence { .. }));
        let mut notes: Vec<(&'static str, String)> = Vec::new();
        if has_audio_trim {
            notes.push((
                "AudioTrimSilence",
                "無音の自動トリム範囲は、適用するときに解析して決めます".into(),
            ));
        }
        let mut birefnet_uncached = false;
        let mut ml_extra_bytes = 0u64;
        // 記号 ML 入力スロットがある場合、事前チェックでは head_doc の既存 Fixed 実形状を含めた
        // コンパイル後出力形状から Recipe::precheck_shapes でプレースホルダ Gray8 形へ展開する。
        let (graph, bound, read, compile_shapes) = if self.recipe.has_ml_inputs() {
            for slot in &self.recipe.ml_inputs {
                let parsed_gen = crate::ml_worker::MlGenerator::parse(&slot.generator);
                if matches!(
                    parsed_gen,
                    Some(crate::ml_worker::MlGenerator::Lama | crate::ml_worker::MlGenerator::Sam2)
                ) {
                    return Ok(Verdict::Skip(Skip::skipped(
                        "Unsupported",
                        format!("一括処理は ML 生成器 {} に対応していません", slot.generator),
                    )));
                }
                let is_empty_obj = slot.params_json.as_object().is_some_and(|o| o.is_empty());
                if matches!(
                    parsed_gen,
                    Some(
                        crate::ml_worker::MlGenerator::Foreground
                            | crate::ml_worker::MlGenerator::Person
                            | crate::ml_worker::MlGenerator::BiRefNet
                    )
                ) && !is_empty_obj
                {
                    return Ok(Verdict::Skip(Skip::skipped(
                        "Unsupported",
                        format!(
                            "ML 生成器 {} では空以外のパラメータを指定できません",
                            slot.generator
                        ),
                    )));
                }
            }
            let read = match self.read(item, &head_doc)? {
                Read::Go(read) => read,
                Read::Denied => return unchecked("Busy", busy),
                Read::Failed(e) => return Ok(Verdict::Skip(Skip::failed(&e))),
            };
            let head_shapes = match self.head_input_shapes(&head_doc, read.shape) {
                Ok(s) => s,
                Err(skip) => return Ok(Verdict::Skip(skip)),
            };
            let primary_out_shape = if head.version > 0 {
                let head_plan = match self.runtime.bulk(|e| e.compile(&head_doc, &head_shapes)) {
                    Ok(p) => p,
                    Err(issues) => {
                        return Ok(Verdict::Skip(Skip::skipped(
                            "NotApplicable",
                            format!("文書を描けません：{issues}"),
                        )));
                    }
                };
                match head_plan.output_shapes().first().map(|(_, s)| *s) {
                    Some(s) => s,
                    None => {
                        return Ok(Verdict::Skip(Skip::failed(&CoreError::Invalid(
                            "文書に出力がありません".into(),
                        ))));
                    }
                }
            } else {
                read.shape
            };
            let Shape::Image { w, h, .. } = primary_out_shape else {
                return Ok(Verdict::Skip(Skip::skipped(
                    "NotApplicable",
                    "ML マスク処理は 1 枚の静止画だけに適用できます".into(),
                )));
            };
            let (Some(w_px), Some(h_px)) = (exact(w), exact(h)) else {
                return Ok(Verdict::Skip(Skip::skipped(
                    "NotApplicable",
                    "ML マスク処理の寸法が確定していません".into(),
                )));
            };
            let (max_dim, max_pixels) = (
                u64::from(crate::ml_worker::wire::MAX_DIM),
                crate::ml_worker::wire::MAX_PIXELS,
            );
            if w_px == 0
                || h_px == 0
                || w_px > max_dim
                || h_px > max_dim
                || w_px.saturating_mul(h_px) > max_pixels
            {
                return Ok(Verdict::Skip(Skip::skipped(
                    "NotApplicable",
                    format!("ML マスク処理の対応寸法外です（{w_px}×{h_px} px）"),
                )));
            }
            let recipe_shapes = self.recipe.precheck_shapes(&primary_out_shape);
            ml_extra_bytes =
                super::ml_extra_bytes(w_px.saturating_mul(h_px), self.recipe.ml_inputs.len());
            let has_birefnet = self
                .recipe
                .ml_inputs
                .iter()
                .any(|m| m.generator == "coreml.birefnet/1");
            if has_birefnet {
                let digest =
                    crate::ml_models::manifest::manifest(crate::ml_models::MlModelId::BiRefNet)
                        .manifest_digest();
                let params_str = format!(r#"{{"modelSha256":"{digest}"}}"#);
                let hk = super::head_recorded_input_key(
                    self.library,
                    self.runtime,
                    item,
                    head.version,
                    &head_doc,
                    &head_shapes,
                    (w_px, h_px),
                );
                birefnet_uncached = match hk {
                    Some(key) => self
                        .recipe
                        .ml_inputs
                        .iter()
                        .filter(|m| m.generator == "coreml.birefnet/1")
                        .any(|_| {
                            !matches!(
                                crate::edit::ml_assets::lookup_cached_by_input_key(
                                    self.library,
                                    &key,
                                    "coreml.birefnet/1",
                                    &params_str,
                                    Some((w_px as u32, h_px as u32)),
                                ),
                                Ok(Some(_))
                            )
                        }),
                    None => true,
                };
            }
            let ml_map = self.recipe.ml_slot_map();
            let fallback_mask = Shape::Image {
                w,
                h,
                fmt: PixelFormat::Gray8,
            };
            let placeholder_ml: Vec<kura_engine::recipe::MaterializedMl> = self
                .recipe
                .ml_inputs
                .iter()
                .map(|m| {
                    let shape = ml_map
                        .iter()
                        .find(|(_, spec)| spec.slot == m.slot)
                        .and_then(|(id, _)| recipe_shapes.get(id).copied())
                        .unwrap_or(fallback_mask);
                    kura_engine::recipe::MaterializedMl {
                        slot: m.slot.clone(),
                        hash: kura_engine::recipe::ml_slot_digest(&m.slot),
                        shape,
                    }
                })
                .collect();
            let instance = match self.runtime.bulk(|e| {
                e.instantiate_with_inputs(
                    &head_doc,
                    self.recipe,
                    &head_shapes,
                    &facts,
                    &placeholder_ml,
                    &[],
                )
            }) {
                Ok(inst) => inst,
                Err(e) => return Ok(Verdict::Skip(bind_skip(e))),
            };
            let mut shapes = BTreeMap::new();
            for slot in &instance.graph.inputs {
                if let Some(sh) = head_shapes.get(&slot.id) {
                    shapes.insert(slot.id, *sh);
                    continue;
                }
                match slot.role {
                    InputRole::Primary => {
                        shapes.insert(slot.id, read.shape);
                    }
                    InputRole::Fixed { hash } => {
                        if let Some(m) = placeholder_ml.iter().find(|m| m.hash == hash) {
                            shapes.insert(slot.id, m.shape);
                        } else {
                            return Ok(Verdict::Skip(Skip::failed(&CoreError::NotFound(
                                "固定の素材の形状を取得できません".into(),
                            ))));
                        }
                    }
                    InputRole::Selection => {}
                }
            }
            let bound = bound_json(&instance.bound)
                .ok()
                .and_then(|b| serde_json::from_slice(&b).ok());
            notes.push((
                "MlInference",
                "ML マスクは実行時に各画像へ自動推論（キャッシュ再利用あり）します".into(),
            ));
            (instance.graph, bound, read, shapes)
        } else if self.recipe.bindings.is_empty() {
            let instance = match self.runtime.bulk(|e| {
                if self.recipe.has_pre_steps() {
                    e.instantiate_with_inputs(
                        &head_doc,
                        self.recipe,
                        &BTreeMap::new(),
                        &facts,
                        &[],
                        &[],
                    )
                } else {
                    e.instantiate(&head_doc, self.recipe, &BTreeMap::new(), &facts)
                }
            }) {
                Ok(instance) => instance,
                Err(e) => return Ok(Verdict::Skip(bind_skip(e))),
            };
            // 形を読む前に、出力の形式と種類（ライターのない形式は、上書きなら読まずにスキップする。別名は代わりの形式で読む）
            match self.format_kind(&instance.graph, source_format, head.kind) {
                Ok(()) => {}
                Err(Attempt::Skip(skip)) => return Ok(Verdict::Skip(skip)),
                Err(Attempt::Unwritable(why)) if !self.save_as => {
                    return Ok(Verdict::Skip(Skip::skipped("FormatUnavailable", why)));
                }
                Err(Attempt::Unwritable(_)) => {}
            }
            let read = match self.read(item, &head_doc)? {
                Read::Go(read) => read,
                Read::Denied => return unchecked("Busy", busy),
                Read::Failed(e) => return Ok(Verdict::Skip(Skip::failed(&e))),
            };
            let shape = read.shape;
            (
                instance.graph,
                None,
                read,
                BTreeMap::from([(InputId(0), shape)]),
            )
        } else {
            let read = match self.read(item, &head_doc)? {
                Read::Go(read) => read,
                Read::Denied => return unchecked("Busy", busy),
                Read::Failed(e) => return Ok(Verdict::Skip(Skip::failed(&e))),
            };
            let shapes = BTreeMap::from([(InputId(0), read.shape)]);
            let (instance, shape) = match self.runtime.bulk(|e| {
                if self.recipe.has_pre_steps() {
                    e.instantiate_with_inputs(&head_doc, self.recipe, &shapes, &facts, &[], &[])
                } else {
                    e.instantiate(&head_doc, self.recipe, &shapes, &facts)
                }
            }) {
                Ok(instance) => (instance, read.shape),
                Err(BindError::NoLength { .. }) if read.stage.is_some() => {
                    // 適用するときはストリーミングで数えた長さで結び付ける。ここでは見出しの上限の長さで、形式・ライター・失うもの・
                    // 見積もりを確認する（結び付けた値と長さは適用するときに決まる）
                    notes.push((
                        "NoLength",
                        "終わりからの秒は、適用するときに元の長さを数えて決めます".into(),
                    ));
                    let upper = upper_bound(read.shape);
                    let shapes = BTreeMap::from([(InputId(0), upper)]);
                    match self.runtime.bulk(|e| {
                        if self.recipe.has_pre_steps() {
                            e.instantiate_with_inputs(
                                &head_doc,
                                self.recipe,
                                &shapes,
                                &facts,
                                &[],
                                &[],
                            )
                        } else {
                            e.instantiate(&head_doc, self.recipe, &shapes, &facts)
                        }
                    }) {
                        Ok(instance) => (instance, upper),
                        Err(e) => return Ok(Verdict::Skip(bind_skip(e))),
                    }
                }
                Err(e) => return Ok(Verdict::Skip(bind_skip(e))),
            };
            let bound = bound_json(&instance.bound)
                .ok()
                .and_then(|b| serde_json::from_slice(&b).ok());
            (
                instance.graph,
                bound,
                read,
                BTreeMap::from([(InputId(0), shape)]),
            )
        };
        let mut graph = graph;
        let shapes = compile_shapes;
        let compile_shape = shapes.get(&InputId(0)).copied().unwrap_or(read.shape);
        // 出力の形と形式（保存の段階 0〜2 と同じ確認。別名は代わりの形式も。一括と同じ順）
        let mut fallback = false;
        let (plan, out_shape, out_format, enc_opts) =
            match self.output(&graph, &shapes, source_format, head.kind) {
                Ok(out) => out,
                Err(Attempt::Skip(skip)) => return Ok(Verdict::Skip(skip)),
                Err(Attempt::Unwritable(why)) if !self.save_as => {
                    return Ok(Verdict::Skip(Skip::skipped("FormatUnavailable", why)));
                }
                Err(Attempt::Unwritable(why)) => {
                    let mut last = Err(Attempt::Unwritable(why));
                    for format in decide_unwritable_fallbacks(false, head.kind) {
                        if let Some(out) = graph.outputs.first_mut() {
                            out.format = FormatChoice::To {
                                format: (*format).into(),
                                options: json!({}),
                            };
                            out.quantize = None;
                        }
                        last = self.output(&graph, &shapes, source_format, head.kind);
                        if !matches!(last, Err(Attempt::Unwritable(_))) {
                            break;
                        }
                    }
                    fallback = true;
                    match last {
                        Ok(out) => out,
                        Err(Attempt::Skip(skip)) => return Ok(Verdict::Skip(skip)),
                        Err(Attempt::Unwritable(w)) => {
                            return Ok(Verdict::Skip(Skip::skipped("FormatUnavailable", w)));
                        }
                    }
                }
            };
        let codecs = self.engine.codecs();
        // 失うもの
        let caps = codecs
            .encoder(&out_format, &out_shape)
            .map(|e| e.caps(&out_format, &enc_opts));
        let resized = match (out_shape, cur_w, cur_h, cur_ms) {
            (Shape::Image { w, h, .. } | Shape::Frames { w, h, .. }, Some(cw), Some(ch), _) => {
                exact(w) != u64::try_from(cw).ok() || exact(h) != u64::try_from(ch).ok()
            }
            (
                Shape::Audio {
                    rate,
                    frames: Dim::Exact(n),
                    ..
                },
                _,
                _,
                Some(ms),
            ) if rate > 0 && !notes.iter().any(|(c, _)| *c == "NoLength") => {
                let out_ms = u128::from(n) * 1000 / u128::from(rate);
                out_ms.abs_diff(u128::try_from(ms).unwrap_or(0)) > 1
            }
            // 長さが上限しか分からない音声（MP3・AAC）は、元の見出しの長さと比べる（同じ上限なら変わらない）
            (Shape::Audio { frames, .. }, ..) => match read.shape {
                Shape::Audio { frames: from, .. } => frames != from,
                _ => true,
            },
            _ => false,
        };
        let has_settings = facts.grid.is_some()
            || facts.pivot.is_some()
            || (matches!(out_shape, Shape::Audio { .. }) && facts.loop_range.is_some());
        let space_reset = plan.has_space_reset(
            graph
                .outputs
                .first()
                .map_or(kura_engine::doc::OutputId(0), |o| o.id),
        );
        let mut losses: Vec<(Loss, String)> = losses_of(caps.as_ref(), &out_shape, file_loop)
            .into_iter()
            .map(|l| (l, out_format.clone()))
            .collect();
        let trim_moves_loop = has_audio_trim
            && matches!(out_shape, Shape::Audio { .. })
            && facts.loop_range.is_some();
        if !self.save_as && ((resized || space_reset) && has_settings || trim_moves_loop) {
            losses.push((Loss::Settings, String::new()));
        }
        // 見積もり（メモリ。保存と同じ式で、予算の全体を超えるなら適用するときに失敗する）
        let tasks = self.runtime.bulk_threads();
        let anchored = read.anchor.is_some();
        let in_shape = compile_shape;
        let mut peak = if streams(&codecs, head.kind, &out_format) {
            // ストリーミングで書く：ソースは LRU だけ持つ。再現しない読みでアンカーがなければ、昇格の照合の分
            let reproducible = read.stage.as_ref().is_none_or(|stage| {
                codecs
                    .decoders_for(source_format)
                    .iter()
                    .find(|d| d.id() == stage.id)
                    .is_none_or(|d| d.reproducible())
            });
            let promote = if !anchored && !reproducible {
                verify_bytes(&in_shape, tasks as u64, 32 << 20)
            } else {
                0
            };
            let spec = EstimateSpec::new(tasks as u64)
                .stream(OutputId(0))
                .digests(true)
                .input(
                    InputId(0),
                    Source::Lazy {
                        resident: lru_bytes(&in_shape, tasks),
                    },
                )
                .output(
                    OutputId(0),
                    Sink::Encode {
                        codecs: &codecs,
                        format: &out_format,
                        opts: &enc_opts,
                    },
                );
            self.runtime
                .bulk(|e| e.estimate(&plan, &spec, None))
                .map_or(0, |est| est.peak.max(promote))
        } else {
            let (source, path) = match &read.anchor {
                Some(path) => (
                    Source::Decoder {
                        decoder: &anchor::AnchorDecoder,
                        format: anchor::FORMAT,
                    },
                    path.as_path(),
                ),
                None => (
                    Source::Decode {
                        codecs: &codecs,
                        format: source_format,
                    },
                    read.path.as_path(),
                ),
            };
            let input_len = std::fs::metadata(path).map_or(0, |m| m.len());
            let spec = EstimateSpec::new(tasks as u64)
                .digests(true)
                .input(InputId(0), source)
                .input_len(InputId(0), input_len)
                .output(
                    OutputId(0),
                    Sink::Encode {
                        codecs: &codecs,
                        format: &out_format,
                        opts: &enc_opts,
                    },
                );
            // アンカーを作る読み（再現しないデコーダの形式で、アンカーがない）：読む持ち越し ＋ 値 ＋ 書いて読み直す分
            let may_anchor = !anchored
                && codecs
                    .decoders_for(source_format)
                    .iter()
                    .any(|d| !d.reproducible());
            self.runtime
                .bulk(|e| e.estimate(&plan, &spec, None))
                .map_or(0, |est| {
                    let anchor_need = if may_anchor {
                        est.carried_decode
                            .saturating_add(in_shape.value_bytes())
                            .saturating_add(anchor::work_bytes(&in_shape))
                    } else {
                        0
                    };
                    est.peak.max(anchor_need)
                })
        };
        if ml_extra_bytes > 0 {
            peak = peak.max(
                in_shape
                    .value_bytes()
                    .max(out_shape.value_bytes())
                    .saturating_add(ml_extra_bytes),
            );
        }
        if peak > self.runtime.budget().total() {
            return Ok(Verdict::Skip(Skip::failed(&CoreError::TooLarge(
                "メモリの予算を超える見込みなので、適用すると失敗します".into(),
            ))));
        }
        // ディスクの目安：元のファイルの大きさを値の大きさの比で伸ばす
        let new = scaled(
            u64::try_from(original.size_bytes).unwrap_or(0),
            read.shape.value_bytes(),
            out_shape.value_bytes(),
        );
        Ok(Verdict::Apply(Box::new(Applies {
            composed,
            format: out_format,
            fallback,
            change: (ShapeInfo::of(&read.shape), ShapeInfo::of(&out_shape)),
            resized,
            losses,
            bytes: Bytes { new, replaced },
            peak,
            bound,
            notes,
            birefnet_uncached,
        })))
    }

    /// `head_doc` の全入力スロット（既存 `InputRole::Fixed` の Gray8 マスク等を含む）の実形状を読む。
    fn head_input_shapes(
        &self,
        head_doc: &Graph,
        primary_shape: Shape,
    ) -> std::result::Result<BTreeMap<InputId, Shape>, Skip> {
        let db = self.library.db();
        let codecs = self.engine.codecs();
        let limits = self.runtime.bulk(|e| e.limits().clone());
        let mon = CancelMon(self.canceled);
        let mut out = BTreeMap::new();
        for slot in &head_doc.inputs {
            match slot.role {
                InputRole::Primary => {
                    out.insert(slot.id, primary_shape);
                }
                InputRole::Fixed { hash } => {
                    let (_, ext, _) = db
                        .read(|c| crate::library::ledger::blob_of(c, &hash.0))
                        .map_err(|e| Skip::failed(&e))?
                        .ok_or_else(|| {
                            Skip::failed(&CoreError::NotFound("固定の素材が見つかりません".into()))
                        })?;
                    let fmt = crate::edit::fixed_format_id(&ext).ok_or_else(|| {
                        Skip::skipped("NotApplicable", format!("固定の形式（{ext}）を読めません"))
                    })?;
                    let opt_digest = crate::edit::anchors::options_digest(&slot.decode)
                        .map_err(|e| Skip::failed(&e))?;
                    let shape = if let Some(a) = db
                        .read(|c| crate::edit::anchors::find(c, &hash.0, &opt_digest))
                        .map_err(|e| Skip::failed(&e))?
                    {
                        let ap = self.library.layout().content_path(&a.hash, &a.ext);
                        std::fs::File::open(&ap)
                            .map_err(EngineError::from)
                            .and_then(|f| anchor::shape(&mut std::io::BufReader::new(f), &limits))
                            .or_else(|_| {
                                let p = self.library.layout().content_path(&hash.0, &ext);
                                codecs
                                    .shape_path_monitored(&p, fmt, &slot.decode, &limits, &mon)
                                    .map(|(s, _)| s)
                            })
                    } else {
                        let p = self.library.layout().content_path(&hash.0, &ext);
                        codecs
                            .shape_path_monitored(&p, fmt, &slot.decode, &limits, &mon)
                            .map(|(s, _)| s)
                    }
                    .map_err(|e| {
                        Skip::failed(&crate::edit::from_engine(
                            "固定の素材の大きさを読めません",
                            e,
                        ))
                    })?;
                    out.insert(slot.id, shape);
                }
                InputRole::Selection => {
                    return Err(Skip::skipped(
                        "NotApplicable",
                        "選択入力には ML マスクを適用できません".into(),
                    ));
                }
            }
        }
        Ok(out)
    }

    /// 入力 0 の形を読む（一括と同じ読み方。予算は対話の枠で待たず、空いていなければ Denied。全体を超えるなら Failed）。
    fn read(&self, item: i64, head_doc: &Graph) -> Result<Read> {
        let hooks = PrecheckShape {
            mon: CancelMon(self.canceled),
            budget: self.runtime.budget(),
            denied: std::cell::Cell::new(false),
        };
        match read_input_shape(self.engine, self.library, item, head_doc, &hooks) {
            Ok(Flow::Go(read)) => Ok(Read::Go(Box::new(read))),
            Ok(Flow::Stop(_)) => Err(CoreError::Canceled),
            Err(_) if hooks.denied.get() => Ok(Read::Denied),
            Err(e) => Ok(Read::Failed(e)),
        }
    }

    /// 出力の形式と種類（保存の段 0：未知の形式は Unwritable、種類を変える形式は NotApplicable）。
    fn format_kind(
        &self,
        graph: &Graph,
        source_format: &str,
        kind: MediaKind,
    ) -> std::result::Result<(), Attempt> {
        let out_format = match graph.outputs.first().map(|o| &o.format) {
            Some(FormatChoice::To { format, .. }) => format.as_str(),
            Some(FormatChoice::Keep) | None => source_format,
        };
        let desc = format_by_id(out_format)
            .ok_or_else(|| Attempt::Unwritable(format!("出力の形式 {out_format} は未対応です")))?;
        if MediaKind::from(desc.item_kind) != kind {
            return Err(Attempt::Skip(Skip::skipped(
                "NotApplicable",
                CoreError::Unfit(format!(
                    "保存でアイテムの種類は変えられません（{} → {out_format}）",
                    kind.as_str()
                ))
                .to_string(),
            )));
        }
        Ok(())
    }

    /// 文書 `graph` の出力の形式と種類を照合し（[`Self::format_kind`]）、入力の形で compile して、ライターを確認する（保存の
    /// 段階 0〜2 と同じ順：描けない編集操作は NotApplicable、ライターがなければ Unwritable）。
    fn output(
        &self,
        graph: &Graph,
        shapes: &BTreeMap<InputId, Shape>,
        source_format: &str,
        kind: MediaKind,
    ) -> std::result::Result<Output, Attempt> {
        self.format_kind(graph, source_format, kind)?;
        let plan = self
            .runtime
            .bulk(|e| e.compile(graph, shapes))
            .map_err(|issues| {
                Attempt::Skip(Skip::skipped(
                    "NotApplicable",
                    CoreError::Unfit(format!("文書を描けません：{issues}")).to_string(),
                ))
            })?;
        let out_shape = plan
            .output_shapes()
            .first()
            .map(|(_, s)| *s)
            .ok_or_else(|| {
                Attempt::Skip(Skip::failed(&CoreError::Invalid(
                    "文書に出力がありません".into(),
                )))
            })?;
        let (out_format, enc_opts) = match graph.outputs.first().map(|o| &o.format) {
            Some(FormatChoice::To { format, options }) => (
                format.clone(),
                if options.is_null() {
                    json!({})
                } else {
                    options.clone()
                },
            ),
            Some(FormatChoice::Keep) | None => (source_format.to_string(), json!({})),
        };
        if self
            .engine
            .codecs()
            .encoder(&out_format, &out_shape)
            .is_none()
        {
            return Err(Attempt::Unwritable(format!(
                "この結果は {out_format} に書けません（保存する形式を選び直してください。音声の既定は Ogg Vorbis）"
            )));
        }
        Ok((plan, out_shape, out_format, enc_opts))
    }
}

/// 長さが上限しか分からない音声の形を、上限の長さで決まった形にする（事前チェックで形式・ライターを確認するため）。
fn upper_bound(shape: Shape) -> Shape {
    match shape {
        Shape::Audio {
            rate,
            channels,
            frames,
        } => Shape::Audio {
            rate,
            channels,
            frames: Dim::Exact(frames.max()),
        },
        other => other,
    }
}

/// 出力を確認できなかった理由。
enum Attempt {
    /// ライターがない（別名なら代わりの形式を試す）。
    Unwritable(String),
    /// このアイテムに適用できない・失敗する。
    Skip(Skip),
}

/// 確認した出力（計画・形・形式・設定）。
type Output = (kura_engine::render::Plan, Shape, String, serde_json::Value);

/// `size` を `to / from` の比で伸ばす（`from` が 0 なら `size`）。
fn scaled(size: u64, from: u64, to: u64) -> u64 {
    if from == 0 {
        return size;
    }
    u64::try_from(u128::from(size) * u128::from(to) / u128::from(from)).unwrap_or(u64::MAX)
}

/// ライターの保存できるもの `caps` と出力の形で、失うもの（並べる順）。ライターがなければ何も言わない。
fn losses_of(caps: Option<&MetaCaps>, out: &Shape, has_loop: bool) -> Vec<Loss> {
    let Some(caps) = caps else {
        return Vec::new();
    };
    let mut out_losses = Vec::new();
    if !caps.lossless {
        out_losses.push(Loss::Lossy);
    }
    match out {
        Shape::Image { fmt, .. } | Shape::Frames { fmt, .. } => {
            if fmt.has_alpha() {
                match caps.alpha {
                    AlphaCaps::None => out_losses.push(Loss::Alpha),
                    AlphaCaps::Binary => out_losses.push(Loss::SemiAlpha),
                    AlphaCaps::Full => {}
                }
            } else if *fmt == PixelFormat::Indexed8 && caps.alpha == AlphaCaps::None {
                // パレットは色が透明を持てる（Indexed8 の `has_alpha` は偽）。JPEG のライターは透明な色があれば拒否する。GIF（2 値）は
                // パレットのまま書くことが多く、半透明の色があるかは描かないと分からないので言わない
                out_losses.push(Loss::Alpha);
            }
            if matches!(
                fmt,
                PixelFormat::Gray16
                    | PixelFormat::GrayA16
                    | PixelFormat::Rgb16
                    | PixelFormat::Rgba16
            ) && !caps.high_bit_depth
            {
                out_losses.push(Loss::HighBits);
            }
            if let Some(max) = caps.max_colors
                && *fmt != PixelFormat::Indexed8
            {
                out_losses.push(Loss::Colors { max });
            }
        }
        Shape::Audio { .. } if has_loop && !caps.loop_points => out_losses.push(Loss::LoopPoints),
        Shape::Audio { .. } | Shape::Font { .. } | Shape::Lut { .. } => {}
    }
    out_losses
}

#[cfg(test)]
mod tests {
    use super::*;
    use kura_engine::codec::formats::NONE;

    #[test]
    fn scaled_follows_the_value_ratio() {
        assert_eq!(scaled(1_000, 100, 400), 4_000);
        assert_eq!(scaled(1_000, 0, 400), 1_000);
        assert_eq!(scaled(u64::MAX, 1, 2), u64::MAX);
    }

    #[test]
    fn losses_follow_the_writer_caps() {
        let rgba = Shape::Image {
            w: Dim::Exact(4),
            h: Dim::Exact(4),
            fmt: PixelFormat::Rgba8,
        };
        let jpeg = MetaCaps {
            alpha: AlphaCaps::None,
            ..NONE
        };
        assert_eq!(
            losses_of(Some(&jpeg), &rgba, false),
            vec![Loss::Lossy, Loss::Alpha]
        );
        let gif = MetaCaps {
            lossless: true,
            alpha: AlphaCaps::Binary,
            max_colors: Some(256),
            ..NONE
        };
        assert_eq!(
            losses_of(Some(&gif), &rgba, false),
            vec![Loss::SemiAlpha, Loss::Colors { max: 256 }]
        );
        let indexed = Shape::Image {
            w: Dim::Exact(4),
            h: Dim::Exact(4),
            fmt: PixelFormat::Indexed8,
        };
        assert!(losses_of(Some(&gif), &indexed, false).is_empty());
        assert_eq!(
            losses_of(Some(&jpeg), &indexed, false),
            vec![Loss::Lossy, Loss::Alpha]
        );
        let png16 = MetaCaps {
            lossless: true,
            alpha: AlphaCaps::Full,
            ..NONE
        };
        let rgb16 = Shape::Image {
            w: Dim::Exact(4),
            h: Dim::Exact(4),
            fmt: PixelFormat::Rgb16,
        };
        assert_eq!(losses_of(Some(&png16), &rgb16, false), vec![Loss::HighBits]);
        let audio = Shape::Audio {
            rate: 44_100,
            channels: 2,
            frames: Dim::Exact(10),
        };
        let mp3 = NONE;
        assert_eq!(
            losses_of(Some(&mp3), &audio, true),
            vec![Loss::Lossy, Loss::LoopPoints]
        );
        assert_eq!(losses_of(Some(&mp3), &audio, false), vec![Loss::Lossy]);
        assert!(losses_of(None, &audio, true).is_empty());
    }
}
