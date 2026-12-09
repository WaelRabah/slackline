# Slackline Desktop (Rust) — Plan

A Rust desktop client for Slackline with the same features as the Go TUI, built as a
**daemon + multiple clients**, with a **plugin system** so GitLab and Monday.com can be
enabled later and merged into one work view.

Decisions already made:

| Decision | Choice |
| --- | --- |
| GUI toolkit | iced (pure Rust, Elm architecture) |
| Code location | Cargo workspace in this repo under `desktop/` |
| Plugins | External processes, declared by a TOML manifest, JSON over stdio |
| Monday.com scope | Items assigned to me, mentions & notifications, board activity |
| First platform | macOS 27.0.1 (26A434) or later, Apple Silicon; Linux/Windows later |
| Data directory | The TUI and the daemon share `~/.slackline` and `~/.config/slackline` |
| Monday.com boards | All boards for items, mentions and board activity |
| GitLab hosts | One host: the one `glab` is authenticated for |

---

## 1. Goals

1. **Feature parity** with the Go client: session login, channels/DMs, history and paging,
   sending, drafts, threads, read sync, unread counts, live WebSocket, typing, reactions and
   emoji picker, images and link cards, Slack mrkdwn, finder and message search, sections
   sidebar with the recent filter, sounds, Latest, private conversation summaries, AI
   summaries / daily catch-up, Unreads summaries, the assistant with tools, dictation,
   settings, themes, demo mode and redacted logging.
2. **Daemon architecture**: one background process owns Slack sessions, live connections,
   the store, AI jobs and plugins. Any number of clients (desktop app, CLI, later a menu-bar
   widget) connect to it. Work continues while no window is open.
3. **One place for work**: Slack, GitLab and Monday.com flow into one normalized model and
   one calm inbox. Slack is built in; GitLab and Monday.com are plugins that are off until
   enabled.
4. **Sleek and minimal**: signal first, low visual noise, keyboard-first, one accent color.

Non-goals for now: Windows/Linux packaging, Slack bot/API tokens (the session model stays
`xoxc` + `d` cookie), posting from the AI assistant, editing an installed Slack install.

The minimum system version is macOS 27.0.1 (26A434). The app bundle sets
`LSMinimumSystemVersion` and the workspace targets `aarch64-apple-darwin`
(`MACOSX_DEPLOYMENT_TARGET = 27.0.1`).

---

## 2. Architecture

```
┌────────────────┐  ┌──────────────┐  ┌─────────────────┐
│ iced desktop   │  │ CLI          │  │ menu-bar widget │   clients (any number)
│ app            │  │ `slackline`  │  │ (later)         │
└───────┬────────┘  └──────┬───────┘  └────────┬────────┘
        │   Unix domain socket, JSON-RPC 2.0 + server-push events
┌───────┴──────────────────────────────────────────────────────┐
│ slackline-daemon (tokio)                                     │
│  core model · store (SQLite) · secrets (Keychain)            │
│  source registry · Slack source (HTTP + RTM WebSocket)       │
│  AI service · scheduler · plugin host · notification policy  │
└───────┬──────────────────────────────────────┬───────────────┘
        │ stdio, newline-delimited JSON        │
┌───────┴────────┐                    ┌────────┴────────┐
│ plugin-gitlab  │                    │ plugin-monday   │   plugin processes
└────────────────┘                    └─────────────────┘
```

### Daemon

- One daemon per user. The CLI and the app start it on demand and reuse a running one.
  `slackline daemon install` registers a launchd agent later, so digests and plugin sync
  run with no window open.
- Shares its files with the TUI:

  | Path | Owner | Use |
  | --- | --- | --- |
  | `~/.config/slackline/config.toml` | TUI and daemon | settings; the TUI also keeps its session here |
  | `~/.config/slackline/state-*.json` | TUI | TUI sidebar state; the daemon never writes it |
  | `~/.slackline/slackline.log` | TUI and daemon | one append-only log in the same format |
  | `~/.slackline/slackline.db` | daemon | SQLite store |
  | `~/.slackline/slackline.sock` | daemon | client socket |
  | `~/.config/slackline/plugins/*.toml` | daemon | plugin manifests |

