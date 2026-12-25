use super::*;
use reqwest::Client;
use serde::ser::SerializeSeq;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::{borrow::Cow, collections::BTreeMap, sync::OnceLock};

pub(super) struct Request<'a> {
    pub p: &'a Provider,
    pub key: &'a str,
    pub model: &'a str,
    pub session: &'a str,
    pub long_task: bool,
    pub effort: Option<&'a str>,
}
#[derive(Default)]
pub(super) struct Stream {
    pub text: String,
    pub reason: String,
    reasoning_alias: String,
    details: Vec<Value>,
    detail_bytes: usize,
    // Keep the original order of signed thinking, public text and tool blocks.
    // Null entries mark tool positions. Arguments are validated separately.
    blocks: BTreeMap<u64, Value>,
    pub context_full: bool,
    pub calls: BTreeMap<u64, (String, String, String)>,
    signatures: BTreeMap<u64, String>,
    pub usage: Spent,
    billed: Spent,
    // A chat-completions prompt includes cache hits. A late usage chunk can
    // refine the breakdown, so keep the original total until the stream ends.
    prompt_total: Option<u64>,
    done: bool,
    pub interrupted: bool,
    pub limited: bool,
    pub unavailable: bool,
}
fn client(long_task: bool) -> Result<&'static Client, String> {
    static CLIENT: OnceLock<Result<Client, String>> = OnceLock::new();
    static TASK_CLIENT: OnceLock<Result<Client, String>> = OnceLock::new();
    // A reasoning model can take more than 90 seconds before its first byte.
    // Keep bot, naming and other utility requests on the shorter deadline.
    let pool = if long_task { &TASK_CLIENT } else { &CLIENT };
    pool.get_or_init(|| {
        lumen_tls::install_default();
        Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .connect_timeout(Duration::from_secs(12))
            .read_timeout(Duration::from_secs(if long_task { 180 } else { 90 }))
            .timeout(Duration::from_secs(if long_task { 900 } else { 300 }))
            .pool_idle_timeout(Duration::from_secs(120))
            .user_agent("LumenHarness/48")
            .build()
            .map_err(|_| "Unable to start the inference client.".to_owned())
    })
    .as_ref()
    .map_err(Clone::clone)
}
#[derive(Serialize)]
struct SystemMessage<'a> {
    role: &'static str,
    content: &'a str,
}

struct ChatMessages<'a> {
    system: &'a str,
    messages: &'a [Value],
}

impl Serialize for ChatMessages<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(Some(1 + self.messages.len()))?;
        seq.serialize_element(&SystemMessage { role: "system", content: self.system })?;
        for msg in self.messages {
            seq.serialize_element(msg)?;
        }
        seq.end()
    }
}

#[derive(Serialize)]
struct StreamOptions {
    include_usage: bool,
}

#[derive(Serialize)]
struct ChatBody<'a> {
    model: &'a str,
    stream: bool,
    messages: ChatMessages<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tools: Option<&'a [Value]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning_effort: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stream_options: Option<StreamOptions>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum AnthropicRole<'a> {
    Static(&'static str),
    Val(&'a Value),
}

impl AnthropicRole<'_> {
    fn is_user(&self) -> bool {
        match self {
            Self::Static(s) => *s == "user",
            Self::Val(v) => *v == "user",
        }
    }
}

#[derive(Serialize)]
struct AnthropicImageSource<'a> {
    #[serde(rename = "type")]
    ty: &'static str,
    media_type: &'a str,
    data: &'a str,
}

#[derive(Serialize)]
#[serde(untagged)]
enum AnthropicBlock<'a> {
    Text {
        #[serde(rename = "type")]
        ty: &'static str,
        text: &'a str,
    },
    Raw(&'a Value),
    Image {
        #[serde(rename = "type")]
        ty: &'static str,
        source: AnthropicImageSource<'a>,
    },
    ToolResult {
        #[serde(rename = "type")]
        ty: &'static str,
        tool_use_id: &'a Value,
        is_error: bool,
        content: &'a Value,
    },
    ToolUse {
        #[serde(rename = "type")]
        ty: &'static str,
        id: &'a Value,
        name: &'a Value,
        input: Value,
    },
}

#[derive(Serialize)]
struct AnthropicMessage<'a> {
    role: AnthropicRole<'a>,
    content: Vec<AnthropicBlock<'a>>,
}

#[derive(Serialize)]
struct AnthropicTool<'a> {
    name: &'a Value,
    description: &'a Value,
    input_schema: &'a Value,
}

