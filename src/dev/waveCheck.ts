/**
 * 音声エディタの自己点検（`VITE_KURA_CHECK=1` で起動・ビルドしたときだけ読み込む。通常のビルドには入らない。M13 の段 6、
 * 設計 §2.13、docs/architecture.md §13）。結果は console.warn と `bench_report` に出す。
 *
 * 1. 継ぎ目（`edit-seam`）：続けて置いた区間（ループの折り返しも）を OfflineAudioContext で描き、PCM をつないだものと
 *    1 サンプルずつ照合する（`seamCheck.ts` の `runEditorSeamCheck`）。食い違いが 0 であること。44.1・48・96 kHz の音声で。
 * 2. 交差フェード（`edit-crossfade`）：編集操作のあとの差し替えで、前後 20 ms のサンプルの跳びが T で切り替えたときより小さい。
 * 3. 60 分の描画（`edit-wave`）：続けてパン・ズームしたときの 1 フレームの描く時間（p95 ≤ 16.7 ms）・取ったタイルの数・
 *    手元の表の大きさ。30 分以上の音声を開いてレベルが届いたら 1 回、ほかは devtools で `__kuraWaveCheck()`。WebContent の
 *    メモリは WebKit から読めないので、測っている間に `footprint -p <WebContent の pid>` か アクティビティモニタで見る。
 * 4. 往復（`edit-roundtrip`）：編集操作を含む `edit_step` を送ってから表示が届くまでと、PCM 1 チャンクの取得（NFR-11 の 50 ms）。
 *    20 回ごとにまとめて出す（gain・fade・ループ点の編集操作を試す）。
 * 5. コンテキスト（`edit-context`）：鳴らしている間に devtools で `__kuraContextCheck()`：効果音・試聴がほかのレートでコンテキストを
 *    作っても（3 つ作る）、エディタのコンテキストが閉じられない（使用中のフラグがある・プールに残っている）。
 * 6. スペクトログラム（`edit-spectrogram`。M17 段 8）：面を出して devtools で `__kuraSpectrogramCheck()`：続けてパン・ズーム
 *    したときの 1 フレームの描く時間（波形の面と下の面の合計。p95 ≤ 16.7 ms）・描いたタイルの数・タイル 1 枚を塗る時間・
 *    取ったタイル。タイルを取る時間は `edit-fetch`（kind: spec）に出す。
 * 7. 面の点検のキー（M17 段 9）：リリースのビルドでは devtools を開けないので、⌃⌥⇧M で今の面の点検（波形 `edit-wave`・
 *    スペクトル `edit-spectrum`・スペクトログラム `edit-spectrogram`）を回す。
 * 8. ダイナミクス（`edit-dynamics`。M18 段 6、NFR-26）：コンプレッサー・リミッターを選んでいれば、⌃⌥⇧M で面の点検に続けて
 *    回す（devtools では `__kuraDynamicsCheck()`）。再生しながらの右パネルの曲線とメーターの 1 回の描画と、伝達の曲線の
 *    ドラッグ（仮の値の編集操作の往復と、ポインタが動いてから曲線と点を描き終えるまで・次の描く時刻に間に合わなかった回）。波形の
 *    `edit-wave` には、圧縮量の重ね（`WaveScene.gr`）を描いた回の数を出す。
 */

import { audioRuntime } from '../features/asset/audioRuntime';
import {
  type AudioCheck,
  type AudioFace,
  eqTargetParams,
  useAudioStore,
} from '../features/editor/audio/audioStore';
import { dynamicsProbe, isDynamicsOp } from '../features/editor/audio/DynamicsHeader';
import { useEditorStore } from '../features/editor/editorStore';
import { eqJson } from '../features/editor/audio/eqModel';
import type { SpectrogramController } from '../features/editor/audio/spectrogramController';
import type { SpectrumController } from '../features/editor/audio/spectrumController';
import type {
  CrossfadeRecord,
  EditorPlayer,
  PlacedRecord,
} from '../features/editor/audio/playback';
import type { WaveController } from '../features/editor/audio/waveController';
import { commands } from '../ipc/generated/bench';
import type { ContextLike } from '../lib/assetAudio';
import { eqCurve, type EditStepDto } from '../ipc/edit';
import { runCrossfadeCheck, runEditorSeamCheck } from './seamCheck';
import { stats } from './tileCheck';

