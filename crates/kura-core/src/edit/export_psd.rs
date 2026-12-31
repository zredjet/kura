//! レイヤー付き PSD 書き出しパイプライン（M22 段 4。docs/editing.md §22.5・§17 E75、ADR-264 承認案 E1）。
//!
//! - エディタ（`edit_export_psd`）とライブラリ書き出し（`ExportHandler` の `FormatTarget::To("psd")`）の
//!   両方から共用する。通常保存（`⌘S` / `CodecSet::encoders`）とは完全に分離する。
//! - 調整レイヤー（`LayerKind::Adjustment`）および単独操作ノードは、ADR-249 (7) 承認案 E1 に従い
//!   その位置の適用後出力（`layer.blend` ラップ済みなら `op_chain(prev)` 本体）を画素レイヤーへ焼き込み、
//!   元の合成モード・不透明度・ユーザーマスク `-2`・クリッピング・可視フラグをそのまま付与する。
//! - キャンバス幾何変換（`image.crop`・`image.rotate90`・`image.resize` 等）やアルファ減少型単独操作
//!   （`mask.erase`・`mask.fill(replace)` 等）が親メインチェーン上にある場合は、最後のバリア位置までの合成結果を
//!   下地 `"背景"` レイヤーへ焼き込み、その上流／下流の座標不整合やアルファ二重加算を防ぐ。
//! - メモリ予算（NFR-17）：各レイヤー部分木を 1 つずつ評価→即座にトリム＋PackBits RLE 圧縮→非圧縮
//!   `Raster` 解放とし、圧縮済みチャンネル蓄積量と各部分木評価ピークのすべてを `MemoryBudget` へ計上する。

use std::collections::BTreeMap;
use std::fs::File;
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use kura_engine::budget::{Class, Lease, MemoryBudget, value_bytes};
use kura_engine::codec::psd_write::{
    MAX_PSD_DIM, MAX_PSD_FILE_BYTES, PsdCanvasSpec, PsdEncoder, PsdGroupMeta, PsdLayerMeta,
    PsdWriteMask, opacity_f64_to_u8,
};
use kura_engine::doc::{FormatChoice, Graph, InputId, InputRole, Node, NodeId, OutputId, PortRef};
use kura_engine::geom::IPoint;
use kura_engine::imaging::color::standard_icc;
use kura_engine::mapping::SpaceMap;
use kura_engine::ops::image::blank::BlankParams;
use kura_engine::ops::layer::blend::{BlendParams, LayerBlendMode, LayerComposite};
use kura_engine::ops::mask::fill::{FillParams, MaskFillBlend};
use kura_engine::render::estimate::{EstimateSpec, Source};
use kura_engine::render::{InputValue, Plan};
use kura_engine::value::{Image, ImageMeta, PixelFormat, Value};
use kura_engine::{EngineError, Monitor, Shape};

use crate::edit::editor::EditorError;
use crate::edit::editor::layers::import::unfold_initial_layers;
use crate::edit::editor::layers::tree::{ParsedLayer, ParsedTree, parse_graph, prune_unreachable};
use crate::edit::editor::layers::{ChainTarget, LayerKind, LayerMode};
use crate::edit::save::{Flow, Saver, UnitCx};
use crate::edit::{EngineRuntime, EngineServices, batch, from_engine, versions};
use crate::import::{format_id, hash_file};
use crate::jobs::{Control, JobEnd};
use crate::library::Library;
use crate::{CoreError, Result};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// レイヤー付き PSD 書き出しの完了結果（エディタ IPC・テスト用）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PsdExportResult {
    /// 書き出し先のファイルパス。
    pub path: PathBuf,
    /// 書き出した PSD ファイルのバイト長。
    pub size_bytes: u64,
    /// 出力キャンバスの幅（px）。
    pub width: u32,
    /// 出力キャンバスの高さ（px）。
    pub height: u32,
    /// チャンネルビット深度（`8` または `16`）。
    pub depth: u16,
    /// 書き出した PSD レイヤーレコード数（グループ開始／終了区切りを含む）。
    pub layer_count: u32,
}

/// 書き出し先パスが絶対パスかつライブラリ（`.kuralib`）の外であることを検証する（シンボリックリンク先も含む）。
pub fn check_export_path(
    library: &Library,
    path: &Path,
) -> std::result::Result<PathBuf, EditorError> {
    if !path.is_absolute() || path.file_name().is_none() {
        return Err(EditorError::Invalid {
            message: "書き出し先のパスが正しくありません".into(),
            issues: Vec::new(),
        });
    }
    let root = library
        .layout()
        .root()
        .canonicalize()
        .map_err(|e| EditorError::Failed(format!("ライブラリの場所を確認できません: {e}")))?;
    let inside = || EditorError::Invalid {
        message: "ライブラリの中には書き出せません。ほかのフォルダを選んでください".into(),
        issues: Vec::new(),
    };
    let dir = path
        .parent()
        .and_then(|p| p.canonicalize().ok())
        .ok_or_else(|| EditorError::Invalid {
            message: "書き出し先のフォルダが見つかりません".into(),
            issues: Vec::new(),
        })?;
    if dir.starts_with(&root) {
        return Err(inside());
    }
    if let Ok(target) = path.canonicalize()
        && target.starts_with(&root)
    {
        return Err(inside());
    }
    // 壊れたシンボリックリンクがライブラリ内を指す場合もリンク先親フォルダを解決して拒否する
    if let Ok(link_target) = std::fs::read_link(path) {
        let resolved = if link_target.is_absolute() {
            link_target
        } else {
            dir.join(link_target)
        };
        if resolved.starts_with(&root)
            || resolved
                .parent()
                .and_then(|p| p.canonicalize().ok())
                .is_some_and(|p| p.starts_with(&root))
        {
            return Err(inside());
        }
    }
    Ok(path.to_path_buf())
}

/// 一時ファイルを失敗・中止時に確実に削除する RAII ガード。
struct TempFileGuard {
    path: PathBuf,
    armed: bool,
}

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// PSD 書き出し開始前に単一リースで確保すべき予算見積もり（M22 段 4）。
#[derive(Debug, Clone, Copy)]
pub(crate) struct PsdReserveEstimate {
    /// 入力保持＋最小描画に必要な下限バイト数（これを超えると予算総量で即 `Limit`）。
    pub(crate) hard_floor: u64,
    /// RLE 圧縮済みチャンネルの蓄積見込みを含めた理想一括予約バイト数。
    pub(crate) ideal_reserve: u64,
}

/// PSD 書き出しに必要な単一リースの下限・理想予約量を見積もる（ピクセル描画 0）。
pub(crate) fn estimate_export_reserve(
    runtime: &EngineRuntime,
    graph: &Graph,
    output: OutputId,
    shapes: &BTreeMap<InputId, Shape>,
    held_inputs: u64,
) -> std::result::Result<PsdReserveEstimate, EngineError> {
    let full_plan = runtime
        .bulk(|e| e.compile(graph, shapes))
        .map_err(EngineError::Invalid)?;
    let out_shape = full_plan
        .output_shapes()
        .into_iter()
        .find(|(id, _)| *id == output)
        .map(|(_, s)| s)
        .ok_or_else(|| EngineError::Internal("文書に出力がありません".into()))?;
    let spec = EstimateSpec::new(0)
        .tasks(runtime.bulk_threads() as u64)
        .all_inputs(&full_plan, Source::Held);
    let full_render_peak = runtime.bulk(|e| e.estimate(&full_plan, &spec, None))?.peak;
    let canvas_frame = match out_shape {
        Shape::Image { .. } => value_bytes(&out_shape),
        _ => 0,
    };
    let rle_headroom = estimate_rle_headroom(graph, output, canvas_frame);
    let hard_floor = held_inputs.saturating_add(full_render_peak);
    let ideal_reserve = hard_floor.saturating_add(rle_headroom);
    Ok(PsdReserveEstimate {
        hard_floor,
        ideal_reserve,
    })
}

