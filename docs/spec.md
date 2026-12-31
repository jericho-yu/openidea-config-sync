# 项目主旨

## 项目定位

本项目是一个 OpenIDEA 插件，用于在用户本机与用户自己提供的服务器之间同步 OpenIDEA 用户设置，帮助用户备份、迁移和恢复个人配置。

## 核心能力

- **手动上传与下载**：通过设置页按钮或命令面板上传本机设置、下载远端设置，或显式用云端覆盖本地。
- **自动备份**：默认关闭；开启后按 1–1440 分钟的设定间隔检查，默认 60 分钟，只在内容变化时上传。
- **冲突保护**：通过 `revision` 实现乐观并发控制，HTTP 由服务器判断，SSH 由远端脚本加锁判断；冲突时停止，不自动覆盖云端或本地。
- **敏感配置保护**：上传前移除敏感 TOML 项，下载时合并回本机保留的敏感值。

自动备份只在 OpenIDEA 运行时执行。每分钟定时回调读取频率设置；无变化不上传，相同错误去重通知。定时回调没有项目上下文时，只沿用当前目标已经绑定的上次项目快照，避免全量 POST 误删远端项目设置。没有绑定目标的旧快照不能复用。

## 当前实现范围

- 同步全局 `settings.toml`，以及可选的当前项目 `.openidea/settings.toml`；增加其他用户数据时需要同步扩展权限声明。
- 传输方式为 HTTP（默认）或 SSH 密钥，对应设置 `transport`。
- 服务器由用户自行部署，不需要安装 OpenIDEA 或插件。HTTP 方式需要实现兼容的 GET/POST 动态快照 API 和持久化存储。
- HTTP 使用 Bearer 访问令牌认证，每个云端地址单独保存一个令牌，由 OpenIDEA secrets 和系统钥匙串保管；网络与 TLS 验证由宿主提供。
- 云端地址支持 HTTP 和 HTTPS。拒绝缺失主机、非 HTTP(S) 协议和 URL userinfo。HTTP 上访问令牌和快照明文传输；保存地址时宿主会说明连接不加密，拒绝是默认选项。主机尚未允许时，自动备份等无人值守调用会被直接拒绝，不会弹窗。
- HTTP 错误提示不包含响应正文，避免泄露敏感值。

## HTTP 服务端约定

一个令牌对应一份快照：

- `GET <云端地址>`：有快照返回 `{"revision": 1, "files": {...}}`，没有返回 `404`。
- `POST <云端地址>`：请求为 `{"revision": <上次版本>, "files": {...}}`，首次版本为 `0`。
- 服务器原子地比较版本：一致则保存并加一，返回新版本；不一致返回 `409`。
- 认证失败返回 `401` 或 `403`。服务器可以提供 HTTPS，也可以提供 HTTP。

静态文件路由无法完成原子版本判断，不能单独作为兼容服务端。

## SSH 约定

- 通过可选能力 `process:ssh` 运行系统 `ssh`，使用 `BatchMode=yes`，保留默认的主机密钥检查。
- 快照为 `~/.openidea-config-sync/snapshot`：第一行是 `revision`，第二行是 `files` 的 JSON。目录和文件只有该用户可访问。
- 上传脚本用 `flock` 加锁，核对版本和字节数后用 `mv` 原子替换。下载输出先打印标记行，忽略登录脚本的输出。
- 远端脚本退出码：44 没有快照，49 版本冲突，69 缺少 `flock`，73 无法读写，74 数据不完整，75 正被占用；255 是 `ssh` 自身失败。
- SSH 主机只接受字母、数字和 `. _ - @`，各部分不能以 `-` 开头，防止被当作 `ssh` 选项。
- 不显示 `ssh` 的 stderr 原文，只按原因给出提示。

## 目标绑定

`revision` 和 `synced` 与存储键 `target`（URL 或 `ssh://主机:端口`）绑定。目标变化后按首次同步处理。没有 `target` 的旧快照和版本号视为未知，不沿用其中的项目数据；必须先对当前目标显式同步一次。开启项目同步且定时回调没有项目上下文时，如果当前目标没有绑定快照，自动备份拒绝上传。

`target` 保持原有形式，不受下面的凭证命名影响。

