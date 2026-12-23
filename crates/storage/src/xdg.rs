use disktop_core::{Error, Result};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

pub const PRIVATE_DIRECTORY_MODE: u32 = 0o700;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisktopLocations {
    pub config_directory: PathBuf,
    pub config_file: PathBuf,
    pub data_directory: PathBuf,
    pub cache_directory: PathBuf,
    pub state_directory: PathBuf,
}

pub fn resolve_locations(
    variable: impl Fn(&str) -> Option<OsString>,
    home_directory: &Path,
) -> Result<DisktopLocations> {
    if !home_directory.is_absolute() {
        return Err(Error::Invalid(
            "Disktop needs an absolute home directory to place its files".into(),
        ));
    }
    let base = |name: &str, fallback: &str| {
        variable(name)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .unwrap_or_else(|| home_directory.join(fallback))
            .join("disktop")
    };
    let config_directory = base("XDG_CONFIG_HOME", ".config");
    Ok(DisktopLocations {
        config_file: config_directory.join("config.toml"),
        config_directory,
        data_directory: base("XDG_DATA_HOME", ".local/share"),
        cache_directory: base("XDG_CACHE_HOME", ".cache"),
        state_directory: base("XDG_STATE_HOME", ".local/state"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn located(variables: &[(&str, &str)]) -> [String; 5] {
        let found = resolve_locations(
            |name| {
                let (_, value) = variables.iter().find(|(key, _)| *key == name)?;
                Some(value.into())
            },
            Path::new("/home/example"),
        )
        .unwrap();
        [
            found.config_directory,
            found.config_file,
            found.data_directory,
            found.cache_directory,
            found.state_directory,
        ]
        .map(|path| path.to_str().unwrap().to_owned())
    }

    #[test]
    fn xdg_variables_win_unless_unset_or_relative() {
        assert_eq!(
            located(&[
                ("XDG_CONFIG_HOME", "/xdg/config"),
                ("XDG_DATA_HOME", "/xdg/data"),
                ("XDG_CACHE_HOME", "/xdg/cache"),
                ("XDG_STATE_HOME", "/xdg/state"),
            ]),
            [
                "/xdg/config/disktop",
                "/xdg/config/disktop/config.toml",
                "/xdg/data/disktop",
                "/xdg/cache/disktop",
                "/xdg/state/disktop",
            ]
        );
        for variables in [&[][..], &[("XDG_STATE_HOME", "relative/state")]] {
            assert_eq!(
                located(variables),
                [
                    "/home/example/.config/disktop",
                    "/home/example/.config/disktop/config.toml",
                    "/home/example/.local/share/disktop",
                    "/home/example/.cache/disktop",
                    "/home/example/.local/state/disktop",
                ]
            );
        }
    }

    #[test]
    fn a_missing_home_directory_is_an_explicit_failure() {
        let error = resolve_locations(|_| None, Path::new("")).unwrap_err();
        assert!(error.to_string().contains("home directory"));
    }
}
