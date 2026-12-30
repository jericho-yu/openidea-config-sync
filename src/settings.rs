use openidea_plugin::{Error, host};
use url::Url;

use crate::ssh::Target;

pub const AUTHORIZATION: &str = "Bearer {{secret:token}}";
const TOKEN_ENDPOINT_KEY: &str = "tokenEndpoint";

/// Where the snapshot is kept.
#[derive(Clone, Debug, PartialEq)]
pub enum Remote {
    Http(String),
    Ssh(Target),
}

impl Remote {
    /// Identifies the snapshot that the stored revision belongs to.
    pub fn id(&self) -> String {
        match self {
            Self::Http(url) => url.clone(),
            Self::Ssh(target) => format!("ssh://{}:{}", target.host, target.port),
        }
    }
}

#[derive(Debug, PartialEq)]
pub struct Settings {
    pub remote: Remote,
    pub include_project: bool,
    pub auto_backup: bool,
    pub auto_backup_interval_minutes: u64,
}

pub fn load() -> Result<Settings, Error> {
    let remote = if host::setting_string("transport").as_deref() == Some("ssh") {
        Remote::Ssh(Target {
            host: validate_ssh_host(&host::setting_string("sshHost").unwrap_or_default())?,
            port: ssh_port(host::setting_number("sshPort"))?,
        })
    } else {
        let endpoint = validate_endpoint(&host::setting_string("endpoint").unwrap_or_default())?;
        require_bound_token(&endpoint)?;
        Remote::Http(endpoint)
    };
    Ok(Settings {
        remote,
        include_project: host::setting_bool("includeProject").unwrap_or(true),
        auto_backup: host::setting_bool("autoBackup").unwrap_or(false),
        auto_backup_interval_minutes: auto_backup_interval(host::setting_number(
            "autoBackupIntervalMinutes",
        ))?,
    })
}

/// Records that the stored token belongs to the current HTTP address. Sends nothing.
pub fn bind_token() -> Result<(), Error> {
    if host::setting_string("transport").as_deref() == Some("ssh") {
        return Err("当前连接方式是 SSH，不需要绑定访问令牌。".into());
    }
    let endpoint = validate_endpoint(&host::setting_string("endpoint").unwrap_or_default())?;
    if !host::secret_is_set("token") {
        return Err(
            "先在 设置 › 插件 › 配置同步 里填写访问令牌。令牌由你自己设定，须与服务器上的一致。"
                .into(),
        );
    }
    host::storage::set(TOKEN_ENDPOINT_KEY, &canonical_endpoint(&endpoint)?)?;
    Ok(())
}

fn require_bound_token(endpoint: &str) -> Result<(), Error> {
    if !host::secret_is_set("token") {
        return Err(
            "先在 设置 › 插件 › 配置同步 里填写访问令牌。令牌由你自己设定，须与服务器上的一致。"
                .into(),
        );
    }
    let bound = host::storage::get(TOKEN_ENDPOINT_KEY)?;
    if bound.as_deref() != Some(canonical_endpoint(endpoint)?.as_str()) {
        return Err(
            "访问令牌还没有绑定到当前云端地址。改地址后请重新填写该地址的令牌，再点「绑定访问令牌到当前地址」。"
                .into(),
        );
    }
    Ok(())
}

/// Scheme, host and port decide which server receives the token.
fn canonical_endpoint(value: &str) -> Result<String, Error> {
    let value = validate_endpoint(value)?;
    let parsed = Url::parse(&value).map_err(|_| "云端地址不是有效的 URL。")?;
    let host = match parsed.host().ok_or("云端地址缺少主机名。")? {
        url::Host::Domain(domain) => domain.to_string(),
        url::Host::Ipv4(ip) => ip.to_string(),
        url::Host::Ipv6(ip) => format!("[{ip}]"),
    };
    let port = parsed.port_or_known_default().ok_or("云端地址缺少端口。")?;
    let path = parsed.path().trim_end_matches('/');
    let mut canonical = format!("{}://{host}:{port}{path}", parsed.scheme());
    if let Some(query) = parsed.query() {
        canonical.push('?');
        canonical.push_str(query);
    }
    Ok(canonical)
}

fn validate_endpoint(value: &str) -> Result<String, Error> {
    let value = value.trim().trim_end_matches('/');
    if value.is_empty() {
        return Err("先在 设置 › 插件 › 配置同步 里填写云端地址。".into());
    }
    let parsed = Url::parse(value).map_err(|_| "云端地址不是有效的 URL。")?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("云端地址不能包含账号或密码，请使用插件的凭证设置。".into());
    }
    if parsed.host_str().is_none() {
        return Err("云端地址缺少主机名。".into());
    }
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("云端地址只支持 HTTP 或 HTTPS。".into());
    }
    Ok(value.to_string())
}

