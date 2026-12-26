//! 設定ファイル。実行ファイルと同じ場所に置く。
//!
//! 起動時に1回読み、終了時に、起動時と違うときだけ書く。

use hashchk_core::atomic::AtomicFile;
use hashchk_core::hash::Algo;
use hashchk_core::Result;
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

pub const FILE_NAME: &str = "hashchk-gui.ini";
/// 詳細設定で選べるスレッド数の上限。
pub const MAX_JOBS: usize = 64;
/// 設定ファイルとして読む大きさの上限。
const MAX_SIZE: u64 = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    pub algo: Algo,
    /// 使うスレッドの数。0なら自動。
    pub jobs: usize,
    pub report_extra: bool,
    pub ignore_missing: bool,
    pub ignore_invalid: bool,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            algo: Algo::Sha256,
            jobs: 0,
            report_extra: false,
            ignore_missing: false,
            ignore_invalid: false,
        }
    }
}

/// 設定ファイルの場所。
pub fn path() -> io::Result<PathBuf> {
    Ok(std::env::current_exe()?.with_file_name(FILE_NAME))
}

impl Settings {
    /// 読む。ファイルがなければ既定値にする。読めなかったことがあれば、その説明も返す。
    pub fn load(path: &Path) -> (Settings, Option<String>) {
        let mut text = Vec::new();
        let read = File::open(path).and_then(|f| f.take(MAX_SIZE).read_to_end(&mut text));
        match read {
            Ok(_) => Settings::parse(&String::from_utf8_lossy(&text)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (Settings::default(), None),
            Err(_) => (Settings::default(), Some(format!("{FILE_NAME} を読み取れないため、既定の設定を使います"))),
        }
    }

    /// 読めない行は飛ばし、その項目は既定値のままにする。
    fn parse(text: &str) -> (Settings, Option<String>) {
        let mut s = Settings::default();
        let mut bad = None;
        // メモ帳などが先頭に付ける印は読み飛ばす。
        for (i, line) in text.trim_start_matches('\u{feff}').lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let ok = line.split_once('=').and_then(|(k, v)| s.set(k.trim(), v.trim())).is_some();
            if !ok && bad.is_none() {
                bad = Some(format!("{FILE_NAME} の{}行目を読み取れないため、その項目は使いません", i + 1));
            }
        }
        (s, bad)
    }

    fn set(&mut self, key: &str, value: &str) -> Option<()> {
        let flag = || match value {
            "yes" => Some(true),
            "no" => Some(false),
            _ => None,
        };
        match key {
            "algo" => self.algo = Algo::from_name(value)?,
            "jobs" => self.jobs = value.parse().ok().filter(|n| *n <= MAX_JOBS)?,
            "report-extra" => self.report_extra = flag()?,
            "ignore-missing" => self.ignore_missing = flag()?,
            "ignore-invalid" => self.ignore_invalid = flag()?,
            _ => return None,
        }
        Some(())
    }

    fn to_text(&self) -> String {
        let flag = |on| if on { "yes" } else { "no" };
        format!(
            "# hashchk-gui の設定\nalgo={}\njobs={}\nreport-extra={}\nignore-missing={}\nignore-invalid={}\n",
            self.algo.name(),
            self.jobs,
            flag(self.report_extra),
            flag(self.ignore_missing),
            flag(self.ignore_invalid)
        )
    }

    /// 一覧と同じ方法で保存する。途中で止まっても、元の設定ファイルは壊れない。
    pub fn save(&self, path: &Path) -> Result<()> {
        let mut file = AtomicFile::create(path, true)?;
        file.write(&self.to_text())?;
        file.commit(|| Ok(()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let s = Settings { algo: Algo::Blake3, jobs: 8, report_extra: true, ignore_missing: false, ignore_invalid: true };
        for s in [s, Settings::default()] {
            assert_eq!(Settings::parse(&s.to_text()), (s.clone(), None));
            let windows = format!("\u{feff}{}", s.to_text().replace('\n', "\r\n"));
            assert_eq!(Settings::parse(&windows), (s, None));
        }
    }

    #[test]
    fn broken_lines_fall_back_to_defaults() {
        let (s, bad) = Settings::parse("jobs=65\nalgo=md4\nignore-missing=1\nnope=yes\nこわれた\nreport-extra = yes\n");
        assert_eq!(s, Settings { report_extra: true, ..Settings::default() });
        assert!(bad.unwrap().contains("1行目"));
        assert_eq!(Settings::parse("").0, Settings::default());
        assert_eq!(Settings::load(Path::new("/ない/hashchk-gui.ini")), (Settings::default(), None));
    }
}
