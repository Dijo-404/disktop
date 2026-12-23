#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotificationOutcome {
    pub sent: bool,
    pub explanation: String,
}

pub trait NotificationPort: Send + Sync {
    fn id(&self) -> &str;
    fn send(&self, title: &str, body: &str) -> NotificationOutcome;
}
