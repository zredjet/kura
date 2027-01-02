import { useId } from 'react';

import { Button } from '../../components/Button/Button';
import { Dialog } from '../../components/Dialog/Dialog';
import { ProgressBar } from '../../components/ProgressBar/ProgressBar';
import { Segmented } from '../../components/Segmented/Segmented';
import { Switch } from '../../components/Switch/Switch';
import { editorCore } from '../../i18n/ja/editor/core';
import { batch, recipes } from '../../i18n/ja/workflows/recipes';
import type { BatchPrecheckDto, PrecheckGroupDto } from '../../ipc/batch';
import { formatBytes, formatCount } from '../../lib/format';
import { useSettingsStore } from '../../stores/settingsStore';
import {
  type ApplyMode,
  closeApply,
  expandName,
  setApplyMode,
  setIncludeDrafts,
  setNameTemplate,
  startApply,
  useApplyStore,
  validNameTemplate,
} from './applyStore';
import { boundText, codeLabel, GroupRow, lossText, shapeText, useItemTitles } from './batchParts';
import { formatLabel } from './recipeModel';
import styles from './Recipes.module.css';

const t = batch;

function SkipGroups({ groups }: { groups: PrecheckGroupDto[] }) {
  if (groups.length === 0) return null;
  return (
    <ul className={styles.groups}>
      {groups.map((g) => (
        <GroupRow
          key={`${g.state}:${g.code}:${g.message}`}
          title={codeLabel(g.code, g.message)}
          ids={g.items}
          note={g.message}
          onSelect={closeApply}
        />
      ))}
    </ul>
  );
}

/** 確認の結果。 */
function PrecheckBody({ precheck }: { precheck: BatchPrecheckDto }) {
  const starting = useApplyStore((s) => s.starting);
  const skipped = precheck.skips.reduce((n, g) => n + g.items.length, 0);
  const examples = precheck.outputs.flatMap((o) => o.examples.map((e) => e.itemId));
  const boundIds = precheck.bound.map((b) => b.itemId);
  const titles = useItemTitles([...examples.slice(0, 6), ...boundIds.slice(0, 3)], 9);
  const counts = [t.applicable(formatCount(precheck.apply.length))];
  if (skipped > 0) counts.push(t.notApplicable(formatCount(skipped)));
  if (precheck.missing.length > 0) counts.push(t.missing(formatCount(precheck.missing.length)));
  return (
    <>
      {precheck.modelUnavailable && (
        <div className={styles.modelWarnCard} data-model-unavailable="true" role="alert">
          <p className={styles.modelWarnText}>{precheck.modelUnavailable}</p>
          <Button
            size="sm"
            disabled={starting}
            onClick={() => {
              closeApply();
              useSettingsStore.getState().show('models');
            }}
          >
            {t.openModelsSettings}
          </Button>
        </div>
      )}
      <p className={styles.counts}>{counts.join(' · ')}</p>
      {precheck.composed.length > 0 && (
        <p className={styles.note}>{t.composed(formatCount(precheck.composed.length))}</p>
      )}
      {precheck.skips.length > 0 && (
        <section className={styles.field} aria-label={t.notApplicable('')}>
          <SkipGroups groups={precheck.skips} />
        </section>
      )}
      {precheck.unchecked.length > 0 && (
        <section className={styles.field}>
          <h3 className={styles.sectionTitle}>
            {t.unchecked(formatCount(new Set(precheck.unchecked.flatMap((g) => g.items)).size))}
          </h3>
          <SkipGroups groups={precheck.unchecked} />
        </section>
      )}
      {precheck.outputs.length > 0 && (
        <section className={styles.field}>
          <h3 className={styles.sectionTitle}>{t.outputs}</h3>
          <ul className={styles.groups}>
            {precheck.outputs.map((o) => (
              <li key={`${o.format}:${o.fallback}`} className={styles.group}>
                <div className={styles.groupHead}>
                  <span className={styles.groupTitle}>
                    {o.fallback ? t.fallback(formatLabel(o.format)) : formatLabel(o.format)}
                  </span>
                  <span className={styles.groupCount}>{t.count(formatCount(o.items.length))}</span>
                </div>
                {o.examples.map((e) => (
                  <p key={e.itemId} className={styles.example}>
                    <span className={styles.exampleName}>{titles.get(e.itemId) ?? ''}</span>
                    {`${shapeText(e.from)} → ${shapeText(e.to)}`}
                  </p>
                ))}
                {o.resized > 0 && (
                  <p className={styles.note}>{t.resized(formatCount(o.resized))}</p>
                )}
              </li>
            ))}
          </ul>
        </section>
      )}
      {precheck.losses.length > 0 && (
        <section className={styles.field}>
          <h3 className={styles.sectionTitle}>{t.losses}</h3>
          <ul className={styles.groups}>
            {precheck.losses.map((l) => (
              <GroupRow
                key={`${l.loss.type}:${l.format}`}
                title={lossText(l.loss, l.format)}
                ids={l.items}
                onSelect={closeApply}
              />
            ))}
          </ul>
        </section>
      )}
      {precheck.bound.length > 0 && (
        <section className={styles.field}>
          <h3 className={styles.sectionTitle}>{t.bound}</h3>
          {precheck.bound.map((b) => (
            <p key={b.itemId} className={styles.example}>
              <span className={styles.exampleName}>{titles.get(b.itemId) ?? ''}</span>
              {boundText(b.boundJson).join(' · ')}
            </p>
          ))}
        </section>
      )}
      {precheck.notes.length > 0 && <p className={styles.note}>{t.notes}</p>}
      <p className={styles.note}>
        {t.disk(formatBytes(precheck.disk.newBytes))}
        {precheck.disk.replacedBytes > 0 &&
          `。${t.diskReplaced(formatBytes(precheck.disk.replacedBytes))}`}
      </p>
      {precheck.memoryPeak > 0 && (
        <p className={styles.note}>{t.memory(formatBytes(precheck.memoryPeak))}</p>
      )}
    </>
  );
}

