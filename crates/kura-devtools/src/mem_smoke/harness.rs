//! メモリ見積もり煙テストの共通ハーネス（子プロセス起動・`/usr/bin/time -l` 計測・ケース実行）。

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

use kura_engine::codec::CodecSet;
use kura_engine::doc::{DecodeOptions, InputId, OutputId};
use kura_engine::render::estimate::{EstimateSpec, MemoryEstimate, Sink, Source};
use kura_engine::render::{Engine, InputValue};
use kura_engine::{Digest, Graph, NoMonitor, Value};
use kura_test_support::testfiles::{AseCel, AseFrame, AseLayer, FileGen};

use super::image_basic::{cases, heavy_image_cases, heavy_multilayer_cases, heavy_rotate_cases};
use super::image_mask_color::heavy_mask_cases;

/// 子プロセスに渡す「ケース:段」（段は `base`・`decode`・`run`）。
pub(super) const CASE_ENV: &str = "KURA_MEM_SMOKE_CASE";
/// 子プロセスに渡す入力のファイル。
pub(super) const FILE_ENV: &str = "KURA_MEM_SMOKE_FILE";
/// 描くプールのスレッドの数（見積もりの並列の数と同じ）。
pub(super) const TASKS: usize = 3;
pub(super) const MIB: u64 = 1 << 20;
/// 余裕：見積もりの 1.25 倍 ＋ 4 MiB（アロケータの断片・テストの枠組み・スレッドのスタック・タイル 1 枚ぶんの一時の領域）。
pub(super) fn bound(estimate: u64) -> u64 {
    estimate * 5 / 4 + 4 * MIB
}

/// ケース：入力のファイル（とその形式）、文書、書き出しの形式と設定。
pub(super) struct Case {
    pub(super) name: &'static str,
    pub(super) input: Input,
    pub(super) format_in: &'static str,
    pub(super) graph: fn() -> Graph,
    pub(super) format_out: &'static str,
    pub(super) opts: fn() -> serde_json::Value,
}

/// 入力のファイルの作り方。
pub(super) enum Input {
    /// 値を `format_in`・設定で書いたもの。
    Encoded {
        value: fn() -> Value,
        write_opts: fn() -> serde_json::Value,
    },
    /// そのままのバイト列（エンジンが書けない形式。aseprite）。
    Bytes(fn() -> Vec<u8>),
}

impl Input {
    pub(super) fn bytes(&self, format: &str) -> Vec<u8> {
        match self {
            Self::Encoded { value, write_opts } => {
                CodecSet::pinned()
                    .encode_bytes(&value(), format, &write_opts(), &NoMonitor)
                    .unwrap()
                    .0
            }
            Self::Bytes(make) => make(),
        }
    }
}

/// 層の多いアニメの aseprite（256² の RGBA・8 層・4 フレーム。フレーム 1 からは、層 0〜3 がフレーム 0 のセルへのリンクで、
/// 層 4〜7 は新しいセル）。セルはどれもキャンバスいっぱいの圧縮した画像。
pub(super) fn layered_aseprite() -> Vec<u8> {
    let cel = |layer: u16, kind: u16| AseCel {
        layer,
        x: 0,
        y: 0,
        opacity: 255,
        z: 0,
        kind,
        w: 256,
        h: 256,
        link: 0,
        flip: false,
    };
    FileGen::Aseprite {
        w: 256,
        h: 256,
        depth: 32,
        flags: 1,
        transparent: 0,
        palette_len: 2,
        layers: (0..8)
            .map(|_| AseLayer {
                flags: 1,
                kind: 0,
                level: 0,
                blend: 0,
                opacity: 200,
            })
            .collect(),
        frames: (0..4)
            .map(|f| AseFrame {
                duration: 100,
                cels: (0..8)
                    .map(|l| cel(l, if f > 0 && l < 4 { 1 } else { 2 }))
                    .collect(),
            })
            .collect(),
        tileset: None,
        tags: vec![],
        slices: vec![],
        seed: 4,
        opaque_palette: false,
    }
    .bytes()
    .unwrap()
}

/// 子プロセス：環境変数のケースを、段（`base` はファイルに触れる前・`decode` は形と値を読んだところ・`run` は書くまで）
/// まで回す。親のテストから起こすだけなので無視にしてある。
pub(super) fn child() {
    let (Some(spec), Some(file)) = (std::env::var(CASE_ENV).ok(), std::env::var_os(FILE_ENV))
    else {
        return;
    };
    let (name, stage) = spec.split_once(':').unwrap();
    let case = cases()
        .into_iter()
        .chain(heavy_image_cases())
        .chain(heavy_rotate_cases())
        .chain(heavy_multilayer_cases())
        .chain(heavy_mask_cases())
        .find(|c| c.name == name)
        .unwrap();
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(TASKS)
        .build()
        .unwrap();
    let engine = Engine::new().unwrap();
    let codecs = CodecSet::pinned();
    let graph = (case.graph)();
    let opts = (case.opts)();
    let path = Path::new(&file);
    pool.install(|| {
        // 基準はファイルに触れる前まで（形を読むのに全体を読む形式（aseprite）の部分も、読む段に入れる）
        if stage == "base" {
            return;
        }
        let decode = DecodeOptions::default();
        let (shape, _) = codecs
            .shape_path(path, case.format_in, &decode, engine.limits())
            .unwrap();
        let plan = engine
            .compile(&graph, &BTreeMap::from([(InputId(0), shape)]))
            .unwrap();
        let (value, _) = codecs
            .decode_path(path, case.format_in, &decode, engine.limits(), &NoMonitor)
            .unwrap();
        if stage == "decode" {
            return;
        }
        let inputs = BTreeMap::from([(
            InputId(0),
            InputValue {
                value,
                source: Digest::default(),
            },
        )]);
        let rendered = engine.render(&plan, &inputs, &NoMonitor).unwrap();
        let (bytes, _) = codecs
            .encode_bytes(
                &rendered.outputs[0].value,
                case.format_out,
                &opts,
                &NoMonitor,
            )
            .unwrap();
        assert!(!bytes.is_empty());
    });
}

