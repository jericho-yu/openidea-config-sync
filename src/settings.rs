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
    if parsed.host_str().is_none() {
        return Err("云端地址缺少主机名。".into());
    }
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("云端地址只支持 HTTP 或 HTTPS。".into());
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
