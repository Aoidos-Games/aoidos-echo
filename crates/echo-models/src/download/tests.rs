use super::*;

use std::io::{BufRead as _, BufReader};
use std::net::TcpListener;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const FULL: &str = "HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\nabcdef";
const INTERRUPTED: &str = "HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\nabc";
const RESUMED: &str = "HTTP/1.1 206 Partial Content\r\nContent-Length: 3\r\nContent-Range: bytes 3-5/6\r\nConnection: close\r\n\r\ndef";
const SHORT_RANGE: &str = "HTTP/1.1 206 Partial Content\r\nContent-Length: 2\r\nContent-Range: bytes 3-4/6\r\nConnection: close\r\n\r\nde";
const END_RANGE: &str = "HTTP/1.1 206 Partial Content\r\nContent-Length: 1\r\nContent-Range: bytes 5-5/6\r\nConnection: close\r\n\r\nf";
const RANGE_REJECTED: &str = "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Length: 0\r\nContent-Range: bytes */6\r\nConnection: close\r\n\r\n";

struct Fixture {
    dir: PathBuf,
    spec: ModelSpec,
}

impl Fixture {
    fn new(label: &str) -> io::Result<Self> {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "aoidos-echo-download-{label}-{}-{stamp}",
            std::process::id()
        ));
        fs::create_dir(&dir)?;
        Ok(Self {
            dir,
            spec: ModelSpec {
                id: "fixture".into(),
                filename: "fixture.bin".into(),
                repo_path: "fixture/model".into(),
                size_bytes: 6,
                sha256: "bef57ec7f53a6d40beb640a780a639c83bc29ac8a9816f1fc6c5c6dcd93c4721".into(),
                license_note: String::new(),
            },
        })
    }

    fn part(&self) -> PathBuf {
        self.dir
            .join(".downloads")
            .join(format!("{}.part", self.spec.sha256))
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn serve(
    script: &'static [(Option<&'static str>, &'static str)],
) -> io::Result<(ModelMirror, thread::JoinHandle<io::Result<()>>)> {
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    listener.set_nonblocking(true)?;
    let mirror = ModelMirror::CustomBaseUrl(format!("http://{}", listener.local_addr()?));
    let server = thread::spawn(move || {
        for &(expected_range, response) in script {
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut socket = loop {
                match listener.accept() {
                    Ok((socket, _)) => break socket,
                    Err(err)
                        if err.kind() == io::ErrorKind::WouldBlock && Instant::now() < deadline =>
                    {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(err) => return Err(err),
                }
            };
            // Windows 接受的连接可能继承监听器的非阻塞模式。
            socket.set_nonblocking(false)?;
            socket.set_read_timeout(Some(Duration::from_secs(5)))?;
            socket.set_write_timeout(Some(Duration::from_secs(5)))?;
            let mut range = None;
            for line in BufReader::new(&socket).lines() {
                let line = line?;
                if line.is_empty() {
                    break;
                }
                if let Some((name, value)) = line.split_once(':')
                    && name.eq_ignore_ascii_case("range")
                {
                    range = Some(value.trim().to_owned());
                }
            }
            assert_eq!(range.as_deref(), expected_range, "HTTP Range 请求");
            socket.write_all(response.as_bytes())?;
        }
        Ok(())
    });
    Ok((mirror, server))
}

#[test]
fn pauses_during_transfer_and_resume_uses_http_range_from_saved_bytes()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = Fixture::new("pause-range")?;
    let (mirror, server) = serve(&[(None, INTERRUPTED), (Some("bytes=3-"), RESUMED)])?;
    let control = DownloadControl::default();
    let pause_after_first_chunk = control.clone();
    let paused = download_model_with_progress(
        &fixture.spec,
        &mirror,
        &fixture.dir,
        &control,
        move |progress| {
            if progress.received >= 3 {
                pause_after_first_chunk.pause();
            }
        },
    );
    assert!(matches!(paused, Err(DownloadError::Paused { received: 3 })));
    assert_eq!(fs::read(fixture.part())?, b"abc", "暂停时保留已下载字节");

    control.resume();
    let path = download_model(&fixture.spec, &mirror, &fixture.dir)?;
    assert_eq!(fs::read(path)?, b"abcdef");
    server
        .join()
        .map_err(|_| io::Error::other("HTTP 测试服务异常"))??;
    Ok(())
}

#[test]
fn download_lock_rejects_directories_and_distinguishes_contention()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = Fixture::new("lock")?;
    let path = fixture.part().with_extension("lock");
    fs::create_dir_all(&path)?;
    assert!(
        matches!(try_model_download_lock(&path),Err(error) if error.kind()==io::ErrorKind::InvalidInput)
    );
    fs::remove_dir(&path)?;
    let held = aoidos_platform::FileLock::acquire(&path, Duration::ZERO)?;
    let mirror = ModelMirror::CustomBaseUrl("http://127.0.0.1:1".into());
    assert!(matches!(
        download_model(&fixture.spec, &mirror, &fixture.dir),
        Err(DownloadError::Busy)
    ));
    drop(held);
    assert!(try_model_download_lock(&path)?.is_some());
    Ok(())
}

