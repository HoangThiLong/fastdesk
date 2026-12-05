use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::sync::Arc;
use std::time::Duration;

pub const AUDIO_SAMPLE_RATE: u32 = 48_000;
pub const AUDIO_CHANNELS: u8 = 2;
/// 10 ms frame @ 48 kHz = 480 stereo sample pairs (960 i16 samples -> 479 ADPCM bytes).
pub const AUDIO_FRAME_SAMPLES: usize = 480;

const IMA_INDEX_TABLE: [i32; 16] = [-1, -1, -1, -1, 2, 4, 6, 8, -1, -1, -1, -1, 2, 4, 6, 8];
const IMA_STEP_TABLE: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66,
    73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449,
    494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272,
    2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493,
    10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
];

/// Self-contained 10 ms Stereo IMA-ADPCM packet (immune to packet-loss state drift).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncodedAudioChunk {
    pub seq: u32,
    pub sample_rate: u32,
    pub channels: u8,
    pub pred_l: i16,
    pub idx_l: u8,
    pub pred_r: i16,
    pub idx_r: u8,
    pub data: Vec<u8>,
}

#[inline]
fn ima_encode_sample(sample: i16, pred: &mut i32, idx: &mut i32) -> u8 {
    let step = IMA_STEP_TABLE[*idx as usize];
    let mut diff = i32::from(sample) - *pred;
    let mut nibble = 0u8;
    if diff < 0 {
        nibble = 8;
        diff = -diff;
    }
    let mut vpdiff = step >> 3;
    if diff >= step {
        nibble |= 4;
        diff -= step;
        vpdiff += step;
    }
    if diff >= (step >> 1) {
        nibble |= 2;
        diff -= step >> 1;
        vpdiff += step >> 1;
    }
    if diff >= (step >> 2) {
        nibble |= 1;
        vpdiff += step >> 2;
    }
    if (nibble & 8) != 0 {
        *pred = (*pred - vpdiff).clamp(-32768, 32767);
    } else {
        *pred = (*pred + vpdiff).clamp(-32768, 32767);
    }
    *idx = (*idx + IMA_INDEX_TABLE[nibble as usize]).clamp(0, 88);
    nibble
}

#[inline]
fn ima_decode_nibble(nibble: u8, pred: &mut i32, idx: &mut i32) -> i16 {
    let step = IMA_STEP_TABLE[*idx as usize];
    let mut vpdiff = step >> 3;
    if (nibble & 4) != 0 {
        vpdiff += step;
    }
    if (nibble & 2) != 0 {
        vpdiff += step >> 1;
    }
    if (nibble & 1) != 0 {
        vpdiff += step >> 2;
    }
    if (nibble & 8) != 0 {
        *pred = (*pred - vpdiff).clamp(-32768, 32767);
    } else {
        *pred = (*pred + vpdiff).clamp(-32768, 32767);
    }
    *idx = (*idx + IMA_INDEX_TABLE[(nibble & 0x0F) as usize]).clamp(0, 88);
    *pred as i16
}

fn estimate_initial_index(s0: i16, s1: i16) -> u8 {
    let delta = (i32::from(s1) - i32::from(s0)).abs().max(7);
    IMA_STEP_TABLE
        .iter()
        .position(|&st| st >= delta)
        .unwrap_or(88) as u8
}

/// Returns `true` if peak amplitude across interleaved PCM samples is below `threshold`.
pub fn is_pcm_silent(interleaved: &[i16], threshold: i16) -> bool {
    let limit = i32::from(threshold.abs());
    interleaved.iter().all(|&s| i32::from(s).abs() <= limit)
}

/// Encodes interleaved stereo `i16` samples (`len >= 4` and even) into a stateless IMA-ADPCM frame.
pub fn encode_adpcm_stereo_frame(seq: u32, interleaved_lr: &[i16]) -> EncodedAudioChunk {
    let frames = interleaved_lr.len() / 2;
    if frames == 0 {
        return EncodedAudioChunk {
            seq,
            sample_rate: AUDIO_SAMPLE_RATE,
            channels: AUDIO_CHANNELS,
            pred_l: 0,
            idx_l: 0,
            pred_r: 0,
            idx_r: 0,
            data: Vec::new(),
        };
    }

    let s0_l = interleaved_lr[0];
    let s0_r = interleaved_lr[1];
    let init_idx_l = if frames > 1 {
        estimate_initial_index(s0_l, interleaved_lr[2])
    } else {
        0
    };
    let init_idx_r = if frames > 1 {
        estimate_initial_index(s0_r, interleaved_lr[3])
    } else {
        0
    };

    let mut pred_l = i32::from(s0_l);
    let mut pred_r = i32::from(s0_r);
    let mut idx_l = i32::from(init_idx_l);
    let mut idx_r = i32::from(init_idx_r);

    let mut data = Vec::with_capacity(frames.saturating_sub(1));
    for pair in interleaved_lr[2..frames * 2].chunks_exact(2) {
        let nl = ima_encode_sample(pair[0], &mut pred_l, &mut idx_l);
        let nr = ima_encode_sample(pair[1], &mut pred_r, &mut idx_r);
        data.push((nl & 0x0F) | ((nr & 0x0F) << 4));
    }

    EncodedAudioChunk {
        seq,
        sample_rate: AUDIO_SAMPLE_RATE,
        channels: AUDIO_CHANNELS,
        pred_l: s0_l,
        idx_l: init_idx_l,
        pred_r: s0_r,
        idx_r: init_idx_r,
        data,
    }
}