#[derive(Serialize)]
struct AnthropicBody<'a> {
    model: &'a str,
    stream: bool,
    system: &'a str,
    messages: Vec<AnthropicMessage<'a>>,
    max_tokens: u32,
    cache_control: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    thinking: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    output_config: Option<Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tools: Vec<AnthropicTool<'a>>,
}

fn anthropic<'a>(
    messages: &'a [Value],
    tools: &'a [Value],
) -> Result<(Vec<AnthropicMessage<'a>>, Vec<AnthropicTool<'a>>), String> {
    let mut out: Vec<AnthropicMessage<'a>> = Vec::with_capacity(messages.len());
    for m in messages {
        if m["role"] == "tool" {
            let result = AnthropicBlock::ToolResult {
                ty: "tool_result",
                tool_use_id: &m["tool_call_id"],
                is_error: m["content"]
                    .as_str()
                    .is_some_and(|s| s.starts_with("Error: ") || s.starts_with("Skipped because ")),
                content: &m["content"],
            };
            if let Some(last) = out.last_mut().filter(|m| m.role.is_user()) {
                last.content.push(result);
            } else {
                out.push(AnthropicMessage { role: AnthropicRole::Static("user"), content: vec![result] });
            }
            continue;
        }
        let mut content = Vec::new();
        let ordered = m["prism_blocks"].as_array();
        if ordered.is_none()
            && let Some(s) = m["content"].as_str().filter(|s| !s.is_empty())
        {
            content.push(AnthropicBlock::Text { ty: "text", text: s });
        }
        if let Some(parts) = m["content"].as_array() {
            content.reserve(parts.len());
            for part in parts {
                if part["type"] == "text" {
                    content.push(AnthropicBlock::Raw(part));
                    continue;
                }
                let (mime, data) = part["image_url"]["url"]
                    .as_str()
                    .and_then(|s| s.strip_prefix("data:"))
                    .and_then(|s| s.split_once(";base64,"))
                    .ok_or("Invalid image")?;
                content.push(AnthropicBlock::Image {
                    ty: "image",
                    source: AnthropicImageSource { ty: "base64", media_type: mime, data },
                });
            }
        }
        for call in m["tool_calls"].as_array().into_iter().flatten() {
            let input: Value = serde_json::from_str(call["function"]["arguments"].as_str().unwrap_or("{}"))
                .map_err(|_| "Invalid arguments")?;
            content.push(AnthropicBlock::ToolUse {
                ty: "tool_use",
                id: &call["id"],
                name: &call["function"]["name"],
                input,
            });
        }
        if let Some(blocks) = ordered {
            let mut calls = content.into_iter();
            content = Vec::with_capacity(blocks.len());
            for block in blocks {
                content.push(if block.is_null() {
                    calls.next().ok_or("Missing tool block")?
                } else {
                    AnthropicBlock::Raw(block)
                });
            }
            if calls.next().is_some() {
                return Err("Extra tool block".into());
            }
        }
        out.push(AnthropicMessage { role: AnthropicRole::Val(&m["role"]), content });
    }
    let tools = tools
        .iter()
        .map(|t| {
            let f = &t["function"];
            AnthropicTool { name: &f["name"], description: &f["description"], input_schema: &f["parameters"] }
        })
        .collect();
    Ok((out, tools))
}

#[derive(Default)]
struct OptStr<'a>(Option<Cow<'a, str>>);

impl OptStr<'_> {
    fn as_deref(&self) -> Option<&str> {
        self.0.as_deref()
    }
}

impl<'de: 'a, 'a> Deserialize<'de> for OptStr<'a> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = Option<Cow<'de, str>>;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("optional string")
            }
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_borrowed_str<E>(self, v: &'de str) -> Result<Self::Value, E> {
                Ok(Some(Cow::Borrowed(v)))
            }
            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                Ok(Some(Cow::Owned(v.to_owned())))
            }
            fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                Ok(Some(Cow::Owned(v)))
            }
            fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
                Ok(None)
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                while map.next_entry::<serde::de::IgnoredAny, serde::de::IgnoredAny>()?.is_some() {}
                Ok(None)
            }
        }
        Ok(Self(d.deserialize_any(V)?))
    }
}

#[derive(Default)]
struct FirstChoice<'a>(Option<Choice<'a>>);

