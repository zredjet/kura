//! 開発用ツール。
//!
//! - `import --library <path> [--create] [--close-after-ms N] [<src>...]`：取り込む（<src> を省くと、中断していた取り込みの
//!   再開だけ待つ。`--close-after-ms` は N ms 待ってジョブの途中でライブラリを閉じ、閉じるのにかかった時間を出す）
//! - `download --library <path> <url>...`：アプリと同じジョブで取得してライブラリに入れる（M7 の確認用）
//! - `check --library <path>`：件数と整合性（DB とファイルの食い違い）を表示する
//! - `retired --library <path> [--again]`：退役する読み取り側と外した読み取り側（M16 段 10 で外した symphonia の Vorbis・AAC。
//!   `kura_core::edit::retire::watched_ids`）で読んだバージョンの入力のうち、アンカーのないものの数（記録の識別子 × バージョンのファイルの状態
//!   ごと）・移し終えたフラグ・移したアンカーの数と大きさ・最後の移し替えのジョブの結果を出す（M16 段 5。アプリを閉じてから回す。DB を
//!   読み取り専用で開き、ジョブもマイグレーションも動かさない）。残りがあれば失敗で終わる（段 10 の前に 0 を確認した。外した読み取り側
//!   の残りは作り直せないバージョン）。`--again` は先に移し終えたフラグを消す（ライブラリを開いてロックを取る。次にアプリで開くと移し替えの
//!   ジョブをまた投入する。元や記録を修正したあとのやり直しに）
//! - `seed --items <件数> --out <path> [--analysis pending|ready] [--audio <百分率>] [--no-art]`：ダミーライブラリを作る
//!   （グリッドと起動時間の計測用。`--analysis ready` は画像・音声にダミーの事実を入れて解析済みにし、音声には波形のレベルのファイルも
//!   置く。`--audio` は音楽の割合、`--no-art` は音楽にジャケットを付けない（グリッドの実波形の計測。`seed` の冒頭））
//! - `assets --out <dir>`：形式の表の画像・フォント・3D の行ごとの見本と、動画・音声の見本を書く（M11 の形式の網羅。
//!   `assets` の冒頭）
//! - `selftest-library --out <path> [--web <dir>] [--font <ttf>]`：kura:// と CSP を実機で確認するライブラリ
//!   （`VITE_KURA_SELFTEST=1` のフロントが試す。`selftest` の冒頭）
//! - `bench query --library <path> [--fake-facts]`：一覧の取得の速さを測る（`--fake-facts` は素材の事実の擬似の行を
//!   入れて、透過・ループ・ラウドネスなどの検索も計測し、終わったら消す。`bench_facts` の冒頭）
//! - `bench thumbs --src <画像のフォルダ> [--threads N]`：画像サムネイルの速さを測る（NFR-04）
//! - `bench thumbs-job --src <dir> [--threads N] [--engine-cap MiB] [--no-engine] [--out <dir>]`：サムネイルのジョブ
//!   （経路の割り振り・エンジンの経路の予算込み）の速さを測る（NFR-04。M11。`bench_thumbs` の冒頭）
//! - `bench migrate (--library <path> | --items <件数> [--history]) [--runs 3]`：マイグレーションの時間と照合
//!   （docs/data-model.md §5。`bench_migrate` の冒頭）
//! - `bench svg-worker [--src <dir>] [--limit N] [--parallel N] [--spawns N]`：SVG のワーカー（別のプロセスで読む。決定 23）の
//!   子の起動の計算コストと、ふつうの SVG をプロセスの中とワーカーで読んだ時間・結果の一致（`bench_svg` の冒頭）
//! - `bench analyze --kind image|audio [--limit N] [--src <dir>] [--json <file>]`：解析のジョブの件数/秒・1 件の
//!   p50・p95・ピークのメモリ（`bench_analyze` の冒頭）
//! - `bench edit [--quick] [--threads 3,4,16] [--photo <file>] [--json <file>] [--markdown <file>] …`：編集の性能
//!   （NFR-11〜17。`bench_edit` の冒頭）
//! - `edit shape --in <file>` / `edit render --doc <文書.json> --in <file> --out <file>`：編集のエンジンを手動で確認する（docs/editing.md）
//! - `edit crash-loop --library <新しい場所> [--runs 50] [--seed 1] [--audio-minutes 0] [--batch [N]]`：保存を繰り返す子を SIGKILL しては開き直し、食い違いを数える
//!   （M12。`--batch` は一括加工のジョブを落とし、どのアイテムもちょうど 1 回だけ適用したかを確認する。M14。`crash_loop` の冒頭）
//! - `vorbis-quality --out <dir> [--quick] [--input <file>]... [--reference <音>/<ラベル>=<ogg>]...`：
//!   自作の Ogg Vorbis のエンコーダの品質を記録する（M10 段 7。`vorbis_quality` の冒頭）

