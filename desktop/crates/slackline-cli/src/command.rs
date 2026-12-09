//! What each subcommand does.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command as Process, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use clap::Subcommand;
use slackline_core::{Item, Key};
use slackline_daemon::{Client, Engine, SlackSource, share};
use slackline_protocol::{
    Ack, ClientCall, Event, FindResults, History, People, SearchResults, SessionInfo, Spaces,
};
use slackline_secrets::{Session, session_entry_names};
use slackline_store::Store;

use crate::{Failure, format, keychain, paths, session, socket_path};

const DEFAULT_LIMIT: u32 = 40;

#[derive(Subcommand)]
pub enum Command {
    /// Run or control the daemon that keeps Slack current
    Daemon {
        #[command(subcommand)]
        action: DaemonAction,
    },
    /// Sign in to Slack with a web session
    Auth {
        #[command(subcommand)]
        action: AuthAction,
    },
    /// List conversations
    Ls {
        /// Include muted conversations
        #[arg(long)]
        all: bool,
    },
    /// Show a conversation's recent messages
    Read {
        conversation: String,
        /// How many messages
        #[arg(short, long, default_value_t = DEFAULT_LIMIT)]
        limit: u32,
    },
    /// Show a thread
    Thread {
        conversation: String,
        /// The thread's first message, by its timestamp id
        id: String,
        /// How many replies
        #[arg(short, long, default_value_t = DEFAULT_LIMIT)]
        limit: u32,
    },
    /// Send a message
    Send {
        conversation: String,
        /// The message; quote it if it starts with a dash
        #[arg(trailing_var_arg = true, required = true)]
        text: Vec<String>,
    },
    /// Find conversations and people by name
    Find { query: String },
    /// Search message text from the last two weeks
    Search { query: String },
    /// Mark a conversation read
    Mark { conversation: String },
    /// Print events as they arrive, until Ctrl+C
    Watch,
}

#[derive(Subcommand)]
pub enum DaemonAction {
    /// Run in the foreground
    Run,
    /// Start in the background and return
    Start,
    /// Ask the running daemon to stop
    Stop,
    /// Show signed-in workspaces and their connection state
    Status,
}

#[derive(Subcommand)]
pub enum AuthAction {
    /// Sign in to Slack in a browser window and save the session in the Keychain
    Login {
        /// Paste a session instead of opening a browser
        #[arg(long)]
        manual: bool,
        /// The browser to open, by its executable: Chrome, Chromium, Brave or Edge
        #[arg(long)]
        browser: Option<PathBuf>,
        /// The workspace to sign in to, by name
        #[arg(long)]
        workspace: Option<String>,
    },
    /// Check the saved session
    Check,
    /// Forget the saved session
    Logout,
}

pub async fn daemon(action: DaemonAction, socket: Option<&Path>) -> Result<(), Failure> {
    match action {
        DaemonAction::Run => daemon_run(socket).await,
        DaemonAction::Start => daemon_start(socket).await,
        DaemonAction::Stop => {
            connect(socket)
                .await?
                .call::<Ack>(ClientCall::Shutdown)
                .await?;
            println!("daemon stopping");
            Ok(())
        }
        DaemonAction::Status => {
            let info: SessionInfo = connect(socket).await?.call(ClientCall::Session).await?;
            if info.accounts.is_empty() {
                println!("No workspace is signed in. Run: slackline-desktop auth login");
            }
            for account in &info.accounts {
                println!("{}  {}", account.label, state_label(account.state));
            }
            Ok(())
        }
    }
}

fn state_label(state: slackline_core::AccountState) -> &'static str {
    match state {
        slackline_core::AccountState::Connecting => "connecting",
        slackline_core::AccountState::Live => "live",
        slackline_core::AccountState::Polling => "polling",
        slackline_core::AccountState::Reconnecting => "reconnecting",
        slackline_core::AccountState::Error => "error",
    }
}

