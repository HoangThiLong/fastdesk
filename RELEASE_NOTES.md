# FastDesk v0.1.0-alpha — Release Notes

> **Trạng thái / Status:** **ALPHA (Thử nghiệm nội bộ — chưa test rộng)**  
> **Ngày phát hành:** 2026-12-02

Đây là bản phát hành **Alpha đầu tiên (`v0.1.0-alpha`)** của FastDesk — hoàn thiện đầy đủ bộ tính năng điều khiển từ xa cốt lõi qua WebRTC P2P/Relay và LAN UDP. Mục tiêu của bản phát hành này là gửi cho bạn bè thử nghiệm rộng rãi trên nhiều cấu hình máy/mạng để thu thập feedback và tối ưu độ ổn định trước giai đoạn Beta.

---

## Tổng hợp tính năng mới theo từng Task (Task 5 – Task 11)

### Task 5 — Giao diện Slint thống nhất & Telemetry
- Gộp luồng dùng vào một ứng dụng dark-mode thống nhất (`HomeView` → `HostView` / `ClientView` → `StreamView`).
- Host tự động sinh `Room ID` và `Mã 6 số`, chọn bitrate (`1500` / `3000` / `5000` / `8000` kbps), bật/tắt **Cho phép điều khiển**.
- Hiển thị route kết nối thực tế (`Direct P2P` / `Relay` / `LAN UDP`) cùng chỉ số FPS, Bitrate, RTT, Dropped frames và RAM.

### Task 6, 6b & 6c — Tối ưu Input & Cải tổ điều khiển chuột
- Tách WebRTC input DataChannel: `input-unreliable` (`MouseMove` coalescing 16 ms + `MouseWheel` + `InputHeartbeat` 100 ms) và `input-reliable` (`MouseButton` + `KeyEvent` + gói điều khiển).
- Sửa triệt để lỗi kẹt giữ nút chuột (`MouseButton::Up`) và rơi kéo thả:
  - Đẩy tọa độ `Move` kèm ngay trên `input-reliable` trước click/release (`Move → Button`).
  - Nới safety-net tự nhả từ 200 ms lên **`2000 ms` im lặng hoàn toàn** để không cắt đứt khi kéo cửa sổ chậm.
  - Bắt đầy đủ `PointerEventKind.move` và `PointerEventKind.cancel` trong Slint, reset trạng thái input mỗi phiên mới.

### Task 8 — Danh sách Thiết bị đã tin cậy & Kết nối 1 chạm
- Lưu thiết bị tin cậy an toàn trong Windows Credential Manager (`KeyringTrustStore`), chống giả mạo bằng chữ ký **Ed25519**.
- Prompt **"Tin cậy thiết bị này?"** phía Host sau khi kết nối thành công lần đầu.
- Client hiển thị trạng thái Online/Offline, hỗ trợ **Kết nối 1 chạm** không cần nhập lại mã 6 số và nút **Xóa tin cậy**.

### Task 9 — Wake-on-LAN & Privacy Mode
- **Wake-on-LAN:** Host tự động dò địa chỉ MAC card mạng vật lý (loại trừ adapter ảo) và truyền an toàn qua kênh DTLS sang Client; Client bấm **"Đánh thức"** để gửi magic packet 102 byte qua UDP broadcast.
- **Privacy Mode:** Nút **"Ẩn màn hình cục bộ"** trên Host dùng cửa sổ phủ đen với `WDA_EXCLUDEFROMCAPTURE` giúp Client vẫn xem/điều khiển bình thường trong khi màn hình vật lý Host tối đen; hỗ trợ phím tắt khẩn cấp **`Ctrl + Alt + P`**.

### Task 10 — Hỗ trợ Gamepad & Chuyển file hai chiều
- **Gamepad:** Client đọc tay cầm Xbox/PS/HID qua `gilrs`, hiển thị trạng thái kết nối ngay trên UI, truyền analog qua `input-unreliable` và nút bấm qua `input-reliable`; Host giả lập tay cầm Xbox 360 qua `vigem-client` (ViGEmBus).
- **Chuyển file:** Kênh `file-transfer` ordered/reliable tách riêng, truyền chunk `16 KiB` kèm cửa sổ trượt `128 KiB`, kiểm tra toàn vẹn **SHA-256** và lưu an toàn qua `.part`. Hỗ trợ nút **"Gửi file"** + progress bar trong `StreamView` và thư mục nhận trên `HostView`.

### Task 11 — Cửa sổ quyền Admin & Phát hiện UAC
- Hỗ trợ cài đặt **FastDeskService** (Windows Service quyền `LocalSystem`) chạy worker `--elevated-worker` trong phiên console active, nhận input qua Named Pipe (`\\.\pipe\fastdesk-elevated-input`) để thao tác được Task Manager, PowerShell Admin và ứng dụng chạy quyền Administrator.
- Phát hiện **UAC Secure Desktop** (`Winlogon`) trên Host và hiển thị thanh cảnh báo tức thời ở phía Client: *"Host đang có UAC prompt, cần xác nhận trên máy Host"*.
- Bổ sung script cài/gỡ Service: `scripts/install-service.ps1` và `scripts/uninstall-service.ps1`.

---

## Lưu ý cài đặt gói Alpha (`fastdesk-alpha-pack.zip`)

1. Cài **Microsoft Visual C++ Redistributable 2015–2022 (x64)** trên máy Windows chưa có bộ runtime C++.
2. Giải nén giữ nguyên `fastdesk-host.exe`, `fastdesk-client.exe` và `config.local.toml` trong cùng một thư mục.
3. Nếu muốn Host giả lập tay cầm từ xa: cài driver **ViGEmBus** trên máy Host.
4. Nếu muốn điều khiển cửa sổ Admin trên Host: mở PowerShell quyền **Administrator** và chạy `.\scripts\install-service.ps1`.

---

## Hạn chế đã biết (Alpha)

- Bản Alpha **chưa được kiểm thử diện rộng** trên nhiều mạng ISP/NAT thực tế khác nhau.
- Độ mượt kéo-thả chuột trong điều kiện mạng yếu/mất gói cao cần test thực tế thêm từ nhiều người dùng.
- Wake-on-LAN phụ thuộc hỗ trợ NIC/BIOS và cùng mạng LAN (broadcast).
- Privacy Mode (`WDA_EXCLUDEFROMCAPTURE`) và Windows Service Admin/UAC mới được kiểm thử bằng unit/pipe test, cần xác minh thực tế trên Windows 10/11 với quyền Administrator.
- Hộp thoại UAC (Secure Desktop) chặn `SendInput` ở cấp hệ điều hành nên vẫn cần xác nhận trực tiếp trên máy Host.

---

## Gửi Feedback

Khi gặp lỗi hoặc có góp ý trong lúc thử nghiệm, vui lòng điền theo mẫu tại **`FEEDBACK_TEMPLATE.md`** kèm log và ảnh chụp màn hình.
