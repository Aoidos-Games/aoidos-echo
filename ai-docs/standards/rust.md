# Rust 工程规范

版本、依赖和工具入口见[依赖管理](dependencies.md)与[Cargo 工具链](toolchain.md)，crate 职责见[分层与双进程架构](../architecture/foundation/layering.md)。

## crate 与模块

- 仓库使用 Rust 2024。库 crate 优先使用具名入口（如 `src/core.rs`、`src/ipc.rs`、`src/media.rs`）并在 `[lib] path` 显式指定；仅执行的 crate 使用 `src/main.rs`。
- 模块使用 `module.rs` 声明和同级 `module/` 子目录。优先保持私有可见性，公开类型仅服务实际跨 crate 消费者，避免无职责边界的通用 `utils`。
- 模块和函数用 `snake_case`，类型和 trait 用 `PascalCase`。

## 领域模型、所有权与边界约束

- 不同含义的时间戳（PTS、DTS、毫秒、微秒）、音轨 ID、字幕 ID 与会话代际号使用独立 newtype；有限状态、IPC 消息与播放器命令使用 enum 与具名字段表达。
- **运行时状态与持久化 / IPC DTO 分离**：内部字幕索引（`BTreeMap`）、播放状态机与排序键使用领域私有类型，禁止将公开 `serde` DTO 直接作为核心运行时数据结构；持久化与 IPC 边界通过显式转换函数映射。
- **单一权威校验与清单**：字幕时间轴校验、文件指纹计算、SDK 清单解析与模型目录布局只维护单一权威实现，禁止多处手写副本。
- **生产代码禁止依赖测试资产**：生产模块禁止读取 `fixtures/`、`tests/` 目录下的测试夹具。
- 音频实时回调线程（`cpal`）严禁执行锁竞争、堆分配、文件 I/O 或日志阻塞，统一通过无锁 `ringbuf` 与主控线程交换样本和时钟快照。

## 错误、日志与安全

- 可恢复错误使用结构化 `Result`，区分媒体解码、硬件降级、IPC 通信、模型下载校验、持久化与 I/O 错误。
- **公开错误边界不泄漏第三方类型**：跨 crate 公开错误枚举不得直接暴露 `wgpu`、`cpal`、`slint`、`rusqlite` 等第三方错误类型，应通过私有字段或不透明包装类型收敛；同时 `aoidos-echo` 严禁编写裸 C/C++ FFI 或引入 `cxx`，媒体原生调用统一消费 `aoidos-kit::aoidos-media` 安全抽象。
- 生产路径对 `unwrap`、`expect` 保持 Clippy `deny` 限制，测试可在具体作用域放开。
- Workspace 默认 `unsafe_code = "forbid"`。仅在 `echo-media`（FFmpeg FFI）、`echo-render`（平台零拷贝纹理导入）与 `echo-app`（Windows/macOS 原生毛玻璃句柄）等确需 FFI 的最小模块内允许局部豁免，且每处 `unsafe` 必须附带完整的 `// SAFETY:` 契约说明，并在独立评审中重点核查。
- 路径规范化、目录包含边界与系统标准目录统一复用 `aoidos-kit` 的 `aoidos-platform`，不手写平台分支路径拼接。

## 生命周期与兼容清理

- 优先使用标准库与 `aoidos-platform`。新增外部依赖须按[依赖管理](dependencies.md)审查许可与 feature 图。
- 替换、迁移或清理时，在同一变更移除失效调用、旧着色器、配置键与文档。临时兼容在最窄入口标注 `COMPAT(task NNN; remove-task MMM): 适用范围和原因`。
