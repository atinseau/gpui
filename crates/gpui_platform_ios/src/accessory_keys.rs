//! The keys that the software keyboard shows above its own for the focused text input, see
//! `TextInputConfiguration::accessory_keys`. This module uses no UIKit, so that its tests run on
//! any platform.

use gpui::{AccessoryKey, Keystroke, Modifiers};

/// What an accessory key shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AccessoryKeyLabel {
    /// An SF Symbol, for the keys that symbols show on Apple keyboards, such as the arrows.
    Symbol(&'static str),
    /// A title, such as `esc`.
    Title(String),
}

/// What `key` shows above the software keyboard.
pub(crate) fn accessory_key_label(key: &AccessoryKey) -> AccessoryKeyLabel {
    match key {
        AccessoryKey::Key(name) => match name.as_ref() {
            "left" => AccessoryKeyLabel::Symbol("arrow.left"),
            "right" => AccessoryKeyLabel::Symbol("arrow.right"),
            "up" => AccessoryKeyLabel::Symbol("arrow.up"),
            "down" => AccessoryKeyLabel::Symbol("arrow.down"),
            "escape" => AccessoryKeyLabel::Title("esc".to_owned()),
            name => AccessoryKeyLabel::Title(name.to_owned()),
        },
        AccessoryKey::Modifiers(modifiers) => {
            let names = [
                (modifiers.control, "ctrl"),
                (modifiers.alt, "alt"),
                (modifiers.shift, "shift"),
                (modifiers.platform, "cmd"),
                (modifiers.function, "fn"),
            ];
            let names: Vec<&str> = names
                .into_iter()
                .filter_map(|(held, name)| held.then_some(name))
                .collect();
            AccessoryKeyLabel::Title(names.join("-"))
        }
    }
}

/// The modifiers of accessory keys that apply to the next key that the user presses.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ModifierLatch(Modifiers);

impl ModifierLatch {
    /// The user presses accessory keys for `modifiers`, which latches them, or releases them
    /// when they are latched.
    pub(crate) fn toggle(&mut self, modifiers: Modifiers) {
        let release = self.contains(modifiers);
        let latched = &mut self.0;
        if release {
            latched.control &= !modifiers.control;
            latched.alt &= !modifiers.alt;
            latched.shift &= !modifiers.shift;
            latched.platform &= !modifiers.platform;
            latched.function &= !modifiers.function;
        } else {
            latched.control |= modifiers.control;
            latched.alt |= modifiers.alt;
            latched.shift |= modifiers.shift;
            latched.platform |= modifiers.platform;
            latched.function |= modifiers.function;
        }
    }

    /// Whether every modifier of `modifiers` is latched.
    pub(crate) fn contains(&self, modifiers: Modifiers) -> bool {
        let latched = self.0;
        (!modifiers.control || latched.control)
            && (!modifiers.alt || latched.alt)
            && (!modifiers.shift || latched.shift)
            && (!modifiers.platform || latched.platform)
            && (!modifiers.function || latched.function)
    }

    /// Whether a modifier is latched.
    pub(crate) fn is_latched(&self) -> bool {
        self.0.modified()
    }

    /// Releases the latched modifiers, which apply to the key that the user pressed.
    pub(crate) fn take(&mut self) -> Modifiers {
        std::mem::take(&mut self.0)
    }
}

/// The press of the accessory key named `key`, with `modifiers`.
pub(crate) fn accessory_key_press(key: &str, modifiers: Modifiers) -> Keystroke {
    Keystroke {
        modifiers,
        key: key.to_owned(),
        key_char: None,
    }
}

/// The press of the key that types `text` on the software keyboard, with `modifiers`, such as
/// `ctrl-c` for `c`. `None` for text that more than one key types.
pub(crate) fn typed_key_press(text: &str, mut modifiers: Modifiers) -> Option<Keystroke> {
    let mut characters = text.chars();
    let character = characters.next()?;
    if characters.next().is_some() {
        return None;
    }
    let key = match character {
        '\n' => "enter".to_owned(),
        ' ' => "space".to_owned(),
        character if character.is_uppercase() => {
            modifiers.shift = true;
            character.to_lowercase().collect()
        }
        character => character.to_string(),
    };
    Some(Keystroke {
        modifiers,
        key,
        key_char: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_show_symbols_or_titles() {
        assert_eq!(
            accessory_key_label(&AccessoryKey::Key("up".into())),
            AccessoryKeyLabel::Symbol("arrow.up")
        );
        assert_eq!(
            accessory_key_label(&AccessoryKey::Key("escape".into())),
            AccessoryKeyLabel::Title("esc".to_owned())
        );
        assert_eq!(
            accessory_key_label(&AccessoryKey::Key("tab".into())),
            AccessoryKeyLabel::Title("tab".to_owned())
        );
        assert_eq!(
            accessory_key_label(&AccessoryKey::Modifiers(Modifiers::control())),
            AccessoryKeyLabel::Title("ctrl".to_owned())
        );
    }

    #[test]
    fn latched_modifiers_apply_to_the_next_key() {
        let mut latch = ModifierLatch::default();
        assert!(!latch.is_latched());
        latch.toggle(Modifiers::control());
        assert!(latch.contains(Modifiers::control()));
        assert!(!latch.contains(Modifiers::alt()));

        let modifiers = latch.take();
        assert_eq!(
            typed_key_press("c", modifiers),
            Some(Keystroke::parse("ctrl-c").unwrap())
        );
        assert!(!latch.is_latched());

        // Pressing a modifier again before a key releases it.
        latch.toggle(Modifiers::control());
        latch.toggle(Modifiers::control());
        assert!(!latch.is_latched());
    }

    #[test]
    fn typed_text_becomes_a_key_press() {
        let control = Modifiers::control();
        assert_eq!(
            typed_key_press("D", control),
            Some(Keystroke::parse("ctrl-shift-d").unwrap())
        );
        assert_eq!(
            typed_key_press("\n", control),
            Some(Keystroke::parse("ctrl-enter").unwrap())
        );
        assert_eq!(
            typed_key_press(" ", control),
            Some(Keystroke::parse("ctrl-space").unwrap())
        );
        assert_eq!(typed_key_press("ab", control), None);
        assert_eq!(
            accessory_key_press("up", Modifiers::alt()),
            Keystroke::parse("alt-up").unwrap()
        );
    }
}
