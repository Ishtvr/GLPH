//! Small native Win32 shell. Hardware queries stay on one worker thread.
use crate::i18n::{t, tf};
use glph_core::{
    APP_NAME, CpuHardwareStatus, Snapshot,
    battery::{Selection, Switch},
    hp_mode::HpMode,
    power::Sampling,
    quick_switch::{FanMode, GraphicsMode},
};
use std::{
    cell::{Cell, RefCell},
    ptr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    System::{LibraryLoader::GetModuleHandleW, Threading::GetCurrentThreadId},
    UI::{
        Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent},
        Shell::*,
        WindowsAndMessaging::*,
    },
};

const EVENT_SYSTEM_FOREGROUND_CODE: u32 = 0x0003;
const WINEVENT_OUTOFCONTEXT_FLAG: u32 = 0x0000;
const WINEVENT_SKIPOWNPROCESS_FLAG: u32 = 0x0002;

struct CcdHookState {
    power: Arc<Mutex<Sampling>>,
    pinner: Option<glph_platform::ForegroundCcdPinner>,
}

impl CcdHookState {
    fn tick(&mut self) {
        let suspended = !self
            .power
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active();
        if suspended {
            if let Some(mut pinner) = self.pinner.take() {
                let _ = pinner.tick(None);
            }
            return;
        }
        // Only run Session-1 CCD pinning when Session-0 PerformanceHubService
        // owns cooling (fast QueryServiceStatusEx check, zero disk SHA-256).
        let selection = if glph_platform::service_client::is_service_running_fast() {
            glph_platform::profile_store::ProfileStore::user_data()
                .ok()
                .and_then(|store| store.ccd_selection().ok().flatten())
        } else {
            None
        };
        if let Some(sel) = selection {
            let pinner = self
                .pinner
                .get_or_insert_with(glph_platform::ForegroundCcdPinner::new);
            let _ = pinner.tick(Some(sel));
        } else if let Some(mut pinner) = self.pinner.take() {
            let _ = pinner.tick(None);
        }
    }
}

std::thread_local! {
    static CCD_HOOK_STATE: RefCell<Option<CcdHookState>> = const { RefCell::new(None) };
}

unsafe extern "system" fn ccd_foreground_callback(
    _hook: HWINEVENTHOOK,
    _event: u32,
    _hwnd: HWND,
    _id_object: i32,
    _id_child: i32,
    _event_thread: u32,
    _event_time: u32,
) {
    CCD_HOOK_STATE.with(|slot| {
        if let Ok(mut guard) = slot.try_borrow_mut()
            && let Some(state) = guard.as_mut()
        {
            state.tick();
        }
    });
}

/// Event-driven Session-1 foreground CCD pinner using `SetWinEventHook`.
/// Runs at `THREAD_PRIORITY_BELOW_NORMAL`, consumes 0 % CPU when idle, works
/// even while the dashboard is hidden in the system tray, and cleanly releases
/// all pinned process affinities on shutdown.
struct Session1CcdWorker {
    thread_id: u32,
    handle: Option<thread::JoinHandle<()>>,
}

impl Session1CcdWorker {
    fn spawn(power: Arc<Mutex<Sampling>>) -> Self {
        let (tx, rx) = mpsc::channel();
        let handle = thread::spawn(move || {
            crate::runtime_priority::configure_background_thread();
            let tid = unsafe { GetCurrentThreadId() };
            // Create the thread message queue before publishing `tid`.
            let mut msg: MSG = unsafe { std::mem::zeroed() };
            unsafe {
                PeekMessageW(&mut msg, ptr::null_mut(), 0, 0, PM_NOREMOVE);
            }
            let _ = tx.send(tid);
            CCD_HOOK_STATE.with(|slot| {
                *slot.borrow_mut() = Some(CcdHookState {
                    power,
                    pinner: None,
                });
            });
            let hook = unsafe {
                SetWinEventHook(
                    EVENT_SYSTEM_FOREGROUND_CODE,
                    EVENT_SYSTEM_FOREGROUND_CODE,
                    ptr::null_mut(),
                    Some(ccd_foreground_callback),
                    0,
                    0,
                    WINEVENT_OUTOFCONTEXT_FLAG | WINEVENT_SKIPOWNPROCESS_FLAG,
                )
            };
            // Periodic 30 s safety tick picks up CCD config changes even when
            // the foreground window has not changed.
            let timer = unsafe { SetTimer(ptr::null_mut(), 0, 30_000, None) };
            CCD_HOOK_STATE.with(|slot| {
                if let Some(state) = slot.borrow_mut().as_mut() {
                    state.tick();
                }
            });
            while unsafe { GetMessageW(&mut msg, ptr::null_mut(), 0, 0) } > 0 {
                if msg.message == WM_TIMER {
                    CCD_HOOK_STATE.with(|slot| {
                        if let Some(state) = slot.borrow_mut().as_mut() {
                            state.tick();
                        }
                    });
                } else {
                    unsafe {
                        DispatchMessageW(&msg);
                    }
                }
            }
            if timer != 0 {
                unsafe {
                    KillTimer(ptr::null_mut(), timer);
                }
            }
            if !hook.is_null() {
                unsafe {
                    UnhookWinEvent(hook);
                }
            }
            // Release all pinned process affinities on clean exit.
            CCD_HOOK_STATE.with(|slot| {
                if let Some(mut state) = slot.borrow_mut().take()
                    && let Some(mut pinner) = state.pinner.take()
                {
                    let _ = pinner.tick(None);
                }
            });
        });
        let thread_id = rx.recv_timeout(Duration::from_secs(2)).unwrap_or(0);
        Self {
            thread_id,
            handle: Some(handle),
        }
    }
}

