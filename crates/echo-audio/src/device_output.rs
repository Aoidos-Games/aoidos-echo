//! 可选 CPAL 设备输出。默认 feature 不启用平台音频依赖。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{Device, FromSample, SampleFormat, SizedSample, Stream, StreamConfig};
use ringbuf::{HeapCons, HeapRb, traits::*};

use crate::AudioOutputSpec;

const BUFFER_SECONDS: usize = 2;

/// 打开默认音频设备或建立输出流时的错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceAudioError(String);

impl std::fmt::Display for DeviceAudioError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for DeviceAudioError {}

/// 按 FFmpeg 默认声道顺序将一帧源 PCM 写入设备布局。已知 1–8 声道布局采用
/// mono、stereo、2.1、4.0、5.0、5.1、6.1、7.1 的顺序；环绕混音逐输出声道归一化。
fn append_mixed_frame(source: &[f32], output_channels: usize, output: &mut Vec<f32>) {
    if source.len() == output_channels {
        output.extend_from_slice(source);
        return;
    }
    if source.len() == 1 {
        output.resize(output.len() + output_channels, source[0]);
        return;
    }
    if output_channels > 2 && source.len() == 2 {
        output.extend_from_slice(source);
        output.resize(output.len() + output_channels - 2, 0.0);
        return;
    }

    let (left, right) = downmix_to_stereo(source);
    if output_channels == 1 {
        output.push((left + right) * 0.5);
    } else {
        output.push(left);
        output.push(right);
        output.resize(output.len() + output_channels.saturating_sub(2), 0.0);
    }
}

fn downmix_to_stereo(source: &[f32]) -> (f32, f32) {
    const LEFT: (f32, f32) = (1.0, 0.0);
    const RIGHT: (f32, f32) = (0.0, 1.0);
    const CENTER: (f32, f32) = (0.707_106_77, 0.707_106_77);
    const LFE: (f32, f32) = (0.316_227_76, 0.316_227_76);
    const BACK_CENTER: (f32, f32) = (0.5, 0.5);
    const SURROUND_LEFT: (f32, f32) = (0.707_106_77, 0.0);
    const SURROUND_RIGHT: (f32, f32) = (0.0, 0.707_106_77);
    const HALF_LEFT: (f32, f32) = (0.5, 0.0);
    const HALF_RIGHT: (f32, f32) = (0.0, 0.5);

    let weights: &[(f32, f32)] = match source.len() {
        2 => &[LEFT, RIGHT],
        3 => &[LEFT, RIGHT, LFE],
        4 => &[LEFT, RIGHT, CENTER, BACK_CENTER],
        5 => &[LEFT, RIGHT, CENTER, SURROUND_LEFT, SURROUND_RIGHT],
        6 => &[LEFT, RIGHT, CENTER, LFE, SURROUND_LEFT, SURROUND_RIGHT],
        7 => &[
            LEFT,
            RIGHT,
            CENTER,
            LFE,
            BACK_CENTER,
            SURROUND_LEFT,
            SURROUND_RIGHT,
        ],
        8 => &[
            LEFT, RIGHT, CENTER, LFE, HALF_LEFT, HALF_RIGHT, HALF_LEFT, HALF_RIGHT,
        ],
        _ => {
            // 未知布局均匀下混为单声道后送入左右声道。
            let mono = source.iter().copied().sum::<f32>() / source.len() as f32;
            return (mono, mono);
        }
    };

    let (mut left, mut right, mut left_gain, mut right_gain) = (0.0, 0.0, 0.0_f32, 0.0_f32);
    for (&sample, &(left_weight, right_weight)) in source.iter().zip(weights) {
        left += sample * left_weight;
        right += sample * right_weight;
        left_gain += left_weight;
        right_gain += right_weight;
    }
    (left / left_gain.max(1.0), right / right_gain.max(1.0))
}

