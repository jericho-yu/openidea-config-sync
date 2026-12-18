use openidea_plugin::{Error, host};
use url::Url;

pub const AUTHORIZATION: &str = "Bearer {{secret:token}}";

#[derive(Debug, PartialEq)]
pub struct Settings {
    pub endpoint: String,
    pub include_project: bool,
    pub auto_backup: bool,
    pub auto_backup_interval_minutes: u64,
}

pub fn load() -> Result<Settings, Error> {
    let endpoint = validate_endpoint(&host::setting_string("endpoint").unwrap_or_default())?;
    if !host::secret_is_set("token") {
        return Err("先在 设置 › 插件 › 配置同步 里填写访问令牌。".into());
    }
    Ok(Settings {
        endpoint,
        include_project: host::setting_bool("includeProject").unwrap_or(true),
        auto_backup: host::setting_bool("autoBackup").unwrap_or(false),
        auto_backup_interval_minutes: auto_backup_interval(host::setting_number(
            "autoBackupIntervalMinutes",
        ))?,
    })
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
    let host = parsed.host_str().ok_or("云端地址缺少主机名。")?;
    match parsed.scheme() {
        "https" => {}
        "http" if host == "localhost" || host == "127.0.0.1" => {}
        "http" => {
            return Err(
                "远程云端地址必须使用 HTTPS，本机 HTTP 仅支持 localhost 或 127.0.0.1。".into(),
            );
        }
        _ => return Err("云端地址只支持 HTTPS，或本机的 HTTP。".into()),
    }
    Ok(value.to_string())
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
    fn accepts_https_and_explicit_loopback_http() {
        assert_eq!(
            validate_endpoint("https://sync.example.com/v1/config/").unwrap(),
            "https://sync.example.com/v1/config"
        );
        assert_eq!(
            validate_endpoint("http://localhost:8080/config").unwrap(),
            "http://localhost:8080/config"
        );
        assert_eq!(
            validate_endpoint("http://127.0.0.1:8080").unwrap(),
            "http://127.0.0.1:8080"
        );
    }

    #[test]
    fn rejects_empty_missing_host_remote_http_and_lookalike_hosts() {
        for value in [
            "",
            "https://",
            "http://sync.example.com/config",
            "http://localhost.evil.com/config",
            "http://127.0.0.1.evil.com/config",
            "ftp://sync.example.com/config",
        ] {
            assert!(validate_endpoint(value).is_err(), "accepted {value}");
        }
    }

    #[test]
    fn rejects_credentials_in_the_endpoint() {
        let error = validate_endpoint("https://user:password@sync.example.com/config")
            .unwrap_err()
            .to_string();
        assert!(error.contains("不能包含账号或密码"));
        assert!(!error.contains("password"));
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