- Listens on `~/.slackline/slackline.sock` (directory `0700`, socket `0600`), JSON-RPC 2.0
  requests plus server-push notifications: `item.created`, `item.updated`,
  `space.updated`, `connection.changed`, `typing`, `summary.ready`, `plugin.changed`,
  `log.entry`.
- Per-client state stays client-side (focus, open panes, drafts in progress). Shared state
  (read markers, summaries, plugins, settings) lives in the daemon so every client agrees.
- Owns the credential-safe behaviors of the Go client: no redirects, bounded response
  bodies, bounded reconnect backoff, `Retry-After` cooldowns, single-shot writes (a send
  is never retried automatically), and redaction before anything is logged.

### Store

- SQLite (WAL) under `~/.slackline/`, file mode `0600`, via `rusqlite` with versioned
  migrations.
- Tables: accounts, users, spaces, items, item_threads, reactions, read_markers, drafts,
  summaries, notifications_log, plugins, plugin_cursors, kv (settings, section folds,
  recent-conversation activity).
- Clients read through the daemon. The daemon reads from the store first, then refreshes
  from the source, so opening a conversation is instant.

### Secrets

- macOS Keychain through the `keyring` crate: `slackline.slack.<team_id>`, plugin tokens
  under `slackline.plugin.<id>`. Values are zeroized in memory after use.
- Resolution order for the Slack session: `SLACK_TOKEN`/`SLACK_COOKIE` environment
  variables, then the Keychain, then `[slack]` in the shared `config.toml`. A session saved
  by the daemon goes to the Keychain only; the TUI's file is never rewritten.

### Sources

A source is anything that produces work items: Slack (built in), GitLab, Monday.com.
Both the built-in Slack source and external plugins implement the same logical interface:

```rust
#[async_trait]
pub trait Source: Send + Sync {
    fn id(&self) -> &str;                           // "slack", "gitlab", "monday"
    async fn sync(&self, tx: &dyn Sink) -> Result<()>;          // full/inc incremental pull
    async fn fetch_space(&self, space: &str, around: Option<Cursor>, tx: &dyn Sink) -> Result<()>;
    async fn fetch_thread(&self, space: &str, thread: &str, tx: &dyn Sink) -> Result<()>;
    async fn mark_read(&self, space: &str, item: &str) -> Result<()>;
    async fn send(&self, space: &str, thread: Option<&str>, body: &Body) -> Result<Item>;
    async fn listen(&self, tx: &dyn Sink) -> Result<()>;        // live events, if supported
    async fn shutdown(&self);
}
```

Upserts are idempotent on `(account_id, item_id)`. Stale responses can never overwrite
newer live events (same ordering rule as the Go client).

---

## 3. Unified model (`slackline-core`)

Every source maps onto the same types so one view can mix them:

| Type | Meaning | Slack | GitLab | Monday.com |
| --- | --- | --- | --- | --- |
| `Account` | A signed-in source instance | workspace | GitLab host | account |
| `Space` | A container | channel / DM / group DM | project | board |
| `Item` | A unit of content | message or thread reply | MR, issue, note | item, update |
| `Person` | Author | user | user | user |
| `Activity` | A change worth surfacing | new reply, mention | review requested, comment, merged | assigned, status change, mention |
| `Attachment` | File, image or link card | file / unfurl | diff stats, pipeline badge | columns summary |

`Item` carries the fields the UI needs regardless of source: author, time, edit time,
rich-text body, deep link (`permalink` / web URL), thread id, reply count, reactions,
`state` (`open` / `merged` / `closed` / `done` / …), and a **relevance** class used by the
inbox:

- `needs_you`: DMs, @mentions, replies in threads you follow, review requested,
  assignments, questions asked of you.
- `following`: activity in conversations, MRs or items you took part in.
- `fyi`: everything else.

Sources determine relevance from facts (mentions, assignment, participation), never from
guessing. The AI digest may *describe* items, but never reclassify them.

---

## 4. Plugin system

### Manifest

`~/.config/slackline/plugins/<id>.toml`:

```toml
[plugin]
id = "gitlab"
name = "GitLab"
version = "0.1.0"
exec = "/Applications/Slackline.app/Contents/Resources/plugins/plugin-gitlab"
enabled = false
capabilities = ["items", "activity", "read", "send"]

[settings]           # non-secret, user editable
host = "gitlab.com"
projects = ["team/api", "team/web"]

[secrets]            # names of Keychain entries the plugin may request
token = "slackline.plugin.gitlab.token"
```

- `enabled = false` by default. Turning a plugin on is an explicit action in Settings
  (or `slackline plugin enable gitlab`).
- Missing executable, crash, or bad protocol: the plugin is marked `error`, its sources
  disappear from the UI, and Slack is unaffected.

### Wire protocol (daemon ↔ plugin, stdin/stdout, one JSON object per line)

Daemon → plugin:

- `initialize` { protocol, plugin_id } → plugin answers with its capabilities.
- `start` { settings, cursor } — begin incremental sync.
- `sync` — pull now.
- `fetch_space` / `fetch_thread` / `mark_read` / `send` { request_id, … } (mandatory only
  if the capability is declared).
- `secrets.get` response (values arrive only in the plugin's memory, never on disk).
- `shutdown`.

Plugin → daemon:

- `items.upsert` { space?, items[] }, `space.upsert`, `activity.emit`,
  `cursor.commit` { cursor } (sync resumes here after restart),
- `status` { state: idle | syncing | error, detail }, `log` { level, message }.

Rules: stdout is protocol only (logs go to stderr, redirected into the redacted daemon
log); 16 MB per message; requests time out; a plugin that is unresponsive is restarted with
backoff; the daemon redacts anything matching a secret before logging.

### First-party plugins

- **`plugin-gitlab`** (Rust) wraps the installed `glab` command: `glab auth status` for
  readiness, `glab api` for REST/GraphQL, `glab mr list --reviewer=@me`, `--author=@me`,
  `glab issue list --assignee=@me` and notes. Each command gets a timeout and `--output json`.
  Brings in: MRs awaiting your review, your open MRs and their pipeline status, issues
  assigned to you, and comments that mention you. Deep links open in the browser.
  No GitLab token is stored; `glab` owns its own authentication. One host only for now:
  the one `glab` is signed in to.
- **`plugin-monday`** (Rust) uses the Monday GraphQL API v2 with a token in the Keychain.
  Brings in: items assigned to you (status, due date, last update), posts that mention you
  and notification entries, and recent activity across all boards.

Both are built in Phase 5, after the plugin host exists and has been proven with a
reference plugin.

---

## 5. Desktop client

### Structure

- iced application, Elm architecture: `update(Message) -> Task<Message>`, async work via
  `Task` and a subscription fed by the daemon connection.
- Layers: `connection` (RPC client, reconnect, event fan-out) · `state` (pure view-model,
  unit-tested without a window) · `view` (iced widgets) · `theme` (design tokens) ·
  `platform` (sounds, notifications, deep links, window chrome).
- Migrations of large messages are never needed: the client holds ids and asks the daemon
  for data; the store is the source of truth.

### Design principles

1. **One accent, calm surfaces.** Near-monochrome palette (Mint / Ocean / Amber accent
   themes carried over), muted grays for secondary text, thin 1 px separators, no bubbles,
   no heavy shadows, generous line height.
2. **Signal first.** The default view is **Needs you** across all enabled sources. Unread
   conversations show a dot, not a number; counts appear only where they mean something
   (needs-you total, thread replies).
3. **Keyboard first.** `⌘K` command palette for everything (jump, search, react, settings,
   toggle plugin). `j`/`k`, `Enter`, `Esc`, `r` reply, `s` summarize, `e` react, `x` mark
   read — the same muscle memory as the TUI.
4. **Progressive disclosure.** Threads open in a right-hand drawer that slides over the
   conversation. Plugin sources appear in the rail and sidebar only when enabled. Bot and
   integration bursts collapse into one line ("3 alerts · expand").
5. **Same shape for every source.** A Slack thread, a GitLab MR and a Monday item render
   with the same row anatomy: source glyph, author, one-line preview, time, state chip,
   deep link.
6. **Quiet notifications.** One subtle chime for needs-you items only; desktop banners are
   batched (at most one per conversation per minute) and respect a quiet-hours setting.

### Layout

```
┌──┬──────────────┬───────────────────────────────────────┬──────────────┐
│  │ Needs you  3 │ #release-planning                      │ Thread       │
│⊙ │ Inbox        │ Alice Chen  10:42   @you can you …    │ Alice Chen   │
│⊕ │ Latest       │ ▸ 2 replies                            │ Bob          │
│▤ │ Threads      │                                        │ ▸ reply box  │
│◉ │ Assistant    │ Bob  10:45                             │              │
│⚙ │ Settings     │ Pipeline fixed, MR !412 merged  ⊕      │              │
│  ├──────────────┤                                        │              │
│git│#a Channel  ●│ ── summary · What's happening ─────    │              │
│mon│#b Channel   │ …                                     │              │
│  │ DMs          │ ┌──────────────────────────────────┐   │              │
│  │  Alice     ● │ │ Message #release-planning   ⏎ send│   │              │
│  └──────────────┴─┴──────────────────────────────────┴───┴──────────────┘
 rail   list                    messages                     drawer
```

The rail's bottom holds the enabled sources (Slack always; GitLab and Monday.com when
enabled). Selecting one filters the list to that source; a combined view shows all.

