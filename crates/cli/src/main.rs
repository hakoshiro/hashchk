#![forbid(unsafe_code)]

mod args;

use args::{Args, Command};
use hashchk_core::hash::{hash_file, Algo, Digest, Progress};
use hashchk_core::list::{entry_line, Style};
use hashchk_core::time::{measured, size};
use hashchk_core::{check, engine, platform, sum, update, worst_code, Error, FileError, Result, DEFAULT_LIST_NAME};
use std::borrow::Cow;
use std::io::{self, BufWriter, IsTerminal, Write};
use std::path::Path;
use std::process::ExitCode;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Instant;

const HELP: &str = "\
hashchk - ファイルのハッシュ値を計算し、照合する

使い方:
  hashchk sum パス...            ハッシュ値を計算して表示する
  hashchk sum フォルダ... --save 計算し、それぞれのフォルダに一覧を保存する
  hashchk verify ファイル 期待値 1つのファイルを、期待値と照合する
  hashchk check 対象...          保存した一覧と、実際のファイルを照合する
  hashchk update 対象...         新しいファイルを追加し、消えたファイルを削除済みとして記録する
  hashchk prune 対象...          削除済みの記録を消す
  hashchk info [パス]            このCPUで使う命令と、指定したパスのドライブの種類を表示する

  「対象」は一覧ファイルか、一覧（hashchk.txt）のあるフォルダです。
  複数指定すると、一覧ごとに処理します。

オプション:
  -a 方式            sha256（既定）、sha512、blake3、md5、sha1
  -j 数              同時に使うスレッドの数。既定はSSDで最大8、その他で最大4。
                     HDDでは1を推奨
  --no-recurse       サブフォルダを対象にしない（sum、check、update）
  --save             フォルダの直下に hashchk.txt として保存する（sum）
  -o 名前            保存する一覧の名前を変える（sum）
  --force            既存の一覧に上書きする（sum）
  --dry-run          変更内容を表示するだけで、書き込まない（update、prune）
  --accept-deleted   半数を超えるファイルが消えていても記録する（update）
  --ignore-missing   存在しないファイルを失敗に数えない（check）
  --ignore-invalid   読めない行を警告にする（check）
  --report-extra     一覧にないファイルも報告する（check）
  -q, --quiet        一致したファイルを表示しない（check）
  --time             かかった時間と速度を表示する（sum、verify、check、update）
  --read 方法        大きなファイルの読み込み方法（BLAKE3のみ。sum、verify、check、update）
                       auto      SSDではparallel、その他ではserial（既定）
                       serial    順次。先頭から順番に読む
                       parallel  並列。複数の部分を同時に読む

終了コード:
  0 成功    1 不一致あり    2 確認できないファイルあり
  3 使い方か一覧の形式に誤りあり
  4 一覧を変更せずに中止（安全のため、またはCtrl+C）

注意:
  一覧とファイルの両方を書き換えられると、改ざんを検出できません。
  改ざんに備えるときは、一覧の控えを別の場所に残してください。
  md5とsha1は、破損の確認だけに使えます。
";

/// 標準出力。端末に出すときは、制御文字を見える形に置き換える。
struct Out {
    w: BufWriter<io::Stdout>,
    terminal: bool,
}

impl Out {
    fn new() -> Out {
        let stdout = io::stdout();
        let terminal = stdout.is_terminal();
        Out { w: BufWriter::new(stdout), terminal }
    }

    fn line(&mut self, s: &str) -> Result<()> {
        let s = if self.terminal { visible(s) } else { s.into() };
        let r = writeln!(self.w, "{s}");
        // 端末ではすぐに見せる。それ以外はまとめて書く。
        let r = if self.terminal { r.and_then(|()| self.w.flush()) } else { r };
        r.map_err(stdout_error)
    }

    /// 名前を含む報告。改行を含む名前で行を偽装されないよう、常に置き換える。
    fn status(&mut self, s: &str) -> Result<()> {
        let s = visible(s);
        self.line(&s)
    }

    fn flush(&mut self) -> Result<()> {
        self.w.flush().map_err(stdout_error)
    }
}

const STDOUT: &str = "標準出力";

