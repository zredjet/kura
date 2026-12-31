//! OS の表示設定とアプリテーマに関するコマンド。

use kura_core::serve::MAIN_WEBVIEW;
use serde::Serialize;
use tauri::{AppHandle, Manager, State};

use super::blocking;
use crate::AppError;
use crate::config::ThemePreference;
use crate::navigation;
use crate::state::AppState;

/// OS の表示設定とアプリのテーマ設定。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct Appearance {
    /// 「透明度を下げる」がオンか。オンならガラスを不透明な面に置き換える。
    pub reduce_transparency: bool,
    /// アプリのテーマ設定（システム・ダーク・ライト）。
    pub theme: ThemePreference,
}

/// テーマ設定の更新結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct AppearanceTheme {
    pub theme: ThemePreference,
}

/// OS の表示設定とテーマ設定を返す。AppKit を呼ぶので同期コマンド（メインスレッドで実行）にしている。
#[tauri::command]
#[specta::specta]
pub fn appearance_get(state: State<'_, AppState>) -> Result<Appearance, AppError> {
    let appearance = Appearance {
        reduce_transparency: kura_mac::reduce_transparency(),
        theme: state.theme(),
    };
    tracing::debug!(?appearance, "appearance_get");
    Ok(appearance)
}

/// アプリのテーマ設定を保存し、ネイティブの main ウインドウのテーマと背景色を即時反映する。
#[tauri::command]
#[specta::specta]
pub async fn appearance_set_theme(
    app: AppHandle,
    theme: ThemePreference,
) -> Result<AppearanceTheme, AppError> {
    let app_for_save = app.clone();
    let saved = blocking(move || {
        let state = app_for_save.state::<AppState>();
        state.set_theme(theme)
    })
    .await?;
    if let Some(window) = app.get_webview_window(MAIN_WEBVIEW) {
        navigation::apply_window_theme(&window, saved);
    }
    Ok(AppearanceTheme { theme: saved })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appearance_dtos_serialize_in_camel_case() {
        let dto = Appearance {
            reduce_transparency: true,
            theme: ThemePreference::System,
        };
        assert_eq!(
            serde_json::to_value(&dto).unwrap(),
            serde_json::json!({
                "reduceTransparency": true,
                "theme": "system",
            })
        );
        let updated = AppearanceTheme {
            theme: ThemePreference::Light,
        };
        assert_eq!(
            serde_json::to_value(updated).unwrap(),
            serde_json::json!({ "theme": "light" })
        );
    }
}
