//! 仕様書「テストと受け入れ基準」を、実行ファイルを動かして確かめる。

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};

struct Dir(PathBuf);

impl Dir {
    fn new() -> Dir {
        static N: AtomicU32 = AtomicU32::new(0);
        let name = format!("t{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed));
        let p = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        Dir(p)
    }
    fn write(&self, rel: &str, data: impl AsRef<[u8]>) -> &Dir {
        let p = self.0.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, data).unwrap();
        self
    }
    fn read(&self, rel: &str) -> String {
        fs::read_to_string(self.0.join(rel)).unwrap()
    }
    fn rm(&self, rel: &str) {
        fs::remove_file(self.0.join(rel)).unwrap();
    }
    fn s(&self) -> &str {
        self.0.to_str().unwrap()
    }
    fn p(&self, rel: &str) -> String {
        self.0.join(rel).to_str().unwrap().into()
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// 終了コード、標準出力、標準エラー出力。
fn run(args: &[&str]) -> (i32, String, String) {
    // HASHCHK_RUNNER に「コマンド 引数... 実行ファイル」を入れると、別のCPUやOS向けの
    // 実行ファイルを、エミュレーターなどで試せる。
    let runner = std::env::var("HASHCHK_RUNNER").unwrap_or_default();
    let mut words = runner.split_whitespace().chain([env!("CARGO_BIN_EXE_hashchk")]);
    let mut cmd = Command::new(words.next().unwrap());
    if !runner.is_empty() {
        cmd.args(runner.split_whitespace().skip(1));
    }
    let o = cmd.args(args).output().unwrap();
    (
        o.status.code().unwrap_or(-1),
        String::from_utf8(o.stdout).unwrap(),
        String::from_utf8(o.stderr).unwrap(),
    )
}

fn code(args: &[&str]) -> i32 {
    run(args).0
}

const ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

fn sample() -> Dir {
    let d = Dir::new();
    d.write("b.txt", "bbb").write("a.txt", "abc").write("旅行/山 😀.jpg", "yama").write("旅行/深/x", "");
    d
}

#[test]
fn save_only_for_one_folder() {
    let d = sample();
    let (c, _, err) = run(&["sum", d.s(), "--save"]);
    assert_eq!(c, 0, "{err}");
    let list = d.read("hashchk.txt");
    let names: Vec<_> = list.lines().skip(1).map(|l| &l[66..]).collect();
    assert_eq!(list.lines().next(), Some("#hashchk:1 sha256"));
    assert_eq!(names, ["a.txt", "b.txt", "旅行/山 😀.jpg", "旅行/深/x"]);
    assert!(list.contains(&format!("{ABC}  a.txt\n")));
    assert!(!list.contains(d.s()), "絶対パスを書かない");

    // ファイル、複数、フォルダを含む名前では保存できない。
    assert_eq!(code(&["sum", &d.p("a.txt"), "--save"]), 3);
    assert_eq!(code(&["sum", &d.p("旅行"), &d.p("a.txt"), "--save"]), 3);
    assert_eq!(code(&["sum", &d.p("旅行"), d.s(), "--save"]), 3);
    for bad in ["../x.txt", "sub/x.txt", "/tmp/x.txt", "..", "a\\b"] {
        assert_eq!(code(&["sum", d.s(), "-o", bad]), 3, "{bad}");
    }
    // 上書きしない。--force があれば上書きする。
    assert_eq!(code(&["sum", d.s(), "--save"]), 3);
    assert_eq!(code(&["sum", d.s(), "--save", "--force", "-a", "blake3"]), 0);
    assert!(d.read("hashchk.txt").starts_with("#hashchk:1 blake3\n"));
    assert_eq!(code(&["check", d.s()]), 0);
    // 一時ファイルを残さない。
    assert!(!d.0.join(".hashchk.txt.hashchk-tmp").exists());
}

#[test]
fn moved_folder_still_checks() {
    let d = sample();
    assert_eq!(code(&["sum", &d.p("旅行"), "-o", "一覧.txt"]), 0);
    fs::rename(d.0.join("旅行"), d.0.join("別名")).unwrap();
    let (c, out, _) = run(&["check", &d.p("別名/一覧.txt")]);
    assert_eq!((c, out.matches("一致").count()), (0, 2), "{out}");
}

#[test]
fn verify_values() {
    let d = sample();
    let f = d.p("a.txt");
    assert_eq!(code(&["verify", &f, ABC]), 0);
    assert_eq!(code(&["verify", &f, &format!(" {} ", ABC.to_uppercase())]), 0);
    assert_eq!(code(&["verify", &f, "900150983cd24fb0d6963f7d28e17f72"]), 0);
    assert_eq!(code(&["verify", &f, "a9993e364706816aba3e25717850c26c9cd0d89d"]), 0);
    let b3 = "6437b3ac38465133ffb63b75273a8db548c558465d79db03fd359c6cd5bd9d85";
    assert_eq!(code(&["verify", &f, b3]), 1);
    assert_eq!(code(&["verify", &f, b3, "-a", "blake3"]), 0);
    assert_eq!(code(&["verify", &f, "1234"]), 3);
    assert_eq!(code(&["verify", &f, ABC, "-a", "md5"]), 3);
    assert_eq!(code(&["verify", &d.p("none"), ABC]), 2);
}

#[test]
fn check_exit_codes() {
    let d = sample();
    assert_eq!(code(&["check", d.s()]), 3, "一覧がない");
    run(&["sum", d.s(), "--save"]);
    assert_eq!(code(&["check", d.s()]), 0);

    // 一覧にないファイル。一覧自身は数えない。
    assert_eq!(code(&["check", d.s(), "--report-extra"]), 0);
    d.write("new.txt", "n");
    assert_eq!(code(&["check", d.s()]), 0);
    let (c, out, _) = run(&["check", d.s(), "--report-extra"]);
    assert_eq!(c, 2);
    assert!(out.contains("new.txt: 一覧にありません") && !out.contains("hashchk.txt"));

    // 消えたファイル。
    d.rm("b.txt");
    assert_eq!(code(&["check", d.s()]), 2);
    assert_eq!(code(&["check", d.s(), "--ignore-missing"]), 0);

    // 読めない行。
    let good = d.read("hashchk.txt");
    d.write("hashchk.txt", format!("{good}こわれた行\n"));
    assert_eq!(code(&["check", d.s(), "--ignore-missing"]), 3);
    assert_eq!(code(&["check", d.s(), "--ignore-missing", "--ignore-invalid"]), 0);
    assert_eq!(code(&["check", d.s()]), 2, "2と3なら2");

    // 1ビットの違い。すべてに当てはまるときは1。
    d.write("a.txt", "abb");
    assert_eq!(code(&["check", d.s()]), 1);

    // 方式の食い違い、空の一覧、全部が存在しない一覧。
    assert_eq!(code(&["check", d.s(), "-a", "blake3"]), 3);
    d.write("empty.txt", "# コメントだけ\n");
    assert_eq!(code(&["check", &d.p("empty.txt")]), 2);
    d.write("gone.txt", format!("{ABC}  nowhere\n"));
    assert_eq!(code(&["check", &d.p("gone.txt"), "--ignore-missing"]), 2);
}

#[test]
fn single_bit_flips_are_found() {
    let d = Dir::new();
    let data: Vec<u8> = (0..300_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8).collect();
    for algo in ["sha256", "sha512", "blake3", "md5", "sha1"] {
        d.write("f", &data);
        assert_eq!(code(&["sum", d.s(), "--save", "--force", "-a", algo]), 0);
        assert_eq!(code(&["check", d.s()]), 0, "{algo}");
        for at in [0, 262_143, 262_144, 299_999] {
            let mut bad = data.clone();
            bad[at] ^= 1;
            d.write("f", &bad);
            assert_eq!(code(&["check", d.s()]), 1, "{algo} {at}");
        }
    }
}

#[test]
fn dangerous_lists_are_refused() {
    let d = sample();
    let outside = Dir::new();
    outside.write("secret", "abc");
    for path in ["/etc/passwd", &format!("../{}/secret", outside.0.file_name().unwrap().to_str().unwrap()), "x/../a.txt"] {
        d.write("l.txt", format!("{ABC}  {path}\n"));
        let (c, out, _) = run(&["check", &d.p("l.txt")]);
        assert_eq!(c, 2, "{path}");
        assert!(out.contains("危険なパス"), "{out}");
    }
}

#[test]
fn utf16_and_versions_are_explained() {
    let d = sample();
    let utf16: Vec<u8> = "\u{feff}abc".encode_utf16().flat_map(u16::to_le_bytes).collect();
    d.write("l.txt", utf16);
    let (c, _, err) = run(&["check", &d.p("l.txt")]);
    assert_eq!(c, 3);
    assert!(err.contains("UTF-16"));
    d.write("l.txt", "#hashchk:2 sha256\n");
    assert_eq!(code(&["check", &d.p("l.txt")]), 3);
}

fn row<'a>(list: &'a str, name: &str) -> Vec<&'a str> {
    list.lines().filter(|l| l.ends_with(&format!("  {name}"))).collect()
}

