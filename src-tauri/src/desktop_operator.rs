//! Native Windows Desktop & Browser Operator (Step 10).
//!
//! Executes natural-language OS and browser tasks: launching apps, typing /
//! pasting text, querying the UI tree with bounding boxes, calibrated clicks
//! and hotkeys, canvas stroke drawing (MS Paint sketching), and screen
//! captures offloaded to `.katana/offload/` for vision-model review.
//!
//! Safety: a global [`ABORT`] kill-switch (Escape / panic button / REST
//! endpoint) halts every action sequence, and a Katana Breakpoint Gate
//! (`BreakpointPaused`) fires before final submission buttons (Submit / Pay /
//! Send / Delete) unless `auto_approve_desktop` is ON.

use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::events::{EventBus, OrchEvent};

// ---- Kill-switch & event bus ------------------------------------------------

/// Global emergency abort flag (Escape / panic button / REST endpoint).
pub static ABORT: AtomicBool = AtomicBool::new(false);

static BUS: OnceLock<EventBus> = OnceLock::new();

/// Wire the shared event bus once at engine build time.
pub fn init_bus(bus: &EventBus) {
    let _ = BUS.set(bus.clone());
}

fn bus() -> Option<&'static EventBus> {
    BUS.get()
}

/// Trigger the emergency kill-switch (idempotent).
pub fn abort() {
    ABORT.store(true, Ordering::SeqCst);
}

/// Clear the kill-switch before starting a fresh action sequence.
pub fn clear_abort() {
    ABORT.store(false, Ordering::SeqCst);
}

pub fn aborted() -> bool {
    ABORT.load(Ordering::SeqCst)
}

fn check_abort() -> Result<(), String> {
    if aborted() {
        Err("operator aborted by kill-switch (Escape / panic button)".into())
    } else {
        Ok(())
    }
}

pub fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

// ---- Danger gate (Breakpoint Gate before final submission buttons) ----------

/// Labels that must never be clicked blindly (form submit / pay / send / delete).
pub const DANGEROUS_LABELS: &[&str] = &[
    "submit",
    "pay",
    "send",
    "delete",
    "purchase",
    "place order",
    "confirm order",
    "checkout",
];

pub fn is_dangerous_label(label: &str) -> bool {
    let l = label.to_lowercase();
    DANGEROUS_LABELS.iter().any(|d| l.contains(d))
}

/// Pure gate decision: `Proceed` or `Paused(label)` when a dangerous control
/// would be clicked without `auto_approve_desktop` and without explicit confirm.
#[derive(Debug, Clone, PartialEq)]
pub enum Gate {
    Proceed,
    Paused(String),
}

pub fn gate_check(label: &str, auto_approve: bool, confirm: bool) -> Gate {
    if is_dangerous_label(label) && !auto_approve && !confirm {
        Gate::Paused(label.to_string())
    } else {
        Gate::Proceed
    }
}

fn emit_gate_paused(node_id: &str, label: &str) {
    if let Some(b) = bus() {
        b.emit(OrchEvent::BreakpointPaused {
            node_id: node_id.into(),
            blueprint: json!({
                "gate": "desktop-operator",
                "label": label,
                "hint": "review the control, then retry with confirm=true or toggle auto_approve_desktop"
            }),
        });
    }
}

// ---- Stroke coordinate mapping (pure, unit-testable) ------------------------

/// Canvas box as `[x, y, w, h]` in absolute screen pixels.
pub type Canvas = [f64; 4];

