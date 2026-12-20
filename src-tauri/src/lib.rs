//! Tapline: run a sequence of clicks and keys, repeat it, and optionally start it
//! automatically when a spot on screen turns a chosen color.

mod input;
mod pixel;
mod uia;

use enigo::{Button, Coordinate, Direction, Enigo, Key, Keyboard, Mouse, Settings as EnigoSettings};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, State, WebviewUrl, WebviewWindowBuilder, WindowEvent, Wry};
use tauri_plugin_autostart::ManagerExt as _;
use tauri_plugin_global_shortcut::{Code, GlobalShortcutExt, Shortcut, ShortcutState};
use tauri_plugin_notification::NotificationExt;
use tauri_plugin_clipboard_manager::ClipboardExt;
use tauri_plugin_opener::OpenerExt;

// ---------------------------------------------------------------- settings

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
struct Step {
    kind: String, // "click" | "key" | "text" | "wait"
    x: Option<i32>,
    y: Option<i32>,
    button: String, // "left" | "right" | "double"
    key: String,
    mods: Vec<String>,
    text: String,
    secs: f64,
    delay: f64, // pause after this step
    travel_ms: u32, // time for the mouse to glide to the spot; 0 = jump
    verify: bool,     // click steps: make sure the screen changed, retry if not
    retries: u32,     // extra tries
    verify_secs: f64, // how long to wait for a change
}

