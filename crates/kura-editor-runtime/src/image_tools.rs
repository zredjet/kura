//! 画像エディタの段 7 バックエンド機能（M19 段 7。docs/editing.md §19.7）：
//!
//! - B1 比較表示（[`compare_view`]）：通常表示・`EditSession` と完全に分離した読み取り専用経路。
//! - B3 ホワイトバランス［グレー点スポイト］（[`white_balance_pick_step`]）：ノード入力を等倍サンプルし線形光逆算で 1 操作反映。
//! - B4 傾き・回転［水平を提案］（[`detect_horizon`]）：段 5 粗いレベル描画 → 中立灰合成 RGBX8 → ロック解放後に OS 非依存トレイトで検出。
//! - B5 プリセット適用（[`apply_preset_step`]）：`doc::compose_at(..., KeepBase)`＋既存 `Edit::Replace`（1 回の Undo）。
//! - B6 ノード形式遷移・逆写像可否（[`build_node_infos`]）：`Plan::spine_space_chain` からエンジン正本で導出。

use std::collections::BTreeMap;
use std::time::Instant;

use kura_engine::doc::{
    ComposeOutput, DecodeOptions, Graph, InputId, InputRole, NodeId, OutputId, PortRef,
};
use kura_engine::geom::IRect;
use kura_engine::imaging::convert::for_each_rgba8_key;
use kura_engine::imaging::linear::tables as linear_tables;
use kura_engine::imaging::pixels::{is_16, read_rgba};
use kura_engine::mapping::{SpaceMap, TimeMap};
use kura_engine::ops::adjust::white_balance::solve_gray_point;
use kura_engine::ops::image::rotate::{RotateParams, inverse_point as rotate_inverse_point};
use kura_engine::recipe::{BindError, RecipeKind, SettingKey, Source as BindSource};
use kura_engine::render::SpaceLink;
use kura_engine::render::area::SpoitAt;
use kura_engine::render::cache::FingerprintedInput;
use kura_engine::render::estimate::{EstimateSpec, Source};
use kura_engine::render::view::ViewRequest;
use kura_engine::session::{CommitMode, Edit, ParamsView, Snapshot};
use kura_engine::shape::Fullness;
use kura_engine::{EngineError, Monitor, Plan, Shape};
use serde_json::json;

use super::histogram::{
    CoarseTarget, SeamLastGuard, admit_err, compile_port_plan, plan_inputs, port_shape,
    render_coarse_whole_min_short,
};
use super::source;
use super::view::{
    ChangedTiles, CompareViewOutcome, ImageCompare, ImageCompareMapping, ImageCompareView,
    ImageNodeInfo, ImageViewport, display_color_space_with_working, fallback_name, format_name,
    frames_of, shape_size, view_area, view_level,
};
use super::{
    Editor, EditorEnv, EditorError, LoadedPrimary, Problem, ProblemCode, State, commit_doc_checked,
    editor_of, register_fixed_external, settle,
};
use kura_core::edit::{HorizonSuggestion, anchors};
use kura_core::library::hex;

/// 水平線検出で要求する粗いレベルの最小長辺（docs/editing.md §19.3・§19.7）。
const HORIZON_MIN_LONG_EDGE: u32 = 1_024;
/// 水平線検出（Vision `VNDetectHorizonRequest`）の最小辺長（`Horizon.swift` の 8 px 下限と揃える）。
const HORIZON_MIN_DIM: u32 = 8;
/// 水平線検出へ渡す RGBX8 バッファの最大辺長（レベル 0 フォールバック時も過大確保・16,384 px 超過を防ぐ）。
const HORIZON_MAX_EDGE: u32 = 2_048;
/// 水平線検出の非縮小読み出しで 1 回に読む行数（一時バッファの上限を抑える）。
const HORIZON_STRIP_ROWS: u32 = 64;

/// `Shape` の画素形式名（`gray8`・`indexed8` 等。音声は None）。
fn shape_format_name(shape: &Shape) -> Option<String> {
    let fmt = match *shape {
        Shape::Image { fmt, .. } | Shape::Frames { fmt, .. } => fmt,
        Shape::Audio { .. } | Shape::Font { .. } | Shape::Lut { .. } => return None,
    };
    serde_json::to_value(fmt)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
}

/// 1 つの空間リンクが、下流にあっても出力画素座標から入力座標へ厳密に逆写像できるか（C3）。
fn link_is_point_invertible(link: &SpaceLink) -> bool {
    if !link.enabled {
        return true;
    }
    // `sprite.split_grid` / `sprite.pack_grid` 等の Image ↔ Frames 変換は出力座標が単一入力座標に対応しない
    if link.input.kind() != link.output.kind() {
        return false;
    }
    // `image.trim_alpha`（PerFrame を含む）や内容依存トリミング済みフレーム列は推論時点で座標が確定しない
    if link.op == "image.trim_alpha" {
        return false;
    }
    if matches!(
        link.output,
        Shape::Frames {
            full: Fullness::Trimmed | Fullness::Unknown,
            ..
        }
    ) {
        return false;
    }
    if link.op == "image.rotate" {
        return matches!(
            (link.input, link.output),
            (
                Shape::Image {
                    w: kura_engine::Dim::Exact(_),
                    h: kura_engine::Dim::Exact(_),
                    ..
                },
                Shape::Image {
                    w: kura_engine::Dim::Exact(_),
                    h: kura_engine::Dim::Exact(_),
                    ..
                }
            )
        );
    }
    match &link.space {
        SpaceMap::Identity => true,
        SpaceMap::Affine { m, .. } => m.inverse().is_some(),
        SpaceMap::Scale { sx, sy, .. } => sx.num > 0 && sx.den > 0 && sy.num > 0 && sy.den > 0,
        SpaceMap::Unknown | SpaceMap::Reset => false,
    }
}

/// `layer.blend` ノードの `offset` が `(0, 0)` かを確認する（非ゼロ平行移動のある将来レイヤーは同一座標空間と見なさない）。
pub(super) fn blend_offset_is_zero(snap: &Snapshot, blend_id: NodeId) -> bool {
    let Some(n) = snap.nodes().find(|n| n.id == blend_id) else {
        return false;
    };
    let params = match n.params {
        ParamsView::Json(v) => v,
        ParamsView::Log { shell, .. } => shell,
    };
    serde_json::from_value::<kura_engine::ops::layer::blend::BlendParams>(params.clone())
        .is_ok_and(|p| p.offset == kura_engine::geom::IPoint { x: 0, y: 0 })
}

/// メインチェーンリンク `link` がマスク付き調整ダイヤモンド（`layer.blend(prev, op(prev), …)`、`offset == [0, 0]`、
/// かつ `op` が `SpaceMap::Identity`）なら、内包する `op` ノード ID を返す（M21 段 4。docs/editing.md §21.5）。
fn diamond_op_of_blend(plan: &Plan, snap: &Snapshot, link: &SpaceLink) -> Option<NodeId> {
    if link.op != "layer.blend" || !blend_offset_is_zero(snap, link.node) {
        return None;
    }
    let blend_ins = plan.node_inputs(link.node)?;
    let prev = *blend_ins.first()?;
    let PortRef::Node { id: op_id } = *blend_ins.get(1)? else {
        return None;
    };
    let op_ins = plan.node_inputs(op_id)?;
    if op_ins.first().copied() != Some(prev) {
        return None;
    }
    if !matches!(plan.node_maps(op_id), Some((SpaceMap::Identity, _))) {
        return None;
    }
    Some(op_id)
}

