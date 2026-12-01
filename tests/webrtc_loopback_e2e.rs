use std::net::SocketAddr;
use std::time::{Duration, Instant};

use fastdesk_codec::{
    DecodedFrame, OpenH264Decoder, OpenH264Encoder, VideoConfig, VideoDecoder, VideoEncoder,
};
use fastdesk_core::{DeviceIdentity, LocalRuntimeConfig, PairingChallenge, PairingVerifyResult};
use fastdesk_network::{
    build_room_ws_url, LocalSignalingServer, SessionTransport, SignalingClient, WebRtcTransport,
    DEFAULT_VIDEO_BITRATE_BPS,
};
use fastdesk_protocol::{ButtonState, InputEvent, MouseButton, SignalingMessage, WireMessage};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn webrtc_loopback_e2e_h264_720p30_pli_and_input() {
    fastdesk_core::init_tracing("webrtc_loopback_e2e");
    let relay = LocalSignalingServer::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
        .await
        .expect("bind local signaling relay");
    let room_id = "loopback-task4";

    let host_identity = DeviceIdentity::generate();
    let client_identity = DeviceIdentity::generate();

    let mut challenge = PairingChallenge::generate(Instant::now());
    let pairing_code = challenge.display_code().to_string();

    let mut cfg = LocalRuntimeConfig::default();
    cfg.stun_urls.clear();

    let host_ws_url = build_room_ws_url(&relay.ws_base_url(), room_id, "host");
    let client_ws_url = build_room_ws_url(&relay.ws_base_url(), room_id, "client");

    let host_pub_expected = host_identity.public_key_hex();
    let client_pub_expected = client_identity.public_key_hex();

    let host_cfg = cfg.clone();
    let host_task = tokio::spawn(async move {
        let mut sig = SignalingClient::connect(&host_ws_url)
            .await
            .expect("host connect signaling");
        sig.send(&SignalingMessage::RegisterHost {
            host_id: host_identity.device_id(),
            host_pubkey_hex: host_identity.public_key_hex(),
        })
        .await
        .expect("register host");

        let client_pubkey = loop {
            match sig.recv().await.expect("host signaling recv") {
                Some(SignalingMessage::PairRequest {
                    client_pubkey_hex,
                    pairing_code: candidate,
                    ..
                }) => {
                    let res = challenge.verify(&candidate, Instant::now());
                    assert_eq!(res, PairingVerifyResult::Accepted);
                    sig.send(&SignalingMessage::PairResult {
                        accepted: true,
                        reason: String::new(),
                        issued_token: "loopback-ephemeral".into(),
                        host_pubkey_hex: host_identity.public_key_hex(),
                    })
                    .await
                    .expect("send pair result");
                    break client_pubkey_hex;
                }
                Some(_) => {}
                None => panic!("signaling closed waiting for PairRequest"),
            }
        };
        assert_eq!(client_pubkey, client_pub_expected);

        let transport = WebRtcTransport::new(&host_cfg, false, vec!["127.0.0.1:0".to_string()])
            .await
            .expect("build host webrtc transport");
        let video_sender = transport
            .attach_h264_video_track()
            .await
            .expect("attach video track");

        let route = transport
            .establish_as_offerer(
                &mut sig,
                &host_identity,
                &client_pubkey,
                Duration::from_secs(10),
            )
            .await
            .expect("host establish WebRTC");
        assert!(route.display_summary().starts_with("Direct P2P"));

        let vcfg = VideoConfig {
            width: 1280,
            height: 720,
            fps: 30,
            bitrate_bps: DEFAULT_VIDEO_BITRATE_BPS,
        };
        // Wait for SCTP DataChannels to open cleanly on both ends before streaming benchmark frames.
        let dc_deadline = Instant::now() + Duration::from_secs(3);
        while !transport.input_channels_ready() && Instant::now() < dc_deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            transport.input_channels_ready(),
            "Host DataChannels did not open"
        );

        let mut encoder = Some(OpenH264Encoder::new(vcfg).expect("init OpenH264Encoder"));
        let mut bgra = Some(vec![0u8; (vcfg.width * vcfg.height * 4) as usize]);

        let mut got_mouse_move = false;
        let mut got_click = false;
        let mut got_ping = false;
        let mut got_pli = false;
        let mut got_backup_kf = false;

        let start = Instant::now();
        let mut ticker = tokio::time::interval(Duration::from_millis(33));
        for idx in 0..45u64 {
            ticker.tick().await;

            if video_sender.take_keyframe_request() {
                got_pli = true;
                if let Some(enc) = encoder.as_mut() {
                    enc.force_keyframe();
                }
            }

            let mut enc_owned = encoder.take().expect("encoder");
            let mut bgra_owned = bgra.take().expect("bgra");
            let ts_us = start.elapsed().as_micros() as u64;
            let (enc_back, bgra_back, encoded) = tokio::task::spawn_blocking(move || {
                let blue = ((idx * 17) & 0xFF) as u8;
                for px in bgra_owned.chunks_exact_mut(4) {
                    px[0] = blue;
                    px[1] = 140;
                    px[2] = 60;
                    px[3] = 255;
                }
                let encoded = enc_owned
                    .encode_bgra(&bgra_owned, vcfg.width * 4, ts_us)
                    .expect("encode frame");
                (enc_owned, bgra_owned, encoded)
            })
            .await
            .expect("encode task");
            encoder = Some(enc_back);
            bgra = Some(bgra_back);

            video_sender
                .send_h264_frame(
                    &encoded.data,
                    encoded.is_keyframe,
                    Duration::from_millis(33),
                    Instant::now(),
                )
                .await
                .expect("send H264 RTP sample");

            while let Some(ctrl) = transport.try_recv_control().await {
                match ctrl {
                    WireMessage::Ping { timestamp_us } => {
                        got_ping = true;
                        let _ = transport
                            .send_control(&WireMessage::Pong { timestamp_us })
                            .await;
                    }
                    WireMessage::Input(InputEvent::MouseMove { .. }) => {
                        got_mouse_move = true;
                    }
                    WireMessage::ReliableInput { seq, .. } => {
                        got_click = true;
                        let _ = transport.send_control(&WireMessage::InputAck { seq }).await;
                    }
                    WireMessage::RequestKeyframe => {
                        got_backup_kf = true;
                        if let Some(enc) = encoder.as_mut() {
                            enc.force_keyframe();
                        }
                    }
                    _ => {}
                }
            }
        }

        // Wait briefly to absorb final PLI / DataChannel messages from client.
        let tail_deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < tail_deadline
            && (!got_mouse_move || !got_click || !got_ping || !got_pli || !got_backup_kf)
        {
            if video_sender.take_keyframe_request() {
                got_pli = true;
            }
            while let Some(ctrl) = transport.try_recv_control().await {
                match ctrl {
                    WireMessage::Ping { timestamp_us } => {
                        got_ping = true;
                        let _ = transport
                            .send_control(&WireMessage::Pong { timestamp_us })
                            .await;
                    }
                    WireMessage::Input(InputEvent::MouseMove { .. }) => got_mouse_move = true,
                    WireMessage::ReliableInput { seq, .. } => {
                        got_click = true;
                        let _ = transport.send_control(&WireMessage::InputAck { seq }).await;
                    }
                    WireMessage::RequestKeyframe => got_backup_kf = true,
                    _ => {}
                }
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }

        assert!(
            got_mouse_move,
            "Host missed MouseMove over input-unreliable"
        );
        assert!(got_click, "Host missed ReliableInput over input-reliable");
        assert!(got_ping, "Host missed Ping over input-reliable");
        assert!(
            got_pli && video_sender.pli_received_count() >= 1,
            "Host missed RTCP PLI keyframe trigger"
        );
        assert!(
            got_backup_kf,
            "Host missed RequestKeyframe over input-reliable backup"
        );

        let _ = transport.close().await;
        video_sender.frames_sent()
    });

    let client_task = tokio::spawn(async move {
        // Connect slightly after host registers room.
        tokio::time::sleep(Duration::from_millis(40)).await;
        let mut sig = SignalingClient::connect(&client_ws_url)
            .await
            .expect("client connect signaling");

        sig.send(&SignalingMessage::PairRequest {
            device_id: client_identity.device_id(),
            device_name: "LoopbackClient".into(),
            client_pubkey_hex: client_identity.public_key_hex(),
            pairing_code,
            auth_token: String::new(),
        })
        .await
        .expect("send pair request");

        let (host_pubkey, offer_sdp, offer_sig) = {
            let mut host_pub = None;
            loop {
                match sig.recv().await.expect("client signaling recv") {
                    Some(SignalingMessage::PairResult {
                        accepted: true,
                        host_pubkey_hex,
                        ..
                    }) => {
                        assert_eq!(host_pubkey_hex, host_pub_expected);
                        host_pub = Some(host_pubkey_hex);
                    }
                    Some(SignalingMessage::PairResult {
                        accepted: false,
                        reason,
                        ..
                    }) => panic!("PairResult rejected: {reason}"),
                    Some(SignalingMessage::Offer { sdp, dtls_sig_hex }) => {
                        let hp = host_pub.take().expect("PairResult before Offer");
                        break (hp, sdp, dtls_sig_hex);
                    }
                    Some(_) => {}
                    None => panic!("signaling closed waiting for PairResult/Offer"),
                }
            }
        };

        let transport = WebRtcTransport::new(&cfg, false, vec!["127.0.0.1:0".to_string()])
            .await
            .expect("build client webrtc transport");
        let route = transport
            .establish_as_answerer(
                &mut sig,
                &client_identity,
                &host_pubkey,
                &offer_sdp,
                &offer_sig,
                Duration::from_secs(10),
            )
            .await
            .expect("client establish WebRTC");
        assert!(route.display_summary().starts_with("Direct P2P"));

        // Wait until both DataChannels are open.
        let dc_deadline = Instant::now() + Duration::from_secs(3);
        while !transport.input_channels_ready() && Instant::now() < dc_deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            transport.input_channels_ready(),
            "DataChannels did not open"
        );

        let session_start = Instant::now();
        let ping_ts = session_start.elapsed().as_micros() as u64;
        transport
            .send_control(&WireMessage::Ping {
                timestamp_us: ping_ts,
            })
            .await
            .expect("send Ping");
        transport
            .send_control(&WireMessage::Input(InputEvent::MouseMove {
                x_norm: 32768,
                y_norm: 16384,
            }))
            .await
            .expect("send MouseMove");
        transport
            .send_control(&WireMessage::ReliableInput {
                seq: 7,
                event: InputEvent::MouseButton {
                    button: MouseButton::Left,
                    state: ButtonState::Pressed,
                },
            })
            .await
            .expect("send click");

        let mut decoder = Some(OpenH264Decoder::new().expect("init OpenH264Decoder"));
        let mut decoded = Some(DecodedFrame {
            width: 0,
            height: 0,
            timestamp_us: 0,
            rgba: vec![0u8; 1280 * 720 * 4],
        });

        let mut decoded_frames = 0u32;
        let mut decode_elapsed_ms_sum = 0.0f64;
        let mut rtt_ms = None;
        let mut got_ack = false;
        let mut sent_pli_probe = false;
        let loop_start = Instant::now();
        let loop_deadline = loop_start + Duration::from_secs(5);

        while Instant::now() < loop_deadline
            && (decoded_frames < 25 || rtt_ms.is_none() || !got_ack)
        {
            if let Some(frame) = transport
                .wait_for_video_frame(Duration::from_millis(40))
                .await
            {
                let dec_t0 = Instant::now();
                let mut dec_owned = decoder.take().expect("decoder");
                let mut out_owned = decoded.take().expect("decoded");
                let ts_rtp = u64::from(frame.rtp_timestamp);
                let data = frame.data;
                let rx_age_ms = frame.received_at.elapsed().as_secs_f64() * 1000.0;
                let (dec_back, out_back, got_pic) = tokio::task::spawn_blocking(move || {
                    let got_pic = dec_owned
                        .decode_into(&data, ts_rtp, &mut out_owned)
                        .expect("decode H264 RTP access unit");
                    (dec_owned, out_owned, got_pic)
                })
                .await
                .expect("decode task");
                if got_pic {
                    assert_eq!(out_back.width, 1280);
                    assert_eq!(out_back.height, 720);
                    decoded_frames += 1;
                    decode_elapsed_ms_sum += dec_t0.elapsed().as_secs_f64() * 1000.0 + rx_age_ms;
                    if decoded_frames == 10 && !sent_pli_probe {
                        sent_pli_probe = true;
                        let _ = transport.send_video_pli().await;
                        let _ = transport.send_keyframe_request_backup().await;
                    }
                }
                decoder = Some(dec_back);
                decoded = Some(out_back);
            }

            while let Some(ctrl) = transport.try_recv_control().await {
                match ctrl {
                    WireMessage::Pong { timestamp_us } => {
                        let now_us = session_start.elapsed().as_micros() as u64;
                        rtt_ms = Some((now_us.saturating_sub(timestamp_us) as f64) / 1000.0);
                    }
                    WireMessage::InputAck { seq: 7 } => {
                        got_ack = true;
                    }
                    _ => {}
                }
            }
        }

        let total_s = loop_start.elapsed().as_secs_f64().max(0.001);
        let eff_fps = f64::from(decoded_frames) / total_s;
        let avg_local_delay_ms = decode_elapsed_ms_sum / f64::from(decoded_frames.max(1));
        let dropped = transport.video_dropped_frames();

        println!(
            "WEBRTC_LOOPBACK_METRICS decoded_frames={decoded_frames} elapsed_s={total_s:.2} fps={eff_fps:.1} dropped={dropped} rtt_ms={:.2} avg_reassemble_decode_ms={avg_local_delay_ms:.2}",
            rtt_ms.unwrap_or(-1.0)
        );

        assert!(
            decoded_frames >= 25,
            "expected >= 25 decoded 720p frames over WebRTC loopback, got {decoded_frames}"
        );
        assert!(rtt_ms.is_some(), "expected Pong RTT measurement");
        assert!(got_ack, "expected InputAck for seq=7");

        let _ = transport.close().await;
        (decoded_frames, dropped)
    });

    let (host_res, client_res) = tokio::join!(host_task, client_task);
    let sent_frames = host_res.expect("host task panicked");
    let (recv_decoded, dropped) = client_res.expect("client task panicked");
    assert!(sent_frames >= 30);
    assert!(recv_decoded >= 25);
    assert!(
        dropped <= 5,
        "unexpected excessive frame drops on loopback: {dropped}"
    );
}
