//! Reads and changes how Windows drives its displays, and lists programs.

use std::collections::BTreeSet;

use anyhow::Result;
use tvlink_core::profiles::{Mode, Monitor};

/// A program's own name and its file name. Window titles change, and can be private.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Program {
    pub title: String,
    pub file: String,
}

/// Debug builds can work on a file instead of the real displays.
#[cfg(debug_assertions)]
mod fake {
    use super::*;

    #[derive(serde::Serialize, serde::Deserialize)]
    struct Displays {
        monitors: Vec<Monitor>,
    }

    pub fn path() -> Option<std::path::PathBuf> {
        std::env::var_os("TVLINK_FAKE_DISPLAY").map(Into::into)
    }
    pub fn read(path: &std::path::Path) -> Result<Vec<Monitor>> {
        Ok(toml::from_str::<Displays>(&std::fs::read_to_string(path)?)?.monitors)
    }
    pub fn write(path: &std::path::Path, monitors: &[Monitor]) -> Result<()> {
        Ok(std::fs::write(path, toml::to_string(&Displays { monitors: monitors.to_vec() })?)?)
    }
}

/// The displays in use, in a fixed order.
pub fn current() -> Result<Vec<Monitor>> {
    #[cfg(debug_assertions)]
    if let Some(path) = fake::path() {
        return fake::read(&path);
    }
    let mut monitors = system::current()?;
    monitors.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(monitors)
}

/// Switches to `monitors`. Windows goes back to its own saved setup at the next
/// sign-in, unless `remember` makes this the saved one.
pub fn apply(monitors: &[Monitor], remember: bool) -> Result<()> {
    #[cfg(debug_assertions)]
    if let Some(path) = fake::path() {
        return fake::write(&path, monitors);
    }
    system::apply(monitors, remember)
}

/// The sizes and refresh rates a display offers.
pub fn modes(monitor: &Monitor) -> Result<Vec<Mode>> {
    #[cfg(debug_assertions)]
    if fake::path().is_some() {
        let mode = |(width, height, hertz)| Mode { width, height, hertz };
        return Ok([(3840, 2160, 60), (3840, 2160, 120), (3840, 1600, 120)].map(mode).to_vec());
    }
    system::modes(&monitor.path)
}

/// Lower-case file names of everything that is running.
pub fn running() -> BTreeSet<String> {
    system::running()
}

/// Lets the user pick a program's file. Blocks until they have, so it needs a
/// thread of its own. `None` if they changed their mind.
pub fn browse() -> Result<Option<Program>> {
    system::browse()
}

/// Programs with a window, for choosing from.
pub fn programs() -> Vec<Program> {
    let mut all = system::programs();
    // Parts of Windows that always have a window, and tvlink itself.
    let hidden = ["explorer.exe", "applicationframehost.exe", "textinputhost.exe"];
    all.retain(|p| {
        let file = p.file.to_lowercase();
        !file.starts_with("tvlink") && !hidden.contains(&file.as_str())
    });
    all.sort_by_key(|p| p.title.to_lowercase());
    let mut seen = BTreeSet::new();
    all.retain(|p| seen.insert(p.file.to_lowercase()));
    all
}

#[cfg(windows)]
mod system {
    use std::{mem::size_of, time::Duration};

