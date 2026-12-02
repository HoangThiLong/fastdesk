# Nghiên cứu tham khảo StarDesk & Đề xuất Backlog cho FastDesk

- **Ngày thực hiện nghiên cứu:** 2026-12-02
- **Phạm vi tuân thủ:** Chỉ đọc tài liệu công khai của StarDesk và đối chiếu mã nguồn hiện tại của FastDesk. Chưa thực hiện quan sát runtime StarDesk (Phần B đang chờ người dùng xác nhận phương án REA). Không tháo rời/giải mã nhị phân, không hook Frida, không MITM/giải mã lưu lượng, không sao chép mã hay tài nguyên độc quyền.
- **Quy ước phân loại thông tin:**
  - **[Tuyên bố công khai]**: Thông tin đọc trực tiếp từ website, Help Center, blog, trang điều khoản hoặc listing cửa hàng ứng dụng chính thức của StarDesk (ghi rõ URL và ngày đọc).
  - **[Tuyên bố công khai — qua tổng hợp tìm kiếm]**: Thông tin từ thảo luận/AMA công khai trên Reddit mà endpoint JSON trả về `HTTP 403` khi tải trực tiếp, được ghi nhận thông qua kết quả tìm kiếm web ngày 2026-12-02.
  - **[Quan sát được]**: Chưa có dữ liệu (Phần B chưa chạy).
  - **[Suy đoán]**: Phân tích kỹ thuật/kiến trúc suy luận từ tài liệu công khai và kinh nghiệm nền tảng Windows/WebRTC.

---

## A. Tổng hợp tuyên bố công khai của StarDesk

### 1. Tổng quan sản phẩm & Nền tảng
- **[Tuyên bố công khai]** StarDesk do **GearUP Portal Pte. Ltd.** (Singapore, UEN `202237112N`) phát triển, định vị là ứng dụng điều khiển máy tính từ xa độ trễ thấp cho cả công việc, AI terminal (như điều khiển phiên Claude Code từ xa) và chơi game.
  - Nguồn: `https://www.stardesk.net/` (đọc 2026-12-02), `https://www.stardesk.net/license/user-agreement` (đọc 2026-12-02), `https://www.stardesk.net/blog/claude-code-remote-alternative.html` (đọc 2026-12-02).
- **[Tuyên bố công khai]** Mô hình Host/Client hiện hỗ trợ:
  - **Host (máy bị điều khiển):** Windows (Windows 8 trở lên; riêng Windows 7 chỉ làm Host, không làm Client) và macOS (10.14 trở lên). Android/iOS hiện chưa làm được Host. Linux/SteamOS và Mobile Host nằm trên roadmap sắp tới.
  - **Client (máy điều khiển):** Windows, macOS, iOS/iPadOS, Android (Android TV trên roadmap).
  - Nguồn: `https://www.stardesk.net/help/step-1.html` (đọc 2026-12-02), `https://www.stardesk.net/help/stardesk-windows-installation-fial.html` (đọc 2026-12-02), `https://www.stardesk.net/help/stardesk-mac-installation-error.html` (đọc 2026-12-02), `https://www.stardesk.net/blog/stardesk-free-vs-pro-plan.html` (đọc 2026-12-02), `https://www.stardesk.net/pricing/` (đọc 2026-12-02).

### 2. Kiến trúc kết nối (P2P / Relay / IPv6)
- **[Tuyên bố công khai]** **P2P-first + Relay fallback:** Bảng tính năng so sánh Free vs PRO công bố hỗ trợ **P2P Direct Connection** (cả Free và PRO), **Relay Server Encrypted Forwarding (P2P Fallback)** (Free bị giới hạn *Limited*, PRO *Unlimited* + *Secure Relay (Beta)* cho mạng hạn chế), và **IPv6 Support** (cả Free và PRO). Không yêu cầu VPN hay port forwarding thủ công.
  - Nguồn: `https://www.stardesk.net/` (đọc 2026-12-02), `https://www.stardesk.net/pricing/` (đọc 2026-12-02), `https://www.stardesk.net/blog/stardesk-free-vs-pro-plan.html` (đọc 2026-12-02).
- **[Tuyên bố công khai]** Trang Gaming tuyên bố hạ tầng có **300+ relay nodes** toàn cầu để tăng tốc/chuyển tiếp khi kết nối chéo vùng hoặc không đi thẳng được.
  - Nguồn: `https://www.stardesk.net/games/` (đọc 2026-12-02).
- **[Tuyên bố công khai — qua tổng hợp tìm kiếm]** Trong các AMA của nhóm phát triển trên Reddit (`r/cloudygamer`, `r/StarDesk`), StarDesk nêu sử dụng **lõi WebRTC**, ưu tiên kết nối trực tiếp P2P và chỉ rơi về relay được mã hóa đầu cuối khi NAT/firewall chặn. *(Lưu ý: `reddit.com` trả về `HTTP 403 Blocked` khi tải trực tiếp bằng script nghiên cứu ngày 2026-12-02, thông tin lấy qua công cụ tìm kiếm web).*
  - Nguồn: `https://www.reddit.com/r/StarDesk/` và kết quả tìm kiếm Reddit AMA `r/cloudygamer` (đọc 2026-12-02).

### 3. Mã hóa & Bảo mật
- **[Tuyên bố công khai]** Trang `https://www.stardesk.net/pricing/` (bảng *Data Security and Encryption*) khẳng định cả gói **Free** và **PRO** đều có đầy đủ:
  - End-to-End Encryption (E2EE)
  - Media Content Encryption (Video / Audio / Input) & Media Encryption Algorithm
  - Clipboard & File Transfer Encryption
  - Signalling Encryption
  - Key Exchange Protocol, Perfect Forward Secrecy (PFS), Ephemeral Keys
  - Keys Stored on Local Device Only (không lưu khóa giải mã trên server)
  - Certificate Pinning
  - Replay Protection & Mutual Authentication
  - Nguồn: `https://www.stardesk.net/pricing/` (đọc 2026-12-02), `https://apps.apple.com/us/app/stardesk-remote-desktop/id6751540294` (đọc 2026-12-02).
