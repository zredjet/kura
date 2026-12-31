//! 画像エディタ入力 DTO（矩形・ビューポート・変形/レイヤー/マスク/ハンドル補助型・保存モード）。

use kura_core::edit::editor::audio::handles::{Handle, HandleMode};
use kura_core::edit::editor::{
    AudioViewport, ChainTarget, ImageViewport, LayerInterpolation, LayerKind, LayerMaskInit,
    LayerMode, LayerResizeSpec, SaveMode, Viewport,
};
use kura_engine::doc::NodeId;
use kura_engine::geom::IRect;
use kura_engine::imaging::warp::{OutsideFill, TransformCanvas, UNIT_QUAD, WarpFilter};
use kura_engine::ops::image::liquify::LiquifyEdge;
use kura_engine::ops::image::perspective::PerspectiveMode;
use kura_engine::ops::image::rotate::RotateCanvas;
use kura_engine::ops::layer::blend::LayerBlendMode;
use kura_engine::ops::mask::fill::MaskFillBlend;
use kura_engine::session::CommitMode;
use serde::{Deserialize, Serialize};
use specta::Type;

use super::audio_dto::EditAudioViewportDto;

/// 矩形（等倍のキャンバスの座標）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct EditRectDto {
    pub x: i64,
    pub y: i64,
    pub w: u32,
    pub h: u32,
}

/// 区間（フレームの半開区間 [start, end)）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(deny_unknown_fields)]
pub struct EditSpanDto {
    pub start: u64,
    pub end: u64,
}

/// 表示の要求（ビューポート）：種類ごとの和（`type` で分ける）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum EditViewportDto {
    Image(EditImageViewportDto),
    Audio(EditAudioViewportDto),
}

/// 画像の表示の要求。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EditImageViewportDto {
    /// 表示するフレーム（1 枚の画像は 0）。
    pub frame: u32,
    /// 表示する範囲（等倍のキャンバスの座標）。null は全体。
    pub rect: Option<EditRectDto>,
    /// 等倍の 1 画素あたりの装置の画素（拡大率 × devicePixelRatio）。レベルは Rust が決める。
    pub scale: f64,
    /// 操作中（ドラッグ・ズームの途中）なら 1 段階粗く描く。
    pub interacting: bool,
    /// 編集中のノード（キャッシュに固定する）。
    pub focus: Option<u32>,
}

impl From<EditImageViewportDto> for ImageViewport {
    fn from(v: EditImageViewportDto) -> Self {
        Self {
            frame: v.frame,
            rect: v.rect.map(|r| IRect::new(r.x, r.y, r.w, r.h)),
            scale: v.scale,
            interacting: v.interacting,
            focus: v.focus.map(NodeId),
        }
    }
}

impl From<EditViewportDto> for Viewport {
    fn from(v: EditViewportDto) -> Self {
        match v {
            EditViewportDto::Image(v) => Self::Image(v.into()),
            EditViewportDto::Audio(v) => Self::Audio(AudioViewport {
                visible: v.visible.map(|s| (s.start, s.end)),
                spans: v.spans.into_iter().map(|s| (s.start, s.end)).collect(),
                interacting: v.interacting,
                focus: v.focus.map(NodeId),
                work: v.work,
                spec: v
                    .spec
                    .into_iter()
                    .map(|r| kura_core::edit::editor::audio::spec::SpecRequest {
                        node: r.node.map(NodeId),
                        side: r.side.into(),
                        channel: r.channel.into(),
                        spans: r.spans.into_iter().map(|s| (s.start, s.end)).collect(),
                    })
                    .collect(),
                spectro: v.spectro.map(|r| {
                    kura_core::edit::editor::audio::spectro::SpectroRequest {
                        node: r.node.map(NodeId),
                        side: r.side.into(),
                        channels: r.channels.into(),
                        width: r.width,
                        anchor: r.anchor,
                    }
                }),
                audition: v.audition.map(|a| {
                    kura_core::edit::editor::audio::audition::AuditionRequest {
                        bypass: NodeId(a.bypass),
                        spans: a.spans.into_iter().map(|s| (s.start, s.end)).collect(),
                    }
                }),
                dynamics: v.dynamics.map(|r| {
                    kura_core::edit::editor::audio::dynamics::DynamicsRequest {
                        node: NodeId(r.node),
                        width: r.width,
                        anchor: r.anchor,
                    }
                }),
            }),
        }
    }
}

pub(super) fn default_handle_step() -> EditHandleModeDto {
    EditHandleModeDto::Step
}

pub(super) fn default_transform_canvas_keep() -> EditTransformCanvasDto {
    EditTransformCanvasDto::Keep
}

pub(super) fn default_unit_quad() -> [[f64; 2]; 4] {
    UNIT_QUAD
}

