mod sensitive;
mod settings;

use std::collections::BTreeMap;

use openidea_plugin::{
    Error, Event, HttpRequest, Invocation, NotificationLevel, Plugin, Project, host,
    register_plugin,
};

// shortcut: the SDK mock rejects `~/` even though its error text allows it; tests use an absolute path.
#[cfg(not(test))]
const GLOBAL_CANDIDATES: [&str; 3] = [
    "~/Library/Application Support/ai.l0ng.openidea/settings.toml",
    "~/.config/ai.l0ng.openidea/settings.toml",
    "~/AppData/Roaming/ai.l0ng.openidea/settings.toml",
];
#[cfg(test)]
const GLOBAL_CANDIDATES: [&str; 1] = ["/tmp/openidea-settings.toml"];
const PROJECT_REL: &str = ".openidea/settings.toml";
const GLOBAL_KEY: &str = "global/settings.toml";
const PROJECT_KEY: &str = "project/settings.toml";
const REV_KEY: &str = "revision";
const SYNCED_KEY: &str = "synced";
const AUTO_ELAPSED_KEY: &str = "autoBackupElapsedMinutes";
const AUTO_ERROR_KEY: &str = "autoBackupError";

#[derive(Default)]
struct ConfigSync;

impl Plugin for ConfigSync {
    fn run_command(
        &mut self,
        id: &str,
        ctx: &Invocation,
        _arg: Option<&str>,
    ) -> Result<Option<String>, Error> {
        match id {
            "upload" => upload(ctx),
            "download" => download(ctx, false),
            "replace" => download(ctx, true),
            _ => Err(format!("未知命令 {id}").into()),
        }
    }

    fn handle_events(&mut self, events: &[Event], ctx: &Invocation) {
        if !events.iter().any(|event| matches!(event, Event::Scheduled))
            || !host::setting_bool("autoBackup").unwrap_or(false)
        {
            return;
        }
        if let Err(error) = automatic_backup(ctx) {
            report_automatic_error(error);
        }
    }
}

register_plugin!(ConfigSync);

struct Local {
    /// Redacted text that is safe to put on the cloud.
    files: BTreeMap<String, String>,
    /// Lines removed from each file; written back on top of a download.
    sensitive: BTreeMap<String, String>,
    /// The existing global file, or every granted path where it could be created.
    global_paths: Vec<String>,
    global_exists: bool,
}

fn upload(ctx: &Invocation) -> Result<Option<String>, Error> {
    let _task = host::begin_task("正在上传设置", false);
    let config = settings::load()?;
    let local = read_local(ctx, config.include_project)?;
    if local.files.is_empty() {
        return Err("没有可上传的设置。允许读取 settings.toml，或打开一个项目。".into());
    }
    let revision = upload_files(&config.endpoint, &local.files)?;
    remember(revision, &local.files)?;
    clear_automatic_error();
    host::notify(
        NotificationLevel::Info,
        "配置同步",
        &format!("已上传 {} 个文件，云端版本 {revision}。", local.files.len()),
    );
    Ok(None)
}

fn upload_files(endpoint: &str, files: &BTreeMap<String, String>) -> Result<u64, Error> {
    let base = stored_revision()?;
    let body = serde_json::json!({ "revision": base, "files": files });
    let response = send(
        HttpRequest::post(
            endpoint,
            serde_json::to_vec(&body).map_err(|e| e.to_string())?,
        )
        .header("authorization", settings::AUTHORIZATION)
        .header("content-type", "application/json"),
    )?;
    revision_of(&response.body)
}

fn automatic_backup(ctx: &Invocation) -> Result<(), Error> {
    let config = settings::load()?;
    if !config.auto_backup {
        return Ok(());
    }
    let elapsed = host::storage::get(AUTO_ELAPSED_KEY)?
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(0)
        .saturating_add(1);
    if elapsed < config.auto_backup_interval_minutes {
        return host::storage::set(AUTO_ELAPSED_KEY, &elapsed.to_string());
    }
    host::storage::set(AUTO_ELAPSED_KEY, "0")?;

    let mut local = read_local(ctx, config.include_project)?;
    if config.include_project && ctx.project().is_none() {
        restore_project_snapshot(&mut local.files)?;
    }
    if local.files.is_empty() {
        return Err("没有可自动备份的设置。允许读取 settings.toml，或打开一个项目。".into());
    }
    if host::storage::get(SYNCED_KEY)?.as_deref() == Some(&canonical(&local.files)) {
        clear_automatic_error();
        return Ok(());
    }

    let revision = upload_files(&config.endpoint, &local.files)?;
    remember(revision, &local.files)?;
    clear_automatic_error();
    host::notify(
        NotificationLevel::Info,
        "配置同步",
        &format!("自动备份已完成，云端版本 {revision}。"),
    );
    Ok(())
}