- **[Tuyên bố công khai — qua tổng hợp tìm kiếm]** Theo tóm tắt AMA trên Reddit (`r/cloudygamer` / `r/StarDesk`) và bài giới thiệu đối tác phần mềm, luồng signaling chạy qua **WSS (TLS)**, media/input chạy qua **DTLS-SRTP** với trao đổi khóa **ECDHE** tạo khóa phiên tạm thời (PFS) hủy ngay khi kết thúc phiên; clipboard/file transfer được bọc qua kênh mã hóa DTLS.
  - Nguồn: Kết quả tìm kiếm web cho AMA `r/cloudygamer` / `r/StarDesk` (đọc 2026-12-02).
- **[Tuyên bố công khai]** Chính sách quyền riêng tư cho biết khi người dùng gửi feedback trong app, StarDesk thu thập model thiết bị, phiên bản OS, định danh thiết bị hiện tại và 2 thiết bị vừa điều khiển gần nhất cùng app log gần đây; đăng nhập hỗ trợ Email, Google, Apple.
  - Nguồn: `https://www.stardesk.net/license/privacy-policy` (đọc 2026-12-02).

### 4. Ghép cặp & Xác thực
- **[Tuyên bố công khai]** StarDesk tách rõ **2 luồng kết nối** ngay trong luồng sử dụng:
  1. **Remote Access (máy cá nhân):** Đăng nhập cùng một tài khoản (Google, Apple hoặc Email) trên cả Host và Client. Host tự xuất hiện trong danh sách **My Devices > Online** trên Client để nhấn kết nối ngay (`Open Desktop` trên mobile hoặc `Connect Desktop` trên PC), không cần nhập mã mỗi lần. Có công tắc cho phép/chặn thiết bị cùng tài khoản điều khiển (`Settings -> Security -> Allow devices under the same account to control this device`).
  2. **Remote Support (hỗ trợ người khác tạm thời):** Hai máy có thể dùng tài khoản khác nhau. Trên Host bật `Remote Support > Start Session` (`Allow Remote Support`), hệ thống hiển thị **Device ID** và **Verification Code** để đọc/gửi cho bên Client nhập vào mục `Remote Assistance` / `Remote Support`.
  - Nguồn: `https://www.stardesk.net/help/step-2.html` (đọc 2026-12-02), `https://www.stardesk.net/help/step-3.html` (đọc 2026-12-02), `https://www.stardesk.net/blog/headless-mac-ipad-remote-access-guide.html` (đọc 2026-12-02).

### 5. Tính năng chính (Streaming, Privacy, Input, Tiện ích)
- **[Tuyên bố công khai]** **Chất lượng hình ảnh & Màn hình:**
  - Free: tối đa `1080p 30 FPS`, bitrate tối đa `8 Mbps`.
  - PRO: tối đa `4K 144 FPS`, bitrate tùy chỉnh lên tới `500 Mbps` (tùy phần cứng GPU/mạng), hỗ trợ **HDR** và **True Color (4:4:4)** cho thiết kế/chữ sắc nét.
  - Quản lý màn hình: chuyển nhanh đa màn hình bằng phím tắt (`Ctrl + Alt + ← / →` trên Windows, `Control + Command + B / N` trên macOS) hoặc kéo tab cửa sổ để xem nhiều màn hình cùng lúc; **Virtual Screen** (chạy Host headless không cần màn hình vật lý) và **Universal Screen** (khớp độ phân giải theo thiết bị Client để bỏ viền đen); Adaptive Anti-Occlusion (tránh tai thỏ/nốt ruồi trên mobile), Mini Window Mode.
  - Nguồn: `https://www.stardesk.net/pricing/` (đọc 2026-12-02), `https://www.stardesk.net/blog/stardesk-free-vs-pro-plan.html` (đọc 2026-12-02), `https://www.stardesk.net/help/stardesk-true-color.html` (đọc 2026-12-02), `https://www.stardesk.net/help/switch-multiple-displays.html` (đọc 2026-12-02), `https://www.stardesk.net/help/black-borders-fix.html` (đọc 2026-12-02).
- **[Tuyên bố công khai]** **Ẩn màn hình Host (Host Privacy Mode):**
  - Gồm các mức bảo vệ: `Black Overlay` (che màn hình Host bằng lớp phủ đen), `Customize Overlay` (thay bằng hình nền trạng thái như *Privacy Screen Is On*, *Deep Work Mode*, *Compiling Code*...), `Turn Off Display` (tắt hẳn tín hiệu ra màn hình vật lý trên Host và chuyển desktop sang virtual screen — hiện có trên mobile control & gói PRO), `Mute Host Device` (tắt tiếng loa trên Host để không làm phiền người xung quanh), và `Auto Lock Screen After Session Ends` (tự khóa màn hình Host khi ngắt kết nối).
  - Nguồn: `https://www.stardesk.net/help/host-privacy-mode.html` (đọc 2026-12-02), `https://www.stardesk.net/blog/stardesk-privacy-mode-guide.html` (đọc 2026-12-02), `https://www.stardesk.net/pricing/` (đọc 2026-12-02).
- **[Tuyên bố công khai]** **Wake-on-LAN (WOL):**
  - Bao gồm sẵn nút bật nguồn từ xa (`Remote Boot (WOL)`) trong cả gói Free và PRO để đánh thức PC đang ngủ/tắt (với điều kiện BIOS/card mạng Host đã bật WoL).
  - Nguồn: `https://www.stardesk.net/pricing/` (đọc 2026-12-02), `https://www.stardesk.net/blog/stardesk-free-vs-pro-plan.html` (đọc 2026-12-02).
