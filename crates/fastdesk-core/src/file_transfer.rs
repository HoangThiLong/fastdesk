use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

/// Maximum payload per `FileChunk` over WebRTC (well within SCTP 64 KiB message limits).
pub const FILE_CHUNK_SIZE: usize = 16 * 1024;

/// Maximum payload per `FileChunk` over LAN UDP so header + postcard frame fits within MTU (`< 1200 B`).
pub const LAN_FILE_CHUNK_SIZE: usize = 1024;

/// Sliding window of unacknowledged bytes allowed in flight before pausing sender reads.
pub const FILE_WINDOW_BYTES: u64 = 128 * 1024;

/// Receiver emits `FileAck` every 64 KiB written to advance the sliding window and UI progress.
pub const FILE_ACK_STRIDE_BYTES: u64 = 64 * 1024;

/// Receiver ack stride when chunk size is capped for LAN UDP (`<= 1400 B`).
pub const LAN_FILE_ACK_STRIDE_BYTES: u64 = 4 * 1024;

/// Upper safety quota per transfer (512 MiB).
pub const MAX_TRANSFER_FILE_BYTES: u64 = 512 * 1024 * 1024;

/// Resolves the default local directory for incoming FastDesk file transfers
/// (`%USERPROFILE%\Downloads\FastDesk`, falling back to `./FastDeskDownloads`).
pub fn default_receive_dir() -> PathBuf {
    if let Ok(profile) = std::env::var("USERPROFILE") {
        let trimmed = profile.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed).join("Downloads").join("FastDesk");
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        let trimmed = home.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed).join("Downloads").join("FastDesk");
        }
    }
    PathBuf::from("FastDeskDownloads")
}

/// Formats byte counts cleanly for transfer progress labels.
pub fn format_bytes_human(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", (b / KB).max(1.0))
    } else {
        format!("{bytes} B")
    }
}

/// Strips directory traversal components and Windows-forbidden characters from a remote filename.
pub fn sanitize_file_name(raw: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or("").trim();
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches([' ', '.']).trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        "received_file".to_string()
    } else {
        trimmed.chars().take(180).collect()
    }
}

/// Picks a non-colliding file path in `dir` by appending ` (1)`, ` (2)`, ... if needed.
pub fn unique_destination_path(dir: &Path, clean_name: &str) -> PathBuf {
    let candidate = dir.join(clean_name);
    if !candidate.exists() {
        return candidate;
    }

    let path_obj = Path::new(clean_name);
    let stem = path_obj
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("received_file");
    let ext = path_obj.extension().and_then(|e| e.to_str());

    for n in 1..=9999u32 {
        let alt_name = match ext {
            Some(e) if !e.is_empty() => format!("{stem} ({n}).{e}"),
            _ => format!("{stem} ({n})"),
        };
        let p = dir.join(alt_name);
        if !p.exists() {
            return p;
        }
    }
    dir.join(format!(
        "{}_{}",
        stem,
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    ))
}

/// Computes exact byte size and lowercase SHA-256 hex digest of a local file.
pub fn compute_file_sha256(path: &Path) -> std::io::Result<(u64, String)> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    Ok((total, hex::encode(hasher.finalize())))
}

/// Opens a native Windows Open File dialog on the calling thread and returns the selected path.
#[cfg(windows)]
pub fn pick_file_dialog(title: &str) -> Option<PathBuf> {
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::UI::Controls::Dialogs::{
        GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST, OPENFILENAMEW,
    };

    let mut file_buf = vec![0u16; 32768];
    let title_wide: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    let filter_wide: Vec<u16> = "Tất cả file (*.*)\0*.*\0\0".encode_utf16().collect();

    let mut ofn: OPENFILENAMEW = unsafe { std::mem::zeroed() };
    ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
    ofn.lpstrFilter = PCWSTR(filter_wide.as_ptr());
    ofn.lpstrFile = PWSTR(file_buf.as_mut_ptr());
    ofn.nMaxFile = file_buf.len() as u32;
    ofn.lpstrTitle = PCWSTR(title_wide.as_ptr());
    ofn.Flags = OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR;

    let ok = unsafe { GetOpenFileNameW(&mut ofn) }.as_bool();
    if !ok {
        return None;
    }
    let end = file_buf.iter().position(|&c| c == 0).unwrap_or(0);
    if end == 0 {
        return None;
    }
    Some(PathBuf::from(String::from_utf16_lossy(&file_buf[..end])))
}