/// メインチェーン `links` 上で `node_id` 自身、または `node_id` を調整ブランチとして内包するマスク付きダイヤモンド `layer.blend` の位置を返す。
fn space_chain_position(
    plan: &Plan,
    snap: &Snapshot,
    links: &[SpaceLink],
    node_id: NodeId,
) -> Option<usize> {
    if let Some(pos) = links.iter().position(|l| l.node == node_id) {
        return Some(pos);
    }
    links
        .iter()
        .position(|l| diamond_op_of_blend(plan, snap, l) == Some(node_id))
}

/// B6：計画から出力につながる各ノード（およびマスク付き調整ダイヤモンド内の `op` ノード）の形式遷移・座標逆写像可否を導出する（入力 → 出力の順）。
pub(super) fn build_node_infos(
    plan: &Plan,
    snap: &Snapshot,
    output: OutputId,
) -> Vec<ImageNodeInfo> {
    let Some(links) = plan.spine_space_chain(output) else {
        return Vec::new();
    };
    let exact_dims = |shape: &Shape| match *shape {
        Shape::Image { w, h, .. } | Shape::Frames { w, h, .. } => match (w.exact(), h.exact()) {
            (Some(iw), Some(ih)) => (Some(iw), Some(ih)),
            _ => (None, None),
        },
        Shape::Audio { .. } | Shape::Font { .. } | Shape::Lut { .. } => (None, None),
    };
    let mut out = Vec::with_capacity(links.len());
    for (i, link) in links.iter().enumerate() {
        let mappable_from_output = links[i + 1..].iter().all(link_is_point_invertible);
        let (in_width, in_height) = exact_dims(&link.input);
        if let Some(op_id) = diamond_op_of_blend(plan, snap, link) {
            out.push(ImageNodeInfo {
                id: op_id,
                in_format: shape_format_name(&link.input),
                out_format: plan.node_shape(op_id).as_ref().and_then(shape_format_name),
                mappable_from_output,
                in_width,
                in_height,
            });
        }
        out.push(ImageNodeInfo {
            id: link.node,
            in_format: shape_format_name(&link.input),
            out_format: shape_format_name(&link.output),
            mappable_from_output,
            in_width,
            in_height,
        });
    }
    out
}

/// B1（C3）：比較対象（`Original` または `NodeInput(id)`）から最終出力までの軸平行アフィン順写像
/// `x_out = scale_x * x_cmp + offset_x`, `y_out = scale_y * y_cmp + offset_y` を合成する。
/// マスク付き調整ダイヤモンド内の `op` ノードもメインチェーン `layer.blend` と同一座標空間として透過的に扱う（M21 段 4）。
///
/// 下流に回転・反転・`image.trim_alpha`・`Image ↔ Frames` 変換・`Trimmed`/`Unknown` フレームが 1 つでもあれば `None`。
pub(super) fn compute_compare_mapping(
    plan: &Plan,
    snap: &Snapshot,
    output: OutputId,
    target: ImageCompare,
) -> Option<ImageCompareMapping> {
    let links = plan.spine_space_chain(output)?;
    let start = match target {
        ImageCompare::Original => 0,
        // `NodeInput(id)` は `id` の入力 0 を対象とするため、`id` 自身（ダイヤモンド内 `op` はその `blend`）も対象から出力までの変換に含まれる
        ImageCompare::NodeInput(node_id) => space_chain_position(plan, snap, &links, node_id)?,
    };
    let (mut sx, mut sy, mut ox, mut oy) = (1.0_f64, 1.0_f64, 0.0_f64, 0.0_f64);
    for link in &links[start..] {
        if !link.enabled {
            continue;
        }
        if link.input.kind() != link.output.kind() || link.op == "image.trim_alpha" {
            return None;
        }
        if matches!(
            link.output,
            Shape::Frames {
                full: Fullness::Trimmed | Fullness::Unknown,
                ..
            }
        ) {
            return None;
        }
        match &link.space {
            SpaceMap::Identity => {}
            SpaceMap::Affine { m, .. } => {
                // 軸平行・反転なし・回転なし（正の伸縮＋平行移動のみ）
                if m.a <= 0 || m.e <= 0 || m.b != 0 || m.d != 0 {
                    return None;
                }
                let fa = m.a as f64;
                let fe = m.e as f64;
                sx *= fa;
                ox = ox * fa + m.c as f64;
                sy *= fe;
                oy = oy * fe + m.f as f64;
            }
            SpaceMap::Scale { sx: rx, sy: ry, .. } => {
                if rx.num == 0 || rx.den == 0 || ry.num == 0 || ry.den == 0 {
                    return None;
                }
                let fx = rx.num as f64 / rx.den as f64;
                let fy = ry.num as f64 / ry.den as f64;
                sx *= fx;
                ox *= fx;
                sy *= fy;
                oy *= fy;
            }
            SpaceMap::Unknown | SpaceMap::Reset => return None,
        }
    }
    if !(sx.is_finite()
        && sy.is_finite()
        && ox.is_finite()
        && oy.is_finite()
        && sx > 0.0
        && sy > 0.0)
    {
        return None;
    }
    Some(ImageCompareMapping {
        scale_x: sx,
        scale_y: sy,
        offset_x: ox,
        offset_y: oy,
    })
}

/// 出力ビューポート矩形を比較対象の等倍座標へ逆写像する（軸平行アフィン対応があるときのみ）。
fn inverse_compare_rect(r: IRect, m: ImageCompareMapping) -> Option<IRect> {
    let x0 = ((r.x as f64 - m.offset_x) / m.scale_x).floor();
    let y0 = ((r.y as f64 - m.offset_y) / m.scale_y).floor();
    let x1 = (((r.x.saturating_add(i64::from(r.w))) as f64 - m.offset_x) / m.scale_x).ceil();
    let y1 = (((r.y.saturating_add(i64::from(r.h))) as f64 - m.offset_y) / m.scale_y).ceil();
    if !(x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite()) {
        return None;
    }
    let ix0 = x0 as i64;
    let iy0 = y0 as i64;
    let ix1 = x1 as i64;
    let iy1 = y1 as i64;
    let w = u32::try_from(ix1.saturating_sub(ix0).max(1)).ok()?;
    let h = u32::try_from(iy1.saturating_sub(iy0).max(1)).ok()?;
    Some(IRect::new(ix0, iy0, w, h))
}

