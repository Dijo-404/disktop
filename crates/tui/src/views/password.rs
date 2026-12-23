use ratatui::text::{Line, Span};

use crate::state::{PasswordPopup, PasswordPurpose, TypeYes};
use crate::theme::{Role, Theme};
use crate::views::{Hint, waiting};
use crate::widgets::chrome::spinner;
use crate::widgets::dialog::{Dialog, field, masked_field};

pub fn popup(
    popup: &PasswordPopup,
    milliseconds: u64,
    width: usize,
    roomy: bool,
    theme: Theme,
) -> (Dialog<'static>, Vec<Hint>) {
    let (title, first, second, cancel) = match &popup.purpose {
        PasswordPurpose::Scan => (
            "Administrator access",
            "Enter your password to include protected directories.".to_owned(),
            "Disktop only reads. Nothing is changed.",
            "Scan without it",
        ),
        PasswordPurpose::Change { summary } => (
            "Confirm with your password",
            summary.clone(),
            "Enter your password to go ahead.",
            "Cancel",
        ),
    };
    let message = if popup.checking {
        theme.span(
            Role::Dim,
            &format!(
                "{} Checking{}",
                spinner(milliseconds, theme),
                waiting(theme)
            ),
        )
    } else {
        theme.span(Role::Warn, popup.message.as_deref().unwrap_or(""))
    };
    let lines = vec![
        Line::from(theme.span(Role::Bright, &first)),
        Line::from(theme.span(Role::Dim, second)),
    ];
    let pinned = with_message(masked_field(popup.characters, width, theme), message, roomy);
    let hints = if popup.checking {
        vec![("Esc", cancel)]
    } else {
        vec![("Enter", "Continue"), ("Ctrl+U", "Clear"), ("Esc", cancel)]
    };
    let dialog = Dialog {
        title,
        lines,
        pinned,
        scroll: 0,
    };
    (dialog, hints)
}

fn with_message(field: Line<'static>, message: Span<'static>, roomy: bool) -> Vec<Line<'static>> {
    let mut lines = vec![field];
    if roomy {
        lines.push(Line::default());
    }
    if roomy || !message.content.is_empty() {
        lines.push(Line::from(message));
    }
    lines
}

pub fn type_yes(
    confirm: &TypeYes,
    width: usize,
    roomy: bool,
    theme: Theme,
) -> (Dialog<'static>, Vec<Hint>) {
    let lines = vec![
        Line::from(theme.span(Role::Bright, &confirm.summary)),
        Line::from(theme.span(Role::Dim, &confirm.reason)),
        Line::from(theme.span(Role::Text, "Type yes to go ahead.")),
    ];
    let error = theme.span(Role::Warn, confirm.error.as_deref().unwrap_or(""));
    let pinned = with_message(field(&confirm.typed, width, theme), error, roomy);
    let dialog = Dialog {
        title: "Confirm",
        lines,
        pinned,
        scroll: 0,
    };
    (dialog, vec![("Enter", "Continue"), ("Esc", "Cancel")])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::Dialog as State;
    use crate::views::fixtures::*;

    fn asked(
        purpose: PasswordPurpose,
        characters: usize,
        message: Option<&str>,
        checking: bool,
    ) -> State {
        State::Password(PasswordPopup {
            purpose,
            characters,
            message: message.map(Into::into),
            checking,
        })
    }

    fn change() -> PasswordPurpose {
        PasswordPurpose::Change {
            summary: "Move 14 items, 3.2 GiB, to Trash.".into(),
        }
    }

    #[test]
    fn the_password_popup_fits_every_terminal_and_shows_only_a_count() {
        for (name, dialog, expected) in [
            ("scan", asked(PasswordPurpose::Scan, 0, None, false), "› ▏"),
            (
                "wrong",
                asked(
                    PasswordPurpose::Scan,
                    8,
                    Some("Wrong password. Try again."),
                    false,
                ),
                "› ••••••••▏",
            ),
            ("checking", asked(change(), 200, None, true), "•▏"),
        ] {
            let state = with_dialog(dialog);
            check_everywhere(name, &state);
            for size in SIZES {
                let screen = shown(&state, size);
                assert!(screen.contains("Esc "), "{size:?}\n{screen}");
                assert!(screen.contains(expected), "{size:?}\n{screen}");
            }
        }
    }

    #[test]
    fn the_popup_does_not_move_when_a_message_appears() {
        let heights = [None, Some("Wrong password. Try again.")].map(|message| {
            let screen = shown(&with_dialog(asked(change(), 3, message, false)), (80, 24));
            screen.lines().position(|line| line.contains('╭'))
        });
        assert_eq!(heights[0], heights[1]);
    }

    #[test]
    fn typing_yes_says_what_it_confirms_and_why() {
        let state = with_dialog(State::TypeYes(TypeYes {
            summary: "Move 14 items, 3.2 GiB, to Trash.".into(),
            reason: "This account needs no password.".into(),
            typed: "ye".into(),
            error: Some("Type the whole word yes.".into()),
        }));
        check_everywhere("type yes", &state);
        for size in SIZES {
            assert!(shown(&state, size).contains("› ye▏"));
        }
    }
}
