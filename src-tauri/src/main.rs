#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod afk;
mod clips;
mod engine;
mod media;
mod microphone;
use clips::Clip;
mod games;
mod i18n;
mod links;
mod logfile;
mod platform;
mod process;
mod resources;
mod settings;
mod trim;
mod updater;

use engine::Engine;
use i18n::{t, tf};
use serde::Serialize;
use serde_json::json;
use settings::Settings;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tauri::{
    image::Image,
    menu::{Menu, MenuItem, PredefinedMenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    webview::PageLoadEvent,
    AppHandle, Emitter, Manager, WindowEvent, Wry,
};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut, ShortcutState};

const TRAY_ID: &str = "main";
const ICON_ACTIVE: &[u8] = include_bytes!("../icons/tray-active.png");
const ICON_IDLE: &[u8] = include_bytes!("../icons/tray-idle.png");
const TOAST_DURATION: Duration = Duration::from_millis(3800);
const TOAST_MARGIN: i32 = 24;
const RECOVER_COOLDOWN: Duration = Duration::from_secs(20);
const PTT_RELEASE_DELAY: Duration = Duration::from_millis(200);
const HOTKEY_DEBOUNCE: Duration = Duration::from_millis(250);

/// The push-to-talk thread reads these values without acquiring a lock.
static MIC_MODE: AtomicU32 = AtomicU32::new(MIC_OFF);
static PTT_VK: AtomicU32 = AtomicU32::new(0);
const MIC_OFF: u32 = 0;
const MIC_PTT: u32 = 1;
const MIC_ALWAYS: u32 = 2;

#[derive(Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Status {
    obs_installed: bool,
    obs_running: bool,
    replay_enabled: bool,
    replay_active: bool,
    afk_paused: bool,
    /// Last buffer clear (Unix ms), or 0 if not running
    buffer_since: u64,
    recording: bool,
    /// Manual recording start (Unix ms), or 0 if not running
    recording_since: u64,
    error: Option<String>,
    mic_warning: Option<microphone::Warning>,
    encoder: String,
    buffer_seconds: u32,
}

#[derive(Clone, Copy)]
enum Action {
    Save,
    Record,
    Replay,
    OpenFolder,
    Gallery,
}

struct AppState {
    settings: Mutex<Settings>,
    playback: media::Playback,
    operations: Mutex<()>,
    installing: AtomicBool,
    save_in_progress: AtomicBool,
    trim_in_progress: AtomicBool,
    hotkeys_suspended: AtomicBool,
    hotkey_generation: AtomicU64,
    selected_folders: Mutex<HashSet<PathBuf>>,
    status: Mutex<Status>,
    shortcuts: Mutex<Vec<(Shortcut, Action)>>,
    /// Prevent native and polling hotkey events from executing the same keypress twice.
    last_shortcut: Mutex<[Option<Instant>; 5]>,
    /// State-dependent tray menu items: (recording, replay)
    tray_items: Mutex<Option<(MenuItem<Wry>, MenuItem<Wry>)>>,
    tray_labels: Mutex<Vec<(MenuItem<Wry>, &'static str)>>,
    engine: Mutex<Option<Engine>>,
    engine_error: Mutex<Option<String>>,
    mic_warning: Mutex<microphone::WarningTracker>,
    mic_settings_dirty: AtomicBool,
    /// Folder for the foreground application when saving was requested (the save completes later).
    pending_folder: Mutex<Option<String>>,
    /// Manual recordings awaiting finalization, grouped when stopping was requested.
    pending_recording_folders: Mutex<HashMap<PathBuf, String>>,
    last_recover: Mutex<Option<Instant>>,
    quitting: AtomicBool,
    toast_generation: AtomicU64,
}

fn state(app: &AppHandle) -> tauri::State<'_, AppState> {
    app.state::<AppState>()
}

fn current_settings(app: &AppHandle) -> Settings {
    state(app).settings.lock().unwrap().clone()
}

/// "Alt+KeyZ" -> "Alt+Z", "Ctrl+Digit1" -> "Ctrl+1"
fn pretty_hotkey(hotkey: &str) -> String {
    hotkey
        .split('+')
        .map(|part| part.strip_prefix("Key").or_else(|| part.strip_prefix("Digit")).unwrap_or(part))
        .collect::<Vec<_>>()
        .join("+")
}

// ---------- Recording engine ----------

fn engine_config(s: &Settings) -> engine::Config {
    let monitor = if s.capture_mode == "monitor" {
        platform::selected_monitor(&s.monitor_id)
    } else {
        platform::primary_monitor()
    };
    let base = monitor.as_ref().map_or((1920, 1080), |m| (m.width, m.height));
    let output = if s.resolution == "native" {
        base
    } else {
        settings::parse_resolution(&s.resolution).unwrap_or((1920, 1080))
    };
    // Without ffmpeg (e.g. a damaged installation), use the memory buffer so saving still works
    let disk = s.buffer_storage == "disk";
    if disk && !engine::disk_buffer_available() {
        logfile::write("Disk buffer configured, but ffmpeg is missing: using memory buffer");
    }
    engine::Config {
        output_dir: s.output_dir.clone(),
        buffer_seconds: s.buffer_seconds,
        buffer_dir: (disk && engine::disk_buffer_available()).then(|| s.buffer_dir.clone()),
        base,
        output,
        fps: s.fps,
        bitrate_kbps: s.bitrate_mbps * 1000,
        hevc: s.codec == "hevc",
        capture_mode: s.capture_mode.clone(),
        capture_desktop: s.capture_desktop,
        monitor_id: monitor.map(|m| m.device_id).unwrap_or_default(),
        mic_device: microphone::preferred_device(s).unwrap_or("default").to_string(),
        mic_enabled: s.mic_mode != "off",
    }
}

fn apply_mic_settings(s: &Settings) {
    let mode = match s.mic_mode.as_str() {
        "always" => MIC_ALWAYS,
        "ptt" => MIC_PTT,
        _ => MIC_OFF,
    };
    PTT_VK.store(s.mic_ptt_vk, Ordering::SeqCst);
    MIC_MODE.store(mode, Ordering::SeqCst);
    engine::set_mic_muted(mode != MIC_ALWAYS);
    engine::set_mic_volume(s.mic_volume);
}

/// Check identity before allowing OBS to open a microphone. A missing input never follows defaults.
fn sync_engine_microphone(engine: &mut Engine, settings: &mut Settings) -> Result<bool, String> {
    if settings.mic_mode == "off" {
        engine.set_mic_enabled(false)?;
        engine.reconcile_mic(None)?;
        return Ok(true);
    }
    let result = (|| {
        let devices = engine.available_mics()?;
        let default_id = if microphone::preferred_device(settings).is_none() {
            platform::default_mic_id()
        } else {
            None
        };
        // Only consulted when the remembered endpoint is not available, to tell "unplugged" from "deleted".
        let endpoints = microphone::preferred_device(settings)
            .filter(|target| !devices.iter().any(|(id, _)| id == target))
            .and_then(|_| platform::mic_endpoints());
        let previous = settings.last_mic_device.clone();
        let device = microphone::reconcile_selection(settings, &devices, default_id.as_deref(), endpoints.as_deref());
        if !previous.is_empty() && device.is_some() && settings.last_mic_device != previous {
            logfile::write(&format!(
                "Microphone endpoint replaced by Windows: {previous} -> {} ({})",
                settings.last_mic_device, settings.last_mic_name
            ));
        }
        engine.reconcile_mic(device.as_deref())?;
        engine.set_mic_enabled(true)?;
        Ok(device.is_some())
    })();
    if result.is_err() {
        // Keep video and desktop audio running while microphone discovery or creation is retried.
        let _ = engine.reconcile_mic(None);
    }
    result
}

