import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { jaLibrary } from '../../../i18n/ja/library';
import { modelOrbitUrl } from '../../../ipc/media';
import { notifyLibraryReset } from '../../../stores/libraryReset';
import { useThemeStore } from '../../../stores/themeStore';
import {
  KMSH_HEADER_BYTES,
  KMSH_SUBMESH_BYTES,
  KMSH_TEXTURE_BYTES,
  KMSH_VERTEX_BYTES,
} from './meshParser';
import { ModelViewer } from './ModelViewer';
import { FRAG_SOURCE } from './webglRenderer';

const HASH = '01'.repeat(32);
const HASH_B = '02'.repeat(32);

function makeKmshBuffer(opts: { alphaMode?: number } = {}): ArrayBuffer {
  const vOffset = KMSH_HEADER_BYTES + KMSH_SUBMESH_BYTES + KMSH_TEXTURE_BYTES;
  const vBytes = 3 * KMSH_VERTEX_BYTES;
  const iOffset = vOffset + vBytes;
  const iBytes = 3 * 4;
  const tOffset = iOffset + iBytes;
  const tBytes = 4 * 4;
  const total = tOffset + tBytes;

  const buf = new ArrayBuffer(total);
  const dv = new DataView(buf);
  const u8 = new Uint8Array(buf);
  u8.set([0x4b, 0x4d, 0x53, 0x48], 0); // KMSH
  dv.setUint32(4, 1, true);
  dv.setUint32(12, 1, true);
  dv.setUint32(16, 1, true);
  dv.setUint32(20, 3, true);
  dv.setUint32(24, 3, true);
  dv.setUint32(28, total, true);

  const sm = KMSH_HEADER_BYTES;
  dv.setUint32(sm, vOffset, true);
  dv.setUint32(sm + 4, 3, true);
  dv.setUint32(sm + 8, iOffset, true);
  dv.setUint32(sm + 12, 3, true);
  dv.setFloat32(sm + 16, 1, true);
  dv.setFloat32(sm + 20, 1, true);
  dv.setFloat32(sm + 24, 1, true);
  dv.setFloat32(sm + 28, 1, true);
  dv.setFloat32(sm + 32, 0.2, true);
  dv.setFloat32(sm + 36, 0.8, true);
  dv.setFloat32(sm + 40, 0.5, true);
  dv.setUint32(sm + 44, opts.alphaMode ?? 0, true);
  dv.setUint32(sm + 48, 0, true);
  dv.setInt32(sm + 52, 0, true);

  const tx = sm + KMSH_SUBMESH_BYTES;
  dv.setUint32(tx, 2, true);
  dv.setUint32(tx + 4, 2, true);
  dv.setUint32(tx + 8, tOffset, true);
  dv.setUint32(tx + 12, tBytes, true);

  const verts = [
    [0, 0, 0, 0, 0, 1, 0, 0],
    [1, 0, 0, 0, 0, 1, 1, 0],
    [0, 1, 0, 0, 0, 1, 0, 1],
  ];
  for (let i = 0; i < verts.length; i += 1) {
    const off = vOffset + i * KMSH_VERTEX_BYTES;
    const v = verts[i]!;
    for (let k = 0; k < 8; k += 1) {
      dv.setFloat32(off + k * 4, v[k]!, true);
    }
    u8.set([255, 255, 255, 255], off + 32);
  }
  new Uint32Array(buf, iOffset, 3).set([0, 1, 2]);
  u8.fill(200, tOffset, total);
  return buf;
}

