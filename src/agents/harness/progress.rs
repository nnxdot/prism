//! Keep a small record of observable work across history trimming. Nothing
//! here grants access, executes commands or assumes that edits are requested.
use super::{Value, utf8_end};
use lumen_proto::{PlanRow, PlanState};
use std::collections::{BTreeSet, VecDeque};
use std::fmt::Write as _;
use std::hash::{DefaultHasher, Hash, Hasher};

fn identifiers(line: &str) -> impl Iterator<Item = &str> {
    line.split(|c: char| !c.is_alphanumeric() && c != '_').filter(|word| {
        (5..=64).contains(&word.len())
            && word.chars().any(char::is_alphabetic)
            && !matches!(
                *word,
                "return"
                    | "class"
                    | "function"
                    | "const"
                    | "false"
                    | "False"
                    | "async"
                    | "await"
                    | "import"
                    | "public"
                    | "private"
                    | "continue"
                    | "break"
                    | "except"
                    | "raise"
                    | "match"
                    | "default"
                    | "super"
                    | "static"
                    | "export"
                    | "yield"
            )
    })
}

// Bounded lexical hints from results already delivered to the model. These
// locations are never used to open files or authorize additional operations.
struct Hit {
    file: String,
    line: u32,
    source: String,
}

fn locations(result: &str) -> impl Iterator<Item = Hit> + '_ {
    let mut current = None;
    result.lines().filter_map(move |row| {
        let (location, source) = row.split_once(": ")?;
        let location = location.split(" [").next()?;
        let number = if let Some((path, n)) = location.rsplit_once(':') {
            current = Some(path);
            n
        } else {
            location
        };
        let file = current.filter(|s| s.len() <= 180 && !s.is_empty())?;
        let line = number.parse().ok()?;
        Some(Hit { file: file.into(), line, source: source[..utf8_end(source, 240)].into() })
    })
}

/// Bounded thread-local evidence. Never serialize tool payloads, commands,
/// approval decisions, provider reasoning, or the contents of files.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, Default, PartialEq)]
pub struct Memory {
    inspected: Vec<String>,
    saved: Vec<String>,
    pending: Vec<String>,
    unchecked: Vec<String>,
    skipped: Vec<String>,
    unresolved: bool,
    references: Vec<String>,
}
impl Memory {
    pub(super) fn clean(&mut self, ctx: &super::RunCtx, s: &super::RunSink) {
        for field in [
            &mut self.inspected,
            &mut self.saved,
            &mut self.pending,
            &mut self.unchecked,
            &mut self.skipped,
            &mut self.references,
        ] {
            for v in field.iter_mut() {
                *v = super::private::scrub(ctx, Some(s), std::mem::take(v));
            }
        }
    }
    pub(super) fn summary(&self) -> String {
        let mut brief = self.clone();
        brief.saved = brief.saved.iter().rev().take(8).cloned().collect();
        brief.unchecked.truncate(8);
        // Keep valid, bounded JSON. Discard older observations before
        // pending verification or interrupted edits. Never slice a path.
        loop {
            let text = serde_json::to_string(&brief).unwrap_or_default();
            if text.len() <= 4000 {
                return text;
            }
            if brief
                .references
                .pop()
                .or_else(|| brief.inspected.pop())
                .or_else(|| brief.saved.pop())
                .or_else(|| brief.pending.pop())
                .or_else(|| brief.skipped.pop())
                .or_else(|| brief.unchecked.pop())
                .is_none()
            {
                return String::new();
            }
        }
    }
    pub(crate) fn matches(&self, files: &std::collections::BTreeMap<String, [u8; 32]>) -> bool {
        files.len() <= 64
            && !files.is_empty()
            && files.keys().all(|file| self.saved.iter().any(|name| same_path(name, file)))
            && !self.unresolved
            && self.skipped.is_empty()
    }
}

#[derive(Default)]
pub(super) struct Progress {
    hits: VecDeque<Hit>,
    touched: BTreeSet<String>,
    symbols: Vec<String>,
    inspected: Vec<String>,
    changed: Vec<String>,
    searches: usize,
    misses: usize,
    prompted: bool,
    failed_commands: Vec<String>,
    failed_scripts: Vec<Value>,
    // Only assertions that actually failed are candidates for automatic retries.
    // A passing check may deliberately reproduce the original bug.
    assertions: Vec<Value>,
    batch_paths: Vec<String>,
    interrupted: Vec<String>,
    remaining: Vec<String>,
    unchecked: BTreeSet<String>,
    observations: VecDeque<u64>,
    stagnant: usize,
    untracked_failures: bool,
}

