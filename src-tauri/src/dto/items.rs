//! アイテム・仮想フォルダ・一覧条件・選択集計・ゴミ箱関連の DTO。

use serde::{Deserialize, Serialize};
use specta::Type;

use kura_core::asset::{Alpha, AnalysisState};
use kura_core::entries::{EntryPatch, EntryUpdate};
use kura_core::folders::{FolderNode, FolderPatch};
use kura_core::import::MediaKind;
use kura_core::items::{
    FolderRef, ItemDetail, ItemPatch, ItemSort, ItemSummary, LibraryCounts, SelectionInfo, SortKey,
    TagRef, TriageScope, TriageSnapshot, UnitRef,
};
use kura_core::library::TrashEmptied;

use crate::commands::asset::{AssetAlphaDto, AssetAnalysisStateDto};

use super::{UnitKindDto, clearable};

simple_enum!(ItemKindDto, MediaKind, { Image, Video, Audio, Font, Model });

/// 種類の表の 1 行（bindings の定数 `ITEM_KINDS`。フロントの種類の型と述語はこの表から作る）。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ItemKindInfoDto {
    pub kind: ItemKindDto,
    /// 再生のキュー・スマートの候補に入るか（画像・動画・音楽。フォント・3D は入らない）。
    pub playable: bool,
    /// 再生用プロキシの対象か（動画・音楽）。
    pub needs_proxy: bool,
    /// 長さを持つか（動画・音楽）。
    pub has_duration: bool,
}

/// 種類の表（`MediaKind::ALL` の順。グリッド・集計・フィルタの並びもこの順）。
pub fn item_kinds() -> Vec<ItemKindInfoDto> {
    MediaKind::ALL
        .into_iter()
        .map(|k| ItemKindInfoDto {
            kind: k.into(),
            playable: k.is_playable(),
            needs_proxy: k.needs_proxy(),
            has_duration: k.has_duration(),
        })
        .collect()
}

/// 一覧の 1 件（グリッドのタイル）。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ItemSummaryDto {
    pub id: i64,
    /// BLAKE3 の 16 進（`kura://localhost/thumb/{hash}/s` などに使う）。
    pub hash: String,
    pub ext: String,
    pub kind: ItemKindDto,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub duration_ms: Option<i64>,
    pub size_bytes: i64,
    pub title: String,
    pub rating: i64,
    pub source_site: Option<String>,
    pub imported_at: i64,
    pub captured_at: Option<i64>,
    /// `pending` / `ready` / `stale` / `failed`。`ready` と `stale`（作り直すまで今の画像を出す）のときサムネイルがある。
    pub thumb_state: String,
    pub proxy_state: String,
    pub last_played_at: Option<i64>,
    /// サムネイルを作り直した回数（`thumbUrl` の `rev`。0 より大きければ URL に `?r=`）。
    pub thumb_rev: i64,
    /// 解析の進み具合（`pending` のものは、解析のジョブが進んだら取り直す）。
    pub analysis_state: AssetAnalysisStateDto,
    /// 解析で分かった透過（未解析・画像でなければ null）。`binary`・`partial` なら市松模様を敷く。
    pub alpha: Option<AssetAlphaDto>,
    /// ドット絵として表示するか（実効値：設定 ?? 自動の判定 ?? 偽）。広げるときだけ最近傍。
    pub pixel_art: bool,
    /// ドット絵の設定（null は自動）。右クリックの「ドット絵として表示」のチェックに使う。
    pub pixel_art_setting: Option<bool>,
    /// アニメとして回せるか（コマが 2 つ以上か、格子を設定してある）。
    pub animated: bool,
    /// コマの数（格子があればバンドで使う数）。タイルの「8 コマ」。
    pub frame_count: Option<u32>,
    /// ループ点がある音声か。
    pub has_loop: bool,
}

impl From<Alpha> for AssetAlphaDto {
    fn from(a: Alpha) -> Self {
        match a {
            Alpha::None => Self::None,
            Alpha::Binary => Self::Binary,
            Alpha::Partial => Self::Partial,
        }
    }
}

