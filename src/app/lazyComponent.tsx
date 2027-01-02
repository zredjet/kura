/**
 * 遅延ロード部品の同期キャッシュ・ErrorBoundary・モーダル読込中フォーカストラップ補助。
 *
 * - `createCachedLazy`: 先読み／解決済みモジュールを同期キャッシュし、初回表示時の `<Suspense>` 遅延を回避する。
 *   読み込み失敗時は `reset()` で再試行でき、`preload()` は未処理拒否を出さない。
 * - `LazyErrorBoundary`: チャンク読込失敗時に `<App />` 全体のアンマウントを防ぎ、再試行・閉じる操作を提供する。
 * - `LoadingModalFallback`: モーダル読込中にフォーカスを背後のライブラリ／フォルダから退避し、`Escape` で中断できる。
 */

import {
  Component,
  type ComponentType,
  type LazyExoticComponent,
  lazy,
  type ReactNode,
  Suspense,
  useEffect,
  useRef,
} from 'react';

import { Button } from '../components/Button/Button';
import { jaApp } from '../i18n/ja/app';
import styles from './lazyComponent.module.css';

export interface CachedLazy<P extends object> {
  /** 解決済みなら同期描画、未解決なら React.lazy で描画するラッパー部品。 */
  Component: ComponentType<P>;
  /** 事前の非同期先読み（エラーは飲み込み、未処理拒否を出さない）。 */
  preload: () => Promise<void>;
  /** 失敗キャッシュを破棄して次回マウント／再試行で再取得できるようにする。 */
  reset: () => void;
  /** 現在すでに解決済みか（テスト・デバッグ用）。 */
  isLoaded: () => boolean;
}

export function createCachedLazy<P extends object>(
  loader: () => Promise<ComponentType<P>>,
): CachedLazy<P> {
  let resolved: ComponentType<P> | null = null;
  let inflight: Promise<ComponentType<P>> | null = null;

  const load = (): Promise<{ default: ComponentType<P> }> => {
    if (resolved) return Promise.resolve({ default: resolved });
    if (!inflight) {
      inflight = loader().then(
        (Comp) => {
          resolved = Comp;
          inflight = null;
          return Comp;
        },
        (error: unknown) => {
          inflight = null;
          throw error;
        },
      );
    }
    return inflight.then((Comp) => ({ default: Comp }));
  };

  let LazyComp: LazyExoticComponent<ComponentType<P>> = lazy(load);

  const reset = () => {
    inflight = null;
    if (!resolved) {
      LazyComp = lazy(load);
    }
  };

  const CachedComponent = (props: P) => {
    if (resolved) {
      const Resolved = resolved;
      return <Resolved {...props} />;
    }
    const CurrentLazy = LazyComp;
    return <CurrentLazy {...props} />;
  };

  return {
    Component: CachedComponent,
    preload: () =>
      load().then(
        () => undefined,
        () => undefined,
      ),
    reset,
    isLoaded: () => resolved !== null,
  };
}

interface BoundaryProps {
  children: ReactNode;
  onReset?: () => void;
  onClose?: () => void;
  silent?: boolean;
  dataAttr?: Record<string, string | undefined>;
}

interface BoundaryState {
  error: unknown;
  attempt: number;
}

export class LazyErrorBoundary extends Component<BoundaryProps, BoundaryState> {
  state: BoundaryState = { error: null, attempt: 0 };

  static getDerivedStateFromError(error: unknown): Partial<BoundaryState> {
    return { error };
  }

  componentDidCatch(error: unknown): void {
    console.warn('遅延モジュールの読み込みに失敗しました', error);
    // 次回再試行／再オープン時に失敗した React.lazy を新しく作り直せるよう即座にリセットする
    this.props.onReset?.();
  }

  private readonly handleRetry = () => {
    this.props.onReset?.();
    this.setState((prev) => ({ error: null, attempt: prev.attempt + 1 }));
  };

  private readonly handleClose = () => {
    this.props.onReset?.();
    this.setState({ error: null });
    this.props.onClose?.();
  };

  render(): ReactNode {
    if (this.state.error === null) {
      return this.props.children;
    }
    if (this.props.silent) {
      return null;
    }
    const message =
      this.state.error instanceof Error ? this.state.error.message : String(this.state.error);
    return (
      <div
        className={styles.errorBackdrop}
        role="alertdialog"
        aria-modal="true"
        data-lazy-error=""
        {...this.props.dataAttr}
      >
        <div className={styles.errorCard}>
          <p className={styles.errorTitle}>{jaApp.common.openFailed}</p>
          <p className={styles.errorMessage}>{message}</p>
          <div className={styles.errorActions}>
            <Button variant="primary" onClick={this.handleRetry}>
              {jaApp.common.retry}
            </Button>
            {this.props.onClose && <Button onClick={this.handleClose}>{jaApp.common.close}</Button>}
          </div>
        </div>
      </div>
    );
  }
}

/**
 * モーダルシート／オーバーレイの `<Suspense>` 待機中フォールバック。
 * マウント直後にフォーカスを背後の要素（フォルダツリー等）から奪い、`Escape` で待機を中断できる。
 */
export function LoadingModalFallback({
  dataAttr,
  onCancel,
}: {
  dataAttr?: Record<string, string | undefined>;
  onCancel?: () => void;
}) {
  const ref = useRef<HTMLDivElement>(null);
  const openerRef = useRef<HTMLElement | null>(null);

  useEffect(() => {
    openerRef.current =
      document.activeElement instanceof HTMLElement ? document.activeElement : null;
    ref.current?.focus({ preventScroll: true });

    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape' && onCancel) {
        e.preventDefault();
        e.stopPropagation();
        const opener = openerRef.current;
        openerRef.current = null;
        onCancel();
        if (opener && opener.isConnected) opener.focus();
        return;
      }
      // 読み込み待機中に背後要素へキー（⌘⌫ 等）が到達するのをキャプチャ段階で遮断する
      if (ref.current && e.target instanceof Node && !ref.current.contains(e.target)) {
        e.preventDefault();
        e.stopPropagation();
      }
    };
    window.addEventListener('keydown', onKeyDown, true);
    return () => window.removeEventListener('keydown', onKeyDown, true);
  }, [onCancel]);

  return (
    <div
      ref={ref}
      className={styles.loadingBackdrop}
      role="dialog"
      aria-modal="true"
      aria-busy="true"
      tabIndex={-1}
      data-loading-modal=""
      {...dataAttr}
    />
  );
}

/** `LazyErrorBoundary`＋`Suspense` をまとめた遅延スロット。 */
export function LazySlot({
  children,
  fallback,
  onReset,
  onClose,
  silent,
  dataAttr,
}: {
  children: ReactNode;
  fallback: ReactNode;
  onReset?: () => void;
  onClose?: () => void;
  silent?: boolean;
  dataAttr?: Record<string, string | undefined>;
}) {
  return (
    <LazyErrorBoundary onReset={onReset} onClose={onClose} silent={silent} dataAttr={dataAttr}>
      <Suspense fallback={fallback}>{children}</Suspense>
    </LazyErrorBoundary>
  );
}
