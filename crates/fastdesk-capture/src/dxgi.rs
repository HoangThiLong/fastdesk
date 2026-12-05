use std::time::{Duration, Instant};
use windows::core::Interface;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, ID3D11VideoContext,
    ID3D11VideoDevice, ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator,
    ID3D11VideoProcessorInputView, ID3D11VideoProcessorOutputView, D3D11_BIND_RENDER_TARGET,
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE,
    D3D11_MAP_READ, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    D3D11_USAGE_STAGING, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_PROCESSOR_CONTENT_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_STREAM,
    D3D11_VIDEO_USAGE_PLAYBACK_NORMAL, D3D11_VPIV_DIMENSION_TEXTURE2D,
    D3D11_VPOV_DIMENSION_TEXTURE2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_RATIONAL, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIFactory1, IDXGIOutput1, IDXGIOutputDuplication, IDXGIResource,
    DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_INVALID_CALL, DXGI_ERROR_WAIT_TIMEOUT,
    DXGI_OUTDUPL_FRAME_INFO,
};

const DUPLICATE_RETRY_ATTEMPTS: usize = 3;
const DUPLICATE_RETRY_DELAY: Duration = Duration::from_millis(500);

use crate::scaler::{copy_bgra_rows, downscale_bgra_nearest};
use crate::{CaptureError, CapturedFrame, PixelFormat, ScreenCapturer};

struct FrameGuard {
    duplication: IDXGIOutputDuplication,
}

impl Drop for FrameGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = self.duplication.ReleaseFrame();
        }
    }
}

struct GpuScaler {
    video_device: ID3D11VideoDevice,
    video_context: ID3D11VideoContext,
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    output_tex: ID3D11Texture2D,
    output_view: ID3D11VideoProcessorOutputView,
}

/// Windows DXGI Desktop Duplication capturer targeting the primary monitor.
pub struct DxgiCapturer {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    output: IDXGIOutput1,
    duplication: Option<IDXGIOutputDuplication>,
    src_width: u32,
    src_height: u32,
    target_width: u32,
    target_height: u32,
    gpu_scaler: Option<GpuScaler>,
    staging_tex: ID3D11Texture2D,
    frame: CapturedFrame,
    start_time: Instant,
}

unsafe impl Send for DxgiCapturer {}

impl DxgiCapturer {
    /// Initializes DXGI Desktop Duplication for primary monitor (`adapter 0`, `output 0`),
    /// outputting frames scaled to `target_width x target_height`.
    pub fn new(target_width: u32, target_height: u32) -> Result<Self, CaptureError> {
        let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }
            .map_err(|e| CaptureError::Platform(format!("CreateDXGIFactory1 failed: {e}")))?;

        let mut selected = None;
        let mut last_err = String::from("no DXGI output found");
        let mut adapter_idx = 0;
        while let Ok(adapter) = unsafe { factory.EnumAdapters1(adapter_idx) } {
            let mut device = None;
            let mut context = None;
            let dev_res = unsafe {
                D3D11CreateDevice(
                    &adapter,
                    D3D_DRIVER_TYPE_UNKNOWN,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    Some(&mut context),
                )
            };
            if let (Ok(()), Some(device), Some(context)) = (dev_res, device, context) {
                let mut output_idx = 0;
                while let Ok(output0) = unsafe { adapter.EnumOutputs(output_idx) } {
                    if let Ok(output1) = output0.cast::<IDXGIOutput1>() {
                        match unsafe { output1.DuplicateOutput(&device) } {
                            Ok(duplication) => {
                                selected = Some((device, context, output1, duplication));
                                break;
                            }
                            Err(e) => {
                                last_err = format!("DuplicateOutput failed: {e}");
                            }
                        }
                    }
                    output_idx += 1;
                }
            }
            if selected.is_some() {
                break;
            }
            adapter_idx += 1;
        }

        let (device, context, output, duplication) =
            selected.ok_or(CaptureError::Platform(last_err))?;

        let desc = unsafe { duplication.GetDesc() };
        let src_width = desc.ModeDesc.Width;
        let src_height = desc.ModeDesc.Height;