/// アプリと同じ確保器（大きな確保を OS へすぐ返す。計測をアプリに合わせる。SVG のワーカーのときだけ確保の上限を付ける）。
#[global_allocator]
static ALLOC: kura_mac::ReturningAllocator = kura_mac::ReturningAllocator::new();

mod assets;
mod bench;
mod bench_analyze;
mod bench_app;
mod bench_edit;
mod bench_facts;
mod bench_migrate;
mod bench_project;
mod bench_svg;
mod bench_thumbs;
mod crash_loop;
mod edit;
mod mem_smoke;
mod seed;
mod selftest;
mod vorbis_quality;

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use kura_core::codec_ext::svg_worker::{self, WorkerCommand};
use kura_core::download::{CookieSource, DownloadInput, DownloadOptions, detect, start_download};
use kura_core::edit::{CodecSet, EngineFactory, RuntimeConfig};
use kura_core::import::{ImportInput, ImportOptions, start_import};
use kura_core::jobs::{EventSink, JobFilter, JobKind, JobState};
use kura_core::library::{LibrarySession, Services, UpgradeEvent, UpgradeHooks, check_files};

const USAGE: &str = "使い方: kura-devtools import --library <path> [--create] [<src>...] | \
                     download --library <path> <url>... | check --library <path> | \
                     retired --library <path> [--again] | \
                     vorbis-quality --out <dir> [--quick] [--input <file>]... [--reference <音>/<ラベル>=<ogg>]...";

/// アプリと同じ libmalloc の設定（アプリは Info.plist の `LSEnvironment`。ADR-183）で動くように、なければ付けて自分を再起動する
/// （libmalloc は起動のときに読むので、走り出してからは変えられない。計測をアプリに合わせる）。比べるときは値を `0` にして起動
/// する。再起動できなければ理由を返し、そのまま続ける（戻ってくるのは再起動できなかったときだけ）。
#[cfg(unix)]
fn with_app_malloc() -> Option<std::io::Error> {
    use std::os::unix::process::CommandExt;
    if std::env::var_os(kura_mac::SPACE_EFFICIENT_ENV).is_some() {
        return None;
    }
    let exe = match std::env::current_exe() {
        Ok(exe) => exe,
        Err(err) => return Some(err),
    };
    Some(
        std::process::Command::new(exe)
            .args(std::env::args_os().skip(1))
            .env(kura_mac::SPACE_EFFICIENT_ENV, "1")
            .exec(),
    )
}

#[cfg(not(unix))]
fn with_app_malloc() -> Option<std::io::Error> {
    None
}

fn main() -> ExitCode {
    // SVG のワーカーとして起動された（アプリと同じ組で SVG を読むとき、自分を `--kura-svg-worker` 付きで起動する。決定 23）
    if svg_worker::is_worker_invocation() {
        return svg_worker::serve(&kura_mac::pinned_options(), ALLOC.meter());
    }
    // ML のワーカーとして起動された（`--kura-ml-worker`。M26 段 2・ADR-272）
    if kura_core::ml_worker::is_worker_invocation() {
        return kura_core::ml_worker::serve(&kura_mac::VisionMlBackend, ALLOC.meter());
    }
    let restart_failed = with_app_malloc();
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_target(false)
        .init();
    if let Some(err) = restart_failed {
        tracing::warn!("アプリと同じ確保の設定で起動し直せません: {err}");
    }

    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("import") => import(&args[1..]),
        Some("download") => download(&args[1..]),
        Some("check") => check(&args[1..]),
        Some("retired") => retired(&args[1..]),
        Some("seed") => seed::run(&args[1..]),
        Some("assets") => assets::run(&args[1..]),
        Some("selftest-library") => selftest::run(&args[1..]),
        Some("bench") => bench::run(&args[1..]),
        Some("edit") => edit::run(&args[1..]),
        Some("vorbis-quality") => vorbis_quality::run(&args[1..]),
        _ => Err(USAGE.to_string()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            tracing::error!("{message}");
            ExitCode::FAILURE
        }
    }
}

