//! Republishes Roblox's accessibility tree on AT-SPI, for Orca and other Linux
//! screen readers. `native/accessibility.cpp` mirrors the engine's
//! `android.view.accessibility.*` calls into a registry
//! (`cordial_linker_sys::accessibility`), and this module serves that registry
//! as `org.a11y.atspi.*` objects. The mirror is empty on real builds, because
//! Roblox exposes no accessibility tree on Android (measurements in that file).
//!
//! It speaks D-Bus through `zbus` rather than GTK's bridge because the engine's
//! canvas is a bare `wl_surface`, with no widget to make accessible.
//!
//! The tree is flat: `AccessibilityNodeInfo` has no child API, so every node is
//! a direct child of the one "Cordial" application. `Action::DoAction` always
//! returns `false`, because nothing here constructs Android's
//! `performAction` route and reporting success would be a stub that lies.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use cordial_linker_sys::accessibility as ffi;

use zbus::{interface, Connection, OwnedObjectPath};

/// `AtspiRole` ordinals from `at-spi2-core`'s `atspi-constants.h`, counting from
/// `ATSPI_ROLE_INVALID = 0`. A wrong one raises no error, the client just
/// mislabels the object.
mod role {
    pub const PUSH_BUTTON: u32 = 43;
    pub const CHECK_BOX: u32 = 7;
    pub const RADIO_BUTTON: u32 = 44;
    pub const LABEL: u32 = 29;
    pub const ENTRY: u32 = 79;
    pub const PASSWORD_TEXT: u32 = 40;
    pub const IMAGE: u32 = 27;
    pub const LIST: u32 = 31;
    pub const LIST_ITEM: u32 = 32;
    pub const SLIDER: u32 = 51;
    pub const PANEL: u32 = 39;
    pub const APPLICATION: u32 = 75;
    pub const UNKNOWN: u32 = 67;
}

/// `AtspiStateType` ordinals, same sourcing as `role` above and the same
/// live-verified bit convention: `GetState`'s `au` is `[word0, word1]`,
/// bit `N` of the pair set means state ordinal `N` (`word0` for `N < 32`).
mod state {
    pub const CHECKED: u32 = 4;
    pub const ENABLED: u32 = 8;
    pub const FOCUSABLE: u32 = 11;
    pub const FOCUSED: u32 = 12;
    pub const SELECTED: u32 = 23;
    pub const SENSITIVE: u32 = 24;
    pub const SHOWING: u32 = 25;
    pub const VISIBLE: u32 = 30;
    pub const CHECKABLE: u32 = 41;
}

fn state_words(bits: u32) -> [u32; 2] {
    let mut w: u64 = 0;
    let mut set = |ord: u32| w |= 1u64 << ord;
    if bits & ffi::state_bit::CHECKABLE != 0 {
        set(state::CHECKABLE);
    }
    if bits & ffi::state_bit::CHECKED != 0 {
        set(state::CHECKED);
    }
    if bits & ffi::state_bit::ENABLED != 0 {
        set(state::ENABLED);
        set(state::SENSITIVE);
    }
    if bits & ffi::state_bit::FOCUSABLE != 0 {
        set(state::FOCUSABLE);
    }
    if bits & ffi::state_bit::FOCUSED != 0 {
        set(state::FOCUSED);
    }
    if bits & ffi::state_bit::SELECTED != 0 {
        set(state::SELECTED);
    }
    if bits & ffi::state_bit::VISIBLE_TO_USER != 0 {
        set(state::SHOWING);
        set(state::VISIBLE);
    }
    [(w & 0xFFFF_FFFF) as u32, (w >> 32) as u32]
}

