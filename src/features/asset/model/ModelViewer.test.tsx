import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { ja } from '../../../i18n/ja';
import { modelOrbitUrl } from '../../../ipc/media';
import { notifyLibraryReset } from '../../../stores/libraryReset';
import {
  KMSH_HEADER_BYTES,
  KMSH_SUBMESH_BYTES,
  KMSH_TEXTURE_BYTES,
  KMSH_VERTEX_BYTES,
} from './meshParser';
import { ModelViewer } from './ModelViewer';

const HASH = '01'.repeat(32);
const HASH_B = '02'.repeat(32);

function makeKmshBuffer(): ArrayBuffer {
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
  dv.setUint32(sm + 44, 0, true);
  dv.setUint32(sm + 48, 0, true);
  dv.setInt32(sm + 52, 0, true);

  const tx = sm + KMSH_SUBMESH_BYTES;
  dv.setUint32(tx, 2, true);
  dv.setUint32(tx + 4, 2, true);
  dv.setUint32(tx + 8, tOffset, true);
  dv.setUint32(tx + 12, tBytes, true);

  new Float32Array(buf, vOffset, 24).set([
    0, 0, 0, 0, 0, 1, 0, 0, 1, 0, 0, 0, 0, 1, 1, 0, 0, 1, 0, 0, 0, 1, 0, 1,
  ]);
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
    getUniformLocation: vi.fn(() => ({})),
    createTexture: vi.fn(() => ({})),
    bindTexture: vi.fn(),
    pixelStorei: vi.fn(),
    texImage2D: vi.fn(),
    texParameteri: vi.fn(),
    generateMipmap: vi.fn(),
    deleteTexture: vi.fn(),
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

  beforeEach(() => {
    vi.clearAllMocks();
    mockGl = createMockGl();
    vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockImplementation((kind: string) => {
      if (kind === 'webgl2') return mockGl as unknown as WebGL2RenderingContext;
      return null;
    });
    vi.stubGlobal(
      'fetch',
      vi.fn(async () => new Response(makeKmshBuffer(), { status: 200 })),
    );
  });

  afterEach(() => {
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  });

  it('WebGL2 で生 Uint8Array を texImage2D へ転送し、blob:/data: URL を作らず、操作と破棄が正しく動く', async () => {
    const { container, unmount, rerender } = render(<ModelViewer hash={HASH} title="Cube" />);

    await waitFor(() => {
      expect(container.querySelector('[data-mode="webgl"]')).not.toBeNull();
    });

    // texImage2D に生 Uint8Array が渡されている
    expect(mockGl!.texImage2D).toHaveBeenCalledTimes(1);
    const texArg = mockGl!.texImage2D.mock.calls[0]![8];
    expect(texArg).toBeInstanceOf(Uint8Array);
    expect(container.innerHTML).not.toMatch(/blob:|data:/);

    // プリセット・ワイヤーフレーム・ドラッグ回転・リセット
    fireEvent.click(screen.getByRole('button', { name: ja.asset.modelPresetFront }));
    fireEvent.click(screen.getByRole('button', { name: ja.asset.modelWireframe }));
    expect(mockGl!.drawElements).toHaveBeenCalledWith(mockGl!.LINES, 6, mockGl!.UNSIGNED_INT, 0);
    fireEvent.click(screen.getByRole('button', { name: ja.asset.modelReset }));

    const stage = screen.getByRole('img', { name: ja.asset.modelViewerLabel('Cube') });
    fireEvent.pointerDown(stage, { button: 0, pointerId: 1, clientX: 100, clientY: 100 });
    fireEvent.pointerMove(stage, { pointerId: 1, clientX: 140, clientY: 80 });
    fireEvent.pointerUp(stage, { pointerId: 1 });

    // ハッシュ変更時に旧 GPU 資源を全破棄する
    rerender(<ModelViewer hash={HASH_B} title="Cube B" />);
    await waitFor(() => {
      expect(mockGl!.deleteProgram).toHaveBeenCalledTimes(1);
    });
    expect(mockGl!.deleteBuffer).toHaveBeenCalled();
    expect(mockGl!.deleteTexture).toHaveBeenCalled();
    expect(mockGl!.deleteVertexArray).toHaveBeenCalled();

    // onLibraryReset でも即座に GPU 資源を全破棄する
    await waitFor(() => {
      expect(mockGl!.texImage2D).toHaveBeenCalledTimes(2);
    });
    act(() => notifyLibraryReset());
    expect(mockGl!.deleteProgram).toHaveBeenCalledTimes(2);

    unmount();
  });

  it('WebGL2 が利用できない場合は自動で Option A ソフトウェア描画へ切り替わる', async () => {
    mockGl = null;
    render(<ModelViewer hash={HASH} title="Fallback" />);

    await waitFor(() => {
      expect(screen.getByTestId('model-software-badge')).toBeInTheDocument();
    });
    expect(screen.getByTestId('model-software-badge')).toHaveAttribute(
      'title',
      ja.asset.modelFallbackReasons.webgl_unavailable,
    );
    expect(screen.getByTestId('model-orbit-image')).toHaveAttribute(
      'src',
      modelOrbitUrl(HASH, 30, 20, 384),
    );
    expect(fetch).not.toHaveBeenCalled();
  });

  it('サーバーが 413 を返した場合は自動で Option A ソフトウェア描画へ切り替わり、先読みで角度変更する', async () => {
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
      ja.asset.modelFallbackReasons.payload_too_large,
    );

    fireEvent.click(screen.getByRole('button', { name: ja.asset.modelPresetSide }));
    const preload = screen.getByTestId('model-orbit-preload');
    expect(preload).toHaveAttribute('src', modelOrbitUrl(HASH, 90, 0, 384));
    // ロード完了前は前のフレームを表示したまま
    expect(screen.getByTestId('model-orbit-image')).toHaveAttribute(
      'src',
      modelOrbitUrl(HASH, 30, 20, 384),
    );
    fireEvent.load(preload);
    expect(screen.getByTestId('model-orbit-image')).toHaveAttribute(
      'src',
      modelOrbitUrl(HASH, 90, 0, 384),
    );
  });

  it('webglcontextlost 発生時に GPU 資源を破棄して Option A ソフトウェア描画へ切り替わる', async () => {
    const { container } = render(<ModelViewer hash={HASH} title="Lost" />);

    await waitFor(() => {
      expect(container.querySelector('[data-mode="webgl"]')).not.toBeNull();
    });
    const canvas = screen.getByTestId('model-webgl-canvas');
    const event = new Event('webglcontextlost', { cancelable: true });
    act(() => {
      canvas.dispatchEvent(event);
    });
    expect(event.defaultPrevented).toBe(true);
    await waitFor(() => {
      expect(screen.getByTestId('model-software-badge')).toBeInTheDocument();
    });
    expect(screen.getByTestId('model-software-badge')).toHaveAttribute(
      'title',
      ja.asset.modelFallbackReasons.context_lost,
    );
    expect(mockGl!.deleteProgram).toHaveBeenCalledTimes(1);
  });
});
