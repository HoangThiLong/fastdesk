# FastDesk v0.1.0-alpha — Checklist Kiểm Thử Diện Rộng

Dùng checklist này khi test **2 máy thực tế** (cùng LAN và khác mạng Internet) trước khi chuyển sang giai đoạn Beta.

---

## 1. Kết nối & Hình ảnh (WebRTC / LAN / Trusted Devices)
- [ ] Chạy `fastdesk-host.exe` và `fastdesk-client.exe` không báo thiếu DLL (`VCRUNTIME140.dll`).
- [ ] Kết nối lần đầu bằng `Room ID + Mã 6 số`: nhập sai mã 5 lần bị khóa đúng thông báo; nhập đúng mã vào được `StreamView`.
- [ ] Hiển thị hình ảnh 720p30 rõ, kiểm tra thanh thông số dưới: `Route (Direct P2P / Relay)`, `FPS`, `Bitrate`, `RTT`, `Dropped`, `RAM`.
- [ ] Host nhấn **"Tin cậy"** → Client thấy Host trong mục **Thiết bị đã tin cậy** với chấm xanh `Online`.
- [ ] Ngắt kết nối rồi kết nối lại **1 chạm** bằng nút **Kết nối** không cần mã 6 số.
- [ ] Host nhấn **Xóa tin cậy** (hoặc Client nhấn **Xóa tin cậy**) → lần sau phải nhập lại mã 6 số.

## 2. Điều khiển Chuột & Bàn phím
- [ ] Bật **"Cho phép điều khiển"** trên Host + **"Bật điều khiển"** trên Client.
- [ ] Di chuột mượt, click trái / phải / giữa, cuộn trang web đúng vị trí (cả khi cửa sổ Client phóng to hoặc cửa sổ tỷ lệ khác 16:9 có viền đen letterbox).
- [ ] Giữ chuột **kéo thả cửa sổ** > 2 giây rồi thả ra: cửa sổ KHÔNG bị tự buông giữa chừng và KHÔNG bị kẹt giữ chuột sau khi nhả.
- [ ] Alt+Tab / click ra ngoài cửa sổ Client khi đang giữ chuột (`PointerEventKind.cancel`): chuột trên Host tự nhả, không kẹt.
- [ ] Tắt điều khiển hoặc nhấn **Ngắt kết nối**: toàn bộ phím/nút đang giữ trên Host được giải phóng sạch.

## 3. Hỗ trợ Gamepad (Xbox / PS / ViGEm)
- [ ] Cài **ViGEmBus** trên máy Host; cắm tay cầm (Xbox hoặc DualShock/DualSense) trên máy Client.
- [ ] Kiểm tra thanh dưới `ClientView` hiển thị `Gamepad: Đã kết nối (...)`; vào `StreamView` vẫn hiện badge Gamepad.
- [ ] Thử trên Host (`joy.cpl` hoặc website gamepad tester): di chuyển analog stick L/R mượt, nhấn các nút A/B/X/Y, LB/RB, LT/RT, D-Pad phản hồi đầy đủ, không dính nút.
- [ ] Rút tay cầm trên Client giữa phiên → controller ảo trên Host tự ngắt sạch.

## 4. Chuyển File hai chiều
- [ ] Client nhấn **"Gửi file"** trong `StreamView`, chọn file nhỏ (~1 MB) và file lớn (> 50 MB).
- [ ] Progress bar hiển thị % tiến độ tăng đều, nút **Hủy** hoạt động sạch sẽ (không để lại file `.part`).
- [ ] Kiểm tra file lưu trong thư mục nhận trên Host (`Downloads\FastDesk` hoặc thư mục chỉ định) mở được và đúng hash **SHA-256**.
- [ ] Thử chiều ngược lại: Host nhấn **"Gửi file"** gửi về Client và kiểm tra trong `Downloads\FastDesk` phía Client.
- [ ] Vừa truyền file lớn vừa di chuột: chuột không bị giật/khựng nhờ kênh `file-transfer` tách riêng.

## 5. Wake-on-LAN (WoL)
- [ ] Bật Wake-on-LAN trong BIOS/UEFI + Device Manager NIC của máy Host (cùng mạng LAN).
- [ ] Kiểm tra trong **Thiết bị đã tin cậy** của Client đã hiển thị địa chỉ `MAC` của Host.
- [ ] Đưa máy Host vào chế độ `Sleep`. Client nhấn **"Đánh thức"**, xác nhận Host bật lại và lên `Online` khi bấm **Làm mới**.

## 6. Privacy Mode (Ẩn màn hình cục bộ)
- [ ] Khi đang có phiên kết nối, Host bật checkbox **"Ẩn màn hình cục bộ"**.
- [ ] Màn hình vật lý trên Host tối đen hoàn toàn, trong khi phía Client vẫn nhìn rõ toàn bộ màn hình Host và thao tác bình thường (`WDA_EXCLUDEFROMCAPTURE`).
- [ ] Thử bấm tổ hợp phím khẩn cấp **`Ctrl + Alt + P`** trên bàn phím máy Host: màn hình Host sáng lại ngay lập tức và checkbox tự tắt.
- [ ] Khi Client ngắt kết nối hoặc bấm **Dừng Host**, màn hình cục bộ tự phục hồi sáng trở lại.

## 7. Cửa sổ quyền Admin & UAC (Windows Service)
- [ ] Mở PowerShell quyền Administrator trên Host, chạy `.\scripts\install-service.ps1`: service báo `Running` và `HostView` hiển thị trạng thái **Service: Đang chạy (SYSTEM...)**.
- [ ] Mở **Task Manager** hoặc **PowerShell (Run as Administrator)** trên Host; phía Client click/gõ phím vào cửa sổ Admin bình thường (không bị UIPI chặn).
- [ ] Kích hoạt một hộp thoại **UAC prompt** (Secure Desktop) trên Host: Client hiển thị banner vàng *"⚠ Host đang có UAC prompt, cần xác nhận trên máy Host"*.
- [ ] Bấm Yes/No trên máy Host để đóng UAC: banner cảnh báo trên Client tự biến mất và điều khiển hoạt động lại bình thường.
- [ ] Chạy `.\scripts\uninstall-service.ps1` với quyền Administrator: gỡ sạch `FastDeskService` không lỗi.
