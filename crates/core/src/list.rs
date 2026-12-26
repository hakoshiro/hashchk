//! 一覧ファイルの形式。GNU の `sha256sum` と同じ形式を基本にする。

use crate::hash::{Algo, Digest};
use crate::{Error, Result};
use std::fmt::Write as _;
use std::io::BufRead;
use std::path::Path;

/// 1行の上限。
pub const MAX_LINE: usize = 128 * 1024;
const PREFIX: &str = "#hashchk:";

/// 行の書き方。更新で足す行を、元と同じ書き方にするために覚えておく。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    /// `値  名前`。`star` は `値 *名前`。
    Gnu { star: bool },
    /// `SHA256 (名前) = 値`
    Bsd,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Line {
    /// 通常の行。`algo` は BSD 形式の方式名。
    Entry { algo: Option<Algo>, digest: Digest, path: Box<str>, style: Style, upper: bool },
    /// 削除済みの記録。
    Deleted { time: Box<str>, digest: Digest, path: Box<str> },
    /// 方式の宣言。
    Header(Algo),
    /// 空行とコメント。
    Other(Box<str>),
    /// 読めない行。
    Invalid(&'static str),
}

/// 改行などを含む名前を GNU と同じ方法で書き換える。書き換えたら `true`。
fn escape(path: &str, out: &mut String) -> bool {
    if !path.contains(['\\', '\n', '\r']) {
        out.push_str(path);
        return false;
    }
    for c in path.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c => out.push(c),
        }
    }
    true
}

fn unescape(s: &str) -> Option<String> {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        out.push(match chars.next()? {
            '\\' => '\\',
            'n' => '\n',
            'r' => '\r',
            _ => return None,
        });
    }
    Some(out)
}

/// 方式の宣言を1行にする（改行を含む）。
pub fn header_line(algo: Algo) -> String {
    format!("{PREFIX}1 {}\n", algo.name())
}

/// 通常の行を1行にする（改行を含む）。
pub fn entry_line(algo: Algo, digest: &Digest, path: &str, style: Style, upper: bool) -> String {
    let mut name = String::with_capacity(path.len());
    let escaped = escape(path, &mut name);
    let mut hex = digest.to_string();
    if upper {
        hex.make_ascii_uppercase();
    }
    let mark = if escaped { "\\" } else { "" };
    match style {
        Style::Gnu { star } => format!("{mark}{hex} {}{name}\n", if star { '*' } else { ' ' }),
        Style::Bsd => format!("{mark}{} ({name}) = {hex}\n", algo.label()),
    }
}

fn deleted_line(time: &str, digest: &Digest, path: &str) -> String {
    let mut name = String::new();
    let mark = if escape(path, &mut name) { "\\" } else { "" };
    format!("{PREFIX}deleted {time} {mark}{digest}  {name}\n")
}

impl Line {
    /// 一覧に書く形にして `out` に足す。`Invalid` は書けないので呼び出し側で除く。
    pub fn write_to(&self, algo: Algo, out: &mut String) {
        match self {
            Line::Entry { algo: own, digest, path, style, upper } => {
                out.push_str(&entry_line(own.unwrap_or(algo), digest, path, *style, *upper))
            }
            Line::Deleted { time, digest, path } => out.push_str(&deleted_line(time, digest, path)),
            Line::Header(a) => out.push_str(&header_line(*a)),
            Line::Other(s) => {
                let _ = writeln!(out, "{s}");
            }
            Line::Invalid(_) => {}
        }
    }
}

/// `[\]値  名前` を読む。
fn parse_gnu(s: &str) -> std::result::Result<(Digest, Box<str>, bool, bool), &'static str> {
    let (escaped, s) = match s.strip_prefix('\\') {
        Some(rest) => (true, rest),
        None => (false, s),
    };
    let end = s.bytes().position(|b| !b.is_ascii_hexdigit()).unwrap_or(s.len());
    let digest = Digest::from_hex(&s[..end]).ok_or("ハッシュ値の形式ではない")?;
    let rest = &s[end..];
    let star = match rest.as_bytes() {
        [b' ', b' ', _, ..] => false,
        [b' ', b'*', _, ..] => true,
        _ => return Err("値とファイル名の区切りが正しくない"),
    };
    let upper = s[..end].bytes().any(|b| b.is_ascii_uppercase());
    Ok((digest, parse_name(&rest[2..], escaped)?, star, upper))
}