        let gpu_scaler = if src_width != target_width || src_height != target_height {
            match Self::create_gpu_scaler(
                &device,
                &context,
                src_width,
                src_height,
                target_width,
                target_height,
            ) {
                Ok(scaler) => {
                    tracing::info!(
                        session_id = "local",
                        event = "dxgi_gpu_scaler_enabled",
                        src = format!("{src_width}x{src_height}"),
                        dst = format!("{target_width}x{target_height}"),
                        "D3D11 GPU VideoProcessor downscaler enabled"
                    );
                    Some(scaler)
                }
                Err(err) => {
                    tracing::warn!(
                        session_id = "local",
                        event = "dxgi_gpu_scaler_fallback",
                        error = %err,
                        "Falling back to CPU downscaler"
                    );
                    None
                }
            }
        } else {
            None
        };

        let (staging_w, staging_h) =
            if gpu_scaler.is_some() || (src_width == target_width && src_height == target_height) {
                (target_width, target_height)
            } else {
                (src_width, src_height)
            };

        let staging_tex = Self::create_staging_texture(&device, staging_w, staging_h)?;
        let frame_bytes = (target_width * target_height * 4) as usize;

        tracing::info!(
            session_id = "local",
            event = "dxgi_initialized",
            src = format!("{src_width}x{src_height}"),
            target = format!("{target_width}x{target_height}"),
            "DXGI Desktop Duplication ready"
        );

