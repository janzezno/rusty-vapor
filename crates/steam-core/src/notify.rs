//! Desktop notifications, through the freedesktop notification service on
//! the session bus. The official client shows achievements in its in-game
//! overlay; rusty-vapor has none, so it tells the desktop instead. Chat
//! messages also show here while the window isn't focused.

use std::collections::HashMap;

use tokio::sync::mpsc;
use zbus::zvariant::Value;

const SERVICE: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";

/// Shows a notification, if the desktop has a notification service. Failures
/// are only logged: a notification is never worth more than that.
pub async fn show(summary: &str, body: &str) {
    let shown = match zbus::Connection::session().await {
        Ok(bus) => notify(&bus, 0, summary, &escape(body), None).await,
        Err(err) => Err(err),
    };
    if let Err(err) = shown {
        tracing::info!(%err, "could not show a desktop notification");
    }
}

/// Notifications that each belong to something (a friend's chat): showing
/// another for the same key replaces the one already there.
pub struct Notifier(mpsc::UnboundedSender<Note>);

enum Note {
    Show { key: u64, summary: String, body: String },
    Close(u64),
}

impl Notifier {
    /// Starts the task that talks to the notification service.
    pub fn spawn() -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        tokio::spawn(run(rx));
        Notifier(tx)
    }

    /// Shows a chat message, replacing the last one shown for `key`.
    pub fn show(&self, key: u64, summary: &str, body: &str) {
        let _ = self.0.send(Note::Show {
            key,
            summary: summary.to_owned(),
            body: body.to_owned(),
        });
    }

    /// Takes away the notification for `key`, if one shows.
    pub fn close(&self, key: u64) {
        let _ = self.0.send(Note::Close(key));
    }
}

async fn run(mut notes: mpsc::UnboundedReceiver<Note>) {
    let mut bus: Option<zbus::Connection> = None;
    // The notification each key last showed.
    let mut shown: HashMap<u64, u32> = HashMap::new();
    while let Some(note) = notes.recv().await {
        if matches!(note, Note::Close(key) if !shown.contains_key(&key)) {
            continue;
        }
        if bus.is_none() {
            match zbus::Connection::session().await {
                Ok(connection) => bus = Some(connection),
                Err(err) => {
                    tracing::info!(%err, "could not reach the notification service");
                    continue;
                }
            }
        }
        let Some(connection) = &bus else { continue };
        let result = match note {
            Note::Show { key, summary, body } => {
                let replaces = shown.get(&key).copied().unwrap_or(0);
                notify(connection, replaces, &summary, &escape(&body), Some("im.received"))
                    .await
                    .map(|id| {
                        shown.insert(key, id);
                    })
            }
            Note::Close(key) => match shown.remove(&key) {
                Some(id) => connection
                    .call_method(Some(SERVICE), PATH, Some(SERVICE), "CloseNotification", &(id,))
                    .await
                    .map(drop),
                None => Ok(()),
            },
        };
        if let Err(err) = result {
            tracing::info!(%err, "could not show a desktop notification");
        }
    }
}

/// Shows a notification, in place of `replaces` when that isn't 0. Returns its id.
async fn notify(
    bus: &zbus::Connection,
    replaces: u32,
    summary: &str,
    body: &str,
    category: Option<&str>,
) -> zbus::Result<u32> {
    let actions: &[&str] = &[];
    let mut hints: HashMap<&str, Value<'_>> = HashMap::new();
    if let Some(category) = category {
        hints.insert("category", Value::from(category));
    }
    // Notify(app_name, replaces_id, app_icon, summary, body, actions, hints, expire_timeout)
    let reply = bus
        .call_method(
            Some(SERVICE),
            PATH,
            Some(SERVICE),
            "Notify",
            &("rusty-vapor", replaces, "", summary, body, actions, hints, -1i32),
        )
        .await?;
    reply.body().deserialize::<u32>()
}

/// The body may be read as markup; game texts are plain.
fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    #[test]
    fn game_text_is_not_markup() {
        assert_eq!(super::escape("<b>A & B</b>"), "&lt;b&gt;A &amp; B&lt;/b&gt;");
    }
}
