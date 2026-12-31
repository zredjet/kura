//! エディタ出力 DTO（状態・差分・表示・比較・レイヤーツリー・保存/バージョン・ヒストグラム・水平線・`edit_ops()`）。

use kura_core::edit::HorizonSuggestion;
use kura_core::edit::editor::{
    self, ChangedTiles, CompareViewOutcome, DisplayColorSpace, DisplayHistogram, DocDelta,
    DraftInfo, EditorError, FrameInfo, HistogramTarget, ImageCompare, ImageCompareMapping,
    ImageCompareView, ImageNodeInfo, ImageViewInfo, LayerImportWarning, LayerSummary, LayerTree,
    NodeSummary, Opened, Problem, ProblemCode, Rejected, Sampled, SaveStarted, SourceInfo, Status,
    StepOutcome, UnmanagedColorProfile, VersionSummary, ViewInfo, ViewOutcome,
};
use kura_core::edit::save::{PendingSave, PendingSaveMode};
use kura_engine::Issue;
use kura_engine::doc::{NodeId, NodeMeta, OutputSpec, PortRef};
use kura_engine::op::OpDescriptor;
use kura_engine::specta_types::JsonValue;
use serde::{Deserialize, Serialize};
use specta::Type;

use super::audio_dto::{EditAudioLengthsDto, EditAudioSourceDto, EditAudioViewDto};
use super::input_dto::{
    EditChainTargetDto, EditLayerInterpolationDto, EditLayerKindDto, EditLayerModeDto,
};
use super::selection_dto::{EditPointDto, EditSelectionDto};
use crate::dto::JobStateDto;
use crate::error::{AppError, AppErrorCode};

/// エディタの状態。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditStatusDto {
    /// 今の文書の番号（仮の値があればその番号）。タイルはこの番号で取る。
    pub rev: u64,
    /// 確定したヘッドの番号。
    pub head: u64,
    pub provisional: bool,
    pub can_undo: bool,
    pub can_redo: bool,
    /// 確定したヘッドが保存したものと違う（閉じるときに確認する）。
    pub dirty: bool,
    /// 動いている保存のジョブ（終わったら `edit_view` で状態を取り直す）。
    pub saving: Option<i64>,
    /// バージョンに戻したので開き直す。
    pub needs_reopen: bool,
}

impl From<Status> for EditStatusDto {
    fn from(s: Status) -> Self {
        Self {
            rev: s.rev,
            head: s.head,
            provisional: s.provisional,
            can_undo: s.can_undo,
            can_redo: s.can_redo,
            dirty: s.dirty,
            saving: s.saving,
            needs_reopen: s.needs_reopen,
        }
    }
}

/// 追記だけの配列の引数の数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct EditLogDto {
    pub field: String,
    pub count: u64,
}

/// ノードの要約。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
pub struct EditNodeDto {
    pub id: u32,
    pub op: String,
    pub v: u16,
    pub enabled: bool,
    /// 入力ポート列（M21 段 4。メインチェーン単位・マスク付き操作の構造識別に使う）。
    pub inputs: Vec<PortRef>,
    /// 正規の形の引数（追記だけの配列は `[]`。要素の数は `log`）。
    #[specta(type = JsonValue)]
    pub params: serde_json::Value,
    pub log: Option<EditLogDto>,
    /// 描画に影響しないノードのメタ情報（M22 段 1）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub meta: Option<NodeMeta>,
}

impl From<NodeSummary> for EditNodeDto {
    fn from(n: NodeSummary) -> Self {
        Self {
            id: n.id.0,
            op: n.op,
            v: n.v,
            enabled: n.enabled,
            inputs: n.inputs,
            params: n.params,
            log: n.log.map(|l| EditLogDto {
                field: l.field,
                count: u64::try_from(l.count).unwrap_or(u64::MAX),
            }),
            meta: n.meta,
        }
    }
}

/// 文書の差分（前に返した文書から）。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
pub struct EditDocDeltaDto {
    /// 差分の元の rev（null は全体：`nodes` にすべてのノード）。
    pub base: Option<u64>,
    /// 今のノードの並び。ここにないノードは消えた。
    pub order: Vec<u32>,
    /// 足した・変わったノード。
    pub nodes: Vec<EditNodeDto>,
    /// 出力（変わったときだけ）。
    pub outputs: Option<Vec<OutputSpec>>,
}

impl From<DocDelta> for EditDocDeltaDto {
    fn from(d: DocDelta) -> Self {
        Self {
            base: d.base,
            order: d.order.into_iter().map(|n| n.0).collect(),
            nodes: d.nodes.into_iter().map(Into::into).collect(),
            outputs: d.outputs,
        }
    }
}

/// フレームの矩形（レベルの座標）と表示時間。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditFrameDto {
    pub index: u32,
    pub x: i64,
    pub y: i64,
    pub w: u32,
    pub h: u32,
    pub duration_ms: Option<u32>,
}

