# FastDesk v0.1.0

Ứng dụng điều khiển máy tính & chơi game từ xa gọn nhẹ cho Windows (Rust + Slint + WebRTC).

## Điểm nổi bật

- **Hình ảnh 1080p / 60 FPS & Tối ưu chơi game:** Hỗ trợ chuyển nóng `720p·30`, `720p·60`, `1080p·30`, `1080p·60 Game` với băng thông lên tới **20 Mbps**, lấy khung hình DXGI zero-copy và gộp chuột nhanh **8 ms (125 Hz)**.
- **Âm thanh hệ thống thời gian thực:** Truyền trực tiếp âm thanh game/máy tính Stereo **48 kHz** qua WASAPI, bật/tắt ngay trên thanh điều khiển.
- **Giao diện mới gọn gàng, không còn cửa sổ PowerShell:** Thiết kế tông tối công nghiệp trực quan kiểu StarDesk, thanh HUD nổi thu gọn khi toàn màn hình, ẩn hoàn toàn console đen và tích hợp nút **Nhật ký ứng dụng** ngay trong app.
- **Đầy đủ tiện ích từ xa:** Kết nối P2P/Relay qua `Room ID + Mã 6 số` hoặc LAN, lưu máy tin cậy **kết nối 1 chạm**, hỗ trợ tay cầm **Gamepad**, truyền file hai chiều (**512 MiB**), **Wake-on-LAN**, **Privacy Mode** (`Ctrl + Alt + P`) và điều khiển cửa sổ Admin (`FastDeskService`).

## Hướng dẫn nhanh

1. Tải **`fastdesk-v0.1.0-windows-x64.zip`** và giải nén toàn bộ vào cùng một thư mục.
2. Mở **`fastdesk-host.exe`** trên máy cần chia sẻ và **`fastdesk-client.exe`** trên máy điều khiển (cài thêm *Visual C++ Redistributable x64* nếu Windows báo thiếu DLL).
3. *(Tùy chọn trên Host)* Cài **ViGEmBus** nếu dùng tay cầm; chạy `.\scripts\install-service.ps1` (quyền Administrator) nếu cần điều khiển Task Manager / cửa sổ Admin.
