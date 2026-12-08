//! One-to-one chats with friends: the messages of each conversation, unread
//! counts and who is typing. Pure state; `Social` does the talking to Steam.
//!
//! Messages come from three places that overlap: history Steam keeps
//! (`FriendMessages.GetRecentMessages`), messages that arrive while signed in,
//! and the player's own messages. They are merged by time and ordinal, and
//! a message seen twice is kept once.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use steam_net::SteamId;
use steam_proto::{
    CFriendMessagesIncomingMessageNotification, c_friend_messages_get_recent_messages_response::FriendMessage,
};

/// Messages kept per conversation.
pub const KEPT: usize = 100;
/// How long "typing…" shows after Steam says a friend types.
pub const TYPING_SHOWN: Duration = Duration::from_secs(15);
/// How often the player's typing is sent to a friend, at most.
pub const TYPING_SENT_EVERY: Duration = Duration::from_secs(10);

/// `EChatEntryType` values.
pub mod entry {
    pub const TEXT: i32 = 1;
    pub const TYPING: i32 = 2;
}

/// One message, as the chat shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatMessage {
    pub from_me: bool,
    /// Steam's Unix time for it. For one still being sent, the local time.
    pub time: u32,
    /// Orders messages within the same second.
    pub ordinal: u32,
    /// Plain text, with Steam's markup taken out.
    pub text: String,
    pub state: Sending,
}

/// Where one of the player's messages stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sending {
    /// Steam has it (or it is someone else's).
    Done,
    /// Waiting for Steam. `u64` tells it apart from other pending messages.
    Pending(u64),
    Failed,
}

impl ChatMessage {
    fn key(&self) -> (u32, u32, bool) {
        (self.time, self.ordinal, self.from_me)
    }
}

#[derive(Debug, Default)]
struct Conversation {
    /// What Steam has, oldest first.
    messages: Vec<ChatMessage>,
    /// The player's messages Steam hasn't taken (yet), shown after `messages`.
    outbox: Vec<ChatMessage>,
    unread: u32,
    /// Steam's time of the newest message, to say it was read.
    last_time: u32,
    typing_until: Option<Instant>,
    history: History,
    /// When the player's typing was last sent.
    typing_sent: Option<Instant>,
}

impl Conversation {
    fn insert(&mut self, message: ChatMessage) {
        self.last_time = self.last_time.max(message.time);
        let at = self.messages.partition_point(|m| m.key() <= message.key());
        if at > 0 && self.messages[at - 1].key() == message.key() {
            return;
        }
        self.messages.insert(at, message);
        if self.messages.len() > KEPT {
            self.messages.drain(..self.messages.len() - KEPT);
        }
    }
}

/// Whether Steam's history of a conversation is here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum History {
    #[default]
    NotAsked,
    Loading,
    Loaded,
    Failed,
}

/// What an incoming chat notification was.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Incoming {
    /// A message from the friend, with its text.
    Message(String),
    /// The player's own message, sent from another client.
    Echo,
    Typing,
    /// Something not shown (invites and other entry types).
    Ignored,
}

/// Every conversation of this session.
#[derive(Debug, Default)]
pub struct Chats {
    me: u64,
    conversations: HashMap<u64, Conversation>,
    next_pending: u64,
}

impl Chats {
    pub fn new(me: u64) -> Self {
        Chats { me, ..Chats::default() }
    }

    fn conversation(&mut self, friend: u64) -> &mut Conversation {
        self.conversations.entry(friend).or_default()
    }

    /// Takes a message Steam pushed: from a friend, or the player's own from
    /// another client (`local_echo`).
    pub fn incoming(&mut self, note: &CFriendMessagesIncomingMessageNotification, now: Instant) -> Incoming {
        let friend = note.steamid_friend();
        let echo = note.local_echo();
        match note.chat_entry_type() {
            entry::TYPING if !echo => {
                self.conversation(friend).typing_until = Some(now + TYPING_SHOWN);
                Incoming::Typing
            }
            entry::TEXT => {
                let text = plain_text(note.message());
                let chat = self.conversation(friend);
                chat.insert(ChatMessage {
                    from_me: echo,
                    time: note.rtime32_server_timestamp(),
                    ordinal: note.ordinal(),
                    text: text.clone(),
                    state: Sending::Done,
                });
                if echo {
                    // Answering from another client reads the conversation there.
                    chat.unread = 0;
                    Incoming::Echo
                } else {
                    chat.typing_until = None;
                    chat.unread += 1;
                    Incoming::Message(text)
                }
            }
            _ => Incoming::Ignored,
        }
    }

