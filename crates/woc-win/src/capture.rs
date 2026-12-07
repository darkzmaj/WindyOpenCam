// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 WindyOpenCam contributors

//! Media Foundation webcam capture (synchronous IMFSourceReader, RGB32 -> packed RGB8).
//! Frames live only in the caller's buffer; nothing is written to disk.
use anyhow::{anyhow, Context, Result};
use std::marker::PhantomData;
use windows::core::{GUID, PWSTR};
use windows::Win32::Foundation::{RPC_E_CHANGED_MODE, S_FALSE, S_OK};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{
    CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_MULTITHREADED,
};

const VIDEO: u32 = 0xFFFF_FFFC; // MF_SOURCE_READER_FIRST_VIDEO_STREAM
const MAX_EMPTY_READS: u32 = 100;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CameraInfo {
    pub name: String,
    pub symbolic_link: String,
}

/// The device went away or stopped streaming; reopen the camera.
#[derive(Debug)]
pub struct CameraLost(pub String);
impl std::fmt::Display for CameraLost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "camera lost: {}", self.0)
    }
}
impl std::error::Error for CameraLost {}

/// COM (MTA) + Media Foundation lifetime; thread-affine, hence !Send.
struct MfGuard {
    com: bool,
    _not_send: PhantomData<*const ()>,
}

impl MfGuard {
    fn new() -> Result<Self> {
        // SAFETY: standard COM init; balanced by CoUninitialize in Drop when it succeeded.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        // RPC_E_CHANGED_MODE: thread already STA; COM is usable, but we must not uninitialize.
        let com = hr == S_OK || hr == S_FALSE;
        if !com && hr != RPC_E_CHANGED_MODE {
            return Err(anyhow!(windows::core::Error::from(hr))).context("CoInitializeEx");
        }
        // SAFETY: balanced by MFShutdown in Drop (also on the error path below).
        if let Err(e) = unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL) } {
            if com {
                // SAFETY: balances the successful CoInitializeEx above.
                unsafe { CoUninitialize() };
            }
            return Err(anyhow::Error::new(e).context("MFStartup"));
        }
        Ok(Self {
            com,
            _not_send: PhantomData,
        })
    }
}

impl Drop for MfGuard {
    fn drop(&mut self) {
        // SAFETY: balances MFStartup / CoInitializeEx from `new`.
        unsafe {
            let _ = MFShutdown();
            if self.com {
                CoUninitialize();
            }
        }
    }
}

fn alloc_string(a: &IMFActivate, key: &GUID) -> Result<String> {
    let mut p = PWSTR::null();
    let mut len = 0u32;
    // SAFETY: out-params valid; string is CoTaskMem-allocated and freed below.
    unsafe { a.GetAllocatedString(key, &mut p, &mut len) }?;
    // SAFETY: p points to len valid u16s.
    let s = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(p.0, len as usize) });
    // SAFETY: allocated by GetAllocatedString.
    unsafe { CoTaskMemFree(Some(p.0 as *const _)) };
    Ok(s)
}

fn enum_devices() -> Result<Vec<IMFActivate>> {
    let mut attrs: Option<IMFAttributes> = None;
    // SAFETY: out-param valid.
    unsafe { MFCreateAttributes(&mut attrs, 1) }.context("MFCreateAttributes")?;
    let attrs = attrs.ok_or_else(|| anyhow!("MFCreateAttributes returned null"))?;
    // SAFETY: valid attribute store and GUIDs.
    unsafe {
        attrs.SetGUID(
            &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
            &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
        )
    }?;
    let mut arr: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut n = 0u32;
    // SAFETY: out-params valid; the array is CoTaskMem-allocated.
    unsafe { MFEnumDeviceSources(&attrs, &mut arr, &mut n) }.context("MFEnumDeviceSources")?;
    let mut out = Vec::new();
    if !arr.is_null() {
        // SAFETY: arr holds n initialised Option<IMFActivate>; we take ownership of each, then free the array.
        unsafe {
            for a in std::slice::from_raw_parts_mut(arr, n as usize) {
                out.extend(a.take());
            }
            CoTaskMemFree(Some(arr as *const _));
        }
    }
    Ok(out)
}

fn info_of(a: &IMFActivate) -> Result<CameraInfo> {
    Ok(CameraInfo {
        name: alloc_string(a, &MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME).unwrap_or_default(),
        symbolic_link: alloc_string(a, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK)?,
    })
}

pub fn list_cameras() -> Result<Vec<CameraInfo>> {
    let _g = MfGuard::new()?;
    enum_devices()?.iter().map(info_of).collect()
}

fn subtype_name(g: &GUID) -> String {
    let known = [
        (MFVideoFormat_NV12, "NV12"),
        (MFVideoFormat_YUY2, "YUY2"),
        (MFVideoFormat_MJPG, "MJPG"),
        (MFVideoFormat_RGB24, "RGB24"),
        (MFVideoFormat_RGB32, "RGB32"),
        (MFVideoFormat_ARGB32, "ARGB32"),
        (MFVideoFormat_I420, "I420"),
        (MFVideoFormat_UYVY, "UYVY"),
        (MFVideoFormat_H264, "H264"),
    ];
    if let Some((_, n)) = known.iter().find(|(k, _)| k == g) {
        return n.to_string();
    }
    let f = g.data1.to_le_bytes();
    if f.iter().all(|b| b.is_ascii_graphic()) {
        String::from_utf8_lossy(&f).into_owned()
    } else {
        format!("{g:?}")
    }
}

