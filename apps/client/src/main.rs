#![cfg_attr(not(test), windows_subsystem = "windows")]

mod gamepad;

use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use fastdesk_codec::{DecodedFrame, OpenH264Decoder, VideoDecoder};
use fastdesk_core::{
    build_trusted_auth_token, current_unix_secs, default_receive_dir, init_tracing,
    load_or_create_persistent_identity, local_device_name, parse_mac_address, pick_file_dialog,
    pubkey_fingerprint, send_wol_magic_packet, verify_device_id_matches_pubkey,
    verify_probe_response_payload, AudioPlayerHandle, ClientTrustStore, DeviceIdentity,
    EncodedAudioChunk, HeartbeatTracker, KeyringTrustStore, LatestQueue, LocalRuntimeConfig,
    MetricsAggregator, SessionState, TrustedHost, VideoModePreset, WasapiAudioPlayer,
};
use fastdesk_host::ui_glue::wire_host_ui;
use fastdesk_input::{slint_key_to_vk_with_modifiers, vk_to_scancode};
use fastdesk_network::{
    build_room_ws_url, clamp_video_bitrate_bps, enumerate_network_interfaces,
    log_startup_network_interfaces, probe_nat_mapping, select_ice_bind_addrs,
    AsyncFileTransferPeer, ConnectionMode, FileTransferUiUpdate, FrameReassembler, IncomingPacket,
    LanUdpTransport, ReassembleStatus, SessionTransport, SignalingClient, WebRtcTransport,
    MAX_UDP_DATAGRAM_BYTES,
};
use fastdesk_protocol::{
    map_client_pos_to_video_norm, ButtonState, InputEvent, MouseButton, SignalingMessage,
    WireMessage,
};
use fastdesk_ui::{
    apply_connected_route, apply_session_metrics, apply_session_state, bitrate_kbps_from_index,
    index_from_bitrate_kbps, set_trusted_hosts_model, wire_log_drawer, MainWindow,
    TrustedDeviceRow, VideoSurface,
};
use parking_lot::Mutex;
use slint::{ComponentHandle, Weak};

#[derive(Clone)]
enum ClientTarget {
    LanUdp(SocketAddr),
    WebRtc {
        signaling_url_override: Option<String>,
        room: String,
        pairing_code: String,
        trusted_host: Option<TrustedHost>,
        requested_bitrate_kbps: Option<u32>,
        force_relay: bool,
        stun_only: bool,
    },
}

struct EncodedPacket {
    timestamp_us: u64,
    data: Vec<u8>,
}

struct PendingReliable {
    seq: u32,
    event: InputEvent,
    retries_left: u8,
    last_sent: Instant,
}

#[derive(Debug, Clone)]
enum ClientInputItem {
    Move {
        x_norm: u16,
        y_norm: u16,
    },
    Wheel {
        delta_x: i16,
        delta_y: i16,
    },
    MouseButton {
        button: MouseButton,
        state: ButtonState,
        pos: Option<(u16, u16)>,
    },
    Key(InputEvent),
    GamepadUnreliable(InputEvent),
    RawReliable(InputEvent),
}

fn client_button_idx(button: MouseButton) -> usize {
    match button {
        MouseButton::Left => 0,
        MouseButton::Right => 1,
        MouseButton::Middle => 2,
    }
}

#[derive(Clone, Copy)]
struct KeyModifiers {
    ctrl: bool,
    shift: bool,
    alt: bool,
    meta: bool,
}

#[derive(Clone)]
struct InputSender {
    ordered_queue: Arc<Mutex<VecDeque<ClientInputItem>>>,
    held_buttons: Arc<Mutex<[bool; 3]>>,
    held_keys: Arc<Mutex<Vec<u16>>>,
    input_notify: Arc<tokio::sync::Notify>,
    pending_reliable: Arc<Mutex<Vec<PendingReliable>>>,
    next_seq: Arc<AtomicU32>,
}

impl InputSender {
    fn new() -> Self {
        Self {
            ordered_queue: Arc::new(Mutex::new(VecDeque::with_capacity(32))),
            held_buttons: Arc::new(Mutex::new([false; 3])),
            held_keys: Arc::new(Mutex::new(Vec::with_capacity(16))),
            input_notify: Arc::new(tokio::sync::Notify::new()),
            pending_reliable: Arc::new(Mutex::new(Vec::with_capacity(16))),
            next_seq: Arc::new(AtomicU32::new(1)),
        }
    }

    fn send_mouse_move(&self, x_norm: u16, y_norm: u16) {
        {
            let mut q = self.ordered_queue.lock();
            if let Some(ClientInputItem::Move {
                x_norm: tail_x,
                y_norm: tail_y,
            }) = q.back_mut()
            {
                *tail_x = x_norm;
                *tail_y = y_norm;
            } else {
                if q.len() >= 64 {
                    q.pop_front();
                }
                q.push_back(ClientInputItem::Move { x_norm, y_norm });
            }
        }
        self.input_notify.notify_one();
    }

    fn send_mouse_button(&self, button: MouseButton, state: ButtonState, pos: Option<(u16, u16)>) {
        let idx = client_button_idx(button);
        let should_send = {
            let mut held = self.held_buttons.lock();
            match state {
                ButtonState::Pressed => {
                    held[idx] = true;
                    true
                }
                ButtonState::Released => {
                    let was_held = held[idx];
                    held[idx] = false;
                    was_held
                }
            }
        };
        if !should_send {
            return;
        }
        {
            let mut q = self.ordered_queue.lock();
            if q.len() >= 64 {
                q.pop_front();
            }
            q.push_back(ClientInputItem::MouseButton { button, state, pos });
        }
        self.input_notify.notify_one();
    }

    fn release_held_inputs(&self) {
        let buttons = [MouseButton::Left, MouseButton::Right, MouseButton::Middle];
        let to_release_buttons: Vec<MouseButton> = {
            let mut held = self.held_buttons.lock();
            let mut out = Vec::new();
            for (idx, btn) in buttons.into_iter().enumerate() {
                if held[idx] {
                    held[idx] = false;
                    out.push(btn);
                }
            }
            out
        };
        let to_release_keys: Vec<u16> = {
            let mut keys = self.held_keys.lock();
            keys.drain(..).rev().collect()
        };
        if to_release_buttons.is_empty() && to_release_keys.is_empty() {
            return;
        }
        {
            let mut q = self.ordered_queue.lock();
            for button in to_release_buttons {
                q.push_back(ClientInputItem::MouseButton {
                    button,
                    state: ButtonState::Released,
                    pos: None,
                });
            }
            for vk in to_release_keys {
                q.push_back(ClientInputItem::Key(InputEvent::KeyEvent {
                    virtual_key: vk,
                    scan_code: vk_to_scancode(vk),
                    state: ButtonState::Released,
                }));
            }
        }
        self.input_notify.notify_one();
    }

    fn send_key_with_modifiers(&self, vk: u16, scan_code: u16, pressed: bool, mods: KeyModifiers) {
        const VK_SHIFT_CODE: u16 = 0x10;
        const VK_CONTROL_CODE: u16 = 0x11;
        const VK_MENU_CODE: u16 = 0x12;
        const VK_LWIN_CODE: u16 = 0x5B;

        let mut events_to_enqueue = Vec::with_capacity(5);
        {
            let mut held = self.held_keys.lock();
            if pressed {
                let mut ensure_modifier = |flag: bool, mod_vk: u16, matcher: fn(u16) -> bool| {
                    if flag && !matcher(vk) && !held.iter().copied().any(matcher) {
                        held.push(mod_vk);
                        events_to_enqueue.push(InputEvent::KeyEvent {
                            virtual_key: mod_vk,
                            scan_code: vk_to_scancode(mod_vk),
                            state: ButtonState::Pressed,
                        });
                    }
                };
                ensure_modifier(mods.ctrl, VK_CONTROL_CODE, |k| {
                    matches!(k, 0x11 | 0xA2 | 0xA3)
                });
                ensure_modifier(mods.shift, VK_SHIFT_CODE, |k| {
                    matches!(k, 0x10 | 0xA0 | 0xA1)
                });
                ensure_modifier(mods.alt, VK_MENU_CODE, |k| matches!(k, 0x12 | 0xA4 | 0xA5));
                ensure_modifier(mods.meta, VK_LWIN_CODE, |k| matches!(k, 0x5B | 0x5C));

                if !held.contains(&vk) {
                    held.push(vk);
                }
                events_to_enqueue.push(InputEvent::KeyEvent {
                    virtual_key: vk,
                    scan_code,
                    state: ButtonState::Pressed,
                });
            } else {
                held.retain(|&k| k != vk);
                events_to_enqueue.push(InputEvent::KeyEvent {
                    virtual_key: vk,
                    scan_code,
                    state: ButtonState::Released,
                });
            }
        }

        {
            let mut q = self.ordered_queue.lock();
            for ev in events_to_enqueue {
                if q.len() >= 64 {
                    q.pop_front();
                }
                q.push_back(ClientInputItem::Key(ev));
            }
        }
        self.input_notify.notify_one();
    }

    fn send_gamepad_unreliable(&self, event: InputEvent) {
        {
            let mut q = self.ordered_queue.lock();
            if let Some(ClientInputItem::GamepadUnreliable(prev)) = q.back_mut() {
                *prev = event;
            } else {
                if q.len() >= 64 {
                    q.pop_front();
                }
                q.push_back(ClientInputItem::GamepadUnreliable(event));
            }
        }
        self.input_notify.notify_one();
    }

    fn send_raw_reliable(&self, event: InputEvent) {
        {
            let mut q = self.ordered_queue.lock();
            if q.len() >= 64 {
                q.pop_front();
            }
            q.push_back(ClientInputItem::RawReliable(event));
        }
        self.input_notify.notify_one();
    }

    fn send_wheel(&self, dx: i16, dy: i16) {
        {
            let mut q = self.ordered_queue.lock();
            if let Some(ClientInputItem::Wheel { delta_x, delta_y }) = q.back_mut() {
                *delta_x = delta_x.saturating_add(dx);
                *delta_y = delta_y.saturating_add(dy);
            } else {
                if q.len() >= 64 {
                    q.pop_front();
                }
                q.push_back(ClientInputItem::Wheel {
                    delta_x: dx,
                    delta_y: dy,
                });
            }
        }
        self.input_notify.notify_one();
    }

    fn drain_ordered(&self) -> Vec<ClientInputItem> {
        let mut q = self.ordered_queue.lock();
        q.drain(..).collect()
    }