/// 比較対象・ノード入力に対するフレーム番号の安全なクランプ（M4：`Image` は 0、`Frames` は範囲内）。
fn clamp_frame_for_shape(shape: &Shape, frame: u32) -> Result<u32, EditorError> {
    match *shape {
        Shape::Image { .. } => Ok(0),
        Shape::Frames { count, .. } => {
            let max = count.max();
            Ok(u32::try_from(u64::from(frame).min(max.saturating_sub(1))).unwrap_or(0))
        }
        Shape::Audio { .. } | Shape::Font { .. } | Shape::Lut { .. } => Err(EditorError::Invalid {
            message: "画像以外には使えません".into(),
            issues: Vec::new(),
        }),
    }
}

/// 展開済みレイヤー文書（`Primary` に `decode.layer.is_some()` を含む、またはメインチェーン起点が 0 入力 `image.blank`）か。
fn is_layered_original(snap: &Snapshot, plan: &Plan, output: OutputId) -> bool {
    if snap
        .inputs()
        .iter()
        .any(|s| s.role == InputRole::Primary && s.decode.layer.is_some())
    {
        return true;
    }
    plan.space_chain(output).is_none() && plan.spine_space_chain(output).is_some()
}

/// メインチェーン起点（展開済みレイヤー文書なら `canvas_blank`、通常文書なら先頭入力）の `(幅, 高さ)` を返す。
fn spine_root_size(plan: &Plan, output: OutputId) -> Option<(u64, u64)> {
    let links = plan.spine_space_chain(output)?;
    let root_shape = if let Some(first) = links.first() {
        first.input
    } else {
        plan.output_shapes()
            .into_iter()
            .find(|(id, _)| *id == output)
            .map(|(_, s)| s)?
    };
    Some(shape_size(&root_shape))
}

