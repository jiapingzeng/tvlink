//! A Windows service that listens to the service control manager.

use std::{
    ffi::{OsString, c_void},
    os::windows::io::AsRawHandle,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};

use anyhow::{Context, Result};
use windows::{
    Win32::{
        Foundation::{FreeLibrary, HANDLE},
        Globalization::{EnumUILanguagesW, MUI_LANGUAGE_NAME, SetThreadPreferredUILanguages},
        System::{
            EventLog::{
                EVT_HANDLE, EVT_SUBSCRIBE_NOTIFY_ACTION, EvtClose, EvtRender, EvtRenderEventXml,
                EvtSubscribe, EvtSubscribeActionDeliver, EvtSubscribeToFutureEvents,
            },
            LibraryLoader::{LOAD_LIBRARY_AS_DATAFILE, LOAD_LIBRARY_AS_IMAGE_RESOURCE, LoadLibraryExW},
            Power::RegisterPowerSettingNotification,
            SystemServices::GUID_CONSOLE_DISPLAY_STATE,
        },
        UI::WindowsAndMessaging::{DEVICE_NOTIFY_SERVICE_HANDLE, LoadStringW},
    },
    core::{BOOL, PCWSTR, PWSTR, w},
};
use windows_service::{
    define_windows_service,
    service::{
        DisplayState, PowerBroadcastSetting, PowerEventParam, ServiceControl, ServiceControlAccept,
        ServiceExitCode, ServiceState, ServiceStatus, ServiceType,
    },
    service_control_handler::{self, ServiceControlHandlerResult, ServiceStatusHandle},
    service_dispatcher,
};

use crate::{Handler, PowerEvent, remote};

pub const SERVICE_NAME: &str = "tvlink";

/// Windows allows a service about two seconds to react to a suspend.
const SLEEP_LIMIT: Duration = Duration::from_millis(1800);
const SHUTDOWN_LIMIT: Duration = Duration::from_secs(6);
/// How often to look whether someone uses the PC from elsewhere.
const LOOK: Duration = Duration::from_secs(2);

type Setup = Box<dyn FnOnce() -> Result<Box<dyn Handler>> + Send>;
static SETUP: Mutex<Option<Setup>> = Mutex::new(None);

define_windows_service!(ffi_service_main, service_main);

/// Runs as the service process. Fails when not started by the service manager.
pub fn run_service(
    setup: impl FnOnce() -> Result<Box<dyn Handler>> + Send + 'static,
) -> Result<()> {
    *SETUP.lock().unwrap() = Some(Box::new(setup));
    service_dispatcher::start(SERVICE_NAME, ffi_service_main).context("not started as a service")
}

fn service_main(_: Vec<OsString>) {
    if let Err(error) = service() {
        tracing::error!("service failed: {error:#}");
    }
}

