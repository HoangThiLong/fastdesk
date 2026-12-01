use std::sync::Arc;
use std::time::{Duration, Instant};

use fastdesk_codec::{
    DecodedFrame, OpenH264Decoder, OpenH264Encoder, VideoConfig, VideoDecoder, VideoEncoder,
};
use fastdesk_core::{DeviceIdentity, LocalRuntimeConfig};
use fastdesk_network::{SessionTransport, WebRtcTransport};
use fastdesk_protocol::{ButtonState, InputEvent, MouseButton, WireMessage};
use webrtc::peer_connection::RTCPeerConnectionState;
use webrtc::runtime::mock::{MockRuntime, MockUDPNetwork};
use webrtc::runtime::Runtime;

fn advance_both(a: &MockRuntime, b: &MockRuntime, step: Duration) {
    a.clock().advance(step);
    b.clock().advance(step);
    std::thread::yield_now();
    std::thread::sleep(Duration::from_millis(2));
}

#[test]
fn webrtc_mock_runtime_fsm_and_input_datachannels() {
    let network = Arc::new(MockUDPNetwork::new());
    let host_rt = Arc::new(MockRuntime::with_network(Arc::clone(&network)));
    let client_rt = Arc::new(MockRuntime::with_network(Arc::clone(&network)));

    let offset = Duration::from_secs(3600);
    host_rt.clock().advance(offset);
    client_rt.clock().advance(offset);

    let host_rt_dyn: Arc<dyn Runtime> = host_rt.clone();
    let client_rt_dyn: Arc<dyn Runtime> = client_rt.clone();

    let host_rt_drive = host_rt.clone();
    let client_rt_drive = client_rt.clone();

    host_rt.block_on(Box::pin(async move {
        let mut cfg = LocalRuntimeConfig::default();
        cfg.stun_urls.clear();

        let host_id = DeviceIdentity::generate();
        let client_id = DeviceIdentity::generate();

        let host = WebRtcTransport::with_runtime(
            &cfg,
            false,
            host_rt_dyn,
            vec!["127.0.0.1:0".to_string()],
        )
        .await
        .expect("build host peer");

        let client = WebRtcTransport::with_runtime(
            &cfg,
            false,
            client_rt_dyn,
            vec!["127.0.0.1:0".to_string()],
        )
        .await
        .expect("build client peer");

        host.create_input_channels()
            .await
            .expect("create host input channels");

        let (offer_sdp, offer_sig) = host
            .create_signed_offer(&host_id)
            .await
            .expect("create signed offer");

        // Verify tampered signature is rejected
        let attacker = DeviceIdentity::generate();
        assert!(client
            .accept_signed_offer_and_create_answer(
                &client_id,
                &attacker.public_key_hex(),
                &offer_sdp,
                &offer_sig
            )
            .await
            .is_err());

        let (answer_sdp, answer_sig) = client
            .accept_signed_offer_and_create_answer(
                &client_id,
                &host_id.public_key_hex(),
                &offer_sdp,
                &offer_sig,
            )
            .await
            .expect("accept offer");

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
            advance_both(&host_rt_drive, &client_rt_drive, Duration::from_millis(50));
        }

        assert!(host_connected, "host must reach Connected");
        assert!(client_connected, "client must reach Connected");
        assert!(host.input_channels_ready(), "host input DCs must be open");
        assert!(
            client.input_channels_ready(),
            "client input DCs must be open"
        );

        let route = client.refresh_ice_route_info().await;
        assert_eq!(route.display_summary(), "Direct P2P (host <-> host)");

        // Send MouseMove (unreliable) and ReliableInput (reliable) from Client -> Host
        let mv = WireMessage::Input(InputEvent::MouseMove {
            x_norm: 12345,
            y_norm: 54321,
        });
        let click = WireMessage::ReliableInput {
            seq: 1,
            event: InputEvent::MouseButton {
                button: MouseButton::Left,
                state: ButtonState::Pressed,
            },
        };
        client.send_control(&mv).await.expect("send mouse move");
        client.send_control(&click).await.expect("send click");

        let mut received = Vec::new();
        for _ in 0..50 {
            advance_both(&host_rt_drive, &client_rt_drive, Duration::from_millis(10));
            while let Some(m) = host.try_recv_control().await {
                received.push(m);
            }
            if received.len() >= 2 {
                break;
            }
        }
        assert!(
            received.contains(&mv),
            "missing MouseMove over input-unreliable"
        );
        assert!(
            received.contains(&click),
            "missing MouseButton over input-reliable"
        );

        host.close().await.expect("close host");
        client.close().await.expect("close client");
    }));
}

