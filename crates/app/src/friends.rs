//! The friends panel beside the library, and the chat that opens in it.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::time::{SystemTime, UNIX_EPOCH};

use iced::widget::{Id, button, column, container, row, scrollable, space, text, text_input, tooltip};
use iced::{Center, Element, Fill};
use steam_core::OwnedApp;
use steam_core::chat::{ChatMessage, History, Sending};
use steam_core::friends::{ChatView, FriendRow, FriendsView, Presence, Status};

use crate::context_menu::context_menu;
use crate::menus::{self, Request};
use crate::ui::{avatar, caps, count_badge, hint, icon, icon_button, one_line, presence_color};
use crate::{Message, icons, theme};

const WIDTH: f32 = 290.0;
/// Wider while a chat is open, so messages have room.
const CHAT_WIDTH: f32 = 360.0;
const AVATAR: f32 = 36.0;
const BUBBLE_WIDTH: f32 = 260.0;
/// Avatars shown in the collapsed friend requests row.
const REQUEST_FACES: usize = 3;
/// The docked panel on a narrow window: one column of faces.
const STRIP_WIDTH: f32 = 60.0;

/// The chat's message field, to focus when a chat opens.
pub fn chat_input_id() -> Id {
    Id::new("chat-input")
}

/// How much of the window's width the docked panel takes for `view`: on a
/// `narrow` window only the strip of faces, since the list and the chat open
/// over the page there.
pub fn width(view: &FriendsView, narrow: bool) -> f32 {
    if narrow {
        STRIP_WIDTH
    } else if chat_shown(view) {
        CHAT_WIDTH
    } else {
        WIDTH
    }
}

/// Whether `view` has a chat open that the panel shows.
pub fn chat_shown(view: &FriendsView) -> bool {
    view.chat.is_some() && view.online && view.status != Status::Offline
}

/// The full panel: the open chat, or the list with its "add friend" field.
/// `floating` draws it over the page, raised and with a way to close the
/// list, for a narrow window.
pub fn panel<'a>(
    view: &'a FriendsView,
    add_input: &'a str,
    chat_input: &'a str,
    requests_open: bool,
    library: &'a [OwnedApp],
    floating: bool,
) -> Element<'a, Message> {
    let style = if floating {
        theme::floating_panel
    } else {
        theme::side_panel
    };
    if let Some(chat) = view.chat.as_ref().filter(|_| chat_shown(view)) {
        return frame(chat_view(chat, chat_input), CHAT_WIDTH, style);
    }
    let mut title = row![text("Friends").size(theme::SECTION).font(theme::BOLD).width(Fill)].align_y(Center);
    if floating {
        title = title.push(icon_button(
            icons::CHEVRON_RIGHT,
            "Close friends list",
            Some(Message::ShowFriendsList(false)),
        ));
    }

    let body: Element<'a, Message> = if !view.online {
        quiet_note("Friends show while you're signed in to Steam.")
    } else if view.status == Status::Offline {
        quiet_note(
            "You're offline, so friends can't see you and Steam doesn't show what they do. Pick another status to see them.",
        )
    } else {
        let now = now();
        let add = row![
            text_input("Friend code or profile link", add_input)
                .on_input(Message::AddFriendInput)
                .on_submit(Message::AddFriend)
                .icon(text_input::Icon {
                    font: theme::ICONS,
                    code_point: icons::USER_PLUS,
                    size: Some(14.into()),
                    spacing: 8.0,
                    side: text_input::Side::Left,
                })
                .size(13)
                .padding([7, 10])
                .style(theme::input),
            button(text("Add").size(13).font(theme::SEMIBOLD))
                .padding([7, 12])
                .style(theme::primary)
                .on_press_maybe((!add_input.trim().is_empty()).then_some(Message::AddFriend)),
        ]
        .spacing(6);
        let mut top = column![add].spacing(6);
        if let Some(notice) = &view.notice {
            top = top.push(text(notice).size(12).style(theme::muted));
        }
        // Each header takes the colour of its status dots.
        let groups = [
            ("In game", Presence::InGame..=Presence::InGame),
            ("Online", Presence::Online..=Presence::Busy),
            ("Offline", Presence::Offline..=Presence::Offline),
        ];
        let mut list = column![].spacing(2);
        if !view.requests.is_empty() {
            list = list.push(requests_summary(&view.requests, requests_open));
            if requests_open {
                list = list.extend(view.requests.iter().map(|f| {
                    request_row(
                        f,
                        Request::Received,
                        row![
                            small_button("Accept", theme::primary, Message::AcceptFriend(f.steamid)),
                            small_button("Ignore", theme::quiet, Message::DeclineFriend(f.steamid)),
                        ]
                        .spacing(6),
                    )
                }));
            }
        }
        if !view.sent.is_empty() {
            list = list.push(group_title("Sent requests", view.sent.len()));
            list = list.extend(view.sent.iter().map(|f| {
                request_row(
                    f,
                    Request::Sent,
                    small_button("Cancel", theme::quiet, Message::DeclineFriend(f.steamid)),
                )
            }));
        }
        if view.friends.is_empty() {
            list = list.push(quiet_note("No friends yet."));
        }
        for (title, presences) in groups {
            let members: Vec<&FriendRow> = view
                .friends
                .iter()
                .filter(|f| presences.contains(&f.presence))
                .collect();
            if members.is_empty() {
                continue;
            }
            list = list.push(group_title(title, members.len()));
            list = list.extend(
                members
                    .into_iter()
                    .map(|f| context_menu(f.steamid, friend_row(f, now), move || menus::friend(f, None, library))),
            );
        }
        let list = scrollable(list.padding(iced::Padding::default().right(10)))
            .height(Fill)
            .style(thin_scrollbar);
        column![top, list].spacing(10).into()
    };

    frame(column![title, body].spacing(14).into(), WIDTH, style)
}

