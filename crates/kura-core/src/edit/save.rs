//! 保存のジョブ（`JobKind::Edit`。M12 の段 2。docs/editing.md §14、docs/data-model.md §4「保存とバージョン（M12）」）。
//!
//! 上書き（アイテム ID を保ったまま内容を差し替えてバージョンを足す）・別名で保存（新しいアイテムを作り、元のアイテムの元を
//! 引き継いでバージョン 1 に文書を置く）・バージョンに戻す（元に戻す・途中のバージョン k に戻す。バージョン k の内容で新しいバージョンを足す。[`revert`]）。
//!
//! 手順（docs/editing.md §14 の表）：
//! 0. 確認：このジョブがヘッドにしたバージョンがあれば、前回コミットしたので Done（再開）。前回 OS のデコーダで元を読んでいる途中で
//!    落ちていれば（途中経過の `decoding` が真）、同じファイルで落ち続けないよう失敗にする。文書を読み、土台を確認する。
//! 1. 予算：元（バージョン 0。なければ今）の形をヘッダから読み（アンカーがあればアンカーの形）、計画を作って一括の予算を確保する
//!    （アンカーを作りうるなら、読む持ち越し ＋ 入力の値 ＋ アンカーの再読み取りとの大きいほう。`admit_bulk_with`）。OS の
//!    デコーダを通りうるときは、見出しを読む前に `decoding` を真にしてコミットし、2 で読み終えるまで保つ（[`read`]）。
//! 2. 読む：アンカーがあればアンカーから（記録はアンカーの元の読み取りの記録）、なければ元を読む。アンカーが使えなければ、
//!    元を記録の識別子のデコーダで読み直して値を照合する（同じなら警告を残して続け、違えば Mismatch）。読み終えたらフラグを偽に戻す。
//! 3. アンカー：再現を保証しないデコーダで読み、まだアンカーがなければ、`staging/edit-<job>-anchor.<png|wav>.part` に書いて
//!    `sync_all` し、読み直して照合してハッシュを取る（M12 の決定 7。描いたのと同じ読み取りから）。
//! 4. 描く（`Engine::render`）。5. 書く：エンコードしてハッシュ H を取り、`staging/edit-<job>-out.<ext>.part` に書いて
//!    `sync_all`。ここで予算と値を手放す。5 までは一時停止・中止で止まる（staging を消す）。
//! 6. 予告：台帳のゲート（`Library::ingest_exclusive`）を取り、トランザクション 1 で土台と、読んだアンカーの行が残っていることを
//!    再確認し（ゴミ箱を空にして片付けられていれば Conflict）、H の持ち主で Conflict か existing を決め、拡張子を決め
//!    （台帳に行があればその拡張子）、台帳にない出力とアンカーを予告する（`ledger::announce`）。
//! 7. 配置：`files/` へ同じボリュームの中で改名する（同じ内容がもうあれば staging を消す）。
//! 8. コミット：トランザクション 2 で土台を再確認し、バージョン 0（最初の保存）・アンカー・アイテムの置き換え（か新しいアイテム）・
//!    前のヘッド・新しいヘッド・入力の記録を書き、下書きを片付け（`drafts::settle_after_save`）、自分の予告を消し、途中経過に結果を
//!    書く。ここで Conflict になったら（ゲートの間にゴミ箱に入れられた）、ゲートを持ったまま、台帳に載っていない置いたファイルを
//!    消して予告を消してから失敗にする。
//! 9. 後始末：ゲートを放し、staging の残りを消し、サムネイル・解析・プロキシのジョブを投入する（GC の時計を渡されていれば、GC の
//!    候補があるときだけ GC も。M12 の段 3）。
//!
//! 1 件ずつの単位（M14 段 2）：手順はジョブのコンテキストによらない [`Saver`] が、1 件の実行コンテキスト（[`UnitCx`]：ライブラリ・止める指示・進み・
//! ログ・読む前のフラグ・持ち主のジョブ・書きかけのフラグ）で動かす。0 の再開の確認と 9 の後のジョブを投入するのは呼び出し側（保存のジョブは
//! [`EditHandler`]。一括のジョブは段 4）。1〜5 は [`Saver::prepare`]（バージョンに戻すの作り直しは [`Saver::prepare_rebuild`]）で、
//! 1 件ごとに並べてよい。6〜8 は [`Saver::commit`]（バージョンに戻すの使い直しは [`Saver::revert_reuse`]）で、ゲートを持つので順に呼ぶ。
//! 8 の結果は呼び出し側の [`Record`] がトランザクション 2 の中で書く（保存のジョブは途中経過の `committed`）。
//!
//! キューに追加する API（[`start_save`]）は、文書の部品を置くのと同じトランザクションでジョブを投入する（GC の部品の片付けが、投入前の部品を
//! 消さないように）。上書き・別名がバージョンを足さずに終わったら（失敗・中止・同じ内容のアイテムがある）、その文書の部品が孤立しうる
//! ので GC の部品のフラグ（`gc::mark_parts`）を置く。GC の照合（[`verify_version`]）はバージョンに戻すの作り直しと同じ読み・描き・書きを使う。
//!
//! バージョンに戻すときは、バージョン k の内容が台帳にあってファイルがあれば、ゲートを持って 1 つのトランザクションで戻す（描かない）。なければ
//! バージョン k の文書と入力の記録から 1〜5 で作り直し（値のダイジェストを記録と照合する）、6〜9 は上と同じ（[`revert`]）。
//!
//! 強制終了：1〜5 は staging の掃除とジョブの再開で初めから。6 のあとは開くときの予告の照合（`ledger::settle_pending`）が
//! 置いたファイルを消して予告を消し、ジョブは初めから。8 のあとは 0 がこのジョブのバージョンを見つけて Done（バージョンは 1 つだけ）。

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use kura_engine::budget::{Class, value_bytes};
use kura_engine::codec::anchor::{self, AnchorContext};
use kura_engine::codec::formats::{format_by_ext, format_by_id};
use kura_engine::codec::recorded::{self, Recorded, RecordedInput};
use kura_engine::codec::{DecodeStamp, EncodedStamp, Tier};
use kura_engine::digest::canonical;
use kura_engine::doc::{
    DecodeOptions, Expand, FormatChoice, InputId, InputRole as DocRole, OutputId,
};
use kura_engine::doc_parts::split;
use kura_engine::render::InputValue;
use kura_engine::render::estimate::{EstimateSpec, Sink, Source};
use kura_engine::{Digest, Dim, EngineError, Graph, Limits, Monitor, Shape, Value};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::anchors::{self, Anchor, NewAnchor};
use super::gc::{self, GcClock};
use super::versions::{
    self, FileState, Head, InputRole, MediaRecord, NewInput, NewVersion, OriginalFile, VersionKind,
    VersionRecord,
};
use super::work_pcm::WorkKey;
use super::{EngineServices, drafts, from_engine, store};
use crate::db::Db;
use crate::import::place::{Staged, place};
use crate::import::store::{NewItem, Owner, OwnerRole, find_owner, insert_item};
use crate::import::{MediaKind, format_id, hash_file, mime_for};
use crate::jobs::{
    Control, JobContext, JobEnd, JobHandler, JobId, JobKind, JobManager, JobState, save_partial,
};
use crate::library::{Layout, hex, ledger};
use crate::media::MediaInfo;
use crate::text::nfc;
use crate::time::now_ms;
use crate::{CoreError, Result};

/// ジョブの入力の形のバージョン。
const INPUT_V: u32 = 1;

/// 保存の土台：エディタを開いたときの今（`items.hash`）とヘッドのバージョン。保存のときに今・ヘッドのバージョンが違えば Conflict。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Base {
    pub hash: [u8; 32],
    pub version: i64,
}

/// 保存の操作。
#[derive(Debug, Clone, PartialEq)]
pub enum SaveAction {
    /// 上書き（`graph` は元に対する累積の文書）。
    Overwrite { graph: Graph },
    /// 別名で保存（新しいアイテムの表示名 `title` と、元のファイル名の語幹 `stem`。拡張子は出力の形式で決める）。
    SaveAs {
        graph: Graph,
        title: String,
        stem: String,
    },
    /// バージョン `to`（0 が元。ヘッドのバージョンより前）に戻す：バージョン `to` の内容で新しいバージョンを足す（docs/editing.md §14「バージョンに戻す」）。
    Revert { to: i64 },
}

/// 保存の要求（[`start_save`]）。
#[derive(Debug, Clone, PartialEq)]
pub struct SaveRequest {
    pub item_id: i64,
    pub base: Base,
    pub action: SaveAction,
}

/// ジョブの入力（小さく：文書は先に DB に置き、ルートのダイジェストだけを書く）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct JobInput {
    v: u32,
    item_id: i64,
    base: BaseInput,
    action: ActionInput,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BaseInput {
    hash: Digest,
    version: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    tag = "type",
    deny_unknown_fields
)]
enum ActionInput {
    Overwrite {
        doc: Digest,
    },
    SaveAs {
        doc: Digest,
        title: String,
        stem: String,
    },
    Revert {
        to: i64,
    },
}

/// 保存できる文書の形か：主入力（Primary）が 1 つ以上・残りは固定の素材（Fixed）0 個以上（選択なし・重複なし）、
/// 出力が 1 つのファイル（`Expand::One`）。
pub fn check_doc(g: &Graph) -> Result<()> {
    let mut primary = false;
    let mut seen = BTreeSet::new();
    for slot in &g.inputs {
        if !seen.insert(slot.id) {
            return Err(CoreError::Invalid(format!(
                "保存する文書に入力 {:?} が重複しています",
                slot.id
            )));
        }
        match slot.role {
            DocRole::Primary => {
                primary = true;
            }
            DocRole::Fixed { .. } => {}
            DocRole::Selection => {
                return Err(CoreError::Invalid(
                    "保存できる文書は、選択（Selection）入力を持てません".into(),
                ));
            }
        }
    }
    if !primary {
        return Err(CoreError::Invalid(
            "保存できる文書には主入力（Primary）が 1 つ以上必要です".into(),
        ));
    }
    if !matches!(g.outputs.as_slice(), [out] if out.expand == Expand::One) {
        return Err(CoreError::Invalid(
            "保存できる文書は、出力が 1 つのファイルのものだけです".into(),
        ));
    }
    Ok(())
}

/// 保存のジョブを投入する。文書を内容アドレスの部品に分けて先に DB に置き（`store::put_doc`）、ジョブの入力にはルートのダイジェスト
/// だけを書く。アイテムがなければ NotFound。バージョンに戻す（`Revert`）は、戻す先が 0 以上・ヘッドのバージョンより前でなければ Invalid。同じ
/// アイテムの保存のジョブ（上書き・別名・バージョンに戻す）が終わっていなければ（待ち・実行中・一時停止）Busy（土台がずれて Conflict
/// になるため。エディタを閉じて開き直しても効くよう、部品を置くのと同じトランザクションで DB を見る。[`pending_save`]）。
pub fn start_save(db: &Db, jobs: &JobManager, req: &SaveRequest) -> Result<JobId> {
    let item_id = req.item_id;
    let names = match &req.action {
        SaveAction::SaveAs { title, stem, .. } => {
            let (title, stem) = (nfc(title.trim()), nfc(stem.trim()));
            if title.is_empty() || stem.is_empty() || stem.contains(['/', '\0']) {
                return Err(CoreError::Invalid(
                    "別名で保存の名前が正しくありません（空・「/」を含むもの）".into(),
                ));
            }
            Some((title, stem))
        }
        SaveAction::Overwrite { .. } | SaveAction::Revert { .. } => None,
    };
    if let SaveAction::Overwrite { graph } | SaveAction::SaveAs { graph, .. } = &req.action {
        check_doc(graph)?;
    }
    let head = db
        .read(|c| versions::head(c, item_id))?
        .ok_or_else(|| CoreError::NotFound(format!("アイテム {item_id}")))?;
    let (action, parts, fixed_hashes) = match (&req.action, names) {
        (SaveAction::Overwrite { graph }, _) => {
            let parts = split_graph(graph)?;
            let fixed = drafts::fixed_hashes(graph);
            (
                ActionInput::Overwrite { doc: parts.root },
                Some(parts),
                fixed,
            )
        }
        (SaveAction::SaveAs { graph, .. }, Some((title, stem))) => {
            let parts = split_graph(graph)?;
            let fixed = drafts::fixed_hashes(graph);
            (
                ActionInput::SaveAs {
                    doc: parts.root,
                    title,
                    stem,
                },
                Some(parts),
                fixed,
            )
        }
        (SaveAction::Revert { to }, _) => {
            revert::check_target(*to, head.version)?;
            (ActionInput::Revert { to: *to }, None, Vec::new())
        }
        (SaveAction::SaveAs { .. }, None) => {
            return Err(CoreError::Invalid("別名で保存の名前がありません".into()));
        }
    };
    let input = JobInput {
        v: INPUT_V,
        item_id,
        base: BaseInput {
            hash: Digest(req.base.hash),
            version: req.base.version,
        },
        action,
    };
    // 文書の部品と固定素材の参照（edit_job_blobs）を置くのと同じトランザクションで投入する（間に GC やゴミ箱空にしが入っても
    // 消されない）。同じアイテムの保存が終わっていなければ、何も置かずに拒否する
    jobs.enqueue_then(
        JobKind::Edit,
        serde_json::to_string(&input)?,
        move |tx, job_id| {
            if let Some(job) = pending_save_other(tx, item_id, job_id)? {
                return Err(CoreError::Busy(format!(
                    "アイテム {item_id} の前の保存（ジョブ {job}）が終わるまで待ってください"
                )));
            }
            if let Some(parts) = parts {
                store::put_doc(tx, &parts, now_ms())?;
            }
            if !fixed_hashes.is_empty() {
                let mut ins = tx.prepare_cached(
                    "INSERT OR IGNORE INTO edit_job_blobs (job_id, blob_id) VALUES (?1, ?2)",
                )?;
                for hash in &fixed_hashes {
                    let blob_id = ledger::id_of(tx, hash)?.ok_or_else(|| {
                        CoreError::NotFound(format!("固定の素材（{}）", hex(hash)))
                    })?;
                    ins.execute(params![job_id, blob_id])?;
                }
            }
            Ok(())
        },
    )
}

/// アイテム `item_id` を待っている終わっていない（待ち・実行中・一時停止の）保存のジョブか、一括のジョブ（M14 段 4。その
/// アイテムの行がまだ pending）。あればその 1 つ。保存のジョブは状態の索引 `idx_jobs_queue` で引いて入力を読んでアイテムを比べ
/// （読めない入力はスキップする。そのジョブは動くときに失敗する）、一括は `idx_batch_items_item` で引く。エディタを開くとき
/// （`SavePending`）と保存を投入するとき（Busy）に見る（一括で待っているアイテムを、一括の土台がずれるまで開かない）。
pub fn pending_save(conn: &Connection, item_id: i64) -> Result<Option<JobId>> {
    if let Some(job) = pending_edit_job(conn, item_id)? {
        return Ok(Some(job));
    }
    super::batch::pending_batch(conn, item_id)
}

/// `exclude` 自身のジョブを除いて、アイテム `item_id` の終わっていない保存・一括のジョブを探す（`enqueue_then` の中用）。
fn pending_save_other(conn: &Connection, item_id: i64, exclude: JobId) -> Result<Option<JobId>> {
    if let Some(job) = pending_edit_job_excluding(conn, item_id, Some(exclude))? {
        return Ok(Some(job));
    }
    super::batch::pending_batch(conn, item_id)
}

/// アイテム `item_id` の終わっていない保存のジョブ（上書き・別名・バージョンに戻す。一括は数えない：一括の 1 件が自分を数えないように）。
pub(crate) fn pending_edit_job(conn: &Connection, item_id: i64) -> Result<Option<JobId>> {
    pending_edit_job_excluding(conn, item_id, None)
}

fn pending_edit_job_excluding(
    conn: &Connection,
    item_id: i64,
    exclude: Option<JobId>,
) -> Result<Option<JobId>> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, input_json FROM jobs WHERE state IN ('queued', 'running', 'paused') AND kind = 'edit'",
    )?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
    for row in rows {
        let (id, input) = row?;
        if exclude == Some(id) {
            continue;
        }
        if serde_json::from_str::<JobInput>(&input).is_ok_and(|i| i.item_id == item_id) {
            return Ok(Some(id));
        }
    }
    Ok(None)
}

/// 終わっていない保存のジョブの向き（[`PendingSave`]）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PendingSaveMode {
    Overwrite,
    /// 別名で保存（新しいアイテムの表示名 `title`）。
    SaveAs {
        title: String,
    },
    Revert,
}

/// 終わっていない（待ち・実行中・一時停止の）保存のジョブ 1 件（画面が進捗・一時停止・再開・中止を出す。ADR-189）。
#[derive(Debug, Clone, PartialEq)]
pub struct PendingSave {
    pub job: JobId,
    pub item_id: i64,
    /// 保存しているアイテムの表示名（別名で保存では元にしたアイテム。行がなければ None）。
    pub item_title: Option<String>,
    pub mode: PendingSaveMode,
    pub state: JobState,
    pub progress: Option<f64>,
    pub message: Option<String>,
}

/// 終わっていない保存のジョブを古い順に（アプリを開き直した・ライブラリを替えたあとも、一時停止した保存を画面から再開・中止
/// できるように）。読めない入力はスキップする（そのジョブは動くときに失敗する）。
pub fn pending_saves(conn: &Connection) -> Result<Vec<PendingSave>> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, state, progress, message, input_json FROM jobs
          WHERE state IN ('queued', 'running', 'paused') AND kind = 'edit' ORDER BY id",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, JobId>(0)?,
            r.get::<_, JobState>(1)?,
            r.get::<_, Option<f64>>(2)?,
            r.get::<_, Option<String>>(3)?,
            r.get::<_, String>(4)?,
        ))
    })?;
    let mut title = conn.prepare_cached("SELECT title FROM items WHERE id = ?1")?;
    let mut out = Vec::new();
    for row in rows {
        let (job, state, progress, message, input) = row?;
        let Ok(input) = serde_json::from_str::<JobInput>(&input) else {
            continue;
        };
        let mode = match input.action {
            ActionInput::Overwrite { .. } => PendingSaveMode::Overwrite,
            ActionInput::SaveAs { title, .. } => PendingSaveMode::SaveAs { title },
            ActionInput::Revert { .. } => PendingSaveMode::Revert,
        };
        out.push(PendingSave {
            job,
            item_id: input.item_id,
            item_title: title.query_row([input.item_id], |r| r.get(0)).optional()?,
            mode,
            state,
            progress,
            message,
        });
    }
    Ok(out)
}

