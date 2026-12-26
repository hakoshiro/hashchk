//! 一覧の更新と、削除済みの記録の消去。
//!
//! 計画を立てる、計算する、書き込む、の3段階に分ける。
//! 書き込むまで一覧には触れないので、途中で止めても元のまま残る。

use crate::atomic::AtomicFile;
use crate::hash::{hash_file, Algo, Digest, Hasher, Progress};
use crate::list::{header_line, AlgoRule, Line, Reader, Style};
use crate::sum::excluded_names;
use crate::walk::{Item, Walk};
use crate::{engine, path, time, Error, FileError, Result};
use std::borrow::Cow;
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufReader, Read};
use std::path::{Path, PathBuf};

/// 読みながらハッシュ値を取る。一覧が途中で変わったかを調べるために使う。
struct Tee<R> {
    inner: R,
    hasher: Hasher,
}

impl<R: Read> Read for Tee<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.hasher.update(&buf[..n]);
        Ok(n)
    }
}

fn fingerprint(path: &Path) -> Result<Digest> {
    let file = File::open(path).map_err(|e| Error::io(path, e))?;
    let mut tee = Tee { inner: file, hasher: Hasher::new(Algo::Blake3) };
    io::copy(&mut tee, &mut io::sink()).map_err(|e| Error::io(path, e))?;
    Ok(tee.hasher.finish())
}

struct Loaded {
    path: PathBuf,
    lines: Vec<Line>,
    rule: AlgoRule,
    fingerprint: Digest,
}

fn load(list: &Path, algo: Option<Algo>) -> Result<Loaded> {
    let file = File::open(list).map_err(|e| Error::io(list, e))?;
    let tee = Tee { inner: file, hasher: Hasher::new(Algo::Blake3) };
    let mut buffered = BufReader::with_capacity(64 * 1024, tee);
    let mut lines = vec![];
    let mut rule = AlgoRule::new(algo);
    {
        let mut reader = Reader::new(&mut buffered);
        while let Some((no, line)) = reader.next_line(list)? {
            match &line {
                Line::Invalid(why) => {
                    return Err(Error::Format(format!(
                        "一覧の{no}行目を読み取れません（{why}）。内容が失われないよう中止しました"
                    )))
                }
                Line::Header(a) => rule.declare(*a)?,
                _ => {}
            }
            lines.push(line);
        }
    }
    let fingerprint = buffered.into_inner().hasher.finish();
    Ok(Loaded { path: list.to_path_buf(), lines, rule, fingerprint })
}

impl Loaded {
    /// 新しい行の計算に使う方式。1つに決まらなければ誤りにする。
    fn single_algo(&self, option: Option<Algo>) -> Result<Algo> {
        let mut found = self.rule.declared().or(option);
        let mut certain = found.is_some();
        for line in &self.lines {
            let Line::Entry { algo: own, digest, .. } = line else { continue };
            let Some(a) = self.rule.decide(*own, digest)? else {
                return Err(Error::Format("一覧に、方式と一致しない行があります".into()));
            };
            if found.is_some_and(|f| f != a) {
                return Err(Error::Format("複数の方式が混在する一覧は更新できません".into()));
            }
            certain |= own.is_some() || a.digest_len() != 32;
            found = Some(a);
        }
        match found {
            Some(a) if certain => Ok(a),
            _ => Err(Error::AmbiguousAlgo),
        }
    }

    /// 書き換える。元の一覧が読んだ後に変わっていたら中止する。
    fn save(&self, algo: Algo, add_header: bool) -> Result<()> {
        let mut out = AtomicFile::create(&self.path, true)?;
        if add_header {
            out.write(&header_line(algo))?;
        }
        let mut text = String::new();
        for line in &self.lines {
            text.clear();
            line.write_to(algo, &mut text);
            out.write(&text)?;
        }
        out.commit(|| {
            if fingerprint(&self.path)? == self.fingerprint {
                Ok(())
            } else {
                Err(Error::Safety("一覧が途中で変更されたため、中止しました".into()))
            }
        })
    }
}

/// 名前順に並べた索引。
struct Index<'a>(Vec<(Cow<'a, str>, u32)>);

