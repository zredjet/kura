//! ユニット要約・詳細・更新・表紙関連の DTO。

use serde::{Deserialize, Serialize};
use specta::Type;

use kura_core::unit::{Cover, OrderMode, UnitDetail, UnitKind, UnitPatch, UnitSummary};

use crate::commands::asset::{AssetAlphaDto, AssetAnalysisStateDto};

use super::{ItemKindDto, TagRefDto};

/// ユニットの種類（`set` = ファイル群、`folder` = フォルダ群）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum UnitKindDto {
    Set,
    Folder,
}

impl From<UnitKind> for UnitKindDto {
    fn from(k: UnitKind) -> Self {
        match k {
            UnitKind::Set => Self::Set,
            UnitKind::Folder => Self::Folder,
        }
    }
}

impl From<UnitKindDto> for UnitKind {
    fn from(k: UnitKindDto) -> Self {
        match k {
            UnitKindDto::Set => Self::Set,
            UnitKindDto::Folder => Self::Folder,
        }
    }
}

/// ユニットのメンバーの並び順。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum OrderModeDto {
    Manual,
    Name,
    Imported,
    Captured,
    Duration,
}

impl From<OrderMode> for OrderModeDto {
    fn from(m: OrderMode) -> Self {
        match m {
            OrderMode::Manual => Self::Manual,
            OrderMode::Name => Self::Name,
            OrderMode::Imported => Self::Imported,
            OrderMode::Captured => Self::Captured,
            OrderMode::Duration => Self::Duration,
        }
    }
}

impl From<OrderModeDto> for OrderMode {
    fn from(m: OrderModeDto) -> Self {
        match m {
            OrderModeDto::Manual => Self::Manual,
            OrderModeDto::Name => Self::Name,
            OrderModeDto::Imported => Self::Imported,
            OrderModeDto::Captured => Self::Captured,
            OrderModeDto::Duration => Self::Duration,
        }
    }
}

/// ユニットの表紙。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct CoverDto {
    pub item_id: i64,
    pub hash: String,
    pub kind: ItemKindDto,
    pub thumb_state: String,
    pub width: Option<i64>,
    pub height: Option<i64>,
    /// サムネイルを作り直した回数（アイテムの概要の `thumbRev` と同じ）。
    pub thumb_rev: i64,
    /// 解析の進み具合（`pending` なら解析のジョブが進んだら取り直す）。
    pub analysis_state: AssetAnalysisStateDto,
    /// 解析で分かった透過（市松模様）。
    pub alpha: Option<AssetAlphaDto>,
    /// ドット絵として表示するか（実効値）。
    pub pixel_art: bool,
}

impl From<Cover> for CoverDto {
    fn from(c: Cover) -> Self {
        Self {
            item_id: c.item_id,
            hash: c.hash,
            kind: c.kind.into(),
            thumb_state: c.thumb_state,
            width: c.width,
            height: c.height,
            thumb_rev: c.thumb_rev,
            analysis_state: c.analysis_state.into(),
            alpha: c.alpha.map(Into::into),
            pixel_art: c.pixel_art,
        }
    }
}

/// グリッドのタイルに出すユニットの要約。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct UnitSummaryDto {
    pub id: i64,
    pub kind: UnitKindDto,
    pub name: String,
    pub cover: Option<CoverDto>,
    pub count: i64,
    /// 音楽・動画は長さ、画像は表示時間の合計（ミリ秒）。
    pub duration_ms: i64,
    /// メンバーの種類（`ITEM_KINDS` の順）。
    pub kinds: Vec<ItemKindDto>,
    /// 集計した評価（ユニットの評価、なければメンバーの平均）。
    pub rating: i64,
    /// ユニット自体の評価（0 は未評価）。
    pub own_rating: i64,
    /// `user` / `import` / `download`。
    pub origin: String,
    pub created_at: i64,
    pub last_played_at: Option<i64>,
}

impl From<UnitSummary> for UnitSummaryDto {
    fn from(u: UnitSummary) -> Self {
        Self {
            id: u.id,
            kind: u.kind.into(),
            name: u.name,
            cover: u.cover.map(Into::into),
            count: i64::try_from(u.stats.count).unwrap_or(i64::MAX),
            duration_ms: u.stats.duration_ms,
            kinds: u.stats.kinds.into_iter().map(Into::into).collect(),
            rating: u.stats.rating,
            own_rating: u.own_rating,
            origin: u.origin,
            created_at: u.created_at,
            last_played_at: u.last_played_at,
        }
    }
}

/// folder ユニットの参照フォルダ。
#[derive(Debug, Clone, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct UnitFolderDto {
    pub folder_id: i64,
    /// いちばん上からのパス（出力のときだけ）。
    #[serde(default)]
    pub path: Vec<String>,
    pub recursive: bool,
}

/// ユニットのインスペクタ用の詳細。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct UnitDetailDto {
    pub unit: UnitSummaryDto,
    pub order_mode: OrderModeDto,
    /// 並びを逆にしているか。
    pub order_reverse: bool,
    pub inner_shuffle: bool,
    /// 画像の表示時間（なしはプレイリストや既定の値）。
    pub image_duration_ms: Option<i64>,
    pub note: Option<String>,
    pub source_url: Option<String>,
    pub tags: Vec<TagRefDto>,
    pub folders: Vec<UnitFolderDto>,
    pub play_count: i64,
    pub last_played_at: Option<i64>,
}

impl From<UnitDetail> for UnitDetailDto {
    fn from(d: UnitDetail) -> Self {
        Self {
            unit: d.summary.into(),
            order_mode: d.order_mode.into(),
            order_reverse: d.order_reverse,
            inner_shuffle: d.inner_shuffle,
            image_duration_ms: d.image_duration_ms,
            note: d.note,
            source_url: d.source_url,
            tags: d.tags.into_iter().map(Into::into).collect(),
            folders: d
                .folders
                .into_iter()
                .map(|f| UnitFolderDto {
                    folder_id: f.folder_id,
                    path: f.path,
                    recursive: f.recursive,
                })
                .collect(),
            play_count: d.play_count,
            last_played_at: d.last_played_at,
        }
    }
}

/// ユニットの変更（省略した項目は変えない。`imageDurationMs` の 0 は既定に戻す）。
/// 評価・メモ・タグはメンバーにも付けるので `entries_update` で変える（ADR-129）。
#[derive(Debug, Clone, Default, Deserialize, Type)]
#[serde(rename_all = "camelCase", default)]
pub struct UnitPatchDto {
    pub name: Option<String>,
    pub cover_item_id: Option<i64>,
    pub order_mode: Option<OrderModeDto>,
    pub order_reverse: Option<bool>,
    pub inner_shuffle: Option<bool>,
    pub image_duration_ms: Option<i64>,
}

impl From<UnitPatchDto> for UnitPatch {
    fn from(p: UnitPatchDto) -> Self {
        Self {
            name: p.name,
            cover_item_id: p.cover_item_id.map(Some),
            order_mode: p.order_mode.map(Into::into),
            order_reverse: p.order_reverse,
            inner_shuffle: p.inner_shuffle,
            image_duration_ms: p.image_duration_ms.map(|ms| (ms != 0).then_some(ms)),
            ..UnitPatch::default()
        }
    }
}
