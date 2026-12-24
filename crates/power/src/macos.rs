//! IOKit sleep notifications, and launchd's SIGTERM for shutdown.

use std::{ffi::c_void, ptr, sync::OnceLock, time::Duration};

use anyhow::{Result, bail};

use crate::{Handler, PowerEvent};

const CAN_SLEEP: u32 = 0xe000_0270;
const WILL_SLEEP: u32 = 0xe000_0280;
const HAS_POWERED_ON: u32 = 0xe000_0300;
/// macOS waits up to 30 seconds; people do not.
const LIMIT: Duration = Duration::from_secs(5);

type Callback = extern "C" fn(*mut c_void, u32, u32, *mut c_void);

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IORegisterForSystemPower(
        context: *mut c_void,
        port: *mut *mut c_void,
        callback: Callback,
        notifier: *mut u32,
    ) -> u32;
    fn IOAllowPowerChange(root: u32, id: isize) -> i32;
    fn IONotificationPortGetRunLoopSource(port: *mut c_void) -> *mut c_void;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFRunLoopDefaultMode: *const c_void;
    fn CFRunLoopGetCurrent() -> *mut c_void;
    fn CFRunLoopAddSource(run_loop: *mut c_void, source: *mut c_void, mode: *const c_void);
    fn CFRunLoopRun();
}

struct State {
    root: OnceLock<u32>,
    handler: std::sync::Arc<dyn Handler>,
}

extern "C" fn on_power(context: *mut c_void, _: u32, message: u32, id: *mut c_void) {
    // SAFETY: `context` is the leaked `State` registered in `watch`.
    let state = unsafe { &*context.cast::<State>() };
    match message {
        CAN_SLEEP | WILL_SLEEP => {
            if message == WILL_SLEEP {
                (state.handler)(PowerEvent::Sleep, LIMIT);
            }
            if let Some(root) = state.root.get() {
                // SAFETY: acknowledges the message just received.
                unsafe { IOAllowPowerChange(*root, id as isize) };
            }
        }
        HAS_POWERED_ON => {
            let handler = state.handler.clone();
            std::thread::spawn(move || handler(PowerEvent::Wake, Duration::MAX));
        }
        _ => {}
    }
}

/// Reports sleep and wake; runs until the process ends.
pub fn watch(handler: impl Handler) -> Result<()> {
    let handler: std::sync::Arc<dyn Handler> = std::sync::Arc::new(handler);
    let start = handler.clone();
    std::thread::spawn(move || start(PowerEvent::Start, Duration::MAX));
    let state = Box::leak(Box::new(State { root: OnceLock::new(), handler }));
    let (mut port, mut notifier) = (ptr::null_mut(), 0);
    let context = ptr::from_mut(state).cast::<c_void>();
    // SAFETY: the out-pointers are valid and `context` is never freed.
    let root = unsafe { IORegisterForSystemPower(context, &mut port, on_power, &mut notifier) };
    if root == 0 {
        bail!("macOS refused to report sleep events");
    }
    // SAFETY: callbacks only run inside the run loop started below, on this thread.
    unsafe {
        let _ = (*context.cast::<State>()).root.set(root);
        let source = IONotificationPortGetRunLoopSource(port);
        CFRunLoopAddSource(CFRunLoopGetCurrent(), source, kCFRunLoopDefaultMode);
        CFRunLoopRun();
    }
    bail!("the run loop ended")
}
