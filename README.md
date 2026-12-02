# FastDesk

[Tiếng Việt](#tiếng-việt) | [English](#english)

> **Phiên bản hiện tại / Current version:** `v0.1.0-alpha` (bản thử nghiệm gửi bạn bè test)

---

## Tiếng Việt

Ứng dụng điều khiển máy tính từ xa cho Windows (nhẹ, độ trễ thấp).

### Tính năng chính

- **Xem & điều khiển từ xa:** Kết nối qua Internet (Room ID + mã 6 số) hoặc mạng LAN (`IP:Port`).
- **Kết nối 1 chạm:** Lưu thiết bị đã tin cậy để lần sau bấm kết nối ngay, không cần nhập lại mã.
- **Chuột, bàn phím & Gamepad:** Hỗ trợ tay cầm Xbox/PlayStation *(máy Host cần cài thêm driver ViGEmBus)*.
- **Gửi/nhận file:** Chọn file gửi trực tiếp ngay trong cửa sổ xem màn hình, có thanh tiến độ.
- **Wake-on-LAN:** Đánh thức máy Host đang Sleep cùng mạng LAN bằng nút **Đánh thức**.
- **Ẩn màn hình (Privacy Mode):** Làm tối màn hình máy Host khi đang kết nối *(bấm `Ctrl + Alt + P` để bật lại nhanh)*.
- **Hỗ trợ cửa sổ Admin:** Điều khiển được Task Manager, Terminal Admin khi cài thêm Windows Service.

### Cài đặt nhanh

1. Tải `fastdesk-alpha-pack.zip` tại mục **[Releases](https://github.com/HoangThiLong/fastdesk/releases/tag/v0.1.0-alpha)** và giải nén toàn bộ vào cùng một thư mục.
2. Nếu máy Windows mới cài chưa chạy được, cài thêm **Microsoft Visual C++ Redistributable (x64)**.
3. *(Tùy chọn)* Trên máy **Host**:
   - Muốn dùng **Gamepad**: cài driver **ViGEmBus**.
   - Muốn bấm được **cửa sổ Admin** (Task Manager...): mở PowerShell quyền **Administrator** tại thư mục vừa giải nén và chạy:
     ```powershell
     .\scripts\install-service.ps1
     ```
     *(Gỡ ra khi không cần bằng `.\scripts\uninstall-service.ps1`)*

### Cách sử dụng

1. **Máy chia sẻ (Host):** Mở `fastdesk-host.exe` (hoặc `fastdesk-client.exe` → **Làm Host**) → bật **Cho phép điều khiển** nếu muốn người kia thao tác → bấm **Bắt đầu chờ kết nối** → gửi **Room ID** và **Mã 6 số** cho bạn.
2. **Máy điều khiển (Client):** Mở `fastdesk-client.exe` → **Kết nối tới Host** → nhập **Room ID** và **Mã 6 số** → bấm **Kết nối**.
3. Sau khi kết nối lần đầu, Host bấm **Tin cậy** để từ lần sau Client kết nối **1 chạm**.

### Lưu ý bản Alpha

- Đây là bản thử nghiệm sớm, chưa test rộng trên nhiều mạng khác nhau.
- **Wake-on-LAN** chỉ hoạt động khi 2 máy cùng mạng LAN và máy Host đã bật WoL trong BIOS/Windows.
- Khi máy Host hiện bảng **UAC hỏi quyền Admin**, Windows sẽ tạm chặn điều khiển từ xa — Client sẽ thấy cảnh báo để người ngồi ở máy Host bấm xác nhận giúp.

### Gửi báo lỗi & Build từ nguồn

- Gặp lỗi khi test: điền nhanh theo mẫu [FEEDBACK_TEMPLATE.md](FEEDBACK_TEMPLATE.md).
- Build từ nguồn (Rust + VS Build Tools + NASM): chạy `./scripts/run-tests.ps1` và `./scripts/build-windows.ps1 -Release`.

---

## English

Lightweight, low-latency remote desktop application for Windows.

### Key Features

- **Remote View & Control:** Connect over the Internet (Room ID + 6-digit code) or LAN (`IP:Port`).
- **1-Tap Connect:** Trust a device once to reconnect without entering the 6-digit code again.
- **Mouse, Keyboard & Gamepad:** Supports Xbox/PlayStation controllers *(Host requires ViGEmBus driver)*.
- **File Transfer:** Send files directly from the stream window with a live progress bar.
- **Wake-on-LAN:** Wake a sleeping Host on the same LAN with the **Đánh thức** button.
- **Privacy Mode:** Blank the Host's local screen during a session *(press `Ctrl + Alt + P` to restore immediately)*.
- **Admin Window Support:** Control Task Manager and elevated terminals when the Windows Service is installed.

### Quick Setup

1. Download `fastdesk-alpha-pack.zip` from **[Releases](https://github.com/HoangThiLong/fastdesk/releases/tag/v0.1.0-alpha)** and extract all files into the same folder.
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
2. **Client:** Open `fastdesk-client.exe` → **Kết nối tới Host** → enter the **Room ID** and **6-digit code** → click **Kết nối**.
3. On first connection, click **Tin cậy** on the Host to enable **1-tap connect** next time.

### Alpha Notes

- Early Alpha build; not yet widely tested across diverse networks.
- **Wake-on-LAN** requires both PCs on the same LAN and WoL enabled in Host BIOS/Windows.
- When a **UAC prompt** appears on the Host, Windows blocks remote input until someone at the Host confirms it.
- Bug reports: use [FEEDBACK_TEMPLATE.md](FEEDBACK_TEMPLATE.md). Build from source (Rust + VS Build Tools + NASM): `./scripts/run-tests.ps1` and `./scripts/build-windows.ps1 -Release`.