### Feature mapping (Go TUI → desktop)

| Go TUI | Desktop |
| --- | --- |
| Sidebar sections, fold, recent-14-day filter | List pane with collapsible sections, `⌘K` searches everything, recent filter kept |
| Panes (channels / messages / thread / composer) | Three panes, focus ring shown subtly, `Tab` cycles |
| Finder `?` message search | `⌘K`, then `?` for messages |
| Image viewer `v` | Image overlay with arrows |
| Settings `,` | Settings sheet: AI provider (masked key), theme, sounds, recent days, plugins, quiet hours |
| `--demo` | `--demo` on both daemon and app, same fixture data, no network |
| Logs `~/.slackline/slackline.log` | Same path, same format and redaction |

---

## 6. Workspace layout

```
desktop/
  Cargo.toml                    workspace, lints, profiles
  crates/
    slackline-core              unified model, relevance classification, errors
    slackline-protocol          client RPC types, plugin wire types (serde, versioned)
    slackline-store             SQLite schema and migrations, repositories
    slackline-secrets           Keychain wrapper, zeroize helpers
    slackline-config            config.toml (TOML), migration from Go config
    slackline-logging           redaction, rotation at 5 MB, 0600
    slackline-source            Source trait, registry, sink, ordering rules
    slackline-slack             session client, RTM WebSocket, mrkdwn, emoji, auth
    slackline-ai                OpenAI-compatible client, summaries, assistant tools
    slackline-plugin-host       manifests, process lifecycle, stdio protocol, health
    slackline-daemon            binary: orchestration, RPC server, scheduler
    slackline-cli               binary: daemon start/stop/status, auth, plugin, send
    slackline-app               binary: iced desktop client
    slackline-app-ui            view-model + theme (window-independent, unit-tested)
  plugins/
    gitlab/                     plugin-gitlab
    monday/                     plugin-monday
  packaging/macos/              .app bundle script, Info.plist, icon, launchd plist
```

Crate boundaries follow phase needs: early phases only need core, protocol, store,
secrets, config, logging, source, slack, daemon, cli, app. `slackline-ai`, the plugin
host and the plugins are added in their phases.

Key dependencies: `tokio`, `iced` (with `tokio` runtime), `serde`/`serde_json`/`toml`,
`rusqlite` (bundled SQLite), `reqwest` (rustls, no default features), `tokio-tungstenite`,
`keyring`, `zeroize`, `tracing` + a redacting layer, `fuzzy-matcher`, `emojis`, `image`,
`rodio`, `directories`, `thiserror`, `arc-swap`.

---

## 7. Phases

### Phase 0 — Foundation

Status: done. The crates below build, pass clippy with warnings denied, and are covered
by unit tests; CI runs the same checks.