fn restore_project_snapshot(files: &mut BTreeMap<String, String>) -> Result<(), Error> {
    let Some(previous) = host::storage::get(SYNCED_KEY)? else {
        if stored_revision()? != 0 {
            return Err(
                "无法确认上次同步的项目设置，自动备份未上传。请打开项目后手动同步。".into(),
            );
        }
        return Ok(());
    };
    let previous: BTreeMap<String, String> = serde_json::from_str(&previous)
        .map_err(|_| "本机同步状态无法解析，自动备份未上传。请手动同步后再试。")?;
    if let Some(project) = previous.get(PROJECT_KEY) {
        files.insert(PROJECT_KEY.to_string(), project.clone());
    }
    Ok(())
}

fn report_automatic_error(error: Error) {
    let message = error.to_string();
    let previous = host::storage::get(AUTO_ERROR_KEY).ok().flatten();
    let _ = host::storage::set(AUTO_ERROR_KEY, &message);
    if previous.as_deref() != Some(&message) {
        host::notify(
            NotificationLevel::Warning,
            "自动备份未完成",
            &format!("{message} 未覆盖云端快照；将在下个周期重试。"),
        );
    }
}

fn clear_automatic_error() {
    let _ = host::storage::delete(AUTO_ERROR_KEY);
    let _ = host::storage::set(AUTO_ELAPSED_KEY, "0");
}

fn download(ctx: &Invocation, force: bool) -> Result<Option<String>, Error> {
    let _task = host::begin_task("正在下载设置", false);
    let config = settings::load()?;
    let local = read_local(ctx, config.include_project)?;
    if !force && dirty(&local)? {
        return Err("本地设置有未上传的修改。先上传，或运行「配置同步：用云端覆盖本地」。".into());
    }
    let response =
        send(HttpRequest::get(&config.endpoint).header("authorization", settings::AUTHORIZATION))?;
    let document: serde_json::Value =
        serde_json::from_slice(&response.body).map_err(|e| e.to_string())?;
    let revision = document
        .get("revision")
        .and_then(|n| n.as_u64())
        .ok_or("云端响应没有 revision")?;
    let remote = files_of(&document)?;
    apply(ctx, &local, &remote)?;
    remember(revision, &remote)?;
    clear_automatic_error();
    host::notify(
        NotificationLevel::Info,
        "配置同步",
        &format!("已写回云端版本 {revision}。重新打开设置或重启 OpenIDEA 后生效。"),
    );
    Ok(None)
}

fn send(request: HttpRequest) -> Result<openidea_plugin::HttpResponse, Error> {
    let response = host::fetch(&request)?;
    if response.status == 409 {
        return Err("云端快照已更新。先下载，再上传。".into());
    }
    if response.status == 404 {
        return Err("云端还没有快照。".into());
    }
    if matches!(response.status, 401 | 403) {
        return Err(format!("云端认证失败（HTTP {}）。请检查访问令牌。", response.status).into());
    }
    if !(200..300).contains(&response.status) {
        return Err(format!("云端返回 HTTP {}。", response.status).into());
    }
    Ok(response)
}

fn read_local(ctx: &Invocation, include_project: bool) -> Result<Local, Error> {
    let mut files = BTreeMap::new();
    let mut sensitive = BTreeMap::new();
    let (global_paths, global_text) = read_global()?;
    let global_exists = global_text.is_some();
    if let Some(text) = global_text {
        let (syncable, secret) = sensitive::split(&text)?;
        files.insert(GLOBAL_KEY.to_string(), syncable);
        if !secret.is_empty() {
            sensitive.insert(GLOBAL_KEY.to_string(), secret);
        }
    }
    if include_project
        && let Some(project) = ctx.project()
        && let Some(text) = read_project(&project)?
    {
        let (syncable, secret) = sensitive::split(&text)?;
        files.insert(PROJECT_KEY.to_string(), syncable);
        if !secret.is_empty() {
            sensitive.insert(PROJECT_KEY.to_string(), secret);
        }
    }
    Ok(Local {
        files,
        sensitive,
        global_paths,
        global_exists,
    })
}