fn estimate_rle_headroom(graph: &Graph, output: OutputId, canvas_frame: u64) -> u64 {
    if canvas_frame == 0 {
        return 0;
    }
    let Some(parsed) = parse_graph(graph, output) else {
        return canvas_frame.min(MAX_PSD_FILE_BYTES);
    };
    let by_id: BTreeMap<NodeId, &Node> = graph.nodes.iter().map(|n| (n.id, n)).collect();
    let mut full_frame_layers: u64 = u64::from(!is_transparent_blank_node(
        parsed.root_effective_entry(),
        &by_id,
    ));
    let mut other_layers: u64 = 0;

    let mut stack: Vec<NodeId> = Vec::new();
    if let Some(root_chain) = parsed.chain(ChainTarget::Root) {
        stack.extend(root_chain.items.iter().copied());
    }
    while let Some(lid) = stack.pop() {
        let Some(layer) = parsed.layer(lid) else {
            continue;
        };
        if !layer.visible {
            continue;
        }
        if layer.clipped_base && layer.effects_enabled {
            // ClippedBase に有効な layer.effects がある場合は基底＋クリップ子＋効果を 1 枚焼き込みで書き出す
            full_frame_layers = full_frame_layers.saturating_add(1);
            continue;
        }
        match layer.kind {
            LayerKind::Adjustment => full_frame_layers = full_frame_layers.saturating_add(1),
            LayerKind::Pixel | LayerKind::Image | LayerKind::Text | LayerKind::Shape => {
                other_layers = other_layers.saturating_add(1);
            }
            LayerKind::IsolatedGroup if layer.effects_enabled => {
                other_layers = other_layers.saturating_add(1);
            }
            LayerKind::IsolatedGroup | LayerKind::PassThroughGroup => {
                if let Some(gch) = parsed.chain(ChainTarget::Group(lid)) {
                    stack.extend(gch.items.iter().copied());
                }
            }
        }
        if layer.clipped_base
            && let Some(cch) = parsed.chain(ChainTarget::Clip(lid))
        {
            stack.extend(cch.items.iter().copied());
        }
    }
    let slots = full_frame_layers.saturating_add(other_layers.min(2)).max(1);
    slots.saturating_mul(canvas_frame).min(MAX_PSD_FILE_BYTES)
}

/// クラスと現在予算使用量に応じた初回単一リース予約量を決定する。
///
/// - `hard_floor > budget.total()` は即 `Limit`。
/// - `Class::Bulk` は `bulk_cap = total - max(reserved, standing)` へ理想予約を収めつつ
///   `hard_floor` を下回らない値とし、0 バイト保持状態の 1 回 `acquire` で並行ジョブと協調待機する。
/// - `Class::Interactive` は現在空き容量へ理想予約を収めつつ `hard_floor` を要求する。
pub(crate) fn compute_initial_reserve(
    budget: &Arc<MemoryBudget>,
    class: Class,
    hard_floor: u64,
    ideal_reserve: u64,
) -> std::result::Result<u64, EngineError> {
    let total = budget.total();
    if hard_floor > total {
        return Err(EngineError::Limit(format!(
            "メモリの予算を超える見込みです（必要 {hard_floor} バイト。予算 {total} バイト）"
        )));
    }
    let u = budget.usage()?;
    let cap = match class {
        Class::Interactive => u.total.saturating_sub(u.interactive.saturating_add(u.bulk)),
        Class::Bulk => u.total.saturating_sub(u.reserved.max(u.standing)),
    };
    Ok(hard_floor.max(ideal_reserve.min(cap)).min(total))
}

/// 単一作業リースが `needed` バイト以上を覆うことを保証する（不足分だけ非待機 `try_grow_to`）。
fn ensure_lease(lease: &mut Lease, needed: u64) -> std::result::Result<(), EngineError> {
    if needed <= lease.bytes() {
        return Ok(());
    }
    if !lease.try_grow_to(needed)? {
        return Err(EngineError::Limit(format!(
            "メモリの予算が不足しています（必要 {needed} バイト・確保中 {} バイト）",
            lease.bytes()
        )));
    }
    Ok(())
}

/// 文書 `graph` をレイヤー付き PSD として一時ファイル経由で `dest` へ原子的に書き出す。
///
/// - `already_held`: 呼び出し側が別リース等で既に保持中の量（通常 `0`。エディタや単体実行用）。
/// - 内部で 0 バイト保持状態から単一の作業リースを 1 回 `acquire` し、部分描画と RLE 蓄積をすべて
///   そのリース内で完結させて並行ジョブとのデッドロックおよび不要な `Limit` を防ぐ。
/// - 失敗・中止時は一時ファイルを確実に削除する。
#[allow(clippy::too_many_arguments)]
pub fn export_graph_to_psd_file(
    runtime: &EngineRuntime,
    graph: &Graph,
    output: OutputId,
    inputs: &BTreeMap<InputId, InputValue>,
    shapes: &BTreeMap<InputId, Shape>,
    dest: &Path,
    class: Class,
    already_held: u64,
    mon: &dyn Monitor,
) -> std::result::Result<PsdExportResult, EngineError> {
    if mon.canceled() {
        return Err(EngineError::Canceled);
    }
    let reserve_est = estimate_export_reserve(runtime, graph, output, shapes, already_held)?;
    let initial = compute_initial_reserve(
        runtime.budget(),
        class,
        reserve_est.hard_floor,
        reserve_est.ideal_reserve,
    )?;
    let acquire_bytes = initial.saturating_sub(already_held);
    let mut work_lease = runtime.budget().acquire(acquire_bytes, class, mon)?;
    export_graph_to_psd_file_with_lease(
        runtime,
        graph,
        output,
        inputs,
        shapes,
        dest,
        &mut work_lease,
        0,
        mon,
    )
}

