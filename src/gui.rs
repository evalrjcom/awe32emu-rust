// awe32emu_rs v1.1.0 — gui.rs
// FLTK front end (redesigned): resizable Flex layout, light/dark theme, menu
// bar with shortcuts, drag & drop, a readiness banner that explains what is
// still missing (ROM / bank / song), pause + time display, coloured log and
// remembered settings.
// All synthesis runs on one worker thread; the UI thread only receives
// messages over an fltk channel, so the window never blocks. Stop is a shared
// AtomicBool checked once per block.
// SPDX-License-Identifier: GPL-2.0-or-later

use crate::engine::{self, BankArg, Options, FRAMES_PER_BUFFER, SAMPLE_RATE, TAIL_SECONDS};
use crate::settings::Settings;
use crate::{midi, soundfont};
use crate::tables::Driver;
use fltk::{
    app, browser::HoldBrowser, button::{Button, ToggleButton}, dialog,
    enums::{Align, CallbackTrigger, Color, Event, Font, FrameType, Shortcut},
    frame::Frame, group::Flex, input::{Input, IntInput}, menu::{Choice, MenuBar, MenuFlag}, misc::Progress,
    prelude::*, text::{StyleTableEntry, TextBuffer, TextDisplay, WrapMode}, valuator::HorValueSlider, window::Window,
};
use std::cell::Cell;
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

// ---------------------------------------------------------------- messages
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Act {
    OpenSong, OpenRom, OpenConf, AddBank, AddRomBank, RemoveBank, BankUp, BankDown, EditBank,
    PlayStop, Play, Pause, Stop, Render, Export, ChAll, ChNone, ChInvert, Refresh,
    ToggleTheme, ClearLog, Help, Changelog, About, Quit, Recent(u8),
}

#[derive(Clone)]
enum Msg { Log(String), Status(String), Progress { elapsed: f64, total: f64 }, Done(String), Act(Act), Drop(String) }

#[derive(Clone, Copy, PartialEq, Eq)]
enum Job { Play, Render, Export }

// ------------------------------------------------------------------- theme
#[derive(Clone, Copy)]
struct Theme { bg: (u8, u8, u8), bg2: (u8, u8, u8), fg: (u8, u8, u8), accent: (u8, u8, u8), ok: (u8, u8, u8),
               warn: (u8, u8, u8), err: (u8, u8, u8), info: (u8, u8, u8), muted: (u8, u8, u8) }

fn theme(dark: bool) -> Theme {
    if dark {
        Theme { bg: (32, 34, 40), bg2: (23, 25, 30), fg: (226, 229, 236), accent: (66, 133, 244), ok: (46, 160, 90),
                warn: (214, 150, 32), err: (214, 76, 76), info: (70, 110, 160), muted: (140, 146, 158) }
    } else {
        Theme { bg: (238, 239, 243), bg2: (255, 255, 255), fg: (30, 32, 38), accent: (30, 100, 220), ok: (34, 139, 76),
                warn: (190, 120, 10), err: (200, 50, 50), info: (50, 100, 170), muted: (110, 116, 128) }
    }
}
fn col(c: (u8, u8, u8)) -> Color { Color::from_rgb(c.0, c.1, c.2) }

fn apply_theme(t: &Theme) {
    app::background(t.bg.0, t.bg.1, t.bg.2);
    app::background2(t.bg2.0, t.bg2.1, t.bg2.2);
    app::foreground(t.fg.0, t.fg.1, t.fg.2);
    app::set_color(Color::Selection, t.accent.0, t.accent.1, t.accent.2);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Level { Info, Ok, Warn }

// ----------------------------------------------------------------- helpers
fn fmt_time(s: f64) -> String {
    let s = if s.is_finite() && s > 0.0 { s as u64 } else { 0 };
    format!("{}:{:02}", s / 60, s % 60)
}

fn base_name(p: &str) -> String {
    Path::new(p).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| p.to_string())
}

fn pick(title: &str, filter: &str, save: bool, start: &str, preset: Option<&str>) -> Option<String> {
    let mut d = dialog::NativeFileChooser::new(if save { dialog::NativeFileChooserType::BrowseSaveFile } else { dialog::NativeFileChooserType::BrowseFile });
    d.set_title(title);
    d.set_filter(filter);
    if save { d.set_option(dialog::NativeFileChooserOptions::SaveAsConfirm); }
    if let Some(dir) = Path::new(start).parent().filter(|d| d.is_dir()) { let _ = d.set_directory(&dir.to_path_buf()); }
    if let Some(p) = preset { d.set_preset_file(p); }
    d.show();
    let s = d.filename().to_string_lossy().to_string();
    if s.is_empty() { None } else { Some(s) }
}

/// Ask for an optional MIDI bank number (CC0) to load the bank into.
fn ask_bank_no(current: i32) -> Option<i32> {
    let def = if current >= 0 { current.to_string() } else { String::new() };
    let a = dialog::input_default("Load into MIDI bank number (empty = as stored in the file):", &def)?;
    let a = a.trim();
    if a.is_empty() { return Some(-1); }
    if a.len() <= 5 && a.bytes().all(|b| b.is_ascii_digit()) { a.parse().ok() } else { Some(current) }
}