/// 仕様書「一覧の更新」の表の各行。
#[test]
fn update_table() {
    let d = Dir::new();
    for n in ["keep", "changed", "gone", "back-same", "back-diff", "still-gone", "p1", "p2", "p3"] {
        d.write(n, n);
    }
    assert_eq!(code(&["sum", d.s(), "--save"]), 0);
    let first = d.read("hashchk.txt");
    for n in ["back-same", "back-diff", "still-gone"] {
        d.rm(n);
    }
    let (c, _, err) = run(&["update", d.s()]);
    assert_eq!(c, 0, "{err}");
    let second = d.read("hashchk.txt");
    assert_eq!(second.matches("#hashchk:deleted ").count(), 3);

    d.write("back-same", "back-same").write("back-diff", "other").write("changed", "改変").write("sub/new", "new");
    d.rm("gone");
    // 見るだけ。1バイトも書かない。
    let before = fs::metadata(d.0.join("hashchk.txt")).unwrap().modified().unwrap();
    let (c, out, _) = run(&["update", d.s(), "--dry-run"]);
    assert_eq!(c, 0);
    for s in ["gone: 削除済み", "back-same: 復帰", "back-diff: 復帰", "sub/new: 追加"] {
        assert!(out.contains(s), "{s}\n{out}");
    }
    assert_eq!(d.read("hashchk.txt"), second);

    assert_eq!(code(&["update", d.s()]), 0);
    let third = d.read("hashchk.txt");
    // 既にある行は、中身が変わっていても書き換えない。
    for n in ["keep", "changed", "p1", "p2", "p3"] {
        assert_eq!(row(&third, n), row(&first, n), "{n}");
    }
    assert_eq!(code(&["check", d.s()]), 1, "中身の変化は check で見つかる");
    // 消えたファイルは、元の値と日時を残す。
    let gone = row(&third, "gone");
    assert!(gone.len() == 1 && gone[0].starts_with("#hashchk:deleted 20"));
    assert!(gone[0].contains(&row(&first, "gone")[0][..64]));
    assert_eq!(row(&third, "still-gone"), row(&second, "still-gone"));
    assert_eq!(row(&third, "back-same"), row(&first, "back-same"));
    let diff = row(&third, "back-diff");
    assert!(diff.len() == 2 && diff[0].starts_with('#') && !diff[1].starts_with('#'));
    assert_eq!(row(&third, "sub/new").len(), 1);

    // 変更がなければ書かない。
    std::thread::sleep(std::time::Duration::from_millis(20));
    let stamp = fs::metadata(d.0.join("hashchk.txt")).unwrap().modified().unwrap();
    assert!(stamp >= before);
    assert_eq!(code(&["update", d.s()]), 0);
    assert_eq!(fs::metadata(d.0.join("hashchk.txt")).unwrap().modified().unwrap(), stamp);

    // 記録の消去。ほかの行は変わらない。
    assert_eq!(code(&["prune", d.s(), "--dry-run"]), 0);
    assert_eq!(d.read("hashchk.txt"), third);
    assert_eq!(code(&["prune", d.s()]), 0);
    let want: String = third.lines().filter(|l| !l.starts_with("#hashchk:deleted")).map(|l| format!("{l}\n")).collect();
    assert_eq!(d.read("hashchk.txt"), want);
}

