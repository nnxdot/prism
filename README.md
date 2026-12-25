<p align="center">
  <img src="docs/art/spectrum.webp" width="100%" alt="A watercolor prism splitting a beam of light into a rainbow over a mountain lake at night.">
</p>

<h1 align="center">Prism</h1>
<p align="center"><strong>A coding agent for your terminal.</strong></p>
<p align="center">
  <a href="#quickstart">Quickstart</a> &nbsp;·&nbsp;
  <a href="#choose-a-model">Models</a> &nbsp;·&nbsp;
  <a href="#tests">Tests</a> &nbsp;·&nbsp;
  <a href="CONTRIBUTING.md">Contribute</a>
</p>

Ask a question about a project, trace a symbol across files or make a focused edit. Each run starts read-only in a directory you choose. Prism works on its own and shares its core tools with [Lumen Community](https://github.com/nnxdot/lumen-community).

## Quickstart

Install current stable Rust with Cargo and a native C compiler for QuickJS. Build from this checkout and list the supported providers.

```sh
cargo build --locked
./target/debug/prism --providers
```

Try a read-only question with a model you already serve through Ollama on port 11434. Replace `my-model` and `./sample` with your model name and a non-sensitive project.

```sh
./target/debug/prism --model ollama/my-model \
  --project ./sample "Where are the tests for the parser?"
```

> [!NOTE]
> Read-only protects files from edits. Prism can still send project content to the selected provider. Use a scoped folder without secrets.

## Choose a model

Use `--model provider/model`. Run `--providers` to see the environment variable for each hosted provider. Prism reads the selected provider's key from the environment. Keep keys out of prompts, command arguments and source files.

| Provider | Prefix |
| --- | --- |
| Ollama · LM Studio | `ollama/` · `studio/` |
| OpenAI · Anthropic · Gemini | `openai/` · `anthropic/` · `gemini/` |
| OpenCode Go · OpenCode · OpenRouter | `go/` · `zen/` · `router/` |

## Make an edit

Use a disposable worktree. **`--edit` allows writes without another confirmation.** Review the diff before keeping the result.

```sh
./target/debug/prism --model ollama/my-model \
  --project ./sample --edit "Fix the typo in README.md"
git -C ./sample diff
```

Pass `-` as the prompt to read from stdin. Each run handles one task with up to 12 model rounds and a ten-minute deadline. Retries may generate additional requests. A timeout or failure leaves completed writes in place.

<details>
<summary><strong>Build options and Windows paths</strong></summary>

The CLI builds from crates.io dependencies without a Lumen installation, private Git access or a second checkout. The examples assume Cargo's default target directory. On Windows the binary is `target\debug\prism.exe`. For an optimized build use `cargo build --locked --release` and the release directory.

The optional Python 3.9+ wrapper `python3 build.py build` also copies the binary to `dist/`.

</details>

<details>
<summary><strong>How Prism fits inside Lumen</strong></summary>

The [CLI](src/cli.rs) and [embedded agent](src/agents/harness/mod.rs) have separate task loops. They share the [provider registry](src/agents/harness/providers.rs), [streaming protocol](src/agents/harness/wire.rs) and [file tools](src/agents/harness/files.rs).

The terminal client can inspect and edit files and check standalone JavaScript in QuickJS. Shell tools, approvals, [direct MCP](src/tools/prism.rs), preview and background recovery belong to the embedded integration.

Lumen Community embeds `src/agents/harness/` and `src/tools/prism.rs` under `crates/lumen-engine/`. With both repositories checked out, compare those paths using `python3 build.py verify --host ../lumen-community`.

</details>

## Tests

```sh
python3 build.py build
cargo test --locked
python3 tests/cli.py
```

The CLI tests use temporary projects and a mock provider. Leave port 11434 on localhost free for the test server. Embedded harness tests run in Lumen Community.

## License

Prism source is licensed under [Apache-2.0](LICENSE). The generated watercolor cover is separate artwork.

[Contributing](CONTRIBUTING.md) · [Report a security issue privately](SECURITY.md)