fn parse_name(name: &str, escaped: bool) -> std::result::Result<Box<str>, &'static str> {
    if escaped {
        unescape(name).map(String::into_boxed_str).ok_or("ファイル名のエスケープが正しくない")
    } else {
        Ok(name.into())
    }
}

/// `[\]SHA256 (名前) = 値` を読む。この形でなければ `None`。
fn parse_bsd(s: &str) -> Option<std::result::Result<Line, &'static str>> {
    let (escaped, s) = match s.strip_prefix('\\') {
        Some(rest) => (true, rest),
        None => (false, s),
    };
    let (label, rest) = s.split_once(" (")?;
    let algo = Algo::from_name(label)?;
    let at = rest.rfind(") = ")?;
    let hex = &rest[at + 4..];
    let Some(digest) = Digest::from_hex(hex) else {
        return Some(Err("ハッシュ値の形式ではない"));
    };
    if digest.as_bytes().len() != algo.digest_len() {
        return Some(Err("値の長さが方式と一致しない"));
    }
    if at == 0 {
        return Some(Err("ファイル名がない"));
    }
    let upper = hex.bytes().any(|b| b.is_ascii_uppercase());
    Some(parse_name(&rest[..at], escaped).map(|path| Line::Entry {
        algo: Some(algo),
        digest,
        path,
        style: Style::Bsd,
        upper,
    }))
}

/// 改行を除いた1行を読む。続けられない誤りだけを `Err` にする。
fn parse_line(raw: &[u8]) -> Result<Line> {
    let Ok(s) = std::str::from_utf8(raw) else {
        return Ok(Line::Invalid("UTF-8ではない"));
    };
    if let Some(rest) = s.strip_prefix(PREFIX) {
        if let Some(rest) = rest.strip_prefix("deleted ") {
            let Some((time, rest)) = rest.split_once(' ') else {
                return Ok(Line::Invalid("削除済みの記録の形式ではない"));
            };
            return Ok(match parse_gnu(rest) {
                Ok((digest, path, ..)) => Line::Deleted { time: time.into(), digest, path },
                Err(e) => Line::Invalid(e),
            });
        }
        let mut words = rest.split_whitespace();
        return match (words.next(), words.next(), words.next()) {
            (Some("1"), Some(name), None) => match Algo::from_name(name) {
                Some(a) => Ok(Line::Header(a)),
                None => Err(Error::Format(format!("一覧の方式「{name}」には対応していません"))),
            },
            _ => Err(Error::Format(format!(
                "このバージョンでは対応していない宣言があります（{PREFIX}{}）",
                rest.escape_debug()
            ))),
        };
    }
    if s.is_empty() || s.starts_with('#') {
        return Ok(Line::Other(s.into()));
    }
    if let Some(r) = parse_bsd(s) {
        return Ok(r.unwrap_or_else(Line::Invalid));
    }
    Ok(match parse_gnu(s) {
        Ok((digest, path, star, upper)) => {
            Line::Entry { algo: None, digest, path, style: Style::Gnu { star }, upper }
        }
        Err(e) => Line::Invalid(e),
    })
}

/// 一覧を1行ずつ読む。
pub struct Reader<R> {
    inner: R,
    buf: Vec<u8>,
    line_no: usize,
}

impl<R: BufRead> Reader<R> {
    pub fn new(inner: R) -> Self {
        Reader { inner, buf: Vec::new(), line_no: 0 }
    }

    /// 次の行と行番号。終わりなら `None`。
    pub fn next_line(&mut self, source: &Path) -> Result<Option<(usize, Line)>> {
        self.buf.clear();
        let mut too_long = false;
        let mut got_any = false;
        loop {
            let chunk = self.inner.fill_buf().map_err(|e| Error::io(source, e))?;
            if chunk.is_empty() {
                break;
            }
            got_any = true;
            let nl = chunk.iter().position(|&b| b == b'\n');
            let take = nl.unwrap_or(chunk.len());
            if self.buf.len() + take > MAX_LINE {
                too_long = true;
            } else if !too_long {
                self.buf.extend_from_slice(&chunk[..take]);
            }
            self.inner.consume(take + usize::from(nl.is_some()));
            if nl.is_some() {
                break;
            }
        }
        if !got_any {
            return Ok(None);
        }
        self.line_no += 1;
        let mut line: &[u8] = &self.buf;
        if self.line_no == 1 {
            if line.starts_with(&[0xff, 0xfe]) || line.starts_with(&[0xfe, 0xff]) {
                return Err(Error::Format(
                    "一覧がUTF-16で保存されています。PowerShellの「>」ではなく --save で保存した一覧を使ってください"
                        .into(),
                ));
            }
            line = line.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(line);
        }
        if too_long {
            return Ok(Some((self.line_no, Line::Invalid("行が長すぎる"))));
        }
        line = line.strip_suffix(b"\r").unwrap_or(line);
        Ok(Some((self.line_no, parse_line(line)?)))
    }
}

