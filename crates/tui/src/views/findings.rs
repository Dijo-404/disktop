use disktop_app::footprint::{FootprintSummary, ProviderReport};
use disktop_core::domain::actions::ActionOperation;
use disktop_core::domain::findings::{
    Finding, FindingCategory, FindingConfidence, SizeBasis, category_totals,
};
use disktop_core::domain::models::CapabilityStatus;
use disktop_core::domain::sizes::{Units, format_bytes};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use crate::state::{Tab, finding_groups, findings_for, is_actionable};
use crate::text::{cell_width, pad_end, pad_start, relative_age, spread, truncate_middle, wrap};
use crate::theme::Role;
use crate::views::dialogs::marked;
use crate::views::{
    Drawn, Hint, ViewContext, empty_state, home_relative, labelled, paint, plural, waiting,
};
use crate::widgets::chrome::{Hit, notice, spinner};
use crate::widgets::list::{Panes, Row, list, panes};

const SIZE: usize = 10;
const LABEL: usize = 12;
const MIN_REASON: usize = 16;
const SHORT_BODY: u16 = 13;
const SHORT_DETAIL: u16 = 6;

enum Entry<'a> {
    Gap,
    Category(FindingCategory, String),
    Finding(usize, &'a Finding),
}

pub fn category_label(category: FindingCategory) -> &'static str {
    match category {
        FindingCategory::DevEnvironment => "Developer environments",
        FindingCategory::ProjectArtifact => "Build output",
        FindingCategory::LanguageCache => "Language caches",
        FindingCategory::AiCache => "AI models",
        FindingCategory::IdeCache => "Editor caches",
        FindingCategory::BrowserCache => "Browsers",
        FindingCategory::AppCache => "App caches",
        FindingCategory::GameData => "Games",
        FindingCategory::VmImage => "Virtual machines",
        FindingCategory::SystemSnapshot => "System snapshots",
        FindingCategory::InstalledApp => "Installed apps",
        FindingCategory::Log => "Logs",
        FindingCategory::CrashDump => "Crash dumps",
        FindingCategory::Swap => "Swap",
        FindingCategory::Temporary => "Temporary files",
        FindingCategory::Diagnostic => "Health checks",
        FindingCategory::PerUserUsage => "Space per user",
        FindingCategory::PackageCache => "Package caches",
        FindingCategory::ContainerData => "Containers",
        FindingCategory::OldKernel => "Old kernels",
    }
}

fn check_name(provider_id: &str) -> &str {
    match provider_id {
        "apps.installed" => "Installed apps",
        "cache.ai" => "AI models",
        "cache.browser" => "Browsers",
        "cache.electron" => "App caches",
        "cache.ide" => "Editor caches",
        "cache.language" => "Language caches",
        "dev.conda" => "Conda",
        "dev.node-versions" => "Node.js versions",
        "dev.project-artifacts" => "Build output",
        "dev.pyenv" => "pyenv",
        "dev.python-envs" => "Python environments",
        "dev.rustup" => "Rust toolchains",
        "diagnostic.crash" => "Crash dumps",
        "diagnostic.logs" => "Logs",
        "diagnostic.open-deleted" => "Deleted files still open",
        "diagnostic.per-user" => "Space per user",
        "diagnostic.smart" => "Disk health",
        "diagnostic.windows-subsystem" => "Windows Subsystem for Linux",
        "managers" => "Package and container managers",
        "rules" => "Your own rules",
        "storage.steam" => "Steam",
        "storage.swap" => "Swap",
        "storage.system-snapshots" => "System snapshots",
        "storage.virtual-machines" => "Virtual machines",
        "storage.wine" => "Wine",
        other => other,
    }
}

pub fn finding_size_text(finding: &Finding, units: Units) -> String {
    match finding.size.bytes {
        None => "unknown".into(),
        Some(bytes) if finding.size.basis == SizeBasis::ManagerReported => {
            format!("~{}", format_bytes(bytes, units))
        }
        Some(bytes) => format_bytes(bytes, units),
    }
}

