use nova_ui_shared::{BackupBridge, LogsBridge};
use slint::ComponentHandle;

// The bridges' callbacks are handled by the backend itself (src/app/backup and
// src/app/logs.rs), so only the page factories are installed here.
pub(crate) fn install(app: &crate::generated::AppWindow) {
    let backup = app.global::<BackupBridge>();
    backup.set_factory(crate::page_factory!(app, nova_ui_tools::BackupModule));
    backup.set_more_factory(crate::page_factory!(app, nova_ui_tools::MoreBackupModule));
    let logs = app.global::<LogsBridge>();
    logs.set_factory(crate::page_factory!(app, nova_ui_tools::LogsModule));
    logs.set_more_factory(crate::page_factory!(app, nova_ui_tools::MoreLogsModule));
}
