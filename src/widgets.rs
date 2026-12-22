// awe32emu_rs v1.2.0 — widgets.rs
// Flat, theme-aware FLTK widgets (buttons, channel pads, progress bar).
// Colours are read at draw time, so switching theme only needs a redraw.
// SPDX-License-Identifier: GPL-2.0-or-later

use fltk::{app, button::{Button, ToggleButton}, draw, enums::{Align, Color, Cursor, Event, Font, FrameType}, frame::Frame, menu::Choice, prelude::*};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

thread_local! { static DARK: Cell<bool> = const { Cell::new(true) }; }

#[derive(Clone, Copy)]
pub struct Theme {
    pub bg: Color, pub card: Color, pub border: Color, pub field: Color, pub hover: Color,
    pub fg: Color, pub muted: Color, pub accent: Color, pub ok: Color, pub warn: Color, pub err: Color,
}

const fn rgb(r: u8, g: u8, b: u8) -> (u8, u8, u8) { (r, g, b) }
fn c(v: (u8, u8, u8)) -> Color { Color::from_rgb(v.0, v.1, v.2) }

pub fn theme() -> Theme {
    let p: [(u8, u8, u8); 11] = if DARK.get() {
        [rgb(20, 22, 27), rgb(30, 33, 40), rgb(52, 57, 69), rgb(20, 22, 28), rgb(43, 47, 58),
         rgb(230, 232, 238), rgb(143, 150, 166), rgb(70, 128, 246), rgb(56, 190, 122), rgb(232, 170, 60), rgb(240, 104, 104)]
    } else {
        [rgb(240, 242, 246), rgb(255, 255, 255), rgb(212, 216, 226), rgb(243, 245, 249), rgb(232, 236, 244),
         rgb(27, 31, 40), rgb(98, 106, 122), rgb(37, 99, 235), rgb(20, 132, 76), rgb(166, 100, 0), rgb(196, 48, 48)]
    };
    Theme { bg: c(p[0]), card: c(p[1]), border: c(p[2]), field: c(p[3]), hover: c(p[4]), fg: c(p[5]), muted: c(p[6]),
            accent: c(p[7]), ok: c(p[8]), warn: c(p[9]), err: c(p[10]) }
}

/// Select the theme and update FLTK's global palette (used by dialogs and menus).
pub fn set_dark(dark: bool) {
    DARK.set(dark);
    let t = theme();
    let split = |x: Color| x.to_rgb();
    let (r, g, b) = split(t.bg); app::background(r, g, b);
    let (r, g, b) = split(t.field); app::background2(r, g, b);
    let (r, g, b) = split(t.fg); app::foreground(r, g, b);
    let (r, g, b) = split(t.accent); app::set_color(Color::Selection, r, g, b);
}

/// What a widget is painted on; needed to clear its rounded corners.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum On { Card }
fn surface(on: On) -> Color { match on { On::Card => theme().card } }

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind { Primary, Normal, Ghost }

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Icon { None, Play, Pause, Stop }

fn blend(a: Color, b: Color, t: f64) -> Color {
    let (x, y) = (a.to_rgb(), b.to_rgb());
    let m = |p: u8, q: u8| (p as f64 + (q as f64 - p as f64) * t).round() as u8;
    Color::from_rgb(m(x.0, y.0), m(x.1, y.1), m(x.2, y.2))
}

/// Shared painter for every clickable surface.
#[allow(clippy::too_many_arguments)]
fn paint(x: i32, y: i32, w: i32, h: i32, label: &str, on: On, fill: Color, text: Color, edge: Option<Color>, icon: Icon, focus: bool, size: i32) {
    draw::draw_rect_fill(x, y, w, h, surface(on));
    draw::set_draw_color(fill);
    draw::draw_rounded_rectf(x, y, w, h, 5);
    if let Some(e) = if focus { Some(theme().accent) } else { edge } {
        draw::set_draw_color(e);
        draw::draw_rounded_rect(x, y, w, h, 5);
    }
    draw::set_font(if icon != Icon::None || fill == theme().accent { Font::HelveticaBold } else { Font::Helvetica }, size);
    draw::set_draw_color(text);
    let tw = draw::width(label).ceil() as i32;
    let iw = if icon == Icon::None { 0 } else { 17 };
    let mut cx = x + (w - tw - iw).max(0) / 2;
    let cy = y + h / 2;
    match icon {
        Icon::Play => { draw::begin_polygon(); draw::vertex(cx as f64, (cy - 6) as f64); draw::vertex((cx + 10) as f64, cy as f64); draw::vertex(cx as f64, (cy + 6) as f64); draw::end_polygon(); }
        Icon::Pause => { draw::draw_rectf(cx, cy - 6, 4, 12); draw::draw_rectf(cx + 7, cy - 6, 4, 12); }
        Icon::Stop => draw::draw_rectf(cx, cy - 5, 11, 11),
        Icon::None => {}
    }
    cx += iw;
    draw::draw_text2(label, cx, y, tw + 2, h, Align::Left | Align::Inside);
}

fn has_focus<W: WidgetExt>(w: &W) -> bool { app::focus().is_some_and(|f| f.as_widget_ptr() == w.as_widget_ptr()) }

