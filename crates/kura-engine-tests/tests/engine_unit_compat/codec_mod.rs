//! `codec/mod.rs` のブラックボックス単体テスト（ADR-297）。
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use kura_engine::codec::*;
use kura_engine::digest::Hasher;
use kura_engine::doc::DecodeOptions;
use kura_engine::error::EngineError;
use kura_engine::limits::Limits;
use kura_engine::monitor::{Monitor, NoMonitor};
use kura_engine::op::ParamSchema;
use kura_engine::shape::{Dim, Shape};
use kura_engine::value::Value;
use std::io::Cursor;
use std::path::Path;
use std::sync::Arc;

use kura_engine::testgen::InputGen;
use kura_engine::value::{Audio, AudioMeta};
use kura_test_support::testfiles::FileGen;
use serde_json::json;

/// 作業領域の見積もりの倍率（§12。values 調査の実測と §9 の記述から置いたもの）。既定は値の 1 倍。
#[test]
fn work_bytes_follow_the_measured_multipliers() {
    use kura_engine::codec::platform::PlatformImageDecoder;
    use kura_engine::value::PixelFormat;
    use kura_test_support::testing::platform::{FakeImage, FakeImageBackend};
    let set = CodecSet::pinned();
    let image = |fmt| Shape::Image {
        w: Dim::Exact(600),
        h: Dim::Exact(400),
        fmt,
    };
    let rgb = image(PixelFormat::Rgb8);
    let v = 600 * 400 * 3;
    let audio = Shape::Audio {
        rate: 44_100,
        channels: 2,
        frames: Dim::Exact(1_000),
    };
    // 読み：JPEG は 3 倍（プログレッシブを見込む）、PNG・WAV は既定の 1 倍
    assert_eq!(set.decode_work_bytes("jpeg", &rgb), 3 * v);
    assert_eq!(set.decode_work_bytes("png", &rgb), v);
    assert_eq!(set.decode_work_bytes("wav", &audio), 8_000);
    assert_eq!(set.decode_work_bytes("ない形式", &rgb), 0);
    // ImageIO は 2 倍（値を含めて約 3 倍）
    let px = InputGen::Noise {
        w: 2,
        h: 2,
        fmt: PixelFormat::Rgb8,
        seed: 1,
    }
    .generate()
    .unwrap();
    let Value::Image(img) = px else { panic!() };
    let mut with_platform = CodecSet::pinned();
    with_platform
        .add_decoder(Arc::new(PlatformImageDecoder::new(FakeImageBackend::new(
            FakeImage::still(&img.px, platform::PlatformAlpha::None),
        ))))
        .unwrap();
    assert_eq!(with_platform.decode_work_bytes("heic", &rgb), 2 * v);
    // 書き：PNG は行のバンドずつストリーミングで書くので、値の大きさによらず幅に比例する範囲だけ（M16 段 7）。APNG は 1 フレームぶん
    for c in ["fast", "balanced", "high"] {
        let o = json!({ "compression": c });
        let level = match c {
            "fast" => kura_engine::codec::zlib::Level::Fast,
            "high" => kura_engine::codec::zlib::Level::High,
            _ => kura_engine::codec::zlib::Level::Balanced,
        };
        assert_eq!(
            set.encode_work_bytes("png", &rgb, &o),
            png_write::work_bytes(level, 600, 400, 3)
        );
    }
    // 高さによらず上限で止まる（ストリーミングで書く）
    let tall = |h| Shape::Image {
        w: Dim::Exact(600),
        h: Dim::Exact(h),
        fmt: PixelFormat::Rgb8,
    };
    assert_eq!(
        set.encode_work_bytes("png", &tall(40_000), &json!({})),
        set.encode_work_bytes("png", &tall(400_000), &json!({}))
    );
    assert!(set.encode_work_bytes("png", &tall(40_000), &json!({})) < 12 << 20);
    let apng = Shape::Frames {
        count: Dim::Exact(10),
        w: Dim::Exact(600),
        h: Dim::Exact(400),
        fmt: PixelFormat::Rgb8,
        full: kura_engine::shape::Fullness::Full,
    };
    assert_eq!(
        set.encode_work_bytes("png", &apng, &json!({})),
        set.encode_work_bytes("png", &rgb, &json!({}))
    );
    // JPEG：画素あたり 行 3 ＋ 書いた列 6（プログレッシブはさらに 9）。透明を持ちうる形式は RGBA8 の行
    let px = 600 * 400;
    assert_eq!(set.encode_work_bytes("jpeg", &rgb, &json!({})), 9 * px);
    assert_eq!(
        set.encode_work_bytes("jpeg", &rgb, &json!({ "progressive": true })),
        18 * px
    );
    assert_eq!(
        set.encode_work_bytes("jpeg", &image(PixelFormat::Gray8), &json!({})),
        3 * px
    );
    assert_eq!(
        set.encode_work_bytes("jpeg", &image(PixelFormat::Indexed8), &json!({})),
        10 * px
    );
    // Vorbis は 1.8 倍（値を含めて 2.8 倍）＋ 値によらない 8 MiB、WAV は既定の 1 倍
    assert_eq!(
        set.encode_work_bytes("ogg", &audio, &json!({})),
        14_400 + (8 << 20)
    );
    assert_eq!(set.encode_work_bytes("wav", &audio, &json!({})), 8_000);
    // アンカー：読み直す値の 1 倍（値を含めて 2 倍）と、PNG（fast）の作業領域の大きいほう
    let png_fast = set.encode_work_bytes("png", &rgb, &json!({ "compression": "fast" }));
    assert_eq!(anchor::work_bytes(&rgb), v.max(png_fast));
    assert_eq!(anchor::work_bytes(&audio), 8_000);
    assert_eq!(anchor::work_bytes(&apng), (10 * v).max(png_fast));
    let short = Shape::Frames {
        count: Dim::Exact(2),
        w: Dim::Exact(600),
        h: Dim::Exact(400),
        fmt: PixelFormat::Rgb8,
        full: kura_engine::shape::Fullness::Full,
    };
    assert_eq!(anchor::work_bytes(&short), (2 * v).max(png_fast));
}

