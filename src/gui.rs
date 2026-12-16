// awe32emu_rs v1.0.2 — gui.rs
// FLTK front end. All synthesis runs on one worker thread; the UI thread only
// receives messages over an fltk channel (log lines, progress, done), so the
// window never blocks. Stop is a shared AtomicBool checked once per block.
// SPDX-License-Identifier: GPL-2.0-or-later

use crate::engine::{self, BankArg, Options, FRAMES_PER_BUFFER, SAMPLE_RATE, TAIL_SECONDS};
use crate::midi;
use crate::tables::Driver;
use fltk::{
    app, browser::HoldBrowser, button::{Button, CheckButton}, dialog, enums::{Align, Color, FrameType},
    frame::Frame, group::Group, input::{Input, IntInput}, menu::Choice, misc::Progress, prelude::*,
    text::{TextBuffer, TextDisplay}, valuator::HorValueSlider, window::Window,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::thread::JoinHandle;

#[derive(Clone)]
enum Msg { Log(String), Progress(f64), Done(String) }

#[derive(Clone, Copy)]
enum Job { Play, Render, Export }

fn pick(title: &str, filter: &str, save: bool) -> Option<String> {
    let mut d = dialog::NativeFileChooser::new(if save { dialog::NativeFileChooserType::BrowseSaveFile } else { dialog::NativeFileChooserType::BrowseFile });
    d.set_title(title);
    d.set_filter(filter);
    if save { d.set_option(dialog::NativeFileChooserOptions::SaveAsConfirm); }
    d.show();
    let p = d.filename();
    let s = p.to_string_lossy().to_string();
    if s.is_empty() { None } else { Some(s) }
}

/// Ask for an optional MIDI bank number (CC0) to load the bank into: `path@N`.
fn with_bank_no(p: String) -> String {
    match dialog::input_default("Load as MIDI bank number (empty = as stored in the file):", "") {
        Some(n) if !n.trim().is_empty() && n.trim().bytes().all(|b| b.is_ascii_digit()) && n.trim().len() <= 5 => format!("{p}@{}", n.trim()),
        _ => p,
    }
}

/// Labelled text field with a "..." browse button.
fn file_row(y: i32, label: &str, filter: &'static str) -> Input {
    let inp = Input::new(110, y, 440, 26, None);
    let mut lbl = Frame::new(2, y, 104, 26, None);
    lbl.set_label(label);
    lbl.set_align(Align::Right | Align::Inside);
    let mut b = Button::new(556, y, 34, 26, "...");
    let mut i2 = inp.clone();
    let t = label.to_string();
    b.set_callback(move |_| if let Some(p) = pick(&t, filter, false) { i2.set_value(&p) });
    inp
}

pub fn run() {
    let app = app::App::default().with_scheme(app::Scheme::Gtk);
    let (tx, rx) = app::channel::<Msg>();
    let mut win = Window::new(100, 100, 600, 640, None);
    win.set_label(crate::APP_NAME);

    let song = file_row(10, "Song", "*.{mid,midi,xmi}");
    let rom = file_row(42, "Wave ROM", "*.{raw,rom,bin}");
    let conf = file_row(74, "Conf", "*.{conf,txt}");

    Frame::new(10, 106, 98, 22, "Banks").set_align(Align::Right | Align::Inside);
    let banks = HoldBrowser::new(110, 106, 440, 92, None);
    let mut add_sf = Button::new(556, 106, 34, 22, "+");
    add_sf.set_tooltip("Add a bank (.sf2/.sbk/.mdi)");
    let mut add_rb = Button::new(556, 130, 34, 22, "+R");
    add_rb.set_tooltip("Add a ROM-describing bank (e.g. 1mgm.sf2)");
    let mut del_b = Button::new(556, 154, 34, 22, "-");
    del_b.set_tooltip("Remove the selected bank");
    // each line: "[ROM] path@N" — parsed back with split_bank
    {
        let mut b = banks.clone();
        add_sf.set_callback(move |_| if let Some(p) = pick("Add bank", "*.{sf2,sbk,mdi}", false) { b.add(&with_bank_no(p)) });
        let mut b = banks.clone();
        add_rb.set_callback(move |_| if let Some(p) = pick("Add ROM bank", "*.{sf2,sbk}", false) { b.add(&format!("[ROM] {}", with_bank_no(p))) });
        let mut b = banks.clone();
        del_b.set_callback(move |_| { let v = b.value(); if v > 0 { b.remove(v) } });
    }

    let mut driver = Choice::new(110, 206, 120, 26, "Driver");
    driver.add_choice("win95|dos|sdk");
    driver.set_value(0);
    let mut ram = IntInput::new(300, 206, 80, 26, "RAM KB");
    ram.set_value("8192");
    Frame::new(388, 206, 66, 26, "Master").set_align(Align::Right | Align::Inside);
    let mut master = HorValueSlider::new(456, 206, 134, 26, None);
    master.set_tooltip("Master volume 0..127 (AIL sequencer master)");
    master.set_bounds(0.0, 127.0);
    master.set_step(1.0, 1);
    master.set_value(127.0);

    let mut g = Group::new(110, 242, 480, 56, None);
    g.set_frame(FrameType::EngravedBox);
    let mut chans: Vec<CheckButton> = Vec::new();
    for c in 0..16 {
        let (col, row) = (c % 8, c / 8);
        let mut cb = CheckButton::new(116 + col * 59, 246 + row * 25, 56, 22, None);
        cb.set_label(&format!("{}", c + 1));
        cb.set_checked(true);
        chans.push(cb);
    }
    g.end();
    Frame::new(10, 242, 98, 22, "Channels").set_align(Align::Right | Align::Inside);

    let mut play = Button::new(110, 308, 100, 30, "@> Play");
    let mut stop = Button::new(216, 308, 100, 30, "Stop");
    let mut render = Button::new(322, 308, 130, 30, "Render WAV...");
    let mut export = Button::new(458, 308, 132, 30, "Export SF2...");
    let mut prog = Progress::new(110, 346, 480, 20, None);
    prog.set_minimum(0.0);
    prog.set_maximum(1.0);
    prog.set_selection_color(Color::from_rgb(70, 130, 180));

    let mut logbuf = TextBuffer::default();
    let mut logv = TextDisplay::new(10, 374, 580, 256, None);
    logv.set_buffer(logbuf.clone());
    logv.set_text_font(fltk::enums::Font::Courier);
    logv.set_text_size(12);
    win.end();
    win.make_resizable(true);
    win.show();

    let cancel = Arc::new(AtomicBool::new(false));
    let mut worker: Option<JoinHandle<()>> = None;

    // Snapshot of the form as engine Options.
    let collect = {
        let (rom, conf, banks, driver, ram, master) = (rom.clone(), conf.clone(), banks.clone(), driver.clone(), ram.clone(), master.clone());
        let chans = chans.clone();
        move || -> Options {
            let mut o = Options::default();
            if !rom.value().trim().is_empty() { o.rom = Some(rom.value().trim().to_string()); }
            if !conf.value().trim().is_empty() { o.conf = Some(conf.value().trim().to_string()); }
            for i in 1..=banks.size() {
                let line = banks.text(i).unwrap_or_default();
                let (in_rom, rest) = match line.strip_prefix("[ROM] ") { Some(r) => (true, r.to_string()), None => (false, line) };
                let (path, midi_bank) = engine::split_bank(&rest);
                o.banks.push(BankArg { path, in_rom, midi_bank });
            }
            o.driver = Driver::from_name(&driver.choice().unwrap_or_else(|| "win95".into())).unwrap_or(Driver::Win95);
            o.ram_kb = engine::atoi(&ram.value()).clamp(0, 28672);
            o.master_volume = master.value() as i32;
            o.master_from_cmdline = o.master_volume != 127; // conf master_volume applies unless the slider was moved
            o.channel_mask = chans.iter().enumerate().fold(0u16, |m, (i, c)| if c.is_checked() { m | (1 << i) } else { m });
            o
        }
    };

    let start_job = {
        let song = song.clone();
        let cancel = cancel.clone();
        move |job: Job, worker: &mut Option<JoinHandle<()>>| {
            if worker.as_ref().is_some_and(|w| !w.is_finished()) {
                dialog::alert_default("A job is already running; press Stop first.");
                return;
            }
            let opts = collect();
            let song_path = song.value().trim().to_string();
            if !matches!(job, Job::Export) && song_path.is_empty() { dialog::alert_default("Choose a song first."); return; }
            // v1.0.2: validate before any file picker; a ROM alone gives only test-sine beeps; ask before playing.
            if !matches!(job, Job::Export) && opts.banks.is_empty() {
                let msg = format!("{}\n\nContinue anyway?", engine::NO_BANK_WARNING.trim_start_matches("Warning: "));
                // choice2_default: 0 = first button; None = dialog closed.
                if dialog::choice2_default(&msg, "Cancel", "Continue", "") != Some(1) { return; }
            }
            let out = match job {
                Job::Render => match pick("Render to WAV", "*.wav", true) { Some(p) => Some(p), None => return },
                Job::Export => match pick("Export SF2", "*.sf2", true) { Some(p) => Some(p), None => return },
                Job::Play => None,
            };
            cancel.store(false, Ordering::SeqCst);
            let cancel = cancel.clone();
            *worker = Some(std::thread::spawn(move || {
                let r = run_job(job, opts, &song_path, out.as_deref(), &cancel, tx);
                tx.send(Msg::Done(match r { Ok(m) => m, Err(e) if e == "cancelled" => "Stopped.".into(), Err(e) => format!("Error: {e}") }));
            }));
        }
    };

    // Buttons only post a job; the UI loop starts it (keeps borrows simple).
    let pending: Rc<Cell<Option<Job>>> = Rc::new(Cell::new(None));
    for (btn, job) in [(&mut play, Job::Play), (&mut render, Job::Render), (&mut export, Job::Export)] {
        let p = pending.clone();
        btn.set_callback(move |_| p.set(Some(job)));
    }
    {
        let c = cancel.clone();
        stop.set_callback(move |_| c.store(true, Ordering::SeqCst));
    }
    let append = |buf: &mut TextBuffer, v: &mut TextDisplay, s: &str| {
        buf.append(s);
        buf.append("\n");
        v.scroll(v.count_lines(0, buf.length(), true), 0);
    };

    while app.wait() {
        while let Some(m) = rx.recv() {
            match m {
                Msg::Log(s) => append(&mut logbuf, &mut logv, &s),
                Msg::Progress(p) => prog.set_value(p.clamp(0.0, 1.0)),
                Msg::Done(s) => { append(&mut logbuf, &mut logv, &s); prog.set_value(0.0); }
            }
        }
        if let Some(j) = pending.take() { start_job(j, &mut worker); }
    }
    cancel.store(true, Ordering::SeqCst);
    if let Some(w) = worker { let _ = w.join(); }
}

/// Worker thread body: build a session and play / render / export.
fn run_job(job: Job, o: Options, song: &str, out: Option<&str>, cancel: &AtomicBool, tx: app::Sender<Msg>) -> Result<String, String> {
    let mut log = |s: &str| tx.send(Msg::Log(s.to_string()));
    if let Job::Export = job {
        engine::build_session(&o, out, &mut log)?;
        return Ok("Export finished.".into());
    }
    let seq = midi::load_song(song)?;
    log(&format!("Loaded: {song} ({} events, {} ticks per quarter note)", seq.events.len(), seq.tpq));
    let mut sess = engine::build_session(&o, None, &mut log)?.ok_or("no session")?;
    match job {
        Job::Render => {
            let path = out.ok_or("no output file")?;
            log(&format!("Rendering to '{path}'..."));
            let mut last = 0usize;
            engine::render_wav(&mut sess, seq, path, cancel, &mut |done, total| {
                // throttle: one UI message per ~1% of events
                if total > 0 && (done - last) * 100 >= total { last = done; tx.send(Msg::Progress(done as f64 / total as f64)); }
                true
            })?;
            Ok(format!("Done: {path}"))
        }
        Job::Play => play(&mut sess, seq, cancel, tx),
        Job::Export => unreachable!(),
    }
}

#[cfg(feature = "audio")]
fn play(sess: &mut engine::Session, seq: midi::Sequence, cancel: &AtomicBool, tx: app::Sender<Msg>) -> Result<String, String> {
    let dev = crate::audio::AudioOut::open(SAMPLE_RATE)?;
    let mut sq = midi::Sequencer::new(seq);
    sq.set_trigger_mute(sess.conf.trigger_mute);
    let total = sq.event_count().max(1);
    let mut block = vec![0i16; FRAMES_PER_BUFFER * 2];
    let tail = ((TAIL_SECONDS * SAMPLE_RATE as f64) / FRAMES_PER_BUFFER as f64) as usize + 1;
    let (mut tail_done, mut n) = (0usize, 0usize);
    tx.send(Msg::Log("Playing...".into()));
    while (sq.has_more_events() || tail_done < tail) && !cancel.load(Ordering::Relaxed) {
        if !sq.has_more_events() { tail_done += 1; }
        sq.render_block(&mut sess.synth, &mut block, FRAMES_PER_BUFFER, SAMPLE_RATE);
        if !dev.write(&block) { return Err("audio stream closed".into()); }
        n += 1;
        if n % 8 == 0 { tx.send(Msg::Progress(sq.events_done() as f64 / total as f64)); }
    }
    dev.close();
    Ok(if cancel.load(Ordering::Relaxed) { "Stopped.".into() } else { "Playback finished.".into() })
}

#[cfg(not(feature = "audio"))]
fn play(_: &mut engine::Session, _: midi::Sequence, _: &AtomicBool, _: app::Sender<Msg>) -> Result<String, String> {
    Err("this build has no live audio; use Render WAV".into())
}
