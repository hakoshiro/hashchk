//! ハッシュ値の計算と、一覧の保存。

use crate::atomic::{temp_name, AtomicFile};
use crate::hash::{hash_file, Algo, Digest, Progress};
use crate::list::{entry_line, header_line, Style};
use crate::walk::{Item, Walk};
use crate::{engine, path, Error, FileError, Result, DEFAULT_LIST_NAME};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::Relaxed;

#[derive(Clone, Copy)]
pub struct Options {
    pub algo: Algo,
    pub recurse: bool,
    /// 使うスレッドの数。0なら自動。
    pub jobs: usize,
}

pub enum Event {
    Done { rel: String, digest: Digest },
    Failed { name: String, error: FileError },
}

#[derive(Default, Debug, Clone, Copy)]
pub struct Stats {
    pub ok: u64,
    pub failed: u64,
    pub links: u64,
    pub special: u64,
}

/// 対象から外す名前。一覧自身、その一時ファイル、既定の名前の一覧。
pub fn excluded_names(list_name: Option<&str>) -> Vec<String> {
    let mut v = vec![DEFAULT_LIST_NAME.to_string(), temp_name(DEFAULT_LIST_NAME)];
    if let Some(n) = list_name.filter(|n| *n != DEFAULT_LIST_NAME) {
        v.push(n.to_string());
        v.push(temp_name(n));
    }
    v
}

/// 1つのフォルダを計算する。`sink` には名前順に渡す。
///
/// 中止したときも、そこまでの結果を `Ok` で返す。保存する前に `progress.cancelled()` を確かめること。
pub fn sum_folder(
    base: &Path,
    opts: Options,
    exclude: &[String],
    progress: &Progress,
    mut sink: impl FnMut(Event) -> Result<()>,
) -> Result<Stats> {
    let mut walk = Walk::new(base, opts.recurse, exclude).map_err(|e| Error::io(base, e))?;
    let mut stats = Stats::default();
    let mut fatal = None;
    engine::run_ordered(
        &mut walk,
        engine::resolve_jobs(opts.jobs, base),
        progress,
        |item, buf| match item {
            Item::File { rel, full } => match hash_file(&full, opts.algo, false, buf, progress) {
                Ok(digest) => Event::Done { rel, digest },
                Err(error) => Event::Failed { name: rel, error },
            },
            Item::Problem { name, error } => Event::Failed { name, error },
        },
        |event| {
            match &event {
                Event::Done { .. } => stats.ok += 1,
                Event::Failed { error: FileError::Cancelled, .. } => {}
                Event::Failed { .. } => stats.failed += 1,
            }
            if fatal.is_none() {
                if let Err(e) = sink(event) {
                    progress.cancel.store(true, Relaxed);
                    fatal = Some(e);
                }
            }
        },
    );
    stats.links = walk.links;
    stats.special = walk.special;
    match fatal {
        Some(e) => Err(e),
        None => Ok(stats),
    }
}

/// 直接指定されたファイルを計算する。`sink` には指定した順に渡す。
///
/// 中止したときも、そこまでの結果を `Ok` で返す。
pub fn sum_files(
    files: &[PathBuf],
    opts: Options,
    progress: &Progress,
    mut sink: impl FnMut(&Path, std::result::Result<Digest, FileError>) -> Result<()>,
) -> Result<()> {
    let mut result = Ok(());
    engine::run_ordered(
        files.iter(),
        files.first().map_or(1, |f| engine::resolve_jobs(opts.jobs, f)),
        progress,
        |file, buf| (file, hash_file(file, opts.algo, true, buf, progress)),
        |(file, got)| {
            if result.is_ok() {
                result = sink(file, got);
                if result.is_err() {
                    progress.cancel.store(true, Relaxed);
                }
            }
        },
    );
    result
}

/// 続けて指定されたファイルをまとめる。フォルダは1つずつに分ける。
pub fn groups(paths: &[PathBuf]) -> impl Iterator<Item = &[PathBuf]> {
    paths.chunk_by(|a, b| !a.is_dir() && !b.is_dir())
}

/// それぞれのフォルダに一覧を保存してよいかを確かめる。
///
/// 片方がもう片方の中にあると、外側の一覧に内側の一覧も載る。内側の一覧を更新した
/// だけで外側が「不一致」になるので、断る。同じフォルダの重複も断る。
pub fn check_separate(folders: &[PathBuf], recurse: bool) -> Result<()> {
    let real: Vec<_> = folders.iter().map(|f| std::fs::canonicalize(f).unwrap_or_else(|_| f.clone())).collect();
    for (i, a) in real.iter().enumerate() {
        for (j, b) in real.iter().enumerate() {
            if i < j && a == b {
                return Err(Error::Usage(format!("同じフォルダが2回指定されています: {}", folders[j].display())));
            }
            if recurse && a != b && b.starts_with(a) {
                return Err(Error::Usage(format!(
                    "「{}」は「{}」の中にあるため、別々の一覧にはできません",
                    folders[j].display(),
                    folders[i].display()
                )));
            }
        }
    }
    Ok(())
}

/// 選択したフォルダの直下に一覧を保存する。
pub struct ListSaver {
    file: AtomicFile,
    algo: Algo,
}

impl ListSaver {
    /// 名前を確かめる。フォルダを含む名前は受け付けない。
    pub fn check_name(name: &str) -> Result<()> {
        if name.contains(['/', '\\']) {
            return Err(Error::Usage(
                "保存先は、選択したフォルダの直下のみです。名前だけを指定してください".into(),
            ));
        }
        path::check_relative(name, cfg!(windows))
            .map_err(|why| Error::Usage(format!("一覧の名前に使用できません（{why}）")))
    }

    pub fn create(base: &Path, name: &str, algo: Algo, overwrite: bool) -> Result<ListSaver> {
        Self::check_name(name)?;
        let mut file = AtomicFile::create(&base.join(name), overwrite)?;
        file.write(&header_line(algo))?;
        Ok(ListSaver { file, algo })
    }

    pub fn add(&mut self, rel: &str, digest: &Digest) -> Result<()> {
        self.file.write(&entry_line(self.algo, digest, rel, Style::Gnu { star: false }, false))
    }

    pub fn finish(self) -> Result<()> {
        self.file.commit(|| Ok(()))
    }
}
