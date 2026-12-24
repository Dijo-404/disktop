use disktop_app::duplicates::DecidedGroup;
use disktop_app::scan::unreadable_entries;
use disktop_core::domain::duplicates::{DuplicateFile, KeepDecision};
use disktop_core::domain::models::{EntryKind, IndexedEntry, NotEntered};
use disktop_core::domain::paths::{RawPath, is_within};
use disktop_core::domain::sizes::{Units, format_bytes};
use disktop_core::domain::time::Timestamp;
use disktop_core::ports::scan::{EntrySort, TypeTotal};
use disktop_core::ports::snapshots::SnapshotSummary;
use ratatui::buffer::Buffer;
use ratatui::layout::{Margin, Rect};
use ratatui::text::{Line, Span};

use super::{
    Drawn, Hint, ViewContext, empty_state, home_relative, labelled, paint, plural, upper_third,
};
use crate::state::{ExploreMode, ExploreRow, ExploreState, ScanRun, mode_label, sort_label};
use crate::text::{
    cell_width, elapsed, group_digits, local_date_time, nanoseconds_to_milliseconds, pad_end,
    pad_start, relative_age, spread, truncate, truncate_middle, truncate_start, wrap,
};
use crate::theme::Role;
use crate::widgets::bars::{share_percent, sparkline, type_bar, usage_bar};
use crate::widgets::chrome::{notice, spinner};
use crate::widgets::list::{Row, list, panes};

const LABEL: usize = 11;
const SIZE: usize = 10;
const CHECK: usize = 2;
const GROWTH: usize = 11;
const AGE: usize = 8;
const ROOMY_DETAIL: u16 = 9;

pub fn draw(buf: &mut Buffer, area: Rect, ctx: &ViewContext<'_>) -> Drawn {
    let explore = &ctx.state.explore;
    let Some(snapshot) = &explore.snapshot else {
        return match &explore.scan {
            Some(scan) => scanning(buf, area, scan, ctx),
            None if explore.loading => waiting(buf, area, ctx),
            None => invitation(buf, area, ctx),
        };
    };

    let panes = panes(area);
    let gap = u16::from(panes.list.height >= 9);
    let heading = Rect {
        height: 1,
        ..panes.list
    };
    let body = Rect {
        y: panes.list.y + 1 + gap,
        height: panes.list.height.saturating_sub(1 + gap),
        ..panes.list
    };
    paint(
        buf,
        heading,
        vec![heading_line(usize::from(heading.width), ctx)],
        ctx.theme,
    );

    let mut drawn = Drawn {
        rows: usize::from(body.height),
        hints: hints(explore),
        ..Drawn::default()
    };
    if explore.rows.is_empty() {
        if explore.loading {
            waiting(buf, body, ctx);
        } else {
            nothing_here(buf, body, ctx);
        }
    } else {
        let whole = whole(explore, snapshot);
        let listed = list(
            buf,
            body,
            explore.rows.len(),
            Some(explore.selected),
            ctx.offset,
            ctx.theme,
            |index, width| {
                Row::Item(row_line(
                    &explore.rows[index],
                    index == explore.selected,
                    width,
                    whole,
                    ctx,
                ))
            },
        );
        drawn.hits = listed.hits;
        drawn.offset = listed.offset;
    }
    if let Some(detail) = panes.detail {
        paint(buf, detail, detail_lines(detail, snapshot, ctx), ctx.theme);
    }
    let (status, key) = status(explore, snapshot, ctx);
    drawn.status = Some(status);
    drawn.status_key = key;
    drawn
}

pub fn place(explore: &ExploreState) -> Option<&RawPath> {
    let open = explore.directory.as_ref().map(|open| &open.path);
    open.or(explore.root.as_ref())
}

pub fn can_go_up(explore: &ExploreState) -> bool {
    let (Some(snapshot), Some(here)) = (&explore.snapshot, place(explore)) else {
        return false;
    };
    let mut roots = snapshot.scope.roots.iter();
    roots.any(|root| root != here && is_within(root.bytes(), here.bytes()))
}

fn hints(explore: &ExploreState) -> Vec<Hint> {
    if explore.scan.is_some() {
        return vec![
            ("Esc", "Stop scan"),
            ("Enter", "Open"),
            ("/", "Filter"),
            ("?", "Help"),
        ];
    }
    let mut hints = if explore.mode != ExploreMode::Browse {
        vec![
            ("Esc", "Back"),
            ("Space", "Select"),
            ("c", "Clean up"),
            ("f", "Find"),
            ("/", "Filter"),
            ("?", "Help"),
        ]
    } else {
        let away = if can_go_up(explore) {
            ("Esc", "Back")
        } else {
            ("S", "Scan")
        };
        vec![
            ("Enter", "Open"),
            away,
            ("/", "Filter"),
            ("Space", "Select"),
            ("c", "Clean up"),
            ("?", "Help"),
        ]
    };
    if explore.rows.is_empty() && !explore.loading {
        hints.retain(|(key, _)| !matches!(*key, "Enter" | "Space" | "c"));
    }
    hints
}