impl Default for Step {
    fn default() -> Self {
        Step {
            kind: "click".into(),
            x: None,
            y: None,
            button: "left".into(),
            key: "Enter".into(),
            mods: vec![],
            text: String::new(),
            secs: 1.0,
            delay: 0.3,
            travel_ms: 0,
            verify: false,
            retries: 2,
            verify_secs: 2.0,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
struct Watch {
    x: Option<i32>,
    y: Option<i32>,
    w: i32,
    h: i32,
    color: Option<[u8; 3]>, // 1.1 single-spot trigger, kept for older settings
    grid: Vec<[u8; 3]>,     // small picture of the snapshot
    gw: u32,
    gh: u32,
    mode: String,   // "match" = looks like the snapshot, "change" = differs from it
    tolerance: u32, // % of the area that may differ, 1..100
    cooldown: f64,  // seconds
    // what Watch does when it fires (its own workflow, separate from the Steps tab)
    action: String,      // "center" = click the middle of the area, "spot" = click spot_x/spot_y, "steps" = run the Steps tab
    spot_x: Option<i32>,
    spot_y: Option<i32>,
    button: String,      // "left" | "right" | "double"
    travel_ms: u32,      // mouse travel time to the click
    key_after: String,   // key to press after the click, "" for none
    key_delay_ms: u32,   // pause between the click and the key
    // where to look: "anywhere" = search every screen for the snapshot, "spot" = only the snipped area
    scope: Option<String>,
    tpl: Vec<[u8; 3]>, // snapshot at half size, for searching the screens
    tw: u32,
    th: u32,
    tscale: f64, // Windows: scaling of the screen the snapshot was taken on
    // "Button by name" (Windows): find the button through UI Automation, watch one pixel of it
    name: String,             // part of the button's name, e.g. "New leads"
    ready: String,            // "yellow" | "orange" | "red" | "green" | "blue" | "picked" | "change"
    ready_color: Option<[u8; 3]>,
    gap_ms: u32,              // at most one press this often
    wait_min: u32,            // wait after pressing, before Confirm / Enter
    wait_max: u32,
    confirm: String,          // button to press next, "" for none
    confirm_ms: u32,          // keep looking for it this long
    enter_fallback: bool,     // press Enter if it doesn't show up
    stop_texts: Vec<String>,  // switch Watch off when one of these shows up
    follow_text: String,      // when this shows up...
    follow_button: String,    // ...press this button once
    click_with: String,       // "invoke" (no mouse) | "mouse"
    gap_jitter_ms: u32,       // after the first press: a different random extra wait each time
    stop_after_win: bool,     // switch Watch off once it worked
    won_text: String,         // ...which is when this shows up after a press
    fastest: bool,            // no human-like random waits: press and confirm as fast as possible
}

impl Default for Watch {
    fn default() -> Self {
        Watch {
            x: None, y: None, w: 1, h: 1, color: None, grid: vec![], gw: 0, gh: 0, mode: "match".into(), tolerance: 12, cooldown: 10.0,
            action: "center".into(), spot_x: None, spot_y: None, button: "left".into(), travel_ms: 0, key_after: "Enter".into(), key_delay_ms: 300,
            scope: None, tpl: vec![], tw: 0, th: 0, tscale: 1.0,
            name: "New leads".into(), ready: "yellow".into(), ready_color: None, gap_ms: 3000, wait_min: 250, wait_max: 400,
            confirm: "Confirm".into(), confirm_ms: 2000, enter_fallback: true, stop_texts: vec![], follow_text: String::new(),
            follow_button: String::new(), click_with: "invoke".into(), gap_jitter_ms: 1500, stop_after_win: true,
            won_text: "was assigned to you".into(), fastest: false,
        }
    }
}

impl Watch {
    fn by_name(&self) -> bool {
        self.scope.as_deref() == Some("name")
    }
    fn anywhere(&self) -> bool {
        self.scope.as_deref() == Some("anywhere")
    }
    fn ready(&self) -> bool {
        if self.by_name() {
            return !self.name.trim().is_empty();
        }
        if self.anywhere() {
            return !self.tpl.is_empty() && self.tpl.len() == (self.tw * self.th) as usize;
        }
        self.x.is_some() && self.y.is_some() && !self.grid.is_empty() && self.grid.len() == (self.gw * self.gh) as usize
    }
    /// Share of the area that differs from the snapshot right now, and whether that triggers.
    fn probe(&self) -> Result<(f64, bool), String> {
        let (x, y) = (self.x.unwrap_or(0), self.y.unwrap_or(0));
        let (px, pw, ph) = pixel::read_area(x, y, self.w.max(1), self.h.max(1))?;
        let (now, gw, gh) = pixel::fingerprint(&px, pw, ph, 40);
        let d = if gw == self.gw && gh == self.gh { pixel::diff(&now, &self.grid) } else { 1.0 };
        let limit = self.tolerance as f64 / 100.0;
        let hit = if self.mode == "change" { d > limit } else { d <= limit };
        Ok((d, hit))
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
struct Preset {
    id: String,
    name: String,
    steps: Vec<Step>,
    rounds: u32,
    round_wait: f64,
    watch: Watch,
}

impl Default for Preset {
    fn default() -> Self {
        Preset {
            id: "p1".into(),
            name: "New leads".into(),
            steps: vec![
                Step::default(),
                Step { kind: "key".into(), key: "Enter".into(), ..Step::default() },
            ],
            rounds: 2,
            round_wait: 2.0,
            watch: Watch::default(),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
struct Settings {
    presets: Vec<Preset>,
    active: String,
    hotkey: String,
    sound: bool,
    notify: bool,
    tray_on_close: bool,
    corner_stop: bool,
    accent: String,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            presets: vec![Preset::default()],
            active: "p1".into(),
            hotkey: "F8".into(),
            sound: true,
            notify: true,
            tray_on_close: true,
            corner_stop: true,
            accent: "gold".into(),
        }
    }
}

impl Settings {
    fn fix(&mut self) {
        if self.presets.is_empty() {
            self.presets.push(Preset::default());
        }
        if !self.presets.iter().any(|p| p.id == self.active) {
            self.active = self.presets[0].id.clone();
        }
        for p in &mut self.presets {
            p.rounds = p.rounds.clamp(1, 999);
            p.round_wait = p.round_wait.clamp(0.0, 600.0);
            p.watch.tolerance = p.watch.tolerance.clamp(1, 100);
            p.watch.cooldown = p.watch.cooldown.clamp(1.0, 3600.0);
            // Windows starts on "Button by name"; other systems on "Picture anywhere"
            if p.watch.scope.is_none() {
                p.watch.scope = Some(if cfg!(any(target_os = "windows", target_os = "macos")) { "name" } else { "anywhere" }.into());
            }
            if !cfg!(any(target_os = "windows", target_os = "macos")) && p.watch.by_name() {
                p.watch.scope = Some("anywhere".into()); // by-name needs UI Automation / macOS Accessibility
            }
            if !["name", "anywhere", "spot"].contains(&p.watch.scope.as_deref().unwrap_or("")) {
                p.watch.scope = Some("anywhere".into());
            }
            if p.watch.name.trim().is_empty() {
                p.watch.name = "New leads".into();
            }
            p.watch.name = p.watch.name.chars().take(80).collect();
            if !["yellow", "orange", "red", "green", "blue", "picked", "change"].contains(&p.watch.ready.as_str()) {
                p.watch.ready = "yellow".into();
            }
            if p.watch.ready == "picked" && p.watch.ready_color.is_none() {
                p.watch.ready = "yellow".into();
            }
            p.watch.gap_ms = p.watch.gap_ms.clamp(500, 600_000);
            p.watch.wait_min = p.watch.wait_min.min(10_000);
            p.watch.wait_max = p.watch.wait_max.clamp(p.watch.wait_min, 10_000);
            p.watch.confirm_ms = p.watch.confirm_ms.clamp(100, 30_000);
            p.watch.stop_texts = p.watch.stop_texts.iter().map(|t| t.trim().chars().take(200).collect::<String>()).filter(|t| !t.is_empty()).take(10).collect();
            p.watch.gap_jitter_ms = p.watch.gap_jitter_ms.min(60_000);
            p.watch.won_text = p.watch.won_text.trim().chars().take(200).collect();
            if p.watch.click_with != "mouse" {
                p.watch.click_with = "invoke".into();
            }
            if !(0.5..=4.0).contains(&p.watch.tscale) {
                p.watch.tscale = 1.0;
            }
            if !["center", "spot", "steps"].contains(&p.watch.action.as_str()) {
                p.watch.action = "center".into();
            }
            if !["left", "right", "double"].contains(&p.watch.button.as_str()) {
                p.watch.button = "left".into();
            }
            p.watch.travel_ms = p.watch.travel_ms.min(5000);
            p.watch.key_delay_ms = p.watch.key_delay_ms.min(60000);
            p.watch.w = p.watch.w.clamp(1, 1600);
            p.watch.h = p.watch.h.clamp(1, 1200);
            if p.watch.mode != "change" {
                p.watch.mode = "match".into();
            }
            // settings from 1.1: one spot and one color
            if p.watch.grid.is_empty() {
                if let (Some(c), Some(_)) = (p.watch.color, p.watch.x) {
                    p.watch.grid = vec![c];
                    p.watch.gw = 1;
                    p.watch.gh = 1;
                    p.watch.w = 1;
                    p.watch.h = 1;
                }
            }
            for s in &mut p.steps {
                s.delay = s.delay.clamp(0.0, 60.0);
                s.secs = s.secs.clamp(0.0, 600.0);
                s.travel_ms = s.travel_ms.min(5000);
                s.retries = s.retries.clamp(1, 10);
                s.verify_secs = s.verify_secs.clamp(0.2, 30.0);
            }
        }
        if !["gold", "blue", "green", "rose"].contains(&self.accent.as_str()) {
            self.accent = "gold".into();
        }
        if self.hotkey.trim().is_empty() {
            self.hotkey = "F8".into();
        }
    }
    fn active_preset(&self) -> Preset {
        self.presets.iter().find(|p| p.id == self.active).cloned().unwrap_or_default()
    }
}

/// Settings file from Tapline 1.0: one click spot, rounds and wait.
#[derive(Deserialize)]
struct LegacySettings {
    x: Option<i32>,
    y: Option<i32>,
    count: Option<u32>,
    wait: Option<f64>,
}

#[derive(Clone, Serialize, Deserialize)]
struct LogEntry {
    at: u64,
    preset: String,
    trigger: String,
    done: u32,
    total: u32,
    result: String,
}

// ---------------------------------------------------------------- shared state

struct Shared {
    settings: Mutex<Settings>,
    running: AtomicBool,
    stop: AtomicBool,
    watching: AtomicBool,
    watch_gen: AtomicU64,
    log: Mutex<Vec<LogEntry>>,
    dir: PathBuf,
    hotkey: Mutex<Option<Shortcut>>,
    quiet_until: Mutex<Instant>,
    recording: AtomicBool,
    rec_stop: AtomicBool,
    stop_reason: Mutex<String>,
    update_url: Mutex<Option<String>>,
    update_item: Mutex<Option<MenuItem<Wry>>>,
    ghost: Mutex<std::collections::HashMap<String, serde_json::Value>>, // ignore our own key presses reaching the global shortcuts
    tray: Mutex<Option<(MenuItem<Wry>, MenuItem<Wry>)>>,
}

type Sh<'a> = State<'a, Arc<Shared>>;

impl Shared {
    fn save(&self) {
        let _ = std::fs::create_dir_all(&self.dir);
        if let Ok(s) = self.settings.lock() {
            let _ = std::fs::write(self.dir.join("settings.v2.json"), serde_json::to_string_pretty(&*s).unwrap_or_default());
        }
    }
    fn save_log(&self) {
        let _ = std::fs::create_dir_all(&self.dir);
        if let Ok(l) = self.log.lock() {
            let _ = std::fs::write(self.dir.join("log.json"), serde_json::to_string(&*l).unwrap_or_default());
        }
    }
    fn add_log(&self, e: LogEntry) {
        if let Ok(mut l) = self.log.lock() {
            l.push(e);
            let n = l.len();
            if n > 300 {
                l.drain(0..n - 300);
            }
        }
        self.save_log();
    }
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn platform() -> &'static str {
    if cfg!(target_os = "macos") {
        "mac"
    } else if cfg!(target_os = "windows") {
        "win"
    } else {
        "other"
    }
}

fn esc() -> Shortcut {
    Shortcut::new(None, Code::Escape)
}

fn new_enigo() -> Result<Enigo, String> {
    Enigo::new(&EnigoSettings::default()).map_err(|e| match e {
        enigo::NewConError::NoPermission => {
            "Allow Tapline in System Settings, Privacy & Security, Accessibility".to_string()
        }
        other => format!("Could not start: {other}"),
    })
}

fn key_from(name: &str) -> Option<Key> {
    Some(match name {
        "Enter" => Key::Return,
        "Tab" => Key::Tab,
        "Space" => Key::Space,
        "Backspace" => Key::Backspace,
        "Delete" => Key::Delete,
        "Escape" => Key::Escape,
        "Up" => Key::UpArrow,
        "Down" => Key::DownArrow,
        "Left" => Key::LeftArrow,
        "Right" => Key::RightArrow,
        "Home" => Key::Home,
        "End" => Key::End,
        "PageUp" => Key::PageUp,
        "PageDown" => Key::PageDown,
        "F1" => Key::F1,
        "F2" => Key::F2,
        "F3" => Key::F3,
        "F4" => Key::F4,
        "F5" => Key::F5,
        "F6" => Key::F6,
        "F7" => Key::F7,
        "F8" => Key::F8,
        "F9" => Key::F9,
        "F10" => Key::F10,
        "F11" => Key::F11,
        "F12" => Key::F12,
        other => {
            let mut chars = other.chars();
            let c = chars.next()?;
            if chars.next().is_some() {
                return None;
            }
            Key::Unicode(c.to_ascii_lowercase())
        }
    })
}

fn mod_from(name: &str) -> Option<Key> {
    Some(match name {
        "Ctrl" => Key::Control,
        "Shift" => Key::Shift,
        "Alt" => Key::Alt,
        "Cmd" => Key::Meta,
        _ => return None,
    })
}

// ---------------------------------------------------------------- tray

fn refresh_tray(app: &AppHandle) {
    let sh = app.state::<Arc<Shared>>();
    let running = sh.running.load(Ordering::SeqCst);
    let watching = sh.watching.load(Ordering::SeqCst);
    let name = sh.settings.lock().map(|s| s.active_preset().name).unwrap_or_default();
    if let Ok(t) = sh.tray.lock() {
        if let Some((run, watch)) = t.as_ref() {
            let _ = run.set_text(if running { "Stop".to_string() } else { format!("Run {name}") });
            let _ = watch.set_text(if watching { "Turn Watch off" } else { "Turn Watch on" });
        }
    }
    if let Some(tray) = app.tray_by_id("main") {
        let tip = match (running, watching) {
            (true, _) => format!("Tapline: running {name}"),
            (false, true) => format!("Tapline: watching for {name}"),
            _ => "Tapline: ready".into(),
        };
        let _ = tray.set_tooltip(Some(tip));
    }
}

// ---------------------------------------------------------------- run engine

#[derive(Clone, Serialize)]
struct Progress {
    kind: &'static str,
    text: String,
    done: u32,
    total: u32,
    finished: bool,
    trigger: String,
}

/// The steps Watch runs when it fires, built from the Watch tab's own settings.
fn watch_sequence(p: &Preset) -> Result<Preset, String> {
    let w = &p.watch;
    if w.action == "steps" {
        return Ok(Preset { rounds: 1, ..p.clone() });
    }
    let (cx, cy) = if w.action == "spot" {
        match (w.spot_x, w.spot_y) {
            (Some(x), Some(y)) => (x, y),
            _ => return Err("Set the spot Watch should click (Watch tab, step 3)".into()),
        }
    } else {
        match (w.x, w.y) {
            (Some(x), Some(y)) => (x + w.w.max(1) / 2, y + w.h.max(1) / 2),
            _ => return Err("Select the area to watch first".into()),
        }
    };
    let mut steps = vec![Step {
        kind: "click".into(),
        x: Some(cx),
        y: Some(cy),
        button: w.button.clone(),
        travel_ms: w.travel_ms,
        delay: w.key_delay_ms as f64 / 1000.0,
        ..Step::default()
    }];
    if !w.key_after.is_empty() {
        steps.push(Step { kind: "key".into(), key: w.key_after.clone(), delay: 0.1, ..Step::default() });
    }
    Ok(Preset { steps, rounds: 1, round_wait: 0.0, ..p.clone() })
}

fn start_run(app: &AppHandle, trigger: &str) -> Result<(), String> {
    let sh = app.state::<Arc<Shared>>().inner().clone();
    let (active, corner) = {
        let s = sh.settings.lock().unwrap();
        (s.active_preset(), s.corner_stop)
    };
    let _ = corner;
    let preset = if trigger == "watch" { watch_sequence(&active)? } else { active };
    start_prepared(app, trigger, preset)
}

/// Start a Watch run at the place the snapshot was just found.
fn start_watch_run(app: &AppHandle, found: Option<Found>) -> Result<(), String> {
    let mut p = app.state::<Arc<Shared>>().settings.lock().unwrap().active_preset();
    if let Some(f) = found {
        p.watch.x = Some(f.x);
        p.watch.y = Some(f.y);
        p.watch.w = f.w;
        p.watch.h = f.h;
    }
    let seq = watch_sequence(&p)?;
    start_prepared(app, "watch", seq)
}

fn start_prepared(app: &AppHandle, trigger: &str, preset: Preset) -> Result<(), String> {
    let sh = app.state::<Arc<Shared>>().inner().clone();
    let corner = sh.settings.lock().unwrap().corner_stop;
    if preset.steps.is_empty() {
        return Err("Add at least one step first".into());
    }
    for (i, st) in preset.steps.iter().enumerate() {
        if st.kind == "click" && (st.x.is_none() || st.y.is_none()) {
            return Err(format!("Set the click spot for step {}", i + 1));
        }
        if st.kind == "key" && key_from(&st.key).is_none() {
            return Err(format!("Step {} has an unknown key", i + 1));
        }
    }
    if sh.running.swap(true, Ordering::SeqCst) {
        return Ok(());
    }
    sh.stop.store(false, Ordering::SeqCst);
    sh.stop_reason.lock().unwrap().clear();
    let _ = app.global_shortcut().register(esc());
    refresh_tray(app);
    let screens = screen_rects(app);

    let app = app.clone();
    let trigger = trigger.to_string();
    thread::spawn(move || {
        let total = preset.rounds;
        let emit = |kind: &'static str, text: String, done: u32, finished: bool| {
            let _ = app.emit("progress", Progress { kind, text, done, total, finished, trigger: trigger.clone() });
        };
        let mut done = 0u32;
        let outcome: Result<bool, String> = (|| {
            let mut enigo = new_enigo()?;
            let placed: std::cell::Cell<Option<(i32, i32)>> = std::cell::Cell::new(None);
            let near = |a: i32, b: i32| (a - b).abs() <= 2;
            let in_corner = |x: i32, y: i32| !screens.is_empty() && at_outer_corner(&screens, x, y);
            // A mouse already resting in a corner when the run starts must not stop it:
            // the corner only counts once the mouse has been somewhere else first.
            let corner_armed = std::cell::Cell::new(enigo.location().map(|(x, y)| !in_corner(x, y)).unwrap_or(true));
            let stop_now = |enigo: &Enigo| -> bool {
                if sh.stop.load(Ordering::SeqCst) {
                    return true;
                }
                if corner {
                    if let Ok((x, y)) = enigo.location() {
                        let here = in_corner(x, y);
                        // ignore it when Tapline itself put the mouse there
                        let ours = placed.get().map(|(px, py)| near(x, px) && near(y, py)).unwrap_or(false);
                        if !here {
                            corner_armed.set(true);
                        } else if corner_armed.get() && !ours {
                            *sh.stop_reason.lock().unwrap() = "the mouse touched a screen corner".into();
                            sh.stop.store(true, Ordering::SeqCst);
                            return true;
                        }
                    }
                }
                false
            };
            let pause = |enigo: &Enigo, secs: f64| -> bool {
                let end = Instant::now() + Duration::from_secs_f64(secs.max(0.0));
                loop {
                    if stop_now(enigo) {
                        return false;
                    }
                    let now = Instant::now();
                    if now >= end {
                        return true;
                    }
                    thread::sleep((end - now).min(Duration::from_millis(40)));
                }
            };

            for r in 0..total {
                for (i, st) in preset.steps.iter().enumerate() {
                    if stop_now(&enigo) {
                        return Ok(false);
                    }
                    emit("busy", format!("Round {} of {} · step {}", r + 1, total, i + 1), done, false);
                    let typing = st.kind == "key" || st.kind == "text";
                    if typing {
                        *sh.quiet_until.lock().unwrap() = Instant::now() + Duration::from_secs(30);
                    }
                    if st.kind == "click" && st.verify {
                        let (tx, ty) = (st.x.unwrap_or(0), st.y.unwrap_or(0));
                        // look at the area around the click: buttons, popups and menus show up there
                        let snap = || pixel::read_area(tx - 180, ty - 120, 360, 240).map(|(px, pw, ph)| pixel::fingerprint(&px, pw, ph, 40).0);
                        let tries = st.retries.clamp(1, 10) + 1;
                        let mut worked = false;
                        for attempt in 1..=tries {
                            let before = snap().map_err(|e| format!("Step {}: can't check the screen. {e}", i + 1))?;
                            click_at(&mut enigo, st, &placed, &sh.stop).map_err(|e| format!("Could not do step {}: {e}", i + 1))?;
                            let end = Instant::now() + Duration::from_secs_f64(st.verify_secs.max(0.2));
                            while Instant::now() < end {
                                if stop_now(&enigo) {
                                    return Ok(false);
                                }
                                thread::sleep(Duration::from_millis(150));
                                if let Ok(now) = snap() {
                                    if pixel::diff(&before, &now) > 0.02 {
                                        worked = true;
                                        break;
                                    }
                                }
                            }
                            if worked {
                                break;
                            }
                            if attempt < tries {
                                emit("busy", format!("Step {}: nothing changed, trying again ({} of {})", i + 1, attempt + 1, tries), done, false);
                            }
                        }
                        if !worked {
                            return Err(format!("Step {}: nothing changed after {} tries", i + 1, tries));
                        }
                        if !pause(&enigo, st.delay) {
                            return Ok(false);
                        }
                        continue;
                    }
                    let res: Result<(), enigo::InputError> = match st.kind.as_str() {
                        "click" => click_at(&mut enigo, st, &placed, &sh.stop),
                        "key" => (|| {
                            let mods: Vec<Key> = st.mods.iter().filter_map(|m| mod_from(m)).collect();
                            for m in &mods {
                                enigo.key(*m, Direction::Press)?;
                            }
                            let r = enigo.key(key_from(&st.key).unwrap_or(Key::Return), Direction::Click);
                            for m in mods.iter().rev() {
                                let _ = enigo.key(*m, Direction::Release);
                            }
                            r
                        })(),
                        "text" => enigo.text(&st.text),
                        "wait" => {
                            if !pause(&enigo, st.secs) {
                                return Ok(false);
                            }
                            Ok(())
                        }
                        _ => Ok(()),
                    };
                    if typing {
                        *sh.quiet_until.lock().unwrap() = Instant::now() + Duration::from_millis(300);
                    }
                    res.map_err(|e| format!("Could not do step {}: {e}", i + 1))?;
                    if st.kind != "wait" && !pause(&enigo, st.delay) {
                        return Ok(false);
                    }
                }
                done += 1;
                if r + 1 < total {
                    let w = preset.round_wait;
                    emit("busy", format!("Waiting {} sec", trim(w)), done, false);
                    if !pause(&enigo, w) {
                        return Ok(false);
                    }
                }
            }
            Ok(true)
        })();

        let (kind, text, result) = match outcome {
            Ok(true) => ("done", "Done".to_string(), "done"),
            Ok(false) => {
                let why = sh.stop_reason.lock().unwrap().clone();
                let why = if why.is_empty() { String::new() } else { format!(": {why}") };
                ("error", format!("Stopped after {done} of {total}{why}"), "stopped")
            }
            Err(e) => ("error", e, "error"),
        };
        if result != "done" && trigger == "watch" && sh.settings.lock().map(|s| s.notify).unwrap_or(false) {
            let _ = app.notification().builder().title("Tapline stopped").body(text.clone()).show();
        }
        emit(kind, text, done, true);
        sh.add_log(LogEntry { at: now_ms(), preset: preset.name.clone(), trigger: trigger.clone(), done, total, result: result.into() });
        let _ = app.emit("log", ());
        sh.running.store(false, Ordering::SeqCst);
        let _ = app.global_shortcut().unregister(esc());
        refresh_tray(&app);
    });
    Ok(())
}

/// Put the mouse at a screen position. On Windows this uses SetCursorPos, which understands
/// every connected screen; the generic absolute move only maps onto the main screen.
fn move_to(enigo: &mut Enigo, x: i32, y: i32) -> Result<(), enigo::InputError> {
    #[cfg(target_os = "windows")]
    {
        let _ = &enigo;
        let ok = unsafe { windows_sys::Win32::UI::WindowsAndMessaging::SetCursorPos(x, y) };
        if ok == 0 {
            return Err(enigo::InputError::Simulate("could not move the mouse"));
        }
        Ok(())
    }
    #[cfg(not(target_os = "windows"))]
    {
        enigo.move_mouse(x, y, Coordinate::Abs)
    }
}

/// Every connected screen as (x, y, width, height), in the same coordinates as the mouse.
fn screen_rects(app: &AppHandle) -> Vec<(i32, i32, i32, i32)> {
    app.available_monitors()
        .unwrap_or_default()
        .iter()
        .map(|m| {
            let (p, z) = (m.position(), m.size());
            if cfg!(target_os = "macos") {
                let k = m.scale_factor();
                ((p.x as f64 / k) as i32, (p.y as f64 / k) as i32, (z.width as f64 / k) as i32, (z.height as f64 / k) as i32)
            } else {
                (p.x, p.y, z.width as i32, z.height as i32)
            }
        })
        .collect()
}

/// True at an outer corner of the screen layout: the corner of a screen with no other
/// screen beyond it, so the meeting point of two screens doesn't count.
fn at_outer_corner(screens: &[(i32, i32, i32, i32)], x: i32, y: i32) -> bool {
    let inside = |px: i32, py: i32| screens.iter().any(|&(sx, sy, sw, sh)| px >= sx && px < sx + sw && py >= sy && py < sy + sh);
    screens.iter().any(|&(sx, sy, sw, sh)| {
        let corners = [(sx, sy, -1, -1), (sx + sw - 1, sy, 1, -1), (sx, sy + sh - 1, -1, 1), (sx + sw - 1, sy + sh - 1, 1, 1)];
        corners.iter().any(|&(cx, cy, dx, dy)| {
            (x - cx).abs() <= 2 && (y - cy).abs() <= 2 && !inside(cx + dx * 6, cy) && !inside(cx, cy + dy * 6)
        })
    })
}

fn click_at(enigo: &mut Enigo, st: &Step, placed: &std::cell::Cell<Option<(i32, i32)>>, stop: &AtomicBool) -> Result<(), enigo::InputError> {
    let (tx, ty) = (st.x.unwrap_or(0), st.y.unwrap_or(0));
    if st.travel_ms > 0 {
        let (sx, sy) = enigo.location().unwrap_or((tx, ty));
        let n = (st.travel_ms / 8).max(1);
        let each = Duration::from_millis(st.travel_ms as u64) / n;
        for k in 1..=n {
            if stop.load(Ordering::SeqCst) {
                break;
            }
            let t = k as f64 / n as f64;
            let e = t * t * (3.0 - 2.0 * t); // ease in and out
            let x = sx as f64 + (tx - sx) as f64 * e;
            let y = sy as f64 + (ty - sy) as f64 * e;
            move_to(enigo, x.round() as i32, y.round() as i32)?;
            thread::sleep(each);
        }
    }
    move_to(enigo, tx, ty)?;
    placed.set(Some((tx, ty)));
    thread::sleep(Duration::from_millis(40));
    match st.button.as_str() {
        "right" => enigo.button(Button::Right, Direction::Click)?,
        "double" => {
            enigo.button(Button::Left, Direction::Click)?;
            thread::sleep(Duration::from_millis(60));
            enigo.button(Button::Left, Direction::Click)?;
        }
        _ => enigo.button(Button::Left, Direction::Click)?,
    }
    Ok(())
}

fn trim(v: f64) -> String {
    let s = format!("{v:.1}");
    s.trim_end_matches(".0").to_string()
}

/// Screen rectangles of Tapline's own visible windows (main window and mini bar).
fn own_rects(app: &AppHandle) -> Vec<(i32, i32, i32, i32)> {
    app.webview_windows()
        .into_iter()
        .filter(|(l, _)| l == "main" || l.starts_with("mini-"))
        .filter_map(|(_, w)| {
            if !w.is_visible().unwrap_or(false) || w.is_minimized().unwrap_or(false) {
                return None;
            }
            let p = w.outer_position().ok()?;
            let z = w.outer_size().ok()?;
            let k = if cfg!(target_os = "macos") { w.scale_factor().unwrap_or(1.0) } else { 1.0 };
            Some(((p.x as f64 / k) as i32, (p.y as f64 / k) as i32, (z.width as f64 / k) as i32, (z.height as f64 / k) as i32))
        })
        .collect()
}

/// True when one of Tapline's own windows sits on top of the watched area.
fn covers_area(app: &AppHandle, w: &Watch) -> bool {
    let (Some(x), Some(y)) = (w.x, w.y) else { return false };
    let (ax2, ay2) = (x + w.w.max(1), y + w.h.max(1));
    own_rects(app).iter().any(|&(rx, ry, rw, rh)| x < rx + rw && ax2 > rx && y < ry + rh && ay2 > ry)
}

/// Where the snapshot was found: x, y, width, height in mouse coordinates, and how different it was.
#[derive(Clone, Copy)]
struct Found {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    diff: f64,
}

/// Look for the snapshot on every connected screen. Tapline's own windows are blanked out first,
/// so its snapshot preview can never be mistaken for the real button.
fn search_screens(app: &AppHandle, w: &Watch) -> Result<Option<Found>, String> {
    let base = pixel::Tpl::new(w.tpl.clone(), w.tw as usize, w.th as usize);
    let own = own_rects(app);
    let monitors = app.available_monitors().map_err(|e| e.to_string())?;
    let limit = w.tolerance as f64 / 100.0;
    let mut best: Option<Found> = None;
    let mut read_any = false;
    let mut last_err = String::from("Could not read the screen");
    for m in monitors {
        let k = m.scale_factor();
        let (p, z) = (m.position(), m.size());
        let (mx, my, mw, mh) = if cfg!(target_os = "macos") {
            ((p.x as f64 / k) as i32, (p.y as f64 / k) as i32, (z.width as f64 / k) as i32, (z.height as f64 / k) as i32)
        } else {
            (p.x, p.y, z.width as i32, z.height as i32)
        };
        let (px, pw, ph) = match pixel::read_area(mx, my, mw, mh) {
            Ok(v) => v,
            Err(e) => {
                last_err = e;
                continue;
            }
        };
        read_any = true;
        let (sw, sh) = ((mw / 2).max(1) as usize, (mh / 2).max(1) as usize);
        let mut scr = pixel::resize(&px, pw, ph, sw, sh);
        for &(rx, ry, rw, rh) in &own {
            let x0 = ((rx - mx) / 2).clamp(0, sw as i32) as usize;
            let x1 = ((rx + rw - mx) / 2 + 1).clamp(0, sw as i32) as usize;
            let y0 = ((ry - my) / 2).clamp(0, sh as i32) as usize;
            let y1 = ((ry + rh - my) / 2 + 1).clamp(0, sh as i32) as usize;
            for y in y0..y1 {
                for x in x0..x1 {
                    scr[y * sw + x] = [255, 0, 255];
                }
            }
        }
        // a screen with different scaling shows the button bigger or smaller (Windows)
        let f = if cfg!(target_os = "macos") { 1.0 } else { k / w.tscale.max(0.1) };
        let scaled;
        let t = if (f - 1.0).abs() > 0.05 {
            scaled = base.scaled(f);
            &scaled
        } else {
            &base
        };
        if let Some((fx, fy, d)) = pixel::find(&scr, sw, sh, t, limit) {
            let hit = Found { x: mx + fx as i32 * 2, y: my + fy as i32 * 2, w: t.w as i32 * 2, h: t.h as i32 * 2, diff: d };
            if best.map(|b| d < b.diff).unwrap_or(true) {
                best = Some(hit);
            }
        }
    }
    if !read_any {
        return Err(last_err);
    }
    Ok(best)
}

const COVERED: &str = "Tapline's window is covering the watched area. Move it away, or use the mini bar.";

// ---------------------------------------------------------------- watch mode

#[derive(Clone, Serialize)]
struct WatchStatus {
    on: bool,
    state: &'static str, // armed | running | reset | cooldown | off | error
    text: String,
    diff: Option<f64>,
    matched: bool,
}

fn emit_watch(app: &AppHandle, s: WatchStatus) {
    let _ = app.emit("watch", s);
}

fn start_watch(app: &AppHandle) -> Result<(), String> {
    let sh = app.state::<Arc<Shared>>().inner().clone();
    let preset = sh.settings.lock().unwrap().active_preset();
    let w = &preset.watch;
    if w.by_name() {
        if !w.ready() {
            return Err("Type the name of the button to watch".into());
        }
        uia::Uia::new()?;
        if w.action == "steps" {
            watch_sequence(&preset)?;
        }
        let gen = sh.watch_gen.fetch_add(1, Ordering::SeqCst) + 1;
        sh.watching.store(true, Ordering::SeqCst);
        refresh_tray(app);
        let (app2, sh2, id) = (app.clone(), sh.clone(), preset.id.clone());
        thread::spawn(move || {
            name_watch(app2.clone(), sh2.clone(), gen, id);
            if sh2.watch_gen.load(Ordering::SeqCst) == gen && sh2.watching.swap(false, Ordering::SeqCst) {
                emit_watch(&app2, WatchStatus { on: false, state: "off", text: "Watch is off".into(), diff: None, matched: false });
            }
            refresh_tray(&app2);
        });
        return Ok(());
    }
    if !w.ready() {
        return Err("Select the area to watch first".into());
    }
    if !pixel::has_permission(true) {
        return Err("Allow Tapline under Privacy & Security, Screen Recording, then reopen it".into());
    }
    if !w.anywhere() && covers_area(app, w) {
        return Err(COVERED.into());
    }
    let seq = watch_sequence(&preset)?;
    for (i, st) in seq.steps.iter().enumerate() {
        if st.kind == "click" && (st.x.is_none() || st.y.is_none()) {
            return Err(format!("Set the click spot for step {} on the Steps tab, or pick another action in Watch", i + 1));
        }
    }
    if w.anywhere() {
        search_screens(app, w)?;
    } else {
        w.probe()?;
    }

    let gen = sh.watch_gen.fetch_add(1, Ordering::SeqCst) + 1;
    sh.watching.store(true, Ordering::SeqCst);
    refresh_tray(app);
    let app = app.clone();
    let preset_id = preset.id.clone();

    thread::spawn(move || {
        let alive = || sh.watching.load(Ordering::SeqCst) && sh.watch_gen.load(Ordering::SeqCst) == gen;
        let mut hits = 0u32;
        let mut misses = 0u32;
        let mut errors = 0u32;
        let mut phase = "armed";
        let mut cool_until = Instant::now();
        let mut failed = false;
        let fail = |text: String, diff: Option<f64>| {
            if sh.watch_gen.load(Ordering::SeqCst) == gen {
                sh.watching.store(false, Ordering::SeqCst);
            }
            emit_watch(&app, WatchStatus { on: false, state: "error", text, diff, matched: false });
        };

        while alive() {
            let (w, sound_notify, name) = {
                let s = sh.settings.lock().unwrap();
                match s.presets.iter().find(|p| p.id == preset_id) {
                    Some(p) => (p.watch.clone(), s.notify, p.name.clone()),
                    None => break,
                }
            };
            if !w.ready() {
                break;
            }
            if !w.anywhere() && covers_area(&app, &w) {
                hits = 0;
                emit_watch(&app, WatchStatus { on: true, state: "reset", text: COVERED.into(), diff: None, matched: false });
                thread::sleep(Duration::from_millis(400));
                continue;
            }
            let reading: Result<(f64, bool, Option<Found>), String> = if w.anywhere() {
                search_screens(&app, &w).map(|f| (f.map(|x| x.diff).unwrap_or(1.0), f.is_some(), f))
            } else {
                w.probe().map(|(d, m)| (d, m, None))
            };
            match reading {
                Err(e) => {
                    errors += 1;
                    if errors >= 8 {
                        fail(e, None);
                        failed = true;
                        break;
                    }
                }
                Ok((d, matched, found)) => {
                    errors = 0;
                    let running = sh.running.load(Ordering::SeqCst);
                    match phase {
                        "armed" => {
                            hits = if matched { hits + 1 } else { 0 };
                            if hits >= 2 && !running {
                                hits = 0;
                                let started = if w.anywhere() { start_watch_run(&app, found) } else { start_run(&app, "watch") };
                                match started {
                                    Ok(()) => {
                                        phase = "running";
                                        let _ = app.emit("fired", name.clone());
                                        if sound_notify {
                                            let _ = app.notification().builder().title("Tapline").body(format!("Started {name}")).show();
                                        }
                                    }
                                    Err(e) => {
                                        fail(format!("Watch stopped: {e}"), Some(d));
                                        failed = true;
                                        break;
                                    }
                                }
                            }
                        }
                        "running" => {
                            if !running {
                                phase = "reset";
                                misses = 0;
                            }
                        }
                        "reset" => {
                            misses = if matched { 0 } else { misses + 1 };
                            if misses >= 2 {
                                phase = "cooldown";
                                cool_until = Instant::now() + Duration::from_secs_f64(w.cooldown);
                            }
                        }
                        _ => {
                            // cooldown
                            if Instant::now() >= cool_until {
                                phase = "armed";
                                hits = 0;
                            }
                        }
                    }
                    let text = match phase {
                        "armed" => if w.anywhere() { "Looking for the snapshot on your screens".to_string() } else if w.mode == "change" { "Watching for a change".to_string() } else { "Watching for the snapshot".to_string() },
                        "running" => format!("Running {name}"),
                        "reset" => if w.anywhere() { "Clicked. Waiting for the button to go back to normal".to_string() } else { "Waiting for the area to go back to normal".to_string() },
                        _ => format!(
                            "Ready again in {} sec",
                            cool_until.saturating_duration_since(Instant::now()).as_secs() + 1
                        ),
                    };
                    let state = match phase {
                        "armed" => "armed",
                        "running" => "running",
                        "reset" => "reset",
                        _ => "cooldown",
                    };
                    emit_watch(&app, WatchStatus { on: true, state, text, diff: Some(d), matched });
                }
            }
            thread::sleep(Duration::from_millis(if w.anywhere() { 300 } else { 250 }));
        }
        // only the newest watcher may switch Watch off
        if sh.watch_gen.load(Ordering::SeqCst) == gen {
            let was_on = sh.watching.swap(false, Ordering::SeqCst);
            if was_on && !failed {
                emit_watch(&app, WatchStatus { on: false, state: "off", text: "Watch is off".into(), diff: None, matched: false });
            }
            refresh_tray(&app);
        }
    });
    Ok(())
}

fn stop_watch(app: &AppHandle) {
    let sh = app.state::<Arc<Shared>>();
    sh.watch_gen.fetch_add(1, Ordering::SeqCst);
    if sh.watching.swap(false, Ordering::SeqCst) {
        emit_watch(app, WatchStatus { on: false, state: "off", text: "Watch is off".into(), diff: None, matched: false });
    }
    refresh_tray(app);
}

fn stop_everything(app: &AppHandle) {
    let sh = app.state::<Arc<Shared>>();
    if sh.running.load(Ordering::SeqCst) {
        *sh.stop_reason.lock().unwrap() = "you pressed Esc".into();
    }
    sh.stop.store(true, Ordering::SeqCst);
    sh.rec_stop.store(true, Ordering::SeqCst);
    stop_watch(app);
}

fn toggle_run(app: &AppHandle) {
    let sh = app.state::<Arc<Shared>>();
    if sh.recording.load(Ordering::SeqCst) {
        sh.rec_stop.store(true, Ordering::SeqCst);
    } else if sh.running.load(Ordering::SeqCst) {
        *sh.stop_reason.lock().unwrap() = "you pressed your start/stop key".into();
        sh.stop.store(true, Ordering::SeqCst);
    } else if let Err(e) = start_run(app, "hotkey") {
        let _ = app.emit("progress", Progress { kind: "error", text: e, done: 0, total: 0, finished: true, trigger: "hotkey".into() });
    }
}

fn register_hotkey(app: &AppHandle, text: &str) -> Result<Shortcut, String> {
    let sc = Shortcut::from_str(text).map_err(|_| format!("\"{text}\" is not a key Tapline can use"))?;
    if sc == esc() {
        return Err("Escape is reserved for the emergency stop".into());
    }
    app.global_shortcut()
        .register(sc)
        .map_err(|_| format!("{text} is already used by another app. Pick a different key."))?;
    Ok(sc)
}

// ---------------------------------------------------------------- commands

#[derive(Serialize)]
struct AllOut {
    settings: Settings,
    platform: &'static str,
    version: String,
    autostart: bool,
    running: bool,
    watching: bool,
    log: Vec<LogEntry>,
    hotkey_ok: bool,
}

#[tauri::command]
fn get_all(app: AppHandle, sh: Sh) -> AllOut {
    AllOut {
        settings: sh.settings.lock().unwrap().clone(),
        platform: platform(),
        version: app.package_info().version.to_string(),
        autostart: app.autolaunch().is_enabled().unwrap_or(false),
        running: sh.running.load(Ordering::SeqCst),
        watching: sh.watching.load(Ordering::SeqCst),
        log: sh.log.lock().unwrap().clone(),
        hotkey_ok: sh.hotkey.lock().unwrap().is_some(),
    }
}

#[tauri::command]
fn save_settings(app: AppHandle, sh: Sh, mut settings: Settings) -> Result<Settings, String> {
    settings.fix();
    let (old_key, old_active) = {
        let s = sh.settings.lock().unwrap();
        (s.hotkey.clone(), s.active.clone())
    };
    let mut err = None;
    if settings.hotkey != old_key || sh.hotkey.lock().unwrap().is_none() {
        if let Some(old) = sh.hotkey.lock().unwrap().take() {
            let _ = app.global_shortcut().unregister(old);
        }
        match register_hotkey(&app, &settings.hotkey) {
            Ok(sc) => *sh.hotkey.lock().unwrap() = Some(sc),
            Err(e) => {
                // put the previous key back
                if let Ok(sc) = register_hotkey(&app, &old_key) {
                    *sh.hotkey.lock().unwrap() = Some(sc);
                }
                settings.hotkey = old_key.clone();
                err = Some(e);
            }
        }
    }
    if settings.active != old_active && sh.watching.load(Ordering::SeqCst) {
        stop_watch(&app);
    }
    *sh.settings.lock().unwrap() = settings.clone();
    sh.save();
    refresh_tray(&app);
    let _ = app.emit("settings", ());
    match err {
        Some(e) => Err(e),
        None => Ok(settings),
    }
}

#[tauri::command]
fn capture_position() -> Result<(i32, i32), String> {
    new_enigo()?.location().map_err(|e| e.to_string())
}

#[derive(Serialize)]
struct Probe {
    diff: f64,
    matched: bool,
    covered: bool,
    found: Option<(i32, i32)>,
}

#[tauri::command]
fn watch_probe(app: AppHandle, sh: Sh) -> Result<Probe, String> {
    if !pixel::has_permission(false) {
        return Err("Screen Recording permission needed".into());
    }
    let w = sh.settings.lock().unwrap().active_preset().watch;
    if !w.ready() {
        return Err("No area selected".into());
    }
    if w.anywhere() {
        let f = search_screens(&app, &w)?;
        return Ok(Probe { diff: f.map(|x| x.diff).unwrap_or(1.0), matched: f.is_some(), covered: false, found: f.map(|x| (x.x + x.w / 2, x.y + x.h / 2)) });
    }
    let covered = covers_area(&app, &w);
    let (diff, matched) = w.probe()?;
    Ok(Probe { diff, matched, covered, found: None })
}

/// Save one spot under the mouse as a 1 x 1 snapshot.
#[tauri::command]
fn watch_spot(app: AppHandle, sh: Sh) -> Result<Watch, String> {
    let (x, y) = new_enigo()?.location().map_err(|e| e.to_string())?;
    if !pixel::has_permission(true) {
        return Err("Allow Tapline under Privacy & Security, Screen Recording, then reopen it".into());
    }
    let c = pixel::read(x, y)?;
    let w = {
        let mut s = sh.settings.lock().unwrap();
        let id = s.active.clone();
        let p = s.presets.iter_mut().find(|p| p.id == id).ok_or("No preset")?;
        p.watch = Watch { x: Some(x), y: Some(y), w: 1, h: 1, color: Some(c), grid: vec![c], gw: 1, gh: 1, scope: Some("spot".into()), ..p.watch.clone() };
        p.watch.clone()
    };
    sh.save();
    let _ = app.emit("snipped", ());
    Ok(w)
}

// ---------------------------------------------------------------- helper windows

static WIN_SEQ: AtomicU64 = AtomicU64::new(1);

/// A fresh window label each time. Windows keeps a closed window's name for a moment,
/// so reusing one name can fail with "a webview with label ... already exists".
fn fresh_label(prefix: &str) -> String {
    format!("{prefix}-{}", WIN_SEQ.fetch_add(1, Ordering::SeqCst))
}

fn windows_with(app: &AppHandle, prefix: &str) -> Vec<tauri::WebviewWindow> {
    app.webview_windows().into_iter().filter(|(l, _)| l.starts_with(prefix)).map(|(_, w)| w).collect()
}

fn close_all(app: &AppHandle, prefix: &str) {
    for w in windows_with(app, prefix) {
        let _ = w.close();
    }
}

/// Save the spot under the mouse as the place Watch clicks.
#[tauri::command]
fn watch_click_spot(app: AppHandle, sh: Sh) -> Result<(i32, i32), String> {
    let (x, y) = new_enigo()?.location().map_err(|e| e.to_string())?;
    {
        let mut s = sh.settings.lock().unwrap();
        let id = s.active.clone();
        let p = s.presets.iter_mut().find(|p| p.id == id).ok_or("No preset")?;
        p.watch.spot_x = Some(x);
        p.watch.spot_y = Some(y);
        p.watch.action = "spot".into();
    }
    sh.save();
    let _ = app.emit("snipped", ());
    Ok((x, y))
}


// ---------------------------------------------------------------- watch a button by name

/// Colour families for "ready", like Lead Sniper's yellow test, but for any colour.
fn color_family(c: [u8; 3]) -> &'static str {
    let (r, g, b) = (c[0] as f64 / 255.0, c[1] as f64 / 255.0, c[2] as f64 / 255.0);
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let (v, d) = (max, max - min);
    let s = if max > 0.0 { d / max } else { 0.0 };
    if s < 0.42 || v < 0.45 {
        return "none";
    }
    let h = if d == 0.0 {
        0.0
    } else if max == r {
        60.0 * (((g - b) / d) % 6.0)
    } else if max == g {
        60.0 * ((b - r) / d + 2.0)
    } else {
        60.0 * ((r - g) / d + 4.0)
    };
    let h = if h < 0.0 { h + 360.0 } else { h };
    match h {
        h if !(15.0..345.0).contains(&h) => "red",
        h if h < 35.0 => "orange",
        h if h < 70.0 => "yellow",
        h if (80.0..170.0).contains(&h) => "green",
        h if (185.0..265.0).contains(&h) => "blue",
        _ => "none",
    }
}

fn hex(c: [u8; 3]) -> String {
    format!("{:02X}{:02X}{:02X}", c[0], c[1], c[2])
}

/// Does the button's colour mean "ready"? `normal` is the colour it had when Watch started.
fn is_ready(w: &Watch, c: [u8; 3], normal: Option<[u8; 3]>) -> bool {
    match w.ready.as_str() {
        "picked" => w.ready_color.map(|p| pixel::distance(c, p) < 0.14).unwrap_or(false),
        "change" => normal.map(|n| pixel::distance(c, n) > 0.12).unwrap_or(false),
        fam => color_family(c) == fam,
    }
}

fn now_stamp() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f").to_string()
}

/// One line in the Watch log (file + live view).
fn wlog(app: &AppHandle, text: String) {
    let line = format!("{}  {}", now_stamp(), text);
    let sh = app.state::<Arc<Shared>>();
    let path = sh.dir.join("watch.log");
    let _ = std::fs::create_dir_all(&sh.dir);
    if let Ok(meta) = std::fs::metadata(&path) {
        if meta.len() > 2_000_000 {
            let _ = std::fs::rename(&path, sh.dir.join("watch.old.log"));
        }
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        use std::io::Write;
        let _ = writeln!(f, "{line}");
    }
    let _ = app.emit("wlog", line);
}

fn rand_between(a: u32, b: u32) -> u32 {
    if b <= a {
        return a;
    }
    let seed = (now_ms() as u32).wrapping_mul(2654435761) ^ (std::process::id().rotate_left(7));
    a + seed % (b - a + 1)
}

/// Watch loop for "Button by name". Runs on its own thread with its own UI Automation client.
fn name_watch(app: AppHandle, sh: Arc<Shared>, gen: u64, preset_id: String) {
    let alive = || sh.watching.load(Ordering::SeqCst) && sh.watch_gen.load(Ordering::SeqCst) == gen;
    let status = |state: &'static str, text: String| {
        emit_watch(&app, WatchStatus { on: true, state, text, diff: None, matched: state == "running" });
    };
    let stop_with = |text: String| {
        if sh.watch_gen.load(Ordering::SeqCst) == gen {
            sh.watching.store(false, Ordering::SeqCst);
        }
        emit_watch(&app, WatchStatus { on: false, state: "error", text, diff: None, matched: false });
        refresh_tray(&app);
    };
    let u = match uia::Uia::new() {
        Ok(u) => u,
        Err(e) => return stop_with(e),
    };
    let mut target: Option<uia::Target> = None;
    let mut checked = Instant::now() - Duration::from_secs(10);
    let mut last_shot = Instant::now() - Duration::from_secs(3600);
    let mut last_status = Instant::now() - Duration::from_secs(10);
    let mut last_texts = Instant::now() - Duration::from_secs(10);
    let mut normal: Option<[u8; 3]> = None;
    let mut stale_stop = true; // a stop message already on screen at the start doesn't count
    let mut handled: Vec<(String, Instant)> = Vec::new();
    let mut enigo = new_enigo().ok();
    // first press: no wait at all. After that: the gap plus a different random extra each time
    let mut next_gap = Duration::ZERO;
    let mut shots = 0u32;
    let mut stale_won: Option<Option<String>> = None; // a "won" message already on screen at the start
    let mut cfg_at = Instant::now() - Duration::from_secs(10);
    let mut cfg: Option<(Watch, bool, String)> = None;
    let finish_with = |text: String| {
        if sh.watch_gen.load(Ordering::SeqCst) == gen {
            sh.watching.store(false, Ordering::SeqCst);
        }
        emit_watch(&app, WatchStatus { on: false, state: "off", text, diff: None, matched: false });
        refresh_tray(&app);
    };
    wlog(&app, "--- Watch ON".into());

    while alive() {
        // settings are read a few times a second, not on every 4 ms check
        if cfg.is_none() || cfg_at.elapsed() > Duration::from_millis(250) {
            cfg_at = Instant::now();
            let s = sh.settings.lock().unwrap();
            match s.presets.iter().find(|p| p.id == preset_id) {
                Some(p) => cfg = Some((p.watch.clone(), s.notify, p.name.clone())),
                None => break,
            }
        }
        let (w, notify, pname) = cfg.clone().unwrap();
        if !w.by_name() {
            break;
        }

        // keep the button found and its position fresh (once a second)
        if target.as_ref().map(|t| !uia::alive(t.top)).unwrap_or(false) {
            target = None;
        }
        if target.is_none() || checked.elapsed() > Duration::from_millis(1000) {
            checked = Instant::now();
            let refreshed = target.as_ref().and_then(|t| uia::rect_of(&t.el)).filter(|r| r.2 > r.0);
            match (refreshed, target.as_mut()) {
                (Some(r), Some(t)) => t.rect = r,
                _ => {
                    target = u.find_button(&w.name);
                    if let Some(t) = &target {
                        wlog(&app, format!("found \"{}\" in \"{}\"", t.name, t.title));
                    }
                }
            }
        }
        let Some(t) = target.as_ref() else {
            if last_status.elapsed() > Duration::from_millis(500) {
                last_status = Instant::now();
                status("reset", format!("Looking for a button named \"{}\". Open the page that has it.", w.name));
            }
            thread::sleep(Duration::from_millis(250));
            continue;
        };

        // stop / won messages and the follow-up button: 4 times a second for 20 s after a press,
        // otherwise every 2 s, so reading the page never slows down the first press
        let text_every = if last_shot.elapsed() < Duration::from_secs(20) { 250 } else { 2000 };
        if last_texts.elapsed() > Duration::from_millis(text_every) {
            last_texts = Instant::now();
            if !w.stop_texts.is_empty() {
                match u.find_text(t.top, &w.stop_texts) {
                    Some((_, full)) if !stale_stop => {
                        wlog(&app, format!("message: {full}"));
                        wlog(&app, "--- Watch OFF (stop message)".into());
                        return stop_with(format!("Watch stopped: \"{}\" showed up", full.chars().take(120).collect::<String>()));
                    }
                    Some(_) => {}
                    None => stale_stop = false,
                }
            } else {
                stale_stop = false;
            }
            if !w.follow_text.trim().is_empty() && !w.follow_button.trim().is_empty() {
                handled.retain(|(_, at)| at.elapsed() < Duration::from_secs(120));
                if let Some((_, full)) = u.find_text(t.top, &[w.follow_text.clone()]) {
                    if !handled.iter().any(|(txt, _)| *txt == full) {
                        handled.push((full.clone(), Instant::now()));
                        wlog(&app, format!("seen: {full}"));
                        let deadline = Instant::now() + Duration::from_secs(5);
                        thread::sleep(Duration::from_millis(rand_between(200, 600) as u64));
                        while Instant::now() < deadline && alive() {
                            if let Some(b) = u.find_button_in(t.top, w.follow_button.trim()) {
                                if uia::press(&b).is_ok() {
                                    wlog(&app, format!("\"{}\" pressed", w.follow_button.trim()));
                                    break;
                                }
                            }
                            thread::sleep(Duration::from_millis(100));
                        }
                    }
                }
            }
            // it worked: log it and switch Watch off until it's turned on again
            if w.stop_after_win && !w.won_text.is_empty() {
                let now_text = u.find_text(t.top, &[w.won_text.clone()]).map(|(_, full)| full);
                match &stale_won {
                    None => stale_won = Some(now_text), // what was already there when Watch started
                    Some(old) => {
                        if now_text.is_none() {
                            stale_won = Some(None);
                        } else if shots > 0 && now_text != *old && last_shot.elapsed() < Duration::from_secs(30) {
                            let full = now_text.unwrap_or_default();
                            wlog(&app, format!("WON: {full}"));
                            wlog(&app, "--- Watch OFF (got one)".into());
                            if notify {
                                let _ = app.notification().builder().title("Tapline").body(format!("Got it: {full}")).show();
                            }
                            let _ = app.emit("fired", pname.clone());
                            return finish_with(format!("Got it. Watch is off: start it again for the next one. ({})", full.chars().take(100).collect::<String>()));
                        }
                    }
                }
            }
        }

        // the colour check: one pixel just inside the button's left edge
        let (l, tp, r, b) = t.rect;
        let (sx, sy) = (l + 4, tp + (b - tp) / 2);
        let covered = !uia::point_on(t.top, sx, sy);
        let hovered = enigo.as_ref().and_then(|e| e.location().ok()).map(|(mx, my)| mx >= l && mx < r && my >= tp && my < b).unwrap_or(false);
        let color = if covered { None } else { pixel::read(sx, sy).ok() };
        if let Some(c) = color {
            if normal.is_none() && !hovered && w.ready == "change" {
                normal = Some(c);
                wlog(&app, format!("normal colour {}", hex(c)));
            }
        }
        let ready = color.map(|c| !hovered && is_ready(&w, c, normal)).unwrap_or(false);
        let gap_left = next_gap.saturating_sub(last_shot.elapsed());

        if ready && gap_left.is_zero() && !sh.running.load(Ordering::SeqCst) {
            let seen = Instant::now();
            // make sure it hasn't moved, then press it
            if let Some(now) = uia::rect_of(&t.el) {
                if now != t.rect {
                    checked = Instant::now() - Duration::from_secs(10);
                    continue;
                }
            }
            last_shot = Instant::now();
            shots += 1;
            next_gap = Duration::from_millis(w.gap_ms as u64 + if w.fastest { 0 } else { rand_between(0, w.gap_jitter_ms) as u64 });
            let c = color.unwrap_or([0, 0, 0]);
            if w.action == "steps" {
                let _ = start_run(&app, "watch");
                wlog(&app, format!("SHOT  ready seen -> started the Steps tab (colour {})", hex(c)));
            } else {
                let pressed = if w.click_with == "mouse" {
                    match enigo.as_mut() {
                        Some(e) => {
                            let (cx, cy) = ((l + r) / 2, (tp + b) / 2);
                            move_to(e, cx, cy).and_then(|_| e.button(Button::Left, Direction::Click)).map_err(|e| e.to_string())
                        }
                        None => Err("mouse not available".into()),
                    }
                } else {
                    uia::press(&t.el)
                };
                let clicked_ms = seen.elapsed().as_millis();
                if let Err(e) = pressed {
                    wlog(&app, format!("could not press \"{}\": {e}", w.name));
                    target = None;
                    continue;
                }
                // Fastest: no wait, Confirm the moment it shows up. Otherwise a human-like random wait
                let wait = if w.fastest { 0 } else { rand_between(w.wait_min, w.wait_max) };
                if wait > 0 {
                    thread::sleep(Duration::from_millis(wait as u64));
                }
                let after = Instant::now();
                let how = if w.confirm.trim().is_empty() {
                    if w.key_after.is_empty() {
                        "no next step".to_string()
                    } else if let Some(e) = enigo.as_mut() {
                        let _ = e.key(key_from(&w.key_after).unwrap_or(Key::Return), Direction::Click);
                        format!("{} pressed", w.key_after)
                    } else {
                        "no next step".to_string()
                    }
                } else {
                    let deadline = Instant::now() + Duration::from_millis(w.confirm_ms as u64);
                    let mut result = None;
                    while Instant::now() < deadline && alive() {
                        if let Some(btn) = u.find_button_in(t.top, w.confirm.trim()) {
                            if uia::press(&btn).is_ok() {
                                result = Some(format!("{} pressed {} ms after the wait", w.confirm.trim(), after.elapsed().as_millis()));
                                break;
                            }
                        }
                        thread::sleep(Duration::from_millis(if w.fastest { 5 } else { 20 }));
                    }
                    match result {
                        Some(r) => r,
                        None if !alive() => "stopped before Confirm".into(),
                        None if w.enter_fallback => {
                            if uia::is_foreground(t.top) {
                                if let Some(e) = enigo.as_mut() {
                                    let _ = e.key(Key::Return, Direction::Click);
                                }
                            } else {
                                uia::post_enter(t.top);
                            }
                            format!("{} not found in {} s, Enter sent", w.confirm.trim(), w.confirm_ms as f64 / 1000.0)
                        }
                        None => format!("{} not found", w.confirm.trim()),
                    }
                };
                let total = seen.elapsed().as_millis();
                wlog(&app, format!("SHOT  ready seen -> pressed in {clicked_ms} ms | waited {wait} ms | {how} | total {total} ms (colour {})", hex(c)));
                sh.add_log(LogEntry { at: now_ms(), preset: pname.clone(), trigger: "watch".into(), done: 1, total: 1, result: "done".into() });
                let _ = app.emit("log", ());
                let _ = app.emit("fired", pname.clone());
                if notify {
                    let _ = app.notification().builder().title("Tapline").body(format!("Pressed \"{}\" ({total} ms)", t.name)).show();
                }
            }
            continue;
        }

        if last_status.elapsed() > Duration::from_millis(250) {
            last_status = Instant::now();
            let text = if covered {
                format!("\"{}\" is covered by another window", t.name)
            } else if !gap_left.is_zero() {
                format!("Pressed. Next try allowed in {:.1} s", gap_left.as_secs_f64())
            } else {
                format!("Watching \"{}\" (colour {})", t.name, color.map(hex).unwrap_or_else(|| "?".into()))
            };
            status(if covered { "reset" } else if gap_left.is_zero() { "armed" } else { "cooldown" }, text);
        }
        // every 4 ms while it can fire, so the first press comes right after the colour changes
        thread::sleep(Duration::from_millis(if covered || !gap_left.is_zero() { 20 } else { 4 }));
    }
    wlog(&app, "--- Watch OFF".into());
}

#[derive(Serialize)]
struct NameCheck {
    found: bool,
    name: String,
    window: String,
    color: Option<String>,
    family: String,
    ready: bool,
    confirm: bool,
    took_ms: u128,
    note: String,
}

/// "Check now": what Tapline can see of the named button right now.
#[tauri::command]
async fn name_check(app: AppHandle) -> Result<NameCheck, String> {
    let w = app.state::<Arc<Shared>>().settings.lock().unwrap().active_preset().watch;
    let t0 = Instant::now();
    let u = uia::Uia::new()?;
    let Some(t) = u.find_button(&w.name) else {
        return Ok(NameCheck { found: false, name: String::new(), window: String::new(), color: None, family: String::new(), ready: false, confirm: false, took_ms: t0.elapsed().as_millis(), note: format!("No button named \"{}\" in any open window. Open the page that has it, not minimized.", w.name) });
    };
    let (l, tp, _, b) = t.rect;
    let (sx, sy) = (l + 4, tp + (b - tp) / 2);
    let covered = !uia::point_on(t.top, sx, sy);
    let c = if covered { None } else { pixel::read(sx, sy).ok() };
    let confirm = !w.confirm.trim().is_empty() && u.find_button_in(t.top, w.confirm.trim()).is_some();
    let ready = c.map(|c| is_ready(&w, c, None)).unwrap_or(false);
    Ok(NameCheck {
        found: true,
        name: t.name.clone(),
        window: t.title.clone(),
        color: c.map(hex),
        family: c.map(|c| color_family(c).to_string()).unwrap_or_default(),
        ready,
        confirm,
        took_ms: t0.elapsed().as_millis(),
        note: if covered { "Found it, but another window is covering it right now.".into() } else { String::new() },
    })
}

/// Use the named button's current colour as the "ready" colour.
#[tauri::command]
async fn name_pick_color(app: AppHandle) -> Result<String, String> {
    let sh = app.state::<Arc<Shared>>().inner().clone();
    let name = sh.settings.lock().unwrap().active_preset().watch.name;
    let u = uia::Uia::new()?;
    let t = u.find_button(&name).ok_or(format!("No button named \"{name}\" on screen"))?;
    let (l, tp, _, b) = t.rect;
    if !uia::point_on(t.top, l + 4, tp + (b - tp) / 2) {
        return Err("The button is covered by another window".into());
    }
    let c = pixel::read(l + 4, tp + (b - tp) / 2)?;
    {
        let mut s = sh.settings.lock().unwrap();
        let id = s.active.clone();
        if let Some(p) = s.presets.iter_mut().find(|p| p.id == id) {
            p.watch.ready_color = Some(c);
            p.watch.ready = "picked".into();
        }
    }
    sh.save();
    let _ = app.emit("snipped", ());
    Ok(hex(c))
}

#[tauri::command]
fn watch_log(sh: Sh) -> Vec<String> {
    let text = std::fs::read_to_string(sh.dir.join("watch.log")).unwrap_or_default();
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(300)..].iter().map(|s| s.to_string()).collect()
}

#[tauri::command]
fn clear_watch_log(sh: Sh) {
    let _ = std::fs::write(sh.dir.join("watch.log"), "");
}

#[tauri::command]
fn open_watch_log(app: AppHandle, sh: Sh) -> Result<(), String> {
    let path = sh.dir.join("watch.log");
    if !path.exists() {
        let _ = std::fs::write(&path, "");
    }
    app.opener().reveal_item_in_dir(path).map_err(|e| e.to_string())
}

// ---------------------------------------------------------------- snip an area

#[tauri::command]
async fn start_snip(app: AppHandle) -> Result<(), String> {
    if !pixel::has_permission(true) {
        return Err("Allow Tapline under Privacy & Security, Screen Recording, then reopen it".into());
    }
    close_all(&app, "snip-");
    let cur = app.cursor_position().map_err(|e| e.to_string())?;
    let mon = app
        .monitor_from_point(cur.x, cur.y)
        .ok()
        .flatten()
        .or_else(|| app.primary_monitor().ok().flatten())
        .ok_or("No screen found")?;
    let scale = mon.scale_factor();
    let (pos, size) = (mon.position(), mon.size());
    if let Some(main) = app.get_webview_window("main") {
        let _ = main.hide();
    }
    thread::sleep(Duration::from_millis(150));
    WebviewWindowBuilder::new(&app, &fresh_label("snip"), WebviewUrl::App("snip.html".into()))
        .title("Select area")
        .decorations(false)
        .transparent(true)
        .always_on_top(true)
        .skip_taskbar(true)
        .resizable(false)
        .shadow(false)
        .position(pos.x as f64 / scale, pos.y as f64 / scale)
        .inner_size(size.width as f64 / scale, size.height as f64 / scale)
        .visible(false)
        .build()
        .map(|w| {
            // exact pixels on this screen, even when screens use different scaling
            let _ = w.set_position(tauri::PhysicalPosition::new(pos.x, pos.y));
            let _ = w.set_size(tauri::PhysicalSize::new(size.width, size.height));
            let _ = w.show();
            let _ = w.set_focus();
        })
        .map_err(|e| {
            show_main(&app);
            format!("Could not open the area picker: {e}")
        })?;
    Ok(())
}

#[tauri::command]
fn snip_cancel(app: AppHandle, window: tauri::WebviewWindow) {
    let _ = window.close();
    close_all(&app, "snip-");
    show_main(&app);
}

/// Called by the area picker with the box in its own (CSS pixel) coordinates.
#[tauri::command]
fn snip_done(app: AppHandle, window: tauri::WebviewWindow, x: f64, y: f64, w: f64, h: f64) -> Result<(), String> {
    let win = window;
    let pos = win.outer_position().map_err(|e| e.to_string())?;
    let scale = win.scale_factor().map_err(|e| e.to_string())?;
    let _ = win.hide();
    let _ = win.close();
    // Windows works in physical pixels, macOS in points
    let (sx, sy, sw, sh_) = if cfg!(target_os = "macos") {
        (pos.x as f64 / scale + x, pos.y as f64 / scale + y, w, h)
    } else {
        (pos.x as f64 + x * scale, pos.y as f64 + y * scale, w * scale, h * scale)
    };
    let (ax, ay) = (sx.round() as i32, sy.round() as i32);
    let (aw, ah) = ((sw.round() as i32).clamp(1, 1600), (sh_.round() as i32).clamp(1, 1200));
    let app2 = app.clone();
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(600)); // let the picker fully disappear so it isn't in the snapshot
        let sh = app2.state::<Arc<Shared>>();
        let result = pixel::read_area(ax, ay, aw, ah).map(|(px, pw, ph)| {
            let (grid, gw, gh) = pixel::fingerprint(&px, pw, ph, 40);
            let (tw, th) = ((aw / 2).max(1) as usize, (ah / 2).max(1) as usize);
            (grid, gw, gh, pixel::resize(&px, pw, ph, tw, th), tw as u32, th as u32)
        });
        match result {
            Ok((grid, gw, gh, tpl, tw, th)) if !grid.is_empty() => {
                {
                    let mut s = sh.settings.lock().unwrap();
                    let id = s.active.clone();
                    if let Some(p) = s.presets.iter_mut().find(|p| p.id == id) {
                        // too small to search for: watch that exact spot instead
                        let scope = if aw < 8 || ah < 8 { Some("spot".to_string()) } else { p.watch.scope.clone() };
                        let tscale = if cfg!(target_os = "macos") { 1.0 } else { scale };
                        p.watch = Watch { x: Some(ax), y: Some(ay), w: aw, h: ah, color: grid.first().copied(), grid, gw, gh, tpl, tw, th, tscale, scope, ..p.watch.clone() };
                    }
                }
                sh.save();
                let _ = app2.emit("snipped", ());
            }
            Ok(_) => {
                let _ = app2.emit("snip_error", "That area was empty. Try again.");
            }
            Err(e) => {
                let _ = app2.emit("snip_error", e);
            }
        }
        show_main(&app2);
    });
    Ok(())
}