/// 呼び出し側が単一リース（`work_lease`、内訳 `held_inputs` バイトが入力保持分）を確保済みの状態で
/// レイヤー付き PSD を一時ファイル経由で `dest` へ原子的に書き出す。
#[allow(clippy::too_many_arguments)]
pub(crate) fn export_graph_to_psd_file_with_lease(
    runtime: &EngineRuntime,
    graph: &Graph,
    output: OutputId,
    inputs: &BTreeMap<InputId, InputValue>,
    shapes: &BTreeMap<InputId, Shape>,
    dest: &Path,
    work_lease: &mut Lease,
    held_inputs: u64,
    mon: &dyn Monitor,
) -> std::result::Result<PsdExportResult, EngineError> {
    if mon.canceled() {
        return Err(EngineError::Canceled);
    }

    let full_plan = runtime
        .bulk(|e| e.compile(graph, shapes))
        .map_err(EngineError::Invalid)?;
    let out_shape = full_plan
        .output_shapes()
        .into_iter()
        .find(|(id, _)| *id == output)
        .map(|(_, s)| s)
        .ok_or_else(|| EngineError::Internal("文書に出力がありません".into()))?;
    let Shape::Image { w, h, fmt } = out_shape else {
        return Err(EngineError::Unsupported(
            "静止画以外のアイテムはレイヤー付き PSD に書き出せません".into(),
        ));
    };
    if w.max() > u64::from(MAX_PSD_DIM) || h.max() > u64::from(MAX_PSD_DIM) {
        return Err(EngineError::Unsupported(format!(
            "PSD v1 は {MAX_PSD_DIM} px を超える画像を書き出せません（{}×{}）",
            w.max(),
            h.max()
        )));
    }

    // `Dim::AtMost` または `Indexed8` のときのみ実寸法・透過有無確定のため先に合成済み画像を描画する。
    // 通常（`Dim::Exact`・非 `Indexed8`）は先にレイヤーを RLE 圧縮してから末尾で合成済み画像を描き、
    // 24MP での同時メモリ占有（96〜192 MiB）を削る。
    let exact_spec = match (w.exact(), h.exact(), fmt) {
        (Some(cw), Some(ch), PixelFormat::Gray8) => Some((cw, ch, 8, true, false)),
        (Some(cw), Some(ch), PixelFormat::GrayA8) => Some((cw, ch, 8, true, true)),
        (Some(cw), Some(ch), PixelFormat::Gray16) => Some((cw, ch, 16, true, false)),
        (Some(cw), Some(ch), PixelFormat::GrayA16) => Some((cw, ch, 16, true, true)),
        (Some(cw), Some(ch), PixelFormat::Rgb8) => Some((cw, ch, 8, false, false)),
        (Some(cw), Some(ch), PixelFormat::Rgba8) => Some((cw, ch, 8, false, true)),
        (Some(cw), Some(ch), PixelFormat::Rgb16) => Some((cw, ch, 16, false, false)),
        (Some(cw), Some(ch), PixelFormat::Rgba16) => Some((cw, ch, 16, false, true)),
        _ => None,
    };
    let mut pre_merged: Option<(Image, u64)> = None;
    let canvas_spec = if let Some((cw, ch, depth, grayscale, merged_has_alpha)) = exact_spec {
        let width =
            u32::try_from(cw).map_err(|_| EngineError::Unsupported("画像が大きすぎます".into()))?;
        let height =
            u32::try_from(ch).map_err(|_| EngineError::Unsupported("画像が大きすぎます".into()))?;
        PsdCanvasSpec {
            width,
            height,
            depth,
            grayscale,
            merged_has_alpha,
        }
    } else {
        let img = render_full_output_with_lease(
            runtime,
            &full_plan,
            output,
            inputs,
            work_lease,
            held_inputs,
            mon,
        )?;
        let spec = PsdCanvasSpec::from_merged(&img)?;
        let img_bytes = value_bytes(&Value::Image(Arc::new(img.clone())).shape());
        pre_merged = Some((img, img_bytes));
        spec
    };

    let mut enc = PsdEncoder::new(canvas_spec)?;
    let base_held = held_inputs.saturating_add(pre_merged.as_ref().map_or(0, |(_, b)| *b));

    if let Some(parsed) = parse_graph(graph, output) {
        let mut ctx = LayerExportCx {
            runtime,
            graph,
            output,
            full_plan: &full_plan,
            inputs,
            shapes,
            base_held,
            work_lease,
            enc: &mut enc,
            mon,
        };
        ctx.emit_parsed_tree(&parsed)?;
    } else {
        // 非標準 DAG への安全フォールバック：最終合成結果を 1 レイヤーとして書き出す
        let merged_ref = if let Some((img, _)) = &pre_merged {
            img.clone()
        } else {
            let img = render_full_output_with_lease(
                runtime,
                &full_plan,
                output,
                inputs,
                work_lease,
                held_inputs.saturating_add(enc.compressed_bytes()),
                mon,
            )?;
            let img_bytes = value_bytes(&Value::Image(Arc::new(img.clone())).shape());
            pre_merged = Some((img.clone(), img_bytes));
            img
        };
        let _ = enc.push_layer(
            &PsdLayerMeta {
                name: "背景".to_string(),
                offset: (0, 0),
                blend_mode: LayerBlendMode::Normal,
                opacity: 255,
                visible: true,
                locked: false,
                clipping: false,
            },
            Some(&merged_ref.px),
            None,
            mon,
        )?;
        let pm_bytes = pre_merged.as_ref().map_or(0, |(_, b)| *b);
        ensure_lease(
            work_lease,
            held_inputs
                .saturating_add(pm_bytes)
                .saturating_add(enc.compressed_bytes()),
        )?;
    }

    // レイヤー 0 件の空文書なら空レイヤーを 1 枚補う
    if enc.record_count() == 0 {
        enc.push_layer(
            &PsdLayerMeta {
                name: "レイヤー 1".to_string(),
                offset: (0, 0),
                blend_mode: LayerBlendMode::Normal,
                opacity: 255,
                visible: true,
                locked: false,
                clipping: false,
            },
            None,
            None,
            mon,
        )?;
    }

    // 末尾の合成済み平坦化画像を準備（まだ描いていなければここで評価）
    let merged_img = match pre_merged {
        Some((img, _)) => img,
        None => render_full_output_with_lease(
            runtime,
            &full_plan,
            output,
            inputs,
            work_lease,
            held_inputs.saturating_add(enc.compressed_bytes()),
            mon,
        )?,
    };

    let out_meta = resolve_output_meta(graph, inputs, &merged_img, canvas_spec);
    let layer_count = u32::try_from(enc.record_count()).unwrap_or(u32::MAX);

    // 一時ファイルへストリーム書き出し → sync_all → 原子的リネーム（失敗・中止時は即削除）
    let tmp_path = temp_sibling_path(dest)?;
    let mut guard = TempFileGuard::new(tmp_path.clone());
    let size_bytes = {
        let file = File::create(&tmp_path)?;
        let mut writer = BufWriter::with_capacity(64 * 1024, file);
        let written = enc.finish_to_writer(&mut writer, &merged_img, &out_meta, mon)?;
        let file = writer
            .into_inner()
            .map_err(|e| EngineError::Io(e.into_error()))?;
        file.sync_all()?;
        written
    };
    if mon.canceled() {
        return Err(EngineError::Canceled);
    }
    std::fs::rename(&tmp_path, dest)?;
    guard.disarm();

    Ok(PsdExportResult {
        path: dest.to_path_buf(),
        size_bytes,
        width: canvas_spec.width,
        height: canvas_spec.height,
        depth: canvas_spec.depth,
        layer_count,
    })
}

fn temp_sibling_path(dest: &Path) -> std::result::Result<PathBuf, EngineError> {
    let name = dest.file_name().ok_or_else(|| {
        EngineError::Io(std::io::Error::other("書き出し先のファイル名がありません"))
    })?;
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut tmp_name = std::ffi::OsString::from(".");
    tmp_name.push(name);
    tmp_name.push(format!(".kura-psd-{}-{seq}.part", std::process::id()));
    Ok(dest.with_file_name(tmp_name))
}

/// 出力 PSD のメタデータ（`1005` DPI・`1039` ICC・`1058` EXIF）を組み立てる。
/// 展開済み PSD のように下地が `image.blank` で `merged.meta` が空になっていても、
/// 先頭 `Primary` 入力のメタデータと文書の `working_color_space` から確実に補完する。
fn resolve_output_meta(
    graph: &Graph,
    inputs: &BTreeMap<InputId, InputValue>,
    merged: &Image,
    spec: PsdCanvasSpec,
) -> ImageMeta {
    let mut meta = merged.meta.clone();
    let primary_meta: Option<&ImageMeta> = graph.inputs.iter().find_map(|slot| {
        if slot.role != InputRole::Primary {
            return None;
        }
        let Value::Image(img) = &inputs.get(&slot.id)?.value else {
            return None;
        };
        if img.meta.icc.is_some() || img.meta.dpi.is_some() || img.meta.exif.is_some() {
            Some(&img.meta)
        } else {
            None
        }
    });
    if meta.dpi.is_none()
        && let Some(pm) = primary_meta
    {
        meta.dpi = pm.dpi;
    }
    if meta.exif.is_none()
        && let Some(pm) = primary_meta
    {
        meta.exif = pm.exif.clone();
    }
    if meta.icc.is_none() && !spec.grayscale {
        if let Some(ws) = graph.working_color_space {
            meta.icc = Some(standard_icc(ws.into()).clone());
        } else if let Some(pm) = primary_meta
            && pm.icc.is_some()
        {
            meta.icc = pm.icc.clone();
        }
    }
    meta
}

