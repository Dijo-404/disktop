use disktop_app::apply_action::ApplyOutcome;
use disktop_app::undo::UndoOutcome;
use disktop_core::domain::actions::{
    ActionOperation, ActionPermission, ActionResult, ActionState, Reversibility, SourceDisposition,
    VerificationOutcome,
};
use disktop_core::domain::errors::OperationFailure;
use disktop_core::domain::findings::Finding;
use disktop_core::domain::managers::{ManagerCount, describe_command};
use disktop_core::domain::sizes::{Units, format_bytes};
use disktop_core::domain::time::Timestamp;
use disktop_core::ports::actions::{ItemOutcome, JournalRecord};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::Line;

use crate::state::{
    AppState, DestinationDialog, Dialog as State, Picker, PickerKind, PlanTarget, Review,
    is_actionable, needs_destination, operation_label,
};
use crate::text::{cell_width, group_digits, relative_age, spread, truncate_middle};
use crate::theme::{Role, Theme};
use crate::views::explore::base_name;
use crate::views::findings::full_lines;
use crate::views::history::{counts, operation_text, signed_bytes, started};
use crate::views::{Hint, ViewContext, home_relative, labelled, password, plural};
use crate::widgets::chrome::{Hit, notice};
use crate::widgets::dialog::{Choice, Dialog, dialog, field, max_inner_width, picker};

pub const REVIEW_MINIMUM: (u16, u16) = (60, 20);
const NARROWEST: usize = 52;
const ROOMY: u16 = 16;
const NAMED: usize = 5;
const LISTED: usize = 1000;
const LABEL: usize = 16;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct DialogDrawn {
    pub hits: Vec<Hit>,
    pub hints: Vec<Hint>,
    pub status: Option<Line<'static>>,
    pub max_scroll: usize,
}

pub fn review_fits(columns: u16, rows: u16) -> bool {
    columns >= REVIEW_MINIMUM.0 && rows >= REVIEW_MINIMUM.1
}

pub fn draw(buf: &mut Buffer, area: Rect, open: &State, context: &ViewContext<'_>) -> DialogDrawn {
    let theme = context.theme;
    let wide = max_inner_width(area);
    let width = wide.min(NARROWEST);
    let roomy = area.height >= ROOMY;
    let (shown, mut hints) = match open {
        State::Picker(picker) => return draw_picker(buf, area, picker, theme),
        State::Review(review) => {
            let (columns, rows) = (buf.area.width, buf.area.height);
            if review_fits(columns, rows) {
                review_dialog(review, wide, width, context)
            } else {
                too_small(columns, rows, theme)
            }
        }
        State::Destination(destination) => destination_dialog(destination, wide, width, theme),
        State::Password(popup) => {
            let busy = context
                .state
                .busy
                .as_ref()
                .map_or(0, |busy| busy.started_at.millis());
            let age = context.now.millis().saturating_sub(busy).max(0) as u64;
            password::popup(popup, age, width, roomy, theme)
        }
        State::TypeYes(confirm) => password::type_yes(confirm, width, roomy, theme),
        State::Applied { outcomes, scroll } => applied(outcomes, *scroll, wide, context),
        State::UndoConfirm { record } => undo_confirm(record, wide, context),
        State::Undone { outcome } => undone(outcome, wide, context),
        State::Refused { title, failure } => refused(title, failure, wide, theme),
        State::Unavailable { title, capability } => (
            Dialog {
                title,
                lines: vec![Line::from(theme.span(Role::Text, &capability.explanation))],
                ..Dialog::default()
            },
            close(),
        ),
        State::Finding { finding, scroll } => finding_dialog(finding, *scroll, wide, context),
    };
    let drawn = dialog(buf, area, shown, theme);
    let scrolls = matches!(
        open,
        State::Review(_) | State::Applied { .. } | State::Finding { .. }
    );
    if scrolls && drawn.max_scroll > 0 {
        let at = hints.len().saturating_sub(1);
        hints.insert(at, (theme.glyphs.arrows, "Scroll"));
    }
    DialogDrawn {
        hints,
        max_scroll: drawn.max_scroll,
        ..DialogDrawn::default()
    }
}

fn close() -> Vec<Hint> {
    vec![("Esc", "Close")]
}

fn text(role: Role, text: &str, theme: Theme) -> Line<'static> {
    Line::from(theme.span(role, text))
}

pub fn marked(
    role: Role,
    mark: &str,
    body: Role,
    text: &str,
    width: usize,
    theme: Theme,
) -> Vec<Line<'static>> {
    labelled(mark, body, text, 2, width, theme)
        .into_iter()
        .map(|mut line| {
            line.spans[0].style = theme.style(role);
            line
        })
        .collect()
}

fn draw_picker(buf: &mut Buffer, area: Rect, state: &Picker, theme: Theme) -> DialogDrawn {
    let title = match state.kind {
        PickerKind::Sort => "Sort by",
        PickerKind::FileTypes => "File types",
        PickerKind::Find => "Find",
        PickerKind::Scan => "What to scan",
        PickerKind::Operation => "What to do instead",
    };
    let choices: Vec<Choice<'_>> = state
        .items
        .iter()
        .map(|item| Choice {
            label: &item.label,
            note: item.note.as_deref().unwrap_or(""),
        })
        .collect();
    let drawn = picker(buf, area, title, &choices, state.selected, theme);
    DialogDrawn {
        hits: drawn.hits,
        hints: vec![
            ("Enter", "Choose"),
            (theme.glyphs.arrows, "Move"),
            ("Esc", "Cancel"),
        ],
        status: state
            .message
            .as_ref()
            .map(|message| notice(Role::Warn, message, theme)),
        max_scroll: 0,
    }
}

