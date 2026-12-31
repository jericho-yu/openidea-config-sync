mod sensitive;
mod settings;
mod ssh;
mod token_dialog;

use std::collections::BTreeMap;

use openidea_plugin::{
    Error, Event, HttpRequest, Invocation, NotificationLevel, Plugin, Project, host,
    register_plugin,
    views::{View, ViewEvent, Viewport, Views},
};
use settings::Remote;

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
const TARGET_KEY: &str = "target";
const AUTO_ELAPSED_KEY: &str = "autoBackupElapsedMinutes";
const AUTO_ERROR_KEY: &str = "autoBackupError";

#[derive(Default)]
struct ConfigSync {
    token_dialog_target: Option<String>,
}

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
            "test" => test_connection(),
            "set-token" => token_dialog::open(&mut self.token_dialog_target).map(|()| None),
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

impl Views for ConfigSync {
    // The only view is a web page of the package, which the host loads itself.
    fn render(&mut self, view: &str, _: Option<Viewport>, _: &Invocation) -> Result<View, Error> {
        Err(Error::NotFound(view.to_string()))
    }

    fn handle(&mut self, view: &str, event: ViewEvent, _: &Invocation) -> Result<(), Error> {
        if view == token_dialog::VIEW {
            token_dialog::handle(&mut self.token_dialog_target, event)?;
        }
        Ok(())
    }
}

register_plugin!(ConfigSync, views);

/// What the cloud holds.
#[derive(Debug)]
struct Snapshot {
    revision: u64,
    files: BTreeMap<String, String>,
}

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
    let revision = push(&config.remote, &local.files)?;
    remember(&config.remote, revision, &local.files)?;
    clear_automatic_error();
    host::notify(
        NotificationLevel::Info,
        "配置同步",
        &format!("已上传 {} 个文件，云端版本 {revision}。", local.files.len()),
    );
    Ok(None)
}

fn test_connection() -> Result<Option<String>, Error> {
    let _task = host::begin_task("正在测试连接", false);
    let config = settings::load()?;
    let message = match (fetch(&config.remote)?, &config.remote) {
        (Some(snapshot), _) => format!("连接正常，云端版本 {}。", snapshot.revision),
        (None, Remote::Ssh(_)) => "连接正常，云端还没有快照，可以上传。".to_string(),
        // The protocol answers 404 for an empty cloud, and so does any server without the route.
        (None, Remote::Http(_)) => {
            "服务器返回 404：云端还没有快照，或者这个地址不是快照接口。".to_string()
        }
    };
    host::notify(NotificationLevel::Info, "配置同步", &message);
    Ok(None)
}

fn fetch(remote: &Remote) -> Result<Option<Snapshot>, Error> {
    let target = match remote {
        Remote::Ssh(target) => return ssh::fetch(target),
        Remote::Http(target) => target,
    };
    let request = HttpRequest::get(target.url()).header("authorization", &target.authorization()?);
    let Some(response) = send(request)? else {
        return Ok(None);
    };
    let document = json(&response.body)?;
    Ok(Some(Snapshot {
        revision: revision_of(&document)?,
        files: files_of(&document)?,
    }))
}

fn push(remote: &Remote, files: &BTreeMap<String, String>) -> Result<u64, Error> {
    let base = stored_revision(remote)?;
    let target = match remote {
        Remote::Ssh(target) => return ssh::push(target, base, files),
        Remote::Http(target) => target,
    };
    let authorization = target.authorization()?;
    let body = serde_json::json!({ "revision": base, "files": files });
    let request = HttpRequest::post(target.url(), request_body(&body)?)
        .header("authorization", &authorization)
        .header("content-type", "application/json");
    let response = send(request)?.ok_or(NOT_AN_ENDPOINT)?;
    revision_of(&json(&response.body)?)
}