impl From<FrameInfo> for EditFrameDto {
    fn from(f: FrameInfo) -> Self {
        Self {
            index: f.index,
            x: f.rect.x,
            y: f.rect.y,
            w: f.rect.w,
            h: f.rect.h,
            duration_ms: f.duration_ms,
        }
    }
}

/// フレームの変わったタイル（`[tx, ty]`。フレームの画像の座標）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct EditFrameTilesDto {
    pub frame: u32,
    pub tiles: Vec<[u32; 2]>,
}

/// 変わったタイル。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum EditChangedDto {
    /// すべて取り直す（最初の表示・レベルや形が変わった）。
    All,
    /// このタイルだけ取り直す（空なら何も変わっていない）。
    Tiles { frames: Vec<EditFrameTilesDto> },
}

impl From<ChangedTiles> for EditChangedDto {
    fn from(c: ChangedTiles) -> Self {
        match c {
            ChangedTiles::All => Self::All,
            ChangedTiles::Tiles(t) => Self::Tiles {
                frames: t
                    .into_iter()
                    .map(|(frame, tiles)| EditFrameTilesDto { frame, tiles })
                    .collect(),
            },
        }
    }
}

/// 表示した結果：種類ごとの和（`type` で分ける）。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum EditViewDto {
    Image(Box<EditImageViewDto>),
    /// 音声（Box に入れる：画像の結果より大きい）。
    Audio(Box<EditAudioViewDto>),
}

impl From<ViewInfo> for EditViewDto {
    fn from(v: ViewInfo) -> Self {
        match v {
            ViewInfo::Image(v) => Self::Image(Box::new((*v).into())),
            ViewInfo::Audio(v) => Self::Audio(Box::new((*v).into())),
        }
    }
}

/// 画面へ出す色空間（CanvasRenderingContext2D の `colorSpace` にそのまま渡す）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "kebab-case")]
pub enum EditColorSpaceDto {
    Srgb,
    DisplayP3,
}

impl From<DisplayColorSpace> for EditColorSpaceDto {
    fn from(c: DisplayColorSpace) -> Self {
        match c {
            DisplayColorSpace::Srgb => Self::Srgb,
            DisplayColorSpace::DisplayP3 => Self::DisplayP3,
        }
    }
}

/// 表示を sRGB で代替している非対応 ICC プロファイルの情報。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditUnmanagedColorProfileDto {
    pub name: Option<String>,
}

impl From<UnmanagedColorProfile> for EditUnmanagedColorProfileDto {
    fn from(p: UnmanagedColorProfile) -> Self {
        Self { name: p.name }
    }
}

/// 画像ドキュメントの各ノードの形式遷移・座標逆写像可否（M19 段 7・M24 段 5）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditImageNodeInfoDto {
    pub id: u32,
    pub in_format: Option<String>,
    pub out_format: Option<String>,
    pub mappable_from_output: bool,
    /// 入力 0 の等倍幅（確定時。平坦メインチェーン末尾の自由変形／ワープ再編集 0px 基準復元用）。
    #[specta(optional)]
    pub in_width: Option<u64>,
    /// 入力 0 の等倍高さ（確定時）。
    #[specta(optional)]
    pub in_height: Option<u64>,
}

impl From<ImageNodeInfo> for EditImageNodeInfoDto {
    fn from(n: ImageNodeInfo) -> Self {
        Self {
            id: n.id.0,
            in_format: n.in_format,
            out_format: n.out_format,
            mappable_from_output: n.mappable_from_output,
            in_width: n.in_width,
            in_height: n.in_height,
        }
    }
}

/// 比較表示の対象（`edit_compare_view` 用。M19 段 7）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
pub enum EditImageCompareDto {
    /// 文書の入力 0（元）。
    Original,
    /// 指定ノードの入力 0（選んだ操作の直前）。
    NodeInput { node: u32 },
}

impl From<EditImageCompareDto> for ImageCompare {
    fn from(c: EditImageCompareDto) -> Self {
        match c {
            EditImageCompareDto::Original => Self::Original,
            EditImageCompareDto::NodeInput { node } => Self::NodeInput(NodeId(node)),
        }
    }
}

/// 比較対象座標 → 通常出力座標の軸平行アフィン対応（`x_out = scaleX * x_cmp + offsetX`）。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditCompareMappingDto {
    pub scale_x: f64,
    pub scale_y: f64,
    pub offset_x: f64,
    pub offset_y: f64,
}

impl From<ImageCompareMapping> for EditCompareMappingDto {
    fn from(m: ImageCompareMapping) -> Self {
        Self {
            scale_x: m.scale_x,
            scale_y: m.scale_y,
            offset_x: m.offset_x,
            offset_y: m.offset_y,
        }
    }
}

