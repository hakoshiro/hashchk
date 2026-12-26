#![forbid(unsafe_code)]
// Windowsで、GUIと一緒に黒い画面を出さない。
#![cfg_attr(windows, windows_subsystem = "windows")]

mod dropped;
mod settings;
mod worker;

use fltk::{
    app, button, dialog, draw,
    enums::{Align, Color, Event, Font, FrameType, Shortcut},
    frame, group, input, menu, misc, output,
    prelude::*,
    table, window,
};
use hashchk_core::hash::{Algo, Progress};
use hashchk_core::time::{measured, size};
use hashchk_core::{check, path, sum, update, Error, DEFAULT_LIST_NAME};
use settings::Settings;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};
use worker::{Job, Msg, Outcome, Planned, Row, Status, DIRECT};

const TITLE: &str = "hashchk - ファイルハッシュ確認";
const WEAK: &str = "MD5とSHA-1では改ざんを確認できません";
/// 進み具合の更新の間隔。
const TICK: f64 = 0.1;

const ACCENT: Color = Color::from_rgb(36, 104, 196);
const GOOD: Color = Color::from_rgb(10, 110, 40);
const BAD: Color = Color::from_rgb(190, 20, 30);
const QUIET: Color = Color::from_rgb(90, 90, 90);

struct Running {
    rx: Receiver<Msg>,
    progress: Arc<Progress>,
    /// 計算するファイル数。わからなければ 0。
    total: u64,
    started: Instant,
}

/// 保存できる計算結果の条件。計算した後に画面の設定を変えても、影響を受けないように覚えておく。
#[derive(Clone, Copy, PartialEq)]
struct Savable {
    algo: Algo,
    recurse: bool,
}

struct State {
    targets: Vec<PathBuf>,
    rows: Vec<Row>,
    /// 行の `group` が指すフォルダ。表の名前は、ここからの相対パスになっている。
    folders: Vec<PathBuf>,
    /// 表に出すフォルダの名前。1つのフォルダだけを扱っているときは空。
    labels: Vec<String>,
    savable: Option<Savable>,
    /// 最後に始めた計算で、サブフォルダを含めたか。
    recursed: bool,
    /// 開いている一覧。
    lists: Vec<PathBuf>,
    running: Option<Running>,
    closing: bool,
    /// 詳細設定の値。`algo` は画面の「方式」が持つので、終了時にだけ写す。
    settings: Settings,
}

impl State {
    fn set_folders(&mut self, folders: Vec<PathBuf>) {
        // 一覧をいくつか開いているときは、対象が1つに絞られても名前を付ける。
        self.labels = if folders.len() > 1 || self.lists.len() > 1 { labels(&folders) } else { vec![] };
        self.folders = folders;
    }

    fn folder(&self, row: &Row) -> Option<&PathBuf> {
        self.folders.get(row.group as usize)
    }

    /// 表に出す名前。複数のフォルダを扱うときは、フォルダの名前を付ける。
    fn shown_name(&self, row: &Row) -> String {
        match self.labels.get(row.group as usize) {
            Some(label) => visible(&format!("{label}/{}", row.name)),
            None => visible(&row.name),
        }
    }

    fn add_list(&mut self, list: PathBuf) {
        if !self.lists.contains(&list) {
            self.lists.push(list);
        }
    }
}

/// フォルダの短い名前。同じ名前があれば、区別できるようにパスで示す。
fn labels(folders: &[PathBuf]) -> Vec<String> {
    let short = |p: &PathBuf| p.file_name().map(|n| n.to_string_lossy().into_owned());
    let names: Vec<_> = folders.iter().map(short).collect();
    folders
        .iter()
        .zip(&names)
        .map(|(p, n)| match n {
            Some(n) if names.iter().filter(|m| m.as_ref() == Some(n)).count() == 1 => n.clone(),
            _ => p.display().to_string(),
        })
        .collect()
}

/// 一覧のあるフォルダ。
fn folder_of(list: &Path) -> PathBuf {
    list.parent().map(Path::to_path_buf).unwrap_or_default()
}

/// 確認の文に付ける、一覧ごとの内訳。多いときは途中で省く。`many` は複数の一覧を開いていること。
fn breakdown(items: &[(PathBuf, String)], many: bool) -> String {
    const MAX: usize = 8;
    if !many {
        return String::new();
    }
    let names = labels(&items.iter().map(|(p, _)| p.clone()).collect::<Vec<_>>());
    let mut s = String::from("\n");
    for (name, (_, text)) in names.iter().zip(items).take(MAX) {
        s += &format!("\n{}: {text}", visible(name));
    }
    if items.len() > MAX {
        s += &format!("\nほか {}件", items.len() - MAX);
    }
    s
}

#[derive(Clone)]
struct Ui {
    st: Rc<RefCell<State>>,
    win: window::DoubleWindow,
    table: table::TableRow,
    algo: menu::Choice,
    recurse: button::CheckButton,
    bar: misc::Progress,
    status: frame::Frame,
    expected: input::Input,
    list_name: output::Output,
    /// 計算中に使えなくするボタン。
    idle_only: Vec<button::Button>,
    needs_list: Vec<button::Button>,
    stop: button::Button,
    save: button::Button,
}

