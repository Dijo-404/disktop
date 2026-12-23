use std::io::{self, IsTerminal, Write};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd};
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};

use crate::theme::{ColorDepth, Theme};

const PATIENCE: Duration = Duration::from_millis(150);
const COLOR_THEN_ATTRIBUTES: &[u8] = b"\x1b]11;?\x1b\\\x1b[c";

#[derive(Debug, Default, PartialEq)]
pub struct Answer {
    pub light: bool,
    pub typed: Vec<Event>,
    pub rest: Rest,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Rest {
    #[default]
    Nothing,
    Everything,
    Color,
    Attributes,
}

pub fn ask(theme: Theme) -> Answer {
    let useful =
        !theme.painted && matches!(theme.color, ColorDepth::TrueColor | ColorDepth::Ansi256);
    if !useful || !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Answer::default();
    }
    question(io::stdin().as_fd(), &mut io::stdout(), PATIENCE)
}

fn question(input: BorrowedFd, output: &mut impl Write, patience: Duration) -> Answer {
    let asked = output
        .write_all(COLOR_THEN_ATTRIBUTES)
        .and_then(|()| output.flush());
    if asked.is_err() {
        return Answer::default();
    }
    let deadline = Instant::now() + patience;
    let (mut received, mut chunk) = (Vec::new(), [0; 1024]);
    while after_attributes(&String::from_utf8_lossy(&received)).is_none()
        && readable(input, deadline)
        && let count @ 1.. = read(input, &mut chunk)
    {
        received.extend_from_slice(&chunk[..count]);
    }
    understand(&String::from_utf8_lossy(&received))
}

fn read(input: BorrowedFd, chunk: &mut [u8]) -> usize {
    // SAFETY: the pointer and length describe one live, writable buffer.
    let count = unsafe { libc::read(input.as_raw_fd(), chunk.as_mut_ptr().cast(), chunk.len()) };
    usize::try_from(count).unwrap_or(0)
}

fn readable(input: BorrowedFd, deadline: Instant) -> bool {
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return false;
        }
        let mut waiting = libc::pollfd {
            fd: input.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let left = i32::try_from(left.as_millis()).unwrap_or(i32::MAX);
        // SAFETY: the pointer is to one live pollfd and the count is one.
        let ready = unsafe { libc::poll(&mut waiting, 1, left) };
        if ready >= 0 || io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
            return ready > 0;
        }
    }
}

fn after_attributes(text: &str) -> Option<&str> {
    text.split("\x1b[?").skip(1).find_map(|tail| {
        tail.trim_start_matches(|character: char| character.is_ascii_digit() || character == ';')
            .strip_prefix('c')
    })
}

fn understand(text: &str) -> Answer {
    let after = after_attributes(text);
    let light = text
        .split_once("\x1b]11;")
        .and_then(|(_, tail)| tail.split_once(['\x07', '\x1b']))
        .is_some_and(|(color, _)| is_light(color).unwrap_or(false));
    let typed = [Some(text), after]
        .into_iter()
        .flatten()
        .flat_map(|part| part.chars().take_while(|character| *character != '\x1b'))
        .map(typed_key)
        .collect();
    let rest = match text.rsplit_once('\x1b') {
        _ if after.is_some() => Rest::Nothing,
        Some((_, tail)) if tail.starts_with(']') && !tail.contains('\x07') => Rest::Color,
        Some((_, tail)) if tail.starts_with("[?") => Rest::Attributes,
        _ => Rest::Everything,
    };
    Answer { light, typed, rest }
}

fn is_light(color: &str) -> Option<bool> {
    let levels = color
        .strip_prefix("rgb:")
        .or_else(|| color.strip_prefix("rgba:"))?;
    let mut levels = levels.split('/').map(|level| {
        let most = match level.len() {
            digits @ 1..=4 => (1_u32 << (4 * digits)) - 1,
            _ => return None,
        };
        let level = u32::from_str_radix(level, 16).ok()?;
        Some(f64::from(level) / f64::from(most))
    });
    let mut next = || levels.next().flatten();
    let (red, green, blue) = (next()?, next()?, next()?);
    Some(0.2126 * red + 0.7152 * green + 0.0722 * blue > 0.5)
}

fn typed_key(character: char) -> Event {
    let (code, modifiers) = match character {
        '\r' => (KeyCode::Enter, KeyModifiers::NONE),
        '\t' => (KeyCode::Tab, KeyModifiers::NONE),
        '\x7f' => (KeyCode::Backspace, KeyModifiers::NONE),
        '\x01'..='\x1a' => (
            KeyCode::Char((character as u8 - 1 + b'a') as char),
            KeyModifiers::CONTROL,
        ),
        _ => (KeyCode::Char(character), KeyModifiers::NONE),
    };
    Event::Key(KeyEvent::new(code, modifiers))
}

