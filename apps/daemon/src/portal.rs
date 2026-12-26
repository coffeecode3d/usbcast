//! Optional PipeWire ScreenCast capture backend through xdg-desktop-portal.
//!
//! The D-Bus portal session and the restricted PipeWire remote fd are handled
//! by an embedded Python + GStreamer helper (`tools/portal-capture.py`); this
//! module spawns it, reads raw downscaled BGRA frames from its stdout and
//! restarts the helper if the portal stream goes away.

use std::io::{self, Read};
use std::os::unix::fs::MetadataExt;
use std::os::unix::process::CommandExt;
use std::process::{Child, ChildStdout, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use crate::capture::Grabbed;

const HELPER: &str = include_str!("../../../tools/portal-capture.py");

pub struct PortalCapture {
    width: u32,
    height: u32,
    child: Option<Child>,
    stdout: Option<ChildStdout>,
}

impl PortalCapture {
    pub fn new(source_width: u32, source_height: u32, downscale: u32) -> io::Result<Self> {
        let div = downscale.max(1);
        let width = (source_width / div).max(2);
        let height = (source_height / div).max(2);
        eprintln!("usbcast: portal ScreenCast backend -> {width}x{height} BGRA");
        Ok(Self {
            width,
            height,
            child: None,
            stdout: None,
        })
    }

    fn spawn(&mut self) -> io::Result<()> {
        let mut command = Command::new("python3");
        command
            .arg("-c")
            .arg(HELPER)
            .arg("--width")
            .arg(self.width.to_string())
            .arg("--height")
            .arg(self.height.to_string());
        let runtime = std::env::var_os("XDG_RUNTIME_DIR");
        if std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_none()
            && let Some(runtime) = runtime.as_ref()
        {
            let mut address = std::ffi::OsString::from("unix:path=");
            address.push(runtime);
            address.push("/bus");
            command.env("DBUS_SESSION_BUS_ADDRESS", address);
        }
        // The daemon needs root for /dev/uinput, but the portal and the
        // session PipeWire socket belong to the graphical session user.
        if unsafe { libc::geteuid() } == 0
            && let Some(runtime) = runtime.as_ref()
            && let Ok(meta) = std::fs::metadata(runtime)
        {
            let (uid, gid) = (meta.uid(), meta.gid());
            if uid != 0 {
                command.uid(uid).gid(gid);
                if let Some((name, home)) = passwd_entry(uid) {
                    command.env("USER", &name).env("LOGNAME", name).env("HOME", home);
                }
            }
        }
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|e| io::Error::other(format!("spawn portal-capture helper: {e}")))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("portal-capture helper has no stdout"))?;
        self.child = Some(child);
        self.stdout = Some(stdout);
        Ok(())
    }

    pub fn grab(&mut self, _downscale: u32) -> io::Result<Grabbed> {
        if self.child.is_none() {
            self.spawn()?;
        }
        let size = self.width as usize * self.height as usize * 4;
        let mut bgra = vec![0u8; size];
        let result = match self.stdout.as_mut() {
            Some(stdout) => stdout.read_exact(&mut bgra),
            None => Err(io::Error::other("portal capture stream is not open")),
        };
        match result {
            Ok(()) => Ok(Grabbed {
                width: self.width,
                height: self.height,
                bgra,
            }),
            Err(error) => {
                self.stop();
                Err(io::Error::new(
                    error.kind(),
                    format!("portal ScreenCast stream ended: {error}"),
                ))
            }
        }
    }

    fn stop(&mut self) {
        // Drop the read end first so an orphaned fdsink sees EPIPE as well.
        self.stdout.take();
        if let Some(mut child) = self.child.take() {
            unsafe {
                libc::kill(child.id() as libc::pid_t, libc::SIGTERM);
            }
            let deadline = Instant::now() + Duration::from_millis(400);
            loop {
                match child.try_wait() {
                    Ok(Some(_)) => break,
                    _ if Instant::now() >= deadline => {
                        let _ = child.kill();
                        let _ = child.wait();
                        break;
                    }
                    _ => thread::sleep(Duration::from_millis(10)),
                }
            }
        }
    }
}

impl Drop for PortalCapture {
    fn drop(&mut self) {
        self.stop();
    }
}

fn passwd_entry(uid: u32) -> Option<(String, String)> {
    let text = std::fs::read_to_string("/etc/passwd").ok()?;
    for line in text.lines() {
        let mut fields = line.split(':');
        let name = fields.next()?;
        let _passwd = fields.next()?;
        let id = fields.next()?.parse::<u32>().ok()?;
        let _gid = fields.next()?;
        let _gecos = fields.next()?;
        let home = fields.next()?;
        if id == uid {
            return Some((name.to_string(), home.to_string()));
        }
    }
    None
}
