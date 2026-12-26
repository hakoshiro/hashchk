//! ファイルの中身を読んで計算する。大きなファイルでは、手の空いたスレッドに手伝わせる。
//!
//! - BLAKE3 は、ファイルを区切って分担する。
//! - ほかの方式は途中から分担できないので、計算している間に次の部分を読んでおく。
//!
//! 読むのは1スレッドずつで、先頭から順に読む。HDD でも読み取りが前後しない。
//! ただし SSD にある BLAKE3 のファイルは、複数のスレッドが別々の部分を同時に読む。

use crate::hash::{Algo, Digest, Hasher, Progress, ReadMode};
use crate::{platform, FileError};
use blake3::hazmat::{merge_subtrees_non_root, merge_subtrees_root, ChainingValue, HasherExt, Mode};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{mpsc, Mutex, MutexGuard};
use std::thread;

/// 読み取りバッファの大きさ（仮の値。実機で測って決める）。
pub const BUFFER_SIZE: usize = 256 * 1024;
/// BLAKE3 を分担する単位。1 KiB に2の累乗を掛けた大きさでなければならない。
const BLOCK: usize = 1024 * 1024;
/// 残りがこれより小さければ手伝わせない。スレッドを作る手間のほうが大きくなる。
const SHARE_FROM: u64 = 4 * 1024 * 1024;
/// BLAKE3 の1つのファイルを手伝う数の上限。読むのは1スレッドずつなので、増やしても
/// 速くならず、メモリだけが増える。
const MAX_HELPERS: usize = 7;

/// 終わりまで読み、値と読んだ大きさを返す。`len` は開いたときの大きさ。
pub fn digest(
    file: &File,
    path: &Path,
    len: u64,
    algo: Algo,
    buf: &mut Vec<u8>,
    progress: &Progress,
) -> Result<(Digest, u64), FileError> {
    if algo == Algo::Blake3 && len >= SHARE_FROM {
        let at_once = match progress.read_mode {
            ReadMode::Auto => platform::is_ssd(path),
            ReadMode::Serial => false,
            ReadMode::Parallel => true,
        };
        return blake3_blocks(file, len, at_once, buf, progress);
    }
    let mut hasher = Hasher::new(algo);
    let mut total = 0;
    loop {
        if progress.cancelled() {
            return Err(FileError::Cancelled);
        }
        if len.saturating_sub(total) >= SHARE_FROM && progress.borrow_thread() {
            total += read_ahead(file, &mut hasher, buf, progress)?;
        }
        buf.resize(BUFFER_SIZE, 0);
        let n = read(file, buf).map_err(FileError::Io)?;
        if n == 0 {
            return Ok((hasher.finish(), total));
        }
        hasher.update(&buf[..n]);
        total += n as u64;
        progress.bytes.fetch_add(n as u64, Relaxed);
    }
}

fn read(mut file: &File, buf: &mut [u8]) -> io::Result<usize> {
    loop {
        match file.read(buf) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            r => return r,
        }
    }
}

/// 借りたスレッドで先に読みながら計算する。計算した大きさを返す。
///
/// 終わりまで読むか、借りたスレッドを返すよう求められたら戻る。続きは呼び出し元が読む。
fn read_ahead(
    file: &File,
    hasher: &mut Hasher,
    buf: &mut Vec<u8>,
    progress: &Progress,
) -> Result<u64, FileError> {
    let (empty_tx, empty_rx) = mpsc::channel::<Vec<u8>>();
    let (full_tx, full_rx) = mpsc::channel::<io::Result<(Vec<u8>, usize)>>();
    buf.resize(BUFFER_SIZE, 0);
    let _ = empty_tx.send(std::mem::take(buf));
    let _ = empty_tx.send(vec![0; BUFFER_SIZE]);
    let reader = move || {
        for mut b in empty_rx {
            if progress.take_back() {
                return;
            }
            let got = if progress.cancelled() { Ok(0) } else { read(file, &mut b) };
            let (end, failed) = (matches!(got, Ok(0)), got.is_err());
            if end || full_tx.send(got.map(|n| (b, n))).is_err() || failed {
                break;
            }
        }
        progress.give_thread();
    };
    let mut total = 0;
    let mut result = Ok(());
    thread::scope(|s| {
        let Ok(helper) = thread::Builder::new().spawn_scoped(s, reader) else {
            // スレッドを作れなければ、1つのまま続ける。
            progress.give_thread();
            return;
        };
        for got in full_rx {
            match got {
                Ok((b, n)) => {
                    hasher.update(&b[..n]);
                    total += n as u64;
                    progress.bytes.fetch_add(n as u64, Relaxed);
                    let _ = empty_tx.send(b);
                }
                Err(e) => result = Err(FileError::Io(e)),
            }
        }
        drop(empty_tx);
        join(helper);
    });
    result.map(|()| total)
}