function createMockGl() {
  const gl = {
    VERTEX_SHADER: 0x8b31,
    FRAGMENT_SHADER: 0x8b30,
    COMPILE_STATUS: 0x8b81,
    LINK_STATUS: 0x8b82,
    TEXTURE_2D: 0x0de1,
    TEXTURE0: 0x84c0,
    RGBA: 0x1908,
    UNSIGNED_BYTE: 0x1401,
    UNSIGNED_INT: 0x1405,
    FLOAT: 0x1406,
    UNPACK_ALIGNMENT: 0x0cf5,
    TEXTURE_WRAP_S: 0x2802,
    TEXTURE_WRAP_T: 0x2803,
    TEXTURE_MIN_FILTER: 0x2801,
    TEXTURE_MAG_FILTER: 0x2800,
    REPEAT: 0x2901,
    CLAMP_TO_EDGE: 0x812f,
    MIRRORED_REPEAT: 0x8370,
    NEAREST: 0x2600,
    LINEAR: 0x2601,
    LINEAR_MIPMAP_LINEAR: 0x2703,
    ARRAY_BUFFER: 0x8892,
    ELEMENT_ARRAY_BUFFER: 0x8893,
    STATIC_DRAW: 0x88e4,
    COLOR_BUFFER_BIT: 0x4000,
    DEPTH_BUFFER_BIT: 0x0100,
    DEPTH_TEST: 0x0b71,
    LEQUAL: 0x0203,
    BLEND: 0x0be2,
    ONE: 1,
    SRC_ALPHA: 0x0302,
    ONE_MINUS_SRC_ALPHA: 0x0303,
    CULL_FACE: 0x0b44,
    BACK: 0x0405,
    TRIANGLES: 0x0004,
    LINES: 0x0001,
    createShader: vi.fn(() => ({})),
    shaderSource: vi.fn(),
    compileShader: vi.fn(),
    getShaderParameter: vi.fn(() => true),
    getShaderInfoLog: vi.fn(() => ''),
    deleteShader: vi.fn(),
    createProgram: vi.fn(() => ({})),
    attachShader: vi.fn(),
    linkProgram: vi.fn(),
    getProgramParameter: vi.fn(() => true),
    getProgramInfoLog: vi.fn(() => ''),
    deleteProgram: vi.fn(),
    getUniformLocation: vi.fn((_p: unknown, name: string) => ({ name })),
    createTexture: vi.fn(() => ({})),
    bindTexture: vi.fn(),
    pixelStorei: vi.fn(),
    texImage2D: vi.fn(),
    texParameteri: vi.fn(),
    generateMipmap: vi.fn(),
    deleteTexture: vi.fn(),
    createSampler: vi.fn(() => ({})),
    bindSampler: vi.fn(),
    samplerParameteri: vi.fn(),
    deleteSampler: vi.fn(),
    createVertexArray: vi.fn(() => ({})),
    bindVertexArray: vi.fn(),
    deleteVertexArray: vi.fn(),
    createBuffer: vi.fn(() => ({})),
    bindBuffer: vi.fn(),
    bufferData: vi.fn(),
    deleteBuffer: vi.fn(),
    enableVertexAttribArray: vi.fn(),
    vertexAttribPointer: vi.fn(),
    viewport: vi.fn(),
    clearColor: vi.fn(),
    colorMask: vi.fn(),
    clear: vi.fn(),
    enable: vi.fn(),
    disable: vi.fn(),
    depthFunc: vi.fn(),
    depthMask: vi.fn(),
    blendFunc: vi.fn(),
    cullFace: vi.fn(),
    useProgram: vi.fn(),
    uniformMatrix4fv: vi.fn(),
    uniformMatrix3fv: vi.fn(),
    uniform3f: vi.fn(),
    uniform4f: vi.fn(),
    uniform2f: vi.fn(),
    uniform1f: vi.fn(),
    uniform1i: vi.fn(),
    activeTexture: vi.fn(),
    drawElements: vi.fn(),
  };
  return gl;
}