struct Args {
    library: PathBuf,
    create: bool,
    sources: Vec<PathBuf>,
    /// 取り込みを投入してからこれだけ待ってライブラリを閉じ、閉じるのにかかった時間を出す（終わるのを待たない）。
    close_after: Option<Duration>,
}

fn parse(args: &[String]) -> Result<Args, String> {
    let mut library = None;
    let mut create = false;
    let mut sources = Vec::new();
    let mut close_after = None;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--library" => library = it.next().map(PathBuf::from),
            "--create" => create = true,
            "--close-after-ms" => {
                close_after = it
                    .next()
                    .and_then(|n| n.parse::<u64>().ok())
                    .map(Duration::from_millis);
            }
            other => sources.push(PathBuf::from(other)),
        }
    }
    Ok(Args {
        library: library.ok_or(USAGE)?,
        create,
        sources,
        close_after,
    })
}

/// アプリ（src-tauri の `MacEngineFactory`）と同じエンジンの部品の作り方：物理メモリは kura-mac、コーデックセットは
/// [`app_codecs`]。
struct MacEngineFactory;

impl EngineFactory for MacEngineFactory {
    fn runtime_config(&self) -> RuntimeConfig {
        RuntimeConfig {
            physical_memory: kura_mac::physical_memory(),
            ..RuntimeConfig::default()
        }
    }

    fn codecs(&self, work_dir: &std::path::Path) -> CodecSet {
        app_codecs(work_dir)
    }

    fn durability(&self) -> std::sync::Arc<dyn kura_core::edit::Durability> {
        std::sync::Arc::new(kura_mac::MacDurability)
    }
}

/// アプリと同じコーデックセット：固定の段（SVG の文字はシステムのフォント）→ macOS → ffmpeg。SVG は自分をワーカーとして起動した
/// 別のプロセスで読む（決定 23。`svg_worker`）。`work_dir` は ffmpeg の一時ファイルの保存場所。
pub(crate) fn app_codecs(work_dir: &std::path::Path) -> CodecSet {
    let opts = kura_mac::pinned_options();
    let mut set = kura_mac::full_codec_set(&opts, work_dir);
    if let Some(cmd) = svg_worker_command()
        && let Err(e) = svg_worker::install(&mut set, &opts, cmd)
    {
        tracing::error!("SVG のワーカーを準備できません: {e}");
    }
    set
}

/// SVG のワーカーを起動するコマンド：自分の実行ファイル（`--kura-svg-worker` 付き。起動のたびに kura-mac の
/// `current_executable` で今の場所を求める）。
#[cfg(not(test))]
fn svg_worker_command() -> Option<WorkerCommand> {
    Some(WorkerCommand::own_exe(kura_mac::current_executable))
}

/// テストのハーネス（`target/<profile>/deps/kura_devtools-…`）はワーカーになれないので、cargo が隣に作る実行ファイル
/// （`target/<profile>/kura-devtools`。結合テスト `tests/svg_worker.rs` が使うので `cargo test -p kura-devtools` で作られる）を
/// ワーカーにする。なければ（単体テストだけを組んだとき）SVG はプロセスの中で読む。渡す前に、プロセスで 1 度だけ温める
/// （[`warm_up_svg_worker`]）。
#[cfg(test)]
fn svg_worker_command() -> Option<WorkerCommand> {
    static WARMED: std::sync::Once = std::sync::Once::new();
    let exe = std::env::current_exe().ok()?;
    let bin = exe.parent()?.parent()?.join("kura-devtools");
    if !bin.is_file() {
        return None;
    }
    WARMED.call_once(|| {
        if let Err(e) = warm_up_svg_worker(&bin) {
            tracing::warn!("SVG のワーカーを温められません（そのまま使います）: {e}");
        }
    });
    Some(WorkerCommand::new(bin, [svg_worker::WORKER_ARG]))
}

