//! M29-3：3D `.glb` 詳細検査・`KMSH` v1 バイナリパック・`ViewDir::Orbit` の決定性テスト。

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use kura_engine::model::{
    GlbBuilder, INTERACTIVE_MODEL_LIMITS, InteractiveModelLimits, KMSH_HEADER_BYTES, KMSH_MAGIC,
    KMSH_SUBMESH_BYTES, KMSH_TEXTURE_BYTES, KMSH_VERSION, KMSH_VERTEX_BYTES, MAX_DETAIL_LIST,
    ModelLimits, RenderOptions, ViewDir, build_interactive_mesh_pack, inspect_glb_details,
    load_scene, render, sample_glbs,
};
use kura_engine::value::{Image, ImageMeta, PixelFormat, Raster, Value};
use kura_engine::{EngineError, NoMonitor};
use serde_json::json;

fn sample(name: &str) -> Vec<u8> {
    sample_glbs()
        .unwrap()
        .into_iter()
        .find(|(n, _)| *n == name)
        .unwrap()
        .1
}

fn solid_png(rgba: [u8; 4], w: u32, h: u32) -> Vec<u8> {
    let px = rgba.repeat((w * h) as usize);
    let v = Value::Image(std::sync::Arc::new(Image {
        px: Raster::from_rows(w, h, PixelFormat::Rgba8, None, &px).unwrap(),
        meta: ImageMeta::default(),
    }));
    kura_engine::codec::CodecSet::pinned()
        .encode_bytes(&v, "png", &json!({}), &NoMonitor)
        .unwrap()
        .0
}

fn u32_at(bytes: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(bytes[off..off + 4].try_into().unwrap())
}

fn f32_at(bytes: &[u8], off: usize) -> f32 {
    f32::from_le_bytes(bytes[off..off + 4].try_into().unwrap())
}