fn too_small(columns: u16, rows: u16, theme: Theme) -> (Dialog<'static>, Vec<Hint>) {
    let times = if theme.unicode { "×" } else { "x" };
    let (wide, tall) = REVIEW_MINIMUM;
    let message = format!(
        "Make the terminal larger to review this: it needs {wide}{times}{tall} and this is {columns}{times}{rows}. Nothing has been changed."
    );
    let shown = Dialog {
        title: "Review",
        lines: vec![text(Role::Warn, &message, theme)],
        ..Dialog::default()
    };
    (shown, vec![("Esc", "Cancel")])
}

fn item_count(review: &Review) -> Option<(u64, bool)> {
    review
        .plans
        .iter()
        .try_fold((0u64, true), |(sum, exact), plan| {
            let (count, sure) = match (
                plan.exact_item_count,
                plan.manager.as_ref().map(|manager| manager.count),
            ) {
                (Some(count), _) | (None, Some(ManagerCount::Exact(count))) => (count, true),
                (None, Some(ManagerCount::Estimated(count))) => (count, false),
                _ => return None,
            };
            let count = if plan.operation == ActionOperation::DedupHardlink {
                count.saturating_sub(1)
            } else {
                count
            };
            Some((sum.saturating_add(count), exact && sure))
        })
}

pub fn change_summary(review: &Review, units: Units, home: &str) -> String {
    let about = |exact: bool| if exact { "" } else { "about " };
    let items = match item_count(review) {
        Some((count, exact)) => format!("{}{}", about(exact), plural(count, "item", "items")),
        None => "everything it lists".into(),
    };
    let size = review
        .selected_bytes()
        .map_or_else(|| "size unknown".into(), |bytes| format_bytes(bytes, units));
    let into = review
        .plans
        .first()
        .and_then(|plan| plan.destination.as_ref())
        .map_or_else(String::new, |path| home_relative(&path.display(), home));
    let after = match review
        .plans
        .first()
        .and_then(|plan| plan.source_disposition)
    {
        Some(SourceDisposition::Permanent) => " The original is then deleted.",
        Some(SourceDisposition::Trash) => " The original then goes to Trash.",
        None => "",
    };
    match review.operation() {
        Some(ActionOperation::Trash) => format!("Move {items}, {size}, to Trash."),
        Some(ActionOperation::Permanent) => format!("Delete {items}, {size}, permanently."),
        Some(ActionOperation::EmptyTrash) => format!("Empty Trash, {size}, permanently."),
        Some(ActionOperation::Move) => format!("Copy {items}, {size}, to {into}.{after}"),
        Some(ActionOperation::Compress) => format!("Compress {items}, {size}, into {into}.{after}"),
        Some(ActionOperation::DedupHardlink) => {
            format!("Replace {items}, {size}, with a link to the copy that is kept.")
        }
        Some(ActionOperation::Manager) => {
            let scopes: Vec<&str> = review
                .plans
                .iter()
                .map(|plan| plan.scope_summary.as_str())
                .collect();
            format!("Clean {}: {items}, {size}.", scopes.join(", "))
        }
        None => "Nothing can be changed.".into(),
    }
}

