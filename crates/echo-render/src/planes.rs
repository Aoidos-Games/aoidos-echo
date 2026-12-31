//! 软件合成与 GPU 上传共用的帧布局和字幕裁剪。

use aoidos_media::{PixelFormat, RgbaBitmapSlice, VideoFrame};

/// 指向原始数据的平面视图。每行以字节步长分隔，最后一行可以没有尾部填充。
#[derive(Debug, Clone, Copy)]
pub struct Plane<'a> {
    pub width: u32,
    pub height: u32,
    pub bytes_per_pixel: usize,
    pub stride: usize,
    pub bytes: &'a [u8],
}

/// 保留像素格式与平面数的对应关系，避免渲染后端自行推算色度尺寸。
#[derive(Debug)]
pub enum VideoPlanes<'a> {
    Rgba8(Plane<'a>),
    Nv12(Plane<'a>, Plane<'a>),
    Yuv420p(Plane<'a>, Plane<'a>, Plane<'a>),
    P010(Plane<'a>, Plane<'a>),
}

impl<'a> VideoPlanes<'a> {
    /// 校验全部输入平面后再分配目标纹理或像素缓冲。
    pub fn new(frame: &'a VideoFrame) -> Result<Self, String> {
        if frame.width == 0 || frame.height == 0 {
            return Err("视频帧宽高必须大于 0".into());
        }
        let plane = |index: usize, bytes_per_pixel: usize, label: &str| {
            let (width, height) = if index == 0 {
                (frame.width, frame.height)
            } else {
                (frame.width.div_ceil(2), frame.height.div_ceil(2))
            };
            let row_bytes = (width as usize)
                .checked_mul(bytes_per_pixel)
                .ok_or_else(|| format!("{label} 行字节数溢出"))?;
            let stride = frame.strides.get(index).copied().unwrap_or(row_bytes);
            // 只要求最后一行的可见像素。单行平面没有下一行，行距不参与寻址。
            let required = stride
                .checked_mul(height as usize - 1)
                .and_then(|offset| offset.checked_add(row_bytes))
                .ok_or_else(|| format!("{label} 平面长度溢出"))?;
            let bytes = frame
                .planes
                .get(index)
                .ok_or_else(|| format!("视频帧缺少 {label} 平面"))?;
            if stride < row_bytes || bytes.len() < required {
                return Err(format!("{label} 平面数据长度或步长不足"));
            }
            Ok(Plane {
                width,
                height,
                bytes_per_pixel,
                stride: if height == 1 { row_bytes } else { stride },
                bytes: &bytes[..required],
            })
        };
        Ok(match frame.format {
            PixelFormat::Rgba8 => Self::Rgba8(plane(0, 4, "Rgba8")?),
            PixelFormat::Nv12 => Self::Nv12(plane(0, 1, "NV12 Y")?, plane(1, 2, "NV12 UV")?),
            PixelFormat::Yuv420p => Self::Yuv420p(
                plane(0, 1, "YUV420P Y")?,
                plane(1, 1, "YUV420P U")?,
                plane(2, 1, "YUV420P V")?,
            ),
            PixelFormat::P010 => Self::P010(plane(0, 2, "P010 Y")?, plane(1, 4, "P010 UV")?),
        })
    }
}

/// 返回画布上的左上角和可见像素，保留原步长，只取具有完整源行的区域。
#[must_use]
pub fn clip_overlay(
    slice: &RgbaBitmapSlice,
    width: u32,
    height: u32,
) -> Option<(u32, u32, Plane<'_>)> {
    let row_bytes = (slice.width as usize).checked_mul(4)?;
    if row_bytes == 0 || slice.stride < row_bytes {
        return None;
    }
    let complete_rows = 1 + slice.rgba.len().checked_sub(row_bytes)? / slice.stride;
    let rows = slice
        .height
        .min(u32::try_from(complete_rows).unwrap_or(u32::MAX));
    let clip = |offset: i32, size: u32, limit: u32| {
        let source = offset.min(0).unsigned_abs();
        let dest = offset.max(0) as u32;
        let count = size.checked_sub(source)?.min(limit.checked_sub(dest)?);
        (count > 0).then_some((source as usize, dest, count))
    };
    let (sx, x, width) = clip(slice.x, slice.width, width)?;
    let (sy, y, height) = clip(slice.y, rows, height)?;
    let start = sy * slice.stride + sx * 4;
    let end = start + (height as usize - 1) * slice.stride + width as usize * 4;
    Some((
        x,
        y,
        Plane {
            width,
            height,
            bytes_per_pixel: 4,
            stride: slice.stride,
            bytes: &slice.rgba[start..end],
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clips_padded_rows_without_copying_or_using_a_truncated_tail() -> Result<(), String> {
        let mut slice = RgbaBitmapSlice {
            x: -1,
            y: -1,
            width: 3,
            height: u32::MAX,
            stride: 13,
            rgba: (0..48).collect(),
        };
        let (x, y, view) = clip_overlay(&slice, 1, 6).ok_or("应有两行可见像素")?;
        assert_eq!(
            (x, y, view.width, view.height, view.stride),
            (0, 0, 1, 2, 13)
        );
        assert_eq!(view.bytes.as_ptr(), slice.rgba[17..].as_ptr());
        assert_eq!(view.bytes, &slice.rgba[17..34]);
        slice.x = i32::MIN;
        assert!(clip_overlay(&slice, 2, 2).is_none());
        slice.x = 0;
        slice.y = i32::MAX;
        assert!(clip_overlay(&slice, 2, 2).is_none());
        slice.y = 0;
        slice.stride = 11;
        assert!(clip_overlay(&slice, 2, 2).is_none());
        Ok(())
    }
}
