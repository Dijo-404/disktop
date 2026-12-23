#[cfg(test)]
pub(crate) mod fixture;
pub mod steam;
pub mod swap;
pub mod system_snapshots;
pub mod virtual_machines;
pub mod wine;

fn is_whole_number(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())
}
