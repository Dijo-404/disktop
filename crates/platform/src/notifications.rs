pub mod notify_send;
pub mod systemd_timer;

fn first_line(text: &str) -> &str {
    text.trim().lines().next().unwrap_or_default()
}

#[cfg(test)]
mod testing {
    use crate::process::CommandOutcome;
    use disktop_core::domain::models::{Capability, CapabilityStatus};

    pub fn answer(exit_code: Option<i32>, stderr: &str) -> CommandOutcome {
        CommandOutcome {
            capability: Capability {
                status: CapabilityStatus::Available,
                explanation: String::new(),
            },
            stdout: String::new(),
            stderr: stderr.into(),
            exit_code,
        }
    }
}