/// A guess at the role from whatever `setClassName` was given, matching
/// substrings of Roblox class names (`TextButton`, `ImageLabel`). Unchecked
/// against what the engine would really report. A wrong guess only makes Orca
/// announce the wrong role.
fn guess_role(class_name: &str, password: bool) -> u32 {
    let c = class_name.to_ascii_lowercase();
    if password || c.contains("password") {
        return role::PASSWORD_TEXT;
    }
    if c.contains("checkbox") || c.contains("check_box") {
        return role::CHECK_BOX;
    }
    if c.contains("radio") {
        return role::RADIO_BUTTON;
    }
    if c.contains("button") {
        return role::PUSH_BUTTON;
    }
    if c.contains("slider") || c.contains("scrollbar") {
        return role::SLIDER;
    }
    if c.contains("edit") || c.contains("textbox") || c.contains("textfield") || c.contains("input") {
        return role::ENTRY;
    }
    if c.contains("image") || c.contains("icon") {
        return role::IMAGE;
    }
    if c.contains("listitem") || c.contains("list_item") {
        return role::LIST_ITEM;
    }
    if c.contains("list") {
        return role::LIST;
    }
    if c.contains("label") || c.contains("text") {
        return role::LABEL;
    }
    if c.contains("panel") || c.contains("frame") || c.contains("container") {
        return role::PANEL;
    }
    if c.is_empty() {
        return role::UNKNOWN;
    }
    role::UNKNOWN
}

fn role_name(r: u32) -> &'static str {
    match r {
        role::PUSH_BUTTON => "push button",
        role::CHECK_BOX => "check box",
        role::RADIO_BUTTON => "radio button",
        role::LABEL => "label",
        role::ENTRY => "entry",
        role::PASSWORD_TEXT => "password text",
        role::IMAGE => "image",
        role::LIST => "list",
        role::LIST_ITEM => "list item",
        role::SLIDER => "slider",
        role::PANEL => "panel",
        role::APPLICATION => "application",
        _ => "unknown",
    }
}

fn node_path(id: u32) -> OwnedObjectPath {
    OwnedObjectPath::try_from(format!("/org/a11y/atspi/accessible/node/{id}"))
        .expect("a formatted u32 is always a valid object path segment")
}

const ROOT_PATH: &str = "/org/a11y/atspi/accessible/root";
/// AT-SPI's placeholder for "no such object", what `Parent` reports before an
/// application is embedded.
const NULL_REF: (&str, &str) = ("", "/org/a11y/atspi/null");

// --------------------------------------------------------------- Root object

/// Shared with the poll loop. The root object is never re-registered, only this
/// list is mutated, so `GetChildren` answers live.
type ChildIds = Arc<Mutex<Vec<u32>>>;

struct RootAccessible {
    bus_name: String,
    children: ChildIds,
}

#[interface(name = "org.a11y.atspi.Accessible")]
impl RootAccessible {
    #[zbus(property, name = "Name")]
    fn name(&self) -> String {
        "Cordial".to_string()
    }
    #[zbus(property, name = "Description")]
    fn description(&self) -> String {
        String::new()
    }
    #[zbus(property, name = "Parent")]
    fn parent(&self) -> (String, OwnedObjectPath) {
        (NULL_REF.0.to_string(), OwnedObjectPath::try_from(NULL_REF.1).expect("a fixed valid path"))
    }
    #[zbus(property, name = "ChildCount")]
    fn child_count(&self) -> i32 {
        self.children.lock().expect("not poisoned").len() as i32
    }
    #[zbus(property, name = "Locale")]
    fn locale(&self) -> String {
        "en-US".to_string()
    }
    #[zbus(property, name = "AccessibleId")]
    fn accessible_id(&self) -> String {
        String::new()
    }
    #[zbus(property, name = "HelpText")]
    fn help_text(&self) -> String {
        String::new()
    }