/// OSのスレッドが完全に終わるまで待つ。scope だけでは、終了処理の途中で戻ることがある。
fn join<T>(handle: thread::ScopedJoinHandle<'_, T>) -> T {
    handle.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

struct Source<'a> {
    file: &'a File,
    next: u64,
    total: u64,
    end: bool,
}

/// 区切りごとの値を、BLAKE3 の木の形にまとめる。
#[derive(Default)]
struct Tree {
    /// まだ前の部分が届いていない値。
    waiting: BTreeMap<u64, ChainingValue>,
    /// 左から順に、まとめ終えた部分。大きさはどれも2の累乗で、右ほど小さい。
    stack: Vec<ChainingValue>,
    count: u64,
}

impl Tree {
    fn push(&mut self, index: u64, value: ChainingValue) {
        self.waiting.insert(index, value);
        while let Some(value) = self.waiting.remove(&self.count) {
            // 続きがあるとわかってからまとめる。最後の1回だけは、根として計算するため。
            while self.stack.len() > self.count.count_ones() as usize {
                self.merge_last();
            }
            self.stack.push(value);
            self.count += 1;
        }
    }

    fn merge_last(&mut self) {
        if let (Some(right), Some(left)) = (self.stack.pop(), self.stack.pop()) {
            self.stack.push(merge_subtrees_non_root(&left, &right, Mode::Hash));
        }
    }

    /// 区切りが2つ以上なければ `None`。
    fn finish(mut self) -> Option<Digest> {
        while self.stack.len() > 2 {
            self.merge_last();
        }
        match &self.stack[..] {
            [left, right] if self.waiting.is_empty() => {
                Some(Digest::new(merge_subtrees_root(left, right, Mode::Hash).as_bytes()))
            }
            _ => None,
        }
    }
}

struct Blocks<'a> {
    source: Mutex<Source<'a>>,
    /// 開いたときの大きさ。
    len: u64,
    /// 同時に読むときの、次の区切り。
    next: AtomicU64,
    /// 手伝う側がファイルを開けなかった。
    alone: AtomicBool,
    tree: Mutex<Tree>,
    progress: &'a Progress,
}