/// 通常保存（`save.rs`）・バージョン照合（`verify_version`）・バージョンの復元（`Revert`）で共有する出力 `ImageMeta` 決定的補完
/// （M26 段 3。docs/editing.md §26.4・ADR-272）。
///
/// 「背景を削除」等で親メインチェーンの起点が透明 `image.blank` へ昇格すると、`layer.blend` の出力 `meta` が
/// `ImageMeta::default()` となる。出力 0 の入力 0 連鎖が有効な `image.blank` へ到達する静止画に限り、
/// `working_color_space` と先頭 `Primary` 入力（`decode.layer.is_none()` 優先）から欠落している
/// Display P3 ICC・EXIF・DPI を決定的に補完した `Value::Image` を返す。
/// 空間座標に依存する `grid` / `pivot` / `slices` は、出力寸法が `Primary` と同寸であり、かつ
/// ① 親メインチェーン `plan.spine_space_chain(output)` の全有効リンクが `SpaceMap::Identity`、かつ
/// ② `Primary` から最下層背景 `layer.blend`（`composite == Over` かつ `offset == (0, 0)`）に至る
/// 経路の全有効ノードも `SpaceMap::Identity` である場合に限り継承する（同寸幾何変換・背景移動時の過剰復活を防止）。
/// 補完によって `meta` が変化しなかった場合は `None` を返す（通常編集や無メタデータ画像では `output_meta_resolved = false` のまま不変）。
pub(crate) fn resolve_save_output_meta(
    graph: &Graph,
    plan: &Plan,
    output: OutputId,
    inputs: &BTreeMap<InputId, InputValue>,
    value: &Value,
) -> Option<Value> {
    let Value::Image(img) = value else {
        return None;
    };
    if !output_has_blank_root(graph, output) {
        return None;
    }
    let primary: Option<(InputId, &Image)> = graph
        .inputs
        .iter()
        .find_map(|slot| {
            if slot.role != InputRole::Primary || slot.decode.layer.is_some() {
                return None;
            }
            match &inputs.get(&slot.id)?.value {
                Value::Image(p) => Some((slot.id, p.as_ref())),
                _ => None,
            }
        })
        .or_else(|| {
            graph.inputs.iter().find_map(|slot| {
                if slot.role != InputRole::Primary {
                    return None;
                }
                match &inputs.get(&slot.id)?.value {
                    Value::Image(p) => Some((slot.id, p.as_ref())),
                    _ => None,
                }
            })
        });
    let primary_meta = primary.map(|(_, p)| &p.meta);
    let mut meta = img.meta.clone();
    let mut changed = false;

    if meta.dpi.is_none()
        && let Some(pm) = primary_meta
        && pm.dpi.is_some()
    {
        meta.dpi = pm.dpi;
        changed = true;
    }
    if meta.exif.is_none()
        && let Some(pm) = primary_meta
        && pm.exif.is_some()
    {
        meta.exif = pm.exif.clone();
        changed = true;
    }
    if let Some((primary_id, pimg)) = primary
        && pimg.px.width() == img.px.width()
        && pimg.px.height() == img.px.height()
        && can_inherit_spatial_meta(graph, plan, output, primary_id)
    {
        if meta.grid.is_none() && pimg.meta.grid.is_some() {
            meta.grid = pimg.meta.grid;
            changed = true;
        }
        if meta.pivot.is_none() && pimg.meta.pivot.is_some() {
            meta.pivot = pimg.meta.pivot;
            changed = true;
        }
        if meta.slices.is_empty() && !pimg.meta.slices.is_empty() {
            meta.slices = pimg.meta.slices.clone();
            changed = true;
        }
    }
    if meta.icc.is_none() && !kura_engine::imaging::pixels::is_gray(img.px.format()) {
        let resolved_icc = match graph.working_color_space {
            Some(kura_engine::doc::WorkingColorSpace::DisplayP3) => Some(standard_icc(
                kura_engine::doc::WorkingColorSpace::DisplayP3.into(),
            )),
            Some(kura_engine::doc::WorkingColorSpace::Srgb) => {
                // 元画像に ICC があった場合のみ標準 sRGB を明示付与し、無プロファイル sRGB の不要膨張を避ける
                primary_meta
                    .and_then(|pm| pm.icc.as_ref())
                    .map(|_| standard_icc(kura_engine::doc::WorkingColorSpace::Srgb.into()))
            }
            None => primary_meta.and_then(|pm| pm.icc.clone()),
        };
        if resolved_icc.is_some() {
            meta.icc = resolved_icc;
            changed = true;
        }
    }
    if !changed {
        return None;
    }
    Some(Value::Image(Arc::new(Image {
        px: img.px.clone(),
        meta,
    })))
}

/// `Primary`（`primary_id`）の空間座標系に紐づく `grid` / `pivot` / `slices` を安全に継承できるか判定する：
/// ① 親メインチェーン `plan.spine_space_chain(output)` の全有効リンクが `SpaceMap::Identity`、かつ
/// ② 最下層有効背景 `layer.blend`（`Over`・`offset == (0, 0)`）の `inputs[1]` から `primary_id` への経路上の
///    全有効ノードが `SpaceMap::Identity`（かつ非 `layer.blend`）であること。
fn can_inherit_spatial_meta(
    graph: &Graph,
    plan: &Plan,
    output: OutputId,
    primary_id: InputId,
) -> bool {
    let Some(links) = plan.spine_space_chain(output) else {
        return false;
    };
    if !links
        .iter()
        .all(|l| !l.enabled || matches!(l.space, SpaceMap::Identity))
    {
        return false;
    }
    let Some(bg_link) = links.iter().find(|l| l.enabled) else {
        return false;
    };
    let by_id: BTreeMap<NodeId, &Node> = graph.nodes.iter().map(|n| (n.id, n)).collect();
    let Some(bg_node) = by_id.get(&bg_link.node).copied() else {
        return false;
    };
    if bg_node.op != "layer.blend" {
        return false;
    }
    let Ok(bp) = serde_json::from_value::<BlendParams>(bg_node.params.clone()) else {
        return false;
    };
    if bp.composite != LayerComposite::Over || bp.offset != (IPoint { x: 0, y: 0 }) {
        return false;
    }
    let Some(mut cur) = bg_node.inputs.get(1).copied() else {
        return false;
    };
    let limit = graph.nodes.len().saturating_add(1);
    let mut unwrap_group = bg_node
        .meta
        .as_ref()
        .and_then(|m| m.role)
        .is_some_and(|r| r == kura_engine::doc::LayerRole::IsolatedGroup)
        && bg_node.inputs.len() == 2;
    for _ in 0..limit {
        match cur {
            PortRef::Input { id } => return id == primary_id,
            PortRef::Node { id } => {
                let Some(node) = by_id.get(&id).copied() else {
                    return false;
                };
                if node.enabled {
                    if unwrap_group && node.op == "layer.effects" {
                        return false;
                    }
                    if node.op == "layer.blend" {
                        // 恒等な単一子分離グループ（変形・マスク・有効効果なし、offset=(0,0)）なら内側へ降りる（M27-2）
                        if unwrap_group
                            && let Ok(inner_bp) =
                                serde_json::from_value::<BlendParams>(node.params.clone())
                            && inner_bp.composite == LayerComposite::Over
                            && inner_bp.offset == (IPoint { x: 0, y: 0 })
                            && let Some(&in0) = node.inputs.first()
                            && is_transparent_blank_node(in0, &by_id)
                            && let Some(&in1) = node.inputs.get(1)
                        {
                            unwrap_group =
                                node.meta.as_ref().and_then(|m| m.role).is_some_and(|r| {
                                    r == kura_engine::doc::LayerRole::IsolatedGroup
                                }) && node.inputs.len() == 2;
                            cur = in1;
                            continue;
                        }
                        return false;
                    }
                    if !matches!(plan.node_maps(id), Some((SpaceMap::Identity, _))) {
                        return false;
                    }
                }
                let Some(next) = node.inputs.first().copied() else {
                    return false;
                };
                cur = next;
            }
        }
    }
    false
}

/// 出力 `output` から入力 0 連鎖をたどった真の起点が有効な `image.blank` ノードか。
fn output_has_blank_root(graph: &Graph, output: OutputId) -> bool {
    let Some(out_spec) = graph.outputs.iter().find(|o| o.id == output) else {
        return false;
    };
    let by_id: BTreeMap<NodeId, &Node> = graph.nodes.iter().map(|n| (n.id, n)).collect();
    let mut cur = out_spec.from;
    let mut hops = 0usize;
    let limit = graph.nodes.len().saturating_add(1);
    while hops < limit {
        hops += 1;
        let PortRef::Node { id } = cur else {
            return false;
        };
        let Some(node) = by_id.get(&id) else {
            return false;
        };
        if node.enabled && node.op == "image.blank" {
            return true;
        }
        let Some(&next) = node.inputs.first() else {
            return false;
        };
        cur = next;
    }
    false
}

