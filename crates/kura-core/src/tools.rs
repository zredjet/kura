//! 外部ツール（ffmpeg・yt-dlp・gallery-dl など）の場所と実行。GUI アプリはシェルの PATH を引き継がないので、
//! 設定での指定 → Homebrew の場所 → PATH の順に探す。

use std::collections::{BTreeMap, VecDeque};
use std::ffi::OsString;
use std::io::{BufRead, BufReader};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError, RwLock};
use std::time::{Duration, Instant};

use serde::Serialize;

/// 探す場所（Apple Silicon と Intel の Homebrew）。
pub const SEARCH_DIRS: [&str; 2] = ["/opt/homebrew/bin", "/usr/local/bin"];

/// 状態を表示するツール（docs/architecture.md §9・§10。deno は yt-dlp が YouTube で使う。
/// chrome はキャプチャ用の Google Chrome）。
pub const KNOWN_TOOLS: [&str; 7] = [
    "yt-dlp",
    "gallery-dl",
    "deno",
    "ffmpeg",
    "ffprobe",
    "chrome",
    "mpv",
];

/// ツールの場所の指定を変えるテストを順に動かすためのロック（指定はアプリ全体で 1 つ）。
#[cfg(test)]
pub(crate) static TEST_TOOLS_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn defaults() -> &'static RwLock<BTreeMap<String, PathBuf>> {
    static DEFAULTS: OnceLock<RwLock<BTreeMap<String, PathBuf>>> = OnceLock::new();
    DEFAULTS.get_or_init(|| RwLock::new(BTreeMap::new()))
}

/// PATH にないツールの既定の場所（Google Chrome のアプリの中など。kura-mac が見つけて渡す）。
pub fn set_default_location(name: &str, path: PathBuf) {
    if let Ok(mut map) = defaults().write() {
        map.insert(name.to_string(), path);
    }
}

fn overrides() -> &'static RwLock<BTreeMap<String, PathBuf>> {
    static OVERRIDES: OnceLock<RwLock<BTreeMap<String, PathBuf>>> = OnceLock::new();
    OVERRIDES.get_or_init(|| RwLock::new(BTreeMap::new()))
}

/// 設定で指定した場所（ツール名 → 実行ファイル）。アプリの起動時と設定を変えたときに渡す。
pub fn set_overrides(map: BTreeMap<String, PathBuf>) {
    if let Ok(mut slot) = overrides().write() {
        *slot = map;
    }
}

/// 設定で指定した場所。
pub fn override_for(name: &str) -> Option<PathBuf> {
    overrides().read().ok()?.get(name).cloned()
}

/// ツールを探す（設定での指定 → 既定の場所 → Homebrew の場所 → PATH の順）。見つからなければ None。
pub fn find(name: &str) -> Option<PathBuf> {
    if let Some(path) = override_for(name).filter(|p| is_executable(p)) {
        return Some(path);
    }
    if let Some(path) = defaults()
        .read()
        .ok()
        .and_then(|m| m.get(name).cloned())
        .filter(|p| is_executable(p))
    {
        return Some(path);
    }
    let from_path = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
        .unwrap_or_default();
    SEARCH_DIRS
        .iter()
        .map(PathBuf::from)
        .chain(from_path)
        .map(|dir| dir.join(name))
        .find(|candidate| is_executable(candidate))
}

fn is_executable(path: &Path) -> bool {
    path.is_file()
}

/// 子プロセスに渡す PATH（指定した場所・Homebrew・元の PATH）。yt-dlp が ffmpeg を、gallery-dl が
/// ffmpeg（うごイラの変換）を見つけられるようにする。
pub fn child_path() -> OsString {
    let mut dirs: Vec<PathBuf> = overrides()
        .read()
        .map(|m| {
            m.values()
                .filter_map(|p| p.parent().map(Path::to_path_buf))
                .collect()
        })
        .unwrap_or_default();
    dirs.extend(SEARCH_DIRS.iter().map(PathBuf::from));
    if let Some(path) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path));
    }
    let mut seen = Vec::new();
    dirs.retain(|d| {
        let new = !seen.contains(d);
        seen.push(d.clone());
        new
    });
    std::env::join_paths(dirs).unwrap_or_default()
}

/// ツールの状態（ダウンロード画面の「外部ツール」）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolInfo {
    pub name: String,
    pub path: Option<PathBuf>,
    pub version: Option<String>,
    /// Homebrew で入れたもの（更新は `brew upgrade`）。
    pub homebrew: bool,
    /// 設定で場所を指定している。
    pub overridden: bool,
}

/// ツールを探してバージョンを読む（5 秒で打ち切る）。
pub fn inspect(name: &str) -> ToolInfo {
    let path = find(name);
    let version = path.as_ref().and_then(|p| {
        let flag = if name.starts_with("ff") {
            "-version"
        } else {
            "--version"
        };
        let output = run_with_timeout(Command::new(p).arg(flag), Duration::from_secs(5)).ok()?;
        let text = String::from_utf8_lossy(&output.stdout);
        parse_version(name, text.lines().next()?)
    });
    let homebrew = path.as_ref().is_some_and(|p| {
        std::fs::canonicalize(p)
            .unwrap_or_else(|_| p.clone())
            .to_string_lossy()
            .contains("/Cellar/")
    });
    ToolInfo {
        name: name.to_string(),
        overridden: override_for(name).is_some() && path == override_for(name),
        path,
        version,
        homebrew,
    }
}

/// バージョンの表示の 1 行目からバージョンだけを取り出す。
fn parse_version(name: &str, line: &str) -> Option<String> {
    let line = line.trim();
    if line.is_empty() {
        return None;
    }
    let words: Vec<&str> = line.split_whitespace().collect();
    let version = match name {
        // 「ffmpeg version 8.0.1 Copyright …」「Google Chrome 155.0.8059.39」
        "ffmpeg" | "ffprobe" | "chrome" => words.get(2).copied(),
        // 「deno 2.9.7 (stable, …)」「mpv v0.40.0 Copyright …」
        "deno" | "mpv" => words.get(1).copied(),
        _ => words.first().copied(),
    }?;
    Some(version.trim_start_matches('v').to_string())
}

/// 子の起動のロック（プロセスで 1 つ）。[`spawn`] を見る。
static SPAWN_LOCK: Mutex<()> = Mutex::new(());

/// 子を起動する（kura の本番のコードは、子をすべてここか [`status`] で起動する。M11 の 3 回目の確認 W1）。
///
/// macOS の std はパイプを `pipe()` で作ってから別の呼び出しで FD_CLOEXEC を付けるので、その間に別のスレッドが子を起動すると、
/// その子がパイプの端を受け継ぐ（受け継いだ子が長く生きると、パイプの相手の EOF が来ない。SVG のワーカーが兄弟の遅い子の
/// せいで時間切れになった）。起動（パイプを作るところから子が生まれるまで）を、プロセスで 1 つのロックで順にする。ロックを持つのは
/// `Command::spawn` のあいだだけ（待つのはロックの外）。`tests` の `production_code_spawns_through_the_lock` が src を監視する。
pub fn spawn(command: &mut Command) -> std::io::Result<Child> {
    let _guard = SPAWN_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    command.spawn()
}

/// `Command::status` の代わり：ロックの中で起動し（[`spawn`]）、ロックの外で終わるのを待つ。標準入出力は、指定がなければ親のものを
/// 受け継ぐ（`status` と同じ）。
pub fn status(command: &mut Command) -> std::io::Result<ExitStatus> {
    spawn(command)?.wait()
}

/// 外部コマンドを実行し、`timeout` を過ぎたら止める。標準出力・標準エラー出力を返す。
pub fn run_with_timeout(command: &mut Command, timeout: Duration) -> std::io::Result<Output> {
    let mut child = spawn(
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped()),
    )?;
    // 出力はパイプが詰まらないよう別スレッドで読む
    let stdout = child.stdout.take().map(read_in_thread);
    let stderr = child.stderr.take().map(read_in_thread);
    let status = wait_with_timeout(&mut child, timeout)?;
    let join = |h: Option<std::thread::JoinHandle<Vec<u8>>>| {
        h.map(|h| h.join().unwrap_or_default()).unwrap_or_default()
    };
    Ok(Output {
        status,
        stdout: join(stdout),
        stderr: join(stderr),
    })
}

fn read_in_thread(
    mut pipe: impl std::io::Read + Send + 'static,
) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = pipe.read_to_end(&mut buf);
        buf
    })
}

fn wait_with_timeout(child: &mut Child, timeout: Duration) -> std::io::Result<ExitStatus> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                format!("{} 秒で終わらなかったので止めました", timeout.as_secs()),
            ));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// `run_streaming` の終わり方。
#[derive(Debug)]
pub enum StreamEnd {
    /// プロセスが自分で終わった。
    Exited(ExitStatus),
    /// `stop` で止めた。
    Stopped,
    /// `stall` のあいだ何も出力しなかったので止めた。
    Stalled,
    /// プロセスが終わったあとも、グループの外の子孫がパイプを開いたまま残ったので見捨てて戻った。
    Lingering,
}

use crate::tools_grace::{BinaryGrace, STREAM_LINGER_GRACE, STREAM_TERM_GRACE, StreamGrace};

/// `run_streaming` の行の受け渡しの列の容量（読み取り側が先に進みすぎるのを抑える）。
const STREAM_QUEUE: usize = 256;
/// `terminate_group` で親の終了を確認する間隔。
const GROUP_POLL_TICK: Duration = Duration::from_millis(50);
/// 親プロセス終了後にパイプから読み切る最大バイト数の目安（OS パイプバッファ＋`STREAM_QUEUE` の残量を
/// 十分に上回る値）。これを超えてもパイプが EOF に達しない場合は異常な残存出力として打ち切る。
const POST_EXIT_MAX_BYTES: usize = 16 * 1024 * 1024;
/// 親プロセス終了後にパイプから読み切る最大行数の目安（短い行の高速スパムで `on_line` が数百万回
/// 回り続けるのを防ぐ）。これを超えてもパイプが EOF に達しない場合は異常な残存出力として打ち切る。
const POST_EXIT_MAX_LINES: usize = 16_384;

/// `run_streaming` の子プロセス・チャネル・プロセスグループの Drop ガード。
///
/// - 停止・エラー・`on_line` panic 経路では、親を回収（reap）する前にグループへのシグナル送信を完結させ、
///   親を回収した後は二度と `-pid` にシグナルを送らない（PGID 再利用レース防止）。
/// - 親が先に自然終了して回収されたあと、猶予を過ぎてもパイプを保持し続ける子孫が残った異常時
///   （[`finish_after_exit`]）のみ、`run_binary` と同じくグループへ最大 1 回だけ SIGKILL を送る。
struct StreamReaper<'a> {
    pid: u32,
    child: Option<Child>,
    rx: Option<mpsc::Receiver<(String, bool)>>,
    rx_open: bool,
    group_killed: bool,
    disarmed: bool,
    rekill: Duration,
    open: &'a OpenCount,
    wake: &'a Wake,
    signal: &'a dyn Fn(u32, &str) -> bool,
}

impl<'a> StreamReaper<'a> {
    fn new(
        child: Child,
        rx: mpsc::Receiver<(String, bool)>,
        rekill: Duration,
        open: &'a OpenCount,
        wake: &'a Wake,
        signal: &'a dyn Fn(u32, &str) -> bool,
    ) -> Self {
        let pid = child.id();
        Self {
            pid,
            child: Some(child),
            rx: Some(rx),
            rx_open: true,
            group_killed: false,
            disarmed: false,
            rekill,
            open,
            wake,
            signal,
        }
    }

    fn pid(&self) -> u32 {
        self.pid
    }

    fn try_wait(&mut self) -> std::io::Result<Option<ExitStatus>> {
        let Some(child) = self.child.as_mut() else {
            return Ok(None);
        };
        let status = child.try_wait()?;
        if status.is_some() {
            self.child = None;
        }
        Ok(status)
    }

    fn try_reap(&mut self) -> bool {
        if self.child.is_none() {
            return true;
        }
        matches!(self.try_wait(), Ok(Some(_)))
    }

    /// グループへ SIGKILL を 1 回だけ送る（`kill` を起動できなかったときは送ったことにせず false を返す）。
    fn kill_group_once(&mut self) -> bool {
        if self.group_killed {
            return true;
        }
        let sent = (self.signal)(self.pid, "-KILL");
        if sent {
            self.group_killed = true;
        }
        sent
    }

    /// 親がまだ未回収なら直接 kill して回収する。
    fn kill_and_wait_child(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }

    fn recv_timeout(&mut self, step: Duration) -> Result<(String, bool), mpsc::RecvTimeoutError> {
        if !self.rx_open {
            return Err(mpsc::RecvTimeoutError::Disconnected);
        }
        let Some(rx) = self.rx.as_ref() else {
            self.rx_open = false;
            return Err(mpsc::RecvTimeoutError::Disconnected);
        };
        let res = rx.recv_timeout(step);
        if matches!(res, Err(mpsc::RecvTimeoutError::Disconnected)) {
            self.rx_open = false;
        }
        res
    }