fn main() {
    // FLTKは既定で設定ファイルを作る。書込みをなくすため、読み書きとも止める。
    app::prefs::Preferences::set_file_access(app::prefs::FileAccess::NONE);
    let app = app::App::default().with_scheme(app::Scheme::Gtk);
    #[cfg(windows)]
    {
        Font::set_font(Font::Helvetica, "Yu Gothic UI");
        Font::set_font(Font::HelveticaBold, "Yu Gothic UI Bold");
    }
    app::set_font_size(14);
    app::background(244, 244, 242);
    app::background2(255, 255, 255);
    dialog::message_title_default("hashchk");
    dialog::set_close_label("閉じる");
    dialog::message_set_font(Font::Helvetica, 14);

    let mut ui = build();
    // 場所がわからなければ、設定は読み書きせずに動かす。
    let file = settings::path().ok();
    let (before, problem) = file.as_deref().map(Settings::load).unwrap_or_default();
    ui.use_settings(before.clone());
    ui.wire();
    ui.refresh();
    if let Some(p) = problem {
        ui.say(&p);
    } else if before.algo.is_weak() {
        ui.say(WEAK);
    }
    ui.win.show();
    // 引数で渡されたファイルとフォルダを、最初から加えておく。
    ui.add_targets(std::env::args_os().skip(1).map(PathBuf::from).collect());
    let _ = app.run();

    // 起動したときから変わっていなければ、何も書かない。
    let after = Settings { algo: ui.selected_algo(), ..ui.st.borrow().settings.clone() };
    if let Some(file) = file.filter(|_| after != before) {
        if let Err(e) = after.save(&file) {
            notice(&visible(&format!("設定を保存できませんでした。{e}")));
        }
    }
}

fn build() -> Ui {
    let mut win = window::Window::new(0, 0, 800, 560, TITLE).center_screen();
    win.set_xclass("hashchk");
    let mut col = group::Flex::default_fill().column();
    col.set_margin(14);
    col.set_pad(10);

    let btn = |label: &str, w: i32, row: &mut group::Flex| {
        let b = button::Button::default().with_label(label);
        row.fixed(&b, w);
        b
    };

    let mut row = group::Flex::default().row();
    row.set_pad(8);
    let add_file = btn("ファイルを追加", 128, &mut row);
    let add_folder = btn("フォルダを追加", 144, &mut row);
    let clear = btn("一覧を消去", 108, &mut row);
    let mut recurse = button::CheckButton::default().with_label("サブフォルダも含める");
    recurse.set_value(true);
    let label = frame::Frame::default().with_label("方式").with_align(Align::Right | Align::Inside);
    row.fixed(&label, 44);
    let mut algo = menu::Choice::default();
    algo.add_choice("SHA-256|SHA-512|BLAKE3|MD5|SHA-1");
    algo.set_value(0);
    row.fixed(&algo, 110);
    row.end();
    col.fixed(&row, 32);

    let mut table = table::TableRow::default();
    table.set_type(table::TableRowSelectMode::Single);
    table.set_rows(0);
    table.set_cols(3);
    table.set_col_header(true);
    table.set_col_header_height(28);
    table.set_row_height_all(26);
    table.set_col_resize(true);
    // 中を塗りつぶす BorderBox にしてはいけない。FLTKは一部の行だけを描き直すときにも枠を描くので、
    // ほかの行と見出し、スクロールバーが消えてしまう。
    table.set_frame(FrameType::BorderFrame);
    table.end();

    let mut bar = misc::Progress::default();
    bar.set_selection_color(ACCENT);
    bar.set_frame(FrameType::BorderBox);
    bar.set_maximum(1.0);
    col.fixed(&bar, 14);
    let status = frame::Frame::default().with_align(Align::Left | Align::Inside | Align::Clip);
    col.fixed(&status, 22);

    let mut row = group::Flex::default().row();
    row.set_pad(8);
    let label = frame::Frame::default().with_label("期待値").with_align(Align::Left | Align::Inside);
    row.fixed(&label, 96);
    let mut expected = input::Input::default();
    expected.set_tooltip("表からファイルを選び、期待値を入力して「照合」を押します");
    let verify = btn("照合", 90, &mut row);
    row.end();
    col.fixed(&row, 32);

    let mut row = group::Flex::default().row();
    row.set_pad(8);
    let label = frame::Frame::default().with_label("一覧ファイル").with_align(Align::Left | Align::Inside);
    row.fixed(&label, 96);
    let open = btn("開く", 70, &mut row);
    let list_name = output::Output::default();
    let check = btn("照合", 80, &mut row);
    let update = btn("更新", 80, &mut row);
    let prune = btn("削除済みファイルを一覧から消す", 226, &mut row);
    row.end();
    col.fixed(&row, 32);

    let mut row = group::Flex::default().row();
    row.set_pad(8);
    let mut start = btn("計算開始", 128, &mut row);
    start.set_color(ACCENT);
    start.set_label_color(Color::White);
    start.set_label_font(Font::HelveticaBold);
    let stop = btn("中止", 80, &mut row);
    let settings = btn("詳細設定", 100, &mut row);
    frame::Frame::default();
    let save = btn("テキストに保存", 150, &mut row);
    row.end();
    col.fixed(&row, 36);

    col.end();
    win.end();
    win.resizable(&col);
    win.size_range(760, 440, 0, 0);

    Ui {
        st: Rc::new(RefCell::new(State {
            targets: vec![],
            rows: vec![],
            folders: vec![],
            labels: vec![],
            savable: None,
            recursed: true,
            lists: vec![],
            running: None,
            closing: false,
            settings: Settings::default(),
        })),
        win,
        table,
        algo,
        recurse,
        bar,
        status,
        expected,
        list_name,
        idle_only: vec![add_file, add_folder, clear, start, verify, open, settings],
        needs_list: vec![check, update, prune],
        stop,
        save,
    }
}

/// FLTKのラベルでは `@` が記号の始まりになるため、2つ重ねる。
fn plain(s: &str) -> String {
    s.replace('@', "@@")
}

/// 名前に含まれる制御文字を見える形にする。
fn visible(s: &str) -> String {
    s.chars()
        .flat_map(|c| {
            let bad = c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
            let hex = bad.then(|| c.escape_unicode());
            hex.into_iter().flatten().chain((!bad).then_some(c))
        })
        .collect()
}

