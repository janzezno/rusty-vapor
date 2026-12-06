//! The friends panel beside the library, and the chat that opens in it.

use std::time::{SystemTime, UNIX_EPOCH};

use iced::widget::{Id, button, column, container, image, pick_list, row, scrollable, text, text_input, tooltip};
use iced::{Element, Fill, border};
use steam_core::chat::{ChatMessage, History, Sending};
use steam_core::friends::{ChatView, FriendRow, FriendsView, Presence, Status};

use crate::Message;

const WIDTH: f32 = 260.0;
/// Wider while a chat is open, so messages have room.
const CHAT_WIDTH: f32 = 340.0;
const AVATAR: f32 = 32.0;
const BUBBLE_WIDTH: f32 = 250.0;

/// The chat's message field, to focus when a chat opens.
pub fn chat_input_id() -> Id {
    Id::new("chat-input")
}

pub fn panel<'a>(view: &'a FriendsView, add_input: &'a str, chat_input: &'a str) -> Element<'a, Message> {
    if let Some(chat) = view
        .chat
        .as_ref()
        .filter(|_| view.online && view.status != Status::Offline)
    {
        return container(chat_view(chat, chat_input))
            .width(CHAT_WIDTH)
            .height(Fill)
            .padding(16)
            .style(container::bordered_box)
            .into();
    }
    let (name, avatar) = match &view.me {
        Some((name, avatar)) => (name.as_str(), avatar.as_deref()),
        None => ("", None),
    };
    let me = row![
        avatar_image(avatar, name),
        column![
            text(name).size(15),
            pick_list(Status::ALL, Some(view.status), Message::SetStatus)
                .text_size(13)
                .padding([2, 6]),
        ]
        .spacing(4),
    ]
    .spacing(10)
    .align_y(iced::Center);

    let body: Element<'a, Message> = if !view.online {
        text("Friends show while you're signed in to Steam.")
            .size(13)
            .style(text::secondary)
            .into()
    } else if view.status == Status::Offline {
        text("You're offline, so friends can't see you and Steam doesn't show what they do. Pick another status to see them.")
            .size(13)
            .style(text::secondary)
            .into()
    } else {
        let now = now();
        let add = row![
            text_input("Friend code or profile link", add_input)
                .on_input(Message::AddFriendInput)
                .on_submit(Message::AddFriend)
                .size(13)
                .padding(6),
            button(text("Add").size(13))
                .padding([6, 10])
                .on_press_maybe((!add_input.trim().is_empty()).then_some(Message::AddFriend)),
        ]
        .spacing(6);
        let mut top = column![add].spacing(6);
        if let Some(notice) = &view.notice {
            top = top.push(text(notice).size(12).style(text::secondary));
        }
        let groups = [
            ("In game", Presence::InGame..=Presence::InGame),
            ("Online", Presence::Online..=Presence::Busy),
            ("Offline", Presence::Offline..=Presence::Offline),
        ];
        let mut list = column![].spacing(4);
        if !view.requests.is_empty() {
            list = list.push(group_title("Friend requests", view.requests.len()));
            list = list.extend(view.requests.iter().map(|f| {
                request_row(
                    f,
                    row![
                        small_button("Accept", button::primary, Message::AcceptFriend(f.steamid)),
                        small_button("Ignore", button::secondary, Message::DeclineFriend(f.steamid)),
                    ]
                    .spacing(6),
                )
            }));
        }
        if !view.sent.is_empty() {
            list = list.push(group_title("Sent requests", view.sent.len()));
            list = list.extend(view.sent.iter().map(|f| {
                request_row(
                    f,
                    small_button("Cancel", button::secondary, Message::DeclineFriend(f.steamid)),
                )
            }));
        }
        if view.friends.is_empty() {
            list = list.push(text("No friends yet.").size(13).style(text::secondary));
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
            list = list.extend(members.into_iter().map(|f| friend_row(f, now)));
        }
        let list = scrollable(list.padding(iced::Padding::default().right(12))).height(Fill);
        column![top, list].spacing(8).into()
    };

    container(column![me, body].spacing(14))
        .width(WIDTH)
        .height(Fill)
        .padding(16)
        .style(container::bordered_box)
        .into()
}

fn group_title<'a>(title: &str, count: usize) -> Element<'a, Message> {
    container(text(format!("{title} ({count})")).size(12).style(text::secondary))
        .padding([8, 0])
        .into()
}

fn small_button<'a>(
    label: &'a str,
    style: fn(&iced::Theme, button::Status) -> button::Style,
    message: Message,
) -> Element<'a, Message> {
    button(text(label).size(12))
        .padding([2, 8])
        .style(style)
        .on_press(message)
        .into()
}

/// A friend request: who, with its buttons under the name.
fn request_row<'a>(friend: &'a FriendRow, actions: impl Into<Element<'a, Message>>) -> Element<'a, Message> {
    row![
        avatar_image(friend.avatar.as_deref(), &friend.name),
        column![
            text(&friend.name).size(14).wrapping(text::Wrapping::None),
            actions.into()
        ]
        .spacing(4),
    ]
    .spacing(10)
    .align_y(iced::Center)
    .into()
}

/// What a friend is doing, in words, and its colour.
fn detail(friend: &FriendRow, now: u64) -> (String, fn(&iced::Theme) -> text::Style) {
    match friend.presence {
        Presence::InGame => (
            format!("Playing {}", friend.playing.as_deref().unwrap_or("a game")),
            text::success,
        ),
        Presence::Online => ("Online".into(), text::primary),
        Presence::Away => ("Away".into(), text::warning),
        Presence::Busy => ("Busy".into(), text::warning),
        Presence::Offline => (
            friend
                .last_seen
                .map(|t| last_online(now, t))
                .unwrap_or_else(|| "Offline".into()),
            text::secondary,
        ),
    }
}

