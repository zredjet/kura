//! レシピの表（M14 段 3。`edit_recipes`。docs/data-model.md §4「一括加工（M14）」、docs/editing.md §4.3、ADR-190・192）。
//!
//! 文書は内容アドレスの部品（`store::put_doc`）、結び付けは `recipe::bindings_json` の正規の JSON で持つ。名前は重なってよく
//! （ADR-192 (2)）、並びは `pos`（プレイリストと同じ）。消すときはすぐ消す（ADR-192 (3)）。消す・内容を差し替えると古い文書の
//! 部品が孤立しうるので、GC の部品のフラグを置く（部品の片付けは `edit_recipes.doc_id` をルートに数える）。レシピは小さい表なので、
//! 一覧は表を走査する（プレイリストと同じ）。名前・説明は前後の空白を除いて NFC にし、エンジンの規則（`recipe::check_text`）で
//! 確認する。

use kura_engine::doc::{Graph, InputId, InputRole, Node, NodeId, PortRef};
use kura_engine::recipe::{
    Binding, MAX_NAME_BYTES, MlInputSlot, PreAnalysisStep, Recipe, RecipeKind, RecipeNote,
    SUPPORTED_ML_GENERATORS, bindings_from_json, bindings_json, check_text, ml_inputs_from_json,
    ml_inputs_json, pre_steps_from_json, pre_steps_json,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::json;

use super::{EngineRuntime, from_engine, gc, store};
use crate::db::Db;
use crate::text::nfc;
use crate::time::now_ms;
use crate::{CoreError, Result};

/// 一覧の 1 行（サイドバーの節・レシピの画面の見出し・エディタのプリセット一覧）。
#[derive(Debug, Clone, PartialEq)]
pub struct RecipeSummary {
    pub id: i64,
    pub name: String,
    pub description: String,
    pub kind: RecipeKind,
    /// 操作（ノード）の数。
    pub nodes: i64,
    /// 文書の順の操作 ID 列（エディタのプリセット種別判定・操作列プレビュー用。M19 段 7）。
    pub ops: Vec<String>,
    /// 結び付けの数。
    pub bindings: i64,
    /// 記号 ML 入力スロット（`schema: 2`。なければ空）。
    pub ml_inputs: Vec<MlInputSlot>,
    /// 事前解析ステップ（`schema: 2`。なければ空）。
    pub pre_steps: Vec<PreAnalysisStep>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// 1 件のレシピ（文書と結び付けを読んだもの）。
#[derive(Debug, Clone, PartialEq)]
pub struct StoredRecipe {
    pub id: i64,
    pub recipe: Recipe,
    /// 今のバージョンでない操作のノードのフラグ（旧バージョン・移すバージョン・退役したバージョン。docs/editing.md §8.4）。
    pub notes: Vec<RecipeNote>,
    /// 今の Kura では適用できない理由（未対応の操作・新しすぎるバージョンなど。あれば適用する画面は拒否する。書き出しと消すことはできる）。
    pub problem: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

fn kind_str(kind: RecipeKind) -> &'static str {
    match kind {
        RecipeKind::Each => "each",
        RecipeKind::Merge => "merge",
    }
}

fn kind_of(s: &str) -> Result<RecipeKind> {
    match s {
        "each" => Ok(RecipeKind::Each),
        "merge" => Ok(RecipeKind::Merge),
        other => Err(CoreError::Invalid(format!(
            "レシピの種類 {other} は未対応です"
        ))),
    }
}

/// 名前・説明を整えて確認する（前後の空白を除き NFC にする。名前 1〜256 バイト・説明 4,096 バイトまで、制御文字なし）。
pub fn normalize(name: &str, description: &str) -> Result<(String, String)> {
    let (name, description) = (nfc(name.trim()), nfc(description.trim()));
    check_text(&name, &description)
        .map_err(|e| from_engine("レシピの名前・説明が正しくありません", e))?;
    Ok((name, description))
}

/// 複製の名前「{名前} のコピー」（256 バイトに収まるよう、元の名前を文字の切れ目で詰める）。
pub fn copy_name(name: &str) -> String {
    const SUFFIX: &str = " のコピー";
    let room = MAX_NAME_BYTES.saturating_sub(SUFFIX.len());
    let mut end = name.len().min(room);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{SUFFIX}", name[..end].trim_end())
}

/// レシピの一覧（並びの順）。操作の列は `edit_edges`（主キー `(parent_id, ord)`）＋`edit_objects`（`rowid`）を
/// 1 クエリで結合し、`BLOB` の `body` を `CAST(o.body AS TEXT)` してから `$.op` を取り出す（N+1 なし）。
pub fn list(conn: &Connection) -> Result<Vec<RecipeSummary>> {
    let mut stmt = conn.prepare_cached(
        "SELECT r.id, r.name, r.description, r.kind, json_array_length(r.bindings),
                r.ml_inputs, r.pre_steps, r.created_at, r.updated_at,
                (SELECT count(*) FROM edit_edges e WHERE e.parent_id = r.doc_id)
           FROM edit_recipes r ORDER BY r.pos, r.id",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, i64>(4)?,
            r.get::<_, Option<String>>(5)?,
            r.get::<_, Option<String>>(6)?,
            r.get::<_, i64>(7)?,
            r.get::<_, i64>(8)?,
            r.get::<_, i64>(9)?,
        ))
    })?;
    let mut out = Vec::new();
    let mut index = std::collections::BTreeMap::new();
    for row in rows {
        let (
            id,
            name,
            description,
            kind,
            bindings,
            ml_inputs_raw,
            pre_steps_raw,
            created_at,
            updated_at,
            nodes,
        ) = row?;
        index.insert(id, out.len());
        out.push(RecipeSummary {
            id,
            name,
            description,
            kind: kind_of(&kind)?,
            nodes,
            ops: Vec::new(),
            bindings,
            ml_inputs: parse_ml_inputs(ml_inputs_raw.as_deref())?,
            pre_steps: parse_pre_steps(pre_steps_raw.as_deref())?,
            created_at,
            updated_at,
        });
    }
    if !out.is_empty() {
        let mut op_stmt = conn.prepare_cached(
            "SELECT r.id, json_extract(CAST(o.body AS TEXT), '$.op')
               FROM edit_recipes r
               CROSS JOIN edit_edges e ON e.parent_id = r.doc_id
               JOIN edit_objects o ON o.id = e.child_id
              ORDER BY r.pos, r.id, e.ord",
        )?;
        let op_rows = op_stmt.query_map([], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?))
        })?;
        for row in op_rows {
            let (id, op) = row?;
            if let (Some(&pos), Some(op)) = (index.get(&id), op)
                && let Some(summary) = out.get_mut(pos)
            {
                summary.ops.push(op);
            }
        }
    }
    Ok(out)
}

/// 行（名前・説明・種類・文書・結び付け・ML 入力・事前解析・日時）。
struct Row {
    name: String,
    description: String,
    kind: RecipeKind,
    doc_id: i64,
    bindings: String,
    ml_inputs: Option<String>,
    pre_steps: Option<String>,
    created_at: i64,
    updated_at: i64,
}

fn row(conn: &Connection, id: i64) -> Result<Row> {
    let found = conn
        .prepare_cached(
            "SELECT name, description, kind, doc_id, bindings, ml_inputs, pre_steps, created_at, updated_at
               FROM edit_recipes WHERE id = ?1",
        )?
        .query_row([id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, Option<String>>(6)?,
                r.get::<_, i64>(7)?,
                r.get::<_, i64>(8)?,
            ))
        })
        .optional()?;
    let (name, description, kind, doc_id, bindings, ml_inputs, pre_steps, created_at, updated_at) =
        found.ok_or_else(|| CoreError::NotFound(format!("レシピ {id}")))?;
    Ok(Row {
        name,
        description,
        kind: kind_of(&kind)?,
        doc_id,
        bindings,
        ml_inputs,
        pre_steps,
        created_at,
        updated_at,
    })
}

fn parse_ml_inputs(raw: Option<&str>) -> Result<Vec<MlInputSlot>> {
    match raw {
        None | Some("") => Ok(Vec::new()),
        Some(s) => ml_inputs_from_json(s.as_bytes())
            .map_err(|e| from_engine("レシピの ML 入力スロットを読めません", e)),
    }
}

fn parse_pre_steps(raw: Option<&str>) -> Result<Vec<PreAnalysisStep>> {
    match raw {
        None | Some("") => Ok(Vec::new()),
        Some(s) => pre_steps_from_json(s.as_bytes())
            .map_err(|e| from_engine("レシピの事前解析ステップを読めません", e)),
    }
}

fn ml_inputs_text(list: &[MlInputSlot]) -> Result<Option<String>> {
    if list.is_empty() {
        return Ok(None);
    }
    let bytes =
        ml_inputs_json(list).map_err(|e| from_engine("レシピの ML 入力スロットを書けません", e))?;
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|e| CoreError::Invalid(format!("ML 入力スロットが UTF-8 ではありません: {e}")))
}