    fn enqueue_lan_reliable(&self, event: InputEvent) {
        let seq = self.next_seq.fetch_add(1, Ordering::Relaxed);
        let mut pending = self.pending_reliable.lock();
        if pending.len() >= 16 {
            pending.remove(0);
        }
        pending.push(PendingReliable {
            seq,
            event,
            retries_left: 3,
            last_sent: Instant::now() - Duration::from_millis(100),
        });
    }
}

#[derive(Debug, Clone, Copy)]
struct VideoRequestSpec {
    width: u32,
    height: u32,
    fps: u32,
    bitrate_kbps: u32,
}

impl VideoRequestSpec {
    fn from_ui(win: &MainWindow, cli_bitrate_kbps: Option<u32>) -> Self {
        let preset = VideoModePreset::from_index(win.get_client_video_mode_index());
        let (width, height, fps) = preset.dimensions_fps();
        let bitrate_kbps = cli_bitrate_kbps
            .unwrap_or_else(|| bitrate_kbps_from_index(win.get_client_bitrate_index()));
        Self {
            width,
            height,
            fps,
            bitrate_kbps,
        }
    }

    fn into_wire(self) -> WireMessage {
        WireMessage::SetVideoMode {
            width: self.width,
            height: self.height,
            fps: self.fps,
            bitrate_kbps: self.bitrate_kbps,
        }
    }
}

enum ClientFileCmd {
    SendFile(PathBuf),
    RespondOffer(bool),
    Cancel,
    SetVideoMode(VideoRequestSpec),
    SetAudioEnabled(bool),
}

fn apply_file_transfer_ui(weak_window: &Weak<MainWindow>, ui: FileTransferUiUpdate) {
    let w = weak_window.clone();
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(win) = w.upgrade() {
            win.set_file_transfer_visible(ui.visible);
            win.set_file_transfer_active(ui.active);
            win.set_file_transfer_awaiting_confirm(ui.awaiting_confirm);
            win.set_file_transfer_progress(ui.progress);
            win.set_file_transfer_label(ui.label.into());
        }
    });
}

struct ClientSessionHandle {
    stop: Arc<AtomicBool>,
    input_sender: InputSender,
    file_tx: tokio::sync::mpsc::UnboundedSender<ClientFileCmd>,
    audio_player: Option<WasapiAudioPlayer>,
    runtime_thread: Option<std::thread::JoinHandle<()>>,
    decode_thread: Option<std::thread::JoinHandle<()>>,
}

impl ClientSessionHandle {
    fn signal_stop(&self) {
        self.input_sender.release_held_inputs();
        self.stop.store(true, Ordering::Relaxed);
        self.input_sender.input_notify.notify_waiters();
    }

    fn shutdown(mut self) {
        self.signal_stop();
        if let Some(h) = self.runtime_thread.take() {
            let _ = h.join();
        }
        if let Some(h) = self.decode_thread.take() {
            let _ = h.join();
        }
        if let Some(aud) = self.audio_player.take() {
            aud.join();
        }
    }

    fn shutdown_async(mut self) {
        self.signal_stop();
        let rt = self.runtime_thread.take();
        let dec = self.decode_thread.take();
        let aud = self.audio_player.take();
        if rt.is_some() || dec.is_some() || aud.is_some() {
            let _ = std::thread::Builder::new()
                .name("fastdesk-client-shutdown".into())
                .spawn(move || {
                    if let Some(h) = rt {
                        let _ = h.join();
                    }
                    if let Some(h) = dec {
                        let _ = h.join();
                    }
                    if let Some(a) = aud {
                        a.join();
                    }
                });
        }
    }
}

fn load_trusted_host_rows(
    status_map: &HashMap<String, bool>,
    probing: bool,
) -> Vec<TrustedDeviceRow> {
    let store = KeyringTrustStore::default();
    let Ok(hosts) = store.list_trusted_hosts() else {
        return Vec::new();
    };
    hosts
        .into_iter()
        .map(|h| {
            let fp = pubkey_fingerprint(&h.pubkey_hex).unwrap_or_else(|_| h.device_id.clone());
            let mac_str = h.mac_address.unwrap_or_default();
            let has_mac = !mac_str.is_empty();
            let online = status_map.get(&h.device_id).copied().unwrap_or(false);
            let status_text = if online {
                "Online"
            } else if probing && !status_map.contains_key(&h.device_id) {
                "Đang kiểm tra..."
            } else {
                "Offline"
            };
            TrustedDeviceRow {
                device_id: h.device_id.into(),
                name: h.name.into(),
                fingerprint: fp.into(),
                room_id: h.room_id.into(),
                mac_address: mac_str.into(),
                has_mac,
                online,
                status_text: status_text.into(),
            }
        })
        .collect()
}

fn spawn_probe_trusted_hosts(
    weak_window: Weak<MainWindow>,
    online_cache: Arc<Mutex<HashMap<String, bool>>>,
    probing_flag: Arc<AtomicBool>,
    active_session: Arc<Mutex<Option<ClientSessionHandle>>>,
    signaling_url_override: Option<String>,
) {
    if probing_flag
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
        .is_err()
    {
        return;
    }

    let rows_snapshot = load_trusted_host_rows(&online_cache.lock(), true);
    if rows_snapshot.is_empty() {
        probing_flag.store(false, Ordering::Release);
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(win) = weak_window.upgrade() {
                set_trusted_hosts_model(&win, Vec::new());
                win.set_is_probing_trusted(false);
            }
        });
        return;
    }

    let weak_start = weak_window.clone();
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(win) = weak_start.upgrade() {
            win.set_is_probing_trusted(true);
            set_trusted_hosts_model(&win, rows_snapshot);
        }
    });

    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build();
        if let Ok(rt) = rt {
            let cache_rt = Arc::clone(&online_cache);
            let weak_rt = weak_window.clone();
            rt.block_on(async move {
                let sig_base = signaling_url_override
                    .or_else(|| {
                        LocalRuntimeConfig::load(None)
                            .ok()
                            .map(|c| c.signaling_url)
                    })
                    .unwrap_or_default();
                let hosts = KeyringTrustStore::default()
                    .list_trusted_hosts()
                    .unwrap_or_default();

                for mut host in hosts {
                    if active_session.lock().is_some() || sig_base.trim().is_empty() {
                        break;
                    }
                    let nonce = DeviceIdentity::generate().device_id();
                    // Use dedicated role=probe so probing never evicts live clients in the room.
                    let ws_url = build_room_ws_url(&sig_base, &host.room_id, "probe");
                    let mut is_online = false;

                    if let Ok(Ok(mut sig)) = tokio::time::timeout(
                        Duration::from_millis(1200),
                        SignalingClient::connect(&ws_url),
                    )
                    .await
                    {
                        let probe_msg = SignalingMessage::IceCandidate {
                            candidate: format!("fastdesk-probe:{nonce}"),
                            sdp_mid: None,
                            sdp_mline_index: None,
                        };
                        if sig.send(&probe_msg).await.is_ok() {
                            let deadline = tokio::time::sleep(Duration::from_millis(1200));
                            tokio::pin!(deadline);
                            loop {
                                tokio::select! {
                                    _ = &mut deadline => break,
                                    res = sig.recv() => match res {
                                        Ok(Some(SignalingMessage::IceCandidate { candidate, .. })) => {
                                            if let Some(live_name) = verify_probe_response_payload(
                                                &candidate,
                                                &nonce,
                                                &host.pubkey_hex,
                                            ) {
                                                is_online = true;
                                                if !live_name.trim().is_empty() && live_name != host.name {
                                                    host.name = live_name;
                                                    let _ = KeyringTrustStore::default().store_trusted_host(host.clone());
                                                }
                                                break;
                                            }
                                        }
                                        Ok(Some(_)) => {}
                                        Ok(None) | Err(_) => break,
                                    }
                                }
                            }
                        }
                    }

                    cache_rt.lock().insert(host.device_id.clone(), is_online);
                    let updated_rows = load_trusted_host_rows(&cache_rt.lock(), true);
                    let w = weak_rt.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(win) = w.upgrade() {
                            set_trusted_hosts_model(&win, updated_rows);
                        }
                    });
                }
            });
        }

        probing_flag.store(false, Ordering::Release);
        let final_rows = load_trusted_host_rows(&online_cache.lock(), false);
        let w_end = weak_window.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(win) = w_end.upgrade() {
                set_trusted_hosts_model(&win, final_rows);
                win.set_is_probing_trusted(false);
            }
        });
    });
}

