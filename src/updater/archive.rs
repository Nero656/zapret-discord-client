use crate::{
    config::{atomic_write, read_bounded},
    core::distribution::{Distribution, USER_LISTS, checked, ordinary, redirected},
    error::{At, Error, Result},
};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};
use tempfile::TempDir;
use zip::ZipArchive;

pub const ZIP_LIMIT: u64 = 128 * 1024 * 1024;
const FILE_LIMIT: u64 = 96 * 1024 * 1024;
const EXTRACT_LIMIT: u64 = 256 * 1024 * 1024;
const ENTRY_LIMIT: usize = 2048;
const MIGRATED_FLAGS: &[&str] = &[
    "utils/check_updates.enabled",
    "utils/youtube_ws.enabled",
    "utils/game_filter.enabled",
];

pub struct Prepared {
    stage: TempDir,
    pub distribution: Distribution,
    pub destination: PathBuf,
    pub filename: String,
    pub size: u64,
    pub sha256: String,
    pub verified: bool,
}

impl Prepared {
    pub fn from_zip(
        origin: &Path,
        destination: &Path,
        known_digest: Option<&str>,
        mut progress: impl FnMut(&'static str, f32),
    ) -> Result<Self> {
        progress("validating", 0.06);
        let parent = validate_destination(destination)?;
        let mut source = File::open(origin)
            .at("Open ZIP", origin)?
            .take(ZIP_LIMIT + 1);
        let mut copy = tempfile::tempfile_in(parent).at("Create ZIP snapshot", parent)?;
        let size = io::copy(&mut source, &mut copy).at("Snapshot ZIP", origin)?;
        if size == 0 || size > ZIP_LIMIT {
            return Err(Error::invalid("ZIP size is outside the supported range"));
        }
        let sha256 = hash_reader(&mut copy)?;
        if let Some(expected) = known_digest {
            check_digest(expected, &sha256)?;
        }
        progress("compatibility", 0.15);
        let mut archive = ZipArchive::new(copy)?;
        verify_structure(&mut archive)?;
        progress("staging", 0.22);
        let stage = tempfile::Builder::new()
            .prefix(".zapret-stage-")
            .tempdir_in(parent)
            .at("Prepare staging directory", parent)?;
        progress("extracting", 0.30);
        extract(&mut archive, stage.path())?;
        let root = distribution_root(stage.path())?;
        let distribution = Distribution::inspect(&root)?;
        Ok(Self {
            stage,
            distribution,
            destination: destination.to_owned(),
            filename: origin
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            size,
            sha256,
            verified: known_digest.is_some(),
        })
    }

    pub fn activate(
        self,
        retain: usize,
        mut progress: impl FnMut(&'static str, f32),
        verify_mode: impl FnOnce(&Distribution) -> Result<()>,
    ) -> Result<Distribution> {
        let parent = validate_destination(&self.destination)?;
        let installed = self
            .destination
            .try_exists()
            .at("Locate existing distribution", &self.destination)?;
        progress("backup", 0.51);
        let backup = if installed {
            let current = Distribution::inspect(&self.destination)?;
            let name = self
                .destination
                .file_name()
                .unwrap_or_default()
                .to_string_lossy();
            let directory = parent.join(format!(".{name}.zapret-backups"));
            if !directory
                .try_exists()
                .at("Locate backup directory", &directory)?
            {
                fs::create_dir(&directory).at("Create backup directory", &directory)?;
            }
            ordinary(&directory, true)?;
            let session = tempfile::Builder::new()
                .prefix("backup-")
                .tempdir_in(&directory)?;
            progress("migrating", 0.61);
            migrate(&current, &self.distribution)?;
            let backup = session.path().join("engine");
            fs::rename(&self.destination, &backup).at("Move installation to backup", &backup)?;
            Some((session, backup, directory))
        } else {
            None
        };
        progress("activating", 0.72);
        let trial = self.stage.path().join(".zapret-rejected");
        let mut activated = false;
        let result = (|| {
            fs::rename(&self.distribution.root, &self.destination)
                .at("Activate distribution", &self.destination)?;
            activated = true;
            progress("restoring", 0.85);
            let distribution = Distribution::inspect(&self.destination)?;
            verify_mode(&distribution)?;
            progress("verifying", 0.97);
            Ok(distribution)
        })();
        if let Err(operation) = result {
            let rollback: Result<()> = (|| {
                if activated {
                    if trial.starts_with(&self.distribution.root)
                        && self.distribution.root == self.stage.path()
                    {
                        // The stage itself was activated when the ZIP had a flat layout.
                        fs::rename(&self.destination, self.stage.path()).at(
                            "Move rejected installation back to staging",
                            &self.destination,
                        )?;
                    } else {
                        fs::rename(&self.destination, &trial).at(
                            "Move rejected installation back to staging",
                            &self.destination,
                        )?;
                    }
                }
                if let Some((_, path, _)) = &backup {
                    fs::rename(path, &self.destination)
                        .at("Restore previous installation", path)?;
                }
                Ok(())
            })();
            return match rollback {
                Ok(()) => Err(operation),
                Err(rollback) => {
                    let recovery = backup.map(|(session, _, _)| session.keep());
                    Err(Error::Rollback {
                        operation: operation.to_string(),
                        rollback: match recovery {
                            Some(path) => {
                                format!("{rollback}\nRecovery directory: {}", path.display())
                            }
                            None => rollback.to_string(),
                        },
                    })
                }
            };
        }
        if let Some((session, _, directory)) = backup {
            let _retained = session.keep();
            if let Err(error) = prune(&directory, retain) {
                tracing::warn!(%error, "Could not prune old backups");
            }
        }
        result
    }
}

pub fn validate_destination(destination: &Path) -> Result<&Path> {
    if !destination.is_absolute()
        || destination.file_name().is_none()
        || destination.components().any(|component| {
            matches!(
                component,
                std::path::Component::ParentDir | std::path::Component::CurDir
            )
        })
    {
        return Err(Error::invalid(
            "Choose an absolute installation directory other than a disk root",
        ));
    }
    let parent = destination
        .parent()
        .ok_or_else(|| Error::invalid("No installation parent"))?;
    for ancestor in parent
        .ancestors()
        .filter(|path| !path.as_os_str().is_empty())
    {
        ordinary(ancestor, true)?;
    }
    if destination
        .try_exists()
        .at("Locate installation", destination)?
    {
        Distribution::inspect(destination)?;
    }
    Ok(parent)
}

pub fn hash_reader(input: &mut (impl Read + Seek)) -> Result<String> {
    input.seek(SeekFrom::Start(0))?;
    let mut sha = Sha256::new();
    let mut buffer = [0; 32 * 1024];
    loop {
        let count = input.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        sha.update(&buffer[..count]);
    }
    input.seek(SeekFrom::Start(0))?;
    Ok(hex(&sha.finalize()))
}

pub fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8] = b"0123456789abcdef";
    let mut result = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        result.push(DIGITS[usize::from(byte >> 4)] as char);
        result.push(DIGITS[usize::from(byte & 15)] as char);
    }
    result
}

