//! `echo-audio`：L2 音频输出与主同步时钟适配层。
//!
//! - 提供固定容量、零堆分配消费路径的 [`AudioRingBuffer`]，适配实时音频回调约束；
//! - 通过 [`AudioEngine`] 根据已消费采样帧数单调推进 [`echo_core::AudioMasterClock`]；
//! - 严格遵守 L2 隔离：不依赖其他 L2 crate，不引入 `unsafe` 代码。

use std::sync::{Arc, Mutex};

use echo_core::{AudioMasterClock, PlaybackState};

#[cfg(feature = "device-output")]
mod device_output;
#[cfg(feature = "device-output")]
pub use device_output::{DeviceAudioError, DeviceAudioOutput};

/// 音频输出流参数。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioOutputSpec {
    pub sample_rate: u32,
    pub channels: u16,
}

impl Default for AudioOutputSpec {
    fn default() -> Self {
        Self {
            sample_rate: 48_000,
            channels: 2,
        }
    }
}

/// 固定容量 `f32` PCM 环形缓冲区，消费路径零堆分配、零锁阻塞。
#[derive(Debug)]
pub struct AudioRingBuffer {
    storage: Vec<f32>,
    read_pos: usize,
    write_pos: usize,
    len: usize,
}

impl AudioRingBuffer {
    /// 预分配容量为 `capacity` 个 `f32` 采样的环形缓冲（最小为 1）。
    #[must_use]
    pub fn with_capacity(capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self {
            storage: vec![0.0; cap],
            read_pos: 0,
            write_pos: 0,
            len: 0,
        }
    }

    #[must_use]
    pub fn capacity(&self) -> usize {
        self.storage.len()
    }

    #[must_use]
    pub const fn len(&self) -> usize {
        self.len
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[must_use]
    pub fn available_write(&self) -> usize {
        self.storage.len().saturating_sub(self.len)
    }

    /// 推入尽可能多的交错 `f32` 采样，返回实际写入数量。
    pub fn push_slice(&mut self, input: &[f32]) -> usize {
        let to_write = input.len().min(self.available_write());
        let cap = self.storage.len();
        for &sample in &input[..to_write] {
            self.storage[self.write_pos] = sample;
            self.write_pos = (self.write_pos + 1) % cap;
        }
        self.len += to_write;
        to_write
    }

    /// 供音频输出回调拉取采样并施加线性增益；缓冲不足时自动补零静音，绝不阻塞。
    pub fn pop_into(&mut self, output: &mut [f32], gain: f32) -> usize {
        let to_read = output.len().min(self.len);
        let cap = self.storage.len();
        let clamped_gain = if gain.is_finite() {
            gain.clamp(0.0, 2.0)
        } else {
            0.0
        };

        for slot in &mut output[..to_read] {
            *slot = (self.storage[self.read_pos] * clamped_gain).clamp(-1.0, 1.0);
            self.read_pos = (self.read_pos + 1) % cap;
        }
        output[to_read..].fill(0.0);
        self.len -= to_read;
        to_read
    }

    /// Seek 或停止时清空残留音频缓冲，避免旧位置爆音。
    pub fn clear(&mut self) {
        self.read_pos = 0;
        self.write_pos = 0;
        self.len = 0;
    }
}

/// 音频输出引擎与主时钟同步驱动器。
#[derive(Debug)]
pub struct AudioEngine {
    spec: AudioOutputSpec,
    ring: AudioRingBuffer,
    volume: f32,
    muted: bool,
    elapsed_ms_acc: f64,
    base_pts_ms: i64,
}

impl AudioEngine {
    /// 创建音频输出引擎（默认预分配 1 秒交错 PCM 缓冲）。
    #[must_use]
    pub fn new(spec: AudioOutputSpec) -> Self {
        let cap = (spec.sample_rate as usize)
            .saturating_mul(usize::from(spec.channels.max(1)))
            .max(1024);
        Self {
            spec,
            ring: AudioRingBuffer::with_capacity(cap),
            volume: 1.0,
            muted: false,
            elapsed_ms_acc: 0.0,
            base_pts_ms: 0,
        }
    }

    #[must_use]
    pub const fn spec(&self) -> AudioOutputSpec {
        self.spec
    }

    #[must_use]
    pub const fn volume(&self) -> f32 {
        self.volume
    }

    #[must_use]
    pub const fn is_muted(&self) -> bool {
        self.muted
    }

    pub fn set_volume(&mut self, volume: f32) {
        if volume.is_finite() {
            self.volume = volume.clamp(0.0, 1.0);
        }
    }

    pub fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
    }

    /// 返回环形缓冲当前剩余可写入的 `f32` 采样槽位数。
    #[must_use]
    pub fn available_write(&self) -> usize {
        self.ring.available_write()
    }

    /// 写入解码后的交错 `f32` PCM 采样。
    pub fn enqueue_samples(&mut self, samples: &[f32]) -> usize {
        self.ring.push_slice(samples)
    }

    /// 响应 Seek：清空音频缓冲并将主时钟基准重置到目标毫秒位置。
    pub fn reset_for_seek(&mut self, target_pts_ms: i64) {
        self.ring.clear();
        self.elapsed_ms_acc = 0.0;
        self.base_pts_ms = target_pts_ms.max(0);
    }

