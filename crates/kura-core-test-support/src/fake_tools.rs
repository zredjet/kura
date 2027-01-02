//! テストの補助：ダミーの ffmpeg・ffprobe（sh のスクリプト。Linux でも回る）。

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use kura_core::codec_ext::ffmpeg::FfmpegCodecs;

const VERSION_902: &str = "ffmpeg version 9.0.2 Copyright (c) 2000-2026 the FFmpeg developers
built with Apple clang version 21.0.0 (clang-2100.3.34.2)
configuration: --prefix=/opt/homebrew/Cellar/ffmpeg/9.0.2_1 --enable-shared --enable-libopus --enable-libmp3lame
libavutil      61.  1.102 / 61.  1.102
libavcodec     63.  1.102 / 63.  1.102
libavformat    63.  1.102 / 63.  1.102
libavdevice    63.  1.102 / 63.  1.102
libavfilter    12.  1.102 / 12.  1.102
libswscale     10.  1.102 / 10.  1.102
libswresample   7.  1.102 /  7.  1.102

Exiting with exit code 0
";

const DECODERS_902: &str = "Decoders:
 V..... = Video
 A..... = Audio
 S..... = Subtitle
 .F.... = Frame-level multithreading
 ..S... = Slice-level multithreading
 ...X.. = Codec is experimental
 ....B. = Supports draw_horiz_band
 .....D = Supports direct rendering method 1
 ------
 V....D a64multi             Multicolor charset for Commodore 64 (codec a64_multi)
 A....D aac                  AAC (Advanced Audio Coding)
 A....D aac_at               aac (AudioToolbox) (codec aac)
 A....D adpcm_ms             ADPCM Microsoft
 AF...D flac                 FLAC (Free Lossless Audio Codec)
 A....D mp2float             MP2 (MPEG audio layer 2) (codec mp2)
 A....D opus                 Opus
 A....D libopus              libopus Opus (codec opus)
 A..X.D kura_test_x          experimental
 S..... ass                  ASS (Advanced SSA) subtitle

Exiting with exit code 0
";

const ENCODERS_902: &str = "Encoders:
 V..... = Video
 A..... = Audio
 ------
 A....D libmp3lame           libmp3lame MP3 (MPEG audio layer 3) (codec mp3)
 A..X.D opus                 Opus
 A....D libopus              libopus Opus (codec opus)
 A....D pcm_f32le            PCM 32-bit floating point little-endian
";

const DEMUXERS_902: &str = "Formats:
 D.. = Demuxing supported
 .E. = Muxing supported
 ..d = Is a device
 ---
 D   aac             raw ADTS AAC (Advanced Audio Coding)
 D   aiff            Audio IFF
 D d avfoundation    AVFoundation input device
 D   f32le           PCM 32-bit floating-point little-endian
 D   mov,mp4,m4a,3gp,3g2,mj2 QuickTime / MOV
 D   mp3             MP2/3 (MPEG audio layer 2/3)
 D   ogg             Ogg
 D   wav             WAV / WAVE (Waveform Audio)
";

const MUXERS_902: &str = "Formats:
 D.. = Demuxing supported
 .E. = Muxing supported
 ..d = Is a device
 ---
  E  aiff            Audio IFF
  E  mp3             MP3 (MPEG audio layer 3)
  E  ogg             Ogg
";

const LAME_HELP_902: &str = "Encoder libmp3lame [libmp3lame MP3 (MPEG audio layer 3)]:
    General capabilities: dr1 delay small
    Threading capabilities: none
    Supported sample rates: 44100 48000 32000 22050 24000 16000 11025 12000 8000
    Supported sample formats: s32p fltp s16p
    Supported channel layouts: mono stereo
libmp3lame encoder AVOptions:
  -reservoir         <boolean>    E...A...... use bit reservoir (default true)


Exiting with exit code 0
";

const WARM_LIMIT: Duration = Duration::from_secs(120);

/// 実行できる sh のスクリプトを書き、1 回起動しておく（[`warm`]）。
pub fn script(path: &Path, body: &str) {
    write_script(path, body);
    warm(&[path]);
}

fn write_script(path: &Path, body: &str) {
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, PermissionsExt::from_mode(0o755)).unwrap();
    }
}

/// 書いたダミーのツールを 1 回ずつ起動し、すべて終わるまで待つ。
pub fn warm(paths: &[&Path]) {
    let started = Instant::now();
    let mut children: Vec<_> = paths
        .iter()
        .map(|p| {
            let child = kura_core::tools::spawn_retrying(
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
pub fn sq(p: &Path) -> String {
    format!("'{}'", p.display().to_string().replace('\'', r"'\''"))
}

/// ダミーの ffmpeg・ffprobe の置き場所。
pub struct FakeTools {
    pub dir: tempfile::TempDir,
    pub ffmpeg: PathBuf,
    pub ffprobe: PathBuf,
    pub work: PathBuf,
}

impl FakeTools {
    /// 9.0.2 応答＋カスタム probe/decode/encode 本体のダミーを作る。
    pub fn new(probe_body: &str, decode_body: &str, encode_body: &str) -> Self {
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
    pub fn codecs(&self) -> FfmpegCodecs {
        FfmpegCodecs::detect_at(&self.ffmpeg, &self.ffprobe, &self.work).unwrap()
    }

    /// 置き場所の中のファイル。
    pub fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }
}