/// A bank with samples only by reference (no sample data of its own) describes the ROM.
fn looks_like_rom_bank(path: &str) -> bool {
    match std::fs::metadata(path) {
        Ok(m) if m.len() <= 64 << 20 => soundfont::load(path).map(|b| b.sample_data.is_empty() && !b.samples.is_empty()).unwrap_or(false),
        _ => false,
    }
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            // byte-wise: slicing the &str here could split a multi-byte character
            if let Some(v) = std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()) { out.push(v); i += 3; continue; }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Dropped text -> file paths (X11 sends file:// URIs, Windows plain paths).
fn dropped_paths(text: &str) -> Vec<String> {
    text.lines().map(str::trim).filter(|l| !l.is_empty()).take(64).map(|l| {
        match l.strip_prefix("file://") {
            Some(rest) => {
                let p = percent_decode(rest);
                // file:///C:/x -> C:/x on Windows
                if cfg!(windows) && p.starts_with('/') && p.as_bytes().get(2) == Some(&b':') { p[1..].to_string() } else { p }
            }
            None => l.to_string(),
        }
    }).collect()
}

fn section(text: &str) -> Frame {
    let mut f = Frame::default().with_label(text);
    f.set_align(Align::Left | Align::Inside);
    f.set_label_font(Font::HelveticaBold);
    f.set_label_size(12);
    f
}

struct FileRow { inp: Input, chip: Frame }

/// `[label] [path input] [Browse...] [status chip]`; caller fixes the row height.
fn file_row(parent: &mut Flex, label: &str, tip: &str, tx: app::Sender<Msg>, browse: Act) -> FileRow {
    let mut row = Flex::default().row();
    row.set_pad(6);
    let mut l = Frame::default().with_label(label);
    l.set_align(Align::Right | Align::Inside);
    row.fixed(&l, 74);
    let mut inp = Input::default();
    inp.set_tooltip(tip);
    inp.set_trigger(CallbackTrigger::Changed);
    inp.set_callback(move |_| tx.send(Msg::Act(Act::Refresh)));
    let mut b = Button::default().with_label("Browse...");
    b.set_callback(move |_| tx.send(Msg::Act(browse)));
    row.fixed(&b, 82);
    let mut chip = Frame::default();
    chip.set_frame(FrameType::RFlatBox);
    chip.set_label_size(11);
    chip.set_label_font(Font::HelveticaBold);
    row.fixed(&chip, 76);
    row.end();
    parent.fixed(&row, 28);
    FileRow { inp, chip }
}

fn text_window(title: &str, text: &str, w: i32, h: i32) {
    let mut win = Window::default().with_size(w, h).with_label(title);
    let mut buf = TextBuffer::default();
    buf.set_text(text);
    let mut d = TextDisplay::new(8, 8, w - 16, h - 16, None);
    d.set_buffer(buf);
    d.wrap_mode(WrapMode::AtBounds, 0);
    d.set_text_size(13);
    win.end();
    win.make_resizable(true);
    win.make_modal(true);
    win.show();
}

const SETUP_HELP: &str = "\
GETTING THE REAL AWE32 SOUND

The emulator needs three things:

  1. A song               a .mid or .xmi file (drop it on the window).
  2. The Wave ROM         awe32.raw - a dump of the card's 1 MB sample ROM.
  3. A bank               a file that says WHICH instrument is WHERE in the ROM.

With only a ROM, every note plays a built-in test beep. Add one bank:

  SYNTHGM.SBK    from the AWE32 driver disk (General MIDI), or
  1mgm.sf2       a description of the ROM contents (added as a ROM bank), or
  SBAWE32.MDI    DOS game music: set Driver to 'dos'.

Banks are applied in order; later ones fill in what earlier ones lack.
Double-click a bank to load it into a different MIDI bank number.

Creative's ROM and banks are not included with this program.

SHORTCUTS
  Space        Play / Stop          Ctrl+O   Open song
  P            Pause / Resume       Ctrl+R   Open Wave ROM
  Ctrl+.       Stop                 Ctrl+B   Add bank
  Ctrl+E       Render WAV           F1       This help
";

// ---------------------------------------------------------------- the UI
struct Ui {
    tx: app::Sender<Msg>,
    win: Window,
    menu: MenuBar,
    banner: Button,
    song: FileRow,
    rom: FileRow,
    conf: FileRow,
    list: HoldBrowser,
    banks: Vec<BankArg>,
    driver: Choice,
    ram: IntInput,
    master: HorValueSlider,
    chans: Vec<ToggleButton>,
    play: Button,
    pause: Button,
    stop: Button,
    render: Button,
    export: Button,
    prog: Progress,
    status: Frame,
    logv: TextDisplay,
    logbuf: TextBuffer,
    stybuf: TextBuffer,
    cancel: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
    s: Settings,
    dark: bool,
    running: Option<Job>,
    last_dur: f64,
}

fn build_menu(menu: &mut MenuBar, tx: app::Sender<Msg>, recent: &[String], dark: bool) {
    menu.clear();
    let e = |m: &mut MenuBar, label: &str, sc: Shortcut, a: Act, flag: MenuFlag| { m.add_emit(label, sc, flag, tx, Msg::Act(a)); };
    let n = MenuFlag::Normal;
    e(menu, "&File/&Open song...\t", Shortcut::Ctrl | 'o', Act::OpenSong, n);
    for (i, r) in recent.iter().enumerate().take(8) {
        // '/' would create a sub-menu level, '&' a mnemonic: escape both in the label
        let name = base_name(r).replace('/', "_").replace('&', "&&");
        e(menu, &format!("&File/Recent songs/{} {}\t", i + 1, name), Shortcut::None, Act::Recent(i as u8), n);
    }
    e(menu, "&File/Open &Wave ROM...\t", Shortcut::Ctrl | 'r', Act::OpenRom, n);
    e(menu, "&File/Add &bank...\t", Shortcut::Ctrl | 'b', Act::AddBank, n);
    e(menu, "&File/Add &ROM-description bank...\t", Shortcut::None, Act::AddRomBank, n);
    e(menu, "&File/Open &conf...\t", Shortcut::None, Act::OpenConf, MenuFlag::MenuDivider);
    e(menu, "&File/&Quit\t", Shortcut::Ctrl | 'q', Act::Quit, n);
    e(menu, "&Playback/&Play or Stop\t", Shortcut::from_char(' '), Act::PlayStop, n);
    e(menu, "&Playback/Pa&use or Resume\t", Shortcut::from_char('p'), Act::Pause, n);
    e(menu, "&Playback/&Stop\t", Shortcut::Ctrl | '.', Act::Stop, MenuFlag::MenuDivider);
    e(menu, "&Playback/Render &WAV...\t", Shortcut::Ctrl | 'e', Act::Render, n);
    e(menu, "&Playback/E&xport SF2...\t", Shortcut::None, Act::Export, n);
    e(menu, "&View/&Dark theme\t", Shortcut::None, Act::ToggleTheme, MenuFlag::Toggle);
    e(menu, "&View/&Clear log\t", Shortcut::None, Act::ClearLog, n);
    e(menu, "&Help/&Setup guide\t", Shortcut::from_key(fltk::enums::Key::F1), Act::Help, n);
    e(menu, "&Help/&Changelog\t", Shortcut::None, Act::Changelog, n);
    e(menu, "&Help/&About\t", Shortcut::None, Act::About, n);
    if dark { if let Some(mut it) = menu.find_item("&View/&Dark theme\t") { it.set(); } }
}

fn build(tx: app::Sender<Msg>, s: Settings) -> Ui {
    let dark = s.dark;
    apply_theme(&theme(dark));
    app::set_font_size(13);
    let mut win = Window::new(100, 80, s.win_w, s.win_h, None);
    win.set_label(crate::APP_NAME);
    win.size_range(740, 600, 0, 0);

    let mut menu = MenuBar::new(0, 0, s.win_w, 26, None);
    build_menu(&mut menu, tx, &s.recent, dark);

    let mut root = Flex::new(0, 26, s.win_w, s.win_h - 26, None).column();
    root.set_margin(10);
    root.set_pad(6);

    // readiness banner: tells the user what is still missing
    let mut banner = Button::default();
    banner.set_frame(FrameType::RFlatBox);
    banner.set_down_frame(FrameType::RFlatBox);
    banner.set_label_font(Font::HelveticaBold);
    banner.set_align(Align::Left | Align::Inside);
    banner.clear_visible_focus();
    banner.set_tooltip("Click for the setup guide");
    banner.set_callback(move |_| tx.send(Msg::Act(Act::Help)));
    root.fixed(&banner, 36);

    let song = file_row(&mut root, "Song", "A .mid / .midi / .xmi file (drag it onto the window)", tx, Act::OpenSong);
    let rom = file_row(&mut root, "Wave ROM", "The card's sample ROM dump, e.g. awe32.raw (about 1 MB)", tx, Act::OpenRom);
    let conf = file_row(&mut root, "Conf", "Optional: initial MIDI channel state, as a game would send it", tx, Act::OpenConf);

    let hdr = section("Sound banks (applied in order; double-click to change the MIDI bank number)");
    root.fixed(&hdr, 20);
    let mut brow = Flex::default().row();
    brow.set_pad(6);
    let mut list = HoldBrowser::default();
    list.set_tooltip("RAM = samples inside the file. ROM = describes the wave ROM (e.g. 1mgm.sf2)");
    list.set_callback(move |_| tx.send(Msg::Act(if app::event_clicks() { Act::EditBank } else { Act::Refresh })));
    let mut bcol = Flex::default().column();
    bcol.set_pad(4);
    for (label, tip, act) in [("Add...", "Add a bank (.sf2 / .sbk / .mdi). ROM-description banks are detected automatically", Act::AddBank),
                              ("Remove", "Remove the selected bank", Act::RemoveBank),
                              ("Up", "Apply the selected bank earlier", Act::BankUp),
                              ("Down", "Apply the selected bank later", Act::BankDown)] {
        let mut b = Button::default().with_label(label);
        b.set_tooltip(tip);
        b.set_callback(move |_| tx.send(Msg::Act(act)));
    }
    bcol.end();
    brow.fixed(&bcol, 86);
    brow.end();
    root.fixed(&brow, 112);

    // options row
    let mut orow = Flex::default().row();
    orow.set_pad(6);
    let mut l = Frame::default().with_label("Driver");
    l.set_align(Align::Right | Align::Inside);
    orow.fixed(&l, 74);
    let mut driver = Choice::default();
    driver.add_choice("win95|dos|sdk");
    driver.set_tooltip("win95: Windows 95/98 General MIDI driver\ndos: DOS games (Miles AIL, SBAWE32.MDI)\nsdk: Creative AWE32 SDK driver");
    orow.fixed(&driver, 100);
    let mut l = Frame::default().with_label("RAM KB");
    l.set_align(Align::Right | Align::Inside);
    orow.fixed(&l, 64);
    let mut ram = IntInput::default();
    ram.set_tooltip("Sample RAM of the card in KB (0 - 28672). Banks bigger than this are cut off.");
    orow.fixed(&ram, 80);
    let mut l = Frame::default().with_label("Master");
    l.set_align(Align::Right | Align::Inside);
    orow.fixed(&l, 64);
    let mut master = HorValueSlider::default();
    master.set_tooltip("Master volume 0..127");
    master.set_bounds(0.0, 127.0);
    master.set_step(1.0, 1);
    orow.end();
    root.fixed(&orow, 28);

    // channels
    let crow_hdr = section("MIDI channels");
    root.fixed(&crow_hdr, 20);
    let mut crow = Flex::default().row();
    crow.set_pad(3);
    let mut chans = Vec::new();
    for c in 0..16 {
        let mut b = ToggleButton::default().with_label(&format!("{}", c + 1));
        b.set_value(true);
        b.clear_visible_focus();
        b.set_tooltip(&format!("Channel {}{} - click to mute / unmute", c + 1, if c == 9 { " (drums)" } else { "" }));
        b.set_callback(move |_| tx.send(Msg::Act(Act::Refresh)));
        chans.push(b);
    }
    let sp = Frame::default();
    crow.fixed(&sp, 8);
    for (label, act) in [("All", Act::ChAll), ("None", Act::ChNone), ("Invert", Act::ChInvert)] {
        let mut b = Button::default().with_label(label);
        b.set_callback(move |_| tx.send(Msg::Act(act)));
        crow.fixed(&b, 52);
    }
    crow.end();
    root.fixed(&crow, 28);

    // transport
    let mut trow = Flex::default().row();
    trow.set_pad(6);
    let mut play = Button::default().with_label("@>  Play");
    play.set_label_font(Font::HelveticaBold);
    play.set_callback(move |_| tx.send(Msg::Act(Act::Play)));
    let mut pause = Button::default().with_label("@||  Pause");
    pause.set_callback(move |_| tx.send(Msg::Act(Act::Pause)));
    let mut stop = Button::default().with_label("@square  Stop");
    stop.set_callback(move |_| tx.send(Msg::Act(Act::Stop)));
    trow.fixed(&play, 104);
    trow.fixed(&pause, 104);
    trow.fixed(&stop, 104);
    let mut prog = Progress::default();
    prog.set_minimum(0.0);
    prog.set_maximum(1.0);
    prog.set_label("0:00 / 0:00");
    trow.end();
    root.fixed(&trow, 36);

    let mut xrow = Flex::default().row();
    xrow.set_pad(6);
    let mut render = Button::default().with_label("Render WAV...");
    render.set_callback(move |_| tx.send(Msg::Act(Act::Render)));
    let mut export = Button::default().with_label("Export SF2...");
    export.set_tooltip("Write the loaded banks (ROM instruments included) as one .sf2");
    export.set_callback(move |_| tx.send(Msg::Act(Act::Export)));
    xrow.fixed(&render, 120);
    xrow.fixed(&export, 120);
    let mut status = Frame::default().with_label("Idle");
    status.set_align(Align::Left | Align::Inside);
    xrow.end();
    root.fixed(&xrow, 28);

    let mut lh = Flex::default().row();
    let _log_hdr = section("Log");
    let mut clr = Button::default().with_label("Clear");
    clr.set_callback(move |_| tx.send(Msg::Act(Act::ClearLog)));
    lh.fixed(&clr, 60);
    lh.end();
    root.fixed(&lh, 22);

    let logbuf = TextBuffer::default();
    let stybuf = TextBuffer::default();
    let mut logv = TextDisplay::default();
    logv.set_buffer(logbuf.clone());
    logv.set_text_font(Font::Courier);
    logv.set_text_size(12);
    logv.wrap_mode(WrapMode::AtBounds, 0);
    logv.set_scrollbar_size(14);

    root.end();
    win.resizable(&root);
    win.end();

    // drag & drop of files onto the window
    {
        let (dnd, rel) = (Rc::new(Cell::new(false)), Rc::new(Cell::new(false)));
        win.handle(move |_, ev| match ev {
            Event::DndEnter => { dnd.set(true); rel.set(false); true }
            Event::DndDrag => true,
            Event::DndLeave => { dnd.set(false); true }
            Event::DndRelease => { rel.set(true); true }
            Event::Paste if dnd.get() && rel.get() => {
                dnd.set(false); rel.set(false);
                tx.send(Msg::Drop(app::event_text()));
                true
            }
            _ => false,
        });
    }

    let mut ui = Ui {
        tx, win, menu, banner, song, rom, conf, list, banks: Vec::new(), driver, ram, master, chans, play, pause, stop,
        render, export, prog, status, logv, logbuf, stybuf,
        cancel: Arc::new(AtomicBool::new(false)), paused: Arc::new(AtomicBool::new(false)), worker: None,
        s, dark, running: None, last_dur: 0.0,
    };
    ui.load_settings();
    ui.restyle();
    ui.refresh();
    ui
}

impl Ui {
    fn load_settings(&mut self) {
        let s = self.s.clone();
        self.song.inp.set_value(&s.song);
        self.rom.inp.set_value(&s.rom);
        self.conf.inp.set_value(&s.conf);
        self.driver.set_value(match s.driver.as_str() { "dos" => 1, "sdk" => 2, _ => 0 });
        self.ram.set_value(&s.ram_kb.to_string());
        self.master.set_value(s.master as f64);
        self.banks = s.banks.iter().map(|(p, r, n)| BankArg { path: p.clone(), in_rom: *r, midi_bank: *n }).collect();
        self.rebuild_list(None);
    }

    fn save_settings(&mut self) {
        self.s.song = self.song.inp.value().trim().to_string();
        self.s.rom = self.rom.inp.value().trim().to_string();
        self.s.conf = self.conf.inp.value().trim().to_string();
        self.s.driver = self.driver.choice().unwrap_or_else(|| "win95".into());
        self.s.ram_kb = engine::atoi(&self.ram.value()).clamp(0, 0x7000);
        self.s.master = self.master.value() as i32;
        self.s.dark = self.dark;
        self.s.win_w = self.win.w();
        self.s.win_h = self.win.h();
        self.s.banks = self.banks.iter().map(|b| (b.path.clone(), b.in_rom, b.midi_bank)).collect();
        self.s.save();
    }

    /// Re-apply colours that FLTK does not derive from the palette.
    fn restyle(&mut self) {
        let t = theme(self.dark);
        apply_theme(&t);
        let table = vec![
            StyleTableEntry { color: col(t.fg), font: Font::Courier, size: 12 },
            StyleTableEntry { color: col(t.warn), font: Font::CourierBold, size: 12 },
            StyleTableEntry { color: col(t.err), font: Font::CourierBold, size: 12 },
            StyleTableEntry { color: col(t.ok), font: Font::Courier, size: 12 },
        ];
        self.logv.set_highlight_data(self.stybuf.clone(), table);
        for c in &mut self.chans { c.set_selection_color(col(t.accent)); c.set_label_color(col(t.fg)); }
        self.play.set_color(col(t.ok));
        self.play.set_label_color(Color::White);
        self.prog.set_selection_color(col(t.accent));
        self.status.set_label_color(col(t.muted));
        self.refresh();
        app::redraw();
    }

    fn log(&mut self, line: &str) {
        let style = if line.starts_with("Warning") || line.starts_with("Note") { 'B' }
            else if line.starts_with("Error") || line.starts_with("Could not") { 'C' }
            else if line.starts_with("Done") || line.starts_with("Playback finished") || line.starts_with("Export finished") { 'D' }
            else { 'A' };
        // keep the buffers bounded (a long session must not grow forever)
        if self.logbuf.length() > 200_000 {
            let cut = 100_000;
            self.logbuf.remove(0, cut);
            self.stybuf.remove(0, cut);
        }
        let text = format!("{line}\n");
        self.logbuf.append(&text);
        self.stybuf.append(&style.to_string().repeat(text.len()));
        let n = self.logv.count_lines(0, self.logbuf.length(), true);
        self.logv.scroll(n, 0);
    }

    fn set_chip(f: &mut Frame, t: &Theme, lvl: Level, text: &str) {
        f.set_color(col(match lvl { Level::Ok => t.ok, Level::Warn => t.warn, Level::Info => t.muted }));
        f.set_label_color(Color::White);
        f.set_label(text);
    }

    /// Update banner and status chips from the current form contents.
    fn refresh(&mut self) {
        let t = theme(self.dark);
        let song = self.song.inp.value().trim().to_string();
        let rom = self.rom.inp.value().trim().to_string();
        let conf = self.conf.inp.value().trim().to_string();
        let song_ok = !song.is_empty() && Path::new(&song).is_file();
        let rom_ok = !rom.is_empty() && Path::new(&rom).is_file();
        let has_rom_bank = self.banks.iter().any(|b| b.in_rom);

        Self::set_chip(&mut self.song.chip, &t, if song_ok { Level::Ok } else { Level::Warn }, if song_ok { "found" } else if song.is_empty() { "needed" } else { "not found" });
        let (rl, rt) = if rom_ok { (Level::Ok, "found") } else if rom.is_empty() { (if self.banks.is_empty() || has_rom_bank { Level::Warn } else { Level::Info }, if has_rom_bank || self.banks.is_empty() { "needed" } else { "optional" }) } else { (Level::Warn, "not found") };
        Self::set_chip(&mut self.rom.chip, &t, rl, rt);
        let (cl, ct) = if conf.is_empty() { (Level::Info, "optional") } else if Path::new(&conf).is_file() { (Level::Ok, "found") } else { (Level::Warn, "not found") };
        Self::set_chip(&mut self.conf.chip, &t, cl, ct);

        let (lvl, msg) = if self.banks.is_empty() && !rom.is_empty() {
            (Level::Warn, "Only a Wave ROM is loaded: add a bank (SYNTHGM.SBK or 1mgm.sf2), otherwise every note is a test beep.  [Help]")
        } else if self.banks.is_empty() {
            (Level::Warn, "Add a Wave ROM (awe32.raw) and a bank (SYNTHGM.SBK / 1mgm.sf2) for the real AWE32 sound.  [Help]")
        } else if has_rom_bank && !rom_ok {
            (Level::Warn, "A ROM-description bank is loaded but the Wave ROM file is missing: ROM instruments will be silent.")
        } else if !song_ok {
            (Level::Info, "Drop a .mid or .xmi file here, or press Ctrl+O to choose a song.")
        } else {
            (Level::Ok, "Ready. Press Space or Play.")
        };
        self.banner.set_color(col(match lvl { Level::Ok => t.ok, Level::Warn => t.warn, Level::Info => t.info }));
        self.banner.set_label_color(Color::White);
        self.banner.set_label(&format!("  {msg}"));
        self.banner.redraw();
        let title = if song_ok { format!("{} - {}", base_name(&song), crate::APP_NAME) } else { crate::APP_NAME.to_string() };
        self.win.set_label(&title);
    }

    fn rebuild_list(&mut self, select: Option<usize>) {
        self.list.clear();
        for (i, b) in self.banks.iter().enumerate() {
            let nb = if b.midi_bank >= 0 { format!("   -> MIDI bank {}", b.midi_bank) } else { String::new() };
            self.list.add(&format!("{}.  [{}]  {}{}", i + 1, if b.in_rom { "ROM" } else { "RAM" }, base_name(&b.path).replace('@', "@@"), nb));
        }
        if let Some(i) = select.filter(|&i| i < self.banks.len()) { self.list.select(i as i32 + 1); }
    }

    fn add_bank(&mut self, path: String, force_rom: Option<bool>) {
        let is_rom = force_rom.unwrap_or_else(|| looks_like_rom_bank(&path));
        if self.banks.iter().any(|b| b.path == path && b.in_rom == is_rom) { self.log(&format!("Bank '{}' is already in the list.", base_name(&path))); return; }
        if self.banks.len() >= 32 { self.log("Warning: at most 32 banks can be loaded."); return; }
        if force_rom.is_none() && is_rom { self.log(&format!("'{}' has no samples of its own, so it was added as a ROM-description bank.", base_name(&path))); }
        self.banks.push(BankArg { path, in_rom: is_rom, midi_bank: -1 });
        let n = self.banks.len() - 1;
        self.rebuild_list(Some(n));
    }

    fn channel_mask(&self) -> u16 {
        self.chans.iter().enumerate().fold(0u16, |m, (i, c)| if c.value() { m | (1 << i) } else { m })
    }

    fn options(&self) -> Options {
        let mut o = Options::default();
        let (rom, conf) = (self.rom.inp.value().trim().to_string(), self.conf.inp.value().trim().to_string());
        if !rom.is_empty() { o.rom = Some(rom); }
        if !conf.is_empty() { o.conf = Some(conf); }
        o.banks = self.banks.clone();
        o.driver = Driver::from_name(&self.driver.choice().unwrap_or_else(|| "win95".into())).unwrap_or(Driver::Win95);
        o.ram_kb = engine::atoi(&self.ram.value()).clamp(0, 28672);
        o.master_volume = self.master.value() as i32;
        o.master_from_cmdline = o.master_volume != 127; // a conf master_volume applies unless the slider was moved
        o.channel_mask = self.channel_mask();
        o
    }

    fn set_running(&mut self, job: Option<Job>) {
        self.running = job;
        let idle = job.is_none();
        for b in [&mut self.play, &mut self.render, &mut self.export] { if idle { b.activate() } else { b.deactivate() } }
        if job == Some(Job::Play) { self.pause.activate() } else { self.pause.deactivate() }
        if idle { self.stop.deactivate() } else { self.stop.activate() }
        self.pause.set_label("@||  Pause");
        self.paused.store(false, Ordering::SeqCst);
        if idle { self.status.set_label("Idle"); }
    }

    fn start_job(&mut self, job: Job) {
        if self.running.is_some() { return; }
        let song = self.song.inp.value().trim().to_string();
        if job != Job::Export {
            if song.is_empty() || !Path::new(&song).is_file() { dialog::alert_default("Choose a song first (File > Open song, or drop a .mid / .xmi file)."); return; }
            let rom = self.rom.inp.value().trim().to_string();
            if !rom.is_empty() && !Path::new(&rom).is_file() { dialog::alert_default(&format!("The Wave ROM file was not found:\n{rom}")); return; }
            // a ROM alone gives only test-sine beeps; ask before playing
            if self.banks.is_empty() {
                let msg = format!("{}\n\nContinue anyway?", engine::NO_BANK_WARNING.trim_start_matches("Warning: "));
                if dialog::choice2_default(&msg, "Cancel", "Continue", "") != Some(1) { return; }
            }
        }
        let stem = Path::new(&song).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "output".into());
        let out = match job {
            Job::Render => match pick("Render to WAV", "*.wav", true, &song, Some(&format!("{stem}.wav"))) { Some(p) => Some(p), None => return },
            Job::Export => match pick("Export SF2", "*.sf2", true, &song, Some("awe32_banks.sf2")) { Some(p) => Some(p), None => return },
            Job::Play => None,
        };
        let opts = self.options();
        if job != Job::Export { self.s.push_recent(&song); build_menu(&mut self.menu, self.tx, &self.s.recent.clone(), self.dark); }
        self.save_settings();
        self.cancel.store(false, Ordering::SeqCst);
        self.prog.set_value(0.0);
        self.prog.set_label("0:00 / 0:00");
        self.set_running(Some(job));
        self.status.set_label("Loading...");
        let (cancel, paused, tx) = (self.cancel.clone(), self.paused.clone(), self.tx);
        self.worker = Some(std::thread::spawn(move || {
            let r = run_job(job, opts, &song, out.as_deref(), &cancel, &paused, tx);
            tx.send(Msg::Done(match r { Ok(m) => m, Err(e) if e == "cancelled" => "Stopped.".into(), Err(e) => format!("Error: {e}") }));
        }));
    }

    fn handle(&mut self, m: Msg) -> bool {
        match m {
            Msg::Log(s) => self.log(&s),
            Msg::Status(s) => self.status.set_label(&s),
            Msg::Progress { elapsed, total } => {
                self.last_dur = total;
                let f = if total > 0.0 { (elapsed / total).clamp(0.0, 1.0) } else { 0.0 };
                self.prog.set_value(f);
                self.prog.set_label(&format!("{} / {}", fmt_time(elapsed.min(total.max(elapsed))), fmt_time(total)));
            }
            Msg::Done(s) => {
                self.log(&s);
                if let Some(w) = self.worker.take() { let _ = w.join(); }
                self.set_running(None);
                if s.starts_with("Error") { self.status.set_label("Failed - see the log"); }
                else { self.prog.set_value(if s.starts_with("Stopped") { 0.0 } else { 1.0 }); }
            }
            Msg::Drop(text) => { self.dropped(&text); let _ = self.play.take_focus(); }
            Msg::Act(a) => return self.act(a),
        }
        true
    }

    fn dropped(&mut self, text: &str) {
        for p in dropped_paths(text) {
            let ext = Path::new(&p).extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
            match ext.as_str() {
                "mid" | "midi" | "xmi" => { self.song.inp.set_value(&p); self.log(&format!("Song: {p}")); }
                "raw" | "rom" | "bin" => { self.rom.inp.set_value(&p); self.log(&format!("Wave ROM: {p}")); }
                "sf2" | "sbk" | "mdi" => self.add_bank(p, None),
                "conf" | "txt" => { self.conf.inp.set_value(&p); self.log(&format!("Conf: {p}")); }
                _ => self.log(&format!("Warning: don't know what to do with '{}' (expected .mid .xmi .raw .sf2 .sbk .mdi .conf)", base_name(&p))),
            }
        }
        self.refresh();
    }

    /// Returns false to quit.
    fn act(&mut self, a: Act) -> bool {
        let song = self.song.inp.value();
        match a {
            Act::OpenSong => if let Some(p) = pick("Open song", "*.{mid,midi,xmi}", false, &song, None) { self.song.inp.set_value(&p); }
            Act::Recent(i) => if let Some(p) = self.s.recent.get(i as usize).cloned() { self.song.inp.set_value(&p); }
            Act::OpenRom => if let Some(p) = pick("Wave ROM", "*.{raw,rom,bin}", false, &self.rom.inp.value(), None) { self.rom.inp.set_value(&p); }
            Act::OpenConf => if let Some(p) = pick("Conf file", "*.{conf,txt}", false, &self.conf.inp.value(), None) { self.conf.inp.set_value(&p); }
            Act::AddBank => if let Some(p) = pick("Add bank", "*.{sf2,sbk,mdi}", false, &song, None) { self.add_bank(p, None); }
            Act::AddRomBank => if let Some(p) = pick("Add ROM-description bank", "*.{sf2,sbk}", false, &song, None) { self.add_bank(p, Some(true)); }
            Act::RemoveBank => { let v = self.list.value(); if v > 0 && (v as usize) <= self.banks.len() { self.banks.remove(v as usize - 1); self.rebuild_list(Some((v as usize).saturating_sub(2))); } }
            Act::BankUp | Act::BankDown => {
                let v = self.list.value() as usize;
                if v > 0 && v <= self.banks.len() {
                    let i = v - 1;
                    let j = if a == Act::BankUp { i.checked_sub(1) } else if i + 1 < self.banks.len() { Some(i + 1) } else { None };
                    if let Some(j) = j { self.banks.swap(i, j); self.rebuild_list(Some(j)); }
                }
            }
            Act::EditBank => {
                let v = self.list.value() as usize;
                if v > 0 && v <= self.banks.len() {
                    if let Some(n) = ask_bank_no(self.banks[v - 1].midi_bank) { self.banks[v - 1].midi_bank = n; self.rebuild_list(Some(v - 1)); }
                }
            }
            Act::PlayStop => if self.running.is_some() { self.cancel.store(true, Ordering::SeqCst); self.paused.store(false, Ordering::SeqCst); } else { self.start_job(Job::Play) },
            Act::Play => self.start_job(Job::Play),
            Act::Render => self.start_job(Job::Render),
            Act::Export => self.start_job(Job::Export),
            Act::Stop => { self.cancel.store(true, Ordering::SeqCst); self.paused.store(false, Ordering::SeqCst); }
            Act::Pause => if self.running == Some(Job::Play) {
                let p = !self.paused.load(Ordering::SeqCst);
                self.paused.store(p, Ordering::SeqCst);
                self.pause.set_label(if p { "@>  Resume" } else { "@||  Pause" });
                self.status.set_label(if p { "Paused" } else { "Playing" });
            },
            Act::ChAll => { for c in &mut self.chans { c.set_value(true); } }
            Act::ChNone => { for c in &mut self.chans { c.set_value(false); } }
            Act::ChInvert => { for c in &mut self.chans { let v = c.value(); c.set_value(!v); } }
            Act::ToggleTheme => { self.dark = !self.dark; self.restyle(); }
            Act::ClearLog => { self.logbuf.set_text(""); self.stybuf.set_text(""); }
            Act::Help => text_window("Setup guide", SETUP_HELP, 620, 460),
            Act::Changelog => text_window("Changelog", crate::CHANGELOG, 640, 480),
            Act::About => dialog::message_default(&format!("{}\n\nRust + FLTK port of AWE32Emu\nSound Blaster AWE32 / EMU8000 MIDI and XMI player\nChip core: snd_emu8k.c from 86Box\n\nGPL-2.0-or-later", crate::APP_NAME)),
            Act::Quit => return false,
            Act::Refresh => {}
        }
        self.refresh();
        // keep keyboard focus on Play so Space starts playback instead of typing a blank into a path field
        if matches!(a, Act::OpenSong | Act::OpenRom | Act::OpenConf | Act::AddBank | Act::AddRomBank | Act::Recent(_)) { let _ = self.play.take_focus(); }
        true
    }
}