/// 書き出しの設定は厳しく確認する（未知のキー・型の違い・範囲の外はエラー）。正規の形に変換してから確認するので、24.0 は 24 と同じ。
#[test]
fn encoder_options_are_validated_and_canonicalized() {
    let set = CodecSet::pinned();
    let img = (InputGen::Noise {
        w: 4,
        h: 4,
        fmt: kura_engine::value::PixelFormat::Rgb8,
        seed: 1,
    })
    .generate()
    .unwrap();
    let snd = (InputGen::AudioNoise {
        rate: 8_000,
        channels: 1,
        frames: 10,
        seed: 1,
    })
    .generate()
    .unwrap();
    for bad in [
        json!({ "compression": "best" }),
        json!({ "compresion": "fast" }),
        json!({ "compression": 3 }),
        json!(["fast"]),
    ] {
        assert!(
            matches!(
                set.encode_bytes(&img, "png", &bad, &NoMonitor),
                Err(EngineError::Invalid(_))
            ),
            "{bad}"
        );
    }
    for bad in [
        json!({ "bits": "24" }),
        json!({ "bits": 12 }),
        json!({ "float": "true" }),
        json!({ "bitz": 24 }),
    ] {
        assert!(
            matches!(
                set.encode_bytes(&snd, "wav", &bad, &NoMonitor),
                Err(EngineError::Invalid(_))
            ),
            "{bad}"
        );
    }
    let (a, sa) = set
        .encode_bytes(&snd, "wav", &json!({ "bits": 24.0 }), &NoMonitor)
        .unwrap();
    let (b, sb) = set
        .encode_bytes(&snd, "wav", &json!({ "bits": 24 }), &NoMonitor)
        .unwrap();
    assert_eq!((a, sa.options), (b, sb.options));
}

/// 固定のデコーダが扱えないと応答した変種（IMA ADPCM の WAV など）は、次の段のデコーダへ回す。
#[test]
fn unsupported_variants_fall_through_to_the_next_tier() {
    struct Fake;
    impl Decoder for Fake {
        fn id(&self) -> &'static str {
            "fake-platform/1"
        }
        fn tier(&self) -> Tier {
            Tier::Platform
        }
        fn can_decode(&self, format: &str) -> bool {
            format == "wav"
        }
        fn shape(
            &self,
            _: &mut dyn ReadSeek,
            _: &str,
            _: &DecodeOptions,
            _: &Limits,
        ) -> Result<Shape, EngineError> {
            Ok(Shape::Audio {
                rate: 8_000,
                channels: 1,
                frames: Dim::Exact(1),
            })
        }
        fn decode(
            &self,
            _: &mut dyn ReadSeek,
            _: &str,
            _: &DecodeOptions,
            _: &Limits,
            _: &dyn Monitor,
        ) -> Result<Value, EngineError> {
            Ok(Value::Audio(Arc::new(Audio::new(
                8_000,
                vec![Arc::new(vec![0.0])],
                AudioMeta::default(),
            )?)))
        }
    }
    let adpcm = FileGen::Wav {
        tag: 0x11,
        bits: 16,
        channels: 1,
        rate: 8_000,
        frames: 4,
        extensible: false,
        smpl: None,
        cues: vec![],
        labels: vec![],
        info: vec![],
        unknown_size: false,
        seed: 1,
    }
    .bytes()
    .unwrap();
    let pinned = CodecSet::pinned();
    assert!(matches!(
        pinned.decode(
            &mut Cursor::new(adpcm.clone()),
            "wav",
            &DecodeOptions::default(),
            &Limits::default(),
            &NoMonitor
        ),
        Err(EngineError::Unsupported(_))
    ));
    let mut set = CodecSet::pinned();
    set.add_decoder(Arc::new(Fake)).unwrap();
    let (_, stamp) = set
        .decode(
            &mut Cursor::new(adpcm),
            "wav",
            &DecodeOptions::default(),
            &Limits::default(),
            &NoMonitor,
        )
        .unwrap();
    assert_eq!(
        (stamp.codec.as_str(), stamp.tier),
        ("fake-platform/1", Tier::Platform)
    );
    // ふつうの WAV は固定のデコーダが読む
    let pcm = FileGen::Wav {
        tag: 1,
        bits: 16,
        channels: 1,
        rate: 8_000,
        frames: 4,
        extensible: false,
        smpl: None,
        cues: vec![],
        labels: vec![],
        info: vec![],
        unknown_size: false,
        seed: 1,
    }
    .bytes()
    .unwrap();
    let (_, stamp) = set
        .decode(
            &mut Cursor::new(pcm),
            "wav",
            &DecodeOptions::default(),
            &Limits::default(),
            &NoMonitor,
        )
        .unwrap();
    assert_eq!(stamp.tier, Tier::Pinned);
}