    #[zbus(name = "GetChildAtIndex")]
    fn get_child_at_index(&self, index: i32) -> (String, OwnedObjectPath) {
        let ids = self.children.lock().expect("not poisoned");
        match usize::try_from(index).ok().and_then(|i| ids.get(i)) {
            Some(&id) => (self.bus_name.clone(), node_path(id)),
            None => (NULL_REF.0.to_string(), OwnedObjectPath::try_from(NULL_REF.1).expect("a fixed valid path")),
        }
    }
    #[zbus(name = "GetChildren")]
    fn get_children(&self) -> Vec<(String, OwnedObjectPath)> {
        self.children.lock().expect("not poisoned").iter().map(|&id| (self.bus_name.clone(), node_path(id))).collect()
    }
    #[zbus(name = "GetIndexInParent")]
    fn get_index_in_parent(&self) -> i32 {
        // The desktop's own root assigns this once `Embed` returns; not
        // tracked here, and `-1` ("unknown") is the honest answer rather
        // than a guessed `0`.
        -1
    }
    #[zbus(name = "GetRelationSet")]
    fn get_relation_set(&self) -> Vec<(u32, Vec<(String, OwnedObjectPath)>)> {
        Vec::new()
    }
    #[zbus(name = "GetRole")]
    fn get_role(&self) -> u32 {
        role::APPLICATION
    }
    #[zbus(name = "GetRoleName")]
    fn get_role_name(&self) -> String {
        role_name(role::APPLICATION).to_string()
    }
    #[zbus(name = "GetLocalizedRoleName")]
    fn get_localized_role_name(&self) -> String {
        role_name(role::APPLICATION).to_string()
    }
    #[zbus(name = "GetState")]
    fn get_state(&self) -> Vec<u32> {
        let [a, b] = state_words(ffi::state_bit::ENABLED | ffi::state_bit::VISIBLE_TO_USER);
        vec![a, b]
    }
    #[zbus(name = "GetAttributes")]
    fn get_attributes(&self) -> std::collections::HashMap<String, String> {
        std::collections::HashMap::new()
    }
    #[zbus(name = "GetApplication")]
    fn get_application(&self) -> (String, OwnedObjectPath) {
        (self.bus_name.clone(), OwnedObjectPath::try_from(ROOT_PATH).expect("a fixed valid path"))
    }
    #[zbus(name = "GetInterfaces")]
    fn get_interfaces(&self) -> Vec<String> {
        vec!["org.a11y.atspi.Accessible".to_string(), "org.a11y.atspi.Application".to_string()]
    }
}

struct RootApplication {
    id: Mutex<i32>,
}

#[interface(name = "org.a11y.atspi.Application")]
impl RootApplication {
    #[zbus(property, name = "ToolkitName")]
    fn toolkit_name(&self) -> String {
        "Cordial".to_string()
    }
    #[zbus(property, name = "Version")]
    fn version(&self) -> String {
        env!("CARGO_PKG_VERSION").to_string()
    }
    #[zbus(property, name = "AtspiVersion")]
    fn atspi_version(&self) -> String {
        // The version this bridge's D-Bus shapes were verified against, live
        // — see this file's header comment.
        "2.1".to_string()
    }
    #[zbus(property, name = "Id")]
    fn id(&self) -> i32 {
        *self.id.lock().expect("not poisoned")
    }
    #[zbus(property, name = "Id")]
    fn set_id(&self, value: i32) {
        // The registry assigns this after `Embed`, matching a live GTK4
        // application's own `Id` property, which was observed `readwrite`
        // for the same reason.
        *self.id.lock().expect("not poisoned") = value;
    }
    #[zbus(name = "GetLocale")]
    fn get_locale(&self, _lctype: u32) -> String {
        "en-US".to_string()
    }
    #[zbus(name = "RegisterEventListener")]
    fn register_event_listener(&self, _event: String) {}
    #[zbus(name = "DeregisterEventListener")]
    fn deregister_event_listener(&self, _event: String) {}
}

// --------------------------------------------------------------- Node objects
//
// Plain owned data: the poll loop tears a node's objects down and rebuilds them
// when its contents change, rather than mutating them in place.

