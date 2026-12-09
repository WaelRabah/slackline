//! How the window reacts to messages: state changes and the calls they cause.
//!
//! Every call to the engine is made here and nowhere else, so a change of state and
//! the request it causes always appear together.

use std::time::{Duration, Instant};

use iced::Task;
use iced::keyboard::Event as KeyEvent;

use crate::backend::Backend;
use slackline_core::ItemPage;
use slackline_core::{AccountId, AccountState, Item, Key, Space};
use slackline_protocol::{ClientCall, Event, FindResults};
use slackline_store::Position;

use crate::message::Message;
use crate::state::{App, Filter, Focus, Overlay, Row};

/// Opens a link in the default browser. Only web and mail links reach here.
fn open_link(url: &str) {
    if !slackline_core::safe_link(url).is_some_and(|safe| safe == url) {
        return;
    }
    let _ = std::process::Command::new("open").arg(url).spawn();
}

/// The scroll area of the open conversation.
pub const MESSAGE_SCROLLER: &str = "messages";
/// The scroll area of the open thread.
pub const THREAD_SCROLLER: &str = "thread";

/// Typing indicators disappear this long after the last event.
const TYPING_LIFETIME: Duration = Duration::from_secs(6);

/// A draft reaches the store this long after the last change.
const DRAFT_DELAY: Duration = Duration::from_millis(800);

/// A status message is shown for this long.
const NOTICE_LIFETIME: Duration = Duration::from_secs(6);

/// How many items are loaded at once.
const PAGE: u32 = 50;

/// Runs one call on the engine and reports either outcome.
fn call<T, Ok, Failed>(
    backend: Option<Backend>,
    call: ClientCall,
    ok: Ok,
    failed: Failed,
) -> Task<Message>
where
    T: serde::de::DeserializeOwned + Send + 'static,
    Ok: FnOnce(T) -> Message + Send + 'static,
    Failed: FnOnce(String) -> Message + Send + 'static,
{
    Task::perform(
        async move {
            let backend = backend.ok_or_else(|| "not connected".to_string())?;
            let value = backend.raw(call).await.map_err(|error| error.to_string())?;
            serde_json::from_value::<T>(value)
                .map_err(|error| format!("unreadable answer: {error}"))
        },
        move |result| match result {
            Ok(value) => ok(value),
            Err(error) => failed(error),
        },
    )
}

/// Scrolls a conversation's scroll area to the bottom.
fn follow(scroller: &'static str) -> Task<Message> {
    iced::widget::operation::scroll_to(
        iced::widget::Id::new(scroller),
        iced::widget::scrollable::AbsoluteOffset {
            x: 0.0,
            y: f32::MAX,
        },
    )
}

/// Puts a live item into every open view it belongs to.
fn ingest(app: &mut App, item: Item) {
    let conversation = Position::conversation(item.space.clone());
    let thread = Position::thread(
        item.space.clone(),
        item.thread.clone().unwrap_or_else(|| item.key.id.clone()),
    );
    if item.is_reply {
        if let Some(open) = app.conversations.get_mut(&thread) {
            open.upsert(item.clone());
        }
    } else if let Some(open) = app.conversations.get_mut(&conversation) {
        open.upsert(item.clone());
    }
}

/// Asks the engine for previews an item shows that are not loaded or requested yet.
fn image_requests(app: &mut App, item: &Item) -> Vec<Task<Message>> {
    let wanted: Vec<String> = item
        .attachments
        .iter()
        .filter_map(|attachment| attachment.preview_url.clone())
        .filter(|url| !app.images.contains_key(url) && !app.image_pending.contains(url))
        .collect();
    wanted
        .into_iter()
        .map(|url| {
            app.image_pending.insert(url.clone());
            let loaded = url.clone();
            let failed = url.clone();
            call::<slackline_protocol::Fetched, _, _>(
                app.backend.clone(),
                ClientCall::Fetch { url },
                move |fetched| Message::ImageFetched(loaded, Box::new(Ok(fetched))),
                move |error| Message::ImageFetched(failed, Box::new(Err(error))),
            )
        })
        .collect()
}

/// Starts reading a conversation or thread: its first page and its draft.
fn load(app: &mut App, position: Position) -> Task<Message> {
    let backend = app.backend.clone();
    {
        let view = app.conversations.entry(position.clone()).or_default();
        view.loading = true;
        view.error = None;
    }
    let request = match &position.thread {
        None => ClientCall::History {
            space: position.space.clone(),
            before: None,
            limit: Some(PAGE),
        },
        Some(root) => ClientCall::Thread {
            space: position.space.clone(),
            root: root.clone(),
            before: None,
            limit: Some(PAGE),
        },
    };
    let page_position = position.clone();
    let failed_position = position.clone();
    let draft_position = position;
    Task::batch([
        call::<ItemPage, _, _>(
            backend.clone(),
            request,
            move |page| Message::HistoryLoaded(page_position, Box::new(Ok(page))),
            move |error| Message::HistoryLoaded(failed_position, Box::new(Err(error))),
        ),
        call::<slackline_protocol::Draft, _, _>(
            backend,
            ClientCall::DraftGet {
                space: draft_position.space.clone(),
                thread: draft_position.thread.clone(),
            },
            move |draft| Message::DraftLoaded(draft_position, draft.text),
            Message::Notice,
        ),
    ])
}