/// 比較表示した結果（`/edit/{session}/compare/{key}/{level}/{frame}/{tx}/{ty}` でタイルを取る）。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditImageCompareViewDto {
    pub key: String,
    pub rev: u64,
    pub level: u8,
    pub fallback: Option<String>,
    pub full_width: u64,
    pub full_height: u64,
    pub width: u64,
    pub height: u64,
    pub frames: Vec<EditFrameDto>,
    pub format: Option<String>,
    pub color_space: EditColorSpaceDto,
    pub tile: u32,
    pub changed: EditChangedDto,
    pub mapping: Option<EditCompareMappingDto>,
    pub ms: f64,
}

impl From<ImageCompareView> for EditImageCompareViewDto {
    fn from(v: ImageCompareView) -> Self {
        Self {
            key: v.key,
            rev: v.rev,
            level: v.level,
            fallback: v.fallback,
            full_width: v.full.0,
            full_height: v.full.1,
            width: v.canvas.0,
            height: v.canvas.1,
            frames: v.frames.into_iter().map(Into::into).collect(),
            format: v.format,
            color_space: v.color_space.into(),
            tile: v.tile,
            changed: v.changed.into(),
            mapping: v.mapping.map(Into::into),
            ms: v.ms,
        }
    }
}

/// 独立 IPC `edit_compare_view` の結果（M19 段 7）。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum EditCompareViewResultDto {
    Shown { view: Box<EditImageCompareViewDto> },
    Superseded,
    Failed { problem: EditProblemDto },
}

impl From<CompareViewOutcome> for EditCompareViewResultDto {
    fn from(o: CompareViewOutcome) -> Self {
        match o {
            CompareViewOutcome::Shown(v) => Self::Shown {
                view: Box::new((*v).into()),
            },
            CompareViewOutcome::Superseded => Self::Superseded,
            CompareViewOutcome::Failed(p) => Self::Failed { problem: p.into() },
        }
    }
}

/// レイヤー 1 行の要約（`EditLayerTreeDto.layers`。M22 段 2）。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditLayerSummaryDto {
    pub id: u32,
    pub kind: EditLayerKindDto,
    pub parent: Option<u32>,
    pub chain: EditChainTargetDto,
    pub index_in_chain: u32,
    pub clipped: bool,
    pub clipped_base: bool,
    pub depth: u8,
    pub name: Option<String>,
    pub locked: bool,
    pub visible: bool,
    pub mode: EditLayerModeDto,
    pub opacity: f64,
    pub offset: EditPointDto,
    pub width: Option<u64>,
    pub height: Option<u64>,
    /// ブランチ出力ポートの画素形式名（`rgba8`・`rgb8`・`gray8`・`indexed8` 等。M23 段 5）。
    pub format: Option<String>,
    pub op_node: Option<u32>,
    pub op_name: Option<String>,
    pub mask_node: Option<u32>,
    pub has_mask: bool,
    /// マスクブランチが下地画素を参照する操作（`mask.wand` / `mask.color_range`）を含むか（M27-2）。
    #[specta(optional)]
    pub mask_reads_prev_pixels: bool,
    pub resize_node: Option<u32>,
    pub interpolation: Option<EditLayerInterpolationDto>,
    /// ブランチ末尾の有効・排他 `image.transform` ノード ID（M24 段 4）。
    pub transform_node: Option<u32>,
    /// ブランチ末尾の有効・排他 `image.warp` ノード ID（M24 段 4）。
    pub warp_node: Option<u32>,
    /// ブランチ末尾の有効・排他 `image.liquify` ノード ID（M24 段 4）。
    pub liquify_node: Option<u32>,
    /// `transform_node` / `warp_node` 入力 0 の等倍幅（非破壊再編集の 0px 基準復元用。M24 段 5）。
    #[specta(optional)]
    pub transform_base_width: Option<u64>,
    /// `transform_node` / `warp_node` 入力 0 の等倍高さ（非破壊再編集の 0px 基準復元用。M24 段 5）。
    #[specta(optional)]
    pub transform_base_height: Option<u64>,
    pub paint_node: Option<u32>,
    pub fixed_input: Option<u16>,
    pub standalone: bool,
    /// 文字レイヤーの `text.render` ノード ID（M25 段 4）。
    #[specta(optional)]
    pub text_node: Option<u32>,
    /// 図形レイヤーの `shape.render` ノード ID（M25 段 4）。
    #[specta(optional)]
    pub shape_node: Option<u32>,
    /// ブランチ末尾の排他 `layer.effects` ノード ID（有効・無効とも吸収。M25 段 4）。
    #[specta(optional)]
    pub effects_node: Option<u32>,
    /// `effects_node` が存在し有効かつ 1 つ以上の実効効果を持つか（`fx` バッジ用。M25 段 4）。
    #[specta(optional)]
    pub effects_enabled: bool,
    /// `effects_node` 有効時の実拡張量 `[left, top, right, bottom]`（無効・不在時は `null`。M25 段 4）。
    #[specta(optional)]
    pub effects_pad: Option<[u32; 4]>,
    /// 文字レイヤーのアンカー基準原点 `[originX, originY]`（M25 段 4）。
    #[specta(optional)]
    pub text_origin: Option<[i64; 2]>,
    /// 文字レイヤーが参照する固定フォント群 `[主フォント, 補助1..=7]` の BLAKE3 16 進ハッシュ列（M25 段 5）。
    #[specta(optional)]
    pub text_font_hashes: Option<Vec<String>>,
    /// 図形レイヤーの切り出し原点 `[originX, originY]`（M25 段 4）。
    #[specta(optional)]
    pub shape_origin: Option<[i64; 2]>,
    /// ブランチに 1 つ以上の有効な下流変形が付いているか（M25 段 4）。
    #[specta(optional)]
    pub has_downstream_transform: bool,
    /// 単一 ML ルートを持つ `edit_ml_assets` 由来マスクの生成器識別子（例 `"vision.foreground/1"`・`"vision.person/1"`。M26 段 3）。
    #[specta(optional)]
    pub ml_mask_generator: Option<String>,
    /// 単一 ML ルートの由来 `input_key` と現入力が食い違っているか（M26 段 3）。
    #[specta(optional)]
    pub ml_mask_stale: bool,
    /// `coreml.lama/1` 修復パッチレイヤーの生成器識別子（M32b-2）。
    #[specta(optional)]
    pub ml_patch_generator: Option<String>,
    /// 修復パッチの由来 `input_key` と現入力が食い違っているか（M32b-2）。
    #[specta(optional)]
    pub ml_patch_stale: bool,
}

