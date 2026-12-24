use super::*;

extern "C" {
    pub(super) fn cordial_game_activity_init(
        f: *mut c_void,
        internal_path: *const c_char,
        obb_path: *const c_char,
        external_path: *const c_char,
        err: *mut c_char,
        err_len: usize,
    ) -> i64;
}

extern "C" {
    pub(super) fn cordial_set_bootstrap(f: Option<extern "C" fn()>);
}

extern "C" {
    pub(super) fn cordial_game_activity_start(
        handle: i64,
        width: c_int,
        height: c_int,
        format: c_int,
        err: *mut c_char,
        err_len: usize,
    ) -> c_int;
}

extern "C" {
    pub(super) fn cordial_set_init_params(
        f: *mut c_void,
        assets: *const c_char,
        width: c_int,
        height: c_int,
        err: *mut c_char,
        err_len: usize,
    ) -> c_int;
}

extern "C" {
    pub(super) fn cordial_asset_manager_init(f: *mut c_void, err: *mut c_char, n: usize) -> c_int;
    pub(super) fn cordial_storage_init(
        f: *mut c_void,
        a: *const c_char,
        b: *const c_char,
        err: *mut c_char,
        n: usize,
    ) -> c_int;
    pub(super) fn cordial_call_bare(f: *mut c_void, err: *mut c_char, n: usize) -> c_int;
    pub(super) fn cordial_init_flags(f: *mut c_void, settings: *const c_char, err: *mut c_char, n: usize) -> c_int;
    pub(super) fn cordial_appbridge_init(
        f: *mut c_void,
        assets: *const c_char,
        w: c_int,
        h: c_int,
        err: *mut c_char,
        n: usize,
    ) -> c_int;
    pub(super) fn cordial_appbridge_call_bare(f: *mut c_void, err: *mut c_char, n: usize) -> c_int;
    pub(super) fn cordial_read_local_flags(f: *mut c_void, err: *mut c_char, n: usize) -> c_int;
    pub(super) fn cordial_appbridge_call_bare_cls(
        f: *mut c_void,
        class_name: *const c_char,
        err: *mut c_char,
        n: usize,
    ) -> c_int;
    pub(super) fn cordial_call_static_activity(
        f: *mut c_void,
        class_name: *const c_char,
        err: *mut c_char,
        n: usize,
    ) -> c_int;
    pub(super) fn cordial_init_client_settings(
        f: *mut c_void,
        a: *const c_char,
        b: *const c_char,
        c: *const c_char,
        out_result: *mut c_int,
        err: *mut c_char,
        n: usize,
    ) -> c_int;
    pub(super) fn cordial_init_client_settings_cached_compressed(
        f: *mut c_void,
        data: *const u8,
        len: usize,
        a: *const c_char,
        b: *const c_char,
        c: *const c_char,
        when: i64,
        flag: c_int,
        out_result: *mut c_int,
        err: *mut c_char,
        n: usize,
    ) -> c_int;
    pub(super) fn cordial_set_display_size(width: c_int, height: c_int);
    pub(super) fn cordial_set_display_scale(scale: f32);
    pub(super) fn cordial_host_locale(name: *const c_char, language: *mut u8, country: *mut u8);
    pub(super) fn cordial_set_display_physical_mm(width_mm: c_int, height_mm: c_int);
    pub(super) fn cordial_set_ui_mode_night(night: c_int);
    pub(super) fn cordial_get_fint(
        f: *mut c_void,
        name: *const c_char,
        fallback: c_int,
        out_result: *mut c_int,
        err: *mut c_char,
        n: usize,
    ) -> c_int;
    pub(super) fn cordial_post_client_settings_loaded(f: *mut c_void, err: *mut c_char, n: usize) -> c_int;
    pub(super) fn cordial_preload_flag_overrides(
        f: *mut c_void,
        json: *const c_char,
        err: *mut c_char,
        n: usize,
    ) -> c_int;
    pub(super) fn cordial_call_static_strings(
        f: *mut c_void,
        class_name: *const c_char,
        args: *const *const c_char,
        n: usize,
        err: *mut c_char,
        n_err: usize,
    ) -> c_int;
    pub(super) fn cordial_call_static_bool_string(
        f: *mut c_void,
        class_name: *const c_char,
        flag: c_int,
        text: *const c_char,
        err: *mut c_char,
        n: usize,
    ) -> c_int;
    pub(super) fn cordial_set_device_info(
        f: *mut c_void,
        width: c_int,
        height: c_int,
        err: *mut c_char,
        n: usize,
    ) -> c_int;
    pub(super) fn cordial_activity_lifecycle(
        f: *mut c_void,
        activity: *const c_char,
        err: *mut c_char,
        n: usize,
    ) -> c_int;
    pub(super) fn cordial_appbridge_start_app(
        f: *mut c_void,
        assets: *const c_char,
        w: c_int,
        h: c_int,
        err: *mut c_char,
        n: usize,
    ) -> c_int;
    pub(super) fn cordial_appbridge_start_game(
        f: *mut c_void,
        assets: *const c_char,
        w: c_int,
        h: c_int,
        fields: *const StartGameFields,
        out: *mut c_int,
        err: *mut c_char,
        n: usize,
    ) -> c_int;
    pub(super) fn cordial_appbridge_leave_game(f: *mut c_void, err: *mut c_char, n: usize) -> c_int;
    pub(super) fn cordial_appbridge_update_surface_app(
        f: *mut c_void,
        assets: *const c_char,
        w: c_int,
        h: c_int,
        err: *mut c_char,
        n: usize,
    ) -> c_int;
    pub(super) fn cordial_appbridge_update_surface_game(
        f: *mut c_void,
        assets: *const c_char,
        w: c_int,
        h: c_int,
        err: *mut c_char,
        n: usize,
    ) -> c_int;
    pub(super) fn cordial_call_static_bare_bool(
        f: *mut c_void,
        class_name: *const c_char,
        out_result: *mut c_int,
        err: *mut c_char,
        n: usize,
    ) -> c_int;
    pub(super) fn cordial_cookies_set_host_sink(sink: Option<unsafe extern "C" fn(*const c_char)>);
    pub(super) fn cordial_cookies_register_handler(f: *mut c_void, err: *mut c_char, n: usize) -> c_int;
    pub(super) fn cordial_identity_set_sinks(
        on_login: Option<unsafe extern "C" fn(*const c_char)>,
        on_logout: Option<extern "C" fn()>,
    );
    pub(super) fn cordial_identity_publish(
        user_id: i64,
        username: *const c_char,
        display_name: *const c_char,
        membership_type: i64,
        is_under13: c_int,
        has_subscription: c_int,
    );
    pub(super) fn cordial_identity_clear();
    pub(super) fn cordial_cookies_get_for_domain(
        f: *mut c_void,
        class_name: *const c_char,
        domain: *const c_char,
        out: *mut c_char,
        out_len: usize,
        needed: *mut usize,
        err: *mut c_char,
        n: usize,
    ) -> c_int;
    pub(super) fn cordial_pass_current_refresh_rate(f: *mut c_void, hz: f32, err: *mut c_char, n: usize) -> c_int;
    pub(super) fn cordial_pass_supported_refresh_rates(
        f: *mut c_void,
        rates: *const f32,
        count: usize,
        err: *mut c_char,
        n: usize,
    ) -> c_int;
    pub(super) fn cordial_deeplink_protocol_string(
        f: *mut c_void,
        class_name: *const c_char,
        out: *mut c_char,
        out_len: usize,
        err: *mut c_char,
        n: usize,
    ) -> c_int;
    pub(super) fn cordial_deeplink_cold_start(
        f: *mut c_void,
        class_name: *const c_char,
        url: *const c_char,
        out_handled: *mut c_int,
        err: *mut c_char,
        n: usize,
    ) -> c_int;
    pub(super) fn cordial_deeplink_protocol_init(
        f: *mut c_void,
        class_name: *const c_char,
        err: *mut c_char,
        n: usize,
    ) -> c_int;
    pub(super) fn cordial_deeplink_two_strings_ret_string(
        f: *mut c_void,
        class_name: *const c_char,
        arg_a: *const c_char,
        arg_b: *const c_char,
        out: *mut c_char,
        out_len: usize,
        err: *mut c_char,
        n: usize,
    ) -> c_int;
    pub(super) fn cordial_deeplink_string_ret_string(
        f: *mut c_void,
        class_name: *const c_char,
        arg: *const c_char,
        out: *mut c_char,
        out_len: usize,
        err: *mut c_char,
        n: usize,
    ) -> c_int;
    pub(super) fn cordial_app_ready_set_sink(on_ready: Option<extern "C" fn(*const c_char)>);
    pub(super) fn cordial_last_app_ready(buf: *mut c_char, n: usize) -> usize;
    pub(super) fn cordial_app_bridge_set_sink(on_notification: Option<extern "C" fn(*const c_char, *const c_char)>);
    pub(super) fn cordial_app_bridge_test_fire(kind: *const c_char, payload: *const c_char);
    pub(super) fn cordial_report_battery_state_changed(
        f: *mut c_void,
        status: c_int,
        plugged: c_int,
        err: *mut c_char,
        n: usize,
    ) -> c_int;
    pub(super) fn cordial_report_battery_status(
        f: *mut c_void,
        status: *const CordialBatteryStatus,
        err: *mut c_char,
        n: usize,
    ) -> c_int;
}

