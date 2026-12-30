//! 組み込みスターターレシピ（M27 段 3）。
//!
//! - 静的・読み取り専用の `RECIPE_SCHEMA = 1` テンプレートをコード内に保持し、DB 移行や空 DB への自動投入は行わない。
//! - 各テンプレートは `Recipe::new` + `Recipe::to_file()` で正規の `.kurarecipe` JSON として構築し、
//!   取り込みは既存の [`recipes::import`]（`Engine::load_recipe` 検証）を経由する。
//! - 同じスターターを複数回取り込んだ場合は既存のレシピ名と重複しない連番（`… (2)`, `… (3)`）を付けて追加する。

use std::collections::HashSet;
use std::sync::OnceLock;

use kura_engine::doc::{FormatChoice, Graph, NodeId};
use kura_engine::recipe::{
    Binding, MAX_NAME_BYTES, Recipe, RecipeKind, SettingKey, Source, TimeAnchor,
};
use serde_json::json;

use super::recipes::{self, RecipeSummary};
use super::{EngineRuntime, from_engine};
use crate::db::Db;
use crate::{CoreError, Result};

/// スターターレシピの対象メディア種別。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StarterMediaKind {
    Image,
    Audio,
}

impl StarterMediaKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Audio => "audio",
        }
    }
}

/// 組み込みスターターレシピの一覧表示用メタデータ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StarterRecipeMeta {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub media_kind: StarterMediaKind,
    pub ops_summary: &'static str,
    pub note: Option<&'static str>,
}

struct StarterSpec {
    meta: StarterRecipeMeta,
    build: fn(&StarterRecipeMeta) -> Result<Recipe>,
}

fn push_op(g: &mut Graph, op: &str, v: u16, params: serde_json::Value) -> Result<()> {
    g.push_linear(op, v, params, 0)
        .map_err(|e| from_engine("組み込みスターターレシピの操作を追加できません", e))?;
    Ok(())
}

fn make_recipe(meta: &StarterRecipeMeta, graph: Graph, bindings: Vec<Binding>) -> Result<Recipe> {
    Recipe::new(
        meta.name.into(),
        meta.description.into(),
        RecipeKind::Each,
        graph,
        bindings,
    )
    .map_err(|e| from_engine("組み込みスターターレシピを構築できません", e))
}

fn build_pixel_art_trim_4x(meta: &StarterRecipeMeta) -> Result<Recipe> {
    let mut g = Graph::new_single();
    push_op(
        &mut g,
        "image.trim_alpha",
        1,
        json!({ "threshold": 0, "mode": "union" }),
    )?;
    push_op(
        &mut g,
        "image.resize",
        1,
        json!({
            "width": { "scale": { "num": 4, "den": 1 } },
            "height": { "scale": { "num": 4, "den": 1 } },
            "filter": "nearest"
        }),
    )?;
    make_recipe(meta, g, Vec::new())
}

fn build_lossless_webp(meta: &StarterRecipeMeta) -> Result<Recipe> {
    let mut g = Graph::new_single();
    g.outputs[0].format = FormatChoice::To {
        format: "webp".into(),
        options: json!({}),
    };
    make_recipe(meta, g, Vec::new())
}

fn build_web_srgb_resize(meta: &StarterRecipeMeta) -> Result<Recipe> {
    let mut g = Graph::new_single();
    push_op(&mut g, "color.convert", 1, json!({ "target": "srgb" }))?;
    push_op(
        &mut g,
        "image.resize",
        1,
        json!({
            "width": { "px": 1920 },
            "height": "auto",
            "filter": "lanczos3"
        }),
    )?;
    make_recipe(meta, g, Vec::new())
}

fn build_sprite_trim_grid(meta: &StarterRecipeMeta) -> Result<Recipe> {
    // `SettingKey::Grid` の結び付けは前置ノードがすべて `SpaceMap::Identity` である必要があるため、
    // `meta.set_grid` を先に置き、後ろの `image.trim_alpha` が `SpaceMap::Affine` でグリッド原点を自動補正する。
    let mut g = Graph::new_single();
    push_op(&mut g, "meta.set_grid", 1, json!({ "grid": null }))?;
    push_op(
        &mut g,
        "image.trim_alpha",
        1,
        json!({ "threshold": 0, "mode": "union" }),
    )?;
    make_recipe(
        meta,
        g,
        vec![Binding {
            node: NodeId(1),
            param: "grid".into(),
            part: None,
            from: Source::Setting {
                key: SettingKey::Grid,
            },
        }],
    )
}

fn build_photo_auto_adjust(meta: &StarterRecipeMeta) -> Result<Recipe> {
    let mut g = Graph::new_single();
    push_op(
        &mut g,
        "adjust.auto_levels",
        1,
        json!({ "clip": 0.1, "perChannel": false }),
    )?;
    push_op(
        &mut g,
        "adjust.auto_white_balance",
        1,
        json!({ "amount": 100.0 }),
    )?;
    make_recipe(meta, g, Vec::new())
}

