pub mod parsers;

use std::sync::{Arc, Mutex, PoisonError};

use disktop_core::domain::models::{Capability, CapabilityStatus};
use disktop_core::ports::packages::{InstalledPackage, ManagerInventory, PackageInventoryPort};
use disktop_core::ports::providers::ToolPort;
use disktop_core::{CancelToken, Error, Result};
use parsers::{
    lists_nothing, parse_dpkg, parse_flatpak, parse_npm_global, parse_pacman, parse_pip, parse_rpm,
    parse_snap,
};

struct ManagerSpec {
    manager: &'static str,
    tool: &'static str,
    arguments: &'static [&'static str],
    parse: fn(&str) -> Vec<InstalledPackage>,
    size_meaning: &'static str,
}

const MANAGERS: [ManagerSpec; 7] = [
    ManagerSpec {
        manager: "dpkg",
        tool: "dpkg-query",
        arguments: &["-W", "-f=${Package}\t${Installed-Size}\t${Status}\n"],
        parse: parse_dpkg,
        size_meaning: "dpkg's Installed-Size: the unpacked size the package declares, which is not what it occupies on this filesystem.",
    },
    ManagerSpec {
        manager: "rpm",
        tool: "rpm",
        arguments: &["-qa", "--qf", "%{NAME}\t%{SIZE}\n"],
        parse: parse_rpm,
        size_meaning: "rpm's SIZE: the sum of the package's file sizes, not their blocks on disk.",
    },
    ManagerSpec {
        manager: "pacman",
        tool: "pacman",
        arguments: &["-Qi"],
        parse: parse_pacman,
        size_meaning: "pacman's Installed Size: the sum of the package's file sizes, not their blocks on disk.",
    },
    ManagerSpec {
        manager: "snap",
        tool: "snap",
        arguments: &["list"],
        parse: parse_snap,
        size_meaning: "snap list reports no size, so these packages are counted and not measured.",
    },
    ManagerSpec {
        manager: "flatpak",
        tool: "flatpak",
        arguments: &["list", "--columns=application,size,origin"],
        parse: parse_flatpak,
        size_meaning: "Flatpak's own figure, which is deduplicated across runtimes: removing one application frees less than its size.",
    },
    ManagerSpec {
        manager: "npm",
        tool: "npm",
        arguments: &["ls", "-g", "--depth=0", "--json"],
        parse: parse_npm_global,
        size_meaning: "npm reports no size for a global package, so these are counted and not measured.",
    },
    ManagerSpec {
        manager: "pip",
        tool: "pip",
        arguments: &["list", "--format=json"],
        parse: parse_pip,
        size_meaning: "pip reports no size, so these packages are counted and not measured.",
    },
];

pub struct PackageInventory {
    tools: Arc<dyn ToolPort>,
    latest: Mutex<Option<(CancelToken, Vec<ManagerInventory>)>>,
}

impl PackageInventory {
    pub fn new(tools: Arc<dyn ToolPort>) -> Self {
        Self {
            tools,
            latest: Mutex::default(),
        }
    }

    fn ask(&self, spec: &ManagerSpec, cancel: &CancelToken) -> Result<ManagerInventory> {
        check(cancel)?;
        let mut outcome = self.tools.run(spec.tool, spec.arguments, cancel);
        check(cancel)?;
        let mut packages = Vec::new();
        // npm exits 1 when a dependency is out of range, after listing every package.
        let npm_listed = spec.manager == "npm" && outcome.exit_code == Some(1);
        if outcome.capability.status == CapabilityStatus::Available || npm_listed {
            packages = (spec.parse)(&outcome.stdout);
            if npm_listed && !packages.is_empty() {
                outcome.capability = Capability {
                    status: CapabilityStatus::Available,
                    explanation: format!("{} listed its packages.", spec.tool),
                };
            }
        }
        let available = outcome.capability.status == CapabilityStatus::Available;
        let unreadable = available
            && packages.is_empty()
            && !outcome.stdout.trim().is_empty()
            && !lists_nothing(&outcome.stdout);
        if unreadable {
            outcome.capability = Capability {
                status: CapabilityStatus::MissingTool,
                explanation: format!(
                    "{} answered in a format Disktop does not recognise, so its packages were not counted.",
                    spec.tool
                ),
            };
        }
        let absent = outcome.capability.explanation.contains("was not found in");
        Ok(ManagerInventory {
            manager: spec.manager.into(),
            capability: outcome.capability,
            failed: !absent && (unreadable || !available),
            packages,
            size_meaning: spec.size_meaning.into(),
        })
    }
}

