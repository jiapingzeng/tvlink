//! Running tvlinkd as administrator.

use std::path::Path;

use anyhow::Result;

/// Has Windows run the installer as administrator, and waits for it.
///
/// Never call this on the UI thread. Windows delivers window messages while its
/// permission prompt is open, and GPUI aborts when those arrive during a click.
#[cfg(windows)]
pub fn install_service() -> Result<()> {
    let daemon = std::env::current_exe()?.with_file_name("tvlinkd.exe");
    let code = imp::run(&daemon, "install", "The service was not installed")?.wait()?;
    anyhow::ensure!(
        code == 0,
        "Installing the service failed. To see why, run this in an administrator terminal: \"{}\" install",
        daemon.display()
    );
    Ok(())
}

/// Has the installed tvlinkd install the update in `folder`. On success this
/// program must quit; a helper then waits for the end and opens the new version.
/// Not for the UI thread either.
#[cfg(windows)]
pub fn start_update(folder: &Path) -> Result<()> {
    use anyhow::Context as _;
    use std::{io::Write, process::{Command, Stdio}};

    // A copy, because setup replaces the original.
    let helper = folder.join("tvlink-helper.exe");
    std::fs::copy(std::env::current_exe()?, &helper)?;
    let mut helper = Command::new(helper).arg(FINISH).stdin(Stdio::piped()).spawn().context("starting the helper")?;
    // Dropping its input makes the helper leave.
    let mut input = helper.stdin.take().context("no way to reach the helper")?;
    let daemon = tvlink_core::update::program_dir().join("tvlinkd.exe");
    let update = imp::run(&daemon, &format!("update \"{}\"", folder.display()), "The update was not installed")?;
    writeln!(input, "{}", update.share(&helper)?)?;
    Ok(())
}

pub const FINISH: &str = "--finish-update";

/// What the helper does: waits for the update, then opens the installed app,
/// without the administrator rights that the update had.
#[cfg(windows)]
pub fn finish_update() -> Result<()> {
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    let Ok(handle) = line.trim().parse() else { return Ok(()) };
    let code = imp::Process::received(handle).wait()?;
    let app = tvlink_core::update::program_dir().join("tvlink-app.exe");
    std::process::Command::new(app).arg(if code == 0 { "--updated" } else { "--update-failed" }).spawn()?;
    Ok(())
}

#[cfg(windows)]
mod imp {
    use std::{os::windows::io::AsRawHandle, path::Path, process::Child};

    use anyhow::{Context, Result, bail, ensure};
    use tvlink_core::update::TEST;
    use windows::{
        Win32::{
            Foundation::{CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, ERROR_CANCELLED, HANDLE},
            System::{
                Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize},
                Threading::{GetCurrentProcess, GetExitCodeProcess, INFINITE, WaitForSingleObject},
            },
            UI::{
                Shell::{SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW},
                WindowsAndMessaging::SW_HIDE,
            },
        },
        core::{HSTRING, PCWSTR, w},
    };

    /// A process handle, closed when dropped.
    pub struct Process(HANDLE);

    impl Drop for Process {
        fn drop(&mut self) {
            // SAFETY: the handle is this value's own.
            let _ = unsafe { CloseHandle(self.0) };
        }
    }

    impl Process {
        /// A handle that `share` put into this process.
        pub fn received(handle: usize) -> Self {
            Self(HANDLE(handle as *mut _))
        }

        /// Waits for the process to end and returns its exit code.
        pub fn wait(&self) -> Result<u32> {
            let mut code = 1;
            // SAFETY: the handle is open for as long as `self` lives.
            unsafe {
                WaitForSingleObject(self.0, INFINITE);
                GetExitCodeProcess(self.0, &mut code)?;
            }
            Ok(code)
        }

        /// Gives another process a handle too, and returns its value there.
        pub fn share(&self, with: &Child) -> Result<usize> {
            let mut handle = HANDLE::default();
            // SAFETY: all three handles are open.
            unsafe {
                let target = HANDLE(with.as_raw_handle());
                DuplicateHandle(GetCurrentProcess(), self.0, target, &mut handle, 0, false, DUPLICATE_SAME_ACCESS)?;
            }
            Ok(handle.0 as usize)
        }
    }

    /// Starts `program` as administrator. `refused` opens the message for when
    /// the person says no.
    pub fn run(program: &Path, arguments: &str, refused: &str) -> Result<Process> {
        ensure!(program.exists(), "{} is missing", program.display());
        let (file, arguments) = (HSTRING::from(program), HSTRING::from(arguments));
        let mut info = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOASYNC | SEE_MASK_NOCLOSEPROCESS,
            lpVerb: if TEST { w!("open") } else { w!("runas") },
            lpFile: PCWSTR(file.as_ptr()),
            lpParameters: PCWSTR(arguments.as_ptr()),
            nShow: SW_HIDE.0,
            ..Default::default()
        };
        // SAFETY: every string outlives the call.
        let started = unsafe {
            let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let started = ShellExecuteExW(&mut info);
            if com.is_ok() {
                CoUninitialize();
            }
            started
        };
        match started {
            Err(e) if e.code() == ERROR_CANCELLED.to_hresult() => {
                bail!("{refused}, because Windows was not given permission.")
            }
            started => started.context("cannot start the installer")?,
        }
        ensure!(!info.hProcess.is_invalid(), "Windows did not say whether the installer started");
        Ok(Process(info.hProcess))
    }
}

#[cfg(not(windows))]
pub fn install_service() -> Result<()> {
    anyhow::bail!("see the README for how to start the service")
}

#[cfg(not(windows))]
pub fn start_update(_: &Path) -> Result<()> {
    anyhow::bail!("tvlink can only update itself on Windows")
}

#[cfg(not(windows))]
pub fn finish_update() -> Result<()> {
    Ok(())
}