fn read_global() -> Result<(Vec<String>, Option<String>), Error> {
    let mut missing = Vec::new();
    for path in GLOBAL_CANDIDATES {
        match host::fs::read_file(path) {
            Ok(text) => return Ok((vec![path.to_string()], Some(text))),
            Err(Error::NotFound(_)) => missing.push(path.to_string()),
            Err(Error::Denied(_)) => {}
            Err(error) => return Err(error),
        }
    }
    Ok((missing, None))
}

fn write_global(paths: &[String], body: &str, creating: bool) -> Result<(), Error> {
    if paths.is_empty() {
        return Err("云端有全局设置，但这台电脑没有允许写入 settings.toml。".into());
    }
    let mut missed = None;
    for path in paths {
        match host::fs::write_file(path, body) {
            Ok(()) => return Ok(()),
            // A missing config directory means this path is another OS. Try the next grant.
            Err(Error::Invalid(message)) if creating => missed = Some(Error::Invalid(message)),
            Err(error) => return Err(error),
        }
    }
    Err(missed.unwrap_or_else(|| "无法写入 settings.toml".into()))
}

fn read_project(project: &Project) -> Result<Option<String>, Error> {
    match project.read_file(PROJECT_REL) {
        Ok(text) => Ok(Some(text)),
        Err(Error::NotFound(_) | Error::Denied(_)) => Ok(None),
        Err(error) => Err(error),
    }
}

fn apply(ctx: &Invocation, local: &Local, remote: &BTreeMap<String, String>) -> Result<(), Error> {
    if remote.contains_key(PROJECT_KEY) && ctx.project().is_none() {
        return Err("云端有项目设置。打开一个项目后再下载。".into());
    }
    let global = remote
        .get(GLOBAL_KEY)
        .map(|text| {
            let secret = local
                .sensitive
                .get(GLOBAL_KEY)
                .map(String::as_str)
                .unwrap_or("");
            sensitive::merge(text, secret)
        })
        .transpose()?;
    let project = remote
        .get(PROJECT_KEY)
        .map(|text| {
            let secret = local
                .sensitive
                .get(PROJECT_KEY)
                .map(String::as_str)
                .unwrap_or("");
            sensitive::merge(text, secret)
        })
        .transpose()?;
    if let Some(body) = global {
        write_global(&local.global_paths, &body, !local.global_exists)?;
    }
    if let Some(body) = project {
        ctx.project()
            .ok_or("没有打开的项目")?
            .write_file(PROJECT_REL, &body)?;
    }
    Ok(())
}

fn dirty(local: &Local) -> Result<bool, Error> {
    let current = canonical(&local.files);
    match host::storage::get(SYNCED_KEY)? {
        Some(previous) => Ok(previous != current),
        None => Ok(!local.files.is_empty()),
    }
}

fn stored_revision() -> Result<u64, Error> {
    Ok(host::storage::get(REV_KEY)?
        .and_then(|value| value.parse().ok())
        .unwrap_or(0))
}

fn remember(revision: u64, files: &BTreeMap<String, String>) -> Result<(), Error> {
    host::storage::set(REV_KEY, &revision.to_string())?;
    host::storage::set(SYNCED_KEY, &canonical(files))?;
    Ok(())
}

fn canonical(files: &BTreeMap<String, String>) -> String {
    serde_json::to_string(files).unwrap_or_else(|_| "{}".into())
}

fn revision_of(body: &[u8]) -> Result<u64, Error> {
    let document: serde_json::Value = serde_json::from_slice(body).map_err(|e| e.to_string())?;
    document
        .get("revision")
        .and_then(|n| n.as_u64())
        .ok_or_else(|| "云端响应没有 revision".into())
}