impl<'de: 'a, 'a> Deserialize<'de> for FirstChoice<'a> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V<'a>(std::marker::PhantomData<&'a ()>);
        impl<'de: 'a, 'a> serde::de::Visitor<'de> for V<'a> {
            type Value = FirstChoice<'a>;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("choices array")
            }
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(FirstChoice(None))
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let first = seq.next_element::<Option<Choice<'a>>>()?.flatten();
                while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
                Ok(FirstChoice(first))
            }
            fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                Ok(FirstChoice(None))
            }
            fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
                Ok(FirstChoice(None))
            }
            fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
                Ok(FirstChoice(None))
            }
            fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                Ok(FirstChoice(None))
            }
            fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
                Ok(FirstChoice(None))
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                while map.next_entry::<serde::de::IgnoredAny, serde::de::IgnoredAny>()?.is_some() {}
                Ok(FirstChoice(None))
            }
        }
        d.deserialize_any(V(std::marker::PhantomData))
    }
}

#[derive(Deserialize)]
struct Choice<'a> {
    #[serde(default, borrow, alias = "message")]
    delta: Option<Delta<'a>>,
    #[serde(default, borrow)]
    finish_reason: OptStr<'a>,
}

#[derive(Deserialize)]
struct Delta<'a> {
    #[serde(default, borrow)]
    stop_reason: OptStr<'a>,
    #[serde(default, borrow)]
    content: OptStr<'a>,
    #[serde(default, borrow)]
    text: OptStr<'a>,
    #[serde(default, borrow)]
    reasoning_content: OptStr<'a>,
    #[serde(default, borrow)]
    reasoning: OptStr<'a>,
    #[serde(default)]
    reasoning_details: Option<Vec<Value>>,
    #[serde(default, borrow)]
    refusal: OptStr<'a>,
    #[serde(default, borrow)]
    partial_json: OptStr<'a>,
    #[serde(default, borrow)]
    thinking: OptStr<'a>,
    #[serde(default, borrow)]
    signature: OptStr<'a>,
    #[serde(default, borrow)]
    tool_calls: Option<Vec<ToolCallDelta<'a>>>,
}

#[derive(Deserialize)]
struct ToolCallDelta<'a> {
    #[serde(default)]
    index: Option<u64>,
    #[serde(default, borrow)]
    id: OptStr<'a>,
    #[serde(default, borrow)]
    function: Option<FunctionDelta<'a>>,
    #[serde(default, borrow)]
    extra_content: Option<ExtraContent<'a>>,
}

#[derive(Deserialize)]
struct FunctionDelta<'a> {
    #[serde(default, borrow)]
    name: OptStr<'a>,
    #[serde(default)]
    arguments: Option<Value>,
}

#[derive(Deserialize)]
struct ExtraContent<'a> {
    #[serde(default, borrow)]
    google: Option<GoogleExtra<'a>>,
}

#[derive(Deserialize)]
struct GoogleExtra<'a> {
    #[serde(default, borrow)]
    thought_signature: OptStr<'a>,
}

#[derive(Deserialize)]
struct ContentBlock<'a> {
    #[serde(default, borrow)]
    thinking: OptStr<'a>,
    #[serde(default, borrow)]
    signature: OptStr<'a>,
    #[serde(default, borrow)]
    data: OptStr<'a>,
    #[serde(default, borrow)]
    text: OptStr<'a>,
    #[serde(default)]
    input: Option<Value>,
    #[serde(default, rename = "type", borrow)]
    ty: OptStr<'a>,
    #[serde(default, borrow)]
    id: OptStr<'a>,
    #[serde(default, borrow)]
    name: OptStr<'a>,
}

#[derive(Deserialize)]
struct StreamEvent<'a> {
    #[serde(default)]
    error: Option<Value>,
    #[serde(default, rename = "type", borrow)]
    ty: OptStr<'a>,
    #[serde(default, borrow)]
    choices: FirstChoice<'a>,
    #[serde(default, borrow)]
    delta: Option<Delta<'a>>,
    #[serde(default)]
    usage: Option<Value>,
    #[serde(default)]
    message: Option<Value>,
    #[serde(default)]
    index: Option<u64>,
    #[serde(default, borrow)]
    content_block: Option<ContentBlock<'a>>,
}