/// Map normalized (0..1) stroke points onto the canvas box. With `smooth`,
/// one Chaikin corner-cutting pass turns polylines into smooth curves while
/// preserving the exact endpoints.
pub fn map_stroke(canvas: Canvas, pts: &[[f64; 2]], smooth: bool) -> Vec<(i32, i32)> {
    let abs: Vec<(f64, f64)> = pts
        .iter()
        .map(|p| (canvas[0] + p[0] * canvas[2], canvas[1] + p[1] * canvas[3]))
        .collect();
    if abs.is_empty() {
        return Vec::new();
    }
    if !smooth || abs.len() < 3 {
        return abs
            .iter()
            .map(|(x, y)| (x.round() as i32, y.round() as i32))
            .collect();
    }
    let mut out = vec![abs[0]];
    for w in abs.windows(2) {
        let (a, b) = (w[0], w[1]);
        out.push((0.75 * a.0 + 0.25 * b.0, 0.75 * a.1 + 0.25 * b.1));
        out.push((0.25 * a.0 + 0.75 * b.0, 0.25 * a.1 + 0.75 * b.1));
    }
    out.push(*abs.last().unwrap());
    out.iter()
        .map(|(x, y)| (x.round() as i32, y.round() as i32))
        .collect()
}

/// Palette swatch click point: `n` swatches laid across the bottom edge of
/// the canvas box; returns the center of swatch `idx`.
pub fn palette_point(canvas: Canvas, idx: usize, n: usize) -> (i32, i32) {
    let n = n.max(1);
    let x = canvas[0] + ((idx as f64 + 0.5) / n as f64) * canvas[2];
    let y = canvas[1] + canvas[3] * 0.96;
    (x.round() as i32, y.round() as i32)
}

/// One parsed stroke: absolute screen points + smoothing flag.
pub type StrokePlan = (Vec<(i32, i32)>, bool);

/// Parse a `desktop_draw_strokes` spec:
/// `{ "canvas": [x,y,w,h], "strokes": [{"points": [[nx,ny]...], "smooth": bool}],
///    "palette": [[r,g,b]...], "selected": i }`
pub fn parse_strokes(spec: &Value) -> Result<(Canvas, Vec<StrokePlan>), String> {
    let canvas: Canvas = spec
        .get("canvas")
        .and_then(|c| c.as_array())
        .and_then(|a| {
            if a.len() == 4 {
                Some([
                    a[0].as_f64()?,
                    a[1].as_f64()?,
                    a[2].as_f64()?,
                    a[3].as_f64()?,
                ])
            } else {
                None
            }
        })
        .ok_or("missing/invalid canvas [x,y,w,h]")?;
    let mut out = Vec::new();
    if let Some(strokes) = spec.get("strokes").and_then(|s| s.as_array()) {
        for st in strokes {
            let smooth = st.get("smooth").and_then(|s| s.as_bool()).unwrap_or(true);
            let norm: Vec<[f64; 2]> = st
                .get("points")
                .and_then(|p| p.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|p| Some([p.get(0)?.as_f64()?, p.get(1)?.as_f64()?]))
                        .collect()
                })
                .unwrap_or_default();
            if norm.len() >= 2 {
                out.push((map_stroke(canvas, &norm, smooth), smooth));
            }
        }
    }
    if out.is_empty() {
        return Err("no usable strokes (need >= 2 points each)".into());
    }
    Ok((canvas, out))
}

// ---- Input primitives (enigo + clipboard paste fallback) ---------------------

use enigo::{Button, Coordinate, Direction, Keyboard, Mouse};

fn enigo() -> Result<enigo::Enigo, String> {
    enigo::Enigo::new(&enigo::Settings::default()).map_err(|e| format!("input unavailable: {e}"))
}