fn basis_text(basis: SizeBasis) -> &'static str {
    match basis {
        SizeBasis::MeasuredAllocated => "measured on disk",
        SizeBasis::MeasuredApparent => "file lengths added up",
        SizeBasis::ManagerReported => "the manager's own estimate",
        SizeBasis::Stat => "read from the file itself",
        SizeBasis::Unknown => "not measured",
    }
}

pub fn default_operation(finding: &Finding) -> Option<ActionOperation> {
    let actions = &finding.available_action_ids;
    [ActionOperation::Manager, ActionOperation::Trash]
        .into_iter()
        .find(|operation| actions.contains(operation))
        .or_else(|| actions.first().copied())
}

fn reason(finding: &Finding) -> (Role, &str) {
    if finding.capability.status != CapabilityStatus::Available {
        return (Role::Warn, &finding.capability.explanation);
    }
    if finding.available_action_ids.is_empty() {
        return (Role::Quiet, "For information only");
    }
    if finding.active {
        return (Role::Warn, "In use right now");
    }
    if finding.confidence == FindingConfidence::Uncertain {
        return (Role::Warn, "Not certain, check it first");
    }
    let why = finding.regeneration_cost.as_ref();
    let why = why.or(finding.evidence.first());
    (Role::Dim, why.unwrap_or(&finding.size.explanation))
}

fn safety(finding: &Finding) -> (Role, String) {
    let redo = finding.regeneration_cost.as_deref();
    if finding.capability.status != CapabilityStatus::Available {
        return (Role::Warn, finding.capability.explanation.clone());
    }
    if finding.available_action_ids.is_empty() {
        return (
            Role::Text,
            "This is for information. Disktop does not remove it.".into(),
        );
    }
    if finding.active {
        return (
            Role::Warn,
            "It is in use right now. Close what uses it first.".into(),
        );
    }
    match (finding.confidence, redo) {
        (FindingConfidence::Uncertain, _) => (
            Role::Warn,
            "Not certain. Look at the path before you remove it.".into(),
        ),
        (FindingConfidence::Likely, Some(redo)) => (Role::Text, format!("Most likely. {redo}")),
        (FindingConfidence::Observed, Some(redo)) => (Role::Text, format!("Yes. {redo}")),
        (_, None) => (
            Role::Text,
            "Only you can tell. Check that you do not need it.".into(),
        ),
    }
}

fn consequence(finding: &Finding) -> Option<(Role, String)> {
    if !is_actionable(finding) {
        return None;
    }
    Some(match default_operation(finding)? {
        ActionOperation::Manager => (
            Role::Text,
            match &finding.manager_scope {
                Some(scope) => format!("Runs {scope}. This cannot be undone."),
                None => "Runs the manager's own cleanup. This cannot be undone.".into(),
            },
        ),
        ActionOperation::Trash => (
            Role::Text,
            "Moves it to Trash. History can undo that.".into(),
        ),
        _ => (Role::Danger, "Deletes it. This cannot be undone.".into()),
    })
}

pub fn summary_lines(
    finding: &Finding,
    context: &ViewContext<'_>,
    width: usize,
    height: usize,
) -> Vec<Line<'static>> {
    let theme = context.theme;
    let room = width.saturating_sub(LABEL);
    let mut fields: Vec<(&str, Role, String)> = Vec::new();
    if let Some(what) = finding.evidence.first() {
        fields.push(("What it is", Role::Text, what.clone()));
    }
    if let Some(path) = finding.paths.first() {
        let more = match finding.paths.len() - 1 {
            0 => String::new(),
            more => format!(" and {more} more"),
        };
        let shown = truncate_middle(
            &home_relative(&path.display(), context.home),
            room.saturating_sub(cell_width(&more)),
            theme.glyphs.ellipsis,
        );
        fields.push(("Where", Role::Text, shown + &more));
    }
    let (role, safe) = safety(finding);
    let actionable = is_actionable(finding);
    fields.push((if actionable { "Safe?" } else { "Note" }, role, safe));
    fields.extend(consequence(finding).map(|(role, text)| ("Cleaning", role, text)));

    let mut lines = vec![spread(
        vec![theme.span(Role::Bright, &finding.title)],
        vec![theme.span(Role::Text, &finding_size_text(finding, context.state.units))],
        width,
        theme.glyphs.ellipsis,
    )];
    let wrapped = fields
        .iter()
        .map(|(label, role, text)| labelled(label, *role, text, LABEL, width, theme));
    let wrapped: Vec<_> = wrapped.collect();
    let mut spare = height.saturating_sub(1 + fields.len());
    for ((label, role, text), whole) in fields.into_iter().zip(wrapped) {
        if whole.len() - 1 <= spare {
            spare -= whole.len() - 1;
            lines.extend(whole);
        } else {
            lines.push(Line::from(vec![
                theme.span(Role::Dim, &pad_end(label, LABEL, theme.glyphs.ellipsis)),
                theme.span(role, &text),
            ]));
        }
    }
    lines
}