fn stdout_error(error: io::Error) -> Error {
    Error::Io { path: STDOUT.into(), error }
}

fn visible(s: &str) -> Cow<'_, str> {
    // 文字の並びを逆にする制御文字も、名前の偽装に使われるため置き換える。
    let bad = |c: char| c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    if !s.contains(bad) {
        return s.into();
    }
    let mut out = String::new();
    for c in s.chars() {
        if bad(c) {
            out.extend(c.escape_unicode());
        } else {
            out.push(c);
        }
    }
    out.into()
}

fn note(s: &str) {
    let _ = writeln!(io::stderr(), "{}", visible(s));
}

fn warn_weak(algo: Algo) {
    if algo.is_weak() {
        note(&format!("注意: {}は破損の確認だけに使えます。改ざんの確認には使えません", algo.name()));
    }
}

fn main() -> ExitCode {
    let args = match args::parse(std::env::args_os().skip(1)) {
        Ok(a) => a,
        Err(e) => {
            note(&format!("エラー: {e}"));
            note("「hashchk help」で使い方を表示します");
            return ExitCode::from(3);
        }
    };
    platform::catch_interrupt();
    let progress = Progress::new(args.read);
    let started = Instant::now();
    let result = match args.command {
        Command::Help => {
            let mut out = Out::new();
            out.w.write_all(HELP.as_bytes()).map_err(stdout_error).and_then(|()| out.flush()).map(|()| 0)
        }
        Command::Version => Out::new_line(concat!("hashchk ", env!("CARGO_PKG_VERSION"))),
        Command::Sum => run_sum(&args, &progress),
        Command::Verify => run_verify(&args, &progress),
        Command::Check => each_list(&args, |t| run_check(&args, t, &progress)),
        Command::Update => each_list(&args, |t| run_update(&args, t, &progress)),
        Command::Prune => each_list(&args, |t| run_prune(&args, t)),
        Command::Info => run_info(&args),
    };
    if args.time && result.is_ok() {
        // 計算結果をファイルに書き出しても混ざらないよう、標準エラーに出す。
        let (files, bytes) = (progress.files.load(Relaxed), progress.bytes.load(Relaxed));
        note(&format!("計測: {files}件、{}", measured(bytes, started.elapsed())));
        let at_once = progress.parallel_bytes.load(Relaxed);
        if at_once > 0 {
            note(&format!("読み込み方法: 並列（parallel）{}、順次（serial）{}", size(at_once), size(bytes - at_once)));
        }
    }
    ExitCode::from(match result {
        Ok(code) => code,
        // `| head` のように、読む側が先に終わったときは黙って終える。
        Err(Error::Io { error, .. }) if error.kind() == io::ErrorKind::BrokenPipe => 3,
        Err(e) => {
            explain(&e, None);
            e.exit_code()
        }
    })
}

fn explain(e: &Error, target: Option<&Path>) {
    // 読み書きの誤りには、もともとパスが入っている。
    match target.filter(|_| !matches!(e, Error::Io { .. })) {
        Some(t) => note(&format!("エラー: {}: {e}", t.display())),
        None => note(&format!("エラー: {e}")),
    }
    match e {
        Error::TooManyDeleted { .. } => note(
            "本当に消した場合は --accept-deleted を付けてください。ドライブの接続やフォルダも確かめてください",
        ),
        Error::AmbiguousAlgo => note("-a sha256 か -a blake3 を付けてください"),
        _ => {}
    }
}

/// 指定された一覧を1つずつ処理する。1つが失敗しても、残りは続ける。
fn each_list(args: &Args, mut run: impl FnMut(&Path) -> Result<u8>) -> Result<u8> {
    if let [one] = &args.paths[..] {
        return run(one);
    }
    let mut codes = Vec::with_capacity(args.paths.len());
    for target in &args.paths {
        codes.push(match run(target) {
            Ok(code) => code,
            Err(Error::Cancelled) => return Err(Error::Cancelled),
            // 結果を出せないなら、続けても意味がない。
            Err(Error::Io { path, error }) if path == Path::new(STDOUT) => return Err(Error::Io { path, error }),
            Err(e) => {
                explain(&e, Some(target));
                e.exit_code()
            }
        });
    }
    Ok(worst_code(codes))
}