fn inset(area: Rect) -> Rect {
    area.inner(Margin::new(2, 0))
}

fn invitation(buf: &mut Buffer, area: Rect, ctx: &ViewContext<'_>) -> Drawn {
    let theme = ctx.theme;
    let title = ctx
        .state
        .explore
        .empty
        .as_deref()
        .unwrap_or("Nothing scanned yet");
    let choice = |key: &str, label: &str| {
        Line::from(vec![
            theme.span(Role::Bright, &pad_end(key, 7, theme.glyphs.ellipsis)),
            theme.span(Role::Text, label),
        ])
    };
    let width = usize::from(inset(area).width).min(64);
    let note =
        "Disktop asks for your password so protected directories are counted too. It only reads.";
    let mut lines: Vec<Line<'_>> = wrap(title, width)
        .iter()
        .map(|piece| Line::from(theme.span(Role::Bright, piece)))
        .collect();
    lines.push(Line::default());
    let first = lines.len();
    lines.push(choice("Enter", "Scan everything on this computer"));
    lines.push(choice("h", "Scan only your home directory"));
    lines.push(Line::default());
    lines.extend(
        wrap(note, width)
            .iter()
            .map(|piece| Line::from(theme.span(Role::Dim, piece))),
    );

    let place = upper_third(inset(area), lines.len());
    let keys = place.rows().skip(first).zip(["Enter", "h"]).collect();
    paint(buf, place, lines, theme);
    Drawn {
        keys,
        hints: vec![
            ("Enter", "Scan everything"),
            ("h", "Home only"),
            ("?", "Help"),
            ("q", "Quit"),
        ],
        ..Drawn::default()
    }
}

fn waiting(buf: &mut Buffer, area: Rect, ctx: &ViewContext<'_>) -> Drawn {
    let busy = ctx.state.busy.as_ref().map(|busy| busy.label.as_str());
    let text = format!(
        "{} {}",
        spinner(ctx.now.millis().unsigned_abs(), ctx.theme),
        busy.unwrap_or("Reading the scan")
    );
    empty_state(buf, area, &[(Role::Dim, &text)], ctx.theme);
    Drawn {
        hints: vec![("?", "Help"), ("q", "Quit")],
        ..Drawn::default()
    }
}

fn nothing_here(buf: &mut Buffer, area: Rect, ctx: &ViewContext<'_>) {
    let explore = &ctx.state.explore;
    let reason = explore.empty.clone().unwrap_or_else(|| match explore.mode {
        ExploreMode::Browse => match explore
            .directory
            .as_ref()
            .and_then(|open| not_entered(&open.entry, explore))
        {
            Some(reason) => not_entered_sentence(reason).into(),
            None => "This directory is empty.".into(),
        },
        ExploreMode::Largest => "No files were indexed under this directory.".into(),
        ExploreMode::Duplicates => "No duplicate files of at least 1 MiB were found here.".into(),
        ExploreMode::Stale => format!("Nothing here is older than {} days.", explore.stale_days),
        ExploreMode::Empty => "No empty directories were found here.".into(),
        ExploreMode::Broken => "No broken symbolic links were found here.".into(),
        ExploreMode::Search => format!(
            "Nothing matches '{}' here.",
            explore.search.as_ref().map_or("", |search| &search.text)
        ),
    });
    let mut lines = vec![(Role::Text, reason.as_str())];
    if explore.mode != ExploreMode::Browse {
        lines.push((
            Role::Dim,
            "Press f to look for something else, or Esc to go back to browsing.",
        ));
    }
    empty_state(buf, area, &lines, ctx.theme);
}

pub fn scan_target(scan: &ScanRun, home: &str) -> String {
    match scan.roots.as_slice() {
        [root] => home_relative(&root.display(), home),
        _ => "everything on this computer".into(),
    }
}

