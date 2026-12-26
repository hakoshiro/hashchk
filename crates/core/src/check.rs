//! 保存した一覧と、実際のファイルの照合。一覧は書き換えない。

use crate::hash::{hash_file, Algo, Digest, Progress};
use crate::list::{AlgoRule, Line, Reader};
use crate::sum::excluded_names;
use crate::walk::{Item, Walk};
use crate::{engine, path, Error, FileError, Result, DEFAULT_LIST_NAME};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::BufReader;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy)]
pub struct Options {
    pub algo: Option<Algo>,
    /// 一覧から方式が決まらないときに使う方式。
    pub hint: Option<Algo>,
    /// `report_extra` で、サブフォルダも調べるか。
    pub recurse: bool,
    /// 使うスレッドの数。0なら自動。
    pub jobs: usize,
    pub ignore_missing: bool,
    pub ignore_invalid: bool,
    pub report_extra: bool,
}

pub enum Event {
    Match { path: Box<str>, digest: Digest },
    Mismatch { path: Box<str>, digest: Digest },
    Failed { path: Box<str>, error: FileError },
    Invalid { line: usize, why: &'static str },
    Extra { path: String },
}

#[derive(Default, Debug, Clone, Copy)]
pub struct Stats {
    pub matched: u64,
    pub mismatched: u64,
    pub missing: u64,
    pub failed: u64,
    pub invalid: u64,
    pub deleted: u64,
    pub extra: u64,
    /// 読んだ行に弱い方式があった。
    pub weak: bool,
}

impl Stats {
    /// 複数の一覧の結果を合わせる。
    pub fn merge(&mut self, o: &Stats) {
        self.matched += o.matched;
        self.mismatched += o.mismatched;
        self.missing += o.missing;
        self.failed += o.failed;
        self.invalid += o.invalid;
        self.deleted += o.deleted;
        self.extra += o.extra;
        self.weak |= o.weak;
    }

    /// 仕様書「終了コード」の値。
    pub fn exit_code(&self, opts: &Options) -> u8 {
        if self.mismatched > 0 {
            1
        } else if (self.missing > 0 && !opts.ignore_missing)
            || self.failed > 0
            || self.extra > 0
            || self.matched == 0
        {
            2
        } else if self.invalid > 0 && !opts.ignore_invalid {
            3
        } else {
            0
        }
    }
}

/// 一覧ファイルか、一覧が入ったフォルダから、一覧と基準フォルダを決める。
pub fn locate(target: &Path) -> Result<(PathBuf, PathBuf)> {
    let meta = fs::metadata(target).map_err(|e| Error::io(target, e))?;
    let list = if meta.is_dir() { target.join(DEFAULT_LIST_NAME) } else { target.to_path_buf() };
    let meta = fs::metadata(&list).map_err(|e| Error::io(&list, e))?;
    if !meta.is_file() {
        return Err(Error::Usage(format!("一覧ファイルではありません: {}", list.display())));
    }
    let base = match list.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    };
    Ok((list, base))
}

enum Job {
    Row { path: Box<str>, digest: Digest, algo: Algo },
    Invalid { line: usize, why: &'static str },
}

/// 一覧と照合する。
///
/// 中止したときも、そこまでの結果を `Ok` で返す。呼び出し側は `progress.cancelled()` を確かめること。
pub fn check(
    list: &Path,
    base: &Path,
    opts: Options,
    progress: &Progress,
    mut sink: impl FnMut(Event),
) -> Result<Stats> {
    let file = File::open(list).map_err(|e| Error::io(list, e))?;
    let mut reader = Reader::new(BufReader::new(file));
    let mut rule = AlgoRule::new(opts.algo).with_hint(opts.hint);
    let mut stats = Stats::default();
    let mut names = HashSet::new();
    let (mut deleted, mut weak, mut fatal) = (0, false, None);
    let mut next_job = || -> Result<Option<Job>> {
        while let Some((no, line)) = reader.next_line(list)? {
            match line {
                Line::Header(a) => rule.declare(a)?,
                Line::Deleted { .. } => deleted += 1,
                Line::Other(_) => {}
                Line::Invalid(why) => return Ok(Some(Job::Invalid { line: no, why })),
                Line::Entry { algo, digest, path, .. } => {
                    let Some(algo) = rule.decide(algo, &digest)? else {
                        let why = "値の長さか方式名が、一覧の方式と一致しない";
                        return Ok(Some(Job::Invalid { line: no, why }));
                    };
                    weak |= algo.is_weak();
                    if opts.report_extra {
                        names.insert(path::key(&path).into_owned());
                    }
                    return Ok(Some(Job::Row { path, digest, algo }));
                }
            }
        }
        Ok(None)
    };
    let jobs = std::iter::from_fn(|| match next_job() {
        Ok(j) => j,
        Err(e) => {
            fatal = Some(e);
            None
        }
    });
    engine::run_ordered(
        jobs,
        engine::resolve_jobs(opts.jobs, base),
        progress,
        |job, buf| match job {
            Job::Invalid { line, why } => Event::Invalid { line, why },
            Job::Row { path, digest, algo } => {
                let got = path::probe(base, &path)
                    .and_then(|full| hash_file(&full, algo, false, buf, progress));
                match got {
                    Ok(got) if got == digest => Event::Match { path, digest },
                    Ok(got) => Event::Mismatch { path, digest: got },
                    Err(error) => Event::Failed { path, error },
                }
            }
        },
        |event| {
            match &event {
                Event::Match { .. } => stats.matched += 1,
                Event::Mismatch { .. } => stats.mismatched += 1,
                Event::Failed { error: FileError::Missing, .. } => stats.missing += 1,
                Event::Failed { error: FileError::Cancelled, .. } => {}
                Event::Failed { .. } => stats.failed += 1,
                Event::Invalid { .. } => stats.invalid += 1,
                Event::Extra { .. } => {}
            }
            sink(event);
        },
    );
    if let Some(e) = fatal {
        return Err(e);
    }
    stats.deleted = deleted;
    stats.weak = weak;
    if opts.report_extra && !progress.cancelled() {
        let list_name = list.file_name().and_then(|n| n.to_str());
        let walk = Walk::new(base, opts.recurse, &excluded_names(list_name)).map_err(|e| Error::io(base, e))?;
        for item in walk {
            if progress.cancelled() {
                break;
            }
            match item {
                Item::File { rel, .. } => {
                    if !names.contains(&*path::key(&rel)) {
                        stats.extra += 1;
                        sink(Event::Extra { path: rel });
                    }
                }
                Item::Problem { name, error } => {
                    stats.failed += 1;
                    sink(Event::Failed { path: name.into(), error });
                }
            }
        }
    }
    Ok(stats)
}

/// 貼り付けた値を読む。前後の空白と、値の中の空白は無視する。
pub fn parse_expected(text: &str, algo: Option<Algo>) -> Result<(Algo, Digest)> {
    let clean: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    let digest = Digest::from_hex(&clean)
        .ok_or_else(|| Error::Usage("期待値がハッシュ値の形式ではありません".into()))?;
    let len = digest.as_bytes().len();
    let algo = algo.or_else(|| Algo::from_digest_len(len)).filter(|a| a.digest_len() == len);
    match algo {
        Some(a) => Ok((a, digest)),
        None => Err(Error::Usage("期待値の長さが、指定した方式と一致しません".into())),
    }
}