/// 文書を内容アドレスの部品に分ける。
fn split_graph(graph: &Graph) -> Result<kura_engine::doc_parts::DocParts> {
    split(graph).map_err(|e| from_engine("文書を部品に分けられません", e))
}

/// 終わっていない（待ち・実行中・一時停止の）保存のジョブの入力が指す文書のルートと、一括のジョブ（M14）の入力が指すレシピの文書のルート
/// （バージョンの不変条件で、部品があることを確認する）。
/// バージョンに戻すジョブは文書を持たない。読めない入力はスキップする（そのジョブは動くときに失敗する）。
pub fn live_roots(conn: &Connection) -> Result<Vec<Digest>> {
    let mut stmt = conn.prepare_cached(
        "SELECT input_json FROM jobs WHERE state IN ('queued', 'running', 'paused') AND kind IN ('edit', 'batch')",
    )?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    roots_of(rows)
}

/// GC の部品の片付けで残す保存のジョブと一括のジョブ（M14。レシピの文書のコピー）のルート（docs/data-model.md §4「保存とバージョン（M12）」）：
/// 終わっていないジョブと、`since` 以後に
/// 失敗・中止したジョブ（利用者がやり直せるように。前回 OS のデコーダで読んでいる途中で落ちた保存は、失敗にしてやり直しで
/// 読み直す。docs/editing.md §14 の段 0）。どちらも `idx_jobs_queue`（状態）で引く。
pub fn gc_roots(conn: &Connection, since: i64) -> Result<Vec<Digest>> {
    let mut stmt = conn.prepare_cached(
        "SELECT input_json FROM jobs WHERE state IN ('queued', 'running', 'paused') AND kind IN ('edit', 'batch')
         UNION ALL
         SELECT input_json FROM jobs
          WHERE state IN ('failed', 'canceled') AND kind IN ('edit', 'batch') AND finished_at >= ?1",
    )?;
    let rows = stmt.query_map([since], |r| r.get::<_, String>(0))?;
    roots_of(rows)
}

/// ジョブの入力の列から、文書のルートのダイジェスト（重なりなし）。
fn roots_of(rows: impl Iterator<Item = rusqlite::Result<String>>) -> Result<Vec<Digest>> {
    let mut out = Vec::new();
    for row in rows {
        let row = row?;
        match serde_json::from_str::<JobInput>(&row).map(|i| i.action) {
            Ok(ActionInput::Overwrite { doc } | ActionInput::SaveAs { doc, .. }) => out.push(doc),
            Ok(ActionInput::Revert { .. }) => {}
            // 一括のジョブ（M14 段 4）の入力のコピーが指すレシピの文書
            Err(_) => out.extend(super::batch::roots_of_input(&row)),
        }
    }
    out.sort();
    out.dedup();
    Ok(out)
}

// ---- 純粋な関数 ----

/// 保存の向き。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Overwrite,
    SaveAs,
    /// バージョンに戻す（持ち主の決め方は上書きと同じ：アイテムの今を差し替える）。
    Revert,
}

/// 出力の内容 H の持ち主から決めること。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// 保存する（上書きで、持ち主がいないか、ほかのアイテム・自分の元・過去のバージョンと同じ内容。台帳の行を共有する）。
    Proceed,
    /// 上書きの出力が自分の今と同じ：バージョンだけ足してファイルは変えない。
    Unchanged,
    /// 上書きの出力が別のアイテム（ゴミ箱のものを含む）の今と同じ：保存しない。
    Conflict(String),
    /// 別名で保存の出力が、どれかのアイテム（元のアイテム自身を含む）の今・元・過去のバージョンと同じ：新しいアイテムを作らず、
    /// そのアイテムを示す（M12 の決定 3・12）。
    Existing {
        item_id: i64,
        role: OwnerRole,
        trashed: bool,
    },
}

/// H の持ち主 `owner`（`import::store::find_owner`。今 → 元 → 過去のバージョンの順）と、保存するアイテム `me`・向きから決める
/// （バージョンに戻すのは上書きと同じ）。
pub fn decide(owner: Option<&Owner>, me: i64, mode: Mode) -> Decision {
    let Some(o) = owner else {
        return Decision::Proceed;
    };
    match mode {
        Mode::Overwrite | Mode::Revert => match o.role {
            OwnerRole::Current if o.id == me => Decision::Unchanged,
            OwnerRole::Current => Decision::Conflict(format!(
                "保存した結果が、別のアイテム（{}{}）の今と同じ内容になります",
                o.id,
                if o.trashed { "・ゴミ箱" } else { "" }
            )),
            OwnerRole::Original | OwnerRole::Past { .. } => Decision::Proceed,
        },
        Mode::SaveAs => Decision::Existing {
            item_id: o.id,
            role: o.role,
            trashed: o.trashed,
        },
    }
}

/// 出力のファイルの拡張子：台帳に同じ内容の行があればその拡張子（items のトリガが食い違いを拒否するため。`files/` の 1 ファイル
/// に 1 行）、形式が今と同じなら今の拡張子（`apng` を `png` にしない）、ほかは形式の代表の拡張子。未知の形式は None。
pub fn output_ext(format_id: &str, current_ext: &str, ledger_ext: Option<&str>) -> Option<String> {
    if let Some(ext) = ledger_ext {
        return Some(ext.to_string());
    }
    if format_by_ext(current_ext).is_some_and(|f| f.id == format_id) {
        return Some(current_ext.to_string());
    }
    format_by_id(format_id)
        .and_then(|f| f.exts.first())
        .map(|e| (*e).to_string())
}

/// 出力のメディア情報（items の列）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Media {
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub duration_ms: Option<i64>,
}

/// 値の形からメディア情報を決める：画像は幅・高さ、フレームの列はキャンバスの幅・高さ、音声は長さ
/// （round(フレーム × 1000 / 標本化周波数)。あふれないよう u128 で）。
pub fn media_of(shape: &Shape) -> Media {
    let px = |d: Dim| i64::try_from(d.max()).ok();
    match *shape {
        Shape::Image { w, h, .. } | Shape::Frames { w, h, .. } => Media {
            width: px(w),
            height: px(h),
            duration_ms: None,
        },
        Shape::Audio { rate, frames, .. } => {
            let duration_ms = (rate > 0)
                .then(|| {
                    let rate = u128::from(rate);
                    (u128::from(frames.max()) * 1000 + rate / 2) / rate
                })
                .and_then(|ms| i64::try_from(ms).ok());
            Media {
                width: None,
                height: None,
                duration_ms,
            }
        }
        Shape::Font { .. } | Shape::Lut { .. } => Media {
            width: None,
            height: None,
            duration_ms: None,
        },
    }
}

/// 土台が今と違う理由（同じなら None）：ゴミ箱に入れられた・今かヘッドのバージョンが変わった（M12 の決定：編集の途中でゴミ箱に入れられた
/// アイテムの保存は Conflict）。
fn base_conflict(head: &Head, base: &Base) -> Option<String> {
    if head.trashed {
        return Some("編集している間に、アイテムがゴミ箱に入れられました".into());
    }
    if head.hash != base.hash || head.version != base.version {
        return Some(format!(
            "編集を始めたあとに、別の保存でアイテムが変わりました（バージョン {} → {}）",
            base.version, head.version
        ));
    }
    None
}

// ---- ジョブ ----

/// S9 の試験の、強制終了を再現する段（その段の直後に、後始末を通らずに失敗する）。
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(clippy::enum_variant_names)] // 段の「あと」を名前で言う（設計の S9 の 4 段の名前のまま）
pub(crate) enum Fault {
    /// 描いて書いたあと（staging に出力がある）。
    AfterRender,
    /// 予告のあと（台帳の予告がコミットされ、まだ置いていない）。
    AfterAnnounce,
    /// 置いたあと（`files/` に台帳にないファイルがある）。
    AfterPlace,
    /// コミットのあと（バージョンがあり、後始末の前）。
    AfterCommit,
}

/// テストが段の途中で割り込む箇所（中止・ゲートの間にゴミ箱に入れる試験）。
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stage {
    /// 書いて staging に置いたあと、止める指示を見る前。
    Written,
    /// 置いたあと、トランザクション 2 の前（台帳のゲートを持っている）。
    Placed,
    /// 音声をストリーミングで書く回で窓を 1 つライターに渡したあと（`fed` はそれまでに渡したフレームの数（回をまたいで足す）、`frames`
    /// は 1 回の長さ。Ogg Vorbis は `fed < frames` が後ろ向きの回）。保存・バージョンに戻す・GC の照合のどれでも呼ぶ（M13 段 3 の
    /// 検証後の修正）。
    Window { fed: u64, frames: u64 },
    /// ストリーミングで書いたものの R2 の読み直しで、1 区切りを読んだあと。
    Rehash,
    /// ストリーミングで書く保存で、計画の確保の直前（`resident` は見積もりの入力のソースの LRU（`Source::Lazy`）、`promote` はアンカーに
    /// 昇格するか）。M13 段 4C の検証後の修正。
    Admit { resident: u64, promote: bool },
}

/// テストの割り込み（段ごとに呼ばれる。止めて待つ・DB を書き換えるなど）。
#[cfg(test)]
pub(crate) type Hook = Arc<dyn Fn(Stage) + Send + Sync>;

/// 保存の手順を 1 件ずつ動かすもの（M14 段 2。ジョブのコンテキストによらない：[`UnitCx`]）。準備（段階 0〜5：[`Saver::prepare`]・
/// [`Saver::prepare_rebuild`]）は 1 件ごとに別のスレッドで並べてよい。コミット（段階 6〜8：[`Saver::commit`]・
/// [`Saver::revert_reuse`]）は台帳のゲートを持つので、呼び出し側が 1 件ずつ順に呼ぶ。エンジンの部品（実行コンテキスト・コーデックセット）は、
/// このライブラリのもの。
pub(crate) struct Saver {
    engine: Arc<EngineServices>,
    #[cfg(test)]
    pub(crate) fault: Option<Fault>,
    #[cfg(test)]
    pub(crate) hook: Option<Hook>,
}

impl Saver {
    /// このライブラリのエンジンの部品で保存する。
    pub(crate) fn new(engine: Arc<EngineServices>) -> Self {
        Self {
            engine,
            #[cfg(test)]
            fault: None,
            #[cfg(test)]
            hook: None,
        }
    }

    /// 段 `fault` の直後で、後始末を通らずに失敗させる（テストの強制終了）。
    #[cfg(test)]
    pub(crate) fn with_fault(mut self, fault: Fault) -> Self {
        self.fault = Some(fault);
        self
    }

    #[cfg(test)]
    fn crash_at(&self, at: Fault) -> bool {
        self.fault == Some(at)
    }

    /// テストの割り込み。
    #[cfg(test)]
    fn at(&self, stage: Stage) {
        if let Some(hook) = &self.hook {
            hook(stage);
        }
    }

    /// ライブラリ書き出し用：指定アイテムと文書 `graph` の全入力（複数 `Primary`・`Fixed`・既存アンカー）を
    /// 1 パス一括口（`read_multi_inputs`）で読み込む。
    ///
    /// 入力デコード専用（0 ノード）の見積もりと PSD 書き出し本体の見積もりの最大値から単一の作業リースを
    /// 0 バイト保持状態で 1 回 `acquire` するため、二重計上を防ぎつつ並行 Bulk ジョブともデッドロックなく
    /// 協調待機できる（M22 段 4・監査 C1/M2）。
    pub(crate) fn load_graph_inputs_for_export(
        &self,
        ctx: &dyn UnitCx,
        item_id: i64,
        graph: &Graph,
        output: OutputId,
        interactive: bool,
    ) -> Result<Flow<LoadedExportInputs>> {
        let library = ctx.library();
        let db = library.db();
        let layout = library.layout();
        let original = db
            .read(|c| versions::original(c, item_id))?
            .ok_or_else(|| CoreError::NotFound(format!("アイテム {item_id}")))?;
        let source_format = format_id(&original.ext)
            .ok_or_else(|| CoreError::Unsupported(format!("形式 {} は読めません", original.ext)))?;
        let original_path = layout.content_path(&original.hash, &original.ext);

        let runtime = self.engine.runtime()?.clone();
        let codecs = self.engine.codecs();
        let limits = runtime.bulk(|e| e.limits().clone());
        let mon = UnitMonitor(ctx);
        let class = if interactive {
            Class::Interactive
        } else {
            Class::Bulk
        };

        let mut sorted_slots = graph.inputs.clone();
        sorted_slots.sort_by_key(|s| s.id);
        let mut specs: Vec<read::MultiInputSpec> = Vec::with_capacity(sorted_slots.len());
        let mut source_hashes: Vec<(InputId, Digest)> = Vec::with_capacity(sorted_slots.len());
        let mut anchor_cache: BTreeMap<([u8; 32], [u8; 32]), Option<Anchor>> = BTreeMap::new();

        for slot in &sorted_slots {
            match slot.role {
                DocRole::Primary => {
                    let opt_digest = anchors::options_digest(&slot.decode)?;
                    let slot_anchor =
                        if let Some(cached) = anchor_cache.get(&(original.hash, opt_digest)) {
                            cached.clone()
                        } else {
                            let a = db.read(|c| anchors::find(c, &original.hash, &opt_digest))?;
                            anchor_cache.insert((original.hash, opt_digest), a.clone());
                            a
                        };
                    let rec = slot_anchor.as_ref().map(|a| RecordedInput {
                        source: Digest(original.hash),
                        format: source_format.to_string(),
                        options: slot.decode.clone(),
                        decoded: a.decoded.clone(),
                        anchor: Some(Digest(a.hash)),
                    });
                    source_hashes.push((slot.id, Digest(original.hash)));
                    specs.push(read::MultiInputSpec {
                        id: slot.id,
                        original: original_path.clone(),
                        format: source_format.to_string(),
                        opts: slot.decode.clone(),
                        recorded: rec,
                        anchor: slot_anchor,
                    });
                }
                DocRole::Fixed { hash } => {
                    let (_, ext, _) =
                        db.read(|c| ledger::blob_of(c, &hash.0))?.ok_or_else(|| {
                            CoreError::NotFound(format!("固定の素材（{}）", hex(&hash.0)))
                        })?;
                    let fmt = crate::edit::fixed_format_id(&ext).ok_or_else(|| {
                        CoreError::Unsupported(format!("固定の素材の形式（{ext}）を読めません"))
                    })?;
                    let opt_digest = anchors::options_digest(&slot.decode)?;
                    let fixed_anchor = if let Some(cached) = anchor_cache.get(&(hash.0, opt_digest))
                    {
                        cached.clone()
                    } else {
                        let a = db.read(|c| anchors::find(c, &hash.0, &opt_digest))?;
                        anchor_cache.insert((hash.0, opt_digest), a.clone());
                        a
                    };
                    let rec = fixed_anchor.as_ref().map(|a| RecordedInput {
                        source: hash,
                        format: fmt.to_string(),
                        options: slot.decode.clone(),
                        decoded: a.decoded.clone(),
                        anchor: Some(Digest(a.hash)),
                    });
                    source_hashes.push((slot.id, hash));
                    specs.push(read::MultiInputSpec {
                        id: slot.id,
                        original: layout.content_path(&hash.0, &ext),
                        format: fmt.to_string(),
                        opts: slot.decode.clone(),
                        recorded: rec,
                        anchor: fixed_anchor,
                    });
                }
                DocRole::Selection => {
                    return Err(CoreError::Invalid(
                        "書き出す文書は選択（Selection）入力を持てません".into(),
                    ));
                }
            }
        }

        let mut warnings: Vec<String> = Vec::new();
        let read = read::read_multi_inputs(
            ctx,
            &runtime,
            &codecs,
            layout,
            &limits,
            &mon,
            &specs,
            "PSD 書き出しの入力を読めません",
            true,
            &mut warnings,
            |planned, shapes| {
                // 1. 入力デコード専用見積もり（0 ノード計画：全レイヤー合成ピークを二重計上しない。監査 M2）
                let mut spec = EstimateSpec::new(0);
                let mut total_input_bytes = 0u64;
                let mut file_groups: BTreeMap<PathBuf, u64> = BTreeMap::new();
                for (id, ms, how) in planned {
                    let path = how.path(&ms.original);
                    let next_g = file_groups.len() as u64;
                    let group = *file_groups.entry(path.to_path_buf()).or_insert(next_g);
                    spec = spec
                        .input(*id, how.source(&codecs))
                        .input_len(*id, file_len(path))
                        .input_file_group(*id, group);
                    if let Some(sh) = shapes.get(id) {
                        total_input_bytes = total_input_bytes.saturating_add(value_bytes(sh));
                    }
                }
                let decode_peak = if let Some(first) = sorted_slots.first() {
                    let decode_graph = Graph {
                        schema: kura_engine::doc::SCHEMA,
                        rules: kura_engine::doc::RULES,
                        inputs: sorted_slots.clone(),
                        nodes: Vec::new(),
                        outputs: vec![kura_engine::doc::OutputSpec {
                            id: OutputId(0),
                            from: kura_engine::doc::PortRef::Input { id: first.id },
                            format: FormatChoice::Keep,
                            quantize: None,
                            expand: kura_engine::doc::Expand::One,
                        }],
                        next_id: 1,
                        working_color_space: None,
                    };
                    let decode_plan =
                        runtime
                            .bulk(|e| e.compile(&decode_graph, shapes))
                            .map_err(|issues| {
                                CoreError::Unfit(format!("入力の形が合いません：{issues}"))
                            })?;
                    runtime
                        .bulk(|e| e.estimate(&decode_plan, &spec, None))
                        .map_err(|e| from_engine("PSD 書き出しの入力メモリを見積もれません", e))?
                        .peak
                } else {
                    0
                };
                // 2. 書き出し本体見積もりと統合し、0 バイト保持状態から単一リースを 1 回だけ協調確保（監査 C1(a)）
                let export_est = crate::edit::export_psd::estimate_export_reserve(
                    &runtime,
                    graph,
                    output,
                    shapes,
                    total_input_bytes,
                )
                .map_err(|e| from_engine("PSD 書き出しのメモリを見積もれません", e))?;
                let hard_floor = decode_peak.max(export_est.hard_floor);
                let ideal_reserve = decode_peak.max(export_est.ideal_reserve);
                let initial = crate::edit::export_psd::compute_initial_reserve(
                    runtime.budget(),
                    class,
                    hard_floor,
                    ideal_reserve,
                )
                .map_err(|e| from_engine("PSD 書き出しのメモリを確保できません", e))?;
                let lease = match runtime.budget().acquire(initial, class, &mon) {
                    Ok(v) => v,
                    Err(e) if matches!(e.root(), EngineError::Canceled) => {
                        if let Some(end) = stop_end(ctx) {
                            return Ok(Flow::Stop(end));
                        }
                        return Err(from_engine("PSD 書き出しのメモリを確保できません", e));
                    }
                    Err(e) => {
                        return Err(from_engine("PSD 書き出しのメモリを確保できません", e));
                    }
                };
                Ok(Flow::Go((shapes.clone(), total_input_bytes, lease)))
            },
        )?;
        let (decoded_list, (shapes, input_bytes, lease)) = match read {
            Flow::Go(r) => r.or_mismatch()?,
            Flow::Stop(end) => return Ok(Flow::Stop(end)),
        };
        let mut inputs: BTreeMap<InputId, InputValue> = BTreeMap::new();
        for (dec, (id, source)) in decoded_list.into_iter().zip(source_hashes) {
            inputs.insert(
                id,
                InputValue {
                    value: dec.value,
                    source,
                },
            );
        }
        Ok(Flow::Go(LoadedExportInputs {
            inputs,
            shapes,
            input_bytes,
            lease,
        }))
    }
}

