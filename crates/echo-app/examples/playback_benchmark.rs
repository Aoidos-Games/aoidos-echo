//! 以实际播放控制器测量软件合成、音频时钟和暂停 Seek 的耗时。

use std::collections::BTreeSet;
use std::hint::black_box;
use std::path::Path;
use std::process::ExitCode;
use std::thread;
use std::time::{Duration, Instant};

use echo_app::PlayerController;

const USAGE: &str = "\
用法：
  playback_benchmark <视频> <sync|background> play <间隔-ms> <轮数> <时长-ms> <总帧数>
  playback_benchmark <视频> <sync|background> seek <组数> <时长-ms> <最大帧间隔-ms>";
const MAX_MEDIA_DURATION_MS: u64 = 24 * 60 * 60 * 1_000;
const MAX_ROUNDS: u64 = 1_000;
const MAX_TICK_SAMPLES: u64 = 1_000_000;
const MAX_TICK_MS: u64 = 250;

#[derive(Default)]
struct Samples(Vec<Duration>);

impl Samples {
    fn report(&mut self, name: &str) {
        self.0.sort_unstable();
        let percentile = |p: usize| {
            let count = self.0.len();
            let rank = count / 100 * p + (count % 100 * p).div_ceil(100);
            self.0[rank - 1].as_secs_f64() * 1_000.0
        };
        print!(
            " {name}_n={} {name}_p95_ms={:.3} {name}_p99_ms={:.3}",
            self.0.len(),
            percentile(95),
            percentile(99)
        );
    }
}

fn check_media(player: &PlayerController) -> Result<(), String> {
    if let Some(error) = player
        .playback_error()
        .or_else(|| player.pipeline_fallback_reason())
    {
        return Err(error.to_owned());
    }
    Ok(())
}

fn step(player: &mut PlayerController, delta_ms: i64) -> Result<Option<i64>, String> {
    player.step_playback_with(delta_ms, 320, 180, |composer, frame, overlay| {
        black_box(composer.compose(frame, overlay)?);
        Ok(frame.pts.as_millis())
    })
}

fn preview(player: &mut PlayerController, interval: Duration) -> Result<i64, String> {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if let Some(pts) = step(player, 0)? {
            return Ok(pts);
        }
        check_media(player)?;
        if Instant::now() >= deadline {
            return Err("等待首帧超时".into());
        }
        thread::sleep(interval);
    }
}

fn open(path: &Path, background: bool) -> Result<(PlayerController, i64), String> {
    let mut player = PlayerController::new();
    if background {
        player.enable_background_decode();
    }
    player.open_video(path.to_path_buf());
    check_media(&player)?;
    let first = preview(&mut player, Duration::from_millis(1))?;
    check_media(&player)?;
    Ok((player, first))
}

fn play(
    path: &Path,
    background: bool,
    interval_ms: u64,
    rounds: usize,
    media_duration_ms: u64,
    expected_frames: usize,
) -> Result<(), String> {
    let total_frames = rounds
        .checked_mul(expected_frames)
        .ok_or("轮数与总帧数的乘积超出范围")?;
    let run_duration_ms = media_duration_ms + 350;
    // 每轮按最短允许间隔运行，预先限制计时样本的内存占用。
    let planned_ticks = run_duration_ms.div_ceil(interval_ms) + 1;
    if planned_ticks.saturating_mul(rounds as u64) > MAX_TICK_SAMPLES {
        return Err(format!("计时样本数最多为 {MAX_TICK_SAMPLES}"));
    }

    let mut tick = Samples::default();
    let mut interval = Samples::default();
    let mut unique_presented = 0;
    let mut stagnant = 0;
    let mut over_tick_budget = 0;
    let run_duration = Duration::from_millis(run_duration_ms);
    let tail_ms = i64::try_from(media_duration_ms.saturating_sub(150)).unwrap_or(i64::MAX);
    let tick_budget = Duration::from_millis(interval_ms);

    for _ in 0..rounds {
        let (mut player, first) = open(path, background)?;
        let start = Instant::now();
        let mut clock_origin = start;
        let mut last_start = start;
        let mut next = start
            .checked_add(tick_budget)
            .ok_or("间隔超出系统时钟范围")?;
        let mut presented = BTreeSet::from([first]);
        while last_start.duration_since(start) < run_duration {
            thread::sleep(next.saturating_duration_since(Instant::now()));
            let begin = Instant::now();
            let elapsed = begin.duration_since(last_start);
            // 保留亚毫秒余量，与桌面播放定时器的推进方式一致。
            let elapsed_ms =
                i64::try_from(begin.duration_since(clock_origin).as_millis()).unwrap_or(i64::MAX);
            clock_origin += Duration::from_millis(elapsed_ms as u64);
            let old_pts = player.pts_ms();
            if let Some(pts) = step(&mut player, elapsed_ms)? {
                presented.insert(pts);
            }
            let work = begin.elapsed();
            if work > tick_budget {
                over_tick_budget += 1;
            }
            if old_pts < tail_ms && player.pts_ms() == old_pts {
                stagnant += 1;
            }
            interval.0.push(elapsed);
            tick.0.push(work);
            last_start = begin;
            next = begin
                .checked_add(tick_budget)
                .ok_or("间隔超出系统时钟范围")?;
        }
        check_media(&player)?;
        unique_presented += presented.len();
    }

    // 收到的不同 PTS 数量用于比较慢消费者。设备回调欠载需单独测量。
    print!(
        "play interval_ms={interval_ms} rounds={rounds} observed={unique_presented}/{total_frames} clock_nonadvance_ticks={stagnant} over_tick_budget={over_tick_budget}"
    );
    tick.report("tick");
    interval.report("interval");
    println!();
    Ok(())
}

