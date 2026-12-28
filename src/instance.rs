//! One Toolshed per display: a second start hands its request to the one that runs.

use std::ffi::OsStr;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::catalog::{self, Tool};

/// What a start of Toolshed wants.
#[derive(Default, Debug, PartialEq, Serialize, Deserialize)]
pub struct Request {
    tool: Option<String>,
    /// Absolute paths as bytes, since names don't have to be UTF-8.
    files: Vec<Vec<u8>>,
    /// Opens the quick launcher instead of the main window.
    pub quick: bool,
    /// Lets the running window come to the front on Wayland.
    pub token: Option<String>,
}

impl Request {
    pub fn open(tool: Option<&Tool>, files: &[PathBuf]) -> Self {
        let absolute = |file: &PathBuf| std::path::absolute(file).unwrap_or_else(|_| file.clone()).into_os_string().into_vec();
        Self { tool: tool.map(|tool| tool.id.to_string()), files: files.iter().map(absolute).collect(), ..Self::default() }
    }

    pub fn quick() -> Self {
        Self { quick: true, ..Self::default() }
    }

    pub fn with_token(mut self, token: Option<String>) -> Self {
        self.token = token.filter(|token| !token.is_empty());
        self
    }

    pub fn tool(&self) -> Option<&'static Tool> {
        catalog::find(self.tool.as_deref()?)
    }

    pub fn files(&self) -> Vec<PathBuf> {
        self.files.iter().map(|file| PathBuf::from(OsStr::from_bytes(file))).collect()
    }
}

pub enum Claim {
    /// The running Toolshed took the request.
    Sent,
    /// This is the first one, and it takes requests from later ones.
    First(UnixListener),
    /// There is no way to tell, so this one runs by itself.
    Alone,
}

fn socket() -> Option<PathBuf> {
    let display = ["WAYLAND_DISPLAY", "DISPLAY"].iter().find_map(|name| std::env::var(name).ok().filter(|value| !value.is_empty()))?;
    let display: String = display.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).collect();
    Some(dirs::runtime_dir()?.join(format!("toolshed-{display}.sock")))
}

fn send(mut stream: UnixStream, request: &Request) -> Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(4)))?;
    stream.set_write_timeout(Some(Duration::from_secs(4)))?;
    writeln!(stream, "{}", serde_json::to_string(request)?)?;
    let mut answer = String::new();
    BufReader::new(stream).read_line(&mut answer)?;
    anyhow::ensure!(answer == "ok\n", "the running Toolshed did not answer");
    Ok(())
}

/// Hands the request over, or becomes the instance that takes them.
pub fn claim(request: &Request) -> Claim {
    let Some(path) = socket() else { return Claim::Alone };
    let claimed = (|| -> Result<Claim> {
        // Held while deciding, so two starts at once don't both become the first.
        let lock = std::fs::File::create(path.with_extension("lock"))?;
        rustix::fs::flock(&lock, rustix::fs::FlockOperation::LockExclusive)?;
        if let Ok(stream) = UnixStream::connect(&path) {
            send(stream, request)?;
            return Ok(Claim::Sent);
        }
        // Left behind by one that was killed.
        let _ = std::fs::remove_file(&path);
        Ok(Claim::First(UnixListener::bind(&path).context("could not listen for other starts")?))
    })();
    claimed.unwrap_or_else(|err| {
        eprintln!("toolshed: {err:#}. Opening another window");
        Claim::Alone
    })
}

/// Passes requests on for as long as the receiver is there.
pub fn listen(listener: UnixListener, requests: async_channel::Sender<Request>) {
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut line = String::new();
            let read = BufReader::new(&stream).take(4_000_000).read_line(&mut line);
            let Some(request) = read.ok().and_then(|_| serde_json::from_str::<Request>(&line).ok()) else { continue };
            if requests.send_blocking(request).is_err() {
                break;
            }
            let _ = (&stream).write_all(b"ok\n");
        }
    });
}

/// Gives the window focus. On Wayland that takes the token the new start came with.
pub fn raise(window: &gpui::Window, token: Option<&str>) {
    let done = token.is_some_and(|token| activate(window, token).is_some());
    if !done {
        window.activate_window();
        // KDE keeps a window without a token in the background, minimized or not.
        std::thread::spawn(|| {
            if let Err(err) = crate::tools::capture::raise_on_kde() {
                eprintln!("toolshed: could not come to the front: {err:#}");
            }
        });
    }
}

struct Activation;

impl wayland_client::Dispatch<wayland_client::protocol::wl_registry::WlRegistry, wayland_client::globals::GlobalListContents> for Activation {
    fn event(
        _: &mut Self,
        _: &wayland_client::protocol::wl_registry::WlRegistry,
        _: wayland_client::protocol::wl_registry::Event,
        _: &wayland_client::globals::GlobalListContents,
        _: &wayland_client::Connection,
        _: &wayland_client::QueueHandle<Self>,
    ) {
    }
}

wayland_client::delegate_noop!(Activation: ignore wayland_protocols::xdg::activation::v1::client::xdg_activation_v1::XdgActivationV1);

/// GPUI can only spend a token at start, so this talks to the compositor over GPUI's connection.
fn activate(window: &gpui::Window, token: &str) -> Option<()> {
    use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
    use wayland_client::protocol::wl_surface::WlSurface;
    use wayland_client::{Connection, Proxy, backend};
    use wayland_protocols::xdg::activation::v1::client::xdg_activation_v1::XdgActivationV1;

    let RawDisplayHandle::Wayland(display) = HasDisplayHandle::display_handle(window).ok()?.as_raw() else { return None };
    let RawWindowHandle::Wayland(surface) = HasWindowHandle::window_handle(window).ok()?.as_raw() else { return None };
    // SAFETY: both pointers belong to GPUI's connection and window, which outlive this call.
    let backend = unsafe { backend::Backend::from_foreign_display(display.display.as_ptr().cast()) };
    let surface = unsafe { backend::ObjectId::from_ptr(WlSurface::interface(), surface.surface.as_ptr().cast()) }.ok()?;
    let connection = Connection::from_backend(backend);
    let surface = WlSurface::from_id(&connection, surface).ok()?;
    let (globals, queue) = wayland_client::globals::registry_queue_init::<Activation>(&connection).ok()?;
    let activation: XdgActivationV1 = globals.bind(&queue.handle(), 1..=1, ()).ok()?;
    activation.activate(token.to_string(), &surface);
    activation.destroy();
    connection.flush().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_survive_the_trip() {
        let odd = PathBuf::from(OsStr::from_bytes(b"/tmp/\xff\n-x %"));
        let request = Request::open(catalog::find("zip"), std::slice::from_ref(&odd)).with_token(Some("t".into()));
        let line = serde_json::to_string(&request).unwrap();
        assert!(!line.contains('\n'));
        let back: Request = serde_json::from_str(&line).unwrap();
        assert_eq!((back.files(), back.tool().map(|tool| tool.id)), (vec![odd], Some("zip")));
    }
}