#[tauri::command]
fn run(app: AppHandle) -> Result<(), String> {
    start_run(&app, "manual")
}

#[tauri::command]
fn stop(sh: Sh) {
    *sh.stop_reason.lock().unwrap() = "you pressed Stop".into();
    sh.stop.store(true, Ordering::SeqCst);
}

#[tauri::command]
fn set_watch(app: AppHandle, on: bool) -> Result<(), String> {
    if on {
        start_watch(&app)
    } else {
        stop_watch(&app);
        Ok(())
    }
}

#[tauri::command]
fn set_autostart(app: AppHandle, on: bool) -> Result<bool, String> {
    let m = app.autolaunch();
    let r = if on { m.enable() } else { m.disable() };
    r.map_err(|e| format!("Could not change start at login: {e}"))?;
    Ok(m.is_enabled().unwrap_or(on))
}

#[tauri::command]
fn clear_log(sh: Sh) {
    sh.log.lock().unwrap().clear();
    sh.save_log();
}

#[tauri::command]
fn open_url(app: AppHandle, url: String) -> Result<(), String> {
    let ok = url.starts_with("https://github.com/HanyJr/tapline") || url.starts_with("https://hanyjr.github.io/tapline");
    if !ok {
        return Err("Blocked link".into());
    }
    app.opener().open_url(url, None::<&str>).map_err(|e| e.to_string())
}