/// 自由変形・ワープのキャンバス決め方（M24 段 4）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum EditTransformCanvasDto {
    /// 変形後の外接矩形に合わせてキャンバスを広げる。
    #[default]
    Expand,
    /// 元のキャンバス寸法を保つ。
    Keep,
}

impl From<EditTransformCanvasDto> for TransformCanvas {
    fn from(c: EditTransformCanvasDto) -> Self {
        match c {
            EditTransformCanvasDto::Expand => Self::Expand,
            EditTransformCanvasDto::Keep => Self::Keep,
        }
    }
}

/// 自由変形・ワープの外側領域の扱い（M24 段 4）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum EditOutsideFillDto {
    /// 外側を完全透明で埋める。
    #[default]
    Transparent,
    /// 外側を画像の端の色で引き伸ばして埋める。
    Clamp,
    /// マスク専用（`Gray8`/`Gray16` 維持・外側は 0・線形カバレッジ補間）。
    Mask,
}

impl From<EditOutsideFillDto> for OutsideFill {
    fn from(o: EditOutsideFillDto) -> Self {
        match o {
            EditOutsideFillDto::Transparent => Self::Transparent,
            EditOutsideFillDto::Clamp => Self::Clamp,
            EditOutsideFillDto::Mask => Self::Mask,
        }
    }
}

/// 変形 4 操作の補間フィルタ（M24 段 4）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum EditWarpFilterDto {
    /// 最近傍（ドット絵向け）。
    Nearest,
    /// バイリニア（線形光補間）。
    Bilinear,
    /// Lanczos3（高品質線形光補間）。
    #[default]
    Lanczos3,
}

impl From<EditWarpFilterDto> for WarpFilter {
    fn from(f: EditWarpFilterDto) -> Self {
        match f {
            EditWarpFilterDto::Nearest => Self::Nearest,
            EditWarpFilterDto::Bilinear => Self::Bilinear,
            EditWarpFilterDto::Lanczos3 => Self::Lanczos3,
        }
    }
}

/// 遠近の補正モード（M24 段 4）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum EditPerspectiveModeDto {
    /// 垂直・水平・縦横比スライダーによる補正。
    #[default]
    Sliders,
    /// 4 点指定による正面化補正。
    Quad,
}

impl From<EditPerspectiveModeDto> for PerspectiveMode {
    fn from(m: EditPerspectiveModeDto) -> Self {
        match m {
            EditPerspectiveModeDto::Sliders => Self::Sliders,
            EditPerspectiveModeDto::Quad => Self::Quad,
        }
    }
}

/// 遠近の補正（`sliders` モード）のキャンバス決め方（M24 段 4）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum EditRotateCanvasDto {
    /// 最大内接矩形へ自動で切り抜く。
    #[default]
    Crop,
    /// 元のキャンバス寸法を保つ。
    Keep,
    /// 補正後の外接矩形に合わせてキャンバスを広げる。
    Expand,
}

impl From<EditRotateCanvasDto> for RotateCanvas {
    fn from(c: EditRotateCanvasDto) -> Self {
        match c {
            EditRotateCanvasDto::Crop => Self::Crop,
            EditRotateCanvasDto::Keep => Self::Keep,
            EditRotateCanvasDto::Expand => Self::Expand,
        }
    }
}

/// ゆがみのキャンバス外参照の扱い（M24 段 4）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum EditLiquifyEdgeDto {
    /// 外側を画像の端の色で引き伸ばして参照する。
    #[default]
    Clamp,
    /// 外側を透明として参照する。
    Transparent,
}

impl From<EditLiquifyEdgeDto> for LiquifyEdge {
    fn from(e: EditLiquifyEdgeDto) -> Self {
        match e {
            EditLiquifyEdgeDto::Clamp => Self::Clamp,
            EditLiquifyEdgeDto::Transparent => Self::Transparent,
        }
    }
}

/// レイヤーの種類（M22 段 2・M25 段 4）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum EditLayerKindDto {
    Pixel,
    Image,
    Adjustment,
    IsolatedGroup,
    PassThroughGroup,
    Text,
    Shape,
}

impl From<LayerKind> for EditLayerKindDto {
    fn from(k: LayerKind) -> Self {
        match k {
            LayerKind::Pixel => Self::Pixel,
            LayerKind::Image => Self::Image,
            LayerKind::Adjustment => Self::Adjustment,
            LayerKind::IsolatedGroup => Self::IsolatedGroup,
            LayerKind::PassThroughGroup => Self::PassThroughGroup,
            LayerKind::Text => Self::Text,
            LayerKind::Shape => Self::Shape,
        }
    }
}

