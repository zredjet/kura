//! 明示的な純粋画素操作ホワイトリストに基づく `.cube` 3D LUT 書き出し（M33b）。
//!
//! - ワイルドカード（`adjust.*` 等）を使わず、13 個の純粋点演算のみを [`LUT_EXPORT_ALLOWLIST`] で列挙する。
//! - 空間依存・解析依存・複数レイヤー・描画・マスク・画像変形などの有効ノードが 1 つでも含まれる場合は
//!   通知なしにスキップせず、`check_lut_exportable` がブロックしている操作 ID を返す。
//! - 実際のグラフを合成 `Rgb16` 恒等格子画像（`size × size²`）に対して `engine.render` で評価するため、
//!   連鎖した `adjust.lut_3d` や `working_color_space` を含めてエディタの実描画と 1 ビット整合する。

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use crate::codec::cube::format_cube_monitored;
use crate::doc::{Graph, InputId, InputRole, Node, NodeId, PortRef, WorkingColorSpace};
use crate::error::{EngineError, Issue, IssueCode, Issues};
use crate::imaging::color::{self, ColorSpace};
use crate::monitor::Monitor;
use crate::render::cache::FingerprintedInput;
use crate::render::{Engine, InputValue};
use crate::shape::Shape;
use crate::value::{Image, ImageMeta, Lut3d, PixelFormat, Raster, Value};

/// `.cube` 書き出しを許可する純粋な画素独立操作の明示的ホワイトリスト（13 操作）。
pub const LUT_EXPORT_ALLOWLIST: &[&str] = &[
    "adjust.exposure",
    "adjust.tone",
    "adjust.levels",
    "adjust.curves",
    "adjust.invert",
    "adjust.posterize",
    "adjust.threshold",
    "adjust.white_balance",
    "adjust.hsl",
    "adjust.vibrance",
    "adjust.color_balance",
    "adjust.channel_mixer",
    "adjust.lut_3d",
];

/// `.cube` 書き出しで受け付ける格子サイズ。
pub const EXPORT_LUT_SIZES: [u32; 3] = [17, 33, 65];

/// 有効なノードだけを残し、出力から到達可能な部分グラフへ正規化する（無効ノードの入力 0 へ付け替え）。
fn prune_disabled_for_export(graph: &Graph) -> Result<Graph, Vec<String>> {
    if graph.outputs.len() != 1 {
        return Err(vec!["output.multiple".to_string()]);
    }
    let mut replaced: BTreeMap<NodeId, PortRef> = BTreeMap::new();
    let follow = |r: PortRef, map: &BTreeMap<NodeId, PortRef>| {
        let mut cur = r;
        for _ in 0..=map.len() {
            match cur {
                PortRef::Node { id } => {
                    if let Some(&next) = map.get(&id) {
                        cur = next;
                    } else {
                        break;
                    }
                }
                other => return other,
            }
        }
        cur
    };

    let mut enabled_nodes: Vec<Node> = Vec::new();
    for node in &graph.nodes {
        if node.enabled {
            let mut n = node.clone();
            n.inputs = n.inputs.iter().map(|&r| follow(r, &replaced)).collect();
            enabled_nodes.push(n);
        } else if let Some(&first) = node.inputs.first() {
            replaced.insert(node.id, follow(first, &replaced));
        }
    }

    let mut out = graph.outputs[0].clone();
    out.from = follow(out.from, &replaced);

    let by_id: BTreeMap<NodeId, &Node> = enabled_nodes.iter().map(|n| (n.id, n)).collect();
    let mut reachable: BTreeSet<NodeId> = BTreeSet::new();
    let mut stack = Vec::new();
    if let PortRef::Node { id } = out.from
        && by_id.contains_key(&id)
        && reachable.insert(id)
    {
        stack.push(id);
    }
    while let Some(id) = stack.pop() {
        if let Some(n) = by_id.get(&id) {
            for &r in &n.inputs {
                if let PortRef::Node { id: dep } = r
                    && by_id.contains_key(&dep)
                    && reachable.insert(dep)
                {
                    stack.push(dep);
                }
            }
        }
    }
    enabled_nodes.retain(|n| reachable.contains(&n.id));

    let mut used_inputs: BTreeSet<InputId> = BTreeSet::new();
    if let PortRef::Input { id } = out.from {
        used_inputs.insert(id);
    }
    for n in &enabled_nodes {
        for &r in &n.inputs {
            if let PortRef::Input { id } = r {
                used_inputs.insert(id);
            }
        }
    }

    let inputs: Vec<_> = graph
        .inputs
        .iter()
        .filter(|s| used_inputs.contains(&s.id))
        .cloned()
        .collect();

    Ok(Graph {
        schema: graph.schema,
        rules: graph.rules,
        inputs,
        next_id: graph.next_id,
        nodes: enabled_nodes,
        outputs: vec![out],
        working_color_space: graph.working_color_space,
    })
}