/// Called with the operations lock held, including while replay is paused and the window is hidden.
fn sync_microphone(app: &AppHandle) {
    let st = state(app);
    if st.quitting.load(Ordering::SeqCst) || st.installing.load(Ordering::SeqCst) {
        return;
    }
    let mut settings = current_settings(app);
    let result = {
        let mut slot = st.engine.lock().unwrap();
        let Some(engine) = slot.as_mut() else { return };
        sync_engine_microphone(engine, &mut settings)
    };
    let changed = {
        let mut current = st.settings.lock().unwrap();
        let changed = current.mic_device != settings.mic_device
            || current.last_mic_device != settings.last_mic_device
            || current.last_mic_name != settings.last_mic_name
            || current.last_mic_fingerprint != settings.last_mic_fingerprint;
        if changed {
            current.mic_device.clone_from(&settings.mic_device);
            current.last_mic_device.clone_from(&settings.last_mic_device);
            current.last_mic_name.clone_from(&settings.last_mic_name);
            current.last_mic_fingerprint.clone_from(&settings.last_mic_fingerprint);
            st.mic_settings_dirty.store(true, Ordering::SeqCst);
        }
        // A recovered input re-arms its warning for the next outage.
        if result == Ok(true) && !current.dismissed_mic_warning.is_empty() {
            current.dismissed_mic_warning.clear();
            st.mic_settings_dirty.store(true, Ordering::SeqCst);
        }
        if st.mic_settings_dirty.load(Ordering::SeqCst) {
            match settings::save(&current) {
                Ok(()) => st.mic_settings_dirty.store(false, Ordering::SeqCst),
                Err(error) if changed => logfile::write(&format!("Cannot remember microphone: {error}")),
                Err(_) => (),
            }
        }
        changed
    };
    if changed {
        let _ = app.emit("settings-changed", &settings);
    }
    let reason = match &result {
        Ok(true) => None,
        Ok(false) => Some("missing"),
        Err(_) => Some("unavailable"),
    };
    let device = microphone::preferred_device(&settings).unwrap_or("default");
    let name = if settings.last_mic_device == device && !settings.last_mic_name.is_empty() {
        settings.last_mic_name.clone()
    } else if device == "default" {
        t("microphone.defaultName")
    } else {
        device.to_string()
    };
    let new_warning = st.mic_warning.lock().unwrap().update(device, &name, reason);
    if new_warning {
        logfile::write(&format!("Microphone unavailable: {device} ({name}); {result:?}"));
        if mic_warning_dismissed(app, device) {
            return;
        }
        // A persisted status warning survives frontend startup and does not depend on toast preferences.
        if let Some(window) = app.get_webview_window("main") {
            let _ = window.show();
            let _ = window.unminimize();
            let _ = window.set_focus();
        }
    }
}

fn mic_warning_dismissed(app: &AppHandle, device: &str) -> bool {
    let st = state(app);
    let dismissed = &st.settings.lock().unwrap().dismissed_mic_warning;
    !dismissed.is_empty() && dismissed == device
}

/// The current outage, unless the user already dismissed it for this input (also across restarts).
fn visible_mic_warning(app: &AppHandle) -> Option<microphone::Warning> {
    let st = state(app);
    let tracker = st.mic_warning.lock().unwrap();
    let warning = tracker.warning()?.clone();
    (!mic_warning_dismissed(app, tracker.device_key())).then_some(warning)
}

/// Persist a settings change made outside the settings form and tell open forms about it.
fn store_mic_settings(app: &AppHandle, change: impl FnOnce(&mut Settings)) -> Result<(), String> {
    let st = state(app);
    let updated = {
        let mut current = st.settings.lock().unwrap();
        let mut next = current.clone();
        change(&mut next);
        settings::save(&next).map_err(|error| tf("error.settingsSave", &[("error", &error)]))?;
        *current = next.clone();
        st.mic_settings_dirty.store(false, Ordering::SeqCst);
        next
    };
    let _ = app.emit("settings-changed", &updated);
    Ok(())
}

/// Keep this outage silent until the input recovers; a different input's outage still warns.
#[tauri::command]
async fn dismiss_mic_warning(app: AppHandle, id: u64) -> Result<(), String> {
    let handle = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let device = {
            let st = state(&handle);
            let tracker = st.mic_warning.lock().unwrap();
            match tracker.warning() {
                Some(warning) if warning.id == id => tracker.device_key().to_owned(),
                _ => return Ok(()),
            }
        };
        store_mic_settings(&handle, |s| s.dismissed_mic_warning = device)
    })
    .await
    .map_err(|e| e.to_string())??;
    refresh_status(&app);
    Ok(())
}

/// Push-to-talk: the microphone is audible only while the key is held and briefly afterward.
fn start_mic_thread(app: AppHandle) {
    std::thread::spawn(move || {
        let mut last_pressed = Instant::now() - PTT_RELEASE_DELAY;
        while !state(&app).quitting.load(Ordering::SeqCst) {
            let muted = match MIC_MODE.load(Ordering::SeqCst) {
                MIC_ALWAYS => false,
                MIC_PTT => {
                    if platform::key_down(PTT_VK.load(Ordering::SeqCst)) {
                        last_pressed = Instant::now();
                    }
                    last_pressed.elapsed() > PTT_RELEASE_DELAY
                }
                _ => true,
            };
            engine::set_mic_muted(muted);
            std::thread::sleep(Duration::from_millis(if MIC_MODE.load(Ordering::SeqCst) == MIC_PTT {
                15
            } else {
                200
            }));
        }
    });
}

fn start_engine(app: &AppHandle) {
    let app_state = state(app);
    let operation = app_state.operations.lock().unwrap();
    if app_state.quitting.load(Ordering::SeqCst) {
        return;
    }
    let handle = app.clone();
    engine::set_event_handler(move |event| on_engine_event(&handle, event));
    let settings = current_settings(app);
    let result = Engine::start(&engine_config(&settings), settings.replay_enabled);
    let st = state(app);
    match result {
        Ok(engine) => {
            *st.engine.lock().unwrap() = Some(engine);
            *st.engine_error.lock().unwrap() = None;
        }
        Err(e) => {
            logfile::write(&format!("Recording engine failed to start: {e}"));
            *st.engine_error.lock().unwrap() = Some(e.clone());
            show_toast(app, "error", &t("toast.captureNotStarted"), &e);
        }
    }
    drop(operation);
    refresh_status(app);
}

fn on_engine_event(app: &AppHandle, event: engine::Event) {
    match event {
        engine::Event::Saved(Some(path)) => {
            let app = app.clone();
            std::thread::spawn(move || {
                clear_buffer(&app);
                finish_save(&app, PathBuf::from(path));
            });
        }
        // Arrives while the engine is locked, so handle it on a separate thread
        engine::Event::Recorded(path) => {
            // Consume the snapshot before stop_recording returns; audio cleanup can fail
            // even when the video has already been finalized successfully.
            let path = PathBuf::from(path);
            let folder = state(app).pending_recording_folders.lock().unwrap().remove(&path);
            let folder = folder.or_else(|| {
                let settings = current_settings(app);
                (settings.capture_mode == "monitor").then(|| capture_folder(&settings, platform::foreground_window()))
            });
            let app = app.clone();
            std::thread::spawn(move || finish_recording(&app, path, folder));
        }
        engine::Event::RecordingFailed(code) => {
            logfile::write(&format!("Recording stopped due to an error, code: {code}"));
            show_toast(
                app,
                "error",
                &t("toast.recordingStopped"),
                &tf("toast.errorCode", &[("code", &code)]),
            );
        }
        engine::Event::Saved(None) => {
            state(app).save_in_progress.store(false, Ordering::SeqCst);
            show_toast(app, "error", &t("toast.saveFailed"), &t("toast.savedClipMissing"));
        }
        engine::Event::SaveFailed(e) => {
            state(app).save_in_progress.store(false, Ordering::SeqCst);
            logfile::write(&format!("Save failed: {e}"));
            show_toast(app, "error", &t("toast.saveFailed"), &e);
        }
        engine::Event::Stopped(code) if code != 0 => {
            logfile::write(&format!("Capture stopped, code: {code}"));
            show_toast(app, "error", &t("toast.captureStopped"), &t("status.restarting"));
        }
        engine::Event::Stopped(_) => {}
    }
}