// Only public status crosses the UI boundary during non-text deltas. No
// reasoning, partial tool payload, paths or unvalidated tool names are shown.
struct Activity<'a> {
    sink: Option<&'a RunSink>,
    step: Option<lumen_proto::Step>,
    sent: Instant,
}
impl Activity<'_> {
    fn update(&mut self, stream: &Stream) {
        let Some(sink) = self.sink else { return };
        if self.sent.elapsed() < Duration::from_millis(300) {
            return;
        }
        let label = if let Some((_, name, args)) = stream.calls.values().next_back() {
            let operation = match name.as_str() {
                "Write" => "Preparing file",
                "Edit" => "Preparing edit",
                "Bash" | "Verify" => "Preparing command",
                "show_html" | "PreviewHTML" => "Preparing preview",
                _ => "Preparing tool call",
            };
            if args.is_empty() { operation.to_owned() } else { format!("{operation} · {} bytes", args.len()) }
        } else if stream.text.is_empty() && !stream.done {
            // A provider can spend minutes streaming private deltas before the
            // first public word. Report activity without exposing any text.
            let bytes = stream.reason.len().max(stream.reasoning_alias.len()).max(stream.detail_bytes);
            if bytes == 0 { "Thinking".to_string() } else { format!("Thinking · {bytes} bytes received") }
        } else {
            return;
        };
        let step = self.step.get_or_insert_with(|| {
            lumen_proto::Step::new(sink.step_id(), lumen_proto::StepKind::Think, crate::util::now_ms())
        });
        step.title = Some(label);
        sink.step(step.clone());
        self.sent = Instant::now();
    }
    fn close(&mut self, state: StepState) {
        if let (Some(sink), Some(mut step)) = (self.sink, self.step.take()) {
            step.state = state;
            step.title = None;
            step.ms = Some(crate::util::now_ms() - step.started_at);
            sink.step(step);
        }
    }
}
impl Drop for Activity<'_> {
    fn drop(&mut self) {
        self.close(StepState::Stopped);
    }
}