/// ライブラリ書き出し用に読み込み終えた文書入力一式と統合単一作業リース（M22 段 4）。
pub(crate) struct LoadedExportInputs {
    pub(crate) inputs: BTreeMap<InputId, InputValue>,
    pub(crate) shapes: BTreeMap<InputId, Shape>,
    /// `lease` のうち読み込んだ入力が常時占めるバイト数。
    pub(crate) input_bytes: u64,
    pub(crate) lease: kura_engine::budget::Lease,
}

/// 保存のジョブの処理（`JobKind::Edit`）：入力を読み、再開を確認し、[`Saver`] で 1 件を準備してコミットし、後のジョブを投入する。
pub struct EditHandler {
    saver: Saver,
    /// GC の時計（あれば、コミットのあとに候補があれば GC を投入する。`LibrarySession` が GC と同じものを渡す）。
    gc: Option<GcClock>,
}

impl EditHandler {
    /// このライブラリのエンジンの部品で保存する。
    pub fn new(engine: Arc<EngineServices>) -> Self {
        Self {
            saver: Saver::new(engine),
            gc: None,
        }
    }

    /// コミットのあとに、GC の候補（`clock` で数える）があれば GC のジョブを投入する。
    pub fn with_gc(mut self, clock: GcClock) -> Self {
        self.gc = Some(clock);
        self
    }

    /// 段 `fault` の直後で、後始末を通らずに失敗させる（テストの強制終了）。
    #[cfg(test)]
    pub(crate) fn with_fault(mut self, fault: Fault) -> Self {
        self.saver.fault = Some(fault);
        self
    }

    /// 段ごとに `hook` を呼ぶ（テストの割り込み）。
    #[cfg(test)]
    pub(crate) fn with_hook(mut self, hook: Hook) -> Self {
        self.saver.hook = Some(hook);
        self
    }
}

#[cfg(test)]
fn crashed(at: Fault) -> CoreError {
    CoreError::Invalid(format!("テスト用の強制終了（{at:?}）"))
}

/// 段の結果：続けるか、止めるか（一時停止・中止）。
pub(crate) enum Flow<T> {
    Go(T),
    Stop(JobEnd),
}

/// 止める指示があれば、その止め方。
fn stop_end(ctx: &dyn UnitCx) -> Option<JobEnd> {
    match ctx.control() {
        Control::Continue => None,
        Control::Pause => Some(JobEnd::Paused),
        Control::Cancel => Some(JobEnd::Canceled { result_json: None }),
    }
}

/// エンジンの結果：中止（止める指示があるとき）は止め方に、ほかのエラーは CoreError に。
fn engine_flow<T>(
    ctx: &dyn UnitCx,
    what: &str,
    r: std::result::Result<T, EngineError>,
) -> Result<Flow<T>> {
    match r {
        Ok(v) => Ok(Flow::Go(v)),
        Err(e) if matches!(e.root(), EngineError::Canceled) => match stop_end(ctx) {
            Some(end) => Ok(Flow::Stop(end)),
            None => Err(from_engine(what, e)),
        },
        Err(e) => Err(from_engine(what, e)),
    }
}

/// [`engine_flow`] の結果を取り出す（止めるなら呼び出し側から `Ok(Flow::Stop(_))` で返す）。
macro_rules! go {
    ($ctx:expr, $what:expr, $r:expr) => {
        match engine_flow($ctx, $what, $r)? {
            Flow::Go(v) => v,
            Flow::Stop(end) => return Ok(Flow::Stop(end)),
        }
    };
}

// 段 1・2 の読みと、バージョンに戻す・GC の照合と、音声をストリーミングで書く経路（`go!` を使うので、マクロの定義のあとに置く）
mod read;
mod retire;
mod revert;
mod stream;
mod unit;

pub(crate) use read::{MultiInputSpec, MultiRead, read_multi_inputs};
pub(crate) use retire::{After, Promote, commit_retired, link_inputs, promote_recorded};
pub use revert::Verdict;
pub(crate) use revert::{Reverted, verify_version};
/// ストリーミングで書くか・ソースの LRU・照合の量（一括の事前チェックが保存と同じ見積もりにする。M14 段 5）。
pub(crate) use stream::{
    Passes as StreamPasses, StreamCx, Want as StreamWant, applies as streams, lru_bytes,
    read_input as read_stream_input, verify_bytes,
};
pub(crate) use unit::{Committed, JobUnit, Record, UnitCx, UnitMonitor};

/// このジョブの staging のファイル（落とすと消す。置いたものは改名で消えている）。
#[derive(Default)]
struct Staging(Vec<PathBuf>);

impl Staging {
    fn add(&mut self, path: PathBuf) {
        self.0.push(path);
    }

    /// 消さずに残す（テストの強制終了。開くときの staging の掃除が消す）。
    #[cfg(test)]
    fn keep(mut self) {
        self.0.clear();
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        for path in &self.0 {
            match std::fs::remove_file(path) {
                Ok(()) => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => {
                    tracing::warn!(%err, path = %path.display(), "保存の書きかけを消せませんでした（次に開くときに消します）");
                }
            }
        }
    }
}

/// 今回作ったアンカー（staging に書いて照合した）。
#[derive(Debug, Clone)]
struct NewAnchorFile {
    part: PathBuf,
    hash: [u8; 32],
    size: u64,
    /// コンテナの拡張子（`png`・`wav`。台帳に同じ内容があればその拡張子で置く）。
    ext: &'static str,
}

/// 今回作ったアンカーと、その元の読み取り（同じ (元, 読み方) の入力が文書にまだあれば、同じ値と記録を使う）。
struct CreatedAnchor {
    file: NewAnchorFile,
    value: Value,
    decoded: DecodeStamp,
}

/// 元の読み方。
#[derive(Debug, Clone)]
enum AnchorUse {
    /// アンカーなし（再現できるデコーダで読んだ・アンカーの行がない）。
    None,
    /// あったアンカーから読んだ。
    Existing(Anchor),
    /// あったアンカーが使えず（壊れている・ファイルがない・別の値）、元を記録の識別子のデコーダで読み直したら記録と同じ値
    /// だった。入力の記録は同じ値のアンカーを指したまま（docs/editing.md §9.4）。
    Fallback(Anchor),
    /// 今回作った。
    New(NewAnchorFile),
}

impl AnchorUse {
    /// 入力の記録が指すアンカーのファイルの内容。
    fn file_hash(&self) -> Option<[u8; 32]> {
        match self {
            Self::None => None,
            Self::Existing(a) | Self::Fallback(a) => Some(a.hash),
            Self::New(a) => Some(a.hash),
        }
    }

    /// 前からあったアンカー（予告のときに、まだ同じ台帳の行を指して残っているかを再確認する）。
    fn existing(&self) -> Option<&Anchor> {
        match self {
            Self::Existing(a) | Self::Fallback(a) => Some(a),
            Self::None | Self::New(_) => None,
        }
    }
}

/// 何を書いたか（段 8 の分かれ目）。
#[derive(Debug, Clone)]
enum Act {
    /// 文書を描いたバージョン（上書き・別名で保存）。`names` は別名で保存の (表示名, 語幹)。`parts` は DB にまだない文書の部品
    /// （一括で末尾に連結した文書。トランザクション 2 で置く。保存のジョブは投入前に置いたので None）。
    Edit {
        doc: Digest,
        names: Option<(String, String)>,
        parts: Option<Box<kura_engine::doc_parts::DocParts>>,
    },
    /// バージョン k に戻すバージョン（バージョン k の文書から作り直した）。
    Revert(Box<revert::Target>),
}

/// 読んだ入力 1 つ分（主入力または固定の素材。M20 段 7）。
#[derive(Debug, Clone)]
struct PreparedInput {
    input: InputId,
    role: InputRole,
    source_hash: [u8; 32],
    /// 固定素材（`role == InputRole::Fixed`）の台帳の行 ID。主入力は None。
    blob_id: Option<i64>,
    source_format: String,
    opts: DecodeOptions,
    /// 元を読んだ記録（アンカーから読んだときはアンカーの元の読み取りの記録）。
    decoded: DecodeStamp,
    anchor: AnchorUse,
}

/// 描いて書き終えたもの（段 5 まで）。
#[derive(Debug, Clone)]
struct Prepared {
    job: i64,
    /// `edit_job_blobs` の行スコープ識別子（単発保存は `-1`、一括加工は `batch_items.ord >= 0`）。
    row_ord: i64,
    /// バージョンに書く持ち主（`UnitCx::version_job`。一括は None）。
    version_job: Option<i64>,
    mode: Mode,
    item_id: i64,
    base: Base,
    act: Act,
    kind: MediaKind,
    /// 拡張子の手がかり：出力の形式がこの拡張子の形式と同じなら、この拡張子のまま（`apng` を `png` にしない。上書き・別名は
    /// 今の拡張子、バージョンに戻すのはバージョン k の拡張子）。
    ext_hint: String,
    original: OriginalFile,
    /// 全入力の記録（入力 0＝主入力、以降に固定の素材。入力番号昇順）。
    inputs: Vec<PreparedInput>,
    out_part: PathBuf,
    out_hash: [u8; 32],
    out_size: u64,
    out_format: String,
    value_digest: Digest,
    media: Media,
    encoded: EncodedStamp,
    warnings: Vec<String>,
    /// バージョンの記録に足す一括の出どころ（`VersionRecord::batch`。保存のジョブは None）。
    batch: Option<serde_json::Value>,
    /// `image.blank` 下地への出力 `ImageMeta` 補完を適用して符号化したか（`VersionRecord::output_meta_resolved`）。
    output_meta_resolved: bool,
}

impl Prepared {
    /// 先頭の主入力（`InputRole::Primary`）の読み取り記録。
    fn primary_decoded(&self) -> Result<&DecodeStamp> {
        self.inputs
            .iter()
            .find(|i| i.role == InputRole::Primary)
            .map(|i| &i.decoded)
            .ok_or_else(|| CoreError::Invalid("主入力（Primary）の記録がありません".into()))
    }

    /// 結果 JSON の `anchor` 欄：いずれかの入力で新設したら `"created"`、既存を使ったら `"used"`、ほかは `None`。
    fn anchor_label(&self) -> Option<&'static str> {
        if self
            .inputs
            .iter()
            .any(|i| matches!(i.anchor, AnchorUse::New(_)))
        {
            Some("created")
        } else if self
            .inputs
            .iter()
            .any(|i| matches!(i.anchor, AnchorUse::Existing(_)))
        {
            Some("used")
        } else {
            None
        }
    }
}

/// 段 0 で決めたもの（ストリーミングで書く経路 `prepare_stream` に渡す）。
struct Decided<'a> {
    /// 予算の枠（[`GraphExtra::interactive`] なら対話）。
    class: Class,
    mode: Mode,
    item_id: i64,
    base: Base,
    doc: Digest,
    names: Option<(String, String)>,
    parts: Option<Box<kura_engine::doc_parts::DocParts>>,
    batch: Option<serde_json::Value>,
    graph: &'a Graph,
    head: Head,
    original: OriginalFile,
    source_format: &'static str,
    opts: DecodeOptions,
    found: Option<Anchor>,
    /// 読み方の設定のダイジェスト（エディタが貸す入力を引くキー）。
    options_digest: [u8; 32],
    out_format: String,
    enc_opts: serde_json::Value,
    /// 出力の拡張子の候補の最初（staging の名前）。
    ext0: &'static str,
    limits: Limits,
    may_make_anchor: bool,
    runtime: Arc<crate::edit::EngineRuntime>,
    codecs: Arc<kura_engine::codec::CodecSet>,
}

/// 保存する形式の問題（[`save_format`]）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FormatProblem {
    /// この環境では書けない（MP3 で ffmpeg がない、など）。`fallback` は代わりの既定（音声は Ogg Vorbis、書けなければ WAV）。
    Unavailable {
        format: String,
        fallback: Option<String>,
    },
}

/// 文書の出力の形式の選び `choice`（`Keep` は元の形式 `source_format`）で、出力の形 `out_shape` を書く形式と設定（M13 段 3。
/// docs/editing.md §14）。ライターがなければ [`FormatProblem::Unavailable`]（代わりは音声なら Ogg Vorbis（書けるとき）、
/// なければ WAV、画像なら PNG）。エディタの保存が投入前に確認する（投入したあとにライターが消えたら、ジョブが `Unsupported`）。
pub fn save_format(
    codecs: &kura_engine::codec::CodecSet,
    choice: &FormatChoice,
    source_format: &str,
    out_shape: &Shape,
) -> std::result::Result<(String, serde_json::Value), FormatProblem> {
    let (format, opts) = match choice {
        FormatChoice::To { format, options } => (
            format.clone(),
            if options.is_null() {
                json!({})
            } else {
                options.clone()
            },
        ),
        FormatChoice::Keep => (source_format.to_string(), json!({})),
    };
    if codecs.encoder(&format, out_shape).is_some() {
        return Ok((format, opts));
    }
    let fallback = match out_shape {
        Shape::Audio { .. } => ["ogg", "wav"]
            .into_iter()
            .find(|f| codecs.encoder(f, out_shape).is_some()),
        _ => ["png"]
            .into_iter()
            .find(|f| codecs.encoder(f, out_shape).is_some()),
    }
    .map(str::to_string);
    Err(FormatProblem::Unavailable { format, fallback })
}

/// 書ける形式 1 つ（[`writable_formats`]）：形式・既定のライター・段・バイト列の再現を保証するか。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WritableFormat {
    pub format: String,
    pub codec: String,
    pub tier: Tier,
    pub reproducible: bool,
}

/// 種類 `kind` のアイテムの形 `shape` の値を書ける形式の一覧（形式の表の順。M13 段 3。段 6 の形式を選ぶシートが使う）：
/// `CodecSet::capabilities` のうち、その種類の形式で、段の順で最初にこの形を書けるライターがあるもの。
pub fn writable_formats(
    codecs: &kura_engine::codec::CodecSet,
    kind: MediaKind,
    shape: &Shape,
) -> Vec<WritableFormat> {
    codecs
        .capabilities()
        .into_iter()
        .filter(|c| MediaKind::from(c.item_kind) == kind)
        .filter_map(|c| {
            let e = codecs.encoder(c.format, shape)?;
            Some(WritableFormat {
                format: c.format.to_string(),
                codec: e.id().to_string(),
                tier: e.tier(),
                reproducible: e.reproducible(),
            })
        })
        .collect()
}

/// 予告のトランザクションで決めたこと。
#[derive(Debug, Clone)]
struct Go {
    ext: String,
    /// H が台帳にあった（ファイルを共有する）。
    reused: bool,
    /// 上書きの出力が今と同じ（バージョンだけ足す）。
    unchanged: bool,
    /// 今回作ったアンカーを置く拡張子（入力ごと）。
    anchor_exts: BTreeMap<InputId, String>,
    /// この 1 件が書いた 'place' 予告の行の ID（トランザクション 2 はこれだけを消す。同じ持ち主の前の 1 件が消せずに残した予告を
    /// 巻き込まない。ADR-192 (5)）。
    announced: Vec<i64>,
    /// トランザクション 2 で `edit_job_blobs`／`edit_draft_blobs` の掃除により解放されうる固定素材の 'delete' 予告の行 ID
    /// （トランザクション 2 コミット後、実ファイルを消してから消す）。
    delete_announced: Vec<i64>,
}

/// 予告のトランザクションの結果。
enum Tx1 {
    Conflict(String),
    Existing {
        item_id: i64,
        role: OwnerRole,
        trashed: bool,
    },
    Go(Go),
}

const DECODING: &str = r#"{"v":1,"decoding":true}"#;
const DECODED: &str = r#"{"v":1,"decoding":false}"#;
const CRASHED: &str = r#"{"v":1,"crashed":true}"#;

fn partial_json(partial: Option<&str>) -> Option<serde_json::Value> {
    partial.and_then(|p| serde_json::from_str(p).ok())
}

impl JobHandler for EditHandler {
    fn run(&self, ctx: &JobContext) -> Result<JobEnd> {
        let result = self.run_job(ctx);
        // バージョンを足さずに終わった上書き・別名（失敗・中止・同じ内容のアイテムがある）：投入前に置いた文書の部品が孤立しうるので、
        // GC の部品のフラグを置く（一時停止・譲るはジョブが続くので置かない）
        let ended = !matches!(result, Ok(JobEnd::Paused | JobEnd::Yield));
        let with_doc = serde_json::from_str::<JobInput>(ctx.input())
            .is_ok_and(|i| !matches!(i.action, ActionInput::Revert { .. }));
        if ended && with_doc {
            let job = ctx.id();
            let db = ctx.library().db();
            let marked = db.read(|c| versions::by_job(c, job)).and_then(|v| match v {
                Some(_) => Ok(()),
                None => db.write(|tx| gc::mark_parts(tx)),
            });
            if let Err(err) = marked {
                tracing::warn!(%err, job, "文書の部品のフラグを置けませんでした");
            }
        }
        result
    }

