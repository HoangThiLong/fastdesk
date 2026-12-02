use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use fastdesk_core::{
    default_receive_dir, format_bytes_human, FileReceiverSession, FileSenderSession,
};
use fastdesk_protocol::WireMessage;

/// UI state update emitted by [`FileTransferPeer`] whenever transfer state advances.
#[derive(Debug, Clone)]
pub struct FileTransferUiUpdate {
    pub visible: bool,
    pub active: bool,
    pub progress: f32,
    pub label: String,
}

impl FileTransferUiUpdate {
    pub fn hidden() -> Self {
        Self {
            visible: false,
            active: false,
            progress: 0.0,
            label: String::new(),
        }
    }
}

static NEXT_TRANSFER_ID: AtomicU64 = AtomicU64::new(1);

/// Coordinates one concurrent outbound and one inbound chunked file transfer over reliable `WireMessage`s.
pub struct FileTransferPeer {
    receive_dir: PathBuf,
    sender: Option<FileSenderSession>,
    receiver: Option<FileReceiverSession>,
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
            sender: None,
            receiver: None,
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

    /// Starts sending `path` and returns `[WireMessage::FileOffer]` + initial progress banner.
    pub fn start_send(
        &mut self,
        path: &Path,
    ) -> Result<(Vec<WireMessage>, FileTransferUiUpdate), String> {
        if self.sender.is_some() {
            return Err("Đang có một phiên gửi file khác chưa hoàn tất".into());
        }
        let transfer_id = NEXT_TRANSFER_ID.fetch_add(1, Ordering::Relaxed);
        let session = FileSenderSession::open(transfer_id, path)?;
        let ui = FileTransferUiUpdate {
            visible: true,
            active: true,
            progress: 0.0,
            label: format!(
                "Đang gửi: {} (0 / {})",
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

    /// Cancels any active outbound/inbound transfer and produces `FileCancel` wire messages.
    pub fn cancel_active(&mut self) -> (Vec<WireMessage>, FileTransferUiUpdate) {
        let mut outbound = Vec::new();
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
                if self.receiver.is_some() {
                    return Some((
                        vec![WireMessage::FileAccept {
                            transfer_id: *transfer_id,
                            accepted: false,
                            reason: Some("Đang nhận một file khác".into()),
                        }],
                        None,
                    ));
                }
                match FileReceiverSession::begin(
                    *transfer_id,
                    file_name,
                    *file_size,
                    sha256_hex.clone(),
                    self.receive_dir.clone(),
                ) {
                    Ok(rx) => {
                        let ui = FileTransferUiUpdate {
                            visible: true,
                            active: true,
                            progress: 0.0,
                            label: format!(
                                "Đang nhận: {} (0 / {})",
                                rx.file_name,
                                format_bytes_human(rx.expected_size)
                            ),
                        };
                        self.receiver = Some(rx);
                        Some((
                            vec![WireMessage::FileAccept {
                                transfer_id: *transfer_id,
                                accepted: true,
                                reason: None,
                            }],
                            Some(ui),
                        ))
                    }
                    Err(err) => Some((
                        vec![WireMessage::FileAccept {
                            transfer_id: *transfer_id,
                            accepted: false,
                            reason: Some(err.clone()),
                        }],
                        Some(FileTransferUiUpdate {
                            visible: true,
                            active: false,
                            progress: 0.0,
                            label: format!("Không thể nhận file: {err}"),
                        }),
                    )),
                }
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