// ---------------------------------------------------------------- record mode

#[derive(Clone, Serialize)]
struct RecStatus {
    on: bool,
    count: usize,
    text: String,
}

#[tauri::command]
fn start_record(app: AppHandle) -> Result<(), String> {
    let sh = app.state::<Arc<Shared>>().inner().clone();
    if sh.running.load(Ordering::SeqCst) {
        return Err("Stop the run before recording".into());
    }
    if !input::has_permission(true) {
        return Err("Allow Tapline under Privacy & Security, Input Monitoring, then reopen it".into());
    }
    drop(new_enigo()?); // surfaces a missing Accessibility permission here
    if sh.recording.swap(true, Ordering::SeqCst) {
        return Ok(());
    }
    stop_watch(&app);
    sh.rec_stop.store(false, Ordering::SeqCst);
    let _ = app.global_shortcut().register(esc());
    let hotkey = sh.settings.lock().unwrap().hotkey.clone();
    let stop_key: String = hotkey.rsplit('+').next().unwrap_or("F8").to_string();
    let app = app.clone();

    thread::spawn(move || {
        let emit = |on: bool, count: usize, text: String| {
            let _ = app.emit("rec", RecStatus { on, count, text });
        };
        let enigo = match new_enigo() {
            Ok(e) => e,
            Err(e) => {
                sh.recording.store(false, Ordering::SeqCst);
                let _ = app.global_shortcut().unregister(esc());
                emit(false, 0, e);
                return;
            }
        };
        // 3 second head start
        for n in (1..=3).rev() {
            if sh.rec_stop.load(Ordering::SeqCst) {
                break;
            }
            emit(true, 0, format!("Recording starts in {n}..."));
            thread::sleep(Duration::from_secs(1));
        }
        let mut steps: Vec<Step> = Vec::new();
        let mut last_at = Instant::now();
        let mut last_click: Option<(Instant, i32, i32)> = None;
        let mut last_char = Instant::now() - Duration::from_secs(10);
        let mut prev = input::read();
        let started = Instant::now();
        if !sh.rec_stop.load(Ordering::SeqCst) {
            emit(true, 0, "Recording. Do your clicks and keys now.".into());
        }

        // area of Tapline's own window, so clicks on it are not recorded
        let own_rect = || -> Option<(i32, i32, i32, i32)> {
            let w = app.get_webview_window("main")?;
            if !w.is_visible().unwrap_or(false) {
                return None;
            }
            let p = w.outer_position().ok()?;
            let z = w.outer_size().ok()?;
            let k = if cfg!(target_os = "macos") { w.scale_factor().unwrap_or(1.0) } else { 1.0 };
            Some(((p.x as f64 / k) as i32, (p.y as f64 / k) as i32, (z.width as f64 / k) as i32, (z.height as f64 / k) as i32))
        };

        let push = |steps: &mut Vec<Step>, last_at: &mut Instant, st: Step| {
            let gap = last_at.elapsed().as_secs_f64();
            if let Some(prev) = steps.last_mut() {
                prev.delay = ((gap * 10.0).round() / 10.0).clamp(0.1, 60.0);
            }
            steps.push(st);
            *last_at = Instant::now();
        };

        while !sh.rec_stop.load(Ordering::SeqCst) && steps.len() < 300 && started.elapsed() < Duration::from_secs(600) {
            thread::sleep(Duration::from_millis(10));
            let now = input::read();
            // mouse button pressed
            for (is_down, was_down, button) in [(now.left, prev.left, "left"), (now.right, prev.right, "right")] {
                if is_down && !was_down {
                    if let Ok((x, y)) = enigo.location() {
                        let mine = own_rect().map(|(rx, ry, rw, rh)| x >= rx && x < rx + rw && y >= ry && y < ry + rh).unwrap_or(false);
                        if mine {
                            continue;
                        }
                        // second left click close by = double-click
                        let dbl = button == "left"
                            && last_click.map(|(t, lx, ly)| t.elapsed() < Duration::from_millis(400) && (lx - x).abs() <= 4 && (ly - y).abs() <= 4).unwrap_or(false)
                            && steps.last().map(|s| s.kind == "click" && s.button == "left").unwrap_or(false);
                        if dbl {
                            if let Some(s) = steps.last_mut() {
                                s.button = "double".into();
                            }
                            last_click = None;
                        } else {
                            push(&mut steps, &mut last_at, Step { kind: "click".into(), x: Some(x), y: Some(y), button: button.into(), ..Step::default() });
                            if button == "left" {
                                last_click = Some((Instant::now(), x, y));
                            }
                        }
                        emit(true, steps.len(), format!("Recording · {} steps", steps.len()));
                    }
                }
            }
            // keys pressed
            for k in now.keys.iter().filter(|k| !prev.keys.contains(k)) {
                if *k == "Escape" || *k == stop_key.as_str() {
                    continue; // these stop the recording
                }
                let mods: Vec<String> = now.mods.iter().map(|m| m.to_string()).collect();
                let only_shift = mods.iter().all(|m| m == "Shift");
                let typable = k.len() == 1 || *k == "Space";
                if typable && only_shift && !(mods.len() == 1 && k.chars().all(|c| c.is_ascii_digit())) {
                    let c = if *k == "Space" {
                        ' '
                    } else {
                        let ch = k.chars().next().unwrap_or(' ');
                        if mods.is_empty() { ch.to_ascii_lowercase() } else { ch.to_ascii_uppercase() }
                    };
                    let join = last_char.elapsed() < Duration::from_millis(1500) && steps.last().map(|s| s.kind == "text").unwrap_or(false);
                    if join {
                        if let Some(s) = steps.last_mut() {
                            s.text.push(c);
                        }
                        last_at = Instant::now();
                    } else {
                        push(&mut steps, &mut last_at, Step { kind: "text".into(), text: c.to_string(), ..Step::default() });
                    }
                    last_char = Instant::now();
                } else {
                    push(&mut steps, &mut last_at, Step { kind: "key".into(), key: k.to_string(), mods, ..Step::default() });
                }
                emit(true, steps.len(), format!("Recording · {} steps", steps.len()));
            }
            prev = now;
        }

        let _ = app.global_shortcut().unregister(esc());
        sh.recording.store(false, Ordering::SeqCst);
        if steps.is_empty() {
            emit(false, 0, "Nothing was recorded".into());
            return;
        }
        if let Some(s) = steps.last_mut() {
            s.delay = 0.3;
        }
        let count = steps.len();
        let name = {
            let mut s = sh.settings.lock().unwrap();
            let n = s.presets.iter().filter(|p| p.name.starts_with("Recording")).count() + 1;
            let p = Preset { id: format!("r{}", now_ms()), name: format!("Recording {n}"), steps, ..Preset::default() };
            let name = p.name.clone();
            s.active = p.id.clone();
            s.presets.push(p);
            name
        };
        sh.save();
        refresh_tray(&app);
        emit(false, count, format!("Saved {count} steps as \"{name}\""));
    });
    Ok(())
}

