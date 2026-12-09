# Slackline desktop workspace

The Rust desktop client: a daemon that owns the Slack session, the store, AI jobs and
plugins, plus any number of clients. The plan is in
[`docs/desktop-rust-plan.md`](../docs/desktop-rust-plan.md).

The daemon shares its files with the terminal client in this repository:

| Path | Used by |
| --- | --- |
| `~/.config/slackline/config.toml` | both |
| `~/.slackline/slackline.log` | both |
| `~/.slackline/slackline.db`, `~/.slackline/slackline.sock` | the daemon |

## Use it today

The command-line tool is the first client. It needs a Slack web session, as the
terminal client does.

```sh
cargo build -p slackline-cli
alias slackline-desktop=target/debug/slackline-desktop

slackline-desktop auth login           # paste the xoxc token and the d cookie; saved in the Keychain
slackline-desktop daemon start         # keeps Slack current in the background
slackline-desktop ls                   # conversations, unread count, kind and id
slackline-desktop read C0123456789     # recent messages
slackline-desktop send C0123456789 hello
slackline-desktop thread C0123456789 1700000000.123456
slackline-desktop find alice
slackline-desktop search "release plan"
slackline-desktop watch                # live events until Ctrl+C
slackline-desktop daemon status
slackline-desktop daemon stop
```

`daemon run` keeps the daemon in the foreground, for watching its output. `--socket`
points every command at another daemon.

The session is found in this order: `SLACK_TOKEN` and `SLACK_COOKIE`, the Keychain,
then `[slack]` in the shared `config.toml`.

## Crates

| Crate | Holds |
| --- | --- |
| `slackline-core` | The unified model every source maps onto, and how an item's relevance is decided |
| `slackline-protocol` | Client requests, results and events; plugin messages; line framing |
| `slackline-store` | The SQLite cache, with stale-write and deletion rules, and paging |
| `slackline-secrets` | The Keychain and the Slack web session |
| `slackline-config` | File locations, `config.toml`, preferences, plugin manifests |
| `slackline-logging` | The shared, redacted log file |
| `slackline-slack` | Slack's web API, the live WebSocket, mrkdwn and translation to the model |
| `slackline-daemon` | The engine that keeps the store current, the socket, and a client of it |
| `slackline-cli` | The `slackline-desktop` command |

The store blocking calls run on the blocking thread pool through one lock; nothing on
the async runtime holds it.

## Develop

Requires a stable Rust toolchain (1.85 or newer).

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

The ordinary tests never touch the Keychain, Slack, or your `~/.slackline`. The daemon's
tests drive it end to end against an in-memory source and a real socket. One test in
`slackline-secrets` uses the real Keychain and is skipped unless you ask for it:

```sh
cargo test -p slackline-secrets -- --ignored
```

## Supported system

macOS 27.0.1 (26A434) or later on Apple Silicon. The app bundle sets
`LSMinimumSystemVersion`, and the packaging build sets `MACOSX_DEPLOYMENT_TARGET` to
the same version.

## Not built yet

- Browser sign-in: the session is pasted for now.
- The followed-threads feed, and threads you replied to showing as "Following" before
  you open them.
- Typing is not forwarded to Slack.
- The desktop window (phase 2), AI features (phase 3), and plugins (phases 4 and 5).