/// The panel's box: a rounded panel a step below the page.
fn frame<'a>(
    content: Element<'a, Message>,
    width: f32,
    style: fn(&iced::Theme) -> container::Style,
) -> Element<'a, Message> {
    container(content)
        .width(width)
        .height(Fill)
        .padding([20, 16])
        .style(style)
        .into()
}

/// The docked panel on a narrow window: a button that opens the list, then
/// a face for each friend, in the list's order. A face opens that chat.
pub fn strip(view: &FriendsView) -> Element<'_, Message> {
    let mut open = row![icon(icons::USERS, 18)].spacing(4).align_y(Center);
    if !view.requests.is_empty() {
        open = open.push(count_badge(view.requests.len()));
    }
    let open = hint(
        button(container(open).center_x(Fill))
            .width(Fill)
            .padding([9, 0])
            .style(theme::ghost)
            .on_press(Message::ShowFriendsList(true)),
        "Friends list",
    );
    let mut items = column![open].spacing(10).align_x(Center);
    if view.online && view.status != Status::Offline {
        let now = now();
        let faces = column(
            [
                Presence::InGame..=Presence::InGame,
                Presence::Online..=Presence::Busy,
                Presence::Offline..=Presence::Offline,
            ]
            .into_iter()
            .flat_map(|presences| view.friends.iter().filter(move |f| presences.contains(&f.presence)))
            .map(|f| face(f, now)),
        )
        .spacing(6)
        .align_x(Center)
        .width(Fill);
        items = items.push(separator()).push(scrollable(faces).height(Fill).direction(
            scrollable::Direction::Vertical(scrollable::Scrollbar::new().width(0).scroller_width(0)),
        ));
    }
    container(items)
        .width(STRIP_WIDTH)
        .height(Fill)
        .padding([12, 6])
        .style(theme::side_panel)
        .into()
}

