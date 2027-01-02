//! OS 別パス別名正規化（macOS `/var`↔`/private/var`・ボリューム大小文字方針等）の純インメモリ実装。
//!
//! 構築・照合ともに FS syscall および DB に一切依存しない（`std` のみ・`unsafe` なし）。

use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};

/// 既定の大小文字非区別方針（macOS/iOS は `true`、その他は `false`）。
/// 実ボリュームの大小文字区別が判明している呼び出し側は `*_with_case` API に明示方針を渡すこと。
pub const DEFAULT_CASE_INSENSITIVE: bool = cfg!(any(target_os = "macos", target_os = "ios"));

/// FS syscall を呼ばずにパス文字列の `.` / `..` を語彙正規化する。
pub fn clean_abs_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(seg) => out.push(seg),
        }
    }
    out
}

/// FS syscall を一切呼ばずに正規化パスおよび macOS 既知シンボリックリンク接頭辞
/// （`/var`↔`/private/var`、`/tmp`↔`/private/tmp`、`/etc`↔`/private/etc`）の文字列バリアントを生成する。
pub fn pure_string_path_variants(path: &Path) -> Vec<PathBuf> {
    let cleaned = clean_abs_path(path);
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    {
        let mut variants = vec![cleaned.clone()];
        if let Some(s) = cleaned.to_str() {
            const PAIRS: [(&str, &str); 3] = [
                ("/private/var", "/var"),
                ("/private/tmp", "/tmp"),
                ("/private/etc", "/etc"),
            ];
            for (priv_prefix, short_prefix) in PAIRS {
                if s == priv_prefix {
                    variants.push(PathBuf::from(short_prefix));
                } else if let Some(rest) = s.strip_prefix(&format!("{priv_prefix}/")) {
                    variants.push(PathBuf::from(format!("{short_prefix}/{rest}")));
                } else if s == short_prefix {
                    variants.push(PathBuf::from(priv_prefix));
                } else if let Some(rest) = s.strip_prefix(&format!("{short_prefix}/")) {
                    variants.push(PathBuf::from(format!("{priv_prefix}/{rest}")));
                }
            }
        }
        variants
    }
    #[cfg(not(any(target_os = "macos", target_os = "ios")))]
    {
        vec![cleaned]
    }
}

/// プラットフォーム既定規則で 2 パスの等価性を判定する。
pub fn paths_equal_platform(a: &Path, b: &Path) -> bool {
    paths_equal_with_case(a, b, DEFAULT_CASE_INSENSITIVE)
}

/// 明示的な大小文字非区別方針（`case_insensitive`）＋プラットフォーム接頭辞別名で 2 パスの等価性を判定する。
pub fn paths_equal_with_case(a: &Path, b: &Path, case_insensitive: bool) -> bool {
    let va = pure_string_path_variants(a);
    let vb = pure_string_path_variants(b);
    for pa in &va {
        for pb in &vb {
            if pa == pb {
                return true;
            }
            if case_insensitive
                && let (Some(sa), Some(sb)) = (pa.to_str(), pb.to_str())
                && sa.to_lowercase() == sb.to_lowercase()
            {
                return true;
            }
        }
    }
    false
}

/// 特定ルート配下の候補パス集合を O(1) で純文字列照合するインメモリインデックス（FS syscall ゼロ）。
pub struct PathAliasIndex {
    root: PathBuf,
    case_insensitive: bool,
    root_aliases: Vec<PathBuf>,
    root_lower_aliases: Vec<String>,
    exact_paths: HashSet<PathBuf>,
    lower_paths: HashSet<String>,
}

impl PathAliasIndex {
    pub fn new(root: &Path) -> Self {
        Self::new_with_case(root, DEFAULT_CASE_INSENSITIVE)
    }

