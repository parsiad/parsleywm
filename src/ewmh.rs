//! EWMH desktop and window properties, plus the related ICCCM WM_STATE hints.
use anyhow::Result;
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ClientMessageEvent, ConnectionExt, CreateWindowAux, PropMode, Window, WindowClass,
};
use x11rb::wrapper::ConnectionExt as _;
use x11rb::{COPY_DEPTH_FROM_PARENT, COPY_FROM_PARENT};

use crate::geometry::Rect;
use crate::x11::X11;

const NORMAL_STATE: u32 = 1;
const ICONIC_STATE: u32 = 3;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WindowType {
    Normal,
    Dialog,
    Dock,
}

impl WindowType {
    // Clients list their preferred type first, followed by fallbacks.
    fn from_atoms(types: &[Atom], supported: &[(Atom, Self)]) -> Self {
        types
            .iter()
            .find_map(|atom| supported.iter().find(|(id, _)| id == atom).map(|(_, kind)| *kind))
            .unwrap_or(Self::Normal)
    }
}

pub enum ClientRequest {
    SwitchDesktop(usize),
    SendToDesktop(usize),
    Fullscreen(StateAction),
}

#[derive(Debug, PartialEq)]
pub enum StateAction {
    Remove,
    Add,
    Toggle,
}

impl StateAction {
    fn parse(value: u32) -> Option<Self> {
        match value {
            0 => Some(Self::Remove),
            1 => Some(Self::Add),
            2 => Some(Self::Toggle),
            _ => None,
        }
    }

    pub fn apply(self, current: bool) -> bool {
        match self {
            Self::Remove => false,
            Self::Add => true,
            Self::Toggle => !current,
        }
    }
}

impl X11 {
    fn read_property32(&self, window: Window, property: Atom, kind: impl Into<Atom>, count: u32) -> Result<Vec<u32>> {
        let reply = self.connection.get_property(false, window, property, kind, 0, count)?.reply()?;
        Ok(reply.value32().map_or_else(Vec::new, Iterator::collect))
    }

    fn set_property32(&self, window: Window, property: Atom, kind: impl Into<Atom>, values: &[u32]) -> Result<()> {
        self.connection.change_property32(PropMode::REPLACE, window, property, kind, values)?;
        Ok(())
    }

    fn set_utf8(&self, window: Window, property: Atom, value: &[u8]) -> Result<()> {
        self.connection.change_property8(PropMode::REPLACE, window, property, self.atoms.utf8_string, value)?;
        Ok(())
    }

    pub fn publish_ewmh_support(&self, desktops: &[String], current: usize) -> Result<()> {
        let atoms = &self.atoms;
        let support_window = self.connection.generate_id()?;
        self.connection.create_window(
            COPY_DEPTH_FROM_PARENT,
            support_window,
            self.root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            COPY_FROM_PARENT,
            &CreateWindowAux::new(),
        )?;
        for window in [self.root, support_window] {
            self.set_property32(window, atoms.net_supporting_wm_check, AtomEnum::WINDOW, &[support_window])?;
        }
        self.set_utf8(support_window, atoms.net_wm_name, b"ParsleyWM")?;
        self.set_property32(
            self.root,
            atoms.net_supported,
            AtomEnum::ATOM,
            &[
                atoms.net_active_window,
                atoms.net_supporting_wm_check,
                atoms.net_number_of_desktops,
                atoms.net_desktop_names,
                atoms.net_current_desktop,
                atoms.net_desktop_viewport,
                atoms.net_client_list,
                atoms.net_wm_desktop,
                atoms.net_workarea,
                atoms.net_wm_strut,
                atoms.net_wm_strut_partial,
                atoms.net_wm_state,
                atoms.net_wm_state_fullscreen,
                atoms.net_wm_name,
                atoms.net_wm_window_type,
                atoms.net_wm_window_type_dialog,
                atoms.net_wm_window_type_normal,
                atoms.net_wm_window_type_dock,
            ],
        )?;
        self.set_property32(self.root, atoms.net_number_of_desktops, AtomEnum::CARDINAL, &[desktops.len() as u32])?;
        self.set_current_desktop(current)?;
        self.set_property32(self.root, atoms.net_desktop_viewport, AtomEnum::CARDINAL, &vec![0; desktops.len() * 2])?;
        let mut names = desktops.join("\0");
        names.push('\0');
        self.set_utf8(self.root, atoms.net_desktop_names, names.as_bytes())
    }