/// Only plain names pass, so the value can never be read as an `ssh` option.
fn validate_ssh_host(value: &str) -> Result<String, Error> {
    let value = value.trim();
    if value.is_empty() {
        return Err("先在 设置 › 插件 › 配置同步 里填写 SSH 主机。".into());
    }
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '@');
    let parts: Vec<&str> = value.split('@').collect();
    if !value.chars().all(plain)
        || parts.len() > 2
        || parts
            .iter()
            .any(|part| part.is_empty() || part.starts_with('-'))
    {
        return Err(
            "SSH 主机只填「用户名@地址」或 SSH 配置里的别名，不带 ssh:// 和端口；端口请单独填写。"
                .into(),
        );
    }
    Ok(value.to_string())
}

fn ssh_port(value: Option<f64>) -> Result<u16, Error> {
    let value = value.unwrap_or(0.0);
    if value.fract() != 0.0 || !(0.0..=65535.0).contains(&value) {
        return Err("SSH 端口必须是 0 到 65535 之间的整数。".into());
    }
    Ok(value as u16)
}

fn auto_backup_interval(value: Option<f64>) -> Result<u64, Error> {
    let value = value.unwrap_or(60.0);
    if !value.is_finite() || value.fract() != 0.0 || !(1.0..=1440.0).contains(&value) {
        return Err("自动备份频率必须是 1 到 1440 之间的整数分钟。".into());
    }
    Ok(value as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_http_and_https_endpoints() {
        assert_eq!(
            validate_endpoint("https://sync.example.com/v1/config/").unwrap(),
            "https://sync.example.com/v1/config"
        );
        for value in [
            "http://localhost:8080/config",
            "http://127.0.0.1:8080",
            "http://sync.example.com/config",
            "http://localhost.evil.com/config",
            "http://127.0.0.1.evil.com/config",
        ] {
            assert_eq!(validate_endpoint(value).unwrap(), value);
        }
    }

    #[test]
    fn rejects_empty_missing_host_and_non_http_schemes() {
        for value in ["", "https://", "ftp://sync.example.com/config"] {
            assert!(validate_endpoint(value).is_err(), "accepted {value}");
        }
    }

    #[test]
    fn rejects_credentials_in_the_endpoint() {
        for value in [
            "https://user:password@sync.example.com/config",
            "http://user:password@sync.example.com/config",
        ] {
            let error = validate_endpoint(value).unwrap_err().to_string();
            assert!(error.contains("不能包含账号或密码"), "{value}: {error}");
            assert!(!error.contains("password"), "{value}: {error}");
        }
    }

    #[test]
    fn ssh_hosts_are_plain_names() {
        for value in ["root@192.0.2.1", "sync-server", "me@sync.example.com"] {
            assert_eq!(validate_ssh_host(value).unwrap(), value);
        }
        for value in [
            "",
            "-oProxyCommand=sh",
            "me@-oProxyCommand",
            "@host",
            "me@",
            "a@b@c",
            "ssh://me@host",
            "me@host:22",
            "me@host; rm",
        ] {
            assert!(validate_ssh_host(value).is_err(), "accepted {value}");
        }
    }

    #[test]
    fn validates_ssh_port() {
        assert_eq!(ssh_port(None).unwrap(), 0);
        assert_eq!(ssh_port(Some(2222.0)).unwrap(), 2222);
        for value in [-1.0, 22.5, 65536.0, f64::NAN] {
            assert!(ssh_port(Some(value)).is_err(), "accepted {value}");
        }
    }

    #[test]
    fn token_binding_normalizes_scheme_host_and_default_port() {
        assert_eq!(
            canonical_endpoint("https://Example.com/config").unwrap(),
            "https://example.com:443/config"
        );
        assert_eq!(
            canonical_endpoint("https://example.com:443/config/").unwrap(),
            "https://example.com:443/config"
        );
        assert_eq!(
            canonical_endpoint("http://example.com/config").unwrap(),
            "http://example.com:80/config"
        );
        assert_ne!(
            canonical_endpoint("http://example.com/config").unwrap(),
            canonical_endpoint("https://example.com/config").unwrap()
        );
        assert_ne!(
            canonical_endpoint("https://example.com/config").unwrap(),
            canonical_endpoint("https://example.com:8443/config").unwrap()
        );
    }

    #[test]
    fn validates_automatic_backup_interval() {
        assert_eq!(auto_backup_interval(None).unwrap(), 60);
        assert_eq!(auto_backup_interval(Some(1.0)).unwrap(), 1);
        assert_eq!(auto_backup_interval(Some(1440.0)).unwrap(), 1440);
        for value in [
            Some(0.0),
            Some(0.5),
            Some(1.5),
            Some(1441.0),
            Some(f64::NAN),
        ] {
            assert!(auto_backup_interval(value).is_err(), "accepted {value:?}");
        }
    }
}
