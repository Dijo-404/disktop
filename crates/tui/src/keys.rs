use crate::input::Key;
use crate::state::{AppState, Dialog, PickerKind, ScanScope};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Context {
    Browse,
    Invitation,
    Text,
    Password,
    Picker(PickerKind),
}

impl Context {
    pub fn of(state: &AppState) -> Self {
        if state.prompt.is_some() {
            return Self::Text;
        }
        if state.show_help {
            return Self::Browse;
        }
        match &state.dialog {
            Some(Dialog::Destination(_) | Dialog::TypeYes(_)) => Self::Text,
            Some(Dialog::Review(review)) if review.irreversible() => Self::Text,
            Some(Dialog::Password(_)) => Self::Password,
            Some(Dialog::Picker(picker)) => Self::Picker(picker.kind),
            Some(_) => Self::Browse,
            None if state.never_scanned() => Self::Invitation,
            None => Self::Browse,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Intent {
    Move(isize),
    First,
    Last,
    Page { direction: isize, half: bool },
    Tab(isize),
    GotoTab(usize),
    Left,
    Right,
    Open,
    Up,
    Help,
    Units,
    Quit,
    Interrupt,
    Cancel,
    Refresh,
    Scan,
    StartScan(ScanScope),
    Administrator,
    Sort,
    Find,
    Search,
    Types,
    Check,
    Clean,
    Undo,
    Providers,
    Confirm,
    Deny,
    Operation,
    NextChoice,
    Type(char),
    Backspace,
    Submit,
    ClearInput,
    Toggle,
    None,
}

pub fn intent_for(key: Key, context: Context) -> Intent {
    match context {
        Context::Text => text_intent(key),
        Context::Password => match text_intent(key) {
            Intent::Interrupt => Intent::Cancel,
            intent @ (Intent::Type(_)
            | Intent::Backspace
            | Intent::Submit
            | Intent::ClearInput
            | Intent::Cancel) => intent,
            _ => Intent::None,
        },
        Context::Picker(kind) => match browse_intent(key) {
            Intent::Sort if kind == PickerKind::Sort => Intent::NextChoice,
            Intent::Types if kind == PickerKind::FileTypes => Intent::NextChoice,
            Intent::Find if kind == PickerKind::Find => Intent::NextChoice,
            Intent::Scan if kind == PickerKind::Scan => Intent::NextChoice,
            Intent::Operation if kind == PickerKind::Operation => Intent::NextChoice,
            intent => intent,
        },
        Context::Invitation => match browse_intent(key) {
            Intent::Open => Intent::StartScan(ScanScope::Everything),
            Intent::Left if key == Key::Char('h') => Intent::StartScan(ScanScope::Home),
            intent => intent,
        },
        Context::Browse => browse_intent(key),
    }
}

fn text_intent(key: Key) -> Intent {
    match key {
        Key::Enter => Intent::Submit,
        Key::Esc => Intent::Cancel,
        Key::Ctrl('c') => Intent::Interrupt,
        Key::Backspace => Intent::Backspace,
        Key::Ctrl('u') => Intent::ClearInput,
        Key::Tab => Intent::Toggle,
        Key::Down => Intent::Move(1),
        Key::Up => Intent::Move(-1),
        Key::PageDown => page(1, false),
        Key::PageUp => page(-1, false),
        Key::Char(character) => Intent::Type(character),
        _ => Intent::None,
    }
}

fn browse_intent(key: Key) -> Intent {
    match key {
        Key::Char('j') | Key::Down => Intent::Move(1),
        Key::Char('k') | Key::Up => Intent::Move(-1),
        Key::Char('g') | Key::Home => Intent::First,
        Key::Char('G') | Key::End => Intent::Last,
        Key::PageDown | Key::Ctrl('f') => page(1, false),
        Key::PageUp | Key::Ctrl('b') => page(-1, false),
        Key::Ctrl('d') => page(1, true),
        Key::Ctrl('u') => page(-1, true),
        Key::Tab | Key::Char(']') => Intent::Tab(1),
        Key::BackTab | Key::Char('[') => Intent::Tab(-1),
        Key::Char(digit @ '1'..='6') => Intent::GotoTab(digit as usize - '1' as usize),
        Key::Char('h') | Key::Left => Intent::Left,
        Key::Char('l') | Key::Right => Intent::Right,
        Key::Enter => Intent::Open,
        Key::Backspace | Key::Char('-') => Intent::Up,
        Key::Char('?') | Key::F(1) => Intent::Help,
        Key::Char('U') => Intent::Units,
        Key::Char('q') => Intent::Quit,
        Key::Ctrl('c') => Intent::Interrupt,
        Key::Esc => Intent::Cancel,
        Key::Char('r') | Key::F(5) | Key::Ctrl('r') => Intent::Refresh,
        Key::Char('s') => Intent::Sort,
        Key::Char('S') => Intent::Scan,
        Key::Char('A') => Intent::Administrator,
        Key::Char('f') => Intent::Find,
        Key::Char('/') => Intent::Search,
        Key::Char('t') => Intent::Types,
        Key::Char(' ') => Intent::Check,
        Key::Char('c') => Intent::Clean,
        Key::Char('u') => Intent::Undo,
        Key::Char('p') => Intent::Providers,
        Key::Char('y' | 'Y') => Intent::Confirm,
        Key::Char('n' | 'N') => Intent::Deny,
        Key::Char('o') => Intent::Operation,
        _ => Intent::None,
    }
}

fn page(direction: isize, half: bool) -> Intent {
    Intent::Page { direction, half }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vim_keys_and_arrows_reach_the_same_intents() {
        for (vim, named, intent) in [
            (Key::Char('j'), Key::Down, Intent::Move(1)),
            (Key::Char('k'), Key::Up, Intent::Move(-1)),
            (Key::Char('g'), Key::Home, Intent::First),
            (Key::Char('G'), Key::End, Intent::Last),
            (Key::Char('h'), Key::Left, Intent::Left),
            (Key::Char('l'), Key::Right, Intent::Right),
            (Key::Ctrl('f'), Key::PageDown, page(1, false)),
            (Key::Ctrl('b'), Key::PageUp, page(-1, false)),
            (Key::Char(']'), Key::Tab, Intent::Tab(1)),
            (Key::Char('['), Key::BackTab, Intent::Tab(-1)),
            (Key::Char('-'), Key::Backspace, Intent::Up),
            (Key::Char('?'), Key::F(1), Intent::Help),
            (Key::Char('r'), Key::F(5), Intent::Refresh),
        ] {
            assert_eq!(intent_for(vim, Context::Browse), intent);
            assert_eq!(intent_for(named, Context::Browse), intent);
        }
    }

    #[test]
    fn every_other_navigation_key_has_its_intent() {
        for (event, intent) in [
            (Key::Ctrl('d'), page(1, true)),
            (Key::Ctrl('u'), page(-1, true)),
            (Key::Ctrl('r'), Intent::Refresh),
            (Key::Ctrl('c'), Intent::Interrupt),
            (Key::Char('1'), Intent::GotoTab(0)),
            (Key::Char('6'), Intent::GotoTab(5)),
            (Key::Char('7'), Intent::None),
            (Key::Enter, Intent::Open),
            (Key::Esc, Intent::Cancel),
            (Key::Char('U'), Intent::Units),
            (Key::Char('q'), Intent::Quit),
            (Key::Char('s'), Intent::Sort),
            (Key::Char('S'), Intent::Scan),
            (Key::Char('A'), Intent::Administrator),
            (Key::Char('f'), Intent::Find),
            (Key::Char('/'), Intent::Search),
            (Key::Char('t'), Intent::Types),
            (Key::Char(' '), Intent::Check),
            (Key::Char('c'), Intent::Clean),
            (Key::Char('u'), Intent::Undo),
            (Key::Char('p'), Intent::Providers),
            (Key::Char('y'), Intent::Confirm),
            (Key::Char('Y'), Intent::Confirm),
            (Key::Char('n'), Intent::Deny),
            (Key::Char('N'), Intent::Deny),
            (Key::Char('o'), Intent::Operation),
            (Key::Char('d'), Intent::None),
            (Key::Char('x'), Intent::None),
            (Key::Delete, Intent::None),
            (Key::Ctrl('y'), Intent::None),
        ] {
            assert_eq!(intent_for(event, Context::Browse), intent, "{event:?}");
        }
    }

    #[test]
    fn a_text_field_takes_letters_and_still_scrolls() {
        for (event, intent) in [
            (Key::Char('q'), Intent::Type('q')),
            (Key::Char('Y'), Intent::Type('Y')),
            (Key::Char('é'), Intent::Type('é')),
            (Key::Char(' '), Intent::Type(' ')),
            (Key::Enter, Intent::Submit),
            (Key::Esc, Intent::Cancel),
            (Key::Backspace, Intent::Backspace),
            (Key::Ctrl('u'), Intent::ClearInput),
            (Key::Ctrl('c'), Intent::Interrupt),
            (Key::Ctrl('a'), Intent::None),
            (Key::Tab, Intent::Toggle),
            (Key::Down, Intent::Move(1)),
            (Key::PageUp, page(-1, false)),
            (Key::F(5), Intent::None),
        ] {
            assert_eq!(intent_for(event, Context::Text), intent, "{event:?}");
        }
    }

    #[test]
    fn the_password_popup_only_edits_submits_or_cancels() {
        for (event, intent) in [
            (Key::Char('q'), Intent::Type('q')),
            (Key::Enter, Intent::Submit),
            (Key::Backspace, Intent::Backspace),
            (Key::Ctrl('u'), Intent::ClearInput),
            (Key::Ctrl('c'), Intent::Cancel),
            (Key::Esc, Intent::Cancel),
            (Key::Tab, Intent::None),
            (Key::Down, Intent::None),
        ] {
            assert_eq!(intent_for(event, Context::Password), intent, "{event:?}");
        }
    }

    #[test]
    fn a_picker_steps_on_with_the_letter_that_opened_it() {
        for (letter, kind) in [
            ('s', PickerKind::Sort),
            ('t', PickerKind::FileTypes),
            ('f', PickerKind::Find),
            ('S', PickerKind::Scan),
            ('o', PickerKind::Operation),
        ] {
            let context = Context::Picker(kind);
            assert_eq!(intent_for(Key::Char(letter), context), Intent::NextChoice);
            assert_eq!(intent_for(Key::Enter, context), Intent::Open);
            assert_eq!(intent_for(Key::Char('j'), context), Intent::Move(1));
        }
        assert_eq!(
            intent_for(Key::Char('f'), Context::Picker(PickerKind::Sort)),
            Intent::Find
        );
    }

    #[test]
    fn the_empty_explore_page_offers_two_scans() {
        let ask = |event| intent_for(event, Context::Invitation);
        assert_eq!(ask(Key::Enter), Intent::StartScan(ScanScope::Everything));
        assert_eq!(ask(Key::Char('h')), Intent::StartScan(ScanScope::Home));
        assert_eq!(ask(Key::Left), Intent::Left);
        assert_eq!(ask(Key::Char('S')), Intent::Scan);
    }
}
