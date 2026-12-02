use std::future::Future;
use std::io::{self, IoSliceMut};
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use fastdesk_core::{DeviceIdentity, LocalRuntimeConfig};
use fastdesk_network::{SessionTransport, WebRtcTransport};
use fastdesk_protocol::{ButtonState, InputEvent, MouseButton, WireMessage};
use webrtc::peer_connection::RTCPeerConnectionState;
use webrtc::runtime::mock::{MockRuntime, MockUDPNetwork};
use webrtc::runtime::{
    AsyncInterval, AsyncTcpListener, AsyncTcpStream, AsyncUdpSocket, JoinHandle, RecvMeta, Runtime,
    Transmit,
};

#[derive(Debug)]
struct LossyUdpSocket {
    inner: Arc<dyn AsyncUdpSocket>,
    loss_enabled: Arc<AtomicBool>,
    drop_every_n: u64,
    tx_counter: AtomicU64,
    udp_dropped: Arc<AtomicU64>,
    udp_sent: Arc<AtomicU64>,
}

impl AsyncUdpSocket for LossyUdpSocket {
    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.inner.local_addr()
    }

    fn poll_send(&self, cx: &mut Context<'_>, transmit: &Transmit<'_>) -> Poll<io::Result<usize>> {
        if self.loss_enabled.load(Ordering::Relaxed) && self.drop_every_n > 0 {
            let n = self.tx_counter.fetch_add(1, Ordering::Relaxed) + 1;
            if n.is_multiple_of(self.drop_every_n) {
                self.udp_dropped.fetch_add(1, Ordering::Relaxed);
                return Poll::Ready(Ok(transmit.contents.len()));
            }
        }
        self.udp_sent.fetch_add(1, Ordering::Relaxed);
        self.inner.poll_send(cx, transmit)
    }

    fn poll_recv(
        &self,
        cx: &mut Context<'_>,
        bufs: &mut [IoSliceMut<'_>],
        meta: &mut [RecvMeta],
    ) -> Poll<io::Result<usize>> {
        self.inner.poll_recv(cx, bufs, meta)
    }
}

#[derive(Debug)]
struct LossyMockRuntime {
    inner: Arc<MockRuntime>,
    loss_enabled: Arc<AtomicBool>,
    drop_every_n: u64,
    udp_dropped: Arc<AtomicU64>,
    udp_sent: Arc<AtomicU64>,
}

impl Runtime for LossyMockRuntime {
    fn spawn(&self, future: Pin<Box<dyn Future<Output = ()> + Send>>) -> Box<dyn JoinHandle> {
        self.inner.spawn(future)
    }

    fn spawn_reactor(
        &self,
        reactor_pool_size: usize,
        future: Pin<Box<dyn Future<Output = ()> + Send>>,
    ) -> Box<dyn JoinHandle> {
        self.inner.spawn_reactor(reactor_pool_size, future)
    }

    fn wrap_udp_socket(&self, socket: std::net::UdpSocket) -> io::Result<Arc<dyn AsyncUdpSocket>> {
        let inner = self.inner.wrap_udp_socket(socket)?;
        Ok(Arc::new(LossyUdpSocket {
            inner,
            loss_enabled: Arc::clone(&self.loss_enabled),
            drop_every_n: self.drop_every_n,
            tx_counter: AtomicU64::new(0),
            udp_dropped: Arc::clone(&self.udp_dropped),
            udp_sent: Arc::clone(&self.udp_sent),
        }))
    }

    fn wrap_tcp_listener(
        &self,
        listener: std::net::TcpListener,
    ) -> io::Result<Arc<dyn AsyncTcpListener>> {
        self.inner.wrap_tcp_listener(listener)
    }

    fn connect_tcp<'a>(
        &'a self,
        remote_addr: SocketAddr,
    ) -> Pin<Box<dyn Future<Output = io::Result<Arc<dyn AsyncTcpStream>>> + Send + 'a>> {
        self.inner.connect_tcp(remote_addr)
    }

    fn resolve_host<'a>(
        &'a self,
        host: &'a str,
    ) -> Pin<Box<dyn Future<Output = io::Result<Vec<SocketAddr>>> + Send + 'a>> {
        self.inner.resolve_host(host)
    }

    fn now(&self) -> Instant {
        self.inner.now()
    }

    fn sleep(&self, duration: Duration) -> Pin<Box<dyn Future<Output = ()> + Send + 'static>> {
        self.inner.sleep(duration)
    }

    fn interval(&self, period: Duration) -> Box<dyn AsyncInterval> {
        self.inner.interval(period)
    }

    fn block_on(&self, future: Pin<Box<dyn Future<Output = ()> + '_>>) {
        self.inner.block_on(future)
    }

    fn yield_now(&self) -> Pin<Box<dyn Future<Output = ()> + Send + 'static>> {
        self.inner.yield_now()
    }

    fn name(&self) -> &'static str {
        "lossy-mock"
    }
}

