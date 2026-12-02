use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use fastdesk_protocol::SignalingMessage;
use futures_util::{SinkExt, StreamExt};
use tokio::net::TcpListener;
use tokio::net::TcpStream;
use tokio::sync::{mpsc, Mutex};
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{accept_hdr_async, connect_async, MaybeTlsStream, WebSocketStream};

use crate::NetworkError;

const MAX_RECONNECT_ATTEMPTS: u32 = 3;

/// Appends `?room=<room_id>&role=<role>` (or `&...` if query exists) cleanly to a signaling base URL.
pub fn build_room_ws_url(base_url: &str, room_id: &str, role: &str) -> String {
    let sep = if base_url.contains('?') { '&' } else { '?' };
    format!("{base_url}{sep}room={room_id}&role={role}")
}

/// Lightweight local WebSocket room relay mirroring the Cloudflare Durable Object contract
/// for zero-dependency loopback/LAN WebRTC tests without external Worker dependencies.
pub struct LocalSignalingServer {
    local_addr: SocketAddr,
    task: tokio::task::JoinHandle<()>,
}

impl LocalSignalingServer {
    pub async fn bind(addr: SocketAddr) -> Result<Self, NetworkError> {
        let listener = TcpListener::bind(addr).await?;
        let local_addr = listener.local_addr()?;

        let rooms: Arc<Mutex<HashMap<String, RoomPeers>>> = Arc::new(Mutex::new(HashMap::new()));
        let task = tokio::spawn(async move {
            while let Ok((stream, _peer)) = listener.accept().await {
                let rooms_conn = Arc::clone(&rooms);
                tokio::spawn(async move {
                    let _ = handle_local_ws_conn(stream, rooms_conn).await;
                });
            }
        });

        Ok(Self { local_addr, task })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn ws_base_url(&self) -> String {
        format!("ws://{}/ws", self.local_addr)
    }
}

impl Drop for LocalSignalingServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[derive(Default)]
struct RoomPeers {
    host_tx: Option<mpsc::UnboundedSender<String>>,
    client_tx: Option<mpsc::UnboundedSender<String>>,
    probe_txs: Vec<mpsc::UnboundedSender<String>>,
}

fn parse_room_role(query: Option<&str>) -> (String, String) {
    let mut room = "default".to_string();
    let mut role = "client".to_string();
    if let Some(q) = query {
        for pair in q.split('&') {
            if let Some((k, v)) = pair.split_once('=') {
                if k == "room" && !v.trim().is_empty() {
                    room = v.trim().to_string();
                } else if k == "role"
                    && (v.trim() == "host" || v.trim() == "client" || v.trim() == "probe")
                {
                    role = v.trim().to_string();
                }
            }
        }
    }
    (room, role)
}

#[allow(clippy::result_large_err)]
async fn handle_local_ws_conn(
    stream: TcpStream,
    rooms: Arc<Mutex<HashMap<String, RoomPeers>>>,
) -> Result<(), NetworkError> {
    let mut parsed_room = String::from("default");
    let mut parsed_role = String::from("client");

    let ws = accept_hdr_async(
        stream,
        |req: &Request, resp: Response| -> Result<Response, ErrorResponse> {
            let (r, rl) = parse_room_role(req.uri().query());
            parsed_room = r;
            parsed_role = rl;
            Ok(resp)
        },
    )
    .await
    .map_err(|e| NetworkError::Signaling(format!("local WS handshake failed: {e}")))?;

    let (mut sink, mut source) = ws.split();
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();

    {
        let mut guard = rooms.lock().await;
        let entry = guard.entry(parsed_room.clone()).or_default();
        if parsed_role == "host" {
            entry.host_tx = Some(tx);
        } else if parsed_role == "probe" {
            entry.probe_txs.push(tx);
        } else {
            entry.client_tx = Some(tx);
        }
    }

    let send_task = tokio::spawn(async move {
        while let Some(text) = rx.recv().await {
            if sink.send(Message::Text(text.into())).await.is_err() {
                break;
            }
        }
    });

    while let Some(msg_res) = source.next().await {
        match msg_res {
            Ok(Message::Text(text)) => {
                let text_str = text.to_string();
                let guard = rooms.lock().await;
                if let Some(room) = guard.get(&parsed_room) {
                    if parsed_role == "host" {
                        if text_str.contains("fastdesk-pong:") {
                            for p_tx in &room.probe_txs {
                                let _ = p_tx.send(text_str.clone());
                            }
                        }
                        if let Some(c_tx) = &room.client_tx {
                            let _ = c_tx.send(text_str);
                        }
                    } else if let Some(h_tx) = &room.host_tx {
                        let _ = h_tx.send(text_str);
                    }
                }
            }
            Ok(Message::Close(_)) => break,
            Ok(_) => {}
            Err(_) => break,
        }
    }

    send_task.abort();
    {
        let mut guard = rooms.lock().await;
        if let Some(entry) = guard.get_mut(&parsed_room) {
            if parsed_role == "host" {
                entry.host_tx = None;
            } else {
                entry.client_tx = None;
            }
            if entry.host_tx.is_none() && entry.client_tx.is_none() {
                guard.remove(&parsed_room);
            }
        }
    }
    Ok(())
}

/// WebSocket signaling client using `tokio-tungstenite` with `rustls` (`webpki-roots`).
pub struct SignalingClient {
    ws_url: String,
    stream: WebSocketStream<MaybeTlsStream<TcpStream>>,
}

impl SignalingClient {
    /// Connects to the signaling WebSocket URL with bounded retry backoff.
    pub async fn connect(ws_url: &str) -> Result<Self, NetworkError> {
        let mut last_err = None;
        for attempt in 0..MAX_RECONNECT_ATTEMPTS {
            match connect_async(ws_url).await {
                Ok((stream, _resp)) => {
                    tracing::info!(
                        session_id = "signaling",
                        event = "signaling_connected",
                        attempt,
                        "Connected to signaling WebSocket"
                    );
                    return Ok(Self {
                        ws_url: ws_url.to_string(),
                        stream,
                    });
                }
                Err(err) => {
                    tracing::warn!(
                        session_id = "signaling",
                        event = "signaling_connect_retry",
                        attempt,
                        error = %err,
                        "Signaling WebSocket connect failed; retrying"
                    );
                    last_err = Some(err);
                    if attempt + 1 < MAX_RECONNECT_ATTEMPTS {
                        tokio::time::sleep(Duration::from_millis(300 * u64::from(attempt + 1)))
                            .await;
                    }
                }
            }
        }

        Err(NetworkError::Signaling(
            last_err
                .map(|e| e.to_string())
                .unwrap_or_else(|| "signaling connect failed".into()),
        ))
    }

