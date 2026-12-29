//! One override-redirect bar per visible multi-window slot. X keeps the painted
//! background pixmap so uncovering a bar doesn't require another text layout.
use std::collections::HashMap;

use anyhow::Result;
use pangocairo::{cairo, functions, pango};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    AtomEnum, ChangeWindowAttributesAux, ConnectionExt, CreateGCAux, CreateWindowAux, EventMask, ImageFormat,
    StackMode, Window, WindowClass,
};
use x11rb::{COPY_DEPTH_FROM_PARENT, COPY_FROM_PARENT};

use crate::config::Config;
use crate::geometry::Rect;
use crate::layout::{Layout, SlotId, WindowId};
use crate::x11::{X11, changed_geometry};

struct Bar {
    window: Window,
    rect: Rect,
}

pub struct TabBars {
    bars: HashMap<SlotId, Bar>,
    titles: HashMap<WindowId, String>,
    font: pango::FontDescription,
    height: u32,
}

impl TabBars {
    pub fn new(font: &str) -> Result<Self> {
        let font = pango::FontDescription::from_string(font);
        let surface = cairo::ImageSurface::create(cairo::Format::Rgb24, 1, 1)?;
        let layout = functions::create_layout(&cairo::Context::new(&surface)?);
        layout.set_font_description(Some(&font));
        layout.set_text("Ag");
        let height = (layout.pixel_size().1 + 10).clamp(16, 256) as u32;
        Ok(Self { bars: HashMap::new(), titles: HashMap::new(), font, height })
    }

    pub fn contains_slot(&self, slot: SlotId) -> bool {
        self.bars.contains_key(&slot)
    }

    pub fn contains(&self, window: Window) -> bool {
        self.bars.values().any(|bar| bar.window == window)
    }

    pub fn hit(&self, layout: &Layout, x: i32, y: i32) -> Option<(SlotId, usize)> {
        let (&slot, bar) = self.bars.iter().find(|(_, bar)| bar.rect.contains(x, y))?;
        // Invert the rounded label boundaries used by paint, including a partial last pixel.
        let count = layout.tabs(slot).len();
        let offset = x.abs_diff(bar.rect.x) as usize;
        (count > 0).then(|| (slot, ((offset + 1) * count - 1) / bar.rect.width as usize))
    }

    pub fn forget_title(&mut self, window: WindowId) {
        self.titles.remove(&window);
    }

    pub fn prune(&mut self, x11: &X11, layout: &Layout, fullscreen: impl Fn(WindowId) -> bool) -> Result<()> {
        let mut stale = Vec::new();
        for &slot in self.bars.keys() {
            if layout.tabs(slot).len() < 2 || layout.assignment(slot).is_some_and(&fullscreen) {
                stale.push(slot);
            }
        }
        for slot in stale {
            x11.connection.destroy_window(self.bars.remove(&slot).unwrap().window)?;
        }
        Ok(())
    }

    /// Reserve the strip above the client, keeping it below floating windows.
    pub fn arrange(
        &mut self,
        x11: &X11,
        config: &Config,
        layout: &Layout,
        slot: SlotId,
        area: &mut Rect,
    ) -> Result<()> {
        if layout.tabs(slot).len() < 2 {
            return Ok(());
        }
        let height = self.height.min(area.height.saturating_sub(1));
        let rect = Rect::new(area.x, area.y, area.width.max(1), height.max(1));
        area.y += height as i32;
        area.height -= height;
        let conn = &x11.connection;
        if let Some(bar) = self.bars.get_mut(&slot) {
            conn.configure_window(bar.window, &changed_geometry(Some(bar.rect), rect).stack_mode(StackMode::BELOW))?;
            bar.rect = rect;
        } else {
            let window = conn.generate_id()?;
            conn.create_window(
                COPY_DEPTH_FROM_PARENT,
                window,
                x11.root,
                rect.x as i16,
                rect.y as i16,
                rect.width as u16,
                rect.height as u16,
                0,
                WindowClass::INPUT_OUTPUT,
                COPY_FROM_PARENT,
                &CreateWindowAux::new()
                    .override_redirect(1)
                    .event_mask(EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE),
            )?;
            conn.configure_window(window, &changed_geometry(None, rect).stack_mode(StackMode::BELOW))?;
            self.bars.insert(slot, Bar { window, rect });
        }
        self.paint(x11, config, layout, slot)?;
        conn.map_window(self.bars[&slot].window)?;
        Ok(())
    }