    /// 停止後や打ち切り後に `tx.send()` が詰まらないよう、`on_line` を呼ばずに `rx` を空読み破棄しつつ
    /// 最大 `step` 待つ。連続出力中でも 1 回の呼び出しが `step` ごとに区切られるため、外側ループの
    /// 外部コマンド起動（`/bin/kill` 等）が無スロットルで連打されない。
    fn discard_rx_for(&mut self, step: Duration) {
        if !self.rx_open {
            if !step.is_zero() {
                std::thread::sleep(step);
            }
            return;
        }
        let until = Instant::now() + step;
        loop {
            let now = Instant::now();
            if now >= until {
                break;
            }
            match self.recv_timeout(until.saturating_duration_since(now)) {
                Ok(_) => {}
                Err(mpsc::RecvTimeoutError::Timeout)
                | Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    }

    /// 親終了後に `stop()` で打ち切った際、`rx` に残っていた出力を `on_line` を呼ばずに短く空読み破棄する。
    /// 子孫ゼロの正常プロセスが `tx.send()` で詰まっていただけならここでパイプが EOF（`open == 0`）になり、
    /// 回収済み PGID への不要な SIGKILL を防げる。
    fn discard_buffered_after_exit(&mut self) {
        if !self.rx_open || self.open.load(Ordering::SeqCst) == 0 {
            return;
        }
        let until = Instant::now() + Duration::from_millis(50);
        let mut discarded_lines = 0usize;
        let mut discarded_bytes = 0usize;
        while self.open.load(Ordering::SeqCst) > 0 {
            let now = Instant::now();
            if now >= until
                || discarded_lines >= POST_EXIT_MAX_LINES
                || discarded_bytes >= POST_EXIT_MAX_BYTES
            {
                break;
            }
            let step = WATCH_TICK.min(until.saturating_duration_since(now));
            match self.recv_timeout(step) {
                Ok((line, _)) => {
                    discarded_lines += 1;
                    discarded_bytes = discarded_bytes.saturating_add(line.len() + 1);
                }
                Err(mpsc::RecvTimeoutError::Timeout)
                | Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    }

    /// パイプがすべて閉じたあと（`open == 0`）、チャネルに残っている行を `on_line` へ渡す。
    /// 途中で `stop()` が true になったら即座に打ち切り、以後は `on_line` を呼ばない。
    fn drain_rx_after_close(
        &mut self,
        on_line: &mut dyn FnMut(&str, bool),
        stop: &dyn Fn() -> bool,
        stopped: &mut bool,
    ) {
        if !self.rx_open {
            return;
        }
        loop {
            if stop() {
                *stopped = true;
                return;
            }
            let Some(rx) = self.rx.as_ref() else {
                self.rx_open = false;
                return;
            };
            match rx.try_recv() {
                Ok((line, is_err)) => on_line(&line, is_err),
                Err(mpsc::TryRecvError::Empty) => {
                    // `open == 0` の直後、読み取り側スレッドが `drop(guard)` と `drop(tx)` の間にある一瞬がありうる。
                    match rx.recv_timeout(Duration::from_millis(5)) {
                        Ok((line, is_err)) => on_line(&line, is_err),
                        Err(mpsc::RecvTimeoutError::Disconnected) => {
                            self.rx_open = false;
                            break;
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => break,
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.rx_open = false;
                    break;
                }
            }
        }
    }

    fn disarm(&mut self) {
        self.disarmed = true;
    }
}

impl Drop for StreamReaper<'_> {
    fn drop(&mut self) {
        if self.disarmed {
            return;
        }
        // 先に rx を落として tx.send() で詰まった読み取り側を即座に解除する（OS read_until 待ちの
        // 読み取り側はパイプが閉じるまで open > 0 のまま残るため、fork レース検知は維持される）。
        drop(self.rx.take());
        let Some(mut c) = self.child.take() else {
            // 親は既に回収済み。PGID 再利用レースを防ぐため一切シグナルを送らない。
            return;
        };
        // 親はまだ未回収（生存中またはゾンビ）なので PID / PGID は 100% 保護されている。
        // 1 回目の SIGKILL の瞬間に fork() 中だった孫を取りこぼさないよう、親を回収する前に
        // パイプ閉鎖を短く待ち、開いたままならもう 1 回だけ SIGKILL を送ってから親を回収する。
        let mut sent = self.group_killed || (self.signal)(self.pid, "-KILL");
        if sent {
            self.group_killed = true;
        }
        let deadline = Instant::now() + self.rekill;
        let mut seen = self.wake.current();
        while self.open.load(Ordering::SeqCst) > 0 {
            let now = Instant::now();
            if now >= deadline {
                let _ = (self.signal)(self.pid, "-KILL");
                break;
            }
            seen = self.wake.wait(
                seen,
                WATCH_TICK.min(deadline.saturating_duration_since(now)),
            );
            if !sent && self.open.load(Ordering::SeqCst) > 0 {
                sent = (self.signal)(self.pid, "-KILL");
                if sent {
                    self.group_killed = true;
                }
            }
        }
        let _ = c.kill();
        let _ = c.wait();
    }
}

/// 外部コマンドを動かし、標準出力・標準エラー出力を 1 行ずつ `on_line(行, 標準エラーか)` に渡す。
/// `stop` が true を返すか、`stall` のあいだ出力がなければ、プロセスグループごと SIGTERM で止め、
/// 5 秒たっても親や同じグループの子孫が終わらなければ SIGKILL にする（docs/architecture.md §5）。
/// 親が終わったあとも同じグループの子孫がパイプを開いたまま残っている場合は SIGKILL で片付け、
/// グループの外に逃げた子孫（`setsid` など）が SIGKILL 後もパイプを開いたまま残るときや、
/// 親終了後の出力が安全上限を超えて打ち切ったときは [`StreamEnd::Lingering`] を返す。
pub fn run_streaming(
    command: &mut Command,
    on_line: &mut dyn FnMut(&str, bool),
    stop: &dyn Fn() -> bool,
    stall: Duration,
) -> std::io::Result<StreamEnd> {
    run_streaming_with(
        command,
        on_line,
        stop,
        stall,
        StreamGrace::DEFAULT,
        &signal_group,
    )
}

#[cfg(test)]
pub(crate) fn run_streaming_with_grace(
    command: &mut Command,
    on_line: &mut dyn FnMut(&str, bool),
    stop: &dyn Fn() -> bool,
    stall: Duration,
    grace: StreamGrace,
) -> std::io::Result<StreamEnd> {
    run_streaming_with(command, on_line, stop, stall, grace, &signal_group)
}

fn run_streaming_with(
    command: &mut Command,
    on_line: &mut dyn FnMut(&str, bool),
    stop: &dyn Fn() -> bool,
    stall: Duration,
    grace: StreamGrace,
    signal: &dyn Fn(u32, &str) -> bool,
) -> std::io::Result<StreamEnd> {
    if stop() {
        return Ok(StreamEnd::Stopped);
    }

    let mut child = spawn_retrying(
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // 子プロセス（yt-dlp が呼ぶ ffmpeg など）もまとめて止められるように、新しいグループにする
            .process_group(0),
    )?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let open: OpenCount = Arc::new(AtomicUsize::new(0));
    let wake = Arc::new(Wake::default());
    let (tx, rx) = mpsc::sync_channel::<(String, bool)>(STREAM_QUEUE);
    let mut reaper = StreamReaper::new(child, rx, grace.rekill, &open, &wake, signal);

    if let Some(out) = stdout {
        spawn_line_reader(
            "kura-stream-stdout",
            out,
            false,
            tx.clone(),
            OpenGuard::new(&open, &wake),
        )?;
    }
    if let Some(err) = stderr {
        spawn_line_reader(
            "kura-stream-stderr",
            err,
            true,
            tx.clone(),
            OpenGuard::new(&open, &wake),
        )?;
    }
    drop(tx);

    let mut last_output = Instant::now();
    let mut last_poll = Instant::now();
    let end = loop {
        // 連続出力中でも stop() が飢餓にならないよう、1 行処理するたびに必ず確認する
        if stop() {
            stop_streaming_group(&mut reaper, grace);
            break StreamEnd::Stopped;
        }
        let mut got_line = false;
        if reaper.rx_open {
            match reaper.recv_timeout(WATCH_TICK) {
                Ok((line, is_err)) => {
                    on_line(&line, is_err);
                    // `run_binary` と同じく `on_line` 完了後に無出力時計を更新する
                    last_output = Instant::now();
                    got_line = true;
                }
                Err(mpsc::RecvTimeoutError::Timeout)
                | Err(mpsc::RecvTimeoutError::Disconnected) => {}
            }
        } else {
            std::thread::sleep(WATCH_TICK);
        }
        if stop() {
            stop_streaming_group(&mut reaper, grace);
            break StreamEnd::Stopped;
        }
        // 連続高速出力中でも WATCH_TICK ごとに親の終了を確認する（親終了後も孫が連続出力し続ける場合の飢餓防止）
        if !got_line || last_poll.elapsed() >= WATCH_TICK {
            last_poll = Instant::now();
            if let Some(status) = reaper.try_wait()? {
                break finish_after_exit(status, &mut reaper, on_line, stop, grace);
            }
            if last_output.elapsed() > stall {
                stop_streaming_group(&mut reaper, grace);
                break StreamEnd::Stalled;
            }
        }
    };
    reaper.disarm();
    Ok(end)
}

fn spawn_line_reader(
    name: &str,
    pipe: impl std::io::Read + Send + 'static,
    is_err: bool,
    tx: mpsc::SyncSender<(String, bool)>,
    guard: OpenGuard,
) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            read_lines_into(pipe, is_err, &tx);
            // パイプは read_lines_into で閉じ済み。先に数を減らして Wake を送ってから送信口を落とす
            // （受信側が Disconnected を見た時点で open == 0 が成り立つ）。
            drop(guard);
            drop(tx);
        })
        .map(drop)
}

fn read_lines_into(pipe: impl std::io::Read, is_err: bool, tx: &mpsc::SyncSender<(String, bool)>) {
    let mut reader = BufReader::new(pipe);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match reader.read_until(b'\n', &mut buf) {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                let line = String::from_utf8_lossy(&buf);
                // 進捗を \r で上書きするツールもあるので、最後の部分だけ渡す
                let line = line.trim_end_matches(['\n', '\r']);
                let line = line.rsplit('\r').next().unwrap_or(line);
                if tx.send((line.to_string(), is_err)).is_err() {
                    break;
                }
            }
        }
    }
}

/// 実行中のプロセスグループを止める（SIGTERM → `grace.term` 後に SIGKILL → 親回収・パイプ閉鎖確認）。
///
/// 対象は標準出力／標準エラーのパイプを継承している子孫および親プロセス（親が先に自力終了し、
/// かつパイプも閉じた場合は PGID 再利用レース防止のため追加シグナルは送らない）。
/// - パイプが開いている間（`open > 0`）は親を回収しないことで、Linux・macOS ともに PGID 再利用レースを防ぐ。
/// - 猶予満了時にまだパイプが開いているか親が生きていれば、親を回収する**前**に SIGKILL を送る
///   （1 回目の SIGKILL の瞬間の `fork()` レースに備え、親未回収のまま `REKILL_INTERVAL` 後にもう 1 回だけ
///   SIGKILL を送り、その後で親を回収する）。
/// - 停止後は `on_line` を一切呼ばず、`rx` は空読み破棄のみ行う。
fn stop_streaming_group(reaper: &mut StreamReaper<'_>, grace: StreamGrace) {
    let pid = reaper.pid();
    let mut term_sent = false;
    let term_deadline = Instant::now() + grace.term;

    // 第 1 段：SIGTERM のあと grace.term（5 秒）まで、親未回収のまま終了を待つ。
    loop {
        if reaper.open.load(Ordering::SeqCst) == 0 && reaper.try_reap() {
            return;
        }
        if !term_sent {
            term_sent = (reaper.signal)(pid, "-TERM");
        }
        let now = Instant::now();
        if now >= term_deadline {
            break;
        }
        let step = WATCH_TICK.min(term_deadline.saturating_duration_since(now));
        reaper.discard_rx_for(step);
    }

    // 猶予満了の直前に完了していれば SIGKILL は送らない
    if reaper.open.load(Ordering::SeqCst) == 0 && reaper.try_reap() {
        return;
    }

    // 第 2 段：ここに到達した時点で親は必ず未回収（PGID は 100% 保護されている）。
    let linger_deadline = Instant::now() + grace.linger;
    let mut first_kill_at: Option<Instant> = None;
    let mut rekilled = false;
    loop {
        if first_kill_at.is_none() {
            if reaper.open.load(Ordering::SeqCst) == 0 && reaper.try_reap() {
                return;
            }
            if reaper.kill_group_once() {
                first_kill_at = Some(Instant::now());
            }
        } else {
            if reaper.open.load(Ordering::SeqCst) == 0 {
                reaper.kill_and_wait_child();
                return;
            }
            // 1 回目の SIGKILL の瞬間に fork() 中だった孫が残っている場合に備え、
            // 親が未回収のうちに grace.rekill 後にもう 1 回だけ SIGKILL を送り、その後で親を回収する。
            if !rekilled && first_kill_at.is_some_and(|t| t.elapsed() >= grace.rekill) {
                let _ = (reaper.signal)(pid, "-KILL");
                rekilled = true;
                reaper.kill_and_wait_child();
            }
        }
        let now = Instant::now();
        if now >= linger_deadline {
            break;
        }
        let step = WATCH_TICK.min(linger_deadline.saturating_duration_since(now));
        reaper.discard_rx_for(step);
    }

    // 万一まだ親が未回収なら直接 kill して回収する（以後はシグナルを送らない）
    reaper.kill_and_wait_child();
    if reaper.open.load(Ordering::SeqCst) > 0 {
        tracing::warn!(
            pid,
            "停止後もパイプが開いたままのため、出力の読み取りを切り離しました"
        );
    }
}

/// 親プロセスが自力で終了したあとの後始末。
///
/// - 残りの出力を `on_line` へ読み切る。`on_line` の実行時間（SQLite 書き込み待ち等）は
///   `grace.exit` に数えないため、出力が多い正常終了プロセスを誤って `Lingering` にしない。
/// - `stop()` が true になったら以後は `on_line` を一切呼ばず、残バッファを短く空読み破棄して
///   `tx.send()` 詰まりだけの正常プロセスへ不要な SIGKILL を撃つのを防ぐ。
/// - 親終了後に `POST_EXIT_MAX_BYTES` または `POST_EXIT_MAX_LINES` を超えて出力が続く場合は、
///   未処理行を捨てたまま正常終了扱いしないよう `StreamEnd::Lingering`（停止時は `Stopped`）とする。
/// - 親終了後もパイプが開いたまま残っている場合は、`run_binary` と同じくグループへ SIGKILL を
///   最大 1 回だけ送り、`grace.linger` までパイプ閉鎖を待つ。
fn finish_after_exit(
    status: ExitStatus,
    reaper: &mut StreamReaper<'_>,
    on_line: &mut dyn FnMut(&str, bool),
    stop: &dyn Fn() -> bool,
    grace: StreamGrace,
) -> StreamEnd {
    let mut waited = Duration::ZERO;
    let mut post_exit_bytes = 0usize;
    let mut post_exit_lines = 0usize;
    let mut stopped = false;
    let mut truncated = false;

    // 第 1 段：残りの出力を読み切る（on_line の実行時間は waited に数えない）。
    loop {
        if stop() {
            stopped = true;
            break;
        }
        if reaper.open.load(Ordering::SeqCst) == 0 {
            reaper.drain_rx_after_close(on_line, stop, &mut stopped);
            return if stopped {
                StreamEnd::Stopped
            } else {
                StreamEnd::Exited(status)
            };
        }
        if post_exit_bytes >= POST_EXIT_MAX_BYTES || post_exit_lines >= POST_EXIT_MAX_LINES {
            truncated = true;
            break;
        }
        if waited >= grace.exit {
            break;
        }
        let step = WATCH_TICK.min(grace.exit.saturating_sub(waited));
        if reaper.rx_open {
            let t0 = Instant::now();
            match reaper.recv_timeout(step) {
                Ok((line, is_err)) => {
                    waited += t0.elapsed();
                    post_exit_lines += 1;
                    post_exit_bytes = post_exit_bytes.saturating_add(line.len() + 1);
                    on_line(&line, is_err);
                }
                Err(mpsc::RecvTimeoutError::Timeout)
                | Err(mpsc::RecvTimeoutError::Disconnected) => {
                    waited += t0.elapsed();
                }
            }
        } else {
            let t0 = Instant::now();
            std::thread::sleep(step);
            waited += t0.elapsed();
        }
    }

    if stopped {
        // stop() 成立時点で tx.send() 詰まりだけが残っていた正常プロセスに対して
        // 不要な SIGKILL を撃たないよう、on_line を呼ばずに残バッファを短く空読み破棄する。
        reaper.discard_buffered_after_exit();
    }

    // すでにパイプがすべて閉じていれば SIGKILL を送らず即戻る
    if reaper.open.load(Ordering::SeqCst) == 0 {
        if !stopped && !truncated {
            reaper.drain_rx_after_close(on_line, stop, &mut stopped);
        }
        return if stopped {
            StreamEnd::Stopped
        } else if truncated {
            StreamEnd::Lingering
        } else {
            StreamEnd::Exited(status)
        };
    }

    // 第 2 段：親終了後もパイプが開いたまま。`run_binary` と同じくグループへの SIGKILL は最大 1 回だけ
    // （起動失敗時のみ grace.linger のあいだ再試行）。以後は on_line を呼ばず空読み破棄のみ行う。
    let linger_deadline = Instant::now() + grace.linger;
    let mut kill_sent = false;
    loop {
        if !stopped && stop() {
            stopped = true;
        }
        if !kill_sent {
            if reaper.open.load(Ordering::SeqCst) == 0 {
                return if stopped {
                    StreamEnd::Stopped
                } else if truncated {
                    StreamEnd::Lingering
                } else {
                    StreamEnd::Exited(status)
                };
            }
            kill_sent = reaper.kill_group_once();
        }
        if kill_sent && reaper.open.load(Ordering::SeqCst) == 0 {
            return if stopped {
                StreamEnd::Stopped
            } else if truncated {
                StreamEnd::Lingering
            } else {
                StreamEnd::Exited(status)
            };
        }
        let now = Instant::now();
        if now >= linger_deadline {
            break;
        }
        let step = WATCH_TICK.min(linger_deadline.saturating_duration_since(now));
        reaper.discard_rx_for(step);
    }

    tracing::warn!(
        pid = reaper.pid(),
        "終了後もパイプが開いたままのため、出力の読み取りを切り離しました"
    );
    if stopped {
        StreamEnd::Stopped
    } else {
        StreamEnd::Lingering
    }
}

/// プロセスグループに SIGTERM を送り、5 秒待っても終わらなければ SIGKILL にする
/// （`process_group(0)` で起動したものに使う）。
///
/// 親プロセスが生存中のグループを対象とする。入口ですでに親が終了・回収済み、または SIGTERM 後に
/// 親が自力終了して回収された場合は、PGID 再利用レースを防ぐため追加のシグナルを送らず即戻る。
pub fn terminate_group(child: &mut Child) {
    terminate_group_with(child, STREAM_TERM_GRACE, STREAM_LINGER_GRACE, &signal_group);
}

fn terminate_group_with(
    child: &mut Child,
    term_grace: Duration,
    linger_grace: Duration,
    signal: &dyn Fn(u32, &str) -> bool,
) {
    if matches!(child.try_wait(), Ok(Some(_))) {
        // すでに終了・回収済み。PGID が別プロセスに再利用されている恐れがあるためシグナルは送らない。
        return;
    }

    let pid = child.id();
    let mut term_sent = false;
    let term_deadline = Instant::now() + term_grace;
    loop {
        if matches!(child.try_wait(), Ok(Some(_))) {
            return;
        }
        if !term_sent {
            term_sent = signal(pid, "-TERM");
        }
        let now = Instant::now();
        if now >= term_deadline {
            break;
        }
        std::thread::sleep(GROUP_POLL_TICK.min(term_deadline.saturating_duration_since(now)));
    }

    if matches!(child.try_wait(), Ok(Some(_))) {
        return;
    }

    // ここに到達した時点で親は未回収（PGID は 100% 保護されている）。
    // 親を回収する前にグループへ SIGKILL を送る（起動失敗時のみ linger_grace まで再試行）。
    let linger_deadline = Instant::now() + linger_grace;
    let mut kill_sent = false;
    while !kill_sent {
        if matches!(child.try_wait(), Ok(Some(_))) {
            return;
        }
        kill_sent = signal(pid, "-KILL");
        if kill_sent {
            break;
        }
        let now = Instant::now();
        if now >= linger_deadline {
            break;
        }
        std::thread::sleep(WATCH_TICK.min(linger_deadline.saturating_duration_since(now)));
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// `kill` の場所（PATH に頼らない。Linux の一部は /usr/bin にだけある）。
const KILL_PATHS: [&str; 2] = ["/bin/kill", "/usr/bin/kill"];

fn kill_exe() -> &'static Path {
    KILL_PATHS
        .iter()
        .map(Path::new)
        .find(|p| p.is_file())
        .unwrap_or(Path::new("kill"))
}

/// プロセスグループ `pid`（`process_group(0)` で起動したものの pid）にシグナル（`-TERM`・`-KILL`）を送る。
/// `unsafe` を使わないため、`kill` のコマンドを絶対パスで呼ぶ。`kill` を起動できたかを返す（グループがもうなくて
/// `kill` が失敗で終わったときも真。偽は資源が尽きたなどで起動できず、シグナルが届いていないとき）。
pub fn signal_group(pid: u32, sig: &str) -> bool {
    let group = format!("-{pid}");
    status(
        Command::new(kill_exe())
            .args([sig, "--", &group])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null()),
    )
    .is_ok()
}

// ---- バイナリのストリーム（ffmpeg のコーデックの段。標準入力に書き、標準出力をそのまま受け取る） ----

/// [`run_binary`] の予算。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Budget {
    /// 標準出力の合計の上限（バイト）。超えたら止める。
    pub max_stdout: u64,
    /// 標準出力も標準入力への書き込みも進まないまま、これだけたったら止める。
    pub stall: Duration,
    /// 全体の時間の上限。
    pub deadline: Duration,
}

/// [`run_binary`] が止めた理由。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stopped {
    /// 中止を要求された。
    Canceled,
    /// `stall` のあいだ出力も入力も進まなかった。
    Stalled,
    /// `deadline` を過ぎた。
    Deadline,
    /// 標準出力が `max_stdout` を超えた。
    OutputLimit,
    /// 標準出力の受け手が止めた（受け手のエラー）。
    Consumer,
    /// 子が終わったあとも、標準入出力のパイプを開いたままの子孫（プロセスグループの外に出たもの）が残り、グループへの
    /// SIGKILL のあと 2 秒たっても閉じなかった（パイプを持つスレッドを見捨てて戻った）。
    Lingering,
}

