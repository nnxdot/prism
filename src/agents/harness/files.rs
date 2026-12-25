// Remember fingerprints only, independently of conversation compaction.
// A repeated insertion can still match its original anchor after it succeeded.
type Digest = [u8; 32];
#[derive(Default)]
struct SavedEdits(std::collections::VecDeque<(PathBuf, Digest, Digest, Digest)>);
impl SavedEdits {
    fn applied(&self, path: &Path, old: Digest, new: Digest, current: Digest) -> bool {
        self.0
            .iter()
            .rev()
            .find(|(p, _, _, _)| p == path)
            .is_some_and(|(_, a, b, after)| (*a, *b, *after) == (old, new, current))
    }
    fn cycling(&self, path: &Path, current: Digest, next: Digest) -> bool {
        let mut history = self.0.iter().rev().filter(|(p, _, _, _)| p == path).map(|(_, _, _, digest)| *digest);
        // Allow a rollback. Stop a second back-and-forth on the same bytes.
        history.next() == Some(current) && history.next() == Some(next) && history.next() == Some(current)
    }
    fn record(&mut self, path: PathBuf, old: Digest, new: Digest, after: Digest) {
        if self.0.len() == 256 {
            self.0.pop_front();
        }
        self.0.push_back((path, old, new, after));
    }
}
pub(super) const ALREADY_APPLIED: &str = "Already saved this change. No new bytes written. Do not rewrite it. Use the saved file for verification or preview.";