pub fn check_digest(expected: &str, actual: &str) -> Result<()> {
    let expected = expected.strip_prefix("sha256:").unwrap_or(expected);
    if expected.len() == 64
        && expected.bytes().all(|byte| byte.is_ascii_hexdigit())
        && expected.eq_ignore_ascii_case(actual)
    {
        Ok(())
    } else {
        Err(Error::invalid(
            "ZIP does not match the published GitHub SHA-256 digest",
        ))
    }
}

fn entry_path(name: &str, directory: bool) -> Result<PathBuf> {
    let bad = || Error::invalid(format!("Unsafe ZIP entry: {name:?}"));
    let normalized = name.replace('\\', "/");
    let normalized = if directory {
        normalized.strip_suffix('/').unwrap_or(&normalized)
    } else {
        &normalized
    };
    if normalized.len() > 200 || normalized.starts_with('/') {
        return Err(bad());
    }
    let mut path = PathBuf::new();
    for piece in normalized.split('/') {
        let upper = piece.split('.').next().unwrap_or_default().to_uppercase();
        if piece.is_empty()
            || piece.ends_with([' ', '.'])
            || piece
                .chars()
                .any(|c| c.is_control() || matches!(c, ':' | '*' | '?' | '"' | '<' | '>' | '|'))
            || matches!(
                upper.trim_end(),
                "CON" | "NUL" | "PRN" | "AUX" | "CONIN$" | "CONOUT$"
            )
            || (upper.starts_with("COM") || upper.starts_with("LPT"))
                && upper[3..]
                    .trim_end()
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_digit() || matches!(c, '¹' | '²' | '³'))
        {
            return Err(bad());
        }
        path.push(piece);
    }
    Ok(path)
}