impl From<LayerSummary> for EditLayerSummaryDto {
    fn from(l: LayerSummary) -> Self {
        Self {
            id: l.id.0,
            kind: l.kind.into(),
            parent: l.parent.map(|n| n.0),
            chain: l.chain.into(),
            index_in_chain: u32::try_from(l.index_in_chain).unwrap_or(u32::MAX),
            clipped: l.clipped,
            clipped_base: l.clipped_base,
            depth: l.depth,
            name: l.name,
            locked: l.locked,
            visible: l.visible,
            mode: l.mode.into(),
            opacity: l.opacity,
            offset: EditPointDto {
                x: l.offset.x,
                y: l.offset.y,
            },
            width: l.width,
            height: l.height,
            format: l.format,
            op_node: l.op_node.map(|n| n.0),
            op_name: l.op_name,
            mask_node: l.mask_node.map(|n| n.0),
            has_mask: l.has_mask,
            mask_reads_prev_pixels: l.mask_reads_prev_pixels,
            resize_node: l.resize_node.map(|n| n.0),
            interpolation: l.interpolation.map(Into::into),
            transform_node: l.transform_node.map(|n| n.0),
            warp_node: l.warp_node.map(|n| n.0),
            liquify_node: l.liquify_node.map(|n| n.0),
            transform_base_width: l.transform_base_width,
            transform_base_height: l.transform_base_height,
            paint_node: l.paint_node.map(|n| n.0),
            fixed_input: l.fixed_input.map(|i| i.0),
            standalone: l.standalone,
            text_node: l.text_node.map(|n| n.0),
            shape_node: l.shape_node.map(|n| n.0),
            effects_node: l.effects_node.map(|n| n.0),
            effects_enabled: l.effects_enabled,
            effects_pad: l.effects_pad,
            text_origin: l.text_origin,
            text_font_hashes: l.text_font_hashes,
            shape_origin: l.shape_origin,
            has_downstream_transform: l.has_downstream_transform,
            ml_mask_generator: l.ml_mask_generator,
            ml_mask_stale: l.ml_mask_stale,
            ml_patch_generator: l.ml_patch_generator,
            ml_patch_stale: l.ml_patch_stale,
        }
    }
}

/// 画像文書のレイヤー階層ツリー（`EditImageViewDto.layers`。M22 段 2・M23 段 4・M24 段 4）。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditLayerTreeDto {
    pub root_input: PortRef,
    /// 背景（`root_input`）直後に接続された非破壊描画・修正ノード ID（存在しなければ `null`）。
    pub root_paint_node: Option<u32>,
    /// 背景プリアンブル末尾の有効な `image.transform`（`canvas: keep`）ノード ID（M24 段 4）。
    pub root_transform_node: Option<u32>,
    /// 背景プリアンブル末尾の有効な `image.warp`（`canvas: keep`）ノード ID（M24 段 4）。
    pub root_warp_node: Option<u32>,
    /// 背景プリアンブル末尾の `image.liquify` ノード ID（M24 段 4）。
    pub root_liquify_node: Option<u32>,
    /// 背景（`root_input`）がアルファチャンネルを持つか（不透明背景で消しゴム警告を出す判定用）。
    pub root_has_alpha: bool,
    /// 背景（`root_input`）の画素形式名（`rgba8`・`rgb8`・`gray8`・`indexed8` 等。M23 段 5）。
    pub root_format: Option<String>,
    pub canvas_width: u64,
    pub canvas_height: u64,
    pub layers: Vec<EditLayerSummaryDto>,
}

