use std::net::SocketAddr;
use std::time::Duration;

use fastdesk_codec::{
    DecodedFrame, OpenH264Decoder, OpenH264Encoder, VideoConfig, VideoDecoder, VideoEncoder,
};
use fastdesk_network::{
    FrameReassembler, IncomingPacket, LanUdpTransport, ReassembleStatus, SessionTransport,
    MAX_UDP_DATAGRAM_BYTES,
};
use fastdesk_protocol::{ButtonState, InputEvent, WireMessage};

#[tokio::test]
async fn lan_loopback_e2e_video_and_input() {
    let host = LanUdpTransport::bind(SocketAddr::from(([127, 0, 0, 1], 0)), None)
        .await
        .expect("bind host");
    let host_addr = host.local_addr().expect("host addr");

    let client = LanUdpTransport::bind(SocketAddr::from(([127, 0, 0, 1], 0)), Some(host_addr))
        .await
        .expect("bind client");
    let client_addr = client.local_addr().expect("client addr");

    // 1. Hello / HelloAck handshake
    client
        .send_control(&WireMessage::Hello {
            protocol_version: 1,
            width: 1280,
            height: 720,
            fps: 30,
        })
        .await
        .expect("send hello");

    let mut host_buf = vec![0u8; MAX_UDP_DATAGRAM_BYTES + 128];
    let (from, pkt) = tokio::time::timeout(Duration::from_secs(2), host.recv_from(&mut host_buf))
        .await
        .expect("host hello timeout")
        .expect("host recv");
    assert_eq!(from, client_addr);
    assert!(matches!(
        pkt,
        Some(IncomingPacket::Control(WireMessage::Hello { .. }))
    ));

    host.set_peer(Some(from)).await;
    host.send_control(&WireMessage::HelloAck {
        accepted: true,
        session_id: 1,
    })
    .await
    .expect("send hello_ack");

    let mut client_buf = vec![0u8; MAX_UDP_DATAGRAM_BYTES + 128];
    let (_, pkt) = tokio::time::timeout(Duration::from_secs(2), client.recv_from(&mut client_buf))
        .await
        .expect("client ack timeout")
        .expect("client recv");
    assert!(matches!(
        pkt,
        Some(IncomingPacket::Control(WireMessage::HelloAck {
            accepted: true,
            session_id: 1
        }))
    ));

    // 2. Encode synthetic 1280x720 frame -> UDP chunking -> reassemble -> decode
    let cfg = VideoConfig::default();
    let mut encoder = OpenH264Encoder::new(cfg).expect("encoder");
    let mut decoder = OpenH264Decoder::new().expect("decoder");

    let bgra = vec![120u8; (cfg.width * cfg.height * 4) as usize];
    let encoded = encoder
        .encode_bgra(&bgra, cfg.width * 4, 1_000)
        .expect("encode");

    host.send_video_frame(
        encoded.frame_id,
        encoded.timestamp_us,
        encoded.is_keyframe,
        &encoded.data,
    )
    .await
    .expect("send video frame");

    let mut reassembler = FrameReassembler::new();
    let mut decoded = DecodedFrame {
        width: 0,
        height: 0,
        timestamp_us: 0,
        rgba: Vec::with_capacity((cfg.width * cfg.height * 4) as usize),
    };
    let mut got_video = false;
    for _ in 0..64 {
        let (_, pkt) =
            tokio::time::timeout(Duration::from_secs(2), client.recv_from(&mut client_buf))
                .await
                .expect("video chunk timeout")
                .expect("client recv chunk");
        if let Some(IncomingPacket::VideoChunk { header, payload }) = pkt {
            if let ReassembleStatus::Complete {
                timestamp_us, data, ..
            } = reassembler.push_chunk(header, payload)
            {
                let ok = decoder
                    .decode_into(data, timestamp_us, &mut decoded)
                    .expect("decode");
                assert!(ok);
                assert_eq!(decoded.width, 1280);
                assert_eq!(decoded.height, 720);
                got_video = true;
                break;
            }
        }
    }
    assert!(got_video, "client should decode complete 720p frame");

    // 3. Input reliable round-trip + ACK + Disconnect
    client
        .send_control(&WireMessage::ReliableInput {
            seq: 7,
            event: InputEvent::KeyEvent {
                virtual_key: 0x41,
                scan_code: 0x1E,
                state: ButtonState::Pressed,
            },
        })
        .await
        .expect("send input");

    let (_, pkt) = tokio::time::timeout(Duration::from_secs(2), host.recv_from(&mut host_buf))
        .await
        .expect("host input timeout")
        .expect("host recv input");
    assert!(matches!(
        pkt,
        Some(IncomingPacket::Control(WireMessage::ReliableInput {
            seq: 7,
            ..
        }))
    ));

    host.send_control(&WireMessage::InputAck { seq: 7 })
        .await
        .expect("send input ack");
    let (_, pkt) = tokio::time::timeout(Duration::from_secs(2), client.recv_from(&mut client_buf))
        .await
        .expect("client input ack timeout")
        .expect("client recv ack");
    assert!(matches!(
        pkt,
        Some(IncomingPacket::Control(WireMessage::InputAck { seq: 7 }))
    ));

    client
        .send_control(&WireMessage::Disconnect)
        .await
        .expect("send disconnect");
    let (_, pkt) = tokio::time::timeout(Duration::from_secs(2), host.recv_from(&mut host_buf))
        .await
        .expect("host disconnect timeout")
        .expect("host recv disconnect");
    assert!(matches!(
        pkt,
        Some(IncomingPacket::Control(WireMessage::Disconnect))
    ));
}