#[test]
fn mass_deletion_is_stopped() {
    let d = Dir::new();
    for i in 0..10 {
        d.write(&format!("f{i}"), "x");
    }
    run(&["sum", d.s(), "--save"]);
    let list = d.read("hashchk.txt");
    // 空のフォルダに一覧だけがある状態。
    let empty = Dir::new();
    empty.write("hashchk.txt", &list);
    assert_eq!(code(&["update", empty.s()]), 4);
    assert_eq!(empty.read("hashchk.txt"), list);
    // ちょうど半分なら続け、半分を超えたら止める。
    (0..5).for_each(|i| d.rm(&format!("f{i}")));
    assert_eq!(code(&["update", d.s(), "--dry-run"]), 0);
    d.rm("f5");
    assert_eq!(code(&["update", d.s()]), 4);
    assert_eq!(d.read("hashchk.txt"), list);
    assert_eq!(code(&["update", d.s(), "--accept-deleted"]), 0);
    assert_eq!(d.read("hashchk.txt").matches("#hashchk:deleted").count(), 6);
    // 残りが全部ある状態。削除済みの記録は失敗に数えない。
    assert_eq!(code(&["check", d.s()]), 0);
}

#[test]
fn update_keeps_foreign_lists_intact() {
    let d = Dir::new();
    d.write("a", "abc").write("b", "b");
    // 宣言のない64桁の一覧は、方式を指定するまで更新しない。
    let plain = format!("# 配布元の説明\n{}  a\n", ABC.to_uppercase());
    d.write("l.txt", &plain);
    assert_eq!(code(&["update", &d.p("l.txt")]), 3);
    assert_eq!(d.read("l.txt"), plain);
    assert_eq!(code(&["update", &d.p("l.txt"), "-a", "sha256"]), 0);
    let l = d.read("l.txt");
    assert!(l.starts_with(&format!("#hashchk:1 sha256\n{plain}")), "{l}");
    assert_eq!(l.lines().count(), 4);
    // BSD形式は、足す行もBSD形式にする。
    d.write("bsd.txt", format!("SHA256 (a) = {ABC}\n"));
    assert_eq!(code(&["update", &d.p("bsd.txt")]), 0);
    assert!(d.read("bsd.txt").contains("\nSHA256 (b) = "));
    assert_eq!(code(&["check", &d.p("bsd.txt")]), 0);
    // 読めない行、混ざった方式、値の違う重複は中止する。
    let md5 = "900150983cd24fb0d6963f7d28e17f72";
    for bad in [
        format!("#hashchk:1 sha256\n{ABC}  a\n???\n"),
        format!("SHA256 (a) = {ABC}\nMD5 (a) = {md5}\n"),
        format!("#hashchk:1 sha256\n{ABC}  a\n{}  a\n", "0".repeat(64)),
    ] {
        d.write("x.txt", &bad);
        assert_eq!(code(&["update", &d.p("x.txt")]), 3, "{bad}");
        assert_eq!(d.read("x.txt"), bad);
    }
}

