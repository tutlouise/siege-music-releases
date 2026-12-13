//! Only the foreground player owns these shortcuts. Text editing wins.
use super::*;
use egui::{Key, Modifiers};

#[derive(Clone, Copy, PartialEq, Debug)]
enum Action {
    Toggle,
    Search,
    Next,
    Previous,
    Forward,
    Rewind,
    Louder,
    Quieter,
    Like,
    Back,
    Mute,
}

fn shortcut(key: Key, m: Modifiers, repeat: bool, typing: bool) -> Option<Action> {
    if typing || m.shift || m.mac_cmd {
        return None;
    }
    let ctrl = m.ctrl || m.command;
    match (ctrl, m.alt, key) {
        (false, false, Key::ArrowLeft) => Some(Action::Rewind),
        (false, false, Key::ArrowRight) => Some(Action::Forward),
        (false, false, Key::ArrowUp) => Some(Action::Louder),
        (false, false, Key::ArrowDown) => Some(Action::Quieter),
        _ if repeat => None,
        (false, false, Key::Space) => Some(Action::Toggle),
        (false, true, Key::ArrowLeft) => Some(Action::Back),
        (true, false, Key::F) => Some(Action::Search),
        (true, false, Key::ArrowRight) => Some(Action::Next),
        (true, false, Key::ArrowLeft) => Some(Action::Previous),
        (true, false, Key::L) => Some(Action::Like),
        (true, false, Key::M) => Some(Action::Mute),
        _ => None,
    }
}

impl App {
    pub(super) fn keys(&mut self, ctx: &egui::Context) {
        let typing = ctx.egui_wants_keyboard_input() || self.renaming.is_some() || self.focus_search;
        let actions = ctx.input(|i| {
            let mut actions = Vec::new();
            if !i.focused {
                return actions;
            }
            if i.pointer.button_pressed(egui::PointerButton::Extra1) {
                actions.push(Action::Back);
            }
            for e in &i.events {
                if let egui::Event::Key { key, pressed: true, repeat, modifiers, .. } = e
                    && let Some(a) = shortcut(*key, *modifiers, *repeat, typing)
                {
                    actions.push(a);
                }
            }
            actions
        });
        for a in actions {
            match a {
                Action::Toggle => self.toggle(),
                Action::Search => {
                    self.focus_search = true;
                    if self.set.mini {
                        self.toggle_mini();
                    }
                    self.go(View::Search);
                }
                Action::Next => self.next(),
                Action::Previous => self.prev(),
                Action::Forward => self.seek(self.shown_pos() + 5.0),
                Action::Rewind => self.seek(self.shown_pos() - 5.0),
                Action::Louder => self.set_volume(self.set.volume + 0.05),
                Action::Quieter => self.set_volume(self.set.volume - 0.05),
                Action::Like => {
                    if let Some(t) = self.now.clone() {
                        self.apply(Act::Like(t));
                    }
                }
                Action::Back => self.go_back(),
                Action::Mute => self.mute(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_edits_win_even_with_modifiers() {
        for key in [Key::Space, Key::M, Key::F, Key::L, Key::ArrowLeft, Key::ArrowRight, Key::ArrowDown] {
            for m in [Modifiers::NONE, Modifiers::CTRL, Modifiers::ALT, Modifiers::SHIFT] {
                assert_eq!(shortcut(key, m, false, true), None);
            }
        }
    }

    #[test]
    fn letters_are_safe_and_navigation_never_also_seeks() {
        for key in [Key::M, Key::N, Key::L, Key::F, Key::P, Key::Slash] {
            assert_eq!(shortcut(key, Modifiers::NONE, false, false), None);
        }
        assert_eq!(shortcut(Key::ArrowLeft, Modifiers::ALT, false, false), Some(Action::Back));
        assert_eq!(shortcut(Key::ArrowLeft, Modifiers::CTRL, false, false), Some(Action::Previous));
        assert_eq!(shortcut(Key::ArrowLeft, Modifiers::NONE, true, false), Some(Action::Rewind));
        assert_eq!(shortcut(Key::ArrowRight, Modifiers::CTRL, true, false), None);
        assert_eq!(shortcut(Key::Space, Modifiers::NONE, true, false), None);
        assert_eq!(shortcut(Key::Space, Modifiers::CTRL, false, false), None);
        assert_eq!(shortcut(Key::M, Modifiers::CTRL, false, false), Some(Action::Mute));
    }
}
