//! zen — command-line interface to a running zenbot kernel (zend).
//! Designed for agents first: every command supports --json and exits non-zero on failure.

mod cli;
mod mcp_serve;
mod client;
mod print;
mod setup;
mod turn;

use std::io::IsTerminal;

use cli::*;
use client::{describe_update, dim, enc, short, Client, NewSession};
use zen_client::commands;
use print::*;
use setup::*;
use turn::ask;

use anyhow::Result;
use clap::Parser;
use serde_json::{json, Value};

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let cli = Cli::parse();
    if let Err(e) = run(cli).await {
        let message = format!("{e:#}");
        eprintln!("error: {}", for_stderr(&message));
        std::process::exit(1);
    }
}

async fn run(cli: Cli) -> Result<()> {
    if cli.commands {
        // Works without a kernel (the web app asks before any is reachable); with one, the enabled
        // plugins' commands follow the table's.
        let mut list = commands_json();
        if let Ok(c) = Client::new(&cli.url, cli.token.clone()) {
            if let Ok(Ok(p)) = tokio::time::timeout(std::time::Duration::from_secs(3), c.get("/api/plugins")).await {
                if let Some(l) = list["commands"].as_array_mut() {
                    l.extend(commands::plugin_commands(&p));
                }
            }
        }
        println!("{list}");
        return Ok(());
    }
    if let Some(Cmd::Login { which }) = &cli.cmd {
        return login(which.as_deref());
    }
    let c = Client::new(&cli.url, cli.token)?;
    let json = cli.json;
    let out = |v: &Value| emit(true, v, String::new);
    let Some(cmd) = cli.cmd else {
        if !std::io::stdin().is_terminal() {
            // Piped use without a command behaves like `zen ask`.
            return ask(&c, json, None, None, NewSession { model: cli.model, effort: cli.effort, agent: cli.agent }, false).await;
        }
        <Cli as clap::CommandFactory>::command().print_help()?;
        return Ok(());
    };
    match cmd {
        Cmd::Plugin(words) => {
            let r = commands::run_plugin(&c, &words.join(" "), None).await?.ok_or_else(|| anyhow::anyhow!("unknown plugin command"))?;
            emit(json, &r.json, || r.text);
        }
        Cmd::Ask { prompt, session, model, effort, agent, quiet } => ask(&c, json, prompt, session, NewSession { model, effort, agent }, quiet).await?,
        Cmd::Login { .. } => unreachable!(),
        Cmd::New { title, model, effort, agent } => {
            let s = c.post("/api/sessions", json!({ "model": model, "effort": effort, "title": title, "agent": agent })).await?;
            emit(json, &s, || s["id"].as_str().unwrap_or("").to_string());
        }
        Cmd::Model { model, session } => shared(&c, json, &format!("model {}", model.unwrap_or_default()), session.as_deref()).await?,
        Cmd::Effort { level, session } => shared(&c, json, &format!("effort {}", level.unwrap_or_default()), session.as_deref()).await?,
        Cmd::Tools { words, session } => shared(&c, json, &format!("tools {}", words.join(" ")), Some(&session)).await?,
        Cmd::Rename { title, session } => shared(&c, json, &format!("rename {}", title.join(" ")), Some(&session)).await?,
        Cmd::Archive { outcome, note, session } => shared(&c, json, &format!("archive {} {}", outcome.unwrap_or_default(), note.join(" ")), Some(&session)).await?,
        Cmd::Steer { message, session } => shared(&c, json, &format!("steer {}", message.join(" ")), Some(&session)).await?,
        Cmd::Skills => shared(&c, json, "skills", None).await?,
        Cmd::Tasks => shared(&c, json, "tasks", None).await?,
        Cmd::Agents { action, words } => shared(&c, json, &format!("agents {} {}", action.unwrap_or_default(), words.join(" ")), None).await?,
        Cmd::Plugins { words } => {
            let text = format!("plugins {}", words.join(" "));
            match commands::parse(&text) {
                // On a terminal, show what it asks for and ask; scripts give --yes.
                Some(Ok(commands::Cmd::PluginAdd { target, yes: false })) if !json && std::io::stdin().is_terminal() => {
                    let r = commands::run(&c, &commands::Cmd::PluginAdd { target: target.clone(), yes: false }, None).await?;
                    if r.json["needs_approval"] != true {
                        println!("{}", r.text);
                    } else {
                        println!("{}", commands::approval_text(&r.json));
                        eprint!("Approve? [y/N] ");
                        let mut answer = String::new();
                        std::io::stdin().read_line(&mut answer)?;
                        if !matches!(answer.trim(), "y" | "Y" | "yes") {
                            anyhow::bail!("not installed");
                        }
                        // Approve exactly the permissions displayed, not a second preview
                        // that might have changed while the owner was answering.
                        let mut body = commands::install_body(&target)?;
                        body["approve"] = serde_json::json!(true);
                        body["permissions"] = r.json["permissions"].clone();
                        let installed = c.post("/api/plugins/install", body).await?;
                        anyhow::ensure!(installed["needs_approval"] != true, "the plugin changed its permissions; run the install again to review them");
                        println!("Installed plugin `{}` {}.", installed["name"].as_str().unwrap_or("?"), installed["version"].as_str().unwrap_or(""));
                    }
                }
                _ => shared(&c, json, &text, None).await?,
            }
        }
        Cmd::Memory { what } => shared(&c, json, &format!("memory {}", what.unwrap_or_default()), None).await?,
        Cmd::Models => {
            let m = c.get("/api/models").await?;
            if json {
                out(&m);
            } else {
                for x in m["models"].as_array().into_iter().flatten() {
                    let id = x["id"].as_str().unwrap_or("");
                    let default = if Some(id) == m["default"].as_str() { "  (default)" } else { "" };
                    println!("{}{default}{}", for_stdout(id), dim(&effort_list(x)));
                }
            }
        }
        Cmd::Upgrade { what, check } => {
            anyhow::ensure!(what.as_deref().is_none_or(|w| w == "check"), "usage: zen upgrade [check]");
            if check || what.is_some() {
                let v = c.get("/api/version?refresh=true").await?;
                if json {
                    out(&v);
                } else {
                    println!("{}", for_stdout(&describe_update(&v)));
                    for x in v["commits"].as_array().into_iter().flatten() {
                        println!("  · {}", for_stdout(x.as_str().unwrap_or("")));
                    }
                }
            } else {
                let msg = client::upgrade(&c, |l| eprintln!("{}", dim(&l))).await?;
                emit(json, &json!({ "ok": true, "message": msg }), || msg.clone());
            }
        }
        Cmd::Status => {
            let health = c.health().await?;
            let models = c.get("/api/models").await?;
            let any_signed_in = engine_signed_in(&models);
            let version = c.get("/api/version").await.unwrap_or(Value::Null);
            let git_identity = git_identity();
            let engines = engines_state();
            let disk = root_disk();
            let memory = c.get("/api/memory").await.unwrap_or(Value::Null);
            let jobs = c.get("/api/jobs").await.unwrap_or(Value::Null);
            let s1 = c.get("/api/s1/check").await.unwrap_or(Value::Null);
            let status = json!({
                "s1": s1,
                "memory": memory_summary(&memory),
                "jobs": jobs,
                "engines": engines,
                "disk": disk,
                "git_identity": git_identity,
                "commit": health["commit"],
                "update": version,
                "url": c.url,
                "ok": health["ok"] == true && any_signed_in,
                "workers": health["workers"],
                "ignored_workers": health["ignored_workers"],
                "kernel": true,
                "database": health["db"],
                "worker": health["mind"],
                "signed_in": models["authenticated"],
                "default_model": models["default"],
                "scorer": models["scorer"],
            });
            if json {
                out(&status);
            } else {
                let mark = |b: bool| if b { "ok" } else { "FAIL" };
                println!("kernel    {}  ({})", mark(true), for_stdout(&c.url));
                println!("database  {}", mark(health["db"] == true));
                if let Some(line) = disk_line(&disk) {
                    println!("disk      {}", for_stdout(&line));
                }
                for (name, ok) in health["workers"].as_object().into_iter().flatten() {
                    println!("{:<9} {}", format!("worker:{}", for_stdout(name)), mark(*ok == true));
                }
                // Names in ZEN_WORKERS the kernel doesn't know (a retired worker): not a failure.
                for name in health["ignored_workers"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                    println!("{:<9} ignored: not a known worker (remove it from ZEN_WORKERS in ~/.zenbot/env)", format!("worker:{}", for_stdout(name)));
                }
                // OpenRouter serves System One; it's shown on the s1 line below.
                for (name, ok) in models["authenticated"].as_object().into_iter().flatten().filter(|(n, _)| *n != "openrouter") {
                    println!("{:<9} {}", for_stdout(name), if *ok == true { "signed in" } else { "NOT signed in" });
                }
                match engines_line(&engines) {
                    Some(line) => println!("engines   {}", for_stdout(&line)),
                    None => println!("engines   not checked yet (the `engines` job runs scripts/update-engines.sh daily)"),
                }
                println!("model     {}", for_stdout(models["default"].as_str().unwrap_or("")));
                if !memory.is_null() {
                    println!("memory    {}", for_stdout(&memory_line(&memory)));
                }
                if !jobs.is_null() {
                    println!("jobs      {}", for_stdout(&jobs_summary(&jobs)));
                }
                let s1_errors = s1["errors"].as_u64().unwrap_or(0);
                let s1_files = if s1_errors > 0 { format!("  ({s1_errors} problem(s) in the decision files: zen s1 check)") } else { String::new() };
                match models["scorer"].as_str() {
                    None => println!("s1        off (set ZEN_S1_MODEL or write ~/.zenbot/s1/models.toml){s1_files}"),
                    Some(_) if models["authenticated"]["openrouter"] != true => {
                        println!("s1        {}  (NO key: set OPENROUTER_API_KEY){s1_files}", for_stdout(models["scorer"].as_str().unwrap_or("")))
                    }
                    Some(s) => println!("s1        {}{s1_files}", for_stdout(s)),
                }
                match &git_identity {
                    Some(id) => println!("git       {}", for_stdout(id)),
                    None => println!("git       no identity: zen's commits get a placeholder author (git config --global user.name/user.email)"),
                }
                let commit = for_stdout(health["commit"].as_str().filter(|c| !c.is_empty()).unwrap_or("unknown"));
                match (version["available"].as_bool(), version["latest"].as_str()) {
                    (Some(true), Some(latest)) => println!(
                        "version   {commit}  (update available: {}, {} new commit{}; run `zen upgrade`)",
                        for_stdout(latest),
                        version["behind"],
                        if version["behind"] == 1 { "" } else { "s" }
                    ),
                    (Some(false), _) => println!("version   {commit}  (up to date)"),
                    _ => println!("version   {commit}"),
                }
            }
            if status["ok"] != true {
                std::process::exit(1);
            }
        }
        Cmd::S1 { cmd } => s1(&c, cmd, json).await?,
        Cmd::Mcp { args, agent, write } => match args.as_slice() {
            [verb] if verb == "serve" => {
                let mut options = Vec::new();
                if let Some(agent) = agent { options.extend(["--agent".into(), agent]); }
                if write { options.push("--write".into()); }
                mcp_serve::serve(&c, &options).await?;
            }
            _ if agent.is_some() || write => anyhow::bail!("--agent and --write require mcp serve"),
            [login, server] if login == "login" => {
                let r = c.post("/api/mcp/login", json!({ "server": server })).await?;
                println!("{}", commands::login_instructions(&r));
                eprint!("address> ");
                let mut pasted = String::new();
                std::io::stdin().read_line(&mut pasted)?;
                let done = c.post(&format!("/api/mcp/login/{}", enc(r["flow"].as_str().unwrap_or(""))), json!({ "callback": pasted.trim() })).await?;
                println!("{}", commands::login_done(&done));
            }
            _ => shared(&c, json, &format!("mcp {}", args.join(" ")), None).await?,
        },
        Cmd::McpPending => out(&c.get("/api/mcp/pending").await?),
        Cmd::McpRespond { id, action, data } => {
            let mut body = json!({"action": action});
            if let Some(data) = data { body["content"] = serde_json::from_str(&data)?; }
            out(&c.post(&format!("/api/mcp/pending/{}", enc(&id)), body).await?);
        }
        Cmd::Jobs { cmd: None } => {
            let r = c.get("/api/jobs").await?;
            if json {
                out(&r);
            } else {
                if r["scheduler"] == false {
                    println!("{}", dim("the scheduler is off in this kernel (ZEN_JOBS=0)"));
                }
                for j in r["jobs"].as_array().into_iter().flatten() {
                    println!("{}", for_stdout(&job_line(j)));
                }
            }
        }
        Cmd::Jobs { cmd: Some(cmd) } => match cmd {
            JobsCmd::Add { name, schedule, prompt, command, tz, context, skills, model, dir, report_file, post_to, agent, plugin } => {
                let body = json!({ "name": name, "schedule": schedule, "prompt": prompt, "command": command, "tz": tz, "context": context, "skills": skills, "model": model, "workspace": dir, "report_file": report_file, "post_to": post_to, "agent": agent, "plugin": plugin });
                let j = c.post("/api/jobs", body).await?;
                emit(json, &j, || job_line(&j));
            }
            JobsCmd::Set { name, schedule, prompt, command, tz, context, skills, model, report_file, post_to, plugin } => {
                let body = json!({ "schedule": schedule, "prompt": prompt, "command": command, "tz": tz, "context": context, "skills": skills, "model": model, "report_file": report_file, "post_to": post_to, "plugin": plugin });
                let j = c.patch(&format!("/api/jobs/{}", enc(&name)), body).await?;
                emit(json, &j, || job_line(&j));
            }
            JobsCmd::Pause { name } => shared(&c, json, &format!("jobs pause {name}"), None).await?,
            JobsCmd::Resume { name } => shared(&c, json, &format!("jobs resume {name}"), None).await?,
            JobsCmd::Rm { name } => shared(&c, json, &format!("jobs rm {name}"), None).await?,
            JobsCmd::Run { name } => shared(&c, json, &format!("jobs run {name}"), None).await?,
            JobsCmd::Runs { name, limit } => {
                let q = name.as_deref().map(|n| format!("&job={}", enc(n))).unwrap_or_default();
                let r = c.get(&format!("/api/jobs/runs?limit={limit}{q}")).await?;
                if json {
                    out(&r);
                } else {
                    for x in r.as_array().into_iter().flatten() {
                        let when = x["started_at"].as_str().map(|t| t.get(..16).unwrap_or(t).replace('T', " ")).unwrap_or_default();
                        let session = x["session"].as_str().map(|s| format!(", session {}", short(s))).unwrap_or_default();
                        println!("{} {}  {}", for_stdout(x["job"].as_str().unwrap_or("")), when, dim(&format!("{} ({}{session})", x["status"].as_str().unwrap_or(""), x["trigger"].as_str().unwrap_or(""))));
                        if let Some(body) = x["output"].as_str().or(x["error"].as_str()) {
                            for line in body.lines().take(12) {
                                println!("  {}", for_stdout(line));
                            }
                        }
                    }
                }
            }
        },
        Cmd::Suggestions => {
            let st = c.get("/api/suggestions").await?;
            if json {
                out(&st);
            } else {
                print_suggestions(&st);
            }
        }
        Cmd::Brain { action, id, args } => {
            let mut a: Value = match args.as_deref() {
                Some("-") => {
                    let mut s = String::new();
                    std::io::Read::read_to_string(&mut std::io::stdin(), &mut s)?;
                    serde_json::from_str(&s)?
                }
                Some(text) => serde_json::from_str(text)?,
                None => json!({}),
            };
            anyhow::ensure!(a.is_object(), "--args must be a JSON object");
            a["action"] = json!(action);
            if let Some(id) = id {
                a["id"] = json!(id);
            }
            out(&c.post("/api/brain", a).await?);
        }
        Cmd::Sessions(cmd) => match cmd {
            SessionsCmd::Ls { archived } => {
                let list = c.get(&format!("/api/sessions?archived={archived}")).await?;
                if json { out(&list) } else { print_sessions(&list) }
            }
            SessionsCmd::Show { id } => {
                let (_, s) = session_op(&c, &id, reqwest::Method::GET, None).await?;
                if json { out(&s) } else { print_messages(&s) }
            }
            SessionsCmd::Restore { id } => {
                let (id, s) = session_op(&c, &id, reqwest::Method::PATCH, Some(json!({ "archived": false }))).await?;
                emit(json, &s, || format!("restored {}", short(&id)));
            }
        },
    }
    Ok(())
}