pub fn run() {
    let app = app::App::default().with_scheme(app::Scheme::Gleam);
    let (tx, rx) = app::channel::<Msg>();
    let settings = Settings::load();
    let mut ui = build(tx, settings);
    ui.set_running(None);
    ui.win.show();
    let _ = ui.play.take_focus();
    ui.log(&format!("{} ready. Drop a song, the Wave ROM and a bank onto the window - see Help > Setup guide.", crate::APP_NAME));
    let mut keep = true;
    while keep && app.wait() {
        while let Some(m) = rx.recv() { if !ui.handle(m) { keep = false; } }
    }
    ui.cancel.store(true, Ordering::SeqCst);
    ui.paused.store(false, Ordering::SeqCst);
    ui.save_settings();
    if let Some(w) = ui.worker.take() { let _ = w.join(); }
}

// ------------------------------------------------------------ worker thread
/// Build a session and play / render / export. Runs on the worker thread.
fn run_job(job: Job, o: Options, song: &str, out: Option<&str>, cancel: &AtomicBool, paused: &AtomicBool, tx: app::Sender<Msg>) -> Result<String, String> {
    let mut log = |s: &str| tx.send(Msg::Log(s.to_string()));
    if let Job::Export = job {
        engine::build_session(&o, out, &mut log)?;
        return Ok("Export finished.".into());
    }
    let seq = midi::load_song(song)?;
    let total = seq.duration_secs();
    log(&format!("Loaded: {} ({} events, {} ticks per quarter note, {})", song, seq.events.len(), seq.tpq, fmt_time(total)));
    tx.send(Msg::Status("Loading banks...".into()));
    let mut sess = engine::build_session(&o, None, &mut log)?.ok_or("no session")?;
    match job {
        Job::Render => {
            let path = out.ok_or("no output file")?;
            log(&format!("Rendering to '{path}'..."));
            tx.send(Msg::Status("Rendering...".into()));
            let mut last = Instant::now();
            engine::render_wav(&mut sess, seq, path, cancel, &mut |_, _, elapsed| {
                if last.elapsed() >= Duration::from_millis(100) { last = Instant::now(); tx.send(Msg::Progress { elapsed, total }); }
                true
            })?;
            Ok(format!("Done: {path}"))
        }
        Job::Play => play(&mut sess, seq, total, cancel, paused, tx),
        Job::Export => unreachable!(),
    }
}

