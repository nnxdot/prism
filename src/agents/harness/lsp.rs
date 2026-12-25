//! Short-lived stdio language-server sessions for Semantic. The server runs
//! with project command permissions. Never accept workspace edits from it.
use super::*;
use crate::proc;
use reqwest::Url;
use std::{io, path::Path};
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};

fn language(ext: &str) -> Option<(&'static str, &'static str)> {
    Some(match ext {
        "rs" => ("rust-analyzer", "rust"),
        "go" => ("gopls", "go"),
        "cpp" | "cxx" | "cc" | "hpp" | "hh" | "hxx" | "h" | "C" => ("clangd", "cpp"),
        "c" => ("clangd", "c"),
        "java" => ("jdtls", "java"),
        "swift" => ("sourcekit-lsp", "swift"),
        _ => return None,
    })
}
struct Client {
    input: tokio::process::ChildStdin,
    output: BufReader<tokio::process::ChildStdout>,
    uri: String,
    root: String,
    diagnostics: Vec<Value>,
}
impl Client {
    async fn send(&mut self, v: Value) -> io::Result<()> {
        let body = v.to_string();
        self.input.write_all(format!("Content-Length: {}\r\n\r\n{body}", body.len()).as_bytes()).await?;
        self.input.flush().await
    }
    async fn receive(&mut self) -> io::Result<Value> {
        let mut header = Vec::new();
        while !header.ends_with(b"\r\n\r\n") {
            if header.len() >= 8192 {
                return Err(io::Error::other("invalid LSP header"));
            }
            header.push(self.output.read_u8().await?);
        }
        let len = String::from_utf8_lossy(&header)
            .lines()
            .find_map(|s| {
                let (k, v) = s.split_once(':')?;
                k.eq_ignore_ascii_case("content-length").then(|| v.trim().parse::<usize>().ok()).flatten()
            })
            .filter(|n| *n <= 8 * 1024 * 1024)
            .ok_or_else(|| io::Error::other("invalid LSP length"))?;
        let mut b = vec![0; len];
        self.output.read_exact(&mut b).await?;
        Ok(serde_json::from_slice(&b)?)
    }
    async fn request(&mut self, id: u32, method: &str, params: Value) -> io::Result<Value> {
        self.send(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})).await?;
        loop {
            let msg = self.receive().await?;
            if let Some(action) = msg["method"].as_str() {
                if action == "textDocument/publishDiagnostics" && msg["params"]["uri"] == self.uri {
                    self.diagnostics=msg["params"]["diagnostics"].as_array().into_iter().flatten().take(20)
                      .map(|d|json!({"line":d["range"]["start"]["line"].as_u64().unwrap_or(0)+1,"message":d["message"].as_str().unwrap_or("").chars().take(320).collect::<String>()})).collect();
                }
                if let Some(key) = msg.get("id") {
                    let result = match action {
                        "workspace/configuration" => {
                            json!(vec![Value::Null; msg["params"]["items"].as_array().map_or(0, Vec::len).min(256)])
                        }
                        "workspace/workspaceFolders" => json!([{"uri":self.root,"name":"project"}]),
                        "workspace/applyEdit" => json!({"applied":false}),
                        _ => Value::Null,
                    };
                    self.send(json!({"jsonrpc":"2.0","id":key,"result":result})).await?;
                }
            } else if msg["id"] == id {
                if id == 1 && msg.get("error").is_some() {
                    return Err(io::Error::other("server refused initialization"));
                }
                return Ok(msg["result"].clone());
            }
        }
    }
    async fn query(&mut self, lang: &str, source: &str, pos: Value, base: &Path) -> io::Result<String> {
        self.request(
            1,
            "initialize",
            json!({"processId":std::process::id(),"rootUri":self.root,
            "workspaceFolders":[{"uri":self.root,"name":"project"}],
            "capabilities":{"general":{"positionEncodings":["utf-16"]},"workspace":{"workspaceFolders":true},
            "textDocument":{"hover":{"contentFormat":["plaintext","markdown"]}}}}),
        )
        .await?;
        self.send(json!({"jsonrpc":"2.0","method":"initialized","params":{}})).await?;
        self.send(json!({"jsonrpc":"2.0","method":"textDocument/didOpen","params":{"textDocument":{"uri":self.uri,"languageId":lang,"version":1,"text":source}}})).await?;
        let mut args = json!({"textDocument":{"uri":self.uri},"position":pos});
        let mut defs = self.request(2, "textDocument/definition", args.clone()).await?;
        if defs.is_null() || defs.as_array().is_some_and(Vec::is_empty) {
            tokio::time::sleep(Duration::from_millis(650)).await;
            defs = self.request(3, "textDocument/definition", args.clone()).await?;
        }
        let hover = self.request(4, "textDocument/hover", args.clone()).await?;
        args["context"] = json!({"includeDeclaration":true});
        let refs = self.request(5, "textDocument/references", args).await?;
        let data = json!({"definitions":places(&defs,base),"references":places(&refs,base),
            "hover":hover["contents"].to_string().chars().take(1600).collect::<String>(),
            "diagnostics":self.diagnostics,"note":"Partial project index. Use References to cross-check missing results."});
        Ok(data.to_string())
    }
}
fn places(value: &Value, base: &Path) -> Vec<String> {
    value
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_else(|| std::slice::from_ref(value))
        .iter()
        .filter_map(|item| {
            let url = Url::parse(item.get("uri").or_else(|| item.get("targetUri"))?.as_str()?).ok()?;
            let path = url.to_file_path().ok()?;
            let rel = path.strip_prefix(base).ok()?.to_str()?;
            let pos = &item.get("range").or_else(|| item.get("targetSelectionRange"))?["start"];
            Some(format!(
                "{}:{}:{}",
                rel,
                pos["line"].as_u64()?.checked_add(1)?,
                pos["character"].as_u64()?.checked_add(1)?
            ))
        })
        .take(60)
        .collect()
}
pub(super) async fn lookup(
    ctx: &RunCtx,
    sink: Option<&RunSink>,
    path: &Path,
    source: &str,
    line: usize,
    units: usize,
) -> Result<String, String> {
    let (runtime, lang) = language(path.extension().and_then(|s| s.to_str()).unwrap_or(""))
        .ok_or("Use References for other languages.")?;
    let program = ctx.search.find(runtime).ok_or_else(|| format!("{runtime} unavailable. Use References."))?;
    let base = ctx.cwd.canonicalize().map_err(|_| "Project unavailable")?;
    let empty = || "Invalid workspace path".to_string();
    let uri = Url::from_file_path(path).map_err(|_| empty())?.to_string();
    let root = Url::from_directory_path(&base).map_err(|_| empty())?.to_string();
    let mut args = Vec::<String>::new();
    let workspace = std::env::temp_dir().join(crate::util::new_id("prism-jdt-"));
    if runtime == "jdtls" {
        args.extend(["-data".into(), workspace.to_string_lossy().into_owned()]);
    }
    if runtime == "clangd" {
        args.push("--background-index=false".into());
    }
    if ctx.access_now() != Access::FullAccess {
        let ask = Ask {
            tool: Some(RequestTool::Run),
            title: Some(format!("Analyze with {runtime} (may run project build tools)")),
            command: Some(format!("{} {}", program.display(), args.join(" "))),
            cwd: Some(base.display().to_string()),
            ..Default::default()
        };
        if !matches!(sink.ok_or("Approval unavailable")?.request(ask).await, Asked::Allowed { .. }) {
            return Err("Analysis denied.".into());
        }
    }
    if ctx.is_stopped() || matches!(ctx.access_now(), Access::Unknown | Access::Plan) {
        return Err("Analysis stopped.".into());
    }
    let remove = std::env::vars_os()
        .filter_map(|(k, _)| k.into_string().ok())
        .filter(|k| crate::agent_env::looks_secret(k) || k.starts_with("LUMEN_") || k == "PRISM_SECRET")
        .map(|k| (k, None))
        .collect::<Vec<_>>();
    let (mut child, tree) =
        proc::spawn(&program, &args, &base, &remove).map_err(|_| format!("Cannot start {runtime}"))?;
    let mut client = Client {
        input: child.stdin.take().unwrap(),
        output: BufReader::new(child.stdout.take().unwrap()),
        uri,
        root,
        diagnostics: vec![],
    };
    let mut stderr = child.stderr.take().unwrap();
    let drain = tokio::spawn(async move {
        let _ = tokio::io::copy(&mut stderr, &mut tokio::io::sink()).await;
    });
    let result = tokio::select! {
        _=ctx.stopped()=>Err("Analysis stopped.".into()),
        _=tokio::time::sleep(Duration::from_secs(45))=>Err(format!("{runtime} timed out. Use References.")),
        r=client.query(lang,source,json!({"line":line-1,"character":units}),&base)=>r.map_err(|_|format!("{runtime} failed. Check its installation or use References.")),
    };
    drop(client);
    proc::kill_tree(&mut child, &tree, Duration::from_millis(200)).await;
    drain.abort();
    if runtime == "jdtls" {
        let _ = tokio::fs::remove_dir_all(workspace).await;
    }
    result
}
