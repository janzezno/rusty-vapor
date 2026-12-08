//! The `Authentication` service flow that trades a password or QR scan for tokens.

use std::time::Duration;

use steam_net::{Connection, SteamId};
use steam_proto::{
    CAuthenticationAllowedConfirmation, CAuthenticationBeginAuthSessionViaCredentialsRequest,
    CAuthenticationBeginAuthSessionViaCredentialsResponse, CAuthenticationBeginAuthSessionViaQrRequest,
    CAuthenticationBeginAuthSessionViaQrResponse, CAuthenticationDeviceDetails,
    CAuthenticationGetPasswordRsaPublicKeyRequest, CAuthenticationGetPasswordRsaPublicKeyResponse,
    CAuthenticationPollAuthSessionStatusRequest, CAuthenticationPollAuthSessionStatusResponse,
    CAuthenticationUpdateAuthSessionWithSteamGuardCodeRequest,
    CAuthenticationUpdateAuthSessionWithSteamGuardCodeResponse, EAuthSessionGuardType, EAuthTokenPlatformType,
    ESessionPersistence,
};

use crate::password::encrypt_password;
use crate::{Error, Result};

/// `EOSType` the client reports. -203 is generic Linux.
pub const OS_TYPE: i32 = if cfg!(target_os = "linux") {
    -203
} else if cfg!(target_os = "macos") {
    -102
} else {
    16 // Windows 10+
};

/// Which Steam Guard code the user typed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodeKind {
    /// Sent to the account's email address.
    Email,
    /// Shown by the Steam mobile app.
    Device,
}

/// One way Steam will accept to finish this login.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Confirmation {
    /// No extra step: tokens arrive on the next poll.
    None,
    /// Type the code emailed to the address hinted by `email_domain`.
    EmailCode { email_domain: String },
    /// Type the code from the mobile app.
    DeviceCode,
    /// Approve the login in the mobile app.
    DeviceConfirmation,
    /// Click the link in the email.
    EmailConfirmation,
    /// A kind this client does not know yet.
    Other(i32),
}

impl Confirmation {
    fn from_proto(c: &CAuthenticationAllowedConfirmation) -> Self {
        match c.confirmation_type() {
            EAuthSessionGuardType::KEAuthSessionGuardTypeNone => Confirmation::None,
            EAuthSessionGuardType::KEAuthSessionGuardTypeEmailCode => Confirmation::EmailCode {
                email_domain: c.associated_message().to_owned(),
            },
            EAuthSessionGuardType::KEAuthSessionGuardTypeDeviceCode => Confirmation::DeviceCode,
            EAuthSessionGuardType::KEAuthSessionGuardTypeDeviceConfirmation => Confirmation::DeviceConfirmation,
            EAuthSessionGuardType::KEAuthSessionGuardTypeEmailConfirmation => Confirmation::EmailConfirmation,
            other => Confirmation::Other(other as i32),
        }
    }

    fn accepts(&self, kind: CodeKind) -> bool {
        matches!(
            (self, kind),
            (Confirmation::EmailCode { .. }, CodeKind::Email) | (Confirmation::DeviceCode, CodeKind::Device)
        )
    }
}

/// What a finished login produces. Its `Debug` shows only the account name.
#[derive(Clone)]
pub struct Tokens {
    pub account_name: String,
    /// Long-lived (months). Used for `ClientLogon`; store it securely.
    pub refresh_token: String,
    /// Short-lived web API token.
    pub access_token: String,
    /// Remembers this machine for email Steam Guard. Pass it to the next
    /// [`AuthSession::with_credentials`] to skip the email code.
    pub guard_data: Option<String>,
}

impl std::fmt::Debug for Tokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tokens")
            .field("account_name", &self.account_name)
            .finish_non_exhaustive()
    }
}

/// A login in progress.
pub struct AuthSession {
    conn: Connection,
    client_id: u64,
    request_id: Vec<u8>,
    steamid: Option<SteamId>,
    interval: Duration,
    confirmations: Vec<Confirmation>,
    qr_url: Option<String>,
}

const POLL_METHOD: &str = "Authentication.PollAuthSessionStatus#1";

impl AuthSession {
    /// Starts a login with account name and password.
    ///
    /// `guard_data` is [`Tokens::guard_data`] from an earlier login, if any.
    pub async fn with_credentials(
        conn: &Connection,
        account_name: &str,
        password: &str,
        device_name: &str,
        guard_data: Option<&str>,
    ) -> Result<Self> {
        let key: CAuthenticationGetPasswordRsaPublicKeyResponse = conn
            .call_service(
                "Authentication.GetPasswordRSAPublicKey#1",
                &CAuthenticationGetPasswordRsaPublicKeyRequest {
                    account_name: Some(account_name.to_owned()),
                },
            )
            .await?;
        let encrypted_password = encrypt_password(key.publickey_mod(), key.publickey_exp(), password)?;

        let mut request = CAuthenticationBeginAuthSessionViaCredentialsRequest {
            device_friendly_name: Some(device_name.to_owned()),
            account_name: Some(account_name.to_owned()),
            encrypted_password: Some(encrypted_password),
            encryption_timestamp: Some(key.timestamp()),
            remember_login: Some(true),
            device_details: Some(device_details(device_name)),
            guard_data: guard_data.map(str::to_owned),
            ..Default::default()
        };
        request.set_platform_type(EAuthTokenPlatformType::KEAuthTokenPlatformTypeSteamClient);
        request.set_persistence(ESessionPersistence::KESessionPersistencePersistent);

        let response: CAuthenticationBeginAuthSessionViaCredentialsResponse = conn
            .call_service("Authentication.BeginAuthSessionViaCredentials#1", &request)
            .await?;
        tracing::debug!(confirmations = ?response.allowed_confirmations, "credentials accepted");

        Ok(AuthSession {
            conn: conn.clone(),
            client_id: response.client_id(),
            request_id: response.request_id().to_vec(),
            steamid: Some(SteamId(response.steamid())),
            interval: interval(response.interval()),
            confirmations: response
                .allowed_confirmations
                .iter()
                .map(Confirmation::from_proto)
                .collect(),
            qr_url: None,
        })
    }

