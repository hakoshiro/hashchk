//! 一覧に書かれたパスの検査。文字列の段階で危険なものを拒否する。

use crate::{platform, FileError};
use std::borrow::Cow;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// 相対パスを検査し、基準フォルダにつなぐ。ファイルには触れない。
pub fn resolve(base: &Path, rel: &str) -> Result<PathBuf, FileError> {
    check_relative(rel, cfg!(windows)).map_err(FileError::Rejected)?;
    let mut out = base.to_path_buf();
    components(rel).for_each(|c| out.push(c));
    Ok(out)
}

fn components(rel: &str) -> impl Iterator<Item = &str> {
    rel.split('/').filter(|c| !c.is_empty() && *c != ".")
}

/// `windows` を引数にして、どの OS でもテストできるようにする。
pub fn check_relative(rel: &str, windows: bool) -> Result<(), &'static str> {
    if rel.contains('\0') {
        return Err("使用できない文字");
    }
    if rel.starts_with('/') || (windows && rel.starts_with('\\')) {
        return Err("絶対パス");
    }
    if components(rel).next().is_none() || rel.ends_with('/') {
        return Err("ファイル名がない");
    }
    for c in components(rel) {
        if c == ".." {
            return Err("親フォルダを指している");
        }
        if windows {
            // ドライブ名、代替データストリーム、共有フォルダ、ワイルドカードを防ぐ。
            if c.contains(|ch: char| ch < ' ' || "\\:<>\"|?*".contains(ch)) {
                return Err("Windowsで使用できない文字");
            }
            // 末尾の点と空白は Windows が無視するため、別のファイルを指してしまう。
            if c.ends_with(['.', ' ']) {
                return Err("末尾がピリオドか空白");
            }
            if is_device_name(c) {
                return Err("デバイス名");
            }
        }
    }
    Ok(())
}

fn is_device_name(component: &str) -> bool {
    let stem = component.split('.').next().unwrap_or("").trim_end();
    let upper = stem.to_ascii_uppercase();
    if ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].contains(&upper.as_str()) {
        return true;
    }
    let Some(port) = upper.strip_prefix("COM").or_else(|| upper.strip_prefix("LPT")) else {
        return false;
    };
    let mut chars = port.chars();
    matches!((chars.next(), chars.next()), (Some('0'..='9' | '¹' | '²' | '³'), None))
}

/// 同じファイルを指すかを比べるための形。Windows では大文字と小文字を区別しない。
pub fn key(rel: &str) -> Cow<'_, str> {
    let redundant = rel.split('/').any(|c| c.is_empty() || c == ".");
    let s: Cow<'_, str> = if redundant {
        components(rel).collect::<Vec<_>>().join("/").into()
    } else {
        rel.into()
    };
    if cfg!(windows) {
        s.to_lowercase().into()
    } else {
        s
    }
}

/// 一覧の行が指すファイルの状態を調べる。中身は読まない。
///
/// OS が「存在しない」と答えたときだけ `Missing` を返す。
pub fn probe(base: &Path, rel: &str) -> Result<PathBuf, FileError> {
    let full = resolve(base, rel)?;
    let mut cur = base.to_path_buf();
    let mut last = None;
    for c in components(rel) {
        if let Some(true) = last {
            // 途中がフォルダではなくなっている。
            return Err(FileError::NotRegular);
        }
        cur.push(c);
        let meta = fs::symlink_metadata(&cur).map_err(|e| match e.kind() {
            io::ErrorKind::NotFound => FileError::Missing,
            _ => FileError::Io(e),
        })?;
        if meta.is_symlink() {
            return Err(FileError::Link);
        }
        last = Some(!meta.is_dir());
        if meta.is_file() && platform::is_cloud_only(&meta) {
            return Err(FileError::CloudOnly);
        }
        if !meta.is_dir() && !meta.is_file() {
            return Err(FileError::NotRegular);
        }
    }
    match last {
        Some(true) => Ok(full),
        _ => Err(FileError::NotRegular),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dangerous_paths_are_rejected() {
        for p in ["/etc/passwd", "../a", "a/../../b", "a/..", "", "/", ".", "a/", "a\0b"] {
            assert!(check_relative(p, false).is_err(), "{p:?}");
            assert!(check_relative(p, true).is_err(), "{p:?}");
        }
        for p in [
            r"\\server\share\x", "//server/share/x", r"C:\x", "C:/x", "C:x", "a.txt:stream", "CON",
            "con.txt", "a/NUL", "nul .txt", "COM1", "lpt9.log", "COM¹", "CONIN$", "a.", "a ", "b/a. ",
            r"dir\file", r"..\x", "a?b", "a\u{1}b",
        ] {
            assert!(check_relative(p, true).is_err(), "{p:?}");
        }
    }

    #[test]
    fn ordinary_paths_are_accepted() {
        for p in ["a", "./a", "a/b/c.txt", "日本語/😀 .txt", "..a", "a..b", ".hidden", "a//b"] {
            assert!(check_relative(p, true).is_ok(), "{p:?}");
        }
        for p in ["CONSOLE", "COM10", "COM", "common.txt", "NULL"] {
            assert!(check_relative(p, true).is_ok(), "{p:?}");
        }
        // Linux では使える名前。
        for p in ["a:b", r"a\b", "CON", "a.", "a\nb"] {
            assert!(check_relative(p, false).is_ok(), "{p:?}");
        }
        for p in ["a/b", "./a//b", "a/./b", "a/b/.", "././a/b"] {
            assert_eq!(key(p), "a/b", "{p}");
        }
    }
}
