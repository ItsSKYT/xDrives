use tauri::AppHandle;
use tauri_plugin_notification::NotificationExt;

use crate::i18n::{t, Lang};

pub fn notify(app: &AppHandle, lang: Lang, key: &str, body: &str) {
    let title = t(lang, key);
    let _ = app
        .notification()
        .builder()
        .title(title)
        .body(body)
        .show();
}

pub fn notify_error(app: &AppHandle, lang: Lang, body: &str) {
    notify(app, lang, "notify.error", body);
}