fn spec(name: &str, desc: &str, keys: &[&str]) -> Value {
    let properties = keys.iter().map(|k| (k.to_string(), json!({"type":"string"}))).collect::<serde_json::Map<_, _>>();
    json!({"type":"function","function":{"name":name,"description":desc,"parameters":{"type":"object","properties":properties,"required":keys,"additionalProperties":false}}})
}
fn clip(mut s: String, limit: usize) -> String {
    if s.len() > limit {
        crate::util::cap_bytes(&mut s, limit);
        s.push_str("\n[truncated]")
    }
    s
}
fn is_protected_component(name: &OsStr) -> bool {
    let s = name.to_string_lossy();
    s.contains(':')
        || s.eq_ignore_ascii_case(".git")
        || s.get(..4).is_some_and(|p| p.eq_ignore_ascii_case(".env"))
        || s.eq_ignore_ascii_case(".ssh")
        || s.eq_ignore_ascii_case(".aws")
        || s.eq_ignore_ascii_case(".gnupg")
        || s.eq_ignore_ascii_case(".npmrc")
}
fn is_binary_ext(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(OsStr::to_str) else {
        return false;
    };
    const BINARY: &[&str] = &[
        "png", "jpg", "jpeg", "gif", "webp", "ico", "icns", "pdf", "zip", "gz", "tgz", "xz", "zst", "woff", "woff2",
        "ttf", "otf", "wasm", "pyc", "class", "jar", "so", "dylib", "dll", "exe", "mp3", "mp4", "mov", "wav", "flac",
        "dmg",
    ];
    BINARY.iter().any(|b| ext.eq_ignore_ascii_case(b))
}
// Validate every ancestor again for each entry. Queued directories can
// change after discovery while other processes modify the workspace.
pub(super) fn checked_path(base: &Path, path: &str) -> Result<PathBuf, String> {
    validate_path(base, path, false)
}
pub(super) fn checked_env_path(base: &Path, path: &str) -> Result<PathBuf, String> {
    validate_path(base, path, true)
}
fn validate_path(base: &Path, path: &str, env: bool) -> Result<PathBuf, String> {
    let mut out = base.to_path_buf();
    for c in Path::new(path).components() {
        match c {
            Component::CurDir => continue,
            Component::Normal(s) => {
                if is_protected_component(s)
                    && !(env && out.join(s) == base.join(path) && s.to_string_lossy().starts_with(".env"))
                {
                    return Err("Protected path".into());
                }
                out.push(s);
                match out.symlink_metadata() {
                    Ok(m) if m.is_symlink() || (!m.is_dir() && !m.is_file()) => {
                        return Err("Links and special files are not allowed".into());
                    }
                    #[cfg(unix)]
                    Ok(m) if m.is_file() && std::os::unix::fs::MetadataExt::nlink(&m) > 1 => {
                        return Err("Hard links are not allowed".into());
                    }
                    Ok(_) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(_) => return Err("Path unavailable".into()),
                }
            }
            _ => return Err("Use project-relative paths only".into()),
        }
    }
    Ok(out)
}
pub(super) fn text(path: &Path) -> Result<String, String> {
    let m = path.metadata().map_err(|_| "File not found")?;
    if !m.is_file() || m.len() > 2_000_000 {
        return Err("Not a regular file under 2 MB.".into());
    }
    fs::read_to_string(path).map_err(|_| "Could not read UTF-8 text.".into())
}
// Evaluate only explicit checks in a fresh, memory-limited QuickJS runtime with
// no host bindings, file access, network, module loader or process API.
fn check_js(source: &str, expression: &str) -> Result<(), String> {
    let rt = rquickjs::Runtime::new().map_err(|_| "Cannot start JS runtime")?;
    rt.set_memory_limit(16 * 1024 * 1024);
    let start = Instant::now();
    rt.set_interrupt_handler(Some(Box::new(move || start.elapsed() > Duration::from_millis(250))));
    let realm = rquickjs::Context::full(&rt).map_err(|_| "Cannot start check")?;
    realm.with(|c| {
        // Report the failing assertion without exposing host bindings or
        // returning arbitrary values as success. Error text is tool data.
        let diagnostic = |stage: &str| {
            if start.elapsed() >= Duration::from_millis(250) {
                return format!("{stage} timed out. File unchanged.");
            }
            let caught = c.catch();
            let detail = caught.as_object().and_then(|obj| obj.get::<_, String>("message").ok())
                .or_else(||caught.as_string()?.to_string().ok())
                .filter(|s| !s.trim().is_empty())
                .map(|s| format!(" Diagnostic (data): {}",clip(s,480))).unwrap_or_default();
            format!("{stage} failed. File unchanged.{detail}")
        };
        c.eval::<(), _>(source).map_err(|_| diagnostic("Standalone JS load"))?;
        match c.eval::<rquickjs::Value<'_>, _>(expression) {
            Ok(value) if value.as_bool()==Some(true) => Ok(()),
            Ok(value) if value.as_bool()==Some(false) => Err("Check returned false. Isolate the failing case or throw an Error with the expected and actual values. File unchanged.".into()),
            Ok(_) => Err("Check must return a boolean. File unchanged.".into()),
            Err(_) => Err(diagnostic("Check")),
        }
    })
}
fn search_pattern(needle: &str, glob: bool, mode: Option<bool>) -> Result<regex::Regex, String> {
    if needle.is_empty() || needle.len() > 2048 {
        return Err("Enter a pattern of 1–2048 bytes.".into());
    }
    let compile = |pattern: &str| {
        regex::RegexBuilder::new(pattern).multi_line(true).size_limit(1 << 20).dfa_size_limit(1 << 20).build()
    };
    let invalid = "Invalid pattern. Try a simpler expression or use literal text.";
    if glob {
        let escaped = regex::escape(needle);
        let prefix = if needle.contains('/') { "^" } else { "(?:^|/)" };
        let pattern =
            escaped.replace(r"\*\*/", "(?:.*/)?").replace(r"\*\*", ".*").replace(r"\*", "[^/]*").replace(r"\?", "[^/]");
        return compile(&format!("{prefix}{pattern}$")).map_err(|_| invalid.into());
    }
    // Models often send alternations and escaped characters without a flag.
    // Keep ordinary code, punctuation and function calls literal by default.
    if mode.unwrap_or_else(|| needle.contains(['|', '\\', '^', '$', '*'])) {
        match compile(needle) {
            Ok(re) => return Ok(re),
            Err(_) if mode == Some(true) => return Err(invalid.into()),
            Err(_) => {}
        }
    }
    compile(&regex::escape(needle)).map_err(|_| invalid.into())
}

