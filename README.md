# FastDesk

[English](#english) | [Tiếng Việt](#tiếng-việt)

---

## English

Native Windows remote desktop / PC streaming application built with **Rust + Slint** (no Electron/WebView).

### Week 1 Scope (720p30 LAN Vertical Slice)

- **Host (`apps/host` → `fastdesk-host.exe`):** DXGI Desktop Duplication capture + D3D11 GPU downscale to `1280x720`, OpenH264 720p30 encode, UDP streaming, and optional Win32 `SendInput` injection.
- **Client (`apps/client` → `fastdesk-client.exe`):** Slint dark-mode UI (`ConnectView` / `StreamView`), UDP reassembly, OpenH264 decode, FPS & RTT display, mouse/wheel/keyboard forwarding.
- **Shared Crates (`crates/`):**
  - `fastdesk-core`: `SessionFsm`, `HeartbeatTracker`, `MetricsAggregator`, `LatestQueue`, `AppConfig`, `tracing` setup.
  - `fastdesk-protocol`: `WireMessage`, `InputEvent`, `postcard` serialization, letterbox coordinate mapping.
  - `fastdesk-capture`: `ScreenCapturer` trait + `DxgiCapturer` + D3D11 `VideoProcessorBlt` downscaler.
  - `fastdesk-codec`: `VideoEncoder` / `VideoDecoder` traits + `OpenH264Encoder` / `OpenH264Decoder`.
  - `fastdesk-input`: `InputInjector` trait + `Win32InputInjector` + VK/scancode keymap + stuck-key guard.
  - `fastdesk-network`: `SessionTransport` trait + `LanUdpTransport`, packetizer (`<= 1200B`), reassembler.
  - `fastdesk-ui`: Slint `MainWindow` bindings & `VideoSurface`.
- **Tests (`tests/lan_loopback_e2e.rs`):** Automated loopback UDP video + input integration test.

### Build Prerequisites (Windows 10/11 x64)

1. **Rust stable** (`x86_64-pc-windows-msvc`)
2. **Visual Studio Build Tools 2022** (Desktop development with C++ / Windows 10–11 SDK)
3. **NASM** on `PATH` for OpenH264 x86_64 SIMD (`winget install NASM.NASM`)

### Build & Test

```powershell
# Run fmt, clippy (-D warnings), workspace tests, and optional cargo-deny
./scripts/run-tests.ps1

# Build debug binaries
./scripts/build-windows.ps1

# Build optimized release binaries (recommended for 30fps testing)
./scripts/build-windows.ps1 -Release
```

### Running Host & Client

1. **Loopback / LAN (Video Only — Safe Default):**
   ```powershell
   # Terminal 1 (Host)
   .\target\release\fastdesk-host.exe

   # Terminal 2 (Client)
   .\target\release\fastdesk-client.exe
   ```
   Enter `127.0.0.1:9000` (or `<Host-LAN-IP>:9000`) and click **Connect**.

2. **Enabling Remote Input (`--enable-input`):**
   Input injection is **OFF by default** to prevent feedback loops during 1-machine loopback tests. To allow mouse/keyboard control on the Host:
   ```powershell
   .\target\release\fastdesk-host.exe --enable-input
   ```
   > **Safety on 1-machine loopback:** Keep the Client window small in one corner. If the cursor is captured, press `Alt+Tab` to focus the Host terminal and press `Ctrl+C` (Host automatically releases all held keys), or press `Ctrl+Shift+Esc` to close `fastdesk-host.exe`.

3. **Windows Firewall for 2-Machine LAN:**
   ```powershell
   New-NetFirewallRule -DisplayName "FastDesk UDP 9000" -Direction Inbound -Protocol UDP -LocalPort 9000 -Action Allow
   ```

### Reading `session_metrics` Logs

Every 30 seconds during an active session, both Host and Client emit a `session_metrics` log:
- `fps`: Frames sent/decoded per second (~27–30 under active motion; lower when screen is static).
- `rtt_ms`: UDP Ping/Pong round-trip latency in milliseconds.
- `bitrate_kbps`: Encoded/received H.264 stream bitrate.
- `dropped_frames`: Frames dropped due to network loss or latest-wins queue overflow.
- `ram_mb`: Process Working Set memory in MiB.

### Standalone Distribution Note

`dumpbin /dependents` confirms `fastdesk-host.exe` and `fastdesk-client.exe` only depend on standard Windows 10/11 system DLLs (`dxgi.dll`, `d3d11.dll`, `opengl32.dll`, `ws2_32.dll`, etc.) and `VCRUNTIME140.dll`. Target Windows machines without Visual Studio installed require the **Microsoft Visual C++ Redistributable 2015–2022 (x64)**.

---

## Tiếng Việt

Ứng dụng remote desktop / PC streaming native cho Windows viết bằng **Rust + Slint** (không dùng Electron/WebView).

### Phạm vi Tuần 1 (720p30 LAN Vertical Slice)

- **Host (`apps/host` → `fastdesk-host.exe`):** Chụp màn hình qua DXGI Desktop Duplication + downscale trên GPU D3D11 về `1280x720`, mã hóa OpenH264 720p30, truyền qua UDP và hỗ trợ nhận điều khiển chuột/bàn phím bằng Win32 `SendInput`.
- **Client (`apps/client` → `fastdesk-client.exe`):** Giao diện Slint dark mode (`ConnectView` / `StreamView`), ghép gói UDP, giải mã OpenH264, hiển thị FPS & độ trễ RTT, gửi sự kiện chuột/cuộn/phím.
- **Các crate dùng chung (`crates/`):**
  - `fastdesk-core`: `SessionFsm`, `HeartbeatTracker`, `MetricsAggregator`, `LatestQueue`, `AppConfig`, cấu hình `tracing`.
  - `fastdesk-protocol`: `WireMessage`, `InputEvent`, tuần tự hóa `postcard`, chuẩn hóa tọa độ vùng video (letterbox/pillarbox).
  - `fastdesk-capture`: Trait `ScreenCapturer` + `DxgiCapturer` + D3D11 `VideoProcessorBlt` downscaler.
  - `fastdesk-codec`: Trait `VideoEncoder` / `VideoDecoder` + `OpenH264Encoder` / `OpenH264Decoder`.
  - `fastdesk-input`: Trait `InputInjector` + `Win32InputInjector` + bảng ánh xạ VK/scancode + cơ chế nhả phím kẹt (`stuck-key guard`).
  - `fastdesk-network`: Trait `SessionTransport` + `LanUdpTransport`, chia gói (`<= 1200B`), ghép frame (`FrameReassembler`).
  - `fastdesk-ui`: Ràng buộc giao diện Slint `MainWindow` & `VideoSurface`.
- **Tests (`tests/lan_loopback_e2e.rs`):** Integration test tự động kiểm tra truyền video + input qua `127.0.0.1` UDP.

### Yêu cầu môi trường build (Windows 10/11 x64)

1. **Rust stable** (`x86_64-pc-windows-msvc`)
2. **Visual Studio Build Tools 2022** (Desktop development with C++ / Windows 10–11 SDK)
3. **NASM** trong `PATH` để bật SIMD x86_64 cho OpenH264 (`winget install NASM.NASM`)

### Build & Kiểm thử

```powershell
# Chạy kiểm tra format, clippy (-D warnings), toàn bộ test và cargo-deny (nếu có)
./scripts/run-tests.ps1

# Build bản debug
./scripts/build-windows.ps1

# Build bản release tối ưu (khuyên dùng khi test 30fps)
./scripts/build-windows.ps1 -Release
```

### Hướng dẫn chạy Host & Client

1. **Chạy Loopback / LAN (Chỉ xem màn hình — Mặc định an toàn):**
   ```powershell
   # Terminal 1 (Host)
   .\target\release\fastdesk-host.exe

   # Terminal 2 (Client)
   .\target\release\fastdesk-client.exe
   ```
   Nhập `127.0.0.1:9000` (hoặc `<IP-LAN-Host>:9000`) rồi bấm **Connect**.

2. **Bật điều khiển chuột/bàn phím (`--enable-input`):**
   Tính năng inject input **MẶC ĐỊNH TẮT** để tránh vòng lặp chuột khi test trên 1 máy. Để cho phép Client điều khiển Host:
   ```powershell
   .\target\release\fastdesk-host.exe --enable-input
   ```
   > **An toàn khi test 1 máy loopback:** Thu nhỏ cửa sổ Client ở một góc màn hình. Nếu chuột bị chiếm, nhấn `Alt+Tab` quay về Terminal Host và bấm `Ctrl+C` (Host tự động nhả toàn bộ phím đang giữ), hoặc nhấn `Ctrl+Shift+Esc` để đóng `fastdesk-host.exe`.

3. **Mở Windows Firewall khi chạy 2 máy qua LAN:**
   ```powershell
   New-NetFirewallRule -DisplayName "FastDesk UDP 9000" -Direction Inbound -Protocol UDP -LocalPort 9000 -Action Allow
   ```

### Cách đọc log `session_metrics`

Mỗi 30 giây trong phiên kết nối, cả Host và Client sẽ ghi log `session_metrics`:
- `fps`: Số khung hình gửi/giải mã mỗi giây (~27–30 khi có chuyển động; thấp hơn khi màn hình đứng yên).
- `rtt_ms`: Độ trễ khứ hồi Ping/Pong UDP tính bằng mili-giây.
- `bitrate_kbps`: Băng thông luồng H.264 thực tế.
- `dropped_frames`: Số frame bị bỏ do rớt gói mạng hoặc hàng đợi latest-wins đầy.
- `ram_mb`: Bộ nhớ Working Set của tiến trình (MiB).

### Lưu ý khi chạy trên máy Windows sạch

Kết quả `dumpbin /dependents` cho thấy `fastdesk-host.exe` và `fastdesk-client.exe` chỉ phụ thuộc các DLL hệ thống của Windows 10/11 (`dxgi.dll`, `d3d11.dll`, `opengl32.dll`, `ws2_32.dll`, ...) và `VCRUNTIME140.dll`. Máy đích chưa cài Visual Studio cần cài **Microsoft Visual C++ Redistributable 2015–2022 (x64)**.
