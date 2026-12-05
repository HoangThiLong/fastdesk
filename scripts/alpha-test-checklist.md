# FastDesk v0.1.0-alpha.2 — Checklist Kiểm Thử Diện Rộng

Dùng checklist này khi test **2 máy thực tế** (cùng LAN và khác mạng Internet) sau các bản vá Task 12 & Task 13.

---

## 1. Kết nối, Signaling & Trust Store (WebRTC / LAN / Trusted Devices)
- [ ] Chạy `fastdesk-host.exe` và `fastdesk-client.exe` không báo thiếu DLL (`VCRUNTIME140.dll`).
- [ ] Kết nối lần đầu bằng `Room ID + Mã 6 số`: nhập sai mã 5 lần bị khóa đúng thông báo; sau 120s mã 6 số hết hạn nhưng thiết bị đã tin cậy dùng `auth_token` vẫn vào được.
- [ ] Probe trạng thái Online của thiết bị tin cậy (`role=probe`) KHÔNG làm văng Client khác đang ghép cặp/kết nối.
- [ ] Nếu phòng bị khóa (403), Host chuyển trạng thái chờ nhẹ nhàng (không nhấp nháy spam lỗi mỗi 2 giây).
- [ ] Test **migrate Trust Store** từ bản `v0.1.0-alpha` cũ (nếu có) và thử lưu > 10 thiết bị tin cậy: lưu/tải bình thường, không lỗi giới hạn 2560B của Credential Manager.

## 2. Điều khiển Chuột, Bàn phím & Keymap mở rộng
- [ ] Bật **"Cho phép điều khiển"** trên Host + **"Bật điều khiển"** trên Client.
- [ ] Đổi màn hình Host sang độ phân giải khác 1280×720 (vd 1920×1080 hoặc 1366×768): click chuột đúng vị trí theo kích thước video thực tế (cả khi có viền đen letterbox).
- [ ] Thử đầy đủ phím mới bổ sung: `LWin`/`RWin`, `CapsLock`, `NumLock`, `PrintScreen`, phím `Numpad`, các ký tự Shift (`!@#$%...`) và tổ hợp `Ctrl + A / C / V / Z`.
- [ ] Giữ chuột **kéo thả cửa sổ** > 2 giây rồi thả ra: không bị tự buông giữa chừng và không kẹt sau khi nhả.
- [ ] Nhấn giữ phím/chuột rồi **Alt+Tab / click ra ngoài cửa sổ StreamView**, hoặc bấm tắt **"Điều khiển"** / **Ngắt kết nối**: toàn bộ `held_keys` và nút chuột trên Host được nhả sạch.

## 3. Hỗ trợ Gamepad (Xbox / PS / ViGEm)
- [ ] Cài **ViGEmBus** trên máy Host; cắm tay cầm (Xbox hoặc DualShock/DualSense) trên máy Client.
- [ ] Kiểm tra thanh dưới hiển thị badge Gamepad; vào `joy.cpl` trên Host kiểm tra analog L/R và các nút phản hồi đủ, rút tay cầm giữa phiên không kẹt nút.

## 4. Chuyển File hai chiều (WebRTC & LAN UDP)
- [ ] Client gửi file nhỏ (~1 MB) và file lớn (> 50 MB) qua **cả WebRTC và LAN UDP (`IP:Port`)**: bên nhận hiện hộp thoại xác nhận **`[Chấp nhận]` / `[Từ chối]`**, chưa bấm Chấp nhận thì chưa tạo file `.part`.
- [ ] Thử gửi file > **512 MiB**: bị từ chối rõ ràng với thông báo vượt hạn mức.
- [ ] Vừa truyền file lớn vừa di chuột/giữ kết nối > 10 giây: thanh tiến độ chạy mượt, không block heartbeat gây rớt kết nối, nút **Hủy** dọn sạch `.part`, file nhận khớp SHA-256.

## 5. Wake-on-LAN & Nhận diện NIC đa ngôn ngữ
- [ ] Bật Wake-on-LAN trong BIOS/UEFI + Device Manager NIC của máy Host (cùng mạng LAN).
- [ ] Kiểm tra trên Windows giao diện ngôn ngữ khác tiếng Anh (vd: Tiếng Việt / Nhật / ...): Host vẫn nhận đúng địa chỉ MAC vật lý và card mạng chính qua `GetAdaptersAddresses` (bỏ qua adapter ảo Hyper-V/WSL/VMware).
- [ ] Đưa Host vào `Sleep`, Client nhấn **"Đánh thức"** → máy Host tỉnh lại và kết nối lại được.

## 6. Privacy Mode (Bật/tắt nhiều lần)
- [ ] Bật checkbox **"Ẩn màn hình cục bộ"**, tắt đi bằng checkbox hoặc **`Ctrl + Alt + P`**, rồi **bật lại lần 2 và lần 3**: màn hình Host vẫn tối đen hoàn toàn ở mọi lần bật, Client vẫn xem/điều khiển bình thường.
- [ ] Khi Client ngắt kết nối hoặc bấm **Dừng Host**, màn hình cục bộ phục hồi bình thường.

## 7. DXGI Recovery, Cửa sổ Admin / UAC & Named Pipe
- [ ] Khi đang stream, thử thay đổi độ phân giải màn hình Host hoặc kích hoạt hộp thoại **UAC**: kết thúc UAC / đổi xong độ phân giải thì hình ảnh phục hồi bình thường (không đứng hình vĩnh viễn).
- [ ] Mở PowerShell quyền Administrator trên Host, chạy `.\scripts\install-service.ps1`: điều khiển được Task Manager / PowerShell Admin; khi Host đang mở UAC, Client hiện banner cảnh báo vàng.
- [ ] Trong khi đang stream có sử dụng elevated input pipe, bấm **Làm mới trạng thái Service** trên `HostView`: phản hồi tức thì, không bị timeout.
- [ ] Chạy `.\scripts\uninstall-service.ps1` (quyền Admin) để kiểm tra gỡ service sạch sẽ.

## 8. Đóng phiên mượt & Độ ổn định UI
- [ ] Bấm **Ngắt kết nối** (Client) và **Dừng Host** / khởi động lại phiên liên tiếp: giao diện phản hồi ngay lập tức, không bị khựng/Not Responding.