/** 1 回のまとめに使う数。 */
const BATCH = 20;
/** 継ぎ目を照合する回数の上限（1 回の起動で）。 */
const MAX_SEAM_CHECKS = 6;
/** 1 つの窓にためる区間の数。 */
const RUN_SEGMENTS = 6;
/** 描画を測るフレームの数。 */
export const BENCH_FRAMES = 240;
/** 自動で描画を測る長さ（秒）。 */
const AUTO_BENCH_SECONDS = 30 * 60;

function send(name: string, value: unknown): void {
  const json = JSON.stringify(value);
  console.warn(`[check] ${name} ${json}`);
  void commands.benchReport(name, json).catch(() => undefined);
}

/** 文書を変える編集操作か（往復を測る編集操作）。 */
function docStep(step: EditStepDto): boolean {
  return step.type !== 'seal' && step.type !== 'preview' && step.type !== 'cancelPreview';
}

/** 編集操作の種類の名前（往復のまとめの内訳）。 */
export function stepKind(steps: readonly EditStepDto[]): string {
  const s = steps.find(docStep) ?? steps[0];
  if (!s) return 'view';
  if (s.type === 'handle') return `handle:${s.handle.type}`;
  if (s.type === 'commit') return `commit:${s.edit.type}`;
  return s.type;
}

/** 往復の時間をためてまとめる（純粋な部分）。 */
export class RoundTrips {
  private readonly started = new Map<number, { t: number; kind: string }>();
  private samples: { kind: string; ms: number }[] = [];

  /** 編集操作を含む要求を送った。 */
  sent(seq: number, kind: string, t: number): void {
    this.started.set(seq, { t, kind });
  }

  /** 表示が届いた。`BATCH` 回たまったらまとめを返す。 */
  shown(
    seq: number,
    t: number,
  ): {
    count: number;
    all: ReturnType<typeof stats>;
    kinds: Record<string, ReturnType<typeof stats>>;
  } | null {
    const s = this.started.get(seq);
    if (!s) return null;
    this.started.delete(seq);
    this.samples.push({ kind: s.kind, ms: t - s.t });
    if (this.samples.length < BATCH) return null;
    const all = stats(this.samples.map((x) => x.ms));
    const kinds: Record<string, ReturnType<typeof stats>> = {};
    for (const kind of new Set(this.samples.map((x) => x.kind))) {
      kinds[kind] = stats(this.samples.filter((x) => x.kind === kind).map((x) => x.ms));
    }
    const count = this.samples.length;
    this.samples = [];
    return { count, all, kinds };
  }
}

/** 描画を測るときの操作の並び（パンとズームを交互に。純粋な関数）。 */
export function benchSteps(
  n: number,
): ({ kind: 'pan'; dx: number } | { kind: 'zoom'; factor: number })[] {
  const out: ({ kind: 'pan'; dx: number } | { kind: 'zoom'; factor: number })[] = [];
  for (let i = 0; i < n; i++) {
    const phase = Math.floor(i / 30) % 4;
    if (phase === 0) out.push({ kind: 'pan', dx: 40 });
    else if (phase === 1) out.push({ kind: 'zoom', factor: 1.08 });
    else if (phase === 2) out.push({ kind: 'pan', dx: -40 });
    else out.push({ kind: 'zoom', factor: 1 / 1.08 });
  }
  return out;
}

/** 次の描く時刻を待つ。 */
function nextFrame(): Promise<void> {
  return new Promise((resolve) => requestAnimationFrame(() => resolve()));
}