/// Press a hotkey combo like "ctrl+s", "shift+tab", "enter".
pub fn hotkey(spec: &str) -> Result<(), String> {
    check_abort()?;
    let mut e = enigo()?;
    let lowered = spec.to_lowercase();
    let parts: Vec<&str> = lowered.split('+').map(str::trim).collect();
    let mut mods: Vec<enigo::Key> = Vec::new();
    for p in &parts {
        match *p {
            "ctrl" | "control" => mods.push(enigo::Key::Control),
            "shift" => mods.push(enigo::Key::Shift),
            "alt" => mods.push(enigo::Key::Alt),
            "win" | "meta" => mods.push(enigo::Key::Meta),
            _ => {}
        }
    }
    let main = parts.last().copied().unwrap_or("");
    for m in &mods {
        e.key(*m, Direction::Press)
            .map_err(|e| format!("hotkey press failed: {e}"))?;
    }
    let k = match main {
        "tab" => enigo::Key::Tab,
        "enter" | "return" => enigo::Key::Return,
        "esc" | "escape" => enigo::Key::Escape,
        "delete" | "del" => enigo::Key::Delete,
        "space" => enigo::Key::Space,
        "up" => enigo::Key::UpArrow,
        "down" => enigo::Key::DownArrow,
        "left" => enigo::Key::LeftArrow,
        "right" => enigo::Key::RightArrow,
        "f5" => enigo::Key::F5,
        s if s.chars().count() == 1 => enigo::Key::Unicode(s.chars().next().unwrap()),
        other => return Err(format!("unsupported hotkey part: {other}")),
    };
    e.key(k, Direction::Click)
        .map_err(|e| format!("hotkey tap failed: {e}"))?;
    for m in mods.iter().rev() {
        e.key(*m, Direction::Release)
            .map_err(|e| format!("hotkey release failed: {e}"))?;
    }
    Ok(())
}

/// Set the Windows clipboard from stdin via `clip` (multi-paragraph safe).
fn clipboard_set(text: &str) -> Result<(), String> {
    let mut child = Command::new("cmd")
        .args(["/C", "clip"])
        .stdin(Stdio::piped())
        .spawn()
        .map_err(|e| format!("clipboard unavailable: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(text.as_bytes());
    }
    let _ = child.wait();
    Ok(())
}

/// Type or paste text into the focused window/control. Multi-paragraph or
/// long text uses the clipboard-paste fallback (fast + accurate in Notepad).
pub fn type_text(text: &str, clear_first: bool) -> Result<String, String> {
    check_abort()?;
    if clear_first {
        hotkey("ctrl+a")?;
        thread::sleep(Duration::from_millis(60));
    }
    if text.contains('\n') || text.len() > 400 {
        clipboard_set(text)?;
        hotkey("ctrl+v")?;
        Ok(format!("pasted {} chars via clipboard paste", text.len()))
    } else {
        let mut e = enigo()?;
        e.text(text)
            .map_err(|e| format!("typing failed: {e}"))?;
        Ok(format!("typed {} chars into focused control", text.len()))
    }
}

// ---- Win32 window discovery / focus -----------------------------------------

use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, TRUE};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, EnumWindows, FindWindowW, GetClassNameW, GetForegroundWindow,
    GetWindowRect, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible,
    SetForegroundWindow, ShowWindow, WindowFromPoint, SW_RESTORE,
};

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn window_text(hwnd: HWND) -> String {
    unsafe {
        let mut buf = vec![0u16; 512];
        let n = GetWindowTextW(hwnd, buf.as_mut_slice());
        String::from_utf16_lossy(&buf[..n.max(0) as usize])
    }
}

fn window_class(hwnd: HWND) -> String {
    unsafe {
        let mut buf = vec![0u16; 256];
        let n = GetClassNameW(hwnd, buf.as_mut_slice());
        String::from_utf16_lossy(&buf[..n.max(0) as usize])
    }
}

fn window_rect(hwnd: HWND) -> Option<(i32, i32, i32, i32)> {
    unsafe {
        let mut r = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        if GetWindowRect(hwnd, &mut r).is_ok() {
            Some((r.left, r.top, r.right, r.bottom))
        } else {
            None
        }
    }
}

thread_local! {
    static COLLECTED: std::cell::RefCell<Vec<HWND>> = std::cell::RefCell::new(Vec::new());
}

unsafe extern "system" fn collect_top_windows(hwnd: HWND, _l: LPARAM) -> windows::Win32::Foundation::BOOL {
    if IsWindowVisible(hwnd).as_bool() {
        COLLECTED.with(|c| c.borrow_mut().push(hwnd));
    }
    TRUE
}

fn top_level_windows() -> Vec<HWND> {
    COLLECTED.with(|c| c.borrow_mut().clear());
    unsafe {
        let _ = EnumWindows(Some(collect_top_windows), LPARAM::default());
    }
    COLLECTED.with(|c| c.borrow().clone())
}

