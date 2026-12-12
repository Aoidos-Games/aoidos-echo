//! 使用已校验的 SDK 归档验证两个 Worker 的真实进程和 IPC 生命周期。

use std::path::PathBuf;

use echo_ipc::{IPC_ABI_MAJOR, SidecarClient, WorkerKind};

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
        worker.cancellation_handle().cancel();
        worker.shutdown()?;
        assert!(worker.ping(b"closed").is_err(), "{kind:?} 应已关闭 IPC");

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