impl Blocks<'_> {
    /// 同時に読むための、スレッドごとの入り口。Windows では、同じハンドルの読み取りは
    /// 1つずつ順番に行われるため、別々に開く必要がある。
    fn reader(&self) -> Option<File> {
        platform::reopen(lock(&self.source).file).ok()
    }

    /// `step` と同じことを、ほかのスレッドの読み取りを待たずに行う。
    fn step_at(&self, file: &File, buf: &mut Vec<u8>) -> Result<Option<u64>, FileError> {
        if self.progress.cancelled() {
            return Err(FileError::Cancelled);
        }
        let index = self.next.fetch_add(1, Relaxed);
        let start = index.saturating_mul(BLOCK as u64);
        if start >= self.len {
            return Ok(None);
        }
        buf.resize(BLOCK, 0);
        let want = (self.len - start).min(BLOCK as u64) as usize;
        let mut n = 0;
        while n < want {
            match platform::read_at(file, &mut buf[n..want], start + n as u64) {
                // 読んでいる間に短くなった。
                Ok(0) => return Err(FileError::Changed),
                Ok(got) => n += got,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(FileError::Io(e)),
            }
        }
        lock(&self.source).total += want as u64;
        self.progress.parallel_bytes.fetch_add(want as u64, Relaxed);
        self.add(index, &buf[..want]);
        Ok(Some(start + want as u64))
    }

    fn add(&self, index: u64, data: &[u8]) {
        let mut hasher = blake3::Hasher::new();
        hasher.set_input_offset(index * BLOCK as u64).update(data);
        lock(&self.tree).push(index, hasher.finalize_non_root());
        self.progress.bytes.fetch_add(data.len() as u64, Relaxed);
    }

    fn any_step(&self, reader: Option<&File>, buf: &mut Vec<u8>) -> Result<Option<u64>, FileError> {
        let result = match reader {
            Some(r) => self.step_at(r, buf),
            None => self.step(buf),
        };
        if result.is_err() {
            // ほかのスレッドにも、続きを読ませない。
            self.next.store(u64::MAX / 2, Relaxed);
        }
        result
    }

    /// 1区切りを読んで計算する。読んだ部分の終わりの位置か、終わりなら `None` を返す。
    fn step(&self, buf: &mut Vec<u8>) -> Result<Option<u64>, FileError> {
        buf.resize(BLOCK, 0);
        let (index, n) = {
            let mut s = lock(&self.source);
            if s.end {
                return Ok(None);
            }
            let mut n = 0;
            while n < BLOCK {
                if self.progress.cancelled() {
                    s.end = true;
                    return Err(FileError::Cancelled);
                }
                // OSへの1回の要求は、ほかの方式と同じ大きさにする。中止もすぐに効く。
                let to = (n + BUFFER_SIZE).min(BLOCK);
                match read(s.file, &mut buf[n..to]) {
                    Ok(0) => {
                        s.end = true;
                        break;
                    }
                    Ok(got) => n += got,
                    Err(e) => {
                        s.end = true;
                        return Err(FileError::Io(e));
                    }
                }
            }
            if n == 0 {
                return Ok(None);
            }
            s.next += 1;
            s.total += n as u64;
            (s.next - 1, n)
        };
        self.add(index, &buf[..n]);
        Ok(Some(index * BLOCK as u64 + n as u64))
    }

    fn help(&self, at_once: bool) -> Result<(), FileError> {
        let mut reader = None;
        if at_once {
            reader = self.reader();
            if reader.is_none() {
                self.alone.store(true, Relaxed);
                self.progress.give_thread();
                return Ok(());
            }
        }
        let mut buf = Vec::new();
        let result = loop {
            if self.progress.take_back() {
                return Ok(());
            }
            match self.any_step(reader.as_ref(), &mut buf) {
                Ok(Some(_)) => {}
                Ok(None) => break Ok(()),
                Err(e) => break Err(e),
            }
        };
        self.progress.give_thread();
        result
    }
}

