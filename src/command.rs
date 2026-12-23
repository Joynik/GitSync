//! Bounded execution for Git, its hooks and repository provisioning.
use std::io::{self, Read, Seek};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

// Only the CLI requests process-wide cancellation, immediately before shutdown.
static CANCELLED: AtomicBool = AtomicBool::new(false);

pub fn cancel_commands() {
    CANCELLED.store(true, Ordering::Release);
}

pub fn cancelled() -> bool {
    CANCELLED.load(Ordering::Acquire)
}

fn interrupted() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "Git operation cancelled")
}

pub trait CommandTimeout {
    fn bounded_output(&mut self) -> io::Result<Output>;
}

impl CommandTimeout for Command {
    fn bounded_output(&mut self) -> io::Result<Output> {
        execute(self, true)
    }
}

// Local rollback must finish even if cancellation arrives during checkout.
pub(crate) fn cleanup_output(command: &mut Command) -> io::Result<Output> {
    execute(command, false)
}

fn execute(command: &mut Command, cancellable: bool) -> io::Result<Output> {
    let is_cancelled = || cancellable && cancelled();
    if is_cancelled() {
        return Err(interrupted());
    }
    let secs = std::env::var("GITSYNC_GIT_TIMEOUT_SECS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(120);
    let timeout = Duration::from_secs(secs);
    // Anonymous files avoid pipe backpressure and waiting for inherited pipes
    // when a hook launches a background process.
    let mut stdout = tempfile::tempfile()?;
    let mut stderr = tempfile::tempfile()?;
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = command
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(stdout.try_clone()?)
        .stderr(stderr.try_clone()?)
        .spawn()?;
    let start = Instant::now();
    let mut delay = Duration::from_millis(1);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if !is_cancelled() && start.elapsed() < timeout => {
                std::thread::sleep(delay.min(timeout.saturating_sub(start.elapsed())));
                delay = (delay * 2).min(Duration::from_millis(50));
            }
            result => {
                #[cfg(unix)]
                {
                    // SAFETY: the unreaped child leads a private process group.
                    let group = child.id() as libc::pid_t;
                    unsafe {
                        libc::killpg(
                            group,
                            if is_cancelled() {
                                libc::SIGINT
                            } else {
                                libc::SIGTERM
                            },
                        );
                    }
                    // Give Git a chance to remove lock files before killing stuck hooks.
                    std::thread::sleep(Duration::from_millis(200));
                    // SAFETY: keep the group leader unreaped until the last signal.
                    unsafe {
                        libc::killpg(group, libc::SIGKILL);
                    }
                }
                let _ = child.kill();
                child.wait()?;
                result?;
                if is_cancelled() {
                    return Err(interrupted());
                }
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!(
                        "{} timed out after {secs}s",
                        command.get_program().to_string_lossy()
                    ),
                ));
            }
        }
    };
    let read = |file: &mut std::fs::File| -> io::Result<Vec<u8>> {
        file.rewind()?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        Ok(bytes)
    };
    Ok(Output {
        status,
        stdout: read(&mut stdout)?,
        stderr: read(&mut stderr)?,
    })
}