#[test]
fn resumes_interrupted_model_and_reuses_verified_target() -> Result<(), Box<dyn std::error::Error>>
{
    let fixture = Fixture::new("resume")?;
    let (mirror, server) = serve(&[(None, INTERRUPTED), (Some("bytes=3-"), RESUMED)])?;
    let failure = download_model(&fixture.spec, &mirror, &fixture.dir);
    assert!(
        matches!(failure, Err(DownloadError::Transfer { .. })),
        "应报告传输中断，实际：{failure:?}"
    );
    assert_eq!(fs::read(fixture.part())?, b"abc", "中断后保留已接收字节");
    assert!(
        !fixture.spec.local_path(&fixture.dir).exists(),
        "校验前目标文件不可见"
    );

    let path = download_model(&fixture.spec, &mirror, &fixture.dir)?;
    assert_eq!(fs::read(&path)?, b"abcdef", "续传后文件须字节一致");
    assert!(!fixture.part().exists(), "发布后移除暂存文件");
    server
        .join()
        .map_err(|_| io::Error::other("HTTP 测试服务异常"))??;
    assert_eq!(
        download_model(&fixture.spec, &mirror, &fixture.dir)?,
        path,
        "无需重新请求已校验的文件"
    );
    Ok(())
}

#[test]
fn retries_without_range_and_removes_corrupted_part() -> Result<(), Box<dyn std::error::Error>> {
    let mut fixture = Fixture::new("digest")?;
    fixture.spec.sha256.replace_range(..1, "a");
    let part = fixture.part();
    fs::create_dir_all(fixture.dir.join(".downloads"))?;
    fs::write(&part, b"abc")?;
    let (mirror, server) = serve(&[(Some("bytes=3-"), FULL), (None, FULL)])?;
    let failure = download_model(&fixture.spec, &mirror, &fixture.dir);
    server
        .join()
        .map_err(|_| io::Error::other("HTTP 测试服务异常"))??;
    assert!(
        matches!(failure, Err(DownloadError::DigestMismatch { .. })),
        "镜像忽略 Range 后应重新下载并拒绝错误摘要，实际：{failure:?}"
    );
    assert!(!part.exists(), "摘要错误时清理暂存文件");
    assert!(
        !fixture.spec.local_path(&fixture.dir).exists(),
        "拒绝发布错误权重"
    );
    Ok(())
}

#[test]
fn restarts_on_rejected_range_without_overwriting_target() -> Result<(), Box<dyn std::error::Error>>
{
    let fixture = Fixture::new("rejected-range")?;
    fs::create_dir_all(fixture.dir.join(".downloads"))?;
    fs::write(fixture.part(), b"abc")?;
    let (mirror, server) = serve(&[(Some("bytes=3-"), RANGE_REJECTED), (None, FULL)])?;
    let path = download_model(&fixture.spec, &mirror, &fixture.dir)?;
    server
        .join()
        .map_err(|_| io::Error::other("HTTP 测试服务异常"))??;
    assert_eq!(fs::read(&path)?, b"abcdef", "拒绝 Range 时可从头下载");

    fs::write(&path, b"ghijkl")?;
    let failure = download_model(&fixture.spec, &mirror, &fixture.dir);
    assert!(
        matches!(failure, Err(DownloadError::DigestMismatch { .. })),
        "已有同名文件同样须校验，实际：{failure:?}"
    );
    assert_eq!(fs::read(&path)?, b"ghijkl", "保留已有同名文件");
    Ok(())
}

#[test]
fn rejects_concurrent_writers_for_the_same_artifact() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = Fixture::new("busy")?;
    let staging = fixture.dir.join(".downloads");
    fs::create_dir_all(&staging)?;
    let lock = File::create(staging.join(format!("{}.lock", fixture.spec.sha256)))?;
    lock.lock()?;
    fs::write(fixture.part(), b"abc")?;
    let failure = download_model(&fixture.spec, &ModelMirror::HuggingFace, &fixture.dir);
    assert!(
        matches!(failure, Err(DownloadError::Busy)),
        "相同摘要持锁时须报告忙，实际：{failure:?}"
    );
    assert_eq!(fs::read(fixture.part())?, b"abc", "暂存文件留给持锁方");
    Ok(())
}

#[test]
fn retains_progress_after_short_206_response() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = Fixture::new("short-range")?;
    fs::create_dir_all(fixture.dir.join(".downloads"))?;
    fs::write(fixture.part(), b"abc")?;
    let (mirror, server) = serve(&[
        (Some("bytes=3-"), SHORT_RANGE),
        (Some("bytes=5-"), END_RANGE),
    ])?;
    let result = download_model(&fixture.spec, &mirror, &fixture.dir);
    assert!(
        matches!(
            result,
            Err(DownloadError::Incomplete {
                expected: 6,
                received: 5
            })
        ),
        "镜像仅返回部分区间时须报告可续传，实际：{result:?}"
    );
    assert_eq!(fs::read(fixture.part())?, b"abcde", "保留已下载的区间");
    let path = download_model(&fixture.spec, &mirror, &fixture.dir)?;
    assert_eq!(fs::read(path)?, b"abcdef", "从新增偏移继续请求");
    server
        .join()
        .map_err(|_| io::Error::other("HTTP 测试服务异常"))??;
    Ok(())
}
