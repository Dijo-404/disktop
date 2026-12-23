use ratatui::buffer::CellWidth;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use unicode_segmentation::UnicodeSegmentation;

fn grapheme_width(grapheme: &str) -> usize {
    if grapheme.starts_with(char::is_control) {
        1
    } else {
        usize::from(grapheme.cell_width())
    }
}

pub fn cell_width(text: &str) -> usize {
    text.graphemes(true).map(grapheme_width).sum()
}

pub fn slice_cells(text: &str, width: usize) -> &str {
    let mut used = 0;
    for (start, grapheme) in text.grapheme_indices(true) {
        used += grapheme_width(grapheme);
        if used > width {
            return &text[..start];
        }
    }
    text
}

fn slice_cells_from_end(text: &str, width: usize) -> &str {
    let mut used = 0;
    for (start, grapheme) in text.grapheme_indices(true).rev() {
        used += grapheme_width(grapheme);
        if used > width {
            return &text[start + grapheme.len()..];
        }
    }
    text
}

pub fn truncate(text: &str, width: usize, mark: &str) -> String {
    if cell_width(text) <= width {
        return text.to_owned();
    }
    match width.checked_sub(cell_width(mark)) {
        Some(room) if room > 0 => format!("{}{mark}", slice_cells(text, room)),
        _ => slice_cells(text, width).to_owned(),
    }
}

pub fn truncate_middle(text: &str, width: usize, mark: &str) -> String {
    if cell_width(text) <= width {
        return text.to_owned();
    }
    let room = width.saturating_sub(cell_width(mark));
    if room < 2 {
        return truncate(text, width, mark);
    }
    let head = room.div_ceil(2);
    format!(
        "{}{mark}{}",
        slice_cells(text, head),
        slice_cells_from_end(text, room - head)
    )
}

pub fn truncate_start(text: &str, width: usize, mark: &str) -> String {
    if cell_width(text) <= width {
        return text.to_owned();
    }
    match width.checked_sub(cell_width(mark)) {
        Some(room) if room > 0 => format!("{mark}{}", slice_cells_from_end(text, room)),
        _ => slice_cells_from_end(text, width).to_owned(),
    }
}

pub fn pad_end(text: &str, width: usize, mark: &str) -> String {
    let mut fitted = truncate(text, width, mark);
    fitted.push_str(&" ".repeat(width - cell_width(&fitted)));
    fitted
}

pub fn pad_start(text: &str, width: usize, mark: &str) -> String {
    let fitted = truncate(text, width, mark);
    " ".repeat(width - cell_width(&fitted)) + &fitted
}

pub fn center(text: &str, width: usize, mark: &str) -> String {
    let fitted = truncate(text, width, mark);
    let spare = width - cell_width(&fitted);
    let left = spare / 2;
    format!("{}{fitted}{}", " ".repeat(left), " ".repeat(spare - left))
}

pub fn strip_controls(text: &str) -> String {
    text.chars()
        .map(|character| match character {
            '\u{61c}'
            | '\u{200e}'
            | '\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2066}'..='\u{2069}' => '\u{fffd}',
            other if other.is_control() => '\u{fffd}',
            other => other,
        })
        .collect()
}

pub fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    if width == 0 {
        return lines;
    }
    for paragraph in text.split('\n') {
        let mut line = String::new();
        for word in paragraph.split_whitespace() {
            let gap = usize::from(!line.is_empty());
            if cell_width(&line) + gap + cell_width(word) <= width {
                if gap == 1 {
                    line.push(' ');
                }
                line.push_str(word);
                continue;
            }
            if !line.is_empty() {
                lines.push(std::mem::take(&mut line));
            }
            let mut rest = word;
            while cell_width(rest) > width {
                let head = slice_cells(rest, width);
                if head.is_empty() {
                    let wide = rest.graphemes(true).next().map_or(rest.len(), str::len);
                    lines.push("?".to_owned());
                    rest = &rest[wide..];
                } else {
                    lines.push(head.to_owned());
                    rest = &rest[head.len()..];
                }
            }
            line.push_str(rest);
        }
        if !line.is_empty() || paragraph.trim().is_empty() {
            lines.push(line);
        }
    }
    lines
}

pub fn line_width(line: &Line<'_>) -> usize {
    line.spans
        .iter()
        .map(|span| cell_width(&span.content))
        .sum()
}

pub fn clip_line<'a>(line: Line<'a>, width: usize, mark: &str) -> Line<'a> {
    if line_width(&line) <= width {
        return line;
    }
    let mut room = width;
    let mut spans = Vec::new();
    for span in line.spans {
        let own = cell_width(&span.content);
        if own < room {
            room -= own;
            spans.push(span);
            continue;
        }
        let kept = slice_cells(&span.content, room.saturating_sub(cell_width(mark)));
        let shown = if room == 0 {
            String::new()
        } else {
            format!("{kept}{mark}")
        };
        spans.push(Span::styled(
            slice_cells(&shown, room).to_owned(),
            span.style,
        ));
        break;
    }
    Line::from(spans).style(line.style)
}