/// レイヤーの合成モード（グループの `passThrough` ＋ `layer.blend` 全 20 種。M22 段 2）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum EditLayerModeDto {
    PassThrough,
    Normal,
    Darken,
    Multiply,
    ColorBurn,
    LinearBurn,
    Lighten,
    Screen,
    ColorDodge,
    LinearDodge,
    Overlay,
    SoftLight,
    HardLight,
    Difference,
    Exclusion,
    Subtract,
    Divide,
    Hue,
    Saturation,
    Color,
    Luminosity,
}

impl From<LayerMode> for EditLayerModeDto {
    fn from(m: LayerMode) -> Self {
        match m {
            LayerMode::PassThrough => Self::PassThrough,
            LayerMode::Blend(b) => match b {
                LayerBlendMode::Normal => Self::Normal,
                LayerBlendMode::Darken => Self::Darken,
                LayerBlendMode::Multiply => Self::Multiply,
                LayerBlendMode::ColorBurn => Self::ColorBurn,
                LayerBlendMode::LinearBurn => Self::LinearBurn,
                LayerBlendMode::Lighten => Self::Lighten,
                LayerBlendMode::Screen => Self::Screen,
                LayerBlendMode::ColorDodge => Self::ColorDodge,
                LayerBlendMode::LinearDodge => Self::LinearDodge,
                LayerBlendMode::Overlay => Self::Overlay,
                LayerBlendMode::SoftLight => Self::SoftLight,
                LayerBlendMode::HardLight => Self::HardLight,
                LayerBlendMode::Difference => Self::Difference,
                LayerBlendMode::Exclusion => Self::Exclusion,
                LayerBlendMode::Subtract => Self::Subtract,
                LayerBlendMode::Divide => Self::Divide,
                LayerBlendMode::Hue => Self::Hue,
                LayerBlendMode::Saturation => Self::Saturation,
                LayerBlendMode::Color => Self::Color,
                LayerBlendMode::Luminosity => Self::Luminosity,
            },
        }
    }
}

impl From<EditLayerModeDto> for LayerMode {
    fn from(m: EditLayerModeDto) -> Self {
        match m {
            EditLayerModeDto::PassThrough => Self::PassThrough,
            EditLayerModeDto::Normal => Self::Blend(LayerBlendMode::Normal),
            EditLayerModeDto::Darken => Self::Blend(LayerBlendMode::Darken),
            EditLayerModeDto::Multiply => Self::Blend(LayerBlendMode::Multiply),
            EditLayerModeDto::ColorBurn => Self::Blend(LayerBlendMode::ColorBurn),
            EditLayerModeDto::LinearBurn => Self::Blend(LayerBlendMode::LinearBurn),
            EditLayerModeDto::Lighten => Self::Blend(LayerBlendMode::Lighten),
            EditLayerModeDto::Screen => Self::Blend(LayerBlendMode::Screen),
            EditLayerModeDto::ColorDodge => Self::Blend(LayerBlendMode::ColorDodge),
            EditLayerModeDto::LinearDodge => Self::Blend(LayerBlendMode::LinearDodge),
            EditLayerModeDto::Overlay => Self::Blend(LayerBlendMode::Overlay),
            EditLayerModeDto::SoftLight => Self::Blend(LayerBlendMode::SoftLight),
            EditLayerModeDto::HardLight => Self::Blend(LayerBlendMode::HardLight),
            EditLayerModeDto::Difference => Self::Blend(LayerBlendMode::Difference),
            EditLayerModeDto::Exclusion => Self::Blend(LayerBlendMode::Exclusion),
            EditLayerModeDto::Subtract => Self::Blend(LayerBlendMode::Subtract),
            EditLayerModeDto::Divide => Self::Blend(LayerBlendMode::Divide),
            EditLayerModeDto::Hue => Self::Blend(LayerBlendMode::Hue),
            EditLayerModeDto::Saturation => Self::Blend(LayerBlendMode::Saturation),
            EditLayerModeDto::Color => Self::Blend(LayerBlendMode::Color),
            EditLayerModeDto::Luminosity => Self::Blend(LayerBlendMode::Luminosity),
        }
    }
}

/// 拡大縮小の補間指定（M22 段 2）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum EditLayerInterpolationDto {
    #[default]
    Auto,
    Smooth,
    Nearest,
}

impl From<LayerInterpolation> for EditLayerInterpolationDto {
    fn from(i: LayerInterpolation) -> Self {
        match i {
            LayerInterpolation::Auto => Self::Auto,
            LayerInterpolation::Smooth => Self::Smooth,
            LayerInterpolation::Nearest => Self::Nearest,
        }
    }
}

impl From<EditLayerInterpolationDto> for LayerInterpolation {
    fn from(i: EditLayerInterpolationDto) -> Self {
        match i {
            EditLayerInterpolationDto::Auto => Self::Auto,
            EditLayerInterpolationDto::Smooth => Self::Smooth,
            EditLayerInterpolationDto::Nearest => Self::Nearest,
        }
    }
}