    /// Starts a login by QR code. Show [`qr_url`](Self::qr_url) as a QR code
    /// and have the user scan it with the Steam mobile app.
    pub async fn with_qr(conn: &Connection, device_name: &str) -> Result<Self> {
        let mut request = CAuthenticationBeginAuthSessionViaQrRequest {
            device_friendly_name: Some(device_name.to_owned()),
            device_details: Some(device_details(device_name)),
            ..Default::default()
        };
        request.set_platform_type(EAuthTokenPlatformType::KEAuthTokenPlatformTypeSteamClient);

        let response: CAuthenticationBeginAuthSessionViaQrResponse = conn
            .call_service("Authentication.BeginAuthSessionViaQR#1", &request)
            .await?;

        Ok(AuthSession {
            conn: conn.clone(),
            client_id: response.client_id(),
            request_id: response.request_id().to_vec(),
            steamid: None,
            interval: interval(response.interval()),
            confirmations: response
                .allowed_confirmations
                .iter()
                .map(Confirmation::from_proto)
                .collect(),
            qr_url: Some(response.challenge_url().to_owned()),
        })
    }

    /// The ways Steam will accept to finish this login.
    pub fn confirmations(&self) -> &[Confirmation] {
        &self.confirmations
    }

    /// For QR logins: the URL to encode. It can change after a [`poll`](Self::poll).
    pub fn qr_url(&self) -> Option<&str> {
        self.qr_url.as_deref()
    }

    /// How long to wait between polls.
    pub fn poll_interval(&self) -> Duration {
        self.interval
    }

    /// Sends a Steam Guard code the user typed.
    pub async fn submit_code(&self, code: &str, kind: CodeKind) -> Result<()> {
        if !self.confirmations.iter().any(|c| c.accepts(kind)) {
            return Err(Error::CodeNotOffered(kind));
        }
        let mut request = CAuthenticationUpdateAuthSessionWithSteamGuardCodeRequest {
            client_id: Some(self.client_id),
            steamid: self.steamid.map(|s| s.0),
            code: Some(code.trim().to_owned()),
            ..Default::default()
        };
        request.set_code_type(match kind {
            CodeKind::Email => EAuthSessionGuardType::KEAuthSessionGuardTypeEmailCode,
            CodeKind::Device => EAuthSessionGuardType::KEAuthSessionGuardTypeDeviceCode,
        });
        let _: CAuthenticationUpdateAuthSessionWithSteamGuardCodeResponse = self
            .conn
            .call_service("Authentication.UpdateAuthSessionWithSteamGuardCode#1", &request)
            .await?;
        Ok(())
    }

    /// Asks Steam once whether the login is finished.
    ///
    /// Returns `None` while it is still waiting for the user. A wrong code or
    /// an expired session comes back as an error.
    pub async fn poll(&mut self) -> Result<Option<Tokens>> {
        let response: CAuthenticationPollAuthSessionStatusResponse = self
            .conn
            .call_service(
                POLL_METHOD,
                &CAuthenticationPollAuthSessionStatusRequest {
                    client_id: Some(self.client_id),
                    request_id: Some(self.request_id.clone()),
                    ..Default::default()
                },
            )
            .await?;

        if let Some(id) = response.new_client_id {
            self.client_id = id;
        }
        if let Some(url) = response.new_challenge_url.as_ref().filter(|u| !u.is_empty()) {
            self.qr_url = Some(url.clone());
        }
        let Some(refresh_token) = response.refresh_token.clone().filter(|t| !t.is_empty()) else {
            return Ok(None);
        };
        Ok(Some(Tokens {
            account_name: response.account_name().to_owned(),
            refresh_token,
            access_token: response.access_token().to_owned(),
            guard_data: response.new_guard_data.filter(|g| !g.is_empty()),
        }))
    }

    /// Polls at the interval Steam asked for until the login finishes.
    pub async fn wait_for_tokens(&mut self) -> Result<Tokens> {
        loop {
            if let Some(tokens) = self.poll().await? {
                return Ok(tokens);
            }
            tokio::time::sleep(self.interval).await;
        }
    }
}

fn device_details(device_name: &str) -> CAuthenticationDeviceDetails {
    let mut details = CAuthenticationDeviceDetails {
        device_friendly_name: Some(device_name.to_owned()),
        os_type: Some(OS_TYPE),
        gaming_device_type: Some(1), // standard PC
        ..Default::default()
    };
    details.set_platform_type(EAuthTokenPlatformType::KEAuthTokenPlatformTypeSteamClient);
    details
}

fn interval(seconds: f32) -> Duration {
    Duration::from_secs_f32(if seconds > 0.0 { seconds } else { 5.0 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_confirmations() {
        let mut email = CAuthenticationAllowedConfirmation {
            associated_message: Some("example.com".into()),
            ..Default::default()
        };
        email.set_confirmation_type(EAuthSessionGuardType::KEAuthSessionGuardTypeEmailCode);
        let c = Confirmation::from_proto(&email);
        assert_eq!(
            c,
            Confirmation::EmailCode {
                email_domain: "example.com".into()
            }
        );
        assert!(c.accepts(CodeKind::Email));
        assert!(!c.accepts(CodeKind::Device));
    }
}
