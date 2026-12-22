use nova_ui_shared::{CastBridge, CompletionBridge, MoreBridge};
use slint::ComponentHandle;

// Full-window overlays; their backend callbacks are wired elsewhere.
pub(crate) fn install(app: &crate::generated::AppWindow) {
    let more = app.global::<MoreBridge>();
    more.set_policy_factory(crate::page_factory!(
        app,
        nova_ui_overlays::ProfilePolicyModule
    ));
    more.set_pin_factory(crate::page_factory!(
        app,
        nova_ui_overlays::ProfilePinModule
    ));
    let cast = app.global::<CastBridge>();
    crate::forward_app_callbacks!(app, &cast;
        on_visual_closed => invoke_cast_bridge_visual_closed(),
    );
    cast.set_factory(crate::page_factory!(app, nova_ui_overlays::CastingModule));
    app.global::<CompletionBridge>()
        .set_factory(crate::page_factory!(
            app,
            nova_ui_overlays::CompletionModule
        ));
}
