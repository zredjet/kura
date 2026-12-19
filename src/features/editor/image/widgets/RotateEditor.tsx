import { useEffect, useRef, useState } from 'react';

import { HorizonIcon } from '../../../../components/icons/HorizonIcon';
import { Segmented } from '../../../../components/Segmented/Segmented';
import { ja } from '../../../../i18n/ja';
import { detectHorizonEdit, type EditNodeDto } from '../../../../ipc/edit';
import { isIpcError } from '../../../../ipc/result';
import { notify } from '../../../../stores/noticeStore';
import editorStyles from '../../Editor.module.css';
import { editorUndo, sendParam, useEditorStore } from '../../editorStore';
import { enumLabel, paramLabel, paramsOf } from '../../opsCatalog';
import { setRotateGuide, useImageStore } from '../imageStore';
import styles from './Widgets.module.css';
import { GradientSliderRow } from './widgetUtils';

const t = ja.editor.rotate;

const CANVAS_VALUES = ['crop', 'keep', 'expand'] as const;
const FILTER_VALUES = ['nearest', 'bilinear', 'lanczos3'] as const;

interface AppliedHorizonToken {
  session: string;
  nodeId: number;
  angle: number;
  prevHead: number | null;
  settledHead: number | null;
  stale: boolean;
}

type HorizonFeedback =
  | { kind: 'idle' }
  | { kind: 'info'; message: string }
  | { kind: 'applied'; id: number; message: string };

function readAngle(v: unknown): number {
  return typeof v === 'number' && Number.isFinite(v) ? v : 0;
}

function formatSignedDeg(deg: number): string {
  const rounded = Math.round(deg * 100) / 100;
  const s = rounded === 0 ? '0.0' : Math.abs(rounded).toFixed(1);
  if (rounded > 0) return `+${s}`;
  if (rounded < 0) return `−${s}`;
  return s;
}

/**
 * 傾き・回転専用部品（`image.rotate`、M19 段 7）：
 * - ［水平を提案］（`detectHorizonEdit`、`horizonSeq` とノード存在確認、未検出・既水平・適用＋［元に戻す］）
 * - 角度（0.1° 対応、ドラッグ中はキャンバスへ 3×3 水平確認グリッドを表示）
 * - キャンバス・補間（`size` は `hidden` のため非表示。エラーは OpsPanel がノード alert に表示）
 */