impl From<AnalysisState> for AssetAnalysisStateDto {
    fn from(s: AnalysisState) -> Self {
        match s {
            AnalysisState::Pending => Self::Pending,
            AnalysisState::Ready => Self::Ready,
            AnalysisState::Failed => Self::Failed,
            AnalysisState::NotNeeded => Self::NotNeeded,
        }
    }
}

impl From<ItemSummary> for ItemSummaryDto {
    fn from(i: ItemSummary) -> Self {
        Self {
            id: i.id,
            hash: i.hash,
            ext: i.ext,
            kind: i.kind.into(),
            width: i.width,
            height: i.height,
            duration_ms: i.duration_ms,
            size_bytes: i.size_bytes,
            title: i.title,
            rating: i.rating,
            source_site: i.source_site,
            imported_at: i.imported_at,
            captured_at: i.captured_at,
            thumb_state: i.thumb_state,
            proxy_state: i.proxy_state,
            last_played_at: i.last_played_at,
            thumb_rev: i.thumb_rev,
            analysis_state: i.analysis_state.into(),
            alpha: i.alpha.map(Into::into),
            pixel_art: i.pixel_art,
            pixel_art_setting: i.pixel_art_setting,
            animated: i.animated,
            frame_count: i.frame_count,
            has_loop: i.has_loop,
        }
    }
}

/// タグ。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct TagRefDto {
    pub id: i64,
    pub namespace: String,
    pub name: String,
    /// 色のトークン名（`blue` / `violet` / `amber` / `teal`）。
    pub color: Option<String>,
}

impl From<TagRef> for TagRefDto {
    fn from(t: TagRef) -> Self {
        Self {
            id: t.id,
            namespace: t.namespace,
            name: t.name,
            color: t.color,
        }
    }
}

/// 所属する仮想フォルダ（いちばん上からのパス）。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct FolderRefDto {
    pub id: i64,
    pub path: Vec<String>,
}

impl From<FolderRef> for FolderRefDto {
    fn from(f: FolderRef) -> Self {
        Self {
            id: f.id,
            path: f.path,
        }
    }
}

/// 所属するユニット。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct UnitRefDto {
    pub id: i64,
    pub name: String,
    pub kind: UnitKindDto,
}

impl From<UnitRef> for UnitRefDto {
    fn from(u: UnitRef) -> Self {
        Self {
            id: u.id,
            name: u.name,
            kind: u.kind.into(),
        }
    }
}

/// インスペクタ用の詳細。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ItemDetailDto {
    pub item: ItemSummaryDto,
    pub mime: Option<String>,
    pub codec_info: Option<String>,
    pub original_name: String,
    pub original_path: Option<String>,
    pub source_url: Option<String>,
    pub note: Option<String>,
    pub trashed_at: Option<i64>,
    pub tags: Vec<TagRefDto>,
    pub folders: Vec<FolderRefDto>,
    pub units: Vec<UnitRefDto>,
}

impl From<ItemDetail> for ItemDetailDto {
    fn from(d: ItemDetail) -> Self {
        Self {
            item: d.summary.into(),
            mime: d.mime,
            codec_info: d.codec_info,
            original_name: d.original_name,
            original_path: d.original_path,
            source_url: d.source_url,
            note: d.note,
            trashed_at: d.trashed_at,
            tags: d.tags.into_iter().map(Into::into).collect(),
            folders: d.folders.into_iter().map(Into::into).collect(),
            units: d.units.into_iter().map(Into::into).collect(),
        }
    }
}

/// 仮想フォルダ 1 つ。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct FolderNodeDto {
    pub id: i64,
    pub parent_id: Option<i64>,
    pub name: String,
    pub color: Option<String>,
    pub pos: f64,
    /// 件数（子孫フォルダを含む。`folders_tree(withCounts)` のときだけ）。
    pub count: Option<i64>,
    /// このフォルダを参照する folder ユニット。
    pub unit_id: Option<i64>,
}

