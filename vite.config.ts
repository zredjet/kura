import react from '@vitejs/plugin-react';
import { configDefaults, defineConfig } from 'vitest/config';

const BASE_TEST_EXCLUDE = [...configDefaults.exclude, '.claude/**'];

// DOM・ブラウザ API（document / window / KeyboardEvent / requestAnimationFrame）に依存する `.test.ts`。
// `node` と `jsdom` の 2 プロジェクトで同一配列を exclude / include して重複・漏れゼロを保証する。
// 注意: `.test.ts` に `// @vitest-environment jsdom` を書かないこと（`node` 側の `setupFiles: []` が使われる）。
// DOM が要るテストは `JSDOM_TS_TESTS` へ追加するか `.test.tsx` にして `setupFiles` を読み込む。
const JSDOM_TS_TESTS = [
  'src/app/appMenu.test.ts',
  'src/app/appearance.test.ts',
  'src/dev/waveCheck.test.ts',
  'src/features/asset/useLoopRange.test.ts',
  'src/features/editor/audio/audioKeys.test.ts',
  'src/features/editor/audio/audioStore.test.ts',
  'src/features/editor/audio/audioTools.test.ts',
  'src/features/editor/audio/spectrogramController.test.ts',
  'src/features/editor/audio/spectrumController.test.ts',
  'src/features/editor/audio/waveController.test.ts',
  'src/features/editor/editorKeys.test.ts',
  'src/features/editor/editorStore.test.ts',
  'src/features/editor/image/canvasController.test.ts',
  'src/features/editor/image/drawScene.test.ts',
  'src/features/editor/image/stroke.test.ts',
  'src/features/editor/image/toolStore.test.ts',
  'src/features/library/EmptyView.test.ts',
  'src/features/library/dragOut.test.ts',
  'src/features/library/quickLookMedia.test.ts',
  'src/features/library/useLibraryKeys.test.ts',
  'src/features/library/useMediaElement.test.ts',
  'src/features/player/theaterChrome.test.ts',
  'src/features/player/usePlayerKeys.test.ts',
  'src/ipc/kinds.test.ts',
  'src/lib/frameProbe.test.ts',
  'src/lib/keys.test.ts',
  'src/lib/seekKeys.test.ts',
];

// Tauri 向けの設定（https://v2.tauri.app/start/frontend/vite/）
export default defineConfig({
  plugins: [react()],
  clearScreen: false,
  server: {
    // 1420（Tauri の既定）は他のプロジェクトとぶつかりやすいので変えている
    port: 1430,
    strictPort: true,
    watch: { ignored: ['**/src-tauri/**', '**/crates/**', '**/target/**', '**/.claude/**'] },
  },
  envPrefix: ['VITE_', 'TAURI_ENV_'],
  build: {
    // macOS 26 の WKWebView（Safari 26 相当）
    target: 'safari18',
  },
  test: {
    // CSS を実際に処理する（`?raw` 読込の styles.test.ts / ImageMlSubjectStage4.test.tsx や toHaveStyle のため）。
    // 両プロジェクトで css 設定をそろえ、Vitest 5 の sharedViteServer を有効に保つ。
    css: true,
    // 別の作業の worktree（.claude/worktrees）のテストは取得しない
    exclude: BASE_TEST_EXCLUDE,
    projects: [
      {
        extends: true,
        test: {
          name: 'node',
          environment: 'node',
          setupFiles: [],
          include: ['src/**/*.test.ts', 'scripts/**/*.test.mjs'],
          exclude: [...BASE_TEST_EXCLUDE, ...JSDOM_TS_TESTS],
        },
      },
      {
        extends: true,
        test: {
          name: 'jsdom',
          environment: 'jsdom',
          setupFiles: ['./src/test/setup.ts'],
          include: ['src/**/*.test.tsx', ...JSDOM_TS_TESTS],
          exclude: BASE_TEST_EXCLUDE,
        },
      },
    ],
  },
});