/// Clear the buffer after saving so the next clip does not repeat the footage just saved.
fn clear_buffer(app: &AppHandle) {
    let st = state(app);
    let operation = st.operations.lock().unwrap();
    if let Some(engine) = state(app).engine.lock().unwrap().as_mut() {
        if let Err(e) = engine.clear_replay() {
            logfile::write(&format!("Cannot clear the buffer: {e}"));
        }
    }
    drop(operation);
    refresh_status(app);
}

fn capture_folder(s: &Settings, window: Option<platform::WindowInfo>) -> String {
    if s.capture_mode == "monitor" {
        games::application_folder_for(window)
    } else {
        games::folder_for(window)
    }
}

/// A ShadowPlay-style filename that does not yet exist in the application folder.
fn clip_path(app: &AppHandle, folder: &str, ext: &str) -> PathBuf {
    let dir = PathBuf::from(current_settings(app).output_dir).join(folder);
    let _ = std::fs::create_dir_all(&dir);
    let base = format!("{folder} {}", platform::local_time("%Y.%m.%d - %H.%M.%S"));
    let mut target = dir.join(format!("{base}.{ext}"));
    let mut n = 2;
    while target.exists() {
        target = dir.join(format!("{base} ({n}).{ext}"));
        n += 1;
    }
    target
}

/// Move the saved clip into the application folder with a ShadowPlay-style name.
fn finish_save(app: &AppHandle, src: PathBuf) {
    let folder = state(app)
        .pending_folder
        .lock()
        .unwrap()
        .take()
        .unwrap_or_else(|| capture_folder(&current_settings(app), platform::foreground_window()));
    let (final_path, note) = move_saved_clip(app, src, &folder);
    logfile::write(&format!("Clip saved: {}", final_path.display()));
    announce_clip(app, &final_path, &folder, &t("toast.clipSaved"), note);
    state(app).save_in_progress.store(false, Ordering::SeqCst);
}