fn start_client_session(
    target: ClientTarget,
    initial_video: VideoRequestSpec,
    audio_muted: Arc<AtomicBool>,
    weak_window: Weak<MainWindow>,
    surface: Arc<Mutex<VideoSurface>>,
    online_cache: Arc<Mutex<HashMap<String, bool>>>,
) -> ClientSessionHandle {
    let stop = Arc::new(AtomicBool::new(false));
    let audio_player = WasapiAudioPlayer::spawn(Arc::clone(&stop), Arc::clone(&audio_muted));
    let audio_handle = audio_player.handle();
    let encoded_queue = LatestQueue::<EncodedPacket>::new(2);
    let (tx_wake_dec, rx_wake_dec) = crossbeam_channel::bounded::<()>(1);
    let (tx_to_ui, rx_from_dec) = crossbeam_channel::bounded::<DecodedFrame>(2);
    let (tx_recycle, rx_recycle) = crossbeam_channel::bounded::<DecodedFrame>(3);
    let (file_tx, file_rx) = tokio::sync::mpsc::unbounded_channel();
    let input_sender = InputSender::new();

    for _ in 0..2 {
        let _ = tx_recycle.try_send(DecodedFrame {
            width: 1920,
            height: 1080,
            timestamp_us: 0,
            rgba: vec![0u8; 1920 * 1080 * 4],
        });
    }

    let fps_atomic = Arc::new(AtomicU32::new(0));
    let rtt_atomic = Arc::new(AtomicU32::new(0));
    let dropped_atomic = Arc::new(std::sync::atomic::AtomicU64::new(0));

    let stop_dec = Arc::clone(&stop);
    let weak_dec = weak_window.clone();
    let surf_dec = Arc::clone(&surface);
    let fps_dec = Arc::clone(&fps_atomic);
    let rtt_dec = Arc::clone(&rtt_atomic);
    let queue_dec = Arc::clone(&encoded_queue);

    let decode_thread = std::thread::spawn(move || {
        let mut decoder = match OpenH264Decoder::new() {
            Ok(d) => d,
            Err(err) => {
                tracing::error!(session_id = "client", event = "decoder_init_failed", error = %err);
                return;
            }
        };

        let mut work_frame = rx_recycle.try_recv().unwrap_or_else(|_| DecodedFrame {
            width: 1280,
            height: 720,
            timestamp_us: 0,
            rgba: vec![0u8; 1280 * 720 * 4],
        });

        let mut frame_count = 0u32;
        let mut fps_window = Instant::now();

        while !stop_dec.load(Ordering::Relaxed) {
            let mut next_pkt = queue_dec.pop();
            if next_pkt.is_none() {
                match rx_wake_dec.recv_timeout(Duration::from_millis(50)) {
                    Ok(()) => next_pkt = queue_dec.pop(),
                    Err(crossbeam_channel::RecvTimeoutError::Timeout) => continue,
                    Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
                }
            }
            while let Some(pkt) = next_pkt {
                if stop_dec.load(Ordering::Relaxed) {
                    break;
                }
                if let Ok(true) = decoder.decode_into(&pkt.data, pkt.timestamp_us, &mut work_frame)
                {
                    frame_count += 1;
                    if fps_window.elapsed() >= Duration::from_secs(1) {
                        fps_dec.store(frame_count, Ordering::Relaxed);
                        frame_count = 0;
                        fps_window = Instant::now();
                    }

                    match tx_to_ui.try_send(work_frame) {
                        Ok(()) => {
                            let weak_ui = weak_dec.clone();
                            let surf_ui = Arc::clone(&surf_dec);
                            let rx_ui = rx_from_dec.clone();
                            let tx_rec_ui = tx_recycle.clone();
                            let stop_ui = Arc::clone(&stop_dec);
                            let fps_val = fps_dec.load(Ordering::Relaxed);
                            let rtt_val = rtt_dec.load(Ordering::Relaxed);

                            let _ = slint::invoke_from_event_loop(move || {
                                while let Ok(frame) = rx_ui.try_recv() {
                                    if !stop_ui.load(Ordering::Relaxed) {
                                        if let Some(win) = weak_ui.upgrade() {
                                            let mut s = surf_ui.lock();
                                            if let Some(img) = s.update_rgba(
                                                frame.width,
                                                frame.height,
                                                &frame.rgba,
                                            ) {
                                                win.set_stream_video_width(frame.width as i32);
                                                win.set_stream_video_height(frame.height as i32);
                                                win.set_video_frame(img);
                                                win.set_has_frame(true);
                                            }
                                            win.set_fps(fps_val as i32);
                                            win.set_latency_ms(rtt_val as i32);
                                        }
                                    }
                                    let _ = tx_rec_ui.try_send(frame);
                                }
                            });

                            work_frame = rx_recycle.try_recv().unwrap_or_else(|_| DecodedFrame {
                                width: 1280,
                                height: 720,
                                timestamp_us: 0,
                                rgba: vec![0u8; 1280 * 720 * 4],
                            });
                        }
                        Err(crossbeam_channel::TrySendError::Full(returned_frame))
                        | Err(crossbeam_channel::TrySendError::Disconnected(returned_frame)) => {
                            // Reuse buffer directly instead of reallocating ~3.68 MB when UI channel is full.
                            work_frame = returned_frame;
                        }
                    }
                }
                next_pkt = queue_dec.pop();
            }
        }
    });

    let stop_net = Arc::clone(&stop);
    let inp_net = input_sender.clone();
    let queue_net = Arc::clone(&encoded_queue);
    let dropped_net = Arc::clone(&dropped_atomic);
    let runtime_thread = std::thread::spawn(move || {
        let rt = match tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .build()
        {
            Ok(r) => r,
            Err(err) => {
                let msg = format!("Tokio runtime error: {err}");
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(win) = weak_window.upgrade() {
                        apply_session_state(&win, &SessionState::Error(msg));
                    }
                });
                return;
            }
        };

        rt.block_on(async move {
            match target {
                ClientTarget::LanUdp(target_addr) => {
                    run_lan_udp_client_loop(
                        target_addr,
                        initial_video,
                        audio_muted,
                        audio_handle,
                        weak_window,
                        stop_net,
                        inp_net,
                        queue_net,
                        tx_wake_dec,
                        rtt_atomic,
                        dropped_net,
                        file_rx,
                    )
                    .await;
                }
                ClientTarget::WebRtc {
                    signaling_url_override,
                    room,
                    pairing_code,
                    trusted_host,
                    requested_bitrate_kbps,
                    force_relay,
                    stun_only,
                } => {
                    let mut init_spec = initial_video;
                    if let Some(kbps) = requested_bitrate_kbps {
                        init_spec.bitrate_kbps = kbps;
                    }
                    run_webrtc_client_loop(
                        signaling_url_override,
                        room,
                        pairing_code,
                        trusted_host,
                        init_spec,
                        audio_muted,
                        audio_handle,
                        force_relay,
                        stun_only,
                        weak_window,
                        stop_net,
                        inp_net,
                        queue_net,
                        tx_wake_dec,
                        rtt_atomic,
                        dropped_net,
                        online_cache,
                        file_rx,
                    )
                    .await;
                }
            }
        });
    });

    ClientSessionHandle {
        stop,
        input_sender,
        file_tx,
        audio_player: Some(audio_player),
        runtime_thread: Some(runtime_thread),
        decode_thread: Some(decode_thread),
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_lan_udp_client_loop(
    target_addr: SocketAddr,
    initial_video: VideoRequestSpec,
    audio_muted: Arc<AtomicBool>,
    audio_handle: AudioPlayerHandle,
    weak_window: Weak<MainWindow>,
    stop_net: Arc<AtomicBool>,
    inp_net: InputSender,
    queue_net: Arc<LatestQueue<EncodedPacket>>,
    tx_wake_dec: crossbeam_channel::Sender<()>,
    rtt_atomic: Arc<AtomicU32>,
    dropped_net: Arc<std::sync::atomic::AtomicU64>,
    mut file_rx: tokio::sync::mpsc::UnboundedReceiver<ClientFileCmd>,
) {
    let bind_addr = SocketAddr::from(([0, 0, 0, 0], 0));
    let transport = match LanUdpTransport::bind(bind_addr, Some(target_addr)).await {
        Ok(t) => t,
        Err(err) => {
            let msg = format!("UDP bind failed: {err}");
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(win) = weak_window.upgrade() {
                    apply_session_state(&win, &SessionState::Error(msg));
                }
            });
            return;
        }
    };

    let mut recv_buf = vec![0u8; MAX_UDP_DATAGRAM_BYTES + 256];
    let mut session_id = None;
    let hello = WireMessage::Hello {
        protocol_version: 1,
        width: initial_video.width,
        height: initial_video.height,
        fps: initial_video.fps,
    };

    for attempt in 0..4 {
        if stop_net.load(Ordering::Relaxed) {
            return;
        }
        let _ = transport.send_control(&hello).await;
        let deadline = tokio::time::sleep(Duration::from_millis(500));
        tokio::pin!(deadline);

        tokio::select! {
            _ = &mut deadline => {
                tracing::debug!(session_id = "none", event = "hello_retry", attempt, "Retrying Hello");
            }
            res = transport.recv_from(&mut recv_buf) => {
                if let Ok((_from, Some(IncomingPacket::Control(WireMessage::HelloAck { accepted: true, session_id: sid })))) = res {
                    session_id = Some(sid);
                    break;
                }
            }
        }
    }

    let Some(sid) = session_id else {
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(win) = weak_window.upgrade() {
                apply_session_state(
                    &win,
                    &SessionState::Error(format!("No response from host {target_addr}")),
                );
            }
        });
        return;
    };

    tracing::info!(
        session_id = sid,
        event = "client_connected",
        host = %target_addr,
        "Connected to FastDesk Host"
    );

    let weak_conn = weak_window.clone();
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(win) = weak_conn.upgrade() {
            apply_session_state(&win, &SessionState::Connected);
            apply_connected_route(&win, "Đã kết nối (LAN UDP)", "LAN UDP");
        }
    });

    let mut reassembler = FrameReassembler::new();
    let mut ping_interval = tokio::time::interval(Duration::from_secs(1));
    let mut retry_interval = tokio::time::interval(Duration::from_millis(40));
    let mut metrics_interval = tokio::time::interval(Duration::from_secs(30));
    metrics_interval.tick().await;
    let session_start = Instant::now();
    let mut heartbeat = HeartbeatTracker::new(Duration::from_millis(3500));
    let mut metrics = MetricsAggregator::new();
    let mut last_keyframe_req = Instant::now() - Duration::from_secs(2);
    let file_peer = AsyncFileTransferPeer::new_lan(default_receive_dir());
    let (file_out_tx, mut file_out_rx) =
        tokio::sync::mpsc::unbounded_channel::<(Vec<WireMessage>, Option<FileTransferUiUpdate>)>();
    let _ = transport.send_control(&initial_video.into_wire()).await;
    let _ = transport
        .send_control(&WireMessage::SetAudioEnabled {
            enabled: !audio_muted.load(Ordering::Relaxed),
        })
        .await;

    while !stop_net.load(Ordering::Relaxed) {
        tokio::select! {
            maybe_cmd = file_rx.recv() => {
                if let Some(cmd) = maybe_cmd {
                    match cmd {
                        ClientFileCmd::SendFile(path) => {
                            apply_file_transfer_ui(&weak_window, FileTransferUiUpdate {
                                visible: true,
                                active: true,
                                awaiting_confirm: false,
                                progress: 0.0,
                                label: "Đang chuẩn bị file (tính SHA-256)...".into(),
                            });
                            let peer_clone = file_peer.clone();
                            let tx_out = file_out_tx.clone();
                            tokio::spawn(async move {
                                match peer_clone.start_send(path).await {
                                    Ok((msgs, ui)) => {
                                        let _ = tx_out.send((msgs, Some(ui)));
                                    }
                                    Err(err) => {
                                        let _ = tx_out.send((
                                            Vec::new(),
                                            Some(FileTransferUiUpdate {
                                                visible: true,
                                                active: false,
                                                awaiting_confirm: false,
                                                progress: 0.0,
                                                label: format!("Không thể gửi file: {err}"),
                                            }),
                                        ));
                                    }
                                }
                            });
                        }
                        ClientFileCmd::RespondOffer(accepted) => {
                            let peer_clone = file_peer.clone();
                            let tx_out = file_out_tx.clone();
                            tokio::spawn(async move {
                                let (msgs, ui) = peer_clone.respond_pending_offer(accepted).await;
                                let _ = tx_out.send((msgs, Some(ui)));
                            });
                        }
                        ClientFileCmd::Cancel => {
                            let peer_clone = file_peer.clone();
                            let tx_out = file_out_tx.clone();
                            tokio::spawn(async move {
                                let (msgs, ui) = peer_clone.cancel_active().await;
                                let _ = tx_out.send((msgs, Some(ui)));
                            });
                        }
                        ClientFileCmd::SetVideoMode(spec) => {
                            let _ = transport.send_control(&spec.into_wire()).await;
                        }
                        ClientFileCmd::SetAudioEnabled(enabled) => {
                            let _ = transport
                                .send_control(&WireMessage::SetAudioEnabled { enabled })
                                .await;
                        }
                    }
                }
            }
            Some((msgs, ui_opt)) = file_out_rx.recv() => {
                if let Some(ui) = ui_opt {
                    apply_file_transfer_ui(&weak_window, ui);
                }
                for m in msgs {
                    let _ = transport.send_control(&m).await;
                }
            }
            _ = metrics_interval.tick() => {
                let drops = dropped_net.swap(0, Ordering::Relaxed);
                metrics.record_drops(drops);
                let snap = metrics.snapshot_and_reset();
                tracing::info!(
                    session_id = sid,
                    event = "session_metrics",
                    fps = snap.fps,
                    rtt_ms = snap.rtt_ms,
                    bitrate_kbps = snap.bitrate_kbps,
                    dropped_frames = snap.dropped_frames,
                    ram_mb = format!("{:.1}", snap.ram_mb),
                    "Client 30s session metrics"
                );
                let weak_metrics = weak_window.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(win) = weak_metrics.upgrade() {
                        apply_session_metrics(&win, &snap);
                    }
                });
            }
            _ = inp_net.input_notify.notified() => {
                for item in inp_net.drain_ordered() {
                    match item {
                        ClientInputItem::Move { x_norm, y_norm } => {
                            let _ = transport
                                .send_control(&WireMessage::Input(InputEvent::MouseMove {
                                    x_norm,
                                    y_norm,
                                }))
                                .await;
                        }
                        ClientInputItem::Wheel { delta_x, delta_y } => {
                            let _ = transport
                                .send_control(&WireMessage::Input(InputEvent::MouseWheel {
                                    delta_x,
                                    delta_y,
                                }))
                                .await;
                        }
                        ClientInputItem::MouseButton { button, state, pos } => {
                            if let Some((x_norm, y_norm)) = pos {
                                let _ = transport
                                    .send_control(&WireMessage::Input(InputEvent::MouseMove {
                                        x_norm,
                                        y_norm,
                                    }))
                                    .await;
                            }
                            inp_net.enqueue_lan_reliable(InputEvent::MouseButton { button, state });
                        }
                        ClientInputItem::Key(ev) | ClientInputItem::RawReliable(ev) => {
                            inp_net.enqueue_lan_reliable(ev);
                        }
                        ClientInputItem::GamepadUnreliable(ev) => {
                            let _ = transport.send_control(&WireMessage::Input(ev)).await;
                        }
                    }
                }
                let to_send: Vec<(u32, InputEvent)> = {
                    let mut pending = inp_net.pending_reliable.lock();
                    let now = Instant::now();
                    let mut batch = Vec::new();
                    for item in pending.iter_mut() {
                        if item.retries_left > 0 && now.duration_since(item.last_sent) >= Duration::from_millis(40) {
                            item.last_sent = now;
                            item.retries_left -= 1;
                            batch.push((item.seq, item.event.clone()));
                        }
                    }
                    pending.retain(|item| item.retries_left > 0);
                    batch
                };
                for (seq, event) in to_send {
                    let _ = transport
                        .send_control(&WireMessage::ReliableInput { seq, event })
                        .await;
                }
            }
            _ = retry_interval.tick() => {
                let to_retry: Vec<(u32, InputEvent)> = {
                    let mut pending = inp_net.pending_reliable.lock();
                    let now = Instant::now();
                    let mut batch = Vec::new();
                    for item in pending.iter_mut() {
                        if item.retries_left > 0 && now.duration_since(item.last_sent) >= Duration::from_millis(40) {
                            item.last_sent = now;
                            item.retries_left -= 1;
                            batch.push((item.seq, item.event.clone()));
                        }
                    }
                    pending.retain(|item| item.retries_left > 0);
                    batch
                };
                for (seq, event) in to_retry {
                    let _ = transport
                        .send_control(&WireMessage::ReliableInput { seq, event })
                        .await;
                }
            }
            _ = ping_interval.tick() => {
                if heartbeat.is_timed_out() {
                    tracing::warn!(session_id = sid, event = "host_timeout", "Lost connection to host (>3.5s)");
                    let weak_err = weak_window.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(win) = weak_err.upgrade() {
                            apply_session_state(&win, &SessionState::Error("Host connection lost (>3s)".into()));
                        }
                    });
                    break;
                }
                let ts = session_start.elapsed().as_micros() as u64;
                let _ = transport.send_control(&WireMessage::Ping { timestamp_us: ts }).await;
            }
            recv_res = transport.recv_from(&mut recv_buf) => {
                let Ok((_from, Some(pkt))) = recv_res else {
                    continue;
                };
                heartbeat.mark_rx();

                match pkt {
                    IncomingPacket::VideoChunk { header, payload } => {
                        match reassembler.push_chunk(header, payload) {
                            ReassembleStatus::Complete { timestamp_us, data, .. } => {
                                metrics.record_frame(data.len());
                                if queue_net.push_latest(EncodedPacket {
                                    timestamp_us,
                                    data: data.to_vec(),
                                }) {
                                    dropped_net.fetch_add(1, Ordering::Relaxed);
                                }
                                let _ = tx_wake_dec.try_send(());
                            }
                            ReassembleStatus::DroppedAskKeyframe => {
                                dropped_net.fetch_add(1, Ordering::Relaxed);
                                if last_keyframe_req.elapsed() >= Duration::from_millis(500) {
                                    last_keyframe_req = Instant::now();
                                    let _ = transport.send_control(&WireMessage::RequestKeyframe).await;
                                }
                            }
                            ReassembleStatus::Pending | ReassembleStatus::Ignored => {}
                        }
                    }
                    IncomingPacket::Control(WireMessage::Pong { timestamp_us }) => {
                        let now_us = session_start.elapsed().as_micros() as u64;
                        let rtt = (now_us.saturating_sub(timestamp_us) / 1000) as u32;
                        rtt_atomic.store(rtt, Ordering::Relaxed);
                        metrics.set_rtt_ms(rtt);
                    }
                    IncomingPacket::Control(WireMessage::InputAck { seq }) => {
                        inp_net.pending_reliable.lock().retain(|item| item.seq != seq);
                    }
                    IncomingPacket::Control(WireMessage::HostDesktopState { uac_active, .. }) => {
                        let weak_uac = weak_window.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(win) = weak_uac.upgrade() {
                                win.set_uac_prompt_active(uac_active);
                            }
                        });
                    }
                    IncomingPacket::Control(WireMessage::AudioFrame {
                        seq,
                        sample_rate,
                        channels,
                        pred_l,
                        idx_l,
                        pred_r,
                        idx_r,
                        data,
                    }) => {
                        audio_handle.push(EncodedAudioChunk {
                            seq,
                            sample_rate,
                            channels,
                            pred_l,
                            idx_l,
                            pred_r,
                            idx_r,
                            data,
                        });
                    }
                    IncomingPacket::Control(WireMessage::Disconnect) => {
                        let weak_disc = weak_window.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(win) = weak_disc.upgrade() {
                                apply_session_state(&win, &SessionState::Disconnected);
                            }
                        });
                        break;
                    }
                    IncomingPacket::Control(other) => {
                        let peer_clone = file_peer.clone();
                        let tx_out = file_out_tx.clone();
                        tokio::spawn(async move {
                            if let Some((replies, ui_opt)) = peer_clone.handle_message(other).await {
                                let _ = tx_out.send((replies, ui_opt));
                            }
                        });
                    }
                }
            }
        }
    }

    let _ = transport.send_control(&WireMessage::Disconnect).await;
    let _ = transport.send_control(&WireMessage::Disconnect).await;
}