#[cfg(not(windows))]
pub fn pick_file_dialog(_title: &str) -> Option<PathBuf> {
    None
}

/// Ensures `dir` exists and opens it in Windows Explorer.
#[cfg(windows)]
pub fn open_directory_in_explorer(dir: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dir)?;
    std::process::Command::new("explorer.exe")
        .arg(dir)
        .spawn()?;
    Ok(())
}

#[cfg(not(windows))]
pub fn open_directory_in_explorer(_dir: &Path) -> std::io::Result<()> {
    Ok(())
}

/// Outbound streaming file transfer state machine with windowed backpressure.
pub struct FileSenderSession {
    pub transfer_id: u64,
    pub file_name: String,
    pub file_size: u64,
    pub sha256_hex: String,
    file: File,
    chunk_size: usize,
    window_bytes: u64,
    pub accepted: bool,
    pub sent_offset: u64,
    pub acked_offset: u64,
    pub complete_sent: bool,
    pub finished: bool,
    pub cancelled: bool,
}

impl FileSenderSession {
    pub fn open(transfer_id: u64, path: &Path) -> Result<Self, String> {
        Self::open_with_chunk_size(transfer_id, path, FILE_CHUNK_SIZE)
    }

    pub fn open_with_chunk_size(
        transfer_id: u64,
        path: &Path,
        chunk_size: usize,
    ) -> Result<Self, String> {
        let meta = fs::metadata(path)
            .map_err(|e| format!("Không đọc được file '{}': {e}", path.display()))?;
        if !meta.is_file() {
            return Err("Chỉ hỗ trợ gửi file thông thường".into());
        }
        if meta.len() > MAX_TRANSFER_FILE_BYTES {
            return Err(format!(
                "File vượt quá giới hạn {}",
                format_bytes_human(MAX_TRANSFER_FILE_BYTES)
            ));
        }
        let (file_size, sha256_hex) =
            compute_file_sha256(path).map_err(|e| format!("Lỗi tính SHA-256 file: {e}"))?;
        let raw_name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("file.bin");
        let file_name = sanitize_file_name(raw_name);
        let file = File::open(path).map_err(|e| format!("Không mở được file để gửi: {e}"))?;
        let clamped_chunk = chunk_size.clamp(256, FILE_CHUNK_SIZE);
        let window_bytes = if clamped_chunk <= LAN_FILE_CHUNK_SIZE {
            8 * 1024
        } else {
            FILE_WINDOW_BYTES
        };

        Ok(Self {
            transfer_id,
            file_name,
            file_size,
            sha256_hex,
            file,
            chunk_size: clamped_chunk,
            window_bytes,
            accepted: false,
            sent_offset: 0,
            acked_offset: 0,
            complete_sent: false,
            finished: false,
            cancelled: false,
        })
    }

    pub fn on_accept(&mut self, accepted: bool, reason: Option<String>) -> Result<(), String> {
        if !accepted {
            self.cancelled = true;
            return Err(reason.unwrap_or_else(|| "Đầu bên kia từ chối nhận file".into()));
        }
        self.accepted = true;
        Ok(())
    }

