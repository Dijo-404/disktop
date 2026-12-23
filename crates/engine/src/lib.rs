mod actions;
mod archive;
mod base64;
mod content;
mod directory_names;
mod duplicates;
mod guard;
mod index;
mod inode_map;
mod journal;
mod manager;
mod mounts;
mod protocol;
mod query;
mod reader;
mod subtree;
mod sys;
mod transfer;
mod walk;

#[cfg(test)]
mod testing;

use std::ffi::OsString;
use std::io;

pub fn run_stdio() {
    let arguments: Vec<OsString> = std::env::args_os().skip(2).collect();
    let operations = operations_for(&arguments).unwrap_or_else(|message| {
        eprintln!("disktop __engine: {message}");
        std::process::exit(1);
    });
    sys::raise_descriptor_limit();
    if let Err(error) = protocol::serve(io::stdin().lock(), io::stdout(), operations) {
        eprintln!("disktop __engine: protocol I/O failed: {error}");
        std::process::exit(1);
    }
}

fn operations_for(arguments: &[OsString]) -> Result<&'static [&'static str], String> {
    match arguments {
        [] => Ok(protocol::SUPPORTED_OPERATIONS),
        [flag, identity] if flag == "--reader" => {
            identity
                .to_str()
                .and_then(reader::Reader::parse)
                .ok_or("--reader takes UID:GID:GROUP,GROUP of an ordinary user")?
                .become_reader()
                .map_err(|error| format!("administrator reader refused to start: {error}"))?;
            Ok(protocol::READER_OPERATIONS)
        }
        _ => Err("unknown arguments".to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_engine_takes_no_arguments_or_a_reader_identity() {
        let words = |list: &[&str]| list.iter().map(OsString::from).collect::<Vec<_>>();
        assert_eq!(operations_for(&[]).unwrap(), protocol::SUPPORTED_OPERATIONS);
        for refused in [
            &["--reader"][..],
            &["--reader", "0:0:0"],
            &["--reader", "1000:1000:", "extra"],
            &["--writer", "1000:1000:"],
        ] {
            assert!(operations_for(&words(refused)).is_err(), "{refused:?}");
        }
    }
}
