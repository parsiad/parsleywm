//! Client membership, focus and slot placement, independent of the X server.
use std::collections::HashMap;

use crate::commands::SlotEdit;
use crate::geometry::{Direction, Rect};
use crate::layout::{Layout, LayoutError, LayoutGeometry, SlotId, WindowId};

pub struct Client {
    pub workspace: usize,
    pub floating_rect: Rect,
    pub fullscreen: bool,
    pub mapped: bool,
}

pub struct Workspaces {
    pub clients: HashMap<WindowId, Client>,
    pub current: usize,
    entries: Vec<Workspace>,
}

pub struct Transfer {
    pub source: usize,
    pub restore_floating: bool,
}

impl Workspaces {
    pub fn new(count: usize, current: usize, float_overflow: bool) -> Self {
        let entries = (0..count).map(|_| Workspace { float_overflow, ..Workspace::default() }).collect();
        Self { entries, current, clients: HashMap::new() }
    }

    pub fn active(&self) -> &Workspace {
        &self.entries[self.current]
    }

    pub fn active_mut(&mut self) -> &mut Workspace {
        &mut self.entries[self.current]
    }

    pub fn client_and_layout_mut(&mut self, window: WindowId) -> Option<(&mut Client, &Layout)> {
        let client = self.clients.get_mut(&window)?;
        let layout = &self.entries[client.workspace].layout;
        Some((client, layout))
    }

    pub fn windows_on(&self, workspace: usize) -> impl Iterator<Item = WindowId> + '_ {
        self.clients.iter().filter(move |(_, client)| client.workspace == workspace).map(|(&id, _)| id)
    }

    pub fn manage(&mut self, window: WindowId, client: Client, tiled: bool, preferred: Option<SlotId>) {
        self.entries[client.workspace].attach(window, tiled, preferred);
        self.clients.insert(window, client);
    }

    pub fn unmanage(&mut self, window: WindowId) -> Option<Client> {
        let client = self.clients.remove(&window)?;
        self.entries[client.workspace].detach(window);
        Some(client)
    }

    /// Switch to a different valid workspace, returning the one to hide.
    pub fn switch(&mut self, target: usize) -> Option<usize> {
        if target == self.current || target >= self.entries.len() {
            return None;
        }
        Some(std::mem::replace(&mut self.current, target))
    }

    /// Keep floating windows floating. Incoming tiles follow the destination overflow policy.
    pub fn send(&mut self, window: WindowId, target: usize) -> Option<Transfer> {
        let client = self.clients.get_mut(&window)?;
        let source = client.workspace;
        if target == source || target >= self.entries.len() {
            return None;
        }
        let tiled = self.entries[source].detach(window);
        let slot = self.entries[target].attach(window, tiled, None);
        client.workspace = target;
        Some(Transfer { source, restore_floating: tiled && slot.is_none() && !client.fullscreen })
    }
}

#[derive(Default)]
pub struct Workspace {
    pub layout: Layout,
    float_overflow: bool,
    pub focused_window: Option<WindowId>,
}

#[derive(Debug, PartialEq)]
pub enum SlotChange {
    Unchanged,
    Applied { evicted: Vec<WindowId> },
}

impl Workspace {
    /// Expected limits on an interactive edit leave the workspace unchanged.
    pub fn edit_slot(&mut self, slot: SlotId, edit: SlotEdit) -> Result<SlotChange, LayoutError> {
        let result = match edit {
            SlotEdit::Split(arrangement) => self.layout.split_slot(slot, arrangement).map(|_| Vec::new()),
            SlotEdit::Delete { only_empty: true } if self.layout.assignment(slot).is_some() => {
                return Ok(SlotChange::Unchanged);
            }
            SlotEdit::Delete { .. } => self.layout.remove_slot(slot),
        };
        match result {
            Ok(evicted) => Ok(SlotChange::Applied { evicted }),
            Err(LayoutError::CannotSplit | LayoutError::CannotRemoveLastSlot) => Ok(SlotChange::Unchanged),
            Err(error) => Err(error),
        }
    }

    pub fn focus_window(&mut self, window: WindowId) {
        self.layout.activate(window);
        self.focused_window = Some(window);
    }

    pub fn focus_direction(&mut self, direction: Direction, geometry: &LayoutGeometry) {
        if self.layout.focus_direction(direction, geometry) {
            self.focused_window = self.layout.focused_window();
        }
    }

