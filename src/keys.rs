//! Customizable keyboard shortcuts, parsed and formatted cleanly across platforms.

use std::collections::BTreeMap;

use eframe::egui::{self, Key};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    PlayPause,
    Prev,
    Next,
    VolUp,
    VolDown,
    Mute,
    SeekBack,
    SeekFwd,
    FocusSearch,
    FilterList,
    CommandPalette,
    Undo,
    ToggleMini,
    ToggleLyrics,
    ToggleVideo,
    ToggleQueue,
    OpenHome,
    OpenLibrary,
    OpenSettings,
    OpenShortcuts,
    OpenEq,
    Shuffle,
    Repeat,
    SelectAll,
}

impl Action {
    pub const ALL: [Action; 24] = [
        Self::PlayPause,
        Self::Prev,
        Self::Next,
        Self::VolUp,
        Self::VolDown,
        Self::Mute,
        Self::SeekBack,
        Self::SeekFwd,
        Self::FocusSearch,
        Self::FilterList,
        Self::CommandPalette,
        Self::Undo,
        Self::ToggleMini,
        Self::ToggleLyrics,
        Self::ToggleVideo,
        Self::ToggleQueue,
        Self::OpenHome,
        Self::OpenLibrary,
        Self::OpenSettings,
        Self::OpenShortcuts,
        Self::OpenEq,
        Self::Shuffle,
        Self::Repeat,
        Self::SelectAll,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::PlayPause => "play_pause",
            Self::Prev => "prev",
            Self::Next => "next",
            Self::VolUp => "vol_up",
            Self::VolDown => "vol_down",
            Self::Mute => "mute",
            Self::SeekBack => "seek_back",
            Self::SeekFwd => "seek_fwd",
            Self::FocusSearch => "focus_search",
            Self::FilterList => "filter_list",
            Self::CommandPalette => "command_palette",
            Self::Undo => "undo",
            Self::ToggleMini => "toggle_mini",
            Self::ToggleLyrics => "toggle_lyrics",
            Self::ToggleVideo => "toggle_video",
            Self::ToggleQueue => "toggle_queue",
            Self::OpenHome => "open_home",
            Self::OpenLibrary => "open_library",
            Self::OpenSettings => "open_settings",
            Self::OpenShortcuts => "open_shortcuts",
            Self::OpenEq => "open_eq",
            Self::Shuffle => "shuffle",
            Self::Repeat => "repeat",
            Self::SelectAll => "select_all",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::PlayPause => "Tocar / pausar",
            Self::Prev => "Faixa anterior",
            Self::Next => "Próxima faixa",
            Self::VolUp => "Aumentar volume",
            Self::VolDown => "Diminuir volume",
            Self::Mute => "Silenciar",
            Self::SeekBack => "Voltar 10 s",
            Self::SeekFwd => "Avançar 10 s",
            Self::FocusSearch => "Buscar",
            Self::FilterList => "Filtrar lista",
            Self::CommandPalette => "Paleta de comandos",
            Self::Undo => "Desfazer",
            Self::ToggleMini => "Modo compacto",
            Self::ToggleLyrics => "Letra",
            Self::ToggleVideo => "Vídeo",
            Self::ToggleQueue => "Fila",
            Self::OpenHome => "Início",
            Self::OpenLibrary => "Biblioteca",
            Self::OpenSettings => "Ajustes",
            Self::OpenShortcuts => "Atalhos",
            Self::OpenEq => "Equalizador",
            Self::Shuffle => "Aleatório",
            Self::Repeat => "Repetir",
            Self::SelectAll => "Selecionar tudo",
        }
    }

    pub fn default_str(self) -> &'static str {
        match self {
            Self::PlayPause => "Space",
            Self::Prev => "P",
            Self::Next => "N",
            Self::VolUp => "ArrowUp",
            Self::VolDown => "ArrowDown",
            Self::Mute => "M",
            Self::SeekBack => "ArrowLeft",
            Self::SeekFwd => "ArrowRight",
            Self::FocusSearch => "Ctrl+F",
            Self::FilterList => "Ctrl+Shift+F",
            Self::CommandPalette => "Ctrl+K",
            Self::Undo => "Ctrl+Z",
            Self::ToggleMini => "Ctrl+M",
            Self::ToggleLyrics => "L",
            Self::ToggleVideo => "V",
            Self::ToggleQueue => "Q",
            Self::OpenHome => "Ctrl+1",
            Self::OpenLibrary => "Ctrl+2",
            Self::OpenSettings => "Ctrl+,",
            Self::OpenShortcuts => "H",
            Self::OpenEq => "Ctrl+E",
            Self::Shuffle => "S",
            Self::Repeat => "R",
            Self::SelectAll => "Ctrl+A",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Binding {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub key: Key,
}

impl Binding {
    pub fn parse(spec: &str) -> Option<Self> {
        let mut ctrl = false;
        let mut shift = false;
        let mut alt = false;
        let mut key = None;
        for part in spec.split('+').map(str::trim).filter(|s| !s.is_empty()) {
            match part.to_ascii_lowercase().as_str() {
                "ctrl" | "cmd" | "command" => ctrl = true,
                "shift" => shift = true,
                "alt" => alt = true,
                k => key = parse_key(k),
            }
        }
        Some(Self { ctrl, shift, alt, key: key? })
    }

    pub fn format(self) -> String {
        let mut parts: Vec<&str> = Vec::new();
        if self.ctrl {
            parts.push(if cfg!(target_os = "macos") { "Cmd" } else { "Ctrl" });
        }
        if self.shift {
            parts.push("Shift");
        }
        if self.alt {
            parts.push("Alt");
        }
        parts.push(format_key(self.key));
        parts.join("+")
    }

    pub fn serialize(self) -> String {
        let mut parts: Vec<&str> = Vec::new();
        if self.ctrl {
            parts.push("Ctrl");
        }
        if self.shift {
            parts.push("Shift");
        }
        if self.alt {
            parts.push("Alt");
        }
        parts.push(format_key(self.key));
        parts.join("+")
    }

    pub fn pressed(self, i: &egui::InputState) -> bool {
        let m = i.modifiers;
        m.command == self.ctrl && m.shift == self.shift && m.alt == self.alt && i.key_pressed(self.key)
    }
}

pub fn resolve(action: Action, custom: &BTreeMap<String, String>) -> Binding {
    custom
        .get(action.id())
        .and_then(|s| Binding::parse(s))
        .unwrap_or_else(|| Binding::parse(action.default_str()).unwrap())
}

pub fn capture_from_input(i: &egui::InputState) -> Option<Binding> {
    const KEYS: [Key; 52] = [
        Key::A, Key::B, Key::C, Key::D, Key::E, Key::F, Key::G, Key::H, Key::I, Key::J, Key::K, Key::L, Key::M,
        Key::N, Key::O, Key::P, Key::Q, Key::R, Key::S, Key::T, Key::U, Key::V, Key::W, Key::X, Key::Y, Key::Z,
        Key::Num0, Key::Num1, Key::Num2, Key::Num3, Key::Num4, Key::Num5, Key::Num6, Key::Num7, Key::Num8, Key::Num9,
        Key::Space, Key::Enter, Key::Tab, Key::Backspace, Key::Delete, Key::ArrowLeft, Key::ArrowRight, Key::ArrowUp,
        Key::ArrowDown, Key::Comma, Key::Period, Key::Slash, Key::F1, Key::F2, Key::F5, Key::F11,
    ];
    for key in KEYS {
        if i.key_pressed(key) {
            return Some(Binding { ctrl: i.modifiers.command, shift: i.modifiers.shift, alt: i.modifiers.alt, key });
        }
    }
    None
}

fn parse_key(k: &str) -> Option<Key> {
    Some(match k {
        "a" => Key::A, "b" => Key::B, "c" => Key::C, "d" => Key::D, "e" => Key::E, "f" => Key::F, "g" => Key::G,
        "h" => Key::H, "i" => Key::I, "j" => Key::J, "k" => Key::K, "l" => Key::L, "m" => Key::M, "n" => Key::N,
        "o" => Key::O, "p" => Key::P, "q" => Key::Q, "r" => Key::R, "s" => Key::S, "t" => Key::T, "u" => Key::U,
        "v" => Key::V, "w" => Key::W, "x" => Key::X, "y" => Key::Y, "z" => Key::Z,
        "0" | "num0" => Key::Num0, "1" | "num1" => Key::Num1, "2" | "num2" => Key::Num2, "3" | "num3" => Key::Num3,
        "4" | "num4" => Key::Num4, "5" | "num5" => Key::Num5, "6" | "num6" => Key::Num6, "7" | "num7" => Key::Num7,
        "8" | "num8" => Key::Num8, "9" | "num9" => Key::Num9,
        "space" => Key::Space, "enter" => Key::Enter, "tab" => Key::Tab, "backspace" => Key::Backspace,
        "delete" | "del" => Key::Delete, "arrowleft" | "left" => Key::ArrowLeft, "arrowright" | "right" => Key::ArrowRight,
        "arrowup" | "up" => Key::ArrowUp, "arrowdown" | "down" => Key::ArrowDown,
        "," | "comma" => Key::Comma, "." | "period" => Key::Period, "/" | "slash" => Key::Slash,
        "f1" => Key::F1, "f2" => Key::F2, "f5" => Key::F5, "f11" => Key::F11,
        _ => return None,
    })
}

fn format_key(k: Key) -> &'static str {
    match k {
        Key::A => "A", Key::B => "B", Key::C => "C", Key::D => "D", Key::E => "E", Key::F => "F", Key::G => "G",
        Key::H => "H", Key::I => "I", Key::J => "J", Key::K => "K", Key::L => "L", Key::M => "M", Key::N => "N",
        Key::O => "O", Key::P => "P", Key::Q => "Q", Key::R => "R", Key::S => "S", Key::T => "T", Key::U => "U",
        Key::V => "V", Key::W => "W", Key::X => "X", Key::Y => "Y", Key::Z => "Z",
        Key::Num0 => "0", Key::Num1 => "1", Key::Num2 => "2", Key::Num3 => "3", Key::Num4 => "4",
        Key::Num5 => "5", Key::Num6 => "6", Key::Num7 => "7", Key::Num8 => "8", Key::Num9 => "9",
        Key::Space => "Space", Key::Enter => "Enter", Key::Tab => "Tab", Key::Backspace => "Backspace",
        Key::Delete => "Delete", Key::ArrowLeft => "ArrowLeft", Key::ArrowRight => "ArrowRight",
        Key::ArrowUp => "ArrowUp", Key::ArrowDown => "ArrowDown",
        Key::Comma => ",", Key::Period => ".", Key::Slash => "/",
        Key::F1 => "F1", Key::F2 => "F2", Key::F5 => "F5", Key::F11 => "F11",
        _ => "?",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_roundtrips_all_defaults() {
        for act in Action::ALL {
            let b = Binding::parse(act.default_str()).expect("valid default");
            let s = b.serialize();
            assert_eq!(Binding::parse(&s), Some(b));
        }
        let custom = BTreeMap::from([(Action::CommandPalette.id().to_string(), "Ctrl+Shift+P".to_string())]);
        let resolved = resolve(Action::CommandPalette, &custom);
        assert!(resolved.ctrl && resolved.shift && !resolved.alt && resolved.key == Key::P);
    }
}