impl Request<'_> {
    pub(super) fn build_body(&self, system: &str, messages: &[Value], tools: &[Value]) -> Result<Vec<u8>, String> {
        if self.p.id == "anthropic" {
            let (msgs, defs) = anthropic(messages, tools)?;
            let body = AnthropicBody {
                model: self.model,
                stream: true,
                system,
                messages: msgs,
                max_tokens: match self.model {
                    "claude-sonnet-4-6" | "claude-opus-4-6" | "claude-sonnet-4-5" | "claude-haiku-4-5"
                    | "claude-opus-4-5"
                        if self.long_task =>
                    {
                        64000
                    }
                    _ => 8192,
                },
                cache_control: json!({"type":"ephemeral"}),
                thinking: self.effort.map(|_| json!({"type":"adaptive"})),
                output_config: self.effort.map(|e| json!({"effort":e})),
                tools: defs,
            };
            serde_json::to_vec(&body).map_err(|_| "Failed to encode request.".to_owned())
        } else {
            let body = ChatBody {
                model: self.model,
                stream: true,
                messages: ChatMessages { system, messages },
                tools: (!tools.is_empty()).then_some(tools),
                reasoning_effort: self.effort,
                stream_options: (!matches!(self.p.id, "ollama" | "studio" | "gemini"))
                    .then_some(StreamOptions { include_usage: true }),
            };
            serde_json::to_vec(&body).map_err(|_| "Failed to encode request.".to_owned())
        }
    }
    async fn response(&self, body: Vec<u8>, stream: &mut Stream) -> Result<reqwest::Response, String> {
        // reqwest shares an in-memory body across retries. Never duplicate an
        // entire attachment or transcript for the usual one-request case.
        let request = client(self.long_task)?.post(self.p.url).header("content-type", "application/json").body(body);
        for attempt in 0..3 {
            let mut req = request.try_clone().ok_or("Could not prepare provider request.")?;
            if self.p.id == "anthropic" {
                req = req.header("x-api-key", self.key).header("anthropic-version", "2023-06-01")
            } else if !self.key.is_empty() {
                req = req.bearer_auth(self.key)
            }
            if matches!(self.p.id, "go" | "zen") {
                req = req.header("x-opencode-session", self.session)
            }
            let reply = req.send().await;
            if let Ok(r) = reply {
                let status = r.status().as_u16();
                if status == 200 {
                    return Ok(r);
                }
                if !matches!(status, 502..=504) || attempt == 2 {
                    stream.unavailable = matches!(status, 429 | 500 | 502..=504 | 529);
                    if matches!(status, 400 | 413 | 422) {
                        // Classify only. Provider messages can echo prompts, keys or private inputs.
                        let mut response = r;
                        let mut buf = Vec::new();
                        while let Ok(Some(chunk)) = response.chunk().await {
                            if buf.len() + chunk.len() > 32768 {
                                break;
                            }
                            buf.extend_from_slice(&chunk);
                        }
                        if let Ok(v) = serde_json::from_slice::<Value>(&buf)
                            && context_error(&v["error"])
                        {
                            stream.context_full = true;
                            return Err(CONTEXT_ERROR.into());
                        }
                    }
                    let detail = match status {
                        401 => "Check the API key.",
                        403 => "Check model access, billing and region settings.",
                        413 => "Request too large. Reduce attachments or conversation context.",
                        529 => "Provider overloaded. Try again shortly.",
                        429 => "Usage limit reached. Wait or choose another model.",
                        400 | 404 | 422 => "Check the model ID and its tool, image and context support.",
                        _ => "No response was accepted.",
                    };
                    return Err(format!("{} · HTTP {status}. {detail}", self.p.label));
                }
            } else if attempt == 2 || !reply.unwrap_err().is_connect() {
                stream.unavailable = true;
                return Err(format!("{} connection failed or timed out.", self.p.label));
            }
            tokio::time::sleep(Duration::from_millis(250 << attempt)).await;
        }
        unreachable!()
    }
    pub async fn send(
        &self,
        system: &str,
        messages: &[Value],
        tools: &[Value],
        stream: &mut Stream,
        sink: Option<&RunSink>,
        mut emit: impl FnMut(&str),
    ) -> Result<(), String> {
        let body = self.build_body(system, messages, tools)?;
        let mut activity = Activity { sink, step: None, sent: Instant::now() };
        let mut response = self.response(body, stream).await?;
        let mut buf = Vec::with_capacity(4096);
        // Bound one unfinished event and decoded state. A long sequence
        // of small deltas can transfer much more SSE framing than content.
        const EVENT_BYTES: usize = 12 * 1024 * 1024;
        // Some compatible servers ignore stream=true. Preserve normal
        // validation and stop reasons even for a complete JSON envelope.
        let json = response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.split(';').next().unwrap_or("").trim().eq_ignore_ascii_case("application/json"));
        'response: while let Some(chunk) = response.chunk().await.map_err(|_| {
            stream.interrupted = true;
            "Provider stream interrupted. Check progress before retrying."
        })? {
            // Scan each byte once even when a large argument arrives in
            // thousands of fragments. Keep only the current line.
            for piece in chunk.split_inclusive(|b| *b == b'\n') {
                if buf.len() + piece.len() > EVENT_BYTES {
                    stream.limited = true;
                    return Err("One provider event exceeded 12 MiB. The incomplete batch did not run.".into());
                }
                buf.extend_from_slice(piece);
                if json || !piece.ends_with(b"\n") {
                    continue;
                }
                if let Some(data) = buf.strip_prefix(b"data:") {
                    let raw = std::str::from_utf8(data).map_err(|_| "Invalid stream encoding.")?.trim();
                    if raw == "[DONE]" {
                        break 'response;
                    }
                    if !raw.is_empty() {
                        if stream.event_str(raw, &mut |delta| {
                            activity.close(StepState::Ok);
                            emit(delta);
                        })? {
                            break 'response;
                        }
                        activity.update(stream);
                    }
                }
                buf.clear();
            }
        }
        if !buf.is_empty() && !stream.done {
            let data = if json { Some(buf.as_slice()) } else { buf.strip_prefix(b"data:") };
            if let Some(data) = data {
                let raw = std::str::from_utf8(data).map_err(|_| "Invalid provider encoding.")?.trim();
                if !raw.is_empty() && raw != "[DONE]" {
                    stream.event_str(raw, &mut emit)?;
                }
            }
        }
        if !stream.done {
            stream.interrupted = true;
            return Err("Incomplete response. No unfinished tool call was executed.".into());
        }
        activity.close(StepState::Ok);
        Ok(())
    }
}
const CONTEXT_ERROR: &str = "This request exceeds the model’s context window. Shorten the task history or attachments.";
fn context_error(error: &Value) -> bool {
    let text = error["message"].as_str().unwrap_or_default().to_ascii_lowercase();
    error["code"] == "context_length_exceeded"
        || error["type"] == "context_length_exceeded"
        || ["maximum context length", "context window exceeded", "prompt is too long", "exceeds the context window"]
            .iter()
            .any(|s| text.contains(s))
}