#[tauri::command]
fn stop_record(sh: Sh) {
    sh.rec_stop.store(true, Ordering::SeqCst);
}


// ---------------------------------------------------------------- ghost preview

/// Converts a spot in Tapline's screen coordinates to CSS pixels inside a monitor, if it is on it.
fn on_monitor(m: &tauri::Monitor, x: i32, y: i32) -> Option<(f64, f64)> {
    let k = m.scale_factor();
    let (p, z) = (m.position(), m.size());
    if cfg!(target_os = "macos") {
        // spots are in points, monitor values in physical pixels
        let (mx, my, mw, mh) = (p.x as f64 / k, p.y as f64 / k, z.width as f64 / k, z.height as f64 / k);
        let (fx, fy) = (x as f64, y as f64);
        (fx >= mx && fx < mx + mw && fy >= my && fy < my + mh).then(|| (fx - mx, fy - my))
    } else {
        let inside = x >= p.x && x < p.x + z.width as i32 && y >= p.y && y < p.y + z.height as i32;
        inside.then(|| ((x - p.x) as f64 / k, (y - p.y) as f64 / k))
    }
}

#[tauri::command]
async fn preview_steps(app: AppHandle) -> Result<usize, String> {
    let sh = app.state::<Arc<Shared>>().inner().clone();
    let (preset, accent) = {
        let s = sh.settings.lock().unwrap();
        (s.active_preset(), s.accent.clone())
    };
    let spots: Vec<(usize, i32, i32, String)> = preset
        .steps
        .iter()
        .enumerate()
        .filter(|(_, st)| st.kind == "click" && st.x.is_some() && st.y.is_some())
        .map(|(i, st)| (i + 1, st.x.unwrap(), st.y.unwrap(), st.button.clone()))
        .collect();
    if spots.is_empty() {
        return Err("No click spots to show yet".into());
    }
    let monitors = app.available_monitors().map_err(|e| e.to_string())?;
    close_all(&app, "ghost-");
    let mut opened = Vec::new();
    for (mi, m) in monitors.iter().enumerate() {
        let here: Vec<serde_json::Value> = spots
            .iter()
            .filter_map(|(n, x, y, b)| on_monitor(m, *x, *y).map(|(cx, cy)| serde_json::json!({ "n": n, "x": cx, "y": cy, "button": b })))
            .collect();
        if here.is_empty() {
            continue;
        }
        let label = fresh_label(&format!("ghost-{mi}"));
        sh.ghost.lock().unwrap().insert(label.clone(), serde_json::json!({ "spots": here, "accent": accent }));
        let k = m.scale_factor();
        let (p, z) = (m.position(), m.size());
        let w = WebviewWindowBuilder::new(&app, &label, WebviewUrl::App("ghost.html".into()))
            .title("Preview")
            .decorations(false)
            .transparent(true)
            .always_on_top(true)
            .skip_taskbar(true)
            .resizable(false)
            .shadow(false)
            .focused(false)
            .position(p.x as f64 / k, p.y as f64 / k)
            .inner_size(z.width as f64 / k, z.height as f64 / k)
            .visible(false)
            .build()
            .map_err(|e| format!("Could not show the preview: {e}"))?;
        let _ = w.set_position(tauri::PhysicalPosition::new(p.x, p.y));
        let _ = w.set_size(tauri::PhysicalSize::new(z.width, z.height));
        let _ = w.set_ignore_cursor_events(true);
        let _ = w.show();
        opened.push(label);
    }
    let app2 = app.clone();
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(3200));
        for l in opened {
            if let Some(w) = app2.get_webview_window(&l) {
                let _ = w.close();
            }
            app2.state::<Arc<Shared>>().ghost.lock().unwrap().remove(&l);
        }
    });
    Ok(spots.len())
}

