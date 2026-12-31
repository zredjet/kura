//! アプリ全体の設定（`~/Library/Application Support/<bundle id>/app.json`）。ライブラリごとの設定は DB の settings に置く。

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use kura_core::download::{CookieSource, DownloadRule};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// ピン留めしていない「最近開いたライブラリ」の上限件数（FR-SYS-04）。
pub const MAX_UNPINNED_RECENT_LIBRARIES: usize = 20;

/// アプリ全体のテーマ設定。既存のダーク基調利用者に配慮し、既定は `Dark`。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "lowercase")]
pub enum ThemePreference {
    System,
    #[default]
    Dark,
    Light,
}

impl ThemePreference {
    /// フロントの属性や初期化スクリプトで使う小文字表現。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }
}

/// 最近開いたライブラリの 1 件（FR-SYS-04）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecentLibrary {
    pub path: PathBuf,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub last_opened_at: i64,
    #[serde(default)]
    pub pinned: bool,
}

/// アプリ全体の設定。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AppConfig {
    /// 前回開いたライブラリ。
    pub last_library: Option<PathBuf>,
    /// 最近開いたライブラリの一覧（ピン留め優先、最終オープン降順）。
    pub recent_libraries: Vec<RecentLibrary>,
    /// テーマの設定（システム・ダーク・ライト）。
    pub theme: ThemePreference,
    /// 再生の設定。
    pub player: PlayerPrefs,
    /// 外部ツールの場所の指定（ツール名 → 実行ファイル）。指定がなければ Homebrew・PATH から探す。
    pub tools: BTreeMap<String, PathBuf>,
    /// ダウンロードの設定（この Mac で共通）。
    pub download: DownloadPrefs,
}

/// ダウンロードの設定。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DownloadPrefs {
    /// ログインが要るサイトの Cookie を読むブラウザ。
    pub cookies: CookieSource,
    /// URL の規則（上から順に見る）。
    pub rules: Vec<DownloadRule>,
}

/// 再生の設定（docs/playlists.md §5.3・§6.2）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PlayerPrefs {
    /// 音量（0〜100）。
    pub volume: u32,
    /// 画像の間も直前の音楽を流す。
    pub bgm_through_images: bool,
    /// 画像の間に音楽が終わったら、その曲をループする。
    pub bgm_loop: bool,
    /// 画像の表示時間の既定値。
    pub image_duration_ms: i64,
    /// 選んだ短い音声（10 秒以下）をすぐ鳴らす（M11 の決定 13。既定でオン。前の app.json にない場合もオン）。
    pub sfx_audition: bool,
}

/// 画像の表示時間として受け付ける範囲（1〜120 秒。ADR-274）。
pub const IMAGE_DURATION_RANGE: std::ops::RangeInclusive<i64> = 1000..=120_000;

impl Default for PlayerPrefs {
    fn default() -> Self {
        Self {
            volume: 80,
            bgm_through_images: true,
            bgm_loop: false,
            image_duration_ms: kura_core::unit::DEFAULT_IMAGE_DURATION_MS,
            sfx_audition: true,
        }
    }
}

impl PlayerPrefs {
    /// 範囲外の値を丸める。
    pub fn clamped(mut self) -> Self {
        self.volume = self.volume.min(100);
        self.image_duration_ms = self
            .image_duration_ms
            .clamp(*IMAGE_DURATION_RANGE.start(), *IMAGE_DURATION_RANGE.end());
        self
    }
}