- Cargo workspace, rustfmt + clippy in CI next to the Go checks.
- `slackline-core`: ids, rich text, accounts, spaces, items, activity, relevance rules.
- `slackline-protocol`: client RPC and events, plugin messages, line framing.
- `slackline-store`: schema v1 with migrations, stale-write and tombstone rules, paging.
- `slackline-secrets`: Keychain store, Slack session validation and resolution order.
- `slackline-config`: shared paths, `config.toml`, preferences that keep the session and
  unknown keys, plugin manifests.
- `slackline-logging`: one append-only log in the terminal client's format, redaction,
  rotation at 5 MB.

### Phase 1 — Daemon core + Slack source

Status: done, except what the list marks as later.

- `slackline-slack`: `reqwest` client with the Go client's safety rules; `auth.test`,
  `users.conversations`, `users.list`, `conversations.history` / `replies`, `chat.postMessage`,
  `conversations.mark`, thread mark, `client.counts`, `users.channelSections.list`,
  `search.messages`, `reactions`, `conversations.open` / `info`.
- Live WebSocket with `rtm.connect` + `client.getWebSocketURL` fallback, validated
  `wss://*.slack.com`, 20 s pings, reconnect backoff that resets after 30 s connected.
- Slack mrkdwn → rich text (bold, italic, strike, code, fences, quotes, lists, links,
  mentions, date tokens); emoji shortcodes → Unicode with aliases and skin tones;
  attachments and Block Kit text.
- `slackline-daemon`: the engine (store first, source when the store lacks older items;
  relevance decided once on the way in; read positions sent after a 5 s debounce; 15 s
  activity poll; live events applied and pushed to clients), the socket server and a
  client of it.
- `slackline-cli` (`slackline-desktop`): `daemon run|start|stop|status`, `auth
  login|check|logout` (pasted session, saved in the Keychain), `ls`, `read`, `thread`,
  `send`, `find`, `search`, `mark`, `watch`.
- Left for later phases: the followed-threads feed, and forwarding typing.
- Exit criterion met: with the CLI alone, a user can sign in, list conversations, read
  history and threads, send, and see live events; the automated tests do the same
  against an in-memory source.

### Phase 2 — Desktop client MVP

Status: done, as `slackline-app-ui` turned out to be one crate, `slackline-app`, whose
state and update functions are tested without a window. The bundle is built by
`desktop/packaging/macos/bundle.sh`, and CI builds and verifies it on macOS 27.

- `slackline-app-ui` view-model (pure, tested) + `slackline-app` iced shell.
- List pane (sections, folds, recent filter, unread dots, typing markers), messages pane
  (history paging, thread drawer, summary card slot), composer (drafts per conversation,
  emoji `:name:` dropdown), `⌘K` palette with users and message search.
- Read sync with 5 s coalescing, `NEW` markers, connection status in the title bar.
- Dark/light following the system, three accent themes, demo mode.
- macOS `.app` bundle (unsigned, as today) built by a script; `--demo` for screenshots.

### Phase 3 — Parity features

Status: done, with the limits listed after the list.

