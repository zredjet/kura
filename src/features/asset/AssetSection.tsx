import { useEffect, useId, useState } from 'react';
import { createPortal } from 'react-dom';

import { Button } from '../../components/Button/Button';
import { Segmented } from '../../components/Segmented/Segmented';
import { ExportIcon } from '../../components/icons/ExportIcon';
import { RepeatIcon } from '../../components/icons/RepeatIcon';
import { WarningIcon } from '../../components/icons/WarningIcon';
import { jaApp } from '../../i18n/ja/app';
import { jaLibrary } from '../../i18n/ja/library';
import {
  type AssetChoiceDto,
  type AssetDto,
  retryAnalysis,
  setAssetSettings,
} from '../../ipc/asset';
import type { ItemSummaryDto } from '../../ipc/items';
import { planAudition } from '../../lib/asset/audition';
import { invalidateItems } from '../../stores/itemCache';
import { useLibraryStore } from '../../stores/libraryStore';
import { notify } from '../../stores/noticeStore';
import { bumpRevision } from '../../stores/revisionStore';
import { openPngSequenceDialog } from '../export/pngSequenceStore';
import styles from './Asset.module.css';
import { audioRuntime } from './audioRuntime';
import { AuditionLoopSheet } from './AuditionLoopSheet';
import {
  auditionBlocker,
  auditionTarget,
  restartAudition,
  startAudition,
  stopAudition,
  useAuditionStore,
} from './auditionStore';
import {
  alphaText,
  animText,
  audioFormatText,
  clockText,
  colorsText,
  countText,
  failureText,
  fontFormatText,
  gridText,
  loopTexts,
  loudnessText,
  modelSizeText,
  peakText,
  pixelAutoText,
  sizeText,
  unsupportedText,
} from './describe';
import { GridSheet } from './GridSheet';
import { ModelDetailsSection } from './model/ModelDetailsSection';
import type { AssetData } from './useAssetData';
import { loopOf, settingLoopOf, settingLoopTooLong } from './useLoopRange';
import { WaveformView } from './WaveformView';

const t = jaLibrary.asset;

function fail(error: unknown): void {
  notify(jaApp.common.failed(error instanceof Error ? error.message : String(error)));
}

function choiceOf(setting: boolean | null): AssetChoiceDto {
  return setting === null ? 'auto' : setting ? 'yes' : 'no';
}

/** 解析の状態の行（解析しています… / 解析できませんでした（理由）と「もう一度解析する」）。 */
function AnalysisStatus({ asset, onRetried }: { asset: AssetDto; onRetried: () => void }) {
  if (asset.analysisState === 'pending') {
    return (
      <p className={styles.status} role="status">
        {t.analyzing}
      </p>
    );
  }
  const failed = asset.analysisState === 'failed' || asset.facts?.ok === false;
  if (!failed) {
    return null;
  }
  return (
    <p className={styles.status}>
      <span>{t.analysisFailed(failureText(asset.facts?.errorCode))}</span>
      <button
        type="button"
        className={styles.textButton}
        onClick={() => retryAnalysis([asset.itemId]).then(onRetried, fail)}
      >
        {t.retryAnalysis}
      </button>
    </p>
  );
}

/** 画像の行：大きさ・透過・色数・ドット絵（3 択と自動の判定）・アニメ・格子。 */
function ImageRows({ data, onChanged }: { data: AssetData; onChanged: () => void }) {
  const { asset, anim } = data;
  const [grid, setGrid] = useState(false);
  if (!asset) return null;
  const image = asset.facts?.image;
  const choose = (value: AssetChoiceDto) => {
    const sessionId = useLibraryStore.getState().info?.sessionId ?? null;
    setAssetSettings([asset.itemId], { pixelArt: value }, sessionId).then(() => {
      invalidateItems([asset.itemId]);
      onChanged();
    }, fail);
  };
  const frames = asset.effective.frameCount ?? image?.frameCount ?? null;
  return (
    <>
      <dt>{t.size}</dt>
      <dd>{sizeText(asset.width, asset.height)}</dd>
      <dt>{t.alpha}</dt>
      <dd>{alphaText(image)}</dd>
      <dt>{t.colors}</dt>
      <dd>{colorsText(image)}</dd>
      <dt>{t.pixelArt}</dt>
      <dd className={styles.control}>
        <Segmented
          label={t.pixelArtGroup}
          value={choiceOf(asset.settings.pixelArt)}
          options={[
            { value: 'auto', label: t.pixelChoices.auto },
            { value: 'yes', label: t.pixelChoices.yes },
            { value: 'no', label: t.pixelChoices.no },
          ]}
          onChange={choose}
        />
        <span className={styles.sub}>{pixelAutoText(image)}</span>
      </dd>
      <dt>{t.anim}</dt>
      <dd>
        {animText(frames, anim.status === 'ready' ? anim.anim : null)}
        {anim.status === 'tooLarge' && <span className={styles.sub}>{t.animTooLarge}</span>}
        {anim.status === 'failed' && <span className={styles.sub}>{t.animFailed}</span>}
      </dd>
      <dt>{t.grid}</dt>
      <dd className={styles.inline}>
        <span>{gridText(asset.settings.grid, asset.effective.frameCount)}</span>
        <button
          type="button"
          className={styles.textButton}
          aria-label={t.gridEditLabel}
          onClick={() => setGrid(true)}
        >
          {t.gridEdit}
        </button>
        {grid &&
          // インスペクタのガラス（backdrop-filter）は fixed の子の基準になるので、シートは body に出す
          createPortal(
            <GridSheet
              asset={asset}
              onClose={() => setGrid(false)}
              onSaved={() => {
                invalidateItems([asset.itemId]);
                onChanged();
              }}
            />,
            document.body,
          )}
      </dd>
    </>
  );
}

