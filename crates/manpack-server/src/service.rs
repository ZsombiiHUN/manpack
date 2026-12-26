// SPDX-License-Identifier: MPL-2.0
//! The server as a Windows service: it starts with the PC, before anybody logs on, and again if it should ever fail.
//!
//! It runs as an account of its own that may do nothing but write into its folder. The program is copied to where only
//! administrators can change it, so nobody else can put another one in its place.

use manpack_server::{Error, log};
use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};
use tokio::sync::oneshot;
use windows_service::service::{
    ServiceAccess, ServiceAction, ServiceActionType, ServiceControl, ServiceControlAccept, ServiceErrorControl,
    ServiceExitCode, ServiceFailureActions, ServiceFailureResetPeriod, ServiceInfo, ServiceStartType, ServiceState,
    ServiceStatus, ServiceType,
};
use windows_service::service_control_handler::{self, ServiceControlHandlerResult, ServiceStatusHandle};
use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};
use windows_service::{define_windows_service, service_dispatcher};

const NAME: &str = "ManpackServer";
const TITLE: &str = "Manpack server";
const LOG: &str = "manpack-server.log";
/// After that, the log starts anew and the old one is kept beside it.
const MAX_LOG: u64 = 5_000_000;
const STOP_TIME: Duration = Duration::from_secs(20);

fn program_folder() -> PathBuf {
    let base = std::env::var_os("ProgramFiles").unwrap_or_else(|| r"C:\Program Files".into());
    PathBuf::from(base).join("Manpack Server")
}

/// Runs a tool that comes with Windows, from where Windows keeps it.
fn tool(name: &str, arguments: &[OsString]) -> Result<(), Error> {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    let output = Command::new(PathBuf::from(root).join("System32").join(name)).args(arguments).output()?;
    if output.status.success() {
        return Ok(());
    }
    let said = [output.stdout, output.stderr].concat();
    Err(format!("{name} failed: {}", String::from_utf8_lossy(&said).trim()).into())
}

fn firewall(arguments: &[&str]) -> Result<(), Error> {
    let start = ["advfirewall", "firewall"];
    let name = format!("name={TITLE}");
    let (action, rest) = arguments.split_first().ok_or("nothing to do")?;
    let all = start.into_iter().chain([*action, "rule", &name]).chain(rest.iter().copied());
    tool("netsh.exe", &all.map(OsString::from).collect::<Vec<_>>())
}

fn manager(access: ServiceManagerAccess) -> Result<ServiceManager, Error> {
    ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT | access).map_err(explain)
}

fn explain(e: windows_service::Error) -> Error {
    const ACCESS_DENIED: i32 = 5;
    const EXISTS: i32 = 1073;
    const MISSING: i32 = 1060;
    let windows_service::Error::Winapi(cause) = &e else { return e.into() };
    match cause.raw_os_error() {
        Some(ACCESS_DENIED) => {
            "Only administrators can do that: right-click Terminal, \"Run as administrator\", and enter \
                                the command there."
                .into()
        }
        Some(EXISTS) => "The service is installed already. To change it, use \"manpack-server uninstall\" first; that \
                         keeps the settings."
            .into(),
        Some(MISSING) => "The service is not installed.".into(),
        _ => format!("{e}: {cause}").into(),
    }
}

pub fn install(folder: &Path) -> Result<(), Error> {
    // Before anything is changed
    let services = manager(ServiceManagerAccess::CREATE_SERVICE)?;
    std::fs::create_dir_all(folder)?;
    let folder = std::path::absolute(folder)?;
    let program = program_folder().join("manpack-server.exe");
    let account = format!(r"NT SERVICE\{NAME}");
    let info = ServiceInfo {
        name: NAME.into(),
        display_name: TITLE.into(),
        service_type: ServiceType::OWN_PROCESS,
        start_type: ServiceStartType::AutoStart,
        error_control: ServiceErrorControl::Normal,
        executable_path: program.clone(),
        launch_arguments: vec!["service".into(), folder.clone().into()],
        dependencies: vec![],
        account_name: Some(account.clone().into()),
        account_password: None,
    };
    let access = ServiceAccess::CHANGE_CONFIG | ServiceAccess::START | ServiceAccess::QUERY_STATUS;
    let service = services.create_service(&info, access).map_err(explain)?;
    let finish = || -> Result<(), Error> {
        std::fs::create_dir_all(program_folder())?;
        std::fs::copy(std::env::current_exe()?, &program)?;
        // The account exists from the moment the service does. It may write into this folder and what is in it.
        tool("icacls.exe", &[folder.clone().into(), "/grant".into(), format!("{account}:(OI)(CI)M").into()])?;
        service.set_description("Voice chat for games. Its settings are in manpack-server.toml.").map_err(explain)?;
        let again =
            |seconds| ServiceAction { action_type: ServiceActionType::Restart, delay: Duration::from_secs(seconds) };
        let actions = ServiceFailureActions {
            reset_period: ServiceFailureResetPeriod::After(Duration::from_hours(1)),
            reboot_msg: None,
            command: None,
            actions: Some(vec![again(5), again(30), again(120)]),
        };
        service.update_failure_actions(actions).map_err(explain)?;
        service.set_failure_actions_on_non_crash_failures(true).map_err(explain)?;
        // Windows asks nobody when a service wants to be reached, it just refuses
        let _ = firewall(&["delete"]);
        let which = format!("program={}", program.display());
        firewall(&["add", "dir=in", "action=allow", "protocol=UDP", &which])?;
        service.start::<&str>(&[]).map_err(explain)
    };
    if let Err(e) = finish() {
        let _ = uninstall();
        return Err(e);
    }
    println!(
        "Manpack server runs now and starts with this PC.\n\nSettings:   {}\nLog:        {}\n\nThe log also has the invite \
         link and the admin key. To remove the service: manpack-server uninstall",
        folder.join("manpack-server.toml").display(),
        folder.join(LOG).display(),
    );
    Ok(())
}