    /// 待ち・一時停止のまま中止された上書き・別名（`run` を通らないので上のフラグが置かれない）：投入前に置いた文書の部品が孤立
    /// しうるので、中止と同じトランザクションで GC の部品のフラグを置く（バージョンに戻すは文書を持たない）。一時停止で残した作業用の PCM
    /// は、入力からキーを求めて捨てる（GC のジョブ・閉じるのを待たずに消す。M13 段 3 の検証後の修正）。
    fn canceled_while_idle(&self, tx: &Connection, _job: JobId, input_json: &str) -> Result<()> {
        let input = serde_json::from_str::<JobInput>(input_json).ok();
        let with_doc = input
            .as_ref()
            .is_some_and(|i| !matches!(i.action, ActionInput::Revert { .. }));
        if with_doc {
            gc::mark_parts(tx)?;
        }
        if let Some(input) = &input {
            match paused_work_keys(tx, input) {
                Ok(keys) => {
                    for key in &keys {
                        self.saver.engine.work_pcm().discard(key);
                    }
                }
                // キーを求められなくても中止は止めない（残したものは期限・上限・閉じるときに消える）
                Err(err) => {
                    tracing::warn!(%err, "中止した保存の作業用の PCM のキーを求められません")
                }
            }
        }
        Ok(())
    }

    /// 失敗・中止した保存ジョブを再試行する（`JobManager::retry`）前の確認（M20 段 7）：
    /// 同じアイテムの他の保存／一括と重ならないこと・対象アイテムが生存していること・文書（または戻し先のバージョン）と
    /// すべての `InputRole::Fixed` ブロブが台帳にまだあることを確認し、7 日経過の GC で外れた `edit_job_blobs` も
    /// 同じトランザクションで再登録して保護を復活させる。
    fn check_retry(&self, tx: &Connection, job: JobId, input_json: &str) -> Result<()> {
        let input: JobInput = serde_json::from_str(input_json)?;
        if input.v != INPUT_V {
            return Err(CoreError::Invalid(format!(
                "保存のジョブの入力のバージョン {} は未対応です",
                input.v
            )));
        }
        if pending_save_other(tx, input.item_id, job)?.is_some() {
            return Err(CoreError::Busy(
                "このアイテムには、まだ終わっていない保存があります".into(),
            ));
        }
        let head = versions::head(tx, input.item_id)?
            .ok_or_else(|| CoreError::NotFound(format!("アイテム {}", input.item_id)))?;
        if head.trashed {
            return Err(CoreError::Conflict(
                "ゴミ箱のアイテムは保存できません".into(),
            ));
        }
        match &input.action {
            ActionInput::Overwrite { doc } | ActionInput::SaveAs { doc, .. } => {
                let doc_id = store::doc_id_by_digest(tx, doc)?.ok_or_else(|| {
                    CoreError::NotFound(format!("保存する文書 {doc} がもうありません"))
                })?;
                let bytes = store::load_doc_bytes(tx, doc_id)?;
                let graph = kura_engine::doc::load(&bytes)
                    .map_err(|e| from_engine("保存する文書を読めません", e))?;
                let fixed = drafts::fixed_hashes(&graph);
                let mut ins = tx.prepare_cached(
                    "INSERT OR IGNORE INTO edit_job_blobs (job_id, blob_id) VALUES (?1, ?2)",
                )?;
                for hash in &fixed {
                    let blob_id = ledger::id_of(tx, hash)?.ok_or_else(|| {
                        CoreError::NotFound(format!(
                            "固定の素材（{}）が台帳にもうありません",
                            hex(hash)
                        ))
                    })?;
                    ins.execute(params![job, blob_id])?;
                }
            }
            ActionInput::Revert { to } => {
                if versions::get(tx, input.item_id, *to)?.is_none() {
                    return Err(CoreError::NotFound(format!(
                        "アイテム {} のバージョン {to}",
                        input.item_id
                    )));
                }
                revert::check_target(*to, head.version)?;
            }
        }
        Ok(())
    }
}

/// 一時停止した保存が残しうる作業用の PCM のキー（中止の後始末で捨てる。M13 段 3 の検証後の修正）：上書き・別名は元・形式・文書の
/// 入力の読み方で、段の順（decoder None。エディタ・試聴と同じキー）と、アンカーがあればその記録のデコーダのもの（アンカーが
/// 使えずに読み直したとき）。バージョンに戻すはバージョンの入力の記録（形式・読み方・記録のデコーダ）のもの。
fn paused_work_keys(conn: &Connection, input: &JobInput) -> Result<Vec<WorkKey>> {
    // バージョンに戻すのほか（上書き・別名）は下の work_keys_of
    let Some(original) = versions::original(conn, input.item_id)? else {
        return Ok(Vec::new());
    };
    match &input.action {
        ActionInput::Overwrite { doc } | ActionInput::SaveAs { doc, .. } => {
            let Some(format) = format_id(&original.ext) else {
                return Ok(Vec::new());
            };
            let Some(doc_id) = store::doc_id_by_digest(conn, doc)? else {
                return Ok(Vec::new());
            };
            let bytes = store::load_doc_bytes(conn, doc_id)?;
            let graph =
                kura_engine::doc::load(&bytes).map_err(|e| from_engine("文書を読めません", e))?;
            let options = graph
                .inputs
                .first()
                .map(|slot| slot.decode.clone())
                .unwrap_or_default();
            work_keys_of(conn, &original.hash, format, options)
        }
        ActionInput::Revert { to } => revert_work_keys(conn, input.item_id, *to),
    }
}

/// アイテム `item_id` をバージョン `to` に戻す作り直しが、一時停止で残しうる作業用の PCM のキー（バージョン `to` の入力の記録の読み方。保存の
/// ジョブのバージョンに戻すと、一括の［元に戻す…］の後始末。M14 段 5）。バージョンがなければ空。
pub(crate) fn revert_work_keys(conn: &Connection, item_id: i64, to: i64) -> Result<Vec<WorkKey>> {
    let Some(v) = versions::get(conn, item_id, to)? else {
        return Ok(Vec::new());
    };
    Ok(versions::inputs(conn, v.id)?
        .iter()
        .filter_map(|i| serde_json::from_str::<RecordedInput>(&i.recorded).ok())
        .map(|rec| WorkKey {
            source: rec.source.0,
            format: rec.format,
            options: rec.options,
            decoder: Some(rec.decoded.codec),
        })
        .collect())
}

/// アイテム `item_id` の元を読み方 `options` で読む保存が、一時停止で残しうる作業用の PCM のキー（一括の 1 件の後始末。M14 段 4）：
/// 段の順（decoder None）と、アンカーがあればその記録のデコーダのもの。元の形式を知らなければ空。
pub(crate) fn work_keys(
    conn: &Connection,
    item_id: i64,
    options: DecodeOptions,
) -> Result<Vec<WorkKey>> {
    let Some(original) = versions::original(conn, item_id)? else {
        return Ok(Vec::new());
    };
    let Some(format) = format_id(&original.ext) else {
        return Ok(Vec::new());
    };
    work_keys_of(conn, &original.hash, format, options)
}

/// 元 `source`（形式 `format`）を `options` で読む作業用の PCM のキー：段の順と、アンカーがあればその記録のデコーダのもの。
fn work_keys_of(
    conn: &Connection,
    source: &[u8; 32],
    format: &str,
    options: DecodeOptions,
) -> Result<Vec<WorkKey>> {
    let any = WorkKey {
        source: *source,
        format: format.to_string(),
        options,
        decoder: None,
    };
    let found = anchors::find(conn, source, &anchors::options_digest(&any.options)?)?;
    let mut keys = vec![any.clone()];
    if let Some(a) = found {
        keys.push(WorkKey {
            decoder: Some(a.decoded.codec),
            ..any
        });
    }
    Ok(keys)
}

impl EditHandler {
    /// ジョブの本体（[`JobHandler::run`] が、バージョンを足さずに終わったときの部品のフラグを置く）。
    fn run_job(&self, ctx: &JobContext) -> Result<JobEnd> {
        let input: JobInput = serde_json::from_str(ctx.input())?;
        if input.v != INPUT_V {
            return Err(CoreError::Invalid(format!(
                "保存のジョブの入力のバージョン {} は未対応です",
                input.v
            )));
        }
        let db = ctx.library().db();
        let job = ctx.id();
        // 0. 再開：このジョブのバージョンがあれば、前回コミットした
        if let Some(v) = db.read(|c| versions::by_job(c, job))? {
            let result = partial_json(ctx.partial())
                .and_then(|p| p.get("committed").cloned())
                .unwrap_or_else(|| {
                    json!({
                        "outcome": "saved", "itemId": v.item_id, "version": v.version, "versionId": v.id,
                        "hash": hex(&v.output_hash), "ext": v.ext, "resumed": true,
                    })
                });
            ctx.log("前回コミットしたバージョンがあるので、そのまま終えます");
            // コミットのあと後始末の前に落ちていれば、保存のあとのジョブを投入していない
            if let Some(h) = db.read(|c| versions::head(c, v.item_id))? {
                self.queue_follow_ups(ctx, h.kind);
            }
            return Ok(JobEnd::Done {
                result_json: result.to_string(),
                message: Some("保存しました".into()),
            });
        }
        // バージョンを足さない既存一致（Tx1::Existing）の確定直後、done 書き込み前に落ちた場合の冪等復帰
        if let Some(committed) =
            partial_json(ctx.partial()).and_then(|p| p.get("committed").cloned())
            && committed.get("outcome").and_then(|v| v.as_str()) == Some("existing")
        {
            ctx.log("前回すでに既存一致で終えているため、そのまま終えます");
            return Ok(JobEnd::Done {
                result_json: committed.to_string(),
                message: Some("同じ内容のアイテムがあるため、新しく作りませんでした".into()),
            });
        }
        if partial_json(ctx.partial()).is_some_and(|p| p.get("decoding") == Some(&json!(true))) {
            // 前回、OS のデコーダで元を読んでいる途中で落ちた：同じファイルで落ち続けないよう失敗にする（フラグは消すので、
            // 利用者がやり直せば読み直す）
            db.write(move |tx| {
                save_partial(
                    tx,
                    job,
                    CRASHED,
                    0.0,
                    "前回、元を読んでいる途中でアプリが終わりました",
                )
            })?;
            return Err(CoreError::Tool(
                "前回、OS のデコーダで元を読んでいる途中でアプリが終わったので、保存をやめました（もう一度保存すると読み直します）"
                    .into(),
            ));
        }
        let base = Base {
            hash: input.base.hash.0,
            version: input.base.version,
        };
        let unit = JobUnit(ctx);
        // 結果は途中経過の `committed` に、バージョンと同じトランザクションで書く（再開の 0 がバージョンと一緒に読む）
        let record: Record = Arc::new(move |tx, outcome| {
            save_partial(
                tx,
                job,
                &json!({ "v": 1, "committed": outcome }).to_string(),
                1.0,
                "保存しました",
            )
        });
        let (mode, doc, names) = match input.action.clone() {
            ActionInput::Overwrite { doc } => (Mode::Overwrite, doc, None),
            ActionInput::SaveAs { doc, title, stem } => (Mode::SaveAs, doc, Some((title, stem))),
            ActionInput::Revert { to } => {
                let plan = match self
                    .saver
                    .revert_reuse(&unit, input.item_id, base, to, &record)?
                {
                    Reverted::Committed(done) => return Ok(self.done(ctx, done)),
                    Reverted::Rebuild(plan) => plan,
                };
                let written = match self.saver.prepare_rebuild(&unit, *plan)? {
                    Flow::Go(w) => w,
                    Flow::Stop(end) => return Ok(end),
                };
                let done = self.saver.commit(&unit, written, record)?;
                return Ok(self.done(ctx, done));
            }
        };
        let written = match self
            .saver
            .prepare(&unit, mode, input.item_id, base, doc, names)?
        {
            Flow::Go(w) => w,
            Flow::Stop(end) => return Ok(end),
        };
        let done = self.saver.commit(&unit, written, record)?;
        Ok(self.done(ctx, done))
    }

    /// コミットのあと：バージョンを足したら後のジョブを投入し、ジョブの終わりにする。
    fn done(&self, ctx: &JobContext, c: Committed) -> JobEnd {
        if let Some(kind) = c.saved {
            self.queue_follow_ups(ctx, kind);
        }
        JobEnd::Done {
            result_json: c.outcome.to_string(),
            message: Some(c.message),
        }
    }
}

/// [`Saver::prepare_graph`] に渡す、文書のほかのもの。
#[derive(Debug, Clone, Default)]
pub(crate) struct GraphExtra {
    /// 別名で保存の (表示名, 語幹)。上書きは None。
    pub(crate) names: Option<(String, String)>,
    /// バージョンの記録に足す一括の出どころ（`VersionRecord::batch`）。
    pub(crate) batch: Option<serde_json::Value>,
    /// コミットしない描き（M15 段 3 の書き出し）：アンカーを作らない（作ってもバージョンと一緒に置かれず捨てるだけなので）。
    pub(crate) transient: bool,
    /// 予算を対話の枠で待たずに確保する（足りなければ Limit で拒否する。利用者がその場で待つドラッグアウト。M15 段 5）。
    pub(crate) interactive: bool,
}

/// 上書き・別名で保存の準備に渡すもの（文書のルート・DB にまだない部品・別名の名前・バージョンの記録に足す一括の出どころ）。
struct DocArgs {
    mode: Mode,
    item_id: i64,
    base: Base,
    doc: Digest,
    parts: Option<Box<kura_engine::doc_parts::DocParts>>,
    names: Option<(String, String)>,
    batch: Option<serde_json::Value>,
    /// コミットしない描き（アンカーを作らない。[`GraphExtra::transient`]）。
    transient: bool,
    /// 予算の枠（[`GraphExtra::interactive`] なら対話）。
    class: Class,
}

/// 描いて書き終えた 1 件（段 5 まで。[`Saver::commit`] に渡す。落とすと staging を消す）。
pub(crate) struct Written {
    p: Prepared,
    staging: Staging,
}

impl Written {
    /// staging に書いた出力（区切りの同期を取るファイル。一括）。
    pub(crate) fn part(&self) -> &Path {
        &self.p.out_part
    }

    /// 準備した土台（一括の行に書く）。
    pub(crate) fn base(&self) -> Base {
        self.p.base
    }

    /// 書いた出力の内容（M15 段 3 の書き出し）。
    pub(crate) fn out_hash(&self) -> [u8; 32] {
        self.p.out_hash
    }

    /// 書いた出力の大きさ。
    pub(crate) fn out_size(&self) -> u64 {
        self.p.out_size
    }

    /// 書いた出力の拡張子（形式が今と同じなら今の拡張子、ほかは形式の代表の拡張子）。
    pub(crate) fn out_ext(&self) -> String {
        output_ext(&self.p.out_format, &self.p.ext_hint, None)
            .unwrap_or_else(|| self.p.out_format.clone())
    }
}

impl Saver {
    /// 書き終えたあと（段 5 の終わり）：止める指示があれば止める（呼び出し側が staging を落として消す）。テストの強制終了なら
    /// staging を残して失敗する。続けるなら None。
    fn after_written<T>(
        &self,
        ctx: &dyn UnitCx,
        _staging: &mut Staging,
    ) -> Option<Result<Flow<T>>> {
        #[cfg(test)]
        self.at(Stage::Written);
        if let Some(end) = stop_end(ctx) {
            return Some(Ok(Flow::Stop(end)));
        }
        #[cfg(test)]
        if self.crash_at(Fault::AfterRender) {
            std::mem::take(_staging).keep();
            return Some(Err(crashed(Fault::AfterRender)));
        }
        None
    }

    /// 上書き・別名で保存の段階 0〜5：文書（`doc`。投入前に DB に置いたもの）を読み、土台を確認し、元を読み（アンカーを作り）、
    /// 描いて staging に書く。`names` は別名で保存の (表示名, 語幹)。止める指示（一時停止・中止）は `Flow::Stop`。
    pub(crate) fn prepare(
        &self,
        ctx: &dyn UnitCx,
        mode: Mode,
        item_id: i64,
        base: Base,
        doc: Digest,
        names: Option<(String, String)>,
    ) -> Result<Flow<Written>> {
        let db = ctx.library().db();
        let doc_id = db
            .read(|c| store::doc_id_by_digest(c, &doc))?
            .ok_or_else(|| CoreError::NotFound(format!("保存する文書 {doc}")))?;
        let bytes = db.read(|c| store::load_doc_bytes(c, doc_id))?;
        let graph = self
            .engine
            .runtime()?
            .bulk(|e| e.load(&bytes))
            .map_err(|e| from_engine("文書を読めません", e))?;
        drop(bytes);
        self.prepare_doc(
            ctx,
            DocArgs {
                mode,
                item_id,
                base,
                doc,
                parts: None,
                names,
                batch: None,
                transient: false,
                class: Class::Bulk,
            },
            &graph,
        )
    }

    /// 上書き・別名で保存の段階 0〜5 を、DB にまだない文書 `graph` で（一括で末尾に連結した文書。M14 段 4）。文書の部品は
    /// トランザクション 2 でバージョンと一緒に置く（止めた・拒否した 1 件の部品が DB に残らない）。
    pub(crate) fn prepare_graph(
        &self,
        ctx: &dyn UnitCx,
        mode: Mode,
        item_id: i64,
        base: Base,
        graph: &Graph,
        extra: GraphExtra,
    ) -> Result<Flow<Written>> {
        let GraphExtra {
            names,
            batch,
            transient,
            interactive,
        } = extra;
        let parts = split_graph(graph)?;
        let doc = parts.root;
        self.prepare_doc(
            ctx,
            DocArgs {
                mode,
                item_id,
                base,
                doc,
                parts: Some(Box::new(parts)),
                names,
                batch,
                transient,
                class: if interactive {
                    Class::Interactive
                } else {
                    Class::Bulk
                },
            },
            graph,
        )
    }