#[test]
fn no_recurse_limits_the_range() {
    let d = sample();
    assert_eq!(code(&["sum", d.s(), "--save", "--no-recurse"]), 0);
    assert_eq!(d.read("hashchk.txt").lines().count(), 3);
    let (_, out, _) = run(&["update", d.s(), "--no-recurse", "--dry-run"]);
    assert_eq!(out, "");
    let (_, out, _) = run(&["update", d.s(), "--dry-run"]);
    assert_eq!(out.matches(": 追加").count(), 2);
}

#[test]
fn leftover_temp_file_stops_and_nothing_is_lost() {
    let d = sample();
    run(&["sum", d.s(), "--save"]);
    let list = d.read("hashchk.txt");
    d.write("new", "n").write(".hashchk.txt.hashchk-tmp", "残り");
    let (c, _, err) = run(&["update", d.s()]);
    assert_eq!(c, 4);
    assert!(err.contains(".hashchk-tmp"));
    assert_eq!(d.read("hashchk.txt"), list);
    assert_eq!(d.read(".hashchk.txt.hashchk-tmp"), "残り");
    // 一時ファイルは「一覧にないファイル」にも数えない。
    let (_, out, _) = run(&["check", d.s(), "--report-extra"]);
    assert!(!out.contains("hashchk-tmp"));
}

#[test]
fn jobs_do_not_change_the_result() {
    let d = Dir::new();
    for i in 0..300u32 {
        d.write(&format!("d{}/f{i}", i % 7), vec![i as u8; (i * 997 % 5000) as usize]);
    }
    let one = run(&["sum", d.s(), "-j1"]).1;
    assert_eq!(one.lines().count(), 300);
    for j in ["-j2", "-j4", "-j16"] {
        assert_eq!(run(&["sum", d.s(), j]).1, one);
    }
}