fn scanning(buf: &mut Buffer, area: Rect, scan: &ScanRun, ctx: &ViewContext<'_>) -> Drawn {
    let theme = ctx.theme;
    let mark = theme.glyphs.ellipsis;
    let width = usize::from(inset(area).width).min(72);
    let running = ctx
        .now
        .millis()
        .saturating_sub(scan.started_at.millis())
        .max(0);
    let title = format!("Scanning {}", scan_target(scan, ctx.home));
    let fact = |label: &str, value: &str| {
        Line::from(vec![
            theme.span(Role::Dim, &pad_end(label, LABEL, mark)),
            theme.span(Role::Text, value),
        ])
    };
    let mut lines = vec![
        Line::from(vec![
            theme.span(Role::Accent, spinner(running.unsigned_abs(), theme)),
            Span::raw(" "),
            theme.span(
                Role::Bright,
                &truncate_middle(&title, width.saturating_sub(2), mark),
            ),
        ]),
        Line::default(),
        fact("Found", &format!("{} entries", group_digits(scan.entries))),
        fact("Size", &format_bytes(scan.bytes, ctx.state.units)),
        fact("Time", &elapsed(scan.started_at.millis(), ctx.now.millis())),
    ];
    if scan.inaccessible > 0 {
        lines.push(fact(
            "No access",
            &plural(scan.inaccessible, "directory", "directories"),
        ));
    }
    if let Some(current) = &scan.current {
        let room = width.saturating_sub(LABEL);
        lines.push(fact(
            "Now in",
            &truncate_middle(&home_relative(current, ctx.home), room, mark),
        ));
    }
    lines.push(Line::default());
    let note = if scan.administrator {
        "Protected directories are counted too. Disktop only reads. If you stop now, what was found so far is kept."
    } else {
        "Disktop only reads. If you stop now, what was found so far is kept."
    };
    lines.extend(
        wrap(note, width)
            .iter()
            .map(|piece| Line::from(theme.span(Role::Dim, piece))),
    );
    paint(buf, upper_third(inset(area), lines.len()), lines, theme);
    Drawn {
        hints: vec![("Esc", "Stop scan"), ("?", "Help"), ("q", "Quit")],
        ..Drawn::default()
    }
}

fn entry_size(entry: &IndexedEntry, sort: EntrySort) -> u64 {
    if sort == EntrySort::Apparent {
        entry.apparent_bytes
    } else {
        entry.allocated_bytes
    }
}

fn whole(explore: &ExploreState, snapshot: &SnapshotSummary) -> u64 {
    match &explore.directory {
        Some(open) if explore.mode == ExploreMode::Browse => entry_size(&open.entry, explore.sort),
        _ if explore.sort == EntrySort::Apparent => snapshot.totals.apparent_bytes,
        _ => snapshot.totals.allocated_bytes,
    }
}

pub fn not_entered(entry: &IndexedEntry, explore: &ExploreState) -> Option<NotEntered> {
    if entry.kind != EntryKind::Directory || entry.child_entries.is_some() {
        return None;
    }
    let snapshot = explore.snapshot.as_ref()?;
    Some(entry.not_entered.unwrap_or_else(|| {
        if snapshot.completeness.excluded_mounts.contains(&entry.path) {
            NotEntered::OtherFilesystem
        } else {
            NotEntered::Permission
        }
    }))
}

fn not_entered_label(reason: NotEntered) -> &'static str {
    match reason {
        NotEntered::Permission => "no access",
        NotEntered::OtherFilesystem => "other disk",
        NotEntered::Snapshot => "snapshot",
        NotEntered::Depth => "too deep",
        NotEntered::Excluded => "excluded",
        NotEntered::Changed => "changed",
        NotEntered::Error => "unreadable",
    }
}

fn not_entered_sentence(reason: NotEntered) -> &'static str {
    match reason {
        NotEntered::Permission => "Only an administrator can look inside, so its size is unknown.",
        NotEntered::OtherFilesystem => "This is another disk or mount, so it is not counted here.",
        NotEntered::Snapshot => {
            "This is a snapshot. It shares its data with the original, so it is not counted twice."
        }
        NotEntered::Depth => {
            "It is deeper than this scan was told to look, so its size is unknown."
        }
        NotEntered::Excluded => "Your settings leave this directory out, so its size is unknown.",
        NotEntered::Changed => "It changed while it was being scanned, so its size is unknown.",
        NotEntered::Error => "It could not be read, so its size is unknown.",
    }
}

pub fn base_name(path: &RawPath) -> String {
    let display = path.display();
    match display.trim_end_matches('/').rsplit('/').next() {
        Some(name) if !name.is_empty() => name.to_owned(),
        _ => display,
    }
}

fn place_name(path: &RawPath, home: &str) -> String {
    if path.display() == home {
        "~".into()
    } else {
        base_name(path)
    }
}