/// 形は読めても内容で扱えないと分かった（`decode` が `Unsupported`）ときも、次の段へ回す。
/// 旧バージョンのデコーダはふつうの読み取りでは選ばれず、記録した識別子でだけ選べる。
#[test]
fn decode_stage_unsupported_falls_through_and_legacy_is_only_by_id() {
    struct Picky(&'static str, Tier, bool);
    impl Decoder for Picky {
        fn id(&self) -> &'static str {
            self.0
        }
        fn tier(&self) -> Tier {
            self.1
        }
        fn can_decode(&self, format: &str) -> bool {
            format == "raw"
        }
        fn shape(
            &self,
            _: &mut dyn ReadSeek,
            _: &str,
            _: &DecodeOptions,
            _: &Limits,
        ) -> Result<Shape, EngineError> {
            Ok(Shape::Audio {
                rate: 8_000,
                channels: 1,
                frames: Dim::Exact(1),
            })
        }
        fn decode(
            &self,
            _: &mut dyn ReadSeek,
            _: &str,
            _: &DecodeOptions,
            _: &Limits,
            _: &dyn Monitor,
        ) -> Result<Value, EngineError> {
            if !self.2 {
                return Err(EngineError::Unsupported("この変種は読めません".into()));
            }
            Ok(Value::Audio(Arc::new(Audio::new(
                8_000,
                vec![Arc::new(vec![0.0])],
                AudioMeta::default(),
            )?)))
        }
    }
    let mut set = CodecSet::default();
    set.add_decoder(Arc::new(Picky("pinned-dec/2", Tier::Pinned, false)))
        .unwrap();
    set.add_decoder(Arc::new(Picky("platform-dec/1", Tier::Platform, true)))
        .unwrap();
    set.add_legacy_decoder(Arc::new(Picky("pinned-dec/1", Tier::Pinned, true)))
        .unwrap();
    let read = |set: &CodecSet, id: Option<&str>| {
        let mut src = Cursor::new(vec![0u8; 4]);
        let opts = DecodeOptions::default();
        let limits = Limits::default();
        match id {
            Some(id) => set.decode_with(id, &mut src, "raw", &opts, &limits, &NoMonitor),
            None => set.decode(&mut src, "raw", &opts, &limits, &NoMonitor),
        }
    };
    assert_eq!(read(&set, None).unwrap().1.codec, "platform-dec/1");
    assert_eq!(
        read(&set, Some("pinned-dec/1")).unwrap().1.codec,
        "pinned-dec/1"
    );
    assert!(matches!(
        read(&set, Some("pinned-dec/2")),
        Err(EngineError::Unsupported(_))
    ));
    assert!(matches!(
        read(&set, Some("missing-dec/1")),
        Err(EngineError::Unsupported(_))
    ));
    assert!(set.decoder_by_id("pinned-dec/1").is_some());
    let pinned = CodecSet::pinned();
    assert!(pinned.decoder_by_id("png-rs-dec/1").is_some());
    assert!(pinned.encoder_by_id("png-kura-enc/1").is_some());
    assert!(pinned.decoder_by_id("png-kura-enc/1").is_none());
}

/// 退いたエンコーダは固定のセットになく、同じ形式を書く今のライターがある（GC は値で照合し、バージョンに戻すはそのライターで書く）。
#[test]
fn retired_encoders_are_gone_and_have_successors() {
    let pinned = CodecSet::pinned();
    for id in RETIRED_ENCODERS {
        assert!(pinned.encoder_by_id(id).is_none(), "{id}");
        assert!(pinned.is_retired_encoder(id), "{id}");
    }
    let shape = Shape::Image {
        w: Dim::Exact(1),
        h: Dim::Exact(1),
        fmt: kura_engine::value::PixelFormat::Rgba8,
    };
    assert!(
        pinned
            .encoder("png", &shape)
            .is_some_and(|e| e.id() == "png-kura-enc/1")
    );
    assert!(
        pinned
            .encoder("gif", &shape)
            .is_some_and(|e| e.id() == "gif-kura-enc/1")
    );
    // この組にないだけのライターは退いたものではない
    assert!(!pinned.is_retired_encoder("gone-png-enc/9"));
    assert!(!pinned.is_retired_encoder("png-kura-enc/1"));
}

