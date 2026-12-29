//! Plan the editor outlines in tree order, then update only the X windows that changed.
use anyhow::Result;
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    ChangeWindowAttributesAux, ConfigureWindowAux, ConnectionExt, CreateWindowAux, EventMask, StackMode, Window,
    WindowClass,
};
use x11rb::{COPY_DEPTH_FROM_PARENT, COPY_FROM_PARENT};

use crate::config::Colors;
use crate::editor::{Edit, Editor};
use crate::geometry::Rect;
use crate::layout::{Arrangement, Layout, LayoutGeometry};
use crate::x11::{X11, changed_geometry};

const OVERLAY_LINE_WIDTH: u32 = 2;
const OVERLAY_HIGHLIGHT_WIDTH: u32 = 4;

#[derive(Clone, Copy)]
struct OverlayBar {
    rect: Rect,
    color: u32,
}

struct OverlayWindow {
    window: Window,
    bar: OverlayBar,
}

#[derive(Default)]
pub struct Overlay {
    windows: Vec<OverlayWindow>,
}

impl Overlay {
    pub fn contains(&self, window: Window) -> bool {
        self.windows.iter().any(|overlay| overlay.window == window)
    }

    pub fn raise(&self, x11: &X11) -> Result<()> {
        for overlay in &self.windows {
            x11.connection.configure_window(overlay.window, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE))?;
        }
        Ok(())
    }

    pub fn draw(
        &mut self,
        x11: &X11,
        colors: &Colors,
        layout: &Layout,
        geometry: &LayoutGeometry,
        editor: &Editor,
    ) -> Result<()> {
        let bars = overlay_bars(colors, layout, geometry, editor);
        while self.windows.len() > bars.len() {
            let overlay = self.windows.pop().unwrap();
            x11.connection.destroy_window(overlay.window)?;
        }
        for (index, bar) in bars.into_iter().enumerate() {
            if let Some(overlay) = self.windows.get_mut(index) {
                if overlay.bar.rect != bar.rect {
                    x11.connection
                        .configure_window(overlay.window, &changed_geometry(Some(overlay.bar.rect), bar.rect))?;
                }
                if overlay.bar.color != bar.color {
                    x11.connection.change_window_attributes(
                        overlay.window,
                        &ChangeWindowAttributesAux::new().background_pixel(bar.color),
                    )?;
                    x11.connection.clear_area(false, overlay.window, 0, 0, 0, 0)?;
                }
                overlay.bar = bar;
            } else {
                let window = Self::create_overlay_bar(x11, bar)?;
                self.windows.push(OverlayWindow { window, bar });
            }
        }
        Ok(())
    }

    pub fn clear(&mut self, x11: &X11) -> Result<()> {
        for overlay in self.windows.drain(..) {
            x11.connection.destroy_window(overlay.window)?;
        }
        Ok(())
    }

    fn create_overlay_bar(x11: &X11, bar: OverlayBar) -> Result<Window> {
        let window = x11.connection.generate_id()?;
        x11.connection.create_window(
            COPY_DEPTH_FROM_PARENT,
            window,
            x11.root,
            bar.rect.x.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16,
            bar.rect.y.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16,
            bar.rect.width.min(u32::from(u16::MAX)) as u16,
            bar.rect.height.min(u32::from(u16::MAX)) as u16,
            0,
            WindowClass::INPUT_OUTPUT,
            COPY_FROM_PARENT,
            &CreateWindowAux::new()
                .override_redirect(1)
                .save_under(1)
                .background_pixel(bar.color)
                .event_mask(EventMask::NO_EVENT),
        )?;
        x11.connection.map_window(window)?;
        Ok(window)
    }
}

fn overlay_bars(colors: &Colors, layout: &Layout, geometry: &LayoutGeometry, editor: &Editor) -> Vec<OverlayBar> {
    let preview = editor.preview(geometry);
    let draft;
    let geometry = if let Some(Edit::ResizeDivider(divider, coordinate)) = &preview {
        draft = layout.preview_resize(geometry.bounds, divider, *coordinate);
        &draft
    } else {
        geometry
    };
    let hovered = geometry.slot_at(editor.pointer.0, editor.pointer.1);
    let drop_target = match preview {
        Some(Edit::Assign(_, slot)) => Some((slot, colors.drop_target)),
        Some(Edit::Tab(_, slot)) => Some((slot, colors.tab_drop)),
        _ => None,
    };
    let mut bars = Vec::new();
    for (slot, rect) in geometry.slots() {
        let (color, width) = if let Some((_, color)) = drop_target.filter(|(target, _)| *target == slot) {
            (color, OVERLAY_HIGHLIGHT_WIDTH)
        } else if hovered == Some(slot) {
            (colors.hovered_leaf, OVERLAY_HIGHLIGHT_WIDTH)
        } else if layout.assignment(slot).is_some() {
            (colors.occupied_leaf, OVERLAY_LINE_WIDTH)
        } else {
            (colors.empty_leaf, OVERLAY_LINE_WIDTH)
        };
        append_outline(&mut bars, rect, width, color);
    }
    for divider in &geometry.dividers {
        let line = match divider.arrangement {
            Arrangement::Columns => Rect::new(divider.position - 1, divider.bounds.y, 3, divider.bounds.height),
            Arrangement::Rows => Rect::new(divider.bounds.x, divider.position - 1, divider.bounds.width, 3),
        };
        append_bar(&mut bars, line, colors.divider);
    }
    if let Some(Edit::Floating(_, rect)) = preview {
        append_outline(&mut bars, rect, OVERLAY_HIGHLIGHT_WIDTH, colors.drop_target);
    }
    bars
}

fn append_outline(bars: &mut Vec<OverlayBar>, rect: Rect, width: u32, color: u32) {
    let width = width.min(rect.width).min(rect.height);
    let right = rect.x.saturating_add(rect.width.saturating_sub(width) as i32);
    let bottom = rect.y.saturating_add(rect.height.saturating_sub(width) as i32);
    for rect in [
        Rect::new(rect.x, rect.y, rect.width, width),
        Rect::new(rect.x, bottom, rect.width, width),
        Rect::new(rect.x, rect.y, width, rect.height),
        Rect::new(right, rect.y, width, rect.height),
    ] {
        append_bar(bars, rect, color);
    }
}

fn append_bar(bars: &mut Vec<OverlayBar>, rect: Rect, color: u32) {
    if rect.width > 0 && rect.height > 0 {
        bars.push(OverlayBar { rect, color });
    }
}
