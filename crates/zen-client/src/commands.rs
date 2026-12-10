//! zen's commands, one table for every client: `/model` in the web chat, `!model` in
//! Matrix and `zen model` on the command line are the same command with the same arguments.
//!
//! [`COMMANDS`] lists them all with where each works ([`Scope`]). The kernel and session commands
//! are parsed ([`parse`]) and run ([`run`]) here, so every client does the same thing; a client
//! adds only what is its own (the web chat's panels and pickers, `zen ask`). The client reads
//! a command before anything reaches the agent and calls the kernel itself with the owner's token.
//!
//! Plugin commands (`contributes.commands`) join the table at run time: [`plugin_commands`] lists
//! them (with their declared `choices`) and [`run_plugin`] runs one; with no argument a command
//! that has choices answers with [`choices_menu`] instead of calling its tool.

use anyhow::{bail, Result};
use serde_json::{json, Value};

use crate::{enc, Client};

/// Where a command works.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// Everywhere: the kernel's state (jobs, skills, memory, …).
    Kernel,
    /// Everywhere, on a session: the open one in a chat, `-s <id>` on the command line.
    Session,
    /// Only in a chat page: its screens and panels (the web app; Matrix leaves them out).
    Screen,
    /// Only on the command line: scripting and setup.
    Line,
}

pub struct Command {
    pub name: &'static str,
    /// Its arguments, as typed after the name.
    pub args: &'static str,
    pub help: &'static str,
    pub scope: Scope,
}

const fn cmd(name: &'static str, args: &'static str, help: &'static str, scope: Scope) -> Command {
    Command { name, args, help, scope }
}

use Scope::*;

/// Every command, in the order help lists them.
pub const COMMANDS: &[Command] = &[
    cmd("new", "[@agent] [title]", "start a new session (with another agent: `new @garry`)", Session),
    cmd("resume", "", "switch to another session", Screen),
    cmd("board", "", "every session, running or idle, with its subagents", Screen),
    cmd("model", "[model]", "this session's model (no argument: list them)", Session),
    cmd("effort", "[level]", "this session's thinking level (no argument: the model's levels)", Session),
    cmd("tools", "[off|on <server>[/<tool>]… | reset]", "this session's MCP servers and tools (no argument: list them); `tools off` turns some off for this session only, `tools on` turns them back on, `tools reset` turns them all back on; what is off in Settings stays off", Session),
    cmd("rename", "<title>", "rename this session", Session),
    cmd("archive", "[done|partial|not-done] [1-10] [note]", "archive this session, saying how it ended and how well it went, 1-10 (partial: continue in a new session with a handoff)", Session),
    cmd("steer", "<message>", "change direction at the next tool boundary", Session),
    cmd("files", "[dir]", "the side panel's Files view: the folder tree (ctrl+b)", Screen),
    cmd("open", "[path]", "show a file next to the chat", Screen),
    cmd("close", "", "close the side panel", Screen),
    cmd("mouse", "", "mouse wheel scrolling on/off", Screen),
    cmd("agents", "[new <name> [description] | rm <name>]", "your agents and what each may use; `agents new` makes one, `agents rm` removes one (kept in backups)", Kernel),
    cmd("tasks", "", "open tasks from the vault's projects, most pressing first", Kernel),
    cmd("jobs", "[run|resume|pause|rm <name> | runs [name]]", "scheduled jobs and their runs", Kernel),
    cmd("skills", "", "skills and how often they're used", Kernel),
    cmd("memory", "[short|long|archived|all | sleep]", "zenbot's memory; `memory sleep` tidies it now", Kernel),
    cmd("mcp", "[login <server>]", "MCP servers; `mcp login <server>` signs in to one", Kernel),
    cmd("plugins", "[add <name|path> [--yes] | rm <name>]", "installed plugins; `plugins add` installs or upgrades one from the marketplace, a .tgz or a folder (asks you to approve its permissions), `plugins rm` removes one (kept in backups, its data stays)", Kernel),
    cmd("models", "", "the models and their thinking levels", Kernel),
    cmd("suggestions", "", "what became of suggested next prompts", Kernel),
    cmd("status", "", "kernel, workers, sign-ins and version", Kernel),
    cmd("upgrade", "[check]", "update zenbot to the latest main and restart it", Kernel),
    cmd("restart", "", "restart zen on the installed version, back in this session", Screen),
    cmd("help", "", "keys and commands", Screen),
    cmd("exit", "", "quit zen", Screen),
    cmd("ask", "<prompt>", "run one task and print the answer", Line),
    cmd("sessions", "ls|show|restore", "list, show or restore sessions", Line),
    cmd("brain", "<action>", "records: get, list, put, schema, lint, index", Line),
    cmd("s1", "[check|models|replay|compare]", "System One's decisions and files", Line),
    cmd("login", "[claude|codex]", "sign in to the model engines", Line),
    cmd("mcp-pending", "", "MCP forms waiting for an answer", Line),
    cmd("mcp-respond", "<id>", "answer an MCP form", Line),
];

/// The command named `name`, if there is one.
pub fn find(name: &str) -> Option<&'static Command> {
    COMMANDS.iter().find(|c| c.name == name)
}

/// The commands a chat offers (`prefix` is `/` or `!`), one Markdown line each.
pub fn help(prefix: &str, screen: bool) -> String {
    COMMANDS
        .iter()
        .filter(|c| matches!(c.scope, Kernel | Session) || (screen && c.scope == Screen))
        .map(|c| format!("- `{prefix}{}{}{}`: {}", c.name, if c.args.is_empty() { "" } else { " " }, c.args, c.help))
        .collect::<Vec<_>>()
        .join("\n")
}

/// A parsed kernel or session command.
#[derive(Debug, PartialEq)]
pub enum Cmd {
    New { agent: Option<String>, title: Option<String> },
    Agents,
    AgentNew { name: String, description: Option<String> },
    AgentRm(String),
    Model(Option<String>),
    Effort(Option<String>),
    Rename(String),
    Tools(ToolsCmd),
    /// How the session ended (`done`, `partial`, `not-done`), if said; how well it went, 1 to 10, if said; and a note.
    Archive { outcome: Option<String>, rating: Option<u8>, note: Option<String> },
    Steer(String),
    Tasks,
    Jobs,
    JobRun(String),
    JobResume(String),
    JobPause(String),
    JobRm(String),
    JobRuns(Option<String>),
    Skills,
    Memory(String),
    Sleep,
    Mcp,
    McpLogin(String),
    Plugins,
    /// Install or upgrade from a marketplace name or a local path; `yes` approves its permissions.
    PluginAdd { target: String, yes: bool },
    PluginRm(String),
    Models,
    Suggestions,
    Status,
    Upgrade { check: bool },
}

/// What `tools` does: list this session's MCP servers and tools, switch some, or switch them all on.
#[derive(Debug, PartialEq)]
pub enum ToolsCmd {
    List,
    /// `server` or `server/tool` each.
    Switch { on: bool, targets: Vec<(String, Option<String>)> },
    Reset,
}

impl Cmd {
    /// Whether it acts on a session.
    pub fn needs_session(&self) -> bool {
        matches!(self, Cmd::Model(Some(_)) | Cmd::Effort(Some(_)) | Cmd::Rename(_) | Cmd::Tools(_) | Cmd::Archive { .. } | Cmd::Steer(_))
    }
}

/// The kernel or session command in `text` (without the client's prefix), or None when its first
/// word isn't one. `Some(Err(usage))` when the word is ours but the rest doesn't fit.
/// The first whitespace-delimited word of `s` and the rest after it (both trimmed at the front).
fn split_word(s: &str) -> (&str, &str) {
    let s = s.trim_start();
    match s.split_once(char::is_whitespace) {
        Some((w, r)) => (w, r.trim_start()),
        None => (s, ""),
    }
}