- Reactions picker with fuzzy search; image previews and overlay viewer; link cards;
  file cards; sounds (`rodio`, Slack's `knock_brush.mp3` when Slack is installed);
  typing indicators.
- `slackline-ai`: provider client (HTTPS only except localhost, no redirects, masked
  key), private conversation summaries (auto on open, `s` to regenerate), AI summary /
  daily catch-up at 11:00 driven by the daemon scheduler (so it runs with no window
  open), Unreads summaries, assistant with `list_conversations` and `get_messages`
  tools, Latest feed.
- Browser sign-in: launch Chrome/Chromium/Brave/Edge with a temporary profile over CDP
  and capture the `xoxc` / `d` pair, with manual paste kept as the fallback.
- Dictation (`ffmpeg` capture + `/v1/audio/transcriptions`) when a transcription model
  is configured.
- Desktop notifications with the batching policy.

What is verified, and what is not:

- Summaries, the catch-up and the assistant are tested end to end through the daemon
  against a local service that answers like a chat-completions provider. No real
  provider has been called.
- Sign-in is tested with a real headless Chrome whose every request is answered inside
  the test, so nothing reaches Slack. It has not been used to sign in to a real
  workspace.
- Dictation is built and its draft handling is tested. The recording and the
  transcription have not been run: that needs a microphone and a real provider.
- Nothing in this desktop client has been run against a real Slack workspace yet; the
  Slack source is exercised against an in-memory source and recorders.

Open, and known:

- Threads that are followed do not yet arrive from the daemon (`Threads` answers an
  empty page), and typing is not forwarded to Slack.
- The window does not save its appearance and notification settings between runs; the
  accent, sounds and AI settings are saved in the shared `config.toml`.
- A few emoji whose sign also exists in text fonts (`coffee`, `raised_hands`) are drawn
  in their text form in message bodies.
- Sign-in is from the command line; the window shows the command when no workspace is
  signed in, and the daemon reads the session when it starts.

### Phase 4 — Plugin host

- `slackline-plugin-host`: manifest loading, enable/disable, process lifecycle, stdio
  protocol with framing limits and timeouts, cursors, health and restart with backoff,
  secret brokering from the Keychain.
- A small reference plugin used by tests and as a template.
- Protocol shown in Settings → Plugins (installed, enabled, state, last sync, error),
  and a source switch in the rail. Sources other than Slack are hidden when no plugin
  is enabled.

### Phase 5 — GitLab and Monday.com plugins

- `plugin-gitlab` via `glab`; `plugin-monday` via GraphQL API v2.
- Needs-you entries for review requests, assignments and mentions; activity rows for
  comments, merges and status changes; state chips; deep links.
- Unified Needs you / Inbox / Latest across enabled sources, with per-source filtering.
- Exit criteria: with GitLab enabled, a review request and a Slack mention appear in the
  same list with the same row anatomy; disabling the plugin removes it without a restart
  of the Slack side.

### Phase 6 — Multi-client, packaging, polish

- `slackline send`, `slackline unread`, `slackline summary` CLI commands on the same RPC.
- launchd agent install/uninstall; daemon idle policy.
- Menu-bar widget as a second client (later, optional).
- Sparkle-style auto-update or a simple version check, signing/notarization when
  Developer ID credentials exist.
- Linux groundwork: secret-store abstraction, packaging notes.

---

## 8. Testing

- **Unit** with HTTP fixtures (`wiremock`) and recorded WebSocket frames for every Slack
  call and event type: redirects refused, size caps, `Retry-After`, stale-history ordering,
  invalid session errors, cursor loops.
- **Store** tests against a temp SQLite file: migrations, upsert idempotence, read markers.
- **View-model** tests with no window: navigation, focus, drafts, unread transitions.
- **Protocol** conformance tests for the plugin host using a fake plugin process
  (framing limits, timeouts, crash → restart, secret redaction).
- **End-to-end** app + daemon in `--demo` mode on a throwaway socket.
- A receive-only live check behind an env flag, as in the Go repo; ordinary tests never
  contact Slack, AI providers, GitLab or Monday.com.

---

## 9. Risks and mitigations

| Risk | Mitigation |
| --- | --- |
| Slack internal session endpoints change | Mirror the Go client method for method; errors surface in the status bar; polling remains when live fails |
| Browser cookie capture in Rust (the Go version uses chromedp) | Done in Phase 3 through the browser's debugger over localhost, with a test on a real headless browser; pasting a session stays as the fallback |
| iced rendering of long message lists | Virtualized list, image cache bounded in memory, rich text cached per message |
| Plugins misbehave | Process isolation, protocol limits, per-plugin state, disable without restart |
| `glab` not installed or unauthenticated | Plugin reports a clear prerequisite in Settings; nothing else is affected |
| Credentials on disk | Keychain only, `0600` files, redaction in logs, migration keeps the old file untouched |

---

## 10. Resolved questions

1. The TUI and the daemon share `~/.slackline` and `~/.config/slackline`; see the table in
   section 2 for which files each one owns.
2. Minimum macOS version: 27.0.1 (26A434).
3. Monday.com board activity covers all boards.
4. GitLab: one host for now, the one `glab` is authenticated for.