fn pre_steps_text(list: &[PreAnalysisStep]) -> Result<Option<String>> {
    if list.is_empty() {
        return Ok(None);
    }
    let bytes =
        pre_steps_json(list).map_err(|e| from_engine("レシピの事前解析ステップを書けません", e))?;
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|e| CoreError::Invalid(format!("事前解析ステップが UTF-8 ではありません: {e}")))
}

/// レシピ `id` が、読んだとき（`stored`・文書のルート `doc`）から変わっていないか（一括を投入するトランザクションの中で照合する。読んで
/// から投入するまでに差し替え・消す・名前を変えると偽か NotFound）。
pub(crate) fn unchanged(
    conn: &Connection,
    id: i64,
    stored: &StoredRecipe,
    doc: &kura_engine::Digest,
) -> Result<bool> {
    let now = row(conn, id)?;
    if now.kind != stored.recipe.kind || now.name != stored.recipe.name {
        return Ok(false);
    }
    if doc_root(conn, id)? != *doc {
        return Ok(false);
    }
    let bindings = bindings_from_json(now.bindings.as_bytes())
        .map_err(|e| from_engine("レシピの結び付けを読めません", e))?;
    if bindings != stored.recipe.bindings {
        return Ok(false);
    }
    let ml_inputs = parse_ml_inputs(now.ml_inputs.as_deref())?;
    if ml_inputs != stored.recipe.ml_inputs {
        return Ok(false);
    }
    let pre_steps = parse_pre_steps(now.pre_steps.as_deref())?;
    Ok(pre_steps == stored.recipe.pre_steps)
}

/// レシピの文書のルートのダイジェスト（一括のジョブの入力にコピーする）。
pub fn doc_root(conn: &Connection, id: i64) -> Result<kura_engine::Digest> {
    let digest: Vec<u8> = conn
        .prepare_cached(
            "SELECT o.digest FROM edit_recipes r JOIN edit_objects o ON o.id = r.doc_id WHERE r.id = ?1",
        )?
        .query_row([id], |r| r.get(0))
        .optional()?
        .ok_or_else(|| CoreError::NotFound(format!("レシピ {id}")))?;
    let digest: [u8; 32] = digest.try_into().map_err(|_| {
        CoreError::Invalid(format!("レシピ {id} の文書のダイジェストが壊れています"))
    })?;
    Ok(kura_engine::Digest(digest))
}

/// 1 件を読む（文書は今のスキーマへ移して読み、適用する前の確認 `check_recipe` のフラグか理由を付ける）。文書は登録表を見ずに
/// 読むので、この Kura の未対応の操作・新しすぎるバージョンを含むレシピ（新しい Kura で作って古い Kura で開いた）も読めて、理由
/// （`problem`）が付く（書き出しと消すことはできる）。
pub fn get(db: &Db, runtime: &EngineRuntime, id: i64) -> Result<StoredRecipe> {
    let (row, bytes) = db.read(|c| {
        let row = row(c, id)?;
        let bytes = store::load_doc_bytes(c, row.doc_id)?;
        Ok((row, bytes))
    })?;
    let graph =
        kura_engine::doc::load(&bytes).map_err(|e| from_engine("レシピの文書を読めません", e))?;
    let bindings = bindings_from_json(row.bindings.as_bytes())
        .map_err(|e| from_engine("レシピの結び付けを読めません", e))?;
    let ml_inputs = parse_ml_inputs(row.ml_inputs.as_deref())?;
    let pre_steps = parse_pre_steps(row.pre_steps.as_deref())?;
    let recipe = Recipe {
        name: row.name,
        description: row.description,
        kind: row.kind,
        graph,
        bindings,
        ml_inputs,
        pre_steps,
    };
    let (notes, problem) = match runtime.preview(|e| e.check_recipe(&recipe)) {
        Ok(notes) => (notes, None),
        Err(e) => (Vec::new(), Some(e.to_string())),
    };
    Ok(StoredRecipe {
        id,
        recipe,
        notes,
        problem,
        created_at: row.created_at,
        updated_at: row.updated_at,
    })
}

/// 結び付けの正規の JSON（DB の列）。
fn bindings_text(bindings: &[Binding]) -> Result<String> {
    let bytes =
        bindings_json(bindings).map_err(|e| from_engine("レシピの結び付けを書けません", e))?;
    String::from_utf8(bytes)
        .map_err(|e| CoreError::Invalid(format!("結び付けが UTF-8 ではありません: {e}")))
}

/// 文書を部品で置き、ルートの行の ID を返す。
fn put_graph(tx: &Connection, graph: &Graph, now: i64) -> Result<i64> {
    let parts = kura_engine::doc_parts::split(graph)
        .map_err(|e| from_engine("レシピの文書を部品に分けられません", e))?;
    store::put_doc(tx, &parts, now)
}

/// 確認したレシピを末尾に足し、ID を返す（呼び出し側のトランザクションの中で）。名前・説明は確認済みのもの。
pub fn insert(tx: &Connection, recipe: &Recipe, now: i64) -> Result<i64> {
    let doc_id = put_graph(tx, &recipe.graph, now)?;
    let bindings = bindings_text(&recipe.bindings)?;
    let ml_inputs = ml_inputs_text(&recipe.ml_inputs)?;
    let pre_steps = pre_steps_text(&recipe.pre_steps)?;
    tx.prepare_cached(
        "INSERT INTO edit_recipes (name, description, kind, doc_id, bindings, ml_inputs, pre_steps, pos, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, (SELECT coalesce(max(pos), 0) + 1 FROM edit_recipes), ?8, ?8)",
    )?
    .execute(params![
        recipe.name,
        recipe.description,
        kind_str(recipe.kind),
        doc_id,
        bindings,
        ml_inputs,
        pre_steps,
        now
    ])?;
    Ok(tx.last_insert_rowid())
}

/// エディタの文書から選んだもの（レシピとして保存…・見本で編集の保存）。
#[derive(Debug, Clone)]
pub struct EditorPick<'a> {
    /// エディタのヘッドの文書。
    pub graph: &'a Graph,
    /// 含めるノード（`graph` のノードの ID）。外したノードは、その入力 0 に付け替える。
    pub keep: &'a [NodeId],
    /// 出力の形式を含めるか（偽なら「元と同じ」）。
    pub with_format: bool,
    /// 結び付け（`graph` のノードで指す。レシピのノードの ID に付け直す）。
    pub bindings: Vec<Binding>,
    /// 事前解析ステップ（音声レシピの無音自動トリムなど。M32a）。
    pub pre_steps: Vec<PreAnalysisStep>,
}