/// Poll (up to `tries` * 100ms) for a top-level window owned by `pid`, then
/// focus + restore it. Returns the focused HWND when found.
fn wait_window_for_pid(pid: u32, tries: u32) -> Option<HWND> {
    for _ in 0..tries {
        let win = top_level_windows()
            .into_iter()
            .find(|h| {
                let mut p = 0u32;
                let tid = unsafe { GetWindowThreadProcessId(*h, Some(&mut p)) };
                tid != 0 && p == pid
            });
        if let Some(hwnd) = win {
            unsafe {
                let _ = SetForegroundWindow(hwnd);
                let _ = ShowWindow(hwnd, SW_RESTORE);
            }
            return Some(hwnd);
        }
        thread::sleep(Duration::from_millis(100));
    }
    None
}

/// Launch a Windows app or open a URL in the default browser; waits for the
/// window handle and focuses it.
pub fn launch_app(app: &str, args: &str) -> Result<String, String> {
    check_abort()?;
    let app = app.trim();
    let lower = app.to_lowercase();
    let child = if lower.starts_with("http://") || lower.starts_with("https://") {
        Command::new("cmd")
            .args(["/C", "start", "", app])
            .spawn()
    } else {
        let mut c = Command::new(app);
        for a in args.split_whitespace() {
            c.arg(a);
        }
        c.spawn()
    }
    .map_err(|e| format!("launch failed ({app}): {e}"))?;
    let pid = child.id();
    let hwnd = wait_window_for_pid(pid, 30);
    Ok(format!(
        "launched {app} (pid {pid}){}",
        if hwnd.is_some() {
            " — window focused"
        } else {
            " — no window yet"
        }
    ))
}

/// Control name at a screen point (Win32 WindowFromPoint; used by the danger
/// gate to label clicks on Submit/Pay/Send/Delete controls).
fn element_name_at(x: i32, y: i32) -> Option<String> {
    let hwnd = unsafe { WindowFromPoint(POINT { x, y }) };
    if window_rect(hwnd).is_none() {
        return None;
    }
    let name = window_text(hwnd);
    if name.is_empty() {
        None
    } else {
        Some(name)
    }
}

fn foreground_point() -> Option<(i32, i32)> {
    unsafe {
        let hwnd = GetForegroundWindow();
        let (l, t, r, b) = window_rect(hwnd)?;
        Some(((l + r) / 2, (t + b) / 2))
    }
}

thread_local! {
    static CHILD_LINES: std::cell::RefCell<Vec<String>> = std::cell::RefCell::new(Vec::new());
}

unsafe extern "system" fn child_cb(hwnd: HWND, _l: LPARAM) -> windows::Win32::Foundation::BOOL {
    if IsWindowVisible(hwnd).as_bool() {
        let name = window_text(hwnd);
        let class = window_class(hwnd);
        if !name.is_empty() || class == "Edit" || class == "Button" {
            CHILD_LINES.with(|c| {
                let mut v = c.borrow_mut();
                if v.len() < 60 {
                    v.push(format!("{name} | {class} | {:?}", window_rect(hwnd)));
                }
            });
        }
    }
    TRUE
}

