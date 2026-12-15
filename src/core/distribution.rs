use crate::{
    config::{atomic_write, read_bounded},
    error::{At, Error, Result},
};
use semver::Version;
use std::{
    cmp::Ordering,
    fs::{self, Metadata},
    path::{Component, Path, PathBuf},
};

const SCRIPT_LIMIT: u64 = 512 * 1024;
const SERVICE_SCRIPT: &str = "service.bat";
pub const USER_LISTS: &[(&str, &str)] = &[
    ("ipset-exclude-user.txt", "203.0.113.113/32\r\n"),
    (
        "list-general-user.txt",
        "# Never leave this file empty\r\ndomain.example.abc\r\n",
    ),
    ("list-exclude-user.txt", "domain.example.abc\r\n"),
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Generation {
    Winws,
    Winws2,
}

impl Generation {
    pub fn file(self) -> &'static str {
        match self {
            Self::Winws => "winws.exe",
            Self::Winws2 => "winws2.exe",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Distribution {
    pub root: PathBuf,
    pub version: Version,
    pub generation: Generation,
    pub strategies: Vec<Strategy>,
}

#[derive(Clone, Debug)]
pub struct Strategy {
    pub filename: String,
    pub title: String,
    pub compatible: bool,
}

impl Distribution {
    pub fn inspect(root: &Path) -> Result<Self> {
        checked(root, Path::new(""), true)?;
        let version = read_version(&script(root, Path::new(SERVICE_SCRIPT))?)?;
        let generation = if version.major >= 2 {
            Generation::Winws2
        } else {
            Generation::Winws
        };
        for file in [generation.file(), "WinDivert.dll", "WinDivert64.sys"] {
            checked(root, &Path::new("bin").join(file), false)?;
        }
        checked(root, Path::new("lists"), true)?;
        if generation == Generation::Winws2 {
            checked(root, Path::new("lua"), true)?;
        }
        let mut strategies = Vec::new();
        for entry in fs::read_dir(root).at("Discover strategies", root)? {
            let entry = entry?;
            let filename = entry.file_name().to_string_lossy().into_owned();
            let lower = filename.to_ascii_lowercase();
            if !lower.ends_with(".bat")
                || lower.starts_with("service")
                || !entry.file_type()?.is_file()
            {
                continue;
            }
            let contents = script(root, Path::new(&filename))?;
            if !contents.to_ascii_lowercase().contains(generation.file()) {
                continue;
            }
            strategies.push(Strategy {
                title: filename[..filename.len() - 4].to_owned(),
                compatible: launch_line(&contents, generation).is_ok(),
                filename,
            });
        }
        strategies.sort_by(|a, b| natural_cmp(&a.title, &b.title));
        if !strategies.iter().any(|strategy| strategy.compatible) {
            return Err(Error::invalid(
                "No supported winws strategy launch command was found",
            ));
        }
        Ok(Self {
            root: root.to_owned(),
            version,
            generation,
            strategies,
        })
    }

    pub fn executable(&self) -> Result<PathBuf> {
        checked(
            &self.root,
            &Path::new("bin").join(self.generation.file()),
            false,
        )
    }

    pub fn strategy_args(&self, filename: &str) -> Result<Vec<String>> {
        if !self
            .strategies
            .iter()
            .any(|strategy| strategy.filename == filename && strategy.compatible)
        {
            return Err(Error::invalid("Select a compatible strategy"));
        }
        let contents = script(&self.root, Path::new(filename))?;
        let line = launch_line(&contents, self.generation)?;
        let game = self.game()?;
        let (tcp, udp) = game.ports();
        let service = script(&self.root, Path::new(SERVICE_SCRIPT))?;
        let (youtube_options, youtube_profile) = self.youtube_arguments(&service)?;
        let legacy = if game.mode == "udp" { udp } else { tcp };
        let expanded = [
            ("%BIN%", ".\\"),
            ("%LISTS%", "..\\lists\\"),
            ("%LUA%", "..\\lua\\"),
            ("%GameFilterTCP%", tcp),
            ("%GameFilterUDP%", udp),
            ("%GameFilter%", legacy),
            ("%YoutubeWSOptions%", &youtube_options),
            ("%YoutubeWSProfile%", &youtube_profile),
        ]
        .into_iter()
        .fold(line, |input, (name, value)| input.replace(name, value));
        parse_arguments(&expanded)
    }

    pub fn prepare_user_lists(&self) -> Result<()> {
        for (name, defaults) in USER_LISTS {
            let relative = Path::new("lists").join(name);
            if read_optional(&self.root, &relative)?.is_none() {
                atomic_write(&self.root.join(relative), defaults.as_bytes())?;
            }
        }
        Ok(())
    }

    pub fn youtube_modes(&self) -> Result<Vec<String>> {
        let contents = script(&self.root, Path::new(SERVICE_SCRIPT))?;
        Ok(youtube_definitions(&contents)
            .map(|values| values[0].to_owned())
            .collect())
    }

    pub fn youtube_mode(&self) -> Result<String> {
        let path = Path::new("utils/youtube_ws.enabled");
        let current = read_optional(&self.root, path)?.unwrap_or_default();
        let mode = current
            .lines()
            .find_map(|line| line.trim().strip_prefix("mode="))
            .unwrap_or("disabled");
        Ok(mode.to_owned())
    }

    pub fn set_youtube_mode(&self, mode: &str) -> Result<()> {
        if !self.youtube_modes()?.iter().any(|value| value == mode) {
            return Err(Error::invalid(
                "YouTube WS mode is absent from this distribution",
            ));
        }
        self.write_flag("youtube_ws.enabled", Some(&format!("mode={mode}\r\n")))
    }

    fn youtube_arguments(&self, service: &str) -> Result<(String, String)> {
        if self.generation == Generation::Winws || self.youtube_mode()? == "disabled" {
            return Ok((String::new(), String::new()));
        }
        let mode = self.youtube_mode()?;
        let values = youtube_definitions(service)
            .find(|values| values[0] == mode)
            .ok_or_else(|| Error::invalid("Unsupported YouTube WS mode"))?;
        let options = assignment(service, "YoutubeWSOptions")
            .ok_or_else(|| Error::invalid("YouTube WS options are unavailable"))?;
        let profile = assignment(service, "YoutubeWSProfile")
            .ok_or_else(|| Error::invalid("YouTube WS profile is unavailable"))?;
        Ok((
            format!("{options} {}", values.get(2).unwrap_or(&"")),
            profile.replace("%YoutubeWSActions%", values.get(1).unwrap_or(&"")),
        ))
    }

    pub fn game(&self) -> Result<GameFilter> {
        let flag = read_optional(&self.root, Path::new("utils/game_filter.enabled"))?;
        if !self.game_modes_supported()? {
            return Ok(GameFilter {
                mode: if flag.is_some() { "all" } else { "disabled" }.into(),
                ..GameFilter::default()
            });
        }
        let mut filter = GameFilter::default();
        if let Some(flag) = flag {
            for line in flag.lines().map(str::trim) {
                if matches!(line, "all" | "tcp" | "udp") {
                    filter.mode = line.into();
                }
                if let Some((key, value)) = line.split_once('=') {
                    match key {
                        "mode" if matches!(value, "disabled" | "all" | "tcp" | "udp") => {
                            filter.mode = value.into()
                        }
                        "tcp" if port_ranges(value) => filter.tcp = value.into(),
                        "udp" if port_ranges(value) => filter.udp = value.into(),
                        _ => {}
                    }
                }
            }
        }
        Ok(filter)
    }

    pub fn set_game(&self, filter: &GameFilter) -> Result<()> {
        if !self.game_modes_supported()? {
            return match filter.mode.as_str() {
                "disabled" => self.write_flag("game_filter.enabled", None),
                "all" => self.write_flag("game_filter.enabled", Some("ENABLED\r\n")),
                _ => Err(Error::invalid(
                    "This version supports only enabled and disabled",
                )),
            };
        }
        if !matches!(filter.mode.as_str(), "disabled" | "all" | "tcp" | "udp")
            || !port_ranges(&filter.tcp)
            || !port_ranges(&filter.udp)
        {
            return Err(Error::invalid(
                "Choose disabled, all, tcp or udp and enter valid ports or ranges",
            ));
        }
        self.write_flag(
            "game_filter.enabled",
            Some(&format!(
                "mode={}\r\ntcp={}\r\nudp={}\r\n",
                filter.mode, filter.tcp, filter.udp
            )),
        )
    }

    fn game_modes_supported(&self) -> Result<bool> {
        Ok(script(&self.root, Path::new(SERVICE_SCRIPT))?.contains(":save_game_filter_settings"))
    }

    pub fn upstream_updates(&self) -> Result<bool> {
        Ok(read_optional(&self.root, Path::new("utils/check_updates.enabled"))?.is_some())
    }

    pub fn set_upstream_updates(&self, enabled: bool) -> Result<()> {
        self.write_flag("check_updates.enabled", enabled.then_some("ENABLED\r\n"))
    }

    fn write_flag(&self, name: &str, value: Option<&str>) -> Result<()> {
        let utils = checked(&self.root, Path::new("utils"), true)?;
        let relative = Path::new("utils").join(name);
        let existing = read_optional(&self.root, &relative)?.is_some();
        match value {
            Some(value) => atomic_write(&utils.join(name), value.as_bytes()),
            None if existing => {
                fs::remove_file(utils.join(name)).at("Remove filter flag", &utils.join(name))
            }
            None => Ok(()),
        }
    }
}

#[derive(Clone, Debug)]
pub struct GameFilter {
    pub mode: String,
    pub tcp: String,
    pub udp: String,
}

impl Default for GameFilter {
    fn default() -> Self {
        Self {
            mode: "disabled".into(),
            tcp: "1024-65535".into(),
            udp: "1024-65535".into(),
        }
    }
}

impl GameFilter {
    fn ports(&self) -> (&str, &str) {
        (
            if matches!(self.mode.as_str(), "all" | "tcp") {
                &self.tcp
            } else {
                "12"
            },
            if matches!(self.mode.as_str(), "all" | "udp") {
                &self.udp
            } else {
                "12"
            },
        )
    }
}

fn port_ranges(value: &str) -> bool {
    value.len() <= 150
        && value.split(',').all(|segment| {
            let valid = |port: &str| port.parse::<u16>().ok().filter(|number| *number > 0);
            match segment.split_once('-') {
                Some((start, end)) => valid(start)
                    .zip(valid(end))
                    .is_some_and(|(start, end)| start < end),
                None => valid(segment).is_some(),
            }
        })
}

fn youtube_definitions(script: &str) -> impl Iterator<Item = Vec<&str>> {
    script.lines().filter_map(|line| {
        let definition = line.trim().strip_prefix("call :youtube_ws_mode ")?;
        let mode = definition.split_ascii_whitespace().next()?;
        if !mode
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        {
            return None;
        }
        let mut values = vec![mode];
        values.extend(definition.split('"').skip(1).step_by(2));
        Some(values)
    })
}

fn assignment<'a>(script: &'a str, key: &str) -> Option<&'a str> {
    let prefix = format!("set \"{key}=");
    script
        .lines()
        .filter_map(|line| {
            line.trim()
                .trim_start_matches('\u{feff}')
                .strip_prefix(&prefix)?
                .strip_suffix('"')
        })
        .find(|value| !value.is_empty())
}

pub fn parse_version(tag: &str) -> Result<Version> {
    Version::parse(tag.trim().trim_start_matches(['v', 'V']))
        .map_err(|error| Error::invalid(format!("Unsupported version {tag:?}: {error}")))
}

pub fn read_version(service: &str) -> Result<Version> {
    let version = assignment(service, "LOCAL_VERSION")
        .ok_or_else(|| Error::invalid("No LOCAL_VERSION in service.bat"))?;
    parse_version(version)
}

fn script(root: &Path, relative: &Path) -> Result<String> {
    let file = checked(root, relative, false)?;
    Ok(String::from_utf8_lossy(&read_bounded(&file, SCRIPT_LIMIT)?).into_owned())
}

fn read_optional(root: &Path, relative: &Path) -> Result<Option<String>> {
    match script(root, relative) {
        Ok(contents) => Ok(Some(contents)),
        Err(Error::Io { source, .. }) if source.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub fn redirected(metadata: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    metadata.file_type().is_symlink()
}

pub fn ordinary(path: &Path, directory: bool) -> Result<()> {
    let metadata = fs::symlink_metadata(path).at("Inspect installation path", path)?;
    if redirected(&metadata)
        || if directory {
            !metadata.is_dir()
        } else {
            !metadata.is_file()
        }
    {
        return Err(Error::invalid(format!(
            "Unexpected file type: {}",
            path.display()
        )));
    }
    Ok(())
}

pub fn checked(root: &Path, relative: &Path, directory: bool) -> Result<PathBuf> {
    ordinary(root, true)?;
    let mut path = root.to_owned();
    let mut components = relative.components().peekable();
    while let Some(component) = components.next() {
        let Component::Normal(name) = component else {
            return Err(Error::invalid(
                "The file is outside the installation directory",
            ));
        };
        path.push(name);
        ordinary(&path, directory || components.peek().is_some())?;
    }
    Ok(path)
}

fn launch_line(batch: &str, generation: Generation) -> Result<String> {
    let mut lines = batch.lines().map(str::trim).filter(|line| !line.is_empty());
    let needle = format!("%bin%{}\"", generation.file());
    let mut combined = None;
    for line in lines.by_ref() {
        let lower = line.to_ascii_lowercase();
        if lower.starts_with("start ")
            && let Some(index) = lower.find(&needle)
        {
            combined = Some(line[index + needle.len()..].trim().to_owned());
            break;
        }
    }
    let mut combined =
        combined.ok_or_else(|| Error::invalid("No supported engine invocation in the strategy"))?;
    while combined.ends_with('^') {
        combined.pop();
        combined.push(' ');
        combined.push_str(
            lines
                .next()
                .ok_or_else(|| Error::invalid("Incomplete strategy continuation"))?,
        );
        if combined.len() > 24_000 {
            return Err(Error::invalid(
                "Strategy command exceeds the Windows command length limit",
            ));
        }
    }
    // The legacy batches escape a literal exclamation mark passed to winws.
    // The manager launches the executable directly, without cmd.exe expansion.
    let combined = combined.replace("--dpi-desync-fake-tls=^!", "--dpi-desync-fake-tls=!");
    let mut syntax_probe = combined.clone();
    for variable in [
        "%BIN%",
        "%LISTS%",
        "%LUA%",
        "%GameFilter%",
        "%GameFilterTCP%",
        "%GameFilterUDP%",
        "%YoutubeWSOptions%",
        "%YoutubeWSProfile%",
    ] {
        syntax_probe = syntax_probe.replace(variable, "");
    }
    parse_arguments(&syntax_probe)?;
    Ok(combined)
}

fn parse_arguments(input: &str) -> Result<Vec<String>> {
    if input
        .chars()
        .any(|c| matches!(c, '%' | '^' | '&' | '|' | '<' | '>') || (c.is_control() && c != '\t'))
    {
        return Err(Error::invalid(
            "Unsupported shell syntax in strategy arguments",
        ));
    }
    let mut arguments = Vec::new();
    let mut argument = String::new();
    let mut quoted = false;
    for character in input.chars() {
        match character {
            '"' => quoted = !quoted,
            ' ' | '\t' if !quoted => {
                if !argument.is_empty() {
                    arguments.push(std::mem::take(&mut argument));
                }
            }
            _ => argument.push(character),
        }
    }
    if !argument.is_empty() {
        arguments.push(argument);
    }
    if quoted
        || arguments.is_empty()
        || arguments.iter().any(|argument| !argument.starts_with("--"))
    {
        return Err(Error::invalid("Invalid engine argument syntax"));
    }
    Ok(arguments)
}

pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let lower_a = a.to_ascii_lowercase();
    let lower_b = b.to_ascii_lowercase();
    let mut a_parts = lower_a.split_inclusive(|c: char| !c.is_ascii_digit());
    let mut b_parts = lower_b.split_inclusive(|c: char| !c.is_ascii_digit());
    loop {
        let (Some(a_part), Some(b_part)) = (a_parts.next(), b_parts.next()) else {
            return lower_a.len().cmp(&lower_b.len()).then_with(|| a.cmp(b));
        };
        let a_number = a_part.trim_end_matches(|c: char| !c.is_ascii_digit());
        let b_number = b_part.trim_end_matches(|c: char| !c.is_ascii_digit());
        let a_value = a_number.trim_start_matches('0');
        let b_value = b_number.trim_start_matches('0');
        let order = a_value
            .len()
            .cmp(&b_value.len())
            .then(a_value.cmp(b_value))
            .then(a_part[a_number.len()..].cmp(&b_part[b_number.len()..]));
        if order != Ordering::Equal {
            return order;
        }
    }
}

#[cfg(test)]
pub fn fixture(root: &Path, version: &str, exe: &str) {
    for name in ["bin", "lua", "lists", "utils"] {
        fs::create_dir_all(root.join(name)).unwrap();
    }
    for name in [exe, "WinDivert.dll", "WinDivert64.sys"] {
        fs::write(root.join("bin").join(name), []).unwrap();
    }
    fs::write(
        root.join("service.bat"),
        format!("set \"LOCAL_VERSION={version}\"\r\n"),
    )
    .unwrap();
    for suffix in ["", " (ALT2)", " (ALT10)"] {
        fs::write(root.join(format!("general{suffix}.bat")), format!("start \"zapret\" /min \"%BIN%{exe}\" --name=\"Profile name\" ^\r\n\r\n--hostlist=\"%LISTS%test.txt\"\r\n")).unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovers_generations_and_expands_original_strategy_arguments() {
        for (version, exe) in [("1.9.9", "winws.exe"), ("2.0.0", "winws2.exe")] {
            let temp = tempfile::tempdir().unwrap();
            fixture(temp.path(), version, exe);
            let dist = Distribution::inspect(temp.path()).unwrap();
            let names: Vec<_> = dist
                .strategies
                .iter()
                .map(|strategy| strategy.title.as_str())
                .collect();
            assert_eq!(names, ["general", "general (ALT2)", "general (ALT10)"]);
            assert_eq!(
                dist.strategy_args("general.bat").unwrap(),
                ["--name=Profile name", "--hostlist=..\\lists\\test.txt"]
            );
        }
    }

    #[test]
    fn rejects_command_syntax_and_compares_release_versions() {
        assert!(parse_arguments("--filter=%UNKNOWN%").is_err());
        assert!(parse_arguments("--filter=443 & echo something").is_err());
        assert!(parse_version("v2.0.0").unwrap() > parse_version("2.0.0-rc.2").unwrap());
        assert!(parse_version("nightly").is_err());
        let legacy = "start \"zapret\" /min \"%BIN%winws.exe\" --dpi-desync-fake-tls=^!";
        let args = launch_line(legacy, Generation::Winws).unwrap();
        assert_eq!(parse_arguments(&args).unwrap(), ["--dpi-desync-fake-tls=!"]);
    }
}
