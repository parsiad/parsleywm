use std::collections::{HashMap, HashSet, VecDeque};
use std::os::unix::process::CommandExt;
use std::process::{Command as ProcessCommand, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use log::{debug, info, warn};
use x11rb::CURRENT_TIME;
use x11rb::connection::Connection;
use x11rb::errors::ReplyError;
use x11rb::protocol::xproto::{
    AtomEnum, ChangeWindowAttributesAux, ClientMessageEvent, ConfigureRequestEvent, ConfigureWindowAux, ConnectionExt,
    EventMask, InputFocus, KeyButMask, MapState, ModMask, NotifyMode, StackMode, Window,
};
use x11rb::protocol::{ErrorKind, Event};

use crate::commands::Command;
use crate::config::{Config, Trigger};
use crate::editor::{Edit, Editor};
use crate::ewmh::{ClientRequest, Strut, WindowType};
use crate::geometry::Rect;
use crate::layout::{LayoutGeometry, SlotId, WindowId};
use crate::overlay::Overlay;
use crate::tabs::TabBars;
use crate::workspace::{Client, SlotChange, Workspaces};
use crate::x11::{X11, changed_geometry};

const RESIZE_PREVIEW_INTERVAL: Duration = Duration::from_millis(16);

// A client can disappear between an event and a synchronous property or geometry query.
// Its DestroyNotify will clean up any state we already recorded.
fn window_disappeared(error: &anyhow::Error) -> bool {
    matches!(error.downcast_ref::<ReplyError>(), Some(ReplyError::X11Error(x11))
        if matches!(x11.error_kind, ErrorKind::Window | ErrorKind::Drawable))
}

enum LoopAction {
    Continue,
    Exit,
}

/// X11 delivers events in request order. A window ID can be reused before
/// the server reports a hide, so retire requests by sequence.
#[derive(Default)]
struct PendingUnmaps(VecDeque<(u64, Window)>);

impl PendingUnmaps {
    fn record(&mut self, sequence: u64, window: Window) {
        self.0.push_back((sequence, window));
    }

    fn discard_before(&mut self, sequence: u64) {
        while self.0.front().is_some_and(|&(sent, _)| sent < sequence) {
            self.0.pop_front();
        }
    }

    fn take(&mut self, sequence: u64, window: Window) -> bool {
        self.0.pop_front_if(|entry| *entry == (sequence, window)).is_some()
    }
}

pub struct WindowManager {
    x11: X11,
    config: Config,
    state: Workspaces,
    client_list: Vec<Window>,
    pending_unmaps: PendingUnmaps,
    raw_pointer: bool,
    focus_after: u64,
    docks: HashMap<Window, Strut>,
    key_bindings: Vec<(u8, ModMask, Command)>,
    button_bindings: Vec<(u8, ModMask, Command)>,
    modifier_keycodes: HashSet<u8>,
    editor: Editor,
    overlay: Overlay,
    tabs: TabBars,
    tab_drag: Option<WindowId>,
    screen_bounds: Rect,
    geometry: LayoutGeometry,
}

impl WindowManager {
    pub fn new(config: Config) -> Result<WindowManager> {
        let x11 = X11::connect()?;
        x11.claim_root(config.colors.background)?;
        let screen = x11.screen();
        let screen_bounds = Rect::new(0, 0, u32::from(screen.width_in_pixels), u32::from(screen.height_in_pixels));
        let current = x11.read_desktop(x11.root, config.workspaces.len())?.unwrap_or(0);
        let state = Workspaces::new(config.workspaces.len(), current, config.float_overflow);
        let raw_pointer = match x11.observe_pointer() {
            Ok(()) => true,
            Err(error) => {
                warn!("XInput2 unavailable, using focus on pointer entry: {error}");
                false
            }
        };
        let mut manager = WindowManager {
            x11,
            geometry: state.active().layout.geometry(screen_bounds),
            state,
            tabs: TabBars::new(&config.tab_font)?,
            tab_drag: None,
            config,
            client_list: Vec::new(),
            pending_unmaps: PendingUnmaps::default(),
            raw_pointer,
            focus_after: 0,
            docks: HashMap::new(),
            key_bindings: Vec::new(),
            button_bindings: Vec::new(),
            modifier_keycodes: HashSet::new(),
            editor: Editor::default(),
            overlay: Overlay::default(),
            screen_bounds,
        };
        manager.x11.publish_ewmh_support(&manager.config.workspaces, current)?;
        manager.install_bindings()?;
        manager.adopt_existing_windows()?;
        manager.refresh_work_area()?;
        manager.x11.publish_client_list(&manager.client_list)?;
        Ok(manager)
    }

    pub fn run(&mut self) -> Result<()> {
        info!("ParsleyWM is managing root window 0x{:x}", self.x11.root);
        let mut pending = None;
        let mut last_resize_preview = None;
        loop {
            let mut drew_resize_preview = false;
            let mut event_with_sequence = match pending.take() {
                Some(event) => event,
                None => self.x11.connection.wait_for_event_with_sequence().context("X11 connection closed")?,
            };
            if matches!(event_with_sequence.0, Event::MotionNotify(_) | Event::XinputRawMotion(_)) {
                let resizing = self.editor.resizing_window();
                drew_resize_preview = resizing;
                if resizing
                    && let Some(remaining) = last_resize_preview
                        .and_then(|last: Instant| RESIZE_PREVIEW_INTERVAL.checked_sub(last.elapsed()))
                {
                    std::thread::sleep(remaining);
                }
                loop {
                    match self.x11.connection.poll_for_event_with_sequence()? {
                        // Raw motion has no coordinates. Query once per burst outside the editor,
                        // and keep the last grabbed MotionNotify for a layout gesture.
                        Some((Event::XinputRawMotion(_), _)) => {}
                        Some(next @ (Event::MotionNotify(_), _)) => event_with_sequence = next,
                        // Client ConfigureNotify events are otherwise ignored and
                        // should not prevent adjacent pointer motion from coalescing.
                        Some((Event::ConfigureNotify(next), _)) if next.window != self.x11.root => {}
                        Some(next) => {
                            pending = Some(next);
                            break;
                        }
                        None => break,
                    }
                }
            }
            let (event, sequence) = event_with_sequence;
            debug!("X11 event: {event:?}");
            let action = match self.handle_event(event, sequence) {
                Err(error) if window_disappeared(&error) => {
                    debug!("client disappeared: {error}");
                    LoopAction::Continue
                }
                result => result?,
            };
            self.x11.connection.flush()?;
            if drew_resize_preview {
                last_resize_preview = Some(Instant::now());
            } else if !self.editor.resizing_window() {
                last_resize_preview = None;
            }
            match action {
                LoopAction::Continue => {}
                LoopAction::Exit => return Ok(()),
            }
        }
    }

    fn handle_event(&mut self, event: Event, sequence: u64) -> Result<LoopAction> {
        self.pending_unmaps.discard_before(sequence);
        match event {
            Event::MapRequest(event) => self.manage(event.window, true)?,
            Event::MapNotify(event) => self.observe_mapped_window(event.window)?,
            Event::ConfigureRequest(event) => self.handle_configure_request(&event)?,
            Event::ClientMessage(event) => self.handle_client_message(&event)?,
            Event::DestroyNotify(event) => self.unmanage(event.window, false)?,
            // Both the client and root receive notifications. Only consume the root copy,
            // and match our own hides even if a later switch already remapped the client.
            Event::UnmapNotify(event) if event.event == self.x11.root => {
                if !self.pending_unmaps.take(sequence, event.window) {
                    self.unmanage(event.window, true)?;
                }
            }
            Event::PropertyNotify(event) => {
                self.handle_dock_property(event.window, event.atom)?;
                self.handle_client_property(event.window, event.atom)?;
            }
            Event::XinputRawMotion(_) | Event::XinputRawButtonPress(_)
                if self.tab_drag.is_none() && !self.editor.active() && !self.editor.dragging() =>
            {
                let pointer = self.x11.connection.query_pointer(self.x11.root)?.reply()?;
                let window = WindowId(pointer.child);
                if self.state.active().focused_window != Some(window) {
                    self.focus_window(window)?;
                }
            }
            Event::EnterNotify(event) if sequence >= self.focus_after => {
                debug!("pointer entered 0x{:x}: mode={:?}, detail={:?}", event.event, event.mode, event.detail);
                if event.mode == NotifyMode::NORMAL && !self.editor.active() && !self.editor.dragging() {
                    self.focus_window(WindowId(event.event))?;
                }
            }
            Event::KeyPress(event) => {
                self.editor.pointer = (i32::from(event.root_x), i32::from(event.root_y));
                if self.modifier_keycodes.contains(&event.detail) {
                    if self.editor.press_modifier(event.detail) {
                        self.editor.focus_baseline = self.window_at(self.editor.pointer.0, self.editor.pointer.1)?;
                        if !self.x11.grab_pointer()? {
                            warn!("could not grab the pointer for layout editing");
                        }
                    }
                    self.refresh_overlay()?;
                } else if let Some(command) = bound_command(&self.key_bindings, event.detail, modifiers(event.state)) {
                    return self.execute_command(command);
                }
            }
            Event::KeyRelease(event) => {
                self.editor.pointer = (i32::from(event.root_x), i32::from(event.root_y));
                if self.editor.release_modifier(event.detail) {
                    self.editor.cancel();
                    self.overlay.clear(&self.x11)?;
                    self.x11.ungrab_pointer()?;
                    self.sync_pointer_focus()?;
                    self.editor.focus_baseline = None;
                }
            }
            Event::ButtonPress(_) if self.tab_drag.is_some() => {}
            Event::ButtonPress(event) if self.tabs.contains(event.event) => {
                self.press_tab(event.detail, event.root_x.into(), event.root_y.into())?;
            }
            Event::ButtonRelease(event) if event.detail == 1 && self.tab_drag.is_some() => {
                let window = self.tab_drag.take().unwrap();
                let (x, y) = (event.root_x.into(), event.root_y.into());
                if let Some(slot) = self.geometry.slot_at(x, y) {
                    let layout = &self.state.active().layout;
                    let index = self.tabs.hit(layout, x, y).map(|(_, index)| index);
                    // A click already selected the tab on press.
                    if layout.slot_for_window(window) != Some(slot)
                        || index.is_some_and(|i| layout.tabs(slot).get(i) != Some(&window))
                    {
                        self.move_tab(window, slot, index)?;
                    }
                }
            }
            Event::ButtonPress(event) => {
                return self.handle_button_press(
                    event.detail,
                    event.state,
                    i32::from(event.root_x),
                    i32::from(event.root_y),
                );
            }
            Event::ButtonRelease(event) => {
                self.handle_button_release(event.detail, i32::from(event.root_x), i32::from(event.root_y))?
            }
            Event::MotionNotify(event) => {
                let pointer = (i32::from(event.root_x), i32::from(event.root_y));
                if self.editor.pointer != pointer {
                    self.editor.pointer = pointer;
                    self.refresh_overlay()?;
                }
            }
            Event::ConfigureNotify(event) if event.window == self.x11.root => {
                self.screen_bounds.width = u32::from(event.width);
                self.screen_bounds.height = u32::from(event.height);
                self.reload_dock_struts()?;
            }
            _ => {}
        }
        Ok(LoopAction::Continue)
    }

    pub fn run_startup(&self) {
        for command in &self.config.startup {
            self.spawn_command(command);
        }
    }

    fn install_bindings(&mut self) -> Result<()> {
        for keycode in self.x11.keycodes_for_modifier(self.config.editor_modifier)? {
            self.x11.grab_modifier_key(keycode)?;
            self.modifier_keycodes.insert(keycode);
        }
        if self.modifier_keycodes.is_empty() {
            anyhow::bail!("editor_modifier has no keys in the X11 modifier map");
        }
        for binding in std::mem::take(&mut self.config.bindings) {
            match binding.trigger {
                Trigger::Key(keysym) => {
                    self.bind_key(keysym, binding.modifiers, binding.command)?;
                }
                Trigger::Button(button) => {
                    self.button_bindings.push((button, binding.modifiers, binding.command));
                }
            }
        }
        self.x11.connection.flush()?;
        Ok(())
    }

    fn bind_key(&mut self, keysym: u32, modifiers: ModMask, command: Command) -> Result<()> {
        let Some(keycode) = self.x11.keycode_for_keysym(keysym)? else {
            warn!("keysym 0x{keysym:x} is absent from the current keyboard map");
            return Ok(());
        };
        self.x11.grab_key(keycode, modifiers)?;
        self.key_bindings.push((keycode, modifiers, command));
        Ok(())
    }

    fn adopt_existing_windows(&mut self) -> Result<()> {
        let windows = self.x11.connection.query_tree(self.x11.root)?.reply()?.children;
        for window in windows {
            if let Err(error) = self.manage(window, false)
                && !window_disappeared(&error)
            {
                return Err(error);
            }
        }
        Ok(())
    }

    fn manage(&mut self, window: Window, map: bool) -> Result<()> {
        let id = WindowId(window);
        if let Some(client) = self.state.clients.get(&id) {
            if map && client.workspace == self.state.current && !client.mapped {
                self.activate_tab(id)?;
            }
            return Ok(());
        }
        if self.docks.contains_key(&window) {
            if map {
                self.x11.connection.map_window(window)?;
            }
            return Ok(());
        }
        let attributes = self.x11.connection.get_window_attributes(window)?.reply()?;
        let mapped = attributes.map_state != MapState::UNMAPPED;
        // A previous WM may have hidden this client on another workspace.
        if !map && !mapped && !self.x11.is_iconic(window)? {
            return Ok(());
        }
        let window_type = self.x11.window_type(window)?;
        if window_type == WindowType::Dock {
            return self.manage_dock(window, map);
        }
        if attributes.override_redirect {
            if map {
                self.x11.connection.map_window(window)?;
            }
            return Ok(());
        }
        let geometry = self.x11.connection.get_geometry(window)?.reply()?;
        let rect = Rect::new(
            i32::from(geometry.x),
            i32::from(geometry.y),
            u32::from(geometry.width),
            u32::from(geometry.height),
        );
        let mut mask = EventMask::STRUCTURE_NOTIFY | EventMask::PROPERTY_CHANGE;
        if !self.raw_pointer {
            mask |= EventMask::ENTER_WINDOW;
        }
        self.x11.connection.change_window_attributes(
            window,
            &ChangeWindowAttributesAux::new().event_mask(mask).border_pixel(self.config.colors.border),
        )?;
        self.x11
            .connection
            .configure_window(window, &ConfigureWindowAux::new().border_width(self.config.border_width))?;
        let workspace = self.x11.read_desktop(window, self.config.workspaces.len())?.unwrap_or(self.state.current);
        let visible = workspace == self.state.current;
        let fullscreen = self.x11.window_requests_fullscreen(window)?;
        let tiled = window_type != WindowType::Dialog && !self.is_floating_class(window)?;
        let preferred = if visible {
            let pointer = self.x11.connection.query_pointer(self.x11.root)?.reply()?;
            self.editor.pointer = (i32::from(pointer.root_x), i32::from(pointer.root_y));
            self.geometry.slot_at(self.editor.pointer.0, self.editor.pointer.1)
        } else {
            None
        };
        self.state.manage(id, Client { workspace, floating_rect: rect, fullscreen, mapped }, tiled, preferred);
        self.x11.set_window_desktop(window, Some(workspace))?;
        self.client_list.push(window);
        self.x11.publish_client_list(&self.client_list)?;
        self.sync_visibility(id, visible)?;
        info!("managing window 0x{window:x} on workspace {}", workspace + 1);
        if visible {
            self.retile()?;
        }
        Ok(())
    }

    fn sync_visibility(&mut self, id: WindowId, visible: bool) -> Result<()> {
        let client = self.state.clients.get_mut(&id).unwrap();
        let mapped = std::mem::replace(&mut client.mapped, visible);
        let window = id.0;
        self.x11.set_wm_state(window, visible)?;
        if visible && !mapped {
            self.x11.connection.map_window(window)?;
        } else if !visible && mapped {
            let sequence = self.x11.connection.unmap_window(window)?.sequence_number();
            self.pending_unmaps.record(sequence, window);
        }
        Ok(())
    }

    fn switch_workspace(&mut self, target: usize) -> Result<()> {
        if self.state.switch(target).is_none() {
            return Ok(());
        }
        self.x11.set_current_desktop(target)?;
        self.finish_workspace_change()
    }

    fn send_to_workspace(&mut self, window: WindowId, target: usize) -> Result<()> {
        let Some(transfer) = self.state.send(window, target) else {
            return Ok(());
        };
        let affects_current = transfer.source == self.state.current || target == self.state.current;
        self.x11.set_window_desktop(window.0, Some(target))?;

        if transfer.restore_floating {
            self.configure_floating(window, None)?;
        }
        if affects_current {
            self.finish_workspace_change()?;
        }
        Ok(())
    }

    fn finish_workspace_change(&mut self) -> Result<()> {
        self.tab_drag = None;
        self.editor.cancel();
        self.refresh_layout(self.geometry.bounds)?;
        // Remapping the windows under a stationary pointer must not steal the restored focus.
        if !self.raw_pointer {
            self.focus_after = self.x11.connection.no_operation()?.sequence_number();
        }
        Ok(())
    }

    fn is_floating_class(&self, window: Window) -> Result<bool> {
        let property = self
            .x11
            .connection
            .get_property(false, window, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, u32::MAX)?
            .reply()?;
        Ok(wm_class(&property.value).is_some_and(|class| self.config.floating_classes.contains(class)))
    }

    fn unmanage(&mut self, window: Window, withdrawn: bool) -> Result<()> {
        let dock = self.docks.remove(&window).is_some();
        let id = WindowId(window);
        self.tabs.forget_title(id);
        if self.tab_drag == Some(id) {
            self.tab_drag = None;
        }
        let client = self.state.unmanage(id);
        if !dock && client.is_none() {
            return Ok(());
        }
        self.client_list.retain(|&managed| managed != window);
        self.x11.publish_client_list(&self.client_list)?;
        if withdrawn {
            self.x11.clear_client_properties(window)?;
        }
        if let Some(client) = client {
            self.editor.cancel_window(id);
            if client.workspace == self.state.current {
                self.retile()?;
            }
        } else {
            self.refresh_work_area()?;
        }
        info!("unmanaged window 0x{window:x}");
        Ok(())
    }

    fn observe_mapped_window(&mut self, window: Window) -> Result<()> {
        if self.docks.contains_key(&window)
            || self.state.clients.contains_key(&WindowId(window))
            || self.tabs.contains(window)
            || self.overlay.contains(window)
        {
            return Ok(());
        }
        let attributes = self.x11.connection.get_window_attributes(window)?.reply()?;
        if attributes.override_redirect && self.x11.window_type(window)? == WindowType::Dock {
            self.manage_dock(window, false)?;
        }
        Ok(())
    }

    fn manage_dock(&mut self, window: Window, map: bool) -> Result<()> {
        let strut = self.x11.read_strut(window, self.screen_bounds)?;
        self.x11.connection.change_window_attributes(
            window,
            &ChangeWindowAttributesAux::new().event_mask(EventMask::STRUCTURE_NOTIFY | EventMask::PROPERTY_CHANGE),
        )?;
        self.docks.insert(window, strut);
        self.x11.set_window_desktop(window, None)?;
        self.client_list.push(window);
        self.x11.publish_client_list(&self.client_list)?;
        if map {
            self.x11.connection.map_window(window)?;
        }
        self.x11.connection.configure_window(window, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE))?;
        info!("managing dock window 0x{window:x} with strut {strut:?}");
        self.refresh_work_area()
    }

    fn handle_dock_property(&mut self, window: Window, atom: u32) -> Result<()> {
        if self.docks.contains_key(&window)
            && (atom == self.x11.atoms.net_wm_strut || atom == self.x11.atoms.net_wm_strut_partial)
        {
            let strut = self.x11.read_strut(window, self.screen_bounds)?;
            self.docks.insert(window, strut);
            self.refresh_work_area()?;
        }
        Ok(())
    }

    fn reload_dock_struts(&mut self) -> Result<()> {
        for (&window, strut) in &mut self.docks {
            *strut = self.x11.read_strut(window, self.screen_bounds)?;
        }
        self.refresh_work_area()
    }

    fn refresh_work_area(&mut self) -> Result<()> {
        let area = Strut::work_area(self.screen_bounds, self.docks.values());
        if area != self.geometry.bounds {
            self.editor.cancel();
        }
        self.x11.publish_work_area(area, self.config.workspaces.len())?;
        debug!("work area: {area:?}");
        self.refresh_layout(area)
    }

    fn handle_configure_request(&mut self, event: &ConfigureRequestEvent) -> Result<()> {
        let window = WindowId(event.window);
        let changes = ConfigureWindowAux::from_configure_request(event);
        if let Some((client, layout)) = self.state.client_and_layout_mut(window) {
            if client.fullscreen {
                return self.configure_fullscreen(window);
            }
            if layout.slot_for_window(window).is_some() {
                return Ok(());
            }
            let rect = &mut client.floating_rect;
            rect.x = changes.x.unwrap_or(rect.x);
            rect.y = changes.y.unwrap_or(rect.y);
            rect.width = changes.width.unwrap_or(rect.width);
            rect.height = changes.height.unwrap_or(rect.height);
        }
        self.x11.connection.configure_window(event.window, &changes)?;
        Ok(())
    }

    fn handle_client_message(&mut self, event: &ClientMessageEvent) -> Result<()> {
        let window = WindowId(event.window);
        match self.x11.client_request(event) {
            Some(ClientRequest::SwitchDesktop(target)) => self.switch_workspace(target),
            Some(ClientRequest::SendToDesktop(target)) => self.send_to_workspace(window, target),
            Some(ClientRequest::Fullscreen(action)) => {
                let Some(client) = self.state.clients.get(&window) else {
                    return Ok(());
                };
                self.set_fullscreen(window, action.apply(client.fullscreen), true)
            }
            None => Ok(()),
        }
    }

    fn handle_client_property(&mut self, window: Window, atom: u32) -> Result<()> {
        let window = WindowId(window);
        if atom == self.x11.atoms.net_wm_name || atom == u32::from(AtomEnum::WM_NAME) {
            self.tabs.forget_title(window);
            let layout = &self.state.active().layout;
            if let Some(slot) = layout.slot_for_window(window) {
                self.tabs.paint(&self.x11, &self.config, layout, slot)?;
            }
            return Ok(());
        }
        if atom != self.x11.atoms.net_wm_state || !self.state.clients.contains_key(&window) {
            return Ok(());
        }
        let enabled = self.x11.window_requests_fullscreen(window.0)?;
        self.set_fullscreen(window, enabled, false)
    }

    fn set_fullscreen(&mut self, window: WindowId, enabled: bool, update_property: bool) -> Result<()> {
        let Some((client, layout)) = self.state.client_and_layout_mut(window) else {
            return Ok(());
        };
        let workspace = client.workspace;
        let changed = client.fullscreen != enabled;
        client.fullscreen = enabled;
        if update_property {
            self.x11.update_fullscreen_property(window.0, enabled)?;
        }
        if !changed {
            return Ok(());
        }
        self.editor.cancel_window(window);
        if enabled {
            info!("window 0x{:x} entered fullscreen", window.0);
            self.configure_fullscreen(window)?;
        } else {
            info!("window 0x{:x} left fullscreen", window.0);
            if layout.slot_for_window(window).is_none() {
                self.configure_floating(window, None)?;
            }
        }
        if workspace == self.state.current {
            self.retile()?;
        }
        Ok(())
    }

    fn configure_fullscreen(&self, window: WindowId) -> Result<()> {
        self.x11.connection.configure_window(
            window.0,
            &changed_geometry(None, self.screen_bounds).border_width(0).stack_mode(StackMode::ABOVE),
        )?;
        Ok(())
    }

    fn execute_command(&mut self, command: Command) -> Result<LoopAction> {
        if self.editor.active() {
            self.sync_pointer_focus()?;
        }
        let focused = self.state.active().focused_window;
        info!("command: {command:?}");
        match command {
            Command::Exec(command) => self.spawn_command(&command),
            Command::Workspace(target) => self.switch_workspace(target)?,
            Command::SendToWorkspace(target) => {
                if let Some(window) = focused {
                    self.send_to_workspace(window, target)?;
                }
            }
            Command::Focus(direction) => {
                self.state.active_mut().focus_direction(direction, &self.geometry);
                self.update_focus()?;
            }
            Command::CycleTab { forward } => {
                let layout = &self.state.active().layout;
                if let Some(slot) = focused.and_then(|window| layout.slot_for_window(window)) {
                    self.cycle_tab(slot, forward)?;
                }
            }
            Command::ToggleFloating => {
                if let Some(window) = focused {
                    self.editor.cancel_window(window);
                    if self.state.active_mut().layout.remove_window(window) {
                        self.configure_floating(window, None)?;
                    } else if self.state.active_mut().tile(window, None).is_none() {
                        warn!("cannot tile window 0x{:x}: no empty leaves", window.0);
                    }
                    self.retile()?;
                }
            }
            Command::ToggleFullscreen => {
                if let Some(window) = focused {
                    let enabled = !self.state.clients[&window].fullscreen;
                    self.set_fullscreen(window, enabled, true)?;
                }
            }
            Command::Kill => {
                if let Some(window) = focused {
                    self.close_window(window);
                }
            }
            Command::EditSlot(edit) => {
                let (x, y) = self.editor.pointer;
                if let Some(slot) = self.geometry.slot_at(x, y)
                    && let SlotChange::Applied { evicted } = self.state.active_mut().edit_slot(slot, edit)?
                {
                    self.editor.cancel();
                    for window in evicted {
                        self.configure_floating(window, None)?;
                    }
                    self.refresh_layout(self.geometry.bounds)?;
                }
            }
            Command::Exit => return Ok(LoopAction::Exit),
        }
        Ok(LoopAction::Continue)
    }

    fn spawn_command(&self, command: &[String]) {
        let Some((executable, arguments)) = command.split_first() else {
            return;
        };
        match ProcessCommand::new(executable)
            .args(arguments)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
        {
            Ok(child) => info!("launched {} as pid {}", executable, child.id()),
            Err(error) => warn!("could not launch {executable}: {error}"),
        }
    }

    fn close_window(&self, window: WindowId) {
        if let Err(error) = self.x11.kill(window.0) {
            warn!("could not close window 0x{:x}: {error}", window.0);
        }
    }

    fn press_tab(&mut self, button: u8, x: i32, y: i32) -> Result<()> {
        let layout = &self.state.active().layout;
        let Some((slot, index)) = self.tabs.hit(layout, x, y) else { return Ok(()) };
        let window = layout.tabs(slot)[index];
        match button {
            1 => {
                // X keeps delivering releases to the bar until the button is up.
                self.tab_drag = Some(window);
                self.activate_tab(window)?;
            }
            2 => self.close_window(window),
            4..=7 => self.cycle_tab(slot, matches!(button, 5 | 7))?,
            _ => {}
        }
        Ok(())
    }

    fn cycle_tab(&mut self, slot: SlotId, forward: bool) -> Result<()> {
        if let Some(window) = self.state.active().layout.cycle_tab(slot, forward) {
            self.activate_tab(window)?;
        }
        Ok(())
    }

    fn activate_tab(&mut self, window: WindowId) -> Result<()> {
        self.state.active_mut().focus_window(window);
        self.retile()
    }

    fn move_tab(&mut self, window: WindowId, slot: SlotId, index: Option<usize>) -> Result<()> {
        let workspace = self.state.active_mut();
        workspace.layout.move_tab(window, slot, index)?;
        workspace.focused_window = Some(window);
        self.retile()
    }

    fn handle_button_press(&mut self, button: u8, state: KeyButMask, x: i32, y: i32) -> Result<LoopAction> {
        self.editor.pointer = (x, y);
        if self.editor.dragging() {
            return Ok(LoopAction::Continue);
        }
        let modifiers = modifiers(state);
        if let Some(command) = bound_command(&self.button_bindings, button, modifiers) {
            return self.execute_command(command);
        }
        let hovered = self.window_at(x, y)?;
        self.editor.begin(button, modifiers, &self.config, &self.geometry, &self.state, hovered);
        self.refresh_and_raise_overlay()?;
        Ok(LoopAction::Continue)
    }

    fn handle_button_release(&mut self, button: u8, x: i32, y: i32) -> Result<()> {
        self.editor.pointer = (x, y);
        match self.editor.finish(button, &self.geometry) {
            Some(Edit::Floating(window, rect)) => self.configure_floating(window, Some(rect))?,
            Some(Edit::Tab(window, slot)) => return self.move_tab(window, slot, None),
            Some(Edit::Assign(window, slot)) => {
                if let Some(evicted) = self.state.active_mut().place_window(window, slot)? {
                    self.configure_floating(evicted, None)?;
                }
                return self.retile();
            }
            Some(Edit::ResizeDivider(divider, coordinate)) => {
                match self.state.active_mut().layout.resize_divider(&divider, coordinate) {
                    Ok(()) => return self.refresh_layout(self.geometry.bounds),
                    Err(error) => warn!("resize divider: {error}"),
                }
            }
            None => {}
        }
        self.refresh_and_raise_overlay()
    }

    fn focus_window(&mut self, window: WindowId) -> Result<()> {
        if self.state.clients.get(&window).is_none_or(|client| !client.mapped) {
            return Ok(());
        }
        self.state.active_mut().focus_window(window);
        self.update_focus()
    }

    fn update_focus(&self) -> Result<()> {
        let focused = self.state.active().focused_window;
        for window in self.state.windows_on(self.state.current) {
            let color =
                if focused == Some(window) { self.config.colors.focused_border } else { self.config.colors.border };
            self.x11
                .connection
                .change_window_attributes(window.0, &ChangeWindowAttributesAux::new().border_pixel(color))?;
        }
        let focused = focused.map(|window| window.0);
        if let Some(window) = focused {
            self.x11.connection.set_input_focus(InputFocus::PARENT, window, CURRENT_TIME)?;
        } else {
            self.x11.connection.set_input_focus(InputFocus::POINTER_ROOT, self.x11.root, CURRENT_TIME)?;
        }
        self.x11.set_active_window(focused)
    }

    fn retile(&mut self) -> Result<()> {
        // Reconcile both workspace and tab changes, issuing exactly one unmap per hide.
        let layout = &self.state.active().layout;
        let hidden: HashSet<_> = layout.inactive_tabs().collect();
        let changes: Vec<_> = self
            .state
            .clients
            .iter()
            .filter_map(|(&id, client)| {
                let visible = client.workspace == self.state.current && !hidden.contains(&id);
                (visible != client.mapped).then_some((id, visible))
            })
            .collect();
        for (id, visible) in changes {
            self.sync_visibility(id, visible)?;
        }
        let layout = &self.state.active().layout;
        self.tabs.prune(&self.x11, layout, |id| self.state.clients[&id].fullscreen)?;
        // Destroying the pressed bar breaks X's implicit pointer grab.
        if let Some(id) = self.tab_drag
            && layout.slot_for_window(id).is_none_or(|slot| !self.tabs.contains_slot(slot))
        {
            self.tab_drag = None;
        }
        let rectangles = &self.geometry.rectangles;
        for (slot, WindowId(window)) in self.state.active().layout.assignments() {
            if self.state.clients[&WindowId(window)].fullscreen {
                continue;
            }
            let mut area = rectangles[&slot].inset(self.config.gap);
            self.tabs.arrange(&self.x11, &self.config, layout, slot, &mut area)?;
            let border_span = self.config.border_width.saturating_mul(2);
            area.width = area.width.saturating_sub(border_span);
            area.height = area.height.saturating_sub(border_span);
            self.x11.connection.configure_window(
                window,
                &changed_geometry(None, area).border_width(self.config.border_width).stack_mode(StackMode::BELOW),
            )?;
        }
        for window in self.state.windows_on(self.state.current) {
            if self.state.clients[&window].fullscreen {
                self.configure_fullscreen(window)?;
            }
        }
        // A keyboard edit can expose a sibling beneath the stationary pointer.
        if self.editor.active() {
            self.editor.focus_baseline = self.window_at(self.editor.pointer.0, self.editor.pointer.1)?;
        }
        self.update_focus()?;
        self.refresh_and_raise_overlay()
    }

    /// Recompute the projection only when the tree, workspace or work area changes.
    fn refresh_layout(&mut self, bounds: Rect) -> Result<()> {
        self.geometry = self.state.active().layout.geometry(bounds);
        self.retile()
    }

    /// Commit a drag, or restore the saved rectangle after leaving a tile or fullscreen.
    fn configure_floating(&mut self, window: WindowId, new_rect: Option<Rect>) -> Result<()> {
        let Some(client) = self.state.clients.get_mut(&window) else {
            return Ok(());
        };
        let rect = new_rect.unwrap_or(client.floating_rect);
        let previous = new_rect.map(|_| client.floating_rect);
        self.x11.connection.configure_window(
            window.0,
            &changed_geometry(previous, rect).border_width(self.config.border_width).stack_mode(StackMode::ABOVE),
        )?;
        client.floating_rect = rect;
        Ok(())
    }

    fn window_at(&self, x: i32, y: i32) -> Result<Option<WindowId>> {
        let children = self.x11.connection.query_tree(self.x11.root)?.reply()?.children;
        let tiled = &self.geometry.rectangles;
        Ok(children.into_iter().rev().find_map(|window| {
            let id = WindowId(window);
            let client = self.state.clients.get(&id)?;
            if !client.mapped {
                return None;
            }
            let rect = if client.fullscreen {
                self.screen_bounds
            } else {
                self.state
                    .active()
                    .layout
                    .slot_for_window(id)
                    .and_then(|slot| tiled.get(&slot).map(|rect| rect.inset(self.config.gap)))
                    .unwrap_or(client.floating_rect)
            };
            rect.contains(x, y).then_some(id)
        }))
    }

    fn sync_pointer_focus(&mut self) -> Result<()> {
        let hovered = self.window_at(self.editor.pointer.0, self.editor.pointer.1)?;
        if hovered != self.editor.focus_baseline {
            self.editor.focus_baseline = hovered;
            if let Some(window) = hovered {
                self.focus_window(window)?;
            }
        }
        Ok(())
    }

    fn refresh_and_raise_overlay(&mut self) -> Result<()> {
        self.refresh_overlay()?;
        self.overlay.raise(&self.x11)
    }

    fn refresh_overlay(&mut self) -> Result<()> {
        if self.editor.active() {
            self.overlay.draw(
                &self.x11,
                &self.config.colors,
                &self.state.active().layout,
                &self.geometry,
                &self.editor,
            )?;
        }
        Ok(())
    }
}