/// グラフを `.cube` 3D LUT として書き出せるか検査する。
///
/// 先に無効（`enabled == false`）なノード・未到達ブランチを刈ってから、到達可能なノードのみを
/// [`LUT_EXPORT_ALLOWLIST`] と照合する。非許可操作があれば重複を除いて出現順に返す。
pub fn check_lut_exportable(graph: &Graph) -> Result<(), Vec<String>> {
    let pruned = prune_disabled_for_export(graph)?;
    let mut blocking: Vec<String> = Vec::new();
    for node in &pruned.nodes {
        if !LUT_EXPORT_ALLOWLIST.contains(&node.op.as_str()) && !blocking.contains(&node.op) {
            blocking.push(node.op.clone());
        }
    }
    if !blocking.is_empty() {
        return Err(blocking);
    }

    let mut primary_count = 0usize;
    for slot in &pruned.inputs {
        match slot.role {
            InputRole::Primary => primary_count += 1,
            InputRole::Selection => return Err(vec!["input.selection".to_string()]),
            InputRole::Fixed { .. } => {}
        }
    }
    if primary_count != 1 {
        return Err(vec![if primary_count == 0 {
            "input.missing".to_string()
        } else {
            "layer.multiple".to_string()
        }]);
    }
    Ok(())
}

/// 合成 `Rgb16` 恒等格子画像（幅 `size`・高さ `size * size`、`y = g + b * size`）を生成する。
fn build_identity_lattice(
    size: u32,
    working_color_space: Option<WorkingColorSpace>,
    primary_icc: Option<&Arc<Vec<u8>>>,
    mon: &dyn Monitor,
) -> Result<Value, EngineError> {
    let w = size;
    let h = size
        .checked_mul(size)
        .ok_or_else(|| EngineError::Internal("3D LUT 格子の高さが溢れました".into()))?;
    let max_idx = f64::from(size - 1);
    let px = Raster::from_tile_fn(w, h, PixelFormat::Rgb16, None, mon, |rect, out| {
        let mut off = 0usize;
        for dy in 0..rect.h {
            let y = rect.y as u32 + dy;
            let g_idx = y % size;
            let b_idx = y / size;
            let g = ((f64::from(g_idx) * 65_535.0) / max_idx).round() as u16;
            let b = ((f64::from(b_idx) * 65_535.0) / max_idx).round() as u16;
            for dx in 0..rect.w {
                let r_idx = rect.x as u32 + dx;
                let r = ((f64::from(r_idx) * 65_535.0) / max_idx).round() as u16;
                out[off..off + 2].copy_from_slice(&r.to_le_bytes());
                out[off + 2..off + 4].copy_from_slice(&g.to_le_bytes());
                out[off + 4..off + 6].copy_from_slice(&b.to_le_bytes());
                off += 6;
            }
        }
        Ok(())
    })?;
    let mut meta = ImageMeta::default();
    if let Some(ws) = working_color_space {
        meta.icc = Some(color::standard_icc(ColorSpace::from(ws)));
    } else if let Some(icc) = primary_icc {
        meta.icc = Some(Arc::clone(icc));
    }
    Ok(Value::Image(Arc::new(Image { px, meta })))
}