#[allow(clippy::too_many_arguments)]
async fn run_webrtc_client_loop(
    signaling_url_override: Option<String>,
    room: String,
    pairing_code: String,
    trusted_host: Option<TrustedHost>,
    initial_video: VideoRequestSpec,
    audio_muted: Arc<AtomicBool>,
    audio_handle: AudioPlayerHandle,
    force_relay: bool,
    stun_only: bool,
    weak_window: Weak<MainWindow>,
    stop_net: Arc<AtomicBool>,
    inp_net: InputSender,
    queue_net: Arc<LatestQueue<EncodedPacket>>,
    tx_wake_dec: crossbeam_channel::Sender<()>,
    rtt_atomic: Arc<AtomicU32>,
    dropped_net: Arc<std::sync::atomic::AtomicU64>,
    online_cache: Arc<Mutex<HashMap<String, bool>>>,
    mut file_rx: tokio::sync::mpsc::UnboundedReceiver<ClientFileCmd>,
) {
    let mut runtime_cfg = match LocalRuntimeConfig::load(None) {
        Ok(c) => c,
        Err(err) => {
            let msg = format!("Config load failed: {err}");
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(win) = weak_window.upgrade() {
                    apply_session_state(&win, &SessionState::Error(msg));
                }
            });
            return;
        }
    };
    if stun_only {
        runtime_cfg.disable_turn();
        tracing::info!(
            session_id = "ice_diag",
            event = "ice_stun_only_enabled",
            "--stun-only enabled; ignoring all TURN servers"
        );
    }

    let sig_base = signaling_url_override.unwrap_or_else(|| runtime_cfg.signaling_url.clone());
    if sig_base.trim().is_empty() {
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(win) = weak_window.upgrade() {
                apply_session_state(
                    &win,
                    &SessionState::Error("Missing signaling URL (pass --signaling-url or configure config.local.toml)".into()),
                );
            }
        });
        return;
    }

    let loopback_only = sig_base.contains("127.0.0.1") || sig_base.contains("localhost");
    let ifaces = enumerate_network_interfaces();
    let udp_addrs = select_ice_bind_addrs(&ifaces, loopback_only);
    tracing::info!(
        session_id = "ice_diag",
        event = "ice_bind_addrs",
        count = udp_addrs.len(),
        addrs = ?udp_addrs,
        "Selected Client ICE UDP bind addresses"
    );

    let client_id = load_or_create_persistent_identity();
    let device_name = local_device_name();
    let ws_url = build_room_ws_url(&sig_base, &room, "client");
    let mut signaling = match SignalingClient::connect(&ws_url).await {
        Ok(s) => s,
        Err(err) => {
            let msg = format!("Signaling connect failed: {err}");
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(win) = weak_window.upgrade() {
                    apply_session_state(&win, &SessionState::Error(msg));
                }
            });
            return;
        }
    };

    let (send_code, send_auth_token) = if let Some(ref th) = trusted_host {
        let tok = build_trusted_auth_token(
            &client_id,
            &room,
            &th.pubkey_hex,
            &th.auth_token,
            current_unix_secs(),
        );
        (String::new(), tok)
    } else {
        (pairing_code, String::new())
    };

    if let Err(err) = signaling
        .send(&SignalingMessage::PairRequest {
            device_id: client_id.device_id(),
            device_name,
            client_pubkey_hex: client_id.public_key_hex(),
            pairing_code: send_code,
            auth_token: send_auth_token,
        })
        .await
    {
        let msg = format!("PairRequest failed: {err}");
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(win) = weak_window.upgrade() {
                apply_session_state(&win, &SessionState::Error(msg));
            }
        });
        return;
    }

    let mut host_pubkey = None;
    let (offer_sdp, offer_sig) = loop {
        if stop_net.load(Ordering::Relaxed) {
            return;
        }
        match signaling.recv().await {
            Ok(Some(SignalingMessage::PairResult {
                accepted: true,
                host_pubkey_hex,
                ..
            })) => {
                if let Some(ref th) = trusted_host {
                    let expected_pk = th.pubkey_hex.trim().to_ascii_lowercase();
                    let actual_pk = host_pubkey_hex.trim().to_ascii_lowercase();
                    if expected_pk != actual_pk {
                        let w_err = weak_window.clone();
                        let room_fallback = room.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(win) = w_err.upgrade() {
                                win.set_room_id(room_fallback.into());
                                win.set_pairing_code("".into());
                                apply_session_state(
                                    &win,
                                    &SessionState::Error(
                                        "Định danh Host không khớp thiết bị đã tin cậy — vui lòng nhập mã 6 số nếu bạn chắc chắn muốn kết nối".into(),
                                    ),
                                );
                            }
                        });
                        return;
                    }
                }
                host_pubkey = Some(host_pubkey_hex);
            }
            Ok(Some(SignalingMessage::PairResult {
                accepted: false,
                reason,
                ..
            })) => {
                let msg = format!("Pairing rejected: {reason}");
                let w_err = weak_window.clone();
                let was_trusted_attempt = trusted_host.is_some();
                let room_fallback = room.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(win) = w_err.upgrade() {
                        if was_trusted_attempt {
                            win.set_room_id(room_fallback.into());
                            win.set_pairing_code("".into());
                        }
                        apply_session_state(&win, &SessionState::Error(msg));
                    }
                });
                return;
            }
            Ok(Some(SignalingMessage::Offer { sdp, dtls_sig_hex })) => {
                if let Some(hp) = host_pubkey.take() {
                    break (hp, (sdp, dtls_sig_hex));
                }
            }
            Ok(Some(SignalingMessage::Error { message })) => {
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(win) = weak_window.upgrade() {
                        apply_session_state(&win, &SessionState::Error(message));
                    }
                });
                return;
            }
            Ok(None) => {
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(win) = weak_window.upgrade() {
                        apply_session_state(&win, &SessionState::Error("Signaling closed".into()));
                    }
                });
                return;
            }
            Err(err) => {
                let msg = format!("Signaling receive failed: {err}");
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(win) = weak_window.upgrade() {
                        apply_session_state(&win, &SessionState::Error(msg));
                    }
                });
                return;
            }
            Ok(Some(_)) => {}
        }
    };

    let (offer_sdp_str, offer_sig_str) = offer_sig;
    let host_pubkey_str = offer_sdp;
    let transport = match WebRtcTransport::new(&runtime_cfg, force_relay, udp_addrs).await {
        Ok(t) => Arc::new(t),
        Err(err) => {
            let msg = format!("WebRTC init failed: {err}");
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(win) = weak_window.upgrade() {
                    apply_session_state(&win, &SessionState::Error(msg));
                }
            });
            return;
        }
    };

    let route = match transport
        .establish_as_answerer(
            &mut signaling,
            &client_id,
            &host_pubkey_str,
            &offer_sdp_str,
            &offer_sig_str,
            Duration::from_secs(30),
        )
        .await
    {
        Ok(r) => r,
        Err(err) => {
            tracing::error!(
                session_id = "ice_diag",
                event = "ice_handshake_failed",
                error = %err,
                "WebRTC Client handshake failed"
            );
            let msg = format!("WebRTC handshake failed: {err}");
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(win) = weak_window.upgrade() {
                    apply_session_state(&win, &SessionState::Error(msg));
                }
            });
            let _ = transport.close().await;
            return;
        }
    };

    let session_id = 1u64;
    tracing::info!(
        session_id,
        event = "client_webrtc_connected",
        room = %room,
        route = %route.display_summary(),
        "Connected to FastDesk Host over WebRTC H.264"
    );

    let (route_status, route_short) = match route.mode {
        ConnectionMode::DirectP2P => ("Đã kết nối (Direct P2P)", "Direct P2P"),
        ConnectionMode::Relay => ("Đã kết nối (Relay)", "Relay"),
        ConnectionMode::Unknown => ("Đã kết nối", "WebRTC"),
    };

    let weak_conn = weak_window.clone();
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(win) = weak_conn.upgrade() {
            apply_session_state(&win, &SessionState::Connected);
            apply_connected_route(&win, route_status, route_short);
        }
    });

    let video_notify = transport.video_notify_handle();
    let mut ping_interval = tokio::time::interval(Duration::from_secs(1));
    let mut retry_interval = tokio::time::interval(Duration::from_millis(40));
    let mut metrics_interval = tokio::time::interval(Duration::from_secs(30));
    metrics_interval.tick().await;
    let session_start = Instant::now();
    let mut heartbeat = HeartbeatTracker::new(Duration::from_secs(6));
    let mut metrics = MetricsAggregator::new();
    let mut prev_transport_drops = 0u64;
    let mut pending_video_mode = Some(initial_video);
    let mut pending_audio_enabled = Some(!audio_muted.load(Ordering::Relaxed));
    let file_peer = AsyncFileTransferPeer::new(default_receive_dir());
    let (file_out_tx, mut file_out_rx) =
        tokio::sync::mpsc::unbounded_channel::<(Vec<WireMessage>, Option<FileTransferUiUpdate>)>();
    if transport.input_channels_ready() {
        if let Some(spec) = pending_video_mode {
            if transport.send_control(&spec.into_wire()).await.is_ok() {
                pending_video_mode = None;
            }
        }
        if let Some(en) = pending_audio_enabled {
            if transport
                .send_control(&WireMessage::SetAudioEnabled { enabled: en })
                .await
                .is_ok()
            {
                pending_audio_enabled = None;
            }
        }
    }

    while !stop_net.load(Ordering::Relaxed) {
        while let Some(frame) = transport.pop_video_frame() {
            heartbeat.mark_rx();
            metrics.record_frame(frame.data.len());
            if queue_net.push_latest(EncodedPacket {
                timestamp_us: session_start.elapsed().as_micros() as u64,
                data: frame.data,
            }) {
                dropped_net.fetch_add(1, Ordering::Relaxed);
            }
            let _ = tx_wake_dec.try_send(());
        }

        tokio::select! {
            _ = video_notify.notified() => {}
            maybe_cmd = file_rx.recv() => {
                if let Some(cmd) = maybe_cmd {
                    match cmd {
                        ClientFileCmd::SendFile(path) => {
                            apply_file_transfer_ui(&weak_window, FileTransferUiUpdate {
                                visible: true,
                                active: true,
                                awaiting_confirm: false,
                                progress: 0.0,
                                label: "Đang chuẩn bị file (tính SHA-256)...".into(),
                            });
                            let peer_clone = file_peer.clone();
                            let tx_out = file_out_tx.clone();
                            tokio::spawn(async move {
                                match peer_clone.start_send(path).await {
                                    Ok((msgs, ui)) => {
                                        let _ = tx_out.send((msgs, Some(ui)));
                                    }
                                    Err(err) => {
                                        let _ = tx_out.send((
                                            Vec::new(),
                                            Some(FileTransferUiUpdate {
                                                visible: true,
                                                active: false,
                                                awaiting_confirm: false,
                                                progress: 0.0,
                                                label: format!("Không thể gửi file: {err}"),
                                            }),
                                        ));
                                    }
                                }
                            });
                        }
                        ClientFileCmd::RespondOffer(accepted) => {
                            let peer_clone = file_peer.clone();
                            let tx_out = file_out_tx.clone();
                            tokio::spawn(async move {
                                let (msgs, ui) = peer_clone.respond_pending_offer(accepted).await;
                                let _ = tx_out.send((msgs, Some(ui)));
                            });
                        }
                        ClientFileCmd::Cancel => {
                            let peer_clone = file_peer.clone();
                            let tx_out = file_out_tx.clone();
                            tokio::spawn(async move {
                                let (msgs, ui) = peer_clone.cancel_active().await;
                                let _ = tx_out.send((msgs, Some(ui)));
                            });
                        }
                        ClientFileCmd::SetVideoMode(spec) => {
                            if !transport.input_channels_ready()
                                || transport.send_control(&spec.into_wire()).await.is_err()
                            {
                                pending_video_mode = Some(spec);
                            }
                        }
                        ClientFileCmd::SetAudioEnabled(enabled) => {
                            if !transport.input_channels_ready()
                                || transport
                                    .send_control(&WireMessage::SetAudioEnabled { enabled })
                                    .await
                                    .is_err()
                            {
                                pending_audio_enabled = Some(enabled);
                            }
                        }
                    }
                }
            }
            Some((msgs, ui_opt)) = file_out_rx.recv() => {
                if let Some(ui) = ui_opt {
                    apply_file_transfer_ui(&weak_window, ui);
                }
                for m in msgs {
                    if let Err(err) = transport.send_control(&m).await {
                        apply_file_transfer_ui(&weak_window, FileTransferUiUpdate {
                            visible: true,
                            active: false,
                            awaiting_confirm: false,
                            progress: 0.0,
                            label: format!("Lỗi gửi file: {err}"),
                        });
                        break;
                    }
                }
            }
            _ = metrics_interval.tick() => {
                let drops = dropped_net.swap(0, Ordering::Relaxed);
                let total_t_drops = transport.video_dropped_frames();
                let t_delta = total_t_drops.saturating_sub(prev_transport_drops);
                prev_transport_drops = total_t_drops;
                metrics.record_drops(drops + t_delta);
                let snap = metrics.snapshot_and_reset();
                tracing::info!(
                    session_id,
                    event = "session_metrics",
                    fps = snap.fps,
                    rtt_ms = snap.rtt_ms,
                    bitrate_kbps = snap.bitrate_kbps,
                    dropped_frames = snap.dropped_frames,
                    ram_mb = format!("{:.1}", snap.ram_mb),
                    "WebRTC Client 30s session metrics"
                );
                let weak_metrics = weak_window.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(win) = weak_metrics.upgrade() {
                        apply_session_metrics(&win, &snap);
                    }
                });
            }
            _ = inp_net.input_notify.notified() => {
                for item in inp_net.drain_ordered() {
                    match item {
                        ClientInputItem::Move { x_norm, y_norm } => {
                            let _ = transport
                                .send_control(&WireMessage::Input(InputEvent::MouseMove {
                                    x_norm,
                                    y_norm,
                                }))
                                .await;
                        }
                        ClientInputItem::Wheel { delta_x, delta_y } => {
                            let _ = transport
                                .send_control(&WireMessage::Input(InputEvent::MouseWheel {
                                    delta_x,
                                    delta_y,
                                }))
                                .await;
                        }
                        ClientInputItem::MouseButton { button, state, pos } => {
                            // Sent directly over ordered reliable DataChannel with pos bundled;
                            // no 40ms PendingReliable retry needed over WebRTC SCTP reliable stream.
                            let _ = transport.send_mouse_button_at(button, state, pos).await;
                        }
                        ClientInputItem::Key(ev) | ClientInputItem::GamepadUnreliable(ev) => {
                            let _ = transport.send_control(&WireMessage::Input(ev)).await;
                        }
                        ClientInputItem::RawReliable(event) => {
                            let seq = inp_net.next_seq.fetch_add(1, Ordering::Relaxed);
                            let _ = transport
                                .send_control(&WireMessage::ReliableInput { seq, event })
                                .await;
                        }
                    }
                }
            }
            _ = retry_interval.tick() => {
                if transport.input_channels_ready() {
                    if let Some(spec) = pending_video_mode {
                        if transport.send_control(&spec.into_wire()).await.is_ok() {
                            pending_video_mode = None;
                        }
                    }
                    if let Some(en) = pending_audio_enabled {
                        if transport
                            .send_control(&WireMessage::SetAudioEnabled { enabled: en })
                            .await
                            .is_ok()
                        {
                            pending_audio_enabled = None;
                        }
                    }
                }
            }
            _ = ping_interval.tick() => {
                if heartbeat.is_timed_out() {
                    tracing::warn!(session_id, event = "host_timeout", "Lost WebRTC connection to host (>6s)");
                    let weak_err = weak_window.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(win) = weak_err.upgrade() {
                            apply_session_state(&win, &SessionState::Error("Host connection lost (>6s)".into()));
                        }
                    });
                    break;
                }
                let ts = session_start.elapsed().as_micros() as u64;
                let _ = transport.send_control(&WireMessage::Ping { timestamp_us: ts }).await;
            }
            maybe_ctrl = transport.recv_control() => {
                let Some(msg) = maybe_ctrl else {
                    let weak_disc = weak_window.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(win) = weak_disc.upgrade() {
                            apply_session_state(&win, &SessionState::Disconnected);
                        }
                    });
                    break;
                };
                heartbeat.mark_rx();
                match msg {
                    WireMessage::Pong { timestamp_us } => {
                        let now_us = session_start.elapsed().as_micros() as u64;
                        let rtt = (now_us.saturating_sub(timestamp_us) / 1000) as u32;
                        rtt_atomic.store(rtt, Ordering::Relaxed);
                        metrics.set_rtt_ms(rtt);
                    }
                    WireMessage::InputAck { seq } => {
                        inp_net.pending_reliable.lock().retain(|item| item.seq != seq);
                    }
                    WireMessage::TrustGrant {
                        host_device_id,
                        host_name,
                        host_pubkey_hex,
                        room_id,
                        issued_token,
                        host_mac,
                    } => {
                        let pubkey_matches = host_pubkey_hex
                            .trim()
                            .eq_ignore_ascii_case(host_pubkey_str.trim());
                        let id_matches = verify_device_id_matches_pubkey(&host_device_id, &host_pubkey_hex)
                            .unwrap_or(false);
                        if pubkey_matches && id_matches && !issued_token.is_empty() {
                            let clean_name = if host_name.trim().is_empty() {
                                format!("Host-{}", &host_device_id[..6.min(host_device_id.len())])
                            } else {
                                host_name.trim().to_string()
                            };
                            let valid_mac = host_mac.filter(|m| parse_mac_address(m).is_ok());
                            let mut store = KeyringTrustStore::default();
                            if let Err(err) = store.store_trusted_host(TrustedHost {
                                device_id: host_device_id.clone(),
                                name: clean_name,
                                pubkey_hex: host_pubkey_hex,
                                room_id,
                                auth_token: issued_token,
                                mac_address: valid_mac,
                            }) {
                                tracing::warn!(session_id, event = "client_store_trusted_host_failed", error = %err, "Failed saving trusted host");
                            } else {
                                tracing::info!(session_id, event = "trusted_host_saved", host_id = %host_device_id, "Saved trusted Host to KeyringTrustStore");
                                online_cache.lock().insert(host_device_id, true);
                                let rows = load_trusted_host_rows(&online_cache.lock(), false);
                                let weak_trust_ui = weak_window.clone();
                                let _ = slint::invoke_from_event_loop(move || {
                                    if let Some(win) = weak_trust_ui.upgrade() {
                                        set_trusted_hosts_model(&win, rows);
                                    }
                                });
                            }
                        } else {
                            tracing::warn!(
                                session_id,
                                event = "trust_grant_rejected_mismatch",
                                "Ignored TrustGrant with mismatched Host pubkey or device_id"
                            );
                        }
                    }
                    WireMessage::HostNetworkInfo {
                        host_device_id,
                        host_mac,
                    } => {
                        let id_matches = verify_device_id_matches_pubkey(&host_device_id, &host_pubkey_str)
                            .unwrap_or(false);
                        if id_matches && parse_mac_address(&host_mac).is_ok() {
                            let mut store = KeyringTrustStore::default();
                            if let Ok(Some(mut existing)) = store.get_trusted_host(&host_device_id) {
                                if existing.mac_address.as_deref() != Some(host_mac.as_str()) {
                                    existing.mac_address = Some(host_mac);
                                    if store.store_trusted_host(existing).is_ok() {
                                        let rows = load_trusted_host_rows(&online_cache.lock(), false);
                                        let w = weak_window.clone();
                                        let _ = slint::invoke_from_event_loop(move || {
                                            if let Some(win) = w.upgrade() {
                                                set_trusted_hosts_model(&win, rows);
                                            }
                                        });
                                    }
                                }
                            }
                        }
                    }
                    WireMessage::HostDesktopState { uac_active, .. } => {
                        let weak_uac = weak_window.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(win) = weak_uac.upgrade() {
                                win.set_uac_prompt_active(uac_active);
                            }
                        });
                    }
                    WireMessage::AudioFrame {
                        seq,
                        sample_rate,
                        channels,
                        pred_l,
                        idx_l,
                        pred_r,
                        idx_r,
                        data,
                    } => {
                        audio_handle.push(EncodedAudioChunk {
                            seq,
                            sample_rate,
                            channels,
                            pred_l,
                            idx_l,
                            pred_r,
                            idx_r,
                            data,
                        });
                    }
                    WireMessage::Disconnect => {
                        let weak_disc = weak_window.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(win) = weak_disc.upgrade() {
                                apply_session_state(&win, &SessionState::Disconnected);
                            }
                        });
                        break;
                    }
                    other => {
                        let peer_clone = file_peer.clone();
                        let tx_out = file_out_tx.clone();
                        tokio::spawn(async move {
                            if let Some((replies, ui_opt)) = peer_clone.handle_message(other).await {
                                let _ = tx_out.send((replies, ui_opt));
                            }
                        });
                    }
                }
            }
        }
    }

    inp_net.release_held_inputs();
    for item in inp_net.drain_ordered() {
        if let ClientInputItem::MouseButton {
            button,
            state: ButtonState::Released,
            pos,
        } = item
        {
            let _ = transport
                .send_mouse_button_at(button, ButtonState::Released, pos)
                .await;
        }
    }
    let _ = transport.send_control(&WireMessage::Disconnect).await;
    let _ = transport.close().await;
}

