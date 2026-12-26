//! ドラッグ＆ドロップで渡された文字列を、パスの一覧に直す。

use std::path::PathBuf;

/// 1行に1つのパスか、`file://` で始まるURL。
pub fn parse(text: &str) -> Vec<PathBuf> {
    text.lines()
        .map(|l| l.trim_end_matches(['\r', '\0']))
        .filter(|l| !l.is_empty())
        .filter_map(|l| match l.strip_prefix("file://") {
            // `file:///home/...` と `file://ホスト名/home/...` の両方がある。
            Some(rest) => rest.find('/').map(|i| decode(&rest[i..])),
            None => Some(PathBuf::from(l)),
        })
        .collect()
}

/// `%E3%81%82` のような表記を戻す。
fn decode(s: &str) -> PathBuf {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = (b[i] == b'%')
            .then(|| b.get(i + 1..i + 3))
            .flatten()
            .and_then(|h| std::str::from_utf8(h).ok())
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        match hex {
            Some(v) => {
                out.push(v);
                i += 3;
            }
            None => {
                out.push(b[i]);
                i += 1;
            }
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        std::ffi::OsString::from_vec(out).into()
    }
    #[cfg(not(unix))]
    {
        // `/C:/...` の先頭の `/` を除く。
        let s = String::from_utf8_lossy(&out).into_owned();
        s.strip_prefix('/').map(PathBuf::from).unwrap_or_else(|| s.clone().into())
    }
}

#[cfg(test)]
mod tests {
    use super::parse;
    use std::path::PathBuf;

    #[test]
    fn paths_and_urls() {
        assert_eq!(parse("/a b\n/日本\n\n"), [PathBuf::from("/a b"), PathBuf::from("/日本")]);
        assert_eq!(parse("/100%25.txt"), [PathBuf::from("/100%25.txt")]);
        #[cfg(unix)]
        assert_eq!(
            parse("file:///a%20b\r\nfile://host/%E6%97%A5%zz"),
            [PathBuf::from("/a b"), PathBuf::from("/日%zz")]
        );
    }
}