async fn daemon_run(socket: Option<&Path>) -> Result<(), Failure> {
    let paths = paths()?;
    let log = slackline_logging::open(&paths.home)?;
    let socket = socket_path(socket)?;
    slackline_logging::info(
        "app",
        format!(
            "daemon starting, version {}; log file {}",
            slackline_daemon::VERSION,
            log.display()
        ),
    );
    let store = Store::open(&paths.database_file())?;
    let engine = Arc::new(Engine::new(share(store)).with_config_path(paths.config_file().into()));
    match session()? {
        Some(session) => match engine.add_source(Arc::new(SlackSource::new(session))).await {
            Ok(account) => slackline_logging::info(
                "app",
                format!(
                    "signed in to {} (slackline-desktop {})",
                    account.label,
                    slackline_daemon::VERSION
                ),
            ),
            Err(error) => {
                slackline_logging::error("app", format!("cannot sign in to Slack: {error}"))
            }
        },
        None => slackline_logging::warn("app", "no Slack session is saved; run auth login"),
    }
    let listener = slackline_daemon::rpc::bind(&socket).await?;
    slackline_logging::info("app", format!("listening on {}", socket.display()));
    slackline_daemon::rpc::serve(listener, engine).await;
    slackline_logging::info("app", "daemon stopped");
    slackline_logging::close();
    Ok(())
}

