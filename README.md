# FastDesk

[Tiếng Việt](#tiếng-việt) | [English](#english)

> **Phiên bản hiện tại / Current version:** `v0.1.0-alpha.2` (bản Alpha thử nghiệm sau Task 12 & 13)

---

## Tiếng Việt

Ứng dụng điều khiển máy tính từ xa cho Windows (nhẹ, độ trễ thấp, viết bằng Rust + Slint).

### Tính năng chính

- **Xem & điều khiển từ xa (WebRTC / LAN):** Kết nối qua Internet (`Room ID` + mã 6 số, hỗ trợ Direct P2P / Relay) hoặc mạng LAN (`IP:Port`).
- **Kết nối 1 chạm:** Lưu thiết bị đã tin cậy (tự động lưu trong file mã hóa AES-256-GCM kèm khóa chính trong Windows Credential Manager) để lần sau bấm kết nối ngay không cần nhập lại mã.
- **Chuột, bàn phím & Gamepad:** Tối ưu kéo thả mượt, hỗ trợ phím chức năng/hệ thống (`Win`, `CapsLock`, `NumLock`, `PrintScreen`, Numpad, `Ctrl+phím`), tự nhả phím/nút khi mất focus, và truyền tay cầm Xbox/PlayStation *(máy Host cần cài thêm driver ViGEmBus)*.
- **Gửi/nhận file hai chiều:** Truyền file qua WebRTC hoặc LAN UDP với thanh tiến độ, kiểm tra SHA-256, hỏi xác nhận `[Chấp nhận]` / `[Từ chối]` trước khi nhận, giới hạn **512 MiB/file**.
- **Wake-on-LAN:** Đánh thức máy Host đang Sleep cùng mạng LAN bằng nút **Đánh thức** (nhận diện NIC/MAC qua Win32 API đa ngôn ngữ).
- **Ẩn màn hình (Privacy Mode):** Làm tối đen màn hình vật lý máy Host khi đang kết nối *(bấm `Ctrl + Alt + P` để khôi phục nhanh)*.
- **Cửa sổ Admin & UAC:** Hỗ trợ điều khiển Task Manager, Terminal Admin khi cài thêm Windows Service (`FastDeskService`) và hiện banner cảnh báo khi máy Host xuất hiện UAC prompt.

### Cài đặt nhanh

1. Tải **`fastdesk-alpha-pack.zip`** tại mục **[Releases](https://github.com/HoangThiLong/fastdesk/releases/tag/v0.1.0-alpha.2)** và giải nén toàn bộ vào cùng một thư mục.
2. Nếu máy Windows mới cài chưa chạy được, cài thêm **Microsoft Visual C++ Redistributable (x64)**.
3. *(Tùy chọn)* Trên máy **Host**:
   - Muốn dùng **Gamepad**: cài driver **ViGEmBus**.
   - Muốn bấm được **cửa sổ Admin** (Task Manager, PowerShell Admin...): mở PowerShell quyền **Administrator** tại thư mục vừa giải nén và chạy:
     ```powershell
     .\scripts\install-service.ps1
     ```
     *(Gỡ ra khi không cần bằng `.\scripts\uninstall-service.ps1`)*

### Cách sử dụng

1. **Máy chia sẻ (Host):** Mở `fastdesk-host.exe` (hoặc `fastdesk-client.exe` → **Làm Host**) → bật **Cho phép điều khiển** nếu muốn người kia thao tác → bấm **Bắt đầu chờ kết nối** → gửi **Room ID** và **Mã 6 số** cho bạn.
2. **Máy điều khiển (Client):** Mở `fastdesk-client.exe` → **Kết nối tới Host** → nhập **Room ID** và **Mã 6 số** (hoặc `IP:Port` nếu cùng LAN) → bấm **Kết nối**.
3. Sau khi kết nối lần đầu, Host bấm **Tin cậy** để từ lần sau Client kết nối **1 chạm** (hoặc gửi **Đánh thức** WoL).

### Hạn chế đã biết (Bản Alpha)

- Chưa test rộng trên nhiều cấu hình mạng/phần cứng; một số tình huống chuột (đa màn hình, DPI scaling cao) chưa kiểm thử kỹ.
- **Wake-on-LAN** chỉ hoạt động khi 2 máy cùng mạng LAN và Host đã bật WoL trong BIOS/UEFI + Device Manager NIC.
- **UAC / Windows Service** cần kiểm thử thực tế thêm trên nhiều phiên bản Windows 10/11.
- **Chuyển file** giới hạn tối đa **512 MiB** mỗi file để bảo đảm ổn định phiên.
- **Keyring / Trust Store mới** (file mã hóa AES-256-GCM + khóa chính trong Windows Credential Manager) cần test quá trình tự động migrate từ danh sách tin cậy của bản `v0.1.0-alpha` cũ.

### Gửi báo lỗi & Build từ nguồn

- Gặp lỗi khi test: điền nhanh theo mẫu [FEEDBACK_TEMPLATE.md](FEEDBACK_TEMPLATE.md) và đối chiếu [scripts/alpha-test-checklist.md](scripts/alpha-test-checklist.md).
- Build từ nguồn (Rust + VS Build Tools + NASM): chạy `./scripts/run-tests.ps1` và `./scripts/build-windows.ps1 -Release`.

---

## English

Lightweight, low-latency remote desktop application for Windows built with Rust + Slint.

### Key Features

- **Remote View & Control (WebRTC / LAN):** Connect over the Internet (`Room ID` + 6-digit code, Direct P2P / Relay) or LAN (`IP:Port`).
- **1-Tap Connect:** Store trusted devices (AES-256-GCM encrypted file with master key in Windows Credential Manager) to reconnect without re-entering codes.
- **Mouse, Keyboard & Gamepad:** Smooth dragging, extended key support (`Win`, `CapsLock`, `NumLock`, `PrintScreen`, Numpad, `Ctrl+key`), auto-release on focus loss, and Xbox/PlayStation controller forwarding *(Host requires ViGEmBus driver)*.
- **Two-Way File Transfer:** Send files over WebRTC or LAN UDP with progress bar, SHA-256 verification, explicit `[Chấp nhận]` / `[Từ chối]` confirmation prompt, capped at **512 MiB/file**.
- **Wake-on-LAN:** Wake a sleeping Host on the same LAN via **Đánh thức** (locale-independent Win32 NIC/MAC detection).
- **Privacy Mode:** Blank the Host's physical display during a session *(press `Ctrl + Alt + P` to restore immediately)*.
- **Admin Windows & UAC:** Control Task Manager and elevated terminals when `FastDeskService` is installed, with a UAC warning banner for the Client.

### Quick Setup

1. Download **`fastdesk-alpha-pack.zip`** from **[Releases](https://github.com/HoangThiLong/fastdesk/releases/tag/v0.1.0-alpha.2)** and extract all files into the same folder.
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