/// A friend in the strip: the avatar with its status dot and unread count,
/// and who and what in a tooltip.
fn face(friend: &FriendRow, now: u64) -> Element<'_, Message> {
    let offline = friend.presence == Presence::Offline;
    let picture = avatar(
        friend.avatar.as_deref(),
        &friend.name,
        AVATAR,
        Some(presence_color(friend.presence)),
        offline,
    );
    let picture: Element<'_, Message> = if friend.unread > 0 {
        // On the avatar's top-right corner: the strip has no room beside it,
        // and the status dot holds the bottom-right one.
        iced::widget::stack![
            picture,
            container(count_badge(friend.unread as usize))
                .align_right(Fill)
                .align_top(Fill),
        ]
        .into()
    } else {
        picture
    };
    let (detail, color) = detail(friend, now);
    let tip = column![
        text(&friend.name).size(theme::META).font(theme::SEMIBOLD),
        text(detail).size(12).style(theme::colored(color)),
    ]
    .spacing(2);
    let button = button(picture)
        .padding(4)
        .style(theme::list_row)
        .on_press(Message::OpenChat(Some(friend.steamid)));
    tooltip(
        button,
        container(tip).padding([6, 10]).style(theme::tooltip),
        tooltip::Position::Left,
    )
    .gap(6)
    .into()
}

fn separator<'a>() -> Element<'a, Message> {
    container(space())
        .height(1)
        .width(Fill)
        .style(|_| container::Style::default().background(theme::BORDER))
        .into()
}

fn quiet_note<'a>(words: &'a str) -> Element<'a, Message> {
    text(words).size(13).style(theme::muted).into()
}

pub(crate) fn thin_scrollbar(theme: &iced::Theme, status: scrollable::Status) -> scrollable::Style {
    let mut style = scrollable::default(theme, status);
    for rail in [&mut style.vertical_rail, &mut style.horizontal_rail] {
        rail.background = None;
        rail.border = iced::border::rounded(4);
        rail.scroller.border = iced::border::rounded(4);
    }
    style
}

/// A group's heading. It stays neutral: the status dots on the avatars
/// already say who is playing and who is online.
fn group_title<'a>(title: &str, count: usize) -> Element<'a, Message> {
    container(caps(&format!("{title} · {count}")).style(theme::faint))
        .padding(iced::Padding {
            top: 12.0,
            bottom: 4.0,
            left: 4.0,
            right: 0.0,
        })
        .into()
}

fn small_button<'a>(
    label: &'a str,
    style: fn(&iced::Theme, button::Status) -> button::Style,
    message: Message,
) -> Element<'a, Message> {
    button(text(label).size(12).font(theme::MEDIUM))
        .padding([3, 10])
        .style(style)
        .on_press(message)
        .into()
}

/// One line for all incoming requests: a few faces, who they are, and how
/// many. Clicking shows each with its buttons.
fn requests_summary(requests: &[FriendRow], open: bool) -> Element<'_, Message> {
    let mut faces = row![].spacing(-8.0);
    for friend in requests.iter().take(REQUEST_FACES) {
        faces = faces.push(avatar(friend.avatar.as_deref(), &friend.name, 26.0, None, false));
    }
    let mut names: Vec<&str> = requests.iter().take(2).map(|f| f.name.as_str()).collect();
    if requests.len() > 2 {
        names.push("…");
    }
    let line = row![
        faces,
        column![
            text("Friend requests").size(14).font(theme::SEMIBOLD),
            one_line(text(names.join(", ")).size(12).style(theme::muted)),
        ]
        .width(Fill),
        count_badge(requests.len()),
        icon(
            if open {
                icons::CHEVRON_DOWN
            } else {
                icons::CHEVRON_RIGHT
            },
            14
        )
        .style(theme::muted),
    ]
    .spacing(10)
    .align_y(Center);
    button(line)
        .padding([6, 6])
        .width(Fill)
        .style(theme::list_row)
        .on_press(Message::ToggleRequests)
        .into()
}