fn review_dialog<'a>(
    review: &Review,
    wide: usize,
    width: usize,
    context: &ViewContext<'_>,
) -> (Dialog<'a>, Vec<Hint>) {
    let ViewContext {
        state,
        theme,
        home,
        now,
        ..
    } = *context;
    let glyphs = theme.glyphs;
    let irreversible = review.irreversible();
    let mut lines = vec![text(
        Role::Bright,
        &change_summary(review, state.units, home),
        theme,
    )];
    if let Some(first) = review
        .plans
        .iter()
        .filter_map(|plan| plan.entries.as_ref())
        .flatten()
        .next()
    {
        let total: usize = review
            .plans
            .iter()
            .filter_map(|plan| plan.entries.as_ref())
            .map(Vec::len)
            .sum();
        if total == 1 {
            let path = home_relative(&first.path.display(), home);
            lines.push(text(
                Role::Text,
                &truncate_middle(&path, wide, glyphs.ellipsis),
                theme,
            ));
        }
    }
    lines.push(Line::default());
    if irreversible {
        lines.extend(marked(
            Role::Danger,
            glyphs.warn,
            Role::Danger,
            "This cannot be undone.",
            wide,
            theme,
        ));
    } else if !review.plans.is_empty() {
        lines.extend(marked(
            Role::Ok,
            glyphs.ok,
            Role::Text,
            "You can undo this from the History tab.",
            wide,
            theme,
        ));
    }
    if review
        .plans
        .iter()
        .any(|plan| plan.permission == ActionPermission::ManagerPrivilege)
    {
        let needs = "This runs with administrator rights, for the commands below only.";
        lines.extend(marked(
            Role::Warn,
            glyphs.warn,
            Role::Text,
            needs,
            wide,
            theme,
        ));
    }
    let copy = review
        .targets
        .iter()
        .any(|target| matches!(target, PlanTarget::Copy { .. }));
    if copy && review.operation() == Some(ActionOperation::Trash) {
        let note = "This copy is not compared with the kept one again before it moves. To have them compared first, press o and replace it with a hardlink.";
        lines.extend(marked(Role::Dim, "", Role::Dim, note, wide, theme));
    }

    let about = |warning: &str| {
        let findings = &state.findings.summary.as_ref()?.findings;
        findings.iter().find(|finding| {
            let planned = |target: &PlanTarget| matches!(target, PlanTarget::Finding { id } if *id == finding.id);
            review.targets.iter().any(planned) && finding.evidence.iter().any(|fact| fact == warning)
        })
    };
    let mut facts = Vec::new();
    let mut warnings: Vec<&str> = Vec::new();
    for warning in review.plans.iter().flat_map(|plan| &plan.warnings) {
        let said = irreversible && warning.starts_with("This cannot be undone.");
        if let Some(finding) = about(warning) {
            let fact = if review.targets.len() > 1 {
                format!("{}: {warning}", finding.title)
            } else {
                warning.clone()
            };
            if !facts.contains(&fact) {
                facts.push(fact);
            }
        } else if !said && !warnings.contains(&warning.as_str()) {
            warnings.push(warning);
        }
    }
    if !facts.is_empty() {
        lines.push(Line::default());
        for fact in &facts {
            lines.extend(marked(Role::Dim, "", Role::Dim, fact, wide, theme));
        }
    }
    if !warnings.is_empty() {
        lines.push(Line::default());
        for warning in warnings {
            lines.extend(marked(
                Role::Warn,
                glyphs.warn,
                Role::Text,
                warning,
                wide,
                theme,
            ));
        }
    }
    if !review.refused.is_empty() {
        lines.push(Line::default());
        let left = plural(review.refused.len() as u64, "item is", "items are");
        lines.push(text(Role::Warn, &format!("{left} left out:"), theme));
        for failure in &review.refused {
            lines.extend(marked(
                Role::Warn,
                "",
                Role::Dim,
                &failure.message,
                wide,
                theme,
            ));
        }
    }

    let commands: Vec<String> = review
        .plans
        .iter()
        .filter_map(|plan| plan.manager.as_ref())
        .flat_map(|manager| {
            manager
                .commands
                .iter()
                .map(|command| describe_command(command, manager.privilege))
        })
        .collect();
    if !commands.is_empty() {
        lines.push(Line::default());
        let count = plural(commands.len() as u64, "command runs", "commands run");
        lines.push(text(Role::Dim, &format!("{count}:"), theme));
        for command in &commands {
            lines.extend(marked(Role::Dim, "$", Role::Text, command, wide, theme));
        }
    }
    let entries: Vec<_> = review
        .plans
        .iter()
        .filter_map(|plan| plan.entries.as_ref())
        .flatten()
        .collect();
    if entries.len() > 1 {
        lines.push(Line::default());
        for entry in entries.iter().take(LISTED) {
            let size = format_bytes(entry.reviewed_bytes, state.units);
            let room = wide.saturating_sub(cell_width(&size) + 2);
            let path = home_relative(&entry.path.display(), home);
            let kept = review
                .plans
                .iter()
                .any(|plan| plan.keep_path.as_ref() == Some(&entry.path));
            let size = if kept { "kept".into() } else { size };
            lines.push(spread(
                vec![theme.span(Role::Text, &truncate_middle(&path, room, glyphs.ellipsis))],
                vec![theme.span(Role::Dim, &size)],
                wide,
                glyphs.ellipsis,
            ));
        }
        if entries.len() > LISTED {
            let more = group_digits((entries.len() - LISTED) as u64);
            lines.push(text(Role::Warn, &format!("and {more} more"), theme));
        }
    }
    let expires = review
        .plans
        .iter()
        .filter_map(|plan| Timestamp::parse_iso(&plan.expires_at))
        .min();
    if let Some(expires) = expires {
        let minutes = expires.millis().saturating_sub(now.millis()).max(0) / 60_000;
        if minutes < 10 {
            lines.push(Line::default());
            let note = if minutes == 0 {
                "This review expires in under a minute.".into()
            } else {
                format!("This review expires in {minutes} min.")
            };
            lines.push(text(Role::Warn, &note, theme));
        }
    }

    let mut pinned = Vec::new();
    let mut hints: Vec<Hint> = Vec::new();
    if review.plans.is_empty() {
        hints.push(("Esc", "Close"));
    } else if irreversible {
        pinned = vec![
            text(Role::Text, "Type yes to continue.", theme),
            field(&review.typed, width, theme),
        ];
        hints.extend([("Enter", "Continue"), ("Esc", "Cancel")]);
    } else {
        hints.push(("y", "Continue"));
        if review.alternatives.len() > 1 {
            hints.push(("o", "Do something else"));
        }
        hints.push(("Esc", "Cancel"));
    }
    let title = match review.operation() {
        Some(operation) => operation_label(operation),
        None => "Review",
    };
    (
        Dialog {
            title,
            lines,
            pinned,
            scroll: review.scroll,
        },
        hints,
    )
}

fn destination_dialog<'a>(
    state: &DestinationDialog,
    wide: usize,
    width: usize,
    theme: Theme,
) -> (Dialog<'a>, Vec<Hint>) {
    let permanent = state.answer.disposition == SourceDisposition::Permanent;
    debug_assert!(needs_destination(state.operation));
    let explanation = if state.operation == ActionOperation::Move {
        "Type a directory on another disk. The copy is checked before the original is touched. ~/ is your home."
    } else {
        "Type the directory for the archive, or leave it empty to put it next to the original. The archive is checked before the original is touched."
    };
    let mut lines = if permanent {
        marked(
            Role::Danger,
            theme.glyphs.warn,
            Role::Danger,
            "The original is then deleted. This cannot be undone.",
            wide,
            theme,
        )
    } else {
        marked(
            Role::Ok,
            theme.glyphs.ok,
            Role::Text,
            "The original then goes to Trash. You can undo that.",
            wide,
            theme,
        )
    };
    lines.extend([Line::default(), text(Role::Dim, explanation, theme)]);
    let mut pinned = Vec::new();
    if let Some(error) = &state.error {
        pinned.push(text(Role::Warn, error, theme));
    }
    pinned.push(field(&state.answer.text, width, theme));
    let hints = vec![
        ("Enter", "Review"),
        (
            "Tab",
            if permanent {
                "Keep it in Trash"
            } else {
                "Delete the original"
            },
        ),
        ("Esc", "Cancel"),
    ];
    (
        Dialog {
            title: operation_label(state.operation),
            lines,
            pinned,
            scroll: 0,
        },
        hints,
    )
}