    /// 段階 0〜5 の本体。
    fn prepare_doc(&self, ctx: &dyn UnitCx, a: DocArgs, graph: &Graph) -> Result<Flow<Written>> {
        let DocArgs {
            mode,
            item_id,
            base,
            doc,
            parts,
            names,
            batch,
            transient,
            class,
        } = a;
        let library = ctx.library();
        let db = library.db();
        let layout = library.layout();
        let job = ctx.job();
        let tag = ctx.tag();
        let runtime = self.engine.runtime()?.clone();
        let codecs = self.engine.codecs();
        check_doc(graph)?;
        let head = db
            .read(|c| versions::head(c, item_id))?
            .ok_or_else(|| CoreError::NotFound(format!("アイテム {item_id}")))?;
        if let Some(why) = base_conflict(&head, &base) {
            return Err(CoreError::Conflict(why));
        }
        let original = db
            .read(|c| versions::original(c, item_id))?
            .ok_or_else(|| CoreError::NotFound(format!("アイテム {item_id}")))?;
        let source_format = format_id(&original.ext).ok_or_else(|| {
            CoreError::Unsupported(format!("元の形式（{}）を読めません", original.ext))
        })?;
        let opts = graph
            .inputs
            .iter()
            .find(|slot| slot.role == DocRole::Primary)
            .map(|slot| slot.decode.clone())
            .unwrap_or_default();
        let options_digest = anchors::options_digest(&opts)?;
        let found = db.read(|c| anchors::find(c, &original.hash, &options_digest))?;
        let mon = UnitMonitor(ctx);
        let limits: Limits = runtime.bulk(|e| e.limits().clone());
        let original_path = layout.content_path(&original.hash, &original.ext);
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
        let desc = format_by_id(&out_format).ok_or_else(|| {
            CoreError::Unwritable(format!("出力の形式 {out_format} は未対応です"))
        })?;
        if MediaKind::from(desc.item_kind) != head.kind {
            return Err(CoreError::Unfit(format!(
                "保存でアイテムの種類は変えられません（{} → {out_format}）",
                head.kind.as_str()
            )));
        }
        let may_make_anchor = !transient
            && codecs
                .decoders_for(source_format)
                .iter()
                .any(|d| !d.reproducible());
        // 音声で単一主入力（InputId(0)）、かつ出力の形式のライターがストリーミングで書けるなら、値に組まずにストリーミングで書く（M13 段 3。save/stream.rs）
        if matches!(
            graph.inputs.as_slice(),
            [slot] if slot.id == InputId(0) && slot.role == DocRole::Primary
        ) && stream::applies(&codecs, head.kind, &out_format)
        {
            return self.prepare_stream(
                ctx,
                Decided {
                    class,
                    mode,
                    item_id,
                    base,
                    doc,
                    names,
                    parts,
                    batch,
                    graph,
                    head,
                    original,
                    source_format,
                    opts,
                    found,
                    options_digest,
                    out_format,
                    enc_opts,
                    ext0: desc.exts.first().copied().unwrap_or("bin"),
                    limits,
                    may_make_anchor,
                    runtime: runtime.clone(),
                    codecs: codecs.clone(),
                },
            );
        }

        // 1・2. 全入力（主入力＋固定の素材）を解決し、形 → 計画・予算 → 値を読む（アンカーがあればアンカーから。使えなければ
        // 元を記録のデコーダで読み直す。OS のデコーダを通りうるなら、見出しを読む前から読み終えるまで `decoding` のフラグを保つ）
        ctx.progress(0.05, "元の大きさを確認しています");
        struct ResolvedMeta {
            id: InputId,
            role: InputRole,
            source_hash: [u8; 32],
            blob_id: Option<i64>,
            source_format: &'static str,
            opts: DecodeOptions,
            options_digest: [u8; 32],
            may_make_anchor: bool,
        }
        let mut metas: Vec<ResolvedMeta> = Vec::with_capacity(graph.inputs.len());
        let mut specs: Vec<read::MultiInputSpec> = Vec::with_capacity(graph.inputs.len());
        let mut sorted_slots = graph.inputs.clone();
        sorted_slots.sort_by_key(|s| s.id);
        // 同一 (source_hash, options_digest) のアンカー照会を 1 回にまとめる
        let mut anchor_cache: BTreeMap<([u8; 32], [u8; 32]), Option<Anchor>> = BTreeMap::new();
        anchor_cache.insert((original.hash, options_digest), found.clone());
        for slot in &sorted_slots {
            match slot.role {
                DocRole::Primary => {
                    let opt_digest = anchors::options_digest(&slot.decode)?;
                    let slot_anchor =
                        if let Some(cached) = anchor_cache.get(&(original.hash, opt_digest)) {
                            cached.clone()
                        } else {
                            let a = db.read(|c| anchors::find(c, &original.hash, &opt_digest))?;
                            anchor_cache.insert((original.hash, opt_digest), a.clone());
                            a
                        };
                    let rec = slot_anchor.as_ref().map(|a| RecordedInput {
                        source: Digest(original.hash),
                        format: source_format.to_string(),
                        options: slot.decode.clone(),
                        decoded: a.decoded.clone(),
                        anchor: Some(Digest(a.hash)),
                    });
                    metas.push(ResolvedMeta {
                        id: slot.id,
                        role: InputRole::Primary,
                        source_hash: original.hash,
                        blob_id: None,
                        source_format,
                        opts: slot.decode.clone(),
                        options_digest: opt_digest,
                        may_make_anchor,
                    });
                    specs.push(read::MultiInputSpec {
                        id: slot.id,
                        original: original_path.clone(),
                        format: source_format.to_string(),
                        opts: slot.decode.clone(),
                        recorded: rec,
                        anchor: slot_anchor,
                    });
                }
                DocRole::Fixed { hash } => {
                    let (blob_id, ext, _) =
                        db.read(|c| ledger::blob_of(c, &hash.0))?.ok_or_else(|| {
                            CoreError::NotFound(format!("固定の素材（{}）", hex(&hash.0)))
                        })?;
                    let fmt = crate::edit::fixed_format_id(&ext).ok_or_else(|| {
                        CoreError::Unsupported(format!("固定の素材の形式（{ext}）を読めません"))
                    })?;
                    let opt_digest = anchors::options_digest(&slot.decode)?;
                    let fixed_anchor = db.read(|c| anchors::find(c, &hash.0, &opt_digest))?;
                    let rec = fixed_anchor.as_ref().map(|a| RecordedInput {
                        source: hash,
                        format: fmt.to_string(),
                        options: slot.decode.clone(),
                        decoded: a.decoded.clone(),
                        anchor: Some(Digest(a.hash)),
                    });
                    let may_anchor_this =
                        !transient && codecs.decoders_for(fmt).iter().any(|d| !d.reproducible());
                    metas.push(ResolvedMeta {
                        id: slot.id,
                        role: InputRole::Fixed,
                        source_hash: hash.0,
                        blob_id: Some(blob_id),
                        source_format: fmt,
                        opts: slot.decode.clone(),
                        options_digest: opt_digest,
                        may_make_anchor: may_anchor_this,
                    });
                    specs.push(read::MultiInputSpec {
                        id: slot.id,
                        original: layout.content_path(&hash.0, &ext),
                        format: fmt.to_string(),
                        opts: slot.decode.clone(),
                        recorded: rec,
                        anchor: fixed_anchor,
                    });
                }
                DocRole::Selection => {
                    return Err(CoreError::Invalid(
                        "保存できる文書は、選択（Selection）入力を持てません".into(),
                    ));
                }
            }
        }
        let mut warnings: Vec<String> = Vec::new();
        let read = read::read_multi_inputs(
            ctx,
            &runtime,
            &codecs,
            layout,
            &limits,
            &mon,
            &specs,
            "保存できません",
            true,
            &mut warnings,
            |planned, shapes| {
                let plan = runtime
                    .bulk(|e| e.compile(graph, shapes))
                    .map_err(|issues| CoreError::Unfit(format!("文書を描けません：{issues}")))?;
                let out_shape = plan
                    .output_shapes()
                    .first()
                    .map(|(_, s)| *s)
                    .ok_or_else(|| CoreError::Invalid("文書に出力がありません".into()))?;
                if codecs.encoder(&out_format, &out_shape).is_none() {
                    return Err(CoreError::Unwritable(format!(
                        "この結果は {out_format} に書けません（保存する形式を選び直してください。音声の既定は Ogg Vorbis）"
                    )));
                }
                let mut spec = EstimateSpec::new(0).digests(true).output(
                    OutputId(0),
                    Sink::Encode {
                        codecs: &codecs,
                        format: &out_format,
                        opts: &enc_opts,
                    },
                );
                let mut total_input_bytes = 0u64;
                let mut max_anchor_work = 0u64;
                let mut file_groups: BTreeMap<PathBuf, u64> = BTreeMap::new();
                for ((id, ms, how), meta) in planned.iter().zip(&metas) {
                    let path = how.path(&ms.original);
                    let next_g = file_groups.len() as u64;
                    let group = *file_groups.entry(path.to_path_buf()).or_insert(next_g);
                    spec = spec
                        .input(*id, how.source(&codecs))
                        .input_len(*id, file_len(path))
                        .input_file_group(*id, group);
                    if let Some(sh) = shapes.get(id) {
                        total_input_bytes = total_input_bytes.saturating_add(value_bytes(sh));
                        if meta.may_make_anchor && how.is_any() {
                            max_anchor_work = max_anchor_work.max(anchor::work_bytes(sh));
                        }
                    }
                }
                // アンカーを作るなら：読む持ち越し ＋ 全入力の値 ＋ 書いて読み直す分（最大 1 入力ずつ順番に書く）
                let anchor_need = |est: &kura_engine::render::estimate::MemoryEstimate| {
                    if max_anchor_work > 0 {
                        est.carried_decode
                            .saturating_add(total_input_bytes)
                            .saturating_add(max_anchor_work)
                    } else {
                        0
                    }
                };
                let (_estimate, lease) = go!(
                    ctx,
                    "保存のメモリを確保できません",
                    runtime.admit_with(&plan, spec, anchor_need, class, &mon)
                );
                Ok(Flow::Go((plan, lease)))
            },
        )?;
        let (decoded_list, (plan, lease)) = match read {
            Flow::Go(r) => r.or_mismatch()?,
            Flow::Stop(end) => return Ok(Flow::Stop(end)),
        };

        // 3. アンカー（主入力・固定素材とも、再現しないデコーダかつ未作成なら作る。同一 (元, 読み方) は 1 回だけ書き、あとの
        // 入力は最初の入力の値・読み取りの記録・アンカーを使う。2 回の読み取りで値が違っても、記録とアンカーを一致させるため）
        let mut staging = Staging::default();
        std::fs::create_dir_all(layout.staging_dir())?;
        let mut created_anchors: BTreeMap<([u8; 32], [u8; 32]), CreatedAnchor> = BTreeMap::new();
        let mut prepared_inputs: Vec<PreparedInput> = Vec::with_capacity(decoded_list.len());
        let mut render_inputs: BTreeMap<InputId, InputValue> = BTreeMap::new();
        for (mut dec, meta) in decoded_list.into_iter().zip(&metas) {
            let anchor_use = match dec.anchor {
                AnchorUse::None if !transient && anchor::needs_anchor(&dec.decoded) => {
                    let key = (meta.source_hash, meta.options_digest);
                    if let Some(first) = created_anchors.get(&key) {
                        dec.value = first.value.clone();
                        dec.decoded = first.decoded.clone();
                        AnchorUse::New(first.file.clone())
                    } else {
                        ctx.progress(0.35, "元の読み取りを残しています");
                        let ext = if matches!(dec.value, Value::Audio(_)) {
                            "wav"
                        } else {
                            "png"
                        };
                        let name = if meta.id == InputId(0) {
                            format!("edit-{tag}-anchor.{ext}.part")
                        } else {
                            format!("edit-{tag}-anchor-{}.{ext}.part", meta.id.0)
                        };
                        let part = layout.staging_dir().join(name);
                        staging.add(part.clone());
                        let acx = AnchorContext {
                            source: Some(Digest(meta.source_hash)),
                            format: Some(meta.source_format.to_string()),
                            options: meta.opts.clone(),
                        };
                        let written = runtime.bulk(|_| {
                            write_anchor(ctx, &part, &dec.value, &dec.decoded, &acx, &limits, &mon)
                        });
                        go!(ctx, "元の読み取りを残せません", written);
                        let hash = hash_file(&part)?;
                        let size = std::fs::metadata(&part)?.len();
                        let file = NewAnchorFile {
                            part,
                            hash,
                            size,
                            ext,
                        };
                        created_anchors.insert(
                            key,
                            CreatedAnchor {
                                file: file.clone(),
                                value: dec.value.clone(),
                                decoded: dec.decoded.clone(),
                            },
                        );
                        AnchorUse::New(file)
                    }
                }
                other => other,
            };
            render_inputs.insert(
                meta.id,
                InputValue {
                    value: dec.value,
                    source: Digest(meta.source_hash),
                },
            );
            prepared_inputs.push(PreparedInput {
                input: meta.id,
                role: meta.role,
                source_hash: meta.source_hash,
                blob_id: meta.blob_id,
                source_format: meta.source_format.to_string(),
                opts: meta.opts.clone(),
                decoded: dec.decoded,
                anchor: anchor_use,
            });
        }
        // 入力の値は、描き終えて `render_inputs` を手放すときに解放する（見積もりのとおり。ここで持ち続けない）
        drop(created_anchors);

        // 4. 描く
        ctx.progress(0.5, "描いています");
        let rendered = go!(
            ctx,
            "描けません",
            runtime.bulk(|e| e.render(&plan, &render_inputs, &mon))
        );
        warnings.extend(rendered.warnings.iter().map(|w| w.message.clone()));
        let out = rendered
            .outputs
            .into_iter()
            .next()
            .ok_or_else(|| CoreError::Invalid("描いた出力がありません".into()))?;
        // M26 段 3: `drop(render_inputs)` 前に `image.blank` 起点の欠落 `ImageMeta`（Display P3 ICC・EXIF・DPI 等）を補完する。
        // `value_digest` はエンジン生出力の `out.digest` をそのまま記録する（docs/editing.md §26.4）。
        let resolved_val = crate::edit::export_psd::resolve_save_output_meta(
            graph,
            &plan,
            OutputId(0),
            &render_inputs,
            &out.value,
        );
        let output_meta_resolved = resolved_val.is_some();
        drop(render_inputs);
        let encode_target = resolved_val.as_ref().unwrap_or(&out.value);

        // 5. 書く
        ctx.progress(0.75, "書いています");
        let encoded = go!(
            ctx,
            "書けません",
            runtime.bulk(|_| codecs.encode_bytes(encode_target, &out_format, &enc_opts, &mon))
        );
        let (bytes, encoded) = encoded;
        let media = media_of(&out.value.shape());
        let value_digest = out.digest;
        drop(resolved_val);
        drop(out);
        let out_hash = *blake3::hash(&bytes).as_bytes();
        let out_size = bytes.len() as u64;
        let ext0 = desc.exts.first().copied().unwrap_or("bin");
        let out_part = layout
            .staging_dir()
            .join(format!("edit-{tag}-out.{ext0}.part"));
        staging.add(out_part.clone());
        write_synced(ctx, &out_part, &bytes)?;
        // 書き出したバイト列は見積もりが数えている（書いて手放すまで予算を返さない。一括の k 本が並べて書くときに予算を超えて
        // 持たない。M14 段 4 の検証後の修正）
        drop(bytes);
        drop(lease);
        if let Some(stop) = self.after_written(ctx, &mut staging) {
            return stop;
        }
        Ok(Flow::Go(Written {
            p: Prepared {
                job,
                row_ord: ctx.row_ord(),
                version_job: ctx.version_job(),
                mode,
                item_id,
                base,
                act: Act::Edit { doc, names, parts },
                kind: head.kind,
                ext_hint: head.ext,
                original,
                inputs: prepared_inputs,
                out_part,
                out_hash,
                out_size,
                out_format,
                value_digest,
                media,
                encoded,
                warnings,
                batch,
                output_meta_resolved,
            },
            staging,
        }))
    }

    /// 段階 0〜5 のストリーミングで書く経路（M13 段 3。音声）：遅延の入力から計画の出力を窓ごとに描いてストリーミングで書く（save/stream.rs）。
    /// 一時停止で止めるときは作業用の PCM を残すフラグを立てる（再開は初めから。残っているものを使い回す）。
    fn prepare_stream(&self, ctx: &dyn UnitCx, d: Decided<'_>) -> Result<Flow<Written>> {
        let mut work: Option<crate::edit::work_pcm::WorkHandle> = None;
        let r = self.prepare_stream_in(ctx, d, &mut work);
        if matches!(r, Ok(Flow::Stop(JobEnd::Paused)))
            && let Some(w) = work.as_mut()
        {
            w.retain_on_drop();
        }
        r
    }

