//! バックグラウンド処理の区切り（M13 段 7。docs/editing.md §12.12）：1 回の区切り（`WORK_SLICE`）の締め切りまでに流すチャンクの数を、
//! 1 チャンクを流すのにかかる時間の見積もり（[`Pace`]）から窓ごとに決める。
//!
//! - 窓（波形のレベルはストリームの窓 `STREAM_CHUNKS`、計測は `MEASURE_WINDOW_CHUNKS`）は小さくしない。締め切りまで十分なら窓を丸ごと、
//!   近づいたら窓の前から収まるチャンクの数だけをストリーミング、締め切りを過ぎたら止める。続き（窓の残り）は次の区切りで流す。
//!   流す量は窓を小さくするより保てる（窓ごとの見積もり・確保・プールに入る計算コストが増えない）。
//! - 見積もりは窓ごとのかかった時間 ÷ チャンクの数で、重くなったらすぐその値に、軽くなったら半分ずつ近づける（窓の前の確保と
//!   呼び出しの計算コストも含むので、チャンクの少ない窓ほど大きめに出て、締め切りの前では控えめになる。M18 段 6：信号の大きさで
//!   1 チャンクの重さが揺れるダイナミクスのストリーミング求解で、軽い箇所の見積もりのまま重い箇所を流して締め切りを越えないように）。
//!   見積もりがなければ 1 チャンクで測る。見積もりが合っていれば、区切りは締め切り ＋ 1 チャンクまでで終わる（[`Pace::fit`] の
//!   規約）。ストリーミング求解は残りの半分ずつ刻み、計測の開始は測ったチャンクの数の和の 2 倍まで（1・2・6・18…）に抑える
//!   （[`Limit::grant_halves`]・[`Pace::ramp`]。実際の重さが見積もりの 3 倍までなら、越える量は残りの半分まで）。
//!   結果（段・ラウドネス・状態の表）は切り方によらず同じ。
//! - 進まない区切り（[`WorkProgress`]）：エラー・予算の拒否のために 1 チャンクも進まなかったら、表示の情報の `work_stalled` で
//!   通知する（フロントは連鎖をやめて待つ。ソースが読めない間に、往復の速さで要求し続けないため）。中止・締め切りは含めない。

use std::time::{Duration, Instant};

/// 1 チャンクを流すのにかかる時間の見積もり（波形のレベルと計測で別に持つ。流す出力の重さが違う）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Pace {
    per_chunk: Option<Duration>,
    /// 測った（見積もりに足した）チャンクの数の和（[`Pace::ramp`]）。
    seen: u64,
}

impl Pace {
    /// 残り `left` で流すチャンクの数（`max` まで）。残りがない・`max` が 0 なら 0、見積もりがなければ 1（測る）、あれば
    /// ⌊`left` ÷ 1 チャンク⌋ を 1〜`max` に収めたもの。見積もりどおりなら、流し終わるのは締め切り ＋ 1 チャンクまで
    /// （(n − 1) × 1 チャンク ≤ `left`）。
    pub(crate) fn fit(&self, left: Duration, max: u64) -> u64 {
        if max == 0 || left.is_zero() {
            return 0;
        }
        let n = match self.per_chunk {
            None => 1,
            Some(p) if p.is_zero() => max,
            Some(p) => u64::try_from(left.as_nanos() / p.as_nanos()).unwrap_or(u64::MAX),
        };
        n.clamp(1, max)
    }

    /// `chunks` チャンクを `took` で流した（見積もりに足す）：重くなったらその値に、軽くなったら半分ずつ近づける。
    pub(crate) fn note(&mut self, chunks: u64, took: Duration) {
        let Ok(n) = u32::try_from(chunks) else {
            return;
        };
        if n == 0 {
            return;
        }
        let p = took / n;
        self.per_chunk = Some(match self.per_chunk {
            Some(old) if p < old => (old + p) / 2,
            _ => p,
        });
        self.seen = self.seen.saturating_add(chunks);
    }

    /// 次に流してよいチャンクの数の上限：測ったチャンクの数の和の 2 倍（測っていなければ 1）。計測の開始は 1・2・6・18… と
    /// 広げる（M18 段 6：処理の先頭の 1 チャンクが軽いと、見積もりが小さいまま窓を丸ごと流して締め切りを大きく越えるため）。
    pub(crate) fn ramp(&self) -> u64 {
        self.seen.saturating_mul(2).max(1)
    }

