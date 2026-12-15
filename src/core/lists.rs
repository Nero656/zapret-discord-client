use crate::{
    config::{atomic_write, read_bounded},
    core::distribution::{Distribution, USER_LISTS, checked, ordinary},
    error::{At, Error, Result},
};
use std::{
    collections::HashSet,
    fs,
    net::IpAddr,
    path::{Path, PathBuf},
};

const LIMIT: u64 = 4 * 1024 * 1024;
const IPSET_NONE: &str = "203.0.113.113/32";

#[derive(Clone, Debug)]
pub struct List {
    pub name: String,
    pub user: bool,
    pub ipset: bool,
}

pub fn discover(distribution: &Distribution) -> Result<Vec<List>> {
    let path = checked(&distribution.root, Path::new("lists"), true)?;
    let mut lists = Vec::new();
    for entry in fs::read_dir(&path).at("Discover lists", &path)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if supported(&name) && ordinary(&entry.path(), false).is_ok() {
            lists.push(list(name));
        }
    }
    for (name, _) in USER_LISTS {
        if !lists.iter().any(|entry| entry.name == *name) {
            lists.push(list((*name).into()));
        }
    }
    lists.sort_by(|first, second| {
        second
            .user
            .cmp(&first.user)
            .then(first.name.cmp(&second.name))
    });
    Ok(lists)
}

fn list(name: String) -> List {
    List {
        user: name.ends_with("-user.txt"),
        ipset: name.starts_with("ipset-"),
        name,
    }
}

fn supported(name: &str) -> bool {
    (name.starts_with("list-") || name.starts_with("ipset-"))
        && name.ends_with(".txt")
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_'))
}

fn resolve(distribution: &Distribution, name: &str) -> Result<(PathBuf, List)> {
    let entry = discover(distribution)?
        .into_iter()
        .find(|list| list.name == name)
        .ok_or_else(|| Error::invalid("Select a list from the installation"))?;
    Ok((distribution.root.join("lists").join(name), entry))
}

pub fn read(distribution: &Distribution, name: &str) -> Result<String> {
    let (path, _) = resolve(distribution, name)?;
    if path.try_exists().at("Locate list", &path)? {
        return read_text(&path);
    }
    Ok(USER_LISTS
        .iter()
        .find(|(file, _)| *file == name)
        .map_or("", |(_, defaults)| *defaults)
        .into())
}

pub fn read_text(path: &Path) -> Result<String> {
    let data = read_bounded(path, LIMIT)?;
    let text = std::str::from_utf8(&data)
        .map_err(|error| Error::invalid(format!("List must be UTF-8: {error}")))?;
    Ok(text.trim_start_matches('\u{feff}').to_owned())
}

pub fn save(distribution: &Distribution, name: &str, text: &str, backup: bool) -> Result<()> {
    let (path, list) = resolve(distribution, name)?;
    if !list.user {
        return Err(Error::invalid(
            "This list is maintained by the upstream project",
        ));
    }
    validate(text, list.ipset)?;
    if path.try_exists().at("Locate list", &path)? {
        ordinary(&path, false)?;
        if backup {
            atomic_write(
                &path.with_extension("txt.manager-backup"),
                &read_bounded(&path, LIMIT)?,
            )?;
        }
    }
    atomic_write(&path, text.as_bytes())
}

pub fn restore(distribution: &Distribution, name: &str) -> Result<String> {
    let (path, list) = resolve(distribution, name)?;
    if !list.user {
        return Err(Error::invalid("Select a user list to restore"));
    }
    let backup = path.with_extension("txt.manager-backup");
    ordinary(&backup, false)?;
    let text = read_text(&backup)?;
    save(distribution, name, &text, false)?;
    Ok(text)
}

