//! プロジェクトのフォルダを見る（M15 段 2。docs/data-model.md §4「プロジェクトと使った記録（M15）」、ADR-204）：エンジンの
//! 見分けと、照合するファイル（取り込める形式だけ。エンジンのキャッシュと隠しフォルダは見ない。シンボリックリンクはたどらない）。

use std::path::Path;
use std::time::UNIX_EPOCH;

use super::Engine;
use crate::import::{classify, is_package_name};

/// ルートの直下で見ないフォルダ（エンジンのキャッシュ・書き出し先。隠しフォルダ `.godot` などは別に見ない）。
pub fn excluded_at_root(engine: Engine) -> &'static [&'static str] {
    match engine {
        Engine::Unity => &[
            "Library",
            "Temp",
            "Logs",
            "obj",
            "Build",
            "Builds",
            "UserSettings",
            "MemoryCaptures",
        ],
        Engine::Godot | Engine::Folder => &[],
    }
}

/// フォルダの内容からエンジンを見分ける：`project.godot` があれば Godot、`ProjectSettings/ProjectVersion.txt` と `Assets/` が
/// あれば Unity、ほかはフォルダ。
pub fn detect(root: &Path) -> Engine {
    if root.join("project.godot").is_file() {
        Engine::Godot
    } else if root.join("ProjectSettings/ProjectVersion.txt").is_file()
        && root.join("Assets").is_dir()
    {
        Engine::Unity
    } else {
        Engine::Folder
    }
}

/// 見つけたファイル 1 つ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    /// ルートからの相対パス（`/` 区切り）。
    pub path: String,
    pub size: u64,
    /// 更新時刻（Unix ナノ秒。1970 年より前・読めなければ 0）。
    pub mtime_ns: i64,
}

/// 見た結果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Walked {
    /// 照合するファイル（パスの順）。
    pub files: Vec<Found>,
    /// 名前が UTF-8 でないもの・属性を読めなかったもの（スキップした数）。
    pub skipped: usize,
    /// 中を読み切れなかったフォルダ（ルートからの相対パス。ルートは空文字）。この下の前の行は、見えなくても消さない
    /// （外付けのボリュームが照合の途中で外れた・許されていないなど。使った記録を通知なしに落とさない）。
    pub unreadable: Vec<String>,
}

impl Walked {
    /// `path` が読み切れなかったフォルダの下か。
    pub fn under_unreadable(&self, path: &str) -> bool {
        self.unreadable.iter().any(|d| {
            d.is_empty()
                || path
                    .strip_prefix(d.as_str())
                    .is_some_and(|rest| rest.starts_with('/'))
        })
    }
}

fn mtime_ns(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| i64::try_from(d.as_nanos()).unwrap_or(i64::MAX))
}

