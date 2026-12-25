# Contributing to Prism

Keep changes focused and include a test demonstrating the behavior. Use synthetic projects, dummy credentials and local HTTP fixtures. Keep real provider calls opt-in. Do not include prompts, response captures or local paths from a real session.

Run the commands in the [test guide](README.md#tests). For changes to shared files, also test the matching files in a disposable Lumen Community checkout using `cargo test --locked -p lumen-engine --lib agents::harness::`. Record which operating systems and model formats you tested. The embedded modules use the host's types and are tested in that workspace.

Submit changes under Apache-2.0. Follow the [private reporting instructions](SECURITY.md) for sensitive issues.

The manual **Native checks** workflow builds and tests on Linux, Windows and macOS. It does not publish artifacts or run on incoming pull requests.