impl From<FolderNode> for FolderNodeDto {
    fn from(n: FolderNode) -> Self {
        Self {
            id: n.id,
            parent_id: n.parent_id,
            name: n.name,
            color: n.color,
            pos: n.pos,
            count: None,
            unit_id: n.unit_id,
        }
    }
}

/// フォルダの変更（省略した項目は変えない。`color` の空文字は色を外す）。
#[derive(Debug, Clone, Default, Deserialize, Type)]
#[serde(rename_all = "camelCase", default)]
pub struct FolderPatchDto {
    pub name: Option<String>,
    pub color: Option<String>,
}

impl From<FolderPatchDto> for FolderPatch {
    fn from(p: FolderPatchDto) -> Self {
        Self {
            name: p.name,
            color: clearable(p.color),
        }
    }
}

/// サイドバーの「ライブラリ」の件数。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct LibraryCountsDto {
    pub all: i64,
    pub recent: i64,
    pub unsorted: i64,
    pub untagged: i64,
    pub trash: i64,
    /// キャプチャで取り込んだもの。
    pub captures: i64,
}

impl From<LibraryCounts> for LibraryCountsDto {
    fn from(c: LibraryCounts) -> Self {
        Self {
            all: c.all,
            recent: c.recent,
            unsorted: c.unsorted,
            untagged: c.untagged,
            trash: c.trash,
            captures: c.captures,
        }
    }
}

/// 一覧の種類（`items_query_ids` の引数。生バイトのコマンドなので TS の型は `src/ipc/items.ts` に書く）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Type)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ItemViewDto {
    All,
    Recent,
    Unsorted,
    Untagged,
    Random {
        seed: u64,
    },
    Trash,
    Folder {
        id: i64,
    },
    Unit {
        id: i64,
    },
    Smart {
        id: i64,
    },
    /// 登録したプロジェクトで今使っている素材（M15 段 6）。
    Project {
        id: i64,
    },
}

/// トリアージ（未整理の仕分け）の絞り込みプリセット（M28-1）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum TriageScopeDto {
    Unsorted,
    Untagged,
    Unrated,
    Unfoldered,
}

impl From<TriageScopeDto> for TriageScope {
    fn from(scope: TriageScopeDto) -> Self {
        match scope {
            TriageScopeDto::Unsorted => TriageScope::Unsorted,
            TriageScopeDto::Untagged => TriageScope::Untagged,
            TriageScopeDto::Unrated => TriageScope::Unrated,
            TriageScopeDto::Unfoldered => TriageScope::Unfoldered,
        }
    }
}

/// トリアージのキューのスナップショット結果（M28-1）。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct TriageSnapshotDto {
    pub ids: Vec<i64>,
    pub total: u64,
    pub truncated: bool,
}

impl From<TriageSnapshot> for TriageSnapshotDto {
    fn from(snapshot: TriageSnapshot) -> Self {
        Self {
            ids: snapshot.ids,
            total: snapshot.total,
            truncated: snapshot.truncated,
        }
    }
}

/// 並び順（`items_query_ids` の引数、プレイリストの並び順）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ItemSortDto {
    pub key: SortKeyDto,
    pub desc: bool,
}

/// 並べる基準。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum SortKeyDto {
    Imported,
    Captured,
    Name,
    Rating,
    Duration,
    Size,
}

impl From<ItemSort> for ItemSortDto {
    fn from(s: ItemSort) -> Self {
        Self {
            key: match s.key {
                SortKey::Imported => SortKeyDto::Imported,
                SortKey::Captured => SortKeyDto::Captured,
                SortKey::Name => SortKeyDto::Name,
                SortKey::Rating => SortKeyDto::Rating,
                SortKey::Duration => SortKeyDto::Duration,
                SortKey::Size => SortKeyDto::Size,
            },
            desc: s.desc,
        }
    }
}