pub fn full_lines(
    finding: &Finding,
    context: &ViewContext<'_>,
    width: usize,
) -> Vec<Line<'static>> {
    let theme = context.theme;
    let mut lines = Vec::new();
    let mut add = |label: &str, role: Role, text: &str| {
        lines.extend(labelled(label, role, text, LABEL, width, theme));
    };
    if let Some(what) = finding.evidence.first() {
        add("What it is", Role::Text, what);
    }
    let (role, safe) = safety(finding);
    let actionable = is_actionable(finding);
    add(if actionable { "Safe?" } else { "Note" }, role, &safe);
    if let Some((role, text)) = consequence(finding) {
        add("Cleaning", role, &text);
    }
    let size = format!(
        "{}, {}",
        finding_size_text(finding, context.state.units),
        basis_text(finding.size.basis)
    );
    add("Size", Role::Text, &size);
    if finding.evidence.first() != Some(&finding.size.explanation) {
        add("", Role::Quiet, &finding.size.explanation);
    }

    let mark = theme.glyphs.ellipsis;
    for (index, path) in finding.paths.iter().enumerate() {
        if index == 0 {
            lines.push(Line::default());
            lines.push(Line::from(theme.span(
                Role::Dim,
                if finding.paths.len() == 1 {
                    "Where"
                } else {
                    "Places"
                },
            )));
        }
        let shown = home_relative(&path.display(), context.home);
        lines.push(Line::from(
            theme.span(Role::Text, &truncate_middle(&shown, width, mark)),
        ));
    }
    let redo = finding
        .regeneration_cost
        .iter()
        .filter(|redo| !safe.contains(redo.as_str()));
    let more: Vec<&String> = finding.evidence.iter().skip(1).chain(redo).collect();
    if !more.is_empty() {
        lines.push(Line::default());
        for text in more {
            lines.extend(
                wrap(text, width)
                    .iter()
                    .map(|piece| Line::from(theme.span(Role::Dim, piece))),
            );
        }
    }
    lines.push(Line::default());
    let source = format!(
        "Found by {} version {}, {}",
        finding.provider_id,
        finding.provider_version,
        match finding.confidence {
            FindingConfidence::Observed => "seen directly",
            FindingConfidence::Likely => "likely",
            FindingConfidence::Uncertain => "uncertain",
        }
    );
    let source = wrap(&source, width);
    lines.extend(
        source
            .iter()
            .map(|text| Line::from(theme.span(Role::Quiet, text))),
    );
    lines
}

fn tab_nothing(tab: Tab) -> &'static str {
    match tab {
        Tab::Developer => "No developer environments, build output or developer caches were found.",
        Tab::Apps => "No apps, app caches, games or virtual machines were found.",
        _ => "Nothing that could be cleaned was found.",
    }
}

