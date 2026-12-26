//! ハッシュ方式と、1つのファイルの計算。

use crate::{platform, stream, FileError};
use sha2::Digest as _;
use std::fmt;
use std::fs;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering::Relaxed};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Algo {
    Sha256,
    Sha512,
    Blake3,
    Md5,
    Sha1,
}

impl Algo {
    pub const ALL: [Algo; 5] = [Algo::Sha256, Algo::Sha512, Algo::Blake3, Algo::Md5, Algo::Sha1];

    /// オプションと一覧の宣言に使う名前。
    pub fn name(self) -> &'static str {
        match self {
            Algo::Sha256 => "sha256",
            Algo::Sha512 => "sha512",
            Algo::Blake3 => "blake3",
            Algo::Md5 => "md5",
            Algo::Sha1 => "sha1",
        }
    }

    /// 画面と BSD 形式に使う名前。
    pub fn label(self) -> &'static str {
        match self {
            Algo::Sha256 => "SHA256",
            Algo::Sha512 => "SHA512",
            Algo::Blake3 => "BLAKE3",
            Algo::Md5 => "MD5",
            Algo::Sha1 => "SHA1",
        }
    }

    pub fn from_name(s: &str) -> Option<Algo> {
        // `SHA-256` のような書き方も受け付ける。
        let s = s.to_ascii_lowercase();
        let s = match s.strip_prefix("sha-") {
            Some(rest) => format!("sha{rest}"),
            None => s,
        };
        Algo::ALL.into_iter().find(|a| a.name() == s)
    }

    pub fn digest_len(self) -> usize {
        match self {
            Algo::Md5 => 16,
            Algo::Sha1 => 20,
            Algo::Sha256 | Algo::Blake3 => 32,
            Algo::Sha512 => 64,
        }
    }

    /// 値の長さから方式を決める。32バイトは SHA-256 とみなす。
    pub fn from_digest_len(len: usize) -> Option<Algo> {
        match len {
            16 => Some(Algo::Md5),
            20 => Some(Algo::Sha1),
            32 => Some(Algo::Sha256),
            64 => Some(Algo::Sha512),
            _ => None,
        }
    }

    /// 改ざんの確認に使えない方式か。
    pub fn is_weak(self) -> bool {
        matches!(self, Algo::Md5 | Algo::Sha1)
    }

    /// この CPU で使われる実装。各クレートの選択条件と同じ条件で判定する。
    pub fn backend(self) -> &'static str {
        #[cfg(target_arch = "x86_64")]
        {
            use std::arch::is_x86_feature_detected as has;
            match self {
                Algo::Sha256 if has!("sha") && has!("sse4.1") => "SHA-NI",
                Algo::Sha1 if has!("sha") && has!("ssse3") && has!("sse4.1") => "SHA-NI",
                Algo::Sha512 if has!("avx2") && has!("bmi1") && has!("bmi2") => "AVX2",
                Algo::Blake3 if has!("avx512f") && has!("avx512vl") => "AVX-512",
                Algo::Blake3 if has!("avx2") => "AVX2",
                Algo::Blake3 if has!("sse4.1") => "SSE4.1",
                Algo::Blake3 => "SSE2",
                _ => "専用命令なし",
            }
        }
        #[cfg(target_arch = "aarch64")]
        {
            use std::arch::is_aarch64_feature_detected as has;
            match self {
                Algo::Sha256 | Algo::Sha1 if has!("sha2") => "ARMv8の専用命令",
                Algo::Sha512 if has!("sha3") => "ARMv8.2の専用命令",
                Algo::Blake3 => "NEON",
                _ => "専用命令なし",
            }
        }
        #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
        {
            "専用命令なし"
        }
    }
}

/// ハッシュ値。最大64バイト。
#[derive(Clone, Copy)]
pub struct Digest {
    len: u8,
    bytes: [u8; 64],
}

impl Digest {
    pub fn new(src: &[u8]) -> Digest {
        let mut bytes = [0; 64];
        bytes[..src.len()].copy_from_slice(src);
        Digest { len: src.len() as u8, bytes }
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len as usize]
    }

    /// 16進の文字列を読む。対応する長さでなければ `None`。
    pub fn from_hex(s: &str) -> Option<Digest> {
        let s = s.as_bytes();
        if !s.len().is_multiple_of(2) || Algo::from_digest_len(s.len() / 2).is_none() {
            return None;
        }
        let nibble = |c: u8| (c as char).to_digit(16).map(|v| v as u8);
        let mut bytes = [0; 64];
        for (out, &[hi, lo]) in bytes.iter_mut().zip(s.as_chunks::<2>().0) {
            *out = nibble(hi)? << 4 | nibble(lo)?;
        }
        Some(Digest { len: (s.len() / 2) as u8, bytes })
    }
}

