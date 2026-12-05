pub mod privacy;
pub mod service;
pub mod ui_glue;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::service::{query_host_service_status, ElevatedInputClient, HostServiceStatus};
use anyhow::Result;
use fastdesk_capture::{DxgiCapturer, ScreenCapturer};
use fastdesk_codec::{EncodedFrame, OpenH264Encoder, VideoConfig, VideoEncoder};
use fastdesk_core::{
    build_probe_response_payload, current_unix_secs, default_receive_dir,
    detect_primary_mac_address, load_or_create_persistent_identity, local_device_name,
    process_working_set_mb, pubkey_fingerprint, verify_device_id_matches_pubkey,
    verify_trusted_auth_token, AppConfig, DeviceIdentity, HeartbeatTracker, KeyringTrustStore,
    LatestQueue, LocalRuntimeConfig, PairingChallenge, PairingVerifyResult, SessionMetrics,
    TrustStore, VideoModePreset, WasapiLoopbackCapturer,
};
use fastdesk_input::{GamepadInjector, InputInjector, ViGEmBackend, Win32InputInjector};
use fastdesk_network::{
    build_room_ws_url, clamp_video_bitrate_bps, select_ice_bind_addrs, AsyncFileTransferPeer,
    ConnectionMode, FileTransferUiUpdate, IncomingPacket, LanUdpTransport, LocalSignalingServer,
    NetworkInterfaceInfo, SessionTransport, SignalingClient, WebRtcTransport,
    MAX_UDP_DATAGRAM_BYTES,
};
use fastdesk_protocol::{SignalingMessage, WireMessage};
use parking_lot::Mutex;
use tokio::sync::{mpsc, Notify};

/// Host UI decision for trusting the currently connected Client device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostTrustDecision {
    Approve,
    Reject,
}

/// Lifecycle and telemetry events emitted by the Host runner for GUI updates.
#[derive(Debug, Clone)]
pub enum HostUiEvent {
    WaitingForClient,
    WaitingLocked(String),
    Connecting,
    Connected {
        route_label: String,
    },
    TrustPrompt {
        device_id: String,
        device_name: String,
        pubkey_fingerprint: String,
    },
    ClearTrustPrompt,
    TrustedClientsUpdated,
    FileOfferPrompt(String),
    ClearFileOfferPrompt,
    FileTransferStatus(String),
    ServiceStatus(HostServiceStatus),
    Metrics(SessionMetrics),
    Stopped,
    Error(String),
}

/// Shared live video target allowing zero-downtime resolution, framerate, and bitrate changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DynamicVideoTarget {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_bps: u32,
}

fn sanitize_video_dims_fps(width: u32, height: u32, fps: u32) -> (u32, u32, u32) {
    let w = (width.clamp(640, 1920)) & !1;
    let h = (height.clamp(360, 1080)) & !1;
    let f = fps.clamp(15, 60);
    (w, h, f)
}

/// Configuration for running FastDesk Host over WebRTC.
pub struct WebRtcHostArgs {
    pub room: String,
    pub fixed_code: Option<String>,
    pub local_signal_addr: Option<SocketAddr>,
    pub signaling_url_override: Option<String>,
    pub bitrate_bps: u32,
    pub force_relay: bool,
    pub stun_only: bool,
    pub enable_input: bool,
    pub synthetic: bool,
    pub interfaces: Vec<NetworkInterfaceInfo>,
    pub stop: Option<Arc<AtomicBool>>,
    pub stop_notify: Option<Arc<Notify>>,
    pub enable_input_flag: Option<Arc<AtomicBool>>,
    pub event_tx: Option<mpsc::UnboundedSender<HostUiEvent>>,
    pub trust_decision_rx: Option<mpsc::UnboundedReceiver<HostTrustDecision>>,
    pub receive_dir: Option<Arc<Mutex<PathBuf>>>,
    pub file_send_rx: Option<mpsc::UnboundedReceiver<PathBuf>>,
    pub file_offer_decision_rx: Option<mpsc::UnboundedReceiver<bool>>,
    pub initial_video_mode: Option<VideoModePreset>,
    pub audio_enabled_flag: Option<Arc<AtomicBool>>,
}

/// Returns the deterministic personal Room ID derived from this machine's persistent `DeviceIdentity`.
pub fn persistent_host_room_id() -> String {
    let id = load_or_create_persistent_identity().device_id();
    format!("fd-{}", &id[..6])
}

/// Generates a short random room identifier like `fd-a1b2c3` (for one-time rooms).
pub fn generate_room_id() -> String {
    let id = DeviceIdentity::generate().device_id();
    format!("fd-{}", &id[..6])
}

/// Generates a random 6-digit numeric pairing code.
pub fn generate_pairing_code() -> String {
    PairingChallenge::generate(Instant::now())
        .display_code()
        .to_string()
}

struct ActiveSession {
    peer: SocketAddr,
    session_id: u64,
    stop: Arc<AtomicBool>,
    keyframe_requested: Arc<AtomicBool>,
    video_target: Arc<Mutex<DynamicVideoTarget>>,
    client_audio_enabled: Arc<AtomicBool>,
    notify_send: Arc<Notify>,
    capture_thread: Option<std::thread::JoinHandle<()>>,
    audio_thread: Option<std::thread::JoinHandle<()>>,
    sender_task: tokio::task::JoinHandle<()>,
    heartbeat: HeartbeatTracker,
    frames_sent: Arc<AtomicU64>,
    bytes_sent: Arc<AtomicU64>,
    dropped_frames: Arc<AtomicU64>,
}

