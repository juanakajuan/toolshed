//! Disk and network speed tests. Both run on a thread of their own and report as they go.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use rand::RngCore;
use rustix::fs::{Advice, IFlags, OFlags};

use super::disk;
use crate::format;
use crate::jobs::missing_program;

/// One measured number, as it stands.
#[derive(Clone, Debug)]
pub struct Reading {
    pub key: &'static str,
    pub value: f64,
    /// 1 when this one is done.
    pub progress: f32,
}

type Tell = dyn Fn(Reading) + Send + Sync;

pub enum Event {
    Reading(Reading),
    Finished(Result<(), String>),
}

pub struct Test {
    pub events: async_channel::Receiver<Event>,
    stop: Arc<AtomicBool>,
}

impl Drop for Test {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn start(run: impl FnOnce(&AtomicBool, &Tell) -> Result<()> + Send + 'static) -> Test {
    let (send, events) = async_channel::unbounded();
    let stop = Arc::new(AtomicBool::new(false));
    let shared = stop.clone();
    std::thread::spawn(move || {
        let tell = send.clone();
        let done = run(&shared, &move |reading| drop(tell.send_blocking(Event::Reading(reading))));
        let _ = send.send_blocking(Event::Finished(done.map_err(|err| format!("{err:#}"))));
    });
    Test { events, stop }
}

// Disk

const MIB: u64 = 1024 * 1024;
const BLOCK: usize = 4 << 20;
const PAGE: usize = 4096;
/// A slow disk stops here and is judged by what it managed.
const LONGEST: Duration = Duration::from_secs(10);
/// Requests on the way at once, as a big copy would have.
const LANES: usize = 4;

/// Memory at an address the disk can use directly.
struct Buffer {
    memory: Vec<u8>,
    start: usize,
    len: usize,
}

impl Buffer {
    fn new(len: usize) -> Self {
        let memory = vec![0; len + PAGE];
        let start = memory.as_ptr().align_offset(PAGE);
        Self { memory, start, len }
    }

    /// Data that does not compress, so a clever disk or file system can't cheat.
    fn random(len: usize) -> Self {
        let mut buffer = Self::new(len);
        rand::rng().fill_bytes(buffer.bytes());
        buffer
    }