impl PartialEq for Digest {
    fn eq(&self, other: &Digest) -> bool {
        self.as_bytes() == other.as_bytes()
    }
}
impl Eq for Digest {}

impl fmt::Display for Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut buf = [0u8; 128];
        for (i, b) in self.as_bytes().iter().enumerate() {
            buf[i * 2] = HEX[(b >> 4) as usize];
            buf[i * 2 + 1] = HEX[(b & 15) as usize];
        }
        f.write_str(std::str::from_utf8(&buf[..self.len as usize * 2]).unwrap_or_default())
    }
}

impl fmt::Debug for Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

pub enum Hasher {
    Sha256(sha2::Sha256),
    Sha512(sha2::Sha512),
    Blake3(Box<blake3::Hasher>),
    Md5(md5::Md5),
    Sha1(sha1::Sha1),
}

impl Hasher {
    pub fn new(algo: Algo) -> Hasher {
        match algo {
            Algo::Sha256 => Hasher::Sha256(sha2::Sha256::new()),
            Algo::Sha512 => Hasher::Sha512(sha2::Sha512::new()),
            Algo::Blake3 => Hasher::Blake3(Box::new(blake3::Hasher::new())),
            Algo::Md5 => Hasher::Md5(md5::Md5::new()),
            Algo::Sha1 => Hasher::Sha1(sha1::Sha1::new()),
        }
    }

    pub fn update(&mut self, data: &[u8]) {
        match self {
            Hasher::Sha256(h) => h.update(data),
            Hasher::Sha512(h) => h.update(data),
            Hasher::Blake3(h) => {
                h.update(data);
            }
            Hasher::Md5(h) => h.update(data),
            Hasher::Sha1(h) => h.update(data),
        }
    }

    pub fn finish(self) -> Digest {
        match self {
            Hasher::Sha256(h) => Digest::new(&h.finalize()),
            Hasher::Sha512(h) => Digest::new(&h.finalize()),
            Hasher::Blake3(h) => Digest::new(h.finalize().as_bytes()),
            Hasher::Md5(h) => Digest::new(&h.finalize()),
            Hasher::Sha1(h) => Digest::new(&h.finalize()),
        }
    }
}

/// BLAKE3 で大きなファイルを分担するときの読み方。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReadMode {
    /// SSD なら `Parallel`、その他と不明なときは `Serial`。
    #[default]
    Auto,
    /// 1スレッドずつ、先頭から順に読む。
    Serial,
    /// 複数のスレッドが別々の部分を同時に読む。
    Parallel,
}

/// 進み具合と中止の指示。別スレッドから読み書きできる。
#[derive(Default)]
pub struct Progress {
    pub bytes: AtomicU64,
    pub files: AtomicU64,
    pub cancel: AtomicBool,
    pub(crate) read_mode: ReadMode,
    /// 同時に読む方法で読んだ大きさ。
    pub parallel_bytes: AtomicU64,
    /// 手の空いているスレッドの数。大きなファイルの計算が借りる。
    /// 貸している間に新しい仕事が来ると負になり、借りた側が返す。
    idle: AtomicIsize,
}

impl Progress {
    pub fn new(read_mode: ReadMode) -> Progress {
        Progress { read_mode, ..Progress::default() }
    }

    pub fn cancelled(&self) -> bool {
        self.cancel.load(Relaxed) || platform::interrupted()
    }

    /// 手が空いた。借りたスレッドを返すときにも使う。
    pub(crate) fn give_thread(&self) {
        self.idle.fetch_add(1, Relaxed);
    }

    /// 自分の仕事を始める。
    pub(crate) fn use_thread(&self) {
        self.idle.fetch_sub(1, Relaxed);
    }

    /// 手の空いているスレッドを1つ借りる。
    // Rust 1.88 でもビルドできるよう、新しい名前（try_update）は使わない。
    #[allow(deprecated)]
    pub(crate) fn borrow_thread(&self) -> bool {
        self.idle.fetch_update(Relaxed, Relaxed, |n| (n > 0).then(|| n - 1)).is_ok()
    }

    /// 貸しすぎていれば1つ返してもらう。`true` なら、借りた側は手を止める。
    #[allow(deprecated)]
    pub(crate) fn take_back(&self) -> bool {
        self.idle.fetch_update(Relaxed, Relaxed, |n| (n < 0).then(|| n + 1)).is_ok()
    }

    #[cfg(test)]
    pub(crate) fn idle_threads(&self) -> isize {
        self.idle.load(Relaxed)
    }
}