/// B1（C1・C2・M1・M22 段 3 M4）：独立した読み取り専用比較表示（`edit_compare_view` の本体）。
///
/// - `EditSession`・`st.view`・`Published.now/before`・`self.latest` を一切変更・supersede しない。
/// - 比較専用の `compare_latest` で古い比較要求だけを間引き、`SeamLastGuard` で通常表示の差分再縮小を保護する。
/// - 同じ `(key, level)` のパン時は `st.compare_view` を `prev` に渡して継ぎはぎ描画する（M1）。
/// - 展開済みレイヤー文書での `ImageCompare::Original` は、部分レイヤーやマスクではなく元ファイルを既定
///   `DecodeOptions::default()` で平坦デコードしたキャンバス全体画像（`primary_pool` にキャッシュ）を比較対象にする（M4）。
pub fn compare_view(
    env: &EditorEnv<'_>,
    session: &str,
    vp: &ImageViewport,
    target: ImageCompare,
) -> Result<CompareViewOutcome, EditorError> {
    let editor = editor_of(env, session)?;
    // 通常表示（`editor.latest`）は絶対に supersede せず、比較要求どうしだけ最新世代で間引く
    let ticket = editor.compare_latest.issue(editor.cancel.clone());
    editor.compare_latest.supersede(ticket.generation());
    let mut guard = editor.lock_state();
    let st = guard.as_mut().ok_or(EditorError::NoSession)?;
    if ticket.canceled() {
        return if editor.cancel.canceled() {
            Err(EditorError::Canceled)
        } else {
            Ok(CompareViewOutcome::Superseded)
        };
    }
    if st.plan_rev != st.session.rev() {
        return Ok(CompareViewOutcome::Failed(Problem {
            code: ProblemCode::Invalid,
            message: "今の文書の計画を作れません".into(),
            issues: Vec::new(),
        }));
    }
    let started = Instant::now();

    let use_flat_original = matches!(target, ImageCompare::Original)
        && is_layered_original(st.session.current(), &st.plan, st.output);

    let (compare_plan, flat_loaded) = if use_flat_original {
        let default_opts = DecodeOptions::default();
        let default_digest = match anchors::options_digest(&default_opts) {
            Ok(d) => d,
            Err(e) => {
                return Ok(CompareViewOutcome::Failed(EditorError::from(e).problem()));
            }
        };
        let cached = st.primary_pool.get(&default_digest).cloned();
        let loaded = if let Some(loaded) = cached {
            loaded
        } else {
            // ロック外でオンデマンド平坦デコードし、他操作・タイル配信をブロックしない
            let limits = editor.runtime.preview(|e| e.limits().clone());
            drop(guard);
            let anchor = match env
                .library
                .db()
                .read(|c| anchors::find(c, &editor.original_hash.0, &default_digest))
            {
                Ok(a) => a.map(|a| {
                    let path = env.library.layout().content_path(&a.hash, &a.ext);
                    (a, path)
                }),
                Err(e) => {
                    return Ok(CompareViewOutcome::Failed(EditorError::from(e).problem()));
                }
            };
            let read_res = source::read(&source::SourceCx {
                runtime: &editor.runtime,
                codecs: &editor.codecs,
                original: &editor.original_path,
                source: editor.original_hash,
                format: editor.original_format,
                opts: &default_opts,
                anchor,
                limits: &limits,
                mon: &ticket,
                shape: None,
                check_whole: false,
            });
            let read = match read_res {
                Ok(r) => r,
                Err(EditorError::Canceled) => {
                    return if editor.cancel.canceled() {
                        Err(EditorError::Canceled)
                    } else {
                        Ok(CompareViewOutcome::Superseded)
                    };
                }
                Err(e) => return Ok(CompareViewOutcome::Failed(e.problem())),
            };
            let sh = read.value.shape();
            let input =
                FingerprintedInput::decoded(read.value, editor.original_hash, &read.decoded);
            let fresh = LoadedPrimary { input, shape: sh };

            guard = editor.lock_state();
            let st = guard.as_mut().ok_or(EditorError::NoSession)?;
            if ticket.canceled() {
                return if editor.cancel.canceled() {
                    Err(EditorError::Canceled)
                } else {
                    Ok(CompareViewOutcome::Superseded)
                };
            }
            if st.plan_rev != st.session.rev() {
                return Ok(CompareViewOutcome::Failed(Problem {
                    code: ProblemCode::Invalid,
                    message: "今の文書の計画を作れません".into(),
                    issues: Vec::new(),
                }));
            }
            if !st.primary_pool.contains_key(&default_digest) {
                if let Err(e) = register_fixed_external(st, &editor.runtime, &fresh.input.value) {
                    return Ok(CompareViewOutcome::Failed(e.problem()));
                }
                st.primary_pool.insert(default_digest, fresh.clone());
            }
            st.primary_pool
                .get(&default_digest)
                .cloned()
                .unwrap_or(fresh)
        };
        let st = guard.as_mut().ok_or(EditorError::NoSession)?;
        let mut flat_g = Graph::new_single();
        flat_g.working_color_space = st.session.current().working_color_space();
        if let Some(o) = flat_g.outputs.first_mut() {
            o.id = st.output;
        }
        let flat_shapes = BTreeMap::from([(InputId(0), loaded.shape)]);
        let plan = match editor.runtime.preview(|e| e.compile(&flat_g, &flat_shapes)) {
            Ok(p) => p,
            Err(issues) => {
                return Ok(CompareViewOutcome::Failed(
                    EditorError::from_engine(
                        "比較の計画を作れません",
                        EngineError::Invalid(issues),
                    )
                    .problem(),
                ));
            }
        };
        (plan, Some(loaded))
    } else {
        let port = match target {
            ImageCompare::Original => PortRef::Input {
                id: st.plan.primary().unwrap_or(InputId(0)),
            },
            ImageCompare::NodeInput(node_id) => {
                let Some(p) = st
                    .plan
                    .node_inputs(node_id)
                    .and_then(|ins| ins.first().copied())
                else {
                    return Ok(CompareViewOutcome::Failed(Problem {
                        code: ProblemCode::Invalid,
                        message: format!("比較する操作（ノード {}）が見つかりません", node_id.0),
                        issues: Vec::new(),
                    }));
                };
                p
            }
        };
        let plan = match compile_port_plan(&editor, st, st.session.current(), port) {
            Ok(p) => p,
            Err(e) => {
                return Ok(CompareViewOutcome::Failed(
                    EditorError::from_engine("比較の計画を作れません", e).problem(),
                ));
            }
        };
        (plan, None)
    };
    let st = guard.as_mut().ok_or(EditorError::NoSession)?;
    let Some(cmp_full) = compare_plan
        .output_shapes()
        .into_iter()
        .find(|(id, _)| *id == st.output)
        .map(|(_, s)| s)
    else {
        return Ok(CompareViewOutcome::Failed(Problem {
            code: ProblemCode::Invalid,
            message: "比較対象の出力がありません".into(),
            issues: Vec::new(),
        }));
    };
    let cmp_frame = match clamp_frame_for_shape(&cmp_full, vp.frame) {
        Ok(f) => f,
        Err(e) => return Ok(CompareViewOutcome::Failed(e.problem())),
    };
    let raw_mapping = compute_compare_mapping(&st.plan, st.session.current(), st.output, target);
    let mapping = if use_flat_original {
        // 平坦合成画像の寸法とメインチェーンキャンバス起点寸法が一致するときのみ写像を使う
        if spine_root_size(&st.plan, st.output) == Some(shape_size(&cmp_full)) {
            raw_mapping
        } else {
            None
        }
    } else {
        raw_mapping
    };
    let cmp_vp = match mapping {
        Some(m) => ImageViewport {
            frame: cmp_frame,
            rect: vp.rect.and_then(|r| inverse_compare_rect(r, m)),
            scale: if vp.scale.is_finite() && vp.scale > 0.0 {
                // 異方性リサイズ時は拡大側の軸（大きい倍率）でレベルを選び、拡大軸が粗いレベルになってぼやけるのを防ぐ
                vp.scale * m.scale_x.max(m.scale_y)
            } else {
                1.0
            },
            interacting: vp.interacting,
            focus: None,
        },
        None => ImageViewport {
            frame: cmp_frame,
            rect: None,
            scale: vp.scale,
            interacting: vp.interacting,
            focus: None,
        },
    };
    let want = view_level(&cmp_full, cmp_vp.scale, cmp_vp.interacting, st.pixel_art);
    let lp = match editor
        .runtime
        .preview(|e| e.plan_level(&compare_plan, want))
    {
        Ok(lp) => lp,
        Err(e) => {
            return Ok(CompareViewOutcome::Failed(
                EditorError::from_engine("比較のレベルの計画を作れません", e).problem(),
            ));
        }
    };
    let level = lp.plan.level();
    let cmp_inputs = if let Some(loaded) = flat_loaded {
        BTreeMap::from([(InputId(0), loaded.input)])
    } else {
        plan_inputs(&lp.plan, &st.inputs)
    };
    let fps = match editor
        .runtime
        .preview(|e| e.fingerprints(&lp.plan, &cmp_inputs))
    {
        Ok(fps) => fps,
        Err(e) => {
            return Ok(CompareViewOutcome::Failed(
                EditorError::from_engine("比較の指紋を求められません", e).problem(),
            ));
        }
    };
    let Some(out_fp) = fps
        .outputs
        .iter()
        .find(|(id, _)| *id == st.output)
        .map(|(_, fp)| *fp)
    else {
        return Ok(CompareViewOutcome::Failed(Problem {
            code: ProblemCode::Failed,
            message: "比較対象の出力指紋がありません".into(),
            issues: Vec::new(),
        }));
    };
    let key = hex(&out_fp.0.0[..8]);
    let area = view_area(&cmp_full, &cmp_vp, level);
    let spec = EstimateSpec::new(0).all_inputs(&lp.plan, Source::Held);
    if let Err(e) = editor.runtime.admit_preview(
        &lp.plan,
        spec.clone(),
        &cmp_inputs,
        &mut st.cache,
        &mut st.lease,
    ) {
        let problem = editor.admit_problem(&lp.plan, spec, st, e);
        settle(st);
        return Ok(CompareViewOutcome::Failed(problem));
    }
    let req = ViewRequest {
        output: st.output,
        area,
        focus: None,
    };
    let prev = st
        .compare_view
        .as_ref()
        .filter(|(k, l, _)| k == &key && *l == level)
        .map(|(_, _, v)| v);
    let seams = lp.plan.seam_node_ids();
    let rendered = {
        let guard = SeamLastGuard::new(&mut st.cache, &seams);
        editor
            .runtime
            .preview(|e| e.render_view(&lp.plan, &cmp_inputs, guard.cache, &req, prev, &ticket))
    };
    settle(st);
    match rendered {
        Ok(vr) => {
            let rev = st.session.rev().0;
            let value = vr.view.value();
            let icc = value.image_meta().and_then(|m| m.icc.as_deref());
            let icc_slice = icc.map(Vec::as_slice);
            let cmp_wcs = st.session.current().working_color_space();
            let info = ImageCompareView {
                key: key.clone(),
                rev,
                level: vr.level(),
                fallback: lp.fallback.as_ref().map(fallback_name),
                full: shape_size(&cmp_full),
                canvas: shape_size(&value.shape()),
                frames: frames_of(value),
                format: format_name(value),
                color_space: display_color_space_with_working(value.format(), icc_slice, cmp_wcs),
                tile: super::TILE,
                // フロントが比較解除時に比較タイル表を破棄して同じ (key, level) を再表示しても
                // 全可視タイルを確実に取得できるよう常に All を返す（Rust 側は `prev` でタイル描画を継ぎはぎ再利用する）
                changed: ChangedTiles::All,
                mapping,
                ms: started.elapsed().as_secs_f64() * 1000.0,
            };
            editor.publish_compare(key.clone(), info.level, vr.view.clone(), cmp_wcs);
            st.compare_view = Some((key, info.level, vr.view));
            Ok(CompareViewOutcome::Shown(Box::new(info)))
        }
        Err(e) if matches!(e.root(), EngineError::Canceled) => {
            if editor.cancel.canceled() {
                Err(EditorError::Canceled)
            } else {
                Ok(CompareViewOutcome::Superseded)
            }
        }
        Err(e) => Ok(CompareViewOutcome::Failed(
            EditorError::from_engine("比較表示を描けません", e).problem(),
        )),
    }
}

