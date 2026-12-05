#![cfg_attr(not(test), windows_subsystem = "windows")]

use std::net::SocketAddr;

use anyhow::Result;
use fastdesk_core::{init_tracing, AppConfig, LocalRuntimeConfig};
use fastdesk_host::service::{run_elevated_worker, run_windows_service};
use fastdesk_host::ui_glue::wire_host_ui;
use fastdesk_host::{run_host_server, run_host_webrtc, run_smoke_capture, WebRtcHostArgs};
use fastdesk_network::{
    clamp_video_bitrate_bps, enumerate_network_interfaces, log_startup_network_interfaces,
    probe_nat_mapping,
};
use fastdesk_ui::MainWindow;
use slint::ComponentHandle;

fn cli_value(args: &[String], flag: &str) -> Option<String> {
    args.windows(2).find(|w| w[0] == flag).map(|w| w[1].clone())
}

fn run_host_gui(interfaces: Vec<fastdesk_network::NetworkInterfaceInfo>) -> Result<()> {
    let window = MainWindow::new()?;
    window.set_active_page("host".into());
    window.set_can_go_home(false);
    window.set_status_code("idle".into());
    window.set_status_label("Chưa kết nối".into());

    let active_host = wire_host_ui(&window, interfaces, None, false, false);
    let _log_timer = fastdesk_ui::wire_log_drawer(&window);
    window.run()?;

    if let Some(running) = active_host.lock().take() {
        running.shutdown();
    }
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--service") {
        init_tracing("fastdesk-service");
        return run_windows_service();
    }
    if args.iter().any(|a| a == "--elevated-worker") {
        init_tracing("fastdesk-elevated-worker");
        return run_elevated_worker();
    }

    init_tracing("fastdesk-host");
    let ifaces = enumerate_network_interfaces();
    log_startup_network_interfaces("fastdesk-host", &ifaces);

    if args.len() <= 1 {
        return run_host_gui(ifaces);
    }

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()?;

    rt.block_on(async move {
        let nat_probe = args.iter().any(|a| a == "--nat-probe");
        if nat_probe {
            let cfg = LocalRuntimeConfig::load(None).unwrap_or_default();
            if let Err(err) = probe_nat_mapping(&cfg.stun_urls) {
                tracing::warn!(session_id = "ice_diag", event = "nat_probe_failed", error = %err, "NAT probe failed");
                eprintln!("NAT probe failed: {err}");
            }
            if !args.iter().any(|a| a == "--webrtc") {
                return Ok(());
            }
        }

        let synthetic = args
            .iter()
            .any(|a| a == "--smoke-synthetic" || a == "--synthetic");
        if args
            .iter()
            .any(|a| a == "--smoke-capture" || a == "--smoke-synthetic")
        {
            let flag = if args.iter().any(|a| a == "--smoke-synthetic") {
                "--smoke-synthetic"
            } else {
                "--smoke-capture"
            };
            let frames = cli_value(&args, flag)
                .and_then(|v| v.parse::<u32>().ok())
                .unwrap_or(150);
            return tokio::task::spawn_blocking(move || run_smoke_capture(frames, synthetic)).await?;
        }

        let enable_input = args.iter().any(|a| a == "--enable-input");
        let bitrate_bps = cli_value(&args, "--bitrate-kbps")
            .and_then(|v| v.parse::<u32>().ok())
            .map(|kbps| clamp_video_bitrate_bps(kbps.saturating_mul(1000)))
            .unwrap_or(3_000_000);

        if args.iter().any(|a| a == "--webrtc") {
            let room = cli_value(&args, "--room").unwrap_or_else(|| "fastdesk-task4".to_string());
            let fixed_code = cli_value(&args, "--code");
            let local_signal_addr =
                cli_value(&args, "--local-signal").and_then(|v| v.parse::<SocketAddr>().ok());
            let signaling_url_override = cli_value(&args, "--signaling-url");
            let force_relay = args.iter().any(|a| a == "--force-relay");
            let stun_only = args.iter().any(|a| a == "--stun-only");
            return run_host_webrtc(WebRtcHostArgs {
                room,
                fixed_code,
                local_signal_addr,
                signaling_url_override,
                bitrate_bps,
                force_relay,
                stun_only,
                enable_input,
                synthetic,
                interfaces: ifaces,
                stop: None,
                stop_notify: None,
                enable_input_flag: None,
                event_tx: None,
                trust_decision_rx: None,
                receive_dir: None,
                file_send_rx: None,
                file_offer_decision_rx: None,
                initial_video_mode: None,
                audio_enabled_flag: None,
            })
            .await;
        }

        let bind_addr = cli_value(&args, "--bind")
            .and_then(|v| v.parse::<SocketAddr>().ok())
            .unwrap_or_else(|| AppConfig::default().host_bind);

        run_host_server(bind_addr, bitrate_bps, enable_input, synthetic).await
    })
}