- **[Tuyên bố công khai]** **Gamepad, Key Mapping & Chế độ chuột:**
  - **Gamepad:** Plug-and-play tối đa **4 tay cầm** cùng lúc trên Windows (gán theo thứ tự nhấn nút), hỗ trợ **rung (rumble)** (có chế độ giả lập rung điện thoại nếu tay cầm không có rung), hỗ trợ Xbox / PS4 / PS5 / Switch Pro / Joy-Con tùy nền tảng client; tay cầm bên thứ ba (Flydigi, Gamesir, Betop...) cần chuyển sang mode Xbox. *Chưa hỗ trợ* Gyroscope và Touchpad trên tay cầm.
  - **Key Mapping (mobile):** 200+ bộ phím mẫu cho game + cho phép tạo layout tùy biến (PRO) + Macro key hỗ trợ `Click` (~100 ms), `Press`, `Release`.
  - **Chuột PC-to-PC:** 3 chế độ trong *Control Center > Peripherals > Mouse*: `Auto-Switch`, `Use the Host Mouse` (trỏ chuột chính xác cho văn phòng/tránh double cursor), và `Use the Client Mouse` (gửi chuyển động tương đối cho game FPS/TPS, CAD, phần mềm 3D). Hỗ trợ thêm bảng vẽ cảm ứng lực (Drawing Tablet) và Touch/Cursor mode trên mobile.
  - Nguồn: `https://www.stardesk.net/blog/stardesk-game-controllers-setup.html` (đọc 2026-12-02), `https://www.stardesk.net/blog/stardesk-key-mapping.html` (đọc 2026-12-02), `https://www.stardesk.net/help/key-mapping-edit.html` (đọc 2026-12-02), `https://www.stardesk.net/games/` (đọc 2026-12-02), `https://www.stardesk.net/help/pc-mouse-mode.html` (đọc 2026-12-02).
- **[Tuyên bố công khai]** **Chuyển file, Clipboard & Remote Terminal:**
  - Drag & drop giữa 2 máy desktop, hoặc dùng **File Transfer Panel** (hàng đợi, pause/resume, tối ưu cho file GB trên mạng chập chờn — tính năng thuộc gói PRO), đồng bộ clipboard (text/ảnh nhỏ), và **Remote Terminal & CLI** (miễn phí).
  - Nguồn: `https://www.stardesk.net/blog/transfer-files-via-stardesk.html` (đọc 2026-12-02), `https://www.stardesk.net/blog/stardesk-free-vs-pro-plan.html` (đọc 2026-12-02).

### 6. Yêu cầu quyền hệ thống / Admin & Cài đặt
- **[Tuyên bố công khai]** Hướng dẫn chính thức nêu:
  - **Windows:** Cho phép StarDesk qua Windows Firewall ở lần chạy đầu; nếu kéo thả file vào thư mục cần quyền Admin trên Windows, hướng dẫn khuyên thả vào thư mục user ghi được (như `Downloads`) rồi tự di chuyển.
  - **macOS:** Bắt buộc cấp `Screen & System Audio Recording` và `Accessibility` trong System Settings.
  - **iOS/Android:** Cấp quyền `Local Network`, `Bluetooth/controller`; trên Android sử dụng `AccessibilityService API` để bắt sự kiện bàn phím vật lý/Bluetooth mượt mà không bị hệ thống chặn.
  - Nguồn: `https://www.stardesk.net/blog/how-to-use-stardesk.html` (đọc 2026-12-02), `https://www.stardesk.net/blog/headless-mac-ipad-remote-access-guide.html` (đọc 2026-12-02), `https://www.stardesk.net/blog/transfer-files-via-stardesk.html` (đọc 2026-12-02), `https://play.google.com/store/apps/details?id=com.stardesk&hl=en` (đọc 2026-12-02).
- **[Tuyên bố công khai — qua tổng hợp tìm kiếm]** Trên Microsoft Store listing (lưu ý đường dẫn `https://apps.microsoft.com/detail/stardesk/9nvd35p5z68q` trả về `HTTP 410 Gone` khi kiểm tra trực tiếp ngày 2026-12-02, thông tin thấy qua chỉ mục tìm kiếm) ghi nhận app Windows yêu cầu chạy dưới tài khoản có quyền Administrator để xử lý capture màn hình/UAC đặc quyền.
- **[Suy đoán]** Trên Windows, để tương tác được với hộp thoại UAC (Secure Desktop) hoặc cửa sổ của ứng dụng chạy quyền Administrator (UIPI isolation), Host cần chạy dưới dạng Windows Service (`SYSTEM`) hoặc có binary ký số đặt `uiAccess="true"` trong `Program Files`.