/// 子プロセスを `/usr/bin/time -l` で起こす形。アプリと同じ libmalloc の設定（Info.plist の `LSEnvironment`。ADR-183）にする。
pub(super) fn time_l() -> Command {
    let mut cmd = Command::new("/usr/bin/time");
    cmd.arg("-l").env(kura_mac::SPACE_EFFICIENT_ENV, "1");
    cmd
}

/// 子プロセスのピーク（バイト）。`/usr/bin/time -l` が使えなければ（ない・peak memory footprint を出さない）None。
pub(super) fn peak(case: &Case, file: &Path, stage: &str) -> Option<u64> {
    let exe = std::env::current_exe().unwrap();
    let out = time_l()
        .arg(exe)
        .args([
            "--exact",
            "mem_smoke::tests::child",
            "--ignored",
            "--nocapture",
            "--test-threads=1",
            "-q",
        ])
        .env(CASE_ENV, format!("{}:{stage}", case.name))
        .env(FILE_ENV, file)
        .output()
        .ok()?;
    let stderr = String::from_utf8_lossy(&out.stderr);
    let footprint = stderr
        .lines()
        .find(|l| l.contains("peak memory footprint"))
        .and_then(|l| l.split_whitespace().next())
        .and_then(|n| n.parse().ok())?;
    assert!(out.status.success(), "{}（{stage}）: {stderr}", case.name);
    Some(footprint)
}

/// 親が求める見積もり（子と同じ文書・入力の形・読み方（ファイルの長さを含む）・書き方・並列の数。`render` は出力の
/// ダイジェストを取る）。
pub(super) fn estimate(case: &Case, file: &Path) -> MemoryEstimate {
    let engine = Engine::new().unwrap();
    let codecs = CodecSet::pinned();
    let (shape, _) = codecs
        .shape_path(
            file,
            case.format_in,
            &DecodeOptions::default(),
            engine.limits(),
        )
        .unwrap();
    let plan = engine
        .compile(&(case.graph)(), &BTreeMap::from([(InputId(0), shape)]))
        .unwrap();
    let opts = (case.opts)();
    let len = std::fs::metadata(file).unwrap().len();
    let spec = EstimateSpec::new(TASKS as u64)
        .digests(true)
        .input(
            InputId(0),
            Source::Decode {
                codecs: &codecs,
                format: case.format_in,
            },
        )
        .input_len(InputId(0), len)
        .output(
            OutputId(0),
            Sink::Encode {
                codecs: &codecs,
                format: case.format_out,
                opts: &opts,
            },
        );
    engine.estimate(&plan, &spec, None).unwrap()
}

pub(super) fn mib(bytes: u64) -> f64 {
    bytes as f64 / MIB as f64
}

pub(super) fn run_peak_cases(list: &[Case]) {
    let dir = tempfile::tempdir().unwrap();
    for case in list {
        let file = dir.path().join(format!("{}.{}", case.name, case.format_in));
        std::fs::write(&file, case.input.bytes(case.format_in)).unwrap();
        let est = estimate(case, &file);
        let (Some(base), Some(decode), Some(run)) = (
            peak(case, &file, "base"),
            peak(case, &file, "decode"),
            peak(case, &file, "run"),
        ) else {
            eprintln!("/usr/bin/time -l が使えないので、メモリの煙のテストを見送ります");
            return;
        };
        let (decoded, used) = (decode.saturating_sub(base), run.saturating_sub(base));
        eprintln!(
            "{}: 読む {:.1} MiB（見積もり {:.1}）・通し {:.1} MiB（見積もり {:.1}：描く {:.1}・書く {:.1}・持ち越し \
             {:.1}＋{:.1}）・基準 {:.1} MiB",
            case.name,
            mib(decoded),
            mib(est.decode),
            mib(used),
            mib(est.peak),
            mib(est.render),
            mib(est.encode),
            mib(est.carried_decode),
            mib(est.carried_render),
            mib(base),
        );
        assert!(
            decoded <= bound(est.decode),
            "{}: 読む段の実測 {decoded} バイト > 見積もり {} × 1.25 ＋ 4 MiB",
            case.name,
            est.decode
        );
        assert!(
            used <= bound(est.peak),
            "{}: 通しの実測 {used} バイト > 見積もり {} × 1.25 ＋ 4 MiB",
            case.name,
            est.peak
        );
    }
}
