use super::*;
use std::path::PathBuf;
const HELP: &str = "Prism — inspect a project or explicitly allow file edits

  prism --model PROVIDER/MODEL --project DIRECTORY [--edit] [--] PROMPT
  prism --providers

Read-only by default. --edit permits file changes without further confirmation.
Project content may be sent to the selected provider. No shell commands.
Use - as the prompt to read from stdin. Maximum 12 model rounds and 10 minutes.";

fn context(args: &[String]) -> Result<Config, String> {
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
    let mut secret = String::new();
    if !provider.key.is_empty() {
        let key = std::env::var(provider.key)
            .ok()
            .filter(|v| !v.trim().is_empty())
            .ok_or_else(|| format!("Set {} for this provider.", provider.key))?;
        secret = key;
    }
    let text = if prompt == "-" {
        std::io::read_to_string(std::io::stdin()).map_err(|_| "Cannot read stdin")?
    } else {
        prompt
    };
    if text.trim().is_empty() {
        return Err("Empty prompt".into());
    }
    Ok(Config {
        provider,
        model: name.to_owned(),
        key: secret,
        cwd,
        text,
        edit,
    })
}

struct Config {
    provider: &'static Provider,
    model: String,
    key: String,
    cwd: PathBuf,
    text: String,
    edit: bool,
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
    tokio::time::timeout(Duration::from_secs(600), execute(ctx))
        .await
        .map_err(|_| "Prism reached the 10 minute limit")?
}

async fn execute(ctx: Config) -> Result<String, String> {
    let session = util::new_id("prism-");
    let req = wire::Request {
        p: ctx.provider,
        key: &ctx.key,
        model: &ctx.model,
        session: &session,
        long_task: true,
        effort: None,
    };
    let mut system = SYSTEM.replace("in Lumen.", "in the terminal.");
    system.push_str(CODING);
    if !ctx.edit {
        system.push_str("\nRead-only session. Do not claim to edit files.");
    }
    let mut messages = vec![json!({"role":"user","content":ctx.text})];
    let tools = project::definitions(ctx.edit);
    let files = project::Files::default();
    for round in 0..12 {
        let mut stream = wire::Stream::default();
        let available = if round == 11 { &[][..] } else { &tools[..] };
        req.send(&system, &messages, available, &mut stream, None, |_| {})
            .await?;
        if stream.calls.is_empty() {
            if stream.text.trim().is_empty() {
                return Err("Empty provider response".into());
            }
            return Ok(stream.text);
        }
        let (calls, args) = stream.finish_parsed()?;
        if calls.len() > 24 || round == 11 {
            return Err("Prism CLI tool limit reached.".into());
        }
        messages.push(stream.assistant(ctx.provider.id, &calls));
        for (call, args) in calls.iter().zip(args) {
            let name = call["function"]["name"]
                .as_str()
                .ok_or("Missing tool name")?;
            let mut content = files
                .run(&ctx.cwd, name, &args, ctx.edit)
                .unwrap_or_else(|err| format!("Tool failed: {err}"));
            util::cap_bytes(&mut content, 64000);
            if !ctx.key.is_empty() {
                content = content.replace(&ctx.key, "[redacted]");
            }
            messages.push(json!({"role":"tool","tool_call_id":call["id"],"content":content}));
        }
    }
    Err("Prism CLI request limit reached.".into())
}
