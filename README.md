# FastDesk

[English](#english) | [Tiếng Việt](#tieng-viet)

> **Trạng thái hiện tại / Status:** `v0.1.0-alpha` — Bản Alpha thử nghiệm nội bộ, đầy đủ tính năng cốt lõi để test rộng cùng bạn bè (chưa kiểm thử diện rộng).

---

## Tiếng Việt

**FastDesk** là ứng dụng remote desktop / PC streaming native cho Windows viết bằng **Rust + Slint** (không Electron/WebView), ưu tiên độ trễ thấp, bảo mật xác thực Ed25519 + DTLS và truyền hình ảnh H.264 720p30.

### Tính năng hiện có (Alpha v0.1.0-alpha)

1. **Truyền hình ảnh & Mạng (WebRTC + LAN UDP):**
   - Chụp màn hình bằng DXGI Desktop Duplication + downscale trên GPU D3D11 về `1280x720`, mã hóa/giải mã OpenH264.
   - Hỗ trợ **WebRTC** (STUN/TURN, tự chọn route `Direct P2P` hoặc `Relay`) và kết nối **LAN UDP** trực tiếp (`IP:Port`), kèm khôi phục keyframe tự động qua RTCP PLI.
   - Chỉnh bitrate linh hoạt (`1500` / `3000` / `5000` / `8000` kbps) và đồng bộ từ Client sang Host.
2. **Giao diện Slint thống nhất (`HomeView` → `HostView` / `ClientView` → `StreamView`):**
   - Giao diện dark-mode thống nhất cho cả Host (chia sẻ màn hình) và Client (điều khiển từ xa).
   - Hiển thị thông số thời gian thực trên thanh dưới: Route (`Direct P2P` / `Relay` / `LAN UDP`), FPS, Bitrate, RTT, Dropped frames, RAM.
3. **Điều khiển Chuột & Bàn phím độ trễ thấp:**
   - Tách 2 kênh DataChannel WebRTC:
     - `input-unreliable` (`unordered, max_retransmits=0`): gửi `MouseMove` (16 ms coalescing) + `MouseWheel` + `InputHeartbeat` 100 ms.
     - `input-reliable` (`ordered, reliable`): gửi `MouseButton`, `KeyEvent` và thông điệp điều khiển.
   - Đồng bộ thứ tự `Move → Button`, bắt `PointerEventKind.move/cancel` trên Slint, chủ động nhả nút khi mất focus hoặc ngắt phiên, và safety-net tự nhả sau `2000 ms` im lặng hoàn toàn.
4. **Danh sách Thiết bị đã tin cậy & Kết nối 1 chạm:**
   - Xác thực định danh cặp khóa **Ed25519** (chống giả mạo & replay token) kết hợp lưu trữ an toàn qua **Windows Credential Manager (`KeyringTrustStore`)**.
   - Host hiện prompt xác nhận **"Tin cậy thiết bị này?"**; từ các lần sau Client thấy trạng thái Online/Offline và nhấn **1 chạm ("Kết nối")** không cần nhập lại mã 6 số.
5. **Wake-on-LAN (WoL) & Privacy Mode:**
   - **Wake-on-LAN:** Host tự động nhận diện địa chỉ MAC card mạng vật lý và đồng bộ an toàn qua DTLS `input-reliable`. Client có nút **"Đánh thức"** trong danh sách thiết bị tin cậy để gửi magic packet 102 byte qua UDP broadcast.
   - **Privacy Mode (Ẩn màn hình cục bộ):** Toggle trong `HostView` che đen toàn bộ màn hình vật lý Host bằng lớp phủ Win32 gắn `WDA_EXCLUDEFROMCAPTURE` (Client vẫn xem và điều khiển bình thường). Hỗ trợ tắt nhanh bằng phím tắt khẩn cấp **`Ctrl + Alt + P`**.
6. **Hỗ trợ Gamepad (Xbox / PlayStation / HID):**
   - Client đọc tay cầm qua `gilrs`, hiển thị trạng thái kết nối ngay trong `ClientView` và `StreamView`.
   - Gửi analog sticks/triggers qua `input-unreliable` và nút bấm qua `input-reliable`.
   - Host ánh xạ sang tay cầm Xbox 360 ảo thông qua **ViGEm (`vigem-client`)**.
7. **Chuyển File hai chiều (Chunked + SHA-256):**
   - Mở kênh WebRTC `file-transfer` ordered/reliable tách riêng (không gây nghẽn chuột/phím).
   - Truyền chunk `16 KiB` với sliding window `128 KiB`, kiểm tra toàn vẹn **SHA-256** qua file tạm `.part` trước khi lưu.
   - Hỗ trợ nút **"Gửi file"** kèm thanh tiến độ (`progress bar`) và nút **Hủy** trên `StreamView`, cùng ô cấu hình thư mục nhận (`Downloads\FastDesk`) trên `HostView`.
8. **Xử lý cửa sổ quyền Admin & UAC:**
   - Hỗ trợ chạy `FastDeskService` dưới quyền `LocalSystem` kết hợp worker `--elevated-worker` trong phiên desktop active giao tiếp qua Named Pipe (`\\.\pipe\fastdesk-elevated-input`) để vượt UIPI, điều khiển được Task Manager, PowerShell/Terminal Admin.
   - Phát hiện **UAC Secure Desktop** (`Winlogon`) và hiển thị cảnh báo trực tiếp cho Client: *"Host đang có UAC prompt, cần xác nhận trên máy Host"*.

---

### Yêu cầu & Hướng dẫn cài đặt

#### Dành cho người dùng bản đóng gói (`fastdesk-alpha-pack.zip`)

1. Giải nén toàn bộ thư mục gói alpha (giữ `fastdesk-host.exe`, `fastdesk-client.exe` và `config.local.toml` cùng một thư mục).
2. Cài đặt **Microsoft Visual C++ Redistributable 2015–2022 (x64)** nếu máy Windows sạch chưa có.
3. *(Tùy chọn cho Host dùng Gamepad)*: Cài driver **ViGEmBus** trên máy Host để bật tay cầm Xbox 360 ảo.
4. *(Tùy chọn cho Host cần điều khiển cửa sổ Admin)*: Mở PowerShell bằng **Run as Administrator** tại thư mục giải nén và chạy:
   ```powershell
   .\scripts\install-service.ps1
   ```
   Gỡ service bất kỳ lúc nào bằng:
   ```powershell
   .\scripts\uninstall-service.ps1
   ```

#### Dành cho lập trình viên build từ mã nguồn (Windows 10/11 x64)

- Yêu cầu: **Rust stable (`x86_64-pc-windows-msvc`)**, **Visual Studio Build Tools 2022 (C++ / Windows SDK)**, **NASM** trên `PATH` (`winget install NASM.NASM`).
```powershell
# Kiểm tra fmt, clippy (-D warnings) và toàn bộ test
./scripts/run-tests.ps1

# Build bản Release tối ưu
./scripts/build-windows.ps1 -Release
```

---

### Hướng dẫn sử dụng (UI Flow)

1. **Phía Host (Chia sẻ màn hình):**
   - Mở `fastdesk-host.exe` (hoặc `fastdesk-client.exe` → chọn **Làm Host**).
   - Ghi lại **Room ID** và **Mã 6 số** (hoặc bật **Cho phép điều khiển** khi muốn người kia thao tác chuột/phím/gamepad).
   - Nhấn **"Bắt đầu chờ kết nối"**. Khi Client kết nối lần đầu, chọn **"Tin cậy"** nếu muốn cho phép kết nối 1 chạm ở các lần sau.
   - Có thể bật **"Ẩn màn hình cục bộ"** (`Ctrl + Alt + P` để tắt khẩn cấp) hoặc chọn **"Gửi file"** ngay trong `HostView`.
2. **Phía Client (Điều khiển từ xa):**
   - Mở `fastdesk-client.exe` → chọn **Kết nối tới Host**.
   - **Lần đầu:** Nhập **Room ID** + **Mã 6 số** → nhấn **Kết nối**.
   - **Các lần sau:** Dùng nút **Kết nối** (1 chạm) hoặc **Đánh thức** (WoL) trong mục **Thiết bị đã tin cậy**.
   - Trong `StreamView`: dùng **Bật điều khiển** để thao tác chuột/phím/gamepad, nhấn **Gửi file** để gửi file kèm progress bar, hoặc **Ngắt kết nối** để thoát.

---

### Hạn chế đã biết (Known Limitations — Alpha)

- **Chưa kiểm thử diện rộng qua mạng Internet thực tế:** Phần lớn tính năng mới ở Tasks 6c–11 đã pass unit/loopback test và build Release, cần test 2 máy nhiều điều kiện mạng hơn.
- **Chuột / kéo thả (drag & drop) qua mạng có jitter cao:** Đã cải tổ cơ chế `2000 ms` silence, thứ tự `Move → Button` và Slint `cancel`, nhưng cần bạn bè test thực tế thêm để chốt ổn định hoàn toàn trên nhiều tựa game/ứng dụng.
- **Wake-on-LAN:** Chỉ hoạt động khi Host và Client ở cùng mạng LAN (hoặc router hỗ trợ directed broadcast), NIC + BIOS/UEFI của máy Host đã bật Wake-on-LAN, và Client đã kết nối thành công ít nhất 1 lần trước đó để đồng bộ MAC.
- **Gamepad:** Yêu cầu Host có sẵn driver **ViGEmBus**; một số tay cầm đặc thù có thể cần chế độ tương thích XInput/WGI trên Windows.
- **Privacy Mode & Admin/UAC Service:** `WDA_EXCLUDEFROMCAPTURE` trên nhiều cấu hình GPU/Windows khác nhau và hành vi `FastDeskService` khi gặp UAC Secure Desktop mới được kiểm thử mức unit/pipe/desktop API, cần xác minh thực tế 2 máy với quyền Administrator.
- **UAC Secure Desktop:** Khi hộp thoại UAC hiện lên trên `Winlogon`, Windows chặn hoàn toàn `SendInput` từ mọi ứng dụng thông thường — bắt buộc người ngồi tại máy Host xác nhận thủ công.

---

## English

Native Windows remote desktop / PC streaming app built with **Rust + Slint** (no Electron/WebView).

### Features (`v0.1.0-alpha`)

- **WebRTC + LAN UDP Streaming:** DXGI Desktop Duplication capture + D3D11 GPU downscale to `1280x720`, OpenH264 720p30 encode/decode (`1500`–`8000` kbps bitrate sync, RTCP PLI recovery, Direct P2P / Relay telemetry).
- **Unified Slint Dark UI:** `HomeView` → `HostView` / `ClientView` → `StreamView` with live FPS, Bitrate, RTT, Dropped frames, and RAM metrics.
- **Low-Latency Input:** `input-unreliable` (16 ms `MouseMove` coalescing + `MouseWheel` + 100 ms `InputHeartbeat`) and `input-reliable` (`MouseButton`, `KeyEvent`, reliable `Move -> Button` ordering, Slint `move/cancel` handling, `2000 ms` silence release).
- **Trusted Devices (1-Tap Connect):** Ed25519 challenge/signature anti-spoofing + `KeyringTrustStore` persistence with online probing and instant trust revocation.
- **Wake-on-LAN & Host Privacy Mode:** DTLS-synced Host MAC + 102-byte UDP magic packet wake button; local Host screen blanking using `WDA_EXCLUDEFROMCAPTURE` with `Ctrl+Alt+P` emergency unlock.
- **Gamepad Support:** Client `gilrs` controller polling (Xbox/PS/HID, analog via unreliable, buttons via reliable) mapped to virtual Xbox 360 controllers on Host via `vigem-client` (requires ViGEmBus driver on Host).
- **Two-Way Chunked File Transfer:** Dedicated `file-transfer` reliable DataChannel (`16 KiB` chunks, `128 KiB` sliding window, `.part` atomic writes, SHA-256 verification, `StreamView` progress bar + `HostView` receive folder).
- **Admin Windows & UAC Handling:** Optional `FastDeskService` (`LocalSystem`) + active console `--elevated-worker` + SDDL-secured Named Pipe (`\\.\pipe\fastdesk-elevated-input`), plus `Winlogon` Secure Desktop UAC detection warning the Client.

See [RELEASE_NOTES.md](RELEASE_NOTES.md), [FEEDBACK_TEMPLATE.md](FEEDBACK_TEMPLATE.md), and [scripts/alpha-test-checklist.md](scripts/alpha-test-checklist.md) for testing and release details.