/// Resolve a session id or unique prefix, then call `/api/sessions/<id>` with `method`.
async fn session_op(c: &Client, id: &str, method: reqwest::Method, body: Option<Value>) -> Result<(String, Value)> {
    let id = c.resolve(id).await?;
    let v = c.call(method, &format!("/api/sessions/{id}"), body).await?;
    Ok((id, v))
}

/// `zen s1 …`: System One's decisions, files, models, replay, compare and proposals.
async fn s1(c: &Client, cmd: Option<S1Cmd>, json: bool) -> anyhow::Result<()> {
    match cmd {
        None => {
            let v = c.get("/api/s1").await?;
            if json {
                emit(true, &v, String::new);
                return Ok(());
            }
            let files = &v["files"];
            match files["models"]["default"].as_str() {
                Some(d) => println!("System One: default model `{}` ({})", for_stdout(d), for_stdout(files["models"]["source"].as_str().unwrap_or(""))),
                None => println!("System One is off: set ZEN_S1_MODEL or write ~/.zenbot/s1/models.toml"),
            }
            for d in v["decisions"].as_array().into_iter().flatten() {
                let outcomes: Vec<String> = d["outcomes"].as_array().into_iter().flatten()
                    .map(|o| format!("{} {}", o["outcome"].as_str().unwrap_or("-"), o["count"])).collect();
                let latency = match (d["latency_ms"]["p50"].as_f64(), d["latency_ms"]["p95"].as_f64()) {
                    (Some(a), Some(b)) => format!("{a:.0}/{b:.0} ms"),
                    _ => "-".into(),
                };
                let labelled = d["labelled"].as_i64().unwrap_or(0);
                let right = if labelled > 0 { format!(", right {} of {labelled}", d["correct"]) } else { String::new() };
                println!("  {:<16} {:>5} calls  {}", for_stdout(d["decision"].as_str().unwrap_or("?")), d["calls"],
                    dim(&format!("{} unavailable, {} blocked, {latency}, ${:.4}{right}  {}", d["unavailable"], d["blocked"], d["cost_usd"].as_f64().unwrap_or(0.0), outcomes.join(", "))));
            }
            let errors = files["errors"].as_u64().unwrap_or(0);
            if errors > 0 {
                println!("{errors} problem(s) in the decision files: zen s1 check");
            }
        }
        Some(S1Cmd::Check) => {
            let v = c.get("/api/s1/check").await?;
            let errors = v["errors"].as_u64().unwrap_or(0);
            if json {
                emit(true, &v, String::new);
            } else {
                for p in v["problems"].as_array().into_iter().flatten() {
                    for d in p["diags"].as_array().into_iter().flatten() {
                        println!("{}:{}:{}  error  {}", for_stdout(p["path"].as_str().unwrap_or("")), d["line"], d["col"], for_stdout(d["message"].as_str().unwrap_or("")));
                    }
                }
                let files = v["files"].as_array().map(|a| a.len()).unwrap_or(0);
                let own = v["files"].as_array().into_iter().flatten().filter(|f| f["source"] != "built-in").count();
                println!("{files} decisions in force ({own} from your files), {errors} error(s)");
            }
            if errors > 0 {
                std::process::exit(1);
            }
        }
        Some(S1Cmd::Models) => {
            let v = c.get("/api/s1/models").await?;
            emit(json, &v, || {
                let mut s = format!("approved models ({}):", v["source"].as_str().unwrap_or(""));
                for (name, m) in v["list"].as_object().into_iter().flatten() {
                    let default = if v["default"].as_str() == Some(name) { "  (default)" } else { "" };
                    s.push_str(&format!("\n  {name:<12} {}{default}  {}", m["id"].as_str().unwrap_or(""), m["note"].as_str().unwrap_or("")));
                }
                s
            });
        }
        Some(S1Cmd::Replay { decision, file, last }) => {
            let file = match file {
                Some(p) => Some(std::fs::read_to_string(&p).map_err(|e| anyhow::anyhow!("reading {}: {e}", p.display()))?),
                None => None,
            };
            let v = c.post("/api/s1/replay", json!({ "decision": decision, "file": file, "last": last })).await?;
            emit(json, &v, || {
                let mut s = format!("{}: {} recorded decisions, {} would change ({} to the right outcome, {} away from it)",
                    v["decision"].as_str().unwrap_or(""), v["replayed"], v["changed"], v["now_right"], v["now_wrong"]);
                for e in v["examples"].as_array().into_iter().flatten() {
                    s.push_str(&format!("\n  #{}: {} -> {}", e["id"], e["was"].as_str().unwrap_or("-"), e["now"].as_str().unwrap_or("-")));
                }
                s
            });
        }
        Some(S1Cmd::Compare { decision, models, last }) => {
            let v = c.post("/api/s1/compare", json!({ "decision": decision, "models": models, "last": last })).await?;
            emit(json, &v, || {
                let mut s = format!("{}: {} recorded states", v["decision"].as_str().unwrap_or(""), v["states"]);
                for m in v["models"].as_array().into_iter().flatten() {
                    s.push_str(&format!("\n  {:<12} agrees {} of {}, right {} of {} labelled, {} ms, ${:.4}{}", m["model"].as_str().unwrap_or(""),
                        m["agree_with_decided"], m["asked"], m["right"], m["labelled"], m["mean_ms"], m["cost_usd"].as_f64().unwrap_or(0.0),
                        if m["failed"].as_u64().unwrap_or(0) > 0 { format!(", {} failed", m["failed"]) } else { String::new() }));
                }
                s
            });
        }
    }
    Ok(())
}