fn record(paths: &mut Vec<String>, args: &Value) {
    if let Some(path) = args["file_path"].as_str().filter(|p| p.len() <= 512) {
        paths.retain(|s| !same_path(s, path));
        paths.push(path.to_owned());
    }
}

fn recent<'a>(paths: impl IntoIterator<Item = &'a str>) -> String {
    let names = paths.into_iter().take(4).map(|p| &p[..utf8_end(p, 120)]).collect::<Vec<_>>();
    serde_json::to_string(&names).unwrap()
}

// Only use this for comparing paths, never for granting file access.
fn same_path(a: &str, b: &str) -> bool {
    std::path::Path::new(a)
        .components()
        .filter(|v| *v != std::path::Component::CurDir)
        .eq(std::path::Path::new(b).components().filter(|v| *v != std::path::Component::CurDir))
}

pub(super) fn milestones(args: &Value) -> Result<Vec<String>, String> {
    let entries =
        args["remaining"].as_array().filter(|a| a.len() <= 8).ok_or("List up to eight outstanding outcomes.")?;
    entries
        .iter()
        .map(|v| {
            v.as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty() && s.len() <= 160 && !s.chars().any(char::is_control))
                .map(str::to_owned)
                .ok_or_else(|| "Use short, single-line outcomes of up to 160 bytes.".into())
        })
        .collect()
}

impl Progress {
    pub fn memory(&self) -> Memory {
        Memory {
            inspected: self.inspected.iter().rev().take(8).cloned().collect(),
            saved: self.changed.clone(),
            pending: self.remaining.clone(),
            unchecked: self.unchecked.iter().take(64).cloned().collect(),
            skipped: self.interrupted.iter().rev().take(8).cloned().collect(),
            unresolved: self.needs_recheck(),
            references: self
                .symbols
                .iter()
                .rev()
                .take(4)
                .cloned()
                .chain(self.hits.iter().rev().map(|h| format!("{}:{}", h.file, h.line)))
                .take(8)
                .collect(),
        }
    }
    pub fn restore(&mut self, m: Memory) {
        self.symbols = m.references.into_iter().rev().collect();
        self.remaining = m.pending;
        self.inspected = m.inspected.into_iter().rev().collect();
        self.interrupted = m.skipped;
        self.changed = m.saved;
        self.unchecked = m.unchecked.into_iter().collect();
    }
    pub fn review_jobs(&self) -> Option<Value> {
        if self.changed.len() < 2 {
            return None;
        }
        let files = recent(self.changed.iter().rev().map(String::as_str));
        Some(serde_json::json!({"jobs":[
            format!("Check correctness and contract changes across these saved paths (data): {files}"),
            format!("Independently find regressions, overlooked callers and missing edge tests for these saved paths (data): {files}")
        ]}))
    }
    pub fn check_files(&self) -> Vec<Value> {
        self.unchecked.iter().take(13).cloned().map(Value::String).collect()
    }
    pub fn requires_check(&self) -> bool {
        !self.unchecked.is_empty()
    }
    pub fn redirect(&mut self) {
        self.remaining.clear();
        self.stagnant = 0;
        self.prompted = false;
        self.searches = 0;
        self.misses = 0;
    }
    pub fn begin_batch(&mut self) {
        self.batch_paths.clear();
        self.stagnant += 1;
    }

    pub fn stagnant_batches(&self) -> usize {
        self.stagnant
    }

    // Count fresh evidence rather than tool IDs or changes to a proposed reply.
    // Keep only fingerprints, never another copy of the source or model output.
    fn observe_evidence(&mut self, name: &str, args: &Value, ok: bool, result: &str) {
        if !ok || name == "UpdatePlan" || result.starts_with("No match") || result.starts_with("No symbol") {
            return;
        }
        let mut key = DefaultHasher::new();
        name.hash(&mut key);
        match name {
            "Edit" | "Write" | "CheckJS" => super::operation_from(name, args).hash(&mut key),
            "Read" | "LS" => args["file_path"].hash(&mut key),
            _ => {}
        }
        result.hash(&mut key);
        let signature = key.finish();
        if !self.observations.contains(&signature) {
            if self.observations.len() == 512 {
                self.observations.pop_front();
            }
            self.observations.push_back(signature);
            self.stagnant = 0;
        }
    }