/// パスの冗長な区切り・末尾スラッシュ・`.`・`..` をファイルシステムへ触れずに字句上で正規化する。
pub fn clean_path(path: &Path) -> PathBuf {
    let mut parts: Vec<Component<'_>> = Vec::new();
    let mut has_root = false;
    for comp in path.components() {
        match comp {
            Component::Prefix(_) => {
                parts.push(comp);
            }
            Component::RootDir => {
                has_root = true;
                parts.push(comp);
            }
            Component::CurDir => {}
            Component::Normal(_) => {
                parts.push(comp);
            }
            Component::ParentDir => match parts.last() {
                Some(Component::Normal(_)) => {
                    parts.pop();
                }
                Some(Component::RootDir) | Some(Component::Prefix(_)) => {
                    // ルートより上への `..` は無視する（POSIX の `/.. == /`）
                }
                _ if has_root => {}
                _ => {
                    parts.push(Component::ParentDir);
                }
            },
        }
    }
    let mut out = PathBuf::new();
    for part in parts {
        out.push(part.as_os_str());
    }
    if out.as_os_str().is_empty() {
        if path.as_os_str().is_empty() {
            PathBuf::new()
        } else {
            PathBuf::from(".")
        }
    } else {
        out
    }
}

/// 存在する最も深い親まで `canonicalize` し、存在しない末尾要素は字句のまま結合して正規化パスを返す。
/// 起動時の `load()` や設定ロック内からは呼ばず、ライブラリを開く・作成・ピン留め・削除のタイミングでロック外から呼ぶ。
pub fn normalize_recent_path(path: &Path) -> PathBuf {
    let cleaned = clean_path(path);
    if let Ok(canon) = std::fs::canonicalize(&cleaned) {
        return canon;
    }
    let mut existing = cleaned.clone();
    let mut tail = Vec::new();
    while !existing.exists() {
        match (existing.file_name(), existing.parent()) {
            (Some(name), Some(parent)) if !parent.as_os_str().is_empty() => {
                tail.push(name.to_os_string());
                existing = parent.to_path_buf();
            }
            _ => return cleaned,
        }
    }
    let mut resolved = std::fs::canonicalize(&existing).unwrap_or(existing);
    for name in tail.into_iter().rev() {
        resolved.push(name);
    }
    resolved
}

/// ファイルシステムに触れず、字句正規化のみで 2 つのパスが同一か判定する。
pub fn same_library_path_lexical(a: &Path, b: &Path) -> bool {
    clean_path(a) == clean_path(b)
}

/// 2 つのパスが同じライブラリを指すか（字句正規化または既存親の canonicalize 一致で判定。ロック外で使用）。
pub fn same_library_path(a: &Path, b: &Path) -> bool {
    same_library_path_lexical(a, b) || normalize_recent_path(a) == normalize_recent_path(b)
}

/// パスからライブラリの表示名（`Library::name()` と同じ `.kuralib` を除いた stem）を得る。
pub fn library_display_name(path: &Path) -> String {
    let cleaned = clean_path(path);
    cleaned
        .file_stem()
        .or_else(|| cleaned.file_name())
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| cleaned.to_string_lossy().into_owned())
}

/// 現在の UNIX 時刻（ミリ秒）。
pub fn unix_now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

impl AppConfig {
    /// `recent_libraries` の字句上の重複排除・`last_library` からの初回引き継ぎ・並び替え・上限切り詰めを行う。
    /// `load()` 中にネットワークボリューム等で詰まらないよう、ファイルシステム（`canonicalize`）には一切触れない。
    pub fn normalize_recent_libraries(&mut self) {
        let mut deduped: Vec<RecentLibrary> = Vec::with_capacity(self.recent_libraries.len());
        for raw in std::mem::take(&mut self.recent_libraries) {
            if raw.path.as_os_str().is_empty() {
                continue;
            }
            let cleaned = clean_path(&raw.path);
            let name = if raw.name.trim().is_empty() {
                library_display_name(&cleaned)
            } else {
                raw.name
            };
            if let Some(existing) = deduped
                .iter_mut()
                .find(|entry| same_library_path_lexical(&entry.path, &cleaned))
            {
                existing.pinned = existing.pinned || raw.pinned;
                if raw.last_opened_at >= existing.last_opened_at {
                    existing.last_opened_at = raw.last_opened_at;
                    existing.path = cleaned;
                    existing.name = name;
                }
            } else {
                deduped.push(RecentLibrary {
                    path: cleaned,
                    name,
                    last_opened_at: raw.last_opened_at,
                    pinned: raw.pinned,
                });
            }
        }

        if deduped.is_empty()
            && let Some(last) = self.last_library.as_ref()
            && !last.as_os_str().is_empty()
        {
            let cleaned = clean_path(last);
            let name = library_display_name(&cleaned);
            deduped.push(RecentLibrary {
                path: cleaned,
                name,
                last_opened_at: 0,
                pinned: false,
            });
        }

        sort_and_cap_recent(&mut deduped);
        self.recent_libraries = deduped;
    }