/// Decodes a stereo IMA-ADPCM packet back into interleaved `L, R` `i16` PCM samples.
pub fn decode_adpcm_stereo_frame(chunk: &EncodedAudioChunk, out_pcm: &mut Vec<i16>) {
    out_pcm.clear();
    if chunk.channels != 2 {
        return;
    }
    let total_samples = (chunk.data.len() + 1) * 2;
    if out_pcm.capacity() < total_samples {
        out_pcm.reserve(total_samples - out_pcm.capacity());
    }
    out_pcm.push(chunk.pred_l);
    out_pcm.push(chunk.pred_r);

    let mut pred_l = i32::from(chunk.pred_l);
    let mut pred_r = i32::from(chunk.pred_r);
    let mut idx_l = i32::from(chunk.idx_l.min(88));
    let mut idx_r = i32::from(chunk.idx_r.min(88));

    for &byte in &chunk.data {
        let nl = byte & 0x0F;
        let nr = (byte >> 4) & 0x0F;
        out_pcm.push(ima_decode_nibble(nl, &mut pred_l, &mut idx_l));
        out_pcm.push(ima_decode_nibble(nr, &mut pred_r, &mut idx_r));
    }
}

/// Captures Windows system/game desktop audio via WASAPI loopback (`48 kHz` stereo 16-bit PCM).
pub struct WasapiLoopbackCapturer;

impl WasapiLoopbackCapturer {
    pub fn spawn<F>(
        stop: Arc<AtomicBool>,
        enabled: Arc<AtomicBool>,
        mut on_chunk: F,
    ) -> std::thread::JoinHandle<()>
    where
        F: FnMut(EncodedAudioChunk) + Send + 'static,
    {
        std::thread::Builder::new()
            .name("fastdesk-audio-loopback".into())
            .spawn(move || {
                #[cfg(windows)]
                unsafe {
                    run_wasapi_loopback_loop(stop, enabled, &mut on_chunk);
                }
                #[cfg(not(windows))]
                {
                    let _ = (stop, enabled, &mut on_chunk);
                }
            })
            .expect("spawn audio loopback thread")
    }
}

#[cfg(windows)]
fn pcm_48k_stereo_format() -> windows::Win32::Media::Audio::WAVEFORMATEX {
    const WAVE_FORMAT_PCM_TAG: u16 = 1;
    windows::Win32::Media::Audio::WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM_TAG,
        nChannels: 2,
        nSamplesPerSec: AUDIO_SAMPLE_RATE,
        nAvgBytesPerSec: AUDIO_SAMPLE_RATE * 4,
        nBlockAlign: 4,
        wBitsPerSample: 16,
        cbSize: 0,
    }
}

