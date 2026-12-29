//! Pointer gestures and their proposed edits. A drag never mutates the workspace.
use std::collections::HashSet;

use x11rb::protocol::xproto::ModMask;

use crate::config::{Config, Gesture};
use crate::geometry::Rect;
use crate::layout::{Arrangement, Divider, LayoutGeometry, SlotId, WindowId};
use crate::workspace::Workspaces;

const DIVIDER_HIT_RADIUS: u32 = 6;

#[derive(Default)]
pub struct Editor {
    pub pointer: (i32, i32),
    pub focus_baseline: Option<WindowId>,
    modifiers: HashSet<u8>,
    drag: Option<(u8, Drag)>,
}

enum Drag {
    Move { window: WindowId, start: (i32, i32), original: Rect },
    Resize { window: WindowId, original: Rect, left: bool, top: bool, minimum: u32 },
    Assign(WindowId),
    Tab(WindowId),
    Divider(Divider),
}

pub enum Edit {
    Floating(WindowId, Rect),
    Assign(WindowId, SlotId),
    Tab(WindowId, SlotId),
    ResizeDivider(Divider, i32),
}

impl Editor {
    pub fn active(&self) -> bool {
        !self.modifiers.is_empty()
    }

    /// Only the first press and last release change the pointer grab.
    pub fn press_modifier(&mut self, key: u8) -> bool {
        self.modifiers.insert(key) && self.modifiers.len() == 1
    }

    pub fn release_modifier(&mut self, key: u8) -> bool {
        self.modifiers.remove(&key) && !self.active()
    }

    pub fn dragging(&self) -> bool {
        self.drag.is_some()
    }

    pub fn resizing_window(&self) -> bool {
        matches!(self.drag, Some((_, Drag::Resize { .. })))
    }

    pub fn begin(
        &mut self,
        button: u8,
        modifiers: ModMask,
        config: &Config,
        geometry: &LayoutGeometry,
        state: &Workspaces,
        hovered: Option<WindowId>,
    ) {
        let matches =
            |gesture: Gesture| gesture.button == button && modifiers == config.editor_modifier | gesture.modifiers;
        let (x, y) = self.pointer;
        let drags = &config.drags;
        let drag = if matches(drags.resize_divider)
            && let Some(divider) = geometry.divider_at(x, y, DIVIDER_HIT_RADIUS)
        {
            Drag::Divider(divider.clone())
        } else {
            let Some(window) = hovered else { return };
            let client = &state.clients[&window];
            if client.fullscreen {
                return;
            }
            let original = client.floating_rect;
            if matches(drags.tab) {
                Drag::Tab(window)
            } else if state.active().layout.slot_for_window(window).is_some() {
                if !matches(drags.assign_tiled) {
                    return;
                }
                Drag::Assign(window)
            } else if matches(drags.move_floating) {
                Drag::Move { window, start: self.pointer, original }
            } else if matches(drags.resize_floating) {
                let center = original.center_times_two();
                Drag::Resize {
                    window,
                    original,
                    left: i64::from(x) * 2 < center.0,
                    top: i64::from(y) * 2 < center.1,
                    minimum: config.minimum_window_size,
                }
            } else {
                return;
            }
        };
        self.drag = Some((button, drag));
    }

    pub fn preview(&self, geometry: &LayoutGeometry) -> Option<Edit> {
        let (_, drag) = self.drag.as_ref()?;
        let (x, y) = self.pointer;
        Some(match *drag {
            Drag::Move { window, start, original } => Edit::Floating(window, moved_rect(original, start, x, y)),
            Drag::Resize { window, original, left, top, minimum } => {
                Edit::Floating(window, resized_rect(original, x, y, left, top, minimum))
            }
            Drag::Tab(window) => Edit::Tab(window, geometry.slot_at(x, y)?),
            Drag::Assign(window) => Edit::Assign(window, geometry.slot_at(x, y)?),
            Drag::Divider(ref divider) => {
                let coordinate = match divider.arrangement {
                    Arrangement::Columns => x,
                    Arrangement::Rows => y,
                };
                Edit::ResizeDivider(divider.clone(), coordinate)
            }
        })
    }