fn relative_to(path: &RawPath, root: Option<&RawPath>) -> String {
    let display = path.display();
    let Some(root) = root.map(RawPath::display) else {
        return display;
    };
    match display.strip_prefix(root.trim_end_matches('/')) {
        Some("") => ".".into(),
        Some(rest) if rest.starts_with('/') => rest[1..].to_owned(),
        _ => display,
    }
}

fn breadcrumb(path: &RawPath, ctx: &ViewContext<'_>) -> String {
    let shown = home_relative(&path.display(), ctx.home);
    let crumb = ctx.theme.glyphs.crumb;
    match shown.strip_prefix('/') {
        Some(rest) => {
            let names = rest.split('/').filter(|name| !name.is_empty());
            std::iter::once("/")
                .chain(names)
                .collect::<Vec<_>>()
                .join(crumb)
        }
        None => shown
            .split('/')
            .filter(|name| !name.is_empty())
            .collect::<Vec<_>>()
            .join(crumb),
    }
}

fn heading_line(width: usize, ctx: &ViewContext<'_>) -> Line<'static> {
    let explore = &ctx.state.explore;
    let theme = ctx.theme;
    let units = ctx.state.units;
    let browsing = explore.mode == ExploreMode::Browse;
    let open = explore.directory.as_ref();
    let mut facts = Vec::new();
    if browsing {
        if explore.sort != EntrySort::Allocated {
            facts.push(format!("by {}", sort_label(explore.sort).to_lowercase()));
        }
        if let Some(open) = open {
            facts.push(match not_entered(&open.entry, explore) {
                Some(_) => "size unknown".into(),
                None => format_bytes(entry_size(&open.entry, explore.sort), units),
            });
            facts.extend(
                open.entry
                    .child_entries
                    .map(|count| plural(count, "item", "items")),
            );
        }
    } else if explore.mode == ExploreMode::Duplicates
        && let Some(found) = &explore.duplicates
        && !explore.rows.is_empty()
    {
        facts.push(format!(
            "{} can be freed",
            format_bytes(found.reclaimable, units)
        ));
    }
    let facts = facts.join(theme.glyphs.separator);
    let facts = truncate(&facts, width / 2, theme.glyphs.ellipsis);

    let crumbs = place(explore).map_or_else(String::new, |path| breadcrumb(path, ctx));
    let room = width.saturating_sub(cell_width(&facts) + 2);
    let left = if browsing {
        vec![theme.span(
            Role::Bright,
            &truncate_start(&crumbs, room, theme.glyphs.ellipsis),
        )]
    } else {
        let title = match &explore.search {
            Some(search) if explore.mode == ExploreMode::Search => {
                format!("Matching {}", search.text)
            }
            _ => mode_label(explore.mode, explore.stale_days),
        };
        let title = truncate(&title, room * 2 / 3, theme.glyphs.ellipsis);
        let rest = room.saturating_sub(cell_width(&title) + 4);
        vec![
            theme.span(Role::Bright, &title),
            theme.span(Role::Dim, " in "),
            theme.span(
                Role::Dim,
                &truncate_start(&crumbs, rest, theme.glyphs.ellipsis),
            ),
        ]
    };
    spread(
        left,
        vec![theme.span(Role::Dim, &facts)],
        width,
        theme.glyphs.ellipsis,
    )
}

struct Columns {
    bar: usize,
    name: usize,
    growth: usize,
    age: usize,
}

fn columns(width: usize, explore: &ExploreState) -> Columns {
    let growth = if width >= 72 && !explore.growth.is_empty() {
        GROWTH + 2
    } else {
        0
    };
    let bar = match width - growth {
        _ if growth > 0 => 8,
        0..=43 => 0,
        44..=59 => 8,
        60..=89 => 12,
        _ => 16,
    };
    let age = if width >= 52 { AGE + 2 } else { 0 };
    let lead = CHECK + SIZE + 2 + if bar > 0 { bar + 2 } else { 0 };
    Columns {
        bar,
        name: width.saturating_sub(lead + growth + age),
        growth,
        age,
    }
}

fn row_line(
    row: &ExploreRow,
    selected: bool,
    width: usize,
    whole: u64,
    ctx: &ViewContext<'_>,
) -> Line<'static> {
    let explore = &ctx.state.explore;
    let theme = ctx.theme;
    let checked = row
        .path()
        .is_some_and(|path| explore.checked.contains(path));
    let check = if checked { theme.glyphs.checked } else { "" };
    let mut spans = vec![theme.span(Role::Accent, &pad_end(check, CHECK, ""))];
    let columns = columns(width, explore);
    spans.extend(match row {
        ExploreRow::Entry(entry) => entry_spans(entry, selected, &columns, whole, ctx),
        ExploreRow::Group {
            group, total_files, ..
        } => group_spans(group, *total_files, selected, ctx),
        ExploreRow::Member {
            file,
            keep,
            undecided,
            ..
        } => member_spans(file, *keep, *undecided, selected, width, &columns, ctx),
    });
    Line::from(spans)
}

