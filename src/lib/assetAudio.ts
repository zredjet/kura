/**
 * 素材の音を鳴らす関数（docs/design.md §3.1）：ループの試聴（Audition）と、選んだ短い音声の即再生（SfxPlayer）。
 * Web Audio には差し替えられる関数（ContextLike）の向こうで触る（jsdom に AudioContext がないので、テストはダミーで回す）。
 *
 * ループの試聴の規約（src/lib/asset/audition.ts の注。あとで「簡単にする」直しで崩されやすいので、テストで守る）：
 * - loopStart・loopEnd には触れない（SourceLike に持たせない）。本体だけのバッファを loop = true で回す。
 * - コンテキストは元のレートで作る（違うレートは補間になる）。作れなければ試聴しない。
 * - 始める時刻はフレームの境にそろえ、前奏のあとの本体は「開始のフレーム + 前奏のフレーム数」÷ レートに置く。
 * - ループ点・長さは /pcm の応答（同じ読み取りの値）を正とし、DB の値と違えば計画し直して 1 回だけ取り直す。
 * - 試聴の設定の区間（素材の設定。M13）は、応答の長さに収まるときだけファイルのループ点の代わりに回す（`auditionLoop`）。
 *   応答と比べ直すのはファイルのループ点（応答の kura チャンクにあるのはファイルのループ点なので）。
 */

import {
  type AuditionFacts,
  auditionLoop,
  type AuditionOptions,
  type AuditionPlan,
  auditionPosition,
  DEFAULT_AUDITION,
  planAudition,
  rangesOf,
} from './asset/audition';
import { type Pcm, readPcmWav } from './asset/wav';

/** AudioParam のうち使う箇所。 */
export interface AudioParamLike {
  value: number;
  setValueAtTime(value: number, when: number): unknown;
  linearRampToValueAtTime(value: number, when: number): unknown;
  cancelScheduledValues(when: number): unknown;
}

/** つなぐ先（AudioNode のうち使う箇所）。 */
export interface AudioNodeLike {
  disconnect(): void;
}

export interface GainLike extends AudioNodeLike {
  readonly gain: AudioParamLike;
  connect(dest: AudioNodeLike): unknown;
}

/** BiquadFilterNode のうち使う箇所（音声エディタのソロのバンドパス。M17 段 6）。 */
export interface BiquadLike extends AudioNodeLike {
  type: string;
  readonly frequency: AudioParamLike;
  readonly Q: AudioParamLike;
  connect(dest: AudioNodeLike): unknown;
}

/** AudioBuffer のうち使う箇所。 */
export interface BufferLike {
  readonly length: number;
  readonly sampleRate: number;
  readonly numberOfChannels: number;
  copyToChannel(source: Float32Array<ArrayBuffer>, channel: number): void;
}

/** AudioBufferSourceNode のうち使う箇所。loopStart・loopEnd は持たせない（使うとサンプルがずれる）。 */
export interface SourceLike extends AudioNodeLike {
  buffer: BufferLike | null;
  loop: boolean;
  onended: ((ev: Event) => unknown) | null;
  connect(dest: AudioNodeLike): unknown;
  start(when?: number, offset?: number): void;
  stop(when?: number): void;
}

/** AudioContext のうち使う箇所。 */
export interface ContextLike {
  readonly sampleRate: number;
  readonly currentTime: number;
  readonly destination: AudioNodeLike;
  createBuffer(channels: number, frames: number, rate: number): BufferLike;
  createBufferSource(): SourceLike;
  createGain(): GainLike;
  createBiquadFilter(): BiquadLike;
  decodeAudioData(data: ArrayBuffer): Promise<BufferLike>;
  resume(): Promise<void>;
  close(): Promise<void>;
}

/** 本物のコンテキストを作る（`rate` を省くと装置のレート）。型の上で AudioContext が ContextLike を満たすことも確認する。 */
export function browserContext(rate?: number): ContextLike {
  const ctx: AudioContext = new AudioContext(rate === undefined ? undefined : { sampleRate: rate });
  return ctx;
}

/** コンテキストのキー：元のレート、または装置のレート。 */
type ContextKey = number | 'device';

/**
 * コンテキストを元のレートごとに 1 つだけ持って使い回す（新しく使ったものを後ろへ）。`max` を超えたら、いちばん長く使っていない
 * ものを閉じる。持ち主（ライブラリの画面）を離れるときに `closeAll` で全部閉じる。
 *
 * 鳴らし続ける使い編集操作（エディタの再生。M13）は `hold` で使用中のマークを立てる。マークのあるコンテキストは追い出さない（マークのないものが
 * なければ上限を超えて作る）。マークはキー（レート）に付くので、作る前に立ててもよい。
 */