    fn prepare_stream_in(
        &self,
        ctx: &dyn UnitCx,
        d: Decided<'_>,
        work: &mut Option<crate::edit::work_pcm::WorkHandle>,
    ) -> Result<Flow<Written>> {
        let library = ctx.library();
        let layout = library.layout();
        let job = ctx.job();
        let tag = ctx.tag();
        let mon = UnitMonitor(ctx);
        let (runtime, codecs) = (d.runtime.as_ref(), d.codecs.as_ref());
        let original_path = layout.content_path(&d.original.hash, &d.original.ext);
        let cx = stream::StreamCx {
            ctx,
            runtime,
            codecs,
            engine: &self.engine,
            layout,
            original: &original_path,
            original_hash: d.original.hash,
            format: d.source_format,
            opts: &d.opts,
            limits: &d.limits,
            mon: &mon,
            class: d.class,
        };
        // 進捗の重み：入力 1（作業用のファイル 1・照合の回 0.5）、書く回 × 1、昇格の照合 0.5、R2 の読み直し 0.25
        let probe = Shape::Audio {
            rate: 48_000,
            channels: 2,
            frames: Dim::Exact(48_000),
        };
        let rounds = codecs
            .encoder(&d.out_format, &probe)
            .map_or(1, |e| e.stream_passes(&d.out_format, &d.enc_opts));
        let promote_weight = if d.may_make_anchor && d.found.is_none() {
            0.5
        } else {
            0.0
        };
        let mut passes =
            stream::Passes::new(&cx, 1.0 + f64::from(rounds) + promote_weight + 0.25, true);
        passes.report(0.0, 0.0, "元の大きさを確認しています");
        let mut warnings: Vec<String> = Vec::new();
        // 1. 入力
        // エディタが同じ元・同じ読み方の入力を貸していれば、元を読み直さずに使う（照合していなければ照合の回を回す）
        let lent = match stream::borrowed(
            &cx,
            d.item_id,
            &d.options_digest,
            d.found.as_ref(),
            &mut passes,
        )? {
            Flow::Go(lent) => lent,
            Flow::Stop(end) => return Ok(Flow::Stop(end)),
        };
        let input = match lent {
            Some((input, lent_work)) => {
                *work = lent_work;
                input
            }
            None => {
                let want = match &d.found {
                    Some(a) => stream::Want::Recorded {
                        decoded: &a.decoded,
                        platform: true,
                    },
                    None => stream::Want::Any,
                };
                let read = stream::read_input(
                    &cx,
                    d.found.clone(),
                    want,
                    "保存できません",
                    &mut warnings,
                    &mut passes,
                    work,
                )?;
                match read {
                    Flow::Go(read) => read.or_mismatch()?,
                    Flow::Stop(end) => return Ok(Flow::Stop(end)),
                }
            }
        };
        // 2. 計画（遅延の値の形で）と予算
        let shape = input.value.shape();
        let shapes = BTreeMap::from([(InputId(0), shape)]);
        let plan = runtime
            .bulk(|e| e.compile(d.graph, &shapes))
            .map_err(|issues| CoreError::Unfit(format!("文書を描けません：{issues}")))?;
        let out_shape = plan
            .output_shapes()
            .first()
            .map(|(_, s)| *s)
            .ok_or_else(|| CoreError::Invalid("文書に出力がありません".into()))?;
        if !codecs.encode_streams(&d.out_format, &out_shape) {
            return Err(CoreError::Unwritable(format!(
                "この結果は {} に書けません（保存する形式を選び直してください。既定は Ogg Vorbis）",
                d.out_format
            )));
        }
        let promote = d.may_make_anchor
            && matches!(input.anchor, AnchorUse::None)
            && anchor::needs_anchor(&input.decoded);
        let tasks = runtime.bulk_threads() as u64;
        let promote_need = if promote {
            stream::verify_bytes(&shape, tasks, 32 << 20)
        } else {
            0
        };
        #[cfg(test)]
        self.engine.at(Stage::Admit {
            resident: input.resident,
            promote,
        });
        let spec = EstimateSpec::new(0)
            .stream(OutputId(0))
            .digests(true)
            .input(
                InputId(0),
                Source::Lazy {
                    resident: input.resident,
                },
            )
            .output(
                OutputId(0),
                Sink::Encode {
                    codecs,
                    format: &d.out_format,
                    opts: &d.enc_opts,
                },
            );
        let (_estimate, lease) = go!(
            ctx,
            "保存のメモリを確保できません",
            runtime.admit_with(&plan, spec, |_| promote_need, d.class, &mon)
        );
        // 3. アンカーの昇格（Platform・External で読んだ作業用のファイルを、コピーして照合する）
        let mut staging = Staging::default();
        std::fs::create_dir_all(layout.staging_dir())?;
        let anchor_use = if promote {
            let w = work.as_ref().ok_or_else(|| {
                CoreError::Invalid("再現しない読みなのに作業用のファイルがありません".into())
            })?;
            let pass = stream::Pass {
                passes: &passes,
                weight: promote_weight,
                message: "元の読み取りを残しています",
            };
            let a = match stream::promote(&cx, w, &input.decoded, &tag, &mut staging, pass)? {
                Flow::Go(a) => a,
                Flow::Stop(end) => return Ok(Flow::Stop(end)),
            };
            passes.finish(promote_weight);
            a
        } else {
            passes.finish(promote_weight);
            input.anchor.clone()
        };
        // 4. 描いて書く
        let out_part = layout
            .staging_dir()
            .join(format!("edit-{tag}-out.{}.part", d.ext0));
        staging.add(out_part.clone());
        let written = match stream::write_output(
            &cx,
            &plan,
            &input,
            None,
            &d.out_format,
            &d.enc_opts,
            &out_part,
            &passes,
            f64::from(rounds),
            rounds,
        )? {
            Flow::Go(w) => w,
            Flow::Stop(end) => return Ok(Flow::Stop(end)),
        };
        passes.finish(f64::from(rounds));
        drop(lease);
        // 5. R2：書いたものを 1 回読んで、台帳の BLAKE3 と書き出しの記録のダイジェストを取る（重み 0.25 の回）
        let (out_hash, file_digest, out_size) = match stream::hash_part(&out_part, &passes, &mon) {
            Ok(h) => h,
            Err(CoreError::Canceled) => match stop_end(ctx) {
                Some(end) => return Ok(Flow::Stop(end)),
                None => return Err(CoreError::Canceled),
            },
            Err(e) => return Err(e),
        };
        warnings.extend(written.warnings);
        let encoded = written.encoded.stamp(file_digest);
        if let Some(stop) = self.after_written(ctx, &mut staging) {
            return stop;
        }
        Ok(Flow::Go(Written {
            p: Prepared {
                job,
                row_ord: ctx.row_ord(),
                version_job: ctx.version_job(),
                mode: d.mode,
                item_id: d.item_id,
                base: d.base,
                act: Act::Edit {
                    doc: d.doc,
                    names: d.names,
                    parts: d.parts,
                },
                kind: d.head.kind,
                ext_hint: d.head.ext,
                original: d.original.clone(),
                inputs: vec![PreparedInput {
                    input: InputId(0),
                    role: InputRole::Primary,
                    source_hash: d.original.hash,
                    blob_id: None,
                    source_format: d.source_format.to_string(),
                    opts: d.opts,
                    decoded: input.decoded,
                    anchor: anchor_use,
                }],
                out_part,
                out_hash,
                out_size,
                out_format: d.out_format,
                value_digest: written.encoded.value_digest,
                media: media_of(&out_shape),
                encoded,
                warnings,
                batch: d.batch,
                output_meta_resolved: false,
            },
            staging,
        }))
    }

    /// 段 6〜9：台帳のゲートを持って予告 → 配置 → コミット（トランザクション 2 の中で `record` が結果を書く）し、ゲートと staging を
    /// 片付ける。後のジョブは呼び出し側が投入する（[`Committed::saved`]）。土台・持ち主の競合は `Conflict`（置いたファイルと予告は
    /// 片付けてある）。
    pub(crate) fn commit(
        &self,
        ctx: &dyn UnitCx,
        written: Written,
        record: Record,
    ) -> Result<Committed> {
        let Written { p, staging } = written;
        let library = ctx.library();
        let db = library.db();
        let layout = library.layout();
        let job = p.job;
        ctx.progress(0.9, "保存しています");
        let gate = library.ingest_exclusive();
        // 6. 予告
        let pre = {
            let p = p.clone();
            db.write(move |tx| announce(tx, &p, now_ms()))?
        };
        let go = match pre {
            Tx1::Conflict(why) => {
                drop(gate);
                drop(staging);
                ctx.log(&format!("保存しません：{why}"));
                return Err(CoreError::Conflict(why));
            }
            Tx1::Existing {
                item_id,
                role,
                trashed,
            } => {
                let (role_name, version) = role_json(role);
                let message = if p.mode == Mode::Overwrite {
                    format!("同じ内容のアイテム（{item_id}）があるので、バージョンを追加しません")
                } else {
                    format!("同じ内容のアイテム（{item_id}）があるので、新しく作りません")
                };
                let outcome = json!({
                    "outcome": "existing", "itemId": item_id, "role": role_name, "version": version,
                    "trashed": trashed,
                });
                // バージョンを足さずに done になる保存（SaveAs の既存一致など）：このジョブの固定素材参照解放と
                // 途中経過の committed 記録を同一トランザクションで行い、直後の強制終了でも冪等に再開できるようにする
                finish_existing(
                    library,
                    job,
                    p.row_ord,
                    p.version_job.is_some(),
                    &outcome,
                    &message,
                )?;
                drop(gate);
                drop(staging);
                ctx.log(&message);
                return Ok(Committed {
                    outcome,
                    message,
                    saved: None,
                });
            }
            Tx1::Go(go) => go,
        };
        #[cfg(test)]
        if self.crash_at(Fault::AfterAnnounce) {
            staging.keep();
            return Err(crashed(Fault::AfterAnnounce));
        }
        // 7. 配置
        if let Err(err) = place_files(layout, &p, &go) {
            undo_placement(db, layout, job);
            return Err(err);
        }
        #[cfg(test)]
        if self.crash_at(Fault::AfterPlace) {
            staging.keep();
            return Err(crashed(Fault::AfterPlace));
        }
        #[cfg(test)]
        self.at(Stage::Placed);
        // 8. コミット
        let committed = {
            let (p, go) = (p.clone(), go.clone());
            // ロック階層: ingest_exclusive 保持下・Db::write() 前に BlobPin スナップショットを採取（M26 段 3）
            let pinned = library.pinned_blobs_snapshot();
            db.write(move |tx| {
                let now = now_ms();
                match &p.act {
                    Act::Edit { doc, names, parts } => {
                        // DB にまだない文書（一括で末尾に連結した文書）は、バージョンと同じトランザクションで部品を置く
                        if let Some(parts) = parts {
                            store::put_doc(tx, parts, now)?;
                        }
                        match names {
                            None => commit_overwrite(tx, &p, doc, &go, now, &pinned, &record),
                            Some(names) => commit_save_as(
                                tx,
                                &p,
                                doc,
                                names,
                                &SaveCommitCtx {
                                    go: &go,
                                    now,
                                    pinned: &pinned,
                                    record: &record,
                                },
                            ),
                        }
                    }
                    Act::Revert(target) => revert::commit_revert(
                        tx,
                        &revert::Out::rebuilt(&p, target, &go)?,
                        now,
                        &pinned,
                        &record,
                    ),
                }
            })
        };
        let (outcome, released) = match committed {
            Ok(v) => v,
            Err(err) => {
                // ゲートの間にゴミ箱に入れられたなど：置いたファイルのうち台帳に載っていないものを消し、予告を消す
                undo_placement(db, layout, job);
                ctx.log(&format!("保存できませんでした：{err}"));
                return Err(err);
            }
        };
        #[cfg(test)]
        if self.crash_at(Fault::AfterCommit) {
            staging.keep();
            return Err(crashed(Fault::AfterCommit));
        }
        // 9. 後始末：コミットで解放された固定素材の実ファイル削除と 'delete' 予告の消去（台帳のゲートの中で）
        if (!released.is_empty() || !go.delete_announced.is_empty())
            && ledger::remove_files(layout, &released) == 0
            && !go.delete_announced.is_empty()
        {
            let delete_announced = go.delete_announced.clone();
            if let Err(err) =
                db.write(move |tx| ledger::clear_pending(tx, &delete_announced).map(|_| ()))
            {
                tracing::warn!(%err, job, "削除の予告を消せませんでした（次に開くときに照合します）");
            }
        }
        drop(gate);
        drop(staging);
        let message = match (&p.act, go.unchanged) {
            (_, true) => "内容が同じなので、バージョンだけを追加しました".to_string(),
            (Act::Revert(t), false) => {
                format!("バージョン {} に戻しました（作り直しました）", t.to)
            }
            (Act::Edit { .. }, false) => "保存しました".to_string(),
        };
        ctx.log(&message);
        Ok(Committed {
            outcome,
            message,
            saved: Some(p.kind),
        })
    }
}

impl EditHandler {
    /// 保存のあとのジョブを投入する（内容が変わったのでサムネイル、画像・音声は解析、動画・音声はプロキシ。GC の時計があれば、
    /// 候補があるときだけ GC も）。投入できなくても保存は終わっている（開き直すときにも投入する）ので、ログに残して続ける。
    fn queue_follow_ups(&self, ctx: &JobContext, kind: MediaKind) {
        let mut follow = vec![JobKind::Thumbnail];
        if matches!(kind, MediaKind::Image | MediaKind::Audio) {
            follow.push(JobKind::Analyze);
        }
        if kind.needs_proxy() {
            follow.push(JobKind::Proxy);
        }
        for kind in follow {
            if let Err(err) = ctx.ensure_queued(kind, "{}") {
                tracing::warn!(%err, kind = kind.as_str(), "保存のあとのジョブを投入できませんでした");
            }
        }
        if let Some(clock) = &self.gc
            && let Err(err) = gc::queue_if_due(ctx.library(), clock, || {
                ctx.ensure_queued(JobKind::Gc, "{}")
            })
        {
            tracing::warn!(%err, "GC のジョブを投入できませんでした");
        }
    }
}

fn role_json(role: OwnerRole) -> (&'static str, Option<i64>) {
    match role {
        OwnerRole::Current => ("current", None),
        OwnerRole::Original => ("original", Some(0)),
        OwnerRole::Past { version } => ("past", Some(version)),
    }
}

fn file_len(path: &Path) -> u64 {
    std::fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

/// バイト列をファイルに書いて同期する（`UnitCx::sync_file`。改名で `files/` に置く前に。電源断で内容のないファイルが台帳に
/// 載らないように）。
fn write_synced(ctx: &dyn UnitCx, path: &Path, bytes: &[u8]) -> Result<()> {
    let mut file = File::create(path)?;
    file.write_all(bytes)?;
    ctx.sync_file(&file)?;
    Ok(())
}

/// アンカーを `part` に書いて同期し（`UnitCx::sync_file`）、読み直して元の読み取りの記録と照合する（`anchor::write` →
/// `anchor::verify`）。
fn write_anchor(
    ctx: &dyn UnitCx,
    part: &Path,
    value: &Value,
    decoded: &DecodeStamp,
    cx: &AnchorContext,
    limits: &Limits,
    mon: &dyn Monitor,
) -> std::result::Result<(), EngineError> {
    let mut writer = BufWriter::new(File::create(part)?);
    anchor::write(value, decoded, cx, limits, &mut writer, mon)?;
    let file = writer
        .into_inner()
        .map_err(|e| EngineError::Io(e.into_error()))?;
    ctx.sync_file(&file)?;
    drop(file);
    anchor::verify(&mut BufReader::new(File::open(part)?), decoded, limits, mon)?;
    Ok(())
}

/// トランザクション 1（台帳のゲートを持って）：土台・全固定素材の存在・全既存アンカーを再確認し、H の持ち主で決め、
/// 拡張子を決め、台帳にない出力と新設アンカーを予告する。
fn announce(tx: &Connection, p: &Prepared, now: i64) -> Result<Tx1> {
    let head = versions::head(tx, p.item_id)?
        .ok_or_else(|| CoreError::NotFound(format!("アイテム {}", p.item_id)))?;
    if let Some(why) = base_conflict(&head, &p.base) {
        return Ok(Tx1::Conflict(why));
    }
    // TOCTOU 対策（M20 段 7）：読んだすべての固定素材ブロブと既存アンカーが、ゲートを取るまで消されずに残っていることを確認する
    for inp in &p.inputs {
        if inp.role == InputRole::Fixed {
            let ok = inp
                .blob_id
                .map(|id| ledger::blob_by_id(tx, id))
                .transpose()?
                .flatten()
                .is_some_and(|(h, _, _)| h == inp.source_hash);
            if !ok {
                return Ok(Tx1::Conflict(
                    "保存する間に、固定の素材が消えました。もう一度保存してください".into(),
                ));
            }
        }
        if let Some(a) = inp.anchor.existing()
            && !anchors::get(tx, a.id)?
                .is_some_and(|now| now.blob_id == a.blob_id && now.hash == a.hash)
        {
            return Ok(Tx1::Conflict(
                "保存する間に、元の読み取りの記録（アンカー）が片付けられました。もう一度保存してください"
                    .into(),
            ));
        }
    }
    let owner = find_owner(tx, &p.out_hash)?;
    // 一括の上書きで、出力が別のアイテムの今と同じ内容：土台の競合ではないので、やり直さずに「同じ内容のアイテムがある」に
    // する（バージョンを足さない。docs/editing.md §14.2 段 4。エディタの上書きは Conflict のまま。M14 段 4 の検証後の修正）
    if p.batch.is_some()
        && p.mode == Mode::Overwrite
        && let Some(o) = owner.as_ref()
        && o.role == OwnerRole::Current
        && o.id != p.item_id
    {
        return Ok(Tx1::Existing {
            item_id: o.id,
            role: o.role,
            trashed: o.trashed,
        });
    }
    let unchanged = match decide(owner.as_ref(), p.item_id, p.mode) {
        Decision::Conflict(why) => return Ok(Tx1::Conflict(why)),
        Decision::Existing {
            item_id,
            role,
            trashed,
        } => {
            return Ok(Tx1::Existing {
                item_id,
                role,
                trashed,
            });
        }
        Decision::Unchanged => true,
        Decision::Proceed => false,
    };
    let listed = ledger::ext_of(tx, &p.out_hash)?;
    let ext = output_ext(&p.out_format, &p.ext_hint, listed.as_deref()).ok_or_else(|| {
        CoreError::Unsupported(format!(
            "出力の形式 {} の拡張子を決められません",
            p.out_format
        ))
    })?;
    let mut announced = Vec::new();
    let mut known_exts: BTreeMap<[u8; 32], String> = BTreeMap::new();
    known_exts.insert(p.out_hash, ext.clone());
    if listed.is_none() {
        announced.push(ledger::announce(
            tx,
            &p.out_hash,
            &ext,
            ledger::PendingKind::Place,
            Some(p.job),
            now,
        )?);
    }
    let mut anchor_exts = BTreeMap::new();
    for inp in &p.inputs {
        if let AnchorUse::New(a) = &inp.anchor {
            let a_ext = if let Some(known) = known_exts.get(&a.hash) {
                known.clone()
            } else {
                let a_listed = ledger::ext_of(tx, &a.hash)?;
                let chosen = a_listed.clone().unwrap_or_else(|| a.ext.to_string());
                if a_listed.is_none() {
                    announced.push(ledger::announce(
                        tx,
                        &a.hash,
                        &chosen,
                        ledger::PendingKind::Place,
                        Some(p.job),
                        now,
                    )?);
                }
                known_exts.insert(a.hash, chosen.clone());
                chosen
            };
            anchor_exts.insert(inp.input, a_ext);
        }
    }
    // トランザクション 2 で外れる edit_job_blobs と settle_after_save の edit_draft_blobs を 'delete' 予告しておく
    let mut delete_announced = Vec::new();
    let mut delete_seen: BTreeSet<[u8; 32]> = BTreeSet::new();
    for (hash, ext) in job_blobs(tx, p.job, p.row_ord)? {
        if delete_seen.insert(hash) {
            delete_announced.push(ledger::announce(
                tx,
                &hash,
                &ext,
                ledger::PendingKind::Delete,
                Some(p.job),
                now,
            )?);
        }
    }
    for (_, hash, ext) in drafts::draft_blobs(tx, p.item_id)? {
        if delete_seen.insert(hash) {
            delete_announced.push(ledger::announce(
                tx,
                &hash,
                &ext,
                ledger::PendingKind::Delete,
                Some(p.job),
                now,
            )?);
        }
    }
    Ok(Tx1::Go(Go {
        ext,
        reused: listed.is_some(),
        unchanged,
        anchor_exts,
        announced,
        delete_announced,
    }))
}

/// 保存ジョブ `job`（行スコープ `row_ord`：単発保存は `-1`、一括は `ord >= 0`）が `edit_job_blobs` に持つ `(hash, ext)` 一覧。
fn job_blobs(conn: &Connection, job: i64, row_ord: i64) -> Result<Vec<([u8; 32], String)>> {
    let mut stmt = conn.prepare_cached(
        "SELECT b.hash, b.ext FROM edit_job_blobs jb
           JOIN blobs b ON b.id = jb.blob_id
          WHERE jb.job_id = ?1 AND jb.row_ord = ?2",
    )?;
    let rows = stmt.query_map(params![job, row_ord], |r| {
        Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, String>(1)?))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (hash, ext) = row?;
        if let Ok(hash) = <[u8; 32]>::try_from(hash.as_slice()) {
            out.push((hash, ext));
        }
    }
    Ok(out)
}

