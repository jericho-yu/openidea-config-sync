//! Keeps the snapshot in one file on the user's server, through the system `ssh`.
//!
//! The file is `~/.openidea-config-sync/snapshot`: the revision on the first line,
//! the `files` object as JSON on the second.

use std::collections::BTreeMap;

use openidea_plugin::{
    Error,
    host::{self, Command},
};

use crate::Snapshot;

#[derive(Clone, Debug, PartialEq)]
pub struct Target {
    /// `user@host`, or an alias from the user's SSH configuration.
    pub host: String,
    /// 0 leaves the port to the SSH configuration.
    pub port: u16,
}

/// Separates the snapshot from anything the login shell prints first.
const MARKER: &str = "openidea-config-sync:begin";

const MISSING: i32 = 44;
const CONFLICT: i32 = 49;
const NO_FLOCK: i32 = 69;
const NOT_WRITABLE: i32 = 73;
const TRUNCATED: i32 = 74;
const BUSY: i32 = 75;

// Both scripts are sent inside single quotes to an unknown login shell, so they are one line
// and contain neither single quotes nor backslashes.
const FETCH: &str = "command -v flock >/dev/null 2>&1 || exit 69; \
    f=\"$HOME/.openidea-config-sync/snapshot\"; \
    [ -f \"$f\" ] || exit 44; \
    echo openidea-config-sync:begin; \
    cat \"$f\"";

/// `$1` is the revision this computer last saw, `$2` the byte length of stdin.
const PUSH: &str = "umask 077; \
    command -v flock >/dev/null 2>&1 || exit 69; \
    d=\"$HOME/.openidea-config-sync\"; \
    mkdir -p \"$d\" && cd \"$d\" || exit 73; \
    exec 9>lock || exit 73; \
    flock -n 9 || exit 75; \
    cur=0; \
    if [ -f snapshot ]; then read -r cur < snapshot || exit 73; fi; \
    [ \"$cur\" = \"$1\" ] || exit 49; \
    cat > incoming || exit 73; \
    [ \"$(wc -c < incoming | tr -d \" \")\" = \"$2\" ] || exit 74; \
    mv -f incoming snapshot || exit 73";

pub fn fetch(target: &Target) -> Result<Option<Snapshot>, Error> {
    let (status, stdout) = run(target, &format!("sh -c '{FETCH}'"), None)?;
    match status {
        0 => parse(&stdout).map(Some),
        MISSING => Ok(None),
        code => Err(remote_error(code)),
    }
}

pub fn push(target: &Target, base: u64, files: &BTreeMap<String, String>) -> Result<u64, Error> {
    let revision = base + 1;
    let files = serde_json::to_string(files).map_err(|e| e.to_string())?;
    let body = format!("{revision}\n{files}\n");
    let command = format!("sh -c '{PUSH}' sh {base} {}", body.len());
    match run(target, &command, Some(&body))? {
        (0, _) => Ok(revision),
        (code, _) => Err(remote_error(code)),
    }
}

fn run(target: &Target, remote: &str, stdin: Option<&str>) -> Result<(i32, String), Error> {
    // BatchMode: a password or host-key question has nowhere to appear, so fail instead of hanging.
    let mut command = Command::new("ssh").args([
        "-T",
        "-o",
        "BatchMode=yes",
        "-o",
        "ConnectTimeout=10",
        "-o",
        "ServerAliveInterval=5",
        "-o",
        "ServerAliveCountMax=2",
    ]);
    if target.port != 0 {
        command = command.arg("-p").arg(&target.port.to_string());
    }
    let command = command.arg("--").arg(&target.host).arg(remote);
    let output = host::run_command(&command, None, stdin).map_err(|error| match error {
        Error::Denied(_) => {
            "没有运行 ssh 的权限。请在插件权限里允许 ssh，并确认当前项目已受信任。".into()
        }
        Error::NotFound(_) => "这台电脑上没有找到 ssh 程序。".into(),
        other => other,
    })?;
    match output.status {
        Some(255) => Err(connection_error(&output.stderr)),
        Some(code) => Ok((code, output.stdout)),
        None => Err("ssh 被中断，请重试。".into()),
    }
}

/// Names the usual causes without echoing what the server printed.
fn connection_error(stderr: &str) -> Error {
    if stderr.contains("Host key verification failed") {
        "SSH 主机密钥未确认或已变化。请先在终端里用 ssh 登录一次这台服务器，核对并确认主机密钥。"
            .into()
    } else if stderr.contains("Permission denied") {
        "SSH 密钥登录失败。请先在终端运行 ssh-copy-id 配置免密登录；插件不能使用 SSH 密码。".into()
    } else {
        "无法通过 SSH 连接服务器。请检查 SSH 主机、端口和网络。".into()
    }
}

fn remote_error(code: i32) -> Error {
    match code {
        CONFLICT => "云端快照已更新。先下载，再上传。".into(),
        NO_FLOCK => "服务器上缺少 flock 命令，无法安全保存快照。Linux 上请安装 util-linux。".into(),
        NOT_WRITABLE => {
            "服务器上的 ~/.openidea-config-sync 无法读写。请检查权限和磁盘空间。".into()
        }
        TRUNCATED => "上传中途断开，云端快照未改动。请重试。".into(),
        BUSY => "另一台电脑正在上传。请稍后重试。".into(),
        code => format!("服务器上的同步命令失败（退出码 {code}）。").into(),
    }
}

fn parse(stdout: &str) -> Result<Snapshot, Error> {
    let invalid = || Error::from("服务器上的快照文件已损坏，无法读取。");
    let (_, body) = stdout
        .split_once(&format!("{MARKER}\n"))
        .ok_or_else(invalid)?;
    let (revision, files) = body.split_once('\n').ok_or_else(invalid)?;
    let revision = revision.trim().parse().map_err(|_| invalid())?;
    let files: serde_json::Value = serde_json::from_str(files).map_err(|_| invalid())?;
    let files = crate::files_of(&serde_json::json!({ "files": files }))?;
    Ok(Snapshot { revision, files })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scripts_survive_single_quoting() {
        for script in [FETCH, PUSH] {
            assert!(!script.contains(['\'', '\\', '\n']), "{script}");
        }
        assert!(FETCH.contains(MARKER));
    }

    #[test]
    fn parses_a_snapshot_after_login_noise() {
        let snapshot = parse(
            "Welcome!\nopenidea-config-sync:begin\n7\n{\"global/settings.toml\":\"a = 1\\n\"}\n",
        )
        .unwrap();
        assert_eq!(snapshot.revision, 7);
        assert_eq!(snapshot.files["global/settings.toml"], "a = 1\n");
        for broken in [
            "",
            "openidea-config-sync:begin\n",
            "openidea-config-sync:begin\nx\n{}\n",
            "openidea-config-sync:begin\n1\n{\"token\":\"do-not-leak\n",
        ] {
            let error = parse(broken).unwrap_err().to_string();
            assert!(!error.contains("do-not-leak"), "{error}");
        }
    }

    #[test]
    fn connection_errors_name_the_cause_without_server_output() {
        for (stderr, expected) in [
            ("Host key verification failed. do-not-leak", "主机密钥"),
            (
                "me@host: Permission denied (publickey). do-not-leak",
                "ssh-copy-id",
            ),
            ("connect: Connection refused do-not-leak", "无法通过 SSH"),
        ] {
            let error = connection_error(stderr).to_string();
            assert!(error.contains(expected), "{error}");
            assert!(!error.contains("do-not-leak"), "{error}");
        }
    }
}