    use anyhow::{Context, bail, ensure};
    use tvlink_core::profiles::Signal;
    use windows::{
        Win32::{
            Devices::Display::*,
            Foundation::{CloseHandle, ERROR_CANCELLED, HWND, LPARAM, LUID, POINTL, TRUE, WIN32_ERROR},
            Graphics::Gdi::{
                DEVMODEW, DISPLAYCONFIG_PATH_ACTIVE, DISPLAYCONFIG_PATH_MODE_IDX_INVALID, ENUM_DISPLAY_SETTINGS_FLAGS,
                ENUM_DISPLAY_SETTINGS_MODE, EnumDisplaySettingsExW,
            },
            Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW},
            System::{Diagnostics::ToolHelp::*, Threading::*},
            System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize},
            UI::Shell::{Common::COMDLG_FILTERSPEC, FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH},
            UI::WindowsAndMessaging::{
                EnumWindows, GW_OWNER, GWL_EXSTYLE, GetWindow, GetWindowLongPtrW, GetWindowTextW,
                GetWindowThreadProcessId, IsWindowVisible, WS_EX_TOOLWINDOW,
            },
        },
        core::{BOOL, HSTRING, PCWSTR, PWSTR, w},
    };

    use super::*;

    // Windows 11 24H2 tells HDR from wide color; the older question mixes them up.
    // These are not in the `windows` crate yet.
    const GET_COLOR_2: DISPLAYCONFIG_DEVICE_INFO_TYPE = DISPLAYCONFIG_DEVICE_INFO_TYPE(15);
    const SET_HDR: DISPLAYCONFIG_DEVICE_INFO_TYPE = DISPLAYCONFIG_DEVICE_INFO_TYPE(16);

    #[repr(C)]
    #[derive(Default)]
    struct Color2 {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
        /// Bit 4: HDR is supported. Bit 5: the user has it on.
        flags: u32,
        encoding: i32,
        bits: u32,
        mode: i32,
    }

    #[repr(C)]
    struct SetHdr {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
        on: u32,
    }

    fn header<T>(kind: DISPLAYCONFIG_DEVICE_INFO_TYPE, adapter: LUID, id: u32) -> DISPLAYCONFIG_DEVICE_INFO_HEADER {
        DISPLAYCONFIG_DEVICE_INFO_HEADER { r#type: kind, size: size_of::<T>() as u32, adapterId: adapter, id }
    }

    fn check(code: i32) -> Result<()> {
        WIN32_ERROR(code as u32).ok()?;
        Ok(())
    }

    fn text(wide: &[u16]) -> String {
        String::from_utf16_lossy(&wide[..wide.iter().position(|c| *c == 0).unwrap_or(wide.len())])
    }

    fn query(flags: QUERY_DISPLAY_CONFIG_FLAGS) -> Result<(Vec<DISPLAYCONFIG_PATH_INFO>, Vec<DISPLAYCONFIG_MODE_INFO>)> {
        // The setup can change between asking for the size and for the content.
        for _ in 0..5 {
            let (mut n, mut m) = (0, 0);
            // SAFETY: the buffers are as long as the counts passed with them.
            let result = unsafe {
                GetDisplayConfigBufferSizes(flags, &mut n, &mut m).ok()?;
                let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); n as usize];
                let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); m as usize];
                let result = QueryDisplayConfig(flags, &mut n, paths.as_mut_ptr(), &mut m, modes.as_mut_ptr(), None);
                paths.truncate(n as usize);
                modes.truncate(m as usize);
                result.ok().map(|()| (paths, modes))
            };
            if let Ok(found) = result {
                return Ok(found);
            }
        }
        bail!("Windows did not say how its displays are set")
    }

    /// The lasting path and the name of the display on a target.
    fn identity(adapter: LUID, id: u32) -> Result<(String, String)> {
        let mut name = DISPLAYCONFIG_TARGET_DEVICE_NAME {
            header: header::<DISPLAYCONFIG_TARGET_DEVICE_NAME>(DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME, adapter, id),
            ..Default::default()
        };
        // SAFETY: the header gives the size of the structure it starts.
        check(unsafe { DisplayConfigGetDeviceInfo(&mut name.header) })?;
        Ok((text(&name.monitorDevicePath), text(&name.monitorFriendlyDeviceName)))
    }

    fn hdr(adapter: LUID, id: u32) -> Option<bool> {
        let mut new = Color2 { header: header::<Color2>(GET_COLOR_2, adapter, id), ..Color2::default() };
        // SAFETY: as above, here and below.
        if check(unsafe { DisplayConfigGetDeviceInfo(&mut new.header) }).is_ok() {
            return (new.flags & 1 << 4 != 0).then_some(new.flags & 1 << 5 != 0);
        }
        let mut old = DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO {
            header: header::<DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO>(
            DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO,
            adapter,
            id,
        ),
            ..Default::default()
        };
        check(unsafe { DisplayConfigGetDeviceInfo(&mut old.header) }).ok()?;
        let flags = unsafe { old.Anonymous.value };
        (flags & 1 != 0).then_some(flags & 2 != 0)
    }

    fn set_hdr(adapter: LUID, id: u32, on: bool) -> Result<()> {
        let new = SetHdr { header: header::<SetHdr>(SET_HDR, adapter, id), on: on.into() };
        // SAFETY: as above.
        if check(unsafe { DisplayConfigSetDeviceInfo(&new.header) }).is_ok() {
            return Ok(());
        }
        let old = DISPLAYCONFIG_SET_ADVANCED_COLOR_STATE {
            header: header::<DISPLAYCONFIG_SET_ADVANCED_COLOR_STATE>(
            DISPLAYCONFIG_DEVICE_INFO_SET_ADVANCED_COLOR_STATE,
            adapter,
            id,
        ),
            Anonymous: DISPLAYCONFIG_SET_ADVANCED_COLOR_STATE_0 { value: on.into() },
        };
        check(unsafe { DisplayConfigSetDeviceInfo(&old.header) })
    }

    pub fn current() -> Result<Vec<Monitor>> {
        let (paths, modes) = query(QDC_ONLY_ACTIVE_PATHS)?;
        let mut monitors = Vec::new();
        for path in paths {
            let (source, target) = (&path.sourceInfo, &path.targetInfo);
            // SAFETY: without QDC_VIRTUAL_MODE_AWARE the unions hold plain indexes,
            // and the type of a mode says which of its variants is there.
            let (source, signal) = unsafe {
                let mode = |i: u32, kind| modes.get(i as usize).filter(|m| m.infoType == kind);
                let source = mode(source.Anonymous.modeInfoIdx, DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE);
                let signal = mode(target.Anonymous.modeInfoIdx, DISPLAYCONFIG_MODE_INFO_TYPE_TARGET);
                let (Some(source), Some(signal)) = (source, signal) else { continue };
                (source.Anonymous.sourceMode, signal.Anonymous.targetMode.targetVideoSignalInfo)
            };
            let (lasting, name) = identity(target.adapterId, target.id)?;
            monitors.push(Monitor {
                path: lasting,
                name,
                width: source.width,
                height: source.height,
                x: source.position.x,
                y: source.position.y,
                rotation: target.rotation.0,
                scaling: target.scaling.0,
                hdr: hdr(target.adapterId, target.id),
                signal: Signal {
                    pixel_rate: signal.pixelRate,
                    h_sync: (signal.hSyncFreq.Numerator, signal.hSyncFreq.Denominator),
                    v_sync: (signal.vSyncFreq.Numerator, signal.vSyncFreq.Denominator),
                    active: (signal.activeSize.cx, signal.activeSize.cy),
                    total: (signal.totalSize.cx, signal.totalSize.cy),
                    // SAFETY: either variant is one u32.
                    standard: unsafe { signal.Anonymous.videoStandard },
                    scan_line: signal.scanLineOrdering.0,
                },
            });
        }
        ensure!(!monitors.is_empty(), "Windows reports no display in use");
        Ok(monitors)
    }

    pub fn modes(display: &str) -> Result<Vec<Mode>> {
        let (paths, _) = query(QDC_ONLY_ACTIVE_PATHS)?;
        let wanted = |p: &&DISPLAYCONFIG_PATH_INFO| identity(p.targetInfo.adapterId, p.targetInfo.id).is_ok_and(|i| i.0 == display);
        let path = paths.iter().find(wanted).context("the display is gone")?;
        let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
            header: header::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>(
                DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                path.sourceInfo.adapterId,
                path.sourceInfo.id,
            ),
            ..Default::default()
        };
        // SAFETY: the header gives the size of the structure it starts.
        check(unsafe { DisplayConfigGetDeviceInfo(&mut source.header) })?;
        let mut modes = Vec::new();
        for i in 0.. {
            let mut mode = DEVMODEW { dmSize: size_of::<DEVMODEW>() as u16, ..Default::default() };
            let device = PCWSTR(source.viewGdiDeviceName.as_ptr());
            // SAFETY: the name ends in a zero, and the mode has its size set.
            let more = unsafe {
                EnumDisplaySettingsExW(device, ENUM_DISPLAY_SETTINGS_MODE(i), &mut mode, ENUM_DISPLAY_SETTINGS_FLAGS(0))
            };
            if !more.as_bool() {
                break;
            }
            let mode = Mode { width: mode.dmPelsWidth, height: mode.dmPelsHeight, hertz: mode.dmDisplayFrequency };
            if !modes.contains(&mode) {
                modes.push(mode);
            }
        }
        Ok(modes)
    }

    /// A source, the desktop area it shows, and the index of its mode.
    type Used = ((LUID, u32), (i32, i32), u32);
    type Setup = (Vec<DISPLAYCONFIG_PATH_INFO>, Vec<DISPLAYCONFIG_MODE_INFO>);

    /// Finds the wanted displays again under the numbers they have now.
    fn plan(monitors: &[Monitor]) -> Result<Setup> {
        let (all, _) = query(QDC_ALL_PATHS)?;
        let mut known: Vec<((LUID, u32), String)> = Vec::new();
        for path in &all {
            let target = (path.targetInfo.adapterId, path.targetInfo.id);
            if path.targetInfo.targetAvailable.as_bool()
                && !known.iter().any(|(t, _)| *t == target)
                && let Ok((lasting, _)) = identity(target.0, target.1)
            {
                known.push((target, lasting));
            }
        }
        let (mut paths, mut modes) = (Vec::new(), Vec::new());
        // Which desktop area each source shows. Duplicated displays share one.
        let mut used: Vec<Used> = Vec::new();
        for m in monitors {
            let name = if m.name.is_empty() { "A display" } else { &m.name };
            let target = known.iter().find(|(_, lasting)| *lasting == m.path).map(|(t, _)| *t);
            let target = target.with_context(|| format!("{name} is not connected"))?;
            let area = (m.x, m.y);
            let mut options = all.iter().filter(|p| (p.targetInfo.adapterId, p.targetInfo.id) == target);
            let source = |p: &DISPLAYCONFIG_PATH_INFO| (p.sourceInfo.adapterId, p.sourceInfo.id);
            let shared = used.iter().find(|(s, at, _)| s.0 == target.0 && *at == area).copied();
            let path = match shared {
                Some((s, ..)) => options.find(|p| source(p) == s),
                None => options.find(|p| !used.iter().any(|(s, ..)| *s == source(p))),
            };
            let mut path = *path.with_context(|| format!("{name} cannot be used together with the others"))?;
            let index = match shared {
                Some((.., index)) => index,
                None => {
                    let index = modes.len() as u32;
                    used.push((source(&path), area, index));
                    modes.push(DISPLAYCONFIG_MODE_INFO {
                        infoType: DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE,
                        id: path.sourceInfo.id,
                        adapterId: path.sourceInfo.adapterId,
                        Anonymous: DISPLAYCONFIG_MODE_INFO_0 {
                            sourceMode: DISPLAYCONFIG_SOURCE_MODE {
                                width: m.width,
                                height: m.height,
                                pixelFormat: DISPLAYCONFIG_PIXELFORMAT_32BPP,
                                position: POINTL { x: m.x, y: m.y },
                            },
                        },
                    });
                    index
                }
            };
            let ratio = |(n, d)| DISPLAYCONFIG_RATIONAL { Numerator: n, Denominator: d };
            let region = |(cx, cy)| DISPLAYCONFIG_2DREGION { cx, cy };
            path.flags = DISPLAYCONFIG_PATH_ACTIVE;
            path.sourceInfo.Anonymous.modeInfoIdx = index;
            path.targetInfo.Anonymous.modeInfoIdx = modes.len() as u32;
            path.targetInfo.rotation = DISPLAYCONFIG_ROTATION(m.rotation);
            path.targetInfo.scaling = DISPLAYCONFIG_SCALING(m.scaling);
            path.targetInfo.refreshRate = ratio(m.signal.v_sync);
            path.targetInfo.scanLineOrdering = DISPLAYCONFIG_SCANLINE_ORDERING(m.signal.scan_line);
            if m.signal.is_open() {
                path.targetInfo.Anonymous.modeInfoIdx = DISPLAYCONFIG_PATH_MODE_IDX_INVALID;
                paths.push(path);
                continue;
            }
            modes.push(DISPLAYCONFIG_MODE_INFO {
                infoType: DISPLAYCONFIG_MODE_INFO_TYPE_TARGET,
                id: target.1,
                adapterId: target.0,
                Anonymous: DISPLAYCONFIG_MODE_INFO_0 {
                    targetMode: DISPLAYCONFIG_TARGET_MODE {
                        targetVideoSignalInfo: DISPLAYCONFIG_VIDEO_SIGNAL_INFO {
                            pixelRate: m.signal.pixel_rate,
                            hSyncFreq: ratio(m.signal.h_sync),
                            vSyncFreq: ratio(m.signal.v_sync),
                            activeSize: region(m.signal.active),
                            totalSize: region(m.signal.total),
                            Anonymous: DISPLAYCONFIG_VIDEO_SIGNAL_INFO_0 { videoStandard: m.signal.standard },
                            scanLineOrdering: DISPLAYCONFIG_SCANLINE_ORDERING(m.signal.scan_line),
                        },
                    },
                },
            });
            paths.push(path);
        }
        Ok((paths, modes))
    }

    /// Asks Windows whether a setup would work, without changing anything.
    fn validate((paths, modes): &Setup) -> Result<()> {
        // SAFETY: every index in `paths` was made for `modes`.
        let code = unsafe { SetDisplayConfig(Some(paths), Some(modes), SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_VALIDATE) };
        check(code).context("Windows does not accept this display setup any more")
    }

    pub fn apply(monitors: &[Monitor], remember: bool) -> Result<()> {
        let setup = plan(monitors)?;
        validate(&setup)?;
        let mut flags = SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_APPLY;
        if remember {
            flags |= SDC_SAVE_TO_DATABASE;
        }
        // SAFETY: as above.
        check(unsafe { SetDisplayConfig(Some(&setup.0), Some(&setup.1), flags) })
            .context("Windows could not switch the display")?;
        for (m, path) in monitors.iter().zip(&setup.0) {
            let Some(wanted) = m.hdr else { continue };
            let (adapter, id) = (path.targetInfo.adapterId, path.targetInfo.id);
            // A display that has just changed takes a moment to answer.
            for attempt in 0.. {
                if hdr(adapter, id) == Some(wanted) {
                    break;
                }
                let result = set_hdr(adapter, id, wanted);
                if attempt == 5 {
                    result.with_context(|| format!("Windows could not switch HDR on {}", m.name))?;
                    break;
                }
                std::thread::sleep(Duration::from_millis(500));
            }
        }
        Ok(())
    }

    pub fn running() -> BTreeSet<String> {
        let mut names = BTreeSet::new();
        // SAFETY: the entry has its size set, and the handle is closed once.
        unsafe {
            let Ok(list) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return names };
            let mut entry = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
            let mut more = Process32FirstW(list, &mut entry);
            while more.is_ok() {
                names.insert(text(&entry.szExeFile).to_lowercase());
                more = Process32NextW(list, &mut entry);
            }
            let _ = CloseHandle(list);
        }
        names
    }

    fn path(window: HWND) -> Option<String> {
        let (mut pid, mut path, mut length) = (0, [0u16; 1024], 1024);
        // SAFETY: `length` is that of `path`, and the handle is closed once.
        unsafe {
            GetWindowThreadProcessId(window, Some(&mut pid));
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
            let result = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(path.as_mut_ptr()), &mut length);
            let _ = CloseHandle(process);
            result.ok()?;
        }
        Some(text(&path))
    }

    /// What the maker calls the program, from its version information.
    fn description(path: &str) -> Option<String> {
        let path = HSTRING::from(path);
        // SAFETY: `data` is as long as asked for, and outlives the pointers into it.
        unsafe {
            let mut data = vec![0u8; GetFileVersionInfoSizeW(&path, None) as usize];
            GetFileVersionInfoW(&path, None, data.len() as u32, data.as_mut_ptr().cast()).ok()?;
            let (mut found, mut length) = (std::ptr::null_mut(), 0);
            let codes = w!("\\VarFileInfo\\Translation");
            if !VerQueryValueW(data.as_ptr().cast(), codes, &mut found, &mut length).as_bool() || length < 4 {
                return None;
            }
            let [language, page] = found.cast::<[u16; 2]>().read_unaligned();
            let key = HSTRING::from(format!("\\StringFileInfo\\{language:04x}{page:04x}\\FileDescription"));
            if !VerQueryValueW(data.as_ptr().cast(), &key, &mut found, &mut length).as_bool() {
                return None;
            }
            let name = text(std::slice::from_raw_parts(found.cast::<u16>(), length as usize));
            Some(name.trim().to_owned()).filter(|n| !n.is_empty())
        }
    }

    fn program(path: &str) -> Program {
        let file = path.rsplit('\\').next().unwrap_or(path).to_owned();
        let title = description(path).unwrap_or_else(|| file.trim_end_matches(".exe").to_owned());
        Program { title, file }
    }

    pub fn browse() -> Result<Option<Program>> {
        // SAFETY: COM is started for this thread and ended after the dialog is gone.
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
            let picked = ask_for_file();
            CoUninitialize();
            Ok(picked?.map(|path| program(&path)))
        }
    }

    /// # Safety
    /// COM has to be running on this thread.
    unsafe fn ask_for_file() -> windows::core::Result<Option<String>> {
        // SAFETY: the strings are static, and the returned one is freed once.
        unsafe {
            let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
            dialog.SetTitle(w!("Choose a program"))?;
            dialog.SetFileTypes(&[COMDLG_FILTERSPEC { pszName: w!("Programs"), pszSpec: w!("*.exe") }])?;
            match dialog.Show(None) {
                Err(e) if e.code() == ERROR_CANCELLED.to_hresult() => return Ok(None),
                other => other?,
            }
            let name = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
            let path = name.to_string();
            CoTaskMemFree(Some(name.0.cast()));
            Ok(path.ok())
        }
    }

    pub fn programs() -> Vec<Program> {
        unsafe extern "system" fn each(window: HWND, found: LPARAM) -> BOOL {
            // SAFETY: `found` is the vector below, which outlives the enumeration.
            unsafe {
                let found = &mut *(found.0 as *mut Vec<Program>);
                let mut title = [0; 256];
                let tool = GetWindowLongPtrW(window, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0;
                let owned = GetWindow(window, GW_OWNER).is_ok_and(|w| !w.is_invalid());
                if IsWindowVisible(window).as_bool() && !tool && !owned && GetWindowTextW(window, &mut title) > 0
                    && let Some(path) = path(window)
                {
                    found.push(program(&path));
                }
            }
            TRUE
        }
        let mut found = Vec::new();
        // SAFETY: the callback only runs during the call.
        let _ = unsafe { EnumWindows(Some(each), LPARAM(&raw mut found as isize)) };
        found
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// Reads the real displays and asks whether that would be accepted. It
        /// changes nothing, but needs a desktop: `cargo test -- --ignored`.
        #[test]
        #[ignore]
        fn what_was_read_could_be_set_again() {
            let now = super::super::current().unwrap();
            for m in &now {
                println!("{} {}x{} {} Hz, HDR {:?}, {:?}", m.name, m.width, m.height, m.hertz(), m.hdr, m.signal);
            }
            validate(&plan(&now).unwrap()).unwrap();
            let gone = Monitor { path: "gone".into(), name: "Old TV".into(), ..now[0].clone() };
            assert_eq!(plan(&[gone]).map(drop).unwrap_err().to_string(), "Old TV is not connected");
            let mut odd = now.clone();
            odd[0].signal.total = (1, 1);
            odd[0].width = 12_345;
            println!("nonsense: {:?}", validate(&plan(&odd).unwrap()).map_err(|e| e.to_string()));
        }

        #[test]
        #[ignore]
        fn presets_would_be_accepted() {
            use tvlink_core::profiles::{presets, tv_display};
            let now = super::super::current().unwrap();
            let which = tv_display(&now).unwrap();
            let offered = modes(&now[which].path).unwrap();
            for (name, setup) in presets(&offered) {
                let mut display = setup.screen.resolve(&now, which, &offered).unwrap();
                println!("PRESET {name}: {}, exact {}", setup.summary(), !display[which].signal.is_open());
                validate(&plan(&display).unwrap()).unwrap();
                display[which].signal = Signal { v_sync: (display[which].hertz(), 1), scan_line: 1, ..Signal::default() };
                validate(&plan(&display).unwrap()).unwrap();
                display[which].signal.v_sync = (999, 1);
                assert!(validate(&plan(&display).unwrap()).is_err());
            }
        }

        #[test]
        fn this_program_is_running() {
            let me = std::env::current_exe().unwrap();
            let me = me.file_name().unwrap().to_str().unwrap().to_lowercase();
            assert!(running().contains(&me));
        }

        #[test]
        #[ignore]
        fn lists_programs() {
            println!("{:?}", super::super::programs());
        }
    }
}

#[cfg(not(windows))]
mod system {
    use super::*;

    pub fn current() -> Result<Vec<Monitor>> {
        anyhow::bail!("display profiles only work on Windows")
    }
    pub fn apply(_: &[Monitor], _: bool) -> Result<()> {
        anyhow::bail!("display profiles only work on Windows")
    }
    pub fn modes(_: &str) -> Result<Vec<Mode>> {
        anyhow::bail!("display profiles only work on Windows")
    }
    pub fn running() -> BTreeSet<String> {
        BTreeSet::new()
    }
    pub fn browse() -> Result<Option<Program>> {
        Ok(None)
    }
    pub fn programs() -> Vec<Program> {
        Vec::new()
    }
}