impl Ui {
    fn wire(&mut self) {
        // ボタンの並びは build() と同じ。
        let actions: [fn(&mut Ui); 7] = [
            Ui::choose_files,
            Ui::choose_folder,
            Ui::clear,
            Ui::start_sum,
            Ui::start_verify,
            Ui::open_list,
            Ui::settings,
        ];
        for (b, f) in self.idle_only.clone().iter_mut().zip(actions) {
            let mut ui = self.clone();
            b.set_callback(move |_| f(&mut ui));
        }
        let actions: [fn(&mut Ui); 3] = [Ui::start_check, Ui::start_plan, Ui::start_prune];
        for (b, f) in self.needs_list.clone().iter_mut().zip(actions) {
            let mut ui = self.clone();
            b.set_callback(move |_| f(&mut ui));
        }
        let mut ui = self.clone();
        self.save.set_callback(move |_| ui.save());
        let ui = self.clone();
        self.stop.set_shortcut(Shortcut::None);
        self.stop.set_callback(move |_| ui.cancel());
        let mut ui = self.clone();
        self.algo.set_callback(move |_| {
            if ui.selected_algo().is_weak() {
                ui.say(WEAK);
            }
        });

        let ui = self.clone();
        self.win.set_callback(move |w| {
            // 計算中なら、安全に止まるのを待ってから閉じる。
            let busy = ui.st.borrow().running.is_some();
            if busy {
                ui.st.borrow_mut().closing = true;
                ui.cancel();
            } else {
                w.hide();
            }
        });
        let mut ui = self.clone();
        self.win.handle(move |_, ev| match ev {
            Event::DndEnter | Event::DndDrag | Event::DndRelease | Event::DndLeave => true,
            Event::Paste => {
                let paths = dropped::parse(&app::event_text());
                ui.add_targets(paths);
                true
            }
            _ => false,
        });

        let st = self.st.clone();
        self.table.draw_cell(move |t, ctx, row, col, x, y, w, h| {
            if let table::TableContext::ColHeader = ctx {
                draw::push_clip(x, y, w, h);
                draw::draw_box(FrameType::ThinUpBox, x, y, w, h, Color::from_rgb(232, 232, 228));
                draw::set_draw_color(QUIET);
                draw::set_font(Font::HelveticaBold, 13);
                let label = ["ファイル", "ハッシュ値", "結果"][col as usize];
                draw::draw_text2(label, x + 8, y, w - 8, h, Align::Left);
                draw::pop_clip();
                return;
            }
            if !matches!(ctx, table::TableContext::Cell) {
                return;
            }
            let st = st.borrow();
            let Some(r) = st.rows.get(row as usize) else { return };
            let selected = t.row_selected(row);
            draw::push_clip(x, y, w, h);
            draw::draw_rect_fill(x, y, w, h, if selected { Color::from_rgb(214, 228, 248) } else { Color::White });
            draw::set_draw_color(Color::from_rgb(228, 228, 224));
            draw::draw_line(x, y + h - 1, x + w, y + h - 1);
            let (text, color, font) = match col {
                0 => (st.shown_name(r), Color::Black, Font::Helvetica),
                1 => match (&r.digest, &r.note) {
                    (Some(d), _) => (d.to_string(), Color::Black, Font::Courier),
                    (None, Some(n)) => (n.to_string(), QUIET, Font::Helvetica),
                    _ => (String::new(), QUIET, Font::Helvetica),
                },
                _ => {
                    let c = match r.status {
                        Status::Match => GOOD,
                        Status::Mismatch | Status::Failed | Status::Extra => BAD,
                        Status::Added | Status::Returned => ACCENT,
                        _ => QUIET,
                    };
                    let f = if r.status == Status::Mismatch { Font::HelveticaBold } else { Font::Helvetica };
                    (r.status.label().to_string(), c, f)
                }
            };
            draw::set_draw_color(color);
            draw::set_font(font, if col == 1 && r.digest.is_some() { 13 } else { 14 });
            // draw_text2 は記号と改行を解釈するので、名前と値には draw_text を使う。
            draw::draw_text(&text, x + 8, y + h / 2 + 5);
            draw::pop_clip();
        });
        // BorderFrame は背景と同じ色で描かれて見えないので、外枠は自分で描く。
        self.table.draw(|t| draw::draw_rect_with_color(t.x(), t.y(), t.w(), t.h(), Color::Black));
        self.table.resize_callback(|t, _, _, w, _| fit_columns(t, w));
        let w = self.table.w();
        fit_columns(&mut self.table, w);
    }

    fn say(&mut self, s: &str) {
        self.status.set_label(&plain(s));
        self.status.redraw();
    }

    fn use_settings(&mut self, s: Settings) {
        let i = Algo::ALL.iter().position(|a| *a == s.algo).unwrap_or(0);
        self.algo.set_value(i as i32);
        self.st.borrow_mut().settings = s;
    }

    fn selected_algo(&self) -> Algo {
        Algo::ALL[self.algo.value().clamp(0, 4) as usize]
    }

    /// ボタンの状態と表を、今の状態に合わせる。
    fn refresh(&mut self) {
        let (busy, lists, savable, n) = {
            let st = self.st.borrow();
            (st.running.is_some(), st.lists.clone(), st.savable.is_some(), st.rows.len())
        };
        let set = |b: &mut button::Button, on: bool| if on { b.activate() } else { b.deactivate() };
        self.idle_only.iter_mut().for_each(|b| set(b, !busy));
        self.needs_list.iter_mut().for_each(|b| set(b, !busy && !lists.is_empty()));
        set(&mut self.stop, busy);
        set(&mut self.save, !busy && savable);
        self.save.set_tooltip(if savable {
            "指定フォルダの直下に保存します"
        } else {
            "フォルダを追加して計算後に保存できます"
        });
        let paths: Vec<_> = lists.iter().map(|l| l.display().to_string()).collect();
        self.list_name.set_value(&match &paths[..] {
            [] => String::new(),
            [one] => one.clone(),
            _ => {
                let folders: Vec<_> = lists.iter().map(|l| folder_of(l)).collect();
                format!("{}件（{}）", lists.len(), labels(&folders).join("、"))
            }
        });
        self.list_name.set_tooltip(&plain(&visible_lines(&paths)));
        self.show_rows(n);
    }

