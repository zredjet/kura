//! エラーと検証の指摘（docs/editing.md §13）。

use std::fmt;

use serde::Serialize;

use crate::digest::Digest;
use crate::doc::NodeId;

/// 指摘の重さ。
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Severity {
    /// 実行できない。
    Error,
    /// 実行できるが、通知することがある（メタデータを落とした、など）。
    Warning,
}

/// 指摘の種類。画面の文言はこの値から引く。
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum IssueCode {
    /// 文書の形が正しくない（ID の重複・前にないノードの参照など）。
    BadGraph,
    /// 未対応の操作。
    UnknownOp,
    /// 操作のバージョンが新しすぎる、または移せない古いバージョン。
    UnknownVersion,
    /// 文書のスキーマが新しすぎる。
    SchemaTooNew,
    /// 引数が読めない。
    BadParams,
    /// 引数が範囲の外。
    OutOfRange,
    /// 入力の種類・数が操作に合わない。
    BadInput,
    /// 大きすぎる（上限）。
    TooLarge,
    /// メタデータを落とした（警告）。
    MetadataDropped,
    /// sRGB でない（と見える）色空間の画像を、sRGB とみなして混色した（警告。v1 は色の変換をしない。§5.2）。
    ColorSpaceAssumed,
    /// ラウドネスを計測できない（無音・400 ms より短い）ので、正規化しなかった（警告）。
    LoudnessUnmeasurable,
    /// ピークの上限に達するので、利得を抑えた（警告。目標より小さく仕上がる）。
    GainLimited,
    /// 有限でないサンプル（NaN・±∞）を 0 として状態を運ぶ処理に通し、その位置は元の値のまま出した（警告。M17 段 1。
    /// docs/editing.md §18.1）。
    NonFiniteSamples,
    /// イコライザのバンドを外した（ナイキスト以上のハイカット・ノッチ、モノラルの S、3 チャンネル以上の M/S。警告。M17 段 2）。
    BandDropped,
    /// イコライザのバンドの周波数を 0.49 × レートに止めた（警告。M17 段 2）。
    FrequencyClamped,
    /// M/S を 2 チャンネルでない音声に指定したので使わなかった（警告。`audio.compress`。M18 段 2）。
    MidSideIgnored,
}

/// 検証の指摘 1 つ。
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Issue {
    pub node: Option<NodeId>,
    pub param: Option<String>,
    pub code: IssueCode,
    pub severity: Severity,
    pub message: String,
}

impl Issue {
    /// エラーの指摘。
    pub fn error(code: IssueCode, message: impl Into<String>) -> Self {
        Self {
            node: None,
            param: None,
            code,
            severity: Severity::Error,
            message: message.into(),
        }
    }

    /// 警告の指摘。
    pub fn warning(code: IssueCode, message: impl Into<String>) -> Self {
        Self {
            node: None,
            param: None,
            code,
            severity: Severity::Warning,
            message: message.into(),
        }
    }

    /// どのノードの指摘かを付ける。
    pub fn at(mut self, node: NodeId) -> Self {
        self.node = Some(node);
        self
    }

    /// どの引数の指摘かを付ける。
    pub fn param(mut self, key: impl Into<String>) -> Self {
        self.param = Some(key.into());
        self
    }
}

/// 指摘の集まり。
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(transparent)]
pub struct Issues(pub Vec<Issue>);

impl Issues {
    /// 指摘なし。
    pub fn none() -> Self {
        Self(Vec::new())
    }

    /// 指摘 1 つ。
    pub fn one(issue: Issue) -> Self {
        Self(vec![issue])
    }

    /// 足す。
    pub fn push(&mut self, issue: Issue) {
        self.0.push(issue);
    }

    /// まとめて足す。
    pub fn extend(&mut self, other: Issues) {
        self.0.extend(other.0);
    }

    /// エラーが 1 つでもあれば true。
    pub fn has_errors(&self) -> bool {
        self.0.iter().any(|i| i.severity == Severity::Error)
    }

    /// 指摘がなければ true。
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// すべての指摘に、どのノードのものかを付ける（すでに付いているものは変えない）。
    pub fn at(mut self, node: NodeId) -> Self {
        for issue in &mut self.0 {
            issue.node.get_or_insert(node);
        }
        self
    }
}

impl fmt::Display for Issues {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let messages: Vec<&str> = self.0.iter().map(|i| i.message.as_str()).collect();
        f.write_str(&messages.join(" / "))
    }
}