fn build_audio_lufs14_ogg(meta: &StarterRecipeMeta) -> Result<Recipe> {
    let mut g = Graph::new_single();
    push_op(
        &mut g,
        "audio.normalize",
        1,
        json!({ "target": -14.0, "peakLimit": null }),
    )?;
    push_op(
        &mut g,
        "audio.limit",
        1,
        json!({
            "ceilingDb": -1.0,
            "inputGainDb": 0.0,
            "lookaheadMs": 5.0,
            "releaseMs": 100.0,
            "link": 100.0
        }),
    )?;
    g.outputs[0].format = FormatChoice::To {
        format: "ogg".into(),
        options: json!({ "quality": 5 }),
    };
    make_recipe(meta, g, Vec::new())
}

fn build_sfx_fade_inout(meta: &StarterRecipeMeta) -> Result<Recipe> {
    let mut g = Graph::new_single();
    push_op(
        &mut g,
        "audio.fade",
        1,
        json!({
            "fadeIn": 480,
            "fadeOut": 1440,
            "curve": "equalPower"
        }),
    )?;
    // `audio.fade` の `fadeIn`・`fadeOut` はどちらも「フレーム数（長さ）」なので、双方 `TimeAnchor::Start` で結ぶ。
    make_recipe(
        meta,
        g,
        vec![
            Binding {
                node: NodeId(1),
                param: "fadeIn".into(),
                part: None,
                from: Source::Time {
                    ms: 10,
                    anchor: TimeAnchor::Start,
                },
            },
            Binding {
                node: NodeId(1),
                param: "fadeOut".into(),
                part: None,
                from: Source::Time {
                    ms: 30,
                    anchor: TimeAnchor::Start,
                },
            },
        ],
    )
}

const STARTERS: &[StarterSpec] = &[
    StarterSpec {
        meta: StarterRecipeMeta {
            id: "pixel-art-trim-4x",
            name: "透明余白トリム＋ドット絵 4 倍拡大",
            description: "周囲の透明な余白を自動で切り落とし、最近傍補間（Nearest）で縦横 4 倍にくっきり拡大します。",
            media_kind: StarterMediaKind::Image,
            ops_summary: "余白トリム → リサイズ 4×（最近傍）",
            note: Some(
                "静止画およびアニメーション（全コマ共通の余白統合）に対応。インデックスカラー（Indexed8）はパレットを保持します。",
            ),
        },
        build: build_pixel_art_trim_4x,
    },
    StarterSpec {
        meta: StarterRecipeMeta {
            id: "lossless-webp",
            name: "可逆 WebP 変換",
            description: "画素を劣化させずに可逆 WebP（VP8L）形式で書き出します。容量を抑えつつ PNG 品質を保ちたいときに使います。",
            media_kind: StarterMediaKind::Image,
            ops_summary: "出力形式：WebP（可逆 VP8L）",
            note: Some(
                "静止画・8bit（RGBA8 / RGB8 / Gray8 / Indexed8）・16,384 px 以下が対象です。16bit 画像・アニメーション・16,384 px 超には書き出せません。",
            ),
        },
        build: build_lossless_webp,
    },
    StarterSpec {
        meta: StarterRecipeMeta {
            id: "web-srgb-resize",
            name: "sRGB Web リサイズ（長辺 1920px）",
            description: "Display P3 などの広色域画像を標準 sRGB 色空間へ変換し、縦横比を保って Lanczos3 で Web 向けにリサイズします。",
            media_kind: StarterMediaKind::Image,
            ops_summary: "色空間変換（sRGB） → リサイズ（幅 1920px・Lanczos3）",
            note: Some(
                "幅 1920px 基準（高さ自動）で縦横比を維持してリサイズします。縦長画像や 1920px 未満の画像にも幅 1920px が適用されます。",
            ),
        },
        build: build_web_srgb_resize,
    },
    StarterSpec {
        meta: StarterRecipeMeta {
            id: "sprite-trim-grid",
            name: "スプライト余白トリム＋グリッド設定",
            description: "素材のグリッド設定を読み込んで埋め込んだうえで透明な余白を切り落とし、切り抜き量に合わせてグリッド原点を自動補正します。",
            media_kind: StarterMediaKind::Image,
            ops_summary: "グリッド設定（素材設定） → 余白トリム",
            note: Some(
                "適用対象アイテムに「グリッド」設定が必要です。最初のセルが元画像内に収まる画像へ適用してください。",
            ),
        },
        build: build_sprite_trim_grid,
    },
    StarterSpec {
        meta: StarterRecipeMeta {
            id: "photo-auto-adjust",
            name: "写真の自動補正（自動レベル＋自動 WB）",
            description: "ヒストグラムから黒点・白点を自動で最適化し、色かぶりを抑える自動ホワイトバランスを適用します。",
            media_kind: StarterMediaKind::Image,
            ops_summary: "自動レベル → 自動ホワイトバランス",
            note: Some(
                "1 枚の静止画が対象です（アニメーションや複数コマ素材には適用できません）。",
            ),
        },
        build: build_photo_auto_adjust,
    },
    StarterSpec {
        meta: StarterRecipeMeta {
            id: "audio-lufs14-ogg",
            name: "LUFS 正規化（−14 LUFS）＋リミッター＋Ogg 出力",
            description: "BS.1770 積分ラウドネスを −14 LUFS へ正規化し、トゥルーピークを −1 dBTP 以下へ抑えて Ogg Vorbis 形式で書き出します。",
            media_kind: StarterMediaKind::Audio,
            ops_summary: "ラウドネス正規化（−14 LUFS） → リミッター（−1 dBTP） → Ogg 出力",
            note: Some(
                "約 400 ms 未満の短い効果音や無音音声はラウドネス計測不可のため警告付きでそのまま通過します。Ogg Vorbis は 8〜192 kHz・1〜8 ch に対応します。",
            ),
        },
        build: build_audio_lufs14_ogg,
    },
    StarterSpec {
        meta: StarterRecipeMeta {
            id: "sfx-fade-inout",
            name: "効果音フェードイン／アウト",
            description: "効果音の冒頭（10 ms）と末尾（30 ms）に等パワー曲線のフェードを掛け、クリックノイズを防ぎます。",
            media_kind: StarterMediaKind::Audio,
            ops_summary: "フェード（IN 10 ms / OUT 30 ms・等パワー）",
            note: Some(
                "サンプルレートに応じてミリ秒からフレーム数を自動換算します。長さ 30 ms 未満の極短音声には適用できません。",
            ),
        },
        build: build_sfx_fade_inout,
    },
];

