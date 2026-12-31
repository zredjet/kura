//! 一括加工のジョブ（`JobKind::Batch`。M14 段 4。docs/editing.md §4.3・§14「一括加工」、docs/data-model.md §4「一括加工（M14）」、
//! ADR-190・192・193）。
//!
//! 1 本のジョブで、選んだアイテムに 1 つのレシピを 1 件ずつ適用する。対象と結果は `batch_items` の行（投入するのと同じトランザクションで
//! pending の行を入れる）。1 件の流れ：
//! 1. スキップする（ワーカーに渡す前に。行は `skipped` とその理由）：ゴミ箱にある、エディタで開いている、前の保存が終わっていない、上書きで
//!    保存していない下書きがある（`includeDrafts` が偽のとき）、画像・音声でない。前回 OS のデコーダで読んでいる途中で落ちた行
//!    （`decoding = 1`）は、同じファイルで落ち続けないよう `failed`（`Crashed`）にする。
//! 2. 末尾に連結し：ヘッドの文書（バージョンがなければ空の文書）にレシピをつなぎ、素材の設定（格子・ピボット・試聴のループ・コマの時間）と秒で
//!    結び付ける（`Engine::instantiate`。一括のプールで。結び付けがあるときだけ、保存と同じ読み方で入力の形を読む。MP3・AAC の
//!    終わりからの秒はストリーミングで数えた長さで）。値がない・適用できない編集操作は `skipped`。土台は処理するときのヘッド（ADR-190 (9)）。
//! 3. 準備（k 本のワーカー。k は一括のプールのスレッドの数）：`Saver::prepare_graph`（文書は DB に置かず、部品はトランザクション 2 で
//!    置く）。1 件の実行コンテキスト [`BatchUnit`]：止める指示はジョブの、読む前のフラグは行の `decoding`、バージョンの持ち主は空（`batch_items.version_id`
//!    で引く。ADR-192 (1)）、書きかけのフラグは `{ジョブ}-{順}`、ファイルの同期は fsync（`Durability::sync_file`）。ライターのない形式
//!    （SVG・aseprite・ffmpeg のない MP3 など）は上書きなら `skipped`、別名では代わりの形式（画像は PNG、音声は Ogg Vorbis か WAV）
//!    で書く（元を読めないときは替えずに `failed`）。準備の途中の土台の競合は 1 回だけ読み直してやり直す。
//! 4. コミット（ジョブのスレッドで直列、まとまりごと）：書き終えた [`GROUP_ITEMS`] 件か [`GROUP_TIME`] がたまったら、区切りの同期
//!    （`Durability::barrier`。macOS では F_FULLFSYNC）を 1 回取ってから、1 件ずつ `Saver::commit` する。記録（`Record`）が同じ
//!    トランザクションで行を `saved`・`unchanged` にし、バージョン・別名で作ったアイテム・土台・時刻を書く（バージョンと行が同じトランザクション
//!    なので、落ちても二重にも抜けにもならない）。同じ内容のアイテムがあれば `existing`（上書きで別のアイテムの今と同じも）。
//!    土台の競合は 1 回だけヘッドを読み直して
//!    やり直し、だめなら `skipped`（Conflict）。ほかのエラーは `failed`。まとまりごとに、後のジョブ（サムネイル・解析・プロキシ）を投入する。
//!
//! 止め方：一時停止・譲るは新しく渡さず、書き終えたものをコミットしてから止まる（準備中のものは落とし、行は pending のまま）。中止は
//! 見たときにすぐ残りの pending の行を `canceled` にし、書き終えたものも落とす（済んだものは残す。開き直して canceled の行があれば
//! 中止で終える）。指示は回ごとに読み直し、中止＞一時停止＞譲る（ADR-194）。強制終了は、開く順の staging の掃除と予告の
//! 照合のあと、pending の行から続ける。区切りの同期をまとまりのコミットの前に取るので、電源断で DB の最後のコミットを失っても
//! 「DB にないファイル」が残るだけで、DB が永続になっていない内容を指すことはない（失った行は pending に戻ってやり直す）。

use std::collections::{BTreeMap, VecDeque};
use std::fs::File;
use std::io::BufReader;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use kura_engine::audio::stream::StreamEnd;
use kura_engine::budget::Class;
use kura_engine::codec::stream::{DecodeInfo, DecodeSink};
use kura_engine::codec::{Tier, anchor};
use kura_engine::doc::{DecodeOptions, FormatChoice, Graph, InputId, InputRole};
use kura_engine::geom::IPoint;
use kura_engine::ops::audio::set_loop::FrameRange;
use kura_engine::ops::util::GridParam;
use kura_engine::recipe::{
    BindError, Binding, Facts, MaterializedMl, MaterializedPreStep, MlInputSlot, PivotFact,
    PreAnalysisStep, Recipe, RecipeKind, bound_json,
};
use kura_engine::render::cache::Fingerprint;
use kura_engine::render::estimate::EstimateSpec;
use kura_engine::{Digest, Dim, EngineError, Monitor, Shape, Value};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::editor::audio::auto_trim::{self, TrimDecision};
use super::editor::layers::compute_ml_input_key;
use super::editor::ml::{image_to_straight_rgba8, resolve_ml_color_space};
use super::ml_assets::{self, MlAssetHit, NewMlAsset};
use super::save::{
    Base, Committed, Flow, GraphExtra, Mode, MultiInputSpec, MultiRead, Record, Saver, StreamCx,
    StreamPasses, StreamWant, UnitCx, UnitMonitor, Written, pending_edit_job, read_multi_inputs,
    read_stream_input, work_keys,
};
use super::services::{Durability, MlPriority};
use super::work_pcm::WorkKey;
use super::{
    EngineRuntime, EngineServices, anchors, drafts, from_engine, gc, recipes, store, versions,
};
use crate::db::Db;
use crate::import::{MediaKind, format_id};
use crate::jobs::{Control, JobContext, JobEnd, JobHandler, JobId, JobKind, JobManager};
use crate::library::{BlobPin, Library, ledger};
use crate::ml_worker::wire::{MAX_DIM, MAX_PIXELS};
use crate::ml_worker::{MlGenerator, MlMaskOutcome, MlMaskRequest, MlWorkerError};
use crate::text::nfc;

/// BiRefNet モデルが利用できない理由（利用可能なら `None`）。
/// `batch.rs` の事前チェック・実行時早期スキップと `precheck.rs` の両方で共有する。
pub(super) fn birefnet_unavailable_reason(engine: &EngineServices) -> Option<String> {
    let Some(mgr) = engine.ml_models() else {
        return Some("BiRefNet モデルを利用できません（モデル管理が未初期化です）".into());
    };
    match mgr.status(crate::ml_models::MlModelId::BiRefNet) {
        crate::ml_models::MlModelStatus::Ready { .. } => None,
        crate::ml_models::MlModelStatus::NotInstalled => {
            Some("BiRefNet モデルが未導入です（設定 › AIモデル から導入してください）".into())
        }
        crate::ml_models::MlModelStatus::Corrupt { reason } => Some(format!(
            "BiRefNet モデルが破損しています（設定 › AIモデル から再導入してください）: {reason}"
        )),
        crate::ml_models::MlModelStatus::Downloading { .. }
        | crate::ml_models::MlModelStatus::Verifying { .. }
        | crate::ml_models::MlModelStatus::Compiling { .. } => {
            Some("BiRefNet モデルは導入処理中です。完了してからやり直してください".into())
        }
        crate::ml_models::MlModelStatus::Busy { .. } => {
            Some("BiRefNet モデルは別プロセスで処理中です。完了してからやり直してください".into())
        }
    }
}

/// ML マスク推論時に元画像と並行して確保される追加メモリ見積り。
/// 単一スロット時は `rgba(4) + mask(1) = 5 B/px`、複数・混在スロット時は
/// `rgba(4) + clone(4) + masks(slot_count) B/px`（インプレース乗算化で RGBA 2 種同時保持はしない）。
pub(super) fn ml_extra_bytes(pixels: u64, slot_count: usize) -> u64 {
    if slot_count == 0 {
        return 0;
    }
    let rgba_base = pixels.saturating_mul(4);
    let clone_extra = if slot_count >= 2 { rgba_base } else { 0 };
    let masks_extra = pixels.saturating_mul(slot_count as u64);
    rgba_base
        .saturating_add(clone_extra)
        .saturating_add(masks_extra)
}

/// ストレート RGBA8 バッファをインプレースで乗算済み RGBA8（`r' = (r * a + 127) / 255`）へ変換する。
fn premultiply_rgba8_in_place(buf: &mut [u8]) {
    for px in buf.as_chunks_mut::<4>().0 {
        let a = px[3];
        if a == 0 {
            px[0] = 0;
            px[1] = 0;
            px[2] = 0;
        } else if a < 255 {
            let a16 = u16::from(a);
            px[0] = ((u16::from(px[0]) * a16 + 127) / 255) as u8;
            px[1] = ((u16::from(px[1]) * a16 + 127) / 255) as u8;
            px[2] = ((u16::from(px[2]) * a16 + 127) / 255) as u8;
        }
    }
}

/// 事前チェック向け：DB 記録（アンカー／`item_version_inputs`）からデコードゼロで ML `input_key` を算出する。
pub(super) fn head_recorded_input_key(
    library: &Library,
    runtime: &EngineRuntime,
    item: i64,
    head_version: i64,
    head_doc: &Graph,
    head_shapes: &BTreeMap<InputId, Shape>,
    dims: (u64, u64),
) -> Option<[u8; 32]> {
    let out_def = head_doc.outputs.first()?;
    let db = library.db();
    let original = db.read(|c| versions::original(c, item)).ok()??;
    let mut recorded: BTreeMap<InputId, ([u8; 32], [u8; 32])> = BTreeMap::new();
    for slot in &head_doc.inputs {
        let src_hash = match slot.role {
            InputRole::Primary => original.hash,
            InputRole::Fixed { hash } => hash.0,
            InputRole::Selection => return None,
        };
        let opt_digest = anchors::options_digest(&slot.decode).ok()?;
        if let Ok(Some(a)) = db.read(|c| anchors::find(c, &src_hash, &opt_digest)) {
            recorded.insert(slot.id, (src_hash, a.decoded.value_digest.0));
        }
    }
    if recorded.len() < head_doc.inputs.len()
        && head_version > 0
        && let Ok(Some(ver_id)) = db.read(|c| {
            Ok(c.prepare_cached(
                "SELECT id FROM item_versions WHERE item_id = ?1 AND version = ?2",
            )?
            .query_row(params![item, head_version], |r| r.get::<_, i64>(0))
            .optional()?)
        })
        && let Ok(rows) = db.read(|c| {
            let mut stmt = c.prepare_cached(
                "SELECT input, value_digest FROM item_version_inputs WHERE version_id = ?1",
            )?;
            let list = stmt.query_map([ver_id], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, Vec<u8>>(1)?))
            })?;
            Ok(list.collect::<std::result::Result<Vec<_>, _>>()?)
        })
    {
        for (inp_id, vd) in rows {
            if let (Ok(id_u16), Ok(hash)) =
                (u16::try_from(inp_id), <[u8; 32]>::try_from(vd.as_slice()))
                && let Some(slot) = head_doc.inputs.iter().find(|s| s.id == InputId(id_u16))
            {
                let src_hash = match slot.role {
                    InputRole::Primary => original.hash,
                    InputRole::Fixed { hash } => hash.0,
                    InputRole::Selection => return None,
                };
                recorded.entry(InputId(id_u16)).or_insert((src_hash, hash));
            }
        }
    }
    if recorded.len() < head_doc.inputs.len() {
        return None;
    }
    let head_plan = runtime.bulk(|e| e.compile(head_doc, head_shapes)).ok()?;
    let mut fp_inputs = BTreeMap::new();
    for (id, (src_hash, vd)) in recorded {
        let raster = kura_engine::value::Raster::from_rows(
            1,
            1,
            kura_engine::value::PixelFormat::Gray8,
            None,
            &[0],
        )
        .ok()?;
        fp_inputs.insert(
            id,
            kura_engine::render::cache::FingerprintedInput {
                value: kura_engine::Value::Image(Arc::new(kura_engine::value::Image {
                    px: raster,
                    meta: kura_engine::value::ImageMeta::default(),
                })),
                source: Digest(src_hash),
                fingerprint: Fingerprint(Digest(vd)),
            },
        );
    }
    runtime
        .bulk(|e| e.fingerprints(&head_plan, &fp_inputs))
        .ok()
        .and_then(|fps| fps.port(out_def.from))
        .map(|port_fp| compute_ml_input_key(port_fp, IPoint { x: 0, y: 0 }, dims))
}
use crate::time::now_ms;
use crate::{CoreError, Result};

pub mod merge;
pub mod precheck;
pub mod results;
pub mod undo;

pub use merge::{DEFAULT_SHEET_NAME, MergeRequest, start_merge};
pub use precheck::{Precheck, PrecheckCx, precheck, precheck_merge};
pub use results::{BatchAction, BatchResult, BatchRow, result, rows};
pub use undo::start_undo;

/// ジョブの入力の形のバージョン（v1 は既存互換、v2 は `mlInputs` / `preSteps` 付きレシピ。M32a）。
const INPUT_V: u32 = 1;
const INPUT_V_EXTENDED: u32 = 2;

fn is_supported_input_v(v: u32) -> bool {
    v == INPUT_V || v == INPUT_V_EXTENDED
}
/// 区切りの同期を取るまとまりの件数（ADR-190 (2) の「数十件ごと」。ADR-193）。
pub(crate) const GROUP_ITEMS: usize = 32;
/// 区切りの同期を取るまとまりの時間（件数に届かなくても、書き終えたものをこれだけ待たせない）。
pub(crate) const GROUP_TIME: Duration = Duration::from_secs(1);
/// 別名の名前の型の、アイテムの表示名が入る箇所。
pub const NAME_PLACEHOLDER: &str = "{名前}";
/// 別名の名前の型の既定（ADR-190 (9)）。
pub const DEFAULT_SAVE_AS_NAME: &str = "{名前} のコピー";

/// 一括の向き。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BatchMode {
    /// 上書き（アイテム ID を保ったままバージョンを足す）。
    Overwrite,
    /// 別名で保存（`name` は名前の型。[`NAME_PLACEHOLDER`] にアイテムの表示名が入る）。
    SaveAs { name: String },
}

/// 適用するレシピの出どころ（[`BatchRequest::source`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecipeSource {
    /// レシピの表（`edit_recipes`）のレシピ。
    Recipe(i64),
    /// 一括のジョブを投入時のレシピのコピー（結果のシートの［やり直す］。レシピをあとで直した・消しても、その一括と同じ
    /// 文書と結び付けで適用する。M14 段 5）。
    Job(JobId),
}

/// 一括の要求（[`start_batch`]・[`precheck::precheck`]）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchRequest {
    pub source: RecipeSource,
    /// 適用するアイテム（選んだ順。重なりは前のものだけ残す）。
    pub items: Vec<i64>,
    pub mode: BatchMode,
    /// 上書きで、保存していない下書きのあるアイテムも含める（初めは外す。ADR-190 (8)）。
    pub include_drafts: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct BatchInput {
    v: u32,
    /// 適用するレシピのコピー（元に戻す一括は持たない）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    recipe: Option<RecipeInput>,
    mode: ModeInput,
    #[serde(default)]
    include_drafts: bool,
}

/// 投入時のレシピのコピー（文書のルートと結び付け。レシピを消す・修正しても、動いている一括はこれを使う）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RecipeInput {
    doc: Digest,
    name: String,
    #[serde(default)]
    bindings: Vec<Binding>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    ml_inputs: Vec<MlInputSlot>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pre_steps: Vec<PreAnalysisStep>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    tag = "type",
    deny_unknown_fields
)]
enum ModeInput {
    Overwrite,
    SaveAs {
        name: String,
    },
    /// 一括の［元に戻す…］（M14 段 5。[`undo`]）：一括 `of` の前のバージョンへ戻す（上書き）、作ったアイテムをゴミ箱へ（別名・N → 1）。
    Undo {
        of: JobId,
        save_as: bool,
        /// 元の一括が N → 1（作ったアイテムはバージョンを持たない。M14 段 6）。
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        merge: bool,
    },
    /// N → 1（M14 段 6。[`merge`]）：選んだアイテムから 1 枚のスプライトシートを作る（`name` は名前の型）。
    Merge {
        name: String,
        sheet: kura_engine::selection::SheetParams,
    },
}

