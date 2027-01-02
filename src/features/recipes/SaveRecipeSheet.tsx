import { useEffect, useId, useMemo, useRef, useState } from 'react';
import { Button } from '../../components/Button/Button';
import { Dialog } from '../../components/Dialog/Dialog';
import { Select, type SelectOption } from '../../components/Select/Select';
import { Switch } from '../../components/Switch/Switch';
import { editor } from '../../i18n/ja/editor';
import { recipes, saveRecipe } from '../../i18n/ja/workflows/recipes';
import type { EditNodeDto } from '../../ipc/edit';
import { createRecipe, replaceRecipe } from '../../ipc/recipes';
import { isImeKey } from '../../lib/ime';
import { notify } from '../../stores/noticeStore';
import { useAudioStore } from '../editor/audio/audioStore';
import {
  parseBackboneUnits,
  unclaimedNodeIds,
  unitDisplayName,
  unitSummary,
} from '../editor/backboneUnits';
import { dismissSheet, recipeSaved } from '../editor/editorSave';
import { type AfterClose, useEditorStore } from '../editor/editorStore';
import { useImageStore } from '../editor/image/imageStore';
import { opName, summarizeNode } from '../editor/opsCatalog';
import {
  type BindChoice,
  type BindSlot,
  bindingsFrom,
  bindSlots,
  choicesOf,
  DEFAULT_AUDIO_TRIM_PRE_STEP,
  defaultRecipeName,
  defaultSeconds,
  EXCLUDED_BY_DEFAULT,
  formatLabel,
  outputFormat,
  slotActive,
} from './recipeModel';
import { useRecipeStore } from './recipeStore';
import styles from './Recipes.module.css';

const t = saveRecipe;

/** バッチレシピへそのまま含められる ML マスク生成器（`kura_engine::recipe::SUPPORTED_ML_GENERATORS` と 1:1）。 */
const BATCH_SUPPORTED_ML_GENERATORS = new Set([
  'vision.foreground/1',
  'vision.person/1',
  'coreml.birefnet/1',
]);

/** 欄の選び方を選択の値にする。 */
function choiceValue(c: BindChoice): string {
  if (c.type === 'setting') return `setting:${c.key}`;
  if (c.type === 'time') return `time:${c.anchor}`;
  return 'keep';
}

/** 欄の選択肢（見本の値のまま・素材の設定・先頭から／終わりからの秒）。 */
function slotOptions(slot: BindSlot): SelectOption[] {
  const out: SelectOption[] = [{ value: 'keep', label: t.keep }];
  for (const key of slot.settings) {
    out.push({ value: `setting:${key}`, label: t.fromSetting(recipes.from[key]) });
  }
  if (slot.time) {
    out.push({ value: 'time:start', label: t.fromTimeStart });
    out.push({ value: 'time:end', label: t.fromTimeEnd });
  }
  return out;
}

/**
 * レシピとして保存…（エディタの ▾）と、見本で編集の［レシピを保存］（M14 段 7。docs/editing.md §4.3）：含める操作（無効・描画・
 * パレットの置き換えは初めから外す）・出力の形式を含めるか・アイテムごとに決める値（結び付け）。作るときは名前と説明も。
 */