impl From<LayerTree> for EditLayerTreeDto {
    fn from(t: LayerTree) -> Self {
        Self {
            root_input: t.root_input,
            root_paint_node: t.root_paint_node.map(|n| n.0),
            root_transform_node: t.root_transform_node.map(|n| n.0),
            root_warp_node: t.root_warp_node.map(|n| n.0),
            root_liquify_node: t.root_liquify_node.map(|n| n.0),
            root_has_alpha: t.root_has_alpha,
            root_format: t.root_format,
            canvas_width: t.canvas.0,
            canvas_height: t.canvas.1,
            layers: t.layers.into_iter().map(Into::into).collect(),
        }
    }
}

/// 画像の表示した結果。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditImageViewDto {
    pub rev: u64,
    /// 描いたレベル（0 は等倍。レベル k は各軸 ⌈n/2^k⌉）。タイルの URL の `{level}`。
    pub level: u8,
    /// 求めたレベルからレベル 0 に落ちた理由。
    pub fallback: Option<String>,
    /// 等倍の出力の大きさ。
    pub full_width: u64,
    pub full_height: u64,
    /// レベルのキャンバスの大きさ。
    pub width: u64,
    pub height: u64,
    pub frames: Vec<EditFrameDto>,
    /// 画素の形式（`rgba8` など）。タイルは形式によらず RGBA8。
    pub format: Option<String>,
    /// 表示する色空間（`"srgb"` または `"display-p3"`）。
    pub color_space: EditColorSpaceDto,
    /// 非対応 ICC プロファイルのため sRGB で代替表示しているときの情報（警告欄用。保存は止めない）。
    pub unmanaged_color_profile: Option<EditUnmanagedColorProfileDto>,
    /// 出力につながる各ノードの形式遷移・座標逆写像可否（M19 段 7）。
    pub nodes: Vec<EditImageNodeInfoDto>,
    /// 1 枚画像のレイヤー階層ツリー（M22 段 2）。
    #[specta(optional)]
    pub layers: Option<EditLayerTreeDto>,
    /// 親メインチェーン（入力 0 → 出力 0）上に `SpaceMap::Reset`（自由変形・遠近の補正・ワープ・ゆがみ等）があるか（M24 段 4）。
    pub space_reset: bool,
    /// タイルの 1 辺（256）。
    pub tile: u32,
    pub changed: EditChangedDto,
    pub meta_changed: bool,
    pub warnings: Vec<Issue>,
    pub drawn_nodes: u64,
    /// 描くのにかかった時間（ミリ秒）。
    pub ms: f64,
}

impl From<ImageViewInfo> for EditImageViewDto {
    fn from(v: ImageViewInfo) -> Self {
        Self {
            rev: v.rev,
            level: v.level,
            fallback: v.fallback,
            full_width: v.full.0,
            full_height: v.full.1,
            width: v.canvas.0,
            height: v.canvas.1,
            frames: v.frames.into_iter().map(Into::into).collect(),
            format: v.format,
            color_space: v.color_space.into(),
            unmanaged_color_profile: v.unmanaged_color_profile.map(Into::into),
            nodes: v.nodes.into_iter().map(Into::into).collect(),
            layers: v.layers.map(Into::into),
            space_reset: v.space_reset,
            tile: v.tile,
            changed: v.changed.into(),
            meta_changed: v.meta_changed,
            warnings: v.warnings,
            drawn_nodes: v.drawn_nodes,
            ms: v.ms,
        }
    }
}

/// 拒否・失敗（指摘はノード・引数つき）。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
pub struct EditProblemDto {
    pub code: AppErrorCode,
    pub message: String,
    pub issues: Vec<Issue>,
}

fn problem_code(c: ProblemCode) -> AppErrorCode {
    match c {
        ProblemCode::Invalid => AppErrorCode::Invalid,
        ProblemCode::TooLarge => AppErrorCode::TooLarge,
        ProblemCode::Busy => AppErrorCode::Busy,
        ProblemCode::ToolMissing => AppErrorCode::ToolMissing,
        ProblemCode::ModelUnavailable => AppErrorCode::ModelUnavailable,
        ProblemCode::Conflict => AppErrorCode::Conflict,
        ProblemCode::Failed => AppErrorCode::Internal,
    }
}

impl From<Problem> for EditProblemDto {
    fn from(p: Problem) -> Self {
        Self {
            code: problem_code(p.code),
            message: p.message,
            issues: p.issues,
        }
    }
}

/// 表示の結果。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum EditViewOutcomeDto {
    Shown {
        view: EditViewDto,
    },
    /// 新しい要求に取って代わられた（適用した編集操作は残る。新しい要求の結果を待つ）。
    Superseded,
    /// 描けない（編集操作は適用されている。取り消せる）。
    Failed {
        problem: EditProblemDto,
    },
}