/** 続けてパン・ズームして、1 フレームの描く時間と取った数を測る。 */
export async function runWaveBench(c: WaveController, frames = BENCH_FRAMES): Promise<unknown> {
  const times: number[] = [];
  let grFrames = 0;
  const before = { ...c.stats };
  const start = c.window;
  const center = c.inner().x + c.inner().w / 2;
  c.renderProbe = (ms, scene) => {
    times.push(ms);
    if (scene.gr) grFrames++;
  };
  const started = performance.now();
  for (const step of benchSteps(frames)) {
    if (step.kind === 'pan') c.panBy(step.dx);
    else c.zoomAt(step.factor, center);
    await nextFrame();
  }
  c.renderProbe = null;
  c.setWindow(start, true);
  const memory = (performance as unknown as { memory?: { usedJSHeapSize: number } }).memory;
  return {
    total: c.total,
    rate: c.rate,
    frames: times.length,
    draw: stats(times),
    over16ms: times.filter((t) => t > 16.7).length,
    tileLoads: c.stats.tileLoads - before.tileLoads,
    pcmLoads: c.stats.pcmLoads - before.pcmLoads,
    tiles: c.tiles.size,
    tileBytes: c.tiles.bytes,
    pcmBytes: c.pcm.bytes,
    jsHeap: memory?.usedJSHeapSize ?? null,
    // 圧縮量の重ね（M18 段 6）：重ねを描いた回の数と、その尺
    gr: grFrames > 0,
    grFrames,
    grScale: grFrames > 0 ? c.dyn.scale : null,
    ms: Math.round(performance.now() - started),
  };
}

/**
 * 鳴らしている間に、ほかのレートでコンテキストを作っても、エディタのコンテキストが閉じられないか。判定はプールに同じコンテキストが残っているか
 * で行う（追い出したコンテキストの close は待たないので、直後の `state` はまだ 'closed' にならない。WebKit で確認した）。
 */
export function contextCheck(player: EditorPlayer): unknown {
  const ctx = player.context as ({ sampleRate: number; state?: string } & ContextLike) | null;
  if (!ctx || !player.playing) return { playing: false };
  const pool = audioRuntime().pool;
  const rate = ctx.sampleRate;
  // 効果音（装置のレート）・試聴（ほかのレート）がコンテキストを作る動作のまね
  for (const r of [22_050, 96_000, undefined]) {
    if (r === rate) continue;
    try {
      pool.get(r);
    } catch {
      // そのレートのコンテキストを作れない
    }
  }
  return {
    playing: true,
    rate,
    held: pool.isHeld(rate),
    state: ctx.state ?? null,
    ok: pool.peek(rate) === ctx,
  };
}

/**
 * スペクトルの面の数（M17 段 5。docs/editing.md §18.9 の目標：点・曲線・「前 ＋ 曲線」の後が次の描画の内、アナライザ 60 fps・
 * 再生位置とのずれ 1 hop の内）：`frames` 回描き直して描く時間、イコライザの曲線の往復、再生中なら出したフレームのずれと
 * タイルがなかった回数。スペクトルの面を出して（再生しながらでも）`__kuraSpectrumCheck()` で測る。
 */
export async function runSpectrumBench(
  s: SpectrumController,
  frames = BENCH_FRAMES,
): Promise<unknown> {
  const times: number[] = [];
  const offsets: number[] = [];
  let missing = 0;
  s.renderProbe = (ms) => times.push(ms);
  s.frameProbe = (o) => {
    if (o === null) missing++;
    else offsets.push(o);
  };
  for (let i = 0; i < frames; i++) {
    s.invalidate();
    await nextFrame();
  }
  s.renderProbe = null;
  s.frameProbe = null;
  const curve: number[] = [];
  const eq = eqTargetParams();
  const view = useAudioStore.getState().view;
  if (eq && view) {
    for (let i = 0; i < 10; i++) {
      const t0 = performance.now();
      await eqCurve(eqJson(eq.params), view.rate, view.channels, 512);
      curve.push(performance.now() - t0);
    }
  }
  return {
    frames: times.length,
    draw: stats(times),
    over16ms: times.filter((t) => t > 16.7).length,
    curve: curve.length > 0 ? stats(curve) : null,
    offsetHops: offsets.length > 0 ? stats(offsets) : null,
    missingTiles: missing,
  };
}

/**
 * スペクトログラムの面の数（M17 段 8。roadmap 段 8 の完了条件「60 分の音声でも滑らか」）：波形の面と同じ並びでパン・ズーム
 * して、1 フレームの描く時間（波形の面が描いた同じ描く時刻に下の面も描くので、その合計）・描いたタイルの数・タイル 1 枚を塗る
 * 時間・取ったタイルの数を測る。スペクトログラムの面を出して `__kuraSpectrogramCheck()` で測る。
 */
