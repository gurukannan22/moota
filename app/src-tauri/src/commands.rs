use crate::awake::Awake;
use crate::errors::AppError;
use crate::jobs::JobState;
use moota_engine::adb::{self, Server};
use moota_engine::backup::{self, BackupRecord, KindTotal, Phone, Progress, Report};
use moota_engine::duplicates::{self, Choice, Found, Removed};
use moota_engine::kinds::Kind;
use moota_engine::personal::save::PersonalKind;
use moota_engine::tools;
use serde::{Deserialize, Serialize};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use tauri::{Emitter, Manager};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_opener::OpenerExt;

const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PhoneInfo {
    pub serial: String,
    pub model: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListedPhone {
    pub serial: String,
    pub model: Option<String>,
    pub ready: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum PhoneStatus {
    NoTool,
    NoPhone,
    Unauthorized,
    Offline,
    Ready { phone: PhoneInfo },
    Several { phones: Vec<ListedPhone> },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolProgress {
    pub done_bytes: u64,
    pub total_bytes: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DuplicatesProgress {
    pub done: usize,
    pub total: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanResult {
    pub phone: PhoneInfo,
    pub kinds: Vec<KindTotal>,
    pub files: usize,
    pub bytes: u64,
    pub refused: Vec<String>,
    pub skipped: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupReport {
    #[serde(flatten)]
    pub report: Report,
    pub folder: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Destination {
    pub folder: String,
    pub free_bytes: u64,
    pub last_backup: Option<BackupRecord>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupChoices {
    pub kinds: Vec<Kind>,
    pub personal: Vec<PersonalKind>,
}

pub struct ProgressGate {
    last_sent: Option<Instant>,
    last_personal: Option<PersonalKind>,
}

impl Default for ProgressGate {
    fn default() -> Self {
        Self::new()
    }
}

impl ProgressGate {
    pub fn new() -> Self {
        Self {
            last_sent: None,
            last_personal: None,
        }
    }

    /// Allows the first event immediately, the final event always, and otherwise at most
    /// one event per 100 ms.
    pub fn should_send(&mut self, now: Instant, is_final: bool) -> bool {
        if is_final
            || self.last_sent.is_none()
            || self
                .last_sent
                .is_some_and(|last| now.duration_since(last) >= PROGRESS_INTERVAL)
        {
            self.last_sent = Some(now);
            true
        } else {
            false
        }
    }

    pub fn should_send_backup(
        &mut self,
        now: Instant,
        progress: &Progress,
        is_final: bool,
    ) -> bool {
        let current_personal = progress.personal.as_ref().map(|p| p.kind);
        let send = progress_should_send(
            self.last_sent,
            self.last_personal,
            now,
            current_personal,
            is_final,
        );
        self.last_personal = current_personal;
        if send {
            self.last_sent = Some(now);
        }
        send
    }
}

fn progress_should_send(
    last_sent: Option<Instant>,
    previous_personal: Option<PersonalKind>,
    now: Instant,
    current_personal: Option<PersonalKind>,
    is_final: bool,
) -> bool {
    if is_final || last_sent.is_none() || current_personal != previous_personal {
        return true;
    }
    last_sent.is_some_and(|last| now.duration_since(last) >= PROGRESS_INTERVAL)
}

fn is_final_tool_progress(done_bytes: u64, total_bytes: Option<u64>) -> bool {
    total_bytes.is_some_and(|total| done_bytes == total)
}

fn is_final_backup_progress(progress: &Progress) -> bool {
    progress.personal.is_none()
        && progress.done_bytes == progress.total_bytes
        && progress.done_files == progress.total_files
}

fn is_final_duplicates_progress(done: usize, total: usize) -> bool {
    done >= total
}

fn validate_folder(folder: &str) -> Result<&Path, AppError> {
    if folder.trim().is_empty() || !Path::new(folder).is_absolute() {
        return Err(AppError::bad_input(
            "Choose a full folder path on this computer.",
        ));
    }
    let path = Path::new(folder);
    if path.exists() && !path.is_dir() {
        return Err(AppError::bad_input("Choose a folder, not a file."));
    }
    Ok(path)
}

fn validate_backup_folder(folder: &str) -> Result<&Path, AppError> {
    let path = validate_folder(folder)?;
    if !path.is_dir() {
        return Err(AppError::bad_input(
            "This folder does not contain a Moota backup. Choose a backup folder.",
        ));
    }
    match backup::read_info(path) {
        Ok(Some(_)) => Ok(path),
        Ok(None) => Err(AppError::bad_input(
            "This folder does not contain a Moota backup. Choose a backup folder.",
        )),
        Err(_) => Err(AppError::bad_input(
            "Could not read this backup. Check that it is a Moota backup folder made by this version of Moota.",
        )),
    }
}

fn path_to_string(path: &Path) -> Result<String, AppError> {
    path.to_str().map(str::to_string).ok_or_else(|| {
        AppError::bad_input("This folder's name cannot be read. Choose another folder.")
    })
}

fn default_server() -> Server {
    Server::new(adb::default_server_addr())
}

pub fn phone_status_with(
    server: &Server,
    data_dir: &Path,
    jobs: &JobState,
    find_tool: impl FnOnce(&Path) -> Option<PathBuf>,
    start_server: impl FnOnce(&Path) -> io::Result<()>,
) -> Result<PhoneStatus, AppError> {
    if !server.is_running() {
        let _lock = jobs.start_server_lock();
        if !server.is_running() {
            let Some(tool) = find_tool(data_dir) else {
                return Ok(PhoneStatus::NoTool);
            };
            start_server(&tool).map_err(|err| {
                AppError::failed(format!(
                    "Could not start Google's phone connection tool ({err}). Try again."
                ))
            })?;
        }
    }
    let devices = server.devices().map_err(AppError::from_adb)?;
    Ok(classify_devices(devices))
}

fn classify_devices(devices: Vec<adb::Device>) -> PhoneStatus {
    match devices.as_slice() {
        [] => PhoneStatus::NoPhone,
        [one] => match one.state.as_str() {
            "device" => PhoneStatus::Ready {
                phone: PhoneInfo {
                    serial: one.serial.clone(),
                    model: one.model.clone(),
                },
            },
            "unauthorized" => PhoneStatus::Unauthorized,
            _ => PhoneStatus::Offline,
        },
        many => PhoneStatus::Several {
            phones: many
                .iter()
                .map(|d| ListedPhone {
                    serial: d.serial.clone(),
                    model: d.model.clone(),
                    ready: d.state == "device",
                })
                .collect(),
        },
    }
}

fn download_real_tool(
    dir: &Path,
    stop: &std::sync::atomic::AtomicBool,
    progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<(), AppError> {
    tools::download(dir, stop, progress)
        .map(|_| ())
        .map_err(|err| AppError::from_chain(err.chain(), format!("{err:#}")))
}

fn download_tool_using<A>(
    data_dir: &Path,
    jobs: &JobState,
    download: impl FnOnce(
        &Path,
        &std::sync::atomic::AtomicBool,
        &mut dyn FnMut(u64, Option<u64>),
    ) -> Result<(), AppError>,
    hold_awake: impl FnOnce() -> A,
    mut emit: impl FnMut(ToolProgress),
) -> Result<(), AppError> {
    let guard = jobs.try_start()?;
    // Declared after `guard` so Rust drops the sleep hold before freeing the job slot.
    let _awake = hold_awake();
    let mut gate = ProgressGate::new();
    download(data_dir, &guard.stop, &mut |done_bytes, total_bytes| {
        if gate.should_send(
            Instant::now(),
            is_final_tool_progress(done_bytes, total_bytes),
        ) {
            emit(ToolProgress {
                done_bytes,
                total_bytes,
            });
        }
    })
}

#[cfg(test)]
fn scan_phone_with(server: &Server, jobs: &JobState, serial: &str) -> Result<ScanResult, AppError> {
    scan_phone_using(server, jobs, serial, || ())
}

fn scan_phone_using<A>(
    server: &Server,
    jobs: &JobState,
    serial: &str,
    hold_awake: impl FnOnce() -> A,
) -> Result<ScanResult, AppError> {
    if serial.trim().is_empty() {
        return Err(AppError::bad_input(
            "No phone was chosen. Connect a phone and try again.",
        ));
    }
    let guard = jobs.try_start()?;
    // Declared after `guard` so Rust drops the sleep hold before freeing the job slot.
    let _awake = hold_awake();
    let server = server.clone().with_stop(Arc::clone(&guard.stop));
    let model = find_model(&server, serial)?;
    let scan = backup::scan(&server, serial)
        .map_err(|err| AppError::from_chain(err.chain(), format!("{err:#}")))?;
    let bytes = scan.bytes();
    let kinds = scan.kinds();
    let files = scan.files.len();
    Ok(ScanResult {
        phone: PhoneInfo {
            serial: serial.to_string(),
            model,
        },
        kinds,
        files,
        bytes,
        refused: scan.refused,
        skipped: scan.skipped,
    })
}

#[cfg(test)]
fn start_backup_with(
    server: &Server,
    jobs: &JobState,
    serial: &str,
    folder: &str,
    kinds: &[Kind],
    emit_progress: impl FnMut(&Progress),
) -> Result<BackupReport, AppError> {
    start_backup_using(
        server,
        jobs,
        serial,
        folder,
        &BackupChoices {
            kinds: kinds.to_vec(),
            personal: Vec::new(),
        },
        || (),
        emit_progress,
    )
}

fn start_backup_using<A>(
    server: &Server,
    jobs: &JobState,
    serial: &str,
    folder: &str,
    choices: &BackupChoices,
    hold_awake: impl FnOnce() -> A,
    mut emit_progress: impl FnMut(&Progress),
) -> Result<BackupReport, AppError> {
    if serial.trim().is_empty() {
        return Err(AppError::bad_input(
            "No phone was chosen. Connect a phone and try again.",
        ));
    }
    let folder_path = validate_folder(folder)?;
    if choices.kinds.is_empty() && choices.personal.is_empty() {
        return Err(AppError::bad_input("Choose at least one kind to back up."));
    }
    let mut unique_personal = Vec::new();
    for kind in PersonalKind::ALL {
        if choices.personal.contains(&kind) {
            unique_personal.push(kind);
        }
    }
    let unique_kinds: Vec<Kind> = Kind::ALL
        .into_iter()
        .filter(|kind| choices.kinds.contains(kind))
        .collect();
    let guard = jobs.try_start()?;
    // Declared after `guard` so Rust drops the sleep hold before freeing the job slot.
    let _awake = hold_awake();
    let server = server.clone().with_stop(Arc::clone(&guard.stop));
    let model = find_model(&server, serial)?;
    let scan = backup::scan(&server, serial)
        .map_err(|err| AppError::from_chain(err.chain(), format!("{err:#}")))?;
    let phone = Phone {
        serial: serial.to_string(),
        model,
    };
    let mut gate = ProgressGate::new();
    let mut last_personal = None;
    let report = backup::run(
        &server,
        &phone,
        &scan,
        &unique_kinds,
        &unique_personal,
        folder_path,
        &mut |progress| {
            if progress.personal.is_some() {
                last_personal = Some(progress.clone());
            } else if let Some(final_personal) = last_personal.take() {
                emit_progress(&final_personal);
            }
            if gate.should_send_backup(Instant::now(), progress, is_final_backup_progress(progress))
            {
                emit_progress(progress);
            }
        },
    )
    .map_err(|err| AppError::from_chain(err.chain(), format!("{err:#}")))?;
    if let Some(final_personal) = last_personal {
        emit_progress(&final_personal);
    }
    // Remember the folder whenever a report comes back, including finished: false.
    jobs.set_last_backup_folder(folder_path.to_path_buf());
    Ok(BackupReport {
        report,
        folder: folder.to_string(),
    })
}

fn find_model(server: &Server, serial: &str) -> Result<Option<String>, AppError> {
    let devices = server.devices().map_err(AppError::from_adb)?;
    let Some(device) = devices.into_iter().find(|d| d.serial == serial) else {
        return Err(AppError::unplugged());
    };
    if device.state != "device" {
        return Err(AppError::failed(
            "Unlock the phone and allow this computer, then try again.",
        ));
    }
    Ok(device.model)
}

pub fn suggest_folder_with(
    home: &Path,
    serial: &str,
    model: Option<&str>,
) -> Result<Destination, AppError> {
    let parent = home.join("Moota");
    let folder = backup::suggest_folder(&parent, serial, model)
        .map_err(|err| AppError::from_chain(err.chain(), format!("{err:#}")))?;
    build_destination(&folder)
}

pub fn check_folder_with(folder: &str) -> Result<Destination, AppError> {
    let path = validate_folder(folder)?;
    // A leftover that cannot be removed must not stop the folder from opening; the next backup reports it.
    let _ = moota_engine::whatsapp::clear_leftovers(path);
    build_destination(path)
}

fn build_destination(folder: &Path) -> Result<Destination, AppError> {
    let folder_text = path_to_string(folder)?;
    let free_bytes = backup::free_space(folder)
        .map_err(|err| AppError::from_chain(err.chain(), format!("{err:#}")))?;
    let last_backup = backup::read_info(folder)
        .map_err(|err| AppError::from_chain(err.chain(), format!("{err:#}")))?
        .and_then(|info| info.backups.into_iter().last());
    Ok(Destination {
        folder: folder_text,
        free_bytes,
        last_backup,
    })
}

#[tauri::command]
pub async fn phone_status(
    app: tauri::AppHandle,
    state: tauri::State<'_, JobState>,
) -> Result<PhoneStatus, AppError> {
    let data_dir = app
        .path()
        .app_data_dir()
        .map_err(|_| AppError::failed("Could not find the app data folder."))?;
    let jobs = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        phone_status_with(
            &default_server(),
            &data_dir,
            &jobs,
            tools::find,
            adb::start_server,
        )
    })
    .await
    .map_err(|_| AppError::failed("Could not check the phone connection. Try again."))?
}

#[tauri::command]
pub async fn download_tool(
    app: tauri::AppHandle,
    state: tauri::State<'_, JobState>,
) -> Result<(), AppError> {
    let data_dir = app
        .path()
        .app_data_dir()
        .map_err(|_| AppError::failed("Could not find the app data folder."))?;
    let jobs = state.inner().clone();
    let app_bg = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        download_tool_using(
            &data_dir,
            &jobs,
            download_real_tool,
            Awake::hold,
            |progress| {
                let _ = app_bg.emit("tool-progress", progress);
            },
        )
    })
    .await
    .map_err(|_| AppError::failed("Could not download Google's phone connection tool."))?
}

#[tauri::command]
pub async fn scan_phone(
    state: tauri::State<'_, JobState>,
    serial: String,
) -> Result<ScanResult, AppError> {
    let jobs = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        scan_phone_using(&default_server(), &jobs, &serial, Awake::hold)
    })
    .await
    .map_err(|_| AppError::failed("Could not look through the phone. Try again."))?
}

#[tauri::command]
pub async fn start_backup(
    app: tauri::AppHandle,
    state: tauri::State<'_, JobState>,
    serial: String,
    folder: String,
    choices: BackupChoices,
) -> Result<BackupReport, AppError> {
    let jobs = state.inner().clone();
    let app_bg = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        start_backup_using(
            &default_server(),
            &jobs,
            &serial,
            &folder,
            &choices,
            Awake::hold,
            |progress| {
                let _ = app_bg.emit("progress", progress);
            },
        )
    })
    .await
    .map_err(|_| AppError::failed("The backup did not finish. Try again."))?
}

#[tauri::command]
pub fn stop_job(state: tauri::State<'_, JobState>) {
    state.stop();
}

#[tauri::command]
pub async fn suggest_folder(
    app: tauri::AppHandle,
    serial: String,
    model: Option<String>,
) -> Result<Destination, AppError> {
    let home = app
        .path()
        .home_dir()
        .map_err(|_| AppError::failed("Could not find your home folder."))?;
    tauri::async_runtime::spawn_blocking(move || {
        suggest_folder_with(&home, &serial, model.as_deref())
    })
    .await
    .map_err(|_| AppError::failed("Could not choose a backup folder. Try again."))?
}

#[tauri::command]
pub async fn choose_folder(app: tauri::AppHandle) -> Result<Option<String>, AppError> {
    let picked =
        tauri::async_runtime::spawn_blocking(move || app.dialog().file().blocking_pick_folder())
            .await
            .map_err(|_| AppError::failed("Could not open the folder picker. Try again."))?;
    match picked {
        Some(file_path) => file_path
            .into_path()
            .map_err(|_| AppError::bad_input("Choose a folder on this computer."))
            .and_then(|path| path_to_string(&path).map(Some)),
        None => Ok(None),
    }
}

#[tauri::command]
pub async fn check_folder(folder: String) -> Result<Destination, AppError> {
    tauri::async_runtime::spawn_blocking(move || check_folder_with(&folder))
        .await
        .map_err(|_| AppError::failed("Could not check that folder. Try again."))?
}

pub fn open_backup_folder_with(
    folder: Option<&Path>,
    open: impl FnOnce(&Path) -> Result<(), ()>,
) -> Result<(), AppError> {
    let Some(path) = folder else {
        return Err(AppError::bad_input(
            "There is no finished backup to open yet.",
        ));
    };
    if !path.is_dir() {
        return Err(AppError::failed(
            "The backup folder is not there any more. Is the drive connected?",
        ));
    }
    open(path).map_err(|()| AppError::failed("Could not open the folder."))
}

#[tauri::command]
pub async fn open_backup_folder(
    app: tauri::AppHandle,
    state: tauri::State<'_, JobState>,
) -> Result<(), AppError> {
    let folder = state.last_backup_folder();
    tauri::async_runtime::spawn_blocking(move || {
        open_backup_folder_with(folder.as_deref(), |path| {
            let text = path.to_str().ok_or(())?;
            app.opener().open_path(text, None::<&str>).map_err(|_| ())
        })
    })
    .await
    .map_err(|_| AppError::failed("Could not open the folder."))?
}

#[cfg(test)]
fn find_duplicates_with(
    jobs: &JobState,
    folder: &str,
    emit_progress: impl FnMut(DuplicatesProgress),
) -> Result<Found, AppError> {
    find_duplicates_using(
        jobs,
        folder,
        |path, stopped, progress| duplicates::find(path, stopped, progress),
        || (),
        emit_progress,
    )
}

fn find_duplicates_using<A, E>(
    jobs: &JobState,
    folder: &str,
    find: impl FnOnce(&Path, &dyn Fn() -> bool, &mut dyn FnMut(usize, usize)) -> Result<Found, E>,
    hold_awake: impl FnOnce() -> A,
    mut emit_progress: impl FnMut(DuplicatesProgress),
) -> Result<Found, AppError> {
    let folder_path = validate_backup_folder(folder)?;
    let guard = jobs.try_start()?;
    // Declared after `guard` so Rust drops the sleep hold before freeing the job slot.
    let _awake = hold_awake();
    let stop_flag = Arc::clone(&guard.stop);
    let stopped = move || stop_flag.load(Ordering::SeqCst);
    let mut gate = ProgressGate::new();
    let mut last_progress = None;
    let result = find(folder_path, &stopped, &mut |done, total| {
        let current = DuplicatesProgress { done, total };
        if gate.should_send(Instant::now(), is_final_duplicates_progress(done, total)) {
            last_progress = None;
            emit_progress(current);
        } else {
            last_progress = Some(current);
        }
    });
    match result {
        Ok(found) => {
            if let Some(final_progress) = last_progress {
                emit_progress(final_progress);
            }
            Ok(found)
        }
        Err(_) if guard.stop.load(Ordering::SeqCst) => Err(AppError::stopped()),
        Err(_) => Err(AppError::failed(
            "Could not check this backup for duplicate copies. Check the folder and try again.",
        )),
    }
}

#[cfg(test)]
fn remove_duplicates_with(
    jobs: &JobState,
    folder: &str,
    choices: &[Choice],
) -> Result<Removed, AppError> {
    remove_duplicates_using(jobs, folder, choices, duplicates::remove, || ())
}

fn remove_duplicates_using<A, E>(
    jobs: &JobState,
    folder: &str,
    choices: &[Choice],
    remove: impl FnOnce(&Path, &[Choice], &dyn Fn() -> bool) -> Result<Removed, E>,
    hold_awake: impl FnOnce() -> A,
) -> Result<Removed, AppError> {
    let folder_path = validate_backup_folder(folder)?;
    if choices.is_empty() {
        return Err(AppError::bad_input("Choose at least one copy to remove."));
    }
    let guard = jobs.try_start()?;
    // Declared after `guard` so Rust drops the sleep hold before freeing the job slot.
    let _awake = hold_awake();
    let stop_flag = Arc::clone(&guard.stop);
    let stopped = move || stop_flag.load(Ordering::SeqCst);
    remove(folder_path, choices, &stopped).map_err(|_| {
        AppError::failed(
            "Could not remove the chosen copies. Close any other backup window, find copies again, and try once more.",
        )
    })
}

#[tauri::command]
pub async fn find_duplicates(
    app: tauri::AppHandle,
    state: tauri::State<'_, JobState>,
    folder: String,
) -> Result<Found, AppError> {
    let jobs = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        find_duplicates_using(
            &jobs,
            &folder,
            |path, stopped, progress| duplicates::find(path, stopped, progress),
            Awake::hold,
            |progress| {
                let _ = app.emit("duplicatesProgress", progress);
            },
        )
    })
    .await
    .map_err(|_| {
        AppError::failed(
            "Could not check this backup for duplicate copies. Check the folder and try again.",
        )
    })?
}

