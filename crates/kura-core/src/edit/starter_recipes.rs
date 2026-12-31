//! 組み込みスターターレシピ（M27 段 3）。
//!
//! - 静的・読み取り専用の `RECIPE_SCHEMA = 1` テンプレートをコード内に保持し、DB 移行や空 DB への自動投入は行わない。
//! - 各テンプレートは `Recipe::new` + `Recipe::to_file()` で正規の `.kurarecipe` JSON として構築し、
//!   取り込みは `Engine::load_recipe` 検証のうえ単一の書込トランザクション内で重複名採番・登録を原子的に行う。
//! - 同じスターターを複数回取り込んだ場合は既存のレシピ名と重複しない連番（`… (2)`, `… (3)`）を付けて追加する。

use std::collections::HashSet;
use std::sync::OnceLock;

use kura_engine::doc::{
    DecodeOptions, FormatChoice, Graph, InputId, InputRole, InputSlot, Node, NodeId, OutputId,
    OutputSpec, PortRef,
};
use kura_engine::recipe::{
    Binding, MAX_NAME_BYTES, MlInputSlot, PreAnalysisStep, Recipe, RecipeKind, SettingKey, Source,
    TimeAnchor, ml_slot_digest,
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
#[derive(Debug, Clone, PartialEq)]
pub struct StarterRecipeMeta {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub media_kind: StarterMediaKind,
    pub ops_summary: &'static str,
    pub note: Option<&'static str>,
    pub ml_inputs: Vec<MlInputSlot>,
    pub pre_steps: Vec<PreAnalysisStep>,
}

struct StarterSpec {
    id: &'static str,
    name: &'static str,
    description: &'static str,
    media_kind: StarterMediaKind,
    ops_summary: &'static str,
    note: Option<&'static str>,
    build: fn(&StarterSpec) -> Result<Recipe>,
}

impl StarterSpec {
    fn to_meta(&self, recipe: Option<&Recipe>) -> StarterRecipeMeta {
        StarterRecipeMeta {
            id: self.id,
            name: self.name,
            description: self.description,
            media_kind: self.media_kind,
            ops_summary: self.ops_summary,
            note: self.note,
            ml_inputs: recipe.map(|r| r.ml_inputs.clone()).unwrap_or_default(),
            pre_steps: recipe.map(|r| r.pre_steps.clone()).unwrap_or_default(),
        }
    }
}

fn push_op(g: &mut Graph, op: &str, v: u16, params: serde_json::Value) -> Result<()> {
    g.push_linear(op, v, params, 0)
        .map_err(|e| from_engine("組み込みスターターレシピの操作を追加できません", e))?;
    Ok(())
}

fn make_recipe(meta: &StarterSpec, graph: Graph, bindings: Vec<Binding>) -> Result<Recipe> {
    Recipe::new(
        meta.name.into(),
        meta.description.into(),
        RecipeKind::Each,
        graph,
        bindings,
    )
    .map_err(|e| from_engine("組み込みスターターレシピを構築できません", e))
}

fn build_pixel_art_trim_4x(meta: &StarterSpec) -> Result<Recipe> {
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

fn build_lossless_webp(meta: &StarterSpec) -> Result<Recipe> {
    let mut g = Graph::new_single();
    g.outputs[0].format = FormatChoice::To {
        format: "webp".into(),
        options: json!({}),
    };
    make_recipe(meta, g, Vec::new())
}

fn build_web_srgb_resize(meta: &StarterSpec) -> Result<Recipe> {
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

fn build_sprite_grid_16(meta: &StarterSpec) -> Result<Recipe> {
    // 画素寸法・余白を変えずに `meta.set_grid` のみを適用するため、外縁余白付きシートでも両端のコマが欠落しない。
    // 見本編集時（素材にグリッド未設定時）の既定値として 16×16 の具体的な格子を持たせつつ、
    // 一括適用・素材設定付き見本編集では `SettingKey::Grid` でアイテムのグリッド設定を自動適用する。
    let mut g = Graph::new_single();
    push_op(
        &mut g,
        "meta.set_grid",
        1,
        json!({
            "grid": {
                "cellW": 16,
                "cellH": 16,
                "offsetX": 0,
                "offsetY": 0,
                "gapX": 0,
                "gapY": 0
            }
        }),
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

fn build_photo_auto_adjust(meta: &StarterSpec) -> Result<Recipe> {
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

fn build_audio_lufs14_ogg(meta: &StarterSpec) -> Result<Recipe> {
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

fn build_sfx_fade_inout(meta: &StarterSpec) -> Result<Recipe> {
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

fn build_subject_cutout_trim_png(meta: &StarterSpec) -> Result<Recipe> {
    build_cutout_trim_png(meta, "vision.foreground/1")
}

fn build_hq_cutout_trim_png(meta: &StarterSpec) -> Result<Recipe> {
    build_cutout_trim_png(meta, "coreml.birefnet/1")
}

fn build_cutout_trim_png(meta: &StarterSpec, generator: &str) -> Result<Recipe> {
    let slot_name = "subject_mask";
    let mask_input_id = InputId(1);
    let g = Graph {
        schema: kura_engine::doc::SCHEMA,
        rules: kura_engine::doc::RULES,
        inputs: vec![
            InputSlot {
                id: InputId(0),
                role: InputRole::Primary,
                decode: DecodeOptions::default(),
            },
            InputSlot {
                id: mask_input_id,
                role: InputRole::Fixed {
                    hash: ml_slot_digest(slot_name),
                },
                decode: DecodeOptions::default(),
            },
        ],
        nodes: vec![
            Node {
                id: NodeId(1),
                op: "mask.refine".into(),
                v: 1,
                params: json!({ "morph": 0, "feather": 0.0, "invert": true }),
                inputs: vec![PortRef::Input { id: mask_input_id }],
                seed: 0,
                enabled: true,
                meta: None,
            },
            Node {
                id: NodeId(2),
                op: "mask.erase".into(),
                v: 1,
                params: json!({ "opacity": 1.0 }),
                inputs: vec![
                    PortRef::Input { id: InputId(0) },
                    PortRef::Node { id: NodeId(1) },
                ],
                seed: 0,
                enabled: true,
                meta: None,
            },
            Node {
                id: NodeId(3),
                op: "image.trim_alpha".into(),
                v: 1,
                params: json!({ "threshold": 0, "mode": "union" }),
                inputs: vec![PortRef::Node { id: NodeId(2) }],
                seed: 0,
                enabled: true,
                meta: None,
            },
        ],
        outputs: vec![OutputSpec {
            id: OutputId(0),
            from: PortRef::Node { id: NodeId(3) },
            format: FormatChoice::To {
                format: "png".into(),
                options: json!({}),
            },
            quantize: None,
            expand: kura_engine::doc::Expand::One,
        }],
        next_id: 4,
        working_color_space: None,
    };
    let ml_inputs = vec![MlInputSlot {
        slot: slot_name.into(),
        generator: generator.into(),
        params_json: json!({}),
        decode: DecodeOptions::default(),
    }];
    Recipe::new_with_extensions(
        meta.name.into(),
        meta.description.into(),
        RecipeKind::Each,
        g,
        Vec::new(),
        ml_inputs,
        Vec::new(),
    )
    .map_err(|e| from_engine("組み込みスターターレシピを構築できません", e))
}

fn build_audio_trim_lufs14_ogg(meta: &StarterSpec) -> Result<Recipe> {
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
    Recipe::new_with_extensions(
        meta.name.into(),
        meta.description.into(),
        RecipeKind::Each,
        g,
        Vec::new(),
        Vec::new(),
        vec![PreAnalysisStep::AudioTrimSilence {
            threshold_db: -60.0,
            min_silence_ms: 100,
            pad_ms: 10,
        }],
    )
    .map_err(|e| from_engine("組み込みスターターレシピを構築できません", e))
}

const STARTERS: &[StarterSpec] = &[
    StarterSpec {
        id: "pixel-art-trim-4x",
        name: "透明余白トリム＋ドット絵 4 倍拡大",
        description: "周囲の透明な余白を自動で切り落とし、最近傍補間（Nearest）で縦横 4 倍にくっきり拡大します。",
        media_kind: StarterMediaKind::Image,
        ops_summary: "余白トリム → リサイズ 4×（最近傍）",
        note: Some(
            "静止画およびアニメーション（全コマ共通の余白統合）に対応。インデックスカラー（Indexed8）はパレットを保持します。",
        ),
        build: build_pixel_art_trim_4x,
    },
    StarterSpec {
        id: "lossless-webp",
        name: "可逆 WebP 変換",
        description: "画素を劣化させずに可逆 WebP（VP8L）形式で書き出します。容量を抑えつつ PNG 品質を保ちたいときに使います。",
        media_kind: StarterMediaKind::Image,
        ops_summary: "出力形式：WebP（可逆 VP8L）",
        note: Some(
            "静止画・8bit（RGBA8 / RGB8 / Gray8 / GrayA8 / Indexed8）・16,384 px 以下が対象です。Indexed8 は画素可逆のまま RGBA8 へ展開されます（パレット情報は保持されません）。16bit 画像・アニメーション・16,384 px 超には書き出せません。",
        ),
        build: build_lossless_webp,
    },
    StarterSpec {
        id: "web-srgb-resize",
        name: "sRGB Web リサイズ（幅 1920px）",
        description: "Display P3 などの広色域画像を標準 sRGB 色空間へ変換し、アスペクト比を維持したまま幅 1920px 固定（Lanczos3）でリサイズします。",
        media_kind: StarterMediaKind::Image,
        ops_summary: "色空間変換（sRGB） → リサイズ（幅 1920px・Lanczos3）",
        note: Some(
            "幅 1920px 固定（高さ自動・アスペクト比維持）でリサイズします。幅 1920px 未満の小さい画像も幅 1920px へ拡大されます。",
        ),
        build: build_web_srgb_resize,
    },
    StarterSpec {
        id: "sprite-grid-16",
        name: "スプライトシート格子設定（16×16）",
        description: "素材のグリッド設定を読み込んでスプライトシートへ埋め込みます（見本編集時の既定は 16×16 px）。画素サイズを変えないため、外縁余白付きシートでも端のコマを落としません。",
        media_kind: StarterMediaKind::Image,
        ops_summary: "グリッド設定（素材設定・既定 16×16）",
        note: Some(
            "一括適用時は対象アイテムの「グリッド」設定が必要です（未設定のアイテムはエラー）。画素を切り抜かないため、offset=(0,0) の余白付きシートでも全コマがそのまま保持されます。",
        ),
        build: build_sprite_grid_16,
    },
    StarterSpec {
        id: "photo-auto-adjust",
        name: "写真の自動補正（自動レベル＋自動 WB）",
        description: "ヒストグラムから黒点・白点を自動で最適化し、色かぶりを抑える自動ホワイトバランスを適用します。",
        media_kind: StarterMediaKind::Image,
        ops_summary: "自動レベル → 自動ホワイトバランス",
        note: Some("1 枚の静止画が対象です（アニメーションや複数コマ素材には適用できません）。"),
        build: build_photo_auto_adjust,
    },
    StarterSpec {
        id: "audio-lufs14-ogg",
        name: "LUFS 正規化（−14 LUFS）＋リミッター＋Ogg 出力",
        description: "BS.1770 積分ラウドネスを −14 LUFS へ正規化し、符号化前でトゥルーピークを −1 dBTP 以下へ抑えて Ogg Vorbis 形式で書き出します。",
        media_kind: StarterMediaKind::Audio,
        ops_summary: "ラウドネス正規化（−14 LUFS） → リミッター（−1 dBTP） → Ogg 出力",
        note: Some(
            "無音・約 400 ms 未満・3,363 Hz 以下・非有限値を含む音声では正規化のみ警告付きで素通しされます（後段のリミッターは動作します）。非可逆 Vorbis 符号化により復号後のピークが −1 dBTP をわずかに上回る場合があります（8〜192 kHz・1〜8 ch 対応）。",
        ),
        build: build_audio_lufs14_ogg,
    },
    StarterSpec {
        id: "sfx-fade-inout",
        name: "効果音フェードイン／アウト",
        description: "効果音の冒頭（10 ms）と末尾（30 ms）に等パワー曲線のフェードを掛け、クリックノイズを防ぎます。",
        media_kind: StarterMediaKind::Audio,
        ops_summary: "フェード（IN 10 ms / OUT 30 ms・等パワー）",
        note: Some(
            "サンプルレートに応じてミリ秒からフレーム数を自動換算します。長さ 30 ms 未満の極短音声には適用できません。",
        ),
        build: build_sfx_fade_inout,
    },
    StarterSpec {
        id: "subject-cutout-trim-png",
        name: "被写体切り抜き＋透明余白トリム（PNG）",
        description: "Apple Vision で被写体マスクを自動生成して背景を透明化し、周囲の透明余白を切り落として可逆 PNG で書き出します。",
        media_kind: StarterMediaKind::Image,
        ops_summary: "ML: 被写体切り抜き（Vision） → 余白トリム → PNG 出力",
        note: Some(
            "実行時に各静止画へ ML 推論を行います（同じ入力のマスクはキャッシュ再利用）。任意寸法の画像に対応し、被写体が見つからない画像やアニメーションはスキップされます。",
        ),
        build: build_subject_cutout_trim_png,
    },
    StarterSpec {
        id: "hq-cutout-trim-png",
        name: "高品質切り抜き＋透明余白トリム（BiRefNet・PNG）",
        description: "Core ML BiRefNet-lite で髪や輪郭の細部まで高精度に切り抜き、周囲の透明余白を切り落として可逆 PNG で書き出します。",
        media_kind: StarterMediaKind::Image,
        ops_summary: "ML: 高品質切り抜き（BiRefNet） → 余白トリム → PNG 出力",
        note: Some(
            "設定 › AIモデル から BiRefNet-lite の導入が必要です。実行時に各静止画へ ML 推論を行います（同じ入力のマスクはキャッシュ再利用）。被写体が見つからない画像やアニメーションはスキップされます。",
        ),
        build: build_hq_cutout_trim_png,
    },
    StarterSpec {
        id: "audio-trim-lufs14-ogg",
        name: "無音トリム＋ラウドネス正規化＋Ogg 書き出し",
        description: "有界ストリーミング解析で前後の無音を自動トリム（−60 dBFS / 最小 100 ms / 余白 10 ms）し、−14 LUFS 正規化と −1 dBTP リミッターを通して Ogg Vorbis（q5）で書き出します。",
        media_kind: StarterMediaKind::Audio,
        ops_summary: "事前解析: 無音自動トリム → ラウドネス正規化（−14 LUFS） → リミッター（−1 dBTP） → Ogg 出力",
        note: Some(
            "全体が無音の音声はスキップされ、削る無音がない音声はそのまま正規化・書き出しへ進みます。長尺音声も有界メモリでストリーミング処理されます。",
        ),
        build: build_audio_trim_lufs14_ogg,
    },
];

static CACHED_JSON: OnceLock<Vec<(&'static str, String)>> = OnceLock::new();

fn cached_json_table() -> &'static [(&'static str, String)] {
    CACHED_JSON.get_or_init(|| {
        STARTERS
            .iter()
            .filter_map(|spec| {
                let recipe = match (spec.build)(spec) {
                    Ok(r) => r,
                    Err(err) => {
                        tracing::error!(
                            id = spec.id,
                            %err,
                            "組み込みスターターレシピの構築に失敗しました"
                        );
                        return None;
                    }
                };
                let bytes = match recipe.to_file() {
                    Ok(b) => b,
                    Err(err) => {
                        tracing::error!(
                            id = spec.id,
                            %err,
                            "組み込みスターターレシピの書き出しに失敗しました"
                        );
                        return None;
                    }
                };
                match String::from_utf8(bytes) {
                    Ok(text) => Some((spec.id, text)),
                    Err(err) => {
                        tracing::error!(
                            id = spec.id,
                            %err,
                            "組み込みスターターレシピ JSON の UTF-8 変換に失敗しました"
                        );
                        None
                    }
                }
            })
            .collect()
    })
}

fn find_spec(id: &str) -> Option<&'static StarterSpec> {
    STARTERS.iter().find(|s| s.id == id)
}

/// 組み込みスターターレシピの一覧を返す（静的・読み取り専用）。
pub fn list_starters() -> Vec<StarterRecipeMeta> {
    STARTERS
        .iter()
        .map(|s| {
            let built = (s.build)(s).ok();
            s.to_meta(built.as_ref())
        })
        .collect()
}

/// 指定 ID の組み込みスターターレシピの正規 `.kurarecipe` JSON（既存 7 種は `schema: 1`、M32a 2 種は `schema: 2`）を返す。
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

/// 組み込みスターターレシピ `id` を `Engine::load_recipe` 検証のうえ単一の書込トランザクションでマイレシピへ追加し、
/// 追加後の要約を返す。同名レシピが既に存在する場合は `… (2)`, `… (3)` のように重複しない名前を原子的に採番する。
pub fn import_starter(db: &Db, runtime: &EngineRuntime, id: &str) -> Result<RecipeSummary> {
    let spec =
        find_spec(id).ok_or_else(|| CoreError::NotFound(format!("スターターレシピ {id}")))?;
    let raw_bytes: Vec<u8> = match starter_json(id) {
        Some(json) => json.as_bytes().to_vec(),
        None => (spec.build)(spec)?
            .to_file()
            .map_err(|e| from_engine("スターターレシピを書き出せません", e))?,
    };
    let loaded = runtime
        .preview(|e| e.load_recipe(&raw_bytes))
        .map_err(|e| from_engine("スターターレシピを読み込めません", e))?;
    let base_recipe = loaded.recipe;
    let base_name = spec.name;

    db.write(move |tx| {
        let existing: HashSet<String> = recipes::list(tx)?.into_iter().map(|r| r.name).collect();
        let name = unique_name(base_name, &existing);
        let (name, description) = recipes::normalize(&name, &base_recipe.description)?;
        let recipe = Recipe {
            name,
            description,
            ..base_recipe
        };
        let new_id = recipes::insert(tx, &recipe, crate::time::now_ms())?;
        recipes::list(tx)?
            .into_iter()
            .find(|r| r.id == new_id)
            .ok_or_else(|| CoreError::NotFound(format!("取り込んだレシピ {new_id}")))
    })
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
    use crate::edit::editor::{
        EditorEnv, ImageViewport, OpenRequest, Step, Viewport, head_graph, head_graph_for_recipe,
        open_recipe, step,
    };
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
        assert_eq!(starters.len(), 10);

        let engine = Engine::new().unwrap();
        let v2_ids = [
            "subject-cutout-trim-png",
            "hq-cutout-trim-png",
            "audio-trim-lufs14-ogg",
        ];
        for meta in &starters {
            let raw = starter_json(meta.id).expect("starter_json exists");
            let v: serde_json::Value = serde_json::from_str(raw).unwrap();
            assert_eq!(v["kura"], "recipe");
            let expect_schema = if v2_ids.contains(&meta.id) {
                u64::from(RECIPE_SCHEMA)
            } else {
                1u64
            };
            assert_eq!(v["schema"], expect_schema, "starter {}", meta.id);
            if expect_schema == 1 {
                assert!(v.get("mlInputs").is_none(), "{}", meta.id);
                assert!(v.get("preSteps").is_none(), "{}", meta.id);
            }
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
    fn acceptance_sprite_grid_16_preserves_all_cells_on_padded_offset_zero_sheet() {
        let engine = Engine::new().unwrap();
        let recipe = engine
            .load_recipe(starter_json("sprite-grid-16").unwrap().as_bytes())
            .unwrap()
            .recipe;

        // 回帰：標準の offset=(0,0)・16px×4 コマ（幅 64px）で左右 2px の透明余白があるスプライトシート。
        // 4 コマそれぞれに異なる色のドットを置き、両端のコマを含め 4 コマすべてが欠落せず保持されることを検証する。
        let (w, h) = (64u32, 16u32);
        let mut buf = vec![0u8; (w * h * 4) as usize];
        let cell_colors = [
            [255u8, 0, 0, 255],
            [0, 255, 0, 255],
            [0, 0, 255, 255],
            [255, 255, 0, 255],
        ];
        for (cell_idx, color) in cell_colors.iter().enumerate() {
            let x0 = (cell_idx as u32) * 16 + 2;
            let x1 = (cell_idx as u32) * 16 + 14;
            for y in 2..14 {
                for x in x0..x1 {
                    let idx = ((y * w + x) * 4) as usize;
                    buf[idx..idx + 4].copy_from_slice(color);
                }
            }
        }
        let sheet = Value::Image(Arc::new(Image {
            px: Raster::from_rows(w, h, PixelFormat::Rgba8, None, &buf).unwrap(),
            meta: ImageMeta::default(),
        }));
        let facts = Facts {
            grid: Some(GridParam {
                cell_w: 16,
                cell_h: 16,
                offset_x: 0,
                offset_y: 0,
                gap_x: 0,
                gap_y: 0,
            }),
            ..Facts::default()
        };
        let out = render_recipe(&engine, &recipe, sheet.clone(), &facts);
        assert!(out.warnings.is_empty(), "warnings: {:?}", out.warnings);
        let Value::Image(img) = &out.outputs[0].value else {
            panic!("expected Image");
        };
        assert_eq!((img.px.width(), img.px.height()), (64, 16));
        let grid = img.meta.grid.expect("grid metadata preserved");
        assert_eq!(
            grid,
            Grid {
                cell_w: 16,
                cell_h: 16,
                offset_x: 0,
                offset_y: 0,
                gap_x: 0,
                gap_y: 0,
            }
        );
        // 4 コマすべてがシート内に収まり、両端コマ（0 番目・3 番目）の画素も完全維持される
        let cols = (img.px.width() - grid.offset_x + grid.gap_x) / (grid.cell_w + grid.gap_x);
        assert_eq!(cols, 4, "4 コマすべてが維持されること");
        assert_eq!(img.px.pixel(2, 2), Some(&cell_colors[0][..]));
        assert_eq!(img.px.pixel(61, 13), Some(&cell_colors[3][..]));

        // グリッド設定が無いアイテムは一括（instantiate）では BindError::Missing で綺麗に拒否される
        let base = Graph::new_single();
        let shapes = BTreeMap::from([(InputId(0), sheet.shape())]);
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

    /// 回帰（Codex M4）：バインディング付きスターター（`sfx-fade-inout`・`sprite-grid-16`）の
    /// 見本編集（`open_recipe`）と一括実行（`Engine::instantiate`）がビット単位で一致すること。
    /// 特に 8 kHz / 100 ms（800 フレーム）音声では生パラメータ（480 / 1440）だとコンパイル失敗するが、
    /// 見本編集時に `Source::Time` を解決して 80 / 240 フレームで成功・一致することを検証する。
    #[test]
    fn bound_starters_sample_edit_matches_batch_and_has_concrete_defaults() {
        let env = Env::new();
        let rt = runtime(&env);
        let codecs = CodecSet::pinned();
        let engine = Engine::new().unwrap();
        let eenv = EditorEnv {
            library: &env.lib,
            jobs: &env.jobs,
            engine: &env.engine,
        };

        // 1. sfx-fade-inout × 8 kHz / 100 ms（800 フレーム）音声
        let fade_summary = import_starter(env.lib.db(), &rt, "sfx-fade-inout").unwrap();
        let fade_stored = recipes::get(env.lib.db(), &rt, fade_summary.id).unwrap();
        let short_8k = Value::Audio(Arc::new(
            Audio::new(
                8_000,
                vec![Arc::new(vec![0.6f32; 800])],
                AudioMeta::default(),
            )
            .unwrap(),
        ));
        let (wav_bytes, _) = codecs
            .encode_bytes(&short_8k, "wav", &json!({}), &NoMonitor)
            .unwrap();
        let (audio_item, _) = add_item(&env.lib, &wav_bytes, "wav", "sfx_8k");
        env.lib
            .db()
            .write(move |tx| {
                tx.execute(
                    "UPDATE items SET kind = 'audio' WHERE id = ?1",
                    [audio_item],
                )?;
                Ok(())
            })
            .unwrap();
        let opened_audio = open_recipe(
            &eenv,
            &OpenRequest {
                item_id: audio_item,
                from_draft: false,
                flatten_layers: false,
                viewport: Viewport::audio_idle(),
            },
            fade_summary.id,
        )
        .unwrap();
        let ed_audio = env.engine.editor_for(&opened_audio.session).unwrap();
        let (ed_g, ed_out, ed_in, ed_sh) = ed_audio.snapshot_head_for_test();
        assert_eq!(ed_g.nodes[0].params["fadeIn"], json!(80));
        assert_eq!(ed_g.nodes[0].params["fadeOut"], json!(240));
        let ed_plan = engine.compile(&ed_g, &ed_sh).unwrap();
        let ed_val = engine
            .render(&ed_plan, &ed_in, &NoMonitor)
            .unwrap()
            .outputs
            .into_iter()
            .find(|o| o.id == ed_out)
            .unwrap()
            .value;

        let (dec_audio, _) = codecs
            .decode(
                &mut Cursor::new(&wav_bytes),
                "wav",
                &DecodeOptions::default(),
                &Default::default(),
                &NoMonitor,
            )
            .unwrap();
        let b_shapes = BTreeMap::from([(InputId(0), dec_audio.shape())]);
        let b_inst = engine
            .instantiate(
                &Graph::new_single(),
                &fade_stored.recipe,
                &b_shapes,
                &Facts::default(),
            )
            .unwrap();
        let b_plan = engine.compile(&b_inst.graph, &b_shapes).unwrap();
        let b_val = engine
            .render(
                &b_plan,
                &BTreeMap::from([(
                    InputId(0),
                    InputValue {
                        value: dec_audio,
                        source: Digest(*blake3::hash(&wav_bytes).as_bytes()),
                    },
                )]),
                &NoMonitor,
            )
            .unwrap()
            .outputs[0]
            .value
            .clone();
        assert_eq!(ed_val.digest().unwrap(), b_val.digest().unwrap());

        // 2. sprite-grid-16 × 素材のグリッド設定あり（32×32）-> 見本編集とバッチが完全一致
        let grid_summary = import_starter(env.lib.db(), &rt, "sprite-grid-16").unwrap();
        let grid_stored = recipes::get(env.lib.db(), &rt, grid_summary.id).unwrap();
        let sheet_val = padded_rgba8_image(64, 32, 2, [40, 180, 220, 255], None);
        let (png_bytes, _) = codecs
            .encode_bytes(&sheet_val, "png", &json!({}), &NoMonitor)
            .unwrap();
        let (sheet_with_grid, _) = add_item(&env.lib, &png_bytes, "png", "sheet_with_grid");
        env.lib
            .db()
            .write(move |tx| {
                tx.execute(
                    "UPDATE items SET width = 64, height = 32 WHERE id = ?1",
                    [sheet_with_grid],
                )?;
                crate::asset::set_settings(
                    tx,
                    &[sheet_with_grid],
                    &crate::asset::SettingsPatch {
                        grid: Some(crate::asset::Change::Set(crate::asset::GridSetting {
                            cell_w: 32,
                            cell_h: 32,
                            offset_x: 0,
                            offset_y: 0,
                            gap_x: 0,
                            gap_y: 0,
                            count: None,
                        })),
                        ..Default::default()
                    },
                    crate::time::now_ms(),
                )?;
                Ok(())
            })
            .unwrap();

        let ivp = Viewport::Image(ImageViewport {
            scale: 1.0,
            interacting: false,
            rect: None,
            frame: 0,
            focus: None,
        });
        let opened_grid = open_recipe(
            &eenv,
            &OpenRequest {
                item_id: sheet_with_grid,
                from_draft: false,
                flatten_layers: false,
                viewport: ivp.clone(),
            },
            grid_summary.id,
        )
        .unwrap();
        let ed_grid = env.engine.editor_for(&opened_grid.session).unwrap();
        let (eg, eout, ein, esh) = ed_grid.snapshot_head_for_test();
        assert_eq!(eg.nodes[0].params["grid"]["cellW"], json!(32));
        assert_eq!(eg.nodes[0].params["grid"]["cellH"], json!(32));
        let e_plan = engine.compile(&eg, &esh).unwrap();
        let e_img = engine
            .render(&e_plan, &ein, &NoMonitor)
            .unwrap()
            .outputs
            .into_iter()
            .find(|o| o.id == eout)
            .unwrap()
            .value;

        let (dec_png, _) = codecs
            .decode(
                &mut Cursor::new(&png_bytes),
                "png",
                &DecodeOptions::default(),
                &Default::default(),
                &NoMonitor,
            )
            .unwrap();
        let g_facts = env
            .lib
            .db()
            .read(|c| crate::edit::batch::facts_of(c, sheet_with_grid))
            .unwrap();
        let g_shapes = BTreeMap::from([(InputId(0), dec_png.shape())]);
        let g_inst = engine
            .instantiate(
                &Graph::new_single(),
                &grid_stored.recipe,
                &g_shapes,
                &g_facts,
            )
            .unwrap();
        let g_plan = engine.compile(&g_inst.graph, &g_shapes).unwrap();
        let b_img = engine
            .render(
                &g_plan,
                &BTreeMap::from([(
                    InputId(0),
                    InputValue {
                        value: dec_png,
                        source: Digest(*blake3::hash(&png_bytes).as_bytes()),
                    },
                )]),
                &NoMonitor,
            )
            .unwrap()
            .outputs[0]
            .value
            .clone();
        assert_eq!(e_img.digest().unwrap(), b_img.digest().unwrap());

        // 3. sprite-grid-16 × 素材のグリッド設定なし -> null ではなく具体的な 16×16 既定値で開ける
        let sheet_no_grid_val = padded_rgba8_image(64, 32, 2, [220, 120, 40, 255], None);
        let (png_bytes_no_grid, _) = codecs
            .encode_bytes(&sheet_no_grid_val, "png", &json!({}), &NoMonitor)
            .unwrap();
        let (sheet_no_grid, _) = add_item(&env.lib, &png_bytes_no_grid, "png", "sheet_no_grid");
        let opened_default = open_recipe(
            &eenv,
            &OpenRequest {
                item_id: sheet_no_grid,
                from_draft: false,
                flatten_layers: false,
                viewport: ivp,
            },
            grid_summary.id,
        )
        .unwrap();
        let ed_def = env.engine.editor_for(&opened_default.session).unwrap();
        let (dg, _, _, _) = ed_def.snapshot_head_for_test();
        assert_eq!(dg.nodes[0].params["grid"]["cellW"], json!(16));
        assert_eq!(dg.nodes[0].params["grid"]["cellH"], json!(16));
    }

    /// 回帰（Codex H2）：複数スレッドから同時に `import_starter` を呼んでも単一の書込トランザクションで
    /// 原子的に重複名採番され、同名レシピが 2 件入る TOCTOU 競合が起きないこと。
    #[test]
    fn concurrent_import_starter_assigns_strictly_unique_names_atomically() {
        let env = Env::new();
        let rt = runtime(&env);
        let threads = 6usize;
        let barrier = std::sync::Barrier::new(threads);
        let mut names: Vec<String> = std::thread::scope(|s| {
            let handles: Vec<_> = (0..threads)
                .map(|_| {
                    let db = env.lib.db();
                    let rt = rt.clone();
                    let b = &barrier;
                    s.spawn(move || {
                        b.wait();
                        import_starter(db, &rt, "lossless-webp").unwrap().name
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        names.sort();
        let mut expected = vec![
            "可逆 WebP 変換".to_string(),
            "可逆 WebP 変換 (2)".to_string(),
            "可逆 WebP 変換 (3)".to_string(),
            "可逆 WebP 変換 (4)".to_string(),
            "可逆 WebP 変換 (5)".to_string(),
            "可逆 WebP 変換 (6)".to_string(),
        ];
        expected.sort();
        assert_eq!(names, expected);
    }

    /// 回帰（再レビュー #1）：見本編集でバインディング解決して開いたレシピを無編集のまま保存すると
    /// 元の見本リテラルとバインディングが 1 ビットも変わらず復元され（ADR-200 ラウンドトリップ維持）、
    /// 手動編集またはバインディング解除した場合は新しい値が保存されること。
    #[test]
    fn open_recipe_preserves_original_literals_on_untouched_roundtrip_and_keeps_user_edits() {
        use kura_engine::session::{CommitMode, Edit};

        let env = Env::new();
        let rt = runtime(&env);
        let codecs = CodecSet::pinned();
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

        // 1. sprite-grid-16（既定 16×16）を 32×32 設定の画像で開いて無編集保存 -> 16×16 のまま一致
        let grid_summary = import_starter(env.lib.db(), &rt, "sprite-grid-16").unwrap();
        let grid_before = recipes::get(env.lib.db(), &rt, grid_summary.id).unwrap();
        let sheet_val = padded_rgba8_image(64, 32, 2, [40, 180, 220, 255], None);
        let (png_bytes, _) = codecs
            .encode_bytes(&sheet_val, "png", &json!({}), &NoMonitor)
            .unwrap();
        let (img_id, _) = add_item(&env.lib, &png_bytes, "png", "sheet_32");
        env.lib
            .db()
            .write(move |tx| {
                tx.execute(
                    "UPDATE items SET width = 64, height = 32 WHERE id = ?1",
                    [img_id],
                )?;
                crate::asset::set_settings(
                    tx,
                    &[img_id],
                    &crate::asset::SettingsPatch {
                        grid: Some(crate::asset::Change::Set(crate::asset::GridSetting {
                            cell_w: 32,
                            cell_h: 32,
                            offset_x: 0,
                            offset_y: 0,
                            gap_x: 0,
                            gap_y: 0,
                            count: None,
                        })),
                        ..Default::default()
                    },
                    crate::time::now_ms(),
                )?;
                Ok(())
            })
            .unwrap();

        let opened = open_recipe(
            &eenv,
            &OpenRequest {
                item_id: img_id,
                from_draft: false,
                flatten_layers: false,
                viewport: ivp.clone(),
            },
            grid_summary.id,
        )
        .unwrap();
        let info = opened.recipe.clone().unwrap();
        // ライブプレビュー上は 32×32 に解決されている
        let live = head_graph(&eenv, &opened.session).unwrap();
        assert_eq!(live.nodes[0].params["grid"]["cellW"], json!(32));

        // 無編集保存 -> 既定リテラル 16×16 とバインディングが完全一致（ADR-200）
        let back = head_graph_for_recipe(&eenv, &opened.session, &info.bindings).unwrap();
        let keep: Vec<NodeId> = back.nodes.iter().map(|n| n.id).collect();
        recipes::replace_from_editor(
            env.lib.db(),
            &rt,
            grid_summary.id,
            recipes::EditorPick {
                graph: &back,
                keep: &keep,
                with_format: info.with_format,
                bindings: info.bindings.clone(),
                pre_steps: info.pre_steps.clone(),
            },
        )
        .unwrap();
        let grid_after = recipes::get(env.lib.db(), &rt, grid_summary.id).unwrap();
        assert_eq!(grid_after.recipe, grid_before.recipe);

        // バインディングを外して保存した場合 -> 見本の解決値 32×32 がそのまま残る
        let copy_summary = import_starter(env.lib.db(), &rt, "sprite-grid-16").unwrap();
        let opened_unbind = open_recipe(
            &eenv,
            &OpenRequest {
                item_id: img_id,
                from_draft: false,
                flatten_layers: false,
                viewport: ivp.clone(),
            },
            copy_summary.id,
        )
        .unwrap();
        let back_unbound = head_graph_for_recipe(&eenv, &opened_unbind.session, &[]).unwrap();
        let keep_u: Vec<NodeId> = back_unbound.nodes.iter().map(|n| n.id).collect();
        recipes::replace_from_editor(
            env.lib.db(),
            &rt,
            copy_summary.id,
            recipes::EditorPick {
                graph: &back_unbound,
                keep: &keep_u,
                with_format: false,
                bindings: Vec::new(),
                pre_steps: Vec::new(),
            },
        )
        .unwrap();
        let unbound_stored = recipes::get(env.lib.db(), &rt, copy_summary.id).unwrap();
        assert_eq!(
            unbound_stored.recipe.graph.nodes[0].params["grid"]["cellW"],
            json!(32)
        );

        // 手動編集して保存した場合 -> 編集値（64×32）が保存される
        let opened_edit = open_recipe(
            &eenv,
            &OpenRequest {
                item_id: img_id,
                from_draft: false,
                flatten_layers: false,
                viewport: ivp.clone(),
            },
            grid_summary.id,
        )
        .unwrap();
        let edit_info = opened_edit.recipe.clone().unwrap();
        let grid_node = head_graph(&eenv, &opened_edit.session).unwrap().nodes[0].id;
        step(
            &eenv,
            &opened_edit.session,
            vec![Step::Commit {
                edit: Edit::SetParams {
                    node: grid_node,
                    params: json!({
                        "grid": {
                            "cellW": 64,
                            "cellH": 32,
                            "offsetX": 0,
                            "offsetY": 0,
                            "gapX": 0,
                            "gapY": 0
                        }
                    }),
                },
                mode: CommitMode::Step,
            }],
            &ivp,
        )
        .unwrap();
        let back_edited =
            head_graph_for_recipe(&eenv, &opened_edit.session, &edit_info.bindings).unwrap();
        let keep_e: Vec<NodeId> = back_edited.nodes.iter().map(|n| n.id).collect();
        recipes::replace_from_editor(
            env.lib.db(),
            &rt,
            grid_summary.id,
            recipes::EditorPick {
                graph: &back_edited,
                keep: &keep_e,
                with_format: edit_info.with_format,
                bindings: edit_info.bindings.clone(),
                pre_steps: edit_info.pre_steps.clone(),
            },
        )
        .unwrap();
        let grid_edited = recipes::get(env.lib.db(), &rt, grid_summary.id).unwrap();
        assert_eq!(
            grid_edited.recipe.graph.nodes[0].params["grid"]["cellW"],
            json!(64)
        );
        assert_eq!(grid_edited.recipe.bindings, grid_before.recipe.bindings);

        // 2. sfx-fade-inout（既定 480 / 1440）を 8 kHz・44.1 kHz 音声で開いて無編集保存 -> 480 / 1440 のまま完全一致
        let fade_summary = import_starter(env.lib.db(), &rt, "sfx-fade-inout").unwrap();
        let fade_before = recipes::get(env.lib.db(), &rt, fade_summary.id).unwrap();
        for (idx, (rate, frames, want_in, want_out)) in [
            (8_000u32, 800usize, 80u64, 240u64),
            (44_100u32, 22_050usize, 441u64, 1_323u64),
        ]
        .into_iter()
        .enumerate()
        {
            let audio_val = Value::Audio(Arc::new(
                Audio::new(
                    rate,
                    vec![Arc::new(vec![0.5f32; frames])],
                    AudioMeta::default(),
                )
                .unwrap(),
            ));
            let (wav, _) = codecs
                .encode_bytes(&audio_val, "wav", &json!({}), &NoMonitor)
                .unwrap();
            let (aid, _) = add_item(&env.lib, &wav, "wav", &format!("sfx_{idx}"));
            env.lib
                .db()
                .write(move |tx| {
                    tx.execute("UPDATE items SET kind = 'audio' WHERE id = ?1", [aid])?;
                    Ok(())
                })
                .unwrap();

            let opened_a = open_recipe(
                &eenv,
                &OpenRequest {
                    item_id: aid,
                    from_draft: false,
                    flatten_layers: false,
                    viewport: Viewport::audio_idle(),
                },
                fade_summary.id,
            )
            .unwrap();
            let ainfo = opened_a.recipe.clone().unwrap();
            let live_a = head_graph(&eenv, &opened_a.session).unwrap();
            assert_eq!(live_a.nodes[0].params["fadeIn"], json!(want_in));
            assert_eq!(live_a.nodes[0].params["fadeOut"], json!(want_out));

            let back_a = head_graph_for_recipe(&eenv, &opened_a.session, &ainfo.bindings).unwrap();
            let keep_a: Vec<NodeId> = back_a.nodes.iter().map(|n| n.id).collect();
            recipes::replace_from_editor(
                env.lib.db(),
                &rt,
                fade_summary.id,
                recipes::EditorPick {
                    graph: &back_a,
                    keep: &keep_a,
                    with_format: ainfo.with_format,
                    bindings: ainfo.bindings.clone(),
                    pre_steps: ainfo.pre_steps.clone(),
                },
            )
            .unwrap();
            let fade_after = recipes::get(env.lib.db(), &rt, fade_summary.id).unwrap();
            assert_eq!(fade_after.recipe, fade_before.recipe);

            // 44.1 kHz ケースで fadeIn のみ 200 に編集して保存 -> fadeIn は 200、未編集の fadeOut は 1440 に戻る
            if rate == 44_100 {
                let fade_node = live_a.nodes[0].id;
                step(
                    &eenv,
                    &opened_a.session,
                    vec![Step::Commit {
                        edit: Edit::SetParams {
                            node: fade_node,
                            params: json!({
                                "fadeIn": 200,
                                "fadeOut": want_out,
                                "curve": "equalPower"
                            }),
                        },
                        mode: CommitMode::Step,
                    }],
                    &Viewport::audio_idle(),
                )
                .unwrap();
                let back_partial =
                    head_graph_for_recipe(&eenv, &opened_a.session, &ainfo.bindings).unwrap();
                let keep_p: Vec<NodeId> = back_partial.nodes.iter().map(|n| n.id).collect();
                recipes::replace_from_editor(
                    env.lib.db(),
                    &rt,
                    fade_summary.id,
                    recipes::EditorPick {
                        graph: &back_partial,
                        keep: &keep_p,
                        with_format: ainfo.with_format,
                        bindings: ainfo.bindings.clone(),
                        pre_steps: ainfo.pre_steps.clone(),
                    },
                )
                .unwrap();
                let fade_partial = recipes::get(env.lib.db(), &rt, fade_summary.id).unwrap();
                assert_eq!(
                    fade_partial.recipe.graph.nodes[0].params["fadeIn"],
                    json!(200)
                );
                assert_eq!(
                    fade_partial.recipe.graph.nodes[0].params["fadeOut"],
                    json!(1_440)
                );
            }
        }
    }

    /// 回帰（再レビュー #2）：`OutOfRange`（300 ms 音声に `Time { ms: 500, End }`）でも `open_recipe` が
    /// 失敗せず元の見本リテラルで開け、複数バインディングの片方が未設定（`Missing`）でも
    /// 解決可能なもう片方（`Time`）は正しく解決されること。
    #[test]
    fn open_recipe_selectively_resolves_bindings_on_out_of_range_and_partial_missing() {
        let env = Env::new();
        let rt = runtime(&env);
        let codecs = CodecSet::pinned();
        let eenv = EditorEnv {
            library: &env.lib,
            jobs: &env.jobs,
            engine: &env.engine,
        };

        // 1. Time { ms: 500, End } を 300 ms（8 kHz = 2,400 フレーム）音声で open_recipe -> OutOfRange でも失敗せず開ける
        let mut g_oor = Graph::new_single();
        g_oor
            .push_linear("audio.trim", 1, json!({ "start": 0, "end": 100 }), 0)
            .unwrap();
        let r_oor = Recipe::new(
            "末尾500ms手前まで".into(),
            "".into(),
            RecipeKind::Each,
            g_oor,
            vec![Binding {
                node: NodeId(1),
                param: "end".into(),
                part: None,
                from: Source::Time {
                    ms: 500,
                    anchor: TimeAnchor::End,
                },
            }],
        )
        .unwrap();
        let (oor_id, _) = recipes::import(env.lib.db(), &rt, &r_oor.to_file().unwrap()).unwrap();
        let oor_before = recipes::get(env.lib.db(), &rt, oor_id).unwrap();

        let audio_300ms = Value::Audio(Arc::new(
            Audio::new(
                8_000,
                vec![Arc::new(vec![0.4f32; 2_400])],
                AudioMeta::default(),
            )
            .unwrap(),
        ));
        let (wav_300, _) = codecs
            .encode_bytes(&audio_300ms, "wav", &json!({}), &NoMonitor)
            .unwrap();
        let (item_300, _) = add_item(&env.lib, &wav_300, "wav", "short_300ms");
        env.lib
            .db()
            .write(move |tx| {
                tx.execute("UPDATE items SET kind = 'audio' WHERE id = ?1", [item_300])?;
                Ok(())
            })
            .unwrap();

        let opened_oor = open_recipe(
            &eenv,
            &OpenRequest {
                item_id: item_300,
                from_draft: false,
                flatten_layers: false,
                viewport: Viewport::audio_idle(),
            },
            oor_id,
        )
        .unwrap();
        let oor_info = opened_oor.recipe.clone().unwrap();
        let live_oor = head_graph(&eenv, &opened_oor.session).unwrap();
        assert_eq!(live_oor.nodes[0].params["end"], json!(100));

        // 無編集保存 -> 元のレシピと完全一致
        let back_oor =
            head_graph_for_recipe(&eenv, &opened_oor.session, &oor_info.bindings).unwrap();
        let keep_oor: Vec<NodeId> = back_oor.nodes.iter().map(|n| n.id).collect();
        recipes::replace_from_editor(
            env.lib.db(),
            &rt,
            oor_id,
            recipes::EditorPick {
                graph: &back_oor,
                keep: &keep_oor,
                with_format: oor_info.with_format,
                bindings: oor_info.bindings.clone(),
                pre_steps: oor_info.pre_steps.clone(),
            },
        )
        .unwrap();
        assert_eq!(
            recipes::get(env.lib.db(), &rt, oor_id).unwrap().recipe,
            oor_before.recipe
        );

        // 2. 複数バインディング（Node 1: audio.fade の Time(10ms/30ms) + Node 2: audio.set_loop の SettingKey::Loop）
        //    8 kHz / 100 ms（800 フレーム、ループ未設定）で開くと Missing のループだけ既定値へ落とし、
        //    Time バインディング（80 / 240 フレーム）は選択的に解決されること
        let mut g_multi = Graph::new_single();
        g_multi
            .push_linear(
                "audio.fade",
                1,
                json!({ "fadeIn": 480, "fadeOut": 1440, "curve": "equalPower" }),
                0,
            )
            .unwrap();
        g_multi
            .push_linear("audio.set_loop", 1, json!({ "loop": null }), 0)
            .unwrap();
        let r_multi = Recipe::new(
            "フェード＋ループ".into(),
            "".into(),
            RecipeKind::Each,
            g_multi,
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
                Binding {
                    node: NodeId(2),
                    param: "loop".into(),
                    part: None,
                    from: Source::Setting {
                        key: SettingKey::Loop,
                    },
                },
            ],
        )
        .unwrap();
        let (multi_id, _) =
            recipes::import(env.lib.db(), &rt, &r_multi.to_file().unwrap()).unwrap();
        let multi_before = recipes::get(env.lib.db(), &rt, multi_id).unwrap();

        let audio_100ms = Value::Audio(Arc::new(
            Audio::new(
                8_000,
                vec![Arc::new(vec![0.4f32; 800])],
                AudioMeta::default(),
            )
            .unwrap(),
        ));
        let (wav_100, _) = codecs
            .encode_bytes(&audio_100ms, "wav", &json!({}), &NoMonitor)
            .unwrap();
        let (item_100, _) = add_item(&env.lib, &wav_100, "wav", "short_100ms");
        env.lib
            .db()
            .write(move |tx| {
                tx.execute("UPDATE items SET kind = 'audio' WHERE id = ?1", [item_100])?;
                Ok(())
            })
            .unwrap();

        let opened_m = open_recipe(
            &eenv,
            &OpenRequest {
                item_id: item_100,
                from_draft: false,
                flatten_layers: false,
                viewport: Viewport::audio_idle(),
            },
            multi_id,
        )
        .unwrap();
        let m_info = opened_m.recipe.clone().unwrap();
        let live_m = head_graph(&eenv, &opened_m.session).unwrap();
        assert_eq!(live_m.nodes[0].params["fadeIn"], json!(80));
        assert_eq!(live_m.nodes[0].params["fadeOut"], json!(240));
        assert_eq!(live_m.nodes[1].params["loop"], json!(null));

        // 無編集保存 -> 元のリテラル 480 / 1440 と 3 バインディングが完全一致
        let back_m = head_graph_for_recipe(&eenv, &opened_m.session, &m_info.bindings).unwrap();
        let keep_m: Vec<NodeId> = back_m.nodes.iter().map(|n| n.id).collect();
        recipes::replace_from_editor(
            env.lib.db(),
            &rt,
            multi_id,
            recipes::EditorPick {
                graph: &back_m,
                keep: &keep_m,
                with_format: m_info.with_format,
                bindings: m_info.bindings.clone(),
                pre_steps: m_info.pre_steps.clone(),
            },
        )
        .unwrap();
        assert_eq!(
            recipes::get(env.lib.db(), &rt, multi_id).unwrap().recipe,
            multi_before.recipe
        );
    }
}