### 7. Hạn chế & Vấn đề người dùng gặp phải (từ tài liệu công khai)
- **[Tuyên bố công khai]** StarDesk tự liệt kê nhiều hạn chế hiện hữu trong Help Center & Blog:
  1. **Anti-cheat chặn `Host Mouse`:** Một số game khóa/đóng băng trỏ chuột ở `Host Mouse` như *VALORANT*, *League of Legends*, *Teamfight Tactics* (Riot Vanguard) và *HELLDIVERS 2* (nProtect GameGuard), phải chuyển sang `Client Mouse` nhưng không đảm bảo 100% mọi phiên bản anti-cheat (`https://www.stardesk.net/help/pc-mouse-mode.html`, đọc 2026-12-02).
  2. **Camera 3D bị quay loạn hoặc không xoay ở `Host Mouse`:** Các game dùng Raw Input / relative mouse (*GTA V*, *DOOM 2016*, *God of War*, *Deep Rock Galactic*, *FiveM*, phần mềm CAD/3D) bắt buộc chuyển sang `Client Mouse` (`https://www.stardesk.net/help/pc-mouse-mode.html`, đọc 2026-12-02).
  3. **Bật `Mute Host Device` làm mất luôn tiếng Client:** Do *virtual audio card* vẫn đang trong quá trình phát triển, nếu Host bị mute hệ thống hoặc chưa cắm loa/tai nghe giả, Client cũng không có tiếng (`https://www.stardesk.net/help/host-sound-output-fix.html`, `https://www.stardesk.net/blog/stardesk-privacy-mode-guide.html`, đọc 2026-12-02).
  4. **Privacy Mode làm đen luôn màn hình Client** trên một số bản build Windows 10 cũ (`https://www.stardesk.net/blog/stardesk-privacy-mode-guide.html`, đọc 2026-12-02).
  5. **Đóng băng màn hình khi dùng chung RDP hoặc gập nắp laptop:** Nếu Windows RDP chạy thu nhỏ hoặc màn hình Host tắt/gập nắp đột ngột, stream có thể bị đứng hình (`https://www.stardesk.net/help/screen-forzen-fix.html`, đọc 2026-12-02).
  6. **Tải GPU tăng cao** nếu Host Windows bật `Hardware-accelerated GPU scheduling` (`https://www.stardesk.net/help/high-gpu-usage-fix.html`, đọc 2026-12-02).
  7. **`True Color 4:4:4` hạn chế nền tảng:** Chưa có trên Android và một số macOS cũ; dễ lỗi khi GPU Host tải nặng (`https://www.stardesk.net/help/true-color-missing.html`, `https://www.stardesk.net/help/stardesk-true-color.html`, đọc 2026-12-02).
  8. **Lỗi đen màn hình khi bật `Follow current display` (`Universal Screen`)** nếu độ phân giải Host không khớp Client (`https://www.stardesk.net/help/black-borders-fix.html`, đọc 2026-12-02).
  9. **Thành phần Terminal mới đôi khi báo `"Terminal Component Temporarily Unavailable"`** tùy môi trường OS (`https://www.stardesk.net/help/terminal-notice.html`, đọc 2026-12-02), và **lỗi Google Login trên Android** liên quan Google Play Services (`https://www.stardesk.net/blog/android-google-login-faq-stardesk.html`, đọc 2026-12-02).
  10. **Chưa hỗ trợ:** Gyroscope/Touchpad tay cầm, Linux Host, Mobile-to-Mobile Host (`https://www.stardesk.net/blog/stardesk-game-controllers-setup.html`, `https://www.stardesk.net/blog/stardesk-free-vs-pro-plan.html`, đọc 2026-12-02).
- **[Tuyên bố công khai — qua tổng hợp tìm kiếm]** Phản hồi cộng đồng trên `r/StarDesk` / `r/cloudygamer` (đọc 2026-12-02) nêu thêm: phần mềm đóng mã nguồn (proprietary), đôi lúc gặp spike độ trễ bất ngờ dù mạng dây, cần khóa phân quyền chuột/phím ở `Viewer Mode`, và lệch refresh rate (144Hz vs 60Hz) khi dùng virtual screen headless.
- **[Tuyên bố công khai]** Điều khoản sử dụng (`https://www.stardesk.net/license/user-agreement`, mục `5`, đọc 2026-12-02) nghiêm cấm hành vi *reverse engineer, disassemble, decompile* hoặc vượt qua các biện pháp kỹ thuật của dịch vụ/phần mềm.

---

## B. Kế hoạch quan sát phiên chạy thực tế với REA (Chờ xác nhận)

> **Trạng thái:** **CHƯA THỰC HIỆN.** Theo đúng yêu cầu, phần này tóm tắt cách dùng REA an toàn trên Windows và những dữ liệu metadata sẽ ghi nhận, **đang chờ bạn xác nhận** trước khi chạy phiên StarDesk giữa hai máy của bạn.

### 1. Giới hạn kỹ thuật của REA trên Windows & Phương án hợp lệ
- Các tool runtime desktop/process của REA (`observe_native_ui`, `capture_native_ui_scenario`, `capture_process_scenario`) hiện chỉ chạy thu thập mới trên macOS/Linux; các tool debugger/Frida (`start_frida_session`, `start_gdb_session`) **tuyệt đối không dùng** vì trái phạm vi.
- Do đó, trên Windows ta dùng kết hợp:
  1. **Quan sát giao diện & thông số hiển thị từ bên ngoài** (do chính bạn vận hành trên 2 máy của bạn: số bước thao tác, FPS/bitrate/ping hiển thị trong HUD của StarDesk, độ trễ cảm nhận).
  2. **REA `inspect_pcap_capture`** (kèm `inspect_packet_capture` ở mức filter header/DNS/STUN nếu có Wireshark 4.x `tshark`/`capinfos`): phân tích hậu kiểm file `.pcapng` ghi lại trong quá trình bạn kết nối 2 máy (dùng `PktMon.exe` tích hợp sẵn trên Windows `C:\WINDOWS\system32\PktMon.exe` hoặc Wireshark). REA chỉ đọc **metadata gói tin** (DNS query, SNI TLS handshake, cổng UDP/TCP, IPv4 vs IPv6, gói STUN/TURN binding), **không MITM, không giải mã TLS/DTLS/SRTP**.
  - *Lưu ý hiện trạng máy:* Kiểm tra ngày 2026-12-02 cho thấy máy đã có `C:\WINDOWS\system32\PktMon.exe`, chưa có `tshark`/`capinfos` trên `PATH` (cần cài Wireshark 4.x nếu muốn chạy trực tiếp tool `inspect_pcap_capture` của REA, hoặc chuyển đổi `.etl` sang `.pcapng` rồi đọc bằng công cụ Wireshark/tshark).

### 2. Danh mục những gì sẽ ghi nhận trong Phần B
1. **Luồng UI & cài đặt:** Các bước ghép cặp (cùng tài khoản vs mã hỗ trợ), giao diện danh sách thiết bị, thao tác chuyển chất lượng (1080p30 / 4K / bitrate), và bật/tắt Privacy Mode.
2. **Metadata kết nối:**
   - Giao thức vận chuyển media chính (UDP hay TCP), phiên bản IP (IPv4 hay IPv6).
   - Đường truyền thực tế (Direct P2P hay qua Relay), thời gian từ lúc bấm Connect đến lúc thấy khung hình đầu tiên.
   - Tên miền/loại máy chủ liên lạc (Signaling WSS, STUN, TURN/Relay) rút ra từ DNS/SNI — **tuyệt đối không ghi IP công cộng thật, credential, token hay payload**.