/// 単一作業リース（`work_lease`）の上で完全な出力（`output`）を描画して返す。
fn render_full_output_with_lease(
    runtime: &EngineRuntime,
    plan: &Plan,
    output: OutputId,
    inputs: &BTreeMap<InputId, InputValue>,
    work_lease: &mut Lease,
    held_other: u64,
    mon: &dyn Monitor,
) -> std::result::Result<Image, EngineError> {
    let spec = EstimateSpec::new(0)
        .tasks(runtime.bulk_threads() as u64)
        .all_inputs(plan, Source::Held);
    let est = runtime.bulk(|e| e.estimate(plan, &spec, None))?;
    ensure_lease(work_lease, held_other.saturating_add(est.peak))?;
    let rendered = runtime.bulk(|e| e.render(plan, inputs, mon))?;
    let out = rendered
        .outputs
        .into_iter()
        .find(|o| o.id == output)
        .map(|o| o.value)
        .ok_or_else(|| EngineError::Internal("描画結果に出力がありません".into()))?;
    let Value::Image(img) = out else {
        return Err(EngineError::Unsupported(
            "静止画以外の出力は PSD に書き出せません".into(),
        ));
    };
    Ok((*img).clone())
}

fn is_transparent_blank_node(port: PortRef, by_id: &BTreeMap<NodeId, &Node>) -> bool {
    let PortRef::Node { id } = port else {
        return false;
    };
    let Some(node) = by_id.get(&id) else {
        return false;
    };
    if node.op != "image.blank" {
        return false;
    }
    serde_json::from_value::<BlankParams>(node.params.clone())
        .is_ok_and(|p| p.color == [0, 0, 0, 0])
}

struct LayerExportCx<'a> {
    runtime: &'a EngineRuntime,
    graph: &'a Graph,
    output: OutputId,
    full_plan: &'a Plan,
    inputs: &'a BTreeMap<InputId, InputValue>,
    shapes: &'a BTreeMap<InputId, Shape>,
    base_held: u64,
    work_lease: &'a mut Lease,
    enc: &'a mut PsdEncoder,
    mon: &'a dyn Monitor,
}