fn blake3_blocks(
    file: &File,
    len: u64,
    at_once: bool,
    buf: &mut Vec<u8>,
    progress: &Progress,
) -> Result<(Digest, u64), FileError> {
    let blocks = Blocks {
        source: Mutex::new(Source { file, next: 0, total: 0, end: false }),
        len,
        next: AtomicU64::new(0),
        alone: AtomicBool::new(false),
        tree: Mutex::default(),
        progress,
    };
    // 開き直せなければ、順に読む方法で続ける。
    let reader = at_once.then(|| blocks.reader()).flatten();
    let at_once = reader.is_some();
    thread::scope(|s| {
        let mut helpers: Vec<thread::ScopedJoinHandle<'_, _>> = Vec::new();
        let mut early = Ok(());
        let mut at = 0;
        let mut result = loop {
            // 途中で抜けたスレッドは、ここで片付ける。ためておくとメモリが増える。
            while let Some(i) = helpers.iter().position(|h| h.is_finished()) {
                early = early.and(join(helpers.swap_remove(i)));
            }
            if len.saturating_sub(at) >= SHARE_FROM
                && helpers.len() < MAX_HELPERS
                && !blocks.alone.load(Relaxed)
                && progress.borrow_thread()
            {
                match thread::Builder::new().spawn_scoped(s, || blocks.help(at_once)) {
                    Ok(h) => helpers.push(h),
                    Err(_) => progress.give_thread(),
                }
            }
            match blocks.any_step(reader.as_ref(), buf) {
                Ok(Some(end)) => at = end,
                Ok(None) => break Ok(()),
                Err(e) => break Err(e),
            }
        };
        for h in helpers {
            result = result.and(join(h));
        }
        early.and(result)
    })?;
    let total = lock(&blocks.source).total;
    let tree = blocks.tree.into_inner().unwrap_or_else(|e| e.into_inner());
    // 区切りが足りないのは、読んでいる間にファイルが短くなったとき。
    tree.finish().map(|d| (d, total)).ok_or(FileError::Changed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::with_helpers;
    use std::fs;

    fn data(len: usize) -> Vec<u8> {
        let mut x = 0x9e37_79b9_u32;
        let next = || {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as u8
        };
        std::iter::repeat_with(next).take(len).collect()
    }

    fn whole(algo: Algo, data: &[u8]) -> Digest {
        let mut h = Hasher::new(algo);
        h.update(data);
        h.finish()
    }

    /// 手分けしても、1度に計算した値と同じになる。区切りの前後と、木の形が変わる個数を試す。
    #[test]
    fn sharing_does_not_change_the_value() {
        let all = data(17 * BLOCK + 1);
        let path = std::env::temp_dir().join(format!("hashchk-stream-{}", std::process::id()));
        let mut lens = vec![];
        for blocks in [4, 5, 7, 8, 9, 16, 17] {
            let n = blocks * BLOCK;
            lens.extend([n - 1, n, n + 1]);
        }
        lens.extend([0, 1, BUFFER_SIZE, 4 * BLOCK + 1025, 12 * BLOCK + 512 * 1024]);
        for len in lens {
            fs::write(&path, &all[..len]).unwrap();
            for algo in [Algo::Blake3, Algo::Sha1] {
                let want = whole(algo, &all[..len]);
                let modes = [ReadMode::Serial, ReadMode::Parallel];
                for (threads, read_mode) in [1, 3, 8].into_iter().flat_map(|t| modes.map(|m| (t, m))) {
                    let p = Progress::new(read_mode);
                    let got = with_helpers(threads, &p, || {
                        digest(&File::open(&path).unwrap(), &path, len as u64, algo, &mut Vec::new(), &p)
                    });
                    let (got, total) = got.unwrap();
                    assert_eq!((got, total), (want, len as u64), "{algo:?} {len} {threads} {read_mode:?}");
                    assert_eq!(p.bytes.load(Relaxed), len as u64);
                    // 開き直しに失敗して、順に読む方法になっていないか。
                    let at_once = algo == Algo::Blake3 && len as u64 >= SHARE_FROM && read_mode == ReadMode::Parallel;
                    assert_eq!(p.parallel_bytes.load(Relaxed), if at_once { len as u64 } else { 0 });
                    assert_eq!(p.idle_threads(), 0, "借りたスレッドを返していない");
                }
            }
        }
        // 開いた後に短くなったファイルを、正しい値として返さない。
        fs::write(&path, &all[..10]).unwrap();
        for read_mode in [ReadMode::Serial, ReadMode::Parallel] {
            let p = Progress::new(read_mode);
            let f = File::open(&path).unwrap();
            let r = with_helpers(3, &p, || digest(&f, Path::new(""), 9 * BLOCK as u64, Algo::Blake3, &mut Vec::new(), &p));
            assert!(matches!(r, Err(FileError::Changed)));
            assert_eq!(p.idle_threads(), 0);
        }
        fs::remove_file(&path).unwrap();
    }

    /// ほかのファイルが来たら、手伝いをやめてスレッドを返す。
    #[test]
    fn helpers_leave_when_needed() {
        let path = std::env::temp_dir().join(format!("hashchk-leave-{}", std::process::id()));
        let all = data(24 * BLOCK);
        fs::write(&path, &all).unwrap();
        for algo in [Algo::Blake3, Algo::Sha256] {
            let p = Progress::default();
            let stop = std::sync::atomic::AtomicBool::new(false);
            let got = thread::scope(|s| {
                s.spawn(|| {
                    while !stop.load(Relaxed) {
                        p.give_thread();
                        thread::yield_now();
                        p.use_thread();
                        thread::yield_now();
                    }
                });
                let r = digest(&File::open(&path).unwrap(), &path, all.len() as u64, algo, &mut Vec::new(), &p);
                stop.store(true, Relaxed);
                r
            });
            assert_eq!(got.unwrap().0, whole(algo, &all));
            assert_eq!(p.idle_threads(), 0);
        }
        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn cancel_and_read_errors_stop() {
        let p = Progress::default();
        p.cancel.store(true, Relaxed);
        for algo in [Algo::Blake3, Algo::Sha256] {
            let f = File::open(std::env::current_exe().unwrap()).unwrap();
            let r = with_helpers(4, &p, || digest(&f, Path::new(""), 1 << 30, algo, &mut Vec::new(), &p));
            assert!(matches!(r, Err(FileError::Cancelled)));
        }
        // フォルダは開けても読めない。
        #[cfg(unix)]
        for algo in [Algo::Blake3, Algo::Sha256] {
            let p = Progress::default();
            let f = File::open("/").unwrap();
            let r = with_helpers(4, &p, || digest(&f, Path::new(""), 1 << 30, algo, &mut Vec::new(), &p));
            assert!(matches!(r, Err(FileError::Io(_))));
            assert_eq!(p.idle_threads(), 0);
        }
    }
}
