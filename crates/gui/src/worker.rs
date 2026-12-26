//! 計算は別スレッドで行い、結果をメッセージで画面に渡す。

use hashchk_core::hash::{hash_file, Algo, Digest, Progress};
use hashchk_core::{check, engine, path, sum, update, worst_code, Error, FileError, Result, DEFAULT_LIST_NAME};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Status {
    Waiting,
    Done,
    Match,
    Mismatch,
    Added,
    Returned,
    Deleted,
    Extra,
    Failed,
    NotDone,
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Status::Waiting => "待機中",
            Status::Done => "計算済み",
            Status::Match => "一致",
            Status::Mismatch => "不一致",
            Status::Added => "追加",
            Status::Returned => "復帰",
            Status::Deleted => "削除済み",
            Status::Extra => "一覧にない",
            Status::Failed => "確認不可",
            Status::NotDone => "未計算",
        }
    }
}

/// 表の1行。
pub struct Row {
    pub name: Box<str>,
    pub digest: Option<Digest>,
    pub status: Status,
    /// 確認できなかった理由。
    pub note: Option<Box<str>>,
    /// 名前の基準になるフォルダの番号。直接追加したファイルなら `DIRECT`。
    pub group: u32,
}

pub const DIRECT: u32 = u32::MAX;

impl Row {
    fn new(name: impl Into<Box<str>>, digest: Option<Digest>, status: Status) -> Row {
        Row { name: name.into(), digest, status, note: None, group: DIRECT }
    }

    fn failed(name: impl Into<Box<str>>, e: &FileError) -> Row {
        let status = if matches!(e, FileError::Cancelled) { Status::NotDone } else { Status::Failed };
        Row { name: name.into(), digest: None, status, note: Some(e.to_string().into()), group: DIRECT }
    }
}

/// 更新する一覧と、その計画。計画がなければ、これから立てる。
pub struct Planned {
    pub list: PathBuf,
    pub opts: update::Options,
    pub plan: Option<Result<Box<update::Plan>>>,
}

/// 一覧ごとの誤り。1つが失敗しても、残りは続ける。
pub type Errors = Vec<(PathBuf, Error)>;

/// 行の `group` は、渡した一覧（`Sum` では `folders`）の順番と同じ番号になる。
pub enum Job {
    /// `folders` は、`targets` のうちフォルダだったもの。
    Sum { targets: Vec<PathBuf>, folders: Vec<PathBuf>, opts: sum::Options },
    Verify { base: Option<PathBuf>, name: PathBuf, algo: Algo, want: Digest, row: usize, jobs: usize },
    Check { lists: Vec<PathBuf>, opts: check::Options },
    Plan { lists: Vec<Planned> },
    Update { plans: Vec<(PathBuf, Box<update::Plan>)>, jobs: usize },
    Apply { plan: Box<update::Plan>, computed: update::Computed, done: Updated },
    Prune { lists: Vec<PathBuf>, dry_run: bool },
}

/// 更新の結果。
#[derive(Default)]
pub struct Updated {
    pub sum: update::Summary,
    /// 書き換えた一覧の数。
    pub lists: usize,
    /// 確認できなかったファイルの数。
    pub failed: usize,
    pub errors: Errors,
    /// 途中で中止し、計算済みの分だけを書いた。
    pub stopped: bool,
}

impl Updated {
    fn add(&mut self, s: update::Summary) {
        self.sum.merge(&s);
        self.lists += usize::from(s.written);
    }
}

pub enum Outcome {
    Sum { stats: sum::Stats, algo: Algo, errors: Errors },
    Verify { row: usize, got: std::result::Result<Digest, FileError>, want: Digest, algo: Algo },
    Check { stats: check::Stats, code: u8, errors: Errors },
    Planned(Vec<Planned>),
    /// 更新の途中で中止された。計算中だった一覧に書くかどうかを、利用者に聞く。
    UpdateStopped { plan: Box<update::Plan>, computed: update::Computed, done: Updated },
    Updated(Updated),
    /// 一覧ごとの、消した（消す）記録の数。
    Pruned { counts: Vec<(PathBuf, usize)>, dry_run: bool, errors: Errors },
    Error(Error),
}

pub enum Msg {
    Rows(Vec<Row>),
    /// 結果と、かかった時間。
    Finished(Outcome, Duration),
}

/// まとめて渡す行の数と、待ち行列の上限。画面が追いつかないときは、計算側が待つ。
const BATCH: usize = 256;
const QUEUE: usize = 128;
/// 行が少なくても、この間隔で画面に渡す。
const INTERVAL: Duration = Duration::from_millis(80);

