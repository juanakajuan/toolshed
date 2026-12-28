//! Offers the tools to AI agents: the Model Context Protocol over standard input and output.

use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Map, Value, json};

use crate::catalog::{self, Kind, TOOLS, Tool};
use crate::cli::{self, options, runs_without_window};
use crate::format;
use crate::jobs::{Cancel, Event};
use crate::options::{Control, Opts};
use crate::store::{OutputKind, Store};
use crate::tools::text::{Files, Live};

const VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
/// Longer results are saved to a file, so they don't flood the agent.
const MAX_TEXT: usize = 100_000;

const INSTRUCTIONS: &str = "Toolshed runs file, media, PDF, text and developer tools on the user’s machine. Give absolute paths. Originals are never changed: results get new names in output_dir, or in the folders from the user’s Toolshed settings. The answer lists the paths of the results.";

fn schema(tool: &Tool) -> Value {
    let mut properties = Map::new();
    let mut required = Vec::new();
    match tool.kind {
        Kind::Batch(spec) => {
            let kinds = if spec.accepts.is_empty() { "Any file or folder.".into() } else { format!("Kinds: {}. A folder stands for every such file in it.", spec.accepts.join(", ")) };
            properties.insert("files".into(), json!({ "type": "array", "items": { "type": "string" }, "minItems": 1, "description": format!("Absolute paths of the {} to work on. {kinds}", spec.noun) }));
            required.push("files");
        }
        Kind::Text(spec) if spec.input.is_some() => {
            properties.insert("text".into(), json!({ "type": "string", "description": "The text to work on. Give this or files." }));
            let most = if spec.files == Files::Many { json!(null) } else { json!(1) };
            let mut files = json!({ "type": "array", "items": { "type": "string" }, "description": "Absolute path of a file to work on, instead of text." });
            if !most.is_null() {
                files["maxItems"] = most;
            }
            properties.insert("files".into(), files);
        }
        _ => {}
    }
    for opt in options(tool) {
        let property = match &opt.control {
            Control::Segmented(choices, ix) | Control::Menu(choices, ix) => json!({ "type": "string", "enum": choices, "default": choices[*ix], "description": opt.label }),
            Control::Toggle(on) => json!({ "type": "boolean", "default": on, "description": opt.label }),
            Control::Text { default, placeholder } => {
                let hint = if placeholder.is_empty() || placeholder == default { opt.label.to_string() } else { format!("{}. Example or meaning when empty: {placeholder}", opt.label) };
                json!({ "type": "string", "default": default, "description": hint })
            }
            Control::File(accepts) => {
                let kinds = if accepts.is_empty() { String::new() } else { format!(" Kinds: {}.", accepts.join(", ")) };
                json!({ "type": "string", "description": format!("{}: absolute path of a file.{kinds}", opt.label) })
            }
        };
        properties.insert(opt.key.into(), property);
    }
    properties.insert("output_dir".into(), json!({ "type": "string", "description": "Absolute path of the folder for the results. It is created if needed. Nothing in it is overwritten." }));
    json!({ "type": "object", "properties": properties, "required": required, "additionalProperties": false })
}

fn describe(tool: &Tool) -> Value {
    let notes: Vec<&str> = cli::groups(tool).iter().map(|group| group.note).filter(|note| !note.is_empty()).collect();
    json!({
        "name": tool.id,
        "title": tool.name,
        "description": format!("{} {}", tool.blurb, notes.join(" ")).trim(),
        "inputSchema": schema(tool),
        "annotations": { "title": tool.name, "readOnlyHint": false, "destructiveHint": false },
    })
}

fn absolute(path: &str) -> Result<PathBuf> {
    let full = match path.strip_prefix("~/") {
        Some(rest) => dirs::home_dir().context("There is no home folder")?.join(rest),
        None => PathBuf::from(path),
    };
    if full.is_absolute() { Ok(full) } else { bail!("{path} isn’t an absolute path") }
}

/// A run that can be cancelled by its request id.
enum Running {
    Batch(Arc<Cancel>),
    Text(Arc<Live>),
    /// Asked for, but not under way yet.
    Starting,
    /// Cancelled, maybe before it could start.
    Cancelled,
}

#[derive(Default)]
struct Server {
    running: Mutex<HashMap<String, Running>>,
}

impl Server {
    fn send(&self, message: &Value) {
        let mut out = std::io::stdout().lock();
        // A closed pipe ends the reading loop too.
        let _ = writeln!(out, "{message}").and_then(|()| out.flush());
    }

