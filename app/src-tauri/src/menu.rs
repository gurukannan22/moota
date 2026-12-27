//! Custom macOS application menu that replaces the predefined Quit item.
//!
//! macOS's predefined Quit item calls `NSApplication.terminate:` directly, so
//! Tauri's `RunEvent::ExitRequested` never fires and quitting mid-backup kills
//! the app immediately without asking. Do not replace our custom Quit item with
//! `PredefinedMenuItem::quit`.
//!
//! Note: quitting from the Dock or logging out still terminates the app at once
//! on macOS. That is safe for already-copied files because a copy only counts
//! in the catalog after it has been checked and moved into place; anything left
//! in `Unfinished` is ignored and cleaned up on the next run.

use tauri::menu::{Menu, MenuItem, PredefinedMenuItem, Submenu};
use tauri::{AppHandle, Result, Runtime};

pub const QUIT_ID: &str = "quit";

pub fn build<R: Runtime>(app: &AppHandle<R>) -> Result<Menu<R>> {
    let about = PredefinedMenuItem::about(app, None, None)?;
    let services = PredefinedMenuItem::services(app, None)?;
    let hide = PredefinedMenuItem::hide(app, None)?;
    let hide_others = PredefinedMenuItem::hide_others(app, None)?;
    let show_all = PredefinedMenuItem::show_all(app, None)?;
    let quit = MenuItem::with_id(app, QUIT_ID, "Quit Moota", true, Some("Cmd+Q"))?;

    let moota = Submenu::with_items(
        app,
        "Moota",
        true,
        &[
            &about,
            &PredefinedMenuItem::separator(app)?,
            &services,
            &PredefinedMenuItem::separator(app)?,
            &hide,
            &hide_others,
            &show_all,
            &PredefinedMenuItem::separator(app)?,
            &quit,
        ],
    )?;

    let undo = PredefinedMenuItem::undo(app, None)?;
    let redo = PredefinedMenuItem::redo(app, None)?;
    let cut = PredefinedMenuItem::cut(app, None)?;
    let copy = PredefinedMenuItem::copy(app, None)?;
    let paste = PredefinedMenuItem::paste(app, None)?;
    let select_all = PredefinedMenuItem::select_all(app, None)?;

    let edit = Submenu::with_items(
        app,
        "Edit",
        true,
        &[
            &undo,
            &redo,
            &PredefinedMenuItem::separator(app)?,
            &cut,
            &copy,
            &paste,
            &select_all,
        ],
    )?;

    let minimize = PredefinedMenuItem::minimize(app, None)?;
    let zoom = PredefinedMenuItem::maximize(app, Some("Zoom"))?;
    let close_window = PredefinedMenuItem::close_window(app, None)?;

    let window = Submenu::with_items(
        app,
        "Window",
        true,
        &[
            &minimize,
            &zoom,
            &PredefinedMenuItem::separator(app)?,
            &close_window,
        ],
    )?;

    Menu::with_items(app, &[&moota, &edit, &window])
}
