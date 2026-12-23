# Security policy

Disktop reads your disks and can change files after you review a plan. Please treat these
as security problems:

- a way around protected paths, or a file removed that nobody reviewed;
- a cleanup preview that does not match what happens;
- a damaged restore;
- a command built from a file name or from a plan file;
- a password that reaches a log, a file, an argument or an error message;
- an administrator scan that can write, delete, or do anything except scan.

[docs/threat-model.md](docs/threat-model.md) lists the risks that are already known and
accepted.

## Supported versions

Security fixes go to the latest published release. That is `1.0.0` today. `2.0.0` is in
development. Builds from this repository and CI artifacts are not supported releases.

## Private reporting

Use **Report a vulnerability** under the repository's Security tab, if it is there.
Otherwise contact the repository owner privately before you open a public issue.

Include the version or commit, your distribution and kernel, how Disktop was installed, the
steps in a temporary directory, and what you expected. Leave out real file names, home
paths, passwords and other personal data.

Do not reproduce a destructive bug on real files. Maintainers use temporary directories,
mount namespaces or virtual machines, and agree on disclosure after a fix is ready.