export class ContextPool {
  private readonly contexts = new Map<ContextKey, ContextLike>();
  private readonly holds = new Map<ContextKey, number>();

  constructor(
    private readonly create: (rate?: number) => ContextLike,
    private readonly max = 3,
  ) {
    if (!(max >= 1)) throw new RangeError('コンテキストの数の上限は 1 以上です');
  }

  /** 持っているコンテキストの数。 */
  get size(): number {
    return this.contexts.size;
  }

  /** レート `rate`（省けば装置のレート）のコンテキスト。 */
  get(rate?: number): ContextLike {
    const key: ContextKey = rate ?? 'device';
    const found = this.contexts.get(key);
    if (found) {
      this.contexts.delete(key);
      this.contexts.set(key, found);
      return found;
    }
    while (this.contexts.size >= this.max) {
      let victim: ContextKey | null = null;
      for (const k of this.contexts.keys()) {
        if (!this.isHeld(k)) {
          victim = k;
          break;
        }
      }
      if (victim === null) break;
      void this.contexts.get(victim)?.close();
      this.contexts.delete(victim);
    }
    const ctx = this.create(rate);
    this.contexts.set(key, ctx);
    return ctx;
  }

  /** レート `rate` のコンテキストに使用中のマークを立てる（戻り値で外す。2 回呼んでも 1 回だけ外す）。 */
  hold(rate?: number): () => void {
    const key: ContextKey = rate ?? 'device';
    this.holds.set(key, (this.holds.get(key) ?? 0) + 1);
    let released = false;
    return () => {
      if (released) return;
      released = true;
      const n = (this.holds.get(key) ?? 1) - 1;
      if (n > 0) this.holds.set(key, n);
      else this.holds.delete(key);
    };
  }

  /** 持っているレート `rate` のコンテキスト（作らない・使った順も変えない。なければ undefined。自己点検）。 */
  peek(rate?: number): ContextLike | undefined {
    return this.contexts.get(rate ?? 'device');
  }

  /** 使用中のマークがあるか。 */
  isHeld(rate?: number | 'device'): boolean {
    return (this.holds.get(rate ?? 'device') ?? 0) > 0;
  }

  /** 全部を閉じる。 */
  closeAll(): void {
    for (const ctx of this.contexts.values()) void ctx.close();
    this.contexts.clear();
  }
}

/** 鳴らし始めた試聴（継ぎ目の自己点検 `VITE_KURA_CHECK` が、同じバッファと同じ組み立てで照合する）。 */
export interface ScheduledAudition {
  hash: string;
  plan: AuditionPlan;
  rate: number;
  /** 計画の区間の順（`rangesOf`）に読んだ PCM。 */
  pcms: readonly Pcm[];
}

export interface AuditionDeps {
  pool: ContextPool;
  /** `kura://localhost/pcm/{hash}/{from}-{to}` のバイト列。 */
  fetchPcm(hash: string, from: number, to: number): Promise<ArrayBuffer>;
  /** 音量（0〜1。再生の設定）。 */
  volume(): number;
  /** 止まったとき（止めた・継ぎ目だけの試聴が終わった）。 */
  onStop?(): void;
  /** 鳴らし始めたとき（dev の継ぎ目の自己点検だけが使う）。 */
  onScheduled?(scheduled: ScheduledAudition): void;
}

/** 長さ・ループ点を知らずに始めるときに分かっていること（解析の事実と、素材の設定の試聴のループ）。 */
export interface AuditionHint {
  rate: number;
  channels: number;
  /**
   * 試聴の設定の区間 [始まり, 終わり)（素材の設定 `loopRange`）。応答の長さに収まればファイルのループ点の代わりに回し、
   * 超えればファイルのループ点（`auditionLoop`）。省けばファイルのループ点。
   */
  loop?: readonly [number, number] | null;
}

/** 回す区間の決め方（ファイルのループ点と試聴の設定。応答と比べ直すのはファイルのループ点）。 */
interface LoopSource {
  file: readonly [number, number] | null;
  setting: readonly [number, number] | null;
}

export type AuditionOutcome =
  | { status: 'playing'; plan: AuditionPlan; facts: AuditionFacts }
  /** 待つ間に止めた・次を始めた。 */
  | { status: 'superseded' }
  /** 試聴できない（レート・区間・応答が合わない）。 */
  | { status: 'unsupported' }
  /** 取れなかった（混んでいる 503 など）。 */
  | { status: 'failed'; error: unknown };

