//! main の WebView の移動を、アプリの origin の中に限る（docs/architecture.md §11）。
//!
//! main を kura:// の SVG などへ移すと、そのページのスクリプトから invoke が通ってしまう（M11 の調べで実測）。
//! そこで tauri.conf.json の main のウインドウは `create: false` にし、setup で設定のまま（titleBarStyle などを落とさず）
//! `on_navigation` を付けて作る。WKWebView は iframe の読み込みにも同じ判定を呼ぶので、枠も開かない。
//!
//! さらに初回描画前のフラッシュを防ぐため、`AppConfig.theme` に応じたネイティブテーマ・背景色と、
//! `WebviewWindowBuilder::initialization_script`（CSP の `default-src 'self'` を保ったまま `index.html` へ
//! インライン `<script>` を置かずに `data-theme` と `data-canvas-bg` を同期適用）を設定する（M28-2）。

use kura_core::serve::{AppOrigin, MAIN_WEBVIEW};
use tauri::utils::config::WindowConfig;
use tauri::webview::Color;
use tauri::{App, Manager, Theme, Url, WebviewWindow, WebviewWindowBuilder, WindowEvent};

use crate::config::ThemePreference;
use crate::state::AppState;

/// ダークモード時のウインドウ背景色（`tokens.css` の `--bg-window: #121214` と一致）。
pub const DARK_WINDOW_BG: Color = Color(0x12, 0x12, 0x14, 0xFF);

/// ライトモード時のウインドウ背景色（`tokens.css` の `--bg-window: #F3F3F5` と一致）。
pub const LIGHT_WINDOW_BG: Color = Color(0xF3, 0xF3, 0xF5, 0xFF);

/// `ThemePreference` を Tauri ネイティブウインドウのテーマ指定へ変換する（`System` は `None` で OS 追従）。
pub fn native_theme_for(pref: ThemePreference) -> Option<Theme> {
    match pref {
        ThemePreference::System => None,
        ThemePreference::Dark => Some(Theme::Dark),
        ThemePreference::Light => Some(Theme::Light),
    }
}

/// 解決済みテーマに対応するネイティブウインドウ背景色。
pub fn window_bg_for_theme(theme: Theme) -> Color {
    match theme {
        Theme::Light => LIGHT_WINDOW_BG,
        _ => DARK_WINDOW_BG,
    }
}

/// `WindowConfig` へテーマ設定と背景色を反映する。
/// `System` / `Dark` / `Light` のいずれでも `background_color.is_some()` を必ず満たす。
pub fn configure_main_window_config(
    mut config: WindowConfig,
    pref: ThemePreference,
    system_theme: Option<Theme>,
) -> WindowConfig {
    config.theme = native_theme_for(pref);
    let resolved = match pref {
        ThemePreference::Dark => Theme::Dark,
        ThemePreference::Light => Theme::Light,
        ThemePreference::System => system_theme.unwrap_or(Theme::Dark),
    };
    config.background_color = Some(window_bg_for_theme(resolved));
    config
}

/// 初回描画前に `<html>` へ `data-theme-pref`・`data-theme`・`data-canvas-bg` を同期適用する WKUserScript を生成する。
/// `index.html` へインライン `<script>` を置かずにフラッシュを防止する（CSP 準拠）。
/// `DocumentStart` で `documentElement` が未生成の場合も `DOMContentLoaded` で再適用し、`Set` で許可リスト判定する。
pub fn theme_init_script(pref: ThemePreference) -> String {
    let pref_str = pref.as_str();
    format!(
        r#"(function(){{var p="{pref_str}";var a=new Set(["checker-dark","checker-light","dark","gray","light-gray","black","white"]);function apply(){{var r=document.documentElement;if(!r)return false;var t=p==="system"?(typeof window.matchMedia==="function"?(window.matchMedia("(prefers-color-scheme: dark)").matches?"dark":"light"):"dark"):p;r.dataset.themePref=p;r.dataset.theme=t;var b="checker-dark";try{{var s=window.localStorage.getItem("kura.canvasBg");if(s&&a.has(s))b=s;}}catch(_e){{}}r.dataset.canvasBg=b;return true;}}if(!apply()){{document.addEventListener("DOMContentLoaded",apply,{{once:true}});}}}})();"#
    )
}