/// 固定素材ハッシュが `edit_ml_assets` に由来行を持つ場合、対応生成器と `params_json` を返す。
/// - 同一ハッシュが複数生成器から登録されている場合（曖昧な帰属）はエラーで拒否する。
/// - `params_json` が画像固有の配置パラメータ（`canvas` / `offset` など非空オブジェクト）を含む場合は再現不能のため拒否する。
fn lookup_ml_asset_meta(
    conn: &Connection,
    hash: &[u8; 32],
) -> Result<Option<(String, serde_json::Value)>> {
    let mut stmt = conn.prepare_cached(
        "SELECT DISTINCT a.generator, a.params_json
           FROM blobs b
           JOIN edit_ml_assets a ON a.blob_id = b.id
          WHERE b.hash = ?1
          ORDER BY a.generator, a.params_json",
    )?;
    let rows: Vec<(String, String)> = stmt
        .query_map([&hash[..]], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    if rows.is_empty() {
        return Ok(None);
    }
    // 曖昧な帰属検査は SUPPORTED_ML_GENERATORS フィルタより前に実行する（M4：
    // coreml.sam2/1 と vision.foreground/1 等が同一 PNG を共有した場合のすり替わり防止）
    let all_generators: std::collections::BTreeSet<&str> =
        rows.iter().map(|(g, _)| g.as_str()).collect();
    if all_generators.len() > 1 {
        return Err(CoreError::Invalid(format!(
            "このマスク画像は複数の ML 生成器（{}）で共有されており、レシピへ一意に保存できません",
            all_generators.into_iter().collect::<Vec<_>>().join(" / ")
        )));
    }
    let supported: Vec<(String, String)> = rows
        .into_iter()
        .filter(|(g, _)| SUPPORTED_ML_GENERATORS.contains(&g.as_str()))
        .collect();
    if supported.is_empty() {
        return Ok(None);
    }
    let mut parsed: Vec<(String, serde_json::Value)> = Vec::with_capacity(supported.len());
    for (generator, params_raw) in supported {
        let params_val: serde_json::Value = serde_json::from_str(&params_raw)
            .map_err(|e| CoreError::Invalid(format!("ML 生成パラメータを読めません: {e}")))?;
        let Some(obj) = params_val.as_object() else {
            return Err(CoreError::Invalid(
                "ML 生成パラメータが JSON オブジェクトではありません".into(),
            ));
        };
        let normalized = if obj.is_empty() {
            serde_json::json!({})
        } else if generator == "coreml.birefnet/1"
            && crate::ml_worker::birefnet::parse_portable_birefnet_params(&params_val).is_some()
        {
            // `coreml.birefnet/1` の全画面マスク（`{"modelSha256":"<64-hex>"}`）はモデル更新後も
            // 再利用できるよう複数行比較の前にポータブルな `"{}"` へ正規化する（配置レイヤーは拒否維持）。
            serde_json::json!({})
        } else {
            return Err(CoreError::Invalid(
                "画像固有の配置パラメータ（オフセットや固定キャンバス寸法）を持つ ML マスクはレシピに保存できません"
                    .into(),
            ));
        };
        parsed.push((generator, normalized));
    }
    let (generator, params_json) = &parsed[0];
    if parsed.iter().any(|(_, p)| p != params_json) {
        return Err(CoreError::Invalid(
            "このマスク画像は異なる生成パラメータで共有されており、レシピへ一意に保存できません"
                .into(),
        ));
    }
    Ok(Some((generator.clone(), params_json.clone())))
}

/// `ml_remove_background` が生成する `image.blank(color=[0,0,0,0]) + layer.blend(blank, src, mask_chain)` パターンを、
/// 任意の画像寸法で劣化なく動作する `mask_chain → mask.refine(invert:true) → mask.erase(src, mask, opacity=1.0)` へ書き換える。
/// 数学的等価性が保証される有効かつ `opacity == 1.0` のノードのみ受理し、`opacity < 1.0` や無効ノードは拒否する。
/// 戻り値は書き換え後の `(graph, keep)`。
fn rewrite_ml_background_cutouts(
    graph: &Graph,
    keep: &[NodeId],
    ml_input_ids: &std::collections::BTreeSet<InputId>,
) -> Result<(Graph, Vec<NodeId>)> {
    if ml_input_ids.is_empty() {
        return Ok((graph.clone(), keep.to_vec()));
    }
    let mut g = graph.clone();
    let mut next_keep = keep.to_vec();
    let mut next_id = g.next_id;
    let by_id: std::collections::BTreeMap<NodeId, Node> =
        g.nodes.iter().map(|n| (n.id, n.clone())).collect();
    let mut consumer_counts: std::collections::BTreeMap<NodeId, usize> =
        std::collections::BTreeMap::new();
    for n in &g.nodes {
        for p in &n.inputs {
            if let PortRef::Node { id } = *p {
                *consumer_counts.entry(id).or_insert(0) += 1;
            }
        }
    }
    for o in &g.outputs {
        if let PortRef::Node { id } = o.from {
            *consumer_counts.entry(id).or_insert(0) += 1;
        }
    }
    let mask_reaches_ml = |start: PortRef| -> bool {
        let mut stack = vec![start];
        let mut seen = std::collections::BTreeSet::new();
        while let Some(port) = stack.pop() {
            match port {
                PortRef::Input { id } => {
                    if ml_input_ids.contains(&id) {
                        return true;
                    }
                }
                PortRef::Node { id } => {
                    if seen.insert(id)
                        && let Some(n) = by_id.get(&id)
                    {
                        for &inp in &n.inputs {
                            stack.push(inp);
                        }
                    }
                }
            }
        }
        false
    };
    let mut replacements: Vec<(NodeId, NodeId, Vec<Node>)> = Vec::new();
    let mut refine_flips: std::collections::BTreeMap<NodeId, bool> =
        std::collections::BTreeMap::new();
    for node in &g.nodes {
        if !next_keep.contains(&node.id) || node.op != "layer.blend" || node.inputs.len() != 3 {
            continue;
        }
        let PortRef::Node { id: blank_id } = node.inputs[0] else {
            continue;
        };
        let Some(blank) = by_id.get(&blank_id) else {
            continue;
        };
        if blank.op != "image.blank" || !blank.inputs.is_empty() {
            continue;
        }
        let is_transparent_blank = blank
            .params
            .get("color")
            .and_then(|v| v.as_array())
            .is_some_and(|arr| arr.len() == 4 && arr.iter().all(|x| x.as_u64() == Some(0)));
        if !is_transparent_blank {
            continue;
        }
        let mask_port = node.inputs[2];
        if !mask_reaches_ml(mask_port) {
            continue;
        }
        let mode_normal = node
            .params
            .get("mode")
            .and_then(|v| v.as_str())
            .unwrap_or("normal")
            == "normal";
        let comp_over = node
            .params
            .get("composite")
            .and_then(|v| v.as_str())
            .unwrap_or("over")
            == "over";
        let zero_offset = node.params.get("offset").is_none_or(|v| {
            v.get("x").and_then(|x| x.as_i64()).unwrap_or(0) == 0
                && v.get("y").and_then(|y| y.as_i64()).unwrap_or(0) == 0
        });
        if !mode_normal || !comp_over || !zero_offset {
            return Err(CoreError::Invalid(
                "ブレンドモードが通常以外・合成が over 以外・オフセット非ゼロの背景削除レイヤーはレシピに保存できません"
                    .into(),
            ));
        }
        let opacity = node
            .params
            .get("opacity")
            .and_then(|v| v.as_f64())
            .unwrap_or(1.0);
        if !node.enabled {
            return Err(CoreError::Invalid(
                "無効化された背景削除レイヤーはレシピに保存できません（有効にするかチェックを外してください）"
                    .into(),
            ));
        }
        if (opacity - 1.0).abs() > f64::EPSILON {
            return Err(CoreError::Invalid(
                "不透明度が 100% 未満の背景削除レイヤーはレシピに保存できません（100% にするかチェックを外してください）"
                    .into(),
            ));
        }
        // 既存の排他的・有効な `mask.refine` が直下にある場合は新規ノードを足さず `invert` を折り畳み、
        // 適用後のエディタが単一 ML ルート（鮮度検知・マスク再生成）をそのまま認識できるようにする。
        let foldable_refine = match mask_port {
            PortRef::Node { id } => by_id.get(&id).filter(|rn| {
                rn.op == "mask.refine"
                    && rn.enabled
                    && rn.inputs.len() == 1
                    && rn.params.is_object()
                    && consumer_counts.get(&id).copied().unwrap_or(0) == 1
                    && next_keep.contains(&id)
                    && !refine_flips.contains_key(&id)
            }),
            PortRef::Input { .. } => None,
        };
        if let Some(rn) = foldable_refine {
            let Some(erase_id) = next_id
                .checked_add(0)
                .filter(|&v| v < kura_engine::doc::MAX_USER_NODE_ID)
                .map(NodeId)
            else {
                continue;
            };
            next_id += 1;
            let old_invert = rn
                .params
                .get("invert")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            refine_flips.insert(rn.id, !old_invert);
            let erase_node = Node {
                id: erase_id,
                op: "mask.erase".into(),
                v: 1,
                params: json!({ "opacity": 1.0 }),
                inputs: vec![node.inputs[1], mask_port],
                seed: node.seed,
                enabled: true,
                meta: None,
            };
            replacements.push((node.id, erase_id, vec![erase_node]));
        } else {
            let Some(invert_id) = next_id
                .checked_add(0)
                .filter(|&v| v < kura_engine::doc::MAX_USER_NODE_ID)
                .map(NodeId)
            else {
                continue;
            };
            let Some(erase_id) = next_id
                .checked_add(1)
                .filter(|&v| v < kura_engine::doc::MAX_USER_NODE_ID)
                .map(NodeId)
            else {
                continue;
            };
            next_id += 2;
            let invert_node = Node {
                id: invert_id,
                op: "mask.refine".into(),
                v: 1,
                params: json!({ "morph": 0, "feather": 0.0, "invert": true }),
                inputs: vec![mask_port],
                seed: 0,
                enabled: true,
                meta: None,
            };
            let erase_node = Node {
                id: erase_id,
                op: "mask.erase".into(),
                v: 1,
                params: json!({ "opacity": 1.0 }),
                inputs: vec![node.inputs[1], PortRef::Node { id: invert_id }],
                seed: node.seed,
                enabled: true,
                meta: None,
            };
            replacements.push((node.id, erase_id, vec![invert_node, erase_node]));
        }
    }
    if replacements.is_empty() {
        return Ok((graph.clone(), keep.to_vec()));
    }
    let mut port_remap = std::collections::BTreeMap::new();
    let mut old_ids = std::collections::BTreeSet::new();
    let mut new_nodes = Vec::new();
    for mut n in g.nodes.drain(..) {
        if let Some((_, erase_id, added)) = replacements.iter().find(|(old, _, _)| *old == n.id) {
            port_remap.insert(n.id, *erase_id);
            old_ids.insert(n.id);
            new_nodes.extend(added.iter().cloned());
        } else {
            if let Some(&new_invert) = refine_flips.get(&n.id)
                && let Some(obj) = n.params.as_object_mut()
            {
                obj.insert("invert".into(), json!(new_invert));
            }
            new_nodes.push(n);
        }
    }
    for n in &mut new_nodes {
        for p in &mut n.inputs {
            if let PortRef::Node { id } = *p
                && let Some(&to) = port_remap.get(&id)
            {
                *p = PortRef::Node { id: to };
            }
        }
    }
    for out in &mut g.outputs {
        if let PortRef::Node { id } = out.from
            && let Some(&to) = port_remap.get(&id)
        {
            out.from = PortRef::Node { id: to };
        }
    }
    g.nodes = new_nodes;
    g.next_id = next_id;
    next_keep.retain(|id| !old_ids.contains(id));
    for (_, _, added) in &replacements {
        for n in added {
            next_keep.push(n.id);
        }
    }
    Ok((g, next_keep))
}

type MlReplacementList = (
    Vec<(InputId, MlInputSlot)>,
    std::collections::BTreeSet<InputId>,
);

/// `keep` で保持するノードから直接参照される `edit_ml_assets` 由来固定素材入力のみを、
/// 一意な記号 [`MlInputSlot`] 置換表へ自動抽出する（未チェックの配置・曖昧 ML レイヤーで保存全体を失敗させない。M32a）。
fn extract_ml_replacements(db: &Db, graph: &Graph, keep: &[NodeId]) -> Result<MlReplacementList> {
    let keep_set: std::collections::BTreeSet<NodeId> = keep.iter().copied().collect();
    let referenced_inputs: std::collections::BTreeSet<InputId> = graph
        .nodes
        .iter()
        .filter(|n| keep_set.contains(&n.id))
        .flat_map(|n| n.inputs.iter())
        .filter_map(|p| match *p {
            PortRef::Input { id } => Some(id),
            PortRef::Node { .. } => None,
        })
        .collect();
    let mut replacements = Vec::new();
    let mut ids = std::collections::BTreeSet::new();
    let mut used_names = std::collections::BTreeSet::new();
    db.read(|c| {
        for slot in &graph.inputs {
            if !referenced_inputs.contains(&slot.id) {
                continue;
            }
            let InputRole::Fixed { hash } = slot.role else {
                continue;
            };
            let Some((generator, params_json)) = lookup_ml_asset_meta(c, &hash.0)? else {
                continue;
            };
            let base = match generator.as_str() {
                "vision.foreground/1" => "subject_mask",
                "vision.person/1" => "person_mask",
                _ => "ml_mask",
            };
            let mut name = base.to_string();
            let mut n = 2usize;
            while !used_names.insert(name.clone()) {
                name = format!("{base}_{n}");
                n += 1;
            }
            replacements.push((
                slot.id,
                MlInputSlot {
                    slot: name,
                    generator,
                    params_json,
                    decode: slot.decode.clone(),
                },
            ));
            ids.insert(slot.id);
        }
        Ok(())
    })?;
    Ok((replacements, ids))
}

/// エディタの文書から作るレシピ（`Recipe::from_doc_with_extensions`）。適用する前と同じ確認（`check_recipe`）を通す。
fn from_editor(
    db: &Db,
    runtime: &EngineRuntime,
    name: String,
    description: String,
    pick: EditorPick<'_>,
) -> Result<Recipe> {
    let (ml_replacements, ml_ids) = extract_ml_replacements(db, pick.graph, pick.keep)?;
    let (rewritten_graph, rewritten_keep) =
        rewrite_ml_background_cutouts(pick.graph, pick.keep, &ml_ids)?;
    let recipe = Recipe::from_doc_with_extensions(
        name,
        description,
        &rewritten_graph,
        &|n| rewritten_keep.contains(&n.id),
        pick.with_format,
        pick.bindings,
        &ml_replacements,
        pick.pre_steps,
    )
    .map_err(|e| from_engine("レシピにできません", e))?;
    runtime
        .preview(|e| e.check_recipe(&recipe))
        .map_err(|e| from_engine("レシピにできません", e))?;
    Ok(recipe)
}

/// エディタの文書からレシピを作り、ID を返す（段 7 の「レシピとして保存…」）。
pub fn create_from_editor(
    db: &Db,
    runtime: &EngineRuntime,
    name: &str,
    description: &str,
    pick: EditorPick<'_>,
) -> Result<i64> {
    let (name, description) = normalize(name, description)?;
    let recipe = from_editor(db, runtime, name, description, pick)?;
    db.write(move |tx| insert(tx, &recipe, now_ms()))
}

/// レシピ `id` の内容（文書・結び付け・ML 入力・事前解析）を、エディタの文書から作り直して差し替える（ID・名前・説明・並びはそのまま。段 7 の
/// 見本で編集）。動いている一括はジョブの入力のコピーを使うので変わらない。古い文書の部品が孤立しうるので、GC の部品のフラグを置く。
pub fn replace_from_editor(
    db: &Db,
    runtime: &EngineRuntime,
    id: i64,
    pick: EditorPick<'_>,
) -> Result<()> {
    let row = db.read(|c| row(c, id))?;
    let recipe = from_editor(db, runtime, row.name, row.description, pick)?;
    db.write(move |tx| {
        let now = now_ms();
        let doc_id = put_graph(tx, &recipe.graph, now)?;
        let bindings = bindings_text(&recipe.bindings)?;
        let ml_inputs = ml_inputs_text(&recipe.ml_inputs)?;
        let pre_steps = pre_steps_text(&recipe.pre_steps)?;
        let n = tx
            .prepare_cached(
                "UPDATE edit_recipes
                    SET kind = ?2, doc_id = ?3, bindings = ?4, ml_inputs = ?5, pre_steps = ?6, updated_at = ?7
                  WHERE id = ?1",
            )?
            .execute(params![
                id,
                kind_str(recipe.kind),
                doc_id,
                bindings,
                ml_inputs,
                pre_steps,
                now
            ])?;
        if n != 1 {
            return Err(CoreError::NotFound(format!("レシピ {id}")));
        }
        gc::mark_parts(tx)
    })
}

/// 名前を変える。
pub fn rename(db: &Db, id: i64, name: &str) -> Result<()> {
    let name = name.to_string();
    db.write(move |tx| {
        let row = row(tx, id)?;
        let (name, _) = normalize(&name, &row.description)?;
        tx.prepare_cached("UPDATE edit_recipes SET name = ?2, updated_at = ?3 WHERE id = ?1")?
            .execute(params![id, name, now_ms()])?;
        Ok(())
    })
}

/// 説明を変える（空でよい）。
pub fn describe(db: &Db, id: i64, description: &str) -> Result<()> {
    let description = description.to_string();
    db.write(move |tx| {
        let row = row(tx, id)?;
        let (_, description) = normalize(&row.name, &description)?;
        tx.prepare_cached(
            "UPDATE edit_recipes SET description = ?2, updated_at = ?3 WHERE id = ?1",
        )?
        .execute(params![id, description, now_ms()])?;
        Ok(())
    })
}

/// 並びを変える（`ids` の順にする。含まれないものは後ろに今の順で。プレイリストと同じ）。
pub fn reorder(tx: &Connection, ids: &[i64]) -> Result<()> {
    let mut order: Vec<i64> = Vec::with_capacity(ids.len());
    for id in ids {
        if !order.contains(id) {
            order.push(*id);
        }
    }
    for recipe in list(tx)? {
        if !order.contains(&recipe.id) {
            order.push(recipe.id);
        }
    }
    let mut stmt = tx.prepare_cached("UPDATE edit_recipes SET pos = ?2 WHERE id = ?1")?;
    for (i, id) in order.iter().enumerate() {
        stmt.execute(params![id, (i + 1) as f64])?;
    }
    Ok(())
}

/// 元 `id` のすぐ後ろの並びの値（元と次の中間。間が詰まっていれば、先に 1, 2, … に振り直す）。
fn pos_after(tx: &Connection, id: i64) -> Result<f64> {
    let around = |tx: &Connection| -> Result<(f64, Option<f64>)> {
        let pos: f64 = tx
            .prepare_cached("SELECT pos FROM edit_recipes WHERE id = ?1")?
            .query_row([id], |r| r.get(0))?;
        let next: Option<f64> = tx
            .prepare_cached("SELECT min(pos) FROM edit_recipes WHERE pos > ?1")?
            .query_row([pos], |r| r.get(0))?;
        Ok((pos, next))
    };
    let mid = |(pos, next): (f64, Option<f64>)| next.map_or(pos + 1.0, |n| (pos + n) / 2.0);
    let fits =
        |(pos, next): (f64, Option<f64>), new: f64| new > pos && next.is_none_or(|n| new < n);
    let found = around(tx)?;
    if fits(found, mid(found)) {
        return Ok(mid(found));
    }
    // 同じ間に何度も入れて中間が取れなくなった：今の順のまま振り直す
    reorder(tx, &[])?;
    let found = around(tx)?;
    Ok(mid(found))
}

/// 複製し、新しい ID を返す（名前は「{名前} のコピー」、元のすぐ後ろに並べる。文書の部品は共有する）。
pub fn duplicate(tx: &Connection, id: i64, now: i64) -> Result<i64> {
    let row = row(tx, id)?;
    let new_pos = pos_after(tx, id)?;
    tx.prepare_cached(
        "INSERT INTO edit_recipes (name, description, kind, doc_id, bindings, ml_inputs, pre_steps, pos, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9)",
    )?
    .execute(params![
        copy_name(&row.name),
        row.description,
        kind_str(row.kind),
        row.doc_id,
        row.bindings,
        row.ml_inputs,
        row.pre_steps,
        new_pos,
        now
    ])?;
    Ok(tx.last_insert_rowid())
}

/// すぐ消す（ADR-192 (3)）。文書の部品が孤立しうるので、GC の部品のフラグを置く。
pub fn delete(tx: &Connection, id: i64) -> Result<()> {
    let n = tx
        .prepare_cached("DELETE FROM edit_recipes WHERE id = ?1")?
        .execute([id])?;
    if n != 1 {
        return Err(CoreError::NotFound(format!("レシピ {id}")));
    }
    gc::mark_parts(tx)
}

/// `.kurarecipe` のバイト列（正規の JSON）。
pub fn export(db: &Db, runtime: &EngineRuntime, id: i64) -> Result<Vec<u8>> {
    let stored = get(db, runtime, id)?;
    stored
        .recipe
        .to_file()
        .map_err(|e| from_engine("レシピを書き出せません", e))
}

/// `.kurarecipe` のバイト列 `raw` を読んで足し、(ID, 旧バージョンのフラグ) を返す。未対応の操作・新しすぎるバージョン・壊れたファイルは拒否する
/// （`Engine::load_recipe`。読めたものだけを末尾に足す）。名前・説明も足す前に整える。
pub fn import(db: &Db, runtime: &EngineRuntime, raw: &[u8]) -> Result<(i64, Vec<RecipeNote>)> {
    let loaded = runtime
        .preview(|e| e.load_recipe(raw))
        .map_err(|e| from_engine("レシピを読み込めません", e))?;
    let (name, description) = normalize(&loaded.recipe.name, &loaded.recipe.description)?;
    let recipe = Recipe {
        name,
        description,
        ..loaded.recipe
    };
    let id = db.write(move |tx| insert(tx, &recipe, now_ms()))?;
    Ok((id, loaded.notes))
}

#[cfg(test)]
mod tests {
    use kura_engine::recipe::{SettingKey, Source};
    use serde_json::json;

    use super::*;
    use crate::edit::gc::{Scope, parts_marked, sweep_parts};
    use crate::edit::save_tests::{Env, doc, flip};

    fn runtime(env: &Env) -> std::sync::Arc<EngineRuntime> {
        env.engine.runtime().unwrap().clone()
    }

    /// 反転 2 つと格子の設定の文書（エディタのヘッドの形）。
    fn editor_doc() -> Graph {
        let mut g = doc(&[flip("vertical"), flip("horizontal")], None);
        g.push_linear("meta.set_grid", 1, json!({ "grid": null }), 0)
            .unwrap();
        g
    }

    fn create(env: &Env, name: &str, keep: &[u32]) -> i64 {
        let g = editor_doc();
        let keep: Vec<NodeId> = keep.iter().map(|n| NodeId(*n)).collect();
        create_from_editor(
            env.lib.db(),
            &runtime(env),
            name,
            "",
            EditorPick {
                graph: &g,
                keep: &keep,
                with_format: false,
                bindings: Vec::new(),
                pre_steps: Vec::new(),
            },
        )
        .unwrap()
    }

    fn names(env: &Env) -> Vec<String> {
        env.lib
            .db()
            .read(list)
            .unwrap()
            .into_iter()
            .map(|r| r.name)
            .collect()
    }

    /// エディタの文書から作ると、含めたノードだけのレシピになり（ID は 1, 2, … に付け直し、結び付けも付け直す）、一覧と 1 件で
    /// 同じものを読める。名前・説明は整えて持つ。
    #[test]
    fn a_recipe_made_from_the_editor_round_trips() {
        let env = Env::new();
        let g = editor_doc();
        let binding = Binding {
            node: NodeId(3),
            param: "grid".into(),
            part: None,
            from: Source::Setting {
                key: SettingKey::Grid,
            },
        };
        let keep = [NodeId(1), NodeId(3)];
        let id = create_from_editor(
            env.lib.db(),
            &runtime(&env),
            "  反転して格子  ",
            "説明\n2 行目 ",
            EditorPick {
                graph: &g,
                keep: &keep,
                with_format: false,
                bindings: vec![binding.clone()],
                pre_steps: Vec::new(),
            },
        )
        .unwrap();
        let rows = env.lib.db().read(list).unwrap();
        assert_eq!(rows.len(), 1);
        let r = &rows[0];
        assert_eq!(
            (
                r.id,
                r.name.as_str(),
                r.description.as_str(),
                r.kind,
                r.nodes,
                r.bindings
            ),
            (id, "反転して格子", "説明\n2 行目", RecipeKind::Each, 2, 1)
        );
        let stored = get(env.lib.db(), &runtime(&env), id).unwrap();
        assert_eq!(stored.problem, None);
        assert!(stored.notes.is_empty());
        let ops: Vec<(&str, u32)> = stored
            .recipe
            .graph
            .nodes
            .iter()
            .map(|n| (n.op.as_str(), n.id.0))
            .collect();
        assert_eq!(ops, [("image.flip", 1), ("meta.set_grid", 2)]);
        assert_eq!(
            stored.recipe.bindings,
            vec![Binding {
                node: NodeId(2),
                ..binding
            }]
        );
        // 一覧の問い合わせは、部品の辺を主キーで引く（レシピの表は小さいので走査してよい）
        let plan = env
            .lib
            .db()
            .read(|c| {
                Ok(crate::db::query_plan(
                    c,
                    "SELECT r.id, (SELECT count(*) FROM edit_edges e WHERE e.parent_id = r.doc_id)
                       FROM edit_recipes r ORDER BY r.pos, r.id",
                ))
            })
            .unwrap();
        assert!(!plan.contains("SCAN e"), "{plan}");
    }

    /// 名前と説明は整えて確認する：前後の空白を除き NFC にする。空の名前・制御文字・長すぎるものは Invalid。名前は重なってよい。
    #[test]
    fn names_are_normalized_and_checked() {
        let env = Env::new();
        let id = create(&env, "レシピ", &[1]);
        rename(env.lib.db(), id, " \u{304b}\u{3099}く ").unwrap();
        describe(env.lib.db(), id, "  メモ  ").unwrap();
        let r = &env.lib.db().read(list).unwrap()[0];
        assert_eq!((r.name.as_str(), r.description.as_str()), ("がく", "メモ"));
        for bad in ["", "   ", "a\u{7}b", &"あ".repeat(86)] {
            let e = rename(env.lib.db(), id, bad).unwrap_err();
            assert!(matches!(e, CoreError::Invalid(_)), "{bad:?}: {e:?}");
        }
        let e = describe(env.lib.db(), id, &"x".repeat(4097)).unwrap_err();
        assert!(matches!(e, CoreError::Invalid(_)), "{e:?}");
        create(&env, "がく", &[1]);
        assert_eq!(names(&env), ["がく", "がく"]);
        assert!(matches!(
            rename(env.lib.db(), 999, "x").unwrap_err(),
            CoreError::NotFound(_)
        ));
    }

    /// 複製は「{名前} のコピー」を元のすぐ後ろに並べ（長い名前は文字の切れ目で詰める）、並べ替えは渡した順に、残りは今の順で後ろ。
    #[test]
    fn duplicates_and_reorders() {
        let env = Env::new();
        let a = create(&env, "A", &[1]);
        let b = create(&env, "B", &[2]);
        let c = create(&env, "C", &[1, 2]);
        let a2 = env.lib.db().write(move |tx| duplicate(tx, a, 5)).unwrap();
        assert_eq!(names(&env), ["A", "A のコピー", "B", "C"]);
        let c2 = env.lib.db().write(move |tx| duplicate(tx, c, 5)).unwrap();
        assert_eq!(names(&env), ["A", "A のコピー", "B", "C", "C のコピー"]);
        env.lib
            .db()
            .write(move |tx| reorder(tx, &[c2, b, c2]))
            .unwrap();
        assert_eq!(names(&env), ["C のコピー", "B", "A", "A のコピー", "C"]);
        let _ = a2;
        let long = "あ".repeat(85);
        let copied = copy_name(&long);
        assert!(copied.len() <= MAX_NAME_BYTES, "{}", copied.len());
        assert!(copied.ends_with(" のコピー"));
        assert!(copied.starts_with("あ"));
    }

    /// 消すと行が消え、GC の部品のフラグが付き、部品の片付けがレシピだけの部品を消す（複製と共有する部品は、複製を消すまで残る）。
    #[test]
    fn deleting_marks_parts_and_sweeps_them() {
        let env = Env::new();
        let a = create(&env, "A", &[1, 3]);
        let copy = env.lib.db().write(move |tx| duplicate(tx, a, 5)).unwrap();
        let objects = |env: &Env| env.count("SELECT count(*) FROM edit_objects");
        let before = objects(&env);
        assert!(before > 0);
        env.lib.db().write(move |tx| delete(tx, a)).unwrap();
        assert!(env.lib.db().read(parts_marked).unwrap());
        let removed = env
            .lib
            .db()
            .write(|tx| sweep_parts(tx, Scope::All, &[]))
            .unwrap();
        assert_eq!(removed, 0, "複製が同じ文書を指している");
        env.lib.db().write(move |tx| delete(tx, copy)).unwrap();
        env.lib
            .db()
            .write(|tx| sweep_parts(tx, Scope::All, &[]))
            .unwrap();
        assert_eq!(objects(&env), 0);
        assert!(matches!(
            env.lib.db().write(move |tx| delete(tx, a)).unwrap_err(),
            CoreError::NotFound(_)
        ));
    }

    /// 書き出したものを読み込むと同じレシピになる（名前は重なってよい）。壊れたファイル・未対応の操作は拒否し、何も足さない。
    #[test]
    fn export_and_import_round_trip() {
        let env = Env::new();
        let rt = runtime(&env);
        let a = create(&env, "書き出す", &[1, 2, 3]);
        let bytes = export(env.lib.db(), &rt, a).unwrap();
        let (b, notes) = import(env.lib.db(), &rt, &bytes).unwrap();
        assert!(notes.is_empty());
        let (ra, rb) = (
            get(env.lib.db(), &rt, a).unwrap(),
            get(env.lib.db(), &rt, b).unwrap(),
        );
        assert_eq!(ra.recipe, rb.recipe);
        assert_eq!(names(&env), ["書き出す", "書き出す"]);
        for broken in [
            b"not json".to_vec(),
            String::from_utf8(bytes.clone())
                .unwrap()
                .replace("image.flip", "image.nothing")
                .into_bytes(),
        ] {
            assert!(import(env.lib.db(), &rt, &broken).is_err());
        }
        assert_eq!(env.lib.db().read(list).unwrap().len(), 2);
    }

    /// 内容を差し替えると、ID・名前・説明・並びはそのままで文書と結び付けが変わり、古い文書の部品に GC のフラグが付く。
    #[test]
    fn replacing_keeps_the_identity() {
        let env = Env::new();
        let rt = runtime(&env);
        let a = create(&env, "A", &[1]);
        create(&env, "B", &[1]);
        describe(env.lib.db(), a, "説明").unwrap();
        env.lib
            .db()
            .write(|tx| crate::settings::set(tx, crate::edit::gc::PARTS_KEY, &false))
            .unwrap();
        let g = editor_doc();
        let keep = [NodeId(2), NodeId(3)];
        let grid = Binding {
            node: NodeId(3),
            param: "grid".into(),
            part: None,
            from: Source::Setting {
                key: SettingKey::Grid,
            },
        };
        replace_from_editor(
            env.lib.db(),
            &rt,
            a,
            EditorPick {
                graph: &g,
                keep: &keep,
                with_format: false,
                bindings: vec![grid.clone()],
                pre_steps: Vec::new(),
            },
        )
        .unwrap();
        let stored = get(env.lib.db(), &rt, a).unwrap();
        assert_eq!(
            (
                stored.recipe.name.as_str(),
                stored.recipe.description.as_str()
            ),
            ("A", "説明")
        );
        let ops: Vec<&str> = stored
            .recipe
            .graph
            .nodes
            .iter()
            .map(|n| n.op.as_str())
            .collect();
        assert_eq!(ops, ["image.flip", "meta.set_grid"]);
        // 結び付けもレシピのノード（付け直した 2）で差し替わる
        assert_eq!(
            stored.recipe.bindings,
            vec![Binding {
                node: NodeId(2),
                ..grid
            }]
        );
        assert_eq!(names(&env), ["A", "B"]);
        assert!(env.lib.db().read(parts_marked).unwrap());
        assert!(matches!(
            replace_from_editor(
                env.lib.db(),
                &rt,
                999,
                EditorPick {
                    graph: &g,
                    keep: &keep,
                    with_format: false,
                    bindings: Vec::new(),
                    pre_steps: Vec::new(),
                },
            )
            .unwrap_err(),
            CoreError::NotFound(_)
        ));
    }

    /// この Kura の未対応の操作を含むレシピ（新しい Kura で作って古い Kura で開いた形）も、1 件は読めて理由が付き、書き出せる。
    #[test]
    fn a_recipe_with_an_unknown_op_reads_with_a_problem() {
        let env = Env::new();
        let rt = runtime(&env);
        let mut g = Graph::new_single();
        g.push_linear("image.future", 1, json!({}), 0).unwrap();
        let recipe = Recipe {
            name: "新しい".into(),
            description: String::new(),
            kind: RecipeKind::Each,
            graph: g,
            bindings: Vec::new(),
            ml_inputs: Vec::new(),
            pre_steps: Vec::new(),
        };
        let id = env
            .lib
            .db()
            .write(move |tx| insert(tx, &recipe, 1))
            .unwrap();
        let stored = get(env.lib.db(), &rt, id).unwrap();
        assert!(stored.problem.is_some(), "{stored:?}");
        assert_eq!(stored.recipe.graph.nodes[0].op, "image.future");
        let bytes = export(env.lib.db(), &rt, id).unwrap();
        assert!(String::from_utf8(bytes).unwrap().contains("image.future"));
        // この Kura では読み込めない（未対応の操作）
        assert!(import(env.lib.db(), &rt, &export(env.lib.db(), &rt, id).unwrap()).is_err());
    }

    /// 同じ元を何度複製しても、新しいコピーはいつも元のすぐ後ろに並ぶ（中間が取れなくなったら振り直す）。
    #[test]
    fn many_copies_stay_right_after_the_original() {
        let env = Env::new();
        let a = create(&env, "A", &[1]);
        create(&env, "B", &[1]);
        for k in 0..60 {
            let copy = env.lib.db().write(move |tx| duplicate(tx, a, 5)).unwrap();
            let rows = env.lib.db().read(list).unwrap();
            assert_eq!(rows[0].id, a, "{k}");
            assert_eq!(rows[1].id, copy, "{k}");
            assert_eq!(rows.last().unwrap().name, "B", "{k}");
        }
    }

    /// M19 段 7：`list()` が BLOB の `edit_objects.body` から `CAST(o.body AS TEXT)` で操作 ID 列を順序どおり抽出し、
    /// `EXPLAIN QUERY PLAN` で `edit_edges` 主キー・`edit_objects` rowid 索引を使うことを検証する。
    #[test]
    fn list_extracts_ordered_ops_from_blob_body_using_indexes() {
        let env = Env::new();
        let mut g = Graph::new_single();
        g.push_linear("adjust.exposure", 1, json!({ "ev": 0.5 }), 1)
            .unwrap();
        g.push_linear("adjust.tone", 1, json!({ "contrast": 10.0 }), 2)
            .unwrap();
        let recipe = Recipe {
            name: "順序テスト".into(),
            description: String::new(),
            kind: RecipeKind::Each,
            graph: g,
            bindings: Vec::new(),
            ml_inputs: Vec::new(),
            pre_steps: Vec::new(),
        };
        let id = env
            .lib
            .db()
            .write(move |tx| insert(tx, &recipe, 1))
            .unwrap();
        let rows = env.lib.db().read(list).unwrap();
        let row = rows.iter().find(|r| r.id == id).unwrap();
        assert_eq!(row.nodes, 2);
        assert_eq!(row.ops, vec!["adjust.exposure", "adjust.tone"]);

        let plan: Vec<String> = env
            .lib
            .db()
            .read(|conn| {
                let mut stmt = conn.prepare(
                    "EXPLAIN QUERY PLAN
                     SELECT r.id, json_extract(CAST(o.body AS TEXT), '$.op')
                       FROM edit_recipes r
                       CROSS JOIN edit_edges e ON e.parent_id = r.doc_id
                       JOIN edit_objects o ON o.id = e.child_id
                      ORDER BY r.pos, r.id, e.ord",
                )?;
                let mut out = Vec::new();
                for r in stmt.query_map([], |r| r.get::<_, String>(3))? {
                    out.push(r?);
                }
                Ok(out)
            })
            .unwrap();
        assert!(
            plan.iter()
                .any(|line| line.contains("SEARCH e USING PRIMARY KEY (parent_id=?)")),
            "edit_edges が主キー索引を使っていません: {plan:?}"
        );
        assert!(
            plan.iter()
                .any(|line| line.contains("SEARCH o USING INTEGER PRIMARY KEY (rowid=?)")),
            "edit_objects が rowid 索引を使っていません: {plan:?}"
        );
    }

    /// M32a：`ml_inputs` / `pre_steps` 付きレシピの CRUD・複製・書き出し／読み込み・差し替え・`unchanged` と、
    /// `ml_remove_background` の `image.blank + layer.blend` からの自動抽出・サイズ非依存書き換えを検証する。
    #[test]
    fn schema_v2_ml_and_pre_steps_round_trip_and_editor_extraction() {
        use kura_engine::doc::{FormatChoice, InputSlot};
        use kura_engine::recipe::PreAnalysisStep;

        use crate::edit::ml_assets::{NewMlAsset, register_png};

        let env = Env::new();
        let rt = runtime(&env);

        // 1. 1×1 Gray8 マスクを edit_ml_assets へ登録し、ml_remove_background と同じグラフを組み立てる
        let mask_png = {
            use kura_engine::NoMonitor;
            use kura_engine::codec::CodecSet;
            use kura_engine::value::{Image, ImageMeta, PixelFormat, Raster, Value};
            use std::sync::Arc;

            let px = Raster::from_rows(1, 1, PixelFormat::Gray8, None, &[255]).unwrap();
            let val = Value::Image(Arc::new(Image {
                px,
                meta: ImageMeta::default(),
            }));
            CodecSet::pinned()
                .encode_bytes(&val, "png", &json!({}), &NoMonitor)
                .unwrap()
                .0
        };
        let hit = register_png(
            &env.lib,
            &mask_png,
            &NewMlAsset {
                generator: "vision.foreground/1",
                params_json: "{}",
                input_digest: [0x11; 32],
                input_key: [0x22; 32],
                os_version: "macOS 26",
                compute_device: "Apple Vision",
            },
        )
        .unwrap();
        let mask_hash = kura_engine::Digest(hit.record.hash);
        drop(hit);

        let mut g = Graph::new_single();
        g.inputs.push(InputSlot {
            id: InputId(1),
            role: InputRole::Fixed { hash: mask_hash },
            decode: kura_engine::doc::DecodeOptions::default(),
        });
        let blank = NodeId(1);
        g.nodes.push(Node {
            id: blank,
            op: "image.blank".into(),
            v: 1,
            params: json!({ "width": 64, "height": 64, "color": [0, 0, 0, 0] }),
            inputs: Vec::new(),
            seed: 0,
            enabled: true,
            meta: None,
        });
        let refine = NodeId(2);
        g.nodes.push(Node {
            id: refine,
            op: "mask.refine".into(),
            v: 1,
            params: json!({ "morph": 0, "feather": 0.0, "invert": false }),
            inputs: vec![PortRef::Input { id: InputId(1) }],
            seed: 0,
            enabled: true,
            meta: None,
        });
        let blend = NodeId(3);
        g.nodes.push(Node {
            id: blend,
            op: "layer.blend".into(),
            v: 1,
            params: json!({ "mode": "normal", "composite": "over", "opacity": 1.0, "offset": { "x": 0, "y": 0 } }),
            inputs: vec![
                PortRef::Node { id: blank },
                PortRef::Input { id: InputId(0) },
                PortRef::Node { id: refine },
            ],
            seed: 0,
            enabled: true,
            meta: None,
        });
        g.next_id = 4;
        g.outputs[0].from = PortRef::Node { id: blend };
        g.outputs[0].format = FormatChoice::To {
            format: "png".into(),
            options: json!({}),
        };

        let ml_id = create_from_editor(
            env.lib.db(),
            &rt,
            "背景切り抜き",
            "ML 自動抽出",
            EditorPick {
                graph: &g,
                keep: &[blank, refine, blend],
                with_format: true,
                bindings: Vec::new(),
                pre_steps: Vec::new(),
            },
        )
        .unwrap();
        let stored = get(env.lib.db(), &rt, ml_id).unwrap();
        assert!(stored.problem.is_none());
        assert_eq!(stored.recipe.ml_inputs.len(), 1);
        assert_eq!(stored.recipe.ml_inputs[0].generator, "vision.foreground/1");
        assert!(
            stored
                .recipe
                .graph
                .nodes
                .iter()
                .all(|n| n.op != "image.blank" && n.op != "layer.blend"),
            "image.blank + layer.blend はサイズ非依存の mask.refine(invert)+mask.erase へ書き換わる"
        );
        assert!(
            stored
                .recipe
                .graph
                .nodes
                .iter()
                .any(|n| n.op == "mask.erase")
        );
        // list() / duplicate() / export() / import() / unchanged()
        let summaries = env.lib.db().read(list).unwrap();
        assert_eq!(summaries[0].ml_inputs.len(), 1);
        let root_digest = env.lib.db().read(|c| doc_root(c, ml_id)).unwrap();
        assert!(
            env.lib
                .db()
                .read(|c| unchanged(c, ml_id, &stored, &root_digest))
                .unwrap()
        );
        let dup_id = env
            .lib
            .db()
            .write(move |tx| duplicate(tx, ml_id, 99))
            .unwrap();
        let dup = get(env.lib.db(), &rt, dup_id).unwrap();
        assert_eq!(dup.recipe.ml_inputs, stored.recipe.ml_inputs);
        let exported = export(env.lib.db(), &rt, ml_id).unwrap();
        let exported_json: serde_json::Value = serde_json::from_slice(&exported).unwrap();
        assert_eq!(exported_json["schema"], json!(2));
        let (imported_id, _) = import(env.lib.db(), &rt, &exported).unwrap();
        let imported = get(env.lib.db(), &rt, imported_id).unwrap();
        assert_eq!(imported.recipe.ml_inputs, stored.recipe.ml_inputs);

        // 2. pre_steps 付き音声レシピの CRUD・差し替え・unchanged 変化検知
        let mut ag = Graph::new_single();
        ag.push_linear(
            "audio.normalize",
            1,
            json!({ "target": -14.0, "peakLimit": null }),
            0,
        )
        .unwrap();
        ag.outputs[0].format = FormatChoice::To {
            format: "ogg".into(),
            options: json!({ "quality": 5 }),
        };
        let pre = vec![PreAnalysisStep::AudioTrimSilence {
            threshold_db: -60.0,
            min_silence_ms: 100,
            pad_ms: 10,
        }];
        let audio_id = create_from_editor(
            env.lib.db(),
            &rt,
            "無音トリム正規化",
            "",
            EditorPick {
                graph: &ag,
                keep: &[NodeId(1)],
                with_format: true,
                bindings: Vec::new(),
                pre_steps: pre.clone(),
            },
        )
        .unwrap();
        let audio_stored = get(env.lib.db(), &rt, audio_id).unwrap();
        let audio_root = env.lib.db().read(|c| doc_root(c, audio_id)).unwrap();
        assert_eq!(audio_stored.recipe.pre_steps, pre);
        assert!(
            env.lib
                .db()
                .read(|c| unchanged(c, audio_id, &audio_stored, &audio_root))
                .unwrap()
        );
        // pre_steps を外して差し替えると unchanged() は false になる
        replace_from_editor(
            env.lib.db(),
            &rt,
            audio_id,
            EditorPick {
                graph: &ag,
                keep: &[NodeId(1)],
                with_format: true,
                bindings: Vec::new(),
                pre_steps: Vec::new(),
            },
        )
        .unwrap();
        assert!(
            !env.lib
                .db()
                .read(|c| unchanged(c, audio_id, &audio_stored, &audio_root))
                .unwrap()
        );
        // 拡張なしへ戻したレシピの書き出しは schema: 1 互換に戻る
        let plain_bytes = export(env.lib.db(), &rt, audio_id).unwrap();
        let plain_json: serde_json::Value = serde_json::from_slice(&plain_bytes).unwrap();
        assert_eq!(plain_json["schema"], json!(1));
        assert!(plain_json.get("preSteps").is_none());
    }

    /// M32a tri-review #5・#6：背景削除書き換えは `enabled == true && opacity == 1.0` 限定、
    /// 画像固有 `params_json`・複数生成器ハッシュ衝突は明示エラーで拒否する。
    #[test]
    fn ml_extraction_rejects_partial_opacity_disabled_params_and_ambiguous_generators() {
        use kura_engine::doc::{FormatChoice, InputSlot};

        use crate::edit::ml_assets::{NewMlAsset, register_png};

        let env = Env::new();
        let rt = runtime(&env);
        let mask_png = {
            use kura_engine::NoMonitor;
            use kura_engine::codec::CodecSet;
            use kura_engine::value::{Image, ImageMeta, PixelFormat, Raster, Value};
            use std::sync::Arc;

            let px = Raster::from_rows(1, 1, PixelFormat::Gray8, None, &[255]).unwrap();
            let val = Value::Image(Arc::new(Image {
                px,
                meta: ImageMeta::default(),
            }));
            CodecSet::pinned()
                .encode_bytes(&val, "png", &json!({}), &NoMonitor)
                .unwrap()
                .0
        };
        let hit = register_png(
            &env.lib,
            &mask_png,
            &NewMlAsset {
                generator: "vision.foreground/1",
                params_json: "{}",
                input_digest: [0x31; 32],
                input_key: [0x32; 32],
                os_version: "macOS 26",
                compute_device: "Apple Vision",
            },
        )
        .unwrap();
        let mask_hash = kura_engine::Digest(hit.record.hash);
        drop(hit);

        let build_cutout = |opacity: f64, enabled: bool| {
            let mut g = Graph::new_single();
            g.inputs.push(InputSlot {
                id: InputId(1),
                role: InputRole::Fixed { hash: mask_hash },
                decode: kura_engine::doc::DecodeOptions::default(),
            });
            g.nodes.push(Node {
                id: NodeId(1),
                op: "image.blank".into(),
                v: 1,
                params: json!({ "width": 64, "height": 64, "color": [0, 0, 0, 0] }),
                inputs: Vec::new(),
                seed: 0,
                enabled: true,
                meta: None,
            });
            g.nodes.push(Node {
                id: NodeId(2),
                op: "layer.blend".into(),
                v: 1,
                params: json!({ "mode": "normal", "composite": "over", "opacity": opacity, "offset": { "x": 0, "y": 0 } }),
                inputs: vec![
                    PortRef::Node { id: NodeId(1) },
                    PortRef::Input { id: InputId(0) },
                    PortRef::Input { id: InputId(1) },
                ],
                seed: 0,
                enabled,
                meta: None,
            });
            g.next_id = 3;
            g.outputs[0].from = PortRef::Node { id: NodeId(2) };
            g.outputs[0].format = FormatChoice::To {
                format: "png".into(),
                options: json!({}),
            };
            g
        };

        // 1. opacity < 1.0 は拒否
        let g_half = build_cutout(0.5, true);
        assert!(
            create_from_editor(
                env.lib.db(),
                &rt,
                "半透明",
                "",
                EditorPick {
                    graph: &g_half,
                    keep: &[NodeId(1), NodeId(2)],
                    with_format: true,
                    bindings: Vec::new(),
                    pre_steps: Vec::new(),
                },
            )
            .is_err()
        );

        // 2. enabled == false は拒否
        let g_off = build_cutout(1.0, false);
        assert!(
            create_from_editor(
                env.lib.db(),
                &rt,
                "無効",
                "",
                EditorPick {
                    graph: &g_off,
                    keep: &[NodeId(1), NodeId(2)],
                    with_format: true,
                    bindings: Vec::new(),
                    pre_steps: Vec::new(),
                },
            )
            .is_err()
        );

        // 3. 同一 PNG ハッシュを別生成器（vision.person/1）でも登録 → 曖昧なので拒否
        let _hit2 = register_png(
            &env.lib,
            &mask_png,
            &NewMlAsset {
                generator: "vision.person/1",
                params_json: "{}",
                input_digest: [0x33; 32],
                input_key: [0x34; 32],
                os_version: "macOS 26",
                compute_device: "Apple Vision",
            },
        )
        .unwrap();
        let g_ok = build_cutout(1.0, true);
        assert!(
            create_from_editor(
                env.lib.db(),
                &rt,
                "曖昧生成器",
                "",
                EditorPick {
                    graph: &g_ok,
                    keep: &[NodeId(1), NodeId(2)],
                    with_format: true,
                    bindings: Vec::new(),
                    pre_steps: Vec::new(),
                },
            )
            .is_err()
        );

        // 4. 非空 params_json を持つ ML アセットは画像固有パラメータとして拒否
        let mask_png2 = {
            use kura_engine::NoMonitor;
            use kura_engine::codec::CodecSet;
            use kura_engine::value::{Image, ImageMeta, PixelFormat, Raster, Value};
            use std::sync::Arc;

            let px = Raster::from_rows(1, 1, PixelFormat::Gray8, None, &[200]).unwrap();
            let val = Value::Image(Arc::new(Image {
                px,
                meta: ImageMeta::default(),
            }));
            CodecSet::pinned()
                .encode_bytes(&val, "png", &json!({}), &NoMonitor)
                .unwrap()
                .0
        };
        let hit3 = register_png(
            &env.lib,
            &mask_png2,
            &NewMlAsset {
                generator: "vision.foreground/1",
                params_json: r#"{"offset":[12,34]}"#,
                input_digest: [0x35; 32],
                input_key: [0x36; 32],
                os_version: "macOS 26",
                compute_device: "Apple Vision",
            },
        )
        .unwrap();
        let mask_hash3 = kura_engine::Digest(hit3.record.hash);
        drop(hit3);
        let mut g_param = Graph::new_single();
        g_param.inputs.push(InputSlot {
            id: InputId(1),
            role: InputRole::Fixed { hash: mask_hash3 },
            decode: kura_engine::doc::DecodeOptions::default(),
        });
        g_param.nodes.push(Node {
            id: NodeId(1),
            op: "mask.erase".into(),
            v: 1,
            params: json!({ "opacity": 1.0 }),
            inputs: vec![
                PortRef::Input { id: InputId(0) },
                PortRef::Input { id: InputId(1) },
            ],
            seed: 0,
            enabled: true,
            meta: None,
        });
        g_param.next_id = 2;
        g_param.outputs[0].from = PortRef::Node { id: NodeId(1) };
        assert!(
            create_from_editor(
                env.lib.db(),
                &rt,
                "固有引数",
                "",
                EditorPick {
                    graph: &g_param,
                    keep: &[NodeId(1)],
                    with_format: true,
                    bindings: Vec::new(),
                    pre_steps: Vec::new(),
                },
            )
            .is_err()
        );

        // H3: 未チェックの配置 ML レイヤー（非空 params_json）が文書内にあっても、
        //     keep = &[exposure_id] だけを選べばエラーにならず schema: 1 レシピとして成功すること
        let exp_id = NodeId(2);
        let mut g_mixed = g_param.clone();
        g_mixed.nodes.push(Node {
            id: exp_id,
            op: "adjust.exposure".into(),
            v: 1,
            params: json!({ "ev": 0.5 }),
            inputs: vec![PortRef::Node { id: NodeId(1) }],
            seed: 0,
            enabled: true,
            meta: None,
        });
        g_mixed.next_id = 3;
        g_mixed.outputs[0].from = PortRef::Node { id: exp_id };
        let exp_recipe_id = create_from_editor(
            env.lib.db(),
            &rt,
            "露出のみ",
            "",
            EditorPick {
                graph: &g_mixed,
                keep: &[exp_id],
                with_format: true,
                bindings: Vec::new(),
                pre_steps: Vec::new(),
            },
        )
        .unwrap();
        let exp_stored = get(env.lib.db(), &rt, exp_recipe_id).unwrap();
        assert!(exp_stored.recipe.ml_inputs.is_empty());
        assert_eq!(exp_stored.recipe.graph.nodes.len(), 1);
        assert_eq!(exp_stored.recipe.graph.nodes[0].op, "adjust.exposure");

        // L4: 背景削除 layer.blend が非 normal モードまたは非ゼロ offset を持つ場合は拒否すること
        let mask_png3 = {
            use kura_engine::NoMonitor;
            use kura_engine::codec::CodecSet;
            use kura_engine::value::{Image, ImageMeta, PixelFormat, Raster, Value};
            use std::sync::Arc;

            let px = Raster::from_rows(1, 1, PixelFormat::Gray8, None, &[180]).unwrap();
            let val = Value::Image(Arc::new(Image {
                px,
                meta: ImageMeta::default(),
            }));
            CodecSet::pinned()
                .encode_bytes(&val, "png", &json!({}), &NoMonitor)
                .unwrap()
                .0
        };
        let hit4 = register_png(
            &env.lib,
            &mask_png3,
            &NewMlAsset {
                generator: "vision.foreground/1",
                params_json: "{}",
                input_digest: [0x37; 32],
                input_key: [0x38; 32],
                os_version: "macOS 26",
                compute_device: "Apple Vision",
            },
        )
        .unwrap();
        let mask_hash4 = kura_engine::Digest(hit4.record.hash);
        drop(hit4);
        for bad_params in [
            json!({ "mode": "multiply", "composite": "over", "opacity": 1.0, "offset": { "x": 0, "y": 0 } }),
            json!({ "mode": "normal", "composite": "over", "opacity": 1.0, "offset": { "x": 4, "y": 0 } }),
        ] {
            let mut g_bad = Graph::new_single();
            g_bad.inputs.push(InputSlot {
                id: InputId(1),
                role: InputRole::Fixed { hash: mask_hash4 },
                decode: kura_engine::doc::DecodeOptions::default(),
            });
            g_bad.nodes.push(Node {
                id: NodeId(1),
                op: "image.blank".into(),
                v: 1,
                params: json!({ "width": 64, "height": 64, "color": [0, 0, 0, 0] }),
                inputs: Vec::new(),
                seed: 0,
                enabled: true,
                meta: None,
            });
            g_bad.nodes.push(Node {
                id: NodeId(2),
                op: "layer.blend".into(),
                v: 1,
                params: bad_params,
                inputs: vec![
                    PortRef::Node { id: NodeId(1) },
                    PortRef::Input { id: InputId(0) },
                    PortRef::Input { id: InputId(1) },
                ],
                seed: 0,
                enabled: true,
                meta: None,
            });
            g_bad.next_id = 3;
            g_bad.outputs[0].from = PortRef::Node { id: NodeId(2) };
            assert!(
                create_from_editor(
                    env.lib.db(),
                    &rt,
                    "不正ブレンド",
                    "",
                    EditorPick {
                        graph: &g_bad,
                        keep: &[NodeId(1), NodeId(2)],
                        with_format: true,
                        bindings: Vec::new(),
                        pre_steps: Vec::new(),
                    },
                )
                .is_err()
            );
        }
    }
}