pub fn parse(text: &str) -> Option<Result<Cmd, String>> {
    let text = text.trim();
    let (word, rest) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
    let word = word.to_ascii_lowercase();
    let rest = rest.trim();
    let c = find(&word).filter(|c| matches!(c.scope, Kernel | Session))?;
    let words: Vec<&str> = rest.split_whitespace().collect();
    let usage = || Err(format!("usage: {} {}", c.name, c.args).trim_end().to_string());
    let one = |w: &[&str]| -> Option<String> { (w.len() == 1).then(|| w[0].to_string()) };
    let opt = |s: &str| (!s.is_empty()).then(|| s.to_string());
    Some(match word.as_str() {
        "new" => match rest.strip_prefix('@') {
            Some(r) => {
                let (agent, title) = r.split_once(char::is_whitespace).unwrap_or((r, ""));
                if agent.is_empty() {
                    return Some(usage());
                }
                Ok(Cmd::New { agent: Some(agent.to_ascii_lowercase()), title: opt(title.trim()) })
            }
            None => Ok(Cmd::New { agent: None, title: opt(rest) }),
        },
        "agents" => match words.first().map(|w| w.to_ascii_lowercase()).as_deref() {
            None | Some("list") if words.len() <= 1 => Ok(Cmd::Agents),
            Some("rm") if words.len() == 2 => Ok(Cmd::AgentRm(words[1].to_ascii_lowercase())),
            Some("new") if words.len() >= 2 => {
                let description = words[2..].join(" ");
                Ok(Cmd::AgentNew { name: words[1].to_ascii_lowercase(), description: opt(&description) })
            }
            _ => usage(),
        },
        "model" => match words.len() {
            0 | 1 => Ok(Cmd::Model(opt(rest))),
            _ => usage(),
        },
        "effort" => match words.len() {
            0 | 1 => Ok(Cmd::Effort(opt(rest))),
            _ => usage(),
        },
        "tools" => match words.as_slice() {
            [] | ["list"] => Ok(Cmd::Tools(ToolsCmd::List)),
            ["reset"] => Ok(Cmd::Tools(ToolsCmd::Reset)),
            [op @ ("on" | "off"), targets @ ..] if !targets.is_empty() => {
                let targets: Vec<(String, Option<String>)> = targets.iter().map(|t| match t.split_once('/') {
                    Some((s, tool)) => (s.to_string(), Some(tool.to_string())),
                    None => (t.to_string(), None),
                }).collect();
                if targets.iter().any(|(s, t)| s.is_empty() || t.as_deref() == Some("")) {
                    return Some(usage());
                }
                Ok(Cmd::Tools(ToolsCmd::Switch { on: *op == "on", targets }))
            }
            _ => usage(),
        },
        "rename" if !rest.is_empty() => Ok(Cmd::Rename(rest.to_string())),
        "archive" => {
            // [outcome] [rating] [note]: a bare whole number right after the outcome (or first) is the 1-10 rating.
            let (first, after) = split_word(rest);
            let (outcome, after) = match first.to_ascii_lowercase() {
                o if ["done", "partial", "not-done"].contains(&o.as_str()) => (Some(o), after),
                _ => (None, rest),
            };
            let (next, after_rating) = split_word(after);
            let (rating, after) = if !next.is_empty() && next.bytes().all(|b| b.is_ascii_digit()) {
                match next.parse::<u8>() {
                    Ok(n) if (1..=10).contains(&n) => (Some(n), after_rating),
                    _ => return Some(usage()),
                }
            } else {
                (None, after)
            };
            let note = Some(after.trim().to_string()).filter(|n| !n.is_empty());
            // A note needs an outcome or a rating before it; anything else is a wrong shape.
            if outcome.is_none() && rating.is_none() && note.is_some() {
                return Some(usage());
            }
            Ok(Cmd::Archive { outcome, rating, note })
        }
        "steer" if !rest.is_empty() => Ok(Cmd::Steer(rest.to_string())),
        "jobs" => match (words.first().map(|w| w.to_ascii_lowercase()).as_deref(), &words[words.len().min(1)..]) {
            (None | Some("list"), []) => Ok(Cmd::Jobs),
            (Some("run"), w) => one(w).map(Cmd::JobRun).map_or_else(usage, Ok),
            (Some("resume"), w) => one(w).map(Cmd::JobResume).map_or_else(usage, Ok),
            (Some("pause"), w) => one(w).map(Cmd::JobPause).map_or_else(usage, Ok),
            (Some("rm"), w) => one(w).map(Cmd::JobRm).map_or_else(usage, Ok),
            (Some("runs"), []) => Ok(Cmd::JobRuns(None)),
            (Some("runs"), w) => one(w).map(|n| Cmd::JobRuns(Some(n))).map_or_else(usage, Ok),
            _ => usage(),
        },
        "tasks" if rest.is_empty() => Ok(Cmd::Tasks),
        "skills" if rest.is_empty() => Ok(Cmd::Skills),
        "memory" => match words.as_slice() {
            [] => Ok(Cmd::Memory("short".into())),
            ["sleep"] => Ok(Cmd::Sleep),
            [t] if ["short", "long", "archived", "all"].contains(t) => Ok(Cmd::Memory(t.to_string())),
            _ => usage(),
        },
        "mcp" => match words.as_slice() {
            [] => Ok(Cmd::Mcp),
            ["login", server] => Ok(Cmd::McpLogin(server.to_string())),
            _ => usage(),
        },
        "plugins" => match words.as_slice() {
            [] | ["list"] => Ok(Cmd::Plugins),
            ["add", t] if !t.starts_with("--") => Ok(Cmd::PluginAdd { target: t.to_string(), yes: false }),
            ["add", t, "--yes"] | ["add", "--yes", t] if *t != "--yes" => Ok(Cmd::PluginAdd { target: t.to_string(), yes: true }),
            ["rm", n] => Ok(Cmd::PluginRm(n.to_ascii_lowercase())),
            _ => usage(),
        },
        "models" if rest.is_empty() => Ok(Cmd::Models),
        "suggestions" if rest.is_empty() => Ok(Cmd::Suggestions),
        "status" if rest.is_empty() => Ok(Cmd::Status),
        "upgrade" => match words.as_slice() {
            [] => Ok(Cmd::Upgrade { check: false }),
            ["check"] => Ok(Cmd::Upgrade { check: true }),
            _ => usage(),
        },
        _ => usage(),
    })
}

/// What a command answered: Markdown for a chat, and the kernel's JSON for scripts.
pub struct Reply {
    pub text: String,
    pub json: Value,
}

fn reply(text: impl Into<String>, json: Value) -> Reply {
    Reply { text: text.into(), json }
}