/**
 * レシピを適用するシート（M14 段 7。幅 600px）：保存のしかた（上書き｜別名で保存・名前の型）、確認の進み（中止できる）、
 * 適用できる・適用できない（理由ごと）・確認しきれなかったもの・書く形式と形の例・失うもの・読む値の例・ディスクの目安。
 */
export function ApplySheet() {
  const phase = useApplyStore((s) => s.phase);
  const recipeName = useApplyStore((s) => s.recipeName);
  const mlInputs = useApplyStore((s) => s.mlInputs);
  const preSteps = useApplyStore((s) => s.preSteps);
  const retry = useApplyStore((s) => s.retry);
  const mode = useApplyStore((s) => s.mode);
  const nameTemplate = useApplyStore((s) => s.nameTemplate);
  const hadUnits = useApplyStore((s) => s.hadUnits);
  const done = useApplyStore((s) => s.done);
  const total = useApplyStore((s) => s.total);
  const precheck = useApplyStore((s) => s.precheck);
  const error = useApplyStore((s) => s.error);
  const starting = useApplyStore((s) => s.starting);
  const includeDrafts = useApplyStore((s) => s.includeDrafts);
  const draftCount = useApplyStore((s) => s.draftCount);
  const firstId = precheck?.apply[0] ?? null;
  const titles = useItemTitles(firstId === null ? [] : [firstId], 1);
  const titleId = useId();
  const nameId = useId();
  if (phase === 'closed') return null;
  const validName = mode === 'overwrite' || validNameTemplate(nameTemplate);
  const n = precheck?.apply.length ?? 0;
  const firstTitle = firstId === null ? undefined : titles.get(firstId);
  return (
    <Dialog labelledBy={titleId} onClose={closeApply} size="md">
      <div className={styles.sheet}>
        <h2 id={titleId} className={styles.title}>
          {!recipeName ? t.apply : retry ? t.retryTitle(recipeName) : t.title(recipeName)}
        </h2>
        <div className={styles.body}>
          <Segmented<ApplyMode>
            label={t.mode}
            value={mode}
            options={[
              { value: 'overwrite', label: t.overwrite },
              { value: 'saveAs', label: t.saveAs },
            ]}
            onChange={setApplyMode}
          />
          {mode === 'saveAs' && (
            <div className={styles.field}>
              <label htmlFor={nameId} className={styles.label}>
                {t.nameTemplate}
              </label>
              <input
                id={nameId}
                className={styles.input}
                value={nameTemplate}
                spellCheck={false}
                autoComplete="off"
                onChange={(e) => setNameTemplate(e.target.value)}
              />
              {validName ? (
                <p className={styles.note}>
                  {t.nameTemplateHint}
                  {firstTitle !== undefined &&
                    ` · ${t.nameExample(expandName(nameTemplate, firstTitle))}`}
                </p>
              ) : (
                <p className={styles.error} role="alert">
                  {editorCore.saveAsBadName}
                </p>
              )}
            </div>
          )}
          {hadUnits && <p className={styles.note}>{t.units}</p>}
          {(mlInputs.length > 0 || preSteps.length > 0) && (
            <div className={styles.field}>
              <div className={styles.metaBadges}>
                {mlInputs.map((m) => (
                  <span key={m.slot} className={styles.featureBadge}>
                    {recipes.mlBadge(m.generator)}
                  </span>
                ))}
                {preSteps.map((p, idx) =>
                  p.type === 'audioTrimSilence' ? (
                    <span key={`pre-${idx}`} className={styles.featureBadge}>
                      {recipes.preStepSilenceBadge}
                    </span>
                  ) : null,
                )}
              </div>
              {mlInputs.length > 0 && <p className={styles.note}>{t.mlNote}</p>}
              {preSteps.length > 0 && <p className={styles.note}>{t.preStepSilenceNote}</p>}
            </div>
          )}
          {phase === 'preparing' && (
            <div className={styles.checking} role="status">
              <span>{t.preparing}</span>
              <ProgressBar value={null} label={t.preparing} />
            </div>
          )}
          {phase === 'checking' && (
            <div className={styles.checking} role="status">
              <span>
                {t.checking} {t.checkingCount(formatCount(done), formatCount(total))}
              </span>
              <ProgressBar value={total > 0 ? done / total : null} label={t.checking} />
            </div>
          )}
          {phase === 'error' && (
            <p className={styles.error} role="alert">
              {t.checkFailed}：{error}
            </p>
          )}
          {mode === 'overwrite' && (draftCount > 0 || includeDrafts) && (
            <div className={styles.switchRow}>
              <span className={styles.switchText}>
                <span>{t.includeDrafts(formatCount(draftCount))}</span>
                <span className={styles.note}>{t.includeDraftsHint}</span>
              </span>
              <Switch
                checked={includeDrafts}
                onChange={setIncludeDrafts}
                aria-label={t.includeDrafts(formatCount(draftCount))}
              />
            </div>
          )}
          {phase === 'ready' && precheck && <PrecheckBody precheck={precheck} />}
          {phase === 'ready' && error && (
            <p className={styles.error} role="alert">
              {error}
            </p>
          )}
          {phase === 'ready' && n === 0 && <p className={styles.note}>{t.noneApplicable}</p>}
        </div>
        <footer className={styles.actions}>
          <Button onClick={closeApply}>{t.cancel}</Button>
          <Button
            variant="primary"
            disabled={phase !== 'ready' || n === 0 || starting || !validName}
            onClick={() => void startApply()}
          >
            {mode === 'overwrite'
              ? t.startOverwrite(formatCount(n))
              : t.startSaveAs(formatCount(n))}
          </Button>
        </footer>
      </div>
    </Dialog>
  );
}