fn files_of(document: &serde_json::Value) -> Result<BTreeMap<String, String>, Error> {
    let Some(files) = document.get("files").and_then(|value| value.as_object()) else {
        return Err("云端响应没有 files".into());
    };
    let mut out = BTreeMap::new();
    for key in [GLOBAL_KEY, PROJECT_KEY] {
        match files.get(key) {
            Some(serde_json::Value::String(text)) => {
                out.insert(key.to_string(), text.clone());
            }
            Some(_) => return Err(format!("云端 files 中的 {key} 必须是字符串。").into()),
            None => {}
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use openidea_plugin::mock::MockHost;

    use super::*;

    const MAC: &str = GLOBAL_CANDIDATES[0];
    static HOST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn uploads_then_refuses_a_dirty_download_until_replace() {
        let _guard = HOST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        let host = MockHost::install().with_capabilities(&[
            "storage",
            "secrets",
            "project.read",
            "project.write",
            "net:sync.example.com",
            &format!("fs.read:{MAC}"),
            &format!("fs.write:{MAC}"),
        ]);
        host.set_setting("endpoint", "\"https://sync.example.com/v1/config\"");
        host.declare_secret("token");
        host.set_secret("token", "t-1");
        host.add_external_file(MAC, "fontSize = 14\npassword = \"hunter2\"\n");
        host.add_file(PROJECT_REL, "theme = \"dark\"\ntoken = \"abc\"\n");

        let cloud = Arc::new(Mutex::new(Cloud {
            revision: 0,
            files: serde_json::json!({}),
        }));
        let handler = Arc::clone(&cloud);
        host.on_fetch(move |request| {
            let mut cloud = handler.lock().expect("cloud");
            if request.method == "GET" {
                if cloud.revision == 0 {
                    return Ok(response(404, r#"{"missing":true}"#));
                }
                let body = serde_json::json!({ "revision": cloud.revision, "files": cloud.files });
                return Ok(response(200, &body.to_string()));
            }
            let bytes = request.body.as_deref().unwrap_or(b"");
            let document: serde_json::Value =
                serde_json::from_slice(bytes).map_err(|e| Error::Failed(e.to_string()))?;
            let base = document
                .get("revision")
                .and_then(|n| n.as_u64())
                .unwrap_or(u64::MAX);
            if base != cloud.revision {
                return Ok(response(409, r#"{"error":"conflict"}"#));
            }
            cloud.files = document
                .get("files")
                .cloned()
                .unwrap_or(serde_json::json!({}));
            cloud.revision += 1;
            Ok(response(
                200,
                &format!(r#"{{"revision":{}}}"#, cloud.revision),
            ))
        });

        let mut plugin = ConfigSync;
        plugin
            .run_command("upload", &host.invocation(), None)
            .unwrap();
        let posted = &host.requests()[0];
        assert_eq!(posted.method, "POST");
        assert_eq!(
            posted
                .headers
                .iter()
                .find(|(name, _)| name == "authorization")
                .map(|(_, value)| value.as_str()),
            Some("Bearer t-1")
        );
        let posted_files =
            serde_json::from_slice::<serde_json::Value>(posted.body.as_deref().unwrap()).unwrap();
        let global = posted_files["files"][GLOBAL_KEY].as_str().unwrap();
        assert!(global.contains("fontSize"));
        assert!(!global.contains("hunter2"));
        assert!(
            !posted_files["files"][PROJECT_KEY]
                .as_str()
                .unwrap()
                .contains("abc")
        );
        assert_eq!(host.storage().get(REV_KEY).map(String::as_str), Some("1"));

        host.add_external_file(MAC, "fontSize = 18\npassword = \"hunter2\"\n");
        let refused = plugin
            .run_command("download", &host.invocation(), None)
            .unwrap_err();
        assert!(refused.to_string().contains("未上传"));

        cloud.lock().expect("cloud").revision = 9;
        let conflict = plugin
            .run_command("upload", &host.invocation(), None)
            .unwrap_err();
        assert!(conflict.to_string().contains("先下载"));

        cloud.lock().expect("cloud").revision = 1;
        plugin
            .run_command("replace", &host.invocation(), None)
            .unwrap();
        let written = host::fs::read_file(MAC).unwrap();
        assert!(written.contains("fontSize = 14"));
        assert!(written.contains("hunter2"));
        assert!(!written.contains("fontSize = 18"));
    }

    #[test]
    fn http_errors_do_not_echo_response_secrets() {
        let _guard = HOST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        let host = MockHost::install().with_capabilities(&["net:sync.example.com"]);
        host.on_fetch(|_| Ok(response(401, r#"{"password":"do-not-leak"}"#)));
        let error = send(HttpRequest::get("https://sync.example.com/config"))
            .unwrap_err()
            .to_string();
        assert!(error.contains("401"));
        assert!(!error.contains("do-not-leak"));
        assert!(!error.contains("password"));
    }

    #[test]
    fn settings_require_a_bearer_token() {
        let _guard = HOST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        let host = MockHost::install().with_capabilities(&["secrets"]);
        host.declare_secret("token");
        host.set_setting("endpoint", "\"https://sync.example.com/config\"");
        host.set_setting("autoBackup", "true");
        host.set_setting("autoBackupIntervalMinutes", "1");
        let error = settings::load().unwrap_err().to_string();
        assert!(error.contains("访问令牌"));
        host.set_secret("token", "t-1");
        let config = settings::load().unwrap();
        assert!(config.auto_backup);
        assert_eq!(config.auto_backup_interval_minutes, 1);
    }

    #[test]
    fn automatic_backup_waits_for_interval_and_skips_unchanged_files() {
        let _guard = HOST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        let host = automatic_host();
        host.set_setting("autoBackupIntervalMinutes", "2");
        host.on_fetch(|request| {
            let body: serde_json::Value =
                serde_json::from_slice(request.body.as_deref().unwrap()).unwrap();
            let revision = body["revision"].as_u64().unwrap() + 1;
            Ok(response(200, &format!(r#"{{"revision":{revision}}}"#)))
        });
        let mut plugin = ConfigSync;
        let events = [Event::Scheduled];

        plugin.handle_events(&events, &host.invocation());
        assert_eq!(host.requests().len(), 0);
        plugin.handle_events(&events, &host.invocation());
        assert_eq!(host.requests().len(), 1);
        plugin.handle_events(&events, &host.invocation());
        plugin.handle_events(&events, &host.invocation());
        assert_eq!(host.requests().len(), 1);

        host.add_external_file(MAC, "fontSize = 18\n");
        plugin.handle_events(&events, &host.invocation());
        assert_eq!(host.requests().len(), 1);
        plugin.handle_events(&events, &host.invocation());
        assert_eq!(host.requests().len(), 2);
        let second: serde_json::Value =
            serde_json::from_slice(host.requests()[1].body.as_deref().unwrap()).unwrap();
        assert_eq!(second["revision"], 1);
        assert_eq!(second["files"][GLOBAL_KEY], "fontSize = 18\n");
    }

    #[test]
    fn automatic_backup_restores_project_snapshot_without_project_context() {
        let _guard = HOST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        let host = automatic_host();
        host.add_file(PROJECT_REL, "theme = \"dark\"\n");
        host.on_fetch(|request| {
            let body: serde_json::Value =
                serde_json::from_slice(request.body.as_deref().unwrap()).unwrap();
            let revision = body["revision"].as_u64().unwrap() + 1;
            Ok(response(200, &format!(r#"{{"revision":{revision}}}"#)))
        });
        let mut plugin = ConfigSync;
        plugin
            .run_command("upload", &host.invocation(), None)
            .unwrap();

        host.set_project_root(None);
        host.add_external_file(MAC, "fontSize = 18\n");
        plugin.handle_events(&[Event::Scheduled], &host.invocation());

        let requests = host.requests();
        assert_eq!(requests.len(), 2);
        let body: serde_json::Value =
            serde_json::from_slice(requests[1].body.as_deref().unwrap()).unwrap();
        assert_eq!(body["files"][PROJECT_KEY], "theme = \"dark\"\n");
        assert_eq!(body["files"][GLOBAL_KEY], "fontSize = 18\n");
    }

    #[test]
    fn automatic_backup_conflict_preserves_revision_and_deduplicates_notification() {
        let _guard = HOST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        let host = automatic_host();
        host.on_fetch(|_| Ok(response(409, r#"{"token":"do-not-leak"}"#)));
        let mut plugin = ConfigSync;
        let events = [Event::Scheduled];
        plugin.handle_events(&events, &host.invocation());
        plugin.handle_events(&events, &host.invocation());

        assert_eq!(host.requests().len(), 2);
        assert_eq!(host.storage().get(REV_KEY), None);
        let notifications = host.notifications();
        assert_eq!(notifications.len(), 1);
        assert!(notifications[0].body.contains("先下载"));
        assert!(!notifications[0].body.contains("do-not-leak"));
    }

    #[test]
    fn response_payloads_are_validated_without_echoing_secrets() {
        let error = revision_of(br#"{"token":"json-secret""#)
            .unwrap_err()
            .to_string();
        assert!(!error.contains("json-secret"));
        assert!(revision_of(br#"{"files":{}}"#).is_err());
        assert!(files_of(&serde_json::json!({"revision": 1})).is_err());
        assert!(files_of(&serde_json::json!({"files": {"global/settings.toml": 42}})).is_err());
    }

    #[test]
    fn invalid_remote_project_does_not_partially_write_global() {
        let _guard = HOST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        let host = MockHost::install().with_capabilities(&[
            "project.write",
            &format!("fs.read:{MAC}"),
            &format!("fs.write:{MAC}"),
        ]);
        host.add_external_file(MAC, "fontSize = 14\n");
        let local = Local {
            files: BTreeMap::new(),
            sensitive: BTreeMap::new(),
            global_paths: vec![MAC.to_string()],
            global_exists: true,
        };
        let remote = BTreeMap::from([
            (GLOBAL_KEY.to_string(), "fontSize = 18\n".to_string()),
            (
                PROJECT_KEY.to_string(),
                "token = \"broken-remote".to_string(),
            ),
        ]);
        let error = apply(&host.invocation(), &local, &remote).unwrap_err();
        assert!(error.to_string().contains("TOML"));
        assert_eq!(host::fs::read_file(MAC).unwrap(), "fontSize = 14\n");
    }

    #[test]
    fn malformed_local_settings_are_not_uploaded_or_exposed() {
        let _guard = HOST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        let host = automatic_host();
        host.add_external_file(MAC, "password = \"local-parse-secret");
        let mut plugin = ConfigSync;
        let error = plugin
            .run_command("upload", &host.invocation(), None)
            .unwrap_err()
            .to_string();
        assert!(error.contains("TOML"));
        assert!(!error.contains("local-parse-secret"));
        assert!(host.requests().is_empty());
        assert_eq!(host.storage().get(REV_KEY), None);
    }

    #[test]
    fn remote_project_requires_an_open_project_before_any_write() {
        let _guard = HOST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        let host = MockHost::install()
            .with_capabilities(&[&format!("fs.read:{MAC}"), &format!("fs.write:{MAC}")]);
        host.set_project_root(None);
        host.add_external_file(MAC, "fontSize = 14\n");
        let local = Local {
            files: BTreeMap::new(),
            sensitive: BTreeMap::new(),
            global_paths: vec![MAC.to_string()],
            global_exists: true,
        };
        let remote = BTreeMap::from([
            (GLOBAL_KEY.to_string(), "fontSize = 18\n".to_string()),
            (PROJECT_KEY.to_string(), "theme = \"dark\"\n".to_string()),
        ]);
        let error = apply(&host.invocation(), &local, &remote)
            .unwrap_err()
            .to_string();
        assert!(error.contains("打开一个项目"));
        assert_eq!(host::fs::read_file(MAC).unwrap(), "fontSize = 14\n");
    }

    #[test]
    fn failed_write_does_not_update_revision() {
        let _guard = HOST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        let host = MockHost::install().with_capabilities(&[
            "storage",
            "secrets",
            "net:sync.example.com",
            &format!("fs.read:{MAC}"),
        ]);
        host.set_setting("endpoint", "\"https://sync.example.com/config\"");
        host.declare_secret("token");
        host.set_secret("token", "t-1");
        host.add_external_file(MAC, "fontSize = 14\n");
        host.on_fetch(|_| {
            Ok(response(
                200,
                r#"{"revision":7,"files":{"global/settings.toml":"fontSize = 18\n"}}"#,
            ))
        });
        let mut plugin = ConfigSync;
        assert!(
            plugin
                .run_command("replace", &host.invocation(), None)
                .is_err()
        );
        assert_eq!(host::fs::read_file(MAC).unwrap(), "fontSize = 14\n");
        assert_eq!(host.storage().get(REV_KEY), None);
        assert_eq!(host.storage().get(SYNCED_KEY), None);
    }

    fn automatic_host() -> MockHost {
        let host = MockHost::install().with_capabilities(&[
            "storage",
            "secrets",
            "project.read",
            "project.write",
            "net:sync.example.com",
            &format!("fs.read:{MAC}"),
            &format!("fs.write:{MAC}"),
        ]);
        host.set_setting("endpoint", "\"https://sync.example.com/config\"");
        host.set_setting("autoBackup", "true");
        host.set_setting("autoBackupIntervalMinutes", "1");
        host.declare_secret("token");
        host.set_secret("token", "t-1");
        host.add_external_file(MAC, "fontSize = 14\n");
        host
    }

    struct Cloud {
        revision: u64,
        files: serde_json::Value,
    }

    fn response(status: u16, body: &str) -> openidea_plugin::HttpResponse {
        openidea_plugin::HttpResponse {
            status,
            headers: Vec::new(),
            body: body.as_bytes().to_vec(),
        }
    }
}
