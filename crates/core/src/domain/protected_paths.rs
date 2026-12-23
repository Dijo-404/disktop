use super::errors::OperationFailureCode;
use super::paths::{RawPath, is_absolute_normalized, is_within, path_segments};

pub const PROTECTED_ROOTS: [&str; 19] = [
    "/", "/bin", "/boot", "/dev", "/efi", "/etc", "/lib", "/lib32", "/lib64", "/libx32", "/opt",
    "/proc", "/root", "/run", "/sbin", "/srv", "/sys", "/usr", "/var",
];

pub const SHARED_CONTAINER_ROOTS: [&str; 6] =
    ["/home", "/media", "/mnt", "/run/media", "/tmp", "/var/tmp"];

pub fn is_protected_system_path(bytes: &[u8]) -> bool {
    bytes == b"/"
        || PROTECTED_ROOTS[1..]
            .iter()
            .any(|root| is_within(root.as_bytes(), bytes))
}

pub fn is_shared_container_root(bytes: &[u8]) -> bool {
    SHARED_CONTAINER_ROOTS
        .iter()
        .any(|root| root.as_bytes() == bytes)
}

pub fn is_protected_destination(bytes: &[u8]) -> bool {
    let on_removable_disk = is_within(b"/run/media", bytes) && path_segments(bytes).len() >= 4;
    is_protected_system_path(bytes) && !on_removable_disk
}