// Bound the input carried into every later model turn, including for
// open-ended ranges. Keep complete lines unless one line exceeds a page.
const PAGE: usize = 6144;
fn read_page(data: &str, start: usize, end: usize, offset: usize) -> Result<String, String> {
    if start == 0 || end < start {
        return Err("Invalid line range.".into());
    }
    let mut out = String::with_capacity(data.len().min(PAGE + 64));
    let mut rows = data.split_inclusive('\n').skip(start - 1).take(end - start + 1).enumerate().peekable();
    while let Some((i, source)) = rows.next() {
        let at = if i == 0 { offset } else { 0 };
        let part = source.get(at..).ok_or("Invalid byte offset on first line.")?;
        if out.len() + part.len() > PAGE {
            let mut next = 0;
            if out.is_empty() {
                let n = utf8_end(part, PAGE);
                out.push_str(&part[..n]);
                next = at + n;
            }
            let _ = write!(out, "\n[More: start_line {}, byte_offset {next}]", start + i);
            return Ok(out);
        }
        out.push_str(part);
        if rows.peek().is_none() && (start != 1 || end != usize::MAX) && out.ends_with('\n') {
            out.pop();
            if out.ends_with('\r') {
                out.pop();
            }
        }
    }
    Ok(out)
}

fn search_page(found: Vec<String>) -> String {
    let cap = found.iter().map(|s| s.len() + 1).sum::<usize>().min(4672);
    let mut out = String::with_capacity(cap);
    for line in found {
        if out.len() + line.len() > 4608 {
            out.push_str("\n[More results omitted. Narrow the path or pattern.]");
            break;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&line);
    }
    out
}

fn search_file(rel: &str, source: &str, needle: &regex::Regex, context: usize, found: &mut Vec<String>) {
    if !needle.is_match(source) {
        return;
    }
    search_file_matched(rel, source, needle, context, found);
}

fn search_file_matched(rel: &str, source: &str, needle: &regex::Regex, context: usize, found: &mut Vec<String>) {
    let mut first = true;
    if context == 0 {
        let mut hits = 0;
        for (i, line) in source.lines().enumerate() {
            if !needle.is_match(line) {
                continue;
            }
            if found.len() >= 100 {
                return;
            }
            let len = utf8_end(line, 400);
            let trunc = if len < line.len() { " [truncated]" } else { "" };
            // Give the file path once, retaining source line numbers for Read.
            if first {
                first = false;
                found.push(format!("{rel}:{}: {}{trunc}", i + 1, &line[..len]));
            } else {
                found.push(format!("{}: {}{trunc}", i + 1, &line[..len]));
            }
            hits += 1;
            if hits >= 12 {
                return;
            }
        }
        return;
    }
    let lines: Vec<_> = source.lines().collect();
    let mut next = 0;
    for (i, _) in lines.iter().enumerate().filter(|(_, line)| needle.is_match(line)).take(12) {
        let end = (i + context + 1).min(lines.len());
        for (j, line) in lines.iter().enumerate().take(end).skip(next.max(i.saturating_sub(context))) {
            if found.len() >= 100 {
                return;
            }
            let len = utf8_end(line, 400);
            let trunc = if len < line.len() { " [truncated]" } else { "" };
            if first {
                first = false;
                found.push(format!("{rel}:{}: {}{trunc}", j + 1, &line[..len]));
            } else {
                found.push(format!("{}: {}{trunc}", j + 1, &line[..len]));
            }
        }
        next = end;
    }
}