/// 出どころから読んだレシピ（投入する・事前チェックが使う）。
pub(crate) struct Resolved {
    pub(crate) recipe: Recipe,
    /// 文書のルート。
    pub(crate) doc: Digest,
    /// 今のバージョンでない操作のノードのフラグ（docs/editing.md §8.4）。
    pub(crate) notes: Vec<kura_engine::recipe::RecipeNote>,
    /// 投入するトランザクションの中で照合するもの。
    recheck: Recheck,
}

/// 投入するトランザクションの中で照合するもの。
enum Recheck {
    /// レシピが読んだときから変わっていない（[`recipes::unchanged`]）。
    Recipe {
        id: i64,
        stored: Box<recipes::StoredRecipe>,
    },
    /// コピーの文書のルートがまだある（終わった一括のコピーは GC のルートでないので、レシピを消したあとは片付けられうる）。
    Copy,
}

/// レシピの出どころを読む：レシピの表なら確認してコピーし、一括のコピーならその文書と結び付けを読んで確認する。適用できない理由が
/// ある・N → 1 のレシピ・元に戻す一括は Invalid、ないものは NotFound。
pub(crate) fn resolve(db: &Db, runtime: &EngineRuntime, source: RecipeSource) -> Result<Resolved> {
    match source {
        RecipeSource::Recipe(id) => {
            let stored = recipes::get(db, runtime, id)?;
            if let Some(why) = &stored.problem {
                return Err(CoreError::Invalid(format!(
                    "このレシピは適用できません：{why}"
                )));
            }
            if stored.recipe.kind != RecipeKind::Each {
                return Err(CoreError::Invalid(
                    "まとめて 1 つにするレシピは、1 件ずつの一括処理では適用できません".into(),
                ));
            }
            let doc = db.read(|c| recipes::doc_root(c, id))?;
            Ok(Resolved {
                recipe: stored.recipe.clone(),
                doc,
                notes: stored.notes.clone(),
                recheck: Recheck::Recipe {
                    id,
                    stored: Box::new(stored),
                },
            })
        }
        RecipeSource::Job(of) => {
            let input = input_of(db, of)?;
            let Some(copy) = input.recipe else {
                return Err(CoreError::Invalid(
                    "元に戻した一括は、やり直せません".into(),
                ));
            };
            let recipe = load_copy(db, &copy)?;
            let notes = runtime
                .bulk(|e| e.check_recipe(&recipe))
                .map_err(|e| from_engine("このレシピは適用できません", e))?;
            Ok(Resolved {
                recipe,
                doc: copy.doc,
                notes,
                recheck: Recheck::Copy,
            })
        }
    }
}

/// 一括のジョブ `job` の入力（ないジョブは NotFound、一括でなければ Invalid）。
fn input_of(db: &Db, job: JobId) -> Result<BatchInput> {
    let (kind, input_json): (String, String) = db
        .read(|c| {
            Ok(
                c.prepare_cached("SELECT kind, input_json FROM jobs WHERE id = ?1")?
                    .query_row([job], |r| Ok((r.get(0)?, r.get(1)?)))
                    .optional()?,
            )
        })?
        .ok_or_else(|| CoreError::NotFound(format!("ジョブ {job}")))?;
    if kind != JobKind::Batch.as_str() {
        return Err(CoreError::Invalid(format!(
            "ジョブ {job} は一括加工ではありません"
        )));
    }
    let input: BatchInput = serde_json::from_str(&input_json)?;
    if !is_supported_input_v(input.v) {
        return Err(CoreError::Invalid(format!(
            "一括のジョブの入力のバージョン {} は未対応です",
            input.v
        )));
    }
    Ok(input)
}

/// 一括の入力のレシピのコピーを読む（文書のルートから文書を読み、名前と結び付け・ML 入力・事前解析を付ける）。文書のルートがもうなければ NotFound。
fn load_copy(db: &Db, copy: &RecipeInput) -> Result<Recipe> {
    let doc = copy.doc;
    let doc_id = db
        .read(|c| store::doc_id_by_digest(c, &doc))?
        .ok_or_else(|| CoreError::NotFound(format!("レシピの文書 {doc}")))?;
    let bytes = db.read(|c| store::load_doc_bytes(c, doc_id))?;
    let graph =
        kura_engine::doc::load(&bytes).map_err(|e| from_engine("レシピの文書を読めません", e))?;
    Ok(Recipe {
        name: copy.name.clone(),
        description: String::new(),
        kind: RecipeKind::Each,
        graph,
        bindings: copy.bindings.clone(),
        ml_inputs: copy.ml_inputs.clone(),
        pre_steps: copy.pre_steps.clone(),
    })
}

/// 要求の対象（選んだ順。重なりは前のものだけ残す）。
pub(crate) fn dedup(items: &[i64]) -> Vec<i64> {
    let mut seen = std::collections::BTreeSet::new();
    items
        .iter()
        .copied()
        .filter(|id| seen.insert(*id))
        .collect()
}

/// 一括のジョブを投入する。レシピ（`edit_recipes`。［やり直す］は一括のジョブのコピー）を確認して、文書のルートと結び付けを入力にコピーし、
/// 同じトランザクションで対象の行を選んだ順に入れる（ないアイテムは入れない）。エディタで開いているアイテムは、投入時点で
/// `skipped`（Open）にする（開いている間に保存できるように。あとから開こうとするアイテムは、一括が済むまで開かない：
/// [`super::save::pending_save`]）。レシピに適用できない理由がある・N → 1 のレシピ・元に戻した一括のコピー・対象がない・別名の
/// 名前の型が空なら Invalid。読んでから投入するまでにレシピが差し替え・名前を変える・消すで変わったら Conflict・NotFound（投入する
/// トランザクションの中で照合する。入力のコピーが古い結び付けと新しい文書の組にならず、文書のルートが片付けられる前にルートになる）。コピーの
/// 文書のルートが片付けられていれば NotFound。開いているアイテムは、エディタのストアのロックを持ったまま読んで行を入れる（開く途中の
/// エディタと重ならない。エディタは置いたあとに再確認する。M14 段 4 の検証後の修正）。
pub fn start_batch(
    db: &Db,
    jobs: &JobManager,
    engine: &EngineServices,
    req: &BatchRequest,
) -> Result<JobId> {
    let runtime = engine.runtime()?.clone();
    let Resolved {
        recipe,
        doc,
        recheck,
        ..
    } = resolve(db, &runtime, req.source)?;
    let mode = match &req.mode {
        BatchMode::Overwrite => ModeInput::Overwrite,
        BatchMode::SaveAs { name } => {
            let name = nfc(name.trim());
            if name.is_empty() {
                return Err(CoreError::Invalid("別名の名前の型が空です".into()));
            }
            ModeInput::SaveAs { name }
        }
    };
    let items = dedup(&req.items);
    if items.is_empty() {
        return Err(CoreError::Invalid("適用するアイテムがありません".into()));
    }
    let input_v = if recipe.is_v2() {
        INPUT_V_EXTENDED
    } else {
        INPUT_V
    };
    let input = BatchInput {
        v: input_v,
        recipe: Some(RecipeInput {
            doc,
            name: recipe.name,
            bindings: recipe.bindings,
            ml_inputs: recipe.ml_inputs,
            pre_steps: recipe.pre_steps,
        }),
        mode,
        include_drafts: req.include_drafts,
    };
    let input_json = serde_json::to_string(&input)?;
    let now = now_ms();
    let id = engine.with_open_item(|open| {
        jobs.enqueue_then(JobKind::Batch, input_json, move |tx, job| {
            match &recheck {
                Recheck::Recipe { id, stored } => {
                    if !recipes::unchanged(tx, *id, stored, &doc)? {
                        return Err(CoreError::Conflict(
                            "レシピが変わりました。もう一度適用してください".into(),
                        ));
                    }
                }
                Recheck::Copy => {
                    if store::doc_id_by_digest(tx, &doc)?.is_none() {
                        return Err(CoreError::NotFound(
                            "元の一括のレシピの文書がもうありません（レシピを消したあと片付けられました）"
                                .into(),
                        ));
                    }
                }
            }
            if insert_rows(tx, job, &items, open, now)? == 0 {
                return Err(CoreError::Invalid(
                    "適用するアイテムがありません（どれもライブラリにありません）".into(),
                ));
            }
            Ok(())
        })
    })?;
    Ok(id)
}

/// 対象の行を選んだ順に pending で入れる（ないアイテムは入れない。エディタで開いているアイテム `open` は skipped（Open））。
/// 入れた行の数を返す。
pub(crate) fn insert_rows(
    tx: &Connection,
    job: JobId,
    targets: &[i64],
    open: Option<i64>,
    now: i64,
) -> Result<i64> {
    let mut exists = tx.prepare_cached("SELECT 1 FROM items WHERE id = ?1")?;
    let mut insert = tx.prepare_cached(
        "INSERT INTO batch_items (job_id, ord, item_id, state, code, message, finished_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
    )?;
    let mut ord = 0i64;
    for item in targets {
        if exists.query_row([item], |_| Ok(())).optional()?.is_none() {
            continue;
        }
        if open == Some(*item) {
            insert.execute(params![
                job,
                ord,
                item,
                "skipped",
                "Open",
                "エディタで開いているのでスキップしました",
                now
            ])?;
        } else {
            insert.execute(params![
                job,
                ord,
                item,
                "pending",
                None::<String>,
                None::<String>,
                None::<i64>
            ])?;
        }
        ord += 1;
    }
    Ok(ord)
}

/// アイテム `item_id` を待っている（pending の行のある、終わっていない）一括のジョブ（`idx_batch_items_item`）。N → 1 は元を読むだけ
/// なので数えない（並べている元も開ける・保存できる。読むのはそのときの今の内容で、来歴に読んだバージョンと内容が残る。M14 段 6 の
/// 検証のあとの利用者の決定。ADR-198）。
pub fn pending_batch(conn: &Connection, item_id: i64) -> Result<Option<JobId>> {
    Ok(conn
        .prepare_cached(
            "SELECT b.job_id FROM batch_items b JOIN jobs j ON j.id = b.job_id
              WHERE b.item_id = ?1 AND b.state = 'pending' AND j.state IN ('queued', 'running', 'paused')
                AND json_extract(j.input_json, '$.mode.type') IS NOT 'merge'
              ORDER BY b.job_id LIMIT 1",
        )?
        .query_row([item_id], |r| r.get(0))
        .optional()?)
}

/// 終わっていない（と `since` 以後に失敗・中止した）一括のジョブの入力が指すレシピの文書のルート（GC の部品の片付けが残す。
/// `save::gc_roots` が足す）。
enum HeadRender {
    Ready(Arc<kura_engine::value::Image>, [u8; 32], [u8; 32]),
    NeedMoreBudget(u64),
    Stop(JobEnd),
}
type HeadInputSpecs = (Vec<MultiInputSpec>, Vec<(InputId, [u8; 32])>);
type PreStepOutput = (Vec<MaterializedPreStep>, Vec<serde_json::Value>);

pub(crate) fn roots_of_input(input_json: &str) -> Option<Digest> {
    serde_json::from_str::<BatchInput>(input_json)
        .ok()
        .and_then(|i| i.recipe)
        .map(|r| r.doc)
}

/// 一括のジョブの処理。
pub struct BatchHandler {
    saver: Saver,
    engine: Arc<EngineServices>,
    /// GC の時計（あれば、終わったあとに候補があれば GC を投入する）。
    gc: Option<gc::GcClock>,
    /// 一時停止・譲るで止めた 1 件が残しうる作業用の PCM のキー（ジョブごと）。待ち・一時停止のまま中止したら捨てる（保存の
    /// ジョブの M13 段 3 の直しと同じ。開き直したあとは空：残したものは期限・上限・閉じるときに消える。M14 段 4 の検証後の修正）。
    kept: Mutex<BTreeMap<JobId, Vec<WorkKey>>>,
    /// テストの強制終了：`(n, fault)` なら n 件コミットしたあとの次のコミットを `fault` で落とし、後始末をせずに失敗で戻る。
    #[cfg(test)]
    pub(crate) crash: Option<(usize, super::save::Fault)>,
    /// テストの強制終了を効かせるか（None ならいつも。あとから構える試験が使う：前の一括は落とさず、戻す一括だけを落とす）。
    #[cfg(test)]
    pub(crate) crash_armed: Option<Arc<AtomicBool>>,
    /// テストの割り込み：1 件をコミットする直前に、そのアイテムの ID で呼ぶ（土台の競合・動いている間の一時停止・中止・譲る）。
    #[cfg(test)]
    pub(crate) before_commit: Option<Arc<dyn Fn(i64) + Send + Sync>>,
    /// テストの割り込み：ワーカーがスキップする規則を見たあと、末尾に連結する前に、そのアイテムの ID で呼ぶ（panic する 1 件・準備の途中で
    /// ゴミ箱に入れる）。
    #[cfg(test)]
    pub(crate) before_prepare: Option<Arc<dyn Fn(i64) + Send + Sync>>,
}

impl BatchHandler {
    /// このライブラリのエンジンの部品で適用する。
    pub fn new(engine: Arc<EngineServices>) -> Self {
        Self {
            saver: Saver::new(engine.clone()),
            engine,
            gc: None,
            kept: Mutex::new(BTreeMap::new()),
            #[cfg(test)]
            crash: None,
            #[cfg(test)]
            crash_armed: None,
            #[cfg(test)]
            before_commit: None,
            #[cfg(test)]
            before_prepare: None,
        }
    }

    /// 1 件ずつの保存の段ごとに `hook` を呼ぶ（テストの割り込み：作り直しの途中で止める）。
    #[cfg(test)]
    pub(crate) fn with_save_hook(mut self, hook: super::save::Hook) -> Self {
        self.saver.hook = Some(hook);
        self
    }

    /// テストの強制終了を効かせるか（[`Self::crash`]）。
    #[cfg(test)]
    fn crash_now(&self, commits: usize) -> Option<super::save::Fault> {
        match self.crash {
            Some((n, fault))
                if commits == n
                    && self
                        .crash_armed
                        .as_ref()
                        .is_none_or(|a| a.load(Ordering::SeqCst)) =>
            {
                Some(fault)
            }
            _ => None,
        }
    }

    /// 終わったあとに、GC の候補（`clock` で数える）があれば GC のジョブを投入する。
    pub fn with_gc(mut self, clock: gc::GcClock) -> Self {
        self.gc = Some(clock);
        self
    }

    /// ジョブ `job` の前の回が残しうる作業用の PCM のキーを取り出す。
    fn take_kept(&self, job: JobId) -> Vec<WorkKey> {
        self.kept
            .lock()
            .map(|mut kept| kept.remove(&job).unwrap_or_default())
            .unwrap_or_default()
    }
}

/// 1 件の実行コンテキスト（一括の 1 件）。
struct BatchUnit<'a> {
    ctx: &'a JobContext,
    ord: i64,
    durability: &'a dyn Durability,
    /// 譲ると決めた（準備の途中のものも一時停止と同じに止める。行は pending のまま。docs/editing.md §14.2 の止め方）。
    yielding: &'a AtomicBool,
}

impl UnitCx for BatchUnit<'_> {
    fn library(&self) -> &Library {
        self.ctx.library()
    }

    fn control(&self) -> Control {
        match self.ctx.control() {
            Control::Continue if self.yielding.load(Ordering::Acquire) => Control::Pause,
            other => other,
        }
    }

    fn progress(&self, _progress: f64, _message: &str) {
        // 1 件の中の進捗は送らない（ジョブの進捗は済んだ件数で送る）
    }

    fn log(&self, line: &str) {
        self.ctx.log(line);
    }

    fn mark(&self, result_json: &str, _progress: f64, _message: &str) -> Result<()> {
        let decoding = serde_json::from_str::<serde_json::Value>(result_json)
            .ok()
            .and_then(|v| v.get("decoding").and_then(serde_json::Value::as_bool))
            .unwrap_or(false);
        let (job, ord) = (self.ctx.id(), self.ord);
        self.ctx.library().db().write(move |tx| {
            tx.prepare_cached(
                "UPDATE batch_items SET decoding = ?3 WHERE job_id = ?1 AND ord = ?2",
            )?
            .execute(params![job, ord, i64::from(decoding)])?;
            Ok(())
        })
    }

    fn job(&self) -> i64 {
        self.ctx.id()
    }

    fn version_job(&self) -> Option<i64> {
        None
    }

    fn row_ord(&self) -> i64 {
        self.ord
    }

    fn tag(&self) -> String {
        format!("{}-{}", self.ctx.id(), self.ord)
    }

    fn sync_file(&self, file: &File) -> std::io::Result<()> {
        self.durability.sync_file(file)
    }
}