        Ok(Self {
            device,
            context,
            output,
            duplication: Some(duplication),
            src_width,
            src_height,
            target_width,
            target_height,
            gpu_scaler,
            staging_tex,
            frame: CapturedFrame {
                width: target_width,
                height: target_height,
                stride: target_width * 4,
                format: PixelFormat::Bgra8,
                timestamp_us: 0,
                data: vec![0u8; frame_bytes],
            },
            start_time: Instant::now(),
        })
    }

    /// Returns a reference to the latest captured BGRA frame without copying.
    pub fn last_frame(&self) -> &CapturedFrame {
        &self.frame
    }

    fn create_staging_texture(
        device: &ID3D11Device,
        width: u32,
        height: u32,
    ) -> Result<ID3D11Texture2D, CaptureError> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut tex = None;
        unsafe { device.CreateTexture2D(&desc, None, Some(&mut tex)) }
            .map_err(|e| CaptureError::Platform(format!("CreateTexture2D staging failed: {e}")))?;
        tex.ok_or_else(|| CaptureError::Platform("missing staging texture".into()))
    }

    fn create_gpu_scaler(
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        src_w: u32,
        src_h: u32,
        dst_w: u32,
        dst_h: u32,
    ) -> Result<GpuScaler, CaptureError> {
        let video_device: ID3D11VideoDevice = device
            .cast()
            .map_err(|e| CaptureError::Platform(format!("ID3D11VideoDevice unavailable: {e}")))?;
        let video_context: ID3D11VideoContext = context
            .cast()
            .map_err(|e| CaptureError::Platform(format!("ID3D11VideoContext unavailable: {e}")))?;

        let content_desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: DXGI_RATIONAL {
                Numerator: 30,
                Denominator: 1,
            },
            InputWidth: src_w,
            InputHeight: src_h,
            OutputFrameRate: DXGI_RATIONAL {
                Numerator: 30,
                Denominator: 1,
            },
            OutputWidth: dst_w,
            OutputHeight: dst_h,
            Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
        };

        let enumerator = unsafe { video_device.CreateVideoProcessorEnumerator(&content_desc) }
            .map_err(|e| {
                CaptureError::Platform(format!("CreateVideoProcessorEnumerator failed: {e}"))
            })?;
        let processor = unsafe { video_device.CreateVideoProcessor(&enumerator, 0) }
            .map_err(|e| CaptureError::Platform(format!("CreateVideoProcessor failed: {e}")))?;

        let out_desc = D3D11_TEXTURE2D_DESC {
            Width: dst_w,
            Height: dst_h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut output_tex = None;
        unsafe { device.CreateTexture2D(&out_desc, None, Some(&mut output_tex)) }
            .map_err(|e| CaptureError::Platform(format!("CreateTexture2D RT failed: {e}")))?;
        let output_tex =
            output_tex.ok_or_else(|| CaptureError::Platform("missing output RT texture".into()))?;

        let pov_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
            ..Default::default()
        };
        let mut output_view = None;
        unsafe {
            video_device.CreateVideoProcessorOutputView(
                &output_tex,
                &enumerator,
                &pov_desc,
                Some(&mut output_view),
            )
        }
        .map_err(|e| {
            CaptureError::Platform(format!("CreateVideoProcessorOutputView failed: {e}"))
        })?;
        let output_view =
            output_view.ok_or_else(|| CaptureError::Platform("missing output view".into()))?;

        Ok(GpuScaler {
            video_device,
            video_context,
            enumerator,
            processor,
            output_tex,
            output_view,
        })
    }

    fn rebuild_scaler_and_staging(&mut self, src_w: u32, src_h: u32) -> Result<(), CaptureError> {
        let gpu_scaler = if src_w != self.target_width || src_h != self.target_height {
            match Self::create_gpu_scaler(
                &self.device,
                &self.context,
                src_w,
                src_h,
                self.target_width,
                self.target_height,
            ) {
                Ok(scaler) => Some(scaler),
                Err(err) => {
                    tracing::warn!(
                        session_id = "local",
                        event = "dxgi_gpu_scaler_rebuild_fallback",
                        error = %err,
                        "Falling back to CPU downscaler after display mode change"
                    );
                    None
                }
            }
        } else {
            None
        };

        let (staging_w, staging_h) = if gpu_scaler.is_some()
            || (src_w == self.target_width && src_h == self.target_height)
        {
            (self.target_width, self.target_height)
        } else {
            (src_w, src_h)
        };
        let staging_tex = Self::create_staging_texture(&self.device, staging_w, staging_h)?;

        self.gpu_scaler = gpu_scaler;
        self.staging_tex = staging_tex;
        self.src_width = src_w;
        self.src_height = src_h;
        Ok(())
    }

    fn recreate_duplication(&mut self) -> Result<(), CaptureError> {
        tracing::warn!(
            session_id = "local",
            event = "dxgi_recreate",
            "Recreating DXGI OutputDuplication after ACCESS_LOST or mode change"
        );
        // CRITICAL: release the dead IDXGIOutputDuplication COM interface BEFORE calling
        // DuplicateOutput again, otherwise Windows returns DXGI_ERROR_NOT_CURRENTLY_AVAILABLE.
        self.duplication = None;
        unsafe { self.context.Flush() };

        let mut last_err = String::from("DuplicateOutput recreate failed");
        for attempt in 1..=DUPLICATE_RETRY_ATTEMPTS {
            match unsafe { self.output.DuplicateOutput(&self.device) } {
                Ok(dup) => {
                    let desc = unsafe { dup.GetDesc() };
                    let new_w = desc.ModeDesc.Width;
                    let new_h = desc.ModeDesc.Height;
                    if new_w != self.src_width || new_h != self.src_height {
                        tracing::info!(
                            session_id = "local",
                            event = "dxgi_mode_changed",
                            old = format!("{}x{}", self.src_width, self.src_height),
                            new = format!("{new_w}x{new_h}"),
                            "Rebuilding D3D11 scaler and staging texture for new display resolution"
                        );
                        self.rebuild_scaler_and_staging(new_w, new_h)?;
                    }
                    self.duplication = Some(dup);
                    return Ok(());
                }
                Err(e) => {
                    last_err = format!("DuplicateOutput recreate failed (attempt {attempt}/{DUPLICATE_RETRY_ATTEMPTS}): {e}");
                    if attempt < DUPLICATE_RETRY_ATTEMPTS {
                        std::thread::sleep(DUPLICATE_RETRY_DELAY);
                    }
                }
            }
        }
        Err(CaptureError::Platform(last_err))
    }
}