    /// ロック外で正規化済みの `normalized` と元の `raw` を使って履歴を追加・更新する（ファイルシステム非接触）。
    pub fn upsert_recent_library_normalized(
        &mut self,
        normalized: &Path,
        raw: &Path,
        opened_at: i64,
    ) {
        if normalized.as_os_str().is_empty() {
            return;
        }
        let target = clean_path(normalized);
        let raw_clean = clean_path(raw);
        let name = library_display_name(&target);
        let mut matched_pinned = false;
        let mut retained: Vec<RecentLibrary> = Vec::with_capacity(self.recent_libraries.len() + 1);
        for entry in std::mem::take(&mut self.recent_libraries) {
            if same_library_path_lexical(&entry.path, &target)
                || same_library_path_lexical(&entry.path, &raw_clean)
            {
                matched_pinned = matched_pinned || entry.pinned;
            } else {
                retained.push(entry);
            }
        }
        retained.push(RecentLibrary {
            path: target,
            name,
            last_opened_at: opened_at,
            pinned: matched_pinned,
        });
        self.recent_libraries = retained;
        self.normalize_recent_libraries();
    }

    /// ライブラリを開いた・作成したときに履歴へ追加または更新する（`pinned` を維持し、表示名と最終時刻を更新）。
    #[cfg(test)]
    pub fn upsert_recent_library(&mut self, path: &Path, opened_at: i64) {
        if path.as_os_str().is_empty() {
            return;
        }
        let normalized = normalize_recent_path(path);
        self.upsert_recent_library_normalized(&normalized, path, opened_at);
    }

    /// ロック外で正規化済みのパスを使ってピン留め状態を切り替える。状態が実際に変わったときのみ `true`。
    pub fn set_recent_library_pinned_normalized(
        &mut self,
        normalized: &Path,
        raw: &Path,
        pinned: bool,
    ) -> bool {
        let Some(existing) = self.recent_libraries.iter_mut().find(|entry| {
            same_library_path_lexical(&entry.path, normalized)
                || same_library_path_lexical(&entry.path, raw)
        }) else {
            return false;
        };
        if existing.pinned == pinned {
            return false;
        }
        existing.pinned = pinned;
        sort_and_cap_recent(&mut self.recent_libraries);
        true
    }

    /// 指定パスのピン留め状態を切り替える。状態が実際に変わったときのみ `true`。
    #[cfg(test)]
    pub fn set_recent_library_pinned(&mut self, path: &Path, pinned: bool) -> bool {
        let normalized = normalize_recent_path(path);
        self.set_recent_library_pinned_normalized(&normalized, path, pinned)
    }

    /// ロック外で正規化済みのパスを使って履歴から削除する。履歴または `last_library` に変化があれば `true`。
    /// `last_library_matches` はロック外で解決済みの `last_library` 一致結果（macOS の `/var` ↔ `/private/var` や symlink 含む）。
    pub fn remove_recent_library_normalized(
        &mut self,
        normalized: &Path,
        raw: &Path,
        clear_last_if_matching: bool,
        last_library_matches: bool,
    ) -> bool {
        let before = self.recent_libraries.len();
        self.recent_libraries.retain(|entry| {
            !same_library_path_lexical(&entry.path, normalized)
                && !same_library_path_lexical(&entry.path, raw)
        });
        let removed_entry = self.recent_libraries.len() != before;
        let mut cleared_last = false;
        if clear_last_if_matching
            && self.last_library.as_deref().is_some_and(|last| {
                last_library_matches
                    || same_library_path_lexical(last, normalized)
                    || same_library_path_lexical(last, raw)
            })
        {
            self.last_library = None;
            cleared_last = true;
        }
        removed_entry || cleared_last
    }

