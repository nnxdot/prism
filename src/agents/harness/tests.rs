use super::*;
use std::fs;
struct Fixture(std::path::PathBuf);
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn setup(access: Access) -> (Fixture, RunCtx) {
    let root = Fixture(std::env::temp_dir().join(crate::util::new_id("harness-bench-")));
    let mut ctx = RunCtx::for_tests(root.0.clone(), access);
    ctx.thread_id = crate::util::new_id("benchmark-");
    fs::create_dir_all(&ctx.cwd).unwrap();
    ctx.search.path = Some("".into());
    (root, ctx)
}
#[test]
fn partial_tools_and_usage() {
    let mut s = wire::Stream::default();
    let mut visible = String::new();
    for v in [
        json!({"choices":[{"delta":{"reasoning_content":"private","tool_calls":[{"index":0,"id":"r","function":{"name":"Read","arguments":"{"}}]}}]}),
        json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"}"}}]},"finish_reason":"tool_calls"}]}),
        json!({"usage":{"prompt_tokens":4,"completion_tokens":2}}),
    ] {
        s.event(&v, &mut |t| visible.push_str(t)).unwrap()
    }
    assert!(visible.is_empty());
    assert_eq!(s.usage.input, Some(4));
    assert_eq!(s.finish().unwrap()[0]["function"]["arguments"], "{}");
    assert!(s.event(&json!({"choices":[{"finish_reason":"length"}]}), &mut |_| {}).is_err());
}
#[tokio::test]
async fn plan_and_edit_boundaries() {
    let (_root, ctx) = setup(Access::Plan);
    let t = work::Tools::new(&ctx).await.unwrap();
    let call = |name: &str, args: Value| json!({"name":name,"arguments":args.to_string()});
    let write = call("Write", json!({"file_path":"a","content":"one"}));
    assert!(t.invoke(&ctx, None, &write).await.starts_with("Error"));
    let (_root, ctx) = setup(Access::AcceptEdits);
    let t = work::Tools::new(&ctx).await.unwrap();
    assert_eq!(t.invoke(&ctx, None, &write).await, "Created file. Saved 3 bytes.");
    assert_eq!(t.invoke(&ctx, None, &write).await, work::ALREADY_APPLIED);
    for path in ["../bad", ".env", "/tmp/escape", ".git/config"] {
        assert!(
            t.invoke(&ctx, None, &call("Write", json!({"file_path":path,"content":"no"}))).await.starts_with("Error")
        )
    }
    assert!(t.invoke(&ctx, None, &call("Bash", json!({"command":"exit 0"}))).await.starts_with("Error"));
}
#[test]
fn provider_keys_isolated() {
    let mut a = super::super::placeholder(ID);
    configure(&mut a, &[], &|k| match k {
        "OLLAMA_MODELS" => Some("local-a,local-b".into()),
        "OPENCODE_GO_API_KEY" => Some("secret".into()),
        _ => None,
    });
    assert!(a.models.iter().any(|m| m.id == "ollama/local-a"));
    assert!(a.models.iter().any(|m| m.id == "go/glm-5.3-flash"));
    assert!(a.models.iter().all(|m| !m.id.starts_with("zen/")));
    assert!(!serde_json::to_string(&a).unwrap().contains("secret"));
}
fn verify(js: &str, checks: &str) -> bool {
    let rt = rquickjs::Runtime::new().unwrap();
    rt.set_memory_limit(8 * 1024 * 1024);
    let now = Instant::now();
    rt.set_interrupt_handler(Some(Box::new(move || now.elapsed() > Duration::from_millis(200))));
    let jsctx = rquickjs::Context::full(&rt).unwrap();
    jsctx.with(|c| c.eval::<(), _>(js).is_ok() && c.eval::<bool, _>(checks).unwrap_or(false))
}
const TASKS: &[(&str, &str, &str, &str)] = &[
    (
        "dedup",
        "function unique(xs){return xs.sort()}",
        "Return unique integers in first-seen order without mutating input.",
        "(()=>{let a=[4,1,4,0,1];return unique(a).join()==='4,1,0'&&a.join()==='4,1,4,0,1'&&unique([]).length===0})()",
    ),
    (
        "merge",
        "function merge(ranges){return ranges}",
        "Merge overlapping or touching closed intervals, sorted ascending. Don't mutate inputs, and handle empty input.",
        "(()=>{let a=[[8,10],[0,3],[1,2],[3,5],[12,12]];return JSON.stringify(merge(a))==='[[0,5],[8,10],[12,12]]'&&a[0][0]===8&&a[1][1]===3&&merge([]).length===0})()",
    ),
    (
        "queue",
        "function Queue(){this.jobs=[]}",
        "Implement Queue.prototype.push(id,priority) and .pop(). Larger priority first. Resolve ties FIFO, update existing id without changing insertion order. Pop returns id, or null when empty.",
        "(()=>{let q=new Queue();q.push('a',0);q.push('b',4);q.push('a',4);q.push('c',9);return q.pop()==='c'&&q.pop()==='a'&&q.pop()==='b'&&q.pop()===null})()",
    ),
];
#[tokio::test]
#[ignore = "Opt-in live OpenCode Go benchmark with synthetic files only"]
async fn live_go() {
    let key = std::env::var("OPENCODE_GO_API_KEY").unwrap();
    let mut failures = 0;
    for (name, src, task, checks) in TASKS {
        for model in ["deepseek-v4.1-flash", "glm-5.3-flash", "mimo-v2.6-flash"] {
            let (_root, mut ctx) = setup(Access::AcceptEdits);
            ctx.search = ctx.search.with_own(ID, vec![("OPENCODE_GO_API_KEY".into(), key.clone(), true)]);
            ctx.model = Some(format!("go/{model}"));
            let file = ctx.cwd.join("code.js");
            fs::write(&file, src).unwrap();
            ctx.text = format!(
                "Fix code.js with Read and Edit. {task} Keep the public API. Plain JavaScript. No tests in the file. Finish with one short sentence."
            );
            let start = Instant::now();
            let mut stats = Stats { benchmark_turns: Some(6), ..Stats::default() };
            let result = tokio::time::timeout(Duration::from_secs(100), execute(&ctx, None, &mut stats))
                .await
                .unwrap_or_else(|_| Err("timeout".into()));
            let pass =
                result.is_ok() && stats.calls >= 2 && verify(&fs::read_to_string(&file).unwrap_or_default(), checks);
            println!(
                "BENCH {}",
                json!({"model":model,"task":name,"pass":pass,"error":result.err(),"elapsed_ms":start.elapsed().as_millis(),"first_text_ms":stats.first.map(|t|t.as_millis()),"first_action_ms":stats.action.map(|t|t.as_millis()),"checked":stats.checks,"calls":stats.calls,"rounds":stats.rounds,"usage":stats.spent})
            );
            if !pass {
                failures += 1
            }
            if failures >= 2 && stats.calls == 0 {
                panic!("No usable service response")
            }
        }
    }
    assert_eq!(failures, 0);
}

#[tokio::test]
async fn no_tools_in_quick_bot_jobs() {
    let (_root, mut ctx) = setup(Access::FullAccess);
    ctx.bot_desktop = Some(crate::bots::Desktop::Off);
    assert!(work::Tools::new(&ctx).await.unwrap().definitions.is_empty());
}
#[tokio::test]
async fn verify_before_edit() {
    let (_root, ctx) = setup(Access::AcceptEdits);
    let t = work::Tools::new(&ctx).await.unwrap();
    let path = ctx.cwd.join("a.js");
    fs::write(&path, "let n=1;").unwrap();
    for (check, pass) in [("n===3", false), ("process.env", false), ("n===2", true)] {
        let args = json!({"file_path":"a.js","old_string":"n=1","new_string":"n=2","js_check":check});
        let result = t.invoke(&ctx, None, &json!({"name":"Edit","arguments":args.to_string()})).await;
        assert_eq!(!result.starts_with("Error"), pass);
        assert_eq!(fs::read_to_string(&path).unwrap(), if pass { "let n=2;" } else { "let n=1;" });
    }
}

#[tokio::test]
#[ignore = "Opt-in real OpenCode Go multi-file test using only generated project data"]
async fn live_project_go() {
    project_trials(&["deepseek-v4.1-flash", "glm-5.3-flash"], "low").await;
}

#[tokio::test]
#[ignore = "Opt-in real OpenCode Go reasoning effort comparison"]
async fn live_glm_high() {
    project_trials(&["glm-5.3-flash"], "high").await;
}