    fn show_rows(&mut self, n: usize) {
        if self.table.rows() != n as i32 {
            self.table.set_rows(n as i32);
            self.table.set_row_height_all(26);
        }
        self.table.redraw();
    }

    fn clear_rows(&mut self) {
        let mut st = self.st.borrow_mut();
        st.rows = Vec::new();
        st.set_folders(vec![]);
        st.savable = None;
    }

    fn clear(&mut self) {
        self.st.borrow_mut().targets.clear();
        self.st.borrow_mut().lists.clear();
        self.clear_rows();
        self.say("");
        self.bar.set_value(0.0);
        self.refresh();
    }

    fn add_targets(&mut self, paths: Vec<PathBuf>) {
        if self.st.borrow().running.is_some() || paths.is_empty() {
            return;
        }
        self.clear_rows();
        {
            let mut guard = self.st.borrow_mut();
            let st = &mut *guard;
            for p in paths {
                // 一覧のあるフォルダなら、照合と更新もできるように開いておく。
                let list = p.join(DEFAULT_LIST_NAME);
                if p.is_dir() && list.is_file() {
                    st.add_list(list);
                }
                if !st.targets.contains(&p) {
                    st.targets.push(p);
                }
            }
            st.rows = st
                .targets
                .iter()
                .map(|p| Row {
                    name: p.display().to_string().into(),
                    digest: None,
                    status: Status::Waiting,
                    note: p.is_dir().then(|| "フォルダ".into()),
                    group: DIRECT,
                })
                .collect();
        }
        self.say("「計算開始」を押すと計算します");
        self.refresh();
    }

    fn choose_files(&mut self) {
        let mut c = dialog::NativeFileChooser::new(dialog::NativeFileChooserType::BrowseMultiFile);
        c.set_title("計算するファイルを選択");
        c.show();
        self.add_targets(c.filenames().into_iter().filter(|p| !p.as_os_str().is_empty()).collect());
    }

    fn choose_folder(&mut self) {
        let mut c = dialog::NativeFileChooser::new(dialog::NativeFileChooserType::BrowseDir);
        c.set_title("計算するフォルダを選択");
        c.show();
        let p = c.filename();
        if !p.as_os_str().is_empty() {
            self.add_targets(vec![p]);
        }
    }

    fn open_list(&mut self) {
        let mut c = dialog::NativeFileChooser::new(dialog::NativeFileChooserType::BrowseMultiFile);
        c.set_title("一覧ファイルを選択");
        c.show();
        for p in c.filenames().into_iter().filter(|p| !p.as_os_str().is_empty()) {
            self.st.borrow_mut().add_list(p);
        }
        self.refresh();
    }

    fn launch(&mut self, job: Job, total: u64) {
        let progress = Arc::new(Progress::default());
        let rx = worker::start(job, progress.clone());
        self.st.borrow_mut().running = Some(Running { rx, progress, total, started: Instant::now() });
        self.refresh();
        let mut ui = self.clone();
        app::add_timeout3(TICK, move |handle| {
            if ui.tick() {
                app::repeat_timeout3(TICK, handle);
            }
        });
    }

    fn cancel(&self) {
        if let Some(r) = &self.st.borrow().running {
            r.progress.cancel.store(true, Relaxed);
        }
    }

    fn start_sum(&mut self) {
        let targets = self.st.borrow().targets.clone();
        if targets.is_empty() {
            self.say("開始前にファイルかフォルダを追加してください");
            return;
        }
        self.clear_rows();
        let total = if targets.iter().any(|t| t.is_dir()) { 0 } else { targets.len() as u64 };
        let folders: Vec<_> = targets.iter().filter(|t| t.is_dir()).cloned().collect();
        {
            let mut st = self.st.borrow_mut();
            st.set_folders(folders.clone());
            st.recursed = self.recurse.value();
        }
        let opts = sum::Options {
            algo: self.selected_algo(),
            recurse: self.recurse.value(),
            jobs: self.st.borrow().settings.jobs,
        };
        self.launch(Job::Sum { targets, folders, opts }, total);
    }

    fn start_verify(&mut self) {
        let mut selected = None;
        for i in 0..self.table.rows() {
            if self.table.row_selected(i) {
                selected = Some(i as usize);
            }
        }
        // 1行しかなければ、選ばなくてもその行とする。
        if selected.is_none() && self.table.rows() == 1 {
            selected = Some(0);
        }
        let found = selected.and_then(|i| {
            let st = self.st.borrow();
            let r = st.rows.get(i)?;
            Some((i, st.folder(r).cloned(), PathBuf::from(&*r.name)))
        });
        let Some((row, base, name)) = found else {
            self.say("表から照合するファイルを選んでください");
            return;
        };
        let blake3 = (self.selected_algo() == Algo::Blake3).then_some(Algo::Blake3);
        let text = self.expected.value();
        // 64桁のときだけ、画面の「方式」を見る。
        let option = blake3.filter(|_| text.chars().filter(|c| !c.is_whitespace()).count() == 64);
        match check::parse_expected(&text, option) {
            Ok((algo, want)) => {
                let jobs = self.st.borrow().settings.jobs;
                self.launch(Job::Verify { base, name, algo, want, row, jobs }, 1);
            }
            Err(e) => self.say(&e.to_string()),
        }
    }