    pub fn client_request(&self, event: &ClientMessageEvent) -> Option<ClientRequest> {
        if event.format != 32 {
            return None;
        }
        let data = event.data.as_data32();
        let atoms = &self.atoms;
        if event.type_ == atoms.net_current_desktop && event.window == self.root {
            Some(ClientRequest::SwitchDesktop(data[0] as usize))
        } else if event.type_ == atoms.net_wm_desktop {
            Some(ClientRequest::SendToDesktop(data[0] as usize))
        } else if event.type_ == atoms.net_wm_state && data[1..=2].contains(&atoms.net_wm_state_fullscreen) {
            StateAction::parse(data[0]).map(ClientRequest::Fullscreen)
        } else {
            None
        }
    }

    /// Read the current desktop on the root, or the assigned desktop on a client.
    pub fn read_desktop(&self, window: Window, count: usize) -> Result<Option<usize>> {
        let property = if window == self.root { self.atoms.net_current_desktop } else { self.atoms.net_wm_desktop };
        let values = self.read_property32(window, property, AtomEnum::CARDINAL, 1)?;
        Ok(values.first().map(|&n| n as usize).filter(|&index| index < count))
    }

    pub fn set_current_desktop(&self, desktop: usize) -> Result<()> {
        self.set_property32(self.root, self.atoms.net_current_desktop, AtomEnum::CARDINAL, &[desktop as u32])
    }

    /// A dock on all desktops uses the EWMH sentinel 0xffffffff.
    pub fn set_window_desktop(&self, window: Window, desktop: Option<usize>) -> Result<()> {
        let value = desktop.map_or(u32::MAX, |desktop| desktop as u32);
        self.set_property32(window, self.atoms.net_wm_desktop, AtomEnum::CARDINAL, &[value])
    }

    pub fn publish_client_list(&self, windows: &[Window]) -> Result<()> {
        self.set_property32(self.root, self.atoms.net_client_list, AtomEnum::WINDOW, windows)
    }

    pub fn set_active_window(&self, window: Option<Window>) -> Result<()> {
        if let Some(window) = window {
            self.set_property32(self.root, self.atoms.net_active_window, AtomEnum::WINDOW, &[window])?;
        } else {
            self.connection.delete_property(self.root, self.atoms.net_active_window)?;
        }
        Ok(())
    }

    pub fn is_iconic(&self, window: Window) -> Result<bool> {
        let state = self.atoms.wm_state;
        Ok(self.read_property32(window, state, state, 1)?.first() == Some(&ICONIC_STATE))
    }

    pub fn set_wm_state(&self, window: Window, visible: bool) -> Result<()> {
        let state = if visible { NORMAL_STATE } else { ICONIC_STATE };
        self.set_property32(window, self.atoms.wm_state, self.atoms.wm_state, &[state, 0])
    }

    pub fn clear_client_properties(&self, window: Window) -> Result<()> {
        self.connection.delete_property(window, self.atoms.wm_state)?;
        self.connection.delete_property(window, self.atoms.net_wm_desktop)?;
        Ok(())
    }

    pub fn window_type(&self, window: Window) -> Result<WindowType> {
        let types = self.read_property32(window, self.atoms.net_wm_window_type, AtomEnum::ATOM, 32)?;
        Ok(WindowType::from_atoms(
            &types,
            &[
                (self.atoms.net_wm_window_type_dialog, WindowType::Dialog),
                (self.atoms.net_wm_window_type_normal, WindowType::Normal),
                (self.atoms.net_wm_window_type_dock, WindowType::Dock),
            ],
        ))
    }

    pub fn read_strut(&self, window: Window, bounds: Rect) -> Result<Strut> {
        for (property, count) in [(self.atoms.net_wm_strut_partial, 12), (self.atoms.net_wm_strut, 4)] {
            let values = self.read_property32(window, property, AtomEnum::CARDINAL, count)?;
            if values.len() == count as usize {
                return Ok(strut_from_values(&values, bounds));
            }
        }
        Ok(Strut::default())
    }

    pub fn publish_work_area(&self, area: Rect, count: usize) -> Result<()> {
        let bounds = [area.x.max(0) as u32, area.y.max(0) as u32, area.width, area.height];
        self.set_property32(self.root, self.atoms.net_workarea, AtomEnum::CARDINAL, &bounds.repeat(count))
    }

    fn window_states(&self, window: Window) -> Result<Vec<Atom>> {
        self.read_property32(window, self.atoms.net_wm_state, AtomEnum::ATOM, u32::MAX)
    }

    pub fn window_requests_fullscreen(&self, window: Window) -> Result<bool> {
        Ok(self.window_states(window)?.contains(&self.atoms.net_wm_state_fullscreen))
    }

    pub fn update_fullscreen_property(&self, window: Window, enabled: bool) -> Result<()> {
        let states = update_window_states(self.window_states(window)?, self.atoms.net_wm_state_fullscreen, enabled);
        if states.is_empty() {
            self.connection.delete_property(window, self.atoms.net_wm_state)?;
        } else {
            self.set_property32(window, self.atoms.net_wm_state, AtomEnum::ATOM, &states)?;
        }
        Ok(())
    }
}