async fn project_trials(models: &[&str], effort: &str) {
    let key = std::env::var("OPENCODE_GO_API_KEY").unwrap();
    let mut failures = 0;
    for model in models {
        let (_root, mut ctx) = setup(Access::AcceptEdits);
        ctx.search = ctx.search.with_own(ID, vec![("OPENCODE_GO_API_KEY".into(), key.clone(), true)]);
        ctx.model = Some(format!("go/{model}"));
        ctx.effort = Some(effort.into());
        let dir = ctx.cwd.join("src");
        fs::create_dir_all(&dir).unwrap();
        let fixtures = [
            ("parse.js", "function parseEvent(row){return {id:row.id,delta:Number(row.delta)}}"),
            ("ledger.js", "function balance(rows){return rows.map(parseEvent).reduce((sum,e)=>sum+e.delta,0)}"),
            ("view.js", "function render(rows){return String(balance(rows))}"),
        ];
        for (name, src) in fixtures {
            fs::write(dir.join(name), src).unwrap();
        }
        ctx.text="Fix the event ledger in src. Scripts share one JS scope. Read all three files and preserve function signatures. parseEvent must return null unless id is a nonblank string and delta is a safe integer number. Trim the id. balance must skip invalid events, count only the first valid event per trimmed case-sensitive id and never mutate input. Keep the view unchanged. Batch reads and edits where possible. You have six turns including your short final reply.".into();
        let mut stats = Stats { benchmark_turns: Some(6), ..Stats::default() };
        let start = Instant::now();
        let r = tokio::time::timeout(Duration::from_secs(100), execute(&ctx, None, &mut stats))
            .await
            .unwrap_or_else(|_| Err("timeout".into()));
        let files = fixtures.map(|(name, _)| fs::read_to_string(dir.join(name)).unwrap_or_default());
        let passed = files[2] == fixtures[2].1
            && verify(
                &files.join("\n"),
                r#"(()=>{
            let rows=[null,{}, {id:' ',delta:2},{id:1,delta:3},{id:'a',delta:'7'}, {id:' a ',delta:-3},{id:'a',delta:9},{id:'A',delta:2},{id:'b',delta:0},{id:'b',delta:4}];
            let before=JSON.stringify(rows);
            return [null,{},...rows.slice(2,5),{id:'x',delta:1.1},{id:'x',delta:2**53}].every(x=>parseEvent(x)===null) && parseEvent(rows[5]).id==='a' && balance([])===0 && render(rows)==='-1' && JSON.stringify(rows)===before
        })()"#,
            );
        let pass = passed && r.is_ok();
        println!(
            "BENCH {}",
            json!({"task":"ledger","effort":effort,"model":model,"pass":pass,"verified":passed,"error":r.err(),"elapsed_ms":start.elapsed().as_millis(),"first_action_ms":stats.action.map(|t|t.as_millis()),"first_text_ms":stats.first.map(|t|t.as_millis()),"rounds":stats.rounds,"calls":stats.calls,"checked":stats.checks,"usage":stats.spent})
        );
        if !pass {
            failures += 1
        }
    }
    assert_eq!(failures, 0);
}

#[test]
fn settings_reject_invalid_inputs() {
    let test = |key: &str, v: &str, secret| {
        validate(&[McpValue { key: key.into(), value: Some(v.into()), secret, set: false }])
    };
    assert!(test("OPENAI_API_KEY", "plaintext", false).is_err());
    assert!(test("OLLAMA_MODELS", "a, ../b", false).is_err());
    assert!(test("GO_MODELS", "sk-notamodel", false).is_err());
    assert!(test("GO_MODELS", "", false).is_ok());
    assert!(test("OLLAMA_MODELS", "qwen:7b", false).is_ok());
    assert!(test("HARNESS_TURNS", "12", false).is_err());
}

#[tokio::test]
async fn file_ranges_and_link_guards() {
    let (_root, ctx) = setup(Access::Plan);
    let t = work::Tools::new(&ctx).await.unwrap();
    fs::write(ctx.cwd.join("x"), "first\nsecond\nthird").unwrap();
    let read = |path: &str| json!({"name":"Read","arguments":json!({"file_path":path,"start_line":2,"end_line":2}).to_string()});
    assert_eq!(t.invoke(&ctx, None, &read("x")).await, "second");
    let search = json!({"name":"Grep","arguments":json!({"file_path":".","pattern":"second"}).to_string()});
    assert_eq!(t.invoke(&ctx, None, &search).await, "x:2: second");
    #[cfg(unix)]
    {
        fs::hard_link(ctx.cwd.join("x"), ctx.cwd.join("link")).unwrap();
        assert!(t.invoke(&ctx, None, &read("link")).await.starts_with("Error"));
        std::os::unix::fs::symlink(ctx.cwd.join("x"), ctx.cwd.join("sym")).unwrap();
        assert!(t.invoke(&ctx, None, &read("sym")).await.starts_with("Error"));
    }
}

#[test]
fn anthropic_call_and_usage() {
    let mut s = wire::Stream::default();
    for e in [
        json!({"type":"message_start","message":{"usage":{"input_tokens":11,"cache_read_input_tokens":7}}}),
        json!({"type":"content_block_start","index":1,"content_block":{"type":"tool_use","name":"Read","id":"id1"}}),
        json!({"type":"content_block_delta","index":1,"delta":{"partial_json":"{\"file_path\":\"a\"}"}}),
        json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":2}}),
    ] {
        s.event(&e, &mut |_| panic!()).unwrap();
    }
    assert_eq!(s.finish().unwrap()[0]["function"]["name"], "Read");
    assert_eq!(s.usage.input, Some(11));
    assert_eq!(s.usage.output, Some(2));
    assert_eq!(s.usage.cache_read, Some(7));
    s.calls.get_mut(&1).unwrap().2.push('{');
    assert!(s.finish().is_err());
}

#[tokio::test]
async fn related_scripts_check_in_order() {
    let (_root, ctx) = setup(Access::AcceptEdits);
    let tools = work::Tools::new(&ctx).await.unwrap();
    fs::write(ctx.cwd.join("a.js"), "const a=2").unwrap();
    fs::write(ctx.cwd.join("b.js"), "const b=a*3").unwrap();
    for (files, expr, pass) in [
        (["a.js", "b.js"], "b===6", true),
        (["b.js", "a.js"], "true", false),
        (["a.js", "b.js"], "b===2", false),
        (["a.js", "../x"], "true", false),
    ] {
        let call = json!({"name":"CheckJS","arguments":json!({"files":files,"expression":expr}).to_string()});
        assert_eq!(tools.invoke(&ctx, None, &call).await == "JavaScript check passed.", pass)
    }
}

/// Run only against a disposable, public benchmark checkout. The runner supplies
/// an empty working copy of the task fixtures and keeps hidden tests outside it.
#[tokio::test]
#[ignore = "Live OpenCode Go, writes to the designated temporary benchmark copy"]
async fn live_checkout_go() {
    let dir = std::path::PathBuf::from(std::env::var_os("HARNESS_BENCH_DIR").unwrap()).canonicalize().unwrap();
    assert!(
        dir.starts_with(std::env::temp_dir().canonicalize().unwrap())
            || dir.starts_with("/private/tmp")
            || dir.starts_with("/tmp")
    );
    assert_eq!(fs::read_to_string(dir.join("BENCHMARK_ONLY")).unwrap(), "disposable");
    let model = std::env::var("HARNESS_BENCH_MODEL").unwrap();
    assert!(matches!(model.as_str(), "deepseek-v4.1-flash" | "glm-5.3-flash" | "glm-5.4" | "deepseek-v4-pro"));
    let key = std::env::var("OPENCODE_GO_API_KEY").unwrap();
    let (_root, mut ctx) = setup(Access::AcceptEdits);
    ctx.cwd = dir.join("repo");
    assert!(ctx.cwd.is_dir() && !ctx.cwd.is_symlink());
    ctx.text = fs::read_to_string(dir.join("prompt")).unwrap();
    let limit = std::env::var("HARNESS_BENCH_TURNS").unwrap_or_else(|_| "12".into());
    let turns = limit.parse::<usize>().unwrap();
    assert!(turns > 0);
    let effort = std::env::var("HARNESS_BENCH_EFFORT").unwrap_or_else(|_| "low".into());
    assert!(matches!(effort.as_str(), "low" | "high"));
    ctx.search = ctx.search.with_own(ID, vec![("OPENCODE_GO_API_KEY".into(), key, true)]);
    ctx.model = Some(format!("go/{model}"));
    ctx.effort = Some(effort.clone());
    let start = Instant::now();
    let mut stats = Stats { benchmark_turns: Some(turns), ..Stats::default() };
    let r = tokio::time::timeout(Duration::from_secs(180), execute(&ctx, None, &mut stats))
        .await
        .unwrap_or_else(|_| Err("timeout".into()));
    println!(
        "BENCH {}",
        json!({"model":model,"effort":effort,"limit":limit,"elapsed_ms":start.elapsed().as_millis(),"final":r.is_ok(),"error":r.err(),"rounds":stats.rounds,"calls":stats.calls,"retried_stream":stats.retried_stream,"trace":stats.trace,"inline_reply":stats.inline_reply,"recovered_empty":stats.recovered_empty,"tokens":stats.spent,"input_excludes_cache":true,"first_action_ms":stats.action.map(|t|t.as_millis())})
    );
}

