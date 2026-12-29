use crate::geometry::Direction;
use crate::layout::Arrangement;

#[derive(Clone, Debug)]
pub enum Command {
    Exec(Vec<String>),
    Workspace(usize),
    SendToWorkspace(usize),
    Focus(Direction),
    CycleTab { forward: bool },
    ToggleFloating,
    ToggleFullscreen,
    Kill,
    EditSlot(SlotEdit),
    Exit,
}

#[derive(Clone, Copy, Debug)]
pub enum SlotEdit {
    Split(Arrangement),
    Delete { only_empty: bool },
}