fn output_format_priority(format: SampleFormat) -> Option<u8> {
    Some(match format {
        SampleFormat::F32 => 0,
        SampleFormat::F64 => 1,
        SampleFormat::I16 => 2,
        SampleFormat::I24 => 3,
        SampleFormat::I32 => 4,
        SampleFormat::U16 => 5,
        SampleFormat::I8 => 6,
        SampleFormat::U8 => 7,
        SampleFormat::U24 => 8,
        SampleFormat::U32 => 9,
        SampleFormat::I64 => 10,
        SampleFormat::U64 => 11,
        _ => return None,
    })
}

#[derive(Clone)]
struct CallbackControls {
    generation: Arc<AtomicU64>,
    acknowledged_epoch: Arc<AtomicU64>,
    playing: Arc<AtomicBool>,
    muted: Arc<AtomicBool>,
    volume_bits: Arc<AtomicU64>,
    playback_rate_bits: Arc<AtomicU64>,
    backend_failed: Arc<AtomicBool>,
    queued_samples: Arc<AtomicUsize>,
    played_frames: Arc<AtomicU64>,
}

struct CallbackScratch {
    epoch: u64,
    held_frame: Vec<f32>,
    pending_frame: Vec<f32>,
    held_fill: usize,
    rate_phase: f64,
}

fn build_output_stream<T>(
    device: &Device,
    config: StreamConfig,
    consumer: HeapCons<f32>,
    controls: CallbackControls,
) -> Result<Stream, cpal::Error>
where
    T: SizedSample + FromSample<f32>,
{
    let channels = usize::from(config.channels);
    let mut scratch = CallbackScratch {
        epoch: 0,
        held_frame: vec![0.0; channels],
        pending_frame: vec![0.0; channels],
        held_fill: 0,
        rate_phase: 0.0,
    };
    let callback_failed = controls.backend_failed.clone();
    let mut consumer = consumer;
    device.build_output_stream::<T, _, _>(
        config,
        move |output: &mut [T], _| {
            let current_epoch = controls.generation.load(Ordering::Acquire);
            if scratch.epoch != current_epoch {
                while consumer.try_pop().is_some() {}
                controls.queued_samples.store(0, Ordering::Release);
                controls.played_frames.store(0, Ordering::Release);
                scratch.epoch = current_epoch;
                controls
                    .acknowledged_epoch
                    .store(current_epoch, Ordering::Release);
                scratch.held_frame.fill(0.0);
                scratch.pending_frame.fill(0.0);
                scratch.held_fill = 0;
                scratch.rate_phase = 0.0;
            }

            if !controls.playing.load(Ordering::Relaxed) {
                output.fill(T::from_sample(0.0_f32));
                return;
            }

            let volume =
                f64::from_bits(controls.volume_bits.load(Ordering::Relaxed)).clamp(0.0, 1.0) as f32;
            let gain = if controls.muted.load(Ordering::Relaxed) {
                0.0
            } else {
                volume
            };
            let rate = f64::from_bits(controls.playback_rate_bits.load(Ordering::Relaxed))
                .clamp(0.25, 4.0);
            let mut consumed_frames = 0_u64;
            for frame in output.chunks_exact_mut(channels) {
                let previous_rate_phase = scratch.rate_phase;
                scratch.rate_phase += rate;
                let frames_to_consume = scratch.rate_phase.floor() as usize;
                scratch.rate_phase -= frames_to_consume as f64;
                if frames_to_consume > 0 {
                    let mut got_frame = false;
                    for _ in 0..frames_to_consume {
                        while scratch.held_fill < channels {
                            if let Some(value) = consumer.try_pop() {
                                scratch.pending_frame[scratch.held_fill] = value;
                                scratch.held_fill += 1;
                            } else {
                                break;
                            }
                        }
                        if scratch.held_fill != channels {
                            break;
                        }
                        scratch.held_frame.copy_from_slice(&scratch.pending_frame);
                        scratch.held_fill = 0;
                        consumed_frames += 1;
                        got_frame = true;
                    }
                    if !got_frame {
                        scratch.held_frame.fill(0.0);
                        scratch.rate_phase = previous_rate_phase;
                    }
                }
                for (slot, &sample) in frame.iter_mut().zip(&scratch.held_frame) {
                    *slot = T::from_sample((sample * gain).clamp(-1.0, 1.0));
                }
            }
            if consumed_frames > 0 {
                controls.queued_samples.fetch_sub(
                    (consumed_frames as usize).saturating_mul(channels),
                    Ordering::AcqRel,
                );
                if controls.generation.load(Ordering::Acquire) == current_epoch {
                    controls
                        .played_frames
                        .fetch_add(consumed_frames, Ordering::AcqRel);
                }
            }
        },
        move |_| callback_failed.store(true, Ordering::Release),
        None,
    )
}