#[test]
fn reply_depends_on_complete_success() {
    let call = |name: &str| json!({"id":"a","function":{"name":name,"arguments":r#"{"final_reply":"Saved."}"#}});
    let result = |s: &str| json!({"tool_call_id":"a","content":s});
    let ok = result("Edited one occurrence.");
    assert_eq!(inline_reply(&[call("Edit")], std::slice::from_ref(&ok)).as_deref(), Some("Saved."));
    assert!(inline_reply(&[call("Edit")], &[result("Error: file changed")]).is_none());
    let receipt = "Edited one occurrence. Saved 32 bytes. CRLF preserved. JavaScript check passed.";
    assert_eq!(inline_reply(&[call("Edit")], &[result(receipt)]).as_deref(), Some("Saved."));
    let recheck = "Edited one occurrence. Saved 32 bytes.\nReview before finishing. Automatic recheck of the prior assertion: JavaScript check passed.";
    assert!(inline_reply(&[call("Edit")], &[result(recheck)]).is_none());
    assert!(inline_reply(&[call("Read")], std::slice::from_ref(&ok)).is_none());
    assert!(inline_reply(&[call("Edit"), call("Edit")], &[result("Error: mismatch"), ok]).is_none());
    assert!(inline_reply(&[call("CheckJS")], &[]).is_none());
}

#[tokio::test]
async fn contextual_search_and_edit_recovery() {
    let (_root, ctx) = setup(Access::AcceptEdits);
    let t = work::Tools::new(&ctx).await.unwrap();
    fs::write(ctx.cwd.join("app"), "a\nhello\nhello2\nend").unwrap();
    let call = |name: &str, a: Value| json!({"name":name,"arguments":a.to_string()});
    let result = t.invoke(&ctx, None, &call("Grep", json!({"file_path":"app","pattern":"hello","context":1}))).await;
    assert_eq!(result, "app:1: a\n2: hello\n3: hello2\n4: end");
    let edit = call("Edit", json!({"file_path":"app","old_string":"hello","new_string":"x","final_reply":"done"}));
    let failure = t.invoke(&ctx, None, &edit).await;
    assert!(failure.starts_with("Error:") && failure.contains("hello2"));
    assert_eq!(fs::read_to_string(ctx.cwd.join("app")).unwrap(), "a\nhello\nhello2\nend");
}

#[tokio::test]
async fn paged_reads_and_pattern_search() {
    let (_root, ctx) = setup(Access::Plan);
    let t = work::Tools::new(&ctx).await.unwrap();
    let data = format!("{}café\nfn example() {{}}", "abc\n".repeat(2700));
    fs::write(ctx.cwd.join("source"), data).unwrap();
    let call = |name: &str, a: Value| json!({"name":name,"arguments":a.to_string()});
    let first = t.invoke(&ctx, None, &call("Read", json!({"file_path":"source"}))).await;
    assert!(first.contains("start_line 1537"));
    let rest = t.invoke(&ctx, None, &call("Read", json!({"file_path":"source","start_line":1537}))).await;
    assert!(rest.ends_with("fn example() {}"));
    let results = t.invoke(&ctx, None, &call("Grep", json!({"pattern":"^fn ex.*|missing","regex":true}))).await;
    assert!(results.contains("source:2702: fn example"));
    let literal = t.invoke(&ctx, None, &call("Grep", json!({"pattern":"café"}))).await;
    assert!(literal.contains("source:2701: café"));
}

#[tokio::test]
async fn lookup_files_and_alternatives_without_bypassing_guards() {
    let (_root, ctx) = setup(Access::Plan);
    let t = work::Tools::new(&ctx).await.unwrap();
    for folder in ["src/lib", "target", ".git", ".env.local"] {
        fs::create_dir_all(ctx.cwd.join(folder)).unwrap();
        fs::write(ctx.cwd.join(folder).join("lexer.rs"), "fn parse() {}\nlet café=1;").unwrap();
    }
    let call = |name: &str, a: Value| json!({"name":name,"arguments":a.to_string()});
    for pat in ["lexer.rs", "**/lex?r.*", "src/**/*.rs"] {
        assert_eq!(t.invoke(&ctx, None, &call("Glob", json!({"pattern":pat}))).await, "src/lib/lexer.rs");
    }
    let alt = t.invoke(&ctx, None, &call("Grep", json!({"pattern":"fn parse|fn read"}))).await;
    assert!(alt.contains("fn parse()") && !alt.contains(".git"));
    let exact = t.invoke(&ctx, None, &call("Grep", json!({"pattern":"fn parse|fn read","regex":false}))).await;
    assert!(exact.starts_with("No matches."));
    assert!(
        t.invoke(&ctx, None, &call("Grep", json!({"file_path":"../","pattern":"parse"}))).await.starts_with("Error:")
    );
}

#[test]
fn history_keeps_diagnostics_receipts_and_every_parallel_result() {
    let tool = |n: usize, text: String| json!({"role":"tool","tool_call_id":n.to_string(),"content":text});
    let mut msgs = vec![
        json!({"role":"user","content":"original request"}),
        json!({"role":"assistant","tool_calls":[]}),
        tool(0, "x".repeat(20000)),
        tool(1, "Edited one occurrence.".into()),
        tool(2, format!("Error: assertion failed {} at src/parser.rs", "🦀".repeat(5000))),
        tool(3, "z".repeat(12000)),
        json!({"role":"assistant","tool_calls":[]}),
    ];
    msgs.extend((4..12).map(|id| tool(id, "r".repeat(6000))));
    let original = msgs.clone();
    trim_history(&mut msgs);
    assert_eq!(msgs[..2], original[..2]);
    assert!(msgs[2]["content"].as_str().unwrap().contains("trimmed"));
    assert_eq!(msgs[3], original[3]);
    let err = msgs[4]["content"].as_str().unwrap();
    assert!(err.starts_with("Error: assertion failed") && err.ends_with("at src/parser.rs") && err.len() <= 512);
    assert_eq!(msgs[5..], original[5..]);
    let compact = msgs.clone();
    trim_history(&mut msgs);
    assert_eq!(compact, msgs);
}

#[tokio::test]
async fn a_large_asset_tree_cannot_hide_sibling_code() {
    let (_root, ctx) = setup(Access::Plan);
    let tools = work::Tools::new(&ctx).await.unwrap();
    for dir in ["src/a/locale", "src/b", "tests"] {
        fs::create_dir_all(ctx.cwd.join(dir)).unwrap();
    }
    for i in 0..12 {
        fs::write(ctx.cwd.join(format!("src/a/locale/{i}.txt")), "needle\n".repeat(20)).unwrap();
    }
    fs::write(ctx.cwd.join("src/b/source.rs"), "fn needle() {}").unwrap();
    fs::write(ctx.cwd.join("tests/check.rs"), "needle()").unwrap();
    let search = |dir: &str| json!({"name":"Grep","arguments":json!({"file_path":dir,"pattern":"needle"}).to_string()});
    let s = tools.invoke(&ctx, None, &search(".")).await.replace('\\', "/");
    assert!(s.starts_with("src/b/source.rs:1: fn needle()"));
    assert!(s.contains("tests/check.rs") && s.contains("More matches omitted"));
    assert!(tools.invoke(&ctx, None, &search("src/a/locale")).await.contains(".txt:"));
}

#[tokio::test]
async fn references_across_files_respect_scope_and_protected_paths() {
    let (_root, ctx) = setup(Access::Plan);
    fs::create_dir(ctx.cwd.join("src")).unwrap();
    fs::write(ctx.cwd.join("src/a.py"), "def rotate():\n    get_key()\n    get_key_old()").unwrap();
    fs::write(ctx.cwd.join("z.rs"), "pub async fn get_key() {}").unwrap();
    fs::write(ctx.cwd.join(".env"), "get_key()").unwrap();
    let tools = work::Tools::new(&ctx).await.unwrap();
    let refs = |args: Value| json!({"name":"References","arguments":args.to_string()});
    let rows = tools.invoke(&ctx, None, &refs(json!({"symbol":"get_key"}))).await.replace('\\', "/");
    assert_eq!(rows.lines().nth(1), Some("z.rs:1: pub async fn get_key() {}"));
    assert!(rows.contains("src/a.py:2 [rotate]: get_key()"));
    assert!(!rows.contains(".env") && !rows.contains("_old"));
    let scoped = tools.invoke(&ctx, None, &refs(json!({"symbol":"get_key","file_path":"src"}))).await;
    assert!(!scoped.contains("z.rs") && scoped.contains("rotate"));
    for args in [json!({"symbol":"get_.*"}), json!({"symbol":"get_key","file_path":".."})] {
        assert!(tools.invoke(&ctx, None, &refs(args)).await.starts_with("Error:"));
    }
}

#[test]
fn guard_catches_replayed_edits_and_alternating_loops() {
    let call = |name: &str, args: &str| json!({"function":{"name":name,"arguments":args}});
    let a = call("Read", r#"{"file_path":"a"}"#);
    let b = call("Read", r#"{"file_path":"b"}"#);
    let mut g = Guard::default();
    for c in [&a, &b, &a, &b] {
        assert!(g.intercept(std::slice::from_ref(c)).is_none());
    }
    assert!(g.intercept(&[a]).is_some());
    let edit = call("Edit", r#"{"file_path":"a","old_string":"a","new_string":"ab"}"#);
    let replay = call("Edit", r#"{"final_reply":"Done", "old_string":"a", "new_string":"ab","file_path":"a"}"#);
    assert!(g.intercept(&[edit.clone(), replay.clone()]).is_some());
    let mut g = Guard::default();
    assert!(g.intercept(&[edit]).is_none());
    assert!(g.intercept(&[replay, b]).is_some());
}

#[tokio::test]
async fn overlapping_and_noop_edits_cannot_acknowledge_success() {
    let (_root, ctx) = setup(Access::AcceptEdits);
    let tools = work::Tools::new(&ctx).await.unwrap();
    fs::write(ctx.cwd.join("a"), "🦀🦀🦀").unwrap();
    for (before, after) in [("🦀🦀", "y"), ("🦀🦀🦀", "🦀🦀🦀")] {
        let args = json!({"file_path":"a","old_string":before,"new_string":after});
        assert!(!tools.run_tool(&ctx, None, &json!({"name":"Edit","arguments":args.to_string()})).await.0);
    }
    assert_eq!(fs::read_to_string(ctx.cwd.join("a")).unwrap(), "🦀🦀🦀");
}

#[tokio::test]
async fn grep_accepts_word_boundaries_spaces_and_case_folding() {
    let (_root, ctx) = setup(Access::Plan);
    fs::write(ctx.cwd.join("words"), "def   Écho12():\ndef echo123():").unwrap();
    let t = work::Tools::new(&ctx).await.unwrap();
    let args = json!({"pattern":r"(?i)\bdef\s+écho\d{2}\b"});
    let result = t.invoke(&ctx, None, &json!({"name":"Grep","arguments":args.to_string()})).await;
    assert_eq!(result, "words:1: def   Écho12():");
}

#[test]
fn discovery_prompt_is_bounded_and_tracks_actual_dependencies() {
    let mut p = progress::Progress::default();
    let observe = |p: &mut progress::Progress, name: &str, args: Value, ok: bool| {
        p.observe(&json!({"function":{"name":name,"arguments":args.to_string()}}), ok, "text")
    };
    for _ in 0..2 {
        observe(&mut p, "Grep", json!({"pattern":"key"}), true);
    }
    observe(&mut p, "Read", json!({"file_path":"caller.rs"}), true);
    observe(&mut p, "Read", json!({"file_path":"missing.rs"}), false);
    assert!(p.focus(2, 0).is_none());
    let hint = p.focus(3, 0).unwrap();
    assert!(hint.contains("caller.rs") && !hint.contains("missing.rs"));
    assert!(p.focus(4, 0).is_none());
    observe(&mut p, "Edit", json!({"file_path":"callee.rs"}), true);
    observe(&mut p, "Edit", json!({"file_path":"caller.rs"}), false);
    let report = p.review();
    assert!(report.contains(r#"["callee.rs"]"#) && report.contains(r#"["caller.rs"]"#));
}

#[test]
fn unrelated_success_cannot_clear_a_failed_verification() {
    let mut p = progress::Progress::default();
    let call = |name: &str, a: Value| json!({"function":{"name":name,"arguments":a.to_string()}});
    let failed = call("Bash", json!({"command":"cargo test"}));
    let js = call("CheckJS", json!({"files":["source.js"]}));
    p.observe(&failed, false, "");
    p.observe(&js, false, "");
    p.observe(&call("Bash", json!({"command":"pwd"})), true, "");
    p.observe(&call("CheckJS", json!({"files":["other.js"]})), true, "");
    assert!(p.needs_recheck());
    p.observe(&failed, true, "");
    assert!(p.needs_recheck());
    p.observe(&js, true, "");
    assert!(!p.needs_recheck());
}

#[tokio::test]
async fn recursive_symbol_lookup_surfaces_late_definitions_and_callers() {
    let (_root, ctx) = setup(Access::Plan);
    let tools = work::Tools::new(&ctx).await.unwrap();
    fs::create_dir_all(ctx.cwd.join("engine/core")).unwrap();
    for i in 0..12 {
        fs::write(ctx.cwd.join(format!("log{i}.py")), "emit_event()\n".repeat(40)).unwrap();
    }
    fs::write(ctx.cwd.join("engine/core/api.py"), "def emit_event():\n    pass").unwrap();
    fs::write(ctx.cwd.join("engine/core/user.py"), "def submit():\n    emit_event()").unwrap();
    let grep = |a: Value| json!({"name":"Grep","arguments":a.to_string()});
    let result = tools.invoke(&ctx, None, &grep(json!({"pattern":"emit_event"}))).await.replace('\\', "/");
    assert!(result.starts_with("engine/core/api.py:1: def emit_event()"));
    assert!(result.contains("engine/core/user.py:2 [submit]: emit_event()"));
    let exact = tools
        .invoke(&ctx, None, &grep(json!({"file_path":"engine/core/user.py","pattern":"emit_event","context":1})))
        .await;
    assert!(exact.contains("1: def submit():\n2:     emit_event()"));
}

#[test]
fn automatic_recheck_is_scoped_to_checked_scripts_and_never_replays_commands() {
    let mut p = progress::Progress::default();
    let call = |name: &str, args: Value| json!({"function":{"name":name,"arguments":args.to_string()}});
    let check = call("CheckJS", json!({"files":["a.js","b.js"],"expression":"x()","final_reply":"premature"}));
    let changed = call("Edit", json!({"file_path":"b.js"}));
    p.observe(&call("Bash", json!({"command":"some command"})), false, "Error: check");
    p.observe(&changed, true, "");
    assert!(p.rechecks(1).pop().is_none());
    p.observe(&check, false, "Error: CheckJS failed. Check timed out.");
    p.observe(&changed, true, "");
    assert!(p.rechecks(1).pop().is_none());
    p.observe(&check, false, "Error: CheckJS failed. Check returned false.");
    p.observe(&call("Write", json!({"file_path":"unrelated.js"})), true, "");
    p.observe(&changed, false, "Error:");
    assert!(p.rechecks(1).pop().is_none());
    p.observe(&changed, true, "");
    let replay = p.rechecks(1).pop().unwrap();
    assert_eq!(operation(&replay), operation(&check));
    assert!(!replay.to_string().contains("premature"));
    assert!(p.rechecks(1).pop().is_none());
    p.observe(&replay, true, "JavaScript check passed.");
    assert!(p.needs_recheck()); // The shell failure is still unresolved.
}

#[test]
fn rechecks_distinguish_assertions_and_bound_each_batch() {
    let mut p = progress::Progress::default();
    let check = |expr: &str| json!({"function":{"name":"CheckJS","arguments":json!({"files":["a.js","./b.js"],"expression":expr}).to_string()}});
    let save = json!({"function":{"name":"Edit","arguments":r#"{"file_path":"b.js"}"#}});
    let failure = "Error: CheckJS failed. Check returned false.";
    p.observe(&check("testA()"), false, failure);
    p.observe(&check("testB()"), false, failure);
    p.observe(&check("testC()"), true, "");
    assert!(!p.can_finish_inline());
    p.observe(&save, true, "");
    let first = p.rechecks(1);
    assert_eq!(first.len(), 1);
    assert_eq!(operation(&first[0]), operation(&check("testB()")));
    p.observe(&first[0], true, "");
    assert!(p.needs_recheck());
    assert!(p.rechecks(2).is_empty());
    p.observe(&save, true, "");
    let second = p.rechecks(2);
    assert_eq!(second.len(), 1);
    assert_eq!(operation(&second[0]), operation(&check("testA()")));
    p.observe(&second[0], true, "");
    assert!(p.can_finish_inline());
    for i in 0..3 {
        p.observe(&check(&format!("other{i}()")), false, failure);
    }
    for n in [2, 2, 2, 2] {
        p.observe(&save, true, "");
        assert_eq!(p.rechecks(2).len(), n);
    }
    assert!(p.needs_recheck());
}

#[test]
fn plans_track_remaining_outcomes_separately_from_unconfirmed_writes() {
    let mut p = progress::Progress::default();
    let plan =
        |items: Value| json!({"function":{"name":"UpdatePlan","arguments":json!({"remaining":items}).to_string()}});
    let write = |file: &str| json!({"function":{"name":"Write","arguments":json!({"file_path":file}).to_string()}});
    p.observe(&plan(json!(["Check both paths"])), true, "");
    p.skipped(&write("second.js"));
    p.observe(&write("first.js"), true, "");
    assert!(p.pending().contains("second.js") && p.pending().contains("Check both paths"));
    p.observe(&plan(json!([])), false, "");
    assert!(p.pending().contains("Check both paths"));
    p.observe(&plan(json!([])), true, "");
    assert!(!p.can_finish_inline());
    p.observe(&write("./second.js"), true, "");
    assert!(p.requires_check());
    p.observe_parsed("Verify", &json!({"files":["second.js"],"command":"test b"}), true, "");
    assert!(p.pending().contains("first.js"));
    p.observe_parsed("Verify", &json!({"files":["first.js"],"command":"test a"}), true, "");
    assert!(p.can_finish_inline());
    assert!(p.pending().is_empty());
    for invalid in [
        json!({"remaining":[""]}),
        json!({"remaining":["line\nbreak"]}),
        json!({"remaining":["🦀".repeat(41)]}),
        json!({"remaining":vec!["many";9]}),
        json!({"remaining":null}),
    ] {
        assert!(progress::milestones(&invalid).is_err());
    }
}

#[test]
fn skipped_edits_can_be_retried_and_rechecks_follow_actual_saves() {
    let mut g = Guard::default();
    let edit = |n| json!({"function":{"name":"Edit","arguments":json!({"file_path":"x","new_string":format!("{n}")}).to_string()}});
    let check = json!({"function":{"name":"CheckJS","arguments":"{}"}});
    assert!(g.intercept(&[edit(1), edit(2), edit(3)]).is_none());
    g.skipped_tail(1);
    assert!(g.intercept(&[edit(3)]).is_none());
    for i in 4..9 {
        assert!(g.intercept(std::slice::from_ref(&check)).is_none());
        assert!(g.intercept(&[edit(i)]).is_none());
        g.changed_files();
    }
    assert!(g.intercept(&[edit(8)]).is_some());
}

#[tokio::test]
async fn milestones_are_local_only_and_require_editable_access() {
    for access in [Access::Plan, Access::AcceptEdits] {
        let (_root, ctx) = setup(access);
        let tools = work::Tools::new(&ctx).await.unwrap();
        let req = json!({"name":"UpdatePlan","arguments":r#"{"remaining":["Verify a caller"]}"#});
        let result = tools.invoke(&ctx, None, &req).await;
        if access == Access::Plan {
            assert!(result.contains("unavailable"));
        } else {
            assert!(result.starts_with("1 open"));
        }
    }
}

#[test]
fn edit_review_links_only_matching_symbols_in_other_files() {
    let mut p = progress::Progress::default();
    let call = |name: &str, a: Value| json!({"function":{"name":name,"arguments":a.to_string()}});
    let search = call("Grep", json!({"pattern":"process_order"}));
    p.observe(
        &search,
        true,
        "service.rs:1: fn process_order()
cli.rs:2 [run]: process_order()
5: process_order(check_fields)
other.rs:3: process_orders()
no.rs:8: return true",
    );
    assert_eq!(p.related(), "");
    p.observe(&call("Edit",json!({"file_path":"./service.rs","old_string":"return process_order()","new_string":"process_order(check_fields)"})),true,"");
    let text = p.related();
    assert!(
        text.contains("cli.rs:5")
            && !text.contains("cli.rs:2")
            && !text.contains("service.rs")
            && !text.contains("other.rs")
            && !text.contains("no.rs")
    );
    p.observe(&call("Edit", json!({"file_path":"cli.rs"})), true, "");
    assert_eq!(p.related(), "");
}

#[test]
fn cache_usage_is_disjoint_across_stream_updates() {
    let mut stream = wire::Stream::default();
    let mut update = |usage: Value| {
        stream.event(&json!({"usage":usage}), &mut |_| {}).unwrap();
        stream.usage.clone()
    };
    assert_eq!(update(json!({"prompt_tokens":3279})).input, Some(3279));
    for _ in 0..2 {
        let spent = update(json!({"prompt_tokens_details":{"cached_tokens":3264},"completion_tokens":2}));
        assert_eq!((spent.input, spent.cache_read, spent.output), (Some(15), Some(3264), Some(2)));
    }
    let mut stream = wire::Stream::default();
    stream.event(&json!({"usage":{"prompt_tokens":30,"prompt_cache_hit_tokens":12}}), &mut |_| {}).unwrap();
    assert_eq!((stream.usage.input, stream.usage.cache_read), (Some(18), Some(12)));
    let mut stream = wire::Stream::default();
    stream.event(&json!({"usage":{"prompt_tokens":9}}), &mut |_| {}).unwrap();
    assert_eq!((stream.usage.input, stream.usage.cache_read), (Some(9), None));
}

#[test]
fn go_billing_tokens_already_exclude_reads_and_writes() {
    let mut stream = wire::Stream::default();
    stream.event(&json!({"usage":{
        "prompt_tokens":105,"prompt_tokens_details":{"cached_tokens":0},
        "opencode":{"tokens":{"input":20,"cache_read":75,"cache_write_5m":7,"cache_write_1h":3,"output":18,"reasoning":8}}
    }}), &mut |_|{}).unwrap();
    stream.event(&json!({"usage":{"completion_tokens":18}}), &mut |_| {}).unwrap();
    assert_eq!(
        stream.usage,
        Spent { input: Some(20), output: Some(18), cache_read: Some(75), cache_write: Some(10), cost_usd: None }
    );
}

#[test]
fn request_bodies_preserve_wire_format_for_chat_and_anthropic() {
    let go = PROVIDERS.iter().find(|p| p.id == "go").unwrap();
    let ollama = PROVIDERS.iter().find(|p| p.id == "ollama").unwrap();
    let anthropic_p = PROVIDERS.iter().find(|p| p.id == "anthropic").unwrap();
    let tools = vec![json!({
        "type":"function",
        "function":{"name":"Read","description":"Read file","parameters":{"type":"object","properties":{}}}
    })];
    let msgs = vec![
        json!({"role":"user","content":[{"type":"text","text":"inspect"},{"type":"image_url","image_url":{"url":"data:image/png;base64,AAAA"}}]}),
        json!({"role":"assistant","content":"checking","tool_calls":[
            {"type":"function","id":"c1","function":{"name":"Read","arguments":"{\"file_path\":\"a.rs\"}"}},
            {"type":"function","id":"c2","function":{"name":"Read","arguments":"{\"file_path\":\"b.rs\"}"}}
        ]}),
        json!({"role":"tool","tool_call_id":"c1","content":"alpha"}),
        json!({"role":"tool","tool_call_id":"c2","content":"beta"}),
    ];

    let req =
        wire::Request { long_task: true, p: go, key: "k", model: "glm-5.3-flash", session: "s", effort: Some("low") };
    let body: Value = serde_json::from_slice(&req.build_body("sys", &msgs, &tools).unwrap()).unwrap();
    assert_eq!(body["model"], "glm-5.3-flash");
    assert_eq!(body["stream"], true);
    assert_eq!(body["reasoning_effort"], "low");
    assert_eq!(body["stream_options"]["include_usage"], true);
    assert_eq!(body["messages"][0], json!({"role":"system","content":"sys"}));
    assert_eq!(body["messages"].as_array().unwrap().len(), 1 + msgs.len());
    assert_eq!(body["tools"], json!(tools));

    // Final turn omits tools.
    let closed: Value = serde_json::from_slice(&req.build_body("sys", &msgs, &[]).unwrap()).unwrap();
    assert!(closed.get("tools").is_none());

    // Local providers omit stream_options.
    let local = wire::Request { long_task: true, p: ollama, key: "", model: "qwen", session: "s", effort: None };
    let local_body: Value = serde_json::from_slice(&local.build_body("sys", &msgs, &[]).unwrap()).unwrap();
    assert!(local_body.get("stream_options").is_none());
    assert!(local_body.get("reasoning_effort").is_none());

    // Anthropic merges consecutive tool results and translates images and tool schemas.
    let ant = wire::Request {
        long_task: true,
        p: anthropic_p,
        key: "k",
        model: "claude-sonnet-4-6",
        session: "s",
        effort: None,
    };
    let ant_body: Value = serde_json::from_slice(&ant.build_body("sys", &msgs, &tools).unwrap()).unwrap();
    assert_eq!(ant_body["system"], "sys");
    assert_eq!(ant_body["max_tokens"], 64000);
    assert_eq!(ant_body["tools"][0]["name"], "Read");
    assert_eq!(ant_body["tools"][0]["input_schema"]["type"], "object");
    let ant_msgs = ant_body["messages"].as_array().unwrap();
    assert_eq!(ant_msgs.len(), 3);
    assert_eq!(ant_msgs[0]["content"][1]["type"], "image");
    assert_eq!(ant_msgs[0]["content"][1]["source"]["media_type"], "image/png");
    assert_eq!(ant_msgs[0]["content"][1]["source"]["data"], "AAAA");
    assert_eq!(ant_msgs[1]["content"][1]["type"], "tool_use");
    assert_eq!(ant_msgs[1]["content"][1]["input"]["file_path"], "a.rs");
    assert_eq!(ant_msgs[2]["role"], "user");
    assert_eq!(ant_msgs[2]["content"].as_array().unwrap().len(), 2);
    assert_eq!(ant_msgs[2]["content"][0]["tool_use_id"], "c1");
    assert_eq!(ant_msgs[2]["content"][1]["content"], "beta");
}

#[test]
fn stream_parser_handles_escaped_text_nulls_signatures_and_message_stop() {
    let mut s = wire::Stream::default();
    let mut emitted = String::new();
    let chunks = [
        r#"{"id":"1","error":null,"choices":[{"index":0,"delta":{"content":"hi ","reasoning_content":null,"tool_calls":null},"finish_reason":null},{"index":1,"delta":{"content":"ignored"}}],"usage":null}"#,
        r#"{"choices":[{"delta":{"content":"\"there\"\n","tool_calls":[{"index":0,"id":"call_1","extra_content":{"google":{"thought_signature":"sig1"}},"function":{"name":"Read","arguments":"{\"file_path\":"}}]}}]}"#,
        r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"","function":{"arguments":"\"a.rs\"}"}}]},"finish_reason":"tool_calls"}]}"#,
    ];
    for chunk in chunks {
        assert!(!s.event_str(chunk, &mut |t| emitted.push_str(t)).unwrap());
    }
    assert_eq!(emitted, "hi \"there\"\n");
    assert_eq!(s.text, "hi \"there\"\n");
    let (wire, parsed) = s.finish_parsed().unwrap();
    assert_eq!(wire.len(), 1);
    assert_eq!(wire[0]["id"], "call_1");
    assert_eq!(wire[0]["extra_content"]["google"]["thought_signature"], "sig1");
    assert_eq!(parsed[0]["file_path"], "a.rs");

    let mut ant = wire::Stream::default();
    assert!(ant.event_str(r#"{"type":"message_stop"}"#, &mut |_| {}).unwrap());
    assert!(ant.event_str(r#"{"error":{"message":"rate limit"}}"#, &mut |_| {}).is_err());
}

#[test]
fn inline_completion_and_review_order() {
    // A verified CheckJS + final_reply should finish inline immediately.
    let call = json!({"id":"c1","function":{"name":"CheckJS","arguments":r#"{"files":["a.js"],"expression":"true","final_reply":"All good."}"#}});
    let parsed = vec![json!({"files":["a.js"],"expression":"true","final_reply":"All good."})];
    let mut messages = vec![json!({"role":"tool","tool_call_id":"c1","content":"JavaScript check passed."})];
    let mut progress = progress::Progress::default();
    let mut reviewed = false;
    let reply = finalize_batch(
        BatchState { round: 3, saves: 1, access: Access::AcceptEdits, summary_only: false, blocked: false },
        &[call],
        &parsed,
        0,
        &mut messages,
        &mut progress,
        &mut reviewed,
    );
    assert_eq!(reply.as_deref(), Some("All good."));

    // Unverified Edit gets a review reminder without duplicate pending text.
    let edit_call = json!({"id":"e1","function":{"name":"Edit","arguments":r#"{"file_path":"a.js","old_string":"a","new_string":"b","final_reply":"Done"}"#}});
    let edit_parsed = vec![json!({"file_path":"a.js","old_string":"a","new_string":"b","final_reply":"Done"})];
    let mut edit_msgs = vec![json!({"role":"tool","tool_call_id":"e1","content":"Edited one occurrence."})];
    let mut progress = progress::Progress::default();
    progress.observe_parsed("UpdatePlan", &json!({"remaining":["Check edge case"]}), true, "");
    let mut reviewed = false;
    let out = finalize_batch(
        BatchState { round: 3, saves: 1, access: Access::AcceptEdits, summary_only: false, blocked: false },
        &[edit_call],
        &edit_parsed,
        0,
        &mut edit_msgs,
        &mut progress,
        &mut reviewed,
    );
    assert!(out.is_none());
    assert!(reviewed);
    let receipt = edit_msgs[0]["content"].as_str().unwrap();
    assert!(receipt.contains("Review before finishing."));
    assert_eq!(receipt.matches("Open milestones (data):").count(), 1);

    // Blocked batch appends pending once, not twice.
    let fail_call = json!({"id":"f1","function":{"name":"Edit","arguments":r#"{"file_path":"a.js"}"#}});
    let fail_parsed = vec![json!({"file_path":"a.js"})];
    let mut fail_msgs = vec![json!({"role":"tool","tool_call_id":"f1","content":"Error: failed"})];
    let mut progress = progress::Progress::default();
    progress.observe_parsed("Edit", &fail_parsed[0], false, "Error: failed");
    let mut reviewed = false;
    assert!(
        finalize_batch(
            BatchState { round: 3, saves: 0, access: Access::AcceptEdits, summary_only: false, blocked: true },
            &[fail_call],
            &fail_parsed,
            0,
            &mut fail_msgs,
            &mut progress,
            &mut reviewed,
        )
        .is_none()
    );
    let text = fail_msgs[0]["content"].as_str().unwrap();
    assert_eq!(text.matches("Failed or skipped writes (data):").count(), 1);
}

#[test]
fn progress_normalizes_dot_slash_paths_in_review() {
    let mut p = progress::Progress::default();
    p.observe_parsed("Read", &json!({"file_path":"./src/a.rs"}), true, "");
    p.observe_parsed("Read", &json!({"file_path":"src/b.rs"}), true, "");
    p.observe_parsed("Edit", &json!({"file_path":"src/a.rs"}), true, "");
    let review = p.review();
    assert!(review.contains(r#"Recent native edits (data): ["src/a.rs"]"#));
    assert!(review.contains(r#"Read without native edits: ["src/b.rs"]"#));
}

#[tokio::test]
async fn edit_hint_reports_duplicate_lines_and_falls_back_to_matching_anchor() {
    let (_root, ctx) = setup(Access::AcceptEdits);
    let t = work::Tools::new(&ctx).await.unwrap();
    fs::write(ctx.cwd.join("code.rs"), "fn alpha() {\n    let x = 1;\n}\nfn beta() {\n    let x = 1;\n}\n").unwrap();
    let call = |a: Value| json!({"name":"Edit","arguments":a.to_string()});

    let dup = t
        .invoke(&ctx, None, &call(json!({"file_path":"code.rs","old_string":"let x = 1;","new_string":"let x = 2;"})))
        .await;
    assert!(dup.contains("Multiple matches start at lines 2, 5."));

    // Longest line has a typo, second line matches verbatim: still surfaces the file excerpt.
    let miss = t
        .invoke(
            &ctx,
            None,
            &call(json!({
                "file_path":"code.rs",
                "old_string":"fn alpha_typo_with_very_long_name() {\n    let x = 1;\n}",
                "new_string":"fn alpha() {}"
            })),
        )
        .await;
    assert!(miss.contains("Current file excerpt (data):") && miss.contains("fn alpha()"));
}

#[tokio::test]
async fn search_skips_binary_files_and_preserves_nested_link_and_secret_guards() {
    let (_root, ctx) = setup(Access::Plan);
    let t = work::Tools::new(&ctx).await.unwrap();
    fs::create_dir_all(ctx.cwd.join("sub")).unwrap();
    fs::write(ctx.cwd.join("sub/code.rs"), "fn token_name() {}\n// token_name again").unwrap();
    fs::write(ctx.cwd.join("sub/icon.png"), b"\x89PNG\r\n\x1a\ntoken_name").unwrap();
    fs::write(ctx.cwd.join("sub/.env.prod"), "token_name").unwrap();
    #[cfg(unix)]
    {
        fs::write(ctx.cwd.join("sub/linked_target.rs"), "token_name").unwrap();
        fs::hard_link(ctx.cwd.join("sub/linked_target.rs"), ctx.cwd.join("sub/hard.rs")).unwrap();
        std::os::unix::fs::symlink(ctx.cwd.join("sub/code.rs"), ctx.cwd.join("sub/sym.rs")).unwrap();
    }
    let call = |name: &str, a: Value| json!({"name":name,"arguments":a.to_string()});
    let grep =
        t.invoke(&ctx, None, &call("Grep", json!({"pattern":"token_name","regex":false}))).await.replace('\\', "/");
    assert_eq!(grep, "sub/code.rs:1: fn token_name() {}\n2: // token_name again");
    let refs = t.invoke(&ctx, None, &call("References", json!({"symbol":"token_name"}))).await.replace('\\', "/");
    assert!(refs.contains("sub/code.rs:1: fn token_name() {}"));
    assert!(
        !refs.contains("icon.png")
            && !refs.contains(".env.prod")
            && !refs.contains("hard.rs")
            && !refs.contains("sym.rs")
    );
    let glob = t.invoke(&ctx, None, &call("Glob", json!({"pattern":"sub/*"}))).await.replace('\\', "/");
    assert!(glob.contains("sub/code.rs") && glob.contains("sub/icon.png"));
    assert!(!glob.contains(".env.prod") && !glob.contains("hard.rs") && !glob.contains("sym.rs"));
}

#[test]
fn productive_work_survives_many_compactions() {
    let mut p = progress::Progress::default();
    let mut messages = vec![json!({"role":"user","content":[{"type":"text","text":"original"}]})];
    let original = messages[0].clone();
    p.observe_parsed("UpdatePlan", &json!({"remaining":["Verify the result"]}), true, "");
    p.observe_parsed("Bash", &json!({"command":"private command"}), false, "sensitive output");
    for i in 1..=240 {
        p.begin_batch();
        let page = format!("page {i}");
        p.observe_parsed("Read", &json!({"file_path":"source"}), true, &page);
        messages.push(json!({"role":"assistant","tool_calls":[{"id":i}],"reasoning_content":"x".repeat(8192)}));
        messages.push(json!({"role":"tool","tool_call_id":i,"content":page}));
        compact_history(&mut messages);
        assert_eq!(p.stagnant_batches(), 0);
        assert!(messages.len() < 50);
        assert_eq!(messages[0], original);
        assert_eq!(messages.last().unwrap()["content"], page);
        for pair in messages[1..].chunks(2) {
            assert_eq!(pair[0]["tool_calls"][0]["id"], pair[1]["tool_call_id"]);
        }
    }
    let saved = p.memory().summary();
    assert_eq!(p.visible_plan().len(), 1);
    assert!(saved.contains("Verify the result") && saved.contains("unresolved"));
    assert!(!saved.contains("private") && !saved.contains("sensitive"));
}

#[test]
fn plan_churn_and_empty_searches_are_not_progress() {
    let mut p = progress::Progress::default();
    for i in 1..=10 {
        p.begin_batch();
        p.observe_parsed("Grep", &json!({"pattern":i}), true, "No matches.");
        p.observe_parsed("UpdatePlan", &json!({"remaining":[format!("attempt {i}")]}), true, "ok");
        assert_eq!(p.stagnant_batches(), i);
    }
    p.begin_batch();
    p.observe_parsed("Read", &json!({"file_path":"src.rs"}), true, "source");
    assert_eq!(p.stagnant_batches(), 0);
}

#[test]
fn connected_servers_hide_echoed_credentials() {
    let (_root, mut ctx) = setup(Access::AcceptEdits);
    let key = "fake\"key\\with\nescapes";
    ctx.servers.push(crate::tools::servers::Given {
        name: "test".into(),
        transport: lumen_proto::McpTransport::Http,
        url: Some("http://localhost".into()),
        command: None,
        args: vec![],
        env: vec![],
        headers: vec![
            ("X-Test".into(), key.into(), true),
            ("Authorization".into(), "Bearer fake-header".into(), false),
        ],
    });
    let raw = format!("{} {key} fake-header Bearer fake-header", json!(key));
    assert_eq!(private::scrub(&ctx, None, raw), "\"[hidden]\" [hidden] [hidden] [hidden]");
}

#[cfg(unix)]
#[test]
fn env_file_rejects_links_and_protected_ancestors() {
    let (root, ctx) = setup(Access::AcceptEdits);
    let src = root.0.join("target");
    fs::write(&src, "unchanged").unwrap();
    std::os::unix::fs::symlink(&src, ctx.cwd.join(".env.link")).unwrap();
    fs::hard_link(&src, ctx.cwd.join(".env.hard")).unwrap();
    for path in [".env.link", ".env.hard", ".git/.env", "../.env", ".ssh/.env"] {
        assert!(work::checked_env_path(&ctx.cwd, path).is_err(), "{path}");
    }
    assert!(work::checked_env_path(&ctx.cwd, "sub/.env.local").is_ok());
    assert!(work::checked_path(&ctx.cwd, "sub/.env.local").is_err());
}

#[test]
fn verification_belongs_to_the_last_version_of_each_reported_file() {
    let mut p = progress::Progress::default();
    for name in ["lib.rs", "tests.rs", "util.rs"] {
        p.observe_parsed("Read", &json!({"file_path":name}), true, "content");
    }
    assert!(p.visible_plan().is_empty());
    assert!(p.memory().summary().contains("lib.rs"));
    let edit = json!({"file_path":"lib.rs"});
    p.observe_parsed("Edit", &edit, true, "Edited one occurrence.");
    let test = json!({"command":"cargo test","files":["./lib.rs"]});
    p.observe_parsed("Verify", &test, false, "failure");
    assert!(p.visible_plan().is_empty());
    p.observe_parsed("UpdatePlan", &json!({"remaining":[]}), true, "");
    p.observe_parsed("Verify", &json!({"command":"cargo check","files":["util.rs"]}), true, "");
    assert!(!p.can_finish_inline());
    p.observe_parsed("Verify", &test, true, "");
    assert!(p.can_finish_inline());
    p.observe_parsed("Edit", &edit, true, "Edited one occurrence.");
    assert!(!p.can_finish_inline());
    p.redirect();
    assert!(p.requires_check());
}

#[test]
fn steering_survives_compaction_with_the_original_task_and_attachments() {
    let mut history = vec![json!({"role":"user","content":"initial"})];
    let change = json!({"role":"user","content":[{"type":"text","text":"new scope"},{"type":"image_url","image_url":{"url":"test-image"}}]});
    history.push(change.clone());
    for n in 0..45 {
        history.push(json!({"role":"assistant","content":format!("{n}")}));
    }
    assert!(compact_history(&mut history));
    retain_direction(&mut history, &[change]);
    let data = history[0]["content"].as_array().unwrap();
    assert_eq!(data[0]["text"], "initial");
    assert_eq!(data[2]["text"], "new scope");
    assert_eq!(data[3]["image_url"]["url"], "test-image");
}

#[tokio::test]
async fn analysis_and_verification_follow_command_permissions() {
    for level in [Access::Plan, Access::AcceptEdits] {
        let (_root, ctx) = setup(level);
        let tools = work::Tools::new(&ctx).await.unwrap();
        for name in ["Semantic", "Verify"] {
            let (ok, _) = tools
                .run_tool_parsed(
                    &ctx,
                    None,
                    name,
                    &json!({"command":"exit 0","files":["a.py"],"file_path":"a.py","line":1,"column":1}),
                )
                .await;
            assert!(!ok);
        }
    }
}

#[test]
fn denial_does_not_request_another_run_or_clear_a_real_failure() {
    let mut p = progress::Progress::default();
    let args = json!({"command":"test x","files":["a.rs"]});
    p.observe_parsed("Bash", &args, false, "Error: No such secret in this run. Use request_secret first.");
    assert!(!p.needs_recheck());
    p.observe_parsed("Verify", &args, false, "Error: exit status: 1");
    p.observe_parsed("Verify", &args, false, "Error: Command denied.");
    assert!(p.needs_recheck());
}

#[test]
fn scoped_test_selection_respects_packages_and_paths() {
    let (_root, ctx) = setup(Access::FullAccess);
    let at = &ctx.cwd;
    for name in [
        "mod/Cargo.toml",
        "mod/src/order.rs",
        "mod/tests/order.rs",
        "nested/go.mod",
        "nested/core/thing.go",
        "pkg/src/box.py",
        "pkg/tests/test_box.py",
        "pkg/pyproject.toml",
        "java/pom.xml",
        "java/src/Price.java",
        "ios/Package.swift",
        "ios/Sources/Log.swift",
        "native/CMakeLists.txt",
        "native/build/CTestTestfile.cmake",
        "native/include/log.hpp",
        "ui/a.test.ts",
        "ui/a.ts",
        "ui/package.json",
        "unrelated.ts",
        "evil;touch.ts",
    ] {
        let file = at.join(name);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, if name.ends_with("package.json") { r#"{"scripts":{"test":"vitest run"}}"# } else { "" })
            .unwrap();
    }
    for (file, expected) in [
        ("mod/src/order.rs", "cd ./mod && cargo test --test order"),
        ("nested/core/thing.go", "cd ./nested/core && go test ."),
        ("pkg/src/box.py", "cd ./pkg && python -m pytest -q ./tests/test_box.py"),
        ("ios/Sources/Log.swift", "cd ./ios && swift test"),
        ("java/src/Price.java", "cd ./java && mvn test"),
        ("native/include/log.hpp", "cd ./native && ctest --test-dir build --output-on-failure --no-tests=error"),
        ("ui/a.ts", "cd ./ui && npm test -- ./a.test.ts"),
    ] {
        assert_eq!(selection::select(at, &[json!(file)]).as_deref(), Some(expected));
    }
    for bad in ["unrelated.ts", "evil;touch.ts", "../escape.rs", "missing.go", "/tmp/pkg.rs", ".env"] {
        assert_eq!(selection::select(at, &[json!(bad)]), None);
    }
}

#[test]
fn saved_state_restores_checks_without_raw_outputs_or_commands() {
    let mut p = progress::Progress::default();
    p.observe_parsed("Read", &json!({"file_path":"main.rs"}), true, "raw source content");
    p.observe_parsed("Grep", &json!({"pattern":"parse"}), true, "main.rs:3: fn parse(secret_arg: Hidden) {");
    p.observe_parsed("UpdatePlan", &json!({"remaining":["Exercise the consumer"]}), true, "");
    p.observe_parsed("Edit", &json!({"file_path":"main.rs"}), true, "Edited one occurrence.");
    p.observe_parsed(
        "Semantic",
        &json!({"file_path":"consumer.rs"}),
        true,
        r#"{"definitions":["api.rs:7:8"],"hover":"private hover text"}"#,
    );
    let memory = p.memory();
    let data = memory.summary();
    assert!(data.contains("main.rs:3") && data.contains("Exercise the consumer"));
    assert!(data.contains("api.rs:7:8") && !data.contains("private hover"));
    assert!(!data.contains("secret_arg") && !data.contains("raw source"));
    let mut restored = progress::Progress::default();
    restored.restore(memory);
    assert!(restored.requires_check());
    restored.observe_parsed("Verify", &json!({"command":"cargo test","files":["main.rs"]}), true, "");
    assert!(!restored.can_finish_inline());
    restored.observe_parsed("UpdatePlan", &json!({"remaining":[]}), true, "");
    assert!(restored.can_finish_inline());
}

#[test]
fn automatic_test_failures_remain_scoped() {
    let mut p = progress::Progress::default();
    let test = |f: &str| json!({"command":"auto","files":[f]});
    p.observe_parsed("Verify", &test("first.py"), false, "test failed");
    p.observe_parsed("Verify", &test("other.py"), true, "");
    assert!(p.needs_recheck());
    p.observe_parsed("Verify", &test("first.py"), true, "");
    assert!(!p.needs_recheck());
}

// Exercise the language-server transport even on CI with no SDKs installed.
#[cfg(unix)]
#[tokio::test]
async fn semantic_servers_use_utf16_framing_and_filter_outside_results() {
    use std::os::unix::fs::PermissionsExt;
    let (_root, mut ctx) = setup(Access::FullAccess);
    let (_live, stop) = tokio::sync::watch::channel(false);
    ctx.stop = stop;
    ctx.search.path = Some(ctx.cwd.clone().into_os_string());
    let tools = work::Tools::new(&ctx).await.unwrap();
    for (ext, server, lang) in [
        ("rs", "rust-analyzer", "rust"),
        ("go", "gopls", "go"),
        ("java", "jdtls", "java"),
        ("cpp", "clangd", "cpp"),
        ("swift", "sourcekit-lsp", "swift"),
    ] {
        let binary = ctx.cwd.join(server);
        let fixture = r#"#!/usr/bin/env python3
import sys,json
def send(msg):
    raw=json.dumps(dict(jsonrpc='2.0',**msg)).encode()
    sys.stdout.buffer.write(('Content-Length: %d\r\n\r\n'%len(raw)).encode()+raw)
    sys.stdout.flush()
while True:
    header=sys.stdin.buffer.readline()
    if not header: break
    size=int(header.split(b':')[1])
    assert sys.stdin.buffer.readline()==b'\r\n'
    data=json.loads(sys.stdin.buffer.read(size))
    m=data.get('method')
    if m=='textDocument/didOpen':
        doc=data['params']['textDocument']
        assert doc['languageId']=='LANG'
        uri=doc['uri']
    if not m:
        assert not data['result']['applied']
        continue
    if 'id' not in data: continue
    if m=='initialize': result={'capabilities':{}}
    else:
        assert data['params']['position']=={'line':0,'character':3}
        if m=='textDocument/definition':
            send(dict(id=8,method='workspace/applyEdit',params={}))
        start={'start':{'line':0,'character':3}}
        result=[dict(uri=uri,range=start),dict(uri='file:///other/external',range=start)]
    send(dict(id=data['id'],result=result))
"#;
        fs::write(&binary, fixture.replace("LANG", lang)).unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
        let file = format!("unicode.{ext}");
        fs::write(ctx.cwd.join(&file), "🌍 symbol").unwrap();
        let (ok, answer) =
            tools.run_tool_parsed(&ctx, None, "Semantic", &json!({"file_path":file,"line":1,"column":3})).await;
        assert!(ok, "{server}: {answer}");
        assert!(answer.contains(&format!("{file}:1:4")) && !answer.contains("external"));
    }
}

#[test]
fn windows_rejects_ambiguous_mkdir_before_it_can_create_flags_or_commands() {
    assert!(work::shell_hint(true).contains("cmd.exe"));
    for cmd in [
        "mkdir -p site",
        "mkdir site; ls -la",
        "md site ls -l",
        "cd sub && MKDIR a; ls -la",
        "mkdir site 0 -l -la ls",
        "mkdir \"new folder\"; ls",
    ] {
        let err = work::check_cmd(cmd).unwrap_err();
        let mut p = progress::Progress::default();
        p.observe_parsed("Bash", &json!({"command":cmd}), false, &format!("Error: {err}"));
        assert!(p.can_finish_inline());
    }
    for cmd in ["mkdir site", "md \"new folder\"", "mkdir site && dir", "echo hello", "cargo test --all"] {
        assert!(work::check_cmd(cmd).is_ok(), "{cmd}");
    }
}

#[tokio::test]
async fn windows_edits_accept_lf_but_preserve_bom_crlf_and_ambiguity_guards() {
    let (_root, ctx) = setup(Access::AcceptEdits);
    let tools = work::Tools::new(&ctx).await.unwrap();
    let path = ctx.cwd.join("code.txt");
    let edit = |old: &str, new: &str| json!({"name":"Edit","arguments":json!({"file_path":"code.txt","old_string":old,"new_string":new}).to_string()});
    fs::write(&path, "\u{feff}one\r\ntwo\r\nend\r\n").unwrap();
    let read = json!({"name":"Read","arguments":json!({"file_path":"code.txt"}).to_string()});
    assert!(tools.invoke(&ctx, None, &read).await.starts_with("[File format: CRLF,"));
    assert!(tools.invoke(&ctx, None, &edit("one\ntwo", "A\nB")).await.starts_with("Edited"));
    assert_eq!(fs::read_to_string(&path).unwrap(), "\u{feff}A\r\nB\r\nend\r\n");
    let before = "a\r\nb\r\na\r\nb";
    fs::write(&path, before).unwrap();
    assert!(tools.invoke(&ctx, None, &edit("a\nb", "new")).await.starts_with("Error"));
    assert_eq!(fs::read_to_string(&path).unwrap(), before);
}

#[test]
fn long_memory_is_valid_json_and_preserves_pending_checks_before_reads() {
    let mut p = progress::Progress::default();
    for i in 0..12 {
        p.observe_parsed("Read", &json!({"file_path":format!("{}-{i}","🦀".repeat(124))}), true, "read");
    }
    p.observe_parsed("Write", &json!({"file_path":"important.rs"}), true, "saved");
    let summary = p.memory().summary();
    assert!(summary.len() <= 4000);
    let result: Value = serde_json::from_str(&summary).unwrap();
    assert_eq!(result["unchecked"], json!(["important.rs"]));
    assert!(result["inspected"].as_array().unwrap().len() < 8);
}

#[test]
fn provider_adapters_preserve_only_supported_settings() {
    for provider in PROVIDERS {
        let model = provider.defaults.split(',').next().unwrap_or_default();
        let req = wire::Request {
            long_task: true,
            p: provider,
            model,
            key: "not-serialized",
            session: "fixture",
            effort: None,
        };
        let body: Value =
            serde_json::from_slice(&req.build_body("sys", &[json!({"role":"user","content":"Hello"})], &[]).unwrap())
                .unwrap();
        for k in ["reasoning_effort", "output_config", "thinking", "tools"] {
            assert!(body.get(k).is_none(), "{k} unexpectedly sent for {}", provider.id);
        }
        assert!(!body.to_string().contains("not-serialized"));
        assert_eq!(body["stream"], true);
        if let Some(levels) = efforts(provider.id, model) {
            assert!(levels.iter().any(|s| s == "high"));
            let set = wire::Request { effort: Some("high"), ..req };
            let body: Value = serde_json::from_slice(&set.build_body("sys", &[], &[]).unwrap()).unwrap();
            if provider.id == "anthropic" {
                assert_eq!(body["thinking"]["type"], "adaptive");
                assert_eq!(body["output_config"]["effort"], "high");
                assert_eq!(body["cache_control"]["type"], "ephemeral");
            } else {
                assert_eq!(body["reasoning_effort"], "high");
            }
        }
    }
    assert!(efforts("openai", "unknown").is_none());
}

#[test]
fn anthropic_round_trip_keeps_signed_blocks_and_tool_errors_private() {
    let mut s = wire::Stream::default();
    let mut visible = String::new();
    for v in [
        json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"private"}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"sig"}}),
        json!({"type":"content_block_start","index":1,"content_block":{"type":"text","text":"I’ll "}}),
        json!({"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"check."}}),
        json!({"type":"content_block_start","index":2,"content_block":{"type":"redacted_thinking","data":"opaque"}}),
        json!({"type":"content_block_start","index":3,"content_block":{"type":"tool_use","name":"Read","id":"c","input":{"file_path":"dir"}}}),
        json!({"type":"message_delta","delta":{"stop_reason":"tool_use"}}),
    ] {
        s.event(&v, &mut |t| visible.push_str(t)).unwrap();
    }
    assert_eq!(visible, "I’ll check.");
    let calls = s.finish().unwrap();
    let mut history =
        [s.assistant("anthropic", &calls), json!({"role":"tool","tool_call_id":"c","content":"Error: File missing"})];
    let req = wire::Request {
        long_task: true,
        p: PROVIDERS.iter().find(|p| p.id == "anthropic").unwrap(),
        model: "claude-sonnet-4-6",
        key: "",
        session: "s",
        effort: Some("high"),
    };
    let payload: Value = serde_json::from_slice(&req.build_body("s", &history, &[]).unwrap()).unwrap();
    let blocks = &payload["messages"][0]["content"];
    assert_eq!(blocks[0], json!({"type":"thinking","signature":"sig","thinking":"private"}));
    assert_eq!(blocks[1]["text"], visible);
    assert_eq!(blocks[2]["data"], "opaque");
    assert_eq!(blocks[3]["input"]["file_path"], "dir");
    assert_eq!(payload["messages"][1]["content"][0]["is_error"], true);
    wire::clear_model_state(&mut history);
    let sent = req.build_body("s", &history, &[]).unwrap();
    let text = String::from_utf8(sent).unwrap();
    assert!(!text.contains("private") && !text.contains("opaque"));
    assert!(text.contains("tool_use") && text.contains("File missing"));
}

#[test]
fn ordered_router_details_and_conflicting_ids() {
    let mut s = wire::Stream::default();
    let blocks = [
        json!({"type":"reasoning.encrypted","data":"a","index":0}),
        json!({"type":"reasoning.text","text":"b","index":1}),
    ];
    for b in &blocks {
        s.event(&json!({"choices":[{"delta":{"reasoning":"hidden","reasoning_details":[b]}}]}), &mut |_| panic!())
            .unwrap();
    }
    s.event(&json!({"choices":[{"delta":{"tool_calls":[{"id":"read","function":{"name":"LS","arguments":"{}"}}]},"finish_reason":"tool_calls"}]}),&mut |_|panic!()).unwrap();
    let calls = s.finish().unwrap();
    let msg = s.assistant("router", &calls);
    assert_eq!(msg["reasoning_details"], json!(blocks));
    assert!(msg.get("reasoning").is_none());
    let mut other = wire::Stream::default();
    other.event(&json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"first"}]}}]}), &mut |_| panic!()).unwrap();
    assert!(
        other
            .event(&json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"different"}]}}]}), &mut |_| panic!())
            .is_err()
    );
}

#[tokio::test]
async fn saved_change_replays_do_not_duplicate_insertions_or_cycle_versions() {
    let (_root, ctx) = setup(Access::AcceptEdits);
    let t = work::Tools::new(&ctx).await.unwrap();
    let path = ctx.cwd.join("text.txt");
    let call = |name: &str, a: Value| json!({"name":name,"arguments":a.to_string()});
    let write = call("Write", json!({"file_path":"text.txt","content":"anchor"}));
    assert!(t.invoke(&ctx, None, &write).await.starts_with("Created file."));
    let edit = |old: &str, new: &str| call("Edit", json!({"file_path":"text.txt","old_string":old,"new_string":new}));
    let insert = edit("anchor", "anchor!");
    assert!(t.invoke(&ctx, None, &insert).await.starts_with("Edited one occurrence."));
    let _ = t.invoke(&ctx, None, &call("Read", json!({"file_path":"text.txt"}))).await;
    assert_eq!(t.invoke(&ctx, None, &insert).await, work::ALREADY_APPLIED);
    assert_eq!(fs::read_to_string(&path).unwrap(), "anchor!");
    assert!(t.invoke(&ctx, None, &write).await.starts_with("Error: This file was already saved"));
    let undo = edit("anchor!", "anchor");
    assert!(t.invoke(&ctx, None, &undo).await.starts_with("Edited"));
    assert!(t.invoke(&ctx, None, &insert).await.starts_with("Edited"));
    assert!(t.invoke(&ctx, None, &undo).await.starts_with("Error: Edit stopped"));
    assert_eq!(fs::read_to_string(&path).unwrap(), "anchor!");
    t.redirect();
    assert!(t.invoke(&ctx, None, &undo).await.starts_with("Edited"));
    fs::write(&path, "another change").unwrap();
    assert!(t.invoke(&ctx, None, &undo).await.starts_with("Error:"));
    assert!(t.invoke(&ctx, None, &write).await.starts_with("Error:"));
    assert_eq!(fs::read_to_string(&path).unwrap(), "another change");
}

#[test]
fn compatible_tool_arguments_never_silently_fall_back_to_empty_input() {
    let call = |args: Value| json!({"choices":[{"message":{"tool_calls":[{"id":"run","function":{"name":"Read","arguments":args}}]},"finish_reason":"tool_calls"}]});
    let mut s = wire::Stream::default();
    s.event(&call(json!({"file_path":"a"})), &mut |_| panic!()).unwrap();
    assert_eq!(s.finish_parsed().unwrap().1[0]["file_path"], "a");
    for bad in [json!(true), json!(42), json!(["x"])] {
        let mut s = wire::Stream::default();
        assert!(s.event(&call(bad), &mut |_| panic!()).is_err());
    }
}