/// 複数の一覧を扱うときに、どのフォルダのファイルかわかるように表示する。
fn shown(args: &Args, base: &Path, rel: &str) -> String {
    if args.paths.len() == 1 {
        return rel.to_string();
    }
    let full = base.join(rel);
    shown_path(&full).unwrap_or_else(|| full.display().to_string())
}

/// 複数の一覧を扱うときに、結果の行の前に付ける一覧の場所。
fn heading(args: &Args, list: &Path) -> String {
    if args.paths.len() == 1 { String::new() } else { format!("{}: ", list.display()) }
}

impl Out {
    fn new_line(s: &str) -> Result<u8> {
        let mut out = Out::new();
        out.line(s)?;
        out.flush()?;
        Ok(0)
    }
}

fn print_digest(out: &mut Out, algo: Algo, digest: &Digest, name: &str) -> Result<()> {
    let line = entry_line(algo, digest, name, Style::Gnu { star: false }, false);
    out.line(line.trim_end_matches('\n'))
}

/// 表示用のパス。Windowsでは区切りを `/` にする。`\\` のままだと、GNU形式の
/// エスケープが働いて値の前に `\\` が付き、値を写し取りにくい。
fn shown_path(p: &Path) -> Option<String> {
    let s = p.to_str()?;
    Some(if cfg!(windows) { s.replace('\\', "/") } else { s.to_string() })
}

fn skipped(links: u64, special: u64) {
    if links > 0 {
        note(&format!("リンクを{links}件飛ばしました"));
    }
    if special > 0 {
        note(&format!("特殊なものを{special}件飛ばしました"));
    }
}

fn run_sum(args: &Args, progress: &Progress) -> Result<u8> {
    let algo = args.algo.unwrap_or(Algo::Sha256);
    let opts = sum::Options {
        algo,
        recurse: !args.no_recurse,
        jobs: args.jobs.unwrap_or(0),
    };
    warn_weak(algo);
    let mut out = Out::new();

    if args.save {
        if let Some(p) = args.paths.iter().find(|p| !p.is_dir()) {
            return Err(Error::Usage(format!("保存できるのは、フォルダを指定したときだけです: {}", p.display())));
        }
        sum::check_separate(&args.paths, opts.recurse)?;
        let name = args.name.as_deref().unwrap_or(DEFAULT_LIST_NAME);
        // 計算を始める前に、すべての保存先に書けることを確かめる。
        let savers: Result<Vec<_>> =
            args.paths.iter().map(|base| sum::ListSaver::create(base, name, algo, args.force)).collect();
        let mut failed = 0;
        for (base, mut saver) in args.paths.iter().zip(savers?) {
            let stats = sum::sum_folder(base, opts, &sum::excluded_names(Some(name)), progress, |e| {
                match e {
                    sum::Event::Done { rel, digest } => saver.add(&rel, &digest)?,
                    sum::Event::Failed { name, error } => note(&format!("{}: {error}", shown(args, base, &name))),
                }
                Ok(())
            })?;
            if progress.cancelled() {
                return Err(Error::Cancelled);
            }
            saver.finish()?;
            skipped(stats.links, stats.special);
            out.line(&format!("{}件を保存しました: {}", stats.ok, base.join(name).display()))?;
            if stats.failed > 0 {
                note(&format!("計算できなかったファイルが{}件あります", stats.failed));
            }
            failed += stats.failed;
        }
        out.flush()?;
        return Ok(if failed > 0 { 2 } else { 0 });
    }

    let mut failed = 0;
    for group in sum::groups(&args.paths) {
        let p = &group[0];
        if p.is_dir() {
            let stats = sum::sum_folder(p, opts, &sum::excluded_names(None), progress, |e| match e {
                sum::Event::Done { rel, digest } => print_digest(&mut out, algo, &digest, &shown(args, p, &rel)),
                sum::Event::Failed { name, error } => {
                    note(&format!("{}: {error}", shown(args, p, &name)));
                    Ok(())
                }
            })?;
            failed += stats.failed;
            skipped(stats.links, stats.special);
        } else {
            sum::sum_files(group, opts, progress, |p, got| {
                // 表せない名前を別の文字に置き換えて出すと、違うファイルの値に見えてしまう。
                let name = shown_path(p).ok_or(FileError::BadName);
                match name.and_then(|n| Ok((got?, n))) {
                    Ok((d, name)) => print_digest(&mut out, algo, &d, &name)?,
                    Err(e) => {
                        note(&format!("{}: {e}", p.display()));
                        failed += 1;
                    }
                }
                Ok(())
            })?;
        }
    }
    out.flush()?;
    if progress.cancelled() {
        return Err(Error::Cancelled);
    }
    Ok(if failed > 0 { 2 } else { 0 })
}