impl From<ViewOutcome> for EditViewOutcomeDto {
    fn from(v: ViewOutcome) -> Self {
        match v {
            ViewOutcome::Shown(view) => Self::Shown { view: view.into() },
            ViewOutcome::Superseded => Self::Superseded,
            ViewOutcome::Failed(p) => Self::Failed { problem: p.into() },
        }
    }
}

/// 拒否した編集操作（それより前の編集操作は該当し、後の編集操作は適用していない）。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
pub struct EditRejectedDto {
    pub index: u32,
    pub problem: EditProblemDto,
}

impl From<Rejected> for EditRejectedDto {
    fn from(r: Rejected) -> Self {
        Self {
            index: u32::try_from(r.index).unwrap_or(u32::MAX),
            problem: r.problem.into(),
        }
    }
}

/// 編集操作（と表示）の結果。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
pub struct EditStepResultDto {
    pub status: EditStatusDto,
    /// 足したノード。
    pub created: Vec<u32>,
    pub rejected: Option<EditRejectedDto>,
    pub doc: EditDocDeltaDto,
    pub view: EditViewOutcomeDto,
    /// 通知（保存が終わった・失敗した、など）。
    pub notices: Vec<String>,
    /// 1 枚画像エディタの現在の選択範囲要約（音声・フレーム列は null。M21 段 4）。
    pub selection: Option<EditSelectionDto>,
}

impl From<StepOutcome> for EditStepResultDto {
    fn from(o: StepOutcome) -> Self {
        Self {
            status: o.status.into(),
            created: o.created.into_iter().map(|n| n.0).collect(),
            rejected: o.rejected.map(Into::into),
            doc: o.doc.into(),
            view: o.view.into(),
            notices: o.notices,
            selection: o.selection.map(Into::into),
        }
    }
}

/// 下書きの有無。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditDraftDto {
    pub exists: bool,
    /// このまま保存できる（偽なら、保存すると Conflict：置いたあとに別の保存でアイテムが変わった）。
    pub fresh: bool,
    pub updated_at: Option<i64>,
    /// 下書きから開いた。
    pub opened: bool,
}

impl From<DraftInfo> for EditDraftDto {
    fn from(d: DraftInfo) -> Self {
        Self {
            exists: d.exists,
            fresh: d.fresh,
            updated_at: d.updated_at,
            opened: d.opened,
        }
    }
}

/// 元の形。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct EditSourceDto {
    /// `image`・`frames`・`audio`。
    pub kind: String,
    pub width: u64,
    pub height: u64,
    pub frames: Option<u64>,
    /// 画素の形式（`rgba8`・`indexed8` など）。ファイルの形式ではない（元のファイルの形式は `EditOpenedDto.originalFormat`）。
    pub format: Option<String>,
    /// 音声の元（音声だけ）。
    pub audio: Option<EditAudioSourceDto>,
}

impl From<SourceInfo> for EditSourceDto {
    fn from(s: SourceInfo) -> Self {
        Self {
            kind: s.kind.into(),
            width: s.width,
            height: s.height,
            frames: s.frames,
            format: s.format,
            audio: s.audio.map(Into::into),
        }
    }
}

/// PSD / Aseprite レイヤー展開時の未対応要素警告 DTO（M22 段 3。docs/editing.md §22.4）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditLayerImportWarningDto {
    /// 未対応要素の種別コード（`textLayer`・`smartObject`・`vectorMask`・`layerEffects`・
    /// `adjustmentOrFillLayer`・`blendMode`・`otherAttribute`）。
    pub kind: String,
    /// 対象レイヤー名（文書全体に関わる場合は null）。
    pub layer_name: Option<String>,
    /// 利用者向けの日本語説明。
    pub message: String,
}

impl From<LayerImportWarning> for EditLayerImportWarningDto {
    fn from(w: LayerImportWarning) -> Self {
        Self {
            kind: w.kind,
            layer_name: w.layer_name,
            message: w.message,
        }
    }
}

/// 開いた結果。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditOpenedDto {
    /// セッション（kura:// の `/edit/{session}/…` と、ほかのコマンドに渡す）。
    pub session: String,
    pub item_id: i64,
    pub base_version: i64,
    pub source: EditSourceDto,
    /// 元のファイルの形式の ID（`png`・`mp3` など。出力の形式の「元と同じ」が書く形式で、アイテムの今の拡張子とは違うことが
    /// ある：HEIC の元を PNG で保存したあとなど）。
    pub original_format: String,
    /// ドット絵として表示する（レベルは 0、拡大は最近傍・装置の画素の整数倍）。
    pub pixel_art: bool,
    pub draft: EditDraftDto,
    /// 開いたときの状態・文書（全体）・表示。
    pub result: EditStepResultDto,
    /// レシピの見本のモードで開いた（`edit_open_recipe`）。
    pub recipe: Option<EditRecipeDto>,
    /// PSD / 1 コマ Aseprite をレイヤー展開して開いたか（M22 段 3）。
    pub layers_unfolded: bool,
    /// レイヤー展開時に検出した未対応要素警告（M22 段 3。空なら問題なし）。
    pub layer_import_warnings: Vec<EditLayerImportWarningDto>,
}

