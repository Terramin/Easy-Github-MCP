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

/// GitHub's mark (its favicon's Octocat) on the app's pink instead of its transparent/white
/// ground - prepared offline into raw RGBA so the tray needs no image decoder.
fn app_icon() -> Icon {
    const MARK: &[u8] = include_bytes!("../assets/github-mark.rgba");
    Icon::from_rgba(MARK.to_vec(), 32, 32).expect("the icon is well formed")
}