fn move_saved_clip(app: &AppHandle, src: PathBuf, folder: &str) -> (PathBuf, Option<String>) {
    let ext = src.extension().and_then(|e| e.to_str()).unwrap_or("mp4").to_string();
    let target = clip_path(app, folder, &ext);

    // The muxer has just finalized the file; wait briefly if it still holds the file open
    let mut moved = false;
    for _ in 0..40 {
        if std::fs::rename(&src, &target).is_ok() {
            moved = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    let final_path = if moved { target } else { src };
    (final_path, (!moved).then(|| t("toast.moveFailed")))
}

fn finish_recording(app: &AppHandle, path: PathBuf, requested_folder: Option<String>) {
    let (path, folder, note) = if let Some(folder) = requested_folder {
        let (path, note) = move_saved_clip(app, path, &folder);
        (path, folder, note)
    } else {
        let folder = path
            .parent()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        (path, folder, None)
    };
    announce_clip(app, &path, &folder, &t("toast.recordingSaved"), note);
    refresh_status(app);
}

/// Remember this as the latest clip, refresh the gallery, and show a notification.
fn announce_clip(app: &AppHandle, path: &Path, folder: &str, title: &str, note: Option<String>) {
    let st = state(app);
    let operation = st.operations.lock().unwrap();
    let open_hotkey = {
        let mut s = st.settings.lock().unwrap();
        s.last_clip = Some(path.to_string_lossy().into_owned());
        let _ = settings::save(&s);
        pretty_hotkey(&s.hotkey_open_folder)
    };
    drop(operation);
    let _ = app.emit("clip-saved", json!({ "path": path.to_string_lossy(), "game": folder }));
    let detail = match note {
        Some(note) => format!("{folder} · {note}"),
        None if open_hotkey.is_empty() => folder.to_string(),
        None => format!("{folder} · {}", tf("toast.openFolderHint", &[("hotkey", &open_hotkey)])),
    };
    show_toast(app, "ok", title, &detail);
}

fn remember_recording_folder(app: &AppHandle, engine: &Engine, window: Option<platform::WindowInfo>) -> Option<PathBuf> {
    let settings = current_settings(app);
    if settings.capture_mode != "monitor" {
        return None;
    }
    let path = PathBuf::from(engine.recording_path()?);
    state(app)
        .pending_recording_folders
        .lock()
        .unwrap()
        .insert(path.clone(), capture_folder(&settings, window));
    Some(path)
}

/// Called with the operations lock held, so AFK transitions cannot race saves or settings changes.
fn sync_afk(app: &AppHandle) {
    let st = state(app);
    if st.save_in_progress.load(Ordering::SeqCst)
        || st.installing.load(Ordering::SeqCst)
        || st.quitting.load(Ordering::SeqCst)
    {
        return;
    }
    let timeout = st.settings.lock().unwrap().afk_timeout_seconds;
    let idle = if timeout == 0 { None } else { platform::idle_seconds() };
    let mut slot = st.engine.lock().unwrap();
    let Some(engine) = slot.as_mut() else { return };
    if engine.saving() {
        return;
    }
    let paused = afk::should_pause(timeout, idle, engine.afk_paused());
    if paused == engine.afk_paused() {
        return;
    }
    let result = engine.set_afk_paused(paused);
    drop(slot);
    match result {
        Ok(()) => {
            logfile::write(if paused { "Replay paused: user is AFK" } else { "AFK replay pause ended" });
            if !paused {
                *st.engine_error.lock().unwrap() = None;
            }
        }
        Err(error) => {
            logfile::write(&format!("AFK replay transition failed: {error}"));
            *st.engine_error.lock().unwrap() = Some(error.clone());
            show_toast(app, "error", &t("toast.recordFailed"), &error);
        }
    }
}

fn refresh_status(app: &AppHandle) {
    let st = state(app);
    let Ok(_operation) = st.operations.try_lock() else { return };
    sync_microphone(app);
    sync_afk(app);
    if let Some(engine) = st.engine.lock().unwrap().as_mut() {
        if let Err(error) = engine.check_resources() {
            *st.engine_error.lock().unwrap() = Some(error);
        }
    }
    let snapshot = || {
        st.engine.lock().unwrap().as_ref().map(|e| {
            (
                e.replay_enabled(),
                e.replay_active(),
                e.buffer_since(),
                e.recording_active(),
                e.recording_since(),
                e.afk_paused(),
            )
        })
    };
    let mut snap = snapshot();

    // Recover unexpected stops only; manual and AFK pauses must stay stopped.
    let recover = st.settings.lock().unwrap().keep_obs_running;
    if snap.is_some_and(|(enabled, active, _, _, _, paused)| enabled && !active && !paused)
        && recover
        && !st.quitting.load(Ordering::SeqCst)
        && !st.installing.load(Ordering::SeqCst)
    {
        let mut last = st.last_recover.lock().unwrap();
        if last.is_none_or(|t| t.elapsed() > RECOVER_COOLDOWN) {
            *last = Some(Instant::now());
            drop(last);
            if let Some(engine) = st.engine.lock().unwrap().as_mut() {
                if let Err(e) = engine.restart() {
                    logfile::write(&format!("Restart failed: {e}"));
                    *st.engine_error.lock().unwrap() = Some(e);
                } else {
                    *st.engine_error.lock().unwrap() = None;
                }
            }
            snap = snapshot();
        }
    }

    let (replay_enabled, replay_active, buffer_since, recording, recording_since, afk_paused) = snap.unwrap_or_default();
    let (encoder, buffer_seconds) = st
        .engine
        .lock()
        .unwrap()
        .as_ref()
        .map(|e| (e.encoder_name().to_string(), e.effective_buffer_seconds()))
        .unwrap_or_default();
    let status = Status {
        obs_installed: engine::engine_available(),
        obs_running: snap.is_some(),
        replay_enabled,
        replay_active,
        afk_paused,
        buffer_since,
        recording,
        recording_since,
        error: st.engine_error.lock().unwrap().clone(),
        mic_warning: visible_mic_warning(app),
        encoder,
        buffer_seconds,
    };
    let mut current = st.status.lock().unwrap();
    if *current != status {
        *current = status.clone();
        drop(current);
        update_tray(app, &status);
        let _ = app.emit("status", &status);
    }
}

fn start_status_thread(app: AppHandle) {
    std::thread::spawn(move || {
        let mut last_status = Instant::now() - Duration::from_secs(2);
        while !state(&app).quitting.load(Ordering::SeqCst) {
            if let Ok(mut slot) = state(&app).engine.try_lock() {
                if let Some(engine) = slot.as_mut() {
                    engine.sync_capture_target();
                }
            }
            if last_status.elapsed() >= Duration::from_secs(2) {
                refresh_status(&app);
                last_status = Instant::now();
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    });
}

// ---------- Actions ----------

fn request_save(app: &AppHandle) -> Result<(), String> {
    let window = platform::foreground_window();
    let st = state(app);
    let _operation = st.operations.lock().unwrap();
    if st.installing.load(Ordering::SeqCst) || st.quitting.load(Ordering::SeqCst) {
        return Err(t("update.busy"));
    }
    if st.save_in_progress.swap(true, Ordering::SeqCst) {
        let busy = t("engine.saveBusy");
        logfile::write(&format!("Save failed: {busy}"));
        show_toast(app, "error", &t("toast.saveFailed"), &busy);
        return Err(busy);
    }
    let status = st.status.lock().unwrap().clone();
    let result = if !status.obs_installed {
        Err(t("error.engineMissing"))
    } else {
        let folder = capture_folder(&current_settings(app), window);
        *st.pending_folder.lock().unwrap() = Some(folder.clone());
        match st.engine.lock().unwrap().as_mut() {
            Some(engine) => engine.save().map(|()| folder),
            None => Err(t("error.engineNotRunning")),
        }
    };
    if result.is_err() {
        st.save_in_progress.store(false, Ordering::SeqCst);
        st.pending_folder.lock().unwrap().take();
    }
    match &result {
        Ok(folder) => show_toast(app, "pending", &t("toast.clipSaving"), folder),
        Err(e) => {
            logfile::write(&format!("Save failed: {e}"));
            show_toast(app, "error", &t("toast.saveFailed"), e);
        }
    }
    result.map(|_| ())
}

/// Start or stop manual recording (stopping waits for file finalization, so it runs off the main thread).
fn toggle_recording(app: &AppHandle, window: Option<platform::WindowInfo>) {
    let st = state(app);
    let operation = st.operations.lock().unwrap();
    if st.installing.load(Ordering::SeqCst) || st.quitting.load(Ordering::SeqCst) {
        return;
    }
    let result = {
        let mut engine = st.engine.lock().unwrap();
        match engine.as_mut() {
            None => Err(t("error.engineNotRunning")),
            Some(e) if e.recording_active() => {
                let path = remember_recording_folder(app, e, window);
                // Stopping waits for file finalization, so signal that saving has started first
                show_toast(app, "pending", &t("toast.recordingSaving"), "");
                let result = e.stop_recording().map(|()| None);
                if result.is_err() {
                    if let Some(path) = path {
                        st.pending_recording_folders.lock().unwrap().remove(&path);
                    }
                }
                result
            }
            Some(e) => {
                let folder = capture_folder(&current_settings(app), window);
                let path = clip_path(app, &folder, "mp4");
                e.start_recording(&path).map(|()| Some(folder))
            }
        }
    };
    match result {
        Ok(Some(folder)) => {
            let hotkey = pretty_hotkey(&current_settings(app).hotkey_record);
            let detail = if hotkey.is_empty() {
                folder
            } else {
                format!("{folder} · {}", tf("toast.stopHint", &[("hotkey", &hotkey)]))
            };
            show_toast(app, "ok", &t("toast.recordingStarted"), &detail);
        }
        Ok(None) => {}
        Err(e) => {
            logfile::write(&format!("Recording failed: {e}"));
            show_toast(app, "error", &t("toast.recordFailed"), &e);
        }
    }
    drop(operation);
    refresh_status(app);
}

/// Remember the choice and apply it on the next launch.
fn set_replay(app: &AppHandle, enabled: bool) -> Result<(), String> {
    change_replay(app, Some(enabled))
}

/// Resolve toggles under the operations lock, including partial engine changes after an error.
fn change_replay(app: &AppHandle, enabled: Option<bool>) -> Result<(), String> {
    let st = state(app);
    let operation = st.operations.lock().unwrap();
    let mut engine = st.engine.lock().unwrap();
    let enabled = enabled.unwrap_or_else(|| {
        !engine.as_ref().map_or_else(|| st.settings.lock().unwrap().replay_enabled, Engine::replay_enabled)
    });
    let result = if st.save_in_progress.load(Ordering::SeqCst) {
        Err(t("engine.saveBusy"))
    } else if st.installing.load(Ordering::SeqCst) || st.quitting.load(Ordering::SeqCst) {
        Err(t("update.busy"))
    } else {
        match engine.as_mut() {
            Some(engine) => engine.set_replay_enabled(enabled),
            None => Err(t("error.engineNotRunning")),
        }
    };
    drop(engine);
    if result.is_ok() {
        let mut s = st.settings.lock().unwrap();
        s.replay_enabled = enabled;
        if let Err(e) = settings::save(&s) {
            logfile::write(&format!("Cannot save replay state: {e}"));
        }
    }
    logfile::write(&format!(
        "Replay {}{}",
        if enabled { "started" } else { "stopped" },
        result.as_ref().err().map_or(String::new(), |e| format!(" – error: {e}"))
    ));
    match &result {
        Ok(()) => show_toast(app, "ok", &t(if enabled { "toast.replayEnabled" } else { "toast.replayDisabled" }), ""),
        Err(error) => show_toast(app, "error", &t("toast.replayFailed"), error),
    }
    drop(operation);
    refresh_status(app);
    result
}

fn open_last_folder(app: &AppHandle) {
    let s = current_settings(app);
    match s.last_clip.filter(|p| Path::new(p).exists()) {
        Some(clip) => platform::reveal(&clip),
        None => platform::open_path(&s.output_dir),
    }
}

fn show_main(app: &AppHandle, view: &str) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
    let _ = app.emit("open-view", view);
}

fn run_action(app: &AppHandle, action: Action) {
    logfile::write(match action {
        Action::Save => "Action: save",
        Action::Record => "Action: record",
        Action::Replay => "Action: replay",
        Action::OpenFolder => "Action: open folder",
        Action::Gallery => "Action: gallery",
    });
    match action {
        Action::Save => {
            let _ = request_save(app);
        }
        Action::Record => {
            let window = platform::foreground_window();
            let app = app.clone();
            std::thread::spawn(move || toggle_recording(&app, window));
        }
        Action::Replay => {
            let app = app.clone();
            std::thread::spawn(move || {
                let _ = change_replay(&app, None);
            });
        }
        Action::OpenFolder => open_last_folder(app),
        Action::Gallery => show_main(app, "gallery"),
    }
}

fn run_shortcut_action(app: &AppHandle, action: Action) -> bool {
    let index = match action {
        Action::Save => 0,
        Action::Record => 1,
        Action::OpenFolder => 2,
        Action::Gallery => 3,
        Action::Replay => 4,
    };
    let st = state(app);
    let mut last = st.last_shortcut.lock().unwrap();
    if last[index].is_some_and(|at| at.elapsed() < HOTKEY_DEBOUNCE) {
        return false;
    }
    last[index] = Some(Instant::now());
    drop(last);
    run_action(app, action);
    true
}

/// Some games (e.g. League of Legends) swallow WM_HOTKEY events while focused.
/// On Windows, also poll physical key states; edge detection and debouncing
/// prevent duplicate actions if the native event arrives as well.
#[cfg(windows)]
fn start_hotkey_fallback(app: AppHandle) {
    std::thread::spawn(move || {
        let mut down = HashSet::new();
        while !state(&app).quitting.load(Ordering::SeqCst) {
            let shortcuts = state(&app).shortcuts.lock().unwrap().clone();
            down.retain(|shortcut| shortcuts.iter().any(|(candidate, _)| candidate == shortcut));
            for (shortcut, action) in shortcuts {
                if platform::shortcut_down(&shortcut) {
                    if down.insert(shortcut) && run_shortcut_action(&app, action) {
                        logfile::write(&format!(
                            "Hotkey polling fallback: {}",
                            pretty_hotkey(&shortcut.into_string())
                        ));
                    }
                } else {
                    down.remove(&shortcut);
                }
            }
            std::thread::sleep(Duration::from_millis(15));
        }
    });
}

/// Shut down the recording engine (on exit and before installing an update).
fn stop_engine(app: &AppHandle) {
    let st = state(app);
    let _operation = st.operations.lock().unwrap();
    st.quitting.store(true, Ordering::SeqCst);
    let engine = st.engine.lock().unwrap().take();
    if let Some(engine) = engine {
        engine.shutdown();
    }
}

fn quit(app: &AppHandle) {
    stop_engine(app);
    // Let the cancelled export reap its FFmpeg child and remove its temporary file before exiting.
    while state(app).trim_in_progress.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(25));
    }
    app.exit(0);
}

// ---------- Notification ----------

fn show_toast(app: &AppHandle, kind: &str, title: &str, detail: &str) {
    let st = state(app);
    let (show, sound) = {
        let s = st.settings.lock().unwrap();
        (s.show_notification || kind == "error", s.notification_sound)
    };
    // Play a sound only for the final result, not while a save is in progress
    if sound && kind != "pending" {
        platform::beep(kind == "error");
    }
    if !show {
        return;
    }
    let Some(window) = app.get_webview_window("toast") else { return };
    let generation = st.toast_generation.fetch_add(1, Ordering::SeqCst) + 1;

    platform::show_overlay(&window, TOAST_MARGIN);
    let _ = app.emit(
        "toast",
        json!({ "kind": kind, "title": title, "detail": detail, "lang": i18n::lang() }),
    );

    let app = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(TOAST_DURATION);
        if state(&app).toast_generation.load(Ordering::SeqCst) == generation {
            if let Some(window) = app.get_webview_window("toast") {
                platform::hide_overlay(&window);
            }
        }
    });
}

