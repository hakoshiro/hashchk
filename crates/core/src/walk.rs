//! フォルダを名前順にたどる。

use crate::{path, FileError};
use std::fs;
use std::path::{Path, PathBuf};

pub enum Item {
    /// 通常のファイル。`rel` は基準フォルダからの相対パス。
    File { rel: String, full: PathBuf },
    /// たどれないフォルダや、名前を表せないファイル。`name` は表示用。
    Problem { name: String, error: FileError },
}

struct Entry {
    name: String,
    is_dir: bool,
}

struct Level {
    rel: String,
    full: PathBuf,
    entries: std::vec::IntoIter<Entry>,
}

/// フォルダごとに名前の UTF-8 のバイト順で返す。
/// 覚えておくのは、今いる場所までの各フォルダの名前だけ。
pub struct Walk {
    stack: Vec<Level>,
    pending: Vec<Item>,
    recurse: bool,
    exclude: Vec<String>,
    /// 飛ばしたリンクの数。
    pub links: u64,
    /// 飛ばした、パイプやデバイスの数。
    pub special: u64,
}

impl Walk {
    /// `exclude` は、基準フォルダ直下で対象から外す名前。
    pub fn new(base: &Path, recurse: bool, exclude: &[String]) -> std::io::Result<Walk> {
        let mut w = Walk {
            stack: vec![],
            pending: vec![],
            recurse,
            exclude: exclude.iter().map(|n| path::key(n).into_owned()).collect(),
            links: 0,
            special: 0,
        };
        w.enter(String::new(), base.to_path_buf())?;
        Ok(w)
    }

    fn enter(&mut self, rel: String, full: PathBuf) -> std::io::Result<()> {
        let mut entries = vec![];
        for e in fs::read_dir(&full)? {
            let e = e?;
            let name = match e.file_name().into_string() {
                Ok(n) => n,
                Err(raw) => {
                    let name = format!("{rel}{}", raw.to_string_lossy());
                    self.pending.push(Item::Problem { name, error: FileError::BadName });
                    continue;
                }
            };
            if rel.is_empty() && self.exclude.iter().any(|x| *x == path::key(&name)) {
                continue;
            }
            // file_type はリンクをたどらない。
            let kind = match e.file_type() {
                Ok(k) => k,
                Err(err) => {
                    let name = format!("{rel}{name}");
                    self.pending.push(Item::Problem { name, error: FileError::Io(err) });
                    continue;
                }
            };
            if kind.is_symlink() {
                self.links += 1;
            } else if kind.is_dir() || kind.is_file() {
                if self.recurse || !kind.is_dir() {
                    entries.push(Entry { name, is_dir: kind.is_dir() });
                }
            } else {
                self.special += 1;
            }
        }
        entries.sort_unstable_by(|a, b| a.name.as_bytes().cmp(b.name.as_bytes()));
        self.stack.push(Level { rel, full, entries: entries.into_iter() });
        Ok(())
    }
}

impl Iterator for Walk {
    type Item = Item;

    fn next(&mut self) -> Option<Item> {
        loop {
            if let Some(p) = self.pending.pop() {
                return Some(p);
            }
            let level = self.stack.last_mut()?;
            let Some(e) = level.entries.next() else {
                self.stack.pop();
                continue;
            };
            let rel = format!("{}{}", level.rel, e.name);
            let full = level.full.join(&e.name);
            if !e.is_dir {
                return Some(Item::File { rel, full });
            }
            if let Err(err) = self.enter(format!("{rel}/"), full) {
                return Some(Item::Problem { name: format!("{rel}/"), error: FileError::Io(err) });
            }
        }
    }
}
