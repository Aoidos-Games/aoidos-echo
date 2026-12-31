//! 使用已校验的 SDK 归档验证两个 Worker 的真实进程和 IPC 生命周期。

use std::path::PathBuf;

use echo_ipc::{IPC_ABI_MAJOR, IpcError, MAX_PAYLOAD_BYTES, SidecarClient, WorkerKind};

#[test]
#[ignore = "需要从正式 SDK 安装的 ASR 与 LLM Worker"]
fn sdk_workers_handshake_cancel_and_restart() -> Result<(), Box<dyn std::error::Error>> {
    for (kind, variable) in [
        (WorkerKind::Asr, "AOIDOS_TEST_ASR_WORKER"),
        (WorkerKind::Llm, "AOIDOS_TEST_LLM_WORKER"),
    ] {
        let binary = std::env::var_os(variable)
            .map(PathBuf::from)
            .ok_or_else(|| format!("缺少 {variable}"))?;

        let mut worker = SidecarClient::spawn(kind, &binary)?;
        verify_session(&mut worker, kind)?;
        // 超限请求不得写入传输管道，也不能中断当前已握手的会话。
        let oversized = vec![0_u8; MAX_PAYLOAD_BYTES + 1];
        assert!(matches!(
            worker.ping(&oversized),
            Err(IpcError::PayloadTooLarge(size)) if size == oversized.len()
        ));
        let (reply, bytes) = match kind {
            WorkerKind::Asr => {
                let samples = vec![0.0_f32; MAX_PAYLOAD_BYTES / size_of::<f32>() + 1];
                (
                    worker.send_audio_pcm_16k(&samples),
                    std::mem::size_of_val(samples.as_slice()),
                )
            }
            WorkerKind::Llm => (worker.send_translate_batch(&oversized), oversized.len()),
        };
        assert!(
            matches!(reply, Err(IpcError::PayloadTooLarge(size)) if size == bytes),
            "{kind:?} {reply:?}"
        );
        assert_eq!(worker.ping(b"still-alive")?, b"still-alive");
        worker.cancellation_handle().cancel();
        worker.shutdown()?;
        for nonce in [b"closed".as_slice(), oversized.as_slice()] {
            assert!(
                matches!(
                    worker.ping(nonce),
                    Err(IpcError::Io(error)) if error.kind() == std::io::ErrorKind::BrokenPipe
                ),
                "{kind:?} 应先报告已关闭 IPC，载荷长度 {}",
                nonce.len()
            );
        }

        let mut replacement = SidecarClient::spawn(kind, &binary)?;
        verify_session(&mut replacement, kind)?;
        replacement.shutdown()?;
        replacement.shutdown()?;
    }
    Ok(())
}

fn verify_session(
    worker: &mut SidecarClient,
    kind: WorkerKind,
) -> Result<(), Box<dyn std::error::Error>> {
    let hello = worker.hello()?;
    assert!(
        hello.contains(&format!("\"abi_major\":{IPC_ABI_MAJOR},")),
        "{kind:?} 返回的 ABI 不匹配：{hello}"
    );
    let nonce = b"echo-sdk-worker-lifecycle";
    assert_eq!(worker.ping(nonce)?, nonce, "{kind:?} 心跳载荷应完整返回");
    Ok(())
}
