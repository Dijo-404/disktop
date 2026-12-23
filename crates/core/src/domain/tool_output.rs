use super::models::Bytes;

pub fn parse_printed_size(text: &str, bare_is_binary: bool) -> Option<Bytes> {
    let mut rest = text;
    loop {
        rest = &rest[rest.find(|c: char| c.is_ascii_digit())?..];
        let whole = digits(rest);
        let fraction = rest[whole..].strip_prefix(['.', ',']).map_or(0, digits);
        let number = if fraction > 0 {
            whole + 1 + fraction
        } else {
            whole
        };
        if let Some((exponent, binary)) = parse_unit(&rest[number..], bare_is_binary) {
            return scale(&rest[..number], exponent, binary);
        }
        if fraction > 0 {
            return scale(&rest[..whole], 0, bare_is_binary);
        }
        rest = &rest[whole..];
    }
}

pub fn parse_journal_usage(text: &str) -> Option<Bytes> {
    parse_printed_size(text, true)
}

fn digits(text: &str) -> usize {
    text.bytes().take_while(u8::is_ascii_digit).count()
}

fn parse_unit(text: &str, bare_is_binary: bool) -> Option<(i32, bool)> {
    let trimmed = text.trim_start();
    let word_length = trimmed
        .bytes()
        .take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
        .count();
    let word = trimmed[..word_length].to_ascii_uppercase();
    let (exponent, suffix) = match word.chars().next().and_then(|first| "KMGTP".find(first)) {
        Some(index) => (index as i32 + 1, &word[1..]),
        None => (0, &word[..]),
    };
    match suffix {
        "" => Some((exponent, bare_is_binary)),
        "B" => Some((exponent, false)),
        "I" | "IB" => Some((exponent, true)),
        _ => (trimmed.len() < text.len()).then_some((0, bare_is_binary)),
    }
}

fn scale(number: &str, exponent: i32, binary: bool) -> Option<Bytes> {
    let amount: f64 = number.replace(',', ".").parse().ok()?;
    let base: f64 = if binary { 1024.0 } else { 1000.0 };
    amount
        .is_finite()
        .then(|| (amount * base.powi(exponent)).round() as Bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn journal_usage_is_read_in_the_units_it_printed() {
        for (size, bytes) in [
            ("1.2G", 1_288_490_189),
            ("512.0M", 536_870_912),
            ("1.5GB", 1_500_000_000),
            ("4.0GiB", 4_294_967_296),
        ] {
            let text = format!("Archived and active journals take up {size} in the file system.");
            assert_eq!(parse_journal_usage(&text), Some(bytes));
        }
    }

    #[test]
    fn printed_sizes_match_the_expression_they_replace() {
        for (text, bare_is_binary, bytes) in [
            ("1.2G", false, Some(1_200_000_000)),
            ("1,5 kB", true, Some(1500)),
            ("7 B", true, Some(7)),
            ("5 apples", true, Some(5)),
            ("5apples", true, None),
            ("x12y 3 MiB", false, Some(3_145_728)),
            ("1.2Gx", true, Some(1)),
            ("1.2 Gx", true, Some(1)),
            ("12.", true, Some(12)),
            ("99999999999P", true, Some(u64::MAX)),
        ] {
            assert_eq!(parse_printed_size(text, bare_is_binary), bytes, "{text}");
        }
    }

    #[test]
    fn hostile_text_has_no_size() {
        let long = "x".repeat(5000);
        let huge = "9".repeat(400);
        for text in [
            "",
            "\n\n",
            "{",
            "n (deleted)",
            "\0\u{1}",
            "nothing resembling a size",
            &long,
            &huge,
        ] {
            assert_eq!(parse_journal_usage(text), None);
        }
    }
}