impl<'a> Index<'a> {
    fn new(it: impl Iterator<Item = (&'a str, usize)>) -> Self {
        let mut v: Vec<_> = it.map(|(p, i)| (path::key(p), i as u32)).collect();
        v.sort_unstable();
        Index(v)
    }

    fn find(&self, key: &str) -> &[(Cow<'a, str>, u32)] {
        let from = self.0.partition_point(|(k, _)| **k < *key);
        let len = self.0[from..].partition_point(|(k, _)| **k == *key);
        &self.0[from..from + len]
    }
}

#[derive(Clone, Copy)]
pub struct Options {
    pub algo: Option<Algo>,
    pub recurse: bool,
    pub accept_deleted: bool,
}

pub struct New {
    pub rel: String,
    /// 削除済みと記録されていたファイルが、また見つかった。
    pub returned: bool,
}

pub struct Plan {
    loaded: Loaded,
    base: PathBuf,
    pub algo: Algo,
    /// 計算して加えるファイル。
    pub new: Vec<New>,
    deletes: Vec<u32>,
    pub problems: Vec<(String, FileError)>,
    pub links: u64,
    pub special: u64,
}

impl Plan {
    pub fn base(&self) -> &Path {
        &self.base
    }

    pub fn added(&self) -> usize {
        self.new.iter().filter(|n| !n.returned).count()
    }

    pub fn returned(&self) -> usize {
        self.new.iter().filter(|n| n.returned).count()
    }

    pub fn deleted(&self) -> impl ExactSizeIterator<Item = &str> {
        self.deletes.iter().map(|&i| match &self.loaded.lines[i as usize] {
            Line::Entry { path, .. } | Line::Deleted { path, .. } => &**path,
            _ => "",
        })
    }

    pub fn is_empty(&self) -> bool {
        self.new.is_empty() && self.deletes.is_empty()
    }
}

/// 一覧と実際のフォルダを比べる。中身は読まず、何も書かない。
pub fn plan(list: &Path, base: &Path, opts: Options, progress: &Progress) -> Result<Plan> {
    let loaded = load(list, opts.algo)?;
    let algo = loaded.single_algo(opts.algo)?;
    let list_name = list.file_name().and_then(|n| n.to_str());
    let mut walk = Walk::new(base, opts.recurse, &excluded_names(list_name))
        .map_err(|e| Error::Safety(format!("{}: {}", base.display(), crate::io_reason(&e))))?;

    let mut new = vec![];
    let mut deletes = vec![];
    let mut problems = vec![];
    let mut total = 0;
    {
        let lines = &loaded.lines;
        let entries = Index::new(lines.iter().enumerate().filter_map(|(i, l)| match l {
            Line::Entry { path, .. } => Some((&**path, i)),
            _ => None,
        }));
        let gone = Index::new(lines.iter().enumerate().filter_map(|(i, l)| match l {
            Line::Deleted { path, .. } => Some((&**path, i)),
            _ => None,
        }));
        let digest_of = |i: u32| match &lines[i as usize] {
            Line::Entry { digest, .. } => Some(digest),
            _ => None,
        };
        for w in entries.0.windows(2) {
            if w[0].0 == w[1].0 && digest_of(w[0].1) != digest_of(w[1].1) {
                return Err(Error::Format(format!(
                    "同じファイルの行が複数あり、値が異なります: {}",
                    w[0].0.escape_debug()
                )));
            }
        }

        let mut seen = vec![false; lines.len()];
        for item in &mut walk {
            if progress.cancelled() {
                return Err(Error::Cancelled);
            }
            match item {
                Item::File { rel, .. } => {
                    let key = path::key(&rel);
                    let rows = entries.find(&key);
                    rows.iter().for_each(|r| seen[r.1 as usize] = true);
                    if rows.is_empty() {
                        let returned = !gone.find(&key).is_empty();
                        drop(key);
                        new.push(New { rel, returned });
                    }
                }
                Item::Problem { name, error } => problems.push((name, error)),
            }
        }
        for (i, line) in lines.iter().enumerate() {
            if progress.cancelled() {
                return Err(Error::Cancelled);
            }
            let Line::Entry { path, .. } = line else { continue };
            if !opts.recurse && path::key(path).contains('/') {
                continue;
            }
            total += 1;
            if seen[i] {
                continue;
            }
            // 見つからない理由を OS に確かめる。「存在しない」ときだけ削除済みにする。
            match path::probe(base, path) {
                Ok(_) => {}
                Err(FileError::Missing) => deletes.push(i as u32),
                Err(e) => problems.push((path.to_string(), e)),
            }
        }
    }
    if deletes.len() * 2 > total && !opts.accept_deleted {
        return Err(Error::TooManyDeleted { deleted: deletes.len(), total });
    }
    let (links, special) = (walk.links, walk.special);
    Ok(Plan { loaded, base: base.to_path_buf(), algo, new, deletes, problems, links, special })
}

/// 計算の結果。中止したファイルと失敗したファイルは `None`。
pub struct Computed(Vec<Option<Digest>>);

/// 新しいファイルを計算する。`jobs` は使うスレッドの数で、0なら自動。`sink` には一覧に書く順番で渡す。
pub fn compute(
    plan: &Plan,
    jobs: usize,
    progress: &Progress,
    mut sink: impl FnMut(&New, &std::result::Result<Digest, FileError>),
) -> Result<Computed> {
    if !plan.new.is_empty() {
        // 長い計算の後で保存に失敗しないよう、書き込める場所かを先に確かめる。
        drop(AtomicFile::create(&plan.loaded.path, true)?);
    }
    let mut out = Vec::with_capacity(plan.new.len());
    engine::run_ordered(
        plan.new.iter(),
        engine::resolve_jobs(jobs, &plan.base),
        progress,
        |n, buf| {
            let r = path::resolve(&plan.base, &n.rel)
                .and_then(|full| hash_file(&full, plan.algo, false, buf, progress));
            (n, r)
        },
        |(n, r)| {
            sink(n, &r);
            out.push(r.ok());
        },
    );
    out.resize(plan.new.len(), None);
    Ok(Computed(out))
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub struct Summary {
    pub added: usize,
    /// 削除済みから通常の行に戻した数。
    pub restored: usize,
    pub deleted: usize,
    pub written: bool,
}

impl Summary {
    /// 複数の一覧の結果を合わせる。
    pub fn merge(&mut self, o: &Summary) {
        self.added += o.added;
        self.restored += o.restored;
        self.deleted += o.deleted;
        self.written |= o.written;
    }
}

/// 計算の結果を一覧に書く。変更が1件もなければ何も書かない。
pub fn apply(plan: Plan, computed: Computed) -> Result<Summary> {
    let Plan { mut loaded, algo, new, deletes, .. } = plan;
    let mut s = Summary::default();
    let style = loaded.lines.iter().find_map(|l| match l {
        Line::Entry { style, .. } => Some(*style),
        _ => None,
    });
    let style = style.unwrap_or(Style::Gnu { star: false });
    let own = (style == Style::Bsd).then_some(algo);

    let mut records: HashMap<String, Vec<usize>> = HashMap::new();
    if new.iter().any(|n| n.returned) {
        for (i, line) in loaded.lines.iter().enumerate() {
            if let Line::Deleted { path, .. } = line {
                records.entry(path::key(path).into_owned()).or_default().push(i);
            }
        }
    }
    let now: Box<str> = time::now_utc().into();
    for i in deletes {
        let slot = &mut loaded.lines[i as usize];
        if let Line::Entry { digest, path, .. } = slot {
            let path = std::mem::take(path);
            *slot = Line::Deleted { time: now.clone(), digest: *digest, path };
            s.deleted += 1;
        }
    }
    for (n, digest) in new.into_iter().zip(computed.0) {
        let Some(digest) = digest else { continue };
        let same = n.returned.then(|| records.get(&*path::key(&n.rel))).flatten().and_then(|rows| {
            rows.iter().copied().find(
                |&i| matches!(&loaded.lines[i], Line::Deleted { digest: d, .. } if *d == digest),
            )
        });
        let entry = Line::Entry { algo: own, digest, path: n.rel.into(), style, upper: false };
        match same {
            Some(i) => {
                loaded.lines[i] = entry;
                s.restored += 1;
            }
            None => {
                loaded.lines.push(entry);
                s.added += 1;
            }
        }
    }
    if s.added + s.restored + s.deleted > 0 {
        loaded.save(algo, loaded.rule.declared().is_none())?;
        s.written = true;
    }
    Ok(s)
}

/// 削除済みの記録を消す。`dry_run` なら数えるだけ。消した（消す）名前を返す。
pub fn prune(list: &Path, dry_run: bool) -> Result<Vec<String>> {
    let mut loaded = load(list, None)?;
    let mut removed = vec![];
    loaded.lines.retain(|l| match l {
        Line::Deleted { path, .. } => {
            removed.push(path.to_string());
            false
        }
        _ => true,
    });
    if !dry_run && !removed.is_empty() {
        // BSD形式の行は自分の方式名を持つので、ここで渡す方式は使われない。
        loaded.save(loaded.rule.declared().unwrap_or(Algo::Sha256), false)?;
    }
    Ok(removed)
}
