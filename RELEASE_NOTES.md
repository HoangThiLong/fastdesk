# FastDesk v0.1.0-alpha.2

> **Trạng thái:** Bản thử nghiệm sớm (**Alpha**), chưa kiểm thử diện rộng trên nhiều máy/mạng thực tế.  
> **Lưu ý xác minh:** Toàn bộ 72 workspace unit/integration tests đã pass, nhưng **phục hồi DXGI (UAC/đổi độ phân giải)** và **Cloudflare Worker signaling runtime** (bao gồm `role=probe` & quy tắc TTL 120s — cần deploy bản Worker mới) chưa được xác nhận trên môi trường chạy thật nhiều máy.

## Tổng hợp thay đổi theo từng Task (5 – 13)

- **Task 5 — Giao diện thống nhất & Metrics:** Hợp nhất luồng `HomeView`, `HostView`, `ClientView`, `StreamView` bằng Slint; hiển thị `Route (Direct P2P / Relay)`, `FPS`, `Bitrate`, `RTT`, `Dropped`, `RAM`.
- **Task 6 — Tối ưu Input:** Giảm giật chuột nhờ `MouseMoveCoalescer`, `InputHeartbeat`, tự nhả nút chuột khi mất tín hiệu/rời cửa sổ.
- **Task 7 & 8 — Signaling & Kết nối 1 chạm:** Kết nối Internet qua Cloudflare Worker (`Room ID + Mã 6 số`), xác thực Ed25519 và danh sách thiết bị tin cậy **kết nối 1 chạm**.
- **Task 9 — Wake-on-LAN & Privacy Mode:** Thêm nút **Đánh thức** máy Host từ Sleep; thêm chế độ làm tối đen màn hình Host (`WDA_EXCLUDEFROMCAPTURE`, phím khẩn cấp `Ctrl + Alt + P`).
- **Task 10 — Gamepad & Chuyển file:** Hỗ trợ tay cầm Xbox/PS (`gilrs` → `ViGEmBus` ảo trên Host) và chuyển file hai chiều kèm thanh tiến độ + SHA-256.
- **Task 11 — Windows Service & UAC:** Thêm `FastDeskService` (`scripts/install-service.ps1`) để thao tác được Task Manager/cửa sổ Admin và hiện banner cảnh báo khi Host bật UAC.
- **Task 12 — Fix 4 lỗi P0 (Alpha Blocker):**
  - **DXGI capture:** Drop `IDXGIOutputDuplication` cũ trước khi tạo lại, retry tối đa 3 lần (500 ms), tái khởi tạo scaler/staging khi đổi độ phân giải.
  - **File Transfer:** Chuyển tính SHA-256 và đọc/ghi chunk sang background (`spawn_blocking`), fix kích thước gói LAN UDP (`1024 B`), giới hạn **512 MiB/file**, thêm hộp xác nhận `[Chấp nhận]` / `[Từ chối]`.
  - **Signaling Probe & TTL:** Tách `role=probe` khỏi socket `client` đang ghép cặp; TTL 120s chỉ khóa mã 6 số (giữ thông luồng `auth_token` tin cậy); Host chờ dịu (`15s`) khi phòng bị khóa thay vì spam lỗi 403.
- **Task 13 — Fix 6 lỗi P1 & dọn repo:**
  - **Privacy Mode:** Dùng `GetStockObject(BLACK_BRUSH)` + `WM_ERASEBKGND`/`WM_PAINT` thay `CreateSolidBrush`/`DeleteObject` bị lỗi từ lần bật thứ 2.
  - **Trust Store (>2560 B):** Lưu danh sách thiết bị trong file mã hóa AES-256-GCM và chỉ lưu master key 256-bit trong Windows Credential Manager (kèm tự migrate bản cũ).
  - **Named Pipe đa luồng:** Chuyển `serve_elevated_pipe_loop` sang `FILE_FLAG_OVERLAPPED` nhiều worker để kiểm tra trạng thái service không bị timeout giữa phiên stream.
  - **Input đầy đủ hơn:** Bổ sung `LWin`/`RWin`, `CapsLock`, `NumLock`, `PrintScreen`, Numpad, tổ hợp `Ctrl+phím`, lấy kích thước video thực thay vì `1280x720`, nhả toàn bộ `held_keys` + chuột khi mất focus hoặc tắt điều khiển.
  - **NIC đa ngôn ngữ:** Đọc card mạng & MAC bằng Win32 `GetAdaptersAddresses` thay vì parse output tiếng Anh của `ipconfig`.
  - **Chống khựng UI & dọn repo:** Đưa `shutdown().join()` ra background thread; tái sử dụng buffer decode khi hàng đợi UI đầy; xóa `desktop.ini`.

## Cài đặt nhanh

1. Tải và giải nén `fastdesk-alpha-pack.zip` (giữ nguyên các file trong cùng thư mục).
2. Cài **Visual C++ Redistributable (x64)** nếu Windows báo thiếu DLL.
3. *(Tùy chọn cho Host)* Cài **ViGEmBus** nếu dùng tay cầm; chạy `.\scripts\install-service.ps1` (quyền Administrator) nếu cần bấm cửa sổ Admin.

## Lưu ý & Hạn chế

- **Chưa test rộng thực tế:** Chuột đa màn hình/DPI cao, WoL (cần NIC/BIOS hỗ trợ), UAC thực tế, và migrate keyring cũ cần kiểm thử thêm qua phản hồi bạn bè.
- Gửi lỗi / góp ý theo mẫu trong [FEEDBACK_TEMPLATE.md](FEEDBACK_TEMPLATE.md).
