//! Desktop notifications, through the freedesktop notification service on
//! the session bus. The official client shows achievements in its in-game
//! overlay; rusty-vapor has none, so it tells the desktop instead.

use std::collections::HashMap;

use zbus::zvariant::Value;

/// Shows a notification, if the desktop has a notification service. Failures
/// are only logged: a notification is never worth more than that.
pub async fn show(summary: &str, body: &str) {
    if let Err(err) = send(summary, &escape(body)).await {
        tracing::info!(%err, "could not show a desktop notification");
    }
}

async fn send(summary: &str, body: &str) -> zbus::Result<()> {
    let bus = zbus::Connection::session().await?;
    let actions: &[&str] = &[];
    let hints: HashMap<&str, Value<'_>> = HashMap::new();
    // Notify(app_name, replaces_id, app_icon, summary, body, actions, hints, expire_timeout)
    bus.call_method(
        Some("org.freedesktop.Notifications"),
        "/org/freedesktop/Notifications",
        Some("org.freedesktop.Notifications"),
        "Notify",
        &("rusty-vapor", 0u32, "", summary, body, actions, hints, -1i32),
    )
    .await?;
    Ok(())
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