extern "C" {
    pub(super) fn cordial_game_activity_touch(
        handle: i64,
        action: c_int,
        x: f32,
        y: f32,
        button_state: c_int,
        action_button: c_int,
        event_time_ms: i64,
        down_time_ms: i64,
        consumed: *mut c_int,
        err: *mut c_char,
        err_len: usize,
    ) -> c_int;
    pub(super) fn cordial_game_activity_touch_multi(
        handle: i64,
        action: c_int,
        contacts: *const TouchContact,
        count: c_int,
        event_time_ms: i64,
        down_time_ms: i64,
        consumed: *mut c_int,
        err: *mut c_char,
        err_len: usize,
    ) -> c_int;
    pub(super) fn cordial_game_activity_scroll(
        handle: i64,
        x: f32,
        y: f32,
        hscroll: f32,
        vscroll: f32,
        event_time_ms: i64,
        consumed: *mut c_int,
        err: *mut c_char,
        err_len: usize,
    ) -> c_int;
    pub(super) fn cordial_game_activity_key(
        handle: i64,
        down: c_int,
        key_code: c_int,
        scan_code: c_int,
        meta_state: c_int,
        repeat_count: c_int,
        unicode_char: c_int,
        event_time_ms: i64,
        down_time_ms: i64,
        consumed: *mut c_int,
        err: *mut c_char,
        err_len: usize,
    ) -> c_int;
}