    /// 今の見積もり（1 チャンク）。
    pub(crate) fn per_chunk(&self) -> Option<Duration> {
        self.per_chunk
    }
}

/// バックグラウンド処理の 1 回の区切りの進み（波形のレベルと計測で足す）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct WorkProgress {
    /// 進めたチャンクの数（エラーで捨てた部分は入れない）。
    pub(crate) moved: u64,
    /// エラー・予算の拒否で止まった（中止・締め切りでは立てない）。
    pub(crate) blocked: bool,
}

impl WorkProgress {
    /// エラー・予算の拒否のために 1 チャンクも進まなかった。
    pub(crate) fn stalled(&self) -> bool {
        self.blocked && self.moved == 0
    }
}

/// 1 回の区切りの上限（波形のレベルと計測で 1 つを分け合う：波形のレベルが先に使い、残りで計測を進める。スペクトログラムは、波形の
/// 段・計測が残っていれば半分を切り出して使う）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Limit {
    /// 締め切り（`WORK_SLICE` の終わり）まで。流す数は見積もりで決める。
    Deadline(Instant),
    /// テスト：この区切りで流してよいチャンクの数（時間によらずに、窓の途中で止める・切り方によらず同じを確認する）。
    #[cfg(test)]
    Chunks(u64),
}

impl Limit {
    /// 次に流すチャンクの数（`max` まで。0 は止める）：締め切りなら残りの時間と `pace` の見積もりで、テストの数なら残りから
    /// 引く。
    pub(crate) fn grant(&mut self, pace: &Pace, max: u64) -> u64 {
        match self {
            Self::Deadline(deadline) => {
                pace.fit(deadline.saturating_duration_since(Instant::now()), max)
            }
            #[cfg(test)]
            Self::Chunks(left) => {
                let n = (*left).min(max);
                *left -= n;
                n
            }
        }
    }

    /// [`Limit::grant`] と同じだが、締め切りなら残りの時間の半分に収まる数（1 以上・[`Pace::ramp`] まで）を渡す（ストリーミング求解。
    /// M18 段 6：1 チャンクの重さが信号の大きさやチェーンの段で揺れるので、実際の重さが見積もりの 3 倍までなら、越える量を残りの
    /// 半分までにする。残りが減るにつれて小さく刻み、最後は 1 チャンクずつ）。`floor` なら締め切りを過ぎていても 1（区切りの
    /// 最初の 1 歩：ほかの処理が区切りを使い切っても、要求ごとに少なくとも 1 チャンク進める）。テストの数は [`Limit::grant`]
    /// と同じ（`floor` は見ない）。
    pub(crate) fn grant_halves(&mut self, pace: &Pace, max: u64, floor: bool) -> u64 {
        match self {
            Self::Deadline(deadline) => {
                let left = deadline.saturating_duration_since(Instant::now());
                if max == 0 {
                    return 0;
                }
                if left.is_zero() {
                    return u64::from(floor);
                }
                pace.fit(left / 2, max.min(pace.ramp())).max(1)
            }
            #[cfg(test)]
            Self::Chunks(_) => self.grant(pace, max),
        }
    }

    /// 区切りの残りの半分を切り出す（M17 段 8：スペクトログラムと波形のレベル・計測で分け合う）。締め切りなら今から残りの時間の
    /// 半分までの締め切り（自分の締め切りは変えない：切り出した部分を使い残せば、そのぶん後の処理が使える）、テストの数なら
    /// 残りの半分（切り上げ）を自分から引いて渡す。
    pub(crate) fn split(&mut self) -> Self {
        match self {
            Self::Deadline(deadline) => {
                let now = Instant::now();
                Self::Deadline(now + deadline.saturating_duration_since(now) / 2)
            }
            #[cfg(test)]
            Self::Chunks(left) => {
                let half = left.div_ceil(2);
                *left -= half;
                Self::Chunks(half)
            }
        }
    }