/// 出力キャンバスの画素 `(x, y)` を、`node` より下流の有効な操作を逆にたどって `node` の入力 0 の画素座標へ写像する。
fn map_output_to_node_input(
    plan: &Plan,
    snap: &Snapshot,
    output: OutputId,
    node: NodeId,
    x: i64,
    y: i64,
) -> Result<(i64, i64), EditorError> {
    let links = plan
        .spine_space_chain(output)
        .ok_or_else(|| EditorError::Invalid {
            message: "この文書では座標を戻せません".into(),
            issues: Vec::new(),
        })?;
    let pos =
        space_chain_position(plan, snap, &links, node).ok_or_else(|| EditorError::Invalid {
            message: format!("ノード {} が出力につながっていません", node.0),
            issues: Vec::new(),
        })?;
    // 画素中心 (x + 0.5, y + 0.5) で連続逆写像し、反転・90°回転での 1px ずれを防ぐ
    let mut cx = x as f64 + 0.5;
    let mut cy = y as f64 + 0.5;
    for link in links[pos + 1..].iter().rev() {
        if !link.enabled {
            continue;
        }
        if !link_is_point_invertible(link) {
            return Err(EditorError::Invalid {
                message: format!(
                    "後ろの操作（{}）の座標を戻せないため、入力表示で再取得してください",
                    link.op
                ),
                issues: Vec::new(),
            });
        }
        // 各有効リンクの出力矩形 `[0, ow) × [0, oh)` 外なら即拒否し、クロップ前の隠れた画素へ抜けるのを防ぐ
        if let Shape::Image {
            w: kura_engine::Dim::Exact(ow),
            h: kura_engine::Dim::Exact(oh),
            ..
        }
        | Shape::Frames {
            w: kura_engine::Dim::Exact(ow),
            h: kura_engine::Dim::Exact(oh),
            ..
        } = link.output
            && !(cx >= 0.0 && cx < ow as f64 && cy >= 0.0 && cy < oh as f64)
        {
            return Err(EditorError::Invalid {
                message: "画像の中の画素をクリックしてください".into(),
                issues: Vec::new(),
            });
        }
        if link.op == "image.rotate" {
            let (
                Shape::Image {
                    w: kura_engine::Dim::Exact(iw),
                    h: kura_engine::Dim::Exact(ih),
                    ..
                },
                Shape::Image {
                    w: kura_engine::Dim::Exact(ow),
                    h: kura_engine::Dim::Exact(oh),
                    ..
                },
            ) = (link.input, link.output)
            else {
                return Err(EditorError::Invalid {
                    message: "回転の大きさから座標を戻せません".into(),
                    issues: Vec::new(),
                });
            };
            let params_json = snap
                .nodes()
                .find(|n| n.id == link.node)
                .map(|n| match n.params {
                    ParamsView::Json(v) => v.clone(),
                    ParamsView::Log { shell, .. } => shell.clone(),
                })
                .ok_or_else(|| EditorError::Invalid {
                    message: "回転の引数が見つかりません".into(),
                    issues: Vec::new(),
                })?;
            let rp: RotateParams =
                serde_json::from_value(params_json).map_err(|_| EditorError::Invalid {
                    message: "回転の引数を読めません".into(),
                    issues: Vec::new(),
                })?;
            let (iw32, ih32, ow32, oh32) = (
                u32::try_from(iw).unwrap_or(0),
                u32::try_from(ih).unwrap_or(0),
                u32::try_from(ow).unwrap_or(0),
                u32::try_from(oh).unwrap_or(0),
            );
            let Some((sx, sy)) = rotate_inverse_point(&rp, iw32, ih32, ow32, oh32, cx, cy) else {
                return Err(EditorError::Invalid {
                    message: "画像の中の画素をクリックしてください".into(),
                    issues: Vec::new(),
                });
            };
            cx = sx;
            cy = sy;
            continue;
        }
        match &link.space {
            SpaceMap::Identity => {}
            SpaceMap::Affine { m, .. } => {
                let Some(inv) = m.inverse() else {
                    return Err(EditorError::Invalid {
                        message: "後ろの操作の座標を戻せません".into(),
                        issues: Vec::new(),
                    });
                };
                let nx = inv.a as f64 * cx + inv.b as f64 * cy + inv.c as f64;
                let ny = inv.d as f64 * cx + inv.e as f64 * cy + inv.f as f64;
                cx = nx;
                cy = ny;
            }
            SpaceMap::Scale { sx, sy, .. } => {
                cx = cx * (sx.den as f64) / (sx.num as f64);
                cy = cy * (sy.den as f64) / (sy.num as f64);
            }
            SpaceMap::Unknown | SpaceMap::Reset => {
                return Err(EditorError::Invalid {
                    message: "後ろの操作の座標を戻せません".into(),
                    issues: Vec::new(),
                });
            }
        }
    }
    if !(cx.is_finite() && cy.is_finite()) {
        return Err(EditorError::Invalid {
            message: "座標が範囲の外です".into(),
            issues: Vec::new(),
        });
    }
    Ok((cx.floor() as i64, cy.floor() as i64))
}

