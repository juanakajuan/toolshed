//! Turns pages into PDFs with a Chromium of our own: no window, and an empty profile that is
//! deleted afterwards. It is driven over a pair of pipes, so no port is opened.

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{ChildStdin, ChildStdout, Command};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use serde_json::{Value, json};

use crate::jobs::{Job, missing_program};

pub struct Print<'a> {
    pub url: &'a str,
    /// Off for our own typeset pages: no scripts and no network at all.
    pub online: bool,
    pub paper: Paper,
    pub background: bool,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Paper {
    /// Width and height in inches.
    Sheets(f64, f64),
    /// Paper and margins as the page's own styles say.
    Styled,
    /// One sheet as tall as the page.
    Long,
}

pub struct Printed {
    pub title: String,
    pub note: Option<String>,
}

/// How wide a page is laid out for one long sheet, in CSS pixels.
const LONG_WIDTH: f64 = 1200.;
/// The tallest sheet that PDF readers open, which is 200 inches.
const TALLEST: f64 = 19200.;
const LOAD_TIME: Duration = Duration::from_secs(45);

fn chromium() -> Result<std::path::PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let names = ["chromium", "google-chrome-stable", "google-chrome", "brave"];
    names
        .iter()
        .flat_map(|name| std::env::split_paths(&path).map(move |dir| dir.join(name)))
        .find(|file| file.is_file())
        .ok_or_else(|| missing_program("chromium", std::io::ErrorKind::NotFound.into()))
}

struct Browser {
    stdin: ChildStdin,
    messages: Receiver<Value>,
    session: Option<String>,
    next: u64,
    loaded: bool,
    /// The answer to the main document, as an HTTP status.
    status: Option<u64>,
    /// Requests under way.
    waiting: std::collections::HashSet<String>,
}

impl Browser {
    fn new(stdin: ChildStdin, stdout: ChildStdout) -> Self {
        let (tx, messages) = channel();
        std::thread::spawn(move || {
            let mut stdout = BufReader::new(stdout);
            let mut line = Vec::new();
            while stdout.read_until(0, &mut line).is_ok_and(|n| n > 0) {
                if let Ok(value) = serde_json::from_slice(line.strip_suffix(&[0]).unwrap_or(&line))
                    && tx.send(value).is_err()
                {
                    break;
                }
                line.clear();
            }
        });
        Self { stdin, messages, session: None, next: 0, loaded: false, status: None, waiting: Default::default() }
    }

    fn send(&mut self, method: &str, params: Value) -> Result<u64> {
        self.next += 1;
        let mut message = json!({ "id": self.next, "method": method, "params": params });
        if let Some(session) = &self.session {
            message["sessionId"] = session.as_str().into();
        }
        let mut bytes = serde_json::to_vec(&message)?;
        bytes.push(0);
        self.stdin.write_all(&bytes).context("Chromium closed early")?;
        self.stdin.flush()?;
        Ok(self.next)
    }

    /// Takes the next message until the deadline. Events are noted on the way.
    fn receive(&mut self, deadline: Instant) -> Result<Option<Value>> {
        match self.messages.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(message) => {
                self.note(&message)?;
                Ok(Some(message))
            }
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => bail!("Chromium could not start or closed early"),
        }
    }

    fn note(&mut self, message: &Value) -> Result<()> {
        let params = &message["params"];
        let request = || params["requestId"].as_str().unwrap_or_default().to_string();
        match message["method"].as_str().unwrap_or_default() {
            "Page.loadEventFired" => self.loaded = true,
            // An alert would hold up the page for good.
            "Page.javascriptDialogOpening" => drop(self.send("Page.handleJavaScriptDialog", json!({ "accept": false }))?),
            "Network.requestWillBeSent" => drop(self.waiting.insert(request())),
            "Network.loadingFinished" | "Network.loadingFailed" => drop(self.waiting.remove(&request())),
            "Network.responseReceived" if params["type"] == "Document" && self.status.is_none() => self.status = params["response"]["status"].as_u64(),
            _ => {}
        }
        Ok(())
    }

    fn call(&mut self, method: &str, params: Value, time: Duration) -> Result<Value> {
        let id = self.send(method, params)?;
        let deadline = Instant::now() + time;
        while let Some(mut message) = self.receive(deadline)? {
            if message["id"].as_u64() == Some(id) {
                if let Some(error) = message["error"]["message"].as_str() {
                    bail!("Chromium: {error}");
                }
                return Ok(message["result"].take());
            }
        }
        bail!("Chromium did not answer in time")
    }

    fn evaluate(&mut self, script: &str, time: Duration) -> Result<Value> {
        let mut answer = self.call("Runtime.evaluate", json!({ "expression": script, "awaitPromise": true, "returnByValue": true }), time)?;
        Ok(answer["result"]["value"].take())
    }

    /// Waits until nothing was loading for half a second.
    fn settle(&mut self, time: Duration) -> Result<()> {
        let deadline = Instant::now() + time;
        while Instant::now() < deadline {
            let quiet = Instant::now() + Duration::from_millis(500);
            let mut calm = true;
            while self.receive(quiet.min(deadline))?.is_some() {
                calm = false;
            }
            if calm || self.waiting.is_empty() {
                break;
            }
        }
        Ok(())
    }
}