/// 行をまとめて送る。1行ずつ渡すと、小さなファイルが多いときに画面待ちで遅くなる。
struct Sender<'a> {
    tx: &'a SyncSender<Msg>,
    rows: Vec<Row>,
    /// これから送る行の `group`。
    group: u32,
    last: Instant,
}

impl Sender<'_> {
    fn push(&mut self, mut row: Row) {
        row.group = self.group;
        self.rows.push(row);
        if self.rows.len() >= BATCH || self.last.elapsed() >= INTERVAL {
            self.flush();
        }
    }

    fn flush(&mut self) {
        self.last = Instant::now();
        if !self.rows.is_empty() {
            // 画面が閉じられた後の送信失敗は、気にしなくてよい。
            let _ = self.tx.send(Msg::Rows(std::mem::take(&mut self.rows)));
        }
    }
}

impl Drop for Sender<'_> {
    fn drop(&mut self) {
        self.flush();
    }
}

pub fn start(job: Job, progress: Arc<Progress>) -> Receiver<Msg> {
    let (tx, rx) = sync_channel(QUEUE);
    thread::spawn(move || {
        let started = Instant::now();
        let outcome = run(job, &progress, &tx).unwrap_or_else(Outcome::Error);
        let _ = tx.send(Msg::Finished(outcome, started.elapsed()));
    });
    rx
}

/// 表の1行を計算する。
///
/// `base` があるとき、名前は一覧から来ているかもしれない。危険なパスを開かないよう、
/// 一覧の照合と同じ検査をする。`base` がなければ、利用者が直接加えたファイルである。
fn verify_row(
    base: Option<&Path>,
    name: &Path,
    algo: Algo,
    progress: &Progress,
) -> std::result::Result<Digest, FileError> {
    let mut buf = Vec::new();
    match base {
        None => hash_file(name, algo, true, &mut buf, progress),
        Some(base) => {
            let rel = name.to_str().ok_or(FileError::BadName)?;
            let full = path::probe(base, rel)?;
            hash_file(&full, algo, false, &mut buf, progress)
        }
    }
}

fn check_list(list: &Path, opts: check::Options, progress: &Progress, out: &mut Sender) -> Result<check::Stats> {
    let (list, base) = check::locate(list)?;
    check::check(&list, &base, opts, progress, |e| {
        out.push(match e {
            check::Event::Match { path, digest } => Row::new(path, Some(digest), Status::Match),
            check::Event::Mismatch { path, digest } => Row::new(path, Some(digest), Status::Mismatch),
            check::Event::Failed { path, error } => Row::failed(path, &error),
            check::Event::Extra { path } => Row::new(path, None, Status::Extra),
            check::Event::Invalid { line, why } => {
                let mut row = Row::new(format!("（一覧の{line}行目）"), None, Status::Failed);
                row.note = Some(format!("読めない行です（{why}）").into());
                row
            }
        })
    })
}

fn compute(
    plan: &update::Plan,
    jobs: usize,
    progress: &Progress,
    failed: &mut usize,
    out: &mut Sender,
) -> Result<update::Computed> {
    for name in plan.deleted() {
        out.push(Row::new(name, None, Status::Deleted));
    }
    for (name, e) in &plan.problems {
        out.push(Row::failed(name.as_str(), e));
    }
    *failed += plan.problems.len();
    update::compute(plan, jobs, progress, |n, r| {
        out.push(match r {
            Ok(d) => {
                let s = if n.returned { Status::Returned } else { Status::Added };
                Row::new(n.rel.as_str(), Some(*d), s)
            }
            Err(e) => {
                *failed += usize::from(!matches!(e, FileError::Cancelled));
                Row::failed(n.rel.as_str(), e)
            }
        })
    })
}

