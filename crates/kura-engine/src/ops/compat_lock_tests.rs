//! 独立永続互換ロック検査（`crates/kura-engine/tests/compat/ops_compat.lock.json`・ADR-304）。
//!
//! 配線 SSOT とは独立に、保存済み文書の再現契約（全 `Registry::all()` の `current` / `legacy` / `retired`
//! 実装、`migrated`、`Signature`、`append_field`、永続パラメータ型・範囲・列挙値・既定値、および
//! 代表 `examples()` JSON の `resolve` / `parse` / `infer` 通過性）を固定し、破壊的変更を機械的に拒否する。
//!
//! - 非永続 UI メタデータ（`origin` / `binds` / `hidden` / `advanced` / `visible`）は `op.rs` の契約に従い
//!   破壊判定から除外する。
//! - `current -> legacy` / `current -> retired` および正規の `migrate`（例：`audio.eq` v1 -> v2）は許可する。
//! - 新規操作の追加・互換拡張時は `UPDATE_OPS_COMPAT_LOCK=1 cargo test -p kura-engine --lib ops::compat_lock`
//!   で既存ロックに対する非破壊性を検証した上でロックファイルを更新する。

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

use crate::limits::Limits;
use crate::op::{InferCx, Lift, OpStatus, ParamKind, Registry, Resolved, Unit};

#[path = "compat_lock_synthetic_tests.rs"]
mod synthetic;