// ---------- Hotkeys, autostart ----------

fn parse_hotkeys(s: &Settings) -> Result<Vec<(Shortcut, Action)>, String> {
    let mut list: Vec<(Shortcut, Action)> = Vec::new();
    for (text, action, label) in [
        (&s.hotkey_save, Action::Save, "action.save"),
        (&s.hotkey_record, Action::Record, "action.record"),
        (&s.hotkey_replay, Action::Replay, "action.replay"),
        (&s.hotkey_open_folder, Action::OpenFolder, "action.openFolder"),
        (&s.hotkey_gallery, Action::Gallery, "action.gallery"),
    ] {
        if text.trim().is_empty() {
            continue;
        }
        let shortcut: Shortcut = text
            .parse()
            .map_err(|_| tf("error.hotkeyInvalid", &[("action", &t(label)), ("hotkey", &pretty_hotkey(text))]))?;
        if list.iter().any(|(other, _)| *other == shortcut) {
            return Err(tf("error.hotkeyDuplicate", &[("hotkey", &pretty_hotkey(text))]));
        }
        list.push((shortcut, action));
    }
    Ok(list)
}

#[cfg(test)]
mod hotkey_tests {
    use super::*;

    #[test]
    fn replay_hotkey_can_be_unbound_or_custom() {
        for hotkey in ["", "   "] {
            let settings = Settings { hotkey_replay: hotkey.into(), ..Settings::default() };
            let shortcuts = parse_hotkeys(&settings).unwrap();
            assert_eq!(shortcuts.len(), 4);
            assert!(!shortcuts.iter().any(|(_, action)| matches!(action, Action::Replay)));
        }

        let settings = Settings { hotkey_replay: "Ctrl+Shift+F12".into(), ..Settings::default() };
        let shortcuts = parse_hotkeys(&settings).unwrap();
        assert_eq!(shortcuts.len(), 5);
        let expected: Shortcut = settings.hotkey_replay.parse().unwrap();
        assert!(shortcuts.iter().any(|(shortcut, action)| *shortcut == expected && matches!(action, Action::Replay)));
    }

    #[test]
    fn replay_hotkey_rejects_invalid_and_duplicate_bindings() {
        let defaults = Settings::default();
        for hotkey in [
            &defaults.hotkey_save,
            &defaults.hotkey_record,
            &defaults.hotkey_open_folder,
            &defaults.hotkey_gallery,
        ] {
            let settings = Settings { hotkey_replay: hotkey.clone(), ..defaults.clone() };
            assert!(parse_hotkeys(&settings).is_err());
        }
        let invalid = Settings { hotkey_replay: "Alt+NotAKey".into(), ..defaults };
        assert!(parse_hotkeys(&invalid).is_err());
    }
}

/// Register hotkeys; skip and report any already claimed by another program.
fn register_hotkeys(app: &AppHandle, s: &Settings) -> Result<(), String> {
    let list = parse_hotkeys(s)?;
    let gs = app.global_shortcut();
    let _ = gs.unregister_all();
    let mut failed = Vec::new();
    for (shortcut, _) in &list {
        if gs.register(*shortcut).is_err() {
            failed.push(shortcut.into_string());
        }
    }
    *state(app).shortcuts.lock().unwrap() = list;
    logfile::write(&format!(
        "Hotkeys: save={} record={} replay={} folder={} gallery={}{}",
        pretty_hotkey(&s.hotkey_save),
        pretty_hotkey(&s.hotkey_record),
        pretty_hotkey(&s.hotkey_replay),
        pretty_hotkey(&s.hotkey_open_folder),
        pretty_hotkey(&s.hotkey_gallery),
        if failed.is_empty() {
            String::new()
        } else {
            format!(" | FAILED: {}", failed.join(", "))
        }
    ));
    if failed.is_empty() {
        Ok(())
    } else {
        let hotkeys = failed.iter().map(|h| pretty_hotkey(h)).collect::<Vec<_>>().join(", ");
        Err(tf("error.hotkeyTaken", &[("hotkeys", &hotkeys)]))
    }
}

// ---------- Tray ----------

fn update_tray(app: &AppHandle, status: &Status) {
    let Some(tray) = app.tray_by_id(TRAY_ID) else { return };
    let s = current_settings(app);
    for (item, key) in state(app).tray_labels.lock().unwrap().iter() {
        let _ = item.set_text(t(key));
    }
    let (icon, tooltip) = if status.recording {
        (ICON_ACTIVE, tf("tray.recording", &[("hotkey", &pretty_hotkey(&s.hotkey_record))]))
    } else if status.replay_active {
        (ICON_ACTIVE, tf("tray.replayActive", &[("hotkey", &pretty_hotkey(&s.hotkey_save))]))
    } else if !status.obs_installed {
        (ICON_IDLE, t("tray.engineMissing"))
    } else if !status.obs_running {
        (ICON_IDLE, t("tray.captureNotStarted"))
    } else if status.afk_paused {
        (ICON_IDLE, t("tray.afkPaused"))
    } else if !status.replay_enabled {
        (ICON_IDLE, t("tray.replayPaused"))
    } else {
        (ICON_IDLE, t("tray.replayStopped"))
    };
    if let Some((record, replay)) = state(app).tray_items.lock().unwrap().as_ref() {
        let _ = record.set_text(t(if status.recording {
            "tray.stopRecording"
        } else {
            "tray.startRecording"
        }));
        let _ = record.set_enabled(status.obs_running);
        let _ = replay.set_text(t(if status.replay_enabled {
            "tray.pauseReplay"
        } else {
            "tray.resumeReplay"
        }));
        let _ = replay.set_enabled(status.obs_running);
    }
    if let Ok(image) = Image::from_bytes(icon) {
        let _ = tray.set_icon(Some(image));
    }
    let _ = tray.set_tooltip(Some(&tooltip));
}