/// [`run_binary`] の失敗（起動できない・止めた）。プロセスが自分で終わったときは [`RunOutcome`] を返す。
#[derive(Debug, thiserror::Error)]
pub enum RunError {
    #[error("起動できません: {0}")]
    Spawn(std::io::Error),
    #[error("止めました（{0:?}）")]
    Stopped(Stopped),
    #[error("終わりを待てません: {0}")]
    Wait(std::io::Error),
}

/// 自分で終わったプロセスの結果。成功かどうかは呼び出し側が決める（終了コード・`[error]` の行・入力の書き込みの失敗）。
#[derive(Debug)]
pub struct RunOutcome {
    pub status: ExitStatus,
    /// 標準エラーの `[error]`・`[fatal]`・`[panic]` の行（ffmpeg の `-loglevel level+…`。先頭から [`KEEP_LINES`] 行まで）。
    pub error_lines: Vec<String>,
    /// 標準エラーの `[warning]` の行（同じく [`KEEP_LINES`] 行まで）。
    pub warning_lines: Vec<String>,
    /// 標準エラーの先頭の行（フラグによらず [`KEEP_LINES`] 行まで。フラグのないツールの失敗の説明に使う）。
    pub stderr_head: Vec<String>,
    pub stdout_bytes: u64,
    /// 標準入力のパイプに書けたバイト数。
    pub stdin_bytes: u64,
    /// 標準入力への書き込みの失敗（相手が先に終わったなど）。
    pub feed_error: Option<std::io::Error>,
}

/// 標準エラーから残す行の数（種類ごと）。
pub const KEEP_LINES: usize = 16;
/// 標準エラーの 1 行から残すバイト数（残りは読み捨てる）。
pub const KEEP_LINE_BYTES: usize = 512;
/// 監視が中止・時間を確認する間隔。
const WATCH_TICK: Duration = Duration::from_millis(20);
/// 標準出力を読む区切り。
const READ_CHUNK: usize = 256 * 1024;
/// 標準出力の読み取り側が受け手に渡して待たせる区切りの数（読み取り側が先に進むのは `READ_CHUNK` × これまで）。
const OUT_QUEUE: usize = 4;
/// 標準入力の書き込み側に 1 回で渡す大きさの上限。
const IN_CHUNK: usize = 256 * 1024;
/// 標準入力の書き込み側に待たせる量の上限（これを超えると `feed` の書き込みが待つ）。
const IN_QUEUE_BYTES: usize = 1 << 20;

/// 標準入力に書く関数（`run_binary` を呼んだスレッドで動く）。
pub type Feed<'a> = &'a mut dyn FnMut(&mut dyn std::io::Write) -> std::io::Result<()>;

/// 標準出力の受け手（受け手のスレッドで動く）。`Err` を返すとプロセスを止める（[`Stopped::Consumer`]）。
pub type OnChunk<'a> = &'a mut (dyn FnMut(&[u8]) -> Result<(), String> + Send);

/// 呼び出し側のスレッドで回す標準出力の受け手（[`run_binary_pull`]）。`Err` を返すとプロセスを止める（[`Stopped::Consumer`]）。
pub type OnChunkHere<'a> = &'a mut dyn FnMut(&[u8]) -> Result<(), String>;

/// 標準出力の受け手の回し方。
enum Consumer<'a> {
    /// 受け手のスレッド（`kura-tool-consumer`）で回す。
    Thread(OnChunk<'a>),
    /// 呼び出し側のスレッドで回す（標準入力は書かない）。
    Here(OnChunkHere<'a>),
}

/// 標準エラーの残した行。
#[derive(Default)]
struct StderrLog {
    errors: Vec<String>,
    warnings: Vec<String>,
    head: Vec<String>,
}

impl StderrLog {
    fn push(&mut self, line: &[u8]) {
        let text = String::from_utf8_lossy(line);
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        if self.head.len() < KEEP_LINES {
            self.head.push(text.to_string());
        }
        let target = if ["[error]", "[fatal]", "[panic]"]
            .iter()
            .any(|t| text.contains(t))
        {
            &mut self.errors
        } else if text.contains("[warning]") {
            &mut self.warnings
        } else {
            return;
        };
        if target.len() < KEEP_LINES {
            target.push(text.to_string());
        }
    }
}

/// 標準エラーを読み切る（行の数と長さを抑え、残りは読み捨てて詰まらせない。改行のない長い行でも確保は増えない）。
fn read_stderr(mut pipe: impl std::io::Read, log: &Mutex<StderrLog>) {
    let mut buf = [0u8; 8192];
    let mut line: Vec<u8> = Vec::with_capacity(KEEP_LINE_BYTES);
    let flush = |line: &mut Vec<u8>| {
        if let Ok(mut l) = log.lock() {
            l.push(line);
        }
        line.clear();
    };
    loop {
        let n = match pipe.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        for &b in &buf[..n] {
            if b == b'\n' || b == b'\r' {
                flush(&mut line);
            } else if line.len() < KEEP_LINE_BYTES {
                line.push(b);
            }
        }
    }
    flush(&mut line);
}

/// 最後に出力か入力が進んだ時刻（監視の無出力の判定。パイプを持つスレッドと共有する）。
struct Clock {
    started: Instant,
    /// `started` からのミリ秒。
    last: AtomicU64,
}

impl Clock {
    fn new() -> Self {
        Self {
            started: Instant::now(),
            last: AtomicU64::new(0),
        }
    }

    fn touch(&self) {
        let ms = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.last.store(ms, Ordering::Relaxed);
    }

    fn idle(&self) -> Duration {
        self.started
            .elapsed()
            .saturating_sub(Duration::from_millis(self.last.load(Ordering::Relaxed)))
    }
}

/// パイプを持つスレッドの数（[`OpenGuard`] で数える）。子を待ち終えたあとも 0 にならなければ、パイプを開いたままの
/// 子孫が残っている。
type OpenCount = Arc<AtomicUsize>;

/// パイプを持つスレッドの数を作るときに 1 つ増やし、`Drop` で 1 つ減らして監視を起動する（起動に失敗したスレッドの部分も
/// 戻る）。
struct OpenGuard(OpenCount, Arc<Wake>);

impl OpenGuard {
    fn new(count: &OpenCount, wake: &Arc<Wake>) -> Self {
        count.fetch_add(1, Ordering::SeqCst);
        Self(Arc::clone(count), Arc::clone(wake))
    }
}

impl Drop for OpenGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
        self.1.notify();
    }
}

/// 監視を起動する合図（子を待ち終えた・パイプを持つスレッドが抜けた・受け手が終わった）。監視は刻み（[`WATCH_TICK`]）ごとに
/// 中止・時間を確認し、合図があれば刻みを待たずに終わりを確認する（すぐ終わる子を刻みの範囲だけ待たせない）。世代の数で、
/// 監視が待つ前に来た合図も取りこぼさない。
#[derive(Default)]
struct Wake {
    generation: Mutex<u64>,
    changed: Condvar,
}

impl Wake {
    fn current(&self) -> u64 {
        *self
            .generation
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn notify(&self) {
        *self
            .generation
            .lock()
            .unwrap_or_else(PoisonError::into_inner) += 1;
        self.changed.notify_all();
    }

    /// 世代が `seen` から変わっていなければ、合図か `tick` まで待つ。今の世代を返す。
    fn wait(&self, seen: u64, tick: Duration) -> u64 {
        let g = self
            .generation
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if *g != seen {
            return *g;
        }
        match self.changed.wait_timeout(g, tick) {
            Ok((g, _)) => *g,
            Err(e) => *e.into_inner().0,
        }
    }
}

/// 標準出力を `READ_CHUNK` ずつ読んで受け手へ渡す（パイプを持つ `'static` のスレッドで動く）。受け手が遅くて渡すのを
/// 待つあいだは `open` から外し（パイプを開いたままの子孫が残っているかの判定に、受け手の遅さを数えない）、`handing` を
/// 立てる（無出力の判定にも数えない。受け手が呼び出し側の一括のプールで入れ子の処理に取られている間など。M13 段 2 の検証の
/// 修正。中止と時間切れは監視が見る）。渡し終えたら出力が進んだとみなす。
fn pump_stdout(
    mut pipe: impl std::io::Read,
    tx: &mpsc::SyncSender<Vec<u8>>,
    clock: &Clock,
    open: &AtomicUsize,
    handing: &AtomicBool,
) {
    let mut buf = vec![0u8; READ_CHUNK];
    loop {
        let n = match pipe.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        clock.touch();
        open.fetch_sub(1, Ordering::SeqCst);
        handing.store(true, Ordering::SeqCst);
        let sent = tx.send(buf[..n].to_vec());
        clock.touch();
        handing.store(false, Ordering::SeqCst);
        open.fetch_add(1, Ordering::SeqCst);
        if sent.is_err() {
            break;
        }
    }
}

/// 標準入力の書き込み側のスレッドとの受け渡し。パイプに書くのは書き込み側（`'static` のスレッド）だけなので、標準入力を
/// 持ったまま読まない子孫が残っても、`feed` を呼ぶスレッドは書き込みで止まらずに戻れる。
#[derive(Default)]
struct InQueue {
    state: Mutex<InState>,
    changed: Condvar,
    /// パイプに書けたバイト数。
    written: AtomicU64,
}

#[derive(Default)]
struct InState {
    chunks: VecDeque<Vec<u8>>,
    /// `chunks` と、書き込み側が取り出してまだパイプに書き終えていない区切りの合計のバイト数。
    queued: usize,
    /// `feed` が書き終えた（書き込み側は残りを書いたら閉じて EOF を通知する）。
    closed: bool,
    /// 見捨てる（書き込み側は残りを書かずに抜ける）。
    abandoned: bool,
    /// 書き込み側が抜けた。
    gone: bool,
    /// パイプへの書き込みの失敗（相手が先に終わったなど）。
    error: Option<std::io::Error>,
}

impl InQueue {
    fn lock(&self) -> MutexGuard<'_, InState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wait<'a>(&self, st: MutexGuard<'a, InState>) -> MutexGuard<'a, InState> {
        match self.changed.wait_timeout(st, WATCH_TICK) {
            Ok((st, _)) => st,
            Err(e) => e.into_inner().0,
        }
    }

    fn close(&self) {
        self.lock().closed = true;
        self.changed.notify_all();
    }

    fn abandon(&self) {
        self.lock().abandoned = true;
        self.changed.notify_all();
    }

    /// 取り出した区切り（`n` バイト）をパイプに書き終えた。
    fn wrote(&self, n: usize) {
        let mut st = self.lock();
        st.queued = st.queued.saturating_sub(n);
        self.changed.notify_all();
    }

    /// 次に書く区切り（閉じて空になったか、見捨てたら `None`）。書き終えたら [`InQueue::wrote`] を呼ぶ。
    fn next_chunk(&self) -> Option<Vec<u8>> {
        let mut st = self.lock();
        loop {
            if st.abandoned {
                return None;
            }
            if let Some(c) = st.chunks.pop_front() {
                return Some(c);
            }
            if st.closed {
                return None;
            }
            st = self.wait(st);
        }
    }
}

/// 標準入力の書き込み側（パイプを持つ `'static` のスレッドで動く）。抜けるときにパイプを閉じて EOF を通知する。
fn write_stdin(mut pipe: impl std::io::Write, queue: &InQueue, clock: &Clock) {
    let result = (|| -> std::io::Result<()> {
        while let Some(chunk) = queue.next_chunk() {
            let mut rest = chunk.as_slice();
            while !rest.is_empty() {
                match pipe.write(rest) {
                    Ok(0) => return Err(std::io::ErrorKind::WriteZero.into()),
                    Ok(n) => {
                        rest = &rest[n..];
                        queue.written.fetch_add(n as u64, Ordering::Relaxed);
                        clock.touch();
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(e) => return Err(e),
                }
            }
            queue.wrote(chunk.len());
        }
        Ok(())
    })();
    drop(pipe);
    let mut st = queue.lock();
    st.gone = true;
    st.error = result.err();
    st.chunks.clear();
    st.queued = 0;
    queue.changed.notify_all();
}

/// `feed` に渡す書き込み用の API：区切りを書き込み側に渡す（待たせる量が上限なら空くまで待つ）。止めたあと・書き込み側が抜けた
/// あとは書かない（`write_all` が回り続けないように）。
struct InWriter<'a> {
    queue: &'a InQueue,
    stop: &'a AtomicU8,
}

impl InWriter<'_> {
    /// 書き込み側が失敗した・止めた・見捨てたときのエラー。
    fn refused(&self, st: &InState) -> Option<std::io::Error> {
        if let Some(e) = &st.error {
            return Some(std::io::Error::new(e.kind(), e.to_string()));
        }
        (self.stop.load(Ordering::SeqCst) != 0 || st.abandoned || st.gone)
            .then(|| std::io::Error::other("止めました"))
    }
}

impl std::io::Write for InWriter<'_> {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        if b.is_empty() {
            return Ok(0);
        }
        let mut st = self.queue.lock();
        loop {
            if let Some(e) = self.refused(&st) {
                return Err(e);
            }
            if st.queued < IN_QUEUE_BYTES {
                break;
            }
            st = self.queue.wait(st);
        }
        let n = b.len().min(IN_CHUNK);
        st.chunks.push_back(b[..n].to_vec());
        st.queued += n;
        self.queue.changed.notify_all();
        Ok(n)
    }

    /// 渡した区切りをすべてパイプに書き終えるまで待つ。
    fn flush(&mut self) -> std::io::Result<()> {
        let mut st = self.queue.lock();
        loop {
            if let Some(e) = self.refused(&st) {
                return Err(e);
            }
            if st.queued == 0 {
                return Ok(());
            }
            st = self.queue.wait(st);
        }
    }
}

/// `Drop` で書き込み側に「書き終えた」を通知する（`feed` が panic しても、書き込み側が残りを書いて抜けられるように）。
struct CloseGuard<'a>(&'a InQueue);

impl Drop for CloseGuard<'_> {
    fn drop(&mut self) {
        self.0.close();
    }
}

/// 落ちても・エラーで戻っても、子をグループごと止めて回収する（ゾンビ・孤児を残さない）。グループへの SIGKILL は、
/// 監視がもう送っていれば送らない（1 回だけ）。子はロックの中に置く（受け手を呼び出し側のスレッドで回す形では、監視が
/// `try_wait` で子の終わりを知る）。
struct Reaper<'a> {
    child: Mutex<Option<Child>>,
    group_killed: &'a AtomicBool,
}

impl Drop for Reaper<'_> {
    fn drop(&mut self) {
        let slot = self.child.get_mut().unwrap_or_else(PoisonError::into_inner);
        if let Some(mut c) = slot.take() {
            if matches!(c.try_wait(), Ok(None)) {
                if !self.group_killed.swap(true, Ordering::SeqCst) {
                    let _ = signal_group(c.id(), "-KILL");
                }
                let _ = c.kill();
            }
            let _ = c.wait();
        }
    }
}

/// 抜けた（子を待ち終えた・受け手が終わった）ことを、`Drop` で監視に通知する（フラグを立てて起こす）。
struct DoneGuard<'a>(&'a AtomicBool, &'a Wake);

impl Drop for DoneGuard<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
        self.1.notify();
    }
}

/// 止めた理由の番号（0 は止めていない）。
fn stop_code(s: Stopped) -> u8 {
    match s {
        Stopped::Canceled => 1,
        Stopped::Stalled => 2,
        Stopped::Deadline => 3,
        Stopped::OutputLimit => 4,
        Stopped::Consumer => 5,
        Stopped::Lingering => 6,
    }
}

fn stop_from_code(c: u8) -> Option<Stopped> {
    Some(match c {
        1 => Stopped::Canceled,
        2 => Stopped::Stalled,
        3 => Stopped::Deadline,
        4 => Stopped::OutputLimit,
        5 => Stopped::Consumer,
        6 => Stopped::Lingering,
        _ => return None,
    })
}

/// 起動する（[`spawn`]。起動のロックの中で）。書いたばかりの実行ファイルを、別のスレッドの fork が書き込みのまま持っている
/// （ETXTBSY）ときは少し待ってやり直す（ダミーのツールを書いてすぐ動かすテストで起きる。待つのはロックの外）。
pub fn spawn_retrying(cmd: &mut Command) -> std::io::Result<Child> {
    let mut tries = 0;
    loop {
        match spawn(cmd) {
            Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy && tries < 20 => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(25));
            }
            other => return other,
        }
    }
}

/// パイプを持つ `'static` のスレッドを起動する（`guard` はスレッドが終わるときに数を戻す。起動に失敗しても戻る）。
fn spawn_pipe_thread(
    name: &str,
    guard: OpenGuard,
    f: impl FnOnce(&AtomicUsize) + Send + 'static,
) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            let guard = guard;
            f(&guard.0);
        })
        .map(drop)
}

/// 外部のツールをバイナリのストリームで動かす（ffmpeg のコーデックの段。docs/editing.md §13 の安全）。
///
/// - 起動：環境変数を消し（`PATH=/usr/bin:/bin`・`LC_ALL=C` だけ）、`cwd` で、新しいプロセスグループにする。
///   `feed` がなければ標準入力は閉じる。
/// - パイプに触るのは `'static` のスレッドだけ（標準出力の読み取り側・標準エラーの読み取り側・標準入力の書き込み側）。`feed` は
///   このスレッドで書き、区切りを書き込み側に渡す（1 MB まで待たせる）。標準出力は読み取り側が `READ_CHUNK` ずつ受け手の
///   スレッドに渡し、受け手が `on_chunk` を呼ぶ。標準エラーは行の数と長さを抑えて残す（[`RunOutcome`]）。
/// - 監視のスレッドが 20 ms ごとに中止（`canceled`）・無出力（`stall`）・時間切れ（`deadline`）を見て（子が終わった
///   あとも見る）、理由を 1 回だけ記録してグループに SIGTERM、2 秒で SIGKILL。標準出力の上限・受け手のエラーでも同じく
///   止める。グループへの SIGKILL は 1 回だけ送る（`kill` を起動できなかったときだけ、次の刻みで送り直す）。子を待ち
///   終えた・パイプを持つスレッドが抜けた・受け手が終わったときは監視を起動し、刻みを待たずに終わる（すぐ終わる子を
///   20 ms 待たせない）。標準出力の読み取り側が受け手に渡すのを待っている間と、受け手が区切りを処理している間は無出力に
///   数えない（受け手の遅さはツールの無出力ではない。処理し終えたら出力が進んだとみなす）。
/// - 子を待ち終えたのにパイプが閉じない（パイプを持つ子孫が残っている）とき：止めたあとなら、すぐグループに SIGKILL
///   して、パイプを持つスレッドを見捨てて戻る（記録した理由のエラー）。止めていなければ、2 秒でグループに SIGKILL、
///   さらに 2 秒で見捨てて [`Stopped::Lingering`] で戻る。グループの外に出た子孫（`setsid` など）は SIGKILL が届かない
///   ので、見捨てたスレッドはその子孫がパイプを閉じるまで残る。
/// - エラーで戻っても panic でも、子は `Drop` で止めて回収する。
pub fn run_binary(
    exe: &Path,
    args: &[OsString],
    cwd: &Path,
    budget: &Budget,
    canceled: &(dyn Fn() -> bool + Sync),
    feed: Option<Feed<'_>>,
    on_chunk: OnChunk<'_>,
) -> Result<RunOutcome, RunError> {
    run_binary_with(
        exe,
        args,
        cwd,
        budget,
        canceled,
        feed,
        Consumer::Thread(on_chunk),
        BinaryGrace::DEFAULT,
        &signal_group,
    )
}