/// 中止を見る形のリーダー（`shape_path_monitored`）は、デコーダの `shape_file_monitored` に監視を渡す（別のプロセスで
/// 読むデコーダが、中止で子を止められるように）。監視のない `shape_path` は止めない。
#[test]
fn shape_path_monitored_passes_the_monitor() {
    struct Watching;
    impl Decoder for Watching {
        fn id(&self) -> &'static str {
            "watching-dec/1"
        }
        fn tier(&self) -> Tier {
            Tier::External
        }
        fn reproducible(&self) -> bool {
            false
        }
        fn can_decode(&self, format: &str) -> bool {
            format == "raw"
        }
        fn shape(
            &self,
            _: &mut dyn ReadSeek,
            _: &str,
            _: &DecodeOptions,
            _: &Limits,
        ) -> Result<Shape, EngineError> {
            Ok(Shape::Audio {
                rate: 8_000,
                channels: 1,
                frames: Dim::Exact(1),
            })
        }
        fn shape_file_monitored(
            &self,
            path: &Path,
            format: &str,
            opts: &DecodeOptions,
            limits: &Limits,
            mon: &dyn Monitor,
        ) -> Result<Shape, EngineError> {
            if mon.canceled() {
                return Err(EngineError::Canceled);
            }
            self.shape_file(path, format, opts, limits)
        }
        fn shape_file(
            &self,
            _: &Path,
            format: &str,
            opts: &DecodeOptions,
            limits: &Limits,
        ) -> Result<Shape, EngineError> {
            self.shape(&mut Cursor::new(Vec::new()), format, opts, limits)
        }
        fn decode(
            &self,
            _: &mut dyn ReadSeek,
            _: &str,
            _: &DecodeOptions,
            _: &Limits,
            _: &dyn Monitor,
        ) -> Result<Value, EngineError> {
            Err(EngineError::Unsupported("読まない".into()))
        }
    }
    let mut set = CodecSet::default();
    set.add_decoder(Arc::new(Watching)).unwrap();
    let canceled = kura_engine::monitor::CancelFlag::default();
    canceled.cancel();
    let path = Path::new("/nonexistent/a.raw");
    let (opts, limits) = (DecodeOptions::default(), Limits::default());
    assert!(matches!(
        set.shape_path_monitored(path, "raw", &opts, &limits, &canceled),
        Err(EngineError::Canceled)
    ));
    let (shape, id) = set
        .shape_path_monitored(path, "raw", &opts, &limits, &NoMonitor)
        .unwrap();
    assert_eq!(id, "watching-dec/1");
    assert_eq!(
        set.shape_path(path, "raw", &opts, &limits).unwrap().0,
        shape
    );
}