fn hover<W: WidgetBase>(w: &mut W) -> Rc<Cell<bool>> {
    let h = Rc::new(Cell::new(false));
    let flag = h.clone();
    w.handle(move |b, ev| match ev {
        Event::Enter | Event::Leave => {
            flag.set(ev == Event::Enter);
            if let Some(mut win) = b.window() { win.set_cursor(if ev == Event::Enter && b.active() { Cursor::Hand } else { Cursor::Default }); }
            b.redraw();
            true
        }
        _ => false,
    });
    h
}

/// Flat push button. The label stays a normal FLTK label, so `set_label` works.
pub fn button(label: &str, kind: Kind, on: On, icon: Icon) -> Button {
    let mut b = Button::default().with_label(label);
    b.set_frame(FrameType::NoBox);
    let h = hover(&mut b);
    b.draw(move |b| {
        let t = theme();
        let live = b.active();
        let down = b.value();
        let (mut fill, mut text, edge) = match kind {
            Kind::Primary => (t.accent, Color::from_rgb(255, 255, 255), None),
            Kind::Normal => (t.field, t.fg, Some(t.border)),
            Kind::Ghost => (surface(on), t.muted, None),
        };
        if !live { text = blend(t.muted, surface(on), 0.35); fill = if kind == Kind::Ghost { fill } else { t.field }; }
        else if down { fill = blend(fill, t.fg, 0.18); }
        else if h.get() { fill = if kind == Kind::Primary { blend(fill, t.fg, 0.10) } else { t.hover }; if kind == Kind::Ghost { text = t.fg; } }
        let edge = if live { edge } else if kind == Kind::Ghost { None } else { Some(t.border) };
        paint(b.x(), b.y(), b.w(), b.h(), &b.label(), on, fill, text, edge, icon, live && has_focus(b), 13);
    });
    b
}

/// MIDI channel pad: filled when the channel is audible.
pub fn pad(label: &str) -> ToggleButton {
    let mut b = ToggleButton::default().with_label(label);
    b.set_frame(FrameType::NoBox);
    b.clear_visible_focus();
    let h = hover(&mut b);
    b.draw(move |b| {
        let t = theme();
        let (fill, text, edge) = if b.value() { (blend(t.card, t.accent, if h.get() { 0.45 } else { 0.30 }), t.fg, t.accent) }
                                 else { (if h.get() { t.hover } else { t.field }, t.muted, t.border) };
        paint(b.x(), b.y(), b.w(), b.h(), &b.label(), On::Card, fill, text, Some(edge), Icon::None, false, 12);
    });
    b
}

/// Playback position: a slim bar with elapsed time left and total time right.
#[derive(Clone)]
pub struct Timeline { frame: Frame, state: Rc<RefCell<(f64, String, String)>> }

impl Timeline {
    pub fn new() -> Timeline {
        let state = Rc::new(RefCell::new((0.0, "0:00".to_string(), "0:00".to_string())));
        let mut frame = Frame::default();
        let s = state.clone();
        frame.draw(move |f| {
            let t = theme();
            let (frac, a, b) = s.borrow().clone();
            let (x, y, w, h) = (f.x(), f.y(), f.w(), f.h());
            draw::draw_rect_fill(x, y, w, h, t.card);
            draw::set_font(Font::Courier, 12);
            draw::set_draw_color(t.muted);
            draw::draw_text2(&a, x, y, 48, h, Align::Right | Align::Inside);
            draw::draw_text2(&b, x + w - 48, y, 48, h, Align::Left | Align::Inside);
            let (bx, bw, by) = (x + 56, (w - 112).max(10), y + h / 2 - 3);
            draw::set_draw_color(t.border);
            draw::draw_rounded_rectf(bx, by, bw, 6, 3);
            let fill = (bw as f64 * frac).round() as i32;
            if fill >= 6 {
                draw::set_draw_color(t.accent);
                draw::draw_rounded_rectf(bx, by, fill, 6, 3);
            }
        });
        Timeline { frame, state }
    }
    pub fn set(&mut self, frac: f64, elapsed: &str, total: &str) {
        *self.state.borrow_mut() = (if frac.is_finite() { frac.clamp(0.0, 1.0) } else { 0.0 }, elapsed.into(), total.into());
        self.frame.redraw();
    }
    pub fn set_frac(&mut self, frac: f64) {
        self.state.borrow_mut().0 = frac.clamp(0.0, 1.0);
        self.frame.redraw();
    }
}

/// Flat drop-down: FLTK still handles the pop-up menu, we only paint the closed box.
pub fn select() -> Choice {
    let mut ch = Choice::default();
    ch.set_frame(FrameType::NoBox);
    ch.draw(|ch| {
        let t = theme();
        let (x, y, w, h) = (ch.x(), ch.y(), ch.w(), ch.h());
        draw::draw_rect_fill(x, y, w, h, t.card);
        draw::set_draw_color(t.field);
        draw::draw_rounded_rectf(x, y, w, h, 5);
        draw::set_draw_color(if has_focus(ch) { t.accent } else { t.border });
        draw::draw_rounded_rect(x, y, w, h, 5);
        draw::set_font(Font::Helvetica, 12);
        draw::set_draw_color(t.fg);
        draw::draw_text2(&ch.choice().unwrap_or_default(), x + 8, y, w - 30, h, Align::Left | Align::Inside);
        let (cx, cy) = (x + w - 15, y + h / 2);
        draw::set_draw_color(t.muted);
        draw::draw_line(cx - 4, cy - 2, cx, cy + 2);
        draw::draw_line(cx, cy + 2, cx + 4, cy - 2);
    });
    ch
}