/// [`run_binary`] と同じだが、標準出力の受け手 `on_chunk` を呼び出し側のスレッドで回す（M13 段 2）。受け手がエンジンを呼ぶ
/// とき（ストリーミングデコードの窓・解析の `par_blocks`）に、エンジンを呼び出し側の一括のプールの中で使うため（受け手のスレッドから
/// 呼ぶと、プールの外でエンジンを使うことになる。.claude/rules/engine.md）。標準入力は書かない（デコードは使わない）。
/// 監視（中止・無出力・時間切れ・出力の上限・子孫の片付け）は [`run_binary`] と同じ：呼び出し側は標準出力が閉じるまで子を
/// 待たないので、監視が `try_wait` で子の終わりを知り、パイプを持つ子孫が残っていれば片付けに移る（グループの外の子孫が
/// 標準出力を持ったまま残っても、中止・時間切れ・残った子孫で戻る。M13 段 2 の検証後の修正）。
pub fn run_binary_pull(
    exe: &Path,
    args: &[OsString],
    cwd: &Path,
    budget: &Budget,
    canceled: &(dyn Fn() -> bool + Sync),
    on_chunk: OnChunkHere<'_>,
) -> Result<RunOutcome, RunError> {
    run_binary_with(
        exe,
        args,
        cwd,
        budget,
        canceled,
        None,
        Consumer::Here(on_chunk),
        BinaryGrace::DEFAULT,
        &signal_group,
    )
}

/// [`run_binary`] と同じだが、止めるとき（中止・無出力・時間切れ・出力の上限・受け手のエラー）に SIGTERM で待たず、すぐ
/// グループに SIGKILL を送る。後始末の要らない自前のワーカー（SVG を読む子。`codec_ext::svg_worker`。決定 23）に使う。
pub fn run_binary_kill(
    exe: &Path,
    args: &[OsString],
    cwd: &Path,
    budget: &Budget,
    canceled: &(dyn Fn() -> bool + Sync),
    feed: Option<Feed<'_>>,
    on_chunk: OnChunk<'_>,
) -> Result<RunOutcome, RunError> {
    run_binary_with(
        exe,
        args,
        cwd,
        budget,
        canceled,
        feed,
        Consumer::Thread(on_chunk),
        BinaryGrace::DEFAULT,
        &|pid, sig| signal_group(pid, if sig == "-TERM" { "-KILL" } else { sig }),
    )
}

/// [`run_binary`] の本体。`signal` はグループにシグナルを送る関数（[`signal_group`] と同じく、送れたかを返す。テストが
/// 送った数を数え、送れなかったことにする）。
#[allow(clippy::too_many_arguments)]
fn run_binary_with(
    exe: &Path,
    args: &[OsString],
    cwd: &Path,
    budget: &Budget,
    canceled: &(dyn Fn() -> bool + Sync),
    feed: Option<Feed<'_>>,
    consumer: Consumer<'_>,
    grace: BinaryGrace,
    signal: &(dyn Fn(u32, &str) -> bool + Sync),
) -> Result<RunOutcome, RunError> {
    let mut cmd = Command::new(exe);
    cmd.args(args)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", "C")
        .current_dir(cwd)
        .stdin(if feed.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);

    let stop = AtomicU8::new(0);
    let done = AtomicBool::new(false);
    let consumer_done = AtomicBool::new(false);
    let abandoned = AtomicBool::new(false);
    let group_killed = AtomicBool::new(false);
    let open: OpenCount = Arc::new(AtomicUsize::new(0));
    let wake = Arc::new(Wake::default());
    let log = Arc::new(Mutex::new(StderrLog::default()));
    let queue = Arc::new(InQueue::default());
    let out_total = AtomicU64::new(0);
    // 標準出力の読み取り側が受け手に渡すのを待っている・受け手が区切りを処理している（どちらも無出力に数えない）
    let handing = Arc::new(AtomicBool::new(false));
    let busy = AtomicBool::new(false);
    // 子が終わった（受け手を呼び出し側のスレッドで回す形で、監視が `try_wait` で知る）
    let child_exited = AtomicBool::new(false);
    let watch_child = matches!(consumer, Consumer::Here(_));

    let mut child = spawn_retrying(&mut cmd).map_err(RunError::Spawn)?;
    let clock = Arc::new(Clock::new());
    let pid = child.id();
    let stdin = child.stdin.take();
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let mut reaper = Reaper {
        child: Mutex::new(Some(child)),
        group_killed: &group_killed,
    };

    // パイプを持つスレッド（起動に失敗したら、子は `Reaper` が止める）
    let (out_tx, out_rx) = mpsc::sync_channel::<Vec<u8>>(OUT_QUEUE);
    match stdout {
        Some(pipe) => {
            let (clock, handing) = (Arc::clone(&clock), Arc::clone(&handing));
            spawn_pipe_thread(
                "kura-tool-stdout",
                OpenGuard::new(&open, &wake),
                move |open| {
                    pump_stdout(pipe, &out_tx, &clock, open, &handing);
                },
            )
            .map_err(RunError::Spawn)?;
        }
        None => drop(out_tx),
    }
    if let Some(pipe) = stderr {
        let log = Arc::clone(&log);
        spawn_pipe_thread(
            "kura-tool-stderr",
            OpenGuard::new(&open, &wake),
            move |_| {
                read_stderr(pipe, &log);
            },
        )
        .map_err(RunError::Spawn)?;
    }
    let writer = match stdin {
        Some(pipe) => {
            let (queue, clock) = (Arc::clone(&queue), Arc::clone(&clock));
            spawn_pipe_thread("kura-tool-stdin", OpenGuard::new(&open, &wake), move |_| {
                write_stdin(pipe, &queue, &clock);
            })
            .map_err(RunError::Spawn)?;
            true
        }
        None => false,
    };

    let kill_for = |why: Stopped| {
        if stop
            .compare_exchange(0, stop_code(why), Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            // TERM で止まらなければ（届かなくても）、監視が KILL_GRACE のあとに KILL する
            let _ = signal(pid, "-TERM");
        }
    };
    // グループへの KILL は 1 回だけ（回収したあとに pgid が使い回されても、ほかのプロセスに送らないように）。`kill` を
    // 起動できなかったときは送ったことにせず、偽を返す（監視が次の刻みで送り直す。回収するまでは子の pid がゾンビとして
    // 残るので、pgid は使い回されない）。監視のほかに呼ぶのは監視を起動できなかったときだけなので、同時には呼ばれない
    let kill_group = || {
        if group_killed.load(Ordering::SeqCst) {
            return true;
        }
        let sent = signal(pid, "-KILL");
        if sent {
            group_killed.store(true, Ordering::SeqCst);
        }
        sent
    };
    let mut feed_error = None;
    let mut status: Option<std::io::Result<ExitStatus>> = None;
    let mut thread_error = None;

    std::thread::scope(|s| {
        // 抜けるときに必ず「終わった」にする（`feed` が panic しても、監視が子孫の片付けに移って終われるように）
        let _done = DoneGuard(&done, &wake);
        // 受け手のループ（受け手のスレッドか、呼び出し側のスレッドで回す）。抜けるとハンドラーを捨てるので、詰まった標準出力の
        // スレッドも抜けられる
        let consume = {
            let (out_total, kill_for, abandoned) = (&out_total, &kill_for, &abandoned);
            let (consumer_done, wake, clock, busy) = (&consumer_done, &*wake, &*clock, &busy);
            move |out_rx: mpsc::Receiver<Vec<u8>>,
                  on_chunk: &mut dyn FnMut(&[u8]) -> Result<(), String>| {
                let _done = DoneGuard(consumer_done, wake);
                while !abandoned.load(Ordering::SeqCst) {
                    let chunk = match out_rx.recv_timeout(WATCH_TICK) {
                        Ok(c) => c,
                        Err(mpsc::RecvTimeoutError::Timeout) => continue,
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    };
                    let n = chunk.len() as u64;
                    if out_total.fetch_add(n, Ordering::Relaxed) + n > budget.max_stdout {
                        kill_for(Stopped::OutputLimit);
                        break;
                    }
                    // 受け手が処理している間は無出力に数えず、処理し終えたら進んだとみなす（受け手の遅さをツールの無出力に
                    // 数えない。M13 段 2 の検証後の修正）
                    busy.store(true, Ordering::SeqCst);
                    let handled = on_chunk(&chunk);
                    clock.touch();
                    busy.store(false, Ordering::SeqCst);
                    if handled.is_err() {
                        kill_for(Stopped::Consumer);
                        break;
                    }
                }
            }
        };
        let watcher = {
            let (stop, done, consumer_done, abandoned) = (&stop, &done, &consumer_done, &abandoned);
            let (open, clock, queue, wake) = (&*open, &*clock, &*queue, &*wake);
            let (kill_for, kill_group) = (&kill_for, &kill_group);
            let (handing, busy, child_exited, reaper) = (&*handing, &busy, &child_exited, &reaper);
            move || {
                let mut stop_seen: Option<Instant> = None;
                let mut done_seen: Option<Instant> = None;
                let mut killed_at: Option<Instant> = None;
                let mut seen = 0;
                loop {
                    let finished = done.load(Ordering::SeqCst)
                        && open.load(Ordering::SeqCst) == 0
                        && consumer_done.load(Ordering::SeqCst);
                    if finished || abandoned.load(Ordering::SeqCst) {
                        break;
                    }
                    // 刻みごとに中止・時間を確認する。終わりの合図があれば刻みを待たずに再確認する
                    seen = wake.wait(seen, WATCH_TICK);
                    // 受け手を呼び出し側のスレッドで回す形では、呼び出し側は標準出力が閉じるまで子を待たない：子の終わりをここで
                    // 知る（グループの外の子孫が標準出力を持ったまま残っても、子孫の片付けに移れるように。回収した状態は
                    // 呼び出し側の `wait` が受け取る）。呼び出し側が `wait` でロックを持っていれば待たずにスキップする
                    if watch_child
                        && !child_exited.load(Ordering::SeqCst)
                        && let Ok(mut slot) = reaper.child.try_lock()
                        && let Some(c) = slot.as_mut()
                        && matches!(c.try_wait(), Ok(Some(_)))
                    {
                        child_exited.store(true, Ordering::SeqCst);
                    }
                    if stop.load(Ordering::SeqCst) == 0 {
                        if canceled() {
                            kill_for(Stopped::Canceled);
                        } else if !handing.load(Ordering::SeqCst)
                            && !busy.load(Ordering::SeqCst)
                            && clock.idle() > budget.stall
                        {
                            kill_for(Stopped::Stalled);
                        } else if clock.started.elapsed() > budget.deadline {
                            kill_for(Stopped::Deadline);
                        }
                    }
                    let now = Instant::now();
                    let stopped = stop.load(Ordering::SeqCst) != 0;
                    if stopped {
                        stop_seen.get_or_insert(now);
                    }
                    if done.load(Ordering::SeqCst) || child_exited.load(Ordering::SeqCst) {
                        done_seen.get_or_insert(now);
                    }
                    let over = |t: Option<Instant>| {
                        t.is_some_and(|t| now.saturating_duration_since(t) > grace.kill)
                    };
                    // 子を待ち終えたのに、パイプを開いたままの子孫が残っている
                    let lingering = done_seen.is_some() && open.load(Ordering::SeqCst) > 0;
                    // 止めたあとなら、すぐ。止めていなければ、SIGKILL のあと KILL_GRACE たっても閉じないとき。
                    let give_up = lingering && (stopped || over(killed_at));
                    let kill_due = over(stop_seen) || (lingering && over(done_seen)) || give_up;
                    if killed_at.is_none() && kill_due && kill_group() {
                        killed_at = Some(now);
                    }
                    if give_up {
                        // パイプを持つスレッドを見捨てて戻る（理由がまだなければ「残った」）
                        let _ = stop.compare_exchange(
                            0,
                            stop_code(Stopped::Lingering),
                            Ordering::SeqCst,
                            Ordering::SeqCst,
                        );
                        abandoned.store(true, Ordering::SeqCst);
                        queue.abandon();
                        break;
                    }
                }
            }
        };
        let (here, started) = match consumer {
            Consumer::Thread(on_chunk) => (
                None,
                std::thread::Builder::new()
                    .name("kura-tool-consumer".into())
                    .spawn_scoped(s, move || consume(out_rx, on_chunk))
                    .and_then(|_| {
                        std::thread::Builder::new()
                            .name("kura-tool-watch".into())
                            .spawn_scoped(s, watcher)
                    }),
            ),
            Consumer::Here(on_chunk) => (
                Some((out_rx, on_chunk)),
                std::thread::Builder::new()
                    .name("kura-tool-watch".into())
                    .spawn_scoped(s, watcher),
            ),
        };
        if let Err(e) = started {
            // 監視なしでは待てない：グループを止め、ほかのスレッドを抜けさせる（子は `Reaper` が回収する）
            thread_error = Some(e);
            abandoned.store(true, Ordering::SeqCst);
            queue.abandon();
            let _ = kill_group();
            return;
        }
        if let (true, Some(feed)) = (writer, feed) {
            // 抜けるとき（panic でも）に書き終えたことにして、書き込み側が残りを書いたら EOF を通知する
            let _close = CloseGuard(&queue);
            let mut w = InWriter {
                queue: &queue,
                stop: &stop,
            };
            if let Err(e) = feed(&mut w) {
                feed_error = Some(e);
            }
        }
        // 呼び出し側のスレッドで受ける（標準出力が閉じる・止める・見捨てるまで）
        if let Some((rx, on_chunk)) = here {
            consume(rx, on_chunk);
        }
        // 子が終わるのを待つ（監視が止めるので必ず戻る。監視が先に回収していれば、その状態が返る）
        if let Some(c) = reaper
            .child
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_mut()
        {
            status = Some(c.wait());
        }
    });
    if let Some(e) = thread_error {
        return Err(RunError::Spawn(e));
    }
    if matches!(status, Some(Ok(_))) {
        *reaper
            .child
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner) = None;
    }
    if let Some(why) = stop_from_code(stop.load(Ordering::SeqCst)) {
        return Err(RunError::Stopped(why));
    }
    let status = match status {
        Some(Ok(s)) => s,
        Some(Err(e)) => return Err(RunError::Wait(e)),
        None => {
            return Err(RunError::Wait(std::io::Error::other(
                "子プロセスがありません",
            )));
        }
    };
    let feed_error = feed_error.or_else(|| queue.lock().error.take());
    let log = std::mem::take(&mut *log.lock().unwrap_or_else(PoisonError::into_inner));
    Ok(RunOutcome {
        status,
        error_lines: log.errors,
        warning_lines: log.warnings,
        stderr_head: log.head,
        stdout_bytes: out_total.load(Ordering::Relaxed),
        stdin_bytes: queue.written.load(Ordering::Relaxed),
        feed_error,
    })
}