3. **Chất lượng cảm nhận:** FPS, bitrate, độ trễ hiển thị trong HUD (nếu có), độ mượt thao tác chuột/phím và hành vi phục hồi khi giới hạn băng thông/chuyển mạng.

---

## C. Bảng so sánh StarDesk công khai vs FastDesk hiện tại

*(Trạng thái FastDesk kiểm chứng trực tiếp từ mã nguồn repo ngày 2026-12-02: `README.md`, `Cargo.toml`, `apps/host/src/main.rs`, `apps/client/src/main.rs`, `crates/fastdesk-*`, `ui/slint/*`.)*

| Chủ đề | StarDesk công khai | FastDesk hiện tại | Khoảng cách | Mức ưu tiên | Độ khó |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **Video & Codec** | Free: 1080p30 (8 Mbps); PRO: 4K144 (500 Mbps), HDR, 4:4:4 True Color | DXGI + D3D11 downscale -> `1280x720@30fps`, OpenH264 software (2–4 Mbps, mặc định 3 Mbps), không ABR/HDR | Thiếu HW encoder (NVENC/AMF/QSV), thiếu 1080p60/4K, thiếu ABR & 4:4:4 | **Cao** | **Trung bình – Khó** |
| **Transport & P2P / IPv6** | WebRTC-like (theo AMA) / P2P-first + 300+ relay fallback + IPv6 | `webrtc-rs` RTP H.264 + DataChannel input, Cloudflare Worker WSS signaling, Trickle ICE (`udp4` + `udp6`), lọc adapter ảo, `--nat-probe`, `--stun-only`, `--force-relay`, giữ UDP Tuần 1 fallback | Đã có nền lõi khá tốt; thiếu logic/UI ưu tiên chọn IPv6/Direct P2P rõ ràng và thiếu hạ tầng relay nhiều vùng | **Cao** | **Dễ – Vừa** |
| **Hiển thị Direct / Relay** | (Không nêu chi tiết trên landing, thường có HUD trạng thái mạng) | `IceRouteInfo` (`DirectP2P` / `Relay`, `local_type <-> remote_type`) đã tính và log ở `webrtc_peer.rs`, **chưa hiện lên Slint UI** | Chỉ thiếu nối dữ liệu sang `StreamView` UI | **Cao** | **Dễ** |
| **Ghép cặp & Danh sách thiết bị** | Tách 2 chế độ: **Remote Access** (đăng nhập cùng account, danh sách *My Devices > Online* 1 chạm) & **Remote Support** (Device ID + Code) | Tạo `DeviceIdentity::generate()` mới mỗi lần chạy; mã 6 số TTL 120s (max 5 lần sai). `KeyringTrustStore` đã viết ở `fastdesk-core` nhưng **chưa nối vào Host/Client** | Chưa có danh sách thiết bị tin cậy lưu bền vững thay nhập mã 6 số lặp lại; chưa có UI pairing WebRTC | **Cao** | **Vừa** |
| **Bảo mật & Chống MITM** | E2EE, DTLS-SRTP, ECDHE (PFS), Certificate Pinning, khóa chỉ giữ trên máy, Mutual Auth | Ed25519 ký SDP DTLS fingerprint (`sign_sdp_fingerprints`/`verify_sdp_fingerprints`), DTLS-SRTP của `webrtc-rs`, WSS signaling TLS | Thiếu xác thực/pinning chứng chỉ cho WSS signaling và thiếu luồng persist trust pubkey (`KeyringTrustStore`) | **Vừa** | **Vừa** |
| **Điều khiển chuột & Bàn phím** | 3 chế độ chuột (`Auto-Switch`, `Host Mouse`, `Client Mouse` tương đối cho game 3D/CAD), key mapping mobile, stuck-key guard | `Win32InputInjector` (`SendInput`, tắt mặc định `--enable-input`), mapping VK/scancode, stuck-key guard; chỉ gửi tọa độ tuyệt đối chuẩn hóa | Thiếu chế độ chuột tương đối (`Relative Mouse` / khóa con trỏ cho game 3D/FPS) và tự bật/tắt thông minh | **Vừa** | **Vừa** |
| **Quyền Admin & Cửa sổ UAC** | Cài/chạy với quyền Admin trên Windows (theo store listing) để thao tác màn hình đặc quyền | Chạy như app user thông thường (`fastdesk-host.exe`) | Bị Windows UIPI chặn input vào cửa sổ Admin & mất hình/input khi hiện UAC Secure Desktop | **Cao** | **Khó** |
| **Gamepad** | Tối đa 4 tay cầm trên Windows, hỗ trợ rung (rumble), Xbox/PS/Switch | Chưa có | Thiếu hoàn toàn đọc gamepad ở Client & giả lập XInput (ViGEmBus) ở Host | **Thấp – Vừa** | **Vừa** |
| **Ẩn màn hình Host (Privacy)** | `Black Overlay`, `Customize Overlay`, `Turn Off Display` (virtual screen), `Mute Host`, `Auto Lock` | Chưa có | Thiếu lớp phủ che màn hình, tắt màn hình vật lý, tắt tiếng Host và khóa màn hình khi ngắt kết nối | **Vừa** | **Vừa – Khó** |
| **Wake-on-LAN (WoL)** | Có sẵn (`Remote Boot (WOL)`) ở cả bản Free và PRO | Chưa có | Thiếu lưu MAC/broadcast address của thiết bị tin cậy và gửi Magic Packet (từ LAN peer/router/relay agent) | **Vừa** | **Dễ – Vừa** |
| **Audio, File Transfer, Clipboard, Đa màn hình** | Audio + File panel (pause/resume) + Clipboard + Multi-monitor switcher + Virtual screen | Chỉ có video 1 màn hình chính + input; chưa audio, chưa file transfer, chưa clipboard, chưa chuyển màn hình | Chưa có các tính năng tiện ích hằng ngày & làm việc | **Vừa** | **Vừa** |
| **UI/UX & Đa nền tảng** | UI hoàn chỉnh đa nền tảng (Win/Mac/iOS/Android) | Slint prototype (`ConnectView` chỉ nhận `IP:Port` LAN; `StreamView` hiện `FPS` & `RTT`) | Chưa có UI chọn mode WebRTC (Room/Code/Device List), chưa có settings/toolbar chất lượng trong phiên | **Cao** | **Vừa** |