/// 由播放控制器写入、由 CPAL 实时回调消费的设备输出。
///
/// 输入 PCM 使用 `source_spec` 指定的采样率和声道数。设备速率与声道数由该对象转换；
/// 回调仅访问无锁 SPSC 队列和原子状态，不分配内存、不获取互斥锁。
pub struct DeviceAudioOutput {
    producer: ringbuf::HeapProd<f32>,
    _stream: Stream,
    source_spec: AudioOutputSpec,
    device_spec: AudioOutputSpec,
    converted: Vec<f32>,
    resample_phase: f64,
    base_pts_ms: Arc<AtomicI64>,
    played_frames: Arc<AtomicU64>,
    queued_samples: Arc<AtomicUsize>,
    epoch: Arc<AtomicU64>,
    acknowledged_epoch: Arc<AtomicU64>,
    playing: Arc<AtomicBool>,
    muted: Arc<AtomicBool>,
    volume_bits: Arc<AtomicU64>,
    playback_rate_bits: Arc<AtomicU64>,
    backend_failed: Arc<AtomicBool>,
    write_failed: Arc<AtomicBool>,
}

impl DeviceAudioOutput {
    /// 打开默认输出设备，优先选择源声道数相同的浮点或整数 PCM 格式。
    pub fn open(source_spec: AudioOutputSpec, start_pts_ms: i64) -> Result<Self, DeviceAudioError> {
        if source_spec.sample_rate == 0 || source_spec.channels == 0 {
            return Err(DeviceAudioError("音频源采样率和声道数必须大于零".into()));
        }

        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or_else(|| DeviceAudioError("系统没有默认音频输出设备".into()))?;

        let mut selected = None;
        let configs = device
            .supported_output_configs()
            .map_err(|error| DeviceAudioError(format!("读取音频设备格式失败：{error}")))?;
        for range in configs {
            let Some(format_priority) = output_format_priority(range.sample_format()) else {
                continue;
            };
            let channels = range.channels();
            let preferred_rate = source_spec
                .sample_rate
                .clamp(range.min_sample_rate(), range.max_sample_rate());
            let score = (
                channels.abs_diff(source_spec.channels),
                format_priority,
                preferred_rate.abs_diff(source_spec.sample_rate),
            );
            if selected
                .as_ref()
                .is_none_or(|(best_score, _)| score < *best_score)
            {
                selected = Some((score, range.with_sample_rate(preferred_rate)));
            }
        }
        let (_, selected) = selected.ok_or_else(|| {
            DeviceAudioError("默认音频设备没有支持的浮点或整数 PCM 输出格式".into())
        })?;
        let sample_format = selected.sample_format();
        let device_spec = AudioOutputSpec {
            sample_rate: selected.sample_rate(),
            channels: selected.channels(),
        };
        let config: StreamConfig = selected.config();

        let capacity = (device_spec.sample_rate as usize)
            .saturating_mul(usize::from(device_spec.channels))
            .saturating_mul(BUFFER_SECONDS)
            .max(1024);
        let rb = HeapRb::<f32>::new(capacity);
        let (producer, consumer) = rb.split();

        let base_pts_ms = Arc::new(AtomicI64::new(start_pts_ms.max(0)));
        let played_frames = Arc::new(AtomicU64::new(0));
        let queued_samples = Arc::new(AtomicUsize::new(0));
        let epoch = Arc::new(AtomicU64::new(0));
        let acknowledged_epoch = Arc::new(AtomicU64::new(0));
        let playing = Arc::new(AtomicBool::new(false));
        let muted = Arc::new(AtomicBool::new(false));
        let volume_bits = Arc::new(AtomicU64::new(1.0_f64.to_bits()));
        let playback_rate_bits = Arc::new(AtomicU64::new(1.0_f64.to_bits()));
        let backend_failed = Arc::new(AtomicBool::new(false));
        let write_failed = Arc::new(AtomicBool::new(false));

        let controls = CallbackControls {
            generation: epoch.clone(),
            acknowledged_epoch: acknowledged_epoch.clone(),
            playing: playing.clone(),
            muted: muted.clone(),
            volume_bits: volume_bits.clone(),
            playback_rate_bits: playback_rate_bits.clone(),
            backend_failed: backend_failed.clone(),
            queued_samples: queued_samples.clone(),
            played_frames: played_frames.clone(),
        };
        let stream = match sample_format {
            SampleFormat::F32 => build_output_stream::<f32>(&device, config, consumer, controls),
            SampleFormat::F64 => build_output_stream::<f64>(&device, config, consumer, controls),
            SampleFormat::I8 => build_output_stream::<i8>(&device, config, consumer, controls),
            SampleFormat::I16 => build_output_stream::<i16>(&device, config, consumer, controls),
            SampleFormat::I24 => {
                build_output_stream::<cpal::I24>(&device, config, consumer, controls)
            }
            SampleFormat::I32 => build_output_stream::<i32>(&device, config, consumer, controls),
            SampleFormat::I64 => build_output_stream::<i64>(&device, config, consumer, controls),
            SampleFormat::U8 => build_output_stream::<u8>(&device, config, consumer, controls),
            SampleFormat::U16 => build_output_stream::<u16>(&device, config, consumer, controls),
            SampleFormat::U24 => {
                build_output_stream::<cpal::U24>(&device, config, consumer, controls)
            }
            SampleFormat::U32 => build_output_stream::<u32>(&device, config, consumer, controls),
            SampleFormat::U64 => build_output_stream::<u64>(&device, config, consumer, controls),
            _ => unreachable!("unsupported sample formats are filtered during config selection"),
        }
        .map_err(|error| DeviceAudioError(format!("创建音频输出流失败：{error}")))?;
        stream
            .play()
            .map_err(|error| DeviceAudioError(format!("启动音频输出流失败：{error}")))?;

        Ok(Self {
            producer,
            _stream: stream,
            source_spec,
            device_spec,
            converted: Vec::with_capacity(capacity),
            resample_phase: 0.0,
            base_pts_ms,
            played_frames,
            queued_samples,
            epoch,
            acknowledged_epoch,
            playing,
            muted,
            volume_bits,
            playback_rate_bits,
            backend_failed,
            write_failed,
        })
    }

