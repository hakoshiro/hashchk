//! 複数のファイルを同時に処理し、結果を元の順番で返す。

use crate::hash::Progress;
use crate::platform;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{mpsc, Mutex};
use std::thread;

/// 待ち行列の上限。順番待ちの結果も含む。
const WINDOW: usize = 64;

/// 使うスレッドの数を決める。`jobs` が0なら、`path` のあるドライブに合わせる。
pub fn resolve_jobs(jobs: usize, path: &Path) -> usize {
    match jobs {
        0 => auto_jobs(platform::is_ssd(path)),
        n => n,
    }
}

/// 既定のスレッド数。SSD は、同時に読むほど速くなる。
pub fn auto_jobs(ssd: bool) -> usize {
    let limit = if ssd { 8 } else { 4 };
    thread::available_parallelism().map_or(1, |n| n.get()).min(limit)
}

/// 1つの計算を行う。大きなファイルなら、合わせて `threads` 個までのスレッドで手分けする。
pub fn with_helpers<R>(threads: usize, progress: &Progress, work: impl FnOnce() -> R) -> R {
    (1..threads).for_each(|_| progress.give_thread());
    let r = work();
    (1..threads).for_each(|_| progress.use_thread());
    r
}

/// `jobs` の各要素を `work` で処理し、同じ順番で `sink` に渡す。
///
/// `jobs` と `sink` は呼び出し元のスレッドで動く。
/// 仕事のないスレッドは、ほかのスレッドが計算中の大きなファイルを手伝う。
/// 中止の指示があれば新しい要素を取り出さず、処理中のものを待って終わる。
pub fn run_ordered<J: Send, R: Send>(
    mut jobs: impl Iterator<Item = J>,
    threads: usize,
    progress: &Progress,
    work: impl Fn(J, &mut Vec<u8>) -> R + Sync,
    mut sink: impl FnMut(R),
) {
    if threads <= 1 {
        let mut buf = Vec::new();
        while !progress.cancelled() {
            let Some(j) = jobs.next() else { break };
            sink(work(j, &mut buf));
        }
        return;
    }
    let (job_tx, job_rx) = mpsc::channel::<(u64, J)>();
    let (res_tx, res_rx) = mpsc::channel::<(u64, R)>();
    let job_rx = Mutex::new(job_rx);
    thread::scope(|s| {
        let mut workers = Vec::with_capacity(threads);
        for _ in 0..threads {
            let res_tx = res_tx.clone();
            let (job_rx, work) = (&job_rx, &work);
            workers.push(s.spawn(move || {
                let mut buf = Vec::new();
                loop {
                    let ready = job_rx.try_lock().ok().and_then(|rx| rx.try_recv().ok());
                    let got = match ready {
                        Some(job) => Ok(job),
                        None => {
                            progress.give_thread();
                            let got = job_rx.lock().unwrap_or_else(|e| e.into_inner()).recv();
                            progress.use_thread();
                            got
                        }
                    };
                    let Ok((i, j)) = got else { break };
                    if res_tx.send((i, work(j, &mut buf))).is_err() {
                        break;
                    }
                }
            }));
        }
        drop(res_tx);
        let mut waiting = BTreeMap::new();
        let (mut sent, mut done) = (0u64, 0u64);
        let mut exhausted = false;
        loop {
            while !exhausted && ((sent - done) as usize) < WINDOW {
                match (!progress.cancelled()).then(|| jobs.next()).flatten() {
                    Some(j) => {
                        if job_tx.send((sent, j)).is_err() {
                            exhausted = true;
                        } else {
                            sent += 1;
                        }
                    }
                    None => exhausted = true,
                }
            }
            if done == sent {
                break;
            }
            let Ok((i, r)) = res_rx.recv() else { break };
            waiting.insert(i, r);
            while let Some(r) = waiting.remove(&done) {
                done += 1;
                sink(r);
            }
        }
        drop(job_tx);
        // OSのスレッドが完全に終わるまで待つ。scope だけでは、終了処理の途中で戻ることがある。
        for w in workers {
            if let Err(panic) = w.join() {
                std::panic::resume_unwind(panic);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering::Relaxed;

    #[test]
    fn order_is_kept() {
        for threads in [1, 2, 8] {
            let mut got = vec![];
            let work = |n: u64, _: &mut Vec<u8>| {
                if n.is_multiple_of(7) {
                    thread::sleep(std::time::Duration::from_micros(300));
                }
                n
            };
            run_ordered(0..1000, threads, &Progress::default(), work, |r| got.push(r));
            assert!(got.iter().copied().eq(0..1000), "{threads}");
        }
    }

    #[test]
    fn cancel_stops_early() {
        for threads in [1, 4] {
            let p = Progress::default();
            let mut n = 0;
            run_ordered(0.., threads, &p, |x: u64, _| x, |_| {
                n += 1;
                p.cancel.store(true, Relaxed);
            });
            assert!((1..=WINDOW).contains(&n));
        }
    }
}