---

## D. Đề xuất Backlog cho FastDesk (Tối đa 10 mục, xếp theo Giá trị / Độ khó)

> **Nguyên tắc thiết kế:** Mọi mục đều thiết kế độc lập cho kiến trúc Rust + Slint + `webrtc-rs` của FastDesk, tuyệt đối không sao chép mã nguồn, asset hay giao thức đóng của StarDesk.

### 1. Hiển thị trạng thái đường truyền Direct P2P / Relay + Thống kê phiên trên UI
- **Mô tả:** Đưa `IceRouteInfo` (`Direct P2P (srflx <-> srflx)` hoặc `Relay`), loại IP (`IPv4`/`IPv6`), FPS, RTT và bitrate lên thanh trạng thái của `StreamView` trong Slint (tương ứng phần còn thiếu sang Task 5).
- **Lý do:** Backend `webrtc_peer.rs` đã phân loại sẵn `IceRouteInfo`; chỉ cần bind sang UI là người dùng biết ngay kết nối có đi thẳng P2P hay đang qua Relay tốn băng thông/độ trễ.
- **Nguồn công khai:** `https://www.stardesk.net/pricing/` (mục *Connection Technology*, đọc 2026-12-02) và mã nguồn nội bộ `crates/fastdesk-network/src/ice_info.rs`.
- **Rủi ro pháp lý:** Không có (hiển thị trạng thái ICE chuẩn RFC 8445).

### 2. Hoàn thiện UI Kết nối WebRTC & Cấu hình chất lượng trong app (Task 5 alignment)
- **Mô tả:** Nâng cấp `ConnectView` / `StreamView` (Slint) để hỗ trợ cả kết nối WebRTC (Room / Pairing Code / chọn stun-only / force-relay) lẫn fallback LAN UDP, kèm tùy chọn bitrate (2–4 Mbps hoặc cao hơn sau này) và nút Request Keyframe thủ công.
- **Lý do:** Hiện người dùng phải chạy CLI flags (`--webrtc --room ... --code ...`); đây là nút thắt UX lớn nhất khiến người dùng phổ thông không tự dùng được như StarDesk.
- **Nguồn công khai:** `https://www.stardesk.net/blog/moonlight-vs-stardesk-game-streaming.html` (nhấn mạnh trải nghiệm *plug-and-play* thay cấu hình thủ công, đọc 2026-12-02).
- **Rủi ro pháp lý:** Không có (nên áp dụng skill `unslop-anything` để thiết kế UI riêng gọn gàng, không sao chép layout thương hiệu khác).

### 3. Danh sách thiết bị tin cậy (Trusted Devices) thay cho nhập mã 6 số mỗi lần
- **Mô tả:** Nối `KeyringTrustStore` (lưu Ed25519 identity bền vững + token hash trong Windows Credential Manager) vào `apps/host` và `apps/client`. Tách 2 chế độ giống mô hình phổ thông: (a) **Thiết bị của tôi** (đã pair 1 lần bằng mã 6 số -> lưu vào danh sách thiết bị, lần sau kết nối 1 chạm qua challenge-response chữ ký Ed25519 mà không cần đọc lại mã 6 số); (b) **Hỗ trợ nhanh 1 lần** (dùng mã 6 số TTL 120s không lưu lâu dài).
- **Lý do:** FastDesk đã xây xong `KeyringTrustStore` và `DeviceIdentity`, nhưng Host/Client hiện tạo key tạm mỗi lần chạy nên lần nào cũng phải đọc mã 6 số qua điện thoại.
- **Nguồn công khai:** `https://www.stardesk.net/help/step-2.html` và `https://www.stardesk.net/help/step-3.html` (phân tách *Remote Access* vs *Remote Support*, đọc 2026-12-02).
- **Rủi ro pháp lý:** Thấp — mô hình *Paired Devices vs Quick Support* là mẫu chuẩn ngành (AnyDesk, RustDesk, Parsec, StarDesk); lưu ý bảo vệ token trong OS keystore (đã có `keyring` crate) và hỗ trợ nút Revoke.

### 4. Chế độ ưu tiên IPv6 / Direct P2P thông minh & Giảm thời gian bắt tay ICE
- **Mô tả:** Trên nền `select_ice_bind_addrs()` đã hỗ trợ `udp4` + `udp6`, thêm tùy chọn ưu tiên IPv6 / Direct P2P rõ ràng: thu thập & gửi candidate `host`/`srflx` IPv6 trước hoặc song song, trì hoãn khởi tạo/gửi `relay` candidate vài trăm ms (Happy Eyeballs / ICE pacing) để tránh chọn nhầm Relay khi Direct P2P (đặc biệt qua IPv6 toàn cầu không NAT) sắp thành công.
- **Lý do:** Trải nghiệm thực tế ở Việt Nam thường gặp CGNAT IPv4 khiến `udp4` rơi vào symmetric-like NAT; IPv6 global là đường ngắn nhất đạt Direct P2P độ trễ thấp không tốn chi phí TURN.
- **Nguồn công khai:** `https://www.stardesk.net/pricing/` (hỗ trợ *P2P Direct Connection* + *IPv6 Support*, đọc 2026-12-02) và kết quả tìm kiếm AMA `r/cloudygamer` (P2P-first).
- **Rủi ro pháp lý:** Không có (tuân thủ Trickle ICE RFC 8838).

