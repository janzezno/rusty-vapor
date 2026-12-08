//! Keeps the last login in the OS keyring (Secret Service on Linux,
//! Keychain on macOS, Credential Manager on Windows).
//!
//! These calls block on the keyring service: from async code, run them in
//! `tokio::task::spawn_blocking`.

use serde::{Deserialize, Serialize};

use crate::{Result, Tokens};

const SERVICE: &str = "rusty-vapor";
const USER: &str = "last-login";
/// Service name from before the project was renamed. [`load`] moves a login
/// saved under it to [`SERVICE`]; [`clear`] removes it too.
const OLD_SERVICE: &str = "amazing-steam";

/// The login kept in the keyring. Its `Debug` shows only the account name.
#[derive(Clone, Serialize, Deserialize)]
pub struct SavedLogin {
    pub account_name: String,
    pub refresh_token: String,
    #[serde(default)]
    pub guard_data: Option<String>,
}

impl std::fmt::Debug for SavedLogin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SavedLogin")
            .field("account_name", &self.account_name)
            .finish_non_exhaustive()
    }
}

impl SavedLogin {
    /// The account's SteamID, read from the refresh token (a JWT whose
    /// `sub` claim holds it). Lets games know who plays while offline.
    pub fn steamid(&self) -> Option<u64> {
        use base64::Engine as _;
        let payload = self.refresh_token.split('.').nth(1)?;
        let json = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(payload.trim_end_matches('='))
            .ok()?;
        #[derive(Deserialize)]
        struct Claims {
            sub: String,
        }
        serde_json::from_slice::<Claims>(&json).ok()?.sub.parse().ok()
    }
}

impl From<&Tokens> for SavedLogin {
    fn from(t: &Tokens) -> Self {
        SavedLogin {
            account_name: t.account_name.clone(),
            refresh_token: t.refresh_token.clone(),
            guard_data: t.guard_data.clone(),
        }
    }
}

fn entry() -> Result<keyring::Entry> {
    Ok(keyring::Entry::new(SERVICE, USER)?)
}

fn old_entry() -> Result<keyring::Entry> {
    Ok(keyring::Entry::new(OLD_SERVICE, USER)?)
}

pub fn save(login: &SavedLogin) -> Result<()> {
    entry()?.set_password(&serde_json::to_string(login)?)?;
    Ok(())
}

/// The saved login, or `None` if there is none.
pub fn load() -> Result<Option<SavedLogin>> {
    match entry()?.get_password() {
        Ok(json) => Ok(Some(serde_json::from_str(&json)?)),
        Err(keyring::Error::NoEntry) => migrate_old(),
        Err(e) => Err(e.into()),
    }
}

/// Moves a login saved under [`OLD_SERVICE`] to [`SERVICE`]. The old entry is
/// only deleted once the new one is written, so a failure loses nothing.
fn migrate_old() -> Result<Option<SavedLogin>> {
    let old = old_entry()?;
    let json = match old.get_password() {
        Ok(json) => json,
        Err(keyring::Error::NoEntry) => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let login: SavedLogin = serde_json::from_str(&json)?;
    if save(&login).is_ok() {
        let _ = old.delete_credential();
    }
    Ok(Some(login))
}

/// Forgets the saved login (log out), including one under the old name.
pub fn clear() -> Result<()> {
    for entry in [entry()?, old_entry()?] {
        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn login(token: &str) -> SavedLogin {
        SavedLogin {
            account_name: "a".into(),
            refresh_token: token.into(),
            guard_data: None,
        }
    }

    #[test]
    fn steamid_from_token() {
        use base64::Engine as _;
        let b64 = |s: &str| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(s);
        let token = format!(
            "{}.{}.sig",
            b64(r#"{"typ":"JWT"}"#),
            b64(r#"{"iss":"steam","sub":"76561197960287930","aud":["client"]}"#)
        );
        assert_eq!(login(&token).steamid(), Some(76561197960287930));
        assert_eq!(login("not a token").steamid(), None);
        assert_eq!(login(&format!("x.{}.y", b64(r#"{"sub":"abc"}"#))).steamid(), None);
    }

    #[test]
    fn debug_hides_tokens() {
        let tokens = Tokens {
            account_name: "player".into(),
            refresh_token: "refresh-secret".into(),
            access_token: "access-secret".into(),
            guard_data: Some("guard-secret".into()),
        };
        let saved = SavedLogin::from(&tokens);
        for shown in [format!("{tokens:?}"), format!("{saved:?}")] {
            assert!(shown.contains("player"), "{shown}");
            assert!(!shown.contains("secret"), "{shown}");
        }
    }
}