struct NativeFormat {
    index: u32,
    w: u32,
    h: u32,
    fps: f32,
    subtype: String,
}

fn native_formats(reader: &IMFSourceReader) -> Vec<NativeFormat> {
    let mut v = Vec::new();
    for index in 0.. {
        // SAFETY: valid reader; error (MF_E_NO_MORE_TYPES) ends enumeration.
        let Ok(t) = (unsafe { reader.GetNativeMediaType(VIDEO, index) }) else {
            break;
        };
        // SAFETY: attribute reads on a valid media type.
        let (size, rate, sub) = unsafe {
            (
                t.GetUINT64(&MF_MT_FRAME_SIZE),
                t.GetUINT64(&MF_MT_FRAME_RATE),
                t.GetGUID(&MF_MT_SUBTYPE),
            )
        };
        let (Ok(size), Ok(sub)) = (size, sub) else {
            continue;
        };
        let fps = match rate {
            Ok(r) if (r & 0xFFFF_FFFF) != 0 => (r >> 32) as f32 / (r & 0xFFFF_FFFF) as f32,
            _ => 0.0,
        };
        v.push(NativeFormat {
            index,
            w: (size >> 32) as u32,
            h: size as u32,
            fps,
            subtype: subtype_name(&sub),
        });
    }
    v
}

fn is_lost(hr: windows::core::HRESULT) -> bool {
    [
        MF_E_HW_MFT_FAILED_START_STREAMING,
        MF_E_VIDEO_RECORDING_DEVICE_INVALIDATED,
        MF_E_HW_STREAM_NOT_CONNECTED,
    ]
    .contains(&hr)
}

pub struct Camera {
    // Drop order matters: reader and source before the MF guard.
    reader: IMFSourceReader,
    source: IMFMediaSource,
    width: u32,
    height: u32,
    stride: i32,
    _mf: MfGuard,
}

impl Camera {
    /// Open the camera with this symbolic link (or the first one), choosing the native
    /// mode nearest the requested size/fps, converted to RGB32 by the source reader.
    pub fn open(symbolic_link: Option<&str>, width: u32, height: u32, fps: u32) -> Result<Self> {
        let mf = MfGuard::new()?;
        let devices = enum_devices()?;
        let activate = match symbolic_link {
            Some(link) => devices
                .iter()
                .find(|a| {
                    info_of(a)
                        .map(|i| i.symbolic_link.eq_ignore_ascii_case(link))
                        .unwrap_or(false)
                })
                .ok_or_else(|| anyhow!("camera not found: {link}"))?,
            None => devices.first().ok_or_else(|| anyhow!("no camera found"))?,
        };
        // SAFETY: activation of a valid device activate object.
        let source: IMFMediaSource =
            unsafe { activate.ActivateObject() }.context("camera activation failed")?;
        match Self::configure(&source, width, height, fps) {
            Ok((reader, w, h, stride)) => Ok(Self {
                reader,
                source,
                width: w,
                height: h,
                stride,
                _mf: mf,
            }),
            Err(e) => {
                // SAFETY: release device on failure.
                unsafe {
                    let _ = source.Shutdown();
                }
                Err(e)
            }
        }
    }

    fn configure(
        source: &IMFMediaSource,
        width: u32,
        height: u32,
        fps: u32,
    ) -> Result<(IMFSourceReader, u32, u32, i32)> {
        let mut attrs: Option<IMFAttributes> = None;
        // SAFETY: out-param valid.
        unsafe { MFCreateAttributes(&mut attrs, 1) }?;
        let attrs = attrs.ok_or_else(|| anyhow!("null attributes"))?;
        // SAFETY: valid attribute store.
        unsafe { attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1) }?;
        // SAFETY: valid source and attributes.
        let reader = unsafe { MFCreateSourceReaderFromMediaSource(source, &attrs) }
            .context("MFCreateSourceReader")?;

        let formats = native_formats(&reader);
        let best = formats
            .iter()
            .min_by(|a, b| {
                let key = |f: &NativeFormat| {
                    let dim =
                        (f.w as i64 - width as i64).abs() + (f.h as i64 - height as i64).abs();
                    let dfps = (f.fps - fps as f32).abs();
                    // closest size, then closest fps, then prefer uncompressed over MJPG
                    (dim, (dfps * 100.0) as i64, (f.subtype == "MJPG") as u8)
                };
                key(a).cmp(&key(b))
            })
            .ok_or_else(|| anyhow!("camera reports no native video formats"))?;
        // SAFETY: valid reader; index from enumeration.
        let native = unsafe { reader.GetNativeMediaType(VIDEO, best.index) }?;
        // SAFETY: valid reader and media type.
        unsafe { reader.SetCurrentMediaType(VIDEO, None, &native) }
            .context("selecting native media type")?;

