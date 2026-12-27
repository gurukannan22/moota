mod awake;
mod commands;
mod errors;
mod jobs;

use tauri::{Emitter, Manager};

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(jobs::JobState::new())
        .invoke_handler(tauri::generate_handler![
            commands::phone_status,
            commands::download_tool,
            commands::scan_phone,
            commands::start_backup,
            commands::stop_job,
            commands::suggest_folder,
            commands::choose_folder,
            commands::check_folder,
            commands::stop_and_close,
        ])
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                let state = window.state::<jobs::JobState>();
                if state.is_running() && !state.is_exit_allowed() {
                    api.prevent_close();
                    let _ = window.emit("close-asked", ());
                }
            }
        })
        .build(tauri::generate_context!())
        .expect("error while building tauri application");

    app.run(|app_handle, event| {
        if let tauri::RunEvent::ExitRequested { api, .. } = event {
            let state = app_handle.state::<jobs::JobState>();
            if state.is_running() && !state.is_exit_allowed() {
                api.prevent_exit();
                let _ = app_handle.emit("close-asked", ());
            }
        }
    });
}