#[tauri::command]
fn ghost_data(window: tauri::WebviewWindow, sh: Sh) -> serde_json::Value {
    sh.ghost.lock().unwrap().get(window.label()).cloned().unwrap_or(serde_json::json!({ "spots": [] }))
}

// ---------------------------------------------------------------- mini bar

fn open_mini(app: &AppHandle) -> Result<(), String> {
    if let Some(w) = windows_with(app, "mini-").into_iter().next() {
        let _ = w.show();
        let _ = w.set_focus();
    } else {
        let (x, y) = app
            .primary_monitor()
            .ok()
            .flatten()
            .map(|m| {
                let k = m.scale_factor();
                ((m.position().x as f64 + m.size().width as f64) / k - 360.0, m.position().y as f64 / k + 48.0)
            })
            .unwrap_or((40.0, 40.0));
        WebviewWindowBuilder::new(app, &fresh_label("mini"), WebviewUrl::App("mini.html".into()))
            .title("Tapline")
            .decorations(false)
            .transparent(true)
            .always_on_top(true)
            .skip_taskbar(true)
            .resizable(false)
            .shadow(false)
            .inner_size(336.0, 60.0)
            .position(x, y)
            .build()
            .map_err(|e| format!("Could not open the mini bar: {e}"))?;
    }
    if let Some(main) = app.get_webview_window("main") {
        let _ = main.hide();
    }
    Ok(())
}