/** コンテキストを始めてから最初の音までの余裕（秒）。 */
const LEAD_IN_SECONDS = 0.05;
/** 取得を待つ間に止めた・次を始めたマーク。 */
const SUPERSEDED = Symbol('superseded');

/** コンテキストを取る（そのレートのコンテキストを作れない環境では NotSupportedError になるので null）。 */
function contextOf(pool: ContextPool, rate?: number): ContextLike | null {
  try {
    return pool.get(rate);
  } catch {
    return null;
  }
}

/** resume を始める（キー・クリックの処理の中で）。待たずに終わる経路でも、失敗を未処理のまま残さない。 */
function resumeOf(ctx: ContextLike): Promise<void> {
  const p = ctx.resume();
  p.catch(() => undefined);
  return p;
}

function sameLoop(
  a: readonly [number, number] | null,
  b: readonly [number, number] | null,
): boolean {
  return a === b || (a !== null && b !== null && a[0] === b[0] && a[1] === b[1]);
}

/** ループの試聴：一度に 1 つだけ。始めると前のものを止める。 */
export class Audition {
  private sources: SourceLike[] = [];
  private gain: GainLike | null = null;
  private token = 0;
  /** 鳴らしている試聴の時刻の基準（位置を求める）。 */
  private timing: {
    ctx: ContextLike;
    plan: AuditionPlan;
    rate: number;
    startFrame: number;
  } | null = null;

  constructor(private readonly deps: AuditionDeps) {}

  get playing(): boolean {
    return this.sources.length > 0;
  }

  /** 鳴っている元のファイルの位置（フレーム）。鳴らしていなければ null。 */
  position(): number | null {
    const t = this.timing;
    if (!t || !this.playing) return null;
    return auditionPosition(t.plan, Math.round(t.ctx.currentTime * t.rate) - t.startFrame);
  }

  /**
   * 試聴を始める。キー・クリックの処理の中から呼ぶ（コンテキストの resume を、取得を待つ前に呼ぶため）。
   * 本体が上限を超えるものは継ぎ目の前後だけを鳴らす。
   */
  async start(
    hash: string,
    facts: AuditionFacts,
    options: Partial<AuditionOptions> = {},
  ): Promise<AuditionOutcome> {
    this.stop();
    const token = ++this.token;
    const opts = { ...DEFAULT_AUDITION, ...options };
    const plan = planAudition(facts, opts);
    if (!plan) return { status: 'unsupported' };
    const ctx = contextOf(this.deps.pool, facts.rate);
    if (!ctx || ctx.sampleRate !== facts.rate) return { status: 'unsupported' };
    const resumed = resumeOf(ctx);
    return this.run(ctx, resumed, token, hash, facts, plan, opts, {
      file: facts.loop,
      setting: null,
    });
  }

  /**
   * 長さ・ループ点を /pcm の応答で知ってから試聴を始める（鳴らす区間は PCM と同じ読み取りの長さ・ループ点で計画する。素材の
   * 欄の `facts.audio.frames` は解析のときの長さで、デコーダが変わるとサンプルがずれるので使わない。一覧の概要には長さがない）。
   * 先頭の 1 フレームを取り、応答の `kura` チャンクで計画してから取る。応答のレート・チャンネルが `hint` と違えば試聴しない。
   * `hint.loop`（試聴の設定の区間）が応答の長さに収まれば、ファイルのループ点の代わりにそれを回す。
   * キー・クリックの処理の中から呼ぶ（resume は取る前）。
   */
  async startProbed(
    hash: string,
    hint: AuditionHint,
    options: Partial<AuditionOptions> = {},
  ): Promise<AuditionOutcome> {
    this.stop();
    const token = ++this.token;
    const opts = { ...DEFAULT_AUDITION, ...options };
    const ctx = contextOf(this.deps.pool, hint.rate);
    if (!ctx || ctx.sampleRate !== hint.rate) return { status: 'unsupported' };
    const resumed = resumeOf(ctx);
    let probe: Pcm | null;
    try {
      probe = readPcmWav(await this.deps.fetchPcm(hash, 0, 1), opts.capBytes);
    } catch (error) {
      return token === this.token ? { status: 'failed', error } : { status: 'superseded' };
    }
    if (token !== this.token) return { status: 'superseded' };
    if (!probe || probe.rate !== hint.rate || probe.channels !== hint.channels) {
      return { status: 'unsupported' };
    }
    const loops: LoopSource = { file: probe.info.loop, setting: hint.loop ?? null };
    const facts: AuditionFacts = {
      frames: probe.info.total,
      rate: hint.rate,
      channels: hint.channels,
      loop: auditionLoop(loops.setting, probe.info.total, loops.file),
    };
    const plan = planAudition(facts, opts);
    if (!plan) return { status: 'unsupported' };
    return this.run(ctx, resumed, token, hash, facts, plan, opts, loops);
  }