### 按地址隔离的 HTTP 令牌

- 令牌存在宿主凭证组 `http-token`（`[[contributes.secretGroups]]`，插件 API 1.26）。条目名为规范化地址的 SHA-256 小写十六进制，共 64 个字符。
- 规范化地址：协议和主机小写，补上默认端口，去掉路径末尾 `/`，保留路径和查询串。
- `HttpTarget` 在构造时由同一地址派生请求 URL 和凭证名，构造后不可修改。GET 和 POST 都只使用 `Bearer {{secret:http-token/<条目名>}}`。加载设置和构造请求时都会检查该条目，缺失则不发请求，覆盖测试连接、上传、下载、强制覆盖和自动备份。
- 0.2.1 及以前的共用 secret `token` 和存储键 `tokenEndpoint` 完全忽略：不读取、不迁移、不回退、不删除。升级后用户需为具体地址重新填写。
- 宿主自 API 1.23 起也会替换请求体中的 `{{secret:…}}`。POST 正文把该前缀写成 JSON 转义 `{\u007bsecret:`，服务端解析结果不变，设置内容无法借此带出其他地址或旧版的令牌。
- 录入使用沙箱对话框 `token-entry`（`web/token.html`、`src/token_dialog.rs`），显示规范化地址和密码框。保存时重新读取当前设置；地址变化、切到 SSH、空值、非法字符或取消都不写入。保存只调用 `host::secret_set`，不发网络请求。校验依据是页面显示的地址，因此宿主回收空闲实例后依然成立。
- 设置页的全局层按钮不看项目覆盖，而对话框事件使用项目生效值。两者不一致时对话框拒绝录入并提示。
- 明文只在保存时经过插件一次，不回填、不记录，宿主写入错误和消息解析错误都换成固定提示。SDK 无法判断是否运行在远程项目中，所以对话框始终提示远程项目下保存会经过项目服务器。

## 插件管理页面

使用 OpenIDEA 的插件设置能力提供统一配置入口：

- **连接方式**：HTTP 或 SSH，默认 HTTP。
- **云端地址**：HTTP 时必填，HTTP 或 HTTPS，按解析后的协议和主机校验。
- **SSH 主机、SSH 端口**：SSH 时显示；端口 0 表示使用 SSH 配置。
- **访问令牌**：仅 HTTP 需要，由用户自行生成的 Bearer 凭证，在对话框中按地址录入，通过宿主凭证组保存，不明文回显。
- **包含项目设置**：默认开启。关闭后，上传、下载、强制覆盖和自动备份都不读写项目设置；下载和强制覆盖也不会把远端的 `project/settings.toml` 写回或写入本地同步缓存。
- **自动备份**：默认关闭。
- **自动备份频率（分钟）**：整数，默认 60，范围 1–1440。

设置当前地址的访问令牌、测试连接、上传、下载和强制覆盖都有设置页按钮和命令面板命令。凭证组要求 `engines.openidea = "^1.26"`（OpenIDEA 0.1.63 起），这也覆盖 `when` 和 `enumOptions` 所需的 1.21。凭证不得写入同步快照、普通设置或错误日志。

## 认证能力边界

OpenIDEA v0.1.63 的 secrets 只能在请求头或 UTF-8 请求体中原样替换 `{{secret:<name>}}`。插件可以写入和删除凭证，但不能读取已保存的明文。

标准 Basic Auth 需要 `Base64(username:password)`；当前 SDK 和已检查的下一 nightly 均没有占位符 Base64 编码能力。因此当前版本不宣称支持 Basic Auth，不发送非标准认证头，也不把密码放进 URL 或普通设置。

SSH 登录由系统 `ssh` 完成，密钥由用户的 SSH 配置和 `ssh-agent` 管理，插件不接触私钥。插件读不到已保存的 secrets 明文，也没有安全的方式把密码交给 `ssh`，因此不支持 SSH 密码。当前 SDK 没有 TLS 客户端证书或请求签名能力，S3 SigV4 仍需等待宿主支持；FTP、SFTP 未实现。

插件发布签名使用另一套 Ed25519 发布者密钥，与同步接口认证无关。自行分发不需要 OpenIDEA 账号；进入默认市场通过 GitHub 仓库和 PR 注册发布者。