#[tauri::command]
async fn show_mini(app: AppHandle) -> Result<(), String> {
    open_mini(&app)
}

#[tauri::command]
fn close_mini(app: AppHandle, open_main: bool) {
    close_all(&app, "mini-");
    if open_main {
        show_main(&app);
    }
}

/// Called by the window when GitHub has a newer version, so the tray can offer it too.

// ---------------------------------------------------------------- update from inside the app

/// Files Tapline downloads itself don't get Windows' "came from another computer" block
/// (or the Mac quarantine), so updates install without Unblock / Open Anyway.
const UPDATE_WIN: &str = "https://github.com/HanyJr/tapline/releases/latest/download/Tapline-Windows-Setup.exe";
const UPDATE_MAC: &str = "https://github.com/HanyJr/tapline/releases/latest/download/Tapline-Mac.dmg";

static UPDATING: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Serialize)]
struct UpdStage {
    stage: &'static str, // "download" | "install" | "error"
    text: String,
}

fn upd(app: &AppHandle, stage: &'static str, text: impl Into<String>) {
    let _ = app.emit("update-stage", UpdStage { stage, text: text.into() });
}

#[cfg(target_os = "windows")]
fn download_to(url: &str, path: &std::path::Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
    use windows_sys::Win32::System::Com::Urlmon::URLDownloadToFileW;
    let w = |s: &std::ffi::OsStr| s.encode_wide().chain(Some(0)).collect::<Vec<u16>>();
    let u = w(std::ffi::OsStr::new(url));
    let p = w(path.as_os_str());
    let _ = std::fs::remove_file(path);
    // Windows' own downloader: uses the computer's proxy settings, like the browser
    let hr = unsafe {
        CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32);
        URLDownloadToFileW(std::ptr::null_mut(), u.as_ptr(), p.as_ptr(), 0, std::ptr::null_mut())
    };
    if hr != 0 {
        return Err(format!("Download failed (code {:#X})", hr as u32));
    }
    // make sure no "came from another computer" mark is left on it
    let _ = std::fs::remove_file(format!("{}:Zone.Identifier", path.display()));
    Ok(())
}