fn build_tray(app: &AppHandle) -> tauri::Result<()> {
    let gallery = MenuItem::with_id(app, "gallery", t("tray.openGallery"), true, None::<&str>)?;
    let save = MenuItem::with_id(app, "save", t("tray.saveNow"), true, None::<&str>)?;
    let record = MenuItem::with_id(app, "record", t("tray.startRecording"), false, None::<&str>)?;
    let replay = MenuItem::with_id(app, "replay", t("tray.pauseReplay"), false, None::<&str>)?;
    let folder = MenuItem::with_id(app, "folder", t("tray.lastClipFolder"), true, None::<&str>)?;
    let settings = MenuItem::with_id(app, "settings", t("tray.settings"), true, None::<&str>)?;
    let quit_item = MenuItem::with_id(app, "quit", t("tray.quit"), true, None::<&str>)?;
    let menu = Menu::with_items(
        app,
        &[
            &gallery,
            &save,
            &record,
            &folder,
            &PredefinedMenuItem::separator(app)?,
            &replay,
            &settings,
            &PredefinedMenuItem::separator(app)?,
            &quit_item,
        ],
    )?;
    TrayIconBuilder::with_id(TRAY_ID)
        .icon(Image::from_bytes(ICON_IDLE)?)
        .tooltip(t("tray.starting"))
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "gallery" => show_main(app, "gallery"),
            "save" => run_action(app, Action::Save),
            "record" => run_action(app, Action::Record),
            "replay" => run_action(app, Action::Replay),
            "folder" => open_last_folder(app),
            "settings" => show_main(app, "settings"),
            "quit" => quit(app),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_main(tray.app_handle(), "gallery");
            }
        })
        .build(app)?;
    *state(app).tray_items.lock().unwrap() = Some((record, replay));
    *state(app).tray_labels.lock().unwrap() = vec![
        (gallery, "tray.openGallery"),
        (save, "tray.saveNow"),
        (folder, "tray.lastClipFolder"),
        (settings, "tray.settings"),
        (quit_item, "tray.quit"),
    ];
    Ok(())
}

// ---------- Frontend commands ----------

/// The save folder or the extra gallery folder that contains the clip.
fn clip_root(app: &AppHandle, path: &str) -> Result<PathBuf, String> {
    clips::root_of(&current_settings(app).gallery_roots(), Path::new(path))
}

/// The UI may access only files inside the gallery's folders.
fn clip_in_gallery(app: &AppHandle, path: &str) -> Result<PathBuf, String> {
    clips::checked_path(&clip_root(app, path)?, Path::new(path))
}

#[tauri::command]
fn start_playback(app: AppHandle, path: String) -> Result<String, String> {
    state(&app).playback.start(&clip_root(&app, &path)?, Path::new(&path))
}

#[tauri::command]
fn resolve_playback(app: AppHandle, token: String, path: String) -> Result<String, String> {
    let path = state(&app).playback.resolve(&clip_root(&app, &path)?, &token, Some(Path::new(&path)))?;
    Ok(path.to_string_lossy().into_owned())
}

#[tauri::command]
fn stop_playback(app: AppHandle, token: String) {
    state(&app).playback.stop(&token);
}

/// Active language code and messages for the UI
#[tauri::command]
fn get_locale() -> serde_json::Value {
    json!({ "lang": i18n::lang(), "messages": i18n::messages() })
}

#[tauri::command]
fn open_project_link(target: String) -> Result<(), String> {
    let url = links::project_url(&target).ok_or_else(|| "Unknown project link".to_string())?;
    platform::open_path(url);
    Ok(())
}

#[tauri::command]
fn get_settings(app: AppHandle) -> Settings {
    current_settings(&app)
}

#[tauri::command]
fn get_status(app: AppHandle) -> Status {
    state(&app).status.lock().unwrap().clone()
}

#[tauri::command]
async fn list_clips(app: AppHandle) -> Vec<Clip> {
    let roots = current_settings(&app).gallery_roots();
    let recording = state(&app)
        .engine
        .lock()
        .unwrap()
        .as_ref()
        .and_then(|e| e.recording_path().map(PathBuf::from));
    tauri::async_runtime::spawn_blocking(move || clips::list(&roots, recording.as_deref()))
        .await
        .unwrap_or_default()
}

/// Save settings; return a warning if an operation succeeds only partially.
#[tauri::command]
async fn save_settings(app: AppHandle, settings: Settings) -> Result<String, String> {
    let handle = app.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        let st = state(&handle);
        let _operation = st.operations.lock().unwrap();
        if st.installing.load(Ordering::SeqCst) || st.quitting.load(Ordering::SeqCst) {
            return Err(t("update.busy"));
        }
        let old = current_settings(&handle);
        let mut new = settings;
        microphone::prepare_settings(&old, &mut new);
        new.validate()?;
        parse_hotkeys(&new)?;
        let changed = [(&old.output_dir, &new.output_dir), (&old.buffer_dir, &new.buffer_dir)]
            .into_iter()
            .filter_map(|(previous, next)| (previous != next).then_some(next));
        let added = new.gallery_dirs.iter().filter(|dir| !old.gallery_dirs.contains(dir));
        for dir in changed.chain(added) {
            let canonical = Path::new(dir).canonicalize().map_err(|e| e.to_string())?;
            if !st.selected_folders.lock().unwrap().contains(&canonical) {
                return Err(t("validate.pickFolder"));
            }
        }
        new.last_clip = old.last_clip.clone();
        new.replay_enabled = old.replay_enabled;
        let rebuild = old.pipeline_fingerprint() != new.pipeline_fingerprint();
        if rebuild && new.buffer_storage == "disk" && !engine::disk_buffer_available() {
            return Err(t("validate.diskUnavailable"));
        }
        if rebuild && st.save_in_progress.load(Ordering::SeqCst) {
            return Err(t("engine.settingsBusy"));
        }
        let mut slot = st.engine.lock().unwrap();
        if let Some(engine) = slot.as_mut() {
            if rebuild {
                if let Err(error) = engine.apply(&engine_config(&new)) {
                    let _ = sync_engine_microphone(engine, &mut old.clone());
                    return Err(error);
                }
            } else {
                engine.set_desktop_visible(new.capture_desktop);
            }
        } else if rebuild && engine::engine_available() {
            *slot = Some(Engine::start(&engine_config(&new), new.replay_enabled)?);
        }
        apply_mic_settings(&new);
        if let Some(engine) = slot.as_mut() {
            // Missing microphones are a recoverable warning, not a reason to reject settings.
            if let Err(error) = sync_engine_microphone(engine, &mut new) {
                logfile::write(&format!("Microphone settings could not be applied: {error}"));
            }
        }
        if let Err(error) = settings::save(&new) {
            apply_mic_settings(&old);
            if let Some(engine) = slot.as_mut() {
                if rebuild {
                    let _ = engine.apply(&engine_config(&old));
                } else {
                    engine.set_desktop_visible(old.capture_desktop);
                }
                let _ = sync_engine_microphone(engine, &mut old.clone());
            }
            return Err(tf("error.settingsSave", &[("error", &error)]));
        }
        drop(slot);
        *st.settings.lock().unwrap() = new.clone();
        st.mic_settings_dirty.store(false, Ordering::SeqCst);
        *st.engine_error.lock().unwrap() = None;
        i18n::set_language(&new.language);
        apply_mic_settings(&new);
        let mut warnings = Vec::new();
        if let Err(error) = register_hotkeys(&handle, &new) {
            warnings.push(error);
        }
        if old.autostart != new.autostart {
            if let Err(error) = platform::set_autostart(new.autostart) {
                warnings.push(tf("error.autostart", &[("error", &error)]));
            }
        }
        let _ = handle.emit("locale-changed", ());
        let status = st.status.lock().unwrap().clone();
        update_tray(&handle, &status);
        if let Some(toast) = handle.get_webview_window("toast") {
            let _ = toast.set_title(&t("toast.windowTitle"));
        }
        Ok(warnings.join("\n"))
    })
    .await
    .map_err(|e| e.to_string())?;
    refresh_status(&app);
    result
}