export async function runSpectrogramBench(
  c: WaveController,
  s: SpectrogramController,
  frames = BENCH_FRAMES,
): Promise<unknown> {
  const times: number[] = [];
  const draws: number[] = [];
  const paints: number[] = [];
  let fetched = 0;
  const start = c.window;
  const center = c.inner().x + c.inner().w / 2;
  c.renderProbe = (ms) => times.push(ms);
  s.renderProbe = (_ms, n) => draws.push(n);
  s.paintProbe = (ms) => paints.push(ms);
  s.fetchProbe = () => fetched++;
  const started = performance.now();
  for (const step of benchSteps(frames)) {
    if (step.kind === 'pan') c.panBy(step.dx);
    else c.zoomAt(step.factor, center);
    await nextFrame();
  }
  c.renderProbe = null;
  s.renderProbe = null;
  s.paintProbe = null;
  s.fetchProbe = null;
  c.setWindow(start, true);
  const info = s.state;
  return {
    total: c.total,
    rate: c.rate,
    frames: times.length,
    draw: stats(times),
    over16ms: times.filter((t) => t > 16.7).length,
    tilesDrawn: draws.length > 0 ? stats(draws) : null,
    paint: paints.length > 0 ? stats(paints) : null,
    fetched,
    level: info?.level ?? null,
    perColumn: info?.perColumn ?? null,
    channels: info?.channels.length ?? null,
    ms: Math.round(performance.now() - started),
  };
}

/** 曲線のドラッグで動かすフレームの数（1 描く時刻に 1 回動かす）。 */
export const DRAG_FRAMES = 120;
/** 曲線のドラッグの振れ幅（CSS px）。 */
const DRAG_AMPLITUDE = 24;
/** 点検が送るポインタの番号（編集操作のマウスと混ざらない）。 */
const DRAG_POINTER = 9_001;
/** 描き終わりを待つ描く時刻の数の上限（間に合わなかった回）。 */
const LATE_FRAMES = 30;

/** 曲線のドラッグで押した位置からずらす量（CSS px。左右に 2 往復。純粋な関数）。 */
export function dragOffsets(n: number, amplitude = DRAG_AMPLITUDE): number[] {
  return Array.from({ length: n }, (_, i) => {
    const x = Math.round(amplitude * Math.sin((4 * Math.PI * (i + 1)) / Math.max(1, n)));
    // −0 を出さない
    return x === 0 ? 0 : x;
  });
}

/**
 * 仮の値の編集操作（`preview`）の往復（曲線のドラッグの間だけ。M18 段 6）：送った番号から、その番号かあとの番号の表示が届く
 * まで。あとの番号の表示が先に届いたら、前の番号は追い越された（表示を待たない）ものとして数える。
 */
export class PreviewTrips {
  private readonly started = new Map<number, number>();
  private active = false;
  readonly ms: number[] = [];
  sentCount = 0;
  superseded = 0;

  /** 数え始める（ドラッグの直前。それより前に利用者が出した仮の値は数えない）。 */
  start(): void {
    this.active = true;
  }

  sent(seq: number, t: number): void {
    if (!this.active) return;
    this.started.set(seq, t);
    this.sentCount++;
  }

  shown(seq: number, t: number): void {
    for (const [s, t0] of [...this.started]) {
      if (s > seq) continue;
      this.started.delete(s);
      if (s === seq) this.ms.push(t - t0);
      else this.superseded++;
    }
  }

  /** 表示を待っている数。 */
  get waiting(): number {
    return this.started.size;
  }
}

/** 選んでいるコンプレッサー・リミッター（なければ null）。 */
export function selectedDynamics(): { node: number; op: 'audio.compress' | 'audio.limit' } | null {
  const { doc, selected } = useEditorStore.getState();
  const op = selected === null ? undefined : doc.nodes[selected]?.op;
  return selected !== null && op !== undefined && isDynamicsOp(op) ? { node: selected, op } : null;
}