/** 本体が長すぎて、継ぎ目の前後だけを試聴することになりそうか（長さは概要の長さから見積もる）。 */
function seamOnly(asset: AssetDto, durationMs: number | null): boolean {
  const audio = asset.facts?.audio;
  if (!audio?.sampleRate || !audio.channels) return false;
  const loop = loopOf(asset);
  const estimate = Math.round(((durationMs ?? 0) * audio.sampleRate) / 1000);
  const frames = Math.max(estimate, loop?.[1] ?? 0);
  if (frames <= 0) return false;
  const plan = planAudition({ frames, rate: audio.sampleRate, channels: audio.channels, loop });
  return plan?.mode === 'seam';
}

/**
 * 音声の行（形式・ラウドネス・ピーク・ループ）。ループの行はファイルのループ点と、右に［設定…］（試聴のループのシート。
 * 試聴できるものだけ。エディタの中では出さない）、下に試聴の設定の区間と、それが長さを超えている通知（M13）。
 */
function AudioRows({
  asset,
  editable,
  onChanged,
}: {
  asset: AssetDto;
  /** ［設定…］を出すか（エディタの中のインスペクタでは偽）。 */
  editable: boolean;
  onChanged: () => void;
}) {
  const audio = asset.facts?.audio;
  const loop = loopTexts(audio);
  const [sheet, setSheet] = useState(false);
  const setting = settingLoopOf(asset);
  const rate = audio?.sampleRate ?? null;
  const settingText =
    setting && rate
      ? t.auditionLoopValue(t.loopRange(clockText(setting[0], rate), clockText(setting[1], rate)))
      : null;
  const canEdit = editable && auditionTarget(asset) !== null;
  return (
    <>
      <dt>{t.format}</dt>
      <dd>{audioFormatText(audio)}</dd>
      <dt>{t.loudness}</dt>
      <dd>{loudnessText(audio)}</dd>
      <dt>{t.peak}</dt>
      <dd>{peakText(audio)}</dd>
      <dt>{t.loop}</dt>
      <dd>
        <span className={styles.inline}>
          <span>{loop ? loop.time : audio?.hasLoop === false ? t.loopNone : t.none}</span>
          {canEdit && (
            <button
              type="button"
              className={styles.textButton}
              aria-label={t.auditionLoopEditLabel}
              onClick={() => setSheet(true)}
            >
              {t.auditionLoopEdit}
            </button>
          )}
        </span>
        {loop && <span className={styles.sub}>{loop.frames}</span>}
        {settingText && <span className={styles.sub}>{settingText}</span>}
        {settingLoopTooLong(asset) && (
          <span className={`${styles.sub} ${styles.warning}`}>
            <WarningIcon size={12} />
            {t.auditionLoopTooLong}
          </span>
        )}
        {sheet &&
          // 格子のシートと同じく body に出す（インスペクタのガラスは fixed の子の基準になる）
          createPortal(
            <AuditionLoopSheet
              asset={asset}
              onClose={() => setSheet(false)}
              onSaved={() => {
                onChanged();
                // シアターの波形（useLoopRange）など、ほかの画面の素材の欄も読み直す
                bumpRevision();
                // 試聴中なら、修正した区間をそのまま聞けるように鳴らし直す（前の区間を回し続けない）
                restartAudition(asset.itemId);
              }}
            />,
            document.body,
          )}
      </dd>
    </>
  );
}

/** 試聴中の位置を読む（波形の線。同じ関数を渡し続ける）。 */
const readPosition = () => audioRuntime().audition.position();

/** 欄の中の試聴のボタンを出している間だけ、そのアイテムの試聴を続ける（消えたら止める）。 */
function useStopAuditionOnLeave(itemId: number): void {
  useEffect(
    () => () => {
      // 欄が消えた・ほかのアイテムに替わった（シアターの情報のパネルを閉じた・次の曲へ進んだ・画面を離れた）。
      // 止める操作が画面に残らないので、このアイテムの試聴を止める（コンテキストは鳴らさなくなって 15 秒で閉じる）
      const s = useAuditionStore.getState();
      if (s.status !== 'idle' && s.itemId === itemId) {
        stopAudition();
      }
    },
    [itemId],
  );
}