    /// Reads the next batch of `(offset, data)` chunks fitting within the active window.
    pub fn next_chunks(&mut self) -> Result<Vec<(u64, Vec<u8>)>, String> {
        if !self.accepted || self.cancelled || self.finished {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        while self.sent_offset < self.file_size
            && self.sent_offset.saturating_sub(self.acked_offset) < self.window_bytes
        {
            let mut buf = vec![0u8; self.chunk_size];
            let n = self
                .file
                .read(&mut buf)
                .map_err(|e| format!("Lỗi đọc chunk file: {e}"))?;
            if n == 0 {
                break;
            }
            buf.truncate(n);
            let offset = self.sent_offset;
            self.sent_offset += n as u64;
            out.push((offset, buf));
        }
        Ok(out)
    }

    pub fn should_send_complete(&self) -> bool {
        self.accepted
            && !self.cancelled
            && !self.complete_sent
            && self.sent_offset >= self.file_size
    }

    pub fn mark_complete_sent(&mut self) {
        self.complete_sent = true;
    }

    pub fn on_ack(&mut self, next_offset: u64) {
        self.acked_offset = self.acked_offset.max(next_offset.min(self.file_size));
        if self.complete_sent && self.acked_offset >= self.file_size {
            self.finished = true;
        }
    }

    pub fn progress_ratio(&self) -> f32 {
        if self.finished {
            return 1.0;
        }
        if self.file_size == 0 {
            return if self.complete_sent { 1.0 } else { 0.0 };
        }
        let effective = self.acked_offset.max(self.sent_offset / 2);
        (effective as f64 / self.file_size as f64).clamp(0.0, 1.0) as f32
    }
}

/// Inbound streaming file receiver writing to `.part` until SHA-256 verification succeeds.
pub struct FileReceiverSession {
    pub transfer_id: u64,
    pub file_name: String,
    pub expected_size: u64,
    pub expected_sha256: String,
    pub dest_dir: PathBuf,
    part_path: PathBuf,
    file: Option<File>,
    hasher: Sha256,
    pub received_bytes: u64,
    last_acked_bytes: u64,
    pub completed: bool,
}

impl FileReceiverSession {
    pub fn begin(
        transfer_id: u64,
        raw_name: &str,
        file_size: u64,
        sha256_hex: String,
        dest_dir: PathBuf,
    ) -> Result<Self, String> {
        if file_size > MAX_TRANSFER_FILE_BYTES {
            return Err(format!(
                "File vượt quá giới hạn {}",
                format_bytes_human(MAX_TRANSFER_FILE_BYTES)
            ));
        }
        fs::create_dir_all(&dest_dir)
            .map_err(|e| format!("Không tạo được thư mục nhận '{}': {e}", dest_dir.display()))?;
        let file_name = sanitize_file_name(raw_name);
        let part_path = dest_dir.join(format!(".{file_name}.{transfer_id}.part"));
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&part_path)
            .map_err(|e| format!("Không tạo được file tạm '{}': {e}", part_path.display()))?;

        Ok(Self {
            transfer_id,
            file_name,
            expected_size: file_size,
            expected_sha256: sha256_hex,
            dest_dir,
            part_path,
            file: Some(file),
            hasher: Sha256::new(),
            received_bytes: 0,
            last_acked_bytes: 0,
            completed: false,
        })
    }

    /// Appends a sequential chunk and returns `Some(received_bytes)` whenever an ack milestone is reached.
    pub fn on_chunk(&mut self, offset: u64, data: &[u8]) -> Result<Option<u64>, String> {
        if self.completed {
            return Ok(None);
        }
        if offset != self.received_bytes {
            return Err(format!(
                "Chunk offset không hợp lệ (nhận {offset}, kỳ vọng {})",
                self.received_bytes
            ));
        }
        let end = offset
            .checked_add(data.len() as u64)
            .ok_or_else(|| "Overflow offset".to_string())?;
        if end > self.expected_size {
            return Err("Dữ liệu vượt quá kích thước file khai báo".into());
        }
        let f = self
            .file
            .as_mut()
            .ok_or_else(|| "File handle đã đóng".to_string())?;
        f.write_all(data)
            .map_err(|e| format!("Lỗi ghi file: {e}"))?;
        self.hasher.update(data);
        self.received_bytes = end;

        if self.received_bytes.saturating_sub(self.last_acked_bytes) >= LAN_FILE_ACK_STRIDE_BYTES
            || self.received_bytes == self.expected_size
        {
            self.last_acked_bytes = self.received_bytes;
            Ok(Some(self.received_bytes))
        } else {
            Ok(None)
        }
    }