/// 段 7：staging の出力（と今回作った全アンカー）を `files/` へ改名する（同じ内容がもうあれば staging を消す。台帳に行が
/// あるのにファイルがなければ、置いて修正する）。
fn place_files(layout: &Layout, p: &Prepared, go: &Go) -> Result<()> {
    place(
        &Staged {
            path: p.out_part.clone(),
            hash: p.out_hash,
            size: p.out_size,
        },
        &layout.content_path(&p.out_hash, &go.ext),
    )?;
    let mut placed_parts = BTreeSet::new();
    for inp in &p.inputs {
        if let (AnchorUse::New(a), Some(ext)) = (&inp.anchor, go.anchor_exts.get(&inp.input))
            && placed_parts.insert(a.part.clone())
        {
            place(
                &Staged {
                    path: a.part.clone(),
                    hash: a.hash,
                    size: a.size,
                },
                &layout.content_path(&a.hash, ext),
            )?;
        }
    }
    Ok(())
}

/// 完了してバージョンを足さなかった保存ジョブ（`Tx1::Existing`）の後始末：台帳のゲートの中で `edit_job_blobs` を外し、他から参照されなくなった
/// 固定素材ブロブ（および未ピン `edit_ml_assets` 行）を予告・解放・実ファイル削除し、単発保存ジョブ（`record_partial`）なら同一トランザクションで
/// `committed` を記録して直後の強制終了からの冪等復帰を保証する。
fn finish_existing(
    library: &crate::library::Library,
    job: i64,
    row_ord: i64,
    record_partial: bool,
    outcome: &serde_json::Value,
    message: &str,
) -> Result<()> {
    let db = library.db();
    let layout = library.layout();
    let rows = db.read(|c| job_blobs(c, job, row_ord))?;
    if rows.is_empty() && !record_partial {
        return Ok(());
    }
    let hashes: Vec<[u8; 32]> = rows.iter().map(|(h, _)| *h).collect();
    let pending = if rows.is_empty() {
        Vec::new()
    } else {
        db.write(move |tx| {
            let now = now_ms();
            let mut ids = Vec::with_capacity(rows.len());
            for (hash, ext) in &rows {
                ids.push(ledger::announce(
                    tx,
                    hash,
                    ext,
                    ledger::PendingKind::Delete,
                    Some(job),
                    now,
                )?);
            }
            Ok(ids)
        })?
    };
    let pending_clone = pending.clone();
    let partial_body = record_partial.then(|| json!({ "v": 1, "committed": outcome }).to_string());
    let msg = message.to_string();
    // ロック階層: ingest_exclusive 保持下・Db::write() 前に BlobPin スナップショットを採取（M26 段 3）
    let pinned = library.pinned_blobs_snapshot();
    let released = match db.write(move |tx| {
        if !hashes.is_empty() {
            tx.prepare_cached("DELETE FROM edit_job_blobs WHERE job_id = ?1 AND row_ord = ?2")?
                .execute(params![job, row_ord])?;
        }
        let released = if hashes.is_empty() {
            Vec::new()
        } else {
            // M26 段 3: `edit_job_blobs` 削除で参照ゼロになった未ピン `edit_ml_assets` 行を `ledger::release` より先に削除する
            super::ml_assets::delete_unreferenced_in_tx(tx, &hashes, &pinned)?;
            ledger::release(tx, &hashes)?
        };
        if let Some(body) = &partial_body {
            save_partial(tx, job, body, 1.0, &msg)?;
        }
        Ok(released)
    }) {
        Ok(r) => r,
        Err(err) => {
            if !pending_clone.is_empty() {
                let _ = db.write(move |tx| ledger::clear_pending(tx, &pending_clone).map(|_| ()));
            }
            return Err(err);
        }
    };
    if ledger::remove_files(layout, &released) == 0 && !pending.is_empty() {
        db.write(move |tx| ledger::clear_pending(tx, &pending).map(|_| ()))?;
    }
    Ok(())
}

/// 予告のあとで保存をやめるとき（台帳のゲートを持ったまま）：このジョブの予告のうち、同じ拡張子で台帳に載っていない内容の
/// ファイルを消し、予告を消す。消せないファイルがあれば予告を残す（次に開くときの照合がやり直す）。
pub(crate) fn undo_placement(db: &Db, layout: &Layout, job: i64) {
    let rows: Result<Vec<(Vec<u8>, String)>> = db.read(|c| {
        // 予告の表は小さいので走査する（docs/data-model.md §4 の例外）
        let mut stmt = c.prepare_cached(
            "SELECT p.hash, p.ext FROM ledger_pending p
              WHERE p.job_id = ?1
                AND NOT EXISTS (SELECT 1 FROM blobs b WHERE b.hash = p.hash AND b.ext = p.ext)",
        )?;
        let rows = stmt.query_map([job], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    });
    let rows = match rows {
        Ok(rows) => rows,
        Err(err) => {
            tracing::warn!(%err, job, "保存の予告を読めませんでした（次に開くときに照合します）");
            return;
        }
    };
    let mut removed_all = true;
    for (hash, ext) in rows {
        let Ok(hash) = <[u8; 32]>::try_from(hash.as_slice()) else {
            continue;
        };
        let path = layout.content_path(&hash, &ext);
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                removed_all = false;
                tracing::warn!(%err, path = %path.display(), "置いたファイルを消せませんでした（次に開くときに消します）");
            }
        }
    }
    if removed_all && let Err(err) = db.write(move |tx| ledger::clear_announced(tx, job)) {
        tracing::warn!(%err, job, "保存の予告を消せませんでした（次に開くときに照合します）");
    }
}

/// 今回のバージョンの結果（途中経過の `committed` とジョブの結果）。
fn saved_json(
    p: &Prepared,
    go: &Go,
    item_id: i64,
    version: i64,
    version_id: i64,
) -> serde_json::Value {
    json!({
        "outcome": if go.unchanged { "unchanged" } else { "saved" },
        "itemId": item_id,
        "version": version,
        "versionId": version_id,
        "hash": hex(&p.out_hash),
        "ext": go.ext,
        "reused": go.reused,
        "anchor": p.anchor_label(),
        "warnings": p.warnings,
    })
}

/// 各入力のアンカーの行（今回作ったものは台帳に載せて足す）。
fn anchor_rows(
    tx: &Connection,
    p: &Prepared,
    go: &Go,
    now: i64,
) -> Result<BTreeMap<InputId, Option<i64>>> {
    let mut out = BTreeMap::new();
    for inp in &p.inputs {
        let id = match &inp.anchor {
            AnchorUse::None => None,
            AnchorUse::Existing(a) | AnchorUse::Fallback(a) => Some(a.id),
            AnchorUse::New(a) => Some(anchors::insert(
                tx,
                &NewAnchor {
                    source: inp.source_hash,
                    options: &inp.opts,
                    decoded: &inp.decoded,
                    hash: a.hash,
                    ext: go
                        .anchor_exts
                        .get(&inp.input)
                        .map(String::as_str)
                        .unwrap_or(a.ext),
                    size: a.size,
                    now,
                    retired: false,
                },
            )?),
        };
        out.insert(inp.input, id);
    }
    Ok(out)
}

/// 新しいヘッドのバージョン（描いたバージョン）を足し、全入力の記録を書く。バージョンの行の ID を返す。
#[allow(clippy::too_many_arguments)]
fn add_head(
    tx: &Connection,
    p: &Prepared,
    go: &Go,
    item_id: i64,
    version: i64,
    base_version: i64,
    doc_id: i64,
    anchor_ids: &BTreeMap<InputId, Option<i64>>,
    now: i64,
) -> Result<i64> {
    let blob = ledger::id_of(tx, &p.out_hash)?
        .ok_or_else(|| CoreError::NotFound("保存した内容が台帳にありません".into()))?;
    let size = i64::try_from(p.out_size)
        .map_err(|_| CoreError::TooLarge(format!("出力が大きすぎます: {}", p.out_size)))?;
    let record = VersionRecord {
        encoded: Some(p.encoded.clone()),
        media: Some(MediaRecord {
            mime: mime_for(&go.ext).map(str::to_string),
            codec_info: None,
        }),
        warnings: p.warnings.clone(),
        batch: p.batch.clone(),
        output_meta_resolved: p.output_meta_resolved,
        ..VersionRecord::new()
    };
    let vid = versions::insert_version(
        tx,
        &NewVersion {
            item_id,
            version,
            kind: VersionKind::Edit,
            doc_id: Some(doc_id),
            base_version: Some(base_version),
            revert_to: None,
            output_hash: p.out_hash,
            ext: &go.ext,
            size_bytes: size,
            format: Some(&p.out_format),
            value_digest: Some(p.value_digest),
            width: p.media.width,
            height: p.media.height,
            duration_ms: p.media.duration_ms,
            record: &record,
            file_blob_id: Some(blob),
            file_state: FileState::Hold,
            replaced_at: None,
            job_id: p.version_job,
            now,
        },
    )?;
    let mut recorded_jsons: Vec<String> = Vec::with_capacity(p.inputs.len());
    for inp in &p.inputs {
        let rec = RecordedInput {
            source: Digest(inp.source_hash),
            format: inp.source_format.clone(),
            options: inp.opts.clone(),
            decoded: inp.decoded.clone(),
            anchor: inp.anchor.file_hash().map(Digest),
        };
        let recorded = String::from_utf8(
            canonical(&rec).map_err(|e| from_engine("入力の記録を正規の形にできません", e))?,
        )
        .map_err(|e| CoreError::Invalid(format!("入力の記録が UTF-8 ではありません: {e}")))?;
        recorded_jsons.push(recorded);
    }
    let new_inputs: Vec<NewInput<'_>> = p
        .inputs
        .iter()
        .zip(&recorded_jsons)
        .map(|(inp, recorded)| NewInput {
            input: i64::from(inp.input.0),
            role: inp.role,
            source_hash: inp.source_hash,
            value_digest: inp.decoded.value_digest,
            recorded,
            anchor_id: anchor_ids.get(&inp.input).copied().flatten(),
            blob_id: inp.blob_id,
        })
        .collect();
    versions::insert_inputs(tx, vid, &new_inputs)?;
    Ok(vid)
}

/// トランザクション 2（上書き）：土台を再確認し、バージョン 0（最初の保存）・アンカー・アイテムの置き換え・前のヘッド・新しいヘッド・入力を
/// 書き、自分の予告を消して途中経過に結果を書く。title・original_name・取り込み日時・再生の記録・素材の設定・thumb_rev は
/// 変えない（M12 の決定 10・11）。
fn commit_overwrite(
    tx: &Connection,
    p: &Prepared,
    doc: &Digest,
    go: &Go,
    now: i64,
    pinned: &std::collections::BTreeSet<[u8; 32]>,
    record: &Record,
) -> Result<(serde_json::Value, Vec<ledger::ReleasedBlob>)> {
    let id = p.item_id;
    // (a) 土台
    let head =
        versions::head(tx, id)?.ok_or_else(|| CoreError::NotFound(format!("アイテム {id}")))?;
    if let Some(why) = base_conflict(&head, &p.base) {
        return Err(CoreError::Conflict(why));
    }
    // (b) 別のアイテム（ゴミ箱を含む）の今と同じ内容（S7）
    let other: Option<i64> = tx
        .prepare_cached("SELECT id FROM items WHERE hash = ?1 AND id <> ?2")?
        .query_row(params![&p.out_hash[..], id], |r| r.get(0))
        .optional()?;
    if let Some(other) = other {
        return Err(CoreError::Conflict(format!(
            "保存した結果が、別のアイテム（{other}）の今と同じ内容になります"
        )));
    }
    // (c) 最初の保存ならバージョン 0（元＝今）
    if head.version == 0 {
        versions::insert_original(tx, id, &p.original, p.primary_decoded()?, now)?;
    }
    // (d) 文書（start_save で置き済みか、一括ならこのトランザクションで置いた）
    let doc_id = store::doc_id_by_digest(tx, doc)?
        .ok_or_else(|| CoreError::NotFound(format!("保存する文書 {doc}")))?;
    // (e) アンカー
    let anchor_ids = anchor_rows(tx, p, go, now)?;
    // (f) 置き換え（同じ内容なら日時だけ）
    if go.unchanged {
        tx.prepare_cached("UPDATE items SET updated_at = ?2 WHERE id = ?1")?
            .execute(params![id, now])?;
    } else {
        let size = i64::try_from(p.out_size)
            .map_err(|_| CoreError::TooLarge(format!("出力が大きすぎます: {}", p.out_size)))?;
        let n = tx
            .prepare_cached(
                "UPDATE items SET hash = ?2, ext = ?3, size_bytes = ?4, mime = ?5, width = ?6, height = ?7,
                        duration_ms = ?8, codec_info = NULL, thumb_state = 'pending',
                        proxy_state = CASE WHEN kind IN ('video', 'audio') THEN 'unknown' ELSE 'not_needed' END,
                        analysis_state = CASE WHEN kind IN ('image', 'audio') THEN 'pending' ELSE 'not_needed' END,
                        updated_at = ?9
                  WHERE id = ?1 AND hash = ?10 AND trashed_at IS NULL",
            )?
            .execute(params![
                id,
                &p.out_hash[..],
                go.ext,
                size,
                mime_for(&go.ext),
                p.media.width,
                p.media.height,
                p.media.duration_ms,
                now,
                &head.hash[..],
            ])?;
        if n != 1 {
            return Err(CoreError::Conflict(
                "保存する間に、アイテムが変わりました".into(),
            ));
        }
    }
    // (g) 前のヘッド
    if head.version >= 1 {
        versions::supersede_head(tx, id, head.version, &p.out_hash, &p.original.hash, now)?;
    }
    // (h)(i) 新しいヘッドと入力
    let version = head.version + 1;
    let vid = add_head(
        tx,
        p,
        go,
        id,
        version,
        head.version,
        doc_id,
        &anchor_ids,
        now,
    )?;
    // バージョンの入力へ引き継いだので、保存ジョブ側（該当行スコープのみ）の固定素材参照を消す（外れた候補があれば下書き分とまとめて解放）
    let mut dropped: Vec<[u8; 32]> = job_blobs(tx, p.job, p.row_ord)?
        .into_iter()
        .map(|(h, _)| h)
        .collect();
    tx.prepare_cached("DELETE FROM edit_job_blobs WHERE job_id = ?1 AND row_ord = ?2")?
        .execute(params![p.job, p.row_ord])?;
    // (k) 下書き：保存した文書と同じなら消し、このジョブのあとに置いた下書きは土台を新しいヘッドに付け替える
    dropped.extend(drafts::settle_after_save(
        tx,
        id,
        Some(doc_id),
        p.job,
        Base {
            hash: p.out_hash,
            version,
        },
    )?);
    dropped.sort_unstable();
    dropped.dedup();
    let released = if dropped.is_empty() {
        Vec::new()
    } else {
        // M26 段 3: 未ピン・参照ゼロになった `edit_ml_assets` 行を `ledger::release` より先に削除する
        super::ml_assets::delete_unreferenced_in_tx(tx, &dropped, pinned)?;
        ledger::release(tx, &dropped)?
    };
    // (j)(l) 予告を消し、結果を呼び出し側の行に（保存のジョブは途中経過）
    ledger::clear_pending(tx, &go.announced)?;
    let outcome = saved_json(p, go, id, version, vid);
    record(tx, &outcome)?;
    Ok((outcome, released))
}

struct SaveCommitCtx<'a> {
    go: &'a Go,
    now: i64,
    pinned: &'a std::collections::BTreeSet<[u8; 32]>,
    record: &'a Record,
}

