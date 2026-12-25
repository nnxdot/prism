# Prism

Prism is a coding agent for inspecting projects, making focused changes and checking results. This private repository contains the Prism harness, its provider integrations, its Lumen tool adapter, and a terminal client.

## Build

Install stable Rust with Cargo, Python 3.9+, Git, a native compiler, CMake and Clang. Your Git credentials must allow reading the private [Lumen Community repository](https://github.com/nnxdot/lumen-community).

```sh
python3 build.py verify
python3 build.py build
./dist/prism --providers
```

On Windows the binary is `dist/prism.exe`. Use `--release` for an optimized build. To build from an existing local clone, pass `--host ../lumen-community` to any build script command. The clone must contain the commit in [host.json](host.json). With dependencies cached, setting `CARGO_NET_OFFLINE=true` and passing a local host works offline.

Prism still depends on the Rust engine for protocol types, tool permissions, process support and run state. The build script fetches the pinned commit, stages its source in an ignored directory, replaces its Prism modules with this checkout and adds the CLI entry point. It uses the engine's Cargo lockfile. It never modifies the source clone. The compiled CLI runs without starting a Lumen daemon or desktop app.

## Use

Choose a model and a project directory explicitly. For example, with a model named `my-model` already served by Ollama on loopback port 11434, try the following.

```sh
./dist/prism --model ollama/my-model --project ./sample "How do the tests work?"
./dist/prism --model ollama/my-model --project ./sample --edit "Fix the typo in README.md"
```

- For a prompt on stdin, pass `-` in place of the quoted prompt.
- Run `--providers` to see provider IDs and the environment variable each one uses. Only the selected provider's key is read by the CLI. Keep secrets out of flags, prompts and source files.
- The CLI starts read-only. It can read project files and send their contents to the selected model. Use a scoped, non-sensitive project directory. Path checks exclude several common secret files but cannot identify all sensitive content.
- `--edit` allows writes without additional confirmation. Use a disposable worktree and review the diff. Shell tools, app approvals, direct MCP, preview and background recovery require the Lumen host and are unavailable in the CLI.
- Runs are single-turn sessions with up to 12 model rounds and a ten-minute overall deadline. A timeout or failed turn does not roll back edits. Provider retries can generate additional requests.

## Tests

```sh
python3 build.py test
python3 tests/cli.py
```

Build the binary first for the CLI checks. The harness tests skip paid live benchmarks by default. The CLI tests bind their own local model stand-in on 127.0.0.1 port 11434. They require the port to be free and use temporary files only.

## Source layout

| Path | Responsibility |
| --- | --- |
| `src/agents/harness/mod.rs` | Task loop, provider configuration, context management and recovery |
| `src/agents/harness/wire.rs` | Streaming responses, tool calls, usage and provider formats |
| `src/agents/harness/work.rs` | Project tools, edit checks and permission handling |
| `src/agents/harness/progress.rs` | Task progress, verification and working memory |
| `src/tools/prism.rs` | Direct MCP integration inside Lumen |
| `src/cli.rs` and `src/main.rs` | Standalone CLI host |

Lumen keeps a vendored copy of the two integration paths under `crates/lumen-engine/src/` so a Lumen build needs no Prism checkout. The CLI files stay here. `python3 build.py verify` compares the shared files with the pinned Lumen integration, including additions and deletions. Review new Prism revisions and update the vendored copy and its pin together. There is no automatic push or deployment.

## Status

Private development source. No public license has been granted. Do not publish source, credentials or private issue reports.