#[tauri::command]
fn buffer_budget(seconds: u32, bitrate_mbps: u32) -> resources::BufferBudget {
    resources::memory_budget(seconds.min(1200), bitrate_mbps.clamp(5, 150) * 1000, resources::memory())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Mic {
    id: String,
    name: String,
    is_default: bool,
}

#[tauri::command]
async fn list_mics(app: AppHandle) -> Vec<Mic> {
    tauri::async_runtime::spawn_blocking(move || {
        let default_id = platform::default_mic_id();
        state(&app)
            .engine
            .lock()
            .unwrap()
            .as_ref()
            .map(|e| {
                e.list_mics()
                    .into_iter()
                    .map(|(id, name)| Mic { is_default: default_id.as_deref() == Some(id.as_str()), id, name })
                    .collect()
            })
            .unwrap_or_default()
    })
    .await
    .unwrap_or_default()
}

#[tauri::command]
fn disk_buffer_available() -> bool {
    engine::disk_buffer_available()
}

#[tauri::command]
fn list_monitors() -> Vec<platform::Monitor> {
    platform::monitors()
}

#[tauri::command]
fn save_replay(app: AppHandle) -> Result<(), String> {
    request_save(&app)
}

#[tauri::command]
async fn toggle_record(app: AppHandle) {
    let window = platform::foreground_window();
    let _ = tauri::async_runtime::spawn_blocking(move || toggle_recording(&app, window)).await;
}

#[tauri::command]
async fn set_replay_enabled(app: AppHandle, enabled: bool) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || set_replay(&app, enabled))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
fn open_clip(app: AppHandle, path: String) -> Result<(), String> {
    let clip = clip_in_gallery(&app, &path)?;
    platform::open_path(&clip.to_string_lossy());
    Ok(())
}

#[tauri::command]
fn reveal_clip(app: AppHandle, path: String) -> Result<(), String> {
    let clip = clip_in_gallery(&app, &path)?;
    platform::reveal(&clip.to_string_lossy());
    Ok(())
}

#[tauri::command]
async fn rename_clip(app: AppHandle, path: String, new_stem: String) -> Result<Clip, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let st = state(&app);
        let _operation = st.operations.lock().unwrap();
        let recording = st.engine.lock().unwrap().as_ref().and_then(|e| e.recording_path().map(PathBuf::from));
        let root = clip_root(&app, &path)?;
        let path = Path::new(&path);
        let was_last = current_settings(&app).last_clip.as_deref().map(Path::new) == Some(path);
        let clip = clips::rename(&root, path, &new_stem, recording.as_deref())?;
        if was_last {
            let mut settings = st.settings.lock().unwrap();
            settings.last_clip = Some(clip.path.clone());
            if let Err(error) = settings::save(&settings) {
                logfile::write(&format!("Could not save the renamed last clip path: {error}"));
            }
        }
        Ok(clip)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
fn delete_clip(app: AppHandle, path: String) -> Result<(), String> {
    let entry = clips::checked_entry(&clip_root(&app, &path)?, Path::new(&path))?;
    if !platform::recycle(&entry.path.to_string_lossy()) {
        return Err(t("error.clipDelete"));
    }
    let st = state(&app);
    let mut s = st.settings.lock().unwrap();
    if s.last_clip.as_deref() == Some(path.as_str()) {
        s.last_clip = None;
        let _ = settings::save(&s);
    }
    Ok(())
}

/// Export the selected interval and optionally recycle the exact entry that was playing.
#[tauri::command]
async fn export_clip_range(app: AppHandle, token: String, path: String, start_seconds: f64, end_seconds: f64,
    trash_original: bool) -> Result<trim::Exported, String> {
    let root = clip_root(&app, &path)?;
    let source = state(&app).playback.export_source(&root, &token, Path::new(&path))?;
    tauri::async_runtime::spawn_blocking(move || {
        let st = state(&app);
        let check = || -> Result<PathBuf, String> {
            if st.quitting.load(Ordering::SeqCst) || st.installing.load(Ordering::SeqCst) { return Err(t("update.busy")); }
            if !current_settings(&app).gallery_roots().contains(&root) { return Err(t("error.clipOutsideOutput")); }
            let current = source.location(&root)?;
            let recording = st.engine.lock().unwrap().as_ref().and_then(|engine| engine.recording_path().map(PathBuf::from));
            if let Some(recording) = recording {
                if recording.canonicalize().ok() == current.canonicalize().ok() { return Err(t("error.clipRecording")); }
            }
            Ok(current)
        };
        {
            // Held only to check: an update must not begin between these checks and the flag.
            let _operation = st.operations.lock().unwrap();
            check()?;
            if st.trim_in_progress.swap(true, Ordering::SeqCst) {
                return Err(t("error.clipExportBusy"));
            }
        }
        let _busy = trim::Busy(&st.trim_in_progress);
        let temp = trim::stage(&root, &source, start_seconds, end_seconds, engine::ffmpeg_command, &st.quitting)?;
        let operation = st.operations.lock().unwrap();
        let original = check()?;
        let saved = trim::publish(temp, &root, &original)?;
        let saved_path = saved.path.clone();
        let result = trim::finish(saved, trash_original, || {
            let current = check()?;
            trim::recycle_selected(&source, &root, &current)?;
            let mut s = st.settings.lock().unwrap();
            if s.last_clip.as_deref().is_some_and(|last| Path::new(last) == current || (last == path && !Path::new(last).exists())) {
                s.last_clip = Some(saved_path);
                let _ = settings::save(&s);
            }
            Ok(())
        });
        drop(operation);
        drop(_busy);
        let _ = app.emit("clip-saved", json!({ "path": result.clip.path, "game": result.clip.game }));
        Ok(result)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
fn open_output_folder(app: AppHandle) {
    platform::open_path(&current_settings(&app).output_dir);
}

#[tauri::command]
async fn pick_folder(app: AppHandle) -> Option<String> {
    use tauri_plugin_dialog::DialogExt;
    tauri::async_runtime::spawn_blocking(move || {
        let selected = app.dialog().file().blocking_pick_folder()?.to_string();
        let canonical = Path::new(&selected).canonicalize().ok()?;
        state(&app).selected_folders.lock().unwrap().insert(canonical);
        Some(selected)
    })
    .await
    .ok()
    .flatten()
}

#[tauri::command]
fn is_ptt_key_supported(vk: u32) -> bool {
    settings::is_ptt_key_supported(vk)
}

/// Do not trigger existing hotkeys while capturing a new one.
#[tauri::command]
fn suspend_hotkeys(app: AppHandle) {
    if !app
        .get_webview_window("main")
        .is_some_and(|window| window.is_focused().unwrap_or(false))
    {
        return;
    }
    state(&app).hotkeys_suspended.store(true, Ordering::SeqCst);
    let _ = app.global_shortcut().unregister_all();
    state(&app).shortcuts.lock().unwrap().clear();
    let generation = state(&app).hotkey_generation.fetch_add(1, Ordering::SeqCst) + 1;
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(35));
        if state(&app).hotkey_generation.load(Ordering::SeqCst) == generation {
            resume_hotkeys(app);
        }
    });
}

#[tauri::command]
fn resume_hotkeys(app: AppHandle) {
    state(&app).hotkey_generation.fetch_add(1, Ordering::SeqCst);
    if state(&app).hotkeys_suspended.swap(false, Ordering::SeqCst) {
        let _ = register_hotkeys(&app, &current_settings(&app));
    }
}

#[tauri::command]
fn get_update_state(app: AppHandle) -> updater::UpdateState {
    updater::state(&app)
}

#[tauri::command]
async fn check_update(app: AppHandle) -> Result<updater::UpdateState, String> {
    updater::check(&app).await
}

#[tauri::command]
async fn install_update(app: AppHandle) -> Result<(), String> {
    updater::install(&app).await
}

// ---------- Self-test ----------