/// Since plugin API 1.23 the host fills `{{secret:…}}` in request bodies too. Settings may
/// come from another server, so the placeholder is escaped as JSON: the server reads the same
/// text, and the host never puts another address's token into the body.
fn request_body(body: &serde_json::Value) -> Result<Vec<u8>, Error> {
    let text = serde_json::to_string(body).map_err(|e| e.to_string())?;
    // `{{` can only occur inside a JSON string.
    Ok(text.replace("{{secret:", "{\\u007bsecret:").into_bytes())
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
        restore_project_snapshot(&config.remote, &mut local.files)?;
    }
    if local.files.is_empty() {
        return Err("没有可自动备份的设置。允许读取 settings.toml，或打开一个项目。".into());
    }
    if synced(&config.remote)?.as_deref() == Some(&canonical(&local.files)) {
        clear_automatic_error();
        return Ok(());
    }

    // Without a task the host stops the call after a few seconds, too soon for a slow SSH login.
    let _task = host::begin_task("正在自动备份设置", false);
    let revision = push(&config.remote, &local.files)?;
    remember(&config.remote, revision, &local.files)?;
    clear_automatic_error();
    host::notify(
        NotificationLevel::Info,
        "配置同步",
        &format!("自动备份已完成，云端版本 {revision}。"),
    );
    Ok(())
}

