//! Kura の Tauri アプリ本体。コマンドは薄く保ち、ロジックは `kura-core` / `kura-mac` に置く。

mod commands;
mod config;
mod dto;
mod engine;
mod error;
mod ipc_registry;
#[cfg(any(debug_assertions, test))]
mod ipc_split;
mod logging;
mod navigation;
mod protocol;
mod shortcut;
mod state;

pub use error::{AppError, AppErrorCode};

#[cfg(any(debug_assertions, test))]
use std::path::Path;
use std::process::ExitCode;
use std::sync::OnceLock;
#[cfg(any(debug_assertions, test))]
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

#[cfg(any(debug_assertions, test))]
use specta_typescript::Typescript;
use tauri::Manager;
use tauri_specta::{Builder, collect_events};

use crate::state::AppState;

/// 起動した時刻（起動時間の計測に使う）。
static STARTED: OnceLock<Instant> = OnceLock::new();

/// 起動からの経過ミリ秒。
pub(crate) fn since_start_ms() -> u64 {
    STARTED
        .get()
        .map(|t| u64::try_from(t.elapsed().as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// 型生成を通さずに登録するコマンド（生バイトを返すもの）。
const RAW_COMMANDS: [&str; 1] = ["items_query_ids"];

/// 型生成を通さないコマンドのハンドラー。
fn raw_handler() -> impl Fn(tauri::ipc::Invoke<tauri::Wry>) -> bool + Send + Sync + 'static {
    tauri::generate_handler![commands::items::items_query_ids]
}

/// フロント用のドメイン分割型定義の出力先ディレクトリ（`src/ipc/generated/`）。
#[cfg(any(debug_assertions, test))]
const GENERATED_BINDINGS_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../src/ipc/generated");

/// コマンドとイベントを登録した tauri-specta のビルダー。
/// コマンドを増やすときは `src-tauri/src/ipc_registry.rs` の `with_ipc_commands!` へ 1 行だけ足す。
fn specta_builder() -> Builder<tauri::Wry> {
    Builder::<tauri::Wry>::new()
        .commands(ipc_registry::collect_commands())
        .events(collect_events![
            dto::JobProgress,
            dto::LoginShotEvent,
            dto::LibraryUpgradeEvent,
            commands::batch::BatchPrecheckProgress,
            commands::dragout::DragOutEnded,
            commands::ml_models::MlModelProgressEvent
        ])
        // ジョブの結果（resultJson）を読むための型
        .typ::<dto::ImportResultDto>()
        .typ::<dto::ExportResultDto>()
        // 種類の表（順・キューに入るか・プロキシ・長さ）。フロントの src/ipc/kinds.ts はこれを読む
        .typ::<dto::ItemKindInfoDto>()
        .constant("ITEM_KINDS", dto::item_kinds())
        // 検索の表（フィールドの名前・種類の語・半角と同じに扱う記号）。フロントの clauses.ts・ruleRows.ts・
        // kinds.ts はこれを読み、`透過:あり` を名前空間付きのタグとして扱わない（docs/search-query.md §3）
        .typ::<dto::QueryFieldNameDto>()
        .constant("QUERY_FIELD_NAMES", dto::query_field_names())
        .typ::<dto::QueryKindWordDto>()
        .constant("QUERY_KIND_WORDS", dto::query_kind_words())
        .typ::<dto::QuerySymbolDto>()
        .constant("QUERY_SYMBOLS", dto::query_symbols())
        // 解析の失敗の理由（`AssetFactsDto.errorCode`）。フロントの describe.test.ts が理由ごとの文言と照合する
        .constant("ANALYSIS_ERROR_CODES", dto::analysis_error_codes())
        // 編集の操作のカタログ（今のバージョンの操作の ID・バージョン・入力・引数の記述と表示の条件。エディタの「操作を追加」と引数パネルは
        // これを読む。docs/editing.md §7.2・§7.3）
        .typ::<kura_engine::op::OpDescriptor>()
        .constant("EDIT_OPS", commands::edit::edit_ops())
        // イコライザの範囲と既定（スペクトルの面・バンドの表。M17 段 5）
        .typ::<commands::edit::EditEqLimitsDto>()
        .typ::<commands::edit::EditEqDynamicLimitsDto>()
        .constant("EQ_LIMITS", commands::edit::eq_limits())
        // ID・ミリ秒・バイト数は 2^53 を超えないので number として扱う
        .dangerously_cast_bigints_to_number()
}

#[cfg(any(debug_assertions, test))]
static BINDINGS_TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[cfg(any(debug_assertions, test))]
/// `tauri-specta` 出力を 2 層 DAG の分割ファイルマップとして生成する（チェックアウトには書き込まない）。
fn render_split_bindings(
    builder: &Builder<tauri::Wry>,
) -> Result<std::collections::BTreeMap<String, String>, BindingsError> {
    let temp = std::env::temp_dir().join(format!(
        "kura-bindings-{}-{}.ts",
        std::process::id(),
        BINDINGS_TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let exported = builder.export(Typescript::default(), &temp);
    if let Err(err) = exported {
        let _ = std::fs::remove_file(&temp);
        return Err(err.into());
    }
    let rendered = std::fs::read_to_string(&temp);
    let _ = std::fs::remove_file(&temp);
    let rendered = rendered?;
    Ok(ipc_split::split_bindings(&rendered)?)
}

#[cfg(any(debug_assertions, test))]
/// 型定義を `src/ipc/generated/*.ts`（2 層 DAG ドメイン分割）へ書き出す。
/// 内容が変わったファイルだけ同じディレクトリに一時ファイルを作って `rename` で原子的に置き換える。
fn export_bindings(builder: &Builder<tauri::Wry>) -> Result<(), BindingsError> {
    let split = render_split_bindings(builder)?;
    let updated = ipc_split::write_generated_dir(Path::new(GENERATED_BINDINGS_DIR), &split)?;
    if updated > 0 {
        tracing::info!(updated, "型定義（src/ipc/generated/）を更新しました");
    }
    Ok(())
}

#[cfg(test)]
/// 生成済み `src/ipc/generated/*.ts` の鮮度をチェックアウト非破壊で厳密比較する（`KURA_CHECK_BINDINGS_FRESH=1`）。
fn check_bindings_fresh(
    builder: &Builder<tauri::Wry>,
    target_dir: &Path,
) -> Result<(), BindingsError> {
    let split = render_split_bindings(builder)?;
    ipc_split::verify_generated_dir_fresh(target_dir, &split)?;
    Ok(())
}

#[cfg(test)]
fn env_flag_enabled(val: Option<&str>) -> bool {
    matches!(val, Some("1" | "true" | "TRUE"))
}

#[cfg(any(debug_assertions, test))]
/// 内容が変わったときだけ `target` と同じディレクトリに一時ファイルを作って `rename` で
/// 原子的に置き換える（別ファイルシステム間の `EXDEV` を避ける）。
fn write_if_changed(target: &Path, rendered: &str) -> std::io::Result<bool> {
    match std::fs::read_to_string(target) {
        Ok(current) if current == rendered => return Ok(false),
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }
    replace_atomically(target, rendered)?;
    Ok(true)
}

#[cfg(any(debug_assertions, test))]
/// `target` と同じディレクトリに一時ファイルを作って `rename` で原子的に置き換える。
/// 書き込みや `rename` に失敗したら一時ファイルを消す。
fn replace_atomically(target: &Path, rendered: &str) -> std::io::Result<()> {
    let parent = target.parent().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "書き出し先に親ディレクトリがありません",
        )
    })?;
    let name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("bindings.ts");
    let staged = parent.join(format!(
        ".{name}.tmp-{}-{}",
        std::process::id(),
        BINDINGS_TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    if let Err(err) =
        std::fs::write(&staged, rendered).and_then(|()| std::fs::rename(&staged, target))
    {
        let _ = std::fs::remove_file(&staged);
        return Err(err);
    }
    Ok(())
}

#[cfg(any(debug_assertions, test))]
#[derive(Debug, thiserror::Error)]
enum BindingsError {
    #[error(transparent)]
    Export(#[from] specta_typescript::Error),
    #[error(transparent)]
    Split(#[from] ipc_split::SplitError),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// アプリを起動し、終了まで待つ。
pub fn run() -> ExitCode {
    let _ = STARTED.set(Instant::now());
    let context = tauri::generate_context!();
    let _log_guard = logging::init(logging::log_dir(&context.config().identifier).as_deref());

    let builder = specta_builder();

    #[cfg(debug_assertions)]
    if let Err(err) = export_bindings(&builder) {
        tracing::warn!(%err, "型定義（src/ipc/generated/）の書き出しに失敗しました");
    }

    let typed = builder.invoke_handler();
    let raw = raw_handler();
    // kura:// の ACAO と main の移動の制限に使う、アプリのページの origin（docs/architecture.md §4.1・§11）
    let origin = kura_core::serve::AppOrigin::new(
        tauri::is_dev(),
        context
            .config()
            .build
            .dev_url
            .as_ref()
            .map(tauri::Url::as_str),
    );
    let main_origin = origin.clone();
    tracing::debug!(origin = origin.as_str(), "アプリの origin");
    let app = tauri::Builder::<tauri::Wry>::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .invoke_handler(move |invoke: tauri::ipc::Invoke<tauri::Wry>| {
            if RAW_COMMANDS.contains(&invoke.message.command()) {
                raw(invoke)
            } else {
                typed(invoke)
            }
        })
        .register_asynchronous_uri_scheme_protocol("kura", move |ctx, request, responder| {
            // ラベル・Origin・メソッドの判定は、ファイルに触る前（スレッドを起動する前）に行う
            let head = match protocol::gate(ctx.webview_label(), &request, &origin) {
                protocol::Gate::Done(response) => {
                    responder.respond(response);
                    return;
                }
                protocol::Gate::Serve { head } => head,
            };
            let app = ctx.app_handle().clone();
            let origin = origin.clone();
            tauri::async_runtime::spawn_blocking(move || {
                responder.respond(protocol::respond(&app, &request, &origin, head));
            });
        })
        .setup(move |app| {
            builder.mount_events(app);
            let config_path = app.path().app_config_dir()?.join("app.json");
            let state = AppState::new(config_path);
            let initial_theme = state.theme();
            app.manage(state);
            // キャプチャ用の Google Chrome は PATH にないので、アプリの場所を既定にする
            if let Some(chrome) = kura_mac::find_chrome() {
                kura_core::tools::set_default_location(kura_core::capture::CHROME_TOOL, chrome);
            }
            // フルスクリーンを抜けたあとも、キー（シアターの esc など）が WebView に届くように（ADR-128）
            kura_mac::keep_webview_focus_on_fullscreen();
            // main のウインドウは tauri.conf.json では作らず（create: false）、移動の制限とテーマ設定を付けてここで作る（§11）。
            // 状態を manage したあとなので、ページの最初の invoke から AppState がある
            navigation::create_main_window(app, main_origin, initial_theme)?;
            tracing::info!(version = env!("CARGO_PKG_VERSION"), "Kura を起動しました");
            Ok(())
        })
        .build(context);

    match app {
        Ok(app) => {
            app.run(|handle, event| {
                if let tauri::RunEvent::Exit = event {
                    // 実行中のジョブを止めて DB を閉じる（取り込みは次回の起動で続きから）
                    if let Some(state) = handle.try_state::<AppState>() {
                        // ログイン用の Chrome も閉じる（DevTools のポートを開いたままにしない。ADR-111）
                        state.close_login();
                        // 進行中の AI モデルダウンロードを中止する（M32b-1）
                        state.cancel_ml_downloads();
                        state.close();
                    }
                }
            });
            ExitCode::SUCCESS
        }
        Err(err) => {
            tracing::error!(%err, "アプリの実行に失敗しました");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    /// `cargo test` でも型定義を書き出す（GUI を起動せずに bindings を更新できる）。
    /// `KURA_CHECK_BINDINGS_FRESH=1` 指定時はチェックアウトを書き換えず鮮度のみ厳密検証する（`/verify` 用）。
    #[test]
    fn export_bindings() {
        let builder = super::specta_builder();
        let fresh_val = std::env::var("KURA_CHECK_BINDINGS_FRESH").ok();
        if super::env_flag_enabled(fresh_val.as_deref()) {
            super::check_bindings_fresh(&builder, super::Path::new(super::GENERATED_BINDINGS_DIR))
                .expect("src/ipc/generated/ の鮮度検証に失敗しました（`cargo test -p kura-app --lib export_bindings` で再生成してください）");
        } else {
            super::export_bindings(&builder).unwrap();
        }
    }

    #[test]
    fn env_flag_enabled_parses_boolean_values_strictly() {
        assert!(super::env_flag_enabled(Some("1")));
        assert!(super::env_flag_enabled(Some("true")));
        assert!(super::env_flag_enabled(Some("TRUE")));
        assert!(!super::env_flag_enabled(Some("0")));
        assert!(!super::env_flag_enabled(Some("")));
        assert!(!super::env_flag_enabled(None));
    }

    /// `write_if_changed` は内容が変わったときだけ同じディレクトリの `.tmp` から原子的に置き換え、
    /// 失敗時も含めて一時ファイルを残さない。
    #[test]
    fn write_if_changed_replaces_atomically_without_leaving_temp_files() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("bindings.ts");

        assert!(super::write_if_changed(&target, "v1").unwrap());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "v1");
        assert!(!super::write_if_changed(&target, "v1").unwrap());
        assert!(super::write_if_changed(&target, "v2").unwrap());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "v2");

        let entries: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec!["bindings.ts"]);

        // `read_to_string` のエラー（NotFound 以外）もそのまま返し、一時ファイルを残さない。
        // また `rename` が失敗する場合（置き換え先がディレクトリ）も `.tmp-*` を消す
        let fail_dir = tempfile::tempdir().unwrap();
        let blocked = fail_dir.path().join("blocked");
        std::fs::create_dir(&blocked).unwrap();
        assert!(super::write_if_changed(&blocked, "v3").is_err());
        assert!(super::replace_atomically(&blocked, "v3").is_err());
        let fail_entries: Vec<_> = std::fs::read_dir(fail_dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(fail_entries, vec!["blocked"]);
    }

    /// 型定義に、引数の記述のフラグ（`origin`・`binds`）と新しい引数の種類（余白・キャンバスの長さ）が出る（M14 段 1）。
    /// `EDIT_OPS` の各引数にも同じ項目が入る。
    #[test]
    fn bindings_describe_param_origin_and_binds() {
        let temp =
            std::env::temp_dir().join(format!("kura-bindings-origin-{}.ts", std::process::id()));
        super::specta_builder()
            .export(super::Typescript::default(), &temp)
            .unwrap();
        let ts = std::fs::read_to_string(&temp).unwrap();
        std::fs::remove_file(&temp).unwrap();
        for needle in [
            "export type Origin = ",
            "\"free\" | ",
            "\"ratio\" | ",
            "\"source\";",
            "export type BindKind = ",
            "\"frameMs\" | ",
            "origin: Origin,",
            "binds: BindKind[],",
            "hidden: boolean,",
            "{ type: \"margin\" }",
            "{ type: \"canvasLength\" }",
            "\"binds\":[],",
            "\"origin\":\"free\",",
            "\"hidden\":false,",
            "\"hidden\":true,",
        ] {
            assert!(ts.contains(needle), "bindings に {needle} がありません");
        }
    }
}