#[cfg(feature = "audio")]
fn play(sess: &mut engine::Session, seq: midi::Sequence, total: f64, cancel: &AtomicBool, paused: &AtomicBool, tx: app::Sender<Msg>) -> Result<String, String> {
    let dev = crate::audio::AudioOut::open(SAMPLE_RATE)
        .map_err(|e| format!("Could not open the audio output ({e}). Use Playback > Render WAV to write a file instead."))?;
    let mut sq = midi::Sequencer::new(seq);
    sq.set_trigger_mute(sess.conf.trigger_mute);
    let mut block = vec![0i16; FRAMES_PER_BUFFER * 2];
    let tail = ((TAIL_SECONDS * SAMPLE_RATE as f64) / FRAMES_PER_BUFFER as f64) as usize + 1;
    let mut tail_done = 0usize;
    tx.send(Msg::Log("Playing...".into()));
    tx.send(Msg::Status("Playing".into()));
    let mut last = Instant::now();
    while (sq.has_more_events() || tail_done < tail) && !cancel.load(Ordering::Relaxed) {
        // paused: stop rendering; the device queue drains to silence, state is kept
        while paused.load(Ordering::Relaxed) && !cancel.load(Ordering::Relaxed) { std::thread::sleep(Duration::from_millis(30)); }
        if !sq.has_more_events() { tail_done += 1; }
        sq.render_block(&mut sess.synth, &mut block, FRAMES_PER_BUFFER, SAMPLE_RATE);
        if !dev.write(&block) { return Err("audio stream closed".into()); }
        if last.elapsed() >= Duration::from_millis(100) { last = Instant::now(); tx.send(Msg::Progress { elapsed: sq.elapsed_secs(), total }); }
    }
    dev.close();
    Ok(if cancel.load(Ordering::Relaxed) { "Stopped.".into() } else { "Playback finished.".into() })
}

#[cfg(not(feature = "audio"))]
fn play(_: &mut engine::Session, _: midi::Sequence, _: f64, _: &AtomicBool, _: &AtomicBool, _: app::Sender<Msg>) -> Result<String, String> {
    Err("this build has no live audio; use Render WAV".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn time_format() { assert_eq!(fmt_time(0.0), "0:00"); assert_eq!(fmt_time(75.9), "1:15"); assert_eq!(fmt_time(f64::NAN), "0:00"); assert_eq!(fmt_time(-3.0), "0:00"); }
    #[test]
    fn drop_uris() {
        let v = dropped_paths("file:///home/u/My%20Song.mid\nC:\\x\\a.sf2\n\n");
        assert_eq!(v[1], "C:\\x\\a.sf2");
        if !cfg!(windows) { assert_eq!(v[0], "/home/u/My Song.mid"); }
        assert_eq!(percent_decode("%zz%4"), "%zz%4");
    }
}
