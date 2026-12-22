use nova_ui_shared::{BookmarksBridge, JournalBridge, QueueBridge};
use slint::ComponentHandle;

// More's own pages. Backend callbacks are wired in src/app; only page
// construction and the calls More makes into a mounted page live here.
pub(crate) fn install(app: &crate::generated::AppWindow) {
    app.global::<JournalBridge>()
        .set_factory(crate::page_factory!(
            app,
            nova_ui_activity::JournalModule,
            |app, page| {
                let weak = page.as_weak();
                app.global::<JournalBridge>().on_focus_shell(move || {
                    if let Some(page) = weak.upgrade() {
                        page.invoke_focus_shell();
                    }
                });
            }
        ));
    app.global::<QueueBridge>()
        .set_factory(crate::page_factory!(
            app,
            nova_ui_activity::QueueModule,
            |app, page| {
                let weak = page.as_weak();
                app.global::<QueueBridge>().on_focus_shell(move || {
                    if let Some(page) = weak.upgrade() {
                        page.invoke_focus_shell();
                    }
                });
            }
        ));
    app.global::<BookmarksBridge>()
        .set_factory(crate::page_factory!(
            app,
            nova_ui_activity::BookmarksModule,
            |app, page| {
                let bridge = app.global::<BookmarksBridge>();
                let weak = page.as_weak();
                bridge.on_focus_shell(move || {
                    if let Some(page) = weak.upgrade() {
                        page.invoke_focus_shell();
                    }
                });
                let weak = page.as_weak();
                bridge.on_go_back(move || {
                    if let Some(page) = weak.upgrade() {
                        page.invoke_go_back();
                    }
                });
            }
        ));
}