fn verify_structure(archive: &mut ZipArchive<impl Read + Seek>) -> Result<()> {
    if archive.is_empty() || archive.len() > ENTRY_LIMIT {
        return Err(Error::invalid(
            "ZIP contains an unsupported number of files",
        ));
    }
    let mut total = 0u64;
    let mut entries = HashSet::new();
    let mut directories = HashMap::new();
    let mut files = HashSet::new();
    for index in 0..archive.len() {
        let entry = archive.by_index(index)?;
        let name = entry.name()?;
        let path = entry_path(&name, entry.is_dir())?;
        let key = path.to_string_lossy().to_uppercase();
        let file_type = entry.unix_mode().unwrap_or(0) & 0o170000;
        if !entries.insert(key.clone())
            || entry.encrypted()
            || entry.is_symlink()
            || entry.external_attributes() & 0x400 != 0
            || !matches!(file_type, 0 | 0o100000 | 0o040000)
            || (entry.is_dir() && entry.size() != 0)
            || entry.size() > FILE_LIMIT
        {
            return Err(Error::invalid(format!(
                "Unsafe or duplicate ZIP entry: {name}"
            )));
        }
        total = total.saturating_add(entry.size());
        if total > EXTRACT_LIMIT {
            return Err(Error::invalid("ZIP exceeds the extraction size limit"));
        }
        if !entry.is_dir() {
            files.insert(key);
        }
        let first = if entry.is_dir() {
            Some(path.as_path())
        } else {
            path.parent()
        };
        for parent in first
            .into_iter()
            .flat_map(Path::ancestors)
            .filter(|path| !path.as_os_str().is_empty())
        {
            let key = parent.to_string_lossy().to_uppercase();
            if directories
                .insert(key, parent.to_owned())
                .is_some_and(|previous| previous.as_os_str() != parent.as_os_str())
            {
                return Err(Error::invalid("ZIP uses inconsistent directory casing"));
            }
        }
    }
    if files.iter().any(|file| directories.contains_key(file)) {
        return Err(Error::invalid("ZIP entry is both a file and a directory"));
    }
    Ok(())
}

fn extract(archive: &mut ZipArchive<impl Read + Seek>, destination: &Path) -> Result<()> {
    let mut total = 0;
    for index in 0..archive.len() {
        let mut file = archive.by_index(index)?;
        let output = destination.join(entry_path(&file.name()?, file.is_dir())?);
        if file.is_dir() {
            fs::create_dir_all(&output).at("Create ZIP directory", &output)?;
            continue;
        }
        let parent = output
            .parent()
            .ok_or_else(|| Error::invalid("ZIP file has no parent"))?;
        fs::create_dir_all(parent).at("Create ZIP directory", parent)?;
        let mut target = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&output)
            .at("Create ZIP file", &output)?;
        let expected = file.size();
        let limit = expected.min(EXTRACT_LIMIT - total);
        let written = io::copy(&mut file.by_ref().take(limit + 1), &mut target)
            .at("Extract ZIP file", &output)?;
        if written != expected || written > limit {
            return Err(Error::invalid(
                "ZIP entry expanded beyond its declared size",
            ));
        }
        target.sync_all().at("Flush staged file", &output)?;
        total += written;
    }
    Ok(())
}

fn distribution_root(stage: &Path) -> Result<PathBuf> {
    if stage.join("service.bat").is_file() {
        return Ok(stage.to_owned());
    }
    let mut candidates = Vec::new();
    for entry in fs::read_dir(stage).at("Inspect staged archive", stage)? {
        let path = entry?.path();
        if path.is_dir() && path.join("service.bat").is_file() {
            candidates.push(path);
        }
    }
    if candidates.len() != 1 {
        return Err(Error::invalid(
            "The ZIP must contain one supported Zapret release root",
        ));
    }
    Ok(candidates.remove(0))
}

fn migrate(current: &Distribution, incoming: &Distribution) -> Result<()> {
    let flags = (current.generation == incoming.generation)
        .then_some(MIGRATED_FLAGS)
        .into_iter()
        .flatten()
        .copied();
    let lists = USER_LISTS.iter().map(|(name, _)| format!("lists/{name}"));
    for relative in lists.chain(flags.map(str::to_owned)) {
        let relative = Path::new(&relative);
        if !current
            .root
            .join(relative)
            .try_exists()
            .at("Locate settings to migrate", &current.root.join(relative))?
        {
            if relative == Path::new("utils/check_updates.enabled") {
                let path = incoming.root.join(relative);
                if path.is_file() {
                    fs::remove_file(&path).at("Preserve upstream update preference", &path)?;
                }
            }
            continue;
        }
        let old = checked(&current.root, relative, false)?;
        let new = incoming.root.join(relative);
        if new.parent().is_some_and(Path::is_dir) {
            atomic_write(&new, &read_bounded(&old, 4 * 1024 * 1024)?)?;
        }
    }
    Ok(())
}