/// Query a window's visible child controls with exact bounding boxes
/// (Win32 walk) plus the UIA-focused element name. Compact text tree.
pub fn ui_tree(window_title: &str) -> Result<String, String> {
    check_abort()?;
    let title_w = wide(window_title);
    let class_empty = wide("");
    let root = unsafe {
        FindWindowW(
            windows::core::PCWSTR(class_empty.as_ptr()),
            windows::core::PCWSTR(title_w.as_ptr()),
        )
    };
    let hwnd = if window_rect(root).is_none() {
        let needle = window_title.to_lowercase();
        top_level_windows()
            .into_iter()
            .find(|h| window_text(*h).to_lowercase().contains(&needle))
            .unwrap_or(root)
    } else {
        root
    };
    if window_rect(hwnd).is_none() {
        return Err(format!("no window matching '{window_title}'"));
    }
    let mut lines = vec![format!(
        "window: {} | class: {} | rect: {:?}",
        window_text(hwnd),
        window_class(hwnd),
        window_rect(hwnd)
    )];
    unsafe {
        CHILD_LINES.with(|c| c.borrow_mut().clear());
        let _ = EnumChildWindows(hwnd, Some(child_cb), LPARAM::default());
        lines.extend(CHILD_LINES.with(|c| c.borrow().clone()));
    }
    if let Some((fx, fy)) = foreground_point() {
        if let Some(name) = element_name_at(fx, fy) {
            lines.push(format!("focused: {name}"));
        }
    }
    // UIA availability probe (element discovery fallback path).
    lines.push(format!(
        "uia: {}",
        if uiautomation::UIAutomation::new().is_ok() {
            "available"
        } else {
            "unavailable (win32 tree only)"
        }
    ));
    Ok(lines.join("\n"))
}

// ---- Calibrated clicks / hotkeys / stroke drawing ---------------------------

/// Execute a calibrated mouse click (optionally double) and/or a hotkey at
/// (x, y). Dangerous controls (Submit/Pay/Send/Delete) trigger the Katana
/// Breakpoint Gate unless `auto_approve` or an explicit `confirm`.
pub fn click_and_key(
    x: i32,
    y: i32,
    button: &str,
    double_click: bool,
    hk: &str,
    auto_approve: bool,
    confirm: bool,
) -> Result<String, String> {
    check_abort()?;
    // Danger gate: probe the UIA label at the click point when available.
    if let Some(label) = element_name_at(x, y) {
        match gate_check(&label, auto_approve, confirm) {
            Gate::Proceed => {}
            Gate::Paused(l) => {
                emit_gate_paused("desktop-operator", &l);
                return Err(format!(
                    "breakpoint gate: '{l}' is a final-action control — review it, then retry with confirm=true (or toggle auto_approve_desktop)"
                ));
            }
        }
    }
    let mut e = enigo()?;
    let btn = match button.to_lowercase().as_str() {
        "right" => Button::Right,
        "middle" => Button::Middle,
        _ => Button::Left,
    };
    e.move_mouse(x, y, Coordinate::Abs)
        .map_err(|e| format!("mouse move failed: {e}"))?;
    if double_click {
        e.button(btn, Direction::Click)
            .map_err(|e| format!("click failed: {e}"))?;
        thread::sleep(Duration::from_millis(60));
        e.button(btn, Direction::Click)
            .map_err(|e| format!("double click failed: {e}"))?;
    } else {
        e.button(btn, Direction::Click)
            .map_err(|e| format!("click failed: {e}"))?;
    }
    drop(e);
    if !hk.is_empty() {
        hotkey(hk)?;
    }
    Ok(format!(
        "clicked ({x}, {y}) [{button}]{}",
        if hk.is_empty() {
            String::new()
        } else {
            format!(" + hotkey {hk}")
        }
    ))
}