extern "C" {
    pub(super) fn cordial_game_activity_lifecycle(
        handle: i64,
        native_name: *const c_char,
        err: *mut c_char,
        err_len: usize,
    ) -> c_int;
    pub(super) fn cordial_game_activity_text_input(
        handle: i64,
        text: *const c_char,
        sel_start: c_int,
        sel_end: c_int,
        err: *mut c_char,
        n: usize,
    ) -> c_int;
    pub(super) fn cordial_input_key_event(
        f: *mut c_void,
        down: c_int,
        key_code: c_int,
        modifiers: c_int,
        is_repeat: c_int,
        err: *mut c_char,
        n: usize,
    ) -> c_int;
    pub(super) fn cordial_game_activity_surface_resized(
        handle: i64,
        format: c_int,
        width: c_int,
        height: c_int,
        err: *mut c_char,
        n: usize,
    ) -> c_int;
    pub(super) fn cordial_input_update_keyboard_size(
        f: *mut c_void,
        visible: c_int,
        x: c_int,
        y: c_int,
        w: c_int,
        h: c_int,
        err: *mut c_char,
        n: usize,
    ) -> c_int;
    pub(super) fn cordial_input_sync_textbox(
        f: *mut c_void,
        text: *const c_char,
        cursor: c_int,
        err: *mut c_char,
        n: usize,
    ) -> c_int;
    pub(super) fn cordial_input_pass_text(
        f: *mut c_void,
        which: i64,
        text: *const c_char,
        flag: c_int,
        cursor: c_int,
        err: *mut c_char,
        n: usize,
    ) -> c_int;
    pub(super) fn cordial_input_return_pressed(f: *mut c_void, which: i64, err: *mut c_char, n: usize) -> c_int;
    pub(super) fn cordial_input_mouse_move(
        f: *mut c_void,
        x: f32,
        y: f32,
        dx: f32,
        dy: f32,
        err: *mut c_char,
        n: usize,
    ) -> c_int;
    pub(super) fn cordial_input_mouse_button(
        f: *mut c_void,
        x: f32,
        y: f32,
        down: c_int,
        button: c_int,
        err: *mut c_char,
        n: usize,
    ) -> c_int;
    pub(super) fn cordial_input_mouse_wheel(
        f: *mut c_void,
        x: f32,
        y: f32,
        delta: f32,
        err: *mut c_char,
        n: usize,
    ) -> c_int;
    pub(super) fn cordial_input_pass_input(
        f: *mut c_void,
        pointer_id: c_int,
        x: f32,
        y: f32,
        action: c_int,
        width: c_int,
        height: c_int,
        err: *mut c_char,
        n: usize,
    ) -> c_int;
    pub(super) fn cordial_set_touchscreen_present(present: c_int);
    pub(super) fn cordial_input_gamepad_connect(
        f: *mut c_void,
        id: c_int,
        gamepad_type: c_int,
        err: *mut c_char,
        n: usize,
    ) -> c_int;
    pub(super) fn cordial_input_gamepad_disconnect(f: *mut c_void, id: c_int, err: *mut c_char, n: usize) -> c_int;
    pub(super) fn cordial_input_gamepad_button(
        f: *mut c_void,
        id: c_int,
        key_code: c_int,
        value: c_int,
        err: *mut c_char,
        n: usize,
    ) -> c_int;
    pub(super) fn cordial_input_gamepad_axis(
        f: *mut c_void,
        id: c_int,
        axis: c_int,
        x: f32,
        y: f32,
        z: f32,
        err: *mut c_char,
        n: usize,
    ) -> c_int;
    pub(super) fn cordial_input_gamepad_supported_key(
        f: *mut c_void,
        id: c_int,
        key_code: c_int,
        supported: c_int,
        gamepad_type: c_int,
        err: *mut c_char,
        n: usize,
    ) -> c_int;
    pub(super) fn cordial_input_gamepad_supported_motion(
        f: *mut c_void,
        id: c_int,
        axis: c_int,
        source: c_int,
        supported: c_int,
        gamepad_type: c_int,
        err: *mut c_char,
        n: usize,
    ) -> c_int;
    pub(super) fn cordial_textbox_handle() -> i64;
    pub(super) fn cordial_textbox_generation() -> c_int;
    pub(super) fn cordial_textbox_property_generation() -> c_int;
    pub(super) fn cordial_textbox_text(buf: *mut c_char, n: c_int) -> c_int;
    pub(super) fn cordial_textbox_engine_text_generation() -> c_int;
    pub(super) fn cordial_textbox_engine_text(buf: *mut c_char, n: c_int, focus_generation: *mut u32) -> c_int;
    pub(super) fn cordial_textbox_engine_text_changed(utf8: *const c_char);
    pub(super) fn cordial_registered_natives(class_name: *const c_char, out: *mut c_char, n: usize) -> c_int;
    pub(super) fn cordial_textbox_info(out: *mut RawTextBoxInfo) -> c_int;
    pub(super) fn cordial_textbox_info_now(
        f: *mut c_void,
        out: *mut RawTextBoxInfo,
        err: *mut c_char,
        n: usize,
    ) -> c_int;
    pub(super) fn cordial_games_loaded() -> u32;
    pub(super) fn cordial_app_loads() -> u32;
    pub(super) fn cordial_experience_starts() -> u32;
    pub(super) fn cordial_home_ready() -> u32;
    pub(super) fn cordial_home_interactive() -> u32;
    pub(super) fn cordial_flags_failed() -> u32;
    pub(super) fn cordial_last_place() -> i64;
    pub(super) fn cordial_game_activity_window_focus(
        handle: i64,
        focused: c_int,
        err: *mut c_char,
        err_len: usize,
    ) -> c_int;
    pub(super) fn cordial_init_storage_manager(
        native: *mut c_void,
        a: *const c_char,
        b: *const c_char,
        err: *mut c_char,
        err_len: usize,
    ) -> i32;
    pub(super) fn cordial_game_activity_surface_redraw_needed(handle: i64, err: *mut c_char, err_len: usize) -> c_int;
    pub(super) fn cordial_game_activity_set_input_connection(handle: i64, err: *mut c_char, err_len: usize) -> c_int;
    pub(super) fn cordial_ime_state_generation() -> u32;
    pub(super) fn cordial_ime_soft_keyboard_active() -> c_int;
    pub(super) fn cordial_ime_state_text(buf: *mut c_char, n: c_int) -> c_int;
    pub(super) fn cordial_ime_state_selection(start: *mut c_int, end: *mut c_int);
}

extern "C" {
    pub(super) fn cordial_textbox_test_focus(
        handle: i64,
        text: *const c_char,
        f0: f32,
        f1: f32,
        f2: f32,
        f3: f32,
        f4: f32,
        multiline: c_int,
        x_alignment: c_int,
        y_alignment: c_int,
        text_color: c_int,
        font: c_int,
        text_input_type: c_int,
        return_key_type: c_int,
        manual_focus_release: c_int,
        text_wrapped: c_int,
        z14: c_int,
    );
    pub(super) fn cordial_textbox_blurred();
}