/// レイヤーチェーンの指定先（親メインチェーン・グループ子チェーン・クリッピング子チェーン。M22 段 2）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
pub enum EditChainTargetDto {
    #[default]
    Root,
    Group {
        node: u32,
    },
    Clip {
        node: u32,
    },
}

impl From<ChainTarget> for EditChainTargetDto {
    fn from(t: ChainTarget) -> Self {
        match t {
            ChainTarget::Root => Self::Root,
            ChainTarget::Group(id) => Self::Group { node: id.0 },
            ChainTarget::Clip(id) => Self::Clip { node: id.0 },
        }
    }
}

impl From<EditChainTargetDto> for ChainTarget {
    fn from(t: EditChainTargetDto) -> Self {
        match t {
            EditChainTargetDto::Root => Self::Root,
            EditChainTargetDto::Group { node } => Self::Group(NodeId(node)),
            EditChainTargetDto::Clip { node } => Self::Clip(NodeId(node)),
        }
    }
}

/// 軸平行拡大縮小の指定（M22 段 2）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EditLayerResizeSpecDto {
    pub width: u32,
    pub height: u32,
    #[serde(default)]
    pub interpolation: EditLayerInterpolationDto,
}

impl From<EditLayerResizeSpecDto> for LayerResizeSpec {
    fn from(r: EditLayerResizeSpecDto) -> Self {
        Self {
            width: r.width,
            height: r.height,
            interpolation: r.interpolation.into(),
        }
    }
}

/// レイヤーマスク追加時の初期化方法（M22 段 2）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum EditLayerMaskInitDto {
    RevealAll,
    HideAll,
    FromSelection,
}

impl From<EditLayerMaskInitDto> for LayerMaskInit {
    fn from(i: EditLayerMaskInitDto) -> Self {
        match i {
            EditLayerMaskInitDto::RevealAll => Self::RevealAll,
            EditLayerMaskInitDto::HideAll => Self::HideAll,
            EditLayerMaskInitDto::FromSelection => Self::FromSelection,
        }
    }
}

/// 選択範囲を塗る合成方法（`mask.fill` の `blend`）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum EditMaskFillBlendDto {
    #[default]
    Over,
    Replace,
}

impl From<EditMaskFillBlendDto> for MaskFillBlend {
    fn from(b: EditMaskFillBlendDto) -> Self {
        match b {
            EditMaskFillBlendDto::Over => Self::Over,
            EditMaskFillBlendDto::Replace => Self::Replace,
        }
    }
}

/// 音声のハンドル（どれも表示している出力のフレーム）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum EditHandleDto {
    /// 切り詰めの枠 `[start, end)`。
    Trim { start: u64, end: u64 },
    /// フェードインの終わり。
    FadeIn { end: u64 },
    /// フェードアウトの始まり。
    FadeOut { start: u64 },
    /// ループの区間（null は消す）。
    Loop { range: Option<EditSpanDto> },
}

/// ハンドルの編集操作の適用方法（`preview` はドラッグの途中、`step`・`merge` は確定）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum EditHandleModeDto {
    Preview,
    Step,
    Merge,
}

impl From<EditHandleDto> for Handle {
    fn from(h: EditHandleDto) -> Self {
        match h {
            EditHandleDto::Trim { start, end } => Self::Trim { start, end },
            EditHandleDto::FadeIn { end } => Self::FadeIn { end },
            EditHandleDto::FadeOut { start } => Self::FadeOut { start },
            EditHandleDto::Loop { range } => Self::Loop {
                range: range.map(|s| (s.start, s.end)),
            },
        }
    }
}

impl From<EditHandleModeDto> for HandleMode {
    fn from(m: EditHandleModeDto) -> Self {
        match m {
            EditHandleModeDto::Preview => Self::Preview,
            EditHandleModeDto::Step => Self::Commit(CommitMode::Step),
            EditHandleModeDto::Merge => Self::Commit(CommitMode::Merge),
        }
    }
}

/// 保存の向き。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
pub enum EditSaveModeDto {
    /// 上書き（アイテム ID を保ったままバージョンを足す）。
    Overwrite,
    /// 別名で保存（新しいアイテム。`stem` は元のファイル名の語幹、拡張子は出力の形式で決まる）。
    SaveAs { title: String, stem: String },
    /// バージョン `to` に戻す（0 が元）。終わったら `status.needsReopen` が真になるので開き直す。
    Revert { to: i64 },
}

impl From<EditSaveModeDto> for SaveMode {
    fn from(m: EditSaveModeDto) -> Self {
        match m {
            EditSaveModeDto::Overwrite => Self::Overwrite,
            EditSaveModeDto::SaveAs { title, stem } => Self::SaveAs { title, stem },
            EditSaveModeDto::Revert { to } => Self::Revert { to },
        }
    }
}
