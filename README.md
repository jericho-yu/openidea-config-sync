# 配置同步

OpenIDEA 插件：把这台电脑上的用户设置上传到你自己的服务器，再下载回来，也可按设定频率自动备份。

同步的文件只有两份：

- 全局 `settings.toml`（macOS、Linux、Windows 的默认配置目录）
- 可选的当前项目 `.openidea/settings.toml`

## 插件设置

在「设置 › 插件 › 配置同步」中配置。同一页有「绑定访问令牌到当前地址」「测试连接」「上传到云端」「从云端下载」「用云端覆盖本地」按钮，点击时会先保存当前填写的内容。

- **连接方式**：默认 HTTP 接口，可改为 SSH 密钥。
- **云端地址**（HTTP）：快照接口的完整 URL，不能是普通网站首页，支持 HTTP 和 HTTPS。URL 中不能包含账号或密码。使用 HTTP 时，访问令牌和设置快照会明文传输；保存地址时 IDE 会说明连接不加密，并要求单独允许该主机。
- **访问令牌**（HTTP）：由你自己设定的随机串，服务器和插件填同一串，见下文。填写后点「绑定访问令牌到当前地址」。以 `Authorization: Bearer <令牌>` 发送，由 OpenIDEA secrets 和系统钥匙串保管。
- **SSH 主机**（SSH）：`用户名@服务器地址`，或 `~/.ssh/config` 里的别名。
- **SSH 端口**（SSH）：默认 0，表示使用 SSH 配置里的端口，没有配置时为 22。
- **包含项目设置**：默认开启。
- **自动备份**：默认关闭，只在 OpenIDEA 运行时执行。
- **自动备份频率**：默认 60 分钟，可设为 1–1440 分钟的整数。

自动备份只上传相对上次同步有变化的内容，并使用同一个连接。上传遇到版本冲突、认证失败或网络错误时不会覆盖云端；相同错误不会每分钟重复通知。定时回调没有项目上下文时，会沿用上次已同步的项目快照，避免误删远端项目设置。该主机尚未被允许时，定时回调会被直接拒绝，不会弹出授权窗口。

更换连接方式或地址后，插件把新目标当作第一次同步，不沿用旧目标的版本号。

HTTP 访问令牌只用于绑定过的地址。协议、主机和端口都算在地址里；`https://example.com` 与 `https://example.com:443` 视为同一地址。从旧版本升级、或改了云端地址后，先重新填写该地址的令牌，再点「绑定访问令牌到当前地址」。绑定之前，测试连接、上传、下载和自动备份都不会向服务器发送请求。切回以前用过的地址也要再绑定一次。

### 使用 SSH

服务器不用安装接口程序，也不需要访问令牌，只要能用 SSH 登录，并且有 `flock` 命令（多数 Linux 发行版自带，属于 `util-linux`）。

1. 在自己电脑的终端配置密钥登录，输入一次服务器密码，并核对主机密钥。没有密钥时先运行 `ssh-keygen`。

```sh
ssh-copy-id 用户名@服务器地址
ssh 用户名@服务器地址
```

2. 第二条命令不再询问密码后，把「连接方式」改为「SSH 密钥」，填写 SSH 主机。
3. 在插件权限里允许 `ssh`，然后点「测试连接」。

快照存放在该用户的 `~/.openidea-config-sync/snapshot`，只有该用户可读。上传时加锁并核对版本，中途断开不会破坏已有快照。密钥有口令时，需要先加入 `ssh-agent`。

插件不支持直接填写 SSH 密码：插件读不到 secrets 的明文，密码只能明文保存在设置里。

打开远程项目时，插件运行在项目所在的服务器上，使用的是那台服务器的 `ssh`、密钥和设置文件。

### 使用 HTTP 时的访问令牌

令牌不是从哪里申请来的，由你自己生成：

```sh
openssl rand -hex 32
```

把结果配置到服务器的快照接口，再填进插件的「访问令牌」，然后点「绑定访问令牌到当前地址」。服务器上必须先有符合下文要求的接口；没有接口时，填什么令牌都无法同步，请改用 SSH。

### 尚不支持

Basic Auth、TLS 客户端证书、FTP、SFTP 和 S3 尚不支持。宿主不能把账号密码编码为 Basic Auth，也不能用密钥计算 S3 的 SigV4 签名。

## HTTP 服务端要求

使用 SSH 时可跳过本节。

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
- HTTP 和 SSH 的错误提示都不包含服务端返回的内容，避免意外回显敏感值。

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
3. 选择连接方式并填写对应设置。使用 HTTP 时，填写访问令牌后点「绑定访问令牌到当前地址」，再点「测试连接」。IDE 会在保存地址后再次询问是否允许连接该主机。明文 HTTP 的询问会说明连接不加密。
4. 在设置页点「上传到云端」或「从云端下载」，也可以从命令面板运行同名命令；需要自动备份时再开启对应设置。

本地有未上传修改时，普通下载会停止。确认要丢弃这些修改时，点「用云端覆盖本地」。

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
