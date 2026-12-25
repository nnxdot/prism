//! Terminal host for the same provider, streaming and project-file code used in Lumen.
use serde_json::{Value, json};
use std::time::{Duration, Instant};
mod cli;
include!("agents/harness/providers.rs");

#[derive(Default, Debug, PartialEq)]
struct Spent {
    input: Option<u64>,
    output: Option<u64>,
    cache_read: Option<u64>,
    cache_write: Option<u64>,
    cost_usd: Option<f64>,
}

mod lumen_tls {
    pub fn install_default() {
        let _ = rustls::crypto::ring::default_provider().install_default();
    }
}
mod remote {
    pub fn sha256(data: &[u8]) -> [u8; 32] {
        ring::digest::digest(&ring::digest::SHA256, data)
            .as_ref()
            .try_into()
            .unwrap()
    }
}
mod util {
    pub fn cap_bytes(text: &mut String, limit: usize) {
        text.truncate(text.floor_char_boundary(limit));
    }
    pub fn new_id(prefix: &str) -> String {
        use ring::rand::SecureRandom;
        let mut bytes = [0; 16];
        ring::rand::SystemRandom::new()
            .fill(&mut bytes)
            .expect("OS randomness unavailable");
        format!("{prefix}{:032x}", u128::from_le_bytes(bytes))
    }
}

// The CLI has no activity feed. Never print reasoning or partial tool arguments.
mod wire {
    type RunSink = ();
    struct Activity;
    impl Activity {
        fn new(_: Option<&RunSink>) -> Self {
            Self
        }
        fn update(&mut self, _: &Stream) {}
        fn finish(&mut self) {}
    }
    include!("agents/harness/wire.rs");
}

mod project {
    use std::fmt::Write as _;
    fn utf8_end(s: &str, limit: usize) -> usize {
        s.floor_char_boundary(limit)
    }
    use super::*;
    use std::{
        ffi::OsStr,
        fs,
        io::Write,
        path::{Component, Path, PathBuf},
        sync::Mutex,
    };
    include!("agents/harness/files.rs");

    #[derive(Default)]
    pub struct Files {
        snapshots: Mutex<std::collections::BTreeMap<String, [u8; 32]>>,
        edits: Mutex<SavedEdits>,
    }

    impl Files {
        pub fn run(
            &self,
            root: &Path,
            name: &str,
            args: &Value,
            edit: bool,
        ) -> Result<String, String> {
            match name {
                "LS" | "Read" | "Glob" | "Grep" | "References" => (),
                "Edit" | "Write" | "CheckJS" if edit => (),
                _ => return Err("Tool unavailable for this session.".into()),
            }
            file_tool(root, name, args, &self.snapshots, &self.edits)
        }
    }

    pub fn definitions(edit: bool) -> Vec<Value> {
        let mut out = vec![
            spec("LS", "List a directory, starting with .", &["file_path"]),
            spec(
                "Read",
                "Read a file, optionally specifying inclusive one-based line numbers.",
                &["file_path"],
            ),
            spec("Glob", "Find project paths matching a glob.", &["pattern"]),
            spec("Grep", "Find text across project files.", &["pattern"]),
            spec(
                "References",
                "Find project references to a symbol.",
                &["symbol"],
            ),
        ];
        for key in ["start_line", "end_line", "byte_offset"] {
            out[1]["function"]["parameters"]["properties"][key] = json!({"type":"integer"});
        }
        if edit {
            out.push(spec(
                "Write",
                "Create a new file without overwriting.",
                &["file_path", "content"],
            ));
            out.push(spec(
                "Edit",
                "Replace one unique exact match.",
                &["file_path", "old_string", "new_string"],
            ));
            let mut check = spec(
                "CheckJS",
                "Test a standalone JS expression returning true.",
                &["expression", "files"],
            );
            check["function"]["parameters"]["properties"]["files"] =
                json!({"type":"array","items":{"type":"string"}});
            out.push(check);
        }
        out
    }
}

fn printable(text: &str) -> String {
    text.chars()
        .filter(|&ch| !ch.is_control() || matches!(ch, '\n' | '\t'))
        .collect()
}

#[tokio::main]
async fn main() {
    match cli::run().await {
        Ok(answer) => println!("{}", printable(&answer)),
        Err(reason) => {
            eprintln!("prism: {}", printable(&reason));
            std::process::exit(1);
        }
    }
}