struct NodeAccessible {
    bus_name: String,
    name: String,
    description: String,
    role: u32,
    state: u32,
}

#[interface(name = "org.a11y.atspi.Accessible")]
impl NodeAccessible {
    #[zbus(property, name = "Name")]
    fn name(&self) -> String {
        self.name.clone()
    }
    #[zbus(property, name = "Description")]
    fn description(&self) -> String {
        self.description.clone()
    }
    #[zbus(property, name = "Parent")]
    fn parent(&self) -> (String, OwnedObjectPath) {
        (self.bus_name.clone(), OwnedObjectPath::try_from(ROOT_PATH).expect("a fixed valid path"))
    }
    #[zbus(property, name = "ChildCount")]
    fn child_count(&self) -> i32 {
        // The tree is flat — see this file's header comment on why.
        0
    }
    #[zbus(property, name = "Locale")]
    fn locale(&self) -> String {
        "en-US".to_string()
    }
    #[zbus(property, name = "AccessibleId")]
    fn accessible_id(&self) -> String {
        String::new()
    }
    #[zbus(property, name = "HelpText")]
    fn help_text(&self) -> String {
        String::new()
    }

    #[zbus(name = "GetChildAtIndex")]
    fn get_child_at_index(&self, _index: i32) -> (String, OwnedObjectPath) {
        (NULL_REF.0.to_string(), OwnedObjectPath::try_from(NULL_REF.1).expect("a fixed valid path"))
    }
    #[zbus(name = "GetChildren")]
    fn get_children(&self) -> Vec<(String, OwnedObjectPath)> {
        Vec::new()
    }
    #[zbus(name = "GetIndexInParent")]
    fn get_index_in_parent(&self) -> i32 {
        -1
    }
    #[zbus(name = "GetRelationSet")]
    fn get_relation_set(&self) -> Vec<(u32, Vec<(String, OwnedObjectPath)>)> {
        Vec::new()
    }
    #[zbus(name = "GetRole")]
    fn get_role(&self) -> u32 {
        self.role
    }
    #[zbus(name = "GetRoleName")]
    fn get_role_name(&self) -> String {
        role_name(self.role).to_string()
    }
    #[zbus(name = "GetLocalizedRoleName")]
    fn get_localized_role_name(&self) -> String {
        role_name(self.role).to_string()
    }
    #[zbus(name = "GetState")]
    fn get_state(&self) -> Vec<u32> {
        let [a, b] = state_words(self.state);
        vec![a, b]
    }
    #[zbus(name = "GetAttributes")]
    fn get_attributes(&self) -> std::collections::HashMap<String, String> {
        std::collections::HashMap::new()
    }
    #[zbus(name = "GetApplication")]
    fn get_application(&self) -> (String, OwnedObjectPath) {
        (self.bus_name.clone(), OwnedObjectPath::try_from(ROOT_PATH).expect("a fixed valid path"))
    }
    #[zbus(name = "GetInterfaces")]
    fn get_interfaces(&self) -> Vec<String> {
        vec![
            "org.a11y.atspi.Accessible".to_string(),
            "org.a11y.atspi.Component".to_string(),
            "org.a11y.atspi.Action".to_string(),
        ]
    }
}

