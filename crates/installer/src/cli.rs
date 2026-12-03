//! Command-line options of the setup program.

use std::path::PathBuf;

use crate::lang::Lang;

#[derive(Default)]
pub struct Arguments {
    pub silent: bool,
    pub uninstall: bool,
    pub cameras: Option<u32>,
    pub no_audio: bool,
    pub obs_dir: Option<PathBuf>,
    pub lang: Option<&'static Lang>,
    pub help: bool,
}

pub fn parse_arguments(arguments: impl Iterator<Item = String>) -> Result<Arguments, String> {
    let mut parsed = Arguments::default();
    let mut arguments = arguments.peekable();
    while let Some(argument) = arguments.next() {
        let lower = argument.to_ascii_lowercase();
        // Accept both `--name value` and `--name=value`.
        let (name, inline) = match lower.split_once('=') {
            Some((name, _)) => (name.to_string(), argument.split_once('=').map(|(_, value)| value.to_string())),
            None => (lower, None),
        };
        let mut value = |what: &str| inline.clone().or_else(|| arguments.next()).ok_or(format!("{what} needs a value"));
        match name.as_str() {
            "--silent" | "-s" | "/s" | "/silent" | "/verysilent" => parsed.silent = true,
            "--uninstall" | "/uninstall" => parsed.uninstall = true,
            "--no-audio" => parsed.no_audio = true,
            "--cameras" => {
                let count: u32 = value("--cameras")?.parse().map_err(|_| "--cameras needs a number from 1 to 4".to_string())?;
                if !(1..=4).contains(&count) {
                    return Err("--cameras needs a number from 1 to 4".into());
                }
                parsed.cameras = Some(count);
            }
            "--obs-dir" => parsed.obs_dir = Some(PathBuf::from(value("--obs-dir")?)),
            "--lang" => parsed.lang = Some(crate::lang::by_code(&value("--lang")?).ok_or("--lang accepts en, ru or uk")?),
            "--help" | "-h" | "/?" => parsed.help = true,
            other => return Err(format!("unknown option {other}")),
        }
    }
    Ok(parsed)
}

pub const HELP: &str = "OBS Virtual Camera setup\n\n\
  (no options)       open the setup window\n\
  --silent           install without a window\n\
  --uninstall        remove instead of install\n\
  --cameras N        number of cameras to register, 1 to 4 (default: as before, or 1)\n\
  --no-audio         do not register the OBS-Audio device\n\
  --obs-dir PATH     OBS Studio folder, if it cannot be found automatically\n\
  --lang en|ru|uk    language of the window\n\n\
Exit codes: 0 done, 1 failed, 2 OBS Studio is running, 3 OBS Studio not found";

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(line: &str) -> Result<Arguments, String> {
        parse_arguments(line.split_whitespace().map(String::from))
    }

    #[test]
    fn command_line() {
        let parsed = parse("--silent --cameras 3 --no-audio --obs-dir C:\\OBS").unwrap();
        assert!(parsed.silent && parsed.no_audio && !parsed.uninstall);
        assert_eq!(parsed.cameras, Some(3));
        assert_eq!(parsed.obs_dir, Some(PathBuf::from("C:\\OBS")));

        let parsed = parse("/S --cameras=2 --uninstall").unwrap();
        assert!(parsed.silent && parsed.uninstall);
        assert_eq!(parsed.cameras, Some(2));

        assert!(parse("--cameras 5").is_err());
        assert!(parse("--cameras").is_err());
        assert!(parse("--frobnicate").is_err());
        assert!(parse("--lang ru").unwrap().lang.is_some());
        assert!(parse("--lang xx").is_err());
    }
}
