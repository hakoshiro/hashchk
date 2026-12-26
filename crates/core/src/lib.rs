//! hashchk の処理本体。CUI と GUI はこのライブラリを呼ぶだけにする。
//!
//! `unsafe` は OS を呼び出す `platform` モジュールだけに限る。
#![deny(unsafe_code)]

pub mod atomic;
pub mod check;
pub mod engine;
pub mod hash;
pub mod list;
pub mod path;
pub mod platform;
mod stream;
pub mod sum;
pub mod time;
pub mod update;
pub mod walk;

use std::fmt;
use std::io;
use std::path::PathBuf;

/// 保存するときの既定の名前。
pub const DEFAULT_LIST_NAME: &str = "hashchk.txt";

/// 複数の対象の終了コードを1つにまとめる。0以外があれば、その中で最も小さい番号にする。
pub fn worst_code(codes: impl IntoIterator<Item = u8>) -> u8 {
    codes.into_iter().filter(|c| *c != 0).min().unwrap_or(0)
}

/// 1つのファイルを確認できなかった理由。
#[derive(Debug)]
pub enum FileError {
    /// OS が「存在しない」と答えた。
    Missing,
    /// 権限不足や読み取りエラー。
    Io(io::Error),
    /// 読んでいる間に大きさか更新日時が変わった。
    Changed,
    /// 名前付きパイプ、デバイス、フォルダなど。
    NotRegular,
    /// 途中か末尾がリンク。
    Link,
    /// クラウド上にしかなく、読むとダウンロードが起きる。
    CloudOnly,
    /// UTF-8 で表せない名前。
    BadName,
    /// 一覧に書かれたパスが危険なので開かない。
    Rejected(&'static str),
    /// 利用者が中止した。
    Cancelled,
}

impl fmt::Display for FileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FileError::Missing => f.write_str("存在しません"),
            FileError::Io(e) => write!(f, "読み取れません（{}）", io_reason(e)),
            FileError::Changed => f.write_str("読み取り中に変更されました"),
            FileError::NotRegular => f.write_str("通常のファイルではありません"),
            FileError::Link => f.write_str("リンクのため開けません"),
            FileError::CloudOnly => f.write_str("クラウド上にのみ存在するため開けません"),
            FileError::BadName => f.write_str("ファイル名をUTF-8で表現できません"),
            FileError::Rejected(why) => write!(f, "危険なパスのため開けません（{why}）"),
            FileError::Cancelled => f.write_str("未計算"),
        }
    }
}

/// よくある入出力エラーを日本語にする。
pub fn io_reason(e: &io::Error) -> String {
    match e.kind() {
        io::ErrorKind::NotFound => "見つかりません".into(),
        io::ErrorKind::PermissionDenied => "権限がありません".into(),
        io::ErrorKind::AlreadyExists => "既に存在します".into(),
        io::ErrorKind::StorageFull => "空き容量がありません".into(),
        io::ErrorKind::ReadOnlyFilesystem => "読み取り専用の場所です".into(),
        io::ErrorKind::IsADirectory => "フォルダです".into(),
        io::ErrorKind::NotADirectory => "フォルダではありません".into(),
        _ => e.to_string(),
    }
}

/// 処理全体を続けられない誤り。
#[derive(Debug)]
pub enum Error {
    /// 使い方の誤り。
    Usage(String),
    /// 一覧の形式の誤り。
    Format(String),
    /// 宣言のない64桁の一覧で、方式の指定がない。
    AmbiguousAlgo,
    /// 安全のため、一覧を書き換えずに中止した。
    Safety(String),
    /// 消えたファイルが多すぎる。
    TooManyDeleted { deleted: usize, total: usize },
    /// 一覧の読み書きに失敗した。
    Io { path: PathBuf, error: io::Error },
    Cancelled,
}

impl Error {
    pub(crate) fn io(path: impl Into<PathBuf>, error: io::Error) -> Error {
        Error::Io { path: path.into(), error }
    }

    /// 仕様書「終了コード」の値。
    pub fn exit_code(&self) -> u8 {
        match self {
            Error::Usage(_) | Error::Format(_) | Error::AmbiguousAlgo | Error::Io { .. } => 3,
            Error::Safety(_) | Error::TooManyDeleted { .. } | Error::Cancelled => 4,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Usage(s) | Error::Format(s) | Error::Safety(s) => f.write_str(s),
            Error::AmbiguousAlgo => f.write_str(
                "一覧に方式の宣言がなく、SHA-256とBLAKE3を区別できません。方式を指定してください",
            ),
            Error::TooManyDeleted { deleted, total } => write!(
                f,
                "一覧の{total}件のうち{deleted}件が見つかりません。半数を超えるため、一覧を変更せずに中止しました"
            ),
            Error::Io { path, error } => write!(f, "{}: {}", path.display(), io_reason(error)),
            Error::Cancelled => f.write_str("中止しました"),
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;