    #[must_use]
    pub const fn source_spec(&self) -> AudioOutputSpec {
        self.source_spec
    }

    #[must_use]
    pub const fn device_spec(&self) -> AudioOutputSpec {
        self.device_spec
    }

    /// 估算仍可接受的源 PCM `f32` 样本数量，始终按完整源帧对齐。
    #[must_use]
    pub fn available_write(&self) -> usize {
        if self.acknowledged_epoch.load(Ordering::Acquire) != self.epoch.load(Ordering::Acquire) {
            return 0;
        }
        let capacity = (self.device_spec.sample_rate as usize)
            .saturating_mul(usize::from(self.device_spec.channels))
            .saturating_mul(BUFFER_SECONDS);
        let free = capacity.saturating_sub(self.queued_samples.load(Ordering::Acquire));
        let output_frames = free / usize::from(self.device_spec.channels);
        let source_frames = output_frames.saturating_mul(self.source_spec.sample_rate as usize)
            / self.device_spec.sample_rate as usize;
        source_frames.saturating_mul(usize::from(self.source_spec.channels))
    }

    /// 转换并写入整块交错源 PCM；空间不足或 Seek 尚未由回调确认时返回 0。
    pub fn enqueue_samples(&mut self, samples: &[f32]) -> usize {
        let source_channels = usize::from(self.source_spec.channels);
        if samples.is_empty() || !samples.len().is_multiple_of(source_channels) {
            return 0;
        }
        if self.acknowledged_epoch.load(Ordering::Acquire) != self.epoch.load(Ordering::Acquire) {
            return 0;
        }

        let source_frames = samples.len() / source_channels;
        let output_channels = usize::from(self.device_spec.channels);
        let step =
            f64::from(self.source_spec.sample_rate) / f64::from(self.device_spec.sample_rate);
        self.converted.clear();
        let mut source_position = self.resample_phase;
        while source_position < source_frames as f64 {
            let source_frame = (source_position.floor() as usize).min(source_frames - 1);
            let row =
                &samples[source_frame * source_channels..(source_frame + 1) * source_channels];
            append_mixed_frame(row, output_channels, &mut self.converted);
            source_position += step;
        }
        let free = self.available_write();
        if samples.len() > free {
            return 0;
        }
        let output_len = self.converted.len();
        let capacity = (self.device_spec.sample_rate as usize)
            .saturating_mul(usize::from(self.device_spec.channels))
            .saturating_mul(BUFFER_SECONDS);
        if output_len > capacity.saturating_sub(self.queued_samples.load(Ordering::Acquire)) {
            return 0;
        }
        self.queued_samples.fetch_add(output_len, Ordering::AcqRel);
        let pushed = self.producer.push_slice(&self.converted);
        if pushed != output_len {
            self.queued_samples
                .fetch_sub(output_len - pushed, Ordering::AcqRel);
            self.write_failed.store(true, Ordering::Release);
            return 0;
        }
        self.resample_phase = (source_position - source_frames as f64).max(0.0);
        samples.len()
    }