impl Drop for Session1CcdWorker {
    fn drop(&mut self) {
        if self.thread_id != 0 {
            unsafe {
                PostThreadMessageW(self.thread_id, WM_QUIT, 0, 0);
            }
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// Window class and single-instance kind of the dashboard.
pub const CLASS: &str = "GLPHWindow";
pub const KIND: &str = "Dashboard";
pub(crate) const UPDATE: u32 = WM_APP + 1;
const TRAY: u32 = crate::tray::CALLBACK;
pub(crate) const CPU_READER_PID: u32 = WM_APP + 61;
pub(crate) const POWER_STATE: u32 = WM_APP + 63;
pub(crate) const MODE_RESULT: u32 = WM_APP + 62;
pub(crate) const AUTO_RESULT: u32 = WM_APP + 64;
const REFRESH: usize = 101;
const PROFILE: usize = 102;
const GPU_PROFILES: usize = 103;
const CURVES: usize = 104;
const KEYBOARD: usize = 105;
/// Fan quick switch on the Controls line: saved curve or both fans at maximum.
const FAN_SWITCH: usize = 106;
const MUX_SWITCH: usize = 107;
const MUX_NOTE: i32 = 153;
const APPLY: usize = 108;
const SETTINGS: usize = 192;
/// Round "i" next to the performance-mode label.
const MODE_INFO: usize = 182;
const SHOW: u32 = 201;
const EXIT: u32 = 202;
/// Built-in HP modes (language keys) ahead of saved presets.
const DEFAULT_MODES: [(&str, HpMode); 4] = [
    ("mode.quiet", HpMode::Quiet),
    ("mode.balanced", HpMode::Balanced),
    ("mode.performance", HpMode::Performance),
    ("mode.unleashed", HpMode::Unleashed),
];

#[derive(Debug, Clone)]
pub(crate) enum Request {
    Refresh,
    Visibility(bool),
    Power,
    /// Live update of telemetry polling interval in milliseconds (no restart).
    PollInterval(u32),
    /// An automatic battery switch failed in the apply queue.
    BatteryFailed,
    Stop,
}

#[derive(Debug, Clone)]
pub(crate) enum ControlRequest {
    ApplyPreset(String),
    ApplyMode(HpMode),
    ApplyUnleashed(glph_core::hp_mode::HpUnleashedOptions),
    FanMode(FanMode),
    Graphics(GraphicsMode),
    Stop,
}

pub(crate) struct ControlOutcome {
    pub(crate) message: String,
    pub(crate) failed: bool,
}

struct State {
    tx: mpsc::Sender<Request>,
    control_tx: mpsc::Sender<ControlRequest>,
    snapshot: Arc<Mutex<Option<Snapshot>>>,
    power: Arc<Mutex<Sampling>>,
    details: Cell<HWND>,
    profile: Cell<HWND>,
    preview: Cell<HWND>,
    tray: crate::tray::TrayIcon,
    taskbar_message: u32,
    theme: crate::theme::Theme,
    preview_index: Cell<usize>,
    custom_profiles: RefCell<Vec<(String, String)>>,
    selected_custom: RefCell<Option<String>>,
    mode_result: Arc<Mutex<Option<ControlOutcome>>>,
    auto_result: Arc<Mutex<Option<String>>>,
    applying_preset: Cell<bool>,
    mode_status: RefCell<String>,
    close_to_tray: Cell<bool>,
    exit_after_control: Cell<bool>,
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}
pub(crate) fn cpu_error_message(detail: &str) -> &'static str {
    // Keep old saved diagnostics readable; new launches use a stable code.
    let approval_failed = detail.starts_with(crate::cpu_sensor_bridge::APPROVAL_FAILED)
        || detail.starts_with("CPU-Sensorfreigabe nicht erfolgt:");
    if detail.starts_with("This build has no staged signed CPU module") {
        t("cpu_error.no_module")
    } else if detail.contains("qualified only")
        || detail.contains("family/model/stepping/package")
        || detail.contains("requires Windows x64")
    {
        t("cpu_error.unsupported")
    } else if detail.starts_with("PawnIO must already be installed and running") {
        t("cpu_error.pawnio_missing")
    } else if detail.contains("hash differs")
        || detail.contains("version/response differs")
        || detail.contains("Embedded CPU module differs")
        || detail.contains("Signed CPU module load")
        || detail.contains("driver path")
    {
        t("cpu_error.driver_version")
    } else if approval_failed && detail.contains("1223") {
        t("cpu_error.cancelled")
    } else if approval_failed || detail.starts_with("CPU driver access requires") {
        t("cpu_error.denied")
    } else if detail.contains("pipe peer")
        || detail.contains("server PID")
        || detail.contains("stale or unrelated")
    {
        t("cpu_error.peer")
    } else if detail.contains("failed to connect")
        || detail.contains("disconnected")
        || detail.contains("timed out")
        || detail.contains("request pipe closed")
    {
        t("cpu_error.disconnected")
    } else {
        t("cpu_error.interrupted")
    }
}
fn cpu_failed(snapshot: &mut Snapshot, detail: String) {
    let message = cpu_error_message(&detail);
    if let Ok(store) = glph_platform::profile_store::ProfileStore::user_data() {
        let _=store.save_cpu_error(&serde_json::json!({"schema":1,
            "recorded_at_unix_seconds":std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|t|t.as_secs()).ok(),
            "user_message":message,"detail":detail}));
    }
    snapshot.cpu_hardware_status = CpuHardwareStatus::Error(detail);
}

/// Returns whether a failed/disconnected CPU sensor bridge should automatically
/// attempt bounded reconnects without bothering the user with a UAC loop.
pub(crate) fn should_auto_restart_cpu(detail: &str, elevated: bool, was_active: bool) -> bool {
    let permanent = detail.starts_with("This build has no staged signed CPU module")
        || detail.contains("qualified only")
        || detail.contains("family/model/stepping/package")
        || detail.contains("requires Windows x64")
        || detail.starts_with("PawnIO must already be installed and running")
        || detail.contains("hash differs")
        || detail.contains("version/response differs")
        || detail.contains("Embedded CPU module differs")
        || detail.contains("driver path");
    if permanent {
        return false;
    }
    let approval_denied = detail.starts_with(crate::cpu_sensor_bridge::APPROVAL_FAILED)
        || detail.starts_with("CPU-Sensorfreigabe nicht erfolgt:")
        || detail.starts_with("CPU driver access requires");
    if approval_denied {
        return false;
    }
    // When already elevated, restarting `cpu-sensor-child` is direct and never
    // shows a UAC prompt, so any transient/disconnect error can recover safely.
    elevated
        && (was_active
            || detail.contains("timed out")
            || detail.contains("disconnected")
            || detail.contains("closed")
            || detail.contains("connect"))
}

/// Display name of a mode or preset for status lines.
fn selection_name(selection: &Selection) -> String {
    match selection {
        Selection::Mode(mode) => DEFAULT_MODES
            .iter()
            .find(|(_, m)| m == mode)
            .map_or_else(String::new, |(key, _)| t(key).to_owned()),
        Selection::Preset(id) => glph_platform::profile_store::ProfileStore::user_data()
            .and_then(|store| store.load(id))
            .map_or_else(|_| id.clone(), |profile| profile.name),
    }
}
/// Historical confirmation is explicitly labelled; reopening a window is
/// neither a new Apply nor proof that firmware retained the entire preset.
pub(crate) fn last_apply_status() -> Option<String> {
    let store = glph_platform::profile_store::ProfileStore::user_data().ok()?;
    let result = store.control_result().ok()?;
    if result["operation"] != "apply" {
        return None;
    }
    let id = result["profile_id"].as_str()?;
    let name = store.load(id).map_or_else(|_| id.to_owned(), |p| p.name);
    let status = if result["result"]["Ok"].is_object() {
        crate::elevation::applied_status(&result)
    } else {
        crate::i18n::error_message(result["result"]["Err"]["error"].as_str()?)
    };
    Some(tf("mode.last_apply", &[&name, &status]))
}
/// Applies a mode or preset through the same elevated commands as Apply.
fn apply_selection(selection: &Selection) -> Result<serde_json::Value, String> {
    match selection {
        Selection::Mode(mode) => {
            crate::elevation::run(None, crate::elevation::Action::Mode(*mode), || false)
        }
        Selection::Preset(id) => {
            crate::elevation::run(Some(id), crate::elevation::Action::Apply, || false)
        }
    }
}
/// Remembers a mode or preset applied by hand: on AC it is the one to return
/// to after battery use; on battery it overrides the automatic battery preset
/// until the charger is connected again.
pub(crate) fn record_manual(selection: &Selection) {
    if let Ok(store) = glph_platform::profile_store::ProfileStore::user_data() {
        let mut state = battery_state(&store);
        state.manual(selection, glph_platform::power_status().ac_connected);
        let _ = store.save_battery_state(&state);
    }
}
/// The persisted switch state as it holds in the current boot: a battery
/// session of an earlier boot ended with the restart.
fn battery_state(store: &glph_platform::profile_store::ProfileStore) -> glph_core::battery::State {
    store.battery_state().at_boot(glph_platform::boot_unix_s())
}
/// What the automatic battery switch should do now (startup, debounced
/// power event, resume). Reads the source once more after the debounce.
pub(crate) fn battery_decision() -> Option<Switch> {
    let store = glph_platform::profile_store::ProfileStore::user_data().ok()?;
    let state = battery_state(&store);
    // The battery behaviour belongs to the preset in use on AC.
    glph_core::battery::decide(
        glph_platform::power_status().ac_connected,
        store
            .battery_selection_for(state.ac_selection.as_ref())
            .as_ref(),
        &state,
    )
}
/// Records a completed automatic switch.
pub(crate) fn record_battery_switch(switch: &Switch) {
    if let Ok(store) = glph_platform::profile_store::ProfileStore::user_data() {
        let mut state = battery_state(&store);
        state.switched_to_switch(switch);
        let _ = store.save_battery_state(&state);
    }
}
/// Status line of a failed automatic switch.
pub(crate) fn battery_failure(switch: &Switch, error: &str) -> String {
    tf(
        "battery.failed",
        &[
            &selection_name(match switch {
                Switch::ToBattery(selection) | Switch::BackToAc { selection, .. } => selection,
            }),
            &crate::i18n::error_message(error),
        ],
    )
}
/// Runs one automatic switch. Each direction first undoes the preset it
/// leaves, when that is still the last completed Apply: its journal returns
/// Windows policies, refresh rate, limits and GPU values to what they were
/// before it, so the gaming preset's power plan does not stay on battery and
/// the battery preset's values do not stay on AC. A failed undo is not fatal;
/// the selection that follows overwrites what it names. `serial` waits for
/// the helper's real end (queue owner); otherwise the normal bounded wait
/// applies.
pub(crate) fn execute_battery_switch(switch: &Switch, serial: bool) -> Result<String, String> {
    use crate::elevation::Action;
    let run = |id: Option<&str>, action: Action| {
        if serial {
            crate::elevation::run_serial(id, action)
        } else {
            crate::elevation::run(id, action, || false)
        }
    };
    let store = glph_platform::profile_store::ProfileStore::user_data()?;
    let undo = |id: &str| {
        if store
            .applied_settings()
            .ok()
            .flatten()
            .is_some_and(|(applied, _, _)| applied == id)
        {
            let _ = run(Some(id), Action::RestoreKeepStartup);
        }
    };
    let (selection, to_battery) = match switch {
        Switch::ToBattery(selection) => {
            if let Some(Selection::Preset(id)) = battery_state(&store).ac_selection
                && Selection::Preset(id.clone()) != *selection
            {
                undo(&id);
            }
            // The firmware mode has no readback and is not part of any
            // journal. A battery preset without a Dynamic Boost field leaves
            // the mode alone, which could keep Unleashed on battery: return
            // to the BIOS default mode first.
            if let Selection::Preset(id) = selection
                && store
                    .load(id)
                    .is_ok_and(|profile| HpMode::of_preset(&profile, false).is_none())
            {
                let _ = run(None, Action::ReplaceMode(HpMode::Balanced));
            }
            (selection, true)
        }
        Switch::BackToAc { selection, restore } => {
            if let Some(id) = restore {
                undo(id);
            }
            (selection, false)
        }
    };
    let record = match selection {
        Selection::Mode(mode) => run(None, Action::ReplaceMode(*mode))?,
        Selection::Preset(id) => run(Some(id), Action::Replace)?,
    };
    let name = selection_name(selection);
    let mut text = tf(
        if to_battery {
            "battery.applied"
        } else {
            "battery.returned"
        },
        &[&name],
    );
    text.push('\n');
    text.push_str(&match selection {
        Selection::Preset(_) => crate::elevation::applied_status(&record),
        // A mode SET has no thermal-mode readback; name what was confirmed.
        Selection::Mode(mode) => crate::elevation::mode_written_status(*mode, &record),
    });
    Ok(text)
}
/// Legacy dashboard path (no apply queue): runs the switch directly.
fn battery_switch() -> Option<String> {
    let switch = battery_decision()?;
    Some(match execute_battery_switch(&switch, false) {
        Ok(text) => {
            record_battery_switch(&switch);
            text
        }
        Err(error) => battery_failure(&switch, &error),
    })
}
/// Pushes the current saved fan mode, fan curve, and chassis max-temp to a
/// running Session-0 `PerformanceHubService` over its local Named Pipe.
/// Returns `true` if the service is running and acknowledged the update.
pub(crate) fn sync_cooling_to_service(store: &glph_platform::profile_store::ProfileStore) -> bool {
    let config = glph_core::service::ServiceConfig {
        schema: glph_core::service::SERVICE_CONFIG_SCHEMA,
        fan_mode: store.fan_mode(),
        fan_curve: store.active_fan_curve().ok().flatten(),
        chassis_max_temp_c: store.chassis_max_temp_c().ok().flatten(),
        paused: false,
    };
    glph_platform::service_client::sync_service_config_if_running(&config).unwrap_or(false)
}

/// Manual controls have their own sleeping worker: a slow GPU/inventory/CPU
/// reader cannot sit ahead of Apply. The UI still serializes its controls and
/// the cross-process foreground lease serializes actual hardware transactions.
pub(crate) fn control_worker(
    hwnd: usize,
    requests: mpsc::Receiver<ControlRequest>,
    mode_result: Arc<Mutex<Option<ControlOutcome>>>,
) {
    while let Ok(request) = requests.recv() {
        match request {
            ControlRequest::ApplyPreset(id) => {
                let selection = Selection::Preset(id);
                let result = apply_selection(&selection);
                if result.is_ok() {
                    record_manual(&selection);
                }
                *mode_result.lock().unwrap_or_else(|e| e.into_inner()) = Some(ControlOutcome {
                    failed: result.is_err(),
                    message: match result {
                        Ok(record) => crate::elevation::applied_status(&record),
                        Err(error) => tf(
                            "mode.preset_failed_detail",
                            &[&crate::i18n::error_message(&error)],
                        ),
                    },
                });
                unsafe {
                    PostMessageW(hwnd as HWND, MODE_RESULT, 0, 0);
                }
            }
            ControlRequest::FanMode(mode) => {
                // If the dedicated Session-0 PerformanceHubService is running,
                // sync the new mode directly over its Named Pipe with zero UAC.
                // Otherwise fall back to the legacy per-user fan task check.
                let result =
                    glph_platform::profile_store::ProfileStore::user_data().and_then(|store| {
                        let previous = store.fan_mode();
                        store.save_fan_mode(mode)?;
                        let synced_service = sync_cooling_to_service(&store);
                        if !synced_service
                            && (mode.needs_service() || glph_platform::fan_service_present())
                            && !glph_platform::fan_service_installed()
                            && let Err(error) = crate::elevation::run(
                                None,
                                crate::elevation::Action::FanService,
                                || false,
                            )
                        {
                            store.save_fan_mode(previous)?;
                            return Err(error);
                        }
                        Ok(store.active_fan_curve().ok().flatten().is_some())
                    });
                *mode_result.lock().unwrap_or_else(|e| e.into_inner()) = Some(ControlOutcome {
                    failed: result.is_err(),
                    message: match result {
                        Ok(_) if mode == FanMode::Bios => t("fan.quick.bios_active").into(),
                        Ok(_) if mode == FanMode::Max => t("fan.quick.max_active").into(),
                        Ok(true) => t("fan.quick.curve_active").into(),
                        Ok(false) => t("fan.quick.curve_missing").into(),
                        Err(error) => {
                            tf("fan.quick.failed", &[&crate::i18n::error_message(&error)])
                        }
                    },
                });
                unsafe {
                    PostMessageW(hwnd as HWND, MODE_RESULT, 0, 0);
                }
            }
            ControlRequest::Graphics(mode) => {
                let result =
                    crate::elevation::run(None, crate::elevation::Action::Graphics(mode), || false);
                let name = graphics_name(mode);
                *mode_result.lock().unwrap_or_else(|e| e.into_inner()) = Some(ControlOutcome {
                    failed: result.is_err(),
                    message: match result {
                        Ok(_) if restart_pending() => tf("mux.pending", &[&name]),
                        Ok(_) => tf("mux.active", &[&name]),
                        Err(error) => tf("mux.failed", &[&crate::i18n::error_message(&error)]),
                    },
                });
                unsafe {
                    PostMessageW(hwnd as HWND, MODE_RESULT, 0, 0);
                }
            }
            ControlRequest::ApplyMode(mode) => {
                let selection = Selection::Mode(mode);
                let result = apply_selection(&selection);
                if result.is_ok() {
                    record_manual(&selection);
                }
                let label = DEFAULT_MODES
                    .iter()
                    .find(|(_, m)| *m == mode)
                    .map_or("", |(key, _)| t(key));
                *mode_result.lock().unwrap_or_else(|e| e.into_inner()) = Some(ControlOutcome {
                    failed: result.is_err(),
                    message: match result {
                        Ok(_) => tf("mode.active", &[&label]),
                        Err(error) => tf(
                            "mode.failed",
                            &[&label, &crate::i18n::error_message(&error)],
                        ),
                    },
                });
                unsafe {
                    PostMessageW(hwnd as HWND, MODE_RESULT, 0, 0);
                }
            }
            ControlRequest::ApplyUnleashed(opts) => {
                let result = crate::elevation::run(
                    None,
                    crate::elevation::Action::UnleashedMode(opts),
                    || false,
                );
                if result.is_ok() {
                    record_manual(&Selection::Mode(HpMode::Unleashed));
                }
                let label = t("mode.unleashed");
                *mode_result.lock().unwrap_or_else(|e| e.into_inner()) = Some(ControlOutcome {
                    failed: result.is_err(),
                    message: match result {
                        Ok(record) => {
                            crate::elevation::mode_written_status(HpMode::Unleashed, &record)
                        }
                        Err(error) => tf(
                            "mode.failed",
                            &[&label, &crate::i18n::error_message(&error)],
                        ),
                    },
                });
                unsafe {
                    PostMessageW(hwnd as HWND, MODE_RESULT, 0, 0);
                }
            }
            ControlRequest::Stop => break,
        }
    }
}

/// Minimum grace window for transient sensor misses: `max(3 ticks, 4_000 ms)`.
const STALE_HOLD_MIN_TICKS: u32 = 3;
const STALE_HOLD_MIN_DURATION: Duration = Duration::from_millis(4_000);
/// Grace window right after reopening from tray so baseline warmup never flashes `—`.
const REOPEN_GRACE_DURATION: Duration = Duration::from_secs(3);
/// Non-blocking refresh cadence for `GLPHService` status (chassis IR + fan RPMs).
const SERVICE_TELEMETRY_POLL: Duration = Duration::from_secs(4);

#[derive(Clone)]
struct Held<T> {
    value: T,
    updated_at: Instant,
    missed_ticks: u32,
}

fn observe_held<T: Clone>(
    slot: &mut Option<Held<T>>,
    incoming: Option<T>,
    now: Instant,
    reopen_until: Option<Instant>,
) -> Option<T> {
    if let Some(value) = incoming {
        *slot = Some(Held {
            value: value.clone(),
            updated_at: now,
            missed_ticks: 0,
        });
        return Some(value);
    }
    if let Some(held) = slot.as_mut() {
        held.missed_ticks = held.missed_ticks.saturating_add(1);
        let in_reopen = reopen_until.is_some_and(|until| now < until);
        let in_grace = held.missed_ticks <= STALE_HOLD_MIN_TICKS
            || now.saturating_duration_since(held.updated_at) <= STALE_HOLD_MIN_DURATION;
        if in_reopen || in_grace {
            return Some(held.value.clone());
        }
        *slot = None;
    }
    None
}

#[derive(Default)]
struct CpuHwHold {
    temperature_c: Option<Held<f64>>,
    package_power_w: Option<Held<f64>>,
    power_interval_ms: Option<Held<u64>>,
    effective_clocks: Option<Held<glph_core::cpu::CpuEffectiveClocks>>,
    ccd1_temp_c: Option<Held<f64>>,
    ccd2_temp_c: Option<Held<f64>>,
    core_power_w: Option<Held<f64>>,
    soc_power_w: Option<Held<f64>>,
    vcore_v: Option<Held<f64>>,
    soc_v: Option<Held<f64>>,
    ppt_w: Option<Held<f64>>,
    ppt_limit_w: Option<Held<f64>>,
    tdc_a: Option<Held<f64>>,
    tdc_limit_a: Option<Held<f64>>,
    edc_a: Option<Held<f64>>,
    edc_limit_a: Option<Held<f64>>,
    thermal_limit_c: Option<Held<f64>>,
}

impl CpuHwHold {
    fn clear(&mut self) {
        *self = Self::default();
    }