fn entry_spans(
    entry: &IndexedEntry,
    selected: bool,
    columns: &Columns,
    whole: u64,
    ctx: &ViewContext<'_>,
) -> Vec<Span<'static>> {
    let explore = &ctx.state.explore;
    let theme = ctx.theme;
    let mark = theme.glyphs.ellipsis;
    let reason = not_entered(entry, explore);
    let bytes = entry_size(entry, explore.sort);
    let (size_role, size) = match reason {
        Some(reason) => (Role::Quiet, not_entered_label(reason).to_owned()),
        None if entry.shared => (Role::Quiet, format_bytes(bytes, ctx.state.units)),
        None => (Role::Text, format_bytes(bytes, ctx.state.units)),
    };
    let mut spans = vec![
        theme.span(size_role, &pad_start(&size, SIZE, mark)),
        Span::raw("  "),
    ];
    if columns.bar > 0 {
        if reason.is_some() {
            spans.push(Span::raw(" ".repeat(columns.bar)));
        } else {
            spans.extend(usage_bar(
                share_percent(bytes, whole),
                columns.bar,
                Role::Dim,
                theme,
            ));
        }
        spans.push(Span::raw("  "));
    }

    let browsing = explore.mode == ExploreMode::Browse;
    let mut name = if browsing {
        base_name(&entry.path)
    } else {
        relative_to(&entry.path, place(explore))
    };
    if entry.kind == EntryKind::Directory && !name.ends_with('/') {
        name.push('/');
    }
    let broken = entry.broken == Some(true);
    let suffix = match entry.kind {
        EntryKind::Symlink if broken => "  broken link",
        EntryKind::Symlink => "  link",
        _ if entry.shared => "  not counted",
        _ => "",
    };
    let suffix = if columns.name >= suffix.len() + 12 {
        suffix
    } else {
        ""
    };
    let room = columns.name - suffix.len();
    let name = if browsing {
        truncate(&name, room, mark)
    } else {
        truncate_middle(&name, room, mark)
    };
    let used = cell_width(&name) + suffix.len();
    spans.extend([
        theme.span(if selected { Role::Bright } else { Role::Text }, &name),
        theme.span(if broken { Role::Warn } else { Role::Quiet }, suffix),
        Span::raw(" ".repeat(columns.name - used)),
    ]);
    if columns.growth > 0 {
        let growth = explore.growth.get(&entry.path).copied().unwrap_or(0);
        let (role, text) = signed(growth, ctx.state.units);
        spans.push(theme.span(role, &pad_start(&text, columns.growth, mark)));
    }
    if columns.age > 0 {
        spans.push(age_span(entry.modified_nanoseconds, columns.age, ctx));
    }
    spans
}

fn signed(delta: i128, units: Units) -> (Role, String) {
    match delta {
        0 => (Role::Quiet, String::new()),
        delta if delta > 0 => (Role::Warn, format!("+{}", format_bytes(delta, units))),
        delta => (Role::Dim, format_bytes(delta, units)),
    }
}

fn age_span(modified: i128, width: usize, ctx: &ViewContext<'_>) -> Span<'static> {
    let age = relative_age(nanoseconds_to_milliseconds(modified), ctx.now.millis());
    ctx.theme.span(
        Role::Quiet,
        &pad_start(&age, width, ctx.theme.glyphs.ellipsis),
    )
}

fn group_spans(
    group: &DecidedGroup,
    total: Option<usize>,
    selected: bool,
    ctx: &ViewContext<'_>,
) -> Vec<Span<'static>> {
    let theme = ctx.theme;
    let units = ctx.state.units;
    let copies = total.unwrap_or(group.group.files.len());
    let outcome = match group.decision {
        KeepDecision::Decided { .. } => format!(
            "{} can be freed",
            format_bytes(group.reclaimable_bytes, units)
        ),
        KeepDecision::Undecidable { .. } => "choose which copy to keep".into(),
    };
    let size = format_bytes(group.group.apparent_bytes, units);
    vec![
        theme.span(Role::Text, &pad_start(&size, SIZE, theme.glyphs.ellipsis)),
        Span::raw("  "),
        theme.span(
            if selected { Role::Bright } else { Role::Text },
            &format!("{copies} identical copies"),
        ),
        theme.span(Role::Dim, theme.glyphs.separator),
        theme.span(Role::Dim, &outcome),
    ]
}

