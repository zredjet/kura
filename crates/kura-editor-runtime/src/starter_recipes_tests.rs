//! スターターレシピの見本編集（`open_recipe`）と一括実行（`Engine::instantiate`）の一致テスト。

use std::collections::BTreeMap;
use std::io::Cursor;
use std::sync::Arc;

use kura_core::edit::starter_recipes::import_starter;
use kura_core::edit::{EngineRuntime, recipes};
use kura_core_test_support::{EditTestEnv as Env, add_item};
use kura_engine::codec::CodecSet;
use kura_engine::doc::{DecodeOptions, Graph, InputId, NodeId};
use kura_engine::recipe::{Binding, Facts, Recipe, RecipeKind, SettingKey, Source, TimeAnchor};
use kura_engine::render::InputValue;
use kura_engine::session::{CommitMode, Edit};
use kura_engine::value::{Audio, AudioMeta, Image, ImageMeta, PixelFormat, Raster};
use kura_engine::{Digest, Engine, NoMonitor, Value};
use serde_json::json;

use crate::{
    EditorEnv, ImageViewport, OpenRequest, Step, Viewport, editor_for, head_graph,
    head_graph_for_recipe, open_recipe, step,
};

fn runtime(env: &Env) -> Arc<EngineRuntime> {
    env.engine.runtime().unwrap().clone()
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

/// エディタ見本（`open_recipe`）のグラフ出力と一括加工（`Engine::instantiate`）の出力が
/// 1 ビットも違わず完全に一致すること（決定性等価）。
#[test]
fn editor_and_batch_outputs_match_bit_for_bit() {
    let env = Env::new();
    let rt = runtime(&env);
    let codecs = CodecSet::pinned();

    let summary = import_starter(env.lib.db(), &rt, "pixel-art-trim-4x").unwrap();
    let stored = recipes::get(env.lib.db(), &rt, summary.id).unwrap();

    let src_val = padded_rgba8_image(12, 12, 2, [30, 140, 220, 255], None);
    let (png_bytes, _) = codecs
        .encode_bytes(&src_val, "png", &json!({}), &NoMonitor)
        .unwrap();
    let (item_id, _) = add_item(&env.lib, &png_bytes, "png", "sprite");

    let eenv = EditorEnv {
        storage: env.lib.editor_storage(),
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

    let editor = editor_for(&env.engine, &opened.session).unwrap();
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
#[test]
fn bound_starters_sample_edit_matches_batch_and_has_concrete_defaults() {
    let env = Env::new();
    let rt = runtime(&env);
    let codecs = CodecSet::pinned();
    let engine = Engine::new().unwrap();
    let eenv = EditorEnv {
        storage: env.lib.editor_storage(),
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
    let ed_audio = editor_for(&env.engine, &opened_audio.session).unwrap();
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
            kura_core::asset::set_settings(
                tx,
                &[sheet_with_grid],
                &kura_core::asset::SettingsPatch {
                    grid: Some(kura_core::asset::Change::Set(
                        kura_core::asset::GridSetting {
                            cell_w: 32,
                            cell_h: 32,
                            offset_x: 0,
                            offset_y: 0,
                            gap_x: 0,
                            gap_y: 0,
                            count: None,
                        },
                    )),
                    ..Default::default()
                },
                kura_core::time::now_ms(),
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
    let ed_grid = editor_for(&env.engine, &opened_grid.session).unwrap();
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
        .read(|c| kura_core::edit::batch::facts_of(c, sheet_with_grid))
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
    let ed_def = editor_for(&env.engine, &opened_default.session).unwrap();
    let (dg, _, _, _) = ed_def.snapshot_head_for_test();
    assert_eq!(dg.nodes[0].params["grid"]["cellW"], json!(16));
    assert_eq!(dg.nodes[0].params["grid"]["cellH"], json!(16));
}

/// 回帰（再レビュー #1）：見本編集でバインディング解決して開いたレシピを無編集のまま保存すると
/// 元の見本リテラルとバインディングが 1 ビットも変わらず復元され（ADR-200 ラウンドトリップ維持）、
/// 手動編集またはバインディング解除した場合は新しい値が保存されること。
#[test]
fn open_recipe_preserves_original_literals_on_untouched_roundtrip_and_keeps_user_edits() {
    let env = Env::new();
    let rt = runtime(&env);
    let codecs = CodecSet::pinned();
    let eenv = EditorEnv {
        storage: env.lib.editor_storage(),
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
            kura_core::asset::set_settings(
                tx,
                &[img_id],
                &kura_core::asset::SettingsPatch {
                    grid: Some(kura_core::asset::Change::Set(
                        kura_core::asset::GridSetting {
                            cell_w: 32,
                            cell_h: 32,
                            offset_x: 0,
                            offset_y: 0,
                            gap_x: 0,
                            gap_y: 0,
                            count: None,
                        },
                    )),
                    ..Default::default()
                },
                kura_core::time::now_ms(),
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
    let live = head_graph(&eenv, &opened.session).unwrap();
    assert_eq!(live.nodes[0].params["grid"]["cellW"], json!(32));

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

/// 回帰（再レビュー #2）：`OutOfRange` でも `open_recipe` が失敗せず元の見本リテラルで開け、
/// 複数バインディングの片方が未設定（`Missing`）でも解決可能なもう片方は正しく解決されること。
#[test]
fn open_recipe_selectively_resolves_bindings_on_out_of_range_and_partial_missing() {
    let env = Env::new();
    let rt = runtime(&env);
    let codecs = CodecSet::pinned();
    let eenv = EditorEnv {
        storage: env.lib.editor_storage(),
        jobs: &env.jobs,
        engine: &env.engine,
    };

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

    let back_oor = head_graph_for_recipe(&eenv, &opened_oor.session, &oor_info.bindings).unwrap();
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
    let (multi_id, _) = recipes::import(env.lib.db(), &rt, &r_multi.to_file().unwrap()).unwrap();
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