pub fn draw(buf: &mut Buffer, area: Rect, context: &ViewContext<'_>) -> Drawn {
    let ViewContext {
        state, theme, now, ..
    } = *context;
    let width = usize::from(area.width);
    let Some(summary) = &state.findings.summary else {
        let (lines, hints): (Vec<(Role, String)>, Vec<Hint>) = if let Some(failure) =
            &state.findings.failure
        {
            (
                vec![
                    (Role::Danger, failure.clone()),
                    (Role::Dim, "Press r to try again.".into()),
                ],
                vec![("r", "Try again"), ("?", "Help")],
            )
        } else if let Some(busy) = &state.busy {
            let age = now.millis().saturating_sub(busy.started_at.millis()).max(0) as u64;
            (
                vec![
                    (
                        Role::Bright,
                        format!("{} Looking for things to clean{}", spinner(age, theme), waiting(theme)),
                    ),
                    (
                        Role::Dim,
                        "Caches, build output, logs, packages and apps are checked. Nothing is changed by looking.".into(),
                    ),
                ],
                vec![("Esc", "Stop"), ("?", "Help")],
            )
        } else {
            (
                vec![
                    (Role::Bright, "Nothing checked yet".into()),
                    (
                        Role::Dim,
                        "Press r to look for caches, build output, logs and packages. Nothing is changed by looking.".into(),
                    ),
                ],
                vec![("r", "Look now"), ("?", "Help")],
            )
        };
        let lines: Vec<(Role, &str)> = lines
            .iter()
            .map(|(role, text)| (*role, text.as_str()))
            .collect();
        empty_state(buf, area, &lines, theme);
        return Drawn {
            hints,
            ..Drawn::default()
        };
    };
    if state.findings.show_providers {
        return draw_providers(buf, area, summary, context);
    }
    let findings = findings_for(state.tab, summary);
    if findings.is_empty() {
        let lines = [
            (Role::Bright, tab_nothing(state.tab)),
            (
                Role::Dim,
                "Press p to see everything that was checked, and what could not be.",
            ),
        ];
        empty_state(buf, area, &lines, theme);
        let (status, status_key) = status(summary, context);
        return Drawn {
            hints: vec![
                ("p", "What was checked"),
                ("r", "Look again"),
                ("?", "Help"),
            ],
            status: Some(status),
            status_key,
            ..Drawn::default()
        };
    }

    let actionable: Vec<Finding> = findings
        .iter()
        .filter(|finding| is_actionable(finding))
        .map(|finding| (*finding).clone())
        .collect();
    let totals = category_totals(&actionable);
    let bytes = totals
        .iter()
        .fold(0u64, |sum, total| sum.saturating_add(total.bytes));
    let left = if actionable.is_empty() {
        vec![theme.span(
            Role::Dim,
            "For information. Disktop removes nothing listed here.",
        )]
    } else {
        let count = plural(actionable.len() as u64, "item", "items");
        vec![
            theme.span(Role::Bright, &format_bytes(bytes, state.units)),
            theme.span(Role::Dim, &format!(" can be cleaned, {count}")),
        ]
    };
    let unmeasured: usize = totals.iter().map(|total| total.unmeasured).sum();
    let right = if unmeasured > 0 {
        vec![theme.span(Role::Quiet, &format!("{unmeasured} not measured"))]
    } else {
        Vec::new()
    };
    let head = Rect {
        height: 1.min(area.height),
        ..area
    };
    paint(
        buf,
        head,
        vec![spread(left, right, width, theme.glyphs.ellipsis)],
        theme,
    );

    let gap = 1 + u16::from(area.height >= 12);
    let body = Rect {
        y: area.y + gap.min(area.height),
        height: area.height.saturating_sub(gap),
        ..area
    };
    let mut panes = split(body);
    let mut entries = Vec::new();
    let mut index = 0;
    for group in finding_groups(state.tab, summary) {
        if index > 0 {
            entries.push(Entry::Gap);
        }
        let total = totals.iter().find(|total| total.category == group.category);
        let total = total.or(group.total);
        let measured = total.filter(|total| total.bytes > 0 || total.unmeasured == 0);
        let size = measured.map(|total| format_bytes(total.bytes, state.units));
        entries.push(Entry::Category(group.category, size.unwrap_or_default()));
        for finding in group.findings {
            entries.push(Entry::Finding(index, finding));
            index += 1;
        }
    }
    panes.give_spare_rows_to_detail(entries.len());
    let selected = state.findings.selected[state.tab.index()].min(findings.len() - 1);
    let row = entries
        .iter()
        .position(|entry| matches!(entry, Entry::Finding(index, _) if *index == selected));
    let widest = findings
        .iter()
        .map(|finding| cell_width(&finding.title))
        .max()
        .unwrap_or(0);
    let drawn = list(
        buf,
        panes.list,
        entries.len(),
        row,
        context.offset,
        theme,
        |index, width| match &entries[index] {
            Entry::Gap => Row::Heading(Line::default()),
            Entry::Category(category, size) => Row::Heading(Line::from(vec![
                theme.span(Role::Bright, category_label(*category)),
                theme.span(Role::Quiet, &format!("  {size}")),
            ])),
            Entry::Finding(_, finding) => Row::Item(finding_row(
                finding,
                !actionable.is_empty(),
                widest,
                width,
                context,
            )),
        },
    );
    let hits = drawn
        .hits
        .into_iter()
        .filter_map(|hit| match entries[hit.index] {
            Entry::Finding(index, _) => Some(Hit { index, ..hit }),
            _ => None,
        })
        .collect();
    let current = findings[selected];
    if let Some(detail) = panes.detail {
        let width = usize::from(detail.width);
        let mut lines = summary_lines(current, context, width, usize::from(detail.height));
        if detail.height >= 14 {
            lines.truncate(1);
            lines.push(Line::default());
            lines.extend(full_lines(current, context, width));
        }
        paint(buf, detail, lines, theme);
    }

    let mut hints: Vec<Hint> = vec![("Enter", "Details")];
    if is_actionable(current) || !state.findings.checked.is_empty() {
        hints.extend([("Space", "Select"), ("c", "Clean up")]);
    }
    hints.extend([("p", "Checks"), ("r", "Look again"), ("?", "Help")]);
    let (status, status_key) = status(summary, context);
    Drawn {
        hits,
        hints,
        status: Some(status),
        status_key,
        offset: drawn.offset,
        rows: usize::from(panes.list.height),
        ..Drawn::default()
    }
}