/// B3（C4・M4）：`Step::WhiteBalancePick` の実体（プール外で `&self.cancel` 監視のもと実行）。
///
/// - 対象ノードの入力 0 を等倍（レベル 0、E23）で 1 画素サンプルする。
/// - 8bit 形式（`Indexed8` 含む）はパレット解決済みの `sample.rgba`、16bit 形式は `read_rgba(fmt, None, &sample.raw)` で
///   線形光へ復号し、`white_balance::solve_gray_point` で `(temperature, tint)` を逆算して 1 操作確定する。
#[allow(clippy::too_many_arguments)]
pub(super) fn white_balance_pick_step(
    editor: &Editor,
    st: &mut State,
    node: NodeId,
    frame: u32,
    x: i64,
    y: i64,
    in_node_space: bool,
    mon: &dyn Monitor,
) -> Result<Vec<NodeId>, EditorError> {
    let head = st.session.head().clone();
    let op_id = head
        .nodes()
        .find(|n| n.id == node)
        .map(|n| n.op.to_string())
        .ok_or_else(|| EditorError::Invalid {
            message: format!("ノード {} がありません", node.0),
            issues: Vec::new(),
        })?;
    if op_id != "adjust.white_balance" {
        return Err(EditorError::Invalid {
            message: format!("{op_id} はグレー点スポイトに対応していません"),
            issues: Vec::new(),
        });
    }
    let head_shapes = st.shapes_for(&head);
    let head_plan = if st.plan_rev == st.session.head_rev() {
        st.plan.clone()
    } else {
        editor
            .runtime
            .preview(|e| e.compile_snapshot(&head, &head_shapes, Some(&st.plan)))
            .map_err(|e| {
                EditorError::from_engine("編集操作を適用できません", EngineError::Invalid(e))
            })?
    };
    let in_port = head_plan
        .node_inputs(node)
        .and_then(|ins| ins.first().copied())
        .ok_or_else(|| EditorError::Failed("ノードの入力 0 がありません".into()))?;
    let in_shape = port_shape(&head_plan, &head_shapes, in_port)
        .ok_or_else(|| EditorError::Failed("ノードの入力 0 の形がありません".into()))?;
    let in_fmt = match in_shape {
        Shape::Image { fmt, .. } | Shape::Frames { fmt, .. } => fmt,
        Shape::Audio { .. } | Shape::Font { .. } | Shape::Lut { .. } => {
            return Err(EditorError::Invalid {
                message: "画像以外には使えません".into(),
                issues: Vec::new(),
            });
        }
    };
    let (ix, iy) = if in_node_space {
        (x, y)
    } else {
        map_output_to_node_input(&head_plan, &head, st.output, node, x, y)?
    };
    let sample_frame = clamp_frame_for_shape(&in_shape, frame)?;
    let port_plan = compile_port_plan(editor, st, &head, in_port)
        .map_err(|e| EditorError::from_engine("前段の計画を作れません", e))?;
    let port_inputs = plan_inputs(&port_plan, &st.inputs);
    let spec = EstimateSpec::new(0).all_inputs(&port_plan, Source::Held);
    if let Err(e) = editor.runtime.admit_preview(
        &port_plan,
        spec.clone(),
        &port_inputs,
        &mut st.cache,
        &mut st.lease,
    ) {
        return Err(admit_err(editor, &port_plan, spec, st, e));
    }
    let at = SpoitAt {
        output: st.output,
        frame: sample_frame,
        x: ix,
        y: iy,
    };
    let sampled = editor
        .runtime
        .preview(|e| e.spoit(&port_plan, &port_inputs, &mut st.cache, &at, mon));
    settle(st);
    let sample = sampled
        .map_err(|e| EditorError::from_engine("色を取得できません", e))?
        .ok_or_else(|| EditorError::Invalid {
            message: "画像の中の画素をクリックしてください".into(),
            issues: Vec::new(),
        })?;

    // C4：8bit（Indexed8 含む）はパレット解決済みの sample.rgba を直接使い、16bit のみ sample.raw から高精度に読む
    let sixteen = is_16(in_fmt);
    let (rgba, max_ch): ([u32; 4], u32) = if sixteen {
        let px = read_rgba(in_fmt, None, &sample.raw)
            .map_err(|e| EditorError::from_engine("画素を読めません", e))?;
        (px, 65_535)
    } else {
        (
            [
                u32::from(sample.rgba[0]),
                u32::from(sample.rgba[1]),
                u32::from(sample.rgba[2]),
                u32::from(sample.rgba[3]),
            ],
            255,
        )
    };
    if rgba[3] == 0 {
        return Err(EditorError::Invalid {
            message: "透明な画素からはホワイトバランスを決められません".into(),
            issues: Vec::new(),
        });
    }
    if rgba[0] == 0 || rgba[1] == 0 || rgba[2] == 0 {
        return Err(EditorError::Invalid {
            message: "暗すぎる画素からはホワイトバランスを決められません".into(),
            issues: Vec::new(),
        });
    }
    if rgba[0] == max_ch && rgba[1] == max_ch && rgba[2] == max_ch {
        return Err(EditorError::Invalid {
            message: "白飛びした画素からはホワイトバランスを決められません".into(),
            issues: Vec::new(),
        });
    }
    let dec = &linear_tables(sixteen).dec;
    let lin = [
        f64::from(dec.get(rgba[0] as usize).copied().unwrap_or(0.0)),
        f64::from(dec.get(rgba[1] as usize).copied().unwrap_or(0.0)),
        f64::from(dec.get(rgba[2] as usize).copied().unwrap_or(0.0)),
    ];
    let Some((temperature, tint)) = solve_gray_point(lin) else {
        return Err(EditorError::Invalid {
            message: "この画素からはホワイトバランスを決められません".into(),
            issues: Vec::new(),
        });
    };
    let edit = Edit::SetParams {
        node,
        params: json!({ "temperature": temperature, "tint": tint }),
    };
    editor
        .runtime
        .preview(|e| commit_doc_checked(e, st, edit, CommitMode::Step))
        .map_err(|e| EditorError::from_engine("編集操作を適用できません", e))?;
    Ok(Vec::new())
}

/// 水平検出へ渡す RGBX8 の目標サイズ `(tw, th)` をアスペクト比を保って求める（短辺 `< 8` なら検出対象外 `None`）。
fn horizon_target_dims(w: u64, h: u64) -> Option<(u32, u32)> {
    let min_dim = u64::from(HORIZON_MIN_DIM);
    if w < min_dim || h < min_dim {
        return None;
    }
    let max_edge = u64::from(HORIZON_MAX_EDGE);
    if w <= max_edge && h <= max_edge {
        return Some((w as u32, h as u32));
    }
    let long = w.max(h);
    let tw = ((w.saturating_mul(max_edge) + long / 2) / long).min(max_edge);
    let th = ((h.saturating_mul(max_edge) + long / 2) / long).min(max_edge);
    if tw < min_dim || th < min_dim {
        return None;
    }
    Some((tw as u32, th as u32))
}

/// 透明・半透明画素を中立灰 `(128, 128, 128)` 上へ合成し、透明余白のゴミ RGB エッジで誤検出しないようにする（M5）。
#[inline]
fn composite_over_gray(key: u32) -> [u8; 3] {
    let [r, g, b, a] = key.to_be_bytes();
    if a == 255 {
        [r, g, b]
    } else {
        let a16 = u16::from(a);
        let inv = 255 - a16;
        let blend = |c: u8| ((u16::from(c) * a16 + 128 * inv + 127) / 255) as u8;
        [blend(r), blend(g), blend(b)]
    }
}

/// `try_reserve_exact` で水平検出用バッファを確保する（確保失敗時は OOM パニックせず `TooLarge` を返す）。
fn try_alloc_horizon_vec<T: Clone>(len: usize, val: T) -> Result<Vec<T>, EditorError> {
    let mut v = Vec::new();
    v.try_reserve_exact(len)
        .map_err(|_| EditorError::TooLarge("水平検出のメモリを確保できません".into()))?;
    v.resize(len, val);
    Ok(v)
}