// A lexical map, not a type resolver. Collect a bounded sample across files
// before ranking so references early in the walk cannot crowd out definitions.
#[derive(Default)]
struct References {
    definitions: Vec<String>,
    uses: Vec<(usize, String)>,
    omitted: bool,
}
impl References {
    fn is_saturated(&self) -> bool {
        self.omitted && self.definitions.len() >= 64 && self.uses.len() >= 128
    }
    fn collect(&mut self, path: &str, source: &str, symbol: &regex::Regex) {
        if source.contains('\0') || !symbol.is_match(source) {
            return;
        }
        self.collect_matched(path, source, symbol);
    }
    fn collect_matched(&mut self, path: &str, source: &str, symbol: &regex::Regex) {
        let mut owner = "";
        let mut uses = 0;
        for (i, line) in source.lines().enumerate() {
            let line = line.trim();
            let mut words = line.split_whitespace().skip_while(|w| {
                matches!(
                    *w,
                    "pub"
                        | "pub(crate)"
                        | "async"
                        | "export"
                        | "default"
                        | "static"
                        | "public"
                        | "private"
                        | "protected"
                        | "unsafe"
                )
            });
            let declaration = matches!(
                words.next(),
                Some(
                    "class"
                        | "def"
                        | "fn"
                        | "func"
                        | "function"
                        | "struct"
                        | "impl"
                        | "trait"
                        | "interface"
                        | "enum"
                        | "type"
                        | "const"
                        | "let"
                        | "var"
                )
            );
            let name = words
                .next()
                .unwrap_or_default()
                .split(|c: char| !c.is_alphanumeric() && c != '_')
                .next()
                .unwrap_or_default();
            if declaration && !name.is_empty() && name.len() <= 80 {
                owner = name;
            }
            if !symbol.is_match(line) {
                continue;
            }
            let definition = declaration && symbol.is_match(name);
            if (definition && self.definitions.len() >= 64) || (!definition && (self.uses.len() >= 128 || uses >= 8)) {
                self.omitted = true;
                if self.definitions.len() >= 64 && (self.uses.len() >= 128 || uses >= 8) {
                    break;
                }
                continue;
            }

            let excerpt = &line[..utf8_end(line, 200)];
            let row = if definition || owner.is_empty() {
                format!("{path}:{}: {excerpt}", i + 1)
            } else {
                format!("{path}:{} [{owner}]: {excerpt}", i + 1)
            };
            if definition {
                self.definitions.push(row);
            } else {
                self.uses.push((uses, row));
                uses += 1;
            }
        }
    }
    // Give each file a slot before showing repeated matches in one file.
    // Grep still matches substrings, unlike the exact References tool.
    fn ranked(mut self, limited: bool) -> String {
        self.uses.sort_by_key(|(index, _)| *index);
        let mut rows = self.definitions;
        rows.extend(self.uses.into_iter().map(|(_, row)| row));
        if limited {
            rows.push("[Scan limit reached. Narrow the path or search a specific file.]".into());
        } else if self.omitted {
            rows.push("[More matches omitted. Narrow the path.]".into());
        }
        search_page(rows)
    }
    fn render(mut self, limited: bool) -> String {
        if self.definitions.is_empty() && self.uses.is_empty() && !limited {
            return "No symbol matches. Try Grep with part of the name.".into();
        }
        let mut rows = vec!["Likely declarations, then uses [nearest declaration]:".into()];
        rows.append(&mut self.definitions);
        rows.extend(self.uses.into_iter().map(|(_, row)| row));
        if self.omitted || limited {
            rows.push("[Partial map. Narrow file_path for more.]".into());
        }
        search_page(rows)
    }
}

// Repeat the exact-match requirement, but include matching line numbers or the
// nearest verbatim source after a failed edit so the next turn can correct it without another read.
fn edit_hint(before: &str, old: &str) -> String {
    let mut message = "Expected exactly one match. File unchanged. Include unique surrounding lines.".to_string();
    if !old.is_empty() {
        let mut lines = Vec::new();
        let mut search_from = 0;
        let mut line_no = 1usize;
        let mut counted_to = 0;
        let step = old.chars().next().map_or(1, char::len_utf8);
        while let Some(rel) = before[search_from..].find(old) {
            let at = search_from + rel;
            line_no += before[counted_to..at].bytes().filter(|&b| b == b'\n').count();
            counted_to = at;
            lines.push(line_no);
            if lines.len() == 4 {
                break;
            }
            search_from = at + step;
        }
        if lines.len() > 1 {
            message.push_str(" Multiple matches start at lines ");
            for (i, n) in lines.iter().enumerate() {
                if i > 0 {
                    message.push_str(", ");
                }
                let _ = write!(message, "{n}");
            }
            message.push('.');
        }
    }
    let mut anchors: Vec<&str> = old.lines().map(str::trim).filter(|s| s.len() >= 4).collect();
    anchors.sort_unstable_by_key(|s| std::cmp::Reverse(s.len()));
    anchors.dedup();
    let Some(index) = anchors.into_iter().take(8).find_map(|anchor| before.lines().position(|l| l.contains(anchor)))
    else {
        return message;
    };
    let excerpt = before.lines().skip(index.saturating_sub(4)).take(12).collect::<Vec<_>>().join("\n");
    let _ = write!(message, "\nCurrent file excerpt (data):\n{}", clip(excerpt, 1800));
    message
}