/// A friend request: who, with its buttons under the name.
fn request_row<'a>(
    friend: &'a FriendRow,
    request: Request,
    actions: impl Into<Element<'a, Message>>,
) -> Element<'a, Message> {
    let row = container(
        row![
            avatar(friend.avatar.as_deref(), &friend.name, AVATAR, None, false),
            column![
                one_line(text(&friend.name).size(14).font(theme::MEDIUM)),
                actions.into()
            ]
            .spacing(4)
            .width(Fill),
        ]
        .spacing(10)
        .align_y(Center),
    )
    .padding([4, 6]);
    context_menu(friend.steamid, row, move || menus::friend(friend, Some(request), &[]))
}

/// What a friend is doing, in words, and its colour.
fn detail(friend: &FriendRow, now: u64) -> (String, iced::Color) {
    let color = presence_color(friend.presence);
    match friend.presence {
        Presence::InGame => (friend.playing.as_deref().unwrap_or("In a game").to_owned(), color),
        Presence::Online => ("Online".into(), color),
        Presence::Away => ("Away".into(), color),
        Presence::Busy => ("Busy".into(), color),
        Presence::Offline => (
            friend
                .last_seen
                .map(|t| last_online(now, t))
                .unwrap_or_else(|| "Offline".into()),
            theme::FAINT,
        ),
    }
}

/// A friend in the list. Clicking opens the chat.
fn friend_row(friend: &FriendRow, now: u64) -> Element<'_, Message> {
    let (detail, color) = detail(friend, now);
    let offline = friend.presence == Presence::Offline;
    let name = text(&friend.name)
        .size(14)
        .font(theme::MEDIUM)
        .style(theme::colored(if offline { theme::MUTED } else { theme::TEXT }))
        .wrapping(text::Wrapping::None);
    let name: Element<'_, Message> = match &friend.persona_name {
        Some(real) => tooltip(
            name,
            container(text(real).size(13)).padding([6, 10]).style(theme::tooltip),
            tooltip::Position::Bottom,
        )
        .into(),
        None => name.into(),
    };
    let mut line = row![
        avatar(
            friend.avatar.as_deref(),
            &friend.name,
            AVATAR,
            Some(presence_color(friend.presence)),
            offline,
        ),
        column![
            name,
            text(detail)
                .size(12)
                .style(theme::colored(color))
                .wrapping(text::Wrapping::None)
        ]
        .spacing(1)
        .width(Fill)
        .clip(true),
    ]
    .spacing(10)
    .align_y(Center);
    if friend.unread > 0 {
        line = line.push(count_badge(friend.unread as usize));
    }
    button(line)
        .padding([5, 6])
        .width(Fill)
        .style(theme::list_row)
        .on_press(Message::OpenChat(Some(friend.steamid)))
        .into()
}

/// An open chat: who, the conversation, and a field to write in.
fn chat_view<'a>(chat: &'a ChatView, input: &'a str) -> Element<'a, Message> {
    let friend = &chat.friend;
    let (detail, color) = detail(friend, now());
    let header = row![
        icon_button(icons::ARROW_LEFT, "Back to friends", Some(Message::OpenChat(None))),
        avatar(
            friend.avatar.as_deref(),
            &friend.name,
            AVATAR,
            Some(presence_color(friend.presence)),
            false,
        ),
        column![
            text(&friend.name)
                .size(15)
                .font(theme::SEMIBOLD)
                .wrapping(text::Wrapping::None),
            text(detail)
                .size(12)
                .style(theme::colored(color))
                .wrapping(text::Wrapping::None),
        ]
        .width(Fill)
        .clip(true),
    ]
    .spacing(10)
    .align_y(Center);

    let note = |words: &'a str| text(words).size(12).style(theme::muted);
    let mut log = column![].spacing(6).width(Fill);
    match chat.history {
        History::Loading => log = log.push(note("Loading earlier messages…")),
        History::Failed => log = log.push(note("Couldn't load earlier messages.")),
        History::NotAsked | History::Loaded => {}
    }
    if chat.messages.is_empty() && chat.history == History::Loaded {
        log = log.push(note("No messages yet. Say hello below."));
    }
    log = log.extend(chat.messages.iter().map(bubble));
    let log = scrollable(log.padding(iced::Padding::default().right(10)))
        .anchor_bottom()
        .height(Fill)
        .style(thin_scrollbar);

    // The line stays, empty, so the field doesn't jump when it shows, and
    // keeps to one line however long the name is.
    let typing = one_line(
        text(if chat.typing {
            format!("{} is typing…", friend.name)
        } else {
            String::new()
        })
        .size(12)
        .style(theme::muted),
    );

    let can_send = !input.trim().is_empty();
    let compose = row![
        text_input("Message", input)
            .id(chat_input_id())
            .on_input(Message::ChatInput)
            .on_submit(Message::SendChat)
            .size(14)
            .padding([9, 12])
            .style(theme::input),
        button(icon(icons::SEND, 16))
            .padding([9, 12])
            .style(theme::primary)
            .on_press_maybe(can_send.then_some(Message::SendChat)),
    ]
    .spacing(6);

    column![header, separator(), log, typing, compose].spacing(10).into()
}

