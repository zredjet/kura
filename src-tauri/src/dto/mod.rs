//! フロントとやり取りする型。kura-core の型を TypeScript に出せる形（camelCase、specta）にする。
//!
//! 肥大化を防ぐためドメイン別サブモジュールへ分割し、ここ（`crate::dto`）から一括再公開する。

macro_rules! simple_enum {
    ($dto:ident, $core:ty, { $($variant:ident),+ $(,)? }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, specta::Type)]
        #[serde(rename_all = "camelCase")]
        pub enum $dto {
            $($variant),+
        }

        impl From<$dto> for $core {
            fn from(v: $dto) -> Self {
                match v {
                    $($dto::$variant => Self::$variant),+
                }
            }
        }

        impl From<$core> for $dto {
            fn from(v: $core) -> Self {
                match v {
                    $(<$core>::$variant => Self::$variant),+
                }
            }
        }
    };
}

/// 空文字を「消す」として読む（色・メモなど）。
pub(crate) fn clearable(value: Option<String>) -> Option<Option<String>> {
    value.map(|v| (!v.trim().is_empty()).then_some(v))
}

pub(crate) fn to_u32(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

mod capture;
mod downloads;
mod items;
mod jobs;
mod library;
mod player;
mod playlists;
mod search;
mod tags;
mod units;

pub use capture::*;
pub use downloads::*;
pub use items::*;
pub use jobs::*;
pub use library::*;
pub use player::*;
pub use playlists::*;
pub use search::*;
pub use tags::*;
pub use units::*;

#[cfg(test)]
mod tests {
    use super::*;
    use kura_core::import::{DuplicatePolicy, ImportOptions, MediaKind};
    use kura_core::jobs::{JobEvent, JobKind, JobState};
    use kura_core::library::UpgradeEvent;
    use kura_core::query::QueryCheck;

    #[test]
    fn import_options_accept_partial_json() {
        let dto: ImportOptionsDto = serde_json::from_str(
            r#"{"reproduceFolders":true,"duplicates":"ignore","tags":["旅行"]}"#,
        )
        .unwrap();
        let options: ImportOptions = dto.into();
        assert!(options.reproduce_folders);
        assert_eq!(options.duplicates, DuplicatePolicy::Ignore);
        assert_eq!(options.tags, vec!["旅行".to_string()]);
    }

    #[test]
    fn progress_serializes_in_camel_case() {
        let event = JobProgress::from_event(
            JobEvent {
                id: 3,
                kind: JobKind::Import,
                state: JobState::Running,
                progress: Some(0.5),
                message: Some("1 / 2 項目".into()),
                result_json: None,
            },
            7,
        );
        let json = serde_json::to_value(event).unwrap();
        assert_eq!(json["sessionId"], 7);
        assert_eq!(json["kind"], "import");
        assert_eq!(json["state"], "running");
        assert_eq!(json["resultJson"], serde_json::Value::Null);
    }

    /// 更新の通知は、段階・バージョン・時間・理由（失敗のとき AppError の形）を camelCase で送る。
    #[test]
    fn upgrade_events_serialize_for_the_front() {
        let path = std::path::PathBuf::from("/L.kuralib");
        let started = LibraryUpgradeEvent::from(&UpgradeEvent::Started {
            path: path.clone(),
            from: 6,
            to: 9,
            db_bytes: 51_834_880,
        });
        assert_eq!(
            serde_json::to_value(&started).unwrap(),
            serde_json::json!({
                "phase": "started", "path": "/L.kuralib", "fromVersion": 6, "toVersion": 9,
                "dbBytes": 51_834_880, "elapsedMs": null, "error": null
            })
        );
        let finished = LibraryUpgradeEvent::from(&UpgradeEvent::Finished {
            path: path.clone(),
            from: 6,
            to: 9,
            ms: 812.5,
        });
        let json = serde_json::to_value(&finished).unwrap();
        assert_eq!(json["phase"], "finished");
        assert_eq!(json["elapsedMs"], 812.5);
        let failed = LibraryUpgradeEvent::from(&UpgradeEvent::Failed {
            path,
            from: 6,
            to: 9,
            ms: 3.0,
            error: kura_core::UpgradeError::NoSpace {
                needed: 300_000_000,
                available: 1,
            },
        });
        let json = serde_json::to_value(&failed).unwrap();
        assert_eq!(json["phase"], "failed");
        assert_eq!(json["error"]["code"], "NoSpace");
        assert!(
            json["error"]["message"]
                .as_str()
                .unwrap()
                .contains("空き容量")
        );
    }

    /// `ITEM_KINDS` は `MediaKind::ALL` の順で、名前は items.kind と同じ。キューに入るのは画像・動画・音楽だけ。
    #[test]
    fn item_kinds_table_follows_the_core_kinds() {
        let json = serde_json::to_value(item_kinds()).unwrap();
        assert_eq!(
            json,
            serde_json::json!([
                { "kind": "image", "playable": true, "needsProxy": false, "hasDuration": false },
                { "kind": "video", "playable": true, "needsProxy": true, "hasDuration": true },
                { "kind": "audio", "playable": true, "needsProxy": true, "hasDuration": true },
                { "kind": "font", "playable": false, "needsProxy": false, "hasDuration": false },
                { "kind": "model", "playable": false, "needsProxy": false, "hasDuration": false },
            ])
        );
        for kind in MediaKind::ALL {
            let dto = ItemKindDto::from(kind);
            assert_eq!(serde_json::to_value(dto).unwrap(), kind.as_str());
            assert_eq!(MediaKind::from(dto), kind);
        }
    }

    /// 解析の失敗の理由（`ANALYSIS_ERROR_CODES`）は kura-core の一覧をそのまま出す（`crashed` を含む）。
    #[test]
    fn analysis_error_codes_follow_the_core_list() {
        assert_eq!(
            analysis_error_codes(),
            ["unsupported", "too_large", "decode", "crashed"]
        );
    }

    /// 検索の表（`QUERY_FIELD_NAMES`・`QUERY_KIND_WORDS`・`QUERY_SYMBOLS`）は kura-core の表をそのまま出す。
    #[test]
    fn query_tables_follow_the_core_tables() {
        let fields = serde_json::to_value(query_field_names()).unwrap();
        assert_eq!(
            fields[0],
            serde_json::json!({ "field": "type", "names": ["種類", "type"] })
        );
        let alpha = fields
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["field"] == "alpha")
            .unwrap();
        assert_eq!(alpha["names"], serde_json::json!(["透過", "alpha"]));
        assert_eq!(query_field_names().len(), kura_core::query::FIELDS.len());
        assert_eq!(
            serde_json::to_value(query_kind_words()).unwrap(),
            serde_json::json!([
                { "kind": "image", "word": "画像" },
                { "kind": "video", "word": "動画" },
                { "kind": "audio", "word": "音楽" },
                { "kind": "font", "word": "フォント" },
                { "kind": "model", "word": "3D" },
            ])
        );
        let symbols = serde_json::to_value(query_symbols()).unwrap();
        assert!(
            symbols
                .as_array()
                .unwrap()
                .contains(&serde_json::json!({ "from": "、", "to": "," }))
        );
        assert!(
            symbols
                .as_array()
                .unwrap()
                .contains(&serde_json::json!({ "from": "−", "to": "-" }))
        );
    }

    #[test]
    fn query_check_carries_the_unanalyzed_count() {
        let dto = QueryCheckDto::from(QueryCheck {
            error: None,
            clauses: Vec::new(),
            counts: None,
            unanalyzed: Some(3),
        });
        let json = serde_json::to_value(dto).unwrap();
        assert_eq!(json["unanalyzed"], 3);
    }
}