struct NodeComponent {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[interface(name = "org.a11y.atspi.Component")]
impl NodeComponent {
    #[zbus(name = "Contains")]
    fn contains(&self, x: i32, y: i32, _coord_type: u32) -> bool {
        x >= self.left && x < self.right && y >= self.top && y < self.bottom
    }
    #[zbus(name = "GetExtents")]
    fn get_extents(&self, _coord_type: u32) -> (i32, i32, i32, i32) {
        // As given to `setBoundsInScreen`, screen-absolute on Android. Nothing
        // confirms where the game window is on screen, so treat these as
        // relative to the game surface's own origin until that is checked.
        (self.left, self.top, self.right - self.left, self.bottom - self.top)
    }
    #[zbus(name = "GetPosition")]
    fn get_position(&self, _coord_type: u32) -> (i32, i32) {
        (self.left, self.top)
    }
    #[zbus(name = "GetSize")]
    fn get_size(&self) -> (i32, i32) {
        (self.right - self.left, self.bottom - self.top)
    }
}

struct NodeAction {
    /// `(name, description, key_binding)` per action, in the order
    /// `GetActions`/`DoAction` index against.
    actions: Vec<(String, String, String)>,
}

fn action_name(id: i32) -> &'static str {
    // Android's `AccessibilityNodeInfo.ACTION_*` integers, kept in step by hand
    // with `AccessibilityAction::standard` in `native/accessibility.cpp`.
    match id {
        0x00000001 => "focus",
        0x00000002 => "clear-focus",
        0x00000004 => "select",
        0x00000008 => "clear-selection",
        0x00000010 => "click",
        0x00000020 => "long-click",
        0x00000040 => "accessibility-focus",
        0x00000080 => "clear-accessibility-focus",
        0x00001000 => "scroll-forward",
        0x00002000 => "scroll-backward",
        _ => "action",
    }
}

#[interface(name = "org.a11y.atspi.Action")]
impl NodeAction {
    #[zbus(property, name = "NActions")]
    fn n_actions(&self) -> i32 {
        self.actions.len() as i32
    }
    #[zbus(name = "GetDescription")]
    fn get_description(&self, index: i32) -> String {
        self.actions.get(index.max(0) as usize).map(|a| a.1.clone()).unwrap_or_default()
    }
    #[zbus(name = "GetName")]
    fn get_name(&self, index: i32) -> String {
        self.actions.get(index.max(0) as usize).map(|a| a.0.clone()).unwrap_or_default()
    }
    #[zbus(name = "GetLocalizedName")]
    fn get_localized_name(&self, index: i32) -> String {
        self.get_name(index)
    }
    #[zbus(name = "GetKeyBinding")]
    fn get_key_binding(&self, index: i32) -> String {
        self.actions.get(index.max(0) as usize).map(|a| a.2.clone()).unwrap_or_default()
    }
    #[zbus(name = "GetActions")]
    fn get_actions(&self) -> Vec<(String, String, String)> {
        self.actions.clone()
    }
    #[zbus(name = "DoAction")]
    fn do_action(&self, _index: i32) -> bool {
        // Always `false` — see this file's header comment on why that is the
        // honest answer rather than a lie a screen-reader user would only
        // discover by the button doing nothing.
        false
    }
}

// ------------------------------------------------------------------ the loop

/// Start the bridge on its own thread. If the accessibility bus cannot be
/// reached it says so once and `AccessibilityManager.isEnabled()` answers
/// `false`, as with no screen reader.
pub fn start() {
    std::thread::spawn(run);
}

/// `AT_SPI_BUS_ADDRESS` first, as libatspi and GTK do. A Flatpak sets it to a
/// filtered proxy of its own, which needs no permission. Asking `org.a11y.Bus`
/// instead took two that handed the sandbox every application's interface.
fn a11y_bus_address() -> Result<String, String> {
    if let Some(address) = std::env::var("AT_SPI_BUS_ADDRESS").ok().filter(|a| !a.is_empty()) {
        return Ok(address);
    }
    let session = cordial_bus::session().map_err(|e| format!("no session bus: {e}"))?;
    cordial_bus::call(&session, "org.a11y.Bus", "/org/a11y/bus", "org.a11y.Bus", "GetAddress", &())
        .map_err(|e| format!("org.a11y.Bus.GetAddress failed: {e}"))
}

fn run() {
    match connect() {
        Ok((conn, bus_name, children)) => {
            ffi::set_bridge_connected(true);
            tracing::debug!(target: "accessibility", "connected to the AT-SPI bus as {bus_name}");
            poll_loop(conn, &bus_name, children);
        }
        Err(e) => {
            // Not fatal. Logged once so a failed bridge does not look like one
            // that was never tried.
            tracing::info!(target: "accessibility", "could not reach the AT-SPI bus: {e}");
            ffi::set_bridge_connected(false);
        }
    }
}