fn split(body: Rect) -> Panes {
    let panes = panes(body);
    if panes.detail.is_some() || body.height < SHORT_BODY {
        return panes;
    }
    let list = Rect {
        height: body.height - SHORT_DETAIL - 1,
        ..body
    };
    Panes {
        list,
        detail: Some(Rect {
            y: list.bottom() + 1,
            height: SHORT_DETAIL,
            ..body
        }),
    }
}

fn finding_row(
    finding: &Finding,
    checkboxes: bool,
    widest: usize,
    width: usize,
    context: &ViewContext<'_>,
) -> Line<'static> {
    let ViewContext { state, theme, .. } = *context;
    let mark = theme.glyphs.ellipsis;
    let mut spans = Vec::new();
    let mut used = SIZE + 2;
    let actionable = is_actionable(finding);
    if checkboxes {
        let checked = state.findings.checked.contains(&finding.id);
        spans.push(match (actionable, checked) {
            (false, _) => Span::raw("  "),
            (true, true) => theme.span(Role::Accent, &format!("{} ", theme.glyphs.checked)),
            (true, false) => theme.span(Role::Quiet, &format!("{} ", theme.glyphs.unchecked)),
        });
        used += 2;
    }
    let size = finding_size_text(finding, state.units);
    let role = if finding.size.bytes.is_some() {
        Role::Text
    } else {
        Role::Quiet
    };
    spans.push(theme.span(role, &pad_start(&size, SIZE, mark)));
    spans.push(Span::raw("  "));
    let room = width.saturating_sub(used);
    let title = if room >= widest + 2 + MIN_REASON {
        widest
    } else if room >= 60 {
        (room * 6 / 10).min(widest)
    } else {
        room
    };
    let role = if actionable { Role::Text } else { Role::Dim };
    spans.push(theme.span(role, &pad_end(&finding.title, title, mark)));
    let (role, text) = reason(finding);
    let left = room.saturating_sub(title + 2);
    if left > 0 && (role == Role::Warn || cell_width(text) <= left) {
        spans.push(Span::raw("  "));
        spans.push(theme.span(role, text));
    }
    Line::from(spans)
}