/// 作り直しの入力が、バージョンの記録と食い違った（E29。docs/editing.md §9.4・§17）。読み書きの失敗（`Decode`・`Io`・`Internal`）
/// とは分けて返す：呼び出し側（kura-core）は、バージョンのファイルを残す・アンカーを作り直す・利用者に通知する、を決める。
/// 種類ごとに `code()` が違う。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, thiserror::Error)]
#[serde(
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    tag = "kind"
)]
pub enum Mismatch {
    /// 記録の識別子のデコーダで元を読み直した値が、記録の値と違う（OS・ツールの更新、元のファイルの変化）。
    #[error("元を読み直した値が記録と違います（{codec}）")]
    SourceChanged {
        codec: String,
        expected: Digest,
        got: Digest,
    },
    /// 記録の識別子のデコーダが、この環境にない（Platform・External は旧バージョンを残さないので、識別子を上げると起きる）。
    #[error("記録のデコーダ {codec} がありません")]
    DecoderGone { codec: String },
    /// アンカーが壊れている・ない・別の値（元）のもの。
    #[error("アンカーが使えません: {reason}")]
    AnchorBroken { reason: String },
}

impl Mismatch {
    /// 種類を表す短い名前（AppError の code に使う）。
    pub fn code(&self) -> &'static str {
        match self {
            Self::SourceChanged { .. } => "SourceChanged",
            Self::DecoderGone { .. } => "DecoderGone",
            Self::AnchorBroken { .. } => "AnchorBroken",
        }
    }
}

/// エンジンのエラー。kura-core の `CoreError` へは code で変換する。
#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error("文書が正しくありません: {0}")]
    Invalid(Issues),
    #[error("扱えません: {0}")]
    Unsupported(String),
    #[error("大きすぎます: {0}")]
    Limit(String),
    #[error("中止しました")]
    Canceled,
    #[error("読めませんでした（{codec}）: {message}")]
    Decode { codec: String, message: String },
    #[error("書けませんでした（{codec}）: {message}")]
    Encode { codec: String, message: String },
    #[error("{tool} が見つかりません")]
    CodecMissing { tool: String },
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("内部エラー: {0}")]
    Internal(String),
    /// 作り直しの入力がバージョンの記録と食い違った・アンカーが使えない（E29）。描くときのノードは付けない（入力を読む段階のもの）。
    #[error("記録と食い違います: {0}")]
    Mismatch(Mismatch),
    /// 描くときに、あるノードで起きたエラー（`Unsupported`・`Limit`・`Decode`・`Encode` を包む。
    /// `Invalid` は指摘にノードを付けるので包まない）。エディタはこのノードを強調する。
    #[error("ノード {}：{source}", node.0)]
    AtNode {
        node: NodeId,
        source: Box<EngineError>,
    },
}

impl EngineError {
    /// 種類を表す短い名前（AppError の code に使う）。
    pub fn code(&self) -> &'static str {
        match self {
            Self::Invalid(_) => "Invalid",
            Self::Unsupported(_) => "Unsupported",
            Self::Limit(_) => "TooLarge",
            Self::Canceled => "Canceled",
            Self::Decode { .. } | Self::Encode { .. } | Self::Io(_) => "Io",
            Self::CodecMissing { .. } => "ToolMissing",
            Self::Internal(_) => "Internal",
            Self::Mismatch(m) => m.code(),
            Self::AtNode { source, .. } => source.code(),
        }
    }

    /// 包みを外した元のエラー。
    pub fn root(&self) -> &EngineError {
        match self {
            Self::AtNode { source, .. } => source.root(),
            other => other,
        }
    }

    /// どのノードで起きたか（分かるとき）。
    pub fn node(&self) -> Option<NodeId> {
        match self {
            Self::AtNode { node, .. } => Some(*node),
            Self::Invalid(issues) => issues.0.iter().find_map(|i| i.node),
            _ => None,
        }
    }

    /// 描くときのエラーにノードを付ける（`Invalid` は指摘に、`Unsupported`・`Limit`・読み書きは包む。
    /// 中止・内部エラー・入出力はそのまま）。
    pub fn at(self, node: NodeId) -> Self {
        match self {
            Self::Invalid(issues) => Self::Invalid(issues.at(node)),
            e @ (Self::Unsupported(_)
            | Self::Limit(_)
            | Self::Decode { .. }
            | Self::Encode { .. }) => Self::AtNode {
                node,
                source: Box::new(e),
            },
            other => other,
        }
    }
}

impl From<Issues> for EngineError {
    fn from(issues: Issues) -> Self {
        Self::Invalid(issues)
    }
}