/// 行ごとの方式を決める。
///
/// 宣言、BSD形式の方式名、利用者の指定、値の長さの順に見る。
pub struct AlgoRule {
    declared: Option<Algo>,
    option: Option<Algo>,
    hint: Option<Algo>,
}

impl AlgoRule {
    pub fn new(option: Option<Algo>) -> Self {
        AlgoRule { declared: None, option, hint: None }
    }

    /// 宣言も指定もなく、値の長さだけでは決まらないときに使う方式。
    pub fn with_hint(self, hint: Option<Algo>) -> Self {
        AlgoRule { hint, ..self }
    }

    pub fn declared(&self) -> Option<Algo> {
        self.declared
    }

    pub fn declare(&mut self, algo: Algo) -> Result<()> {
        if self.declared.is_some_and(|d| d != algo) {
            return Err(Error::Format("一覧に、異なる方式の宣言があります".into()));
        }
        if self.option.is_some_and(|o| o != algo) {
            return Err(Error::Usage(format!(
                "一覧の方式は{}です。指定した方式と異なるため中止しました",
                algo.name()
            )));
        }
        self.declared = Some(algo);
        Ok(())
    }

    /// 決めた方式。値の長さと合わなければ `Ok(None)`。
    pub fn decide(&self, own: Option<Algo>, digest: &Digest) -> Result<Option<Algo>> {
        if let (Some(own), Some(option)) = (own, self.option) {
            if own != option {
                return Err(Error::Usage(format!(
                    "一覧の方式は{}です。指定した方式と異なるため中止しました",
                    own.name()
                )));
            }
        }
        if let (Some(own), Some(declared)) = (own, self.declared) {
            if own != declared {
                return Ok(None);
            }
        }
        let len = digest.as_bytes().len();
        let algo = self
            .declared
            .or(own)
            .or(self.option)
            .or(self.hint.filter(|h| h.digest_len() == len))
            .or_else(|| Algo::from_digest_len(len))
            .filter(|a| a.digest_len() == len);
        Ok(algo)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    const H: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    fn parse_all(bytes: &[u8]) -> Result<Vec<Line>> {
        let mut r = Reader::new(Cursor::new(bytes));
        let mut out = vec![];
        while let Some((_, l)) = r.next_line(Path::new("t"))? {
            out.push(l);
        }
        Ok(out)
    }

    fn one(s: &str) -> Line {
        parse_all(s.as_bytes()).unwrap().remove(0)
    }

    #[test]
    fn round_trip_every_style() {
        let d = Digest::from_hex(H).unwrap();
        for path in ["a.txt", "日本語 名前.txt", "back\\slash", "nl\nname", "cr\rname", "a) = b", " lead", "*star"] {
            for style in [Style::Gnu { star: false }, Style::Gnu { star: true }, Style::Bsd] {
                for upper in [false, true] {
                    let text = entry_line(Algo::Sha256, &d, path, style, upper);
                    match one(&text) {
                        Line::Entry { digest, path: p, style: s, upper: u, .. } => {
                            assert_eq!((digest, &*p, s, u), (d, path, style, upper), "{text}");
                        }
                        other => panic!("{text}: {other:?}"),
                    }
                    let mut again = String::new();
                    one(&text).write_to(Algo::Sha256, &mut again);
                    assert_eq!(again, text);
                }
            }
            let text = deleted_line("2026-12-25T09:48Z", &d, path);
            match one(&text) {
                Line::Deleted { time, digest, path: p } => {
                    assert_eq!((&*time, digest, &*p), ("2026-12-25T09:48Z", d, path));
                }
                other => panic!("{text}: {other:?}"),
            }
        }
    }

    #[test]
    fn bom_crlf_and_utf16() {
        let text = format!("\u{feff}#hashchk:1 sha256\r\n{H}  a\r\n");
        let lines = parse_all(text.as_bytes()).unwrap();
        assert_eq!(lines[0], Line::Header(Algo::Sha256));
        assert!(matches!(&lines[1], Line::Entry { path, .. } if &**path == "a"));
        assert!(parse_all(b"\xff\xfeb\0a\0").is_err());
        assert!(parse_all(b"\xfe\xff\0b\0a").is_err());
    }

    #[test]
    fn bad_lines_are_reported() {
        for s in [
            "hello".to_string(),
            H.to_string(),
            format!("{H} a"),
            format!("{H}  "),
            format!("{}  a", &H[1..]),
            format!("\\{H}  a\\x"),
            format!("\\{H}  a\\"),
            format!("SHA256 (a) = {}", &H[2..]),
            format!("MD5 (a) = {H}"),
            format!("SHA256 () = {H}"),
            "#hashchk:deleted x".to_string(),
        ] {
            assert!(matches!(one(&s), Line::Invalid(_)), "{s}");
        }
        let long = format!("{H}  {}", "x".repeat(MAX_LINE));
        let lines = parse_all(format!("{long}\n{H}  a\n").as_bytes()).unwrap();
        assert!(matches!(lines[0], Line::Invalid(_)));
        assert!(matches!(lines[1], Line::Entry { .. }));
        assert!(parse_all(b"#hashchk:2 sha256\n").is_err());
        assert!(parse_all(b"#hashchk:1 sha3\n").is_err());
        assert!(parse_all(b"#hashchk:unknown\n").is_err());
    }

    /// 壊れた一覧を大量に読ませても異常終了しない。
    #[test]
    fn random_damage_never_panics() {
        let base = format!(
            "#hashchk:1 sha256\n{H}  a.txt\n\\{H} *b\\nc\nSHA256 (d) = {H}\n#hashchk:deleted 2026-12-25T09:48Z {H}  日本.txt\n"
        );
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for _ in 0..50_000 {
            let mut b = base.clone().into_bytes();
            for _ in 0..1 + next() % 6 {
                let at = (next() % b.len() as u64) as usize;
                match next() % 3 {
                    0 => b[at] = next() as u8,
                    1 => {
                        b.remove(at);
                    }
                    _ => b.insert(at, next() as u8),
                }
            }
            if let Ok(lines) = parse_all(&b) {
                let mut out = String::new();
                lines.iter().for_each(|l| l.write_to(Algo::Sha256, &mut out));
            }
        }
    }

    /// でたらめな行でも異常終了せず、読めた行は、書いて読み直しても変わらない。
    #[test]
    fn random_lines_survive_a_round_trip() {
        let mut x = 0x1234_5678_9abc_def0_u64;
        let mut rnd = |n: usize| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x % n as u64) as usize
        };
        let upper = H.to_uppercase();
        let parts = [
            "#hashchk:", "1 sha256", "deleted ", "2026-12-25T09:48Z ", "\\", "\\n", "n", "\r", " ", "  ", " *",
            "SHA256 (", ") = ", "sha1", "日本", "\u{202e}", "#", "/", "..", "\0", "x", H, &upper,
        ];
        let mut read = 0;
        for _ in 0..60_000 {
            let mut raw: Vec<u8> = (0..rnd(9) + 1).flat_map(|_| parts[rnd(parts.len())].bytes()).collect();
            if rnd(20) == 0 {
                let i = rnd(raw.len());
                raw[i] = rnd(256) as u8;
            }
            raw.retain(|b| *b != b'\n');
            let len = raw.iter().rposition(|b| *b != b'\r').map_or(0, |i| i + 1);
            let Ok(line) = parse_line(&raw[..len]) else { continue };
            if matches!(line, Line::Invalid(_)) {
                continue;
            }
            let mut text = String::new();
            line.write_to(Algo::Sha256, &mut text);
            assert_eq!(text.matches('\n').count(), 1, "{text:?}");
            assert_eq!(parse_line(text.trim_end_matches('\n').as_bytes()).unwrap(), line, "{text:?}");
            read += 1;
        }
        assert!(read > 1000);
    }
}