/// テストのワーカーを温めるのを待つ上限（kura-core と結合テストの `tests/svg_worker.rs` が値の一致を確認するときの上限と同じ）。
#[cfg(test)]
const WARM_UP_TIMEOUT: Duration = Duration::from_secs(120);

/// テストのワーカー `bin` を、要求を送らずに 1 度起動して終わるのを待つ（要求が読めないエラーを返してすぐ終わる）。
///
/// macOS は、新しい実行ファイル（ビルドし直すたびに新しくなる）を最初に起動するとき、動かす前に確認する。このデバッグの
/// 実行ファイルで約 1 秒、確認はシステムで 1 つずつなので、ほかのビルド・テストが新しい実行ファイルを起動していると
/// その数だけ待つ（6 つ同時で 3〜8 秒）。待つのは起動（`spawn`）が戻ったあとなので、ワーカーの時間の上限（形は 2 秒）に
/// 数えられ、最初に読む SVG が「SVG を読むのに時間がかかりすぎます」で失敗になる（`assets` の形式の網羅のテストの
/// text.svg。全体の実行でときどき落ちた）。アプリのワーカーは動いている自分の実行ファイルなので、この待ちはない。時間の
/// 上限はアプリと同じのまま、ここで最初の起動を済ませる（kura-core の `tests/svg_worker.rs` も、時間を測る前に温める）。
#[cfg(test)]
fn warm_up_svg_worker(bin: &std::path::Path) -> Result<(), String> {
    let mut cmd = std::process::Command::new(bin);
    cmd.arg(svg_worker::WORKER_ARG);
    let out = kura_core::tools::run_with_timeout(&mut cmd, WARM_UP_TIMEOUT)
        .map_err(|e| format!("{} を起動できません: {e}", bin.display()))?;
    if !out.status.success() || out.stdout.is_empty() {
        return Err(format!(
            "{} が応答せずに終わりました（{}）",
            bin.display(),
            out.status
        ));
    }
    Ok(())
}

/// アプリと同じ渡しもの（メディアの実装・エンジンの部品・DB を新しいバージョンにするときの空きの確認）。通知はログに出す。
fn services() -> Services {
    Services::new(kura_mac::media_backend())
        .with_engine(Arc::new(MacEngineFactory))
        .with_upgrade(UpgradeHooks {
            free_space: Some(Arc::new(|path: &std::path::Path| {
                kura_mac::volume_capacity(path).map(|v| v.available_bytes)
            })),
            notify: Some(Arc::new(|event: &UpgradeEvent| {
                tracing::info!(?event, "ライブラリの DB の更新");
            })),
        })
}

fn progress_sink() -> EventSink {
    Arc::new(|event| {
        tracing::info!(
            id = event.id,
            state = event.state.as_str(),
            progress = event.progress.unwrap_or(0.0),
            message = event.message.as_deref().unwrap_or(""),
        );
    })
}

/// URL を取得してライブラリに入れる（アプリと同じダウンロードのジョブ。既定の選択で）。
fn download(args: &[String]) -> Result<(), String> {
    let args = parse(args)?;
    let session = LibrarySession::open(&args.library, progress_sink(), services())
        .map_err(|e| e.to_string())?;
    session.wait_ready();
    for url in &args.sources {
        let detection = detect(&url.to_string_lossy(), &[]).map_err(|e| e.to_string())?;
        let input = DownloadInput {
            detection,
            options: DownloadOptions::default(),
            cookies: CookieSource::None,
            redownload: false,
        };
        let id = start_download(session.jobs(), &input).map_err(|e| e.to_string())?;
        tracing::info!(id, url = %url.display(), "ダウンロードを投入しました");
    }
    if !session.jobs().wait_idle(Duration::from_secs(3600)) {
        return Err("1 時間待っても終わりませんでした".into());
    }
    let jobs = session
        .jobs()
        .list(&JobFilter {
            kinds: vec![JobKind::Download],
            states: vec![],
            limit: Some(args.sources.len().max(1) as u32),
        })
        .map_err(|e| e.to_string())?;
    let mut failed = None;
    for job in jobs {
        tracing::info!(
            id = job.id,
            state = job.state.as_str(),
            message = job.message.as_deref().unwrap_or(""),
            result = job.result_json.as_deref().unwrap_or(""),
            "ダウンロード"
        );
        if job.state == JobState::Failed {
            failed = job.message;
        }
    }
    match failed {
        Some(message) => Err(message),
        None => report(&session),
    }
}

