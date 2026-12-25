use crate::geometry::Rect;
use anyhow::{Context, Result, bail};
use x11rb::CURRENT_TIME;
use x11rb::connection::Connection;
use x11rb::protocol::xinput::{self, ConnectionExt as _, Device, XIEventMask};
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ChangeWindowAttributesAux, ClientMessageEvent, ConfigureWindowAux, ConnectionExt, Cursor,
    EventMask, GrabMode, GrabStatus, ModMask, Screen, Window,
};
use x11rb::rust_connection::RustConnection;

const XC_LEFT_PTR: u16 = 68;

pub struct Atoms {
    pub net_active_window: Atom,
    pub net_supporting_wm_check: Atom,
    pub net_supported: Atom,
    pub net_number_of_desktops: Atom,
    pub net_desktop_names: Atom,
    pub net_current_desktop: Atom,
    pub net_desktop_viewport: Atom,
    pub net_client_list: Atom,
    pub net_wm_desktop: Atom,
    pub net_workarea: Atom,
    pub net_wm_strut: Atom,
    pub net_wm_strut_partial: Atom,
    pub net_wm_state: Atom,
    pub net_wm_state_fullscreen: Atom,
    pub net_wm_name: Atom,
    pub net_wm_window_type: Atom,
    pub net_wm_window_type_dialog: Atom,
    pub net_wm_window_type_normal: Atom,
    pub net_wm_window_type_dock: Atom,
    pub wm_delete_window: Atom,
    pub wm_protocols: Atom,
    pub wm_state: Atom,
    pub utf8_string: Atom,
}

impl Atoms {
    fn new(connection: &RustConnection) -> Result<Atoms> {
        fn intern(connection: &RustConnection, name: &[u8]) -> Result<Atom> {
            Ok(connection.intern_atom(false, name)?.reply()?.atom)
        }
        Ok(Atoms {
            net_active_window: intern(connection, b"_NET_ACTIVE_WINDOW")?,
            net_supporting_wm_check: intern(connection, b"_NET_SUPPORTING_WM_CHECK")?,
            net_supported: intern(connection, b"_NET_SUPPORTED")?,
            net_number_of_desktops: intern(connection, b"_NET_NUMBER_OF_DESKTOPS")?,
            net_desktop_names: intern(connection, b"_NET_DESKTOP_NAMES")?,
            net_current_desktop: intern(connection, b"_NET_CURRENT_DESKTOP")?,
            net_desktop_viewport: intern(connection, b"_NET_DESKTOP_VIEWPORT")?,
            net_client_list: intern(connection, b"_NET_CLIENT_LIST")?,
            net_wm_desktop: intern(connection, b"_NET_WM_DESKTOP")?,
            net_workarea: intern(connection, b"_NET_WORKAREA")?,
            net_wm_strut: intern(connection, b"_NET_WM_STRUT")?,
            net_wm_strut_partial: intern(connection, b"_NET_WM_STRUT_PARTIAL")?,
            net_wm_state: intern(connection, b"_NET_WM_STATE")?,
            net_wm_state_fullscreen: intern(connection, b"_NET_WM_STATE_FULLSCREEN")?,
            net_wm_name: intern(connection, b"_NET_WM_NAME")?,
            net_wm_window_type: intern(connection, b"_NET_WM_WINDOW_TYPE")?,
            net_wm_window_type_dialog: intern(connection, b"_NET_WM_WINDOW_TYPE_DIALOG")?,
            net_wm_window_type_normal: intern(connection, b"_NET_WM_WINDOW_TYPE_NORMAL")?,
            net_wm_window_type_dock: intern(connection, b"_NET_WM_WINDOW_TYPE_DOCK")?,
            wm_delete_window: intern(connection, b"WM_DELETE_WINDOW")?,
            wm_protocols: intern(connection, b"WM_PROTOCOLS")?,
            wm_state: intern(connection, b"WM_STATE")?,
            utf8_string: intern(connection, b"UTF8_STRING")?,
        })
    }
}

pub struct X11 {
    pub connection: RustConnection,
    pub screen_number: usize,
    pub root: Window,
    pub atoms: Atoms,
    pointer_cursor: Cursor,
}

impl X11 {
    pub fn connect() -> Result<X11> {
        let (connection, screen_number) = x11rb::connect(None).context("could not connect to the X server")?;
        let root = connection.setup().roots[screen_number].root;
        let atoms = Atoms::new(&connection)?;
        let cursor_font = connection.generate_id()?;
        connection.open_font(cursor_font, b"cursor")?.check()?;
        let pointer_cursor = connection.generate_id()?;
        connection
            .create_glyph_cursor(
                pointer_cursor,
                cursor_font,
                cursor_font,
                XC_LEFT_PTR,
                XC_LEFT_PTR + 1,
                0,
                0,
                0,
                u16::MAX,
                u16::MAX,
                u16::MAX,
            )?
            .check()?;
        connection.close_font(cursor_font)?.check()?;
        Ok(X11 { connection, screen_number, root, atoms, pointer_cursor })
    }

    // Observe input even over client-owned child windows, without grabbing or replaying clicks.
    pub fn observe_pointer(&self) -> Result<()> {
        self.connection.xinput_xi_query_version(2, 1)?.reply()?;
        let events = xinput::EventMask {
            deviceid: Device::ALL_MASTER.into(),
            mask: vec![XIEventMask::RAW_MOTION | XIEventMask::RAW_BUTTON_PRESS],
        };
        self.connection.xinput_xi_select_events(self.root, &[events])?.check()?;
        Ok(())
    }

