use disktop_core::domain::rules::{CleanupRule, canonical_rule};
use sha2::{Digest, Sha256};

pub fn rule_hash(rule: &CleanupRule) -> String {
    Sha256::digest(canonical_rule(rule))
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use disktop_core::domain::rules::validate_rules;
    use serde_json::json;

    #[test]
    fn a_rule_hashes_as_it_did_in_1_0_0() {
        let rule = validate_rules(&[json!({
            "name": "old \"downloads\" \u{2603}",
            "roots": ["/home/example/Downloads"],
            "globs": ["*.iso"],
            "excludes": ["keep/**"],
            "minimum_age_days": 30,
            "minimum_bytes": 1_048_576,
            "maximum_count": 100,
            "maximum_bytes": 10_737_418_240_u64,
        })])
        .unwrap()
        .remove(0);
        assert_eq!(
            rule_hash(&rule),
            "5f3816269068eaa53fd736c6f73173c5d42e6c69be3efbd910ad8e2762025f2b"
        );
    }
}