    /// 表を空にして、これから扱う一覧のフォルダを、行の基準にする。
    fn show_lists<'a>(&mut self, lists: impl Iterator<Item = &'a PathBuf>) {
        self.clear_rows();
        self.st.borrow_mut().set_folders(lists.map(|l| folder_of(l)).collect());
    }

    fn start_check(&mut self) {
        let lists = self.st.borrow().lists.clone();
        self.show_lists(lists.iter());
        let opts = {
            let st = self.st.borrow();
            check::Options {
                algo: None,
                // 宣言のない64桁の一覧は、画面の「方式」がBLAKE3ならBLAKE3とみなす。
                hint: (self.selected_algo() == Algo::Blake3).then_some(Algo::Blake3),
                recurse: self.recurse.value(),
                jobs: st.settings.jobs,
                ignore_missing: st.settings.ignore_missing,
                ignore_invalid: st.settings.ignore_invalid,
                report_extra: st.settings.report_extra,
            }
        };
        self.launch(Job::Check { lists, opts }, 0);
    }

    fn start_plan(&mut self) {
        let opts = update::Options { algo: None, recurse: self.recurse.value(), accept_deleted: false };
        let lists = self.st.borrow().lists.clone();
        self.plan(lists.into_iter().map(|list| Planned { list, opts, plan: None }).collect());
    }

    fn plan(&mut self, lists: Vec<Planned>) {
        self.show_lists(lists.iter().map(|l| &l.list));
        self.launch(Job::Plan { lists }, 0);
    }

    fn start_prune(&mut self) {
        let lists = self.st.borrow().lists.clone();
        self.show_lists(lists.iter());
        self.launch(Job::Prune { lists, dry_run: true }, 0);
    }

    /// 1秒に10回呼ばれる。続けるなら `true`。
    fn tick(&mut self) -> bool {
        let mut finished = None;
        let until = Instant::now() + Duration::from_millis(50);
        {
            let mut guard = self.st.borrow_mut();
            let st = &mut *guard;
            let Some(run) = &st.running else { return false };
            while Instant::now() < until {
                match run.rx.try_recv() {
                    Ok(Msg::Rows(r)) => st.rows.extend(r),
                    Ok(Msg::Finished(o, elapsed)) => {
                        finished = Some((o, elapsed));
                        break;
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        let e = Error::Safety("処理が異常終了しました".into());
                        finished = Some((Outcome::Error(e), Duration::ZERO));
                        break;
                    }
                }
            }
        }
        let n = self.st.borrow().rows.len();
        if let Some((outcome, elapsed)) = finished {
            let Some(run) = self.st.borrow_mut().running.take() else { return false };
            let cost = measured(run.progress.bytes.load(Relaxed), elapsed);
            let stopped = run.progress.cancelled();
            self.bar.set_value(0.0);
            self.refresh();
            if self.st.borrow().closing {
                self.win.hide();
                return false;
            }
            self.finish(outcome, &cost, stopped);
            self.refresh();
            return false;
        }
        self.show_rows(n);
        let (text, ratio) = {
            let st = self.st.borrow();
            let Some(r) = &st.running else { return false };
            let files = r.progress.files.load(Relaxed);
            let bytes = r.progress.bytes.load(Relaxed);
            let secs = r.started.elapsed().as_secs_f64();
            let speed = bytes as f64 / secs.max(0.1) / 1e6;
            let head = if r.progress.cancelled() { "中止しています" } else { "計算中" };
            // 全体の数がわからないときは、動いていることだけを示す。
            let ratio = if r.total > 1 { files as f64 / r.total as f64 } else { (secs / 3.0).fract() };
            (format!("{head}: {files}件、{}（{speed:.0} MB/秒）", size(bytes)), ratio)
        };
        self.bar.set_value(ratio);
        self.say(&text);
        true
    }

    fn finish(&mut self, outcome: Outcome, cost: &str, stopped: bool) {
        match outcome {
            Outcome::Sum { stats, algo, errors } => {
                // 中止した結果や、開けないフォルダがある結果には抜けがあるので、保存できないままにする。
                {
                    let mut st = self.st.borrow_mut();
                    let whole = !stopped && errors.is_empty() && !st.folders.is_empty();
                    let recurse = st.recursed;
                    st.savable = whole.then_some(Savable { algo, recurse });
                }
                let head = if stopped { "途中で中止しました: " } else { "" };
                let mut s = format!("{head}計算済み {}件", stats.ok);
                for (label, n) in [
                    ("確認不可", stats.failed),
                    ("飛ばしたリンク", stats.links),
                    ("その他", stats.special),
                ] {
                    if n > 0 {
                        s += &format!("、{label} {n}件");
                    }
                }
                if algo.is_weak() {
                    s += &format!("。{WEAK}");
                }
                // 画面の幅に入らないときに、注意よりも先に切れるよう最後に置く。
                s += &format!("（{cost}）");
                self.say(&s);
                self.report(errors);
            }
            Outcome::Verify { row, got, want, algo } => {
                let text = {
                    let mut st = self.st.borrow_mut();
                    let name = st.shown_name(&st.rows[row]);
                    let r = &mut st.rows[row];
                    match got {
                        Ok(d) => {
                            r.digest = Some(d);
                            r.note = None;
                            r.status = if d == want { Status::Match } else { Status::Mismatch };
                            let weak = if algo.is_weak() { format!("。{WEAK}。") } else { ": ".into() };
                            format!("{}（{}）{weak}{}（{cost}）", r.status.label(), algo.name(), name)
                        }
                        Err(e) => {
                            r.digest = None;
                            r.status = Status::Failed;
                            r.note = Some(e.to_string().into());
                            format!("{name}: 確認できません（{e}）")
                        }
                    }
                };
                // 別の方式の値に入れ替えた表は保存できなくする。同じ方式なら、そのまま保存できる。
                {
                    let mut st = self.st.borrow_mut();
                    if st.savable.is_some_and(|s| s.algo != algo) {
                        st.savable = None;
                    }
                }
                self.say(&text);
            }
            Outcome::Check { stats, code, mut errors } => {
                if self.st.borrow().folders.len() == 1 {
                    if let Some((_, e)) = errors.pop() {
                        return self.explain(e);
                    }
                }
                let head = match code {
                    _ if stopped => "途中で中止しました",
                    1 => "一致しないファイルがあります",
                    _ if !errors.is_empty() => "照合できない一覧があります",
                    // 数えない設定のときも、そうだとわかるようにする。
                    0 if stats.missing > 0 => "存在するファイルはすべて一致しました",
                    0 if stats.invalid > 0 => "読めない行を除き、すべて一致しました",
                    0 => "すべて一致しました",
                    2 => "確認できないファイルがあります",
                    _ => "一覧に読めない行があります",
                };
                let mut s = format!("{head}: 一致 {}件、不一致 {}件", stats.matched, stats.mismatched);
                for (label, n) in [
                    ("存在しない", stats.missing),
                    ("確認不可", stats.failed),
                    ("一覧にない", stats.extra),
                    ("読めない行", stats.invalid),
                    ("削除済みの記録", stats.deleted),
                ] {
                    if n > 0 {
                        s += &format!("、{label} {n}件");
                    }
                }
                if stats.weak {
                    s += &format!("。{WEAK}");
                }
                s += &format!("（{cost}）");
                self.show_problems_first();
                self.say(&s);
                self.report(errors);
            }
            Outcome::Planned(lists) => self.planned(lists),
            Outcome::UpdateStopped { plan, computed, done } => {
                let many = self.st.borrow().lists.len() > 1;
                let name = if many { format!("\n\n{}", visible_path(plan.base())) } else { String::new() };
                let q = format!("更新を中止しました。\n計算済みと、削除済みの記録を一覧に書きますか？{name}");
                if ask(&q, "書かない", "書く", "") == Some(1) {
                    self.launch(Job::Apply { plan, computed, done }, 0);
                    return;
                }
                // 前の一覧は、もう書き終えている。
                self.say(&match done.lists {
                    0 => "更新を中止しました".to_string(),
                    n => format!("更新を中止しました。{n}件の一覧は更新済みです"),
                });
                self.report(done.errors);
            }
            Outcome::Updated(done) => {
                let s = done.sum;
                let head = if done.lists > 1 { format!("{}件の", done.lists) } else { String::new() };
                let mut text = if s.written && done.stopped {
                    format!(
                        "途中で中止し、{head}一覧に計算済みの分を書きました: 追加 {}件、復帰 {}件、削除済み {}件",
                        s.added, s.restored, s.deleted
                    )
                } else if done.stopped {
                    "途中で中止しました".to_string()
                } else if s.written {
                    format!("{head}一覧を更新しました: 追加 {}件、復帰 {}件、削除済み {}件", s.added, s.restored, s.deleted)
                } else {
                    "変更はありません".to_string()
                };
                if done.failed > 0 {
                    text += &format!("、確認不可 {}件", done.failed);
                }
                if !done.errors.is_empty() {
                    text += &format!("、更新できない一覧 {}件", done.errors.len());
                }
                self.say(&format!("{text}（{cost}）"));
                self.report(done.errors);
            }
            Outcome::Pruned { counts, dry_run, errors } => {
                let total: usize = counts.iter().map(|c| c.1).sum();
                if !dry_run {
                    self.say(&format!("削除済みの記録 {total}件を消しました"));
                    return self.report(errors);
                }
                self.report(errors);
                let counts: Vec<_> = counts.into_iter().filter(|c| c.1 > 0).collect();
                if counts.is_empty() {
                    self.say("削除済みの記録はありません");
                    return;
                }
                let detail: Vec<_> = counts.iter().map(|(l, n)| (folder_of(l), format!("{n}件"))).collect();
                let q = format!(
                    "削除済みの記録 {total}件を一覧から消します。\n元に戻せません。よろしいですか？{}",
                    breakdown(&detail, self.st.borrow().lists.len() > 1)
                );
                if confirm_risky(&q, "消す") {
                    let lists = counts.into_iter().map(|c| c.0).collect();
                    self.launch(Job::Prune { lists, dry_run: false }, 0);
                } else {
                    self.say("削除を中止しました");
                }
            }
            Outcome::Error(e) => self.explain(e),
        }
    }

    /// 問題のある行を上に集め、見落としを防ぐ。
    fn show_problems_first(&mut self) {
        self.st.borrow_mut().rows.sort_by_key(|r| match r.status {
            Status::Mismatch => 0,
            Status::Failed => 1,
            Status::Extra => 2,
            _ => 3,
        });
        self.table.redraw();
    }

    /// 計画がそろったら確認に進む。聞かないと決められない一覧は、答えをもらって計画し直す。
    fn planned(&mut self, lists: Vec<Planned>) {
        let many = lists.len() > 1;
        let (mut keep, mut errors, mut again) = (vec![], vec![], false);
        for mut item in lists {
            let name = if many { format!("{}\n\n", visible_path(&folder_of(&item.list))) } else { String::new() };
            match item.plan.take() {
                Some(Err(Error::TooManyDeleted { deleted, total })) => {
                    let q = format!(
                        "{name}一覧の{total}件のうち{deleted}件が見つかりません。\nドライブの未接続や、フォルダの移動ではありませんか？\n本当に消したファイルなら、削除済みとして記録できます。"
                    );
                    let skip = if many { "飛ばす" } else { "やめる" };
                    if ask(&q, "続ける", skip, "") != Some(0) {
                        continue;
                    }
                    item.opts.accept_deleted = true;
                    again = true;
                }
                Some(Err(Error::AmbiguousAlgo)) => {
                    let q = format!("{name}一覧に方式の宣言がありません。\nどの方式で作られた一覧ですか？");
                    item.opts.algo = Some(match ask(&q, if many { "飛ばす" } else { "やめる" }, "SHA-256", "BLAKE3") {
                        Some(1) => Algo::Sha256,
                        Some(2) => Algo::Blake3,
                        _ => continue,
                    });
                    again = true;
                }
                Some(Err(e)) => {
                    errors.push((item.list, e));
                    continue;
                }
                plan => item.plan = plan,
            }
            keep.push(item);
        }
        let failed = !errors.is_empty();
        self.report(errors);
        if keep.is_empty() {
            if !failed || many {
                self.say("一覧は変更していません");
            }
        } else if again {
            self.plan(keep);
        } else {
            self.confirm_update(keep.into_iter().filter_map(|i| Some((i.list, i.plan?.ok()?))).collect());
        }
    }

    fn confirm_update(&mut self, mut plans: Vec<(PathBuf, Box<update::Plan>)>) {
        plans.retain(|(_, p)| !p.is_empty() || !p.problems.is_empty());
        if plans.is_empty() {
            self.say("変更はありません");
            return;
        }
        let text = |plans: &[(PathBuf, Box<update::Plan>)]| {
            let sum = |f: fn(&update::Plan) -> usize| plans.iter().map(|(_, p)| f(p)).sum::<usize>();
            let (added, returned, deleted) = (sum(|p| p.added()), sum(|p| p.returned()), sum(|p| p.deleted().len()));
            let mut s = format!("追加 {added}件、復帰 {returned}件、削除済み {deleted}件");
            let problems = sum(|p| p.problems.len());
            if problems > 0 {
                s += &format!("、未確認 {problems}件");
            }
            s
        };
        let detail: Vec<_> = plans.iter().map(|p| (folder_of(&p.0), text(std::slice::from_ref(p)))).collect();
        let n = plans.iter().filter(|(_, p)| !p.is_empty()).count();
        let count = if n > 1 { format!("{n}件の") } else { String::new() };
        let q = format!(
            "{}\n計算して、{count}一覧を書き換えます。よろしいですか？{}",
            text(&plans),
            breakdown(&detail, self.st.borrow().lists.len() > 1)
        );
        if n == 0 || ask(&q, "やめる", "更新する", "") == Some(1) {
            let total = plans.iter().map(|(_, p)| p.new.len() as u64).sum();
            let jobs = self.st.borrow().settings.jobs;
            self.show_lists(plans.iter().map(|p| &p.0));
            self.launch(Job::Update { plans, jobs }, total);
        } else {
            self.say("一覧は変更していません");
        }
    }

    fn explain(&mut self, e: Error) {
        let s = e.to_string();
        self.say(&s);
        notice(&visible(&s));
    }

    /// 一覧ごとの誤りを知らせる。
    fn report(&mut self, mut errors: worker::Errors) {
        if errors.len() == 1 && self.st.borrow().lists.len() <= 1 {
            if let Some((_, e)) = errors.pop() {
                self.explain(e);
            }
        } else if !errors.is_empty() {
            let lines: Vec<_> =
                errors.iter().flat_map(|(l, e)| [folder_of(l).display().to_string(), format!("　{e}")]).collect();
            notice(&visible_lines(&lines));
        }
    }

    /// 計算したフォルダのそれぞれに、一覧を保存する。
    fn save(&mut self) {
        let (folders, savable, missing) = {
            let st = self.st.borrow();
            let Some(savable) = st.savable else { return };
            let missing = st.rows.iter().filter(|r| r.digest.is_none() && r.group != DIRECT).count();
            (st.folders.clone(), savable, missing)
        };
        if let Err(e) = sum::check_separate(&folders, savable.recurse) {
            return self.explain(e);
        }
        if missing > 0 {
            let q = format!("計算できなかったファイルが{missing}件あります。\nそれらを除いて保存しますか？");
            if ask(&q, "やめる", "保存する", "") != Some(1) {
                return;
            }
        }
        let place = match &folders[..] {
            [one] => format!("{} の直下", one.display()),
            many => format!("{}件のフォルダの、それぞれの直下", many.len()),
        };
        let q = format!("保存する一覧の名前（{place}に保存します）");
        let Some(name) = ask_text(&self.win, &q, DEFAULT_LIST_NAME) else { return };
        let name = name.trim();
        if let Err(e) = sum::ListSaver::check_name(name) {
            return self.explain(e);
        }
        let exists = |f: &PathBuf| std::fs::symlink_metadata(f.join(name)).is_ok();
        let old: Vec<_> = folders.iter().filter(|f| exists(f)).cloned().collect();
        if !old.is_empty() {
            let q = if folders.len() == 1 {
                format!("「{name}」は既に存在します。\n上書きすると、削除済みの記録も失われます。")
            } else {
                let mut q = format!("「{name}」は、次の{}件のフォルダに既に存在します。\n上書きすると、削除済みの記録も失われます。\n", old.len());
                old.iter().take(8).for_each(|f| q += &format!("\n{}", visible_path(f)));
                if old.len() > 8 {
                    q += &format!("\nほか {}件", old.len() - 8);
                }
                q
            };
            if !confirm_risky(&q, "上書きする") {
                return;
            }
        }
        // 確認の画面を出している間に、ドラッグ＆ドロップなどで表が変わっていたら保存しない。
        {
            let st = self.st.borrow();
            if st.savable != Some(savable) || st.folders != folders {
                return;
            }
        }
        let mut saved = vec![];
        let result = self.write_lists(&folders, name, savable.algo, &old, &mut saved);
        if !saved.is_empty() {
            self.say(&match &saved[..] {
                [one] => format!("保存しました: {}", one.display()),
                many => format!("{}件のフォルダに保存しました: {name}", many.len()),
            });
            let mut st = self.st.borrow_mut();
            st.lists.retain(|l| !saved.iter().any(|s| s.parent() == l.parent()));
            saved.into_iter().for_each(|l| st.add_list(l));
        }
        self.refresh();
        if let Err(e) = result {
            self.explain(e);
        }
    }

    /// すべての保存先に書けることを確かめてから、順に書き終える。書き終えた一覧を `saved` に入れる。
    fn write_lists(
        &self,
        folders: &[PathBuf],
        name: &str,
        algo: Algo,
        old: &[PathBuf],
        saved: &mut Vec<PathBuf>,
    ) -> hashchk_core::Result<()> {
        let mut savers = folders
            .iter()
            .map(|f| sum::ListSaver::create(f, name, algo, old.contains(f)))
            .collect::<hashchk_core::Result<Vec<_>>>()?;
        // 一覧自身と、残っていた一時ファイルは書かない。Windowsでは大文字と小文字を区別しない。
        let own: Vec<_> = sum::excluded_names(Some(name)).iter().map(|n| path::key(n).into_owned()).collect();
        for r in &self.st.borrow().rows {
            let (Some(s), Some(d)) = (savers.get_mut(r.group as usize), &r.digest) else { continue };
            if !own.iter().any(|n| *n == path::key(&r.name)) {
                s.add(&r.name, d)?;
            }
        }
        for (f, s) in folders.iter().zip(savers) {
            s.finish()?;
            saved.push(f.join(name));
        }
        Ok(())
    }

    fn settings(&mut self) {
        let mut w = window::Window::new(0, 0, 440, 300, "詳細設定").center_of(&self.win);
        let mut col = group::Flex::default_fill().column();
        col.set_margin(16);
        col.set_pad(8);
        let mut row = group::Flex::default().row();
        let l = frame::Frame::default()
            .with_label("同時に使うスレッドの数（0は自動、HDDでは1）")
            .with_align(Align::Left | Align::Inside);
        row.fixed(&l, 300);
        let mut jobs = misc::Spinner::default();
        jobs.set_range(0.0, settings::MAX_JOBS as f64);
        jobs.set_step(1.0);
        jobs.set_value(self.st.borrow().settings.jobs as f64);
        row.end();
        col.fixed(&row, 30);
        let check = |label: &str, on: bool, col: &mut group::Flex| {
            let mut c = button::CheckButton::default().with_label(label);
            c.set_value(on);
            col.fixed(&c, 26);
            c
        };
        let (m, i, x) = {
            let st = self.st.borrow();
            (st.settings.ignore_missing, st.settings.ignore_invalid, st.settings.report_extra)
        };
        let extra = check("照合時、一覧にないファイルも報告する", x, &mut col);
        let missing = check("照合時、存在しないファイルを失敗に数えない", m, &mut col);
        let invalid = check("照合時、読めない行を警告にする", i, &mut col);
        let mut about = frame::Frame::default().with_align(Align::Left | Align::Inside | Align::Wrap);
        about.set_label_size(12);
        about.set_label_color(QUIET);
        about.set_label(concat!(
            "hashchk ",
            env!("CARGO_PKG_VERSION"),
            "\n設定は、変更があれば終了時に hashchk-gui.ini へ保存します。\n",
            "hashchk is based in part on the work of the FLTK project (https://www.fltk.org)."
        ));
        let mut ok = button::ReturnButton::default().with_label("閉じる");
        col.fixed(&ok, 34);
        col.end();
        w.end();
        w.make_modal(true);
        let mut win = w.clone();
        ok.set_callback(move |_| win.hide());
        w.show();
        while w.shown() && app::wait() {}
        let mut st = self.st.borrow_mut();
        let set = &mut st.settings;
        set.jobs = (jobs.value() as usize).min(settings::MAX_JOBS);
        set.report_extra = extra.value();
        set.ignore_missing = missing.value();
        set.ignore_invalid = invalid.value();
        drop(st);
        window::Window::delete(w);
    }
}

