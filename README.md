<div align="center">

# agent-control
agent-control is a local implementation of Cursor's backend.
<br>
<br>

[User Guide](https://docs.leokun.cn) · [Download](https://github.com/linanwanttodo/grok-build-byok/releases/latest) · [Report an Issue](https://github.com/linanwanttodo/grok-build-byok/issues) · [中文版本说明](./README-CN.md)

[![Release](https://img.shields.io/github/v/release/linanwanttodo/grok-build-byok?style=flat-square)](https://github.com/linanwanttodo/grok-build-byok/releases/latest)
[![Downloads](https://img.shields.io/github/downloads/linanwanttodo/grok-build-byok/total?style=flat-square)](https://github.com/linanwanttodo/grok-build-byok/releases)
[![License](https://img.shields.io/github/license/linanwanttodo/grok-build-byok?style=flat-square)](./LICENSE)
[![Platforms](https://img.shields.io/badge/platform-macOS%20%7C%20Windows%20%7C%20Linux-lightgrey?style=flat-square)](https://github.com/linanwanttodo/grok-build-byok/releases/latest)



</div>

![Connect agent-control to a wide range of model APIs](./images/en-brand-1.png)

![agent-control dashboard](./images/en-home-1.png)

## About

agent-control is an open-source local model gateway for Cursor. It runs a service on your machine that connects Cursor to the model APIs you configure, routes model requests through your own providers, and preserves Cursor Agent capabilities such as tool calling, Skills, and MCP.

agent-control is a fork of [leookun/cursor-byok](https://github.com/leookun/cursor-byok), independently maintained.

You can connect OpenAI- and Anthropic-compatible services, customize endpoints, model IDs, API keys, and request parameters, and use model channels beyond the options built into the platform.

> [!IMPORTANT]
> agent-control is free and open source, but the model APIs you connect may charge for usage. This is an independent project and is not affiliated with or endorsed by Cursor or its developers.

## Features

- **Bring your own model channels:** Configure your own API endpoint, credentials, and model IDs.
- **Multiple API protocols:** Use OpenAI- and Anthropic-compatible APIs or a custom endpoint.
- **Model management:** Add, duplicate, edit, reorder, and batch-test multiple model configurations.
- **Connection benchmarks:** Measure time to first token, generation speed, and inspect raw provider responses.
- **Agent workflows:** Keep tool calling, Skills, MCP, and multi-turn conversations available.
- **Session metrics:** Track token usage, cache hit rate, conversation turns, and estimated value.
- **Cross-platform:** Run on macOS, Windows, and Linux.

## Quick Start

1. Download the latest build for your platform from [GitHub Releases](https://github.com/linanwanttodo/grok-build-byok/releases/latest).
2. Launch agent-control, open **Model Settings**, and enter the endpoint, API key, and model ID.
3. Test the model configuration. Once it passes, return to the dashboard and start the service.
4. After upgrading Cursor or configuring a model for the first time, quit Cursor completely and restart it, then start a new conversation and select the configured model.

For complete installation steps, system configuration, and Frequently Asked Questions, see the [User Guide](https://docs.leokun.cn).

## Remote SSH

Use **Cursor 3.21.16 or newer**. Keep agent-control running on your local machine, with local CA (certificate authority), proxy integration, and model configuration completed. Open **Cursor → Remote SSH guide** in agent-control for the same instructions and a copyable setting.

1. Connect to your SSH host in Cursor.
2. In Cursor Settings, select **Remote [SSH: host]** and open that host's remote settings JSON. Set this once per SSH host, not only in local User or workspace settings. Merge this property without replacing your other settings:

   ```json
   {
     "cursorAgentHost.remoteInferenceRoute": "always"
   }
   ```

3. Save, then run **Developer: Reload Window** from the command palette.
4. Start a **new chat**, select a configured BYOK model explicitly (not **Auto**), and send a request. An existing chat does not validate the new route.

```text
SSH workspace / remote Agent
    → Cursor's native inference route → local Cursor client
    → local agent-control → configured model provider
Tool execution remains in the SSH workspace.
```

This route requires **no SSH tunnel and no local CA installation on the remote host**. Keep the local service bound to loopback; do not expose it publicly or copy CA private keys to the remote host.

The application's **Local: on/off** labels describe local proxy configuration only. Neither those labels nor a successful local model test verifies Remote SSH. Agent streaming, remote file and terminal tools, search, WebFetch, MCP, Skills, Tab, and commit generation must be checked separately; this setup guide is not a claim that every feature has passed end-to-end SSH testing. See the [Remote SSH verification checklist](./docs/remote-ssh.md).

### Troubleshooting Remote SSH

- **A remote process cannot connect to `127.0.0.1` or `localhost`:** those addresses refer to the remote machine when used there, not your local desktop. Check the effective **Remote [SSH: host]** setting, reload the window, and test a new chat before changing ports or networking.
- **Certificate errors:** diagnose these separately from loopback connection failures. Record the failing process, destination, and certificate error. Check the trust configuration on the machine making that connection. A certificate error alone does not prove that a tunnel or remote installation of the local CA is needed. Keep TLS verification enabled and never share CA private keys or credentials.

## Model Management

Model configurations support both OpenAI and Anthropic API protocols. Each model channel can independently define its context window, maximum output tokens, reasoning effort, custom headers, and additional request parameters.

For DeepSeek tool conversations, select **Chat Completions API** when a gateway's Responses conversion returns HTTP 400 after successful tool calls. This keeps reasoning enabled. The Chat adapter preserves DeepSeek's plain reasoning when continuing a conversation previously routed through Responses, and sends an explicit empty reasoning string for a tool turn that produced no reasoning. See the [DeepSeek thinking-mode requirements](https://api-docs.deepseek.com/guides/thinking_mode/).

Changing the protocol changes the configured model ID exposed to Cursor. Select the saved model again in the conversation, then verify an Agent task that reads a file and uses its result; a connectivity test alone does not verify tool-result continuation.

![agent-control model settings](./images/en-model-1.png)

## How It Works

```text
Cursor client
    │
    │ Agent requests and tool results
    ▼
agent-control local service
    │
    │ OpenAI- / Anthropic-compatible requests
    ▼
Your model API
```

agent-control handles protocol adaptation, model request forwarding, tool-call coordination, and conversation state on your machine. API keys and application settings are stored locally; requests are still sent to the model provider you configure.

## Why This Project

Many Agent products bundle their tool capabilities with a fixed set of models, subscriptions, and billing options, leaving users limited to the channels offered by the platform.

agent-control is built to return model choice to the user. Developers can make full use of the APIs and credits they already have, choose the models and providers that fit their needs, and self-host related services when required.

## Roadmap

The project will continue to improve model compatibility, Agent tooling, local runtime stability, and the self-hosting experience while exploring support for more IDE, chat, and Agent workflows.

See the [release roadmap](https://github.com/linanwanttodo/grok-build-byok/discussions/32) for plans and progress.

## Community and Support

- [User Guide](https://docs.leokun.cn)
- [GitHub Issues](https://github.com/linanwanttodo/grok-build-byok/issues)
- [Telegram community](https://t.me/cursor_byok)
- QQ groups: `1095916242`, `1094411438`, `1095918002`, `1094419321`



## Development and Contributing

Issues and pull requests are welcome. See the [Contributing Guide](./CONTRIBUTING_EN.md) for prerequisites, build commands, project structure, and contribution guidelines.

### Build a standalone desktop executable

From the repository root, with Node.js, Rust, and the platform's Tauri prerequisites installed:

```sh
cd apps/desktop
npm ci
npm run tauri:build -- --no-bundle --ci -- --locked
```

The Tauri build command builds and embeds the frontend and enables its production asset path. A bare `cargo build --release -p cursor-byok-desktop` still selects the development frontend proxy and requires Vite on port 1420; without it, the management window displays `frontend development server is unavailable`.

Before deploying the executable, verify that its management window opens with the development server stopped and that the embedded HTML, JavaScript, and CSS load successfully. The local gateway can serve Agent requests even when the management frontend is unavailable.

## Contributors

<a href="https://github.com/linanwanttodo/grok-build-byok/graphs/contributors">
  <img src="https://contrib.rocks/image?repo=linanwanttodo/grok-build-byok" />
</a>


## License

This project is open source under the [MIT License](./LICENSE).