// Preserve call/result pairing when falling back, but never hand one
// model's private reasoning or signed state to another model.
pub(super) fn clear_model_state(messages: &mut [Value]) {
    for m in messages.iter_mut().filter(|m| m["role"] == "assistant") {
        if let Some(obj) = m.as_object_mut() {
            for k in ["reasoning_content", "reasoning", "reasoning_details", "prism_blocks"] {
                obj.remove(k);
            }
            for call in obj.get_mut("tool_calls").and_then(Value::as_array_mut).into_iter().flatten() {
                if let Some(c) = call.as_object_mut() {
                    c.remove("extra_content");
                }
            }
        }
    }
}
impl Stream {
    pub(super) fn assistant(self, provider: &str, calls: &[Value]) -> Value {
        let mut msg = json!({"role":"assistant","content":self.text,"tool_calls":calls});
        if provider == "anthropic" && !self.blocks.is_empty() {
            msg["prism_blocks"] = Value::Array(self.blocks.into_values().collect());
        } else if provider == "router" && !self.details.is_empty() {
            msg["reasoning_details"] = Value::Array(self.details);
        } else if !self.reason.is_empty() {
            msg["reasoning_content"] = Value::String(self.reason);
        } else if provider == "router" && !self.reasoning_alias.is_empty() {
            msg["reasoning"] = Value::String(self.reasoning_alias);
        }
        msg
    }
    fn record_usage(&mut self, usage: &Value) {
        if !usage.is_object() {
            return;
        }
        let billed = &usage["opencode"]["tokens"];
        // A generic trailer must not replace a more precise Go breakdown.
        let prev = &mut self.billed;
        prev.input = billed["input"].as_u64().or(prev.input);
        prev.output = billed["output"].as_u64().or(prev.output);
        prev.cache_read = billed["cache_read"].as_u64().or(prev.cache_read);
        // Go's billing counters and Anthropic's input_tokens are already
        // exclusive of cache. Never subtract a hit twice, including when a
        // provider repeats its usage in the final chunk.
        let read = prev
            .cache_read
            .or_else(|| usage["prompt_tokens_details"]["cached_tokens"].as_u64())
            .or_else(|| usage["prompt_cache_hit_tokens"].as_u64())
            .or_else(|| usage["cache_read_input_tokens"].as_u64());
        self.usage.cache_read = read.or(self.usage.cache_read);
        let writes = match (billed["cache_write_5m"].as_u64(), billed["cache_write_1h"].as_u64()) {
            (None, None) => None,
            (a, b) => Some(a.unwrap_or_default().saturating_add(b.unwrap_or_default())),
        };
        prev.cache_write = writes.or(prev.cache_write);
        self.usage.cache_write =
            prev.cache_write.or_else(|| usage["cache_creation_input_tokens"].as_u64()).or(self.usage.cache_write);
        if let Some(input) = prev.input {
            self.prompt_total = None;
            self.usage.input = Some(input);
        } else if let Some(total) = usage["prompt_tokens"].as_u64().or(self.prompt_total) {
            self.prompt_total = Some(total);
            self.usage.input = Some(total.saturating_sub(self.usage.cache_read.unwrap_or_default()));
        } else if let Some(input) = usage["input_tokens"].as_u64() {
            self.usage.input = Some(input);
        }
        self.usage.output = prev
            .output
            .or_else(|| usage["completion_tokens"].as_u64())
            .or_else(|| usage["output_tokens"].as_u64())
            .or(self.usage.output);
    }

