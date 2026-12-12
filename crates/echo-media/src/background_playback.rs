//! 桌面播放解码线程。请求和响应只允许一个在途批次，UI 独占待播放队列。

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError};

use aoidos_media::{AudioPcmChunk, MediaError, MediaInfo, Pts, VideoFrame};

use crate::PlaybackPipeline;
use crate::pipeline::SeekPreroll;

#[derive(Debug, Clone, Copy)]
pub(crate) struct ReadCapacity {
    pub video: usize,
    pub audio: usize,
}

pub(crate) struct DecodedPlayback {
    pub video: VecDeque<VideoFrame>,
    pub audio: VecDeque<AudioPcmChunk>,
    pub video_eof: bool,
    pub audio_eof: bool,
}

struct ReadRequest {
    generation: u64,
    seek: Option<SeekRequest>,
    capacity: ReadCapacity,
}

struct SeekRequest {
    target: Pts,
    video_floor: Option<Pts>,
}

enum Event {
    Opened(MediaInfo, Option<String>),
    Decoded(u64, Result<DecodedPlayback, MediaError>),
    OpenFailed(MediaError),
}

pub(crate) struct BackgroundPlayback {
    requests: SyncSender<ReadRequest>,
    events: Receiver<Event>,
    generation: Arc<AtomicU64>,
    pending_seek: Option<SeekRequest>,
    in_flight: bool,
    opening: bool,
    info: MediaInfo,
    fallback_reason: Option<String>,
}

impl BackgroundPlayback {
    pub fn spawn(
        open: impl FnOnce() -> Result<PlaybackPipeline, MediaError> + Send + 'static,
    ) -> Result<Self, MediaError> {
        let (requests, worker_requests) = mpsc::sync_channel(1);
        let (worker_events, events) = mpsc::sync_channel(1);
        let generation = Arc::new(AtomicU64::new(0));
        let worker_generation = Arc::clone(&generation);
        // 解码器在该线程中创建与释放。丢弃管线时不等待卡在系统调用中的线程。
        std::thread::Builder::new()
            .name("echo-playback-decode".into())
            .spawn(move || run_worker(open, worker_requests, worker_events, &worker_generation))?;
        Ok(Self {
            requests,
            events,
            generation,
            pending_seek: None,
            in_flight: false,
            opening: true,
            info: MediaInfo::default(),
            fallback_reason: None,
        })
    }

    pub fn info(&self) -> &MediaInfo {
        &self.info
    }

    pub fn fallback_reason(&self) -> Option<&str> {
        self.fallback_reason.as_deref()
    }

    pub const fn is_opening(&self) -> bool {
        self.opening
    }

    pub fn seek(&mut self, target: Pts, video_floor: Option<Pts>) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.pending_seek = Some(SeekRequest {
            target,
            video_floor,
        });
    }

    pub fn receive(&mut self) -> Result<Option<DecodedPlayback>, MediaError> {
        match self.events.try_recv() {
            Ok(Event::Opened(info, fallback_reason)) => {
                self.info = info;
                self.fallback_reason = fallback_reason;
                self.opening = false;
                Ok(None)
            }
            Ok(Event::Decoded(generation, decoded)) => {
                self.in_flight = false;
                if generation != self.generation.load(Ordering::Acquire) {
                    return Ok(None);
                }
                decoded.map(Some)
            }
            Ok(Event::OpenFailed(error)) => Err(error),
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => Err(worker_stopped()),
        }
    }

    pub fn request(&mut self, capacity: ReadCapacity) -> Result<(), MediaError> {
        if self.opening
            || self.in_flight
            || (self.pending_seek.is_none() && capacity.video == 0 && capacity.audio == 0)
        {
            return Ok(());
        }
        self.requests
            .try_send(ReadRequest {
                generation: self.generation.load(Ordering::Acquire),
                seek: self.pending_seek.take(),
                capacity,
            })
            .map_err(|_| worker_stopped())?;
        self.in_flight = true;
        Ok(())
    }
}

impl Drop for BackgroundPlayback {
    fn drop(&mut self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
    }
}

fn run_worker(
    open: impl FnOnce() -> Result<PlaybackPipeline, MediaError>,
    requests: Receiver<ReadRequest>,
    events: SyncSender<Event>,
    generation: &AtomicU64,
) {
    let mut pipeline = match open() {
        Ok(pipeline) => pipeline,
        Err(error) => {
            let _ = events.try_send(Event::OpenFailed(error));
            return;
        }
    };
    if events
        .try_send(Event::Opened(
            pipeline.info().clone(),
            pipeline.fallback_reason().map(str::to_owned),
        ))
        .is_err()
    {
        return;
    }

    let mut preroll = SeekPreroll::default();
    while let Ok(request) = requests.recv() {
        let is_current = || generation.load(Ordering::Acquire) == request.generation;
        let decoded = (|| {
            if is_current()
                && let Some(seek) = request.seek
            {
                pipeline.seek(seek.target)?;
                preroll = SeekPreroll::new(seek.target, seek.video_floor);
            }
            pipeline.read_background_batch(request.capacity, &mut preroll, is_current)
        })();
        if events
            .try_send(Event::Decoded(request.generation, decoded))
            .is_err()
        {
            break;
        }
    }
}

fn worker_stopped() -> MediaError {
    MediaError::DecodeFailed("后台播放解码线程已停止".into())
}
