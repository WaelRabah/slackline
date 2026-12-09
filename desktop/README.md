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

The command-line tool is the first client. To sign in, it opens a browser window for
Slack: sign in there and open your workspace, and the window closes on its own. The
browser it opens uses a profile of its own that is deleted afterwards, so the browser
you browse with, and its profiles, are never read.

```sh
cargo build -p slackline-cli
alias slackline-desktop=target/debug/slackline-desktop

slackline-desktop auth login           # sign in in a browser; the session is saved in the Keychain
slackline-desktop auth login --manual  # paste the xoxc token and the d cookie instead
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

`auth login --workspace NAME` opens one workspace's sign-in page, and `--browser PATH`
names the browser to open: Chrome, Chromium, Brave or Edge. The first one installed is
used otherwise.

To open the window:

```sh
cargo build -p slackline-app
target/debug/slackline-app
```

It starts the daemon if it is installed beside it or in the same `target` directory.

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
| `slackline-ai` | The provider client, transcripts, summaries and the assistant's tools |
| `slackline-signin` | Sign-in through a browser |
| `slackline-app` | The window |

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
tests drive it end to end against an in-memory source and a real socket. The sign-in tests start a real headless browser
when one is installed (`SLACKLINE_TEST_BROWSER` names it) and answer every request it
makes inside the test. One test in
`slackline-secrets` uses the real Keychain and is skipped unless you ask for it:

```sh
cargo test -p slackline-secrets -- --ignored
```

## Supported system

macOS 27.0.1 (26A434) or later on Apple Silicon. The app bundle sets
`LSMinimumSystemVersion`, and the packaging build sets `MACOSX_DEPLOYMENT_TARGET` to
the same version.

## In the window

- Conversations with unread counts, threads, reactions, image previews and search.
- A conversation's summary, above its messages: it is loaded when the conversation
  opens, and `s` or **Refresh** writes a new one.
- **Catch up**: what was missed across unread conversations, written once a day by the
  daemon after 11:00, or on request.
- **Assistant**: questions answered from the conversations it reads.
- **Latest**: the messages that needed you and the summaries that finished, newest
  first. Opening an entry shows its message; dismissing it removes it from the feed.
- Speech to text in the composer, when a transcription model is set and `ffmpeg` is
  installed (`brew install ffmpeg`).

`target/debug/slackline-app --demo` opens it with sample conversations and no daemon.

## Not done, or not verified

- Nothing here has been run against a real Slack workspace or a real AI provider. The
  automatic tests use an in-memory Slack source and a local service that answers like a
  provider.
- Sign-in has been tested with a real browser whose requests were all answered inside
  the test, not with a real workspace.
- Speech to text has not been run with a microphone and a provider.
- The followed-threads feed is not served by the daemon yet, and typing is not sent to
  Slack.
- The window does not yet save its appearance and notification settings between runs.
- Plugins (phases 4 and 5) are not started.
