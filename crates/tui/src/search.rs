use disktop_app::explore::{older_than_nanoseconds, parse_size};
use disktop_core::domain::models::Bytes;
use disktop_core::domain::time::Timestamp;
use disktop_core::ports::scan::{EntryFilter, EntryKindFilter};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SearchQuery {
    pub text: String,
    pub name_contains: Option<String>,
    pub extension: Option<String>,
    pub min_bytes: Option<Bytes>,
    pub max_bytes: Option<Bytes>,
    pub older_than_days: Option<u32>,
    pub kinds: Option<Vec<EntryKindFilter>>,
}

pub fn parse_search(input: &str) -> Result<SearchQuery, String> {
    let text = input.trim();
    let mut query = SearchQuery {
        text: text.into(),
        ..SearchQuery::default()
    };
    let mut words = Vec::new();
    for term in text.split_whitespace() {
        let lower = term.to_lowercase();
        if let Some(extension) = extension_term(&lower) {
            if extension.is_empty() || extension.contains('/') {
                return Err(format!("'{term}' is not an extension. Try ext:log."));
            }
            query.extension = Some(extension.into());
        } else if let Some((at_least, size)) = size_term(&lower) {
            let bytes = parse_size(size)
                .ok_or_else(|| format!("'{term}' needs a size such as >1GiB or <500MB."))?;
            if at_least {
                query.min_bytes = Some(bytes);
            } else {
                query.max_bytes = Some(bytes);
            }
        } else if let Some(days) = age_term(&lower) {
            let days = days.strip_suffix('d').unwrap_or(days);
            if days.is_empty() || !days.bytes().all(|byte| byte.is_ascii_digit()) {
                return Err(format!("'{term}' needs a number of days, such as age>30."));
            }
            query.older_than_days = Some(days.parse().unwrap_or(u32::MAX));
        } else if let Some(name) = lower.strip_prefix("type:") {
            let kind = kind_named(name).ok_or_else(|| {
                format!(
                    "'{term}' is not a kind. Use type:file, type:dir, type:link, or type:other."
                )
            })?;
            query.kinds.get_or_insert_default().push(kind);
        } else {
            words.push(term);
        }
    }
    if !words.is_empty() {
        query.name_contains = Some(words.join(" "));
    }
    Ok(query)
}

fn extension_term(lower: &str) -> Option<&str> {
    match lower.strip_prefix("ext:") {
        Some(extension) => Some(extension.strip_prefix('.').unwrap_or(extension)),
        None => lower
            .strip_prefix('.')
            .filter(|rest| !rest.is_empty() && !rest.contains('/')),
    }
}

fn size_term(lower: &str) -> Option<(bool, &str)> {
    let bound = lower.strip_prefix("size").unwrap_or(lower);
    let (at_least, rest) = match bound.strip_prefix('>') {
        Some(rest) => (true, rest),
        None => (false, bound.strip_prefix('<')?),
    };
    Some((at_least, rest.strip_prefix('=').unwrap_or(rest)))
}

fn age_term(lower: &str) -> Option<&str> {
    if let Some(days) = lower.strip_prefix("older:") {
        return Some(days);
    }
    let days = lower.strip_prefix("age")?;
    match days.strip_prefix('>') {
        Some(days) => Some(days.strip_prefix('=').unwrap_or(days)),
        None => days.starts_with(['<', '=', ':']).then_some(days),
    }
}

fn kind_named(name: &str) -> Option<EntryKindFilter> {
    Some(match name {
        "file" | "f" => EntryKindFilter::File,
        "dir" | "directory" | "d" => EntryKindFilter::Directory,
        "link" | "symlink" | "l" => EntryKindFilter::Symlink,
        "other" => EntryKindFilter::Other,
        _ => return None,
    })
}

