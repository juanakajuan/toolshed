//! Clean Keyboard: holds every keyboard for a while, so nothing else hears the keys.
//!
//! The hold is a kernel grab on an open device. A thread owns the devices and lets go when time is
//! up, whatever the window is doing. The kernel lets go by itself when the process ends.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use rustix::io::Errno;
use rustix::ioctl::{IntegerSetter, Opcode, ioctl};

/// EVIOCGRAB from linux/input.h, `_IOW('E', 0x90, int)`.
const GRAB: Opcode = 0x4004_4590;

/// No pause is longer than this.
pub const LONGEST: Duration = Duration::from_secs(120);

fn grab(device: &File, on: bool) -> rustix::io::Result<()> {
    // SAFETY: EVIOCGRAB takes its argument by value and touches no memory of ours.
    unsafe { ioctl(device, IntegerSetter::<GRAB>::new_usize(usize::from(on))) }
}

/// The codes in a `capabilities` file: words in hex, the highest first.
fn bits(text: &str) -> impl Fn(u32) -> bool {
    let words: Vec<u64> = text.split_whitespace().rev().map(|word| u64::from_str_radix(word, 16).unwrap_or(0)).collect();
    move |code| words.get(code as usize / 64).is_some_and(|word| word >> (code % 64) & 1 == 1)
}

/// Whether a device has typing or media keys. Mice and touchpads must keep working, since a click
/// ends the pause. Many keyboards list mouse buttons they don't have, so what counts is movement.
fn is_keyboard(keys: &str, movement: &str) -> bool {
    const MOUSE_LEFT: u32 = 0x110;
    const TOUCH: u32 = 0x14a;
    let (has, moves) = (bits(keys), bits(movement));
    let points = has(TOUCH) || (has(MOUSE_LEFT) && moves(0) && moves(1));
    !points && (1..0x100).any(has)
}

/// Debug builds only touch the devices listed in this variable, so tests can't lock anyone out.
const TEST_DEVICES: &str = "TOOLSHED_INPUT_DEVICES";

fn keyboards() -> Result<Vec<PathBuf>> {
    if cfg!(debug_assertions) {
        let Some(list) = std::env::var_os(TEST_DEVICES) else { bail!("A debug build only pauses the devices named in {TEST_DEVICES}") };
        return Ok(std::env::split_paths(&list).collect());
    }
    let mut found = Vec::new();
    for entry in std::fs::read_dir("/sys/class/input")?.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let read = |kind: &str| std::fs::read_to_string(entry.path().join("device/capabilities").join(kind)).unwrap_or_default();
        if name.starts_with("event") && is_keyboard(&read("key"), &read("rel")) {
            found.push(Path::new("/dev/input").join(name));
        }
    }
    Ok(found)
}

/// Keeps the keyboards silent until dropped or until its time is up.
pub struct Pause {
    pub until: Instant,
    pub count: usize,
    _stop: Sender<()>,
}

pub enum Refused {
    /// The user may not open input devices.
    NoAccess,
    Other(anyhow::Error),
}

pub fn pause(length: Duration) -> Result<Pause, Refused> {
    hold(&keyboards().map_err(Refused::Other)?, length)
}

fn hold(paths: &[PathBuf], length: Duration) -> Result<Pause, Refused> {
    let length = length.min(LONGEST);
    let (mut held, mut denied, mut busy) = (Vec::new(), 0, 0);
    for path in paths {
        match File::open(path) {
            Ok(device) => match grab(&device, true) {
                Ok(()) => held.push(device),
                // Another program, such as a key remapper, holds it and sends its keys on through a device of its own.
                Err(Errno::BUSY) => busy += 1,
                Err(_) => denied += 1,
            },
            Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => denied += 1,
            // Unplugged a moment ago.
            Err(_) => {}
        }
    }
    // Half a pause would be worse than none, so all have to agree.
    if denied > 0 {
        return Err(Refused::NoAccess);
    }
    if held.is_empty() {
        return Err(Refused::Other(anyhow::anyhow!(if busy > 0 { "Another program is holding the keyboard" } else { "No keyboard was found" })));
    }
    let count = held.len();
    let until = Instant::now() + length;
    let (stop, stopped) = channel::<()>();
    std::thread::spawn(move || {
        // Ends early when the other side is dropped.
        while let Err(RecvTimeoutError::Timeout) = stopped.recv_timeout(until.saturating_duration_since(Instant::now())) {
            if Instant::now() >= until {
                break;
            }
        }
        for device in &held {
            let _ = grab(device, false);
        }
    });
    Ok(Pause { until, count, _stop: stop })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_keyboards_from_mice() {
        // Copied from /sys/class/input: a plain keyboard, one that lists mouse buttons, a mouse,
        // a power button and a sound card.
        assert!(is_keyboard("1000000000007 ff9f207ac14057ff febeffdfffefffff fffffffffffffffe", "0"));
        assert!(is_keyboard("1130ffb8b17c007 ffff7bfad951dfff ffbeffdfffefffff fffffffffffffffe", "1040"));
        assert!(!is_keyboard("1f0000 0 0 0 0", "1943"));
        assert!(is_keyboard("8000 10000000000000 0", "0"));
        assert!(!is_keyboard("0", "0"));
        assert!(!is_keyboard("", ""));
    }

    /// Run with a virtual keyboard: TOOLSHED_INPUT_DEVICES=/dev/input/eventN cargo test -- --ignored holds
    #[test]
    #[ignore = "needs a virtual keyboard"]
    fn holds_and_lets_go() {
        let paths = keyboards().unwrap();
        let other = File::open(&paths[0]).unwrap();
        let free = || grab(&other, true).map(|()| grab(&other, false).unwrap()).is_ok();
        assert!(free());
        let pause = hold(&paths, Duration::from_secs(60)).ok().unwrap();
        assert!(!free());
        drop(pause);
        std::thread::sleep(Duration::from_millis(100));
        assert!(free());
        // The window forgets about it, and time still runs out.
        let pause = hold(&paths, Duration::from_millis(400)).ok().unwrap();
        assert!(!free());
        std::thread::sleep(Duration::from_millis(600));
        assert!(free());
        drop(pause);
    }
}
