use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use fastdesk_codec::{DecodedFrame, OpenH264Decoder, VideoDecoder};
use fastdesk_core::{init_tracing, HeartbeatTracker, LatestQueue, MetricsAggregator, SessionState};
use fastdesk_input::slint_key_to_vk;
use fastdesk_network::{
    FrameReassembler, IncomingPacket, LanUdpTransport, ReassembleStatus, SessionTransport,
    MAX_UDP_DATAGRAM_BYTES,
};
use fastdesk_protocol::{
    map_client_pos_to_video_norm, ButtonState, InputEvent, MouseButton, WireMessage,
};
use fastdesk_ui::{apply_session_state, MainWindow, VideoSurface};
use parking_lot::Mutex;
use slint::{ComponentHandle, Weak};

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

#[derive(Clone)]
struct InputSender {
    latest_mouse: Arc<Mutex<Option<(u16, u16)>>>,
    mouse_notify: Arc<tokio::sync::Notify>,
    pending_reliable: Arc<Mutex<Vec<PendingReliable>>>,
    reliable_notify: Arc<tokio::sync::Notify>,
    wheel_tx: crossbeam_channel::Sender<(i16, i16)>,
    next_seq: Arc<AtomicU32>,
}

impl InputSender {
    fn new(wheel_tx: crossbeam_channel::Sender<(i16, i16)>) -> Self {
        Self {
            latest_mouse: Arc::new(Mutex::new(None)),
            mouse_notify: Arc::new(tokio::sync::Notify::new()),
            pending_reliable: Arc::new(Mutex::new(Vec::with_capacity(16))),
            reliable_notify: Arc::new(tokio::sync::Notify::new()),
            wheel_tx,
            next_seq: Arc::new(AtomicU32::new(1)),
        }
    }

    fn send_mouse_move(&self, x_norm: u16, y_norm: u16) {
        *self.latest_mouse.lock() = Some((x_norm, y_norm));
        self.mouse_notify.notify_one();
    }