pub fn wrap_line(line: Line<'_>, width: usize) -> Vec<Line<'_>> {
    if width == 0 || line_width(&line) <= width {
        return vec![line];
    }
    let cells: Vec<(&str, Style, usize)> = line
        .spans
        .iter()
        .flat_map(|span| {
            let style = line.style.patch(span.style);
            span.content
                .graphemes(true)
                .map(move |grapheme| (grapheme, style, grapheme_width(grapheme)))
        })
        .collect();
    let blank = |cell: &(&str, Style, usize)| cell.0 == " ";
    let mut lines = Vec::new();
    let mut start = 0;
    while start < cells.len() {
        let mut end = start;
        let mut used = 0;
        while end < cells.len() && used + cells[end].2 <= width {
            used += cells[end].2;
            end += 1;
        }
        if end == start {
            lines.push(Line::styled("?", cells[start].1));
            start += 1;
            continue;
        }
        let mut next = end;
        if end < cells.len()
            && let Some(space) = (start..=end).rev().find(|index| blank(&cells[*index]))
            && !cells[start..space].iter().all(blank)
        {
            end = space;
            next = space;
        }
        let mut spans: Vec<Span<'static>> = Vec::new();
        for (grapheme, style, _) in &cells[start..end] {
            match spans.last_mut() {
                Some(last) if last.style == *style => last.content.to_mut().push_str(grapheme),
                _ => spans.push(Span::styled((*grapheme).to_owned(), *style)),
            }
        }
        lines.push(Line::from(spans));
        start = next;
        while start < cells.len() && blank(&cells[start]) {
            start += 1;
        }
    }
    lines
}

pub fn spread<'a>(left: Vec<Span<'a>>, right: Vec<Span<'a>>, width: usize, mark: &str) -> Line<'a> {
    let right = clip_line(Line::from(right), width, mark);
    let taken = line_width(&right);
    let gap = if taken == 0 { 0 } else { 2 };
    let mut line = clip_line(Line::from(left), width.saturating_sub(taken + gap), mark);
    let spare = width - taken - line_width(&line);
    line.spans.push(Span::raw(" ".repeat(spare)));
    line.spans.extend(right.spans);
    line
}

pub fn group_digits(value: u64) -> String {
    let digits = value.to_string();
    let mut grouped = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    grouped
}

pub fn relative_age(then_milliseconds: i64, now_milliseconds: i64) -> String {
    if then_milliseconds <= 0 {
        return "-".to_owned();
    }
    let seconds = now_milliseconds.saturating_sub(then_milliseconds).max(0) / 1000;
    let (minutes, hours, days) = (seconds / 60, seconds / 3600, seconds / 86_400);
    if seconds < 60 {
        "just now".to_owned()
    } else if minutes < 60 {
        format!("{minutes}m ago")
    } else if hours < 48 {
        format!("{hours}h ago")
    } else if days < 60 {
        format!("{days}d ago")
    } else if days / 30 < 24 {
        format!("{}mo ago", days / 30)
    } else {
        format!("{}y ago", days / 365)
    }
}

pub fn elapsed(started_at_milliseconds: i64, now_milliseconds: i64) -> String {
    let seconds = now_milliseconds
        .saturating_sub(started_at_milliseconds)
        .max(0)
        / 1000;
    if seconds < 60 {
        format!("{seconds}s")
    } else {
        format!("{}m {:02}s", seconds / 60, seconds % 60)
    }
}

pub fn nanoseconds_to_milliseconds(value: i128) -> i64 {
    i64::try_from(value / 1_000_000).unwrap_or(if value < 0 { i64::MIN } else { i64::MAX })
}

pub fn local_date_time(milliseconds: i64) -> String {
    if milliseconds <= 0 {
        return "unknown".to_owned();
    }
    let seconds = (milliseconds / 1000) as _;
    let mut parts = std::mem::MaybeUninit::<libc::tm>::zeroed();
    // SAFETY: both pointers are valid for the call and tm is valid when zeroed.
    let parts = unsafe {
        if libc::localtime_r(&seconds, parts.as_mut_ptr()).is_null() {
            return "unknown".to_owned();
        }
        parts.assume_init()
    };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        i64::from(parts.tm_year) + 1900,
        parts.tm_mon + 1,
        parts.tm_mday,
        parts.tm_hour,
        parts.tm_min
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_791_021_600_000;

    #[test]
    fn a_cell_is_a_terminal_column() {
        for (text, width) in [
            ("hello", 5),
            ("日本語", 6),
            ("🎉", 2),
            ("e\u{301}", 1),
            ("👩\u{200d}💻", 2),
            ("", 0),
            ("🇯🇵", 2),
            ("1\u{fe0f}\u{20e3}", 2),
            ("#\u{fe0f}\u{20e3}", 2),
            ("flag-🇯🇵-japan.txt", 17),
            ("©", 1),
            ("a\nb", 3),
        ] {
            assert_eq!(cell_width(text), width, "{text:?}");
        }
    }

    #[test]
    fn cutting_never_splits_a_wide_character_or_passes_the_width() {
        for text in [
            "日本語のファイル名.txt",
            "emoji-🎉-party-🎉🎉",
            "plain-ascii-name",
            "mixed 日本 and 🎉 text",
        ] {
            for width in 0..=cell_width(text) + 2 {
                assert!(cell_width(slice_cells(text, width)) <= width);
                assert!(cell_width(&truncate(text, width, "…")) <= width);
                assert!(cell_width(&truncate_middle(text, width, "…")) <= width);
                assert!(cell_width(&truncate_start(text, width, "…")) <= width);
                assert_eq!(cell_width(&pad_end(text, width, "…")), width);
                assert_eq!(cell_width(&pad_start(text, width, "…")), width);
                assert_eq!(cell_width(&center(text, width, "…")), width);
                let half = text.len() / 2;
                let half = (half..).find(|at| text.is_char_boundary(*at)).unwrap();
                let spans = vec![Span::raw(&text[..half]), Span::raw(&text[half..])];
                assert!(line_width(&clip_line(Line::from(spans.clone()), width, "…")) <= width);
                assert_eq!(
                    line_width(&spread(spans, vec![Span::raw("9 GiB")], width, "…")),
                    width
                );
            }
        }
    }

    #[test]
    fn a_trimmed_name_says_so_and_a_path_keeps_both_ends() {
        assert_eq!(truncate("node_modules", 8, "…"), "node_mo…");
        assert_eq!(truncate("node_modules", 8, "~"), "node_mo~");
        assert_eq!(truncate("short", 10, "…"), "short");
        assert_eq!(
            truncate_middle("/home/example/projects/disktop/node_modules", 20, "…"),
            "/home/exam…e_modules"
        );
        assert_eq!(
            truncate_start("/home/example/projects", 10, "…"),
            "…/projects"
        );
        let clipped = clip_line(Line::from(vec![Span::raw("abc"), Span::raw("def")]), 3, "…");
        assert_eq!(clipped.to_string(), "ab…");
        let row = spread(
            vec![Span::raw("node_modules/")],
            vec![Span::raw("85 GiB")],
            16,
            "…",
        );
        assert_eq!(row.to_string(), "node_mo…  85 GiB");
    }

    #[test]
    fn controls_and_direction_overrides_never_survive() {
        assert_eq!(
            strip_controls("a\u{1b}[2Jb\u{9b}31mc\u{202e}d\u{2066}e\u{7}f\n\u{61c}\u{200f}"),
            "a\u{fffd}[2Jb\u{fffd}31mc\u{fffd}d\u{fffd}e\u{fffd}f\u{fffd}\u{fffd}\u{fffd}"
        );
    }

    #[test]
    fn prose_wraps_at_spaces_and_never_overflows() {
        let lines = wrap(
            "Each item is moved out of Trash to its original path. Supercalifragilisticexpialidocious.",
            12,
        );
        assert!(lines.iter().all(|line| cell_width(line) <= 12), "{lines:?}");
        assert!(lines.join(" ").contains("original"));
        assert_eq!(wrap("one\n\ntwo", 9), ["one", "", "two"]);
        assert_eq!(wrap("日本 🎉 👩\u{200d}💻", 1), ["?", "?", "?", "?"]);
        assert_eq!(wrap("a日本b", 1), ["a", "?", "?", "b"]);
        assert!(wrap("text", 0).is_empty());
    }

    #[test]
    fn a_styled_line_wraps_without_losing_text_or_spacing() {
        let wrapped = |text: &'static str, width| -> Vec<String> {
            wrap_line(Line::raw(text), width)
                .iter()
                .map(Line::to_string)
                .collect()
        };
        assert_eq!(wrapped("a  b", 10), ["a  b"]);
        assert_eq!(wrapped("one  two three", 9), ["one  two", "three"]);
        assert_eq!(wrapped("/a/long/path", 5), ["/a/lo", "ng/pa", "th"]);
        assert_eq!(wrapped("  abcdef", 5), ["  abc", "def"]);
        assert_eq!(wrapped("a日本b", 1), ["a", "?", "?", "b"]);
    }

    #[test]
    fn counts_ages_and_times_read_the_way_a_person_reads_them() {
        for (value, text) in [(0, "0"), (12, "12"), (123, "123"), (1_234_567, "1,234,567")] {
            assert_eq!(group_digits(value), text);
        }
        for (ago, text) in [
            (5_000, "just now"),
            (3 * 60_000, "3m ago"),
            (5 * 3_600_000, "5h ago"),
            (10 * 86_400_000, "10d ago"),
            (90 * 86_400_000, "3mo ago"),
            (800 * 86_400_000, "2y ago"),
            (-60_000, "just now"),
        ] {
            assert_eq!(relative_age(NOW - ago, NOW), text);
        }
        assert_eq!(relative_age(0, NOW), "-");
        assert_eq!(local_date_time(0), "unknown");
        assert!(local_date_time(NOW).starts_with("2026-10-0"));
        assert_eq!(elapsed(NOW - 4_000, NOW), "4s");
        assert_eq!(elapsed(NOW - 72_000, NOW), "1m 12s");
        assert_eq!(nanoseconds_to_milliseconds(1_999_999), 1);
        assert_eq!(nanoseconds_to_milliseconds(i128::MAX), i64::MAX);
    }
}