/// `--no-recurse` で作った一覧は、照合でも同じ範囲だけを調べられる。
#[test]
fn report_extra_respects_no_recurse() {
    let d = sample();
    assert_eq!(code(&["sum", d.s(), "--save", "--no-recurse"]), 0);
    assert_eq!(code(&["check", d.s(), "--report-extra"]), 2);
    assert_eq!(code(&["check", d.s(), "--report-extra", "--no-recurse"]), 0);
}

/// 読み取り専用の一覧と、ファイルではない保存先は書き換えない。一時ファイルも残さない。
#[test]
fn protected_targets_are_refused() {
    let d = sample();
    run(&["sum", d.s(), "--save"]);
    let list = d.read("hashchk.txt");
    let path = d.0.join("hashchk.txt");
    let mut perm = fs::metadata(&path).unwrap().permissions();
    perm.set_readonly(true);
    fs::set_permissions(&path, perm).unwrap();
    d.write("new", "n");
    assert_eq!(code(&["update", d.s()]), 4);
    assert_eq!(code(&["sum", d.s(), "--save", "--force"]), 4);
    assert_eq!(d.read("hashchk.txt"), list);
    assert_eq!(code(&["sum", d.s(), "-o", "旅行", "--force"]), 3);
    let left = fs::read_dir(&d.0).unwrap().filter(|e| {
        e.as_ref().unwrap().file_name().to_string_lossy().ends_with("hashchk-tmp")
    });
    assert_eq!(left.count(), 0);
}

/// 値の行は、どのOSでも値から始まる。
#[test]
fn direct_files_print_a_plain_value() {
    let d = sample();
    let (_, out, _) = run(&["sum", &d.p("a.txt")]);
    assert!(out.starts_with(&format!("{ABC}  ")), "{out}");
}

/// 直接指定したファイルは並列に計算しても、指定した順に出る。読めないものがあっても続ける。
#[test]
fn direct_files_keep_the_given_order() {
    let d = sample();
    d.write("big", vec![7u8; 9 << 20]);
    let (big, a, gone, sub) = (d.p("big"), d.p("a.txt"), d.p("gone"), d.p("旅行"));
    for algo in ["sha256", "blake3"] {
        let all = |jobs| run(&["sum", "-a", algo, "-j", jobs, &big, &a, &gone, &sub, &a, &big]);
        let (c, out, err) = all("1");
        assert_eq!(c, 2);
        assert!(err.contains("gone"), "{err}");
        let names: Vec<_> = out.lines().map(|l| l.rsplit('/').next().unwrap()).collect();
        assert_eq!((names[0], names[1]), ("big", "a.txt"));
        assert_eq!(names[names.len() - 2..], ["a.txt", "big"]);
        for jobs in ["2", "8", "256"] {
            assert_eq!(all(jobs), (c, out.clone(), err.clone()), "{algo} {jobs}");
        }
        let value = out.split(' ').next().unwrap();
        assert_eq!(code(&["verify", "-a", algo, "-j", "3", &big, value]), 0);
    }
}

/// `--time` は標準エラーにだけ出す。計算結果や一覧には混ざらない。
#[test]
fn time_goes_to_stderr() {
    let d = sample();
    let (_, plain, _) = run(&["sum", d.s()]);
    let (c, out, err) = run(&["sum", d.s(), "--time"]);
    assert_eq!((c, out), (0, plain));
    assert!(err.contains("計測: ") && err.contains("秒"), "{err}");
    let (file, list) = (d.p("a.txt"), d.0.join("hashchk.txt"));
    for args in [
        &["verify", &file, ABC, "--time"][..],
        &["sum", d.s(), "--save", "--time"],
        &["check", d.s(), "--time"],
        &["update", d.s(), "--time"],
    ] {
        let (c, out, err) = run(args);
        assert_eq!(c, 0, "{args:?}");
        assert!(!out.contains("計測") && err.contains("計測: "), "{args:?} {err}");
    }
    assert!(!fs::read_to_string(list).unwrap().contains("計測"));
    let (_, _, err) = run(&["sum", d.s()]);
    assert!(!err.contains("計測"));
    assert_eq!(code(&["prune", d.s(), "--time"]), 3);
}