impl Rest {
    pub fn swallows(&mut self, event: &Event) -> bool {
        let Some(key) = event.as_key_press_event() else {
            return false;
        };
        let KeyCode::Char(character) = key.code else {
            return false;
        };
        let alt = key.modifiers == KeyModifiers::ALT;
        let control = key.modifiers == KeyModifiers::CONTROL;
        let (next, swallowed) = match self {
            Self::Everything if alt && character == ']' => (Self::Color, true),
            Self::Color if alt && character == '\\' || control && character == 'g' => {
                (Self::Nothing, true)
            }
            Self::Color
                if !alt
                    && !control
                    && (character.is_ascii_hexdigit() || ";:/rgb".contains(character)) =>
            {
                (Self::Color, true)
            }
            Self::Attributes if character == 'c' => (Self::Nothing, true),
            Self::Attributes if character.is_ascii_digit() || character == ';' => {
                (Self::Attributes, true)
            }
            Self::Color | Self::Attributes => (Self::Nothing, false),
            Self::Nothing | Self::Everything => return false,
        };
        *self = next;
        swallowed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixStream;

    const WHITE: &str = "\x1b]11;rgb:ffff/ffff/ffff";

    fn typed(answer: &Answer) -> Vec<KeyEvent> {
        let keys = answer.typed.iter();
        keys.filter_map(Event::as_key_press_event).collect()
    }

    #[test]
    fn a_light_background_is_recognised_in_every_form_terminals_send() {
        for (reply, light) in [
            ("\x1b]11;rgb:ffff/ffff/ffff\x07", true),
            ("\x1b]11;rgb:ffff/ffff/ffff\x1b\\", true),
            ("\x1b]11;rgb:fd/f6/e3\x07", true),
            ("\x1b]11;rgba:ffff/ffff/ffff/ffff\x1b\\", true),
            ("\x1b]11;rgb:f/f/f\x07", true),
            ("\x1b]11;rgb:0000/0000/0000\x07", false),
            ("\x1b]11;rgb:1e/1e/2e\x1b\\", false),
            ("\x1b]11;rgb:0000/0000/ffff\x07", false),
            ("\x1b]11;rgb:ffff/ffff\x07", false),
            ("\x1b]11;rgb:fffff/fffff/fffff\x07", false),
            ("\x1b]11;rgb:zz/zz/zz\x07", false),
            ("\x1b]11;?\x07", false),
            ("\x1b]10;rgb:ffff/ffff/ffff\x07", false),
            ("", false),
        ] {
            let answer = understand(&format!("{reply}\x1b[?62;22c"));
            let expected = Answer {
                light,
                ..Answer::default()
            };
            assert_eq!(answer, expected, "{reply:?}");
        }
    }

    #[test]
    fn keys_typed_around_the_reply_are_kept_and_the_reply_is_not_typed() {
        let answer = understand(&format!("2\r\x03{WHITE}\x07\x1b[?1;2cq"));
        assert!(answer.light);
        let key = KeyEvent::new;
        assert_eq!(
            typed(&answer),
            [
                key(KeyCode::Char('2'), KeyModifiers::NONE),
                key(KeyCode::Enter, KeyModifiers::NONE),
                key(KeyCode::Char('c'), KeyModifiers::CONTROL),
                key(KeyCode::Char('q'), KeyModifiers::NONE),
            ]
        );
    }

    #[test]
    fn a_reply_that_comes_late_is_swallowed_and_the_next_key_is_not() {
        let press = |code, modifiers| Event::Key(KeyEvent::new(code, modifiers));
        let plain = |text: &str| -> Vec<Event> { text.chars().map(typed_key).collect() };
        let alt = |character| press(KeyCode::Char(character), KeyModifiers::ALT);
        let whole = [vec![alt(']')], plain("11;rgb:ffff/FFFF/0c0d\x07")].concat();
        let ended = [vec![alt(']')], plain("11;rgb:ff/ff/ff"), vec![alt('\\')]].concat();
        for (received, late) in [
            ("", whole),
            ("j", ended),
            ("\x1b]11;rgb:ff", plain("ff/ffff/ffff\x07")),
            ("\x1b]11;rgb:ffff/ffff/ffff\x07\x1b[?6", plain("2;22c")),
        ] {
            let mut rest = understand(received).rest;
            for event in &late {
                assert!(rest.swallows(event), "{received:?} {event:?}");
            }
            for event in plain("cf\x07") {
                assert!(!rest.swallows(&event), "{received:?} {event:?}");
            }
        }
        assert!(!Rest::Everything.swallows(&typed_key('c')));
    }

    #[test]
    fn the_question_ends_with_the_reply_or_with_its_patience() {
        let (ours, mut terminal) = UnixStream::pair().unwrap();
        let input = OwnedFd::from(ours);
        write!(terminal, "{WHITE}\x1b\\\x1b[?62c").unwrap();
        let started = Instant::now();
        let long = Duration::from_secs(60);
        assert!(question(input.as_fd(), &mut io::sink(), long).light);
        assert!(started.elapsed() < long / 2);

        terminal.write_all(b"j").unwrap();
        let mut asked = Vec::new();
        let answer = question(input.as_fd(), &mut asked, Duration::from_millis(30));
        assert_eq!(asked, COLOR_THEN_ATTRIBUTES);
        assert_eq!((answer.light, answer.rest), (false, Rest::Everything));
        assert_eq!(typed(&answer).len(), 1);
    }
}
