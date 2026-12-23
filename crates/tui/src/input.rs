use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Ctrl(char),
    F(u8),
    Enter,
    Esc,
    Tab,
    BackTab,
    Backspace,
    Delete,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Input {
    Key(Key),
    Click { column: u16, row: u16 },
    Wheel(isize),
    Paste(String),
}

pub fn translate(event: Event) -> Option<Input> {
    match event {
        Event::Key(key) if key.kind != KeyEventKind::Release => {
            translate_key(key.code, key.modifiers).map(Input::Key)
        }
        Event::Mouse(mouse) => {
            let (column, row) = (mouse.column, mouse.row);
            match mouse.kind {
                MouseEventKind::Down(MouseButton::Left) => Some(Input::Click { column, row }),
                MouseEventKind::ScrollUp => Some(Input::Wheel(-1)),
                MouseEventKind::ScrollDown => Some(Input::Wheel(1)),
                _ => None,
            }
        }
        Event::Paste(mut text) => {
            text.truncate(text.trim_end_matches(['\r', '\n']).len());
            Some(Input::Paste(text))
        }
        _ => None,
    }
}

fn translate_key(code: KeyCode, modifiers: KeyModifiers) -> Option<Key> {
    if modifiers.intersects(
        KeyModifiers::ALT | KeyModifiers::SUPER | KeyModifiers::HYPER | KeyModifiers::META,
    ) {
        return None;
    }
    if modifiers.contains(KeyModifiers::CONTROL)
        && let KeyCode::Char(character) = code
    {
        return Some(match character.to_ascii_lowercase() {
            'h' => Key::Backspace,
            other => Key::Ctrl(other),
        });
    }
    Some(match code {
        KeyCode::Char(character) if !character.is_control() => Key::Char(character),
        KeyCode::F(number) => Key::F(number),
        KeyCode::Enter => Key::Enter,
        KeyCode::Esc => Key::Esc,
        KeyCode::BackTab => Key::BackTab,
        KeyCode::Tab if modifiers.contains(KeyModifiers::SHIFT) => Key::BackTab,
        KeyCode::Tab => Key::Tab,
        KeyCode::Backspace => Key::Backspace,
        KeyCode::Delete => Key::Delete,
        KeyCode::Up => Key::Up,
        KeyCode::Down => Key::Down,
        KeyCode::Left => Key::Left,
        KeyCode::Right => Key::Right,
        KeyCode::Home => Key::Home,
        KeyCode::End => Key::End,
        KeyCode::PageUp => Key::PageUp,
        KeyCode::PageDown => Key::PageDown,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyEvent, MouseEvent};

    fn key(code: KeyCode, modifiers: KeyModifiers) -> Option<Input> {
        translate(Event::Key(KeyEvent::new(code, modifiers)))
    }

    #[test]
    fn keys_become_typed_keys() {
        let (none, control, shift) = (
            KeyModifiers::NONE,
            KeyModifiers::CONTROL,
            KeyModifiers::SHIFT,
        );
        for (code, modifiers, expected) in [
            (KeyCode::Char('j'), none, Some(Key::Char('j'))),
            (KeyCode::Char('G'), shift, Some(Key::Char('G'))),
            (KeyCode::Char('日'), none, Some(Key::Char('日'))),
            (KeyCode::Char('c'), control, Some(Key::Ctrl('c'))),
            (KeyCode::Char('U'), control | shift, Some(Key::Ctrl('u'))),
            (KeyCode::Char('h'), control, Some(Key::Backspace)),
            (KeyCode::Tab, none, Some(Key::Tab)),
            (KeyCode::BackTab, shift, Some(Key::BackTab)),
            (KeyCode::Tab, shift, Some(Key::BackTab)),
            (KeyCode::F(5), none, Some(Key::F(5))),
            (KeyCode::PageDown, none, Some(Key::PageDown)),
            (KeyCode::Char('y'), KeyModifiers::ALT, None),
            (KeyCode::Char('\u{7}'), none, None),
            (KeyCode::CapsLock, none, None),
        ] {
            assert_eq!(
                key(code, modifiers),
                expected.map(Input::Key),
                "{code:?} {modifiers:?}"
            );
        }
    }

    #[test]
    fn a_released_key_is_not_a_second_press() {
        let release = KeyEvent::new_with_kind(
            KeyCode::Char('y'),
            KeyModifiers::NONE,
            KeyEventKind::Release,
        );
        assert_eq!(translate(Event::Key(release)), None);
    }

    #[test]
    fn mouse_paste_and_resize() {
        let mouse = |kind| {
            translate(Event::Mouse(MouseEvent {
                kind,
                column: 7,
                row: 3,
                modifiers: KeyModifiers::NONE,
            }))
        };
        assert_eq!(
            mouse(MouseEventKind::Down(MouseButton::Left)),
            Some(Input::Click { column: 7, row: 3 })
        );
        assert_eq!(mouse(MouseEventKind::ScrollUp), Some(Input::Wheel(-1)));
        assert_eq!(mouse(MouseEventKind::ScrollDown), Some(Input::Wheel(1)));
        assert_eq!(mouse(MouseEventKind::Up(MouseButton::Left)), None);
        assert_eq!(mouse(MouseEventKind::Moved), None);
        assert_eq!(
            translate(Event::Paste("two words \r\n".to_owned())),
            Some(Input::Paste("two words ".to_owned()))
        );
        assert_eq!(translate(Event::Resize(80, 24)), None);
    }
}