impl ActiveSession {
    async fn shutdown(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.notify_send.notify_waiters();
        let cap_h = self.capture_thread.take();
        let aud_h = self.audio_thread.take();
        let _ = tokio::task::spawn_blocking(move || {
            if let Some(h) = cap_h {
                let _ = h.join();
            }
            if let Some(h) = aud_h {
                let _ = h.join();
            }
        })
        .await;
        self.sender_task.abort();
        let _ = self.sender_task.await;
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_capture_encode_thread(
    session_id: u64,
    mut video_cfg: VideoConfig,
    synthetic: bool,
    stop: Arc<AtomicBool>,
    keyframe_requested: Arc<AtomicBool>,
    video_target: Arc<Mutex<DynamicVideoTarget>>,
    active_fps: Arc<AtomicU32>,
    queue: Arc<LatestQueue<EncodedFrame>>,
    notify_send: Arc<Notify>,
    dropped_frames: Arc<AtomicU64>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut capturer = if synthetic {
            None
        } else {
            match DxgiCapturer::new(video_cfg.width, video_cfg.height) {
                Ok(c) => Some(c),
                Err(err) => {
                    tracing::error!(
                        session_id,
                        event = "capture_init_failed",
                        error = %err,
                        "Failed to initialize DXGI capturer (pass --synthetic for headless pattern)"
                    );
                    return;
                }
            }
        };

        let mut encoder = match OpenH264Encoder::new(video_cfg) {
            Ok(e) => e,
            Err(err) => {
                tracing::error!(
                    session_id,
                    event = "encoder_init_failed",
                    error = %err,
                    "Failed to initialize OpenH264 encoder"
                );
                return;
            }
        };

        let mut frame_interval =
            Duration::from_nanos((1_000_000_000u64 / u64::from(video_cfg.fps.max(1))).max(1));
        let mut synth_bgra = if synthetic {
            vec![0u8; (video_cfg.width * video_cfg.height * 4) as usize]
        } else {
            Vec::new()
        };
        let mut has_first_frame = false;
        let start = Instant::now();
        let mut next_deadline = start + frame_interval;
        let mut synth_idx = 0u64;

        while !stop.load(Ordering::Relaxed) {
            let mut mode_changed = false;
            let desired = *video_target.lock();
            let (target_w, target_h, target_fps) =
                sanitize_video_dims_fps(desired.width, desired.height, desired.fps);
            let target_bitrate = clamp_video_bitrate_bps(desired.bitrate_bps);

            if (target_w, target_h, target_fps, target_bitrate)
                != (
                    video_cfg.width,
                    video_cfg.height,
                    video_cfg.fps,
                    video_cfg.bitrate_bps,
                )
            {
                let dims_changed = (target_w, target_h) != (video_cfg.width, video_cfg.height);
                let mut capture_ok = true;
                if dims_changed {
                    if synthetic {
                        synth_bgra.resize((target_w * target_h * 4) as usize, 0);
                        has_first_frame = false;
                    } else {
                        match DxgiCapturer::new(target_w, target_h) {
                            Ok(new_cap) => {
                                capturer = Some(new_cap);
                                has_first_frame = false;
                            }
                            Err(err) => {
                                capture_ok = false;
                                tracing::warn!(
                                    session_id,
                                    event = "capture_resize_failed",
                                    width = target_w,
                                    height = target_h,
                                    error = %err,
                                    "Failed resizing DXGI capturer"
                                );
                            }
                        }
                    }
                }

                if capture_ok {
                    let updated_cfg = VideoConfig {
                        width: target_w,
                        height: target_h,
                        fps: target_fps,
                        bitrate_bps: target_bitrate,
                    };
                    match OpenH264Encoder::new(updated_cfg) {
                        Ok(new_enc) => {
                            encoder = new_enc;
                            video_cfg = updated_cfg;
                            frame_interval = Duration::from_nanos(
                                (1_000_000_000u64 / u64::from(video_cfg.fps.max(1))).max(1),
                            );
                            active_fps.store(video_cfg.fps, Ordering::Relaxed);
                            next_deadline = Instant::now() + frame_interval;
                            mode_changed = true;
                            tracing::info!(
                                session_id,
                                event = "video_mode_applied",
                                width = video_cfg.width,
                                height = video_cfg.height,
                                fps = video_cfg.fps,
                                bitrate_kbps = video_cfg.bitrate_bps / 1000,
                                "Applied updated Host H.264 video mode"
                            );
                        }
                        Err(err) => {
                            tracing::warn!(
                                session_id,
                                event = "encoder_mode_update_failed",
                                error = %err,
                                "Failed to reinitialize OpenH264 encoder for updated mode"
                            );
                        }
                    }
                }
            }

            let stride = video_cfg.width * 4;
            let wait_ms = (frame_interval.as_millis() as u32 / 2).clamp(1, 8);
            let mut updated = false;
            if let Some(cap) = capturer.as_mut() {
                match cap.capture_next(wait_ms) {
                    Ok(Some(_)) => {
                        has_first_frame = true;
                        updated = true;
                    }
                    Ok(None) => {}
                    Err(err) => {
                        tracing::warn!(
                            session_id,
                            event = "capture_error",
                            error = %err,
                            "DXGI capture frame error; backing off 500ms before retry"
                        );
                        std::thread::sleep(Duration::from_millis(500));
                        next_deadline = Instant::now() + frame_interval;
                    }
                }
            } else {
                let c = ((synth_idx * 9) & 0xFF) as u8;
                let row_end = (stride as usize * 120).min(synth_bgra.len());
                for (i, px) in synth_bgra[..row_end].chunks_exact_mut(4).enumerate() {
                    px[0] = c;
                    px[1] = ((i.wrapping_add(synth_idx as usize * 3)) & 0xFF) as u8;
                    px[2] = 64;
                    px[3] = 255;
                }
                synth_idx = synth_idx.wrapping_add(1);
                has_first_frame = true;
                updated = true;
            }

            let kf_req = keyframe_requested.swap(false, Ordering::Relaxed);
            if kf_req || mode_changed {
                encoder.force_keyframe();
            }

            if has_first_frame && (updated || kf_req || mode_changed) {
                let ts_us = start.elapsed().as_micros() as u64;
                let bgra_ref: &[u8] = if let Some(cap) = capturer.as_ref() {
                    &cap.last_frame().data
                } else {
                    &synth_bgra
                };
                if bgra_ref.len() == (video_cfg.width * video_cfg.height * 4) as usize {
                    match encoder.encode_bgra(bgra_ref, stride, ts_us) {
                        Ok(encoded) => {
                            if queue.push_latest(encoded) {
                                dropped_frames.fetch_add(1, Ordering::Relaxed);
                            }
                            notify_send.notify_one();
                        }
                        Err(err) => {
                            tracing::warn!(
                                session_id,
                                event = "encode_error",
                                error = %err,
                                "OpenH264 encode failed"
                            );
                        }
                    }
                }
            }

            let now = Instant::now();
            if now < next_deadline {
                std::thread::sleep(next_deadline - now);
                next_deadline += frame_interval;
            } else {
                next_deadline = now + frame_interval;
            }
        }

        tracing::info!(
            session_id,
            event = "capture_thread_stopped",
            "Host capture/encode thread exited cleanly"
        );
    })
}

pub fn run_smoke_capture(target_frames: u32, synthetic: bool) -> Result<()> {
    let config = AppConfig::default();
    let video_cfg = VideoConfig {
        width: config.target_width,
        height: config.target_height,
        fps: config.target_fps,
        bitrate_bps: 3_000_000,
    };

    let mut capturer = if synthetic {
        None
    } else {
        Some(DxgiCapturer::new(video_cfg.width, video_cfg.height)?)
    };
    let mut encoder = OpenH264Encoder::new(video_cfg)?;

    let frame_interval = Duration::from_secs_f64(1.0 / f64::from(video_cfg.fps));
    let mut last_bgra = vec![0u8; (video_cfg.width * video_cfg.height * 4) as usize];
    let stride = video_cfg.width * 4;
    let mut captured_updates = 0u32;
    let mut total_bytes = 0usize;
    let mut sum_capture_ms = 0.0f64;
    let mut sum_encode_ms = 0.0f64;

    let bench_start = Instant::now();
    for idx in 0..target_frames {
        let tick_start = Instant::now();

        let cap_start = Instant::now();
        if let Some(cap) = capturer.as_mut() {
            if let Some(frame) = cap.capture_next(16)? {
                last_bgra.copy_from_slice(&frame.data);
                captured_updates += 1;
            }
        } else {
            let v = (idx % 255) as u8;
            last_bgra[..stride as usize * 8].fill(v);
        }
        let capture_ms = cap_start.elapsed().as_secs_f64() * 1000.0;

        let enc_start = Instant::now();
        let timestamp_us = bench_start.elapsed().as_micros() as u64;
        let encoded = encoder.encode_bgra(&last_bgra, stride, timestamp_us)?;
        let encode_ms = enc_start.elapsed().as_secs_f64() * 1000.0;

        total_bytes += encoded.data.len();
        sum_capture_ms += capture_ms;
        sum_encode_ms += encode_ms;

        if idx == 0 || (idx + 1) % 30 == 0 {
            tracing::info!(
                session_id = "smoke",
                event = "smoke_frame",
                frame = idx + 1,
                capture_ms = format!("{capture_ms:.2}"),
                encode_ms = format!("{encode_ms:.2}"),
                encoded_bytes = encoded.data.len(),
                is_keyframe = encoded.is_keyframe,
                "Smoke capture/encode sample"
            );
        }

        let elapsed = tick_start.elapsed();
        if elapsed < frame_interval {
            std::thread::sleep(frame_interval - elapsed);
        }
    }

    let total_s = bench_start.elapsed().as_secs_f64();
    let avg_capture_ms = sum_capture_ms / f64::from(target_frames);
    let avg_encode_ms = sum_encode_ms / f64::from(target_frames);

    tracing::info!(
        session_id = "smoke",
        event = "smoke_summary",
        frames = target_frames,
        dxgi_updates = captured_updates,
        elapsed_s = format!("{total_s:.2}"),
        avg_capture_ms = format!("{avg_capture_ms:.2}"),
        avg_encode_ms = format!("{avg_encode_ms:.2}"),
        total_encoded_bytes = total_bytes,
        "Smoke capture/encode completed"
    );

    Ok(())
}

fn inject_remote_event(
    session_id: u64,
    injector: &mut Win32InputInjector,
    gamepad_injector: &mut GamepadInjector<ViGEmBackend>,
    elevated_input: &mut ElevatedInputClient,
    ev: &fastdesk_protocol::InputEvent,
) {
    match gamepad_injector.inject(ev) {
        Ok(true) => {}
        Ok(false) => {
            if matches!(elevated_input.try_inject(ev), Ok(true)) {
                return;
            }
            if let Err(err) = injector.inject(ev) {
                tracing::debug!(
                    session_id,
                    event = "input_inject_error",
                    error = %err,
                    "SendInput failed"
                );
            }
        }
        Err(err) => {
            tracing::debug!(
                session_id,
                event = "gamepad_inject_error",
                error = %err,
                "Gamepad injection failed"
            );
        }
    }
}

