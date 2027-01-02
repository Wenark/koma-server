use std::path::PathBuf;

pub(crate) struct Args {
    pub(crate) autostart: bool,
    pub(crate) no_browser: bool,
    #[cfg_attr(
        not(target_os = "windows"),
        expect(dead_code, reason = "only consumed by the Windows tray")
    )]
    pub(crate) no_tray: bool,
    pub(crate) data_dir: Option<PathBuf>,
}

impl Args {
    pub(crate) fn opens_browser(&self) -> bool {
        !self.autostart && !self.no_browser
    }
}

pub(crate) fn parse<I: IntoIterator<Item = String>>(args: I) -> Result<Args, String> {
    let mut parsed = Args {
        autostart: false,
        no_browser: false,
        no_tray: false,
        data_dir: None,
    };
    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--autostart" => parsed.autostart = true,
            "--no-browser" => parsed.no_browser = true,
            "--no-tray" => parsed.no_tray = true,
            "--data-dir" => {
                let value = iter
                    .next()
                    .filter(|value| !value.is_empty())
                    .ok_or_else(|| String::from("missing path for --data-dir"))?;
                parsed.data_dir = Some(PathBuf::from(value));
            }
            _ => {
                if let Some(value) = arg.strip_prefix("--data-dir=") {
                    if value.is_empty() {
                        return Err(String::from("missing path for --data-dir"));
                    }
                    parsed.data_dir = Some(PathBuf::from(value));
                }
            }
        }
    }
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn defaults_open_browser_and_use_tray() {
        let parsed = parse(Vec::new()).expect("parse");
        assert!(!parsed.autostart);
        assert!(!parsed.no_browser);
        assert!(!parsed.no_tray);
        assert!(parsed.data_dir.is_none());
        assert!(parsed.opens_browser());
    }

    #[test]
    fn browser_flags_suppress_opening() {
        let parsed = parse(strings(&["--autostart", "--no-tray"])).expect("parse");
        assert!(parsed.autostart);
        assert!(parsed.no_tray);
        assert!(!parsed.opens_browser());
        let parsed = parse(strings(&["--no-browser"])).expect("parse");
        assert!(parsed.no_browser);
        assert!(!parsed.opens_browser());
    }

    #[test]
    fn data_dir_accepts_separate_and_equals_forms() {
        let parsed = parse(strings(&["--data-dir", r"D:\data dir"])).expect("parse");
        assert_eq!(parsed.data_dir.as_deref(), Some(Path::new(r"D:\data dir")));
        let parsed = parse(strings(&[r"--data-dir=D:\data"])).expect("parse");
        assert_eq!(parsed.data_dir.as_deref(), Some(Path::new(r"D:\data")));
    }

    #[test]
    fn data_dir_requires_a_value() {
        assert!(parse(strings(&["--data-dir"])).is_err());
        assert!(parse(strings(&["--data-dir="])).is_err());
        assert!(parse(strings(&["--data-dir", ""])).is_err());
    }
}