    pub fn set_playing(&self, playing: bool) {
        self.playing.store(playing, Ordering::Release);
    }

    pub fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::Release);
    }

    pub fn set_volume(&self, volume: f32) {
        if volume.is_finite() {
            self.volume_bits.store(
                f64::from(volume.clamp(0.0, 1.0)).to_bits(),
                Ordering::Release,
            );
        }
    }

    /// 设置消费速率。范围限制为 0.25x–4x；暂停仍由 `set_playing(false)` 控制。
    pub fn set_playback_rate(&self, rate: f32) {
        if rate.is_finite() {
            self.playback_rate_bits.store(
                f64::from(rate.clamp(0.25, 4.0)).to_bits(),
                Ordering::Release,
            );
        }
    }

    /// 开始新 Seek 代际。回调确认并清除旧队列前，生产端拒绝 PCM。
    pub fn reset_for_seek(&mut self, target_pts_ms: i64) {
        self.base_pts_ms
            .store(target_pts_ms.max(0), Ordering::Release);
        self.played_frames.store(0, Ordering::Release);
        self.resample_phase = 0.0;
        self.epoch.fetch_add(1, Ordering::AcqRel);
    }

    #[must_use]
    pub fn pts_ms(&self) -> i64 {
        let base = self.base_pts_ms.load(Ordering::Acquire);
        if self.acknowledged_epoch.load(Ordering::Acquire) != self.epoch.load(Ordering::Acquire) {
            return base;
        }
        let frames = self.played_frames.load(Ordering::Acquire);
        base.saturating_add(
            (frames.saturating_mul(1000) / u64::from(self.device_spec.sample_rate)) as i64,
        )
    }

    #[must_use]
    pub fn has_failed(&self) -> bool {
        self.backend_failed.load(Ordering::Acquire) || self.write_failed.load(Ordering::Acquire)
    }

    /// 返回设备回调错误；该标志仅由 CPAL 错误回调写入。
    #[must_use]
    pub fn has_backend_failed(&self) -> bool {
        self.backend_failed.load(Ordering::Acquire)
    }

    /// 返回生产端写入环形缓冲区失败；该标志不在实时回调中写入。
    #[must_use]
    pub fn has_write_failed(&self) -> bool {
        self.write_failed.load(Ordering::Acquire)
    }

    /// 是否仍有等待设备播放的 PCM。
    #[must_use]
    pub fn has_queued_audio(&self) -> bool {
        self.queued_samples.load(Ordering::Acquire) > 0
    }
}

