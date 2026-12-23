use disktop_core::domain::sizes::{Units, format_bytes};
use disktop_core::domain::time::Timestamp;
use disktop_core::ports::actions::{ItemOutcome, JournalItem, JournalRecord, JournalState};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use crate::text::{
    cell_width, local_date_time, pad_end, pad_start, relative_age, spread, truncate_middle, wrap,
};
use crate::theme::{Role, Theme};
use crate::views::{Drawn, Hint, ViewContext, empty_state, home_relative, paint, plural, waiting};
use crate::widgets::chrome::notice;
use crate::widgets::list::{Row, list, panes};

const WHEN: usize = 10;
const RESULT: usize = 11;
const SIZE: usize = 10;
const UNDO: usize = 6;

fn put_back(item: &JournalItem, record: &JournalRecord, newest_first: &[JournalRecord]) -> bool {
    newest_first
        .iter()
        .take_while(|later| later.id != record.id)
        .filter(|later| later.operation == "restore")
        .flat_map(|later| &later.items)
        .any(|restored| {
            restored.outcome == ItemOutcome::Completed && restored.destination == item.destination
        })
}

pub fn can_undo(record: &JournalRecord, newest_first: &[JournalRecord]) -> bool {
    matches!(
        record.operation.as_str(),
        "trash" | "copy-move" | "compress"
    ) && matches!(record.state, JournalState::Complete | JournalState::Partial)
        && (record.items_omitted.unwrap_or(0) > 0
            || record.items.iter().any(|item| {
                item.outcome == ItemOutcome::Completed
                    && item.destination.is_some()
                    && !put_back(item, record, newest_first)
            }))
}

pub fn operation_text(operation: &str) -> &str {
    match operation {
        "trash" => "Moved to Trash",
        "erase" => "Deleted",
        "empty-trash" => "Emptied Trash",
        "restore" => "Restored",
        "copy-move" => "Moved",
        "compress" => "Compressed",
        "dedup-hardlink" => "Hardlinked",
        "manager" => "Cleaned with",
        other => other,
    }
}

pub fn started(record: &JournalRecord) -> i64 {
    Timestamp::parse_iso(&record.started_at).map_or(0, Timestamp::millis)
}

fn subject(record: &JournalRecord) -> String {
    if let Some(manager) = &record.manager {
        return manager.adapter.clone();
    }
    let Some(first) = record.items.first() else {
        return String::new();
    };
    let shown = first.path.display();
    let name = shown
        .rsplit('/')
        .find(|part| !part.is_empty())
        .unwrap_or(&shown);
    let others = record.items.len() as u64 - 1 + record.items_omitted.unwrap_or(0);
    match others {
        0 => name.into(),
        _ => format!("{name} and {others} more"),
    }
}

fn result(record: &JournalRecord, theme: Theme) -> (Role, String) {
    let glyphs = theme.glyphs;
    match record.state {
        JournalState::Complete => (Role::Ok, format!("{} done", glyphs.ok)),
        JournalState::Partial => (Role::Warn, format!("{} partly", glyphs.warn)),
        JournalState::Uncertain => (Role::Danger, format!("{} not sure", glyphs.problem)),
        JournalState::InProgress => (Role::Dim, "  running".into()),
    }
}