/// Execute smooth mouse-down -> move -> mouse-up strokes on a canvas box
/// (MS Paint sketching). Optional palette swatch click first.
pub fn draw_strokes(spec: &Value) -> Result<String, String> {
    check_abort()?;
    let (canvas, strokes) = parse_strokes(spec)?;
    // Palette selection: click the chosen swatch along the canvas bottom edge.
    if let (Some(pal), Some(idx)) = (
        spec.get("palette").and_then(|p| p.as_array()),
        spec.get("selected").and_then(|s| s.as_i64()),
    ) {
        if idx >= 0 && (idx as usize) < pal.len() {
            let (px, py) = palette_point(canvas, idx as usize, pal.len());
            let mut e = enigo()?;
            e.move_mouse(px, py, Coordinate::Abs)
                .map_err(|e| format!("palette move failed: {e}"))?;
            e.button(Button::Left, Direction::Click)
                .map_err(|e| format!("palette click failed: {e}"))?;
            thread::sleep(Duration::from_millis(40));
        }
    }
    let mut e = enigo()?;
    let mut drawn = 0usize;
    for (pts, _smooth) in &strokes {
        check_abort()?;
        if pts.is_empty() {
            continue;
        }
        e.move_mouse(pts[0].0, pts[0].1, Coordinate::Abs)
            .map_err(|e| format!("stroke move failed: {e}"))?;
        e.button(Button::Left, Direction::Press)
            .map_err(|e| format!("stroke down failed: {e}"))?;
        for &(px, py) in &pts[1..] {
            check_abort()?;
            e.move_mouse(px, py, Coordinate::Abs)
                .map_err(|e| format!("stroke move failed: {e}"))?;
        }
        e.button(Button::Left, Direction::Release)
            .map_err(|e| format!("stroke up failed: {e}"))?;
        drawn += 1;
    }
    Ok(format!(
        "drew {drawn} stroke(s) on canvas [{}, {}, {}, {}]",
        canvas[0], canvas[1], canvas[2], canvas[3]
    ))
}

// ---- Screen capture (offloaded, vision handoff) ------------------------------

use std::path::Path;

use crate::context_engine;
use crate::db::Db;

fn foreground_rect() -> Option<(i32, i32, i32, i32)> {
    unsafe { window_rect(GetForegroundWindow()) }
}

/// Capture the active window (or a `rect:x,y,w,h` region / full screen),
/// save PNG to `.katana/offload/screen_<ts>.png`, and return a pointer stub
/// for vision-capable models (raw bytes never enter text context).
pub fn screenshot(region: &str, ws: &Path, db: &Db, session: &str) -> Result<String, String> {
    check_abort()?;
    let screens =
        screenshots::Screen::all().map_err(|e| format!("screen capture unavailable: {e}"))?;
    let screen = screens.first().ok_or("no screens detected")?;
    let img = if let Some(rest) = region.strip_prefix("rect:") {
        let parts: Vec<i32> = rest.split(',').filter_map(|p| p.trim().parse().ok()).collect();
        if parts.len() == 4 {
            screen
                .capture_area(parts[0], parts[1], parts[2] as u32, parts[3] as u32)
                .map_err(|e| format!("region capture failed: {e}"))?
        } else {
            return Err("invalid rect:x,y,w,h".into());
        }
    } else if let Some((l, t, r, b)) = foreground_rect() {
        screen
            .capture_area(l, t, (r - l).max(1) as u32, (b - t).max(1) as u32)
            .map_err(|e| format!("window capture failed: {e}"))?
    } else {
        screen
            .capture()
            .map_err(|e| format!("screen capture failed: {e}"))?
    };
    let dir = context_engine::offload_dir(ws);
    std::fs::create_dir_all(&dir).map_err(|e| format!("offload dir: {e}"))?;
    let name = format!("screen_{}.png", now_ms());
    let path = dir.join(&name);
    screenshots::image::save_buffer(
        &path,
        img.as_raw(),
        img.width() as u32,
        img.height() as u32,
        screenshots::image::ColorType::Rgba8,
    )
    .map_err(|e| format!("png save failed: {e}"))?;
    let bytes = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    context_engine::record_offload(db, session, (bytes / 4) as i64, &name);
    Ok(format!(
        "[SCREENSHOT offloaded to .katana/offload/{name} ({bytes} bytes, {}x{}) | Vision Architect/Reviewer inspect via pointer; raw bytes never enter text context]",
        img.width(),
        img.height()
    ))
}

// ---- Virtual MCP tool dispatch ------------------------------------------------