#[cfg(windows)]
unsafe fn run_wasapi_loopback_loop<F: FnMut(EncodedAudioChunk)>(
    stop: Arc<AtomicBool>,
    enabled: Arc<AtomicBool>,
    on_chunk: &mut F,
) {
    use windows::Win32::Media::Audio::{
        eConsole, eRender, IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator,
        MMDeviceEnumerator, AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED,
        AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_LOOPBACK,
        AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
    };
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED,
    };

    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    let mut seq = 0u32;

    while !stop.load(Ordering::Relaxed) {
        if !enabled.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(50));
            continue;
        }

        let init_res = (|| -> windows::core::Result<(IAudioClient, IAudioCaptureClient)> {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            let fmt = pcm_48k_stereo_format();
            let flags = AUDCLNT_STREAMFLAGS_LOOPBACK
                | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
            // 30 ms shared loopback buffer (in 100-ns units)
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 300_000, 0, &fmt, None)?;
            let capture: IAudioCaptureClient = client.GetService()?;
            client.Start()?;
            Ok((client, capture))
        })();

        let (client, capture) = match init_res {
            Ok(pair) => pair,
            Err(err) => {
                tracing::debug!(
                    session_id = "audio",
                    event = "wasapi_loopback_unavailable",
                    error = %err,
                    "WASAPI loopback endpoint unavailable; retrying in 1s"
                );
                std::thread::sleep(Duration::from_secs(1));
                continue;
            }
        };

        tracing::info!(
            session_id = "audio",
            event = "wasapi_loopback_started",
            "Host WASAPI 48kHz stereo loopback capture active"
        );

        let mut staging: Vec<i16> = Vec::with_capacity(AUDIO_FRAME_SAMPLES * 4);

        'device_loop: while !stop.load(Ordering::Relaxed) {
            if !enabled.load(Ordering::Relaxed) {
                staging.clear();
                std::thread::sleep(Duration::from_millis(30));
                continue;
            }

            let mut next_frames = match capture.GetNextPacketSize() {
                Ok(n) => n,
                Err(_) => break 'device_loop,
            };

            if next_frames == 0 {
                std::thread::sleep(Duration::from_millis(4));
                continue;
            }

            while next_frames > 0 && !stop.load(Ordering::Relaxed) {
                let mut data_ptr: *mut u8 = std::ptr::null_mut();
                let mut frames_read = 0u32;
                let mut flags = 0u32;
                if capture
                    .GetBuffer(&mut data_ptr, &mut frames_read, &mut flags, None, None)
                    .is_err()
                {
                    break 'device_loop;
                }

                let sample_count = (frames_read as usize) * 2;
                if (flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0 || data_ptr.is_null() {
                    staging.extend(std::iter::repeat_n(0i16, sample_count));
                } else {
                    let slice = std::slice::from_raw_parts(data_ptr.cast::<i16>(), sample_count);
                    staging.extend_from_slice(slice);
                }

                let _ = capture.ReleaseBuffer(frames_read);

                let frame_i16_len = AUDIO_FRAME_SAMPLES * 2;
                while staging.len() >= frame_i16_len {
                    let window = &staging[..frame_i16_len];
                    if !is_pcm_silent(window, 20) {
                        let pkt = encode_adpcm_stereo_frame(seq, window);
                        seq = seq.wrapping_add(1);
                        on_chunk(pkt);
                    }
                    staging.drain(..frame_i16_len);
                }

                next_frames = match capture.GetNextPacketSize() {
                    Ok(n) => n,
                    Err(_) => break 'device_loop,
                };
            }
        }

        let _ = client.Stop();
        if !stop.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(300));
        }
    }

    CoUninitialize();
}

/// Handle to feed received `EncodedAudioChunk`s into the Client's WASAPI render stream.
#[derive(Clone)]
pub struct AudioPlayerHandle {
    tx: SyncSender<EncodedAudioChunk>,
}

impl AudioPlayerHandle {
    pub fn push(&self, chunk: EncodedAudioChunk) {
        let _ = self.tx.try_send(chunk);
    }
}