/** ポインタの事象（点検が送る。泡立つ・左のボタン）。 */
function pointer(type: string, x: number, y: number): PointerEvent {
  return new PointerEvent(type, {
    bubbles: true,
    cancelable: true,
    composed: true,
    pointerId: DRAG_POINTER,
    pointerType: 'mouse',
    isPrimary: false,
    button: type === 'pointermove' ? -1 : 0,
    buttons: type === 'pointerup' || type === 'pointercancel' ? 0 : 1,
    clientX: x,
    clientY: y,
  });
}

/**
 * 伝達の曲線のドラッグを送って測る（しきい値の点・リミッターの点を左右に。最後は pointercancel で仮の値を捨てる：文書を
 * 変えない）。1 描く時刻に 1 回動かし、次の描く時刻までに曲線と点を DOM に入れ終えたか（`late`）と、その時間を数える。
 * 曲線が外された・ドラッグが失われた（esc・ほかのノードを選んだ・手動でつかんだ）ら、そこで打ち切る（`aborted`）。
 */
async function runCurveDrag(
  target: { node: number; op: 'audio.compress' | 'audio.limit' },
  trips: PreviewTrips,
  frames: number,
): Promise<unknown> {
  const handle = document.querySelector<SVGGraphicsElement>(
    `[data-curve-node="${target.node}"] [data-curve-handle="${target.op === 'audio.limit' ? 'limit' : 'threshold'}"]`,
  );
  const svg = handle?.ownerSVGElement;
  if (!handle || !svg) return { error: 'no-curve' };
  const r = handle.getBoundingClientRect();
  const x0 = r.left + r.width / 2;
  const y0 = r.top + r.height / 2;
  const curve: number[] = [];
  let late = 0;
  let missed = 0;
  let aborted: 'detached' | 'lost' | null = null;
  let moved = 0;
  // 計測の関数が書く箇所（動かすたびに空にする）
  const drawn: { ms: number | null } = { ms: null };
  dynamicsProbe.curve = (ms) => {
    drawn.ms = ms;
  };
  try {
    trips.start();
    handle.dispatchEvent(pointer('pointerdown', x0, y0));
    for (const dx of dragOffsets(frames)) {
      if (!svg.isConnected) {
        aborted = 'detached';
        break;
      }
      drawn.ms = null;
      moved++;
      svg.dispatchEvent(pointer('pointermove', x0 + dx, y0));
      await nextFrame();
      if (drawn.ms === null) {
        late++;
        for (let k = 0; k < LATE_FRAMES && drawn.ms === null; k++) await nextFrame();
      }
      if (drawn.ms === null) {
        // 描き直されない：ドラッグが失われた（待ち続けない）
        missed++;
        aborted = 'lost';
        break;
      }
      curve.push(drawn.ms);
    }
  } finally {
    svg.dispatchEvent(pointer('pointercancel', x0, y0));
    dynamicsProbe.curve = null;
  }
  // 残りの仮の値の表示を待つ（1 秒まで）
  for (let k = 0; k < 60 && trips.waiting > 0; k++) await nextFrame();
  return {
    frames,
    moved,
    curve: curve.length > 0 ? stats(curve) : null,
    over16ms: curve.filter((t) => t > 16.7).length,
    late,
    missed,
    aborted,
    previews: trips.ms.length > 0 ? stats(trips.ms) : null,
    previewsSent: trips.sentCount,
    previewsShown: trips.ms.length,
    previewsSuperseded: trips.superseded,
    previewsWaiting: trips.waiting,
  };
}

/**
 * ダイナミクスの数（M18 段 6、NFR-26：60 分の音声を再生しながら、重ねを含む波形・曲線・メーターの 1 回の描画が p95
 * 16.7 ms の内、曲線のドラッグで曲線と点が次の描画の内）：`frames` 描く時刻のあいだ右パネルの曲線の点とメーターを描いた
 * 1 回の時間（列が替わった回だけ。鳴らしていなければほとんど描かない）と、曲線のドラッグ。コンプレッサーかリミッターを
 * 選んでいなければ測らない。
 */