    /// Notes a run, or stops it when its cancellation came first.
    fn track(&self, id: &str, run: Running) {
        let mut running = self.running.lock().unwrap();
        if matches!(running.get(id), Some(Running::Cancelled)) {
            stop(&run);
            return;
        }
        running.insert(id.to_string(), run);
    }

    fn cancel(&self, id: &str) {
        if let Some(run) = self.running.lock().unwrap().get_mut(id) {
            stop(run);
            *run = Running::Cancelled;
        }
    }

    fn call(&self, id: &str, params: &Value) -> Result<Value> {
        let name = params["name"].as_str().context("name is missing")?;
        let tool = catalog::find(name).filter(|tool| runs_without_window(tool)).with_context(|| format!("There is no tool named {name}"))?;
        let empty = Map::new();
        let arguments = match &params["arguments"] {
            Value::Null => &empty,
            Value::Object(arguments) => arguments,
            _ => bail!("arguments must be an object"),
        };
        let mut opts = Opts::defaults(cli::groups(tool));
        let (mut files, mut text, mut out) = (Vec::new(), String::new(), None);
        for (key, value) in arguments {
            let string = || value.as_str().with_context(|| format!("{key} must be a string"));
            let known = options(tool).into_iter().find(|opt| opt.key == key);
            match (key.as_str(), known) {
                (_, Some(opt)) => {
                    let value = match (value, &opt.control) {
                        (Value::Bool(on), Control::Toggle(_)) => on.to_string(),
                        // Agents often send a number for a text field that holds one.
                        (Value::Number(number), Control::Text { .. }) => number.to_string(),
                        (_, Control::File(_)) => absolute(string()?)?.to_string_lossy().into_owned(),
                        _ => string()?.to_string(),
                    };
                    cli::set_option(tool, &mut opts, opt.key, &value)?;
                }
                ("files", _) => {
                    for path in value.as_array().context("files must be a list of paths")? {
                        files.push(absolute(path.as_str().context("files must be a list of paths")?)?);
                    }
                }
                ("text", _) if matches!(tool.kind, Kind::Text(_)) => text = string()?.to_string(),
                ("output_dir", _) => out = Some(absolute(string()?)?),
                _ => bail!("{name} has no argument named {key}"),
            }
        }
        let token = params["_meta"]["progressToken"].clone();
        let report = |done: f64, message: &str| {
            if !token.is_null() {
                self.send(&json!({ "jsonrpc": "2.0", "method": "notifications/progress", "params": { "progressToken": token, "progress": done, "total": 1, "message": message } }));
            }
        };
        match tool.kind {
            Kind::Batch(spec) => {
                let mut last = 0.;
                let mut finished = 0;
                let batch = cli::run_batch(tool, spec, &files, opts, out.as_deref(), |cancel| self.track(id, Running::Batch(cancel)), |name, _, total, event| {
                    let share = match event {
                        Event::Progress(_, share) => (f64::from(finished) + f64::from(*share)) / total as f64,
                        Event::Finished(..) => {
                            finished += 1;
                            f64::from(finished) / total as f64
                        }
                        Event::Started(_) => return,
                    };
                    // Progress must rise, and a message per percent is plenty.
                    if share >= last + 0.01 {
                        last = share;
                        report(share, name);
                    }
                })?;
                if batch.stopped {
                    bail!("Stopped");
                }
                let mut lines = Vec::new();
                for (name, paths, note) in &batch.done {
                    for path in paths {
                        lines.push(format!("{name} → {}{}", path.display(), if note.is_empty() { String::new() } else { format!(" ({note})") }));
                    }
                }
                lines.extend(batch.failed.iter().map(|(name, why)| format!("{name} failed: {why}")));
                let made: Vec<String> = batch.done.iter().flat_map(|(_, paths, _)| paths).map(|path| path.display().to_string()).collect();
                let failed: Vec<Value> = batch.failed.iter().map(|(name, why)| json!({ "file": name, "error": why })).collect();
                Ok(json!({
                    "content": [{ "type": "text", "text": lines.join("\n") }],
                    "structuredContent": { "files": made, "failed": failed },
                    "isError": !batch.failed.is_empty(),
                }))
            }
            Kind::Text(spec) => {
                if !text.is_empty() && !files.is_empty() {
                    bail!("Give text or files, not both");
                }
                if spec.files != Files::Many && files.len() > 1 {
                    bail!("{name} takes one file at a time");
                }
                let live = Arc::new(Live::default());
                self.track(id, Running::Text(live.clone()));
                let result = cli::run_text(tool, spec, &text, &files, &opts, &live)?;
                live.check()?;
                let badge = result.badge.as_ref().map(|(badge, _)| badge.clone());
                let save = out.is_some() || result.bytes.is_some() || result.text.len() > MAX_TEXT;
                let shown = if save {
                    let from = files.first().map(PathBuf::as_path);
                    let folder = out.unwrap_or_else(|| {
                        let store = Store::load();
                        let name = cli::text_result_name(tool, spec, &opts, from, &result);
                        store.destination_for(OutputKind::of(Path::new(&name)))
                    });
                    let path = cli::save_text(tool, spec, &opts, from, &result, &folder)?;
                    let size = path.metadata().map_or(0, |meta| meta.len());
                    format!("Saved {} to {}", format::size(size), path.display())
                } else {
                    result.text
                };
                let mut content = vec![json!({ "type": "text", "text": shown })];
                content.extend(badge.map(|badge| json!({ "type": "text", "text": badge })));
                Ok(json!({ "content": content, "isError": result.failed }))
            }
            Kind::Screen(_) => unreachable!("filtered above"),
        }
    }
}

