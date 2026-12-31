//! 对照两种软件合成输出路径。无需窗口、GPU 或原生 SDK。

use std::hint::black_box;
use std::num::NonZeroUsize;

use aoidos_media::{HwAccelBackend, PixelFormat, Pts, VideoFrame};
use echo_render::{FrameComposer, generate_demo_video_frame};
use slint::{Rgba8Pixel, SharedPixelBuffer};

#[path = "../src/desktop_render/software.rs"]
mod software;

type Pixels = SharedPixelBuffer<Rgba8Pixel>;

fn copied(composer: &mut FrameComposer, video: &VideoFrame) -> Result<Pixels, String> {
    let frame = composer.compose(video, &[])?;
    Ok(Pixels::clone_from_slice(
        &frame.rgba,
        frame.width,
        frame.height,
    ))
}

fn measure(video: &VideoFrame) -> Result<(), String> {
    let mut old = FrameComposer::default();
    let mut new = FrameComposer::default();
    let mut frames = software::SoftwareFrames::default();
    if copied(&mut old, video)?.as_bytes() != frames.compose(&mut new, video, &[])?.as_bytes() {
        return Err(format!("{:?} 两条路径的输出像素不同", video.format));
    }
    let reports = yuki_perf::compare(
        NonZeroUsize::new(3).ok_or("批次不能为空")?,
        || copied(&mut old, black_box(video)).unwrap_or_else(|err| panic!("{err}")),
        || {
            frames
                .compose(&mut new, black_box(video), &[])
                .unwrap_or_else(|err| panic!("{err}"))
        },
    );
    for (path, report) in ["复制", "双缓冲"].into_iter().zip(reports) {
        println!(
            "{:?} {}x{} {path}，每批平均帧耗时的中位数 {:.3} ms，P95 {:.3} ms",
            video.format,
            video.width,
            video.height,
            report.median_ns / 1e6,
            report.p95_ns / 1e6
        );
    }
    Ok(())
}

fn main() -> Result<(), String> {
    let (width, height) = (1920, 1080);
    measure(&generate_demo_video_frame(width, height, 1234))?;
    let pixels = (width * height) as usize;
    measure(&VideoFrame {
        pts: Pts::from_millis(1234),
        width,
        height,
        format: PixelFormat::Nv12,
        backend: HwAccelBackend::Software,
        planes: vec![
            (16..=235).cycle().take(pixels).collect(),
            vec![128; pixels / 2],
        ],
        strides: vec![width as usize; 2],
    })
}