async fn daemon_start(socket: Option<&Path>) -> Result<(), Failure> {
    let path = socket_path(socket)?;
    if Client::connect(&path).await.is_ok() {
        println!("daemon already running on {}", path.display());
        return Ok(());
    }
    let program = std::env::current_exe()?;
    let mut command = Process::new(program);
    command
        .args(["daemon", "run"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(socket) = socket {
        command.arg("--socket").arg(socket);
    }
    // Its own process group, so closing the terminal does not stop it.
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    command.spawn()?;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if Client::connect(&path).await.is_ok() {
            println!("daemon started on {}", path.display());
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(Failure(format!(
                "the daemon did not start; check {}",
                paths()?.log_file().display()
            )));
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

pub async fn auth(action: AuthAction) -> Result<(), Failure> {
    match action {
        AuthAction::Login {
            manual,
            browser,
            workspace,
        } => {
            let session = if manual {
                println!(
                    "Paste the xoxc token and the d cookie from the same signed-in Slack browser session."
                );
                let token = rpassword::prompt_password("Slack xoxc token: ")?;
                let cookie = rpassword::prompt_password("Slack d cookie value: ")?;
                Session::new(token.trim(), cookie.trim())?
            } else {
                browser_login(browser, workspace).await?
            };
            let team = save_login(session).await?;
            println!("Signed in to {team}. Start the daemon with: slackline-desktop daemon start");
            Ok(())
        }
        AuthAction::Check => match session()? {
            Some(session) => {
                let who = slackline_slack::SlackClient::new(session)
                    .auth_test()
                    .await?;
                println!("Slack session is valid{}.", titled(&who.team, &who.team_id));
                Ok(())
            }
            None => Err(Failure(format!(
                "no Slack session is saved; run: {}",
                "auth login"
            ))),
        },
        AuthAction::Logout => {
            let (token, cookie) = session_entry_names();
            let store = keychain();
            store.delete(&token)?;
            store.delete(&cookie)?;
            println!("Slack session forgotten.");
            Ok(())
        }
    }
}

/// Signs in through a browser window with a profile of its own, which closes
/// once a session is captured.
async fn browser_login(
    browser: Option<PathBuf>,
    workspace: Option<String>,
) -> Result<Session, Failure> {
    let workspace = workspace.unwrap_or_default();
    // The workspace is checked before a window opens.
    slackline_signin::sign_in_url(&workspace)?;
    println!(
        "Opening a browser window for Slack. Sign in there and open your workspace: \
         the window closes on its own.{}",
        if !workspace.is_empty() {
            ""
        } else {
            " For one workspace: auth login --workspace NAME."
        }
    );
    println!("To paste a session instead: slackline-desktop auth login --manual");
    tokio::task::spawn_blocking(move || {
        slackline_signin::capture(&slackline_signin::Options {
            browser,
            workspace,
            ..slackline_signin::Options::default()
        })
        .map(|captured| captured.session)
    })
    .await
    .map_err(|_| Failure("the sign-in was interrupted".to_string()))?
    .map_err(Failure::from)
}

fn titled(team: &str, team_id: &str) -> String {
    if team.is_empty() {
        format!(" for {team_id}")
    } else {
        format!(" for {team}")
    }
}

/// Verifies the session with Slack before saving it, so a typo is never stored.
async fn save_login(session: Session) -> Result<String, Failure> {
    let who = slackline_slack::SlackClient::new(session.clone())
        .auth_test()
        .await?;
    let (token, cookie) = session_entry_names();
    let store = keychain();
    store.set(&token, session.token())?;
    store.set(&cookie, session.cookie())?;
    if who.team.is_empty() {
        Ok(who.team_id)
    } else {
        Ok(who.team)
    }
}

async fn connect(socket: Option<&Path>) -> Result<Client, Failure> {
    let path = socket_path(socket)?;
    match Client::connect(&path).await {
        Ok(client) => Ok(client),
        Err(error) => Err(Failure(format!(
            "{error}; start it with: slackline-desktop daemon start"
        ))),
    }
}

/// The one account the command-line tool works with.
async fn account(client: &Client) -> Result<slackline_core::AccountId, Failure> {
    let info: SessionInfo = client.call(ClientCall::Session).await?;
    info.accounts
        .first()
        .map(|account| account.id.clone())
        .ok_or_else(|| {
            Failure("no workspace is signed in; run: slackline-desktop auth login".to_string())
        })
}

async fn people(
    client: &Client,
    account: &slackline_core::AccountId,
) -> Result<format::Names, Failure> {
    let people: People = client
        .call(ClientCall::People {
            account: account.clone(),
        })
        .await?;
    Ok(people
        .people
        .into_iter()
        .map(|person| (person.key.id, person.display_name))
        .collect())
}

fn key(account: &slackline_core::AccountId, conversation: &str) -> Result<Key, Failure> {
    Ok(Key::new(account.clone(), conversation))
}

pub async fn with_client(socket: Option<&Path>, command: Command) -> Result<(), Failure> {
    let client = connect(socket).await?;
    match command {
        Command::Ls { all } => {
            let spaces: Spaces = client.call(ClientCall::SpacesList { source: None }).await?;
            for space in spaces.spaces.iter().filter(|space| all || !space.muted) {
                println!("{}", format::space_line(space));
            }
            Ok(())
        }
        Command::Read {
            conversation,
            limit,
        } => {
            let space = key(&account(&client).await?, &conversation)?;
            let page: History = client
                .call(ClientCall::History {
                    space: space.clone(),
                    before: None,
                    limit: Some(limit),
                })
                .await?;
            let names = people(&client, &space.account).await?;
            for item in &page.items {
                print_item(item, &names);
            }
            if let Some(cursor) = page.next_cursor {
                println!("-- older messages start before {cursor}");
            }
            Ok(())
        }
        Command::Thread {
            conversation,
            id,
            limit,
        } => {
            let space = key(&account(&client).await?, &conversation)?;
            let page: History = client
                .call(ClientCall::Thread {
                    space: space.clone(),
                    root: id.clone(),
                    before: None,
                    limit: Some(limit),
                })
                .await?;
            let names = people(&client, &space.account).await?;
            for item in &page.items {
                print_item(item, &names);
            }
            if let Some(cursor) = page.next_cursor {
                println!("-- older replies start before {cursor}");
            }
            Ok(())
        }
        Command::Send { conversation, text } => {
            let space = key(&account(&client).await?, &conversation)?;
            let text = text.join(" ");
            if text.trim().is_empty() {
                return Err(Failure("the message is empty".to_string()));
            }
            let item: Item = client
                .call(ClientCall::Send {
                    space,
                    thread: None,
                    text,
                })
                .await?;
            println!("sent {}", item.key.id);
            Ok(())
        }
        Command::Find { query } => {
            let found: FindResults = client.call(ClientCall::Find { query }).await?;
            for person in &found.people {
                println!(
                    "{:>4}  {:<36} {}",
                    "",
                    format::truncate(&person.display_name, 36),
                    person.key.id
                );
            }
            for space in &found.spaces {
                println!("{}", format::space_line(space));
            }
            Ok(())
        }
        Command::Search { query } => {
            let found: SearchResults = client
                .call(ClientCall::Search { query, limit: None })
                .await?;
            let mut names = HashMap::new();
            for space in &found.spaces {
                let people: People = client
                    .call(ClientCall::People {
                        account: space.key.account.clone(),
                    })
                    .await?;
                names.extend(
                    people
                        .people
                        .into_iter()
                        .map(|person| (person.key.id, person.display_name)),
                );
            }
            let titles: HashMap<String, String> = found
                .spaces
                .iter()
                .map(|space| (space.key.to_string(), space.title.clone()))
                .collect();
            for item in &found.items {
                println!(
                    "[{}]",
                    titles
                        .get(&item.space.to_string())
                        .cloned()
                        .unwrap_or_default()
                );
                print_item(item, &names);
            }
            if found.truncated {
                println!("-- more matches exist; refine the query");
            }
            Ok(())
        }
        Command::Mark { conversation } => {
            let space = key(&account(&client).await?, &conversation)?;
            let page: History = client
                .call(ClientCall::History {
                    space: space.clone(),
                    before: None,
                    limit: Some(1),
                })
                .await?;
            let Some(last) = page.items.last() else {
                return Ok(());
            };
            client
                .call::<Ack>(ClientCall::MarkRead {
                    space,
                    item: last.key.id.clone(),
                    thread: None,
                })
                .await?;
            Ok(())
        }
        Command::Watch => watch(&client).await,
        Command::Daemon { .. } | Command::Auth { .. } => Err(Failure::new(
            "daemon and auth commands are handled before connecting",
        )),
    }
}

fn print_item(item: &Item, names: &format::Names) {
    for line in format::item_lines(item, names) {
        println!("{line}");
    }
}

/// Prints events until Ctrl+C.
async fn watch(client: &Client) -> Result<(), Failure> {
    let mut events = client.events();
    println!("Watching for events. Ctrl+C to stop.");
    loop {
        tokio::select! {
            event = events.recv() => match event {
                Ok(event) => println!("{}", describe(&event)),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => println!("-- some events were missed"),
                Err(tokio::sync::broadcast::error::RecvError::Closed) => return Ok(()),
            },
            _ = tokio::signal::ctrl_c() => return Ok(()),
        }
    }
}

fn describe(event: &Event) -> String {
    match event {
        Event::ItemCreated { item } | Event::ItemUpdated { item } => {
            let where_ = item.space.id.clone();
            format!("{where_}: {}", first_line(item))
        }
        Event::ItemDeleted { key } => format!("{}/{}: message deleted", key.account, key.id),
        Event::SpaceUpdated { space } => format!("{}: {}", space.title, space.unread.label()),
        Event::Connection(connection) => format!(
            "connection to {}: {}",
            connection.account,
            state_label(connection.state)
        ),
        Event::Typing { space, people, .. } => {
            format!(
                "{}: {} typing",
                space.id,
                people
                    .first()
                    .map(|key| key.id.as_str())
                    .unwrap_or("someone")
            )
        }
        Event::Notice { message } => message.clone(),
        Event::Shutdown => "daemon stopping".to_string(),
        Event::SpacesReset => "conversations reloaded".to_string(),
        other => format!("{other:?}"),
    }
}

fn first_line(item: &Item) -> String {
    item.body.preview(80)
}
