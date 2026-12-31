//! 描画の動作の列（段 10。`paint.actions` の型付きの引数 `PaintParams::actions`）。追記だけで増える。
//!
//! - 動作は 1 つずつ `Arc` で持ち、64 個ずつの切れ目を `Arc` で持つ。追記したバージョンは前のバージョンの切れ目を共有するので、追記は
//!   O(追加分 ＋ 切れ目の数) で済み、前の動作（点の列）をコピーしない（docs/editing.md §15「点の多いペン」）。
//! - 前のバージョンへの追記かどうか（`appended_since`）は、共有している切れ目・動作を `Arc` の同一性でスキップし、共有していない
//!   ところだけ内容を比べる。追記で作ったバージョンどうしなら O(切れ目の数 ＋ 64)。別々に作った列は全部を比べる（値は同じ）。
//! - JSON では動作の配列（`Vec<PaintAction>` と同じ書き方・読み方・エラーの文言）。

use std::fmt;
use std::marker::PhantomData;
use std::sync::Arc;

use serde::de::{DeserializeOwned, SeqAccess, Visitor};
use serde::ser::SerializeSeq;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::PaintAction;

/// 切れ目 1 つの動作の数。
pub const CHUNK: usize = 64;

/// 追記だけで増える 64 要素チャンク共有列。コピーするのは軽い（切れ目の `Arc` をコピーするだけ）。
/// 最後の切れ目のほかは、どれも `CHUNK` 個ちょうど。
pub struct ChunkedList<T> {
    chunks: Vec<Arc<Vec<Arc<T>>>>,
    len: usize,
}

impl<T> Clone for ChunkedList<T> {
    fn clone(&self) -> Self {
        Self {
            chunks: self.chunks.clone(),
            len: self.len,
        }
    }
}

impl<T> Default for ChunkedList<T> {
    fn default() -> Self {
        Self {
            chunks: Vec::new(),
            len: 0,
        }
    }
}

/// `paint.actions` の動作の列。
pub type ActionList = ChunkedList<PaintAction>;

impl<T> ChunkedList<T> {
    /// 空の列。
    pub fn new() -> Self {
        Self::default()
    }

    /// 動作の数。
    pub fn len(&self) -> usize {
        self.len
    }

    /// 動作がなければ true。
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// `i` 番目の動作。
    pub fn get(&self, i: usize) -> Option<&T> {
        self.chunks
            .get(i / CHUNK)
            .and_then(|c| c.get(i % CHUNK))
            .map(Arc::as_ref)
    }

    /// 先頭から順に動作を返す。
    pub fn iter(&self) -> impl Iterator<Item = &T> + '_ {
        self.iter_from(0)
    }

    /// `from` 番目から後ろの動作を返す（追記分だけを読むとき）。
    pub fn iter_from(&self, from: usize) -> impl Iterator<Item = &T> + '_ {
        self.chunks
            .iter()
            .skip(from / CHUNK)
            .flat_map(|c| c.iter().map(Arc::as_ref))
            .skip(from % CHUNK)
    }

    /// 動作をコピーした `Vec`。
    pub fn to_vec(&self) -> Vec<T>
    where
        T: Clone,
    {
        self.iter().cloned().collect()
    }

    /// 末尾に動作を足す（最後の切れ目を共有していれば、その切れ目だけをコピーする）。
    pub fn push(&mut self, action: T) {
        let item = Arc::new(action);
        match self.chunks.last_mut() {
            Some(last) if last.len() < CHUNK => Arc::make_mut(last).push(item),
            _ => {
                let mut chunk = Vec::with_capacity(CHUNK);
                chunk.push(item);
                self.chunks.push(Arc::new(chunk));
            }
        }
        self.len += 1;
    }

    /// `self` が `prev` の後ろに動作を足したもの（`prev` と同じものを含む）なら、追加分の始まり（`prev.len()`）。
    /// 共有している切れ目・動作は内容を比べない。
    pub fn appended_since(&self, prev: &Self) -> Option<usize>
    where
        T: PartialEq,
    {
        if self.len < prev.len {
            return None;
        }
        // 切れ目の境はどちらも 0 から CHUNK ごとなので、同じ番号の切れ目は同じ範囲の動作を持つ
        for (a, b) in self.chunks.iter().zip(&prev.chunks) {
            if Arc::ptr_eq(a, b) {
                continue;
            }
            if a.len() < b.len() {
                return None;
            }
            let same = a
                .iter()
                .zip(b.iter())
                .all(|(x, y)| Arc::ptr_eq(x, y) || x == y);
            if !same {
                return None;
            }
        }
        Some(prev.len)
    }
}

impl<T> From<Vec<T>> for ChunkedList<T> {
    fn from(actions: Vec<T>) -> Self {
        actions.into_iter().collect()
    }
}