/// トランザクション 2（別名で保存）：元のアイテム A の土台を再確認し、新しいアイテム B を入れ、B のバージョン 0（A の元）・
/// アンカー・バージョン 1・入力・コピーするもの（タグ・フォルダ・評価・メモ・出どころ。決定 4・9。クレジット。M15 段 1）・来歴を書き、予告を消して結果を書く。
/// A は変えない。ユニット・プレイリスト・再生の記録・素材の設定はコピーしない。
fn commit_save_as(
    tx: &Connection,
    p: &Prepared,
    doc: &Digest,
    names: &(String, String),
    ctx: &SaveCommitCtx<'_>,
) -> Result<(serde_json::Value, Vec<ledger::ReleasedBlob>)> {
    let SaveCommitCtx {
        go,
        now,
        pinned,
        record,
    } = *ctx;
    let a = p.item_id;
    let head =
        versions::head(tx, a)?.ok_or_else(|| CoreError::NotFound(format!("アイテム {a}")))?;
    if let Some(why) = base_conflict(&head, &p.base) {
        return Err(CoreError::Conflict(why));
    }
    if let Some(owner) = find_owner(tx, &p.out_hash)? {
        return Err(CoreError::Conflict(format!(
            "保存する間に、同じ内容のアイテム（{}）ができました",
            owner.id
        )));
    }
    let (title, stem) = names;
    let original_name = format!("{stem}.{}", go.ext);
    let info = MediaInfo {
        width: p.media.width,
        height: p.media.height,
        duration_ms: p.media.duration_ms,
        ..MediaInfo::default()
    };
    let b = insert_item(
        tx,
        &NewItem {
            hash: &p.out_hash,
            ext: &go.ext,
            kind: p.kind,
            mime: mime_for(&go.ext),
            size: p.out_size,
            title,
            original_name: &original_name,
            original_path: "",
            info: Some(&info),
            source_site: "",
            source_url: None,
            captured_at: None,
            now,
        },
    )?;
    // 評価・メモと出どころ（source_site・source_url・captured_at）をコピーする（決定 4・9）
    tx.prepare_cached(
        "UPDATE items SET rating = (SELECT rating FROM items WHERE id = ?2),
                          note = (SELECT note FROM items WHERE id = ?2),
                          source_site = (SELECT source_site FROM items WHERE id = ?2),
                          source_url = (SELECT source_url FROM items WHERE id = ?2),
                          captured_at = (SELECT captured_at FROM items WHERE id = ?2)
          WHERE id = ?1",
    )?
    .execute(params![b, a])?;
    // B のバージョン 0 は A の元（ファイルを共有する。決定 1）
    versions::insert_original(tx, b, &p.original, p.primary_decoded()?, now)?;
    let doc_id = store::doc_id_by_digest(tx, doc)?
        .ok_or_else(|| CoreError::NotFound(format!("保存する文書 {doc}")))?;
    let anchor_ids = anchor_rows(tx, p, go, now)?;
    let vid = add_head(tx, p, go, b, 1, 0, doc_id, &anchor_ids, now)?;
    // バージョンの入力へ引き継いだので、保存ジョブ側（該当行スコープのみ）の固定素材参照を消す（外れた候補があれば下書き分とまとめて解放）
    let mut dropped: Vec<[u8; 32]> = job_blobs(tx, p.job, p.row_ord)?
        .into_iter()
        .map(|(h, _)| h)
        .collect();
    tx.prepare_cached("DELETE FROM edit_job_blobs WHERE job_id = ?1 AND row_ord = ?2")?
        .execute(params![p.job, p.row_ord])?;
    // A の下書き：保存した文書と同じなら消す（上書きと同じ規則。A の今は変わらないので、土台は A のヘッドのまま）
    dropped.extend(drafts::settle_after_save(
        tx,
        a,
        Some(doc_id),
        p.job,
        Base {
            hash: head.hash,
            version: head.version,
        },
    )?);
    dropped.sort_unstable();
    dropped.dedup();
    let released = if dropped.is_empty() {
        Vec::new()
    } else {
        // M26 段 3: 未ピン・参照ゼロになった `edit_ml_assets` 行を `ledger::release` より先に削除する
        super::ml_assets::delete_unreferenced_in_tx(tx, &dropped, pinned)?;
        ledger::release(tx, &dropped)?
    };
    tx.prepare_cached(
        "INSERT INTO item_tags (tag_id, item_id, source) SELECT tag_id, ?2, source FROM item_tags WHERE item_id = ?1",
    )?
    .execute(params![a, b])?;
    tx.prepare_cached(
        "INSERT INTO item_folders (folder_id, item_id, pos) SELECT folder_id, ?2, pos FROM item_folders WHERE item_id = ?1",
    )?
    .execute(params![a, b])?;
    // クレジット（ライセンス・作者・作品・出典・表記の文）もコピーする（M15 段 1 の決定 2。一覧では来歴の元と同じ行にまとまる）
    crate::credits::item::copy(tx, a, b, now)?;
    tx.prepare_cached(
        "INSERT INTO item_derivations (item_id, source_item_id, source_version, source_hash, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5)",
    )?
    .execute(params![b, a, p.base.version, &p.base.hash[..], now])?;
    ledger::clear_pending(tx, &go.announced)?;
    let outcome = saved_json(p, go, b, 1, vid);
    record(tx, &outcome)?;
    Ok((outcome, released))
}

#[cfg(test)]
mod tests {
    use super::*;
    use kura_engine::value::PixelFormat;

    fn owner(id: i64, role: OwnerRole, trashed: bool) -> Owner {
        Owner {
            id,
            ext: "png".into(),
            trashed,
            role,
        }
    }

    /// 上書き：持ち主なし・元・過去のバージョンは通す（台帳の行を共有）、自分の今はバージョンだけ、ほかの今（ゴミ箱を含む）は Conflict。
    /// 別名：持ち主がいれば（元のアイテム自身の今を含む）そのアイテムを示す（決定 3・12）。
    #[test]
    fn decide_follows_the_owner_and_the_mode() {
        use Decision::*;
        assert_eq!(decide(None, 1, Mode::Overwrite), Proceed);
        assert_eq!(decide(None, 1, Mode::SaveAs), Proceed);
        let me_now = owner(1, OwnerRole::Current, false);
        assert_eq!(decide(Some(&me_now), 1, Mode::Overwrite), Unchanged);
        for role in [OwnerRole::Original, OwnerRole::Past { version: 2 }] {
            assert_eq!(
                decide(Some(&owner(1, role, false)), 1, Mode::Overwrite),
                Proceed
            );
            assert_eq!(
                decide(Some(&owner(2, role, true)), 1, Mode::Overwrite),
                Proceed
            );
        }
        for trashed in [false, true] {
            assert!(matches!(
                decide(
                    Some(&owner(2, OwnerRole::Current, trashed)),
                    1,
                    Mode::Overwrite
                ),
                Conflict(_)
            ));
        }
        for (o, role) in [
            (1, OwnerRole::Current),
            (2, OwnerRole::Current),
            (1, OwnerRole::Original),
            (3, OwnerRole::Past { version: 4 }),
        ] {
            assert_eq!(
                decide(Some(&owner(o, role, o == 3)), 1, Mode::SaveAs),
                Existing {
                    item_id: o,
                    role,
                    trashed: o == 3
                }
            );
        }
    }

    /// 拡張子：台帳の拡張子 → 今と同じ形式なら今の拡張子 → 形式の代表の拡張子。
    #[test]
    fn output_ext_prefers_the_ledger_then_the_current_ext() {
        assert_eq!(output_ext("png", "png", None).as_deref(), Some("png"));
        assert_eq!(output_ext("png", "apng", None).as_deref(), Some("apng"));
        assert_eq!(output_ext("webp", "png", None).as_deref(), Some("webp"));
        assert_eq!(output_ext("png", "aseprite", None).as_deref(), Some("png"));
        assert_eq!(output_ext("jpeg", "png", None).as_deref(), Some("jpg"));
        assert_eq!(
            output_ext("png", "png", Some("apng")).as_deref(),
            Some("apng")
        );
        assert_eq!(
            output_ext("webp", "png", Some("png")).as_deref(),
            Some("png")
        );
        assert_eq!(output_ext("nope", "png", None), None);
    }

    /// メディア情報：画像の幅・高さ、フレームの列のキャンバス、音声の長さ（四捨五入。大きな値でもあふれない）。
    #[test]
    fn media_of_reads_the_shape() {
        let image = Shape::Image {
            w: Dim::Exact(32),
            h: Dim::Exact(24),
            fmt: PixelFormat::Rgba8,
        };
        assert_eq!(
            media_of(&image),
            Media {
                width: Some(32),
                height: Some(24),
                duration_ms: None
            }
        );
        let frames = Shape::Frames {
            count: Dim::Exact(3),
            w: Dim::Exact(40),
            h: Dim::Exact(30),
            fmt: PixelFormat::Rgba8,
            full: kura_engine::shape::Fullness::Full,
        };
        assert_eq!(media_of(&frames).width, Some(40));
        assert_eq!(media_of(&frames).duration_ms, None);
        let audio = |rate, frames| Shape::Audio {
            rate,
            channels: 2,
            frames: Dim::Exact(frames),
        };
        assert_eq!(media_of(&audio(44_100, 44_100)).duration_ms, Some(1000));
        assert_eq!(media_of(&audio(44_100, 22)).duration_ms, Some(0));
        assert_eq!(
            media_of(&audio(44_100, 23)).duration_ms,
            Some(1),
            "四捨五入"
        );
        assert_eq!(media_of(&audio(48_000, 72_000)).duration_ms, Some(1500));
        assert_eq!(
            media_of(&audio(1, u64::MAX)).duration_ms,
            None,
            "i64 を超える長さは書かない"
        );
        assert_eq!(media_of(&audio(0, 10)).duration_ms, None);
    }

    /// 保存できる文書：入力 0 が Primary 1 つ＋Fixed 0 個以上（Selection なし・重複なし）、出力が 1 つのファイル。
    #[test]
    fn check_doc_requires_one_primary_and_one_file() {
        let g = Graph::new_single();
        assert!(check_doc(&g).is_ok());
        // Primary(0) + Fixed(1) は受理する（M20 段 7）
        let mut with_fixed = g.clone();
        with_fixed.inputs.push(kura_engine::doc::InputSlot {
            id: InputId(1),
            role: DocRole::Fixed {
                hash: Digest([2; 32]),
            },
            decode: DecodeOptions::default(),
        });
        assert!(check_doc(&with_fixed).is_ok());
        // Selection や重複 ID、Primary が 0 以外・2 つは拒否する
        let mut with_sel = g.clone();
        with_sel.inputs.push(kura_engine::doc::InputSlot {
            id: InputId(1),
            role: DocRole::Selection,
            decode: DecodeOptions::default(),
        });
        assert!(matches!(check_doc(&with_sel), Err(CoreError::Invalid(_))));
        let mut dup = with_fixed.clone();
        dup.inputs.push(kura_engine::doc::InputSlot {
            id: InputId(1),
            role: DocRole::Fixed {
                hash: Digest([3; 32]),
            },
            decode: DecodeOptions::default(),
        });
        assert!(matches!(check_doc(&dup), Err(CoreError::Invalid(_))));
        let mut two = g.clone();
        two.outputs.push(kura_engine::doc::OutputSpec {
            id: OutputId(1),
            ..g.outputs[0].clone()
        });
        assert!(matches!(check_doc(&two), Err(CoreError::Invalid(_))));
        let mut per = g.clone();
        per.outputs[0].expand = Expand::PerElement {
            name: "{stem}_{index}".into(),
        };
        assert!(matches!(check_doc(&per), Err(CoreError::Invalid(_))));
        let mut fixed = g.clone();
        fixed.inputs[0].role = DocRole::Fixed {
            hash: Digest([1; 32]),
        };
        assert!(matches!(check_doc(&fixed), Err(CoreError::Invalid(_))));
    }

    /// コミットの問い合わせは索引で引く（items は hash の一意の索引と行の ID、コピーするものはアイテムの索引）。予告の表だけは
    /// 小さいので走査する（docs/data-model.md §4 の例外）。
    #[test]
    fn commit_queries_use_their_indexes() {
        use crate::db::{query_plan, test_conn};
        let conn = test_conn();
        let plan = query_plan(&conn, "SELECT id FROM items WHERE hash = x'01' AND id <> 1");
        assert!(plan.contains("sqlite_autoindex_items_1"), "{plan}");
        for sql in [
            "INSERT INTO item_tags (tag_id, item_id, source) SELECT tag_id, 2, source FROM item_tags WHERE item_id = 1",
            "INSERT INTO item_folders (folder_id, item_id, pos) SELECT folder_id, 2, pos FROM item_folders WHERE item_id = 1",
        ] {
            let plan = query_plan(&conn, sql);
            assert!(
                plan.contains("idx_item_tags_item") || plan.contains("idx_item_folders_item"),
                "{plan}"
            );
            assert!(!plan.contains("SCAN"), "{plan}");
        }
        let plan = query_plan(
            &conn,
            "UPDATE items SET rating = (SELECT rating FROM items WHERE id = 2),
                              note = (SELECT note FROM items WHERE id = 2) WHERE id = 1",
        );
        assert!(!plan.contains("SCAN"), "{plan}");
        let plan = query_plan(
            &conn,
            "UPDATE items SET hash = x'02', updated_at = 3 WHERE id = 1 AND hash = x'01' AND trashed_at IS NULL",
        );
        assert!(plan.contains("INTEGER PRIMARY KEY"), "{plan}");
        let plan = query_plan(
            &conn,
            "SELECT p.hash, p.ext FROM ledger_pending p WHERE p.job_id = 1
                AND NOT EXISTS (SELECT 1 FROM blobs b WHERE b.hash = p.hash AND b.ext = p.ext)",
        );
        assert!(plan.contains("SCAN p"), "{plan}");
        assert!(plan.contains("sqlite_autoindex_blobs_1"), "{plan}");
    }

    /// 終わっていない保存のジョブは、アイテムごとに見分ける（バージョンに戻すも数える。終わったもの・ほかの種類・読めない入力は
    /// 数えない）。状態の索引で引く。
    #[test]
    fn pending_saves_are_found_per_item() {
        use crate::db::{query_plan, test_conn};
        let conn = test_conn();
        let job = |kind: &str, state: &str, input: String| -> i64 {
            conn.query_row(
                "INSERT INTO jobs (kind, state, input_json, created_at) VALUES (?1, ?2, ?3, 1) RETURNING id",
                params![kind, state, input],
                |r| r.get(0),
            )
            .unwrap()
        };
        let input = |item: i64, action: serde_json::Value| {
            json!({ "v": 1, "itemId": item, "base": { "hash": "00".repeat(32), "version": 0 }, "action": action })
                .to_string()
        };
        let doc = json!({ "type": "overwrite", "doc": "00".repeat(32) });
        job("edit", "done", input(1, doc.clone()));
        job("edit", "failed", input(1, doc.clone()));
        job("gc", "queued", input(1, doc.clone()));
        job("edit", "queued", "{}".into());
        assert_eq!(pending_save(&conn, 1).unwrap(), None);
        let paused = job(
            "edit",
            "paused",
            input(2, json!({ "type": "revert", "to": 0 })),
        );
        assert_eq!(pending_save(&conn, 2).unwrap(), Some(paused));
        assert_eq!(pending_save(&conn, 1).unwrap(), None);
        let running = job("edit", "running", input(1, doc));
        assert_eq!(pending_save(&conn, 1).unwrap(), Some(running));
        let plan = query_plan(
            &conn,
            "SELECT id, input_json FROM jobs WHERE state IN ('queued', 'running', 'paused') AND kind = 'edit'",
        );
        assert!(plan.contains("idx_jobs_queue"), "{plan}");
        assert!(!plan.contains("SCAN jobs"), "{plan}");
    }

    /// 画面が読む終わっていない保存のジョブ：古い順に、アイテムの名前・向き・状態つき。終わったもの・ほかの種類・読めない入力は
    /// 数えない。アイテムの行がなくても（ジョブは中止できるよう）出す。
    #[test]
    fn pending_saves_lists_unfinished_jobs_with_item_titles() {
        use crate::db::test_conn;
        let conn = test_conn();
        crate::edit::testing::insert_item(&conn, 1, [1; 32]);
        conn.execute("UPDATE items SET title = 'long-60min' WHERE id = 1", [])
            .unwrap();
        let job = |kind: &str, state: &str, input: String| -> i64 {
            conn.query_row(
                "INSERT INTO jobs (kind, state, input_json, created_at) VALUES (?1, ?2, ?3, 1) RETURNING id",
                params![kind, state, input],
                |r| r.get(0),
            )
            .unwrap()
        };
        let input = |item: i64, action: serde_json::Value| {
            json!({ "v": 1, "itemId": item, "base": { "hash": "00".repeat(32), "version": 0 }, "action": action })
                .to_string()
        };
        let doc = json!({ "type": "overwrite", "doc": "00".repeat(32) });
        job("edit", "done", input(1, doc.clone()));
        job("edit", "canceled", input(1, doc.clone()));
        job("gc", "queued", input(1, doc.clone()));
        job("edit", "paused", "{}".into());
        assert_eq!(pending_saves(&conn).unwrap(), Vec::new());
        let running = job("edit", "running", input(1, doc));
        conn.execute(
            "UPDATE jobs SET progress = 0.5, message = '描いています' WHERE id = ?1",
            [running],
        )
        .unwrap();
        let save_as = job(
            "edit",
            "paused",
            input(
                1,
                json!({ "type": "saveAs", "doc": "00".repeat(32), "title": "夕方", "stem": "yu" }),
            ),
        );
        let revert = job(
            "edit",
            "queued",
            input(9, json!({ "type": "revert", "to": 0 })),
        );
        assert_eq!(
            pending_saves(&conn).unwrap(),
            vec![
                PendingSave {
                    job: running,
                    item_id: 1,
                    item_title: Some("long-60min".into()),
                    mode: PendingSaveMode::Overwrite,
                    state: JobState::Running,
                    progress: Some(0.5),
                    message: Some("描いています".into()),
                },
                PendingSave {
                    job: save_as,
                    item_id: 1,
                    item_title: Some("long-60min".into()),
                    mode: PendingSaveMode::SaveAs {
                        title: "夕方".into()
                    },
                    state: JobState::Paused,
                    progress: None,
                    message: None,
                },
                PendingSave {
                    job: revert,
                    item_id: 9,
                    item_title: None,
                    mode: PendingSaveMode::Revert,
                    state: JobState::Queued,
                    progress: None,
                    message: None,
                },
            ]
        );
    }

    /// ジョブの入力の形（小さく、ルートのダイジェストだけ）。未知の項目は拒否する。
    #[test]
    fn job_input_round_trips() {
        let input = JobInput {
            v: 1,
            item_id: 12,
            base: BaseInput {
                hash: Digest([0xab; 32]),
                version: 3,
            },
            action: ActionInput::SaveAs {
                doc: Digest([1; 32]),
                title: "夕方".into(),
                stem: "夕方-2".into(),
            },
        };
        let text = serde_json::to_string(&input).unwrap();
        assert!(text.contains(r#""type":"saveAs""#), "{text}");
        assert!(text.contains(r#""itemId":12"#), "{text}");
        assert_eq!(serde_json::from_str::<JobInput>(&text).unwrap(), input);
        let revert: JobInput = serde_json::from_str(&format!(
            r#"{{"v":1,"itemId":1,"base":{{"hash":"{}","version":2}},"action":{{"type":"revert","to":0}}}}"#,
            "00".repeat(32)
        ))
        .unwrap();
        assert_eq!(revert.action, ActionInput::Revert { to: 0 });
        assert!(
            serde_json::from_str::<JobInput>(&text.replace("\"v\":1", "\"v\":1,\"x\":2")).is_err()
        );
    }
}