/// レシピの見本のモードのフラグ（M14 段 7）：見本のアイテムの元にレシピを末尾に連結して開いた。下書きは置かず、アイテムに保存しない
/// （保存は `recipe_replace` でレシピへ）。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditRecipeDto {
    pub id: i64,
    pub name: String,
    pub description: String,
    /// レシピの結び付け（ノードはエディタの文書の ID に付け替えたもの）。
    pub bindings: Vec<kura_engine::recipe::Binding>,
    /// レシピが出力の形式を決めている（「元と同じ」でない）。
    pub with_format: bool,
    /// レシピの事前解析ステップ（M32a）。
    pub pre_steps: Vec<kura_engine::recipe::PreAnalysisStep>,
}

impl From<editor::RecipeSample> for EditRecipeDto {
    fn from(r: editor::RecipeSample) -> Self {
        Self {
            id: r.id,
            name: r.name,
            description: r.description,
            bindings: r.bindings,
            with_format: r.with_format,
            pre_steps: r.pre_steps,
        }
    }
}

impl From<Opened> for EditOpenedDto {
    fn from(o: Opened) -> Self {
        Self {
            session: o.session,
            item_id: o.item_id,
            base_version: o.base_version,
            source: o.source.into(),
            original_format: o.original_format,
            pixel_art: o.pixel_art,
            draft: o.draft.into(),
            result: o.outcome.into(),
            recipe: o.recipe.map(Into::into),
            layers_unfolded: o.layers_unfolded,
            layer_import_warnings: o
                .layer_import_warnings
                .into_iter()
                .map(Into::into)
                .collect(),
        }
    }
}

/// スポイトで取得した 1 画素。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
pub struct EditSampleDto {
    /// ストレートの RGBA8。
    pub rgba: [u8; 4],
    /// パレットの番号（Indexed8）。
    pub index: Option<u8>,
}

impl From<Sampled> for EditSampleDto {
    fn from(s: Sampled) -> Self {
        Self {
            rgba: s.rgba,
            index: s.index,
        }
    }
}

/// 保存を投入した結果。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditSaveStartedDto {
    /// 保存のジョブ（進み具合はジョブのイベント）。
    pub job: i64,
    pub status: EditStatusDto,
    /// 出力の形式を変えたときの文書の差分。
    pub doc: EditDocDeltaDto,
    /// 音声の上書き・バージョンに戻すの前後の長さ（素材の設定が新しい長さに合うかを比べる。ms では 1 ms 未満の切り詰めもレート変換も
    /// 同じになる）。画像・別名は null。文書を描けなくても null。
    pub lengths: Option<EditAudioLengthsDto>,
    /// 画像の上書き・バージョンに戻すで、親メインチェーン上の `SpaceMap::Reset` により素材設定（格子・ピボット）への影響通知が必要か（M24 段 4）。
    pub space_reset: bool,
}

impl From<SaveStarted> for EditSaveStartedDto {
    fn from(s: SaveStarted) -> Self {
        Self {
            job: s.job,
            status: s.status.into(),
            doc: s.doc.into(),
            lengths: s.lengths.map(|l| EditAudioLengthsDto {
                before: l.before.into(),
                after: l.after.into(),
            }),
            space_reset: s.space_reset,
        }
    }
}

/// バージョンの一覧の行。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditVersionDto {
    pub version: i64,
    /// `original`・`edit`・`revert`。
    pub kind: String,
    pub revert_to: Option<i64>,
    pub ext: String,
    pub format: Option<String>,
    pub size_bytes: i64,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub duration_ms: Option<i64>,
    /// `hold`・`waiting`・`kept`・`released`（実ファイルを持っているか）。
    pub file_state: String,
    pub created_at: i64,
}

impl From<VersionSummary> for EditVersionDto {
    fn from(v: VersionSummary) -> Self {
        Self {
            version: v.version,
            kind: v.kind.into(),
            revert_to: v.revert_to,
            ext: v.ext,
            format: v.format,
            size_bytes: v.size_bytes,
            width: v.width,
            height: v.height,
            duration_ms: v.duration_ms,
            file_state: v.file_state.into(),
            created_at: v.created_at,
        }
    }
}