    // Internal checkpoints belong in Memory, never in the user's task list.
    pub fn visible_plan(&self) -> Vec<PlanRow> {
        self.remaining.iter().map(|text| PlanRow { text: text.clone(), state: PlanState::Todo }).collect()
    }
    pub fn skipped_parsed(&mut self, name: &str, args: &Value) {
        if matches!(name, "Edit" | "Write") {
            record(&mut self.interrupted, args);
            if self.interrupted.len() > 64 {
                self.interrupted.remove(0);
                self.untracked_failures = true;
            }
        }
    }
    #[cfg(test)]
    pub fn skipped(&mut self, call: &Value) {
        let f = &call["function"];
        let args: Value = serde_json::from_str(f["arguments"].as_str().unwrap_or("")).unwrap_or(Value::Null);
        self.skipped_parsed(f["name"].as_str().unwrap_or_default(), &args);
    }
    pub fn push_pending(&self, note: &mut String) {
        if self.requires_check() {
            let _ = write!(
                note,
                " Changes awaiting checks (data): {}. Run focused tests via Verify or CheckJS, or explain why blocked.",
                recent(self.unchecked.iter().map(String::as_str))
            );
        }
        if !self.remaining.is_empty() {
            let _ = write!(note, " Open milestones (data): {}.", serde_json::to_string(&self.remaining).unwrap());
        }
        if !self.interrupted.is_empty() {
            let missing = recent(self.interrupted.iter().rev().map(String::as_str));
            let _ = write!(
                note,
                " Failed or skipped writes (data): {missing}. Inspect current state before repairing. Do not replay successful actions."
            );
        }
        if self.untracked_failures {
            note.push_str(
                " Some earlier failures are no longer tracked. Recheck the full task before reporting success.",
            );
        }
        let failures = self.failed_scripts.len() + self.failed_commands.len();
        if failures > 0 {
            let _ = write!(
                note,
                " {failures} unresolved checks or commands. Verify the original failures or explain remaining uncertainty."
            );
        }
    }
    #[cfg(test)]
    pub fn pending(&self) -> String {
        let mut note = String::new();
        self.push_pending(&mut note);
        note
    }
    pub fn can_finish_inline(&self) -> bool {
        self.remaining.is_empty() && self.interrupted.is_empty() && !self.needs_recheck() && !self.requires_check()
    }
    pub fn observe_parsed(&mut self, name: &str, args: &Value, ok: bool, result: &str) {
        self.observe_evidence(name, args, ok, result);
        if matches!(name, "Grep" | "Glob" | "References") {
            self.searches += 1;
            if ok && name != "Glob" {
                for hit in locations(result) {
                    if self.hits.len() == 256 {
                        self.hits.pop_front();
                    }
                    self.hits.push_back(hit);
                }
            }
            if !ok || result.starts_with("No match") || result.starts_with("No symbol") {
                self.misses += 1;
            }
            return;
        }
        match name {
            "Semantic" if ok => {
                // Preserve resolved locations across compaction, excluding
                // source, hover text, and diagnostics from the server.
                let payload = result.lines().find(|line| line.starts_with('{')).unwrap_or("");
                if let Ok(parsed) = serde_json::from_str::<Value>(payload) {
                    for loc in parsed["definitions"].as_array().into_iter().flatten().filter_map(Value::as_str).take(4)
                    {
                        if loc.len() <= 200 && !loc.chars().any(char::is_control) {
                            self.symbols.push(loc.to_owned());
                        }
                    }
                    self.symbols.drain(..self.symbols.len().saturating_sub(8));
                }
            }
            "Read" if ok => {
                record(&mut self.inspected, args);
                if self.inspected.len() > 64 {
                    self.inspected.remove(0);
                }
            }
            "UpdatePlan" if ok => {
                if let Ok(items) = milestones(args) {
                    self.remaining = items;
                }
            }
            "Write" | "Edit" if !ok => self.skipped_parsed(name, args),
            "Write" | "Edit" => {
                record(&mut self.changed, args);
                if self.changed.len() > 64 {
                    self.changed.remove(0);
                }
                for field in ["new_string", "old_string"] {
                    if let Some(text) = args[field].as_str() {
                        for token in identifiers(&text[..utf8_end(text, 4096)]) {
                            if self.touched.len() >= 128 {
                                break;
                            }
                            if !self.touched.contains(token) {
                                self.touched.insert(token.to_owned());
                            }
                        }
                    }
                }
                record(&mut self.batch_paths, args);
                if let Some(path) = args["file_path"].as_str() {
                    if result.ends_with("JavaScript check passed.") {
                        self.unchecked.retain(|p| !same_path(p, path));
                    } else if path.rsplit_once('.').is_some_and(|(_, ext)| {
                        matches!(
                            ext,
                            "rs" | "js"
                                | "jsx"
                                | "mjs"
                                | "cjs"
                                | "ts"
                                | "tsx"
                                | "py"
                                | "go"
                                | "java"
                                | "kt"
                                | "swift"
                                | "cs"
                                | "cc"
                                | "cxx"
                                | "hpp"
                                | "hh"
                                | "hxx"
                                | "mts"
                                | "cts"
                                | "cpp"
                                | "c"
                                | "h"
                                | "rb"
                                | "svelte"
                                | "vue"
                                | "php"
                                | "sh"
                        )
                    }) {
                        self.unchecked.insert(path.to_string());
                    }
                    self.interrupted.retain(|p| !same_path(p, path));
                }
            }
            "Bash" | "Verify" => {
                // No process was started. Never prompt for a denied command
                // again or clear a previous failure when the request was refused.
                if !ok
                    && (result.starts_with("Error: No focused test selected.")
                        || result.starts_with("Error: Command not started."))
                {
                    return;
                }
                if !ok
                    && (result.starts_with("Error: No such secret in this run.") || result == "Error: Command denied.")
                {
                    return;
                }
                if name == "Verify"
                    && ok
                    && let Some(files) = args["files"].as_array()
                {
                    self.unchecked.retain(|p| !files.iter().filter_map(Value::as_str).any(|f| same_path(p, f)));
                }
                if let Some(cmd) = args["command"].as_str() {
                    let scoped;
                    let cmd = if name == "Verify" && cmd == "auto" {
                        scoped = format!("auto tests for {}", args["files"]);
                        &scoped
                    } else {
                        cmd
                    };
                    self.failed_commands.retain(|s| s != cmd);
                    if !ok {
                        if self.failed_commands.len() >= 32 || cmd.len() > 16384 {
                            self.untracked_failures = true;
                        } else {
                            self.failed_commands.push(cmd.to_owned());
                        }
                    }
                }
            }
            "CheckJS" => {
                if ok && let Some(files) = args["files"].as_array() {
                    self.unchecked.retain(|p| !files.iter().filter_map(Value::as_str).any(|f| same_path(p, f)));
                }
                // A different expression on the same files is a different test.
                let key = serde_json::json!({"files":args["files"],"expression":args["expression"]});
                self.failed_scripts.retain(|k| k != &key);
                self.assertions.retain(|k| k != &key);
                if !ok {
                    if self.failed_scripts.len() >= 32 || key.to_string().len() > 32768 {
                        self.untracked_failures = true;
                        return;
                    }
                    if (result.starts_with("Error: CheckJS failed. Check returned false.")
                        || result.starts_with("Error: CheckJS failed. Check failed."))
                        && args["expression"].as_str().is_some_and(|s| s.len() <= 16384)
                    {
                        self.assertions.push(key.clone());
                    }
                    self.failed_scripts.push(key);
                }
            }
            _ => {}
        }
    }
    #[cfg(test)]
    pub fn observe(&mut self, call: &Value, ok: bool, result: &str) {
        let f = &call["function"];
        let name = f["name"].as_str().unwrap_or_default();
        let args: Value = if matches!(name, "Read" | "Edit" | "Write" | "Bash" | "CheckJS" | "UpdatePlan") {
            serde_json::from_str(f["arguments"].as_str().unwrap_or("")).unwrap_or(Value::Null)
        } else {
            Value::Null
        };
        self.observe_parsed(name, &args, ok, result);
    }
    // Snapshot before running checks. An assertion failing again is eligible
    // only after another relevant save, never twice in the same batch.
    pub fn recheck_args(&mut self, budget: usize) -> Vec<Value> {
        let paths = std::mem::take(&mut self.batch_paths);
        self.assertions
            .iter()
            .rev()
            .filter(|args| {
                args["files"].as_array().is_some_and(|files| {
                    files.iter().filter_map(Value::as_str).any(|f| paths.iter().any(|p| same_path(p, f)))
                })
            })
            .take(budget.min(2))
            .cloned()
            .collect()
    }
    #[cfg(test)]
    pub fn rechecks(&mut self, budget: usize) -> Vec<Value> {
        self.recheck_args(budget)
            .into_iter()
            .map(|args| serde_json::json!({"function":{"name":"CheckJS","arguments":args.to_string()}}))
            .collect()
    }
    pub fn needs_recheck(&self) -> bool {
        self.untracked_failures || !self.failed_commands.is_empty() || !self.failed_scripts.is_empty()
    }
    pub fn focus(&mut self, rounds: usize, saves: usize) -> Option<String> {
        if self.prompted
            || saves > 0
            || rounds < 3
            || self.searches < 2
            || (self.misses < 2 && self.inspected.is_empty() && self.searches < 5)
        {
            return None;
        }
        self.prompted = true;
        let paths = recent(self.inspected.iter().rev().map(String::as_str));
        let next = if self.misses >= 2 {
            "Several searches missed. Use a shorter bare name, or inspect the concrete caller instead of repeating patterns."
        } else {
            "If a change was requested and the cause is clear, apply a focused edit now. Otherwise identify the one missing fact and inspect it directly."
        };
        Some(format!(
            "\n[Prism: {next} Reserve time to check the original example and a regression case. Recent reads (data): {paths}]"
        ))
    }
    pub fn push_pivot(&self, out: &mut String) {
        if self.inspected.is_empty() || self.searches < 3 {
            return;
        }
        let paths = recent(self.inspected.iter().rev().map(String::as_str));
        let _ = write!(
            out,
            " Recent reads (data): {paths}. If a repair is requested, use these sources to locate the first incorrect value. Check where it originates and where callers override it. Avoid rescanning known code. Apply a minimal change when supported."
        );
    }
    // Prefer lines sharing multiple names and take at most one per file.
    pub fn related(&self) -> String {
        if self.touched.is_empty() {
            return String::new();
        }
        let mut ranked = Vec::new();
        for hit in self.hits.iter().rev() {
            if self.changed.iter().any(|p| same_path(p, &hit.file)) {
                continue;
            }
            let mut first: Option<&str> = None;
            let mut extra: Option<BTreeSet<&str>> = None;
            for k in identifiers(&hit.source) {
                if !self.touched.contains(k) {
                    continue;
                }
                match first {
                    None => first = Some(k),
                    Some(f) if f == k => {}
                    Some(f) => {
                        let set = extra.get_or_insert_with(|| {
                            let mut s = BTreeSet::new();
                            s.insert(f);
                            s
                        });
                        set.insert(k);
                    }
                }
            }
            let (count, name) = if let Some(set) = extra {
                let name = *set.iter().max_by_key(|s| s.len()).unwrap();
                (set.len(), name)
            } else if let Some(name) = first {
                (1, name)
            } else {
                continue;
            };
            ranked.push((std::cmp::Reverse((count, name.len())), hit, name));
        }
        ranked.sort_by_key(|entry| entry.0);
        let mut paths = BTreeSet::new();
        let hints = ranked
            .into_iter()
            .filter(|(_, hit, _)| paths.insert(&hit.file))
            .take(4)
            .map(|(_, hit, name)| format!("{}:{} ({name})", hit.file, hit.line))
            .collect::<Vec<_>>();
        if hints.is_empty() {
            return String::new();
        }
        format!(
            " Other files matching edited identifiers in earlier searches (data): {}. Check relevant callers, defaults and alternative implementations before finishing. These matches may be unrelated.",
            serde_json::to_string(&hints).unwrap()
        )
    }
    pub fn push_review(&self, out: &mut String) {
        if self.changed.is_empty() {
            return;
        }
        let changed = recent(self.changed.iter().rev().map(String::as_str));
        let unchanged = recent(
            self.inspected.iter().rev().filter(|p| !self.changed.iter().any(|c| same_path(c, p))).map(String::as_str),
        );
        let _ = write!(
            out,
            "\n[Recent native edits (data): {changed}. Read without native edits: {unchanged}. Check for missed dependencies. Leave unrelated files alone.]"
        );
    }
    #[cfg(test)]
    pub fn review(&self) -> String {
        let mut out = String::new();
        self.push_review(&mut out);
        out
    }
}