/// A friend in the list. Clicking opens the chat.
fn friend_row(friend: &FriendRow, now: u64) -> Element<'_, Message> {
    let (detail, style) = detail(friend, now);
    let name = text(&friend.name).size(14).wrapping(text::Wrapping::None);
    let name: Element<'_, Message> = match &friend.persona_name {
        Some(real) => tooltip(
            name,
            container(text(real).size(13)).padding(6).style(container::rounded_box),
            tooltip::Position::Bottom,
        )
        .into(),
        None => name.into(),
    };
    let mut line = row![
        avatar_image(friend.avatar.as_deref(), &friend.name),
        column![name, text(detail).size(12).style(style).wrapping(text::Wrapping::None)].width(Fill),
    ]
    .spacing(10)
    .align_y(iced::Center);
    if friend.unread > 0 {
        line = line.push(unread_badge(friend.unread));
    }
    button(line)
        .padding([2, 4])
        .width(Fill)
        .style(row_style)
        .on_press(Message::OpenChat(Some(friend.steamid)))
        .into()
}

/// The number of unread messages, in a small pill.
fn unread_badge<'a>(count: u32) -> Element<'a, Message> {
    container(text(count).size(11))
        .padding([1, 6])
        .style(|theme: &iced::Theme| container::Style {
            border: border::rounded(8),
            ..container::primary(theme)
        })
        .into()
}

/// A list row that shows it can be clicked.
fn row_style(theme: &iced::Theme, status: button::Status) -> button::Style {
    let palette = theme.extended_palette();
    let background = match status {
        button::Status::Hovered | button::Status::Pressed => Some(palette.background.weak.color.into()),
        _ => None,
    };
    button::Style {
        background,
        text_color: palette.background.base.text,
        border: border::rounded(4),
        ..button::Style::default()
    }
}

/// An open chat: who, the conversation, and a field to write in.
fn chat_view<'a>(chat: &'a ChatView, input: &'a str) -> Element<'a, Message> {
    let friend = &chat.friend;
    let (detail, style) = detail(friend, now());
    let header = row![
        button(text("←").size(16))
            .padding([2, 8])
            .style(button::text)
            .on_press(Message::OpenChat(None)),
        avatar_image(friend.avatar.as_deref(), &friend.name),
        column![
            text(&friend.name).size(15).wrapping(text::Wrapping::None),
            text(detail).size(12).style(style).wrapping(text::Wrapping::None),
        ],
    ]
    .spacing(8)
    .align_y(iced::Center);

    let note = |words: &'a str| text(words).size(12).style(text::secondary);
    let mut log = column![].spacing(6).width(Fill);
    match chat.history {
        History::Loading => log = log.push(note("Loading earlier messages…")),
        History::Failed => log = log.push(note("Couldn't load earlier messages.")),
        History::NotAsked | History::Loaded => {}
    }
    if chat.messages.is_empty() && chat.history == History::Loaded {
        log = log.push(note("No messages yet."));
    }
    log = log.extend(chat.messages.iter().map(bubble));
    let log = scrollable(log.padding(iced::Padding::default().right(12)))
        .anchor_bottom()
        .height(Fill);

    // The line stays, empty, so the field doesn't jump when it shows.
    let typing = text(if chat.typing {
        format!("{} is typing…", friend.name)
    } else {
        String::new()
    })
    .size(12)
    .style(text::secondary);

    let can_send = !input.trim().is_empty();
    let compose = row![
        text_input("Message", input)
            .id(chat_input_id())
            .on_input(Message::ChatInput)
            .on_submit(Message::SendChat)
            .size(14)
            .padding(8),
        button(text("Send").size(13))
            .padding([8, 12])
            .on_press_maybe(can_send.then_some(Message::SendChat)),
    ]
    .spacing(6);

    column![header, log, typing, compose].spacing(8).into()
}

/// One message: the player's on the right, the friend's on the left.
fn bubble(message: &ChatMessage) -> Element<'_, Message> {
    // Links and other long words break where they must, so they stay in the bubble.
    let words = text(&message.text).size(14).wrapping(text::Wrapping::WordOrGlyph);
    let mut body = column![words].spacing(2);
    match message.state {
        Sending::Done => {}
        Sending::Pending(_) => body = body.push(text("Sending…").size(11).style(text::secondary)),
        Sending::Failed => body = body.push(text("Not sent").size(11).style(text::danger)),
    }
    let from_me = message.from_me;
    let bubble = container(body)
        .padding([6, 10])
        .max_width(BUBBLE_WIDTH)
        .style(move |theme: &iced::Theme| {
            let base = if from_me {
                container::primary(theme)
            } else {
                container::rounded_box(theme)
            };
            container::Style {
                border: border::rounded(10),
                ..base
            }
        });
    let side = if from_me { iced::Right } else { iced::Left };
    container(bubble).width(Fill).align_x(side).into()
}

/// The avatar, or the first letter of the name until it is downloaded.
fn avatar_image<'a>(path: Option<&std::path::Path>, name: &str) -> Element<'a, Message> {
    match path {
        Some(path) => image(image::Handle::from_path(path))
            .width(AVATAR)
            .height(AVATAR)
            .into(),
        None => {
            let letter = name
                .chars()
                .next()
                .map(|c| c.to_uppercase().to_string())
                .unwrap_or_default();
            container(text(letter).size(14))
                .center(AVATAR)
                .style(container::secondary)
                .into()
        }
    }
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