impl From<EditorError> for AppError {
    fn from(err: EditorError) -> Self {
        let code = match &err {
            EditorError::NoSession | EditorError::NotFound(_) => AppErrorCode::NotFound,
            EditorError::Unavailable(_) => AppErrorCode::Internal,
            EditorError::Invalid { .. } | EditorError::Failed(_) => AppErrorCode::Invalid,
            EditorError::TooLarge(_) => AppErrorCode::TooLarge,
            EditorError::Busy(_) => AppErrorCode::Busy,
            EditorError::ToolMissing(_) => AppErrorCode::ToolMissing,
            EditorError::ModelUnavailable { .. } => AppErrorCode::ModelUnavailable,
            EditorError::Conflict(_) | EditorError::Mismatch(_) | EditorError::Canceled => {
                AppErrorCode::Conflict
            }
            // 保存する形式をこの環境で書けない（M13 段 3。フロントは形式を選ぶシートを出す）
            EditorError::FormatUnavailable { .. } => AppErrorCode::FormatUnavailable,
            // 前の保存が終わっていない（フロントは「前の保存が終わっていません」のシートを出す。ADR-189）
            EditorError::SavePending { .. } => AppErrorCode::SavePending,
            EditorError::Core(_) => AppErrorCode::Internal,
        };
        match err {
            EditorError::Core(core) => core.into(),
            other => Self::new(code, other.to_string()),
        }
    }
}

/// 操作のカタログ（bindings の定数 `EDIT_OPS`。今のバージョンの操作の ID・バージョン・入力・引数の記述（表示の条件つき））。
pub fn edit_ops() -> Vec<OpDescriptor> {
    match kura_engine::ops::registry() {
        Ok(r) => r.catalog(),
        Err(err) => {
            tracing::error!(%err, "操作の登録表を作れません");
            Vec::new()
        }
    }
}

/// 表示用ヒストグラムの対象（M19 段 7。省略時は最終出力全体）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
pub enum EditHistogramTargetDto {
    /// 文書の最終出力全体。
    Output,
    /// 指定ノードの入力 0 の全体（トーンカーブ・レベル補正の背景用）。
    NodeInput { node: u32 },
}

impl From<EditHistogramTargetDto> for HistogramTarget {
    fn from(t: EditHistogramTargetDto) -> Self {
        match t {
            EditHistogramTargetDto::Output => Self::Output,
            EditHistogramTargetDto::NodeInput { node } => Self::NodeInput(NodeId(node)),
        }
    }
}

/// 表示用ヒストグラム（M19 段 5・段 7。docs/editing.md §19.3）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditHistogramDto {
    /// 計算したときの文書の rev（フロントは古い rev の応答を破棄する）。
    pub rev: u64,
    /// 数えたフレーム（1 枚の画像は 0）。
    pub frame: u32,
    /// 対象ノード（出力全体なら null、ノード入力ならノード ID）。
    pub node: Option<u32>,
    pub r: Vec<u64>,
    pub g: Vec<u64>,
    pub b: Vec<u64>,
    pub y: Vec<u64>,
    /// 数えた画素の総数（アルファ 0 を除く）。
    pub count: u64,
}

impl From<DisplayHistogram> for EditHistogramDto {
    fn from(h: DisplayHistogram) -> Self {
        Self {
            rev: h.rev,
            frame: h.frame,
            node: h.node.map(|n| n.0),
            r: h.r.to_vec(),
            g: h.g.to_vec(),
            b: h.b.to_vec(),
            y: h.y.to_vec(),
            count: h.count,
        }
    }
}

/// 水平線検出の提案結果（`edit_detect_horizon`。M19 段 7）。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditHorizonDto {
    /// ノード入力を水平にするための回転角（度、`[-180, 180]`、時計回り正）。
    pub angle: f64,
    /// 検出器の信頼度（`0.0..=1.0`）。
    pub confidence: f32,
}

impl From<HorizonSuggestion> for EditHorizonDto {
    fn from(h: HorizonSuggestion) -> Self {
        Self {
            angle: h.angle_deg,
            confidence: h.confidence,
        }
    }
}

/// 終わっていない保存のジョブの向き。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    tag = "type"
)]
pub enum EditPendingSaveModeDto {
    Overwrite,
    /// 別名で保存（新しいアイテムの表示名）。
    SaveAs {
        title: String,
    },
    Revert,
}

/// 終わっていない保存のジョブ 1 件。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditPendingSaveDto {
    pub job: i64,
    pub item_id: i64,
    /// 保存しているアイテムの表示名（別名で保存では元にしたアイテム。行がなければ null）。
    pub item_title: Option<String>,
    pub mode: EditPendingSaveModeDto,
    pub state: JobStateDto,
    pub progress: Option<f64>,
    pub message: Option<String>,
}

impl From<PendingSave> for EditPendingSaveDto {
    fn from(p: PendingSave) -> Self {
        Self {
            job: p.job,
            item_id: p.item_id,
            item_title: p.item_title,
            mode: match p.mode {
                PendingSaveMode::Overwrite => EditPendingSaveModeDto::Overwrite,
                PendingSaveMode::SaveAs { title } => EditPendingSaveModeDto::SaveAs { title },
                PendingSaveMode::Revert => EditPendingSaveModeDto::Revert,
            },
            state: p.state.into(),
            progress: p.progress,
            message: p.message,
        }
    }
}
