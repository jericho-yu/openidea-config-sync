//! The dialog that takes the token of one HTTP address. The host's secret groups have no input
//! of their own, so the plugin passes the token through once and keeps no copy.

use openidea_plugin::{Error, NotificationLevel, host, views::ViewEvent};
use serde_json::{Value, json};

use crate::settings;

pub const VIEW: &str = "token-entry";

/// `opened_for` is the address the command saw. It lives only in memory: the host may drop an
/// idle instance while the dialog is open, and saving still checks the address the page showed.
pub fn open(opened_for: &mut Option<String>) -> Result<(), Error> {
    let target = settings::current_http_target()?;
    host::reveal_view(VIEW)?;
    *opened_for = Some(target.canonical().to_string());
    Ok(())
}

pub fn handle(opened_for: &mut Option<String>, event: ViewEvent) -> Result<(), Error> {
    if event.closed() {
        *opened_for = None;
        return Ok(());
    }
    let ViewEvent::Message(text) = event else {
        return Ok(());
    };
    // A parse error could quote the message, so it is dropped.
    let message: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    let field = |key: &str| message.get(key).and_then(Value::as_str).unwrap_or("");
    let reply = match field("type") {
        "load" => load(opened_for.as_deref())
            .unwrap_or_else(|error| json!({ "type": "unavailable", "message": error.to_string() })),
        "save" => match settings::save_token(field("target"), field("token")) {
            Ok(()) => {
                *opened_for = None;
                host::notify(
                    NotificationLevel::Info,
                    "配置同步",
                    "已保存当前云端地址的访问令牌。",
                );
                json!({ "type": "saved" })
            }
            Err(error) => json!({ "type": "error", "message": error.to_string() }),
        },
        _ => json!({ "type": "error", "message": "无法识别对话框的请求，令牌没有保存。" }),
    };
    host::post_view_message(VIEW, &reply.to_string())
}

fn load(opened_for: Option<&str>) -> Result<Value, Error> {
    let target = settings::current_http_target()?;
    // A settings action on the global layer ignores a project's override; the dialog does not.
    if opened_for.is_some_and(|expected| expected != target.canonical()) {
        return Err(
            "这里生效的云端地址与设置页不同，可能被当前项目的设置覆盖。请在项目设置里设置令牌，或关闭后重新打开。"
                .into(),
        );
    }
    Ok(json!({
        "type": "target",
        "target": target.canonical(),
        "entry": target.entry(),
        "stored": target.has_token(),
    }))
}