    /// Merges history from Steam, or notes that it couldn't be had (`None`).
    pub fn history(&mut self, friend: u64, messages: Option<&[FriendMessage]>) {
        let me = SteamId(self.me).account_id();
        let chat = self.conversation(friend);
        let Some(messages) = messages else {
            chat.history = History::Failed;
            return;
        };
        chat.history = History::Loaded;
        for m in messages {
            chat.insert(ChatMessage {
                from_me: m.accountid() == me,
                time: m.timestamp(),
                ordinal: m.ordinal(),
                text: plain_text(m.message()),
                state: Sending::Done,
            });
        }
    }

    /// Whether Steam should be asked for the history of `friend`: not yet
    /// asked, or it failed last time. Marks it as loading when so.
    pub fn ask_history(&mut self, friend: u64) -> bool {
        let chat = self.conversation(friend);
        let ask = matches!(chat.history, History::NotAsked | History::Failed);
        if ask {
            chat.history = History::Loading;
        }
        ask
    }

    pub fn history_state(&self, friend: u64) -> History {
        self.conversations.get(&friend).map_or(History::NotAsked, |c| c.history)
    }

    /// Unread counts Steam keeps, from `GetActiveMessageSessions`. A count
    /// already higher here (messages that came in meanwhile) stays.
    pub fn unread_from_steam(&mut self, sessions: impl IntoIterator<Item = (u32, u32, u32)>) {
        for (account, unread, last_time) in sessions {
            let chat = self.conversation(SteamId::INDIVIDUAL_UNKNOWN.0 | u64::from(account));
            chat.unread = chat.unread.max(unread);
            chat.last_time = chat.last_time.max(last_time);
        }
    }

    /// Adds the player's message, shown at once while Steam gets it. Returns
    /// the id to finish it with.
    pub fn send(&mut self, friend: u64, text: &str, unix_now: u32) -> u64 {
        self.next_pending += 1;
        let id = self.next_pending;
        let chat = self.conversation(friend);
        chat.outbox.push(ChatMessage {
            from_me: true,
            time: unix_now,
            ordinal: 0,
            text: plain_text(text),
            state: Sending::Pending(id),
        });
        chat.typing_sent = None;
        id
    }

    /// Steam took a message (`Some` with its time, ordinal and text as Steam
    /// keeps it), or it couldn't be sent (`None`).
    pub fn sent(&mut self, friend: u64, id: u64, confirmed: Option<(u32, u32, String)>) {
        let Some(chat) = self.conversations.get_mut(&friend) else {
            return;
        };
        let Some(at) = chat.outbox.iter().position(|m| m.state == Sending::Pending(id)) else {
            return;
        };
        match confirmed {
            Some((time, ordinal, text)) => {
                let mut message = chat.outbox.remove(at);
                message.time = time;
                message.ordinal = ordinal;
                if !text.is_empty() {
                    message.text = plain_text(&text);
                }
                message.state = Sending::Done;
                chat.insert(message);
            }
            None => chat.outbox[at].state = Sending::Failed,
        }
    }

    /// Whether the player's typing should be sent to `friend` now.
    pub fn should_send_typing(&mut self, friend: u64, now: Instant) -> bool {
        let chat = self.conversation(friend);
        if chat.typing_sent.is_some_and(|at| now < at + TYPING_SENT_EVERY) {
            return false;
        }
        chat.typing_sent = Some(now);
        true
    }