/// 読み方を変えても、値は変わらない。途中で終わる大きさと、ちょうどの大きさを試す。
#[test]
fn read_modes_give_the_same_value() {
    let d = Dir::new();
    let data: Vec<u8> = (0..(9 << 20) + 4097u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8).collect();
    for len in [data.len(), 9 << 20, (9 << 20) + 4096, (9 << 20) - 1] {
        d.write("f", &data[..len]);
        let sum = |mode, jobs| run(&["sum", &d.p("f"), "-a", "blake3", "--read", mode, "-j", jobs]);
        let want = sum("serial", "1");
        assert_eq!(want.0, 0);
        for mode in ["auto", "serial", "parallel"] {
            for jobs in ["1", "4", "8"] {
                assert_eq!(sum(mode, jobs), want, "{len} {mode} {jobs}");
            }
        }
    }
    assert_eq!(code(&["sum", &d.p("f"), "--read", "fast"]), 3);
    assert_eq!(code(&["sum", &d.p("f"), "--read", "direct"]), 3);
    let (c, out, _) = run(&["info", d.s()]);
    assert!(c == 0 && out.contains("SSD"), "{out}");
    assert_eq!(code(&["info", &d.p("gone")]), 3);
    assert_eq!(code(&["info", "--read", "auto"]), 3);
}

/// 複数のフォルダに、それぞれの一覧を保存し、一覧ごとに照合、更新、消去ができる。
#[test]
fn several_folders_keep_their_own_lists() {
    let (a, b, c) = (sample(), sample(), sample());
    b.write("only-b", "b");
    let three = [a.s(), b.s(), c.s()];
    let with = |head: &[&str], tail: &[&str]| run(&[head, &three, tail].concat());
    assert_eq!(with(&["sum"], &["--save"]).0, 0);
    // 1つずつ保存したものと同じ内容で、互いのファイルは混ざらない。
    let lists: Vec<_> = [&a, &b, &c].map(|d| d.read("hashchk.txt")).into();
    for (d, list) in [&a, &b, &c].iter().zip(&lists) {
        assert_eq!(code(&["sum", d.s(), "--save", "--force"]), 0);
        assert_eq!(d.read("hashchk.txt"), *list);
    }
    assert!(lists[1].contains("  only-b\n") && lists[0] == lists[2] && !lists[0].contains("only-b"));
    let (code_all, out, err) = with(&["check"], &[]);
    assert_eq!(code_all, 0, "{err}");
    assert!(out.contains("only-b: 一致"));
    assert_eq!(err.matches("不一致 0件").count(), 3);

    // それぞれの変化は、それぞれの一覧だけに書く。
    a.write("new-a", "a");
    fs::remove_file(b.0.join("only-b")).unwrap();
    assert_eq!(with(&["update"], &["--dry-run"]).0, 0);
    assert_eq!(a.read("hashchk.txt"), lists[0]);
    assert_eq!(with(&["update"], &[]).0, 0);
    assert!(a.read("hashchk.txt").contains("  new-a\n") && !b.read("hashchk.txt").contains("new-a"));
    assert!(b.read("hashchk.txt").contains("#hashchk:deleted"));
    assert_eq!(c.read("hashchk.txt"), lists[2]);
    assert_eq!(with(&["prune"], &[]).0, 0);
    assert!(!b.read("hashchk.txt").contains("only-b"));

    // 1つの一覧に問題があっても、残りは処理する。終了コードは最も小さい番号。
    b.write("hashchk.txt", "こわれた行\n");
    a.write("new-2", "2");
    let (code_all, _, err) = with(&["update"], &[]);
    assert_eq!(code_all, 3, "{err}");
    assert!(a.read("hashchk.txt").contains("  new-2\n"));
    c.write("a.txt", "changed");
    assert_eq!(with(&["check"], &[]).0, 1);
    assert_eq!(code(&["check", a.s(), &a.p("ない"), c.s()]), 1);
}

/// 保存できない組み合わせでは、どのフォルダにも書かない。
#[test]
fn several_folders_are_checked_before_saving() {
    let (a, b) = (sample(), sample());
    b.write("hashchk.txt", "大事");
    let none = |d: &Dir| {
        let names = fs::read_dir(&d.0).unwrap().map(|e| e.unwrap().file_name());
        !names.into_iter().any(|n| n.to_string_lossy().contains("hashchk"))
    };
    assert_eq!(code(&["sum", a.s(), b.s(), "--save"]), 3);
    assert_eq!(b.read("hashchk.txt"), "大事");
    for other in [a.p("旅行"), a.p("a.txt"), a.s().to_string(), format!("{}/.", a.s())] {
        assert_eq!(code(&["sum", a.s(), &other, "--save"]), 3, "{other}");
        assert_eq!(code(&["sum", &other, a.s(), "--save"]), 3, "{other}");
    }
    assert!(none(&a));
    // サブフォルダを対象にしなければ、内側のフォルダにも別の一覧を作れる。
    assert_eq!(code(&["sum", a.s(), &a.p("旅行"), "--save", "--no-recurse"]), 0);
}