    pub fn paint(&mut self, x11: &X11, config: &Config, layout: &Layout, slot: SlotId) -> Result<()> {
        let Some(bar) = self.bars.get(&slot) else { return Ok(()) };
        let tabs = layout.tabs(slot);
        let width = bar.rect.width as usize;
        let height = bar.rect.height as usize;
        let mut surface = cairo::ImageSurface::create(cairo::Format::Rgb24, width as i32, height as i32)?;
        let ctx = cairo::Context::new(&surface)?;
        let label = functions::create_layout(&ctx);
        label.set_font_description(Some(&self.font));
        label.set_single_paragraph_mode(true);
        label.set_ellipsize(pango::EllipsizeMode::End);
        label.set_alignment(pango::Alignment::Center);
        let colors = &config.colors;
        for (i, &window) in tabs.iter().enumerate() {
            let left = i * width / tabs.len();
            let span = (i + 1) * width / tabs.len() - left;
            let active = layout.assignment(slot) == Some(window);
            let bg = if active { colors.focused_border } else { colors.border };
            set_color(&ctx, bg);
            ctx.rectangle(left as f64, 0., span as f64, height as f64);
            ctx.fill()?;
            if i > 0 && span > 1 {
                set_color(&ctx, colors.background);
                ctx.rectangle(left as f64, 0., 1., height as f64);
                ctx.fill()?;
            }
            if span < 12 {
                continue;
            }
            let title = self.titles.entry(window).or_insert_with(|| read_title(x11, window));
            label.set_text(title);
            label.set_width((span as i32 - 10) * pango::SCALE);
            set_color(&ctx, if active { colors.background } else { colors.tab_text });
            ctx.save()?;
            ctx.rectangle(left as f64, 0., span as f64, height as f64);
            ctx.clip();
            ctx.move_to((left + 5) as f64, ((height as i32 - label.pixel_size().1) / 2) as f64);
            functions::show_layout(&ctx, &label);
            ctx.restore()?;
        }
        drop(ctx);
        let conn = &x11.connection;
        let pixmap = conn.generate_id()?;
        let gc = conn.generate_id()?;
        let depth = x11.screen().root_depth;
        conn.create_pixmap(depth, pixmap, bar.window, width as u16, height as u16)?;
        conn.create_gc(gc, pixmap, &CreateGCAux::new())?;
        let pixels = surface.data()?;
        let stride = width * 4;
        // Bound requests even on wide displays without BIG-REQUESTS.
        let rows = (240_000 / stride).max(1);
        for (i, chunk) in pixels.chunks(rows * stride).enumerate() {
            conn.put_image(
                ImageFormat::Z_PIXMAP,
                pixmap,
                gc,
                width as u16,
                (chunk.len() / stride) as u16,
                0,
                (i * rows) as i16,
                0,
                depth,
                chunk,
            )?;
        }
        conn.change_window_attributes(bar.window, &ChangeWindowAttributesAux::new().background_pixmap(pixmap))?;
        conn.clear_area(false, bar.window, 0, 0, 0, 0)?;
        conn.free_gc(gc)?;
        conn.free_pixmap(pixmap)?;
        Ok(())
    }
}

fn set_color(ctx: &cairo::Context, rgb: u32) {
    let channel = |shift: u32| f64::from((rgb >> shift) & 255) / 255.;
    ctx.set_source_rgb(channel(16), channel(8), channel(0));
}

fn read_title(x11: &X11, window: WindowId) -> String {
    for atom in [x11.atoms.net_wm_name, AtomEnum::WM_NAME.into()] {
        if let Ok(cookie) = x11.connection.get_property(false, window.0, atom, AtomEnum::ANY, 0, 1024)
            && let Ok(reply) = cookie.reply()
            && let Some(bytes) = reply.value.split(|&byte| byte == 0).next()
            && !bytes.is_empty()
        {
            return String::from_utf8_lossy(bytes).into_owned();
        }
    }
    format!("0x{:x}", window.0)
}