/// 実行中の main ウインドウへネイティブテーマと背景色を適用する。
pub fn apply_window_theme(window: &WebviewWindow, pref: ThemePreference) {
    if let Err(err) = window.set_theme(native_theme_for(pref)) {
        tracing::warn!(%err, ?pref, "ウインドウのテーマを切り替えられませんでした");
    }
    let resolved = match pref {
        ThemePreference::Dark => Theme::Dark,
        ThemePreference::Light => Theme::Light,
        ThemePreference::System => window.theme().unwrap_or(Theme::Dark),
    };
    if let Err(err) = window.set_background_color(Some(window_bg_for_theme(resolved))) {
        tracing::warn!(%err, ?pref, "ウインドウの背景色を更新できませんでした");
    }
}

/// tauri.conf.json の main のウインドウを、移動の制限とテーマ初期化スクリプトを付けて作る（Tauri が設定のウインドウを作るときと同じ `from_config`）。
pub fn create_main_window(
    app: &App,
    origin: AppOrigin,
    theme_pref: ThemePreference,
) -> Result<(), Box<dyn std::error::Error>> {
    let raw_config = app
        .config()
        .app
        .windows
        .iter()
        .find(|w| w.label == MAIN_WEBVIEW)
        .cloned()
        .ok_or("tauri.conf.json に main のウインドウがありません")?;
    let system_theme = if theme_pref == ThemePreference::System {
        kura_mac::system_is_dark().map(|dark| if dark { Theme::Dark } else { Theme::Light })
    } else {
        None
    };
    let config = configure_main_window_config(raw_config, theme_pref, system_theme);
    let init_script = theme_init_script(theme_pref);
    let window = WebviewWindowBuilder::from_config(app.handle(), &config)?
        .initialization_script(&init_script)
        .on_navigation(move |url| allow(&origin, url))
        .build()?;

    if theme_pref == ThemePreference::System
        && let Ok(actual) = window.theme()
    {
        let _ = window.set_background_color(Some(window_bg_for_theme(actual)));
    }

    // システム連動時は OS の外観変更イベントに追従してネイティブ背景色を同期する
    let handle = app.handle().clone();
    let win_for_event = window.clone();
    window.on_window_event(move |event| {
        if let WindowEvent::ThemeChanged(theme) = event
            && let Some(state) = handle.try_state::<AppState>()
            && state.theme() == ThemePreference::System
        {
            let _ = win_for_event.set_background_color(Some(window_bg_for_theme(*theme)));
        }
    });

    Ok(())
}