fn restore_project_snapshot(
    remote: &Remote,
    files: &mut BTreeMap<String, String>,
) -> Result<(), Error> {
    // Unbound or foreign snapshots must not be reused: they may belong to another server.
    if !known(remote)? {
        return Err("无法确认上次同步的项目设置，自动备份未上传。请打开项目后手动同步。".into());
    }
    let Some(previous) = synced(remote)? else {
        if stored_revision(remote)? != 0 {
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
    if !force && dirty(&config.remote, &local)? {
        return Err("本地设置有未上传的修改。先上传，或运行「配置同步：用云端覆盖本地」。".into());
    }
    let Snapshot {
        revision,
        mut files,
    } = fetch(&config.remote)?.ok_or("云端还没有快照。请先上传。")?;
    if !config.include_project {
        files.remove(PROJECT_KEY);
    }
    apply(ctx, &local, &files)?;
    remember(&config.remote, revision, &files)?;
    clear_automatic_error();
    host::notify(
        NotificationLevel::Info,
        "配置同步",
        &format!("已写回云端版本 {revision}。重新打开设置或重启 OpenIDEA 后生效。"),
    );
    Ok(None)
}

const NOT_AN_ENDPOINT: &str =
    "这个地址不是快照接口。请填写服务器上快照接口的完整地址，或把连接方式改为 SSH。";

/// `None` is a 404.
fn send(request: HttpRequest) -> Result<Option<openidea_plugin::HttpResponse>, Error> {
    let response = host::fetch(&request)?;
    if response.status == 409 {
        return Err("云端快照已更新。先下载，再上传。".into());
    }
    if response.status == 404 {
        return Ok(None);
    }
    if response.status == 405 {
        return Err(NOT_AN_ENDPOINT.into());
    }
    if matches!(response.status, 401 | 403) {
        return Err(format!("云端认证失败（HTTP {}）。请检查访问令牌。", response.status).into());
    }
    if !(200..300).contains(&response.status) {
        return Err(format!("云端返回 HTTP {}。", response.status).into());
    }
    Ok(Some(response))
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

fn dirty(remote: &Remote, local: &Local) -> Result<bool, Error> {
    let current = canonical(&local.files);
    match synced(remote)? {
        Some(previous) => Ok(previous != current),
        None => Ok(!local.files.is_empty()),
    }
}

/// Whether the stored revision and files describe this remote. After switching to another
/// one they mean nothing, and using them would report a conflict that never clears.
/// Snapshots saved before `target` existed are also unknown: they are not bound to a server.
fn known(remote: &Remote) -> Result<bool, Error> {
    Ok(host::storage::get(TARGET_KEY)?.as_deref() == Some(remote.id().as_str()))
}

fn synced(remote: &Remote) -> Result<Option<String>, Error> {
    if !known(remote)? {
        return Ok(None);
    }
    host::storage::get(SYNCED_KEY)
}

fn stored_revision(remote: &Remote) -> Result<u64, Error> {
    if !known(remote)? {
        return Ok(0);
    }
    Ok(host::storage::get(REV_KEY)?
        .and_then(|value| value.parse().ok())
        .unwrap_or(0))
}

fn remember(remote: &Remote, revision: u64, files: &BTreeMap<String, String>) -> Result<(), Error> {
    host::storage::set(TARGET_KEY, &remote.id())?;
    host::storage::set(REV_KEY, &revision.to_string())?;
    host::storage::set(SYNCED_KEY, &canonical(files))?;
    Ok(())
}

fn canonical(files: &BTreeMap<String, String>) -> String {
    serde_json::to_string(files).unwrap_or_else(|_| "{}".into())
}

/// A web page here means the address is a site, not the snapshot route.
fn json(body: &[u8]) -> Result<serde_json::Value, Error> {
    serde_json::from_slice(body).map_err(|_| NOT_AN_ENDPOINT.into())
}

fn revision_of(document: &serde_json::Value) -> Result<u64, Error> {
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
    use crate::settings::HttpTarget;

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
        store_token(&host, "https://sync.example.com/v1/config", "t-1");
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

        let mut plugin = ConfigSync::default();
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
        let host = MockHost::install().with_capabilities(&["secrets", "storage"]);
        host.set_setting("endpoint", "\"https://sync.example.com/config\"");
        host.set_setting("autoBackup", "true");
        host.set_setting("autoBackupIntervalMinutes", "1");
        let error = settings::load().unwrap_err().to_string();
        assert!(error.contains("访问令牌"));
        store_token(&host, "https://sync.example.com/config", "t-1");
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
        let mut plugin = ConfigSync::default();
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
        let mut plugin = ConfigSync::default();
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
    fn automatic_backup_does_not_reuse_unbound_legacy_project_snapshot() {
        let _guard = HOST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        let host = token_host();
        let marker = "marker = \"from-a\"\n";
        let legacy = BTreeMap::from([
            (GLOBAL_KEY.to_string(), "fontSize = 14\n".to_string()),
            (PROJECT_KEY.to_string(), marker.to_string()),
        ]);
        host::storage::set(REV_KEY, "7").unwrap();
        host::storage::set(SYNCED_KEY, &canonical(&legacy)).unwrap();
        store_token(&host, B, "token-b");
        use_endpoint(&host, B);
        host.set_project_root(None);
        host.add_external_file(MAC, "fontSize = 18\n");
        host.on_fetch(|request| {
            let body: serde_json::Value =
                serde_json::from_slice(request.body.as_deref().unwrap()).unwrap();
            let revision = body["revision"].as_u64().unwrap() + 1;
            Ok(response(200, &format!(r#"{{"revision":{revision}}}"#)))
        });

        let mut plugin = ConfigSync::default();
        plugin.handle_events(&[Event::Scheduled], &host.invocation());

        assert!(host.requests().is_empty());
        let notifications = host.notifications();
        assert_eq!(notifications.len(), 1);
        assert!(notifications[0].body.contains("手动同步"));
        assert!(!notifications[0].body.contains("from-a"));
        assert_eq!(host.storage().get(REV_KEY).map(String::as_str), Some("7"));
        assert_eq!(host.storage().get(TARGET_KEY), None);

        host.set_project_root(Some("/project"));
        host.add_file(PROJECT_REL, "theme = \"dark\"\n");
        plugin
            .run_command("upload", &host.invocation(), None)
            .unwrap();
        assert_eq!(host.requests().len(), 1);
        let uploaded: serde_json::Value =
            serde_json::from_slice(host.requests()[0].body.as_deref().unwrap()).unwrap();
        assert_eq!(uploaded["revision"], 0);
        assert_eq!(uploaded["files"][PROJECT_KEY], "theme = \"dark\"\n");
        assert_ne!(uploaded["files"][PROJECT_KEY], marker);
        assert_eq!(host.storage().get(TARGET_KEY).map(String::as_str), Some(B));

        host.set_project_root(None);
        host.add_external_file(MAC, "fontSize = 20\n");
        plugin.handle_events(&[Event::Scheduled], &host.invocation());
        assert_eq!(host.requests().len(), 2);
        let backup: serde_json::Value =
            serde_json::from_slice(host.requests()[1].body.as_deref().unwrap()).unwrap();
        assert_eq!(backup["files"][PROJECT_KEY], "theme = \"dark\"\n");
        assert_eq!(backup["files"][GLOBAL_KEY], "fontSize = 20\n");
        assert!(!backup.to_string().contains("from-a"));
    }

    #[test]
    fn download_skips_project_settings_when_project_sync_is_disabled() {
        let _guard = HOST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        let host = automatic_host();
        host.set_setting("includeProject", "false");
        let local_project = "theme = \"local\"\ntoken = \"keep-me\"\n";
        host.add_file(PROJECT_REL, local_project);
        let baseline = BTreeMap::from([(GLOBAL_KEY.to_string(), "fontSize = 14\n".to_string())]);
        host::storage::set(TARGET_KEY, "https://sync.example.com/config").unwrap();
        host::storage::set(REV_KEY, "1").unwrap();
        host::storage::set(SYNCED_KEY, &canonical(&baseline)).unwrap();
        host.on_fetch(|_| {
            Ok(response(
                200,
                r#"{"revision":2,"files":{"global/settings.toml":"fontSize = 18\n","project/settings.toml":"theme = \"remote\"\n"}}"#,
            ))
        });

        let mut plugin = ConfigSync::default();
        plugin
            .run_command("download", &host.invocation(), None)
            .unwrap();
        assert_eq!(
            host.invocation()
                .project()
                .unwrap()
                .read_file(PROJECT_REL)
                .unwrap(),
            local_project
        );
        assert_eq!(host::fs::read_file(MAC).unwrap(), "fontSize = 18\n");
        let synced = host.storage().get(SYNCED_KEY).cloned().unwrap();
        assert!(!synced.contains(PROJECT_KEY), "{synced}");
        assert!(synced.contains("fontSize = 18"));

        plugin
            .run_command("replace", &host.invocation(), None)
            .unwrap();
        assert_eq!(
            host.invocation()
                .project()
                .unwrap()
                .read_file(PROJECT_REL)
                .unwrap(),
            local_project
        );
        let synced = host.storage().get(SYNCED_KEY).cloned().unwrap();
        assert!(!synced.contains(PROJECT_KEY), "{synced}");
    }

    #[test]
    fn automatic_backup_conflict_preserves_revision_and_deduplicates_notification() {
        let _guard = HOST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        let host = automatic_host();
        host.on_fetch(|_| Ok(response(409, r#"{"token":"do-not-leak"}"#)));
        let mut plugin = ConfigSync::default();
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
        let error = json(br#"{"token":"json-secret""#).unwrap_err().to_string();
        assert!(!error.contains("json-secret"));
        assert!(revision_of(&serde_json::json!({"files": {}})).is_err());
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
        let mut plugin = ConfigSync::default();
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
        store_token(&host, "https://sync.example.com/config", "t-1");
        host.add_external_file(MAC, "fontSize = 14\n");
        host.on_fetch(|_| {
            Ok(response(
                200,
                r#"{"revision":7,"files":{"global/settings.toml":"fontSize = 18\n"}}"#,
            ))
        });
        let mut plugin = ConfigSync::default();
        assert!(
            plugin
                .run_command("replace", &host.invocation(), None)
                .is_err()
        );
        assert_eq!(host::fs::read_file(MAC).unwrap(), "fontSize = 14\n");
        assert_eq!(host.storage().get(REV_KEY), None);
        assert_eq!(host.storage().get(SYNCED_KEY), None);
    }

    /// Answers like the remote scripts, with the snapshot file held in memory.
    fn ssh_host() -> (MockHost, Arc<Mutex<Option<String>>>) {
        let host = MockHost::install().with_capabilities(&[
            "storage",
            "project.read",
            "project.write",
            "process:ssh",
            &format!("fs.read:{MAC}"),
            &format!("fs.write:{MAC}"),
        ]);
        host.set_setting("transport", "\"ssh\"");
        host.set_setting("sshHost", "\"me@192.0.2.1\"");
        host.set_setting("autoBackup", "true");
        host.set_setting("autoBackupIntervalMinutes", "1");
        host.add_external_file(MAC, "fontSize = 14\n");
        let file = Arc::new(Mutex::new(None::<String>));
        let stored = Arc::clone(&file);
        host.on_process("ssh", move |args, stdin| {
            let mut stored = stored.lock().expect("snapshot");
            let remote = args.last().expect("remote command");
            let Some(body) = stdin else {
                return Ok(match stored.as_deref() {
                    Some(text) => {
                        output(0, &format!("motd\nopenidea-config-sync:begin\n{text}"), "")
                    }
                    None => output(44, "", ""),
                });
            };
            let current = stored
                .as_deref()
                .and_then(|text| text.lines().next())
                .unwrap_or("0")
                .to_string();
            if !remote.ends_with(&format!(" sh {current} {}", body.len())) {
                return Ok(output(49, "", ""));
            }
            *stored = Some(body.to_string());
            Ok(output(0, "", ""))
        });
        (host, file)
    }

    fn output(status: i32, stdout: &str, stderr: &str) -> openidea_plugin::ProcessOutput {
        openidea_plugin::ProcessOutput {
            status: Some(status),
            stdout: stdout.to_string(),
            stderr: stderr.to_string(),
        }
    }

    #[test]
    fn ssh_uploads_conflicts_and_replaces_without_a_token() {
        let _guard = HOST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        let (host, file) = ssh_host();
        let mut plugin = ConfigSync::default();
        let mut run = |id: &str| plugin.run_command(id, &host.invocation(), None);

        run("test").unwrap();
        assert!(run("replace").unwrap_err().to_string().contains("先上传"));
        run("upload").unwrap();
        run("upload").unwrap();
        assert_eq!(host.storage().get(REV_KEY).map(String::as_str), Some("2"));
        assert!(file.lock().unwrap().as_deref().unwrap().starts_with("2\n"));

        *file.lock().unwrap() =
            Some("5\n{\"global/settings.toml\":\"fontSize = 20\\n\"}\n".to_string());
        assert!(run("upload").unwrap_err().to_string().contains("先下载"));
        run("download").unwrap();
        assert_eq!(host::fs::read_file(MAC).unwrap(), "fontSize = 20\n");
        assert_eq!(host.storage().get(REV_KEY).map(String::as_str), Some("5"));
        assert!(host.requests().is_empty());
    }

    #[test]
    fn ssh_login_failure_explains_the_key_setup() {
        let _guard = HOST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        let (host, _) = ssh_host();
        host.on_process("ssh", |_, _| {
            Ok(output(255, "", "Permission denied (publickey,password)."))
        });
        let error = ConfigSync::default()
            .run_command("upload", &host.invocation(), None)
            .unwrap_err()
            .to_string();
        assert!(error.contains("ssh-copy-id"), "{error}");
        assert_eq!(host.storage().get(REV_KEY), None);
    }

    #[test]
    fn automatic_backup_runs_over_ssh() {
        let _guard = HOST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        let (host, file) = ssh_host();
        let mut plugin = ConfigSync::default();
        plugin.handle_events(&[Event::Scheduled], &host.invocation());
        plugin.handle_events(&[Event::Scheduled], &host.invocation());
        assert_eq!(host.process_runs().len(), 1);
        assert!(file.lock().unwrap().as_deref().unwrap().starts_with("1\n"));
    }

    #[test]
    fn switching_the_remote_forgets_the_old_revision() {
        let _guard = HOST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        let (host, _) = ssh_host();
        // State left by 0.1.1, which stored no target and is therefore unbound.
        host::storage::set(REV_KEY, "7").unwrap();
        let http = Remote::Http(HttpTarget::new("https://sync.example.com/config").unwrap());
        assert_eq!(stored_revision(&http).unwrap(), 0);
        ConfigSync::default()
            .run_command("upload", &host.invocation(), None)
            .unwrap();
        assert_eq!(host.storage().get(REV_KEY).map(String::as_str), Some("1"));
        assert_eq!(stored_revision(&http).unwrap(), 0);
    }

    #[test]
    fn a_web_page_is_reported_as_the_wrong_address() {
        let _guard = HOST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        let host = automatic_host();
        host.on_fetch(|_| Ok(response(200, "<!doctype html>")));
        let mut plugin = ConfigSync::default();
        for id in ["test", "upload", "replace"] {
            let error = plugin
                .run_command(id, &host.invocation(), None)
                .unwrap_err()
                .to_string();
            assert!(error.contains("不是快照接口"), "{id}: {error}");
        }
        assert_eq!(host.storage().get(REV_KEY), None);
    }

    const A: &str = "https://a.example.com/config";
    const B: &str = "https://b.example.com/config";

    fn secret_of(url: &str) -> String {
        HttpTarget::new(url).unwrap().secret().to_string()
    }

    fn store_token(host: &MockHost, url: &str, token: &str) {
        host.set_secret(&secret_of(url), token);
    }

    fn use_endpoint(host: &MockHost, url: &str) {
        host.set_setting("endpoint", &serde_json::json!(url).to_string());
    }

    fn token_host() -> MockHost {
        let host = MockHost::install().with_capabilities(&[
            "storage",
            "secrets",
            "project.read",
            "project.write",
            "net:a.example.com",
            "net:b.example.com",
            &format!("fs.read:{MAC}"),
            &format!("fs.write:{MAC}"),
        ]);
        use_endpoint(&host, A);
        host.set_setting("autoBackup", "true");
        host.set_setting("autoBackupIntervalMinutes", "1");
        host.declare_secret(&secret_of(A));
        host.declare_secret(&secret_of(B));
        host.add_external_file(MAC, "fontSize = 14\n");
        host.on_fetch(|_| {
            Ok(response(
                200,
                r#"{"revision":1,"files":{"global/settings.toml":"fontSize = 14\n"}}"#,
            ))
        });
        host
    }

    fn dialog(host: &MockHost, plugin: &mut ConfigSync, text: String) -> serde_json::Value {
        let before = host.view_messages().len();
        plugin
            .handle(
                token_dialog::VIEW,
                ViewEvent::Message(text),
                &host.invocation(),
            )
            .unwrap();
        let messages = host.view_messages();
        assert_eq!(messages.len(), before + 1);
        assert_eq!(messages[before].0, token_dialog::VIEW);
        serde_json::from_str(&messages[before].1).unwrap()
    }

    fn open_dialog(host: &MockHost, plugin: &mut ConfigSync) -> serde_json::Value {
        plugin
            .run_command("set-token", &host.invocation(), None)
            .unwrap();
        assert_eq!(host.revealed_views().last().unwrap(), token_dialog::VIEW);
        dialog(host, plugin, r#"{"type":"load"}"#.into())
    }

    fn close_dialog(host: &MockHost, plugin: &mut ConfigSync) {
        let closed = ViewEvent::Other {
            kind: "closed".into(),
            data: "{}".into(),
        };
        plugin
            .handle(token_dialog::VIEW, closed, &host.invocation())
            .unwrap();
    }

    fn save(
        host: &MockHost,
        plugin: &mut ConfigSync,
        shown: &serde_json::Value,
        token: &str,
    ) -> serde_json::Value {
        let message =
            serde_json::json!({ "type": "save", "target": shown["target"], "token": token });
        dialog(host, plugin, message.to_string())
    }

    fn enter_token(host: &MockHost, plugin: &mut ConfigSync, token: &str) {
        let before = host.requests().len();
        let shown = open_dialog(host, plugin);
        assert_eq!(save(host, plugin, &shown, token)["type"], "saved");
        close_dialog(host, plugin);
        assert_eq!(host.requests().len(), before, "saving sends nothing");
    }

    fn assert_nothing_leaked(host: &MockHost) {
        let mut seen = format!("{:?}", host.storage());
        for notification in host.notifications() {
            seen.push_str(&notification.body);
        }
        for (_, message) in host.view_messages() {
            seen.push_str(&message);
        }
        for token in ["token-a", "token-b"] {
            assert!(!seen.contains(token), "{seen}");
        }
    }

    fn assert_no_requests(host: &MockHost, plugin: &mut ConfigSync, label: &str) {
        let before = host.requests().len();
        for id in ["test", "upload", "download", "replace"] {
            let error = plugin
                .run_command(id, &host.invocation(), None)
                .unwrap_err()
                .to_string();
            assert!(error.contains("还没有访问令牌"), "{label} {id}: {error}");
            assert!(!error.contains("token-a") && !error.contains("token-b"));
        }
        plugin.handle_events(&[Event::Scheduled], &host.invocation());
        assert_eq!(host.requests().len(), before, "{label}");
        assert_nothing_leaked(host);
    }

    /// Runs every HTTP operation and checks that each one carried only this token.
    fn assert_sends_only(host: &MockHost, plugin: &mut ConfigSync, url: &str, token: &str) {
        let before = host.requests().len();
        for id in ["test", "upload", "download", "replace"] {
            plugin.run_command(id, &host.invocation(), None).unwrap();
        }
        host.add_external_file(MAC, "fontSize = 18\n");
        plugin.handle_events(&[Event::Scheduled], &host.invocation());
        let requests = host.requests();
        assert_eq!(requests.len(), before + 5, "{url}");
        for request in &requests[before..] {
            assert_eq!(request.url, url);
            let header = request
                .headers
                .iter()
                .find(|(name, _)| name == "authorization")
                .map(|(_, value)| value.clone());
            assert_eq!(
                header,
                Some(format!("Bearer {token}")),
                "{}",
                request.method
            );
        }
        assert_nothing_leaked(host);
    }

    #[test]
    fn the_legacy_shared_token_is_ignored() {
        let _guard = HOST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        let host = token_host();
        let mut plugin = ConfigSync::default();
        host.set_secret("token", "token-b");
        assert_no_requests(&host, &mut plugin, "legacy");
        // Left by 0.2.1, which bound the shared token to an address.
        host::storage::set("tokenEndpoint", "https://a.example.com:443/config").unwrap();
        assert_no_requests(&host, &mut plugin, "legacy binding");

        enter_token(&host, &mut plugin, "token-a");
        assert_sends_only(&host, &mut plugin, A, "token-a");
        assert!(host::secret_is_set("token"));
        assert!(host.storage().contains_key("tokenEndpoint"));
    }

    #[test]
    fn returning_without_saving_the_other_token_keeps_the_first() {
        let _guard = HOST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        let host = token_host();
        let mut plugin = ConfigSync::default();
        enter_token(&host, &mut plugin, "token-a");

        use_endpoint(&host, B);
        host.set_secret("token", "token-b");
        let shown = open_dialog(&host, &mut plugin);
        assert_eq!(shown["stored"], false);
        close_dialog(&host, &mut plugin);
        assert!(!host::secret_is_set(&secret_of(B)));
        assert_no_requests(&host, &mut plugin, "switched");

        use_endpoint(&host, A);
        assert_sends_only(&host, &mut plugin, A, "token-a");
    }

    #[test]
    fn each_endpoint_receives_only_its_own_token() {
        let _guard = HOST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        let host = token_host();
        let mut plugin = ConfigSync::default();
        enter_token(&host, &mut plugin, "token-a");
        use_endpoint(&host, B);
        enter_token(&host, &mut plugin, "token-b");
        assert_sends_only(&host, &mut plugin, B, "token-b");
        use_endpoint(&host, A);
        assert_sends_only(&host, &mut plugin, A, "token-a");

        let loaded = settings::load().unwrap().remote;
        host::secret_delete(&secret_of(A)).unwrap();
        assert_no_requests(&host, &mut plugin, "removed");
        // Removed between loading and sending.
        let before = host.requests().len();
        assert!(fetch(&loaded).is_err());
        assert!(push(&loaded, &BTreeMap::new()).is_err());
        assert_eq!(host.requests().len(), before);
    }

    #[test]
    fn scheme_and_port_select_the_token() {
        let _guard = HOST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        let host = token_host();
        let mut plugin = ConfigSync::default();
        enter_token(&host, &mut plugin, "token-a");
        use_endpoint(&host, "http://a.example.com/config");
        assert_no_requests(&host, &mut plugin, "scheme");
        use_endpoint(&host, "https://a.example.com:8443/config");
        assert_no_requests(&host, &mut plugin, "port");
        use_endpoint(&host, "HTTPS://A.EXAMPLE.COM:443/config/");
        assert_sends_only(
            &host,
            &mut plugin,
            "HTTPS://A.EXAMPLE.COM:443/config",
            "token-a",
        );
    }

    #[test]
    fn a_token_is_not_saved_when_the_target_changed() {
        let _guard = HOST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        let host = token_host();
        let mut plugin = ConfigSync::default();
        let shown = open_dialog(&host, &mut plugin);
        assert_eq!(shown["target"], "https://a.example.com:443/config");

        use_endpoint(&host, B);
        assert_eq!(save(&host, &mut plugin, &shown, "token-a")["type"], "error");
        // The host dropped the idle instance meanwhile.
        let mut fresh = ConfigSync::default();
        assert_eq!(save(&host, &mut fresh, &shown, "token-a")["type"], "error");
        let reloaded = dialog(&host, &mut plugin, r#"{"type":"load"}"#.into());
        assert_eq!(reloaded["type"], "unavailable");

        use_endpoint(&host, A);
        host.set_setting("transport", "\"ssh\"");
        assert_eq!(save(&host, &mut plugin, &shown, "token-a")["type"], "error");
        assert!(
            plugin
                .run_command("set-token", &host.invocation(), None)
                .is_err()
        );
        assert!(!host::secret_is_set(&secret_of(A)));
        assert!(!host::secret_is_set(&secret_of(B)));
        assert_nothing_leaked(&host);
    }

    #[test]
    fn invalid_tokens_and_failed_writes_are_reported_without_the_token() {
        let _guard = HOST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        let host = token_host();
        let mut plugin = ConfigSync::default();
        let shown = open_dialog(&host, &mut plugin);
        for token in ["", "   ", "token-a\r\nx: 1", "token-a令牌"] {
            assert_eq!(save(&host, &mut plugin, &shown, token)["type"], "error");
        }
        assert_eq!(
            dialog(&host, &mut plugin, r#"{"token":"token-a""#.into())["type"],
            "error"
        );
        assert!(!host::secret_is_set(&secret_of(A)));

        // The mock refuses entries it was not told about.
        use_endpoint(&host, "https://c.example.com/config");
        let shown = open_dialog(&host, &mut plugin);
        let reply = save(&host, &mut plugin, &shown, "token-a");
        assert!(reply["message"].as_str().unwrap().contains("保存失败"));
        assert!(host.notifications().is_empty());
        assert_nothing_leaked(&host);
    }

    #[test]
    fn placeholders_in_settings_do_not_pull_tokens_into_the_body() {
        let _guard = HOST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        let host = token_host();
        store_token(&host, A, "token-a");
        store_token(&host, B, "token-b");
        let text = "note = '{{{secret:NAME}}'\n".replace("NAME", &secret_of(B));
        host.add_external_file(MAC, &text);
        ConfigSync::default()
            .run_command("upload", &host.invocation(), None)
            .unwrap();
        let body = host.requests()[0].body.clone().unwrap();
        assert!(!String::from_utf8_lossy(&body).contains("token-b"));
        let document: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(document["files"][GLOBAL_KEY], text);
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
        store_token(&host, "https://sync.example.com/config", "t-1");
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