    fn send_reliable(&self, event: InputEvent) {
        let seq = self.next_seq.fetch_add(1, Ordering::Relaxed);
        {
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
        self.reliable_notify.notify_one();
    }

    fn send_wheel(&self, dx: i16, dy: i16) {
        let _ = self.wheel_tx.try_send((dx, dy));
        self.reliable_notify.notify_one();
    }
}

struct ClientSessionHandle {
    stop: Arc<AtomicBool>,
    input_sender: InputSender,
    runtime_thread: Option<std::thread::JoinHandle<()>>,
    decode_thread: Option<std::thread::JoinHandle<()>>,
}

impl ClientSessionHandle {
    fn shutdown(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.input_sender.mouse_notify.notify_waiters();
        self.input_sender.reliable_notify.notify_waiters();
        if let Some(h) = self.runtime_thread.take() {
            let _ = h.join();
        }
        if let Some(h) = self.decode_thread.take() {
            let _ = h.join();
        }
    }
}

fn start_client_session(
    target_addr: SocketAddr,
    weak_window: Weak<MainWindow>,
    surface: Arc<Mutex<VideoSurface>>,
) -> ClientSessionHandle {
    let stop = Arc::new(AtomicBool::new(false));
    let encoded_queue = LatestQueue::<EncodedPacket>::new(2);
    let (tx_wake_dec, rx_wake_dec) = crossbeam_channel::bounded::<()>(1);
    let (tx_to_ui, rx_from_dec) = crossbeam_channel::bounded::<DecodedFrame>(2);
    let (tx_recycle, rx_recycle) = crossbeam_channel::bounded::<DecodedFrame>(3);
    let (wheel_tx, wheel_rx) = crossbeam_channel::bounded::<(i16, i16)>(8);
    let input_sender = InputSender::new(wheel_tx);

    for _ in 0..2 {
        let _ = tx_recycle.try_send(DecodedFrame {
            width: 1280,
            height: 720,
            timestamp_us: 0,
            rgba: vec![0u8; 1280 * 720 * 4],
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
            if queue_dec.pop().is_none() {
                match rx_wake_dec.recv_timeout(Duration::from_millis(50)) {
                    Ok(()) => {}
                    Err(crossbeam_channel::RecvTimeoutError::Timeout) => continue,
                    Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
                }
            }
            while let Some(pkt) = queue_dec.pop() {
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

                    if tx_to_ui.try_send(work_frame).is_ok() {
                        let weak_ui = weak_dec.clone();
                        let surf_ui = Arc::clone(&surf_dec);
                        let rx_ui = rx_from_dec.clone();
                        let tx_rec_ui = tx_recycle.clone();
                        let fps_val = fps_dec.load(Ordering::Relaxed);
                        let rtt_val = rtt_dec.load(Ordering::Relaxed);

                        let _ = slint::invoke_from_event_loop(move || {
                            while let Ok(frame) = rx_ui.try_recv() {
                                if let Some(win) = weak_ui.upgrade() {
                                    let mut s = surf_ui.lock();
                                    if let Some(img) =
                                        s.update_rgba(frame.width, frame.height, &frame.rgba)
                                    {
                                        win.set_video_frame(img);
                                        win.set_has_frame(true);
                                    }
                                    win.set_fps(fps_val as i32);
                                    win.set_latency_ms(rtt_val as i32);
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
                    } else {
                        work_frame = rx_recycle.try_recv().unwrap_or_else(|_| DecodedFrame {
                            width: 1280,
                            height: 720,
                            timestamp_us: 0,
                            rgba: vec![0u8; 1280 * 720 * 4],
                        });
                    }
                }
            }
        }
    });

    let stop_net = Arc::clone(&stop);
    let inp_net = input_sender.clone();
    let queue_net = Arc::clone(&encoded_queue);
    let dropped_net = Arc::clone(&dropped_atomic);
    let runtime_thread = std::thread::spawn(move || {
        let rt = match tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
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
                width: 1280,
                height: 720,
                fps: 30,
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

            while !stop_net.load(Ordering::Relaxed) {
                tokio::select! {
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
                    }
                    _ = inp_net.mouse_notify.notified() => {
                        let pos = inp_net.latest_mouse.lock().take();
                        if let Some((x_norm, y_norm)) = pos {
                            let _ = transport
                                .send_control(&WireMessage::Input(InputEvent::MouseMove { x_norm, y_norm }))
                                .await;
                        }
                    }
                    _ = inp_net.reliable_notify.notified() => {
                        while let Ok((dx, dy)) = wheel_rx.try_recv() {
                            let _ = transport
                                .send_control(&WireMessage::Input(InputEvent::MouseWheel {
                                    delta_x: dx,
                                    delta_y: dy,
                                }))
                                .await;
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
                            IncomingPacket::Control(WireMessage::Disconnect) => {
                                let weak_disc = weak_window.clone();
                                let _ = slint::invoke_from_event_loop(move || {
                                    if let Some(win) = weak_disc.upgrade() {
                                        apply_session_state(&win, &SessionState::Disconnected);
                                    }
                                });
                                break;
                            }
                            _ => {}
                        }
                    }
                }
            }

            let _ = transport.send_control(&WireMessage::Disconnect).await;
            let _ = transport.send_control(&WireMessage::Disconnect).await;
        });
    });

    ClientSessionHandle {
        stop,
        input_sender,
        runtime_thread: Some(runtime_thread),
        decode_thread: Some(decode_thread),
    }
}

fn main() -> Result<()> {
    init_tracing("fastdesk-client");

    let window = MainWindow::new()?;
    apply_session_state(&window, &SessionState::Disconnected);

    let surface = Arc::new(Mutex::new(VideoSurface::new(1280, 720)));
    let active_session = Arc::new(Mutex::new(Option::<ClientSessionHandle>::None));

    let weak_connect = window.as_weak();
    let sess_connect = Arc::clone(&active_session);
    let surf_connect = Arc::clone(&surface);
    window.on_connect_requested(move |addr_text| {
        let Some(win) = weak_connect.upgrade() else {
            return;
        };
        let raw = addr_text.to_string();
        match raw.parse::<SocketAddr>() {
            Ok(addr) => {
                if let Some(old) = sess_connect.lock().take() {
                    old.shutdown();
                }
                apply_session_state(&win, &SessionState::Connecting);
                let handle =
                    start_client_session(addr, weak_connect.clone(), Arc::clone(&surf_connect));
                *sess_connect.lock() = Some(handle);
            }
            Err(err) => {
                apply_session_state(
                    &win,
                    &SessionState::Error(format!("Invalid host address '{raw}': {err}")),
                );
            }
        }
    });

    let weak_disconnect = window.as_weak();
    let sess_disconnect = Arc::clone(&active_session);
    window.on_disconnect_requested(move || {
        if let Some(old) = sess_disconnect.lock().take() {
            old.shutdown();
        }
        if let Some(win) = weak_disconnect.upgrade() {
            apply_session_state(&win, &SessionState::Disconnected);
        }
    });

    let sess_move = Arc::clone(&active_session);
    window.on_pointer_moved(move |x, y, w, h| {
        if let Some((xn, yn)) = map_client_pos_to_video_norm(x, y, w, h, 1280.0, 720.0) {
            if let Some(sess) = sess_move.lock().as_ref() {
                sess.input_sender.send_mouse_move(xn, yn);
            }
        }
    });

    let sess_btn = Arc::clone(&active_session);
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
        if let Some(sess) = sess_btn.lock().as_ref() {
            if let Some((xn, yn)) = map_client_pos_to_video_norm(x, y, w, h, 1280.0, 720.0) {
                sess.input_sender.send_mouse_move(xn, yn);
            }
            sess.input_sender
                .send_reliable(InputEvent::MouseButton { button, state });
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
    window.on_key_input(move |text, pressed| {
        if let Some((vk, sc)) = slint_key_to_vk(text.as_str()) {
            let state = if pressed {
                ButtonState::Pressed
            } else {
                ButtonState::Released
            };
            if let Some(sess) = sess_key.lock().as_ref() {
                sess.input_sender.send_reliable(InputEvent::KeyEvent {
                    virtual_key: vk,
                    scan_code: sc,
                    state,
                });
            }
        }
    });

    window.run()?;

    if let Some(old) = active_session.lock().take() {
        old.shutdown();
    }
    Ok(())
}