    fn merge(
        &mut self,
        incoming: Option<&glph_core::CpuHardwareSample>,
        now: Instant,
        reopen_until: Option<Instant>,
    ) -> Option<glph_core::CpuHardwareSample> {
        let temperature_c = observe_held(
            &mut self.temperature_c,
            incoming.and_then(|s| s.temperature_c),
            now,
            reopen_until,
        );
        let package_power_w = observe_held(
            &mut self.package_power_w,
            incoming.and_then(|s| s.package_power_w),
            now,
            reopen_until,
        );
        let power_interval_ms = if package_power_w.is_some() {
            observe_held(
                &mut self.power_interval_ms,
                incoming.and_then(|s| s.power_interval_ms),
                now,
                reopen_until,
            )
        } else {
            self.power_interval_ms = None;
            None
        };
        let effective_clocks = observe_held(
            &mut self.effective_clocks,
            incoming.and_then(|s| s.effective_clocks.clone()),
            now,
            reopen_until,
        );
        let ccd1_temp_c = observe_held(
            &mut self.ccd1_temp_c,
            incoming.and_then(|s| s.ccd1_temp_c),
            now,
            reopen_until,
        );
        let ccd2_temp_c = observe_held(
            &mut self.ccd2_temp_c,
            incoming.and_then(|s| s.ccd2_temp_c),
            now,
            reopen_until,
        );
        let core_power_w = observe_held(
            &mut self.core_power_w,
            incoming.and_then(|s| s.core_power_w),
            now,
            reopen_until,
        );
        let soc_power_w = observe_held(
            &mut self.soc_power_w,
            incoming.and_then(|s| s.soc_power_w),
            now,
            reopen_until,
        );
        let vcore_v = observe_held(
            &mut self.vcore_v,
            incoming.and_then(|s| s.vcore_v),
            now,
            reopen_until,
        );
        let soc_v = observe_held(
            &mut self.soc_v,
            incoming.and_then(|s| s.soc_v),
            now,
            reopen_until,
        );
        let ppt_w = observe_held(
            &mut self.ppt_w,
            incoming.and_then(|s| s.ppt_w),
            now,
            reopen_until,
        );
        let ppt_limit_w = observe_held(
            &mut self.ppt_limit_w,
            incoming.and_then(|s| s.ppt_limit_w),
            now,
            reopen_until,
        );
        let tdc_a = observe_held(
            &mut self.tdc_a,
            incoming.and_then(|s| s.tdc_a),
            now,
            reopen_until,
        );
        let tdc_limit_a = observe_held(
            &mut self.tdc_limit_a,
            incoming.and_then(|s| s.tdc_limit_a),
            now,
            reopen_until,
        );
        let edc_a = observe_held(
            &mut self.edc_a,
            incoming.and_then(|s| s.edc_a),
            now,
            reopen_until,
        );
        let edc_limit_a = observe_held(
            &mut self.edc_limit_a,
            incoming.and_then(|s| s.edc_limit_a),
            now,
            reopen_until,
        );
        let thermal_limit_c = observe_held(
            &mut self.thermal_limit_c,
            incoming.and_then(|s| s.thermal_limit_c),
            now,
            reopen_until,
        );
        let has_any = temperature_c.is_some()
            || package_power_w.is_some()
            || effective_clocks.is_some()
            || ccd1_temp_c.is_some()
            || ccd2_temp_c.is_some()
            || ppt_w.is_some();
        has_any.then(|| glph_core::CpuHardwareSample {
            schema: 1,
            source: glph_core::CpuHardwareSource::PawnioAmdRapl,
            temperature_kind: glph_core::CpuTemperatureKind::AmdTctl,
            package_power_w,
            temperature_c,
            power_interval_ms,
            effective_clocks,
            ccd1_temp_c,
            ccd2_temp_c,
            core_power_w,
            soc_power_w,
            vcore_v,
            soc_v,
            ppt_w,
            ppt_limit_w,
            tdc_a,
            tdc_limit_a,
            edc_a,
            edc_limit_a,
            thermal_limit_c,
            gpu_hotspot_temp_c: incoming.and_then(|s| s.gpu_hotspot_temp_c),
            warnings: incoming.map_or_else(Vec::new, |s| s.warnings.clone()),
        })
    }
}

#[derive(Default)]
struct GpuHold {
    name: Option<Held<String>>,
    temperature_c: Option<Held<i32>>,
    temperature_exact_c: Option<Held<f32>>,
    memory_temp_c: Option<Held<f32>>,
    hotspot_temp_c: Option<Held<f32>>,
    clock_mhz: Option<Held<u32>>,
    memory_clock_mhz: Option<Held<u32>>,
    voltage_mv: Option<Held<f32>>,
    power_w: Option<Held<f64>>,
    utilization_percent: Option<Held<u8>>,
    memory_utilization_percent: Option<Held<u8>>,
    vram_used_mb: Option<Held<u32>>,
    vram_total_mb: Option<Held<u32>>,
    pstate: Option<Held<u8>>,
    throttle_reasons: Option<Held<u64>>,
    pcie_gen: Option<Held<u8>>,
    pcie_width: Option<Held<u8>>,
    enforced_limit_w: Option<Held<f64>>,
    default_limit_w: Option<Held<f64>>,
    maximum_limit_w: Option<Held<f64>>,
}

impl GpuHold {
    fn clear(&mut self) {
        *self = Self::default();
    }

    fn merge(
        &mut self,
        incoming: Option<&glph_core::GpuSample>,
        now: Instant,
        reopen_until: Option<Instant>,
    ) -> Option<glph_core::GpuSample> {
        let name = observe_held(
            &mut self.name,
            incoming
                .filter(|g| !g.name.is_empty())
                .map(|g| g.name.clone()),
            now,
            reopen_until,
        );
        let temperature_c = observe_held(
            &mut self.temperature_c,
            incoming.and_then(|g| g.temperature_c),
            now,
            reopen_until,
        );
        let temperature_exact_c = observe_held(
            &mut self.temperature_exact_c,
            incoming.and_then(|g| g.temperature_exact_c),
            now,
            reopen_until,
        );
        let memory_temp_c = observe_held(
            &mut self.memory_temp_c,
            incoming.and_then(|g| g.memory_temp_c),
            now,
            reopen_until,
        );
        let hotspot_temp_c = observe_held(
            &mut self.hotspot_temp_c,
            incoming.and_then(|g| g.hotspot_temp_c),
            now,
            reopen_until,
        );
        let clock_mhz = observe_held(
            &mut self.clock_mhz,
            incoming.and_then(|g| g.clock_mhz),
            now,
            reopen_until,
        );
        let memory_clock_mhz = observe_held(
            &mut self.memory_clock_mhz,
            incoming.and_then(|g| g.memory_clock_mhz),
            now,
            reopen_until,
        );
        let voltage_mv = observe_held(
            &mut self.voltage_mv,
            incoming.and_then(|g| g.voltage_mv),
            now,
            reopen_until,
        );
        let power_w = observe_held(
            &mut self.power_w,
            incoming.and_then(|g| g.power_w),
            now,
            reopen_until,
        );
        let utilization_percent = observe_held(
            &mut self.utilization_percent,
            incoming.and_then(|g| g.utilization_percent),
            now,
            reopen_until,
        );
        let memory_utilization_percent = observe_held(
            &mut self.memory_utilization_percent,
            incoming.and_then(|g| g.memory_utilization_percent),
            now,
            reopen_until,
        );
        let vram_used_mb = observe_held(
            &mut self.vram_used_mb,
            incoming.and_then(|g| g.vram_used_mb),
            now,
            reopen_until,
        );
        let vram_total_mb = observe_held(
            &mut self.vram_total_mb,
            incoming.and_then(|g| g.vram_total_mb),
            now,
            reopen_until,
        );
        let pstate = observe_held(
            &mut self.pstate,
            incoming.and_then(|g| g.pstate),
            now,
            reopen_until,
        );
        let throttle_reasons = observe_held(
            &mut self.throttle_reasons,
            incoming.and_then(|g| g.throttle_reasons),
            now,
            reopen_until,
        );
        let pcie_gen = observe_held(
            &mut self.pcie_gen,
            incoming.and_then(|g| g.pcie_gen),
            now,
            reopen_until,
        );
        let pcie_width = observe_held(
            &mut self.pcie_width,
            incoming.and_then(|g| g.pcie_width),
            now,
            reopen_until,
        );
        let enforced_limit_w = observe_held(
            &mut self.enforced_limit_w,
            incoming.and_then(|g| g.enforced_limit_w),
            now,
            reopen_until,
        );
        let default_limit_w = observe_held(
            &mut self.default_limit_w,
            incoming.and_then(|g| g.default_limit_w),
            now,
            reopen_until,
        );
        let maximum_limit_w = observe_held(
            &mut self.maximum_limit_w,
            incoming.and_then(|g| g.maximum_limit_w),
            now,
            reopen_until,
        );
        let has_any = temperature_c.is_some()
            || temperature_exact_c.is_some()
            || power_w.is_some()
            || clock_mhz.is_some();
        has_any.then(|| glph_core::GpuSample {
            name: name.unwrap_or_default(),
            temperature_c,
            temperature_exact_c,
            memory_temp_c,
            hotspot_temp_c,
            clock_mhz,
            memory_clock_mhz,
            voltage_mv,
            power_w,
            utilization_percent,
            memory_utilization_percent,
            vram_used_mb,
            vram_total_mb,
            pstate,
            throttle_reasons,
            pcie_gen,
            pcie_width,
            enforced_limit_w,
            default_limit_w,
            maximum_limit_w,
            warnings: incoming.map_or_else(Vec::new, |g| g.warnings.clone()),
        })
    }
}

#[derive(Default, Clone)]
struct ServiceTelemetryReading {
    chassis_temp_c: Option<u8>,
    chassis_max_temp_c: Option<u8>,
    cpu_fan_rpm: Option<u32>,
    gpu_fan_rpm: Option<u32>,
    cooling_state: Option<String>,
}

/// Non-blocking single-flight fetcher for `GLPHService` status + HP chassis IR
/// and fan RPMs so `ui::worker` never stalls up to 3.5 s on Named Pipe or WMI I/O.
struct AsyncServiceTelemetry {
    latest: Arc<Mutex<ServiceTelemetryReading>>,
    in_flight: Arc<AtomicBool>,
    last_started: Option<Instant>,
}

impl AsyncServiceTelemetry {
    fn new() -> Self {
        Self {
            latest: Arc::new(Mutex::new(ServiceTelemetryReading::default())),
            in_flight: Arc::new(AtomicBool::new(false)),
            last_started: None,
        }
    }

