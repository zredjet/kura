import { type RefObject, useLayoutEffect, useRef, useState } from 'react';

import { ChevronDownIcon } from '../../../components/icons/ChevronDownIcon';
import { type MenuEntry, openMenuBelow } from '../../../components/Menu/menuStore';
import { editorAudio } from '../../../i18n/ja/editor/audio';
import type { EditAudioNodeDto } from '../../../ipc/edit';
import { useThemeStore } from '../../../stores/themeStore';
import { useEditorStore } from '../editorStore';
import styles from './Audio.module.css';
import {
  audioController,
  setSpectroPort,
  setSpectrogramSettings,
  spectrogramController,
  useAudioStore,
} from './audioStore';
import {
  DEFAULT_SPECTRO_STOPS,
  type Rgba,
  SPECTRO_FLOORS,
  SPECTRO_TOKENS,
  parseCssColor,
} from './spectroLut';
import { OUTPUT_PORT } from './spectrogramController';
import {
  channelsLabel,
  sameChannels,
  spectroChannelOptions,
  spectroPortLabel,
  spectroPortNodes,
  spectroPortShape,
  usableSpectroChannels,
} from './spectrogramModel';
import { dpr, WaveStage } from './WaveStage';

const t = editorAudio;
const tg = t.spectrogram;

/** ノードがないとき（同じ配列を返して描き直しを増やさない）。 */
const NO_NODES: readonly EditAudioNodeDto[] = [];

/** ラベルをレーンの上端からあける量（CSS px。画面のイメージの 6px）。 */
const CHIP_GAP = 6;

/** 色の段（`--spectro-0`〜`4`）を計算した色で読む（読めない段は既定）と、レーンの地（`--spectro-0`）。 */
export function resolveSpectroColors(host: HTMLElement): { stops: Rgba[]; background: string } {
  const probe = document.createElement('span');
  probe.style.display = 'none';
  host.appendChild(probe);
  const read = (token: string): string => {
    probe.style.color = '';
    probe.style.color = `var(${token})`;
    return getComputedStyle(probe).color;
  };
  const values = SPECTRO_TOKENS.map(read);
  probe.remove();
  const black: Rgba = [0, 0, 0, 255];
  const stops = values.map((v, i): Rgba => parseCssColor(v) ?? DEFAULT_SPECTRO_STOPS[i] ?? black);
  const first = stops[0] ?? black;
  return { stops, background: values[0] || `rgb(${first[0]}, ${first[1]}, ${first[2]})` };
}

/** 面の canvas（波形の canvas の下。描くのは `SpectrogramController`）。 */
function SpectroCanvas() {
  const ref = useRef<HTMLCanvasElement>(null);
  const openId = useEditorStore((s) => s.openId);
  const phase = useEditorStore((s) => s.phase);
  useLayoutEffect(() => {
    const controller = spectrogramController();
    const canvas = ref.current;
    const host = canvas?.parentElement;
    if (!controller || !canvas || !host) return;
    const { stops, background } = resolveSpectroColors(host);
    controller.setColors(stops, background);
    controller.attach(canvas);
    const measure = () => {
      const r = host.getBoundingClientRect();
      controller.resize(r.width, r.height, dpr());
    };
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(host);
    const unsubTheme = useThemeStore.subscribe((st, prev) => {
      if (st.themeRevision === prev.themeRevision) return;
      const next = resolveSpectroColors(host);
      controller.setColors(next.stops, next.background);
    });
    window.addEventListener('resize', measure);
    return () => {
      unsubTheme();
      observer.disconnect();
      window.removeEventListener('resize', measure);
      controller.detach();
    };
  }, [openId, phase]);
  return <canvas ref={ref} className={styles.wave} aria-hidden="true" />;
}

/** 最初のレーンの上端（舞台の中の CSS px。波形の面が割り付けたあとに測る）。 */
function useLanesTop(ref: RefObject<HTMLElement | null>): number | null {
  const [top, setTop] = useState<number | null>(null);
  const openId = useEditorStore((s) => s.openId);
  const phase = useEditorStore((s) => s.phase);
  useLayoutEffect(() => {
    const host = ref.current?.parentElement;
    if (!host) return;
    let id = 0;
    const read = () => {
      const c = audioController();
      if (c) setTop(Math.round(c.inner().y + (c.layout().lanes[0]?.y ?? 0)));
    };
    // 開いたときは今の割り付けで置き、大きさが替わったら次の描く時刻に読み直す（波形の面の余白は舞台の ResizeObserver が
    // 決め、こちらが先に呼ばれることがある）
    read();
    const measure = () => {
      cancelAnimationFrame(id);
      id = requestAnimationFrame(read);
    };
    const observer = new ResizeObserver(measure);
    observer.observe(host);
    const topBar = host.closest('[data-editor]')?.querySelector('[data-editor-top]');
    if (topBar) observer.observe(topBar);
    window.addEventListener('resize', measure);
    return () => {
      cancelAnimationFrame(id);
      observer.disconnect();
      window.removeEventListener('resize', measure);
    };
  }, [ref, openId, phase]);
  return top;
}