    pub fn place_window(&mut self, window: WindowId, slot: SlotId) -> Result<Option<WindowId>, LayoutError> {
        let evicted = self.layout.place_window(window, slot)?;
        self.focused_window = Some(window);
        Ok(evicted)
    }

    fn detach(&mut self, window: WindowId) -> bool {
        let tiled = self.layout.remove_window(window);
        if self.focused_window == Some(window) {
            self.focused_window = self.layout.focused_window();
        }
        tiled
    }

    fn attach(&mut self, window: WindowId, tiled: bool, preferred: Option<SlotId>) -> Option<SlotId> {
        self.focused_window = Some(window);
        if !tiled {
            return None;
        }
        self.tile(window, preferred)
    }

    pub fn tile(&mut self, window: WindowId, preferred: Option<SlotId>) -> Option<SlotId> {
        let slot = preferred.unwrap_or_else(|| self.layout.focused_slot());
        if let Some(empty) = self.layout.assign_to_empty(window, Some(slot)) {
            return Some(empty);
        }
        if self.float_overflow {
            return None;
        }
        let focused = self.layout.focused_slot();
        self.layout.move_tab(window, focused, None).expect("focused slot exists");
        Some(focused)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::Arrangement;
    use SlotChange::{Applied, Unchanged};

    #[test]
    fn rejected_split_keeps_focus_and_allows_the_next_command() {
        let mut workspace = Workspace::default();
        let left = workspace.layout.focused_slot();
        let split = SlotEdit::Split(Arrangement::Columns);
        for _ in 0..4 {
            assert_eq!(workspace.edit_slot(left, split), Ok(Applied { evicted: vec![] }));
        }
        let right = *workspace.layout.tree().slots().last().unwrap();
        workspace.layout.focus_slot(right).unwrap();
        assert_eq!(workspace.edit_slot(left, split), Ok(Unchanged));
        assert_eq!(workspace.layout.focused_slot(), right);
        assert_eq!(workspace.edit_slot(right, split), Ok(Applied { evicted: vec![] }));
        assert_eq!(workspace.layout.tree().slots().len(), 6);
    }

    #[test]
    fn sending_a_tile_preserves_both_layouts_and_prefers_the_focused_empty_slot() {
        let mut source = Workspace::default();
        let mut destination = Workspace::default();
        let window = WindowId(10);
        let source_slot = source.layout.split_focused(Arrangement::Columns).unwrap();
        let target_slot = destination.layout.split_focused(Arrangement::Rows).unwrap();
        destination.layout.focus_slot(target_slot).unwrap();
        source.attach(window, true, Some(source_slot));

        let tiled = source.detach(window);
        assert_eq!(destination.attach(window, tiled, None), Some(target_slot));
        assert_eq!(source.focused_window, None);
        assert_eq!(source.layout.focused_slot(), source_slot);
        assert_eq!(source.layout.assignment(source_slot), None);
        assert_eq!(source.layout.tree().slots().len(), 2);
        assert_eq!(destination.layout.tree().slots().len(), 2);
        assert_eq!(destination.focused_window, Some(window));
    }

    #[test]
    fn optional_floating_overflow_preserves_all_tiles() {
        let mut workspace = Workspace { float_overflow: true, ..Workspace::default() };
        let first = workspace.layout.focused_slot();
        let second = workspace.layout.split_focused(Arrangement::Columns).unwrap();
        workspace.attach(WindowId(1), true, Some(first));
        assert_eq!(workspace.attach(WindowId(2), true, None), Some(second));
        assert_eq!(workspace.attach(WindowId(3), true, None), None);
        assert_eq!(workspace.layout.assignment(first), Some(WindowId(1)));
        assert_eq!(workspace.layout.assignment(second), Some(WindowId(2)));
        assert_eq!(workspace.focused_window, Some(WindowId(3)));
    }

    #[test]
    fn sending_a_floating_window_restores_tile_focus_and_keeps_the_window_floating() {
        let mut source = Workspace::default();
        let mut destination = Workspace::default();
        source.attach(WindowId(1), true, None);
        source.attach(WindowId(2), false, None);
        let tiled = source.detach(WindowId(2));
        assert_eq!(source.focused_window, Some(WindowId(1)));
        assert_eq!(destination.attach(WindowId(2), tiled, None), None);
        assert_eq!(destination.focused_window, Some(WindowId(2)));
        assert_eq!(destination.layout.focused_window(), None);
    }

    #[test]
    fn sending_to_a_full_workspace_restores_floating_geometry_unless_fullscreen() {
        for fullscreen in [false, true] {
            let mut workspaces = Workspaces::new(2, 0, true);
            for workspace in 0..2 {
                let client =
                    Client { mapped: false, workspace, floating_rect: Rect::new(20, 30, 200, 100), fullscreen };
                workspaces.manage(WindowId(workspace as u32), client, true, None);
            }
            assert!(workspaces.send(WindowId(0), 2).is_none());
            assert!(workspaces.send(WindowId(0), 0).is_none());
            let transfer = workspaces.send(WindowId(0), 1).unwrap();
            assert_eq!(transfer.source, 0);
            assert_eq!(transfer.restore_floating, !fullscreen);
            assert_eq!(workspaces.clients[&WindowId(0)].workspace, 1);
            assert_eq!(workspaces.active().focused_window, None);
            assert_eq!(workspaces.switch(1), Some(0));
            assert_eq!(workspaces.active().focused_window, Some(WindowId(0)));
            workspaces.unmanage(WindowId(0)).unwrap();
            assert_eq!(workspaces.active().focused_window, Some(WindowId(1)));
        }
    }

    #[test]
    fn safe_removal_rejects_occupied_and_last_slots() {
        let mut workspace = Workspace::default();
        let first = workspace.attach(WindowId(1), true, None).unwrap();
        let second = workspace.layout.split_focused(Arrangement::Columns).unwrap();
        let safe = SlotEdit::Delete { only_empty: true };
        let force = SlotEdit::Delete { only_empty: false };
        assert_eq!(workspace.edit_slot(first, safe), Ok(Unchanged));
        assert_eq!(workspace.layout.assignment(first), Some(WindowId(1)));
        assert_eq!(workspace.edit_slot(first, force), Ok(Applied { evicted: vec![WindowId(1)] }));
        assert_eq!(workspace.edit_slot(second, safe), Ok(Unchanged));
        let third = workspace.layout.split_focused(Arrangement::Rows).unwrap();
        assert_eq!(workspace.edit_slot(third, safe), Ok(Applied { evicted: vec![] }));
        assert_eq!(workspace.layout.tree().slots(), [second]);
    }

    #[test]
    fn overflow_uses_focused_slot_even_when_pointer_is_elsewhere() {
        let mut ws = Workspace::default();
        let left = ws.layout.focused_slot();
        let right = ws.layout.split_focused(Arrangement::Columns).unwrap();
        let [a, b, c, d] = [1, 2, 3, 4].map(WindowId);
        ws.attach(a, true, Some(left));
        ws.attach(b, true, Some(left));
        assert_eq!(ws.layout.focused_slot(), right);
        ws.attach(c, true, Some(left));
        ws.attach(d, false, Some(right));
        assert_eq!(ws.layout.tabs(left), &[a]);
        assert_eq!(ws.layout.tabs(right), &[b, c]);
        assert_eq!(ws.focused_window, Some(d));
        ws.detach(d);
        assert_eq!(ws.focused_window, Some(c));
        ws.detach(c);
        assert_eq!(ws.focused_window, Some(b));
        ws.detach(b);
        assert_eq!(ws.focused_window, None);
        assert_eq!(ws.layout.focused_slot(), right);
    }

    #[test]
    fn send_active_tab_reveals_sibling_and_joins_full_destination() {
        let mut state = Workspaces::new(2, 0, false);
        let [a, b, c] = [1, 2, 3].map(WindowId);
        for (id, workspace) in [(a, 0), (b, 0), (c, 1)] {
            state.manage(
                id,
                Client { workspace, floating_rect: Rect::new(0, 0, 100, 50), fullscreen: false, mapped: false },
                true,
                None,
            );
        }
        assert!(!state.send(b, 1).unwrap().restore_floating);
        assert_eq!(state.active().focused_window, Some(a));
        state.switch(1);
        let ws = state.active();
        assert_eq!(ws.focused_window, Some(b));
        assert_eq!(ws.layout.tabs(ws.layout.focused_slot()), &[c, b]);
        assert_eq!(ws.layout.inactive_tabs().collect::<Vec<_>>(), [c]);
    }
}