/// main の移動を許すか（アプリの origin の中だけ）。止めたものはログに残す。
fn allow(origin: &AppOrigin, url: &Url) -> bool {
    let ok = origin.allows_navigation(url.as_str());
    if !ok {
        // data: の URL などは長いので、先頭だけを残す（Url の文字列は ASCII）
        let shown = url.as_str().get(..200).unwrap_or(url.as_str());
        tracing::warn!(
            url = shown,
            "main の WebView（中の枠を含む）の移動を止めました"
        );
    }
    ok
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn main_navigates_only_within_the_app() {
        let release = AppOrigin::new(false, Some("http://localhost:1430/"));
        let dev = AppOrigin::new(true, Some("http://localhost:1430/"));
        // WebKit から来る形（tauri::Url に読んだもの）で確認する
        assert!(allow(&release, &url("tauri://localhost")));
        assert!(allow(&release, &url("tauri://localhost/index.html")));
        assert!(allow(&dev, &url("http://localhost:1430/")));
        assert!(allow(&dev, &url("http://localhost:1430/?t=1#x")));
        assert!(!allow(&release, &url("http://localhost:1430/")));
        assert!(!allow(&dev, &url("tauri://localhost")));
        for app in [&release, &dev] {
            for bad in [
                "kura://localhost/file/0000000000000000000000000000000000000000000000000000000000000000",
                "https://example.com/",
                "http://localhost:1431/",
                "file:///etc/passwd",
                "about:blank",
                "about:srcdoc",
                "data:text/html,<script>1</script>",
                "blob:tauri://localhost/1",
            ] {
                assert!(!allow(app, &url(bad)), "{} → {bad}", app.as_str());
            }
        }
    }

    #[test]
    fn main_window_is_built_with_navigation_guard() {
        // Tauri が読むのと同じ型で、main のウインドウが自動では作られず（setup で作る）、属性が残っていることを見る
        let config: tauri::utils::config::Config =
            serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        let mains: Vec<_> = config
            .app
            .windows
            .iter()
            .filter(|w| w.label == MAIN_WEBVIEW)
            .collect();
        assert_eq!(mains.len(), 1);
        let main = mains[0];
        assert!(
            !main.create,
            "main を Tauri に作らせると on_navigation が付きません"
        );
        assert_eq!(main.title, "Kura");
        assert_eq!(main.title_bar_style, tauri::utils::TitleBarStyle::Overlay);
        assert!(main.hidden_title);
        let position = main.traffic_light_position.as_ref().unwrap();
        assert_eq!((position.x, position.y), (25.0, 35.0));
        assert!(main.background_color.is_some());
        assert_eq!(
            main.background_throttling,
            Some(tauri::utils::config::BackgroundThrottlingPolicy::Disabled)
        );
        // 移動の制限を付けて作るウインドウが 1 つだけで、ほかのウインドウを設定から自動で作らない
        assert!(config.app.windows.iter().all(|w| !w.create));
    }

    #[test]
    fn theme_config_keeps_background_color_for_all_preferences() {
        let raw_config: tauri::utils::config::Config =
            serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        let base = raw_config
            .app
            .windows
            .into_iter()
            .find(|w| w.label == MAIN_WEBVIEW)
            .unwrap();

        let dark = configure_main_window_config(base.clone(), ThemePreference::Dark, None);
        assert_eq!(dark.theme, Some(Theme::Dark));
        assert!(dark.background_color.is_some());
        assert_eq!(dark.background_color, Some(DARK_WINDOW_BG));

        let light = configure_main_window_config(base.clone(), ThemePreference::Light, None);
        assert_eq!(light.theme, Some(Theme::Light));
        assert!(light.background_color.is_some());
        assert_eq!(light.background_color, Some(LIGHT_WINDOW_BG));

        let system_unknown =
            configure_main_window_config(base.clone(), ThemePreference::System, None);
        assert_eq!(system_unknown.theme, None);
        assert!(system_unknown.background_color.is_some());
        assert_eq!(system_unknown.background_color, Some(DARK_WINDOW_BG));

        let system_light =
            configure_main_window_config(base.clone(), ThemePreference::System, Some(Theme::Light));
        assert_eq!(system_light.theme, None);
        assert!(system_light.background_color.is_some());
        assert_eq!(system_light.background_color, Some(LIGHT_WINDOW_BG));

        let system_dark =
            configure_main_window_config(base, ThemePreference::System, Some(Theme::Dark));
        assert_eq!(system_dark.theme, None);
        assert!(system_dark.background_color.is_some());
        assert_eq!(system_dark.background_color, Some(DARK_WINDOW_BG));
    }

    #[test]
    fn theme_init_script_handles_all_modes_and_index_html_has_no_inline_script() {
        for pref in [
            ThemePreference::System,
            ThemePreference::Dark,
            ThemePreference::Light,
        ] {
            let script = theme_init_script(pref);
            assert!(script.contains(&format!(r#"var p="{}""#, pref.as_str())));
            assert!(script.contains("prefers-color-scheme: dark"));
            assert!(script.contains("dataset.themePref"));
            assert!(script.contains("dataset.theme"));
            assert!(script.contains("dataset.canvasBg"));
            assert!(
                script.contains("if(!r)return false") && script.contains("DOMContentLoaded"),
                "DocumentStart で documentElement が null でも落ちないガードが必要"
            );
            assert!(
                script.contains("new Set(") && script.contains("a.has(s)"),
                "Object.prototype キー（constructor/__proto__）を拒否するため Set.has で検証する"
            );
            assert!(
                script.contains(r#"typeof window.matchMedia==="function""#)
                    && script.contains(r#":"dark"):p"#),
                "matchMedia 非存在時は dark 既定に揃える"
            );
            for bg in [
                "checker-dark",
                "checker-light",
                "dark",
                "gray",
                "light-gray",
                "black",
                "white",
            ] {
                assert!(script.contains(bg), "欠落したキャンバス背景キー: {bg}");
            }
        }

        // CSP (default-src 'self'): index.html にインライン <script> を置かない
        let html = include_str!("../../index.html");
        for segment in html.split("<script").skip(1) {
            let tag_end = segment.find('>').unwrap_or(segment.len());
            let attrs = &segment[..tag_end];
            assert!(
                attrs.contains("src="),
                "index.html に src なしのインライン <script> を置いてはいけません: {attrs}"
            );
        }
    }
}