### 5. Xử lý cửa sổ quyền Admin & Màn hình UAC trên Windows
- **Mô tả:** Thiết kế kiến trúc **Windows Service (`SYSTEM`) + Host Session Worker**: Service chạy nền ở Session 0, tự khởi chạy worker ở Session hiện tại (kể cả màn hình khóa Winlogon / Secure Desktop UAC) với token nâng quyền hoặc binary ký số gắn `uiAccess="true"` trong manifest đặt trong `Program Files`, giúp DXGI/GDI fallback chụp được UAC prompt và `SendInput` bấm được nút *Yes* trên hộp thoại Admin.
- **Lý do:** Hiện `fastdesk-host.exe` chạy quyền user thường; chỉ cần mở Task Manager hoặc cửa sổ Administrator/UAC là Client bị mất điều khiển ngay (lỗ hổng lớn nhất khi dùng để quản trị máy từ xa).
- **Nguồn công khai:** Chỉ mục Microsoft Store (`9nvd35p5z68q`, đọc 2026-12-02 qua search) và hướng dẫn quyền Admin Windows trong tài liệu StarDesk (`https://www.stardesk.net/blog/transfer-files-via-stardesk.html`, đọc 2026-12-02).
- **Rủi ro pháp lý / Vận hành:** Cần **Code Signing Certificate** nếu dùng `uiAccess="true"`, và cần cảnh báo bảo mật rõ ràng (Windows SmartScreen/AV rất nhạy với service tự tiêm input; giữ nguyên triết lý opt-in `--enable-input` / xác nhận quyền rõ ràng).

### 6. Ẩn màn hình Host (Privacy Mode: Che màn hình + Tự khóa khi ngắt kết nối)
- **Mô tả:** Thêm cờ/nút **Privacy Mode** gồm 3 tầng tăng dần theo độ khả thi trên Windows: (1) Tự động khóa màn hình Host (`LockWorkStation`) khi ngắt phiên bất thường hoặc chủ động; (2) Che màn hình cục bộ bằng lớp phủ/cửa sổ fullscreen tối (kết hợp `SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)` trên Win10 2004+ để **cửa sổ che không bị chính DXGI capture lại** — cực kỳ phù hợp để giữ DXGI pipeline chạy trơn tru mà người ngồi trước màn hình Host chỉ thấy màn đen/cover!); (3) Khóa input cục bộ tạm thời hoặc mute loa Host khi phiên đang chạy.
- **Lý do:** Khi kết nối về PC ở văn phòng/phòng trọ, lộ nội dung trên màn hình vật lý là rủi ro lớn. Kỹ thuật `WDA_EXCLUDEFROMCAPTURE` giúp làm *Black Overlay* nhẹ hơn hẳn việc viết Virtual Display Driver. *(Lưu ý kiểm chứng tương thích với `DxgiCapturer` trên bản Windows thực tế khi triển khai).*
- **Nguồn công khai:** `https://www.stardesk.net/help/host-privacy-mode.html` và `https://www.stardesk.net/blog/stardesk-privacy-mode-guide.html` (đọc 2026-12-02).
- **Rủi ro pháp lý / Kỹ thuật:** Thấp nếu tự triển khai bằng Win32 API công khai (`WDA_EXCLUDEFROMCAPTURE`, `LockWorkStation`); tránh lỗi đen cả Client như StarDesk từng cảnh báo trên Win10 build cũ bằng cách kiểm tra build OS trước khi bật.

### 7. Wake-on-LAN (WoL) cho thiết bị đã tin cậy
- **Mô tả:** Lưu địa chỉ MAC (và subnet/broadcast) của các card mạng Ethernet đã bật WoL vào metadata thiết bị trong `TrustedDevice`. Hỗ trợ 2 cơ chế gửi Magic Packet (UDP port 9): (a) gửi trực tiếp trong LAN từ Client nếu cùng mạng; (b) nhờ một nút FastDesk khác đang online trong cùng LAN hoặc thiết lập Wake-on-WAN (tùy router) gửi giúp.
- **Lý do:** Người dùng không muốn bật PC 24/7 chỉ để thỉnh thoảng kết nối từ xa; đây là tính năng miễn phí được đánh giá cao ở StarDesk.
- **Nguồn công khai:** `https://www.stardesk.net/pricing/` và `https://www.stardesk.net/blog/stardesk-free-vs-pro-plan.html` (đọc 2026-12-02).
- **Rủi ro pháp lý:** Không có (giao thức Magic Packet chuẩn công khai).

### 8. Chế độ chuột tương đối (Relative / Gaming Mouse) + Chuyển động cơ bản 60fps / HW Encoder
- **Mô tả:** Nâng cấp `fastdesk-input` và `fastdesk-codec`: thêm chế độ khóa con trỏ trên Client (`CursorGrab`) gửi `delta (dx, dy)` thô (`MOUSEEVENTF_MOVE` không `ABSOLUTE`) phục vụ game 3D/FPS/CAD thay vì chỉ tọa độ tuyệt đối; đồng thời mở lộ trình encoder phần cứng (Windows Media Foundation / NVENC / AMF / QSV) hướng tới 1080p60 giảm CPU load so với OpenH264 software.
- **Lý do:** Theo chính Help Center của StarDesk, game 3D và phần mềm CAD bị xoay camera loạn nếu chỉ gửi tọa độ chuột tuyệt đối; còn OpenH264 software trên CPU là nút thắt nếu muốn vượt 720p30.
- **Nguồn công khai:** `https://www.stardesk.net/help/pc-mouse-mode.html` (đọc 2026-12-02) và `https://www.stardesk.net/pricing/` (đọc 2026-12-02).
- **Rủi ro pháp lý:** Lưu ý tương thích game anti-cheat (Riot Vanguard, GameGuard có thể chặn `SendInput` tổng hợp — cần ghi chú rõ cho người dùng giống StarDesk). Nếu dùng codec H.264/HEVC phần cứng qua Windows Media Foundation hoặc SDK vendor cần kiểm tra điều khoản bản quyền bằng sáng chế khi phân phối thương mại.