#[test]
fn redundant_path_parts_are_the_same_file() {
    let d = Dir::new();
    d.write("s/a", "abc");
    d.write("l.txt", format!("#hashchk:1 sha256\n{ABC}  ./s//a\n"));
    let (_, out, _) = run(&["update", &d.p("l.txt"), "--dry-run"]);
    assert_eq!(out, "");
}

#[cfg(unix)]
mod unix {
    use super::*;
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{symlink, PermissionsExt};

    fn tool(name: &str, dir: &Dir, args: &[&str]) -> Option<(bool, String)> {
        let o = Command::new(name).args(args).current_dir(&dir.0).output().ok()?;
        Some((o.status.success(), String::from_utf8(o.stdout).unwrap()))
    }

    /// GNU の標準コマンドと、双方向に照合できる。
    #[test]
    fn gnu_tools_agree() {
        let d = sample();
        d.write("nl\nname", "1").write("back\\slash", "2").write("cr\rname", "3").write("*star", "4").write("#hash", "5");
        for i in 0..9 {
            d.write(&format!("del{i}"), "x");
        }
        for (algo, cmd) in [("sha256", "sha256sum"), ("sha512", "sha512sum"), ("md5", "md5sum"), ("sha1", "sha1sum")] {
            assert_eq!(code(&["sum", d.s(), "--save", "--force", "-a", algo]), 0);
            // 削除済みの記録を含む一覧にする。
            d.rm("del0");
            assert_eq!(code(&["update", d.s()]), 0);
            d.write("del0", "x");
            let Some((ok, _)) = tool(cmd, &d, &["-c", "--strict", "--quiet", "hashchk.txt"]) else { return };
            assert!(ok, "{cmd} がこちらの一覧を読める");
            for extra in [&["--tag"][..], &["-b"], &[]] {
                let mut args = extra.to_vec();
                args.extend(["a.txt", "nl\nname", "back\\slash", "cr\rname", "*star", "#hash", "旅行/山 😀.jpg"]);
                let (_, text) = tool(cmd, &d, &args).unwrap();
                d.write("theirs.txt", &text);
                let (c, out, _) = run(&["check", &d.p("theirs.txt")]);
                assert_eq!((c, out.lines().count()), (0, 7), "{cmd} {extra:?}\n{out}");
            }
            d.rm("theirs.txt");
        }
    }

    #[test]
    fn links_pipes_and_odd_names() {
        let d = sample();
        symlink(&d.0, d.0.join("旅行/loop")).unwrap();
        symlink("/etc/passwd", d.0.join("link")).unwrap();
        assert!(Command::new("mkfifo").arg(d.0.join("pipe")).status().unwrap().success());
        let (c, out, err) = run(&["sum", d.s()]);
        assert_eq!((c, out.lines().count()), (0, 4), "{err}");
        assert!(err.contains("リンクを2件") && err.contains("特殊なものを1件"), "{err}");
        // 直接指定したパイプは止まらずに報告し、直接指定したリンクはたどる。
        assert_eq!(code(&["sum", &d.p("pipe")]), 2);
        assert_eq!(code(&["sum", &d.p("link")]), 0);
        // 一覧に書かれたリンクとパイプは開かない。
        d.write("l.txt", format!("{ABC}  link\n{ABC}  pipe\n{ABC}  旅行/loop/a.txt\n{ABC}  旅行\n{ABC}  a.txt/x\n"));
        let (c, out, _) = run(&["check", &d.p("l.txt")]);
        assert_eq!((c, out.matches("確認できません").count()), (2, 5), "{out}");

        // UTF-8で表せない名前は、一覧に書かずに報告する。
        fs::write(d.0.join(OsStr::from_bytes(b"bad\xff")), "x").unwrap();
        let (c, _, err) = run(&["sum", d.s(), "--save"]);
        assert_eq!(c, 2);
        assert!(err.contains("UTF-8"), "{err}");
        assert_eq!(d.read("hashchk.txt").lines().count(), 6);
    }

