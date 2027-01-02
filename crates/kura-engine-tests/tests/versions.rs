//! バージョンと作り直しの契約（docs/editing.md §8.4・§17 の E3・E5・E6・E7）。試験用の操作を登録したエンジンで確認する。
//!
//! 試験用の操作 `test.shift`（音声のサンプルに値を足す）：
//! - v1：`delta` を足す（結果を変える修正の前。旧バージョンとして残す）
//! - v2：`delta` の 2 倍を足す（修正後。のちに引数の名前だけ変えて v3 に移し、実装は消した）
//! - v3：`amount` の 2 倍を足す（今のバージョン。v2 の引数を移せる）
//!
//! 試験用の操作 `test.noise`：位置で決まる乱数（ChaCha8）を足す（E5 の、並び・件数に依存しないことの確認）。

// テストの補助関数は #[test] の外にあるので、テストと同じく unwrap などを許す（clippy.toml の allow-*-in-tests が届かない）
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::sync::Arc;

use kura_engine::doc::{Graph, InputId, compose};
use kura_engine::mapping::{SpaceMap, TimeMap};
use kura_engine::op::{
    Applied, ApplyCx, Example, InferCx, Inferred, Lift, MetaAccess, Numeric, Op, OpParams,
    ParamKind, ParamSchema, PortSpec, Registry, Resolved, Signature, Unit, spec,
};
use kura_engine::render::{Engine, InputValue};
use kura_engine::shape::{Shape, ValueKind};
use kura_engine::testgen::InputGen;
use kura_engine::value::{Audio, Value};
use kura_engine::{Digest, EngineError, Issues, Limits, NoMonitor};
use rand_chacha::rand_core::Rng;
use serde::{Deserialize, Serialize};
use serde_json::json;

const SIG: Signature = Signature {
    inputs: &[PortSpec {
        name: "audio",
        accepts: &[ValueKind::Audio],
        optional: false,
    }],
    lift: Lift::None,
    numeric: Numeric::Float,
    meta: MetaAccess::Map,
};

fn same_shape(inputs: &[Shape]) -> Result<Inferred, Issues> {
    Ok(Inferred {
        shape: inputs[0],
        space: SpaceMap::Identity,
        time: TimeMap::Identity,
        cost: 0,
    })
}