    /// 指定パスを履歴から削除する。`clear_last_if_matching` が真かつ `last_library` と一致すれば `last_library` も空にする。
    #[cfg(test)]
    pub fn remove_recent_library(&mut self, path: &Path, clear_last_if_matching: bool) -> bool {
        let normalized = normalize_recent_path(path);
        let last_matches = clear_last_if_matching
            && self
                .last_library
                .as_deref()
                .is_some_and(|last| same_library_path(last, &normalized));
        self.remove_recent_library_normalized(
            &normalized,
            path,
            clear_last_if_matching,
            last_matches,
        )
    }
}

/// ピン留め優先・最終オープン降順（同値は名前昇順・パス昇順）に整列し、非ピン留め項目のみ上限件数へ丸める。
fn sort_and_cap_recent(entries: &mut Vec<RecentLibrary>) {
    entries.sort_by(|a, b| {
        b.pinned
            .cmp(&a.pinned)
            .then_with(|| b.last_opened_at.cmp(&a.last_opened_at))
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.path.cmp(&b.path))
    });
    let mut unpinned_seen = 0usize;
    entries.retain(|entry| {
        if entry.pinned {
            return true;
        }
        unpinned_seen += 1;
        unpinned_seen <= MAX_UNPINNED_RECENT_LIBRARIES
    });
}

/// フィールド単位のフォールバック付きデコード（未知値・破損値があっても他フィールドを失わない）。
fn decode_field<T: DeserializeOwned + Default>(map: &Map<String, Value>, key: &str) -> T {
    let Some(value) = map.get(key) else {
        return T::default();
    };
    serde_json::from_value(value.clone()).unwrap_or_else(|err| {
        tracing::warn!(field = key, %err, "アプリ設定の一部を読めなかったため既定値を使います");
        T::default()
    })
}

/// `player` をフィールド単位でデコードする（1 項目が壊れても音量など他の項目を保つ）。
fn decode_player_prefs(map: &Map<String, Value>) -> PlayerPrefs {
    let Some(value) = map.get("player") else {
        return PlayerPrefs::default();
    };
    let Some(obj) = value.as_object() else {
        tracing::warn!(
            field = "player",
            "アプリ設定の player が不正な形式のため既定値を使います"
        );
        return PlayerPrefs::default();
    };
    let defaults = PlayerPrefs::default();
    let pick = |key: &str, fallback: Value| -> Value { obj.get(key).cloned().unwrap_or(fallback) };
    let decode_or = |key: &str, fallback: Value| -> Value { pick(key, fallback) };
    PlayerPrefs {
        volume: serde_json::from_value(decode_or("volume", Value::from(defaults.volume)))
            .unwrap_or_else(|err| {
                tracing::warn!(field = "player.volume", %err, "既定値を使います");
                defaults.volume
            }),
        bgm_through_images: serde_json::from_value(decode_or(
            "bgmThroughImages",
            Value::from(defaults.bgm_through_images),
        ))
        .unwrap_or_else(|err| {
            tracing::warn!(field = "player.bgmThroughImages", %err, "既定値を使います");
            defaults.bgm_through_images
        }),
        bgm_loop: serde_json::from_value(decode_or("bgmLoop", Value::from(defaults.bgm_loop)))
            .unwrap_or_else(|err| {
                tracing::warn!(field = "player.bgmLoop", %err, "既定値を使います");
                defaults.bgm_loop
            }),
        image_duration_ms: serde_json::from_value(decode_or(
            "imageDurationMs",
            Value::from(defaults.image_duration_ms),
        ))
        .unwrap_or_else(|err| {
            tracing::warn!(field = "player.imageDurationMs", %err, "既定値を使います");
            defaults.image_duration_ms
        }),
        sfx_audition: serde_json::from_value(decode_or(
            "sfxAudition",
            Value::from(defaults.sfx_audition),
        ))
        .unwrap_or_else(|err| {
            tracing::warn!(field = "player.sfxAudition", %err, "既定値を使います");
            defaults.sfx_audition
        }),
    }
}