fn run(job: Job, progress: &Progress, tx: &SyncSender<Msg>) -> Result<Outcome> {
    let mut out = Sender { tx, rows: Vec::new(), group: DIRECT, last: Instant::now() };
    Ok(match job {
        Job::Sum { targets, folders, opts } => {
            let mut total = sum::Stats::default();
            let mut errors = vec![];
            // フォルダかどうかを、ここで調べ直してはいけない。計算中にドライブが外れると
            // 番号がずれ、別のフォルダのファイルとして保存してしまう。
            let number = |t: &PathBuf| folders.iter().position(|f| f == t);
            for group in targets.chunk_by(|a, b| number(a).is_none() && number(b).is_none()) {
                let t = &group[0];
                if let Some(i) = number(t) {
                    out.group = i as u32;
                    let result = sum::sum_folder(t, opts, &sum::excluded_names(None), progress, |e| {
                        out.push(match e {
                            sum::Event::Done { rel, digest } => Row::new(rel, Some(digest), Status::Done),
                            sum::Event::Failed { name, error } => Row::failed(name, &error),
                        });
                        Ok(())
                    });
                    let s = match result {
                        Ok(s) => s,
                        Err(e) => {
                            errors.push((t.join(DEFAULT_LIST_NAME), e));
                            continue;
                        }
                    };
                    total.ok += s.ok;
                    total.failed += s.failed;
                    total.links += s.links;
                    total.special += s.special;
                } else {
                    out.group = DIRECT;
                    sum::sum_files(group, opts, progress, |t, got| {
                        let name = t.display().to_string();
                        match got {
                            Ok(d) => {
                                total.ok += 1;
                                out.push(Row::new(name, Some(d), Status::Done));
                            }
                            Err(e) => {
                                total.failed += u64::from(!matches!(e, FileError::Cancelled));
                                out.push(Row::failed(name, &e));
                            }
                        }
                        Ok(())
                    })?;
                }
            }
            Outcome::Sum { stats: total, algo: opts.algo, errors }
        }
        Job::Verify { base, name, algo, want, row, jobs } => {
            let jobs = engine::resolve_jobs(jobs, base.as_deref().unwrap_or(&name));
            let got = engine::with_helpers(jobs, progress, || {
                verify_row(base.as_deref(), &name, algo, progress)
            });
            Outcome::Verify { row, got, want, algo }
        }
        Job::Check { lists, opts } => {
            let mut total = check::Stats::default();
            let (mut codes, mut errors) = (vec![], vec![]);
            for (i, list) in lists.into_iter().enumerate() {
                out.group = i as u32;
                match check_list(&list, opts, progress, &mut out) {
                    Ok(stats) => {
                        codes.push(stats.exit_code(&opts));
                        total.merge(&stats);
                    }
                    Err(e) => {
                        codes.push(e.exit_code());
                        errors.push((list, e));
                    }
                }
                if progress.cancelled() {
                    break;
                }
            }
            Outcome::Check { stats: total, code: worst_code(codes), errors }
        }
        Job::Plan { mut lists } => {
            for item in lists.iter_mut().filter(|i| i.plan.is_none()) {
                let plan = check::locate(&item.list)
                    .and_then(|(list, base)| update::plan(&list, &base, item.opts, progress));
                if let Err(Error::Cancelled) = plan {
                    return Err(Error::Cancelled);
                }
                item.plan = Some(plan.map(Box::new));
            }
            Outcome::Planned(lists)
        }
        Job::Update { plans, jobs } => {
            let mut done = Updated::default();
            for (i, (list, plan)) in plans.into_iter().enumerate() {
                out.group = i as u32;
                let computed = match compute(&plan, jobs, progress, &mut done.failed, &mut out) {
                    Ok(c) => c,
                    Err(e) => {
                        done.errors.push((list, e));
                        continue;
                    }
                };
                if progress.cancelled() {
                    return Ok(Outcome::UpdateStopped { plan, computed, done });
                }
                // 一覧ごとに書き終える。後の一覧で問題が起きても、済んだ分は残る。
                match update::apply(*plan, computed) {
                    Ok(s) => done.add(s),
                    Err(e) => done.errors.push((list, e)),
                }
            }
            Outcome::Updated(done)
        }
        Job::Apply { plan, computed, mut done } => {
            done.stopped = true;
            let list = plan.base().join(DEFAULT_LIST_NAME);
            match update::apply(*plan, computed) {
                Ok(s) => done.add(s),
                Err(e) => done.errors.push((list, e)),
            }
            Outcome::Updated(done)
        }
        Job::Prune { lists, dry_run } => {
            let (mut counts, mut errors) = (vec![], vec![]);
            for list in lists {
                match check::locate(&list).and_then(|(list, _)| update::prune(&list, dry_run)) {
                    Ok(names) => counts.push((list, names.len())),
                    Err(e) => errors.push((list, e)),
                }
            }
            Outcome::Pruned { counts, dry_run, errors }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 細工された一覧の行を選んで「照合」しても、基準フォルダの外を開かない。
    #[test]
    fn rows_from_a_list_cannot_escape() {
        let p = Progress::default();
        let me = Path::new(file!()).file_name().unwrap();
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let outside = src.join(me);
        let v = |base: Option<&Path>, name: &Path| verify_row(base, name, Algo::Sha256, &p);
        assert!(v(Some(&src), Path::new(me)).is_ok());
        assert!(v(None, &outside).is_ok());
        for bad in [outside.as_path(), Path::new("../Cargo.toml"), Path::new("/etc/passwd")] {
            assert!(matches!(v(Some(&src), bad), Err(FileError::Rejected(_))), "{bad:?}");
        }
    }

    /// 複数の一覧を更新しても混ざらない。1つが壊れていても、ほかの一覧は書き終える。
    #[test]
    fn lists_are_updated_one_by_one() {
        let root = std::env::temp_dir().join(format!("hashchk-gui-{}", std::process::id()));
        let lists: Vec<PathBuf> = ["a", "壊れた", "b"]
            .iter()
            .map(|n| {
                let d = root.join(n);
                std::fs::create_dir_all(&d).unwrap();
                std::fs::write(d.join("new"), n).unwrap();
                let list = d.join("hashchk.txt");
                std::fs::write(&list, "#hashchk:1 sha256\n").unwrap();
                list
            })
            .collect();
        std::fs::write(&lists[1], "こわれた行\n").unwrap();
        let p = Progress::default();
        let go = |job| {
            let (tx, rx) = sync_channel(QUEUE);
            let outcome = run(job, &p, &tx).unwrap();
            drop(tx);
            let rows: Vec<Row> = rx.iter().flat_map(|m| if let Msg::Rows(r) = m { r } else { vec![] }).collect();
            (outcome, rows)
        };
        let opts = update::Options { algo: None, recurse: true, accept_deleted: false };
        let items = lists.iter().map(|l| Planned { list: l.clone(), opts, plan: None }).collect();
        let (Outcome::Planned(items), _) = go(Job::Plan { lists: items }) else { panic!() };
        assert!(matches!(items[1].plan, Some(Err(Error::Format(_)))));
        let plans: Vec<_> = items.into_iter().filter_map(|i| Some((i.list, i.plan?.ok()?))).collect();
        // 計画の後で片方の一覧が変わったら、そちらだけ書かない。
        std::fs::write(&lists[0], "#hashchk:1 sha256\n# 別の人の変更\n").unwrap();
        let (Outcome::Updated(done), rows) = go(Job::Update { plans, jobs: 2 }) else { panic!() };
        assert_eq!((done.lists, done.sum.added, done.errors.len()), (1, 1, 1));
        assert_eq!(done.errors[0].0, lists[0]);
        assert_eq!(rows.iter().map(|r| (&*r.name, r.group)).collect::<Vec<_>>(), [("new", 0), ("new", 1)]);
        assert!(std::fs::read_to_string(&lists[2]).unwrap().contains("  new\n"));
        assert_eq!(std::fs::read_to_string(&lists[1]).unwrap(), "こわれた行\n");

        let opts = check::Options {
            algo: None,
            hint: None,
            recurse: true,
            jobs: 2,
            ignore_missing: false,
            ignore_invalid: false,
            report_extra: false,
        };
        let pair = vec![lists[2].clone(), root.join("ない/hashchk.txt")];
        let (Outcome::Check { stats, code, errors }, _) = go(Job::Check { lists: pair, opts }) else { panic!() };
        assert_eq!((stats.matched, errors.len()), (1, 1));
        assert_ne!(code, 0, "照合できない一覧があるのに、成功にしてはいけない");
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// 計算中にフォルダが見えなくなっても、ほかのフォルダのファイルとして扱わない。
    #[test]
    fn a_vanished_folder_does_not_shift_the_others() {
        let root = std::env::temp_dir().join(format!("hashchk-vanish-{}", std::process::id()));
        for n in ["a", "c"] {
            std::fs::create_dir_all(root.join(n)).unwrap();
            std::fs::write(root.join(n).join(n), n).unwrap();
        }
        let folders: Vec<_> = ["a", "b", "c"].map(|n| root.join(n)).into();
        let targets = [&folders[..], &[root.join("a/a")]].concat();
        let (tx, rx) = sync_channel(QUEUE);
        let opts = sum::Options { algo: Algo::Sha256, recurse: true, jobs: 1 };
        let job = Job::Sum { targets, folders, opts };
        let Outcome::Sum { errors, stats, .. } = run(job, &Progress::default(), &tx).unwrap() else { panic!() };
        drop(tx);
        let rows: Vec<Row> = rx.iter().flat_map(|m| if let Msg::Rows(r) = m { r } else { vec![] }).collect();
        assert_eq!((stats.ok, errors.len()), (3, 1));
        assert_eq!(rows.iter().map(|r| r.group).collect::<Vec<_>>(), [0, 2, DIRECT]);
        assert_eq!((&*rows[0].name, &*rows[1].name), ("a", "c"));
        std::fs::remove_dir_all(&root).unwrap();
    }
}
