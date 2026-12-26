//! OS ごとの違いを吸収する。`unsafe` を使うのはこのモジュールだけ。
#![allow(unsafe_code)]

use std::fs::{File, Metadata, OpenOptions};
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

/// Ctrl+C などで止めるよう指示されたか。`catch_interrupt` を呼んでいなければ常に `false`。
pub fn interrupted() -> bool {
    INTERRUPTED.load(SeqCst)
}

/// Ctrl+C などを受け取り、一時ファイルを片付けてから終われるようにする。
/// 2回目は、OSの通常の動作（すぐに終了）に任せる。
#[cfg(target_os = "linux")]
pub fn catch_interrupt() {
    extern "C" {
        fn signal(number: i32, handler: usize) -> usize;
    }
    const SIG_DFL: usize = 0;
    const SIG_IGN: usize = 1;
    extern "C" fn on_signal(number: i32) {
        INTERRUPTED.store(true, SeqCst);
        // SAFETY: signal は、シグナルの処理中に呼んでよい関数の1つ。
        unsafe {
            signal(number, SIG_DFL);
        }
    }
    let handler = on_signal as extern "C" fn(i32) as usize;
    // SIGHUP、SIGINT、SIGTERM
    for number in [1, 2, 15] {
        // SAFETY: 渡す関数は、アトミック変数への書込みと signal の呼び出しだけを行う。
        unsafe {
            // nohup などで無視する設定になっていたら、元に戻す。
            if signal(number, handler) == SIG_IGN {
                signal(number, SIG_IGN);
            }
        }
    }
}

