//! Prism uses the usual private prompt. The default answer stays in this run
//! and is referenced by name, never serialized into a provider conversation.
use super::*;
use crate::{secret, tools::prism::level};
use lumen_proto::{SecretDelivery, SecretPending};
use std::{collections::HashMap, path::Path, sync::Mutex};

#[derive(Default)]
pub(super) struct Private(Mutex<HashMap<String, String>>);

async fn allow_file(root: &Path, file: &str, sink: &RunSink) -> Result<(), String> {
    let path = Path::new(file);
    let leaf = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
    if !(leaf == ".env" || leaf.starts_with(".env."))
        || !file.bytes().all(|c| c.is_ascii_alphanumeric() || b"/_-.".contains(&c))
    {
        return Err("Choose a project .env or .env.* file.".into());
    }
    // Use the same ancestor, link and special-file checks as native edits.
    if crate::git::run(root, &["ls-files", "--error-unmatch", "--", file]).await.is_some() {
        return Err("Choose an untracked env file. Git already tracks that file.".into());
    }
    if !matches!(level(sink)?, Access::AcceptEdits | Access::Auto | Access::FullAccess) {
        return Err("Saving a secret requires edit access.".into());
    }
    work::checked_env_path(root, file)?;
    work::checked_path(root, ".gitignore")?;
    Ok(())
}

impl Private {
    pub fn value(&self, name: &str) -> Result<String, String> {
        self.0
            .lock()
            .unwrap()
            .get(name)
            .cloned()
            .ok_or_else(|| "No such secret in this run. Use request_secret first.".into())
    }

    pub async fn request(&self, ctx: &RunCtx, sink: &RunSink, args: &Value) -> Result<String, String> {
        let ask = secret::read_ask(args)?;
        if ask.purpose.is_none() {
            return Err("Describe why the secret is needed.".into());
        }
        let file = ask.delivery == SecretDelivery::EnvFile;
        if file {
            allow_file(&ctx.cwd, &ask.file, sink).await?;
        }
        let ignored = file && secret::ignored(&ctx.cwd, &ask.file).await;
        let pending = SecretPending {
            id: String::new(),
            thread_id: String::new(),
            at: 0,
            name: ask.name.clone(),
            purpose: ask.purpose.clone(),
            delivery: ask.delivery,
            file: file.then(|| ask.file.clone()),
            ignored,
        };
        if !file {
            self.0.lock().unwrap().remove(&ask.name);
        }
        let Some(value) = sink.secret(pending).await else {
            return Err("No secret provided. Respect the decision and continue without it.".into());
        };
        if ctx.is_stopped() {
            return Err("Stopped".into());
        }
        if value.contains('\0') {
            return Err("Unsupported secret format.".into());
        }
        if file {
            allow_file(&ctx.cwd, &ask.file, sink).await?;
            if value.contains(['\r', '\n']) {
                return Err("The env file requires a single-line value.".into());
            }
            secret::save(&ctx.cwd, &ask, &value, ignored)
                .await
                .map_err(|_| "Could not finish saving the secret. Check the env file and git ignore rules.")?;
            Ok(format!("Saved {} in {}. Never print the file.", ask.name, ask.file))
        } else {
            let note = format!(
                "Received {} privately for this run. Set Bash secret_env to the name {} to supply it as PRISM_SECRET for that command only. Never print it.",
                ask.name, ask.name
            );
            self.0.lock().unwrap().insert(ask.name, value);
            Ok(note)
        }
    }
}

// Filter before clipping, saving step output, collecting evidence or returning
// tool data to the provider. Include short values and JSON-escaped echoes.
pub(super) fn scrub(ctx: &RunCtx, sink: Option<&RunSink>, mut text: String) -> String {
    let values = sink
        .and_then(|s| {
            s.with(|_, st| st.threads.get(s.thread_id()).and_then(|t| t.run.as_ref()).map(|r| r.secrets.clone()))
        })
        .flatten()
        .unwrap_or_default();
    let server_values = ctx
        .servers
        .iter()
        .flat_map(|s| s.env.iter().chain(&s.headers))
        .filter(|(key, _, secret)| *secret || crate::agent_env::looks_secret(key))
        .map(|(_, v, _)| v.as_str());
    for value in values.iter().map(String::as_str).chain(server_values).filter(|s| !s.is_empty()) {
        // A server may echo just the token from an HTTP authorization header.
        let token = value.split_once(' ').and_then(|(scheme, token)| {
            (scheme.eq_ignore_ascii_case("bearer") || scheme.eq_ignore_ascii_case("basic")).then_some(token.trim())
        });
        for raw in [Some(value), token].into_iter().flatten().filter(|s| !s.is_empty()) {
            if text.contains(raw) {
                text = text.replace(raw, secret::HIDDEN);
            }
            if raw.contains(['\n', '\r', '\t', '\\', '"']) {
                let encoded = json!(raw).to_string();
                text = text.replace(&encoded[1..encoded.len() - 1], secret::HIDDEN);
            }
        }
    }
    text
}