pub fn search_filter(query: &SearchQuery, now: Timestamp) -> EntryFilter {
    EntryFilter {
        name_contains: query.name_contains.clone(),
        extension: query.extension.clone(),
        kinds: query.kinds.clone().or_else(|| {
            query
                .extension
                .is_some()
                .then(|| vec![EntryKindFilter::File])
        }),
        min_allocated_bytes: query.min_bytes,
        max_allocated_bytes: query.max_bytes,
        modified_before_nanoseconds: query
            .older_than_days
            .map(|days| older_than_nanoseconds(now, days)),
        ..EntryFilter::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1024 * 1024 * 1024;

    #[test]
    fn the_filter_syntax_maps_onto_the_same_filter_the_cli_builds() {
        let query = parse_search(" report ext:log >1GiB <2GiB age>30 type:file ").unwrap();
        assert_eq!(
            query,
            SearchQuery {
                text: "report ext:log >1GiB <2GiB age>30 type:file".into(),
                name_contains: Some("report".into()),
                extension: Some("log".into()),
                min_bytes: Some(GIB),
                max_bytes: Some(2 * GIB),
                older_than_days: Some(30),
                kinds: Some(vec![EntryKindFilter::File]),
            }
        );
        let now = Timestamp::parse_iso("2026-10-03T00:00:00.000Z").unwrap();
        let filter = search_filter(&query, now);
        assert_eq!(filter.min_allocated_bytes, Some(GIB));
        assert_eq!(filter.extension.as_deref(), Some("log"));
        let limit = i128::from(now.millis() - 30 * 86_400_000) * 1_000_000;
        assert_eq!(filter.modified_before_nanoseconds, Some(limit));
    }

    #[test]
    fn each_term_has_its_other_spellings() {
        let parsed = |text| parse_search(text).unwrap();
        assert_eq!(parsed(".tar").extension.as_deref(), Some("tar"));
        assert_eq!(parsed("ext:.LOG").extension.as_deref(), Some("log"));
        assert_eq!(parsed("size>=1GiB").min_bytes, Some(GIB));
        assert_eq!(parsed("<=1GiB").max_bytes, Some(GIB));
        for text in ["age>=30d", "older:30", "AGE>30"] {
            assert_eq!(parsed(text).older_than_days, Some(30), "{text}");
        }
        assert_eq!(
            parsed("type:d type:l type:other").kinds,
            Some(vec![
                EntryKindFilter::Directory,
                EntryKindFilter::Symlink,
                EntryKindFilter::Other
            ])
        );
        assert_eq!(parsed("My  File").name_contains.as_deref(), Some("My File"));
        assert_eq!(parsed(". a/.b").name_contains.as_deref(), Some(". a/.b"));
        let kinds = |text| search_filter(&parsed(text), Timestamp::from_millis(0)).kinds;
        assert_eq!(kinds(".log"), Some(vec![EntryKindFilter::File]));
        assert_eq!(
            kinds(".log type:dir"),
            Some(vec![EntryKindFilter::Directory])
        );
        assert_eq!(kinds("log"), None);
    }

    #[test]
    fn names_that_begin_like_a_term_are_still_names() {
        for name in ["agenda", "older-photos", "sizes", "age", "types"] {
            assert_eq!(
                parse_search(name).unwrap().name_contains.as_deref(),
                Some(name)
            );
        }
    }

    #[test]
    fn a_filter_that_cannot_mean_anything_is_refused_with_the_reason() {
        for (text, reason) in [
            (">lots", "'>lots' needs a size such as >1GiB or <500MB."),
            (">", "'>' needs a size such as >1GiB or <500MB."),
            (
                "type:socket",
                "'type:socket' is not a kind. Use type:file, type:dir, type:link, or type:other.",
            ),
            ("ext:", "'ext:' is not an extension. Try ext:log."),
            ("ext:a/b", "'ext:a/b' is not an extension. Try ext:log."),
            (
                "age>soon",
                "'age>soon' needs a number of days, such as age>30.",
            ),
            ("age<3", "'age<3' needs a number of days, such as age>30."),
            ("older:", "'older:' needs a number of days, such as age>30."),
        ] {
            assert_eq!(parse_search(text), Err(reason.into()), "{text}");
        }
    }
}