fn prune(directory: &Path, retain: usize) -> Result<()> {
    let mut backups = Vec::new();
    for entry in fs::read_dir(directory).at("Read backups", directory)? {
        let entry = entry?;
        let metadata = fs::symlink_metadata(entry.path())?;
        if entry.file_name().to_string_lossy().starts_with("backup-")
            && metadata.is_dir()
            && !redirected(&metadata)
            && entry.path().join("engine/service.bat").is_file()
        {
            backups.push((metadata.created()?, entry.path()));
        }
    }
    backups.sort_by(|a, b| b.cmp(a));
    for (_, path) in backups.into_iter().skip(retain.max(1)) {
        fs::remove_dir_all(&path).at("Prune installation backup", &path)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::distribution::fixture;
    use std::io::Write;
    use zip::write::SimpleFileOptions;

    fn archive(root: &Path, output: &Path, wrapped: bool) {
        let mut writer = zip::ZipWriter::new(File::create(output).unwrap());
        for relative in [
            "service.bat",
            "bin/winws2.exe",
            "bin/WinDivert.dll",
            "bin/WinDivert64.sys",
            "general.bat",
            "lists/list-general-user.txt",
            "lua/fixture.lua",
        ] {
            let prefix = if wrapped { "release/" } else { "" };
            writer
                .start_file(format!("{prefix}{relative}"), SimpleFileOptions::default())
                .unwrap();
            writer
                .write_all(&fs::read(root.join(relative)).unwrap())
                .unwrap();
        }
        writer.finish().unwrap();
    }

    #[test]
    fn rejects_zip_slip_and_windows_special_files() {
        for name in [
            "../x",
            "a/../x",
            "D:/x",
            "\\\\host\\share",
            "a/CON.txt",
            "a/z.txt:stream",
            "a/hello.",
        ] {
            assert!(entry_path(name, false).is_err(), "{name}");
        }
        assert!(entry_path("release/bin/winws2.exe", false).is_ok());
    }

    #[test]
    fn validates_archive_migrates_user_lists_and_rolls_back() {
        for wrapped in [true, false] {
            let temporary = tempfile::tempdir().unwrap();
            let dest = temporary.path().join("engine");
            let next = temporary.path().join("next");
            fixture(&dest, "2.0.0", "winws2.exe");
            fixture(&next, "2.1.0", "winws2.exe");
            let list = "lists/list-general-user.txt";
            fs::write(dest.join(list), "example.test\n").unwrap();
            fs::write(next.join(list), "upstream-placeholder.test\n").unwrap();
            fs::write(next.join("lua/fixture.lua"), []).unwrap();
            let file = temporary.path().join("example.zip");
            archive(&next, &file, wrapped);
            assert!(Prepared::from_zip(&file, &dest, Some(&"0".repeat(64)), |_, _| {}).is_err());
            let staged = Prepared::from_zip(&file, &dest, None, |_, _| {}).unwrap();
            assert!(!staged.verified);
            assert!(
                staged
                    .activate(2, |_, _| {}, |_| Err(Error::invalid("test boot failure")))
                    .is_err()
            );
            assert_eq!(
                Distribution::inspect(&dest).unwrap().version.to_string(),
                "2.0.0"
            );
            let staged = Prepared::from_zip(&file, &dest, None, |_, _| {}).unwrap();
            assert_eq!(
                staged
                    .activate(2, |_, _| {}, |_| Ok(()))
                    .unwrap()
                    .version
                    .to_string(),
                "2.1.0"
            );
            assert_eq!(
                fs::read_to_string(dest.join(list)).unwrap(),
                "example.test\n"
            );
        }
    }

    #[test]
    #[ignore = "requires an explicitly supplied official ZIP fixture"]
    fn official_release_import_and_strategy_parsing() {
        let file =
            std::env::var_os("ZAPRET_TEST_ARCHIVE").expect("path to verified upstream fixture");
        let expected = std::env::var("ZAPRET_TEST_DIGEST").ok();
        let temp = tempfile::tempdir().unwrap();
        let prepared = Prepared::from_zip(
            Path::new(&file),
            &temp.path().join("engine"),
            expected.as_deref(),
            |_, _| {},
        )
        .unwrap();
        assert_eq!(prepared.verified, expected.is_some());
        let distribution = prepared.activate(1, |_, _| {}, |_| Ok(())).unwrap();
        assert!(distribution.strategies.len() > 1);
        for strategy in &distribution.strategies {
            assert!(
                distribution.strategy_args(&strategy.filename).is_ok(),
                "{}",
                strategy.filename
            );
        }
    }
}