export async function runDynamicsBench(
  parts: { controller: WaveController; player: Pick<EditorPlayer, 'playing'>; trips: PreviewTrips },
  frames = BENCH_FRAMES,
  dragFrames = DRAG_FRAMES,
): Promise<unknown> {
  const target = selectedDynamics();
  if (!target) return { node: null };
  const c = parts.controller;
  const draws: number[] = [];
  let playingFrames = 0;
  dynamicsProbe.draw = (ms) => draws.push(ms);
  const started = performance.now();
  try {
    for (let i = 0; i < frames; i++) {
      await nextFrame();
      if (parts.player.playing) playingFrames++;
    }
  } finally {
    dynamicsProbe.draw = null;
  }
  const drag = await runCurveDrag(target, parts.trips, dragFrames);
  const info = c.dyn.state;
  return {
    node: target.node,
    op: target.op,
    total: c.total,
    rate: c.rate,
    frames,
    playingFrames,
    draws: draws.length,
    draw: draws.length > 0 ? stats(draws) : null,
    over16ms: draws.filter((t) => t > 16.7).length,
    requested: c.dyn.target === target.node,
    complete: info?.complete ?? null,
    bin: info?.bin ?? null,
    scale: c.dyn.scale,
    drag,
    ms: Math.round(performance.now() - started),
  };
}

/** 面の点検のキー（⌃⌥⇧M。⌘ は押さない）か。 */
export function isCheckKey(
  e: Pick<KeyboardEvent, 'code' | 'ctrlKey' | 'altKey' | 'shiftKey' | 'metaKey'>,
): boolean {
  return e.code === 'KeyM' && e.ctrlKey && e.altKey && e.shiftKey && !e.metaKey;
}

/** ⌃⌥⇧M で回す点検の名前（`bench_report` の名前）。 */
export type CheckName = 'edit-wave' | 'edit-spectrum' | 'edit-spectrogram' | 'edit-dynamics';

/**
 * ⌃⌥⇧M で回す点検（この順に 1 つずつ）：今の面の点検と、コンプレッサー・リミッターを選んでいればダイナミクス（M18 段 6）。
 */
export function checkNamesOf(face: AudioFace, dynamics: boolean): CheckName[] {
  const first: CheckName =
    face === 'spectrum'
      ? 'edit-spectrum'
      : face === 'spectrogram'
        ? 'edit-spectrogram'
        : 'edit-wave';
  return dynamics ? [first, 'edit-dynamics'] : [first];
}