pub fn validate(text: &str, ipset: bool) -> Result<usize> {
    if text.len() as u64 > LIMIT {
        return Err(Error::invalid("List exceeds 4 MiB"));
    }
    let mut entries = HashSet::new();
    for (index, line) in text.trim_start_matches('\u{feff}').lines().enumerate() {
        let value = line.trim();
        if value.is_empty() || value.starts_with('#') {
            continue;
        }
        let normalized = if ipset {
            normalize_ip(value)
        } else {
            normalize_domain(value)
        };
        let normalized = normalized
            .ok_or_else(|| Error::invalid(format!("Invalid entry at line {}", index + 1)))?;
        if !entries.insert(normalized) {
            return Err(Error::invalid(format!(
                "Duplicate entry at line {}",
                index + 1
            )));
        }
    }
    Ok(entries.len())
}

fn normalize_ip(value: &str) -> Option<String> {
    let (ip, bits) = if let Some((address, prefix)) = value.split_once('/') {
        (
            address.parse::<IpAddr>().ok()?,
            Some(prefix.parse::<u8>().ok()?),
        )
    } else {
        (value.parse::<IpAddr>().ok()?, None)
    };
    let maximum = if ip.is_ipv4() { 32 } else { 128 };
    let bits = bits.unwrap_or(maximum);
    if bits > maximum {
        return None;
    }
    Some(match ip {
        IpAddr::V4(ip) => format!(
            "{}/{}",
            (u32::from(ip).checked_shr(u32::from(32 - bits)).unwrap_or(0)),
            bits
        ),
        IpAddr::V6(ip) => format!(
            "6:{}/{}",
            (u128::from(ip)
                .checked_shr(u32::from(128 - bits))
                .unwrap_or(0)),
            bits
        ),
    })
}

fn normalize_domain(value: &str) -> Option<String> {
    let value = value.strip_suffix('.').unwrap_or(value);
    if value.len() > 253
        || value.is_empty()
        || !value.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
    {
        return None;
    }
    Some(value.to_ascii_lowercase())
}

pub fn ipset_mode(distribution: &Distribution) -> Result<&'static str> {
    let current = read(distribution, "ipset-all.txt")?;
    Ok(match current.trim() {
        "" => "any",
        IPSET_NONE => "none",
        _ => "loaded",
    })
}

pub fn set_ipset(
    distribution: &Distribution,
    mode: &str,
    replacement: Option<&[u8]>,
) -> Result<()> {
    let current = checked(&distribution.root, Path::new("lists/ipset-all.txt"), false)?;
    let previous = ipset_mode(distribution)?;
    let backup = current.with_extension("txt.backup");
    if let Some(bytes) = replacement {
        let text = std::str::from_utf8(bytes)
            .map_err(|_| Error::invalid("Upstream IPSet is not UTF-8"))?;
        if validate(text, true)? == 0 {
            return Err(Error::invalid("Upstream IPSet has no entries"));
        }
        atomic_write(&backup, bytes)?;
        return atomic_write(&current, bytes);
    }
    if mode == previous {
        return Ok(());
    }
    if previous == "loaded" {
        atomic_write(&backup, &read_bounded(&current, LIMIT)?)?;
    }
    match mode {
        "none" => atomic_write(&current, format!("{IPSET_NONE}\r\n").as_bytes()),
        "any" => atomic_write(&current, &[]),
        "loaded" => {
            ordinary(&backup, false)?;
            atomic_write(&current, &read_bounded(&backup, LIMIT)?)
        }
        _ => Err(Error::invalid("Unsupported IPSet mode")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn validates_normalized_ipsets_and_domains() {
        assert_eq!(
            validate("# a\r\nexample.com\r\nEXAMPLE.net.", false).unwrap(),
            2
        );
        assert!(validate("example.com\nExample.Com.\n", false).is_err());
        assert!(validate("example..com", false).is_err());
        assert!(validate("10.0.0.15/24\n10.0.0.16/24", true).is_err());
        assert!(validate("10.0.0.1/33", true).is_err());
        assert!(validate("2001:db8::1/128", true).is_ok());
    }
}
