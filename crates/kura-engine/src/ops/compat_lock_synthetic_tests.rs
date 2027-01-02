//! 永続互換ロック（`compat_lock_tests.rs`）の合成レジストリ正例・負例テスト。

use serde::{Deserialize, Serialize};
use serde_json::json;

use super::*;
use crate::error::{EngineError, Issues};
use crate::mapping::{SpaceMap, TimeMap};
use crate::op::{
    Applied, ApplyCx, Example, Inferred, MetaAccess, Numeric, Op, OpParams, ParamSchema, PortSpec,
    Signature, spec,
};
use crate::shape::{Dim, Shape, ValueKind};
use crate::testgen::InputGen;
use crate::value::{PixelFormat, Value};

const IMG_IN: &[PortSpec] = &[PortSpec {
    name: "image",
    accepts: &[ValueKind::Image],
    optional: false,
}];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct NestedBox {
    #[serde(rename = "innerKey")]
    inner_key: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct SynthV1Params {
    mode: String,
    amount: i64,
    #[serde(default)]
    nested: Option<NestedBox>,
}

impl OpParams for SynthV1Params {
    fn schema() -> ParamSchema {
        ParamSchema {
            params: vec![
                spec(
                    "mode",
                    ParamKind::Enum {
                        values: &["a", "b"],
                    },
                    Unit::None,
                    json!("a"),
                ),
                spec(
                    "amount",
                    ParamKind::Int {
                        min: 0,
                        max: 100,
                        step: 1,
                    },
                    Unit::Percent,
                    json!(10),
                ),
            ],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct SynthV2Params {
    mode: String,
    amount: i64,
    #[serde(default)]
    nested: Option<NestedBox>,
}

impl OpParams for SynthV2Params {
    fn schema() -> ParamSchema {
        ParamSchema {
            params: vec![
                spec(
                    "mode",
                    ParamKind::Enum {
                        values: &["a", "b", "c"],
                    },
                    Unit::None,
                    json!("a"),
                ),
                spec(
                    "amount",
                    ParamKind::Int {
                        min: -10,
                        max: 200,
                        step: 1,
                    },
                    Unit::Percent,
                    json!(10),
                ),
            ],
        }
    }
}

fn noop_apply(inputs: &[&Value]) -> Result<Applied, EngineError> {
    Ok(Applied {
        value: inputs[0].clone(),
        space: None,
        time: None,
        state: None,
    })
}

fn identity_infer(inputs: &[Shape]) -> Result<Inferred, Issues> {
    Ok(Inferred {
        shape: inputs[0],
        space: SpaceMap::Identity,
        time: TimeMap::Identity,
        cost: 1,
    })
}

fn double_width_infer(inputs: &[Shape]) -> Result<Inferred, Issues> {
    let Shape::Image { w, h, fmt } = inputs[0] else {
        unreachable!()
    };
    Ok(Inferred {
        shape: Shape::Image {
            w: Dim::Exact(w.max().saturating_mul(2)),
            h,
            fmt,
        },
        space: SpaceMap::Identity,
        time: TimeMap::Identity,
        cost: 1,
    })
}

fn sample_input() -> Vec<InputGen> {
    vec![InputGen::PixelSprite {
        w: 4,
        h: 4,
        fmt: PixelFormat::Rgba8,
        seed: 1,
    }]
}

macro_rules! synth_op {
    ($name:ident, v = $ver:expr, params = $params:ty, examples = $ex:expr, infer = $inf:expr $(, migrate = $mig:expr)?) => {
        struct $name;
        impl Op for $name {
            const ID: &'static str = "synth.demo";
            const VERSION: u16 = $ver;
            type Params = $params;
            fn signature() -> Signature {
                Signature {
                    inputs: IMG_IN,
                    lift: Lift::PerFrame,
                    numeric: Numeric::Exact,
                    meta: MetaAccess::Map,
                }
            }
            $(
                fn migrate(from: u16, raw: Json) -> Result<Json, String> {
                    ($mig)(from, raw)
                }
            )?
            fn infer(
                _p: &Self::Params,
                inputs: &[Shape],
                _cx: &InferCx<'_>,
            ) -> Result<Inferred, Issues> {
                ($inf)(inputs)
            }
            fn apply(
                _p: &Self::Params,
                inputs: &[&Value],
                _cx: &mut ApplyCx<'_>,
            ) -> Result<Applied, EngineError> {
                noop_apply(inputs)
            }
            fn examples() -> Vec<Example<Self::Params>> {
                ($ex)()
            }
        }
    };
}

fn v1_examples() -> Vec<Example<SynthV1Params>> {
    vec![Example {
        name: "basic",
        inputs: sample_input(),
        params: SynthV1Params {
            mode: "a".into(),
            amount: 10,
            nested: Some(NestedBox { inner_key: 1 }),
        },
    }]
}

fn v2_examples() -> Vec<Example<SynthV2Params>> {
    vec![Example {
        name: "basic",
        inputs: sample_input(),
        params: SynthV2Params {
            mode: "a".into(),
            amount: 10,
            nested: Some(NestedBox { inner_key: 1 }),
        },
    }]
}

synth_op!(
    SynthOpV1,
    v = 1,
    params = SynthV1Params,
    examples = v1_examples,
    infer = identity_infer
);

// v1 -> v2 正規マイグレーション（列挙値追加＋範囲拡大＋v1 JSON 受理）
synth_op!(
    SynthOpV2Migrated,
    v = 2,
    params = SynthV2Params,
    examples = v2_examples,
    infer = identity_infer,
    migrate = |from: u16, raw: Json| if from == 1 {
        Ok(raw)
    } else {
        Err(format!("unsupported {from}"))
    }
);

/// 入れ子フィールド改名（innerKey -> renamedKey）を模擬する破壊的 v1
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct BrokenNestedBox {
    #[serde(rename = "renamedKey")]
    renamed_key: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct BrokenNestedParams {
    mode: String,
    amount: i64,
    nested: Option<BrokenNestedBox>,
}

impl OpParams for BrokenNestedParams {
    fn schema() -> ParamSchema {
        SynthV1Params::schema()
    }
}

fn broken_nested_examples() -> Vec<Example<BrokenNestedParams>> {
    vec![Example {
        name: "basic",
        inputs: sample_input(),
        params: BrokenNestedParams {
            mode: "a".into(),
            amount: 10,
            nested: Some(BrokenNestedBox { renamed_key: 1 }),
        },
    }]
}

synth_op!(
    SynthOpV1BrokenNested,
    v = 1,
    params = BrokenNestedParams,
    examples = broken_nested_examples,
    infer = identity_infer
);

synth_op!(
    SynthOpV1ChangedShape,
    v = 1,
    params = SynthV1Params,
    examples = v1_examples,
    infer = double_width_infer
);

synth_op!(
    SynthOpV3DropV1,
    v = 3,
    params = SynthV2Params,
    examples = v2_examples,
    infer = identity_infer,
    migrate = |from: u16, raw: Json| if from == 2 {
        Ok(raw)
    } else {
        Err(format!("dropped v{from}"))
    }
);

synth_op!(
    SynthOpV2BrokenMigrate,
    v = 2,
    params = SynthV2Params,
    examples = v2_examples,
    infer = identity_infer,
    migrate = |from: u16, _raw: Json| if from == 1 {
        Ok(json!({ "mode": 12345 }))
    } else {
        Err(format!("unsupported {from}"))
    }
);

#[test]
fn legal_transitions_pass_and_breaking_changes_are_rejected() {
    let mut r1 = Registry::empty();
    r1.add_current::<SynthOpV1>().unwrap();
    let lock_v1 = OpsCompatLock::from_registry(&r1);

    // 正例 1: current -> legacy + 新 v2 current への正規昇格は合格
    let mut r_legacy = Registry::empty();
    r_legacy.add_legacy::<SynthOpV1>().unwrap();
    r_legacy.add_current::<SynthOpV2Migrated>().unwrap();
    assert_eq!(verify_compat_lock(&lock_v1, &r_legacy), Ok(()));

    // 正例 2: current -> retired への正規退役は合格
    let mut r_retired = Registry::empty();
    r_retired.add_retired::<SynthOpV1>().unwrap();
    assert_eq!(verify_compat_lock(&lock_v1, &r_retired), Ok(()));

    // 正例 3: v1 実体を消し v2 の migrate で移す正規手順（audio.eq v1->v2 相当）は合格
    let mut r_migrated = Registry::empty();
    r_migrated.add_current::<SynthOpV2Migrated>().unwrap();
    assert_eq!(verify_compat_lock(&lock_v1, &r_migrated), Ok(()));

    // 負例 1: Op 削除は拒否
    let r_empty = Registry::empty();
    assert!(verify_compat_lock(&lock_v1, &r_empty).is_err());

    // 負例 2: 入れ子 serde フィールド改名（スキーマ外）は example_probes の parse 失敗で検知
    let mut r_broken_nested = Registry::empty();
    r_broken_nested
        .add_current::<SynthOpV1BrokenNested>()
        .unwrap();
    let errs = verify_compat_lock(&lock_v1, &r_broken_nested).unwrap_err();
    assert!(errs.iter().any(|e| e.contains("parse に失敗")), "{errs:?}");

    // 負例 3: 列挙値削除・範囲縮小・既定値変更・legacy->current 逆行をすべて検知
    let mut mutated = lock_v1.clone();
    mutated.ops[0].params[0].kind =
        json!({ "type": "enum", "values": ["a", "b", "deleted_variant"] });
    mutated.ops[0].params[1].kind = json!({ "type": "int", "min": -50, "max": 200, "step": 1 });
    mutated.ops[0].params[1].default = json!(99);
    mutated.ops[0].lifecycle = Lifecycle::Legacy;
    let errs = verify_compat_lock(&mutated, &r1).unwrap_err();
    assert!(
        errs.iter().any(|e| e.contains("列挙値 'deleted_variant'")),
        "{errs:?}"
    );
    assert!(errs.iter().any(|e| e.contains("下限 min")), "{errs:?}");
    assert!(errs.iter().any(|e| e.contains("上限 max")), "{errs:?}");
    assert!(
        errs.iter().any(|e| e.contains("既定値 default")),
        "{errs:?}"
    );
    assert!(errs.iter().any(|e| e.contains("逆行遷移")), "{errs:?}");
}

#[test]
fn infer_shape_drift_migrated_probe_breakage_and_int_step_narrowing_are_rejected() {
    let mut r1 = Registry::empty();
    r1.add_current::<SynthOpV1>().unwrap();
    let lock_v1 = OpsCompatLock::from_registry(&r1);

    // 1. infer の出力 Shape 変更を検知
    let mut r_changed_shape = Registry::empty();
    r_changed_shape
        .add_current::<SynthOpV1ChangedShape>()
        .unwrap();
    let shape_errs = verify_compat_lock(&lock_v1, &r_changed_shape).unwrap_err();
    assert!(
        shape_errs
            .iter()
            .any(|e| e.contains("infer 推論結果 Shape")),
        "{shape_errs:?}"
    );

    // 2. v1 -> v2 正規移行時に v1 の代表プローブが migrated_probes に引き継がれる
    let mut r2 = Registry::empty();
    r2.add_current::<SynthOpV2Migrated>().unwrap();
    let lock_v2 = OpsCompatLock::from_registry(&r2).with_preserved_migrated_probes(&lock_v1);
    assert_eq!(lock_v2.migrated_probes.len(), 1);
    assert_eq!(verify_compat_lock(&lock_v2, &r2), Ok(()));

    // 3. v2(migrated:[1]) -> v3 で v1 の migrate を落としたら、保持された v1 migrated_probes 経由で拒否
    let mut r3_drop = Registry::empty();
    r3_drop.add_current::<SynthOpV3DropV1>().unwrap();
    let drop_errs = verify_compat_lock(&lock_v2, &r3_drop).unwrap_err();
    assert!(
        drop_errs
            .iter()
            .any(|e| e.contains("synth.demo@v1") && e.contains("dropped v1")),
        "{drop_errs:?}"
    );

    // 4. v2 の migrate(1) が壊れたら migrated_probes 経由で検知
    let mut r2_broken = Registry::empty();
    r2_broken.add_current::<SynthOpV2BrokenMigrate>().unwrap();
    let mig_errs = verify_compat_lock(&lock_v2, &r2_broken).unwrap_err();
    assert!(
        mig_errs.iter().any(|e| e.contains("parse に失敗")),
        "{mig_errs:?}"
    );

    // 5. Int.step 刻みの狭まり・min 変化による格子点ズレを検知（互換拡大は許可）
    let mut step_errs = Vec::new();
    check_param_kind_compat(
        "synth.demo@v1",
        "amount",
        &json!({ "type": "int", "min": 0, "max": 100, "step": 1 }),
        &json!({ "type": "int", "min": 0, "max": 100, "step": 2 }),
        &mut step_errs,
    );
    assert!(
        step_errs
            .iter()
            .any(|e| e.contains("step 刻みが狭まりました")),
        "{step_errs:?}"
    );

    let mut phase_errs = Vec::new();
    check_param_kind_compat(
        "synth.demo@v1",
        "amount",
        &json!({ "type": "int", "min": 0, "max": 100, "step": 2 }),
        &json!({ "type": "int", "min": -1, "max": 100, "step": 2 }),
        &mut phase_errs,
    );
    assert!(
        phase_errs.iter().any(|e| e.contains("格子点と不整合")),
        "{phase_errs:?}"
    );

    let mut ok_errs = Vec::new();
    check_param_kind_compat(
        "synth.demo@v1",
        "amount",
        &json!({ "type": "int", "min": 0, "max": 100, "step": 2 }),
        &json!({ "type": "int", "min": -2, "max": 100, "step": 2 }),
        &mut ok_errs,
    );
    check_param_kind_compat(
        "synth.demo@v1",
        "amount",
        &json!({ "type": "int", "min": 0, "max": 100, "step": 2 }),
        &json!({ "type": "int", "min": -1, "max": 100, "step": 1 }),
        &mut ok_errs,
    );
    assert!(ok_errs.is_empty(), "{ok_errs:?}");
}