fn advance_both(a: &MockRuntime, b: &MockRuntime, step: Duration) {
    a.clock().advance(step);
    b.clock().advance(step);
    std::thread::yield_now();
    std::thread::sleep(Duration::from_millis(2));
}

#[test]
fn webrtc_input_channels_coalesce_heartbeat_and_survive_10pct_packet_loss() {
    fastdesk_core::init_tracing("webrtc_input_loss_test");

    let network = Arc::new(MockUDPNetwork::new());
    let host_mock = Arc::new(MockRuntime::with_network(Arc::clone(&network)));
    let client_mock = Arc::new(MockRuntime::with_network(Arc::clone(&network)));

    let offset = Duration::from_secs(3600);
    host_mock.clock().advance(offset);
    client_mock.clock().advance(offset);

    let loss_enabled = Arc::new(AtomicBool::new(false));
    let client_udp_dropped = Arc::new(AtomicU64::new(0));
    let client_udp_sent = Arc::new(AtomicU64::new(0));
    let host_udp_dropped = Arc::new(AtomicU64::new(0));
    let host_udp_sent = Arc::new(AtomicU64::new(0));

    let host_rt: Arc<dyn Runtime> = Arc::new(LossyMockRuntime {
        inner: Arc::clone(&host_mock),
        loss_enabled: Arc::clone(&loss_enabled),
        drop_every_n: 10, // 10% simulated packet loss
        udp_dropped: Arc::clone(&host_udp_dropped),
        udp_sent: Arc::clone(&host_udp_sent),
    });
    let client_rt: Arc<dyn Runtime> = Arc::new(LossyMockRuntime {
        inner: Arc::clone(&client_mock),
        loss_enabled: Arc::clone(&loss_enabled),
        drop_every_n: 10, // 10% simulated packet loss
        udp_dropped: Arc::clone(&client_udp_dropped),
        udp_sent: Arc::clone(&client_udp_sent),
    });

    let host_drive = Arc::clone(&host_mock);
    let client_drive = Arc::clone(&client_mock);

    host_mock.block_on(Box::pin(async move {
        let mut cfg = LocalRuntimeConfig::default();
        cfg.stun_urls.clear();

        let host_id = DeviceIdentity::generate();
        let client_id = DeviceIdentity::generate();

        let host =
            WebRtcTransport::with_runtime(&cfg, false, host_rt, vec!["127.0.0.1:0".to_string()])
                .await
                .expect("build host peer");
        let client =
            WebRtcTransport::with_runtime(&cfg, false, client_rt, vec!["127.0.0.1:0".to_string()])
                .await
                .expect("build client peer");

        host.create_input_channels()
            .await
            .expect("create host input channels");

        let (offer_sdp, offer_sig) = host.create_signed_offer(&host_id).await.expect("offer");
        let (answer_sdp, answer_sig) = client
            .accept_signed_offer_and_create_answer(
                &client_id,
                &host_id.public_key_hex(),
                &offer_sdp,
                &offer_sig,
            )
            .await
            .expect("answer");
        host.accept_signed_answer(&client_id.public_key_hex(), &answer_sdp, &answer_sig)
            .await
            .expect("accept answer");

        let mut host_connected = false;
        let mut client_connected = false;
        for _ in 0..200 {
            for c in host.drain_ice_candidates().await {
                let _ = client.add_ice_candidate(c).await;
            }
            for c in client.drain_ice_candidates().await {
                let _ = host.add_ice_candidate(c).await;
            }
            for st in host.drain_connection_states().await {
                if st == RTCPeerConnectionState::Connected {
                    host_connected = true;
                }
            }
            for st in client.drain_connection_states().await {
                if st == RTCPeerConnectionState::Connected {
                    client_connected = true;
                }
            }
            if host_connected
                && client_connected
                && host.input_channels_ready()
                && client.input_channels_ready()
            {
                break;
            }
            advance_both(&host_drive, &client_drive, Duration::from_millis(50));
        }

        assert!(host.input_channels_ready() && client.input_channels_ready());

        // Turn on 10% bidirectional UDP packet loss for live input traffic.
        loss_enabled.store(true, Ordering::Release);

        // Send 60 rapid MouseMove events spaced 4 ms apart (coalescing in 16 ms windows),
        // 8 MouseWheel events (unreliable), and 6 ReliableInput events (clicks & keys).
        let mut reliable_sent = Vec::new();
        let mut received = Vec::new();

        for idx in 0..60u16 {
            client
                .send_control(&WireMessage::Input(InputEvent::MouseMove {
                    x_norm: 1000 + idx * 100,
                    y_norm: 2000 + idx * 50,
                }))
                .await
                .expect("send move");

            if idx % 8 == 0 {
                client
                    .send_control(&WireMessage::Input(InputEvent::MouseWheel {
                        delta_x: 0,
                        delta_y: 120,
                    }))
                    .await
                    .expect("send wheel");
            }

            if idx % 10 == 5 {
                let seq = u32::from(idx / 10) + 1;
                let msg = if seq % 2 == 1 {
                    WireMessage::ReliableInput {
                        seq,
                        event: InputEvent::MouseButton {
                            button: MouseButton::Left,
                            state: ButtonState::Pressed,
                        },
                    }
                } else {
                    WireMessage::ReliableInput {
                        seq,
                        event: InputEvent::KeyEvent {
                            virtual_key: 0x41,
                            scan_code: 0x1E,
                            state: ButtonState::Pressed,
                        },
                    }
                };
                client.send_control(&msg).await.expect("send reliable");
                reliable_sent.push(msg);
            }

            advance_both(&host_drive, &client_drive, Duration::from_millis(4));
            while let Some(m) = host.try_recv_control().await {
                received.push(m);
            }
        }

        // Advance 2.5 s so 100 ms InputHeartbeats + SCTP retransmissions settle under 10% loss.
        for _ in 0..125 {
            advance_both(&host_drive, &client_drive, Duration::from_millis(20));
            while let Some(m) = host.try_recv_control().await {
                received.push(m);
            }
        }

        let client_stats = client.input_channel_stats();
        let host_stats = host.input_channel_stats();
        let total_udp_dropped =
            client_udp_dropped.load(Ordering::Relaxed) + host_udp_dropped.load(Ordering::Relaxed);

        tracing::info!(
            session_id = "loss_sim",
            event = "packet_loss_simulation_summary",
            client_udp_sent = client_udp_sent.load(Ordering::Relaxed),
            client_udp_dropped = client_udp_dropped.load(Ordering::Relaxed),
            host_udp_dropped = host_udp_dropped.load(Ordering::Relaxed),
            client_unreliable_tx = client_stats.unreliable_tx_packets,
            client_coalesced_moves = client_stats.unreliable_coalesced_moves,
            client_hb_tx = client_stats.unreliable_heartbeat_tx,
            host_unreliable_rx = host_stats.unreliable_rx_packets,
            host_hb_rx = host_stats.unreliable_heartbeat_rx,
            host_hb_lost = host_stats.unreliable_heartbeat_lost,
            client_reliable_tx = client_stats.reliable_tx_packets,
            host_reliable_rx = host_stats.reliable_rx_packets,
            "10% UDP packet loss WebRTC input verification complete"
        );

        assert!(
            total_udp_dropped > 0,
            "expected simulated 10% UDP datagram drops"
        );
        assert!(
            client_stats.unreliable_coalesced_moves > 0,
            "expected 16 ms mouse coalescing to absorb burst moves"
        );
        assert!(
            client_stats.unreliable_heartbeat_tx >= 10,
            "expected 100 ms unreliable heartbeats during 2.5s window, got {}",
            client_stats.unreliable_heartbeat_tx
        );
        assert!(
            host_stats.unreliable_heartbeat_rx > 0,
            "expected host to receive unreliable heartbeats"
        );
        assert!(
            host_stats.unreliable_heartbeat_lost > 0
                || host_stats.unreliable_rx_packets < client_stats.unreliable_tx_packets,
            "expected observable packet loss on input-unreliable under 10% UDP loss"
        );

        // Every single reliable click/key MUST arrive despite 10% UDP packet loss.
        for req in &reliable_sent {
            assert!(
                received.contains(req),
                "reliable input event dropped under 10% packet loss: {req:?}"
            );
        }

        // Mouse moves and wheels also flowed over input-unreliable without stalling.
        let moves_rx = received
            .iter()
            .filter(|m| matches!(m, WireMessage::Input(InputEvent::MouseMove { .. })))
            .count();
        assert!(
            moves_rx > 0,
            "expected MouseMove packets over input-unreliable"
        );

        host.close().await.expect("close host");
        client.close().await.expect("close client");
    }));
}