fn service() -> Result<()> {
    let setup = SETUP.lock().unwrap().take().context("no handler")?;
    let (stop, stopped) = mpsc::channel::<()>();
    let handler: Arc<OnceLock<Box<dyn Handler>>> = Arc::default();
    let gate = Arc::new(ResumeGate::default());
    let status: Arc<OnceLock<ServiceStatusHandle>> = Arc::default();

    let control = {
        let (handler, gate, status) = (handler.clone(), gate.clone(), status.clone());
        move |control| {
            let emit = |event, limit| {
                if let Some(handler) = handler.get() {
                    handler(event, limit);
                }
            };
            // Waking takes a while and nothing waits for it.
            let emit_later = |event| {
                let handler = handler.clone();
                std::thread::spawn(move || {
                    if let Some(handler) = handler.get() {
                        handler(event, Duration::MAX);
                    }
                });
            };
            match control {
                ServiceControl::Interrogate => {}
                ServiceControl::Stop => {
                    let _ = stop.send(());
                }
                ServiceControl::Preshutdown => {
                    if let Some(status) = status.get() {
                        let wait = SHUTDOWN_LIMIT + Duration::from_secs(2);
                        let _ = status.set_service_status(state(ServiceState::StopPending, wait));
                    }
                    let restarting = RESTARTING.load(Ordering::SeqCst);
                    let event = if restarting { PowerEvent::Restart } else { PowerEvent::Shutdown };
                    let (handler, stop) = (handler.clone(), stop.clone());
                    std::thread::spawn(move || {
                        if let Some(handler) = handler.get() {
                            handler(event, SHUTDOWN_LIMIT);
                        }
                        let _ = stop.send(());
                    });
                }
                ServiceControl::PowerEvent(PowerEventParam::Suspend) => {
                    gate.suspended();
                    emit(PowerEvent::Sleep, SLEEP_LIMIT);
                }
                ServiceControl::PowerEvent(PowerEventParam::ResumeSuspend) => {
                    if gate.user_is_back() {
                        emit_later(PowerEvent::Wake);
                    }
                }
                ServiceControl::PowerEvent(PowerEventParam::PowerSettingChange(
                    PowerBroadcastSetting::ConsoleDisplayState(display),
                )) => match display {
                    DisplayState::On if gate.user_is_back() => emit_later(PowerEvent::Wake),
                    DisplayState::On => emit_later(PowerEvent::DisplayOn),
                    DisplayState::Off => emit_later(PowerEvent::DisplayOff),
                    DisplayState::Dimmed => {}
                },
                ServiceControl::PowerEvent(_) => {}
                _ => return ServiceControlHandlerResult::NotImplemented,
            }
            ServiceControlHandlerResult::NoError
        }
    };

    let handle = service_control_handler::register(SERVICE_NAME, control)?;
    let _ = status.set(handle);
    handle.set_service_status(state(ServiceState::StartPending, Duration::from_secs(10)))?;

    let run = || -> Result<()> {
        let _ = handler.set(setup()?);
        let _subscription = watch_for_restart();
        // SAFETY: the handle is this service's own and stays valid while it runs.
        let display = unsafe {
            RegisterPowerSettingNotification(
                HANDLE(handle.as_raw_handle()),
                &GUID_CONSOLE_DISPLAY_STATE,
                DEVICE_NOTIFY_SERVICE_HANDLE,
            )
        };
        if let Err(error) = display {
            tracing::warn!(%error, "no display notifications");
        }
        handle.set_service_status(state(ServiceState::Running, Duration::ZERO))?;
        let watcher = handler.clone();
        std::thread::spawn(move || {
            let mut watch = remote::Watch::default();
            loop {
                if let (Some(started), Some(handler)) = (watch.look(remote::in_use()), watcher.get()) {
                    handler(if started { PowerEvent::RemoteStart } else { PowerEvent::RemoteEnd }, Duration::MAX);
                }
                std::thread::sleep(LOOK);
            }
        });
        let start = handler.clone();
        std::thread::spawn(move || {
            if let Some(handler) = start.get() {
                handler(PowerEvent::Start, Duration::MAX);
            }
        });
        let _ = stopped.recv();
        Ok(())
    };
    let result = run();
    let mut last = state(ServiceState::Stopped, Duration::ZERO);
    if result.is_err() {
        last.exit_code = ServiceExitCode::ServiceSpecific(1);
    }
    handle.set_service_status(last)?;
    result
}

fn state(current_state: ServiceState, wait_hint: Duration) -> ServiceStatus {
    let running = current_state == ServiceState::Running;
    ServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state,
        controls_accepted: if running {
            ServiceControlAccept::STOP
                | ServiceControlAccept::PRESHUTDOWN
                | ServiceControlAccept::POWER_EVENT
        } else {
            ServiceControlAccept::empty()
        },
        exit_code: ServiceExitCode::Win32(0),
        checkpoint: 0,
        wait_hint,
        process_id: None,
    }
}

/// Decides when a resume counts as someone being there.
///
/// Windows also resumes by itself for maintenance, and turning the TV on in the
/// middle of the night would be unwelcome. A person is indicated by either
/// `ResumeSuspend` or the display switching on, whichever comes first.
#[derive(Default)]
struct ResumeGate(AtomicBool);

impl ResumeGate {
    fn suspended(&self) {
        self.0.store(true, Ordering::SeqCst);
    }
    /// True once per suspend.
    fn user_is_back(&self) -> bool {
        self.0.swap(false, Ordering::SeqCst)
    }
}

/// Set from the event log, because the service manager reports a restart and a
/// shutdown identically.
static RESTARTING: AtomicBool = AtomicBool::new(false);

struct Subscription(EVT_HANDLE);
impl Drop for Subscription {
    fn drop(&mut self) {
        // SAFETY: closes the handle this value owns.
        let _ = unsafe { EvtClose(self.0) };
    }
}

/// Event 1074 is logged as a shutdown or restart is requested.
fn watch_for_restart() -> Option<Subscription> {
    // SAFETY: the callback matches the required signature and uses no context.
    let subscription = unsafe {
        EvtSubscribe(
            None,
            None,
            w!("System"),
            w!("Event/System[EventID=1074]"),
            None,
            None,
            Some(on_shutdown_event),
            EvtSubscribeToFutureEvents.0,
        )
    };
    match subscription {
        Ok(handle) => Some(Subscription(handle)),
        Err(error) => {
            tracing::warn!(%error, "restarts will look like shutdowns");
            None
        }
    }
}