/// The connection, its name on the bus, and the list the poll loop fills.
fn connect() -> Result<(Connection, String, ChildIds), String> {
    let address = a11y_bus_address()?;
    let (conn, bus_name) =
        cordial_bus::at(&address).map_err(|e| format!("could not connect to the AT-SPI bus at {address:?}: {e}"))?;
    let children = zbus::block_on(serve_root(&conn, &bus_name))?;
    Ok((conn, bus_name, children))
}

async fn serve_root(conn: &Connection, bus_name: &str) -> Result<ChildIds, String> {
    let children: ChildIds = Arc::new(Mutex::new(Vec::new()));
    conn.object_server()
        .at(ROOT_PATH, RootAccessible { bus_name: bus_name.to_string(), children: children.clone() })
        .await
        .map_err(|e| format!("could not register the root Accessible object: {e}"))?;
    conn.object_server()
        .at(ROOT_PATH, RootApplication { id: Mutex::new(-1) })
        .await
        .map_err(|e| format!("could not register the root Application object: {e}"))?;

    // Without this Cordial's objects answer direct calls but neither Orca nor
    // the registry's tree knows it exists. `Embed(in (so) plug, out (so) socket)`
    // takes one struct argument: sending `&(bus_name, ROOT_PATH)` encodes two
    // and the registry never replies (`NoReply`). Hence the one-element tuple,
    // and `OwnedObjectPath` so the path encodes as `o` rather than `s`.
    let root_path = OwnedObjectPath::try_from(ROOT_PATH).expect("a fixed valid path");
    let embed_result = conn
        .call_method(
            Some("org.a11y.atspi.Registry"),
            "/org/a11y/atspi/accessible/root",
            Some("org.a11y.atspi.Socket"),
            "Embed",
            &((bus_name, root_path),),
        )
        .await;
    match embed_result {
        Ok(_) => {}
        Err(e) => {
            // Non-fatal: the objects are still reachable directly, though the
            // desktop's tree will not list Cordial.
            tracing::warn!(target: "accessibility", "Registry.Embed failed (objects are still reachable directly): {e}");
        }
    }

    Ok(children)
}

/// One entry the poll loop currently has registered, so it can tell "still
/// present, unchanged", "changed" and "gone" apart without re-registering
/// nodes that have not actually changed.
struct Registered {
    generation_signature: (String, String, String, i32, i32, i32, i32, u32, usize),
}

fn node_signature(n: &ffi::Node) -> (String, String, String, i32, i32, i32, i32, u32, usize) {
    (
        n.class_name.clone(),
        n.text.clone(),
        n.content_description.clone(),
        n.left,
        n.top,
        n.right,
        n.bottom,
        n.state,
        n.actions.len(),
    )
}