fn status(
    summary: &FootprintSummary,
    context: &ViewContext<'_>,
) -> (Line<'static>, Option<&'static str>) {
    let ViewContext {
        state, theme, now, ..
    } = *context;
    let checked = &state.findings.checked;
    if !checked.is_empty() {
        let chosen: Vec<&Finding> = summary
            .findings
            .iter()
            .filter(|finding| checked.contains(&finding.id))
            .collect();
        let bytes = chosen
            .iter()
            .filter_map(|finding| finding.size.bytes)
            .fold(0u64, u64::saturating_add);
        let unknown = chosen
            .iter()
            .filter(|finding| finding.size.bytes.is_none())
            .count();
        let more = if unknown > 0 {
            format!(" and {unknown} not measured")
        } else {
            String::new()
        };
        let text = format!(
            "{} selected, {}{more}. Press c to clean up.",
            chosen.len(),
            format_bytes(bytes, state.units)
        );
        return (notice(Role::Text, &text, theme), Some("c"));
    }
    let missing = summary
        .providers
        .iter()
        .filter(|provider| !answered(provider))
        .count();
    let looked = state.findings.loaded_at.map_or_else(String::new, |at| {
        format!("Checked {}. ", relative_age(at.millis(), now.millis()))
    });
    if !summary.complete {
        let (more, key) = if state.findings.show_providers {
            ("", None)
        } else {
            (" Press p to see why.", Some("p"))
        };
        let text = format!("{looked}This list is incomplete.{more}");
        return (notice(Role::Warn, &text, theme), key);
    }
    let rest = match missing {
        0 => String::new(),
        _ => format!(
            "{} not available here.",
            plural(missing as u64, "check is", "checks are")
        ),
    };
    (notice(Role::Dim, &format!("{looked}{rest}"), theme), None)
}

fn answered(provider: &ProviderReport) -> bool {
    provider.ran && provider.capability.status == CapabilityStatus::Available
}

