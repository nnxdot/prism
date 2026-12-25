//! Serve a single verified HTML snapshot. Keep it outside the engine's
//! process group so the ordinary Preview ownership check still applies.
use super::{RunCtx, work};
use crate::proc;
use std::{
    collections::HashMap,
    process::Stdio,
    sync::{Mutex, OnceLock},
    time::Duration,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

pub(super) async fn open(ctx: &RunCtx, tools: &work::Tools, file: &str) -> Result<(String, usize), String> {
    let root = ctx.cwd.canonicalize().map_err(|_| "Project unavailable")?;
    let path = work::checked_path(&root, file)?;
    if !path
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|s| s.eq_ignore_ascii_case("html") || s.eq_ignore_ascii_case("htm"))
    {
        return Err("Expected a standalone .html file".into());
    }
    let key = path.strip_prefix(&root).unwrap().to_string_lossy();
    let expected = tools
        .snapshots
        .lock()
        .unwrap()
        .get(key.as_ref())
        .copied()
        .ok_or("Use HTML saved by Write or Edit this run, or show_html for an existing page.")?;
    let html = tokio::task::spawn_blocking(move || work::text(&path)).await.map_err(|_| "Cannot load page")??;
    if html.len() > 2_000_000 || crate::remote::sha256(html.as_bytes()) != expected {
        return Err("Page changed or exceeds 2 MB. Inspect the saved file.".into());
    }
    let exe = std::env::current_exe().map_err(|_| "Preview helper unavailable")?;
    let mut child = proc::command(&exe)
        .arg("preview-html")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "Cannot start the Preview helper")?;
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut address = String::new();
    tokio::time::timeout(Duration::from_secs(8), async {
        input.write_u32(html.len() as u32).await?;
        input.write_all(html.as_bytes()).await?;
        output.read_line(&mut address).await
    })
    .await
    .map_err(|_| "Preview startup timed out")?
    .map_err(|_| "Preview helper failed")?;
    if !address.starts_with("http://127.0.0.1:") || ctx.is_stopped() {
        return Err("Preview unavailable".into());
    }
    crate::preview::agent_started(child.id(), &ctx.cwd);
    // One helper per thread. Closing stdin also stops it on engine exit.
    static PAGES: OnceLock<Mutex<HashMap<String, tokio::task::JoinHandle<()>>>> = OnceLock::new();
    let mut pages = PAGES.get_or_init(Default::default).lock().unwrap();
    pages.retain(|_, task| !task.is_finished());
    if let Some(task) = pages.remove(&ctx.thread_id) {
        task.abort();
    }
    if pages.len() >= 16 {
        return Err("Too many active preview pages. Use show_html for a reply card.".into());
    }
    pages.insert(
        ctx.thread_id.clone(),
        tokio::spawn(async move {
            let _ = tokio::time::timeout(Duration::from_secs(3600), child.wait()).await;
            drop(input);
        }),
    );
    Ok((address.trim().to_owned(), html.len()))
}
