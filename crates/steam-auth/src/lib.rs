//! Steam account login.
//!
//! The flow, all over a [`steam_net::Connection`] that is not logged on yet:
//!
//! 1. Start an [`AuthSession`] with a password ([`AuthSession::with_credentials`])
//!    or a QR code ([`AuthSession::with_qr`]).
//! 2. If the session asks for a Steam Guard code, pass it to [`AuthSession::submit_code`].
//!    Phone or email confirmations need no input: the user approves elsewhere.
//! 3. [`AuthSession::poll`] until Steam hands out [`Tokens`].
//! 4. [`logon`] with the refresh token, and keep it with [`store`] so the next
//!    start skips steps 1–3.

mod error;
mod logon;
mod password;
mod session;
pub mod store;

pub use error::{Error, Result};
pub use logon::{logon, logon_message};
pub use session::{AuthSession, CodeKind, Confirmation, OS_TYPE, Tokens};