/// 読む前後のフラグ（`BatchUnit::mark` が `decoding` を読む）。
const DECODING: &str = r#"{"v":1,"decoding":true}"#;
const DECODED: &str = r#"{"v":1,"decoding":false}"#;

/// 1 件の処理。
#[derive(Debug, Clone, Copy)]
struct Task {
    ord: i64,
    item_id: i64,
    /// 土台の競合でやり直した回数。
    attempt: u8,
}

/// ワーカーの結果。
enum Outcome {
    /// 書き終えた（コミットを待つ。行スコープの ML ブロブピンをコミット完了・中止まで保持）。
    Ready(Task, Box<Written>, Vec<BlobPin>),
    /// ワーカーがそのままコミットした（元に戻す一括の、ファイルを書かない戻し・ゴミ箱へ。行は同じトランザクションで書いた）。
    /// 内容が変わったならその種類（後のジョブを投入する）。
    Done { saved: Option<MediaKind> },
    /// スキップした・失敗した（行の state と理由）。
    Finished {
        task: Task,
        state: &'static str,
        code: String,
        message: String,
    },
    /// 準備の途中で土台が変わった（ゴミ箱に入れられたのを含む）：ヘッドを読み直して 1 回だけやり直す。
    Retry(Task),
    /// 止める指示で止まった（行は pending のまま。一時停止・譲るで残しうる作業用の PCM のキー）。
    Stopped(Vec<WorkKey>),
}

/// 投入したレシピと向き（ワーカーが読むだけ）。
struct Plan {
    /// 適用するレシピ（元に戻す一括は None）。
    recipe: Option<Applied>,
    mode: ModeInput,
    include_drafts: bool,
}

impl Plan {
    /// 保存していない下書きのあるアイテムをスキップするか：上書きは含める指定がなければ（ADR-190 (8)）、元に戻す一括はいつも（下書きの
    /// 土台を通知なしに古くしない）。別名は元を変えないのでスキップしない。
    fn skips_drafts(&self) -> bool {
        match self.mode {
            ModeInput::Overwrite => !self.include_drafts,
            ModeInput::SaveAs { .. } | ModeInput::Merge { .. } => false,
            ModeInput::Undo { .. } => true,
        }
    }
}

/// 適用するレシピ（投入時のコピー）と文書のルート。
struct Applied {
    recipe: Recipe,
    digest: Digest,
}

impl JobHandler for BatchHandler {
    fn run(&self, ctx: &JobContext) -> Result<JobEnd> {
        let input: BatchInput = serde_json::from_str(ctx.input())?;
        if !is_supported_input_v(input.v) {
            return Err(CoreError::Invalid(format!(
                "一括のジョブの入力のバージョン {} は未対応です",
                input.v
            )));
        }
        let db = ctx.library().db();
        let job = ctx.id();
        // 前の回が残した作業用の PCM は、この回で使い回すか、期限で消える
        drop(self.take_kept(job));
        // 再開時（ワーカー未起動）に前回クラッシュ等で残った行スコープの edit_job_blobs 残骸を清掃する
        cleanup_job_blobs(db, job);
        // 中止を書いたあとに落ちた（行は canceled、ジョブは running のまま開き直した）なら、残りを適用せずに中止で終える
        let canceled: bool = db.read(|c| {
            Ok(c.prepare_cached(
                "SELECT EXISTS (SELECT 1 FROM batch_items WHERE job_id = ?1 AND state = 'canceled')",
            )?
            .query_row([job], |r| r.get(0))?)
        })?;
        if canceled {
            ctx.log("前回、中止を受けたあとにアプリが終わったので、中止で終えます");
            return finish_canceled(db, job);
        }
        // レシピ（投入時のコピー。元に戻す一括は持たない）
        let recipe = match &input.recipe {
            Some(copy) => {
                let runtime = self.engine.runtime()?.clone();
                let recipe = load_copy(db, copy)?;
                runtime
                    .bulk(|e| e.check_recipe(&recipe))
                    .map_err(|e| from_engine("このレシピは適用できません", e))?;
                Some(Applied {
                    recipe,
                    digest: copy.doc,
                })
            }
            None if matches!(input.mode, ModeInput::Undo { .. } | ModeInput::Merge { .. }) => None,
            None => {
                return Err(CoreError::Invalid(
                    "一括のジョブの入力にレシピがありません".into(),
                ));
            }
        };
        let plan = Plan {
            recipe,
            mode: input.mode.clone(),
            include_drafts: input.include_drafts,
        };
        // 前回 OS のデコーダで読んでいる途中で落ちた行
        let now = now_ms();
        db.write(move |tx| {
            tx.prepare_cached(
                "UPDATE batch_items SET state = 'failed', code = 'Crashed', decoding = 0, finished_at = ?2,
                        message = '前回、元を読んでいる途中でアプリが終わったのでスキップしました'
                  WHERE job_id = ?1 AND state = 'pending' AND decoding = 1",
            )?
            .execute(params![job, now])?;
            Ok(())
        })?;
        // N → 1 は 1 本の単位で作る（ワーカーに配らない）
        if let ModeInput::Merge { name, sheet } = &plan.mode {
            return self.run_merge(ctx, name, sheet);
        }
        let pending: Vec<Task> = db.read(|c| {
            let mut stmt = c.prepare_cached(
                "SELECT ord, item_id FROM batch_items WHERE job_id = ?1 AND state = 'pending' ORDER BY ord",
            )?;
            let rows = stmt.query_map([job], |r| {
                Ok(Task {
                    ord: r.get(0)?,
                    item_id: r.get(1)?,
                    attempt: 0,
                })
            })?;
            Ok(rows.collect::<std::result::Result<_, _>>()?)
        })?;
        let total: i64 = db.read(|c| {
            Ok(
                c.prepare_cached("SELECT count(*) FROM batch_items WHERE job_id = ?1")?
                    .query_row([job], |r| r.get(0))?,
            )
        })?;
        let mut done = total - pending.len() as i64;
        match self.process(ctx, &plan, pending, total, &mut done)? {
            Stop::Paused => return Ok(JobEnd::Paused),
            Stop::Yield => return Ok(JobEnd::Yield),
            Stop::Canceled => return finish_canceled(db, job),
            Stop::Finished => {}
        }
        if let Some(clock) = &self.gc
            && let Err(err) = gc::queue_if_due(ctx.library(), clock, || {
                ctx.ensure_queued(JobKind::Gc, "{}")
            })
        {
            tracing::warn!(%err, "GC のジョブを投入できませんでした");
        }
        let result = summary(db, job)?;
        cleanup_job_blobs(db, job);
        let applied = count_of(&result, "saved") + count_of(&result, "unchanged");
        let message = format!("{applied} 件に適用しました");
        ctx.log(&message);
        Ok(JobEnd::Done {
            result_json: result.to_string(),
            message: Some(message),
        })
    }

    /// もう一度動かす前の確認（[`undo::check_retry`]：同じ一括を戻す一括と重ならない）。
    fn check_retry(&self, tx: &Connection, job: JobId, input_json: &str) -> Result<()> {
        undo::check_retry(tx, job, input_json)
    }

    /// 待ち・一時停止のまま中止された（譲ったあとに中止を受けたときも、ジョブの管理が同じトランザクションで呼ぶ）：残りの pending
    /// の行を canceled にし、一時停止・譲るで残した作業用の PCM を捨てる。
    fn canceled_while_idle(&self, tx: &Connection, job: JobId, _input_json: &str) -> Result<()> {
        cancel_rows(tx, job, now_ms())?;
        if let Err(err) = tx
            .prepare_cached("DELETE FROM edit_job_blobs WHERE job_id = ?1 AND row_ord >= 0")
            .and_then(|mut s| s.execute([job]))
        {
            tracing::warn!(%err, job, "中止時の edit_job_blobs 清掃に失敗しました");
        }
        for key in self.take_kept(job) {
            self.engine.work_pcm().discard(&key);
        }
        Ok(())
    }
}

/// 中止で終える（残りの pending の行を canceled にする。中止を見たときに書いてあるが、そのあとの行もまとめる）。
fn finish_canceled(db: &Db, job: i64) -> Result<JobEnd> {
    let now = now_ms();
    db.write(move |tx| {
        cancel_rows(tx, job, now)?;
        tx.prepare_cached("DELETE FROM edit_job_blobs WHERE job_id = ?1 AND row_ord >= 0")?
            .execute([job])?;
        Ok(())
    })?;
    let result = summary(db, job)?;
    Ok(JobEnd::Canceled {
        result_json: Some(result.to_string()),
    })
}

/// 止め方。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stop {
    Finished,
    Paused,
    Yield,
    Canceled,
}

/// 止める指示を読む（ループの回ごと）。中止は一時停止・譲るに、一時停止は譲るより優先される（譲ると決めたあとも読み直す。譲る途中に
/// 受けた中止・一時停止を落とさない。M14 段 4 の検証後の修正）。譲るかは、まだ止めていないときだけ見る。
fn observe(ctx: &JobContext, stop: Option<Stop>) -> Option<Stop> {
    match ctx.control() {
        Control::Cancel => Some(Stop::Canceled),
        _ if stop == Some(Stop::Canceled) => stop,
        Control::Pause => Some(Stop::Paused),
        Control::Continue => match stop {
            Some(s) => Some(s),
            None if ctx.should_yield() => Some(Stop::Yield),
            None => None,
        },
    }
}

/// 残りの pending の行を canceled にする。
fn cancel_rows(tx: &Connection, job: i64, now: i64) -> Result<()> {
    tx.prepare_cached(
        "UPDATE batch_items SET state = 'canceled', decoding = 0, finished_at = ?2
          WHERE job_id = ?1 AND state = 'pending'",
    )?
    .execute(params![job, now])?;
    Ok(())
}