#[test]
fn webrtc_mock_runtime_video_track_h264_and_pli() {
    let network = Arc::new(MockUDPNetwork::new());
    let host_rt = Arc::new(MockRuntime::with_network(Arc::clone(&network)));
    let client_rt = Arc::new(MockRuntime::with_network(Arc::clone(&network)));

    let offset = Duration::from_secs(3600);
    host_rt.clock().advance(offset);
    client_rt.clock().advance(offset);

    let host_rt_dyn: Arc<dyn Runtime> = host_rt.clone();
    let client_rt_dyn: Arc<dyn Runtime> = client_rt.clone();

    let host_rt_drive = host_rt.clone();
    let client_rt_drive = client_rt.clone();

    host_rt.block_on(Box::pin(async move {
        let mut cfg = LocalRuntimeConfig::default();
        cfg.stun_urls.clear();

        let host_id = DeviceIdentity::generate();
        let client_id = DeviceIdentity::generate();

        let host = WebRtcTransport::with_runtime(
            &cfg,
            false,
            host_rt_dyn,
            vec!["127.0.0.1:0".to_string()],
        )
        .await
        .expect("build host peer");

        let client = WebRtcTransport::with_runtime(
            &cfg,
            false,
            client_rt_dyn,
            vec!["127.0.0.1:0".to_string()],
        )
        .await
        .expect("build client peer");

        let video_sender = host
            .attach_h264_video_track()
            .await
            .expect("attach H264 video track");
        host.create_input_channels()
            .await
            .expect("create host input channels");

        let (offer_sdp, offer_sig) = host
            .create_signed_offer(&host_id)
            .await
            .expect("create signed offer");
        let (answer_sdp, answer_sig) = client
            .accept_signed_offer_and_create_answer(
                &client_id,
                &host_id.public_key_hex(),
                &offer_sdp,
                &offer_sig,
            )
            .await
            .expect("accept offer");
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
            advance_both(&host_rt_drive, &client_rt_drive, Duration::from_millis(50));
        }
        assert!(host_connected && client_connected);

        let vcfg = VideoConfig {
            width: 1280,
            height: 720,
            fps: 30,
            bitrate_bps: 3_000_000,
        };
        let mut encoder = OpenH264Encoder::new(vcfg).expect("encoder");
        let mut decoder = OpenH264Decoder::new().expect("decoder");
        let mut decoded = DecodedFrame {
            width: 0,
            height: 0,
            timestamp_us: 0,
            rgba: vec![0u8; 1280 * 720 * 4],
        };
        let mut bgra = vec![0u8; 1280 * 720 * 4];
        let mut decoded_count = 0usize;
        let mut base_time = Instant::now();

        for idx in 0..4u64 {
            for px in bgra.chunks_exact_mut(4) {
                px[0] = ((idx * 40) % 255) as u8;
                px[1] = 128;
                px[2] = 200;
                px[3] = 255;
            }
            let enc = encoder
                .encode_bgra(&bgra, 1280 * 4, idx * 33_333)
                .expect("encode frame");
            base_time += Duration::from_millis(33);
            video_sender
                .send_h264_frame(
                    &enc.data,
                    enc.is_keyframe,
                    Duration::from_millis(33),
                    base_time,
                )
                .await
                .expect("send H264 frame");

            for _ in 0..25 {
                advance_both(&host_rt_drive, &client_rt_drive, Duration::from_millis(10));
                while let Some(pkt) = client.pop_video_frame() {
                    if decoder
                        .decode_into(&pkt.data, idx * 33_333, &mut decoded)
                        .expect("decode")
                    {
                        assert_eq!(decoded.width, 1280);
                        assert_eq!(decoded.height, 720);
                        decoded_count += 1;
                    }
                }
            }
        }
        assert!(
            decoded_count >= 3,
            "expected at least 3 decoded 720p frames over RTP, got {decoded_count}"
        );

        // Explicitly request PLI via RTCP AND verify Host catches keyframe trigger.
        let _ = video_sender.take_keyframe_request();
        client.send_video_pli().await.expect("send RTCP PLI");
        let mut saw_pli = false;
        for _ in 0..50 {
            advance_both(&host_rt_drive, &client_rt_drive, Duration::from_millis(10));
            if video_sender.take_keyframe_request() {
                saw_pli = true;
                break;
            }
        }
        assert!(
            saw_pli && video_sender.pli_received_count() >= 1,
            "Host RtcpKeyframeForwarder must surface RTCP PLI to H264VideoSender"
        );

        // Force keyframe following PLI and verify Client receives IDR frame.
        encoder.force_keyframe();
        let kf = encoder
            .encode_bgra(&bgra, 1280 * 4, 200_000)
            .expect("encode forced keyframe");
        assert!(kf.is_keyframe);
        base_time += Duration::from_millis(33);
        video_sender
            .send_h264_frame(&kf.data, true, Duration::from_millis(33), base_time)
            .await
            .expect("send forced IDR");

        let mut got_idr = false;
        for _ in 0..30 {
            advance_both(&host_rt_drive, &client_rt_drive, Duration::from_millis(10));
            while let Some(pkt) = client.pop_video_frame() {
                if pkt.is_keyframe
                    && decoder
                        .decode_into(&pkt.data, 200_000, &mut decoded)
                        .expect("decode IDR")
                {
                    got_idr = true;
                }
            }
            if got_idr {
                break;
            }
        }
        assert!(got_idr, "Client must decode forced IDR after PLI");

        // Verify DataChannel RequestKeyframe backup also arrives reliably on Host.
        client
            .send_keyframe_request_backup()
            .await
            .expect("send backup RequestKeyframe");
        let mut saw_backup_kf = false;
        for _ in 0..40 {
            advance_both(&host_rt_drive, &client_rt_drive, Duration::from_millis(10));
            while let Some(msg) = host.try_recv_control().await {
                if msg == WireMessage::RequestKeyframe {
                    saw_backup_kf = true;
                }
            }
            if saw_backup_kf {
                break;
            }
        }
        assert!(
            saw_backup_kf,
            "backup RequestKeyframe over input-reliable must arrive"
        );

        host.close().await.expect("close host");
        client.close().await.expect("close client");
    }));
}