impl PackageInventoryPort for PackageInventory {
    fn list(&self, cancel: &CancelToken) -> Result<Vec<ManagerInventory>> {
        check(cancel)?;
        let mut latest = self.latest.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((task, reading)) = &*latest
            && task.is_same(cancel)
        {
            return Ok(reading.clone());
        }
        let reading = MANAGERS
            .iter()
            .map(|spec| self.ask(spec, cancel))
            .collect::<Result<Vec<_>>>()?;
        *latest = Some((cancel.clone(), reading.clone()));
        Ok(reading)
    }
}

fn check(cancel: &CancelToken) -> Result<()> {
    if cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use disktop_core::ports::providers::ToolOutput;

    #[derive(Default)]
    struct Tools {
        asked: Mutex<Vec<String>>,
        cancels_on: Option<&'static str>,
    }

    impl ToolPort for Tools {
        fn run(&self, name: &str, _arguments: &[&str], cancel: &CancelToken) -> ToolOutput {
            self.asked.lock().unwrap().push(name.into());
            if self.cancels_on == Some(name) {
                cancel.cancel();
            }
            let stdout = match name {
                "npm" => {
                    return ToolOutput {
                        capability: Capability {
                            status: CapabilityStatus::MissingTool,
                            explanation: "npm failed: ELSPROBLEMS".into(),
                        },
                        stdout: r#"{"dependencies":{"eslint":{}}}"#.into(),
                        stderr: String::new(),
                        exit_code: Some(1),
                    };
                }
                "dpkg-query" => Some("bash\t1800\tinstall ok installed\n"),
                "rpm" => Some("\t\n\tnonsense\n"),
                "snap" => Some(""),
                _ => None,
            };
            ToolOutput {
                capability: Capability {
                    status: if stdout.is_some() {
                        CapabilityStatus::Available
                    } else {
                        CapabilityStatus::MissingTool
                    },
                    explanation: match name {
                        "pip" => "pip was not found in /usr/bin.".into(),
                        _ => format!("{name} spoke"),
                    },
                },
                stdout: stdout.unwrap_or("ignored").into(),
                stderr: String::new(),
                exit_code: stdout.map(|_| 0),
            }
        }
    }

    #[test]
    fn a_manager_that_cannot_answer_keeps_its_row_and_its_reason() {
        let inventory = PackageInventory::new(Arc::new(Tools::default()));
        let rows = inventory.list(&CancelToken::new()).unwrap();
        let names: Vec<_> = rows.iter().map(|row| row.manager.as_str()).collect();
        assert_eq!(
            names,
            ["dpkg", "rpm", "pacman", "snap", "flatpak", "npm", "pip"]
        );
        assert_eq!(rows[1].capability.status, CapabilityStatus::MissingTool);
        assert!(
            rows[1]
                .capability
                .explanation
                .contains("format Disktop does not recognise")
        );
        assert_eq!(rows[2].capability.explanation, "pacman spoke");
        assert_eq!(rows[3].capability.status, CapabilityStatus::Available);
        let counts: Vec<_> = rows
            .iter()
            .map(|row| (row.packages.len(), row.failed))
            .collect();
        assert_eq!(
            counts,
            [
                (1, false),
                (0, true),
                (0, true),
                (0, false),
                (0, true),
                (1, false),
                (0, false)
            ]
        );
        assert_eq!(rows[5].capability.status, CapabilityStatus::Available);
    }

    #[test]
    fn one_task_asks_once_and_a_new_task_asks_again() {
        let tools = Arc::new(Tools::default());
        let inventory = PackageInventory::new(tools.clone());
        let task = CancelToken::new();
        assert_eq!(inventory.list(&task), inventory.list(&task.clone()));
        assert_eq!(tools.asked.lock().unwrap().len(), MANAGERS.len());
        inventory.list(&CancelToken::new()).unwrap();
        assert_eq!(tools.asked.lock().unwrap().len(), 2 * MANAGERS.len());
        task.cancel();
        assert_eq!(inventory.list(&task), Err(Error::Cancelled));
    }

    #[test]
    fn cancelling_stops_before_the_next_manager() {
        let tools = Arc::new(Tools {
            cancels_on: Some("rpm"),
            ..Tools::default()
        });
        let inventory = PackageInventory::new(tools.clone());
        assert_eq!(inventory.list(&CancelToken::new()), Err(Error::Cancelled));
        assert_eq!(*tools.asked.lock().unwrap(), ["dpkg-query", "rpm"]);
    }
}