fn import(args: &[String]) -> Result<(), String> {
    let args = parse(args)?;
    let session = if args.create {
        LibrarySession::create(&args.library, progress_sink(), services())
    } else {
        LibrarySession::open(&args.library, progress_sink(), services())
    }
    .map_err(|e| e.to_string())?;

    if !args.sources.is_empty() {
        let input = ImportInput {
            paths: args.sources,
            options: ImportOptions::default(),
        };
        let id = start_import(session.jobs(), &input).map_err(|e| e.to_string())?;
        tracing::info!(id, "取り込みを投入しました");
    }
    session.wait_ready();
    if let Some(after) = args.close_after {
        // 動いているジョブ（サムネイル・解析が SVG のワーカーを待っているところなど）の途中で閉じる
        std::thread::sleep(after);
        let started = std::time::Instant::now();
        drop(session);
        tracing::info!(
            close_ms = started.elapsed().as_secs_f64() * 1000.0,
            "ライブラリを閉じました"
        );
        return Ok(());
    }
    if !session.jobs().wait_idle(Duration::from_secs(3600)) {
        return Err("1 時間待っても終わりませんでした".into());
    }
    let jobs = session
        .jobs()
        .list(&JobFilter {
            kinds: vec![JobKind::Import, JobKind::Thumbnail],
            states: vec![],
            limit: Some(5),
        })
        .map_err(|e| e.to_string())?;
    for job in jobs {
        tracing::info!(
            id = job.id,
            state = job.state.as_str(),
            result = job.result_json.as_deref().unwrap_or(""),
            "ジョブ"
        );
        if job.state == JobState::Failed {
            return Err(job.message.unwrap_or_default());
        }
    }
    report(&session)
}

fn check(args: &[String]) -> Result<(), String> {
    let args = parse(args)?;
    let session = LibrarySession::open(&args.library, progress_sink(), services())
        .map_err(|e| e.to_string())?;
    session.wait_ready();
    report(&session)
}

/// 退役する読み取り側・外した読み取り側で読んだ、アンカーのないバージョンの入力を数える（M16 段 5・10。`kura_core::edit::retire::remaining_in`）。
/// `--again` は先に移し終えたフラグを消す（`retire::forget`）。残りがあれば失敗で終わる。
fn retired(args: &[String]) -> Result<(), String> {
    let again = args.iter().any(|a| a == "--again");
    let rest: Vec<String> = args.iter().filter(|a| *a != "--again").cloned().collect();
    let args = parse(&rest)?;
    if again {
        let lib = kura_core::library::Library::open(&args.library).map_err(|e| e.to_string())?;
        kura_core::edit::retire::forget(lib.db()).map_err(|e| e.to_string())?;
        drop(lib);
        tracing::info!(
            "移し終えたフラグを消しました（次にアプリで開くと、移し替えのジョブをまた投入します）"
        );
    }
    let ids = kura_core::edit::retire::watched_ids();
    let left =
        kura_core::edit::retire::remaining_in(&args.library, &ids).map_err(|e| e.to_string())?;
    let json = serde_json::to_string_pretty(&left).map_err(|e| e.to_string())?;
    tracing::info!("退役する読み取り側の移し替え：\n{json}");
    let gone: u64 = left
        .by_codec
        .iter()
        .filter(|(id, _)| kura_engine::codec::RETIRED_DECODERS.contains(&id.as_str()))
        .map(|(_, states)| states.values().sum::<u64>())
        .sum();
    if left.total == 0 {
        tracing::info!("アンカーのない旧バージョンの読み取りは残っていません");
        Ok(())
    } else if gone > 0 {
        Err(format!(
            "外した読み取り側で読んだ、アンカーのないバージョンの入力が {gone} 件あります（このアプリでは作り直せません：DecoderGone。外す前のバージョンのアプリで移し替えのジョブを回す必要がありました）。退役する読み取り側の残りは {} 件",
            left.total - gone
        ))
    } else {
        Err(format!(
            "アンカーのない旧バージョンの読み取りが {} 件残っています（アプリで開いて移し替えのジョブを回し、移せないものは理由をジョブのログで確認してください。修正したあとは --again）",
            left.total
        ))
    }
}

