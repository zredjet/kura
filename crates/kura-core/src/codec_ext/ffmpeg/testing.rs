//! テストの補助：ダミーの ffmpeg・ffprobe（sh のスクリプト。Linux でも回る）と、実物の ffmpeg を探す API。

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use super::FfmpegCodecs;
use super::env::tests::{
    DECODERS_902, DEMUXERS_902, ENCODERS_902, LAME_HELP_902, MUXERS_902, VERSION_902,
};

/// 実行できる sh のスクリプトを書き、1 回起動しておく（[`warm`]）。
pub(crate) fn script(path: &Path, body: &str) {
    write_script(path, body);
    warm(&[path]);
}

/// 実行できる sh のスクリプトを書く（起動はしない。書いたら [`warm`] を通す）。
fn write_script(path: &Path, body: &str) {
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
}

/// [`warm`] が 1 本を待つ上限（検査の待ちには十分に長く、`-version` で抜けないダミーを書いたときに止まり続けないため）。
const WARM_LIMIT: Duration = Duration::from_secs(120);

/// 書いた・書き換えたダミーのツールを 1 回ずつ起動し（並べて起動してから）、すべて終わるまで待つ（引数は `-version`。ダミーの
/// ffmpeg・ffprobe はバージョンを応答して終わり、ほかのダミーは本体を 1 回動かす）。
///
/// macOS は新しく書いた実行ファイルを初回の起動で検査し、そのあいだ子は何も出さない（ふだん 0.1 秒、負荷が高いと数秒、
/// 長いと 10 秒を超える。同じファイルの 2 回目からは 10 ms ほど）。検出の問い合わせは時間で打ち切るので（最初の
/// `-version` は 30 秒、残りは 5 秒。`env` の `FIRST_QUERY_TIMEOUT`・`QUERY_TIMEOUT`）、検査の待ちをテストの中の
/// 問い合わせに持ち込まないように、上限の大きいここで先に済ませる。
/// 起動は本番と同じ起動のロックを通し、書いた直後の ETXTBSY はやり直す（`tools::spawn_retrying`）。終わり方は見ない
/// （失敗するダミーもある）。[`WARM_LIMIT`] を過ぎても終わらなければ止めて失敗にする。
pub(crate) fn warm(paths: &[&Path]) {
    let started = Instant::now();
    let mut children: Vec<_> = paths
        .iter()
        .map(|p| {
            let child = crate::tools::spawn_retrying(
                std::process::Command::new(p)
                    .arg("-version")
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null()),
            )
            .unwrap();
            (p, child)
        })
        .collect();
    for (p, child) in &mut children {
        while child.try_wait().unwrap().is_none() {
            if started.elapsed() > WARM_LIMIT {
                let _ = child.kill();
                let _ = child.wait();
                panic!(
                    "{} が {} 秒で終わりません（`-version` で抜けないダミー？）",
                    p.display(),
                    WARM_LIMIT.as_secs()
                );
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// sh の単一引用符の中に入れる形。
pub(crate) fn sq(p: &Path) -> String {
    format!("'{}'", p.display().to_string().replace('\'', r"'\''"))
}

/// ダミーの ffmpeg・ffprobe の置き場所。
pub(crate) struct FakeTools {
    pub dir: tempfile::TempDir,
    pub ffmpeg: PathBuf,
    pub ffprobe: PathBuf,
    pub work: PathBuf,
}

impl FakeTools {
    /// 問い合わせ（`-version`・一覧・`-h encoder=`・LAME のバージョン）には 9.0.2 の出力で応答し、読み取り（`pipe:1` への WAV）は
    /// `decode_body`、書き出し（`file:` の MP3）は `encode_body`（`$out` が出力のパス）を動かすダミー。ffprobe は
    /// `probe_body` を動かす。
    pub(crate) fn new(probe_body: &str, decode_body: &str, encode_body: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        for (name, text) in [
            ("version.txt", VERSION_902),
            ("decoders.txt", DECODERS_902),
            ("encoders.txt", ENCODERS_902),
            ("demuxers.txt", DEMUXERS_902),
            ("muxers.txt", MUXERS_902),
            ("lame_help.txt", LAME_HELP_902),
        ] {
            std::fs::write(d.join(name), text).unwrap();
        }
        let ffmpeg = d.join("ffmpeg");
        let ffprobe = d.join("ffprobe");
        let q = |n: &str| sq(&d.join(n));
        write_script(
            &ffmpeg,
            &format!(
                r#"args=" $* "
case "$args" in
  *" -version "*) cat {v}; exit 0;;
  *" -decoders "*) cat {de}; exit 0;;
  *" -encoders "*) cat {en}; exit 0;;
  *" -demuxers "*) cat {dm}; exit 0;;
  *" -muxers "*) cat {mx}; exit 0;;
  *" encoder=libmp3lame "*) cat {lh}; exit 0;;
  *" -f f32le "*" pipe:1 "*) cat > /dev/null; printf 'xxLAME4.0UUU'; exit 0;;
esac
case "$args" in
  *" -f f32le "*)
    for a in "$@"; do last="$a"; done
    out="${{last#file:}}"
    {encode_body}
    ;;
  *)
    {decode_body}
    ;;
esac"#,
                v = q("version.txt"),
                de = q("decoders.txt"),
                en = q("encoders.txt"),
                dm = q("demuxers.txt"),
                mx = q("muxers.txt"),
                lh = q("lame_help.txt"),
            ),
        );
        write_script(
            &ffprobe,
            &format!(
                r#"case " $* " in
  *" -version "*) printf 'ffprobe version 9.0.2 Copyright\n'; exit 0;;
esac
{probe_body}"#
            ),
        );
        // 2 本の初回の検査を重ねて待つ
        warm(&[&ffmpeg, &ffprobe]);
        let work = d.join("work");
        Self {
            dir,
            ffmpeg,
            ffprobe,
            work,
        }
    }

    /// このダミーを検出したコーデック。
    pub(crate) fn codecs(&self) -> FfmpegCodecs {
        FfmpegCodecs::detect_at(&self.ffmpeg, &self.ffprobe, &self.work).unwrap()
    }

    /// 置き場所の中のファイル。
    pub(crate) fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }
}

/// 実物の ffmpeg・ffprobe：`KURA_FFMPEG_DIR` の場所か、Apple Silicon の Homebrew（`/opt/homebrew/bin`）。なければ `None`
/// （`KURA_FFMPEG_REQUIRED=1` なら失敗にする）。Linux の CI の古い ffmpeg（`-ch_layout` がないなど）では回さない。
pub(crate) fn real_tools() -> Option<(PathBuf, PathBuf)> {
    let dir = std::env::var_os("KURA_FFMPEG_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/opt/homebrew/bin"));
    let found = Some(dir.as_path())
        .filter(|d| d.join("ffmpeg").is_file() && d.join("ffprobe").is_file())
        .map(|d: &Path| (d.join("ffmpeg"), d.join("ffprobe")));
    if found.is_none() && std::env::var_os("KURA_FFMPEG_REQUIRED").is_some_and(|v| v == "1") {
        panic!("ffmpeg が見つかりません（KURA_FFMPEG_REQUIRED=1）");
    }
    found
}
