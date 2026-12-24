//! Installs the Windows service.

use std::{ffi::OsString, fs, path::{Path, PathBuf}, process::Command, thread::sleep, time::{Duration, Instant}};

use anyhow::{Context, Result, bail, ensure};
use tvlink_core::{config, update::{self, Source, Track, VERSION, program_dir}};
use tvlink_power::windows::SERVICE_NAME;
use windows_service::{
    service::{
        Service, ServiceAccess, ServiceAction, ServiceActionType, ServiceErrorControl,
        ServiceFailureActions, ServiceFailureResetPeriod, ServiceInfo, ServiceStartType,
        ServiceState, ServiceType,
    },
    service_manager::{ServiceManager, ServiceManagerAccess},
};

const DAEMON: &str = "tvlinkd.exe";
const FILES: [&str; 3] = [DAEMON, "tvlink.exe", "tvlink-app.exe"];

fn open(access: ServiceAccess) -> Result<(ServiceManager, Option<Service>)> {
    let rights = ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE;
    let manager = ServiceManager::local_computer(None::<&str>, rights)
        .context("run this from an administrator terminal")?;
    let service = manager.open_service(SERVICE_NAME, access).ok();
    Ok((manager, service))
}

fn stop(service: &Service) -> Result<()> {
    if service.query_status()?.current_state == ServiceState::Stopped {
        return Ok(());
    }
    service.stop().context("stopping the running service")?;
    let started = Instant::now();
    while service.query_status()?.current_state != ServiceState::Stopped {
        ensure!(started.elapsed() < Duration::from_secs(15), "the service did not stop");
        sleep(Duration::from_millis(200));
    }
    // The process outlives the state change by a moment, holding its file open.
    sleep(Duration::from_millis(500));
    Ok(())
}

pub fn install() -> Result<()> {
    let access = ServiceAccess::QUERY_STATUS
        | ServiceAccess::START
        | ServiceAccess::STOP
        | ServiceAccess::CHANGE_CONFIG;
    let (manager, existing) = open(access)?;
    if let Some(service) = &existing {
        stop(service)?;
    }

    // A service must not run from a folder that ordinary programs can write to.
    let target = program_dir();
    copy_programs(&target)?;
    secure_data_dir(&config::dir())?;

    let info = ServiceInfo {
        name: SERVICE_NAME.into(),
        display_name: "tvlink TV control".into(),
        service_type: ServiceType::OWN_PROCESS,
        start_type: ServiceStartType::AutoStart,
        error_control: ServiceErrorControl::Normal,
        executable_path: target.join(DAEMON),
        launch_arguments: vec![OsString::from("service")],
        dependencies: vec![],
        // Has network access and little else, unlike the default LocalSystem.
        account_name: Some(r"NT AUTHORITY\LocalService".into()),
        account_password: None,
    };
    let service = match existing {
        Some(service) => {
            service.change_config(&info)?;
            service
        }
        None => manager.create_service(&info, access)?,
    };
    service.set_description("Turns an LG TV on and off with this PC and controls its settings.")?;
    service.set_preshutdown_timeout(Duration::from_secs(10))?;
    service.update_failure_actions(ServiceFailureActions {
        reset_period: ServiceFailureResetPeriod::After(Duration::from_secs(3600)),
        reboot_msg: None,
        command: None,
        actions: Some(vec![
            ServiceAction { action_type: ServiceActionType::Restart, delay: Duration::from_secs(5) };
            3
        ]),
    })?;
    service.start::<&str>(&[]).context("starting the service")?;
    println!("Installed to {} and started.", target.display());
    Ok(())
}

fn copy_programs(target: &Path) -> Result<()> {
    let source = std::env::current_exe()?.parent().context("no parent folder")?.to_owned();
    if source == target {
        return Ok(());
    }
    fs::create_dir_all(target)?;
    for file in FILES.iter().filter(|f| source.join(f).exists()) {
        fs::copy(source.join(file), target.join(file))
            .with_context(|| format!("copying {file}; close tvlink if its window or tray icon is open"))?;
    }
    Ok(())
}

/// The folder holds the pairing key, and ProgramData is readable by everyone.
fn secure_data_dir(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir)?;
    let system = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    // SIDs: SYSTEM, Administrators, LocalService. Names differ by language.
    let output = Command::new(PathBuf::from(system).join(r"System32\icacls.exe"))
        .arg(dir)
        .args(["/inheritance:r", "/grant:r"])
        .args(["*S-1-5-18:(OI)(CI)F", "*S-1-5-32-544:(OI)(CI)F", "*S-1-5-19:(OI)(CI)M"])
        .output()?;
    ensure!(output.status.success(), "icacls: {}", String::from_utf8_lossy(&output.stderr));
    Ok(())
}

pub fn uninstall() -> Result<()> {
    let access = ServiceAccess::QUERY_STATUS | ServiceAccess::STOP | ServiceAccess::DELETE;
    let (_manager, service) = open(access)?;
    let Some(service) = service else {
        println!("The service is not installed.");
        return Ok(());
    };
    stop(&service)?;
    service.delete()?;
    println!(
        "Service removed. Programs are still in {} and the pairing in {}.",
        program_dir().display(),
        config::dir().display()
    );
    Ok(())
}

/// Installs the update that the app downloaded to `from`. Runs as administrator,
/// from the installed copy, so nothing in `from` is trusted until it is verified.
pub fn update(from: &Path) -> Result<()> {
    let source = Source::built_in().context("this build has no update source")?;
    let (release, setup) = source.channel(Track::Stable).verify(from)?;
    ensure!(update::newer(&release.version, VERSION), "{} is not newer", release.version);

    let programs = program_dir();
    // Unlike `from`, only administrators can write here.
    let work = programs.join("update");
    let _ = fs::remove_dir_all(&work);
    fs::create_dir_all(&work)?;
    let installer = work.join("setup.exe");
    fs::write(&installer, setup)?;
    step_aside(&programs.join(DAEMON), &work.join("previous.exe"))?;

    let mut command = Command::new(&installer);
    command.args(["/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART"]);
    command.arg(format!("/LOG={}", work.join("setup.log").display()));
    if update::TEST {
        command.arg(format!("/DIR={}", programs.display()));
    }
    let status = command.status().context("starting the setup")?;
    let _ = fs::remove_file(&installer);
    if !status.success() {
        // Setup stops the service first. Bring back whichever version is there.
        if let Ok((_, Some(service))) = open(ServiceAccess::START) {
            let _ = service.start::<&str>(&[]);
        }
        bail!("the setup failed ({status}); see {}", work.join("setup.log").display());
    }
    Ok(())
}

/// Windows does not let a running program be replaced, but it can be renamed.
fn step_aside(program: &Path, aside: &Path) -> Result<()> {
    let copy = program.with_extension("new");
    fs::copy(program, &copy)?;
    fs::rename(program, aside)?;
    fs::rename(&copy, program).inspect_err(|_| {
        let _ = fs::rename(aside, program);
    })?;
    Ok(())
}
