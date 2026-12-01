use std::time::Duration;

use fastdesk_protocol::SignalingMessage;
use futures_util::{SinkExt, StreamExt};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};

use crate::NetworkError;

const MAX_RECONNECT_ATTEMPTS: u32 = 3;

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
