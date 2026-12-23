use disktop_core::domain::findings::{Finding, FindingCategory, SizeBasis, finding_size};
use disktop_core::domain::models::{Capability, CapabilityStatus, Warning};
use disktop_core::ports::providers::{DiscoveryEnvironment, DiscoveryResult, FindingProvider};
use disktop_core::{CancelToken, Result};

use super::parsing::{SmartHealth, parse_smart_health, parse_smart_messages, parse_smart_scan};
use crate::support::{FindingInput, available, build_finding, missing_tool, safe_slug, safe_text};

const ID: &str = "diagnostic.smart";
const VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, Default)]
pub struct SmartProvider;

impl SmartProvider {
    pub fn new() -> Self {
        Self
    }
}

impl FindingProvider for SmartProvider {
    fn id(&self) -> &str {
        ID
    }

    fn version(&self) -> u32 {
        VERSION
    }

    fn categories(&self) -> &[FindingCategory] {
        &[FindingCategory::Diagnostic]
    }

    fn probe(
        &self,
        environment: &DiscoveryEnvironment,
        cancel: &CancelToken,
    ) -> Result<Capability> {
        let outcome = environment.tools.run("smartctl", &["--scan", "-j"], cancel);
        if parse_smart_messages(&outcome.stdout).denied {
            return Ok(Capability {
                status: CapabilityStatus::PermissionDenied,
                explanation: "smartctl needs privilege to open a device on this machine.".into(),
            });
        }
        Ok(match outcome.capability.status {
            CapabilityStatus::MissingTool => {
                missing_tool("smartctl is not installed, so disk health cannot be read.")
            }
            CapabilityStatus::PermissionDenied => outcome.capability,
            _ => available("smartctl responded."),
        })
    }

    fn discover(
        &self,
        environment: &DiscoveryEnvironment,
        cancel: &CancelToken,
    ) -> Result<DiscoveryResult> {
        let scan = environment.tools.run("smartctl", &["--scan", "-j"], cancel);
        let mut findings = Vec::new();
        let mut warnings = Vec::new();

        for device in parse_smart_scan(&scan.stdout) {
            let name = safe_text(&device, 48);
            let outcome = environment
                .tools
                .run("smartctl", &["-H", "-A", "-j", &device], cancel);
            let reported = parse_smart_messages(&outcome.stdout);
            if outcome.capability.status == CapabilityStatus::PermissionDenied || reported.denied {
                let reason = reported.message.unwrap_or(outcome.capability.explanation);
                warnings.push(Warning::new(
                    "smart-denied",
                    format!(
                        "{name} did not report its health: {}",
                        safe_text(&reason, 256)
                    ),
                ));
            } else if let Some(health) = parse_smart_health(&outcome.stdout) {
                findings.push(health_finding(&device, &health)?);
            } else {
                warnings.push(Warning::new(
                    "smart-unreadable",
                    format!(
                        "{name} answered in a form Disktop could not read a health status from."
                    ),
                ));
            }
        }

        Ok(DiscoveryResult {
            findings,
            complete: warnings.is_empty(),
            warnings,
        })
    }
}