fn stop(run: &Running) {
    match run {
        Running::Batch(cancel) => cancel.stop(),
        Running::Text(live) => live.stop(),
        Running::Starting | Running::Cancelled => {}
    }
}

fn failure(id: &Value, code: i32, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

/// Answers requests until standard input closes. Tools run side by side.
pub fn serve() -> Result<()> {
    let server = Arc::new(Server::default());
    std::thread::scope(|scope| {
        let mut lines = std::io::stdin().lock();
        let mut line = Vec::new();
        loop {
            line.clear();
            match lines.read_until(b'\n', &mut line) {
                Ok(0) => break,
                Ok(_) => {}
                Err(err) => return Err(anyhow!(err)),
            }
            if line.trim_ascii().is_empty() {
                continue;
            }
            let Ok(message) = serde_json::from_slice::<Value>(&line) else {
                server.send(&failure(&Value::Null, -32700, "That isn’t valid JSON"));
                continue;
            };
            let id = message["id"].clone();
            let Some(method) = message["method"].as_str() else {
                // Answers to requests are fine to ignore: this server never asks.
                if message.get("result").is_none() && message.get("error").is_none() {
                    server.send(&failure(&id, -32600, "That isn’t a JSON-RPC request"));
                }
                continue;
            };
            let params = message["params"].clone();
            if id.is_null() {
                if method == "notifications/cancelled" {
                    server.cancel(&params["requestId"].to_string());
                }
                continue;
            }
            let result = match method {
                "initialize" => {
                    let asked = params["protocolVersion"].as_str().unwrap_or("");
                    let version = VERSIONS.iter().find(|version| **version == asked).unwrap_or(&VERSIONS[0]);
                    json!({
                        "protocolVersion": version,
                        "capabilities": { "tools": {} },
                        "serverInfo": { "name": "toolshed", "title": "Toolshed", "version": env!("CARGO_PKG_VERSION") },
                        "instructions": INSTRUCTIONS,
                    })
                }
                "ping" => json!({}),
                "tools/list" => json!({ "tools": TOOLS.iter().filter(|tool| runs_without_window(tool)).map(describe).collect::<Vec<_>>() }),
                "tools/call" => {
                    let name = params["name"].as_str().unwrap_or("");
                    if !catalog::find(name).is_some_and(runs_without_window) {
                        server.send(&failure(&id, -32602, &format!("There is no tool named {name}")));
                        continue;
                    }
                    let server = server.clone();
                    let key = id.to_string();
                    server.track(&key, Running::Starting);
                    scope.spawn(move || {
                        let result = server.call(&key, &params);
                        let cancelled = matches!(server.running.lock().unwrap().remove(&key), Some(Running::Cancelled));
                        // A cancelled request gets no answer.
                        if cancelled {
                            return;
                        }
                        // Problems with a call go to the agent as text, so it can fix them.
                        let result = result.unwrap_or_else(|err| json!({ "content": [{ "type": "text", "text": format!("{err:#}") }], "isError": true }));
                        server.send(&json!({ "jsonrpc": "2.0", "id": id, "result": result }));
                    });
                    continue;
                }
                _ => {
                    server.send(&failure(&id, -32601, &format!("There is no method {method}")));
                    continue;
                }
            };
            server.send(&json!({ "jsonrpc": "2.0", "id": id, "result": result }));
        }
        // The agent is gone, so nobody waits for what still runs.
        for run in server.running.lock().unwrap().values() {
            stop(run);
        }
        Ok(())
    })
}