/// `tools` をエントリ単位でデコードする。
fn decode_tools(map: &Map<String, Value>) -> BTreeMap<String, PathBuf> {
    let Some(value) = map.get("tools") else {
        return BTreeMap::new();
    };
    let Some(obj) = value.as_object() else {
        tracing::warn!(
            field = "tools",
            "アプリ設定の tools が不正な形式のため既定値を使います"
        );
        return BTreeMap::new();
    };
    let mut out = BTreeMap::new();
    for (k, v) in obj {
        match serde_json::from_value::<PathBuf>(v.clone()) {
            Ok(path) => {
                out.insert(k.clone(), path);
            }
            Err(err) => {
                tracing::warn!(field = "tools", tool = k, %err, "不正なツール設定をスキップします");
            }
        }
    }
    out
}

/// `download` をフィールド単位でデコードする。
fn decode_download_prefs(map: &Map<String, Value>) -> DownloadPrefs {
    let Some(value) = map.get("download") else {
        return DownloadPrefs::default();
    };
    let Some(obj) = value.as_object() else {
        tracing::warn!(
            field = "download",
            "アプリ設定の download が不正な形式のため既定値を使います"
        );
        return DownloadPrefs::default();
    };
    let cookies = decode_field::<CookieSource>(obj, "cookies");
    let rules = match obj.get("rules") {
        None => Vec::new(),
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|item| match serde_json::from_value::<DownloadRule>(item.clone()) {
                Ok(rule) => Some(rule),
                Err(err) => {
                    tracing::warn!(field = "download.rules", %err, "不正な取得規則をスキップします");
                    None
                }
            })
            .collect(),
        Some(_) => {
            tracing::warn!(
                field = "download.rules",
                "アプリ設定の download.rules が配列ではないため既定値を使います"
            );
            Vec::new()
        }
    };
    DownloadPrefs { cookies, rules }
}

/// `recentLibraries` を要素単位でデコードする（1 件壊れていても他の履歴を失わない）。
fn decode_recent_libraries(map: &Map<String, Value>) -> Vec<RecentLibrary> {
    let Some(value) = map.get("recentLibraries") else {
        return Vec::new();
    };
    let Some(items) = value.as_array() else {
        tracing::warn!(
            field = "recentLibraries",
            "アプリ設定の recentLibraries が配列ではないため既定値を使います"
        );
        return Vec::new();
    };
    items
        .iter()
        .filter_map(
            |item| match serde_json::from_value::<RecentLibrary>(item.clone()) {
                Ok(entry) if !entry.path.as_os_str().is_empty() => Some(entry),
                Ok(_) => None,
                Err(err) => {
                    tracing::warn!(
                        field = "recentLibraries",
                        %err,
                        "不正な最近開いたライブラリ項目をスキップします"
                    );
                    None
                }
            },
        )
        .collect()
}

/// 読む。なければ、または JSON 自体が壊れていれば既定値。
/// 個別フィールドの未知値や破損は、そのフィールドのみ既定値へフォールバックし他の有効な設定を保持する。
pub fn load(path: &Path) -> AppConfig {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return AppConfig::default(),
        Err(err) => {
            tracing::warn!(%err, "アプリの設定を読めなかったので既定値を使います");
            return AppConfig::default();
        }
    };
    let root: Value = match serde_json::from_str(&text) {
        Ok(value) => value,
        Err(err) => {
            tracing::warn!(%err, "アプリの設定を読めなかったので既定値を使います");
            return AppConfig::default();
        }
    };
    let Some(map) = root.as_object() else {
        tracing::warn!("アプリの設定がオブジェクトではないため既定値を使います");
        return AppConfig::default();
    };

    let mut config = AppConfig {
        last_library: decode_field::<Option<PathBuf>>(map, "lastLibrary"),
        recent_libraries: decode_recent_libraries(map),
        theme: decode_field::<ThemePreference>(map, "theme"),
        player: decode_player_prefs(map),
        tools: decode_tools(map),
        download: decode_download_prefs(map),
    };
    config.normalize_recent_libraries();
    config
}