    /// Use the release coordinates even if the last motion event was coalesced.
    pub fn finish(&mut self, button: u8, geometry: &LayoutGeometry) -> Option<Edit> {
        if self.drag.as_ref()?.0 != button {
            return None;
        }
        let edit = self.preview(geometry);
        self.cancel();
        edit
    }

    pub fn cancel(&mut self) {
        self.drag = None;
    }

    pub fn cancel_window(&mut self, id: WindowId) {
        if matches!(self.drag, Some((_, Drag::Move { window, .. } | Drag::Resize { window, .. }
            | Drag::Assign(window) | Drag::Tab(window))) if window == id)
        {
            self.cancel();
        }
    }
}

fn moved_rect(original: Rect, start: (i32, i32), x: i32, y: i32) -> Rect {
    Rect::new(
        original.x.saturating_add(x.saturating_sub(start.0)),
        original.y.saturating_add(y.saturating_sub(start.1)),
        original.width,
        original.height,
    )
}

fn resized_rect(original: Rect, x: i32, y: i32, left: bool, top: bool, minimum: u32) -> Rect {
    let minimum = minimum.max(1);
    let resize_axis = |origin: i32, size: u32, pointer: i32, from_start: bool| {
        let origin = i64::from(origin);
        let far_edge = origin + i64::from(size);
        if from_start {
            let start = i64::from(pointer).min(far_edge - i64::from(minimum));
            (start, (far_edge - start) as u32)
        } else {
            (origin, (i64::from(pointer) - origin).max(i64::from(minimum)) as u32)
        }
    };
    let (new_x, width) = resize_axis(original.x, original.width, x, left);
    let (new_y, height) = resize_axis(original.y, original.height, y, top);
    Rect::new(
        new_x.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
        new_y.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
        width,
        height,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::Layout;

    #[test]
    fn floating_resize_uses_initial_quadrant_edges() {
        let original = Rect::new(100, 100, 200, 100);
        assert_eq!(resized_rect(original, 80, 90, true, true, 32), Rect::new(80, 90, 220, 110));
        assert_eq!(resized_rect(original, 350, 240, false, false, 32), Rect::new(100, 100, 250, 140));
    }

    #[test]
    fn floating_move_uses_pointer_delta() {
        assert_eq!(moved_rect(Rect::new(100, 200, 300, 400), (150, 250), 230, 220), Rect::new(180, 170, 300, 400));
    }

    #[test]
    fn only_the_last_modifier_release_ends_editing() {
        let mut editor = Editor::default();
        assert!(editor.press_modifier(1));
        assert!(!editor.press_modifier(2));
        assert!(!editor.release_modifier(1));
        assert!(editor.active());
        assert!(editor.release_modifier(2));
        assert!(!editor.active());
    }

    #[test]
    fn release_uses_the_final_slot_and_ignores_other_buttons() {
        let mut layout = Layout::new();
        let left = layout.focused_slot();
        let right = layout.split_slot(left, Arrangement::Columns).unwrap();
        let geometry = layout.geometry(Rect::new(0, 0, 100, 100));
        let mut editor = Editor { drag: Some((1, Drag::Assign(WindowId(7)))), ..Editor::default() };
        assert!(matches!(editor.preview(&geometry), Some(Edit::Assign(_, slot)) if slot == left));
        assert!(editor.finish(2, &geometry).is_none());
        editor.pointer = (80, 40);
        assert!(matches!(editor.finish(1, &geometry), Some(Edit::Assign(WindowId(7), slot)) if slot == right));
        assert!(!editor.dragging());
    }

    #[test]
    fn disappearing_client_cancels_only_its_own_drag() {
        let mut editor = Editor { drag: Some((1, Drag::Assign(WindowId(1)))), ..Editor::default() };
        editor.cancel_window(WindowId(2));
        assert!(editor.dragging());
        editor.cancel_window(WindowId(1));
        assert!(!editor.dragging());
    }
}