    /// 改行を含む名前で、結果の行を偽装できない。
    #[test]
    fn names_cannot_forge_output() {
        let d = Dir::new();
        d.write("x: 一致\ny", "abc");
        d.write("l.txt", format!("\\{}  x: 一致\\ny\n", "0".repeat(64)));
        let (c, out, _) = run(&["check", &d.p("l.txt")]);
        assert_eq!((c, out.lines().count()), (1, 1), "{out}");
    }

    #[test]
    fn list_permissions_and_links_are_kept() {
        let d = sample();
        let real = Dir::new();
        run(&["sum", d.s(), "--save"]);
        fs::rename(d.0.join("hashchk.txt"), real.0.join("real.txt")).unwrap();
        symlink(real.0.join("real.txt"), d.0.join("hashchk.txt")).unwrap();
        fs::set_permissions(real.0.join("real.txt"), fs::Permissions::from_mode(0o640)).unwrap();
        d.write("new", "n");
        let (c, _, err) = run(&["update", d.s()]);
        assert_eq!(c, 0, "{err}");
        assert!(fs::symlink_metadata(d.0.join("hashchk.txt")).unwrap().is_symlink());
        assert!(real.read("real.txt").contains("  new\n"));
        assert_eq!(fs::metadata(real.0.join("real.txt")).unwrap().permissions().mode() & 0o777, 0o640);
    }

    /// Ctrl+C で止めても、一時ファイルを残さず、元の一覧も変えない。
    #[test]
    fn interrupt_cleans_up() {
        for command in [&["sum", "--save", "--force"][..], &["update"], &["check"]] {
            let d = Dir::new();
            d.write("hashchk.txt", format!("#hashchk:1 sha256\n{ABC}  big\n"));
            let name = if command[0] == "update" { "new-big" } else { "big" };
            d.write("big", "abc");
            fs::File::create(d.0.join(name)).unwrap().set_len(200 << 30).unwrap();
            let before = d.read("hashchk.txt");
            let runner = std::env::var("HASHCHK_RUNNER").unwrap_or_default();
            let mut words = runner.split_whitespace().chain([env!("CARGO_BIN_EXE_hashchk")]);
            let mut cmd = Command::new(words.next().unwrap());
            if !runner.is_empty() {
                cmd.args(runner.split_whitespace().skip(1));
            }
            let mut child = cmd.args(command).arg(d.s()).spawn().unwrap();
            std::thread::sleep(std::time::Duration::from_millis(700));
            Command::new("kill").args(["-INT", &child.id().to_string()]).status().unwrap();
            assert_eq!(child.wait().unwrap().code(), Some(4), "{command:?}");
            assert_eq!(d.read("hashchk.txt"), before);
            assert!(!d.0.join(".hashchk.txt.hashchk-tmp").exists(), "{command:?}");
        }
    }

    #[test]
    fn unprintable_direct_names_are_reported() {
        let d = Dir::new();
        let p = d.0.join(OsStr::from_bytes(b"bad\xff"));
        fs::write(&p, "x").unwrap();
        let o = Command::new(env!("CARGO_BIN_EXE_hashchk")).arg("sum").arg(&p).output().unwrap();
        assert_eq!((o.status.code(), o.stdout.len()), (Some(2), 0));
    }

    /// 結果を書き出せないときは、そこで止める。一覧も変えない。
    #[test]
    fn a_full_output_stops_everything() {
        let (a, b) = (sample(), sample());
        assert_eq!(code(&["sum", a.s(), b.s(), "--save"]), 0);
        a.write("new", "n");
        b.write("new", "n");
        let lists = (a.read("hashchk.txt"), b.read("hashchk.txt"));
        for command in ["check", "update"] {
            let full = fs::OpenOptions::new().write(true).open("/dev/full").unwrap();
            let o = Command::new(env!("CARGO_BIN_EXE_hashchk")).args([command, a.s(), b.s()]).stdout(full).output();
            let o = o.unwrap();
            assert_eq!(o.status.code(), Some(3));
            assert_eq!(String::from_utf8_lossy(&o.stderr).matches("エラー").count(), 1, "{command}");
        }
        assert_eq!((a.read("hashchk.txt"), b.read("hashchk.txt")), lists);
    }
}
