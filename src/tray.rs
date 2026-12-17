//! A tray icon for github-mcp: it sits in the notification area while a background instance
//! runs, and offers to open the TUI or quit. Started detached by the TUI (Settings -> `y`) so it
//! outlives the terminal.

use std::time::Duration;

use tray_icon::menu::{Menu, MenuEvent, MenuItem};
use tray_icon::{Icon, TrayIconBuilder};

pub fn run() -> Result<(), String> {
    let menu = Menu::new();
    let open = MenuItem::new("Open TUI", true, None);
    let quit = MenuItem::new("Quit", true, None);
    menu.append(&open).map_err(|error| format!("could not build the tray menu: {error}"))?;
    menu.append(&quit).map_err(|error| format!("could not build the tray menu: {error}"))?;
    let _tray = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip("github-mcp")
        .with_icon(app_icon())
        .build()
        .map_err(|error| format!("could not create the tray icon: {error}"))?;
    loop {
        pump_messages();
        while let Ok(event) = MenuEvent::receiver().try_recv() {
            if event.id == open.id() {
                open_tui();
            } else if event.id == quit.id() {
                return Ok(());
            }
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// The tray's hidden window only answers while its thread pumps messages.
#[cfg(windows)]
fn pump_messages() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{DispatchMessageW, PeekMessageW, TranslateMessage, MSG, PM_REMOVE};
    unsafe {
        let mut message: MSG = std::mem::zeroed();
        while PeekMessageW(&mut message, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

#[cfg(not(windows))]
fn pump_messages() {}

/// A console of its own: the tray has no terminal to draw the TUI in.
#[cfg(windows)]
fn open_tui() {
    use std::os::windows::process::CommandExt;
    use std::process::Command;
    const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
    let Ok(exe) = std::env::current_exe() else { return };
    let _ = Command::new(exe).arg("tui").creation_flags(CREATE_NEW_CONSOLE).spawn();
}

#[cfg(not(windows))]
fn open_tui() {}

/// Drawn in code - a pink disc with a dark `>_` prompt - so the tray needs no resource file.
fn app_icon() -> Icon {
    const SIZE: u32 = 32;
    let mut pixels = vec![0u8; (SIZE * SIZE * 4) as usize];
    let pink = (244, 114, 182);
    let ink = (24, 24, 27);
    for y in 0..SIZE {
        for x in 0..SIZE {
            let (fx, fy) = (x as f32, y as f32);
            let (dx, dy) = (fx - 15.5, fy - 15.5);
            if dx * dx + dy * dy <= 15.5 * 15.5 {
                put(&mut pixels, SIZE, x, y, pink);
            }
            let chevron = segment_distance(fx, fy, 10.0, 9.5, 18.5, 16.0).min(segment_distance(fx, fy, 18.5, 16.0, 10.0, 22.5));
            let underscore = segment_distance(fx, fy, 20.0, 22.5, 24.5, 22.5);
            if chevron.min(underscore) < 1.6 {
                put(&mut pixels, SIZE, x, y, ink);
            }
        }
    }
    Icon::from_rgba(pixels, SIZE, SIZE).expect("the icon is well formed")
}

fn put(pixels: &mut [u8], size: u32, x: u32, y: u32, color: (u8, u8, u8)) {
    let index = ((y * size + x) * 4) as usize;
    pixels[index] = color.0;
    pixels[index + 1] = color.1;
    pixels[index + 2] = color.2;
    pixels[index + 3] = 255;
}

fn segment_distance(px: f32, py: f32, x1: f32, y1: f32, x2: f32, y2: f32) -> f32 {
    let (dx, dy) = (x2 - x1, y2 - y1);
    let length = dx * dx + dy * dy;
    let t = if length == 0.0 { 0.0 } else { (((px - x1) * dx + (py - y1) * dy) / length).clamp(0.0, 1.0) };
    let (cx, cy) = (x1 + t * dx, y1 + t * dy);
    ((px - cx).powi(2) + (py - cy).powi(2)).sqrt()
}