/// 書く（一時ファイルに書いてから置き換える。置き換え失敗時は `.tmp` を掃除する）。
pub fn save(path: &Path, config: &AppConfig) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let text = serde_json::to_string_pretty(config).map_err(std::io::Error::other)?;
    let temp = path.with_extension("json.tmp");
    std::fs::write(&temp, text)?;
    if let Err(err) = std::fs::rename(&temp, path) {
        let _ = std::fs::remove_file(&temp);
        return Err(err);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_tolerates_broken_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub/app.json");
        assert_eq!(load(&path), AppConfig::default());

        let lib_path = PathBuf::from("/Users/me/Pictures/Kura Library.kuralib");
        let config = AppConfig {
            last_library: Some(lib_path.clone()),
            recent_libraries: vec![RecentLibrary {
                path: lib_path,
                name: "Kura Library".into(),
                last_opened_at: 1_700_000_000_000,
                pinned: true,
            }],
            theme: ThemePreference::Light,
            player: PlayerPrefs {
                volume: 40,
                bgm_loop: true,
                ..PlayerPrefs::default()
            },
            tools: BTreeMap::from([("yt-dlp".into(), PathBuf::from("/opt/tools/yt-dlp"))]),
            download: DownloadPrefs {
                cookies: CookieSource::Firefox,
                rules: vec![],
            },
        };
        save(&path, &config).unwrap();
        assert_eq!(load(&path), config);

        // M4 までの設定（player・theme・recentLibraries がない）も読め、lastLibrary から履歴を引き継ぐ
        std::fs::write(&path, r#"{"lastLibrary": "/a.kuralib"}"#).unwrap();
        let migrated = load(&path);
        assert_eq!(migrated.player, PlayerPrefs::default());
        assert_eq!(migrated.theme, ThemePreference::Dark);
        assert_eq!(migrated.recent_libraries.len(), 1);
        assert_eq!(
            migrated.recent_libraries[0].path,
            PathBuf::from("/a.kuralib")
        );
        assert_eq!(migrated.recent_libraries[0].name, "a");
        assert!(!migrated.recent_libraries[0].pinned);

        std::fs::write(&path, "{ broken").unwrap();
        assert_eq!(load(&path), AppConfig::default());
    }

    #[test]
    fn per_field_fallback_preserves_valid_fields_when_one_field_is_corrupt() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.json");
        std::fs::write(
            &path,
            r#"{
                "lastLibrary": "/Users/me/Main.kuralib",
                "theme": "future-solarized",
                "player": {
                    "volume": 55,
                    "bgmLoop": "not-a-bool",
                    "sfxAudition": false
                },
                "recentLibraries": [
                    {"path": "/Users/me/Main.kuralib", "name": "Main", "lastOpenedAt": 200, "pinned": true},
                    {"broken": 123},
                    {"path": "/Users/me/Sub.kuralib", "name": "Sub", "lastOpenedAt": 100, "pinned": false}
                ],
                "tools": {
                    "ffmpeg": "/opt/homebrew/bin/ffmpeg",
                    "broken": 42
                },
                "download": {
                    "cookies": "unknownBrowser",
                    "rules": ["bad-rule"]
                }
            }"#,
        )
        .unwrap();

        let loaded = load(&path);
        assert_eq!(
            loaded.last_library,
            Some(PathBuf::from("/Users/me/Main.kuralib")),
            "壊れた theme があっても lastLibrary を消さない"
        );
        assert_eq!(loaded.theme, ThemePreference::Dark);
        assert_eq!(loaded.player.volume, 55);
        assert!(!loaded.player.bgm_loop);
        assert!(!loaded.player.sfx_audition);
        assert_eq!(loaded.recent_libraries.len(), 2);
        assert_eq!(loaded.recent_libraries[0].name, "Main");
        assert!(loaded.recent_libraries[0].pinned);
        assert_eq!(loaded.recent_libraries[1].name, "Sub");
        assert_eq!(
            loaded.tools.get("ffmpeg"),
            Some(&PathBuf::from("/opt/homebrew/bin/ffmpeg"))
        );
        assert!(!loaded.tools.contains_key("broken"));
        assert_eq!(loaded.download.cookies, CookieSource::default());
        assert!(loaded.download.rules.is_empty());
    }

    #[test]
    fn recent_libraries_dedup_upsert_pin_remove_and_cap() {
        let dir = tempfile::tempdir().unwrap();
        let lib_a = dir.path().join("Alpha.kuralib");
        std::fs::create_dir(&lib_a).unwrap();
        let link_a = dir.path().join("AlphaLink.kuralib");
        std::os::unix::fs::symlink(&lib_a, &link_a).unwrap();

        let mut cfg = AppConfig::default();
        cfg.upsert_recent_library(&lib_a, 100);
        assert_eq!(cfg.recent_libraries.len(), 1);
        assert_eq!(cfg.recent_libraries[0].name, "Alpha");
        assert!(cfg.set_recent_library_pinned(&lib_a, true));
        assert!(cfg.recent_libraries[0].pinned);

        // シンボリックリンク経由で開き直しても重複せず pinned を維持する
        cfg.upsert_recent_library(&link_a, 200);
        assert_eq!(cfg.recent_libraries.len(), 1);
        assert!(cfg.recent_libraries[0].pinned);
        assert_eq!(cfg.recent_libraries[0].last_opened_at, 200);

        // 非ピン留めは MAX_UNPINNED_RECENT_LIBRARIES (20) 件で打ち切り、ピン留めは全件保持
        for i in 0..25 {
            let p = PathBuf::from(format!("/tmp/kura-nonexistent-{i:02}.kuralib"));
            cfg.upsert_recent_library(&p, 1000 + i as i64);
        }
        let pinned_count = cfg.recent_libraries.iter().filter(|e| e.pinned).count();
        let unpinned_count = cfg.recent_libraries.iter().filter(|e| !e.pinned).count();
        assert_eq!(pinned_count, 1);
        assert_eq!(unpinned_count, MAX_UNPINNED_RECENT_LIBRARIES);
        // ピン留めが先頭、その後は last_opened_at 降順
        assert!(cfg.recent_libraries[0].pinned);
        assert_eq!(cfg.recent_libraries[1].last_opened_at, 1024);
        assert_eq!(cfg.recent_libraries.last().unwrap().last_opened_at, 1005);

        // 削除（clear_last_if_matching 付き）
        cfg.last_library = Some(lib_a.clone());
        // 既に pinned=true なら no-op で false
        assert!(!cfg.set_recent_library_pinned(&lib_a, true));
        // 未登録パスのピン留めも false
        assert!(!cfg.set_recent_library_pinned(Path::new("/nope.kuralib"), true));
        assert!(cfg.remove_recent_library(&link_a, true));
        assert!(cfg.last_library.is_none());
        assert!(!cfg.recent_libraries.iter().any(|e| e.pinned));
        // 二重削除は false（no-op）
        assert!(!cfg.remove_recent_library(&link_a, true));
    }

    #[test]
    fn clean_path_normalizes_dot_and_dotdot_and_load_never_canonicalizes() {
        assert_eq!(
            clean_path(Path::new("/Users/me/Pictures/../Desktop/./Alpha.kuralib/")),
            PathBuf::from("/Users/me/Desktop/Alpha.kuralib")
        );
        assert_eq!(
            clean_path(Path::new("/../../Alpha.kuralib")),
            PathBuf::from("/Alpha.kuralib")
        );
        assert_eq!(
            clean_path(Path::new("../sub/./nested/../Alpha.kuralib")),
            PathBuf::from("../sub/Alpha.kuralib")
        );
        assert_eq!(clean_path(Path::new("a/..")), PathBuf::from("."));
        assert_eq!(clean_path(Path::new("")), PathBuf::new());

        // save() の rename 失敗時は残骸 .json.tmp を掃除する
        let bad_dir = tempfile::tempdir().unwrap();
        let target_is_dir = bad_dir.path().join("app.json");
        std::fs::create_dir(&target_is_dir).unwrap();
        assert!(save(&target_is_dir, &AppConfig::default()).is_err());
        assert!(
            !target_is_dir.with_extension("json.tmp").exists(),
            "rename 失敗時に .json.tmp が残らない"
        );

        // load() は symlink に対して canonicalize() を呼ばず字句のまま保持する（ネットワークボリューム詰まり防止）
        let dir = tempfile::tempdir().unwrap();
        let real_lib = dir.path().join("Real.kuralib");
        std::fs::create_dir(&real_lib).unwrap();
        let sym_lib = dir.path().join("Sym.kuralib");
        std::os::unix::fs::symlink(&real_lib, &sym_lib).unwrap();

        let cfg_path = dir.path().join("app.json");
        let sym_with_dotdot = dir.path().join("sub/../Sym.kuralib");
        let json = serde_json::json!({
            "recentLibraries": [
                {
                    "path": sym_with_dotdot.to_string_lossy(),
                    "name": "Sym",
                    "lastOpenedAt": 100,
                    "pinned": false
                }
            ]
        });
        std::fs::write(&cfg_path, serde_json::to_string(&json).unwrap()).unwrap();

        let loaded = load(&cfg_path);
        assert_eq!(loaded.recent_libraries.len(), 1);
        assert_eq!(loaded.recent_libraries[0].path, clean_path(&sym_lib));
        assert_ne!(
            loaded.recent_libraries[0].path,
            std::fs::canonicalize(&real_lib).unwrap()
        );
    }

    /// 効果音の即再生は既定でオン（決定 13）。M11 より前の設定（sfxAudition がない）も読め、オンになる。切れば保存される。
    #[test]
    fn sfx_audition_defaults_on_and_old_files_still_load() {
        assert!(PlayerPrefs::default().sfx_audition);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.json");
        std::fs::write(
            &path,
            r#"{"player": {"volume": 40, "bgmThroughImages": false, "bgmLoop": true, "imageDurationMs": 5000}}"#,
        )
        .unwrap();
        let prefs = load(&path).player;
        assert_eq!((prefs.volume, prefs.bgm_loop), (40, true));
        assert!(prefs.sfx_audition, "古い設定ではオン");
        let config = AppConfig {
            player: PlayerPrefs {
                sfx_audition: false,
                ..prefs
            },
            ..AppConfig::default()
        };
        save(&path, &config).unwrap();
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .contains(r#""sfxAudition": false"#)
        );
        assert!(!load(&path).player.sfx_audition);
    }

    #[test]
    fn clamps_player_prefs() {
        let low = PlayerPrefs {
            volume: 300,
            image_duration_ms: 0,
            ..PlayerPrefs::default()
        }
        .clamped();
        assert_eq!((low.volume, low.image_duration_ms), (100, 1000));

        let exact_max = PlayerPrefs {
            image_duration_ms: 120_000,
            ..PlayerPrefs::default()
        }
        .clamped();
        assert_eq!(exact_max.image_duration_ms, 120_000);

        let over_max = PlayerPrefs {
            image_duration_ms: 200_000,
            ..PlayerPrefs::default()
        }
        .clamped();
        assert_eq!(over_max.image_duration_ms, 120_000);
    }
}
