# Prism

Prism is a coding agent for reading projects and making focused edits. Run it from the terminal with a local or hosted model. It starts in read-only mode.

## Build

Use current stable Rust, Cargo and a native C compiler for QuickJS. The CLI builds directly from this checkout and crates.io packages. It needs no GitHub credentials, Lumen installation or engine checkout.

```sh
cargo build --locked
./target/debug/prism --providers
```

The examples use the default Cargo target directory. On Windows the executable is `target\debug\prism.exe`. For an optimized binary add `--release` and use the release directory. The optional Python 3.9+ wrapper `python3 build.py build` also copies the result to `dist/`.

## Use

Choose a model and a project directory explicitly. For example, with a model named `my-model` already served by Ollama on loopback port 11434, try the following.

```sh
./target/debug/prism --model ollama/my-model --project ./sample "How do the tests work?"
./target/debug/prism --model ollama/my-model --project ./sample --edit "Fix the typo in README.md"
```

- For a prompt on stdin, pass `-` in place of the quoted prompt.
- Run `--providers` to see provider IDs and the environment variable each one uses. Only the selected provider's key is read by the CLI. Keep secrets out of flags, prompts and source files.
- The CLI starts read-only. It can read project files and send their contents to the selected model. Use a scoped, non-sensitive project directory. Path checks exclude several common secret files but cannot identify all sensitive content.
- `--edit` allows writes without additional confirmation. Use a disposable worktree and review the diff. The CLI exposes file tools and an isolated QuickJS check. Shell tools, app approvals, direct MCP, preview and background recovery belong to the embedded integration.
- Runs are single-turn sessions with up to 12 model rounds and a ten-minute overall deadline. A timeout or failed turn does not roll back edits. Provider retries can generate additional requests.

## Tests

```sh
python3 build.py build
cargo test --locked
python3 tests/cli.py
```

Cargo runs the standalone Rust tests. The embedded harness tests run in Lumen Community. The CLI tests bind their own local model stand-in on 127.0.0.1 port 11434. They require the port to be free and use temporary files only.

## Source layout

| Path | Responsibility |
| --- | --- |
| `src/agents/harness/mod.rs` | Task loop, provider configuration, context management and recovery |
| `src/agents/harness/wire.rs` | Streaming responses, tool calls, usage and provider formats |
| `src/agents/harness/work.rs` | Host tools and permission handling |
| `src/agents/harness/files.rs` | Shared file access, search and edit checks |
| `src/agents/harness/progress.rs` | Task progress, verification and working memory |
| `src/tools/prism.rs` | Direct MCP integration inside Lumen |
| `src/cli.rs` and `src/main.rs` | Standalone CLI host |

The CLI and the embedded agent share providers, streaming and file operations. They have separate task loops. [Lumen Community](https://github.com/nnxdot/lumen-community) embeds `src/agents/harness/` and `src/tools/prism.rs` under `crates/lumen-engine/`. With both repos checked out, optionally compare those paths using `python3 build.py verify --host ../lumen-community`.

## License

Prism source is licensed under [Apache-2.0](LICENSE). See [contributing](CONTRIBUTING.md) and [security reporting](SECURITY.md).