fn map_audio(
    input: &Value,
    cx: &ApplyCx<'_>,
    f: impl Fn(usize, usize, f32) -> f32,
) -> Result<Applied, EngineError> {
    cx.check()?;
    let Value::Audio(a) = input else {
        return Err(EngineError::Internal("音声ではありません".into()));
    };
    let planes = a
        .to_planes()
        .unwrap()
        .iter()
        .enumerate()
        .map(|(c, p)| {
            Arc::new(
                p.iter()
                    .enumerate()
                    .map(|(i, s)| f(c, i, *s))
                    .collect::<Vec<f32>>(),
            )
        })
        .collect();
    Ok(Applied::value(Value::Audio(Arc::new(Audio::new(
        a.rate(),
        planes,
        a.meta.clone(),
    )?))))
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DeltaParams {
    delta: f64,
}
impl OpParams for DeltaParams {
    fn schema() -> ParamSchema {
        ParamSchema {
            params: vec![spec(
                "delta",
                ParamKind::Float {
                    min: -1.0,
                    max: 1.0,
                    step: 0.01,
                },
                Unit::None,
                json!(0.0),
            )],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AmountParams {
    amount: f64,
}
impl OpParams for AmountParams {
    fn schema() -> ParamSchema {
        ParamSchema {
            params: vec![spec(
                "amount",
                ParamKind::Float {
                    min: -1.0,
                    max: 1.0,
                    step: 0.01,
                },
                Unit::None,
                json!(0.0),
            )],
        }
    }
}

fn example<P>(params: P) -> Vec<Example<P>> {
    vec![Example {
        name: "noise",
        params,
        inputs: vec![InputGen::AudioNoise {
            rate: 8_000,
            channels: 2,
            frames: 100,
            seed: 1,
        }],
    }]
}

/// v1：delta を足す（旧バージョン）。
struct ShiftV1;
impl Op for ShiftV1 {
    const ID: &'static str = "test.shift";
    const VERSION: u16 = 1;
    type Params = DeltaParams;
    fn signature() -> Signature {
        SIG
    }
    fn infer(_: &DeltaParams, inputs: &[Shape], _: &InferCx<'_>) -> Result<Inferred, Issues> {
        same_shape(inputs)
    }
    fn apply(
        p: &DeltaParams,
        inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Result<Applied, EngineError> {
        map_audio(inputs[0], cx, |_, _, s| (f64::from(s) + p.delta) as f32)
    }
    fn examples() -> Vec<Example<DeltaParams>> {
        example(DeltaParams { delta: 0.25 })
    }
}

/// v2：delta の 2 倍を足す（実装は消して、v3 の migrate で移す。ここでは期待値を作るためだけに使う）。
struct ShiftV2;
impl Op for ShiftV2 {
    const ID: &'static str = "test.shift";
    const VERSION: u16 = 2;
    type Params = DeltaParams;
    fn signature() -> Signature {
        SIG
    }
    fn infer(_: &DeltaParams, inputs: &[Shape], _: &InferCx<'_>) -> Result<Inferred, Issues> {
        same_shape(inputs)
    }
    fn apply(
        p: &DeltaParams,
        inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Result<Applied, EngineError> {
        map_audio(inputs[0], cx, |_, _, s| {
            (f64::from(s) + 2.0 * p.delta) as f32
        })
    }
    fn examples() -> Vec<Example<DeltaParams>> {
        example(DeltaParams { delta: 0.25 })
    }
}

/// v3：amount の 2 倍を足す（今のバージョン。v2 の引数を名前だけ変えて移す）。
struct ShiftV3;
impl Op for ShiftV3 {
    const ID: &'static str = "test.shift";
    const VERSION: u16 = 3;
    type Params = AmountParams;
    fn signature() -> Signature {
        SIG
    }
    fn infer(_: &AmountParams, inputs: &[Shape], _: &InferCx<'_>) -> Result<Inferred, Issues> {
        same_shape(inputs)
    }
    fn apply(
        p: &AmountParams,
        inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Result<Applied, EngineError> {
        map_audio(inputs[0], cx, |_, _, s| {
            (f64::from(s) + 2.0 * p.amount) as f32
        })
    }
    fn migrate(from: u16, raw: serde_json::Value) -> Result<serde_json::Value, String> {
        match from {
            2 => Ok(json!({ "amount": raw.get("delta").cloned().unwrap_or(json!(0.0)) })),
            _ => Err(format!("バージョン {from} からは移せません")),
        }
    }
    fn examples() -> Vec<Example<AmountParams>> {
        example(AmountParams { amount: 0.25 })
    }
}

/// 位置で決まる乱数を足す。
struct Noise;
impl Op for Noise {
    const ID: &'static str = "test.noise";
    const VERSION: u16 = 1;
    type Params = AmountParams;
    fn signature() -> Signature {
        SIG
    }
    fn infer(_: &AmountParams, inputs: &[Shape], _: &InferCx<'_>) -> Result<Inferred, Issues> {
        same_shape(inputs)
    }
    fn apply(
        p: &AmountParams,
        inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Result<Applied, EngineError> {
        let seed_cx = cx.seed;
        map_audio(inputs[0], cx, |c, i, s| {
            let mut r = kura_engine::determinism::rng_at(seed_cx, c as u64, i as u128);
            let n = f64::from(r.next_u32()) / 4_294_967_296.0 - 0.5;
            (f64::from(s) + p.amount * n) as f32
        })
    }
    fn examples() -> Vec<Example<AmountParams>> {
        example(AmountParams { amount: 0.1 })
    }
}

/// 登録表に操作を足す関数。
type Add = fn(&mut Registry) -> Result<(), String>;

fn engine_with(current: &[Add]) -> Engine {
    let mut r = Registry::empty();
    for add in current {
        add(&mut r).unwrap();
    }
    Engine::with_registry(r, Limits::default())
}

fn render(engine: &Engine, g: &Graph, input: &Value, source: Digest) -> Value {
    let plan = engine
        .compile(g, &BTreeMap::from([(InputId(0), input.shape())]))
        .unwrap();
    let mut out = engine
        .render(
            &plan,
            &BTreeMap::from([(
                InputId(0),
                InputValue {
                    value: input.clone(),
                    source,
                },
            )]),
            &NoMonitor,
        )
        .unwrap();
    out.outputs.swap_remove(0).value
}

fn doc(op: &str, v: u16, params: serde_json::Value) -> Graph {
    let mut g = Graph::new_single();
    g.push_linear(op, v, params, 0).unwrap();
    g
}

fn input() -> Value {
    InputGen::AudioNoise {
        rate: 8_000,
        channels: 2,
        frames: 500,
        seed: 9,
    }
    .generate()
    .unwrap()
}

/// 今の登録表：v1 は旧バージョン、v3 が今のバージョン（v2 の実装は消した）、test.noise。
fn today() -> Engine {
    engine_with(&[
        |r| r.add_current::<ShiftV3>(),
        |r| r.add_legacy::<ShiftV1>(),
        |r| r.add_current::<Noise>(),
    ])
}

/// E6：結果を変えた操作の旧バージョンのノードは、旧バージョンの実装で描かれる。
#[test]
fn legacy_nodes_render_with_the_legacy_implementation() {
    let then = engine_with(&[|r| r.add_current::<ShiftV1>()]);
    let g = doc("test.shift", 1, json!({ "delta": 0.25 }));
    assert_eq!(
        render(&today(), &g, &input(), Digest::default()),
        render(&then, &g, &input(), Digest::default())
    );
    assert!(
        matches!(today().registry().resolve("test.shift", 1, &json!({ "delta": 0.25 })), Ok(Resolved::Direct(i, _)) if i.version() == 1)
    );
}

/// E7：引数の形だけを変えて実装を消したバージョン（v2）は、今のバージョンへ移して描いても、当時の v2 の結果と同じ。
#[test]
fn migrated_versions_render_like_the_removed_implementation() {
    let then = engine_with(&[
        |r| r.add_current::<ShiftV2>(),
        |r| r.add_legacy::<ShiftV1>(),
    ]);
    let g = doc("test.shift", 2, json!({ "delta": 0.125 }));
    let now = today();
    assert!(
        matches!(now.registry().resolve("test.shift", 2, &json!({ "delta": 0.125 })), Ok(Resolved::Migrated(i, _)) if i.version() == 3)
    );
    assert_eq!(
        render(&now, &g, &input(), Digest::default()),
        render(&then, &g, &input(), Digest::default())
    );
    // 保存して読み直した文書でも同じ
    let reloaded = now.load(&g.to_canonical_json().unwrap()).unwrap();
    assert_eq!(
        render(&now, &reloaded, &input(), Digest::default()),
        render(&then, &g, &input(), Digest::default())
    );
    // 移せない古いバージョン・新しすぎるバージョンは読み込みで拒否する（E8）
    assert!(
        now.load(&doc("test.shift", 0, json!({})).to_canonical_json().unwrap())
            .is_err()
    );
    assert!(
        now.load(&doc("test.shift", 4, json!({})).to_canonical_json().unwrap())
            .is_err()
    );
}

/// E3：一括加工の末尾への連結は「元＋編集＋レシピ」の累積の文書で、編集の結果にレシピを適用したものと同じ。
#[test]
fn composed_documents_equal_applying_the_recipe_to_the_edit() {
    let engine = today();
    let source = Digest(*blake3::hash(b"source").as_bytes());
    let mut edit = doc("test.noise", 1, json!({ "amount": 0.2 }));
    edit.nodes[0].seed = 11;
    let mut recipe = Graph::new_single();
    recipe
        .push_linear("test.shift", 3, json!({ "amount": 0.1 }), 0)
        .unwrap();
    recipe
        .push_linear("test.noise", 1, json!({ "amount": 0.05 }), 12)
        .unwrap();
    let composed = compose(&edit, &recipe).unwrap();
    let step = render(&engine, &edit, &input(), source);
    let two_steps = render(&engine, &recipe, &step, source);
    assert_eq!(render(&engine, &composed, &input(), source), two_steps);
}

/// E5：一括の対象の並び・件数を変えても、各アイテムの出力は変わらない（シードは元のハッシュとノードのシードだけで決まる）。
#[test]
fn batch_order_and_size_do_not_change_results() {
    let engine = today();
    let mut g = doc("test.noise", 1, json!({ "amount": 0.3 }));
    g.nodes[0].seed = 5;
    let items: Vec<(Digest, Value)> = (0..6u64)
        .map(|i| {
            let v = InputGen::AudioNoise {
                rate: 8_000,
                channels: 1,
                frames: 200,
                seed: i,
            }
            .generate()
            .unwrap();
            (Digest(*blake3::hash(&i.to_le_bytes()).as_bytes()), v)
        })
        .collect();
    let forward: Vec<Value> = items
        .iter()
        .map(|(s, v)| render(&engine, &g, v, *s))
        .collect();
    let backward: Vec<Value> = items
        .iter()
        .rev()
        .map(|(s, v)| render(&engine, &g, v, *s))
        .collect();
    let alone: Vec<Value> = items
        .iter()
        .map(|(s, v)| render(&today(), &g, v, *s))
        .collect();
    for i in 0..items.len() {
        assert_eq!(forward[i], backward[items.len() - 1 - i]);
        assert_eq!(forward[i], alone[i]);
    }
    // 元が違えば乱数も違う（シードが元のハッシュに結び付いている）
    assert_ne!(forward[0], render(&engine, &g, &items[0].1, items[1].0));
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CountParams {
    count: u32,
}
impl OpParams for CountParams {
    fn schema() -> ParamSchema {
        ParamSchema {
            params: vec![spec(
                "count",
                ParamKind::Int {
                    min: 0,
                    max: 100,
                    step: 1,
                },
                Unit::None,
                json!(0),
            )],
        }
    }
}

/// `test.step` v2：count × 0.001 を足す（今のバージョン）。v1 の引数 `n` を整数として読んで移す（v1 の実装は消した）。
struct StepV2;
impl Op for StepV2 {
    const ID: &'static str = "test.step";
    const VERSION: u16 = 2;
    type Params = CountParams;
    fn signature() -> Signature {
        SIG
    }
    fn infer(_: &CountParams, inputs: &[Shape], _: &InferCx<'_>) -> Result<Inferred, Issues> {
        same_shape(inputs)
    }
    fn apply(
        p: &CountParams,
        inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Result<Applied, EngineError> {
        map_audio(inputs[0], cx, |_, _, s| {
            (f64::from(s) + f64::from(p.count) * 0.001) as f32
        })
    }
    fn migrate(from: u16, raw: serde_json::Value) -> Result<serde_json::Value, String> {
        match (from, raw.get("n").and_then(serde_json::Value::as_u64)) {
            (1, Some(n)) => Ok(json!({ "count": n })),
            _ => Err(format!("バージョン {from} の引数 {raw} は移せません")),
        }
    }
    fn examples() -> Vec<Example<CountParams>> {
        example(CountParams { count: 3 })
    }
}

/// なくした操作 `test.gone` の最後のバージョン（v2。カタログに出ないが作り直しに使う）。v1 は実装を消して v2 へ移す。
struct GoneV2;
impl Op for GoneV2 {
    const ID: &'static str = "test.gone";
    const VERSION: u16 = 2;
    type Params = AmountParams;
    fn signature() -> Signature {
        SIG
    }
    fn infer(_: &AmountParams, inputs: &[Shape], _: &InferCx<'_>) -> Result<Inferred, Issues> {
        same_shape(inputs)
    }
    fn apply(
        p: &AmountParams,
        inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Result<Applied, EngineError> {
        map_audio(inputs[0], cx, |_, _, s| (f64::from(s) * p.amount) as f32)
    }
    fn migrate(from: u16, raw: serde_json::Value) -> Result<serde_json::Value, String> {
        match from {
            1 => Ok(raw),
            _ => Err(format!("バージョン {from} からは移せません")),
        }
    }
    fn examples() -> Vec<Example<AmountParams>> {
        example(AmountParams { amount: 0.5 })
    }
}

/// バージョンのフラグの試験用の登録表：test.shift（v1 旧バージョン・v2 は v3 へ移す・v3 今のバージョン）、test.step（v1 は v2 へ移す）、test.noise、
/// なくした test.gone（v1 は v2 へ移す・v2 退役）。
fn marked() -> Engine {
    engine_with(&[
        |r| r.add_current::<ShiftV3>(),
        |r| r.add_legacy::<ShiftV1>(),
        |r| r.add_current::<StepV2>(),
        |r| r.add_current::<Noise>(),
        |r| r.add_retired::<GoneV2>(),
    ])
}

/// E52：旧バージョンを見分ける API。今のバージョン・旧バージョン・実装を消して移すバージョン・退役したバージョン・未対応の操作・新しすぎるバージョンを返し、使う実装のバージョンは
/// `resolve` が選ぶものと同じ。
#[test]
fn registry_status_tells_current_legacy_migrated_and_retired() {
    use kura_engine::op::OpStatus;
    let engine = marked();
    let reg = engine.registry();
    let cases: &[(&str, u16, Result<OpStatus, kura_engine::IssueCode>)] = &[
        (
            "test.shift",
            1,
            Ok(OpStatus::Legacy {
                uses: 1,
                current: 3,
            }),
        ),
        ("test.shift", 2, Ok(OpStatus::Migrated { current: 3 })),
        ("test.shift", 3, Ok(OpStatus::Current)),
        ("test.shift", 4, Err(kura_engine::IssueCode::UnknownVersion)),
        ("test.step", 1, Ok(OpStatus::Migrated { current: 2 })),
        ("test.step", 2, Ok(OpStatus::Current)),
        ("test.noise", 1, Ok(OpStatus::Current)),
        ("test.gone", 1, Ok(OpStatus::Retired { uses: 2 })),
        ("test.gone", 2, Ok(OpStatus::Retired { uses: 2 })),
        ("test.gone", 3, Err(kura_engine::IssueCode::UnknownVersion)),
        ("test.none", 1, Err(kura_engine::IssueCode::UnknownOp)),
    ];
    for (op, v, want) in cases {
        let got = reg.status(op, *v).map_err(|i| i.code);
        assert_eq!(&got, want, "{op} v{v}");
    }
    // 使う実装のバージョンは resolve と同じ（resolve が通るなら status も通り、status が拒否するなら resolve も拒否する）
    let params = [
        json!({ "delta": 0.1 }),
        json!({ "amount": 0.1 }),
        json!({ "n": 2 }),
    ];
    for op in [
        "test.shift",
        "test.step",
        "test.noise",
        "test.gone",
        "test.none",
    ] {
        for v in 0..=5u16 {
            let status = reg.status(op, v);
            let resolved: Vec<u16> = params
                .iter()
                .filter_map(|p| match reg.resolve(op, v, p) {
                    Ok(Resolved::Direct(i, _) | Resolved::Migrated(i, _)) => Some(i.version()),
                    Err(_) => None,
                })
                .collect();
            for used in &resolved {
                assert_eq!(status.clone().map(|s| s.uses(v)), Ok(*used), "{op} v{v}");
            }
            if status.is_err() {
                assert!(resolved.is_empty(), "{op} v{v}");
            }
        }
    }
    // 退役した操作はカタログに出ない
    assert!(reg.catalog().iter().all(|d| d.id != "test.gone"));
}

/// E48（旧バージョンのフラグ）：旧バージョン・移すバージョン・退役したバージョンの操作を含むレシピは読めて、今のバージョンでないノードにフラグ（`OpStatus`）が付く。
/// 旧バージョンの実装のままヒット（保存した文書と同じ規約）、実装のない古いバージョンのノードには結び付けを置けない。
#[test]
fn recipes_with_old_versions_load_with_notes() {
    use kura_engine::doc::NodeId;
    use kura_engine::op::OpStatus;
    use kura_engine::recipe::{Binding, Facts, Recipe, RecipeKind, RecipeNote, Source, TimeAnchor};
    let engine = marked();
    let mut g = Graph::new_single();
    g.push_linear("test.shift", 1, json!({ "delta": 0.25 }), 0)
        .unwrap();
    g.push_linear("test.shift", 2, json!({ "delta": 0.125 }), 0)
        .unwrap();
    g.push_linear("test.shift", 3, json!({ "amount": 0.1 }), 0)
        .unwrap();
    g.push_linear("test.gone", 1, json!({ "amount": 0.5 }), 0)
        .unwrap();
    g.push_linear("test.step", 1, json!({ "n": 2 }), 0).unwrap();
    g.push_linear("test.noise", 1, json!({ "amount": 0.05 }), 7)
        .unwrap();
    let recipe = Recipe::new(
        "古いバージョンを含む".into(),
        String::new(),
        RecipeKind::Each,
        g.clone(),
        Vec::new(),
    )
    .unwrap();
    let loaded = engine.load_recipe(&recipe.to_file().unwrap()).unwrap();
    assert_eq!(loaded.recipe, recipe);
    let note = |node: u32, op: &str, v: u16, status| RecipeNote {
        node: NodeId(node),
        op: op.into(),
        v,
        status,
    };
    assert_eq!(
        loaded.notes,
        [
            note(
                1,
                "test.shift",
                1,
                OpStatus::Legacy {
                    uses: 1,
                    current: 3
                }
            ),
            note(2, "test.shift", 2, OpStatus::Migrated { current: 3 }),
            note(4, "test.gone", 1, OpStatus::Retired { uses: 2 }),
            note(5, "test.step", 1, OpStatus::Migrated { current: 2 }),
        ]
    );
    // requires は文書に書いたままのバージョン
    let versions: Vec<(String, u16)> = recipe.requires().into_iter().map(|r| (r.op, r.v)).collect();
    assert_eq!(
        versions,
        [
            ("test.gone".to_string(), 1),
            ("test.noise".to_string(), 1),
            ("test.shift".to_string(), 1),
            ("test.shift".to_string(), 2),
            ("test.shift".to_string(), 3),
            ("test.step".to_string(), 1),
        ]
    );
    // 旧バージョンの実装のまま該当する：継いだ文書の値は、文書をそのまま描いたものと同じ（作り直しと同じ扱い）
    let source = Digest(*blake3::hash(b"old").as_bytes());
    let base = doc("test.noise", 1, json!({ "amount": 0.1 }));
    let shapes = BTreeMap::from([(InputId(0), input().shape())]);
    let inst = engine
        .instantiate(&base, &loaded.recipe, &shapes, &Facts::default())
        .unwrap();
    let step = render(&engine, &base, &input(), source);
    assert_eq!(
        render(&engine, &inst.graph, &input(), source),
        render(&engine, &g, &step, source)
    );
    // 実装のない古いバージョン（v2 は v3 へ移す）のノードには結び付けを置けない。旧バージョン（v1）は記述に結び付けがないので置けない
    for node in [2u32, 1] {
        let bound = Recipe::new(
            "結び付け".into(),
            String::new(),
            RecipeKind::Each,
            g.clone(),
            vec![Binding {
                node: NodeId(node),
                param: "delta".into(),
                part: None,
                from: Source::Time {
                    ms: 1,
                    anchor: TimeAnchor::Start,
                },
            }],
        )
        .unwrap();
        let err = engine.check_recipe(&bound).unwrap_err();
        assert!(
            matches!(&err, EngineError::Invalid(i) if i.0.iter().any(|x| x.code == kura_engine::IssueCode::BadParams && x.node == Some(NodeId(node)))),
            "{node}: {err}"
        );
        assert!(engine.load_recipe(&bound.to_file().unwrap()).is_err());
    }
}

/// 移行は正規の JSON に変換した引数に適用する：メモリ上の `5.0`・読み直した文書・正規でない書き方（`5.0`）が同じ結果になる
/// （migrate が整数として読んでも、書き方で結果が分かれない。ADR-145）。
#[test]
fn migration_sees_canonical_params() {
    let engine = engine_with(&[|r| r.add_current::<StepV2>()]);
    let in_memory = doc("test.step", 1, json!({ "n": 5.0 }));
    let canonical = in_memory.to_canonical_json().unwrap();
    let text = String::from_utf8(canonical.clone()).unwrap();
    assert!(text.contains(r#""n":5}"#), "{text}");
    let reloaded = engine.load(&canonical).unwrap();
    let loose = engine
        .load(text.replace(r#""n":5}"#, r#""n":5.0}"#).as_bytes())
        .unwrap();
    let want = render(
        &engine,
        &doc("test.step", 2, json!({ "count": 5 })),
        &input(),
        Digest::default(),
    );
    for g in [&in_memory, &reloaded, &loose] {
        assert_eq!(render(&engine, g, &input(), Digest::default()), want);
    }
}

/// 本物の登録表の初めての移し（M18 段 4・ADR-246）：`audio.eq` v1 は実装を消して v2 へ移す。v1 の引数はそのまま動きの
/// ないバンドの v2 の引数で、v1 の文書は v2 の文書と同じ値に描ける（v1 のゴールデンが変わらないことは `tests/golden.rs`）。
/// カタログの `migrated` に v1 が出る。
#[test]
fn eq_v1_migrates_to_v2_without_changing_values() {
    use kura_engine::op::OpStatus;
    let engine = Engine::new().unwrap();
    let reg = engine.registry();
    assert_eq!(
        reg.status("audio.eq", 1),
        Ok(OpStatus::Migrated { current: 2 })
    );
    assert_eq!(reg.status("audio.eq", 2), Ok(OpStatus::Current));
    // カタログは v1 を「今のバージョンの欄で直せる古いバージョン」として出す（エディタが v1 のノードの欄を出す）
    let eq = reg
        .catalog()
        .into_iter()
        .find(|d| d.id == "audio.eq")
        .unwrap();
    assert_eq!((eq.version, eq.migrated.clone()), (2, vec![1]));
    let blend = reg
        .catalog()
        .into_iter()
        .find(|d| d.id == "layer.blend")
        .unwrap();
    assert_eq!((blend.version, blend.migrated.clone()), (2, vec![1]));
    let paint = reg
        .catalog()
        .into_iter()
        .find(|d| d.id == "paint.actions")
        .unwrap();
    assert_eq!((paint.version, paint.migrated.clone()), (2, vec![1]));
    assert!(
        reg.catalog()
            .iter()
            .filter(|d| !matches!(d.id, "audio.eq" | "layer.blend" | "paint.actions"))
            .all(|d| d.migrated.is_empty()),
        "ほかの操作はまだ実装を消した古いバージョンがない"
    );
    let params = json!({
        "bands": [
            { "type": "lowCut", "freq": 60.0, "slope": 24 },
            { "type": "bell", "freq": 1000.0, "gainDb": 4.0, "q": 1.4, "channel": "mid" },
        ],
        "phase": "minimum",
        "gainDb": -1.0,
    });
    assert!(matches!(
        reg.resolve("audio.eq", 1, &params),
        Ok(Resolved::Migrated(i, _)) if i.version() == 2
    ));
    let v1 = doc("audio.eq", 1, params.clone());
    let v2 = doc("audio.eq", 2, params);
    let v1 = engine.load(&v1.to_canonical_json().unwrap()).unwrap();
    assert_eq!(
        render(&engine, &v1, &input(), Digest::default()),
        render(&engine, &v2, &input(), Digest::default())
    );
    // v1 にない `dynamic`（`null` も）を持つ v1 の文書は移さない（v1 は知らない項目として拒否していた）。v2 は `null` を
    // 動きなしとして読む
    for dynamic in [
        json!({ "thresholdDb": -24.0, "rangeDb": -6.0 }),
        serde_json::Value::Null,
    ] {
        let params = json!({
            "bands": [{ "type": "bell", "freq": 1000.0, "gainDb": 4.0, "dynamic": dynamic }],
        });
        assert!(
            matches!(reg.resolve("audio.eq", 1, &params), Err(e) if e.code == kura_engine::IssueCode::UnknownVersion),
            "{dynamic}"
        );
        let v1 = doc("audio.eq", 1, params.clone());
        assert!(
            engine.load(&v1.to_canonical_json().unwrap()).is_err(),
            "{dynamic}"
        );
        let v2 = doc("audio.eq", 2, params);
        assert!(
            engine.load(&v2.to_canonical_json().unwrap()).is_ok(),
            "{dynamic}"
        );
    }
}