/// One message: the player's on the right, the friend's on the left.
fn bubble(message: &ChatMessage) -> Element<'_, Message> {
    // Links and other long words break where they must, so they stay in the bubble.
    let words = text(&message.text).size(14).wrapping(text::Wrapping::WordOrGlyph);
    let mut body = column![words].spacing(2);
    match message.state {
        Sending::Done => {}
        Sending::Pending(_) => body = body.push(text("Sending…").size(11).style(theme::muted)),
        Sending::Failed => body = body.push(text("Not sent").size(11).style(theme::colored(theme::DANGER))),
    }
    let from_me = message.from_me;
    let bubble = container(body)
        .padding([7, 12])
        .max_width(BUBBLE_WIDTH)
        .style(theme::bubble(from_me));
    let bubble = context_menu(message_key(message), bubble, || menus::chat_message(&message.text));
    let side = if from_me { iced::Right } else { iced::Left };
    container(bubble).width(Fill).align_x(side).into()
}

/// Names a message for its menu, so an open menu closes rather than copy
/// another message when the log shifts. Not its place in the log: the
/// oldest message drops off when a new one arrives at the limit. Pending
/// messages all have ordinal 0, so the text goes in too; two messages that
/// still match have the same text, and copying either is the same.
fn message_key(message: &ChatMessage) -> u64 {
    let mut hasher = DefaultHasher::new();
    (message.time, message.ordinal, message.from_me, &message.text).hash(&mut hasher);
    hasher.finish()
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default()
}

/// "Last online 3 days ago", from Unix times.
fn last_online(now: u64, then: u32) -> String {
    let ago = now.saturating_sub(u64::from(then));
    let (count, unit) = match ago {
        0..3600 => return "Last online recently".into(),
        3600..86_400 => (ago / 3600, "hour"),
        86_400..2_592_000 => (ago / 86_400, "day"),
        2_592_000..31_536_000 => (ago / 2_592_000, "month"),
        _ => (ago / 31_536_000, "year"),
    };
    let s = if count == 1 { "" } else { "s" };
    format!("Last online {count} {unit}{s} ago")
}

#[cfg(test)]
mod tests {
    use super::last_online;

    #[test]
    fn last_online_text() {
        let now = 1_800_000_000;
        assert_eq!(last_online(now, (now - 60) as u32), "Last online recently");
        assert_eq!(last_online(now, (now - 7200) as u32), "Last online 2 hours ago");
        assert_eq!(last_online(now, (now - 86_400) as u32), "Last online 1 day ago");
        assert_eq!(last_online(now, (now - 40 * 86_400) as u32), "Last online 1 month ago");
        assert_eq!(last_online(now, (now - 800 * 86_400) as u32), "Last online 2 years ago");
    }
}