### 9. Hỗ trợ Gamepad (Tay cầm chơi game qua DataChannel + ViGEmBus)
- **Mô tả:** Client đọc trạng thái tay cầm (XInput / `gilrs` crate trên Windows/Linux/macOS), đóng gói `GamepadState` gửi qua `input-unreliable` DataChannel (~125–250 Hz), Host giả lập tay cầm Xbox 360 ảo thông qua driver mã nguồn mở **ViGEmBus** (hoặc fallback khi chưa cài driver) và phản hồi rung (rumble) ngược lại Client.
- **Lý do:** Giải quyết nhu cầu chơi game PC từ xa bằng tay cầm mà không cần cấu hình phức tạp.
- **Nguồn công khai:** `https://www.stardesk.net/blog/stardesk-game-controllers-setup.html` (đọc 2026-12-02).
- **Rủi ro pháp lý / Kỹ thuật:** ViGEmBus đã chuyển sang trạng thái lưu trữ (archived) nhưng vẫn dùng rộng rãi (Moonlight/Sunshine/Parsec); việc cài driver kernel bên thứ ba cần người dùng tự cài đặt có ký số WHQL hợp lệ, không tự đóng gói driver không rõ nguồn gốc.

### 10. Audio Streaming (WASAPI Loopback -> Opus) & Đồng bộ Clipboard / Chuyển file qua DataChannel
- **Mô tả:** Bắt âm thanh hệ thống Host qua WASAPI Loopback, mã hóa Opus gửi qua WebRTC Audio Track (kèm tùy chọn Mute loa Host an toàn bằng cách redirect hoặc giảm âm lượng endpoint đúng cách, tránh lỗi mất tiếng cả Client); thêm truyền file/clipboard mã hóa DTLS qua DataChannel reliable có chunking + giới hạn dung lượng/tốc độ để không nghẽn video.
- **Lý do:** Remote desktop làm việc hằng ngày và giải trí đều thiếu trải nghiệm trọn vẹn nếu không có âm thanh và copy-paste văn bản/file nhanh.
- **Nguồn công khai:** `https://www.stardesk.net/help/host-sound-output-fix.html`, `https://www.stardesk.net/blog/transfer-files-via-stardesk.html` (đọc 2026-12-02).
- **Rủi ro pháp lý:** Không có (Opus là codec mở miễn phí bản quyền; WASAPI là Win32 API chuẩn).

---

## E. Tổng kết nguồn tham khảo công khai đã đọc (Ngày truy cập: 2026-12-02)

1. `https://www.stardesk.net/` — Trang chủ, định vị sản phẩm, P2P-first, Privacy Screen.
2. `https://www.stardesk.net/pricing/` — Bảng so sánh Free vs PRO và mục *Data Security and Encryption*.
3. `https://www.stardesk.net/download/` — Danh sách nền tảng tải về.
4. `https://www.stardesk.net/games/` — Thông tin 300+ relay nodes và 200+ key-mapping presets.
5. `https://www.stardesk.net/help/` và các bài chi tiết:
   - `https://www.stardesk.net/help/what-is-stardesk.html`
   - `https://www.stardesk.net/help/step-1.html`
   - `https://www.stardesk.net/help/step-2.html`
   - `https://www.stardesk.net/help/step-3.html`
   - `https://www.stardesk.net/help/host-privacy-mode.html`
   - `https://www.stardesk.net/help/pc-mouse-mode.html`
   - `https://www.stardesk.net/help/stardesk-true-color.html`
   - `https://www.stardesk.net/help/true-color-missing.html`
   - `https://www.stardesk.net/help/switch-multiple-displays.html`
   - `https://www.stardesk.net/help/black-borders-fix.html`
   - `https://www.stardesk.net/help/host-sound-output-fix.html`
   - `https://www.stardesk.net/help/screen-forzen-fix.html`
   - `https://www.stardesk.net/help/game-black-screen-fix.html`
   - `https://www.stardesk.net/help/high-gpu-usage-fix.html`
   - `https://www.stardesk.net/help/cant-connect-server.html`
   - `https://www.stardesk.net/help/host-device-offline.html`
   - `https://www.stardesk.net/help/stardesk-crash-fix.html`
   - `https://www.stardesk.net/help/stardesk-windows-installation-fial.html`
   - `https://www.stardesk.net/help/stardesk-mac-installation-error.html`
   - `https://www.stardesk.net/help/key-mapping-edit.html`
   - `https://www.stardesk.net/help/terminal-notice.html`
6. `https://www.stardesk.net/blog/` và các bài chi tiết:
   - `https://www.stardesk.net/blog/stardesk-free-vs-pro-plan.html`
   - `https://www.stardesk.net/blog/introducing-stardesk-pro.html`
   - `https://www.stardesk.net/blog/stardesk-remote-early-access.html`
   - `https://www.stardesk.net/blog/how-to-use-stardesk.html`
   - `https://www.stardesk.net/blog/headless-mac-ipad-remote-access-guide.html`
   - `https://www.stardesk.net/blog/claude-code-remote-alternative.html`
   - `https://www.stardesk.net/blog/stardesk-privacy-mode-guide.html`
   - `https://www.stardesk.net/blog/stardesk-game-controllers-setup.html`
   - `https://www.stardesk.net/blog/stardesk-key-mapping.html`
   - `https://www.stardesk.net/blog/transfer-files-via-stardesk.html`
   - `https://www.stardesk.net/blog/moonlight-vs-stardesk-game-streaming.html`
   - `https://www.stardesk.net/blog/easyway-remotely-help-fix-pcproblems.html`
   - `https://www.stardesk.net/blog/android-google-login-faq-stardesk.html`
7. `https://www.stardesk.net/license/user-agreement` & `https://www.stardesk.net/license/privacy-policy`
8. Store listings:
   - `https://apps.apple.com/us/app/stardesk-remote-desktop/id6751540294`
   - `https://play.google.com/store/apps/details?id=com.stardesk&hl=en`
   - *(Microsoft Store `https://apps.microsoft.com/detail/stardesk/9nvd35p5z68q` trả về `410 Gone` ngày 2026-12-02; thông tin quyền Admin chỉ ghi nhận qua chỉ mục tìm kiếm web).*
9. Cộng đồng Reddit (`https://www.reddit.com/r/StarDesk/`, `r/cloudygamer` AMA): chỉ ghi nhận qua kết quả tìm kiếm web ngày 2026-12-02 do truy cập trực tiếp gặp `HTTP 403 Blocked`.
