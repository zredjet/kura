import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';

import { jaLibrary } from '../../../i18n/ja/library';
import { getModelDetails, type ModelDetailsDto } from '../../../ipc/asset';
import { useLibraryStore } from '../../../stores/libraryStore';
import { ModelDetailsSection } from './ModelDetailsSection';

vi.mock('../../../ipc/asset', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../../ipc/asset')>()),
  getModelDetails: vi.fn(),
}));

function sampleDetails(overrides: Partial<ModelDetailsDto> = {}): ModelDetailsDto {
  return {
    vertices: 240,
    triangles: 120,
    meshes: 130,
    primitives: 4,
    materials: 2,
    textures: 1,
    images: 1,
    nodes: 3,
    animations: 1,
    skins: 0,
    boundsMin: [-1, 0, -0.5],
    boundsMax: [1, 2, 0.5],
    hasNormals: true,
    hasUvs: true,
    hasVertexColors: false,
    meshList: [{ name: 'Body', primitives: 2, vertices: 120, triangles: 60 }],
    meshesTruncated: true,
    materialList: [
      {
        name: 'Armor',
        baseColorFactor: [0.5, 0.2, 0.1, 1],
        metallicFactor: 0.8,
        roughnessFactor: 0.25,
        emissiveFactor: [0, 0, 0],
        alphaMode: 'MASK',
        doubleSided: true,
        hasBaseColorTexture: true,
        hasNormalTexture: true,
        hasMetallicRoughnessTexture: false,
      },
    ],
    materialsTruncated: false,
    animationList: [{ name: 'Walk', channels: 4, samplers: 2 }],
    animationsTruncated: false,
    extensionsUsed: ['KHR_materials_unlit'],
    extensionsRequired: [],
    unsupported: [],
    interactiveEligible: true,
    fallbackReason: null,
    ...overrides,
  };
}

describe('ModelDetailsSection', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    useLibraryStore.setState({
      sessionSeq: 1,
      info: { sessionId: 42 } as unknown as ReturnType<typeof useLibraryStore.getState>['info'],
    });
  });

  it('sessionId 付きでオンデマンド取得し、ジオメトリ・材質・メッシュ・アニメ・切り詰め注記を表示する', async () => {
    vi.mocked(getModelDetails).mockResolvedValueOnce(sampleDetails());
    render(<ModelDetailsSection itemId={10} />);

    expect(getModelDetails).toHaveBeenCalledWith(10, 42);
    await waitFor(() => {
      expect(screen.getByText('Body')).toBeInTheDocument();
    });
    expect(screen.getByText('Armor')).toBeInTheDocument();
    expect(screen.getByText('Walk')).toBeInTheDocument();
    expect(screen.getByText('KHR_materials_unlit')).toBeInTheDocument();
    expect(screen.getByText(jaLibrary.asset.modelDetailsTruncated('1', '130'))).toBeInTheDocument();
    expect(screen.getByText(jaLibrary.asset.modelDetailsInteractiveOk)).toBeInTheDocument();
    expect(screen.getByText(jaLibrary.asset.modelDetailsDoubleSided)).toBeInTheDocument();

    // 折りたたみトグル
    const toggle = screen.getByRole('button', { name: jaLibrary.asset.modelDetailsToggle });
    fireEvent.click(toggle);
    expect(toggle).toHaveAttribute('aria-expanded', 'false');
    expect(screen.queryByText('Body')).toBeNull();
  });

  it('アイテム切り替え時に古い要求の遅延応答を破棄する', async () => {
    let resolveFirst!: (d: ModelDetailsDto) => void;
    let resolveSecond!: (d: ModelDetailsDto) => void;
    vi.mocked(getModelDetails)
      .mockImplementationOnce(
        () =>
          new Promise((r) => {
            resolveFirst = r;
          }),
      )
      .mockImplementationOnce(
        () =>
          new Promise((r) => {
            resolveSecond = r;
          }),
      );

    const { rerender } = render(<ModelDetailsSection itemId={1} />);
    rerender(<ModelDetailsSection itemId={2} />);

    await act(async () => {
      resolveSecond(
        sampleDetails({
          meshList: [{ name: 'SecondMesh', primitives: 1, vertices: 3, triangles: 1 }],
          meshesTruncated: false,
        }),
      );
    });
    expect(screen.getByText('SecondMesh')).toBeInTheDocument();

    await act(async () => {
      resolveFirst(
        sampleDetails({
          meshList: [{ name: 'StaleMesh', primitives: 1, vertices: 3, triangles: 1 }],
          meshesTruncated: false,
        }),
      );
    });
    expect(screen.queryByText('StaleMesh')).toBeNull();
    expect(screen.getByText('SecondMesh')).toBeInTheDocument();
  });

  it('境界に null を含む場合は — を表示し、unsupported 時はソフトウェア描画と誤記しない', async () => {
    vi.mocked(getModelDetails).mockResolvedValueOnce(
      sampleDetails({
        boundsMin: [null, 0, 0],
        boundsMax: [1, 1, 1],
        interactiveEligible: false,
        fallbackReason: 'unsupported',
      }),
    );
    render(<ModelDetailsSection itemId={77} />);
    await waitFor(() => {
      expect(
        screen.getByText(
          jaLibrary.asset.modelDetailsInteractiveUnsupported(
            jaLibrary.asset.modelFallbackReasons.unsupported!,
          ),
        ),
      ).toBeInTheDocument();
    });
    expect(screen.getByText(jaLibrary.asset.none)).toBeInTheDocument();
    expect(screen.queryByText(/ソフトウェア描画/)).toBeNull();
  });

  it('no_geometry でもソフトウェア描画と誤記せず非対応表示する', async () => {
    vi.mocked(getModelDetails).mockResolvedValueOnce(
      sampleDetails({
        vertices: 0,
        triangles: 0,
        interactiveEligible: false,
        fallbackReason: 'no_geometry',
      }),
    );
    render(<ModelDetailsSection itemId={88} />);
    await waitFor(() => {
      expect(
        screen.getByText(
          jaLibrary.asset.modelDetailsInteractiveUnsupported(
            jaLibrary.asset.modelFallbackReasons.no_geometry!,
          ),
        ),
      ).toBeInTheDocument();
    });
    expect(screen.queryByText(/ソフトウェア描画/)).toBeNull();
  });
});