#[cfg(not(target_os = "windows"))]
fn download_to(url: &str, path: &std::path::Path) -> Result<(), String> {
    let out = std::process::Command::new("curl")
        .args(["-fsSL", "--retry", "2", "--connect-timeout", "20", "-o"])
        .arg(path)
        .arg(url)
        .output()
        .map_err(|e| format!("Download failed: {e}"))?;
    if !out.status.success() {
        return Err(format!("Download failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(())
}

fn do_update(app: &AppHandle, version: &str) -> Result<(), String> {
    let dir = std::env::temp_dir().join("tapline-update");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let label = if version.is_empty() { "the new version".to_string() } else { format!("Tapline {version}") };
    upd(app, "download", format!("Downloading {label}..."));
    if cfg!(target_os = "windows") {
        let path = dir.join("Tapline-Windows-Setup.exe");
        download_to(UPDATE_WIN, &path)?;
        let head = std::fs::read(&path).map_err(|e| e.to_string())?;
        if head.len() < 1_000_000 || !head.starts_with(b"MZ") {
            return Err("The download didn't finish properly. Try again.".into());
        }
        upd(app, "install", format!("Installing {label}. Tapline closes and opens again by itself."));
        // /P: progress bar only, /UPDATE: keep everything, /R: open Tapline again when done
        std::process::Command::new(&path).args(["/P", "/UPDATE", "/R"]).spawn().map_err(|e| format!("Couldn't start the installer: {e}"))?;
        thread::sleep(Duration::from_millis(700));
        app.exit(0);
        Ok(())
    } else if cfg!(target_os = "macos") {
        let dmg = dir.join("Tapline-Mac.dmg");
        download_to(UPDATE_MAC, &dmg)?;
        // the running app bundle: .../Tapline.app/Contents/MacOS/tapline
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let bundle = exe.ancestors().nth(3).filter(|p| p.extension().map(|e| e == "app").unwrap_or(false)).ok_or("Tapline isn't running from an app bundle")?.to_path_buf();
        let mnt = dir.join("mnt");
        let _ = std::process::Command::new("hdiutil").arg("detach").arg(&mnt).args(["-force", "-quiet"]).status();
        let ok = std::process::Command::new("hdiutil").arg("attach").arg(&dmg).args(["-nobrowse", "-quiet", "-noautoopen", "-mountpoint"]).arg(&mnt).status().map(|s| s.success()).unwrap_or(false);
        if !ok {
            return Err("Couldn't open the downloaded disk image".into());
        }
        let new_app = std::fs::read_dir(&mnt).map_err(|e| e.to_string())?.flatten().map(|e| e.path()).find(|p| p.extension().map(|e| e == "app").unwrap_or(false)).ok_or("No app found in the download")?;
        upd(app, "install", format!("Installing {label}. Tapline closes and opens again by itself."));
        let q = |p: &std::path::Path| format!("'{}'", p.display().to_string().replace('\'', "'\\''"));
        let script = format!(
            "sleep 1; rm -rf {b}.old; mv {b} {b}.old && ditto {n} {b} && rm -rf {b}.old || mv {b}.old {b}; hdiutil detach {m} -quiet; xattr -dr com.apple.quarantine {b} 2>/dev/null; open {b}",
            b = q(&bundle),
            n = q(&new_app),
            m = q(&mnt)
        );
        std::process::Command::new("/bin/sh").args(["-c", &script]).spawn().map_err(|e| e.to_string())?;
        thread::sleep(Duration::from_millis(300));
        app.exit(0);
        Ok(())
    } else {
        Err("Updating from inside the app works on Windows and Mac".into())
    }
}

#[tauri::command]
async fn install_update(app: AppHandle, version: String) -> Result<(), String> {
    if UPDATING.swap(true, Ordering::SeqCst) {
        return Err("Already updating".into());
    }
    let app2 = app.clone();
    let r = tauri::async_runtime::spawn_blocking(move || do_update(&app2, &version)).await.map_err(|e| e.to_string()).and_then(|r| r);
    UPDATING.store(false, Ordering::SeqCst);
    if let Err(e) = &r {
        upd(&app, "error", e.clone());
    }
    r
}

#[tauri::command]
fn set_update(sh: Sh, version: String, url: String) {
    if !url.starts_with("https://github.com/HanyJr/tapline") {
        return;
    }
    *sh.update_url.lock().unwrap() = Some(url);
    if let Some(item) = sh.update_item.lock().unwrap().as_ref() {
        let _ = item.set_text(format!("Update to {version}"));
        let _ = item.set_enabled(true);
    }
}

#[tauri::command]
fn copy_text(app: AppHandle, text: String) -> Result<(), String> {
    app.clipboard().write_text(text).map_err(|e| e.to_string())
}

// ---------------------------------------------------------------- app

fn load_settings(dir: &PathBuf) -> Settings {
    if let Some(s) = std::fs::read_to_string(dir.join("settings.v2.json")).ok().and_then(|t| serde_json::from_str::<Settings>(&t).ok()) {
        let mut s = s;
        s.fix();
        return s;
    }
    let mut s = Settings::default();
    if let Some(old) = std::fs::read_to_string(dir.join("settings.json")).ok().and_then(|t| serde_json::from_str::<LegacySettings>(&t).ok()) {
        let p = &mut s.presets[0];
        p.steps[0].x = old.x;
        p.steps[0].y = old.y;
        p.rounds = old.count.unwrap_or(2);
        p.round_wait = old.wait.unwrap_or(2.0);
    }
    s.fix();
    s
}

fn show_main(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run_app() {
    tauri::Builder::default()
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_autostart::init(tauri_plugin_autostart::MacosLauncher::LaunchAgent, None))
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(|app, shortcut, event| {
                    if event.state() != ShortcutState::Pressed {
                        return;
                    }
                    // a key Tapline itself just pressed, not the user
                    let quiet = app.state::<Arc<Shared>>().quiet_until.lock().map(|t| Instant::now() < *t).unwrap_or(false);
                    if quiet {
                        return;
                    }
                    if *shortcut == esc() {
                        stop_everything(app);
                        return;
                    }
                    let mine = app.state::<Arc<Shared>>().hotkey.lock().map(|h| h.as_ref() == Some(shortcut)).unwrap_or(false);
                    if mine {
                        toggle_run(app);
                    }
                })
                .build(),
        )
        .setup(|app| {
            let dir = app.path().app_config_dir().unwrap_or_else(|_| PathBuf::from("."));
            let settings = load_settings(&dir);
            let log: Vec<LogEntry> = std::fs::read_to_string(dir.join("log.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
            let hotkey_text = settings.hotkey.clone();
            let shared = Arc::new(Shared {
                settings: Mutex::new(settings),
                running: AtomicBool::new(false),
                stop: AtomicBool::new(false),
                watching: AtomicBool::new(false),
                watch_gen: AtomicU64::new(0),
                log: Mutex::new(log),
                dir,
                hotkey: Mutex::new(None),
                quiet_until: Mutex::new(Instant::now()),
                recording: AtomicBool::new(false),
                rec_stop: AtomicBool::new(false),
                stop_reason: Mutex::new(String::new()),
                update_url: Mutex::new(None),
                update_item: Mutex::new(None),
                ghost: Mutex::new(Default::default()),
                tray: Mutex::new(None),
            });
            app.manage(shared.clone());
            let handle = app.handle().clone();

            // Start/stop key; Tapline still works with its buttons if this fails
            if let Ok(sc) = register_hotkey(&handle, &hotkey_text) {
                *shared.hotkey.lock().unwrap() = Some(sc);
            }

            // Tray / menu bar
            let show_i = MenuItem::with_id(app, "show", "Show Tapline", true, None::<&str>)?;
            let run_i = MenuItem::with_id(app, "run", "Run", true, None::<&str>)?;
            let watch_i = MenuItem::with_id(app, "watch", "Turn Watch on", true, None::<&str>)?;
            let mini_i = MenuItem::with_id(app, "mini", "Mini bar", true, None::<&str>)?;
            let upd_i = MenuItem::with_id(app, "update", "Tapline is up to date", false, None::<&str>)?;
            let check_i = MenuItem::with_id(app, "check", "Check for updates", true, None::<&str>)?;
            let sep = PredefinedMenuItem::separator(app)?;
            let quit_i = MenuItem::with_id(app, "quit", "Quit Tapline", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&show_i, &mini_i, &run_i, &watch_i, &sep, &upd_i, &check_i, &quit_i])?;
            *shared.update_item.lock().unwrap() = Some(upd_i.clone());
            *shared.tray.lock().unwrap() = Some((run_i.clone(), watch_i.clone()));

            let mut tray = TrayIconBuilder::with_id("main")
                .menu(&menu)
                .tooltip("Tapline: ready")
                .show_menu_on_left_click(cfg!(target_os = "macos"))
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "show" => show_main(app),
                    "mini" => {
                        let _ = open_mini(app);
                    }
                    "run" => toggle_run(app),
                    "watch" => {
                        let on = app.state::<Arc<Shared>>().watching.load(Ordering::SeqCst);
                        if on {
                            stop_watch(app);
                        } else if let Err(e) = start_watch(app) {
                            show_main(app);
                            emit_watch(app, WatchStatus { on: false, state: "error", text: e, diff: None, matched: false });
                        }
                    }
                    "check" => {
                        show_main(app);
                        let _ = app.emit("check-updates", ());
                    }
                    "update" => {
                        show_main(app);
                        let _ = app.emit("do-update", ());
                        let url: Option<String> = None;
                        if let Some(u) = url {
                            let _ = app.opener().open_url(u, None::<&str>);
                        }
                    }
                    "quit" => app.exit(0),
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = event {
                        if !cfg!(target_os = "macos") {
                            show_main(tray.app_handle());
                        }
                    }
                });
            if let Some(icon) = app.default_window_icon() {
                tray = tray.icon(icon.clone());
            }
            tray.build(app)?;
            refresh_tray(&handle);
            #[cfg(debug_assertions)]
            if std::env::var("TAPLINE_SELFTEST").as_deref() == Ok("watch") {
                // Self-test: snip a red button, let it move and turn grey, then red again somewhere
                // else. Watch must find it at its new place and click it.
                let h = handle.clone();
                thread::spawn(move || {
                    thread::sleep(Duration::from_millis(2500));
                    let (ax, ay, aw, ah) = (140, 130, 180, 50);
                    let (px, pw, ph) = pixel::read_area(ax, ay, aw, ah).expect("snip");
                    let (tw, th) = ((aw / 2) as usize, (ah / 2) as usize);
                    let tpl = pixel::resize(&px, pw, ph, tw, th);
                    eprintln!("SELFTEST snapshot color {:?}", tpl[tw / 6 + (th / 4) * tw]);
                    {
                        let sh = h.state::<Arc<Shared>>();
                        let mut s = sh.settings.lock().unwrap();
                        s.corner_stop = true;
                        let id = s.active.clone();
                        let p = s.presets.iter_mut().find(|p| p.id == id).unwrap();
                        p.watch = Watch { x: Some(ax), y: Some(ay), w: aw, h: ah, grid: vec![[0, 0, 0]], gw: 1, gh: 1, tpl, tw: tw as u32, th: th as u32, tscale: 1.0, scope: Some("anywhere".into()), action: "center".into(), key_after: String::new(), cooldown: 2.0, ..Watch::default() };
                    }
                    if let Some(w) = h.get_webview_window("main") {
                        let _ = w.set_position(tauri::PhysicalPosition::new(1180, 600));
                    }
                    eprintln!("SELFTEST start_watch -> {:?}", start_watch(&h));
                    thread::sleep(Duration::from_secs(16));
                    let sh = h.state::<Arc<Shared>>();
                    let log: Vec<String> = sh.log.lock().unwrap().iter().map(|e| format!("{} {} {}/{}", e.trigger, e.result, e.done, e.total)).collect();
                    eprintln!("SELFTEST runs {:?}", log);
                    h.exit(0);
                });
            }
            #[cfg(debug_assertions)]
            if std::env::var("TAPLINE_SELFTEST").as_deref() == Ok("1") {
                // Self-test: start a run from a background thread, exactly like Watch does.
                let h = handle.clone();
                thread::spawn(move || {
                    thread::sleep(Duration::from_secs(3));
                    {
                        let sh = h.state::<Arc<Shared>>();
                        let mut s = sh.settings.lock().unwrap();
                        let id = s.active.clone();
                        let p = s.presets.iter_mut().find(|p| p.id == id).unwrap();
                        p.steps[0].x = Some(900); // Steps tab spot: Watch must NOT use it
                        p.steps[0].y = Some(700);
                        p.rounds = 1;
                        // watched area 280,290 40x20 -> Watch clicks its middle, 300,300
                        p.watch.x = Some(280);
                        p.watch.y = Some(290);
                        p.watch.w = 40;
                        p.watch.h = 20;
                        p.watch.action = "center".into();
                    }
                    if let Ok(mut e) = new_enigo() {
                        let _ = e.move_mouse(0, 0, Coordinate::Abs); // mouse resting in a corner
                    }
                    thread::sleep(Duration::from_millis(300));
                    eprintln!("SELFTEST start_run -> {:?}", start_run(&h, "watch"));
                    thread::sleep(Duration::from_secs(3));
                    let sh = h.state::<Arc<Shared>>();
                    let log = sh.log.lock().unwrap().last().map(|e| format!("{} {}/{}", e.result, e.done, e.total));
                    eprintln!("SELFTEST running={} last_log={:?}", sh.running.load(Ordering::SeqCst), log);
                    h.exit(0);
                });
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                let keep = window.app_handle().state::<Arc<Shared>>().settings.lock().map(|s| s.tray_on_close).unwrap_or(false);
                if keep {
                    api.prevent_close();
                    let _ = window.hide();
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            get_all,
            save_settings,
            capture_position,
            watch_probe,
            watch_spot,
            name_check,
            name_pick_color,
            watch_log,
            clear_watch_log,
            open_watch_log,
            watch_click_spot,
            start_snip,
            snip_cancel,
            snip_done,
            start_record,
            stop_record,
            preview_steps,
            ghost_data,
            show_mini,
            close_mini,
            copy_text,
            set_update,
            install_update,
            run,
            stop,
            set_watch,
            set_autostart,
            clear_log,
            open_url
        ])
        .run(tauri::generate_context!())
        .expect("error while running Tapline");
}

#[cfg(test)]
mod corner_tests {
    use super::at_outer_corner;

    // main screen 1920x1080 at 0,0; second screen 1920x1080 to its right
    const SIDE: [(i32, i32, i32, i32); 2] = [(0, 0, 1920, 1080), (1920, 0, 1920, 1080)];

    #[test]
    fn outer_corners_count() {
        assert!(at_outer_corner(&SIDE, 0, 0));
        assert!(at_outer_corner(&SIDE, 3839, 0));
        assert!(at_outer_corner(&SIDE, 0, 1079));
        assert!(at_outer_corner(&SIDE, 3839, 1079));
    }

    #[test]
    fn where_screens_meet_is_not_a_corner() {
        assert!(!at_outer_corner(&SIDE, 1919, 0));
        assert!(!at_outer_corner(&SIDE, 1920, 0));
        assert!(!at_outer_corner(&SIDE, 1919, 1079));
    }

    #[test]
    fn middle_and_edges_are_not_corners() {
        assert!(!at_outer_corner(&SIDE, 960, 540));
        assert!(!at_outer_corner(&SIDE, 1000, 0));
        assert!(!at_outer_corner(&SIDE, 0, 500));
    }

    #[test]
    fn second_screen_on_the_left_with_negative_coordinates() {
        let left = [(0, 0, 1920, 1080), (-1280, 0, 1280, 1024)];
        assert!(at_outer_corner(&left, -1280, 0));
        assert!(!at_outer_corner(&left, -1, 0)); // meeting point
        assert!(at_outer_corner(&left, -1280, 1023));
    }

    #[test]
    fn stacked_screens_and_different_sizes() {
        let stacked = [(0, 0, 1920, 1080), (0, -900, 1600, 900)];
        assert!(at_outer_corner(&stacked, 0, -900));
        assert!(!at_outer_corner(&stacked, 0, -1)); // top-left of main is covered by the screen above
        assert!(at_outer_corner(&stacked, 1919, 0)); // main screen sticks out past the smaller one
    }
}

#[cfg(test)]
mod color_tests {
    use super::*;
    fn w(ready: &str) -> Watch {
        Watch { ready: ready.into(), ..Watch::default() }
    }
    #[test]
    fn families() {
        assert_eq!(color_family([242, 194, 48]), "yellow"); // amber "New leads"
        assert_eq!(color_family([255, 235, 59]), "yellow");
        assert_eq!(color_family([245, 130, 32]), "orange");
        assert_eq!(color_family([220, 40, 40]), "red");
        assert_eq!(color_family([40, 170, 80]), "green");
        assert_eq!(color_family([30, 100, 220]), "blue");
    }
    #[test]
    fn plain_colors_are_not_ready() {
        for c in [[255, 255, 255], [240, 240, 240], [30, 30, 30], [128, 128, 128], [200, 205, 215], [27, 42, 74]] {
            assert_eq!(color_family(c), "none", "{c:?}");
            assert!(!is_ready(&w("yellow"), c, None));
        }
    }
    #[test]
    fn picked_and_change() {
        let mut p = w("picked");
        p.ready_color = Some([242, 194, 48]);
        assert!(is_ready(&p, [240, 192, 50], None));
        assert!(!is_ready(&p, [27, 42, 74], None));
        assert!(is_ready(&w("change"), [242, 194, 48], Some([27, 42, 74])));
        assert!(!is_ready(&w("change"), [28, 43, 75], Some([27, 42, 74])));
        assert!(!is_ready(&w("change"), [242, 194, 48], None));
    }
}