fn member_spans(
    file: &DuplicateFile,
    keep: bool,
    undecided: bool,
    selected: bool,
    width: usize,
    columns: &Columns,
    ctx: &ViewContext<'_>,
) -> Vec<Span<'static>> {
    let theme = ctx.theme;
    let mark = theme.glyphs.ellipsis;
    let (role, label) = match (keep, undecided) {
        (true, _) => (Role::Ok, "keep"),
        (false, true) => (Role::Quiet, "undecided"),
        (false, false) => (Role::Dim, "copy"),
    };
    let room = width.saturating_sub(CHECK + SIZE + 2 + columns.age);
    let path = truncate_middle(&home_relative(&file.path.display(), ctx.home), room, mark);
    let mut spans = vec![
        theme.span(role, &pad_start(label, SIZE, mark)),
        Span::raw("  "),
        theme.span(
            if selected { Role::Bright } else { Role::Text },
            &pad_end(&path, room, mark),
        ),
    ];
    if columns.age > 0 {
        spans.push(age_span(file.modified_nanoseconds, columns.age, ctx));
    }
    spans
}

fn owner(id: u64) -> String {
    if id == 0 {
        "root".into()
    } else {
        format!("user {id}")
    }
}

fn detail_lines(
    area: Rect,
    snapshot: &SnapshotSummary,
    ctx: &ViewContext<'_>,
) -> Vec<Line<'static>> {
    let roomy = area.height >= ROOMY_DETAIL;
    let width = usize::from(area.width);
    let mut lines = match ctx.state.selected_explore_row() {
        Some(ExploreRow::Entry(entry)) => entry_detail(entry, width, roomy, snapshot, ctx),
        Some(ExploreRow::Group { group, .. }) => group_detail(group, width, ctx),
        Some(ExploreRow::Member {
            file,
            keep,
            undecided,
            ..
        }) => member_detail(file, *keep, *undecided, width, ctx),
        None => Vec::new(),
    };
    let extras = type_lines(width, roomy, ctx);
    if lines.len() + extras.len() <= usize::from(area.height) {
        lines.extend(extras);
    }
    let trend = trend_lines(width, ctx);
    if lines.len() + trend.len() <= usize::from(area.height) {
        lines.extend(trend);
    }
    lines
}

fn entry_detail(
    entry: &IndexedEntry,
    width: usize,
    roomy: bool,
    snapshot: &SnapshotSummary,
    ctx: &ViewContext<'_>,
) -> Vec<Line<'static>> {
    let explore = &ctx.state.explore;
    let theme = ctx.theme;
    let mark = theme.glyphs.ellipsis;
    let units = ctx.state.units;
    let reason = not_entered(entry, explore);
    let kind = match entry.kind {
        EntryKind::Directory => match entry.child_entries {
            Some(count) => format!("Directory, {}", plural(count, "item", "items")),
            None => "Directory".into(),
        },
        EntryKind::File => "File".into(),
        EntryKind::Symlink if entry.broken == Some(true) => {
            "Link to something that no longer exists".into()
        }
        EntryKind::Symlink => "Link to another place".into(),
        EntryKind::Other => "Special file".into(),
    };
    let age = relative_age(
        nanoseconds_to_milliseconds(entry.modified_nanoseconds),
        ctx.now.millis(),
    );
    let whole = whole(explore, snapshot);
    let bytes = entry_size(entry, explore.sort);
    let share = share_percent(bytes, whole);
    let share = if bytes > 0 && share < 1.0 {
        "under 1%".to_owned()
    } else {
        format!("{share:.0}%")
    };
    let of = match &explore.directory {
        Some(open) if explore.mode == ExploreMode::Browse => {
            format!("{share} of {}", place_name(&open.path, ctx.home))
        }
        _ => format!("{share} of this scan"),
    };
    let path = home_relative(&entry.path.display(), ctx.home);
    let mut sentences = Vec::new();
    sentences.extend(reason.map(|reason| not_entered_sentence(reason).to_owned()));
    if entry.shared {
        sentences.push("The same file has another name, and its size is counted there.".into());
    }

    if !roomy {
        let name = truncate(
            &base_name(&entry.path),
            width.saturating_sub(kind.len() + 2),
            mark,
        );
        let mut lines = vec![
            spread(
                vec![theme.span(Role::Bright, &name)],
                vec![theme.span(Role::Dim, &kind)],
                width,
                mark,
            ),
            Line::from(theme.span(Role::Text, &truncate_middle(&path, width, mark))),
        ];
        if sentences.is_empty() {
            sentences.push(format!(
                "{} on disk, {of}, changed {age}.",
                format_bytes(entry.allocated_bytes, units)
            ));
        }
        let text = sentences.join(" ");
        lines.extend(
            wrap(&text, width)
                .iter()
                .map(|piece| Line::from(theme.span(Role::Dim, piece))),
        );
        return lines;
    }

    let mut lines = vec![
        Line::from(theme.span(
            Role::Bright,
            &truncate_middle(&base_name(&entry.path), width, mark),
        )),
        Line::from(theme.span(Role::Dim, &kind)),
    ];
    for sentence in &sentences {
        lines.extend(
            wrap(sentence, width)
                .iter()
                .map(|piece| Line::from(theme.span(Role::Dim, piece))),
        );
    }
    lines.push(Line::default());
    let mut fields = Vec::new();
    if reason.is_none() {
        fields.extend([
            ("On disk", format_bytes(entry.allocated_bytes, units)),
            ("Share", of),
            ("File size", format_bytes(entry.apparent_bytes, units)),
        ]);
        let growth = explore.growth.get(&entry.path).copied().unwrap_or(0);
        if growth != 0 {
            fields.push(("Growth", signed(growth, units).1));
        }
    }
    let changed = local_date_time(nanoseconds_to_milliseconds(entry.modified_nanoseconds));
    fields.extend([
        ("Changed", changed),
        ("Owner", owner(entry.owner_id)),
        ("Path", path),
    ]);
    for (label, text) in fields {
        lines.extend(labelled(label, Role::Text, &text, LABEL, width, theme));
    }
    lines
}