/// B4（M5）：`image.rotate` ノードの入力 0 から水平線の補正角（時計回り正の度）を提案する。
///
/// - 段 5 の `render_coarse_whole_min_short(CoarseTarget::NodeInput(node), 1024, 8, frame)` で粗いレベルを描き、
///   レベル 0 フォールバックの大画像（`> 2048 px`）もフルサイズ一時バッファを持たず行単位のボックス縮小＋中立灰合成で
///   `8..=2048 px` の不透明 RGBX8 を作って **状態ロックを解放してから** `HorizonDetector::detect_horizon` を呼ぶ。
/// - 短辺 `< 8` の極小・極端な細長画像は Swift を呼ばず静かに `Ok(None)` を返す。
pub fn detect_horizon(
    env: &EditorEnv<'_>,
    session: &str,
    node: NodeId,
    frame: u32,
) -> Result<Option<HorizonSuggestion>, EditorError> {
    let detector = env
        .engine
        .horizon_detector()
        .ok_or_else(|| EditorError::Unavailable("この環境では水平検出を利用できません".into()))?;
    let editor = editor_of(env, session)?;
    let (rgbx, w, h) = {
        let mut guard = editor.lock_state();
        let st = guard.as_mut().ok_or(EditorError::NoSession)?;
        let op_id = st
            .session
            .current()
            .nodes()
            .find(|n| n.id == node)
            .map(|n| n.op.to_string())
            .ok_or_else(|| EditorError::NotFound(format!("ノード {} がありません", node.0)))?;
        if op_id != "image.rotate" {
            return Err(EditorError::Invalid {
                message: format!("{op_id} は水平の提案に対応していません"),
                issues: Vec::new(),
            });
        }
        // 推論時点で極小（< 8px）や極端な細長比（2048px 縮小後に短辺 < 8px）と分かれば描画前に静かに Ok(None) を返す
        if st.plan_rev == st.session.rev()
            && let Some(port) = st
                .plan
                .node_inputs(node)
                .and_then(|ins| ins.first().copied())
            && let Some(in_shape) = port_shape(&st.plan, &st.shapes, port)
        {
            match in_shape {
                Shape::Image { w, h, .. } | Shape::Frames { w, h, .. } => {
                    if w.max() < u64::from(HORIZON_MIN_DIM) || h.max() < u64::from(HORIZON_MIN_DIM)
                    {
                        return Ok(None);
                    }
                    if let (kura_engine::Dim::Exact(ew), kura_engine::Dim::Exact(eh)) = (w, h)
                        && horizon_target_dims(ew, eh).is_none()
                    {
                        return Ok(None);
                    }
                }
                Shape::Audio { .. } | Shape::Font { .. } | Shape::Lut { .. } => {
                    return Err(EditorError::Invalid {
                        message: "画像以外には使えません".into(),
                        issues: Vec::new(),
                    });
                }
            }
        }
        let (pv, _, _, ef) = render_coarse_whole_min_short(
            &editor,
            st,
            CoarseTarget::NodeInput(node),
            HORIZON_MIN_LONG_EDGE,
            HORIZON_MIN_DIM,
            frame,
            editor.cancel.as_ref(),
        )?;
        let rect = pv
            .frame_rect(ef)
            .ok_or_else(|| EditorError::Failed("水平検出のフレームがありません".into()))?;
        let Some((tw, th)) = horizon_target_dims(u64::from(rect.w), u64::from(rect.h)) else {
            return Ok(None);
        };
        let fmt = pv
            .format()
            .ok_or_else(|| EditorError::Failed("水平検出の画素形式がありません".into()))?;
        let palette = pv.palette().map(|p| p.colors.as_slice());
        let bpp = fmt.bytes_per_pixel();
        let out_len = (tw as usize)
            .checked_mul(th as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(|| EditorError::TooLarge("水平検出の画像が大きすぎます".into()))?;
        let mut rgbx = Vec::new();
        rgbx.try_reserve_exact(out_len)
            .map_err(|_| EditorError::TooLarge("水平検出のメモリを確保できません".into()))?;
        if tw == rect.w && th == rect.h {
            // 2048 px 以下は 64 行帯で読み出し、一時バッファのピークを抑えつつ中立灰合成する
            let strip_h = rect.h.min(HORIZON_STRIP_ROWS);
            let strip_bytes = (rect.w as usize)
                .checked_mul(strip_h as usize)
                .and_then(|n| n.checked_mul(bpp))
                .ok_or_else(|| EditorError::TooLarge("水平検出の画像が大きすぎます".into()))?;
            let mut raw = try_alloc_horizon_vec(strip_bytes, 0u8)?;
            let mut y0 = 0u32;
            while y0 < rect.h {
                if editor.cancel.canceled() {
                    return Err(EditorError::Canceled);
                }
                let sh = (rect.h - y0).min(strip_h);
                let need = (rect.w as usize) * (sh as usize) * bpp;
                pv.read_rect(
                    ef,
                    IRect::new(0, i64::from(y0), rect.w, sh),
                    &mut raw[..need],
                )
                .map_err(|e| EditorError::from_engine("水平検出の画素を読めません", e))?;
                for_each_rgba8_key(fmt, palette, &raw[..need], |key| {
                    let [r, g, b] = composite_over_gray(key);
                    rgbx.extend_from_slice(&[r, g, b, 255]);
                    true
                })
                .map_err(|e| EditorError::from_engine("水平検出の画素を変換できません", e))?;
                y0 += sh;
            }
        } else {
            // レベル 0 フォールバックの大画像（> 2048 px）は 1 行ずつ読みつつ中立灰合成＋ボックス縮小で <= 2048 px の RGBX8 へ詰める
            let row_bytes = (rect.w as usize)
                .checked_mul(bpp)
                .ok_or_else(|| EditorError::TooLarge("水平検出の画像が大きすぎます".into()))?;
            let mut row_raw = try_alloc_horizon_vec(row_bytes, 0u8)?;
            let mut acc = try_alloc_horizon_vec(tw as usize, [0u32; 4])?;
            let src_w = u64::from(rect.w);
            let src_h = u64::from(rect.h);
            let dst_w = u64::from(tw);
            let dst_h = u64::from(th);
            for oy in 0..th {
                if oy % 32 == 0 && editor.cancel.canceled() {
                    return Err(EditorError::Canceled);
                }
                acc.fill([0; 4]);
                let sy0 = (u64::from(oy) * src_h) / dst_h;
                let sy1 = ((u64::from(oy + 1) * src_h) / dst_h)
                    .max(sy0 + 1)
                    .min(src_h);
                let span = sy1 - sy0;
                let (rows, n_rows) = if span <= 1 {
                    ([sy0, sy0], 1usize)
                } else if span == 2 {
                    ([sy0, sy0 + 1], 2usize)
                } else {
                    ([sy0 + span / 4, sy0 + (span * 3) / 4], 2usize)
                };
                for &sy in &rows[..n_rows] {
                    pv.read_rect(ef, IRect::new(0, sy as i64, rect.w, 1), &mut row_raw)
                        .map_err(|e| EditorError::from_engine("水平検出の画素を読めません", e))?;
                    let mut sx = 0u64;
                    for_each_rgba8_key(fmt, palette, &row_raw, |key| {
                        let [r, g, b] = composite_over_gray(key);
                        let ox = ((sx * dst_w) / src_w).min(dst_w - 1) as usize;
                        acc[ox][0] += u32::from(r);
                        acc[ox][1] += u32::from(g);
                        acc[ox][2] += u32::from(b);
                        acc[ox][3] += 1;
                        sx += 1;
                        true
                    })
                    .map_err(|e| EditorError::from_engine("水平検出の画素を変換できません", e))?;
                }
                for a in &acc {
                    let n = a[3].max(1);
                    rgbx.extend_from_slice(&[
                        ((a[0] + n / 2) / n) as u8,
                        ((a[1] + n / 2) / n) as u8,
                        ((a[2] + n / 2) / n) as u8,
                        255,
                    ]);
                }
            }
        }
        (rgbx, tw, th)
    };
    if editor.cancel.canceled() {
        return Err(EditorError::Canceled);
    }
    detector
        .detect_horizon(&rgbx, w, h)
        .map_err(EditorError::Failed)
}

/// B5（C7）：`Step::ApplyPreset { recipe_id, at }` の実体（プール外で DB 読込＋`doc::compose_at`＋`Edit::Replace`）。
///
/// - レシピ見本モード（`editor.recipe.is_some()`）は自己挿入・結び付け焼失を防ぐため拒否する。
/// - 常に現在の文書の出力形式・量子化を保つ（`ComposeOutput::KeepBase`）。
/// - 結び付け付きレシピの途中挿入時は `prefix.next_id = base.next_id` を維持し、前置部分の座標・時刻変化を `Moved` 検査する。
/// - 挿入されたすべての新ノード ID（レシピ順）を `StepOutcome.created` へ返す。
pub(super) fn apply_preset_step(
    env: &EditorEnv<'_>,
    editor: &Editor,
    st: &mut State,
    recipe_id: i64,
    at: usize,
) -> Result<Vec<NodeId>, EditorError> {
    if editor.recipe.is_some() {
        return Err(EditorError::Invalid {
            message: "レシピの見本モードではプリセットを追加できません".into(),
            issues: Vec::new(),
        });
    }
    let stored = kura_core::edit::recipes::get(env.library.db(), &editor.runtime, recipe_id)?;
    if let Some(problem) = stored.problem {
        return Err(EditorError::Invalid {
            message: format!("このプリセットは適用できません：{problem}"),
            issues: Vec::new(),
        });
    }
    let recipe = stored.recipe;
    if recipe.kind != RecipeKind::Each {
        return Err(EditorError::Invalid {
            message: "複数の素材をまとめるレシピはプリセットとして追加できません".into(),
            issues: Vec::new(),
        });
    }
    if recipe.is_v2() {
        return Err(EditorError::Invalid {
            message: "ML 入力や事前解析ステップを含むレシピはプリセットとして追加できません".into(),
            issues: Vec::new(),
        });
    }
    if recipe.graph.nodes.is_empty() {
        return Err(EditorError::Invalid {
            message: "操作のないプリセットは追加できません".into(),
            issues: Vec::new(),
        });
    }
    let is_audio_doc = st.audio.is_some();
    let has_audio_op = recipe
        .graph
        .nodes
        .iter()
        .any(|n| n.op.starts_with("audio."));
    if is_audio_doc != has_audio_op {
        return Err(EditorError::Invalid {
            message: if is_audio_doc {
                "画像のプリセットは音声エディタには追加できません".into()
            } else {
                "音声のプリセットは画像エディタには追加できません".into()
            },
            issues: Vec::new(),
        });
    }

    let base = st.session.head().to_graph();
    let (graph, inserted) = if recipe.bindings.is_empty() {
        kura_engine::doc::compose_at(&base, &recipe.graph, at, ComposeOutput::KeepBase)
            .map_err(|e| EditorError::from_engine("プリセットを追加できません", e))?
    } else {
        let prefix = kura_engine::doc::backbone_prefix(&base, at)
            .map_err(|e| EditorError::from_engine("プリセットを追加できません", e))?;

        // C7：`base` のメインチェーン `at` より前で空間／時刻が変わっていれば `SettingKey::{Grid, Pivot, Loop}` を拒否する
        let needs_space_id = recipe.bindings.iter().any(|b| {
            matches!(
                b.from,
                BindSource::Setting {
                    key: SettingKey::Grid | SettingKey::Pivot
                }
            )
        });
        let needs_time_id = recipe.bindings.iter().any(|b| {
            matches!(
                b.from,
                BindSource::Setting {
                    key: SettingKey::Loop
                }
            )
        });
        let head_shapes = st.shapes_for(st.session.head());
        if (needs_space_id || needs_time_id) && !prefix.nodes.is_empty() {
            let prefix_plan = editor
                .runtime
                .preview(|e| e.compile(&prefix, &head_shapes))
                .map_err(|issues| EditorError::Invalid {
                    message: "前の操作の形を確認できません".into(),
                    issues: issues.0,
                })?;
            if needs_space_id {
                let Some(links) = prefix_plan.spine_space_chain(st.output) else {
                    return Err(EditorError::Invalid {
                        message: "前の操作の座標の対応を確認できないため、素材の設定に結び付けたプリセットは追加できません"
                            .into(),
                        issues: Vec::new(),
                    });
                };
                if links.iter().any(|l| {
                    l.enabled
                        && (l.space != SpaceMap::Identity
                            || l.input.kind() != l.output.kind()
                            || l.op == "image.trim_alpha")
                }) {
                    return Err(EditorError::Invalid {
                        message:
                            "前の操作で座標が変わっているため、素材の設定に結び付けたプリセットは追加できません"
                                .into(),
                        issues: Vec::new(),
                    });
                }
            }
            if needs_time_id {
                let Some(links) = prefix_plan.time_chain(st.output) else {
                    return Err(EditorError::Invalid {
                        message: "前の操作の時刻の対応を確認できないため、ループ点に結び付けたプリセットは追加できません"
                            .into(),
                        issues: Vec::new(),
                    });
                };
                if links
                    .iter()
                    .any(|l| l.enabled && l.time != TimeMap::Identity)
                {
                    return Err(EditorError::Invalid {
                        message:
                            "前の操作で時刻が変わっているため、ループ点に結び付けたプリセットは追加できません"
                                .into(),
                        issues: Vec::new(),
                    });
                }
            }
        }

        let item_id = editor.item_id;
        let facts = env
            .library
            .db()
            .read(|c| kura_core::edit::batch::facts_of(c, item_id))?;
        let (inst, inserted) = editor
            .runtime
            .preview(|e| {
                e.instantiate_at(
                    &base,
                    &recipe,
                    at,
                    ComposeOutput::KeepBase,
                    &head_shapes,
                    &facts,
                )
            })
            .map_err(|e| match e {
                BindError::Invalid(issues) => EditorError::Invalid {
                    message: "この画像にはプリセットの結び付けを適用できません".into(),
                    issues: issues.0,
                },
                BindError::OutOfRange { issues, .. } => EditorError::Invalid {
                    message: "プリセットの結び付けた値が範囲の外です".into(),
                    issues: issues.0,
                },
                other => EditorError::Invalid {
                    message: other.to_string(),
                    issues: Vec::new(),
                },
            })?;
        (inst.graph, inserted)
    };

    editor
        .runtime
        .preview(|e| commit_doc_checked(e, st, Edit::Replace { graph }, CommitMode::Step))
        .map_err(|e| EditorError::from_engine("プリセットを追加できません", e))?;
    Ok(inserted)
}