pub fn update(app: &mut App, message: Message) -> Task<Message> {
    match message {
        Message::Filter(filter) => {
            app.filter = filter;
            app.step_selection(0);
            let task = app
                .position()
                .filter(|position| !app.conversations.contains_key(position))
                .map(|position| load(app, position));
            Task::batch(task)
        }
        other => handle(app, other),
    }
}

/// Connects to the daemon, or starts the demo workspace.
fn connect(app: &App) -> Task<Message> {
    let demo = app.options.demo;
    Task::perform(
        Backend::connect(app.options.socket.clone(), demo),
        |result| match result {
            Ok(backend) => Message::Connected(Box::new(backend)),
            Err(error) => Message::ConnectionFailed(error.to_string()),
        },
    )
}

/// The engine answered: load the account, the conversations and the stream of events.
fn connected(app: &mut App, backend: Backend) -> Task<Message> {
    app.backend = Some(backend.clone());
    app.load_failed = None;
    slackline_logging::info("app", "connected to the engine");
    Task::batch([load_session(&backend), load_spaces(app), listen(&backend)])
}

fn load_session(backend: &Backend) -> Task<Message> {
    call::<slackline_protocol::SessionInfo, _, _>(
        Some(backend.clone()),
        ClientCall::Session,
        |info| {
            let session = info
                .accounts
                .first()
                .map(|account| crate::message::Session {
                    account: account.id.clone(),
                    me: account.me.clone(),
                    workspace: account.label.clone(),
                    demo: info.demo,
                    state: account.state,
                });
            match session {
                Some(session) => Message::SessionLoaded(Box::new(Ok(session))),
                None => Message::SessionLoaded(Box::new(Err(
                    "no workspace is signed in; run: slackline-desktop auth login".to_string(),
                ))),
            }
        },
        |error| Message::SessionLoaded(Box::new(Err(error))),
    )
}

fn load_spaces(app: &App) -> Task<Message> {
    call::<slackline_protocol::Spaces, _, _>(
        app.backend.clone(),
        ClientCall::SpacesList { source: None },
        |spaces| Message::SpacesLoaded(Ok(spaces.spaces)),
        |error| Message::SpacesLoaded(Err(error)),
    )
}

