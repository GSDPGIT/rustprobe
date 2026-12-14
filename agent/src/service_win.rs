//! Native Windows Service Control Manager (`StartServiceCtrlDispatcherW`) integration
//! so `rustprobe-agent.exe --service --env-file C:\ProgramData\RustProbe\agent.env` runs as
//! a first-class Windows Service (`RustProbeAgent`) with graceful stop/shutdown support.

use std::ffi::c_void;
use std::sync::{atomic::{AtomicIsize, Ordering}, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};
use tokio::sync::watch;
use windows_sys::Win32::Foundation::{ERROR_CALL_NOT_IMPLEMENTED, NO_ERROR};
use windows_sys::Win32::System::Services::{
    CloseServiceHandle, ControlService, OpenSCManagerW, OpenServiceW, QueryServiceStatus,
    RegisterServiceCtrlHandlerExW, SetServiceStatus, StartServiceCtrlDispatcherW, StartServiceW,
    SC_HANDLE, SC_MANAGER_CONNECT, SERVICE_QUERY_STATUS, SERVICE_START, SERVICE_STOP,
    SERVICE_ACCEPT_SHUTDOWN, SERVICE_ACCEPT_STOP, SERVICE_CONTROL_INTERROGATE,
    SERVICE_CONTROL_SHUTDOWN, SERVICE_CONTROL_STOP, SERVICE_RUNNING, SERVICE_START_PENDING,
    SERVICE_STATUS, SERVICE_STATUS_HANDLE, SERVICE_STOPPED, SERVICE_STOP_PENDING,
    SERVICE_TABLE_ENTRYW, SERVICE_WIN32_OWN_PROCESS,
};

type ServiceWork = Box<dyn FnOnce(watch::Receiver<bool>) + Send>;

struct SvcContext {
    stop_tx: watch::Sender<bool>,
    status_handle: AtomicIsize,
    work: std::sync::Mutex<Option<ServiceWork>>,
}

static SVC_CTX: OnceLock<SvcContext> = OnceLock::new();

pub fn run_as_windows_service<F>(run_fn: F) -> Result<()>
where
    F: FnOnce(watch::Receiver<bool>) + Send + 'static,
{
    let (stop_tx, _stop_rx) = watch::channel(false);
    let _ = SVC_CTX.set(SvcContext {
        stop_tx,
        status_handle: AtomicIsize::new(0),
        work: std::sync::Mutex::new(Some(Box::new(run_fn))),
    });

    let mut svc_name: Vec<u16> = "RustProbeAgent\0".encode_utf16().collect();
    let table = [
        SERVICE_TABLE_ENTRYW {
            lpServiceName: svc_name.as_mut_ptr(),
            lpServiceProc: Some(service_main),
        },
        SERVICE_TABLE_ENTRYW {
            lpServiceName: std::ptr::null_mut(),
            lpServiceProc: None,
        },
    ];

    let ok = unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) };
    if ok == 0 {
        return Err(anyhow!("StartServiceCtrlDispatcherW failed (ensure --service is invoked by Windows SCM)"));
    }
    Ok(())
}

unsafe extern "system" fn service_main(_argc: u32, _argv: *mut *mut u16) {
    let svc_name: Vec<u16> = "RustProbeAgent\0".encode_utf16().collect();
    let handle = unsafe {
        RegisterServiceCtrlHandlerExW(svc_name.as_ptr(), Some(service_ctrl_handler), std::ptr::null_mut())
    };
    if handle.is_null() {
        return;
    }

    report_status(handle, SERVICE_START_PENDING, 0, 3000);
    if let Some(ctx) = SVC_CTX.get() {
        ctx.status_handle.store(handle as isize, Ordering::Release);
        let stop_rx = ctx.stop_tx.subscribe();
        report_status(handle, SERVICE_RUNNING, SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN, 0);
        let job = ctx.work.lock().ok().and_then(|mut g| g.take());
        if let Some(f) = job {
            f(stop_rx);
        }
    }

    report_status(handle, SERVICE_STOPPED, 0, 0);
}

unsafe extern "system" fn service_ctrl_handler(
    control: u32,
    _event_type: u32,
    _event_data: *mut c_void,
    _context: *mut c_void,
) -> u32 {
    match control {
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
            if let Some(ctx) = SVC_CTX.get() {
                let handle = ctx.status_handle.load(Ordering::Acquire) as SERVICE_STATUS_HANDLE;
                if !handle.is_null() {
                    report_status(handle, SERVICE_STOP_PENDING, 0, 5000);
                }
                ctx.stop_tx.send_replace(true);
            }
            NO_ERROR
        }
        SERVICE_CONTROL_INTERROGATE => NO_ERROR,
        _ => ERROR_CALL_NOT_IMPLEMENTED,
    }
}

pub fn restart(name: &str) -> Result<()> {
    struct Handle(SC_HANDLE);
    impl Drop for Handle {
        fn drop(&mut self) {
            unsafe { CloseServiceHandle(self.0); }
        }
    }
    let raw = unsafe { OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_CONNECT) };
    if raw.is_null() {
        return Err(std::io::Error::last_os_error().into());
    }
    let manager = Handle(raw);
    let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
    let raw = unsafe { OpenServiceW(manager.0, name.as_ptr(), SERVICE_QUERY_STATUS | SERVICE_START | SERVICE_STOP) };
    if raw.is_null() {
        return Err(std::io::Error::last_os_error().into());
    }
    let service = Handle(raw);
    let query = || -> Result<SERVICE_STATUS> {
        let mut status: SERVICE_STATUS = unsafe { std::mem::zeroed() };
        if unsafe { QueryServiceStatus(service.0, &mut status) } == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(status)
    };
    let deadline = Instant::now() + Duration::from_secs(45);
    let wait = |desired| -> Result<()> {
        loop {
            if query()?.dwCurrentState == desired {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(anyhow!("timed out waiting for Windows service state {desired}"));
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    };
    let mut status = query()?;
    if status.dwCurrentState == SERVICE_START_PENDING {
        wait(SERVICE_RUNNING)?;
        status = query()?;
    }
    if status.dwCurrentState != SERVICE_STOPPED {
        if status.dwCurrentState != SERVICE_STOP_PENDING
            && unsafe { ControlService(service.0, SERVICE_CONTROL_STOP, &mut status) } == 0
        {
            return Err(std::io::Error::last_os_error().into());
        }
        wait(SERVICE_STOPPED)?;
    }
    if unsafe { StartServiceW(service.0, 0, std::ptr::null()) } == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    wait(SERVICE_RUNNING)
}

fn report_status(handle: SERVICE_STATUS_HANDLE, state: u32, controls_accepted: u32, wait_hint_ms: u32) {
    let status = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: controls_accepted,
        dwWin32ExitCode: NO_ERROR,
        dwServiceSpecificExitCode: 0,
        dwCheckPoint: if matches!(state, SERVICE_START_PENDING | SERVICE_STOP_PENDING) { 1 } else { 0 },
        dwWaitHint: wait_hint_ms,
    };
    unsafe {
        let _ = SetServiceStatus(handle, &raw const status);
    }
}