/**
 * 面の右上の表示の設定（表示だけ。文書に入らない。M17 段 8）：表示対象（出力・操作の前｜後）・チャンネル・下限 dB と、色の凡例。
 * 押せるものは枠と地を付け、凡例は押せない文字にする（スペクトルの面と同じ見分け方）。メディアの上なので地は --scrim。
 */
function SpectrogramControls() {
  const ref = useRef<HTMLDivElement>(null);
  const top = useLanesTop(ref);
  const settings = useAudioStore((s) => s.spectrogram);
  const port = useAudioStore((s) => s.spectroPort);
  const nodes = useAudioStore((s) => s.view?.nodes) ?? NO_NODES;
  const known = useAudioStore((s) => s.spectroState);
  const outRate = useAudioStore((s) => s.view?.rate ?? s.source?.rate ?? 48_000);
  const outChannels = useAudioStore((s) => s.view?.channels ?? s.source?.channels ?? 2);
  const shape = spectroPortShape(port, nodes, { rate: outRate, channels: outChannels }, known);
  const channels = usableSpectroChannels(settings.channels, shape.channels);
  const options = spectroChannelOptions(shape.channels);
  const portLabel = spectroPortLabel(port, nodes);
  const channelLabel = channelsLabel(channels, shape.channels);
  const floorLabel = tg.floorValue(settings.floor);

  const portEntries = (): MenuEntry[] => {
    const list = spectroPortNodes(nodes);
    const entries: MenuEntry[] = [
      {
        label: tg.portOutput,
        checked: port.node === null,
        onSelect: () => setSpectroPort(OUTPUT_PORT),
      },
    ];
    if (list.length > 0) entries.push('separator');
    for (const n of list) {
      entries.push({
        label: n.name,
        submenu: (['input', 'output'] as const).map((side) => ({
          label: tg.portSide[side],
          checked: port.node === n.id && port.side === side,
          onSelect: () => setSpectroPort({ node: n.id, side }),
        })),
      });
    }
    return entries;
  };

  return (
    <div
      ref={ref}
      className={styles.spectroControls}
      style={top === null ? undefined : { top: top + CHIP_GAP }}
    >
      <button
        type="button"
        className={`${styles.specButton} ${styles.onMedia}`}
        aria-haspopup="menu"
        aria-label={t.spectrum.valueLabel(tg.port, portLabel)}
        title={tg.port}
        onClick={(e) => openMenuBelow(e.currentTarget, tg.port, portEntries())}
      >
        {portLabel}
        <ChevronDownIcon size={12} strokeWidth={2} />
      </button>
      <button
        type="button"
        className={`${styles.specButton} ${styles.onMedia}`}
        aria-haspopup="menu"
        aria-label={t.spectrum.valueLabel(tg.channels, channelLabel)}
        title={tg.channels}
        disabled={options.length < 2}
        onClick={(e) =>
          openMenuBelow(
            e.currentTarget,
            tg.channels,
            options.map((o) => ({
              label: o.label,
              checked: sameChannels(o.value, channels),
              onSelect: () => setSpectrogramSettings({ channels: o.value }),
            })),
          )
        }
      >
        {channelLabel}
        <ChevronDownIcon size={12} strokeWidth={2} />
      </button>
      <button
        type="button"
        className={`${styles.specButton} ${styles.onMedia}`}
        aria-haspopup="menu"
        aria-label={t.spectrum.valueLabel(tg.floor, floorLabel)}
        title={tg.floor}
        onClick={(e) =>
          openMenuBelow(
            e.currentTarget,
            tg.floor,
            SPECTRO_FLOORS.map((v) => ({
              label: tg.floorChoice(v),
              checked: v === settings.floor,
              onSelect: () => setSpectrogramSettings({ floor: v }),
            })),
          )
        }
      >
        {floorLabel}
        <ChevronDownIcon size={12} strokeWidth={2} />
      </button>
      <span className={styles.spectroLegend} role="img" aria-label={tg.legendLabel(settings.floor)}>
        <span aria-hidden="true">{tg.legendLow(settings.floor)}</span>
        <span className={styles.spectroBar} aria-hidden="true" />
        <span aria-hidden="true">{tg.legendHigh}</span>
      </span>
    </div>
  );
}

/**
 * スペクトログラムの面の舞台（M17 段 8）：波形の舞台（目盛り・全体図・選択・マーカー・カーソル・再生位置とズーム・パン・選択の編集操作）
 * の canvas の下に面の canvas を敷き、右上に表示の設定を置く。
 */
export function SpectrogramStage() {
  const item = useEditorStore((s) => s.item);
  return (
    <WaveStage underlay={<SpectroCanvas />} label={item ? tg.of(item.title) : tg.face}>
      <SpectrogramControls />
    </WaveStage>
  );
}