fn listen(backend: &Backend) -> Task<Message> {
    let mut receiver = backend.subscribe();
    Task::stream(iced::stream::channel(
        64,
        move |mut output: iced::futures::channel::mpsc::Sender<Message>| async move {
            loop {
                match receiver.recv().await {
                    Ok(event) => {
                        if iced::futures::SinkExt::send(
                            &mut output,
                            Message::Event(Box::new(event)),
                        )
                        .await
                        .is_err()
                        {
                            break;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        },
    ))
}

fn load_people(app: &App, account: AccountId) -> Task<Message> {
    call::<slackline_protocol::People, _, _>(
        app.backend.clone(),
        ClientCall::People { account },
        |people| Message::PeopleLoaded(people.people),
        Message::Notice,
    )
}

/// Opening a conversation marks it read; merely previewing one does not.
fn open(app: &mut App, key: Key, deliberately: bool) -> Task<Message> {
    if app.space(&key).is_none() {
        return Task::none();
    }
    app.selected_message = None;
    app.follow_bottom = true;
    if app.selection.as_ref() != Some(&key) {
        app.thread = None;
        app.focus = Focus::Messages;
    }
    app.selection = Some(key.clone());
    let position = Position::conversation(key);
    let loaded = app
        .conversations
        .get(&position)
        .is_some_and(|conversation| !conversation.items.is_empty() || conversation.loading);
    let mut tasks = Vec::new();
    if !loaded {
        tasks.push(load(app, position.clone()));
    } else if deliberately {
        tasks.extend(mark_read(app, &position));
    }
    if deliberately {
        app.opened_deliberately = true;
    }
    Task::batch(tasks)
}

/// Reports the newest item of an open view as read, once.
fn mark_read(app: &mut App, position: &Position) -> Option<Task<Message>> {
    let conversation = app.conversations.get_mut(position)?;
    let item = conversation.items.last()?.key.id.clone();
    if conversation.marked.as_deref() == Some(item.as_str()) {
        return None;
    }
    conversation.marked = Some(item.clone());
    Some(call::<slackline_protocol::Ack, _, _>(
        app.backend.clone(),
        ClientCall::MarkRead {
            space: position.space.clone(),
            item,
            thread: position.thread.clone(),
        },
        |_| Message::MarkResult(Ok(())),
        |error| Message::MarkResult(Err(error)),
    ))
}

fn escape(app: &mut App) -> Task<Message> {
    if app.overlay != Overlay::None {
        app.overlay = Overlay::None;
        return Task::none();
    }
    if app.thread.take().is_some() {
        app.focus = Focus::Messages;
        return Task::none();
    }
    match app.focus {
        Focus::Composer => {
            app.focus = Focus::Messages;
            widget_unfocus()
        }
        _ => {
            app.focus = Focus::Composer;
            widget_focus()
        }
    }
}

fn widget_focus() -> Task<Message> {
    iced::widget::operation::focus_next()
}

fn widget_unfocus() -> Task<Message> {
    iced::widget::operation::focus_previous()
}

/// A key press, routed by what is on top and which pane has the keys.
fn key_press(
    app: &mut App,
    key: iced::keyboard::Key,
    modifiers: iced::keyboard::Modifiers,
    text: Option<&str>,
) -> Task<Message> {
    use iced::keyboard::{Key, key::Named};
    if matches!(key, Key::Named(Named::Escape)) {
        return escape(app);
    }
    if modifiers.command() {
        return match text {
            Some("k") => palette_open(app),
            Some(",") => {
                app.overlay = Overlay::Settings;
                Task::none()
            }
            _ => Task::none(),
        };
    }
    if app.overlay != Overlay::None {
        return Task::none();
    }
    let letter = |expected: &str| text == Some(expected);
    match (app.focus, &key) {
        (Focus::List, Key::Named(Named::ArrowDown)) => move_list(app, 1),
        (Focus::List, Key::Named(Named::ArrowUp)) => move_list(app, -1),
        (Focus::List, _) if letter("j") => move_list(app, 1),
        (Focus::List, _) if letter("k") => move_list(app, -1),
        (Focus::List, Key::Named(Named::Enter)) => {
            let selected = app.selection.clone();
            match selected {
                Some(key) => open(app, key, true),
                None => Task::none(),
            }
        }
        (Focus::List, Key::Named(Named::Tab)) | (Focus::Messages, Key::Named(Named::Tab)) => {
            app.focus = match app.focus {
                Focus::List => Focus::Messages,
                Focus::Messages => Focus::Composer,
                Focus::Composer => Focus::List,
            };
            Task::none()
        }
        (Focus::Messages, Key::Named(Named::ArrowDown)) => {
            app.step_message(1);
            Task::none()
        }
        (Focus::Messages, Key::Named(Named::ArrowUp)) => {
            app.step_message(-1);
            Task::none()
        }
        (Focus::Messages, _) if letter("j") => {
            app.step_message(1);
            Task::none()
        }
        (Focus::Messages, _) if letter("k") => {
            app.step_message(-1);
            Task::none()
        }
        (Focus::Messages, Key::Named(Named::Enter)) => app
            .selected_message
            .and_then(|at| selected_item(app, at))
            .map(|item| open_thread(app, item.key.id.clone()))
            .unwrap_or_else(Task::none),
        (Focus::Composer, Key::Named(Named::Tab)) => {
            app.focus = Focus::List;
            widget_unfocus()
        }
        (Focus::Messages, _) if letter("r") => {
            app.focus = Focus::Composer;
            widget_focus()
        }
        (Focus::Messages, _) if letter("e") => app
            .selected_message
            .and_then(|at| selected_item(app, at))
            .map(|item| {
                app.overlay = Overlay::Reactions {
                    item: item.key,
                    query: String::new(),
                };
                Task::none()
            })
            .unwrap_or_else(Task::none),
        (Focus::Messages, _) if letter("v") => app
            .selected_message
            .and_then(|at| selected_item(app, at))
            .map(|item| image_view(app, &item))
            .unwrap_or_else(Task::none),
        (Focus::Messages, _) if letter("s") => crate::summary::summarize_selected(app),
        _ => Task::none(),
    }
}

/// Moves through the conversation list and previews what is selected.
fn move_list(app: &mut App, steps: i32) -> Task<Message> {
    app.step_selection(steps);
    app.thread = None;
    app.opened_deliberately = false;
    match app.position() {
        Some(position) if !app.conversations.contains_key(&position) => load(app, position),
        _ => Task::none(),
    }
}

/// The highlighted message of the open view.
fn selected_item(app: &App, at: usize) -> Option<Item> {
    app.view().and_then(|view| view.items.get(at)).cloned()
}

/// Shows a thread beside its conversation.
fn open_thread(app: &mut App, root: String) -> Task<Message> {
    let Some(space) = app.selection.clone() else {
        return Task::none();
    };
    let position = Position {
        space,
        thread: Some(root.clone()),
    };
    app.thread = Some(root);
    app.selected_message = None;
    app.focus = Focus::Messages;
    if app.conversations.contains_key(&position) {
        return Task::none();
    }
    let mut tasks = vec![load(app, position.clone())];
    tasks.extend(mark_read(app, &position));
    Task::batch(tasks)
}

/// Opens the image viewer on an item's previews.
fn image_view(app: &mut App, item: &Item) -> Task<Message> {
    let urls: Vec<String> = item
        .attachments
        .iter()
        .filter_map(|attachment| attachment.preview_url.clone())
        .collect();
    if urls.is_empty() {
        return Task::none();
    }
    app.overlay = Overlay::Image { urls, index: 0 };
    Task::none()
}

/// Opens the command palette with the conversations closest at hand.
fn palette_open(app: &mut App) -> Task<Message> {
    app.focus = Focus::Composer;
    app.overlay = Overlay::Palette {
        query: String::new(),
        results: FindResults {
            spaces: app.spaces.iter().take(8).cloned().collect(),
            people: Vec::new(),
        },
        active: 0,
    };
    Task::batch([Task::done(Message::Focus(Focus::Composer)), widget_focus()])
}

/// Opens what the palette has selected: a conversation, or a person's direct messages.
fn palette_choose(app: &mut App, index: usize) -> Task<Message> {
    let Overlay::Palette { results, .. } = &app.overlay else {
        return Task::none();
    };
    if let Some(space) = results.spaces.get(index) {
        let key = space.key.clone();
        app.overlay = Overlay::None;
        return open(app, key, true);
    }
    let Some(person) = results
        .people
        .get(index.saturating_sub(results.spaces.len()))
    else {
        return Task::none();
    };
    let person = person.key.clone();
    app.overlay = Overlay::None;
    call::<Space, _, _>(
        app.backend.clone(),
        ClientCall::OpenDirect { person },
        |space| Message::DirectOpened(Box::new(Ok(space))),
        |error| Message::DirectOpened(Box::new(Err(error))),
    )
}

/// Replaces or adds conversations, most recent first.
fn upsert_spaces(app: &mut App, spaces: Vec<Space>) {
    for space in spaces {
        match app.spaces.iter_mut().find(|found| found.key == space.key) {
            Some(found) => *found = space,
            None => app.spaces.push(space),
        }
    }
    app.spaces
        .sort_by_key(|space| std::cmp::Reverse(space.last_activity));
}

/// Applies what the engine pushed.
fn engine_event(app: &mut App, event: Event) -> Task<Message> {
    match event {
        Event::Connection(connection) => {
            app.connection = connection.state;
            Task::none()
        }
        Event::SpacesReset => load_spaces(app),
        Event::SpaceUpdated { space } => {
            upsert_spaces(app, vec![space]);
            Task::none()
        }
        Event::ItemCreated { item } => live_item(app, item, true),
        Event::ItemUpdated { item } => live_item(app, item, false),
        Event::ItemDeleted { key } => {
            for conversation in app.conversations.values_mut() {
                conversation.items.retain(|item| item.key != key);
            }
            Task::none()
        }
        Event::Typing { space, people, .. } => {
            let typers = app.typing.entry(space).or_default();
            for person in people {
                typers.retain(|(found, _)| *found != person);
                typers.push((person, Instant::now()));
            }
            Task::none()
        }
        Event::PeopleUpdated { people } => {
            app.people.extend(
                people
                    .into_iter()
                    .map(|person| (format!("{}/{}", person.key.account, person.key.id), person)),
            );
            Task::none()
        }
        Event::Notice { message } => {
            app.say(message);
            Task::none()
        }
        Event::Shutdown => {
            app.connection = AccountState::Error;
            app.say("The daemon stopped");
            Task::none()
        }
        Event::SummaryReady {
            summary,
            space,
            thread,
        } => {
            let position = match thread {
                None => Position::conversation(space),
                Some(thread) => Position {
                    space,
                    thread: Some(thread),
                },
            };
            if let Some(conversation) = app.conversations.get_mut(&position) {
                conversation.summary = Some(summary);
                conversation.summarizing = false;
            }
            Task::none()
        }
        Event::PluginsChanged { .. } | Event::CatchUpReady { .. } => Task::none(),
    }
}

/// A live item arrived or changed.
fn live_item(app: &mut App, item: Item, created: bool) -> Task<Message> {
    let own = item.author.as_ref().is_some_and(|author| app.is_me(author));
    let visible = app.view_position().is_some_and(|position| {
        position.space == item.space
            && match &position.thread {
                Some(root) => item.thread.as_deref() == Some(root.as_str()) || item.key.id == *root,
                None => !item.is_reply,
            }
    });
    ingest(app, item.clone());
    let mut tasks = image_requests(app, &item);
    if visible {
        if app.follow_bottom {
            tasks.push(follow(if app.thread.is_some() {
                THREAD_SCROLLER
            } else {
                MESSAGE_SCROLLER
            }));
        }
        if created && app.opened_deliberately {
            tasks.extend(mark_read(
                app,
                &app.view_position().expect("a view is open"),
            ));
        }
        return Task::batch(tasks);
    }
    if created && item.relevance == slackline_core::Relevance::NeedsYou && !own {
        crate::alerts::incoming(app, &item);
    }
    Task::batch(tasks)
}

/// Captures the window for the startup screenshot and exits.
fn take_screenshot(app: &mut App) -> Task<Message> {
    app.shot_taken = true;
    let path = app
        .options
        .screenshot
        .clone()
        .unwrap_or_else(|| std::path::PathBuf::from("slackline.png"));
    iced::window::latest()
        .and_then(iced::window::screenshot)
        .map(move |shot| {
            let saved = image::save_buffer(
                &path,
                &shot.rgba,
                shot.size.width,
                shot.size.height,
                image::ColorType::Rgba8,
            )
            .map_err(|error| error.to_string());
            Message::ScreenshotSaved(saved)
        })
}

/// Once a second: forget what is old and flush what is pending.
fn tick(app: &mut App) -> Task<Message> {
    if app
        .notice
        .as_ref()
        .is_some_and(|(_, at)| at.elapsed() > NOTICE_LIFETIME)
    {
        app.notice = None;
    }
    let now = Instant::now();
    for typers in app.typing.values_mut() {
        typers.retain(|(_, at)| now.duration_since(*at) < TYPING_LIFETIME);
    }
    if !app.image_pending.is_empty() {
        app.image_pending.clear();
    }
    if app
        .draft_dirty
        .is_some_and(|at| at.elapsed() >= DRAFT_DELAY)
    {
        app.draft_dirty = None;
        let Some(position) = app.composer_position() else {
            return Task::none();
        };
        let text = app.drafts.get(&position).cloned().unwrap_or_default();
        return call::<slackline_protocol::Ack, _, _>(
            app.backend.clone(),
            ClientCall::DraftSave {
                space: position.space,
                thread: position.thread,
                text,
            },
            |_| Message::DraftStored(Ok(())),
            |error| Message::DraftStored(Err(error)),
        );
    }
    if app.options.screenshot.is_some()
        && !app.shot_taken
        && app.view().is_some_and(|view| !view.items.is_empty())
        && app.image_pending.is_empty()
    {
        if let Some(stage) = app.options.stage {
            // The stage is arranged first; the capture follows one tick later.
            app.options.stage = None;
            return stage::arrange(app, stage);
        }
        return take_screenshot(app);
    }
    Task::none()
}

/// Everything after connecting: reading, writing, the palette and settings.
fn handle(app: &mut App, message: Message) -> Task<Message> {
    match message {
        Message::Filter(_) => Task::none(),
        Message::Connect => connect(app),
        Message::Connected(backend) => connected(app, *backend),
        Message::Event(event) => engine_event(app, *event),

        Message::Key(KeyEvent::KeyPressed {
            key,
            modifiers,
            text,
            ..
        }) => {
            if let Some(position) = palette_keys(app, &key, modifiers) {
                return position;
            }
            key_press(app, key, modifiers, text.as_deref())
        }
        Message::Key(_) => Task::none(),
        Message::Focus(focus) => {
            app.focus = focus;
            Task::none()
        }
        Message::Tick => tick(app),
        Message::ScreenshotSaved(result) => match result {
            Ok(()) => iced::exit(),
            Err(error) => {
                app.error = Some(error);
                iced::exit()
            }
        },

        Message::ToggleSection(section) => {
            app.toggle_section(&section);
            Task::none()
        }
        Message::Open(key) => open(app, key, true),
        Message::MoveSelection(steps) => move_list(app, steps),
        Message::CloseOverlay => {
            app.overlay = Overlay::None;
            widget_unfocus()
        }
        Message::StepMessage(steps) => {
            app.step_message(steps);
            Task::none()
        }

        Message::HistoryLoaded(position, result) => {
            let visible = app.view_position().as_ref() == Some(&position);
            let cursor = finish_page(app, &position, *result);
            let mut tasks = Vec::new();
            let shown: Vec<Item> = app
                .conversations
                .get(&position)
                .map(|view| view.items.clone())
                .unwrap_or_default();
            for item in &shown {
                tasks.extend(image_requests(app, item));
            }
            if visible {
                tasks.push(follow(if app.thread.is_some() {
                    THREAD_SCROLLER
                } else {
                    MESSAGE_SCROLLER
                }));
                if app.opened_deliberately {
                    tasks.extend(mark_read(app, &position));
                }
            }
            tasks.extend(cursor.map(|before| load_older(app, position, before)));
            Task::batch(tasks)
        }
        Message::OlderLoaded(position, result) => {
            let cursor = finish_page(app, &position, *result);
            Task::batch(cursor.map(|before| load_older(app, position, before)))
        }
        Message::LoadOlder(position) => match app
            .conversations
            .get(&position)
            .and_then(|view| view.cursor.clone())
        {
            Some(before) => load_older(app, position, before),
            None => Task::none(),
        },
        Message::OpenThread(root) => open_thread(app, root),
        Message::CloseThread => {
            app.thread = None;
            Task::none()
        }
        Message::OpenLink(url) => {
            open_link(&url);
            Task::none()
        }
        Message::MarkResult(Err(error)) => {
            app.say(format!("Cannot mark read: {error}"));
            Task::none()
        }
        Message::MarkResult(Ok(())) | Message::DraftStored(_) | Message::Notice(_) => Task::none(),
        Message::DirectOpened(result) => match *result {
            Ok(space) => {
                upsert_spaces(app, vec![space.clone()]);
                app.filter = Filter::All;
                open(app, space.key, true)
            }
            Err(error) => {
                app.say(error);
                Task::none()
            }
        },

        Message::DraftEdited(text) => {
            if let Some(position) = app.composer_position() {
                app.drafts.insert(position, text);
                app.draft_dirty = Some(Instant::now());
            }
            Task::none()
        }
        Message::DraftLoaded(position, text) => {
            if !text.is_empty() {
                app.drafts.insert(position, text);
            }
            Task::none()
        }
        Message::Send => send(app),
        Message::Sent(position, result) => match *result {
            Ok(item) => {
                ingest(app, item);
                app.drafts.remove(&position);
                app.draft_dirty = None;
                app.follow_bottom = true;
                let text = String::new();
                Task::batch([
                    follow(if position.thread.is_some() {
                        THREAD_SCROLLER
                    } else {
                        MESSAGE_SCROLLER
                    }),
                    call::<slackline_protocol::Ack, _, _>(
                        app.backend.clone(),
                        ClientCall::DraftSave {
                            space: position.space,
                            thread: position.thread,
                            text,
                        },
                        |_| Message::DraftStored(Ok(())),
                        |error| Message::DraftStored(Err(error)),
                    ),
                ])
            }
            Err(error) => {
                // The text comes back so nothing typed is lost.
                if let Some(text) = app.sent_draft.remove(&position) {
                    app.drafts.insert(position, text);
                    app.focus = Focus::Composer;
                }
                app.say(format!("Not sent: {error}"));
                Task::none()
            }
        },

        Message::ReactionsOpen(item) => {
            app.overlay = Overlay::Reactions {
                item,
                query: String::new(),
            };
            Task::none()
        }
        Message::ReactionsQuery(query) => {
            if let Overlay::Reactions { query: slot, .. } = &mut app.overlay {
                *slot = query;
            }
            Task::none()
        }
        Message::React(item, emoji, remove) => {
            let done = item.clone();
            let failed = item.clone();
            call::<Option<Item>, _, _>(
                app.backend.clone(),
                ClientCall::React {
                    item: item.clone(),
                    space: find_item(app, &item)
                        .map(|found| found.space.clone())
                        .unwrap_or_else(|| item_key_space(&item)),
                    emoji,
                    remove,
                },
                move |updated| Message::Reacted(done, Box::new(Ok(updated))),
                move |error| Message::Reacted(failed, Box::new(Err(error))),
            )
        }
        Message::Reacted(_, result) => match *result {
            Ok(Some(item)) => {
                ingest(app, item);
                app.overlay = Overlay::None;
                Task::none()
            }
            Ok(None) => Task::none(),
            Err(error) => {
                app.say(format!("Cannot react: {error}"));
                Task::none()
            }
        },
        Message::ImageFetched(url, result) => {
            app.image_pending.remove(&url);
            match *result {
                Ok(fetched)
                    if fetched
                        .mime
                        .as_deref()
                        .is_some_and(|mime| mime.starts_with("image/")) =>
                {
                    app.images
                        .insert(url, iced::widget::image::Handle::from_bytes(fetched.data));
                }
                Ok(_) => {}
                Err(error) => {
                    slackline_logging::warn("image", format!("cannot load a preview: {error}"))
                }
            }
            Task::none()
        }
        Message::ImageView(key) => match find_item(app, &key) {
            Some(item) => image_view(app, &item),
            None => Task::none(),
        },
        Message::ImageViewMove(steps) => {
            if let Overlay::Image { urls, index } = &mut app.overlay {
                let last = urls.len().saturating_sub(1) as i32;
                *index = (*index as i32 + steps).clamp(0, last) as usize;
            }
            Task::none()
        }

        Message::PaletteOpen => palette_open(app),
        Message::PaletteQuery(query) => {
            if let Overlay::Palette { query: slot, .. } = &mut app.overlay {
                *slot = query.clone();
            }
            call::<FindResults, _, _>(
                app.backend.clone(),
                ClientCall::Find { query },
                |results| Message::PaletteResults(Box::new(Ok(results))),
                |error| Message::PaletteResults(Box::new(Err(error))),
            )
        }
        Message::PaletteResults(result) => match *result {
            Ok(results) => {
                if let Overlay::Palette {
                    results: slot,
                    active,
                    ..
                } = &mut app.overlay
                {
                    *slot = results;
                    *active = 0;
                }
                Task::none()
            }
            Err(error) => {
                app.say(error);
                Task::none()
            }
        },
        Message::PaletteMove(steps) => {
            if let Overlay::Palette {
                results, active, ..
            } = &mut app.overlay
            {
                let last = (results.spaces.len() + results.people.len()).saturating_sub(1) as i32;
                *active = (*active as i32 + steps).clamp(0, last) as usize;
            }
            Task::none()
        }
        Message::PaletteChoose(index) => palette_choose(app, index),

        Message::SettingsOpen => {
            app.overlay = Overlay::Settings;
            Task::done(Message::Focus(Focus::Composer))
        }
        Message::SettingsAccent(accent) => {
            app.settings.accent = accent;
            app.restyle(accent, app.appearance());
            Task::none()
        }
        Message::SettingsAppearance(appearance) => {
            app.settings.appearance = appearance;
            app.restyle(app.accent(), appearance);
            Task::none()
        }
        Message::SettingsSounds(sounds) => {
            app.settings.sounds = sounds;
            app.sounds = sounds;
            Task::none()
        }
        Message::SettingsNotifications(notifications) => {
            app.settings.notifications = notifications;
            app.notifications = notifications;
            Task::none()
        }
        Message::SettingsField(field, value) => {
            use crate::message::SettingsField as Field;
            match field {
                Field::BaseUrl => app.settings.ai.base_url = value,
                Field::ApiKey => {
                    app.settings.ai.api_key = slackline_secrets::SecretString::new(value)
                }
                Field::ChatModel => app.settings.ai.chat_model = value,
                Field::TranscriptionModel => app.settings.ai.transcription_model = value,
            }
            Task::none()
        }
        Message::SettingsToggleAi(enabled) => {
            app.settings.ai.enabled = enabled;
            Task::none()
        }
        Message::SettingsSaved => {
            let saved = match slackline_config::Paths::discover() {
                Ok(paths) => app.settings.save(&paths.config_file()),
                Err(error) => Err(error.to_string()),
            };
            match saved {
                Ok(()) => app.say("Settings saved"),
                Err(error) => app.say(format!("Settings not saved: {error}")),
            }
            Task::none()
        }

        Message::ConnectionFailed(error) => {
            app.load_failed = Some(error);
            Task::none()
        }
        Message::SessionLoaded(result) => match *result {
            Ok(session) => {
                app.account = Some(session.account.clone());
                app.me = session.me;
                app.workspace = session.workspace;
                app.connection = session.state;
                load_people(app, session.account)
            }
            Err(error) => {
                app.error = Some(error);
                Task::none()
            }
        },
        Message::SpacesLoaded(result) => match result {
            Ok(spaces) => {
                let exists = |key: &Key| spaces.iter().any(|space| space.key == *key);
                if app
                    .selection
                    .as_ref()
                    .is_none_or(|selected| !exists(selected))
                {
                    // The first conversation is shown as a preview. It is not marked
                    // read until the user opens it.
                    app.selection = app
                        .rows_from(&spaces)
                        .into_iter()
                        .find_map(|row| match row {
                            Row::Space(space) => Some(space.key),
                            Row::Header(_) => None,
                        });
                    app.thread = None;
                    app.opened_deliberately = false;
                }
                app.spaces = spaces;
                if let Some(wanted) = app.options.open.take() {
                    if let Some(space) = app
                        .spaces
                        .iter()
                        .find(|space| space.key.id == wanted || space.title == wanted)
                    {
                        app.selection = Some(space.key.clone());
                        app.opened_deliberately = true;
                    }
                }
                let missing = app
                    .position()
                    .filter(|position| !app.conversations.contains_key(position));
                match missing {
                    Some(position) => load(app, position),
                    None => Task::none(),
                }
            }
            Err(error) => {
                app.error = Some(error);
                Task::none()
            }
        },
        Message::PeopleLoaded(people) => {
            app.people.extend(
                people
                    .into_iter()
                    .map(|person| (format!("{}/{}", person.key.account, person.key.id), person)),
            );
            Task::none()
        }
    }
}

/// Stores a page of items, returning the next cursor when one is worth following.
fn finish_page(
    app: &mut App,
    position: &Position,
    result: Result<ItemPage, String>,
) -> Option<String> {
    let view = app.conversations.get_mut(position)?;
    view.loading = false;
    match result {
        Ok(page) => {
            for item in page.items {
                view.upsert(item);
            }
            view.cursor = page.next_cursor;
            None
        }
        Err(error) => {
            view.error = Some(error);
            None
        }
    }
}

/// Asks for the page older than `before`.
fn load_older(app: &mut App, position: Position, before: String) -> Task<Message> {
    let backend = app.backend.clone();
    if let Some(view) = app.conversations.get_mut(&position) {
        view.loading = true;
    }
    let request = match &position.thread {
        None => ClientCall::History {
            space: position.space.clone(),
            before: Some(before),
            limit: Some(PAGE),
        },
        Some(root) => ClientCall::Thread {
            space: position.space.clone(),
            root: root.clone(),
            before: Some(before),
            limit: Some(PAGE),
        },
    };
    let page_position = position.clone();
    let failed_position = position;
    call::<ItemPage, _, _>(
        backend,
        request,
        move |page| Message::OlderLoaded(page_position, Box::new(Ok(page))),
        move |error| Message::OlderLoaded(failed_position, Box::new(Err(error))),
    )
}

/// Sends the composer's text.
fn send(app: &mut App) -> Task<Message> {
    let Some(position) = app.composer_position() else {
        return Task::none();
    };
    let Some(text) = app
        .drafts
        .get(&position)
        .map(|text| text.trim().to_string())
    else {
        return Task::none();
    };
    if text.is_empty() {
        return Task::none();
    };
    let Some(space) = app.space(&position.space).cloned() else {
        return Task::none();
    };
    app.drafts.remove(&position);
    app.sent_draft.insert(position.clone(), text.clone());
    app.draft_dirty = None;
    let thread = position.thread.clone();
    let sent = position.clone();
    let unsent = position;
    call::<Item, _, _>(
        app.backend.clone(),
        ClientCall::Send {
            space: space.key.clone(),
            thread,
            text,
        },
        move |item| Message::Sent(sent, Box::new(Ok(item))),
        move |error| Message::Sent(unsent, Box::new(Err(error))),
    )
}

/// Keys the command palette handles itself.
fn palette_keys(
    app: &mut App,
    key: &iced::keyboard::Key,
    modifiers: iced::keyboard::Modifiers,
) -> Option<Task<Message>> {
    use iced::keyboard::key::Named;
    if modifiers.command()
        || app.focus == Focus::Composer && !matches!(app.overlay, Overlay::Palette { .. })
    {
        return None;
    }
    let Overlay::Palette { active, .. } = &app.overlay else {
        return None;
    };
    let active = *active;
    match key {
        iced::keyboard::Key::Named(Named::Enter) => Some(palette_choose(app, active)),
        iced::keyboard::Key::Named(Named::ArrowDown) => Some(Task::done(Message::PaletteMove(1))),
        iced::keyboard::Key::Named(Named::ArrowUp) => Some(Task::done(Message::PaletteMove(-1))),
        _ => None,
    }
}

/// An item the window holds, by its key.
fn find_item(app: &App, key: &Key) -> Option<Item> {
    app.conversations
        .values()
        .flat_map(|view| view.items.iter())
        .find(|item| item.key == *key)
        .cloned()
}

/// The conversation of an item key, for a reaction on an item that is not loaded.
fn item_key_space(key: &Key) -> Key {
    Key::new(key.account.clone(), key.id.clone())
}

/// Scenes arranged before a startup screenshot, so each part of the window can be
/// captured without a person clicking through it.
mod stage {
    use super::*;
    use crate::state::Stage;

    pub fn arrange(app: &mut App, stage: Stage) -> Task<Message> {
        let first = app
            .view()
            .and_then(|view| view.items.first())
            .map(|item| item.key.clone());
        match stage {
            Stage::Palette => {
                app.overlay = Overlay::Palette {
                    query: String::new(),
                    results: FindResults {
                        spaces: app.spaces.iter().take(8).cloned().collect(),
                        people: app.people.values().take(8).cloned().collect(),
                    },
                    active: 0,
                };
            }
            Stage::Settings => app.overlay = Overlay::Settings,
            Stage::Reactions => {
                if let Some(item) = first {
                    app.overlay = Overlay::Reactions {
                        item,
                        query: String::new(),
                    };
                }
            }
            Stage::Image => {
                let urls: Vec<String> = app
                    .view()
                    .map(|view| {
                        view.items
                            .iter()
                            .flat_map(|item| item.attachments.iter())
                            .filter_map(|a| a.preview_url.clone())
                            .collect()
                    })
                    .unwrap_or_default();
                if !urls.is_empty() {
                    app.overlay = Overlay::Image { urls, index: 0 };
                }
            }
            Stage::Thread => {
                let root = app
                    .view()
                    .and_then(|view| view.items.iter().find(|item| item.reply_count > 0))
                    .map(|item| item.key.id.clone());
                if let Some(root) = root {
                    return open_thread(app, root);
                }
            }
            Stage::Unread => {
                app.filter = Filter::Unread;
            }
        }
        Task::none()
    }
}