fn run_verify(args: &Args, progress: &Progress) -> Result<u8> {
    let expected = args.paths[1].to_str().unwrap_or("");
    let (algo, want) = check::parse_expected(expected, args.algo)?;
    let file: &Path = &args.paths[0];
    warn_weak(algo);
    let jobs = engine::resolve_jobs(args.jobs.unwrap_or(0), file);
    match engine::with_helpers(jobs, progress, || hash_file(file, algo, true, &mut Vec::new(), progress)) {
        Ok(got) if got == want => Out::new_line(&format!("一致（{}）: {}", algo.name(), file.display())),
        Ok(got) => {
            Out::new_line(&format!("不一致（{}）: {}", algo.name(), file.display()))?;
            note(&format!("  期待値: {want}"));
            note(&format!("  実際　: {got}"));
            if algo == Algo::Sha256 && args.algo.is_none() {
                note("BLAKE3の値なら、-a blake3 を付けてください");
            }
            Ok(1)
        }
        Err(FileError::Cancelled) => Err(Error::Cancelled),
        Err(e) => {
            note(&format!("{}: {e}", file.display()));
            Ok(2)
        }
    }
}

fn run_check(args: &Args, target: &Path, progress: &Progress) -> Result<u8> {
    let (list, base) = check::locate(target)?;
    let shown = |rel: &str| shown(args, &base, rel);
    let heading = heading(args, &list);
    let opts = check::Options {
        algo: args.algo,
        hint: None,
        recurse: !args.no_recurse,
        jobs: args.jobs.unwrap_or(0),
        ignore_missing: args.ignore_missing,
        ignore_invalid: args.ignore_invalid,
        report_extra: args.report_extra,
    };
    let mut out = Out::new();
    let mut broken = None;
    let stats = check::check(&list, &base, opts, progress, |e| {
        let r = match e {
            check::Event::Match { .. } if args.quiet => Ok(()),
            check::Event::Match { path, .. } => out.status(&format!("{}: 一致", shown(&path))),
            check::Event::Mismatch { path, .. } => out.status(&format!("{}: 不一致", shown(&path))),
            check::Event::Failed { error: FileError::Missing, .. } if args.ignore_missing => Ok(()),
            check::Event::Failed { path, error } => out.status(&format!("{}: 確認できません（{error}）", shown(&path))),
            check::Event::Invalid { line, why } => {
                note(&format!("{heading}{line}行目: 読めない行です（{why}）"));
                Ok(())
            }
            check::Event::Extra { path } => out.status(&format!("{}: 一覧にありません", shown(&path))),
        };
        if let Err(e) = r {
            progress.cancel.store(true, Relaxed);
            broken.get_or_insert(e);
        }
    })?;
    if let Some(e) = broken {
        return Err(e);
    }
    out.flush()?;
    if progress.cancelled() {
        return Err(Error::Cancelled);
    }
    if stats.weak {
        note("注意: md5とsha1の一致は、破損の確認だけに使えます。改ざんの確認には使えません");
    }
    let mut parts = vec![format!("一致 {}件", stats.matched), format!("不一致 {}件", stats.mismatched)];
    for (label, n) in [
        ("存在しない", stats.missing),
        ("確認不可", stats.failed),
        ("一覧にない", stats.extra),
        ("読めない行", stats.invalid),
        ("削除済みの記録", stats.deleted),
    ] {
        if n > 0 {
            parts.push(format!("{label} {n}件"));
        }
    }
    note(&format!("{heading}{}", parts.join("、")));
    Ok(stats.exit_code(&opts))
}

