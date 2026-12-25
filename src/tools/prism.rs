//! On-demand access to the direct (non-gateway) servers selected by mcp_for_run.
//! Keep direct attachments distinct from gateway servers and Lumen's tool names.
use super::{
    gateway::{valid_tool, visible},
    lower,
    servers::{attached, given},
    upstream::Session,
};
use crate::{
    agents::RunCtx,
    run::{Ask, Asked, RunSink},
};
use lumen_proto::{Access, RequestTool};
use serde_json::{Value, json};
use std::time::Duration;

pub(crate) fn level(sink: &RunSink) -> Result<Access, String> {
    sink.with(|_, st| {
        let t = st.threads.get(sink.thread_id())?;
        let run = t.run.as_ref()?;
        let mut level = lower(t.rec.shell.access, run.agent_access);
        if let Some(hold) = &run.hold {
            level = lower(level, hold.level);
        }
        Some(level)
    })
    .flatten()
    .filter(|level| *level != Access::Unknown)
    .ok_or_else(|| "Run ended or access unavailable.".into())
}

pub(crate) async fn direct(ctx: &RunCtx, sink: &RunSink, list: bool, args: &Value) -> Result<String, String> {
    let config = ctx.servers.iter().find(|s| args["server"] == s.name).ok_or("Unknown server.")?;
    let name = args["tool"].as_str().unwrap_or("");
    let input = args.get("arguments").cloned().unwrap_or(json!({}));
    let access = level(sink)?;
    if !list {
        if !matches!(access, Access::AcceptEdits | Access::Auto | Access::FullAccess) {
            return Err("Plan can inspect MCP schemas only.".into());
        }
        if !valid_tool(name) || !input.is_object() {
            return Err("Expected an MCP tool name and argument object.".into());
        }
    }

    // Compare the run's configuration with the current server before starting
    // a process. Recheck the attachment, revision and access after every wait.
    let current = || {
        sink.with(|e, st| {
            let t = st.threads.get(sink.thread_id())?;
            let project = if st.bots.is_bot_thread(sink.thread_id()) { None } else { t.rec.shell.project_id.as_ref() };
            let s = st
                .tools
                .servers
                .iter()
                .find(|s| !s.gateway && s.name == config.name && attached(s, sink.thread_id(), project))?;
            Some((s.clone(), st.tools.gateway.revision(&s.id), e.agent_registry_standins_only))
        })
        .flatten()
        .ok_or("MCP server detached or run ended.")
    };
    let (server, revision, local) = current()?;
    let id = server.id.clone();
    let check = || -> Result<(), String> {
        let (now, rev, _) = current()?;
        if ctx.is_stopped() || now.id != id || rev != revision || level(sink)? != access {
            return Err("MCP attachment or access changed. Check the action before retrying.".into());
        }
        Ok(())
    };
    if !list && access != Access::FullAccess {
        let ask = Ask {
            tool: Some(RequestTool::Other),
            title: Some(format!("MCP · {} · {name}", config.name)),
            command: Some(input.to_string()),
            ..Default::default()
        };
        if !matches!(sink.request_gateway(ask).await, Asked::Allowed { .. }) {
            return Err("Permission denied.".into());
        }
    }
    let work = async {
        let fresh = tokio::task::spawn_blocking(move || given(server)).await.ok().flatten();
        if fresh.as_ref() != Some(config) {
            return Err("Server settings changed. Reconnect in a new request.".to_owned());
        }
        check()?;
        let mut session = Session::connect(config.clone(), &ctx.cwd, local).await?;
        check()?;
        let tools = session.tools().await?;
        check()?;
        let available = tools.iter().filter(|t| visible(t, "model") && t["name"].as_str().is_some_and(valid_tool));
        if list {
            let items = available
                .map(|t| json!({"name":t["name"],"description":t["description"],"inputSchema":t["inputSchema"]}))
                .collect::<Vec<_>>();
            return Ok(json!(items).to_string());
        }
        if !available.into_iter().any(|t| t["name"] == name) {
            return Err("Tool is not available to agents.".into());
        }
        let result = session.rpc("tools/call", json!({"name":name,"arguments":input})).await?;
        check()?;
        // Exclude UI metadata and embedded binary resources from the prompt.
        let text = result["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|b| b["type"] == "text")
            .filter_map(|b| b["text"].as_str())
            .collect::<Vec<_>>();
        let output = json!({"text":text,"structuredContent":result["structuredContent"]}).to_string();
        if result["isError"] == true { Err(format!("MCP tool reported an error. {output}")) } else { Ok(output) }
    };
    tokio::select! {
        _=ctx.stopped()=>Err("Stopped".into()),
        result=tokio::time::timeout(Duration::from_secs(60),work)=>result.map_err(|_|"MCP timed out. Check the action before retrying.")?,
    }
}