fn parse_connect_target(raw: &str) -> Result<ClientTarget, String> {
    let trimmed = raw.trim();
    if let Ok(addr) = trimmed.parse::<SocketAddr>() {
        return Ok(ClientTarget::LanUdp(addr));
    }

    if let Some(rest) = trimmed.strip_prefix("webrtc://") {
        let (room_part, query) = rest.split_once('?').unwrap_or((rest, ""));
        let room = if room_part.trim().is_empty() {
            "fastdesk-task4".to_string()
        } else {
            room_part.trim().to_string()
        };
        let mut code = String::new();
        for pair in query.split('&') {
            if let Some(("code", v)) = pair.split_once('=') {
                code = v.trim().to_string();
            }
        }
        return Ok(ClientTarget::WebRtc {
            signaling_url_override: None,
            room,
            pairing_code: code,
            trusted_host: None,
            requested_bitrate_kbps: None,
            force_relay: false,
            stun_only: false,
        });
    }

    if trimmed.starts_with("ws://") || trimmed.starts_with("wss://") {
        let (base, query) = trimmed.split_once('?').unwrap_or((trimmed, ""));
        let mut room = "fastdesk-task4".to_string();
        let mut code = String::new();
        for pair in query.split('&') {
            if let Some((k, v)) = pair.split_once('=') {
                if k == "room" && !v.trim().is_empty() {
                    room = v.trim().to_string();
                } else if k == "code" {
                    code = v.trim().to_string();
                }
            }
        }
        return Ok(ClientTarget::WebRtc {
            signaling_url_override: Some(base.to_string()),
            room,
            pairing_code: code,
            trusted_host: None,
            requested_bitrate_kbps: None,
            force_relay: false,
            stun_only: false,
        });
    }

    Err(format!(
        "Invalid target '{trimmed}': expected IP:PORT (LAN UDP), ws://host/ws?room=...&code=..., or webrtc://room?code=..."
    ))
}