    fn bytes(&mut self) -> &mut [u8] {
        &mut self.memory[self.start..self.start + self.len]
    }
}

pub fn test_disk(folder: PathBuf, megabytes: u64) -> Test {
    start(move |stop, tell| disk_run(&folder, megabytes * MIB, stop, tell))
}

fn disk_run(folder: &Path, size: u64, stop: &AtomicBool, tell: &Tell) -> Result<()> {
    let free = disk(folder)?.free;
    if free < size + 500_000_000 {
        bail!("There is only {} free there. The test needs {} and some room to spare.", format::size(free), format::size(size));
    }
    // It has no name from the start, so nothing is left behind even after a crash.
    let file = tempfile::tempfile_in(folder).map_err(|err| anyhow!("Can’t write to {}: {err}", format::tilde(folder)))?;
    // Btrfs would copy and check each block in memory. Other file systems don't know the flag.
    let _ = rustix::fs::ioctl_setflags(&file, rustix::fs::ioctl_getflags(&file).unwrap_or(IFlags::empty()) | IFlags::NOCOW);
    let flags = rustix::fs::fcntl_getfl(&file)?;
    rustix::fs::fcntl_setfl(&file, flags | OFlags::DIRECT).map_err(|_| anyhow!("This disk can only be used through memory, so its real speed can’t be measured"))?;

    let written = lanes(size, stop, true, &file, &|value, progress| tell(Reading { key: "write", value, progress }))?;
    rustix::fs::fadvise(&file, 0, None, Advice::DontNeed)?;
    lanes(written, stop, false, &file, &|value, progress| tell(Reading { key: "read", value, progress }))?;
    small_blocks(written, stop, false, &file, &|value, progress| tell(Reading { key: "random-read", value, progress }))?;
    small_blocks(written, stop, true, &file, &|value, progress| tell(Reading { key: "random-write", value, progress }))?;
    Ok(())
}

/// Reads or writes big blocks one after another, and returns how many bytes it got through.
fn lanes(size: u64, stop: &AtomicBool, write: bool, file: &std::fs::File, report: &(dyn Fn(f64, f32) + Sync)) -> Result<u64> {
    let blocks = size / BLOCK as u64;
    let (next, done) = (AtomicU64::new(0), AtomicU64::new(0));
    let begun = Instant::now();
    let speed = |bytes: u64| bytes as f64 / begun.elapsed().as_secs_f64().max(1e-6);
    std::thread::scope(|scope| {
        let threads: Vec<_> = (0..LANES)
            .map(|lane| {
                let (next, done) = (&next, &done);
                scope.spawn(move || -> Result<()> {
                    let mut buffer = if write { Buffer::random(BLOCK) } else { Buffer::new(BLOCK) };
                    while begun.elapsed() < LONGEST && !stop.load(Ordering::Relaxed) {
                        let block = next.fetch_add(1, Ordering::Relaxed);
                        if block >= blocks {
                            break;
                        }
                        if write {
                            file.write_all_at(buffer.bytes(), block * BLOCK as u64)?;
                        } else {
                            file.read_exact_at(buffer.bytes(), block * BLOCK as u64)?;
                        }
                        let bytes = done.fetch_add(BLOCK as u64, Ordering::Relaxed) + BLOCK as u64;
                        if lane == 0 {
                            report(speed(bytes), (bytes as f32 / size as f32).max(begun.elapsed().as_secs_f32() / LONGEST.as_secs_f32()).min(0.99));
                        }
                    }
                    Ok(())
                })
            })
            .collect();
        threads.into_iter().try_for_each(|thread| thread.join().map_err(|_| anyhow!("the test stopped unexpectedly"))?)
    })?;
    if write {
        // Counts until the disk says it has everything.
        rustix::fs::fdatasync(file)?;
    }
    if stop.load(Ordering::Relaxed) {
        bail!("Stopped");
    }
    let bytes = done.load(Ordering::Relaxed);
    report(speed(bytes), 1.);
    Ok(bytes)
}

/// Reads or writes 4 KB at random places, one at a time, like starting an app does.
fn small_blocks(size: u64, stop: &AtomicBool, write: bool, file: &std::fs::File, report: &dyn Fn(f64, f32)) -> Result<()> {
    const LENGTH: Duration = Duration::from_secs(2);
    let mut buffer = Buffer::random(PAGE);
    let begun = Instant::now();
    let (mut bytes, mut told) = (0u64, begun);
    while begun.elapsed() < LENGTH {
        if stop.load(Ordering::Relaxed) {
            bail!("Stopped");
        }
        let at = rand::random_range(0..size / PAGE as u64) * PAGE as u64;
        if write {
            file.write_all_at(buffer.bytes(), at)?;
        } else {
            file.read_exact_at(buffer.bytes(), at)?;
        }
        bytes += PAGE as u64;
        if told.elapsed() > Duration::from_millis(100) {
            told = Instant::now();
            report(bytes as f64 / begun.elapsed().as_secs_f64(), begun.elapsed().as_secs_f32() / LENGTH.as_secs_f32());
        }
    }
    if write {
        rustix::fs::fdatasync(file)?;
    }
    report(bytes as f64 / begun.elapsed().as_secs_f64(), 1.);
    Ok(())
}

// Network

const HOST: &str = "speed.cloudflare.com";
const STREAMS: usize = 4;
const LENGTH: Duration = Duration::from_secs(7);
/// Left out of the result, while connections open and pick up speed.
const WARM_UP: Duration = Duration::from_secs(1);
/// Whatever the speed, no more than this is moved in each direction.
const MOST_DOWN: u64 = 300_000_000;
const MOST_UP: u64 = 150_000_000;

pub fn test_network() -> Test {
    start(network_run)
}

fn median(mut values: Vec<f64>) -> Option<f64> {
    values.sort_by(f64::total_cmp);
    values.get(values.len() / 2).copied()
}

/// Opening a connection takes one trip there and back.
fn ping(address: &SocketAddr) -> Option<f64> {
    let begun = Instant::now();
    TcpStream::connect_timeout(address, Duration::from_secs(2)).ok()?;
    Some(begun.elapsed().as_secs_f64() * 1000.)
}

fn network_run(stop: &AtomicBool, tell: &Tell) -> Result<()> {
    let address = (HOST, 443).to_socket_addrs().map_err(|_| anyhow!("Could not reach {HOST}. Are you online?"))?.next().context("no address")?;
    let mut pings = Vec::new();
    for n in 1..=12 {
        if stop.load(Ordering::Relaxed) {
            bail!("Stopped");
        }
        pings.extend(ping(&address));
        if let Some(value) = median(pings.clone()) {
            tell(Reading { key: "latency", value, progress: n as f32 / 12. });
        }
        std::thread::sleep(Duration::from_millis(60));
    }
    if pings.is_empty() {
        bail!("{HOST} did not answer. Are you online?");
    }
    let mut busy = transfer(false, &address, stop, &|value, progress| tell(Reading { key: "download", value, progress }))?;
    busy.extend(transfer(true, &address, stop, &|value, progress| tell(Reading { key: "upload", value, progress }))?);
    if let Some(value) = median(busy) {
        tell(Reading { key: "loaded", value, progress: 1. });
    }
    Ok(())
}

fn curl(up: bool) -> Result<Child> {
    let mut cmd = Command::new("curl");
    cmd.args(["-sS", "--fail", "--connect-timeout", "8", "--max-time", "20", "-A", "Toolshed/0.1", "-H", "Expect:"]);
    if up {
        cmd.args(["-X", "POST", "-T", "-", "-o", "/dev/null", &format!("https://{HOST}/__up")]).stdin(Stdio::piped()).stdout(Stdio::null());
    } else {
        cmd.arg(format!("https://{HOST}/__down?bytes={}", MOST_DOWN / STREAMS as u64)).stdin(Stdio::null()).stdout(Stdio::piped());
    }
    cmd.stderr(Stdio::piped()).spawn().map_err(|err| missing_program("curl", err))
}

/// Moves data both ways to find the top speed in bits per second. Returns how long pings took meanwhile.
fn transfer(up: bool, address: &SocketAddr, stop: &AtomicBool, report: &dyn Fn(f64, f32)) -> Result<Vec<f64>> {
    let most = if up { MOST_UP } else { MOST_DOWN };
    let moved = AtomicU64::new(0);
    let over = AtomicBool::new(false);
    let mut children = (0..STREAMS).map(|_| curl(up)).collect::<Result<Vec<_>>>()?;
    let pipes: Vec<_> = children.iter_mut().map(|child| (child.stdin.take(), child.stdout.take())).collect();
    let pings = Mutex::new(Vec::new());
    let speed = std::thread::scope(|scope| {
        for (stdin, stdout) in pipes {
            let (moved, over) = (&moved, &over);
            scope.spawn(move || {
                let mut buffer = vec![0; 64 * 1024];
                if up {
                    rand::rng().fill_bytes(&mut buffer);
                }
                let (mut stdin, mut stdout) = (stdin, stdout);
                while !over.load(Ordering::Relaxed) && moved.load(Ordering::Relaxed) < most {
                    let done = match (&mut stdin, &mut stdout) {
                        (Some(pipe), _) => pipe.write_all(&buffer).map(|()| buffer.len()),
                        (_, Some(pipe)) => pipe.read(&mut buffer),
                        _ => break,
                    };
                    match done {
                        Ok(count) if count > 0 => moved.fetch_add(count as u64, Ordering::Relaxed),
                        _ => break,
                    };
                }
            });
        }
        scope.spawn(|| {
            std::thread::sleep(WARM_UP);
            while !over.load(Ordering::Relaxed) {
                pings.lock().unwrap().extend(ping(address));
                std::thread::sleep(Duration::from_millis(150));
            }
        });

        let begun = Instant::now();
        // Time and bytes at the end of the warm-up, or as soon as a quarter is through on a very fast line.
        let mut from: Option<(Instant, u64)> = None;
        let mut speed = 0.;
        loop {
            std::thread::sleep(Duration::from_millis(50));
            let (now, bytes) = (Instant::now(), moved.load(Ordering::Relaxed));
            if from.is_none() && bytes > 0 && (begun.elapsed() >= WARM_UP || bytes > most / 4) {
                from = Some((now, bytes));
            }
            if let Some((then, before)) = from.filter(|(then, _)| now.duration_since(*then) > Duration::from_millis(200)) {
                speed = (bytes - before) as f64 * 8. / now.duration_since(then).as_secs_f64();
            }
            let progress = (begun.elapsed().as_secs_f32() / LENGTH.as_secs_f32()).max(bytes as f32 / most as f32);
            report(speed, progress.min(0.99));
            let ended = children.iter_mut().all(|child| !matches!(child.try_wait(), Ok(None)));
            if progress >= 1. || ended || stop.load(Ordering::Relaxed) {
                break;
            }
        }
        over.store(true, Ordering::Relaxed);
        // Frees threads waiting on a pipe.
        for child in &mut children {
            let _ = child.kill();
        }
        speed
    });
    let mut said = String::new();
    for child in &mut children {
        if let Some(mut errors) = child.stderr.take() {
            let _ = errors.read_to_string(&mut said);
        }
        let _ = child.wait();
    }
    if stop.load(Ordering::Relaxed) {
        bail!("Stopped");
    }
    if speed <= 0. {
        let why = said.lines().next().unwrap_or("nothing came through").trim_start_matches("curl: ");
        bail!("The {} test did not work: {why}", if up { "upload" } else { "download" });
    }
    report(speed, 1.);
    Ok(pings.into_inner().unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_disk_test_leaves_nothing_behind() {
        let dir = tempfile::tempdir_in(std::env::current_exe().unwrap().parent().unwrap()).unwrap();
        let stop = AtomicBool::new(false);
        let seen = Mutex::new(Vec::new());
        let result = {
            // Stops in the middle of writing.
            let tell = |reading: Reading| {
                assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
                stop.store(true, Ordering::Relaxed);
                seen.lock().unwrap().push(reading.key);
            };
            lanes_for_test(dir.path(), &stop, &tell)
        };
        assert_eq!(result.unwrap_err().to_string(), "Stopped");
        assert!(seen.into_inner().unwrap().contains(&"write"));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    fn lanes_for_test(folder: &Path, stop: &AtomicBool, tell: &(dyn Fn(Reading) + Sync)) -> Result<()> {
        let file = tempfile::tempfile_in(folder)?;
        lanes(4096 * MIB, stop, true, &file, &|value, progress| tell(Reading { key: "write", value, progress })).map(drop)
    }
}
