# 021 — 合并 Dependabot 更新并修复审计

- 状态：`implemented`
- 依赖：[020](020-platform-reuse.md)

## 目标与范围

核对 Dependabot 的 [#29](https://github.com/Aoidos-Games/aoidos-echo/pull/29)、[#30](https://github.com/Aoidos-Games/aoidos-echo/pull/30)、[#31](https://github.com/Aoidos-Games/aoidos-echo/pull/31) 和 [#32](https://github.com/Aoidos-Games/aoidos-echo/pull/32)。保留发布工件名称和归档、合并下载目录、SDK 缓存键与设备输出的 SPSC 契约。每项更新仅在对应 CI 通过后合并。

## 设计与实施

前三项分别更新上传、下载和缓存 Action。[音频输出依赖](../standards/dependencies.md)的 `ringbuf` 在原有版本约束内更新至 0.6.1。#32 的[审计日志](https://github.com/Aoidos-Games/aoidos-echo/actions/runs/52868702855/job/163668593757)还列出旧锁文件中的三份公告。

- [RUSTSEC-2026-0724](https://rustsec.org/advisories/RUSTSEC-2026-0724.html) 和 [RUSTSEC-2026-0740](https://rustsec.org/advisories/RUSTSEC-2026-0740.html) 由 `zbus` 5.19.2 覆盖，配套更新 `zbus_macros` 5.19.2。
- [RUSTSEC-2026-0741](https://rustsec.org/advisories/RUSTSEC-2026-0741.html) 由 `zvariant` 5.15.2 覆盖，配套更新 `zvariant_utils` 4.2.1。保留既有 Windows 依赖选择与审计规则。

## 验收与验证

- #29 至 #31 的常规 PR CI 各有 24 项通过。条件跳过的标签发布与 Nightly 原生任务未实跑。
- #32 使用 Rust 1.100.1 在 Windows 执行 `cargo dependency-audit`，公告、许可证、来源和禁用项均通过。传递依赖存在多版本和 `field-offset` 0.3.6 撤回警告。
- #32 同一工作树的 `cargo quality` 通过。默认软件队列与设备输出构建均通过，设备输出测试 7 项通过、1 项需要物理声卡的测试跳过。

## 结果与剩余项

分领域只读检查使用 `gpt-6.1-terra`（medium），覆盖工作流、权限、音频接口和依赖。已修复 `ringbuf` 规范链接与锁文件不一致的问题。四项均经 `gpt-6.2-sol`（medium）独立终审。#32 补查三份公告和修复后的锁文件，已按终审建议区分公告涉及的依赖与配套宏，未发现新的行为问题。未验证物理声卡、Linux D-Bus 运行时与真实标签发布。