/// The shared table's chat commands (every scope but the command line's own), as JSON: the web
/// page's slash commands come from here, so no client keeps a copy.
fn commands_json() -> Value {
    let list: Vec<Value> = commands::COMMANDS
        .iter()
        .filter(|c| c.scope != commands::Scope::Line)
        .map(|c| {
            let scope = match c.scope {
                commands::Scope::Kernel => "kernel",
                commands::Scope::Session => "session",
                commands::Scope::Screen => "screen",
                commands::Scope::Line => "line",
            };
            json!({ "name": c.name, "args": c.args, "help": c.help, "scope": scope })
        })
        .collect();
    json!({ "commands": list })
}

/// A command from the shared table (`zen_client::commands`), run as every client runs it; `session`
/// is an id or a unique prefix.
async fn shared(c: &Client, json: bool, text: &str, session: Option<&str>) -> Result<()> {
    let cmd = match commands::parse(text) {
        Some(Ok(cmd)) => cmd,
        Some(Err(usage)) => anyhow::bail!("{}", usage.replacen("usage: ", "usage: zen ", 1)),
        None => anyhow::bail!("unknown command `{text}`"),
    };
    let session = match session {
        Some(s) => Some(c.resolve(s).await?),
        None => None,
    };
    let r = commands::run(c, &cmd, session.as_deref()).await?;
    emit(json, &r.json, || r.text.clone());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `zen --commands` lists the shared table's chat commands in its order, scope by scope.
    #[test]
    fn commands_json_is_the_chat_part_of_the_shared_table() {
        let v = commands_json();
        let list = v["commands"].as_array().unwrap();
        let names: Vec<&str> = list.iter().map(|c| c["name"].as_str().unwrap()).collect();
        let want: Vec<&str> = commands::COMMANDS.iter().filter(|c| c.scope != commands::Scope::Line).map(|c| c.name).collect();
        assert_eq!(names, want);
        assert!(list.iter().all(|c| ["kernel", "session", "screen"].contains(&c["scope"].as_str().unwrap())));
        assert!(!names.contains(&"ask"));
    }
}