/// 結果（状態ごとの件数）。
fn summary(db: &Db, job: i64) -> Result<serde_json::Value> {
    let rows: Vec<(String, i64)> = db.read(|c| {
        let mut stmt = c.prepare_cached(
            "SELECT state, count(*) FROM batch_items WHERE job_id = ?1 GROUP BY state",
        )?;
        let rows = stmt.query_map([job], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    })?;
    let mut counts = serde_json::Map::new();
    for state in [
        "saved",
        "unchanged",
        "existing",
        "skipped",
        "failed",
        "canceled",
        "pending",
    ] {
        let n = rows.iter().find(|(s, _)| s == state).map_or(0, |(_, n)| *n);
        counts.insert(state.to_string(), json!(n));
    }
    Ok(json!({ "v": 1, "counts": counts }))
}

fn count_of(result: &serde_json::Value, state: &str) -> i64 {
    result["counts"][state].as_i64().unwrap_or(0)
}

/// 行を終わりの状態にする（スキップした・失敗した・同じ内容。pending のときだけ）。
fn finish_row(db: &Db, job: i64, ord: i64, state: &str, code: &str, message: &str) -> Result<()> {
    let (state, code, message, now) = (
        state.to_string(),
        code.to_string(),
        message.to_string(),
        now_ms(),
    );
    db.write(move |tx| {
        tx.prepare_cached(
            "UPDATE batch_items SET state = ?3, code = ?4, message = ?5, decoding = 0, finished_at = ?6
              WHERE job_id = ?1 AND ord = ?2 AND state = 'pending'",
        )?
        .execute(params![job, ord, state, code, message, now])?;
        Ok(())
    })
}

/// コミットの記録：バージョンと同じトランザクションで行を saved・unchanged にし、バージョン・別名で作ったアイテム・土台・時刻を書く（行が
/// pending でなければ Conflict で戻す：対象のアイテムが消えて行がない、など）。
fn row_record(job: i64, ord: i64, base: Base, save_as: bool) -> Record {
    Arc::new(move |tx, outcome| {
        let state = match outcome["outcome"].as_str() {
            Some("unchanged") => "unchanged",
            _ => "saved",
        };
        let version = outcome["versionId"].as_i64();
        let out_item = if save_as {
            outcome["itemId"].as_i64()
        } else {
            None
        };
        let n = tx
            .prepare_cached(
                "UPDATE batch_items SET state = ?3, base_hash = ?4, base_version = ?5, version_id = ?6,
                        out_item_id = ?7, decoding = 0, code = NULL, message = NULL, finished_at = ?8
                  WHERE job_id = ?1 AND ord = ?2 AND state = 'pending'",
            )?
            .execute(params![
                job,
                ord,
                state,
                &base.hash[..],
                base.version,
                version,
                out_item,
                now_ms()
            ])?;
        if n != 1 {
            return Err(CoreError::Conflict(
                "一括の対象の行がありません（アイテムが消えました）".into(),
            ));
        }
        Ok(())
    })
}

impl BatchHandler {
    /// ワーカーに配り、書き終えたものをまとまりごとにコミットする。
    fn process(
        &self,
        ctx: &JobContext,
        plan: &Plan,
        pending: Vec<Task>,
        total: i64,
        done: &mut i64,
    ) -> Result<Stop> {
        let db = ctx.library().db();
        let job = ctx.id();
        let durability = self.engine.durability();
        let k = self.engine.runtime()?.bulk_threads().max(1);
        let mut queue: VecDeque<Task> = pending.into();
        let report = |done: i64| {
            let frac = if total > 0 {
                done as f64 / total as f64
            } else {
                1.0
            };
            ctx.progress(frac, &format!("適用しています（{done} / {total}）"));
        };
        report(*done);
        let (task_tx, task_rx) = mpsc::channel::<Task>();
        let task_rx = Mutex::new(task_rx);
        let (out_tx, out_rx) = mpsc::channel::<Outcome>();
        let yielding = AtomicBool::new(false);
        let mut commits = 0usize;
        let mut kept: Vec<WorkKey> = Vec::new();
        let end = std::thread::scope(|s| -> Result<Stop> {
            for _ in 0..k {
                let (task_rx, out_tx, durability, yielding) =
                    (&task_rx, out_tx.clone(), durability.as_ref(), &yielding);
                s.spawn(move || {
                    loop {
                        let task = match task_rx.lock() {
                            Ok(rx) => rx.recv(),
                            Err(_) => return,
                        };
                        let Ok(task) = task else { return };
                        let unit = BatchUnit {
                            ctx,
                            ord: task.ord,
                            durability,
                            yielding,
                        };
                        // 1 件の panic は、その行の失敗にする（結果を返さずに終わると、配った数が戻らずジョブが止まる）
                        let outcome =
                            catch_unwind(AssertUnwindSafe(|| self.prepare_one(&unit, plan, task)))
                                .unwrap_or_else(|_| {
                                    tracing::error!(
                                        job = ctx.id(),
                                        item = task.item_id,
                                        "一括の 1 件の準備が panic しました"
                                    );
                                    Outcome::Finished {
                                        task,
                                        state: "failed",
                                        code: "Internal".into(),
                                        message: "準備の途中で内部エラーが起きました".into(),
                                    }
                                });
                        if out_tx.send(outcome).is_err() {
                            return;
                        }
                    }
                });
            }
            drop(out_tx);
            let mut in_flight = 0usize;
            let mut ready: Vec<(Task, Box<Written>, Vec<BlobPin>)> = Vec::new();
            let mut group_since: Option<Instant> = None;
            let mut stop: Option<Stop> = None;
            // ワーカーがそのままコミットした部分の後のジョブ（まとまりごとに投入する）
            let mut follow: Vec<MediaKind> = Vec::new();
            let result = loop {
                let next = observe(ctx, stop);
                if next == Some(Stop::Canceled) && stop != Some(Stop::Canceled) {
                    // 中止を見たらすぐ残りの行を canceled にする（このあと落ちても、開き直した一括が残りを適用しない）。書き
                    // 終えた部分は落とし、行スコープの ML ブロブピンも解放する
                    for (t, w, pins) in ready.drain(..) {
                        drop(w);
                        release_batch_row_blobs(ctx.library(), job, t.ord, pins);
                    }
                    group_since = None;
                    let now = now_ms();
                    if let Err(e) = db.write(move |tx| cancel_rows(tx, job, now)) {
                        break Err(e);
                    }
                }
                if next == Some(Stop::Yield) {
                    yielding.store(true, Ordering::Release);
                }
                stop = next;
                let canceled = stop == Some(Stop::Canceled);
                // 配る（止める指示がなければ）
                while stop.is_none() && in_flight < k {
                    let Some(task) = queue.pop_front() else { break };
                    if task_tx.send(task).is_err() {
                        break;
                    }
                    in_flight += 1;
                }
                let drained = in_flight == 0 && (queue.is_empty() || stop.is_some());
                // まとまりのコミット（一時停止・譲るは書き終えたものをコミットしてから止まる）
                let due = !canceled
                    && !ready.is_empty()
                    && (ready.len() >= GROUP_ITEMS
                        || group_since.is_some_and(|t| t.elapsed() >= GROUP_TIME)
                        || drained
                        || matches!(stop, Some(Stop::Paused | Stop::Yield)));
                if due {
                    let group = std::mem::take(&mut ready);
                    group_since = None;
                    match self.commit_group(
                        ctx,
                        plan,
                        group,
                        durability.as_ref(),
                        &yielding,
                        done,
                        &mut commits,
                    ) {
                        Ok(retry) => {
                            report(*done);
                            for task in retry.into_iter().rev() {
                                queue.push_front(task);
                            }
                        }
                        Err(e) => break Err(e),
                    }
                    continue;
                }
                if drained && ready.is_empty() {
                    break Ok(());
                }
                match out_rx.recv_timeout(Duration::from_millis(50)) {
                    Ok(outcome) => {
                        in_flight = in_flight.saturating_sub(1);
                        match outcome {
                            Outcome::Ready(task, written, pins) => {
                                if canceled {
                                    drop(written);
                                    release_batch_row_blobs(ctx.library(), job, task.ord, pins);
                                } else {
                                    group_since.get_or_insert_with(Instant::now);
                                    ready.push((task, written, pins));
                                }
                            }
                            Outcome::Finished {
                                task,
                                state,
                                code,
                                message,
                            } => {
                                if !canceled {
                                    if let Err(e) =
                                        finish_row(db, job, task.ord, state, &code, &message)
                                    {
                                        break Err(e);
                                    }
                                    *done += 1;
                                    report(*done);
                                }
                            }
                            Outcome::Done { saved } => {
                                // 行はワーカーが同じトランザクションで書いた（中止のあとなら行は canceled でコミットされない）
                                *done += 1;
                                report(*done);
                                if let Some(kind) = saved {
                                    follow.push(kind);
                                }
                                if follow.len() >= GROUP_ITEMS {
                                    queue_follow_ups(ctx, &std::mem::take(&mut follow));
                                }
                            }
                            Outcome::Retry(task) => queue.push_front(Task { attempt: 1, ..task }),
                            Outcome::Stopped(keys) => kept.extend(keys),
                        }
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => {
                        break Err(CoreError::Invalid("一括のワーカーが止まりました".into()));
                    }
                }
            };
            if !follow.is_empty() {
                queue_follow_ups(ctx, &follow);
            }
            // エラーで抜けたときも、準備の途中のワーカーをすぐ止める（書き終えたものと行ピンも片付ける）
            for (t, w, pins) in ready.drain(..) {
                drop(w);
                release_batch_row_blobs(ctx.library(), job, t.ord, pins);
            }
            yielding.store(true, Ordering::Release);
            drop(task_tx);
            // エラー終了時も、既に走り始めているワーカーが送る Outcome::Ready を全件回収して行ピン漏れを防ぐ
            if result.is_err() {
                while in_flight > 0 {
                    match out_rx.recv() {
                        Ok(Outcome::Ready(t, w, pins)) => {
                            in_flight = in_flight.saturating_sub(1);
                            drop(w);
                            release_batch_row_blobs(ctx.library(), job, t.ord, pins);
                        }
                        Ok(_) => {
                            in_flight = in_flight.saturating_sub(1);
                        }
                        Err(_) => break,
                    }
                }
            }
            result.map(|()| stop.unwrap_or(Stop::Finished))
        });
        if matches!(end, Ok(Stop::Paused | Stop::Yield))
            && !kept.is_empty()
            && let Ok(mut map) = self.kept.lock()
        {
            map.insert(job, kept);
        }
        end
    }

    /// まとまり 1 つ：区切りの同期を 1 回取り、1 件ずつコミットする。土台の競合で 1 回目のものは、やり直す処理として返す。
    /// 中止を受けたら、残りはコミットせずに落とす。
    #[allow(clippy::too_many_arguments)]
    fn commit_group(
        &self,
        ctx: &JobContext,
        plan: &Plan,
        group: Vec<(Task, Box<Written>, Vec<BlobPin>)>,
        durability: &dyn Durability,
        yielding: &AtomicBool,
        done: &mut i64,
        commits: &mut usize,
    ) -> Result<Vec<Task>> {
        let db = ctx.library().db();
        let job = ctx.id();
        let mut group_pins = GroupPins {
            library: ctx.library(),
            job,
            rows: VecDeque::from(group),
            armed: true,
        };
        // 区切りの同期（書き終えた内容をドライブのキャッシュから流してから、それを指す行をコミットする）
        if let Some((_, w, _)) = group_pins.rows.front() {
            File::open(w.part())
                .and_then(|f| durability.barrier(&f))
                .map_err(|e| {
                    CoreError::Io(std::io::Error::other(format!(
                        "区切りの同期に失敗しました：{e}"
                    )))
                })?;
        }
        let save_as = matches!(plan.mode, ModeInput::SaveAs { .. });
        let mut retry = Vec::new();
        let mut saved: Vec<MediaKind> = Vec::new();
        while let Some((task, written, pins)) = group_pins.rows.pop_front() {
            if ctx.control() == Control::Cancel {
                drop(written);
                release_batch_row_blobs(ctx.library(), job, task.ord, pins);
                continue;
            }
            let unit = BatchUnit {
                ctx,
                ord: task.ord,
                durability,
                yielding,
            };
            let base = written.base();
            #[cfg(test)]
            let crash_saver;
            #[cfg(test)]
            let saver = match self.crash_now(*commits) {
                Some(fault) => {
                    crash_saver = Saver::new(self.engine.clone()).with_fault(fault);
                    &crash_saver
                }
                None => &self.saver,
            };
            #[cfg(not(test))]
            let saver = &self.saver;
            #[cfg(test)]
            if let Some(hook) = &self.before_commit {
                hook(task.item_id);
            }
            match saver.commit(&unit, *written, row_record(job, task.ord, base, save_as)) {
                Ok(Committed {
                    saved: Some(kind), ..
                }) => {
                    // Saver::commit が (job_id, row_ord) のみを DB から解放済み（他行のピンは無傷）
                    drop(pins);
                    saved.push(kind);
                    *commits += 1;
                    *done += 1;
                }
                Ok(Committed {
                    saved: None,
                    message,
                    ..
                }) => {
                    // 同じ内容のアイテムがある（バージョンを足さない・作らない。finish_existing が該当行のみ解放済み）
                    drop(pins);
                    finish_row(db, job, task.ord, "existing", "Existing", &message)?;
                    *done += 1;
                }
                Err(CoreError::Conflict(why)) if task.attempt == 0 => {
                    release_batch_row_blobs(ctx.library(), job, task.ord, pins);
                    ctx.log(&format!(
                        "アイテム {} は土台が変わったので、読み直してやり直します：{why}",
                        task.item_id
                    ));
                    retry.push(Task { attempt: 1, ..task });
                }
                Err(e) => {
                    #[cfg(test)]
                    if self.crash_now(*commits).is_some() {
                        // テストの強制終了：後始末をせずに戻る
                        group_pins.armed = false;
                        drop(pins);
                        return Err(e);
                    }
                    release_batch_row_blobs(ctx.library(), job, task.ord, pins);
                    let state = if matches!(e, CoreError::Conflict(_)) {
                        "skipped"
                    } else {
                        "failed"
                    };
                    finish_row(db, job, task.ord, state, e.code(), &e.to_string())?;
                    *done += 1;
                }
            }
        }
        group_pins.armed = false;
        if !saved.is_empty() {
            queue_follow_ups(ctx, &saved);
        }
        Ok(retry)
    }

    /// ワーカーの 1 件：スキップする規則を見て、末尾に連結して結び付け、準備する。
    fn prepare_one(&self, unit: &BatchUnit<'_>, plan: &Plan, task: Task) -> Outcome {
        match self.try_prepare(unit, plan, task) {
            Ok(outcome) => outcome,
            Err(Skip {
                state,
                code,
                message,
            }) => Outcome::Finished {
                task,
                state,
                code,
                message,
            },
        }
    }

    fn try_prepare(
        &self,
        unit: &BatchUnit<'_>,
        plan: &Plan,
        task: Task,
    ) -> std::result::Result<Outcome, Skip> {
        let ctx = unit.ctx;
        let db = ctx.library().db();
        let item = task.item_id;
        let failed = |e: CoreError| Skip::failed(&e);
        // 1. スキップする
        let head = skip_rules(&self.engine, db, item, plan.skips_drafts())?;
        #[cfg(test)]
        if let Some(hook) = &self.before_prepare {
            hook(item);
        }
        if let ModeInput::Undo { of, save_as, merge } = plan.mode {
            return self.prepare_undo(unit, task, head, of, save_as, merge);
        }
        let Some(applied) = &plan.recipe else {
            return Err(failed(CoreError::Invalid(
                "一括のジョブにレシピがありません".into(),
            )));
        };
        let overwrite = matches!(plan.mode, ModeInput::Overwrite);
        // 2. 末尾に連結して結び付ける（土台は今のヘッド）
        let base = Base {
            hash: head.hash,
            version: head.version,
        };
        let runtime = self.engine.runtime().map_err(failed)?.clone();
        let head_doc = head_doc(db, &runtime, item, head.version).map_err(failed)?;
        let stopped = || Outcome::Stopped(kept_keys(db, item, &head_doc));
        let facts = db.read(|c| facts_of(c, item)).map_err(failed)?;
        let mut row_pins = RowPinGuard::new(ctx.library(), ctx.id(), task.ord);
        let (materialized_ml, pre_results, pre_record) = if applied.recipe.is_v2() {
            match self.materialize_extensions(
                unit,
                &runtime,
                &applied.recipe,
                item,
                &head,
                &head_doc,
                &mut row_pins,
            )? {
                Flow::Go(done) => done,
                Flow::Stop(_) => return Ok(stopped()),
            }
        } else {
            (Vec::new(), Vec::new(), Vec::new())
        };
        let instance = match self.bind(
            unit,
            &runtime,
            &applied.recipe,
            item,
            &head_doc,
            &facts,
            &materialized_ml,
            &pre_results,
        )? {
            Flow::Go(instance) => instance,
            Flow::Stop(_) => return Ok(stopped()),
        };
        let mut graph = instance.graph;
        let bound: serde_json::Value = bound_json(&instance.bound)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or(serde_json::Value::Null);
        let mut record = json!({
            "job": ctx.id(),
            "recipe": { "name": applied.recipe.name, "digest": applied.digest },
            "bound": bound,
        });
        if !pre_record.is_empty()
            && let Some(obj) = record.as_object_mut()
        {
            obj.insert("preSteps".into(), serde_json::Value::Array(pre_record));
        }
        // 3. 準備
        let names = match &plan.mode {
            ModeInput::Overwrite | ModeInput::Undo { .. } | ModeInput::Merge { .. } => None,
            ModeInput::SaveAs { name } => {
                let title: String = db
                    .read(|c| {
                        Ok(c.prepare_cached("SELECT title FROM items WHERE id = ?1")?
                            .query_row([item], |r| r.get(0))?)
                    })
                    .map_err(failed)?;
                Some(save_as_names(name, &title))
            }
        };
        let mode = if overwrite {
            Mode::Overwrite
        } else {
            Mode::SaveAs
        };
        let attempt = |graph: &Graph| {
            self.saver.prepare_graph(
                unit,
                mode,
                item,
                base,
                graph,
                GraphExtra {
                    names: names.clone(),
                    batch: Some(record.clone()),
                    transient: false,
                    interactive: false,
                },
            )
        };
        let prepared = match attempt(&graph) {
            Err(CoreError::Unwritable(why)) if !overwrite => {
                // 別名は代わりの形式で（ADR-190 (6)。ライターがないときだけ。元を読めないときは替えない）
                let fallbacks: &[&str] = match head.kind {
                    MediaKind::Audio => &["ogg", "wav"],
                    _ => &["png"],
                };
                let mut last = Err(CoreError::Unwritable(why));
                for format in fallbacks {
                    graph.outputs[0].format = FormatChoice::To {
                        format: (*format).to_string(),
                        options: json!({}),
                    };
                    graph.outputs[0].quantize = None;
                    last = attempt(&graph);
                    if !matches!(last, Err(CoreError::Unwritable(_))) {
                        break;
                    }
                }
                last
            }
            other => other,
        };
        match prepared {
            Ok(Flow::Go(w)) => Ok(Outcome::Ready(task, Box::new(w), row_pins.disarm())),
            Ok(Flow::Stop(_)) => Ok(stopped()),
            // 書けない形式（上書き。別名は代わりの形式でも書けない）
            Err(CoreError::Unwritable(why)) => Err(Skip::skipped("FormatUnavailable", why)),
            // 準備の途中で土台が変わった（ゴミ箱に入れられたのを含む）：ヘッドを読み直して 1 回だけやり直す（ゴミ箱なら Trashed に
            // なる）。やり直しても変われば skipped（Conflict）
            Err(CoreError::Conflict(_)) if task.attempt == 0 => Ok(Outcome::Retry(task)),
            Err(e @ CoreError::Conflict(_)) => Err(Skip::skipped("Conflict", e.to_string())),
            // このアイテムに適用できない（レシピの編集操作が種類・形に合わず描けない、アイテムの種類を変える出力の形式。元が壊れて
            // 読めないときの Invalid は failed のまま）
            Err(e @ CoreError::Unfit(_)) => Err(Skip::skipped("NotApplicable", e.to_string())),
            Err(e) => Err(failed(e)),
        }
    }

    /// 末尾に連結して結び付ける（`Engine::instantiate` / `instantiate_with_inputs`。一括のプールで）。結び付けがあれば、
    /// 保存が読むのと同じ入力の形を読む（[`Self::input_shape`]）。終わりからの秒で、見出しの長さが上限しか分からない
    /// （MP3・AAC）なら、形を読めた段でストリーミングで数えた長さで結び付け直す。
    #[allow(clippy::too_many_arguments)]
    fn bind(
        &self,
        unit: &BatchUnit<'_>,
        runtime: &EngineRuntime,
        recipe: &Recipe,
        item: i64,
        head_doc: &Graph,
        facts: &Facts,
        materialized_ml: &[MaterializedMl],
        pre_results: &[MaterializedPreStep],
    ) -> std::result::Result<Flow<kura_engine::recipe::Instance>, Skip> {
        let instantiate = |shapes: &BTreeMap<InputId, Shape>| {
            runtime
                .bulk(|e| {
                    if recipe.is_v2() {
                        e.instantiate_with_inputs(
                            head_doc,
                            recipe,
                            shapes,
                            facts,
                            materialized_ml,
                            pre_results,
                        )
                    } else {
                        e.instantiate(head_doc, recipe, shapes, facts)
                    }
                })
                .map_err(bind_skip)
        };
        if recipe.bindings.is_empty() && !recipe.has_ml_inputs() {
            return instantiate(&BTreeMap::new()).map(Flow::Go);
        }
        if recipe.has_ml_inputs() {
            let head_shapes = self.read_head_header_shapes(unit, runtime, item, head_doc)?;
            return match head_shapes {
                Flow::Go(shapes) => instantiate(&shapes).map(Flow::Go),
                Flow::Stop(end) => Ok(Flow::Stop(end)),
            };
        }
        let read = match self.input_shape(unit, item, head_doc) {
            Ok(Flow::Go(read)) => read,
            Ok(Flow::Stop(end)) => return Ok(Flow::Stop(end)),
            Err(e) => return Err(Skip::failed(&e)),
        };
        let shapes = BTreeMap::from([(InputId(0), read.shape)]);
        match runtime.bulk(|e| {
            if recipe.is_v2() {
                e.instantiate_with_inputs(
                    head_doc,
                    recipe,
                    &shapes,
                    facts,
                    materialized_ml,
                    pre_results,
                )
            } else {
                e.instantiate(head_doc, recipe, &shapes, facts)
            }
        }) {
            Err(BindError::NoLength { .. }) if read.stage.is_some() => {
                let exact = match self.count_frames(unit, &read) {
                    Ok(Flow::Go(shape)) => shape,
                    Ok(Flow::Stop(end)) => return Ok(Flow::Stop(end)),
                    Err(e) => return Err(Skip::failed(&e)),
                };
                instantiate(&BTreeMap::from([(InputId(0), exact)])).map(Flow::Go)
            }
            other => other.map(Flow::Go).map_err(bind_skip),
        }
    }

    /// `schema: 2` レシピの外部実体化段階（M32a。ML 推論・キャッシュ解決および `audio.silence` 有界ストリーミング解析）。
    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    fn materialize_extensions(
        &self,
        unit: &BatchUnit<'_>,
        runtime: &EngineRuntime,
        recipe: &Recipe,
        item: i64,
        head: &versions::Head,
        head_doc: &Graph,
        row_pins: &mut RowPinGuard<'_>,
    ) -> std::result::Result<
        Flow<(
            Vec<MaterializedMl>,
            Vec<MaterializedPreStep>,
            Vec<serde_json::Value>,
        )>,
        Skip,
    > {
        let mut materialized_ml = Vec::new();
        let mut pre_results = Vec::new();
        let mut pre_record = Vec::new();
        if !recipe.ml_inputs.is_empty() {
            match self
                .materialize_ml_inputs(unit, runtime, recipe, item, head, head_doc, row_pins)?
            {
                Flow::Go(list) => materialized_ml = list,
                Flow::Stop(end) => return Ok(Flow::Stop(end)),
            }
        }
        if !recipe.pre_steps.is_empty() {
            match self.materialize_pre_steps(unit, runtime, recipe, item, head, head_doc)? {
                Flow::Go((results, records)) => {
                    pre_results = results;
                    pre_record = records;
                }
                Flow::Stop(end) => return Ok(Flow::Stop(end)),
            }
        }
        Ok(Flow::Go((materialized_ml, pre_results, pre_record)))
    }

    /// 記号 ML スロットを「ヘッダのみ検証＋キャッシュ照合（デコード・Arbiter・予算ゼロ）
    /// → デッドロック不能 `MlArbiter(Bulk)` + 非ブロッキング `try_acquire` → 単一回アンカー準拠レンダリング・単一 RGBA」
    /// の順で実体化する（C1 / H1 / M1 / M2 解消。M32a）。
    #[allow(clippy::too_many_arguments)]
    fn materialize_ml_inputs(
        &self,
        unit: &BatchUnit<'_>,
        runtime: &EngineRuntime,
        recipe: &Recipe,
        item: i64,
        head: &versions::Head,
        head_doc: &Graph,
        row_pins: &mut RowPinGuard<'_>,
    ) -> std::result::Result<Flow<Vec<MaterializedMl>>, Skip> {
        let failed = |e: CoreError| Skip::failed(&e);
        if head.kind != MediaKind::Image {
            return Err(Skip::skipped(
                "NotApplicable",
                "ML マスク処理は画像だけに適用できます".into(),
            ));
        }
        let library = unit.ctx.library();
        let db = library.db();
        let codecs = self.engine.codecs();
        let limits = runtime.bulk(|e| e.limits().clone());
        let mon = UnitMonitor(unit);

        // 1. ヘッダのみで形状・64MP 上限・推定メモリを取得し、DB 記録があればデコードゼロでキャッシュ照合する。
        let (specs, slot_hashes) = self.build_head_input_specs(library, item, head_doc)?;
        let mut header_shapes = BTreeMap::new();
        let mut est_spec = EstimateSpec::new(runtime.bulk_threads() as u64).digests(true);
        let mut file_groups: BTreeMap<std::path::PathBuf, u64> = BTreeMap::new();
        for spec in &specs {
            let (shape, src_path, source) = match &spec.anchor {
                Some(a) => {
                    let ap = library.layout().content_path(&a.hash, &a.ext);
                    match File::open(&ap)
                        .map_err(EngineError::from)
                        .and_then(|f| anchor::shape(&mut BufReader::new(f), &limits))
                    {
                        Ok(s) => (
                            s,
                            ap,
                            kura_engine::render::estimate::Source::Decoder {
                                decoder: &anchor::AnchorDecoder,
                                format: anchor::FORMAT,
                            },
                        ),
                        Err(_) => {
                            let s = runtime
                                .bulk(|_| {
                                    codecs.shape_path_monitored(
                                        &spec.original,
                                        &spec.format,
                                        &spec.opts,
                                        &limits,
                                        &mon,
                                    )
                                })
                                .map_err(|e| {
                                    if matches!(e.root(), EngineError::Canceled) {
                                        CoreError::Canceled
                                    } else {
                                        from_engine("元を読めません", e)
                                    }
                                });
                            let s = match s {
                                Ok((shape, _)) => shape,
                                Err(CoreError::Canceled) => return Ok(Flow::Stop(JobEnd::Paused)),
                                Err(e) => return Err(failed(e)),
                            };
                            (
                                s,
                                spec.original.clone(),
                                kura_engine::render::estimate::Source::Decode {
                                    codecs: &codecs,
                                    format: &spec.format,
                                },
                            )
                        }
                    }
                }
                None => {
                    let s = runtime
                        .bulk(|_| {
                            codecs.shape_path_monitored(
                                &spec.original,
                                &spec.format,
                                &spec.opts,
                                &limits,
                                &mon,
                            )
                        })
                        .map_err(|e| {
                            if matches!(e.root(), EngineError::Canceled) {
                                CoreError::Canceled
                            } else {
                                from_engine("元を読めません", e)
                            }
                        });
                    let s = match s {
                        Ok((shape, _)) => shape,
                        Err(CoreError::Canceled) => return Ok(Flow::Stop(JobEnd::Paused)),
                        Err(e) => return Err(failed(e)),
                    };
                    (
                        s,
                        spec.original.clone(),
                        kura_engine::render::estimate::Source::Decode {
                            codecs: &codecs,
                            format: &spec.format,
                        },
                    )
                }
            };
            header_shapes.insert(spec.id, shape);
            let next_g = file_groups.len() as u64;
            let group = *file_groups.entry(src_path.clone()).or_insert(next_g);
            let len = std::fs::metadata(&src_path).map_or(0, |m| m.len());
            est_spec = est_spec
                .input(spec.id, source)
                .input_len(spec.id, len)
                .input_file_group(spec.id, group);
        }
        let head_plan = runtime
            .bulk(|e| e.compile(head_doc, &header_shapes))
            .map_err(|issues| {
                Skip::skipped("NotApplicable", format!("文書を描けません：{issues}"))
            })?;
        let out_shape = head_plan
            .output_shapes()
            .first()
            .map(|(_, s)| *s)
            .ok_or_else(|| failed(CoreError::Invalid("文書に出力がありません".into())))?;
        let Shape::Image {
            w: Dim::Exact(w64),
            h: Dim::Exact(h64),
            ..
        } = out_shape
        else {
            return Err(Skip::skipped(
                "NotApplicable",
                "ML マスク処理は 1 枚の静止画だけに適用できます".into(),
            ));
        };
        let pixels = w64.saturating_mul(h64);
        if w64 == 0
            || h64 == 0
            || w64 > u64::from(MAX_DIM)
            || h64 > u64::from(MAX_DIM)
            || pixels > MAX_PIXELS
        {
            return Err(Skip::skipped(
                "NotApplicable",
                format!("ML マスク処理の対応寸法外です（{w64}×{h64} px）"),
            ));
        }
        let w = w64 as u32;
        let h = h64 as u32;
        let mask_shape = Shape::Image {
            w: Dim::Exact(w64),
            h: Dim::Exact(h64),
            fmt: kura_engine::value::PixelFormat::Gray8,
        };

        let mut results: Vec<Option<MaterializedMl>> = vec![None; recipe.ml_inputs.len()];
        let mut params_list: Vec<String> = Vec::with_capacity(recipe.ml_inputs.len());
        let mut missed: Vec<usize> = Vec::new();
        for slot in &recipe.ml_inputs {
            // 対話専用生成器（LaMa / SAM 2.1）はデコード・キャッシュ照合前に明示早期拒否する（M4）
            let parsed_gen = MlGenerator::parse(&slot.generator);
            if matches!(parsed_gen, Some(MlGenerator::Lama | MlGenerator::Sam2)) {
                return Err(Skip::skipped(
                    "Unsupported",
                    format!("一括処理は ML 生成器 {} に対応していません", slot.generator),
                ));
            }
            // Vision・BiRefNet 取り込みレシピは空オブジェクト `{}` のみ受理し、
            // 旧 modelSha256・canvas/offset・未知キー等の非空引数は照合・推論前に拒否する。
            let is_empty_obj = slot.params_json.as_object().is_some_and(|o| o.is_empty());
            if matches!(
                parsed_gen,
                Some(MlGenerator::Foreground | MlGenerator::Person | MlGenerator::BiRefNet)
            ) && !is_empty_obj
            {
                return Err(Skip::skipped(
                    "Unsupported",
                    format!(
                        "ML 生成器 {} では空以外のパラメータを指定できません",
                        slot.generator
                    ),
                ));
            }
            let runtime_params = if parsed_gen == Some(MlGenerator::BiRefNet) {
                let digest =
                    crate::ml_models::manifest::manifest(crate::ml_models::MlModelId::BiRefNet)
                        .manifest_digest();
                serde_json::json!({ "modelSha256": digest })
            } else {
                slot.params_json.clone()
            };
            let params_str = String::from_utf8(
                kura_engine::digest::canonical_within(
                    &runtime_params,
                    kura_engine::recipe::MAX_ML_PARAMS_BYTES,
                )
                .map_err(|e| failed(from_engine("ML スロット引数を正規化できません", e)))?,
            )
            .map_err(|e| failed(CoreError::Invalid(e.to_string())))?;
            params_list.push(params_str);
        }

        // DB 記録（アンカーまたは前バージョンの item_version_inputs）から全入力の value_digest が分かればデコードゼロで照合
        let recorded_fps: BTreeMap<InputId, [u8; 32]> = {
            let mut map = BTreeMap::new();
            for spec in &specs {
                if let Some(rec) = &spec.recorded {
                    map.insert(spec.id, rec.decoded.value_digest.0);
                }
            }
            if map.len() < specs.len()
                && head.version > 0
                && let Ok(Some(ver_id)) = db.read(|c| {
                    Ok(c.prepare_cached(
                        "SELECT id FROM item_versions WHERE item_id = ?1 AND version = ?2",
                    )?
                    .query_row(params![item, head.version], |r| r.get::<_, i64>(0))
                    .optional()?)
                })
                && let Ok(rows) = db.read(|c| {
                    let mut stmt = c.prepare_cached(
                        "SELECT input, value_digest FROM item_version_inputs WHERE version_id = ?1",
                    )?;
                    let list = stmt.query_map([ver_id], |r| {
                        Ok((r.get::<_, i64>(0)?, r.get::<_, Vec<u8>>(1)?))
                    })?;
                    Ok(list.collect::<std::result::Result<Vec<_>, _>>()?)
                })
            {
                for (inp_id, vd) in rows {
                    if let (Ok(id_u16), Ok(hash)) =
                        (u16::try_from(inp_id), <[u8; 32]>::try_from(vd.as_slice()))
                    {
                        map.entry(InputId(id_u16)).or_insert(hash);
                    }
                }
            }
            map
        };
        let header_input_key = if recorded_fps.len() == specs.len()
            && let Some(out_def) = head_doc.outputs.first()
        {
            let mut fp_inputs = BTreeMap::new();
            for ((id, src_hash), _) in slot_hashes.iter().zip(&specs) {
                if let (Some(vd), Some(sh)) = (recorded_fps.get(id), header_shapes.get(id)) {
                    let _ = sh;
                    fp_inputs.insert(
                        *id,
                        kura_engine::render::cache::FingerprintedInput {
                            value: kura_engine::Value::Image(Arc::new(kura_engine::value::Image {
                                px: kura_engine::value::Raster::from_rows(
                                    1,
                                    1,
                                    kura_engine::value::PixelFormat::Gray8,
                                    None,
                                    &[0],
                                )
                                .map_err(|e| failed(from_engine("指紋計算に失敗しました", e)))?,
                                meta: kura_engine::value::ImageMeta::default(),
                            })),
                            source: Digest(*src_hash),
                            fingerprint: Fingerprint(Digest(*vd)),
                        },
                    );
                }
            }
            if fp_inputs.len() == specs.len() {
                runtime
                    .bulk(|e| e.fingerprints(&head_plan, &fp_inputs))
                    .ok()
                    .and_then(|fps| fps.port(out_def.from))
                    .map(|port_fp| compute_ml_input_key(port_fp, IPoint { x: 0, y: 0 }, (w64, h64)))
            } else {
                None
            }
        } else {
            None
        };

        for (idx, slot) in recipe.ml_inputs.iter().enumerate() {
            if let Some(hk) = header_input_key
                && let Some(hit) = ml_assets::lookup_cached_by_input_key(
                    library,
                    &hk,
                    &slot.generator,
                    &params_list[idx],
                    Some((w, h)),
                )
                .map_err(failed)?
            {
                let hash = hit.record.hash;
                row_pins.pin_hit(hit).map_err(failed)?;
                results[idx] = Some(MaterializedMl {
                    slot: slot.slot.clone(),
                    hash: Digest(hash),
                    shape: mask_shape,
                });
                continue;
            }
            missed.push(idx);
        }
        if missed.is_empty() {
            let out = results
                .into_iter()
                .collect::<Option<Vec<_>>>()
                .ok_or_else(|| failed(CoreError::Invalid("ML 結果が欠けています".into())))?;
            return Ok(Flow::Go(out));
        }

        // 未キャッシュのスロットに対してプロバイダおよび生成器の実装有無をデコード・ワーカー起動前に事前検証する
        let Some(provider) = self.engine.ml_mask_provider() else {
            return Err(Skip::skipped(
                "Unavailable",
                "この環境では機械学習のマスク生成に対応していません".into(),
            ));
        };
        for &idx in &missed {
            let slot = &recipe.ml_inputs[idx];
            let Some(gen_id) = MlGenerator::parse(&slot.generator) else {
                return Err(Skip::skipped(
                    "Unsupported",
                    format!("この環境は ML 生成器 {} に対応していません", slot.generator),
                ));
            };
            if matches!(gen_id, MlGenerator::Lama | MlGenerator::Sam2) || !provider.supports(gen_id)
            {
                return Err(Skip::skipped(
                    "Unsupported",
                    format!("この環境は ML 生成器 {} に対応していません", slot.generator),
                ));
            }
        }
        // 未キャッシュの BiRefNet スロットがあるときは、予算確保・描画・RGBA 変換・ワーカー起動前に
        // モデル管理状態（None・未導入・破損・導入中）を確認して即座に ModelUnavailable スキップする。
        if missed
            .iter()
            .any(|&idx| recipe.ml_inputs[idx].generator == "coreml.birefnet/1")
            && let Some(reason) = birefnet_unavailable_reason(self.engine.as_ref())
        {
            return Err(Skip::skipped("ModelUnavailable", reason));
        }

        let est = runtime
            .bulk(|e| e.estimate(&head_plan, &est_spec, None))
            .map_err(|e| failed(from_engine("ML 入力のメモリを見積もれません", e)))?;
        let extra_bytes = ml_extra_bytes(pixels, missed.len());
        let mut need = est
            .peak
            .max(out_shape.value_bytes().saturating_add(extra_bytes));
        if need > runtime.budget().total() {
            return Err(failed(CoreError::TooLarge(
                "ML 推論に必要なメモリが予算の上限を超えています".into(),
            )));
        }

        // 2. デッドロック不能ループ（C1）：`ml_slot` を持ったままブロッキング `budget.acquire` しない。
        //    `try_acquire` 失敗時は必ず `ml_slot` を手放してから `budget.acquire` で待機し直す。
        let (ml_slot, lease, img, input_digest, input_key) = loop {
            let ml_slot = match self.engine.ml_arbiter().acquire(MlPriority::Bulk, &mon) {
                Ok(guard) => guard,
                Err(MlWorkerError::Canceled) => return Ok(Flow::Stop(JobEnd::Paused)),
                Err(err) => return Err(Skip::failed(&CoreError::Invalid(err.to_string()))),
            };
            if let Some(hk) = header_input_key {
                let mut still_missed = Vec::new();
                for idx in missed.iter().copied() {
                    if results[idx].is_some() {
                        continue;
                    }
                    let slot = &recipe.ml_inputs[idx];
                    if let Some(hit) = ml_assets::lookup_cached_by_input_key(
                        library,
                        &hk,
                        &slot.generator,
                        &params_list[idx],
                        Some((w, h)),
                    )
                    .map_err(failed)?
                    {
                        let hash = hit.record.hash;
                        row_pins.pin_hit(hit).map_err(failed)?;
                        results[idx] = Some(MaterializedMl {
                            slot: slot.slot.clone(),
                            hash: Digest(hash),
                            shape: mask_shape,
                        });
                    } else {
                        still_missed.push(idx);
                    }
                }
                missed = still_missed;
                if missed.is_empty() {
                    drop(ml_slot);
                    let out = results
                        .into_iter()
                        .collect::<Option<Vec<_>>>()
                        .ok_or_else(|| {
                            failed(CoreError::Invalid("ML 結果が欠けています".into()))
                        })?;
                    return Ok(Flow::Go(out));
                }
            }
            let lease = match runtime.budget().try_acquire(need, Class::Bulk) {
                Ok(Some(l)) => l,
                Ok(None) => {
                    // 開いている Editor がいつでも MlArbiter(Interactive) を取れるよう先に手放す
                    drop(ml_slot);
                    let probe = match runtime.budget().acquire(need, Class::Bulk, &mon) {
                        Ok(p) => p,
                        Err(e) if matches!(e.root(), EngineError::Canceled) => {
                            return Ok(Flow::Stop(JobEnd::Paused));
                        }
                        Err(e) => {
                            return Err(failed(from_engine("ML 入力のメモリを確保できません", e)));
                        }
                    };
                    drop(probe);
                    continue;
                }
                Err(e) => return Err(failed(from_engine("ML 入力のメモリを確保できません", e))),
            };

            match self.render_head_image_with_lease(
                unit,
                runtime,
                head_doc,
                &specs,
                &slot_hashes,
                extra_bytes,
                lease.bytes(),
            )? {
                HeadRender::Ready(img, input_digest, input_key) => {
                    break (ml_slot, lease, img, input_digest, input_key);
                }
                HeadRender::NeedMoreBudget(new_need) => {
                    drop(lease);
                    drop(ml_slot);
                    if new_need > runtime.budget().total() {
                        return Err(failed(CoreError::TooLarge(
                            "ML 推論に必要なメモリが予算の上限を超えています".into(),
                        )));
                    }
                    need = new_need;
                }
                HeadRender::Stop(end) => return Ok(Flow::Stop(end)),
            }
        };

        if img.px.width() != w || img.px.height() != h {
            return Err(failed(CoreError::Conflict(
                "ML 推論中にヘッドの画像の寸法が変わりました".into(),
            )));
        }

        // 3. デコード済み `input_digest` / `input_key` でキャッシュ再照合（tEXt 違い同一画素の再利用）
        let mut still_missed = Vec::new();
        for idx in missed {
            let slot = &recipe.ml_inputs[idx];
            if let Some(hit) = ml_assets::lookup_cached_verified(
                library,
                &input_digest,
                &slot.generator,
                &params_list[idx],
                &input_key,
                Some((w, h)),
            )
            .map_err(failed)?
            {
                let hash = hit.record.hash;
                row_pins.pin_hit(hit).map_err(failed)?;
                results[idx] = Some(MaterializedMl {
                    slot: slot.slot.clone(),
                    hash: Digest(hash),
                    shape: mask_shape,
                });
            } else {
                still_missed.push(idx);
            }
        }
        if still_missed.is_empty() {
            drop(img);
            drop(ml_slot);
            drop(lease);
            let out = results
                .into_iter()
                .collect::<Option<Vec<_>>>()
                .ok_or_else(|| failed(CoreError::Invalid("ML 結果が欠けています".into())))?;
            return Ok(Flow::Go(out));
        }

        // 4. 単一回ストレート RGBA8 変換 → 元画像即解放 → BiRefNet を先に全実行 →
        //    Vision スロットがあれば同バッファをインプレースで乗算済み RGBA8 へ変換して実行（同時保持 RGBA 1 本）。
        let color_space = resolve_ml_color_space(head_doc.working_color_space, &img);
        let mut birefnet_indices: Vec<usize> = Vec::new();
        let mut vision_indices: Vec<(usize, MlGenerator)> = Vec::new();
        for idx in still_missed {
            let slot = &recipe.ml_inputs[idx];
            let Some(generator) = MlGenerator::parse(&slot.generator) else {
                drop(ml_slot);
                return Err(Skip::skipped(
                    "Unsupported",
                    format!("この環境は ML 生成器 {} に対応していません", slot.generator),
                ));
            };
            match generator {
                MlGenerator::BiRefNet => birefnet_indices.push(idx),
                MlGenerator::Foreground | MlGenerator::Person => {
                    vision_indices.push((idx, generator));
                }
                MlGenerator::Lama | MlGenerator::Sam2 => {
                    drop(ml_slot);
                    return Err(Skip::skipped(
                        "Unsupported",
                        format!("一括処理は ML 生成器 {} に対応していません", slot.generator),
                    ));
                }
            }
        }
        let mut rgba_buf_opt = if !birefnet_indices.is_empty() || !vision_indices.is_empty() {
            Some(
                image_to_straight_rgba8(&img)
                    .map_err(|e| failed(CoreError::Invalid(e.to_string())))?,
            )
        } else {
            None
        };
        drop(img);

        let mut run_order: Vec<(usize, MlGenerator, bool)> =
            Vec::with_capacity(birefnet_indices.len() + vision_indices.len());
        let has_vision = !vision_indices.is_empty();
        for (pos, idx) in birefnet_indices.iter().copied().enumerate() {
            let is_last_overall = !has_vision && pos + 1 == birefnet_indices.len();
            run_order.push((idx, MlGenerator::BiRefNet, is_last_overall));
        }
        for (pos, (idx, generator)) in vision_indices.iter().copied().enumerate() {
            let is_last_overall = pos + 1 == vision_indices.len();
            run_order.push((idx, generator, is_last_overall));
        }

        let mut premultiplied_in_place = false;
        let mut generated_list = Vec::with_capacity(run_order.len());
        for (idx, generator, take_buf) in run_order {
            if generator != MlGenerator::BiRefNet && !premultiplied_in_place {
                if let Some(buf) = rgba_buf_opt.as_mut() {
                    premultiply_rgba8_in_place(buf);
                }
                premultiplied_in_place = true;
            }
            let rgba_buf = if take_buf {
                rgba_buf_opt.take()
            } else {
                rgba_buf_opt.clone()
            }
            .ok_or_else(|| failed(CoreError::Invalid("ML RGBA バッファがありません".into())))?;
            let req = MlMaskRequest {
                generator,
                color_space,
                width: w,
                height: h,
                rgba_premultiplied: rgba_buf,
                staging_dir: library.layout().staging_dir(),
            };
            match provider.generate_mask(req, &mon) {
                Ok(MlMaskOutcome::Generated(g)) => generated_list.push((idx, generator, g)),
                Ok(MlMaskOutcome::Empty) => {
                    drop(ml_slot);
                    return Err(Skip::skipped(
                        "NotApplicable",
                        match generator {
                            MlGenerator::Foreground | MlGenerator::BiRefNet => {
                                "被写体が見つかりませんでした".into()
                            }
                            MlGenerator::Person => "人物が見つかりませんでした".into(),
                            MlGenerator::Lama | MlGenerator::Sam2 => {
                                "対象が見つかりませんでした".into()
                            }
                        },
                    ));
                }
                Err(MlWorkerError::Canceled) => {
                    drop(ml_slot);
                    return Ok(Flow::Stop(JobEnd::Paused));
                }
                Err(MlWorkerError::Unsupported(m)) => {
                    drop(ml_slot);
                    return Err(Skip::skipped("Unsupported", m));
                }
                Err(MlWorkerError::Unavailable(m)) => {
                    drop(ml_slot);
                    return Err(Skip::skipped("Unavailable", m));
                }
                Err(MlWorkerError::ModelUnavailable { message, .. }) => {
                    drop(ml_slot);
                    return Err(Skip::skipped("ModelUnavailable", message));
                }
                Err(MlWorkerError::Busy(message)) => {
                    drop(ml_slot);
                    if generator == MlGenerator::BiRefNet
                        && let Some(reason) = birefnet_unavailable_reason(self.engine.as_ref())
                    {
                        return Err(Skip::skipped("ModelUnavailable", reason));
                    }
                    return Err(Skip::failed(&CoreError::Busy(message)));
                }
                Err(err) => {
                    drop(ml_slot);
                    return Err(Skip::failed(&CoreError::Invalid(err.to_string())));
                }
            }
        }
        // 全推論完了直後に Arbiter 枠を解放し、登録・ピン処理を跨がない
        drop(ml_slot);

        let mut registered = Vec::with_capacity(generated_list.len());
        for (idx, generator, generated) in generated_list {
            let hit = ml_assets::register_png(
                library,
                &generated.png_bytes,
                &NewMlAsset {
                    generator: generator.as_str(),
                    params_json: &params_list[idx],
                    input_digest,
                    input_key,
                    os_version: &generated.os_version,
                    compute_device: &generated.compute_device,
                },
            )
            .map_err(failed)?;
            registered.push((idx, hit));
        }
        drop(lease);
        for (idx, hit) in registered {
            let slot = &recipe.ml_inputs[idx];
            let hash = hit.record.hash;
            row_pins.pin_hit(hit).map_err(failed)?;
            results[idx] = Some(MaterializedMl {
                slot: slot.slot.clone(),
                hash: Digest(hash),
                shape: mask_shape,
            });
        }

        let out = results
            .into_iter()
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| failed(CoreError::Invalid("ML 結果が欠けています".into())))?;
        Ok(Flow::Go(out))
    }

    /// `head_doc` の全入力スロット（主入力＋既存 `Fixed`＋アンカー情報）を解決する。
    fn build_head_input_specs(
        &self,
        library: &Library,
        item: i64,
        head_doc: &Graph,
    ) -> std::result::Result<HeadInputSpecs, Skip> {
        let failed = |e: CoreError| Skip::failed(&e);
        let db = library.db();
        let original = db
            .read(|c| versions::original(c, item))
            .map_err(failed)?
            .ok_or_else(|| Skip::skipped("Gone", "アイテムがありません".into()))?;
        let primary_format = format_id(&original.ext).ok_or_else(|| {
            Skip::skipped(
                "NotApplicable",
                format!("元の形式（{}）を読めません", original.ext),
            )
        })?;
        let original_path = library.layout().content_path(&original.hash, &original.ext);
        let mut sorted_slots = head_doc.inputs.clone();
        sorted_slots.sort_by_key(|s| s.id);
        let mut specs: Vec<MultiInputSpec> = Vec::with_capacity(sorted_slots.len());
        let mut slot_hashes: Vec<(InputId, [u8; 32])> = Vec::with_capacity(sorted_slots.len());
        for slot in &sorted_slots {
            match slot.role {
                InputRole::Primary => {
                    let opt_digest = anchors::options_digest(&slot.decode).map_err(failed)?;
                    let slot_anchor = db
                        .read(|c| anchors::find(c, &original.hash, &opt_digest))
                        .map_err(failed)?;
                    let rec =
                        slot_anchor
                            .as_ref()
                            .map(|a| kura_engine::codec::recorded::RecordedInput {
                                source: Digest(original.hash),
                                format: primary_format.to_string(),
                                options: slot.decode.clone(),
                                decoded: a.decoded.clone(),
                                anchor: Some(Digest(a.hash)),
                            });
                    slot_hashes.push((slot.id, original.hash));
                    specs.push(MultiInputSpec {
                        id: slot.id,
                        original: original_path.clone(),
                        format: primary_format.to_string(),
                        opts: slot.decode.clone(),
                        recorded: rec,
                        anchor: slot_anchor,
                    });
                }
                InputRole::Fixed { hash } => {
                    let (_, ext, _) = db
                        .read(|c| ledger::blob_of(c, &hash.0))
                        .map_err(failed)?
                        .ok_or_else(|| {
                            failed(CoreError::NotFound("固定の素材が見つかりません".into()))
                        })?;
                    let fmt = crate::edit::fixed_format_id(&ext).ok_or_else(|| {
                        Skip::skipped("NotApplicable", format!("固定の形式（{ext}）を読めません"))
                    })?;
                    let opt_digest = anchors::options_digest(&slot.decode).map_err(failed)?;
                    let fixed_anchor = db
                        .read(|c| anchors::find(c, &hash.0, &opt_digest))
                        .map_err(failed)?;
                    let rec = fixed_anchor.as_ref().map(|a| {
                        kura_engine::codec::recorded::RecordedInput {
                            source: hash,
                            format: fmt.to_string(),
                            options: slot.decode.clone(),
                            decoded: a.decoded.clone(),
                            anchor: Some(Digest(a.hash)),
                        }
                    });
                    slot_hashes.push((slot.id, hash.0));
                    specs.push(MultiInputSpec {
                        id: slot.id,
                        original: library.layout().content_path(&hash.0, &ext),
                        format: fmt.to_string(),
                        opts: slot.decode.clone(),
                        recorded: rec,
                        anchor: fixed_anchor,
                    });
                }
                InputRole::Selection => {
                    return Err(Skip::skipped(
                        "NotApplicable",
                        "選択入力には ML マスクを適用できません".into(),
                    ));
                }
            }
        }
        Ok((specs, slot_hashes))
    }

    /// `head_doc` の全入力スロットの実形状をヘッダのみで読む（`bind` での空間検証用。H1）。
    fn read_head_header_shapes(
        &self,
        unit: &BatchUnit<'_>,
        runtime: &EngineRuntime,
        item: i64,
        head_doc: &Graph,
    ) -> std::result::Result<Flow<BTreeMap<InputId, Shape>>, Skip> {
        let failed = |e: CoreError| Skip::failed(&e);
        let library = unit.ctx.library();
        let codecs = self.engine.codecs();
        let limits = runtime.bulk(|e| e.limits().clone());
        let mon = UnitMonitor(unit);
        let (specs, _) = self.build_head_input_specs(library, item, head_doc)?;
        let mut shapes = BTreeMap::new();
        for spec in &specs {
            let shape = if let Some(a) = &spec.anchor {
                let ap = library.layout().content_path(&a.hash, &a.ext);
                File::open(&ap)
                    .map_err(EngineError::from)
                    .and_then(|f| anchor::shape(&mut BufReader::new(f), &limits))
                    .or_else(|_| {
                        runtime
                            .bulk(|_| {
                                codecs.shape_path_monitored(
                                    &spec.original,
                                    &spec.format,
                                    &spec.opts,
                                    &limits,
                                    &mon,
                                )
                            })
                            .map(|(s, _)| s)
                    })
            } else {
                runtime
                    .bulk(|_| {
                        codecs.shape_path_monitored(
                            &spec.original,
                            &spec.format,
                            &spec.opts,
                            &limits,
                            &mon,
                        )
                    })
                    .map(|(s, _)| s)
            };
            match shape {
                Ok(s) => {
                    shapes.insert(spec.id, s);
                }
                Err(e) if matches!(e.root(), EngineError::Canceled) => {
                    return Ok(Flow::Stop(JobEnd::Paused));
                }
                Err(e) => return Err(failed(from_engine("元を読めません", e))),
            }
        }
        Ok(Flow::Go(shapes))
    }

    /// 既に取得済みの `lease`（`held_bytes`）のもとで `head_doc` を 1 回だけアンカー準拠レンダリングする。
    /// アンカーフォールバック等で必要量が増えた場合は `HeadRender::NeedMoreBudget` を返す。
    #[allow(clippy::too_many_arguments)]
    fn render_head_image_with_lease(
        &self,
        unit: &BatchUnit<'_>,
        runtime: &EngineRuntime,
        head_doc: &Graph,
        specs: &[MultiInputSpec],
        slot_hashes: &[(InputId, [u8; 32])],
        extra_bytes: u64,
        held_bytes: u64,
    ) -> std::result::Result<HeadRender, Skip> {
        let failed = |e: CoreError| Skip::failed(&e);
        let library = unit.ctx.library();
        let codecs = self.engine.codecs();
        let limits = runtime.bulk(|e| e.limits().clone());
        let mon = UnitMonitor(unit);
        let mut warnings = Vec::new();
        let mut need_more: Option<u64> = None;
        let read = match read_multi_inputs(
            unit,
            runtime,
            &codecs,
            library.layout(),
            &limits,
            &mon,
            specs,
            "ML 入力画像を読めません",
            true,
            &mut warnings,
            |planned, shapes| {
                let plan = runtime
                    .bulk(|e| e.compile(head_doc, shapes))
                    .map_err(|issues| CoreError::Unfit(format!("文書を描けません：{issues}")))?;
                let out_shape = plan
                    .output_shapes()
                    .first()
                    .map(|(_, s)| *s)
                    .ok_or_else(|| CoreError::Invalid("文書に出力がありません".into()))?;
                let mut est_spec = EstimateSpec::new(runtime.bulk_threads() as u64).digests(true);
                let mut file_groups: BTreeMap<std::path::PathBuf, u64> = BTreeMap::new();
                for (id, ms, how) in planned {
                    let path = how.path(&ms.original);
                    let next_g = file_groups.len() as u64;
                    let group = *file_groups.entry(path.to_path_buf()).or_insert(next_g);
                    let len = std::fs::metadata(path).map_or(0, |m| m.len());
                    est_spec = est_spec
                        .input(*id, how.source(&codecs))
                        .input_len(*id, len)
                        .input_file_group(*id, group);
                }
                let est = runtime
                    .bulk(|e| e.estimate(&plan, &est_spec, None))
                    .map_err(|e| from_engine("ML 入力のメモリを見積もれません", e))?;
                let need = est
                    .peak
                    .max(out_shape.value_bytes().saturating_add(extra_bytes));
                if need > held_bytes {
                    need_more = Some(need);
                    return Err(CoreError::Canceled);
                }
                Ok(Flow::Go(plan))
            },
        ) {
            Ok(Flow::Go(MultiRead::Read { inputs, prep })) => (inputs, prep),
            Ok(Flow::Go(MultiRead::Unavailable(m) | MultiRead::Mismatch(m))) => {
                return Err(failed(CoreError::Mismatch(m)));
            }
            Ok(Flow::Stop(end)) => return Ok(HeadRender::Stop(end)),
            Err(CoreError::Canceled) => {
                if let Some(n) = need_more {
                    return Ok(HeadRender::NeedMoreBudget(n));
                }
                return Ok(HeadRender::Stop(JobEnd::Paused));
            }
            Err(e @ CoreError::Unfit(_)) => {
                return Err(Skip::skipped("NotApplicable", e.to_string()));
            }
            Err(e) => return Err(failed(e)),
        };
        let (decoded_inputs, plan) = read;
        let mut values = BTreeMap::new();
        let mut fp_inputs = BTreeMap::new();
        for ((id, src_hash), decoded) in slot_hashes.iter().copied().zip(decoded_inputs) {
            let source = Digest(src_hash);
            let fp = Fingerprint::of_decoded(&decoded.decoded);
            values.insert(
                id,
                kura_engine::render::InputValue {
                    value: decoded.value.clone(),
                    source,
                },
            );
            fp_inputs.insert(
                id,
                kura_engine::render::cache::FingerprintedInput {
                    value: decoded.value,
                    source,
                    fingerprint: fp,
                },
            );
        }
        let Some(out_def) = head_doc.outputs.first() else {
            return Err(failed(CoreError::Invalid("文書に出力がありません".into())));
        };
        let fps = runtime
            .bulk(|e| e.fingerprints(&plan, &fp_inputs))
            .map_err(|e| failed(from_engine("出力指紋を計算できません", e)))?;
        let port_fp = fps
            .port(out_def.from)
            .ok_or_else(|| failed(CoreError::Invalid("出力ポートの指紋がありません".into())))?;
        drop(fp_inputs);
        let rendered = match runtime.bulk(|e| e.render(&plan, &values, &mon)) {
            Ok(r) => r,
            Err(e) if matches!(e.root(), EngineError::Canceled) => {
                return Ok(HeadRender::Stop(JobEnd::Paused));
            }
            Err(e) => return Err(failed(from_engine("ML 入力用の画像を描けません", e))),
        };
        drop(values);
        let Some(out) = rendered.outputs.into_iter().next() else {
            return Err(failed(CoreError::Invalid("文書に出力がありません".into())));
        };
        let digest = out
            .value
            .digest()
            .map_err(|e| failed(from_engine("入力画像の指紋を計算できません", e)))?;
        let Value::Image(img) = out.value else {
            return Err(Skip::skipped(
                "NotApplicable",
                "ML マスク処理は 1 枚の静止画だけに適用できます".into(),
            ));
        };
        let input_key = compute_ml_input_key(
            port_fp,
            IPoint { x: 0, y: 0 },
            (u64::from(img.px.width()), u64::from(img.px.height())),
        );
        Ok(HeadRender::Ready(img, digest.0, input_key))
    }

    /// 事前解析ステップ（`AudioTrimSilence`）を有界ストリーミング解析で実行する（60 分級でも全量 RAM 展開なし）。
    fn materialize_pre_steps(
        &self,
        unit: &BatchUnit<'_>,
        runtime: &EngineRuntime,
        recipe: &Recipe,
        item: i64,
        head: &versions::Head,
        head_doc: &Graph,
    ) -> std::result::Result<Flow<PreStepOutput>, Skip> {
        let failed = |e: CoreError| Skip::failed(&e);
        let mut results = Vec::new();
        let mut records = Vec::new();
        for step in &recipe.pre_steps {
            match *step {
                PreAnalysisStep::AudioTrimSilence {
                    threshold_db,
                    min_silence_ms,
                    pad_ms,
                } => {
                    if head.kind != MediaKind::Audio {
                        return Err(Skip::skipped(
                            "NotApplicable",
                            "無音自動トリムは音声だけに適用できます".into(),
                        ));
                    }
                    let library = unit.ctx.library();
                    let db = library.db();
                    let codecs = self.engine.codecs();
                    let limits = runtime.bulk(|e| e.limits().clone());
                    let mon = UnitMonitor(unit);
                    let original = db
                        .read(|c| versions::original(c, item))
                        .map_err(failed)?
                        .ok_or_else(|| Skip::skipped("Gone", "アイテムがありません".into()))?;
                    let format = format_id(&original.ext).ok_or_else(|| {
                        Skip::skipped(
                            "NotApplicable",
                            format!("元の形式（{}）を読めません", original.ext),
                        )
                    })?;
                    let opts = head_doc
                        .inputs
                        .first()
                        .map(|s| s.decode.clone())
                        .unwrap_or_default();
                    let options_digest = anchors::options_digest(&opts).map_err(failed)?;
                    let found = db
                        .read(|c| anchors::find(c, &original.hash, &options_digest))
                        .map_err(failed)?;
                    let original_path =
                        library.layout().content_path(&original.hash, &original.ext);
                    let scx = StreamCx {
                        ctx: unit,
                        runtime,
                        codecs: &codecs,
                        engine: &self.engine,
                        layout: library.layout(),
                        original: &original_path,
                        original_hash: original.hash,
                        format,
                        opts: &opts,
                        limits: &limits,
                        mon: &mon,
                        class: Class::Bulk,
                    };
                    let mut passes = StreamPasses::new(&scx, 1.0, false);
                    let mut warnings = Vec::new();
                    let mut work = None;
                    let want = match &found {
                        Some(a) => StreamWant::Recorded {
                            decoded: &a.decoded,
                            platform: true,
                        },
                        None => StreamWant::Any,
                    };
                    let stream_in = match read_stream_input(
                        &scx,
                        found.clone(),
                        want,
                        "無音を解析できません",
                        &mut warnings,
                        &mut passes,
                        &mut work,
                    )
                    .map_err(failed)?
                    {
                        Flow::Go(r) => r.or_mismatch().map_err(failed)?,
                        Flow::Stop(end) => return Ok(Flow::Stop(end)),
                    };
                    let resident_bytes = stream_in.resident;
                    let in_shape = stream_in.value.shape();
                    let Shape::Audio {
                        rate,
                        frames: Dim::Exact(total_frames),
                        ..
                    } = in_shape
                    else {
                        return Err(Skip::skipped(
                            "NotApplicable",
                            "長さの確定しない音声には無音自動トリムを使えません".into(),
                        ));
                    };
                    let shapes = BTreeMap::from([(InputId(0), in_shape)]);
                    let plan =
                        runtime
                            .bulk(|e| e.compile(head_doc, &shapes))
                            .map_err(|issues| {
                                Skip::skipped(
                                    "NotApplicable",
                                    format!("音声を計画できません：{issues}"),
                                )
                            })?;
                    let out_id = head_doc
                        .outputs
                        .first()
                        .map_or(kura_engine::doc::OutputId(0), |o| o.id);
                    let out_shape = plan
                        .output_shapes()
                        .into_iter()
                        .find(|(id, _)| *id == out_id)
                        .map(|(_, s)| s)
                        .ok_or_else(|| {
                            failed(CoreError::Invalid("文書に出力がありません".into()))
                        })?;
                    let Shape::Audio {
                        rate: out_rate,
                        frames: Dim::Exact(out_frames),
                        ..
                    } = out_shape
                    else {
                        let _ = rate;
                        let _ = total_frames;
                        return Err(Skip::skipped(
                            "NotApplicable",
                            "長さの確定しない音声には無音自動トリムを使えません".into(),
                        ));
                    };
                    let src_fp =
                        kura_engine::render::cache::Fingerprint::of_decoded(&stream_in.decoded);
                    let inputs = BTreeMap::from([(
                        InputId(0),
                        kura_engine::render::cache::FingerprintedInput {
                            value: stream_in.value,
                            source: Digest(original.hash),
                            fingerprint: src_fp,
                        },
                    )]);
                    let mut cache = kura_engine::render::cache::NodeCache::new(0);
                    let decision = match auto_trim::scan_silence_bulk(
                        runtime,
                        &plan,
                        &inputs,
                        &mut cache,
                        out_id,
                        &out_shape,
                        out_rate,
                        out_frames,
                        threshold_db,
                        min_silence_ms,
                        pad_ms,
                        resident_bytes,
                        &mon,
                    ) {
                        Ok(d) => d,
                        Err(e) if matches!(e.root(), EngineError::Canceled) => {
                            return Ok(Flow::Stop(JobEnd::Paused));
                        }
                        Err(e) => return Err(failed(from_engine("無音を解析できません", e))),
                    };
                    drop(inputs);
                    drop(cache);
                    drop(work);
                    match decision {
                        TrimDecision::AllSilent => {
                            return Err(Skip::skipped(
                                "AllSilent",
                                "全体が無音のためトリムできませんでした".into(),
                            ));
                        }
                        TrimDecision::NoChange => {
                            results.push(MaterializedPreStep::AudioTrimNoChange);
                            records.push(json!({
                                "type": "audioTrimSilence",
                                "status": "noChange",
                                "thresholdDb": threshold_db,
                                "minSilenceMs": min_silence_ms,
                                "padMs": pad_ms,
                            }));
                        }
                        TrimDecision::Trim { start, end } => {
                            results.push(MaterializedPreStep::AudioTrim { start, end });
                            records.push(json!({
                                "type": "audioTrimSilence",
                                "status": "trimmed",
                                "start": start,
                                "end": end,
                                "originalFrames": out_frames,
                                "thresholdDb": threshold_db,
                                "minSilenceMs": min_silence_ms,
                                "padMs": pad_ms,
                            }));
                        }
                    }
                }
            }
        }
        Ok(Flow::Go((results, records)))
    }

    /// 結び付けのための入力 0 の形（保存が読むのと同じもの。[`read_input_shape`]）：段ごとに一括の枠で予算を待ち、OS の段なら
    /// 読む前後に行のフラグを置く。
    fn input_shape(
        &self,
        unit: &BatchUnit<'_>,
        item: i64,
        head_doc: &Graph,
    ) -> Result<Flow<InputRead>> {
        let runtime = self.engine.runtime()?.clone();
        let hooks = JobShape {
            unit,
            mon: UnitMonitor(unit),
            runtime: &runtime,
        };
        read_input_shape(&self.engine, unit.ctx.library(), item, head_doc, &hooks)
    }

    /// 見出しの長さが上限しか分からない音声（MP3・AAC）の長さを、形を読めた段でストリーミングで数える（予算はその段のストリーミングで読む見積もり。
    /// OS の段なら読む前後に行のフラグを置く）。
    fn count_frames(&self, unit: &BatchUnit<'_>, read: &InputRead) -> Result<Flow<Shape>> {
        let (Some(stage), Shape::Audio { rate, channels, .. }) = (&read.stage, read.shape) else {
            return Ok(Flow::Go(read.shape));
        };
        let runtime = self.engine.runtime()?.clone();
        let codecs = self.engine.codecs();
        let limits = runtime.bulk(|e| e.limits().clone());
        let mon = UnitMonitor(unit);
        let len = std::fs::metadata(&read.path).map_or(0, |m| m.len());
        let need = codecs.stage_stream_work_bytes(stage, read.format, &read.shape, len);
        let _lease = match runtime.budget().acquire(need, Class::Bulk, &mon) {
            Ok(lease) => lease,
            Err(e) if matches!(e.root(), EngineError::Canceled) => {
                return Ok(Flow::Stop(JobEnd::Paused));
            }
            Err(e) => return Err(from_engine("元の長さを数えるメモリを確保できません", e)),
        };
        if read.platform {
            unit.mark(DECODING, 0.0, "元を読んでいます")?;
        }
        let mut sink = FrameCount(None);
        let counted = runtime.bulk(|_| {
            codecs.decode_stream_with_path(
                stage.id,
                &read.path,
                read.format,
                &read.opts,
                &limits,
                &mut sink,
                &mon,
            )
        });
        if read.platform {
            unit.mark(DECODED, 0.0, "元を読みました")?;
        }
        match (counted, sink.0) {
            (Ok(_), Some(frames)) => Ok(Flow::Go(Shape::Audio {
                rate,
                channels,
                frames: Dim::Exact(frames),
            })),
            (Ok(_), None) => Err(CoreError::Invalid(
                "元の長さを数えられません（ストリームが終わりませんでした）".into(),
            )),
            (Err(e), _) if matches!(e.root(), EngineError::Canceled) => {
                Ok(Flow::Stop(JobEnd::Paused))
            }
            (Err(e), _) => Err(from_engine("元の長さを数えられません", e)),
        }
    }
}

/// 入力の形を読むときの、呼び出し側ごとの振る舞い（一括の 1 件と事前チェック）。
trait ShapeHooks {
    /// 止める指示（中止・一時停止・事前チェックの中止）。
    fn monitor(&self) -> &dyn Monitor;
    /// 段の形の読み取りに必要な量を予算から確保する（一括の 1 件は一括の枠で待つ、事前チェックは対話の枠で待たない）。
    fn acquire(&self, bytes: u64) -> std::result::Result<kura_engine::budget::Lease, EngineError>;
    /// OS のデコーダで読む前後のフラグ（一括の 1 件は行の `decoding`。事前チェックは置かない）。
    fn mark(&self, decoding: bool) -> Result<()>;
    fn log(&self, line: &str);
}

/// 一括の 1 件の読み方。
struct JobShape<'a, 'b> {
    unit: &'a BatchUnit<'b>,
    mon: UnitMonitor<'a>,
    runtime: &'a EngineRuntime,
}

impl ShapeHooks for JobShape<'_, '_> {
    fn monitor(&self) -> &dyn Monitor {
        &self.mon
    }

    fn acquire(&self, bytes: u64) -> std::result::Result<kura_engine::budget::Lease, EngineError> {
        self.runtime.budget().acquire(bytes, Class::Bulk, &self.mon)
    }

    fn mark(&self, decoding: bool) -> Result<()> {
        if decoding {
            self.unit.mark(DECODING, 0.0, "元を読んでいます")
        } else {
            self.unit.mark(DECODED, 0.0, "元を読みました")
        }
    }

    fn log(&self, line: &str) {
        self.unit.log(line);
    }
}

/// 入力 0 の形（保存が読むのと同じもの）：アンカーがあればアンカーの見出し（記録の値の形。OS のデコーダを通らない。読めなければ
/// 元から）、なければ元を段の順に読む（保存と同じ段。段ごとに、その段で形の読み取りに必要な量を `hooks` で確保し、OS の段なら読む前後に
/// フラグを置く）。止める指示・中止の確保は `Flow::Stop`。
fn read_input_shape(
    engine: &EngineServices,
    library: &Library,
    item: i64,
    head_doc: &Graph,
    hooks: &dyn ShapeHooks,
) -> Result<Flow<InputRead>> {
    let db = library.db();
    let original = db
        .read(|c| versions::original(c, item))?
        .ok_or_else(|| CoreError::NotFound(format!("アイテム {item}")))?;
    let format = format_id(&original.ext).ok_or_else(|| {
        CoreError::Unsupported(format!("元の形式（{}）を読めません", original.ext))
    })?;
    let opts = head_doc
        .inputs
        .first()
        .map(|slot| slot.decode.clone())
        .unwrap_or_default();
    let runtime = engine.runtime()?.clone();
    let limits = runtime.bulk(|e| e.limits().clone());
    let path = library.layout().content_path(&original.hash, &original.ext);
    let options_digest = anchors::options_digest(&opts)?;
    if let Some(a) = db.read(|c| anchors::find(c, &original.hash, &options_digest))? {
        let anchor_path = library.layout().content_path(&a.hash, &a.ext);
        match File::open(&anchor_path)
            .map_err(EngineError::from)
            .and_then(|f| anchor::shape(&mut BufReader::new(f), &limits))
        {
            Ok(shape) => {
                return Ok(Flow::Go(InputRead {
                    shape,
                    anchor: Some(anchor_path),
                    stage: None,
                    path,
                    format,
                    opts,
                    platform: false,
                }));
            }
            // 保存も、アンカーが使えなければ元を読み直す
            Err(e) => hooks.log(&format!(
                "アイテム {item} のアンカーの見出しを読めないので、元から読みます：{e}"
            )),
        }
    }
    staged_shape(engine, path, format, opts, hooks)
}

/// ファイル `path`（形式 `format`・読み方 `opts`）の形を段の順に読む（保存と同じ段。段ごとに、その段で形の読み取りに必要な量を `hooks` で確保し、
/// OS の段なら読む前後にフラグを置く）。止める指示・中止の確保は `Flow::Stop`。
fn staged_shape(
    engine: &EngineServices,
    path: std::path::PathBuf,
    format: &'static str,
    opts: DecodeOptions,
    hooks: &dyn ShapeHooks,
) -> Result<Flow<InputRead>> {
    let runtime = engine.runtime()?.clone();
    let limits = runtime.bulk(|e| e.limits().clone());
    let codecs = engine.codecs();
    let mon = hooks.monitor();
    let is_platform = |id: &str| {
        codecs
            .decoders_for(format)
            .iter()
            .any(|d| d.id() == id && d.tier() == Tier::Platform)
    };
    let mut lease = None;
    let mut stopped: Option<Result<()>> = None;
    let mut marked = false;
    let read = codecs.shape_path_staged(&path, format, &opts, &limits, mon, None, &mut |stage| {
        lease = None;
        match hooks.acquire(stage.shape_bytes) {
            Ok(l) => lease = Some(l),
            Err(e) => {
                stopped = Some(if matches!(e.root(), EngineError::Canceled) {
                    Ok(())
                } else {
                    Err(from_engine("元の大きさを読むメモリを確保できません", e))
                });
                return Err(EngineError::Canceled);
            }
        }
        if !marked && is_platform(stage.id) {
            if let Err(e) = hooks.mark(true) {
                stopped = Some(Err(e));
                return Err(EngineError::Canceled);
            }
            marked = true;
        }
        Ok(())
    });
    drop(lease);
    if marked {
        hooks.mark(false)?;
    }
    match stopped {
        Some(Ok(())) => return Ok(Flow::Stop(JobEnd::Paused)),
        Some(Err(e)) => return Err(e),
        None => {}
    }
    match read {
        Ok((shape, stage)) => {
            let platform = is_platform(stage.id);
            Ok(Flow::Go(InputRead {
                shape,
                anchor: None,
                stage: Some(stage),
                path,
                format,
                opts,
                platform,
            }))
        }
        Err(e) if matches!(e.root(), EngineError::Canceled) => Ok(Flow::Stop(JobEnd::Paused)),
        Err(e) => Err(from_engine("元の大きさを読めません", e)),
    }
}

/// 結び付けのために読んだ入力 0 の形と、読み方（長さを数え直すときに使う）。
struct InputRead {
    shape: Shape,
    /// アンカーの見出しから読んだなら、そのファイル（見積もりの読み取り側と長さ）。
    anchor: Option<std::path::PathBuf>,
    /// 元を読んだ段（アンカーの見出しから読んだなら None：長さは決まっている）。
    stage: Option<kura_engine::codec::PickedStage>,
    /// 元のファイル。
    path: std::path::PathBuf,
    format: &'static str,
    opts: DecodeOptions,
    /// 読んだ段が OS のデコーダか。
    platform: bool,
}

/// ストリームの長さだけを受ける（サンプルは捨てる）。
struct FrameCount(Option<u64>);

impl DecodeSink for FrameCount {
    fn begin(&mut self, _info: &DecodeInfo) -> std::result::Result<(), EngineError> {
        self.0 = None;
        Ok(())
    }

    fn feed(
        &mut self,
        _start: u64,
        _planes: &[&[f32]],
        _mon: &dyn Monitor,
    ) -> std::result::Result<(), EngineError> {
        Ok(())
    }

    fn end(&mut self, end: &StreamEnd) -> std::result::Result<(), EngineError> {
        self.0 = Some(end.frames);
        Ok(())
    }
}

/// 結び付けのエラーの分け方：レシピの側（規則のバージョン・大きすぎる・ノードの ID を使い切る）は CoreError の code で失敗、N → 1 は
/// Invalid、ほか（値がない・前の編集操作が座標を変える・長さが決まらない・音声でない・範囲の外・前の部分をこのアイテムで推論できない）
/// はこのアイテムに適用できない編集操作として skipped（NotApplicable）。
fn bind_skip(e: BindError) -> Skip {
    match e {
        BindError::Recipe(err) => Skip::failed(&from_engine("レシピを適用できません", err)),
        BindError::Kind => Skip::failed(&CoreError::Invalid(e.to_string())),
        other => Skip::skipped("NotApplicable", other.to_string()),
    }
}

/// ヘッドの文書（バージョン `version`。バージョン 0 と、バージョン 0 に戻したバージョンは空の文書）。DB から読んだバイト列を一括のプールで読み込む（エディタの
/// プレビューのプールを使わない。M14 段 4 の検証後の修正）。
pub(crate) fn head_doc(db: &Db, runtime: &EngineRuntime, item: i64, version: i64) -> Result<Graph> {
    let bytes = db.read(|c| match versions::get(c, item, version)? {
        Some(versions::Version {
            doc_id: Some(id), ..
        }) => store::load_doc_bytes(c, id).map(Some),
        Some(_) => Ok(None),
        None if version == 0 => Ok(None),
        None => Err(CoreError::NotFound(format!(
            "アイテム {item} のバージョン {version}"
        ))),
    })?;
    match bytes {
        Some(bytes) => runtime
            .bulk(|e| e.load(&bytes))
            .map_err(|e| from_engine("文書を読めません", e)),
        None => Ok(Graph::new_single()),
    }
}

/// 止めた 1 件が一時停止で残しうる作業用の PCM のキー（求められなければ空。残したものは期限・上限・閉じるときに消える）。
fn kept_keys(db: &Db, item: i64, head_doc: &Graph) -> Vec<WorkKey> {
    let opts = head_doc
        .inputs
        .first()
        .map(|slot| slot.decode.clone())
        .unwrap_or_default();
    db.read(|c| work_keys(c, item, opts)).unwrap_or_else(|err| {
        tracing::warn!(%err, item, "止めた 1 件の作業用の PCM のキーを求められません");
        Vec::new()
    })
}

/// スキップする規則（ジョブの段 1・事前チェック・元に戻す一括で同じ）：ないアイテム（Gone）・ゴミ箱にある（Trashed）・画像と音声で
/// ない（Kind）・エディタで開いている（Open）・前の保存が終わっていない（SavePending）・保存していない下書きがある（Draft。
/// `drafts` が真のとき）。適用できるならヘッドを返す。
fn skip_rules(
    engine: &EngineServices,
    db: &Db,
    item: i64,
    drafts: bool,
) -> std::result::Result<versions::Head, Skip> {
    skip_rules_with(engine, db, item, drafts, true)
}

/// [`skip_rules`]。`open` が偽ならエディタで開いているアイテムもスキップしない（N → 1 は元を読むだけ。今の内容で作る）。
fn skip_rules_with(
    engine: &EngineServices,
    db: &Db,
    item: i64,
    drafts: bool,
    open: bool,
) -> std::result::Result<versions::Head, Skip> {
    let failed = |e: CoreError| Skip::failed(&e);
    let head = db
        .read(|c| versions::head(c, item))
        .map_err(failed)?
        .ok_or_else(|| Skip::skipped("Gone", "アイテムがありません".into()))?;
    if head.trashed {
        return Err(Skip::skipped(
            "Trashed",
            "ゴミ箱にあるのでスキップしました".into(),
        ));
    }
    if !matches!(head.kind, MediaKind::Image | MediaKind::Audio) {
        return Err(Skip::skipped(
            "Kind",
            format!(
                "{} には適用できません（画像と音声だけ）",
                head.kind.as_str()
            ),
        ));
    }
    if open && engine.current_editor().is_some_and(|e| e.item_id() == item) {
        return Err(Skip::skipped(
            "Open",
            "エディタで開いているのでスキップしました".into(),
        ));
    }
    if db
        .read(|c| pending_edit_job(c, item))
        .map_err(failed)?
        .is_some()
    {
        return Err(Skip::skipped(
            "SavePending",
            "前の保存が終わっていないのでスキップしました".into(),
        ));
    }
    if drafts && db.read(|c| drafts::get(c, item)).map_err(failed)?.is_some() {
        return Err(Skip::skipped(
            "Draft",
            "保存していない下書きがあるのでスキップしました".into(),
        ));
    }
    Ok(head)
}

/// スキップする・失敗の理由。
struct Skip {
    state: &'static str,
    code: String,
    message: String,
}

impl Skip {
    fn skipped(code: &str, message: String) -> Self {
        Self {
            state: "skipped",
            code: code.to_string(),
            message,
        }
    }

    fn failed(e: &CoreError) -> Self {
        Self {
            state: "failed",
            code: e.code().to_string(),
            message: e.to_string(),
        }
    }
}

/// 素材の設定から結び付けの値（格子は `count` を除く。ピボット・試聴のループ・コマの時間）。
pub(crate) fn facts_of(conn: &Connection, item: i64) -> Result<Facts> {
    let settings = crate::asset::get(conn, item)?.settings;
    Ok(Facts {
        grid: settings.grid.map(|g| GridParam {
            cell_w: g.cell_w,
            cell_h: g.cell_h,
            offset_x: g.offset_x,
            offset_y: g.offset_y,
            gap_x: g.gap_x,
            gap_y: g.gap_y,
        }),
        pivot: settings.pivot.map(|p| PivotFact { x: p.x, y: p.y }),
        loop_range: settings
            .loop_range
            .map(|(start, end)| FrameRange { start, end }),
        frame_ms: settings.frame_ms,
    })
}

/// 別名の (表示名, 語幹)：名前の型の [`NAME_PLACEHOLDER`] にアイテムの表示名を入れる（語幹は同じ名前の「/」を「_」に。空なら
/// 「コピー」）。エディタの別名で保存と同じく、表示名とファイル名の語幹を同じにする。
pub fn save_as_names(template: &str, title: &str) -> (String, String) {
    let name = nfc(template.replace(NAME_PLACEHOLDER, title).trim());
    let name = if name.is_empty() {
        "コピー".to_string()
    } else {
        name
    };
    let stem = name.replace(['/', '\0'], "_");
    (name, stem)
}

/// 1 件のバッチ行（`(job_id, row_ord)`）が実体化した ML ブロブの二重ピン（インメモリ `BlobPin` ＋ DB `edit_job_blobs`）。
/// `disarm()` されないままスコープを抜けた場合（skip / failed / retry / stop / panic）は自動で該当行スコープのピンだけを解放する。
struct RowPinGuard<'a> {
    library: &'a Library,
    job: JobId,
    ord: i64,
    pins: Vec<BlobPin>,
    armed: bool,
}