#[tauri::command]
pub async fn remove_duplicates(
    state: tauri::State<'_, JobState>,
    folder: String,
    choices: Vec<Choice>,
) -> Result<Removed, AppError> {
    let jobs = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        remove_duplicates_using(&jobs, &folder, &choices, duplicates::remove, Awake::hold)
    })
    .await
    .map_err(|_| {
        AppError::failed(
            "Could not remove the chosen copies. Close any other backup window, find copies again, and try once more.",
        )
    })?
}

#[tauri::command]
pub async fn stop_and_close(
    app: tauri::AppHandle,
    state: tauri::State<'_, JobState>,
) -> Result<(), AppError> {
    let job_state = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        job_state.close_and_wait();
    })
    .await
    .map_err(|_| AppError::failed("Could not finish stopping the current job."))?;
    app.exit(0);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::errors::ErrorCode;
    use fake_phone::{FakePhone, INTERNAL_ROOT, Value};
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::AtomicBool;
    use std::thread;

    fn serve_devices(lines: &'static str) -> (Server, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            // Answer the initial is_running probe and the host:devices-l request.
            for _ in 0..2 {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                let mut len_buf = [0u8; 4];
                if stream.read_exact(&mut len_buf).is_err() {
                    continue;
                }
                let len =
                    usize::from_str_radix(std::str::from_utf8(&len_buf).unwrap(), 16).unwrap();
                let mut cmd = vec![0u8; len];
                let _ = stream.read_exact(&mut cmd);
                if cmd == b"host:devices-l" {
                    let body = lines.as_bytes();
                    let head = format!("OKAY{:04x}", body.len());
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(body);
                    let _ = stream.flush();
                    break;
                }
            }
        });
        (Server::new(addr), handle)
    }

    #[test]
    fn phone_status_covers_no_tool_and_every_device_state() {
        let jobs = JobState::new();
        let data = tempfile::tempdir().unwrap();
        let unused = Server::new("127.0.0.1:1".parse().unwrap());
        let mut started = false;
        let status = phone_status_with(
            &unused,
            data.path(),
            &jobs,
            |_| None,
            |_| {
                started = true;
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(status, PhoneStatus::NoTool);
        assert!(!started);

        let cases = [
            ("", PhoneStatus::NoPhone),
            ("ABC unauthorized usb:1-1\n", PhoneStatus::Unauthorized),
            ("ABC offline usb:1-1\n", PhoneStatus::Offline),
            (
                "ABC device usb:1-1 model:Pixel_8\n",
                PhoneStatus::Ready {
                    phone: PhoneInfo {
                        serial: "ABC".into(),
                        model: Some("Pixel 8".into()),
                    },
                },
            ),
            (
                "A device usb:1-1 model:Pixel_8\nB unauthorized usb:1-2\n",
                PhoneStatus::Several {
                    phones: vec![
                        ListedPhone {
                            serial: "A".into(),
                            model: Some("Pixel 8".into()),
                            ready: true,
                        },
                        ListedPhone {
                            serial: "B".into(),
                            model: None,
                            ready: false,
                        },
                    ],
                },
            ),
        ];
        for (body, expected) in cases {
            let (server, handle) = serve_devices(body);
            let got = phone_status_with(
                &server,
                data.path(),
                &jobs,
                |_| panic!("must not search when server is running"),
                |_| panic!("must not start when server is running"),
            )
            .unwrap();
            handle.join().unwrap();
            assert_eq!(got, expected);
        }
    }

    #[test]
    fn phone_status_works_while_job_runs() {
        let phone = FakePhone::start();
        let server = Server::new(phone.addr());
        let jobs = JobState::new();
        let _active = jobs.try_start().unwrap();
        let data = tempfile::tempdir().unwrap();
        let status = phone_status_with(
            &server,
            data.path(),
            &jobs,
            |_| panic!("must not search while server is running"),
            |_| panic!("must not start while server is running"),
        )
        .unwrap();
        assert_eq!(
            status,
            PhoneStatus::Ready {
                phone: PhoneInfo {
                    serial: phone.serial().into(),
                    model: Some(phone.model().into()),
                },
            }
        );
    }

    fn backup_folder(dir: &tempfile::TempDir) -> String {
        dir.path().to_string_lossy().into_owned()
    }

    #[test]
    fn start_backup_saves_deduplicated_personal_choices_with_no_file_kinds() {
        let phone = FakePhone::start();
        phone.put_row(
            "content://sms",
            &[
                ("_id", Value::Int(1)),
                ("date", Value::Int(1_700_000_000_000)),
                ("type", Value::Int(1)),
                ("thread_id", Value::Int(8)),
                ("read", Value::Int(1)),
                ("address", Value::Text("+10000000000".into())),
                ("body", Value::Text("Invented message".into())),
            ],
        );
        phone.put_row(
            "content://mms",
            &[
                ("_id", Value::Int(1)),
                ("date", Value::Null),
                ("msg_box", Value::Int(1)),
                ("thread_id", Value::Null),
                ("read", Value::Int(1)),
                ("m_type", Value::Int(132)),
                ("sub_cs", Value::Null),
                ("sub", Value::Null),
            ],
        );
        phone.remove_row("content://mms", 1);
        phone.put_row(
            "content://mms/part",
            &[
                ("_id", Value::Int(1)),
                ("mid", Value::Int(1)),
                ("seq", Value::Int(0)),
                ("chset", Value::Null),
                ("ct", Value::Text("text/plain".into())),
                ("name", Value::Null),
                ("cl", Value::Null),
                ("text", Value::Null),
            ],
        );
        phone.remove_row("content://mms/part", 1);
        phone.refuse_provider("content://com.android.calendar/calendars");

        let server = Server::new(phone.addr());
        let jobs = JobState::new();
        let dest = tempfile::tempdir().unwrap();
        let folder = backup_folder(&dest);
        let choices = BackupChoices {
            kinds: Vec::new(),
            personal: vec![
                PersonalKind::Messages,
                PersonalKind::Messages,
                PersonalKind::Calendar,
            ],
        };
        let mut progress = Vec::new();
        let report = start_backup_using(
            &server,
            &jobs,
            phone.serial(),
            &folder,
            &choices,
            || (),
            |item| progress.push(item.clone()),
        )
        .unwrap();

        assert_eq!(report.report.personal.len(), 2);
        let messages = report
            .report
            .personal
            .iter()
            .find(|item| item.kind == PersonalKind::Messages)
            .unwrap();
        assert_eq!(messages.saved, Some(1));
        assert_eq!(messages.refused, None);
        let calendar = report
            .report
            .personal
            .iter()
            .find(|item| item.kind == PersonalKind::Calendar)
            .unwrap();
        assert!(calendar.saved.is_none());
        assert!(calendar.refused.is_some());
        assert_eq!(
            report.report.personal_left_out,
            vec![PersonalKind::Contacts, PersonalKind::Calls]
        );
        assert!(progress.iter().any(|item| {
            item.personal
                .as_ref()
                .is_some_and(|part| part.kind == PersonalKind::Messages)
        }));
    }

    #[test]
    fn scan_and_backup_succeed_and_name_refused_and_unreadable() {
        let phone = FakePhone::start();
        phone.put(b"/storage/emulated/0/photo.jpg", b"photo", 1_700_000_001);
        phone.put(b"/storage/emulated/0/secret.txt", b"hidden", 1_700_000_002);
        phone.set_find_status(
            INTERNAL_ROOT,
            1,
            b"find: /storage/emulated/0/Android/data: Permission denied\n",
        );
        phone.refuse_recv(b"/storage/emulated/0/secret.txt", "Permission denied");

        let server = Server::new(phone.addr());
        let jobs = JobState::new();
        let scan = scan_phone_with(&server, &jobs, phone.serial()).unwrap();
        assert_eq!(scan.files, 2);
        assert_eq!(scan.refused.len(), 1);
        assert_eq!(scan.phone.model.as_deref(), Some("Test Phone"));

        let dest = tempfile::tempdir().unwrap();
        let folder = backup_folder(&dest);
        let mut events = 0usize;
        let report = start_backup_with(&server, &jobs, phone.serial(), &folder, &Kind::ALL, |_| {
            events += 1;
        })
        .unwrap();
        assert!(events >= 1);
        assert_eq!(report.folder, folder);
        assert!(report.report.finished);
        assert_eq!(report.report.copied, 1);
        assert_eq!(report.report.refused.len(), 1);
        assert_eq!(report.report.failed.len(), 1);
        assert_eq!(
            report.report.failed[0].path,
            "/storage/emulated/0/secret.txt"
        );
    }

    #[test]
    fn backup_reports_unplugged_and_next_run_finishes() {
        let phone = FakePhone::start();
        let big = vec![b'b'; 200_000];
        phone.put(b"/storage/emulated/0/big.bin", &big, 1_700_000_003);
        phone.set_drop_halfway(Some(b"/storage/emulated/0/big.bin"));
        let server = Server::new(phone.addr());
        let jobs = JobState::new();
        let dest = tempfile::tempdir().unwrap();
        let folder = backup_folder(&dest);

        let err = start_backup_with(&server, &jobs, phone.serial(), &folder, &Kind::ALL, |_| {})
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::Unplugged);
        assert!(!jobs.is_running());

        phone.set_drop_halfway(None);
        let resumed =
            start_backup_with(&server, &jobs, phone.serial(), &folder, &Kind::ALL, |_| {}).unwrap();
        assert!(resumed.report.finished);
        assert_eq!(resumed.report.copied, 1);
    }

    #[test]
    fn backup_reports_stopped_and_next_run_finishes() {
        let phone = FakePhone::start();
        phone.put(b"/storage/emulated/0/a.jpg", b"one", 1_700_000_001);
        phone.put(b"/storage/emulated/0/b.bin", b"two", 1_700_000_002);
        let server = Server::new(phone.addr());
        let jobs = JobState::new();
        let dest = tempfile::tempdir().unwrap();
        let folder = backup_folder(&dest);
        let stopped_once = AtomicBool::new(false);

        let err = start_backup_with(&server, &jobs, phone.serial(), &folder, &Kind::ALL, |_| {
            if !stopped_once.swap(true, std::sync::atomic::Ordering::SeqCst) {
                jobs.stop();
            }
        })
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::Stopped);
        assert!(!jobs.is_running());

        let finished =
            start_backup_with(&server, &jobs, phone.serial(), &folder, &Kind::ALL, |_| {}).unwrap();
        assert!(finished.report.finished);
        assert_eq!(finished.report.copied, 2);
    }

    #[test]
    fn start_backup_returns_busy_when_another_job_runs() {
        let phone = FakePhone::start();
        let server = Server::new(phone.addr());
        let jobs = JobState::new();
        let dest = tempfile::tempdir().unwrap();
        let folder = backup_folder(&dest);
        let _guard = jobs.try_start().unwrap();
        let err = start_backup_with(&server, &jobs, phone.serial(), &folder, &Kind::ALL, |_| {})
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::Busy);
    }

    #[test]
    fn scan_and_backup_reject_missing_and_unready_phones_without_creating_folder() {
        let jobs = JobState::new();
        let parent = tempfile::tempdir().unwrap();
        let new_dest = parent.path().join("should-not-exist");
        let new_folder = new_dest.to_string_lossy().into_owned();

        // Missing serial -> unplugged.
        let (server, handle) = serve_devices("OTHER device usb:1-1 model:Pixel_8\n");
        let err = scan_phone_with(&server, &jobs, "MISSING").unwrap_err();
        handle.join().unwrap();
        assert_eq!(err.code, ErrorCode::Unplugged);

        let (server, handle) = serve_devices("OTHER device usb:1-1 model:Pixel_8\n");
        let err = start_backup_with(&server, &jobs, "MISSING", &new_folder, &Kind::ALL, |_| {})
            .unwrap_err();
        handle.join().unwrap();
        assert_eq!(err.code, ErrorCode::Unplugged);
        assert!(!new_dest.exists());

        // Listed but not "device" -> failed with unlock advice.
        let (server, handle) = serve_devices("ABC unauthorized usb:1-1\n");
        let err = scan_phone_with(&server, &jobs, "ABC").unwrap_err();
        handle.join().unwrap();
        assert_eq!(err.code, ErrorCode::Failed);
        assert!(
            err.message
                .contains("Unlock the phone and allow this computer")
        );

        let (server, handle) = serve_devices("ABC offline usb:1-1\n");
        let err =
            start_backup_with(&server, &jobs, "ABC", &new_folder, &Kind::ALL, |_| {}).unwrap_err();
        handle.join().unwrap();
        assert_eq!(err.code, ErrorCode::Failed);
        assert!(
            err.message
                .contains("Unlock the phone and allow this computer")
        );
        assert!(!new_dest.exists());
    }

    #[test]
    fn start_backup_refuses_empty_kinds_relative_folder_and_existing_file() {
        let phone = FakePhone::start();
        let server = Server::new(phone.addr());
        let jobs = JobState::new();
        let dest = tempfile::tempdir().unwrap();
        let abs_folder = backup_folder(&dest);

        let err = start_backup_with(&server, &jobs, phone.serial(), &abs_folder, &[], |_| {})
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::BadInput);
        assert!(!jobs.is_running());

        let err = start_backup_with(
            &server,
            &jobs,
            phone.serial(),
            "relative-folder",
            &Kind::ALL,
            |_| {},
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::BadInput);

        let err =
            start_backup_with(&server, &jobs, "", &abs_folder, &Kind::ALL, |_| {}).unwrap_err();
        assert_eq!(err.code, ErrorCode::BadInput);

        let file_path = dest.path().join("a-file");
        std::fs::write(&file_path, b"not a folder").unwrap();
        let err = start_backup_with(
            &server,
            &jobs,
            phone.serial(),
            &file_path.to_string_lossy(),
            &Kind::ALL,
            |_| {},
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::BadInput);
        assert_eq!(err.message, "Choose a folder, not a file.");
    }

    #[test]
    fn progress_gate_allows_first_final_and_at_most_ten_per_second() {
        let mut gate = ProgressGate::new();
        let t0 = Instant::now();
        assert!(gate.should_send(t0, false));
        assert!(!gate.should_send(t0 + Duration::from_millis(10), false));
        assert!(!gate.should_send(t0 + Duration::from_millis(99), false));
        assert!(gate.should_send(t0 + Duration::from_millis(100), false));
        assert!(!gate.should_send(t0 + Duration::from_millis(150), false));
        // Final event is always sent even inside the 100 ms window.
        assert!(gate.should_send(t0 + Duration::from_millis(155), true));
        assert!(gate.should_send(t0 + Duration::from_millis(260), false));

        assert!(!is_final_tool_progress(50, None));
        assert!(!is_final_tool_progress(50, Some(100)));
        assert!(is_final_tool_progress(100, Some(100)));

        let partial = Progress {
            kind: Kind::Photos,
            done_files: 1,
            total_files: 2,
            done_bytes: 100,
            total_bytes: 100,
            seconds_left: None,
            personal: None,
        };
        let done = Progress {
            done_files: 2,
            ..partial.clone()
        };
        assert!(!is_final_backup_progress(&partial));
        assert!(is_final_backup_progress(&done));
    }

    #[test]
    fn personal_progress_gate_sends_first_change_waits_and_sends_final() {
        let start = Instant::now();
        assert!(progress_should_send(
            None,
            None,
            start,
            Some(PersonalKind::Messages),
            false
        ));
        assert!(progress_should_send(
            Some(start),
            Some(PersonalKind::Messages),
            start + Duration::from_millis(1),
            Some(PersonalKind::Contacts),
            false,
        ));
        assert!(!progress_should_send(
            Some(start),
            Some(PersonalKind::Messages),
            start + Duration::from_millis(1),
            Some(PersonalKind::Messages),
            false,
        ));
        assert!(progress_should_send(
            Some(start),
            Some(PersonalKind::Messages),
            start + Duration::from_millis(1),
            Some(PersonalKind::Messages),
            true,
        ));
    }

    #[cfg(unix)]
    #[test]
    fn build_destination_refuses_non_utf8_folder_name() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let bad = Path::new(OsStr::from_bytes(b"/tmp/bad\xffname"));
        let err = build_destination(bad).unwrap_err();
        assert_eq!(err.code, ErrorCode::BadInput);
        assert!(err.message.contains("Choose another folder"));
    }

    #[test]
    fn suggest_and_check_folder_use_moota_dir_and_parent_free_space() {
        let home = tempfile::tempdir().unwrap();
        let suggested = suggest_folder_with(home.path(), "SER1", Some("Pixel 8")).unwrap();
        let expected = home.path().join("Moota").join("Pixel 8");
        assert_eq!(suggested.folder, expected.to_string_lossy());
        assert!(suggested.free_bytes > 0);
        assert_eq!(suggested.last_backup, None);
        assert!(!home.path().join("Moota").exists());

        let nested = home.path().join("a").join("b").join("c");
        let checked = check_folder_with(&nested.to_string_lossy()).unwrap();
        assert!(checked.free_bytes > 0);
        assert_eq!(checked.last_backup, None);
        assert!(!home.path().join("a").exists());

        let file_path = home.path().join("a-file");
        std::fs::write(&file_path, b"not a folder").unwrap();
        let err = check_folder_with(&file_path.to_string_lossy()).unwrap_err();
        assert_eq!(err.code, ErrorCode::BadInput);
        assert_eq!(err.message, "Choose a folder, not a file.");

        let err = check_folder_with("relative").unwrap_err();
        assert_eq!(err.code, ErrorCode::BadInput);
    }

    #[test]
    fn check_folder_clears_whatsapp_leftovers_and_keeps_clean_folder_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let unfinished = dir.path().join("Unfinished");
        std::fs::create_dir(&unfinished).unwrap();
        std::fs::write(unfinished.join("whatsapp-1.db"), b"leftover").unwrap();
        std::fs::write(unfinished.join("whatsapp-1.db-wal"), b"wal").unwrap();
        std::fs::create_dir(unfinished.join("whatsapp-export-2")).unwrap();
        std::fs::write(unfinished.join("whatsapp-export-2/page.html"), b"half").unwrap();

        let dest = check_folder_with(&dir.path().to_string_lossy()).unwrap();
        assert_eq!(dest.folder, dir.path().to_string_lossy());
        assert!(!unfinished.exists());

        // A folder without leftovers keeps the exact same entries.
        let clean = tempfile::tempdir().unwrap();
        let clean_unfinished = clean.path().join("Unfinished");
        std::fs::create_dir(&clean_unfinished).unwrap();
        std::fs::write(clean_unfinished.join("keep.txt"), b"mine").unwrap();
        let mut before: Vec<_> = std::fs::read_dir(clean.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        before.sort();
        check_folder_with(&clean.path().to_string_lossy()).unwrap();
        let mut after: Vec<_> = std::fs::read_dir(clean.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        after.sort();
        assert_eq!(after, before);
        assert_eq!(
            std::fs::read(clean_unfinished.join("keep.txt")).unwrap(),
            b"mine"
        );
    }

    #[cfg(unix)]
    #[test]
    fn check_folder_still_opens_when_leftover_cannot_be_removed() {
        use std::os::unix::fs::PermissionsExt;
        struct RestoreMode(PathBuf);
        impl Drop for RestoreMode {
            fn drop(&mut self) {
                let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let unfinished = dir.path().join("Unfinished");
        std::fs::create_dir(&unfinished).unwrap();
        std::fs::write(unfinished.join("whatsapp-1.db"), b"leftover").unwrap();
        std::fs::set_permissions(&unfinished, std::fs::Permissions::from_mode(0o555)).unwrap();
        let _restore = RestoreMode(unfinished.clone());

        let dest = check_folder_with(&dir.path().to_string_lossy()).unwrap();
        assert_eq!(dest.folder, dir.path().to_string_lossy());
        assert!(unfinished.join("whatsapp-1.db").exists());
    }

    #[test]
    fn download_tool_stopped_returns_stopped_and_frees_slot() {
        let jobs = JobState::new();
        let dir = tempfile::tempdir().unwrap();
        let tracker = AwakeTracker::new(jobs.clone());
        let mut saw_stop = false;
        let err = download_tool_using(
            dir.path(),
            &jobs,
            |_dir, stop, _progress| {
                assert_eq!(tracker.held(), 1);
                jobs.stop();
                saw_stop = stop.load(std::sync::atomic::Ordering::SeqCst);
                Err(AppError::from_adb(adb::Error::Stopped))
            },
            || tracker.hold(),
            |_| {},
        )
        .unwrap_err();
        assert!(saw_stop);
        assert_eq!(err.code, ErrorCode::Stopped);
        assert_eq!(tracker.taken(), 1);
        assert_eq!(tracker.held(), 0);
        assert!(tracker.dropped_while_slot_taken());
        assert!(!jobs.is_running());
    }

    #[test]
    fn download_tool_failure_returns_failed_and_frees_slot() {
        let jobs = JobState::new();
        let dir = tempfile::tempdir().unwrap();
        let tracker = AwakeTracker::new(jobs.clone());
        let err = download_tool_using(
            dir.path(),
            &jobs,
            |_dir, _stop, _progress| {
                assert_eq!(tracker.held(), 1);
                Err(AppError::from_adb(adb::Error::Refused("no".into())))
            },
            || tracker.hold(),
            |_| {},
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::Failed);
        assert_eq!(tracker.taken(), 1);
        assert_eq!(tracker.held(), 0);
        assert!(tracker.dropped_while_slot_taken());
        assert!(!jobs.is_running());
    }

    struct AwakeTracker {
        taken: Arc<std::sync::atomic::AtomicUsize>,
        held: Arc<std::sync::atomic::AtomicUsize>,
        dropped_while_slot_taken: Arc<AtomicBool>,
        jobs: JobState,
    }

    impl AwakeTracker {
        fn new(jobs: JobState) -> Self {
            Self {
                taken: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
                held: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
                dropped_while_slot_taken: Arc::new(AtomicBool::new(false)),
                jobs,
            }
        }

        fn hold(&self) -> FakeAwake {
            self.taken.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.held.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            FakeAwake {
                held: Arc::clone(&self.held),
                dropped_while_slot_taken: Arc::clone(&self.dropped_while_slot_taken),
                jobs: self.jobs.clone(),
            }
        }

        fn taken(&self) -> usize {
            self.taken.load(std::sync::atomic::Ordering::SeqCst)
        }

        fn held(&self) -> usize {
            self.held.load(std::sync::atomic::Ordering::SeqCst)
        }

        fn dropped_while_slot_taken(&self) -> bool {
            self.dropped_while_slot_taken
                .load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    struct FakeAwake {
        held: Arc<std::sync::atomic::AtomicUsize>,
        dropped_while_slot_taken: Arc<AtomicBool>,
        jobs: JobState,
    }

    impl Drop for FakeAwake {
        fn drop(&mut self) {
            self.dropped_while_slot_taken
                .store(self.jobs.is_running(), std::sync::atomic::Ordering::SeqCst);
            self.held.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        }
    }

    #[test]
    fn awake_hold_covers_success_and_releases_before_slot() {
        let phone = FakePhone::start();
        phone.put(b"/storage/emulated/0/a.jpg", b"one", 1_700_000_001);
        let server = Server::new(phone.addr());
        let jobs = JobState::new();
        let dest = tempfile::tempdir().unwrap();
        let folder = backup_folder(&dest);

        // download_tool_using
        let dl_tracker = AwakeTracker::new(jobs.clone());
        download_tool_using(
            dest.path(),
            &jobs,
            |_dir, _stop, _progress| {
                assert_eq!(dl_tracker.held(), 1);
                Ok(())
            },
            || dl_tracker.hold(),
            |_| {},
        )
        .unwrap();
        assert_eq!(dl_tracker.taken(), 1);
        assert_eq!(dl_tracker.held(), 0);
        assert!(dl_tracker.dropped_while_slot_taken());
        assert!(!jobs.is_running());

        // scan_phone_using
        let scan_tracker = AwakeTracker::new(jobs.clone());
        let scan =
            scan_phone_using(&server, &jobs, phone.serial(), || scan_tracker.hold()).unwrap();
        assert_eq!(scan.files, 1);
        assert_eq!(scan_tracker.taken(), 1);
        assert_eq!(scan_tracker.held(), 0);
        assert!(scan_tracker.dropped_while_slot_taken());
        assert!(!jobs.is_running());

        // start_backup_using
        let bk_tracker = AwakeTracker::new(jobs.clone());
        let mut saw_held = false;
        let report = start_backup_using(
            &server,
            &jobs,
            phone.serial(),
            &folder,
            &BackupChoices {
                kinds: Kind::ALL.to_vec(),
                personal: Vec::new(),
            },
            || bk_tracker.hold(),
            |_| {
                if bk_tracker.held() == 1 {
                    saw_held = true;
                }
            },
        )
        .unwrap();
        assert!(report.report.finished);
        assert!(saw_held);
        assert_eq!(bk_tracker.taken(), 1);
        assert_eq!(bk_tracker.held(), 0);
        assert!(bk_tracker.dropped_while_slot_taken());
        assert!(!jobs.is_running());
    }

    #[test]
    fn awake_hold_releases_before_slot_on_panic() {
        let jobs = JobState::new();
        let dir = tempfile::tempdir().unwrap();
        let tracker = AwakeTracker::new(jobs.clone());
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = download_tool_using(
                dir.path(),
                &jobs,
                |_dir, _stop, _progress| {
                    assert_eq!(tracker.held(), 1);
                    panic!("boom");
                },
                || tracker.hold(),
                |_| {},
            );
        }));
        assert!(result.is_err());
        assert_eq!(tracker.taken(), 1);
        assert_eq!(tracker.held(), 0);
        assert!(tracker.dropped_while_slot_taken());
        assert!(!jobs.is_running());
    }

    #[test]
    fn awake_hold_is_not_taken_when_slot_is_busy() {
        let phone = FakePhone::start();
        let server = Server::new(phone.addr());
        let jobs = JobState::new();
        let dest = tempfile::tempdir().unwrap();
        let folder = backup_folder(&dest);
        let _active = jobs.try_start().unwrap();
        let tracker = AwakeTracker::new(jobs.clone());

        let err = download_tool_using(
            dest.path(),
            &jobs,
            |_dir, _stop, _progress| Ok(()),
            || tracker.hold(),
            |_| {},
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::Busy);

        let err = scan_phone_using(&server, &jobs, phone.serial(), || tracker.hold()).unwrap_err();
        assert_eq!(err.code, ErrorCode::Busy);

        let err = start_backup_using(
            &server,
            &jobs,
            phone.serial(),
            &folder,
            &BackupChoices {
                kinds: Kind::ALL.to_vec(),
                personal: Vec::new(),
            },
            || tracker.hold(),
            |_| {},
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::Busy);

        assert_eq!(tracker.taken(), 0);
    }

    #[test]
    fn refused_awake_hold_still_completes_job() {
        let phone = FakePhone::start();
        phone.put(b"/storage/emulated/0/a.jpg", b"one", 1_700_000_001);
        let server = Server::new(phone.addr());
        let jobs = JobState::new();
        let dest = tempfile::tempdir().unwrap();
        let folder = backup_folder(&dest);

        download_tool_using(
            dest.path(),
            &jobs,
            |_dir, _stop, _progress| Ok(()),
            || crate::awake::unwrap_hold(Err::<FakeAwake, _>("denied")),
            |_| {},
        )
        .unwrap();

        let report = start_backup_using(
            &server,
            &jobs,
            phone.serial(),
            &folder,
            &BackupChoices {
                kinds: Kind::ALL.to_vec(),
                personal: Vec::new(),
            },
            || crate::awake::unwrap_hold(Err::<FakeAwake, _>("denied")),
            |_| {},
        )
        .unwrap();
        assert!(report.report.finished);
        assert_eq!(report.report.copied, 1);
        assert!(!jobs.is_running());
    }

    #[test]
    fn open_backup_folder_opens_exact_folder_and_refuses_bad_states_without_opening() {
        let dir = tempfile::tempdir().unwrap();
        let existing = dir.path().join("backup-one");
        std::fs::create_dir(&existing).unwrap();

        // Opens exactly the remembered folder, once.
        let mut opened = Vec::new();
        open_backup_folder_with(Some(&existing), |path| {
            opened.push(path.to_path_buf());
            Ok(())
        })
        .unwrap();
        assert_eq!(opened, vec![existing.clone()]);

        // Nothing remembered.
        let mut called = false;
        let err = open_backup_folder_with(None, |_| {
            called = true;
            Ok(())
        })
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::BadInput);
        assert_eq!(err.message, "There is no finished backup to open yet.");
        assert!(!called);

        // Folder deleted.
        let missing = dir.path().join("gone-backup");
        let mut called = false;
        let err = open_backup_folder_with(Some(&missing), |_| {
            called = true;
            Ok(())
        })
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::Failed);
        assert_eq!(
            err.message,
            "The backup folder is not there any more. Is the drive connected?"
        );
        assert!(!err.message.contains("gone-backup"));
        assert!(!called);

        // File in place of the folder.
        let file = dir.path().join("file-not-folder");
        std::fs::write(&file, b"x").unwrap();
        let mut called = false;
        let err = open_backup_folder_with(Some(&file), |_| {
            called = true;
            Ok(())
        })
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::Failed);
        assert_eq!(
            err.message,
            "The backup folder is not there any more. Is the drive connected?"
        );
        assert!(!err.message.contains("file-not-folder"));
        assert!(!called);

        // Opener failure does not include the path.
        let err = open_backup_folder_with(Some(&existing), |_| Err(())).unwrap_err();
        assert_eq!(err.code, ErrorCode::Failed);
        assert_eq!(err.message, "Could not open the folder.");
        assert!(!err.message.contains("backup-one"));
    }

    #[test]
    fn start_backup_remembers_folder_keeps_it_on_error_and_replaces_on_next_report() {
        let phone = FakePhone::start();
        phone.put(b"/storage/emulated/0/a.jpg", b"one", 1_700_000_001);
        let server = Server::new(phone.addr());
        let jobs = JobState::new();
        assert_eq!(jobs.last_backup_folder(), None);

        let first_dir = tempfile::tempdir().unwrap();
        let first_folder = backup_folder(&first_dir);
        let report = start_backup_with(
            &server,
            &jobs,
            phone.serial(),
            &first_folder,
            &Kind::ALL,
            |_| {},
        )
        .unwrap();
        assert!(report.report.finished);
        assert_eq!(
            jobs.last_backup_folder(),
            Some(first_dir.path().to_path_buf())
        );

        // A failed backup must leave the earlier folder remembered.
        let fail_dir = tempfile::tempdir().unwrap();
        let fail_folder = backup_folder(&fail_dir);
        phone.set_drop_halfway(Some(b"/storage/emulated/0/a.jpg"));
        let err = start_backup_with(
            &server,
            &jobs,
            phone.serial(),
            &fail_folder,
            &Kind::ALL,
            |_| {},
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::Unplugged);
        assert_eq!(
            jobs.last_backup_folder(),
            Some(first_dir.path().to_path_buf())
        );

        // A second backup returning a report replaces the remembered folder.
        phone.set_drop_halfway(None);
        let second_dir = tempfile::tempdir().unwrap();
        let second_folder = backup_folder(&second_dir);
        let second = start_backup_with(
            &server,
            &jobs,
            phone.serial(),
            &second_folder,
            &Kind::ALL,
            |_| {},
        )
        .unwrap();
        assert!(second.report.finished);
        assert_eq!(
            jobs.last_backup_folder(),
            Some(second_dir.path().to_path_buf())
        );
    }

    #[test]
    fn screen_types_serialize_with_exact_camel_case_json() {
        let ready = serde_json::to_value(PhoneStatus::Ready {
            phone: PhoneInfo {
                serial: "S1".into(),
                model: Some("Pixel 8".into()),
            },
        })
        .unwrap();
        assert_eq!(
            ready,
            serde_json::json!({
                "state": "ready",
                "phone": { "serial": "S1", "model": "Pixel 8" }
            })
        );

        let several = serde_json::to_value(PhoneStatus::Several {
            phones: vec![ListedPhone {
                serial: "S2".into(),
                model: None,
                ready: false,
            }],
        })
        .unwrap();
        assert_eq!(
            several,
            serde_json::json!({
                "state": "several",
                "phones": [{ "serial": "S2", "model": null, "ready": false }]
            })
        );

        assert_eq!(
            serde_json::to_value(PhoneStatus::NoTool).unwrap(),
            serde_json::json!({ "state": "noTool" })
        );
        assert_eq!(
            serde_json::to_value(PhoneStatus::NoPhone).unwrap(),
            serde_json::json!({ "state": "noPhone" })
        );
        assert_eq!(
            serde_json::to_value(PhoneStatus::Unauthorized).unwrap(),
            serde_json::json!({ "state": "unauthorized" })
        );
        assert_eq!(
            serde_json::to_value(PhoneStatus::Offline).unwrap(),
            serde_json::json!({ "state": "offline" })
        );

        let tool_progress = serde_json::to_value(ToolProgress {
            done_bytes: 12,
            total_bytes: Some(34),
        })
        .unwrap();
        assert_eq!(
            tool_progress,
            serde_json::json!({ "doneBytes": 12, "totalBytes": 34 })
        );

        let scan = serde_json::to_value(ScanResult {
            phone: PhoneInfo {
                serial: "S1".into(),
                model: None,
            },
            kinds: vec![KindTotal {
                kind: Kind::Photos,
                files: 2,
                bytes: 100,
            }],
            files: 2,
            bytes: 100,
            refused: vec!["ref".into()],
            skipped: vec!["skip".into()],
        })
        .unwrap();
        assert_eq!(
            scan,
            serde_json::json!({
                "phone": { "serial": "S1", "model": null },
                "kinds": [{ "kind": "photos", "files": 2, "bytes": 100 }],
                "files": 2,
                "bytes": 100,
                "refused": ["ref"],
                "skipped": ["skip"]
            })
        );

        let dest = serde_json::to_value(Destination {
            folder: "dest".into(),
            free_bytes: 999,
            last_backup: Some(BackupRecord {
                started: 10,
                ended: Some(20),
                finished: true,
                problems: 1,
            }),
        })
        .unwrap();
        assert_eq!(
            dest,
            serde_json::json!({
                "folder": "dest",
                "freeBytes": 999,
                "lastBackup": {
                    "started": 10,
                    "ended": 20,
                    "finished": true,
                    "problems": 1
                }
            })
        );

        let progress = serde_json::to_value(Progress {
            kind: Kind::Videos,
            done_files: 1,
            total_files: 3,
            done_bytes: 50,
            total_bytes: 150,
            seconds_left: Some(4),
            personal: None,
        })
        .unwrap();
        assert_eq!(
            progress,
            serde_json::json!({
                "kind": "videos",
                "doneFiles": 1,
                "totalFiles": 3,
                "doneBytes": 50,
                "totalBytes": 150,
                "secondsLeft": 4
            })
        );

        let report = serde_json::to_value(BackupReport {
            report: Report {
                finished: true,
                found: 1,
                copied: 1,
                copied_bytes: 5,
                already_had: 0,
                kinds: vec![Kind::Photos],
                left_out: vec![],
                failed: vec![],
                refused: vec![],
                skipped: vec![],
                personal: vec![],
                personal_left_out: vec![],
            },
            folder: "dest".into(),
        })
        .unwrap();
        assert_eq!(
            report,
            serde_json::json!({
                "finished": true,
                "found": 1,
                "copied": 1,
                "copiedBytes": 5,
                "alreadyHad": 0,
                "kinds": ["photos"],
                "leftOut": [],
                "failed": [],
                "refused": [],
                "skipped": [],
                "personal": [],
                "personalLeftOut": [],
                "folder": "dest"
            })
        );
    }

    fn make_backup_with_files(files: &[(&[u8], &[u8], u64)]) -> (tempfile::TempDir, String) {
        let phone = FakePhone::start();
        for (path, bytes, modified) in files {
            phone.put(path, bytes, *modified);
        }
        let server = Server::new(phone.addr());
        let jobs = JobState::new();
        let dest = tempfile::tempdir().unwrap();
        let folder = backup_folder(&dest);
        let report =
            start_backup_with(&server, &jobs, phone.serial(), &folder, &Kind::ALL, |_| {}).unwrap();
        assert!(report.report.finished);
        (dest, folder)
    }

    #[test]
    fn find_and_remove_duplicates_succeed_on_small_backup() {
        let (dest, folder) = make_backup_with_files(&[
            (b"/storage/emulated/0/DCIM/a.jpg", b"same-data", 2),
            (b"/storage/emulated/0/Pictures/b.jpg", b"same-data", 1),
            (b"/storage/emulated/0/Download/unique.txt", b"only-one", 3),
        ]);
        let jobs = JobState::new();
        let mut events = Vec::new();
        let found = find_duplicates_with(&jobs, &folder, |p| events.push(p)).unwrap();
        assert_eq!(found.groups.len(), 1);
        assert_eq!(found.freeable_bytes, 9);
        assert_eq!(found.changed_files, 0);
        let group = &found.groups[0];
        assert_eq!(group.copies.len(), 2);
        let keep_copy = group.copies.iter().find(|c| c.id == group.keep).unwrap();
        assert_eq!(keep_copy.local, "Internal storage/DCIM/a.jpg");
        let remove_copy = group.copies.iter().find(|c| c.id != group.keep).unwrap();
        assert_eq!(
            events.last(),
            Some(&DuplicatesProgress { done: 2, total: 2 })
        );
        assert!(!jobs.is_running());

        let choice = Choice {
            group_id: group.id.clone(),
            keep: group.keep.clone(),
            remove: vec![remove_copy.id.clone()],
        };
        let removed = remove_duplicates_with(&jobs, &folder, &[choice]).unwrap();
        assert_eq!(removed.count, 1);
        assert_eq!(removed.bytes_freed, 9);
        assert!(!removed.stopped);
        assert!(removed.skipped.is_empty());
        assert!(!jobs.is_running());
        assert!(
            !dest
                .path()
                .join("Files/Internal storage/Pictures/b.jpg")
                .exists()
        );
        assert!(
            dest.path()
                .join("Files/Internal storage/DCIM/a.jpg")
                .exists()
        );

        let after = find_duplicates_with(&jobs, &folder, |_| {}).unwrap();
        assert!(after.groups.is_empty());
    }

    #[test]
    fn duplicates_and_backup_block_each_other_as_busy() {
        let phone = FakePhone::start();
        let server = Server::new(phone.addr());
        let (_dest, folder) = make_backup_with_files(&[
            (b"/storage/emulated/0/a.jpg", b"same", 1),
            (b"/storage/emulated/0/b.jpg", b"same", 2),
        ]);
        let sample_choice = Choice {
            group_id: "g".into(),
            keep: "k".into(),
            remove: vec!["r".into()],
        };

        // Backup slot held -> find and remove both answer busy and never take awake.
        let jobs = JobState::new();
        let tracker = AwakeTracker::new(jobs.clone());
        let backup_guard = jobs.try_start().unwrap();
        let err = find_duplicates_using(
            &jobs,
            &folder,
            |_, _, _| Ok::<Found, ()>(Found::default()),
            || tracker.hold(),
            |_| {},
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::Busy);
        let err = remove_duplicates_using(
            &jobs,
            &folder,
            std::slice::from_ref(&sample_choice),
            |_, _, _| Ok::<Removed, ()>(Removed::default()),
            || tracker.hold(),
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::Busy);
        assert_eq!(tracker.taken(), 0);
        drop(backup_guard);

        // Find running -> backup and remove both answer busy.
        find_duplicates_using(
            &jobs,
            &folder,
            |_, _, _| {
                let err =
                    start_backup_with(&server, &jobs, phone.serial(), &folder, &Kind::ALL, |_| {})
                        .unwrap_err();
                assert_eq!(err.code, ErrorCode::Busy);
                let err =
                    remove_duplicates_with(&jobs, &folder, std::slice::from_ref(&sample_choice))
                        .unwrap_err();
                assert_eq!(err.code, ErrorCode::Busy);
                Ok::<Found, ()>(Found::default())
            },
            || (),
            |_| {},
        )
        .unwrap();

        // Remove running -> backup and find both answer busy.
        remove_duplicates_using(
            &jobs,
            &folder,
            std::slice::from_ref(&sample_choice),
            |_, _, _| {
                let err =
                    start_backup_with(&server, &jobs, phone.serial(), &folder, &Kind::ALL, |_| {})
                        .unwrap_err();
                assert_eq!(err.code, ErrorCode::Busy);
                let err = find_duplicates_with(&jobs, &folder, |_| {}).unwrap_err();
                assert_eq!(err.code, ErrorCode::Busy);
                Ok::<Removed, ()>(Removed::default())
            },
            || (),
        )
        .unwrap();
        assert!(!jobs.is_running());
    }

    #[test]
    fn duplicates_refuse_relative_folder_and_non_backup_folder() {
        let jobs = JobState::new();
        let sample_choice = Choice {
            group_id: "g".into(),
            keep: "k".into(),
            remove: vec!["r".into()],
        };

        // Relative path.
        for err in [
            find_duplicates_with(&jobs, "relative/backup", |_| {}).unwrap_err(),
            remove_duplicates_with(
                &jobs,
                "relative/backup",
                std::slice::from_ref(&sample_choice),
            )
            .unwrap_err(),
        ] {
            assert_eq!(err.code, ErrorCode::BadInput);
            assert_eq!(err.message, "Choose a full folder path on this computer.");
        }

        // File in place of a folder.
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("not-a-folder");
        std::fs::write(&file, b"x").unwrap();
        let file_text = file.to_string_lossy().into_owned();
        for err in [
            find_duplicates_with(&jobs, &file_text, |_| {}).unwrap_err(),
            remove_duplicates_with(&jobs, &file_text, std::slice::from_ref(&sample_choice))
                .unwrap_err(),
        ] {
            assert_eq!(err.code, ErrorCode::BadInput);
            assert_eq!(err.message, "Choose a folder, not a file.");
            assert!(!err.message.contains(&file_text));
        }

        // Missing folder (must not be created).
        let missing = root.path().join("missing-backup");
        let missing_text = missing.to_string_lossy().into_owned();
        for err in [
            find_duplicates_with(&jobs, &missing_text, |_| {}).unwrap_err(),
            remove_duplicates_with(&jobs, &missing_text, std::slice::from_ref(&sample_choice))
                .unwrap_err(),
        ] {
            assert_eq!(err.code, ErrorCode::BadInput);
            assert!(err.message.contains("does not contain a Moota backup"));
            assert!(!err.message.contains("missing-backup"));
        }
        assert!(!missing.exists());

        // Empty folder (must not get in-use.lock).
        let empty = root.path().join("empty-dir");
        std::fs::create_dir(&empty).unwrap();
        let empty_text = empty.to_string_lossy().into_owned();
        for err in [
            find_duplicates_with(&jobs, &empty_text, |_| {}).unwrap_err(),
            remove_duplicates_with(&jobs, &empty_text, std::slice::from_ref(&sample_choice))
                .unwrap_err(),
        ] {
            assert_eq!(err.code, ErrorCode::BadInput);
            assert!(err.message.contains("does not contain a Moota backup"));
            assert!(!err.message.contains("empty-dir"));
        }
        assert!(!empty.join("in-use.lock").exists());

        // Folder with catalog.jsonl but no moota.json.
        let no_info = root.path().join("catalog-only");
        std::fs::create_dir(&no_info).unwrap();
        std::fs::write(no_info.join("catalog.jsonl"), b"").unwrap();
        let no_info_text = no_info.to_string_lossy().into_owned();
        for err in [
            find_duplicates_with(&jobs, &no_info_text, |_| {}).unwrap_err(),
            remove_duplicates_with(&jobs, &no_info_text, std::slice::from_ref(&sample_choice))
                .unwrap_err(),
        ] {
            assert_eq!(err.code, ErrorCode::BadInput);
            assert!(err.message.contains("does not contain a Moota backup"));
            assert!(!err.message.contains("catalog-only"));
        }
        assert!(!no_info.join("in-use.lock").exists());

        // Folder with damaged moota.json.
        let corrupt = root.path().join("corrupt-backup");
        std::fs::create_dir(&corrupt).unwrap();
        std::fs::write(corrupt.join("moota.json"), b"{broken").unwrap();
        let corrupt_text = corrupt.to_string_lossy().into_owned();
        for err in [
            find_duplicates_with(&jobs, &corrupt_text, |_| {}).unwrap_err(),
            remove_duplicates_with(&jobs, &corrupt_text, std::slice::from_ref(&sample_choice))
                .unwrap_err(),
        ] {
            assert_eq!(err.code, ErrorCode::BadInput);
            assert!(err.message.contains("Could not read this backup"));
            assert!(!err.message.contains("corrupt-backup"));
        }
        assert!(!corrupt.join("in-use.lock").exists());
        assert!(!jobs.is_running());
    }

    #[test]
    fn remove_duplicates_refuses_empty_choices_without_running() {
        let (dest, folder) = make_backup_with_files(&[
            (b"/storage/emulated/0/a.jpg", b"same", 1),
            (b"/storage/emulated/0/b.jpg", b"same", 2),
        ]);
        let jobs = JobState::new();
        let tracker = AwakeTracker::new(jobs.clone());
        let mut called = false;
        let err = remove_duplicates_using(
            &jobs,
            &folder,
            &[],
            |_, _, _| {
                called = true;
                Ok::<Removed, ()>(Removed::default())
            },
            || tracker.hold(),
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::BadInput);
        assert_eq!(err.message, "Choose at least one copy to remove.");
        assert!(!called);
        assert_eq!(tracker.taken(), 0);
        assert!(!jobs.is_running());
        assert!(dest.path().join("Files/Internal storage/a.jpg").exists());
        assert!(dest.path().join("Files/Internal storage/b.jpg").exists());
    }

    #[test]
    fn find_duplicates_stop_returns_stopped_never_empty_list() {
        let (_dest, folder) = make_backup_with_files(&[
            (b"/storage/emulated/0/a.jpg", b"same", 1),
            (b"/storage/emulated/0/b.jpg", b"same", 2),
            (b"/storage/emulated/0/c.jpg", b"same", 3),
            (b"/storage/emulated/0/d.jpg", b"same", 4),
        ]);
        let jobs = JobState::new();
        let stopped_once = AtomicBool::new(false);
        let err = find_duplicates_with(&jobs, &folder, |_| {
            if !stopped_once.swap(true, Ordering::SeqCst) {
                jobs.stop();
            }
        })
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::Stopped);
        assert!(!jobs.is_running());

        let found = find_duplicates_with(&jobs, &folder, |_| {}).unwrap();
        assert_eq!(found.groups.len(), 1);
        assert_eq!(found.groups[0].copies.len(), 4);
    }

    #[test]
    fn remove_duplicates_stop_returns_partial_removed_with_honest_count() {
        let (dest, folder) = make_backup_with_files(&[
            (b"/storage/emulated/0/DCIM/a.jpg", b"same-6", 1),
            (b"/storage/emulated/0/b.jpg", b"same-6", 2),
            (b"/storage/emulated/0/c.jpg", b"same-6", 3),
            (b"/storage/emulated/0/d.jpg", b"same-6", 4),
        ]);
        let jobs = JobState::new();
        let found = find_duplicates_with(&jobs, &folder, |_| {}).unwrap();
        let group = &found.groups[0];
        let to_remove: Vec<String> = group
            .copies
            .iter()
            .filter(|c| c.id != group.keep)
            .map(|c| c.id.clone())
            .collect();
        assert_eq!(to_remove.len(), 3);
        let choice = Choice {
            group_id: group.id.clone(),
            keep: group.keep.clone(),
            remove: to_remove,
        };
        let checks = std::cell::Cell::new(0usize);
        let removed = remove_duplicates_using(
            &jobs,
            &folder,
            &[choice],
            |path, ch, stopped| {
                duplicates::remove(path, ch, &|| {
                    checks.set(checks.get() + 1);
                    if checks.get() > 1 {
                        jobs.stop();
                    }
                    stopped()
                })
            },
            || (),
        )
        .unwrap();
        assert!(removed.stopped);
        assert_eq!(removed.count, 1);
        assert_eq!(removed.bytes_freed, 6);
        assert_eq!(removed.skipped.len(), 2);
        assert!(!jobs.is_running());

        let remaining_on_disk = ["DCIM/a.jpg", "b.jpg", "c.jpg", "d.jpg"]
            .iter()
            .filter(|name| {
                dest.path()
                    .join("Files/Internal storage")
                    .join(name)
                    .exists()
            })
            .count();
        assert_eq!(remaining_on_disk, 3);
        assert!(
            dest.path()
                .join("Files/Internal storage/DCIM/a.jpg")
                .exists()
        );
    }

    #[test]
    fn find_duplicates_throttles_and_always_sends_final_progress_update() {
        let (_dest, folder) = make_backup_with_files(&[
            (b"/storage/emulated/0/a.jpg", b"same", 1),
            (b"/storage/emulated/0/b.jpg", b"same", 2),
            (b"/storage/emulated/0/c.jpg", b"same", 3),
            (b"/storage/emulated/0/d.jpg", b"same", 4),
        ]);
        let jobs = JobState::new();

        // Deterministic check that intermediate rapid updates are throttled and final is sent.
        let mut rapid = Vec::new();
        find_duplicates_using(
            &jobs,
            &folder,
            |_, _, progress| {
                for done in 1..=4 {
                    progress(done, 4);
                }
                Ok::<Found, ()>(Found::default())
            },
            || (),
            |p| rapid.push(p),
        )
        .unwrap();
        assert_eq!(
            rapid,
            vec![
                DuplicatesProgress { done: 1, total: 4 },
                DuplicatesProgress { done: 4, total: 4 },
            ]
        );

        // Held-back non-final update is also flushed when find completes cleanly.
        let mut flushed = Vec::new();
        find_duplicates_using(
            &jobs,
            &folder,
            |_, _, progress| {
                progress(1, 4);
                progress(2, 4);
                Ok::<Found, ()>(Found::default())
            },
            || (),
            |p| flushed.push(p),
        )
        .unwrap();
        assert_eq!(
            flushed,
            vec![
                DuplicatesProgress { done: 1, total: 4 },
                DuplicatesProgress { done: 2, total: 4 },
            ]
        );

        // Real find also delivers the first and final updates.
        let mut real_events = Vec::new();
        find_duplicates_with(&jobs, &folder, |p| real_events.push(p)).unwrap();
        assert_eq!(
            real_events.first(),
            Some(&DuplicatesProgress { done: 1, total: 4 })
        );
        assert_eq!(
            real_events.last(),
            Some(&DuplicatesProgress { done: 4, total: 4 })
        );
    }

    #[test]
    fn stop_and_close_waits_for_remove_duplicates() {
        use std::sync::mpsc;
        let (_dest, folder) = make_backup_with_files(&[
            (b"/storage/emulated/0/a.jpg", b"same", 1),
            (b"/storage/emulated/0/b.jpg", b"same", 2),
        ]);
        let jobs = JobState::new();
        let found = find_duplicates_with(&jobs, &folder, |_| {}).unwrap();
        let group = &found.groups[0];
        let choice = Choice {
            group_id: group.id.clone(),
            keep: group.keep.clone(),
            remove: group
                .copies
                .iter()
                .filter(|c| c.id != group.keep)
                .map(|c| c.id.clone())
                .collect(),
        };

        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let worker_jobs = jobs.clone();
        let worker_folder = folder.clone();
        let worker = thread::spawn(move || {
            remove_duplicates_using(
                &worker_jobs,
                &worker_folder,
                &[choice],
                |_path, _choices, stopped| {
                    let _ = started_tx.send(());
                    release_rx.recv().unwrap();
                    Ok::<Removed, ()>(Removed {
                        count: 1,
                        bytes_freed: 4,
                        stopped: stopped(),
                        skipped: Vec::new(),
                    })
                },
                || (),
            )
            .unwrap()
        });

        started_rx.recv().unwrap();
        assert_eq!(jobs.close_action(), crate::jobs::CloseAction::Ask);
        let closer_jobs = jobs.clone();
        let closer = thread::spawn(move || {
            closer_jobs.close_and_wait();
        });

        let mut saw_closing = false;
        for _ in 0..100 {
            if matches!(
                jobs.try_start(),
                Err(ref err) if err.code == ErrorCode::Busy && err.message == "Moota is closing."
            ) {
                saw_closing = true;
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert!(saw_closing);
        assert!(!jobs.is_exit_allowed());

        release_tx.send(()).unwrap();
        let removed = worker.join().unwrap();
        closer.join().unwrap();

        assert!(removed.stopped);
        assert_eq!(removed.count, 1);
        assert!(jobs.is_exit_allowed());
        assert!(!jobs.is_running());
    }

    #[test]
    fn duplicate_errors_never_leak_paths_names_or_ids() {
        let (_dest, folder) = make_backup_with_files(&[
            (b"/storage/emulated/0/a.jpg", b"same", 1),
            (b"/storage/emulated/0/b.jpg", b"same", 2),
        ]);
        let jobs = JobState::new();
        let leaked = format!("{folder}/private_photo.jpg id=secret123");

        let find_err = find_duplicates_using(
            &jobs,
            &folder,
            |_, _, _| Err::<Found, _>(leaked.clone()),
            || (),
            |_| {},
        )
        .unwrap_err();
        assert_eq!(find_err.code, ErrorCode::Failed);
        assert!(!find_err.message.contains(&folder));
        assert!(!find_err.message.contains("private_photo"));
        assert!(!find_err.message.contains("secret123"));

        let choice = Choice {
            group_id: "group-secret".into(),
            keep: "keep-secret".into(),
            remove: vec!["remove-secret".into()],
        };
        let remove_err = remove_duplicates_using(
            &jobs,
            &folder,
            &[choice],
            |_, _, _| Err::<Removed, _>(leaked.clone()),
            || (),
        )
        .unwrap_err();
        assert_eq!(remove_err.code, ErrorCode::Failed);
        assert!(!remove_err.message.contains(&folder));
        assert!(!remove_err.message.contains("private_photo"));
        assert!(!remove_err.message.contains("secret123"));
        assert!(!remove_err.message.contains("group-secret"));
    }

    #[test]
    fn awake_hold_covers_duplicates_jobs_and_releases_before_slot() {
        let (_dest, folder) = make_backup_with_files(&[
            (b"/storage/emulated/0/a.jpg", b"same", 1),
            (b"/storage/emulated/0/b.jpg", b"same", 2),
        ]);
        let jobs = JobState::new();
        let find_tracker = AwakeTracker::new(jobs.clone());
        let found = find_duplicates_using(
            &jobs,
            &folder,
            |path, stopped, progress| {
                assert_eq!(find_tracker.held(), 1);
                duplicates::find(path, stopped, progress)
            },
            || find_tracker.hold(),
            |_| {},
        )
        .unwrap();
        assert_eq!(find_tracker.taken(), 1);
        assert_eq!(find_tracker.held(), 0);
        assert!(find_tracker.dropped_while_slot_taken());
        assert!(!jobs.is_running());

        let group = &found.groups[0];
        let choice = Choice {
            group_id: group.id.clone(),
            keep: group.keep.clone(),
            remove: group
                .copies
                .iter()
                .filter(|c| c.id != group.keep)
                .map(|c| c.id.clone())
                .collect(),
        };
        let remove_tracker = AwakeTracker::new(jobs.clone());
        let removed = remove_duplicates_using(
            &jobs,
            &folder,
            &[choice],
            |path, ch, stopped| {
                assert_eq!(remove_tracker.held(), 1);
                duplicates::remove(path, ch, stopped)
            },
            || remove_tracker.hold(),
        )
        .unwrap();
        assert_eq!(removed.count, 1);
        assert_eq!(remove_tracker.taken(), 1);
        assert_eq!(remove_tracker.held(), 0);
        assert!(remove_tracker.dropped_while_slot_taken());
        assert!(!jobs.is_running());
    }

    #[test]
    fn duplicates_types_serialize_with_exact_camel_case_json() {
        assert_eq!(
            serde_json::to_value(DuplicatesProgress { done: 2, total: 5 }).unwrap(),
            serde_json::json!({ "done": 2, "total": 5 })
        );
        assert_eq!(
            serde_json::to_value(Found {
                groups: vec![],
                freeable_bytes: 12,
                changed_files: 3,
            })
            .unwrap(),
            serde_json::json!({
                "groups": [],
                "freeableBytes": 12,
                "changedFiles": 3
            })
        );
        assert_eq!(
            serde_json::to_value(Choice {
                group_id: "g1".into(),
                keep: "k1".into(),
                remove: vec!["r1".into()],
            })
            .unwrap(),
            serde_json::json!({
                "groupId": "g1",
                "keep": "k1",
                "remove": ["r1"]
            })
        );
        assert_eq!(
            serde_json::to_value(Removed {
                count: 1,
                bytes_freed: 99,
                stopped: true,
                skipped: vec![],
            })
            .unwrap(),
            serde_json::json!({
                "count": 1,
                "bytesFreed": 99,
                "stopped": true,
                "skipped": []
            })
        );
    }
}