#[test]
fn webrtc_long_drag_stays_held_and_2000ms_silence_auto_releases() {
    fastdesk_core::init_tracing("webrtc_mouse_button_safety_test");

    let network = Arc::new(MockUDPNetwork::new());
    let host_mock = Arc::new(MockRuntime::with_network(Arc::clone(&network)));
    let client_mock = Arc::new(MockRuntime::with_network(Arc::clone(&network)));

    let offset = Duration::from_secs(3600);
    host_mock.clock().advance(offset);
    client_mock.clock().advance(offset);

    let host_rt: Arc<dyn Runtime> = host_mock.clone();
    let client_rt: Arc<dyn Runtime> = client_mock.clone();
    let host_drive = Arc::clone(&host_mock);
    let client_drive = Arc::clone(&client_mock);

    host_mock.block_on(Box::pin(async move {
        let mut cfg = LocalRuntimeConfig::default();
        cfg.stun_urls.clear();

        let host_id = DeviceIdentity::generate();
        let client_id = DeviceIdentity::generate();

        let host =
            WebRtcTransport::with_runtime(&cfg, false, host_rt, vec!["127.0.0.1:0".to_string()])
                .await
                .expect("build host peer");
        let client =
            WebRtcTransport::with_runtime(&cfg, false, client_rt, vec!["127.0.0.1:0".to_string()])
                .await
                .expect("build client peer");

        host.create_input_channels()
            .await
            .expect("create host input channels");

        let (offer_sdp, offer_sig) = host.create_signed_offer(&host_id).await.expect("offer");
        let (answer_sdp, answer_sig) = client
            .accept_signed_offer_and_create_answer(
                &client_id,
                &host_id.public_key_hex(),
                &offer_sdp,
                &offer_sig,
            )
            .await
            .expect("answer");
        host.accept_signed_answer(&client_id.public_key_hex(), &answer_sdp, &answer_sig)
            .await
            .expect("accept answer");

        for _ in 0..200 {
            for c in host.drain_ice_candidates().await {
                let _ = client.add_ice_candidate(c).await;
            }
            for c in client.drain_ice_candidates().await {
                let _ = host.add_ice_candidate(c).await;
            }
            if host.input_channels_ready() && client.input_channels_ready() {
                break;
            }
            advance_both(&host_drive, &client_drive, Duration::from_millis(50));
        }
        assert!(host.input_channels_ready() && client.input_channels_ready());

        // Phase 1: Bundled reliable Move+Button ordering (`send_mouse_button_at`) + immediate post-release move.
        client
            .send_mouse_button_at(MouseButton::Left, ButtonState::Pressed, Some((2000, 2000)))
            .await
            .expect("down1");
        let drag_move = WireMessage::Input(InputEvent::MouseMove {
            x_norm: 3000,
            y_norm: 3000,
        });
        client.send_control(&drag_move).await.expect("drag_move");
        client
            .send_mouse_button_at(MouseButton::Left, ButtonState::Released, Some((3200, 3200)))
            .await
            .expect("up1");
        let post_move = WireMessage::Input(InputEvent::MouseMove {
            x_norm: 4500,
            y_norm: 4500,
        });
        client.send_control(&post_move).await.expect("post_move");

        let mut phase1_rx = Vec::new();
        for _ in 0..20 {
            advance_both(&host_drive, &client_drive, Duration::from_millis(10));
            while let Some(m) = host.try_recv_control().await {
                phase1_rx.push(m);
            }
        }
        let down_msg = WireMessage::Input(InputEvent::MouseButton {
            button: MouseButton::Left,
            state: ButtonState::Pressed,
        });
        let up_msg = WireMessage::Input(InputEvent::MouseButton {
            button: MouseButton::Left,
            state: ButtonState::Released,
        });
        let move_down_pos = phase1_rx
            .iter()
            .position(|m| {
                *m == WireMessage::Input(InputEvent::MouseMove {
                    x_norm: 2000,
                    y_norm: 2000,
                })
            })
            .expect("host must receive click coordinate over reliable channel");
        let down_pos = phase1_rx
            .iter()
            .position(|m| *m == down_msg)
            .expect("host must receive Down");
        let move_up_pos = phase1_rx
            .iter()
            .position(|m| {
                *m == WireMessage::Input(InputEvent::MouseMove {
                    x_norm: 3200,
                    y_norm: 3200,
                })
            })
            .expect("host must receive release coordinate over reliable channel");
        let up_pos = phase1_rx
            .iter()
            .position(|m| *m == up_msg)
            .expect("host must receive Up");
        assert!(move_down_pos < down_pos, "Move must precede Down");
        assert!(
            down_pos < move_up_pos && move_up_pos < up_pos,
            "Release coordinate must precede Up"
        );
        assert!(
            phase1_rx.contains(&post_move),
            "host must receive post-release MouseMove"
        );
        assert_eq!(host.input_channel_stats().auto_released_buttons, 0);

        // Phase 2: Long drag (600 ms > old 200 ms timeout) with live heartbeats stays held cleanly!
        client
            .send_mouse_button_at(MouseButton::Left, ButtonState::Pressed, Some((4000, 4000)))
            .await
            .expect("down2");
        let mut phase2_rx = Vec::new();
        for step in 0..30 {
            if step % 3 == 0 {
                client
                    .send_control(&WireMessage::Input(InputEvent::MouseMove {
                        x_norm: 4000 + step * 50,
                        y_norm: 4000,
                    }))
                    .await
                    .expect("drag move");
            }
            advance_both(&host_drive, &client_drive, Duration::from_millis(20));
            while let Some(m) = host.try_recv_control().await {
                phase2_rx.push(m);
            }
        }
        assert!(
            !phase2_rx.contains(&up_msg),
            "active 600 ms drag must NOT be prematurely auto-released"
        );
        assert_eq!(host.input_channel_stats().auto_released_buttons, 0);
        client
            .send_mouse_button_at(MouseButton::Left, ButtonState::Released, Some((4500, 4000)))
            .await
            .expect("up2");
        for _ in 0..10 {
            advance_both(&host_drive, &client_drive, Duration::from_millis(10));
            while let Some(m) = host.try_recv_control().await {
                phase2_rx.push(m);
            }
        }
        assert!(phase2_rx.contains(&up_msg));

        // Phase 3: Send Down then pause ALL Client activity/heartbeats for 2100 ms -> safety net auto-releases!
        client
            .send_mouse_button_at(MouseButton::Left, ButtonState::Pressed, Some((5000, 5000)))
            .await
            .expect("down3");
        for _ in 0..5 {
            advance_both(&host_drive, &client_drive, Duration::from_millis(10));
            while host.try_recv_control().await.is_some() {}
        }
        client.set_input_heartbeat_paused(true);

        let mut phase3_rx = Vec::new();
        for _ in 0..44 {
            // 44 * 50 ms = 2200 ms of complete silence (no heartbeats, no moves, no Up)
            advance_both(&host_drive, &client_drive, Duration::from_millis(50));
            while let Some(m) = host.try_recv_control().await {
                phase3_rx.push(m);
            }
        }
        assert!(
            phase3_rx.contains(&up_msg),
            "host must auto-release Left after >= 2000 ms of complete input silence"
        );
        assert_eq!(host.input_channel_stats().auto_released_buttons, 1);

        // Resume heartbeats, send late Up + subsequent MouseMove -> processed cleanly.
        client.set_input_heartbeat_paused(false);
        client
            .send_mouse_button_at(MouseButton::Left, ButtonState::Released, Some((5500, 5500)))
            .await
            .expect("late_up");
        let after_move = WireMessage::Input(InputEvent::MouseMove {
            x_norm: 6000,
            y_norm: 6000,
        });
        client.send_control(&after_move).await.expect("after_move");

        let mut phase4_rx = Vec::new();
        for _ in 0..20 {
            advance_both(&host_drive, &client_drive, Duration::from_millis(10));
            while let Some(m) = host.try_recv_control().await {
                phase4_rx.push(m);
            }
        }
        assert!(phase4_rx.contains(&up_msg));
        assert!(phase4_rx.contains(&after_move));

        host.close().await.expect("close host");
        client.close().await.expect("close client");
    }));
}