fn unfinished(journal_id: &str, wide: usize, state: &AppState, theme: Theme) -> Vec<Line<'static>> {
    let records = &state.history.records;
    let record = records.iter().find(|record| record.id == journal_id);
    record
        .iter()
        .flat_map(|record| &record.items)
        .filter(|item| item.outcome != ItemOutcome::Completed)
        .filter_map(|item| Some((base_name(&item.path), item.message.as_ref()?)))
        .take(NAMED)
        .flat_map(|(name, message)| {
            let text = format!("{name}: {message}");
            let mark = theme.glyphs.problem;
            marked(Role::Warn, mark, Role::Text, &text, wide, theme)
        })
        .collect()
}

fn problem(message: &str, advice: &str, theme: Theme) -> Vec<Line<'static>> {
    vec![
        text(Role::Text, message, theme),
        Line::default(),
        text(Role::Warn, advice, theme),
    ]
}

fn applied<'a>(
    outcomes: &[ApplyOutcome],
    scroll: usize,
    wide: usize,
    context: &ViewContext<'_>,
) -> (Dialog<'a>, Vec<Hint>) {
    let ViewContext { state, theme, .. } = *context;
    let glyphs = theme.glyphs;
    let mut done: Vec<(&ActionResult, Reversibility)> = Vec::new();
    let mut change = Some(0i128);
    let mut notes: Vec<&str> = Vec::new();
    let mut stopped = Vec::new();
    for outcome in outcomes {
        match outcome {
            ApplyOutcome::Applied {
                plan,
                result,
                observed_free_space_change,
                notes: more,
            } => {
                done.push((result, plan.reversibility));
                change = change
                    .zip(*observed_free_space_change)
                    .map(|(sum, change)| sum.saturating_add(change));
                for note in more {
                    if !notes.contains(&note.as_str()) {
                        notes.push(note);
                    }
                }
            }
            ApplyOutcome::Refused(failure) => stopped.push((true, failure.message.as_str())),
            ApplyOutcome::Unavailable(capability) => {
                stopped.push((false, capability.explanation.as_str()))
            }
        }
    }
    let advice =
        "Open History to check whether any item was changed or needs recovery before trying again.";
    if done.is_empty() {
        let refused = stopped.iter().any(|(refused, _)| *refused);
        let mut lines = Vec::new();
        for (_, message) in &stopped {
            lines.push(text(Role::Text, message, theme));
        }
        if refused {
            lines.extend([Line::default(), text(Role::Warn, advice, theme)]);
        }
        let title = if refused {
            "Apply did not complete"
        } else {
            "Cannot apply"
        };
        return (
            Dialog {
                title,
                lines,
                scroll,
                ..Dialog::default()
            },
            close(),
        );
    }

    let sum = |part: fn(&ActionResult) -> u64| {
        done.iter()
            .map(|(result, _)| part(result))
            .fold(0, u64::saturating_add)
    };
    let uncertain = done
        .iter()
        .any(|(result, _)| result.state == ActionState::Uncertain);
    let complete = stopped.is_empty()
        && done
            .iter()
            .all(|(result, _)| result.state == ActionState::Complete);
    let title = match (uncertain, complete) {
        (true, _) => "Applied with uncertainty",
        (false, true) => "Done",
        (false, false) => "Partly done",
    };
    let (role, mark) = if complete {
        (Role::Ok, glyphs.ok)
    } else {
        (Role::Warn, glyphs.warn)
    };
    let mut first = Line::from(vec![theme.span(role, mark), " ".into()]);
    first.spans.extend(counts(
        sum(|result| result.completed),
        sum(|result| result.skipped),
        sum(|result| result.failed),
        theme,
    ));
    let selected = done.iter().try_fold(0u64, |sum, (result, _)| {
        result.selected_bytes.map(|bytes| sum.saturating_add(bytes))
    });
    let moved = sum(|result| result.bytes_moved_to_trash);
    let mut lines = vec![first, Line::default()];
    let mut add = |label: &str, role: Role, value: &str| {
        lines.extend(labelled(label, role, value, LABEL, wide, theme))
    };
    add(
        "Selected",
        Role::Text,
        &selected.map_or_else(
            || "unknown".into(),
            |bytes| format_bytes(bytes, state.units),
        ),
    );
    add(
        "Moved to Trash",
        Role::Text,
        &format_bytes(moved, state.units),
    );
    match change {
        Some(change) => add(
            "Free space",
            Role::Text,
            &format!("{} observed", signed_bytes(change, state.units)),
        ),
        None => add(
            "Free space",
            Role::Quiet,
            "could not be read before and after",
        ),
    }
    let undo = if uncertain {
        (Role::Warn, "check History: the outcome is uncertain")
    } else if done.iter().any(|(result, _)| result.undo_available) {
        (Role::Text, "in the History tab, press u")
    } else if done
        .iter()
        .all(|(_, reversibility)| *reversibility == Reversibility::Irreversible)
    {
        (Role::Quiet, "not possible")
    } else {
        (Role::Quiet, "nothing to put back")
    };
    add("Undo", undo.0, undo.1);

    let checks = done.iter().flat_map(|(result, _)| &result.verification);
    let checks: Vec<_> = checks
        .filter(|check| check.outcome != VerificationOutcome::Passed)
        .collect();
    let left: Vec<_> = done
        .iter()
        .flat_map(|(result, _)| unfinished(&result.journal_id, wide, state, theme))
        .collect();
    if !stopped.is_empty() || !checks.is_empty() || !left.is_empty() {
        lines.push(Line::default());
    }
    lines.extend(left);
    for (_, message) in &stopped {
        lines.extend(marked(
            Role::Danger,
            glyphs.problem,
            Role::Text,
            message,
            wide,
            theme,
        ));
    }
    if stopped.iter().any(|(refused, _)| *refused) {
        lines.push(text(Role::Warn, advice, theme));
    }
    for check in checks {
        let (role, mark) = match check.outcome {
            VerificationOutcome::Failed => (Role::Danger, glyphs.problem),
            _ => (Role::Quiet, "?"),
        };
        lines.extend(marked(role, mark, Role::Text, &check.detail, wide, theme));
    }
    if !notes.is_empty() {
        lines.push(Line::default());
        for note in notes {
            lines.push(text(Role::Dim, note, theme));
        }
    }
    lines.push(Line::default());
    for (result, _) in &done {
        lines.push(text(
            Role::Quiet,
            &format!("Record {}", result.journal_id),
            theme,
        ));
    }
    (
        Dialog {
            title,
            lines,
            scroll,
            ..Dialog::default()
        },
        close(),
    )
}