/// Scrolls to the end and back, so pictures that load late do load, then waits for them.
const SCROLL: &str = "(async () => {
    const pause = ms => new Promise(done => setTimeout(done, ms));
    for (let y = 0, n = 0; y < document.documentElement.scrollHeight && n < 120; y += 700, n++) {
        window.scrollTo(0, y);
        await pause(40);
    }
    window.scrollTo(0, 0);
    const late = [...document.images].filter(image => !image.complete);
    await Promise.race([pause(6000), Promise.all(late.map(image => new Promise(done => { image.onload = image.onerror = done; })))]);
    if (document.fonts) await Promise.race([pause(2000), document.fonts.ready]);
})()";

/// Chromium's error codes in plain words.
fn explain(error: &str) -> String {
    match error {
        "net::ERR_NAME_NOT_RESOLVED" => "This address does not exist, or you are offline".into(),
        "net::ERR_INTERNET_DISCONNECTED" => "You are offline".into(),
        "net::ERR_CONNECTION_REFUSED" | "net::ERR_CONNECTION_RESET" | "net::ERR_EMPTY_RESPONSE" => "The site did not accept the connection".into(),
        "net::ERR_TIMED_OUT" | "net::ERR_CONNECTION_TIMED_OUT" => "The site did not answer".into(),
        "net::ERR_UNSAFE_PORT" => "Chromium does not open pages on this port".into(),
        "net::ERR_ABORTED" => "This link is a download, not a web page".into(),
        error if error.starts_with("net::ERR_CERT") => "The site’s certificate is not valid".into(),
        error => format!("The page could not be opened ({error})"),
    }
}

/// Prints one page to `out`.
pub fn print(job: &Job, page: &Print, out: &Path) -> Result<Printed> {
    let profile = tempfile::Builder::new().prefix("toolshed-browser-").tempdir().context("could not create a temporary folder")?;
    let mut cmd = Command::new("sh");
    // Chromium takes messages on file 3 and answers on file 4.
    cmd.args(["-c", "exec \"$0\" \"$@\" 3<&0 4>&1 >/dev/null 2>&1"]).arg(chromium()?).args([
        "--headless=new",
        "--remote-debugging-pipe",
        "--no-first-run",
        "--no-default-browser-check",
        "--disable-extensions",
        "--disable-sync",
        "--disable-background-networking",
        "--disable-component-update",
        "--disable-default-apps",
        "--disable-gpu",
        "--mute-audio",
        "--hide-scrollbars",
        "--password-store=basic",
        "--use-mock-keychain",
    ]);
    if !page.online {
        cmd.args(["--host-resolver-rules=MAP * ~NOTFOUND", "--proxy-server=127.0.0.1:9"]);
    }
    cmd.arg(format!("--user-data-dir={}", profile.path().display())).arg("about:blank");
    // Keeps its caches and settings out of the home folder.
    cmd.env("XDG_CONFIG_HOME", profile.path()).env("XDG_CACHE_HOME", profile.path());
    job.converse(&mut cmd, |stdin, stdout| talk(job, Browser::new(stdin, stdout), page, out))
}

