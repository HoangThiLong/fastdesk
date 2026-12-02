# FastDesk v0.1.0-alpha

> Bản thử nghiệm sớm (Alpha) — đầy đủ tính năng cơ bản để bạn bè test và góp ý.

## Có gì mới?

- **Giao diện thống nhất:** Dùng chung một app cho cả chia sẻ màn hình (Host) và điều khiển (Client).
- **Kết nối 1 chạm:** Lưu thiết bị tin cậy sau lần đầu, các lần sau bấm **Kết nối** là vào luôn.
- **Điều khiển mượt hơn:** Cải thiện độ mượt chuột, kéo thả cửa sổ và tự nhả nút khi mất focus.
- **Hỗ trợ Gamepad:** Cắm tay cầm Xbox/PS ở máy Client để chơi/điều khiển trên Host *(Host cần cài ViGEmBus)*.
- **Gửi file trực tiếp:** Nút **Gửi file** kèm thanh tiến độ ngay trên màn hình xem.
- **Wake-on-LAN & Ẩn màn hình:** Nút **Đánh thức** máy Host từ Sleep; chế độ **Ẩn màn hình cục bộ** (`Ctrl + Alt + P` để tắt nhanh).
- **Cửa sổ Admin & UAC:** Hỗ trợ điều khiển Task Manager/Admin khi cài `scripts/install-service.ps1`, và hiện cảnh báo cho Client khi Host đang có bảng UAC.

## Cài đặt nhanh

1. Giải nén `fastdesk-alpha-pack.zip` (giữ nguyên các file trong cùng thư mục).
2. Cài **Visual C++ Redistributable (x64)** nếu máy báo thiếu DLL.
3. *(Tùy chọn cho Host)* Cài **ViGEmBus** nếu dùng tay cầm; chạy `.\scripts\install-service.ps1` (quyền Admin) nếu cần bấm cửa sổ Admin.

## Lưu ý

- Bản Alpha chưa test rộng, có thể còn lỗi vặt tùy mạng và cấu hình máy.
- Khi Host hiện hộp thoại **UAC**, người ngồi ở máy Host cần bấm xác nhận trực tiếp.
- Gửi lỗi / góp ý theo mẫu trong `FEEDBACK_TEMPLATE.md`.