#[test]
fn inspect_glb_details_reports_geometry_materials_animations_and_truncation() {
    let mut b = GlbBuilder::new();
    let pos = b.floats(&[0.0, 0.0, 0.0, 2.0, 0.0, 0.0, 0.0, 2.0, 0.0], "VEC3");
    let norm = b.floats(&[0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0], "VEC3");
    let uv = b.floats(&[0.0, 0.0, 1.0, 0.0, 0.0, 1.0], "VEC2");
    let col = b.floats(
        &[1.0, 0.0, 0.0, 1.0, 0.0, 1.0, 0.0, 1.0, 0.0, 0.0, 1.0, 1.0],
        "VEC4",
    );
    let img = b.image(&solid_png([255, 0, 0, 255], 2, 2), "image/png");
    let tex = b.texture(img, None);
    let mat = b.material(json!({
        "name": "Steel",
        "pbrMetallicRoughness": {
            "baseColorFactor": [0.8, 0.2, 0.1, 0.9],
            "metallicFactor": 0.75,
            "roughnessFactor": 0.3,
            "baseColorTexture": { "index": tex },
            "metallicRoughnessTexture": { "index": tex }
        },
        "normalTexture": { "index": tex },
        "emissiveFactor": [0.1, 0.2, 0.3],
        "alphaMode": "MASK",
        "doubleSided": true
    }));
    let mesh = b.mesh(vec![json!({
        "attributes": { "POSITION": pos, "NORMAL": norm, "TEXCOORD_0": uv, "COLOR_0": col },
        "material": mat
    })]);
    let node = b.node(json!({ "mesh": mesh }));
    b.root(node);
    b.set("extensionsUsed", json!(["KHR_materials_unlit"]));
    b.set(
        "animations",
        json!([
            { "name": "Idle", "channels": [{}, {}], "samplers": [{}] }
        ]),
    );
    let glb = b.build();

    let details = inspect_glb_details(&glb, &ModelLimits::default()).unwrap();
    assert_eq!(details.vertices, 3);
    assert_eq!(details.triangles, 1);
    assert_eq!(details.meshes, 1);
    assert_eq!(details.primitives, 1);
    assert_eq!(details.materials, 1);
    assert_eq!(details.textures, 1);
    assert_eq!(details.nodes, 1);
    assert_eq!(details.animations, 1);
    assert_eq!(details.skins, 0);
    assert_eq!(details.bounds_min, Some([0.0, 0.0, 0.0]));
    assert_eq!(details.bounds_max, Some([2.0, 2.0, 0.0]));
    assert!(details.has_normals && details.has_uvs && details.has_vertex_colors);
    assert!(details.interactive_eligible);
    assert_eq!(details.fallback_reason, None);
    assert_eq!(details.extensions_used, vec!["KHR_materials_unlit"]);
    assert!(
        !details.meshes_truncated && !details.materials_truncated && !details.animations_truncated
    );

    let m = &details.material_list[0];
    assert_eq!(m.name.as_deref(), Some("Steel"));
    assert_eq!(m.alpha_mode, "MASK");
    assert!(m.double_sided);
    assert!((m.metallic_factor - 0.75).abs() < 1e-5);
    assert!((m.roughness_factor - 0.3).abs() < 1e-5);
    assert!(m.has_base_color_texture && m.has_normal_texture && m.has_metallic_roughness_texture);

    assert_eq!(details.animation_list[0].name.as_deref(), Some("Idle"));
    assert_eq!(details.animation_list[0].channels, 2);
    assert_eq!(details.animation_list[0].samplers, 1);

    // 128 件を超えるメッシュ・材質・アニメーションは切り詰め印が立つ
    let mut big = GlbBuilder::new();
    let p = big.floats(&[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0], "VEC3");
    for i in 0..(MAX_DETAIL_LIST + 5) {
        big.material(json!({ "name": format!("mat-{i}") }));
        big.mesh(vec![json!({ "attributes": { "POSITION": p } })]);
    }
    let n = big.node(json!({ "mesh": 0 }));
    big.root(n);
    let anims: Vec<_> = (0..(MAX_DETAIL_LIST + 3))
        .map(|i| json!({ "name": format!("anim-{i}"), "channels": [], "samplers": [] }))
        .collect();
    big.set("animations", json!(anims));
    let d_big = inspect_glb_details(&big.build(), &ModelLimits::default()).unwrap();
    assert!(d_big.meshes_truncated && d_big.materials_truncated && d_big.animations_truncated);
    assert_eq!(d_big.mesh_list.len(), MAX_DETAIL_LIST);
    assert_eq!(d_big.material_list.len(), MAX_DETAIL_LIST);
    assert_eq!(d_big.animation_list.len(), MAX_DETAIL_LIST);

    // スキン付きは対話不可
    let mut skinned = GlbBuilder::new();
    let sp = skinned.floats(&[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0], "VEC3");
    let sm = skinned.mesh(vec![json!({ "attributes": { "POSITION": sp } })]);
    let sn = skinned.node(json!({ "mesh": sm, "skin": 0 }));
    skinned.root(sn);
    skinned.set("skins", json!([{}]));
    let d_skin = inspect_glb_details(&skinned.build(), &ModelLimits::default()).unwrap();
    assert!(!d_skin.interactive_eligible);
    assert_eq!(d_skin.fallback_reason.as_deref(), Some("unsupported"));
}