pub fn draw(buf: &mut Buffer, area: Rect, context: &ViewContext<'_>) -> Drawn {
    let ViewContext { state, theme, .. } = *context;
    let history = &state.history;
    let hints: Vec<Hint> = vec![("r", "Refresh"), ("?", "Help")];
    if !history.loaded || history.records.is_empty() {
        let reading = format!("Reading what was changed{}", waiting(theme));
        let lines = match &history.failure {
            Some(failure) => [
                (Role::Danger, failure.as_str()),
                (Role::Dim, "Press r to try again."),
            ],
            None if history.loaded => [
                (Role::Bright, "No action has been applied yet"),
                (
                    Role::Dim,
                    "Everything Disktop changes is written down here first, with what happened to each item. What it moves to Trash can be put back from this page.",
                ),
            ],
            None => [(Role::Bright, reading.as_str()), (Role::Dim, "")],
        };
        empty_state(buf, area, &lines, theme);
        return Drawn {
            hints,
            ..Drawn::default()
        };
    }

    let panes = panes(area);
    let selected = history.selected.min(history.records.len() - 1);
    let drawn = list(
        buf,
        panes.list,
        history.records.len(),
        Some(selected),
        context.offset,
        theme,
        |index, width| Row::Item(record_row(&history.records[index], width, context)),
    );
    let current = &history.records[selected];
    if let Some(detail) = panes.detail {
        paint(buf, detail, detail_lines(current, detail, context), theme);
    }

    let hints = if can_undo(current, &history.records) {
        vec![("u", "Undo"), ("r", "Refresh"), ("?", "Help")]
    } else {
        hints
    };
    let mut text = plural(history.records.len() as u64, "action", "actions");
    if history.next_cursor.is_some() {
        text.push_str(" shown, older ones follow");
    }
    text.push('.');
    let role = if history.reconciled > 0 {
        text.push_str(&format!(
            " {} interrupted and checked just now.",
            plural(history.reconciled, "action was", "actions were")
        ));
        Role::Warn
    } else {
        Role::Dim
    };
    Drawn {
        hits: drawn.hits,
        hints,
        status: Some(notice(role, &text, theme)),
        offset: drawn.offset,
        rows: usize::from(panes.list.height),
        ..Drawn::default()
    }
}

fn record_row(record: &JournalRecord, width: usize, context: &ViewContext<'_>) -> Line<'static> {
    let ViewContext {
        state, theme, now, ..
    } = *context;
    let mark = theme.glyphs.ellipsis;
    let roomy = width >= 56;
    let (when, outcome) = if roomy { (WHEN, RESULT) } else { (WHEN, 2) };
    let sized = if roomy { SIZE + 2 } else { 0 };
    let room = width.saturating_sub(when + 2 + outcome + sized + UNDO);
    let age = relative_age(started(record), now.millis());
    let what = format!("{} {}", operation_text(&record.operation), subject(record));
    let (role, result) = result(record, theme);
    let result = if roomy {
        result
    } else {
        result.chars().take(1).collect()
    };
    let mut spans = vec![
        theme.span(Role::Dim, &pad_end(&age, when, mark)),
        theme.span(Role::Text, &pad_end(what.trim_end(), room, mark)),
        Span::raw("  "),
        theme.span(role, &pad_end(&result, outcome, mark)),
    ];
    if roomy {
        let (role, text) = match record.selected_bytes {
            Some(bytes) => (Role::Text, format_bytes(bytes, state.units)),
            None => (Role::Quiet, "unknown".into()),
        };
        spans.push(theme.span(role, &pad_start(&text, SIZE, mark)));
        spans.push(Span::raw("  "));
    }
    if can_undo(record, &state.history.records) {
        spans.push(theme.span(Role::Bright, "u"));
        spans.push(theme.span(Role::Dim, " Undo"));
    }
    Line::from(spans)
}

pub fn signed_bytes(change: i128, units: Units) -> String {
    let sign = if change < 0 { "-" } else { "+" };
    let size = u64::try_from(change.unsigned_abs()).unwrap_or(u64::MAX);
    format!("{sign}{}", format_bytes(size, units))
}

pub fn counts(completed: u64, skipped: u64, failed: u64, theme: Theme) -> Vec<Span<'static>> {
    let mut spans = vec![theme.span(
        Role::Text,
        &format!("{} done", plural(completed, "item", "items")),
    )];
    for (count, role, word) in [
        (skipped, Role::Warn, "skipped"),
        (failed, Role::Danger, "failed"),
    ] {
        if count > 0 {
            spans.push(theme.span(
                role,
                &format!(", {} {word}", crate::text::group_digits(count)),
            ));
        }
    }
    spans
}