impl<'a> RowPinGuard<'a> {
    fn new(library: &'a Library, job: JobId, ord: i64) -> Self {
        Self {
            library,
            job,
            ord,
            pins: Vec::new(),
            armed: false,
        }
    }

    fn pin_hit(&mut self, hit: MlAssetHit) -> Result<()> {
        let job = self.job;
        let ord = self.ord;
        let blob_id = hit.record.blob_id;
        // ロック順: ingest なし・BlobPin 保持中 → Db::write()
        self.library.db().write(move |tx| {
            tx.prepare_cached(
                "INSERT OR IGNORE INTO edit_job_blobs (job_id, row_ord, blob_id) VALUES (?1, ?2, ?3)",
            )?
            .execute(params![job, ord, blob_id])?;
            Ok(())
        })?;
        self.pins.push(hit.pin);
        self.armed = true;
        Ok(())
    }

    fn disarm(mut self) -> Vec<BlobPin> {
        self.armed = false;
        std::mem::take(&mut self.pins)
    }
}

impl Drop for RowPinGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            let pins = std::mem::take(&mut self.pins);
            release_batch_row_blobs(self.library, self.job, self.ord, pins);
        }
    }
}

/// `commit_group` 内の未処理行に対する RAII ピン解放ガード（`File::open`・`barrier`・`finish_row` 等の
/// 早期 `?` 離脱時も残り全行の `edit_job_blobs` 行スコープピンを漏れなく解放する）。
struct GroupPins<'a> {
    library: &'a Library,
    job: JobId,
    rows: VecDeque<(Task, Box<Written>, Vec<BlobPin>)>,
    armed: bool,
}