#[cfg(all(test, not(miri)))]
mod tests {
    use std::thread;
    use std::time::{Duration, Instant};

    use super::*;
    use cpal::Sample;

    #[test]
    fn ffmpeg_51_center_channel_is_audible_in_stereo_downmix() {
        let mut stereo = Vec::new();
        append_mixed_frame(&[0.0, 0.0, 1.0, 0.0, 0.0, 0.0], 2, &mut stereo);

        assert_eq!(stereo.len(), 2);
        assert!(stereo[0] > 0.0);
        assert_eq!(stereo[0], stereo[1]);
    }

    #[test]
    fn ffmpeg_51_downmix_normalizes_full_scale_mix() {
        let mut stereo = Vec::new();
        append_mixed_frame(&[1.0; 6], 2, &mut stereo);

        assert_eq!(stereo.len(), 2);
        assert!(stereo.iter().all(|sample| (0.0..=1.0).contains(sample)));
    }

    #[test]
    fn integer_output_samples_convert_from_normalized_float() {
        assert_eq!(i16::from_sample(-1.0_f32), i16::MIN);
        assert_eq!(i16::from_sample(1.0_f32), i16::MAX);
        assert_eq!(u16::from_sample(0.0_f32), 1 << 15);
        assert_eq!(u8::from_sample(-1.0_f32), u8::MIN);
        assert_eq!(u8::from_sample(1.0_f32), u8::MAX);
    }

    #[test]
    fn common_integer_device_formats_are_supported() {
        for format in [
            SampleFormat::I8,
            SampleFormat::I16,
            SampleFormat::I24,
            SampleFormat::I32,
            SampleFormat::I64,
            SampleFormat::U8,
            SampleFormat::U16,
            SampleFormat::U24,
            SampleFormat::U32,
            SampleFormat::U64,
            SampleFormat::F32,
            SampleFormat::F64,
        ] {
            assert!(output_format_priority(format).is_some());
        }
    }

    #[test]
    #[ignore = "需要支持 PCM 的系统默认音频设备"]
    fn device_callback_consumes_pcm_and_resets_clock_after_seek() -> Result<(), DeviceAudioError> {
        let mut output = DeviceAudioOutput::open(AudioOutputSpec::default(), 0)?;
        let silence = vec![0.0; 4_800];
        assert_eq!(output.enqueue_samples(&silence), silence.len());
        output.set_playing(true);
        let deadline = Instant::now() + Duration::from_secs(3);
        while output.pts_ms() < 25 {
            assert!(
                Instant::now() < deadline && !output.has_failed(),
                "设备应消费排队的 PCM"
            );
            thread::sleep(Duration::from_millis(5));
        }
        output.set_playing(false);
        output.reset_for_seek(3_000);
        assert_eq!(output.pts_ms(), 3_000);
        Ok(())
    }
}