    pub fn new_with_case(root: &Path, case_insensitive: bool) -> Self {
        let cleaned_root = clean_abs_path(root);
        let root_aliases = pure_string_path_variants(&cleaned_root);
        let root_lower_aliases = if case_insensitive {
            root_aliases
                .iter()
                .filter_map(|p| p.to_str().map(str::to_lowercase))
                .collect()
        } else {
            Vec::new()
        };
        Self {
            root: cleaned_root,
            case_insensitive,
            root_aliases,
            root_lower_aliases,
            exact_paths: HashSet::new(),
            lower_paths: HashSet::new(),
        }
    }

    fn is_under_root(&self, variant: &Path) -> bool {
        if self.root_aliases.iter().any(|r| variant.starts_with(r)) {
            return true;
        }
        if self.case_insensitive
            && let Some(s) = variant.to_str()
        {
            let lower = s.to_lowercase();
            for alias in &self.root_lower_aliases {
                if lower == *alias
                    || (lower.len() > alias.len()
                        && lower.starts_with(alias.as_str())
                        && lower.as_bytes()[alias.len()] == b'/')
                {
                    return true;
                }
            }
        }
        false
    }

    /// `raw` が `root` 配下に該当する場合のみインデックスへ登録する。
    pub fn insert_if_relevant(&mut self, raw: &str) {
        if raw.is_empty() {
            return;
        }
        let variants = pure_string_path_variants(Path::new(raw));
        if !variants.iter().any(|v| self.is_under_root(v)) {
            return;
        }
        for v in variants {
            if self.case_insensitive
                && let Some(s) = v.to_str()
            {
                self.lower_paths.insert(s.to_lowercase());
            }
            self.exact_paths.insert(v);
        }
    }

    /// ルート相対パス `rel_path`（`/` 区切り）が一致するか O(1) で判定する。
    pub fn matches_rel(&self, rel_path: &str) -> bool {
        let abs = rel_path
            .split('/')
            .fold(self.root.clone(), |p, seg| p.join(seg));
        self.matches_abs(&abs)
    }

    /// 絶対パス `abs` が一致するか O(1) で判定する。
    pub fn matches_abs(&self, abs: &Path) -> bool {
        for v in pure_string_path_variants(abs) {
            if self.exact_paths.contains(&v) {
                return true;
            }
            if self.case_insensitive
                && let Some(s) = v.to_str()
                && self.lower_paths.contains(&s.to_lowercase())
            {
                return true;
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_abs_path_resolves_dot_segments() {
        assert_eq!(
            clean_abs_path(Path::new("/a/./b/../c/file.png")),
            PathBuf::from("/a/c/file.png")
        );
    }

    #[test]
    fn path_alias_index_respects_explicit_case_sensitivity_policy() {
        // 1. case-sensitive 方針では macOS 上でも Foo.png と foo.png を別ファイルとして扱う
        let mut cs_idx = PathAliasIndex::new_with_case(Path::new("/tmp/kura-proj"), false);
        cs_idx.insert_if_relevant("/tmp/kura-proj/sub/Foo.png");
        assert!(cs_idx.matches_rel("sub/Foo.png"));
        assert!(!cs_idx.matches_rel("sub/foo.png"));
        assert!(!paths_equal_with_case(
            Path::new("/var/folders/Foo.png"),
            Path::new("/var/folders/foo.png"),
            false
        ));

        // 2. case-insensitive 方針では大小文字違いを同一として扱う
        let mut ci_idx = PathAliasIndex::new_with_case(Path::new("/tmp/kura-proj"), true);
        ci_idx.insert_if_relevant("/tmp/kura-proj/sub/Foo.png");
        assert!(ci_idx.matches_rel("sub/foo.png"));
        assert!(paths_equal_with_case(
            Path::new("/var/folders/Foo.png"),
            Path::new("/var/folders/foo.png"),
            true
        ));

        #[cfg(any(target_os = "macos", target_os = "ios"))]
        {
            assert!(cs_idx.matches_abs(Path::new("/private/tmp/kura-proj/sub/Foo.png")));
            assert!(!cs_idx.matches_abs(Path::new("/private/tmp/kura-proj/sub/foo.png")));
            assert!(ci_idx.matches_abs(Path::new("/private/tmp/kura-proj/sub/FOO.PNG")));
        }
    }
}