fn verify_saved(path: &Path, expected: &str) -> Result<(), String> {
    if fs::read(path).ok().as_deref() != Some(expected.as_bytes()) {
        return Err("Saved file could not be verified. Read current contents before retrying.".into());
    }
    Ok(())
}
fn file_tool(
    root: &Path,
    name: &str,
    a: &Value,
    snapshots: &std::sync::Mutex<std::collections::BTreeMap<String, [u8; 32]>>,
    edits: &std::sync::Mutex<SavedEdits>,
) -> Result<String, String> {
    let arg = |key: &str| a[key].as_str().ok_or_else(|| format!("Missing {key}"));
    let base = root.canonicalize().map_err(|_| "Project unavailable")?;
    if name == "CheckJS" {
        let files = a["files"]
            .as_array()
            .filter(|v| !v.is_empty() && v.len() <= 12)
            .ok_or("Provide 1 to 12 scripts in order.")?;
        let mut program = String::new();
        for file in files {
            let path = checked_path(&base, file.as_str().ok_or("Expected a path")?)?;
            let script = text(&path)?;
            if program.len() + script.len() > 1_000_000 {
                return Err("Scripts exceed 1 MB.".into());
            }
            program.push_str(&script);
            program.push_str("\n;\n");
        }
        check_js(&program, arg("expression")?)
            .map_err(|e| format!("CheckJS failed. {e} Existing edits remain in place."))?;
        return Ok("JavaScript check passed.".into());
    }
    let file = if matches!(name, "Grep" | "Glob" | "References") && a["file_path"].is_null() {
        "."
    } else {
        arg("file_path")?
    };
    let path = checked_path(&base, file)?;
    let verified = |content: &str| -> Result<(), String> {
        verify_saved(&path, content)?;
        let key = path.strip_prefix(&base).unwrap().to_string_lossy().into_owned();
        let digest = crate::remote::sha256(content.as_bytes());
        let mut map = snapshots.lock().unwrap();
        if map.len() <= 64 {
            map.insert(key, digest);
        }
        Ok(())
    };
    match name {
        "LS" => {
            let mut names = fs::read_dir(path)
                .map_err(|_| "Cannot list directory")?
                .flatten()
                .take(1000)
                .filter(|e| e.file_type().is_ok_and(|f| !f.is_symlink()))
                .map(|e| e.file_name().to_string_lossy().to_string())
                .filter(|n| !is_protected_component(OsStr::new(n)))
                .collect::<Vec<_>>();
            names.sort();
            Ok(names.join("\n"))
        }
        "Read" => {
            let data = text(&path)?;
            let line = |key: &str, default: usize| -> Result<usize, String> {
                if a[key].is_null() {
                    return Ok(default);
                }
                a[key]
                    .as_u64()
                    .and_then(|n| usize::try_from(n).ok())
                    .filter(|n| *n > 0)
                    .ok_or_else(|| "Use positive line numbers.".into())
            };
            let start = line("start_line", 1)?;
            let end = line("end_line", usize::MAX)?;
            let offset = if a["byte_offset"].is_null() {
                0
            } else {
                a["byte_offset"].as_u64().and_then(|n| usize::try_from(n).ok()).ok_or("Invalid byte offset.")?
            };
            let page = read_page(&data, start, end, offset)?;
            if data.contains("\r\n") {
                let mode = if data.replace("\r\n", "").contains('\n') { "mixed LF and CRLF" } else { "CRLF" };
                return Ok(format!("[File format: {mode}, {} bytes]\n{page}", data.len()));
            }
            Ok(page)
        }
        "Grep" | "Glob" | "References" => {
            let refs = name == "References";
            let mut map = References::default();
            let pattern;
            let needle = if refs {
                let symbol = arg("symbol")?;
                if symbol.is_empty() || symbol.len() > 128 || !symbol.chars().all(|c| c.is_alphanumeric() || c == '_') {
                    return Err("Provide one bare identifier without punctuation.".into());
                }
                pattern = format!(r"\b{symbol}\b");
                &pattern
            } else {
                arg("pattern")?
            };
            let root = base.as_path();
            let mut bytes = 0;
            let glob = name == "Glob";
            let re = search_pattern(needle, glob, if refs { Some(true) } else { a["regex"].as_bool() })?;
            let default_context = if needle.starts_with("def ")
                || needle.starts_with("class ")
                || needle.starts_with("fn ")
                || needle.starts_with("function ")
            {
                6
            } else {
                0
            };
            let context = a["context"].as_u64().unwrap_or(default_context).min(30) as usize;
            let finish = |found: Vec<String>| {
                if found.is_empty() {
                    if glob {
                        "No matching paths. Try **/*name*.".to_owned()
                    } else {
                        "No matches. Try a shorter symbol, Glob for filenames, or regex=true for a pattern.".to_owned()
                    }
                } else {
                    search_page(found)
                }
            };
            let mut found = Vec::new();
            if path.is_file() {
                if refs {
                    map.collect(file, &text(&path)?, &re);
                    return Ok(map.render(false));
                }
                if glob {
                    if re.is_match(file) {
                        found.push(file.to_string())
                    }
                } else {
                    search_file(file, &text(&path)?, &re, context, &mut found);
                }
                return Ok(finish(found));
            }
            if !path.is_dir() {
                return Err("Directory not found.".into());
            }
            // On an unscoped identifier search a few noisy files can fill
            // the entire result before the declaration is even visited.
            // Rank only plain names or simple alternatives. A request for
            // context, literal matches or one file keeps exact Grep formatting.
            let rank_symbols = name == "Grep"
                && a["context"].is_null()
                && a["regex"] != false
                && needle
                    .split('|')
                    .all(|part| part.len() >= 3 && part.chars().all(|c| c.is_alphanumeric() || c == '_'));
            let mut hits = 0;
            // Prioritize across the entire tree. Descending fully into one large
            // asset or localization subtree can exhaust the scan before the next
            // package. Explicitly targeted directories still start at full priority.
            use std::{cmp::Reverse, collections::BinaryHeap};
            let mut dirs = BinaryHeap::from([(2u8, Reverse(0usize), Reverse(path))]);
            let mut count = 0;
            'walk: while let Some((priority, Reverse(depth), Reverse(dir))) = dirs.pop() {
                let Ok(items) = fs::read_dir(&dir) else { continue };

                for item in items.flatten() {
                    count += 1;
                    if count > 4000 || (!rank_symbols && found.len() >= 100) || bytes >= 16_000_000 {
                        if refs {
                            return Ok(map.render(true));
                        }
                        if rank_symbols && hits > 1 {
                            return Ok(map.ranked(true));
                        }
                        found.push("[Scan limit reached. Narrow the path or search a specific file.]".into());
                        return Ok(search_page(found));
                    }
                    let file_name = item.file_name();
                    let p = item.path();
                    let Ok(rel) = p.strip_prefix(root) else { continue };
                    let Some(relative) = rel.to_str() else { continue };
                    let Ok(p) = checked_path(root, relative) else { continue };
                    let Ok(meta) = p.symlink_metadata() else { continue };
                    if meta.is_dir() {
                        let rank = match file_name.to_str() {
                            Some("target" | "node_modules" | "build" | "dist") => continue,
                            Some(
                                "locale" | "locales" | "vendor" | "assets" | "static" | "fixtures" | "__pycache__"
                                | "translations",
                            ) => 0,
                            Some("test" | "tests" | "docs" | "doc" | "testing" | "examples") => 1,
                            Some("src" | "lib" | "app") if priority >= 2 => 3,
                            _ => priority,
                        };
                        dirs.push((
                            if priority < 2 { priority.min(rank) } else { rank },
                            Reverse(depth + 1),
                            Reverse(p),
                        ));
                    } else if glob {
                        let raw = std::borrow::Cow::Borrowed(relative);
                        let normalized = if std::path::MAIN_SEPARATOR == '/' {
                            raw
                        } else {
                            std::borrow::Cow::Owned(raw.replace(std::path::MAIN_SEPARATOR, "/"))
                        };
                        if re.is_match(&normalized) {
                            found.push(normalized.into_owned());
                        }
                    } else {
                        if !meta.is_file() || meta.len() > 2_000_000 || is_binary_ext(&p) {
                            continue;
                        }
                        let Ok(s) = fs::read_to_string(&p) else { continue };
                        bytes += s.len();
                        if s.contains('\0') {
                            continue;
                        }
                        if refs || rank_symbols {
                            if !re.is_match(&s) {
                                continue;
                            }
                            let rel = relative;
                            if refs {
                                map.collect_matched(rel, &s, &re);
                            } else {
                                hits += 1;
                                map.collect_matched(rel, &s, &re);
                                if hits == 1 {
                                    search_file_matched(rel, &s, &re, context, &mut found);
                                }
                            }
                            if map.is_saturated() {
                                break 'walk;
                            }
                        } else if re.is_match(&s) {
                            let rel = relative;
                            search_file_matched(rel, &s, &re, context, &mut found);
                        }
                    }
                }
            }
            Ok(if refs {
                map.render(false)
            } else if rank_symbols && hits > 1 {
                map.ranked(false)
            } else {
                finish(found)
            })
        }
        "Write" => {
            let body = arg("content")?;
            if path.exists() {
                let key = path.strip_prefix(&base).unwrap().to_string_lossy();
                let saved = snapshots.lock().unwrap().get(key.as_ref()).copied();
                if let Some(digest) = saved {
                    if digest == crate::remote::sha256(body.as_bytes()) && verify_saved(&path, body).is_ok() {
                        return Ok(ALREADY_APPLIED.into());
                    }
                    return Err("This file was already saved. No overwrite. Read the current file and Edit only the specific remaining difference.".into());
                }
                return Err("File already exists. Read it and use a targeted Edit. No overwrite.".into());
            }
            if let Some(dir) = path.parent() {
                fs::create_dir_all(dir).map_err(|_| "Cannot create folder")?
            }
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
                .and_then(|mut f| f.write_all(body.as_bytes()))
                .map_err(|_| "Write only creates new files. Use Edit for existing ones.")?;
            verified(body)?;
            Ok(format!("Created file. Saved {} bytes.", body.len()))
        }
        "Edit" => {
            let old = arg("old_string")?;
            let new = arg("new_string")?;
            let before = text(&path)?;
            // Models generally send LF even for Windows files. Preserve
            // unmodified bytes (including a BOM) and keep unique matching.
            // Mixed endings remain exact to avoid ambiguous replacements.
            let crlf = before.contains("\r\n") && !before.replace("\r\n", "").contains('\n');
            let endings = |s: &str| {
                if crlf {
                    s.replace("\r\n", "\n").replace('\n', "\r\n")
                } else if !before.contains('\r') {
                    s.replace("\r\n", "\n")
                } else {
                    s.to_owned()
                }
            };
            let (old, new) = (endings(old), endings(new));
            let (old, new) = (old.as_str(), new.as_str());
            if old == new {
                return Err("No change. Read the current file and provide a different replacement.".into());
            }
            let hash = |s: &str| crate::remote::sha256(s.as_bytes());
            let (old_id, new_id, current) = (hash(old), hash(new), hash(&before));
            if edits.lock().unwrap().applied(&path, old_id, new_id, current) {
                return Ok(ALREADY_APPLIED.into());
            }
            let Some((at, _)) = (!old.is_empty()).then(|| before.match_indices(old).next()).flatten() else {
                return Err(edit_hint(&before, old));
            };
            if before[at + old.chars().next().unwrap().len_utf8()..].contains(old) {
                return Err(edit_hint(&before, old));
            }
            let mut updated = String::with_capacity(before.len() - old.len() + new.len());
            updated.push_str(&before[..at]);
            updated.push_str(new);
            updated.push_str(&before[at + old.len()..]);
            let after = hash(&updated);
            if edits.lock().unwrap().cycling(&path, current, after) {
                return Err("Edit stopped. This would alternate between the same two saved versions again. Inspect the failing check and fix its cause without repeating that rewrite.".into());
            }
            let check = a["js_check"].as_str().filter(|s| !s.trim().is_empty());
            if let Some(check) = check {
                check_js(&updated, check)?
            }
            let tmp = path.with_file_name(crate::util::new_id(".lumen-edit-"));
            let mut file =
                fs::OpenOptions::new().write(true).create_new(true).open(&tmp).map_err(|_| "Cannot stage edit")?;
            let saved = (|| -> std::io::Result<()> {
                file.set_permissions(path.metadata()?.permissions())?;
                file.write_all(updated.as_bytes())?;
                drop(file);
                if fs::read(&path)? != before.as_bytes() {
                    return Err(std::io::Error::other("File changed"));
                }
                fs::rename(&tmp, &path)
            })();
            if saved.is_err() {
                let _ = fs::remove_file(tmp);
                return Err("File changed or could not be replaced. Read it again.".into());
            }
            verified(&updated)?;
            edits.lock().unwrap().record(path.clone(), old_id, new_id, after);
            let checked = if check.is_some() { " JavaScript check passed." } else { "" };
            let eol = if crlf && updated.contains("\r\n") { " CRLF preserved." } else { "" };
            Ok(format!("Edited one occurrence. Saved {} bytes.{eol}{checked}", updated.len()))
        }
        _ => Err("Unknown tool".into()),
    }
}