impl From<ItemSortDto> for ItemSort {
    fn from(s: ItemSortDto) -> Self {
        Self {
            key: match s.key {
                SortKeyDto::Imported => SortKey::Imported,
                SortKeyDto::Captured => SortKey::Captured,
                SortKeyDto::Name => SortKey::Name,
                SortKeyDto::Rating => SortKey::Rating,
                SortKeyDto::Duration => SortKey::Duration,
                SortKeyDto::Size => SortKey::Size,
            },
            desc: s.desc,
        }
    }
}

/// アイテムの変更（省略した項目は変えない。`note` の空文字はメモを消す）。
#[derive(Debug, Clone, Default, Deserialize, Type)]
#[serde(rename_all = "camelCase", default)]
pub struct ItemPatchDto {
    pub title: Option<String>,
    pub rating: Option<i64>,
    pub note: Option<String>,
}

impl From<ItemPatchDto> for ItemPatch {
    fn from(p: ItemPatchDto) -> Self {
        Self {
            title: p.title,
            rating: p.rating,
            note: clearable(p.note),
        }
    }
}

/// 選択（アイテムとユニット）にまとめて付ける評価・メモ・タグ（`note` の空文字はメモを消す）。
#[derive(Debug, Clone, Default, Deserialize, Type)]
#[serde(rename_all = "camelCase", default)]
pub struct EntryPatchDto {
    pub rating: Option<i64>,
    pub note: Option<String>,
    pub add_tags: Vec<String>,
    pub remove_tags: Vec<i64>,
}

impl From<EntryPatchDto> for EntryPatch {
    fn from(p: EntryPatchDto) -> Self {
        Self {
            rating: p.rating,
            note: clearable(p.note),
            add_tags: p.add_tags,
            remove_tags: p.remove_tags,
        }
    }
}

/// まとめて変えた結果：変えたアイテムと、そのうちユニットのメンバーの数。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EntriesUpdatedDto {
    pub item_ids: Vec<i64>,
    pub members: u32,
}

impl From<EntryUpdate> for EntriesUpdatedDto {
    fn from(u: EntryUpdate) -> Self {
        Self {
            item_ids: u.item_ids,
            members: u32::try_from(u.members).unwrap_or(u32::MAX),
        }
    }
}

/// タグと、付いている件数。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct TagCountDto {
    pub tag: TagRefDto,
    pub count: u32,
}

/// フォルダと、入っている件数。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct FolderCountDto {
    pub folder: FolderRefDto,
    pub count: u32,
}

/// 複数選択のインスペクタに出す集計。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct SelectionInfoDto {
    pub count: u32,
    /// 全件の評価が同じならその値。
    pub rating: Option<i64>,
    /// 全件のメモが同じか。
    pub same_note: bool,
    /// 全件が同じときのメモ。
    pub note: Option<String>,
    pub tags: Vec<TagCountDto>,
    pub folders: Vec<FolderCountDto>,
}

impl From<SelectionInfo> for SelectionInfoDto {
    fn from(s: SelectionInfo) -> Self {
        let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
        Self {
            count: count(s.count),
            rating: s.rating,
            same_note: s.note.is_some(),
            note: s.note.flatten(),
            tags: s
                .tags
                .into_iter()
                .map(|(tag, n)| TagCountDto {
                    tag: tag.into(),
                    count: count(n),
                })
                .collect(),
            folders: s
                .folders
                .into_iter()
                .map(|(folder, n)| FolderCountDto {
                    folder: folder.into(),
                    count: count(n),
                })
                .collect(),
        }
    }
}

/// ゴミ箱を空にした結果。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct TrashEmptiedDto {
    pub items: u64,
    pub bytes: u64,
    pub failed: u64,
}

impl From<TrashEmptied> for TrashEmptiedDto {
    fn from(t: TrashEmptied) -> Self {
        Self {
            items: t.items,
            bytes: t.bytes,
            failed: t.failed,
        }
    }
}