fn detail_lines(
    record: &JournalRecord,
    area: Rect,
    context: &ViewContext<'_>,
) -> Vec<Line<'static>> {
    let ViewContext {
        state, theme, home, ..
    } = *context;
    let (width, height) = (usize::from(area.width), usize::from(area.height));
    let mark = theme.glyphs.ellipsis;
    let roomy = height >= 12;
    let mut lines = vec![spread(
        vec![theme.span(Role::Bright, local_date_time(started(record)).as_str())],
        counts(record.completed, record.skipped, record.failed, theme),
        width,
        mark,
    )];
    let change = record
        .free_bytes_before
        .zip(record.free_bytes_after)
        .map(|(before, after)| signed_bytes(i128::from(after) - i128::from(before), state.units));
    let mut facts = Vec::new();
    if record.bytes_moved_to_trash > 0 {
        facts.push(format!(
            "{} went to Trash",
            format_bytes(record.bytes_moved_to_trash, state.units)
        ));
    }
    facts.extend(change.map(|change| format!("free space changed by {change}")));
    if !facts.is_empty() {
        let mut text = facts.join(", ") + ".";
        if text.starts_with('f') {
            text.replace_range(..1, "F");
        }
        lines.extend(
            wrap(&text, width)
                .iter()
                .map(|text| Line::from(theme.span(Role::Dim, text))),
        );
    }
    if record.state == JournalState::Uncertain {
        let text = "Interrupted before its last item was recorded; undo is refused until that item can be judged.";
        lines.extend(
            wrap(text, width)
                .iter()
                .map(|text| Line::from(theme.span(Role::Danger, text))),
        );
    }
    if roomy {
        lines.push(Line::default());
    }
    for command in record.manager.iter().flat_map(|manager| &manager.commands) {
        let text = format!("$ {} {}", command.tool, command.arguments.join(" "));
        let ended = match command.exit_code {
            Some(0) => "ok".into(),
            Some(code) => format!("exit {code}"),
            None => command.state.as_str().to_owned(),
        };
        let room = width.saturating_sub(cell_width(&ended) + 2);
        lines.push(spread(
            vec![theme.span(Role::Text, &truncate_middle(&text, room, mark))],
            vec![theme.span(Role::Dim, &ended)],
            width,
            mark,
        ));
    }
    let omitted = record.items_omitted.unwrap_or(0);
    let tail = if roomy { 2 } else { 0 };
    let room = height.saturating_sub(lines.len() + tail);
    let listed = if record.items.len() > room || omitted > 0 {
        room.saturating_sub(1)
    } else {
        room
    };
    for item in record.items.iter().take(listed) {
        let (role, glyph) = match item.outcome {
            ItemOutcome::Completed => (Role::Ok, theme.glyphs.ok),
            ItemOutcome::Skipped | ItemOutcome::InProgress => (Role::Warn, "-"),
            ItemOutcome::Failed | ItemOutcome::Uncertain => (Role::Danger, theme.glyphs.problem),
        };
        let note = item
            .message
            .as_ref()
            .map_or_else(String::new, |message| format!("  {message}"));
        let room = width.saturating_sub(2 + cell_width(&note)).max(width / 2);
        let path = home_relative(&item.path.display(), home);
        lines.push(Line::from(vec![
            theme.span(role, glyph),
            Span::raw(" "),
            theme.span(
                Role::Text,
                &truncate_middle(&path, room.saturating_sub(2), mark),
            ),
            theme.span(Role::Dim, &note),
        ]));
    }
    let more = record.items.len().saturating_sub(listed) as u64 + omitted;
    if more > 0 && room > 0 {
        let text = format!("and {} more", crate::text::group_digits(more));
        lines.push(Line::from(theme.span(Role::Quiet, &text)));
    }
    if roomy {
        lines.push(Line::default());
        lines.push(Line::from(
            theme.span(Role::Quiet, &format!("Record {}", record.id)),
        ));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::Tab;
    use crate::views::fixtures::*;

    #[test]
    fn every_history_page_fits_every_terminal() {
        check_everywhere("history", &with_history());
        check_everywhere("reading", &state(Tab::History));
        let mut empty = with_history();
        empty.history.records.clear();
        check_everywhere("empty", &empty);
        assert!(shown(&empty, (80, 24)).contains("No action has been applied yet"));
        let mut failed = state(Tab::History);
        failed.history.failure = Some("The journal could not be read.".into());
        check_everywhere("failed", &failed);
        let mut interrupted = with_history();
        interrupted.history.selected = 1;
        interrupted.history.reconciled = 1;
        check_everywhere("interrupted", &interrupted);
        assert!(shown(&interrupted, (80, 24)).contains("undo is refused until"));
    }

    #[test]
    fn a_record_reads_across_in_plain_words() {
        for (size, expected) in [
            ((40, 10), "1h ago    Moved to Trash no…  ✓ u Undo"),
            ((80, 24), "✓ done       18.4 GiB  u Undo"),
        ] {
            let screen = shown(&with_history(), size);
            assert!(screen.contains(expected), "{screen}");
        }
        let screen = shown(&with_history(), (80, 24));
        assert!(screen.contains("Moved to Trash node_modules"), "{screen}");
        assert!(screen.contains("unknown"), "{screen}");
    }

    #[test]
    fn omitted_items_are_counted_rather_than_hidden() {
        let mut state = with_history();
        state.history.records[0].items_omitted = Some(499_999);
        let screen = shown(&state, (132, 43));
        assert!(screen.contains("and 499,999 more"), "{screen}");
    }

    #[test]
    fn what_was_put_back_is_not_offered_again() {
        let trashed = records().remove(0);
        let restored = |outcome| JournalRecord {
            id: "journal-restore".into(),
            operation: "restore".into(),
            items: vec![JournalItem {
                outcome,
                ..trashed.items[0].clone()
            }],
            ..trashed.clone()
        };
        let done = restored(ItemOutcome::Completed);
        let skipped = restored(ItemOutcome::Skipped);
        for (newest_first, expected) in [
            (vec![trashed.clone()], true),
            (vec![done.clone(), trashed.clone()], false),
            (vec![skipped, trashed.clone()], true),
            (vec![trashed.clone(), done.clone()], true),
        ] {
            assert_eq!(can_undo(&trashed, &newest_first), expected);
        }
        let mut state = with_history();
        state.history.records.insert(0, done);
        state.history.selected = 1;
        assert!(!shown(&state, (80, 24)).contains("Undo"));
    }

    #[test]
    fn an_age_never_touches_the_words_after_it() {
        let mut state = with_history();
        state.history.records[0].started_at = now().to_iso();
        for size in SIZES {
            let screen = shown(&state, size);
            assert!(screen.contains("just now  Moved"), "{screen}");
        }
    }

    #[test]
    fn only_a_settled_trash_action_can_be_undone() {
        let [trashed, erased] = <[JournalRecord; 2]>::try_from(records()).unwrap();
        let with = |change: fn(&mut JournalRecord)| {
            let mut record = trashed.clone();
            change(&mut record);
            record
        };
        for (record, expected) in [
            (trashed.clone(), true),
            (erased, false),
            (with(|record| record.operation = "copy-move".into()), true),
            (with(|record| record.operation = "compress".into()), true),
            (with(|record| record.operation = "restore".into()), false),
            (with(|record| record.state = JournalState::Partial), true),
            (with(|record| record.state = JournalState::Uncertain), false),
            (
                with(|record| record.state = JournalState::InProgress),
                false,
            ),
            (with(|record| record.items[0].destination = None), false),
            (
                with(|record| record.items[0].outcome = ItemOutcome::Failed),
                false,
            ),
            (
                with(|record| {
                    record.items.clear();
                    record.items_omitted = Some(1);
                }),
                true,
            ),
        ] {
            assert_eq!(can_undo(&record, &[]), expected, "{record:?}");
        }
    }
}
