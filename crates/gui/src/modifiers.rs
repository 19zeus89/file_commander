//! Ctrl+Shift or Alt+Shift switches the layout on many computers with Linux. The
//! second key of the pair comes as "the next group" then and not as what it is, so
//! Ctrl+Shift+P would be Ctrl+P. Its place on the keyboard gives the meaning back.

use slint::platform::{Key, WindowEvent as Event};
use slint::winit_030::winit::event::{ElementState, WindowEvent};
use slint::winit_030::winit::keyboard::{Key as Logical, KeyCode, NamedKey, PhysicalKey};
use slint::winit_030::{EventResult, WinitWindowAccessor};
use std::cell::RefCell;

/// The keys that are held now and whether the system has taken their meaning.
#[derive(Default)]
struct Held(Vec<(KeyCode, bool)>);

impl Held {
    /// What the key is if the system calls it something else.
    fn key(&mut self, code: KeyCode, logical: &Logical, down: bool) -> Option<Key> {
        let meaning = match code {
            KeyCode::ShiftLeft => Key::Shift,
            KeyCode::ShiftRight => Key::ShiftR,
            KeyCode::ControlLeft => Key::Control,
            KeyCode::ControlRight => Key::ControlR,
            // The right one types other characters in many layouts.
            KeyCode::AltLeft => Key::Alt,
            _ => return None,
        };
        let at = self.0.iter().position(|(c, _)| *c == code);
        let taken = match at {
            Some(i) if down => self.0[i].1,
            Some(i) => self.0.remove(i).1,
            None if down => {
                // A single key that switches the layout is nothing else.
                let group = [NamedKey::GroupNext, NamedKey::GroupPrevious, NamedKey::GroupFirst, NamedKey::GroupLast];
                let taken = !self.0.is_empty() && group.iter().any(|g| *logical == Logical::Named(*g));
                self.0.push((code, taken));
                taken
            }
            None => false,
        };
        taken.then_some(meaning)
    }
}

/// The modifiers of one window.
#[derive(Default)]
pub struct Modifiers(RefCell<Held>);

impl Modifiers {
    pub fn filter(&self, window: &slint::Window, event: &WindowEvent) -> EventResult {
        match event {
            WindowEvent::KeyboardInput { event, .. } => {
                let PhysicalKey::Code(code) = event.physical_key else { return EventResult::Propagate };
                let down = event.state == ElementState::Pressed;
                let key = self.0.borrow_mut().key(code, &event.logical_key, down);
                let Some(key) = key else { return EventResult::Propagate };
                let text = key.into();
                let _ = window.dispatch_event_with_result(match down {
                    true => Event::KeyPressed { text },
                    false => Event::KeyReleased { text },
                });
                EventResult::PreventDefault
            }
            // The system does not count such a key as held and would release it at once.
            WindowEvent::ModifiersChanged(_) if self.0.borrow().0.iter().any(|(_, taken)| *taken) => {
                EventResult::PreventDefault
            }
            WindowEvent::Focused(false) => {
                self.0.borrow_mut().0.clear();
                EventResult::Propagate
            }
            _ => EventResult::Propagate,
        }
    }
}

/// For every window without a filter of its own.
pub fn watch(window: &slint::Window) {
    let modifiers = Modifiers::default();
    window.on_winit_window_event(move |window, event| modifiers.filter(window, event));
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHIFT: Logical = Logical::Named(NamedKey::Shift);
    const CONTROL: Logical = Logical::Named(NamedKey::Control);
    const NEXT: Logical = Logical::Named(NamedKey::GroupNext);

    #[test]
    fn the_key_that_switches_the_layout_keeps_its_meaning() {
        let mut held = Held::default();
        assert_eq!(held.key(KeyCode::ControlLeft, &CONTROL, true), None);
        assert_eq!(held.key(KeyCode::ShiftLeft, &NEXT, true), Some(Key::Shift));
        assert_eq!(held.key(KeyCode::KeyP, &Logical::Character("з".into()), true), None);
        // The name at the release may be any.
        assert_eq!(held.key(KeyCode::ControlLeft, &CONTROL, false), None);
        assert_eq!(held.key(KeyCode::ShiftLeft, &SHIFT, false), Some(Key::Shift));
        assert!(held.0.is_empty());

        // The other way round.
        assert_eq!(held.key(KeyCode::ShiftRight, &SHIFT, true), None);
        assert_eq!(held.key(KeyCode::ControlRight, &NEXT, true), Some(Key::ControlR));
        assert_eq!(held.key(KeyCode::ControlRight, &NEXT, false), Some(Key::ControlR));
        assert_eq!(held.key(KeyCode::ShiftRight, &SHIFT, false), None);
    }

    #[test]
    fn usual_keys_and_a_single_switch_stay_as_they_are() {
        let mut held = Held::default();
        assert_eq!(held.key(KeyCode::ShiftLeft, &NEXT, true), None);
        assert_eq!(held.key(KeyCode::ShiftLeft, &NEXT, false), None);
        assert_eq!(held.key(KeyCode::ControlLeft, &CONTROL, true), None);
        assert_eq!(held.key(KeyCode::ShiftLeft, &SHIFT, true), None);
        assert_eq!(held.key(KeyCode::ShiftLeft, &SHIFT, false), None);
        assert_eq!(held.key(KeyCode::AltRight, &NEXT, true), None);
        // The release of a key that was pressed in another window.
        assert_eq!(held.key(KeyCode::AltLeft, &NEXT, false), None);
    }
}
