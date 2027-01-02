import { editorAudio } from '../../../i18n/ja/editor/audio';
import editorStyles from '../Editor.module.css';
import { paramLabel } from '../opsCatalog';
import styles from './Audio.module.css';
import { editSidechain, endSidechainEdit, useAudioStore } from './audioStore';
import { useEqBands } from './EqBandsField';
import { dbText, type EqBand, freqText, hasGain } from './eqModel';

const t = editorAudio.dynamics;
const ts = editorAudio.spectrum;

/** サイドチェーンのフィルタの要約（有効なバンドの「型 周波数（利得）」を順に。なければ「なし」）。 */
export function sidechainSummary(bands: readonly EqBand[]): string {
  const parts = bands
    .filter((b) => b.enabled)
    .map((b) => {
      const head = `${ts.bandTypes[b.type]} ${freqText(b.freq)}`;
      return hasGain(b.type) ? `${head} ${dbText(b.gainDb)}` : head;
    });
  return parts.length === 0 ? t.sidechainNone : t.sidechainSummary(parts);
}

/**
 * コンプレッサーのサイドチェーンのフィルタの欄（右パネル。M18 段 5。design.md §3.1「ダイナミクス」）：要約と
 * ［スペクトルで直す］。押すとスペクトルの面に移り、面の編集先をこのノードのサイドチェーンにする（もう一度押すとやめる）。
 * バンドの値はスペクトルの面の点・キー・右クリックで直す。
 */
export function SidechainField({ node }: { node: number }) {
  const bands = useEqBands(node);
  const editing = useAudioStore((s) => s.face === 'spectrum' && s.sidechainEdit === node);
  const summary = sidechainSummary(bands);
  return (
    <div className={styles.sidechain}>
      <div className={editorStyles.paramRow}>
        <span className={editorStyles.paramLabel}>{paramLabel('audio.compress', 'sidechain')}</span>
        <span className={`${editorStyles.paramValue} ${styles.sidechainSummary}`} title={summary}>
          {summary}
        </span>
      </div>
      <button
        type="button"
        className={`${editorStyles.pill} ${styles.sidechainEdit}`}
        aria-pressed={editing}
        onClick={() => (editing ? endSidechainEdit() : editSidechain(node))}
      >
        {t.sidechainEdit}
      </button>
    </div>
  );
}
