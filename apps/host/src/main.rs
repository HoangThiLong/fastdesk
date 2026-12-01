use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use fastdesk_capture::{DxgiCapturer, ScreenCapturer};
use fastdesk_codec::{EncodedFrame, OpenH264Encoder, VideoConfig, VideoEncoder};
use fastdesk_core::{
    init_tracing, process_working_set_mb, AppConfig, HeartbeatTracker, LatestQueue,
};
use fastdesk_input::{InputInjector, Win32InputInjector};
use fastdesk_network::{IncomingPacket, LanUdpTransport, MAX_UDP_DATAGRAM_BYTES};
use fastdesk_protocol::WireMessage;
use tokio::sync::Notify;

struct ActiveSession {
    peer: SocketAddr,
    session_id: u64,
    stop: Arc<AtomicBool>,
    keyframe_requested: Arc<AtomicBool>,
    notify_send: Arc<Notify>,
    capture_thread: Option<std::thread::JoinHandle<()>>,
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
        if let Some(handle) = self.capture_thread.take() {
            let _ = tokio::task::spawn_blocking(move || {
                let _ = handle.join();
            })
            .await;
        }
        self.sender_task.abort();
        let _ = self.sender_task.await;
    }
}

fn spawn_capture_encode_thread(
    session_id: u64,
    video_cfg: VideoConfig,
    stop: Arc<AtomicBool>,
    keyframe_requested: Arc<AtomicBool>,
    queue: Arc<LatestQueue<EncodedFrame>>,
    notify_send: Arc<Notify>,
    dropped_frames: Arc<AtomicU64>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut capturer = match DxgiCapturer::new(video_cfg.width, video_cfg.height) {
            Ok(c) => c,
            Err(err) => {
                tracing::error!(
                    session_id,
                    event = "capture_init_failed",
                    error = %err,
                    "Failed to initialize DXGI capturer"
                );
                return;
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

        let frame_interval = Duration::from_secs_f64(1.0 / f64::from(video_cfg.fps));
        let mut last_bgra = vec![0u8; (video_cfg.width * video_cfg.height * 4) as usize];
        let mut has_first_frame = false;
        let stride = video_cfg.width * 4;
        let start = Instant::now();

        while !stop.load(Ordering::Relaxed) {
            let tick = Instant::now();

            let mut updated = false;
            match capturer.capture_next(16) {
                Ok(Some(frame)) => {
                    last_bgra.copy_from_slice(&frame.data);
                    has_first_frame = true;
                    updated = true;
                }
                Ok(None) => {}
                Err(err) => {
                    tracing::warn!(
                        session_id,
                        event = "capture_error",
                        error = %err,
                        "DXGI capture frame error"
                    );
                }
            }

            let kf_req = keyframe_requested.swap(false, Ordering::Relaxed);
            if kf_req {
                encoder.force_keyframe();
            }

            if has_first_frame && (updated || kf_req) {
                let ts_us = start.elapsed().as_micros() as u64;
                match encoder.encode_bgra(&last_bgra, stride, ts_us) {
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

            let elapsed = tick.elapsed();
            if elapsed < frame_interval {
                std::thread::sleep(frame_interval - elapsed);
            }
        }

        tracing::info!(
            session_id,
            event = "capture_thread_stopped",
            "Host capture/encode thread exited cleanly"
        );
    })
}

fn run_smoke_capture(target_frames: u32, synthetic: bool) -> Result<()> {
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

async fn run_host_server(bind_addr: SocketAddr, enable_input: bool) -> Result<()> {
    let config = AppConfig {
        host_bind: bind_addr,
        ..AppConfig::default()
    };
    let transport = Arc::new(LanUdpTransport::bind(config.host_bind, None).await?);
    let mut injector = Win32InputInjector::new(enable_input);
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

    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                tracing::info!(session_id = "none", event = "host_shutdown", "Ctrl+C received");
                break;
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

                        let video_cfg = VideoConfig {
                            width: config.target_width,
                            height: config.target_height,
                            fps: config.target_fps,
                            bitrate_bps: 3_000_000,
                        };
                        let stop = Arc::new(AtomicBool::new(false));
                        let keyframe_requested = Arc::new(AtomicBool::new(true));
                        let queue = LatestQueue::<EncodedFrame>::new(2);
                        let notify_send = Arc::new(Notify::new());
                        let frames_sent = Arc::new(AtomicU64::new(0));
                        let bytes_sent = Arc::new(AtomicU64::new(0));
                        let dropped_frames = Arc::new(AtomicU64::new(0));

                        let capture_thread = spawn_capture_encode_thread(
                            session_id,
                            video_cfg,
                            Arc::clone(&stop),
                            Arc::clone(&keyframe_requested),
                            Arc::clone(&queue),
                            Arc::clone(&notify_send),
                            Arc::clone(&dropped_frames),
                        );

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
                            notify_send,
                            capture_thread: Some(capture_thread),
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
                    WireMessage::Input(ev) => {
                        if let Some(sess) = active.as_mut().filter(|s| s.peer == from) {
                            sess.heartbeat.mark_rx();
                            if let Err(err) = injector.inject(&ev) {
                                tracing::debug!(
                                    session_id = sess.session_id,
                                    event = "input_inject_error",
                                    error = %err,
                                    "SendInput failed"
                                );
                            }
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
                                if let Err(err) = injector.inject(&event) {
                                    tracing::debug!(
                                        session_id = sess.session_id,
                                        event = "reliable_input_inject_error",
                                        error = %err,
                                        "SendInput failed"
                                    );
                                }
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
                            let _ = injector.release_all();
                            old.shutdown().await;
                            transport.set_peer(None).await;
                        }
                    }
                    _ => {}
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

#[tokio::main]
async fn main() -> Result<()> {
    init_tracing("fastdesk-host");

    let args: Vec<String> = std::env::args().collect();
    if args
        .iter()
        .any(|a| a == "--smoke-capture" || a == "--smoke-synthetic")
    {
        let synthetic = args.iter().any(|a| a == "--smoke-synthetic");
        let flag = if synthetic {
            "--smoke-synthetic"
        } else {
            "--smoke-capture"
        };
        let frames = args
            .windows(2)
            .find(|w| w[0] == flag)
            .and_then(|w| w[1].parse::<u32>().ok())
            .unwrap_or(150);
        return tokio::task::spawn_blocking(move || run_smoke_capture(frames, synthetic)).await?;
    }

    let enable_input = args.iter().any(|a| a == "--enable-input");
    let bind_addr = args
        .windows(2)
        .find(|w| w[0] == "--bind")
        .and_then(|w| w[1].parse::<SocketAddr>().ok())
        .unwrap_or_else(|| AppConfig::default().host_bind);

    run_host_server(bind_addr, enable_input).await
}