fn seek(
    path: &Path,
    background: bool,
    count: usize,
    media_duration_ms: u64,
    frame_period_ms: u64,
) -> Result<(), String> {
    let (mut player, _) = open(path, background)?;
    player.toggle_play_pause();

    // 用万分比覆盖片头及片中，避开可能缺少可呈现视频帧的片尾。
    let positions = [485, 3250, 5750, 2900, 6900, 4550, 165, 7650, 3900, 2200];
    let targets = positions.map(|fraction| {
        let scaled = u128::from(media_duration_ms) * fraction / 10_000;
        i64::try_from(scaled).unwrap_or(i64::MAX)
    });
    let margin = i64::try_from(frame_period_ms).unwrap_or(i64::MAX);
    let mut calls = Samples::default();
    let mut first_frames = Samples::default();
    let mut bursts = Samples::default();

    for index in 0..count {
        let burst_start = Instant::now();
        let mut requested_at = burst_start;
        let mut target = 0;
        for offset in 0..3 {
            target = targets[(index % targets.len() + offset * 3) % targets.len()];
            requested_at = Instant::now();
            black_box(player.seek_ms(target));
            calls.0.push(requested_at.elapsed());
            check_media(&player)?;
        }

        let pts = preview(&mut player, Duration::from_millis(33))?;
        first_frames.0.push(requested_at.elapsed());
        bursts.0.push(burst_start.elapsed());
        if !(target - 20..=target.saturating_add(margin)).contains(&pts) {
            return Err(format!(
                "最终 Seek 目标为 {target} ms，返回帧 PTS 为 {pts} ms"
            ));
        }
    }

    print!("seek bursts={count}");
    calls.report("call");
    first_frames.report("final_request_to_frame");
    bursts.report("burst_to_frame");
    println!();
    Ok(())
}

fn bounded(raw: &str, name: &str, max: u64) -> Result<u64, String> {
    raw.parse::<u64>()
        .ok()
        .filter(|value| (1..=max).contains(value))
        .ok_or_else(|| format!("{name}须为 1 至 {max} 的整数"))
}

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.len() == 1 && args[0] == "--help" {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &[std::ffi::OsString]) -> Result<(), String> {
    let [path, mode, arguments @ ..] = args else {
        return Err(USAGE.into());
    };
    let background = match mode.to_str() {
        Some("sync") => false,
        Some("background") => true,
        _ => return Err(USAGE.into()),
    };
    let arguments = arguments
        .iter()
        .map(|arg| arg.to_str().ok_or(USAGE))
        .collect::<Result<Vec<_>, _>>()?;
    let path = Path::new(path);
    let filename = path.file_name().ok_or("缺少媒体文件名")?;
    print!(
        "file={} mode={} ",
        filename.to_string_lossy(),
        mode.to_string_lossy()
    );

    match arguments.as_slice() {
        ["play", interval, rounds, duration, frames] => play(
            path,
            background,
            bounded(interval, "间隔", MAX_TICK_MS)?,
            bounded(rounds, "轮数", MAX_ROUNDS)? as usize,
            bounded(duration, "时长", MAX_MEDIA_DURATION_MS)?,
            bounded(frames, "总帧数", usize::MAX as u64)? as usize,
        ),
        ["seek", rounds, duration, frame_period] => seek(
            path,
            background,
            bounded(rounds, "组数", MAX_ROUNDS)? as usize,
            bounded(duration, "时长", MAX_MEDIA_DURATION_MS)?,
            bounded(frame_period, "最大帧间隔", MAX_MEDIA_DURATION_MS)?,
        ),
        _ => Err(USAGE.into()),
    }
}