/// Dispatch the six `desktop_*` virtual MCP tools.
pub fn call_virtual(
    name: &str,
    args: &Value,
    ws: &Path,
    db: &Db,
    session: &str,
) -> Result<String, String> {
    let auto = db
        .get_setting("auto_approve_desktop")
        .map(|v| v == "true")
        .unwrap_or(false);
    let s = |k: &str| args.get(k).and_then(|v| v.as_str()).unwrap_or("");
    match name {
        "desktop_launch_app" => launch_app(s("app_name"), s("args")),
        "desktop_type_text" => type_text(
            s("text"),
            args.get("clear_first").and_then(|b| b.as_bool()).unwrap_or(false),
        ),
        "desktop_ui_tree" => ui_tree(s("window_title")),
        "desktop_click_and_key" => click_and_key(
            args.get("x").and_then(|v| v.as_i64()).unwrap_or(0) as i32,
            args.get("y").and_then(|v| v.as_i64()).unwrap_or(0) as i32,
            s("button"),
            args.get("double_click").and_then(|b| b.as_bool()).unwrap_or(false),
            s("hotkey"),
            auto,
            args.get("confirm").and_then(|b| b.as_bool()).unwrap_or(false),
        ),
        "desktop_draw_strokes" => {
            let spec = match args.get("strokes_json") {
                Some(Value::String(txt)) => {
                    serde_json::from_str(txt).map_err(|e| format!("strokes_json parse: {e}"))?
                }
                Some(v) => v.clone(),
                None => args.clone(),
            };
            draw_strokes(&spec)
        }
        "desktop_screenshot" => screenshot(s("region"), ws, db, session),
        _ => Err(format!("unknown desktop tool: {name}")),
    }
}

// ---- Orchestrator desktop loop (DesktopOperator + Vision Reviewer) -----------

use std::sync::Arc;

use crate::Engine;

/// Rule-driven DesktopOperator loop: launch -> act -> screenshot -> review.
/// Playwright MCP handles browser tabs when enabled; this loop covers the
/// native OS path (apps, canvas drawing, forms).
pub async fn run_loop(engine: &Arc<Engine>, task: &str, session: &str) -> Result<String, String> {
    clear_abort();
    // Step 12: hardware mutex — two DesktopOperator tasks must never drive the
    // mouse/keyboard at the same time.
    let _io_guard = crate::context_engine::locks().try_acquire(
        "desktop:io",
        "desktop-operator",
        "katana-desktop",
        session,
        "",
    )
    .map_err(|c| {
        format!(
            "desktop:io busy — held by {} ({}) for {}s",
            c.holder_id,
            c.holder_model,
            c.remaining_ttl_ms / 1000
        )
    })?;
    let ws = context_engine::resolve_workspace(&engine.db);
    let bus = engine.bus.clone();
    bus.emit(OrchEvent::NodeStatus {
        node_id: "desktop-operator".into(),
        status: "acting".into(),
        detail: Some(task.to_string()),
        provider: None,
        model: None,
    });
    let lower = task.to_lowercase();
    let mut log = Vec::new();
    let url = task
        .split_whitespace()
        .find(|w| w.starts_with("http://") || w.starts_with("https://"))
        .map(str::to_string);
    let app = if lower.contains("paint") || lower.contains("mspaint") {
        "mspaint.exe".to_string()
    } else if lower.contains("notepad") {
        "notepad.exe".to_string()
    } else if let Some(u) = url {
        u
    } else {
        "notepad.exe".to_string()
    };
    match launch_app(&app, "") {
        Ok(m) => log.push(m),
        Err(e) => log.push(format!("launch error: {e}")),
    }
    if app == "notepad.exe" {
        if let Some(idx) = lower.find("write") {
            let body = task[idx + 5..].trim();
            if !body.is_empty() {
                match type_text(body, false) {
                    Ok(m) => log.push(m),
                    Err(e) => log.push(format!("type error: {e}")),
                }
            }
        }
    }
    match screenshot("screen", &ws, &engine.db, session) {
        Ok(m) => log.push(m),
        Err(e) => log.push(format!("screenshot error: {e}")),
    }
    bus.emit(OrchEvent::NodeStatus {
        node_id: "screenshot-reviewer".into(),
        status: "reviewing".into(),
        detail: Some("pixels offloaded for vision review".into()),
        provider: None,
        model: None,
    });
    Ok(log.join("\n"))
}