fn run_update(args: &Args, target: &Path, progress: &Progress) -> Result<u8> {
    let (list, base) = check::locate(target)?;
    let shown = |rel: &str| shown(args, &base, rel);
    let heading = heading(args, &list);
    let opts = update::Options {
        algo: args.algo,
        recurse: !args.no_recurse,
        accept_deleted: args.accept_deleted,
    };
    let plan = update::plan(&list, &base, opts, progress)?;
    warn_weak(plan.algo);
    let mut out = Out::new();
    for p in plan.deleted() {
        out.status(&format!("{}: 削除済み", shown(p)))?;
    }
    for (name, error) in &plan.problems {
        note(&format!("{}: 確認できません（{error}）", shown(name)));
    }
    skipped(plan.links, plan.special);
    let mut failed = plan.problems.len();
    if args.dry_run {
        for n in &plan.new {
            out.status(&format!("{}: {}", shown(&n.rel), if n.returned { "復帰" } else { "追加" }))?;
        }
        out.flush()?;
        note(&format!(
            "{heading}追加 {}件、復帰 {}件、削除済み {}件（書き込んでいません）",
            plan.added(),
            plan.returned(),
            plan.deleted().len()
        ));
        return Ok(if failed > 0 { 2 } else { 0 });
    }
    let mut broken = None;
    let jobs = args.jobs.unwrap_or(0);
    let computed = update::compute(&plan, jobs, progress, |n, r| {
        let r = match r {
            Ok(_) => out.status(&format!("{}: {}", shown(&n.rel), if n.returned { "復帰" } else { "追加" })),
            Err(e) => {
                failed += 1;
                note(&format!("{}: 確認できません（{e}）", shown(&n.rel)));
                Ok(())
            }
        };
        if let Err(e) = r {
            progress.cancel.store(true, Relaxed);
            broken.get_or_insert(e);
        }
    })?;
    // 表示先が閉じられた場合など、途中で止まったときは一覧を変えない。
    if let Some(e) = broken {
        return Err(e);
    }
    out.flush()?;
    if progress.cancelled() {
        return Err(Error::Cancelled);
    }
    let s = update::apply(plan, computed)?;
    if s.written {
        note(&format!("{heading}追加 {}件、復帰 {}件、削除済み {}件を一覧に書きました", s.added, s.restored, s.deleted));
    } else {
        note(&format!("{heading}変更はありません（書き込んでいません）"));
    }
    Ok(if failed > 0 { 2 } else { 0 })
}

fn run_prune(args: &Args, target: &Path) -> Result<u8> {
    let (list, base) = check::locate(target)?;
    let heading = heading(args, &list);
    let removed = update::prune(&list, args.dry_run)?;
    let mut out = Out::new();
    for p in &removed {
        out.status(&shown(args, &base, p))?;
    }
    out.flush()?;
    note(&match (removed.len(), args.dry_run) {
        (0, _) => format!("{heading}削除済みの記録はありません（書き込んでいません）"),
        (n, true) => format!("{heading}削除済みの記録 {n}件が対象です（書き込んでいません）"),
        (n, false) => format!("{heading}削除済みの記録 {n}件を消しました"),
    });
    Ok(0)
}

fn run_info(args: &Args) -> Result<u8> {
    let mut out = Out::new();
    out.line(&format!(
        "hashchk {}（{}、{}）",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH
    ))?;
    out.line(&format!(
        "同時に使うスレッド数の既定値: SSDで{}、その他で{}",
        engine::auto_jobs(true),
        engine::auto_jobs(false)
    ))?;
    for a in Algo::ALL {
        out.line(&format!("{:7} {}", a.name(), a.backend()))?;
    }
    if let Some(path) = args.paths.first() {
        // 存在しないパスを「SSDではない」と表示しない。
        std::fs::metadata(path).map_err(|error| Error::Io { path: path.clone(), error })?;
        let kind = if platform::is_ssd(path) { "SSD" } else { "SSD以外、または判別不可" };
        out.line(&format!("{}: {kind}", path.display()))?;
    }
    out.flush()?;
    Ok(0)
}
