//! 一時ファイルに書き終えてから名前を変える、安全な保存。

use crate::{Error, Result};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};

/// `name` を保存するときの一時ファイルの名前。
pub fn temp_name(name: &str) -> String {
    format!(".{name}.hashchk-tmp")
}

pub struct AtomicFile {
    target: PathBuf,
    temp: PathBuf,
    out: Option<BufWriter<File>>,
    overwrite: bool,
}

impl AtomicFile {
    /// 一時ファイルを作る。書き込めない場所なら、ここでわかる。
    pub fn create(target: &Path, overwrite: bool) -> Result<AtomicFile> {
        // 一覧がリンクなら、リンク先のファイルを書き換える。
        let is_link = fs::symlink_metadata(target).is_ok_and(|m| m.is_symlink());
        let target = if is_link {
            fs::canonicalize(target).map_err(|e| Error::io(target, e))?
        } else {
            target.to_path_buf()
        };
        let old = fs::symlink_metadata(&target).ok();
        if let Some(old) = &old {
            if !overwrite {
                return Err(already_exists(&target));
            }
            if !old.is_file() {
                return Err(Error::Usage(format!("通常のファイルではないため、上書きできません: {}", target.display())));
            }
            // 読み取り専用は、利用者が付けた保護とみなす。
            if old.permissions().readonly() {
                return Err(Error::Safety(format!("読み取り専用のため変更できません: {}", target.display())));
            }
        }
        let name = target
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| Error::Usage("一覧の名前が正しくありません".into()))?;
        let temp = target.with_file_name(temp_name(name));
        let file = OpenOptions::new().write(true).create_new(true).open(&temp).map_err(|e| {
            if e.kind() == io::ErrorKind::AlreadyExists {
                Error::Safety(format!(
                    "一時ファイルが残っています。ほかの処理が実行中でなければ、削除してからやり直してください: {}",
                    temp.display()
                ))
            } else {
                Error::io(&temp, e)
            }
        })?;
        let atomic = AtomicFile { target, temp, out: Some(BufWriter::with_capacity(64 * 1024, file)), overwrite };
        if let (Some(old), Some(out)) = (&old, &atomic.out) {
            atomic.inherit(old, out.get_ref())?;
        }
        Ok(atomic)
    }

    /// 元の一覧の所有者と権限を引き継ぐ。書き始める前に行い、中身を見られる範囲を広げない。
    fn inherit(&self, old: &fs::Metadata, file: &File) -> Result<()> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::{fchown, MetadataExt};
            // 権限がなければ変えられないが、保存はできるので続ける。
            let _ = fchown(file, Some(old.uid()), Some(old.gid()));
        }
        file.set_permissions(old.permissions()).map_err(|e| Error::io(&self.temp, e))
    }

    pub fn write(&mut self, s: &str) -> Result<()> {
        let out = self.out.as_mut().expect("確定した後は書かない");
        out.write_all(s.as_bytes()).map_err(|e| Error::io(&self.temp, e))
    }

    /// ディスクへ確定し、名前を変える。`verify` は置き換える直前に呼ぶ。
    pub fn commit(mut self, verify: impl FnOnce() -> Result<()>) -> Result<()> {
        let io_err = |e| Error::io(&self.temp, e);
        let file = self.out.take().expect("確定は1回だけ").into_inner().map_err(|e| io_err(e.into_error()))?;
        file.sync_all().map_err(io_err)?;
        drop(file);
        verify()?;
        if !self.overwrite && fs::symlink_metadata(&self.target).is_ok() {
            return Err(already_exists(&self.target));
        }
        fs::rename(&self.temp, &self.target).map_err(|e| Error::io(&self.target, e))?;
        // 同じ名前の一時ファイルを別の処理が作っても、消さないようにする。
        self.temp = PathBuf::new();
        Ok(())
    }
}

fn already_exists(target: &Path) -> Error {
    Error::Usage(format!("既に存在するため保存しませんでした: {}", target.display()))
}

impl Drop for AtomicFile {
    fn drop(&mut self) {
        self.out.take();
        if !self.temp.as_os_str().is_empty() {
            let _ = fs::remove_file(&self.temp);
        }
    }
}
