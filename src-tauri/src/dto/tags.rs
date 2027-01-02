//! タグ候補・一覧・詳細・更新関連の DTO。

use serde::{Deserialize, Serialize};
use specta::Type;

use kura_core::tags::{TagDetail, TagPatch, TagSuggestion};

use super::{TagRefDto, clearable};

/// タグの候補。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct TagSuggestionDto {
    pub tag: TagRefDto,
    pub count: i64,
    /// 別名で一致したときの別名。
    pub alias: Option<String>,
}

impl From<TagSuggestion> for TagSuggestionDto {
    fn from(s: TagSuggestion) -> Self {
        Self {
            tag: s.tag.into(),
            count: s.count,
            alias: s.alias,
        }
    }
}

/// タグの一覧の 1 行（タグの一覧の画面）。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct TagListEntryDto {
    pub tag: TagRefDto,
    /// 付いているアイテムの数（ゴミ箱を除く）。
    pub items: i64,
    /// そのうち、ダウンロード・キャプチャで自動で付いたもの。
    pub auto: i64,
    /// 付いているユニットの数。
    pub units: i64,
    /// このタグで絞り込む検索の条件（「作者:KR」など）。
    pub clause: String,
}

impl From<kura_core::tags::TagListEntry> for TagListEntryDto {
    fn from(e: kura_core::tags::TagListEntry) -> Self {
        let clause = kura_core::query::suggest::tag_clause(&e.tag.namespace, &e.tag.name);
        Self {
            tag: e.tag.into(),
            items: e.items,
            auto: e.auto,
            units: e.units,
            clause,
        }
    }
}

/// タグの編集画面の内容。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct TagDetailDto {
    pub tag: TagRefDto,
    pub count: i64,
    pub aliases: Vec<String>,
    pub parents: Vec<TagRefDto>,
    pub children: Vec<TagRefDto>,
}

impl From<TagDetail> for TagDetailDto {
    fn from(d: TagDetail) -> Self {
        Self {
            tag: d.tag.into(),
            count: d.count,
            aliases: d.aliases,
            parents: d.parents.into_iter().map(Into::into).collect(),
            children: d.children.into_iter().map(Into::into).collect(),
        }
    }
}

/// タグの変更（省略した項目は変えない。`color` の空文字は色を外す。`aliases`・`parents` は置き換え）。
#[derive(Debug, Clone, Default, Deserialize, Type)]
#[serde(rename_all = "camelCase", default)]
pub struct TagPatchDto {
    pub namespace: Option<String>,
    pub name: Option<String>,
    pub color: Option<String>,
    pub aliases: Option<Vec<String>>,
    pub parents: Option<Vec<i64>>,
}

impl From<TagPatchDto> for TagPatch {
    fn from(p: TagPatchDto) -> Self {
        Self {
            namespace: p.namespace,
            name: p.name,
            color: clearable(p.color),
            aliases: p.aliases,
            parents: p.parents,
        }
    }
}