fn group_detail(group: &DecidedGroup, width: usize, ctx: &ViewContext<'_>) -> Vec<Line<'static>> {
    let theme = ctx.theme;
    let (title, text) = match &group.decision {
        KeepDecision::Decided { kept, basis, .. } => (
            format!("Keeps {}", home_relative(&kept.path.display(), ctx.home)),
            format!("Why this one: {basis}."),
        ),
        KeepDecision::Undecidable { reason } => {
            ("No copy was chosen to keep".into(), reason.clone())
        }
    };
    let mut lines = vec![Line::from(theme.span(
        Role::Bright,
        &truncate_middle(&title, width, theme.glyphs.ellipsis),
    ))];
    lines.extend(
        wrap(&text, width)
            .iter()
            .map(|piece| Line::from(theme.span(Role::Dim, piece))),
    );
    lines
}

fn member_detail(
    file: &DuplicateFile,
    keep: bool,
    undecided: bool,
    width: usize,
    ctx: &ViewContext<'_>,
) -> Vec<Line<'static>> {
    let theme = ctx.theme;
    let text = match (keep, undecided) {
        (true, _) => "This copy is kept.",
        (false, true) => "Disktop could not tell which copy to keep.",
        (false, false) => {
            "Another copy is kept, so this one can go. Press c to review moving it to Trash."
        }
    };
    let mut lines = vec![Line::from(theme.span(
        Role::Bright,
        &truncate_middle(&base_name(&file.path), width, theme.glyphs.ellipsis),
    ))];
    lines.extend(
        wrap(text, width)
            .iter()
            .map(|piece| Line::from(theme.span(Role::Dim, piece))),
    );
    let changed = local_date_time(nanoseconds_to_milliseconds(file.modified_nanoseconds));
    for (label, value) in [
        ("Path", home_relative(&file.path.display(), ctx.home)),
        (
            "File size",
            format_bytes(file.apparent_bytes, ctx.state.units),
        ),
        ("Changed", changed),
        ("Owner", owner(file.owner_id)),
    ] {
        lines.extend(labelled(label, Role::Text, &value, LABEL, width, theme));
    }
    lines
}