        // SAFETY: new media type configured for RGB32 output.
        let out = unsafe { MFCreateMediaType() }?;
        unsafe {
            out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            out.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
            reader
                .SetCurrentMediaType(VIDEO, None, &out)
                .context("requesting RGB32 output")?;
        }
        let (w, h, stride) = Self::current_type(&reader)?;
        Ok((reader, w, h, stride))
    }

    fn current_type(reader: &IMFSourceReader) -> Result<(u32, u32, i32)> {
        // SAFETY: valid reader / media type.
        unsafe {
            let t = reader.GetCurrentMediaType(VIDEO)?;
            let size = t.GetUINT64(&MF_MT_FRAME_SIZE)?;
            let (w, h) = ((size >> 32) as u32, size as u32);
            // MF's default for RGB32 is a negative (bottom-up) stride when not stated.
            let stride = t
                .GetUINT32(&MF_MT_DEFAULT_STRIDE)
                .map(|s| s as i32)
                .unwrap_or(-(w as i32) * 4);
            Ok((w, h, stride))
        }
    }

    /// Negotiated (width, height, stride in bytes; negative = bottom-up source).
    pub fn negotiated(&self) -> (u32, u32, i32) {
        (self.width, self.height, self.stride)
    }

    /// Native modes as (width, height, fps, subtype).
    pub fn formats(&self) -> Result<Vec<(u32, u32, f32, String)>> {
        let mut v: Vec<_> = native_formats(&self.reader)
            .into_iter()
            .map(|f| (f.w, f.h, f.fps, f.subtype))
            .collect();
        v.dedup();
        Ok(v)
    }

    /// Blocking read of one frame into `out` as packed RGB8 (top-down). Returns (width, height).
    /// Errors of type [`CameraLost`] mean the device must be reopened.
    pub fn read_frame(&mut self, out: &mut Vec<u8>) -> Result<(u32, u32)> {
        for _ in 0..MAX_EMPTY_READS {
            let (mut flags, mut ts) = (0u32, 0i64);
            let mut sample: Option<IMFSample> = None;
            // SAFETY: valid reader; out-params valid.
            let r = unsafe {
                self.reader.ReadSample(
                    VIDEO,
                    0,
                    None,
                    Some(&mut flags),
                    Some(&mut ts),
                    Some(&mut sample),
                )
            };
            if let Err(e) = r {
                if is_lost(e.code()) {
                    return Err(CameraLost(e.message()).into());
                }
                return Err(CameraLost(format!("ReadSample failed: {e}")).into());
            }
            if flags & MF_SOURCE_READERF_ERROR.0 as u32 != 0 {
                return Err(CameraLost("source reader reported an error".into()).into());
            }
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                return Err(CameraLost("end of stream".into()).into());
            }
            if flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0 {
                let (w, h, s) = Self::current_type(&self.reader)?;
                (self.width, self.height, self.stride) = (w, h, s);
            }
            let Some(sample) = sample else { continue }; // stream tick / gap
            return self.convert(&sample, out);
        }
        Err(CameraLost("no frames delivered".into()).into())
    }

    fn convert(&self, sample: &IMFSample, out: &mut Vec<u8>) -> Result<(u32, u32)> {
        let (w, h) = (self.width as usize, self.height as usize);
        let row = (self.stride.unsigned_abs() as usize).max(w * 4);
        // SAFETY: buffer is locked for the duration of the copy and unlocked after.
        unsafe {
            let buf = sample
                .ConvertToContiguousBuffer()
                .context("ConvertToContiguousBuffer")?;
            let (mut p, mut len) = (std::ptr::null_mut::<u8>(), 0u32);
            buf.Lock(&mut p, None, Some(&mut len))
                .context("IMFMediaBuffer::Lock")?;
            let res = if p.is_null() || (len as usize) < row * (h.saturating_sub(1)) + w * 4 {
                Err(anyhow!("short frame buffer ({len} bytes for {w}x{h})"))
            } else {
                let src = std::slice::from_raw_parts(p, len as usize);
                out.clear();
                out.resize(w * h * 3, 0);
                for y in 0..h {
                    let sy = if self.stride < 0 { h - 1 - y } else { y };
                    let s = &src[sy * row..sy * row + w * 4];
                    let d = &mut out[y * w * 3..(y + 1) * w * 3];
                    for (px, o) in s.chunks_exact(4).zip(d.chunks_exact_mut(3)) {
                        o[0] = px[2];
                        o[1] = px[1];
                        o[2] = px[0];
                    }
                }
                Ok((self.width, self.height))
            };
            let _ = buf.Unlock();
            res
        }
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        // SAFETY: stop the device; remaining COM objects release on drop.
        unsafe {
            let _ = self.source.Shutdown();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_cameras_does_not_fail() {
        let cams = list_cameras().expect("list_cameras");
        println!("cameras: {cams:#?}");
    }
}