pub async fn run_host_server(
    bind_addr: SocketAddr,
    bitrate_bps: u32,
    enable_input: bool,
    synthetic: bool,
) -> Result<()> {
    let config = AppConfig {
        host_bind: bind_addr,
        ..AppConfig::default()
    };
    let transport = Arc::new(LanUdpTransport::bind(config.host_bind, None).await?);
    let mut injector = Win32InputInjector::new(enable_input);
    let mut gamepad_injector: GamepadInjector<ViGEmBackend> = GamepadInjector::new(enable_input);
    let mut elevated_input = ElevatedInputClient::new();
    let lan_file_peer = AsyncFileTransferPeer::new_lan(default_receive_dir());
    let (lan_file_out_tx, mut lan_file_out_rx) =
        mpsc::unbounded_channel::<(SocketAddr, Vec<WireMessage>, Option<FileTransferUiUpdate>)>();
    let mut seen_seqs = [0u32; 16];
    let mut seen_cursor = 0usize;

    if enable_input {
        tracing::warn!(
            session_id = "none",
            event = "input_injection_enabled",
            "WARNING: --enable-input is ON. Remote client can inject mouse/keyboard via SendInput. Press Ctrl+C in this window or Disconnect to stop."
        );
    } else {
        tracing::info!(
            session_id = "none",
            event = "input_injection_disabled",
            "Input injection is OFF by default (safe for 1-machine loopback). Pass --enable-input to enable."
        );
    }

    tracing::info!(
        session_id = "none",
        event = "host_listening",
        bind = %config.host_bind,
        target = format!(
            "{}x{}@{}",
            config.target_width, config.target_height, config.target_fps
        ),
        "FastDesk Host idle and listening for UDP clients; press Ctrl+C to exit"
    );

    let mut recv_buf = vec![0u8; MAX_UDP_DATAGRAM_BYTES + 256];
    let mut active: Option<ActiveSession> = None;
    let mut next_session_id = 1u64;
    let mut timeout_tick = tokio::time::interval(Duration::from_secs(1));
    let mut metrics_tick = tokio::time::interval(Duration::from_secs(30));
    metrics_tick.tick().await;
    let (lan_audio_tx, mut lan_audio_rx) = mpsc::channel::<(SocketAddr, WireMessage)>(8);

    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                tracing::info!(session_id = "none", event = "host_shutdown", "Ctrl+C received");
                break;
            }
            Some((peer_addr, audio_msg)) = lan_audio_rx.recv() => {
                if active.as_ref().is_some_and(|s| s.peer == peer_addr) {
                    let _ = transport.send_control_to(peer_addr, &audio_msg).await;
                }
            }
            Some((peer_addr, replies, _ui)) = lan_file_out_rx.recv() => {
                for r in replies {
                    let _ = transport.send_control_to(peer_addr, &r).await;
                }
            }
            _ = metrics_tick.tick() => {
                if let Some(sess) = &active {
                    let frames = sess.frames_sent.swap(0, Ordering::Relaxed);
                    let bytes = sess.bytes_sent.swap(0, Ordering::Relaxed);
                    let dropped = sess.dropped_frames.swap(0, Ordering::Relaxed);
                    let fps = (frames as f64 / 30.0).round() as u32;
                    let bitrate_kbps = ((bytes as f64 * 8.0) / 30_000.0).round() as u32;
                    let ram_mb = process_working_set_mb();
                    tracing::info!(
                        session_id = sess.session_id,
                        event = "session_metrics",
                        fps,
                        rtt_ms = 0,
                        bitrate_kbps,
                        dropped_frames = dropped,
                        ram_mb = format!("{ram_mb:.1}"),
                        "Host 30s session metrics"
                    );
                }
            }
            _ = timeout_tick.tick() => {
                if let Some(sess) = &active {
                    if sess.heartbeat.is_timed_out() {
                        tracing::warn!(
                            session_id = sess.session_id,
                            event = "session_timeout",
                            peer = %sess.peer,
                            "Client heartbeat timed out; returning host to idle"
                        );
                        if let Some(old) = active.take() {
                            let _ = injector.release_all();
                            old.shutdown().await;
                            transport.set_peer(None).await;
                        }
                    }
                }
            }
            recv_res = transport.recv_from(&mut recv_buf) => {
                let (from, pkt) = match recv_res {
                    Ok(v) => v,
                    Err(err) => {
                        tracing::warn!(session_id = "none", event = "udp_recv_error", error = %err, "UDP recv error");
                        continue;
                    }
                };

                let Some(IncomingPacket::Control(msg)) = pkt else {
                    continue;
                };

                match msg {
                    WireMessage::Hello { width, height, fps, .. } => {
                        if let Some(old) = active.take() {
                            old.shutdown().await;
                        }

                        let session_id = next_session_id;
                        next_session_id = next_session_id.wrapping_add(1);
                        seen_seqs.fill(0);
                        seen_cursor = 0;
                        let _ = injector.release_all();
                        transport.set_peer(Some(from)).await;

                        if let Err(err) = transport
                            .send_control_to(
                                from,
                                &WireMessage::HelloAck {
                                    accepted: true,
                                    session_id,
                                },
                            )
                            .await
                        {
                            tracing::warn!(session_id, event = "hello_ack_failed", error = %err, "Failed to send HelloAck");
                            continue;
                        }

                        let (init_w, init_h, init_fps) = if synthetic {
                            (config.target_width, config.target_height, config.target_fps)
                        } else {
                            sanitize_video_dims_fps(width, height, fps)
                        };
                        let video_cfg = VideoConfig {
                            width: init_w,
                            height: init_h,
                            fps: init_fps,
                            bitrate_bps,
                        };
                        let stop = Arc::new(AtomicBool::new(false));
                        let keyframe_requested = Arc::new(AtomicBool::new(true));
                        let video_target = Arc::new(Mutex::new(DynamicVideoTarget {
                            width: video_cfg.width,
                            height: video_cfg.height,
                            fps: video_cfg.fps,
                            bitrate_bps: video_cfg.bitrate_bps,
                        }));
                        let active_fps = Arc::new(AtomicU32::new(video_cfg.fps));
                        let client_audio_enabled = Arc::new(AtomicBool::new(true));
                        let queue = LatestQueue::<EncodedFrame>::new(2);
                        let notify_send = Arc::new(Notify::new());
                        let frames_sent = Arc::new(AtomicU64::new(0));
                        let bytes_sent = Arc::new(AtomicU64::new(0));
                        let dropped_frames = Arc::new(AtomicU64::new(0));

                        let capture_thread = spawn_capture_encode_thread(
                            session_id,
                            video_cfg,
                            synthetic,
                            Arc::clone(&stop),
                            Arc::clone(&keyframe_requested),
                            Arc::clone(&video_target),
                            Arc::clone(&active_fps),
                            Arc::clone(&queue),
                            Arc::clone(&notify_send),
                            Arc::clone(&dropped_frames),
                        );

                        let audio_thread = if synthetic {
                            None
                        } else {
                            let aud_tx = lan_audio_tx.clone();
                            let peer_for_aud = from;
                            Some(WasapiLoopbackCapturer::spawn(
                                Arc::clone(&stop),
                                Arc::clone(&client_audio_enabled),
                                move |chunk| {
                                    let _ = aud_tx.try_send((
                                        peer_for_aud,
                                        WireMessage::AudioFrame {
                                            seq: chunk.seq,
                                            sample_rate: chunk.sample_rate,
                                            channels: chunk.channels,
                                            pred_l: chunk.pred_l,
                                            idx_l: chunk.idx_l,
                                            pred_r: chunk.pred_r,
                                            idx_r: chunk.idx_r,
                                            data: chunk.data,
                                        },
                                    ));
                                },
                            ))
                        };

                        let tx_transport = Arc::clone(&transport);
                        let stop_send = Arc::clone(&stop);
                        let notify_rx = Arc::clone(&notify_send);
                        let frames_cnt = Arc::clone(&frames_sent);
                        let bytes_cnt = Arc::clone(&bytes_sent);
                        let sender_task = tokio::spawn(async move {
                            while !stop_send.load(Ordering::Relaxed) {
                                notify_rx.notified().await;
                                while let Some(frame) = queue.pop() {
                                    let len = frame.data.len() as u64;
                                    if let Err(err) = tx_transport
                                        .send_video_frame(
                                            frame.frame_id,
                                            frame.timestamp_us,
                                            frame.is_keyframe,
                                            &frame.data,
                                        )
                                        .await
                                    {
                                        tracing::warn!(
                                            session_id,
                                            event = "send_video_error",
                                            error = %err,
                                            "Failed sending video frame"
                                        );
                                        return;
                                    }
                                    frames_cnt.fetch_add(1, Ordering::Relaxed);
                                    bytes_cnt.fetch_add(len, Ordering::Relaxed);
                                }
                            }
                        });

                        tracing::info!(
                            session_id,
                            event = "session_started",
                            peer = %from,
                            requested = format!("{width}x{height}@{fps}"),
                            "Client connected; started 720p30 stream"
                        );

                        active = Some(ActiveSession {
                            peer: from,
                            session_id,
                            stop,
                            keyframe_requested,
                            video_target,
                            client_audio_enabled,
                            notify_send,
                            capture_thread: Some(capture_thread),
                            audio_thread,
                            sender_task,
                            heartbeat: HeartbeatTracker::new(Duration::from_secs(6)),
                            frames_sent,
                            bytes_sent,
                            dropped_frames,
                        });
                    }
                    WireMessage::Ping { timestamp_us } => {
                        if let Some(sess) = active.as_mut().filter(|s| s.peer == from) {
                            sess.heartbeat.mark_rx();
                            let _ = transport
                                .send_control_to(from, &WireMessage::Pong { timestamp_us })
                                .await;
                        }
                    }
                    WireMessage::RequestKeyframe => {
                        if let Some(sess) = active.as_mut().filter(|s| s.peer == from) {
                            sess.heartbeat.mark_rx();
                            sess.keyframe_requested.store(true, Ordering::Relaxed);
                        }
                    }
                    WireMessage::SetBitrate { bitrate_kbps } => {
                        if let Some(sess) = active.as_mut().filter(|s| s.peer == from) {
                            sess.heartbeat.mark_rx();
                            let clamped = clamp_video_bitrate_bps(bitrate_kbps.saturating_mul(1000));
                            sess.video_target.lock().bitrate_bps = clamped;
                        }
                    }
                    WireMessage::SetVideoMode {
                        width,
                        height,
                        fps,
                        bitrate_kbps,
                    } => {
                        if let Some(sess) = active.as_mut().filter(|s| s.peer == from) {
                            sess.heartbeat.mark_rx();
                            let (w, h, f) = sanitize_video_dims_fps(width, height, fps);
                            let clamped = clamp_video_bitrate_bps(bitrate_kbps.saturating_mul(1000));
                            *sess.video_target.lock() = DynamicVideoTarget {
                                width: w,
                                height: h,
                                fps: f,
                                bitrate_bps: clamped,
                            };
                        }
                    }
                    WireMessage::SetAudioEnabled { enabled } => {
                        if let Some(sess) = active.as_mut().filter(|s| s.peer == from) {
                            sess.heartbeat.mark_rx();
                            sess.client_audio_enabled.store(enabled, Ordering::Relaxed);
                        }
                    }
                    WireMessage::Input(ev) => {
                        if let Some(sess) = active.as_mut().filter(|s| s.peer == from) {
                            sess.heartbeat.mark_rx();
                            inject_remote_event(
                                sess.session_id,
                                &mut injector,
                                &mut gamepad_injector,
                                &mut elevated_input,
                                &ev,
                            );
                        }
                    }
                    WireMessage::ReliableInput { seq, event } => {
                        if let Some(sess) = active.as_mut().filter(|s| s.peer == from) {
                            sess.heartbeat.mark_rx();
                            let _ = transport
                                .send_control_to(from, &WireMessage::InputAck { seq })
                                .await;
                            if !seen_seqs.contains(&seq) {
                                seen_seqs[seen_cursor] = seq;
                                seen_cursor = (seen_cursor + 1) % seen_seqs.len();
                                inject_remote_event(
                                    sess.session_id,
                                    &mut injector,
                                    &mut gamepad_injector,
                                    &mut elevated_input,
                                    &event,
                                );
                            }
                        }
                    }
                    WireMessage::Disconnect if active.as_ref().is_some_and(|s| s.peer == from) => {
                        if let Some(old) = active.take() {
                            tracing::info!(
                                session_id = old.session_id,
                                event = "client_disconnected",
                                peer = %from,
                                "Client disconnected; releasing held keys and returning to idle"
                            );
                            let _ = elevated_input.try_release_all();
                            let _ = injector.release_all();
                            let _ = gamepad_injector.release_all();
                            old.shutdown().await;
                            transport.set_peer(None).await;
                        }
                    }
                    other => {
                        if let Some(sess) = active.as_mut().filter(|s| s.peer == from) {
                            sess.heartbeat.mark_rx();
                            let peer_clone = lan_file_peer.clone();
                            let out_tx = lan_file_out_tx.clone();
                            tokio::spawn(async move {
                                if let Some((mut replies, ui_opt)) = peer_clone.handle_message(other).await {
                                    // Headless LAN server has no interactive prompt; reject unsolicited offers cleanly.
                                    if ui_opt.as_ref().is_some_and(|u| u.awaiting_confirm) {
                                        let (rej, _) = peer_clone.respond_pending_offer(false).await;
                                        replies.extend(rej);
                                    }
                                    let _ = out_tx.send((from, replies, ui_opt));
                                }
                            });
                        }
                    }
                }
            }
        }
    }

    if let Some(old) = active.take() {
        let _ = injector.release_all();
        old.shutdown().await;
    }
    Ok(())
}