fn modifiers(state: KeyButMask) -> ModMask {
    ModMask::from(state.bits())
        & (ModMask::SHIFT | ModMask::CONTROL | ModMask::M1 | ModMask::M3 | ModMask::M4 | ModMask::M5)
}

fn wm_class(value: &[u8]) -> Option<&str> {
    std::str::from_utf8(value.split(|byte| *byte == 0).nth(1)?).ok().filter(|class| !class.is_empty())
}

fn bound_command(bindings: &[(u8, ModMask, Command)], input: u8, modifiers: ModMask) -> Option<Command> {
    bindings
        .iter()
        .find(|(bound_input, bound_modifiers, _)| *bound_input == input && *bound_modifiers == modifiers)
        .map(|(_, _, command)| command.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_hides_survive_earlier_events_for_the_same_window_id() {
        let mut hides = PendingUnmaps::default();
        hides.record(42, 7);
        hides.record(54, 7);
        // A destroy and a new map request for ID 7 were already in the queue.
        hides.discard_before(40);
        assert!(!hides.take(40, 7));
        hides.discard_before(42);
        assert!(hides.take(42, 7));
        assert!(!hides.take(42, 7));
        // Requests that generated no event must not swallow a later withdrawal.
        hides.discard_before(55);
        assert!(!hides.take(55, 7));
        assert!(hides.0.is_empty());
    }

    #[test]
    fn wm_class_uses_the_class_component() {
        assert_eq!(wm_class(b"instance\0Pavucontrol\0"), Some("Pavucontrol"));
        assert_eq!(wm_class(b"missing separator"), None);
        assert_eq!(wm_class(b"instance\0\xff\0"), None);
    }
}
