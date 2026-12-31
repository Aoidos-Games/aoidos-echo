# 022 — 同步双 Kit、Rust 1.101 与分级 CI

- 状态：`implemented`
- 依赖：[021](021-dependabot-updates.md)

## 目标与范围

同步 [aoidos-kit](https://github.com/Aoidos-Games/aoidos-kit/commit/e0ba4793778c3f6b6a14eab987b8ae8ceb36058d) 和 [yuki-kit](https://github.com/Yuki-Nagori/yuki-kit/commit/062d71e5af5fd088141829ed5a54e9a0571c85ff)，升级 Rust 1.101.0。保持 SDK 锁、双 Sidecar 隔离和无头 CLI 依赖边。降低局部改动的验证成本，无法判断范围时执行全量。

## 设计与实施

- [工具链](../standards/toolchain.md) 保留既有入口。调度器消费 `yuki-xtask`，将本仓策略、Miri 与验证调度分开。全量验证一次读取已解析的锁定依赖图，独立指定包时只读取工作区元数据。分层检查同时核对原生包真实名称。
- [CI](../standards/ci.md) 使用 Kit 的路径规划和共享 Actions。参考 Caret 的按负载分池与成功后保存做法。普通 PR 仅对选中的库运行 `--quick`，通过缩短纯测试输入减少解释执行量。生产指纹仍以 64 KiB 采样，保留短文件、头尾重叠和游标语义。
- 新 Kit 的 `Staging` 只管理暂存目录。SDK 和发行包在各自的锁下复用[目录替换](../../crates/xtask/src/publish.rs)。发布前复核输出归属，候选目录切换失败时恢复旧树。若恢复失败，错误提示保留在暂存树外的备份位置。两次重命名之间目录可能短暂缺失。进程中断后按输出路径恢复，规则见[打包入口](../standards/toolchain.md#cargo-入口)。
- 同步 [依赖约束](../standards/dependencies.md)，将已撤回的 `field-offset` 0.3.6 升至 0.3.8，保持其余 Windows 依赖选择。适配 `HwAccelPolicy` 的复制语义、队列常量查询和新版 Clippy。

## 验收与验证

- 覆盖桌面、协议及消费者、混合改动、纯文档、hooks、未知文件、缺失基线和强制全量。拒绝无效包和重复参数。
- 检查已有输出、替换中断、旧树恢复、发布前归属变化。失败路径不得覆盖用户文件。

| Windows x64 验证 | 结果 |
| --- | --- |
| `sccache` 0.23.0 本地冷、热构建 | 两份空目标目录、关闭增量、128 MiB 池，重启缓存服务后重建 `echo-render`，可缓存请求中 8/12 命中，无缓存错误。单次 4.355 s 和 2.851 s，不作为远程性能保证 |
| 共享缓存脚本 | 复核选包与同池回退键，PR、精确命中和非默认分支不发布，`main` 的推送、定时及手动事件允许保存新快照 |
| `actionlint` 1.7.12、`git diff HEAD --check` 和文档相对链接 | 通过 |
| `cargo quality`、`cargo verify-changed --base main` | 两次均为 158 项通过、6 项按门控忽略，含 Clippy、分层和 hooks |
| `cargo dependency-audit` | 公告、禁用项、许可、来源均通过，保留传递依赖多版本警告 |
| `cargo ub-check --isolated` 和 `--quick` | 8 个库，完整和快速模式各 51 项通过，逐项比对名称相同。另用 `--quick --packages=echo-ipc,echo-inference,echo-cli` 验证只运行这三个库的 16 项测试 |
| `cargo tree --locked --all-features -e normal,build` | 独立 CLI 无 GUI、设备输出或渲染依赖，两个入口均未发现静态 AI、Skia 或工程调度依赖。桌面与独立 CLI 的 `--version` 以及独立 CLI 的 `models` 通过 |
| `bash .github/ci/native-sdk-smoke.sh win-x64` | 双 Worker 自检、SDK IPC 和原生播放共 29 项通过、4 项按门控忽略 |
| `cargo xtask package --target win-x64` | 本机重新组装并替换旧包，两个启动器及 Worker 自检通过。两份清单各 1,007 个文件的 SHA-256 均匹配，包括两个 Kit 的锁定许可 |

## 结果与剩余项

CI 迁移由 `gpt-6-luna`（medium）协助实施，主代理集成选测、隔离工具链、目录切换和兼容调整。三个 `gpt-6.1-terra`（medium）分领域只读检查覆盖工作流与缓存、依赖与夹具、SDK 与打包。评审发现随机备份名无法用于下次启动恢复。已改用输出目录对应的固定备份名，并加入中断、归属不明、同名冲突和多输出路径回归，首次复验 `xtask` 21 项通过。

`gpt-6.2-sol`（medium）独立终审发现固定备份名可能碰到另一份正常发行包，这是修复后引入的问题。现用独占恢复目录记录目标名，核对目录内容及旧包标记，并为跨检出写入增加输出锁。终审还发现分层检查遗漏同为 L6 的 `xtask`，已恢复仅 `echo-app` 可直接依赖 UI 引擎的约束，并修正旧文档的“原子解压”描述。新增三项回归覆盖同名合法包、并发恢复和 L6 白名单。复核还发现写入或清退恢复记录过程中退出会留下不完整标记，已改为整目录移入和移出，补测两段中断和构建期间的目录冲突。再次复核发现相邻输出可能同时占用对方的恢复路径。已将文件锁扩大到共同父目录，并用目标路径和恢复路径分别验证锁竞争。

终审代理复核完整差异后未发现未决阻断项。最终版本再次通过上表的两项质量入口与 Windows 打包校验。尚未验证跨平台发行包和真实标签发布。后续打包、IPC、字幕和渲染优化独立验收。