fn verify_fixed_code_ct(expected: &str, candidate: &str) -> bool {
    let a = expected.trim().as_bytes();
    let b = candidate.trim().as_bytes();
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn emit_host_event(tx: &Option<mpsc::UnboundedSender<HostUiEvent>>, ev: HostUiEvent) {
    if let Some(tx) = tx {
        let _ = tx.send(ev);
    }
}

pub async fn run_host_webrtc(mut args: WebRtcHostArgs) -> Result<()> {
    let stop_flag = args
        .stop
        .clone()
        .unwrap_or_else(|| Arc::new(AtomicBool::new(false)));
    let stop_notify = args
        .stop_notify
        .clone()
        .unwrap_or_else(|| Arc::new(Notify::new()));
    let input_flag = args
        .enable_input_flag
        .clone()
        .unwrap_or_else(|| Arc::new(AtomicBool::new(args.enable_input)));
    let host_audio_flag = args
        .audio_enabled_flag
        .clone()
        .unwrap_or_else(|| Arc::new(AtomicBool::new(true)));
    let event_tx = args.event_tx.clone();

    let mut runtime_cfg = match LocalRuntimeConfig::load(None) {
        Ok(c) => c,
        Err(err) => {
            emit_host_event(
                &event_tx,
                HostUiEvent::Error(format!("Lỗi đọc config: {err}")),
            );
            return Err(err.into());
        }
    };
    if args.stun_only {
        runtime_cfg.disable_turn();
        tracing::info!(
            session_id = "ice_diag",
            event = "ice_stun_only_enabled",
            "--stun-only enabled; ignoring all TURN servers"
        );
    }
    let mut local_relay = None;
    let mut loopback_only = false;

    let signaling_base = if let Some(bind_addr) = args.local_signal_addr {
        let srv = LocalSignalingServer::bind(bind_addr).await?;
        let base = srv.ws_base_url();
        if bind_addr.ip().is_loopback() {
            loopback_only = true;
        }
        tracing::info!(
            session_id = "signaling",
            event = "local_signaling_started",
            addr = %srv.local_addr(),
            "Local WebSocket signaling relay started"
        );
        local_relay = Some(srv);
        base
    } else if let Some(url) = args.signaling_url_override.clone() {
        if url.contains("127.0.0.1") || url.contains("localhost") {
            loopback_only = true;
        }
        url
    } else {
        if runtime_cfg.signaling_url.trim().is_empty() {
            let msg =
                "Thiếu URL signaling (cấu hình config.local.toml hoặc --signaling-url)".to_string();
            emit_host_event(&event_tx, HostUiEvent::Error(msg.clone()));
            anyhow::bail!("{msg}");
        }
        runtime_cfg.signaling_url.clone()
    };
    let udp_addrs = select_ice_bind_addrs(&args.interfaces, loopback_only);
    tracing::info!(
        session_id = "ice_diag",
        event = "ice_bind_addrs",
        count = udp_addrs.len(),
        addrs = ?udp_addrs,
        "Selected Host ICE UDP bind addresses"
    );

    if input_flag.load(Ordering::Relaxed) {
        tracing::warn!(
            session_id = "none",
            event = "input_injection_enabled",
            "WARNING: --enable-input is ON. Remote client can inject mouse/keyboard via SendInput."
        );
    } else {
        tracing::info!(
            session_id = "none",
            event = "input_injection_disabled",
            "Input injection is OFF by default. Pass --enable-input to enable."
        );
    }

    let _keep_relay_alive = &local_relay;
    let host_identity = load_or_create_persistent_identity();
    let host_name = local_device_name();
    let host_mac = detect_primary_mac_address();
    let receive_dir_shared = args
        .receive_dir
        .unwrap_or_else(|| Arc::new(Mutex::new(default_receive_dir())));
    let mut injector = Win32InputInjector::new(true);
    let mut gamepad_injector: GamepadInjector<ViGEmBackend> = GamepadInjector::new(true);
    let mut elevated_input = ElevatedInputClient::new();
    let mut next_session_id = 1u64;

    emit_host_event(
        &event_tx,
        HostUiEvent::ServiceStatus(query_host_service_status()),
    );

    struct AcceptedClientInfo {
        device_id: String,
        name: String,
        pubkey_hex: String,
        already_trusted: bool,
    }

    while !stop_flag.load(Ordering::Relaxed) {
        let mut challenge = PairingChallenge::generate(Instant::now());
        if args.fixed_code.is_some() {
            println!(
                "FastDesk Host (WebRTC) ready | room='{}' | pairing=CLI_CODE | bitrate={} kbps",
                args.room,
                args.bitrate_bps / 1000
            );
        } else {
            println!(
                "FastDesk Host (WebRTC) ready | room='{}' | pairing_code={} | bitrate={} kbps",
                args.room,
                challenge.display_code(),
                args.bitrate_bps / 1000
            );
        }

        emit_host_event(&event_tx, HostUiEvent::WaitingForClient);

        let ws_url = build_room_ws_url(&signaling_base, &args.room, "host");
        let mut signaling = tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                tracing::info!(session_id = "none", event = "host_shutdown", "Ctrl+C received");
                break;
            }
            _ = stop_notify.notified() => {
                break;
            }
            res = SignalingClient::connect(&ws_url) => match res {
                Ok(s) => s,
                Err(err) => {
                    let msg = err.to_string();
                    let is_locked = msg.contains("403") || msg.to_ascii_lowercase().contains("room locked");
                    if is_locked {
                        tracing::warn!(session_id = "signaling", event = "signaling_room_locked", error = %msg, "Signaling room temporarily locked (403); waiting 15s before retry");
                        emit_host_event(
                            &event_tx,
                            HostUiEvent::WaitingLocked(
                                "Đang chờ (phòng tạm khóa do sai mã quá nhiều lần)".into(),
                            ),
                        );
                        tokio::select! {
                            _ = stop_notify.notified() => break,
                            _ = tokio::signal::ctrl_c() => break,
                            _ = tokio::time::sleep(Duration::from_secs(15)) => continue,
                        }
                    } else {
                        tracing::warn!(session_id = "signaling", event = "signaling_retry", error = %msg, "Signaling connect failed; retrying in 2s");
                        emit_host_event(&event_tx, HostUiEvent::Error(format!("Signaling: {msg}")));
                        tokio::select! {
                            _ = stop_notify.notified() => break,
                            _ = tokio::signal::ctrl_c() => break,
                            _ = tokio::time::sleep(Duration::from_secs(2)) => continue,
                        }
                    }
                }
            }
        };

        if let Err(err) = signaling
            .send(&SignalingMessage::RegisterHost {
                host_id: host_identity.device_id(),
                host_pubkey_hex: host_identity.public_key_hex(),
            })
            .await
        {
            emit_host_event(
                &event_tx,
                HostUiEvent::Error(format!("RegisterHost: {err}")),
            );
            tokio::time::sleep(Duration::from_secs(1)).await;
            continue;
        }

        let mut fixed_attempts_left = 5u8;
        let challenge_created = Instant::now();
        let mut register_keepalive = tokio::time::interval(Duration::from_secs(90));
        register_keepalive.tick().await;

        let accepted_client = loop {
            let msg = tokio::select! {
                _ = tokio::signal::ctrl_c() => {
                    emit_host_event(&event_tx, HostUiEvent::Stopped);
                    return Ok(());
                }
                _ = stop_notify.notified() => {
                    emit_host_event(&event_tx, HostUiEvent::Stopped);
                    return Ok(());
                }
                _ = register_keepalive.tick() => {
                    // Refresh room activity on Worker without altering local 6-digit code TTL,
                    // keeping Host reachable for 1-tap trusted reconnects.
                    let _ = signaling
                        .send(&SignalingMessage::RegisterHost {
                            host_id: host_identity.device_id(),
                            host_pubkey_hex: host_identity.public_key_hex(),
                        })
                        .await;
                    continue;
                }
                res = signaling.recv() => match res {
                    Ok(Some(m)) => m,
                    Ok(None) => break None,
                    Err(err) => {
                        tracing::warn!(session_id = "signaling", event = "signaling_recv_err", error = %err, "Signaling stream error");
                        emit_host_event(&event_tx, HostUiEvent::Error(format!("Signaling: {err}")));
                        break None;
                    }
                }
            };

            match msg {
                SignalingMessage::IceCandidate { candidate, .. }
                    if candidate.starts_with("fastdesk-probe:") =>
                {
                    let nonce = candidate.trim_start_matches("fastdesk-probe:");
                    let pong = build_probe_response_payload(&host_identity, nonce, &host_name);
                    let _ = signaling
                        .send(&SignalingMessage::IceCandidate {
                            candidate: pong,
                            sdp_mid: Some(host_identity.device_id()),
                            sdp_mline_index: None,
                        })
                        .await;
                }
                SignalingMessage::PairRequest {
                    device_id,
                    device_name,
                    client_pubkey_hex,
                    pairing_code,
                    auth_token,
                } => {
                    if !verify_device_id_matches_pubkey(&device_id, &client_pubkey_hex)
                        .unwrap_or(false)
                    {
                        tracing::warn!(
                            session_id = "auth",
                            event = "pair_rejected_identity_mismatch",
                            device_id = %device_id,
                            "Rejected PairRequest: device_id does not match client_pubkey_hex"
                        );
                        let _ = signaling
                            .send(&SignalingMessage::PairResult {
                                accepted: false,
                                reason: "Định danh thiết bị không khớp khóa công khai".into(),
                                issued_token: String::new(),
                                host_pubkey_hex: String::new(),
                            })
                            .await;
                        continue;
                    }

                    let store = KeyringTrustStore::default();
                    let mut trusted_ok = false;
                    if !auth_token.trim().is_empty() {
                        match verify_trusted_auth_token(
                            &auth_token,
                            &device_id,
                            &client_pubkey_hex,
                            &args.room,
                            &host_identity.public_key_hex(),
                            current_unix_secs(),
                            &store,
                        ) {
                            Ok(true) => {
                                trusted_ok = true;
                            }
                            Ok(false) | Err(_) => {
                                tracing::warn!(
                                    session_id = "auth",
                                    event = "trusted_auth_failed",
                                    device_id = %device_id,
                                    "Trusted auth token invalid/revoked/mismatched"
                                );
                                if pairing_code.trim().is_empty() {
                                    let _ = signaling
                                        .send(&SignalingMessage::PairResult {
                                            accepted: false,
                                            reason: "Thiết bị chưa được tin cậy hoặc khóa không khớp — hãy nhập mã 6 số".into(),
                                            issued_token: String::new(),
                                            host_pubkey_hex: String::new(),
                                        })
                                        .await;
                                    continue;
                                }
                            }
                        }
                    }

                    let (accepted, via_trust) = if trusted_ok {
                        (true, true)
                    } else if let Some(expected) = &args.fixed_code {
                        if challenge_created.elapsed() > Duration::from_secs(120) {
                            let _ = signaling
                                .send(&SignalingMessage::PairResult {
                                    accepted: false,
                                    reason: "Pairing code expired (120s TTL)".into(),
                                    issued_token: String::new(),
                                    host_pubkey_hex: String::new(),
                                })
                                .await;
                            emit_host_event(
                                &event_tx,
                                HostUiEvent::Error("Mã 6 số đã hết hạn (120s)".into()),
                            );
                            break None;
                        } else if verify_fixed_code_ct(expected, &pairing_code) {
                            (true, false)
                        } else {
                            fixed_attempts_left = fixed_attempts_left.saturating_sub(1);
                            let locked = fixed_attempts_left == 0;
                            let _ = signaling
                                .send(&SignalingMessage::PairResult {
                                    accepted: false,
                                    reason: if locked {
                                        "Locked after 5 failed pairing attempts".into()
                                    } else {
                                        format!(
                                            "Invalid pairing code ({fixed_attempts_left} attempts left)"
                                        )
                                    },
                                    issued_token: String::new(),
                                    host_pubkey_hex: String::new(),
                                })
                                .await;
                            if locked {
                                break None;
                            }
                            (false, false)
                        }
                    } else {
                        match challenge.verify(&pairing_code, Instant::now()) {
                            PairingVerifyResult::Accepted => (true, false),
                            PairingVerifyResult::InvalidCode { attempts_left } => {
                                let _ = signaling
                                    .send(&SignalingMessage::PairResult {
                                        accepted: false,
                                        reason: format!(
                                            "Invalid pairing code ({attempts_left} attempts left)"
                                        ),
                                        issued_token: String::new(),
                                        host_pubkey_hex: String::new(),
                                    })
                                    .await;
                                (false, false)
                            }
                            PairingVerifyResult::Expired => {
                                let _ = signaling
                                    .send(&SignalingMessage::PairResult {
                                        accepted: false,
                                        reason: "Pairing code expired".into(),
                                        issued_token: String::new(),
                                        host_pubkey_hex: String::new(),
                                    })
                                    .await;
                                break None;
                            }
                            PairingVerifyResult::Locked => {
                                let _ = signaling
                                    .send(&SignalingMessage::PairResult {
                                        accepted: false,
                                        reason: "Pairing locked".into(),
                                        issued_token: String::new(),
                                        host_pubkey_hex: String::new(),
                                    })
                                    .await;
                                break None;
                            }
                        }
                    };

                    if accepted {
                        let already_trusted = via_trust
                            || store
                                .is_device_trusted_pubkey(&device_id, &client_pubkey_hex)
                                .unwrap_or(false);
                        let clean_name = if device_name.trim().is_empty() {
                            format!("Client-{}", &device_id[..6.min(device_id.len())])
                        } else {
                            device_name.trim().to_string()
                        };
                        emit_host_event(&event_tx, HostUiEvent::Connecting);
                        signaling
                            .send(&SignalingMessage::PairResult {
                                accepted: true,
                                reason: String::new(),
                                issued_token: if via_trust {
                                    "trusted-session".into()
                                } else {
                                    "task4-session".into()
                                },
                                host_pubkey_hex: host_identity.public_key_hex(),
                            })
                            .await?;
                        break Some(AcceptedClientInfo {
                            device_id,
                            name: clean_name,
                            pubkey_hex: client_pubkey_hex,
                            already_trusted,
                        });
                    }
                }
                _ => {}
            }
        };

        if stop_flag.load(Ordering::Relaxed) {
            break;
        }
        let Some(client_info) = accepted_client else {
            tokio::time::sleep(Duration::from_millis(500)).await;
            continue;
        };

        let transport = Arc::new(
            WebRtcTransport::new(&runtime_cfg, args.force_relay, udp_addrs.clone()).await?,
        );
        let video_sender = transport.attach_h264_video_track().await?;

        let handshake = tokio::select! {
            _ = stop_notify.notified() => {
                let _ = transport.close().await;
                break;
            }
            res = transport.establish_as_offerer(
                &mut signaling,
                &host_identity,
                &client_info.pubkey_hex,
                Duration::from_secs(30),
            ) => res
        };

        let route = match handshake {
            Ok(r) => r,
            Err(err) => {
                tracing::warn!(session_id = "webrtc", event = "webrtc_handshake_failed", error = %err, "WebRTC handshake failed");
                emit_host_event(&event_tx, HostUiEvent::Error(format!("{err}")));
                let _ = transport.close().await;
                continue;
            }
        };

        let route_label = match route.mode {
            ConnectionMode::DirectP2P => "Đã kết nối (Direct P2P)".to_string(),
            ConnectionMode::Relay => "Đã kết nối (Relay)".to_string(),
            ConnectionMode::Unknown => "Đã kết nối".to_string(),
        };
        emit_host_event(&event_tx, HostUiEvent::Connected { route_label });

        let dc_deadline = Instant::now() + Duration::from_secs(3);
        while !transport.input_channels_ready() && Instant::now() < dc_deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        if client_info.already_trusted {
            if let Some(ref mac) = host_mac {
                let _ = transport
                    .send_control(&WireMessage::HostNetworkInfo {
                        host_device_id: host_identity.device_id(),
                        host_mac: mac.clone(),
                    })
                    .await;
            }
        }

        let mut pending_trust_client = if !client_info.already_trusted && event_tx.is_some() {
            let fp = pubkey_fingerprint(&client_info.pubkey_hex)
                .unwrap_or_else(|_| client_info.device_id.clone());
            emit_host_event(
                &event_tx,
                HostUiEvent::TrustPrompt {
                    device_id: client_info.device_id.clone(),
                    device_name: client_info.name.clone(),
                    pubkey_fingerprint: fp,
                },
            );
            Some(client_info)
        } else {
            None
        };

        let session_id = next_session_id;
        next_session_id = next_session_id.wrapping_add(1);
        let mut seen_seqs = [0u32; 16];
        let mut seen_cursor = 0usize;
        let _ = elevated_input.try_release_all();
        let _ = injector.release_all();
        let _ = gamepad_injector.release_all();
        let file_peer = AsyncFileTransferPeer::new(receive_dir_shared.lock().clone());
        let (file_out_tx, mut file_out_rx) =
            mpsc::unbounded_channel::<(Vec<WireMessage>, Option<FileTransferUiUpdate>)>();
        let config = AppConfig::default();
        let (init_w, init_h, init_fps) = if args.synthetic {
            (config.target_width, config.target_height, config.target_fps)
        } else if let Some(preset) = args.initial_video_mode {
            preset.dimensions_fps()
        } else {
            (config.target_width, config.target_height, config.target_fps)
        };
        let video_cfg = VideoConfig {
            width: init_w,
            height: init_h,
            fps: init_fps,
            bitrate_bps: args.bitrate_bps,
        };

        let stop = Arc::new(AtomicBool::new(false));
        let keyframe_requested = video_sender.keyframe_requested_handle();
        keyframe_requested.store(true, Ordering::Release);
        let video_target = Arc::new(Mutex::new(DynamicVideoTarget {
            width: video_cfg.width,
            height: video_cfg.height,
            fps: video_cfg.fps,
            bitrate_bps: video_cfg.bitrate_bps,
        }));
        let active_fps = Arc::new(AtomicU32::new(video_cfg.fps));
        let client_audio_enabled = Arc::new(AtomicBool::new(true));
        let (audio_tx, mut audio_rx) = mpsc::channel::<WireMessage>(8);
        let queue = LatestQueue::<EncodedFrame>::new(2);
        let notify_send = Arc::new(Notify::new());
        let frames_sent = Arc::new(AtomicU64::new(0));
        let bytes_sent = Arc::new(AtomicU64::new(0));
        let dropped_frames = Arc::new(AtomicU64::new(0));

        let capture_thread = spawn_capture_encode_thread(
            session_id,
            video_cfg,
            args.synthetic,
            Arc::clone(&stop),
            Arc::clone(&keyframe_requested),
            Arc::clone(&video_target),
            Arc::clone(&active_fps),
            Arc::clone(&queue),
            Arc::clone(&notify_send),
            Arc::clone(&dropped_frames),
        );

        let audio_thread = if args.synthetic {
            None
        } else {
            let host_aud = Arc::clone(&host_audio_flag);
            let client_aud = Arc::clone(&client_audio_enabled);
            Some(WasapiLoopbackCapturer::spawn(
                Arc::clone(&stop),
                Arc::clone(&host_aud),
                move |chunk| {
                    if !client_aud.load(Ordering::Relaxed) {
                        return;
                    }
                    let _ = audio_tx.try_send(WireMessage::AudioFrame {
                        seq: chunk.seq,
                        sample_rate: chunk.sample_rate,
                        channels: chunk.channels,
                        pred_l: chunk.pred_l,
                        idx_l: chunk.idx_l,
                        pred_r: chunk.pred_r,
                        idx_r: chunk.idx_r,
                        data: chunk.data,
                    });
                },
            ))
        };

        let sender_task = {
            let stop_send = Arc::clone(&stop);
            let notify_rx = Arc::clone(&notify_send);
            let queue_send = Arc::clone(&queue);
            let frames_cnt = Arc::clone(&frames_sent);
            let bytes_cnt = Arc::clone(&bytes_sent);
            let fps_ref = Arc::clone(&active_fps);
            let vs = Arc::clone(&video_sender);
            tokio::spawn(async move {
                while !stop_send.load(Ordering::Relaxed) {
                    tokio::select! {
                        _ = notify_rx.notified() => {}
                        _ = tokio::time::sleep(Duration::from_millis(50)) => {}
                    }
                    while let Some(frame) = queue_send.pop() {
                        let fps_now = fps_ref.load(Ordering::Relaxed).max(1);
                        let frame_dur =
                            Duration::from_micros((1_000_000 / u64::from(fps_now)).max(1));
                        match vs
                            .send_h264_frame(
                                &frame.data,
                                frame.is_keyframe,
                                frame_dur,
                                Instant::now(),
                            )
                            .await
                        {
                            Ok(nbytes) => {
                                frames_cnt.fetch_add(1, Ordering::Relaxed);
                                bytes_cnt.fetch_add(nbytes as u64, Ordering::Relaxed);
                            }
                            Err(err) => {
                                tracing::warn!(
                                    session_id,
                                    event = "webrtc_send_video_error",
                                    error = %err,
                                    "Failed sending RTP video frame"
                                );
                                return;
                            }
                        }
                    }
                }
            })
        };

        tracing::info!(
            session_id,
            event = "webrtc_session_started",
            route = %route.display_summary(),
            width = video_cfg.width,
            height = video_cfg.height,
            fps = video_cfg.fps,
            bitrate_kbps = args.bitrate_bps / 1000,
            "WebRTC Host streaming H.264 + WASAPI Audio"
        );

        let mut heartbeat = HeartbeatTracker::new(Duration::from_secs(6));
        let mut timeout_tick = tokio::time::interval(Duration::from_secs(1));
        let mut desktop_poll_tick = tokio::time::interval(Duration::from_millis(250));
        let mut metrics_tick = tokio::time::interval(Duration::from_secs(30));
        metrics_tick.tick().await;
        let mut exit_app = false;

        let (mut last_uac_active, mut last_service_elevated) =
            elevated_input.poll_desktop_uac_state();
        if last_uac_active || last_service_elevated {
            let _ = transport
                .send_control(&WireMessage::HostDesktopState {
                    uac_active: last_uac_active,
                    service_elevated: last_service_elevated,
                })
                .await;
        }
        let mut service_poll_counter = 0u8;

        loop {
            tokio::select! {
                _ = desktop_poll_tick.tick() => {
                    let (uac_active, service_elevated) = elevated_input.poll_desktop_uac_state();
                    if uac_active != last_uac_active || service_elevated != last_service_elevated {
                        last_uac_active = uac_active;
                        last_service_elevated = service_elevated;
                        tracing::info!(
                            session_id,
                            event = "host_desktop_state_changed",
                            uac_active,
                            service_elevated,
                            "Host desktop state changed (UAC/Secure Desktop or Elevated Service)"
                        );
                        let _ = transport
                            .send_control(&WireMessage::HostDesktopState {
                                uac_active,
                                service_elevated,
                            })
                            .await;
                    }
                    service_poll_counter = service_poll_counter.wrapping_add(1);
                    if service_poll_counter.is_multiple_of(16) {
                        emit_host_event(
                            &event_tx,
                            HostUiEvent::ServiceStatus(query_host_service_status()),
                        );
                    }
                }
                _ = tokio::signal::ctrl_c() => {
                    tracing::info!(session_id, event = "host_shutdown", "Ctrl+C received");
                    let _ = transport.send_control(&WireMessage::Disconnect).await;
                    exit_app = true;
                    break;
                }
                _ = stop_notify.notified() => {
                    let _ = transport.send_control(&WireMessage::Disconnect).await;
                    exit_app = true;
                    break;
                }
                decision = async {
                    match args.trust_decision_rx.as_mut() {
                        Some(rx) => rx.recv().await,
                        None => std::future::pending().await,
                    }
                } => {
                    if let Some(dec) = decision {
                        if let Some(peer) = pending_trust_client.take() {
                            if dec == HostTrustDecision::Approve {
                                let mut store = KeyringTrustStore::default();
                                match store.issue_and_store_token(&peer.device_id, &peer.name, &peer.pubkey_hex) {
                                    Ok(raw_token) => {
                                        let grant = WireMessage::TrustGrant {
                                            host_device_id: host_identity.device_id(),
                                            host_name: host_name.clone(),
                                            host_pubkey_hex: host_identity.public_key_hex(),
                                            room_id: args.room.clone(),
                                            issued_token: raw_token.to_string(),
                                            host_mac: host_mac.clone(),
                                        };
                                        if let Err(err) = transport.send_control(&grant).await {
                                            tracing::warn!(session_id, event = "trust_grant_send_failed", error = %err, "Failed sending TrustGrant");
                                        } else {
                                            tracing::info!(session_id, event = "device_trusted_by_host", peer_id = %peer.device_id, "Trusted client saved and TrustGrant delivered");
                                        }
                                        emit_host_event(&event_tx, HostUiEvent::TrustedClientsUpdated);
                                    }
                                    Err(err) => {
                                        tracing::warn!(session_id, event = "trust_store_write_failed", error = %err, "Failed storing trusted client in KeyringTrustStore");
                                        emit_host_event(&event_tx, HostUiEvent::Error(format!("Lưu thiết bị tin cậy thất bại: {err}")));
                                    }
                                }
                            }
                        }
                    }
                }
                _ = metrics_tick.tick() => {
                    let frames = frames_sent.swap(0, Ordering::Relaxed);
                    let bytes = bytes_sent.swap(0, Ordering::Relaxed);
                    let dropped = dropped_frames.swap(0, Ordering::Relaxed);
                    let fps = (frames as f64 / 30.0).round() as u32;
                    let bitrate_kbps = ((bytes as f64 * 8.0) / 30_000.0).round() as u32;
                    let ram_mb = process_working_set_mb();
                    tracing::info!(
                        session_id,
                        event = "session_metrics",
                        fps,
                        rtt_ms = 0,
                        bitrate_kbps,
                        dropped_frames = dropped,
                        pli_requests = video_sender.pli_received_count(),
                        ram_mb = format!("{ram_mb:.1}"),
                        "WebRTC Host 30s session metrics"
                    );
                    emit_host_event(&event_tx, HostUiEvent::Metrics(SessionMetrics {
                        fps,
                        rtt_ms: 0,
                        bitrate_kbps,
                        dropped_frames: dropped,
                        ram_mb,
                    }));
                }
                _ = timeout_tick.tick() => {
                    if heartbeat.is_timed_out() {
                        tracing::warn!(
                            session_id,
                            event = "session_timeout",
                            "WebRTC Client heartbeat timed out; returning host to idle"
                        );
                        break;
                    }
                }
                maybe_path = async {
                    match args.file_send_rx.as_mut() {
                        Some(rx) => rx.recv().await,
                        None => std::future::pending().await,
                    }
                } => {
                    if let Some(path) = maybe_path {
                        emit_host_event(
                            &event_tx,
                            HostUiEvent::FileTransferStatus("Đang chuẩn bị file (tính SHA-256)...".into()),
                        );
                        let peer_clone = file_peer.clone();
                        let tx_out = file_out_tx.clone();
                        let ev_tx_err = event_tx.clone();
                        tokio::spawn(async move {
                            match peer_clone.start_send(path).await {
                                Ok((msgs, ui)) => {
                                    let _ = tx_out.send((msgs, Some(ui)));
                                }
                                Err(err) => {
                                    emit_host_event(&ev_tx_err, HostUiEvent::FileTransferStatus(format!("Không thể gửi file: {err}")));
                                }
                            }
                        });
                    }
                }
                maybe_offer_dec = async {
                    match args.file_offer_decision_rx.as_mut() {
                        Some(rx) => rx.recv().await,
                        None => std::future::pending().await,
                    }
                } => {
                    if let Some(accepted) = maybe_offer_dec {
                        emit_host_event(&event_tx, HostUiEvent::ClearFileOfferPrompt);
                        let peer_clone = file_peer.clone();
                        let tx_out = file_out_tx.clone();
                        tokio::spawn(async move {
                            let (msgs, ui) = peer_clone.respond_pending_offer(accepted).await;
                            let _ = tx_out.send((msgs, Some(ui)));
                        });
                    }
                }
                Some(audio_msg) = audio_rx.recv() => {
                    let _ = transport.send_control(&audio_msg).await;
                }
                Some((msgs, ui_opt)) = file_out_rx.recv() => {
                    if let Some(ui) = ui_opt {
                        if ui.awaiting_confirm {
                            emit_host_event(&event_tx, HostUiEvent::FileOfferPrompt(ui.label));
                        } else {
                            emit_host_event(&event_tx, HostUiEvent::FileTransferStatus(ui.label));
                        }
                    }
                    for m in msgs {
                        if let Err(err) = transport.send_control(&m).await {
                            tracing::warn!(session_id, event = "host_file_send_error", error = %err, "Failed sending file message");
                            break;
                        }
                    }
                }
                maybe_msg = transport.recv_control() => {
                    let Some(msg) = maybe_msg else {
                        tracing::info!(session_id, event = "datachannel_closed", "WebRTC DataChannel closed");
                        break;
                    };
                    match msg {
                        WireMessage::Ping { timestamp_us } => {
                            heartbeat.mark_rx();
                            let _ = transport.send_control(&WireMessage::Pong { timestamp_us }).await;
                        }
                        WireMessage::RequestKeyframe => {
                            heartbeat.mark_rx();
                            video_sender.request_keyframe();
                        }
                        WireMessage::SetBitrate { bitrate_kbps } => {
                            heartbeat.mark_rx();
                            let clamped =
                                clamp_video_bitrate_bps(bitrate_kbps.saturating_mul(1000));
                            video_target.lock().bitrate_bps = clamped;
                            tracing::info!(
                                session_id,
                                event = "client_bitrate_requested",
                                bitrate_kbps = clamped / 1000,
                                "Client requested WebRTC video bitrate"
                            );
                        }
                        WireMessage::SetVideoMode {
                            width,
                            height,
                            fps,
                            bitrate_kbps,
                        } => {
                            heartbeat.mark_rx();
                            let (w, h, f) = if args.synthetic {
                                (
                                    config.target_width,
                                    config.target_height,
                                    fps.clamp(15, 60),
                                )
                            } else {
                                sanitize_video_dims_fps(width, height, fps)
                            };
                            let clamped =
                                clamp_video_bitrate_bps(bitrate_kbps.saturating_mul(1000));
                            *video_target.lock() = DynamicVideoTarget {
                                width: w,
                                height: h,
                                fps: f,
                                bitrate_bps: clamped,
                            };
                            tracing::info!(
                                session_id,
                                event = "client_video_mode_requested",
                                width = w,
                                height = h,
                                fps = f,
                                bitrate_kbps = clamped / 1000,
                                "Client requested WebRTC video mode"
                            );
                        }
                        WireMessage::SetAudioEnabled { enabled } => {
                            heartbeat.mark_rx();
                            client_audio_enabled.store(enabled, Ordering::Relaxed);
                        }
                        WireMessage::Input(ev) => {
                            heartbeat.mark_rx();
                            let allowed = input_flag.load(Ordering::Relaxed);
                            gamepad_injector.set_enabled(allowed);
                            if allowed {
                                inject_remote_event(
                                    session_id,
                                    &mut injector,
                                    &mut gamepad_injector,
                                    &mut elevated_input,
                                    &ev,
                                );
                            } else {
                                let _ = elevated_input.try_release_all();
                                let _ = injector.release_all();
                                let _ = gamepad_injector.release_all();
                            }
                        }
                        WireMessage::ReliableInput { seq, event } => {
                            heartbeat.mark_rx();
                            let _ = transport.send_control(&WireMessage::InputAck { seq }).await;
                            if !seen_seqs.contains(&seq) {
                                seen_seqs[seen_cursor] = seq;
                                seen_cursor = (seen_cursor + 1) % seen_seqs.len();
                                let allowed = input_flag.load(Ordering::Relaxed);
                                gamepad_injector.set_enabled(allowed);
                                if allowed {
                                    inject_remote_event(
                                        session_id,
                                        &mut injector,
                                        &mut gamepad_injector,
                                        &mut elevated_input,
                                        &event,
                                    );
                                } else {
                                    let _ = elevated_input.try_release_all();
                                    let _ = injector.release_all();
                                    let _ = gamepad_injector.release_all();
                                }
                            }
                        }
                        WireMessage::Disconnect => {
                            tracing::info!(session_id, event = "client_disconnected", "Client disconnected gracefully");
                            break;
                        }
                        other => {
                            let recv_dir = if matches!(other, WireMessage::FileOffer { .. }) {
                                Some(receive_dir_shared.lock().clone())
                            } else {
                                None
                            };
                            let peer_clone = file_peer.clone();
                            let tx_out = file_out_tx.clone();
                            heartbeat.mark_rx();
                            tokio::spawn(async move {
                                if let Some(dir) = recv_dir {
                                    peer_clone.set_receive_dir(dir).await;
                                }
                                if let Some((replies, ui_opt)) = peer_clone.handle_message(other).await {
                                    let _ = tx_out.send((replies, ui_opt));
                                }
                            });
                        }
                    }
                }
            }
        }

        let _ = elevated_input.try_release_all();
        let _ = injector.release_all();
        let _ = gamepad_injector.release_all();
        let _ = file_peer.cancel_active().await;
        stop.store(true, Ordering::Relaxed);
        emit_host_event(&event_tx, HostUiEvent::ClearTrustPrompt);
        emit_host_event(&event_tx, HostUiEvent::ClearFileOfferPrompt);
        notify_send.notify_waiters();
        let _ = tokio::task::spawn_blocking(move || {
            let _ = capture_thread.join();
            if let Some(aud_h) = audio_thread {
                let _ = aud_h.join();
            }
        })
        .await;
        sender_task.abort();
        let _ = sender_task.await;
        let _ = transport.close().await;

        if exit_app || stop_flag.load(Ordering::Relaxed) {
            break;
        }
    }

    emit_host_event(&event_tx, HostUiEvent::Stopped);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_valid_room_id_and_pairing_code() {
        let room = generate_room_id();
        assert!(room.starts_with("fd-"));
        assert_eq!(room.len(), 9);
        assert!(room[3..].chars().all(|c| c.is_ascii_hexdigit()));

        let code = generate_pairing_code();
        assert_eq!(code.len(), 6);
        assert!(code.chars().all(|c| c.is_ascii_digit()));
        assert!(verify_fixed_code_ct(&code, &code));
        assert!(!verify_fixed_code_ct("123456", "654321"));
    }
}