fn undo_confirm<'a>(
    record: &JournalRecord,
    wide: usize,
    context: &ViewContext<'_>,
) -> (Dialog<'a>, Vec<Hint>) {
    let theme = context.theme;
    let omitted = record.items_omitted.unwrap_or(0) > 0;
    let count = if omitted {
        record.completed
    } else {
        record
            .items
            .iter()
            .filter(|item| item.outcome == ItemOutcome::Completed && item.destination.is_some())
            .count() as u64
    };
    let places = if count == 1 { "it was" } else { "they were" };
    let up_to = if omitted { "up to " } else { "" };
    let question = format!(
        "Put {up_to}{} back where {places}?",
        plural(count, "item", "items")
    );
    let mut lines = vec![
        text(Role::Bright, &question, theme),
        text(
            Role::Dim,
            "Each item leaves Trash for its original place. If something else is there now, it is left alone and that item stays in Trash.",
            theme,
        ),
        Line::default(),
    ];
    let what = operation_text(&record.operation);
    let when = relative_age(started(record), context.now.millis());
    lines.push(text(Role::Text, &format!("{what} {when}"), theme));
    for item in record.items.iter().take(NAMED) {
        let path = home_relative(&item.path.display(), context.home);
        lines.push(text(
            Role::Text,
            &truncate_middle(&path, wide, theme.glyphs.ellipsis),
            theme,
        ));
    }
    let more = count.saturating_sub(NAMED as u64);
    if more > 0 {
        lines.push(text(
            Role::Dim,
            &format!("and {} more", group_digits(more)),
            theme,
        ));
    }
    let hints = vec![("y", "Put back"), ("Esc", "Cancel")];
    (
        Dialog {
            title: "Undo",
            lines,
            ..Dialog::default()
        },
        hints,
    )
}

fn undone<'a>(
    outcome: &UndoOutcome,
    wide: usize,
    context: &ViewContext<'_>,
) -> (Dialog<'a>, Vec<Hint>) {
    let ViewContext { state, theme, .. } = *context;
    let (title, lines) = match outcome {
        UndoOutcome::Refused(failure) => (
            "Restore did not complete",
            problem(
                &failure.message,
                "Open History to check the recorded outcomes before trying again.",
                theme,
            ),
        ),
        UndoOutcome::Unavailable(capability) => (
            "Cannot restore",
            vec![text(Role::Text, &capability.explanation, theme)],
        ),
        UndoOutcome::Restored { result, notes, .. } => {
            let (title, role, mark) = match result.state {
                ActionState::Complete => ("Restored", Role::Ok, theme.glyphs.ok),
                ActionState::Partial if result.completed == 0 => {
                    ("Nothing was restored", Role::Warn, theme.glyphs.warn)
                }
                ActionState::Partial => ("Partly restored", Role::Warn, theme.glyphs.warn),
                ActionState::Uncertain => ("Restore uncertain", Role::Danger, theme.glyphs.warn),
            };
            let mut first = Line::from(vec![theme.span(role, mark), " ".into()]);
            first.spans.extend(counts(
                result.completed,
                result.skipped,
                result.failed,
                theme,
            ));
            let size = result.selected_bytes.map_or_else(
                || "unknown".into(),
                |bytes| format_bytes(bytes, state.units),
            );
            let mut lines = vec![first, Line::default()];
            lines.extend(unfinished(&result.journal_id, wide, state, theme));
            if result.completed > 0 {
                let label = if result.state == ActionState::Complete {
                    "Put back"
                } else {
                    "Selected"
                };
                lines.extend(labelled(label, Role::Text, &size, LABEL, wide, theme));
            }
            for note in notes {
                lines.extend([Line::default(), text(Role::Dim, note, theme)]);
            }
            lines.extend([
                Line::default(),
                text(Role::Quiet, &format!("Record {}", result.journal_id), theme),
            ]);
            (title, lines)
        }
    };
    (
        Dialog {
            title,
            lines,
            ..Dialog::default()
        },
        close(),
    )
}