/// Low-latency WASAPI shared-mode audio renderer for the Client (`48 kHz` stereo).
pub struct WasapiAudioPlayer {
    handle: AudioPlayerHandle,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl WasapiAudioPlayer {
    pub fn spawn(stop: Arc<AtomicBool>, muted: Arc<AtomicBool>) -> Self {
        let (tx, rx) = mpsc::sync_channel::<EncodedAudioChunk>(8);
        let thread = std::thread::Builder::new()
            .name("fastdesk-audio-render".into())
            .spawn(move || {
                #[cfg(windows)]
                unsafe {
                    run_wasapi_render_loop(stop, muted, rx);
                }
                #[cfg(not(windows))]
                {
                    let _ = (stop, muted, rx);
                }
            })
            .ok();
        Self {
            handle: AudioPlayerHandle { tx },
            thread,
        }
    }

    pub fn handle(&self) -> AudioPlayerHandle {
        self.handle.clone()
    }

    pub fn join(mut self) {
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[cfg(windows)]
unsafe fn run_wasapi_render_loop(
    stop: Arc<AtomicBool>,
    muted: Arc<AtomicBool>,
    rx: mpsc::Receiver<EncodedAudioChunk>,
) {
    use std::collections::VecDeque;
    use windows::Win32::Media::Audio::{
        eConsole, eRender, IAudioClient, IAudioRenderClient, IMMDeviceEnumerator,
        MMDeviceEnumerator, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
        AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
    };
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED,
    };

    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);

    while !stop.load(Ordering::Relaxed) {
        let init_res = (|| -> windows::core::Result<(IAudioClient, IAudioRenderClient, u32)> {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            let fmt = pcm_48k_stereo_format();
            let flags =
                AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
            // 45 ms playback buffer keeps latency low while absorbing network jitter
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 450_000, 0, &fmt, None)?;
            let buf_frames = client.GetBufferSize()?;
            let render: IAudioRenderClient = client.GetService()?;
            client.Start()?;
            Ok((client, render, buf_frames))
        })();

        let (client, render, buf_frames) = match init_res {
            Ok(v) => v,
            Err(_) => {
                while rx.try_recv().is_ok() {}
                std::thread::sleep(Duration::from_secs(1));
                continue;
            }
        };

        let mut decoded_tmp = Vec::with_capacity(AUDIO_FRAME_SAMPLES * 2);
        let mut ring: VecDeque<i16> = VecDeque::with_capacity(AUDIO_FRAME_SAMPLES * 12);
        let max_ring_samples = AUDIO_FRAME_SAMPLES * 12; // cap at 60 ms to prevent latency buildup

        while !stop.load(Ordering::Relaxed) {
            match rx.recv_timeout(Duration::from_millis(5)) {
                Ok(first) => {
                    if !muted.load(Ordering::Relaxed) {
                        decode_adpcm_stereo_frame(&first, &mut decoded_tmp);
                        ring.extend(decoded_tmp.iter().copied());
                    }
                    while let Ok(more) = rx.try_recv() {
                        if !muted.load(Ordering::Relaxed) {
                            decode_adpcm_stereo_frame(&more, &mut decoded_tmp);
                            ring.extend(decoded_tmp.iter().copied());
                        }
                    }
                    if muted.load(Ordering::Relaxed) {
                        ring.clear();
                    } else if ring.len() > max_ring_samples {
                        let drop_n = (ring.len() - max_ring_samples) & !1;
                        ring.drain(..drop_n);
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }

            if ring.len() < 2 {
                continue;
            }

            let padding = match client.GetCurrentPadding() {
                Ok(p) => p,
                Err(_) => break,
            };
            let avail_frames = buf_frames.saturating_sub(padding) as usize;
            let ready_frames = (ring.len() / 2).min(avail_frames);
            if ready_frames == 0 {
                continue;
            }

            let Ok(dst_ptr) = render.GetBuffer(ready_frames as u32) else {
                break;
            };
            let dst = std::slice::from_raw_parts_mut(dst_ptr.cast::<i16>(), ready_frames * 2);
            for slot in dst.iter_mut() {
                *slot = ring.pop_front().unwrap_or(0);
            }
            let _ = render.ReleaseBuffer(ready_frames as u32, 0);
        }

        let _ = client.Stop();
    }

    CoUninitialize();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ima_adpcm_stereo_roundtrip_preserves_waveform_and_tolerates_packet_loss() {
        let mut pcm_pkt1 = Vec::with_capacity(AUDIO_FRAME_SAMPLES * 2);
        let mut pcm_pkt3 = Vec::with_capacity(AUDIO_FRAME_SAMPLES * 2);
        for i in 0..AUDIO_FRAME_SAMPLES {
            let t1 = i as f32 / AUDIO_SAMPLE_RATE as f32;
            let l1 = ((t1 * 440.0 * std::f32::consts::TAU).sin() * 14_000.0) as i16;
            let r1 = ((t1 * 880.0 * std::f32::consts::TAU).cos() * 12_000.0) as i16;
            pcm_pkt1.push(l1);
            pcm_pkt1.push(r1);

            let t3 = (i + AUDIO_FRAME_SAMPLES * 2) as f32 / AUDIO_SAMPLE_RATE as f32;
            let l3 = ((t3 * 440.0 * std::f32::consts::TAU).sin() * 14_000.0) as i16;
            let r3 = ((t3 * 880.0 * std::f32::consts::TAU).cos() * 12_000.0) as i16;
            pcm_pkt3.push(l3);
            pcm_pkt3.push(r3);
        }

        let enc1 = encode_adpcm_stereo_frame(1, &pcm_pkt1);
        assert_eq!(enc1.data.len(), AUDIO_FRAME_SAMPLES - 1);

        // Simulate dropping packet #2 completely and decoding packet #3 independently
        let enc3 = encode_adpcm_stereo_frame(3, &pcm_pkt3);
        let mut dec3 = Vec::new();
        decode_adpcm_stereo_frame(&enc3, &mut dec3);
        assert_eq!(dec3.len(), pcm_pkt3.len());

        let max_err = pcm_pkt3
            .iter()
            .zip(dec3.iter())
            .map(|(&orig, &rec)| (i32::from(orig) - i32::from(rec)).abs())
            .max()
            .unwrap_or(0);
        assert!(max_err < 1800, "ADPCM max error too high: {max_err}");
    }

    #[test]
    fn silence_detector_identifies_quiet_and_active_frames() {
        assert!(is_pcm_silent(&[0, -12, 15, -20, 0, 8], 20));
        assert!(!is_pcm_silent(&[0, -12, 450, 0], 20));
    }
}