export function RotateEditor({ node }: { node: EditNodeDto }) {
  const open = useEditorStore((s) => s.phase === 'open');
  const session = useEditorStore((s) => s.session);
  const frame = useImageStore((s) => s.frame);
  const [detecting, setDetecting] = useState(false);
  const [feedback, setFeedback] = useState<HorizonFeedback>({ kind: 'idle' });
  const horizonSeq = useRef(0);
  const mountedRef = useRef(true);
  const appliedRef = useRef<{ token: AppliedHorizonToken; unsub: () => void } | null>(null);

  useEffect(() => {
    mountedRef.current = true;
    const seqRef = horizonSeq;
    return () => {
      mountedRef.current = false;
      seqRef.current += 1;
      setRotateGuide(false);
    };
  }, []);

  const params = paramsOf(node);
  const angle = readAngle(params.angle);
  const canvas = typeof params.canvas === 'string' ? params.canvas : 'crop';
  const filter = typeof params.filter === 'string' ? params.filter : 'bilinear';

  const runAppliedUndo = (token: AppliedHorizonToken, unsub: () => void) => {
    if (token.stale) return;
    const cur = useEditorStore.getState();
    if (cur.session !== token.session) {
      token.stale = true;
      unsub();
      return;
    }
    const curNode = cur.doc.nodes[token.nodeId];
    if (!curNode || curNode.op !== 'image.rotate') {
      token.stale = true;
      unsub();
      return;
    }
    const curHead = cur.status?.head ?? null;
    const curAngle = readAngle(paramsOf(curNode).angle);
    if (token.settledHead !== null) {
      if (curHead !== token.settledHead || Math.abs(curAngle - token.angle) >= 1e-6) {
        token.stale = true;
        unsub();
        return;
      }
    } else if (curHead !== token.prevHead && Math.abs(curAngle - token.angle) >= 1e-6) {
      token.stale = true;
      unsub();
      return;
    }
    token.stale = true;
    unsub();
    if (appliedRef.current?.token === token) appliedRef.current = null;
    if (mountedRef.current) setFeedback({ kind: 'idle' });
    editorUndo();
  };

  const onDetectHorizon = async () => {
    if (!session || detecting) return;
    const seq = ++horizonSeq.current;
    setDetecting(true);
    setFeedback({ kind: 'idle' });
    try {
      const res = await detectHorizonEdit(session, node.id, frame);
      if (seq !== horizonSeq.current) return;
      const es = useEditorStore.getState();
      const liveNode = es.doc.nodes[node.id];
      if (es.session !== session || !liveNode || liveNode.op !== 'image.rotate') return;
      if (!res || res.angle === null || !Number.isFinite(res.angle)) {
        setFeedback({ kind: 'info', message: t.horizonNotFound });
        return;
      }
      const suggested = Math.min(180, Math.max(-180, Math.round(res.angle * 100) / 100));
      const nowAngle = readAngle(paramsOf(liveNode).angle);
      if (Math.abs(suggested - nowAngle) < 0.05) {
        setFeedback({ kind: 'info', message: t.horizonAlreadyLevel });
        return;
      }
      if (appliedRef.current) {
        appliedRef.current.token.stale = true;
        appliedRef.current.unsub();
        appliedRef.current = null;
      }
      const prevHead = es.status?.head ?? null;
      const ticket = sendParam(node.id, 'angle', { kind: 'set', value: suggested });
      const token: AppliedHorizonToken = {
        session,
        nodeId: node.id,
        angle: suggested,
        prevHead,
        settledHead: null,
        stale: false,
      };
      // M1: 適用後に別編集・⌘Z・セッション終了で status.head や角度が変わったら Undo 導線を即座に無効化・非表示にする
      const unsub = useEditorStore.subscribe((st) => {
        if (token.stale) {
          unsub();
          return;
        }
        const invalidate = () => {
          token.stale = true;
          unsub();
          if (appliedRef.current?.token === token) appliedRef.current = null;
          if (mountedRef.current) {
            setFeedback((prev) =>
              prev.kind === 'applied' && prev.id === seq ? { kind: 'idle' } : prev,
            );
          }
        };
        if (st.session !== session) {
          invalidate();
          return;
        }
        const n = st.doc.nodes[node.id];
        const a = n && n.op === 'image.rotate' ? readAngle(paramsOf(n).angle) : null;
        const curHead = st.status?.head ?? null;
        if (token.settledHead === null) {
          const reachedTicket = ticket !== null && st.acked >= ticket;
          if (reachedTicket || curHead !== prevHead) {
            if (a !== null && Math.abs(a - suggested) < 1e-6 && curHead !== prevHead) {
              token.settledHead = curHead;
            } else {
              invalidate();
            }
          }
          return;
        }
        if (curHead !== token.settledHead || a === null || Math.abs(a - suggested) >= 1e-6) {
          invalidate();
        }
      });
      appliedRef.current = { token, unsub };
      const msg = t.horizonApplied(formatSignedDeg(suggested));
      setFeedback({ kind: 'applied', id: seq, message: msg });
      notify(msg, { label: ja.editor.undo, run: () => runAppliedUndo(token, unsub) });
    } catch (error) {
      if (seq !== horizonSeq.current) return;
      const msg = isIpcError(error) ? error.message : String(error);
      setFeedback({ kind: 'info', message: t.horizonFailed(msg) });
    } finally {
      if (seq === horizonSeq.current) setDetecting(false);
    }
  };

  return (
    <div className={styles.widget}>
      <div className={styles.horizonBox}>
        <div className={styles.horizonRow}>
          <button
            type="button"
            className={styles.smallBtn}
            disabled={!open || !session || detecting}
            onClick={() => void onDetectHorizon()}
          >
            <HorizonIcon size={13} strokeWidth={2} />
            <span>{detecting ? t.detectingHorizon : t.detectHorizon}</span>
          </button>
          {feedback.kind === 'applied' && (
            <button
              type="button"
              className={styles.horizonUndo}
              onClick={() => {
                const cur = appliedRef.current;
                if (cur) runAppliedUndo(cur.token, cur.unsub);
              }}
            >
              {ja.editor.undo}
            </button>
          )}
        </div>
        {feedback.kind !== 'idle' && (
          <p className={styles.horizonMsg} role="status">
            {feedback.message}
          </p>
        )}
      </div>

      <GradientSliderRow
        key={`${node.id}:angle`}
        label={paramLabel('image.rotate', 'angle')}
        value={angle}
        min={-180}
        max={180}
        step={0.1}
        unit={ja.editor.units.degrees}
        centerTick
        send={(g) => sendParam(node.id, 'angle', g)}
        onDragChange={setRotateGuide}
      />

      <div className={editorStyles.paramRow}>
        <span className={editorStyles.paramLabel}>{paramLabel('image.rotate', 'canvas')}</span>
        <Segmented
          label={paramLabel('image.rotate', 'canvas')}
          value={canvas}
          options={CANVAS_VALUES.map((v) => ({
            value: v,
            label: enumLabel('image.rotate', 'canvas', v),
          }))}
          onChange={(v) => sendParam(node.id, 'canvas', { kind: 'set', value: v })}
        />
      </div>

      <div className={editorStyles.paramRow}>
        <span className={editorStyles.paramLabel}>{paramLabel('image.rotate', 'filter')}</span>
        <Segmented
          label={paramLabel('image.rotate', 'filter')}
          value={filter}
          options={FILTER_VALUES.map((v) => ({
            value: v,
            label: enumLabel('image.rotate', 'filter', v),
          }))}
          onChange={(v) => sendParam(node.id, 'filter', { kind: 'set', value: v })}
        />
      </div>
    </div>
  );
}