/// Make the bus's node objects match `nodes`.
async fn publish(
    conn: &Connection,
    bus_name: &str,
    nodes: &[ffi::Node],
    known: &mut std::collections::HashMap<u32, Registered>,
) {
    let mut seen = std::collections::HashSet::new();

    for n in nodes {
        seen.insert(n.id);
        let sig = node_signature(n);
        let changed = match known.get(&n.id) {
            Some(existing) => existing.generation_signature != sig,
            None => true,
        };
        if !changed {
            continue;
        }
        let path = node_path(n.id);
        // Idempotent: `remove` on an object that was never
        // registered simply returns `Ok(false)`, which is fine on a
        // node's first appearance.
        let _ = conn.object_server().remove::<NodeAccessible, _>(&path).await;
        let _ = conn.object_server().remove::<NodeComponent, _>(&path).await;
        let _ = conn.object_server().remove::<NodeAction, _>(&path).await;

        let password = n.state & ffi::state_bit::PASSWORD != 0;
        let role = guess_role(&n.class_name, password);
        let name = if !n.text.is_empty() { n.text.clone() } else { n.content_description.clone() };
        let description = if n.text.is_empty() { String::new() } else { n.content_description.clone() };

        let node = NodeAccessible { bus_name: bus_name.to_string(), name, description, role, state: n.state };
        if let Err(e) = conn.object_server().at(&path, node).await {
            tracing::warn!(target: "accessibility", "could not register node {}: {e}", n.id);
            // Its old objects are gone, so the next snapshot has to try again even
            // if the node is what it was before.
            known.remove(&n.id);
            continue;
        }
        let extents = NodeComponent { left: n.left, top: n.top, right: n.right, bottom: n.bottom };
        let _ = conn.object_server().at(&path, extents).await;
        let actions = n.actions.iter().map(|&id| (action_name(id).to_string(), String::new(), String::new())).collect();
        let _ = conn.object_server().at(&path, NodeAction { actions }).await;

        known.insert(n.id, Registered { generation_signature: sig });
    }

    // Anything previously known but not in this snapshot was
    // recycled — matches `AccessibilityNodeInfo.recycle()` clearing
    // the C++-side registry entry.
    let gone: Vec<u32> = known.keys().copied().filter(|id| !seen.contains(id)).collect();
    for id in gone {
        let path = node_path(id);
        let _ = conn.object_server().remove::<NodeAccessible, _>(&path).await;
        let _ = conn.object_server().remove::<NodeComponent, _>(&path).await;
        let _ = conn.object_server().remove::<NodeAction, _>(&path).await;
        known.remove(&id);
    }
}