fn cli_value(args: &[String], flag: &str) -> Option<String> {
    args.windows(2).find(|w| w[0] == flag).map(|w| w[1].clone())
}

fn main() -> Result<()> {
    init_tracing("fastdesk-client");
    let ifaces = enumerate_network_interfaces();
    log_startup_network_interfaces("fastdesk-client", &ifaces);

    let args: Vec<String> = std::env::args().collect();
    let cli_webrtc = args.iter().any(|a| a == "--webrtc");
    let cli_stun_only = args.iter().any(|a| a == "--stun-only");
    let cli_force_relay = args.iter().any(|a| a == "--force-relay");
    let cli_enable_input = args.iter().any(|a| a == "--enable-input");
    let cli_signaling_url = cli_value(&args, "--signaling-url");
    let cli_bitrate_kbps = cli_value(&args, "--bitrate-kbps")
        .and_then(|v| v.parse::<u32>().ok())
        .map(|kbps| clamp_video_bitrate_bps(kbps.saturating_mul(1000)) / 1000);
    let cli_nat_probe = args.iter().any(|a| a == "--nat-probe");

    if cli_nat_probe {
        let cfg = LocalRuntimeConfig::load(None).unwrap_or_default();
        if let Err(err) = probe_nat_mapping(&cfg.stun_urls) {
            tracing::warn!(session_id = "ice_diag", event = "nat_probe_failed", error = %err, "NAT probe failed");
            eprintln!("NAT probe failed: {err}");
        }
        if !cli_webrtc {
            return Ok(());
        }
    }

    let window = MainWindow::new()?;
    let _log_timer = wire_log_drawer(&window);
    window.set_active_page("client".into());
    window.set_can_go_home(true);
    window.set_client_video_mode_index(VideoModePreset::Fhd1080p60.to_index());
    window.set_client_bitrate_index(
        cli_bitrate_kbps
            .map(index_from_bitrate_kbps)
            .unwrap_or_else(|| index_from_bitrate_kbps(12000)),
    );
    window.set_audio_enabled(true);
    window.set_remote_control_enabled(cli_enable_input);
    let remote_control_shared = Arc::new(AtomicBool::new(cli_enable_input));
    let audio_muted = Arc::new(AtomicBool::new(false));
    apply_session_state(&window, &SessionState::Disconnected);

    let active_host = wire_host_ui(
        &window,
        ifaces,
        cli_signaling_url.clone(),
        cli_force_relay,
        cli_stun_only,
    );

    let surface = Arc::new(Mutex::new(VideoSurface::new(1920, 1080)));
    let active_session = Arc::new(Mutex::new(Option::<ClientSessionHandle>::None));
    let online_cache = Arc::new(Mutex::new(HashMap::<String, bool>::new()));
    let probing_flag = Arc::new(AtomicBool::new(false));
    set_trusted_hosts_model(&window, load_trusted_host_rows(&online_cache.lock(), false));
    if !cli_webrtc {
        spawn_probe_trusted_hosts(
            window.as_weak(),
            Arc::clone(&online_cache),
            Arc::clone(&probing_flag),
            Arc::clone(&active_session),
            cli_signaling_url.clone(),
        );
    }

    let weak_nav_home = window.as_weak();
    window.on_navigate_home(move || {
        if let Some(win) = weak_nav_home.upgrade() {
            win.set_active_page("client".into());
            win.set_error_message("".into());
            if !win.get_is_connecting() && !win.get_host_running() {
                win.set_status_code("idle".into());
                win.set_status_label("Chưa kết nối".into());
            }
        }
    });

    let weak_nav_host = window.as_weak();
    window.on_navigate_host(move || {
        if let Some(win) = weak_nav_host.upgrade() {
            win.set_active_page("host".into());
            win.set_error_message("".into());
        }
    });

    let weak_nav_client = window.as_weak();
    let probe_cache_nav = Arc::clone(&online_cache);
    let probe_flag_nav = Arc::clone(&probing_flag);
    let sess_nav_client = Arc::clone(&active_session);
    let sig_nav_client = cli_signaling_url.clone();
    window.on_navigate_client(move || {
        if let Some(win) = weak_nav_client.upgrade() {
            win.set_active_page("client".into());
            win.set_error_message("".into());
            win.set_wol_notice("".into());
            spawn_probe_trusted_hosts(
                weak_nav_client.clone(),
                Arc::clone(&probe_cache_nav),
                Arc::clone(&probe_flag_nav),
                Arc::clone(&sess_nav_client),
                sig_nav_client.clone(),
            );
        }
    });

    let weak_wake = window.as_weak();
    window.on_wake_trusted_requested(move |device_id| {
        let Some(win) = weak_wake.upgrade() else {
            return;
        };
        let store = KeyringTrustStore::default();
        let Ok(Some(host)) = store.get_trusted_host(device_id.as_str()) else {
            apply_session_state(
                &win,
                &SessionState::Error("Không tìm thấy thiết bị tin cậy này".into()),
            );
            return;
        };
        let Some(mac) = host.mac_address.as_deref().filter(|s| !s.trim().is_empty()) else {
            apply_session_state(
                &win,
                &SessionState::Error(
                    "Thiết bị này chưa lưu địa chỉ MAC — hãy kết nối 1 lần khi Host đang bật để tự đồng bộ MAC".into(),
                ),
            );
            return;
        };
        match send_wol_magic_packet(mac) {
            Ok(()) => {
                win.set_error_message("".into());
                win.set_wol_notice(
                    format!(
                        "Đã gửi gói Wake-on-LAN tới {} (MAC: {}). Chờ máy bật rồi bấm Làm mới hoặc Kết nối.",
                        host.name, mac
                    )
                    .into(),
                );
            }
            Err(err) => {
                win.set_wol_notice("".into());
                apply_session_state(&win, &SessionState::Error(format!("Wake-on-LAN lỗi: {err}")));
            }
        }
    });

    let weak_refresh = window.as_weak();
    let probe_cache_ref = Arc::clone(&online_cache);
    let probe_flag_ref = Arc::clone(&probing_flag);
    let sess_ref = Arc::clone(&active_session);
    let sig_ref = cli_signaling_url.clone();
    window.on_refresh_trusted_requested(move || {
        spawn_probe_trusted_hosts(
            weak_refresh.clone(),
            Arc::clone(&probe_cache_ref),
            Arc::clone(&probe_flag_ref),
            Arc::clone(&sess_ref),
            sig_ref.clone(),
        );
    });

    let weak_remove = window.as_weak();
    let remove_cache = Arc::clone(&online_cache);
    window.on_remove_trusted_requested(move |device_id| {
        let mut store = KeyringTrustStore::default();
        if let Err(err) = store.remove_trusted_host(device_id.as_str()) {
            tracing::warn!(session_id = "auth", event = "remove_trusted_host_failed", error = %err, "Failed removing trusted host");
            return;
        }
        remove_cache.lock().remove(device_id.as_str());
        let rows = load_trusted_host_rows(&remove_cache.lock(), false);
        if let Some(win) = weak_remove.upgrade() {
            set_trusted_hosts_model(&win, rows);
        }
    });

    let weak_lan = window.as_weak();
    let sess_lan = Arc::clone(&active_session);
    let surf_lan = Arc::clone(&surface);
    let cache_lan = Arc::clone(&online_cache);
    let aud_lan = Arc::clone(&audio_muted);
    let sig_override_lan = cli_signaling_url.clone();
    window.on_connect_lan_requested(move |addr_text| {
        let Some(win) = weak_lan.upgrade() else {
            return;
        };
        let raw = addr_text.to_string();
        match parse_connect_target(&raw) {
            Ok(mut target) => {
                if let ClientTarget::WebRtc {
                    ref mut stun_only,
                    ref mut force_relay,
                    ref mut signaling_url_override,
                    ref mut requested_bitrate_kbps,
                    ..
                } = target
                {
                    *stun_only = cli_stun_only;
                    *force_relay = cli_force_relay;
                    if signaling_url_override.is_none() {
                        *signaling_url_override = sig_override_lan.clone();
                    }
                    *requested_bitrate_kbps = cli_bitrate_kbps;
                }
                if let Some(old) = sess_lan.lock().take() {
                    old.shutdown_async();
                }
                let video_spec = VideoRequestSpec::from_ui(&win, cli_bitrate_kbps);
                apply_session_state(&win, &SessionState::Connecting);
                let handle = start_client_session(
                    target,
                    video_spec,
                    Arc::clone(&aud_lan),
                    weak_lan.clone(),
                    Arc::clone(&surf_lan),
                    Arc::clone(&cache_lan),
                );
                *sess_lan.lock() = Some(handle);
            }
            Err(err) => {
                apply_session_state(&win, &SessionState::Error(err));
            }
        }
    });

    let weak_trusted_conn = window.as_weak();
    let sess_trusted = Arc::clone(&active_session);
    let surf_trusted = Arc::clone(&surface);
    let cache_trusted = Arc::clone(&online_cache);
    let aud_trusted = Arc::clone(&audio_muted);
    let sig_trusted = cli_signaling_url.clone();
    window.on_connect_trusted_requested(move |device_id| {
        let Some(win) = weak_trusted_conn.upgrade() else {
            return;
        };
        let store = KeyringTrustStore::default();
        let Ok(Some(th)) = store.get_trusted_host(device_id.as_str()) else {
            apply_session_state(
                &win,
                &SessionState::Error("Không tìm thấy thiết bị tin cậy này".into()),
            );
            set_trusted_hosts_model(&win, load_trusted_host_rows(&cache_trusted.lock(), false));
            return;
        };
        if let Some(old) = sess_trusted.lock().take() {
            old.shutdown_async();
        }
        win.set_room_id(th.room_id.clone().into());
        win.set_pairing_code("".into());
        let video_spec = VideoRequestSpec::from_ui(&win, cli_bitrate_kbps);
        apply_session_state(&win, &SessionState::Connecting);
        let room = th.room_id.clone();
        let handle = start_client_session(
            ClientTarget::WebRtc {
                signaling_url_override: sig_trusted.clone(),
                room,
                pairing_code: String::new(),
                trusted_host: Some(th),
                requested_bitrate_kbps: cli_bitrate_kbps,
                force_relay: cli_force_relay,
                stun_only: cli_stun_only,
            },
            video_spec,
            Arc::clone(&aud_trusted),
            weak_trusted_conn.clone(),
            Arc::clone(&surf_trusted),
            Arc::clone(&cache_trusted),
        );
        *sess_trusted.lock() = Some(handle);
    });

    let weak_webrtc = window.as_weak();
    let sess_webrtc = Arc::clone(&active_session);
    let surf_webrtc = Arc::clone(&surface);
    let cache_webrtc = Arc::clone(&online_cache);
    let aud_webrtc = Arc::clone(&audio_muted);
    let sig_override_webrtc = cli_signaling_url.clone();
    window.on_connect_webrtc_requested(move |room_text, code_text| {
        let Some(win) = weak_webrtc.upgrade() else {
            return;
        };
        let room = room_text.trim().to_string();
        let pairing_code = code_text.trim().to_string();
        if room.is_empty() {
            apply_session_state(
                &win,
                &SessionState::Error("Vui lòng nhập Room ID (vd: fd-f4n58h)".into()),
            );
            return;
        }
        if pairing_code.len() != 6 || !pairing_code.chars().all(|c| c.is_ascii_digit()) {
            apply_session_state(
                &win,
                &SessionState::Error("Vui lòng nhập mã ghép cặp gồm 6 chữ số".into()),
            );
            return;
        }
        if let Some(old) = sess_webrtc.lock().take() {
            old.shutdown_async();
        }
        let video_spec = VideoRequestSpec::from_ui(&win, cli_bitrate_kbps);
        apply_session_state(&win, &SessionState::Connecting);
        let handle = start_client_session(
            ClientTarget::WebRtc {
                signaling_url_override: sig_override_webrtc.clone(),
                room,
                pairing_code,
                trusted_host: None,
                requested_bitrate_kbps: cli_bitrate_kbps,
                force_relay: cli_force_relay,
                stun_only: cli_stun_only,
            },
            video_spec,
            Arc::clone(&aud_webrtc),
            weak_webrtc.clone(),
            Arc::clone(&surf_webrtc),
            Arc::clone(&cache_webrtc),
        );
        *sess_webrtc.lock() = Some(handle);
    });

    let sess_vmode = Arc::clone(&active_session);
    window.on_video_mode_selected(move |mode_idx, br_idx| {
        let preset = VideoModePreset::from_index(mode_idx);
        let (width, height, fps) = preset.dimensions_fps();
        let bitrate_kbps = bitrate_kbps_from_index(br_idx);
        if let Some(sess) = sess_vmode.lock().as_ref() {
            let _ = sess
                .file_tx
                .send(ClientFileCmd::SetVideoMode(VideoRequestSpec {
                    width,
                    height,
                    fps,
                    bitrate_kbps,
                }));
        }
    });

    let weak_toggle_aud = window.as_weak();
    let sess_toggle_aud = Arc::clone(&active_session);
    let aud_muted_toggle = Arc::clone(&audio_muted);
    window.on_toggle_audio_requested(move || {
        if let Some(win) = weak_toggle_aud.upgrade() {
            let next = !win.get_audio_enabled();
            win.set_audio_enabled(next);
            aud_muted_toggle.store(!next, Ordering::Relaxed);
            if let Some(sess) = sess_toggle_aud.lock().as_ref() {
                let _ = sess.file_tx.send(ClientFileCmd::SetAudioEnabled(next));
            }
        }
    });

    let weak_toggle_ctl = window.as_weak();
    let sess_toggle_ctl = Arc::clone(&active_session);
    let ctl_flag_toggle = Arc::clone(&remote_control_shared);
    window.on_toggle_control_requested(move || {
        if let Some(win) = weak_toggle_ctl.upgrade() {
            let next = !win.get_remote_control_enabled();
            ctl_flag_toggle.store(next, Ordering::Release);
            if !next {
                if let Some(sess) = sess_toggle_ctl.lock().as_ref() {
                    sess.input_sender.release_held_inputs();
                }
            }
            win.set_remote_control_enabled(next);
        }
    });

    let sess_send_file = Arc::clone(&active_session);
    window.on_send_file_requested(move || {
        let sess_ref = Arc::clone(&sess_send_file);
        std::thread::spawn(move || {
            if let Some(path) = pick_file_dialog("Chọn file gửi tới Host") {
                if let Some(sess) = sess_ref.lock().as_ref() {
                    let _ = sess.file_tx.send(ClientFileCmd::SendFile(path));
                }
            }
        });
    });

    let sess_resp_file = Arc::clone(&active_session);
    window.on_respond_file_offer_requested(move |accepted| {
        if let Some(sess) = sess_resp_file.lock().as_ref() {
            let _ = sess.file_tx.send(ClientFileCmd::RespondOffer(accepted));
        }
    });

    let weak_cancel_file = window.as_weak();
    let sess_cancel_file = Arc::clone(&active_session);
    window.on_cancel_file_transfer_requested(move || {
        let Some(win) = weak_cancel_file.upgrade() else {
            return;
        };
        if win.get_file_transfer_active() {
            if let Some(sess) = sess_cancel_file.lock().as_ref() {
                let _ = sess.file_tx.send(ClientFileCmd::Cancel);
            }
        } else {
            win.set_file_transfer_visible(false);
            win.set_file_transfer_label("".into());
            win.set_file_transfer_progress(0.0);
        }
    });

    if cli_webrtc {
        let room = cli_value(&args, "--room").unwrap_or_else(|| "fastdesk-task4".to_string());
        let pairing_code = cli_value(&args, "--code").unwrap_or_default();
        window.set_active_page("client".into());
        window.set_room_id(room.clone().into());
        window.set_pairing_code(pairing_code.clone().into());
        let video_spec = VideoRequestSpec::from_ui(&window, cli_bitrate_kbps);
        apply_session_state(&window, &SessionState::Connecting);
        let handle = start_client_session(
            ClientTarget::WebRtc {
                signaling_url_override: cli_signaling_url.clone(),
                room,
                pairing_code,
                trusted_host: None,
                requested_bitrate_kbps: cli_bitrate_kbps,
                force_relay: cli_force_relay,
                stun_only: cli_stun_only,
            },
            video_spec,
            Arc::clone(&audio_muted),
            window.as_weak(),
            Arc::clone(&surface),
            Arc::clone(&online_cache),
        );
        *active_session.lock() = Some(handle);
    }

    let weak_disconnect = window.as_weak();
    let sess_disconnect = Arc::clone(&active_session);
    let cache_disc = Arc::clone(&online_cache);
    let probe_disc = Arc::clone(&probing_flag);
    let sig_disc = cli_signaling_url;
    window.on_disconnect_requested(move || {
        if let Some(old) = sess_disconnect.lock().take() {
            old.shutdown_async();
        }
        if let Some(win) = weak_disconnect.upgrade() {
            apply_session_state(&win, &SessionState::Disconnected);
            spawn_probe_trusted_hosts(
                weak_disconnect.clone(),
                Arc::clone(&cache_disc),
                Arc::clone(&probe_disc),
                Arc::clone(&sess_disconnect),
                sig_disc.clone(),
            );
        }
    });

    let sess_move = Arc::clone(&active_session);
    let surf_move = Arc::clone(&surface);
    window.on_pointer_moved(move |x, y, w, h| {
        let (vw, vh) = surf_move.lock().dimensions();
        let vw = if vw == 0 { 1280.0 } else { vw as f32 };
        let vh = if vh == 0 { 720.0 } else { vh as f32 };
        if let Some((xn, yn)) = map_client_pos_to_video_norm(x, y, w, h, vw, vh) {
            if let Some(sess) = sess_move.lock().as_ref() {
                sess.input_sender.send_mouse_move(xn, yn);
            }
        }
    });

    let sess_btn = Arc::clone(&active_session);
    let surf_btn = Arc::clone(&surface);
    window.on_pointer_button(move |btn, pressed, x, y, w, h| {
        let button = match btn {
            0 => MouseButton::Left,
            1 => MouseButton::Right,
            2 => MouseButton::Middle,
            _ => return,
        };
        let state = if pressed {
            ButtonState::Pressed
        } else {
            ButtonState::Released
        };
        let (vw, vh) = surf_btn.lock().dimensions();
        let vw = if vw == 0 { 1280.0 } else { vw as f32 };
        let vh = if vh == 0 { 720.0 } else { vh as f32 };
        if let Some(sess) = sess_btn.lock().as_ref() {
            let pos = map_client_pos_to_video_norm(x, y, w, h, vw, vh);
            sess.input_sender.send_mouse_button(button, state, pos);
        }
    });

    let sess_cancel = Arc::clone(&active_session);
    window.on_pointer_cancel(move || {
        if let Some(sess) = sess_cancel.lock().as_ref() {
            sess.input_sender.release_held_inputs();
        }
    });

    let sess_focus_lost = Arc::clone(&active_session);
    window.on_focus_released(move || {
        if let Some(sess) = sess_focus_lost.lock().as_ref() {
            sess.input_sender.release_held_inputs();
        }
    });

    let sess_wheel = Arc::clone(&active_session);
    window.on_pointer_scrolled(move |dx, dy| {
        if let Some(sess) = sess_wheel.lock().as_ref() {
            let sx = (dx * 2.0).clamp(i16::MIN as f32, i16::MAX as f32) as i16;
            let sy = (dy * 2.0).clamp(i16::MIN as f32, i16::MAX as f32) as i16;
            sess.input_sender.send_wheel(sx, sy);
        }
    });

    let sess_key = Arc::clone(&active_session);
    window.on_key_input(move |text, pressed, ctrl, shift, alt, meta| {
        if let Some((vk, sc)) = slint_key_to_vk_with_modifiers(text.as_str(), ctrl, shift) {
            if let Some(sess) = sess_key.lock().as_ref() {
                sess.input_sender.send_key_with_modifiers(
                    vk,
                    sc,
                    pressed,
                    KeyModifiers {
                        ctrl,
                        shift,
                        alt,
                        meta,
                    },
                );
            }
        }
    });

    struct ClientGamepadSink {
        active_session: Arc<Mutex<Option<ClientSessionHandle>>>,
        remote_control_enabled: Arc<AtomicBool>,
    }

    impl gamepad::GamepadEventSink for ClientGamepadSink {
        fn is_forwarding_enabled(&self) -> bool {
            self.remote_control_enabled.load(Ordering::Acquire)
                && self.active_session.lock().is_some()
        }

        fn send_reliable(&self, event: InputEvent) {
            if let Some(sess) = self.active_session.lock().as_ref() {
                sess.input_sender.send_raw_reliable(event);
            }
        }

        fn send_unreliable(&self, event: InputEvent) {
            if let Some(sess) = self.active_session.lock().as_ref() {
                sess.input_sender.send_gamepad_unreliable(event);
            }
        }
    }

    let gamepad_stop = Arc::new(AtomicBool::new(false));
    let gamepad_thread = gamepad::spawn_gamepad_poller(
        Arc::clone(&gamepad_stop),
        window.as_weak(),
        ClientGamepadSink {
            active_session: Arc::clone(&active_session),
            remote_control_enabled: Arc::clone(&remote_control_shared),
        },
    );

    window.run()?;

    gamepad_stop.store(true, Ordering::Relaxed);
    let _ = gamepad_thread.join();
    if let Some(old) = active_session.lock().take() {
        old.shutdown();
    }
    if let Some(running_host) = active_host.lock().take() {
        running_host.shutdown();
    }
    Ok(())
}