pub fn uninstall() -> Result<(), Error> {
    let services = manager(ServiceManagerAccess::empty())?;
    let access = ServiceAccess::QUERY_STATUS | ServiceAccess::STOP | ServiceAccess::DELETE;
    let service = services.open_service(NAME, access).map_err(explain)?;
    let stopped = || service.query_status().is_ok_and(|s| s.current_state == ServiceState::Stopped);
    if !stopped() {
        let _ = service.stop();
        let start = Instant::now();
        while !stopped() && start.elapsed() < STOP_TIME {
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    service.delete().map_err(explain)?;
    let _ = firewall(&["delete"]);
    // Only what install put there. This very program may be the one that is running.
    let _ = std::fs::remove_file(program_folder().join("manpack-server.exe"));
    let _ = std::fs::remove_dir(program_folder());
    println!("The service is gone. Its folder with the settings and the certificate is still there.");
    Ok(())
}

define_windows_service!(entry, service_main);

/// Called by Windows with `service <folder>`.
pub fn run() -> Result<(), Error> {
    service_dispatcher::start(NAME, entry).map_err(|_| "Only Windows can start this. Use \"install\".".into())
}

fn service_main(_: Vec<OsString>) {
    // The folder is on the command line, not among the arguments that Windows hands over here
    let folder = PathBuf::from(std::env::args_os().nth(2).unwrap_or_else(|| ".".into()));
    if let Err(e) = open_log(&folder) {
        // Nowhere to say it; the service shows as failed
        report_failure(&format!("cannot write the log: {e}"));
        return;
    }
    let (stop, stopped) = oneshot::channel();
    let mut stop = Some(stop);
    let handler = move |control| match control {
        ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
        ServiceControl::Stop | ServiceControl::Shutdown => {
            if let Some(stop) = stop.take() {
                let _ = stop.send(());
            }
            ServiceControlHandlerResult::NoError
        }
        _ => ServiceControlHandlerResult::NotImplemented,
    };
    let Ok(handle) = service_control_handler::register(NAME, handler) else { return };
    tell(handle, ServiceState::Running, 0);
    let runtime = tokio::runtime::Runtime::new().map_err(Error::from);
    let result = runtime.and_then(|r| {
        r.block_on(crate::serve(&folder, async {
            let _ = stopped.await;
            tell(handle, ServiceState::StopPending, 0);
            Ok(())
        }))
    });
    if let Err(e) = &result {
        log(format!("Stopped: {e}"));
    }
    tell(handle, ServiceState::Stopped, u32::from(result.is_err()));
}

fn report_failure(reason: &str) {
    if let Ok(handle) = service_control_handler::register(NAME, |_| ServiceControlHandlerResult::NotImplemented) {
        eprintln!("{reason}");
        tell(handle, ServiceState::Stopped, 1);
    }
}

fn tell(handle: ServiceStatusHandle, state: ServiceState, failure: u32) {
    let running = state == ServiceState::Running;
    let _ = handle.set_service_status(ServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state: state,
        controls_accepted: if running {
            ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN
        } else {
            ServiceControlAccept::empty()
        },
        exit_code: match failure {
            0 => ServiceExitCode::NO_ERROR,
            code => ServiceExitCode::ServiceSpecific(code),
        },
        checkpoint: 0,
        wait_hint: if state == ServiceState::StopPending { STOP_TIME } else { Duration::ZERO },
        process_id: None,
    });
}

/// A service has no window, so what it says goes into a file.
fn open_log(folder: &Path) -> std::io::Result<()> {
    let path = folder.join(LOG);
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > MAX_LOG) {
        std::fs::rename(&path, folder.join("manpack-server.old.log"))?;
    }
    let mut file = std::fs::File::options().create(true).append(true).open(path)?;
    manpack_server::log_to(move |line| {
        let _ = writeln!(file, "{line}");
    });
    Ok(())
}
