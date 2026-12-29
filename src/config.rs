use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use log::info;
use serde::Deserialize;
use x11rb::protocol::xproto::ModMask;
use xkbcommon::xkb;

use crate::commands::{Command, SlotEdit};
use crate::geometry::Direction;
use crate::layout::Arrangement;

const DEFAULT_CONFIG: &str = include_str!("../default-config.toml");

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Trigger {
    Key(u32),
    Button(u8),
}

pub struct Binding {
    pub trigger: Trigger,
    pub modifiers: ModMask,
    pub command: Command,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Gesture {
    pub button: u8,
    pub modifiers: ModMask,
}

pub struct Drags {
    pub move_floating: Gesture,
    pub resize_floating: Gesture,
    pub assign_tiled: Gesture,
    pub tab: Gesture,
    pub resize_divider: Gesture,
}

pub struct Colors {
    pub background: u32,
    pub border: u32,
    pub focused_border: u32,
    pub empty_leaf: u32,
    pub occupied_leaf: u32,
    pub hovered_leaf: u32,
    pub drop_target: u32,
    pub divider: u32,
    pub tab_text: u32,
    pub tab_drop: u32,
}

pub struct Config {
    pub workspaces: Vec<String>,
    pub gap: u32,
    pub tab_font: String,
    pub float_overflow: bool,
    pub border_width: u32,
    pub minimum_window_size: u32,
    pub floating_classes: HashSet<String>,
    pub colors: Colors,
    pub editor_modifier: ModMask,
    pub drags: Drags,
    pub startup: Vec<Vec<String>>,
    pub bindings: Vec<Binding>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    workspaces: Option<Vec<String>>,
    gap: u32,
    tab_font: Option<String>,
    #[serde(default)]
    float_overflow: bool,
    border_width: u32,
    minimum_window_size: u32,
    editor_modifier: String,
    floating_classes: Vec<String>,
    colors: RawColors,
    drag: RawDrags,
    startup: RawStartup,
    bindings: BTreeMap<String, RawAction>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawColors {
    background: String,
    border: String,
    focused_border: String,
    empty_leaf: String,
    occupied_leaf: String,
    hovered_leaf: String,
    drop_target: String,
    divider: String,
    tab_text: Option<String>,
    tab_drop: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawDrags {
    move_floating: String,
    resize_floating: String,
    assign_tiled: String,
    tab: Option<String>,
    resize_divider: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawStartup {
    once: Vec<Vec<String>>,
    always: Vec<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, untagged)]
enum RawAction {
    Builtin(String),
    Exec { exec: Vec<String> },
    Workspace { workspace: usize },
    SendToWorkspace { send_to_workspace: usize },
}

impl Config {
    fn load_embedded() -> Result<Config> {
        Config::parse(DEFAULT_CONFIG).context("embedded configuration is invalid")
    }

    pub fn load() -> Result<Config> {
        let Some(path) = resolve_config_path() else {
            info!("HOME and XDG_CONFIG_HOME are unset; using embedded configuration");
            return Config::load_embedded();
        };
        match fs::read_to_string(&path) {
            Ok(source) => {
                Config::parse(&source).with_context(|| format!("invalid configuration in {}", path.display()))
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {
                info!("configuration not found; using embedded configuration");
                Config::load_embedded()
            }
            Err(error) => Err(error).with_context(|| format!("failed to read {}", path.display())),
        }
    }

    fn parse(source: &str) -> Result<Config> {
        let raw: RawConfig = toml::from_str(source)?;
        let workspaces = raw.workspaces.unwrap_or_else(|| vec!["1".into()]);
        if workspaces.is_empty() || workspaces.iter().any(|name| name.trim().is_empty() || name.contains('\0')) {
            bail!("workspaces must contain at least one name and names cannot be blank or contain NUL");
        }
        if raw.minimum_window_size == 0 {
            bail!("minimum_window_size must be greater than zero");
        }
        let editor_modifier = parse_single_modifier(&raw.editor_modifier)?;
        if ![ModMask::M1, ModMask::M3, ModMask::M4, ModMask::M5].contains(&editor_modifier) {
            bail!("editor_modifier must be Mod1, Mod3, Mod4, or Mod5");
        }
        let tab_font = raw.tab_font.unwrap_or_else(|| "Sans 10".into());
        if tab_font.trim().is_empty() || tab_font.contains('\0') {
            bail!("invalid tab_font");
        }
        let colors = Colors {
            tab_text: parse_color("tab_text", raw.colors.tab_text.as_deref().unwrap_or("#f8f8f2"))?,
            tab_drop: parse_color("tab_drop", raw.colors.tab_drop.as_deref().unwrap_or("#ff79c6"))?,
            background: parse_color("background", &raw.colors.background)?,
            border: parse_color("border", &raw.colors.border)?,
            focused_border: parse_color("focused_border", &raw.colors.focused_border)?,
            empty_leaf: parse_color("empty_leaf", &raw.colors.empty_leaf)?,
            occupied_leaf: parse_color("occupied_leaf", &raw.colors.occupied_leaf)?,
            hovered_leaf: parse_color("hovered_leaf", &raw.colors.hovered_leaf)?,
            drop_target: parse_color("drop_target", &raw.colors.drop_target)?,
            divider: parse_color("divider", &raw.colors.divider)?,
        };
        let drags = Drags {
            tab: parse_gesture("tab", raw.drag.tab.as_deref().unwrap_or("Control+Button1"))?,
            move_floating: parse_gesture("move_floating", &raw.drag.move_floating)?,
            resize_floating: parse_gesture("resize_floating", &raw.drag.resize_floating)?,
            assign_tiled: parse_gesture("assign_tiled", &raw.drag.assign_tiled)?,
            resize_divider: parse_gesture("resize_divider", &raw.drag.resize_divider)?,
        };
        for (name, gesture) in [
            ("move_floating", drags.move_floating),
            ("resize_floating", drags.resize_floating),
            ("assign_tiled", drags.assign_tiled),
            ("tab", drags.tab),
            ("resize_divider", drags.resize_divider),
        ] {
            if gesture.modifiers.contains(editor_modifier) {
                bail!("drag.{name} must not repeat editor_modifier");
            }
        }
        if [drags.assign_tiled, drags.resize_divider, drags.move_floating, drags.resize_floating].contains(&drags.tab) {
            bail!("drag.tab conflicts with another gesture");
        }
        if drags.move_floating == drags.resize_floating {
            bail!("drag.move_floating and drag.resize_floating conflict");
        }
        validate_commands("startup.once", &raw.startup.once)?;
        validate_commands("startup.always", &raw.startup.always)?;
        // TODO: Distinguish between startup.once and startup.always when restart is implemented
        let startup = raw.startup.once.into_iter().chain(raw.startup.always).collect();
        let mut combinations = HashSet::new();
        let mut bindings = Vec::with_capacity(raw.bindings.len());
        for (combination, action) in raw.bindings {
            let (trigger, modifiers) =
                parse_binding(&combination).with_context(|| format!("invalid binding {combination:?}"))?;
            if !combinations.insert((trigger, modifiers)) {
                bail!("duplicate binding {combination:?}");
            }
            if let Trigger::Button(button) = trigger {
                if !modifiers.contains(editor_modifier) {
                    bail!("mouse binding {combination:?} must include editor_modifier");
                }
                if [drags.move_floating, drags.resize_floating, drags.assign_tiled, drags.resize_divider, drags.tab]
                    .iter()
                    .any(|gesture| gesture.button == button && editor_modifier | gesture.modifiers == modifiers)
                {
                    bail!("mouse binding {combination:?} conflicts with a drag gesture");
                }
            }
            bindings.push(Binding {
                trigger,
                modifiers,
                command: parse_action(action, workspaces.len())
                    .with_context(|| format!("invalid action for {combination:?}"))?,
            });
        }
        Ok(Config {
            workspaces,
            gap: raw.gap,
            tab_font,
            float_overflow: raw.float_overflow,
            border_width: raw.border_width,
            minimum_window_size: raw.minimum_window_size,
            floating_classes: raw.floating_classes.into_iter().collect(),
            colors,
            editor_modifier,
            drags,
            startup,
            bindings,
        })
    }
}

fn resolve_config_path() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .map(|directory| directory.join("parsleywm/config.toml"))
}

fn parse_action(action: RawAction, workspace_count: usize) -> Result<Command> {
    let index = |number: usize| {
        if !(1..=workspace_count).contains(&number) {
            bail!("workspace number must be between 1 and {workspace_count}");
        }
        Ok(number - 1)
    };
    match action {
        RawAction::Workspace { workspace } => Ok(Command::Workspace(index(workspace)?)),
        RawAction::SendToWorkspace { send_to_workspace } => Ok(Command::SendToWorkspace(index(send_to_workspace)?)),
        RawAction::Exec { exec } => {
            if exec.is_empty() {
                bail!("exec must contain an executable");
            }
            Ok(Command::Exec(exec))
        }
        RawAction::Builtin(name) => match name.as_str() {
            "focus-left" => Ok(Command::Focus(Direction::Left)),
            "focus-down" => Ok(Command::Focus(Direction::Down)),
            "focus-up" => Ok(Command::Focus(Direction::Up)),
            "focus-right" => Ok(Command::Focus(Direction::Right)),
            "next-tab" => Ok(Command::CycleTab { forward: true }),
            "previous-tab" => Ok(Command::CycleTab { forward: false }),
            "toggle-floating" => Ok(Command::ToggleFloating),
            "toggle-fullscreen" => Ok(Command::ToggleFullscreen),
            "kill" => Ok(Command::Kill),
            "split-columns" => Ok(Command::EditSlot(SlotEdit::Split(Arrangement::Columns))),
            "split-rows" => Ok(Command::EditSlot(SlotEdit::Split(Arrangement::Rows))),
            "delete-empty-leaf" => Ok(Command::EditSlot(SlotEdit::Delete { only_empty: true })),
            "delete-leaf" => Ok(Command::EditSlot(SlotEdit::Delete { only_empty: false })),
            "quit" => Ok(Command::Exit),
            _ => bail!("unknown action {name:?}"),
        },
    }
}

fn parse_binding(binding: &str) -> Result<(Trigger, ModMask)> {
    let mut parts = binding.split('+');
    let Some(key) = parts.next_back() else {
        bail!("binding cannot be empty");
    };
    let mut modifiers = ModMask::default();
    for name in parts {
        let modifier = parse_single_modifier(name)?;
        if modifiers.contains(modifier) {
            bail!("modifier {name:?} occurs more than once");
        }
        modifiers |= modifier;
    }
    Ok((parse_trigger(key)?, modifiers))
}

fn parse_color(name: &str, value: &str) -> Result<u32> {
    let Some(hex) = value.strip_prefix('#').filter(|hex| hex.len() == 6) else {
        bail!("colors.{name} must have the form #RRGGBB");
    };
    u32::from_str_radix(hex, 16).with_context(|| format!("colors.{name} is not a valid color"))
}

fn parse_gesture(name: &str, gesture: &str) -> Result<Gesture> {
    let (trigger, modifiers) = parse_binding(gesture).with_context(|| format!("invalid drag.{name}"))?;
    let Trigger::Button(button) = trigger else {
        bail!("drag.{name} must end with Button1 through Button32");
    };
    Ok(Gesture { button, modifiers })
}

fn parse_keysym(name: &str) -> Result<u32> {
    let mut keysym = xkb::keysym_from_name(name, xkb::KEYSYM_NO_FLAGS);
    if keysym == xkb::Keysym::NoSymbol {
        keysym = xkb::keysym_from_name(name, xkb::KEYSYM_CASE_INSENSITIVE);
    }
    if keysym == xkb::Keysym::NoSymbol {
        bail!("unknown X11 keysym name {name:?}");
    }
    Ok(keysym.raw())
}

fn parse_trigger(name: &str) -> Result<Trigger> {
    let lowercase = name.to_ascii_lowercase();
    if let Some(number) = lowercase.strip_prefix("button") {
        let button = number.parse().context("invalid mouse button")?;
        if !(1..=32).contains(&button) {
            bail!("mouse button must be between Button1 and Button32");
        }
        Ok(Trigger::Button(button))
    } else {
        Ok(Trigger::Key(parse_keysym(name)?))
    }
}

fn parse_single_modifier(name: &str) -> Result<ModMask> {
    match name.to_ascii_lowercase().as_str() {
        "shift" => Ok(ModMask::SHIFT),
        "control" => Ok(ModMask::CONTROL),
        "mod1" => Ok(ModMask::M1),
        "mod3" => Ok(ModMask::M3),
        "mod4" => Ok(ModMask::M4),
        "mod5" => Ok(ModMask::M5),
        _ => bail!("unsupported modifier {name:?}"),
    }
}

fn validate_commands(name: &str, commands: &[Vec<String>]) -> Result<()> {
    if let Some(index) = commands.iter().position(Vec::is_empty) {
        bail!("{name}[{index}] must contain an executable");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binding_is_parsed() {
        assert_eq!(parse_binding("Shift+Mod4+Button8").unwrap(), (Trigger::Button(8), ModMask::SHIFT | ModMask::M4));
    }

    #[test]
    fn conflicting_floating_drags_are_rejected() {
        let source = DEFAULT_CONFIG.replace("resize_floating = \"Button3\"", "resize_floating = \"Button1\"");
        assert!(Config::parse(&source).is_err());
    }

    #[test]
    fn embedded_configuration_is_valid() {
        Config::parse(DEFAULT_CONFIG).unwrap();
    }

    #[test]
    fn workspace_bindings_use_one_based_positions() {
        let config = Config::parse(DEFAULT_CONFIG).unwrap();
        for index in 0..config.workspaces.len() {
            let key = Trigger::Key(parse_keysym(&(index + 1).to_string()).unwrap());
            assert!(config.bindings.iter().any(|binding| {
                binding.trigger == key
                    && binding.modifiers == ModMask::M4
                    && matches!(binding.command, Command::Workspace(target) if target == index)
            }));
            assert!(config.bindings.iter().any(|binding| {
                binding.trigger == key
                    && binding.modifiers == ModMask::M4 | ModMask::SHIFT
                    && matches!(binding.command, Command::SendToWorkspace(target) if target == index)
            }));
        }
    }

    #[test]
    fn workspace_list_and_binding_targets_are_validated() {
        let base = DEFAULT_CONFIG
            .lines()
            .take_while(|line| *line != "[bindings]")
            .filter(|line| !line.starts_with("workspaces ="))
            .collect::<Vec<_>>()
            .join("\n");
        let source = format!("{base}\n[bindings]\n");
        assert_eq!(Config::parse(&source).unwrap().workspaces, ["1"]);
        for names in ["[]", r#"[" "]"#, r#"["a\u0000b"]"#] {
            assert!(Config::parse(&format!("workspaces = {names}\n{source}")).is_err());
        }
        let source = format!("workspaces = [\"code\", \"web\"]\n{source}");
        assert_eq!(Config::parse(&source).unwrap().workspaces, ["code", "web"]);
        for binding in ["workspace = 0", "send_to_workspace = 3"] {
            assert!(Config::parse(&format!("{source}\"Mod4+1\" = {{ {binding} }}")).is_err());
        }
    }

    #[test]
    fn embedded_configuration_binds_fullscreen_toggle() {
        let config = Config::parse(DEFAULT_CONFIG).unwrap();
        assert!(config.bindings.iter().any(|binding| matches!(binding.command, Command::ToggleFullscreen)));
    }

    #[test]
    fn floating_classes_are_parsed() {
        let source = DEFAULT_CONFIG.replace("floating_classes = []", "floating_classes = [\"fc1\", \"fc2\"]");
        assert_eq!(
            Config::parse(&source).unwrap().floating_classes,
            HashSet::from(["fc1".to_owned(), "fc2".to_owned()])
        );
    }

    #[test]
    fn gesture_is_parsed() {
        assert_eq!(
            parse_gesture("resize_floating", "Control+Button3").unwrap(),
            Gesture { button: 3, modifiers: ModMask::CONTROL }
        );
    }

    #[test]
    fn modifier_order_is_canonicalized() {
        assert_eq!(parse_binding("Control+Mod4+l").unwrap(), parse_binding("Mod4+Control+l").unwrap());
    }

    #[test]
    fn unknown_fields_are_rejected() {
        let source = DEFAULT_CONFIG.replace("always = []", "always = []\nwhatever = \"test\"");
        assert!(Config::parse(&source).is_err());

        let source = DEFAULT_CONFIG.replace("{ exec = [\"xterm\"] }", "{ exec = [\"xterm\"], whatever = true }");
        assert!(Config::parse(&source).is_err());
    }

    #[test]
    fn tab_gesture_defaults_and_conflicts() {
        let old = DEFAULT_CONFIG
            .lines()
            .filter(|s| !s.starts_with("tab") && !s.starts_with("float_overflow") && !s.contains("Page_"))
            .collect::<Vec<_>>()
            .join("\n");
        let config = Config::parse(&old).unwrap();
        assert_eq!(config.drags.tab, Gesture { button: 1, modifiers: ModMask::CONTROL });
        assert!(!config.float_overflow);
        for conflict in ["Button1", "Shift+Button1", "Mod4+Button1"] {
            assert!(Config::parse(&DEFAULT_CONFIG.replace("Control+Button1", conflict)).is_err());
        }
    }
}