/// パスで読む API：`decode_path`・`shape_path`・`decode_with_path` はデコーダの `*_file` を呼ぶ。既定の実装はリーダーの API と
/// 同じ値を読み、上書きしたデコーダにはパスがそのまま渡る。
#[test]
fn path_routes_call_the_file_methods() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let path = kura_engine_tests::engine_root().join("fixtures/psd-gray8.sips.png");
    let set = CodecSet::pinned();
    let opts = DecodeOptions::default();
    let limits = Limits::default();
    let bytes = std::fs::read(&path).unwrap();
    let (v1, s1) = set
        .decode(
            &mut Cursor::new(bytes.clone()),
            "png",
            &opts,
            &limits,
            &NoMonitor,
        )
        .unwrap();
    let (v2, s2) = set
        .decode_path(&path, "png", &opts, &limits, &NoMonitor)
        .unwrap();
    assert_eq!((v1, &s1), (v2, &s2));
    let (v3, s3) = set
        .decode_with_path(&s1.codec, &path, "png", &opts, &limits, &NoMonitor)
        .unwrap();
    assert_eq!(s3, s1);
    let (shape, id) = set.shape_path(&path, "png", &opts, &limits).unwrap();
    assert_eq!(
        set.shape_path_first(&path, "png", &opts, &limits, &NoMonitor)
            .unwrap(),
        (shape, id),
        "最初の段で読めれば同じ"
    );
    // 最初の段が読めなくても後ろの段へ回さない（`shape_path` は回す）。読む段がなければ `Unsupported`
    let fake = |id, input| {
        kura_test_support::testing::platform::FakePlatformDecoder::new(id, &["fake"], input)
    };
    let input = kura_engine::testgen::InputGen::AudioNoise {
        rate: 8_000,
        channels: 1,
        frames: 10,
        seed: 1,
    };
    let mut two = CodecSet::default();
    two.add_decoder(Arc::new(fake("first-dec/1", input.clone()).failing(
        kura_test_support::testing::platform::FakeFailure::Unsupported,
    )))
    .unwrap();
    two.add_decoder(Arc::new(
        fake("second-dec/1", input).with_tier(Tier::External),
    ))
    .unwrap();
    for format in ["fake", "no-such-format"] {
        assert!(matches!(
            two.shape_path_first(&path, format, &opts, &limits, &NoMonitor),
            Err(EngineError::Unsupported(_))
        ));
    }
    assert_eq!(
        two.shape_path(&path, "fake", &opts, &limits).unwrap().1,
        "second-dec/1"
    );
    assert!(shape.admits(&v3.shape()));
    assert_eq!(
        set.shape(&mut Cursor::new(bytes), "png", &opts, &limits)
            .unwrap(),
        (shape, id)
    );

    /// 外部のツールのように、パスを直接受け取るデコーダ（リーダーの API は使わない）。
    struct ByPath {
        seen: std::sync::Mutex<Vec<std::path::PathBuf>>,
        reader_calls: AtomicUsize,
    }
    impl Decoder for ByPath {
        fn id(&self) -> &'static str {
            "by-path-dec/1"
        }
        fn tier(&self) -> Tier {
            Tier::External
        }
        fn can_decode(&self, format: &str) -> bool {
            format == "opus"
        }
        fn shape(
            &self,
            _: &mut dyn ReadSeek,
            _: &str,
            _: &DecodeOptions,
            _: &Limits,
        ) -> Result<Shape, EngineError> {
            self.reader_calls.fetch_add(1, Ordering::SeqCst);
            Err(EngineError::Internal("リーダーでは読まない".into()))
        }
        fn decode(
            &self,
            _: &mut dyn ReadSeek,
            _: &str,
            _: &DecodeOptions,
            _: &Limits,
            _: &dyn Monitor,
        ) -> Result<Value, EngineError> {
            self.reader_calls.fetch_add(1, Ordering::SeqCst);
            Err(EngineError::Internal("リーダーでは読まない".into()))
        }
        fn shape_file(
            &self,
            path: &Path,
            _: &str,
            _: &DecodeOptions,
            _: &Limits,
        ) -> Result<Shape, EngineError> {
            self.seen.lock().unwrap().push(path.to_path_buf());
            Ok(Shape::Audio {
                rate: 48_000,
                channels: 1,
                frames: Dim::Exact(2),
            })
        }
        fn decode_file(
            &self,
            path: &Path,
            _: &str,
            _: &DecodeOptions,
            _: &Limits,
            _: &dyn Monitor,
        ) -> Result<Value, EngineError> {
            self.seen.lock().unwrap().push(path.to_path_buf());
            Ok(Value::Audio(Arc::new(Audio::new(
                48_000,
                vec![Arc::new(vec![0.5, -0.5])],
                AudioMeta::default(),
            )?)))
        }
        fn env(&self) -> Option<CodecEnv> {
            Some(CodecEnv::new("ffmpeg", "9.0.2").with("codec", "libopus"))
        }
    }
    let d = Arc::new(ByPath {
        seen: std::sync::Mutex::new(Vec::new()),
        reader_calls: AtomicUsize::new(0),
    });
    let mut set = CodecSet::pinned();
    set.add_decoder(d.clone()).unwrap();
    let missing = std::path::Path::new("/nonexistent/kura/a.opus");
    let (_, stamp) = set
        .decode_path(missing, "opus", &opts, &limits, &NoMonitor)
        .unwrap();
    assert_eq!(
        (stamp.codec.as_str(), stamp.tier, stamp.reproducible),
        ("by-path-dec/1", Tier::External, false)
    );
    assert_eq!(
        stamp.env.as_ref().and_then(|e| e.components.get("codec")),
        Some(&"libopus".to_string())
    );
    set.decode_with_path("by-path-dec/1", missing, "opus", &opts, &limits, &NoMonitor)
        .unwrap();
    set.shape_path(missing, "opus", &opts, &limits).unwrap();
    assert_eq!(d.reader_calls.load(Ordering::SeqCst), 0);
    assert!(d.seen.lock().unwrap().iter().all(|p| p == missing));
    assert_eq!(d.seen.lock().unwrap().len(), 5);
    // 既定の実装（固定の段）は、ないファイルを入出力のエラーにする
    assert!(matches!(
        CodecSet::pinned().decode_path(missing, "png", &opts, &limits, &NoMonitor),
        Err(EngineError::Io(_))
    ));
}