pub fn is_refused_as_allowed_root(path: &str) -> bool {
    let bytes = path.as_bytes();
    !is_absolute_normalized(bytes)
        || is_shared_container_root(bytes)
        || is_protected_system_path(bytes)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProtectedPathContext {
    pub home_directory: RawPath,
    pub allowed_roots: Vec<RawPath>,
    pub mount_roots: Vec<RawPath>,
    pub excluded_roots: Vec<RawPath>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TargetVerdict {
    Allowed,
    Refused {
        code: OperationFailureCode,
        reason: String,
    },
}

pub fn classify_generic_target(target: &RawPath, context: &ProtectedPathContext) -> TargetVerdict {
    let bytes = target.bytes();
    if context.mount_roots.is_empty() || context.excluded_roots.is_empty() {
        return invalid(
            "The mount and excluded-root context is incomplete, so no target can be cleared",
        );
    }
    if !is_absolute_normalized(bytes) {
        return invalid("A target must be an absolute path with no empty, '.', or '..' segment");
    }
    if is_shared_container_root(bytes) {
        return protected(
            "The target is a shared container root holding other accounts' or programs' data",
        );
    }
    if is_protected_system_path(bytes) {
        return protected("The target is a protected system root or below one");
    }
    let home = context.home_directory.bytes();
    if bytes == home {
        return protected("The home directory itself is never a cleanup target");
    }
    if is_within(bytes, home) {
        return protected("The target contains the home directory");
    }
    for mount in &context.mount_roots {
        if bytes == mount.bytes() {
            return protected("The target is a mount root");
        }
        if is_within(bytes, mount.bytes()) {
            return protected("The target has another filesystem's mount point below it");
        }
    }
    for excluded in &context.excluded_roots {
        if is_within(excluded.bytes(), bytes) {
            return protected(
                "The target is inside Trash, Disktop state, or another excluded root",
            );
        }
        if is_within(bytes, excluded.bytes()) {
            return protected(format!(
                "The target contains {}, which is Trash, Disktop state, or another excluded root",
                excluded.display()
            ));
        }
    }
    if context.allowed_roots.contains(target) {
        return protected("An allowed root is the scope of cleanup, never its target");
    }
    let container = context
        .allowed_roots
        .iter()
        .find(|root| is_within(root.bytes(), bytes));
    match container {
        None => protected("The target is outside every allowed root"),
        Some(root) if is_shared_container_root(root.bytes()) => {
            protected("A shared container root cannot be widened into an allowed root")
        }
        Some(_) => TargetVerdict::Allowed,
    }
}

pub fn classify_destination(
    destination: &RawPath,
    context: &ProtectedPathContext,
) -> TargetVerdict {
    let bytes = destination.bytes();
    if context.mount_roots.is_empty() || context.excluded_roots.is_empty() {
        return invalid(
            "The mount and excluded-root context is incomplete, so no destination can be approved",
        );
    }
    if !is_absolute_normalized(bytes) {
        return invalid(
            "A destination must be an absolute path with no empty, '.', or '..' segment",
        );
    }
    if is_shared_container_root(bytes) {
        return protected(
            "The destination is a shared container root holding other accounts' or programs' data; publish into a directory inside it instead",
        );
    }
    if is_protected_destination(bytes) {
        return protected("The destination is a protected system root or below one");
    }
    if context
        .excluded_roots
        .iter()
        .any(|excluded| is_within(excluded.bytes(), bytes))
    {
        return protected(
            "The destination is inside Trash, Disktop state, or another excluded root",
        );
    }
    TargetVerdict::Allowed
}

fn invalid(reason: &str) -> TargetVerdict {
    TargetVerdict::Refused {
        code: OperationFailureCode::InvalidPlan,
        reason: reason.into(),
    }
}

fn protected(reason: impl Into<String>) -> TargetVerdict {
    TargetVerdict::Refused {
        code: OperationFailureCode::ProtectedPath,
        reason: reason.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use OperationFailureCode::{InvalidPlan, ProtectedPath};

    fn paths(values: &[&str]) -> Vec<RawPath> {
        values
            .iter()
            .map(|value| RawPath::from_utf8(value))
            .collect()
    }

    fn context() -> ProtectedPathContext {
        ProtectedPathContext {
            home_directory: RawPath::from_utf8("/home/example"),
            allowed_roots: paths(&["/home/example", "/media/work"]),
            mount_roots: paths(&["/", "/home", "/media/work"]),
            excluded_roots: paths(&[
                "/home/example/.local/share/Trash",
                "/home/example/.local/state/disktop",
            ]),
        }
    }

    fn refusal(verdict: TargetVerdict) -> Option<OperationFailureCode> {
        match verdict {
            TargetVerdict::Allowed => None,
            TargetVerdict::Refused { code, .. } => Some(code),
        }
    }

    fn target(path: &str, context: &ProtectedPathContext) -> Option<OperationFailureCode> {
        refusal(classify_generic_target(&RawPath::from_utf8(path), context))
    }

    fn destination(path: &str, context: &ProtectedPathContext) -> Option<OperationFailureCode> {
        refusal(classify_destination(&RawPath::from_utf8(path), context))
    }

    #[test]
    fn targets_are_judged_against_the_whole_policy() {
        for (path, expected) in [
            ("/home/example/.cache/pip", None),
            ("/media/work/build-output", None),
            ("/home/example/Downloads", None),
            ("/usr/lib/systemd", Some(ProtectedPath)),
            ("/etc/passwd", Some(ProtectedPath)),
            ("/boot/vmlinuz", Some(ProtectedPath)),
            ("/var/log/syslog", Some(ProtectedPath)),
            ("/home/example", Some(ProtectedPath)),
            ("/media/work", Some(ProtectedPath)),
            ("/home/example/.local/share/Trash", Some(ProtectedPath)),
            (
                "/home/example/.local/share/Trash/files/old",
                Some(ProtectedPath),
            ),
            (
                "/home/example/.local/state/disktop/journal",
                Some(ProtectedPath),
            ),
            ("/home/other/Downloads", Some(ProtectedPath)),
            ("/srv/data", Some(ProtectedPath)),
            ("/home/example-backup/data", Some(ProtectedPath)),
            ("/usrlocal/data", Some(ProtectedPath)),
            ("/home/example/../../etc", Some(InvalidPlan)),
            ("home/example/x", Some(InvalidPlan)),
            ("/home/example/", Some(InvalidPlan)),
            ("/home/example//x", Some(InvalidPlan)),
        ] {
            assert_eq!(target(path, &context()), expected, "{path}");
        }
        for root in PROTECTED_ROOTS.iter().chain(&SHARED_CONTAINER_ROOTS) {
            assert_eq!(target(root, &context()), Some(ProtectedPath), "{root}");
        }
        assert_eq!(
            classify_generic_target(&RawPath::from_bytes(b"/home/example/\xff"), &context()),
            TargetVerdict::Allowed
        );
    }

    #[test]
    fn a_target_containing_trash_state_or_home_is_refused() {
        for path in [
            "/home/example/.local",
            "/home/example/.local/share",
            "/home/example/.local/state",
        ] {
            assert_eq!(target(path, &context()), Some(ProtectedPath), "{path}");
        }
        assert_eq!(target("/home/example/.local/share/app", &context()), None);
        let TargetVerdict::Refused { reason, .. } = classify_generic_target(
            &RawPath::from_utf8("/home/example/.local/share"),
            &context(),
        ) else {
            panic!("the parent of Trash was allowed");
        };
        assert!(
            reason.contains("/home/example/.local/share/Trash"),
            "{reason}"
        );

        let nested_home = ProtectedPathContext {
            home_directory: RawPath::from_utf8("/data/users/me"),
            allowed_roots: paths(&["/data"]),
            mount_roots: paths(&["/"]),
            excluded_roots: paths(&["/data/users/me/.local/share/Trash"]),
        };
        assert_eq!(
            classify_generic_target(&RawPath::from_utf8("/data/users"), &nested_home),
            protected("The target contains the home directory")
        );
        assert_eq!(target("/data/users/other", &nested_home), None);
    }

    #[test]
    fn an_allowed_root_is_never_itself_a_target() {
        let context = ProtectedPathContext {
            allowed_roots: paths(&["/home/example", "/data/projects"]),
            mount_roots: paths(&["/"]),
            ..context()
        };
        assert_eq!(target("/data/projects", &context), Some(ProtectedPath));
        assert_eq!(target("/data/projects/app", &context), None);
    }

    #[test]
    fn a_shared_container_root_is_never_widened() {
        let widened = ProtectedPathContext {
            allowed_roots: paths(&["/home"]),
            mount_roots: paths(&["/"]),
            ..context()
        };
        for path in ["/home", "/home/otheruser", "/home/otheruser/.ssh"] {
            assert_eq!(target(path, &widened), Some(ProtectedPath), "{path}");
        }
        for root in SHARED_CONTAINER_ROOTS.iter().chain(&[
            "/run/media/me/USB",
            "/",
            "/usr/local",
            "relative",
            "/home/a/",
        ]) {
            assert!(is_refused_as_allowed_root(root), "{root}");
        }
        assert!(!is_refused_as_allowed_root("/media/work"));
    }

    #[test]
    fn a_directory_with_a_mount_below_it_is_refused() {
        let mut context = context();
        context
            .mount_roots
            .push(RawPath::from_utf8("/home/example/projects/data"));
        assert_eq!(
            classify_generic_target(&RawPath::from_utf8("/home/example/projects"), &context),
            protected("The target has another filesystem's mount point below it")
        );
        assert_eq!(target("/home/example/projects-old", &context), None);
        assert_eq!(target("/home/example/projects/data/cache", &context), None);
    }

    #[test]
    fn an_incomplete_context_fails_closed() {
        for incomplete in [
            ProtectedPathContext {
                mount_roots: vec![],
                ..context()
            },
            ProtectedPathContext {
                excluded_roots: vec![],
                ..context()
            },
        ] {
            assert_eq!(
                target("/home/example/.cache", &incomplete),
                Some(InvalidPlan)
            );
            assert_eq!(destination("/mnt/archive", &incomplete), Some(InvalidPlan));
        }
    }

    #[test]
    fn a_destination_may_be_anywhere_this_user_would_publish() {
        for (path, expected) in [
            ("/mnt/archive", None),
            ("/media/work", None),
            ("/home/example", None),
            ("/run/media/me/USB", None),
            ("/run/media/me/USB/archive", None),
            ("/run/media", Some(ProtectedPath)),
            ("/run/media/me", Some(ProtectedPath)),
            ("/run/mediafake/dj/USB", Some(ProtectedPath)),
            ("/run/user/1000/x", Some(ProtectedPath)),
            ("/etc", Some(ProtectedPath)),
            ("/usr/local", Some(ProtectedPath)),
            ("/boot", Some(ProtectedPath)),
            ("/", Some(ProtectedPath)),
            ("/mnt", Some(ProtectedPath)),
            ("/media", Some(ProtectedPath)),
            (
                "/home/example/.local/share/Trash/files",
                Some(ProtectedPath),
            ),
            ("relative/path", Some(InvalidPlan)),
            ("/mnt/../etc", Some(InvalidPlan)),
            ("/mnt/./archive", Some(InvalidPlan)),
        ] {
            assert_eq!(destination(path, &context()), expected, "{path}");
        }
    }
}
