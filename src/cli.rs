//! One-shot CLI host. No app session, daemon, shell access, or saved credentials.
use super::{Access, ID, PROVIDERS, RunCtx, Search, Stats, execute, valid};
use std::{path::PathBuf, time::Duration};
use tokio::sync::{Mutex, mpsc, watch};

const HELP: &str = "Prism — inspect a project or explicitly allow file edits

  prism --model PROVIDER/MODEL --project DIRECTORY [--edit] [--] PROMPT
  prism --providers

Read-only by default. --edit permits file changes without further confirmation.
Project content may be sent to the selected provider. No shell commands.
Use - as the prompt to read from stdin. Maximum 12 model rounds and 10 minutes.";

fn context(args: &[String]) -> Result<RunCtx, String> {
    let (mut model, mut project, mut edit) = (None, None, false);
    let mut it = args.iter();
    let prompt = loop {
        match it.next().map(String::as_str) {
            Some("--edit") => edit = true,
            Some("--model") if model.is_none() => {
                model = Some(it.next().ok_or("Missing model")?.clone())
            }
            Some("--project") if project.is_none() => {
                project = Some(it.next().ok_or("Missing project")?)
            }
            Some("--") => break it.next().ok_or("Missing prompt")?.clone(),
            Some(s) if s == "-" || !s.starts_with('-') => break s.to_string(),
            _ => return Err(HELP.into()),
        }
    };
    if it.next().is_some() {
        return Err("Quote the prompt as one argument.".into());
    }
    let model = model.ok_or("--model is required")?;
    let (id, name) = model.split_once('/').ok_or("Use provider/model")?;
    let provider = PROVIDERS
        .iter()
        .find(|p| p.id == id)
        .ok_or("Unknown provider")?;
    if !valid(name) {
        return Err("Invalid model name.".into());
    }
    let cwd = PathBuf::from(project.ok_or("--project is required")?)
        .canonicalize()
        .map_err(|_| "Cannot open project")?;
    if !cwd.is_dir() || cwd.parent().is_none() {
        return Err("Choose a project directory below the volume root.".into());
    }
    let mut own = vec![(provider.models.to_owned(), name.to_owned(), false)];
    if !provider.key.is_empty() {
        let key = std::env::var(provider.key)
            .ok()
            .filter(|v| !v.trim().is_empty())
            .ok_or_else(|| format!("Set {} for this provider.", provider.key))?;
        own.push((provider.key.to_owned(), key, true));
    }
    let text = if prompt == "-" {
        std::io::read_to_string(std::io::stdin()).map_err(|_| "Cannot read stdin")?
    } else {
        prompt
    };
    if text.trim().is_empty() {
        return Err("Empty prompt".into());
    }
    let access = if edit {
        Access::AcceptEdits
    } else {
        Access::Plan
    };
    let search = Search {
        path: Some(Default::default()),
        instance: None,
    }
    .with_own(ID, own);
    Ok(RunCtx {
        thread_id: crate::util::new_id("prism-"),
        cwd,
        text,
        access,
        model: Some(model),
        fast_tier: None,
        effort: None,
        session: None,
        fork_session: false,
        attachments: vec![],
        read_dirs: vec![],
        linked_dirs: vec![],
        search,
        home: std::env::temp_dir().join(crate::util::new_id("prism-")),
        memory: Default::default(),
        tools: None,
        bot_desktop: None,
        thread_tools: None,
        servers: vec![],
        stop: watch::channel(false).1,
        steer: Mutex::new(mpsc::unbounded_channel().1),
        access_now: watch::channel(access).1,
        access_change: Mutex::new(mpsc::unbounded_channel().1),
        keep: None,
        warm: None,
        own_mcp_off: false,
    })
}

pub async fn run() -> Result<String, String> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.is_empty() || args == ["--help"] || args == ["-h"] {
        return Ok(HELP.into());
    }
    if args == ["--providers"] {
        return Ok(PROVIDERS
            .iter()
            .map(|p| {
                format!(
                    "{}\t{}\t{}",
                    p.id,
                    p.label,
                    if p.key.is_empty() { "local" } else { p.key }
                )
            })
            .collect::<Vec<_>>()
            .join("\n"));
    }
    let ctx = context(&args)?;
    let mut stats = Stats::default();
    tokio::time::timeout(Duration::from_secs(600), execute(&ctx, None, &mut stats))
        .await
        .map_err(|_| "Prism reached the 10 minute limit")??;
    Ok(stats.answer)
}