impl Drop for GroupPins<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        while let Some((task, written, pins)) = self.rows.pop_front() {
            drop(written);
            release_batch_row_blobs(self.library, self.job, task.ord, pins);
        }
    }
}

/// 一括加工ジョブの行スコープ `edit_job_blobs`（`row_ord >= 0`）をジョブ境界（開始・完了・中止）で清掃する。
/// `edit_ml_assets` キャッシュは削除せず残す（一時停止・再試行時の再推論回避。不要分は GC が回収する）。
fn cleanup_job_blobs(db: &Db, job: JobId) {
    if let Err(err) = db.write(move |tx| {
        tx.prepare_cached("DELETE FROM edit_job_blobs WHERE job_id = ?1 AND row_ord >= 0")?
            .execute([job])?;
        Ok(())
    }) {
        tracing::warn!(%err, job, "edit_job_blobs のジョブ清掃に失敗しました");
    }
}

/// 一括加工ジョブの特定行 `(job_id, row_ord)` の固定素材ピンを解放する（他行 `row_ord != ord` や
/// 単発保存ジョブの `-1` ピンには触れず、`edit_ml_assets` キャッシュ行も一時停止・再試行のため残す）。
pub(super) fn release_batch_row_blobs(library: &Library, job: JobId, ord: i64, pins: Vec<BlobPin>) {
    let db = library.db();
    drop(pins);
    if let Err(err) = db.write(move |tx| {
        tx.prepare_cached("DELETE FROM edit_job_blobs WHERE job_id = ?1 AND row_ord = ?2")?
            .execute(params![job, ord])?;
        Ok(())
    }) {
        tracing::warn!(%err, job, ord, "edit_job_blobs の行ピン解放に失敗しました");
    }
}

/// まとまりのコミットのあとに、後のジョブを投入する（内容が変わったのでサムネイル、画像・音声は解析、音声はプロキシ）。投入できなくても
/// 一括は続ける（開き直すときにも投入する）。
fn queue_follow_ups(ctx: &JobContext, kinds: &[MediaKind]) {
    let mut follow = vec![JobKind::Thumbnail];
    if kinds
        .iter()
        .any(|k| matches!(k, MediaKind::Image | MediaKind::Audio))
    {
        follow.push(JobKind::Analyze);
    }
    if kinds.iter().any(|k| k.needs_proxy()) {
        follow.push(JobKind::Proxy);
    }
    for kind in follow {
        if let Err(err) = ctx.ensure_queued(kind, "{}") {
            tracing::warn!(%err, kind = kind.as_str(), "一括のあとのジョブを投入できませんでした");
        }
    }
}