#[test]
fn build_interactive_mesh_pack_produces_aligned_kmsh_and_enforces_limits() {
    let pack =
        build_interactive_mesh_pack(&sample("textured_quad"), &INTERACTIVE_MODEL_LIMITS).unwrap();
    assert!(pack.len() >= KMSH_HEADER_BYTES);
    assert_eq!(&pack[..4], KMSH_MAGIC);
    assert_eq!(u32_at(&pack, 4), KMSH_VERSION);
    let submeshes = u32_at(&pack, 12);
    let textures = u32_at(&pack, 16);
    let total_verts = u32_at(&pack, 20);
    let total_indices = u32_at(&pack, 24);
    let declared_bytes = u32_at(&pack, 28) as usize;
    assert_eq!(submeshes, 1);
    assert_eq!(textures, 1);
    assert_eq!(total_verts, 4);
    assert_eq!(total_indices, 6);
    assert_eq!(declared_bytes, pack.len());

    let sm_off = KMSH_HEADER_BYTES;
    let v_off = u32_at(&pack, sm_off) as usize;
    let v_cnt = u32_at(&pack, sm_off + 4) as usize;
    let i_off = u32_at(&pack, sm_off + 8) as usize;
    let i_cnt = u32_at(&pack, sm_off + 12) as usize;
    assert_eq!(v_off % 4, 0);
    assert_eq!(i_off % 4, 0);
    assert_eq!(v_cnt, 4);
    assert_eq!(i_cnt, 6);

    // 頂点は単位球内に正規化され、法線も自動生成されて単位長
    for k in 0..v_cnt {
        let base = v_off + k * KMSH_VERTEX_BYTES;
        let x = f32_at(&pack, base);
        let y = f32_at(&pack, base + 4);
        let z = f32_at(&pack, base + 8);
        let nx = f32_at(&pack, base + 12);
        let ny = f32_at(&pack, base + 16);
        let nz = f32_at(&pack, base + 20);
        let r = (x * x + y * y + z * z).sqrt();
        let nlen = (nx * nx + ny * ny + nz * nz).sqrt();
        assert!(r <= 1.001, "vertex radius {r} > 1");
        assert!((nlen - 1.0).abs() < 1e-3, "normal len {nlen}");
    }

    let tex_off = KMSH_HEADER_BYTES + KMSH_SUBMESH_BYTES;
    let tw = u32_at(&pack, tex_off);
    let th = u32_at(&pack, tex_off + 4);
    let t_data_off = u32_at(&pack, tex_off + 8) as usize;
    let t_data_len = u32_at(&pack, tex_off + 12) as usize;
    assert_eq!(t_data_off % 4, 0);
    assert_eq!((tw, th), (2, 2));
    assert_eq!(t_data_len, 16);
    assert_eq!(t_data_off + t_data_len, pack.len());
    assert_eq!(KMSH_TEXTURE_BYTES, 16);

    // 上限超過は Limit エラーを返す（413 へ写される）
    let cube = sample("cube");
    let tight_verts = InteractiveModelLimits {
        max_vertices: 10,
        ..INTERACTIVE_MODEL_LIMITS
    };
    assert!(matches!(
        build_interactive_mesh_pack(&cube, &tight_verts),
        Err(EngineError::Limit(_))
    ));
    let tight_payload = InteractiveModelLimits {
        max_payload_bytes: 64,
        ..INTERACTIVE_MODEL_LIMITS
    };
    assert!(matches!(
        build_interactive_mesh_pack(&cube, &tight_payload),
        Err(EngineError::Limit(_))
    ));
    let tight_tex = InteractiveModelLimits {
        max_total_texture_bytes: 8,
        ..INTERACTIVE_MODEL_LIMITS
    };
    assert!(matches!(
        build_interactive_mesh_pack(&sample("textured_quad"), &tight_tex),
        Err(EngineError::Limit(_))
    ));
}

#[test]
fn orbit_view_is_deterministic_and_matches_preset_views() {
    let limits = ModelLimits::default();
    let scene = load_scene(&sample("cube"), &limits, &NoMonitor).unwrap();

    let render_view = |view: ViewDir| {
        let v = render(
            &scene,
            &RenderOptions {
                size: 64,
                samples: 2,
                view,
            },
            &limits,
            &NoMonitor,
        )
        .unwrap();
        let Value::Image(img) = v else { panic!() };
        img.px.to_rows().unwrap()
    };

    assert_eq!(
        render_view(ViewDir::Orbit {
            yaw_deg: 30,
            pitch_deg: 20
        }),
        render_view(ViewDir::ThreeQuarter)
    );
    assert_eq!(
        render_view(ViewDir::Orbit {
            yaw_deg: 0,
            pitch_deg: 0
        }),
        render_view(ViewDir::Front)
    );

    let left = render_view(ViewDir::Orbit {
        yaw_deg: -60,
        pitch_deg: 15,
    });
    let right = render_view(ViewDir::Orbit {
        yaw_deg: 60,
        pitch_deg: 15,
    });
    let left_again = render_view(ViewDir::Orbit {
        yaw_deg: -60,
        pitch_deg: 15,
    });
    assert_eq!(left, left_again);
    assert_ne!(left, right);
}