fn type_lines(width: usize, roomy: bool, ctx: &ViewContext<'_>) -> Vec<Line<'static>> {
    let explore = &ctx.state.explore;
    let Some(totals) = explore
        .type_totals
        .as_ref()
        .filter(|totals| !totals.is_empty() && explore.mode == ExploreMode::Browse)
    else {
        return Vec::new();
    };
    let size = |total: &TypeTotal| {
        if explore.sort == EntrySort::Apparent {
            total.apparent_bytes
        } else {
            total.allocated_bytes
        }
    };
    let whole = totals
        .iter()
        .fold(0, |sum: u64, total| sum.saturating_add(size(total)));
    let entries: Vec<(String, u64)> = totals
        .iter()
        .map(|total| {
            let label = if total.extension.is_empty() {
                "no extension".into()
            } else {
                format!(".{}", total.extension)
            };
            (label, size(total))
        })
        .collect();
    let name = place(explore).map_or_else(String::new, |path| place_name(path, ctx.home));
    let room = if roomy { width } else { width / 2 };
    let title = truncate_middle(
        &format!("What is in {name}"),
        room,
        ctx.theme.glyphs.ellipsis,
    );
    let title = ctx.theme.span(Role::Dim, &title);
    if roomy {
        let (bar, legend) = type_bar(&entries, whole, width, 3, ctx.theme);
        let mut lines = vec![Line::default(), Line::from(title), bar];
        lines.extend(legend);
        return lines;
    }
    let beside = width - title.width() - 2;
    let (mut bar, _) = type_bar(&entries, whole, beside, 1, ctx.theme);
    let (_, legend) = type_bar(&entries, whole, width, 1, ctx.theme);
    bar.spans.splice(..0, [title, Span::raw("  ")]);
    let mut lines = vec![bar];
    lines.extend(legend);
    lines
}

fn trend_lines(width: usize, ctx: &ViewContext<'_>) -> Vec<Line<'static>> {
    let theme = ctx.theme;
    let Some(trend) =
        ctx.state.explore.trend.as_ref().filter(|trend| {
            trend.values.len() > 1 && ctx.state.explore.mode == ExploreMode::Browse
        })
    else {
        return Vec::new();
    };
    let values: Vec<f64> = trend.values.iter().map(|value| *value as f64).collect();
    let shown = &values[values.len().saturating_sub(width / 2)..];
    let change = match signed(trend.delta, ctx.state.units).1 {
        text if text.is_empty() => format!("No change since {}", trend.since),
        text => format!("{text} since {}", trend.since),
    };
    vec![
        Line::default(),
        Line::from(theme.span(Role::Dim, "Size over time")),
        Line::from(vec![
            theme.span(Role::Text, &sparkline(shown, theme)),
            Span::raw("  "),
            theme.span(Role::Dim, &change),
        ]),
    ]
}

fn status(
    explore: &ExploreState,
    snapshot: &SnapshotSummary,
    ctx: &ViewContext<'_>,
) -> (Line<'static>, Option<&'static str>) {
    let theme = ctx.theme;
    if !explore.checked.is_empty() {
        let sizes: Vec<u64> = explore
            .rows
            .iter()
            .filter_map(|row| match row {
                ExploreRow::Entry(entry)
                    if explore.checked.contains(&entry.path)
                        && not_entered(entry, explore).is_none() =>
                {
                    Some(entry_size(entry, explore.sort))
                }
                ExploreRow::Member { file, .. } if explore.checked.contains(&file.path) => {
                    Some(file.apparent_bytes)
                }
                _ => None,
            })
            .collect();
        let count = explore.checked.len();
        let size = if sizes.len() == count {
            format!(
                ", {}",
                format_bytes(sizes.iter().sum::<u64>(), ctx.state.units)
            )
        } else {
            String::new()
        };
        let text = format!("{count} selected{size}. Press c to clean up.");
        return (notice(Role::Text, &text, theme), Some("c"));
    }

    let completeness = &snapshot.completeness;
    let blocked = completeness.inaccessible_directories;
    if completeness
        .warnings
        .iter()
        .any(|warning| warning.code == "cancelled")
    {
        let text = "Stopped early, so sizes are too small. Press r to scan again.";
        return (notice(Role::Warn, text, theme), Some("r"));
    }
    if blocked > 0 && !snapshot.scope.administrator {
        let text = format!(
            "Press A to include {}.",
            plural(blocked, "protected directory", "protected directories")
        );
        return (notice(Role::Warn, &text, theme), Some("A"));
    }
    if !completeness.complete {
        let text = if blocked > 0 {
            format!(
                "{} could not be read, even as administrator.",
                plural(blocked, "directory", "directories")
            )
        } else if let Some(text) = unreadable_entries(completeness, &snapshot.scope.roots) {
            text
        } else if let Some(warning) = completeness.warnings.first() {
            warning.message.clone()
        } else {
            "Some of this could not be read, so sizes may be too small.".into()
        };
        return (notice(Role::Warn, &text, theme), None);
    }
    let age = Timestamp::parse_iso(&snapshot.scanned_at).map_or_else(
        || "earlier".into(),
        |at| relative_age(at.millis(), ctx.now.millis()),
    );
    let more = if explore.next_cursor.is_some() {
        " Press n for more rows."
    } else {
        ""
    };
    let text = format!(
        "Scanned {age}, {}.{more}",
        plural(completeness.scanned_entries, "entry", "entries")
    );
    (
        notice(Role::Dim, &text, theme),
        explore.next_cursor.is_some().then_some("n"),
    )
}
