//! Slint 软件回退路径使用的双缓冲。切换分辨率时释放上一组缓冲。

use aoidos_media::{RgbaBitmapSlice, VideoFrame};
use echo_render::FrameComposer;
use slint::{Rgba8Pixel, SharedPixelBuffer};

type Pixels = SharedPixelBuffer<Rgba8Pixel>;

#[derive(Default)]
pub(super) struct SoftwareFrames {
    displayed: Option<Pixels>,
    spare: Option<Pixels>,
}

impl SoftwareFrames {
    pub(super) fn compose(
        &mut self,
        composer: &mut FrameComposer,
        video: &VideoFrame,
        overlay: &[RgbaBitmapSlice],
    ) -> Result<Pixels, String> {
        let frame = composer.prepare(video, overlay)?;
        if self.displayed.as_ref().is_some_and(|pixels| {
            pixels.width() != frame.width() || pixels.height() != frame.height()
        }) {
            *self = Self::default();
        }
        let mut pixels = self
            .spare
            .take()
            .unwrap_or_else(|| Pixels::new(frame.width(), frame.height()));
        // 窗口通常只持有上一帧。若还持有更早的图像，Slint 的写时复制会保护它。
        frame.render_into(pixels.make_mut_bytes())?;
        self.spare = self.displayed.replace(pixels.clone());
        Ok(pixels)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use echo_render::generate_demo_video_frame;

    #[test]
    fn rotates_buffers_and_preserves_retained_images() -> Result<(), String> {
        let mut frames = SoftwareFrames::default();
        let mut composer = FrameComposer::default();
        let mut video = generate_demo_video_frame(8, 4, 0);
        let first = frames.compose(&mut composer, &video, &[])?;
        let second_ptr = frames
            .compose(&mut composer, &video, &[])?
            .as_bytes()
            .as_ptr();
        assert_ne!(first.as_bytes().as_ptr(), second_ptr);
        video.planes[0][0] = 255;
        let third = frames.compose(&mut composer, &video, &[])?;
        assert_ne!(first.as_bytes()[0], third.as_bytes()[0]);
        assert_eq!(third.as_bytes(), video.planes[0]);
        let fourth = frames.compose(&mut composer, &video, &[])?;
        assert_eq!(fourth.as_bytes().as_ptr(), second_ptr);
        let resized = frames.compose(&mut composer, &generate_demo_video_frame(2, 2, 0), &[])?;
        assert_eq!(resized.as_bytes().len(), 16);
        assert!(frames.spare.is_none());
        Ok(())
    }
}