/// 短い問い合わせ（ffprobe・`-version` など）：標準出力を `max_stdout` バイトまで集めて返す。`timeout` を過ぎたら止める。
pub fn run_capped(
    exe: &Path,
    args: &[OsString],
    cwd: &Path,
    timeout: Duration,
    max_stdout: u64,
    canceled: &(dyn Fn() -> bool + Sync),
) -> Result<(RunOutcome, Vec<u8>), RunError> {
    let mut out = Vec::new();
    let budget = Budget {
        max_stdout,
        stall: timeout,
        deadline: timeout,
    };
    let outcome = run_binary(
        exe,
        args,
        cwd,
        &budget,
        canceled,
        None,
        &mut |chunk: &[u8]| {
            out.extend_from_slice(chunk);
            Ok(())
        },
    )?;
    Ok((outcome, out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools_grace::REKILL_INTERVAL;

    #[test]
    fn finds_tools_on_path_and_misses_unknown_ones() {
        // sh はどの環境の PATH にもある
        assert!(find("sh").is_some());
        assert!(find("kura-no-such-tool").is_none());
    }

    #[test]
    fn stops_commands_that_take_too_long() {
        let started = Instant::now();
        let result = run_with_timeout(
            Command::new("sh").args(["-c", "sleep 5"]),
            Duration::from_millis(200),
        );
        assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(3));

        let ok = run_with_timeout(
            Command::new("sh").args(["-c", "echo hi"]),
            Duration::from_secs(5),
        )
        .unwrap();
        assert!(ok.status.success());
        assert_eq!(ok.stdout, b"hi\n");
    }

    #[test]
    fn streams_lines_from_both_pipes() {
        let mut lines = Vec::new();
        let end = run_streaming(
            Command::new("sh").args(["-c", "echo one; echo two 1>&2; printf 'a\\rb\\n'; exit 3"]),
            &mut |line, is_err| lines.push((line.to_string(), is_err)),
            &|| false,
            Duration::from_secs(10),
        )
        .unwrap();
        assert!(matches!(end, StreamEnd::Exited(s) if s.code() == Some(3)));
        lines.sort();
        assert_eq!(
            lines,
            vec![
                ("b".to_string(), false),
                ("one".to_string(), false),
                ("two".to_string(), true),
            ]
        );
    }

    #[test]
    fn stops_the_whole_process_group() {
        let started = Instant::now();
        let flag = std::sync::atomic::AtomicBool::new(false);
        let end = run_streaming(
            // 子プロセス（sleep）ごと止まらないと、パイプが閉じずに読み終わらない
            Command::new("sh").args(["-c", "echo ready; sleep 30 & sleep 30"]),
            &mut |_, _| flag.store(true, std::sync::atomic::Ordering::SeqCst),
            &|| flag.load(std::sync::atomic::Ordering::SeqCst),
            Duration::from_secs(60),
        )
        .unwrap();
        assert!(matches!(end, StreamEnd::Stopped));
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn stops_silent_processes() {
        let end = run_streaming(
            Command::new("sh").args(["-c", "sleep 30"]),
            &mut |_, _| {},
            &|| false,
            Duration::from_millis(300),
        )
        .unwrap();
        assert!(matches!(end, StreamEnd::Stalled));
    }

    /// 親が SIGTERM で先に終了し、同じグループの孫が SIGTERM を無視してパイプを保持し続けても、
    /// パイプが開いている間は親を回収せず PGID を保ったまま猶予後に SIGKILL を送り、
    /// 孫の終了とパイプ閉鎖を待ってから戻る。
    #[test]
    fn streaming_kills_a_grandchild_that_ignores_term_after_parent_exits() {
        let d = tempfile::tempdir().unwrap();
        let mark = sleep_mark(51);
        let s = script(
            d.path(),
            "stubborn-grandchild",
            &format!("(trap '' TERM; printf 'ready\\n'; {mark}) &\nsleep 30"),
        );
        let flag = AtomicBool::new(false);
        let sig = Signals::default();
        let grace = StreamGrace {
            term: Duration::from_millis(400),
            exit: Duration::from_millis(400),
            linger: Duration::from_secs(2),
            rekill: REKILL_INTERVAL,
        };
        let started = Instant::now();
        let end = run_streaming_with(
            Command::new(SH).arg(&s),
            &mut |line, _| {
                if line == "ready" {
                    flag.store(true, Ordering::SeqCst);
                }
            },
            &|| flag.load(Ordering::SeqCst),
            ROOMY,
            grace,
            &|pid, s| sig.send(pid, s),
        )
        .unwrap();
        assert!(matches!(end, StreamEnd::Stopped), "{end:?}");
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "{:?}",
            started.elapsed()
        );
        let (terms, kills) = sig.counts();
        assert_eq!(terms, 1);
        assert!(kills >= 1, "SIGKILL が送られていません: {kills}");
        assert!(gone(&mark));
    }

    /// 親・孫とも標準出力・標準エラーを /dev/null へ閉じたまま SIGTERM を無視しても、
    /// 親を未回収のまま猶予後にグループごと SIGKILL して止める。
    #[test]
    fn streaming_kills_a_stubborn_process_that_closed_pipes() {
        let d = tempfile::tempdir().unwrap();
        let mark = sleep_mark(52);
        let ready = d.path().join("ready");
        let s = script(
            d.path(),
            "quiet-stubborn",
            &format!(
                "trap '' TERM\n\
                 echo ready\n\
                 exec >/dev/null 2>&1\n\
                 (trap '' TERM; : > '{}'; {mark}) &\n\
                 sleep 30",
                ready.display(),
            ),
        );
        let flag = AtomicBool::new(false);
        let sig = Signals::default();
        let grace = StreamGrace {
            term: Duration::from_millis(400),
            exit: Duration::from_millis(400),
            linger: Duration::from_secs(2),
            rekill: REKILL_INTERVAL,
        };
        let started = Instant::now();
        let end = run_streaming_with(
            Command::new(SH).arg(&s),
            &mut |line, _| {
                if line == "ready" {
                    let wait = Instant::now();
                    while !ready.is_file() && wait.elapsed() < Duration::from_secs(10) {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    flag.store(true, Ordering::SeqCst);
                }
            },
            &|| flag.load(Ordering::SeqCst),
            ROOMY,
            grace,
            &|pid, s| sig.send(pid, s),
        )
        .unwrap();
        assert!(matches!(end, StreamEnd::Stopped), "{end:?}");
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "{:?}",
            started.elapsed()
        );
        let (terms, kills) = sig.counts();
        assert_eq!(terms, 1);
        assert!(kills >= 1, "SIGKILL が送られていません: {kills}");
        assert!(gone(&mark));
    }

    /// 200ms 未満の短い間隔で連続して出力が続いても、`stop()` が飢餓にならず即座に止まる。
    #[test]
    fn streaming_stop_is_not_starved_by_continuous_output() {
        let d = tempfile::tempdir().unwrap();
        let s = script(
            d.path(),
            "noisy",
            "while true; do echo tick; sleep 0.01; done",
        );
        let flag = AtomicBool::new(false);
        let mut count = 0usize;
        let started = Instant::now();
        let end = run_streaming(
            Command::new(SH).arg(&s),
            &mut |_, _| {
                count += 1;
                if count >= 5 {
                    flag.store(true, Ordering::SeqCst);
                }
            },
            &|| flag.load(Ordering::SeqCst),
            ROOMY,
        )
        .unwrap();
        assert!(matches!(end, StreamEnd::Stopped), "{end:?}");
        assert_eq!(count, 5);
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
    }

    /// `stop()` 成立後に、SIGTERM を無視して出力し続けるプロセスがあっても、
    /// `on_line` は二度と呼ばれず、`rx` の空読み破棄のみで猶予後に停止する。
    #[test]
    fn streaming_does_not_call_on_line_after_stop() {
        let d = tempfile::tempdir().unwrap();
        let s = script(
            d.path(),
            "noisy-stubborn",
            "trap '' TERM\ni=0\nwhile true; do echo \"n-$i\"; i=$((i+1)); sleep 0.01; done",
        );
        let flag = AtomicBool::new(false);
        let mut count = 0usize;
        let grace = StreamGrace {
            term: Duration::from_millis(300),
            exit: Duration::from_millis(300),
            linger: Duration::from_secs(2),
            rekill: REKILL_INTERVAL,
        };
        let end = run_streaming_with(
            Command::new(SH).arg(&s),
            &mut |_, _| {
                assert!(
                    !flag.load(Ordering::SeqCst),
                    "stop() 成立後に on_line が呼ばれました"
                );
                count += 1;
                if count == 3 {
                    flag.store(true, Ordering::SeqCst);
                }
            },
            &|| flag.load(Ordering::SeqCst),
            ROOMY,
            grace,
            &signal_group,
        )
        .unwrap();
        assert!(matches!(end, StreamEnd::Stopped), "{end:?}");
        assert_eq!(count, 3);
    }

    /// 親が `STREAM_QUEUE`（256 行）を超える出力を出してすぐ正常終了し、`on_line` が重く
    /// `grace.exit` より長くかかっても、ダミーの `Lingering` にせず全行を渡して `Exited(0)` で戻る。
    #[test]
    fn streaming_slow_consumer_after_exit_is_not_lingering() {
        let d = tempfile::tempdir().unwrap();
        let total = 320usize;
        let exited = d.path().join("exited");
        let s = script(
            d.path(),
            "burst-320",
            &format!(
                "i=0; while [ $i -lt {total} ]; do echo \"line-$i\"; i=$((i+1)); done; : > '{}'; exit 0",
                exited.display()
            ),
        );
        let sig = Signals::default();
        let grace = StreamGrace {
            term: Duration::from_millis(300),
            exit: Duration::from_millis(300),
            linger: Duration::from_secs(2),
            rekill: REKILL_INTERVAL,
        };
        let mut lines = Vec::new();
        let mut blocked_after_exit = false;
        let started = Instant::now();
        let per_cb_nap = grace.exit / 3 + Duration::from_millis(30);
        let end = run_streaming_with(
            Command::new(SH).arg(&s),
            &mut |line, _| {
                if lines.is_empty() {
                    // 親が出力を出し切って終了する（STREAM_QUEUE 詰まり）のを観測してから複数コールバックに跨って眠る
                    let wait = Instant::now();
                    while !exited.is_file() && wait.elapsed() < Duration::from_secs(5) {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    blocked_after_exit = exited.is_file();
                }
                // 親終了後の複数コールバック（5 回 × ~130ms > grace.exit）で遅延し、
                // finish_after_exit の waited 計測がコールバック実行時間を誤算入しないことを検証する
                if lines.len() < 5 {
                    std::thread::sleep(per_cb_nap);
                }
                lines.push(line.to_string());
            },
            &|| false,
            ROOMY,
            grace,
            &|pid, s| sig.send(pid, s),
        )
        .unwrap();
        assert!(
            matches!(end, StreamEnd::Exited(ref s) if s.success()),
            "{end:?}"
        );
        assert!(blocked_after_exit, "親終了前に待機が終わりました");
        assert_eq!(lines.len(), total);
        assert_eq!(lines.first().map(String::as_str), Some("line-0"));
        assert_eq!(lines.last().map(String::as_str), Some("line-319"));
        assert!(
            started.elapsed() >= grace.exit + Duration::from_millis(200),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(sig.counts(), (0, 0));
    }

    /// 親が終了したあとも孫が `WATCH_TICK`（20ms）未満の間隔で連続出力し続けても、
    /// メインループの `try_wait()` が飢餓にならず親終了を検知し、孫を止めて戻る。
    #[test]
    fn streaming_detects_parent_exit_during_continuous_grandchild_output() {
        let d = tempfile::tempdir().unwrap();
        let s = script(
            d.path(),
            "chatty-orphan",
            "(while true; do echo spam; sleep 0.005; done) &\necho parent-done\nexit 0",
        );
        let sig = Signals::default();
        let grace = StreamGrace {
            term: Duration::from_millis(300),
            exit: Duration::from_millis(300),
            linger: Duration::from_secs(2),
            rekill: REKILL_INTERVAL,
        };
        let mut saw_parent_done = false;
        let started = Instant::now();
        let end = run_streaming_with(
            Command::new(SH).arg(&s),
            &mut |line, _| {
                if line == "parent-done" {
                    saw_parent_done = true;
                }
            },
            &|| false,
            ROOMY,
            grace,
            &|pid, s| sig.send(pid, s),
        )
        .unwrap();
        assert!(
            matches!(end, StreamEnd::Exited(ref s) if s.success()),
            "{end:?}"
        );
        assert!(saw_parent_done);
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
        let (terms, kills) = sig.counts();
        assert_eq!(terms, 0);
        assert_eq!(kills, 1);
    }

    /// 親が `STREAM_QUEUE`（256 行）を超える出力を出してすでに正常終了した直後に `stop()` が立っても、
    /// `tx.send()` で詰まっていた残バッファを空読み破棄してパイプ閉鎖を確認するため、回収済み PGID へ
    /// 不要な SIGKILL を誤射せず、かつ `stop()` 後に `on_line` を呼ばずに `Stopped` で戻る。
    #[test]
    fn streaming_stop_after_normal_exit_drains_without_sigkill() {
        let d = tempfile::tempdir().unwrap();
        let s = script(
            d.path(),
            "burst-stop",
            "i=0; while [ $i -lt 320 ]; do echo \"line-$i\"; i=$((i+1)); done; exit 0",
        );
        let flag = AtomicBool::new(false);
        let sig = Signals::default();
        let grace = StreamGrace {
            term: Duration::from_millis(300),
            exit: Duration::from_millis(300),
            linger: Duration::from_secs(2),
            rekill: REKILL_INTERVAL,
        };
        let mut count = 0usize;
        let end = run_streaming_with(
            Command::new(SH).arg(&s),
            &mut |_, _| {
                assert!(
                    !flag.load(Ordering::SeqCst),
                    "stop() 成立後に on_line が呼ばれました"
                );
                // 親が先に exit 0 → メインループの try_wait() で回収され、finish_after_exit へ
                // 入った状態で stop() を立てる（257 行目の tx.send() 詰まりで open == 1 の状態）
                std::thread::sleep(Duration::from_millis(15));
                count += 1;
                if count == 5 {
                    flag.store(true, Ordering::SeqCst);
                }
            },
            &|| flag.load(Ordering::SeqCst),
            ROOMY,
            grace,
            &|pid, s| sig.send(pid, s),
        )
        .unwrap();
        assert!(matches!(end, StreamEnd::Stopped), "{end:?}");
        assert_eq!(count, 5);
        assert_eq!(sig.counts(), (0, 0));
    }

    /// 親終了後に孫が短い行を無制限に高速スパムしても、`POST_EXIT_MAX_LINES` で即打ち切り、
    /// グループへ SIGKILL を送ったうえで（行欠落を隠して `Exited` にせず）`Lingering` を返す。
    #[test]
    fn streaming_caps_post_exit_line_spam_as_lingering() {
        let d = tempfile::tempdir().unwrap();
        let s = script(
            d.path(),
            "line-spam-orphan",
            "(while true; do echo x; done) &\necho parent-done\nexit 0",
        );
        let sig = Signals::default();
        let grace = StreamGrace {
            term: Duration::from_millis(300),
            // 長めの exit 猶予を与え、grace.exit ではなく POST_EXIT_MAX_LINES で打ち切られることを確認する
            exit: Duration::from_secs(5),
            linger: Duration::from_secs(2),
            rekill: REKILL_INTERVAL,
        };
        let mut count = 0usize;
        let started = Instant::now();
        let end = run_streaming_with(
            Command::new(SH).arg(&s),
            &mut |_, _| count += 1,
            &|| false,
            ROOMY,
            grace,
            &|pid, s| sig.send(pid, s),
        )
        .unwrap();
        assert!(matches!(end, StreamEnd::Lingering), "{end:?}");
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "POST_EXIT_MAX_LINES での打ち切りが遅すぎます: {:?}",
            started.elapsed()
        );
        assert!(count >= POST_EXIT_MAX_LINES, "行数 {count}");
        assert_eq!(sig.counts(), (0, 1));
    }

    /// 親が通常終了したあとも同じグループの孫がパイプを保持しているとき、猶予後に SIGKILL で片付けて
    /// 終了を返す（孫は残らない）。
    #[test]
    fn streaming_kills_a_grandchild_holding_pipe_after_normal_exit() {
        let d = tempfile::tempdir().unwrap();
        let mark = sleep_mark(53);
        let ready = d.path().join("ready");
        let s = script(
            d.path(),
            "orphan-after-exit",
            &format!(
                "(: > '{}'; {mark}) &\n\
                 while [ ! -f '{}' ]; do sleep 0.01; done\n\
                 echo done\n\
                 exit 0",
                ready.display(),
                ready.display()
            ),
        );
        let sig = Signals::default();
        let grace = StreamGrace {
            term: Duration::from_millis(400),
            exit: Duration::from_millis(400),
            linger: Duration::from_secs(2),
            rekill: REKILL_INTERVAL,
        };
        let mut lines = Vec::new();
        let started = Instant::now();
        let end = run_streaming_with(
            Command::new(SH).arg(&s),
            &mut |line, _| lines.push(line.to_string()),
            &|| false,
            ROOMY,
            grace,
            &|pid, s| sig.send(pid, s),
        )
        .unwrap();
        assert!(
            matches!(end, StreamEnd::Exited(ref s) if s.success()),
            "{end:?}"
        );
        assert!(lines.iter().any(|l| l == "done"), "{lines:?}");
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(sig.counts(), (0, 1));
        assert!(gone(&mark));
    }

    /// グループ外へ逃げた子孫（setsid）がパイプを保持したまま残っても、上限で読み取りを切り離して戻る。
    /// 通常終了時は `Lingering`（SIGKILL は最大 1 回）、停止時は `Stopped`。
    #[test]
    fn streaming_abandons_an_escaped_descendant_without_hanging() {
        let d = tempfile::tempdir().unwrap();
        let grace = StreamGrace {
            term: Duration::from_millis(250),
            exit: Duration::from_millis(250),
            linger: Duration::from_millis(250),
            rekill: Duration::from_millis(50),
        };

        // 1. 通常終了後にグループ外の子孫が残る → Lingering（SIGKILL は最大 1 回）
        let (s, pidfile) = escaping_tool(d.path(), "stream-escape-exit", "echo done");
        let sig = Signals::default();
        let mut lines = Vec::new();
        let started = Instant::now();
        let end = run_streaming_with(
            Command::new(SH).arg(&s),
            &mut |line, _| lines.push(line.to_string()),
            &|| false,
            ROOMY,
            grace,
            &|pid, s| sig.send(pid, s),
        )
        .unwrap();
        kill_escaped(&pidfile);
        assert!(matches!(end, StreamEnd::Lingering), "{end:?}");
        assert!(lines.iter().any(|l| l == "done"), "{lines:?}");
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(sig.counts(), (0, 1));

        // 2. 親が生きている間に stop() → Stopped（term + linger の上限で戻る）
        let (s, pidfile) = escaping_tool(d.path(), "stream-escape-stop", "echo ready; sleep 30");
        let flag = AtomicBool::new(false);
        let sig = Signals::default();
        let started = Instant::now();
        let end = run_streaming_with(
            Command::new(SH).arg(&s),
            &mut |line, _| {
                if line == "ready" {
                    flag.store(true, Ordering::SeqCst);
                }
            },
            &|| flag.load(Ordering::SeqCst),
            ROOMY,
            grace,
            &|pid, s| sig.send(pid, s),
        )
        .unwrap();
        kill_escaped(&pidfile);
        assert!(matches!(end, StreamEnd::Stopped), "{end:?}");
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "{:?}",
            started.elapsed()
        );
        let (terms, kills) = sig.counts();
        assert_eq!(terms, 1);
        assert!((1..=2).contains(&kills), "想定外の SIGKILL 回数: {kills}");
    }

    /// `run_streaming` でグループへの SIGKILL が 1 度送れなくても、次の刻みで送り直して止める。
    #[test]
    fn streaming_retries_a_kill_that_could_not_be_sent() {
        let d = tempfile::tempdir().unwrap();
        let s = script(
            d.path(),
            "stream-drop-kill",
            "trap '' TERM\necho ready\nsleep 30",
        );
        let flag = AtomicBool::new(false);
        let sig = Signals {
            drop_kills: 1,
            ..Signals::default()
        };
        let grace = StreamGrace {
            term: Duration::from_millis(300),
            exit: Duration::from_millis(300),
            linger: Duration::from_secs(2),
            rekill: REKILL_INTERVAL,
        };
        let started = Instant::now();
        let end = run_streaming_with(
            Command::new(SH).arg(&s),
            &mut |line, _| {
                if line == "ready" {
                    flag.store(true, Ordering::SeqCst);
                }
            },
            &|| flag.load(Ordering::SeqCst),
            ROOMY,
            grace,
            &|pid, s| sig.send(pid, s),
        )
        .unwrap();
        assert!(matches!(end, StreamEnd::Stopped), "{end:?}");
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "{:?}",
            started.elapsed()
        );
        let (terms, kills) = sig.counts();
        assert_eq!(terms, 1);
        assert!(kills >= 2, "SIGKILL の再送が起きていません: {kills}");
    }

    /// `on_line` が panic しても Drop ガードが親未回収のうちに子と孫をグループごと SIGKILL して回収する。
    #[test]
    fn streaming_cleans_up_the_process_group_when_on_line_panics() {
        let d = tempfile::tempdir().unwrap();
        let mark1 = sleep_mark(54);
        let mark2 = sleep_mark(55);
        let ready = d.path().join("ready");
        let s = script(
            d.path(),
            "panic-cleanup",
            &format!(
                "(trap '' TERM; : > '{}'; {mark1}) &\n\
                 while [ ! -f '{}' ]; do sleep 0.01; done\n\
                 echo boom\n\
                 {mark2}",
                ready.display(),
                ready.display()
            ),
        );
        let started = Instant::now();
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run_streaming(
                Command::new(SH).arg(&s),
                &mut |line, _| {
                    if line == "boom" {
                        panic!("on_line が落ちた");
                    }
                },
                &|| false,
                ROOMY,
            )
        }));
        assert!(r.is_err());
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "{:?}",
            started.elapsed()
        );
        assert!(gone(&mark1) && gone(&mark2));
    }

    /// `terminate_group` は SIGTERM を無視する親と孫を、親の回収前に SIGKILL でまとめて止める。
    /// 入口ですでに終了・回収済みの子には PGID 再利用レース防止のため一切シグナルを送らない。
    #[test]
    fn terminate_group_kills_stubborn_parent_and_grandchild_and_skips_reaped() {
        let d = tempfile::tempdir().unwrap();
        let mark = sleep_mark(56);
        let ready = d.path().join("ready");
        let s = script(
            d.path(),
            "term-group-stubborn",
            &format!(
                "trap '' TERM\n\
                 (trap '' TERM; : > '{}'; {mark}) >/dev/null 2>&1 &\n\
                 sleep 30",
                ready.display()
            ),
        );
        let mut child = spawn_retrying(
            Command::new(SH)
                .arg(&s)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .process_group(0),
        )
        .unwrap();
        let wait_ready = Instant::now();
        while !ready.is_file() {
            assert!(wait_ready.elapsed() < Duration::from_secs(30));
            std::thread::sleep(Duration::from_millis(10));
        }
        let sig = Signals::default();
        let started = Instant::now();
        terminate_group_with(
            &mut child,
            Duration::from_millis(400),
            Duration::from_secs(2),
            &|pid, s| sig.send(pid, s),
        );
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(sig.counts(), (1, 1));
        assert!(gone(&mark));

        // すでに終了・回収済みの子に対してはシグナルを送らない（PGID 再利用レース防止）
        let sig_after = Signals::default();
        terminate_group_with(
            &mut child,
            Duration::from_millis(400),
            Duration::from_secs(2),
            &|pid, s| sig_after.send(pid, s),
        );
        assert_eq!(sig_after.counts(), (0, 0));
    }

    /// ダミーのツール（シェルのスクリプト）を書く。動かすときは [`SH`] に読ませる（[`sh`]）。
    fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let p = dir.join(name);
        std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&p, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        p
    }

    /// ダミーのツールを読ませるシェル。新しく書いた実行ファイルを直接起動すると、macOS が初回の起動で検査する（ふだん 0.1 秒
    /// ほど。CPU の負荷が高いと 2 秒、新しい実行ファイルの起動が混むと 4〜5 秒。2 回目からは速い）。その間は子が何も
    /// 出さないので無出力の予算を食い、負荷の高いときだけ `Stopped(Stalled)` で落ちた。すでにある `/bin/sh` を起動して
    /// スクリプトを読ませれば、この待ちはない（負荷が高くても 10 ms ほど）。
    const SH: &str = "/bin/sh";

    /// [`SH`] に `script` を読ませる引数。
    fn sh(script: &Path) -> [OsString; 1] {
        [script.into()]
    }

    fn budget(max: u64, stall_ms: u64) -> Budget {
        Budget {
            max_stdout: max,
            stall: Duration::from_millis(stall_ms),
            deadline: Duration::from_secs(20),
        }
    }

    /// 時間で止まらない予算（無出力・時間切れを確認しないテスト用。無出力は本番の ffmpeg の段と同じ 60 秒）。負荷が
    /// 高くても、結果が時間ではなく確認したいふるまい（出力の上限・終わり方・標準エラーの行など）で決まるように。
    fn roomy(max: u64) -> Budget {
        Budget {
            max_stdout: max,
            stall: ROOMY,
            deadline: 2 * ROOMY,
        }
    }

    /// [`roomy`] の無出力の上限（[`run_capped`] の時間の上限にも使う）。
    const ROOMY: Duration = Duration::from_secs(60);

    /// `mark` を含むコマンドのプロセスがなくなる（10 秒たっても残っていれば偽）。止めて戻ったあと、SIGKILL を受けた
    /// 子孫が消えるまでの一瞬を待つ（200 ms 眠ってから 1 回だけ見ていたときは、負荷が高いと消える前に見ることがありえた。
    /// 目印の sleep は 31 秒以上なので、止め損ねたものは残って見つかる）。`ps` も起動のロック（[`spawn`]）を通して起動する
    /// （ロックの外で作るパイプの端を、同時に起動したダミーのツールが受け継ぐと、そのツールが終わるまで読み終わらない）。
    fn gone(mark: &str) -> bool {
        use std::io::Read;
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let mut child = spawn(
                Command::new("ps")
                    .args(["-A", "-o", "command="])
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null()),
            )
            .unwrap();
            let mut out = Vec::new();
            child.stdout.take().unwrap().read_to_end(&mut out).unwrap();
            child.wait().unwrap();
            if !String::from_utf8_lossy(&out)
                .lines()
                .any(|l| l.contains(mark))
            {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// 子孫が残っていないかを [`gone`] で見るための sleep（`secs` 秒ほど）。テストごとに `secs` を変え、小数部をこの
    /// プロセスの pid（7 桁にそろえる。Linux の pid は 7 桁まで）にする（並べて回すほかのテストや、同時に動くほかのテストの
    /// 実行ファイルの sleep と見分ける。同じ目印を 2 つのテストが使っていて、片方の確認がもう片方の sleep を見ることが
    /// あった）。
    fn sleep_mark(secs: u32) -> String {
        format!("sleep {secs}.{:07}", std::process::id())
    }

    /// ダミーのツール `script` を [`SH`] に読ませて動かす（標準入力は書かない）。
    fn run_simple(
        script: &Path,
        b: &Budget,
        canceled: &(dyn Fn() -> bool + Sync),
        on_chunk: OnChunk<'_>,
    ) -> Result<RunOutcome, RunError> {
        run_binary(
            Path::new(SH),
            &sh(script),
            Path::new("/"),
            b,
            canceled,
            None,
            on_chunk,
        )
    }

    /// 標準出力の受け手の回し方（子孫・監視の系のテストを両方で回す。M13 段 2 の検証後の修正）。
    #[derive(Debug, Clone, Copy)]
    enum Mode {
        /// 受け手のスレッド（`run_binary`）。
        Thread,
        /// 呼び出し側のスレッド（`run_binary_pull`）。
        Here,
    }

    const MODES: [Mode; 2] = [Mode::Thread, Mode::Here];

    /// ダミーのツール `script` を [`SH`] に読ませ、`mode` の受け手で動かす（標準入力は書かない。`signal` はグループに
    /// シグナルを送る関数）。
    fn run_in(
        mode: Mode,
        script: &Path,
        cwd: &Path,
        b: &Budget,
        canceled: &(dyn Fn() -> bool + Sync),
        signal: &(dyn Fn(u32, &str) -> bool + Sync),
        on_chunk: OnChunk<'_>,
    ) -> Result<RunOutcome, RunError> {
        run_in_with_grace(
            mode,
            script,
            cwd,
            b,
            canceled,
            BinaryGrace::DEFAULT,
            signal,
            on_chunk,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn run_in_with_grace(
        mode: Mode,
        script: &Path,
        cwd: &Path,
        b: &Budget,
        canceled: &(dyn Fn() -> bool + Sync),
        grace: BinaryGrace,
        signal: &(dyn Fn(u32, &str) -> bool + Sync),
        on_chunk: OnChunk<'_>,
    ) -> Result<RunOutcome, RunError> {
        let consumer = match mode {
            Mode::Thread => Consumer::Thread(on_chunk),
            Mode::Here => Consumer::Here(on_chunk),
        };
        run_binary_with(
            Path::new(SH),
            &sh(script),
            cwd,
            b,
            canceled,
            None,
            consumer,
            grace,
            signal,
        )
    }

    /// M13 段 2：呼び出し側のスレッドで受ける形（`run_binary_pull`）も、出力をそのまま渡して数え、出力の上限・中止・受け手の
    /// エラー・時間切れ・無出力で止まる（`run_binary` と同じ監視）。受け手は呼び出し側のスレッドで回る。
    #[test]
    fn pull_mode_passes_output_and_stops_like_run_binary() {
        let d = tempfile::tempdir().unwrap();
        let pull = |script: &Path,
                    b: &Budget,
                    canceled: &(dyn Fn() -> bool + Sync),
                    on_chunk: OnChunkHere<'_>| {
            run_binary_pull(
                Path::new(SH),
                &sh(script),
                Path::new("/"),
                b,
                canceled,
                on_chunk,
            )
        };
        let caller = std::thread::current().id();
        let s = script(d.path(), "ok", "head -c 800000 /dev/zero; echo note >&2");
        let mut n = 0u64;
        let mut here = true;
        let r = pull(&s, &roomy(1 << 20), &|| false, &mut |b: &[u8]| {
            n += b.len() as u64;
            here &= std::thread::current().id() == caller;
            Ok(())
        })
        .unwrap();
        assert!(r.status.success() && here);
        assert_eq!((r.stdout_bytes, n), (800_000, 800_000));
        assert_eq!(r.stderr_head, ["note"]);
        // 出力の上限
        let endless = script(d.path(), "endless", "cat /dev/zero");
        let r = pull(
            &endless,
            &roomy(10 << 20),
            &|| false,
            &mut |_: &[u8]| Ok(()),
        );
        assert!(
            matches!(r, Err(RunError::Stopped(Stopped::OutputLimit))),
            "{r:?}"
        );
        // 中止・受け手のエラー・時間切れ
        let slow = script(
            d.path(),
            "slow",
            "while true; do head -c 4096 /dev/zero; sleep 0.05; done",
        );
        let flag = std::sync::atomic::AtomicBool::new(false);
        let t = Instant::now();
        let r = pull(
            &slow,
            &budget(1 << 30, 5_000),
            &|| flag.load(std::sync::atomic::Ordering::SeqCst),
            &mut |_: &[u8]| {
                flag.store(true, std::sync::atomic::Ordering::SeqCst);
                Ok(())
            },
        );
        assert!(
            matches!(r, Err(RunError::Stopped(Stopped::Canceled))),
            "{r:?}"
        );
        assert!(
            t.elapsed() < Duration::from_millis(4_500),
            "{:?}",
            t.elapsed()
        );
        let r = pull(
            &slow,
            &budget(1 << 30, 5_000),
            &|| false,
            &mut |_: &[u8]| Err("もう要らない".into()),
        );
        assert!(
            matches!(r, Err(RunError::Stopped(Stopped::Consumer))),
            "{r:?}"
        );
        let r = pull(
            &slow,
            &Budget {
                max_stdout: 1 << 30,
                stall: Duration::from_secs(10),
                deadline: Duration::from_millis(300),
            },
            &|| false,
            &mut |_: &[u8]| Ok(()),
        );
        assert!(
            matches!(r, Err(RunError::Stopped(Stopped::Deadline))),
            "{r:?}"
        );
        // 無出力
        let silent = script(d.path(), "silent", "sleep 30");
        let t = Instant::now();
        let r = pull(
            &silent,
            &budget(1 << 20, 300),
            &|| false,
            &mut |_: &[u8]| Ok(()),
        );
        assert!(
            matches!(r, Err(RunError::Stopped(Stopped::Stalled))),
            "{r:?}"
        );
        assert!(t.elapsed() < Duration::from_secs(10));
        // 受け手が遅い（ハンドラーが詰まる）ものも最後まで受ける
        let mut n = 0u64;
        let r = pull(&s, &roomy(1 << 20), &|| false, &mut |b: &[u8]| {
            std::thread::sleep(Duration::from_millis(1));
            n += b.len() as u64;
            Ok(())
        })
        .unwrap();
        assert!(r.status.success());
        assert_eq!(n, 800_000);
    }

    #[test]
    fn binary_output_is_passed_through_and_counted() {
        let d = tempfile::tempdir().unwrap();
        let s = script(d.path(), "ok", "head -c 800000 /dev/zero; echo note >&2");
        let mut n = 0u64;
        let r = run_simple(&s, &roomy(1 << 20), &|| false, &mut |b: &[u8]| {
            n += b.len() as u64;
            Ok(())
        })
        .unwrap();
        assert!(r.status.success());
        assert_eq!((r.stdout_bytes, n), (800_000, 800_000));
        assert_eq!(r.stderr_head, ["note"]);
        assert!(r.error_lines.is_empty() && r.feed_error.is_none());
    }

    /// 出し続けるツールは出力の上限で止まる。時間で止まらない予算なので、上限で止めなければ時間切れ（2 分）になって
    /// 理由が変わる（かかった時間は確認しない：負荷が高いと延びる）。
    #[test]
    fn endless_output_hits_the_limit() {
        let d = tempfile::tempdir().unwrap();
        let s = script(d.path(), "endless", "cat /dev/zero");
        let r = run_simple(&s, &roomy(10 << 20), &|| false, &mut |_: &[u8]| Ok(()));
        assert!(
            matches!(r, Err(RunError::Stopped(Stopped::OutputLimit))),
            "{r:?}"
        );
    }

    /// すぐ終わる子は、監視の刻み（20 ms）を待たずに戻る（子を待ち終えた・パイプが閉じた・受け手が終わったときに監視を
    /// 起こす。SVG のワーカーは 1 件で子を 2〜3 回起動するので、刻みの待ちがそのまま 1 件の時間に乗っていた）。
    #[test]
    fn a_quick_child_returns_without_waiting_for_the_watch_tick() {
        let d = tempfile::tempdir().unwrap();
        let s = script(d.path(), "quick", "printf ok; echo note >&2");
        // 刻みを待っていれば、どの回も刻みより長い。負荷が高いと 1 回ごとの時間が延びるので、刻みより短い回が出るまで
        // 50 回まで試す（5 回の最小だったときは、負荷が高いと 5 回とも刻みを越えることがありえた）
        let mut fastest = Duration::MAX;
        for _ in 0..50 {
            let t = Instant::now();
            let r = run_simple(&s, &roomy(1 << 20), &|| false, &mut |_: &[u8]| Ok(())).unwrap();
            let took = t.elapsed();
            assert!(r.status.success());
            assert_eq!(r.stdout_bytes, 2);
            fastest = fastest.min(took);
            if fastest < WATCH_TICK {
                break;
            }
        }
        assert!(fastest < WATCH_TICK, "{fastest:?}");
    }

    /// すぐ止める形（`run_binary_kill`。SVG のワーカー）：SIGTERM を無視する子でも、時間切れ・中止で待たずにグループごと
    /// SIGKILL する（`run_binary` は SIGTERM のあと 2 秒待つ）。
    #[test]
    fn the_kill_variant_stops_at_once_even_when_term_is_ignored() {
        let d = tempfile::tempdir().unwrap();
        let s = script(
            d.path(),
            "stubborn",
            &format!("trap '' TERM; {}", sleep_mark(34)),
        );
        let b = Budget {
            max_stdout: 1 << 20,
            stall: Duration::from_secs(30),
            deadline: Duration::from_millis(200),
        };
        let t = Instant::now();
        let r = run_binary_kill(
            Path::new(SH),
            &sh(&s),
            Path::new("/"),
            &b,
            &|| false,
            None,
            &mut |_: &[u8]| Ok(()),
        );
        assert!(
            matches!(r, Err(RunError::Stopped(Stopped::Deadline))),
            "{r:?}"
        );
        assert!(
            t.elapsed() < Duration::from_millis(1_500),
            "{:?}",
            t.elapsed()
        );
        assert!(gone(&sleep_mark(34)));

        // 中止も同じ（監視の次の刻みで止める）
        let s = script(
            d.path(),
            "stubborn2",
            &format!("trap '' TERM; {}", sleep_mark(35)),
        );
        let started = Instant::now();
        let b = Budget {
            deadline: Duration::from_secs(30),
            ..b
        };
        let r = run_binary_kill(
            Path::new(SH),
            &sh(&s),
            Path::new("/"),
            &b,
            &|| started.elapsed() > Duration::from_millis(150),
            None,
            &mut |_: &[u8]| Ok(()),
        );
        assert!(
            matches!(r, Err(RunError::Stopped(Stopped::Canceled))),
            "{r:?}"
        );
        assert!(started.elapsed() < Duration::from_millis(1_500));
        assert!(gone(&sleep_mark(35)));
    }

    #[test]
    fn a_silent_process_and_its_grandchild_are_stopped() {
        let d = tempfile::tempdir().unwrap();
        let s = script(
            d.path(),
            "hang",
            &format!("{} & {}", sleep_mark(31), sleep_mark(32)),
        );
        for mode in MODES {
            let t = Instant::now();
            let r = run_in(
                mode,
                &s,
                Path::new("/"),
                &budget(1 << 20, 300),
                &|| false,
                &signal_group,
                &mut |_: &[u8]| Ok(()),
            );
            assert!(
                matches!(r, Err(RunError::Stopped(Stopped::Stalled))),
                "{mode:?}: {r:?}"
            );
            assert!(
                t.elapsed() < Duration::from_secs(5),
                "{mode:?}: {:?}",
                t.elapsed()
            );
            assert!(gone(&sleep_mark(31)) && gone(&sleep_mark(32)), "{mode:?}");
        }
    }

    /// 子が終わったあと、グループの中の孫が標準出力を持ったまま残る：`grace.kill` で片付けて成功を返す（受け手を呼び出し側の
    /// スレッドで回す形でも、無出力の上限まで待たない。M13 段 2 の検証後の修正）。
    #[test]
    fn a_grandchild_holding_the_pipe_after_exit_is_killed() {
        let d = tempfile::tempdir().unwrap();
        // 親はすぐ終わるが、孫が標準出力を持ったまま眠る
        let s = script(
            d.path(),
            "orphan",
            &format!("head -c 10 /dev/zero; ({}) & exit 0", sleep_mark(33)),
        );
        let grace = BinaryGrace {
            kill: Duration::from_millis(250),
        };
        for mode in MODES {
            let t = Instant::now();
            let r = run_in_with_grace(
                mode,
                &s,
                Path::new("/"),
                &budget(1 << 20, 30_000),
                &|| false,
                grace,
                &signal_group,
                &mut |_: &[u8]| Ok(()),
            );
            assert!(r.is_ok(), "{mode:?}: {r:?}");
            assert!(
                t.elapsed() < Duration::from_secs(8),
                "{mode:?}: {:?}",
                t.elapsed()
            );
            assert!(gone(&sleep_mark(33)), "{mode:?}");
        }
    }

    /// プロセスグループの外に出た子孫（fork して setsid した perl）が標準入出力のパイプを持ったまま 30 秒眠るダミーのツール。
    /// 子孫が pid のファイルを書いた（外に出た）のを待ってから `after` を動かし、終了コード 0 で終わる（重い環境で起動が
    /// 遅れても、外に出る前に止めることがないように）。pid のファイルの場所も返す。
    fn escaping_tool(dir: &Path, name: &str, after: &str) -> (PathBuf, PathBuf) {
        let pidfile = dir.join(format!("{name}.pid"));
        let p = pidfile.display();
        let body = format!(
            "/usr/bin/perl -MPOSIX -e 'exit 0 if fork; POSIX::setsid(); open(my $f, \">\", \"$ARGV[0].tmp\") or exit 1; print $f $$; close $f; rename(\"$ARGV[0].tmp\", $ARGV[0]); sleep 30' '{p}'\n\
             i=0; while [ ! -s '{p}' ] && [ $i -lt 1000 ]; do sleep 0.01; i=$((i+1)); done\n\
             {after}\n\
             exit 0"
        );
        (script(dir, name, &body), pidfile)
    }

    /// グループの外に残った子孫を片付ける（テストのあとに残らないように）。
    fn kill_escaped(pidfile: &Path) {
        if let Ok(pid) = std::fs::read_to_string(pidfile) {
            let _ = status(Command::new("kill").args(["-KILL", pid.trim()]));
        }
    }

    /// グループに送ったシグナルを数える（送ろうとした数。`drop_kills` 回目までの KILL は送らずに失敗にする）。
    #[derive(Default)]
    struct Signals {
        term: std::sync::atomic::AtomicUsize,
        kill: std::sync::atomic::AtomicUsize,
        drop_kills: usize,
    }

    impl Signals {
        fn send(&self, pid: u32, sig: &str) -> bool {
            let n = match sig {
                "-TERM" => &self.term,
                "-KILL" => &self.kill,
                _ => return false,
            };
            let before = n.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if sig == "-KILL" && before < self.drop_kills {
                return false;
            }
            signal_group(pid, sig)
        }

        fn counts(&self) -> (usize, usize) {
            let o = std::sync::atomic::Ordering::SeqCst;
            (self.term.load(o), self.kill.load(o))
        }
    }

    /// グループの外に出た子孫がパイプを持ったまま残っても、時間切れの近くで戻る（子が終わったあとも監視する）。グループへの
    /// SIGTERM・SIGKILL はどちらも 1 回だけ。
    #[test]
    fn a_descendant_outside_the_group_does_not_outlive_the_deadline() {
        let d = tempfile::tempdir().unwrap();
        // 外に出るまでの時間は負荷で数秒かかることがある（全体のテストの最中に 3 秒を超えた）。外に出る前に時間切れに
        // なったら確認したい場面が起きていないので、失敗にせず、長い期限でやり直す
        let mut late = Vec::new();
        for mode in MODES {
            let mut checked = false;
            for (attempt, ms) in [600u64, 1_500, 3_000, 6_000, 12_000]
                .into_iter()
                .enumerate()
            {
                let (s, pidfile) = escaping_tool(
                    d.path(),
                    &format!("escape-{mode:?}-{attempt}"),
                    "printf 'x'",
                );
                let sig = Signals::default();
                let deadline = Duration::from_millis(ms);
                // `Lingering`（子終了後 2 × grace.kill）より先に `deadline` が発火するよう grace.kill >= deadline を保つ
                let grace = BinaryGrace { kill: deadline };
                let t = Instant::now();
                let r = run_in_with_grace(
                    mode,
                    &s,
                    d.path(),
                    &Budget {
                        max_stdout: 1 << 20,
                        stall: Duration::from_secs(30),
                        deadline,
                    },
                    &|| false,
                    grace,
                    &|pid, s| sig.send(pid, s),
                    &mut |_: &[u8]| Ok(()),
                );
                let took = t.elapsed();
                if !pidfile.is_file() {
                    // あとから外に出たものは最後に片付ける
                    late.push(pidfile);
                    continue;
                }
                kill_escaped(&pidfile);
                assert!(
                    matches!(r, Err(RunError::Stopped(Stopped::Deadline))),
                    "{mode:?}: {r:?}"
                );
                assert!(
                    took >= deadline && took < deadline + Duration::from_millis(1500),
                    "{mode:?}: {took:?}"
                );
                assert_eq!(sig.counts(), (1, 1), "{mode:?}");
                checked = true;
                break;
            }
            assert!(
                checked,
                "{mode:?}: 期限を 12 秒まで延ばしても、子孫が外に出る前に時間切れになった"
            );
        }
        for pidfile in &late {
            kill_escaped(pidfile);
        }
    }

    /// 子が終わったあとも中止が効く（グループの外の子孫がパイプを持ったまま残っていても、すぐ戻る）。
    #[test]
    fn cancel_works_after_the_child_has_exited() {
        let d = tempfile::tempdir().unwrap();
        for mode in MODES {
            let exited = d.path().join(format!("exited-{mode:?}"));
            let (s, pidfile) = escaping_tool(
                d.path(),
                &format!("escape-cancel-{mode:?}"),
                &format!("printf 'x'; : > '{}'", exited.display()),
            );
            let sig = Signals::default();
            // 子が終わる直前に書くフラグを見てから 300 ms で中止する
            let seen: Mutex<Option<Instant>> = Mutex::new(None);
            let canceled = || {
                let mut seen = seen.lock().unwrap();
                if seen.is_none() && exited.is_file() {
                    *seen = Some(Instant::now());
                }
                seen.is_some_and(|t| t.elapsed() > Duration::from_millis(300))
            };
            let r = run_in(
                mode,
                &s,
                d.path(),
                &budget(1 << 20, 30_000),
                &canceled,
                &|pid, s| sig.send(pid, s),
                &mut |_: &[u8]| Ok(()),
            );
            let since = seen.lock().unwrap().map(|t| t.elapsed());
            kill_escaped(&pidfile);
            assert!(
                matches!(r, Err(RunError::Stopped(Stopped::Canceled))),
                "{mode:?}: {r:?}"
            );
            let since = since.unwrap();
            assert!(since < Duration::from_millis(1300), "{mode:?}: {since:?}");
            assert_eq!(sig.counts(), (1, 1), "{mode:?}");
        }
    }

    /// 子が生きている間に中止しても、グループの外の子孫が標準出力を持ったまま残っていれば、子を止めてすぐ戻る（受け手を
    /// 呼び出し側のスレッドで回す形でも、子孫が抜けるまで待たない。M13 段 2 の検証後の修正）。
    #[test]
    fn cancel_returns_while_an_escaped_descendant_holds_the_pipe() {
        let d = tempfile::tempdir().unwrap();
        for mode in MODES {
            let (s, pidfile) = escaping_tool(
                d.path(),
                &format!("escape-alive-{mode:?}"),
                "printf 'x'; sleep 30",
            );
            let sig = Signals::default();
            // 子孫が外に出た（pid のファイルがある）のを見てから 300 ms で中止する
            let seen: Mutex<Option<Instant>> = Mutex::new(None);
            let canceled = || {
                let mut seen = seen.lock().unwrap();
                if seen.is_none() && pidfile.is_file() {
                    *seen = Some(Instant::now());
                }
                seen.is_some_and(|t| t.elapsed() > Duration::from_millis(300))
            };
            let r = run_in(
                mode,
                &s,
                d.path(),
                &budget(1 << 20, 30_000),
                &canceled,
                &|pid, s| sig.send(pid, s),
                &mut |_: &[u8]| Ok(()),
            );
            let since = seen.lock().unwrap().map(|t| t.elapsed());
            kill_escaped(&pidfile);
            assert!(
                matches!(r, Err(RunError::Stopped(Stopped::Canceled))),
                "{mode:?}: {r:?}"
            );
            let since = since.unwrap();
            assert!(since < Duration::from_millis(1800), "{mode:?}: {since:?}");
        }
    }

    /// 子が終わったあと、グループの外の子孫がパイプを持ったまま残る（時間切れはまだ）：`grace.kill` でグループに SIGKILL を
    /// 1 回、さらに `grace.kill` で見捨てて `Lingering` で戻る。
    #[test]
    fn a_lingering_descendant_is_abandoned_after_the_grace() {
        let d = tempfile::tempdir().unwrap();
        let grace = BinaryGrace {
            kill: Duration::from_millis(250),
        };
        for mode in MODES {
            let exited = d.path().join(format!("linger-exited-{mode:?}"));
            let (s, pidfile) = escaping_tool(
                d.path(),
                &format!("linger-{mode:?}"),
                &format!("printf 'x'; echo note >&2; : > '{}'", exited.display()),
            );
            let sig = Signals::default();
            // 子が終わる直前に書くフラグを最初に見た時刻（中止の問い合わせのたびに見る）。外に出るまでの時間は負荷で数秒
            // かかることがある（全体のテストの最中に、開始からの上限を超えた）ので、上限はフラグから測る
            let seen: Mutex<Option<Instant>> = Mutex::new(None);
            let canceled = || {
                let mut seen = seen.lock().unwrap();
                if seen.is_none() && exited.is_file() {
                    *seen = Some(Instant::now());
                }
                false
            };
            let t = Instant::now();
            let r = run_in_with_grace(
                mode,
                &s,
                d.path(),
                &budget(1 << 20, 30_000),
                &canceled,
                grace,
                &|pid, s| sig.send(pid, s),
                &mut |_: &[u8]| Ok(()),
            );
            let took = t.elapsed();
            let since = seen.lock().unwrap().map(|t| t.elapsed());
            kill_escaped(&pidfile);
            assert!(
                matches!(r, Err(RunError::Stopped(Stopped::Lingering))),
                "{mode:?}: {r:?}"
            );
            // 子が終わってから 2 × grace.kill（下限は開始から、上限はフラグを見た時刻から。見るのは問い合わせの間隔だけ
            // 遅れうるので、下限には使わない）
            let since = since.unwrap();
            assert!(
                took >= 2 * grace.kill && since < 2 * grace.kill + Duration::from_millis(1500),
                "{mode:?}: {took:?} {since:?}"
            );
            assert_eq!(sig.counts(), (0, 1), "{mode:?}");
        }
    }

    /// 標準入力を持ったまま読まない子孫がグループの外に残っても、`feed` の書き込みで止まらず、無出力で戻る。
    #[test]
    fn a_descendant_holding_stdin_does_not_block_the_feed() {
        let d = tempfile::tempdir().unwrap();
        let data = vec![7u8; 3_000_000];
        let mut late = Vec::new();
        let mut checked = false;
        for (attempt, ms) in [600u64, 1_500, 3_000, 6_000, 12_000]
            .into_iter()
            .enumerate()
        {
            let (s, pidfile) = escaping_tool(
                d.path(),
                &format!("stdin-escape-{attempt}"),
                "head -c 10 > /dev/null",
            );
            let sig = Signals::default();
            let mut feed = |w: &mut dyn std::io::Write| w.write_all(&data);
            let stall = Duration::from_millis(ms);
            // `Lingering`（子終了後 2 × grace.kill）より先に `stall` が発火するよう grace.kill >= stall を保つ
            let grace = BinaryGrace { kill: stall };
            let seen: Mutex<Option<Instant>> = Mutex::new(None);
            let canceled = || {
                let mut seen = seen.lock().unwrap();
                if seen.is_none() && pidfile.is_file() {
                    *seen = Some(Instant::now());
                }
                false
            };
            let t = Instant::now();
            let r = run_binary_with(
                Path::new(SH),
                &sh(&s),
                d.path(),
                &budget(1 << 20, ms),
                &canceled,
                Some(&mut feed),
                Consumer::Thread(&mut |_: &[u8]| Ok(())),
                grace,
                &|pid, s| sig.send(pid, s),
            );
            let took = t.elapsed();
            let since = seen.lock().unwrap().map(|t| t.elapsed());
            let Some(since) = since else {
                late.push(pidfile);
                continue;
            };
            kill_escaped(&pidfile);
            assert!(
                matches!(r, Err(RunError::Stopped(Stopped::Stalled))),
                "{r:?}"
            );
            // 最後に進んだのは head が読んだとき（外に出たあと）。そこから stall で止まり、すぐ戻る（下限は開始から、上限は
            // 外に出たのを見た時刻から。見るのは問い合わせの間隔だけ遅れうるので、下限には使わない）
            assert!(
                took >= stall && since < stall + Duration::from_secs(2),
                "{took:?} {since:?}"
            );
            assert_eq!(sig.counts(), (1, 1));
            checked = true;
            break;
        }
        for pidfile in &late {
            kill_escaped(pidfile);
        }
        assert!(
            checked,
            "無出力の期限を 12 秒まで延ばしても、子孫が外に出る前に止まった"
        );
    }

    /// グループへの KILL を送れなかったら（`kill` を起動できない）、次の刻みで送り直す。TERM を無視する子でも、時間切れから
    /// `grace.kill` ほどで戻る。
    #[test]
    fn a_kill_that_could_not_be_sent_is_sent_again() {
        let d = tempfile::tempdir().unwrap();
        let grace = BinaryGrace {
            kill: Duration::from_millis(500),
        };
        let mut checked = false;
        for (attempt, ms) in [600u64, 1_500, 3_000, 6_000].into_iter().enumerate() {
            let ready = d.path().join(format!("trap-ready-{attempt}"));
            let s = script(
                d.path(),
                &format!("ignore-term-{attempt}"),
                &format!("trap '' TERM\n: > '{}'\nsleep 30", ready.display()),
            );
            let sig = Signals {
                drop_kills: 1,
                ..Signals::default()
            };
            let deadline = Duration::from_millis(ms);
            let t = Instant::now();
            let r = run_binary_with(
                Path::new(SH),
                &sh(&s),
                d.path(),
                &Budget {
                    max_stdout: 1 << 20,
                    stall: Duration::from_secs(30),
                    deadline,
                },
                &|| false,
                None,
                Consumer::Thread(&mut |_: &[u8]| Ok(())),
                grace,
                &|pid, s| sig.send(pid, s),
            );
            let took = t.elapsed();
            if !ready.is_file() {
                // trap 実行前に時間切れになった場合は長い期限で再試行する
                continue;
            }
            assert!(
                matches!(r, Err(RunError::Stopped(Stopped::Deadline))),
                "{r:?}"
            );
            // 下限は時間切れ ＋ grace.kill。上限は重い環境を見込む（送り直さなければ sleep の 30 秒まで戻らない）
            assert!(
                took >= deadline + grace.kill
                    && took < deadline + grace.kill + Duration::from_secs(5),
                "{took:?}"
            );
            assert_eq!(sig.counts(), (1, 2));
            checked = true;
            break;
        }
        assert!(checked, "期限を 6 秒まで延ばしても trap 設定前に終了した");
    }

    /// `flush` は、渡した区切りをパイプに書き終えるまで待つ（書き込み側が取り出しただけでは戻らない）。
    #[test]
    fn flush_waits_until_the_pipe_has_taken_everything() {
        let d = tempfile::tempdir().unwrap();
        // パイプ（macOS で最大 64 KiB）に入りきらない量を、相手が読み始める前に書く
        let s = script(d.path(), "late-reader", "sleep 1\nwc -c");
        let flushed_after = Mutex::new(None);
        let t = Instant::now();
        let mut feed = |w: &mut dyn std::io::Write| {
            w.write_all(&vec![1u8; 200_000])?;
            w.flush()?;
            *flushed_after.lock().unwrap() = Some(t.elapsed());
            Ok(())
        };
        let mut out = Vec::new();
        let r = run_binary(
            Path::new(SH),
            &sh(&s),
            d.path(),
            &budget(1 << 20, 10_000),
            &|| false,
            Some(&mut feed),
            &mut |c: &[u8]| {
                out.extend_from_slice(c);
                Ok(())
            },
        )
        .unwrap();
        assert!(r.status.success());
        assert_eq!(r.stdin_bytes, 200_000);
        assert_eq!(String::from_utf8_lossy(&out).trim(), "200000");
        let flushed_after = flushed_after.lock().unwrap().unwrap();
        assert!(
            flushed_after >= Duration::from_millis(900),
            "{flushed_after:?}"
        );
    }

    /// 受け手が遅くても（子が終わったあと、読み取り側が受け手に渡すのを `grace.kill` の 2 倍より長く待っていても）、パイプを
    /// 開いたままの子孫とはみなさない。
    #[test]
    fn a_slow_consumer_after_exit_is_not_lingering() {
        let d = tempfile::tempdir().unwrap();
        let grace = BinaryGrace {
            kill: Duration::from_millis(250),
        };
        let post_exit_nap = 2 * grace.kill + Duration::from_millis(300);
        for mode in MODES {
            let exited = d.path().join(format!("slow-exited-{mode:?}"));
            // 8 回に分けて書く：受け手が最初の区切りで眠るあいだに渡す列が埋まり、読み取り側は渡すのを待ったまま子が終わる
            let s = script(
                d.path(),
                &format!("bursts-{mode:?}"),
                &format!(
                    "i=0; while [ $i -lt 8 ]; do printf 'x'; sleep 0.02; i=$((i+1)); done; : > '{}'",
                    exited.display()
                ),
            );
            let mut n = 0u64;
            let mut waited_after_exit = false;
            let t = Instant::now();
            let r = run_in_with_grace(
                mode,
                &s,
                Path::new("/"),
                &budget(1 << 20, 30_000),
                &|| false,
                grace,
                &signal_group,
                &mut |b: &[u8]| {
                    if n == 0 {
                        // 子が出力し終えて終了するのを観測してから、2 * grace.kill を確実に超えて眠る
                        let wait = Instant::now();
                        while !exited.is_file() && wait.elapsed() < Duration::from_secs(5) {
                            std::thread::sleep(Duration::from_millis(10));
                        }
                        waited_after_exit = exited.is_file();
                        std::thread::sleep(post_exit_nap);
                    }
                    n += b.len() as u64;
                    Ok(())
                },
            );
            let r = r.unwrap();
            assert!(r.status.success(), "{mode:?}");
            assert!(waited_after_exit, "{mode:?}: 子終了前に待機が終わりました");
            assert_eq!((r.stdout_bytes, n), (8, 8), "{mode:?}");
            assert!(t.elapsed() >= post_exit_nap, "{mode:?}: {:?}", t.elapsed());
        }
    }

    /// 受け手が遅くて読み取り側が渡すのを待っている間は、無出力に数えない（受け手が呼び出し側の一括のプールで入れ子の処理に
    /// 取られている間など。M13 段 2 の検証後の修正）。ツールは出し続けて終わり、受け手は区切りごとに無出力の上限より長く眠る。
    /// macOS のパイプの渡し方（1 回に 64 KiB ほど）を前提にする。Linux は 1 回に `READ_CHUNK` まで渡して待ちの場面が
    /// 起きないので、CI の Linux では外す（`.github/workflows/ci.yml`。ADR-211）。
    #[test]
    fn a_slow_consumer_is_not_counted_as_a_stall() {
        let d = tempfile::tempdir().unwrap();
        // 1 つのツールが続けて書く（パイプは 1 回に 64 KiB ほどまで渡すので区切りは 10 個ほど）：受け手が最初の 2 つの
        // 区切りで眠るあいだに、渡す列（4 つ）が埋まって読み取り側は渡すのを待つ
        let s = script(d.path(), "steady", "head -c 600000 /dev/zero");
        for mode in MODES {
            let mut checked = false;
            for (stall_ms, nap_ms) in [(800u64, 1_100u64), (2_000, 2_500), (4_000, 5_000)] {
                let (mut n, mut calls) = (0u64, 0u32);
                let nap = Duration::from_millis(nap_ms);
                let t = Instant::now();
                let r = run_in(
                    mode,
                    &s,
                    Path::new("/"),
                    &budget(1 << 20, stall_ms),
                    &|| false,
                    &signal_group,
                    &mut |b: &[u8]| {
                        if calls < 2 {
                            std::thread::sleep(nap);
                        }
                        calls += 1;
                        n += b.len() as u64;
                        Ok(())
                    },
                );
                if calls == 0 && matches!(r, Err(RunError::Stopped(Stopped::Stalled))) {
                    // 高負荷環境で最初のチャンク到着前に stall 期限が切れた場合のみ長い期限で再試行する
                    continue;
                }
                let r = r.unwrap_or_else(|e| panic!("{mode:?}: {e:?}"));
                assert!(r.status.success(), "{mode:?}");
                assert_eq!((r.stdout_bytes, n), (600_000, 600_000), "{mode:?}");
                assert!(calls > 6, "{mode:?}: 区切り {calls}");
                // 無出力の上限より長く眠った
                assert!(t.elapsed() >= 2 * nap, "{mode:?}");
                checked = true;
                break;
            }
            assert!(
                checked,
                "{mode:?}: 最初のチャンク到着前に stall 上限へ達し続けました"
            );
        }
    }

    #[test]
    fn error_lines_are_reported_even_with_exit_zero() {
        let d = tempfile::tempdir().unwrap();
        let s = script(
            d.path(),
            "crc",
            "echo '[in#0/ogg @ 0x1] [error] CRC mismatch!' >&2; echo '[x @ 0x2] [warning] odd' >&2; head -c 80 /dev/zero; exit 0",
        );
        let r = run_simple(&s, &roomy(1 << 20), &|| false, &mut |_: &[u8]| Ok(())).unwrap();
        assert!(r.status.success());
        assert_eq!(r.error_lines.len(), 1);
        assert!(r.error_lines[0].contains("CRC mismatch"));
        assert_eq!(r.warning_lines.len(), 1);
    }

    #[test]
    fn stderr_lines_are_bounded() {
        let d = tempfile::tempdir().unwrap();
        // 改行のない 1 MB の行と、[error] の行を 100 行
        let s = script(
            d.path(),
            "noisy",
            "head -c 1000000 /dev/zero | tr '\\0' x >&2; echo >&2; i=0; while [ $i -lt 100 ]; do echo \"[error] line $i\" >&2; i=$((i+1)); done",
        );
        let r = run_simple(&s, &roomy(1 << 20), &|| false, &mut |_: &[u8]| Ok(())).unwrap();
        assert_eq!(r.error_lines.len(), KEEP_LINES);
        assert_eq!(r.stderr_head.len(), KEEP_LINES);
        assert_eq!(r.stderr_head[0].len(), KEEP_LINE_BYTES);
        assert!(r.stderr_head.iter().all(|l| l.len() <= KEEP_LINE_BYTES));
    }

    #[test]
    fn cancel_consumer_and_deadline_stop_quickly() {
        let d = tempfile::tempdir().unwrap();
        let s = script(
            d.path(),
            "slow",
            "while true; do head -c 4096 /dev/zero; sleep 0.05; done",
        );
        let flag = std::sync::atomic::AtomicBool::new(false);
        let t = Instant::now();
        let r = run_simple(
            &s,
            &budget(1 << 30, 5_000),
            &|| flag.load(std::sync::atomic::Ordering::SeqCst),
            &mut |_: &[u8]| {
                flag.store(true, std::sync::atomic::Ordering::SeqCst);
                Ok(())
            },
        );
        assert!(
            matches!(r, Err(RunError::Stopped(Stopped::Canceled))),
            "{r:?}"
        );
        // 単独では 0.5 秒ほど。ワークスペースのテストを並べて回すと数倍に延びるので、閾値は無出力の上限（5 秒）より
        // 大きくしない範囲で広げる（止まらなければ 5 秒の無出力か、それ以上かかる）
        assert!(
            t.elapsed() < Duration::from_millis(4_500),
            "{:?}",
            t.elapsed()
        );
        let r = run_simple(&s, &budget(1 << 30, 5_000), &|| false, &mut |_: &[u8]| {
            Err("もう要らない".into())
        });
        assert!(
            matches!(r, Err(RunError::Stopped(Stopped::Consumer))),
            "{r:?}"
        );
        let r = run_simple(
            &s,
            &Budget {
                max_stdout: 1 << 30,
                stall: Duration::from_secs(10),
                deadline: Duration::from_millis(300),
            },
            &|| false,
            &mut |_: &[u8]| Ok(()),
        );
        assert!(
            matches!(r, Err(RunError::Stopped(Stopped::Deadline))),
            "{r:?}"
        );
    }

    #[test]
    fn stdin_is_fed_and_a_non_reader_is_stopped() {
        let d = tempfile::tempdir().unwrap();
        let out = d.path().join("out.bin");
        let s = script(d.path(), "cat", &format!("cat > '{}'", out.display()));
        let data = vec![7u8; 3_000_000];
        let mut feed = |w: &mut dyn std::io::Write| w.write_all(&data);
        let r = run_binary(
            Path::new(SH),
            &sh(&s),
            d.path(),
            &roomy(1 << 20),
            &|| false,
            Some(&mut feed),
            &mut |_: &[u8]| Ok(()),
        )
        .unwrap();
        assert_eq!(r.stdin_bytes, 3_000_000);
        assert!(r.feed_error.is_none());
        assert_eq!(std::fs::metadata(&out).unwrap().len(), 3_000_000);
        // 標準入力を読まない相手
        let s = script(d.path(), "noread", &sleep_mark(42));
        let t = Instant::now();
        let mut feed = |w: &mut dyn std::io::Write| w.write_all(&data);
        let r = run_binary(
            Path::new(SH),
            &sh(&s),
            d.path(),
            &budget(1 << 20, 300),
            &|| false,
            Some(&mut feed),
            &mut |_: &[u8]| Ok(()),
        );
        assert!(
            matches!(r, Err(RunError::Stopped(Stopped::Stalled))),
            "{r:?}"
        );
        assert!(t.elapsed() < Duration::from_secs(5));
        // 先に終わる相手（書き込みの失敗を返し、終了コードは呼び出し側が見る）
        let s = script(d.path(), "early", "head -c 10 > /dev/null; exit 3");
        let mut feed = |w: &mut dyn std::io::Write| w.write_all(&data);
        let r = run_binary(
            Path::new(SH),
            &sh(&s),
            d.path(),
            &roomy(1 << 20),
            &|| false,
            Some(&mut feed),
            &mut |_: &[u8]| Ok(()),
        )
        .unwrap();
        assert_eq!(r.status.code(), Some(3));
        assert!(r.feed_error.is_some());
    }

    /// 入力を書く関数が panic しても止まらずに戻り（panic は呼び出し側に届く）、子も孫も残らない。
    #[test]
    fn a_panicking_feed_does_not_hang_or_leak() {
        let d = tempfile::tempdir().unwrap();
        let s = script(
            d.path(),
            "sleeper",
            &format!("{} & {}", sleep_mark(43), sleep_mark(44)),
        );
        let t = Instant::now();
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut feed = |_: &mut dyn std::io::Write| -> std::io::Result<()> {
                panic!("feed が落ちた");
            };
            run_binary_with(
                Path::new(SH),
                &sh(&s),
                d.path(),
                &budget(1 << 20, 60_000),
                &|| false,
                Some(&mut feed),
                Consumer::Thread(&mut |_: &[u8]| Ok(())),
                BinaryGrace {
                    kill: Duration::from_millis(250),
                },
                &signal_group,
            )
        }));
        assert!(r.is_err());
        assert!(t.elapsed() < Duration::from_secs(8), "{:?}", t.elapsed());
        assert!(gone(&sleep_mark(43)) && gone(&sleep_mark(44)));
    }

    /// 環境変数は消し、作業フォルダで動かす。ないものは起動の失敗。短い問い合わせは出力に上限がある。
    #[test]
    fn environment_is_cleared_and_cwd_is_set() {
        let d = tempfile::tempdir().unwrap();
        let s = script(d.path(), "env", "env; pwd");
        let mut out = Vec::new();
        let r = run_binary(
            Path::new(SH),
            &sh(&s),
            d.path(),
            &roomy(1 << 20),
            &|| false,
            None,
            &mut |b: &[u8]| {
                out.extend_from_slice(b);
                Ok(())
            },
        )
        .unwrap();
        assert!(r.status.success());
        let text = String::from_utf8_lossy(&out);
        assert!(
            text.contains("PATH=/usr/bin:/bin") && text.contains("LC_ALL=C"),
            "{text}"
        );
        assert!(!text.contains("HOME="), "{text}");
        let real = std::fs::canonicalize(d.path()).unwrap();
        assert!(
            text.lines()
                .any(|l| Path::new(l) == real || Path::new(l) == d.path()),
            "{text}"
        );
        let r = run_binary(
            Path::new("/nonexistent/kura-tool"),
            &[],
            Path::new("/"),
            &budget(1, 1),
            &|| false,
            None,
            &mut |_: &[u8]| Ok(()),
        );
        assert!(
            matches!(r, Err(RunError::Spawn(ref e)) if e.kind() == std::io::ErrorKind::NotFound),
            "{r:?}"
        );
        let s = script(d.path(), "hello", "printf 'hello'");
        let (o, bytes) =
            run_capped(Path::new(SH), &sh(&s), d.path(), ROOMY, 100, &|| false).unwrap();
        assert!(o.status.success());
        assert_eq!(bytes, b"hello");
        let r = run_capped(Path::new(SH), &sh(&s), d.path(), ROOMY, 3, &|| false);
        assert!(matches!(r, Err(RunError::Stopped(Stopped::OutputLimit))));
    }

    /// kura の本番のコード（kura-core・kura-mac・src-tauri の src の、テストだけのモジュールより前）は、子を起動のロック（[`spawn`]・
    /// [`status`]）を通して起動する（M11 の 3 回目の確認 W1）。`std::process::Command` を使うファイルに `.spawn()`・`.status()`・
    /// `.output()` があれば、ロックの外の起動として拒否する（このファイルの [`spawn`] の中の 1 か所を除く）。ロックがないと、同時の起動で
    /// パイプの端が子に漏れることは `tests/spawn_lock.rs` が確認する。
    #[test]
    fn production_code_spawns_through_the_lock() {
        fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    walk(&path, out);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    out.push(path);
                }
            }
        }
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut files = Vec::new();
        for dir in [
            "crates/kura-edit-contract/src",
            "crates/kura-core/src",
            "crates/kura-editor-runtime/src",
            "crates/kura-mac/src",
            "src-tauri/src",
        ] {
            walk(&root.join(dir), &mut files);
        }
        assert!(files.len() > 50, "{}", files.len());
        let mut found = Vec::new();
        let mut in_tools = 0;
        for path in &files {
            let name = path.file_name().unwrap().to_string_lossy();
            if name.ends_with("tests.rs") || name.ends_with("testing.rs") {
                continue;
            }
            let text = std::fs::read_to_string(path).unwrap();
            // テストだけのモジュール（`#[cfg(test)]` を付けた `mod … {`）より前（本番のコード）。コメントは見ない
            let mut code: Vec<&str> = Vec::new();
            let mut test_attr = false;
            for line in text.lines() {
                let l = line.trim();
                if l.starts_with("#[cfg(test)]") || l.starts_with("#[cfg(all(test") {
                    test_attr = true;
                } else if test_attr && l.contains("mod ") && l.ends_with('{') {
                    break;
                } else if !l.starts_with("#[") {
                    test_attr = false;
                }
                code.push(line.split("//").next().unwrap_or(""));
            }
            if !code.iter().any(|l| l.contains("Command")) {
                continue;
            }
            for (i, line) in code.iter().enumerate() {
                for call in [".spawn()", ".status()", ".output()"] {
                    if line.contains(call) {
                        if path.ends_with("kura-core/src/tools.rs") && call == ".spawn()" {
                            in_tools += 1;
                        } else {
                            found.push(format!("{}:{}: {}", path.display(), i + 1, line.trim()));
                        }
                    }
                }
            }
        }
        assert!(found.is_empty(), "起動のロックの外の起動: {found:#?}");
        assert_eq!(in_tools, 1, "tools.rs の起動は spawn の中の 1 か所だけ");
    }

    #[test]
    fn overrides_come_first_and_versions_parse() {
        let _guard = TEST_TOOLS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let fake = dir.path().join("kura-fake-tool");
        std::fs::write(&fake, "#!/bin/sh\necho 'kura-fake-tool 1.2.3'\n").unwrap();
        std::fs::set_permissions(&fake, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        set_overrides(BTreeMap::from([(
            "kura-fake-tool".to_string(),
            fake.clone(),
        )]));
        assert_eq!(find("kura-fake-tool"), Some(fake.clone()));
        // `inspect` はバージョンを 5 秒で打ち切る。新しく書いた実行ファイルの初回の起動は macOS の検査で負荷が高いと数秒かかる
        // （[`SH`]）ので、先に 1 回、時間を区切らずに起動しておく（2 回目からは速い）
        // （書いた直後のファイルなので、並べて走るテストの起動と重なる ETXTBSY もやり直す）
        let mut warm = spawn_retrying(
            Command::new(&fake)
                .stdin(Stdio::null())
                .stdout(Stdio::null()),
        )
        .unwrap();
        assert!(warm.wait().unwrap().success());
        let info = inspect("kura-fake-tool");
        assert_eq!(info.version.as_deref(), Some("kura-fake-tool"));
        assert!(info.overridden && !info.homebrew);
        let path = child_path();
        assert!(std::env::split_paths(&path).any(|p| p == dir.path()));
        set_overrides(BTreeMap::new());

        assert_eq!(
            parse_version("ffmpeg", "ffmpeg version 8.0.1 Copyright (c)"),
            Some("8.0.1".into())
        );
        assert_eq!(
            parse_version("deno", "deno 2.9.7 (stable, release)"),
            Some("2.9.7".into())
        );
        assert_eq!(
            parse_version("mpv", "mpv v0.40.0 Copyright"),
            Some("0.40.0".into())
        );
        assert_eq!(
            parse_version("yt-dlp", "2026.08.19"),
            Some("2026.08.19".into())
        );
        assert_eq!(parse_version("yt-dlp", " "), None);
    }
}
