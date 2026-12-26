//! コマンドラインの解析。外部クレートを使わずに行う。

use hashchk_core::hash::{Algo, ReadMode};
use std::ffi::OsString;
use std::path::PathBuf;

#[derive(Debug, Default, PartialEq)]
pub struct Args {
    pub command: Command,
    pub paths: Vec<PathBuf>,
    pub algo: Option<Algo>,
    pub jobs: Option<usize>,
    pub no_recurse: bool,
    pub save: bool,
    pub name: Option<String>,
    pub force: bool,
    pub dry_run: bool,
    pub accept_deleted: bool,
    pub ignore_missing: bool,
    pub ignore_invalid: bool,
    pub report_extra: bool,
    pub quiet: bool,
    pub time: bool,
    pub read: ReadMode,
}

#[derive(Debug, Default, PartialEq, Clone, Copy)]
pub enum Command {
    #[default]
    Help,
    Version,
    Sum,
    Verify,
    Check,
    Update,
    Prune,
    Info,
}

use Command::{Check, Prune, Sum, Update, Verify};

/// 使えるコマンドの決まったオプション。
const FLAGS: [(&str, &[Command]); 11] = [
    ("--no-recurse", &[Sum, Check, Update]),
    ("--save", &[Sum]),
    ("--force", &[Sum]),
    ("--dry-run", &[Update, Prune]),
    ("--accept-deleted", &[Update]),
    ("--ignore-missing", &[Check]),
    ("--ignore-invalid", &[Check]),
    ("--report-extra", &[Check]),
    ("--quiet", &[Check]),
    ("-q", &[Check]),
    ("--time", &[Sum, Verify, Check, Update]),
];

pub fn parse(argv: impl IntoIterator<Item = OsString>) -> Result<Args, String> {
    let mut it = argv.into_iter();
    let mut a = Args::default();
    let Some(first) = it.next() else { return Ok(a) };
    a.command = match first.to_str() {
        Some("sum") => Sum,
        Some("verify") => Verify,
        Some("check") => Check,
        Some("update") => Update,
        Some("prune") => Prune,
        Some("info") => Command::Info,
        Some("help" | "-h" | "--help") => return Ok(a),
        Some("version" | "-V" | "--version") => Command::Version,
        _ => return Err(format!("「{}」というコマンドはありません", first.to_string_lossy())),
    };
    let cmd = a.command;
    let mut only_paths = false;
    while let Some(arg) = it.next() {
        let text = match arg.to_str() {
            Some(t) if !only_paths && t.starts_with('-') && t != "-" => t.to_string(),
            _ => {
                a.paths.push(arg.into());
                continue;
            }
        };
        if text == "--" {
            only_paths = true;
            continue;
        }
        if text == "-h" || text == "--help" {
            return Ok(Args::default());
        }
        if let Some((name, allowed)) = FLAGS.iter().find(|f| f.0 == text) {
            if !allowed.contains(&cmd) {
                return Err(format!("{name} はこのコマンドでは使えません"));
            }
            match *name {
                "--no-recurse" => a.no_recurse = true,
                "--save" => a.save = true,
                "--force" => a.force = true,
                "--dry-run" => a.dry_run = true,
                "--accept-deleted" => a.accept_deleted = true,
                "--ignore-missing" => a.ignore_missing = true,
                "--ignore-invalid" => a.ignore_invalid = true,
                "--report-extra" => a.report_extra = true,
                "--time" => a.time = true,
                _ => a.quiet = true,
            }
            continue;
        }
        // 値のあるオプション。`-j4` と `-j 4` の両方を受け付ける。
        let (name, allowed): (&str, &[Command]) = match text.get(..2) {
            _ if text == "--read" => ("--read", &[Sum, Verify, Check, Update]),
            Some("-a") => ("-a", &[Sum, Verify, Check, Update]),
            Some("-j") => ("-j", &[Sum, Verify, Check, Update]),
            Some("-o") => ("-o", &[Sum]),
            _ => return Err(format!("「{text}」というオプションはありません")),
        };
        if !allowed.contains(&cmd) {
            return Err(format!("{name} はこのコマンドでは使えません"));
        }
        let value = match &text[name.len()..] {
            "" => it
                .next()
                .ok_or(format!("{name} の後に値が必要です"))?
                .into_string()
                .map_err(|_| format!("{name} の値を読めません"))?,
            v => v.to_string(),
        };
        match name {
            "-a" => {
                a.algo = Some(Algo::from_name(&value).ok_or(format!(
                    "「{value}」という方式はありません（sha256、sha512、blake3、md5、sha1）"
                ))?)
            }
            "--read" => {
                a.read = match value.as_str() {
                    "auto" => ReadMode::Auto,
                    "serial" => ReadMode::Serial,
                    "parallel" => ReadMode::Parallel,
                    _ => return Err("--read には auto、serial、parallel のどれかを指定してください".into()),
                }
            }
            "-j" => {
                let n = value.parse().ok().filter(|n| (1..=256).contains(n));
                a.jobs = Some(n.ok_or("-j には1から256までの数を指定してください".to_string())?);
            }
            _ => {
                a.name = Some(value);
                a.save = true;
            }
        }
    }
    let (min, max, what) = match cmd {
        Sum => (1, usize::MAX, "ファイルかフォルダ"),
        Verify => (2, 2, "ファイルと期待値"),
        Check | Update | Prune => (1, usize::MAX, "一覧ファイルか、一覧のあるフォルダ"),
        Command::Info => (0, 1, ""),
        _ => (0, 0, ""),
    };
    if a.paths.len() < min {
        return Err(format!("{what}を指定してください"));
    }
    if a.paths.len() > max {
        return Err("指定が多すぎます".into());
    }
    if a.force && !a.save {
        return Err("--force は --save か -o と一緒に使います".into());
    }
    Ok(a)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> Result<Args, String> {
        parse(s.split(' ').filter(|s| !s.is_empty()).map(OsString::from))
    }

    #[test]
    fn accepts() {
        assert_eq!(p("").unwrap().command, Command::Help);
        assert_eq!(p("sum x --help").unwrap().command, Command::Help);
        let a = p("sum -a sha-512 dir -j4 --save --no-recurse").unwrap();
        assert_eq!((a.command, a.algo, a.jobs), (Sum, Some(Algo::Sha512), Some(4)));
        assert!(a.save && a.no_recurse && a.paths == [PathBuf::from("dir")]);
        let a = p("sum dir -o my.txt --force").unwrap();
        assert_eq!((a.name.as_deref(), a.save, a.force), (Some("my.txt"), true, true));
        assert_eq!(p("sum -- -a --save").unwrap().paths.len(), 2);
        assert!(p("update dir --dry-run --accept-deleted -a blake3").is_ok());
    }

    #[test]
    fn rejects() {
        for s in [
            "nothing", "sum", "sum x --bad", "sum x -z", "sum x -j 0", "sum x -j", "sum x -a sha3",
            "verify a b c", "check a --save", "check a -o b", "prune a -j 2", "verify a", "verify a b c",
            "sum x --force", "sum x --dry-run", "update a --report-extra", "info x y", "sum x -あ",
        ] {
            assert!(p(s).is_err(), "{s}");
        }
    }
}