/// Calls that arrive while this sleeps are answered all the same: zbus runs a
/// connection on a thread of its own whenever no `block_on` is running it.
fn poll_loop(conn: Connection, bus_name: &str, children: ChildIds) {
    let mut known: std::collections::HashMap<u32, Registered> = std::collections::HashMap::new();
    let mut last_generation = u32::MAX; // forces the first iteration to run.
    loop {
        let generation = ffi::generation();
        if generation != last_generation {
            last_generation = generation;
            let nodes = ffi::snapshot();
            zbus::block_on(publish(&conn, bus_name, &nodes, &mut known));
            *children.lock().expect("not poisoned") = nodes.iter().map(|n| n.id).collect();
        }

        // Announcements are drained every tick: an event is not standing state,
        // so there is no generation counter to gate on.
        while let Some((event_type, class_name, text)) = ffi::next_event() {
            tracing::debug!(
                target: "accessibility",
                // The text is whatever the engine announces, chat included, so only its size.
                "event type={event_type} class={class_name:?}, {} bytes of text (not yet forwarded as an AT-SPI signal — see docs/analysis/log-platform.md)",
                text.len()
            );
        }

        std::thread::sleep(Duration::from_millis(200));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whether a real AT-SPI bus is reachable; CI and containers often have
    /// none. It connects rather than only asking for the address, because the
    /// launcher keeps answering `GetAddress` after a second, since exited,
    /// `at-spi-bus-launcher` has replaced its socket file, and tests then fail
    /// with `Connection refused`.
    fn have_a11y_bus() -> bool {
        a11y_bus_address().is_ok_and(|a| cordial_bus::at(&a).is_ok())
    }

    /// A wrong AT-SPI ordinal or bit silently mislabels every node, so these are
    /// asserted whether or not a bus is reachable.
    #[test]
    fn state_words_pack_bits_the_way_a_live_at_spi_provider_was_observed_to() {
        // `GetState` packs `au` as `[low32, high32]`, bit N being
        // `AtspiStateType` ordinal N. `VISIBLE_TO_USER` is SHOWING(25) and
        // VISIBLE(30); `ENABLED` is its own bit 8 plus SENSITIVE(24).
        let [w0, w1] = state_words(ffi::state_bit::ENABLED | ffi::state_bit::VISIBLE_TO_USER);
        assert_eq!(w0, 0x4300_0100);
        assert_eq!(w1, 0);
    }

    /// Either of these gives the sandbox the interface of every application on the
    /// desktop, to read and to operate. The bridge needs neither.
    #[test]
    fn the_flatpak_is_not_given_the_hosts_accessibility_bus() {
        let manifest = include_str!("../../../../packaging/io.github.luohoa97.Cordial.yml");
        let grants = manifest.lines().map(str::trim).filter(|l| l.starts_with("- --"));
        let raw: Vec<_> = grants.filter(|l| l.contains("org.a11y.") || l.contains("at-spi")).collect();
        assert!(raw.is_empty(), "{raw:?}");
    }

    #[test]
    fn guess_role_prefers_the_more_specific_match() {
        // "textbox" would also match the later `label`/`text` branch, so this
        // pins the order of the checks.
        assert_eq!(guess_role("Roblox.TextBox", false), role::ENTRY);
        assert_eq!(guess_role("Roblox.TextLabel", false), role::LABEL);
        assert_eq!(guess_role("Roblox.TextButton", false), role::PUSH_BUTTON);
    }

    /// Registers the root objects, calls the real `Socket.Embed`, then reads
    /// them back over the bus as a client would.
    #[test]
    fn connecting_registers_a_root_object_a_real_at_spi_client_can_read() {
        if !have_a11y_bus() {
            eprintln!("skipping: no AT-SPI bus reachable in this environment");
            return;
        }
        let (_conn, bus_name, _children) =
            connect().expect("connecting to a real, reachable AT-SPI bus should succeed");

        // A second, independent connection stands in for "some other
        // process" — the same arm's-length check `notify.rs` makes by going
        // through the real portal rather than asserting on its own request.
        let address = a11y_bus_address().expect("checked reachable above");
        let (client, _) = cordial_bus::at(&address).expect("a second connection to the same bus should also succeed");

        let toolkit: zbus::OwnedVariant = cordial_bus::call(
            &client,
            &bus_name,
            ROOT_PATH,
            "org.freedesktop.DBus.Properties",
            "Get",
            &("org.a11y.atspi.Application", "ToolkitName"),
        )
        .expect("the root Application object should answer a property read");
        let toolkit: String = toolkit.try_into().expect("ToolkitName is a string");
        assert_eq!(toolkit, "Cordial");
    }

    /// The engine publishes no nodes in an ordinary client, so nothing else runs
    /// [`publish`].
    #[test]
    fn a_node_appears_changes_and_goes_with_the_snapshot() {
        if !have_a11y_bus() {
            eprintln!("skipping: no AT-SPI bus reachable in this environment");
            return;
        }
        let (conn, bus_name, _children) = connect().expect("connecting to a real, reachable AT-SPI bus should succeed");
        let address = a11y_bus_address().expect("checked reachable above");
        let (client, _) = cordial_bus::at(&address).expect("a second connection to the same bus should also succeed");
        let name = || -> zbus::Result<String> {
            let of = ("org.a11y.atspi.Accessible", "Name");
            let path = node_path(7);
            let value: zbus::OwnedVariant =
                cordial_bus::call(&client, &bus_name, path.as_str(), "org.freedesktop.DBus.Properties", "Get", &of)?;
            value.try_into()
        };

        let mut known = std::collections::HashMap::new();
        for text in ["Play", "Stop"] {
            let node = ffi::Node { id: 7, text: text.to_string(), ..Default::default() };
            zbus::block_on(publish(&conn, &bus_name, &[node], &mut known));
            assert_eq!(name().expect("a published node answers"), text);
        }
        zbus::block_on(publish(&conn, &bus_name, &[], &mut known));
        assert!(name().is_err(), "a node that is gone must not answer");
    }
}