    pub fn claim_root(&self, background_color: u32) -> Result<()> {
        let mask = EventMask::SUBSTRUCTURE_REDIRECT
            | EventMask::SUBSTRUCTURE_NOTIFY
            | EventMask::STRUCTURE_NOTIFY
            | EventMask::KEY_PRESS;
        if let Err(error) = self
            .connection
            .change_window_attributes(
                self.root,
                &ChangeWindowAttributesAux::new()
                    .event_mask(mask)
                    .background_pixel(background_color)
                    .cursor(self.pointer_cursor),
            )?
            .check()
        {
            bail!("could not claim the root window (is another window manager running?): {error}");
        }
        self.connection.clear_area(false, self.root, 0, 0, 0, 0)?;
        self.connection.flush()?;
        Ok(())
    }

    #[must_use]
    pub fn screen(&self) -> &Screen {
        &self.connection.setup().roots[self.screen_number]
    }

    pub fn keycode_for_keysym(&self, keysym: u32) -> Result<Option<u8>> {
        let setup = self.connection.setup();
        let count = setup.max_keycode - setup.min_keycode + 1;
        let reply = self
            .connection
            .get_keyboard_mapping(setup.min_keycode, count)?
            .reply()
            .context("failed to read the X keyboard map")?;
        let per_code = usize::from(reply.keysyms_per_keycode);
        Ok(reply
            .keysyms
            .chunks(per_code)
            .position(|symbols| symbols.contains(&keysym))
            .and_then(|index| u8::try_from(index).ok())
            .and_then(|index| setup.min_keycode.checked_add(index)))
    }

    pub fn grab_key(&self, keycode: u8, modifiers: ModMask) -> Result<()> {
        // Lock and Mod2 are ignored while matching, so grab all four common
        // Caps Lock / Num Lock combinations.
        for extra in [ModMask::default(), ModMask::LOCK, ModMask::M2, ModMask::LOCK | ModMask::M2] {
            self.connection
                .grab_key(false, self.root, modifiers | extra, keycode, GrabMode::ASYNC, GrabMode::ASYNC)?
                .check()?;
        }
        Ok(())
    }

    pub fn grab_modifier_key(&self, keycode: u8) -> Result<()> {
        self.connection.grab_key(false, self.root, ModMask::ANY, keycode, GrabMode::ASYNC, GrabMode::ASYNC)?.check()?;
        Ok(())
    }

    pub fn keycodes_for_modifier(&self, modifier: ModMask) -> Result<Vec<u8>> {
        let modifier = u16::from(modifier);
        let index = modifier.trailing_zeros() as usize;
        if modifier.count_ones() != 1 || index >= 8 {
            bail!("editor modifier must be one X11 modifier");
        }
        let reply = self.connection.get_modifier_mapping()?.reply()?;
        let width = usize::from(reply.keycodes_per_modifier());
        Ok(reply.keycodes[index * width..(index + 1) * width].iter().copied().filter(|keycode| *keycode != 0).collect())
    }

    pub fn grab_pointer(&self) -> Result<bool> {
        let status = self
            .connection
            .grab_pointer(
                false,
                self.root,
                EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE | EventMask::POINTER_MOTION,
                GrabMode::ASYNC,
                GrabMode::ASYNC,
                x11rb::NONE,
                self.pointer_cursor,
                x11rb::CURRENT_TIME,
            )?
            .reply()?
            .status;
        Ok(status == GrabStatus::SUCCESS)
    }

    pub fn ungrab_pointer(&self) -> Result<()> {
        self.connection.ungrab_pointer(x11rb::CURRENT_TIME)?;
        Ok(())
    }

    /// Politely asks a client to close, falling back to terminating clients
    /// that do not implement the ICCCM WM_DELETE_WINDOW protocol.
    pub fn kill(&self, window: Window) -> Result<()> {
        let protocols = self
            .connection
            .get_property(false, window, self.atoms.wm_protocols, AtomEnum::ATOM, 0, u32::MAX)?
            .reply()?;
        let supports_delete =
            protocols.value32().is_some_and(|mut atoms| atoms.any(|atom| atom == self.atoms.wm_delete_window));
        if supports_delete {
            let event = ClientMessageEvent::new(
                32,
                window,
                self.atoms.wm_protocols,
                [self.atoms.wm_delete_window, CURRENT_TIME, 0, 0, 0],
            );
            self.connection.send_event(false, window, EventMask::NO_EVENT, event)?.check()?;
        } else {
            self.connection.kill_client(window)?.check()?;
        }
        Ok(())
    }
}

pub fn changed_geometry(previous: Option<Rect>, rect: Rect) -> ConfigureWindowAux {
    let mut configuration = ConfigureWindowAux::new();
    if previous.is_none_or(|previous| previous.x != rect.x) {
        configuration = configuration.x(rect.x);
    }
    if previous.is_none_or(|previous| previous.y != rect.y) {
        configuration = configuration.y(rect.y);
    }
    if previous.is_none_or(|previous| previous.width != rect.width) {
        configuration = configuration.width(rect.width.max(1));
    }
    if previous.is_none_or(|previous| previous.height != rect.height) {
        configuration = configuration.height(rect.height.max(1));
    }
    configuration
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn floating_configuration_only_includes_changed_geometry() {
        let original = Rect::new(100, 100, 200, 100);
        let configuration = changed_geometry(Some(original), Rect::new(100, 100, 250, 140));
        assert_eq!(configuration.x, None);
        assert_eq!(configuration.y, None);
        assert_eq!(configuration.width, Some(250));
        assert_eq!(configuration.height, Some(140));
    }
}