/// グラフを合成 `Rgb16` 格子画像に通して評価し、決定的な Adobe `.cube` 1.0 テキストへ書き出す。
#[allow(clippy::too_many_arguments)]
pub fn export_graph_to_cube(
    engine: &Engine,
    graph: &Graph,
    fixed_inputs: &BTreeMap<InputId, FingerprintedInput>,
    working_color_space: Option<WorkingColorSpace>,
    primary_icc: Option<&Arc<Vec<u8>>>,
    size: u32,
    title: Option<&str>,
    mon: &dyn Monitor,
) -> Result<String, EngineError> {
    if !EXPORT_LUT_SIZES.contains(&size) {
        return Err(EngineError::Invalid(Issues::one(
            Issue::error(
                IssueCode::OutOfRange,
                format!("3D LUT の書き出しサイズは 17・33・65 のいずれかです（{size}）"),
            )
            .param("size"),
        )));
    }
    if mon.canceled() {
        return Err(EngineError::Canceled);
    }
    check_lut_exportable(graph).map_err(|blocking| {
        if blocking == ["input.missing"] {
            EngineError::Unsupported(
                "背景が結合された文書など、主画像入力のない構成は 3D LUT として書き出せません"
                    .into(),
            )
        } else {
            EngineError::Unsupported(format!(
                "3D LUT として書き出せない操作が含まれています：{}",
                blocking.join("、")
            ))
        }
    })?;

    let mut export_graph = prune_disabled_for_export(graph).map_err(|blocking| {
        EngineError::Unsupported(format!(
            "3D LUT として書き出せない構成が含まれています：{}",
            blocking.join("、")
        ))
    })?;
    export_graph.working_color_space = working_color_space;

    let lattice = build_identity_lattice(size, working_color_space, primary_icc, mon)?;
    let lattice_digest = lattice.digest()?;

    let mut shapes: BTreeMap<InputId, Shape> = BTreeMap::new();
    let mut inputs: BTreeMap<InputId, InputValue> = BTreeMap::new();
    for slot in &export_graph.inputs {
        match slot.role {
            InputRole::Primary => {
                shapes.insert(slot.id, lattice.shape());
                inputs.insert(
                    slot.id,
                    InputValue {
                        value: lattice.clone(),
                        source: lattice_digest,
                    },
                );
            }
            InputRole::Fixed { .. } => {
                let fi = fixed_inputs.get(&slot.id).ok_or_else(|| {
                    EngineError::Invalid(Issues::one(Issue::error(
                        IssueCode::BadInput,
                        format!("固定入力 {} が見つかりません", slot.id.0),
                    )))
                })?;
                shapes.insert(slot.id, fi.value.shape());
                inputs.insert(
                    slot.id,
                    InputValue {
                        value: fi.value.clone(),
                        source: fi.source,
                    },
                );
            }
            InputRole::Selection => {
                return Err(EngineError::Unsupported(
                    "選択範囲入力を含む文書は 3D LUT として書き出せません".into(),
                ));
            }
        }
    }

    let plan = engine.compile(&export_graph, &shapes)?;
    let rendered = engine.render(&plan, &inputs, mon)?;
    drop(inputs);
    drop(lattice);
    drop(plan);
    let out_val = rendered
        .outputs
        .first()
        .ok_or_else(|| EngineError::Internal("3D LUT 書き出しの出力がありません".into()))?;
    let Value::Image(img) = &out_val.value else {
        return Err(EngineError::Internal(
            "3D LUT 書き出しの出力が画像ではありません".into(),
        ));
    };
    if img.px.format() != PixelFormat::Rgb16
        || img.px.width() != size
        || img.px.height() != size * size
    {
        return Err(EngineError::Internal(
            "3D LUT 書き出しの出力形式または寸法が想定外です".into(),
        ));
    }

    let total = (size as usize) * (size as usize) * (size as usize);
    let mut entries: Vec<[f32; 3]> = Vec::with_capacity(total);
    for b in 0..size {
        if mon.canceled() {
            return Err(EngineError::Canceled);
        }
        for g in 0..size {
            let y = g + b * size;
            for r in 0..size {
                let px = img.px.pixel(r, y).ok_or_else(|| {
                    EngineError::Internal("3D LUT 書き出しの画素が範囲外です".into())
                })?;
                let rv = u16::from_le_bytes([px[0], px[1]]);
                let gv = u16::from_le_bytes([px[2], px[3]]);
                let bv = u16::from_le_bytes([px[4], px[5]]);
                entries.push([
                    f32::from(rv) / 65_535.0,
                    f32::from(gv) / 65_535.0,
                    f32::from(bv) / 65_535.0,
                ]);
            }
        }
    }
    drop(rendered);

    let lut = Lut3d::new(
        size,
        [0.0, 0.0, 0.0],
        [1.0, 1.0, 1.0],
        title.map(str::to_string),
        Arc::from(entries),
        Arc::from([]),
    )?;
    format_cube_monitored(&lut, mon)
}