/** 音声エディタの自己点検を作る（`audioStore.ts` が開くたびに `attach` する）。 */
export function createAudioCheck(): AudioCheck {
  const roundTrips = new RoundTrips();
  const fetches = { pcm: [] as number[], peaks: [] as number[], spec: [] as number[] };
  let run: PlacedRecord[] = [];
  let seamChecks = 0;
  let benched = false;
  type Parts = Parameters<AudioCheck['attach']>[0];
  let parts: Parts | null = null;
  let onKey: ((e: KeyboardEvent) => void) | null = null;
  // 点検が走っている間は次を受けない（開き直しをまたいでも二重に走らせない。キー・devtools・自動の計測で 1 つ）
  let running = false;
  // 曲線のドラッグの間だけ、仮の値の編集操作の往復をためる（M18 段 6）
  let trips: PreviewTrips | null = null;

  const runOne = (name: CheckName, p: Parts): Promise<unknown> => {
    switch (name) {
      case 'edit-spectrum':
        return runSpectrumBench(p.spectrum);
      case 'edit-spectrogram':
        return runSpectrogramBench(p.controller, p.spectrogram);
      case 'edit-dynamics': {
        const mine = new PreviewTrips();
        trips = mine;
        return runDynamicsBench({
          controller: p.controller,
          player: p.player,
          trips: mine,
        }).finally(() => {
          if (trips === mine) trips = null;
        });
      }
      case 'edit-wave':
        return runWaveBench(p.controller).then((r) => ({
          ...(r as object),
          playing: p.player.playing,
        }));
    }
  };
  const report = (name: CheckName, p: Parts): Promise<void> =>
    runOne(name, p).then(
      (r) => send(name, r),
      (error: unknown) =>
        send(name, { error: error instanceof Error ? error.message : String(error) }),
    );
  /** 点検を順に回す（走っている間は受けない：計測の関数・合成のポインタを分け合わない）。 */
  const runChecks = async (names: readonly CheckName[], p: Parts): Promise<void> => {
    if (running) return;
    running = true;
    try {
      for (const name of names) await report(name, p);
    } finally {
      running = false;
    }
  };

  const flushRun = () => {
    const records = run;
    run = [];
    if (records.length < 2 || seamChecks >= MAX_SEAM_CHECKS) return;
    seamChecks++;
    void runEditorSeamCheck(records).then(
      (report) => {
        if (report) send('edit-seam', report);
      },
      (error: unknown) =>
        send('edit-seam', { error: error instanceof Error ? error.message : String(error) }),
    );
  };

  return {
    attach(p) {
      parts = p;
      benched = false;
      run = [];
      const w = window as unknown as Record<string, unknown>;
      w.__kuraWaveCheck = () => runChecks(['edit-wave'], p);
      w.__kuraContextCheck = () => send('edit-context', contextCheck(p.player));
      w.__kuraSpectrumCheck = () => runChecks(['edit-spectrum'], p);
      w.__kuraSpectrogramCheck = () => runChecks(['edit-spectrogram'], p);
      w.__kuraDynamicsCheck = () => runChecks(['edit-dynamics'], p);
      if (onKey) window.removeEventListener('keydown', onKey, true);
      onKey = (e) => {
        if (!isCheckKey(e)) return;
        e.preventDefault();
        e.stopPropagation();
        const names = checkNamesOf(useAudioStore.getState().face, selectedDynamics() !== null);
        void runChecks(names, p);
      };
      window.addEventListener('keydown', onKey, true);
    },
    detach(controller) {
      // 捨てたエディタの部品を持ったまま、ほかの画面でキーを奪ったり点検を走らせたりしない
      if (parts?.controller !== controller) return;
      parts = null;
      if (onKey) window.removeEventListener('keydown', onKey, true);
      onKey = null;
      const w = window as unknown as Record<string, unknown>;
      for (const name of [
        '__kuraWaveCheck',
        '__kuraContextCheck',
        '__kuraSpectrumCheck',
        '__kuraSpectrogramCheck',
        '__kuraDynamicsCheck',
      ]) {
        delete w[name];
      }
    },
    sent(seq, steps) {
      if (steps.some(docStep)) roundTrips.sent(seq, stepKind(steps), performance.now());
      if (trips && steps.some((s) => s.type === 'preview')) trips.sent(seq, performance.now());
    },
    shown(seq, view) {
      trips?.shown(seq, performance.now());
      const done = roundTrips.shown(seq, performance.now());
      if (done) send('edit-roundtrip', done);
      // 長い音声を開いてレベルが届いたら 1 回、描画を測る（面の大きさが決まるのを待つ）
      if (
        !benched &&
        parts &&
        view.peaks.rev !== null &&
        view.frames / Math.max(1, view.rate) >= AUTO_BENCH_SECONDS
      ) {
        benched = true;
        const p = parts;
        setTimeout(() => {
          if (parts === p) void runChecks(['edit-wave'], p);
        }, 2000);
      }
    },
    placed(record: PlacedRecord) {
      const last = run[run.length - 1];
      const contiguous = last !== undefined && record.abs === last.abs + (last.end - last.start);
      if (record.fadeIn || (last && !contiguous)) flushRun();
      if (!record.fadeIn) run.push(record);
      if (run.length >= RUN_SEGMENTS) flushRun();
    },
    crossfade(record: CrossfadeRecord) {
      flushRun();
      void runCrossfadeCheck(record).then(
        (report) => {
          if (report) send('edit-crossfade', report);
        },
        (error: unknown) =>
          send('edit-crossfade', { error: error instanceof Error ? error.message : String(error) }),
      );
    },
    fetched(url, ms) {
      const kind = url.includes('/pcm/')
        ? 'pcm'
        : url.includes('/peaks/')
          ? 'peaks'
          : url.includes('/spec/')
            ? 'spec'
            : null;
      if (!kind) return;
      const list = fetches[kind];
      list.push(ms);
      if (list.length >= BATCH) {
        send('edit-fetch', { kind, ...stats(list) });
        list.length = 0;
      }
    },
  };
}
