use slint::ComponentHandle;

pub(crate) fn install(app: &crate::generated::AppWindow) {
    let bridge = app.global::<nova_ui_shared::RemoteBridge>();
    crate::forward_app_callbacks!(app, &bridge; recover_focus;
        on_action => invoke_remote_bridge_action(arg0, arg1, arg2),
        on_semantic_action => invoke_remote_bridge_semantic_action(arg0, arg1, arg2, arg3, arg4),
        on_controls_visual_closed => invoke_remote_bridge_controls_visual_closed(),
        on_device_refresh => invoke_remote_bridge_device_refresh(),
        on_device_open => invoke_remote_bridge_device_open(arg0),
        on_device_selected => invoke_remote_bridge_device_selected(arg0),
        on_device_close => invoke_remote_bridge_device_close(),
        on_stream_picked => invoke_remote_bridge_stream_picked(arg0),
        on_replacement_confirmed => invoke_remote_bridge_replacement_confirmed(arg0, arg1),
    );
    crate::forward_app_callbacks!(app, &bridge;
        on_devices_back => invoke_remote_bridge_devices_back(),
    );
    bridge.set_controls_factory(crate::page_factory!(
        app,
        nova_ui_remote::RemoteControlsModule
    ));
    bridge.set_devices_factory(crate::page_factory!(
        app,
        nova_ui_remote::RemoteDevicesModule
    ));
    bridge.set_replacement_factory(crate::page_factory!(
        app,
        nova_ui_remote::RemoteReplacementModule
    ));
}