/// `ClipCat.exe --selftest <folder> [seconds]`: start the engine without the UI, save after the specified
/// duration (8 s by default), and write the result to selftest.txt in the folder. Runs independently
/// of the normal application instance.
fn run_selftest(dir: &str, seconds: u64) -> i32 {
    logfile::init("selftest.log");
    let (tx, rx) = std::sync::mpsc::channel();
    let tx = Mutex::new(tx);
    engine::set_event_handler(move |event| {
        let result = match event {
            engine::Event::Saved(path) => path.ok_or_else(|| "saved file path is unavailable".to_string()),
            engine::Event::SaveFailed(e) => Err(e),
            _ => return,
        };
        let _ = tx.lock().unwrap().send(result);
    });
    let mut s = settings::load();
    s.output_dir = dir.to_string();
    let report = |text: String| {
        let _ = std::fs::create_dir_all(dir);
        let _ = std::fs::write(Path::new(dir).join("selftest.txt"), &text);
        logfile::write(&format!("Self-test: {text}"));
    };

    let mut engine = match Engine::start(&engine_config(&s), true) {
        Ok(engine) => engine,
        Err(e) => {
            report(format!("ERROR startup: {e}"));
            return 1;
        }
    };
    apply_mic_settings(&s);
    if let Err(error) = sync_engine_microphone(&mut engine, &mut s) {
        logfile::write(&format!("Self-test microphone unavailable: {error}"));
    }
    std::thread::sleep(Duration::from_secs(seconds));
    let active = engine.replay_active();
    let result = engine.save().and_then(|_| {
        rx.recv_timeout(Duration::from_secs(30))
            .map_err(|_| "no save signal received".to_string())?
    });
    engine.shutdown();
    match result {
        Ok(path) => {
            report(format!("OK active={active} file={path}"));
            0
        }
        Err(e) => {
            report(format!("ERROR active={active}: {e}"));
            1
        }
    }
}

// ---------- Startup ----------

/// On a crash, write the error message to crash.log (the exe has no console).
fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        let text = format!("{} {info}\n", platform::local_time("%Y.%m.%d %H:%M:%S"));
        logfile::write_crash(&text);
    }));
}

fn main() {
    install_panic_hook();
    let args: Vec<String> = std::env::args().collect();
    if let Some(i) = args.iter().position(|a| a == "--selftest") {
        let dir = args.get(i + 1).cloned().unwrap_or_else(|| ".".into());
        let seconds = args.get(i + 2).and_then(|s| s.parse().ok()).unwrap_or(8);
        std::process::exit(run_selftest(&dir, seconds));
    }
    let autostarted = args.iter().any(|a| a == "--autostart");
    let settings = settings::load();

    i18n::set_language(&settings.language);

    // Register state on the Builder: configured windows are created before setup, and if the frontend
    // loads quickly, its JavaScript may invoke commands before setup runs.
    tauri::Builder::default()
        .register_asynchronous_uri_scheme_protocol("clipcat", |context, request, responder| {
            let app = context.app_handle().clone();
            let allowed = context.webview_label() == "main";
            std::thread::spawn(move || {
                let roots = current_settings(&app).gallery_roots();
                responder.respond(media::response(&state(&app).playback, &roots, request, allowed));
            });
        })
        // Suppress the webview's default context menu (Back, Reload, Inspect…) everywhere
        .on_page_load(|webview, payload| {
            if payload.event() == PageLoadEvent::Started && webview.label() == "main" {
                state(webview.app_handle()).playback.clear();
            } else if payload.event() == PageLoadEvent::Finished {
                let _ = webview.eval("document.addEventListener('contextmenu', e => e.preventDefault());");
            }
        })
        .manage(AppState {
            settings: Mutex::new(settings.clone()),
            playback: media::Playback::default(),
            operations: Mutex::new(()),
            installing: AtomicBool::new(false),
            save_in_progress: AtomicBool::new(false),
            trim_in_progress: AtomicBool::new(false),
            hotkeys_suspended: AtomicBool::new(false),
            hotkey_generation: AtomicU64::new(0),
            selected_folders: Mutex::new(HashSet::new()),
            status: Mutex::new(Status::default()),
            shortcuts: Mutex::new(Vec::new()),
            last_shortcut: Mutex::new([None; 5]),
            tray_items: Mutex::new(None),
            tray_labels: Mutex::new(Vec::new()),
            engine: Mutex::new(None),
            engine_error: Mutex::new(None),
            mic_warning: Mutex::new(microphone::WarningTracker::default()),
            mic_settings_dirty: AtomicBool::new(false),
            pending_folder: Mutex::new(None),
            pending_recording_folders: Mutex::new(HashMap::new()),
            last_recover: Mutex::new(None),
            quitting: AtomicBool::new(false),
            toast_generation: AtomicU64::new(0),
        })
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| show_main(app, "gallery")))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(|app, shortcut, event| {
                    if event.state() != ShortcutState::Pressed {
                        return;
                    }
                    logfile::write(&format!("Hotkey pressed: {}", pretty_hotkey(&shortcut.into_string())));
                    let action = state(app)
                        .shortcuts
                        .lock()
                        .unwrap()
                        .iter()
                        .find(|(s, _)| s == shortcut)
                        .map(|(_, a)| *a);
                    if let Some(action) = action {
                        run_shortcut_action(app, action);
                    }
                })
                .build(),
        )
        .setup(move |app| {
            // Runs only in the first instance; launching a second instance does not clear the log
            logfile::init("clipcat.log");
            let handle = app.handle().clone();
            let _ = platform::set_autostart(settings.autostart);
            apply_mic_settings(&settings);
            build_tray(&handle)?;

            if let Some(toast) = app.get_webview_window("toast") {
                let _ = toast.set_ignore_cursor_events(true);
                let _ = toast.set_title(&t("toast.windowTitle"));
                platform::prepare_overlay(&toast);
            }
            if let Some(main) = app.get_webview_window("main") {
                let main_handle = main.clone();
                main.on_window_event(move |event| {
                    if matches!(event, WindowEvent::Focused(false) | WindowEvent::CloseRequested { .. }) {
                        resume_hotkeys(main_handle.app_handle().clone());
                    }
                    if let WindowEvent::CloseRequested { api, .. } = event {
                        api.prevent_close();
                        let _ = main_handle.hide();
                        // Stop playback in the hidden window: the UI closes the player on the
                        // "main-hidden" event; pausing here is only a fallback
                        let _ = main_handle.eval("document.querySelectorAll('video').forEach(v => v.pause());");
                        let _ = main_handle.emit("main-hidden", ());
                    }
                });
            }

            logfile::write(&format!(
                "Replay on startup: {}",
                if settings.replay_enabled {
                    "enabled"
                } else {
                    "paused (stopped last time)"
                }
            ));
            let hotkey_error = register_hotkeys(&handle, &settings).err();
            #[cfg(windows)]
            start_hotkey_fallback(handle.clone());
            std::thread::spawn(move || {
                platform::migrate_legacy();
                start_engine(&handle);
                if let Some(e) = hotkey_error {
                    show_toast(&handle, "error", &t("toast.hotkey"), &e);
                }
                start_mic_thread(handle.clone());
                start_status_thread(handle);
            });
            updater::setup(app.handle())?;

            if !autostarted {
                show_main(app.handle(), "gallery");
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_locale,
            open_project_link,
            get_settings,
            get_status,
            list_clips,
            start_playback,
            resolve_playback,
            stop_playback,
            save_settings,
            save_replay,
            toggle_record,
            set_replay_enabled,
            list_mics,
            dismiss_mic_warning,
            list_monitors,
            disk_buffer_available,
            buffer_budget,
            open_clip,
            reveal_clip,
            rename_clip,
            delete_clip,
            export_clip_range,
            open_output_folder,
            pick_folder,
            is_ptt_key_supported,
            suspend_hotkeys,
            resume_hotkeys,
            get_update_state,
            check_update,
            install_update,
        ])
        .run(tauri::generate_context!())
        .expect("failed to start ClipCat");
}