## 敏感 TOML 规则

使用 `toml_edit` 生成远端快照和本地敏感覆盖层：

- 键名含 `password`、`token`、`secret`、`credential`、`passwd` 的赋值只保留在本机。
- `[proxy]`、`[ssh]`、`[mcp]` 及其子表只保留在本机，支持带引号键、嵌套表和多行字符串。
- 含敏感字段的内联表或数组整体保留在本机。
- 普通配置的注释与格式保持不变。
- 下载时递归合并本地敏感覆盖层；两份远端配置均解析成功后才开始写回。
- 畸形 TOML 返回不含配置原文的错误，写回失败不更新本地 revision。

## 依赖

- `openidea-plugin`：固定为 `v0.1.63`，用于插件注册、命令、定时事件、对话框、宿主网络/TLS、secrets、storage，运行 `ssh`，以及项目和全局文件读写。
- `serde_json = "1"`：快照请求、响应和本地同步状态的 JSON 序列化。
- `sha2 = "0.10"`：由规范化地址生成凭证条目名。
- `toml_edit = "0.23"`：保留注释和格式的敏感 TOML 拆分与合并。
- `url = "2"`：服务器地址解析和校验。

网络、TLS 和系统钥匙串继续使用 OpenIDEA 宿主能力，不新增 `reqwest`、`rustls`、`native-tls` 或钥匙串 crate。

## 验证状态

已完成：

- `cargo test --locked`：41 项测试通过，覆盖 URL、认证、按地址隔离的令牌、令牌录入、TOML、HTTP 与 SSH 协议、冲突、目标切换、未绑定旧快照、关闭项目同步后的下载、自动备份和文件写回异常。
- 用 Debian 12 容器里的真实 `sshd` 验证了测试连接、上传、再次上传、覆盖下载、版本冲突、数据截断和锁占用。
- `cargo fmt --check` 与 `cargo clippy --locked --all-targets -- -D warnings` 通过。
- `cargo build --locked --release --target wasm32-wasip2` 通过，产物为 `dist/plugin.wasm`。
- 官方 v0.1.63 `openidea-plugin check` 通过，定时激活、命令、设置、对话框、凭证组和权限声明均被识别。
- 独立临时服务器 API 已验证 Bearer、401、404、首次上传、后续上传、409 和下载；通过 SSH 本地转发再次验证真实 HTTP 访问。
- 已在本机 OpenIDEA 安装并实际验证上传与下载：首次上传生成 revision 1，快照仅包含 `global/settings.toml`；下载返回 `GET 200`，本机文件哈希保持不变。以上宿主安装验证针对此前版本。
- 已在隔离的 OpenIDEA 0.1.64 宿主中用模拟令牌验证自动备份：当前地址没有令牌时不发请求；地址 A 只发送 A 的令牌；改到地址 B 后只发送 B 的令牌。

待后续环境验收：

- 在 OpenIDEA 中实际打开令牌录入对话框，确认保存、取消和地址展示。
- 在 OpenIDEA 中长期观察自动备份定时回调。
- 使用可信域名证书的完整 TLS 连接；当前服务器测试使用 SSH 本地转发。
- 远程明文 HTTP 的实际上传和下载。插件已接受这类地址；保存设置时宿主会单独授权，未授权的定时备份会被直接拒绝。
- 在 OpenIDEA 中授权 `process:ssh`，并用设置页按钮对真实服务器完成 SSH 同步。
- Basic Auth、客户端证书和 S3 SigV4，等待宿主提供安全能力。

## 发布进度

市场 PR 合并后，新版本预计在一小时内进入 OpenIDEA 默认插件市场。

### 0.2.3（2026-12-31）

