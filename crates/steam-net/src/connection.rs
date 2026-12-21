//! One WebSocket connection to a CM server.
//!
//! Two background tasks run per connection:
//! - the **writer** takes encoded packets from a channel and sends them;
//! - the **reader** decodes incoming frames, expands `Multi` bundles and routes
//!   each packet: to the request waiting for its job id, else to a one-shot
//!   waiter for that `EMsg`, else to the [`Event`] channel.
//!
//! Both tasks only hold weak references to the shared state, so dropping the
//! last [`Connection`] handle closes the socket.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use steam_proto::{
    CMsgClientHeartBeat, CMsgClientHello, CMsgClientLogon, CMsgClientLogonResponse, CMsgMulti, CMsgProtoBufHeader, EMsg,
};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message as WsMessage;

use crate::cm::CmServer;
use crate::packet::{Packet, expand_multi};
use crate::{Error, Result, SteamId};

/// Protocol version the client reports in `ClientHello` and `ClientLogon`.
pub const PROTOCOL_VERSION: u32 = 65580;

/// How long a request waits for its response.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

use crate::eresult::OK as ERESULT_OK;

/// Something the CM sent that no request was waiting for.
#[derive(Debug, Clone)]
pub enum Event {
    /// Boxed: a packet header is much larger than the other variants.
    Packet(Box<Packet>),
    /// The socket closed. No more events follow.
    Disconnected,
}

/// Handle to a CM connection. Cheap to clone.
#[derive(Clone)]
pub struct Connection {
    inner: Arc<Inner>,
}

struct Inner {
    outgoing: mpsc::UnboundedSender<WsMessage>,
    events: mpsc::UnboundedSender<Event>,
    /// Open requests by job id. A request can get several replies (e.g. PICS).
    jobs: Mutex<HashMap<u64, mpsc::UnboundedSender<Packet>>>,
    waiters: Mutex<Vec<(EMsg, oneshot::Sender<Packet>)>>,
    session: Mutex<Session>,
    next_job: AtomicU64,
    heartbeat: Mutex<Option<JoinHandle<()>>>,
}

#[derive(Default, Clone, Copy)]
struct Session {
    steamid: SteamId,
    client_sessionid: i32,
    logged_on: bool,
}

impl Drop for Inner {
    fn drop(&mut self) {
        if let Some(task) = self.heartbeat.get_mut().unwrap().take() {
            task.abort();
        }
    }
}

impl Connection {
    /// Opens a WebSocket to `server` and sends `ClientHello`.
    ///
    /// Returns the handle and the receiver for unsolicited [`Event`]s.
    pub async fn connect(server: &CmServer) -> Result<(Connection, mpsc::UnboundedReceiver<Event>)> {
        let url = server.websocket_url();
        tracing::info!(%url, "connecting to CM");
        let (ws, _) = tokio_tungstenite::connect_async(url.as_str()).await?;
        let (mut sink, mut stream) = ws.split();

        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<WsMessage>();
        let (event_tx, event_rx) = mpsc::unbounded_channel();
        let inner = Arc::new(Inner {
            outgoing: out_tx,
            events: event_tx.clone(),
            jobs: Mutex::default(),
            waiters: Mutex::default(),
            session: Mutex::default(),
            next_job: AtomicU64::new(1),
            heartbeat: Mutex::default(),
        });

        tokio::spawn(async move {
            while let Some(msg) = out_rx.recv().await {
                let closing = matches!(msg, WsMessage::Close(_));
                if let Err(err) = sink.send(msg).await {
                    tracing::warn!(%err, "CM write failed");
                    break;
                }
                if closing {
                    break;
                }
            }
            let _ = sink.close().await;
        });

        let weak = Arc::downgrade(&inner);
        tokio::spawn(async move {
            while let Some(frame) = stream.next().await {
                let Some(inner) = weak.upgrade() else { break };
                match frame {
                    Ok(WsMessage::Binary(data)) => match Packet::decode(data) {
                        Ok(packet) => inner.route(packet),
                        Err(err) => tracing::warn!(%err, "dropping undecodable packet"),
                    },
                    Ok(WsMessage::Close(frame)) => {
                        tracing::info!(?frame, "CM closed the connection");
                        break;
                    }
                    Ok(_) => {}
                    Err(err) => {
                        tracing::warn!(%err, "CM read failed");
                        break;
                    }
                }
            }
            if let Some(inner) = weak.upgrade() {
                inner.shut_down();
            }
            let _ = event_tx.send(Event::Disconnected);
        });

        let conn = Connection { inner };
        conn.send(
            EMsg::ClientHello,
            &CMsgClientHello {
                protocol_version: Some(PROTOCOL_VERSION),
            },
        )?;
        Ok((conn, event_rx))
    }

    /// The SteamID of the session: assigned by Steam after [`logon`](Self::logon).
    pub fn steamid(&self) -> SteamId {
        self.inner.session.lock().unwrap().steamid
    }

