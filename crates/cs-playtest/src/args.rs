//! Command-line options (TST-046): the Linux script's options, plus `--no-client` and `--keep` (TST-046A).

use std::ffi::OsString;
use std::path::PathBuf;

pub const USAGE: &str = "\
Usage:
  cs-playtest --crescent <assets-checkout> [--repack] [--keep [<run-folder>]] [--trace-anim] [--no-client]
  cs-playtest --package-store <release-dir-or-store> [--keep [<run-folder>]] [--trace-anim] [--no-client]
  cs-playtest --print-store-copy <release-dir>     (Linux)
  cs-playtest --stop
  cs-playtest --help

Start a fresh loopback realm and keep it running in this terminal. Stop it with
Ctrl-C (or Ctrl-Break on Windows) or with --stop from another terminal of the
same user.
  --repack      rebuild the assets package even when it is already cached
  --keep        continue the last run, or the run folder given, instead of a fresh
                realm: its accounts, characters and items are kept
  --trace-anim  add the client's own-animation trace (developer mode) to the client
  --no-client   print the client command without starting the client
";

#[derive(Debug, PartialEq, Eq)]
pub enum Mode {
    Crescent { assets: PathBuf, repack: bool },
    PackageStore(PathBuf),
    PrintStoreCopy(PathBuf),
    Stop,
    Help,
}

/// Which earlier run `--keep` continues (TST-046A).
#[derive(Debug, PartialEq, Eq)]
pub enum Keep {
    /// The last run the tool recorded.
    Last,
    /// The run folder given.
    Run(PathBuf),
}

#[derive(Debug, PartialEq, Eq)]
pub struct Options {
    pub mode: Mode,
    pub trace_anim: bool,
    pub start_client: bool,
    /// `--keep [<run folder>]`: continue an earlier run instead of starting a fresh realm.
    pub keep: Option<Keep>,
}

pub fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Options, String> {
    let mut args = args.into_iter().peekable();
    // `--keep [<run folder>]` may also come first, before the content option.
    let mut keep = None;
    let mut mode = args.next().ok_or_else(|| "expected an option".to_owned())?;
    if mode == "--keep" {
        keep = Some(keep_value(&mut args));
        mode = args
            .next()
            .ok_or_else(|| "expected --crescent or --package-store".to_owned())?;
    }
    let mut value = |what: &str| {
        args.next()
            .filter(|value| !value.as_encoded_bytes().starts_with(b"--"))
            .map(PathBuf::from)
            .ok_or_else(|| format!("expected {what}"))
    };
    let (mode, flags): (Mode, &[&str]) = match mode.to_str() {
        Some("-h" | "--help") => (Mode::Help, &[]),
        Some("--stop") => (Mode::Stop, &[]),
        Some("--print-store-copy") => (Mode::PrintStoreCopy(value("a release directory")?), &[]),
        Some("--crescent") => (
            Mode::Crescent {
                assets: value("an assets checkout")?,
                repack: false,
            },
            &["--repack", "--keep", "--trace-anim", "--no-client"],
        ),
        Some("--package-store") => (
            Mode::PackageStore(value("a release directory or store")?),
            &["--keep", "--trace-anim", "--no-client"],
        ),
        _ => return Err(format!("unknown option {}", mode.to_string_lossy())),
    };
    if keep.is_some() && !flags.contains(&"--keep") {
        return Err("--keep goes with --crescent or --package-store".to_owned());
    }
    let mut options = Options {
        mode,
        trace_anim: false,
        start_client: true,
        keep,
    };
    while let Some(flag) = args.next() {
        let known = flag.to_str().filter(|flag| flags.contains(flag));
        match known {
            Some("--keep") => {
                if options.keep.is_some() {
                    return Err("--keep is given twice".to_owned());
                }
                options.keep = Some(keep_value(&mut args));
            }
            Some("--repack") => {
                if let Mode::Crescent { repack, .. } = &mut options.mode {
                    *repack = true;
                }
            }
            Some("--trace-anim") => options.trace_anim = true,
            Some("--no-client") => options.start_client = false,
            _ => return Err(format!("unexpected argument {}", flag.to_string_lossy())),
        }
    }
    Ok(options)
}

/// The optional run folder after `--keep`: the next argument unless it is another option.
fn keep_value(args: &mut std::iter::Peekable<impl Iterator<Item = OsString>>) -> Keep {
    match args.next_if(|value| !value.as_encoded_bytes().starts_with(b"--")) {
        Some(folder) => Keep::Run(PathBuf::from(folder)),
        None => Keep::Last,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_strs(args: &[&str]) -> Result<Options, String> {
        parse(args.iter().map(OsString::from))
    }

    #[test]
    fn tst_046_accepts_the_script_options_and_rejects_others() {
        let options = parse_strs(&["--crescent", "assets", "--repack", "--no-client"]).unwrap();
        assert_eq!(
            options.mode,
            Mode::Crescent {
                assets: "assets".into(),
                repack: true
            }
        );
        assert!(!options.start_client && !options.trace_anim);
        let options = parse_strs(&["--package-store", "store", "--trace-anim"]).unwrap();
        assert_eq!(options.mode, Mode::PackageStore("store".into()));
        assert!(options.trace_anim && options.start_client);
        assert_eq!(parse_strs(&["--stop"]).unwrap().mode, Mode::Stop);
        // --repack applies only to a packed checkout, and --stop takes nothing.
        assert!(parse_strs(&["--package-store", "store", "--repack"]).is_err());
        assert!(parse_strs(&["--stop", "--no-client"]).is_err());
        assert!(parse_strs(&["--crescent"]).is_err());
        assert!(parse_strs(&["--crescent", "--repack"]).is_err());
        assert!(parse_strs(&["--bogus"]).is_err());
        assert_eq!(parse_strs(&["--crescent", "assets"]).unwrap().keep, None);
    }

    #[test]
    fn tst_046a_keep_takes_an_optional_run_folder() {
        // Without a folder: the last run, wherever --keep stands among the flags.
        let options = parse_strs(&["--crescent", "assets", "--keep", "--no-client"]).unwrap();
        assert_eq!(options.keep, Some(Keep::Last));
        assert!(!options.start_client);
        assert_eq!(
            parse_strs(&["--crescent", "assets", "--keep"]).unwrap().keep,
            Some(Keep::Last)
        );
        // With a folder.
        let options = parse_strs(&[
            "--package-store",
            "store",
            "--keep",
            "run.0a1b2c3d",
            "--trace-anim",
        ])
        .unwrap();
        assert_eq!(options.keep, Some(Keep::Run("run.0a1b2c3d".into())));
        assert_eq!(options.mode, Mode::PackageStore("store".into()));
        assert!(options.trace_anim);
        // Before the content option.
        let options = parse_strs(&["--keep", "old-run", "--crescent", "assets", "--repack"]).unwrap();
        assert_eq!(options.keep, Some(Keep::Run("old-run".into())));
        assert_eq!(
            options.mode,
            Mode::Crescent {
                assets: "assets".into(),
                repack: true
            }
        );
        assert_eq!(
            parse_strs(&["--keep", "--crescent", "assets"]).unwrap().keep,
            Some(Keep::Last)
        );
        // Only with a realm start, and only once.
        assert!(parse_strs(&["--stop", "--keep"]).is_err());
        assert!(parse_strs(&["--keep", "--stop"]).is_err());
        assert!(parse_strs(&["--keep"]).is_err());
        assert!(parse_strs(&["--crescent", "assets", "--keep", "--keep"]).is_err());
        assert!(parse_strs(&["--keep", "a", "--crescent", "assets", "--keep", "b"]).is_err());
    }
}