fn health_finding(device: &str, health: &SmartHealth) -> Result<Finding> {
    let name = safe_text(device, 48);
    let mut evidence = vec![match health.passed {
        None => "smartctl reported no overall health status for this device.".into(),
        Some(passed) => format!(
            "smartctl reports overall health {}.",
            if passed { "PASSED" } else { "FAILED" }
        ),
    }];
    if let Some(model) = &health.model {
        evidence.push(format!("Model: {}.", safe_text(model, 64)));
    }
    evidence.extend(health.reallocated_sectors.map(|sectors| {
        if sectors == 0 {
            "No sectors have been reallocated.".into()
        } else {
            format!("{sectors} sectors have been reallocated, which is how a disk starts to fail.")
        }
    }));
    evidence.extend(
        health
            .percentage_used
            .map(|used| format!("{used}% of the drive's rated endurance has been used.")),
    );
    evidence.extend(
        health
            .power_on_hours
            .map(|hours| format!("{hours} hours powered on.")),
    );

    Ok(build_finding(FindingInput {
        slug: format!("device-{}", safe_slug(device, 48)),
        title: match health.passed {
            Some(false) => {
                format!("{name} reports FAILED: back it up before freeing space on it")
            }
            Some(true) => format!("{name} reports PASSED"),
            None => format!("{name} reports no health status"),
        },
        evidence,
        size: finding_size(
            None,
            SizeBasis::Unknown,
            "A health reading occupies no space.",
        )?,
        ..FindingInput::new(ID, VERSION, FindingCategory::Diagnostic)
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::fixture::{
        Tree, absent, answered, assert_printable, codes, discover, environment, output, status,
        tools,
    };
    use disktop_core::ports::providers::ToolOutput;
    use serde_json::json;

    fn environment_with(scan: ToolOutput, health: ToolOutput) -> DiscoveryEnvironment {
        let mut environment = environment(Tree::default());
        environment.tools = tools(move |name, arguments| {
            assert_eq!(name, "smartctl");
            if arguments.contains(&"--scan") {
                scan.clone()
            } else {
                assert_eq!(arguments, ["-H", "-A", "-j", "/dev/sda"]);
                health.clone()
            }
        });
        environment
    }

    fn run(health: ToolOutput) -> DiscoveryResult {
        let scan = json!({"devices": [{"name": "/dev/sda"}]}).to_string();
        let result = discover(&SmartProvider, &environment_with(answered(&scan), health));
        assert_printable(&result.findings);
        result
    }

    fn denial() -> String {
        let message = "Smartctl open device: /dev/sda failed: Permission denied";
        json!({"smartctl": {"messages": [{"string": message}]}}).to_string()
    }

    #[test]
    fn a_failing_disk_is_named_in_the_title() {
        let result = run(answered(
            &json!({
                "model_name": "Evil\u{1b}[31m Drive",
                "smart_status": {"passed": false},
                "ata_smart_attributes": {"table": [{"id": 5, "raw": {"value": 128}}]},
            })
            .to_string(),
        ));
        assert!(result.complete);
        let finding = &result.findings[0];
        assert!(finding.title.starts_with("/dev/sda reports FAILED"));
        assert!(finding.evidence[2].starts_with("128 sectors"));
        assert!(finding.available_action_ids.is_empty());
    }

    #[test]
    fn a_disk_that_does_not_answer_makes_the_result_incomplete() {
        for (health, code, text) in [
            (
                output(CapabilityStatus::PermissionDenied, "Refused.", "", Some(1)),
                "smart-denied",
                "Refused.",
            ),
            (
                output(
                    CapabilityStatus::MissingTool,
                    "smartctl failed.",
                    &denial(),
                    Some(2),
                ),
                "smart-denied",
                "Permission denied",
            ),
            (answered("{}"), "smart-unreadable", "/dev/sda"),
        ] {
            let result = run(health);
            assert!(result.findings.is_empty() && !result.complete);
            assert_eq!(codes(&result), [code]);
            assert!(result.warnings[0].message.contains(text));
        }
    }

    #[test]
    fn a_truncated_scan_names_no_device() {
        let environment = environment_with(answered("{\"devices\":[{\"name\":"), absent());
        let result = discover(&SmartProvider, &environment);
        assert!(result.complete && result.findings.is_empty());
    }

    #[test]
    fn the_probe_tells_a_denial_from_an_absent_tool() {
        for (scan, expected) in [
            (absent(), CapabilityStatus::MissingTool),
            (answered("{}"), CapabilityStatus::Available),
            (
                output(CapabilityStatus::MissingTool, "Failed.", &denial(), Some(2)),
                CapabilityStatus::PermissionDenied,
            ),
        ] {
            assert_eq!(
                status(&SmartProvider, &environment_with(scan, absent())),
                expected
            );
        }
    }
}