    /// Marks the conversation read. Returns the time of its newest message,
    /// to tell Steam, when there was something unread.
    pub fn read(&mut self, friend: u64) -> Option<u32> {
        let chat = self.conversations.get_mut(&friend)?;
        if chat.unread == 0 {
            return None;
        }
        chat.unread = 0;
        Some(chat.last_time)
    }

    /// The conversation was read on another client.
    pub fn read_elsewhere(&mut self, friend: u64) -> bool {
        self.conversations
            .get_mut(&friend)
            .is_some_and(|chat| std::mem::take(&mut chat.unread) != 0)
    }

    pub fn unread(&self, friend: u64) -> u32 {
        self.conversations.get(&friend).map_or(0, |c| c.unread)
    }

    /// The conversation, oldest first, with messages still being sent (or
    /// that failed) at the end.
    pub fn messages(&self, friend: u64) -> impl Iterator<Item = &ChatMessage> {
        self.conversations
            .get(&friend)
            .into_iter()
            .flat_map(|c| c.messages.iter().chain(&c.outbox))
    }

    pub fn is_typing(&self, friend: u64, now: Instant) -> bool {
        self.conversations
            .get(&friend)
            .and_then(|c| c.typing_until)
            .is_some_and(|until| now < until)
    }

    /// When the next "typing…" stops showing.
    pub fn next_typing_end(&self, now: Instant) -> Option<Instant> {
        self.conversations
            .values()
            .filter_map(|c| c.typing_until)
            .filter(|&until| until > now)
            .min()
    }
}

/// Steam's chat markup (a BBCode) as plain text. Links keep their address,
/// emoticons and stickers become `:name:`, other tags leave their content,
/// and `\[` is a plain bracket.
pub fn plain_text(bbcode: &str) -> String {
    let mut parser = Parser { rest: bbcode, depth: 0 };
    let mut out = String::new();
    parser.content(None, &mut out);
    out
}

/// How deep tags may nest before more are shown as text. Each level is a
/// call of [`Parser::content`], and the sender decides how many there are.
const MAX_NESTING: usize = 32;

struct Parser<'a> {
    rest: &'a str,
    /// Tags open around the text being read.
    depth: usize,
}

struct Tag<'a> {
    name: String,
    /// `[name=value]`
    value: Option<&'a str>,
    /// `key=value` and `key="value"` after the name.
    attrs: Vec<(&'a str, &'a str)>,
}

impl<'a> Tag<'a> {
    fn attr(&self, key: &str) -> Option<&'a str> {
        self.attrs.iter().find(|(k, _)| *k == key).map(|(_, v)| *v)
    }
}

impl<'a> Parser<'a> {
    /// Reads text into `out` until `[/until]` (taken) or the end.
    fn content(&mut self, until: Option<&str>, out: &mut String) {
        while let Some(c) = self.rest.chars().next() {
            if c == '\\' && (self.rest[1..].starts_with('[') || self.rest[1..].starts_with(']')) {
                out.push_str(&self.rest[1..2]);
                self.rest = &self.rest[2..];
            } else if c == '[' {
                if let Some((name, after)) = close_tag(self.rest) {
                    self.rest = after;
                    if until.is_some_and(|u| u.eq_ignore_ascii_case(name)) {
                        return;
                    }
                    // A closing tag with nothing open is dropped.
                } else if let Some((tag, after)) = open_tag(self.rest).filter(|_| self.depth < MAX_NESTING) {
                    self.rest = after;
                    let mut body = String::new();
                    self.depth += 1;
                    self.content(Some(&tag.name), &mut body);
                    self.depth -= 1;
                    out.push_str(&shown(&tag, body));
                } else {
                    out.push('[');
                    self.rest = &self.rest[1..];
                }
            } else {
                out.push(c);
                self.rest = &self.rest[c.len_utf8()..];
            }
        }
    }
}