    pub(super) fn event_str(&mut self, raw: &str, emit: &mut impl FnMut(&str)) -> Result<bool, String> {
        let ev: StreamEvent<'_> = serde_json::from_str(raw).map_err(|_| "Invalid provider event.")?;
        if let Some(error) = ev.error {
            self.context_full = context_error(&error);
            if self.context_full {
                return Err(CONTEXT_ERROR.into());
            }
            self.unavailable =
                matches!(error["type"].as_str(), Some("overloaded_error" | "rate_limit_error" | "server_error"))
                    || matches!(error["code"].as_u64(), Some(429 | 500 | 502..=504 | 529));
            return Err(if self.unavailable {
                "Provider busy or rate limited."
            } else {
                "Provider returned a stream error."
            }
            .into());
        }
        let choice = ev.choices.0.as_ref();
        let ty = ev.ty.as_deref().unwrap_or("");
        let d = if ty.is_empty() { choice.and_then(|c| c.delta.as_ref()) } else { ev.delta.as_ref() };
        let usage =
            if ty == "message_start" { ev.message.as_ref().and_then(|m| m.get("usage")) } else { ev.usage.as_ref() };
        if let Some(usage) = usage {
            self.record_usage(usage);
        }
        if let Some(reason) =
            choice.and_then(|c| c.finish_reason.as_deref()).or_else(|| d.and_then(|d| d.stop_reason.as_deref()))
        {
            if reason == "model_context_window_exceeded" {
                self.context_full = true;
                return Err(CONTEXT_ERROR.into());
            }
            if matches!(reason, "length" | "max_tokens") {
                self.limited = true;
                return Err("The model reached its output limit. No incomplete calls were run.".into());
            }
            if !matches!(reason, "stop" | "tool_calls" | "end_turn" | "tool_use" | "stop_sequence") {
                return Err("Provider stopped before completing the reply or tool call.".into());
            }
            self.done = true;
        }
        if let Some(t) = d
            .and_then(|d| d.content.as_deref().or(d.text.as_deref()).or(d.refusal.as_deref()))
            .filter(|t| !t.is_empty())
        {
            self.text.push_str(t);
            emit(t);
        }
        if let Some(t) = d.and_then(|d| d.reasoning_content.as_deref()) {
            self.reason.push_str(t);
        }
        if let Some(t) = d.and_then(|d| d.reasoning.as_deref()) {
            self.reasoning_alias.push_str(t);
        }
        if let Some(blocks) = d.and_then(|d| d.reasoning_details.as_ref()) {
            self.detail_bytes += blocks.iter().map(|b| b.to_string().len()).sum::<usize>();
            self.details.extend(blocks.iter().cloned());
        }
        if let Some(tool_calls) = d.and_then(|d| d.tool_calls.as_deref()) {
            for (position, c) in tool_calls.iter().enumerate() {
                let index = c.index.unwrap_or(position as u64);
                if let Some(sig) = c
                    .extra_content
                    .as_ref()
                    .and_then(|e| e.google.as_ref())
                    .and_then(|g| g.thought_signature.as_deref())
                {
                    self.signatures.insert(index, sig.to_owned());
                }
                let call = self.calls.entry(index).or_default();
                if let Some(id) = c.id.as_deref().filter(|s| !s.is_empty()) {
                    if !call.0.is_empty() && call.0 != id {
                        return Err("Conflicting tool identifiers. No actions taken.".into());
                    }
                    if call.0.is_empty() {
                        call.0.push_str(id);
                    }
                }
                if let Some(f) = c.function.as_ref() {
                    if let Some(name) = f.name.as_deref() {
                        call.1.push_str(name);
                    }
                    match f.arguments.as_ref() {
                        Some(Value::String(args)) => call.2.push_str(args),
                        Some(args @ Value::Object(_)) if call.2.is_empty() => call.2 = args.to_string(),
                        Some(_) => return Err("Invalid tool arguments. No actions taken.".into()),
                        None => {}
                    }
                }
            }
        }
        let idx = ev.index.unwrap_or(0);
        if ty == "content_block_start"
            && let Some(b) = ev.content_block.as_ref()
        {
            if self.blocks.contains_key(&idx) {
                return Err("Duplicate content block. No actions taken.".into());
            }
            match b.ty.as_deref() {
                Some("thinking") => {
                    let thinking = b.thinking.as_deref().unwrap_or_default();
                    let signature = b.signature.as_deref().unwrap_or_default();
                    self.detail_bytes += thinking.len() + signature.len();
                    self.blocks.insert(idx, json!({"type":"thinking","thinking":thinking,"signature":signature}));
                }
                Some("redacted_thinking") => {
                    let data = b.data.as_deref().ok_or("Missing redacted thinking data")?;
                    self.detail_bytes += data.len();
                    self.blocks.insert(idx, json!({"type":"redacted_thinking","data":data}));
                }
                Some("tool_use") => {
                    self.blocks.insert(idx, Value::Null);
                    let args = b
                        .input
                        .as_ref()
                        .filter(|input| !input.as_object().is_some_and(|m| m.is_empty()))
                        .map(Value::to_string)
                        .unwrap_or_default();
                    if self
                        .calls
                        .insert(
                            idx,
                            (b.id.as_deref().unwrap_or("").into(), b.name.as_deref().unwrap_or("").into(), args),
                        )
                        .is_some()
                    {
                        return Err("Duplicate tool block. No actions taken.".into());
                    }
                }
                Some("text") => {
                    self.blocks.insert(idx, json!({"type":"text","text":b.text.as_deref().unwrap_or_default()}));
                    if let Some(t) = b.text.as_deref().filter(|s| !s.is_empty()) {
                        self.text.push_str(t);
                        emit(t);
                    }
                }
                _ => {}
            }
        }
        if ty == "content_block_delta"
            && let Some(delta) = d
        {
            for (key, part) in [
                ("thinking", delta.thinking.as_deref()),
                ("signature", delta.signature.as_deref()),
                ("text", delta.text.as_deref()),
            ] {
                if let Some(part) = part {
                    let Some(Value::String(s)) = self.blocks.get_mut(&idx).and_then(|v| v.get_mut(key)) else {
                        return Err("Mismatched content block. No actions taken.".into());
                    };
                    s.push_str(part);
                    if key != "text" {
                        self.detail_bytes += part.len();
                    }
                }
            }
        }
        if let Some(t) = d.and_then(|d| d.partial_json.as_deref()) {
            self.calls.entry(idx).or_default().2.push_str(t);
        }
        // Only retained fields count. Provider metadata, event ids and
        // usage trailers repeated on each token consume no response budget.
        let retained = self.text.len()
            + self.reason.len()
            + self.reasoning_alias.len()
            + self.detail_bytes
            + self.calls.values().map(|(id, name, args)| id.len() + name.len() + args.len()).sum::<usize>()
            + self.signatures.values().map(String::len).sum::<usize>();
        if retained > 16 * 1024 * 1024
            || self.calls.len() > 512
            || self.details.len() > 65536
            || self.blocks.len() > 2048
        {
            self.limited = true;
            return Err(
                "The generated reply or tool batch exceeded Prism’s memory budget. No partial calls were run.".into()
            );
        }
        Ok(ty == "message_stop")
    }
    #[cfg(test)]
    pub(super) fn event(&mut self, v: &Value, emit: &mut impl FnMut(&str)) -> Result<(), String> {
        self.event_str(&v.to_string(), emit).map(|_| ())
    }
    pub fn finish_parsed(&self) -> Result<(Vec<Value>, Vec<Value>), String> {
        let mut ids = std::collections::HashSet::with_capacity(self.calls.len());
        let mut wire = Vec::with_capacity(self.calls.len());
        let mut parsed = Vec::with_capacity(self.calls.len());
        for (index, (id, name, args)) in &self.calls {
            let args = if args.is_empty() { "{}" } else { args.as_str() };
            if id.is_empty() || !ids.insert(id.as_str()) || name.is_empty() {
                return Err("Malformed tool call. No actions taken for this response.".into());
            }
            let Ok(val) = serde_json::from_str::<Value>(args) else {
                return Err("Malformed tool call. No actions taken for this response.".into());
            };
            if !val.is_object() {
                return Err("Malformed tool call. No actions taken for this response.".into());
            }
            let mut call = json!({"type":"function","id":id,"function":{"name":name,"arguments":args}});
            if let Some(sig) = self.signatures.get(index) {
                call["extra_content"] = json!({"google":{"thought_signature":sig}});
            }
            wire.push(call);
            parsed.push(val);
        }
        Ok((wire, parsed))
    }
    #[cfg(test)]
    pub fn finish(&self) -> Result<Vec<Value>, String> {
        self.finish_parsed().map(|(wire, _)| wire)
    }
}

#[cfg(test)]
#[test]
fn billing_breakdown_survives_generic_trailers_and_optional_fields() {
    let mut s = Stream::default();
    let mut text = String::new();
    for chunk in [
        json!({"choices":[{"delta":{"content":"Hi"}}], "usage":{"prompt_tokens":"unknown"}}),
        json!({"usage":{"opencode":{"tokens":{"input":20,"output":6,"cache_read":70,"cache_write_5m":10}}}}),
        json!({"choices":[], "usage":{"prompt_tokens":100,"completion_tokens":5,"prompt_tokens_details":{"cached_tokens":0}}}),
    ] {
        s.event_str(&chunk.to_string(), &mut |t| text.push_str(t)).unwrap();
    }
    assert_eq!(text, "Hi");
    assert_eq!(
        s.usage,
        Spent { input: Some(20), output: Some(6), cache_read: Some(70), cache_write: Some(10), cost_usd: None }
    );
}