- 没有绑定 `target` 的旧快照和版本号视为未知；关闭「包含项目设置」后，下载和强制覆盖不再写入或缓存项目设置。发布提交为 `9480b61`，标签为 `v0.2.3`。
- 发布前 `cargo fmt --check`、`cargo clippy --locked --all-targets -- -D warnings`、`cargo test --locked`（41 项）和官方 v0.1.63 `openidea-plugin check` 均通过。
- 已使用发布者 `jericho-yu` 的 Ed25519 密钥完成签名，安装包为 `dist/jericho-yu.config-sync-0.2.3.oiplugin`，SHA-256 为 `4abcc9453dcc528ac49f8d3b6e235d9e212ae20f26f45a837c0f271432fc4cf2`。
- [GitHub Release v0.2.3](https://github.com/jericho-yu/openidea-config-sync/releases/tag/v0.2.3) 已发布，远端安装包 SHA-256 与本地一致。v0.2.2 的 Release 说明已注明被 0.2.3 取代。
- 本分支注册脚本测试已通过。下载、签名和索引生成检查由 PR 的官方 CI 执行。
- 已更新 [OpenIDEA 插件市场更新 PR #1220](https://github.com/l0ng-ai/openidea-plugins/pull/1220)，改为登记 0.2.3，不登记 0.2.2。维护者此前要求不要复用未绑定的旧项目快照，并在关闭项目同步后停止下载覆盖项目设置。

### 0.2.2（2026-12-31）

- HTTP 访问令牌按规范化云端地址分别保存在凭证组 `http-token` 中。当前地址没有令牌时，测试连接、上传、下载和自动备份都不发请求。发布提交为 `2631ba5`，标签为 `v0.2.2`。
- 发布前 `cargo fmt --check`、`cargo clippy --locked --all-targets -- -D warnings`、`cargo test --locked`（39 项）和官方 v0.1.63 `openidea-plugin check` 均通过。
- 已使用发布者 `jericho-yu` 的 Ed25519 密钥完成签名，安装包为 `dist/jericho-yu.config-sync-0.2.2.oiplugin`，SHA-256 为 `aa650ebe4725bfacfacce1d0f826a1cc69910aa5085d8d36a27efaf2ec2bca7a`。
- [GitHub Release v0.2.2](https://github.com/jericho-yu/openidea-config-sync/releases/tag/v0.2.2) 已发布，远端安装包 SHA-256 与本地一致。v0.2.1 的 Release 说明已注明被 0.2.2 取代。
- 本分支注册脚本测试已通过。下载、签名和索引生成检查由 PR 的官方 CI 执行。
- 已更新 [OpenIDEA 插件市场更新 PR #1220](https://github.com/l0ng-ai/openidea-plugins/pull/1220)，改为登记 0.2.2，不登记 0.2.1。维护者确认共用令牌问题已修好，但仍要求修改两处设置边界，因此 0.2.2 未进入市场，由 0.2.3 取代。

### 0.2.1（2026-12-30）

- HTTP 访问令牌绑定到规范化后的云端地址。未绑定前，测试连接、上传、下载和自动备份都不发请求。发布提交为 `8c44d48`，标签为 `v0.2.1`。
- 发布前 `cargo fmt --check`、`cargo clippy --locked --all-targets -- -D warnings`、`cargo test --locked`（34 项）和 `openidea-plugin check` 均通过。
- 已使用发布者 `jericho-yu` 的 Ed25519 密钥完成签名，安装包为 `dist/jericho-yu.config-sync-0.2.1.oiplugin`，SHA-256 为 `ce332b1c5b5440a7fc484f3a8721ccdbdfef81da12a779736db0f29ed4aa7c7d`。
- [GitHub Release v0.2.1](https://github.com/jericho-yu/openidea-config-sync/releases/tag/v0.2.1) 已发布，远端安装包 SHA-256 与本地一致。v0.2.0 的 Release 说明已注明被 0.2.1 取代。
- 官方注册脚本的 18 项测试和 PR 所有权校验已通过。下载、签名和索引生成检查由 PR 的官方 CI 执行。
- 已更新 [OpenIDEA 插件市场更新 PR #1220](https://github.com/l0ng-ai/openidea-plugins/pull/1220)，改为登记 0.2.1，不登记 0.2.0。官方 `registry` 检查通过。维护者再次要求修改：共用的 `token` 被替换后，绑定记录仍指向原地址，可能把新令牌发给原服务器。维护者要求按规范化地址分开保存令牌。

### 0.2.0（2026-12-29）

- 新增 SSH 密钥连接方式、可选权限 `process:ssh`、设置页按钮、「测试连接」命令和填写说明；`engines.openidea` 改为 `^1.21`。发布提交为 `4c8607c`，标签为 `v0.2.0`。
- 发布前 `cargo fmt --check`、`cargo clippy --locked --all-targets -- -D warnings`、`cargo test --locked`（30 项）和 `openidea-plugin check` 均通过。
- 已使用发布者 `jericho-yu` 的 Ed25519 密钥完成签名，安装包为 `dist/jericho-yu.config-sync-0.2.0.oiplugin`，SHA-256 为 `327a86bb594b75e34d38aef4f3a104b1e7af1bb5854587cb6b643bf8254f602f`。
- [GitHub Release v0.2.0](https://github.com/jericho-yu/openidea-config-sync/releases/tag/v0.2.0) 已发布，远端安装包 SHA-256 与本地一致。
- 官方注册脚本的 18 项测试和 PR 所有权校验已通过。下载、签名和索引生成检查由 PR 的官方 CI 执行。
- 已提交 [OpenIDEA 插件市场更新 PR #1220](https://github.com/l0ng-ai/openidea-plugins/pull/1220)，追加 0.2.0 并保留旧版本。官方 `registry` 检查通过。维护者要求把访问令牌绑定到云端地址，因此 0.2.0 未进入市场，由 0.2.1 取代。

### 0.1.1（2026-12-20）

- 新增远程明文 HTTP 云端地址和可选权限 `net.http:setting:endpoint`。发布提交为 `f04df8e`，标签为 `v0.1.1`。
- 发布前 `cargo fmt --check`、`cargo clippy --locked --all-targets -- -D warnings`、`cargo test --locked`（20 项）和官方 v0.1.61 `openidea-plugin check` 均通过。
- 已使用发布者 `jericho-yu` 的 Ed25519 密钥完成签名，安装包为 `dist/jericho-yu.config-sync-0.1.1.oiplugin`，SHA-256 为 `83b48d10743723beab182c1eca36a0239ac43512b289cabc0f988a451e6aa929`。
- [GitHub Release v0.1.1](https://github.com/jericho-yu/openidea-config-sync/releases/tag/v0.1.1) 已发布，远端安装包 SHA-256 与本地一致。
- 官方注册脚本的 17 项测试和 PR 所有权校验已通过。本次没有在本地复现下载、发布者签名和索引生成检查，由 PR 的官方 CI 执行。
- 已提交 [OpenIDEA 插件市场更新 PR #913](https://github.com/l0ng-ai/openidea-plugins/pull/913)，在条目中追加 0.1.1 并保留 0.1.0。官方 `registry` 检查通过，已于 2026-12-20 合并。

### 0.1.0（2026-12-18）

- 正式插件 ID 已确定为 `jericho-yu.config-sync`，首个发布版本为 `0.1.0`，MIT 许可证已加入仓库。
- 发布源码已推送到 GitHub `main`，Release 对应提交为 `f7b58dc`。
- 已使用发布者 `jericho-yu` 的 Ed25519 密钥完成签名，安装包为 `dist/jericho-yu.config-sync-0.1.0.oiplugin`，SHA-256 为 `1001a07f2544f16196fdc10ce27c994133d7098e717eddb889cce38bc90c7e89`。
- 明文发布私钥仅保存在本机被 Git 忽略的 `.release/jericho-yu.key`；仓库中的 `release/jericho-yu.key.enc` 是已通过解密比对的 AES-256 加密备份，解密密码单独保管。
- [GitHub Release v0.1.0](https://github.com/jericho-yu/openidea-config-sync/releases/tag/v0.1.0) 已发布，远端安装包 SHA-256 与本地一致。
- 官方注册脚本的 17 项测试、PR 所有权校验，以及本插件的 Release 下载、SHA-256、安装包、发布者签名和索引生成检查均已通过。
- [OpenIDEA 插件市场上架 PR #861](https://github.com/l0ng-ai/openidea-plugins/pull/861) 的官方 `Registry` 检查通过，已于 2026-12-18 合并。
- 本地全市场下载校验因数百个插件历史包下载超过 15 分钟而终止，完整全量检查由上架 PR 的官方 CI 执行。