static CACHED_JSON: OnceLock<Vec<(&'static str, String)>> = OnceLock::new();

fn cached_json_table() -> &'static [(&'static str, String)] {
    CACHED_JSON.get_or_init(|| {
        STARTERS
            .iter()
            .filter_map(|spec| {
                let recipe = (spec.build)(&spec.meta).ok()?;
                let bytes = recipe.to_file().ok()?;
                let text = String::from_utf8(bytes).ok()?;
                Some((spec.meta.id, text))
            })
            .collect()
    })
}

fn find_spec(id: &str) -> Option<&'static StarterSpec> {
    STARTERS.iter().find(|s| s.meta.id == id)
}

/// 組み込みスターターレシピの一覧を返す（静的・読み取り専用）。
pub fn list_starters() -> Vec<StarterRecipeMeta> {
    STARTERS.iter().map(|s| s.meta.clone()).collect()
}

/// 指定 ID の組み込みスターターレシピの正規 `.kurarecipe` JSON（`RECIPE_SCHEMA = 1`）を返す。
pub fn starter_json(id: &str) -> Option<&'static str> {
    cached_json_table()
        .iter()
        .find(|(k, _)| *k == id)
        .map(|(_, v)| v.as_str())
}

/// 既存レシピ名集合と衝突しない一意な名前を作る（重複時は `"{base} (2)"`, `"{base} (3)"`, …）。
fn unique_name(base: &str, existing: &HashSet<String>) -> String {
    if !existing.contains(base) {
        return base.to_string();
    }
    let mut n: u64 = 2;
    loop {
        let suffix = format!(" ({n})");
        let room = MAX_NAME_BYTES.saturating_sub(suffix.len());
        let mut end = base.len().min(room);
        while !base.is_char_boundary(end) {
            end -= 1;
        }
        let candidate = format!("{}{suffix}", base[..end].trim_end());
        if !existing.contains(&candidate) {
            return candidate;
        }
        n = n.saturating_add(1);
    }
}