fn draw_providers(
    buf: &mut Buffer,
    area: Rect,
    summary: &FootprintSummary,
    context: &ViewContext<'_>,
) -> Drawn {
    let theme = context.theme;
    let mark = theme.glyphs.ellipsis;
    let width = usize::from(area.width);
    let mut providers: Vec<&ProviderReport> = summary.providers.iter().collect();
    let denied = |provider: &ProviderReport| {
        provider.capability.status == CapabilityStatus::PermissionDenied
    };
    providers.sort_by_key(|provider| (!denied(provider), !answered(provider), provider.complete));
    let missing = providers
        .iter()
        .filter(|provider| !answered(provider))
        .count();
    let head = vec![
        theme.span(Role::Bright, "What was checked"),
        theme.span(
            Role::Dim,
            &format!(
                "  {} ran, {missing} not available here",
                providers.len() - missing
            ),
        ),
    ];
    paint(
        buf,
        Rect {
            height: 1.min(area.height),
            ..area
        },
        vec![Line::from(head)],
        theme,
    );
    let why: Vec<Line<'_>> = summary
        .warnings
        .iter()
        .flat_map(|warning| {
            let mark = theme.glyphs.warn;
            marked(
                Role::Warn,
                mark,
                Role::Text,
                &warning.message,
                width.min(100),
                theme,
            )
        })
        .collect();
    let gap = 1 + u16::from(area.height >= 12);
    let shown = u16::try_from(why.len()).map_or(area.height / 2, |rows| rows.min(area.height / 2));
    paint(
        buf,
        Rect {
            y: area.y + 1,
            height: shown,
            ..area
        },
        why,
        theme,
    );
    let gap = gap + shown;
    let panes = split(Rect {
        y: area.y + gap.min(area.height),
        height: area.height.saturating_sub(gap),
        ..area
    });
    let selected = context
        .state
        .findings
        .selected_provider
        .min(providers.len().saturating_sub(1));
    let name = providers
        .iter()
        .map(|provider| cell_width(check_name(&provider.provider_id)))
        .max()
        .unwrap_or(0);
    let drawn = list(
        buf,
        panes.list,
        providers.len(),
        Some(selected),
        context.offset,
        theme,
        |index, width| {
            let provider = providers[index];
            let name = name.min(width.saturating_sub(2) * 6 / 10);
            let (glyph, role, text) = if !answered(provider) {
                let (glyph, role) = if denied(provider) {
                    (theme.glyphs.problem, Role::Warn)
                } else {
                    ("-", Role::Quiet)
                };
                (glyph, role, provider.capability.explanation.clone())
            } else {
                let found = match provider.findings {
                    0 => "nothing found".into(),
                    count => format!("{} found", count),
                };
                let partly = if provider.complete {
                    ""
                } else {
                    ", partly read"
                };
                (
                    theme.glyphs.ok,
                    if provider.complete {
                        Role::Ok
                    } else {
                        Role::Warn
                    },
                    found + partly,
                )
            };
            Row::Item(Line::from(vec![
                theme.span(role, glyph),
                Span::raw(" "),
                theme.span(
                    Role::Text,
                    &pad_end(check_name(&provider.provider_id), name, mark),
                ),
                Span::raw("  "),
                theme.span(Role::Dim, &text),
            ]))
        },
    );
    if let (Some(detail), Some(provider)) = (panes.detail, providers.get(selected)) {
        let mut lines = vec![spread(
            vec![theme.span(Role::Bright, check_name(&provider.provider_id))],
            vec![theme.span(Role::Quiet, &provider.provider_id)],
            usize::from(detail.width),
            mark,
        )];
        let explained = wrap(
            &provider.capability.explanation,
            usize::from(detail.width).min(width),
        );
        lines.extend(
            explained
                .iter()
                .map(|text| Line::from(theme.span(Role::Text, text))),
        );
        if !provider.complete {
            lines.push(Line::from(
                theme.span(Role::Warn, "This check did not read everything."),
            ));
        }
        paint(buf, detail, lines, theme);
    }
    Drawn {
        hits: drawn.hits,
        hints: vec![
            ("p", "Back to the list"),
            ("r", "Look again"),
            ("?", "Help"),
        ],
        status: Some(status(summary, context).0),
        offset: drawn.offset,
        rows: usize::from(panes.list.height),
        ..Drawn::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::Busy;
    use crate::views::Target;
    use crate::views::fixtures::*;
    use disktop_core::domain::models::Warning;

    #[test]
    fn every_findings_page_fits_every_terminal() {
        for tab in [Tab::Clean, Tab::Developer, Tab::Apps] {
            check_everywhere(tab.label(), &with_findings(tab));
        }
        check_everywhere("not looked", &state(Tab::Clean));
        let mut looking = state(Tab::Clean);
        looking.busy = Some(Busy {
            label: "Looking".into(),
            started_at: now(),
            detail: None,
            cancellable: true,
        });
        check_everywhere("looking", &looking);
        let mut providers = with_findings(Tab::Clean);
        providers.findings.show_providers = true;
        check_everywhere("providers", &providers);
        let mut nothing = state(Tab::Apps);
        nothing.findings.summary = Some(summary(Vec::new()));
        check_everywhere("nothing", &nothing);
    }

    #[test]
    fn sizes_say_what_they_are_and_unknown_is_never_zero() {
        let screen = shown(&with_findings(Tab::Clean), (100, 40));
        for expected in [
            "~858.3 MiB",
            "unknown",
            "17.1 GiB",
            "21.0 GiB can be cleaned, 4 items",
            "In use right now",
        ] {
            assert!(screen.contains(expected), "{expected}\n{screen}");
        }
        assert!(!screen.contains(" 0 B"), "{screen}");
    }

    #[test]
    fn a_click_lands_on_the_finding_and_never_on_a_heading() {
        let state = with_findings(Tab::Clean);
        let (buf, screen) = render(&state, (100, 40), themes()[0]);
        let summary = state.findings.summary.as_ref().unwrap();
        let findings = findings_for(Tab::Clean, summary);
        let mut found = 0;
        for (row, text) in rows(&buf).iter().enumerate() {
            if let Some(Target::Row(index)) = screen.target(20, row as u16) {
                assert!(text.contains(&findings[index].title), "{text}");
                found += 1;
            }
        }
        assert_eq!(found, findings.len());
    }

    #[test]
    fn selected_findings_are_counted_in_the_status_line() {
        let mut state = with_findings(Tab::Clean);
        state.findings.checked = ["caches.language:pip".into(), "managers:apt".into()].into();
        let screen = shown(&state, (80, 24));
        assert!(screen.contains("2 selected, 2.7 GiB."), "{screen}");
    }

    #[test]
    fn an_incomplete_look_says_so() {
        let mut state = with_findings(Tab::Clean);
        let summary = state.findings.summary.as_mut().unwrap();
        summary.complete = false;
        let screen = shown(&state, (80, 24));
        assert!(
            screen.contains("This list is incomplete. Press p to see why."),
            "{screen}"
        );
        let summary = state.findings.summary.as_mut().unwrap();
        let why = "The last scan of the home directory was incomplete, so the real sizes may be larger. Scan your home directory again.";
        summary.warnings = vec![Warning::new("partial-scan", why)];
        let (_, drawn) = render(&state, (80, 24), themes()[0]);
        assert_eq!(drawn.target(10, 21), Some(Target::Key("p")));
        state.findings.show_providers = true;
        let screen = shown(&state, (80, 24));
        assert!(
            screen.contains("Scan your home directory again."),
            "{screen}"
        );
        assert!(!screen.contains("Press p"), "{screen}");
    }

    #[test]
    fn a_check_that_does_not_apply_is_not_a_problem_and_comes_last() {
        let mut state = with_findings(Tab::Clean);
        let summary = state.findings.summary.as_mut().unwrap();
        let mut denied = summary.providers[1].clone();
        denied.provider_id = "storage.steam".into();
        denied.capability.status = CapabilityStatus::PermissionDenied;
        summary.providers.insert(1, denied);
        state.findings.show_providers = true;
        let screen = shown(&state, (80, 24));
        let at = |text: &str| {
            screen
                .find(text)
                .unwrap_or_else(|| panic!("{text}\n{screen}"))
        };
        assert!(at("! Steam") < at("✓ dev.artifacts") && at("✓ dev.") < at("- diagnostics.smart"));
    }

    #[test]
    fn an_explanation_is_shown_whole_where_there_is_room_for_it() {
        let mut state = with_findings(Tab::Clean);
        let summary = state.findings.summary.as_mut().unwrap();
        summary.findings = vec![Finding {
            available_action_ids: Vec::new(),
            evidence: vec!["The sum of the sizes each package reports about itself, which is not the space they use on this disk.".into()],
            ..findings().remove(0)
        }];
        let screen = shown(&state, (80, 24));
        for expected in ["not the space", "on this disk.", "Disktop removes nothing"] {
            assert!(screen.contains(expected), "{expected}\n{screen}");
        }
        assert!(!screen.contains("0 B"), "{screen}");
    }

    #[test]
    fn a_reason_is_whole_or_absent_and_a_warning_is_always_there() {
        let mut state = with_findings(Tab::Clean);
        let summary = state.findings.summary.as_mut().unwrap();
        summary.findings[1].regeneration_cost = Some(
            "Downloaded again by the next install, which takes a while on a slow line.".into(),
        );
        let screen = shown(&state, (80, 40));
        assert!(
            !screen.contains("pip download cache           Down"),
            "{screen}"
        );
        assert!(screen.contains("In use right now"), "{screen}");
    }

    #[test]
    fn the_last_of_many_checks_is_reachable_and_explained_on_a_small_terminal() {
        let mut state = with_findings(Tab::Clean);
        let summary = state.findings.summary.as_mut().unwrap();
        let missing = summary.providers[1].clone();
        summary.providers = (0..90)
            .map(|index| ProviderReport {
                provider_id: format!("detector-{index:02}"),
                ..missing.clone()
            })
            .collect();
        state.findings.show_providers = true;
        state.findings.selected_provider = 89;
        let screen = shown(&state, (60, 20));
        for expected in [
            "detector-89",
            "smartctl is not installed",
            "0 ran, 90 not available here",
        ] {
            assert!(screen.contains(expected), "{expected}\n{screen}");
        }
    }

    #[test]
    fn a_plan_offers_the_manager_first_then_trash() {
        use ActionOperation::{Manager, Permanent, Trash};
        for (actions, expected) in [
            (vec![Permanent, Trash, Manager], Some(Manager)),
            (vec![Permanent, Trash], Some(Trash)),
            (vec![Permanent], Some(Permanent)),
            (vec![], None),
        ] {
            let finding = Finding {
                available_action_ids: actions,
                ..findings().remove(0)
            };
            assert_eq!(default_operation(&finding), expected);
        }
    }
}