    fn poll_nonblocking(&mut self, inventory: &glph_core::Inventory) -> ServiceTelemetryReading {
        let due = self
            .last_started
            .is_none_or(|at| at.elapsed() >= SERVICE_TELEMETRY_POLL);
        if due
            && self
                .in_flight
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
        {
            self.last_started = Some(Instant::now());
            let latest = Arc::clone(&self.latest);
            let in_flight = Arc::clone(&self.in_flight);
            let inv = inventory.clone();
            let _ = thread::Builder::new()
                .name("glph-svc-telem".into())
                .spawn(move || {
                    crate::runtime_priority::configure_background_thread();
                    let live = glph_platform::service_client::query_live_service_status()
                        .ok()
                        .flatten();
                    let service_ir = live.as_ref().and_then(|st| st.ir_c);
                    let mut cpu_fan_rpm = live.as_ref().and_then(|st| st.cpu_fan_rpm);
                    let mut gpu_fan_rpm = live.as_ref().and_then(|st| st.gpu_fan_rpm);
                    let cooling_state = live.as_ref().map(|st| st.cooling_state.clone());
                    let chassis_c = service_ir
                        .or_else(|| glph_platform::read_hp_surface_temp_c(&inv))
                        .or_else(|| {
                            glph_platform::profile_store::ProfileStore::user_data()
                                .ok()
                                .and_then(|store| store.fan_status().ok().flatten())
                                .and_then(|v| v.get("ir_c").and_then(|n| n.as_u64()))
                                .and_then(|n| u8::try_from(n).ok())
                        });
                    if cpu_fan_rpm.is_none()
                        && gpu_fan_rpm.is_none()
                        && inv.hp_bios_interface_present
                        && let Ok(report) = glph_platform::read_hp_fans(&inv)
                    {
                        cpu_fan_rpm = report.speeds.cpu_rpm;
                        gpu_fan_rpm = report.speeds.gpu_rpm;
                    }
                    let chassis_max_temp_c = chassis_c.map(|_| {
                        glph_platform::profile_store::ProfileStore::user_data()
                            .ok()
                            .and_then(|store| store.chassis_max_temp_c().ok().flatten())
                            .unwrap_or(glph_core::fan::IR_EMERGENCY_C)
                    });
                    if let Ok(mut guard) = latest.lock() {
                        *guard = ServiceTelemetryReading {
                            chassis_temp_c: chassis_c,
                            chassis_max_temp_c,
                            cpu_fan_rpm,
                            gpu_fan_rpm,
                            cooling_state,
                        };
                    }
                    in_flight.store(false, Ordering::Release);
                });
        }
        self.latest
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

// One long-lived thread owns telemetry and the battery switch; its inputs are
// the shared channels the window procedures already hold.
#[allow(clippy::too_many_arguments)]
pub(crate) fn worker(
    hwnd: usize,
    rx: mpsc::Receiver<Request>,
    shared: Arc<Mutex<Option<Snapshot>>>,
    initially_visible: bool,
    mode_result: Arc<Mutex<Option<String>>>,
    mut start_cpu_reader: bool,
    power: Arc<Mutex<Sampling>>,
    automatic: Option<Box<dyn Fn(Switch) -> bool + Send>>,
) {
    crate::runtime_priority::configure_background_thread();
    let _ccd_worker = Session1CcdWorker::spawn(Arc::clone(&power));
    let mut snapshot = Snapshot {
        inventory: crate::inventory::read(),
        power: glph_platform::power_status(),
        ..Default::default()
    };
    let mut visible = initially_visible;
    let mut ac = snapshot.power.ac_connected;
    let mut nvidia = None;
    let mut cpu = None;
    let mut hardware: Option<crate::cpu_sensor_bridge::CpuSensorBridge> = None;
    let mut reopen_at = Instant::now();
    let mut gpu_failures = 0u32;
    let mut gpu_hold = GpuHold::default();
    let mut gpu_asleep_streak = 0u32;
    let mut cpu_reopen_at = Instant::now();
    let mut cpu_failures = 0u32;
    let mut cpu_was_active = false;
    let mut cpu_recoverable_streak = 0u32;
    let mut cpu_hw_hold = CpuHwHold::default();
    let mut cpu_busy_hold: Option<Held<f64>> = None;
    let mut chassis_hold: Option<Held<u8>> = None;
    let mut cpu_fan_hold: Option<Held<u32>> = None;
    let mut gpu_fan_hold: Option<Held<u32>> = None;
    let mut svc_telemetry = AsyncServiceTelemetry::new();
    let mut paused_since: Option<Instant> = (!visible).then(Instant::now);
    let mut pending_history_gap = false;
    let mut reopen_grace_until: Option<Instant> = None;
    let initial_poll_ms = glph_platform::profile_store::ProfileStore::user_data()
        .and_then(|store| store.app_settings())
        .map(|s| s.telemetry_poll_ms)
        .unwrap_or(glph_core::app_settings::TELEMETRY_POLL_DEFAULT_MS);
    crate::telemetry_worker::set_live_poll_interval_ms(initial_poll_ms);
    // Startup check of the battery switch (a crash or restart on battery).
    let mut evaluate_at = Some(Instant::now() + glph_core::battery::debounce(ac));
    // Failed automatic switches since the last power event.
    let mut retries = 0usize;
    // The sign-in task runs beside the dashboard start and names the preset
    // in use on AC; check the level once more after it has finished.
    let mut settle_check = Some(Instant::now() + Duration::from_secs(20));
    let publish = |snapshot: &Snapshot| {
        *shared.lock().unwrap_or_else(|e| e.into_inner()) = Some(snapshot.clone());
        // SAFETY: PostMessage does not dereference hwnd; a closed window rejects the message.
        unsafe {
            PostMessageW(hwnd as HWND, UPDATE, 0, 0);
        }
    };
    loop {
        let power_at_start = *power.lock().unwrap_or_else(|e| e.into_inner());
        let mut suspended = !power_at_start.active();
        if visible && !suspended {
            let tick_now = Instant::now();
            snapshot.telemetry_paused = false;
            let mut cpu_sample = cpu.get_or_insert_with(glph_platform::Cpu::new).sample();
            cpu_sample.busy_percent = observe_held(
                &mut cpu_busy_hold,
                cpu_sample.busy_percent,
                tick_now,
                reopen_grace_until,
            );
            snapshot.cpu = Some(cpu_sample);
            if let Some(reader) = hardware.as_mut() {
                let result = reader.sample_classified();
                if *power.lock().unwrap_or_else(|e| e.into_inner()) != power_at_start {
                    // A window notification is visible immediately, even when
                    // the worker was inside a read as Windows suspended it.
                    // Drain that exact outstanding response and reset both
                    // baselines; never publish an interval across the transition.
                    cpu = None;
                    snapshot.cpu = None;
                    cpu_hw_hold.clear();
                    cpu_busy_hold = None;
                    cpu_recoverable_streak = 0;
                    match reader.pause() {
                        Ok(()) => snapshot.cpu_hardware_status = CpuHardwareStatus::Paused,
                        Err(error) => {
                            hardware = None;
                            cpu_failed(&mut snapshot, error.clone());
                            if should_auto_restart_cpu(
                                &error,
                                crate::single_instance::elevated(),
                                cpu_was_active,
                            ) {
                                cpu_failures = cpu_failures.saturating_add(1);
                                cpu_reopen_at = Instant::now()
                                    + crate::telemetry_worker::retry_backoff(cpu_failures);
                                start_cpu_reader = true;
                            }
                        }
                    }
                } else {
                    match result {
                        Ok(readout) => {
                            cpu_failures = 0;
                            cpu_recoverable_streak = 0;
                            cpu_was_active = true;
                            let merged = cpu_hw_hold
                                .merge(Some(&readout), tick_now, reopen_grace_until)
                                .unwrap_or(readout);
                            if let Some(cpu) = snapshot.cpu.as_mut() {
                                cpu.package_power_w = merged.package_power_w;
                                cpu.temperature_c = merged.temperature_c;
                                cpu.warnings.extend(merged.warnings.clone());
                                cpu.hardware = Some(merged);
                            }
                            snapshot.cpu_hardware_status = CpuHardwareStatus::Active;
                        }
                        Err(crate::cpu_sensor_bridge::SampleError::Recoverable(error)) => {
                            // Keep the elevated child alive; `CpuSensorBridge`
                            // cleared `prepared = false` so the next tick
                            // re-prepares cleanly. Hold last good metrics across
                            // the grace window (`max(3 ticks, 4s)`) for zero flicker.
                            cpu_recoverable_streak = cpu_recoverable_streak.saturating_add(1);
                            if let Some(held) =
                                cpu_hw_hold.merge(None, tick_now, reopen_grace_until)
                            {
                                if let Some(cpu) = snapshot.cpu.as_mut() {
                                    cpu.package_power_w = held.package_power_w;
                                    cpu.temperature_c = held.temperature_c;
                                    cpu.hardware = Some(held);
                                }
                                snapshot.cpu_hardware_status = CpuHardwareStatus::Active;
                            } else {
                                if cpu_recoverable_streak >= 5 {
                                    hardware = None;
                                    cpu_recoverable_streak = 0;
                                    if should_auto_restart_cpu(
                                        &error,
                                        crate::single_instance::elevated(),
                                        cpu_was_active,
                                    ) {
                                        cpu_failures = cpu_failures.saturating_add(1);
                                        cpu_reopen_at = Instant::now()
                                            + crate::telemetry_worker::retry_backoff(cpu_failures);
                                        start_cpu_reader = true;
                                    }
                                }
                                cpu_failed(&mut snapshot, error);
                            }
                        }
                        Err(crate::cpu_sensor_bridge::SampleError::Transport(error)) => {
                            hardware = None;
                            cpu_recoverable_streak = 0;
                            let will_restart = should_auto_restart_cpu(
                                &error,
                                crate::single_instance::elevated(),
                                cpu_was_active,
                            );
                            if will_restart
                                && let Some(held) =
                                    cpu_hw_hold.merge(None, tick_now, reopen_grace_until)
                            {
                                if let Some(cpu) = snapshot.cpu.as_mut() {
                                    cpu.package_power_w = held.package_power_w;
                                    cpu.temperature_c = held.temperature_c;
                                    cpu.hardware = Some(held);
                                }
                                snapshot.cpu_hardware_status = CpuHardwareStatus::Active;
                            } else {
                                cpu_hw_hold.clear();
                                cpu_failed(&mut snapshot, error.clone());
                            }
                            if will_restart {
                                cpu_failures = cpu_failures.saturating_add(1);
                                cpu_reopen_at = Instant::now()
                                    + crate::telemetry_worker::retry_backoff(cpu_failures);
                                start_cpu_reader = true;
                            }
                        }
                    }
                }
            } else if let Some(held) = cpu_hw_hold.merge(None, tick_now, reopen_grace_until) {
                if let Some(cpu) = snapshot.cpu.as_mut() {
                    cpu.package_power_w = held.package_power_w;
                    cpu.temperature_c = held.temperature_c;
                    cpu.hardware = Some(held);
                }
                snapshot.cpu_hardware_status = CpuHardwareStatus::Active;
            }
            suspended = !power.lock().unwrap_or_else(|e| e.into_inner()).active();
            // Refresh AC/battery power status BEFORE checking whether to touch the
            // dGPU so unplugging the charger never triggers one stale NVML wakeup.
            snapshot.power = glph_platform::power_status();
            // On battery NVML/NVAPI queries would wake a sleeping dGPU from D3cold
            // (several watts); GPU telemetry pauses until the charger returns.
            let on_battery = snapshot.power.ac_connected == Some(false);
            // The same on AC in hybrid mode: confirm D3cold across 2 consecutive
            // checks so a momentary D0/D3 transition never flashes `—`.
            let raw_gpu_asleep = !suspended && glph_platform::nvidia_gpu_awake() == Some(false);
            if raw_gpu_asleep {
                gpu_asleep_streak = gpu_asleep_streak.saturating_add(1);
            } else {
                gpu_asleep_streak = 0;
            }
            let gpu_asleep = gpu_asleep_streak >= 2;
            let gpu_paused = glph_platform::ControlLease::gpu_pause_active();
            if !suspended && (on_battery || gpu_asleep) {
                nvidia = None;
                gpu_hold.clear();
                snapshot.gpu = None;
                snapshot.gpu_asleep = true;
                snapshot.warnings = vec![
                    t(if gpu_asleep {
                        "warning.gpu_asleep"
                    } else {
                        "warning.gpu_paused_battery"
                    })
                    .into(),
                ];
            } else if !suspended && (raw_gpu_asleep || gpu_paused) {
                // Release driver handles cleanly while a foreground PnP/TGP write
                // runs or on the first D3cold check; hold last good GPU values
                // across the grace window so transient pauses never flash `—`.
                nvidia = None;
                snapshot.gpu_asleep = false;
                snapshot.gpu = gpu_hold.merge(None, tick_now, reopen_grace_until);
            } else if !suspended && Instant::now() >= reopen_at {
                snapshot.gpu_asleep = false;
                let worker = nvidia.get_or_insert_with(crate::telemetry_worker::GpuTelemetry::new);
                let sample = worker.sample();
                snapshot.warnings = worker.warnings().to_vec();
                if let Some(mut s) = sample {
                    if s.hotspot_temp_c.is_none() {
                        s.hotspot_temp_c = snapshot
                            .cpu
                            .as_ref()
                            .and_then(|c| c.hardware.as_ref())
                            .and_then(|h| h.gpu_hotspot_temp_c);
                    }
                    gpu_failures = 0;
                    snapshot.gpu = gpu_hold.merge(Some(&s), tick_now, reopen_grace_until);
                } else if worker.needs_reconnect() {
                    // Do not reuse lost handles. Short bounded backoff (1s..10s)
                    // while holding last good metrics across the grace window.
                    gpu_failures = gpu_failures.saturating_add(1);
                    reopen_at =
                        Instant::now() + crate::telemetry_worker::retry_backoff(gpu_failures);
                    snapshot.gpu = gpu_hold.merge(None, tick_now, reopen_grace_until);
                    if snapshot.gpu.is_none() {
                        snapshot.warnings.push(t("warning.nvidia_lost").into());
                    }
                } else {
                    snapshot.gpu = gpu_hold.merge(None, tick_now, reopen_grace_until);
                }
            } else if !suspended {
                snapshot.gpu_asleep = false;
                snapshot.gpu = gpu_hold.merge(None, tick_now, reopen_grace_until);
            }
            if nvidia.as_ref().is_some_and(|api| api.needs_reconnect()) {
                nvidia = None;
            }
            let current_power = *power.lock().unwrap_or_else(|e| e.into_inner());
            suspended = !current_power.active();
            if current_power != power_at_start || suspended {
                snapshot.cpu = None;
                snapshot.gpu = None;
                gpu_hold.clear();
                cpu_hw_hold.clear();
                cpu_busy_hold = None;
                cpu = None;
                nvidia = None;
            } else {
                snapshot.cpu_reader_pid = hardware.as_ref().map(|r| r.process_id());
                let svc = svc_telemetry.poll_nonblocking(&snapshot.inventory);
                snapshot.chassis_temp_c = observe_held(
                    &mut chassis_hold,
                    svc.chassis_temp_c,
                    tick_now,
                    reopen_grace_until,
                );
                snapshot.chassis_max_temp_c = svc
                    .chassis_max_temp_c
                    .or_else(|| snapshot.chassis_temp_c.and(snapshot.chassis_max_temp_c));
                snapshot.cpu_fan_rpm = observe_held(
                    &mut cpu_fan_hold,
                    svc.cpu_fan_rpm,
                    tick_now,
                    reopen_grace_until,
                );
                snapshot.gpu_fan_rpm = observe_held(
                    &mut gpu_fan_hold,
                    svc.gpu_fan_rpm,
                    tick_now,
                    reopen_grace_until,
                );
                if svc.cooling_state.is_some() {
                    snapshot.cooling_state = svc.cooling_state;
                }
                snapshot.history_gap = std::mem::take(&mut pending_history_gap);
                publish(&snapshot);
                snapshot.history_gap = false;
            }
        } else {
            // Zero-telemetry-in-tray / standby: drop all sensor handles, do NOT
            // call `power_status()`, do NOT wipe `snapshot`, and do NOT publish
            // blank snapshots to the UI!
            cpu = None;
            nvidia = None;
            gpu_asleep_streak = 0;
            paused_since.get_or_insert_with(Instant::now);
            snapshot.telemetry_paused = true;
            if suspended {
                cpu_hw_hold.clear();
                cpu_busy_hold = None;
                gpu_hold.clear();
            }
        }
        if visible && !suspended && snapshot.power.ac_connected != ac {
            ac = snapshot.power.ac_connected;
            evaluate_at = Some(Instant::now() + glph_core::battery::debounce(ac));
            retries = 0;
        }
        if settle_check.is_some_and(|at| Instant::now() >= at) {
            settle_check = None;
            evaluate_at.get_or_insert_with(Instant::now);
        }
        if evaluate_at.is_some_and(|at| Instant::now() >= at) {
            evaluate_at = None;
            match &automatic {
                // Through the apply queue: a manual choice always wins.
                Some(submit) => {
                    if let Some(switch) = battery_decision()
                        && !submit(switch)
                    {
                        evaluate_at = Some(Instant::now() + Duration::from_secs(5));
                    }
                }
                None => {
                    if let Some(message) = battery_switch() {
                        *mode_result.lock().unwrap_or_else(|e| e.into_inner()) = Some(message);
                        unsafe {
                            PostMessageW(hwnd as HWND, AUTO_RESULT, 0, 0);
                        }
                    }
                }
            }
        }
        // CPU values need no separate switch: the first visible dashboard
        // requests the session helper once. Transient disconnects automatically
        // reconnect with bounded backoff when elevated (zero UAC prompt loop).
        if start_cpu_reader
            && hardware.is_none()
            && visible
            && !suspended
            && Instant::now() >= cpu_reopen_at
        {
            start_cpu_reader = false;
            if snapshot
                .cpu
                .as_ref()
                .and_then(|c| c.hardware.as_ref())
                .is_none()
            {
                snapshot.cpu_hardware_status = CpuHardwareStatus::Starting;
                publish(&snapshot);
            }
            match crate::cpu_sensor_bridge::CpuSensorBridge::start() {
                Ok(reader) => {
                    hardware = Some(reader);
                    cpu_failures = 0;
                    cpu_recoverable_streak = 0;
                    continue;
                }
                Err(e) => {
                    cpu_failed(&mut snapshot, e.clone());
                    if should_auto_restart_cpu(
                        &e,
                        crate::single_instance::elevated(),
                        cpu_was_active,
                    ) && cpu_failures < 10
                    {
                        cpu_failures = cpu_failures.saturating_add(1);
                        cpu_reopen_at =
                            Instant::now() + crate::telemetry_worker::retry_backoff(cpu_failures);
                        start_cpu_reader = true;
                    }
                    publish(&snapshot);
                }
            }
        }
        let poll_interval =
            Duration::from_millis(u64::from(crate::telemetry_worker::live_poll_interval_ms()));
        // Fast 250 ms warmup tick right after baseline creation so initial CPU
        // utilization / package power appear immediately even at 3 s / 5 s poll.
        let needs_warmup = visible
            && !suspended
            && (reopen_grace_until.is_some_and(|until| Instant::now() < until)
                || snapshot.cpu.as_ref().is_some_and(|c| {
                    c.busy_percent.is_none()
                        || (matches!(snapshot.cpu_hardware_status, CpuHardwareStatus::Active)
                            && c.package_power_w.is_none())
                }));
        let reconnect_at = if visible && !suspended {
            [
                (start_cpu_reader && hardware.is_none()).then_some(cpu_reopen_at),
                (nvidia.is_none() && reopen_at > Instant::now()).then_some(reopen_at),
            ]
            .into_iter()
            .flatten()
            .min()
        } else {
            None
        };
        let wait = [evaluate_at, settle_check, reconnect_at]
            .into_iter()
            .flatten()
            .min()
            .map(|at| at.saturating_duration_since(Instant::now()));
        let request = if (visible && !suspended) || wait.is_some() {
            let limit = if visible && !suspended {
                if needs_warmup {
                    Duration::from_millis(250).min(poll_interval)
                } else {
                    poll_interval
                }
            } else {
                Duration::MAX
            };
            match rx.recv_timeout(wait.map_or(limit, |w| w.min(limit))) {
                Ok(request) => Some(request),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        } else {
            match rx.recv() {
                Ok(request) => Some(request),
                Err(_) => break,
            }
        };
        let reset_hardware = matches!(&request, Some(Request::Refresh | Request::Power));
        match request {
            Some(Request::Stop) => break,
            Some(Request::Visibility(value)) => {
                let was_visible = visible;
                visible = value;
                if value && !was_visible {
                    if paused_since.take().is_some() {
                        pending_history_gap = true;
                        reopen_grace_until = Some(Instant::now() + REOPEN_GRACE_DURATION);
                    }
                    reopen_at = Instant::now();
                    cpu_reopen_at = Instant::now();
                } else if !value {
                    paused_since.get_or_insert_with(Instant::now);
                }
            }
            Some(Request::PollInterval(ms)) => {
                crate::telemetry_worker::set_live_poll_interval_ms(ms);
            }
            Some(Request::Refresh) => {
                cpu = None;
                start_cpu_reader = hardware.is_none();
                cpu_failures = 0;
                cpu_reopen_at = Instant::now();
                snapshot.inventory = crate::inventory::read();
                nvidia = None;
                gpu_failures = 0;
                reopen_at = Instant::now();
                reopen_grace_until = Some(Instant::now() + REOPEN_GRACE_DURATION);
            }
            Some(Request::Power) => {
                // Resume or source change: debounced level check (Windows may
                // not report a plug change made during sleep).
                let current_ac = glph_platform::power_status().ac_connected;
                ac = current_ac;
                evaluate_at = Some(Instant::now() + glph_core::battery::debounce(current_ac));
                retries = 0;
                cpu = None;
                nvidia = None;
                gpu_failures = 0;
                reopen_at = Instant::now();
            }
            Some(Request::BatteryFailed) => {
                // Firmware and drivers may not be ready right after a source
                // change or resume: try again a few times, then rest until
                // the next power event.
                if let Some(delay) = glph_core::battery::RETRY_DELAYS.get(retries) {
                    retries += 1;
                    evaluate_at = Some(Instant::now() + *delay);
                }
            }
            None => (),
        }
        if let Some(reader) = hardware.as_mut()
            && (!visible || suspended || reset_hardware)
        {
            match reader.pause() {
                Ok(()) => {
                    if !visible || suspended {
                        // Keep status quiet while hidden so UI never flashes on resume.
                    } else {
                        snapshot.cpu_hardware_status = CpuHardwareStatus::Paused;
                    }
                }
                Err(e) => {
                    hardware = None;
                    cpu_failed(&mut snapshot, e.clone());
                    if should_auto_restart_cpu(
                        &e,
                        crate::single_instance::elevated(),
                        cpu_was_active,
                    ) {
                        cpu_failures = cpu_failures.saturating_add(1);
                        cpu_reopen_at =
                            Instant::now() + crate::telemetry_worker::retry_backoff(cpu_failures);
                        start_cpu_reader = true;
                    }
                }
            }
        }
    }
}

fn graphics_name(mode: GraphicsMode) -> &'static str {
    match mode {
        GraphicsMode::Hybrid => t("mux.hybrid"),
        GraphicsMode::Discrete => t("mux.discrete"),
    }
}
/// Whether the last graphics mode chosen in this boot still waits for a restart.
fn restart_pending() -> bool {
    glph_platform::profile_store::ProfileStore::user_data()
        .ok()
        .and_then(|store| store.graphics_mode())
        .is_some_and(|record| record.restart_pending(glph_platform::boot_unix_s()))
}
/// Shows the saved fan and graphics choices; without a record the graphics
/// switch shows the default Hybrid.
unsafe fn sync_switches(hwnd: HWND) {
    unsafe {
        let store = glph_platform::profile_store::ProfileStore::user_data().ok();
        let fan = store.as_ref().map(|s| s.fan_mode()).unwrap_or_default();
        let graphics = store.as_ref().and_then(|s| s.graphics_mode());
        crate::switch::select(GetDlgItem(hwnd, FAN_SWITCH as i32), fan.index());
        crate::switch::select(
            GetDlgItem(hwnd, MUX_SWITCH as i32),
            graphics.map(|r| r.mode).unwrap_or_default().index(),
        );
        let pending = graphics.is_some_and(|r| r.restart_pending(glph_platform::boot_unix_s()));
        SetWindowTextW(
            GetDlgItem(hwnd, MUX_NOTE),
            wide(if pending { t("mux.restart_note") } else { "" }).as_ptr(),
        );
    }
}
unsafe fn reload_modes(hwnd: HWND, state: &State) {
    unsafe {
        if state.profile.get().is_null() {
            return;
        }
        let result = glph_platform::profile_store::ProfileStore::user_data().and_then(|s| s.list());
        if let Ok(profiles) = result {
            let entries = profiles
                .into_iter()
                .map(|p| (p.id, p.name))
                .collect::<Vec<_>>();
            SendMessageW(state.profile.get(), CB_RESETCONTENT, 0, 0);
            for (label, _) in DEFAULT_MODES {
                SendMessageW(
                    state.profile.get(),
                    CB_ADDSTRING,
                    0,
                    wide(&tf("mode.default_entry", &[&t(label)])).as_ptr() as isize,
                );
            }
            let mut selected = state.preview_index.get().min(DEFAULT_MODES.len() - 1);
            for (i, (id, name)) in entries.iter().enumerate() {
                SendMessageW(
                    state.profile.get(),
                    CB_ADDSTRING,
                    0,
                    wide(name).as_ptr() as isize,
                );
                if state.selected_custom.borrow().as_ref() == Some(id) {
                    selected = i + DEFAULT_MODES.len();
                }
            }
            if selected < DEFAULT_MODES.len() {
                *state.selected_custom.borrow_mut() = None;
            }
            *state.custom_profiles.borrow_mut() = entries;
            SendMessageW(state.profile.get(), CB_SETCURSEL, selected, 0);
            SetWindowTextW(
                state.preview.get(),
                wide(&state.mode_status.borrow()).as_ptr(),
            );
            for control in [state.profile.get(), GetDlgItem(hwnd, APPLY as i32)] {
                windows_sys::Win32::UI::Input::KeyboardAndMouse::EnableWindow(
                    control,
                    (!state.applying_preset.get()) as i32,
                );
            }
        } else {
            SetWindowTextW(
                GetDlgItem(hwnd, 181),
                wide(t("mode.presets_unreadable")).as_ptr(),
            );
        }
    }
}

// SAFETY: Called only on the UI thread for the live, owned State bound to hwnd.
unsafe fn redraw(state: &State) {
    if state.details.get().is_null() {
        return;
    }
    let snapshot = state
        .snapshot
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    unsafe {
        if let Some(snapshot) = snapshot {
            let hwnd = GetParent(state.details.get());
            crate::dashboard::update(hwnd, &state.theme, &snapshot);
        }
    }
}

// Retain the tray/event window, but release the native dashboard controls while
// hidden. Hardware state and approval belong to the worker, not these views.
unsafe fn show_dashboard(hwnd: HWND, state: &State) {
    unsafe {
        if state.details.get().is_null() {
            crate::dashboard::create(hwnd, &state.theme);
            state.details.set(GetDlgItem(hwnd, 180));
            state.profile.set(GetDlgItem(hwnd, PROFILE as i32));
            state.preview.set(GetDlgItem(hwnd, 181));
            reload_modes(hwnd, state);
            sync_switches(hwnd);
            redraw(state);
        }
        ShowWindow(hwnd, SW_RESTORE);
        SetForegroundWindow(hwnd);
        let _ = state.tx.send(Request::Visibility(true));
    }
}
unsafe fn hide_dashboard(hwnd: HWND, state: &State) {
    unsafe {
        ShowWindow(hwnd, SW_HIDE);
        let _ = state.tx.send(Request::Visibility(false));
        let mut child = GetWindow(hwnd, GW_CHILD);
        while !child.is_null() {
            let next = GetWindow(child, GW_HWNDNEXT);
            DestroyWindow(child);
            child = next;
        }
        state.details.set(ptr::null_mut());
        state.profile.set(ptr::null_mut());
        state.preview.set(ptr::null_mut());
    }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: Win32 owns message dispatch on one thread. State is boxed in run()
    // and lives until after WM_DESTROY, the message loop and worker shutdown.
    unsafe {
        if message == WM_NCCREATE {
            let create = &*(lparam as *const CREATESTRUCTW);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
        }
        let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut State;
        if state_ptr.is_null() {
            return DefWindowProcW(hwnd, message, wparam, lparam);
        }
        // Shared references plus Cell allow reentrant child-window notifications
        // without aliasing a Rust &mut State across a Windows call.
        let state = &*state_ptr;
        let activate = crate::single_instance::activation_message();
        if activate != 0 && message == activate {
            // Another launch asked for the dashboard.
            show_dashboard(hwnd, state);
            return 0;
        }
        if state.taskbar_message != 0 && message == state.taskbar_message {
            // MODIFY/ADD is idempotent even if Explorer broadcasts twice.
            if !state.tray.ensure(hwnd) && !state.tray.retrying() && IsWindowVisible(hwnd) == 0 {
                show_dashboard(hwnd, state);
            }
            return 0;
        }
        if let Some(color) = state.theme.color(message, wparam, lparam) {
            return color;
        }
        match message {
            WM_CREATE => {
                crate::dashboard::create(hwnd, &state.theme);
                state.details.set(GetDlgItem(hwnd, 180));
                state.profile.set(GetDlgItem(hwnd, PROFILE as i32));
                state.preview.set(GetDlgItem(hwnd, 181));
                reload_modes(hwnd, state);
                sync_switches(hwnd);
                if [
                    state.details.get(),
                    state.profile.get(),
                    state.preview.get(),
                ]
                .iter()
                .any(|h| h.is_null())
                {
                    return -1;
                }
                state.theme.frame(hwnd);
                // Explorer must be able to notify this window even if the app
                // was launched elevated. Allow only this registered message.
                if state.taskbar_message != 0 {
                    ChangeWindowMessageFilterEx(
                        hwnd,
                        state.taskbar_message,
                        MSGFLT_ALLOW,
                        ptr::null_mut(),
                    );
                }
                crate::single_instance::accept_activation(hwnd);
                state.tray.ensure(hwnd);
                0
            }
            WM_TIMER if wparam == crate::tray::RETRY_TIMER => {
                if !state.tray.retry(hwnd) && IsWindowVisible(hwnd) == 0 {
                    // Rebuild controls too: hidden dashboards released them.
                    show_dashboard(hwnd, state);
                }
                0
            }
            WM_ERASEBKGND => {
                crate::dashboard::paint(hwnd, &state.theme, wparam as HDC);
                1
            }
            WM_PRINTCLIENT => {
                crate::dashboard::paint(hwnd, &state.theme, wparam as HDC);
                0
            }
            WM_PAINT => {
                let mut paint: PAINTSTRUCT = std::mem::zeroed();
                let dc = BeginPaint(hwnd, &mut paint);
                crate::dashboard::paint(hwnd, &state.theme, dc);
                EndPaint(hwnd, &paint);
                0
            }
            WM_DRAWITEM => {
                let item = &*(lparam as *const windows_sys::Win32::UI::Controls::DRAWITEMSTRUCT);
                if item.CtlID == MODE_INFO as u32 {
                    state.theme.info(item);
                    1
                } else if item.CtlType == windows_sys::Win32::UI::Controls::ODT_BUTTON {
                    state.theme.button(
                        item,
                        state.theme.body,
                        item.CtlID == GPU_PROFILES as u32 || item.CtlID == APPLY as u32,
                    );
                    1
                } else {
                    DefWindowProcW(hwnd, message, wparam, lparam)
                }
            }
            WM_GETMINMAXINFO => {
                let info = &mut *(lparam as *mut MINMAXINFO);
                info.ptMinTrackSize = POINT { x: 960, y: 750 };
                0
            }
            WM_COMMAND => {
                let id = wparam & 0xffff;
                // Owner-drawn buttons also send non-click notifications.
                // Focus/paint/double-click notifications cannot trigger actions.
                if id != PROFILE && (wparam >> 16) as u32 != BN_CLICKED {
                    return 0;
                }
                if id == MODE_INFO {
                    MessageBoxW(
                        hwnd,
                        wide(t("info.mode")).as_ptr(),
                        wide(t("dash.mode")).as_ptr(),
                        MB_OK | MB_ICONINFORMATION,
                    );
                }
                if id == REFRESH {
                    reload_modes(hwnd, state);
                    let _ = state.tx.send(Request::Refresh);
                }
                if id == FAN_SWITCH && !state.applying_preset.get() {
                    let index = crate::switch::selection(lparam as HWND);
                    if let Some(mode) = FanMode::from_index(index) {
                        begin_control(hwnd, state, ControlRequest::FanMode(mode));
                    }
                }
                if id == MUX_SWITCH && !state.applying_preset.get() {
                    let index = crate::switch::selection(lparam as HWND);
                    if let Some(mode) = GraphicsMode::from_index(index) {
                        begin_control(hwnd, state, ControlRequest::Graphics(mode));
                    }
                }
                if id == GPU_PROFILES || id == CURVES || id == KEYBOARD {
                    match std::env::current_exe().and_then(|path| {
                        std::process::Command::new(path)
                            .args(["--lang", crate::i18n::language_code()])
                            .arg(match id {
                                CURVES => "fan-ui",
                                KEYBOARD => "keyboard-ui",
                                _ => "presets-ui",
                            })
                            .spawn()
                    }) {
                        Ok(_) => {}
                        Err(error) => {
                            SetWindowTextW(
                                state.preview.get(),
                                wide(&tf("main.open_failed", &[&error])).as_ptr(),
                            );
                        }
                    }
                }
                if id == PROFILE && (wparam >> 16) as u32 == CBN_SELENDOK {
                    // Choosing only selects; "Anwenden" applies.
                    SetWindowTextW(state.preview.get(), wide(t("mode.apply_hint")).as_ptr());
                }
                if id == APPLY && !state.applying_preset.get() {
                    let index = SendMessageW(state.profile.get(), CB_GETCURSEL, 0, 0);
                    if index >= DEFAULT_MODES.len() as isize {
                        let selected = state
                            .custom_profiles
                            .borrow()
                            .get(index as usize - DEFAULT_MODES.len())
                            .cloned();
                        if let Some((id, _)) = selected {
                            *state.selected_custom.borrow_mut() = Some(id.clone());
                            begin_control(hwnd, state, ControlRequest::ApplyPreset(id));
                        }
                    } else if index >= 0 {
                        state.preview_index.set(index as usize);
                        *state.selected_custom.borrow_mut() = None;
                        begin_control(
                            hwnd,
                            state,
                            ControlRequest::ApplyMode(DEFAULT_MODES[index as usize].1),
                        );
                    }
                }
                if id == SETTINGS {
                    if let Err(error) = crate::settings_ui::run(hwnd) {
                        MessageBoxW(
                            hwnd,
                            wide(&crate::i18n::error_message(&error)).as_ptr(),
                            wide(t("settings.title")).as_ptr(),
                            MB_OK | MB_ICONERROR,
                        );
                    }
                    if let Ok(store) = glph_platform::profile_store::ProfileStore::user_data() {
                        state.close_to_tray.set(store.close_to_tray());
                    }
                }
                if id == SHOW as usize {
                    show_dashboard(hwnd, state);
                }
                if id == EXIT as usize {
                    request_exit(hwnd, state);
                }
                0
            }
            UPDATE => {
                redraw(state);
                // A one-time fan-service notice (missing installation) goes to
                // the status line, unless a control result is being shown.
                if let Some(notice) =
                    crate::preset_hold::take_notice().or_else(crate::fan_watch::take_notice)
                    && !state.applying_preset.get()
                {
                    *state.mode_status.borrow_mut() = notice.clone();
                    if !state.preview.get().is_null() {
                        SetWindowTextW(state.preview.get(), wide(&notice).as_ptr());
                    }
                }
                0
            }
            AUTO_RESULT => {
                // A battery result is not completion of an in-flight manual
                // command. It must never unlock controls or allow early exit.
                let result = state
                    .auto_result
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take();
                if !state.applying_preset.get()
                    && let Some(message) = result
                {
                    *state.mode_status.borrow_mut() = message.clone();
                    if !state.preview.get().is_null() {
                        SetWindowTextW(state.preview.get(), wide(&message).as_ptr());
                    }
                }
                0
            }
            MODE_RESULT => {
                state.applying_preset.set(false);
                if !state.profile.get().is_null() {
                    for control in [
                        state.profile.get(),
                        GetDlgItem(hwnd, APPLY as i32),
                        GetDlgItem(hwnd, FAN_SWITCH as i32),
                        GetDlgItem(hwnd, MUX_SWITCH as i32),
                    ] {
                        windows_sys::Win32::UI::Input::KeyboardAndMouse::EnableWindow(control, 1);
                    }
                }
                if let Some(outcome) = state
                    .mode_result
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take()
                {
                    let message = outcome.message;
                    sync_switches(hwnd);
                    *state.mode_status.borrow_mut() = message.clone();
                    if !state.preview.get().is_null() {
                        SetWindowTextW(
                            state.preview.get(),
                            wide(&crate::i18n::message(&message)).as_ptr(),
                        );
                    }
                }
                if state.exit_after_control.get() {
                    DestroyWindow(hwnd);
                }
                0
            }
            WM_ACTIVATE => {
                if wparam & 0xffff != WA_INACTIVE as usize {
                    reload_modes(hwnd, state);
                }
                0
            }
            CPU_READER_PID => state
                .snapshot
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .and_then(|s| s.cpu_reader_pid)
                .unwrap_or(0) as isize,
            POWER_STATE => {
                let power = *state.power.lock().unwrap_or_else(|e| e.into_inner());
                ((power.generation << 2)
                    | u64::from(power.suspended)
                    | (u64::from(!power.display_on) << 1)) as isize
            }
            WM_POWERBROADCAST => {
                if let Some(event) = crate::power_events::decode(wparam as u32, lparam) {
                    let changed = state
                        .power
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .observe(event);
                    if changed {
                        let _ = state.tx.send(Request::Power);
                    }
                }
                1
            }
            TRAY => {
                // Version 4 packs the icon ID in the high word; the legacy
                // mouse callback has the same low-word event values.
                match lparam as u32 & 0xFFFF {
                    WM_LBUTTONUP | WM_LBUTTONDBLCLK | NIN_SELECT | crate::tray::KEY_SELECT => {
                        show_dashboard(hwnd, state);
                    }
                    WM_RBUTTONUP | WM_CONTEXTMENU => {
                        let menu = CreatePopupMenu();
                        AppendMenuW(
                            menu,
                            MF_STRING,
                            SHOW as usize,
                            wide(t("tray.open")).as_ptr(),
                        );
                        AppendMenuW(
                            menu,
                            MF_STRING,
                            SETTINGS,
                            wide(t("settings.title")).as_ptr(),
                        );
                        AppendMenuW(
                            menu,
                            MF_STRING,
                            EXIT as usize,
                            wide(t("tray.exit")).as_ptr(),
                        );
                        let mut point = POINT { x: 0, y: 0 };
                        GetCursorPos(&mut point);
                        SetForegroundWindow(hwnd);
                        TrackPopupMenu(
                            menu,
                            TPM_RIGHTBUTTON,
                            point.x,
                            point.y,
                            0,
                            hwnd,
                            ptr::null(),
                        );
                        DestroyMenu(menu);
                        PostMessageW(hwnd, WM_NULL, 0, 0);
                    }
                    _ => (),
                }
                0
            }
            WM_SIZE if wparam == SIZE_MINIMIZED as usize && state.close_to_tray.get() => {
                // A cached success cannot prove the shell still has the icon.
                if state.tray.ensure(hwnd) {
                    hide_dashboard(hwnd, state);
                } else {
                    show_dashboard(hwnd, state);
                }
                0
            }
            WM_SIZE => {
                crate::dashboard::layout(hwnd);
                0
            }
            WM_CLOSE => {
                if state.close_to_tray.get() {
                    if state.tray.ensure(hwnd) {
                        hide_dashboard(hwnd, state);
                    } else {
                        show_dashboard(hwnd, state);
                    }
                } else {
                    request_exit(hwnd, state);
                }
                0
            }
            WM_DESTROY => {
                let _ = state.tx.send(Request::Stop);
                let _ = state.control_tx.send(ControlRequest::Stop);
                state.tray.remove(hwnd);
                PostQuitMessage(0);
                0
            }
            _ => DefWindowProcW(hwnd, message, wparam, lparam),
        }
    }
}

unsafe fn begin_control(hwnd: HWND, state: &State, request: ControlRequest) {
    if state.applying_preset.replace(true) {
        return;
    }
    unsafe {
        for id in [PROFILE, APPLY, FAN_SWITCH, MUX_SWITCH] {
            windows_sys::Win32::UI::Input::KeyboardAndMouse::EnableWindow(
                GetDlgItem(hwnd, id as i32),
                0,
            );
        }
        *state.mode_status.borrow_mut() = t("control.working").into();
        if !state.preview.get().is_null() {
            SetWindowTextW(state.preview.get(), wide(t("control.working")).as_ptr());
        }
        if state.control_tx.send(request).is_err() {
            state.applying_preset.set(false);
            for id in [PROFILE, APPLY, FAN_SWITCH, MUX_SWITCH] {
                windows_sys::Win32::UI::Input::KeyboardAndMouse::EnableWindow(
                    GetDlgItem(hwnd, id as i32),
                    1,
                );
            }
            *state.mode_status.borrow_mut() = t("control.unavailable").into();
            if !state.preview.get().is_null() {
                SetWindowTextW(state.preview.get(), wide(t("control.unavailable")).as_ptr());
            }
        }
    }
}
unsafe fn request_exit(hwnd: HWND, state: &State) {
    unsafe {
        if state.applying_preset.get() {
            state.exit_after_control.set(true);
            if !state.preview.get().is_null() {
                SetWindowTextW(state.preview.get(), wide(t("common.finishing")).as_ptr());
            }
        } else {
            DestroyWindow(hwnd);
        }
    }
}
pub fn run(start_in_tray: bool) -> Result<(), String> {
    crate::slint_ui::run(start_in_tray, 0, false, None)
}
pub fn preview(path: &std::path::Path) -> Result<(), String> {
    run_window(false, Some(path), [1140, 780])
}
pub fn preview_sized(path: &std::path::Path, size: [i32; 2]) -> Result<(), String> {
    if size[0] < 960 || size[1] < 750 || size[0] > 2000 || size[1] > 1400 {
        return Err(t("error.preview_size").into());
    }
    run_window(false, Some(path), size)
}
fn run_window(
    start_in_tray: bool,
    preview: Option<&std::path::Path>,
    size: [i32; 2],
) -> Result<(), String> {
    let (tx, rx) = mpsc::channel();
    let (control_tx, control_rx) = mpsc::channel();
    let shared = Arc::new(Mutex::new(None));
    let power = Arc::new(Mutex::new(Sampling::default()));
    // Show what was applied last instead of a default mode: a preset with
    // Dynamic Boost sets its own HP mode, so the mode list would mislead.
    let (preview_index, selected_custom) =
        match glph_platform::profile_store::ProfileStore::user_data()
            .ok()
            .and_then(|store| store.ac_selection())
        {
            Some(Selection::Preset(id)) => (1, Some(id)),
            Some(Selection::Mode(mode)) => (
                DEFAULT_MODES
                    .iter()
                    .position(|(_, m)| *m == mode)
                    .unwrap_or(1),
                None,
            ),
            None => (1, None),
        };
    let mut state = Box::new(State {
        tx,
        control_tx,
        snapshot: shared.clone(),
        power: power.clone(),
        details: Cell::new(ptr::null_mut()),
        profile: Cell::new(ptr::null_mut()),
        preview: Cell::new(ptr::null_mut()),
        tray: crate::tray::TrayIcon::default(),
        taskbar_message: 0,
        theme: crate::theme::Theme::new(),
        preview_index: Cell::new(preview_index),
        custom_profiles: RefCell::new(vec![]),
        selected_custom: RefCell::new(selected_custom),
        mode_result: Arc::new(Mutex::new(None)),
        auto_result: Arc::new(Mutex::new(None)),
        applying_preset: Cell::new(false),
        exit_after_control: Cell::new(false),
        mode_status: RefCell::new(
            last_apply_status().unwrap_or_else(|| t("mode.bios_unreadable").into()),
        ),
        close_to_tray: Cell::new(
            glph_platform::profile_store::ProfileStore::user_data()
                .map_or(true, |s| s.close_to_tray()),
        ),
    });
    // SAFETY: All window/class strings are nul-terminated. Box owns the stable
    // state address; Windows objects and power registrations are cleaned up.
    unsafe {
        let instance = GetModuleHandleW(ptr::null());
        let class_name = wide(CLASS);
        let class = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            hCursor: LoadCursorW(ptr::null_mut(), IDC_ARROW),
            hIcon: crate::native_ui::app_icon(SM_CXICON),
            hIconSm: crate::native_ui::app_icon(SM_CXSMICON),
            hbrBackground: state.theme.background,
            lpszClassName: class_name.as_ptr(),
            ..std::mem::zeroed()
        };
        if RegisterClassExW(&class) == 0 {
            return Err(tf("error.window", &[&std::io::Error::last_os_error()]));
        }
        state.taskbar_message = RegisterWindowMessageW(wide("TaskbarCreated").as_ptr());
        let hwnd = CreateWindowExW(
            0,
            class_name.as_ptr(),
            wide(APP_NAME).as_ptr(),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            size[0],
            size[1],
            ptr::null_mut(),
            ptr::null_mut(),
            instance,
            (&mut *state as *mut State).cast(),
        );
        if hwnd.is_null() {
            UnregisterClassW(class_name.as_ptr(), instance);
            return Err(tf("error.window", &[&std::io::Error::last_os_error()]));
        }
        let power_notifications = match crate::power_events::Notifications::register(hwnd) {
            Ok(notifications) => notifications,
            Err(error) => {
                DestroyWindow(hwnd);
                UnregisterClassW(class_name.as_ptr(), instance);
                return Err(tf("error.window", &[&error]));
            }
        };
        let initially_visible = !start_in_tray || !state.tray.registered();
        let worker_hwnd = hwnd as usize;
        let mode_result = state.auto_result.clone();
        let control_result = state.mode_result.clone();
        let controls =
            thread::spawn(move || control_worker(worker_hwnd, control_rx, control_result));
        // Previews never request Windows approval.
        let auto_cpu = preview.is_none();
        let worker = thread::spawn(move || {
            worker(
                worker_hwnd,
                rx,
                shared,
                initially_visible,
                mode_result,
                auto_cpu,
                power,
                None,
            )
        });
        if initially_visible && preview.is_none() {
            ShowWindow(hwnd, SW_SHOW);
        }
        let mut message: MSG = std::mem::zeroed();
        let result = loop {
            let status = GetMessageW(&mut message, ptr::null_mut(), 0, 0);
            if status == 0 {
                break Ok(());
            }
            if status == -1 {
                let error = std::io::Error::last_os_error();
                DestroyWindow(hwnd);
                break Err(tf("error.window", &[&error]));
            }
            if IsDialogMessageW(hwnd, &message) == 0 {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
            if message.message == UPDATE
                && let Some(path) = preview
            {
                let render = crate::curve_widget::render_window(hwnd, path);
                DestroyWindow(hwnd);
                break render;
            }
        };
        let _ = state.tx.send(Request::Stop);
        let _ = state.control_tx.send(ControlRequest::Stop);
        // Read-only driver calls can still block inside a vendor DLL. UI shutdown
        // must not wait forever; process exit ends any detached telemetry thread.
        for _ in 0..20 {
            if worker.is_finished() {
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }
        if worker.is_finished() {
            let _ = worker.join();
        }
        if controls.is_finished() {
            let _ = controls.join();
        }
        drop(power_notifications);
        UnregisterClassW(class_name.as_ptr(), instance);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cpu_failure_copy_separates_permanent_support_from_approval_and_read_recovery() {
        let missing = cpu_error_message(
            "This build has no staged signed CPU module; use scripts/prepare-cpu-module.ps1",
        );
        assert_eq!(missing, t("cpu_error.no_module"));
        assert!(!missing.contains("scripts/"));
        let unsupported =
            cpu_error_message("CPU sensors are qualified only for HP8E35/F.13/Ryzen9 8940HX");
        assert_eq!(unsupported, t("cpu_error.unsupported"));
        let driver =
            cpu_error_message("PawnIO driver hash differs from the measured 2.2.0 contract");
        assert_eq!(driver, t("cpu_error.driver_version"));
        assert_eq!(
            cpu_error_message(
                "CPU-Sensorfreigabe nicht erfolgt: operation cancelled (os error 1223)"
            ),
            t("cpu_error.cancelled")
        );
        assert_eq!(
            cpu_error_message("CPU reader disconnected"),
            t("cpu_error.disconnected")
        );
    }
    #[test]
    fn cpu_status_line_is_empty_while_measuring_and_explains_other_states() {
        let mut snapshot = Snapshot {
            cpu: Some(glph_core::CpuSample::default()),
            cpu_hardware_status: CpuHardwareStatus::Active,
            ..Default::default()
        };
        assert!(crate::dashboard::cpu_detail(&snapshot).is_empty());
        snapshot.cpu_hardware_status = CpuHardwareStatus::Paused;
        assert!(crate::dashboard::cpu_detail(&snapshot).is_empty());
        snapshot.cpu_hardware_status = CpuHardwareStatus::Off;
        assert_eq!(crate::dashboard::cpu_detail(&snapshot), t("dash.cpu_off"));
        snapshot.cpu_hardware_status = CpuHardwareStatus::Starting;
        assert_eq!(
            crate::dashboard::cpu_detail(&snapshot),
            t("dash.cpu_starting")
        );
    }

    #[test]
    fn measured_cpu_clocks_come_only_from_hardware_and_hide_after_pause() {
        use glph_core::{CpuHardwareSample, cpu::*};
        let mut snapshot = Snapshot {
            cpu: Some(glph_core::CpuSample {
                busy_percent: Some(12.5),
                hardware: Some(CpuHardwareSample {
                    package_power_w: Some(35.0),
                    temperature_c: Some(55.0),
                    power_interval_ms: Some(1100),
                    ..Default::default()
                }),
                ..Default::default()
            }),
            cpu_hardware_status: CpuHardwareStatus::Active,
            ..Default::default()
        };
        assert!(!crate::dashboard::cpu_load_line(&snapshot).contains("MHz"));
        assert_eq!(
            crate::dashboard::cpu_detail(&snapshot),
            t("dash.effective_clock_measuring")
        );
        let hardware = snapshot.cpu.as_mut().unwrap().hardware.as_mut().unwrap();
        hardware.effective_clocks = Some(CpuEffectiveClocks {
            source: CpuClockSource::AmdAperfReadOnly,
            logical_processor_count: 2,
            processors: vec![
                CpuLogicalClock {
                    logical_processor: 0,
                    effective_mhz: 135.0,
                    interval_ms: 1100,
                },
                CpuLogicalClock {
                    logical_processor: 1,
                    effective_mhz: 3705.0,
                    interval_ms: 1101,
                },
            ],
        });
        let line = crate::dashboard::cpu_load_line(&snapshot);
        assert!(line.contains("3705") && line.contains(&crate::i18n::number("12.5")));
        assert!(!line.contains("2401"));
        assert!(crate::dashboard::cpu_detail(&snapshot).contains(&crate::i18n::number("1.1")));
        snapshot.cpu_hardware_status = CpuHardwareStatus::Paused;
        assert!(!crate::dashboard::cpu_load_line(&snapshot).contains("3705"));
        assert!(crate::dashboard::cpu_detail(&snapshot).is_empty());
        snapshot.cpu_hardware_status = CpuHardwareStatus::Active;
        let hardware = snapshot.cpu.as_mut().unwrap().hardware.as_mut().unwrap();
        hardware.effective_clocks = None;
        hardware
            .warnings
            .push("CPU effective clock measurement unavailable: reset".into());
        assert_eq!(
            crate::dashboard::cpu_detail(&snapshot),
            t("dash.effective_clock_unavailable")
        );
        assert_eq!(
            snapshot
                .cpu
                .as_ref()
                .unwrap()
                .hardware
                .as_ref()
                .unwrap()
                .package_power_w,
            Some(35.0)
        );
    }

    #[test]
    fn cpu_auto_restart_recovers_elevated_disconnects_never_uac_or_unsupported() {
        assert!(should_auto_restart_cpu(
            "CPU reader disconnected",
            true,
            true
        ));
        assert!(should_auto_restart_cpu(
            "CPU reader timed out; old sensor values were discarded",
            true,
            false
        ));
        assert!(!should_auto_restart_cpu(
            "CPU reader disconnected",
            false,
            true
        ));
        assert!(!should_auto_restart_cpu(
            "CPU_SENSOR_APPROVAL_FAILED: 1223",
            true,
            true
        ));
        assert!(!should_auto_restart_cpu(
            "CPU sensors are qualified only for HP8E35/F.13/Ryzen9 8940HX",
            true,
            true
        ));
        assert!(!should_auto_restart_cpu(
            "PawnIO must already be installed and running",
            true,
            true
        ));
    }

    #[test]
    fn stale_hold_prevents_transient_blank_flicker_and_expires_cleanly() {
        let t0 = Instant::now();
        let mut cpu_hold = CpuHwHold::default();
        let full = glph_core::CpuHardwareSample {
            temperature_c: Some(68.0),
            package_power_w: Some(45.0),
            power_interval_ms: Some(1000),
            ccd1_temp_c: Some(64.5),
            ..Default::default()
        };
        let first = cpu_hold.merge(Some(&full), t0, None).unwrap();
        assert_eq!(first.temperature_c, Some(68.0));
        assert_eq!(first.package_power_w, Some(45.0));

        // Recovery tick has Tctl but missing RAPL baseline -> previous power is held!
        let recovery = glph_core::CpuHardwareSample {
            temperature_c: Some(70.0),
            package_power_w: None,
            power_interval_ms: None,
            ..Default::default()
        };
        let merged = cpu_hold
            .merge(Some(&recovery), t0 + Duration::from_millis(500), None)
            .unwrap();
        assert_eq!(merged.temperature_c, Some(70.0));
        assert_eq!(merged.package_power_w, Some(45.0));
        assert_eq!(merged.ccd1_temp_c, Some(64.5));

        // GPU transient disconnect holds across grace window, then expires after > 4s & > 3 ticks.
        let mut gpu_hold = GpuHold::default();
        let g = glph_core::GpuSample {
            name: "RTX 5070 Laptop GPU".into(),
            temperature_c: Some(52),
            temperature_exact_c: Some(51.7),
            memory_temp_c: Some(56.0),
            power_w: Some(34.5),
            ..Default::default()
        };
        assert!(gpu_hold.merge(Some(&g), t0, None).is_some());
        for i in 1..=3u64 {
            let held = gpu_hold
                .merge(None, t0 + Duration::from_millis(i * 500), None)
                .unwrap();
            assert_eq!(held.temperature_c, Some(52));
            assert_eq!(held.memory_temp_c, Some(56.0));
        }
        // After 4+ seconds and > 3 missed ticks, stale value clears cleanly.
        assert!(
            gpu_hold
                .merge(None, t0 + Duration::from_secs(5), None)
                .is_none()
        );
    }
}
