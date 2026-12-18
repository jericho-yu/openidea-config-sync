# 配置同步实现计划

## Context

把现有原型推进为可构建、可测试的 OpenIDEA 配置同步插件。同步全局 `settings.toml` 和可选项目 `.openidea/settings.toml`，使用 GET/POST 快照 API 与 `revision` 乐观锁。新增默认关闭的自动备份，默认每 60 分钟执行，可设置为最短 1 分钟；只有内容变化才上传，冲突或认证失败时停止，不自动覆盖。

当前目录不是 Git 仓库，因此本计划不创建提交或分支。

## Approach

按测试驱动开发拆分设置、敏感 TOML 和同步流程。继续固定 `openidea-plugin v0.1.61`，网络、TLS、钥匙串使用宿主能力。Bearer 凭证通过请求头中的 `{{secret:token}}` 引用，不让插件读取明文。

SDK 只能对凭证做原样替换，不能把 `username:password` 编码成标准 Basic Auth 所需的 Base64；下一 nightly 也未增加此能力。保留 Bearer 为当前可用认证方式，在管理设置与文档中明确 Basic Auth 需要宿主支持后再启用，不发送非标准认证头。

自动备份使用 manifest `activation = ["on-schedule:60"]` 和 `Event::Scheduled`。每分钟读取设置，根据上次成功尝试的分钟计数决定是否执行；只读比较本地快照和 `SYNCED_KEY`，变化时才发送 POST。无项目上下文的定时回调恢复上次同步的项目文件，避免全量快照误删远端项目设置。失败通知按错误类别去重，成功或手动操作后清除失败状态。

## Key changes

### 1. 设置与 URL

- `settings.schema.json`：增加 `autoBackup`、`autoBackupIntervalMinutes`；认证方式当前固定为 Bearer，说明账号密码认证的宿主限制。
- `src/settings.rs`：解析并校验 HTTPS、localhost/127.0.0.1 HTTP，拒绝 userinfo、缺主机和欺骗性主机；检查 Bearer secret 和自动备份间隔。
- `src/lib.rs`：统一为 GET/POST 添加 Bearer 请求头，非 2xx 错误只报告状态和安全提示，不回显响应体。
- 先添加失败测试：空地址、无主机、远程 HTTP、`localhost.evil.com`、userinfo、本机 HTTP、HTTPS、令牌缺失、401/403 不泄露响应内容。

### 2. 敏感 TOML

- `Cargo.toml` 增加 `toml_edit` 和 `url = "2"`，更新锁文件。
- `src/sensitive.rs` 用两份 `DocumentMut` 分别生成远端快照和本地敏感覆盖层；保留普通配置的注释与格式，敏感表和敏感赋值不离开本机，含敏感内容的数组整体留在本机。
- 下载时递归合并本地敏感覆盖层；畸形 TOML 返回不含原文的错误。
- 先添加失败测试：普通键、引号键、嵌套表、多行字符串、注释格式、敏感值不上传、本机敏感值恢复、畸形输入。

### 3. 同步协议、文件与自动备份

- 保留上传、下载、强制覆盖命令；补全响应结构校验，写回成功后才更新 revision 和已同步快照。
- 自动备份复用上传逻辑，增加跳过无变化、按间隔执行、冲突停止、失败去重和无项目上下文保护。
- 使用 `MockHost` 覆盖首次/后续上传、404、409、显式覆盖、畸形 JSON、缺字段、dirty download、未打开项目、读写失败、定时备份成功/跳过/冲突。

### 4. 管理页与文档

- 设置项使用 SDK v0.1.61 已支持的普通 boolean/integer 控件，不依赖较新宿主。
- 更新 `README.md`、`docs/spec.md`：自动备份只在 OpenIDEA 运行时执行，冲突不自动覆盖，敏感 TOML 处理边界，Bearer/TLS 支持范围与 Basic Auth 阻塞。

## Verification

1. 每组实现前运行对应测试并看到预期失败，实现后运行 `cargo test --locked`。
2. 安装匹配 v0.1.61 的 `openidea-plugin` CLI 和 WASI 目标，运行 `cargo fmt --check`、`cargo clippy --locked --all-targets -- -D warnings`、`openidea-plugin build`、`openidea-plugin link`。
3. 在测试服务器部署独立临时快照 API，使用随机测试令牌验证 Bearer、404、首次/后续上传、409、敏感值不进入请求或错误输出。通过 SSH 本地转发验证宿主可访问的本机 HTTP 流程；可信 TLS 若没有可用域名证书，则明确保留为未验收项。
4. 检查构建和测试产生的新文件，清理临时服务与无用产物；保留用户需要的 `dist/plugin.wasm` 和链接结果。

## Assumptions

- 默认自动备份关闭，默认间隔 60 分钟，允许 1–1440 分钟。
- 自动备份上传的是已去除敏感值的快照；本地敏感值只在下载合并时恢复。
- 定时任务没有可靠项目上下文时，项目文件沿用最后一次已同步内容；没有历史项目内容时仅同步全局文件。
- Basic Auth 等待 OpenIDEA 提供安全的凭证编码能力，当前不伪装为可用。
- 服务器测试只使用独立高端口和临时数据，不修改或停止现有服务。
