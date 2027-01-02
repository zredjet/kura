/** `<Theater />` の遅延ロード共有ハンドル（`App.tsx` と `playerActions.ts` の先読みキャッシュを共有）。 */

import { createCachedLazy } from '../../app/lazyComponent';

export const TheaterLazy = createCachedLazy(() => import('./Theater').then((m) => m.Theater));