    /// 切り出した区切り `part` の使い残しを戻す（テストの数だけ。締め切りは自分の締め切りのままなので、使い残した時間は
    /// もう自分のもの）。
    pub(crate) fn give_back(&mut self, part: Self) {
        #[cfg(test)]
        if let (Self::Chunks(left), Self::Chunks(rest)) = (&mut *self, &part) {
            *left += *rest;
        }
        let _ = part;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(x: u64) -> Duration {
        Duration::from_millis(x)
    }

    /// 見積もりがなければ 1 チャンクで計測し、あれば残りに収まる数（1〜max）。残りがなければ 0。どの残り・見積もりでも、
    /// 見積もりどおりの終わりは締め切り ＋ 1 チャンクまで。
    #[test]
    fn fit_ends_within_one_chunk_after_the_deadline() {
        let none = Pace::default();
        assert_eq!(none.fit(ms(40), 16), 1);
        assert_eq!(none.fit(Duration::ZERO, 16), 0);
        assert_eq!(none.fit(ms(40), 0), 0);
        let mut p = Pace::default();
        p.note(4, ms(10));
        assert_eq!(p.per_chunk(), Some(Duration::from_micros(2_500)));
        assert_eq!(p.fit(ms(40), 16), 16);
        assert_eq!(p.fit(ms(10), 16), 4);
        assert_eq!(
            p.fit(Duration::from_micros(2_400), 16),
            1,
            "残りが 1 チャンクに満たなくても 1"
        );
        assert_eq!(p.fit(ms(40), 3), 3);
        let mut r = kura_engine::determinism::rng(17);
        use rand_chacha::rand_core::Rng;
        for _ in 0..2_000 {
            let mut p = Pace::default();
            p.note(
                1 + u64::from(r.next_u32() % 16),
                Duration::from_micros(1 + u64::from(r.next_u32() % 50_000)),
            );
            let left = Duration::from_micros(u64::from(r.next_u32() % 60_000));
            let max = u64::from(r.next_u32() % 20);
            let n = p.fit(left, max);
            let each = p.per_chunk().unwrap();
            assert!(n <= max);
            if left.is_zero() || max == 0 {
                assert_eq!(n, 0);
                continue;
            }
            assert!(n >= 1);
            assert!(
                each * (n as u32 - 1) <= left,
                "{n} × {each:?} は {left:?} ＋ 1 チャンクを超える"
            );
        }
    }

    /// 見積もりは、軽くなれば半分ずつの移動平均、重くなればすぐその値。0 チャンクは足さない。
    #[test]
    fn pace_rises_at_once_and_falls_by_halves() {
        let mut p = Pace::default();
        p.note(0, ms(5));
        assert_eq!(p.per_chunk(), None);
        p.note(2, ms(8));
        assert_eq!(p.per_chunk(), Some(ms(4)));
        p.note(1, ms(2));
        assert_eq!(p.per_chunk(), Some(ms(3)));
        p.note(2, ms(18));
        assert_eq!(p.per_chunk(), Some(ms(9)), "重くなったらすぐ");
        p.note(1, ms(9));
        assert_eq!(p.per_chunk(), Some(ms(9)));
        p.note(1, ms(1));
        assert_eq!(p.per_chunk(), Some(ms(5)), "軽くなったら半分ずつ");
        let mut zero = Pace::default();
        zero.note(4, Duration::ZERO);
        assert_eq!(zero.fit(ms(1), 16), 16);
    }

    /// 進まなかったのは、止まって（エラー・予算の拒否）1 チャンクも進まなかったときだけ。
    #[test]
    fn stalled_means_blocked_without_moving() {
        let stalled = |moved, blocked| WorkProgress { moved, blocked }.stalled();
        assert!(stalled(0, true));
        assert!(!stalled(1, true), "進んでから止まった");
        assert!(!stalled(0, false), "中止・締め切り");
        assert!(!stalled(1, false));
    }

    /// 締め切りを過ぎたら 0。テストの数は区切りの中で分け合う（尽きたら 0）。
    #[test]
    fn limits_stop_at_the_deadline_or_the_count() {
        let mut p = Pace::default();
        p.note(1, ms(1));
        assert_eq!(Limit::Deadline(Instant::now()).grant(&p, 16), 0);
        assert_eq!(
            Limit::Deadline(Instant::now() + ms(60_000)).grant(&p, 16),
            16
        );
        let mut l = Limit::Chunks(5);
        assert_eq!(l.grant(&p, 4), 4);
        assert_eq!(l.grant(&p, 4), 1);
        assert_eq!(l.grant(&p, 4), 0);
    }

    /// ストリーミング求解の刻み：残りの半分に収まる数（1 以上・max まで）。過ぎていれば 0。テストの数は grant と同じ。
    #[test]
    fn halves_grant_what_fits_in_half_of_what_is_left() {
        // 1 チャンク 2 秒の見積もり（時計の揺れで数が変わらないように、締め切りを秒の単位で遠くに置く）
        let mut p = Pace::default();
        p.note(8, ms(16_000));
        assert_eq!(
            Limit::Deadline(Instant::now()).grant_halves(&p, 16, false),
            0
        );
        assert_eq!(
            Limit::Deadline(Instant::now()).grant_halves(&p, 16, true),
            1,
            "締め切りを過ぎていても、区切りの最初の 1 歩は 1"
        );
        assert_eq!(Limit::Deadline(Instant::now()).grant_halves(&p, 0, true), 0);
        let mut far = Limit::Deadline(Instant::now() + ms(600_000));
        assert_eq!(far.grant_halves(&p, 16, false), 16);
        let mut near = Limit::Deadline(Instant::now() + ms(40_000));
        let n = near.grant_halves(&p, 16, false);
        assert!(
            (9..=10).contains(&n),
            "残り 40 秒の半分に 2 秒のチャンクは 10 まで：{n}"
        );
        let mut tight = Limit::Deadline(Instant::now() + ms(1_000));
        assert_eq!(tight.grant_halves(&p, 16, false), 1, "半分に満たなくても 1");
        assert_eq!(far.grant_halves(&p, 0, false), 0);
        let mut c = Limit::Chunks(3);
        assert_eq!(c.grant_halves(&p, 2, true), 2);
        assert_eq!(c.grant_halves(&p, 2, true), 1);
        assert_eq!(
            c.grant_halves(&p, 2, true),
            0,
            "テストの数は floor を見ない"
        );
    }

    /// 計測の開始は、測ったチャンクの数の和の 2 倍までしか渡さない（先頭の 1 チャンクが軽くても、窓を丸ごと流さない）。
    #[test]
    fn halves_ramp_up_from_the_first_measure() {
        let mut far = Limit::Deadline(Instant::now() + ms(60_000));
        let mut p = Pace::default();
        assert_eq!(p.ramp(), 1);
        assert_eq!(
            far.grant_halves(&p, 16, false),
            1,
            "見積もりがなければ 1 で測る"
        );
        p.note(1, Duration::from_micros(100));
        assert_eq!(
            far.grant_halves(&p, 16, false),
            2,
            "軽い 1 チャンクのあとも 2 まで"
        );
        p.note(2, ms(8));
        assert_eq!(far.grant_halves(&p, 16, false), 6);
        p.note(6, ms(24));
        assert_eq!(p.ramp(), 18);
        assert_eq!(
            far.grant_halves(&p, 16, false),
            16,
            "計測終えれば窓の上限まで"
        );
        assert_eq!(far.grant_halves(&p, 0, false), 0);
    }

    /// 切り出すのは残りの半分：締め切りは今から残りの半分まで（元の締め切りは変えない）、テストの数は半分（切り上げ）を引く。
    #[test]
    fn split_hands_out_half_of_what_is_left() {
        let mut l = Limit::Chunks(7);
        let mut part = l.split();
        assert_eq!(part, Limit::Chunks(4));
        assert_eq!(l, Limit::Chunks(3));
        let p = Pace::default();
        assert_eq!(part.grant(&p, 1), 1);
        l.give_back(part);
        assert_eq!(l, Limit::Chunks(6), "使い残しを戻す");
        let mut none = Limit::Chunks(0);
        assert_eq!(none.split(), Limit::Chunks(0));
        let end = Instant::now() + ms(60_000);
        let mut d = Limit::Deadline(end);
        let Limit::Deadline(half) = d.split() else {
            panic!("締め切り");
        };
        assert!(half <= end - ms(29_000), "{half:?} は残りの半分まで");
        assert!(half >= end - ms(30_000));
        assert_eq!(d, Limit::Deadline(end));
        let mut past = Limit::Deadline(Instant::now() - ms(1));
        let mut p = p;
        p.note(1, ms(1));
        assert_eq!(past.split().grant(&p, 16), 0, "過ぎていれば 0");
    }
}