impl ScreenCapturer for DxgiCapturer {
    fn capture_next(&mut self, timeout_ms: u32) -> Result<Option<&CapturedFrame>, CaptureError> {
        if self.duplication.is_none() {
            self.recreate_duplication()?;
            return Ok(None);
        }

        let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut desktop_resource: Option<IDXGIResource> = None;

        let res = {
            let dup = self
                .duplication
                .as_ref()
                .expect("duplication checked above");
            unsafe { dup.AcquireNextFrame(timeout_ms, &mut frame_info, &mut desktop_resource) }
        };

        if let Err(err) = res {
            let code = err.code();
            if code == DXGI_ERROR_WAIT_TIMEOUT {
                return Ok(None);
            }
            if code == DXGI_ERROR_ACCESS_LOST || code == DXGI_ERROR_INVALID_CALL {
                self.recreate_duplication()?;
                return Ok(None);
            }
            return Err(CaptureError::Platform(format!(
                "AcquireNextFrame failed: {err}"
            )));
        }

        let _guard = FrameGuard {
            duplication: self
                .duplication
                .as_ref()
                .expect("duplication valid")
                .clone(),
        };

        if frame_info.AccumulatedFrames == 0 && frame_info.LastPresentTime == 0 {
            return Ok(None);
        }

        let resource = desktop_resource.ok_or_else(|| {
            CaptureError::Platform("AcquireNextFrame returned no resource".into())
        })?;
        let desktop_tex: ID3D11Texture2D = resource
            .cast()
            .map_err(|e| CaptureError::Platform(format!("desktop resource cast failed: {e}")))?;

        let (copy_w, copy_h) = if let Some(scaler) = &self.gpu_scaler {
            let piv_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                FourCC: 0,
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0::default(),
            };
            let mut input_view: Option<ID3D11VideoProcessorInputView> = None;
            unsafe {
                scaler.video_device.CreateVideoProcessorInputView(
                    &desktop_tex,
                    &scaler.enumerator,
                    &piv_desc,
                    Some(&mut input_view),
                )
            }
            .map_err(|e| {
                CaptureError::Platform(format!("CreateVideoProcessorInputView failed: {e}"))
            })?;
            let input_view =
                input_view.ok_or_else(|| CaptureError::Platform("missing input view".into()))?;

            let streams = [D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                pInputSurface: std::mem::ManuallyDrop::new(Some(input_view)),
                ..Default::default()
            }];
            let blt_res = unsafe {
                scaler.video_context.VideoProcessorBlt(
                    &scaler.processor,
                    &scaler.output_view,
                    0,
                    &streams,
                )
            };
            let [mut stream] = streams;
            unsafe { std::mem::ManuallyDrop::drop(&mut stream.pInputSurface) };
            blt_res
                .map_err(|e| CaptureError::Platform(format!("VideoProcessorBlt failed: {e}")))?;

            unsafe {
                self.context
                    .CopyResource(&self.staging_tex, &scaler.output_tex)
            };
            (self.target_width, self.target_height)
        } else {
            unsafe { self.context.CopyResource(&self.staging_tex, &desktop_tex) };
            (self.src_width, self.src_height)
        };

        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        unsafe {
            self.context
                .Map(&self.staging_tex, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
        }
        .map_err(|e| CaptureError::Platform(format!("D3D11 Map staging failed: {e}")))?;

        let src_stride = mapped.RowPitch as usize;
        let src_len = src_stride * copy_h as usize;
        let src_slice = unsafe { std::slice::from_raw_parts(mapped.pData as *const u8, src_len) };

        if copy_w == self.target_width && copy_h == self.target_height {
            copy_bgra_rows(
                src_slice,
                src_stride,
                self.target_width as usize,
                self.target_height as usize,
                &mut self.frame.data,
            );
        } else {
            downscale_bgra_nearest(
                src_slice,
                src_stride,
                copy_w as usize,
                copy_h as usize,
                &mut self.frame.data,
                self.target_width as usize,
                self.target_height as usize,
            );
        }

        unsafe { self.context.Unmap(&self.staging_tex, 0) };

        self.frame.timestamp_us = self.start_time.elapsed().as_micros() as u64;
        Ok(Some(&self.frame))
    }

    fn dimensions(&self) -> (u32, u32) {
        (self.target_width, self.target_height)
    }
}
