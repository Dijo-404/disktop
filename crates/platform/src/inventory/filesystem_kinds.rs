const PSEUDO_TYPES: &[&str] = &[
    "autofs",
    "bpf",
    "binfmt_misc",
    "configfs",
    "debugfs",
    "devpts",
    "devtmpfs",
    "efivarfs",
    "fuse.gvfsd-fuse",
    "fuse.portal",
    "fusectl",
    "hugetlbfs",
    "mqueue",
    "nsfs",
    "proc",
    "pstore",
    "ramfs",
    "rpc_pipefs",
    "securityfs",
    "selinuxfs",
    "sysfs",
    "tracefs",
];

const NETWORK_TYPES: &[&str] = &[
    "9p",
    "afs",
    "afpfs",
    "beegfs",
    "ceph",
    "cifs",
    "coda",
    "fuse.cephfs",
    "fuse.glusterfs",
    "fuse.rclone",
    "fuse.s3fs",
    "fuse.sshfs",
    "gfs2",
    "glusterfs",
    "lustre",
    "ncpfs",
    "nfs",
    "nfs4",
    "ocfs2",
    "orangefs",
    "smb3",
    "smbfs",
];

const WINDOWS_TYPES: &[&str] = &["9p", "drvfs", "drv_fs", "virtiofs"];

pub fn is_pseudo_filesystem(kind: &str) -> bool {
    PSEUDO_TYPES.contains(&kind) || kind.starts_with("cgroup")
}

pub fn is_network_filesystem(kind: &str) -> bool {
    NETWORK_TYPES.contains(&kind)
}

pub fn is_loop_image(source: &str) -> bool {
    source.starts_with("/dev/loop")
}

pub fn is_windows_mount(kind: &str, mount_point: &str) -> bool {
    WINDOWS_TYPES.contains(&kind) && (mount_point == "/mnt" || mount_point.starts_with("/mnt/"))
}
