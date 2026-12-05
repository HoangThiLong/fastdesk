# FastDesk

[Tiếng Việt](#tiếng-việt) | [English](#english)

> **Phiên bản hiện tại / Current version:** `v0.1.0`

---

## Tiếng Việt

Ứng dụng điều khiển máy tính & chơi game từ xa cho Windows (nhẹ, độ trễ thấp, viết bằng Rust + Slint).

### Tính năng chính

- **1080p / 60 FPS Gaming & Đổi chế độ trực tiếp:** Tuỳ chọn nhanh `720p·30`, `720p·60`, `1080p·30`, `1080p·60 Game` cùng bitrate tới **20 Mbps** ngay trên thanh HUD nổi thu gọn khi đang stream.
- **Âm thanh hệ thống WASAPI thời gian thực:** Truyền âm thanh game/máy tính Stereo `48 kHz` độ trễ thấp, có nút bật/tắt trực tiếp trên cả Host và Client.
- **Giao diện tối giản kiểu StarDesk & Nhật ký tích hợp:** Thanh điều hướng dọc vào thẳng danh sách máy tin cậy, **không bung cửa sổ PowerShell/Console** khi mở app, tích hợp sẵn nút mở **Nhật ký ứng dụng** ngay trong giao diện.
- **Xem & điều khiển từ xa (WebRTC / LAN):** Kết nối qua Internet (`Room ID` + mã 6 số, Direct P2P / Relay) hoặc mạng LAN (`IP:Port`), lưu thiết bị tin cậy **kết nối 1 chạm** (mã hóa AES-256-GCM).
- **Chuột 125 Hz, bàn phím & Gamepad:** Chu kỳ gộp chuột `8 ms` mượt cho game, hỗ trợ phím hệ thống (`Win`, `CapsLock`, `NumLock`, `PrintScreen`, Numpad, `Ctrl+phím`) và tay cầm Xbox/PlayStation *(Host cần driver ViGEmBus)*.
- **Tiện ích đầy đủ:** Chuyển file hai chiều (tới **512 MiB**, kiểm tra SHA-256), **Wake-on-LAN**, **Privacy Mode** làm tối màn hình Host (`Ctrl + Alt + P`), và hỗ trợ cửa sổ Admin/UAC qua `FastDeskService`.

### Cài đặt nhanh

1. Tải **`fastdesk-v0.1.0-windows-x64.zip`** tại mục **[Releases](https://github.com/HoangThiLong/fastdesk/releases/tag/v0.1.0)** và giải nén toàn bộ vào cùng một thư mục.
2. Nếu máy Windows mới cài chưa chạy được, cài thêm **Microsoft Visual C++ Redistributable (x64)**.
3. *(Tùy chọn)* Trên máy **Host**:
   - Muốn dùng **Gamepad**: cài driver **ViGEmBus**.
   - Muốn bấm được **cửa sổ Admin** (Task Manager, PowerShell Admin...): mở PowerShell quyền **Administrator** tại thư mục vừa giải nén và chạy:
     ```powershell
     .\scripts\install-service.ps1
     ```
     *(Gỡ ra khi không cần bằng `.\scripts\uninstall-service.ps1`)*

### Cách sử dụng

1. **Máy chia sẻ (Host):** Mở `fastdesk-host.exe` (hoặc mở `fastdesk-client.exe` → tab **Chia sẻ máy này**) → bật **Cho phép điều khiển** → bấm **Bắt đầu chia sẻ** → gửi **Room ID** và **Mã 6 số**.
2. **Máy điều khiển (Client):** Mở `fastdesk-client.exe` → nhập **Room ID** và **Mã 6 số** (hoặc `IP:Port` nếu cùng LAN) → bấm **Kết nối**.
3. Sau khi kết nối lần đầu, Host bấm **Tin cậy** để từ lần sau Client kết nối **1 chạm** hoặc bấm **Đánh thức (WoL)**.

### Lưu ý

- **Wake-on-LAN** cần 2 máy cùng mạng LAN và Host đã bật WoL trong BIOS/UEFI + Device Manager NIC.
- **Chuyển file** giới hạn tối đa **512 MiB** mỗi file.
- OpenH264 hiện mã hóa bằng CPU; nếu mạng yếu hoặc CPU tải cao có thể hạ nhanh về `720p · 60 FPS` ngay trên thanh HUD.

### Gửi báo lỗi & Build từ nguồn

- Gặp lỗi khi test: điền nhanh theo mẫu [FEEDBACK_TEMPLATE.md](FEEDBACK_TEMPLATE.md) và đối chiếu [scripts/alpha-test-checklist.md](scripts/alpha-test-checklist.md).
- Build từ nguồn (Rust + VS Build Tools + NASM): chạy `./scripts/run-tests.ps1` và `./scripts/build-windows.ps1 -Release`.

---

## English

Lightweight, low-latency remote desktop application for Windows built with Rust + Slint.

### Key Features

- **1080p / 60 FPS Gaming & Live Quality Switcher:** Switch live between `720p·30`, `720p·60`, `1080p·30`, and `1080p·60 Game` up to **20 Mbps** from the collapsible floating HUD.
- **Real-Time WASAPI System Audio:** Low-latency `48 kHz` stereo desktop/game audio streaming with instant mute toggles on both Host and Client.
- **Clean StarDesk-Style UI & Built-in Log Drawer:** Direct device dashboard with a left navigation rail, **zero external PowerShell/console windows**, and an integrated live log viewer.
- **Remote View & Control (WebRTC / LAN):** Internet (`Room ID` + 6-digit code, Direct P2P / Relay) or LAN (`IP:Port`) with **1-tap reconnect** for trusted devices.
- **125 Hz Gaming Mouse, Keyboard & Gamepad:** `8 ms` mouse coalescing, system keys, and Xbox/PlayStation controller forwarding *(Host requires ViGEmBus)*.
- **Full Desktop Toolkit:** Two-way file transfer (**512 MiB** max, SHA-256 verified), **Wake-on-LAN**, **Privacy Mode** (`Ctrl + Alt + P`), and Admin/UAC support via `FastDeskService`.

### Quick Setup

1. Download **`fastdesk-v0.1.0-windows-x64.zip`** from **[Releases](https://github.com/HoangThiLong/fastdesk/releases/tag/v0.1.0)** and extract all files into the same folder.
2. Install **Microsoft Visual C++ Redistributable (x64)** if running on a clean Windows machine.
3. *(Optional on Host)*:
   - For **Gamepad**: install the **ViGEmBus** driver.
   - For **Admin windows**: open PowerShell **as Administrator** in the extracted folder and run:
     ```powershell
     .\scripts\install-service.ps1
     ```
     *(Remove anytime with `.\scripts\uninstall-service.ps1`)*

### How to Use

1. **Host:** Open `fastdesk-host.exe` (or `fastdesk-client.exe` → **Làm Host**) → enable **Cho phép điều khiển** if remote input is needed → click **Bắt đầu chờ kết nối** → share the **Room ID** and **6-digit code**.
2. **Client:** Open `fastdesk-client.exe` → **Kết nối tới Host** → enter the **Room ID** and **6-digit code** (or `IP:Port` on LAN) → click **Kết nối**.
3. On first connection, click **Tin cậy** on the Host to enable **1-tap connect** and Wake-on-LAN next time.

### Known Limitations (Alpha)

- Early Alpha build; not yet widely tested across diverse networks/monitors (mouse edge cases and high-DPI multi-monitor need further testing).
- **Wake-on-LAN** requires both PCs on the same LAN and WoL enabled in Host BIOS/UEFI and NIC settings.
- **UAC / Elevated Windows Service** requires additional real-world testing across Windows 10/11 builds.
- **File Transfer** is capped at **512 MiB** per file.
- **New encrypted Trust Store** (AES-256-GCM file + Credential Manager master key) needs real-world migration verification from `v0.1.0-alpha`.
- Bug reports: use [FEEDBACK_TEMPLATE.md](FEEDBACK_TEMPLATE.md) and [scripts/alpha-test-checklist.md](scripts/alpha-test-checklist.md). Build from source (Rust + VS Build Tools + NASM): `./scripts/run-tests.ps1` and `./scripts/build-windows.ps1 -Release`.