unsafe extern "system" fn on_shutdown_event(
    action: EVT_SUBSCRIBE_NOTIFY_ACTION,
    _: *const c_void,
    event: EVT_HANDLE,
) -> u32 {
    if action == EvtSubscribeActionDeliver {
        // SAFETY: `event` is valid for the duration of the callback.
        if let Some(xml) = unsafe { render(event) } {
            let kind = shutdown_kind(&xml).unwrap_or_default();
            let restart = is_restart(kind);
            tracing::info!(kind, restart, "shutdown requested");
            RESTARTING.store(restart, Ordering::SeqCst);
        }
    }
    0
}

unsafe fn render(event: EVT_HANDLE) -> Option<String> {
    let (mut used, mut count) = (0, 0);
    let mut buffer = vec![0u16; 8192];
    // SAFETY: the size passed is the buffer's size in bytes.
    unsafe {
        EvtRender(
            None,
            event,
            EvtRenderEventXml.0,
            (buffer.len() * 2) as u32,
            Some(buffer.as_mut_ptr().cast()),
            &mut used,
            &mut count,
        )
    }
    .ok()?;
    Some(String::from_utf16_lossy(&buffer[..used as usize / 2]))
}

fn shutdown_kind(xml: &str) -> Option<&str> {
    let start = ["<Data Name='param5'>", "<Data Name=\"param5\">"]
        .iter()
        .find_map(|tag| xml.find(tag).map(|at| at + tag.len()))?;
    xml[start..].split('<').next()
}

/// Whether an event's action is a restart. Windows logs it as a word in its
/// display language; an unknown word counts as a shutdown.
fn is_restart(kind: &str) -> bool {
    static WORDS: OnceLock<Vec<String>> = OnceLock::new();
    let kind = kind.trim().to_lowercase();
    kind == "restart" || WORDS.get_or_init(restart_words).contains(&kind)
}

/// The word for a restart in each installed language, from the file that Windows
/// itself takes it from.
fn restart_words() -> Vec<String> {
    const RESTART: u32 = 708;
    let mut languages: Vec<Vec<u16>> = Vec::new();
    // SAFETY: the callback gets back the vector passed here, before the call returns.
    let _ = unsafe { EnumUILanguagesW(Some(add_language), MUI_LANGUAGE_NAME, &raw mut languages as isize) };
    // On a thread of its own, since the language is set per thread.
    let look = move || {
        let mut words = Vec::new();
        for language in languages {
            // SAFETY: the list ends with two zeros, and the library is freed after its last use.
            unsafe {
                if SetThreadPreferredUILanguages(MUI_LANGUAGE_NAME, PCWSTR(language.as_ptr()), None).ok().is_err() {
                    continue;
                }
                let flags = LOAD_LIBRARY_AS_DATAFILE | LOAD_LIBRARY_AS_IMAGE_RESOURCE;
                let Ok(library) = LoadLibraryExW(w!("user32.dll"), None, flags) else { continue };
                let mut buffer = [0; 128];
                let length = LoadStringW(Some(library.into()), RESTART, PWSTR(buffer.as_mut_ptr()), buffer.len() as i32);
                let _ = FreeLibrary(library);
                let word = String::from_utf16_lossy(&buffer[..length.max(0) as usize]).trim().to_lowercase();
                if !word.is_empty() && !words.contains(&word) {
                    words.push(word);
                }
            }
        }
        words
    };
    std::thread::spawn(look).join().unwrap_or_default()
}

unsafe extern "system" fn add_language(name: PCWSTR, languages: isize) -> BOOL {
    // SAFETY: Windows passes a valid name and the pointer from `restart_words`.
    unsafe {
        let mut name = name.as_wide().to_vec();
        name.extend([0, 0]);
        (*(languages as *mut Vec<Vec<u16>>)).push(name);
    }
    true.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_kind_from_the_event() {
        let xml = "<Event><Data Name='param4'>0x0</Data><Data Name='param5'>restart</Data></Event>";
        assert_eq!(shutdown_kind(xml), Some("restart"));
        assert_eq!(shutdown_kind("<Event/>"), None);
        assert!(is_restart("restart") && is_restart(" Restart "));
        assert!(!is_restart("power off") && !is_restart(""));
    }

    #[test]
    fn windows_supplies_the_word_for_restart() {
        let words = restart_words();
        println!("{words:?}");
        assert!(!words.is_empty());
    }

    #[test]
    fn one_wake_per_suspend() {
        let gate = ResumeGate::default();
        assert!(!gate.user_is_back(), "display on without a suspend is not a wake");
        gate.suspended();
        assert!(gate.user_is_back());
        assert!(!gate.user_is_back());
    }
}