fn refused<'a>(
    title: &'a str,
    failure: &OperationFailure,
    wide: usize,
    theme: Theme,
) -> (Dialog<'a>, Vec<Hint>) {
    let mut lines = vec![text(Role::Text, &failure.message, theme)];
    for (key, value) in failure.details.iter().flatten() {
        lines.extend(labelled(key, Role::Dim, value, LABEL, wide, theme));
    }
    lines.extend([
        Line::default(),
        text(Role::Dim, "No plan was applied.", theme),
    ]);
    (
        Dialog {
            title,
            lines,
            ..Dialog::default()
        },
        close(),
    )
}

fn finding_dialog<'a>(
    finding: &'a Finding,
    scroll: usize,
    wide: usize,
    context: &ViewContext<'_>,
) -> (Dialog<'a>, Vec<Hint>) {
    let shown = Dialog {
        title: &finding.title,
        lines: full_lines(finding, context, wide),
        scroll,
        ..Dialog::default()
    };
    let mut hints = close();
    if is_actionable(finding) {
        hints.insert(0, ("c", "Clean up"));
    }
    (shown, hints)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::DestinationAnswer;
    use crate::views::fixtures::*;
    use disktop_core::domain::actions::{ActionPlan, VerificationCheck, VerificationKind};
    use disktop_core::domain::errors::OperationFailureCode;
    use disktop_core::domain::managers::{
        ManagerActionId, ManagerAdapterId, ManagerCommand, ManagerPreview, ManagerPrivilege,
        ManagerScope,
    };
    use disktop_core::domain::models::CapabilityStatus;
    use disktop_core::domain::paths::RawPath;
    use disktop_core::ports::scan::EntrySort;

    fn reading(dialog: State, size: (u16, u16)) -> String {
        let mut state = with_dialog(dialog);
        let mut all = String::new();
        for scroll in 0..200 {
            match state.dialog.as_mut().unwrap() {
                State::Review(review) => review.scroll = scroll,
                State::Applied { scroll: at, .. } | State::Finding { scroll: at, .. } => {
                    *at = scroll
                }
                _ => {}
            }
            let (buf, screen) = render(&state, size, themes()[0]);
            all.push_str(&rows(&buf).join("\n"));
            if scroll >= screen.max_scroll {
                break;
            }
        }
        all
    }

    fn many() -> ActionPlan {
        ActionPlan {
            exact_item_count: Some(14),
            entries: Some(
                (0..14)
                    .map(|index| planned(&format!("{HOME}/projects/build-{index}"), 1 << 30))
                    .collect(),
            ),
            ..plan()
        }
    }

    fn moved(disposition: SourceDisposition) -> ActionPlan {
        ActionPlan {
            operation: ActionOperation::Move,
            destination: Some(RawPath::from_utf8("/mnt/backup")),
            source_disposition: Some(disposition),
            ..plan()
        }
    }

    fn managed(commands: usize) -> ActionPlan {
        ActionPlan {
            operation: ActionOperation::Manager,
            permission: ActionPermission::ManagerPrivilege,
            reversibility: Reversibility::Irreversible,
            scope_summary: "disabled snap revisions".into(),
            exact_item_count: Some(commands as u64),
            entries: None,
            manager: Some(ManagerScope {
                action: ManagerActionId::SnapRemoveDisabled,
                adapter: ManagerAdapterId::Snap,
                privilege: ManagerPrivilege::Root,
                parameters: Default::default(),
                items: Vec::new(),
                commands: (0..commands)
                    .map(|index| ManagerCommand {
                        tool: "snap".into(),
                        arguments: vec!["remove".into(), format!("app{index}")],
                    })
                    .collect(),
                per_item: true,
                count: ManagerCount::Exact(commands as u64),
                estimated_bytes: None,
                preview: ManagerPreview::Listed,
            }),
            ..plan()
        }
    }

    fn done(state: ActionState) -> ApplyOutcome {
        ApplyOutcome::Applied {
            plan: plan(),
            result: result(state),
            observed_free_space_change: Some(0),
            notes: vec!["Trash still holds these bytes. Empty it to get the space back.".into()],
        }
    }

    fn failure(message: &str) -> OperationFailure {
        OperationFailure::new(OperationFailureCode::ChangedTarget, message)
    }

    #[test]
    fn every_dialog_fits_every_terminal() {
        let destination = |answer, error: Option<&str>| {
            State::Destination(DestinationDialog {
                operation: ActionOperation::Move,
                answer,
                targets: Vec::new(),
                alternatives: Vec::new(),
                error: error.map(Into::into),
            })
        };
        let mut finding = findings().remove(0);
        finding.evidence = (0..30)
            .map(|index| {
                format!("Evidence number {index} that is long enough to wrap on a small terminal.")
            })
            .collect();
        for (name, dialog) in [
            ("sort", State::Picker(Picker::sort(EntrySort::Allocated))),
            (
                "operation",
                State::Picker(Picker::operation(review(vec![plan()]))),
            ),
            ("review", State::Review(review(vec![plan()]))),
            ("review many", State::Review(review(vec![many()]))),
            ("irreversible", State::Review(review(vec![permanent()]))),
            ("manager", State::Review(review(vec![managed(7)]))),
            (
                "destination",
                destination(DestinationAnswer::default(), None),
            ),
            (
                "destination refused",
                destination(
                    DestinationAnswer {
                        text: "/mnt/backup/a/very/long/path/that/does/not/fit/the/field/at/all/end"
                            .into(),
                        disposition: SourceDisposition::Permanent,
                    },
                    Some("That directory is on the same disk."),
                ),
            ),
            (
                "applied",
                State::Applied {
                    outcomes: vec![done(ActionState::Complete)],
                    scroll: 0,
                },
            ),
            (
                "applied partly",
                State::Applied {
                    outcomes: vec![
                        done(ActionState::Partial),
                        ApplyOutcome::Refused(failure("It changed since the review.")),
                    ],
                    scroll: 0,
                },
            ),
            (
                "undo",
                State::UndoConfirm {
                    record: records().remove(0),
                },
            ),
            (
                "undone",
                State::Undone {
                    outcome: UndoOutcome::Restored {
                        record: records().remove(0),
                        result: result(ActionState::Complete),
                        notes: Vec::new(),
                    },
                },
            ),
            (
                "refused",
                State::Refused {
                    title: "Cannot clean up".into(),
                    failure: failure("/ cannot be cleaned up."),
                },
            ),
            (
                "unavailable",
                State::Unavailable {
                    title: "Cannot clean up".into(),
                    capability: capability(CapabilityStatus::MissingTool, "snap is not installed."),
                },
            ),
            ("finding", State::Finding { finding, scroll: 0 }),
        ] {
            check_everywhere(name, &with_dialog(dialog));
        }
    }

    #[test]
    fn a_reversible_review_says_what_happens_and_takes_one_key() {
        let screen = shown(&with_dialog(State::Review(review(vec![plan()]))), (80, 24));
        for expected in [
            "Move 1 item, 18.4 GiB, to Trash.",
            "~/projects/node_modules",
            "You can undo this from the History tab.",
            "y Continue",
        ] {
            assert!(screen.contains(expected), "{expected}\n{screen}");
        }
        assert!(!screen.contains("Type yes"));
    }

    #[test]
    fn an_irreversible_review_needs_the_word_and_offers_no_swallowed_key() {
        let screen = shown(
            &with_dialog(State::Review(review(vec![permanent()]))),
            (80, 24),
        );
        assert!(
            screen.contains("This cannot be undone.") && screen.contains("Type yes to continue."),
            "{screen}"
        );
        assert!(
            !screen.contains("Do something else") && !screen.contains("y Continue"),
            "{screen}"
        );
    }

    #[test]
    fn every_warning_of_a_review_can_be_read_at_the_smallest_size() {
        let warnings: Vec<String> = (0..12)
            .map(|index| format!("warning-{index} and some more words that need room"))
            .collect();
        let review = review(vec![ActionPlan {
            warnings: warnings.clone(),
            ..many()
        }]);
        let first = shown(&with_dialog(State::Review(review.clone())), REVIEW_MINIMUM);
        assert!(first.contains("more below"), "{first}");
        let all = reading(State::Review(review), REVIEW_MINIMUM);
        for index in 0..12 {
            assert!(all.contains(&format!("warning-{index} ")), "{index}");
            assert!(all.contains(&format!("build-{index} ")), "{index}");
        }
    }

    #[test]
    fn the_scroll_limit_is_reported_so_the_offset_can_be_held_inside_it() {
        let finding = |scroll| {
            let mut finding = findings().remove(0);
            finding.evidence = (0..60).map(|index| format!("line {index}")).collect();
            with_dialog(State::Finding { finding, scroll })
        };
        let (last, screen) = render(&finding(10_000), (80, 24), themes()[0]);
        assert!(screen.max_scroll > 0 && screen.max_scroll < 100);
        let (held, _) = render(&finding(screen.max_scroll), (80, 24), themes()[0]);
        assert_eq!(last, held);
        let (above, _) = render(&finding(screen.max_scroll - 1), (80, 24), themes()[0]);
        assert_ne!(last, above);
    }

    #[test]
    fn a_review_too_small_to_read_offers_no_confirmation() {
        for plans in [vec![plan()], vec![permanent()]] {
            let screen = shown(&with_dialog(State::Review(review(plans))), (40, 10));
            assert!(screen.contains("larger"), "{screen}");
            assert!(
                !screen.contains("Type yes") && !screen.contains("y Continue"),
                "{screen}"
            );
        }
        assert!(review_fits(60, 20) && !review_fits(59, 20) && !review_fits(60, 19));
    }

    #[test]
    fn every_command_of_a_manager_review_is_counted_and_listed() {
        let all = reading(State::Review(review(vec![managed(7)])), (80, 24));
        assert!(all.contains("7 commands run:"), "{all}");
        for index in 0..7 {
            assert!(
                all.contains(&format!("$ sudo snap remove app{index}")),
                "{all}"
            );
        }
        assert!(all.contains("administrator rights"));
    }

    #[test]
    fn the_summary_names_the_action_the_count_and_the_size() {
        let of = |plan| change_summary(&review(vec![plan]), Units::Iec, HOME);
        let two = change_summary(&review(vec![plan(), plan()]), Units::Iec, HOME);
        assert_eq!(two, "Move 2 items, 36.8 GiB, to Trash.");
        for (plan, expected) in [
            (plan(), "Move 1 item, 18.4 GiB, to Trash."),
            (permanent(), "Delete 1 item, 18.4 GiB, permanently."),
            (
                moved(SourceDisposition::Trash),
                "Copy 1 item, 18.4 GiB, to /mnt/backup. The original then goes to Trash.",
            ),
            (
                moved(SourceDisposition::Permanent),
                "Copy 1 item, 18.4 GiB, to /mnt/backup. The original is then deleted.",
            ),
            (
                ActionPlan {
                    selected_bytes: None,
                    ..managed(7)
                },
                "Clean disabled snap revisions: 7 items, size unknown.",
            ),
            (
                ActionPlan {
                    operation: ActionOperation::DedupHardlink,
                    exact_item_count: Some(2),
                    ..plan()
                },
                "Replace 1 item, 18.4 GiB, with a link to the copy that is kept.",
            ),
        ] {
            assert_eq!(of(plan), expected);
        }
    }

    #[test]
    fn a_result_keeps_its_three_numbers_apart_and_says_what_failed() {
        let failed = ApplyOutcome::Applied {
            plan: plan(),
            result: ActionResult {
                failed: 2,
                verification: vec![VerificationCheck {
                    check: VerificationKind::SourceDisposed,
                    outcome: VerificationOutcome::Failed,
                    detail: "The original is still there.".into(),
                }],
                ..result(ActionState::Partial)
            },
            observed_free_space_change: None,
            notes: Vec::new(),
        };
        for (outcomes, expected) in [
            (
                vec![done(ActionState::Complete)],
                vec![
                    "Done",
                    "Selected        18.4 GiB",
                    "Moved to Trash  18.4 GiB",
                    "Free space      +0 B observed",
                    "press u",
                ],
            ),
            (
                vec![failed],
                vec![
                    "Partly done",
                    ", 2 failed",
                    "could not be read",
                    "The original is still there.",
                ],
            ),
            (
                vec![done(ActionState::Uncertain)],
                vec!["Applied with uncertainty", "check History"],
            ),
            (
                vec![
                    done(ActionState::Complete),
                    ApplyOutcome::Refused(failure("It changed.")),
                ],
                vec!["Partly done", "It changed.", "Open History"],
            ),
            (
                vec![ApplyOutcome::Refused(failure("It changed."))],
                vec!["Apply did not complete", "Open History"],
            ),
        ] {
            let all = reading(
                State::Applied {
                    outcomes,
                    scroll: 0,
                },
                (80, 24),
            );
            for expected in expected {
                assert!(all.contains(expected), "{expected}\n{all}");
            }
        }
    }

    #[test]
    fn an_unfinished_undo_says_so_and_never_calls_the_selected_size_restored() {
        for (state, title) in [
            (ActionState::Partial, "Partly restored"),
            (ActionState::Uncertain, "Restore uncertain"),
        ] {
            let outcome = UndoOutcome::Restored {
                record: records().remove(0),
                result: result(state),
                notes: Vec::new(),
            };
            let screen = shown(&with_dialog(State::Undone { outcome }), (80, 24));
            for expected in [title, "Selected", "journal-20261003-0001"] {
                assert!(screen.contains(expected), "{expected}\n{screen}");
            }
            assert!(!screen.contains("Restored"), "{screen}");
        }
    }

    #[test]
    fn an_undo_that_restored_nothing_says_why() {
        let mut state = with_dialog(State::Undone {
            outcome: UndoOutcome::Restored {
                record: records().remove(0),
                result: ActionResult {
                    completed: 0,
                    skipped: 1,
                    journal_id: "journal-restore".into(),
                    ..result(ActionState::Partial)
                },
                notes: Vec::new(),
            },
        });
        let mut restore = records().remove(0);
        restore.id = "journal-restore".into();
        restore.items[0].outcome = ItemOutcome::Skipped;
        restore.items[0].message = Some("Trash no longer holds this item.".into());
        state.history.records = vec![restore];
        let screen = shown(&state, (80, 24));
        for expected in [
            "Nothing was restored",
            "node_modules: Trash no longer holds this item.",
        ] {
            assert!(screen.contains(expected), "{expected}\n{screen}");
        }
        assert!(!screen.contains("Selected"), "{screen}");
    }

    #[test]
    fn what_a_finding_is_does_not_look_like_a_warning() {
        let titled = |plan_warnings: Vec<String>, targets: &[&str]| {
            let mut review = review(vec![ActionPlan {
                warnings: plan_warnings,
                ..plan()
            }]);
            review.targets = targets
                .iter()
                .map(|id| PlanTarget::Finding { id: (*id).into() })
                .collect();
            shown(&with_dialog(State::Review(review)), (100, 40))
        };
        let fact = findings()[1].evidence[0].clone();
        let one = titled(
            vec![fact.clone(), "This data is in use.".into()],
            &["caches.language:pip"],
        );
        assert!(
            one.contains(&fact) && !one.contains(&format!("▲ {fact}")),
            "{one}"
        );
        assert!(one.contains("▲ This data is in use."), "{one}");
        let two = titled(
            vec![fact.clone()],
            &["caches.language:pip", "dev.artifacts:node-modules"],
        );
        assert!(
            two.contains(&format!("pip download cache: {fact}")),
            "{two}"
        );
    }

    #[test]
    fn a_long_destination_keeps_its_end_and_what_happens_to_the_source_in_view() {
        for size in [(80, 24), (40, 10)] {
            let dialog = State::Destination(DestinationDialog {
                operation: ActionOperation::Move,
                answer: DestinationAnswer {
                    text: format!("/mnt/{}end", "very-long-directory-name/".repeat(8)),
                    disposition: SourceDisposition::Permanent,
                },
                targets: Vec::new(),
                alternatives: Vec::new(),
                error: None,
            });
            let screen = shown(&with_dialog(dialog), size);
            assert!(screen.contains("name/end▏"), "{screen}");
            assert!(screen.contains("deleted"), "{screen}");
        }
    }

    #[test]
    fn an_undo_counts_the_items_a_shortened_page_left_out() {
        let mut record = records().remove(0);
        record.completed = 5000;
        record.items_omitted = Some(4999);
        let screen = shown(&with_dialog(State::UndoConfirm { record }), (80, 24));
        assert!(
            screen.contains("Put up to 5,000 items back where they were?"),
            "{screen}"
        );
    }
}