#[cfg(windows)]
pub fn catch_interrupt() {
    type Handler = unsafe extern "system" fn(u32) -> i32;
    #[link(name = "kernel32")]
    extern "system" {
        fn SetConsoleCtrlHandler(handler: Option<Handler>, add: i32) -> i32;
    }
    unsafe extern "system" fn on_event(kind: u32) -> i32 {
        if INTERRUPTED.swap(true, SeqCst) {
            return 0;
        }
        const CTRL_CLOSE_EVENT: u32 = 2;
        if kind >= CTRL_CLOSE_EVENT {
            // 画面を閉じたときは、戻るとすぐに終了させられる。片付ける時間を取る。
            std::thread::sleep(std::time::Duration::from_secs(4));
        }
        1
    }
    // SAFETY: 渡す関数は、プログラムが終わるまで有効で、アトミック変数だけを書き換える。
    unsafe {
        SetConsoleCtrlHandler(Some(on_event), 1);
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
pub fn catch_interrupt() {}

/// 読み取り用に開く。書込みを起こさず、名前付きパイプでも止まらない開き方をする。
#[cfg(target_os = "linux")]
pub fn open_for_read(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    // Linux の amd64 と ARM64 で共通の値。
    const O_NONBLOCK: i32 = 0o4000;
    const O_NOATIME: i32 = 0o1000000;
    let open = |flags| OpenOptions::new().read(true).custom_flags(flags).open(path);
    match open(O_NONBLOCK | O_NOATIME) {
        // 所有者でないファイルでは O_NOATIME を使えないため、通常の方法で開き直す。
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => open(O_NONBLOCK),
        r => r,
    }
}

#[cfg(windows)]
pub fn open_for_read(path: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_FLAG_SEQUENTIAL_SCAN: u32 = 0x0800_0000;
    OpenOptions::new().read(true).custom_flags(FILE_FLAG_SEQUENTIAL_SCAN).open(path)
}

#[cfg(not(any(target_os = "linux", windows)))]
pub fn open_for_read(path: &Path) -> io::Result<File> {
    OpenOptions::new().read(true).open(path)
}

/// 開いてあるファイルを、もう1つ別に開く。複数のスレッドが同時に読むために使う。
///
/// パスではなく開いたファイルから開き直すので、途中で差し替えられた別のファイルは開かない。
#[cfg(target_os = "linux")]
pub fn reopen(file: &File) -> io::Result<File> {
    use std::os::fd::AsRawFd;
    open_for_read(format!("/proc/self/fd/{}", file.as_raw_fd()).as_ref())
}

#[cfg(windows)]
pub fn reopen(file: &File) -> io::Result<File> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, RawHandle};
    #[link(name = "kernel32")]
    extern "system" {
        fn ReOpenFile(file: RawHandle, access: u32, share: u32, flags: u32) -> RawHandle;
    }
    const GENERIC_READ: u32 = 0x8000_0000;
    const FILE_SHARE_ALL: u32 = 7;
    const FILE_FLAG_SEQUENTIAL_SCAN: u32 = 0x0800_0000;
    // SAFETY: `file` のハンドルは呼び出しの間ずっと有効。戻り値が -1 でなければ、
    // 新しく作られた、ほかの誰も持っていないハンドルである。
    unsafe {
        let handle = ReOpenFile(file.as_raw_handle(), GENERIC_READ, FILE_SHARE_ALL, FILE_FLAG_SEQUENTIAL_SCAN);
        if handle as isize == -1 {
            return Err(io::Error::last_os_error());
        }
        Ok(File::from_raw_handle(handle))
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
pub fn reopen(_file: &File) -> io::Result<File> {
    Err(io::ErrorKind::Unsupported.into())
}

/// ファイルやフォルダが SSD にあるか。はっきりしなければ `false`。
pub fn is_ssd(path: &Path) -> bool {
    ssd(path).unwrap_or(false)
}

#[cfg(target_os = "linux")]
fn ssd(path: &Path) -> Option<bool> {
    use std::os::linux::fs::MetadataExt;
    let dev = std::fs::metadata(path).ok()?.st_dev();
    // glibc の major()、minor() と同じ計算。
    let major = (dev >> 8 & 0xfff) | (dev >> 32 & !0xfff);
    let minor = (dev & 0xff) | (dev >> 12 & 0xffff_ff00);
    linux_ssd(Path::new("/sys/dev/block"), major, minor)
}

#[cfg(target_os = "linux")]
fn linux_ssd(devices: &Path, major: u64, minor: u64) -> Option<bool> {
    let device = std::fs::canonicalize(devices.join(format!("{major}:{minor}"))).ok()?;
    // SDカードとeMMCは「回転しない」と報告するが、同時に読んで速くなるかは確かめていない。
    if device.to_str()?.contains("/mmcblk") {
        return Some(false);
    }
    // 区画には queue がなく、その親（ドライブ全体）にある。
    let read = |dir: &Path| std::fs::read_to_string(dir.join("queue/rotational")).ok();
    let rotational = read(&device).or_else(|| read(device.parent()?))?;
    Some(rotational.trim() == "0")
}

/// ドライブに「頭の移動に時間がかかるか」を尋ねる。管理者権限はいらない。
#[cfg(windows)]
fn ssd(path: &Path) -> Option<bool> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::{AsRawHandle, RawHandle};
    #[link(name = "kernel32")]
    extern "system" {
        fn GetFinalPathNameByHandleW(file: RawHandle, name: *mut u16, len: u32, flags: u32) -> u32;
        fn DeviceIoControl(
            device: RawHandle,
            code: u32,
            input: *const [u32; 3],
            input_len: u32,
            output: *mut [u32; 3],
            output_len: u32,
            written: *mut u32,
            overlapped: *mut u8,
        ) -> i32;
    }
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const VOLUME_NAME_GUID: u32 = 1;
    const IOCTL_STORAGE_QUERY_PROPERTY: u32 = 0x002d_1400;
    const STORAGE_DEVICE_SEEK_PENALTY_PROPERTY: u32 = 7;
    // 中身は読まないので、権限を求めずに開く。フォルダも開ける。
    let open = |p: &Path| {
        OpenOptions::new().access_mode(0).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(p).ok()
    };
    let file = open(path)?;
    let mut name = vec![0u16; 32 * 1024];
    // SAFETY: `name` は渡した長さだけ書き込める。ハンドルは `file` が開いている間だけ使う。
    let len = unsafe {
        GetFinalPathNameByHandleW(file.as_raw_handle(), name.as_mut_ptr(), name.len() as u32, VOLUME_NAME_GUID)
    };
    // `\\?\Volume{...}\フォルダ\名前` から、ドライブの部分だけを取り出す。
    let name = String::from_utf16_lossy(name.get(..len as usize)?);
    let volume = open(Path::new(&name[..name.find('}')? + 1]))?;
    // STORAGE_PROPERTY_QUERY と DEVICE_SEEK_PENALTY_DESCRIPTOR。どちらも12バイト。
    let query = [STORAGE_DEVICE_SEEK_PENALTY_PROPERTY, 0, 0];
    let mut answer = [0u32; 3];
    let mut written = 0;
    // SAFETY: どのポインターも、渡した長さの有効なメモリを指し、呼び出しの間だけ使われる。
    let ok = unsafe {
        DeviceIoControl(
            volume.as_raw_handle(),
            IOCTL_STORAGE_QUERY_PROPERTY,
            &query,
            12,
            &mut answer,
            12,
            &mut written,
            std::ptr::null_mut(),
        )
    };
    // 3つ目の先頭の1バイトが IncursSeekPenalty。
    (ok != 0 && written >= 9).then_some(answer[2] & 0xff == 0)
}

#[cfg(not(any(target_os = "linux", windows)))]
fn ssd(_path: &Path) -> Option<bool> {
    None
}

/// 位置を指定して読む。
pub fn read_at(file: &File, buf: &mut [u8], offset: u64) -> io::Result<usize> {
    #[cfg(unix)]
    return std::os::unix::fs::FileExt::read_at(file, buf, offset);
    #[cfg(windows)]
    return std::os::windows::fs::FileExt::seek_read(file, buf, offset);
}

/// 先頭から順に読むことを OS に伝える。失敗しても結果には影響しない。
#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
pub fn advise_sequential(file: &File) {
    use std::os::fd::AsRawFd;
    extern "C" {
        fn posix_fadvise(fd: i32, offset: i64, len: i64, advice: i32) -> i32;
    }
    const POSIX_FADV_SEQUENTIAL: i32 = 2;
    // SAFETY: fd は `file` が開いている間だけ使う。引数は値渡しで、メモリを渡さない。
    unsafe {
        posix_fadvise(file.as_raw_fd(), 0, 0, POSIX_FADV_SEQUENTIAL);
    }
}

#[cfg(not(all(target_os = "linux", target_pointer_width = "64")))]
pub fn advise_sequential(_file: &File) {}

/// 読むとダウンロードが起きるファイルか。
#[cfg(windows)]
pub fn is_cloud_only(meta: &Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_OFFLINE: u32 = 0x1000;
    const FILE_ATTRIBUTE_RECALL_ON_OPEN: u32 = 0x0004_0000;
    const FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;
    meta.file_attributes()
        & (FILE_ATTRIBUTE_OFFLINE
            | FILE_ATTRIBUTE_RECALL_ON_OPEN
            | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS)
        != 0
}

#[cfg(not(windows))]
pub fn is_cloud_only(_meta: &Metadata) -> bool {
    false
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn linux_drive_kinds() {
        let root = std::env::temp_dir().join(format!("hashchk-sys-{}", std::process::id()));
        let links = root.join("dev");
        fs::create_dir_all(&links).unwrap();
        for (i, (disk, part, rotational)) in
            [("nvme0n1", "nvme0n1p2", "0\n"), ("sda", "sda1", "1\n"), ("mmcblk0", "mmcblk0p1", "0\n")].iter().enumerate()
        {
            let dir = root.join("block").join(disk);
            fs::create_dir_all(dir.join(part)).unwrap();
            fs::create_dir_all(dir.join("queue")).unwrap();
            fs::write(dir.join("queue/rotational"), rotational).unwrap();
            std::os::unix::fs::symlink(&dir, links.join(format!("{i}:0"))).unwrap();
            std::os::unix::fs::symlink(dir.join(part), links.join(format!("{i}:1"))).unwrap();
        }
        for minor in [0, 1] {
            assert_eq!(linux_ssd(&links, 0, minor), Some(true));
            assert_eq!(linux_ssd(&links, 1, minor), Some(false));
            assert_eq!(linux_ssd(&links, 2, minor), Some(false));
        }
        assert_eq!(linux_ssd(&links, 9, 9), None);
        fs::remove_dir_all(&root).unwrap();
        assert!(!is_ssd(Path::new("/proc")));
        assert!(!is_ssd(Path::new("/存在しない")));
    }
}
