//! 検索クエリ・補完候補・スマートフォルダ・定数表関連の DTO。

use serde::Serialize;
use specta::Type;

use kura_core::items::KindCounts;
use kura_core::query::QueryCheck;
use kura_core::query::suggest::{Suggestion, SuggestionKind};

use super::{ItemKindDto, to_u32};

/// 解析のエラー（位置は入力の UTF-16 の文字位置）。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ParseErrorDto {
    pub start: u32,
    pub end: u32,
    pub message: String,
}

/// チップに分けた条件。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ClauseDto {
    pub start: u32,
    pub end: u32,
    pub text: String,
    pub negated: bool,
    /// フィールドの条件なら英語名（`type` など）。
    pub field: Option<String>,
}

/// 種類ごとの件数。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct KindCountsDto {
    pub image: u64,
    pub video: u64,
    pub audio: u64,
    pub font: u64,
    pub model: u64,
    pub total: u64,
}

impl From<KindCounts> for KindCountsDto {
    fn from(c: KindCounts) -> Self {
        Self {
            image: c.image,
            video: c.video,
            audio: c.audio,
            font: c.font,
            model: c.model,
            total: c.total(),
        }
    }
}

/// パレットに出す解析の結果。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct QueryCheckDto {
    pub error: Option<ParseErrorDto>,
    pub clauses: Vec<ClauseDto>,
    pub counts: Option<KindCountsDto>,
    /// 解析の事実（透過・ループ・ラウドネスなど）を使う条件のとき、解析がまだで一致が決まっていない件数
    /// （パレットの「未解析 N 件」）。使わない条件・解析できない入力では null。
    pub unanalyzed: Option<u64>,
}

impl From<QueryCheck> for QueryCheckDto {
    fn from(c: QueryCheck) -> Self {
        Self {
            error: c.error.map(|e| ParseErrorDto {
                start: to_u32(e.start),
                end: to_u32(e.end),
                message: e.message,
            }),
            clauses: c
                .clauses
                .into_iter()
                .map(|c| ClauseDto {
                    start: to_u32(c.start),
                    end: to_u32(c.end),
                    text: c.text,
                    negated: c.negated,
                    field: c.field.map(str::to_string),
                })
                .collect(),
            counts: c.counts.map(Into::into),
            unanalyzed: c.unanalyzed,
        }
    }
}

/// 検索のフィールドの名前（bindings の定数 `QUERY_FIELD_NAMES`。docs/search-query.md §3）。
/// フロントの clauses.ts・ruleRows.ts はこの表で「フィールドの条件か、名前空間付きのタグか」を見分ける。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct QueryFieldNameDto {
    /// 英語名（AST の `field`・`ClauseDto.field`）。
    pub field: String,
    /// 入力で使える名前（日本語・英語。英語は大文字小文字を問わない）。
    pub names: Vec<String>,
}

/// フィールドの名前の表（`kura_core::query::FIELDS` の順）。
pub fn query_field_names() -> Vec<QueryFieldNameDto> {
    kura_core::query::FIELDS
        .iter()
        .map(|f| QueryFieldNameDto {
            field: f.key.to_string(),
            names: f.names.iter().map(|n| (*n).to_string()).collect(),
        })
        .collect()
}

/// 種類の検索の語（bindings の定数 `QUERY_KIND_WORDS`。`種類:フォント` の「フォント」）。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct QueryKindWordDto {
    pub kind: ItemKindDto,
    pub word: String,
}

/// 種類の検索の語の表（`kura_core::query::KIND_WORDS` の順）。
pub fn query_kind_words() -> Vec<QueryKindWordDto> {
    kura_core::query::KIND_WORDS
        .iter()
        .map(|(word, kind)| QueryKindWordDto {
            kind: (*kind).into(),
            word: (*word).to_string(),
        })
        .collect()
}

/// 半角と同じに扱う記号（bindings の定数 `QUERY_SYMBOLS`。字句解析の表）。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct QuerySymbolDto {
    pub from: String,
    pub to: String,
}

/// 記号の表（`kura_core::query::SYMBOLS` の順）。
pub fn query_symbols() -> Vec<QuerySymbolDto> {
    kura_core::query::SYMBOLS
        .iter()
        .map(|(from, to)| QuerySymbolDto {
            from: from.to_string(),
            to: to.to_string(),
        })
        .collect()
}

/// 解析の失敗の理由（bindings の定数 `ANALYSIS_ERROR_CODES`。`AssetFactsDto.errorCode` の値。
/// `kura_core::analysis::store::error_code::ALL` の順）。フロントは理由ごとの文言（`ja.asset.failureReasons`）と照合する。
pub fn analysis_error_codes() -> Vec<String> {
    kura_core::analysis::store::error_code::ALL
        .iter()
        .map(|code| (*code).to_string())
        .collect()
}

/// 候補の種類。
#[derive(Debug, Clone, Copy, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum SuggestionKindDto {
    Tag,
    Field,
    Value,
    Saved,
}

/// パレットの候補。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct SuggestionDto {
    pub kind: SuggestionKindDto,
    /// 入力中の語と置き換える文字列（保存済みの検索は、その条件）。
    pub insert: String,
    /// 前に薄く出す部分（名前空間・フィールド名）。
    pub prefix: String,
    pub label: String,
    pub detail: Option<String>,
    pub count: Option<i64>,
    /// 保存済みの検索の ID。
    pub id: Option<i64>,
}

impl From<Suggestion> for SuggestionDto {
    fn from(s: Suggestion) -> Self {
        Self {
            kind: match s.kind {
                SuggestionKind::Tag => SuggestionKindDto::Tag,
                SuggestionKind::Field => SuggestionKindDto::Field,
                SuggestionKind::Value => SuggestionKindDto::Value,
                SuggestionKind::Saved => SuggestionKindDto::Saved,
            },
            insert: s.insert,
            prefix: s.prefix,
            label: s.label,
            detail: s.detail,
            count: s.count,
            id: s.id,
        }
    }
}

/// スマートフォルダ。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct SmartFolderDto {
    pub id: i64,
    pub name: String,
    pub query: String,
    /// 一致する件数（`withCounts` のときだけ）。
    pub count: Option<i64>,
}