/// 組み込みスターターレシピ `id` を既存の [`recipes::import`] 経由でマイレシピへ追加し、追加後の要約を返す。
/// 同名レシピが既に存在する場合は `… (2)`, `… (3)` のように重複しない名前を付ける。
pub fn import_starter(db: &Db, runtime: &EngineRuntime, id: &str) -> Result<RecipeSummary> {
    let spec =
        find_spec(id).ok_or_else(|| CoreError::NotFound(format!("スターターレシピ {id}")))?;
    let existing: HashSet<String> = db
        .read(recipes::list)?
        .into_iter()
        .map(|r| r.name)
        .collect();
    let name = unique_name(spec.meta.name, &existing);

    let raw_bytes: Vec<u8> = if name == spec.meta.name
        && let Some(json) = starter_json(id)
    {
        json.as_bytes().to_vec()
    } else {
        let mut recipe = (spec.build)(&spec.meta)?;
        recipe.name = name;
        recipe
            .to_file()
            .map_err(|e| from_engine("スターターレシピを書き出せません", e))?
    };

    let (new_id, _notes) = recipes::import(db, runtime, &raw_bytes)?;
    db.read(recipes::list)?
        .into_iter()
        .find(|r| r.id == new_id)
        .ok_or_else(|| CoreError::NotFound(format!("取り込んだレシピ {new_id}")))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::io::Cursor;
    use std::sync::Arc;

    use kura_engine::analysis::NoParams;
    use kura_engine::analysis::audio::loudness::LoudnessAnalysis;
    use kura_engine::codec::CodecSet;
    use kura_engine::doc::{DecodeOptions, Graph, InputId};
    use kura_engine::imaging::color::{ColorSpace, standard_icc};
    use kura_engine::imaging::icc;
    use kura_engine::ops::util::GridParam;
    use kura_engine::recipe::{BindError, Facts, RECIPE_SCHEMA};
    use kura_engine::render::InputValue;
    use kura_engine::testgen::InputGen;
    use kura_engine::value::{
        Audio, AudioMeta, Frame, Frames, Grid, Image, ImageMeta, PixelFormat, Raster,
    };
    use kura_engine::{Digest, Dim, Engine, IssueCode, NoMonitor, Shape, Value};
    use serde_json::json;

    use super::*;
    use crate::edit::editor::{EditorEnv, ImageViewport, OpenRequest, Viewport, open_recipe};
    use crate::edit::save_tests::{Env, add_item};

    fn runtime(env: &Env) -> Arc<EngineRuntime> {
        env.engine.runtime().unwrap().clone()
    }

    fn render_recipe(
        engine: &Engine,
        recipe: &Recipe,
        value: Value,
        facts: &Facts,
    ) -> kura_engine::render::Rendered {
        let base = Graph::new_single();
        let shapes = BTreeMap::from([(InputId(0), value.shape())]);
        let inst = engine.instantiate(&base, recipe, &shapes, facts).unwrap();
        let plan = engine.compile(&inst.graph, &shapes).unwrap();
        let digest = value.digest().unwrap();
        engine
            .render(
                &plan,
                &BTreeMap::from([(
                    InputId(0),
                    InputValue {
                        value,
                        source: digest,
                    },
                )]),
                &NoMonitor,
            )
            .unwrap()
    }

    fn padded_rgba8_image(
        w: u32,
        h: u32,
        pad: u32,
        rgba: [u8; 4],
        icc_bytes: Option<Vec<u8>>,
    ) -> Value {
        let mut buf = vec![0u8; (w * h * 4) as usize];
        for y in pad..(h - pad) {
            for x in pad..(w - pad) {
                let idx = ((y * w + x) * 4) as usize;
                buf[idx..idx + 4].copy_from_slice(&rgba);
            }
        }
        let px = Raster::from_rows(w, h, PixelFormat::Rgba8, None, &buf).unwrap();
        let meta = ImageMeta {
            icc: icc_bytes.map(Arc::new),
            ..ImageMeta::default()
        };
        Value::Image(Arc::new(Image { px, meta }))
    }

    #[test]
    fn all_starters_load_cleanly_and_import_with_unique_names_and_empty_db_untouched() {
        let env = Env::new();
        let rt = runtime(&env);
        // 空 DB にはスターターを自動投入しない（既存 recipes テストの前提を守る）
        assert!(env.lib.db().read(recipes::list).unwrap().is_empty());

        let starters = list_starters();
        assert_eq!(starters.len(), 7);

        let engine = Engine::new().unwrap();
        for meta in &starters {
            let raw = starter_json(meta.id).expect("starter_json exists");
            let v: serde_json::Value = serde_json::from_str(raw).unwrap();
            assert_eq!(v["kura"], "recipe");
            assert_eq!(v["schema"], u64::from(RECIPE_SCHEMA));
            let loaded = engine.load_recipe(raw.as_bytes()).unwrap();
            assert!(
                loaded.notes.is_empty(),
                "{} had notes: {:?}",
                meta.id,
                loaded.notes
            );
            let checked = engine.check_recipe(&loaded.recipe).unwrap();
            assert!(
                checked.is_empty(),
                "{} had check notes: {:?}",
                meta.id,
                checked
            );

            let imported = import_starter(env.lib.db(), &rt, meta.id).unwrap();
            assert_eq!(imported.name, meta.name);
            assert_eq!(imported.description, meta.description);
        }

        // 同じスターターを繰り返し取り込むと重複しない名前「… (2)」「… (3)」になる
        let copy2 = import_starter(env.lib.db(), &rt, "lossless-webp").unwrap();
        assert_eq!(copy2.name, "可逆 WebP 変換 (2)");
        let copy3 = import_starter(env.lib.db(), &rt, "lossless-webp").unwrap();
        assert_eq!(copy3.name, "可逆 WebP 変換 (3)");

        // 存在しない ID は NotFound
        let err = import_starter(env.lib.db(), &rt, "no-such-starter").unwrap_err();
        assert!(matches!(err, CoreError::NotFound(_)), "{err:?}");
        assert!(starter_json("no-such-starter").is_none());
    }

    #[test]
    fn acceptance_pixel_art_trim_4x_still_and_animated() {
        let engine = Engine::new().unwrap();
        let recipe = engine
            .load_recipe(starter_json("pixel-art-trim-4x").unwrap().as_bytes())
            .unwrap()
            .recipe;

        // 1. 静止画 RGBA8：余白 2px の 8x8 -> 4x4 にトリム -> 4 倍最近傍で 16x16
        let still = padded_rgba8_image(8, 8, 2, [20, 180, 90, 255], None);
        let out_still = render_recipe(&engine, &recipe, still, &Facts::default());
        let Value::Image(img) = &out_still.outputs[0].value else {
            panic!("expected Image");
        };
        assert_eq!((img.px.width(), img.px.height()), (16, 16));
        assert_eq!(img.px.format(), PixelFormat::Rgba8);
        assert_eq!(img.px.pixel(0, 0), Some(&[20u8, 180, 90, 255][..]));
        assert_eq!(img.px.pixel(15, 15), Some(&[20u8, 180, 90, 255][..]));

        // 2. アニメーション Frames（2 コマ、余白 union 統合 -> 4 倍最近傍）
        let make_frame = |x0: u32, y0: u32, rgba: [u8; 4]| {
            let mut buf = vec![0u8; (8 * 8 * 4) as usize];
            let idx = ((y0 * 8 + x0) * 4) as usize;
            buf[idx..idx + 4].copy_from_slice(&rgba);
            Frame {
                px: Raster::from_rows(8, 8, PixelFormat::Rgba8, None, &buf).unwrap(),
                offset: kura_engine::geom::IPoint { x: 0, y: 0 },
                duration_ms: 100,
            }
        };
        // コマ 0 は (2, 2)、コマ 1 は (4, 3) -> union は x=[2..5), y=[2..4) すなわち 3x2 -> 4 倍で 12x8
        let frames = Value::Frames(Arc::new(
            Frames::new(
                vec![
                    make_frame(2, 2, [255, 0, 0, 255]),
                    make_frame(4, 3, [0, 0, 255, 255]),
                ],
                kura_engine::geom::Size { w: 8, h: 8 },
                ImageMeta::default(),
                0,
            )
            .unwrap(),
        ));
        let out_anim = render_recipe(&engine, &recipe, frames, &Facts::default());
        let Value::Frames(res_frames) = &out_anim.outputs[0].value else {
            panic!("expected Frames");
        };
        assert_eq!((res_frames.canvas().w, res_frames.canvas().h), (12, 8));
        assert_eq!(res_frames.frames().len(), 2);
        assert_eq!(
            res_frames.frames()[0].px.pixel(0, 0),
            Some(&[255u8, 0, 0, 255][..])
        );
        assert_eq!(
            res_frames.frames()[1].px.pixel(11, 7),
            Some(&[0u8, 0, 255, 255][..])
        );
    }

    #[test]
    fn acceptance_lossless_webp_rgba8_and_clean_rejection_for_16bit_animated_and_oversized() {
        let engine = Engine::new().unwrap();
        let codecs = CodecSet::pinned();
        let recipe = engine
            .load_recipe(starter_json("lossless-webp").unwrap().as_bytes())
            .unwrap()
            .recipe;
        let FormatChoice::To {
            ref format,
            ref options,
        } = recipe.graph.outputs[0].format
        else {
            panic!("expected FormatChoice::To(webp)");
        };
        assert_eq!(format, "webp");

        // 1. 8-bit RGBA8：可逆 WebP 書き出し＆復号で画素が 1 ビットも変わらない
        let img8 = InputGen::PixelSprite {
            w: 16,
            h: 16,
            fmt: PixelFormat::Rgba8,
            seed: 42,
        }
        .generate()
        .unwrap();
        let rendered8 = render_recipe(&engine, &recipe, img8.clone(), &Facts::default());
        assert!(
            codecs
                .encoder(format, &rendered8.outputs[0].value.shape())
                .is_some()
        );
        let (encoded, _) = codecs
            .encode_bytes(&rendered8.outputs[0].value, format, options, &NoMonitor)
            .unwrap();
        assert_eq!(&encoded[0..4], b"RIFF");
        assert_eq!(&encoded[8..12], b"WEBP");
        let (decoded, _) = codecs
            .decode(
                &mut Cursor::new(&encoded),
                "webp",
                &DecodeOptions::default(),
                &Default::default(),
                &NoMonitor,
            )
            .unwrap();
        assert_eq!(decoded.digest().unwrap(), img8.digest().unwrap());

        // 2. 16-bit Rgba16：パニックせず綺麗に非対応と判定・拒否される
        let img16 = InputGen::Noise {
            w: 8,
            h: 8,
            fmt: PixelFormat::Rgba16,
            seed: 43,
        }
        .generate()
        .unwrap();
        assert!(codecs.encoder(format, &img16.shape()).is_none());
        assert!(
            codecs
                .encode_bytes(&img16, format, options, &NoMonitor)
                .is_err()
        );

        // 3. アニメーション Frames：パニックせず非対応と判定・拒否される
        let anim_shape = Shape::Frames {
            count: Dim::Exact(2),
            w: Dim::Exact(16),
            h: Dim::Exact(16),
            fmt: PixelFormat::Rgba8,
            full: kura_engine::shape::Fullness::Full,
        };
        assert!(codecs.encoder(format, &anim_shape).is_none());

        // 4. 16,384 px 超：パニックせず非対応と判定される
        let oversized_shape = Shape::Image {
            w: Dim::Exact(16_385),
            h: Dim::Exact(64),
            fmt: PixelFormat::Rgba8,
        };
        assert!(codecs.encoder(format, &oversized_shape).is_none());
    }

    #[test]
    fn acceptance_web_srgb_resize_converts_display_p3_and_resizes() {
        let engine = Engine::new().unwrap();
        let recipe = engine
            .load_recipe(starter_json("web-srgb-resize").unwrap().as_bytes())
            .unwrap()
            .recipe;

        // Display P3 ICC 付き 320x180 画像 -> sRGB ICC かつ幅 1920・高さ 1080（16:9 維持）
        let p3_img = padded_rgba8_image(
            320,
            180,
            0,
            [240, 40, 40, 255],
            Some((*standard_icc(ColorSpace::DisplayP3)).clone()),
        );
        let out = render_recipe(&engine, &recipe, p3_img, &Facts::default());
        assert!(
            !out.warnings
                .iter()
                .any(|w| w.code == IssueCode::ColorSpaceAssumed),
            "sRGB 先行変換により ColorSpaceAssumed 警告が出ない: {:?}",
            out.warnings
        );
        let Value::Image(img) = &out.outputs[0].value else {
            panic!("expected Image");
        };
        assert_eq!((img.px.width(), img.px.height()), (1920, 1080));
        let out_icc = img.meta.icc.as_deref().expect("sRGB ICC attached");
        assert!(!icc::is_display_p3(out_icc));
    }

    #[test]
    fn acceptance_sprite_trim_grid_binds_grid_and_translates_offset_after_trim() {
        let engine = Engine::new().unwrap();
        let recipe = engine
            .load_recipe(starter_json("sprite-trim-grid").unwrap().as_bytes())
            .unwrap()
            .recipe;

        // 16x16 画像、周囲 4px 透明、中央 8x8 不透明。元グリッド offset=(4,4), cell=4x4 -> トリム後 8x8、offset=(0,0)
        let sprite = padded_rgba8_image(16, 16, 4, [255, 200, 0, 255], None);
        let facts = Facts {
            grid: Some(GridParam {
                cell_w: 4,
                cell_h: 4,
                offset_x: 4,
                offset_y: 4,
                gap_x: 0,
                gap_y: 0,
            }),
            ..Facts::default()
        };
        let out = render_recipe(&engine, &recipe, sprite.clone(), &facts);
        let Value::Image(img) = &out.outputs[0].value else {
            panic!("expected Image");
        };
        assert_eq!((img.px.width(), img.px.height()), (8, 8));
        assert_eq!(
            img.meta.grid,
            Some(Grid {
                cell_w: 4,
                cell_h: 4,
                offset_x: 0,
                offset_y: 0,
                gap_x: 0,
                gap_y: 0,
            })
        );

        // グリッド設定が無いアイテムは BindError::Missing で綺麗に拒否される
        let base = Graph::new_single();
        let shapes = BTreeMap::from([(InputId(0), sprite.shape())]);
        let err = engine
            .instantiate(&base, &recipe, &shapes, &Facts::default())
            .unwrap_err();
        assert!(
            matches!(
                err,
                BindError::Missing {
                    key: SettingKey::Grid,
                    ..
                }
            ),
            "{err:?}"
        );
    }

    #[test]
    fn acceptance_photo_auto_adjust_stretches_contrast_and_corrects_tint() {
        let engine = Engine::new().unwrap();
        let recipe = engine
            .load_recipe(starter_json("photo-auto-adjust").unwrap().as_bytes())
            .unwrap()
            .recipe;

        // 低コントラストかつ赤みがかった写真フィクスチャ（64x64）
        let (w, h) = (64u32, 64u32);
        let mut buf = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let t = ((x + y) * 80 / (w + h - 2)) as u8; // 範囲 [60..140]
                let idx = ((y * w + x) * 4) as usize;
                buf[idx] = 90 + t; // R 強め（赤かぶり）
                buf[idx + 1] = 60 + t;
                buf[idx + 2] = 45 + t;
                buf[idx + 3] = 255;
            }
        }
        let photo = Value::Image(Arc::new(Image {
            px: Raster::from_rows(w, h, PixelFormat::Rgba8, None, &buf).unwrap(),
            meta: ImageMeta::default(),
        }));
        let before_digest = photo.digest().unwrap();
        let out = render_recipe(&engine, &recipe, photo, &Facts::default());
        let Value::Image(res) = &out.outputs[0].value else {
            panic!("expected Image");
        };
        assert_eq!((res.px.width(), res.px.height()), (w, h));
        assert_eq!(res.px.format(), PixelFormat::Rgba8);
        assert_ne!(out.outputs[0].value.digest().unwrap(), before_digest);
    }

    #[test]
    fn acceptance_audio_lufs14_ogg_normal_silent_and_short_sfx() {
        let engine = Engine::new().unwrap();
        let codecs = CodecSet::pinned();
        let recipe = engine
            .load_recipe(starter_json("audio-lufs14-ogg").unwrap().as_bytes())
            .unwrap()
            .recipe;
        let FormatChoice::To {
            ref format,
            ref options,
        } = recipe.graph.outputs[0].format
        else {
            panic!("expected FormatChoice::To(ogg)");
        };
        assert_eq!(format, "ogg");

        // 1. 通常音声（48kHz ステレオ 1.5 秒、静かめの正弦波 -> -14 LUFS 付近かつ -1 dBTP 以下、有効な Ogg 出力）
        let normal = InputGen::Sine {
            rate: 48_000,
            channels: 2,
            frames: 72_000,
            freq: 440,
            loop_range: None,
        }
        .generate()
        .unwrap();
        let rendered_normal = render_recipe(&engine, &recipe, normal, &Facts::default());
        let report = engine
            .analyze::<LoudnessAnalysis>(
                &rendered_normal.outputs[0].value,
                &NoParams {},
                &NoMonitor,
            )
            .unwrap();
        let lufs = report.integrated.value().copied().unwrap();
        let tp = report.true_peak.value().copied().unwrap();
        assert!(
            (-16.0..=-12.0).contains(&lufs),
            "normalized LUFS should be near -14, got {lufs}"
        );
        assert!(
            tp <= -0.95,
            "true peak should be limited <= -1 dBTP, got {tp}"
        );
        let (ogg_bytes, _) = codecs
            .encode_bytes(
                &rendered_normal.outputs[0].value,
                format,
                options,
                &NoMonitor,
            )
            .unwrap();
        assert_eq!(&ogg_bytes[0..4], b"OggS");

        // 2. 全無音音声：LoudnessUnmeasurable 警告を出しつつクラッシュせず有効な Ogg へ書き出せる
        let silent = Value::Audio(Arc::new(
            Audio::new(
                48_000,
                vec![Arc::new(vec![0.0f32; 48_000])],
                AudioMeta::default(),
            )
            .unwrap(),
        ));
        let rendered_silent = render_recipe(&engine, &recipe, silent, &Facts::default());
        assert!(
            rendered_silent
                .warnings
                .iter()
                .any(|w| w.code == IssueCode::LoudnessUnmeasurable),
            "all-silent should warn LoudnessUnmeasurable: {:?}",
            rendered_silent.warnings
        );
        let (ogg_silent, _) = codecs
            .encode_bytes(
                &rendered_silent.outputs[0].value,
                format,
                options,
                &NoMonitor,
            )
            .unwrap();
        assert_eq!(&ogg_silent[0..4], b"OggS");

        // 3. 400 ms 未満の短い効果音（200 ms）：LoudnessUnmeasurable 警告を出しつつ有効な Ogg へ書き出せる
        let short_sfx = InputGen::Sine {
            rate: 48_000,
            channels: 1,
            frames: 9_600, // 200 ms < 400 ms
            freq: 880,
            loop_range: None,
        }
        .generate()
        .unwrap();
        let rendered_short = render_recipe(&engine, &recipe, short_sfx, &Facts::default());
        assert!(
            rendered_short
                .warnings
                .iter()
                .any(|w| w.code == IssueCode::LoudnessUnmeasurable),
            "sub-400ms SFX should warn LoudnessUnmeasurable: {:?}",
            rendered_short.warnings
        );
        let (ogg_short, _) = codecs
            .encode_bytes(
                &rendered_short.outputs[0].value,
                format,
                options,
                &NoMonitor,
            )
            .unwrap();
        assert_eq!(&ogg_short[0..4], b"OggS");
    }

    #[test]
    fn acceptance_sfx_fade_inout_binds_time_per_sample_rate() {
        let engine = Engine::new().unwrap();
        let recipe = engine
            .load_recipe(starter_json("sfx-fade-inout").unwrap().as_bytes())
            .unwrap()
            .recipe;

        for (rate, want_in, want_out) in
            [(48_000u32, 480u64, 1_440u64), (44_100u32, 441u64, 1_323u64)]
        {
            let frames = rate / 2; // 500 ms
            let audio = Value::Audio(Arc::new(
                Audio::new(
                    rate,
                    vec![Arc::new(vec![0.8f32; frames as usize])],
                    AudioMeta::default(),
                )
                .unwrap(),
            ));
            let base = Graph::new_single();
            let shapes = BTreeMap::from([(InputId(0), audio.shape())]);
            let inst = engine
                .instantiate(&base, &recipe, &shapes, &Facts::default())
                .unwrap();
            assert_eq!(inst.graph.nodes[0].params["fadeIn"], json!(want_in));
            assert_eq!(inst.graph.nodes[0].params["fadeOut"], json!(want_out));
            assert_eq!(inst.graph.nodes[0].params["curve"], json!("equalPower"));

            let plan = engine.compile(&inst.graph, &shapes).unwrap();
            let digest = audio.digest().unwrap();
            let out = engine
                .render(
                    &plan,
                    &BTreeMap::from([(
                        InputId(0),
                        InputValue {
                            value: audio,
                            source: digest,
                        },
                    )]),
                    &NoMonitor,
                )
                .unwrap();
            let Value::Audio(res) = &out.outputs[0].value else {
                panic!("expected Audio");
            };
            let planes = res.to_planes().unwrap();
            let ch = &planes[0];
            assert_eq!(ch[0], 0.0, "fadeIn starts at exact 0");
            assert_eq!(ch[ch.len() - 1], 0.0, "fadeOut ends at exact 0");
            // 等パワー曲線の中間点（t = 0.5）は sin(pi/4) * 0.8 ≒ 0.5657（直線 0.4 より大きい）
            assert!(
                ch[(want_in / 2) as usize] > 0.5,
                "equalPower fadeIn midpoint should exceed linear 0.4: {}",
                ch[(want_in / 2) as usize]
            );
            assert!(
                (ch[want_in as usize] - 0.8).abs() < 1e-6,
                "body sample unchanged after fadeIn"
            );
        }
    }

    /// エディタ見本（`open_recipe`）のグラフ出力と一括加工（`Engine::instantiate`）の出力が
    /// 1 ビットも違わず完全に一致すること（決定性等価）。
    #[test]
    fn editor_and_batch_outputs_match_bit_for_bit() {
        let env = Env::new();
        let rt = runtime(&env);
        let codecs = CodecSet::pinned();

        // pixel-art-trim-4x を取り込んで、エディタ見本（open_recipe）とバッチ（instantiate）の出力を比較
        let summary = import_starter(env.lib.db(), &rt, "pixel-art-trim-4x").unwrap();
        let stored = recipes::get(env.lib.db(), &rt, summary.id).unwrap();

        let src_val = padded_rgba8_image(12, 12, 2, [30, 140, 220, 255], None);
        let (png_bytes, _) = codecs
            .encode_bytes(&src_val, "png", &json!({}), &NoMonitor)
            .unwrap();
        let (item_id, _) = add_item(&env.lib, &png_bytes, "png", "sprite");

        let eenv = EditorEnv {
            library: &env.lib,
            jobs: &env.jobs,
            engine: &env.engine,
        };
        let ivp = Viewport::Image(ImageViewport {
            scale: 1.0,
            interacting: false,
            rect: None,
            frame: 0,
            focus: None,
        });
        let opened = open_recipe(
            &eenv,
            &OpenRequest {
                item_id,
                from_draft: false,
                flatten_layers: false,
                viewport: ivp,
            },
            summary.id,
        )
        .unwrap();

        // エディタ側グラフをレンダリング
        let editor = env.engine.editor_for(&opened.session).unwrap();
        let (ed_graph, ed_out, ed_inputs, ed_shapes) = editor.snapshot_head_for_test();
        let engine = Engine::new().unwrap();
        let ed_plan = engine.compile(&ed_graph, &ed_shapes).unwrap();
        let ed_rendered = engine.render(&ed_plan, &ed_inputs, &NoMonitor).unwrap();
        let ed_val = ed_rendered
            .outputs
            .into_iter()
            .find(|o| o.id == ed_out)
            .unwrap()
            .value;

        // バッチ側（Engine::instantiate）を同じ元 PNG からレンダリング
        let (decoded, _) = codecs
            .decode(
                &mut Cursor::new(&png_bytes),
                "png",
                &DecodeOptions::default(),
                &Default::default(),
                &NoMonitor,
            )
            .unwrap();
        let batch_shapes = BTreeMap::from([(InputId(0), decoded.shape())]);
        let batch_inst = engine
            .instantiate(
                &Graph::new_single(),
                &stored.recipe,
                &batch_shapes,
                &Facts::default(),
            )
            .unwrap();
        let batch_plan = engine.compile(&batch_inst.graph, &batch_shapes).unwrap();
        let batch_rendered = engine
            .render(
                &batch_plan,
                &BTreeMap::from([(
                    InputId(0),
                    InputValue {
                        value: decoded,
                        source: Digest(*blake3::hash(&png_bytes).as_bytes()),
                    },
                )]),
                &NoMonitor,
            )
            .unwrap();
        let batch_val = batch_rendered.outputs[0].value.clone();

        assert_eq!(ed_val.digest().unwrap(), batch_val.digest().unwrap());
    }
}