function AuditionControls({ asset, durationMs }: { asset: AssetDto; durationMs: number | null }) {
  const state = useAuditionStore();
  useStopAuditionOnLeave(asset.itemId);
  const target = auditionTarget(asset);
  const blocker = auditionBlocker(asset);
  const active = state.status !== 'idle' && state.itemId === asset.itemId;
  const playing = active && state.status === 'playing';
  const loop = loopOf(asset);
  const seam = active && state.mode !== null ? state.mode === 'seam' : seamOnly(asset, durationMs);
  return (
    <>
      <WaveformView
        hash={asset.hash}
        version={asset.facts?.analyzedAt ?? null}
        loop={loop}
        position={playing ? readPosition : null}
      />
      <div className={styles.audition}>
        <Button
          size="sm"
          aria-pressed={active}
          disabled={!target && !active}
          onClick={() => {
            if (active) stopAudition();
            else if (target) startAudition(target, false);
          }}
        >
          <RepeatIcon size={13} />
          {active ? t.auditionStop : t.audition}
        </Button>
        <Button size="sm" disabled={!target} onClick={() => target && startAudition(target, true)}>
          {t.fromStart}
        </Button>
      </div>
      {blocker ? (
        <p className={styles.note}>{blocker}</p>
      ) : seam ? (
        <p className={styles.note}>{t.seamOnly}</p>
      ) : null}
    </>
  );
}

/** フォントの行：書体名・スタイル・文字数・形式。 */
function FontRows({ asset }: { asset: AssetDto }) {
  const font = asset.font;
  return (
    <>
      <dt>{t.family}</dt>
      <dd>{font?.family ?? t.none}</dd>
      <dt>{t.style}</dt>
      <dd>{font?.style ?? t.none}</dd>
      <dt>{t.glyphs}</dt>
      <dd>
        {font?.glyphs === null || font?.glyphs === undefined
          ? t.none
          : t.glyphsValue(countText(font.glyphs))}
      </dd>
      <dt>{t.fontFormat}</dt>
      <dd>{fontFormatText(font, asset.ext)}</dd>
    </>
  );
}

/** 3D の行：頂点・三角形・大きさ・材質。 */
function ModelRows({ asset }: { asset: AssetDto }) {
  const model = asset.model;
  return (
    <>
      <dt>{t.vertices}</dt>
      <dd>{countText(model?.vertices)}</dd>
      <dt>{t.triangles}</dt>
      <dd>{countText(model?.triangles)}</dd>
      <dt>{t.modelSize}</dt>
      <dd>{modelSizeText(model?.size ?? null)}</dd>
      <dt>{t.materials}</dt>
      <dd>{countText(model?.materials)}</dd>
    </>
  );
}

/**
 * インスペクタの「素材」の欄（design.md §3.1「素材の欄」。見出しの直後）。解析の事実・利用者の設定・実効値と、
 * フォント・3D の情報（item_asset_get。DB だけを読む）。動画には出さない。`audition` が偽なら（エディタの中の
 * インスペクタ。M13 の段 6 の G9）、音声の波形は出すが試聴のボタンは出さない。
 */
export function AssetSection({
  data,
  item,
  audition = true,
  canExport = true,
}: {
  data: AssetData;
  item: ItemSummaryDto;
  audition?: boolean;
  canExport?: boolean;
}) {
  const headingId = useId();
  const { asset, reload } = data;
  if (!asset || asset.itemId !== item.id || asset.kind === 'video') {
    return null;
  }
  const unsupported =
    asset.kind === 'model' ? unsupportedText(asset.model?.unsupported ?? []) : null;
  return (
    <section className={styles.section} aria-labelledby={headingId}>
      <h3 id={headingId} className={styles.label}>
        {t.section}
      </h3>
      <AnalysisStatus asset={asset} onRetried={reload} />
      <dl className={styles.info}>
        {asset.kind === 'image' && <ImageRows data={data} onChanged={reload} />}
        {asset.kind === 'audio' && (
          <AudioRows asset={asset} editable={audition} onChanged={reload} />
        )}
        {asset.kind === 'font' && <FontRows asset={asset} />}
        {asset.kind === 'model' && <ModelRows asset={asset} />}
      </dl>
      {asset.kind === 'image' && asset.effective.animated && canExport && (
        <div className={styles.exportAction}>
          <Button
            size="sm"
            onClick={() => openPngSequenceDialog(asset.itemId, asset.settings.animTag)}
          >
            <ExportIcon size={13} />
            {t.exportSequence}
          </Button>
        </div>
      )}
      {unsupported && (
        <p className={`${styles.note} ${styles.warning}`}>
          <WarningIcon size={12} />
          {unsupported}
        </p>
      )}
      {asset.kind === 'model' && asset.ext.toLowerCase() === 'glb' && (
        <ModelDetailsSection key={asset.itemId} itemId={asset.itemId} />
      )}
      {asset.kind === 'audio' &&
        (audition ? (
          <AuditionControls asset={asset} durationMs={item.durationMs} />
        ) : (
          <WaveformView
            hash={asset.hash}
            version={asset.facts?.analyzedAt ?? null}
            loop={loopOf(asset)}
            position={null}
          />
        ))}
    </section>
  );
}