/// 選んでもらう。戻り値は選んだボタンの番号。
fn ask(text: &str, b0: &str, b1: &str, b2: &str) -> Option<i32> {
    dialog::choice2_default(&plain(text), b0, b1, b2)
}

fn visible_path(p: &Path) -> String {
    visible(&p.to_string_lossy())
}

/// パスなどを1行ずつ並べる。名前に含まれる改行では、行を増やさせない。
fn visible_lines(lines: &[String]) -> String {
    lines.iter().map(|l| visible(l)).collect::<Vec<_>>().join("\n")
}

/// 元に戻せない操作の確認。Enterキーでは「やめる」を選ぶ。
fn confirm_risky(question: &str, action: &str) -> bool {
    ask(question, action, "やめる", "") == Some(0)
}

fn notice(text: &str) {
    dialog::alert_default(&plain(text));
}

/// 1行の文字を入力してもらう。やめたときは `None`。
fn ask_text(parent: &window::DoubleWindow, question: &str, initial: &str) -> Option<String> {
    let mut w = window::Window::new(0, 0, 480, 150, "hashchk").center_of(parent);
    let mut col = group::Flex::default_fill().column();
    col.set_margin(16);
    col.set_pad(10);
    frame::Frame::default()
        .with_label(&plain(&visible(question)))
        .with_align(Align::Left | Align::Inside | Align::Wrap);
    let mut text = input::Input::default();
    text.set_value(initial);
    let _ = text.set_position(initial.len() as i32);
    col.fixed(&text, 30);
    let mut row = group::Flex::default().row();
    row.set_pad(8);
    frame::Frame::default();
    let mut cancel = button::Button::default().with_label("やめる");
    let mut ok = button::ReturnButton::default().with_label("保存する");
    row.fixed(&cancel, 90);
    row.fixed(&ok, 110);
    row.end();
    col.fixed(&row, 32);
    col.end();
    w.end();
    w.make_modal(true);
    let accepted = Rc::new(RefCell::new(false));
    let (mut win, flag) = (w.clone(), accepted.clone());
    ok.set_callback(move |_| {
        *flag.borrow_mut() = true;
        win.hide();
    });
    let mut win = w.clone();
    cancel.set_callback(move |_| win.hide());
    w.show();
    let _ = text.take_focus();
    while w.shown() && app::wait() {}
    let result = accepted.borrow().then(|| text.value());
    window::Window::delete(w);
    result
}

fn fit_columns(t: &mut table::TableRow, w: i32) {
    let inner = w - 20;
    let last = 110;
    let name = (inner - last) * 9 / 20;
    t.set_col_width(0, name);
    t.set_col_width(1, inner - last - name);
    t.set_col_width(2, last);
}