/// Run `cmd` against the kernel on `session` (a chat's open session, or the command line's `-s`).
/// `McpLogin` only starts the sign-in: the client asks for the address and finishes it
/// ([`login_instructions`], [`login_done`]).
pub async fn run(c: &Client, cmd: &Cmd, session: Option<&str>) -> Result<Reply> {
    let sid = || -> Result<String> {
        match session {
            Some(s) => Ok(s.to_string()),
            None => bail!("this command works on a session: open one, or give -s <id>"),
        }
    };
    Ok(match cmd {
        Cmd::New { agent, title } => {
            let s = c.post("/api/sessions", json!({ "title": title, "agent": agent })).await?;
            let who = s["agent"].as_str().filter(|a| *a != "zenbot").map(|a| format!(" with {a}")).unwrap_or_default();
            reply(format!("New session {}{who}.", short(s["id"].as_str().unwrap_or(""))), s)
        }
        Cmd::Agents => {
            let a = c.get("/api/agents").await?;
            reply(agents_list(&a), a)
        }
        Cmd::AgentRm(name) => {
            let r = c.delete(&format!("/api/agents/{}", enc(name))).await?;
            reply(format!("Removed agent `{name}`; its folder is kept in `{}`.", r["moved_to"].as_str().unwrap_or("")), r)
        }
        Cmd::AgentNew { name, description } => {
            let a = c.post("/api/agents", json!({ "name": name, "description": description })).await?;
            let text = format!(
                "Made agent `{name}` in `{}`: edit its `SOUL.md` (who it is) and `agent.toml` (what it may use), then start a session with `new @{name}`.",
                a["dir"].as_str().unwrap_or("")
            );
            reply(text, a)
        }
        Cmd::Model(None) | Cmd::Models => models(c).await?,
        Cmd::Model(Some(model)) => {
            let s = c.patch(&format!("/api/sessions/{}", enc(&sid()?)), json!({ "model": model })).await?;
            reply(format!("Model: `{}`.", s["model"].as_str().unwrap_or(model)), s)
        }
        Cmd::Effort(None) => {
            let id = sid()?;
            let s = c.get(&format!("/api/sessions/{}?last=0", enc(&id))).await?;
            let m = c.get("/api/models").await?;
            let model = s["model"].as_str().unwrap_or("");
            let info = m["models"].as_array().into_iter().flatten().find(|x| x["id"] == model).cloned().unwrap_or(Value::Null);
            reply(format!("`{model}`: effort {}{}", s["effort"].as_str().unwrap_or("default"), efforts(&info)), s)
        }
        Cmd::Effort(Some(level)) => {
            let s = c.patch(&format!("/api/sessions/{}", enc(&sid()?)), json!({ "effort": level })).await?;
            reply(format!("Thinking level: {}.", s["effort"].as_str().unwrap_or(level)), s)
        }
        Cmd::Tools(op) => tools(c, &sid()?, op).await?,
        Cmd::Rename(title) => {
            let s = c.patch(&format!("/api/sessions/{}", enc(&sid()?)), json!({ "title": title })).await?;
            reply(format!("Renamed: {title}."), s)
        }
        Cmd::Archive { outcome, rating, note } => {
            let id = sid()?;
            let s = c.patch(&format!("/api/sessions/{}", enc(&id)), json!({ "archived": true, "outcome": outcome, "rating": rating, "note": note })).await?;
            let stars = rating.map(|r| format!(", rated {r}/10")).unwrap_or_default();
            let text = match (outcome.as_deref(), s["continued_by"].as_str()) {
                (Some(o), Some(next)) => format!("Archived {} as {o}{stars}; continue in session {} (its handoff is offered as the first prompt).", short(&id), short(next)),
                (Some(o), None) => format!("Archived {} as {o}{stars}.", short(&id)),
                _ => format!("Archived {}{stars}.", short(&id)),
            };
            reply(text, s)
        }
        Cmd::Steer(text) => {
            use futures_util::SinkExt;
            let id = sid()?;
            let mut ws = c.connect(&id).await?;
            let prompt = json!({ "type": "prompt", "text": text, "mode": "steer" });
            ws.send(tokio_tungstenite::tungstenite::Message::text(prompt.to_string())).await?;
            let _ = ws.close(None).await;
            reply("Steering at the next tool boundary.", json!({ "ok": true }))
        }
        Cmd::Tasks => {
            let t = c.get("/api/tasks").await?;
            reply(tasks_list(&t), t)
        }
        Cmd::Jobs => {
            let r = c.get("/api/jobs").await?;
            let mut out: Vec<String> = r["jobs"].as_array().into_iter().flatten().map(job_line).collect();
            if out.is_empty() {
                out.push("No jobs.".into());
            }
            if r["scheduler"] == false {
                out.insert(0, "The scheduler is off in this kernel (ZEN_JOBS=0).".into());
            }
            reply(out.join("\n"), r)
        }
        Cmd::JobRun(name) => {
            let r = c.post(&format!("/api/jobs/{}/run", enc(name)), json!({})).await?;
            reply(format!("Started run {} of `{name}`: its report arrives when it ends (`jobs runs {name}`).", r["run"]), r)
        }
        Cmd::JobResume(name) => {
            let j = c.patch(&format!("/api/jobs/{}", enc(name)), json!({ "enabled": true })).await?;
            reply(job_line(&j), j)
        }
        Cmd::JobPause(name) => {
            let j = c.patch(&format!("/api/jobs/{}", enc(name)), json!({ "enabled": false })).await?;
            reply(job_line(&j), j)
        }
        Cmd::JobRm(name) => {
            let r = c.delete(&format!("/api/jobs/{}", enc(name))).await?;
            reply(format!("Removed `{name}`."), r)
        }
        Cmd::JobRuns(name) => {
            let q = name.as_deref().map(|n| format!("&job={}", enc(n))).unwrap_or_default();
            let r = c.get(&format!("/api/jobs/runs?limit=10{q}")).await?;
            let runs = r.as_array().cloned().unwrap_or_default();
            let text = if runs.is_empty() { "No runs yet.".into() } else { runs.iter().map(run_block).collect::<Vec<_>>().join("\n\n") };
            reply(text, r)
        }
        Cmd::Skills => {
            let s = c.get("/api/skills").await?;
            reply(skills_list(&s), s)
        }
        Cmd::Memory(tier) => {
            let m = c.get(&format!("/api/memory?tier={}", enc(tier))).await?;
            let mut out: Vec<String> = m["memories"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|x| {
                    let tier = if x["tier"] == "short" { String::new() } else { format!(", {}", x["tier"].as_str().unwrap_or("")) };
                    format!("- `{}` {} ({}{tier})", x["id"].as_str().unwrap_or(""), x["text"].as_str().unwrap_or(""), x["source"].as_str().unwrap_or(""))
                })
                .collect();
            if out.is_empty() {
                out.push("No memories.".into());
            }
            out.push(memory_line(&m));
            reply(out.join("\n"), m)
        }
        Cmd::Sleep => {
            let r = c.post("/api/memory/sleep", json!({})).await?;
            let mut text = sleep_counts(&r);
            if let Some(note) = r["note"].as_str() {
                text.push_str(&format!("\n{note}"));
            }
            reply(text, r)
        }
        Cmd::Mcp => {
            let r = c.get("/api/mcp").await?;
            reply(mcp_status(&r), r)
        }
        Cmd::McpLogin(server) => {
            let r = c.post("/api/mcp/login", json!({ "server": server })).await?;
            reply(login_instructions(&r), r)
        }
        Cmd::Suggestions => {
            let s = c.get("/api/suggestions").await?;
            let text = s["by_version"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|v| format!("- {}: {} accepted, {} edited, {} declined", v["prompt_version"].as_str().unwrap_or("?"), v["accepted"], v["edited"], v["declined"]))
                .collect::<Vec<_>>()
                .join("\n");
            reply(if text.is_empty() { "No suggestions yet.".to_string() } else { text }, s)
        }
        Cmd::Plugins => {
            let p = c.get("/api/plugins").await?;
            reply(plugins_list(&p), p)
        }
        Cmd::PluginAdd { target, yes } => {
            let body = install_body(target)?;
            let r = c.post("/api/plugins/install", body.clone()).await?;
            if r["needs_approval"] != true {
                reply(installed_line(&r), r)
            } else if *yes {
                let mut body = body;
                body["approve"] = json!(true);
                body["permissions"] = r["permissions"].clone();
                let p = c.post("/api/plugins/install", body).await?;
                reply(installed_line(&p), p)
            } else {
                reply(format!("{}
Approve with `plugins add {target} --yes`.", approval_text(&r)), r)
            }
        }
        Cmd::PluginRm(name) => {
            let r = c.delete(&format!("/api/plugins/{}", enc(name))).await?;
            reply(format!("Removed plugin `{name}`; its folder is kept in `{}` and its data stays.", r["moved_to"].as_str().unwrap_or("")), r)
        }
        Cmd::Status => {
            let h = c.health().await?;
            let m = c.get("/api/models").await.unwrap_or(Value::Null);
            let mut lines = vec![format!("kernel ok, database {}", if h["db"] == true { "ok" } else { "FAIL" })];
            for (name, ok) in h["workers"].as_object().into_iter().flatten() {
                lines.push(format!("worker {name}: {}", if *ok == true { "ok" } else { "FAIL" }));
            }
            for (name, ok) in m["authenticated"].as_object().into_iter().flatten().filter(|(n, _)| *n != "openrouter") {
                lines.push(format!("{name}: {}", if *ok == true { "signed in" } else { "NOT signed in" }));
            }
            lines.push(format!("version {}", h["commit"].as_str().filter(|c| !c.is_empty()).unwrap_or("unknown")));
            reply(lines.join("\n"), h)
        }
        Cmd::Upgrade { check: true } => {
            let v = c.get("/api/version?refresh=true").await?;
            reply(describe_update(&v), v)
        }
        Cmd::Upgrade { check: false } => {
            let r = c.post("/api/upgrade", json!({})).await?;
            reply("Upgrading: zenbot builds the new version and restarts once no session is working.", r)
        }
    })
}

/// The body of `POST /api/plugins/install` for what was typed: a marketplace name, or a path on
/// this machine (a `.tgz` or a folder), made absolute. A bare name is always the marketplace, even
/// when a file or folder of that name sits in the current directory (a plugin's own checkout, say):
/// a local install says so with a path (`./zenvault`).
pub fn install_body(target: &str) -> Result<Value> {
    let named = !target.is_empty() && target.len() <= 40 && target.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if named {
        return Ok(json!({ "name": target }));
    }
    let full = std::path::absolute(std::path::Path::new(target))?;
    Ok(json!({ "path": full }))
}

/// What a plugin asks for, to approve (`needs_approval` from `POST /api/plugins/install`).
pub fn approval_text(r: &Value) -> String {
    let perms: Vec<&str> = r["permissions"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    let what = if r["upgrade"] == true { "This upgrade of" } else { "Installing" };
    let list = if perms.is_empty() { "no permissions (its own folder and data only)".to_string() } else { perms.iter().map(|p| format!("`{p}` ({})", permission_meaning(p))).collect::<Vec<_>>().join(", ") };
    format!("{what} `{}` {} asks for: {list}.", r["name"].as_str().unwrap_or("?"), r["version"].as_str().unwrap_or(""))
}

/// What a plugin permission grants, in a few words.
pub fn permission_meaning(p: &str) -> String {
    match p {
        "files:read" => "read your vault".into(),
        "files:write" => "read and write your vault".into(),
        "network" => "the internet".into(),
        "ai" => "ask your model for completions".into(),
        _ => match p.strip_prefix("files:write:") {
            Some(sub) => format!("read your vault, write only {sub}/"),
            None => "unknown".into(),
        },
    }
}

fn installed_line(p: &Value) -> String {
    format!("Installed plugin `{}` {}.", p["name"].as_str().unwrap_or("?"), p["version"].as_str().unwrap_or(""))
}

/// The plugins as `GET /api/plugins` lists them.
pub fn plugins_list(p: &Value) -> String {
    let lines: Vec<String> = p["plugins"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|x| {
            let perms: Vec<&str> = x["permissions"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
            let slots: Vec<&str> = x["contributes"].as_object().map(|m| m.iter().filter(|(_, v)| v.as_array().is_some_and(|a| !a.is_empty())).map(|(k, _)| k.as_str()).collect()).unwrap_or_default();
            format!(
                "- `{}` {}{}: {} · permissions: {} · slots: {}",
                x["name"].as_str().unwrap_or("?"),
                x["version"].as_str().unwrap_or(""),
                if x["enabled"] == true { "" } else { " (disabled)" },
                x["description"].as_str().filter(|d| !d.is_empty()).unwrap_or("no description"),
                if perms.is_empty() { "none".into() } else { perms.join(", ") },
                if slots.is_empty() { "none".into() } else { slots.join(", ") },
            )
        })
        .collect();
    if lines.is_empty() { "No plugins (`plugins add <name>` installs one from the marketplace).".into() } else { lines.join("\n") }
}

/// Run an installed plugin command, after checking the same command list every client uses.
/// Positional argument names come from the manifest's <name> / [name] placeholders; the last
/// consumes the remaining words, matching the web shell.
pub async fn run_plugin(c: &Client, text: &str, session: Option<&str>) -> Result<Option<Reply>> {
    let (name, rest) = text.trim().split_once(char::is_whitespace).unwrap_or((text.trim(), ""));
    let plugins = c.get("/api/plugins").await?;
    let Some(cmd) = plugin_commands(&plugins).into_iter().find(|x| x["name"] == name) else { return Ok(None) };
    if rest.trim().is_empty() {
        if let Some(menu) = choices_menu(&cmd) {
            return Ok(Some(reply(menu, cmd)));
        }
    }
    let spec = cmd["args"].as_str().unwrap_or("");
    let names: Vec<&str> = spec.split(['<', '[']).skip(1)
        .filter_map(|s| s.split(['>', ']']).next())
        .map(|s| s.trim_end_matches("..."))
        .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')).collect();
    let words: Vec<&str> = rest.split_whitespace().collect();
    let mut args = json!({});
    for (i, name) in names.iter().enumerate() {
        let value = if i + 1 == names.len() { words.get(i..).unwrap_or_default().join(" ") } else { words.get(i).unwrap_or(&"").to_string() };
        if !value.is_empty() { args[*name] = json!(value); }
    }
    let result = c.post(&format!("/api/plugins/{}/call", enc(cmd["plugin"].as_str().unwrap_or(""))),
        json!({ "tool": cmd["tool"], "arguments": args, "session": session })).await?;
    let text = result["content"].as_array().into_iter().flatten().filter_map(|b| b["text"].as_str()).collect::<Vec<_>>().join("\n");
    Ok(Some(reply(text, result)))
}

/// What a plugin command with declared `choices` answers when run with no argument, instead of
/// calling its tool: the choices as a list (`value — description`, plus what a choice needs next),
/// a menu in text for clients with no picker. `None` when the command has no choices.
pub fn choices_menu(cmd: &Value) -> Option<String> {
    let choices = cmd["choices"].as_array().filter(|c| !c.is_empty())?;
    let name = cmd["name"].as_str().unwrap_or("?");
    let lines: Vec<String> = choices
        .iter()
        .map(|c| {
            let then = c["then"].as_str().map(|t| format!(" (then `{t}`)")).unwrap_or_default();
            format!("- `{}` — {}{then}", c["value"].as_str().unwrap_or("?"), c["description"].as_str().unwrap_or(""))
        })
        .collect();
    Some(format!("`{name}` takes one of:\n{}\nRun `{name} <choice>`.", lines.join("\n")))
}

/// The enabled plugins' slash commands (`contributes.commands`), as `zen --commands` lists them:
/// a plugin's command never hides a core one, and the first plugin (by name) to claim a name has it.
/// A command's declared `choices` ride along.
pub fn plugin_commands(p: &Value) -> Vec<Value> {
    let mut seen: Vec<String> = COMMANDS.iter().map(|c| c.name.to_string()).collect();
    let mut out = Vec::new();
    for x in p["plugins"].as_array().into_iter().flatten().filter(|x| x["enabled"] == true) {
        for c in x["contributes"]["commands"].as_array().into_iter().flatten() {
            let Some(name) = c["name"].as_str() else { continue };
            if seen.iter().any(|s| s == name) {
                continue;
            }
            seen.push(name.to_string());
            let description = c["description"].as_str().unwrap_or("");
            let mut entry = json!({
                "name": name, "args": c["args"].as_str().unwrap_or(""), "description": description, "help": description,
                "scope": "plugin", "plugin": x["name"], "tool": c["tool"],
            });
            if c["choices"].as_array().is_some_and(|a| !a.is_empty()) {
                entry["choices"] = c["choices"].clone();
            }
            out.push(entry);
        }
    }
    out
}

/// The agents as `GET /api/agents` lists them: what each is for and may use.
pub fn agents_list(a: &Value) -> String {
    a.as_array()
        .into_iter()
        .flatten()
        .map(|x| {
            let name = x["name"].as_str().unwrap_or("?");
            if let Some(e) = x["error"].as_str() {
                return format!("- `{name}`: BROKEN: {e}");
            }
            let tools: Vec<&str> = x["tools"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
            let mut bits = vec![if x["all_tools"] == true { "all tools".to_string() } else { format!("tools: {}", tools.join(", ")) }];
            match x["mcp"].as_array() {
                Some(m) if m.is_empty() => bits.push("no MCP".into()),
                Some(m) => bits.push(format!("MCP: {}", m.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", "))),
                None => {}
            }
            if let Some(m) = x["model"].as_str() {
                bits.push(format!("model `{m}`"));
            }
            let what = x["description"].as_str().filter(|d| !d.is_empty()).map(|d| format!(": {d}")).unwrap_or_default();
            format!("- `{name}`{what} ({})", bits.join("; "))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The models, each with its thinking levels.
async fn models(c: &Client) -> Result<Reply> {
    let m = c.get("/api/models").await?;
    let lines: Vec<String> = m["models"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|x| {
            let id = x["id"].as_str().unwrap_or("");
            let default = if Some(id) == m["default"].as_str() { " (default)" } else { "" };
            format!("- `{id}`{default}{}", efforts(x))
        })
        .collect();
    Ok(reply(lines.join("\n"), m))
}

/// The first 8 bytes of a session id (all of it if shorter, or if 8 bytes would split a
/// character).
pub fn short(id: &str) -> &str {
    id.get(..8).unwrap_or(id)
}

/// A model's thinking levels, for a list.
fn efforts(m: &Value) -> String {
    let levels: Vec<&str> = m["efforts"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    if levels.is_empty() {
        String::new()
    } else {
        format!(" ({})", levels.join(", "))
    }
}

/// One line summarizing a version check (`GET /api/version`).
pub fn describe_update(v: &Value) -> String {
    if let Some(e) = v["error"].as_str() {
        return format!("zenbot {} · could not check for updates: {e}", v["running"].as_str().unwrap_or("?"));
    }
    if v["available"] == true {
        format!(
            "zenbot update available: {} → {} ({} new commit{})",
            v["running"].as_str().unwrap_or("?"),
            v["latest"].as_str().unwrap_or("?"),
            v["behind"],
            if v["behind"] == 1 { "" } else { "s" }
        )
    } else {
        format!("zenbot {} is up to date", v["running"].as_str().unwrap_or("?"))
    }
}

/// MCP servers as `GET /api/mcp` lists them: tool counts, sign-in state and problems.
/// Run `tools`: the session's MCP selection (`GET`/`PUT /api/sessions/{id}/mcp`, mcp/selection.rs).
async fn tools(c: &Client, session: &str, op: &ToolsCmd) -> Result<Reply> {
    let path = format!("/api/sessions/{}/mcp", enc(session));
    Ok(match op {
        ToolsCmd::List => {
            let v = c.get(&path).await?;
            reply(tools_list(&v), v)
        }
        ToolsCmd::Reset => {
            let v = c.put(&path, json!({ "reset": true })).await?;
            reply(format!("Everything that is on in Settings is on again for this session.\n{}", tools_count(&v)), v)
        }
        ToolsCmd::Switch { on, targets } => {
            let (mut done, mut failed) = (Vec::new(), Vec::new());
            let mut last = Value::Null;
            for (server, tool) in targets {
                let name = match tool { Some(t) => format!("`{server}/{t}`"), None => format!("`{server}`") };
                match c.put(&path, json!({ "server": server, "tool": tool, "on": on })).await {
                    Ok(v) => { done.push(name); last = v; }
                    Err(e) => failed.push(format!("{name}: {e}")),
                }
            }
            let mut out = Vec::new();
            if !done.is_empty() {
                out.push(format!("{} {} for this session.", done.join(", "), if *on { "on" } else { "off" }));
            }
            out.extend(failed.iter().cloned());
            if !last.is_null() {
                out.push(tools_count(&last));
            }
            if done.is_empty() {
                bail!("{}", out.join("\n"));
            }
            reply(out.join("\n"), last)
        }
    })
}

fn tools_count(v: &Value) -> String {
    format!("MCP tools on for this session: {} of {}.", v["tools_on"], v["tools_total"])
}

/// The servers with their counts, and the tools that are off with the reason; the ones that are
/// on are counted, not listed (a connector can have a hundred).
pub fn tools_list(v: &Value) -> String {
    let servers = v["servers"].as_array().cloned().unwrap_or_default();
    if servers.is_empty() {
        return "No MCP servers for this session's agent (add them to ~/.zenbot/mcp.json).".into();
    }
    let mut out = vec![tools_count(v)];
    for s in &servers {
        let tools = s["tools"].as_array().cloned().unwrap_or_default();
        let name = s["name"].as_str().unwrap_or("?");
        let state = if s["on"] == false { "off (this session)".to_string() } else if let Some(e) = s["error"].as_str() { format!("not reachable: {e}") } else { format!("on · {} of {} tools", s["tools_on"], tools.len()) };
        out.push(format!("- `{name}`: {state}"));
        for t in &tools {
            let why = if t["global"] == false { "off in Settings" } else if t["on"] == false { "off (this session)" } else { continue };
            out.push(format!("  - `{name}/{}`: {why}", t["name"].as_str().unwrap_or("?")));
        }
    }
    out.push("`tools off|on <server>[/<tool>]` changes this session; `tools reset` turns everything on again.".into());
    out.join("\n")
}

pub fn mcp_status(r: &Value) -> String {
    let mut names: Vec<&String> = r["servers"].as_object().map(|m| m.keys().collect()).unwrap_or_default();
    names.sort();
    let mut out: Vec<String> = names
        .iter()
        .map(|n| {
            let login = r["login"][n.as_str()].as_str().map(|l| format!(" · {l}")).unwrap_or_default();
            format!("{n}: {} tools{login}", r["servers"][n.as_str()])
        })
        .collect();
    if out.is_empty() {
        out.push("No MCP servers (add them to ~/.zenbot/mcp.json).".into());
    }
    out.extend(r["problems"].as_array().into_iter().flatten().filter_map(Value::as_str).map(|p| format!("problem: {p}")));
    out.join("\n")
}

/// What to do with an MCP sign-in the kernel started (`POST /api/mcp/login`): the sign-in
/// server's host first (check it's the service you expect), then the link, then what to paste.
pub fn login_instructions(start: &Value) -> String {
    format!(
        "Sign-in at {host}\n\n{url}\n\nOpen the link in your browser and approve. Your browser then fails to load {redirect}: that's expected.\nCopy that page's whole address and paste it here.",
        host = start["auth_server"].as_str().unwrap_or("?"),
        url = start["authorize_url"].as_str().unwrap_or(""),
        redirect = start["redirect"].as_str().unwrap_or("127.0.0.1"),
    )
}

/// The kernel's answer to a finished sign-in.
pub fn login_done(done: &Value) -> String {
    let server = done["server"].as_str().unwrap_or("");
    if done["renews"] == true {
        format!("Signed in to `{server}`; zenbot renews the sign-in itself.")
    } else {
        format!("Signed in to `{server}`. The server gave no way to renew it: sign in again when it expires (mcp login {server}).")
    }
}

/// A UTC timestamp's date and minutes: "2026-10-13 09:30".
fn minute(v: &Value) -> String {
    v.as_str().map(|t| t.get(..16).unwrap_or(t).replace('T', " ")).unwrap_or_default()
}

/// One job as a list item: name, schedule, and when it runs next or why it's paused.
pub fn job_line(j: &Value) -> String {
    let state = if j["enabled"] == true {
        match j["next_run_at"].as_str() {
            Some(_) => format!("next {} UTC", minute(&j["next_run_at"])),
            None => "nothing ahead".into(),
        }
    } else {
        format!("paused: {}", j["paused_reason"].as_str().unwrap_or("paused"))
    };
    let last = j["last_status"].as_str().map(|s| format!("; last {s} {} UTC", minute(&j["last_run_at"]))).unwrap_or_default();
    // A script job's exact command.
    let command = j["command"].as_str().map(|c| format!("\n  `$ {c}`")).unwrap_or_default();
    format!(
        "- `{}` {} ({}): {state}{last}{command}",
        j["name"].as_str().unwrap_or(""),
        j["schedule"].as_str().unwrap_or(""),
        j["tz"].as_str().unwrap_or("")
    )
}

/// The first `max` characters of `s`.
fn cut(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_string(),
    }
}

/// One run: its header, then the start of its report or error.
fn run_block(x: &Value) -> String {
    let mut s = format!(
        "**{}** {} UTC: {} ({})",
        x["job"].as_str().unwrap_or(""),
        minute(&x["started_at"]),
        x["status"].as_str().unwrap_or(""),
        x["trigger"].as_str().unwrap_or("")
    );
    // A script job's run: the exact command it ran and how it exited.
    if let Some(c) = x["command"].as_str() {
        let exit = x["exit_code"].as_i64().map(|e| format!(" (exit {e})")).unwrap_or_default();
        s.push_str(&format!("\n`$ {}`{exit}", cut(c, 200)));
    }
    if let Some(body) = x["output"].as_str().or(x["error"].as_str()) {
        for line in body.lines().take(12) {
            s.push_str(&format!("\n> {line}"));
        }
    }
    s
}

/// What a sleep did, in one line.
pub fn sleep_counts(r: &Value) -> String {
    if let Some(e) = r["error"].as_str() {
        return format!("failed: {e}");
    }
    let n = |k: &str| r[k].as_i64().unwrap_or(0);
    let scorer = r["scorer"].as_str().map(|s| format!(" (judged by {s})")).unwrap_or_else(|| " (by recency: no System One model)".into());
    format!("{} entries: {} kept, {} archived, {} promoted{scorer}", n("entries"), n("kept"), n("dropped"), n("promoted"))
}

/// Short-term memory's size and the last sleep, from `/api/memory`.
pub fn memory_summary(m: &Value) -> Value {
    let list = m["memories"].as_array().cloned().unwrap_or_default();
    let chars: usize = list.iter().map(|x| x["text"].as_str().map_or(0, str::len) + 10).sum();
    json!({ "entries": list.len(), "chars": chars, "size": m["size"], "last_sleep": m["last_sleep"] })
}

pub fn memory_line(m: &Value) -> String {
    let s = memory_summary(m);
    let sleep = &s["last_sleep"];
    let last = if sleep.is_null() {
        "no sleep yet".to_string()
    } else {
        let when = sleep["ended_at"].as_str().or(sleep["started_at"].as_str()).unwrap_or("").get(..16).unwrap_or("").replace('T', " ");
        format!("last sleep {when} UTC: {}", sleep_counts(sleep))
    };
    format!("{} entries, {}/{} characters; {last}", s["entries"], s["chars"], s["size"])
}

/// The open tasks from `/api/tasks`, a short block per project: compact enough for a phone.
pub fn tasks_list(t: &Value) -> String {
    let mut out = Vec::new();
    for p in t["projects"].as_array().into_iter().flatten() {
        out.push(format!("**{}**", p["project"].as_str().unwrap_or("")));
        out.extend(p["tasks"].as_array().into_iter().flatten().map(task_line));
    }
    for e in t["problems"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        out.push(format!("could not read {e}"));
    }
    if out.is_empty() {
        return "No open tasks.".into();
    }
    let n = t["count"].as_u64().unwrap_or(0);
    out.insert(0, format!("{n} open task{} · {}", if n == 1 { "" } else { "s" }, t["today"].as_str().unwrap_or("")));
    out.join("\n")
}

/// One task: priority, text, dates (overdue in bold), goals and id.
pub fn task_line(x: &Value) -> String {
    let mark = match x["priority"].as_str() {
        Some("urgent") => "🔺 ",
        Some("important") => "⏫ ",
        Some("medium") => "🔼 ",
        Some("not_urgent") => "🔽 ",
        Some("parking_lot") => "⏬ ",
        _ => "",
    };
    let mut s = format!("- {mark}{}", x["text"].as_str().filter(|t| !t.is_empty()).unwrap_or("(no text)"));
    if let Some(due) = x["due"].as_str() {
        s.push_str(&if x["overdue"] == true { format!(" · **overdue {due}**") } else { format!(" · due {due}") });
    }
    if let Some(on) = x["scheduled"].as_str() {
        s.push_str(&format!(" · ⏳ {on}"));
    }
    let goals: Vec<&str> = x["goals"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    if !goals.is_empty() {
        s.push_str(&format!(" · → {}", goals.join(", ")));
    }
    // A task without a 🆔 has a synthetic id (`L:<path>:<line>`): nothing to show.
    if let Some(id) = x["id"].as_str().filter(|id| !id.starts_with("L:")) {
        s.push_str(&format!(" `{id}`"));
    }
    if let Some(state) = x["agent_state"].as_str() {
        s.push_str(&format!(" · 🤖 {}", agent_state(state)));
    }
    s
}

/// What the agent a task was handed to is doing, in words.
pub fn agent_state(state: &str) -> &'static str {
    match state {
        "running" => "working",
        "waiting" => "waiting on you",
        _ => "reported",
    }
}

/// Skills with how often each is used.
pub fn skills_list(s: &Value) -> String {
    let out: Vec<String> = s["skills"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|x| format!("- `{}`: {} loads", x["skill"].as_str().unwrap_or(""), x["loads"]))
        .collect();
    if out.is_empty() { "No skills.".into() } else { out.join("\n") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_ids_never_split_a_character() {
        assert_eq!(short("0123456789abcdef"), "01234567");
        assert_eq!(short("abc"), "abc");
        assert_eq!(short("ééééé"), "éééé");
        assert_eq!(short("1234567é"), "1234567é", "byte 8 is inside é: the whole id");
    }

    #[test]
    fn the_tools_list_counts_what_is_on_and_names_what_is_off_and_why() {
        let v = json!({ "tools_on": 3, "tools_total": 5, "servers": [
            { "name": "alpha", "on": true, "error": null, "tools_on": 2, "tools": [
                { "name": "echo", "global": true, "on": false }, { "name": "add", "global": true, "on": true },
                { "name": "slow", "global": false, "on": false }, { "name": "huge", "global": true, "on": true } ] },
            { "name": "beta", "on": false, "error": null, "tools_on": 0, "tools": [{ "name": "echo", "global": true, "on": true }] },
            { "name": "gamma", "on": true, "error": "still connecting", "tools_on": 0, "tools": [] } ] });
        let text = tools_list(&v);
        for line in ["MCP tools on for this session: 3 of 5.", "- `alpha`: on · 2 of 4 tools", "  - `alpha/echo`: off (this session)", "  - `alpha/slow`: off in Settings", "- `beta`: off (this session)", "- `gamma`: not reachable: still connecting"] {
            assert!(text.lines().any(|l| l == line), "{line}\n{text}");
        }
        assert!(!text.contains("alpha/add") && !text.contains("beta/echo"), "{text}");
    }

    #[test]
    fn parses_the_commands_and_leaves_anything_else_alone() {
        assert_eq!(parse("jobs"), Some(Ok(Cmd::Jobs)));
        assert_eq!(parse("JOBS list"), Some(Ok(Cmd::Jobs)));
        assert_eq!(parse("jobs run daily-readings"), Some(Ok(Cmd::JobRun("daily-readings".into()))));
        assert_eq!(parse("jobs  resume  daily-readings "), Some(Ok(Cmd::JobResume("daily-readings".into()))));
        assert_eq!(parse("jobs rm x"), Some(Ok(Cmd::JobRm("x".into()))));
        assert_eq!(parse("jobs runs"), Some(Ok(Cmd::JobRuns(None))));
        assert_eq!(parse("model"), Some(Ok(Cmd::Model(None))));
        assert_eq!(parse("model codex/gpt-6-sol"), Some(Ok(Cmd::Model(Some("codex/gpt-6-sol".into())))));
        let archive = |o: Option<&str>, rating: Option<u8>, note: Option<&str>| Some(Ok(Cmd::Archive { outcome: o.map(Into::into), rating, note: note.map(Into::into) }));
        assert_eq!(parse("archive"), archive(None, None, None));
        assert_eq!(parse("archive Partial tests still red"), archive(Some("partial"), None, Some("tests still red")));
        assert_eq!(parse("archive not-done"), archive(Some("not-done"), None, None));
        // A bare whole number from 1 to 10 right after the outcome is the rating.
        assert_eq!(parse("archive done 8"), archive(Some("done"), Some(8), None));
        assert_eq!(parse("archive done 10 shipped it"), archive(Some("done"), Some(10), Some("shipped it")));
        assert_eq!(parse("archive partial 3  tests  red"), archive(Some("partial"), Some(3), Some("tests  red")));
        assert_eq!(parse("archive not-done 1"), archive(Some("not-done"), Some(1), None));
        assert_eq!(parse("archive 7"), archive(None, Some(7), None), "a rating alone");
        assert_eq!(parse("archive done 5 files changed"), archive(Some("done"), Some(5), Some("files changed")), "the number right after the outcome is the rating");
        assert_eq!(parse("archive done tests 7 pass"), archive(Some("done"), None, Some("tests 7 pass")), "a number later is part of the note");
        assert_eq!(parse("archive done 7.5"), archive(Some("done"), None, Some("7.5")));
        let switch = |on: bool, t: &[(&str, Option<&str>)]| Some(Ok(Cmd::Tools(ToolsCmd::Switch { on, targets: t.iter().map(|(s, t)| (s.to_string(), t.map(String::from))).collect() })));
        assert_eq!(parse("tools"), Some(Ok(Cmd::Tools(ToolsCmd::List))));
        assert_eq!(parse("tools reset"), Some(Ok(Cmd::Tools(ToolsCmd::Reset))));
        assert_eq!(parse("tools off linear"), switch(false, &[("linear", None)]));
        assert_eq!(parse("TOOLS  on  linear/create_issue"), switch(true, &[("linear", Some("create_issue"))]));
        assert_eq!(parse("tools off a b/c d/e/f"), switch(false, &[("a", None), ("b", Some("c")), ("d", Some("e/f"))]));
        for bad in ["tools off", "tools on", "tools off /x", "tools off x/", "tools toggle x", "tools reset x"] {
            assert!(matches!(parse(bad), Some(Err(_))), "{bad}");
        }
        assert!(Cmd::Tools(ToolsCmd::List).needs_session());
        assert_eq!(parse("rename A new title"), Some(Ok(Cmd::Rename("A new title".into()))));
        assert_eq!(parse("steer stop, use the other file"), Some(Ok(Cmd::Steer("stop, use the other file".into()))));
        assert_eq!(parse("memory sleep"), Some(Ok(Cmd::Sleep)));
        assert_eq!(parse("mcp login linear"), Some(Ok(Cmd::McpLogin("linear".into()))));
        assert_eq!(parse("upgrade check"), Some(Ok(Cmd::Upgrade { check: true })));
        assert_eq!(parse("new"), Some(Ok(Cmd::New { agent: None, title: None })));
        assert_eq!(parse("new A title"), Some(Ok(Cmd::New { agent: None, title: Some("A title".into()) })));
        assert_eq!(parse("new @Garry Office hours"), Some(Ok(Cmd::New { agent: Some("garry".into()), title: Some("Office hours".into()) })));
        assert_eq!(parse("new @garry"), Some(Ok(Cmd::New { agent: Some("garry".into()), title: None })));
        assert!(matches!(parse("new @"), Some(Err(_))));
        assert_eq!(parse("agents"), Some(Ok(Cmd::Agents)));
        assert_eq!(parse("agents new garry Runs ideas through YC"), Some(Ok(Cmd::AgentNew { name: "garry".into(), description: Some("Runs ideas through YC".into()) })));
        assert_eq!(parse("agents new garry"), Some(Ok(Cmd::AgentNew { name: "garry".into(), description: None })));
        assert!(matches!(parse("agents new"), Some(Err(_))));
        assert_eq!(parse("agents rm Garry"), Some(Ok(Cmd::AgentRm("garry".into()))));
        assert!(matches!(parse("agents rm"), Some(Err(_))));
        assert_eq!(parse("tasks"), Some(Ok(Cmd::Tasks)));
        assert_eq!(parse("plugins"), Some(Ok(Cmd::Plugins)));
        assert_eq!(parse("plugins add zenread"), Some(Ok(Cmd::PluginAdd { target: "zenread".into(), yes: false })));
        assert_eq!(parse("plugins add ./x-0.1.0.tgz --yes"), Some(Ok(Cmd::PluginAdd { target: "./x-0.1.0.tgz".into(), yes: true })));
        assert_eq!(parse("plugins add --yes zenread"), Some(Ok(Cmd::PluginAdd { target: "zenread".into(), yes: true })));
        assert_eq!(parse("plugins rm Zenread"), Some(Ok(Cmd::PluginRm("zenread".into()))));
        assert!(matches!(parse("plugins add"), Some(Err(_))));
        assert!(matches!(parse("plugins add --yes"), Some(Err(_))));
        assert!(matches!(parse("plugins add a b"), Some(Err(_))));
        for gone in ["done accept", "queue", "approve 1", "deny", "trust add docs.rs", "policy"] {
            assert_eq!(parse(gone), None, "{gone} is gone");
        }
        assert_eq!(parse("board"), None, "a screen command is the web chat's own");
        assert_eq!(parse("hello"), None);
        assert_eq!(parse(""), None);
    }

    #[test]
    fn a_wrong_shape_is_usage_never_a_guess() {
        assert!(matches!(parse("jobs run"), Some(Err(u)) if u.starts_with("usage: jobs")));
        assert!(matches!(parse("jobs run a b"), Some(Err(_))));
        assert!(matches!(parse("archive maybe"), Some(Err(_))));
        assert!(matches!(parse("rename"), Some(Err(_))));
        assert!(matches!(parse("archive now"), Some(Err(_))));
        for bad in ["archive done 0", "archive done 11", "archive 99 note", "archive 0", "archive done 300", "archive a note without outcome"] {
            assert!(matches!(parse(bad), Some(Err(u)) if u.starts_with("usage: archive")), "{bad}");
        }
        assert!(matches!(parse("memory forever"), Some(Err(_))));
        assert!(matches!(parse("tasks all"), Some(Err(u)) if u == "usage: tasks"));
    }

    #[test]
    fn every_command_is_listed_once() {
        let mut names: Vec<&str> = COMMANDS.iter().map(|c| c.name).collect();
        names.sort();
        let n = names.len();
        names.dedup();
        assert_eq!(names.len(), n);
        assert!(help("!", false).contains("- `!jobs [run|resume|pause|rm <name> | runs [name]]`"));
        assert!(!help("!", false).contains("`!board`") && help("/", true).contains("`/board`"));
    }

    #[test]
    fn plugins_lines_and_commands() {
        let p = json!({ "plugins": [
            { "name": "hello", "version": "0.1.0", "description": "Hi.", "enabled": true, "permissions": ["ai"],
              "contributes": { "views": [{}], "games": [], "commands": [
                  { "name": "hello", "tool": "hello_greet", "args": "<name>", "description": "Say hello." },
                  { "name": "jobs", "tool": "hello_jobs" }] } },
            { "name": "off", "version": "1.0.0", "description": "", "enabled": false, "permissions": [],
              "contributes": { "commands": [{ "name": "off", "tool": "off_x" }] } },
            { "name": "two", "version": "1.0.0", "enabled": true, "contributes": { "commands": [{ "name": "hello", "tool": "two_hello" }] } }
        ], "defaults": {} });
        assert_eq!(plugins_list(&p).lines().next().unwrap(), "- `hello` 0.1.0: Hi. · permissions: ai · slots: commands, views");
        assert!(plugins_list(&p).contains("`off` 1.0.0 (disabled): no description · permissions: none"));
        let c = plugin_commands(&p);
        assert_eq!(c.len(), 1, "core names and later claims are left out, disabled plugins too: {c:?}");
        assert_eq!(c[0], json!({ "name": "hello", "args": "<name>", "description": "Say hello.", "help": "Say hello.", "scope": "plugin", "plugin": "hello", "tool": "hello_greet" }));
        // Declared choices ride along, and with no argument they are the answer, as a menu.
        let p = json!({ "plugins": [{ "name": "zenvault", "enabled": true, "contributes": { "commands": [
            { "name": "vault", "tool": "zenvault_run", "args": "<action> [rest]", "description": "The vault.", "choices": [
                { "value": "lint", "description": "Check the vault" },
                { "value": "find", "description": "Search it", "then": "<words>" }] },
            { "name": "empty", "tool": "zenvault_e", "choices": [] }] } }] });
        let c = plugin_commands(&p);
        assert_eq!(c[0]["choices"][1]["then"], "<words>");
        assert!(c[1].get("choices").is_none(), "no choices, no key: {:?}", c[1]);
        assert_eq!(
            choices_menu(&c[0]).unwrap(),
            "`vault` takes one of:\n- `lint` — Check the vault\n- `find` — Search it (then `<words>`)\nRun `vault <choice>`."
        );
        assert_eq!(choices_menu(&c[1]), None);
        let ask = json!({ "needs_approval": true, "name": "hello", "version": "0.2.0", "permissions": ["files:write:Reading", "network"], "upgrade": true });
        assert_eq!(approval_text(&ask), "This upgrade of `hello` 0.2.0 asks for: `files:write:Reading` (read your vault, write only Reading/), `network` (the internet).");
        assert_eq!(install_body("zenread").unwrap(), json!({ "name": "zenread" }));
        // A folder of the same name in the current directory (tests run in the crate: `src/`) doesn't
        // turn the name into a path; a path says so.
        assert!(std::path::Path::new("src").is_dir());
        assert_eq!(install_body("src").unwrap(), json!({ "name": "src" }));
        assert!(install_body("./zenread").unwrap()["path"].as_str().unwrap().ends_with("/zenread"));
        assert!(install_body("./hello-0.1.0.tgz").unwrap()["path"].as_str().unwrap().starts_with('/'));
    }

    #[test]
    fn the_agents_list() {
        let a = json!([
            { "name": "zenbot", "description": "", "all_tools": true, "tools": [], "mcp": null, "model": null },
            { "name": "garry", "description": "YC office hours", "all_tools": false, "tools": ["read", "search"], "mcp": [], "model": "claude/opus" },
            { "name": "broken", "error": "unknown tool(s) rm" },
        ]);
        assert_eq!(
            agents_list(&a),
            "- `zenbot` (all tools)\n- `garry`: YC office hours (tools: read, search; no MCP; model `claude/opus`)\n- `broken`: BROKEN: unknown tool(s) rm"
        );
    }

    #[test]
    fn lines_for_the_chat() {
        let j = json!({ "name": "daily-digest", "schedule": "0 8 * * *", "tz": "UTC", "enabled": false, "paused_reason": "paused by the owner" });
        assert_eq!(job_line(&j), "- `daily-digest` 0 8 * * * (UTC): paused: paused by the owner");
        let on = json!({ "name": "n", "schedule": "every 2h", "tz": "UTC", "enabled": true, "next_run_at": "2026-10-14T09:30:00Z", "last_status": "ok", "last_run_at": "2026-10-13T09:30:05Z" });
        assert_eq!(job_line(&on), "- `n` every 2h (UTC): next 2026-10-14 09:30 UTC; last ok 2026-10-13 09:30 UTC");
        assert_eq!(skills_list(&json!({ "skills": [{ "skill": "work/brief", "loads": 3 }] })), "- `work/brief`: 3 loads");
        let t = json!({ "today": "2026-10-28", "count": 2, "problems": [], "projects": [{ "project": "self", "tasks": [
            { "text": "Pay the bill", "priority": "urgent", "due": "2026-10-27", "overdue": true, "goals": [], "id": "s1" },
            { "text": "Plan", "priority": null, "due": null, "scheduled": "2026-10-30", "overdue": false, "goals": ["A calmer week"], "id": "L:Projects/self/tasks.md:4" }] }] });
        assert_eq!(tasks_list(&t), "2 open tasks · 2026-10-28\n**self**\n- 🔺 Pay the bill · **overdue 2026-10-27** `s1`\n- Plan · ⏳ 2026-10-30 · → A calmer week");
        assert_eq!(tasks_list(&json!({ "projects": [], "problems": [], "count": 0 })), "No open tasks.");
        let handed = json!({ "text": "Pay", "id": "s1", "agent": "zenbot", "session": "x", "agent_state": "waiting" });
        assert_eq!(task_line(&handed), "- Pay `s1` · 🤖 waiting on you");
        assert_eq!(task_line(&json!({ "text": "Bare", "id": "L:Projects/p/tasks.md:3" })), "- Bare");
        let r = json!({ "job": "n", "started_at": "2026-10-13T09:30:00Z", "status": "ok", "trigger": "manual", "output": "line 1\nline 2" });
        assert_eq!(run_block(&r), "**n** 2026-10-13 09:30 UTC: ok (manual)\n> line 1\n> line 2");
    }
}