    /// 模拟或驱动一次实时音频设备回调：填充输出缓冲并推进 [`AudioMasterClock`]。
    pub fn render_callback(&mut self, output: &mut [f32], clock: &mut AudioMasterClock) -> usize {
        if clock.state() != PlaybackState::Playing {
            output.fill(0.0);
            return 0;
        }

        let gain = if self.muted { 0.0 } else { self.volume };
        let samples_read = self.ring.pop_into(output, gain);
        let ch = u64::from(self.spec.channels.max(1));
        let frames_read = (samples_read as u64) / ch;

        if self.spec.sample_rate > 0 {
            // 按当前倍速增量累加，避免中途变速导致历史已播放时间跳变
            let delta_ms = (frames_read as f64) * 1000.0 / f64::from(self.spec.sample_rate)
                * f64::from(clock.playback_rate());
            self.elapsed_ms_acc += delta_ms;
            clock.advance_to(
                self.base_pts_ms
                    .saturating_add(self.elapsed_ms_acc.round() as i64),
            );
        }

        samples_read
    }
}

/// 跨线程实时音频输出桥接器（供 `cpal` 等音频设备回调非阻塞消费）。
///
/// 回调路径使用 `try_lock`，在锁竞争时直接输出静音而不阻塞音频线程。
#[derive(Debug, Clone)]
pub struct SharedAudioBridge {
    inner: Arc<Mutex<AudioEngine>>,
}

impl SharedAudioBridge {
    #[must_use]
    pub fn new(spec: AudioOutputSpec) -> Self {
        Self {
            inner: Arc::new(Mutex::new(AudioEngine::new(spec))),
        }
    }

    pub fn enqueue_samples(&self, samples: &[f32]) -> usize {
        self.inner
            .lock()
            .map_or(0, |mut guard| guard.enqueue_samples(samples))
    }

    pub fn reset_for_seek(&self, target_pts_ms: i64) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.reset_for_seek(target_pts_ms);
        }
    }

    pub fn set_volume(&self, volume: f32) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.set_volume(volume);
        }
    }

    pub fn set_muted(&self, muted: bool) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.set_muted(muted);
        }
    }

    #[must_use]
    pub fn is_muted(&self) -> bool {
        self.inner.lock().is_ok_and(|guard| guard.is_muted())
    }

    /// 非阻塞实时音频回调：若无法立即获取锁则输出全零静音，绝不阻塞实时线程。
    pub fn render_callback_nonblocking(
        &self,
        output: &mut [f32],
        clock: &mut AudioMasterClock,
    ) -> usize {
        if let Ok(mut guard) = self.inner.try_lock() {
            guard.render_callback(output, clock)
        } else {
            output.fill(0.0);
            0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_buffer_wraps_and_zero_fills_on_underrun() {
        let mut ring = AudioRingBuffer::with_capacity(4);
        assert_eq!(ring.push_slice(&[0.2, 0.4, 0.6]), 3);
        let mut out = [9.0_f32; 2];
        assert_eq!(ring.pop_into(&mut out, 0.5), 2);
        assert!((out[0] - 0.1).abs() < 1e-6);
        assert!((out[1] - 0.2).abs() < 1e-6);

        // 触发回绕写入
        assert_eq!(ring.push_slice(&[0.8, 1.0, 0.5]), 3);
        let mut drain = [9.0_f32; 6];
        assert_eq!(ring.pop_into(&mut drain, 1.0), 4);
        assert_eq!(drain[4], 0.0);
        assert_eq!(drain[5], 0.0);
        assert!(ring.is_empty());
    }

    #[test]
    fn audio_engine_advances_master_clock_and_resets_on_seek() {
        let spec = AudioOutputSpec {
            sample_rate: 1_000,
            channels: 2,
        };
        let mut engine = AudioEngine::new(spec);
        let mut clock = AudioMasterClock::new();
        clock.play();

        // 100 帧立体声 = 200 采样 = 100ms（1.0x）
        let samples = vec![0.5_f32; 200];
        assert_eq!(engine.enqueue_samples(&samples), 200);

        let mut out = vec![0.0_f32; 200];
        assert_eq!(engine.render_callback(&mut out, &mut clock), 200);
        assert_eq!(clock.pts_ms(), 100);

        // Seek 至 5000ms 并验证静音状态输出全零
        let _ = clock.seek(5_000);
        engine.reset_for_seek(5_000);
        engine.set_muted(true);
        assert_eq!(engine.enqueue_samples(&samples), 200);
        assert_eq!(engine.render_callback(&mut out, &mut clock), 200);
        assert!(out.iter().all(|&s| s == 0.0));
        assert_eq!(clock.pts_ms(), 5_100);
    }

    #[test]
    fn shared_audio_bridge_runs_nonblocking_callback() {
        let bridge = SharedAudioBridge::new(AudioOutputSpec {
            sample_rate: 1_000,
            channels: 2,
        });
        let mut clock = AudioMasterClock::new();
        clock.play();
        assert_eq!(bridge.enqueue_samples(&vec![0.25_f32; 100]), 100);
        let mut out = vec![0.0_f32; 100];
        assert_eq!(
            bridge.render_callback_nonblocking(&mut out, &mut clock),
            100
        );
        assert_eq!(clock.pts_ms(), 50);
    }
}
