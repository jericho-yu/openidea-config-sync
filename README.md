# 配置同步

OpenIDEA 插件：把这台电脑上的用户设置上传到你自己的服务器，再下载回来，也可按设定频率自动备份。

同步的文件只有两份：

- 全局 `settings.toml`（macOS、Linux、Windows 的默认配置目录）
- 可选的当前项目 `.openidea/settings.toml`

## 插件设置

在「设置 › 插件 › 配置同步」中配置：

- **云端地址**：一个快照接口的 URL，支持 HTTP 和 HTTPS。URL 中不能包含账号或密码。使用 HTTP 时，访问令牌和设置快照会明文传输；保存地址时 IDE 会说明连接不加密，并要求单独允许该主机。
- **访问令牌**：以 `Authorization: Bearer <令牌>` 发送，由 OpenIDEA secrets 和系统钥匙串保管。
- **包含项目设置**：默认开启。
- **自动备份**：默认关闭，只在 OpenIDEA 运行时执行。
- **自动备份频率**：默认 60 分钟，可设为 1–1440 分钟的整数。

自动备份只上传相对上次同步有变化的内容，并使用同一个云端地址。上传遇到版本冲突、认证失败或网络错误时不会覆盖云端；相同错误不会每分钟重复通知。定时回调没有项目上下文时，会沿用上次已同步的项目快照，避免误删远端项目设置。该主机尚未被允许时，定时回调会被直接拒绝，不会弹出授权窗口。

当前版本使用 Bearer 认证。OpenIDEA v0.1.61 SDK 不能把账号密码安全编码为标准 Basic Auth，也没有 SSH 传输、私钥签名或 TLS 客户端证书配置能力，因此账号密码、SSH 公钥登录和客户端证书尚不能用于这个同步接口。FTP 需要出站 TCP，SFTP 需要 SSH，S3 的 SigV4 需要在插件内用密钥计算签名。宿主只提供 HTTP(S) 请求，密钥只能被原样替换进请求头或正文，因此这三种协议还要等宿主提供对应能力。

## 服务端要求

服务器不需要安装 OpenIDEA 或此插件。需要提供一个带持久化存储的动态 HTTP 路由；静态文件地址不能完成版本冲突控制。一个令牌对应一份快照。

```http
POST <云端地址>
Authorization: Bearer <令牌>
Content-Type: application/json

{"revision": 0, "files": {"global/settings.toml": "...", "project/settings.toml": "..."}}
```

`revision` 是这台电脑上次看到的版本，第一次为 `0`。版本一致时，服务器原子地保存快照并将版本加一，响应 `{"revision": 1}`；版本不一致时响应 `409`。

```http
GET <云端地址>
Authorization: Bearer <令牌>
```

有快照时响应 `{"revision": 1, "files": {...}}`，没有时响应 `404`。认证失败返回 `401` 或 `403`。服务端可用任意语言实现。服务器可以提供 HTTPS，也可以提供 HTTP；使用 HTTP 时令牌和快照明文传输。

## 敏感配置保护

上传前使用 `toml_edit` 解析 TOML，而不是逐行过滤：

- 键名含 `password`、`token`、`secret`、`credential`、`passwd` 的赋值保留在本机。
- `[proxy]`、`[ssh]`、`[mcp]` 及其子表保留在本机，嵌套表和带引号的键同样生效。
- 含敏感字段的内联表或数组整体保留在本机。
- 普通配置的注释和格式保持原样；下载时把本机敏感配置合并回去。
- 两份远端配置都解析成功后才开始写回。写回失败不会更新本地 revision。
- HTTP 错误提示不包含服务端响应正文，避免意外回显敏感值。

令牌不会进入同步快照。网络请求、TLS 验证和系统钥匙串均由 OpenIDEA 宿主处理。

## 在 OpenIDEA 里用

1. 安装工具并构建（`openidea-plugin build` 会补上 `wasm32-wasip2`）：

```sh
cargo install --locked --git https://github.com/l0ng-ai/openidea --tag v0.1.61 ide-host --bin openidea-plugin
cargo test --locked
openidea-plugin build
openidea-plugin link
```

2. 在「设置 › 插件」里启用插件并允许权限。三套全局文件路径按系统分开，只需允许当前系统对应的那一对。
3. 填写云端地址和访问令牌。保存地址时，IDE 会再次询问是否允许连接该主机。明文 HTTP 的询问会说明连接不加密。
4. 命令面板运行「配置同步：上传到云端」或「配置同步：从云端下载」；需要自动备份时再开启对应设置。

本地有未上传修改时，普通下载会停止。确认要丢弃这些修改时，运行「配置同步：用云端覆盖本地」。

写回 `settings.toml` 后，重新打开设置或重启 OpenIDEA 才会看到新值。IDE 随后自行保存设置时，也可能覆盖刚下载的内容。

## 发布

本地链接、自行分发和自建静态插件市场不需要注册 OpenIDEA 账号。发布者使用 `openidea-plugin keygen` 生成 Ed25519 签名密钥，再用 `openidea-plugin pack` 签名打包。

进入 OpenIDEA 默认插件市场需要 GitHub 账号和公开源码仓库，并向 [`l0ng-ai/openidea-plugins`](https://github.com/l0ng-ai/openidea-plugins) 提交发布者和版本信息 PR。本插件的正式发布者 ID 为 `jericho-yu`，插件 ID 为 `jericho-yu.config-sync`。

## 发布私钥备份

`release/jericho-yu.key.enc` 是发布私钥的 AES-256 加密备份，使用 PBKDF2-SHA256（600,000 次迭代）从解密密码派生密钥。解密密码单独保管，不存放在仓库中。

换电脑恢复私钥时，在仓库根目录运行以下命令并输入解密密码：

```bash
umask 077
mkdir -p .release
openssl enc -d -aes-256-cbc -pbkdf2 -iter 600000 -md sha256 \
  -in release/jericho-yu.key.enc \
  -out .release/jericho-yu.key
```

恢复后即可用 `.release/jericho-yu.key` 继续签名新版本。`.release` 已被 Git 忽略，不要提交解密后的私钥。