  /** 計画の区間を取って鳴らす（start・startProbed の続き）。 */
  private async run(
    ctx: ContextLike,
    resumed: Promise<void>,
    token: number,
    hash: string,
    facts: AuditionFacts,
    plan: AuditionPlan,
    opts: AuditionOptions,
    loops: LoopSource,
  ): Promise<AuditionOutcome> {
    let loaded: Awaited<ReturnType<Audition['load']>>;
    try {
      loaded = await this.load(hash, facts, plan, opts, loops, token);
    } catch (error) {
      return token === this.token ? { status: 'failed', error } : { status: 'superseded' };
    }
    if (loaded === SUPERSEDED || token !== this.token) return { status: 'superseded' };
    if (!loaded) return { status: 'unsupported' };
    try {
      await resumed;
    } catch (error) {
      return token === this.token ? { status: 'failed', error } : { status: 'superseded' };
    }
    if (token !== this.token) return { status: 'superseded' };
    this.schedule(ctx, loaded.plan, loaded.facts.rate, loaded.pcms, token);
    this.deps.onScheduled?.({
      hash,
      plan: loaded.plan,
      rate: loaded.facts.rate,
      pcms: loaded.pcms,
    });
    return { status: 'playing', plan: loaded.plan, facts: loaded.facts };
  }

  /**
   * 計画の区間を取って読む。応答のループ点（ファイルのループ点）・長さ・デコーダが DB の値と違えば、応答の値で計画し直して
   * 1 回だけ取り直す（試聴の設定の区間は、新しい長さに収まるかを再確認する）。
   */
  private async load(
    hash: string,
    facts: AuditionFacts,
    plan: AuditionPlan,
    opts: AuditionOptions,
    loops: LoopSource,
    token: number,
  ): Promise<{ plan: AuditionPlan; facts: AuditionFacts; pcms: Pcm[] } | null | typeof SUPERSEDED> {
    let want = facts;
    let file = loops.file;
    let current = plan;
    for (let attempt = 0; attempt < 2; attempt++) {
      const ranges = rangesOf(current);
      const bufs = await Promise.all(ranges.map(([a, b]) => this.deps.fetchPcm(hash, a, b)));
      if (token !== this.token) return SUPERSEDED;
      const pcms: Pcm[] = [];
      for (const [i, buf] of bufs.entries()) {
        const pcm = readPcmWav(buf, opts.capBytes);
        const range = ranges[i];
        if (!pcm || !range) return null;
        const [a, b] = range;
        const exact =
          pcm.rate === want.rate &&
          pcm.channels === want.channels &&
          pcm.info.start === a &&
          pcm.frames === b - a;
        if (!exact) return null;
        pcms.push(pcm);
      }
      const first = pcms[0]?.info;
      if (!first) return null;
      const agree = pcms.every(
        (p) =>
          p.info.total === first.total &&
          sameLoop(p.info.loop, first.loop) &&
          p.info.decoder === first.decoder,
      );
      if (agree && first.total === want.frames && sameLoop(first.loop, file)) {
        return { plan: current, facts: want, pcms };
      }
      if (attempt === 1) return null;
      file = first.loop;
      want = {
        ...want,
        frames: first.total,
        loop: auditionLoop(loops.setting, first.total, first.loop),
      };
      const next = planAudition(want, opts);
      if (!next) return null;
      current = next;
    }
    return null;
  }

  private schedule(
    ctx: ContextLike,
    plan: AuditionPlan,
    rate: number,
    pcms: Pcm[],
    token: number,
  ): void {
    const gain = ctx.createGain();
    gain.gain.value = this.deps.volume();
    gain.connect(ctx.destination);
    this.gain = gain;
    // フレームの境にそろえた開始のフレーム。前奏・本体の時刻は整数のフレームから求める（丸めを同じ向きにする）
    const startFrame = Math.ceil((ctx.currentTime + LEAD_IN_SECONDS) * rate);
    this.timing = { ctx, plan, rate, startFrame };
    const make = (pcm: Pcm, looping: boolean): SourceLike => {
      const buffer = ctx.createBuffer(pcm.channels, pcm.frames, rate);
      pcm.planes.forEach((plane, ch) => buffer.copyToChannel(plane, ch));
      const s = ctx.createBufferSource();
      s.buffer = buffer;
      s.loop = looping;
      s.connect(gain);
      this.sources.push(s);
      return s;
    };
    const [first, second] = pcms;
    if (!first) return;
    if (plan.mode === 'loop') {
      if (second) {
        make(first, false).start(startFrame / rate);
        make(second, true).start((startFrame + first.frames) / rate);
      } else {
        make(first, true).start(startFrame / rate, plan.offset / rate);
      }
    } else if (second) {
      make(first, false).start(startFrame / rate);
      const head = make(second, false);
      head.onended = () => {
        if (token === this.token) this.stop();
      };
      head.start((startFrame + first.frames) / rate);
    }
  }