/// `root` の中の照合するファイルを集める（パスの順）。`stop` が真を返したら途中でやめて None。ルートを読めなければエラー。
pub fn walk(
    root: &Path,
    engine: Engine,
    stop: &dyn Fn() -> bool,
) -> std::io::Result<Option<Walked>> {
    let mut out = Walked::default();
    // ルートは読めなければエラー（見つからない・許されていない）。中のフォルダはスキップして数える
    let first = std::fs::read_dir(root)?;
    let mut stack: Vec<(std::fs::ReadDir, String)> = vec![(first, String::new())];
    let mut visited = 0usize;
    while let Some((mut dir, prefix)) = stack.pop() {
        let Some(entry) = dir.next() else {
            continue;
        };
        stack.push((dir, prefix.clone()));
        visited += 1;
        if visited.is_multiple_of(256) && stop() {
            return Ok(None);
        }
        let Ok(entry) = entry else {
            // このフォルダの中を読み切れなかった
            out.unreadable.push(prefix.clone());
            continue;
        };
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            out.skipped += 1;
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        let Ok(kind) = entry.file_type() else {
            out.unreadable.push(prefix.clone());
            continue;
        };
        // シンボリックリンクはたどらない（プロジェクトの外・ループ）
        if kind.is_symlink() {
            continue;
        }
        let rel = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}/{name}")
        };
        if kind.is_dir() {
            // キャッシュはルートの直下だけを、大文字小文字を問わず外す（APFS は区別しないことが多く、Unity の .gitignore も
            // [Ll]ibrary の形）。パッケージ（.app・.kuralib など）には入らない
            if prefix.is_empty()
                && excluded_at_root(engine)
                    .iter()
                    .any(|x| x.eq_ignore_ascii_case(&name))
            {
                continue;
            }
            if is_package_name(&name) {
                continue;
            }
            match std::fs::read_dir(entry.path()) {
                Ok(sub) => stack.push((sub, rel)),
                Err(_) => out.unreadable.push(rel),
            }
            continue;
        }
        if !kind.is_file() {
            continue;
        }
        let Some((_, ext)) = name.rsplit_once('.') else {
            continue;
        };
        if classify(ext).is_none() {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            out.skipped += 1;
            continue;
        };
        out.files.push(Found {
            path: rel,
            size: meta.len(),
            mtime_ns: mtime_ns(&meta),
        });
    }
    out.files.sort_by(|a, b| a.path.cmp(&b.path));
    out.unreadable.sort();
    out.unreadable.dedup();
    Ok(Some(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, rel: &str, body: &[u8]) {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    }

    #[test]
    fn detects_godot_unity_and_folders() {
        let dir = tempfile::tempdir().unwrap();
        let g = dir.path().join("g");
        write(&g, "project.godot", b"");
        assert_eq!(detect(&g), Engine::Godot);
        let u = dir.path().join("u");
        write(
            &u,
            "ProjectSettings/ProjectVersion.txt",
            b"m_EditorVersion: 6000.0",
        );
        std::fs::create_dir_all(u.join("Assets")).unwrap();
        assert_eq!(detect(&u), Engine::Unity);
        // Assets がなければ Unity とみなさない
        let half = dir.path().join("half");
        write(&half, "ProjectSettings/ProjectVersion.txt", b"");
        assert_eq!(detect(&half), Engine::Folder);
        assert_eq!(detect(dir.path()), Engine::Folder);
    }

    #[test]
    fn walk_keeps_media_and_skips_caches_hidden_and_links() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("u");
        write(&root, "ProjectSettings/ProjectVersion.txt", b"");
        write(&root, "Assets/Sprites/hero.png", b"png");
        write(&root, "Assets/Sprites/hero.png.meta", b"meta");
        write(&root, "Assets/Audio/jump.OGG", b"ogg!");
        write(&root, "Assets/Library/kept.png", b"x");
        write(&root, "Assets/Scripts/Hero.cs", b"class");
        write(&root, "Library/cache.png", b"cache");
        write(&root, "library2/kept.png", b"k");
        write(&root, "LOGS/l.png", b"l");
        write(&root, "Assets/Tool.app/Contents/i.png", b"app");
        write(&root, "Temp/t.png", b"t");
        write(&root, ".git/objects/x.png", b"git");
        write(&root, "Assets/.hidden/h.png", b"h");
        write(&root, "Assets/.dot.png", b"d");
        std::os::unix::fs::symlink(root.join("Assets/Sprites"), root.join("Assets/Link")).unwrap();
        let walked = walk(&root, Engine::Unity, &|| false).unwrap().unwrap();
        let paths: Vec<(&str, u64)> = walked
            .files
            .iter()
            .map(|f| (f.path.as_str(), f.size))
            .collect();
        assert_eq!(
            paths,
            vec![
                ("Assets/Audio/jump.OGG", 4),
                ("Assets/Library/kept.png", 1),
                ("Assets/Sprites/hero.png", 3),
                ("library2/kept.png", 1),
            ]
        );
        assert!(walked.unreadable.is_empty());
        assert!(walked.files.iter().all(|f| f.mtime_ns > 0));
        // フォルダとして見れば Library も照合する
        let walked = walk(&root, Engine::Folder, &|| false).unwrap().unwrap();
        assert!(walked.files.iter().any(|f| f.path == "Library/cache.png"));
        // 止めれば None。ルートがなければエラー
        let many = dir.path().join("many");
        for k in 0..300 {
            write(&many, &format!("{k}.png"), b"p");
        }
        assert_eq!(walk(&many, Engine::Folder, &|| true).unwrap(), None);
        // 読めないフォルダは「読み切れなかった」に入り、その下のパスを見分けられる
        let locked = dir.path().join("locked");
        write(&locked, "open/a.png", b"a");
        write(&locked, "shut/b.png", b"b");
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(locked.join("shut"), std::fs::Permissions::from_mode(0o000))
            .unwrap();
        let walked = walk(&locked, Engine::Folder, &|| false).unwrap().unwrap();
        std::fs::set_permissions(locked.join("shut"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        assert_eq!(walked.unreadable, vec!["shut".to_string()]);
        assert!(walked.under_unreadable("shut/b.png"));
        assert!(!walked.under_unreadable("shutter/c.png"));
        assert!(!walked.under_unreadable("open/a.png"));
        let all = Walked {
            unreadable: vec![String::new()],
            ..Walked::default()
        };
        assert!(all.under_unreadable("x.png"));
        assert!(walk(&dir.path().join("none"), Engine::Folder, &|| false).is_err());
    }
}