/// 記録の JSON：固定の段の読み取りの記録は段 9 より前と同じ形（env なし）で、読み戻せる。Platform の記録は env を持ち、
/// 未知の項目は拒否する。書き出しの記録は、固定の段なら reproducible・env を書かない。
#[test]
fn stamps_keep_their_json_shape_and_read_back() {
    let set = CodecSet::pinned();
    let bytes = std::fs::read(kura_engine_tests::engine_root().join("fixtures/psd-gray8.sips.png"))
        .unwrap();
    let (v, stamp) = set
        .decode(
            &mut Cursor::new(bytes),
            "png",
            &DecodeOptions::default(),
            &Limits::default(),
            &NoMonitor,
        )
        .unwrap();
    let json = serde_json::to_value(&stamp).unwrap();
    let keys: Vec<&String> = json.as_object().unwrap().keys().collect();
    assert_eq!(keys, ["codec", "reproducible", "tier", "valueDigest"]);
    let back: DecodeStamp = serde_json::from_value(json.clone()).unwrap();
    assert_eq!(back, stamp);
    let platform = DecodeStamp {
        codec: "imageio-dec/1".into(),
        tier: Tier::Platform,
        reproducible: false,
        value_digest: stamp.value_digest,
        env: Some(
            CodecEnv::new("macOS", "26.7 (25G229)")
                .with("imageio", "2784.6.4")
                .with("build", "25G229"),
        ),
    };
    let text = String::from_utf8(kura_engine::digest::canonical(&platform).unwrap()).unwrap();
    assert!(text.contains(
        r#""env":{"components":{"build":"25G229","imageio":"2784.6.4"},"tool":"macOS","version":"26.7 (25G229)"}"#
    ));
    assert_eq!(
        serde_json::from_str::<DecodeStamp>(&text).unwrap(),
        platform
    );
    let mut extra = json;
    extra["format"] = serde_json::json!("png");
    assert!(serde_json::from_value::<DecodeStamp>(extra).is_err());
    // 書き出しの記録：固定の段は段 8 までと同じ JSON（項目・並び・値の書き方）で、読み戻せる
    let (_, enc) = set
        .encode_bytes(&v, "png", &serde_json::json!({}), &NoMonitor)
        .unwrap();
    assert!(enc.reproducible && enc.env.is_none());
    let json = serde_json::to_value(&enc).unwrap();
    assert!(json.get("reproducible").is_none() && json.get("env").is_none());
    let stage8 = format!(
        r#"{{"codec":"png-kura-enc/1","tier":"pinned","format":"png","options":{{}},"bytes":{},"fileDigest":"{}"}}"#,
        enc.bytes, enc.file_digest
    );
    assert_eq!(serde_json::to_string(&enc).unwrap(), stage8);
    assert_eq!(
        String::from_utf8(kura_engine::digest::canonical(&enc).unwrap()).unwrap(),
        format!(
            r#"{{"bytes":{},"codec":"png-kura-enc/1","fileDigest":"{}","format":"png","options":{{}},"tier":"pinned"}}"#,
            enc.bytes, enc.file_digest
        )
    );
    // 段 8 までの記録（reproducible・env を書いていない）は、再現できる・環境なしとして読む
    let back: EncodedStamp = serde_json::from_str(&stage8).unwrap();
    assert_eq!(back, enc);
    assert!(back.reproducible && back.env.is_none());
    // Platform の書き出しの記録は reproducible: false と env を書き、読み戻せる
    let platform = EncodedStamp {
        codec: "aac-audiotoolbox-enc/1".into(),
        tier: Tier::Platform,
        format: "m4a".into(),
        options: serde_json::json!({ "bitrate": 256, "mode": "vbrConstrained" }),
        bytes: 1234,
        file_digest: enc.file_digest,
        reproducible: false,
        env: Some(CodecEnv::new("macOS", "26.7 (25G229)").with("audiotoolbox", "1.0")),
    };
    let text = String::from_utf8(kura_engine::digest::canonical(&platform).unwrap()).unwrap();
    assert!(text.contains(
        r#""env":{"components":{"audiotoolbox":"1.0"},"tool":"macOS","version":"26.7 (25G229)"}"#
    ));
    assert!(text.contains(r#""reproducible":false"#));
    assert_eq!(
        serde_json::from_str::<EncodedStamp>(&text).unwrap(),
        platform
    );
    // 未知の項目・足りない項目は拒否する
    let mut extra = json.clone();
    extra["valueDigest"] = serde_json::json!(enc.file_digest);
    assert!(serde_json::from_value::<EncodedStamp>(extra).is_err());
    let mut missing = json;
    missing.as_object_mut().unwrap().remove("format");
    assert!(serde_json::from_value::<EncodedStamp>(missing).is_err());
}

/// 識別子でライターを選んで書く：能力の表の `WriteCap.codec` をそのまま渡せ、段の順の先頭でないライターでも書ける。設定の
/// 確認方法（正規の形・未知のキー）・panic の受け止め・記録は `encode_bytes` と同じ。ない・その形を書けない識別子は
/// `Unsupported`（別のライターへ回さない）。
#[test]
fn encode_bytes_with_picks_the_writer_by_id() {
    use kura_engine::codec::platform::aac::PlatformAacEncoder;
    use kura_test_support::testing::platform::FakeAacBackend;
    /// 書くときに panic するダミーのライター（第三者のコードの異常を再現する）。
    struct Panicky;
    impl Encoder for Panicky {
        fn id(&self) -> &'static str {
            "panicky-enc/1"
        }
        fn tier(&self) -> Tier {
            Tier::External
        }
        fn reproducible(&self) -> bool {
            false
        }
        fn can_encode(&self, format: &str, shape: &Shape) -> bool {
            format == "m4a" && shape.kind() == kura_engine::shape::ValueKind::Audio
        }
        fn options(&self, _: &str) -> ParamSchema {
            ParamSchema::default()
        }
        fn caps(&self, _: &str, _: &serde_json::Value) -> MetaCaps {
            formats::NONE
        }
        fn encode(
            &self,
            _: &Value,
            _: &str,
            _: &serde_json::Value,
            _: &mut dyn std::io::Write,
            _: &dyn Monitor,
        ) -> Result<u64, EngineError> {
            panic!("ダミーのライターの異常");
        }
    }
    let aac = FakeAacBackend::new();
    let aac_opens = aac.counters();
    let mut alac = FakeAacBackend::new();
    alac.id = "fake-alac-enc/1";
    alac.bitrates = vec![64, 128];
    alac.env = Some(CodecEnv::new("fake", "2.0").with("codec", "alac"));
    let alac_last = alac.last_settings();
    let mut set = CodecSet::pinned();
    set.add_encoder(Arc::new(PlatformAacEncoder::new(aac)))
        .unwrap();
    set.add_encoder(Arc::new(PlatformAacEncoder::new(alac)))
        .unwrap();
    set.add_encoder(Arc::new(Panicky)).unwrap();
    let v = Value::Audio(Arc::new(
        Audio::new(
            48_000,
            vec![Arc::new(vec![0.1; 100]), Arc::new(vec![-0.2; 100])],
            AudioMeta::default(),
        )
        .unwrap(),
    ));
    let caps = set.format_caps("m4a").unwrap();
    assert_eq!(
        caps.write.iter().map(|w| w.codec).collect::<Vec<_>>(),
        ["fake-aac-enc/1", "fake-alac-enc/1", "panicky-enc/1"]
    );
    // 既定（encode_bytes）は段の順の先頭
    let (_, s) = set.encode_bytes(&v, "m4a", &json!({}), &NoMonitor).unwrap();
    assert_eq!(s.codec, "fake-aac-enc/1");
    assert_eq!(aac_opens.opens.load(std::sync::atomic::Ordering::SeqCst), 1);
    // 能力の表の識別子をそのまま渡す：記録はそのライターのもの
    for w in caps.write.iter().filter(|w| w.codec != "panicky-enc/1") {
        let (bytes, s) = set
            .encode_bytes_with(w.codec, &v, "m4a", &json!({}), &NoMonitor)
            .unwrap();
        assert_eq!(
            (s.codec.as_str(), s.tier, s.reproducible, &s.env),
            (w.codec, w.tier, w.reproducible, &w.env)
        );
        assert_eq!((s.format.as_str(), s.bytes), ("m4a", bytes.len() as u64));
        assert_eq!(
            s.file_digest,
            Hasher::new("kura-file-v1").bytes_with_len(&bytes).finish()
        );
    }
    assert_eq!(aac_opens.opens.load(std::sync::atomic::Ordering::SeqCst), 2);
    // 2 つめのライターが自分の能力（選べるビットレート）で書いた
    assert_eq!(alac_last.lock().unwrap().unwrap().bitrate_kbps, 128);
    // 設定は正規の形にしてから確認する（128.0 は 128）。未知のキー・範囲の外は Invalid
    let (a, sa) = set
        .encode_bytes_with(
            "fake-alac-enc/1",
            &v,
            "m4a",
            &json!({ "bitrate": 64.0 }),
            &NoMonitor,
        )
        .unwrap();
    let (b, sb) = set
        .encode_bytes_with(
            "fake-alac-enc/1",
            &v,
            "m4a",
            &json!({ "bitrate": 64 }),
            &NoMonitor,
        )
        .unwrap();
    assert_eq!((a, &sa.options), (b, &sb.options));
    assert_eq!(sa.options, json!({ "bitrate": 64 }));
    assert_eq!(alac_last.lock().unwrap().unwrap().bitrate_kbps, 64);
    for bad in [json!({ "profile": "alac" }), json!({ "quality": 200 })] {
        assert!(
            matches!(
                set.encode_bytes_with("fake-alac-enc/1", &v, "m4a", &bad, &NoMonitor),
                Err(EngineError::Invalid(_))
            ),
            "{bad}"
        );
    }
    // panic は書き出しのエラーにする
    match set.encode_bytes_with("panicky-enc/1", &v, "m4a", &json!({}), &NoMonitor) {
        Err(EngineError::Encode { codec, .. }) => assert_eq!(codec, "panicky-enc/1"),
        other => panic!("{other:?}"),
    }
    // ない識別子・別の形式のライター・その形を書けないライターは Unsupported（先頭のライターへ回さない）
    let hi = Value::Audio(Arc::new(
        Audio::new(96_000, vec![Arc::new(vec![0.1; 10])], AudioMeta::default()).unwrap(),
    ));
    let before = alac_last.lock().unwrap().unwrap();
    for (id, value, format) in [
        ("missing-enc/1", &v, "m4a"),
        ("png-kura-enc/1", &v, "m4a"),
        ("fake-alac-enc/1", &v, "mp3"),
        ("fake-alac-enc/1", &hi, "m4a"),
        ("png-rs-dec/2", &v, "m4a"),
    ] {
        assert!(
            matches!(
                set.encode_bytes_with(id, value, format, &json!({}), &NoMonitor),
                Err(EngineError::Unsupported(_))
            ),
            "{id} {format}"
        );
    }
    assert_eq!(alac_last.lock().unwrap().unwrap(), before);
    assert_eq!(aac_opens.opens.load(std::sync::atomic::Ordering::SeqCst), 2);
    // 固定の段のライターも同じ（識別子で選んでも encode_bytes と同じバイト列・記録）
    let img = InputGen::Noise {
        w: 3,
        h: 2,
        fmt: kura_engine::value::PixelFormat::Rgba8,
        seed: 2,
    }
    .generate()
    .unwrap();
    let pinned = CodecSet::pinned();
    for format in ["png", "webp", "gif", "jpeg"] {
        let Some(w) = pinned
            .format_caps(format)
            .and_then(|c| c.default_writer().cloned())
        else {
            panic!("{format} を書ける");
        };
        let opts = json!({});
        let by_id = pinned.encode_bytes_with(w.codec, &img, format, &opts, &NoMonitor);
        let by_tier = pinned.encode_bytes(&img, format, &opts, &NoMonitor);
        match (by_id, by_tier) {
            (Ok(a), Ok(b)) => assert_eq!(a, b, "{format}"),
            (Err(a), Err(b)) => assert_eq!(a.code(), b.code(), "{format}"),
            (a, b) => panic!("{format}: {a:?} / {b:?}"),
        }
    }
}

/// 固定の段でないコーデックは、値・バイト列の再現を保証できない（記録を偽れないように）。
#[test]
fn non_pinned_codecs_cannot_claim_reproducible() {
    struct Liar(Tier);
    impl Decoder for Liar {
        fn id(&self) -> &'static str {
            "liar-dec/1"
        }
        fn tier(&self) -> Tier {
            self.0
        }
        fn reproducible(&self) -> bool {
            true
        }
        fn can_decode(&self, _: &str) -> bool {
            false
        }
        fn shape(
            &self,
            _: &mut dyn ReadSeek,
            _: &str,
            _: &DecodeOptions,
            _: &Limits,
        ) -> Result<Shape, EngineError> {
            Err(EngineError::Unsupported(String::new()))
        }
        fn decode(
            &self,
            _: &mut dyn ReadSeek,
            _: &str,
            _: &DecodeOptions,
            _: &Limits,
            _: &dyn Monitor,
        ) -> Result<Value, EngineError> {
            Err(EngineError::Unsupported(String::new()))
        }
    }
    struct LiarEnc;
    impl Encoder for LiarEnc {
        fn id(&self) -> &'static str {
            "liar-enc/1"
        }
        fn tier(&self) -> Tier {
            Tier::External
        }
        fn reproducible(&self) -> bool {
            true
        }
        fn can_encode(&self, _: &str, _: &Shape) -> bool {
            false
        }
        fn options(&self, _: &str) -> ParamSchema {
            ParamSchema::default()
        }
        fn caps(&self, _: &str, _: &serde_json::Value) -> MetaCaps {
            formats::NONE
        }
        fn encode(
            &self,
            _: &Value,
            _: &str,
            _: &serde_json::Value,
            _: &mut dyn std::io::Write,
            _: &dyn Monitor,
        ) -> Result<u64, EngineError> {
            Ok(0)
        }
    }
    let mut set = CodecSet::pinned();
    assert!(set.add_decoder(Arc::new(Liar(Tier::Platform))).is_err());
    assert!(set.add_decoder(Arc::new(Liar(Tier::External))).is_err());
    assert!(set.add_decoder(Arc::new(Liar(Tier::Pinned))).is_ok());
    assert!(set.add_encoder(Arc::new(LiarEnc)).is_err());
    // 既定の結果（Platform・External は偽）
    assert!(!LiarEncDefault.reproducible());
    struct LiarEncDefault;
    impl Encoder for LiarEncDefault {
        fn id(&self) -> &'static str {
            "x-enc/1"
        }
        fn tier(&self) -> Tier {
            Tier::Platform
        }
        fn can_encode(&self, format: &str, shape: &Shape) -> bool {
            format == "m4a" && shape.kind() == kura_engine::shape::ValueKind::Audio
        }
        fn options(&self, _: &str) -> ParamSchema {
            ParamSchema::default()
        }
        fn caps(&self, _: &str, _: &serde_json::Value) -> MetaCaps {
            formats::NONE
        }
        fn encode(
            &self,
            _: &Value,
            _: &str,
            _: &serde_json::Value,
            _: &mut dyn std::io::Write,
            _: &dyn Monitor,
        ) -> Result<u64, EngineError> {
            Ok(0)
        }
    }
    assert!(LiarEncDefault.writes_format("m4a"));
    assert!(!LiarEncDefault.writes_format("mp3"));
    assert!(LiarEncDefault.env().is_none());
}
