// awe32emu_rs v1.2.0 — settings.rs
// Tiny key=value settings file for the GUI (no dependencies): remembers the
// ROM, banks, driver, RAM, master volume, theme, window size and recent songs.
// Reads are size-capped and every value is range-checked; a damaged file just
// falls back to defaults. SPDX-License-Identifier: GPL-2.0-or-later

use std::path::PathBuf;

const MAX_BYTES: u64 = 64 * 1024;
const MAX_RECENT: usize = 8;

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub rom: String,
    pub conf: String,
    pub song: String,
    pub driver: String,
    pub ram_kb: i32,
    pub master: i32,
    pub dark: bool,
    pub show_log: bool,
    pub win_w: i32,
    pub win_h: i32,
    /// (path, in_rom, midi_bank) — midi_bank -1 = as stored
    pub banks: Vec<(String, bool, i32)>,
    pub recent: Vec<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { rom: String::new(), conf: String::new(), song: String::new(), driver: "win95".into(), ram_kb: 8192,
            master: 127, dark: true, show_log: true, win_w: 940, win_h: 700, banks: Vec::new(), recent: Vec::new() }
    }
}

/// `%APPDATA%\awe32emu_rs`, `$XDG_CONFIG_HOME/awe32emu_rs` or `~/.config/awe32emu_rs`.
pub fn config_path() -> Option<PathBuf> {
    let base = std::env::var_os("APPDATA").map(PathBuf::from)
        .or_else(|| std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from))
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("awe32emu_rs").join("settings.ini"))
}

impl Settings {
    pub fn parse(text: &str) -> Settings {
        let mut s = Settings::default();
        for line in text.lines().take(200) {
            let Some((k, v)) = line.split_once('=') else { continue };
            let v = v.trim();
            match k.trim() {
                "rom" => s.rom = v.into(),
                "conf" => s.conf = v.into(),
                "song" => s.song = v.into(),
                "driver" if matches!(v, "win95" | "dos" | "sdk") => s.driver = v.into(),
                "ram" => if let Ok(n) = v.parse::<i32>() { s.ram_kb = n.clamp(0, 0x7000) },
                "master" => if let Ok(n) = v.parse::<i32>() { s.master = n.clamp(0, 127) },
                "dark" => s.dark = v != "0",
                "log" => s.show_log = v != "0",
                "win" => if let Some((w, h)) = v.split_once('x') {
                    if let (Ok(w), Ok(h)) = (w.parse::<i32>(), h.parse::<i32>()) { s.win_w = w.clamp(880, 4000); s.win_h = h.clamp(640, 3000); }
                },
                // bank=R|N|path  (R = ROM description bank, A = RAM bank; N = MIDI bank or -1)
                "bank" => {
                    let mut it = v.splitn(3, '|');
                    if let (Some(t), Some(n), Some(p)) = (it.next(), it.next(), it.next()) {
                        if !p.is_empty() && s.banks.len() < 32 { s.banks.push((p.into(), t == "R", n.parse().unwrap_or(-1))); }
                    }
                }
                "recent" => if !v.is_empty() && s.recent.len() < MAX_RECENT { s.recent.push(v.into()) },
                _ => {}
            }
        }
        s
    }

    pub fn render(&self) -> String {
        // values containing a newline would corrupt the format; strip them
        let c = |x: &str| x.replace(['\n', '\r'], "");
        let mut o = String::from("# awe32emu_rs settings\n");
        o += &format!("rom={}\nconf={}\nsong={}\ndriver={}\nram={}\nmaster={}\ndark={}\nlog={}\nwin={}x{}\n",
            c(&self.rom), c(&self.conf), c(&self.song), self.driver, self.ram_kb, self.master, self.dark as i32, self.show_log as i32, self.win_w, self.win_h);
        for (p, rom, n) in &self.banks { o += &format!("bank={}|{}|{}\n", if *rom { 'R' } else { 'A' }, n, c(p)); }
        for r in self.recent.iter().take(MAX_RECENT) { o += &format!("recent={}\n", c(r)); }
        o
    }

    pub fn load() -> Settings {
        let Some(p) = config_path() else { return Settings::default() };
        match std::fs::metadata(&p) {
            Ok(m) if m.len() <= MAX_BYTES => std::fs::read_to_string(&p).map(|t| Settings::parse(&t)).unwrap_or_default(),
            _ => Settings::default(),
        }
    }

    /// Best effort; a read-only profile must never stop the program.
    pub fn save(&self) {
        let Some(p) = config_path() else { return };
        if let Some(d) = p.parent() { let _ = std::fs::create_dir_all(d); }
        let tmp = p.with_extension("tmp");
        if std::fs::write(&tmp, self.render()).is_ok() { let _ = std::fs::rename(&tmp, &p); }
    }

    /// Most-recent-first list without duplicates.
    pub fn push_recent(&mut self, path: &str) {
        self.recent.retain(|r| r != path);
        self.recent.insert(0, path.to_string());
        self.recent.truncate(MAX_RECENT);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn roundtrip() {
        let mut s = Settings::default();
        s.rom = "C:\\a b\\awe32.raw".into(); s.ram_kb = 4096; s.master = 90; s.dark = false; s.show_log = false;
        s.banks = vec![("x/SYNTHGM.SBK".into(), false, -1), ("1mgm.sf2".into(), true, 3)];
        s.push_recent("a.mid"); s.push_recent("b.mid"); s.push_recent("a.mid");
        assert_eq!(Settings::parse(&s.render()), s);
        assert_eq!(s.recent, vec!["a.mid", "b.mid"]);
    }
    #[test]
    fn garbage_is_harmless() {
        let s = Settings::parse("ram=99999999\nmaster=-5\ndriver=evil\nwin=1x1\nbank=bad\n\u{0}\u{1}=\n");
        assert_eq!((s.ram_kb, s.master, s.driver.as_str(), s.win_w, s.win_h, s.banks.len()), (0x7000, 0, "win95", 880, 640, 0));
    }
}