describe('ModelViewer', () => {
  let mockGl: ReturnType<typeof createMockGl> | null;
  let getContextSpy: ReturnType<typeof vi.spyOn>;

  beforeEach(() => {
    vi.clearAllMocks();
    useThemeStore.setState({ canvasBg: 'checker-dark', resolved: 'dark', themeRevision: 1 });
    mockGl = createMockGl();
    getContextSpy = vi
      .spyOn(HTMLCanvasElement.prototype, 'getContext')
      .mockImplementation((kind: string) => {
        if (kind === 'webgl2') return mockGl as unknown as WebGL2RenderingContext;
        return null;
      });
    vi.stubGlobal(
      'fetch',
      vi.fn(async () => new Response(makeKmshBuffer(), { status: 200 })),
    );
  });

  afterEach(() => {
    vi.useRealTimers();
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  });

  it('WebGL2 で premultipliedAlpha・36B COLOR_0・WebGLSampler・可変線色・破棄が正しく動く', async () => {
    const { container, unmount, rerender } = render(<ModelViewer hash={HASH} title="Cube" />);

    await waitFor(() => {
      expect(container.querySelector('[data-mode="webgl"]')).not.toBeNull();
    });

    expect(getContextSpy).toHaveBeenCalledWith(
      'webgl2',
      expect.objectContaining({ alpha: true, premultipliedAlpha: true }),
    );
    expect(mockGl!.texImage2D).toHaveBeenCalledTimes(1);
    const texArg = mockGl!.texImage2D.mock.calls[0]![8];
    expect(texArg).toBeInstanceOf(Uint8Array);
    expect(container.innerHTML).not.toMatch(/blob:|data:/);

    // 36 B ストライドの頂点カラー属性（location 3, UNSIGNED_BYTE normalized, offset 32）
    expect(mockGl!.vertexAttribPointer).toHaveBeenCalledWith(
      3,
      4,
      mockGl!.UNSIGNED_BYTE,
      true,
      36,
      32,
    );
    expect(mockGl!.createSampler).toHaveBeenCalledTimes(1);
    expect(mockGl!.bindSampler).toHaveBeenCalled();

    // clear 前に depthMask(true) と colorMask(true,true,true,true) が呼ばれる
    const clearOrder = mockGl!.clear.mock.invocationCallOrder[0]!;
    expect(mockGl!.depthMask.mock.invocationCallOrder[0]!).toBeLessThan(clearOrder);
    expect(mockGl!.colorMask).toHaveBeenCalledWith(true, true, true, true);
    expect(mockGl!.colorMask.mock.invocationCallOrder[0]!).toBeLessThan(clearOrder);

    // A11y: role="region"（ランドマーク）＋内側の操作面 role="application"（role="img" ではない）
    expect(
      screen.getByRole('region', { name: jaLibrary.asset.modelViewerLabel('Cube') }),
    ).toBeTruthy();
    const stage = screen.getByRole('application', {
      name: jaLibrary.asset.modelViewerLabel('Cube'),
    });
    expect(
      screen.queryByRole('img', { name: jaLibrary.asset.modelViewerLabel('Cube') }),
    ).toBeNull();

    // 背景切替でワイヤーフレーム色が明色→暗色へ追従
    const wireCalls = () =>
      mockGl!.uniform4f.mock.calls.filter(
        (c) => (c[0] as { name?: string })?.name === 'uWireColor',
      );
    const darkR = wireCalls().at(-1)![1];
    act(() => {
      useThemeStore.setState({ canvasBg: 'white', resolved: 'light', themeRevision: 2 });
    });
    await waitFor(() => {
      expect(wireCalls().at(-1)![1]).not.toBe(darkR);
    });
    expect(darkR).toBeGreaterThan(0.5);
    expect(wireCalls().at(-1)![1]).toBeLessThan(0.3);

    // ワイヤーフレーム・矢印キー・ドラッグ・リセット
    fireEvent.click(screen.getByRole('button', { name: jaLibrary.asset.modelPresetFront }));
    fireEvent.click(screen.getByRole('button', { name: jaLibrary.asset.modelWireframe }));
    expect(mockGl!.blendFunc).toHaveBeenCalledWith(mockGl!.ONE, mockGl!.ONE_MINUS_SRC_ALPHA);
    expect(mockGl!.drawElements).toHaveBeenCalledWith(mockGl!.LINES, 6, mockGl!.UNSIGNED_INT, 0);
    fireEvent.keyDown(stage, { key: 'ArrowLeft' });
    fireEvent.click(screen.getByRole('button', { name: jaLibrary.asset.modelReset }));

    // wheel deltaY === 0（横スクロール）は無視
    const wheelZero = new WheelEvent('wheel', { deltaY: 0, deltaX: 40, cancelable: true });
    stage.dispatchEvent(wheelZero);
    expect(wheelZero.defaultPrevented).toBe(false);

    // ハッシュ変更時に旧 GPU 資源（sampler 含む）を全破棄する
    rerender(<ModelViewer hash={HASH_B} title="Cube B" />);
    await waitFor(() => {
      expect(mockGl!.deleteProgram).toHaveBeenCalledTimes(1);
    });
    expect(mockGl!.deleteBuffer).toHaveBeenCalled();
    expect(mockGl!.deleteTexture).toHaveBeenCalled();
    expect(mockGl!.deleteSampler).toHaveBeenCalledTimes(1);
    expect(mockGl!.deleteVertexArray).toHaveBeenCalled();

    // onLibraryReset でも即座に全破棄する
    await waitFor(() => {
      expect(mockGl!.texImage2D).toHaveBeenCalledTimes(2);
    });
    act(() => notifyLibraryReset());
    expect(mockGl!.deleteProgram).toHaveBeenCalledTimes(2);
    expect(mockGl!.deleteSampler).toHaveBeenCalledTimes(2);

    unmount();
  });

  it('BLEND サブメッシュ描画時に premultiplied blendFunc と depthMask(true) 復元を行う', async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn(async () => new Response(makeKmshBuffer({ alphaMode: 2 }), { status: 200 })),
    );
    const { container } = render(<ModelViewer hash={HASH} title="Glass" />);
    await waitFor(() => {
      expect(container.querySelector('[data-mode="webgl"]')).not.toBeNull();
    });
    expect(mockGl!.blendFunc).toHaveBeenCalledWith(mockGl!.ONE, mockGl!.ONE_MINUS_SRC_ALPHA);
    expect(mockGl!.depthMask).toHaveBeenLastCalledWith(true);
  });

  it('HiDPI で 2048px を超える場合は均一倍率で縦横比を保持する', async () => {
    Object.defineProperty(window, 'devicePixelRatio', { value: 2, configurable: true });
    vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockReturnValue({
      width: 2400,
      height: 1200,
      top: 0,
      left: 0,
      bottom: 1200,
      right: 2400,
      x: 0,
      y: 0,
      toJSON: () => ({}),
    });
    const { container } = render(<ModelViewer hash={HASH} title="Wide" />);
    await waitFor(() => {
      expect(container.querySelector('[data-mode="webgl"]')).not.toBeNull();
    });
    const canvas = screen.getByTestId('model-webgl-canvas') as HTMLCanvasElement;
    expect(canvas.width).toBe(2048);
    expect(canvas.height).toBe(1024);
  });

  it('fetch 中に webglcontextlost が起きても webgl 状態へ戻らない', async () => {
    let resolveFetch!: (r: Response) => void;
    vi.stubGlobal(
      'fetch',
      vi.fn(
        () =>
          new Promise<Response>((r) => {
            resolveFetch = r;
          }),
      ),
    );
    const { container } = render(<ModelViewer hash={HASH} title="RaceLost" />);
    await waitFor(() => {
      expect(fetch).toHaveBeenCalledTimes(1);
    });
    const canvas = screen.getByTestId('model-webgl-canvas');
    act(() => {
      canvas.dispatchEvent(new Event('webglcontextlost', { cancelable: true }));
    });
    await waitFor(() => {
      expect(screen.getByTestId('model-software-badge')).toBeInTheDocument();
    });
    await act(async () => {
      resolveFetch(new Response(makeKmshBuffer(), { status: 200 }));
    });
    expect(container.querySelector('[data-mode="software"]')).not.toBeNull();
    expect(mockGl!.deleteProgram).toHaveBeenCalledTimes(1);
  });

  it('415 および unsupported prop では /orbit へ進まず終端の非対応状態を表示する', async () => {
    const { rerender } = render(
      <ModelViewer hash={HASH} title="Draco" unsupported={['KHR_draco_mesh_compression']} />,
    );
    expect(screen.getByTestId('model-unsupported-view')).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: jaLibrary.asset.modelPresetFront })).toBeNull();
    expect(fetch).not.toHaveBeenCalled();

    vi.stubGlobal(
      'fetch',
      vi.fn(async () => new Response(null, { status: 415 })),
    );
    rerender(<ModelViewer hash={HASH_B} title="Skinned" />);
    await waitFor(() => {
      expect(screen.getByTestId('model-unsupported-view')).toBeInTheDocument();
    });
    expect(screen.queryByTestId('model-orbit-image')).toBeNull();
    expect(screen.queryByRole('button', { name: jaLibrary.asset.modelReset })).toBeNull();
  });

  it('503 Busy は短い有界バックオフで最大 2 回再試行してからソフトウェア描画へ切り替える', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    vi.stubGlobal(
      'fetch',
      vi.fn(async () => new Response(null, { status: 503 })),
    );
    render(<ModelViewer hash={HASH} title="Busy" />);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1000);
    });
    await waitFor(() => {
      expect(screen.getByTestId('model-software-badge')).toBeInTheDocument();
    });
    expect(fetch).toHaveBeenCalledTimes(3);
    expect(screen.getByTestId('model-software-badge')).toHaveAttribute(
      'title',
      jaLibrary.asset.modelFallbackReasons.busy,
    );
  });

  it('WebGL2 が利用できない場合は自動でソフトウェア描画へ切り替わり、hash 切替で WebGL2 へ復帰できる', async () => {
    mockGl = null;
    const { container, rerender } = render(<ModelViewer hash={HASH} title="Fallback" />);
    await waitFor(() => {
      expect(screen.getByTestId('model-software-badge')).toBeInTheDocument();
    });
    expect(screen.getByTestId('model-software-badge')).toHaveAttribute(
      'title',
      jaLibrary.asset.modelFallbackReasons.webgl_unavailable,
    );
    expect(screen.getByTestId('model-orbit-image')).toHaveAttribute(
      'src',
      modelOrbitUrl(HASH, 30, 20, 384),
    );
    expect(fetch).not.toHaveBeenCalled();

    // canvas が常時マウントされているため hash 切替で webgl_unavailable に固着しない
    mockGl = createMockGl();
    rerender(<ModelViewer hash={HASH_B} title="Recovered" />);
    await waitFor(() => {
      expect(container.querySelector('[data-mode="webgl"]')).not.toBeNull();
    });
  });

  it('Option A で高速ドラッグ pointerUp の最終角度要求・遅延プリロード遮断・失敗時再試行が正しく動く', async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn(async () => new Response(null, { status: 413 })),
    );
    render(<ModelViewer hash={HASH} title="Huge" />);
    await waitFor(() => {
      expect(screen.getByTestId('model-software-badge')).toBeInTheDocument();
    });
    expect(screen.getByTestId('model-software-badge')).toHaveAttribute(
      'title',
      jaLibrary.asset.modelFallbackReasons.payload_too_large,
    );

    const stage = screen.getByRole('application', {
      name: jaLibrary.asset.modelViewerLabel('Huge'),
    });
    fireEvent.pointerDown(stage, { button: 0, pointerId: 1, clientX: 100, clientY: 100 });
    fireEvent.pointerMove(stage, { pointerId: 1, clientX: 200, clientY: 100 });
    fireEvent.pointerUp(stage, { pointerId: 1 });
    // dx=+100 → yaw = 30 - 45 = -15
    expect(screen.getByTestId('model-orbit-preload')).toHaveAttribute(
      'src',
      modelOrbitUrl(HASH, -15, 20, 384),
    );

    // 新しいプリセットへ切替 → 古い preload は破棄・置換され新 URL の onLoad のみ反映
    fireEvent.click(screen.getByRole('button', { name: jaLibrary.asset.modelPresetSide }));
    const sidePreload = screen.getByTestId('model-orbit-preload');
    expect(sidePreload).toHaveAttribute('src', modelOrbitUrl(HASH, 90, 0, 384));
    fireEvent.error(sidePreload);
    expect(screen.getByTestId('model-orbit-error')).toBeInTheDocument();

    // 再試行ボタンで再読込し、成功時にエラーが解除される
    fireEvent.click(screen.getByRole('button', { name: jaLibrary.asset.modelRetry }));
    const retryPreload = screen.getByTestId('model-orbit-preload');
    expect(retryPreload).toHaveAttribute('src', modelOrbitUrl(HASH, 90, 0, 384));
    fireEvent.load(retryPreload);
    expect(screen.queryByTestId('model-orbit-error')).toBeNull();
    expect(screen.getByTestId('model-orbit-image')).toHaveAttribute(
      'src',
      modelOrbitUrl(HASH, 90, 0, 384),
    );
  });

  it('修飾キー付き矢印ショートカットを奪わず、マウスドラッグでフォーカスを奪わない', async () => {
    const { container } = render(<ModelViewer hash={HASH} title="Keys" />);
    await waitFor(() => {
      expect(container.querySelector('[data-mode="webgl"]')).not.toBeNull();
    });
    const stage = screen.getByRole('application', {
      name: jaLibrary.asset.modelViewerLabel('Keys'),
    });

    for (const mod of [
      { metaKey: true },
      { ctrlKey: true },
      { altKey: true },
      { shiftKey: true },
    ]) {
      const ev = new KeyboardEvent('keydown', {
        key: 'ArrowLeft',
        bubbles: true,
        cancelable: true,
        ...mod,
      });
      stage.dispatchEvent(ev);
      expect(ev.defaultPrevented).toBe(false);
    }

    const md = new MouseEvent('mousedown', { button: 0, bubbles: true, cancelable: true });
    stage.dispatchEvent(md);
    expect(md.defaultPrevented).toBe(true);
  });

  it('FRAG_SOURCE の gl_FrontFacing 反転はフラット法線分岐に適用されない', () => {
    const elseStart = FRAG_SOURCE.indexOf('} else {');
    const flipIdx = FRAG_SOURCE.indexOf('if (!gl_FrontFacing)');
    const closeIdx = FRAG_SOURCE.indexOf('vec3 V = normalize');
    expect(elseStart).toBeGreaterThan(-1);
    expect(flipIdx).toBeGreaterThan(elseStart);
    expect(flipIdx).toBeLessThan(closeIdx);
  });
});