const LOCK_REL_PATH: &str = "tests/compat/ops_compat.lock.json";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Lifecycle {
    Current,
    Legacy,
    Retired,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LockedParam {
    pub key: String,
    pub kind: Json,
    pub unit: Json,
    pub default: Json,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LockedExampleProbe {
    pub name: String,
    pub params: Json,
    pub input_shapes: Vec<crate::shape::Shape>,
    pub inferred_shape: Option<crate::shape::Shape>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LockedMigratedProbe {
    pub id: String,
    pub version: u16,
    pub name: String,
    pub params: Json,
    pub input_shapes: Vec<crate::shape::Shape>,
    pub inferred_shape: Option<crate::shape::Shape>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LockedOp {
    pub id: String,
    pub version: u16,
    pub lifecycle: Lifecycle,
    pub migrated: Vec<u16>,
    pub signature: Json,
    pub append_field: Option<String>,
    pub params: Vec<LockedParam>,
    pub example_probes: Vec<LockedExampleProbe>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct OpsCompatLock {
    pub version: u32,
    pub ops: Vec<LockedOp>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub migrated_probes: Vec<LockedMigratedProbe>,
}

impl OpsCompatLock {
    pub(crate) fn from_registry(reg: &Registry) -> Self {
        let limits = Limits::default();
        let cx = InferCx { limits: &limits };

        let mut ops = Vec::new();
        for op in reg.all() {
            let id = op.id();
            let version = op.version();
            let lifecycle = match reg.status(id, version).unwrap() {
                OpStatus::Current => Lifecycle::Current,
                OpStatus::Legacy { .. } => Lifecycle::Legacy,
                OpStatus::Retired { .. } => Lifecycle::Retired,
                OpStatus::Migrated { .. } => unreachable!("all() は実体のある版のみ返す"),
            };

            let migrated: Vec<u16> = (1..version)
                .filter(|v| {
                    matches!(
                        reg.status(id, *v),
                        Ok(OpStatus::Migrated { current }) if current == version
                    ) || matches!(
                        reg.status(id, *v),
                        Ok(OpStatus::Legacy { uses, .. }) if uses == version && *v < version
                    ) || matches!(
                        reg.status(id, *v),
                        Ok(OpStatus::Retired { uses }) if uses == version && *v < version
                    )
                })
                .collect();

            let schema = op.schema();
            let params: Vec<LockedParam> = schema
                .params
                .iter()
                .map(|p| LockedParam {
                    key: p.key.to_string(),
                    kind: serde_json::to_value(&p.kind).unwrap(),
                    unit: serde_json::to_value(p.unit).unwrap(),
                    default: p.default.clone(),
                })
                .collect();

            let mut example_probes = Vec::new();
            for ex in op.examples().unwrap() {
                let mut shapes: Vec<_> = ex
                    .inputs
                    .iter()
                    .map(|g| g.generate().unwrap().shape())
                    .collect();
                if op.signature().lift == Lift::PerFrame
                    && let Some(frame) = shapes.first().and_then(crate::shape::Shape::frame_image)
                {
                    shapes[0] = frame;
                }
                let parsed = op.parse(&ex.params).unwrap();
                let inferred_shape = op
                    .infer(parsed.as_ref(), &shapes, &cx)
                    .ok()
                    .map(|inf| inf.shape);
                example_probes.push(LockedExampleProbe {
                    name: ex.name.to_string(),
                    params: ex.params,
                    input_shapes: shapes,
                    inferred_shape,
                });
            }

            ops.push(LockedOp {
                id: id.to_string(),
                version,
                lifecycle,
                migrated,
                signature: serde_json::to_value(op.signature()).unwrap(),
                append_field: schema.append_field().map(str::to_string),
                params,
                example_probes,
            });
        }

        ops.sort_by(|a, b| a.id.cmp(&b.id).then_with(|| a.version.cmp(&b.version)));
        Self {
            version: 1,
            ops,
            migrated_probes: Vec::new(),
        }
    }

    /// 既存ロックから移行済み版（`ops` から実体が消えた版）の代表プローブを引き継ぎ保持する。
    pub(crate) fn with_preserved_migrated_probes(mut self, previous: &Self) -> Self {
        let live_keys: std::collections::BTreeSet<(&str, u16)> = self
            .ops
            .iter()
            .map(|o| (o.id.as_str(), o.version))
            .collect();
        let mut by_key: BTreeMap<(String, u16, String), LockedMigratedProbe> = BTreeMap::new();
        for mp in &previous.migrated_probes {
            if !live_keys.contains(&(mp.id.as_str(), mp.version)) {
                by_key.insert((mp.id.clone(), mp.version, mp.name.clone()), mp.clone());
            }
        }
        for old_op in &previous.ops {
            if !live_keys.contains(&(old_op.id.as_str(), old_op.version)) {
                for p in &old_op.example_probes {
                    by_key.insert(
                        (old_op.id.clone(), old_op.version, p.name.clone()),
                        LockedMigratedProbe {
                            id: old_op.id.clone(),
                            version: old_op.version,
                            name: p.name.clone(),
                            params: p.params.clone(),
                            input_shapes: p.input_shapes.clone(),
                            inferred_shape: p.inferred_shape,
                        },
                    );
                }
            }
        }
        self.migrated_probes = by_key.into_values().collect();
        self
    }
}

fn check_param_kind_compat(
    op_label: &str,
    key: &str,
    old_kind: &Json,
    new_kind: &Json,
    errors: &mut Vec<String>,
) {
    let old_type = old_kind.get("type").and_then(Json::as_str);
    let new_type = new_kind.get("type").and_then(Json::as_str);
    if old_type != new_type {
        errors.push(format!(
            "{op_label}.{key}: ParamKind 型が変更されました ({old_type:?} -> {new_type:?})"
        ));
        return;
    }
    match old_type {
        Some("enum") => {
            let old_vals: Vec<&str> = old_kind
                .get("values")
                .and_then(Json::as_array)
                .map(|a| a.iter().filter_map(Json::as_str).collect())
                .unwrap_or_default();
            let new_vals: Vec<&str> = new_kind
                .get("values")
                .and_then(Json::as_array)
                .map(|a| a.iter().filter_map(Json::as_str).collect())
                .unwrap_or_default();
            for v in old_vals {
                if !new_vals.contains(&v) {
                    errors.push(format!(
                        "{op_label}.{key}: 列挙値 '{v}' が削除されました（永続互換破壊）"
                    ));
                }
            }
        }
        Some("int") => {
            check_i64_range_not_narrowed(op_label, key, old_kind, new_kind, errors);
            let ostep = old_kind.get("step").and_then(Json::as_i64).unwrap_or(1);
            let nstep = new_kind.get("step").and_then(Json::as_i64).unwrap_or(1);
            if nstep <= 0 {
                errors.push(format!(
                    "{op_label}.{key}: 不正な step が指定されました ({nstep})"
                ));
            } else if nstep > 1 {
                if ostep <= 0 || ostep % nstep != 0 {
                    errors.push(format!(
                        "{op_label}.{key}: step 刻みが狭まりました ({ostep} -> {nstep})"
                    ));
                } else if let (Some(omin), Some(nmin)) = (
                    old_kind.get("min").and_then(Json::as_i64),
                    new_kind.get("min").and_then(Json::as_i64),
                ) && (i128::from(omin) - i128::from(nmin)).rem_euclid(i128::from(nstep))
                    != 0
                {
                    errors.push(format!(
                        "{op_label}.{key}: min の変化により既存 step={nstep} 格子点と不整合になりました (min {omin} -> {nmin})"
                    ));
                }
            }
        }
        Some("float") | Some("compressionRatio") => {
            check_f64_range_not_narrowed(op_label, key, old_kind, new_kind, errors);
        }
        Some("intList") => {
            check_i64_range_not_narrowed(op_label, key, old_kind, new_kind, errors);
            if let (Some(om), Some(nm)) = (
                old_kind.get("max_len").and_then(Json::as_u64),
                new_kind.get("max_len").and_then(Json::as_u64),
            ) && nm < om
            {
                errors.push(format!(
                    "{op_label}.{key}: IntList max_len が縮小されました ({om} -> {nm})"
                ));
            }
        }
        Some("text") => {
            if let (Some(om), Some(nm)) = (
                old_kind.get("max_bytes").and_then(Json::as_u64),
                new_kind.get("max_bytes").and_then(Json::as_u64),
            ) && nm < om
            {
                errors.push(format!(
                    "{op_label}.{key}: Text max_bytes が縮小されました ({om} -> {nm})"
                ));
            }
        }
        _ => {
            if old_kind != new_kind {
                errors.push(format!(
                    "{op_label}.{key}: ParamKind ペイロードが変更されました ({old_kind} -> {new_kind})"
                ));
            }
        }
    }
}

fn check_i64_range_not_narrowed(
    op_label: &str,
    key: &str,
    old_kind: &Json,
    new_kind: &Json,
    errors: &mut Vec<String>,
) {
    if let (Some(omin), Some(nmin)) = (
        old_kind.get("min").and_then(Json::as_i64),
        new_kind.get("min").and_then(Json::as_i64),
    ) && nmin > omin
    {
        errors.push(format!(
            "{op_label}.{key}: 下限 min が狭まりました ({omin} -> {nmin})"
        ));
    }
    if let (Some(omax), Some(nmax)) = (
        old_kind.get("max").and_then(Json::as_i64),
        new_kind.get("max").and_then(Json::as_i64),
    ) && nmax < omax
    {
        errors.push(format!(
            "{op_label}.{key}: 上限 max が狭まりました ({omax} -> {nmax})"
        ));
    }
}

fn check_f64_range_not_narrowed(
    op_label: &str,
    key: &str,
    old_kind: &Json,
    new_kind: &Json,
    errors: &mut Vec<String>,
) {
    if let (Some(omin), Some(nmin)) = (
        old_kind.get("min").and_then(Json::as_f64),
        new_kind.get("min").and_then(Json::as_f64),
    ) && nmin > omin
    {
        errors.push(format!(
            "{op_label}.{key}: 下限 min が狭まりました ({omin} -> {nmin})"
        ));
    }
    if let (Some(omax), Some(nmax)) = (
        old_kind.get("max").and_then(Json::as_f64),
        new_kind.get("max").and_then(Json::as_f64),
    ) && nmax < omax
    {
        errors.push(format!(
            "{op_label}.{key}: 上限 max が狭まりました ({omax} -> {nmax})"
        ));
    }
}

#[allow(clippy::too_many_arguments)]
fn verify_single_probe(
    reg: &Registry,
    cx: &InferCx<'_>,
    id: &str,
    version: u16,
    name: &str,
    params: &Json,
    input_shapes: &[crate::shape::Shape],
    expected_inferred: Option<crate::shape::Shape>,
    errors: &mut Vec<String>,
) {
    let label = format!("{id}@v{version}");
    match reg.resolve(id, version, params) {
        Ok(Resolved::Direct(imp, canonical) | Resolved::Migrated(imp, canonical)) => {
            match imp.parse(&canonical) {
                Ok(parsed) => {
                    if let Some(expected_shape) = expected_inferred {
                        match imp.infer(parsed.as_ref(), input_shapes, cx) {
                            Ok(inf) => {
                                if inf.shape != expected_shape {
                                    errors.push(format!(
                                        "{label} probe '{name}': infer 推論結果 Shape が変更されました ({expected_shape:?} -> {:?})",
                                        inf.shape
                                    ));
                                }
                            }
                            Err(issues) => {
                                errors.push(format!(
                                    "{label} probe '{name}': 現在の infer に失敗: {:?}",
                                    issues
                                ));
                            }
                        }
                    }
                }
                Err(err) => {
                    errors.push(format!(
                        "{label} probe '{name}': 現在の parse に失敗（入れ子フィールド変更等の破壊）: {:?}",
                        err
                    ));
                }
            }
        }
        Err(issue) => {
            errors.push(format!(
                "{label} probe '{name}': 現在の resolve/migrate に失敗: {}",
                issue.message
            ));
        }
    }
}

/// 既存ロック `locked` に対して、現在レジストリ `reg` が後方互換性を保っているか検証する（純粋関数）。
pub(crate) fn verify_compat_lock(
    locked: &OpsCompatLock,
    reg: &Registry,
) -> Result<(), Vec<String>> {
    let limits = Limits::default();
    let cx = InferCx { limits: &limits };
    let live = OpsCompatLock::from_registry(reg);
    let live_map: BTreeMap<(&str, u16), &LockedOp> = live
        .ops
        .iter()
        .map(|o| ((o.id.as_str(), o.version), o))
        .collect();

    let mut errors = Vec::new();

    for old in &locked.ops {
        let label = format!("{}@v{}", old.id, old.version);
        // 1. 存在・解決可能性（Current / Migrated / Legacy / Retired のいずれかであること）
        let status = match reg.status(&old.id, old.version) {
            Ok(s) => s,
            Err(issue) => {
                errors.push(format!(
                    "{label}: レジストリから解決できません（無断削除・改名禁止）: {}",
                    issue.message
                ));
                continue;
            }
        };

        // 1b. 旧ロックでサポートしていた migrated バージョンは、新バージョン昇格後もすべて解決可能であること
        for &mv in &old.migrated {
            if reg.status(&old.id, mv).is_err() {
                errors.push(format!(
                    "{label}: migrated バージョン v{mv} が縮小・削除されました"
                ));
            }
        }

        // 2. ライフサイクル逆行の禁止（legacy/retired -> current は不可）
        if matches!(old.lifecycle, Lifecycle::Legacy | Lifecycle::Retired)
            && matches!(status, OpStatus::Current)
        {
            errors.push(format!(
                "{label}: {:?} から Current への逆行遷移は禁止です",
                old.lifecycle
            ));
        }

        // 3. ロック済み代表パラメータ JSON が現在の resolve + parse + infer を通ること（入れ子 serde・推論 Shape 破壊も検知）
        for probe in &old.example_probes {
            verify_single_probe(
                reg,
                &cx,
                &old.id,
                old.version,
                &probe.name,
                &probe.params,
                &probe.input_shapes,
                probe.inferred_shape,
                &mut errors,
            );
        }

        // 4. 同一 (id, version) の実体が残っている場合はスキーマ・署名・既定値の非破壊を厳密検証
        if let Some(cur) = live_map.get(&(old.id.as_str(), old.version)) {
            if old.signature != cur.signature {
                errors.push(format!(
                    "{label}: Signature が変更されました ({} -> {})",
                    old.signature, cur.signature
                ));
            }
            if old.append_field != cur.append_field {
                errors.push(format!(
                    "{label}: append_field が変更されました ({:?} -> {:?})",
                    old.append_field, cur.append_field
                ));
            }
            let cur_params: BTreeMap<&str, &LockedParam> =
                cur.params.iter().map(|p| (p.key.as_str(), p)).collect();
            for op_param in &old.params {
                let Some(np) = cur_params.get(op_param.key.as_str()) else {
                    errors.push(format!(
                        "{label}.{}: 既存パラメータが削除されました",
                        op_param.key
                    ));
                    continue;
                };
                if op_param.unit != np.unit {
                    errors.push(format!(
                        "{label}.{}: 単位 unit が変更されました ({} -> {})",
                        op_param.key, op_param.unit, np.unit
                    ));
                }
                if op_param.default != np.default {
                    errors.push(format!(
                        "{label}.{}: 既定値 default が変更されました ({} -> {})",
                        op_param.key, op_param.default, np.default
                    ));
                }
                check_param_kind_compat(
                    &label,
                    &op_param.key,
                    &op_param.kind,
                    &np.kind,
                    &mut errors,
                );
            }
        }
    }

    // 5. 過去に実体から移行された版の保持プローブも継続して resolve + parse + infer を通ること
    for mp in &locked.migrated_probes {
        verify_single_probe(
            reg,
            &cx,
            &mp.id,
            mp.version,
            &mp.name,
            &mp.params,
            &mp.input_shapes,
            mp.inferred_shape,
            &mut errors,
        );
    }

    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

#[allow(clippy::disallowed_methods)] // テスト専用のロック更新フラグ読み取り（エンジン本体は環境非依存）
fn env_flag_enabled(name: &str) -> bool {
    matches!(std::env::var(name).as_deref(), Ok("1" | "true" | "TRUE"))
}

fn lock_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(LOCK_REL_PATH)
}

#[test]
#[allow(clippy::disallowed_methods)] // テスト専用のベースロックファイルパス読み取り
fn ops_compat_lock_matches_registry_and_preserves_backward_compatibility() {
    let reg = super::registry().unwrap();
    let live = OpsCompatLock::from_registry(&reg);
    let path = lock_path();

    if env_flag_enabled("UPDATE_OPS_COMPAT_LOCK") {
        let updated = if path.exists() {
            let existing: OpsCompatLock =
                serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            if let Err(errs) = verify_compat_lock(&existing, &reg) {
                panic!(
                    "既存 ops_compat.lock.json に対する破壊的変更があるため更新を拒否しました:\n{}",
                    errs.join("\n")
                );
            }
            live.with_preserved_migrated_probes(&existing)
        } else {
            live
        };
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let body = format!("{}\n", serde_json::to_string_pretty(&updated).unwrap());
        std::fs::write(&path, body).unwrap();
        return;
    }

    let raw = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "{} を読めません（`UPDATE_OPS_COMPAT_LOCK=1 cargo test -p kura-engine --lib ops::compat_lock` で生成してください）: {e}",
            path.display()
        )
    });
    let locked: OpsCompatLock = serde_json::from_str(&raw).unwrap();

    if let Err(errs) = verify_compat_lock(&locked, &reg) {
        panic!("永続互換ロック違反:\n{}", errs.join("\n"));
    }

    // 任意指定されたベースコミットのロックファイル（CI 耐改ざん検査用）に対しても非破壊を検証
    if let Some(base_path) = std::env::var_os("KURA_OPS_COMPAT_BASE_FILE") {
        let base_raw = std::fs::read_to_string(&base_path).unwrap();
        let base_locked: OpsCompatLock = serde_json::from_str(&base_raw).unwrap();
        if let Err(errs) = verify_compat_lock(&base_locked, &reg) {
            panic!(
                "ベースコミットの永続互換ロックに対する破壊的変更:\n{}",
                errs.join("\n")
            );
        }
        let required_migrated = live.clone().with_preserved_migrated_probes(&base_locked);
        for req in &required_migrated.migrated_probes {
            assert!(
                locked.migrated_probes.contains(req),
                "ベースコミットの移行済みプローブ {}@v{} '{}' が ops_compat.lock.json から削除されています",
                req.id,
                req.version,
                req.name
            );
        }
    }

    let expected = OpsCompatLock {
        migrated_probes: locked.migrated_probes.clone(),
        ..live
    };
    assert_eq!(
        expected, locked,
        "ops_compat.lock.json が現在の registry() と同期していません。互換な追加であれば `UPDATE_OPS_COMPAT_LOCK=1 cargo test -p kura-engine --lib ops::compat_lock` で更新してください"
    );
}
