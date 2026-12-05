use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use fastdesk_core::{
    default_receive_dir, open_directory_in_explorer, pick_file_dialog, pubkey_fingerprint,
    KeyringTrustStore, TrustStore, VideoModePreset,
};
use fastdesk_network::{clamp_video_bitrate_bps, NetworkInterfaceInfo};
use fastdesk_ui::{
    bitrate_kbps_from_index, copy_to_clipboard, format_ui_error, index_from_bitrate_kbps,
    set_host_trusted_clients_model, MainWindow, TrustedDeviceRow,
};
use parking_lot::Mutex;
use slint::{ComponentHandle, Weak};
use tokio::sync::{mpsc, Notify};

use crate::privacy::PrivacyCurtainController;
use crate::service::query_host_service_status;
use crate::{
    generate_pairing_code, generate_room_id, persistent_host_room_id, run_host_webrtc,
    HostTrustDecision, HostUiEvent, WebRtcHostArgs,
};

/// Owns the running Host background thread and cancellation signals.
pub struct HostSessionHandle {
    stop: Arc<AtomicBool>,
    stop_notify: Arc<Notify>,
    enable_input: Arc<AtomicBool>,
    trust_decision_tx: mpsc::UnboundedSender<HostTrustDecision>,
    file_send_tx: mpsc::UnboundedSender<PathBuf>,
    file_offer_decision_tx: mpsc::UnboundedSender<bool>,
    session_connected: Arc<AtomicBool>,
    curtain: Arc<PrivacyCurtainController>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl HostSessionHandle {
    pub fn set_allow_control(&self, allowed: bool) {
        self.enable_input.store(allowed, Ordering::Relaxed);
    }

    pub fn send_trust_decision(&self, decision: HostTrustDecision) {
        let _ = self.trust_decision_tx.send(decision);
    }

    pub fn send_file(&self, path: PathBuf) {
        let _ = self.file_send_tx.send(path);
    }

    pub fn respond_file_offer(&self, accepted: bool) {
        let _ = self.file_offer_decision_tx.send(accepted);
    }

    pub fn signal_stop(&self) {
        self.session_connected.store(false, Ordering::Release);
        let _ = self.curtain.set_active(false);
        self.stop.store(true, Ordering::Relaxed);
        self.stop_notify.notify_waiters();
    }

    pub fn shutdown(mut self) {
        self.signal_stop();
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }

    pub fn shutdown_async(mut self) {
        self.signal_stop();
        if let Some(handle) = self.thread.take() {
            let _ = std::thread::Builder::new()
                .name("fastdesk-host-shutdown".into())
                .spawn(move || {
                    let _ = handle.join();
                });
        }
    }
}

fn load_host_trusted_rows() -> Vec<TrustedDeviceRow> {
    let store = KeyringTrustStore::default();
    let Ok(devices) = store.list_devices() else {
        return Vec::new();
    };
    devices
        .into_iter()
        .filter(|d| !d.revoked)
        .map(|d| {
            let fp = pubkey_fingerprint(&d.pubkey_hex).unwrap_or_else(|_| d.device_id.clone());
            TrustedDeviceRow {
                device_id: d.device_id.into(),
                name: d.name.into(),
                fingerprint: fp.into(),
                room_id: "".into(),
                mac_address: "".into(),
                has_mac: false,
                online: false,
                status_text: "Tin cậy".into(),
            }
        })
        .collect()
}

/// Wires the Slint `HostView` callbacks on `window` to `run_host_webrtc`.
pub fn wire_host_ui(
    window: &MainWindow,
    interfaces: Vec<NetworkInterfaceInfo>,
    signaling_url_override: Option<String>,
    force_relay: bool,
    stun_only: bool,
) -> Arc<Mutex<Option<HostSessionHandle>>> {
    let active_host: Arc<Mutex<Option<HostSessionHandle>>> = Arc::new(Mutex::new(None));
    let receive_dir_shared: Arc<Mutex<PathBuf>> = Arc::new(Mutex::new(default_receive_dir()));
    let privacy_desired = Arc::new(AtomicBool::new(false));
    let host_audio_desired = Arc::new(AtomicBool::new(true));
    let session_connected = Arc::new(AtomicBool::new(false));
    let weak_esc = window.as_weak();
    let privacy_esc = Arc::clone(&privacy_desired);
    let curtain = Arc::new(PrivacyCurtainController::new(Arc::new(move || {
        privacy_esc.store(false, Ordering::Release);
        let w = weak_esc.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(win) = w.upgrade() {
                win.set_host_privacy_mode(false);
            }
        });
    })));

    window.set_host_room_id(persistent_host_room_id().into());
    window.set_host_pairing_code(generate_pairing_code().into());
    window.set_host_video_mode_index(VideoModePreset::Fhd1080p60.to_index());
    window.set_host_bitrate_index(index_from_bitrate_kbps(12000));
    window.set_host_allow_control(false);
    window.set_host_audio_enabled(true);
    window.set_host_privacy_mode(false);
    window.set_host_receive_dir(receive_dir_shared.lock().display().to_string().into());
    window.set_host_file_status("".into());
    let init_svc = query_host_service_status();
    window.set_host_service_running(
        init_svc.running || init_svc.pipe_ready || init_svc.current_elevated,
    );
    window.set_host_service_status_text(init_svc.summary.into());
    set_host_trusted_clients_model(window, load_host_trusted_rows());

    let weak_svc_refresh = window.as_weak();
    window.on_host_refresh_service_requested(move || {
        let w = weak_svc_refresh.clone();
        std::thread::spawn(move || {
            let st = query_host_service_status();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(win) = w.upgrade() {
                    win.set_host_service_running(
                        st.running || st.pipe_ready || st.current_elevated,
                    );
                    win.set_host_service_status_text(st.summary.into());
                }
            });
        });
    });

    let weak_open_dir = window.as_weak();
    let recv_dir_open = Arc::clone(&receive_dir_shared);
    window.on_host_open_receive_dir_requested(move || {
        let target = if let Some(win) = weak_open_dir.upgrade() {
            let txt = win.get_host_receive_dir().trim().to_string();
            if txt.is_empty() {
                default_receive_dir()
            } else {
                PathBuf::from(txt)
            }
        } else {
            default_receive_dir()
        };
        *recv_dir_open.lock() = target.clone();
        if let Err(err) = open_directory_in_explorer(&target) {
            if let Some(win) = weak_open_dir.upgrade() {
                win.set_error_message(
                    format_ui_error(&format!("Không mở được thư mục: {err}")).into(),
                );
            }
        }
    });

    let host_send_file = Arc::clone(&active_host);
    window.on_host_send_file_requested(move || {
        let host_ref = Arc::clone(&host_send_file);
        std::thread::spawn(move || {
            if let Some(path) = pick_file_dialog("Chọn file gửi tới Client") {
                if let Some(sess) = host_ref.lock().as_ref() {
                    sess.send_file(path);
                }
            }
        });
    });

    let weak_file_resp = window.as_weak();
    let host_file_resp = Arc::clone(&active_host);
    window.on_host_respond_file_offer(move |accepted| {
        if let Some(win) = weak_file_resp.upgrade() {
            win.set_host_file_offer_visible(false);
            win.set_host_file_offer_text("".into());
        }
        if let Some(sess) = host_file_resp.lock().as_ref() {
            sess.respond_file_offer(accepted);
        }
    });

    let weak_priv = window.as_weak();
    let priv_toggle = Arc::clone(&privacy_desired);
    let conn_priv = Arc::clone(&session_connected);
    let curtain_toggle = Arc::clone(&curtain);
    window.on_host_privacy_mode_toggled(move |enabled| {
        priv_toggle.store(enabled, Ordering::Release);
        let should_show = enabled && conn_priv.load(Ordering::Acquire);
        if let Err(err) = curtain_toggle.set_active(should_show) {
            priv_toggle.store(false, Ordering::Release);
            if let Some(win) = weak_priv.upgrade() {
                win.set_host_privacy_mode(false);
                win.set_error_message(format_ui_error(&err).into());
            }
        }
    });

    let weak_regen = window.as_weak();
    window.on_host_regenerate_requested(move || {
        if let Some(win) = weak_regen.upgrade() {
            win.set_host_room_id(generate_room_id().into());
            win.set_host_pairing_code(generate_pairing_code().into());
            win.set_host_copied_hint("".into());
            win.set_error_message("".into());
        }
    });

    let weak_copy = window.as_weak();
    window.on_host_copy_code_requested(move |code_text| {
        if let Some(win) = weak_copy.upgrade() {
            match copy_to_clipboard(code_text.as_str()) {
                Ok(()) => {
                    win.set_host_copied_hint("Đã sao chép!".into());
                }
                Err(err) => {
                    win.set_host_copied_hint("".into());
                    win.set_error_message(format_ui_error(&err).into());
                }
            }
        }
    });

    let host_toggle = Arc::clone(&active_host);
    window.on_host_allow_control_toggled(move |allowed| {
        if let Some(sess) = host_toggle.lock().as_ref() {
            sess.set_allow_control(allowed);
        }
    });

    let audio_toggle = Arc::clone(&host_audio_desired);
    window.on_host_audio_toggled(move |enabled| {
        audio_toggle.store(enabled, Ordering::Relaxed);
    });

    let weak_trust = window.as_weak();
    let host_trust = Arc::clone(&active_host);
    window.on_host_trust_decision(move |approved| {
        if let Some(win) = weak_trust.upgrade() {
            win.set_host_trust_prompt_visible(false);
            win.set_host_trust_prompt_device_id("".into());
            win.set_host_trust_prompt_name("".into());
            win.set_host_trust_prompt_fingerprint("".into());
        }
        if let Some(sess) = host_trust.lock().as_ref() {
            let dec = if approved {
                HostTrustDecision::Approve
            } else {
                HostTrustDecision::Reject
            };
            sess.send_trust_decision(dec);
        }
    });

    let weak_revoke = window.as_weak();
    window.on_host_revoke_client_requested(move |device_id| {
        let mut store = KeyringTrustStore::default();
        if store.remove_device(device_id.as_str()).is_ok() {
            if let Some(win) = weak_revoke.upgrade() {
                set_host_trusted_clients_model(&win, load_host_trusted_rows());
            }
        }
    });

    let weak_start = window.as_weak();
    let host_start = Arc::clone(&active_host);
    let priv_start = Arc::clone(&privacy_desired);
    let audio_start = Arc::clone(&host_audio_desired);
    let conn_start = Arc::clone(&session_connected);
    let curtain_start = Arc::clone(&curtain);
    window.on_host_start_requested(move |room_text, code_text, bitrate_idx, allow_control| {
        let Some(win) = weak_start.upgrade() else {
            return;
        };
        let room = room_text.trim().to_string();
        let code = code_text.trim().to_string();
        if room.is_empty() {
            let msg = format_ui_error("Vui lòng nhập Room ID (vd: fd-f4n58h)");
            win.set_status_code("error".into());
            win.set_status_label(msg.as_str().into());
            win.set_error_message(msg.into());
            return;
        }
        if code.len() != 6 || !code.chars().all(|c| c.is_ascii_digit()) {
            let msg = format_ui_error("Mã ghép cặp phải gồm 6 chữ số");
            win.set_status_code("error".into());
            win.set_status_label(msg.as_str().into());
            win.set_error_message(msg.into());
            return;
        }

        let prev_host = host_start.lock().take();
        if let Some(ref prev) = prev_host {
            prev.signal_stop();
        }

        let mode_preset = VideoModePreset::from_index(win.get_host_video_mode_index());
        audio_start.store(win.get_host_audio_enabled(), Ordering::Relaxed);
        let audio_bg = Arc::clone(&audio_start);
        let bitrate_kbps = bitrate_kbps_from_index(bitrate_idx);
        let bitrate_bps = clamp_video_bitrate_bps(bitrate_kbps.saturating_mul(1000));
        let stop = Arc::new(AtomicBool::new(false));
        let stop_notify = Arc::new(Notify::new());
        let enable_input_flag = Arc::new(AtomicBool::new(allow_control));
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let (trust_tx, trust_rx) = mpsc::unbounded_channel();
        let (file_send_tx, file_send_rx) = mpsc::unbounded_channel();
        let (file_offer_decision_tx, file_offer_decision_rx) = mpsc::unbounded_channel();

        let dir_txt = win.get_host_receive_dir().trim().to_string();
        if !dir_txt.is_empty() {
            *receive_dir_shared.lock() = PathBuf::from(dir_txt);
        }

        win.set_host_running(true);
        win.set_host_metrics_text("".into());
        win.set_host_file_status("".into());
        win.set_host_file_offer_visible(false);
        win.set_host_file_offer_text("".into());
        win.set_host_trust_prompt_visible(false);
        win.set_error_message("".into());
        win.set_status_code("connecting".into());
        win.set_status_label("Đang kết nối...".into());

        let stop_bg = Arc::clone(&stop);
        let notify_bg = Arc::clone(&stop_notify);
        let input_bg = Arc::clone(&enable_input_flag);
        let ifaces_bg = interfaces.clone();
        let sig_bg = signaling_url_override.clone();
        let weak_events: Weak<MainWindow> = weak_start.clone();
        let priv_ev = Arc::clone(&priv_start);
        let conn_ev = Arc::clone(&conn_start);
        let curtain_ev = Arc::clone(&curtain_start);
        let priv_handle = Arc::clone(&priv_start);
        let conn_handle = Arc::clone(&conn_start);
        let curtain_handle = Arc::clone(&curtain_start);
        let recv_dir_bg = Arc::clone(&receive_dir_shared);

        let thread = std::thread::spawn(move || {
            if let Some(prev) = prev_host {
                prev.shutdown();
            }
            let rt = match tokio::runtime::Builder::new_multi_thread()
                .worker_threads(4)
                .enable_all()
                .build()
            {
                Ok(r) => r,
                Err(err) => {
                    let msg = format_ui_error(&format!("Tokio runtime error: {err}"));
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(win) = weak_events.upgrade() {
                            win.set_host_running(false);
                            win.set_status_code("error".into());
                            win.set_status_label(msg.as_str().into());
                            win.set_error_message(msg.into());
                        }
                    });
                    return;
                }
            };

            rt.block_on(async move {
                let weak_ui = weak_events.clone();
                let ui_pump = tokio::spawn(async move {
                    while let Some(ev) = ev_rx.recv().await {
                        match &ev {
                            HostUiEvent::WaitingForClient
                            | HostUiEvent::Connecting
                            | HostUiEvent::ClearTrustPrompt
                            | HostUiEvent::Stopped => {
                                conn_ev.store(false, Ordering::Release);
                                let _ = curtain_ev.set_active(false);
                            }
                            HostUiEvent::Connected { .. } => {
                                conn_ev.store(true, Ordering::Release);
                                if priv_ev.load(Ordering::Acquire) {
                                    if let Err(err) = curtain_ev.set_active(true) {
                                        priv_ev.store(false, Ordering::Release);
                                        let w_err = weak_ui.clone();
                                        let msg = format_ui_error(&err);
                                        let _ = slint::invoke_from_event_loop(move || {
                                            if let Some(win) = w_err.upgrade() {
                                                win.set_host_privacy_mode(false);
                                                win.set_error_message(msg.into());
                                            }
                                        });
                                    }
                                }
                            }
                            _ => {}
                        }
                        let w = weak_ui.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            let Some(win) = w.upgrade() else {
                                return;
                            };
                            match ev {
                                HostUiEvent::WaitingForClient | HostUiEvent::Connecting => {
                                    win.set_status_code("connecting".into());
                                    win.set_status_label("Đang kết nối...".into());
                                }
                                HostUiEvent::WaitingLocked(label) => {
                                    win.set_status_code("connecting".into());
                                    win.set_status_label(label.into());
                                    win.set_error_message("".into());
                                }
                                HostUiEvent::Connected { route_label } => {
                                    win.set_status_code("connected".into());
                                    win.set_status_label(route_label.into());
                                    win.set_error_message("".into());
                                }
                                HostUiEvent::TrustPrompt {
                                    device_id,
                                    device_name,
                                    pubkey_fingerprint,
                                } => {
                                    win.set_host_trust_prompt_device_id(device_id.into());
                                    win.set_host_trust_prompt_name(device_name.into());
                                    win.set_host_trust_prompt_fingerprint(pubkey_fingerprint.into());
                                    win.set_host_trust_prompt_visible(true);
                                }
                                HostUiEvent::ClearTrustPrompt => {
                                    win.set_host_trust_prompt_visible(false);
                                    win.set_host_trust_prompt_device_id("".into());
                                    win.set_host_trust_prompt_name("".into());
                                    win.set_host_trust_prompt_fingerprint("".into());
                                }
                                HostUiEvent::TrustedClientsUpdated => {
                                    set_host_trusted_clients_model(&win, load_host_trusted_rows());
                                }
                                HostUiEvent::FileOfferPrompt(prompt_text) => {
                                    win.set_host_file_offer_text(prompt_text.into());
                                    win.set_host_file_offer_visible(true);
                                }
                                HostUiEvent::ClearFileOfferPrompt => {
                                    win.set_host_file_offer_visible(false);
                                    win.set_host_file_offer_text("".into());
                                }
                                HostUiEvent::FileTransferStatus(text) => {
                                    win.set_host_file_status(text.into());
                                }
                                HostUiEvent::ServiceStatus(st) => {
                                    win.set_host_service_running(
                                        st.running || st.pipe_ready || st.current_elevated,
                                    );
                                    win.set_host_service_status_text(st.summary.into());
                                }
                                HostUiEvent::Metrics(m) => {
                                    let txt = format!(
                                        "session_metrics (30s): FPS {} · Bitrate {} kbps · Dropped {} · RAM {:.1} MB",
                                        m.fps, m.bitrate_kbps, m.dropped_frames, m.ram_mb
                                    );
                                    win.set_host_metrics_text(txt.into());
                                }
                                HostUiEvent::Stopped => {
                                    win.set_host_running(false);
                                    win.set_status_code("idle".into());
                                    win.set_status_label("Chưa kết nối".into());
                                }
                                HostUiEvent::Error(reason) => {
                                    let formatted = format_ui_error(&reason);
                                    win.set_status_code("error".into());
                                    win.set_status_label(formatted.as_str().into());
                                    win.set_error_message(formatted.into());
                                }
                            }
                        });
                    }
                });

                let res = run_host_webrtc(WebRtcHostArgs {
                    room,
                    fixed_code: Some(code),
                    local_signal_addr: None,
                    signaling_url_override: sig_bg,
                    bitrate_bps,
                    force_relay,
                    stun_only,
                    enable_input: allow_control,
                    synthetic: false,
                    interfaces: ifaces_bg,
                    stop: Some(stop_bg),
                    stop_notify: Some(notify_bg),
                    enable_input_flag: Some(input_bg),
                    event_tx: Some(ev_tx),
                    trust_decision_rx: Some(trust_rx),
                    receive_dir: Some(recv_dir_bg),
                    file_send_rx: Some(file_send_rx),
                    file_offer_decision_rx: Some(file_offer_decision_rx),
                    initial_video_mode: Some(mode_preset),
                    audio_enabled_flag: Some(audio_bg),
                })
                .await;

                if let Err(err) = res {
                    let formatted = format_ui_error(&err.to_string());
                    let w = weak_events.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(win) = w.upgrade() {
                            win.set_host_running(false);
                            win.set_status_code("error".into());
                            win.set_status_label(formatted.as_str().into());
                            win.set_error_message(formatted.into());
                        }
                    });
                } else {
                    let w = weak_events.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(win) = w.upgrade() {
                            win.set_host_running(false);
                        }
                    });
                }

                let _ = ui_pump.await;
                conn_handle.store(false, Ordering::Release);
                let _ = curtain_handle.set_active(false);
            });
        });

        let _ = &priv_handle;
        *host_start.lock() = Some(HostSessionHandle {
            stop,
            stop_notify,
            enable_input: enable_input_flag,
            trust_decision_tx: trust_tx,
            file_send_tx,
            file_offer_decision_tx,
            session_connected: Arc::clone(&conn_start),
            curtain: Arc::clone(&curtain_start),
            thread: Some(thread),
        });
    });

    let weak_stop = window.as_weak();
    let host_stop = Arc::clone(&active_host);
    let conn_stop = Arc::clone(&session_connected);
    let curtain_stop = Arc::clone(&curtain);
    window.on_host_stop_requested(move || {
        conn_stop.store(false, Ordering::Release);
        let _ = curtain_stop.set_active(false);
        if let Some(old) = host_stop.lock().take() {
            old.shutdown_async();
        }
        if let Some(win) = weak_stop.upgrade() {
            win.set_host_running(false);
            win.set_host_metrics_text("".into());
            win.set_host_trust_prompt_visible(false);
            win.set_status_code("idle".into());
            win.set_status_label("Chưa kết nối".into());
            win.set_error_message("".into());
        }
    });

    active_host
}