impl<T> FromIterator<T> for ChunkedList<T> {
    fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Self {
        let mut out = Self::new();
        for a in iter {
            out.push(a);
        }
        out
    }
}

impl<T: PartialEq> PartialEq for ChunkedList<T> {
    fn eq(&self, other: &Self) -> bool {
        self.len == other.len && self.appended_since(other).is_some()
    }
}

impl<T: fmt::Debug> fmt::Debug for ChunkedList<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

impl<T: Serialize> Serialize for ChunkedList<T> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut seq = s.serialize_seq(Some(self.len))?;
        for a in self.iter() {
            seq.serialize_element(a)?;
        }
        seq.end()
    }
}

impl<'de, T: DeserializeOwned> Deserialize<'de> for ChunkedList<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct ListVisitor<T>(PhantomData<T>);

        impl<'de, T: DeserializeOwned> Visitor<'de> for ListVisitor<T> {
            type Value = ChunkedList<T>;

            // `Vec` の読み方と同じ文言（エラーの指摘を変えない）
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a sequence")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<ChunkedList<T>, A::Error> {
                let mut out = ChunkedList::new();
                while let Some(a) = seq.next_element::<T>()? {
                    out.push(a);
                }
                Ok(out)
            }
        }

        d.deserialize_seq(ListVisitor(PhantomData))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::IPoint;
    use crate::paint::{Connectivity, PaintColor};
    use serde_json::json;

    fn fill(i: i64) -> PaintAction {
        PaintAction::Fill {
            at: IPoint { x: i, y: 0 },
            color: PaintColor::Index(1),
            tolerance: 0,
            connectivity: Connectivity::Four,
            contiguous: true,
            frame: 0,
        }
    }

    /// JSON の書き方・読み方は `Vec<PaintAction>` と同じ（読めないときの文言も）。切れ目は 64 個ずつ。
    #[test]
    fn serde_matches_a_vec() {
        for n in [0usize, 1, 63, 64, 65, 200] {
            let v: Vec<PaintAction> = (0..n as i64).map(fill).collect();
            let list = ActionList::from(v.clone());
            assert_eq!(list.len(), n);
            assert_eq!(list.chunks.len(), n.div_ceil(CHUNK));
            assert_eq!(
                serde_json::to_value(&list).unwrap(),
                serde_json::to_value(&v).unwrap()
            );
            let back: ActionList =
                serde_json::from_value(serde_json::to_value(&v).unwrap()).unwrap();
            assert_eq!(back, list);
            assert_eq!(back.to_vec(), v);
            assert_eq!(list.iter_from(n.min(70)).count(), n - n.min(70));
            assert_eq!(list.get(n.saturating_sub(1)), v.last());
        }
        for bad in [
            json!(5),
            json!("x"),
            json!([{ "type": "smudge" }]),
            json!([json!({ "type": "fill" })]),
        ] {
            let a = serde_json::from_value::<ActionList>(bad.clone()).unwrap_err();
            let b = serde_json::from_value::<Vec<PaintAction>>(bad.clone()).unwrap_err();
            assert_eq!(a.to_string(), b.to_string(), "{bad}");
        }
    }

    /// 追記したバージョンは前のバージョンの満ちた切れ目を共有し、前のバージョンは変わらない。追記かどうかは共有していれば内容を比べずに分かり、
    /// 別々に作った同じ内容の列でも同じ結果になる。
    #[test]
    fn appending_shares_chunks_and_detects_prefixes() {
        let base = ActionList::from((0..130).map(fill).collect::<Vec<_>>());
        let mut more = base.clone();
        more.push(fill(500));
        more.push(fill(501));
        assert_eq!(base.len(), 130);
        assert!(Arc::ptr_eq(&base.chunks[0], &more.chunks[0]));
        assert!(Arc::ptr_eq(&base.chunks[1], &more.chunks[1]));
        assert!(!Arc::ptr_eq(&base.chunks[2], &more.chunks[2]));
        assert!(Arc::ptr_eq(&base.chunks[2][1], &more.chunks[2][1]));
        assert_eq!(more.appended_since(&base), Some(130));
        assert_eq!(base.appended_since(&more), None);
        assert_eq!(more.appended_since(&more), Some(132));
        assert_eq!(more.appended_since(&ActionList::new()), Some(0));
        // 別々に作った列（内容で比べる）
        let fresh = ActionList::from((0..130).map(fill).collect::<Vec<_>>());
        assert_eq!(more.appended_since(&fresh), Some(130));
        let mut other: Vec<PaintAction> = (0..130).map(fill).collect();
        other[70] = fill(-1);
        assert_eq!(more.appended_since(&ActionList::from(other)), None);
        assert_ne!(more, base);
        assert_eq!(more.clone(), more);
    }
}