    /// Reconnects to the same signaling URL using bounded retries.
    pub async fn reconnect(&mut self) -> Result<(), NetworkError> {
        let fresh = Self::connect(&self.ws_url).await?;
        self.stream = fresh.stream;
        Ok(())
    }

    /// Sends a `SignalingMessage` as JSON text over WebSocket.
    pub async fn send(&mut self, msg: &SignalingMessage) -> Result<(), NetworkError> {
        let text = serde_json::to_string(msg)
            .map_err(|e| NetworkError::Signaling(format!("serialize signaling failed: {e}")))?;
        self.stream
            .send(Message::Text(text.into()))
            .await
            .map_err(|e| NetworkError::Signaling(e.to_string()))
    }

    /// Receives the next `SignalingMessage`, returning `Ok(None)` on clean close.
    pub async fn recv(&mut self) -> Result<Option<SignalingMessage>, NetworkError> {
        while let Some(item) = self.stream.next().await {
            match item {
                Ok(Message::Text(text)) => {
                    let parsed: SignalingMessage = serde_json::from_str(text.as_str())
                        .map_err(|e| NetworkError::Signaling(format!("invalid JSON: {e}")))?;
                    return Ok(Some(parsed));
                }
                Ok(Message::Close(_)) => return Ok(None),
                Ok(_) => continue,
                Err(err) => return Err(NetworkError::Signaling(err.to_string())),
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn probe_role_does_not_disconnect_active_client() {
        let srv = LocalSignalingServer::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
            .await
            .expect("bind");
        let base = srv.ws_base_url();

        let mut host = SignalingClient::connect(&build_room_ws_url(&base, "room-1", "host"))
            .await
            .expect("host connect");
        let mut client = SignalingClient::connect(&build_room_ws_url(&base, "room-1", "client"))
            .await
            .expect("client connect");
        let mut probe = SignalingClient::connect(&build_room_ws_url(&base, "room-1", "probe"))
            .await
            .expect("probe connect");

        probe
            .send(&SignalingMessage::IceCandidate {
                candidate: "fastdesk-probe:abc".into(),
                sdp_mid: None,
                sdp_mline_index: None,
            })
            .await
            .expect("probe send");

        let recv_probe = host.recv().await.expect("host recv").expect("msg");
        assert!(matches!(
            recv_probe,
            SignalingMessage::IceCandidate { ref candidate, .. } if candidate == "fastdesk-probe:abc"
        ));

        host.send(&SignalingMessage::IceCandidate {
            candidate: "fastdesk-pong:abc:sig:Host".into(),
            sdp_mid: None,
            sdp_mline_index: None,
        })
        .await
        .expect("host pong");

        let recv_pong = probe.recv().await.expect("probe recv").expect("msg");
        assert!(matches!(
            recv_pong,
            SignalingMessage::IceCandidate { ref candidate, .. } if candidate.starts_with("fastdesk-pong:")
        ));

        // Active client remains connected after probe completes!
        client
            .send(&SignalingMessage::IceCandidate {
                candidate: "cand-after-probe".into(),
                sdp_mid: Some("0".into()),
                sdp_mline_index: Some(0),
            })
            .await
            .expect("client still alive");
        let recv_cand = host.recv().await.expect("host recv cand").expect("msg");
        assert!(matches!(
            recv_cand,
            SignalingMessage::IceCandidate { ref candidate, .. } if candidate == "cand-after-probe"
        ));
    }
}