    /// Verifies total size and SHA-256 digest, then atomically renames `.part` into `dest_dir`.
    pub fn on_complete(&mut self, sha256_hex: &str) -> Result<PathBuf, String> {
        if self.received_bytes != self.expected_size {
            return Err(format!(
                "Thiếu dữ liệu ({}/{} bytes)",
                self.received_bytes, self.expected_size
            ));
        }
        if let Some(mut f) = self.file.take() {
            f.flush().map_err(|e| format!("Lỗi flush file: {e}"))?;
        }
        let actual_sha = hex::encode(self.hasher.clone().finalize());
        if !actual_sha.eq_ignore_ascii_case(&self.expected_sha256)
            || !actual_sha.eq_ignore_ascii_case(sha256_hex)
        {
            return Err("SHA-256 không khớp sau khi truyền".into());
        }

        let final_path = unique_destination_path(&self.dest_dir, &self.file_name);
        fs::rename(&self.part_path, &final_path)
            .map_err(|e| format!("Không lưu được file vào '{}': {e}", final_path.display()))?;
        self.completed = true;
        Ok(final_path)
    }

    pub fn progress_ratio(&self) -> f32 {
        if self.completed {
            return 1.0;
        }
        if self.expected_size == 0 {
            return 1.0;
        }
        (self.received_bytes as f64 / self.expected_size as f64).clamp(0.0, 1.0) as f32
    }
}

impl Drop for FileReceiverSession {
    fn drop(&mut self) {
        self.file.take();
        if !self.completed && self.part_path.exists() {
            let _ = fs::remove_file(&self.part_path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_test_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "fastdesk_ft_test_{tag}_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn sanitizes_traversal_and_invalid_windows_chars() {
        assert_eq!(
            sanitize_file_name(r"..\..\Windows\win:ini?.txt"),
            "win_ini_.txt"
        );
        assert_eq!(sanitize_file_name("../../../"), "received_file");
        assert_eq!(sanitize_file_name("report final.pdf"), "report final.pdf");
    }

    #[test]
    fn streams_multi_chunk_file_with_sha256_verification() {
        let dir = temp_test_dir("roundtrip");
        let src = dir.join("payload.bin");
        let recv_dir = dir.join("inbox");

        // 150 KiB test payload (> 128 KiB window to exercise sliding window acks)
        let payload: Vec<u8> = (0..(150 * 1024)).map(|i| (i % 251) as u8).collect();
        fs::write(&src, &payload).expect("write src");

        let mut sender = FileSenderSession::open(7, &src).expect("open sender");
        let mut receiver = FileReceiverSession::begin(
            7,
            &sender.file_name,
            sender.file_size,
            sender.sha256_hex.clone(),
            recv_dir.clone(),
        )
        .expect("begin receiver");
        sender.on_accept(true, None).expect("accept");

        while !sender.finished {
            let chunks = sender.next_chunks().expect("read chunks");
            for (offset, data) in chunks {
                if let Some(ack_off) = receiver.on_chunk(offset, &data).expect("write chunk") {
                    sender.on_ack(ack_off);
                }
            }
            if sender.should_send_complete() {
                sender.mark_complete_sent();
                let saved = receiver
                    .on_complete(&sender.sha256_hex)
                    .expect("complete ok");
                assert_eq!(fs::read(&saved).expect("read saved"), payload);
                sender.on_ack(sender.file_size);
            }
        }

        assert!(sender.finished);
        assert!(receiver.completed);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn drops_part_file_on_corrupted_sha_or_cancel() {
        let dir = temp_test_dir("corrupt");
        let recv_dir = dir.join("inbox");
        let part_glob_check;
        {
            let mut receiver =
                FileReceiverSession::begin(9, "bad.bin", 4, "00".repeat(32), recv_dir.clone())
                    .expect("begin");
            part_glob_check = receiver.part_path.clone();
            assert!(part_glob_check.exists());
            let _ = receiver.on_chunk(0, b"abcd").expect("chunk ok");
            assert!(receiver.on_complete(&"00".repeat(32)).is_err());
        }
        assert!(!part_glob_check.exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