    /// Sends a message without waiting for anything back.
    pub fn send(&self, emsg: EMsg, body: &impl prost::Message) -> Result<()> {
        let header = self.inner.base_header();
        self.inner.send_packet(Packet::new(emsg, header, body))
    }

    /// Sends a message with a job id of its own, without waiting for a reply.
    /// Steam answers some messages only when they carry one, but the answer
    /// can't be matched to the request, so it arrives as an [`Event`].
    ///
    /// # Errors
    /// [`Error::Closed`] if the connection is gone.
    pub fn send_job(&self, emsg: EMsg, body: &impl prost::Message) -> Result<()> {
        let mut header = self.inner.base_header();
        header.jobid_source = Some(self.inner.next_job.fetch_add(1, Ordering::Relaxed));
        self.inner.send_packet(Packet::new(emsg, header, body))
    }

    /// Sends a request and waits for the reply that targets its job id.
    pub async fn call(&self, emsg: EMsg, body: &impl prost::Message) -> Result<Packet> {
        self.call_with_header(emsg, self.inner.base_header(), body).await
    }

    /// Sends a request about `appid` and waits for the reply, as [`call`](Self::call)
    /// does. The header names the app (`routing_appid`), which Steam needs to
    /// route some requests, such as leaderboard ones, to the server that
    /// answers them.
    pub async fn call_for_app(&self, emsg: EMsg, appid: u32, body: &impl prost::Message) -> Result<Packet> {
        let mut header = self.inner.base_header();
        header.routing_appid = Some(appid);
        self.call_with_header(emsg, header, body).await
    }

    /// Sends a request that Steam answers in several parts, and collects the
    /// replies until `is_last` returns `true` for one of them.
    pub async fn call_many(
        &self,
        emsg: EMsg,
        body: &impl prost::Message,
        is_last: impl FnMut(&Packet) -> bool,
    ) -> Result<Vec<Packet>> {
        self.call_parts(emsg, self.inner.base_header(), body, is_last).await
    }

    /// Calls a unified service method, e.g. `"Authentication.GetPasswordRSAPublicKey#1"`.
    ///
    /// Uses the non-authenticated variant until the connection is logged on.
    pub async fn call_service<Resp>(&self, method: &str, request: &impl prost::Message) -> Result<Resp>
    where
        Resp: prost::Message + Default,
    {
        let emsg = if self.inner.session.lock().unwrap().logged_on {
            EMsg::ServiceMethodCallFromClient
        } else {
            EMsg::ServiceMethodCallFromClientNonAuthed
        };
        let mut header = self.inner.base_header();
        header.target_job_name = Some(method.to_owned());

        let reply = self.call_with_header(emsg, header, request).await?;
        check_eresult(&reply.header)?;
        reply.decode_body()
    }

    /// Sends a unified service notification, e.g. `"FriendMessages.AckMessage#1"`:
    /// a method Steam doesn't answer.
    pub fn notify_service(&self, method: &str, body: &impl prost::Message) -> Result<()> {
        let mut header = self.inner.base_header();
        header.target_job_name = Some(method.to_owned());
        self.inner
            .send_packet(Packet::new(EMsg::ServiceMethodCallFromClient, header, body))
    }

    /// Logs on with `body`, carrying `steamid` in the header
    /// ([`SteamId::ANONYMOUS`] or [`SteamId::INDIVIDUAL_UNKNOWN`]).
    ///
    /// On success, stores the session Steam assigns and starts heartbeats.
    pub async fn logon(&self, steamid: SteamId, body: &CMsgClientLogon) -> Result<CMsgClientLogonResponse> {
        self.inner.session.lock().unwrap().steamid = steamid;
        let reply = self.inner.wait_for(EMsg::ClientLogOnResponse);
        self.send(EMsg::ClientLogon, body)?;

        let packet = with_timeout(reply).await?;
        let response: CMsgClientLogonResponse = packet.decode_body()?;
        if response.eresult() != ERESULT_OK {
            return Err(Error::EResult {
                eresult: response.eresult(),
                message: None,
            });
        }

        {
            let mut session = self.inner.session.lock().unwrap();
            session.steamid = SteamId(packet.header.steamid());
            session.client_sessionid = packet.header.client_sessionid();
            session.logged_on = true;
        }
        let seconds = match response.heartbeat_seconds() {
            s if s > 0 => s,
            _ => response.legacy_out_of_game_heartbeat_seconds().max(9),
        };
        self.start_heartbeat(Duration::from_secs(seconds as u64));
        tracing::info!(steamid = %self.steamid(), heartbeat_s = seconds, "logged on");
        Ok(response)
    }

    /// Closes the socket. Pending requests fail with [`Error::Closed`].
    pub fn disconnect(&self) {
        let _ = self.inner.outgoing.send(WsMessage::Close(None));
    }

    async fn call_with_header(
        &self,
        emsg: EMsg,
        header: CMsgProtoBufHeader,
        body: &impl prost::Message,
    ) -> Result<Packet> {
        let mut parts = self.call_parts(emsg, header, body, |_| true).await?;
        Ok(parts.remove(0))
    }