/// 1つのファイルを計算する。`direct` は利用者がこのファイルを直接指定したことを表す。
pub fn hash_file(
    path: &Path,
    algo: Algo,
    direct: bool,
    buf: &mut Vec<u8>,
    progress: &Progress,
) -> Result<Digest, FileError> {
    let to_err = |e: io::Error| match e.kind() {
        io::ErrorKind::NotFound => FileError::Missing,
        _ => FileError::Io(e),
    };
    if progress.cancelled() {
        return Err(FileError::Cancelled);
    }
    // 開く前に種類を調べる。直接指定されたリンクだけはたどる。
    let before_open = if direct { fs::metadata(path) } else { fs::symlink_metadata(path) };
    let before_open = before_open.map_err(to_err)?;
    if before_open.is_symlink() {
        return Err(FileError::Link);
    }
    if !before_open.is_file() {
        return Err(FileError::NotRegular);
    }
    if !direct && platform::is_cloud_only(&before_open) {
        return Err(FileError::CloudOnly);
    }
    let file = platform::open_for_read(path).map_err(to_err)?;
    let before = file.metadata().map_err(FileError::Io)?;
    // 調べてから開くまでの間に差し替えられた場合に備え、開いた後にも確かめる。
    if !before.is_file() {
        return Err(FileError::NotRegular);
    }
    platform::advise_sequential(&file);
    let (digest, total) = stream::digest(&file, path, before.len(), algo, buf, progress)?;
    let after = file.metadata().map_err(FileError::Io)?;
    if total != before.len()
        || after.len() != before.len()
        || after.modified().ok() != before.modified().ok()
    {
        return Err(FileError::Changed);
    }
    progress.files.fetch_add(1, Relaxed);
    Ok(digest)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(algo: Algo, data: &[u8]) -> String {
        let mut h = Hasher::new(algo);
        h.update(data);
        h.finish().to_string()
    }

    /// FIPS 180、RFC 1321、BLAKE3 公式テスト値。
    #[test]
    fn official_vectors() {
        let cases: [(Algo, &[u8], &str); 11] = [
            (Algo::Md5, b"", "d41d8cd98f00b204e9800998ecf8427e"),
            (Algo::Md5, b"abc", "900150983cd24fb0d6963f7d28e17f72"),
            (Algo::Sha1, b"", "da39a3ee5e6b4b0d3255bfef95601890afd80709"),
            (Algo::Sha1, b"abc", "a9993e364706816aba3e25717850c26c9cd0d89d"),
            (Algo::Sha256, b"", "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"),
            (Algo::Sha256, b"abc", "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"),
            (
                Algo::Sha256,
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq",
                "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1",
            ),
            (
                Algo::Sha512,
                b"",
                "cf83e1357eefb8bdf1542850d66d8007d620e4050b5715dc83f4a921d36ce9ce\
                 47d0d13c5d85f2b0ff8318d2877eec2f63b931bd47417a81a538327af927da3e",
            ),
            (
                Algo::Sha512,
                b"abc",
                "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a\
                 2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f",
            ),
            (Algo::Blake3, b"", "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262"),
            (Algo::Blake3, b"abc", "6437b3ac38465133ffb63b75273a8db548c558465d79db03fd359c6cd5bd9d85"),
        ];
        for (algo, data, want) in cases {
            assert_eq!(hex(algo, data), want, "{algo:?} {data:?}");
        }
        // "a" を100万回（FIPS 180 の長い例）。
        let million = vec![b'a'; 1_000_000];
        assert_eq!(
            hex(Algo::Sha256, &million),
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
        );
    }

    /// 分けて入れても、まとめて入れても同じ値になる（ブロック境界の前後）。
    #[test]
    fn split_updates_agree() {
        let data: Vec<u8> = (0..5000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8).collect();
        for algo in Algo::ALL {
            for len in [0, 1, 55, 56, 63, 64, 65, 111, 112, 127, 128, 129, 1023, 1024, 1025, 5000] {
                let whole = hex(algo, &data[..len]);
                for step in [1, 7, 64, 1000] {
                    let mut h = Hasher::new(algo);
                    data[..len].chunks(step).for_each(|c| h.update(c));
                    assert_eq!(h.finish().to_string(), whole, "{algo:?} {len} {step}");
                }
            }
        }
    }

    #[test]
    fn hex_round_trip() {
        assert!(Digest::from_hex("zz").is_none());
        assert!(Digest::from_hex(&"0".repeat(63)).is_none());
        assert!(Digest::from_hex(&"g".repeat(64)).is_none());
        let s = "BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD";
        assert_eq!(Digest::from_hex(s).unwrap().to_string(), s.to_lowercase());
        assert_eq!(Algo::from_name("SHA-256"), Some(Algo::Sha256));
        assert_eq!(Algo::from_name("sha2-56"), None);
        assert_eq!(Algo::from_name("sha3"), None);
    }
}