  /** 止める（鳴らしていなければ何もしない）。待っている試聴も取り消す。 */
  stop(): void {
    this.token++;
    this.timing = null;
    if (this.sources.length === 0) return;
    for (const s of this.sources) {
      s.onended = null;
      try {
        s.stop();
      } catch {
        // 始まる前に止めた
      }
      s.disconnect();
    }
    this.sources = [];
    this.gain?.disconnect();
    this.gain = null;
    this.deps.onStop?.();
  }

  /** 使い終えたとき（インスペクタを離れた）。コンテキストを閉じるのは ContextPool の持ち主。 */
  dispose(): void {
    this.stop();
  }
}

export interface SfxDeps {
  pool: ContextPool;
  /** 鳴らす音声のバイト列（`playUrl` を fetch したもの）。 */
  fetchAudio(hash: string): Promise<ArrayBuffer>;
  /** 音量（0〜1。再生の設定）。 */
  volume(): number;
  /** 解いた音を持つ上限（バイト。浮動小数の大きさ）。既定 32MiB。 */
  maxCacheBytes?: number;
}

/** 前の音を下げて止める長さ（秒）。 */
const SFX_FADE_SECONDS = 0.01;

/**
 * 選んだ短い音声をすぐ鳴らす（装置のレートのコンテキストで decodeAudioData。効果音では時間軸のずれは問題にならない）。
 * 一度に 1 つだけで、次の音は前の音を 10ms で下げて止める。解いた音は上限まで持つ（古いものから捨てる）。
 */
export class SfxPlayer {
  private readonly cache = new Map<string, BufferLike>();
  private cacheBytes = 0;
  private current: { source: SourceLike; gain: GainLike; ctx: ContextLike } | null = null;
  private token = 0;

  constructor(private readonly deps: SfxDeps) {}

  async play(hash: string): Promise<'playing' | 'superseded' | 'failed'> {
    const token = ++this.token;
    this.stop();
    const ctx = contextOf(this.deps.pool);
    if (!ctx) return 'failed';
    const resumed = resumeOf(ctx);
    let buffer = this.cache.get(hash);
    try {
      if (buffer) {
        this.cache.delete(hash);
        this.cache.set(hash, buffer);
      } else {
        const data = await this.deps.fetchAudio(hash);
        if (token !== this.token) return 'superseded';
        buffer = await ctx.decodeAudioData(data);
        this.remember(hash, buffer);
      }
      await resumed;
    } catch {
      return token === this.token ? 'failed' : 'superseded';
    }
    if (token !== this.token) return 'superseded';
    const gain = ctx.createGain();
    gain.gain.value = this.deps.volume();
    gain.connect(ctx.destination);
    const source = ctx.createBufferSource();
    source.buffer = buffer;
    source.connect(gain);
    source.onended = () => {
      if (this.current?.source === source) {
        source.disconnect();
        gain.disconnect();
        this.current = null;
      }
    };
    source.start(0);
    this.current = { source, gain, ctx };
    return 'playing';
  }

  /** 鳴らしている音を 10ms で下げて止める。 */
  stop(): void {
    const cur = this.current;
    if (!cur) return;
    this.current = null;
    const end = cur.ctx.currentTime + SFX_FADE_SECONDS;
    cur.gain.gain.setValueAtTime(cur.gain.gain.value, cur.ctx.currentTime);
    cur.gain.gain.linearRampToValueAtTime(0, end);
    try {
      cur.source.stop(end);
    } catch {
      // もう止まっている
    }
  }

  private remember(hash: string, buffer: BufferLike): void {
    const max = this.deps.maxCacheBytes ?? 32 * 1024 * 1024;
    const bytes = (b: BufferLike) => b.length * b.numberOfChannels * 4;
    this.cache.set(hash, buffer);
    this.cacheBytes += bytes(buffer);
    for (const [key, b] of this.cache) {
      if (this.cacheBytes <= max || key === hash) break;
      this.cache.delete(key);
      this.cacheBytes -= bytes(b);
    }
  }
}
