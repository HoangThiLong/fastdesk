use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use fastdesk_core::{
    default_receive_dir, format_bytes_human, sanitize_file_name, FileReceiverSession,
    FileSenderSession, FILE_CHUNK_SIZE, LAN_FILE_CHUNK_SIZE, MAX_TRANSFER_FILE_BYTES,
};
use fastdesk_protocol::WireMessage;
use parking_lot::Mutex;

/// UI state update emitted by [`FileTransferPeer`] whenever transfer state advances.
#[derive(Debug, Clone)]
pub struct FileTransferUiUpdate {
    pub visible: bool,
    pub active: bool,
    pub awaiting_confirm: bool,
    pub progress: f32,
    pub label: String,
}

impl FileTransferUiUpdate {
    pub fn hidden() -> Self {
        Self {
            visible: false,
            active: false,
            awaiting_confirm: false,
            progress: 0.0,
            label: String::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct PendingFileOffer {
    pub transfer_id: u64,
    pub file_name: String,
    pub file_size: u64,
    pub sha256_hex: String,
}

static NEXT_TRANSFER_ID: AtomicU64 = AtomicU64::new(1);

/// Coordinates one concurrent outbound and one inbound chunked file transfer over reliable `WireMessage`s.
pub struct FileTransferPeer {
    receive_dir: PathBuf,
    chunk_size: usize,
    sender: Option<FileSenderSession>,
    receiver: Option<FileReceiverSession>,
    pending_offer: Option<PendingFileOffer>,
}

impl Default for FileTransferPeer {
    fn default() -> Self {
        Self::new(default_receive_dir())
    }
}

impl FileTransferPeer {
    pub fn new(receive_dir: PathBuf) -> Self {
        Self {
            receive_dir,
            chunk_size: FILE_CHUNK_SIZE,
            sender: None,
            receiver: None,
            pending_offer: None,
        }
    }

    /// Creates a file peer capped at `1024` byte chunks so LAN UDP datagrams fit cleanly within `1456 B`.
    pub fn new_lan(receive_dir: PathBuf) -> Self {
        Self {
            receive_dir,
            chunk_size: LAN_FILE_CHUNK_SIZE,
            sender: None,
            receiver: None,
            pending_offer: None,
        }
    }

    pub fn set_receive_dir(&mut self, dir: PathBuf) {
        if !dir.as_os_str().is_empty() {
            self.receive_dir = dir;
        }
    }

    pub fn receive_dir(&self) -> &Path {
        &self.receive_dir
    }

    pub fn is_sending(&self) -> bool {
        self.sender.is_some()
    }

    pub fn has_pending_offer(&self) -> bool {
        self.pending_offer.is_some()
    }

    /// Starts sending `path` and returns `[WireMessage::FileOffer]` + initial progress banner.
    pub fn start_send(
        &mut self,
        path: &Path,
    ) -> Result<(Vec<WireMessage>, FileTransferUiUpdate), String> {
        if self.sender.is_some() {
            return Err("Đang có một phiên gửi file khác chưa hoàn tất".into());
        }
        let transfer_id = NEXT_TRANSFER_ID.fetch_add(1, Ordering::Relaxed);
        let session = FileSenderSession::open_with_chunk_size(transfer_id, path, self.chunk_size)?;
        let ui = FileTransferUiUpdate {
            visible: true,
            active: true,
            awaiting_confirm: false,
            progress: 0.0,
            label: format!(
                "Đang chờ xác nhận nhận file: {} ({})",
                session.file_name,
                format_bytes_human(session.file_size)
            ),
        };
        let offer = WireMessage::FileOffer {
            transfer_id: session.transfer_id,
            file_name: session.file_name.clone(),
            file_size: session.file_size,
            sha256_hex: session.sha256_hex.clone(),
        };
        self.sender = Some(session);
        Ok((vec![offer], ui))
    }

    /// Approves or declines a pending incoming `FileOffer`. Disk `.part` is ONLY created after approval.
    pub fn respond_pending_offer(
        &mut self,
        accepted: bool,
    ) -> (Vec<WireMessage>, FileTransferUiUpdate) {
        let Some(offer) = self.pending_offer.take() else {
            return (Vec::new(), FileTransferUiUpdate::hidden());
        };
        if !accepted {
            return (
                vec![WireMessage::FileAccept {
                    transfer_id: offer.transfer_id,
                    accepted: false,
                    reason: Some("Người nhận đã từ chối nhận file".into()),
                }],
                FileTransferUiUpdate::hidden(),
            );
        }
        match FileReceiverSession::begin(
            offer.transfer_id,
            &offer.file_name,
            offer.file_size,
            offer.sha256_hex,
            self.receive_dir.clone(),
        ) {
            Ok(rx) => {
                let ui = FileTransferUiUpdate {
                    visible: true,
                    active: true,
                    awaiting_confirm: false,
                    progress: 0.0,
                    label: format!(
                        "Đang nhận: {} (0 / {})",
                        rx.file_name,
                        format_bytes_human(rx.expected_size)
                    ),
                };
                self.receiver = Some(rx);
                (
                    vec![WireMessage::FileAccept {
                        transfer_id: offer.transfer_id,
                        accepted: true,
                        reason: None,
                    }],
                    ui,
                )
            }
            Err(err) => (
                vec![WireMessage::FileAccept {
                    transfer_id: offer.transfer_id,
                    accepted: false,
                    reason: Some(err.clone()),
                }],
                FileTransferUiUpdate {
                    visible: true,
                    active: false,
                    awaiting_confirm: false,
                    progress: 0.0,
                    label: format!("Không thể nhận file: {err}"),
                },
            ),
        }
    }

    /// Cancels any active outbound/inbound/pending transfer and produces `FileCancel`/`FileAccept` messages.
    pub fn cancel_active(&mut self) -> (Vec<WireMessage>, FileTransferUiUpdate) {
        let mut outbound = Vec::new();
        if let Some(offer) = self.pending_offer.take() {
            outbound.push(WireMessage::FileAccept {
                transfer_id: offer.transfer_id,
                accepted: false,
                reason: Some("Người nhận đã hủy".into()),
            });
        }
        if let Some(s) = self.sender.take() {
            outbound.push(WireMessage::FileCancel {
                transfer_id: s.transfer_id,
                reason: "Người dùng đã hủy gửi file".into(),
            });
        }
        if let Some(r) = self.receiver.take() {
            outbound.push(WireMessage::FileCancel {
                transfer_id: r.transfer_id,
                reason: "Người dùng đã hủy nhận file".into(),
            });
        }
        (outbound, FileTransferUiUpdate::hidden())
    }

    fn drain_sender_messages(
        session: &mut FileSenderSession,
    ) -> Result<(Vec<WireMessage>, FileTransferUiUpdate), String> {
        let mut msgs = Vec::new();
        for (offset, data) in session.next_chunks()? {
            msgs.push(WireMessage::FileChunk {
                transfer_id: session.transfer_id,
                offset,
                data,
            });
        }
        if session.should_send_complete() {
            session.mark_complete_sent();
            msgs.push(WireMessage::FileComplete {
                transfer_id: session.transfer_id,
                sha256_hex: session.sha256_hex.clone(),
            });
        }
        let ratio = session.progress_ratio();
        let pct = (ratio * 100.0).round() as u32;
        let sent_or_acked = session.acked_offset.max(session.sent_offset);
        let ui = FileTransferUiUpdate {
            visible: true,
            active: !session.finished,
            awaiting_confirm: false,
            progress: ratio,
            label: if session.finished {
                format!(
                    "Đã gửi xong: {} ({})",
                    session.file_name,
                    format_bytes_human(session.file_size)
                )
            } else {
                format!(
                    "Đang gửi: {} ({}% · {} / {})",
                    session.file_name,
                    pct,
                    format_bytes_human(sent_or_acked),
                    format_bytes_human(session.file_size)
                )
            },
        };
        Ok((msgs, ui))
    }

    /// Handles an incoming file-transfer `WireMessage`. Returns `None` if `msg` is not a file message.
    pub fn handle_message(
        &mut self,
        msg: &WireMessage,
    ) -> Option<(Vec<WireMessage>, Option<FileTransferUiUpdate>)> {
        match msg {
            WireMessage::FileOffer {
                transfer_id,
                file_name,
                file_size,
                sha256_hex,
            } => {
                if self.receiver.is_some() || self.pending_offer.is_some() {
                    return Some((
                        vec![WireMessage::FileAccept {
                            transfer_id: *transfer_id,
                            accepted: false,
                            reason: Some("Đang nhận hoặc chờ xác nhận một file khác".into()),
                        }],
                        None,
                    ));
                }
                if *file_size > MAX_TRANSFER_FILE_BYTES {
                    return Some((
                        vec![WireMessage::FileAccept {
                            transfer_id: *transfer_id,
                            accepted: false,
                            reason: Some(format!(
                                "File vượt quá hạn mức {}",
                                format_bytes_human(MAX_TRANSFER_FILE_BYTES)
                            )),
                        }],
                        Some(FileTransferUiUpdate {
                            visible: true,
                            active: false,
                            awaiting_confirm: false,
                            progress: 0.0,
                            label: format!(
                                "Từ chối '{}' (vượt hạn mức {})",
                                sanitize_file_name(file_name),
                                format_bytes_human(MAX_TRANSFER_FILE_BYTES)
                            ),
                        }),
                    ));
                }
                let clean = sanitize_file_name(file_name);
                self.pending_offer = Some(PendingFileOffer {
                    transfer_id: *transfer_id,
                    file_name: clean.clone(),
                    file_size: *file_size,
                    sha256_hex: sha256_hex.clone(),
                });
                Some((
                    Vec::new(),
                    Some(FileTransferUiUpdate {
                        visible: true,
                        active: false,
                        awaiting_confirm: true,
                        progress: 0.0,
                        label: format!("Nhận file '{clean}' ({})?", format_bytes_human(*file_size)),
                    }),
                ))
            }
            WireMessage::FileAccept {
                transfer_id,
                accepted,
                reason,
            } => {
                let Some(mut session) = self.sender.take() else {
                    return Some((Vec::new(), None));
                };
                if session.transfer_id != *transfer_id {
                    self.sender = Some(session);
                    return Some((Vec::new(), None));
                }
                if let Err(err) = session.on_accept(*accepted, reason.clone()) {
                    return Some((
                        Vec::new(),
                        Some(FileTransferUiUpdate {
                            visible: true,
                            active: false,
                            awaiting_confirm: false,
                            progress: 0.0,
                            label: format!("Gửi file thất bại: {err}"),
                        }),
                    ));
                }
                match Self::drain_sender_messages(&mut session) {
                    Ok((msgs, ui)) => {
                        self.sender = Some(session);
                        Some((msgs, Some(ui)))
                    }
                    Err(err) => Some((
                        vec![WireMessage::FileCancel {
                            transfer_id: *transfer_id,
                            reason: err.clone(),
                        }],
                        Some(FileTransferUiUpdate {
                            visible: true,
                            active: false,
                            awaiting_confirm: false,
                            progress: 0.0,
                            label: format!("Lỗi gửi file: {err}"),
                        }),
                    )),
                }
            }
            WireMessage::FileChunk {
                transfer_id,
                offset,
                data,
            } => {
                let Some(mut rx) = self.receiver.take() else {
                    return Some((Vec::new(), None));
                };
                if rx.transfer_id != *transfer_id {
                    self.receiver = Some(rx);
                    return Some((Vec::new(), None));
                }
                match rx.on_chunk(*offset, data) {
                    Ok(maybe_ack) => {
                        let ratio = rx.progress_ratio();
                        let pct = (ratio * 100.0).round() as u32;
                        let ui = FileTransferUiUpdate {
                            visible: true,
                            active: true,
                            awaiting_confirm: false,
                            progress: ratio,
                            label: format!(
                                "Đang nhận: {} ({}% · {} / {})",
                                rx.file_name,
                                pct,
                                format_bytes_human(rx.received_bytes),
                                format_bytes_human(rx.expected_size)
                            ),
                        };
                        self.receiver = Some(rx);
                        let msgs = maybe_ack
                            .map(|next_offset| {
                                vec![WireMessage::FileAck {
                                    transfer_id: *transfer_id,
                                    next_offset,
                                }]
                            })
                            .unwrap_or_default();
                        Some((msgs, Some(ui)))
                    }
                    Err(err) => Some((
                        vec![WireMessage::FileCancel {
                            transfer_id: *transfer_id,
                            reason: err.clone(),
                        }],
                        Some(FileTransferUiUpdate {
                            visible: true,
                            active: false,
                            awaiting_confirm: false,
                            progress: 0.0,
                            label: format!("Lỗi nhận file: {err}"),
                        }),
                    )),
                }
            }
            WireMessage::FileAck {
                transfer_id,
                next_offset,
            } => {
                let Some(mut session) = self.sender.take() else {
                    return Some((Vec::new(), None));
                };
                if session.transfer_id != *transfer_id {
                    self.sender = Some(session);
                    return Some((Vec::new(), None));
                }
                session.on_ack(*next_offset);
                match Self::drain_sender_messages(&mut session) {
                    Ok((msgs, ui)) => {
                        if !session.finished {
                            self.sender = Some(session);
                        }
                        Some((msgs, Some(ui)))
                    }
                    Err(err) => Some((
                        vec![WireMessage::FileCancel {
                            transfer_id: *transfer_id,
                            reason: err.clone(),
                        }],
                        Some(FileTransferUiUpdate {
                            visible: true,
                            active: false,
                            awaiting_confirm: false,
                            progress: 0.0,
                            label: format!("Lỗi gửi file: {err}"),
                        }),
                    )),
                }
            }
            WireMessage::FileComplete {
                transfer_id,
                sha256_hex,
            } => {
                let Some(mut rx) = self.receiver.take() else {
                    return Some((Vec::new(), None));
                };
                if rx.transfer_id != *transfer_id {
                    self.receiver = Some(rx);
                    return Some((Vec::new(), None));
                }
                match rx.on_complete(sha256_hex) {
                    Ok(saved_path) => {
                        let ack = WireMessage::FileAck {
                            transfer_id: *transfer_id,
                            next_offset: rx.expected_size,
                        };
                        let ui = FileTransferUiUpdate {
                            visible: true,
                            active: false,
                            awaiting_confirm: false,
                            progress: 1.0,
                            label: format!("Đã nhận: {}", saved_path.display()),
                        };
                        Some((vec![ack], Some(ui)))
                    }
                    Err(err) => Some((
                        vec![WireMessage::FileCancel {
                            transfer_id: *transfer_id,
                            reason: err.clone(),
                        }],
                        Some(FileTransferUiUpdate {
                            visible: true,
                            active: false,
                            awaiting_confirm: false,
                            progress: 0.0,
                            label: format!("Lỗi kiểm tra file: {err}"),
                        }),
                    )),
                }
            }
            WireMessage::FileCancel {
                transfer_id,
                reason,
            } => {
                let mut matched = false;
                if self
                    .pending_offer
                    .as_ref()
                    .is_some_and(|o| o.transfer_id == *transfer_id)
                {
                    self.pending_offer = None;
                    matched = true;
                }
                if self
                    .sender
                    .as_ref()
                    .is_some_and(|s| s.transfer_id == *transfer_id)
                {
                    self.sender = None;
                    matched = true;
                }
                if self
                    .receiver
                    .as_ref()
                    .is_some_and(|r| r.transfer_id == *transfer_id)
                {
                    self.receiver = None;
                    matched = true;
                }
                if matched {
                    Some((
                        Vec::new(),
                        Some(FileTransferUiUpdate {
                            visible: true,
                            active: false,
                            awaiting_confirm: false,
                            progress: 0.0,
                            label: format!("Truyền file bị hủy: {reason}"),
                        }),
                    ))
                } else {
                    Some((Vec::new(), None))
                }
            }
            _ => None,
        }
    }
}

/// Async wrapper running SHA-256 hashing and chunk disk I/O inside `tokio::task::spawn_blocking`
/// so the session heartbeat / event loop never stalls.
#[derive(Clone)]
pub struct AsyncFileTransferPeer {
    inner: Arc<Mutex<FileTransferPeer>>,
}

impl AsyncFileTransferPeer {
    pub fn new(receive_dir: PathBuf) -> Self {
        Self {
            inner: Arc::new(Mutex::new(FileTransferPeer::new(receive_dir))),
        }
    }

    pub fn new_lan(receive_dir: PathBuf) -> Self {
        Self {
            inner: Arc::new(Mutex::new(FileTransferPeer::new_lan(receive_dir))),
        }
    }

    pub async fn set_receive_dir(&self, dir: PathBuf) {
        self.inner.lock().set_receive_dir(dir);
    }

    pub async fn start_send(
        &self,
        path: PathBuf,
    ) -> Result<(Vec<WireMessage>, FileTransferUiUpdate), String> {
        let peer = Arc::clone(&self.inner);
        tokio::task::spawn_blocking(move || peer.lock().start_send(&path))
            .await
            .map_err(|e| format!("spawn_blocking error: {e}"))?
    }

    pub async fn handle_message(
        &self,
        msg: WireMessage,
    ) -> Option<(Vec<WireMessage>, Option<FileTransferUiUpdate>)> {
        let peer = Arc::clone(&self.inner);
        tokio::task::spawn_blocking(move || peer.lock().handle_message(&msg))
            .await
            .ok()
            .flatten()
    }

    pub async fn respond_pending_offer(
        &self,
        accepted: bool,
    ) -> (Vec<WireMessage>, FileTransferUiUpdate) {
        let peer = Arc::clone(&self.inner);
        tokio::task::spawn_blocking(move || peer.lock().respond_pending_offer(accepted))
            .await
            .unwrap_or_else(|_| (Vec::new(), FileTransferUiUpdate::hidden()))
    }

    pub async fn cancel_active(&self) -> (Vec<WireMessage>, FileTransferUiUpdate) {
        let peer = Arc::clone(&self.inner);
        tokio::task::spawn_blocking(move || peer.lock().cancel_active())
            .await
            .unwrap_or_else(|_| (Vec::new(), FileTransferUiUpdate::hidden()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packetizer::MAX_UDP_DATAGRAM_BYTES;
    use fastdesk_protocol::encode_message;
    use std::fs;

    #[test]
    fn offer_requires_explicit_confirmation_and_rejects_oversized_quota() {
        let dir = std::env::temp_dir().join(format!("fastdesk_peer_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mut peer = FileTransferPeer::new(dir.clone());

        // Over 512 MiB quota -> rejected automatically without creating dir or pending_offer.
        let (replies, ui) = peer
            .handle_message(&WireMessage::FileOffer {
                transfer_id: 1,
                file_name: "huge.iso".into(),
                file_size: MAX_TRANSFER_FILE_BYTES + 1,
                sha256_hex: "aa".repeat(32),
            })
            .expect("handled");
        assert!(matches!(
            replies.first(),
            Some(WireMessage::FileAccept {
                accepted: false,
                ..
            })
        ));
        assert!(!peer.has_pending_offer());
        assert!(!ui.unwrap().awaiting_confirm);

        // Normal file -> holds pending_offer without writing .part yet.
        let (replies2, ui2) = peer
            .handle_message(&WireMessage::FileOffer {
                transfer_id: 2,
                file_name: "notes.txt".into(),
                file_size: 128,
                sha256_hex: "bb".repeat(32),
            })
            .expect("handled");
        assert!(replies2.is_empty());
        assert!(peer.has_pending_offer());
        assert!(ui2.unwrap().awaiting_confirm);
        assert!(!dir.exists());

        // Explicit accept -> sends FileAccept(true).
        let (replies3, ui3) = peer.respond_pending_offer(true);
        assert!(matches!(
            replies3.first(),
            Some(WireMessage::FileAccept {
                transfer_id: 2,
                accepted: true,
                ..
            })
        ));
        assert!(ui3.active);
        let _ = peer.cancel_active();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn lan_file_peer_produces_chunks_within_udp_mtu() {
        let dir = std::env::temp_dir().join(format!("fastdesk_lan_chunk_{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let src = dir.join("sample.bin");
        fs::write(&src, vec![42u8; 4096]).expect("write sample");

        let mut peer = FileTransferPeer::new_lan(dir.clone());
        let (offer_msgs, _) = peer.start_send(&src).expect("start_send");
        let WireMessage::FileOffer { transfer_id, .. } = &offer_msgs[0] else {
            panic!("expected FileOffer");
        };
        let (chunks, _) = peer
            .handle_message(&WireMessage::FileAccept {
                transfer_id: *transfer_id,
                accepted: true,
                reason: None,
            })
            .expect("chunks");
        assert!(!chunks.is_empty());
        for c in chunks {
            let wire_len = encode_message(&c).expect("encode").len();
            // 24-byte PacketHeader + wire_len must stay under 1200 B (MAX_UDP_DATAGRAM_BYTES).
            assert!(
                24 + wire_len <= MAX_UDP_DATAGRAM_BYTES,
                "LAN file chunk frame {} bytes exceeds MAX_UDP_DATAGRAM_BYTES",
                24 + wire_len
            );
        }
        let _ = fs::remove_dir_all(&dir);
    }
}