fn talk(job: &Job, mut browser: Browser, page: &Print, out: &Path) -> Result<Printed> {
    let soon = Duration::from_secs(20);
    let target = browser.call("Target.createTarget", json!({ "url": "about:blank" }), soon)?;
    let session = browser.call("Target.attachToTarget", json!({ "targetId": target["targetId"], "flatten": true }), soon)?;
    browser.call("Browser.setDownloadBehavior", json!({ "behavior": "deny" }), soon)?;
    browser.session = Some(session["sessionId"].as_str().context("Chromium gave no session")?.to_string());
    browser.call("Page.enable", json!({}), soon)?;
    browser.call("Network.enable", json!({}), soon)?;
    if !page.online {
        browser.call("Emulation.setScriptExecutionDisabled", json!({ "value": true }), soon)?;
    }
    let long = page.paper == Paper::Long;
    if long {
        browser.call("Emulation.setEmulatedMedia", json!({ "media": "screen" }), soon)?;
        browser.call("Emulation.setDeviceMetricsOverride", json!({ "width": LONG_WIDTH, "height": 900, "deviceScaleFactor": 1, "mobile": false }), soon)?;
    }
    job.progress(0.1);

    browser.loaded = false;
    let opened = browser.call("Page.navigate", json!({ "url": page.url }), LOAD_TIME)?;
    if let Some(error) = opened["errorText"].as_str().filter(|text| !text.is_empty()) {
        bail!(explain(error));
    }
    job.progress(0.3);
    let deadline = Instant::now() + LOAD_TIME;
    while !browser.loaded && browser.receive(deadline)?.is_some() {}
    let mut note = None;
    if page.online {
        if let Some(status) = browser.status.filter(|status| *status >= 400) {
            bail!(match status {
                404 | 410 => format!("The site says this page does not exist ({status})"),
                401 | 403 => format!("The site does not let this page be opened ({status})"),
                _ => format!("The site answered with an error ({status})"),
            });
        }
        if !browser.loaded {
            note = Some("The page was still loading after 45 seconds, so parts may be missing".to_string());
        }
        browser.settle(Duration::from_secs(5))?;
        job.progress(0.5);
        // A page that blocks scripts from running can still be printed.
        let _ = browser.evaluate(SCROLL, Duration::from_secs(20));
        browser.settle(Duration::from_secs(4))?;
        let place = browser.evaluate("location.protocol", soon)?;
        if !["http:", "https:"].contains(&place.as_str().unwrap_or_default()) {
            bail!("This link did not lead to a web page");
        }
    }
    let title = browser.evaluate("document.title", soon)?.as_str().unwrap_or_default().trim().to_string();
    job.progress(0.7);

    let mut options = json!({ "printBackground": page.background, "generateDocumentOutline": true, "generateTaggedPDF": true });
    match page.paper {
        Paper::Sheets(width, height) => {
            options["paperWidth"] = width.into();
            options["paperHeight"] = height.into();
        }
        Paper::Styled => options["preferCSSPageSize"] = true.into(),
        Paper::Long => ["marginTop", "marginBottom", "marginLeft", "marginRight"].iter().for_each(|side| options[*side] = 0.into()),
    }
    if !long {
        save(&mut browser, &options, out)?;
        return Ok(Printed { title, note });
    }

    let height = browser.evaluate("Math.max(document.documentElement.scrollHeight, document.body ? document.body.scrollHeight : 0)", soon)?;
    let mut height = height.as_f64().context("could not measure the page")?.max(200.) + 2.;
    let mut pages = 0;
    // Laid out for paper, a page can come out taller than it was on screen.
    for _ in 0..4 {
        let scale = (TALLEST / height).clamp(0.1, 1.);
        options["scale"] = scale.into();
        options["paperWidth"] = (LONG_WIDTH * scale / 96.).into();
        options["paperHeight"] = (height * scale / 96.).into();
        pages = save(&mut browser, &options, out)?;
        if pages == 1 {
            break;
        }
        height *= if pages == 2 { 1.12 } else { pages as f64 };
    }
    if pages > 1 {
        note = Some(format!("This page did not fit on one sheet, so it has {pages}"));
    }
    Ok(Printed { title, note })
}

/// Saves the PDF and returns its number of pages.
fn save(browser: &mut Browser, options: &Value, out: &Path) -> Result<usize> {
    let printed = browser.call("Page.printToPDF", options.clone(), Duration::from_secs(120))?;
    let bytes = base64::engine::general_purpose::STANDARD.decode(printed["data"].as_str().unwrap_or_default())?;
    let pages = lopdf::Document::load_mem(&bytes).map_err(|_| anyhow!("Chromium made no usable PDF"))?.get_pages().len();
    if pages == 0 {
        bail!("Chromium made an empty PDF");
    }
    std::fs::write(out, bytes)?;
    Ok(pages)
}