/// What a tag shows, given the text inside it.
fn shown(tag: &Tag<'_>, body: String) -> String {
    match tag.name.as_str() {
        "url" => {
            let href = tag.value.unwrap_or(&body).to_owned();
            if body.is_empty() || body == href {
                href
            } else {
                format!("{body} ({href})")
            }
        }
        "emoticon" => format!(":{}:", tag.value.unwrap_or(&body)),
        "sticker" => format!(":{}:", tag.attr("type").or(tag.value).unwrap_or("sticker")),
        "img" => tag.attr("src").or(tag.value).map_or(body, str::to_owned),
        "gameinvite" | "lobbyinvite" => "(game invite)".into(),
        "tradeoffer" => "(trade offer)".into(),
        _ => body,
    }
}

/// The tags Steam's chat uses. Anything else in brackets is text.
const TAGS: &[&str] = &[
    "b",
    "i",
    "u",
    "s",
    "spoiler",
    "code",
    "pre",
    "quote",
    "h1",
    "h2",
    "h3",
    "mention",
    "url",
    "emoticon",
    "sticker",
    "img",
    "gameinvite",
    "lobbyinvite",
    "tradeoffer",
];

/// `[/name]` at the start of `s`: the name and what follows.
fn close_tag(s: &str) -> Option<(&str, &str)> {
    let inner = s.strip_prefix("[/")?;
    let end = inner.find(']')?;
    let name = &inner[..end];
    is_tag_name(name).then(|| (name, &inner[end + 1..]))
}

/// `[name=value key="value"]` at the start of `s`: the tag and what follows.
fn open_tag(s: &str) -> Option<(Tag<'_>, &str)> {
    let inner = s.strip_prefix('[')?;
    let name_end = inner.find(|c: char| !c.is_ascii_alphanumeric()).unwrap_or(inner.len());
    let name = &inner[..name_end];
    if !is_tag_name(name) {
        return None;
    }
    let mut rest = &inner[name_end..];
    let mut tag = Tag {
        name: name.to_ascii_lowercase(),
        value: None,
        attrs: Vec::new(),
    };
    if let Some(after) = rest.strip_prefix('=') {
        let (value, after) = attr_value(after)?;
        tag.value = Some(value);
        rest = after;
    }
    loop {
        rest = rest.trim_start_matches(' ');
        if let Some(after) = rest.strip_prefix(']') {
            return Some((tag, after));
        }
        let key_end = rest.find(['=', ']', ' '])?;
        let key = &rest[..key_end];
        rest = &rest[key_end..];
        match rest.strip_prefix('=') {
            Some(after) => {
                let (value, after) = attr_value(after)?;
                tag.attrs.push((key, value));
                rest = after;
            }
            None => tag.attrs.push((key, "")),
        }
    }
}

/// A value, quoted or running to the next space or `]`.
fn attr_value(s: &str) -> Option<(&str, &str)> {
    if let Some(quoted) = s.strip_prefix('"') {
        let end = quoted.find('"')?;
        Some((&quoted[..end], &quoted[end + 1..]))
    } else {
        let end = s.find([' ', ']'])?;
        Some((&s[..end], &s[end..]))
    }
}