    async fn call_parts(
        &self,
        emsg: EMsg,
        mut header: CMsgProtoBufHeader,
        body: &impl prost::Message,
        mut is_last: impl FnMut(&Packet) -> bool,
    ) -> Result<Vec<Packet>> {
        let job = self.inner.next_job.fetch_add(1, Ordering::Relaxed);
        header.jobid_source = Some(job);
        let (tx, mut rx) = mpsc::unbounded_channel();
        self.inner.jobs.lock().unwrap().insert(job, tx);

        let result = async {
            self.inner.send_packet(Packet::new(emsg, header, body))?;
            let mut parts = Vec::new();
            loop {
                // The timeout applies to each part, so long multi-part replies are fine.
                let packet = match tokio::time::timeout(REQUEST_TIMEOUT, rx.recv()).await {
                    Ok(Some(packet)) => packet,
                    Ok(None) => return Err(Error::Closed),
                    Err(_) => return Err(Error::Timeout),
                };
                let last = is_last(&packet);
                parts.push(packet);
                if last {
                    return Ok(parts);
                }
            }
        }
        .await;
        self.inner.jobs.lock().unwrap().remove(&job);
        result
    }

    fn start_heartbeat(&self, every: Duration) {
        let weak: Weak<Inner> = Arc::downgrade(&self.inner);
        let task = tokio::spawn(async move {
            let mut ticker = tokio::time::interval(every);
            ticker.tick().await; // the first tick fires immediately
            loop {
                ticker.tick().await;
                let Some(inner) = weak.upgrade() else { break };
                let packet = Packet::new(
                    EMsg::ClientHeartBeat,
                    inner.base_header(),
                    &CMsgClientHeartBeat::default(),
                );
                if inner.send_packet(packet).is_err() {
                    break;
                }
                tracing::trace!("heartbeat sent");
            }
        });
        if let Some(old) = self.inner.heartbeat.lock().unwrap().replace(task) {
            old.abort();
        }
    }
}

impl Inner {
    fn base_header(&self) -> CMsgProtoBufHeader {
        let session = *self.session.lock().unwrap();
        CMsgProtoBufHeader {
            steamid: Some(session.steamid.0),
            client_sessionid: Some(session.client_sessionid),
            ..Default::default()
        }
    }

    fn send_packet(&self, packet: Packet) -> Result<()> {
        tracing::trace!(emsg = ?packet.emsg, "send");
        self.outgoing
            .send(WsMessage::Binary(packet.encode().into()))
            .map_err(|_| Error::Closed)
    }

    fn wait_for(&self, emsg: EMsg) -> oneshot::Receiver<Packet> {
        let (tx, rx) = oneshot::channel();
        self.waiters.lock().unwrap().push((emsg, tx));
        rx
    }

    fn route(&self, packet: Packet) {
        if packet.emsg == EMsg::Multi {
            match packet.decode_body::<CMsgMulti>().and_then(|m| expand_multi(&m)) {
                Ok(packets) => packets.into_iter().for_each(|p| self.route(p)),
                Err(err) => tracing::warn!(%err, "dropping bad Multi"),
            }
            return;
        }
        tracing::trace!(emsg = ?packet.emsg, job = packet.header.jobid_target(), "recv");

        let target = packet.header.jobid_target();
        let job = (target != u64::MAX)
            .then(|| self.jobs.lock().unwrap().get(&target).cloned())
            .flatten();
        if let Some(tx) = job {
            let _ = tx.send(packet);
            return;
        }

        let waiter = {
            let mut waiters = self.waiters.lock().unwrap();
            waiters.retain(|(_, tx)| !tx.is_closed());
            waiters
                .iter()
                .position(|(emsg, _)| *emsg == packet.emsg)
                .map(|i| waiters.swap_remove(i).1)
        };
        match waiter {
            Some(tx) => {
                let _ = tx.send(packet);
            }
            None => {
                let _ = self.events.send(Event::Packet(Box::new(packet)));
            }
        }
    }

    /// Fails every pending request and stops heartbeats.
    fn shut_down(&self) {
        self.jobs.lock().unwrap().clear();
        self.waiters.lock().unwrap().clear();
        self.session.lock().unwrap().logged_on = false;
        if let Some(task) = self.heartbeat.lock().unwrap().take() {
            task.abort();
        }
    }
}

async fn with_timeout(rx: oneshot::Receiver<Packet>) -> Result<Packet> {
    match tokio::time::timeout(REQUEST_TIMEOUT, rx).await {
        Ok(Ok(packet)) => Ok(packet),
        Ok(Err(_)) => Err(Error::Closed),
        Err(_) => Err(Error::Timeout),
    }
}

fn check_eresult(header: &CMsgProtoBufHeader) -> Result<()> {
    match header.eresult() {
        ERESULT_OK => Ok(()),
        eresult => Err(Error::EResult {
            eresult,
            message: header.error_message.clone().filter(|m| !m.is_empty()),
        }),
    }
}
