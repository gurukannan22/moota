mod awake;
mod commands;
mod errors;
mod jobs;
#[cfg(target_os = "macos")]
mod menu;

use jobs::CloseAction;
use tauri::{AppHandle, Emitter, Manager, Runtime};

fn request_close<R: Runtime>(app: &AppHandle<R>) -> CloseAction {
    let state = app.state::<jobs::JobState>();
    let action = state.close_action();
    if action == CloseAction::Ask {
        let _ = app.emit("close-asked", ());
        if let Some(window) = app.get_webview_window("main") {
            let _ = window.unminimize();
            let _ = window.show();
            let _ = window.set_focus();
        }
    }
    action
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .manage(jobs::JobState::new());

    #[cfg(target_os = "macos")]
    let builder = builder.menu(menu::build).on_menu_event(|app, event| {
        if event.id().as_ref() == menu::QUIT_ID && request_close(app) == CloseAction::Leave {
            app.exit(0);
        }
    });

    let app = builder
        .invoke_handler(tauri::generate_handler![
            commands::phone_status,
            commands::download_tool,
            commands::scan_phone,
            commands::start_backup,
            commands::stop_job,
            commands::suggest_folder,
            commands::choose_folder,
            commands::check_folder,
            commands::open_backup_folder,
            commands::stop_and_close,
            commands::find_duplicates,
            commands::remove_duplicates,
        ])
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event
                && request_close(window.app_handle()) == CloseAction::Ask
            {
                api.prevent_close();
            }
        })
        .build(tauri::generate_context!())
        .expect("error while building tauri application");

    app.run(|app_handle, event| {
        if let tauri::RunEvent::ExitRequested { api, .. } = event
            && request_close(app_handle) == CloseAction::Ask
        {
            api.prevent_exit();
        }
    });
}