fn update_window_states(mut states: Vec<u32>, fullscreen_atom: u32, enabled: bool) -> Vec<u32> {
    states.retain(|state| *state != fullscreen_atom);
    if enabled {
        states.push(fullscreen_atom);
    }
    states
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Strut {
    left: u32,
    right: u32,
    top: u32,
    bottom: u32,
}

impl Strut {
    /// Docks reserving the same edge overlap, so only the largest reservation counts.
    pub fn work_area<'a>(bounds: Rect, docks: impl Iterator<Item = &'a Self>) -> Rect {
        let reserved = docks.fold(Self::default(), |combined, strut| Self {
            left: combined.left.max(strut.left),
            right: combined.right.max(strut.right),
            top: combined.top.max(strut.top),
            bottom: combined.bottom.max(strut.bottom),
        });
        reserved.apply(bounds)
    }

    fn apply(self, bounds: Rect) -> Rect {
        let left = self.left.min(bounds.width);
        let right = self.right.min(bounds.width - left);
        let top = self.top.min(bounds.height);
        let bottom = self.bottom.min(bounds.height - top);
        Rect::new(
            bounds.x.saturating_add(left as i32),
            bounds.y.saturating_add(top as i32),
            bounds.width - left - right,
            bounds.height - top - bottom,
        )
    }
}

fn strut_from_values(values: &[u32], bounds: Rect) -> Strut {
    let mut strut = Strut { left: values[0], right: values[1], top: values[2], bottom: values[3] };
    if values.len() >= 12 {
        let x = bounds.x.max(0) as u32;
        let y = bounds.y.max(0) as u32;
        let intersects = |start: u32, end: u32, origin: u32, span: u32| {
            span > 0 && start <= end && start <= origin.saturating_add(span - 1) && end >= origin
        };
        if !intersects(values[4], values[5], y, bounds.height) {
            strut.left = 0;
        }
        if !intersects(values[6], values[7], y, bounds.height) {
            strut.right = 0;
        }
        if !intersects(values[8], values[9], x, bounds.width) {
            strut.top = 0;
        }
        if !intersects(values[10], values[11], x, bounds.width) {
            strut.bottom = 0;
        }
    }
    strut
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_recognized_window_type_wins() {
        use WindowType::*;
        let supported = [(1, Normal), (2, Dialog), (3, Dock)];
        assert_eq!(WindowType::from_atoms(&[99, 2, 1], &supported), Dialog);
        assert_eq!(WindowType::from_atoms(&[1, 2], &supported), Normal);
        assert_eq!(WindowType::from_atoms(&[3, 1], &supported), Dock);
        assert_eq!(WindowType::from_atoms(&[], &supported), Normal);
    }

    #[test]
    fn overlapping_docks_reserve_the_larger_strut_per_edge() {
        let bounds = Rect::new(0, 0, 1000, 500);
        let docks = [Strut { top: 32, ..Strut::default() }, Strut { top: 15, bottom: 20, ..Strut::default() }];
        assert_eq!(Strut::work_area(bounds, docks.iter()), Rect::new(0, 32, 1000, 448));
    }

    #[test]
    fn legacy_struts_reduce_the_work_area() {
        let bounds = Rect::new(0, 0, 1000, 500);
        let strut = strut_from_values(&[10, 20, 30, 40], bounds);
        assert_eq!(strut, Strut { left: 10, right: 20, top: 30, bottom: 40 });
        assert_eq!(strut.apply(bounds), Rect::new(10, 30, 970, 430));
    }

    #[test]
    fn partial_struts_only_apply_when_their_range_intersects() {
        let bounds = Rect::new(0, 0, 1280, 800);
        let values = [15, 0, 30, 20, 0, 799, 0, 0, 2000, 2200, 100, 200];
        assert_eq!(strut_from_values(&values, bounds), Strut { left: 15, right: 0, top: 0, bottom: 20 });
    }

    #[test]
    fn fullscreen_actions_follow_ewmh_semantics() {
        assert!(!StateAction::parse(0).unwrap().apply(true));
        assert!(StateAction::parse(1).unwrap().apply(false));
        assert!(StateAction::parse(2).unwrap().apply(false));
        assert!(!StateAction::parse(2).unwrap().apply(true));
        assert_eq!(StateAction::parse(99), None);
    }

    #[test]
    fn fullscreen_property_updates_preserve_other_states() {
        assert_eq!(update_window_states(vec![10, 20], 30, true), vec![10, 20, 30]);
        assert_eq!(update_window_states(vec![10, 30, 20, 30], 30, false), vec![10, 20]);
    }
}