export function SaveRecipeSheet({
  closeAfter,
  presetDefaults = false,
}: {
  closeAfter: AfterClose | null;
  /** プリセットポップオーバーから開いたときは、有効な調整・効果のみを既定チェックし出力形式はオフにする（M19 段 7）。 */
  presetDefaults?: boolean;
}) {
  const doc = useEditorStore((s) => s.doc);
  const recipe = useEditorStore((s) => s.recipe);
  const session = useEditorStore((s) => s.session);
  const sourceRate = useEditorStore((s) => s.source?.audio?.rate ?? null);
  const layersUnfolded = useEditorStore((s) => s.layersUnfolded);
  const audioNodes = useAudioStore((s) => s.view?.nodes);
  const imageLayers = useImageStore((s) => s.view?.layers);
  const pending = useEditorStore((s) => s.pendingSteps);
  const titleId = useId();
  const nameId = useId();
  const descId = useId();
  const nodes = useMemo(
    () => doc.order.map((id) => doc.nodes[id]).filter((n): n is EditNodeDto => n !== undefined),
    [doc],
  );
  // メインチェーン単位（マスク付き調整・塗る・消すはマスクブランチを含めて 1 単位）に集約し、未帰属ノードも取りこぼさず末尾へ置く
  const saveItems = useMemo(() => {
    const units = parseBackboneUnits(doc);
    const items: {
      key: number;
      memberIds: number[];
      name: string;
      summary: string;
      enabled: boolean;
      primaryOp: string;
      masked: boolean;
      isBackbone: boolean;
    }[] = [];
    for (const u of units) {
      const rep = doc.nodes[u.repId];
      const primary = doc.nodes[u.primaryId] ?? rep;
      if (!rep || !primary) continue;
      items.push({
        key: u.repId,
        memberIds: u.memberIds,
        name: unitDisplayName(u, doc),
        summary: unitSummary(u, doc),
        enabled: rep.enabled,
        primaryOp: primary.op,
        masked: u.hasMask,
        isBackbone: true,
      });
    }
    for (const id of unclaimedNodeIds(doc, units)) {
      const n = doc.nodes[id];
      if (!n) continue;
      items.push({
        key: n.id,
        memberIds: [n.id],
        name: opName(n.op),
        summary: summarizeNode(n),
        enabled: n.enabled,
        primaryOp: n.op,
        masked: false,
        isBackbone: false,
      });
    }
    return items;
  }, [doc]);
  const sample = recipe !== null;
  const isPresetMode = presetDefaults && !sample;
  // プリセット保存の既定（`hasAdjustOrFilter`）は `unsupportedReasonOf` 定義後で算出する
  const unsupportedMlLayerReasons = useMemo(() => {
    const map = new Map<number, string>();
    for (const l of imageLayers?.layers ?? []) {
      if (l.mlPatchGenerator != null) {
        map.set(l.id, t.unsupportedMlPatchReason);
      } else if (
        l.mlMaskGenerator != null &&
        !BATCH_SUPPORTED_ML_GENERATORS.has(l.mlMaskGenerator)
      ) {
        map.set(l.id, t.unsupportedMlMaskReason);
      }
    }
    return map;
  }, [imageLayers]);
  const unsupportedMlReasonOf = useMemo(
    () => (memberIds: readonly number[]) => {
      for (const id of memberIds) {
        const reason = unsupportedMlLayerReasons.get(id);
        if (reason) return reason;
      }
      return null;
    },
    [unsupportedMlLayerReasons],
  );
  const fixedLayerIds = useMemo(
    () =>
      new Set(
        (imageLayers?.layers ?? [])
          .filter(
            (l) =>
              (l.fixedInput !== null && l.fixedInput > 0) ||
              l.mlPatchGenerator != null ||
              (l.mlMaskGenerator != null && !BATCH_SUPPORTED_ML_GENERATORS.has(l.mlMaskGenerator)),
          )
          .map((l) => l.id),
      ),
    [imageLayers],
  );
  const mlLayerGenerators = useMemo(() => {
    const map = new Map<number, string>();
    for (const l of imageLayers?.layers ?? []) {
      if (l.mlMaskGenerator && BATCH_SUPPORTED_ML_GENERATORS.has(l.mlMaskGenerator)) {
        map.set(l.id, l.mlMaskGenerator);
      }
    }
    return map;
  }, [imageLayers]);
  const isMlLayerUnit = useMemo(
    () => (memberIds: readonly number[]) => memberIds.some((id) => mlLayerGenerators.has(id)),
    [mlLayerGenerators],
  );
  const isFixedLayer = useMemo(
    () => (memberIds: readonly number[]) => memberIds.some((id) => fixedLayerIds.has(id)),
    [fixedLayerIds],
  );
  const hasFixedInput = useMemo(
    () => (it: (typeof saveItems)[number]) => {
      if (isFixedLayer(it.memberIds)) return true;
      const isPureMlUnit = isMlLayerUnit(it.memberIds);
      return it.memberIds.some((id) => {
        const n = doc.nodes[id];
        if (!n || !Array.isArray(n.inputs)) return false;
        if (isPureMlUnit && (n.op.startsWith('mask.') || id === it.key)) {
          // 非 ML 固定入力を持たない ML ユニット内の mask.* ノードまたは layer.blend マスクポート（>= 2）の Input(>0) は ML 置換対象
          const skipFrom = id === it.key && n.op === 'layer.blend' ? 2 : 0;
          return n.inputs.some((p, idx) => idx < skipFrom && p.from === 'input' && p.id > 0);
        }
        return n.inputs.some((p) => p.from === 'input' && p.id > 0);
      });
    },
    [doc.nodes, isFixedLayer, isMlLayerUnit],
  );
  const unsupportedFixedReasonOf = useMemo(
    () => (it: (typeof saveItems)[number]) => {
      if (it.memberIds.some((id) => doc.nodes[id]?.op === 'adjust.lut_3d')) {
        return t.unsupportedLutReason;
      }
      if (
        !isMlLayerUnit(it.memberIds) &&
        hasFixedInput(it) &&
        it.isBackbone &&
        (it.primaryOp.startsWith('adjust.') || it.primaryOp.startsWith('filter.'))
      ) {
        return t.unsupportedFixedReason;
      }
      return null;
    },
    [doc.nodes, hasFixedInput, isMlLayerUnit],
  );
  const unsupportedReasonOf = useMemo(
    () => (it: (typeof saveItems)[number]) =>
      unsupportedMlReasonOf(it.memberIds) ?? unsupportedFixedReasonOf(it),
    [unsupportedFixedReasonOf, unsupportedMlReasonOf],
  );
  const isLayerExcluded = useMemo(
    () => (it: (typeof saveItems)[number]) => {
      if (isFixedLayer(it.memberIds)) return true;
      if (isMlLayerUnit(it.memberIds)) return hasFixedInput(it);
      return hasFixedInput(it) || it.primaryOp === 'image.blank' || it.primaryOp === 'layer.blend';
    },
    [hasFixedInput, isFixedLayer, isMlLayerUnit],
  );
  // プリセット保存の既定：メインチェーン上の有効な調整・効果のみ（非標準共有ブランチや固定資源ノードは除外）
  const hasAdjustOrFilter = useMemo(
    () =>
      saveItems.some(
        (it) =>
          it.isBackbone &&
          it.enabled &&
          !hasFixedInput(it) &&
          unsupportedReasonOf(it) === null &&
          (it.primaryOp.startsWith('adjust.') || it.primaryOp.startsWith('filter.')),
      ),
    [hasFixedInput, saveItems, unsupportedReasonOf],
  );
  const isDefaultIncluded = (it: (typeof saveItems)[number]): boolean =>
    unsupportedReasonOf(it) !== null
      ? false
      : isPresetMode && hasAdjustOrFilter
        ? it.isBackbone &&
          it.enabled &&
          !isFixedLayer(it.memberIds) &&
          !hasFixedInput(it) &&
          (it.primaryOp.startsWith('adjust.') || it.primaryOp.startsWith('filter.'))
        : (sample && !isFixedLayer(it.memberIds) && !hasFixedInput(it)) ||
          (it.enabled && !EXCLUDED_BY_DEFAULT.includes(it.primaryOp) && !isLayerExcluded(it));

  // 利用者が付け外しした単位だけを保持し、ほかは既定（シートを開いたあとに応答の届いた編集操作も既定で含める）
  const [toggled, setToggled] = useState<Record<number, boolean>>({});
  const keepSet = useMemo(() => {
    const ids = new Set<number>();
    for (const it of saveItems) {
      if (unsupportedReasonOf(it) !== null) continue;
      const fallback =
        isPresetMode && hasAdjustOrFilter
          ? it.isBackbone &&
            it.enabled &&
            !isFixedLayer(it.memberIds) &&
            !hasFixedInput(it) &&
            (it.primaryOp.startsWith('adjust.') || it.primaryOp.startsWith('filter.'))
          : (sample && !isFixedLayer(it.memberIds) && !hasFixedInput(it)) ||
            (it.enabled && !EXCLUDED_BY_DEFAULT.includes(it.primaryOp) && !isLayerExcluded(it));
      if (toggled[it.key] ?? fallback) {
        for (const id of it.memberIds) ids.add(id);
      }
    }
    return ids;
  }, [
    saveItems,
    toggled,
    sample,
    isPresetMode,
    hasAdjustOrFilter,
    isLayerExcluded,
    isFixedLayer,
    hasFixedInput,
    unsupportedReasonOf,
  ]);
  const keep = useMemo(() => doc.order.filter((id) => keepSet.has(id)), [doc.order, keepSet]);

  const [name, setName] = useState(() => {
    const initialOps = saveItems.filter(isDefaultIncluded).map((it) => it.primaryOp);
    return defaultRecipeName(initialOps);
  });
  const [description, setDescription] = useState('');
  const format = outputFormat(doc.outputs);
  // 見本で編集は、前に保存した（開いた）ときの選びを引き継ぐ。プリセット保存は出力形式を含めないのが既定
  const [withFormat, setWithFormat] = useState(() =>
    recipe
      ? format !== null && (format !== recipe.savedFormat || recipe.withFormat)
      : isPresetMode
        ? false
        : format !== null,
  );
  const slots = useMemo(() => bindSlots(nodes, keep), [nodes, keep]);
  const [choices, setChoices] = useState<Record<string, BindChoice>>(() =>
    choicesOf(bindSlots(nodes, keep), recipe?.bindings ?? []),
  );
  /** ノードの入力のレートと長さ（音声。分からなければ元のレート）。 */
  const timeOf = (node: number) => {
    const n = audioNodes?.find((x) => x.id === node);
    return { rate: n?.inRate ?? sourceRate, length: n?.inFrames ?? null };
  };
  const isAudioDoc = sourceRate !== null;
  const existingSilenceStep = useMemo(
    () => recipe?.preSteps?.find((p) => p.type === 'audioTrimSilence') ?? null,
    [recipe?.preSteps],
  );
  const effectiveSilenceStep = existingSilenceStep ?? DEFAULT_AUDIO_TRIM_PRE_STEP;
  const [audioTrimSilence, setAudioTrimSilence] = useState(() => existingSilenceStep !== null);
  const keptMlGenerators = useMemo(() => {
    const out: string[] = [];
    const seen = new Set<string>();
    for (const id of keep) {
      const gen = mlLayerGenerators.get(id);
      if (gen && !seen.has(gen)) {
        seen.add(gen);
        out.push(gen);
      }
    }
    return out;
  }, [keep, mlLayerGenerators]);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const nameRef = useRef<HTMLInputElement>(null);
  useEffect(() => {
    nameRef.current?.focus();
    nameRef.current?.select();
  }, []);

  const excluded = saveItems.some((it) => EXCLUDED_BY_DEFAULT.includes(it.primaryOp));
  const disabled = saveItems.some((it) => !it.enabled);
  const hasFixedLayers = saveItems.some((it) => isLayerExcluded(it));
  const toggle = (key: number, on: boolean) => {
    const item = saveItems.find((it) => it.key === key);
    if (item && unsupportedReasonOf(item) !== null) return;
    setToggled((t0) => ({ ...t0, [key]: on }));
  };
  const choose = (slot: BindSlot, value: string) => {
    let next: BindChoice = { type: 'keep' };
    if (value.startsWith('setting:')) {
      next = { type: 'setting', key: value.slice(8) as BindSlot['settings'][number] };
    } else if (value.startsWith('time:')) {
      const anchor = value === 'time:end' ? 'end' : 'start';
      const { rate, length } = timeOf(slot.node);
      // 向きを替えたら見本の値から求め直す（同じ向きのまま選び直したなら打った値を残す）
      const prev = choices[slot.key];
      next = {
        type: 'time',
        anchor,
        seconds:
          prev?.type === 'time' && prev.anchor === anchor
            ? prev.seconds
            : defaultSeconds(
                nodes.find((n) => n.id === slot.node),
                slot,
                anchor,
                rate,
                length,
              ),
      };
    }
    setChoices((c) => ({ ...c, [slot.key]: next }));
  };

  const submit = async () => {
    if (busy || !session) return;
    const preSteps = isAudioDoc && audioTrimSilence ? [effectiveSilenceStep] : [];
    const hasAudioPreOnly = preSteps.length > 0 && withFormat && format !== null;
    if (keep.length === 0 && !hasAudioPreOnly) {
      setError(t.noOps);
      return;
    }
    const trimmed = name.trim();
    if (!recipe && trimmed === '') {
      setError(t.nameRequired);
      return;
    }
    const { bindings, invalid } = bindingsFrom(slots, choices);
    if (invalid !== null) {
      setError(t.secondsInvalid(invalid));
      return;
    }
    const capturedSession = session;
    const capturedRev = useEditorStore.getState().status?.rev ?? null;
    const pick = {
      session: capturedSession,
      keep: doc.order.filter((id) => keep.includes(id)),
      withFormat: withFormat && format !== null,
      bindings,
      preSteps,
    };
    setBusy(true);
    setError(null);
    try {
      if (recipe) {
        await replaceRecipe(recipe.id, pick);
        const cur = useEditorStore.getState();
        if (cur.session !== capturedSession || (cur.status?.rev ?? null) !== capturedRev) {
          if (cur.session === capturedSession) setBusy(false);
          void useRecipeStore.getState().load();
          return;
        }
        notify(recipes.replaced(recipe.name));
      } else {
        await createRecipe(trimmed, description, pick);
        const cur = useEditorStore.getState();
        if (cur.session !== capturedSession || (cur.status?.rev ?? null) !== capturedRev) {
          if (cur.session === capturedSession) setBusy(false);
          void useRecipeStore.getState().load();
          return;
        }
        notify(recipes.saved(trimmed));
      }
      void useRecipeStore.getState().load();
      recipeSaved(
        closeAfter,
        {
          bindings,
          withFormat: pick.withFormat,
          preSteps: pick.preSteps,
          format,
        },
        capturedSession,
      );
    } catch (e) {
      const cur = useEditorStore.getState();
      if (cur.session !== capturedSession) return;
      if ((cur.status?.rev ?? null) !== capturedRev) {
        setBusy(false);
        return;
      }
      setError(e instanceof Error ? e.message : String(e));
      setBusy(false);
    }
  };

  return (
    <Dialog labelledBy={titleId} onClose={dismissSheet} size="md">
      <div className={styles.sheet}>
        <h2 id={titleId} className={styles.title}>
          {recipe ? t.replaceTitle(recipe.name) : isPresetMode ? t.presetTitle : t.title}
        </h2>
        <div className={styles.body}>
          {!recipe && (
            <>
              <div className={styles.field}>
                <label htmlFor={nameId} className={styles.label}>
                  {t.name}
                </label>
                <input
                  ref={nameRef}
                  id={nameId}
                  className={styles.input}
                  value={name}
                  spellCheck={false}
                  autoComplete="off"
                  onChange={(e) => setName(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === 'Enter' && !isImeKey(e)) {
                      e.preventDefault();
                      void submit();
                    }
                  }}
                />
              </div>
              <div className={styles.field}>
                <label htmlFor={descId} className={styles.label}>
                  {t.description}
                </label>
                <textarea
                  id={descId}
                  className={styles.textarea}
                  value={description}
                  onChange={(e) => setDescription(e.target.value)}
                />
              </div>
            </>
          )}
          <section className={styles.field} aria-label={t.ops}>
            <h3 className={styles.sectionTitle}>{t.ops}</h3>
            <ul className={styles.checkList}>
              {saveItems.map((it) => {
                const unsupportedReason = unsupportedReasonOf(it);
                const isDisabledItem = unsupportedReason !== null;
                const checked = isDisabledItem ? false : (toggled[it.key] ?? isDefaultIncluded(it));
                return (
                  <li key={it.key}>
                    <label
                      className={`${styles.check}${isDisabledItem ? ` ${styles.checkDisabled}` : ''}`}
                      title={unsupportedReason ?? undefined}
                    >
                      <input
                        type="checkbox"
                        checked={checked}
                        disabled={isDisabledItem}
                        onChange={(e) => toggle(it.key, e.target.checked)}
                      />
                      <span className={styles.checkName}>{it.name}</span>
                      {it.masked && (
                        <span className={styles.checkBadge}>{editor.selection.maskedTag}</span>
                      )}
                      {isDisabledItem && (
                        <span className={styles.checkBadge}>{t.unsupportedMlTag}</span>
                      )}
                      <span className={styles.checkSummary}>
                        {isDisabledItem
                          ? unsupportedReason
                          : it.enabled
                            ? it.summary
                            : recipes.disabled}
                      </span>
                    </label>
                  </li>
                );
              })}
            </ul>
            <p className={styles.note}>{t.opsHint}</p>
            {!sample && layersUnfolded && <p className={styles.note}>{t.layersUnfoldedNote}</p>}
            {!sample && hasFixedLayers && <p className={styles.note}>{t.fixedLayersNote}</p>}
            {!sample && excluded && <p className={styles.note}>{t.paintOff}</p>}
            {!sample && disabled && <p className={styles.note}>{t.disabledOff}</p>}
            {keptMlGenerators.length > 0 && (
              <div className={styles.metaBadges}>
                <span className={styles.featureBadge}>{t.mlIncludedBadge}</span>
                {keptMlGenerators.map((gen) => (
                  <span key={gen} className={styles.featureBadge}>
                    {recipes.mlBadge(gen)}
                  </span>
                ))}
              </div>
            )}
          </section>
          {isAudioDoc && (
            <label className={styles.check}>
              <input
                type="checkbox"
                checked={audioTrimSilence}
                onChange={(e) => setAudioTrimSilence(e.target.checked)}
              />
              <span className={styles.checkName}>
                {t.audioTrimSilence(effectiveSilenceStep.thresholdDb, effectiveSilenceStep.padMs)}
              </span>
              <span className={styles.checkSummary}>{t.audioTrimSilenceHint}</span>
            </label>
          )}
          {format !== null && (
            <div className={styles.switchRow}>
              <span className={styles.switchText}>
                <span>{t.withFormat(formatLabel(format))}</span>
                <span className={styles.note}>{t.withFormatOff}</span>
              </span>
              <Switch
                checked={withFormat}
                onChange={setWithFormat}
                aria-label={t.withFormat(formatLabel(format))}
              />
            </div>
          )}
          {slots.length > 0 && (
            <section className={styles.field} aria-label={t.perItem}>
              <h3 className={styles.sectionTitle}>{t.perItem}</h3>
              <p className={styles.note}>{t.perItemHint}</p>
              <div className={styles.bindList}>
                {slots
                  .filter((slot) => slotActive(slot, choices))
                  .map((slot) => {
                    const c = choices[slot.key] ?? { type: 'keep' };
                    return (
                      <div key={slot.key} className={styles.bindRow}>
                        <span className={styles.bindLabel} title={slot.label}>
                          {slot.label}
                        </span>
                        <span className={styles.bindControls}>
                          <Select
                            aria-label={slot.label}
                            value={choiceValue(c)}
                            options={slotOptions(slot)}
                            onChange={(v) => choose(slot, v)}
                          />
                          {c.type === 'time' && (
                            <>
                              <input
                                className={styles.seconds}
                                inputMode="decimal"
                                aria-label={`${slot.label}（${t.seconds}）`}
                                value={c.seconds}
                                onChange={(e) =>
                                  setChoices((all) => ({
                                    ...all,
                                    [slot.key]: { ...c, seconds: e.target.value },
                                  }))
                                }
                              />
                              <span className={styles.unit}>{t.seconds}</span>
                            </>
                          )}
                        </span>
                      </div>
                    );
                  })}
              </div>
            </section>
          )}
          {error && (
            <p className={styles.error} role="alert">
              {error}
            </p>
          )}
        </div>
        <footer className={styles.actions}>
          <Button onClick={dismissSheet}>{t.cancel}</Button>
          <Button variant="primary" disabled={busy || pending} onClick={() => void submit()}>
            {t.save}
          </Button>
        </footer>
      </div>
    </Dialog>
  );
}