fn is_tag_name(name: &str) -> bool {
    TAGS.iter().any(|t| t.eq_ignore_ascii_case(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ME: u64 = 76561197960265729;
    const ALICE: u64 = 76561197960265730;

    #[test]
    fn markup_becomes_plain_text() {
        assert_eq!(plain_text("hello"), "hello");
        assert_eq!(plain_text("[b]bold[/b] and [i]it[/i]"), "bold and it");
        assert_eq!(
            plain_text("[url=https://example.com]a site[/url]"),
            "a site (https://example.com)"
        );
        assert_eq!(
            plain_text("see [url]https://example.com[/url]!"),
            "see https://example.com!"
        );
        assert_eq!(
            plain_text("[url=https://example.com]https://example.com[/url]"),
            "https://example.com"
        );
        assert_eq!(plain_text("hi [emoticon]steamhappy[/emoticon]"), "hi :steamhappy:");
        assert_eq!(
            plain_text("[sticker type=\"Cat Wave\" limit=\"0\"][/sticker]"),
            ":Cat Wave:"
        );
        assert_eq!(plain_text("\\[b\\] is a tag"), "[b] is a tag");
        assert_eq!(plain_text("[img src=https://x/y.png][/img]"), "https://x/y.png");
        assert_eq!(plain_text("[quote=Alice]earlier[/quote] reply"), "earlier reply");
    }

    #[test]
    fn markup_that_isnt_markup_stays() {
        assert_eq!(plain_text("a [ b"), "a [ b");
        assert_eq!(plain_text("[not closed"), "[not closed");
        assert_eq!(plain_text("1 < [2] [/x] [foo=bar]"), "1 < [2] [/x] [foo=bar]");
        assert_eq!(plain_text("stray [/b] close"), "stray  close");
        assert_eq!(plain_text("[B]caps[/b]"), "caps");
        assert_eq!(plain_text("[gameinvite appid=440][/gameinvite]"), "(game invite)");
        assert_eq!(plain_text("[b]unclosed"), "unclosed");
        assert_eq!(plain_text("ěšč [u]ž[/u] 🎮"), "ěšč ž 🎮");
        assert_eq!(plain_text("C:\\path"), "C:\\path");
        assert_eq!(plain_text("[spoiler][b]x[/spoiler]"), "x");
    }

    /// A friend's message decides how deep tags nest. Past a limit they are
    /// shown as text, rather than recurse until the stack runs out.
    #[test]
    fn deep_nesting_does_not_overflow() {
        let deep = "[b]".repeat(200_000) + "x";
        let shown = plain_text(&deep);
        assert!(shown.ends_with('x'));
        assert!(shown.starts_with("[b]"));
        let shallow = "[b]".repeat(MAX_NESTING) + "x";
        assert_eq!(plain_text(&shallow), "x");
    }

    fn incoming(
        entry_type: i32,
        text: &str,
        time: u32,
        ordinal: u32,
        echo: bool,
    ) -> CFriendMessagesIncomingMessageNotification {
        CFriendMessagesIncomingMessageNotification {
            steamid_friend: Some(ALICE),
            chat_entry_type: Some(entry_type),
            message: Some(text.into()),
            rtime32_server_timestamp: Some(time),
            ordinal: Some(ordinal),
            local_echo: Some(echo),
            ..Default::default()
        }
    }

    fn history(account: u32, text: &str, time: u32, ordinal: u32) -> FriendMessage {
        FriendMessage {
            accountid: Some(account),
            timestamp: Some(time),
            message: Some(text.into()),
            ordinal: Some(ordinal),
            ..Default::default()
        }
    }

    fn texts(chats: &Chats) -> Vec<(bool, &str)> {
        chats.messages(ALICE).map(|m| (m.from_me, m.text.as_str())).collect()
    }

    #[test]
    fn history_merges_with_live_messages_once() {
        let now = Instant::now();
        let mut chats = Chats::new(ME);
        assert_eq!(
            chats.incoming(&incoming(1, "late", 300, 0, false), now),
            Incoming::Message("late".into())
        );
        let me = SteamId(ME).account_id();
        let alice = SteamId(ALICE).account_id();
        // Steam sends history newest first, and includes the live message.
        assert!(chats.ask_history(ALICE));
        assert!(!chats.ask_history(ALICE));
        assert_eq!(chats.history_state(ALICE), History::Loading);
        chats.history(
            ALICE,
            Some(&[
                history(alice, "late", 300, 0),
                history(me, "second", 200, 1),
                history(alice, "same second", 200, 0),
                history(alice, "first", 100, 0),
            ]),
        );
        assert_eq!(chats.history_state(ALICE), History::Loaded);
        assert!(!chats.ask_history(ALICE));
        assert_eq!(
            texts(&chats),
            [
                (false, "first"),
                (false, "same second"),
                (true, "second"),
                (false, "late")
            ]
        );
    }

    #[test]
    fn only_the_newest_are_kept() {
        let mut chats = Chats::new(ME);
        let alice = SteamId(ALICE).account_id();
        let many: Vec<_> = (0..KEPT as u32 + 20)
            .map(|i| history(alice, &i.to_string(), i, 0))
            .collect();
        chats.history(ALICE, Some(&many));
        let kept: Vec<_> = chats.messages(ALICE).collect();
        assert_eq!(kept.len(), KEPT);
        assert_eq!(kept[0].text, "20");
    }

    #[test]
    fn failed_history_is_asked_again() {
        let mut chats = Chats::new(ME);
        assert!(chats.ask_history(ALICE));
        chats.history(ALICE, None);
        assert_eq!(chats.history_state(ALICE), History::Failed);
        assert!(chats.ask_history(ALICE));
    }

    #[test]
    fn unread_counts() {
        let now = Instant::now();
        let mut chats = Chats::new(ME);
        chats.unread_from_steam([(SteamId(ALICE).account_id(), 2, 50)]);
        assert_eq!(chats.unread(ALICE), 2);
        chats.incoming(&incoming(1, "hi", 60, 0, false), now);
        assert_eq!(chats.unread(ALICE), 3);
        // A late answer from Steam doesn't lower what is counted here.
        chats.unread_from_steam([(SteamId(ALICE).account_id(), 1, 50)]);
        assert_eq!(chats.unread(ALICE), 3);
        assert_eq!(chats.read(ALICE), Some(60));
        assert_eq!(chats.read(ALICE), None);
        chats.incoming(&incoming(1, "again", 70, 0, false), now);
        assert!(chats.read_elsewhere(ALICE));
        assert_eq!(chats.unread(ALICE), 0);
    }

    #[test]
    fn local_echo_is_the_players_and_reads_the_chat() {
        let now = Instant::now();
        let mut chats = Chats::new(ME);
        chats.incoming(&incoming(1, "question?", 10, 0, false), now);
        assert_eq!(chats.incoming(&incoming(1, "answer", 20, 0, true), now), Incoming::Echo);
        assert_eq!(texts(&chats), [(false, "question?"), (true, "answer")]);
        assert_eq!(chats.unread(ALICE), 0);
    }

    #[test]
    fn typing_shows_for_a_while_and_ends_with_the_message() {
        let now = Instant::now();
        let mut chats = Chats::new(ME);
        assert_eq!(chats.incoming(&incoming(2, "", 10, 0, false), now), Incoming::Typing);
        assert!(chats.is_typing(ALICE, now + Duration::from_secs(1)));
        assert!(!chats.is_typing(ALICE, now + TYPING_SHOWN));
        assert_eq!(chats.next_typing_end(now), Some(now + TYPING_SHOWN));
        chats.incoming(&incoming(1, "done", 11, 0, false), now);
        assert!(!chats.is_typing(ALICE, now));
        // The player's own typing elsewhere isn't shown.
        assert_eq!(chats.incoming(&incoming(2, "", 12, 0, true), now), Incoming::Ignored);
    }

    #[test]
    fn sending() {
        let mut chats = Chats::new(ME);
        let first = chats.send(ALICE, "one", 100);
        let second = chats.send(ALICE, "two", 100);
        let states = |chats: &Chats| -> Vec<(String, Sending)> {
            chats.messages(ALICE).map(|m| (m.text.clone(), m.state)).collect()
        };
        assert_eq!(states(&chats)[0], ("one".into(), Sending::Pending(first)));
        chats.sent(ALICE, second, None);
        // Steam's clock is ahead of this one.
        chats.sent(ALICE, first, Some((150, 3, "one".into())));
        assert_eq!(
            states(&chats),
            [("one".into(), Sending::Done), ("two".into(), Sending::Failed)]
        );
        assert_eq!(chats.messages(ALICE).next().unwrap().time, 150);
    }

    #[test]
    fn typing_is_sent_at_most_every_ten_seconds() {
        let now = Instant::now();
        let mut chats = Chats::new(ME);
        assert!(chats.should_send_typing(ALICE, now));
        assert!(!chats.should_send_typing(ALICE, now + Duration::from_secs(5)));
        assert!(chats.should_send_typing(ALICE, now + TYPING_SENT_EVERY));
        // Sending a message starts over.
        chats.send(ALICE, "x", 1);
        assert!(chats.should_send_typing(ALICE, now + TYPING_SENT_EVERY));
    }
}