fn report(session: &LibrarySession) -> Result<(), String> {
    let info = session.info().map_err(|e| e.to_string())?;
    let (missing, orphans) = check_files(session.library().db(), session.library().layout())
        .map_err(|e| e.to_string())?;
    let staging = std::fs::read_dir(session.library().layout().staging_dir())
        .map(|d| d.count())
        .unwrap_or(0);
    tracing::info!(
        items = info.item_count,
        missing_files = missing,
        orphan_files = orphans,
        staging_files = staging,
        integrity_at_open = ?info.integrity,
        "ライブラリの状態"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use kura_engine::doc::DecodeOptions;
    use kura_engine::{Limits, NoMonitor, Value};

    use super::*;

    /// 開く経路はアプリと同じ部品を渡す：エンジンはライブラリごとに、使うまで作らない。作ると、予算は物理メモリから決まり、
    /// コーデックセットは macOS の段と、システムのフォント（文字を含む SVG を読める）を持つ。
    #[test]
    fn sessions_get_the_same_engine_as_the_app() {
        let dir = tempfile::tempdir().unwrap();
        let session = LibrarySession::create(&dir.path().join("L"), progress_sink(), services())
            .expect("ライブラリを作る");
        session.wait_ready();
        let engine = session.engine().expect("エンジンの部品");
        assert_eq!(
            engine.work_dir(),
            dir.path().join("L.kuralib/staging/engine")
        );
        assert!(engine.runtime_if_built().is_none());
        assert!(engine.codecs_if_built().is_none());

        let runtime = engine.runtime().unwrap();
        assert_eq!(
            runtime.budget().total(),
            kura_engine::budget::default_total(kura_mac::physical_memory())
        );
        let codecs = engine.codecs();
        if cfg!(target_os = "macos") {
            let heic = codecs
                .capabilities()
                .into_iter()
                .find(|c| c.format == "heic")
                .unwrap();
            assert!(
                heic.read
                    .iter()
                    .any(|r| r.codec == kura_mac::codec::IMAGEIO_DEC),
                "{:?}",
                heic.read
            );
            let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="120" height="40"><text x="4" y="30" font-family="sans-serif" font-size="24">Kq</text></svg>"##;
            // ワーカーはアプリと同じ時間の上限で読む。ビルドしたばかりのワーカーの最初の起動の待ち（ワークスペースのテストで
            // 時間切れになった原因）は、組を作るときに済ませてある（`warm_up_svg_worker`）
            let (value, _) = codecs
                .decode(
                    &mut Cursor::new(svg.as_bytes().to_vec()),
                    "svg",
                    &DecodeOptions::default(),
                    &Limits::default(),
                    &NoMonitor,
                )
                .expect("文字を含む SVG を読める");
            assert!(matches!(value, Value::Image(_)));
        }
    }

    /// テストのワーカーを温めると、要求のないワーカーが応答して終わるのを待つ（隣の実行ファイルがあるとき。単体テストだけを組んだ
    /// ときはワーカーがないので確認しない）。ワーカーでないもの（結果を書かずに終わる）・起動できないものはエラーにする。
    #[test]
    fn warming_up_the_test_worker_waits_for_its_answer() {
        let exe = std::env::current_exe().unwrap();
        let bin = exe
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("kura-devtools");
        if bin.is_file() {
            assert!(svg_worker_command().is_some());
            warm_up_svg_worker(&bin).unwrap();
        }
        let err = warm_up_svg_worker(std::path::Path::new("/usr/bin/true")).unwrap_err();
        assert!(err.contains("応答せずに終わりました"), "{err}");
        let err =
            warm_up_svg_worker(std::path::Path::new("/nonexistent/kura-devtools")).unwrap_err();
        assert!(err.contains("起動できません"), "{err}");
    }
}
