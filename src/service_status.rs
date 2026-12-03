use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Deserialize, Serialize)]
pub struct ServiceStatus {
    version: String,
    pid: u32,
}

#[derive(Deserialize, Serialize)]
pub struct ServiceIdentity {
    #[serde(flatten)]
    status: ServiceStatus,
    process_start: String,
}

impl ServiceIdentity {
    pub fn current() -> Result<Self> {
        let pid = std::process::id();
        Ok(Self {
            status: ServiceStatus {
                version: env!("CARGO_PKG_VERSION").into(),
                pid,
            },
            process_start: process_start(pid)?,
        })
    }
}

pub fn path(config: &Path) -> PathBuf {
    config.with_added_extension("status.json")
}

pub fn print(config: &Path, json: bool) -> Result<()> {
    let path = path(config);
    let file = fs::File::open(&path).map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            anyhow::anyhow!(
                "No watch service status at {}. Start gitsync watch.",
                path.display()
            )
        } else {
            anyhow::Error::from(error).context(format!(
                "Could not open service status at {}",
                path.display()
            ))
        }
    })?;
    let identity: ServiceIdentity = serde_json::from_reader(io::BufReader::new(file))
        .with_context(|| {
            format!(
                "Invalid service status at {}. Restart gitsync watch.",
                path.display()
            )
        })?;
    let status = identity.status;
    if status.pid == 0 || status.version.trim().is_empty() || identity.process_start.is_empty() {
        bail!(
            "Invalid service status at {}. Restart gitsync watch.",
            path.display()
        );
    }
    let current_start = process_start(status.pid);
    if !current_start.is_ok_and(|start| start == identity.process_start) {
        bail!(
            "Stale service status at {}. Watch process {} is no longer running or could not be verified.",
            path.display(),
            status.pid
        );
    }
    if json {
        println!("{}", serde_json::to_string(&status)?);
    } else {
        println!("GitSync {} is running (PID {})", status.version, status.pid);
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn process_start(pid: u32) -> Result<String> {
    let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id")?;
    let stat = fs::read_to_string(format!("/proc/{pid}/stat"))?;
    // The process name can contain spaces and closing parentheses.
    let (_, fields) = stat.rsplit_once(')').context("Invalid process stat")?;
    let mut fields = fields.split_whitespace();
    match fields.next() {
        Some("Z" | "X" | "x") | None => bail!("Process has exited"),
        _ => {}
    }
    // The start time is field 22. The iterator has already consumed field 3.
    let start = fields.nth(18).context("Missing process start time")?;
    Ok(format!("{}:{start}", boot.trim()))
}

#[cfg(target_os = "macos")]
fn process_start(pid: u32) -> Result<String> {
    let pid = i32::try_from(pid)?;
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // proc_pidinfo initializes the structure when it returns the full size.
    let read = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    if read != size {
        bail!(
            "Could not read process information: {}",
            io::Error::last_os_error()
        );
    }
    let info = unsafe { info.assume_init() };
    if info.pbi_status == libc::SZOMB {
        bail!("Process has exited");
    }
    Ok(format!(
        "{}:{}",
        info.pbi_start_tvsec, info.pbi_start_tvusec
    ))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn process_start(_pid: u32) -> Result<String> {
    bail!("Process identity is unsupported on this platform")
}