impl LayerExportCx<'_> {
    fn current_held(&self) -> u64 {
        self.base_held.saturating_add(self.enc.compressed_bytes())
    }

    fn sync_rle_lease(&mut self) -> std::result::Result<(), EngineError> {
        let needed = self.current_held();
        ensure_lease(self.work_lease, needed)
    }

    /// グラフ内の任意ポート `port` の評価結果 `Image` を描画する（未到達部分を剪定した最小サブグラフで評価）。
    /// `force_enable`: 単独非表示操作の焼き込み時にそのノードだけ一時有効化する場合に指定する。
    fn render_port(
        &mut self,
        port: PortRef,
        force_enable: Option<NodeId>,
    ) -> std::result::Result<Image, EngineError> {
        if self.mon.canceled() {
            return Err(EngineError::Canceled);
        }
        let mut sub_g = self.graph.clone();
        if let Some(nid) = force_enable
            && let Some(n) = sub_g.nodes.iter_mut().find(|n| n.id == nid)
        {
            n.enabled = true;
        }
        if let Some(out) = sub_g.outputs.iter_mut().find(|o| o.id == self.output) {
            out.from = port;
            out.quantize = None;
            out.format = FormatChoice::Keep;
        }
        prune_unreachable(&mut sub_g, self.output);
        sub_g.sort_dfs()?;

        let sub_shapes: BTreeMap<InputId, Shape> = sub_g
            .inputs
            .iter()
            .filter_map(|s| self.shapes.get(&s.id).map(|&sh| (s.id, sh)))
            .collect();
        let sub_inputs: BTreeMap<InputId, InputValue> = sub_g
            .inputs
            .iter()
            .filter_map(|s| self.inputs.get(&s.id).map(|v| (s.id, v.clone())))
            .collect();
        let sub_plan = self
            .runtime
            .bulk(|e| e.compile(&sub_g, &sub_shapes))
            .map_err(EngineError::Invalid)?;
        let spec = EstimateSpec::new(0)
            .tasks(self.runtime.bulk_threads() as u64)
            .all_inputs(&sub_plan, Source::Held);
        let est = self.runtime.bulk(|e| e.estimate(&sub_plan, &spec, None))?;
        let needed = self.current_held().saturating_add(est.peak);
        ensure_lease(self.work_lease, needed)?;
        let rendered = self
            .runtime
            .bulk(|e| e.render(&sub_plan, &sub_inputs, self.mon))?;
        let out = rendered
            .outputs
            .into_iter()
            .find(|o| o.id == self.output)
            .map(|o| o.value)
            .ok_or_else(|| EngineError::Internal("部分グラフの評価結果がありません".into()))?;
        let Value::Image(img) = out else {
            return Err(EngineError::Unsupported(
                "レイヤーの評価結果が画像ではありません".into(),
            ));
        };
        Ok((*img).clone())
    }

    fn eval_mask(
        &mut self,
        mask_port: Option<PortRef>,
    ) -> std::result::Result<Option<PsdWriteMask>, EngineError> {
        let Some(mp) = mask_port else {
            return Ok(None);
        };
        let img = self.render_port(mp, None)?;
        Ok(Some(PsdWriteMask::active(img.px)))
    }

    fn is_transparent_blank(&self, port: PortRef, by_id: &BTreeMap<NodeId, &Node>) -> bool {
        is_transparent_blank_node(port, by_id)
    }

    /// 単独ノードまたは `SelectionTransform`（`composite = "mix"` の切り抜き穴あき置換）が、
    /// 下流との座標・アルファ整合のため焼き込みバリア（下地 `"背景"` へ統合）となるべきかを判定する
    /// （親メインチェーン・グループ内子チェーンのどちらにも適用可能）。
    fn is_standalone_barrier(&self, layer: &ParsedLayer, by_id: &BTreeMap<NodeId, &Node>) -> bool {
        if !layer.visible {
            return false;
        }
        // 選択範囲内画素の自由変形（`composite = "mix"` で `prev` から切り抜いた透明穴を置換）は
        // PSD の `Over` レイヤーでは下地穴あきを表現できないため焼き込みバリア扱いとする（M24 段 4）
        if layer.selection_transform {
            return true;
        }
        if !layer.standalone {
            return false;
        }
        let Some(node) = by_id.get(&layer.id) else {
            return true;
        };
        // 1. 空間座標変換（crop / resize / rotate90 / flip / pad / trim_alpha / rotate / perspective 等）
        if !matches!(
            self.full_plan.node_maps(layer.id),
            Some((SpaceMap::Identity, _))
        ) {
            return true;
        }
        // 2. アルファ減少・色空間変換操作（Over レイヤーでは表現不能）
        if node.op == "mask.erase" || node.op == "color.convert" {
            return true;
        }
        if node.op == "mask.fill"
            && serde_json::from_value::<FillParams>(node.params.clone())
                .is_ok_and(|p| p.blend == MaskFillBlend::Replace)
        {
            return true;
        }
        // 3. 入出力のいずれかがアルファ付き（または Indexed8）のときは単独操作の Over 合成が
        //    半透明アルファを二重加算したり消去・昇格後アルファを壊しうるためバリア扱い
        self.port_has_alpha(layer.prev) || self.port_has_alpha(PortRef::Node { id: layer.id })
    }

    /// 非表示または非表示グループ配下の単独操作を非表示画素レイヤーとして安全に焼き込めるか。
    fn can_bake_hidden_standalone(
        &self,
        layer: &ParsedLayer,
        by_id: &BTreeMap<NodeId, &Node>,
    ) -> bool {
        let Some(node) = by_id.get(&layer.id) else {
            return false;
        };
        if !matches!(
            self.full_plan.node_maps(layer.id),
            Some((SpaceMap::Identity, _))
        ) {
            return false;
        }
        let is_visual_op = node.op.starts_with("adjust.")
            || node.op.starts_with("filter.")
            || (node.op == "mask.fill"
                && serde_json::from_value::<FillParams>(node.params.clone())
                    .is_ok_and(|p| p.blend != MaskFillBlend::Replace));
        is_visual_op
            && !self.port_has_alpha(layer.prev)
            && !self.port_has_alpha(PortRef::Node { id: layer.id })
    }

    /// ルート要素 `root_lid`（およびその配下の全可視グループ・クリップ子チェーン、明示スタック走査）に
    /// 焼き込みバリア該当の単独操作が 1 つでも含まれるかを判定する（監査 C2）。
    fn subtree_has_barrier(
        &self,
        parsed: &ParsedTree,
        root_lid: NodeId,
        by_id: &BTreeMap<NodeId, &Node>,
    ) -> bool {
        let mut stack = vec![root_lid];
        while let Some(cur) = stack.pop() {
            let Some(layer) = parsed.layer(cur) else {
                continue;
            };
            if !layer.visible {
                continue;
            }
            if self.is_standalone_barrier(layer, by_id) {
                return true;
            }
            if matches!(
                layer.kind,
                LayerKind::PassThroughGroup | LayerKind::IsolatedGroup
            ) && let Some(gch) = parsed.chain(ChainTarget::Group(cur))
            {
                stack.extend(gch.items.iter().copied());
            }
            if layer.clipped_base
                && let Some(cch) = parsed.chain(ChainTarget::Clip(cur))
            {
                stack.extend(cch.items.iter().copied());
            }
        }
        false
    }

    fn port_has_alpha(&self, port: PortRef) -> bool {
        match port {
            PortRef::Input { id } => self.shapes.get(&id).copied(),
            PortRef::Node { id } => self.full_plan.node_shape(id),
        }
        .is_some_and(|sh| match sh {
            Shape::Image { fmt, .. } | Shape::Frames { fmt, .. } => {
                fmt.has_alpha() || fmt == PixelFormat::Indexed8
            }
            Shape::Audio { .. } | Shape::Font { .. } | Shape::Lut { .. } => true,
        })
    }

    fn emit_parsed_tree(&mut self, parsed: &ParsedTree) -> std::result::Result<(), EngineError> {
        let by_id: BTreeMap<NodeId, &Node> = self.graph.nodes.iter().map(|n| (n.id, n)).collect();
        let Some(root_chain) = parsed.chain(ChainTarget::Root) else {
            return Ok(());
        };

        // 最後のバリア位置を探す（グループ・クリッピング配下の可視単独バリアも含めて明示スタック走査）
        let mut barrier_idx: Option<usize> = None;
        for (idx, &lid) in root_chain.items.iter().enumerate() {
            if self.subtree_has_barrier(parsed, lid, &by_id) {
                barrier_idx = Some(idx);
            }
        }

        // 下地 `"背景"` の出力
        let start_idx = if let Some(bidx) = barrier_idx {
            let bid = root_chain.items[bidx];
            let base_img = self.render_port(PortRef::Node { id: bid }, None)?;
            self.enc.push_layer(
                &PsdLayerMeta {
                    name: "背景".to_string(),
                    offset: (0, 0),
                    blend_mode: LayerBlendMode::Normal,
                    opacity: 255,
                    visible: true,
                    locked: false,
                    clipping: false,
                },
                Some(&base_img.px),
                None,
                self.mon,
            )?;
            drop(base_img);
            self.sync_rle_lease()?;
            bidx + 1
        } else {
            let bg_port = parsed.root_effective_entry();
            if !self.is_transparent_blank(bg_port, &by_id) {
                let bg_img = self.render_port(bg_port, None)?;
                self.enc.push_layer(
                    &PsdLayerMeta {
                        name: "背景".to_string(),
                        offset: (0, 0),
                        blend_mode: LayerBlendMode::Normal,
                        opacity: 255,
                        visible: true,
                        locked: false,
                        clipping: false,
                    },
                    Some(&bg_img.px),
                    None,
                    self.mon,
                )?;
                drop(bg_img);
                self.sync_rle_lease()?;
            }
            0
        };

        // 明示スタックでグループ・クリッピング階層を再帰なし走査（背面→前面）
        enum Frame {
            Chain {
                items: Vec<NodeId>,
                index: usize,
                is_clip_child: bool,
                ancestor_hidden: bool,
            },
            EndGroup {
                meta: PsdGroupMeta,
                mask_port: Option<PortRef>,
            },
        }

        let mut stack: Vec<Frame> = Vec::new();
        if start_idx < root_chain.items.len() {
            stack.push(Frame::Chain {
                items: root_chain.items[start_idx..].to_vec(),
                index: 0,
                is_clip_child: false,
                ancestor_hidden: false,
            });
        }

        while let Some(frame) = stack.pop() {
            if self.mon.canceled() {
                return Err(EngineError::Canceled);
            }
            match frame {
                Frame::EndGroup { meta, mask_port } => {
                    let mask = self.eval_mask(mask_port)?;
                    self.enc.end_group(&meta, mask.as_ref(), self.mon)?;
                    drop(mask);
                    self.sync_rle_lease()?;
                }
                Frame::Chain {
                    items,
                    index,
                    is_clip_child,
                    ancestor_hidden,
                } => {
                    if index >= items.len() {
                        continue;
                    }
                    let lid = items[index];
                    if index + 1 < items.len() {
                        stack.push(Frame::Chain {
                            items,
                            index: index + 1,
                            is_clip_child,
                            ancestor_hidden,
                        });
                    }
                    let Some(layer) = parsed.layer(lid) else {
                        continue;
                    };
                    let name = default_layer_name(layer);
                    let opacity = opacity_f64_to_u8(layer.opacity);
                    let blend_mode = match layer.mode {
                        LayerMode::Blend(m) => m,
                        LayerMode::PassThrough => LayerBlendMode::Normal,
                    };

                    let child_hidden = ancestor_hidden || !layer.visible;
                    // クリッピング基底に有効な外側 layer.effects がある場合は、基底＋クリップ子＋効果を
                    // 1 枚の画素レイヤーへ焼き込んで 1 ビット完全再現する（ADR-264 E1・docs/editing.md §25.5）。
                    if layer.clipped_base && layer.effects_enabled {
                        let outer_node = by_id.get(&lid).ok_or_else(|| {
                            EngineError::Internal("クリッピング基底ノードがありません".into())
                        })?;
                        let outer_bp: BlendParams =
                            serde_json::from_value(outer_node.params.clone()).map_err(|e| {
                                EngineError::Internal(format!("layer.blend 引数を読めません: {e}"))
                            })?;
                        let top_port = outer_node.inputs.get(1).copied().ok_or_else(|| {
                            EngineError::Internal("クリッピング基底の入力 1 がありません".into())
                        })?;
                        let offset = offset_to_i32(outer_bp.offset)?;
                        let branch_img = self.render_port(top_port, None)?;
                        let mask = self.eval_mask(layer.mask_port)?;
                        self.enc.push_layer(
                            &PsdLayerMeta {
                                name,
                                offset,
                                blend_mode,
                                opacity,
                                visible: layer.visible,
                                locked: layer.locked,
                                clipping: is_clip_child,
                            },
                            Some(&branch_img.px),
                            mask.as_ref(),
                            self.mon,
                        )?;
                        drop(branch_img);
                        drop(mask);
                        self.sync_rle_lease()?;
                        continue;
                    }
                    // クリッピング基底なら、自分（＋グループ本体）の出力直後にクリップ子チェーンを出力するよう先に投入する
                    if layer.clipped_base
                        && let Some(clip_ch) = parsed.chain(ChainTarget::Clip(lid))
                        && !clip_ch.items.is_empty()
                    {
                        stack.push(Frame::Chain {
                            items: clip_ch.items.clone(),
                            index: 0,
                            is_clip_child: true,
                            ancestor_hidden: child_hidden,
                        });
                    }

                    match layer.kind {
                        LayerKind::PassThroughGroup => {
                            self.enc.begin_group()?;
                            self.sync_rle_lease()?;
                            stack.push(Frame::EndGroup {
                                meta: PsdGroupMeta {
                                    name,
                                    pass_through: true,
                                    blend_mode: LayerBlendMode::Normal,
                                    opacity,
                                    visible: layer.visible,
                                    locked: layer.locked,
                                    clipping: is_clip_child,
                                },
                                mask_port: layer.mask_port,
                            });
                            if let Some(gch) = parsed.chain(ChainTarget::Group(lid))
                                && !gch.items.is_empty()
                            {
                                stack.push(Frame::Chain {
                                    items: gch.items.clone(),
                                    index: 0,
                                    is_clip_child: false,
                                    ancestor_hidden: child_hidden,
                                });
                            }
                        }
                        LayerKind::IsolatedGroup
                            if layer.offset.x == 0
                                && layer.offset.y == 0
                                && !layer.has_branch_transform()
                                && !layer.effects_enabled =>
                        {
                            self.enc.begin_group()?;
                            self.sync_rle_lease()?;
                            stack.push(Frame::EndGroup {
                                meta: PsdGroupMeta {
                                    name,
                                    pass_through: false,
                                    blend_mode,
                                    opacity,
                                    visible: layer.visible,
                                    locked: layer.locked,
                                    clipping: is_clip_child,
                                },
                                mask_port: layer.mask_port,
                            });
                            if let Some(gch) = parsed.chain(ChainTarget::Group(lid))
                                && !gch.items.is_empty()
                            {
                                stack.push(Frame::Chain {
                                    items: gch.items.clone(),
                                    index: 0,
                                    is_clip_child: false,
                                    ancestor_hidden: child_hidden,
                                });
                            }
                        }
                        LayerKind::IsolatedGroup => {
                            // 移動・リサイズ済み分離グループは PSD グループに offset/scale 表現がないため
                            // ブランチ出力を画素レイヤーへ焼き込んで 1 ビット完全再現する
                            let offset = offset_to_i32(layer.offset)?;
                            let branch_img = match layer.branch_tail {
                                Some(bp) => Some(self.render_port(bp, None)?),
                                None => None,
                            };
                            let mask = self.eval_mask(layer.mask_port)?;
                            self.enc.push_layer(
                                &PsdLayerMeta {
                                    name,
                                    offset,
                                    blend_mode,
                                    opacity,
                                    visible: layer.visible,
                                    locked: layer.locked,
                                    clipping: is_clip_child,
                                },
                                branch_img.as_ref().map(|i| &i.px),
                                mask.as_ref(),
                                self.mon,
                            )?;
                            drop(branch_img);
                            drop(mask);
                            self.sync_rle_lease()?;
                        }
                        LayerKind::Pixel
                        | LayerKind::Image
                        | LayerKind::Text
                        | LayerKind::Shape => {
                            let offset = offset_to_i32(layer.offset)?;
                            let branch_img = match layer.branch_tail {
                                Some(bp) if !self.is_transparent_blank(bp, &by_id) => {
                                    Some(self.render_port(bp, None)?)
                                }
                                _ => None,
                            };
                            let mask = self.eval_mask(layer.mask_port)?;
                            self.enc.push_layer(
                                &PsdLayerMeta {
                                    name,
                                    offset,
                                    blend_mode,
                                    opacity,
                                    visible: layer.visible,
                                    locked: layer.locked,
                                    clipping: is_clip_child,
                                },
                                branch_img.as_ref().map(|i| &i.px),
                                mask.as_ref(),
                                self.mon,
                            )?;
                            drop(branch_img);
                            drop(mask);
                            self.sync_rle_lease()?;
                        }
                        LayerKind::Adjustment if !layer.standalone => {
                            // 非表示の `SelectionTransform`（`composite = "mix"`）は Over 焼き込みできないためスキップ
                            if layer.selection_transform {
                                continue;
                            }
                            // ADR-249 (7) 承認案 E1：
                            // 調整本体ブランチ `op_chain(prev)`（`node.inputs[1]`）を画素レイヤーへ焼き込み、
                            // 元の合成モード・不透明度・ユーザーマスク・クリッピング・可視フラグをそのまま付与する
                            let top_port = by_id
                                .get(&lid)
                                .and_then(|n| n.inputs.get(1).copied())
                                .ok_or_else(|| {
                                EngineError::Internal("調整レイヤーの本体入力がありません".into())
                            })?;
                            let baked = self.render_port(top_port, None)?;
                            let mask = self.eval_mask(layer.mask_port)?;
                            self.enc.push_layer(
                                &PsdLayerMeta {
                                    name,
                                    offset: (0, 0),
                                    blend_mode,
                                    opacity,
                                    visible: layer.visible,
                                    locked: layer.locked,
                                    clipping: is_clip_child,
                                },
                                Some(&baked.px),
                                mask.as_ref(),
                                self.mon,
                            )?;
                            drop(baked);
                            drop(mask);
                            self.sync_rle_lease()?;
                        }
                        LayerKind::Adjustment => {
                            // 非バリアの単独操作（不透明下地上の調整・フィルタ等）：適用後出力を画素レイヤーへ焼き込む。
                            // 非表示または非表示グループ配下の幾何変換・色変換・消去系・アルファ付き単独操作は
                            // 強制有効化してもキャンバス整合しないためスキップする（監査 C2）。
                            if (!layer.visible || ancestor_hidden)
                                && !self.can_bake_hidden_standalone(layer, &by_id)
                            {
                                continue;
                            }
                            let force = (!layer.visible).then_some(lid);
                            let baked = self.render_port(PortRef::Node { id: lid }, force)?;
                            self.enc.push_layer(
                                &PsdLayerMeta {
                                    name,
                                    offset: (0, 0),
                                    blend_mode: LayerBlendMode::Normal,
                                    opacity: 255,
                                    visible: layer.visible,
                                    locked: layer.locked,
                                    clipping: is_clip_child,
                                },
                                Some(&baked.px),
                                None,
                                self.mon,
                            )?;
                            drop(baked);
                            self.sync_rle_lease()?;
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

fn offset_to_i32(off: kura_engine::geom::IPoint) -> std::result::Result<(i32, i32), EngineError> {
    let x = i32::try_from(off.x)
        .map_err(|_| EngineError::Limit("レイヤーの X 座標が範囲外です".into()))?;
    let y = i32::try_from(off.y)
        .map_err(|_| EngineError::Limit("レイヤーの Y 座標が範囲外です".into()))?;
    Ok((x, y))
}

fn default_layer_name(layer: &ParsedLayer) -> String {
    if let Some(n) = &layer.name
        && !n.is_empty()
    {
        return n.clone();
    }
    match layer.kind {
        LayerKind::Pixel => "画素レイヤー".to_string(),
        LayerKind::Image => "画像レイヤー".to_string(),
        LayerKind::Text => "文字レイヤー".to_string(),
        LayerKind::Shape => "図形レイヤー".to_string(),
        LayerKind::Adjustment => layer
            .op_name
            .clone()
            .unwrap_or_else(|| "調整レイヤー".to_string()),
        LayerKind::IsolatedGroup | LayerKind::PassThroughGroup => "グループ".to_string(),
    }
}

// ===== ライブラリ書き出し用（ExportHandler）の staging 書き出し＆レイヤー文書判定 =====

/// ライブラリ書き出しの staging に作ったレイヤー付き PSD（ドロップ時に一時ファイルを削除）。
pub(crate) struct StagedPsd {
    path: PathBuf,
    hash: [u8; 32],
    size: u64,
    /// 描画元として読み取った現行版（`items.hash`）のハッシュ。
    source_hash: [u8; 32],
}

impl StagedPsd {
    pub(crate) fn part(&self) -> &Path {
        &self.path
    }

    pub(crate) fn out_hash(&self) -> [u8; 32] {
        self.hash
    }

    pub(crate) fn out_size(&self) -> u64 {
        self.size
    }

    pub(crate) fn source_hash(&self) -> [u8; 32] {
        self.source_hash
    }
}

impl Drop for StagedPsd {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

struct ExportJobMonitor<'a> {
    ctx: &'a dyn UnitCx,
}

impl Monitor for ExportJobMonitor<'_> {
    fn canceled(&self) -> bool {
        !matches!(self.ctx.control(), Control::Continue)
    }
}

/// ライブラリ書き出しジョブから 1 アイテムをレイヤー付き PSD として staging へ書き出す（M22 段 4）。
///
/// - 現行版（ヘッド）がレイヤー文書を持つ場合はそのレイヤー構造・固定素材・調整焼き込みをすべて保つ。
/// - 未編集の 1 コマ多層 Aseprite はレイヤー展開して書き出す。
/// - 通常の 1 枚画像（PNG・JPEG 等）も 1 レイヤー PSD として安全に書き出す（複数選択一括対応）。
pub(crate) fn export_item_to_psd_staged(
    engine: Option<&Arc<EngineServices>>,
    ctx: &dyn UnitCx,
    item_id: i64,
    interactive: bool,
) -> Result<Flow<StagedPsd>> {
    let engine = engine
        .cloned()
        .ok_or_else(|| CoreError::Unsupported("このライブラリでは PSD を書き出せません".into()))?;
    let library = ctx.library();
    let runtime = engine.runtime()?.clone();
    let limits = runtime.bulk(|e| e.limits().clone());

    let head = library
        .db()
        .read(|c| versions::head(c, item_id))?
        .ok_or_else(|| CoreError::NotFound(format!("アイテム {item_id}")))?;
    let mut graph = batch::head_doc(library.db(), &runtime, item_id, head.version)?;

    let class = if interactive {
        Class::Interactive
    } else {
        Class::Bulk
    };
    let mon = ExportJobMonitor { ctx };
    let stop_from_control = |ctx: &dyn UnitCx| match ctx.control() {
        Control::Pause => Some(JobEnd::Paused),
        Control::Cancel => Some(JobEnd::Canceled { result_json: None }),
        Control::Continue => None,
    };

    // 文書なし（未編集のバージョン 0、またはバージョン 0 へ戻した現行版）の 1 コマ Aseprite / PSD なら
    // レイヤー展開グラフへ変換して書き出す（監査 M3：head.version によらず head_doc_id.is_none() で統一）
    let head_doc_id = library
        .db()
        .read(|c| versions::get(c, item_id, head.version))?
        .and_then(|v| v.doc_id);
    if head_doc_id.is_none()
        && let Some(orig) = library.db().read(|c| versions::original(c, item_id))?
        && let Some(fmt) = format_id(&orig.ext)
        && matches!(fmt, "psd" | "aseprite")
    {
        let orig_path = library.layout().content_path(&orig.hash, &orig.ext);
        let file_len = std::fs::metadata(&orig_path).map(|m| m.len()).unwrap_or(0);
        let codecs = engine.codecs();
        let work = codecs.shape_work_bytes(fmt, file_len);
        let shape_lease = match runtime.budget().acquire(work, class, &mon) {
            Ok(l) => l,
            Err(e) if matches!(e.root(), EngineError::Canceled) => {
                if let Some(end) = stop_from_control(ctx) {
                    return Ok(Flow::Stop(end));
                }
                return Err(from_engine("レイヤー構造を読むメモリを確保できません", e));
            }
            Err(e) => return Err(from_engine("レイヤー構造を読むメモリを確保できません", e)),
        };
        let unfolded = unfold_initial_layers(&orig_path, fmt, &limits);
        drop(shape_lease);
        match unfolded {
            Ok(Some(unfolded)) => graph = unfolded.graph,
            Ok(None) => {}
            Err(EditorError::Canceled) => {
                if let Some(end) = stop_from_control(ctx) {
                    return Ok(Flow::Stop(end));
                }
                return Err(CoreError::Invalid(
                    "レイヤー構造の読み込みを中止しました".into(),
                ));
            }
            Err(EditorError::TooLarge(m)) => return Err(CoreError::TooLarge(m)),
            Err(EditorError::Invalid { message, .. }) => return Err(CoreError::Invalid(message)),
            Err(EditorError::Core(c)) => return Err(c),
            Err(other) => {
                return Err(CoreError::Invalid(format!(
                    "レイヤー構造を読み込めません: {other}"
                )));
            }
        }
    }

    let output_id = graph.outputs.first().map_or(OutputId(0), |o| o.id);
    let mut loaded = match Saver::new(engine).load_graph_inputs_for_export(
        ctx,
        item_id,
        &graph,
        output_id,
        interactive,
    )? {
        Flow::Go(l) => l,
        Flow::Stop(end) => return Ok(Flow::Stop(end)),
    };

    let staging_dir = library.layout().staging_dir();
    std::fs::create_dir_all(&staging_dir)?;
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let stage_path = staging_dir.join(format!(
        "export-psd-{}-{}-{seq}.psd.part",
        ctx.tag(),
        item_id
    ));
    let res = export_graph_to_psd_file_with_lease(
        &runtime,
        &graph,
        output_id,
        &loaded.inputs,
        &loaded.shapes,
        &stage_path,
        &mut loaded.lease,
        loaded.input_bytes,
        &mon,
    );
    drop(loaded);

    match res {
        Ok(written) => {
            let hash = hash_file(&stage_path)?;
            Ok(Flow::Go(StagedPsd {
                path: stage_path,
                hash,
                size: written.size_bytes,
                source_hash: head.hash,
            }))
        }
        Err(e) if matches!(e.root(), EngineError::Canceled) => {
            let _ = std::fs::remove_file(&stage_path);
            let Some(end) = stop_from_control(ctx) else {
                return Err(from_engine("レイヤー付き PSD を書き出せません", e));
            };
            Ok(Flow::Stop(end))
        }
        Err(e) => {
            let _ = std::fs::remove_file(&stage_path);
            Err(from_engine("レイヤー付き PSD を書き出せません", e))
        }
    }
}

/// 128 バイトの先頭ヘッダだけで Aseprite のマジック（`0xA5E0`）と 1 コマ静止画かを確認する。
/// 2 コマ以上のアニメーション Aseprite でファイル全量を RAM へ読むのを防ぐ（監査 M1）。
fn aseprite_is_single_frame_header(path: &Path) -> bool {
    use std::io::Read;
    let Ok(mut f) = File::open(path) else {
        return false;
    };
    let mut hdr = [0u8; 8];
    if f.read_exact(&mut hdr).is_err() {
        return false;
    }
    let magic = u16::from_le_bytes([hdr[4], hdr[5]]);
    let frames = u16::from_le_bytes([hdr[6], hdr[7]]);
    magic == 0xA5E0 && frames == 1
}

/// DB ロック解放後に、候補の未編集（またはバージョン 0 戻し）PSD / 1 コマ Aseprite ファイルが
/// レイヤー構造を持つかをメモリ予算管理下で検査する（監査 M1）。
pub(crate) fn file_candidate_has_layers(
    path: &Path,
    fmt: &str,
    engine: Option<&Arc<EngineServices>>,
) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    if fmt == "aseprite" && !aseprite_is_single_frame_header(path) {
        return false;
    }
    let (limits, _lease) = if let Some(eng) = engine
        && let Ok(rt) = eng.runtime()
    {
        let work = eng.codecs().shape_work_bytes(fmt, meta.len());
        let Ok(Some(lease)) = rt.budget().try_acquire(work, Class::Interactive) else {
            return false;
        };
        let lim = rt.preview(|e| e.limits().clone());
        (lim, Some(lease))
    } else {
        (kura_engine::Limits::default(), None)
    };
    match fmt {
        "psd" => kura_engine::codec::psd::inspect_layers_path(path, &limits)
            .ok()
            .flatten()
            .is_some(),
        "aseprite" => kura_engine::codec::aseprite::inspect_layers_path(path, &limits)
            .ok()
            .flatten()
            .is_some(),
        _ => false,
    }
}
